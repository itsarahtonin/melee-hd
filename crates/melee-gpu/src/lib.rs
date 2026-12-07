// SPDX-License-Identifier: GPL-3.0-or-later
// Follows Dolphin's software renderer (GPL-2.0-or-later) in what it draws.
// Ported from ssbm-rs's ssbm-render at the melee-hd-base tag.

//! Draws the GameCube GPU's command stream with wgpu. Each draw's vertices go through the
//! transform unit on the CPU (`melee_gx`), as Dolphin's software renderer does; the GPU rasterizes
//! them into an EFB-sized target and runs the TEV per pixel in integers (gx.wgsl), sampling
//! textures decoded on the CPU by hand. Copies to the XFB come back as frames, through the
//! XFB's YUV encoding as Dolphin's software renderer makes it.

#[cfg(test)]
mod anisotropy_tests;
#[cfg(test)]
mod clear_tests;
mod copy;
#[cfg(test)]
mod copy_tests;
#[cfg(test)]
mod depth_copy_tests;
#[cfg(test)]
mod depth_tests;
mod draw;
mod efb;
mod encode;
mod gpu_mesh;
#[cfg(test)]
mod gpu_mesh_tests;
pub mod gpu_time;
pub mod lost;
pub mod made;
mod material;
#[cfg(test)]
mod material_tests;
pub mod mesh;
#[cfg(test)]
mod mesh_tests;
pub mod needs;
mod pipeline;
pub mod post;
#[cfg(test)]
mod post_tests;
pub mod preset;
#[cfg(feature = "presets")]
pub mod royale;
#[cfg(test)]
mod scaled_copy_tests;
mod submit;
pub mod testing;
mod tev;
mod tev_gen;
#[cfg(test)]
mod tev_tests;
#[cfg(test)]
mod texture_cache_tests;
mod textures;
mod thread;
#[cfg(test)]
mod thread_tests;
#[cfg(test)]
mod vertex_tests;
#[cfg(test)]
mod written_over_tests;
mod xfb;

pub use efb::initial_clear_state;
pub use gpu_time::GpuTimer;
pub use pipeline::{Anisotropy, SharedPipelineCache};
pub use tev::{ListsHeld, SharedSpecialized, TevMode, TevStats};
pub use textures::{COPY_KEPT_FOR, TexturePrep};
pub use thread::Threaded;

pub(crate) use draw::{Built, BuiltDraw, Command, Geometry, Scratch, build, line, texgens};
#[cfg(test)]
pub(crate) use draw::{GpuVertex, snap};
#[cfg(test)]
pub(crate) use efb::efb_depth;
pub(crate) use efb::{EfbTargets, Known, PendingClear};
pub(crate) use pipeline::{
    MODE_CLEAR, MODE_DEPTH_ONLY, MODE_DRAW, PipelineKey, UNIFORM_STRIDE, Uniforms, Vertices,
    ind_coord, ind_map, ind_stages, make_pipeline, tev_order, tev_stages, texture_maps,
};
#[cfg(test)]
pub(crate) use textures::to_evict;
pub(crate) use textures::{Content, TexEntry, sampled_image};

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicU32;

use rustc_hash::FxHashMap;

use melee_gx::{Draw, Memory, Sink, State, vertex};

pub const EFB_WIDTH: u32 = 640;
pub const EFB_HEIGHT: u32 = 528;

/// The physical addresses the GPU's memory spans (as melee-gx masks them): the console's 24
/// MB, and above it the images melee-render's address space keeps from 0x0380_0000
/// (`melee_render::mem`). Masked to 32 MB, as ssbm-render's copies were, a copy into one of
/// those images landed on the loaded archives at 0x0180_0000 and changed their textures.
pub(crate) const PHYS_MASK: u32 = 0x03FF_FFFF;
pub(crate) const PHYS_SPACE: u64 = PHYS_MASK as u64 + 1;

/// Physical `[start, end)` byte span for a memory range `[start, end)`: `start` is masked with
/// [`PHYS_MASK`], while exclusive `end` retains its full unmasked offset `start_phys + (end - start)`
/// so a range ending cleanly at [`PHYS_SPACE`] (`0x0400_0000`) never wraps `end` to `0`.
pub(crate) fn phys_span(start: u32, end: u32) -> (u32, u64) {
    let s = start & PHYS_MASK;
    let len = u64::from(end.saturating_sub(start));
    (s, u64::from(s) + len)
}

/// Splits a physical byte range `[addr & PHYS_MASK, addr & PHYS_MASK + len)` into up to two
/// non-wrapping segments within `[0, PHYS_SPACE)`.
#[inline]
pub(crate) fn phys_segments(addr: u32, len: u64) -> [(u64, u64); 2] {
    if len == 0 {
        return [(0, 0), (0, 0)];
    }
    let s = u64::from(addr & PHYS_MASK);
    let len = len.min(PHYS_SPACE);
    let e = s + len;
    if e <= PHYS_SPACE {
        [(s, e), (0, 0)]
    } else {
        [(s, PHYS_SPACE), (0, e - PHYS_SPACE)]
    }
}

/// Whether two physical byte ranges (each wrapping modulo `PHYS_SPACE`) share any byte.
#[inline]
pub(crate) fn phys_ranges_overlap(a_addr: u32, a_len: u64, b_addr: u32, b_len: u64) -> bool {
    let a = phys_segments(a_addr, a_len);
    let b = phys_segments(b_addr, b_len);
    for (as0, ae0) in a {
        if as0 >= ae0 {
            continue;
        }
        for (bs0, be0) in b {
            if bs0 < be0 && as0 < be0 && bs0 < ae0 {
                return true;
            }
        }
    }
    false
}

pub(crate) fn bits(v: u32, at: u32, width: u32) -> u32 {
    (v >> at) & ((1 << width) - 1)
}

pub(crate) fn sext(v: u32, width: u32) -> i32 {
    ((v << (32 - width)) as i32) >> (32 - width)
}

/// A fast hash of bytes, for telling textures apart.
pub(crate) fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0x9E37_79B9_7F4A_7C15 ^ bytes.len() as u64;
    let (chunks, rest) = bytes.as_chunks::<8>();
    for c in chunks {
        let v = u64::from_le_bytes(*c);
        h = (h ^ v).wrapping_mul(0xFF51_AFD7_ED55_8CCD).rotate_left(29);
    }
    for &b in rest {
        h = (h ^ u64::from(b)).wrapping_mul(0xC4CE_B9FE_1A85_EC53);
    }
    h ^ (h >> 33)
}

