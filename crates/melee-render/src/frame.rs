//! A frame's GX command stream: the scene loop's frame (`gm_801A4B60`'s render: the caches
//! invalidated, `HSD_StartRender`, the display pass, `HSD_VICopyXFBAsync`) with each of the
//! display pass's draws turned into what the original sends GX for it.

use melee_data::archive::Archives;
use melee_sim::game::state::Game;
use melee_sim::hsd::display::Draw;

use crate::blend::Blend;
use crate::gx::enums::*;
use crate::gx::{Color, Gx};
use crate::hsd::Hsd;
use crate::hsd::draw::Ctx;
use crate::mem::Space;
use melee_gx::records::Records;

/// The note for draws whose stages read a TEV register component the original left unset
/// ([`Gx::unset`]), counted a draw each.
pub const UNSET_READ: &str = "a draw read a TEV register component HSD_TExpSetReg left unset";

/// The XFB the frame is copied to. Its address is the presentation's.
pub const XFB_ADDR: u32 = 0x00F0_0000;

/// The aspect ratio the game's 640 by 480 picture is made for: 73:60 (584 square pixels by
/// 480), the width the console's picture fills on a 4:3 screen and Slippi Dolphin's "73:60"
/// option. The game camera's perspective aspect, 1.2173333 (`lb_80013B14`), is the same
/// within 0.06%: 584.32 pixels by 480.
pub const GAME_ASPECT: f32 = 73.0 / 60.0;

/// The least a piece of a streamed frame holds ([`Frames::frame_streamed`]): enough that
/// handing it on costs little beside building it, little enough that the renderer's threads
/// start on a frame's first draws early.
pub const STREAM_PIECE: usize = 4096;

/// The least a piece of a frame's records holds, in ops ([`Frames::records`]): about a stream
/// piece's worth.
pub const RECORDS_PIECE: usize = 512;

/// Maximum cached `Records` buffers kept on [`Frames`] between frames.
const SPARE_RECORDS_CAP: usize = 8;

/// Maximum cached byte piece buffers kept on [`Frames`] between piped frames.
const SPARE_BYTES_CAP: usize = 16;

/// Cached value of `MELEE_RENDER_DL`: the frame number whose display lists are printed.
fn debug_dl_frame() -> Option<u32> {
    static FRAME: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *FRAME.get_or_init(|| {
        std::env::var("MELEE_RENDER_DL")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
    })
}

/// What takes a frame's stream in pieces as it's built ([`Frames::frame_streamed`]).
pub trait Stream {
    /// The frame starts: the address space is as the frame's draws find it (its ranges given
    /// back and taken for the frame).
    fn start(&mut self, _space: &Space) {}
    /// The stream's next bytes, whole commands, with the marks so far (every draw these bytes
    /// hold has its mark).
    fn piece(&mut self, space: &Space, bytes: &[u8], marks: &[(u32, u32)]);
    /// The frame's next records, whole ops, with the marks so far (counting ops); what's left
    /// in `records` afterwards is dropped. Without its own, the records run as the stream they
    /// encode.
    fn records(&mut self, space: &Space, records: &mut Records, marks: &[(u32, u32)]) {
        self.piece(space, &records.encode(), marks);
    }
    /// Whether this stream inspects the `marks` slice passed to [`Stream::piece`] and
    /// [`Stream::records`]. Returning `false` lets piped builds skip per-piece mark copies.
    fn wants_marks(&self) -> bool {
        true
    }
}

/// What the frame's stream starts from and keeps from frame to frame: GX's state and HSD's.
pub struct Frames {
    pub gx: Gx,
    pub hsd: Hsd,
    pub space: Space,
    /// How many rewritten display lists the address space knows.
    patched: u64,
    /// Frames built so far.
    pub built: u32,
    /// Where the last frame's stream starts each of the display pass's draws it drew: its
    /// offset in the stream and its index in the pass's list, in order (a draw that sends
    /// nothing shares its offset with the next). The fast renderer's comparison harness
    /// (`melee-render-check fast`) keys each GX draw by the display draw it came from.
    pub marks: Vec<(u32, u32)>,
    /// The last piped frame's time on the game thread, from its build's start until its last
    /// piece was handed on ([`Frames::frame_piped`]; the paced bench's measurement only).
    pub handed_in: std::time::Duration,
    /// Whether frames are built as records ([`melee_gx::records`]) rather than the GX stream's
    /// bytes, for the fast renderer (docs/fast-renderer.md, "Records from the `Draw` list"): the
    /// same commands, typed; [`Frames::marks`] then count ops.
    pub records: bool,
    /// Records' storage handed back by whatever ran them, to build into again.
    spare: Vec<Records>,
    /// Byte piece buffers kept between piped frames so steady-state frames avoid piece allocs.
    spare_bytes: Vec<Vec<u8>>,
    /// The thread and channels a piped frame's pieces run on ([`Frames::frame_piped`]), made at
    /// the first piped frame and reused across frames so steady-state frames avoid per-frame
    /// channel and marks-buffer allocations.
    stream_pipe: Option<StreamPipe>,
}

struct StreamWorker {
    rx: std::sync::mpsc::Receiver<Piece>,
    spare_tx: std::sync::mpsc::Sender<Vec<u8>>,
    spare_records_tx: std::sync::mpsc::Sender<Records>,
    marks: Vec<(u32, u32)>,
}

struct StreamPipe {
    pool: rayon::ThreadPool,
    tx: std::sync::mpsc::Sender<Piece>,
    spare_bytes_rx: std::sync::mpsc::Receiver<Vec<u8>>,
    spare_records_rx: std::sync::mpsc::Receiver<Records>,
    worker: StreamWorker,
}

impl StreamPipe {
    fn new() -> Self {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .thread_name(|_| "stream".to_owned())
            .build()
            .expect("the stream's thread");
        let (tx, rx) = std::sync::mpsc::channel();
        let (spare_tx, spare_bytes_rx) = std::sync::mpsc::channel();
        let (spare_records_tx, spare_records_rx) = std::sync::mpsc::channel();
        Self {
            pool,
            tx,
            spare_bytes_rx,
            spare_records_rx,
            worker: StreamWorker {
                rx,
                spare_tx,
                spare_records_tx,
                marks: Vec::new(),
            },
        }
    }
}

impl Default for Frames {
    fn default() -> Self {
        Self::new()
    }
}

impl Frames {
    /// Signals that a rollback just restored and re-simulated ticks so the next game camera
    /// draw eases smoothly from its last displayed pose toward the corrected authoritative
    /// camera using Melee's own smoothing rates (`cosmetic::RollbackCamera`). Strictly
    /// presentation-only: never modifies simulation state.
    pub fn notify_rollback(&mut self) {
        self.hsd.rollback_camera.on_rollback();
    }

    /// Whether rollback camera smoothing is armed or currently easing toward the corrected pose.
    pub fn rollback_camera_active(&self) -> bool {
        self.hsd.rollback_camera.is_active()
    }

    /// GX as the game sets it up at boot: `GXInit`, then the video setup.
    pub fn new() -> Frames {
        let mut gx = Gx::new();
        gx.init();
        let mut hsd = Hsd::default();
        // `HSD_GXInit`: every light slot loaded with a black light.
        let mut light = crate::gx::LightObj::default();
        gx.init_light_pos(&mut light, 1.0, 0.0, 0.0);
        gx.init_light_dir(&mut light, 1.0, 0.0, 0.0);
        gx.init_light_attn(&mut light, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0);
        gx.init_light_color(&mut light, Color::default());
        for i in 0..8 {
            gx.load_light_obj_imm(&light, 1 << i);
        }
        crate::hsd::state::States {
            state: &mut hsd.state,
            tev: &mut hsd.tev,
        }
        .invalidate(crate::hsd::state::STATE_ALL);
        // The game's `main`: flush primitives of eight vertices after XF changes.
        gx.set_misc(GX_MT_XF_FLUSH, 8);
        Frames {
            gx,
            hsd,
            space: Space::default(),
            patched: u64::MAX,
            built: 0,
            marks: Vec::new(),
            handed_in: std::time::Duration::ZERO,
            records: false,
            spare: Vec::new(),
            spare_bytes: Vec::new(),
            stream_pipe: None,
        }
    }

