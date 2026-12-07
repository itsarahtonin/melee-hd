//! The GPU's time by stage: a timestamp query at the start and end of each render pass, the
//! passes of a presented frame resolved together and read back a few frames later, never
//! waited for. Needs `Features::TIMESTAMP_QUERY` (timestamps at a pass's ends only); without it
//! there's no timer and nothing is timed.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// What a render pass does, which its time counts toward.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stage {
    /// Drawing into the EFB, with the clears its load operations make.
    Scene,
    /// Copies from the EFB to textures kept on the GPU.
    EfbCopy,
    /// The copy to the XFB: encoding to YUV and decoding the frame shown.
    Xfb,
    /// The XFB's blit to the window.
    Present,
    /// The latency overlay over it.
    Overlay,
}

impl Stage {
    pub const ALL: [Stage; 5] = [
        Stage::Scene,
        Stage::EfbCopy,
        Stage::Xfb,
        Stage::Present,
        Stage::Overlay,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Stage::Scene => "scene",
            Stage::EfbCopy => "EFB copies",
            Stage::Xfb => "XFB copy",
            Stage::Present => "present",
            Stage::Overlay => "overlay",
        }
    }
}

/// One presented frame's GPU time.
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameGpu {
    /// Each stage's passes' time, summed, by [`Stage::ALL`]'s order.
    pub stages: [Duration; 5],
    /// Each stage's passes.
    pub passes: [u32; 5],
    /// From the first pass's start to the last's end, idle gaps between passes included.
    pub span: Duration,
}

impl FrameGpu {
    /// The passes' time, summed.
    pub fn busy(&self) -> Duration {
        self.stages.iter().sum()
    }

    pub fn stage(&self, s: Stage) -> Duration {
        self.stages[s as usize]
    }
}

/// Queries a frame slot can have: two a pass.
const QUERIES: u32 = 1024;
/// Slots packed into a single [`wgpu::QuerySet`] (`4 × 1024 = 4096 = QUERY_SET_MAX_QUERIES`).
/// Packing reduces `MTLCounterSampleBuffer` allocations 4× so concurrent timers stay well under
/// Apple Silicon's per-device counter sample buffer limit.
const SLOTS_PER_SET: usize = (wgpu::QUERY_SET_MAX_QUERIES / QUERIES) as usize;
/// Query slots available across in-flight pending frames, active render/present frames, and
/// queued finished render frames (5 `QuerySet`s × 4 slots each).
const SLOTS: usize = 20;
/// Finished render frames queued for `end_frame` before older unpresented ones are dropped
/// (e.g. headless runs that never present).
const MAX_READY_RENDER: usize = 4;

const FREE: u8 = 0;
const MAPPING: u8 = 1;
const MAPPED: u8 = 2;
const FAILED: u8 = 3;
const WAITING_GPU: u8 = 4;
const GPU_DONE: u8 = 5;
const RESOLVING: u8 = 6;

#[derive(Clone, Copy, PartialEq, Eq)]
enum UseState {
    Free,
    Recording,
    Ready,
    Pending,
}

/// One frame's queries (a sub-range of a shared `QuerySet`) and the buffers they're read back
/// through.
struct Slot {
    set: wgpu::QuerySet,
    base_query: u32,
    resolve: wgpu::Buffer,
    readback: wgpu::Buffer,
    /// Each pass's stage, the pass's queries at `base_query + 2 * index`.
    passes: Vec<Stage>,
    /// Passes left untimed for want of queries.
    overflow: bool,
    /// Where its readback is: free (or recording), mapping, mapped or failed.
    state: Arc<AtomicU8>,
    /// Ownership lifecycle across render, ready queue, present, and pending readback.
    use_state: UseState,
}

impl Slot {
    fn reset(&mut self) {
        self.passes.clear();
        self.overflow = false;
        self.state.store(FREE, Ordering::Release);
        self.use_state = UseState::Free;
    }

    fn alloc_pass(&mut self, stage: Stage) -> Option<PassTime> {
        let n = self.passes.len() as u32;
        if 2 * n + 2 > QUERIES {
            self.overflow = true;
            return None;
        }
        self.passes.push(stage);
        Some(PassTime {
            set: self.set.clone(),
            index: self.base_query + 2 * n,
        })
    }
}