/// A frame: a copy to the XFB, as shown.
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// The pixels, unless the frame stayed on the GPU (`xfb_on_gpu` without `xfb_readback`).
    pub rgba: Vec<u8>,
    /// The frame on the GPU, with `xfb_on_gpu`.
    pub texture: Option<wgpu::Texture>,
    /// Holds the XFB ring slot while this frame is alive so the renderer never overwrites its
    /// texture while a consumer (queued frames, retained display image, or readback) still holds it.
    pub(crate) _lease: Option<std::sync::Arc<()>>,
}

impl Frame {
    /// Creates a CPU-backed RGBA frame with no GPU XFB texture lease.
    pub fn from_rgba(width: u32, height: u32, rgba: Vec<u8>) -> Self {
        Self {
            width,
            height,
            rgba,
            texture: None,
            _lease: None,
        }
    }

    /// Creates a GPU-backed frame wrapping an external texture with no XFB ring lease.
    pub fn from_texture(width: u32, height: u32, texture: wgpu::Texture) -> Self {
        Self {
            width,
            height,
            rgba: Vec::new(),
            texture: Some(texture),
            _lease: None,
        }
    }

    pub fn save_png(&self, path: &std::path::Path) -> std::io::Result<()> {
        let file = std::io::BufWriter::new(std::fs::File::create(path)?);
        let mut encoder = png::Encoder::new(file, self.width, self.height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        let rgb: Vec<u8> = self
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2]])
            .collect();
        writer.write_image_data(&rgb)?;
        Ok(())
    }
}

/// Time spent by part, over the frames since the last report.
#[derive(Default)]
struct Profile {
    draw: std::time::Duration,
    xform: std::time::Duration,
    texture: std::time::Duration,
    flush: std::time::Duration,
    readback: std::time::Duration,
    xfb: std::time::Duration,
    /// Vertices drawn and the texture coordinates they carry, and the words, indices and
    /// draw calls flushed.
    vertices: u64,
    words: u64,
    indices: u64,
    calls: u64,
    texgens: u64,
    frames: u32,
    /// Each draw's state (`push_draw`, or its material's record): textures, uniforms,
    /// pipelines, calls queued.
    state: std::time::Duration,
    /// Every flush, wherever it's made (`flush` above is the frame's last, at the copy to the
    /// XFB).
    flush_all: std::time::Duration,
    flushes: u64,
    /// The frame's wait at its end for the submission thread (`submit`) to submit it, and
    /// that thread's time writing, finishing encoders and submitting them.
    drain: std::time::Duration,
    submit: [u64; 5],
    /// The state set between calls: pipelines, uniforms, textures, scissors.
    changes: [u64; 4],
}

impl Profile {
    fn report(&mut self) {
        self.frames += 1;
        if self.frames < 300 {
            return;
        }
        let ms = |d: std::time::Duration| d.as_secs_f64() * 1000.0 / f64::from(self.frames);
        let n = u64::from(self.frames);
        eprintln!(
            "render per frame: draws {:.2} ms (transform {:.2}, textures {:.2}), flush {:.2}, readback {:.2}, xfb {:.2}; {} vertices ({:.1} texture coordinates each) in {} words, {} indices, {} draw calls",
            ms(self.draw),
            ms(self.xform),
            ms(self.texture),
            ms(self.flush),
            ms(self.readback),
            ms(self.xfb),
            self.vertices / n,
            self.texgens as f64 / self.vertices.max(1) as f64,
            self.words / n,
            self.indices / n,
            self.calls / n
        );
        eprintln!(
            "render per frame: draws' state {:.3} ms, flushes {:.3} ms ({:.1} of them), the wait for their submission {:.3} ms; set between calls: {:.0} pipelines, {:.0} uniforms, {:.0} textures, {:.0} scissors",
            ms(self.state),
            ms(self.flush_all),
            self.flushes as f64 / n as f64,
            ms(self.drain),
            self.changes[0] as f64 / n as f64,
            self.changes[1] as f64 / n as f64,
            self.changes[2] as f64 / n as f64,
            self.changes[3] as f64 / n as f64,
        );
        if self.submit.iter().any(|&d| d != 0) {
            let ns = |d: u64| ms(std::time::Duration::from_nanos(d));
            eprintln!(
                "submission thread per frame: writes {:.3} ms ({} of them, {} KB), finishing encoders {:.3} ms, submitting {:.3} ms",
                ns(self.submit[0]),
                self.submit[3] / n,
                self.submit[4] / n / 1024,
                ns(self.submit[1]),
                ns(self.submit[2]),
            );
        }
        *self = Profile::default();
    }
}

/// What each frame draws, digested to compare two renderers' outputs exactly (GX_DIGEST): each
/// vertex drawn in order, with the state it's drawn with when that changes, and the clears and
/// copies, whatever the batching and buffer layout.
struct Digest {
    out: std::io::BufWriter<std::fs::File>,
    hash: u64,
    /// The last state digested.
    state: u64,
}

impl Digest {
    fn add(&mut self, v: u64) {
        self.hash = (self.hash ^ v)
            .wrapping_mul(0xFF51_AFD7_ED55_8CCD)
            .rotate_left(31);
    }

    /// The commands a flush draws, from its buffers.
    fn flush(&mut self, clear: PendingClear, r: &Renderer) {
        if clear.color.is_some() || clear.depth.is_some() {
            self.add(hash_bytes(
                &format!("{:?} {:?}", clear.color, clear.depth).into_bytes(),
            ));
        }
        for c in &r.commands {
            let at = c.uniform as usize;
            let mut state = hash_bytes(&r.uniforms[at..at + std::mem::size_of::<Uniforms>()]);
            for w in c
                .pipeline
                .pack()
                .into_iter()
                .chain(c.textures)
                .chain(c.scissor)
            {
                state = (state ^ u64::from(w)).wrapping_mul(0xC4CE_B9FE_1A85_EC53);
            }
            if state != self.state {
                self.state = state;
                self.add(state);
            }
            let words = 6 + 3 * c.texgens as usize;
            for &i in &r.indices[c.first as usize..(c.first + c.count) as usize] {
                let v = &r.vertices[i as usize..i as usize + words];
                self.add(hash_bytes(bytemuck::cast_slice(v)));
            }
        }
    }

