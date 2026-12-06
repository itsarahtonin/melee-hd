//! Draws a frame's GX stream with melee-gpu (ported from ssbm-rs's renderer), whose frames match
//! Dolphin's software renderer within tolerance: `melee_gx` runs the stream and hands each draw
//! and EFB copy, with the GPU's state, to the renderer, which reads textures, vertex arrays
//! and display lists through the address space ([`Space`]).

use std::cell::RefCell;

use melee_data::archive::Archives;
use melee_gpu::{Renderer, Threaded};
use melee_gx::records::{Counts, Hint, Records};
use melee_gx::{Draw, Memory, Produced, Sink, State};

use crate::mem::Space;
use crate::meshes::Meshes;

pub use melee_gpu::Frame;
pub use melee_gpu::mesh::{Kind as MeshKind, Mesh};
pub use melee_gx::records::Counts as RecordCounts;

/// The GPU's side of a frame: the stream's state, the renderer, and the memory it reads.
pub struct Gpu {
    pub state: State,
    renderer: RefCell<Backend>,
    produced: Vec<Produced>,
    /// How many of the address space's ranges had gone back when the renderer last forgot
    /// theirs ([`Space::reclaims`]).
    reclaims: u64,
    /// The fast renderer's mesh cache ([`Gpu::with_meshes`]): display lists drawn from meshes
    /// decoded once.
    meshes: Option<RefCell<Meshes>>,
    /// Each frame run as it's built ([`Gpu::fast`]).
    streamed: bool,
    /// The last streamed frame's time running its pieces ([`Gpu::fed`]).
    fed: std::time::Duration,
    /// Whether the fast renderer builds its frames as records rather than the GX stream
    /// ([`Gpu::fast`]; `MELEE_RENDER_RECORDS=1` turns them on).
    records: bool,
    /// How the last frame's records drew ([`Gpu::record_counts`]).
    counts: Counts,
    /// Whether any frame has started rendering on this GPU (distinguishes pre-frame-0 resizes
    /// from post-frame-0 resizes where BP clear registers happen to be zero).
    has_drawn: bool,
}

/// Where the renderer runs: on the game's thread, or on threads of its own that work on a frame
/// at once (decoding and transforming the vertices on one, drawing on another), each frame
/// done when the stream's copy to the XFB returns.
enum Backend {
    Here(Box<Renderer>),
    Threaded(Box<Threaded>),
}

impl Backend {
    fn sink(&mut self) -> &mut dyn Sink {
        match self {
            Backend::Here(r) => &mut **r,
            Backend::Threaded(t) => &mut **t,
        }
    }
}

struct Host<'a> {
    space: &'a Space,
    data: &'a Archives,
    renderer: &'a RefCell<Backend>,
    /// Something observing each draw (a check's recorder).
    observer: Option<&'a dyn Observer>,
    meshes: Option<&'a RefCell<Meshes>>,
}

/// Sees each draw and copy with the GPU's state, as the renderer gets them.
pub trait Observer {
    fn draw(&self, state: &State, draw: &Draw<'_>, mem: &dyn Memory);
    fn copy(&self, state: &State, value: u32);
    /// Each command of the stream itself (not those of the display lists it calls).
    fn command(&self, _bytes: &[u8]) {}
    /// A display list drawn from its mesh ([`Gpu::with_meshes`]) in place of its draws, with
    /// its vertices' clip-space positions as the GPU's transforms made them, where they ran on
    /// this thread (F3).
    fn mesh(&self, _state: &State, _mesh: &Mesh, _clips: Option<&[[f32; 4]]>) {}
    /// Each op of a frame's records run ([`Gpu::run_records`]): what [`Observer::command`] is
    /// to the stream.
    fn op(&self) {}
}

/// An observer of a streamed frame ([`Gpu::run_streamed`]), told the frame's marks so far
/// (`Frames::marks`) before each piece runs.
pub trait StreamObserver: Observer {
    fn marks(&self, marks: &[(u32, u32)]);
}

impl Memory for Host<'_> {
    fn read(&self, phys: u32, out: &mut [u8]) {
        self.space.read(self.data, phys, out);
    }

    fn view(&self, phys: u32, len: usize) -> Option<&[u8]> {
        self.space.view(self.data, phys, len)
    }

    fn write_generation(&self) -> Option<u64> {
        Some(self.space.write_gen())
    }

    fn draws(&self) -> bool {
        true
    }

    /// The threaded renderer fetches vertices on its own threads, unless something observes
    /// the draws.
    fn fetches(&self) -> bool {
        self.observer.is_some() || !matches!(*self.renderer.borrow(), Backend::Threaded(_))
    }

    fn command(&self, bytes: &[u8]) {
        if let Some(o) = self.observer {
            o.command(bytes);
        }
    }

    fn draw(&self, state: &State, draw: &Draw<'_>) {
        if let Some(o) = self.observer {
            o.draw(state, draw, self);
        }
        self.renderer.borrow_mut().sink().draw(state, draw, self);
    }

    fn copy(&self, state: &State, value: u32) {
        if let Some(o) = self.observer {
            o.copy(state, value);
        }
        let mut r = self.renderer.borrow_mut();
        r.sink().copy(state, value, self);
        // A check observing the draws sees memory as each copy leaves it, as the console's
        // draws after it do, rather than once the frame's stream has run.
        if self.observer.is_some() {
            for w in r.sink().take_written() {
                self.space.write(w.address, &w.bytes);
            }
        }
    }