enum ReadyRender {
    Slot(usize),
    Untimed,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct PendingFrame {
    render: Option<usize>,
    present: Option<usize>,
}

struct Inner {
    slots: Vec<Slot>,
    /// The slot the presenting thread's passes (`GpuTimer::pass`) write, if one was free.
    present_current: Option<usize>,
    /// Finished render-thread frame slots (all encoders already submitted via `Ordered::drain`),
    /// oldest first, waiting to pair with `end_frame`.
    ready_render: VecDeque<ReadyRender>,
    /// Metal only: submitted frames waiting for their render passes to complete on the GPU before
    /// `resolve_query_set` runs (`wgpu-hal`'s Metal `resolveCounters` has no `MTLFence` against
    /// prior render encoders, so resolving before GPU completion can race and read zero).
    deferred: VecDeque<PendingFrame>,
    /// Frames being read back, oldest first.
    pending: VecDeque<PendingFrame>,
    /// Reusable scratch buffers for `collect_into` so steady-state readbacks do not allocate.
    scratch_passes: Vec<Stage>,
    scratch_ticks: Vec<u64>,
    /// Whether `resolve_query_set` must wait for GPU completion of the frame's render passes.
    defer_resolve: bool,
    device: wgpu::Device,
    queue: wgpu::Queue,
    /// Nanoseconds a timestamp tick.
    period: f64,
    /// Frames not timed: none free, or a pass left out.
    untimed: u64,
}

impl Inner {
    fn take_free(&mut self) -> Option<usize> {
        let i = self
            .slots
            .iter()
            .position(|s| s.use_state == UseState::Free)?;
        self.slots[i].use_state = UseState::Recording;
        Some(i)
    }
}

/// Exclusive ownership of a render frame's query slot until its encoders are drained and handed
/// off (`finish`), or abandoned on drop.
pub(crate) struct RenderSlot {
    timer: GpuTimer,
    slot: Option<usize>,
    finished: bool,
}

impl RenderSlot {
    /// Allocates timestamp queries for a pass in this render frame.
    pub(crate) fn pass(&mut self, stage: Stage) -> Option<PassTime> {
        let i = self.slot?;
        let mut inner = self.timer.0.lock().unwrap_or_else(|e| e.into_inner());
        inner.slots[i].alloc_pass(stage)
    }

    /// Hands this frame's slot to `end_frame` after all encoders referencing it have been
    /// submitted (`Ordered::drain`).
    pub(crate) fn finish(mut self) {
        self.finished = true;
        let mut inner = self.timer.0.lock().unwrap_or_else(|e| e.into_inner());
        let entry = match self.slot.take() {
            Some(i) if inner.slots[i].passes.is_empty() => {
                inner.slots[i].reset();
                return;
            }
            Some(i) => {
                inner.slots[i].use_state = UseState::Ready;
                ReadyRender::Slot(i)
            }
            None => ReadyRender::Untimed,
        };
        while inner.ready_render.len() >= MAX_READY_RENDER {
            if let Some(ReadyRender::Slot(old)) = inner.ready_render.pop_front() {
                inner.slots[old].reset();
            }
        }
        inner.ready_render.push_back(entry);
    }
}

impl Drop for RenderSlot {
    fn drop(&mut self) {
        if !self.finished
            && let Some(i) = self.slot.take()
        {
            let mut inner = self.timer.0.lock().unwrap_or_else(|e| e.into_inner());
            inner.slots[i].reset();
        }
    }
}

/// Times each render pass on the GPU, by stage. Cloned handles share one timer: the renderer's
/// threads and the presenting thread each time their own passes.
#[derive(Clone)]
pub struct GpuTimer(Arc<Mutex<Inner>>);

/// A pass's two queries.
pub struct PassTime {
    set: wgpu::QuerySet,
    index: u32,
}

impl PassTime {
    /// The pass descriptor's `timestamp_writes`.
    pub fn writes(&self) -> wgpu::RenderPassTimestampWrites<'_> {
        wgpu::RenderPassTimestampWrites {
            query_set: &self.set,
            beginning_of_pass_write_index: Some(self.index),
            end_of_pass_write_index: Some(self.index + 1),
        }
    }

    /// The compute pass descriptor's `timestamp_writes`.
    pub fn compute_writes(&self) -> wgpu::ComputePassTimestampWrites<'_> {
        wgpu::ComputePassTimestampWrites {
            query_set: &self.set,
            beginning_of_pass_write_index: Some(self.index),
            end_of_pass_write_index: Some(self.index + 1),
        }
    }
}

impl PassTime {
    /// `timestamp_writes` for the first of several passes timed as one: its start.
    pub fn begin_writes(&self) -> wgpu::RenderPassTimestampWrites<'_> {
        wgpu::RenderPassTimestampWrites {
            end_of_pass_write_index: None,
            ..self.writes()
        }
    }

    /// `timestamp_writes` for the last of several passes timed as one: its end.
    pub fn end_writes(&self) -> wgpu::RenderPassTimestampWrites<'_> {
        wgpu::RenderPassTimestampWrites {
            beginning_of_pass_write_index: None,
            ..self.writes()
        }
    }
}

/// `timestamp_writes` for a pass with or without its queries.
pub fn writes(t: &Option<PassTime>) -> Option<wgpu::RenderPassTimestampWrites<'_>> {
    t.as_ref().map(PassTime::writes)
}

/// `timestamp_writes` for a compute pass with or without its queries.
pub fn compute_writes(t: &Option<PassTime>) -> Option<wgpu::ComputePassTimestampWrites<'_>> {
    t.as_ref().map(PassTime::compute_writes)
}

/// Queries recorded into a caller's [`wgpu::CommandEncoder`] by [`GpuTimer::end_frame_into`].
/// Call [`FrameResolve::map`] immediately after submitting that encoder so readback buffers are
/// mapped only after the GPU submission references them. Dropping without calling `map` resets the
/// reserved query slots so none leak.
#[must_use = "call map() after submitting the encoder"]
pub struct FrameResolve {
    timer: GpuTimer,
    /// Frames already enqueued in `Inner::pending` in `RESOLVING` state (inline fixed capacity so
    /// steady-state presents never allocate on the heap).
    resolved_frames: [PendingFrame; SLOTS],
    resolved_len: usize,
    /// `(slot_index, byte_len)` pairs corresponding to `resolved_frames` to `map_async`.
    to_map: [(usize, u64); SLOTS],
    to_map_len: usize,
    /// Metal only: the current frame's slots deferred until `queue.on_submitted_work_done`.
    defer: Option<PendingFrame>,
    mapped: bool,
}