    fn frame(&mut self, n: u64) {
        use std::io::Write;
        let _ = writeln!(self.out, "{n} {:016x}", self.hash);
        let _ = self.out.flush();
        self.hash = 0;
        self.state = 0;
    }
}

/// The transforms, or the copy to the XFB's pipelines, being made ahead on a thread
/// ([`Renderer::make_ahead`]), joined if the renderer goes first: the thread holds the device,
/// which mustn't be dropped last by a thread the process's exit races (see `tev::Workers`).
struct Making<T>(Option<std::thread::JoinHandle<T>>);

impl<T> Making<T> {
    /// Whether nothing is being made: none asked for, or its thread done.
    fn done(&self) -> bool {
        (self.0.as_ref()).is_none_or(std::thread::JoinHandle::is_finished)
    }
}

impl<T> Drop for Making<T> {
    fn drop(&mut self) {
        if let Some(h) = self.0.take() {
            let _ = h.join();
        }
    }
}

/// Counts of what the renderer met and doesn't draw yet (or draws approximately), by name.
pub type Unsupported = HashMap<&'static str, u64>;

pub struct Renderer {
    /// The transforms, and the copy to the XFB's and the depth readback's pipelines, being made
    /// ahead on threads ([`Renderer::make_ahead`]): first, so a renderer let go joins those
    /// threads before anything else of it drops.
    making: Making<gpu_mesh::GpuMeshes>,
    making_xfb: Making<(xfb::Pipelines, copy::DepthReader)>,
    /// The copy to the XFB's pipelines made ahead, until its first copy takes them.
    xfb_ahead: Option<xfb::Pipelines>,
    /// The frame whose draws were last settled on, and whether they're built on the CPU
    /// ([`Renderer::cpu_frame`]).
    transforms_frame: Option<(u64, bool)>,
    /// What holds the transforms made ahead back, and for how long at most
    /// ([`Renderer::hold_transforms`], tests).
    transforms_held: Option<(std::sync::mpsc::Receiver<()>, std::time::Duration)>,
    device: wgpu::Device,
    /// Cached device buffer limits so draw hot paths avoid querying `device.limits()` per draw.
    max_storage_buffer_binding_size: u64,
    max_buffer_size: u64,
    /// The queue, its writes to buffers and its submissions in order (on a thread of their
    /// own on the render thread: `submit`).
    queue: submit::Ordered,
    efb: wgpu::Texture,
    efb_view: wgpu::TextureView,
    /// The multisampled EFB the draws go to, with `samples` above 1, resolved into `efb`.
    efb_msaa: Option<wgpu::TextureView>,
    /// Whether `efb_msaa` has draws or color clears not yet resolved into `efb`.
    efb_msaa_dirty: bool,
    samples: u32,
    depth_view: wgpu::TextureView,
    uniform_layout: wgpu::BindGroupLayout,
    texture_layout: wgpu::BindGroupLayout,
    /// The pipelines: the uber shader's (gx.wgsl's, by what each is made for) and those with
    /// shaders specialized to the draws' TEV configurations.
    tev: tev::Specializer,
    /// The vertices' words (`GpuVertex::write`).
    vertices: Vec<u32>,
    /// The vertices' order, three to a triangle, each its first word: a draw's vertices are
    /// written once and its triangles name them.
    indices: Vec<u32>,
    uniforms: Vec<u8>,
    /// Where each state's uniforms are in `uniforms`, by their hash.
    uniform_offsets: FxHashMap<u64, u32>,
    commands: Vec<Command>,
    /// A clear the next render pass makes before its commands, and what the EFB holds.
    pending_clear: PendingClear,
    known: Known,
    /// Draws every clear as a rectangle, to check the load operations against.
    #[cfg(test)]
    rect_clears: bool,
    vertex_buffer: Option<(wgpu::Buffer, wgpu::BindGroup)>,
    vertex_layout: wgpu::BindGroupLayout,
    index_buffer: Option<wgpu::Buffer>,
    uniform_buffer: Option<(wgpu::Buffer, wgpu::BindGroup)>,
    /// Reusable `MAP_READ` staging buffer for `read_efb`, keyed by byte size.
    efb_readback: Option<(u64, wgpu::Buffer)>,
    texture_readback: std::cell::RefCell<Option<(u64, wgpu::Buffer)>>,
    textures: Vec<Option<TexEntry>>,
    /// Each texture by what it's decoded from, wherever it is ([`Content`]): a texture prepared
    /// before it's drawn ([`Renderer::prepare_textures`]), or one at another address.
    by_content: FxHashMap<Content, u32>,
    bind_groups: FxHashMap<[u32; 8], (wgpu::BindGroup, u64)>,
    /// Hashes of memory ranges this frame, so a texture's bytes hash once a frame.
    hashes: FxHashMap<(u32, u32), u64>,
    /// Hashes of ranges whose bytes never change (the host's own, in one piece, with no copy
    /// laid over them), kept from frame to frame.
    stable_hashes: FxHashMap<(u32, u32), u64>,
    /// Hashes of the ranges a threaded renderer's game thread sent, of the bytes it sent.
    pub(crate) held_hashes: FxHashMap<(u32, u32), u64>,
    /// What copies from the EFB to textures wrote, by address, with each copy's number: memory
    /// as the GPU then reads it.
    copies: textures::CpuCopies,
    /// How many copies to textures there have been, which numbers them (copy::Footprints).
    pub(crate) copies_made: u64,
    /// What copies wrote since the host last took it (`Sink::take_written`).
    written: Vec<(u32, Vec<u8>)>,
    /// Copies from the EFB kept on the GPU instead, by the address they copied to.
    copier: Option<copy::Copier>,
    gpu_copies: textures::GpuCopies,
    /// Total decoded texel bytes currently held in `self.textures` (excluding EFB copies).
    decoded_bytes: u64,
    /// `decoded_bytes` at the last over-budget eviction attempt that freed nothing, so
    /// `evict()` does not rebuild and sort the texture list every frame when the active working
    /// set exceeds `TEXTURE_BUDGET`.
    evict_stalled_bytes: u64,
    /// Scratch buffers reused across periodic `evict()` scans.
    evict_entries: Vec<(usize, u64, u64)>,
    evict_gone: Vec<usize>,
    /// Reads the EFB's depth back for a depth copy, made at the first.
    depth_reader: Option<copy::DepthReader>,
    /// Where copies went, to forget those the game writes over (copy::Footprints), when this
    /// renderer reads the game's memory itself (`track_copies`); a threaded one is told.
    footprints: copy::Footprints,
    pub(crate) track_copies: bool,
    /// How many draw calls are queued before a draw flushes them, on the render thread, so
    /// encoding them overlaps the stream.
    pub(crate) flush_at: Option<usize>,
    /// Copy addresses sampled another way than copied, whose copies are encoded into memory.
    /// Copy destinations that fell back to CPU bytes (address -> footprint `(start, end)`), so
    /// later copies there skip the GPU path until that span is forgotten.
    /// Copy addresses whose GPU copy was materialized to CPU rows (`address -> (footprint, copy)`),
    /// so later copies there encode straight to CPU until evicted by an overlapping `Gone`.
    on_cpu: FxHashMap<u32, (copy::Footprint, u64)>,
    scratch: Scratch,
    /// Scratch buffer reused across unfetched single-thread draws (`Sink for Renderer`).
    fetch_scratch: Vec<u8>,
    built: Built,
    /// The last alpha test register and whether it can fail.
    alpha_test: Option<(u32, bool)>,
    frame: u64,
    frames: Vec<Frame>,
    on_frame: Option<Box<dyn FnMut(Frame) + Send>>,
    pub unsupported: Unsupported,
    /// Prints each draw of the first frame, for debugging.
    pub trace: bool,
    /// Draws everything flat white, unblended and without depth, for debugging.
    pub silhouettes: bool,
    /// Draws without blending, for debugging.
    pub opaque: bool,
    /// Draws only this many draws of each frame, for debugging.
    pub draw_limit: Option<u64>,
    /// Where the time goes, when profiling (GX_PROFILE).
    profile: Option<Profile>,
    /// A digest of what each frame draws, written a line a frame (GX_DIGEST=FILE).
    digest: Option<Digest>,
    /// Copies to the XFB on the GPU, leaving each frame there, rather than reading the EFB back
    /// and copying on the CPU as Dolphin's software renderer does; `xfb_readback` reads each
    /// frame back too.
    pub xfb_on_gpu: bool,
    pub xfb_readback: bool,
    /// For checks: copies kept on the GPU in these texture formats are also read back and
    /// handed to the host as the encoder would have written them (`Sink::take_written`), so
    /// memory holds them as in a reference whose renderer wrote them there. The copies are
    /// still sampled from the GPU.
    pub copies_to_memory: Vec<u32>,
    gpu_xfb: Option<xfb::GpuXfb>,
    draws_this_frame: u64,
    /// How many pixels a side each EFB pixel renders as: the EFB is this many times the
    /// console's in each dimension, as are the frames copied out on the GPU. Copies to
    /// textures and readbacks come out at the console's size.
    scale: u32,
    /// The EFB's width in pixels for the console's 640: `640 * scale`, as square as the
    /// console's, or another width, which draws the same picture into narrower or wider pixels
    /// for showing at another aspect ratio with square pixels.
    width: u32,
    /// The driver's pipeline cache, where the device keeps one (`Features::PIPELINE_CACHE`).
    cache: Option<wgpu::PipelineCache>,
    /// Optional managed pipeline cache that loads lazily and releases its in-memory
    /// `VkPipelineCache` once background pipeline compilation drains to idle.
    managed_cache: Option<SharedPipelineCache>,
    /// Times each render pass on the GPU, when set ([`Renderer::set_timer`]).
    timer: Option<GpuTimer>,
    /// Whether the underlying `wgpu` backend is Apple Metal (where drawless render passes do not
    /// execute vertex/fragment stages and therefore omit timestamp queries).
    is_metal: bool,
    /// This renderer's exclusive in-flight frame query slot until `queue.drain()`.
    render_slot: Option<gpu_time::RenderSlot>,
    /// The fast renderer's meshes drawn with their vertices transformed on the GPU (F3), and the
    /// other draws drawn as theirs are (from the same buffers, culled by the GPU). Off by
    /// default: the exact renderer's, and F2's, whose meshes are transformed on the CPU as the
    /// exact renderer's draws are.
    pub gpu_transforms: bool,
    /// The meshes on the GPU and the transforms, made at the first mesh drawn, or ahead on a
    /// thread of their own ([`Renderer::make_ahead`]).
    gpu_meshes: Option<gpu_mesh::GpuMeshes>,
    mesh_runs: Vec<(mesh::Kind, std::ops::Range<u32>)>,
    mesh_geometry: Vec<Geometry>,
    checks: wgpu::ShaderRuntimeChecks,
    /// The fast renderer's materials as records (F4): each draw's state found by what its
    /// pixels read, its uniforms kept in a pool (`material`). Off by default: the exact
    /// renderer's, and F2's and F3's, whose draws build their state from the registers.
    pub material_records: bool,
    materials: material::Materials,
    /// Anisotropic filtering's most samples ([`Anisotropy::samples`]), which the draws' uniforms
    /// take as they're pushed: shared, so the player sets it for a renderer on another thread
    /// ([`Renderer::share_anisotropy`]).
    anisotropy: Arc<AtomicU32>,
}