    fn op(&self) {
        if let Some(o) = self.observer {
            o.op();
        }
    }

    /// With the mesh cache, a display list drawn from its mesh where it has one.
    fn call(&self, state: &State, phys: u32, size: u32) -> bool {
        let Some(meshes) = self.meshes else {
            return false;
        };
        let Some(parts) = meshes
            .borrow_mut()
            .get(self.space, self.data, state, phys, size, self)
        else {
            return false;
        };
        self.draw_meshes(state, &parts);
        true
    }

    /// With the mesh cache, a shape's display list named by records (its list and its arrays'
    /// vertex descriptions, `hsd::draw`'s `pobj_disp`) drawn from its mesh where it has one.
    fn call_named(&self, state: &State, phys: u32, size: u32, name: Hint) -> bool {
        let Some(meshes) = self.meshes else {
            return false;
        };
        let at = |archive: u32, offset: u32| melee_data::archive::DataRef {
            archive: melee_data::archive::ArchiveId(archive as u16),
            offset,
        };
        let names = (at(name[0], name[1]), at(name[2], name[3]));
        let Some(parts) = meshes
            .borrow_mut()
            .get_named(self.space, self.data, state, names, phys, size, self)
        else {
            return false;
        };
        self.draw_meshes(state, &parts);
        true
    }
}

impl Host<'_> {
    /// Draws a display list's mesh, in its parts.
    fn draw_meshes(&self, state: &State, parts: &crate::meshes::Parts) {
        let mut r = self.renderer.borrow_mut();
        for mesh in parts.iter() {
            if let Some(o) = self.observer {
                let clips = match &mut *r {
                    Backend::Here(r) if r.gpu_transforms => Some(r.mesh_clips(state, mesh)),
                    _ => None,
                };
                o.mesh(state, mesh, clips.as_deref());
            }
            match &mut *r {
                Backend::Here(r) => r.draw_mesh(state, mesh, self),
                Backend::Threaded(t) => t.draw_mesh(state, mesh, self),
            }
        }
    }
}

/// Whether a streamed frame's pieces run on a thread of their own (`Frames::frame_piped`):
/// where the processor runs four threads or more at once (on two cores the thread costs more
/// than it takes off the game thread); `MELEE_RENDER_PIPE` 1 or 0 says so either way.
fn piped() -> bool {
    static PIPED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *PIPED.get_or_init(|| match std::env::var("MELEE_RENDER_PIPE").as_deref() {
        Ok("0") => false,
        Ok("1") => true,
        _ => std::thread::available_parallelism().is_ok_and(|n| n.get() >= 4),
    })
}

/// Whether the fast renderer is asked to build its frames as records (`MELEE_RENDER_RECORDS=1`).
pub fn records_asked() -> bool {
    std::env::var("MELEE_RENDER_RECORDS").as_deref() == Ok("1")
}

/// Memory for a stream run without drawing: the GPU's state follows it, nothing draws.
struct Quiet<'a> {
    space: &'a Space,
    data: &'a Archives,
}

impl Memory for Quiet<'_> {
    fn read(&self, phys: u32, out: &mut [u8]) {
        self.space.read(self.data, phys, out);
    }
}

/// Clears a new renderer's EFB as `GXInit` sets the copy's clear up: black and the farthest
/// depth, color, alpha and depth all written. A new state has none of `GXInit`'s registers
/// yet, and a clear with it writes no depth, leaving the depth buffer as it was made, all
/// nearest: every depth-tested draw of the first frame would fail.
fn clear_new(renderer: &mut Renderer) {
    renderer.clear_efb(&melee_gpu::initial_clear_state());
}

/// The texture an image description (`HSD_ImageDesc` at `d`) and palette (`HSD_TlutDesc` at
/// `tlut`) make, as `HSD_TObjSetup` sets it up: its levels from its largest level of detail when
/// it's mipmapped, its palette as `GXLoadTlut` leaves it in texture memory.
fn prep(
    data: &Archives,
    d: melee_data::archive::DataRef,
    tlut: Option<melee_data::archive::DataRef>,
) -> Option<melee_gpu::TexturePrep> {
    let desc_bytes = data.get(d.archive).data();
    let desc_off = d.offset as usize;
    if desc_off.checked_add(0x10)? > desc_bytes.len() {
        return None;
    }
    let (width, height) = (u32::from(data.u16(d.at(4))), u32::from(data.u16(d.at(6))));
    let format = data.u32(d.at(8));
    let levels = if data.u32(d.at(0xC)) != 0 {
        if desc_off.checked_add(0x18)? > desc_bytes.len() {
            return None;
        }
        // `GXInitTexObjLOD`'s largest level of detail, in sixteenths.
        let max = (data.f32(d.at(0x14)).clamp(0.0, 10.0) * 16.0) as u32;
        max.div_ceil(16) + 1
    } else {
        1
    };
    let image = melee_gx::texture::Image {
        address: 0,
        width,
        height,
        format,
        levels,
    };
    let size = image.checked_size()?;
    let at = data.ptr(d)?;
    let bytes = data
        .get(at.archive)
        .data()
        .get(at.offset as usize..)?
        .get(..size)?;
    let (tlut_format, tlut) = match (melee_gx::texture::palette_entries(format), tlut) {
        (None, _) => (0, Vec::new()),
        (Some(_), None) => return None,
        (Some(_), Some(t)) => {
            if (t.offset as usize).checked_add(0x10)? > data.get(t.archive).data().len() {
                return None;
            }
            let n = usize::from(data.u16(t.at(0xC)));
            let lut = data.ptr(t)?;
            let palette = data
                .get(lut.archive)
                .data()
                .get(lut.offset as usize..)?
                .get(..2 * n)?;
            (data.u32(t.at(4)), palette.to_vec())
        }
    };
    Some(melee_gpu::TexturePrep {
        width,
        height,
        format,
        levels,
        tlut_format,
        tlut,
        bytes: bytes.into(),
    })
}