impl FrameResolve {
    fn empty(timer: GpuTimer) -> Self {
        Self {
            timer,
            resolved_frames: [PendingFrame::default(); SLOTS],
            resolved_len: 0,
            to_map: [(0, 0); SLOTS],
            to_map_len: 0,
            defer: None,
            mapped: true,
        }
    }

    fn push_frame(&mut self, frame: PendingFrame) {
        debug_assert!(self.resolved_len < SLOTS);
        self.resolved_frames[self.resolved_len] = frame;
        self.resolved_len += 1;
        self.mapped = false;
    }

    fn push_map(&mut self, slot: usize, bytes: u64) {
        debug_assert!(self.to_map_len < SLOTS);
        self.to_map[self.to_map_len] = (slot, bytes);
        self.to_map_len += 1;
        self.mapped = false;
    }

    /// Whether any frame timing work was queued (either encoded into the encoder or deferred for
    /// GPU completion on Metal).
    pub fn has_work(&self) -> bool {
        self.to_map_len > 0 || self.defer.is_some()
    }

    /// Whether timestamp resolve commands were actually encoded into the caller's encoder.
    fn has_encoder_work(&self) -> bool {
        self.to_map_len > 0
    }

    /// Starts async readback mapping for the queries resolved in the submitted encoder, and on
    /// Metal schedules the deferred completion marker for the current frame.
    pub fn map(mut self) {
        self.mapped = true;
        if !self.has_work() {
            return;
        }
        let (queue, defer_states) = {
            let mut inner = self.timer.0.lock().unwrap_or_else(|e| e.into_inner());
            for &(i, bytes) in &self.to_map[..self.to_map_len] {
                let slot = &mut inner.slots[i];
                let state = slot.state.clone();
                state.store(MAPPING, Ordering::Release);
                slot.readback
                    .map_async(wgpu::MapMode::Read, ..bytes, move |r| {
                        state.store(if r.is_ok() { MAPPED } else { FAILED }, Ordering::Release);
                    });
            }
            if let Some(frame) = self.defer.take() {
                let mut states = [None, None];
                for (dst, idx) in states.iter_mut().zip([frame.render, frame.present]) {
                    if let Some(i) = idx {
                        let slot = &mut inner.slots[i];
                        slot.state.store(WAITING_GPU, Ordering::Release);
                        *dst = Some(slot.state.clone());
                    }
                }
                inner.deferred.push_back(frame);
                (Some(inner.queue.clone()), states)
            } else {
                (None, [None, None])
            }
        };
        if let Some(queue) = queue {
            queue.on_submitted_work_done(move || {
                for s in defer_states.into_iter().flatten() {
                    s.store(GPU_DONE, Ordering::Release);
                }
            });
        }
    }
}

impl Drop for FrameResolve {
    fn drop(&mut self) {
        if !self.mapped && self.has_work() {
            let mut inner = self.timer.0.lock().unwrap_or_else(|e| e.into_inner());
            for &frame in &self.resolved_frames[..self.resolved_len] {
                if let Some(pos) = inner.pending.iter().position(|f| *f == frame) {
                    inner.pending.remove(pos);
                }
                for i in [frame.render, frame.present].into_iter().flatten() {
                    inner.slots[i].reset();
                }
            }
            if let Some(frame) = self.defer.take() {
                for i in [frame.render, frame.present].into_iter().flatten() {
                    inner.slots[i].reset();
                }
            }
        }
    }
}