impl Renderer {
    /// A renderer on a headless device.
    pub fn new() -> Result<Self, String> {
        let (_, adapter, _) = needs::choose(None)?;
        if std::env::var_os("GX_ADAPTER").is_some() {
            eprintln!("GPU: {}", needs::describe(&adapter));
        }
        Self::with_adapter(&adapter)
    }

    /// The features [`Renderer::with_adapter`] asks `adapter` for: dual-source blending, and
    /// early depth testing where the adapter has it.
    pub fn features(adapter: &wgpu::Adapter) -> wgpu::Features {
        needs::REQUIRED | (adapter.features() & needs::OPTIONAL)
    }

    pub fn with_adapter(adapter: &wgpu::Adapter) -> Result<Self, String> {
        let desc = needs::descriptor(adapter, "melee-gpu", wgpu::Features::empty())?;
        debug_assert_eq!(desc.required_features, Self::features(adapter));
        let (device, queue) = pollster::block_on(adapter.request_device(&desc))
            .map_err(|e| format!("no GPU device: {e}"))?;
        Ok(Self::with_device(device, queue))
    }

    pub fn with_device(device: wgpu::Device, queue: wgpu::Queue) -> Self {
        Self::with_device_scaled(device, queue, 1)
    }

    /// A renderer whose EFB is `scale` times the console's in each dimension.
    pub fn with_device_scaled(device: wgpu::Device, queue: wgpu::Queue, scale: u32) -> Self {
        Self::with_device_msaa(device, queue, scale, 1)
    }

