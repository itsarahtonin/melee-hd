// SPDX-License-Identifier: GPL-3.0-or-later

//! The renderer on threads of its own. The game thread keeps the GX state and sends what each
//! draw and copy needs: the state's changes since the last, the vertices, and the memory the
//! textures read. Transform threads, each with a copy of the state kept by those changes, share
//! the draws out: each decodes, transforms and builds its own draws' vertices (`build`), and a
//! renderer on another thread, with a copy of its own, draws them in order. So the game runs
//! on while it draws, at most `AHEAD` frames behind ([`Threaded::spawn`]), or they all work at
//! once on a frame that is done when the stream's copy to the XFB returns
//! ([`Threaded::spawn_synced`]): no frame later, in less time than one thread takes.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, mpsc};

use rustc_hash::FxHashMap;

use melee_gx::{Delta, Draw, Memory, Sink, State, vertex, xform};

use crate::mesh::Mesh;
use crate::{
    Built, Frame, Renderer, Scratch, bits, build, copy, hash_bytes, sampled_image, texture_maps,
};

/// How many frames the game may run ahead of the renderer.
const AHEAD: u64 = 2;

/// Draws and copies sent before the threads take them, in order.
const BATCH: usize = 64;

/// Draw calls the render thread queues before it flushes them (when transforming on the CPU).
const FLUSH_AT: usize = 160;

/// Recycled `Packets` batches kept in flight back to the stream thread.
const SPARE_BATCHES: usize = 8;
/// Capacity caps applied when recycling a batch so a one-off burst never ratchets allocation size.
const MAX_SPARE_DATA: usize = 64 * 1024;
const MAX_SPARE_PACKETS: usize = 512;
const MAX_SPARE_DELTA: usize = 4096;
const MAX_SPARE_TMEM: usize = 256;
const MAX_SPARE_TMEM_BYTES: usize = 64 * 1024;

/// Residency budget for texture source snapshots retained on the render thread (`Held`).
const HELD_MEMORY_BUDGET: usize = 32 << 20;

enum Packet {
    /// The state's changes, in the batch's `delta`.
    Changes(Changes),
    /// Memory a texture reads, by its address, and its hash (`hash_bytes`).
    Memory(u32, Arc<[u8]>, u64),
    /// Evicts a single cached source snapshot `(address, length)` when over `HELD_MEMORY_BUDGET`.
    EvictMemory(u32, u32),
    /// Bytes of a vertex array, from its address: the transform threads fetch draws'
    /// vertices from them.
    Array(u32, Arc<[u8]>),
    /// A draw, its vertices at `data` in the batch's, fetched (`vertex::fetch`) or as the
    /// stream has them, for the transform threads to fetch from the arrays sent. Built by
    /// transform thread `worker`.
    Draw {
        primitive: u8,
        vat: u8,
        count: u16,
        data: std::ops::Range<usize>,
        fetched: bool,
        worker: u8,
    },
    /// A mesh drawn (the fast renderer's display list, decoded once), built by transform
    /// thread `worker`.
    Mesh {
        mesh: Arc<Mesh>,
        worker: u8,
    },
    /// A mesh drawn with its vertices transformed on the GPU (F3): transform thread `worker`
    /// hands on the normals the draws before left.
    GpuMesh {
        mesh: Arc<Mesh>,
        worker: u8,
    },
    Copy(u32),
    /// Memory copies went to that the game has written over since (copy::Footprints).
    Forget(copy::Gone),
    /// Memory that holds other bytes from now on (`Sink::forget_memory`).
    ForgetMemory(u32, u32),
    /// The EFB made again at a scale and width, and cleared (`Renderer::resize_efb`): with
    /// [`crate::initial_clear_state`] when `clear_default` is set (leaving the render thread's
    /// persistent GX state untouched), or with the render thread's state otherwise.
    Resize {
        scale: u32,
        width: u32,
        clear_default: bool,
    },
    /// The copy formats also handed back to the host from now on
    /// (`Renderer::copies_to_memory`).
    CopiesToMemory(Vec<u32>),
    /// The end of a warm-up (`Renderer::finish_specialized`), signalled when done.
    FinishSpecialized(mpsc::Sender<()>),
    /// Textures to make before they're drawn (`Renderer::prepare_textures`), signalled with
    /// how many were made.
    Prepare(Vec<crate::TexturePrep>, mpsc::Sender<usize>),
}

/// A batch of packets, its draws' vertices and the state's changes, which every thread reads.
#[derive(Default)]
struct Packets {
    packets: Vec<Packet>,
    data: Vec<u8>,
    delta: Delta,
}

impl Packets {
    /// Clears packets and trims oversized capacities before returning the batch to the stream
    /// thread so inner `Arc`s drop immediately and one-off bursts do not ratchet memory.
    fn clear_for_reuse(&mut self) {
        self.packets.clear();
        if self.packets.capacity() > MAX_SPARE_PACKETS {
            self.packets.shrink_to(MAX_SPARE_PACKETS);
        }
        self.data.clear();
        if self.data.capacity() > MAX_SPARE_DATA {
            self.data.shrink_to(MAX_SPARE_DATA);
        }
        self.delta.bp.clear();
        if self.delta.bp.capacity() > MAX_SPARE_DELTA {
            self.delta.bp.shrink_to(MAX_SPARE_DELTA);
        }
        self.delta.cp.clear();
        if self.delta.cp.capacity() > MAX_SPARE_DELTA {
            self.delta.cp.shrink_to(MAX_SPARE_DELTA);
        }
        self.delta.xf.clear();
        if self.delta.xf.capacity() > MAX_SPARE_DELTA {
            self.delta.xf.shrink_to(MAX_SPARE_DELTA);
        }
        self.delta.tmem.clear();
        if self.delta.tmem.capacity() > MAX_SPARE_TMEM {
            self.delta.tmem.shrink_to(MAX_SPARE_TMEM);
        }
        self.delta.tmem_bytes.clear();
        if self.delta.tmem_bytes.capacity() > MAX_SPARE_TMEM_BYTES {
            self.delta.tmem_bytes.shrink_to(MAX_SPARE_TMEM_BYTES);
        }
        self.delta.bp_mask = None;
        self.delta.tev = None;
    }
}

/// Where one change of the state is in its batch's `delta`.
struct Changes {
    bp: std::ops::Range<usize>,
    bp_mask: Option<u32>,
    cp: std::ops::Range<usize>,
    xf: std::ops::Range<usize>,
    tmem: std::ops::Range<usize>,
    tev: Option<[[u32; 4]; 4]>,
}

impl Changes {
    /// The registers building draws reads, as the game thread's state changed them: the BP,
    /// CP and XF (not the TEV colors or texture memory).
    fn apply_registers(&self, delta: &Delta, state: &mut State) {
        for &(reg, v) in &delta.bp[self.bp.clone()] {
            state.bp[reg as usize] = v;
        }
        if let Some(mask) = self.bp_mask {
            state.set_bp_mask(mask);
        }
        for &(reg, v) in &delta.cp[self.cp.clone()] {
            state.cp[reg as usize] = v;
        }
        for &(addr, v) in &delta.xf[self.xf.clone()] {
            state.xf[addr as usize] = v;
        }
    }