    /// The records of one frame's draws (with [`Frames::records`] on), as
    /// [`Frames::frame_blended`] builds the stream, the copy to the XFB at their end.
    pub fn frame_records(
        &mut self,
        game: &Game,
        data: &Archives,
        draws: &[Draw],
        blend: Option<Blend<'_>>,
    ) -> Records {
        assert!(self.records, "records asked for with records off");
        self.build(game, data, draws, blend, None, None);
        self.gx.records.take().unwrap_or_default()
    }

    /// Gives records back to build into again.
    pub fn give_back(&mut self, mut r: Records) {
        r.clear();
        if self.spare.len() < SPARE_RECORDS_CAP {
            self.spare.push(r);
        }
    }

    /// Gives a GX FIFO byte buffer returned by [`Frames::frame`] / [`Frames::frame_blended`] back
    /// so the next frame reuses its allocation instead of growing from zero.
    pub fn give_back_fifo(&mut self, mut fifo: Vec<u8>) {
        fifo.clear();
        self.gx.fifo = fifo;
    }

    /// The stream for one frame's draws, the copy to the XFB at its end.
    pub fn frame(&mut self, game: &Game, data: &Archives, draws: &[Draw]) -> Vec<u8> {
        self.frame_blended(game, data, draws, None)
    }

    /// The stream for a frame between two ticks: `draws` as `game` was left by the latest
    /// tick's display pass (B), its transforms blended toward B from those of the tick before,
    /// `blend.from` (A), by `blend.t` ([`crate::blend`]). Without a blend, B as it is: the
    /// frame [`Frames::frame`] draws.
    pub fn frame_blended(
        &mut self,
        game: &Game,
        data: &Archives,
        draws: &[Draw],
        blend: Option<Blend<'_>>,
    ) -> Vec<u8> {
        // The stream's bytes whatever `records` says.
        let records = std::mem::replace(&mut self.records, false);
        let fifo = self.build(game, data, draws, blend, None, None);
        self.records = records;
        fifo
    }

    /// The frame [`Frames::frame_blended`] builds, handed to `to` in pieces as it's built
    /// (whole commands, at least [`STREAM_PIECE`] bytes but for the last), so whatever runs the
    /// stream starts on the frame's first draws while the rest are built: the fast renderer's
    /// threads draw beside the game thread rather than after it. The pieces are the frame's
    /// stream in order, and [`Frames::marks`] counts offsets from the frame's start as before.
    pub fn frame_streamed(
        &mut self,
        game: &Game,
        data: &Archives,
        draws: &[Draw],
        blend: Option<Blend<'_>>,
        to: &mut dyn Stream,
    ) {
        let mut rest = self.build(game, data, draws, blend, Some(to), None);
        match self.gx.records.take() {
            Some(mut r) => {
                to.records(&self.space, &mut r, &self.marks);
                self.give_back(r);
            }
            None => {
                to.piece(&self.space, &rest, &self.marks);
                rest.clear();
                self.gx.fifo = rest;
            }
        }
    }

    /// The frame [`Frames::frame_streamed`] hands to `to`, with `to` running each piece on a
    /// thread of its own while the game thread builds the next (and its frame's start before
    /// the first), so running the stream (through melee-gx to the renderer) leaves the game
    /// thread. The address space is shared meanwhile: what the stream reads of it the build
    /// wrote before handing on the piece that reads it. No marks are handed on.
    pub fn frame_piped(
        &mut self,
        game: &Game,
        data: &Archives,
        draws: &[Draw],
        blend: Option<Blend<'_>>,
        to: &mut (dyn Stream + Send),
    ) {
        self.build(game, data, draws, blend, None, Some(to));
    }

    fn build(
        &mut self,
        game: &Game,
        data: &Archives,
        draws: &[Draw],
        blend: Option<Blend<'_>>,
        to: Option<&mut dyn Stream>,
        piped: Option<&mut (dyn Stream + Send)>,
    ) -> Vec<u8> {
        let start = std::time::Instant::now();
        let patches = &game.objs.pobjs.refract_patches;
        let rev = game.objs.pobjs.refract_rev;
        if self.patched != rev {
            self.patched = rev;
            let list = patches
                .iter()
                .map(|(&list, &(len, stride, pos, tex))| crate::mem::Patch {
                    list,
                    len,
                    stride,
                    pos,
                    tex,
                })
                .collect();
            self.space.set_patches(list);
        }
        self.built += 1;
        self.hsd.debug_dl = debug_dl_frame() == Some(self.built - 1);
        let blend = blend.filter(|b| b.from.is_filled());
        self.hsd.motion.clear_frame();
        if blend.is_some() {
            self.hsd.motion.start();
        }
        self.hsd.unshake = None;
        self.hsd.camera_recorded = None;
        self.hsd.model_fix = None;
        self.hsd.tags_camera = false;
        // Storage handed back holds what was last built into it: the frame starts empty.
        self.gx.records = self.records.then(|| {
            let mut r = self.spare.pop().unwrap_or_default();
            r.clear();
            // What was written as bytes before (`GXInit`'s, at the first frame) goes first.
            if !self.gx.fifo.is_empty() {
                r.stream(&self.gx.fifo);
                self.gx.fifo.clear();
            }
            r
        });
        let Frames {
            gx,
            hsd,
            space,
            marks,
            handed_in,
            spare: kept,
            spare_bytes: kept_bytes,
            stream_pipe,
            ..
        } = self;
        let space: &Space = space;
        let Some(run) = piped else {
            return build_rest(gx, hsd, space, marks, (game, data, draws, blend), to);
        };
        // The pieces run on a thread of their own while the rest are built: thread, channels, and
        // worker marks buffer are kept from frame to frame (making a thread each frame cost about
        // 0.1 ms, docs/fast-renderer.md).
        let sp = stream_pipe.get_or_insert_with(StreamPipe::new);
        while sp.worker.rx.try_recv().is_ok() {}
        sp.worker.marks.clear();
        let need_marks = run.wants_marks();
        let StreamPipe {
            pool,
            tx,
            spare_bytes_rx,
            spare_records_rx,
            worker,
        } = sp;
        let worker_stopped = std::sync::atomic::AtomicBool::new(false);
        struct EndGuard<'a>(&'a std::sync::mpsc::Sender<Piece>);
        impl Drop for EndGuard<'_> {
            fn drop(&mut self) {
                let _ = self.0.send(Piece::End);
            }
        }
        struct WorkerPanicGuard<'a>(&'a std::sync::atomic::AtomicBool, bool);
        impl Drop for WorkerPanicGuard<'_> {
            fn drop(&mut self) {
                if !self.1 {
                    self.0.store(true, std::sync::atomic::Ordering::Release);
                }
            }
        }
        struct DrainSpares<'a> {
            spare_bytes_rx: &'a std::sync::mpsc::Receiver<Vec<u8>>,
            spare_records_rx: &'a std::sync::mpsc::Receiver<Records>,
            kept_bytes: &'a mut Vec<Vec<u8>>,
            kept_records: &'a mut Vec<Records>,
        }
        impl Drop for DrainSpares<'_> {
            fn drop(&mut self) {
                for mut b in self.spare_bytes_rx.try_iter() {
                    if self.kept_bytes.len() < SPARE_BYTES_CAP {
                        b.clear();
                        self.kept_bytes.push(b);
                    }
                }
                for mut r in self.spare_records_rx.try_iter() {
                    if self.kept_records.len() < SPARE_RECORDS_CAP {
                        r.clear();
                        self.kept_records.push(r);
                    }
                }
            }
        }
        let drain = DrainSpares {
            spare_bytes_rx,
            spare_records_rx,
            kept_bytes,
            kept_records: kept,
        };
        let scope_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            pool.in_place_scope(|s| {
                let worker_stopped_ref = &worker_stopped;
                let worker_ref = &mut *worker;
                s.spawn(move |_| {
                    let mut panic_guard = WorkerPanicGuard(worker_stopped_ref, false);
                    while let Ok(piece) = worker_ref.rx.recv() {
                        match piece {
                            Piece::Start => run.start(space),
                            Piece::Bytes(bytes, more) => {
                                if !more.is_empty() {
                                    worker_ref.marks.extend_from_slice(&more);
                                }
                                run.piece(space, &bytes, &worker_ref.marks);
                                let _ = worker_ref.spare_tx.send(bytes);
                            }
                            Piece::Records(mut r, more) => {
                                if !more.is_empty() {
                                    worker_ref.marks.extend_from_slice(&more);
                                }
                                run.records(space, &mut r, &worker_ref.marks);
                                let _ = worker_ref.spare_records_tx.send(r);
                            }
                            Piece::End => break,
                        }
                    }
                    panic_guard.1 = true;
                });
                let _end = EndGuard(tx);
                let mut pipe = Pipe {
                    tx,
                    spare_bytes_rx: drain.spare_bytes_rx,
                    spare_records_rx: drain.spare_records_rx,
                    spare_bytes: drain.kept_bytes,
                    spare_records: drain.kept_records,
                    worker_stopped: &worker_stopped,
                    need_marks,
                    marks: 0,
                };
                let mut last = build_rest(
                    gx,
                    hsd,
                    space,
                    marks,
                    (game, data, draws, blend),
                    Some(&mut pipe),
                );
                match gx.records.as_mut() {
                    Some(r) => pipe.records(space, r, marks),
                    None => {
                        pipe.piece(space, &last, marks);
                        last.clear();
                        gx.fifo = last;
                    }
                }
                *handed_in = start.elapsed();
            });
        }));
        // The scope joined the worker before returning or unwinding; drain any undelivered pieces
        // left in `worker.rx` (e.g. after a worker panic) and reclaim/trim spare buffers before
        // resuming any unwind.
        while worker.rx.try_recv().is_ok() {}
        drop(drain);
        if let Err(payload) = scope_res {
            std::panic::resume_unwind(payload);
        }
        if let Some(mut r) = gx.records.take()
            && kept.len() < SPARE_RECORDS_CAP
        {
            r.clear();
            kept.push(r);
        }
        Vec::new()
    }
}