impl GpuTimer {
    /// A timer on `device`, if it has timestamp queries.
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Option<GpuTimer> {
        if !device.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
            return None;
        }
        let bytes = u64::from(QUERIES) * u64::from(wgpu::QUERY_SIZE);
        let set_count = SLOTS.div_ceil(SLOTS_PER_SET);
        let sets: Vec<wgpu::QuerySet> = (0..set_count)
            .map(|_| {
                device.create_query_set(&wgpu::QuerySetDescriptor {
                    label: Some("gpu time"),
                    ty: wgpu::QueryType::Timestamp,
                    count: QUERIES * SLOTS_PER_SET as u32,
                })
            })
            .collect();
        let mut slots: Vec<Slot> = (0..SLOTS)
            .map(|i| Slot {
                set: sets[i / SLOTS_PER_SET].clone(),
                base_query: (i % SLOTS_PER_SET) as u32 * QUERIES,
                resolve: device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("gpu time resolve"),
                    size: bytes,
                    usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
                    mapped_at_creation: false,
                }),
                readback: device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("gpu time readback"),
                    size: bytes,
                    usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                    mapped_at_creation: false,
                }),
                passes: Vec::with_capacity(QUERIES as usize / 2),
                overflow: false,
                state: Arc::new(AtomicU8::new(FREE)),
                use_state: UseState::Free,
            })
            .collect();
        slots[0].use_state = UseState::Recording;
        let defer_resolve = device.adapter_info().backend == wgpu::Backend::Metal;
        Some(GpuTimer(Arc::new(Mutex::new(Inner {
            slots,
            present_current: Some(0),
            ready_render: VecDeque::new(),
            deferred: VecDeque::new(),
            pending: VecDeque::new(),
            scratch_passes: Vec::with_capacity(QUERIES as usize / 2),
            scratch_ticks: Vec::with_capacity(QUERIES as usize),
            defer_resolve,
            device: device.clone(),
            queue: queue.clone(),
            period: f64::from(queue.get_timestamp_period()),
            untimed: 0,
        }))))
    }

    /// Claims an isolated query slot for a renderer's in-progress frame so concurrent `end_frame`
    /// calls on the presenting thread cannot resolve unwritten queries.
    pub(crate) fn begin_render_slot(&self) -> RenderSlot {
        let slot = self.0.lock().unwrap_or_else(|e| e.into_inner()).take_free();
        RenderSlot {
            timer: self.clone(),
            slot,
            finished: false,
        }
    }

    /// Queries for a pass of `stage` in the presenting frame; none if the frame isn't timed.
    pub fn pass(&self, stage: Stage) -> Option<PassTime> {
        let mut inner = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let i = inner.present_current?;
        inner.slots[i].alloc_pass(stage)
    }

    /// Ends the frame: its submitted queries (the oldest finished render frame, if any, plus the
    /// presenting thread's passes) are resolved and read back when the GPU gets there, and the
    /// next frame takes a free slot, if there is one.
    pub fn end_frame(&self, device: &wgpu::Device, queue: &wgpu::Queue) {
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("gpu time"),
        });
        let resolved = self.end_frame_into(&mut encoder);
        if resolved.has_encoder_work() {
            let _g = crate::lost::guard(crate::lost::Op::QueueSubmit);
            queue.submit([encoder.finish()]);
        }
        resolved.map();
    }

    /// Retires the most recently finished unpresented render slot (for example, an unshown
    /// replay-seek warm-up frame or a failed present) so it is not paired with a later present.
    pub fn discard_render(&self) {
        let mut inner = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ReadyRender::Slot(r)) = inner.ready_render.pop_back() {
            inner.slots[r].reset();
        }
    }

    /// Retires the oldest finished unpresented render slot (for example, earlier images in a
    /// multi-image tick where only the last image is presented).
    pub fn discard_oldest_render(&self) {
        let mut inner = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ReadyRender::Slot(r)) = inner.ready_render.pop_front() {
            inner.slots[r].reset();
        }
    }

    /// Encodes the frame's timestamp query resolves and readback copies into `encoder`, returning
    /// a [`FrameResolve`] token whose [`FrameResolve::map`] must be called immediately after
    /// submitting `encoder`.
    pub fn end_frame_into(&self, encoder: &mut wgpu::CommandEncoder) -> FrameResolve {
        // Declare `resolved` BEFORE acquiring `Inner`'s mutex so Rust's reverse drop order always
        // drops the `MutexGuard` before `FrameResolve::drop` if encoding ever unwinds.
        let mut resolved = FrameResolve::empty(self.clone());
        let mut inner = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if inner.defer_resolve {
            encode_ready_deferred(&mut inner, encoder, &mut resolved);
        }
        let render = inner.ready_render.pop_front();
        let present_has_passes = inner
            .present_current
            .is_some_and(|i| !inner.slots[i].passes.is_empty());
        if render.is_none() && inner.present_current.is_some() && !present_has_passes {
            return resolved;
        }
        let render_untimed = matches!(render, Some(ReadyRender::Untimed));
        let present_untimed = inner.present_current.is_none();
        if render_untimed || present_untimed {
            if let Some(ReadyRender::Slot(r)) = render {
                inner.slots[r].reset();
            }
            if let Some(p) = inner.present_current.take() {
                inner.slots[p].reset();
            }
            inner.untimed += 1;
            inner.present_current = inner.take_free();
            return resolved;
        }
        let r_idx = match render {
            Some(ReadyRender::Slot(r)) => Some(r),
            _ => None,
        };
        let p_idx = if present_has_passes {
            inner.present_current.take()
        } else {
            None
        };
        let current = PendingFrame {
            render: r_idx,
            present: p_idx,
        };
        if inner.defer_resolve {
            for i in [r_idx, p_idx].into_iter().flatten() {
                inner.slots[i].use_state = UseState::Pending;
            }
            resolved.defer = Some(current);
            resolved.mapped = false;
        } else {
            encode_frame_resolve(&mut inner, current, encoder, &mut resolved);
        }
        if inner.present_current.is_none() {
            // A frame that starts without a free slot isn't timed, even if one frees partway.
            inner.present_current = inner.take_free();
        }
        resolved
    }

    /// The frames read back since the last call, oldest first. Doesn't wait: the readbacks
    /// arrive as the device is polled (each submission polls it).
    pub fn collect(&self) -> Vec<FrameGpu> {
        let mut out = Vec::new();
        self.collect_into(&mut out);
        out
    }

    /// Appends any frames read back since the last call, oldest first, into `out` without
    /// allocating on the steady-state present path.
    pub fn collect_into(&self, out: &mut Vec<FrameGpu>) {
        // On Metal, flush any GPU-completed deferred frames that were not yet piggybacked onto a
        // later `end_frame_into` encoder. Declare `resolved` BEFORE acquiring `Inner`'s mutex so
        // Rust's reverse drop order always drops the `MutexGuard` before `FrameResolve::drop` if
        // encoding ever unwinds, and finish the command encoder after unlocking.
        let mut resolved = FrameResolve::empty(self.clone());
        let flush = {
            let mut inner = self.0.lock().unwrap_or_else(|e| e.into_inner());
            if inner.defer_resolve && front_deferred_ready(&inner) {
                let mut encoder =
                    inner
                        .device
                        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                            label: Some("gpu time metal resolve"),
                        });
                encode_ready_deferred(&mut inner, &mut encoder, &mut resolved);
                Some((inner.queue.clone(), encoder))
            } else {
                None
            }
        };
        if let Some((queue, encoder)) = flush {
            let cmd = encoder.finish();
            {
                let _g = crate::lost::guard(crate::lost::Op::QueueSubmit);
                queue.submit([cmd]);
            }
            resolved.map();
        }
        let mut inner = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let mut passes = std::mem::take(&mut inner.scratch_passes);
        let mut ticks = std::mem::take(&mut inner.scratch_ticks);
        while let Some(front) = inner.pending.front() {
            let ready = [front.render, front.present]
                .into_iter()
                .flatten()
                .all(|i| {
                    let s = inner.slots[i].state.load(Ordering::Acquire);
                    s != MAPPING && s != RESOLVING
                });
            if !ready {
                break;
            }
            let frame_slots = inner.pending.pop_front().unwrap();
            let period = inner.period;
            passes.clear();
            ticks.clear();
            let mut valid = true;
            for i in [frame_slots.render, frame_slots.present]
                .into_iter()
                .flatten()
            {
                let slot = &mut inner.slots[i];
                let state = slot.state.load(Ordering::Acquire);
                if state == MAPPED {
                    let n = 2 * slot.passes.len() as u64 * u64::from(wgpu::QUERY_SIZE);
                    if !slot.overflow
                        && let Ok(data) = slot.readback.get_mapped_range(..n)
                    {
                        passes.extend_from_slice(&slot.passes);
                        ticks.extend(
                            data.as_chunks::<8>()
                                .0
                                .iter()
                                .map(|b| u64::from_le_bytes(*b)),
                        );
                    } else {
                        valid = false;
                    }
                    slot.readback.unmap();
                } else {
                    valid = false;
                }
                slot.reset();
            }
            match valid.then(|| frame_of(&passes, &ticks, period)).flatten() {
                Some(f) => out.push(f),
                None => inner.untimed += 1,
            }
        }
        inner.scratch_passes = passes;
        inner.scratch_ticks = ticks;
    }

    /// Frames not timed so far.
    pub fn untimed(&self) -> u64 {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).untimed
    }
}