    /// All of the change, as `State::apply` makes it.
    fn apply(&self, delta: &Delta, state: &mut State) {
        self.apply_registers(delta, state);
        if let Some([cra, cbg, kra, kbg]) = self.tev {
            (
                state.color_ra,
                state.color_bg,
                state.konst_ra,
                state.konst_bg,
            ) = (cra, cbg, kra, kbg);
        }
        for (at, range) in &delta.tmem[self.tmem.clone()] {
            let bytes = &delta.tmem_bytes[range.clone()];
            state.tmem[*at as usize..*at as usize + bytes.len()].copy_from_slice(bytes);
        }
    }
}

type Batch = Arc<Packets>;

/// What one copy to a texture wrote: each row's address and bytes.
type CopyRows = Vec<(u32, Vec<u8>)>;

/// Frames the render thread has finished, and what its copies to textures wrote to memory
/// that the game thread hasn't taken yet, by which copy it was (counting from 0), paired under
/// the same lock with the completed copy watermark so `take_written` never drains a `before`
/// snapshot ahead of its rows.
#[derive(Default)]
struct Done {
    frames: Mutex<u64>,
    cond: Condvar,
    written: Mutex<(Vec<(u64, CopyRows)>, u64)>,
}

/// A transform thread, and where its batches go.
struct Worker {
    tx: mpsc::Sender<Batch>,
    thread: std::thread::JoinHandle<()>,
}

/// Game-thread mirror of an EFB-to-texture copy kept on the GPU (`Renderer::gpu_copies`), used
/// by [`Threaded::send_textures`] to skip reading and hashing mutable backing memory that the
/// render thread will satisfy directly from the GPU copy.
#[derive(Clone, Copy)]
struct TrackedGpuCopy {
    copy: u64,
    format: u32,
    width: u32,
    height: u32,
    footprint: copy::Footprint,
    last_used: u64,
}

/// A `Renderer` on its own threads, as a sink for the game thread's GX stream.
pub struct Threaded {
    tx: Option<mpsc::Sender<Batch>>,
    spare_batches: mpsc::Receiver<Packets>,
    workers: Vec<Worker>,
    render: Option<std::thread::JoinHandle<Renderer>>,
    batch: Packets,
    /// Recycled batches reused via `spare_batches` (tests).
    #[cfg(test)]
    pub(crate) recycled_batches: u64,
    /// The vertices given to each transform thread in this batch, to share them out evenly.
    load: Vec<u32>,
    /// How many frames the game may run ahead of the renderer.
    ahead: u64,
    /// The frames the renderer finished, as it hands them over.
    finished: mpsc::Receiver<Frame>,
    /// Hashes of the memory textures read this frame, so each range hashes once a frame.
    hashes: FxHashMap<(u32, u32), u64>,
    /// Hashes of ranges the host holds as they are, which never change.
    stable: FxHashMap<(u32, u32), u64>,
    /// What the render thread holds of each range: `(hash, last_use_seq)`.
    held: FxHashMap<(u32, u32), (u64, u64)>,
    /// LRU eviction order of `held` entries (`(range, seq)`), compacted periodically.
    held_order: VecDeque<((u32, u32), u64)>,
    /// Total source snapshot bytes currently tracked in `held`.
    held_bytes: usize,
    /// Monotonic sequence counter for `held` LRU ordering.
    held_seq: u64,
    /// Maximum source snapshot bytes retained in `held` before emitting `Packet::EvictMemory`.
    held_budget: usize,
    /// How much of each vertex array, by its address, the transform threads hold.
    arrays: FxHashMap<u32, u32>,
    done: Arc<Done>,
    frames: u64,
    /// Where copies went: this thread reads the game's memory, the renderer can't.
    footprints: copy::Footprints,
    /// Conservative game-thread mirror of `Renderer::gpu_copies`.
    gpu_copies: FxHashMap<u32, TrackedGpuCopy>,
    /// Conservative game-thread mirror of `Renderer::on_cpu` (`address -> (footprint, copy)`).
    on_cpu: FxHashMap<u32, (copy::Footprint, u64)>,
    /// Scratch buffer reused across mutable texture reads in `send_textures`.
    texture_scratch: Vec<u8>,
    /// Copies to textures sent.
    copies: u64,
    /// Whether to capture pre-copy memory snapshots for `Written::before` (opt-in; production
    /// callers only read `Written::address` and `Written::bytes`).
    keep_before: bool,
    /// The memory under each copy the renderer encodes into memory, as the copy found it, by
    /// which copy it is: its first byte's physical address and the bytes to its last.
    before: VecDeque<(u64, u32, Vec<u8>)>,
    /// Recycled backing buffers popped from `before` so steady-state EFB copies make zero
    /// per-copy heap allocations.
    spare_before: Vec<Vec<u8>>,
    /// Copy formats also written back to memory (`Renderer::copies_to_memory`).
    copies_to_memory: Vec<u32>,
    /// Current normalized EFB dimensions mirrored from the render thread so a no-op resize does
    /// not discard copy tracking while the render thread keeps its existing EFB copies.
    efb_scale: u32,
    efb_width: u32,
    /// Whether meshes are drawn with their vertices transformed on the GPU
    /// (`Renderer::gpu_transforms`).
    gpu_transforms: bool,
    /// How long the last frame's end waited for the renderer.
    waited: std::time::Duration,
}

/// How many transform threads share the draws out: a quarter of the processor's threads, from
/// one to four (`MELEE_GPU_WORKERS` sets it).
fn worker_count() -> usize {
    std::env::var("MELEE_GPU_WORKERS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or_else(|| {
            std::thread::available_parallelism().map_or(2, |n| (n.get() / 4).clamp(1, 4))
        })
        .clamp(1, 16)
}

impl Threaded {
    /// The renderer on its threads, the game up to `AHEAD` frames ahead of it.
    pub fn spawn(renderer: Renderer) -> Self {
        Self::spawn_ahead(renderer, AHEAD)
    }

    /// The renderer on its threads, each frame done when the stream's copy to the XFB returns.
    pub fn spawn_synced(renderer: Renderer) -> Self {
        Self::spawn_ahead(renderer, 0)
    }