impl Gpu {
    /// Runs a frame's stream through the GPU's state without drawing it: for frames nobody
    /// looks at, which the frames after still depend on for the registers they set.
    pub fn follow(&mut self, space: &Space, data: &Archives, fifo: &[u8]) {
        let host = Quiet { space, data };
        self.state.feed(&host, fifo, &mut self.produced, false);
        self.produced.clear();
    }

    pub fn new(mut renderer: Renderer) -> Gpu {
        let state = State::new();
        clear_new(&mut renderer);
        Gpu {
            state,
            renderer: RefCell::new(Backend::Here(Box::new(renderer))),
            produced: Vec::new(),
            reclaims: 0,
            meshes: None,
            streamed: false,
            fed: std::time::Duration::ZERO,
            records: false,
            counts: Counts::default(),
            has_drawn: false,
        }
    }

    /// The fast renderer's first parts (docs/fast-renderer.md, F2 and F3): each display list
    /// drawn from a mesh decoded once and kept ([`Meshes`]), rather than fetched and decoded
    /// from the stream every frame, its vertices transformed on the GPU unless the renderer's
    /// `gpu_transforms` is off (F2, whose frames are the exact renderer's).
    pub fn with_meshes(mut self) -> Gpu {
        // A large list in parts, for the transform threads to share out, unless the GPU
        // transforms it.
        let split = match self.renderer.get_mut() {
            Backend::Here(r) => !r.gpu_transforms,
            Backend::Threaded(t) => !t.gpu_transforms(),
        };
        self.meshes = Some(RefCell::new(Meshes::new(split)));
        self
    }

    /// The fast renderer (docs/fast-renderer.md): the meshes ([`Gpu::with_meshes`]) transformed
    /// on the GPU and each draw's state from its material's record, on the renderer's own
    /// threads unless `threaded` is false, where each frame runs as it's built ([`Gpu::draw`]).
    pub fn fast(mut renderer: Renderer, threaded: bool) -> Gpu {
        renderer.gpu_transforms = true;
        renderer.material_records = true;
        renderer.make_ahead();
        let gpu = if threaded {
            Gpu::threaded(renderer)
        } else {
            Gpu::new(renderer)
        };
        let mut gpu = gpu.with_meshes();
        gpu.streamed = true;
        // Records only when asked: on the worker the stream drew 0.04 to 0.14 ms a frame faster
        // (docs/fast-renderer.md, "Records from the `Draw` list").
        gpu.records = records_asked();
        gpu
    }

    /// Whether frames are built as records ([`melee_gx::records`]) rather than the GX stream:
    /// the fast renderer's with `MELEE_RENDER_RECORDS=1` (or [`Gpu::set_records`]).
    pub fn records(&self) -> bool {
        self.records
    }

    /// Builds the fast renderer's frames as records, or as the stream: for a renderer with the
    /// mesh cache (records name the lists its meshes stand for), never the exact one.
    pub fn set_records(&mut self, on: bool) {
        self.records = on && self.meshes.is_some();
    }

    /// How the last frame's records drew: their ops, primitives, and display lists drawn from
    /// meshes by name or by address, or run as the stream's commands (the fallback).
    pub fn record_counts(&self) -> Counts {
        self.counts
    }

    /// Whether this is the fast renderer ([`Gpu::fast`]).
    pub fn is_fast(&self) -> bool {
        self.streamed
    }

    /// Builds and draws a frame with `frames`: the fast renderer on its threads runs it as it's
    /// built ([`Gpu::run_streamed`]), the exact one and the fast one on one thread once `Frames::frame_blended` has built it. Returns
    /// the frames it copied to the XFB.
    pub fn draw(
        &mut self,
        frames: &mut crate::frame::Frames,
        game: &melee_sim::game::state::Game,
        data: &Archives,
        draws: &[melee_sim::hsd::display::Draw],
        blend: Option<crate::blend::Blend<'_>>,
    ) -> Vec<Frame> {
        // On one thread nothing draws beside the build: the stream in pieces only costs.
        let threaded = matches!(*self.renderer.borrow(), Backend::Threaded(_));
        if self.streamed && threaded {
            self.run_streamed(frames, game, data, draws, blend, None)
        } else if self.records {
            frames.records = true;
            let r = frames.frame_records(game, data, draws, blend);
            let images = self.run_records(&frames.space, data, &r, None);
            frames.give_back(r);
            images
        } else {
            let fifo = frames.frame_blended(game, data, draws, blend);
            let images = self.run(&frames.space, data, &fifo, None);
            frames.give_back_fifo(fifo);
            images
        }
    }