/// What a piped frame hands the thread that runs it ([`Frames::frame_piped`]).
enum Piece {
    /// The frame's start.
    Start,
    /// A piece's bytes, and the marks added since the last.
    Bytes(Vec<u8>, Vec<(u32, u32)>),
    /// A piece's records, and the marks added since the last.
    Records(Records, Vec<(u32, u32)>),
    /// End of this frame's pieces (leaves the channel alive for reuse on the next frame).
    End,
}

/// Hands a piped frame's pieces to the thread that runs them.
struct Pipe<'a> {
    tx: &'a std::sync::mpsc::Sender<Piece>,
    spare_bytes_rx: &'a std::sync::mpsc::Receiver<Vec<u8>>,
    spare_records_rx: &'a std::sync::mpsc::Receiver<Records>,
    spare_bytes: &'a mut Vec<Vec<u8>>,
    spare_records: &'a mut Vec<Records>,
    worker_stopped: &'a std::sync::atomic::AtomicBool,
    need_marks: bool,
    /// The marks handed on so far.
    marks: usize,
}

impl Stream for Pipe<'_> {
    fn start(&mut self, _space: &Space) {
        if self
            .worker_stopped
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return;
        }
        let _ = self.tx.send(Piece::Start);
    }

    fn piece(&mut self, _space: &Space, bytes: &[u8], marks: &[(u32, u32)]) {
        if self
            .worker_stopped
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return;
        }
        let mut piece = self
            .spare_bytes_rx
            .try_recv()
            .ok()
            .or_else(|| self.spare_bytes.pop())
            .unwrap_or_default();
        piece.clear();
        piece.extend_from_slice(bytes);
        let more = if self.need_marks {
            let m = marks[self.marks.min(marks.len())..].to_vec();
            self.marks = marks.len();
            m
        } else {
            Vec::new()
        };
        let _ = self.tx.send(Piece::Bytes(piece, more));
    }

    fn records(&mut self, _space: &Space, records: &mut Records, marks: &[(u32, u32)]) {
        if self
            .worker_stopped
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return;
        }
        // Copied, as a piece's bytes are: the build keeps its storage, grown to a piece's size,
        // rather than starting each piece on new storage (on the worker the build took up to
        // 0.25 ms more a frame so).
        let mut piece = self
            .spare_records_rx
            .try_recv()
            .ok()
            .or_else(|| self.spare_records.pop())
            .unwrap_or_default();
        piece.clear();
        piece.ops.extend_from_slice(&records.ops);
        piece.words.extend_from_slice(&records.words);
        piece.bytes.extend_from_slice(&records.bytes);
        piece.names.extend_from_slice(&records.names);
        let more = if self.need_marks {
            let m = marks[self.marks.min(marks.len())..].to_vec();
            self.marks = marks.len();
            m
        } else {
            Vec::new()
        };
        let _ = self.tx.send(Piece::Records(piece, more));
    }
    fn wants_marks(&self) -> bool {
        self.need_marks
    }
}