    fn spawn_ahead(mut renderer: Renderer, ahead: u64) -> Self {
        renderer.track_copies = false;
        let gpu_transforms = renderer.gpu_transforms;
        let copies_to_memory = renderer.copies_to_memory.clone();
        let on_cpu = renderer.on_cpu.clone();
        let footprints = std::mem::take(&mut renderer.footprints);
        let frames = renderer.frame;
        let gpu_copies: FxHashMap<u32, TrackedGpuCopy> = renderer
            .gpu_copies
            .iter()
            .map(|(&addr, c)| {
                let slot = c.scaled.map(|(s, _)| s).or(c.id);
                let last_used = slot
                    .and_then(|id| renderer.textures.get(id as usize))
                    .and_then(Option::as_ref)
                    .map_or(0, |e| e.last_used);
                (
                    addr,
                    TrackedGpuCopy {
                        copy: c.copy,
                        format: c.format,
                        width: c.width,
                        height: c.height,
                        footprint: c.footprint,
                        last_used,
                    },
                )
            })
            .collect();
        let efb_scale = renderer.scale;
        let efb_width = renderer.width;
        // Both threads number the copies to textures as the renderer does (copy::Gone).
        let copies = renderer.copies_made;
        renderer.flush_at = std::env::var("MELEE_GPU_FLUSH_AT")
            .ok()
            .and_then(|v| v.parse().ok())
            .or_else(|| (!gpu_transforms).then_some(FLUSH_AT))
            .filter(|&n| n > 0);
        // The flushes encoded and submitted on a thread of their own, while the render thread
        // records the next, where the processor runs four threads or more at once (on two cores
        // the thread costs more than it saves); `MELEE_GPU_SUBMIT` 1 or 0 says so either way.
        let submit = match std::env::var("MELEE_GPU_SUBMIT").as_deref() {
            Ok("0") => false,
            Ok("1") => true,
            _ => std::thread::available_parallelism().is_ok_and(|n| n.get() >= 4),
        };
        if submit {
            renderer.queue.start();
        }
        let (frames_tx, finished) = mpsc::channel();
        renderer.on_frame(move |f| {
            let _ = frames_tx.send(f);
        });
        let (tx, rx) = mpsc::channel();
        let (spare_batches_tx, spare_batches) = mpsc::sync_channel(SPARE_BATCHES);
        let done = Arc::new(Done {
            frames: Mutex::new(frames),
            written: Mutex::new((Vec::new(), copies)),
            ..Done::default()
        });
        let renderer_done = done.clone();
        let mut workers = Vec::new();
        let mut results = Vec::new();
        for k in 0..worker_count() {
            let (batch_tx, batch_rx) = mpsc::channel();
            let (built_tx, built_rx) = mpsc::channel();
            let (spare_tx, spare_rx) = mpsc::channel();
            let thread = std::thread::Builder::new()
                .name(format!("transform {k}"))
                .spawn(move || work(k as u8, &batch_rx, &built_tx, &spare_rx))
                .expect("a transform thread");
            workers.push(Worker {
                tx: batch_tx,
                thread,
            });
            results.push((built_rx, spare_tx));
        }
        let render = std::thread::Builder::new()
            .name("render".to_owned())
            .spawn(move || {
                run(
                    renderer,
                    &rx,
                    &results,
                    &spare_batches_tx,
                    &renderer_done,
                    copies,
                )
            })
            .expect("the render thread");
        let n = workers.len();
        Self {
            tx: Some(tx),
            spare_batches,
            workers,
            render: Some(render),
            batch: Packets::default(),
            #[cfg(test)]
            recycled_batches: 0,
            load: vec![0; n],
            ahead,
            finished,
            hashes: FxHashMap::default(),
            stable: FxHashMap::default(),
            held: FxHashMap::default(),
            held_order: VecDeque::new(),
            held_bytes: 0,
            held_seq: 0,
            held_budget: HELD_MEMORY_BUDGET,
            arrays: FxHashMap::default(),
            done,
            frames,
            footprints,
            gpu_copies,
            on_cpu,
            texture_scratch: Vec::new(),
            copies,
            keep_before: false,
            before: VecDeque::new(),
            spare_before: Vec::new(),
            copies_to_memory,
            efb_scale,
            efb_width,
            gpu_transforms,
            waited: std::time::Duration::ZERO,
        }
    }

    /// Enables or disables capturing pre-copy memory snapshots in `Written::before`.
    pub fn set_keep_before(&mut self, keep: bool) {
        self.keep_before = keep;
        if !keep {
            self.before.clear();
        }
    }

    fn send(&mut self) {
        if self.batch.packets.is_empty() {
            return;
        }
        let next = match self.spare_batches.try_recv() {
            Ok(p) => {
                #[cfg(test)]
                {
                    self.recycled_batches += 1;
                }
                p
            }
            Err(_) => {
                // Cold-path fallback before recycled batches arrive: size to this batch's used
                // length (capped) rather than its capacity so a single burst never ratchets.
                let d = &self.batch.delta;
                Packets {
                    packets: Vec::with_capacity(BATCH + 8),
                    data: Vec::with_capacity(self.batch.data.len().min(MAX_SPARE_DATA)),
                    delta: Delta {
                        bp: Vec::with_capacity(d.bp.len().min(MAX_SPARE_DELTA)),
                        bp_mask: None,
                        cp: Vec::with_capacity(d.cp.len().min(MAX_SPARE_DELTA)),
                        xf: Vec::with_capacity(d.xf.len().min(MAX_SPARE_DELTA)),
                        tev: None,
                        tmem: Vec::with_capacity(d.tmem.len().min(MAX_SPARE_TMEM)),
                        tmem_bytes: Vec::with_capacity(
                            d.tmem_bytes.len().min(MAX_SPARE_TMEM_BYTES),
                        ),
                    },
                }
            }
        };
        let batch: Batch = Arc::new(std::mem::replace(&mut self.batch, next));
        self.load.fill(0);
        for w in &self.workers {
            w.tx.send(batch.clone())
                .expect("a transform thread stopped");
        }
        let tx = self.tx.as_ref().expect("the render thread finished");
        tx.send(batch).expect("the render thread stopped");
    }

    /// Stops the threads once they've drawn what was sent.
    fn stop(&mut self) -> Option<Renderer> {
        self.send();
        self.tx = None;
        for w in self.workers.drain(..) {
            drop(w.tx);
            w.thread.join().expect("a transform thread");
        }
        self.render
            .take()
            .map(|t| t.join().expect("the render thread"))
    }

    /// The frames the renderer finished since last asked.
    pub fn take_frames(&mut self) -> Vec<Frame> {
        self.finished.try_iter().collect()
    }

    /// Stops the threads once they've drawn what was sent, and gives the renderer back.
    pub fn into_renderer(mut self) -> Renderer {
        let mut r = self.stop().expect("the render thread");
        r.footprints = std::mem::take(&mut self.footprints);
        r.track_copies = true;
        r
    }

    /// The render thread's share of what it and this thread hold, gone once it has ended
    /// (tests).
    #[cfg(test)]
    pub(crate) fn render_share(&self) -> std::sync::Weak<impl Sized + use<>> {
        Arc::downgrade(&self.done)
    }

    /// Hands the threads what was queued, without waiting (tests).
    #[cfg(test)]
    pub(crate) fn send_now(&mut self) {
        self.send();
    }

    /// Capacity of the current staging batch's vertex data buffer (tests).
    #[cfg(test)]
    pub(crate) fn batch_data_capacity(&self) -> usize {
        self.batch.data.capacity()
    }

    /// Reserves `bytes` in the current staging batch's vertex data buffer (tests).
    #[cfg(test)]
    pub(crate) fn push_test_data(&mut self, bytes: usize) {
        self.batch.data.resize(bytes, 0xAB);
    }

    /// Number of texture ranges sent to the render thread via `Packet::Memory` (tests).
    #[cfg(test)]
    pub(crate) fn held_count(&self) -> usize {
        self.held.len()
    }

    /// Total source snapshot bytes currently tracked in `held` (tests).
    #[cfg(test)]
    pub(crate) fn held_bytes(&self) -> usize {
        self.held_bytes
    }

    /// Overrides the source snapshot residency budget (tests).
    #[cfg(test)]
    pub(crate) fn set_held_budget(&mut self, bytes: usize) {
        self.held_budget = bytes;
    }

