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
    let mut s = State::new();
    // `GXSetZMode(GX_TRUE, GX_LEQUAL, GX_TRUE)`, color and alpha updates, the clear's depth.
    s.bp[0x40] = 0x17;
    s.bp[0x41] = 0x18;
    s.bp[0x51] = 0xFF_FFFF;
    renderer.clear_efb(&s);
}

/// The texture an image description (`HSD_ImageDesc` at `d`) and palette (`HSD_TlutDesc` at
/// `tlut`) make, as `HSD_TObjSetup` sets it up: its levels from its largest level of detail when
/// it's mipmapped, its palette as `GXLoadTlut` leaves it in texture memory.
fn prep(
    data: &Archives,
    d: melee_data::archive::DataRef,
    tlut: Option<melee_data::archive::DataRef>,
) -> Option<melee_gpu::TexturePrep> {
    let (width, height) = (u32::from(data.u16(d.at(4))), u32::from(data.u16(d.at(6))));
    let format = data.u32(d.at(8));
    let levels = if data.u32(d.at(0xC)) != 0 {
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
    let at = data.ptr(d)?;
    let bytes = data
        .get(at.archive)
        .data()
        .get(at.offset as usize..)?
        .get(..image.size() as usize)?;
    let (tlut_format, tlut) = match (melee_gx::texture::palette_entries(format), tlut) {
        (None, _) => (0, Vec::new()),
        (Some(_), None) => return None,
        (Some(_), Some(t)) => {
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
            self.run(&frames.space, data, &fifo, None)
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
        }
    }

    /// Makes the renderer's EFB `scale` times the console's tall and `width` wide for its 640
    /// (a resized window's), between frames, in place (`melee_gpu::Renderer::resize_efb`),
    /// and clears it as the last frame's copy to the XFB left the old one. The renderer, its
    /// textures, pipelines and threads stay, and so does the GPU's state: the stream sets much
    /// of it once (`GXInit`, at the first frame) or only when it changes (HSD's state cache),
    /// so the frames after need it as it is.
    pub fn resize_efb(&mut self, scale: u32, width: u32) {
        match self.renderer.get_mut() {
            Backend::Here(r) => {
                r.resize_efb(scale, width);
                r.clear_efb(&self.state);
            }
            Backend::Threaded(t) => t.resize_efb(&self.state, scale, width),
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
            if !seen.insert((d, o.tlut)) {
                continue;
            }
            if let Some(p) = prep(data, d, o.tlut) {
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
        struct To<'a, 'g> {
            gpu: &'g mut Gpu,
            data: &'a Archives,
            observer: Option<&'a (dyn StreamObserver + Sync)>,
        }
        impl crate::frame::Stream for To<'_, '_> {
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
        }
        self.fed = std::time::Duration::ZERO;
        self.counts = Counts::default();
        frames.records = self.records;
        // On the renderer's threads its pieces run on a thread of their own
        // (`MELEE_RENDER_PIPE=0` runs them on the game thread).
        let threaded = matches!(*self.renderer.borrow(), Backend::Threaded(_));
        if threaded && piped() {
            struct Run<'a, 'g> {
                gpu: &'g mut Gpu,
                data: &'a Archives,
                observer: Option<&'a (dyn StreamObserver + Sync)>,
            }
            impl crate::frame::Stream for Run<'_, '_> {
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
            let mut run = Run {
                gpu: self,
                data,
                observer,
            };
            frames.frame_piped(game, data, draws, blend, &mut run);
            return self.end(&frames.space);
        }
        frames.frame_streamed(
            game,
            data,
            draws,
            blend,
            &mut To {
                gpu: self,
                data,
                observer,
            },
        );
        self.end(&frames.space)
    }

    /// A frame's run starts: the renderer forgets the ranges the address space gave back, the
    /// mesh cache starts its frame.
    fn begin(&mut self, space: &Space) {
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