/// The frame's stream after [`Frames::build`]'s set-up: its draws, handed to `to` in pieces
/// if given; returns what's left of it.
fn build_rest(
    gx: &mut Gx,
    hsd: &mut Hsd,
    space: &Space,
    marks: &mut Vec<(u32, u32)>,
    (game, data, draws, blend): (&Game, &Archives, &[Draw], Option<Blend<'_>>),
    mut to: Option<&mut dyn Stream>,
) -> Vec<u8> {
    // The arrays HSD's caches hold from the frames before keep their addresses.
    space.begin_frame(&[
        hsd.prev_array.map(|d| d.archive),
        hsd.prev_vtxdesc.map(|d| d.archive),
    ]);
    let mut ctx = Ctx {
        gx,
        hsd,
        game,
        data,
        space,
        blend,
    };
    if let Some(to) = to.as_deref_mut() {
        to.start(space);
    }
    ctx.gx.invalidate_vtx_cache();
    ctx.gx.invalidate_tex_all();
    ctx.start_render(false);
    ctx.hsd.suppress_fd_bg = false;
    ctx.hsd
        .lcancel_flash
        .update(ctx.game, ctx.hsd.flash_red_lcancel_ports);
    marks.clear();
    let want_marks = to.as_deref().is_none_or(|t| t.wants_marks());
    // Bytes (or ops) handed on so far: the marks count from the frame's start.
    let mut sent = 0u32;
    let least = if ctx.gx.records.is_some() {
        RECORDS_PIECE
    } else {
        STREAM_PIECE
    };
    let mut i = 0;
    while i < draws.len() {
        if let Some(to) = to.as_deref_mut()
            && ctx.gx.written() >= least
            && !ctx.gx.in_display_list()
        {
            sent += ctx.gx.written() as u32;
            match ctx.gx.records.as_mut() {
                Some(r) => {
                    to.records(ctx.space, r, marks);
                    r.clear();
                }
                None => {
                    to.piece(ctx.space, &ctx.gx.fifo, marks);
                    ctx.gx.fifo.clear();
                }
            }
        }
        if want_marks {
            marks.push((sent + ctx.gx.written() as u32, i as u32));
        }
        i += ctx.draw(draws, i);
    }
    // What the frame sends after its draws (the copy to the XFB) is the list's end.
    if want_marks {
        marks.push((sent + ctx.gx.written() as u32, draws.len() as u32));
    }
    if let Some(n) = ctx.hsd.lights_after_render_mode.take() {
        ctx.load_lights(n);
    }
    ctx.copy_xfb();
    for at in gx.copied_to.drain(..) {
        space.pin_at(at);
    }
    if gx.unset_reads != 0 {
        hsd.note_n(UNSET_READ, gx.unset_reads);
        gx.unset_reads = 0;
    }
    gx.take_fifo()
}

impl Ctx<'_> {
    /// `HSD_LObjSetupInit`'s GX side for the lights the display pass's light set `n` names
    /// ([`Draw::Lights`]).
    pub fn load_lights(&mut self, n: u16) {
        let mut set = self.game.objs.display.light_sets[usize::from(n)];
        // Lights set up in the current camera's view take its view as drawn: blended, or
        // without the shake.
        let mut view_substituted = false;
        if (self.blend.is_some() || self.hsd.unshake.is_some())
            && let (Some(recorded), Some(v)) = (self.hsd.camera_recorded, self.hsd.camera)
            && set.view_mtx == recorded
        {
            set.view_mtx = v.view_mtx;
            view_substituted = true;
        }
        let objs = &self.game.objs;
        self.hsd
            .lights
            .setup_init(self.gx, objs, &set, view_substituted);
    }

    /// `HSD_StartRender`: the pixel format and field mode for the pass.
    pub fn start_render(&mut self, offscreen: bool) {
        self.hsd.offscreen = offscreen;
        self.gx.set_pixel_fmt(GX_PF_RGB8_Z24, GX_ZC_LINEAR);
        self.gx.set_field_mode(GX_FALSE, GX_FALSE);
    }

    /// Draws `draws[i]` (with the shapes after it of the same joint and pass); returns how
    /// many it drew.
    fn draw(&mut self, draws: &[Draw], i: usize) -> usize {
        if self.hsd.debug_dl {
            eprintln!("CMD {i} {:?}", draws[i]);
        }
        // A fighter material's lights after its render mode come before anything else but its
        // shapes, whose material setup loads them (`fighter_mobj_setup`).
        if !matches!(draws[i], Draw::Shape { .. })
            && let Some(n) = self.hsd.lights_after_render_mode.take()
        {
            self.load_lights(n);
        }
        match &draws[i] {
            Draw::Camera(c, view) => {
                let mut v = self.game.objs.display.cameras[usize::from(*view)];
                self.hsd.camera_recorded = Some(v.view_mtx);
                // No screen shake and/or rollback camera smoothing: adjust the game camera's
                // drawn view (and optional smoothed FOV) and keep it for the next tick's tags.
                let unshake = if self.hsd.no_screen_shake {
                    crate::cosmetic::Unshake::of(self.game, *c, &v.view_mtx)
                } else {
                    None
                };
                let (shift, drawn_fov) =
                    match self.hsd.rollback_camera.apply(self.game, *c, &v, unshake) {
                        Some((s, fov)) => (Some(s), fov),
                        None => (unshake, None),
                    };
                self.hsd.unshake = shift;
                if self.hsd.no_screen_shake
                    || shift.is_some()
                    || self.hsd.pass_cameras.any_shaking(self.game)
                {
                    self.hsd
                        .pass_cameras
                        .keep(self.game, *c, &v, shift, drawn_fov);
                }
                let shift_active =
                    self.hsd.no_screen_shake || self.hsd.pass_cameras.any_shaking(self.game);
                self.hsd.tags_camera =
                    shift_active && crate::cosmetic::is_tags_camera(self.game, *c);
                if let Some(u) = shift {
                    v.view_mtx = u.camera(&v.view_mtx);
                }
                if let Some(fov) = drawn_fov {
                    v.projection[0] = fov;
                }
                let mut camera_blended = false;
                if let Some(b) = self.blend {
                    let m = &mut self.hsd.motion;
                    let n = m.next_camera(*c);
                    let cam_gen = self.game.objs.cobjs.pool.alloc_gen(c.0);
                    m.current_camera = Some((*c, cam_gen, n));
                    m.camera_b = Some(v);
                    // While no screen shake or rollback camera smoothing shifted a recent pass,
                    // snap the tags camera to B's shifted positions so A's raw tag placement never
                    // leaks in.
                    let tags_shaking = self.hsd.tags_camera
                        && (self.hsd.pass_cameras.any_shaking(self.game)
                            || (self.hsd.no_screen_shake && b.from.any_unshake()));
                    m.camera_blends = crate::blend::camera_blends(self.game, *c, &draws[i + 1..])
                        && !tags_shaking;
                    if m.camera_blends
                        && let Some(x) = b.camera(
                            &self.game.objs,
                            *c,
                            n,
                            &v,
                            self.hsd.no_screen_shake,
                            Some(&self.hsd.pass_cameras),
                        )
                    {
                        v = x;
                        camera_blended = true;
                        self.hsd.rollback_camera.record_rendered(*c, &v);
                    } else if !m.cut_cameras.contains(c) {
                        m.cut_cameras.push(*c);
                    }
                }
                // Fountain of Dreams' reflection: widens in widescreen and enlarges inside the
                // EFB when `fod_reflection_ratio` is set (`Ctx::reflection_rect`). When the
                // reflection camera blended between ticks, keep its pre-widescreen projection+view
                // matrix so the water samples the reflected copy from the same camera.
                let is_reflection =
                    self.is_reflection_camera(*c) || camera_copies_reflection(&draws[i + 1..]);
                if is_reflection && self.hsd.lagless_fod {
                    let mut depth = 1usize;
                    let mut j = i + 1;
                    while j < draws.len() && depth > 0 {
                        match draws[j] {
                            Draw::Camera(_, _) => depth += 1,
                            Draw::EndCamera => depth -= 1,
                            _ => {}
                        }
                        j += 1;
                    }
                    if matches!(draws.get(j), Some(Draw::ReflectionCopy)) {
                        j += 1;
                    }
                    return j - i;
                }
                if is_reflection && camera_blended {
                    let proj = melee_sim::mtx::Mtx34::light_perspective(
                        v.projection[0],
                        v.projection[1],
                        0.49,
                        -0.49,
                        0.5,
                        0.5,
                    );
                    self.hsd.motion.reflection_mtx = Some(proj.concat(&v.view_mtx));
                }
                if is_reflection && let Some((width, height, k)) = self.reflection_rect() {
                    v.viewport[1] = v.viewport[0] + f32::from(width);
                    v.viewport[3] = v.viewport[2] + f32::from(height);
                    v.scissor[1] = v.scissor[0] + width;
                    v.scissor[3] = v.scissor[2] + height;
                    if k != 1.0 {
                        widen(&mut v, k);
                    }
                }
                // Pokémon Stadium's text screen: enlarges inside the EFB when
                // `stadium_screen_ratio` is set (`Ctx::stadium_text_size`).
                else if (self.is_stadium_text_camera(*c)
                    || camera_copies_stadium_text(&draws[i + 1..]))
                    && let Some((width, height)) = self.stadium_text_size()
                {
                    v.viewport[1] = v.viewport[0] + f32::from(width);
                    v.viewport[3] = v.viewport[2] + f32::from(height);
                    v.scissor[1] = v.scissor[0] + width;
                    v.scissor[3] = v.scissor[2] + height;
                }
                // Cameras that draw to the screen (not a shadow's, a magnifier bubble's, or
                // a full-viewport copy camera's like results portraits, Classic's horde intro
                // or the trophy fall's falling fighter, which copy out and clear the EFB);
                // the render pass can't tell, since the frame stays in the shadows' offscreen
                // pass, as the original's does.
                else if v.viewport == [0.0, 640.0, 0.0, 480.0]
                    && let Some(aspect) = self.hsd.widescreen
                    && !crate::blend::fills_screen(self.game, *c, &draws[i + 1..])
                    && !renders_to_copy(&draws[i + 1..])
                {
                    widen(&mut v, aspect / GAME_ASPECT);
                }
                self.camera_begin(&v);
                if self.hsd.offscreen
                    && let Some((s, _)) = self
                        .game
                        .objs
                        .shadows
                        .iter()
                        .find(|(_, s)| s.camera == Some(*c))
                {
                    self.shadow_start(melee_sim::hsd::shadow::ShadowId(s));
                }
                1
            }
            Draw::EndCamera => 1,
            Draw::Lights(n) => {
                self.load_lights(*n);
                1
            }
            Draw::LightsAfterRenderMode(n) => {
                self.hsd.lights_after_render_mode = Some(*n);
                1
            }
            Draw::Rendering(g) => {
                if let Some(g) = *g {
                    self.particles_rendering(g);
                }
                self.hsd.rendering = *g;
                self.hsd.suppress_fd_bg = self.hsd.freeze_fd_background
                    && g.is_some_and(|g| crate::cosmetic::is_fd_background_gobj(self.game, g));
                // PAL stock icons, Center Align 2P HUD (composing cleanly when both apply), and
                // no-screen-shake / rollback tag shifts.
                let pal_fix = match *g {
                    Some(g) if self.hsd.pal_stock_icons => {
                        crate::cosmetic::pal_stock_row(self.game, g)
                    }
                    _ => None,
                };
                let center_fix = match *g {
                    Some(g) if self.hsd.center_align_2p_hud => {
                        crate::cosmetic::center_align_2p_hud(self.game, g)
                    }
                    _ => None,
                };
                self.hsd.model_fix = match (center_fix, pal_fix) {
                    (Some(c), Some(p)) => Some(c.concat(&p)),
                    (Some(c), None) => Some(c),
                    (None, Some(p)) => Some(p),
                    (None, None) => None,
                }
                .or_else(|| {
                    let shift_active =
                        self.hsd.no_screen_shake || self.hsd.pass_cameras.any_shaking(self.game);
                    let g = (*g).filter(|_| shift_active)?;
                    let (game, data) = (self.game, self.data);
                    crate::cosmetic::tag_fix(game, data, &self.hsd.pass_cameras, g)
                });
                // The GObj's own fighter: the fighters' pool keeps a scene's fighters past its
                // end (the next scene's setup makes the original's pool anew), whose GObjs the
                // next scene's take again, so a search by GObj can find an earlier scene's.
                self.hsd.rendering_fighter =
                    g.and_then(|g| match self.game.world.gobj(g).user_data {
                        Some(melee_sim::game::state::UserData::Fighter(f)) => Some(f),
                        _ => None,
                    });
                self.hsd.motion.fighter_snapped = self.blend.is_some_and(|b| {
                    self.hsd
                        .rendering_fighter
                        .is_some_and(|f| b.from.fighter_snapped(self.game, f))
                });
                1
            }
            Draw::Shadows { start, len } => {
                let start = usize::from(*start);
                let named = &self.game.objs.display.shadow_tobjs[start..start + usize::from(*len)];
                self.hsd.shadows.clear();
                self.hsd.shadows.extend_from_slice(named);
                1
            }
            Draw::AppSrt { srt, view, scale } => {
                let (mut view, mut scale) = (self.hsd.unshaken(view), *scale);
                if let Some(b) = self.blend {
                    let n = self.hsd.motion.next_app_srt(*srt);
                    if self.hsd.motion.camera_blends {
                        let idnum = self.game.objs.app_srts[*srt].idnum;
                        let unshake = self.hsd.no_screen_shake;
                        (view, scale) = b.app_srt(
                            *srt,
                            idnum,
                            n,
                            &view,
                            scale,
                            self.hsd.motion.current_camera,
                            unshake,
                            Some(&self.hsd.pass_cameras),
                        );
                    }
                }
                self.hsd.app_srts.insert(*srt, (view, scale));
                1
            }
            Draw::SpecularInit { jobj, vmtx } => {
                self.specular_init(*jobj, vmtx.as_ref());
                1
            }
            Draw::FighterJoint { jobj, vmtx } => {
                self.fighter_joint(*jobj, vmtx.as_ref());
                1
            }
            Draw::Invalidate(mask) => {
                self.invalidate(*mask);
                1
            }
            Draw::Hilight(v) => {
                self.hsd.hilight = *v;
                1
            }
            Draw::Toon(image) => {
                self.hsd.toon = *image;
                1
            }
            Draw::FighterFlags(flags) => {
                self.hsd.fighter_flags = Some(*flags);
                1
            }
            Draw::ItemFlags(flags) => {
                self.hsd.item_flags = Some(*flags);
                1
            }
            Draw::Fog(f) => {
                if self.hsd.freeze_fd_background
                    && crate::cosmetic::is_final_destination_stage(self.game)
                {
                    self.fog_set(None);
                } else {
                    self.fog_set(*f);
                }
                1
            }
            Draw::PointSize(size, tex_offsets) => {
                self.hsd
                    .state
                    .set_point_size(self.gx, *size, u32::from(*tex_offsets));
                1
            }
            Draw::Shape {
                jobj,
                trsp,
                rendermode,
                vmtx,
                ..
            } => {
                // Always consume the first shape (`1 + ...`) so a `NaN` in `vmtx` cannot produce
                // a zero-length run and hang the outer draw loop.
                let n = 1 + draws[i + 1..]
                    .iter()
                    .position(|d| {
                        !matches!(d, Draw::Shape { jobj: j, trsp: t, rendermode: r, vmtx: v, .. }
                            if j == jobj && t == trsp && r == rendermode && v == vmtx)
                    })
                    .unwrap_or(draws.len() - i - 1);
                if !self.hsd.suppress_fd_bg {
                    self.joint_shapes(&draws[i..i + n]);
                }
                n
            }
            Draw::Axes(ends) => {
                self.axes(ends);
                1
            }
            Draw::ZModeDirect {
                compare,
                func,
                update,
            } => {
                self.gx
                    .set_z_mode(u8::from(*compare), *func, u8::from(*update));
                1
            }
            Draw::EraseColor([r, g, b, a]) => {
                self.hsd.erase_color = Some(Color::new(*r, *g, *b, *a));
                1
            }
            Draw::Erase => {
                // A camera whose erase color the display pass set (Fountain of Dreams'
                // reflection, Pokémon Stadium's text) erases in that color, whatever its
                // viewport: with the reflection size code the reflection's covers the screen.
                // The game camera erases in its background color.
                let full = self
                    .hsd
                    .camera
                    .is_some_and(|v| v.viewport == [0.0, 640.0, 0.0, 480.0]);
                let color = match self.hsd.erase_color.take() {
                    Some(c) => c,
                    None if full => self.erase_color(),
                    None => {
                        self.hsd.note_once("an erase without an erase color");
                        Color::new(0, 0, 0, 0xFF)
                    }
                };
                self.erase_screen(color, false);
                1
            }
            Draw::EraseFull => {
                match self.hsd.erase_color.take() {
                    Some(c) => self.erase_screen_alpha(c),
                    None => self.hsd.note_once("an erase without an erase color"),
                }
                1
            }
            Draw::Scissor { x, y, w, h } => {
                self.game_scissor(*x, *y, *w, *h);
                1
            }
            Draw::ResultsCopy { image, x, y, clear } => {
                self.results_copy(*image, *x, *y, *clear);
                1
            }
            Draw::SnapCopy => {
                self.snap_copy();
                1
            }
            Draw::ToyFallCopy { image, x, y, clear } => {
                self.toy_fall_copy(*image, *x, *y, *clear);
                1
            }
            Draw::IntroCopy { image, x, y, clear } => {
                self.intro_horde_copy(*image, *x, *y, *clear);
                1
            }
            Draw::DepthQuad {
                top,
                bottom,
                left,
                right,
            } => {
                self.depth_quad(*top, *bottom, *left, *right);
                1
            }
            Draw::BlurCopy => {
                self.blur_copy();
                1
            }
            Draw::Blur {
                pos,
                scale,
                alpha,
                size,
                tint,
            } => {
                self.blur(*pos, *scale, *alpha, *size, *tint);
                1
            }
            Draw::EraseWithDepth => {
                match self.hsd.erase_color.take() {
                    Some(c) => self.erase_screen(c, true),
                    None => self.hsd.note_once("an erase without an erase color"),
                }
                1
            }
            Draw::SpriteSetup => {
                self.sprite_setup();
                1
            }
            Draw::SObj(s) => {
                self.sobj(*s);
                1
            }
            Draw::MoviePlanes(m) => {
                self.movie_planes(*m);
                1
            }
            Draw::StillPlanes(s) => {
                self.still_planes(*s);
                1
            }
            Draw::SpriteEnd => {
                self.sprite_end();
                1
            }
            Draw::MagnifierErase(slot) => {
                match self.magnifier_erase_color(*slot) {
                    Some(c) => self.erase_screen(c, true),
                    None => self.hsd.note_once("a magnifier bubble without a fighter"),
                }
                1
            }
            Draw::Offscreen(b) => {
                self.start_render(*b);
                1
            }
            Draw::ShadowCopy(s) => {
                self.shadow_copy(*s);
                1
            }
            Draw::ShadowVolume(s) => {
                self.shadow_volume(*s);
                1
            }
            Draw::Particles { .. } => self.particles(draws, i),
            Draw::MagnifierCopy(i) => {
                self.magnifier_copy(*i);
                1
            }
            Draw::RefractCopy => {
                self.refract_copy();
                1
            }
            Draw::RefractEnd => {
                // `lbRefract_800225D4`.
                self.gx.set_tev_direct(0);
                self.gx.set_num_ind_stages(0);
                self.invalidate(crate::hsd::state::STATE_ALL);
                1
            }
            Draw::ReflectionCopy => {
                if !self.hsd.lagless_fod {
                    self.reflection_copy();
                }
                1
            }
            Draw::ScreenCopy {
                screen,
                x,
                y,
                clear,
            } => {
                self.screen_copy(*screen, *x, *y, *clear);
                1
            }
            Draw::SisText(d) => {
                self.sis_text(d);
                1
            }
            Draw::Text(d) => {
                self.devtext(d);
                1
            }
            Draw::Perf(d) => {
                self.perf(d);
                1
            }
            Draw::Quad(_) => {
                let n = draws[i..]
                    .iter()
                    .take_while(|d| matches!(d, Draw::Quad(_)))
                    .count();
                self.quads(draws[i..i + n].iter().filter_map(|d| match d {
                    Draw::Quad(q) => Some(*q),
                    _ => None,
                }));
                n
            }
            Draw::Afterimage(f) => {
                self.afterimage(*f);
                1
            }
            Draw::Debug(d) => {
                self.debug_draw(d);
                1
            }
        }
    }

    /// The erase color of the camera drawing: the game camera's background color.
    fn erase_color(&self) -> Color {
        let cam = &self.game.camera;
        if cam.hidden_layers()[5] {
            Color::new(0, 0, 0, 0xFF)
        } else {
            let [r, g, b] = cam.background_color();
            Color::new(r, g, b, 0xFF)
        }
    }

    /// `HSD_VICopyXFBAsync` for the screen pass: the EFB copied to the XFB and cleared.
    fn copy_xfb(&mut self) {
        // The current render mode's vertical filter: the deflicker filter's unless the game
        // set a mode without it (the opening movie's, `gmMainLib_8015F588(0)`), or a
        // presentation-only override (`hsd.no_deflicker`) disabled the 480i blur.
        let deflicker = !self.hsd.no_deflicker && self.game.main_lib.video.is_none_or(|(_, d)| d);
        let vfilter = if deflicker { &VFILTER } else { &VFILTER_NONE };
        let gx = &mut *self.gx;
        gx.set_copy_filter(GX_FALSE, &[[6, 6]; 12], GX_TRUE, vfilter);
        gx.set_disp_copy_gamma(GX_GM_1_0);
        self.hsd.state.set_color_update(gx, true);
        self.hsd.state.set_alpha_update(gx, true);
        self.hsd.state.set_z_mode(gx, true, GX_LEQUAL, true);
        gx.set_copy_clear(Color::new(0, 0, 0, 0), 0x00FF_FFFF);
        gx.set_copy_clamp(GX_CLAMP_TOP | GX_CLAMP_BOTTOM);
        gx.set_disp_copy_src(
            0,
            0,
            crate::hsd::camera::FB_WIDTH,
            crate::hsd::camera::EFB_HEIGHT,
        );
        let lines = gx.set_disp_copy_y_scale(
            f32::from(crate::hsd::camera::XFB_HEIGHT) / f32::from(crate::hsd::camera::EFB_HEIGHT),
        );
        gx.set_disp_copy_dst(crate::hsd::camera::FB_WIDTH, lines as u16);
        gx.copy_disp(XFB_ADDR, GX_TRUE);
        gx.pix_mode_sync();
        gx.set_draw_done();
    }
}