    /// Makes the renderer's EFB `scale` times the console's tall and `width` wide, between
    /// frames, and clears it with `state` (`Renderer::resize_efb`): on the render thread, in
    /// its turn after what was sent before. Retained EFB copies stay resident at their recorded
    /// scale until overwritten.
    pub fn resize_efb(&mut self, state: &State, scale: u32, width: u32) {
        self.changes(state);
        self.batch.packets.push(Packet::Resize {
            scale,
            width,
            clear_default: false,
        });
        let (norm_scale, norm_width) = (scale.clamp(1, 8), width.max(1));
        if (norm_scale, norm_width) != (self.efb_scale, self.efb_width) {
            self.efb_scale = norm_scale;
            self.efb_width = norm_width;
        }
    }

    /// Makes the renderer's EFB `scale` times the console's tall and `width` wide before any
    /// frame has drawn, clearing it with [`crate::initial_clear_state`] on the render thread
    /// without mutating the render thread's persistent GX state.
    pub fn resize_efb_with_default_clear(&mut self, scale: u32, width: u32) {
        self.batch.packets.push(Packet::Resize {
            scale,
            width,
            clear_default: true,
        });
        let (norm_scale, norm_width) = (scale.clamp(1, 8), width.max(1));
        if (norm_scale, norm_width) != (self.efb_scale, self.efb_width) {
            self.efb_scale = norm_scale;
            self.efb_width = norm_width;
        }
    }

    /// Has the copies in `formats` also handed back to the host from the next copy on
    /// (`Renderer::copies_to_memory`), on the render thread in its turn.
    pub fn set_copies_to_memory(&mut self, formats: Vec<u32>) {
        self.copies_to_memory.clone_from(&formats);
        self.batch.packets.push(Packet::CopiesToMemory(formats));
    }

    /// Sends the transform threads what they don't hold of the arrays a draw's vertices (as
    /// the stream has them) read, so they fetch the vertices themselves: whether every array
    /// is in memory the host holds as it is (`Memory::view`), whose bytes never change.
    fn send_arrays(&mut self, state: &State, draw: &Draw<'_>, mem: &dyn Memory) -> bool {
        let mut all = true;
        let count = u32::from(draw.count);
        vertex::reach(&state.cp, draw.layout, count, draw.data, |_, base, len| {
            if !all {
                return;
            }
            let Some(bytes) = mem.view(base, len as usize) else {
                all = false;
                return;
            };
            let held = self.arrays.entry(base).or_insert(0);
            if *held < len {
                *held = len;
                self.batch.packets.push(Packet::Array(base, bytes.into()));
            }
        });
        all
    }

    fn changes(&mut self, state: &State) {
        let d = &mut self.batch.delta;
        let lens = [d.bp.len(), d.cp.len(), d.xf.len(), d.tmem.len()];
        state.take_delta_into(d);
        let changes = Changes {
            bp: lens[0]..d.bp.len(),
            bp_mask: d.bp_mask.take(),
            cp: lens[1]..d.cp.len(),
            xf: lens[2]..d.xf.len(),
            tmem: lens[3]..d.tmem.len(),
            tev: d.tev.take(),
        };
        if !(changes.bp.is_empty()
            && changes.bp_mask.is_none()
            && changes.cp.is_empty()
            && changes.xf.is_empty()
            && changes.tmem.is_empty()
            && changes.tev.is_none())
        {
            self.batch.packets.push(Packet::Changes(changes));
        }
    }
}

impl Sink for Threaded {
    fn tracks_changes(&self) -> bool {
        true
    }

    fn finish(&mut self) {
        self.stop();
    }

    fn draw(&mut self, state: &State, draw: &Draw<'_>, mem: &dyn Memory) {
        self.changes(state);
        let early_out = Self::draw_will_early_out(
            state,
            draw.count == 0,
            matches!(draw.primitive & 0xF8, 0x80 | 0x88 | 0x90 | 0x98 | 0xA0),
        );
        self.send_textures_for_draw(state, mem, !early_out);
        let worker = self.least_loaded(u32::from(draw.count));
        let start = self.batch.data.len();
        let fetched = draw.fetched || !self.send_arrays(state, draw, mem);
        if fetched && !draw.fetched {
            // Arrays the transform threads can't hold: fetched here.
            let count = u32::from(draw.count);
            vertex::fetch(
                &state.cp,
                draw.layout,
                count,
                draw.data,
                mem,
                &mut self.batch.data,
            );
        } else {
            self.batch.data.extend_from_slice(draw.data);
        }
        self.batch.packets.push(Packet::Draw {
            primitive: draw.primitive,
            vat: draw.vat,
            count: draw.count,
            data: start..self.batch.data.len(),
            fetched,
            worker,
        });
        if self.batch.packets.len() >= BATCH {
            self.send();
        }
    }

    /// Forgets what this thread kept of the range by address, so its bytes are hashed and
    /// sent again, and has the render thread forget what it kept.
    fn forget_memory(&mut self, start: u32, end: u32) {
        let flen = u64::from(end.saturating_sub(start));
        let keep =
            |&(a, len): &(u32, u32)| !crate::phys_ranges_overlap(a, u64::from(len), start, flen);
        self.stable.retain(|k, _| keep(k));
        self.hashes.retain(|k, _| keep(k));
        let held_bytes = &mut self.held_bytes;
        self.held.retain(|&k, _| {
            if keep(&k) {
                true
            } else {
                *held_bytes = held_bytes.saturating_sub(k.1 as usize);
                false
            }
        });
        self.arrays
            .retain(|&a, len| !crate::phys_ranges_overlap(a, u64::from(*len), start, flen));
        self.footprints.forget(start, end);
        self.forget_tracked_copies(copy::Gone::all(start, end));
        self.batch.packets.push(Packet::ForgetMemory(start, end));
    }

    /// What the render thread's copies wrote so far, without waiting for it, each with the
    /// memory as its copy found it: the game runs on, up to `AHEAD` frames, before the bytes
    /// land, and what it wrote meanwhile stays (`Written::before`). A copy whose memory this
    /// thread didn't keep, one kept on the GPU, writes nothing.
    fn take_written(&mut self) -> Vec<melee_gx::Written> {
        let recycle = |spare: &mut Vec<Vec<u8>>, mut buf: Vec<u8>| {
            const MAX_SPARE_BEFORE: usize = 8;
            const MAX_SPARE_BEFORE_BYTES: usize = 2 << 20;
            if spare.len() < MAX_SPARE_BEFORE && buf.capacity() <= MAX_SPARE_BEFORE_BYTES {
                buf.clear();
                spare.push(buf);
            }
        };
        let (done, completed) = {
            let mut guard = self.done.written.lock().unwrap_or_else(|e| e.into_inner());
            (std::mem::take(&mut guard.0), guard.1)
        };
        let mut out = Vec::new();
        for (copy, rows) in done {
            while self.before.front().is_some_and(|b| b.0 < copy) {
                if let Some((_, _, buf)) = self.before.pop_front() {
                    recycle(&mut self.spare_before, buf);
                }
            }
            let entry = self.before.pop_front_if(|b| b.0 == copy);
            for (at, bytes) in rows {
                let before = entry.as_ref().and_then(|(_, start, before)| {
                    // Wrap row offset inside the 26-bit physical address space so copies wrapping
                    // past `0x0400_0000` still locate their pre-copy bytes.
                    let from =
                        ((at & crate::PHYS_MASK).wrapping_sub(*start) & crate::PHYS_MASK) as usize;
                    before.get(from..from + bytes.len()).map(Vec::from)
                });
                out.push(melee_gx::Written {
                    address: at,
                    bytes,
                    before,
                });
            }
            if let Some((_, _, buf)) = entry {
                recycle(&mut self.spare_before, buf);
            }
        }
        // Also drain any `before` snapshots for copies the render thread finished without writing
        // rows (e.g. failed readback or unencoded format) so `before` never grows unboundedly.
        while self.before.front().is_some_and(|b| b.0 < completed) {
            if let Some((_, _, buf)) = self.before.pop_front() {
                recycle(&mut self.spare_before, buf);
            }
        }
        out
    }