    /// A renderer whose EFB is `scale` times the console's in each dimension, drawn with
    /// `samples` samples a pixel (1 or 4): the draws go to a multisampled EFB, resolved into
    /// the EFB that copies, readbacks and frames read at the end of each pass.
    pub fn with_device_msaa(
        device: wgpu::Device,
        queue: wgpu::Queue,
        scale: u32,
        samples: u32,
    ) -> Self {
        let scale = scale.clamp(1, 8);
        Self::with_device_efb(device, queue, scale, EFB_WIDTH * scale, samples)
    }

    /// A renderer whose EFB is `scale` times the console's tall and `width` pixels wide for
    /// the console's 640, drawn with `samples` samples a pixel (see
    /// [`Renderer::with_device_msaa`]). The frames copied out on the GPU are `width` wide;
    /// copies to textures and readbacks still come out at the console's size.
    pub fn with_device_efb(
        device: wgpu::Device,
        queue: wgpu::Queue,
        scale: u32,
        width: u32,
        samples: u32,
    ) -> Self {
        let scale = scale.clamp(1, 8);
        let width = width.max(1);
        // On GL one sample a pixel: a multisampled EFB's depth reads back as 0 there (the depth
        // copies, `copy::DepthReader`, as NVIDIA's GL driver ran them).
        let samples = if samples >= 4 && !needs::serial(&device) {
            4
        } else {
            1
        };
        let targets = EfbTargets::new(&device, scale, width, samples);
        // Without wgpu's guards against endless loops, which keep FXC (D3D12) from unrolling the
        // loops that write arrays by index.
        let mut checks = wgpu::ShaderRuntimeChecks::checked();
        checks.force_loop_bounding = false;
        // SAFETY: every loop in gx.wgsl ends: each is bounded by a constant or by a register's
        // count of at most 16.
        let module = unsafe {
            device.create_shader_module_trusted(
                wgpu::ShaderModuleDescriptor {
                    label: Some("gx"),
                    source: wgpu::ShaderSource::Wgsl(include_str!("gx.wgsl").into()),
                },
                checks,
            )
        };
        // With samples, each sample is tested at its own depth, which the one the shader writes
        // for the pixel isn't bound to.
        let early_z = std::env::var("MELEE_EARLY_Z").map_or(true, |v| v != "0" && v != "off");
        let early_module = (early_z
            && samples == 1
            && device
                .features()
                .contains(wgpu::Features::SHADER_EARLY_DEPTH_TEST))
        .then(|| {
            let source = include_str!("gx.wgsl");
            assert_eq!(source.matches("\nfn fs_main(").count(), 1);
            let source = source.replace(
                "\nfn fs_main(",
                "\n@early_depth_test(greater_equal)\nfn fs_main(",
            );
            // SAFETY: as `module`'s.
            unsafe {
                device.create_shader_module_trusted(
                    wgpu::ShaderModuleDescriptor {
                        label: Some("gx early z"),
                        source: wgpu::ShaderSource::Wgsl(source.into()),
                    },
                    checks,
                )
            }
        });
        let uniform_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("state"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: wgpu::BufferSize::new(std::mem::size_of::<Uniforms>() as u64),
                },
                count: None,
            }],
        });
        let texture_entries: Vec<_> = (0..8)
            .map(|i| wgpu::BindGroupLayoutEntry {
                binding: i,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Uint,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            })
            .collect();
        let texture_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("textures"),
            entries: &texture_entries,
        });
        let vertex_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("vertices"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("gx"),
            bind_group_layouts: &[
                Some(&uniform_layout),
                Some(&texture_layout),
                Some(&vertex_layout),
            ],
            immediate_size: 0,
        });
        let passthrough = cfg!(not(target_vendor = "apple"))
            && device.adapter_info().backend == wgpu::Backend::Vulkan
            && device
                .features()
                .contains(wgpu::Features::PASSTHROUGH_SHADERS)
            && std::env::var("MELEE_TEV_PASSTHROUGH").map_or(true, |v| v != "0" && v != "off");
        let dedup_shader_compile = device.adapter_info().backend == wgpu::Backend::Dx12;
        let keep_varyings = device.adapter_info().backend == wgpu::Backend::Metal;
        let tev = tev::Specializer::new(
            tev::TevMode::for_device(&device),
            tev::Maker {
                device: device.clone(),
                layout,
                cache: SharedPipelineCache::default(),
                samples,
                checks,
                passthrough,
                uber: module,
                uber_early: early_module,
                dedup_shader_compile,
                keep_varyings,
            },
        );
        let limits = device.limits();
        let max_storage_buffer_binding_size = limits.max_storage_buffer_binding_size;
        let max_buffer_size = limits.max_buffer_size;
        let is_metal = device.adapter_info().backend == wgpu::Backend::Metal;
        let mut r = Renderer {
            efb_view: targets.efb_view,
            efb_msaa: targets.efb_msaa,
            efb_msaa_dirty: false,
            samples,
            depth_view: targets.depth_view,
            efb: targets.efb,
            device,
            max_storage_buffer_binding_size,
            max_buffer_size,
            queue: submit::Ordered::new(queue),
            uniform_layout,
            texture_layout,
            tev,
            vertices: Vec::new(),
            indices: Vec::new(),
            uniforms: Vec::new(),
            uniform_offsets: FxHashMap::default(),
            commands: Vec::new(),
            pending_clear: PendingClear::default(),
            known: Known::new(),
            #[cfg(test)]
            rect_clears: false,
            vertex_buffer: None,
            vertex_layout,
            index_buffer: None,
            uniform_buffer: None,
            efb_readback: None,
            texture_readback: std::cell::RefCell::new(None),
            textures: Vec::new(),
            by_content: FxHashMap::default(),
            bind_groups: FxHashMap::default(),
            hashes: FxHashMap::default(),
            stable_hashes: FxHashMap::default(),
            held_hashes: FxHashMap::default(),
            copies: textures::CpuCopies::default(),
            copies_made: 0,
            written: Vec::new(),
            copier: None,
            gpu_copies: textures::GpuCopies::default(),
            decoded_bytes: 0,
            evict_stalled_bytes: 0,
            evict_entries: Vec::new(),
            evict_gone: Vec::new(),
            depth_reader: None,
            footprints: copy::Footprints::default(),
            track_copies: true,
            flush_at: None,
            on_cpu: Default::default(),
            copies_to_memory: Vec::new(),
            scratch: Scratch::default(),
            fetch_scratch: Vec::new(),
            built: Built::default(),
            alpha_test: None,
            frame: 0,
            frames: Vec::new(),
            on_frame: None,
            trace: false,
            silhouettes: false,
            opaque: false,
            draw_limit: None,
            profile: std::env::var_os("GX_PROFILE").map(|_| Profile::default()),
            digest: std::env::var_os("GX_DIGEST").map(|path| Digest {
                out: std::io::BufWriter::new(
                    std::fs::File::create(path).expect("GX_DIGEST's file"),
                ),
                hash: 0,
                state: 0,
            }),
            xfb_on_gpu: false,
            xfb_readback: false,
            gpu_xfb: None,
            draws_this_frame: 0,
            scale,
            width,
            cache: None,
            managed_cache: None,
            timer: None,
            is_metal,
            render_slot: None,
            gpu_transforms: false,
            gpu_meshes: None,
            making: Making(None),
            making_xfb: Making(None),
            xfb_ahead: None,
            transforms_frame: None,
            transforms_held: None,
            mesh_runs: Vec::new(),
            mesh_geometry: Vec::new(),
            checks,
            material_records: false,
            materials: material::Materials::default(),
            unsupported: HashMap::new(),
            anisotropy: Arc::new(AtomicU32::new(Anisotropy::OFF.samples())),
        };
        // Texture 0: a 1x1 black texture for maps nothing samples.
        r.add_texture(1, 1, &[vec![0; 4]]);
        r
    }

    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    /// Times the renderer's passes on the GPU by stage with `timer` (made on this device), or
    /// stops timing them.
    pub fn set_timer(&mut self, timer: Option<GpuTimer>) {
        if let Some(slot) = self.render_slot.take() {
            self.queue.drain();
            drop(slot);
        }
        self.timer = timer;
    }

    /// Queries for a pass of `stage`, while the passes are timed.
    pub(crate) fn pass_time(&mut self, stage: gpu_time::Stage) -> Option<gpu_time::PassTime> {
        let timer = self.timer.as_ref()?;
        let slot = self
            .render_slot
            .get_or_insert_with(|| timer.begin_render_slot());
        slot.pass(stage)
    }

    pub fn queue(&self) -> &wgpu::Queue {
        self.queue.raw()
    }

    /// Hands each frame to `f` as it's finished, instead of keeping it for `take_frames`.
    pub fn on_frame(&mut self, f: impl FnMut(Frame) + Send + 'static) {
        self.on_frame = Some(Box::new(f));
    }

    /// The frames finished since last asked.
    pub fn take_frames(&mut self) -> Vec<Frame> {
        std::mem::take(&mut self.frames)
    }

    pub(crate) fn note(&mut self, what: &'static str) {
        *self.unsupported.entry(what).or_default() += 1;
    }

    /// Makes the copy to the XFB on the GPU's pipelines and buffers, if they aren't (2.5 ms on
    /// this PC's driver): at the first copy, or ahead of a match's first frame
    /// ([`Renderer::prepare_textures`]).
    pub(crate) fn make_xfb(&mut self) {
        if self.gpu_xfb.is_none() {
            let start = std::time::Instant::now();
            let pipelines = self.xfb_pipelines();
            let x = xfb::GpuXfb::new(&self.device, &self.queue, &self.efb_view, pipelines);
            self.gpu_xfb = Some(x);
            made::add(made::What::Setup, start);
        }
    }

    pub(crate) fn gpu_meshes(&mut self) -> &mut gpu_mesh::GpuMeshes {
        self.take_made_ahead();
        if self.gpu_meshes.is_none() {
            let lease = self.pipeline_cache_lease_loaded();
            self.gpu_meshes = Some(gpu_mesh::GpuMeshes::new(
                &self.device,
                self.checks,
                lease.as_ref(),
            ));
        }
        self.gpu_meshes.as_mut().expect("gpu_meshes")
    }

    /// Starts making what the fast renderer's first frame would otherwise make: the transforms'
    /// compute pipelines (`xform.wgsl`: 10 ms on this PC's driver, 3 s on the worker's with
    /// nothing cached), on a thread of their own, through the driver's pipeline cache, so a
    /// match's renderer has them by its first frame. The player calls it as it makes each
    /// renderer, after its pipeline cache (a renderer that stays the exact one keeps them unused,
    /// two buffers of 1 MB); `Gpu::fast` calls it too. The copy to the XFB's pipelines too, on a
    /// thread of their own: made at the first copy, they froze a cold first run's first frames
    /// from power-on 3.6 s on the worker (a match's are made before its first frame with its
    /// textures, [`Renderer::prepare_textures`]).
    pub fn make_ahead(&mut self) {
        // On GL a thread compiling holds the context's lock that the drawing thread waits on
        // (`needs::serial`): the first frame makes them.
        let serial = needs::serial(&self.device);
        if !serial
            && self.gpu_xfb.is_none()
            && self.xfb_ahead.is_none()
            && self.making_xfb.0.is_none()
        {
            let (device, cache, samples) = (
                self.device.clone(),
                self.pipeline_cache_handle(),
                self.samples,
            );
            self.making_xfb.0 = std::thread::Builder::new()
                .name("the copies' pipelines".to_owned())
                .spawn(move || {
                    let start = std::time::Instant::now();
                    let lease = cache.lease();
                    let xfb = xfb::Pipelines::new(&device, lease.as_ref());
                    let made = start.elapsed();
                    let depth = copy::DepthReader::new(&device, samples, lease.as_ref());
                    drop(lease);
                    cache.release_if_pending();
                    if tev::stats_wanted() {
                        eprintln!(
                            "made ahead: the copy to the XFB's pipelines in {:.0} ms, the depth readback's in {:.0} ms",
                            made.as_secs_f64() * 1000.0,
                            (start.elapsed() - made).as_secs_f64() * 1000.0
                        );
                    }
                    (xfb, depth)
                })
                .ok();
        }
        if self.gpu_meshes.is_some() || self.making.0.is_some() || serial {
            return;
        }
        let (device, checks, cache) = (
            self.device.clone(),
            self.checks,
            self.pipeline_cache_handle(),
        );
        // The lists' pipelines wait for them: beside those, the driver took them 10.9 s.
        let held = (self.tev.mode == TevMode::Async).then(|| self.hold_lists());
        let hold = self.transforms_held.take();
        self.making.0 = std::thread::Builder::new()
            .name("transforms' pipelines".to_owned())
            .spawn(move || {
                if let Some((until, most)) = hold {
                    let _ = until.recv_timeout(most);
                }
                let start = std::time::Instant::now();
                let lease = cache.lease();
                let made = gpu_mesh::GpuMeshes::new(&device, checks, lease.as_ref());
                drop(lease);
                cache.release_if_pending();
                if tev::stats_wanted() {
                    eprintln!(
                        "made ahead: the transforms in {:.0} ms",
                        start.elapsed().as_secs_f64() * 1000.0
                    );
                }
                drop(held);
                made
            })
            .ok();
    }

    /// Holds back the transforms [`Renderer::make_ahead`] makes next, a stand-in for a driver
    /// that takes long over them: they're made once what this returns is dropped, or `most` has
    /// passed. Tests only (the player's too, hence public).
    #[doc(hidden)]
    pub fn hold_transforms(&mut self, most: std::time::Duration) -> std::sync::mpsc::Sender<()> {
        let (release, until) = std::sync::mpsc::channel();
        self.transforms_held = Some((until, most));
        release
    }

    /// Whether what [`Renderer::make_ahead`] makes is made (or wasn't asked for). Until it is, a
    /// frame is built on the CPU ([`Renderer::cpu_frame`]) rather than wait (on the worker's
    /// driver, cold, the transforms took 7 s, past the boot's 4 to 7).
    pub fn made_ahead(&self) -> bool {
        self.making.done() && self.making_xfb.done()
    }

    /// Takes `from`'s transforms' and copy to the XFB's pipelines (a renderer on this device),
    /// waiting for them if they're still being made ([`Renderer::make_ahead`]), rather than make
    /// them again: a renderer drawing ahead ([`Renderer::draw_ahead`]) for `from`, whose own are
    /// made already or being made, which took a cold driver 2.9 s on this PC.
    pub fn share_transforms(&mut self, from: &mut Renderer) {
        if self.gpu_meshes.is_none() && self.making.0.is_none() {
            let device = self.device.clone();
            self.gpu_meshes = Some(from.gpu_meshes().alongside(&device));
        }
        if self.gpu_xfb.is_none() && self.making_xfb.0.is_none() {
            from.make_xfb();
            let p = from
                .gpu_xfb
                .as_ref()
                .expect("the XFB copy")
                .pipelines
                .clone();
            let x = xfb::GpuXfb::new(&self.device, &self.queue, &self.efb_view, p);
            self.gpu_xfb = Some(x);
        }
    }

    /// Takes the copy to the XFB's and the depth readback's pipelines made ahead, waiting for
    /// them if they're still being made.
    pub(crate) fn take_copies_ahead(&mut self) {
        if let Some(Ok((xfb, depth))) = self.making_xfb.0.take().map(std::thread::JoinHandle::join)
        {
            self.xfb_ahead = Some(xfb);
            if self.depth_reader.is_none() {
                self.depth_reader = Some(depth);
            }
        }
    }

    /// The copy to the XFB's pipelines: those made ahead ([`Renderer::make_ahead`]), waiting
    /// for them if they're still being made, else made now.
    fn xfb_pipelines(&mut self) -> xfb::Pipelines {
        if let Some(x) = &self.gpu_xfb {
            return x.pipelines.clone();
        }
        self.take_copies_ahead();
        self.xfb_ahead.take().unwrap_or_else(|| {
            let lease = self.pipeline_cache_lease_loaded();
            xfb::Pipelines::new(&self.device, lease.as_ref())
        })
    }

    /// Whether this frame's draws are built on the CPU, as the exact renderer builds them (F2),
    /// rather than transformed on the GPU: the fast renderer's transforms, made ahead on a thread
    /// ([`Renderer::make_ahead`]), weren't made when the frame's first draw came. No frame waits
    /// for them: on the worker's driver with nothing cached they took 2.4 to 8 s past the first
    /// frame of a power-on from the command line, which froze for them. Settled at a frame's
    /// first draw, for all of it; the frames after take the transforms once they're made. A
    /// frame built here is drawn as the fast renderer draws a display list it holds no mesh for
    /// (its vertices built on the CPU), with the pipelines the transforms' frames ask for, so
    /// the lists' pipelines draw it ([`Renderer::draw_mesh_on_cpu`]).
    pub(crate) fn cpu_frame(&mut self) -> bool {
        if let Some((frame, cpu)) = self.transforms_frame
            && frame == self.frame
        {
            return cpu;
        }
        if self.making.done() {
            self.take_made_ahead();
        }
        let cpu = self.gpu_transforms && self.gpu_meshes.is_none() && self.making.0.is_some();
        self.transforms_frame = Some((self.frame, cpu));
        cpu
    }

    /// Takes the transforms made ahead, waiting for them if they're still being made.
    pub(crate) fn take_made_ahead(&mut self) {
        if let Some(h) = self.making.0.take() {
            let start = std::time::Instant::now();
            if let Ok(m) = h.join() {
                self.gpu_meshes.get_or_insert(m);
            }
            made::add(made::What::Setup, start);
        }
    }

    fn copy_timed(&mut self, state: &State, value: u32, mem: &dyn Memory) {
        let tl = state.bp[0x49];
        let wh = state.bp[0x4A];
        let left = bits(tl, 0, 10);
        let top = bits(tl, 10, 10);
        let right = (left + bits(wh, 0, 10) + 1).min(EFB_WIDTH);
        let bottom = (top + bits(wh, 10, 10) + 1).min(EFB_HEIGHT);
        let t = std::time::Instant::now();
        // Depth-only copies read `depth_view`, not resolved color `efb_view`.
        let reads_color = bits(value, 14, 1) != 0 || bits(state.bp[0x43], 0, 3) != 3;
        if reads_color {
            self.flush();
        } else {
            self.flush_unresolved();
        }
        if let Some(d) = &mut self.digest {
            d.add(u64::from(value) << 32 ^ hash_bytes(bytemuck::cast_slice(&state.bp[0x49..0x55])));
        }
        let t1 = std::time::Instant::now();
        if bits(value, 14, 1) != 0 {
            // A frame's end: copies the game has since written over are gone.
            if self.track_copies {
                for gone in self.footprints.take_overwritten(mem) {
                    self.forget(gone);
                }
                self.footprints.new_frame();
            }
            let rect = [left, top, right, bottom];
            let (frame, t2) = if xfb::copy_is_empty(state, value, rect) {
                (Frame::from_rgba(0, 0, Vec::new()), t1)
            } else if self.xfb_on_gpu {
                self.make_xfb();
                let xfb_time = self.pass_time(gpu_time::Stage::Xfb);
                let gpu = self.gpu_xfb.as_mut().expect("the XFB copy");
                let (texture, lease, width, height) = gpu.copy(
                    &self.device,
                    &self.queue,
                    state,
                    value,
                    rect,
                    (self.scale, self.width),
                    xfb_time,
                );
                let t2 = std::time::Instant::now();
                let rgba = if self.xfb_readback {
                    self.read_texture(&texture, width, height)
                } else {
                    Vec::new()
                };
                let frame = Frame {
                    width,
                    height,
                    rgba,
                    texture: Some(texture),
                    _lease: Some(lease),
                };
                (frame, t2)
            } else {
                let efb = self.read_efb();
                let t2 = std::time::Instant::now();
                (xfb::copy(state, value, &efb, rect), t2)
            };
            // The frame goes on once everything that draws it is submitted.
            let t3 = std::time::Instant::now();
            self.queue.drain();
            if let Some(slot) = self.render_slot.take() {
                slot.finish();
            }
            if let Some(p) = &mut self.profile {
                p.drain += t3.elapsed();
                if let Some(times) = self.queue.take_times() {
                    for (a, b) in p.submit.iter_mut().zip(times) {
                        *a += b;
                    }
                }
                p.flush += t1 - t;
                p.readback += t2 - t1;
                p.xfb += t3 - t2;
                p.report();
                if p.frames == 0 && self.material_records {
                    let s = std::mem::take(&mut self.materials.stats);
                    eprintln!(
                        "materials over those frames: draws with the last draw's {}, found {}, made {}; textures kept {}, resolved {}",
                        s.same, s.found, s.made, s.textures_kept, s.textures_resolved
                    );
                }
            }
            match &mut self.on_frame {
                Some(f) => f(frame),
                None => self.frames.push(frame),
            }
            if let Some(d) = &mut self.digest {
                d.frame(self.frame);
            }
            self.frame += 1;
            self.draws_this_frame = 0;
            self.hashes.clear();
            self.evict();
            if let Some(m) = &mut self.gpu_meshes {
                m.end_frame(&self.device, &self.queue, self.frame);
            }
            self.materials.end_frame(self.frame);
        } else if let Some(request) = copy::request(state, value)
            && !self.on_cpu.contains_key(&request.footprint.address)
        {
            self.gpu_copy(&request);
            if self.copies_to_memory.contains(&request.format) {
                self.write_back(request.footprint.address);
            }
            if self.track_copies {
                self.footprints
                    .record(request.footprint, self.copies_made, mem);
            }
        } else {
            let efb = if bits(state.bp[0x43], 0, 3) == 3 {
                self.read_efb_depth()
            } else {
                self.read_efb()
            };
            match encode::encode(state, value, &efb) {
                Some(e) => {
                    let row_bytes = e.rows.first().map_or(0, |r| r.len() as u32);
                    let written = copy::Footprint {
                        address: e.address,
                        stride: e.stride,
                        row_bytes,
                        rows: e.rows.len() as u32,
                    };
                    let (w_start, w_end) = written.span();
                    let w_contiguous = written.is_contiguous();
                    self.materials.forget(w_start, w_end);
                    if self.gpu_copies.may_overlap_range(w_start, w_end) {
                        let mut overlaps = Vec::new();
                        for (&a, c) in self.gpu_copies.iter() {
                            if c.footprint.overlaps(&written) {
                                overlaps.push((
                                    a,
                                    c.footprint == written
                                        || (w_contiguous
                                            && c.footprint.covered_by_range(w_start, w_end)),
                                ));
                            }
                        }
                        for (addr, covered) in overlaps {
                            if covered {
                                self.gpu_copies.remove(&addr);
                            } else {
                                self.materialize(addr);
                            }
                        }
                    }
                    self.copies.remove_covered(written);
                    for (i, row) in e.rows.into_iter().enumerate() {
                        let at =
                            e.address.wrapping_add((i as u32).wrapping_mul(e.stride)) & PHYS_MASK;
                        self.written.push((at, row.clone()));
                        self.copies.push_row(at, row, self.copies_made);
                    }
                    self.hashes.clear();
                }
                None => self.note("EFB copy to a texture in a format not encoded"),
            }
            if self.track_copies
                && let Some(f) = copy::footprint(state, value)
            {
                self.footprints.record(f, self.copies_made, mem);
            }
        }
        if bits(value, 14, 1) == 0 {
            self.copies_made += 1;
        }
        if bits(value, 11, 1) != 0 {
            self.clear(
                state,
                [
                    left,
                    top,
                    right.saturating_sub(left),
                    bottom.saturating_sub(top),
                ],
            );
        }
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        if let Some(slot) = self.render_slot.take() {
            self.queue.drain_no_panic();
            drop(slot);
        }
    }
}