/// Widescreen: a camera drawing to the screen sees `k` (`aspect / GAME_ASPECT`) times as wide,
/// keeping its height, so the frame, shown at `aspect`, keeps the proportions it has at the
/// game's 73:60. The gameplay camera (the simulation's, which decides who is off screen) stays
/// as it is; only the view widens, and the 2D cameras' content (the HUD) keeps its shape and
/// its place in the 73:60 middle. What's made to cover the screen ([`crate::blend::fills_screen`])
/// isn't widened, so it stretches across the picture.
fn widen(v: &mut melee_sim::hsd::display::CameraView, k: f32) {
    use melee_sim::hsd::cobj;
    match v.projection_type {
        cobj::PERSPECTIVE => v.projection[1] *= k,
        cobj::FRUSTUM | cobj::ORTHO => {
            let [_, _, l, r] = v.projection;
            let (c, h) = ((l + r) / 2.0, (r - l) / 2.0 * k);
            v.projection[2] = c - h;
            v.projection[3] = c + h;
        }
        _ => {}
    }
}

/// The draw immediately following the current camera's `Draw::EndCamera`, if no nested
/// `Draw::Camera` precedes it.
fn draw_after_camera(after: &[Draw]) -> Option<&Draw> {
    let mut iter = after.iter();
    for d in &mut iter {
        match d {
            Draw::EndCamera => return iter.next(),
            Draw::Camera(..) => return None,
            _ => {}
        }
    }
    None
}