    fn copy(&mut self, state: &State, value: u32, mem: &dyn Memory) {
        self.changes(state);
        let frame_end = bits(value, 14, 1) != 0;
        if frame_end {
            for gone in self.footprints.take_overwritten(mem) {
                self.forget_tracked_copies(gone);
                self.batch.packets.push(Packet::Forget(gone));
            }
            self.footprints.new_frame();
        } else if let Some(f) = copy::footprint(state, value) {
            // Expire stale mirror entries before overlap routing so a copy already dropped by
            // `Renderer::evict` never triggers a bogus `on_cpu` marker on a later overlapping copy,
            // and retire their footprints so dead destinations do not accumulate.
            let frames = self.frames;
            let footprints = &mut self.footprints;
            let mut retired_footprints = false;
            self.gpu_copies.retain(|&addr, c| {
                if crate::textures::copy_expired(c.last_used, frames) {
                    retired_footprints |= footprints.remove_if_copy_deferred(addr, c.copy);
                    false
                } else {
                    true
                }
            });
            if retired_footprints {
                footprints.finish_removals();
            }
            let request = copy::request(state, value);
            if self.keep_before
                && request.as_ref().is_none_or(|r| {
                    self.copies_to_memory.contains(&r.format)
                        || self.on_cpu.contains_key(&r.footprint.address)
                })
            {
                let (start, end) = f.span();
                let start = start & crate::PHYS_MASK;
                let len = end.saturating_sub(f.address) as usize;
                let mut bytes = self.spare_before.pop().unwrap_or_default();
                bytes.resize(len, 0);
                mem.read(start, &mut bytes);
                self.before.push_back((self.copies, start, bytes));
            }
            if let Some(r) = request
                && !self.on_cpu.contains_key(&r.footprint.address)
            {
                let address = r.footprint.address;
                let (new_start, new_end) = r.footprint.span();
                let new_contiguous = r.footprint.is_contiguous();
                let overlaps: Vec<(u32, bool, (copy::Footprint, u64))> = self
                    .gpu_copies
                    .iter()
                    .filter_map(|(&a, c)| {
                        let covered = c.footprint == r.footprint
                            || (new_contiguous && c.footprint.covered_by_range(new_start, new_end));
                        let is_overlap = if a == address {
                            !covered
                        } else {
                            c.footprint.overlaps(&r.footprint)
                        };
                        is_overlap.then_some((a, covered, (c.footprint, c.copy)))
                    })
                    .collect();
                for (other, covered, entry) in overlaps {
                    self.gpu_copies.remove(&other);
                    if !covered && other != address {
                        self.on_cpu.insert(other, entry);
                    }
                }
                self.gpu_copies.insert(
                    address,
                    TrackedGpuCopy {
                        copy: self.copies,
                        format: r.format,
                        width: r.width,
                        height: r.height,
                        footprint: r.footprint,
                        last_used: self.frames,
                    },
                );
            } else {
                let (w_start, w_end) = f.span();
                let w_contiguous = f.is_contiguous();
                let overlaps: Vec<(u32, bool, (copy::Footprint, u64))> = self
                    .gpu_copies
                    .iter()
                    .filter(|(_, c)| c.footprint.overlaps(&f))
                    .map(|(&a, c)| {
                        let covered = c.footprint == f
                            || (w_contiguous && c.footprint.covered_by_range(w_start, w_end));
                        (a, covered, (c.footprint, c.copy))
                    })
                    .collect();
                for (other, covered, entry) in overlaps {
                    self.gpu_copies.remove(&other);
                    if !covered {
                        self.on_cpu.insert(other, entry);
                    }
                }
            }
            self.footprints.record(f, self.copies, mem);
        }
        if !frame_end {
            self.copies += 1;
        }
        self.batch.packets.push(Packet::Copy(value));
        if frame_end {
            // A frame: hand it over, and wait while the renderer is too far behind.
            self.send();
            self.hashes.clear();
            self.frames += 1;
            let t = std::time::Instant::now();
            let mut done = self.done.frames.lock().unwrap_or_else(|e| e.into_inner());
            while *done + self.ahead < self.frames {
                // A render thread that stopped (it panicked) never finishes the frame.
                assert!(
                    !self.render.as_ref().is_some_and(|t| t.is_finished()),
                    "the render thread stopped"
                );
                done = self
                    .done
                    .cond
                    .wait_timeout(done, std::time::Duration::from_millis(100))
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
            self.waited = t.elapsed();
        }
    }
}

impl Drop for Threaded {
    /// Ends the threads and waits for them (what was queued and not sent is let go): the render
    /// thread holds the renderer, and with it the device, so one left running drops the device's
    /// last reference whenever it gets there, perhaps while the process exits. On Linux NVIDIA's
    /// driver then crashed in `vkDestroyDevice`, racing its own exit handlers (`free(): invalid
    /// size`, `double free or corruption`): the player let its menus' renderer go so, set aside
    /// while a Slippi live match drew, as it quit during the match. After
    /// [`Threaded::into_renderer`] there's nothing left to join; a thread's panic was reported
    /// as it happened, so it isn't raised again here.
    fn drop(&mut self) {
        self.tx = None;
        for w in self.workers.drain(..) {
            drop(w.tx);
            let _ = w.thread.join();
        }
        if let Some(t) = self.render.take() {
            let _ = t.join();
        }
    }
}

impl Threaded {
    /// Waits for the render thread to draw what was sent and for every specialized pipeline
    /// asked for to be made (`Renderer::finish_specialized`): the end of a warm-up.
    pub fn finish_specialized(&mut self) {
        let (tx, rx) = mpsc::channel();
        self.batch.packets.push(Packet::FinishSpecialized(tx));
        self.send();
        let _ = rx.recv();
    }

    /// Makes textures before they're drawn on the render thread (`Renderer::prepare_textures`)
    /// and waits for them: how many were made.
    pub fn prepare_textures(&mut self, preps: Vec<crate::TexturePrep>) -> usize {
        let (tx, rx) = mpsc::channel();
        self.batch.packets.push(Packet::Prepare(preps, tx));
        self.send();
        rx.recv().unwrap_or(0)
    }

    /// How long the last frame's end (its copy to the XFB) waited for the renderer: with
    /// [`Threaded::spawn_synced`], the time it took after the game thread sent the frame.
    pub fn waited(&self) -> std::time::Duration {
        self.waited
    }

    /// Whether meshes are drawn with their vertices transformed on the GPU.
    pub fn gpu_transforms(&self) -> bool {
        self.gpu_transforms
    }