impl Sink for Renderer {
    fn draw(&mut self, state: &State, draw: &Draw<'_>, mem: &dyn Memory) {
        let t = self.profile.is_some().then(std::time::Instant::now);
        if draw.fetched {
            self.draw_timed(state, draw, mem);
        } else {
            let mut bytes = std::mem::take(&mut self.fetch_scratch);
            bytes.clear();
            let count = u32::from(draw.count);
            vertex::fetch(&state.cp, draw.layout, count, draw.data, mem, &mut bytes);
            let fetched = Draw {
                data: &bytes,
                fetched: true,
                ..*draw
            };
            self.draw_timed(state, &fetched, mem);
            self.fetch_scratch = bytes;
        }
        if let (Some(p), Some(t)) = (&mut self.profile, t) {
            p.draw += t.elapsed();
        }
    }

    fn copy(&mut self, state: &State, value: u32, mem: &dyn Memory) {
        self.copy_timed(state, value, mem);
    }

    fn forget_memory(&mut self, start: u32, end: u32) {
        Renderer::forget_memory(self, start, end);
    }

    fn take_written(&mut self) -> Vec<melee_gx::Written> {
        let written = std::mem::take(&mut self.written);
        written
            .into_iter()
            .map(|(address, bytes)| melee_gx::Written {
                address,
                bytes,
                before: None,
            })
            .collect()
    }
}