/// Whether the camera whose remaining draws start at `after` is immediately followed by
/// `Draw::ReflectionCopy` (covers synthetic tests without a reflection camera GObj).
fn camera_copies_reflection(after: &[Draw]) -> bool {
    matches!(draw_after_camera(after), Some(Draw::ReflectionCopy))
}

/// Whether the camera whose remaining draws start at `after` is immediately followed by a
/// clearing copy of Pokémon Stadium's text screen at `(0, 0)`.
fn camera_copies_stadium_text(after: &[Draw]) -> bool {
    matches!(
        draw_after_camera(after),
        Some(Draw::ScreenCopy {
            screen: melee_sim::game::gr::pokemon_stadium::SCREEN_TEXT,
            x: 0,
            y: 0,
            clear: true,
        })
    )
}

/// Whether a camera whose remaining draws start at `after` renders into an EFB-to-texture copy
/// and clears its region before ending, rather than leaving its picture on screen: results
/// portraits (`ResultsCopy`), Classic's horde intro splashes (`IntroCopy`), the trophy fall's
/// falling fighter (`ToyFallCopy` with `clear`), and magnifier bubbles (`MagnifierCopy`).
/// Widening such a camera compresses its render horizontally inside the fixed console rectangle
/// the copy takes, so the texture draws squashed when placed back on the widened screen.
fn renders_to_copy(after: &[Draw]) -> bool {
    for d in after {
        match d {
            Draw::Camera(..) | Draw::EndCamera => return false,
            Draw::ResultsCopy { clear: true, .. }
            | Draw::IntroCopy { clear: true, .. }
            | Draw::ToyFallCopy { clear: true, .. }
            | Draw::MagnifierCopy(_) => return true,
            _ => {}
        }
    }
    false
}

/// The render mode's vertical filter (`GXNtsc480IntDf`, and progressive scan's with the
/// deflicker filter, `gmMainLib_803D4A80`).
const VFILTER: [u8; 7] = [8, 8, 10, 12, 10, 8, 8];
/// Without the deflicker filter (`GXNtsc480Int`, `GXNtsc480Prog`).
const VFILTER_NONE: [u8; 7] = [0, 0, 21, 22, 21, 0, 0];

#[cfg(test)]
mod tests {
    use super::*;
    use melee_sim::hsd::cobj::{self, CObjId};
    use melee_sim::hsd::display::CameraView;
    use melee_sim::mtx::Mtx34;

    fn full_persp() -> CameraView {
        CameraView {
            viewport: [0.0, 640.0, 0.0, 480.0],
            scissor: [0, 640, 0, 480],
            projection_type: cobj::PERSPECTIVE,
            projection: [20.0, 1.216_667, 0.0, 0.0],
            near: 1.0,
            far: 5000.0,
            view_mtx: Mtx34::IDENTITY,
        }
    }

    fn full_ortho() -> CameraView {
        CameraView {
            viewport: [0.0, 640.0, 0.0, 480.0],
            scissor: [0, 640, 0, 480],
            projection_type: cobj::ORTHO,
            projection: [0.0, -480.0, 0.0, 640.0],
            near: 0.0,
            far: 2.0,
            view_mtx: Mtx34::IDENTITY,
        }
    }

    fn run_camera_projection(
        view: CameraView,
        draws: &[Draw],
        widescreen: Option<f32>,
    ) -> [f32; 4] {
        let mut game = Game::default();
        game.objs.display.cameras = vec![view];
        let data = Archives::default();
        let mut frames = Frames::new();
        frames.hsd.widescreen = widescreen;
        let _ = frames.frame(&game, &data, draws);
        frames.hsd.camera.expect("camera set").projection
    }