fn front_deferred_ready(inner: &Inner) -> bool {
    inner.deferred.front().is_some_and(|front| {
        [front.render, front.present]
            .into_iter()
            .flatten()
            .all(|i| inner.slots[i].state.load(Ordering::Acquire) == GPU_DONE)
    })
}

fn encode_frame_resolve(
    inner: &mut Inner,
    frame: PendingFrame,
    encoder: &mut wgpu::CommandEncoder,
    resolved: &mut FrameResolve,
) {
    // Register ownership in `pending` and `resolved` BEFORE calling fallible encoder methods so a
    // panic partway through encoding still releases every slot in `FrameResolve::drop`.
    inner.pending.push_back(frame);
    resolved.push_frame(frame);
    for i in [frame.render, frame.present].into_iter().flatten() {
        let slot = &mut inner.slots[i];
        let n = 2 * slot.passes.len() as u32;
        let bytes = u64::from(n) * u64::from(wgpu::QUERY_SIZE);
        slot.use_state = UseState::Pending;
        slot.state.store(RESOLVING, Ordering::Release);
        resolved.push_map(i, bytes);
        encoder.resolve_query_set(
            &slot.set,
            slot.base_query..slot.base_query + n,
            &slot.resolve,
            0,
        );
        encoder.copy_buffer_to_buffer(&slot.resolve, 0, &slot.readback, 0, bytes);
    }
}

fn encode_ready_deferred(
    inner: &mut Inner,
    encoder: &mut wgpu::CommandEncoder,
    resolved: &mut FrameResolve,
) {
    while front_deferred_ready(inner) {
        let frame = inner.deferred.pop_front().unwrap();
        encode_frame_resolve(inner, frame, encoder, resolved);
    }
}