    /// The mesh cache, with [`Gpu::with_meshes`].
    pub fn meshes(&self) -> Option<std::cell::Ref<'_, Meshes>> {
        self.meshes.as_ref().map(RefCell::borrow)
    }

    /// The renderer on threads of its own (`melee_gpu::Threaded::spawn_synced`): the same
    /// frames, the work on a frame split across three threads.
    pub fn threaded(mut renderer: Renderer) -> Gpu {
        let mut state = State::new();
        clear_new(&mut renderer);
        state.track_changes();
        Gpu {
            state,
            renderer: RefCell::new(Backend::Threaded(Box::new(Threaded::spawn_synced(
                renderer,
            )))),
            produced: Vec::new(),
            reclaims: 0,
            meshes: None,
            streamed: false,
            fed: std::time::Duration::ZERO,
            records: false,
            counts: Counts::default(),
            has_drawn: false,
        }
    }

    /// Makes the renderer's EFB `scale` times the console's tall and `width` wide for its 640
    /// (a resized window's), between frames, in place (`melee_gpu::Renderer::resize_efb`),
    /// and clears it as the last frame's copy to the XFB left the old one. The renderer, its
    /// textures, pipelines and threads stay, and so does the GPU's state: the stream sets much
    /// of it once (`GXInit`, at the first frame) or only when it changes (HSD's state cache),
    /// so the frames after need it as it is.
    pub fn resize_efb(&mut self, scale: u32, width: u32) {
        let clear_default = !self.has_drawn;
        match self.renderer.get_mut() {
            Backend::Here(r) => {
                r.resize_efb(scale, width);
                if clear_default {
                    r.clear_efb(&melee_gpu::initial_clear_state());
                } else {
                    r.clear_efb(&self.state);
                }
            }
            Backend::Threaded(t) => {
                if clear_default {
                    t.resize_efb_with_default_clear(scale, width);
                } else {
                    t.resize_efb(&self.state, scale, width);
                }
            }
        }
    }

    /// Waits for what was sent to be drawn and every specialized pipeline asked for to be made,
    /// and counts the draw calls with and without them afresh: a warm-up's end
    /// (`melee_gpu::Renderer::finish_specialized`).
    pub fn finish_specialized(&mut self) {
        match self.renderer.get_mut() {
            Backend::Here(r) => r.finish_specialized(),
            Backend::Threaded(t) => t.finish_specialized(),
        }
    }

    /// Decodes the meshes of every shape the game holds before anything draws them
    /// ([`Meshes::prepare`]), with the fast renderer's mesh cache: how many.
    pub fn prepare_meshes(
        &mut self,
        space: &Space,
        game: &melee_sim::game::state::Game,
        data: &Archives,
    ) -> usize {
        match &mut self.meshes {
            Some(m) => m.get_mut().prepare(space, data, &game.objs.pobjs),
            None => 0,
        }
    }

    /// Makes the textures of every texture object the game holds (`game.objs.tobjs`: the
    /// stage's, the fighters', the interface's, shown or not yet) before anything draws them
    /// (`melee_gpu::Renderer::prepare_textures`): a match's start, whose first frames would
    /// otherwise decode a hundred or more. Each is keyed by its bytes, so a draw of it takes it
    /// wherever its image is; one whose drawing sets it up otherwise (another level count, a
    /// palette not loaded whole) is made as before when drawn. Returns how many were made.
    pub fn prepare_textures(
        &mut self,
        game: &melee_sim::game::state::Game,
        data: &Archives,
    ) -> usize {
        use melee_sim::hsd::tobj::ImageRef;
        let tobjs = &game.objs.tobjs.pool;
        let mut preps = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for h in tobjs.handles() {
            let Some(o) = tobjs.get(h).filter(|_| !tobjs.is_free(h)) else {
                continue;
            };
            let Some(ImageRef::Data(d)) = o.imagedesc else {
                continue;
            };
            let tlut = o.tlut.get();
            if !seen.insert((d, tlut)) {
                continue;
            }
            if let Some(p) = prep(data, d, tlut) {
                preps.push(p);
            }
        }
        match self.renderer.get_mut() {
            Backend::Here(r) => r.prepare_textures(&preps),
            Backend::Threaded(t) => t.prepare_textures(preps),
        }
    }

    /// The renderer on this thread, to set or read directly; none while it runs on its own.
    pub fn renderer(&self) -> Option<std::cell::RefMut<'_, Renderer>> {
        std::cell::RefMut::filter_map(self.renderer.borrow_mut(), |b| match b {
            Backend::Here(r) => Some(&mut **r),
            Backend::Threaded(_) => None,
        })
        .ok()
    }

    /// The renderer, its threads stopped once they've drawn what they were sent.
    pub fn into_renderer(self) -> Renderer {
        match self.renderer.into_inner() {
            Backend::Here(r) => *r,
            Backend::Threaded(t) => t.into_renderer(),
        }
    }

    /// Has the EFB copies in texture formats `formats` also written to memory from the next
    /// copy on (`Renderer::copies_to_memory`), still sampled from the GPU: the player's
    /// Camera Mode snapshot, whose pixels the game takes from memory.
    pub fn set_copies_to_memory(&mut self, formats: Vec<u32>) {
        match &mut *self.renderer.borrow_mut() {
            Backend::Here(r) => r.copies_to_memory = formats,
            Backend::Threaded(t) => t.set_copies_to_memory(formats),
        }
    }

    /// Has the renderer forget what it kept of the images `what` that `space` has made: the
    /// copies from the EFB into them (and their bytes' hashes), as if none had been made there.
    /// A replay viewer's seek on Pokémon Stadium forgets the screens' copies the frames before
    /// it made (`melee-player`'s `viewer`), then draws the frames that make the target's.
    pub fn forget_images(&mut self, space: &Space, what: &[crate::mem::Dynamic]) {
        let sink = self.renderer.get_mut().sink();
        for &w in what {
            if let Some((start, end)) = space.dynamic_span(w) {
                sink.forget_memory(start, end);
            }
        }
    }

    /// Has the renderer forget what it kept by address of the ranges the address space gave
    /// back since it last did: their addresses may hold other archives' bytes now.
    fn forget_reclaimed(&mut self, space: &Space) {
        let now = space.reclaims();
        if now == self.reclaims {
            return;
        }
        let gone = space
            .reclaimed_since(self.reclaims)
            .unwrap_or_else(|| vec![(crate::mem::ARCHIVES.start, crate::mem::DYNAMIC_END)]);
        let sink = self.renderer.get_mut().sink();
        for (start, end) in gone {
            sink.forget_memory(start, end);
        }
        self.reclaims = now;
    }

    /// How long the last streamed frame's game thread spent running its stream's pieces
    /// (through melee-gx to the renderer), beside building them.
    pub fn fed(&self) -> std::time::Duration {
        self.fed
    }

    /// How long the last frame's end waited for the renderer's threads (zero on one thread).
    pub fn waited(&self) -> std::time::Duration {
        match &*self.renderer.borrow() {
            Backend::Threaded(t) => t.waited(),
            Backend::Here(_) => std::time::Duration::ZERO,
        }
    }

    /// Runs a frame's stream; returns the frames it copied to the XFB.
    pub fn run(
        &mut self,
        space: &Space,
        data: &Archives,
        fifo: &[u8],
        observer: Option<&dyn Observer>,
    ) -> Vec<Frame> {
        self.begin(space);
        self.feed(space, data, fifo, observer);
        self.end(space)
    }

    /// Runs a frame's records ([`crate::frame::Frames::frame_records`]); returns the frames it
    /// copied to the XFB.
    pub fn run_records(
        &mut self,
        space: &Space,
        data: &Archives,
        records: &Records,
        observer: Option<&dyn Observer>,
    ) -> Vec<Frame> {
        self.begin(space);
        self.counts = Counts::default();
        self.feed_records(space, data, records, observer);
        self.end(space)
    }

    /// Builds a frame with `frames` and runs its stream in pieces as it's built
    /// (`Frames::frame_streamed`), so the renderer's threads draw its first draws while the
    /// rest are built; returns the frames it copied to the XFB. The frame is the one
    /// [`Gpu::run`] draws from `Frames::frame_blended`'s stream.
    pub fn run_streamed(
        &mut self,
        frames: &mut crate::frame::Frames,
        game: &melee_sim::game::state::Game,
        data: &Archives,
        draws: &[melee_sim::hsd::display::Draw],
        blend: Option<crate::blend::Blend<'_>>,
        observer: Option<&(dyn StreamObserver + Sync)>,
    ) -> Vec<Frame> {
        struct StreamTo<'a, 'g> {
            gpu: &'g mut Gpu,
            data: &'a Archives,
            observer: Option<&'a (dyn StreamObserver + Sync)>,
        }
        impl crate::frame::Stream for StreamTo<'_, '_> {
            fn start(&mut self, space: &Space) {
                self.gpu.begin(space);
            }
            fn piece(&mut self, space: &Space, bytes: &[u8], marks: &[(u32, u32)]) {
                if let Some(o) = self.observer {
                    o.marks(marks);
                }
                let o = self.observer.map(|o| o as &dyn Observer);
                let t = std::time::Instant::now();
                self.gpu.feed(space, self.data, bytes, o);
                self.gpu.fed += t.elapsed();
            }
            fn records(&mut self, space: &Space, r: &mut Records, marks: &[(u32, u32)]) {
                if let Some(o) = self.observer {
                    o.marks(marks);
                }
                let o = self.observer.map(|o| o as &dyn Observer);
                let t = std::time::Instant::now();
                self.gpu.feed_records(space, self.data, r, o);
                self.gpu.fed += t.elapsed();
            }
            fn wants_marks(&self) -> bool {
                self.observer.is_some()
            }
        }
        self.fed = std::time::Duration::ZERO;
        self.counts = Counts::default();
        frames.records = self.records;
        // On the renderer's threads its pieces run on a thread of their own
        // (`MELEE_RENDER_PIPE=0` runs them on the game thread).
        let threaded = matches!(*self.renderer.borrow(), Backend::Threaded(_));
        let mut to = StreamTo {
            gpu: self,
            data,
            observer,
        };
        if threaded && piped() {
            frames.frame_piped(game, data, draws, blend, &mut to);
            return self.end(&frames.space);
        }
        frames.frame_streamed(game, data, draws, blend, &mut to);
        self.end(&frames.space)
    }

    /// A frame's run starts: the renderer forgets the ranges the address space gave back, the
    /// mesh cache starts its frame.
    fn begin(&mut self, space: &Space) {
        self.has_drawn = true;
        self.forget_reclaimed(space);
        if let Some(m) = &mut self.meshes {
            m.get_mut().begin_frame();
        }
    }

    /// Runs the frame's stream's next bytes.
    fn feed(
        &mut self,
        space: &Space,
        data: &Archives,
        fifo: &[u8],
        observer: Option<&dyn Observer>,
    ) {
        if space.reclaims() != self.reclaims {
            self.forget_reclaimed(space);
        }
        let host = Host {
            space,
            data,
            renderer: &self.renderer,
            observer,
            meshes: self.meshes.as_ref(),
        };
        self.state.feed(&host, fifo, &mut self.produced, false);
        self.produced.clear();
    }

    /// Runs the frame's next records.
    fn feed_records(
        &mut self,
        space: &Space,
        data: &Archives,
        records: &Records,
        observer: Option<&dyn Observer>,
    ) {
        if space.reclaims() != self.reclaims {
            self.forget_reclaimed(space);
        }
        let host = Host {
            space,
            data,
            renderer: &self.renderer,
            observer,
            meshes: self.meshes.as_ref(),
        };
        self.state
            .run_records(&host, records, &mut self.produced, false, &mut self.counts);
        self.produced.clear();
    }

    /// The frame's run ends: what its copies wrote goes to memory, and the frames it copied to
    /// the XFB are handed back.
    fn end(&mut self, space: &Space) -> Vec<Frame> {
        let mut r = self.renderer.borrow_mut();
        for w in r.sink().take_written() {
            space.write(w.address, &w.bytes);
        }
        match &mut *r {
            Backend::Here(r) => r.take_frames(),
            Backend::Threaded(t) => t.take_frames(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gx::{Color, Gx, enums::*};
    use crate::mem::Dynamic;

    /// A mid-frame `Space` reclaim (such as a dynamic image growth or archive wrap during a
    /// streamed frame after `Gpu::begin`) triggers `forget_reclaimed` before `feed` and
    /// `feed_records` forward subsequent work.
    #[test]
    fn mid_frame_reclaim_syncs_before_feed_and_feed_records() {
        let Some(renderer) = melee_gpu::testing::renderer() else {
            return;
        };
        let mut gpu = Gpu::new(renderer);
        let space = Space::default();
        let data = Archives::default();

        space.begin_frame(&[]);
        gpu.begin(&space);
        assert_eq!(gpu.reclaims, 0);

        // Grow a dynamic image mid-frame to trigger a Space reclaim without calling `gpu.begin`.
        let _ = space.dynamic(Dynamic::Shadow(0), 64);
        let _ = space.dynamic(Dynamic::Shadow(0), 128);
        assert!(space.reclaims() > gpu.reclaims);

        gpu.feed(&space, &data, &[], None);
        assert_eq!(
            gpu.reclaims,
            space.reclaims(),
            "feed must forget mid-frame reclaimed spans"
        );

        // Trigger another mid-frame reclaim and verify `feed_records` catches it too.
        let _ = space.dynamic(Dynamic::Shadow(0), 256);
        assert!(space.reclaims() > gpu.reclaims);

        gpu.feed_records(&space, &data, &Records::default(), None);
        assert_eq!(
            gpu.reclaims,
            space.reclaims(),
            "feed_records must forget mid-frame reclaimed spans"
        );
    }

    /// Calling `Gpu::resize_efb` before any frame has initialized BP clear registers must clear
    /// EFB depth to farthest (`0xFF_FFFF` / `1.0`) rather than leaving it `0.0` (which would
    /// depth-reject all 3D geometry on frame 0).
    #[test]
    fn pre_frame_zero_resize_efb_clears_depth_to_far() {
        for threaded in [false, true] {
            let Some(mut renderer) = melee_gpu::testing::renderer() else {
                return;
            };
            renderer.xfb_on_gpu = true;
            renderer.xfb_readback = true;
            let mut gpu = if threaded {
                Gpu::threaded(renderer)
            } else {
                Gpu::new(renderer)
            };
            // Pre-frame-0 resize changes EFB dimensions, allocating a fresh zeroed depth buffer.
            assert_eq!(gpu.state.bp[0x40], 0);
            assert_eq!(gpu.state.bp[0x51], 0);
            gpu.resize_efb(1, 800);

            // Issue a single depth-tested (LEQUAL) red quad at z = 0.0 (depth 0.5) without
            // clearing the EFB first: it passes only if `resize_efb` cleared depth to 1.0.
            let mut gx = Gx::new();
            gx.init();
            gx.set_viewport(0.0, 0.0, 640.0, 480.0, 0.0, 1.0);
            gx.set_scissor(0, 0, 640, 480);
            gx.set_scissor_box_offset(0, 0);
            gx.set_cull_mode(GX_CULL_NONE);
            gx.set_z_mode(GX_TRUE, GX_LEQUAL, GX_TRUE);
            gx.set_color_update(GX_TRUE);
            gx.set_alpha_update(GX_TRUE);
            gx.set_blend_mode(GX_BM_NONE, GX_BL_ONE, GX_BL_ZERO, GX_LO_CLEAR);
            gx.set_alpha_compare(GX_ALWAYS, 0, GX_AOP_AND, GX_ALWAYS, 0);
            gx.set_num_chans(1);
            gx.set_num_tex_gens(0);
            gx.set_num_tev_stages(1);
            gx.set_tev_order(GX_TEVSTAGE0, GX_TEXCOORD_NULL, GX_TEXMAP_NULL, GX_COLOR0A0);
            gx.set_tev_op(GX_TEVSTAGE0, GX_PASSCLR);
            gx.set_chan_ctrl(
                GX_COLOR0A0,
                GX_FALSE,
                GX_SRC_REG,
                GX_SRC_VTX,
                0,
                GX_DF_NONE,
                GX_AF_NONE,
            );
            let ortho = [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, -0.5, -0.5],
                [0.0, 0.0, 0.0, 1.0],
            ];
            gx.set_projection(&ortho, GX_ORTHOGRAPHIC);
            let id = [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
            ];
            gx.load_pos_mtx_imm(&id, GX_PNMTX0);
            gx.set_current_mtx(GX_PNMTX0);
            gx.clear_vtx_desc();
            gx.set_vtx_desc(GX_VA_POS, GX_DIRECT);
            gx.set_vtx_desc(GX_VA_CLR0, GX_DIRECT);
            gx.set_vtx_attr_fmt(GX_VTXFMT0, GX_VA_POS, GX_POS_XYZ, GX_F32, 0);
            gx.set_vtx_attr_fmt(GX_VTXFMT0, GX_VA_CLR0, GX_CLR_RGBA, GX_RGBA8, 0);
            gx.begin(GX_QUADS, GX_VTXFMT0, 4);
            for (x, y) in [(-1.0, 1.0), (1.0, 1.0), (1.0, -1.0), (-1.0, -1.0)] {
                gx.position3f32(x, y, 0.0);
                gx.color4u8(255, 0, 0, 255);
            }
            gx.end();
            gx.set_disp_copy_src(0, 0, 640, 480);
            gx.set_disp_copy_dst(640, 480);
            gx.set_disp_copy_y_scale(1.0);
            gx.set_copy_filter(GX_FALSE, &[[6, 6]; 12], GX_TRUE, &[0, 0, 21, 22, 21, 0, 0]);
            gx.set_copy_clear(Color::new(0, 0, 0, 255), 0xFF_FFFF);
            gx.copy_disp(0, GX_FALSE);

            let fifo = gx.take_fifo();
            let space = Space::default();
            let data = Archives::default();
            let frame = gpu
                .run(&space, &data, &fifo, None)
                .pop()
                .expect("a copied frame");
            let at = ((frame.height / 2 * frame.width + frame.width / 2) * 4) as usize;
            let px = &frame.rgba[at..at + 4];
            assert!(
                px[0] > 200 && px[1] < 40 && px[2] < 40,
                "threaded={threaded}: depth-tested red quad was rejected after pre-frame-0 resize_efb: {px:?}"
            );
        }
    }

    /// On `Threaded`, pre-frame-0 `Gpu::resize_efb` must clear depth to far without mutating the
    /// render thread's persistent GX state (so a subsequent no-op `bp[0x40] = 0` write is never
    /// desynced), and a post-frame-0 `Gpu::resize_efb` when `bp[0x40] == 0 && bp[0x51] == 0`
    /// must preserve persistent GX state instead of re-applying `initial_clear_state`.
    #[test]
    fn threaded_resize_efb_preserves_persistent_gx_state() {
        let Some(mut renderer) = melee_gpu::testing::renderer() else {
            return;
        };
        renderer.xfb_on_gpu = true;
        renderer.xfb_readback = true;
        let mut gpu = Gpu::threaded(renderer);
        let space = Space::default();
        let data = Archives::default();

        // Drain the initial all-zeros delta (render thread also starts at `State::new()`), so a
        // subsequent `GXSetZMode(GX_FALSE, GX_NEVER, GX_FALSE)` (`bp[0x40] = 0`) is a no-op on
        // the main thread and will not be resent unless the render thread stayed synced at 0.
        let _ = gpu.state.take_delta();
        assert!(!gpu.has_drawn);
        gpu.resize_efb(1, 800);

        let emit_quad = |gx: &mut Gx, z: f32, r: u8, g: u8, b: u8| {
            gx.begin(GX_QUADS, GX_VTXFMT0, 4);
            for (x, y) in [(-1.0, 1.0), (1.0, 1.0), (1.0, -1.0), (-1.0, -1.0)] {
                gx.position3f32(x, y, z);
                gx.color4u8(r, g, b, 255);
            }
            gx.end();
        };

        // Initialize `Gx`'s software register headers via `gx.init()` and discard its FIFO so
        // Frame 0's stream never writes `bp[0x40] = 0x17` before writing `bp[0x40] = 0`.
        let mut gx = Gx::new();
        gx.init();
        let _ = gx.take_fifo();

        // Frame 0: verify `bp[0x40]` stayed 0 on the render thread (depth test disabled) by
        // drawing a near red quad (depth 0.25) followed by a far green quad (depth 0.75). If
        // `resize_efb` had overwritten render-thread `bp[0x40]` to `0x17`, the green quad would
        // be depth-rejected because `GXSetZMode(FALSE, NEVER, FALSE)` is dropped as a no-op.
        gx.set_pixel_fmt(GX_PF_RGB8_Z24, GX_ZC_LINEAR);
        gx.set_viewport(0.0, 0.0, 640.0, 480.0, 0.0, 1.0);
        gx.set_scissor(0, 0, 640, 480);
        gx.set_scissor_box_offset(0, 0);
        gx.set_cull_mode(GX_CULL_NONE);
        gx.set_z_mode(GX_FALSE, GX_NEVER, GX_FALSE);
        gx.set_color_update(GX_TRUE);
        gx.set_alpha_update(GX_TRUE);
        gx.set_blend_mode(GX_BM_NONE, GX_BL_ONE, GX_BL_ZERO, GX_LO_CLEAR);
        gx.set_alpha_compare(GX_ALWAYS, 0, GX_AOP_AND, GX_ALWAYS, 0);
        gx.set_num_chans(1);
        gx.set_num_tex_gens(0);
        gx.set_num_tev_stages(1);
        gx.set_tev_swap_mode_table(
            GX_TEV_SWAP0,
            GX_CH_RED,
            GX_CH_GREEN,
            GX_CH_BLUE,
            GX_CH_ALPHA,
        );
        gx.set_tev_swap_mode(GX_TEVSTAGE0, GX_TEV_SWAP0, GX_TEV_SWAP0);
        gx.set_tev_order(GX_TEVSTAGE0, GX_TEXCOORD_NULL, GX_TEXMAP_NULL, GX_COLOR0A0);
        gx.set_tev_op(GX_TEVSTAGE0, GX_PASSCLR);
        gx.set_chan_ctrl(
            GX_COLOR0A0,
            GX_FALSE,
            GX_SRC_REG,
            GX_SRC_VTX,
            0,
            GX_DF_NONE,
            GX_AF_NONE,
        );
        let ortho = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, -0.5, -0.5],
            [0.0, 0.0, 0.0, 1.0],
        ];
        gx.set_projection(&ortho, GX_ORTHOGRAPHIC);
        let id = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
        ];
        gx.load_pos_mtx_imm(&id, GX_PNMTX0);
        gx.set_current_mtx(GX_PNMTX0);
        gx.clear_vtx_desc();
        gx.set_vtx_desc(GX_VA_POS, GX_DIRECT);
        gx.set_vtx_desc(GX_VA_CLR0, GX_DIRECT);
        gx.set_vtx_attr_fmt(GX_VTXFMT0, GX_VA_POS, GX_POS_XYZ, GX_F32, 0);
        gx.set_vtx_attr_fmt(GX_VTXFMT0, GX_VA_CLR0, GX_CLR_RGBA, GX_RGBA8, 0);
        emit_quad(&mut gx, 0.5, 255, 0, 0);
        emit_quad(&mut gx, -0.5, 0, 255, 0);
        gx.set_disp_copy_src(0, 0, 640, 480);
        gx.set_disp_copy_dst(640, 480);
        gx.set_disp_copy_y_scale(1.0);
        gx.set_copy_filter(GX_FALSE, &[[6, 6]; 12], GX_TRUE, &[0, 0, 21, 22, 21, 0, 0]);
        gx.set_copy_clear(Color::new(0, 0, 0, 255), 0);
        gx.copy_disp(0, GX_FALSE);

        let frame0 = gpu
            .run(&space, &data, &gx.take_fifo(), None)
            .pop()
            .expect("frame 0");
        let center = |frame: &Frame| {
            let at = ((frame.height / 2 * frame.width + frame.width / 2) * 4) as usize;
            [
                frame.rgba[at],
                frame.rgba[at + 1],
                frame.rgba[at + 2],
                frame.rgba[at + 3],
            ]
        };
        let px0 = center(&frame0);
        assert!(
            px0[0] < 40 && px0[1] > 200 && px0[2] < 40,
            "pre-frame-0 resize_efb desynced render-thread bp[0x40]: expected green, got {px0:?}"
        );

        // Now `has_drawn` is true while `bp[0x40] == 0 && bp[0x51] == 0`. A post-frame-0 resize
        // must preserve persistent GX state (viewport, projection, TEV, z-mode) rather than
        // sending `initial_clear_state()`.
        assert!(gpu.has_drawn);
        assert_eq!(gpu.state.bp[0x40], 0);
        assert_eq!(gpu.state.bp[0x51], 0);
        gpu.resize_efb(1, 640);

        gx.set_z_mode(GX_FALSE, GX_NEVER, GX_FALSE);
        emit_quad(&mut gx, 0.5, 255, 0, 0);
        emit_quad(&mut gx, -0.5, 0, 255, 0);
        gx.copy_disp(0, GX_FALSE);

        let frame1 = gpu
            .run(&space, &data, &gx.take_fifo(), None)
            .pop()
            .expect("frame 1");
        let px1 = center(&frame1);
        assert!(
            px1[0] < 40 && px1[1] > 200 && px1[2] < 40,
            "post-frame-0 resize_efb desynced persistent GX state: expected green, got {px1:?}"
        );
    }

    #[test]
    fn prep_rejects_zero_dimension_and_oversized_image_descriptors() {
        let mut archives = Archives::default();
        for (w, h, fmt) in [
            (0u16, 0u16, 0u32),
            (0, 8, 0),
            (8, 0, 0),
            (65535, 65535, 6),
            (1025, 8, 6),
            (8, 8, 99),
        ] {
            let mut body = vec![0u8; 0x40];
            body[4..6].copy_from_slice(&w.to_be_bytes());
            body[6..8].copy_from_slice(&h.to_be_bytes());
            body[8..12].copy_from_slice(&fmt.to_be_bytes());
            let mut file = vec![0u8; 0x20];
            file.extend_from_slice(&body);
            // Add a relocation at offset 0 pointing to offset 0x20 so `data.ptr(d)` succeeds.
            file.extend_from_slice(&0u32.to_be_bytes());
            let len = file.len() as u32;
            file[..4].copy_from_slice(&len.to_be_bytes());
            file[4..8].copy_from_slice(&(body.len() as u32).to_be_bytes());
            file[8..12].copy_from_slice(&1u32.to_be_bytes());
            body[0..4].copy_from_slice(&0x20u32.to_be_bytes());
            file[0x20..0x24].copy_from_slice(&0x20u32.to_be_bytes());
            let id = archives.add(melee_data::archive::Archive::parse(&file).expect("valid DAT"));
            let d = melee_data::archive::DataRef {
                archive: id,
                offset: 0,
            };
            assert!(
                prep(&archives, d, None).is_none(),
                "invalid {w}x{h} fmt={fmt} image descriptor must return None"
            );
        }
    }
}