    #[test]
    fn renders_to_copy_identifies_offscreen_clearing_cameras() {
        // Results portrait camera: copies into portrait then clears via SHARED_IMAGE.
        assert!(renders_to_copy(&[
            Draw::Erase,
            Draw::ResultsCopy {
                image: 5,
                x: 294,
                y: 132,
                clear: false,
            },
            Draw::ResultsCopy {
                image: 8,
                x: 270,
                y: 124,
                clear: true,
            },
            Draw::EndCamera,
        ]));
        // Classic horde intro copy camera.
        assert!(renders_to_copy(&[
            Draw::IntroCopy {
                image: 0,
                x: 0x82,
                y: 0,
                clear: false,
            },
            Draw::IntroCopy {
                image: 3,
                x: 0x82,
                y: 0,
                clear: true,
            },
            Draw::EndCamera,
        ]));
        // Trophy fall fighter camera (clears) vs frame sprite camera (does not clear).
        assert!(renders_to_copy(&[
            Draw::ToyFallCopy {
                image: 0,
                x: 60,
                y: 0,
                clear: false,
            },
            Draw::ToyFallCopy {
                image: 1,
                x: 60,
                y: 0,
                clear: true,
            },
            Draw::EndCamera,
        ]));
        assert!(!renders_to_copy(&[
            Draw::ToyFallCopy {
                image: 4,
                x: 60,
                y: 0,
                clear: false,
            },
            Draw::EndCamera,
        ]));
        // Magnifier bubble camera.
        assert!(renders_to_copy(&[Draw::MagnifierCopy(0), Draw::EndCamera]));
        // Onscreen cameras must not match: winner camera, refraction copy, or a clear copy
        // belonging to a later camera past EndCamera / next Camera.
        assert!(!renders_to_copy(&[Draw::EndCamera]));
        assert!(!renders_to_copy(&[Draw::RefractCopy, Draw::EndCamera]));
        assert!(!renders_to_copy(&[
            Draw::EndCamera,
            Draw::BlurCopy,
            Draw::Camera(CObjId(1), 0),
        ]));
        assert!(!renders_to_copy(&[
            Draw::EndCamera,
            Draw::ResultsCopy {
                image: 8,
                x: 270,
                y: 124,
                clear: true,
            },
        ]));
    }

    #[test]
    fn widescreen_leaves_offscreen_copy_and_blur_cameras_unwidened() {
        let base = full_persp();
        let ortho = full_ortho();
        let wide_16_9 = Some(16.0 / 9.0);
        let wide_21_9 = Some(21.0 / 9.0);

        for aspect in [wide_16_9, wide_21_9] {
            let k = aspect.unwrap() / GAME_ASPECT;

            // Regular onscreen perspective camera (e.g. winner's big pose) widens by k.
            let onscreen =
                run_camera_projection(base, &[Draw::Camera(CObjId(0), 0), Draw::EndCamera], aspect);
            assert!(
                (onscreen[1] - base.projection[1] * k).abs() < 1e-5,
                "onscreen camera should widen: {onscreen:?}"
            );

            // Results portrait camera stays unwidened.
            let results = run_camera_projection(
                base,
                &[
                    Draw::Camera(CObjId(0), 0),
                    Draw::ResultsCopy {
                        image: 5,
                        x: 294,
                        y: 132,
                        clear: false,
                    },
                    Draw::ResultsCopy {
                        image: 8,
                        x: 270,
                        y: 124,
                        clear: true,
                    },
                    Draw::EndCamera,
                ],
                aspect,
            );
            assert_eq!(results, base.projection);

            // Classic horde intro copy camera stays unwidened.
            let intro = run_camera_projection(
                base,
                &[
                    Draw::Camera(CObjId(0), 0),
                    Draw::IntroCopy {
                        image: 0,
                        x: 0x82,
                        y: 0,
                        clear: false,
                    },
                    Draw::IntroCopy {
                        image: 3,
                        x: 0x82,
                        y: 0,
                        clear: true,
                    },
                    Draw::EndCamera,
                ],
                aspect,
            );
            assert_eq!(intro, base.projection);

            // Trophy fall fighter camera stays unwidened, while frame sprite camera widens.
            let tf_fighter = run_camera_projection(
                base,
                &[
                    Draw::Camera(CObjId(0), 0),
                    Draw::ToyFallCopy {
                        image: 0,
                        x: 60,
                        y: 0,
                        clear: false,
                    },
                    Draw::ToyFallCopy {
                        image: 1,
                        x: 60,
                        y: 0,
                        clear: true,
                    },
                    Draw::EndCamera,
                ],
                aspect,
            );
            assert_eq!(tf_fighter, base.projection);

            let tf_frame = run_camera_projection(
                ortho,
                &[
                    Draw::Camera(CObjId(0), 0),
                    Draw::ToyFallCopy {
                        image: 4,
                        x: 60,
                        y: 0,
                        clear: false,
                    },
                    Draw::EndCamera,
                ],
                aspect,
            );
            assert!(
                ((tf_frame[3] - tf_frame[2]) - 640.0 * k).abs() < 1e-3,
                "trophy fall frame sprite camera should widen: {tf_frame:?}"
            );

            // Clear-screen blur camera fills the screen and stays unwidened.
            let blur = run_camera_projection(
                ortho,
                &[
                    Draw::Camera(CObjId(0), 0),
                    Draw::Blur {
                        pos: [0.0, 0.0],
                        scale: [1.0, 1.0],
                        alpha: 0x32,
                        size: Some(1),
                        tint: 0.5,
                    },
                ],
                aspect,
            );
            assert_eq!(blur, ortho.projection);
        }

        // At 73:60 / 4:3 (widescreen = None), every camera keeps its exact projection.
        assert_eq!(
            run_camera_projection(base, &[Draw::Camera(CObjId(0), 0), Draw::EndCamera], None),
            base.projection
        );
    }

    #[test]
    fn corner_cameras_follow_ratios_and_stay_exact_by_default() {
        use melee_data::archive::{ArchiveId, DataRef};
        use melee_sim::game::gr::{fountain_of_dreams, pokemon_stadium};

        let mut game = Game::default();
        game.gr.raw_parts_mut().izumi.reflection = Some(fountain_of_dreams::Reflection {
            image: Some(DataRef {
                archive: ArchiveId(0),
                offset: 0,
            }),
            desc: pokemon_stadium::screen_image(80, 60, 4),
            ..Default::default()
        });
        game.gr.raw_parts_mut().stadium.screens[pokemon_stadium::SCREEN_TEXT as usize] =
            Some(pokemon_stadium::Screen {
                desc: pokemon_stadium::screen_image(250, 160, 4),
                ..Default::default()
            });

        let refl_view = CameraView {
            viewport: [0.0, 80.0, 0.0, 60.0],
            scissor: [0, 80, 0, 60],
            projection_type: cobj::PERSPECTIVE,
            projection: [30.0, 1.217_333_3, 0.0, 0.0],
            near: 0.1,
            far: 32768.0,
            view_mtx: Mtx34::IDENTITY,
        };
        let text_view = CameraView {
            viewport: [0.0, 250.0, 0.0, 160.0],
            scissor: [0, 250, 0, 160],
            projection_type: cobj::ORTHO,
            projection: [0.0, -160.0, 0.0, 250.0],
            near: 0.1,
            far: 32768.0,
            view_mtx: Mtx34::IDENTITY,
        };
        game.objs.display.cameras = vec![refl_view, text_view];
        let data = Archives::default();

        let refl_draws = [
            Draw::Camera(CObjId(0), 0),
            Draw::EndCamera,
            Draw::ReflectionCopy,
        ];
        let text_draws = [
            Draw::Camera(CObjId(1), 1),
            Draw::EndCamera,
            Draw::ScreenCopy {
                screen: pokemon_stadium::SCREEN_TEXT,
                x: 0,
                y: 0,
                clear: true,
            },
        ];

        // By default (`None`), both corner cameras keep their exact viewport, scissor, and
        // projection.
        let mut f1 = Frames::new();
        let _ = f1.frame(&game, &data, &refl_draws);
        let c1 = f1.hsd.camera.expect("reflection camera");
        assert_eq!(c1.viewport, refl_view.viewport);
        assert_eq!(c1.scissor, refl_view.scissor);
        assert_eq!(c1.projection, refl_view.projection);

        let _ = f1.frame(&game, &data, &text_draws);
        let t1 = f1.hsd.camera.expect("text camera");
        assert_eq!(t1.viewport, text_view.viewport);
        assert_eq!(t1.scissor, text_view.scissor);
        assert_eq!(t1.projection, text_view.projection);

        // With explicit ratios (50%/60% defaults, and 100%/94% full EFB), both enlarge inside the
        // 640x480 EFB.
        for (fod_ratio, (rw, rh), ps_ratio, (tw, th)) in [
            (0.50f32, (320u16, 240u16), 0.60f32, (400u16, 256u16)),
            (1.0, (640, 480), 0.94, (600, 384)),
        ] {
            let mut fs = Frames::new();
            fs.hsd.fod_reflection_ratio = Some(fod_ratio);
            fs.hsd.stadium_screen_ratio = Some(ps_ratio);
            let _ = fs.frame(&game, &data, &refl_draws);
            let cr = fs.hsd.camera.expect("reflection camera");
            assert_eq!(cr.viewport, [0.0, f32::from(rw), 0.0, f32::from(rh)]);
            assert_eq!(cr.scissor, [0, rw, 0, rh]);
            assert_eq!(cr.projection, refl_view.projection);

            let _ = fs.frame(&game, &data, &text_draws);
            let ct = fs.hsd.camera.expect("text camera");
            assert_eq!(ct.viewport, [0.0, f32::from(tw), 0.0, f32::from(th)]);
            assert_eq!(ct.scissor, [0, tw, 0, th]);
            assert_eq!(ct.projection, text_view.projection);
        }

        // In 16:9 widescreen at 50% FoD / 60% PS, reflection enlarges to 468x240 and widens
        // projection, while PS text enlarges to 400x256 and keeps its ortho projection unwidened.
        let mut fw = Frames::new();
        fw.hsd.fod_reflection_ratio = Some(0.50);
        fw.hsd.stadium_screen_ratio = Some(0.60);
        fw.hsd.widescreen = Some(16.0 / 9.0);
        let _ = fw.frame(&game, &data, &refl_draws);
        let cr = fw.hsd.camera.expect("reflection camera");
        assert_eq!(cr.viewport, [0.0, 468.0, 0.0, 240.0]);
        assert_eq!(cr.scissor, [0, 468, 0, 240]);
        let k = 468.0 / 320.0;
        assert!((cr.projection[1] - refl_view.projection[1] * k).abs() < 1e-4);

        let _ = fw.frame(&game, &data, &text_draws);
        let ct = fw.hsd.camera.expect("text camera");
        assert_eq!(ct.viewport, [0.0, 400.0, 0.0, 256.0]);
        assert_eq!(ct.scissor, [0, 400, 0, 256]);
        assert_eq!(ct.projection, text_view.projection);

        // A non-clearing ScreenCopy does not trigger camera enlargement.
        assert!(!camera_copies_stadium_text(&[
            Draw::EndCamera,
            Draw::ScreenCopy {
                screen: pokemon_stadium::SCREEN_TEXT,
                x: 0,
                y: 0,
                clear: false,
            },
        ]));
    }