    /// Draws a mesh (the fast renderer's display list, decoded once) with the state as it
    /// stands, in its turn: its vertices transformed on the GPU, or built on a transform thread
    /// from its decoded vertices (F2).
    pub fn draw_mesh(&mut self, state: &State, mesh: &Arc<Mesh>, mem: &dyn Memory) {
        self.changes(state);
        let early_out = Self::draw_will_early_out(
            state,
            mesh.is_empty(),
            mesh.runs
                .iter()
                .all(|r| r.0 == crate::mesh::Kind::Triangles),
        );
        self.send_textures_for_draw(state, mem, !early_out);
        if self.gpu_transforms {
            let worker = self.least_loaded(0);
            self.batch.packets.push(Packet::GpuMesh {
                mesh: mesh.clone(),
                worker,
            });
        } else {
            let worker = self.least_loaded(mesh.len() as u32);
            self.batch.packets.push(Packet::Mesh {
                mesh: mesh.clone(),
                worker,
            });
        }
        if self.batch.packets.len() >= BATCH {
            self.send();
        }
    }

    /// The transform thread with the fewest vertices so far in this batch, given `vertices`.
    fn least_loaded(&mut self, vertices: u32) -> u8 {
        let (worker, load) = self
            .load
            .iter_mut()
            .enumerate()
            .min_by_key(|(_, l)| **l)
            .expect("a transform thread");
        *load += vertices + 8;
        worker as u8
    }

    /// Mirrors `Renderer::forget` for the game-thread `gpu_copies` and `on_cpu` tracking.
    fn forget_tracked_copies(&mut self, gone: copy::Gone) {
        self.gpu_copies
            .retain(|_, c| !gone.takes_footprint(&c.footprint, c.copy));
        self.on_cpu
            .retain(|_, &mut (fp, copy)| !gone.takes_footprint(&fp, copy));
    }

    fn record_held(&mut self, range: (u32, u32), hash: u64, bytes: impl FnOnce() -> Arc<[u8]>) {
        self.held_seq = self.held_seq.wrapping_add(1);
        let seq = self.held_seq;
        self.held_order.push_back((range, seq));
        match self.held.get_mut(&range) {
            Some(entry) => {
                entry.1 = seq;
                if entry.0 != hash {
                    entry.0 = hash;
                    self.batch
                        .packets
                        .push(Packet::Memory(range.0, bytes(), hash));
                }
            }
            None => {
                self.held.insert(range, (hash, seq));
                self.held_bytes = self.held_bytes.saturating_add(range.1 as usize);
                self.batch
                    .packets
                    .push(Packet::Memory(range.0, bytes(), hash));
            }
        }
    }

    fn evict_held(&mut self, protect_from_seq: u64) {
        while self.held_bytes > self.held_budget {
            let Some((old_range, old_seq)) = self.held_order.pop_front() else {
                break;
            };
            if old_seq >= protect_from_seq {
                self.held_order.push_front((old_range, old_seq));
                break;
            }
            if self
                .held
                .get(&old_range)
                .is_some_and(|&(_, seq)| seq == old_seq)
            {
                self.held.remove(&old_range);
                self.held_bytes = self.held_bytes.saturating_sub(old_range.1 as usize);
                self.batch
                    .packets
                    .push(Packet::EvictMemory(old_range.0, old_range.1));
            }
        }
        if self.held_order.len() > self.held.len().saturating_mul(4).max(256) {
            let held = &self.held;
            self.held_order
                .retain(|(range, seq)| held.get(range).is_some_and(|&(_, s)| s == *seq));
        }
    }

    /// Whether `Renderer` will early-out before resolving textures (empty scissor, empty geometry,
    /// or full backface+frontface culling on a triangles-only draw).
    fn draw_will_early_out(state: &State, empty: bool, triangles_only: bool) -> bool {
        if empty {
            return true;
        }
        let vp = xform::Viewport::of(&state.xf);
        let (scissor, _) = Renderer::scissor(state, &vp);
        if scissor[2] == 0 || scissor[3] == 0 {
            return true;
        }
        crate::gpu_mesh::cull_mode(state) == 3 && triangles_only
    }

    /// Sends the render thread the memory the draw's textures read, where it doesn't hold it.
    #[cfg(test)]
    pub(crate) fn send_textures(&mut self, state: &State, mem: &dyn Memory) {
        self.send_textures_for_draw(state, mem, true);
    }

    /// Updates GPU-copy tracking and (when `resolve_textures` is true) sends any backing memory
    /// needed for the draw. Early-out draws only refresh exact-matching live GPU copies, matching
    /// `Renderer::touch_sampled_gpu_copies` without demoting mismatched copies or hashing RAM.
    fn send_textures_for_draw(&mut self, state: &State, mem: &dyn Memory, resolve_textures: bool) {
        let mut seen = 0u8;
        let draw_start_seq = self.held_seq.wrapping_add(1);
        for map in texture_maps(state) {
            let bit = 1u8 << map;
            if seen & bit != 0 {
                continue;
            }
            seen |= bit;
            let image = sampled_image(state, map);
            let range = (image.address, image.size());
            let sample_end = range.0.saturating_add(range.1.max(1));
            // Any copy overlapping the sampled bytes that the game has written over since is
            // gone, even within the frame (including non-base samples inside an earlier copy).
            if !self.footprints.is_empty() {
                for gone in self
                    .footprints
                    .take_overwritten_in_range(range.0, sample_end, mem)
                {
                    self.forget_tracked_copies(gone);
                    self.batch.packets.push(Packet::Forget(gone));
                }
            }
            // A live packed GPU-resident EFB copy sampled in its own format and size is served
            // directly from `Renderer::gpu_copies`, so skip reading and hashing backing memory.
            if let Some(c) = self.gpu_copies.get_mut(&image.address) {
                if !crate::textures::copy_expired(c.last_used, self.frames) {
                    if c.footprint.is_packed()
                        && (c.format, c.width, c.height, image.levels)
                            == (image.format, image.width, image.height, 1)
                    {
                        c.last_used = self.frames;
                        continue;
                    }
                    if !resolve_textures {
                        continue;
                    }
                    // Mismatched sample or padded stride will trigger `Renderer::materialize` and
                    // move future copies at this address onto the CPU path.
                    let entry = (c.footprint, c.copy);
                    self.gpu_copies.remove(&image.address);
                    self.on_cpu.insert(image.address, entry);
                } else {
                    let copy = c.copy;
                    self.gpu_copies.remove(&image.address);
                    self.footprints.remove_if_copy(image.address, copy);
                }
            }
            if !resolve_textures {
                continue;
            }
            // Any remaining GPU copy overlapping the sampled byte range will be materialized on
            // the render thread (`Renderer::texture_resolved`); mirror that demotion to `on_cpu`.
            if !self.gpu_copies.is_empty() {
                let mut overlapping = Vec::new();
                for (&addr, c) in &self.gpu_copies {
                    if c.footprint.overlaps_range(range.0, sample_end) {
                        overlapping.push((
                            addr,
                            crate::textures::copy_expired(c.last_used, self.frames),
                            (c.footprint, c.copy),
                        ));
                    }
                }
                let mut retired_footprints = false;
                for (addr, expired, entry) in overlapping {
                    self.gpu_copies.remove(&addr);
                    if expired {
                        retired_footprints |=
                            self.footprints.remove_if_copy_deferred(addr, entry.1);
                    } else {
                        self.on_cpu.insert(addr, entry);
                    }
                }
                if retired_footprints {
                    self.footprints.finish_removals();
                }
            }
            // Bytes the host holds as they are never change: hashed once, sent when the render
            // thread doesn't hold them.
            if let Some(bytes) = mem.view(range.0, range.1 as usize) {
                let hash = *self
                    .stable
                    .entry(range)
                    .or_insert_with(|| hash_bytes(bytes));
                self.record_held(range, hash, || bytes.into());
                continue;
            }
            if let Some(&hash) = self.hashes.get(&range)
                && let Some(entry) = self.held.get_mut(&range)
                && entry.0 == hash
            {
                self.held_seq = self.held_seq.wrapping_add(1);
                entry.1 = self.held_seq;
                self.held_order.push_back((range, self.held_seq));
                continue;
            }
            let len = range.1 as usize;
            self.texture_scratch.resize(len, 0);
            mem.read(range.0, &mut self.texture_scratch[..len]);
            let hash = hash_bytes(&self.texture_scratch[..len]);
            self.hashes.insert(range, hash);
            // Check the resident hash before allocating an `Arc<[u8]>` so unchanged mutable
            // textures pay zero allocations/memcpys after `self.hashes.clear()` each frame.
            if let Some(entry) = self.held.get_mut(&range)
                && entry.0 == hash
            {
                self.held_seq = self.held_seq.wrapping_add(1);
                entry.1 = self.held_seq;
                self.held_order.push_back((range, self.held_seq));
                continue;
            }
            let snapshot = Arc::from(&self.texture_scratch[..len]);
            self.record_held(range, hash, || snapshot);
        }
        self.evict_held(draw_start_seq);
    }
}

/// The vertex arrays a transform thread holds, by address, each as far as a draw has reached.
struct Arrays(FxHashMap<u32, Arc<[u8]>>);

impl Memory for Arrays {
    fn read(&self, phys: u32, out: &mut [u8]) {
        // Every array a draw fetches from is held (`Threaded::send_arrays`).
        out.fill(0);
        debug_assert!(false, "a vertex array not held at {phys:#x}");
    }