/// A frame's time from its passes' stages and their timestamps (start and end, a pass's pair);
/// none if a timestamp is missing, a Metal counter error sentinel (`u64::MAX`), or out of order.
fn frame_of(passes: &[Stage], ticks: &[u64], period: f64) -> Option<FrameGpu> {
    let d = |t: u64| Duration::from_secs_f64(t as f64 * period * 1e-9);
    let mut f = FrameGpu::default();
    let (mut first, mut last) = (u64::MAX, 0);
    for (stage, t) in passes.iter().zip(ticks.as_chunks::<2>().0) {
        let [start, end] = *t;
        if start == 0 || start == u64::MAX || end == u64::MAX || end < start {
            return None;
        }
        f.stages[*stage as usize] += d(end - start);
        f.passes[*stage as usize] += 1;
        first = first.min(start);
        last = last.max(end);
    }
    f.span = d(last.saturating_sub(first));
    Some(f)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Minimal pipeline that draws one fullscreen triangle so Apple Metal executes vertex and
    /// fragment stages and records `StartOfVertex` / `EndOfFragment` timestamps.
    fn dummy_draw_pipeline(device: &wgpu::Device) -> wgpu::RenderPipeline {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("gpu time test"),
            source: wgpu::ShaderSource::Wgsl(
                "@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {\n\
                 let q = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));\n\
                 return vec4<f32>(q * 2.0 - 1.0, 0.0, 1.0);\n\
                 }\n\
                 @fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(0.0, 0.0, 0.0, 1.0); }\n"
                    .into(),
            ),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("gpu time test"),
            bind_group_layouts: &[],
            immediate_size: 0,
        });
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("gpu time test"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        })
    }

    /// Drains all timed frames after submission, including Metal's two-phase deferred resolve.
    fn collect_all(device: &wgpu::Device, timer: &GpuTimer) -> Vec<FrameGpu> {
        let mut frames = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let _ = device.poll(wgpu::PollType::wait_indefinitely());
            frames.extend(timer.collect());
            let idle = {
                let inner = timer.0.lock().unwrap_or_else(|e| e.into_inner());
                inner.deferred.is_empty() && inner.pending.is_empty()
            };
            if idle || std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        frames
    }

    #[test]
    fn a_frame_sums_its_passes_by_stage() {
        let passes = [Stage::Scene, Stage::EfbCopy, Stage::Scene, Stage::Xfb];
        let ticks = [100, 300, 300, 350, 400, 1000, 1000, 1100];
        let f = frame_of(&passes, &ticks, 1.0).unwrap();
        let ns = Duration::from_nanos;
        assert_eq!(f.stage(Stage::Scene), ns(800));
        assert_eq!(f.stage(Stage::EfbCopy), ns(50));
        assert_eq!(f.stage(Stage::Xfb), ns(100));
        assert_eq!(f.passes, [2, 1, 1, 0, 0]);
        assert_eq!(f.busy(), ns(950));
        assert_eq!(f.span, ns(1000));
        // A missing, error-sentinel, or backwards timestamp: no frame.
        assert!(frame_of(&passes[..1], &[0, 10], 1.0).is_none());
        assert!(frame_of(&passes[..1], &[u64::MAX, u64::MAX], 1.0).is_none());
        assert!(frame_of(&passes[..1], &[10, u64::MAX], 1.0).is_none());
        assert!(frame_of(&passes[..1], &[20, 10], 1.0).is_none());
    }

    /// An in-flight `RenderSlot` is isolated from concurrent `end_frame` calls on the presenting
    /// thread until `RenderSlot::finish` hands it off, and then pairs cleanly with `end_frame`.
    #[test]
    fn end_frame_does_not_resolve_in_flight_render_slot() {
        let Some((device, queue)) = crate::testing::device(crate::testing::FeatureSet::Player)
        else {
            return;
        };
        let Some(timer) = GpuTimer::new(&device, &queue) else {
            return;
        };
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gpu time test"),
            size: wgpu::Extent3d {
                width: 4,
                height: 4,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = target.create_view(&Default::default());
        let pipeline = dummy_draw_pipeline(&device);
        let run_pass = |time: &Option<PassTime>| {
            let mut encoder = device.create_command_encoder(&Default::default());
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("test"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    timestamp_writes: writes(time),
                    ..Default::default()
                });
                pass.set_pipeline(&pipeline);
                pass.draw(0..3, 0..1);
            }
            queue.submit([encoder.finish()]);
        };

        // Start a render frame (pass allocated, NOT yet submitted/finished).
        let mut render_slot = timer.begin_render_slot();
        let scene_time = render_slot.pass(Stage::Scene);
        assert!(scene_time.is_some());

        // Presenting thread calls `end_frame` with its own Present pass while the render frame is
        // still recording: must NOT resolve the unwritten `scene_time` slot!
        let present0 = timer.pass(Stage::Present);
        run_pass(&present0);
        timer.end_frame(&device, &queue);

        // Now the render thread submits its Scene pass and finishes the slot.
        run_pass(&scene_time);
        render_slot.finish();

        // Next presented frame pairs with the finished render slot.
        let present1 = timer.pass(Stage::Present);
        run_pass(&present1);
        timer.end_frame(&device, &queue);

        let frames = collect_all(&device, &timer);
        assert_eq!(timer.untimed(), 0, "unexpected untimed frames");
        assert_eq!(frames.len(), 2, "expected two timed frames");
        assert_eq!(frames[0].passes[Stage::Scene as usize], 0);
        assert_eq!(frames[0].passes[Stage::Present as usize], 1);
        assert_eq!(frames[1].passes[Stage::Scene as usize], 1);
        assert_eq!(frames[1].passes[Stage::Present as usize], 1);
    }

    /// `end_frame_into` resolves queries inside a caller's shared command encoder, and `map()`
    /// reads them back cleanly once submitted.
    #[test]
    fn end_frame_into_resolves_in_shared_encoder() {
        let Some((device, queue)) = crate::testing::device(crate::testing::FeatureSet::Player)
        else {
            return;
        };
        let Some(timer) = GpuTimer::new(&device, &queue) else {
            return;
        };
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gpu time shared encoder test"),
            size: wgpu::Extent3d {
                width: 4,
                height: 4,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = target.create_view(&Default::default());
        let pipeline = dummy_draw_pipeline(&device);
        let mut encoder = device.create_command_encoder(&Default::default());
        let present = timer.pass(Stage::Present);
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("present"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                timestamp_writes: writes(&present),
                ..Default::default()
            });
            pass.set_pipeline(&pipeline);
            pass.draw(0..3, 0..1);
        }
        let resolved = timer.end_frame_into(&mut encoder);
        assert!(resolved.has_work());
        queue.submit([encoder.finish()]);
        resolved.map();
        let frames = collect_all(&device, &timer);
        assert_eq!(timer.untimed(), 0);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].passes[Stage::Present as usize], 1);
    }

    #[test]
    fn discard_render_prevents_unshown_frame_from_pairing_with_next_present() {
        let Some((device, queue)) = crate::testing::device(crate::testing::FeatureSet::Player)
        else {
            return;
        };
        let Some(timer) = GpuTimer::new(&device, &queue) else {
            return;
        };
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gpu time discard test"),
            size: wgpu::Extent3d {
                width: 4,
                height: 4,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = target.create_view(&Default::default());
        let pipeline = dummy_draw_pipeline(&device);
        let draw_pass = |enc: &mut wgpu::CommandEncoder, label: &str, p: &Option<PassTime>| {
            let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some(label),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                timestamp_writes: writes(p),
                ..Default::default()
            });
            rp.set_pipeline(&pipeline);
            rp.draw(0..3, 0..1);
        };
        // Simulate an unshown warm-up render frame (2 scene passes), then discard it.
        let mut unshown = timer.begin_render_slot();
        let mut enc = device.create_command_encoder(&Default::default());
        for _ in 0..2 {
            let p = unshown.pass(Stage::Scene);
            draw_pass(&mut enc, "unshown scene", &p);
        }
        queue.submit([enc.finish()]);
        unshown.finish();
        timer.discard_render();

        // Now render and present a real frame with 1 scene pass + 1 present pass.
        let mut shown = timer.begin_render_slot();
        let mut enc = device.create_command_encoder(&Default::default());
        {
            let p = shown.pass(Stage::Scene);
            draw_pass(&mut enc, "shown scene", &p);
        }
        queue.submit([enc.finish()]);
        shown.finish();

        let mut present_enc = device.create_command_encoder(&Default::default());
        {
            let p = timer.pass(Stage::Present);
            draw_pass(&mut present_enc, "present", &p);
        }
        let resolved = timer.end_frame_into(&mut present_enc);
        queue.submit([present_enc.finish()]);
        resolved.map();
        let frames = collect_all(&device, &timer);
        assert_eq!(frames.len(), 1);
        assert_eq!(
            frames[0].passes[Stage::Scene as usize],
            1,
            "present must pair with the shown frame (1 scene pass), not the discarded unshown frame (2 scene passes)"
        );
        assert_eq!(frames[0].passes[Stage::Present as usize], 1);

        // Multi-image batch: 2 scene passes queued first (older unshown image), then 1 scene pass
        // queued second (newest shown image). `discard_oldest_render` must drop the older slot.
        let mut older = timer.begin_render_slot();
        let mut enc = device.create_command_encoder(&Default::default());
        for _ in 0..2 {
            let p = older.pass(Stage::Scene);
            draw_pass(&mut enc, "older unshown", &p);
        }
        queue.submit([enc.finish()]);
        older.finish();

        let mut newest = timer.begin_render_slot();
        let mut enc = device.create_command_encoder(&Default::default());
        {
            let p = newest.pass(Stage::Scene);
            draw_pass(&mut enc, "newest shown", &p);
        }
        queue.submit([enc.finish()]);
        newest.finish();

        timer.discard_oldest_render();

        let mut present_enc = device.create_command_encoder(&Default::default());
        {
            let p = timer.pass(Stage::Present);
            draw_pass(&mut present_enc, "present 2", &p);
        }
        let resolved = timer.end_frame_into(&mut present_enc);
        queue.submit([present_enc.finish()]);
        resolved.map();
        let frames = collect_all(&device, &timer);
        assert_eq!(frames.len(), 1);
        assert_eq!(
            frames[0].passes[Stage::Scene as usize],
            1,
            "discard_oldest_render must drop the older 2-pass slot and keep the newest 1-pass slot"
        );
    }

    /// Exercises the Metal two-phase deferred resolve path on every backend: frame 0 defers until
    /// GPU completion, frame 1 piggybacks frame 0's resolve onto its encoder, and both frames drain
    /// in FIFO order with zero untimed frames.
    #[test]
    fn deferred_resolve_piggybacks_and_drains_in_order() {
        let Some((device, queue)) = crate::testing::device(crate::testing::FeatureSet::Player)
        else {
            return;
        };
        let Some(timer) = GpuTimer::new(&device, &queue) else {
            return;
        };
        timer.0.lock().unwrap().defer_resolve = true;
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gpu time deferred test"),
            size: wgpu::Extent3d {
                width: 4,
                height: 4,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = target.create_view(&Default::default());
        let pipeline = dummy_draw_pipeline(&device);
        let submit_present = |n_passes: usize| {
            let mut enc = device.create_command_encoder(&Default::default());
            for _ in 0..n_passes {
                let p = timer.pass(Stage::Present);
                let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("deferred present"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    timestamp_writes: writes(&p),
                    ..Default::default()
                });
                rp.set_pipeline(&pipeline);
                rp.draw(0..3, 0..1);
            }
            let resolved = timer.end_frame_into(&mut enc);
            assert!(resolved.has_work());
            queue.submit([enc.finish()]);
            resolved.map();
        };

        submit_present(1);
        let _ = device.poll(wgpu::PollType::wait_indefinitely());
        // Frame 1 piggybacks frame 0's resolve into frame 1's encoder.
        submit_present(2);
        let frames = collect_all(&device, &timer);
        assert_eq!(timer.untimed(), 0);
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].passes[Stage::Present as usize], 1);
        assert_eq!(frames[1].passes[Stage::Present as usize], 2);
    }

    /// Dropping an unmapped `FrameResolve` removes its `RESOLVING` entry from `pending` and frees
    /// its slot, and an in-flight `RESOLVING` frame blocks later frames from overtaking it in FIFO
    /// order until it maps and finishes.
    #[test]
    fn frame_resolve_drop_cleans_pending_and_resolving_preserves_fifo_order() {
        let Some((device, queue)) = crate::testing::device(crate::testing::FeatureSet::Player)
        else {
            return;
        };
        let Some(timer) = GpuTimer::new(&device, &queue) else {
            return;
        };
        timer.0.lock().unwrap().defer_resolve = false;
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gpu time fifo test"),
            size: wgpu::Extent3d {
                width: 4,
                height: 4,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = target.create_view(&Default::default());
        let pipeline = dummy_draw_pipeline(&device);
        // Submit each frame's render passes and wait for GPU completion before encoding its
        // separate resolve encoder so immediate-resolve (`defer_resolve = false`) also reads valid
        // counter samples on Metal, while still exercising `FrameResolve` drop cleanup and
        // `RESOLVING` FIFO ordering across all backends.
        let encode_frame = |n_passes: usize| {
            let mut render_enc = device.create_command_encoder(&Default::default());
            for _ in 0..n_passes {
                let p = timer.pass(Stage::Present);
                let mut rp = render_enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("fifo present"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    timestamp_writes: writes(&p),
                    ..Default::default()
                });
                rp.set_pipeline(&pipeline);
                rp.draw(0..3, 0..1);
            }
            queue.submit([render_enc.finish()]);
            let _ = device.poll(wgpu::PollType::wait_indefinitely());
            let mut resolve_enc = device.create_command_encoder(&Default::default());
            let resolved = timer.end_frame_into(&mut resolve_enc);
            (resolve_enc.finish(), resolved)
        };

        // Dropping an unmapped `FrameResolve` must leave `pending` empty and all slots reusable.
        let (_abandoned_cmd, abandoned) = encode_frame(1);
        assert!(abandoned.has_work());
        drop(abandoned);
        {
            let inner = timer.0.lock().unwrap();
            assert!(inner.pending.is_empty());
        }

        // Unwinding while `resolved` is armed and `inner` is locked must not deadlock
        // `FrameResolve::drop`, and must still clean up `pending` and free the slot.
        let unwind_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut resolved = FrameResolve::empty(timer.clone());
            let mut inner = timer.0.lock().unwrap();
            let slot = inner.take_free().expect("free slot");
            inner.slots[slot].passes.push(Stage::Present);
            let frame = PendingFrame {
                render: None,
                present: Some(slot),
            };
            inner.pending.push_back(frame);
            resolved.push_frame(frame);
            resolved.push_map(slot, 16);
            panic!("simulated encode unwind");
        }));
        assert!(unwind_res.is_err());
        {
            let inner = timer.0.lock().unwrap_or_else(|e| e.into_inner());
            assert!(inner.pending.is_empty());
        }

        // Encode frame 0 (1 pass) and frame 1 (2 passes), submit and map frame 1 BEFORE frame 0.
        // Frame 1 must NOT overtake frame 0 in `collect()`, and once frame 0 submits & maps both
        // frames drain in strict FIFO order [1 pass, 2 passes].
        let (cmd0, res0) = encode_frame(1);
        let (cmd1, res1) = encode_frame(2);
        queue.submit([cmd1]);
        res1.map();
        let _ = device.poll(wgpu::PollType::wait_indefinitely());
        assert!(
            timer.collect().is_empty(),
            "frame 1 must wait behind frame 0 while frame 0 is still RESOLVING"
        );
        queue.submit([cmd0]);
        res0.map();
        let frames = collect_all(&device, &timer);
        assert_eq!(timer.untimed(), 0);
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].passes[Stage::Present as usize], 1);
        assert_eq!(frames[1].passes[Stage::Present as usize], 2);
    }
}