    /// Piped builds keep `spare` and `spare_bytes` bounded across many frames, reuse pooled
    /// buffers, and skip per-piece mark copying when `wants_marks` is false.
    #[test]
    fn frame_piped_bounds_spares_and_honors_wants_marks() {
        struct Sink {
            wants_marks: bool,
            bytes: Vec<u8>,
            records_seen: usize,
            pieces_seen: usize,
            marks_seen: usize,
        }
        impl Stream for Sink {
            fn piece(&mut self, _space: &Space, bytes: &[u8], marks: &[(u32, u32)]) {
                self.bytes.extend_from_slice(bytes);
                self.pieces_seen += 1;
                self.marks_seen = marks.len();
            }
            fn records(&mut self, _space: &Space, r: &mut Records, marks: &[(u32, u32)]) {
                self.bytes.extend_from_slice(&r.encode());
                self.records_seen += 1;
                self.marks_seen = marks.len();
            }
            fn wants_marks(&self) -> bool {
                self.wants_marks
            }
        }

        let game = Game::default();
        let data = Archives::default();
        // Alternate values so HSD's state cache emits a GX command on every draw, exceeding both
        // `STREAM_PIECE` (bytes) and `RECORDS_PIECE` (ops) so multiple pieces fly per frame.
        let draws: Vec<Draw> = (0..2000u32)
            .map(|i| Draw::PointSize(16 + (i & 1) as u8, 0))
            .collect();

        // Records mode: `spare` must remain bounded at <= SPARE_RECORDS_CAP over many frames.
        let mut rec_frames = Frames::new();
        rec_frames.records = true;
        for i in 0..40 {
            let mut sink = Sink {
                wants_marks: i == 0,
                bytes: Vec::new(),
                records_seen: 0,
                pieces_seen: 0,
                marks_seen: 0,
            };
            rec_frames.frame_piped(&game, &data, &draws, None, &mut sink);
            assert!(sink.records_seen >= 2);
            assert!(!sink.bytes.is_empty());
            if i == 0 {
                assert!(sink.marks_seen > 0);
            } else {
                assert_eq!(sink.marks_seen, 0);
            }
            assert!(
                rec_frames.spare.len() <= SPARE_RECORDS_CAP,
                "frame {i}: spare grew to {}",
                rec_frames.spare.len()
            );
        }
        assert!(!rec_frames.spare.is_empty());

        // Bytes mode: `spare_bytes` stays bounded and pooled across frames.
        let mut byte_frames = Frames::new();
        for i in 0..40 {
            let mut sink = Sink {
                wants_marks: i == 0,
                bytes: Vec::new(),
                records_seen: 0,
                pieces_seen: 0,
                marks_seen: 0,
            };
            byte_frames.frame_piped(&game, &data, &draws, None, &mut sink);
            assert!(sink.pieces_seen >= 2);
            assert!(!sink.bytes.is_empty());
            if i == 0 {
                assert!(sink.marks_seen > 0);
            } else {
                assert_eq!(sink.marks_seen, 0);
            }
            assert!(
                byte_frames.spare_bytes.len() <= SPARE_BYTES_CAP,
                "frame {i}: spare_bytes grew to {}",
                byte_frames.spare_bytes.len()
            );
        }
        assert!(!byte_frames.spare_bytes.is_empty());
    }

    #[test]
    fn nan_view_matrix_in_shape_draw_does_not_hang() {
        let mut game = Game::default();
        let data = Archives::default();
        let jobj =
            melee_sim::hsd::jobj::JObjId::new(game.objs.jobjs.pool.alloc(Default::default()));
        let dobj =
            melee_sim::hsd::dobj::DObjId::new(game.objs.dobjs.pool.alloc(Default::default()));
        let pobj = melee_sim::hsd::pobj::PObjId::new(game.objs.pobjs.pool.alloc(
            melee_sim::hsd::pobj::PObj {
                next: None,
                verts: melee_sim::hsd::pool::OptDataRef::NONE,
                flags: 0,
                n_display: 0,
                display: melee_sim::hsd::pool::OptDataRef::NONE,
                u: melee_sim::hsd::pobj::Binding::Skin(None),
                class: Default::default(),
            },
        ));
        let mut vmtx = melee_sim::mtx::Mtx34::IDENTITY;
        vmtx.m[0][0] = f32::NAN;
        let draws = [Draw::Shape {
            jobj,
            pobj,
            dobj,
            trsp: 0,
            rendermode: 0,
            vmtx: Some(vmtx),
        }];
        let mut frames = Frames::new();
        let _ = frames.frame(&game, &data, &draws);
    }

    #[test]
    fn no_deflicker_overrides_copy_filter_without_mutating_game_state() {
        let data = Archives::default();
        let mut game_on = Game::default();
        game_on.main_lib.video = Some((false, true));
        let mut game_off = Game::default();
        game_off.main_lib.video = Some((false, false));

        let mut f_on = Frames::new();
        let fifo_on = f_on.frame(&game_on, &data, &[]);

        let mut f_off = Frames::new();
        let fifo_off = f_off.frame(&game_off, &data, &[]);
        assert_ne!(
            fifo_on, fifo_off,
            "retail deflicker on vs off must emit different GX vertical filter weights"
        );

        let mut f_override = Frames::new();
        f_override.hsd.no_deflicker = true;
        let fifo_override = f_override.frame(&game_on, &data, &[]);
        assert_eq!(
            fifo_override, fifo_off,
            "hsd.no_deflicker must emit VFILTER_NONE even when game.main_lib.video enables deflicker"
        );
        assert_eq!(game_on.main_lib.video, Some((false, true)));
    }
}