    fn view(&self, phys: u32, len: usize) -> Option<&[u8]> {
        self.0.get(&phys).and_then(|a| a.get(..len))
    }
}

/// The memory textures read, as the game thread sent it.
struct Held(FxHashMap<(u32, u32), Arc<[u8]>>);

impl Memory for Held {
    fn read(&self, phys: u32, out: &mut [u8]) {
        match self.0.get(&(phys, out.len() as u32)) {
            Some(bytes) => out.copy_from_slice(bytes),
            None => out.fill(0),
        }
    }

    fn borrowed(&self, phys: u32, len: usize) -> Option<&[u8]> {
        self.0.get(&(phys, len as u32)).map(Arc::as_ref)
    }
}

/// Transform thread `k`: builds its draws of each batch ahead of the render thread, with a
/// copy of the state of its own, and decodes the others' only as far as the normals they leave
/// for the next draw. What it built goes to the render thread, which sends the buffers back.
fn work(
    k: u8,
    rx: &mpsc::Receiver<Batch>,
    tx: &mpsc::Sender<Built>,
    spare: &mpsc::Receiver<Built>,
) {
    let mut state = State::new();
    let mut scratch = Scratch::default();
    let mut arrays = Arrays(FxHashMap::default());
    let mut layouts = vertex::LayoutCache::default();
    let mut fetched = Vec::new();
    while let Ok(batch) = rx.recv() {
        let mut built = spare.try_recv().unwrap_or_default();
        built.clear();
        for packet in &batch.packets {
            match packet {
                Packet::Changes(c) => c.apply_registers(&batch.delta, &mut state),
                Packet::Array(base, bytes) => {
                    arrays.0.insert(*base, bytes.clone());
                }
                Packet::ForgetMemory(start, end) => {
                    let (start, end) = (*start, *end);
                    let flen = u64::from(end.saturating_sub(start));
                    arrays.0.retain(|&a, bytes| {
                        !crate::phys_ranges_overlap(a, bytes.len() as u64, start, flen)
                    });
                }
                Packet::Draw {
                    primitive,
                    vat,
                    count,
                    data,
                    fetched: was_fetched,
                    worker,
                } if *worker == k => {
                    let mut data = &batch.data[data.clone()];
                    if !was_fetched {
                        let layout = layouts.get(&state.cp, usize::from(*vat));
                        fetched.clear();
                        let n = u32::from(*count);
                        vertex::fetch(&state.cp, layout, n, data, &arrays, &mut fetched);
                        data = &fetched;
                    }
                    let draw = Draw {
                        primitive: *primitive,
                        vat: *vat,
                        count: *count,
                        layout: &[],
                        data,
                        fetched: true,
                    };
                    let d = build(&state, &draw, &mut scratch, &mut built);
                    built.draws.push(d);
                }
                Packet::Mesh { mesh, worker } if *worker == k => {
                    let d = crate::mesh::build_runs(
                        &state,
                        mesh,
                        &mut scratch,
                        &mut built,
                        mesh.runs_for(true).len() > 1,
                    );
                    built.draws.push(d);
                }
                // Only the normals it leaves.
                Packet::Mesh { mesh, .. } => mesh.leave_normals(&mut scratch.normals),
                Packet::GpuMesh { mesh, worker } => {
                    if *worker == k {
                        built.normals.push(scratch.normals);
                    }
                    mesh.leave_normals(&mut scratch.normals);
                }
                Packet::Draw {
                    vat,
                    count,
                    data,
                    fetched: was_fetched,
                    ..
                } => {
                    // Only the normals it leaves: its last vertex, fetched if it wasn't.
                    let (vat, count) = (usize::from(*vat), usize::from(*count));
                    if count == 0 || bits(state.cp[vertex::VCD_LO as usize], 11, 2) == 0 {
                        continue;
                    }
                    let mut data = &batch.data[data.clone()];
                    let mut last = count;
                    if !was_fetched {
                        let layout = layouts.get(&state.cp, vat);
                        let size = vertex::stream_size(layout) as usize;
                        fetched.clear();
                        let stream = &data[(count - 1) * size..count * size];
                        vertex::fetch(&state.cp, layout, 1, stream, &arrays, &mut fetched);
                        data = &fetched;
                        last = 1;
                    }
                    let xf_index = [state.xf[xform::MATINDEX_A], state.xf[xform::MATINDEX_A + 1]];
                    vertex::skip(
                        &state.cp,
                        xf_index,
                        vat,
                        data,
                        last,
                        &mut scratch.normals,
                        &mut scratch.inputs,
                    );
                }
                _ => {}
            }
        }
        // Release this worker's Arc ref before signaling `run()` so `Arc::try_unwrap(batch)`
        // succeeds deterministically once all workers report.
        drop(batch);
        if tx.send(built).is_err() {
            return;
        }
    }
}

/// The render thread: draws each batch in order, each draw as its transform thread built it.
fn run(
    mut renderer: Renderer,
    rx: &mpsc::Receiver<Batch>,
    workers: &[(mpsc::Receiver<Built>, mpsc::Sender<Built>)],
    spare_batches: &mpsc::SyncSender<Packets>,
    done: &Done,
    mut copies: u64,
) -> Renderer {
    let mut state = State::new();
    let mut memory = Held(FxHashMap::default());
    let mut built: Vec<Built> = Vec::with_capacity(workers.len());
    let mut next = vec![0usize; workers.len()];
    let mut next_normals = vec![0usize; workers.len()];
    while let Ok(batch) = rx.recv() {
        built.clear();
        for (results, _) in workers {
            built.push(results.recv().expect("a transform thread stopped"));
        }
        next.fill(0);
        next_normals.fill(0);
        for packet in &batch.packets {
            match packet {
                Packet::Changes(c) => c.apply(&batch.delta, &mut state),
                Packet::Memory(at, bytes, hash) => {
                    let key = (*at, bytes.len() as u32);
                    memory.0.insert(key, bytes.clone());
                    renderer.hold(key, *hash);
                }
                Packet::EvictMemory(at, len) => {
                    let key = (*at, *len);
                    memory.0.remove(&key);
                    renderer.forget_held(key);
                }
                Packet::Array(..) => {}
                Packet::Draw {
                    primitive, worker, ..
                } => {
                    let w = usize::from(*worker);
                    let b = &built[w];
                    let d = b.draws[next[w]].as_ref();
                    next[w] += 1;
                    renderer.draw_built(&state, *primitive, b, d, &memory);
                }
                Packet::Mesh { worker, .. } => {
                    let w = usize::from(*worker);
                    let b = &built[w];
                    let d = b.draws[next[w]].as_ref();
                    next[w] += 1;
                    renderer.draw_built(&state, 0x90, b, d, &memory);
                }
                Packet::GpuMesh { mesh, worker } => {
                    let w = usize::from(*worker);
                    let normals = built[w].normals[next_normals[w]];
                    next_normals[w] += 1;
                    renderer.draw_gpu_mesh(&state, mesh, &normals, &memory);
                }
                Packet::Forget(gone) => renderer.forget(*gone),
                Packet::ForgetMemory(start, end) => {
                    let (start, end) = (*start, *end);
                    let flen = u64::from(end.saturating_sub(start));
                    memory.0.retain(|&(a, len), _| {
                        !crate::phys_ranges_overlap(a, u64::from(len), start, flen)
                    });
                    renderer.forget_memory(start, end);
                }
                Packet::Resize {
                    scale,
                    width,
                    clear_default,
                } => {
                    renderer.resize_efb(*scale, *width);
                    if *clear_default {
                        let initial = crate::initial_clear_state();
                        renderer.clear_efb(&initial);
                    } else {
                        renderer.clear_efb(&state);
                    }
                }
                Packet::CopiesToMemory(formats) => renderer.copies_to_memory.clone_from(formats),
                Packet::FinishSpecialized(done) => {
                    renderer.finish_specialized();
                    let _ = done.send(());
                }
                Packet::Prepare(preps, done) => {
                    let _ = done.send(renderer.prepare_textures(preps));
                }
                Packet::Copy(value) => {
                    renderer.copy(&state, *value, &memory);
                    if bits(*value, 14, 1) != 0 {
                        *done.frames.lock().unwrap() += 1;
                        done.cond.notify_all();
                    } else {
                        let rows: CopyRows = renderer
                            .take_written()
                            .into_iter()
                            .map(|w| (w.address, w.bytes))
                            .collect();
                        let mut guard = done.written.lock().unwrap();
                        if !rows.is_empty() {
                            guard.0.push((copies, rows));
                        }
                        copies += 1;
                        guard.1 = copies;
                    }
                }
            }
        }
        // The buffers back to their transform threads, to build into again.
        for (b, (_, spare)) in built.drain(..).zip(workers) {
            let _ = spare.send(b);
        }
        // Workers dropped `batch` before sending `built`, so this thread holds the sole Arc.
        if let Ok(mut packets) = Arc::try_unwrap(batch) {
            packets.clear_for_reuse();
            let _ = spare_batches.try_send(packets);
        }
    }
    renderer
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Transform workers release overlapping vertex arrays on `Packet::ForgetMemory` and retain
    /// disjoint ones.
    #[test]
    fn worker_releases_vertex_arrays_on_forget_memory() {
        let (batch_tx, batch_rx) = mpsc::channel();
        let (built_tx, built_rx) = mpsc::channel();
        let (_spare_tx, spare_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || work(0, &batch_rx, &built_tx, &spare_rx));

        let evict_bytes: Arc<[u8]> = vec![0xAA; 256].into();
        let wrap_evict_bytes: Arc<[u8]> = vec![0xCC; 64].into();
        let keep_bytes: Arc<[u8]> = vec![0xBB; 256].into();
        let evict_weak = Arc::downgrade(&evict_bytes);
        let wrap_evict_weak = Arc::downgrade(&wrap_evict_bytes);
        let keep_weak = Arc::downgrade(&keep_bytes);

        let batch1 = Arc::new(Packets {
            packets: vec![
                Packet::Array(0x0180_0000, evict_bytes),
                Packet::Array(0x0000_0000, wrap_evict_bytes),
                Packet::Array(0x0190_0000, keep_bytes),
            ],
            ..Packets::default()
        });
        batch_tx.send(batch1).unwrap();
        let _ = built_rx.recv().unwrap();
        assert!(
            evict_weak.upgrade().is_some()
                && wrap_evict_weak.upgrade().is_some()
                && keep_weak.upgrade().is_some(),
            "worker should hold all vertex arrays before forget_memory"
        );

        let batch2 = Arc::new(Packets {
            packets: vec![
                Packet::ForgetMemory(0x0180_0080, 0x0180_1000),
                Packet::ForgetMemory(0x03FF_FFF0, 0x0400_0020),
            ],
            ..Packets::default()
        });
        batch_tx.send(batch2).unwrap();
        let _ = built_rx.recv().unwrap();
        assert!(
            evict_weak.upgrade().is_none(),
            "worker leaked overlapping vertex array after ForgetMemory"
        );
        assert!(
            wrap_evict_weak.upgrade().is_none(),
            "worker leaked wrapped low-phys vertex array after ForgetMemory"
        );
        assert!(
            keep_weak.upgrade().is_some(),
            "worker evicted non-overlapping vertex array"
        );

        drop(batch_tx);
        worker.join().unwrap();
        assert!(keep_weak.upgrade().is_none());
    }

    /// Wrapping a `Renderer` that already drew frames must seed `Done.frames` alongside
    /// `Threaded.frames` so the first frame-end wait does not deadlock.
    #[test]
    fn spawn_from_used_renderer_does_not_hang_on_frame_end() {
        let Some(mut renderer) = crate::testing::renderer() else {
            return;
        };
        let mem = crate::mesh_tests::Flat(vec![0u8; 0x0180_0000]);
        let mut state = melee_gx::State::default();
        // Set EFB copy size (640x480) and XFB copy-execute bit (bit 14).
        state.bp[0x49] = 0;
        state.bp[0x4A] = ((480 - 1) << 10) | (640 - 1);
        state.bp[0x4D] = 0x0020;
        let xfb_copy = 1u32 << 14;
        for _ in 0..3 {
            renderer.copy(&state, xfb_copy, &mem);
        }
        assert_eq!(renderer.frame, 3);
        let _ = renderer.take_frames();

        let mut threaded = Threaded::spawn_synced(renderer);
        // Before the fix, `frames = 4` waited for `done.frames` (seeded at 0) to reach 4 while
        // the render thread only incremented it to 1, hanging forever.
        threaded.copy(&state, xfb_copy, &mem);
        assert_eq!(threaded.take_frames().len(), 1);
        let back = threaded.into_renderer();
        assert_eq!(back.frame, 4);
    }
}
