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
mod thread;
#[cfg(test)]
mod thread_tests;
#[cfg(test)]
mod vertex_tests;
#[cfg(test)]
mod written_over_tests;
mod xfb;

pub use gpu_time::GpuTimer;
pub use tev::{ListsHeld, SharedSpecialized, TevMode, TevStats};
pub use thread::Threaded;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use rustc_hash::{FxHashMap, FxHashSet};

use bytemuck::{Pod, Zeroable};
use melee_gx::texture::{self, Image};
use melee_gx::xform::{self, Output, Viewport};
use melee_gx::{Draw, Memory, Sink, State, vertex};

pub const EFB_WIDTH: u32 = 640;
pub const EFB_HEIGHT: u32 = 528;

/// The physical addresses the GPU's memory spans (as melee-gx masks them): the console's 24
/// MB, and above it the images melee-render's address space keeps from 0x0380_0000
/// (`melee_render::mem`). Masked to 32 MB, as ssbm-render's copies were, a copy into one of
/// those images landed on the loaded archives at 0x0180_0000 and changed their textures.
pub(crate) const PHYS_MASK: u32 = 0x03FF_FFFF;

const COLOR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;

fn bits(v: u32, at: u32, width: u32) -> u32 {
    (v >> at) & ((1 << width) - 1)
}

/// The EFB's 24-bit depth `z` as the depth buffer holds it, as gx.wgsl's `efb_depth`.
fn efb_depth(z: u32) -> f32 {
    (z as f32 + if z < 0x7F_FFFF { 1.5 } else { 1.0 }) / 16_777_216.0
}

fn sext(v: u32, width: u32) -> i32 {
    ((v << (32 - width)) as i32) >> (32 - width)
}

/// A vertex as the GPU gets it: its position, its colors (RGBA) and its first `texgens`
/// texture coordinates, written as words to the vertex buffer (gx.wgsl's `vdata`).
#[derive(Clone, Copy)]
struct GpuVertex {
    pos: [f32; 4],
    c0: [u8; 4],
    c1: [u8; 4],
    tex: [[f32; 3]; 8],
}

impl GpuVertex {
    fn zeroed() -> GpuVertex {
        GpuVertex {
            pos: [0.0; 4],
            c0: [0; 4],
            c1: [0; 4],
            tex: [[0.0; 3]; 8],
        }
    }

    /// Its words, with `texgens` texture coordinates.
    fn write(&self, texgens: usize, out: &mut Vec<u32>) {
        let mut w = [0u32; 30];
        for (w, p) in w.iter_mut().zip(self.pos) {
            *w = p.to_bits();
        }
        w[4] = u32::from_le_bytes(self.c0);
        w[5] = u32::from_le_bytes(self.c1);
        for (w, t) in w[6..]
            .as_chunks_mut::<3>()
            .0
            .iter_mut()
            .zip(&self.tex[..texgens])
        {
            *w = t.map(f32::to_bits);
        }
        out.extend_from_slice(&w[..6 + 3 * texgens]);
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Uniforms {
    bp: [u32; 256],
    colors: [[i32; 4]; 4],
    konsts: [[i32; 4]; 4],
    depth: [f32; 4],
    fog: [f32; 4],
    levels: [[u32; 4]; 2],
    mode: [u32; 4],
    /// The player's texture filtering: x, [`Anisotropy`]'s most samples (0 or 1 for none).
    filtering: [u32; 4],
}

/// Anisotropic filtering, the player's Texture filtering (off by default: it changes the
/// frames from the console's). Where a texture GX filters linearly as it shrinks is seen at an
/// angle, its footprint on the texture is long and thin; GX takes its level of detail from the
/// footprint's longest side, which blurs it across the short one. With this, gx.wgsl takes up to
/// this many of GX's own samples along the long side at the level of detail of the footprint
/// over their count, and averages them. A footprint as wide as it's long, and every texture GX
/// samples nearest, is sampled as GX does.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Anisotropy(u32);

impl Anisotropy {
    /// GX's own sampling.
    pub const OFF: Anisotropy = Anisotropy(1);
    /// The choices: off, then 2, 4, 8 and 16 samples.
    pub const CHOICES: [Anisotropy; 5] = [
        Anisotropy(1),
        Anisotropy(2),
        Anisotropy(4),
        Anisotropy(8),
        Anisotropy(16),
    ];

    /// At most `samples` samples along a footprint: the largest choice not above it (off
    /// below 2).
    pub fn new(samples: u32) -> Anisotropy {
        Anisotropy::CHOICES
            .into_iter()
            .rev()
            .find(|a| a.0 <= samples)
            .unwrap_or(Anisotropy::OFF)
    }

    /// The most samples taken along a footprint (1: GX's one).
    pub fn samples(self) -> u32 {
        self.0.max(1)
    }

    pub fn is_off(self) -> bool {
        self.samples() < 2
    }

    /// What the shader's `filtering.x` holds: 0 when off, which every draw had before.
    fn word(self) -> u32 {
        if self.is_off() { 0 } else { self.0 }
    }
}

/// Uniforms are bound at offsets aligned to 256 bytes.
const UNIFORM_STRIDE: usize = std::mem::size_of::<Uniforms>().next_multiple_of(256);

const MODE_DRAW: u32 = 0;
const MODE_CLEAR: u32 = 1;
const MODE_DEPTH_ONLY: u32 = 2;

/// What a pipeline is made for: blending, which channels it writes, and depth.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct PipelineKey {
    /// None, or (src factor, dst factor, subtract) as BP 0x41 has them, and whether the written
    /// alpha is the constant (destination alpha).
    blend: Option<(u32, u32, bool)>,
    const_alpha: bool,
    write_color: bool,
    write_alpha: bool,
    depth_compare: Option<u32>,
    depth_write: bool,
    /// The fragment shader promises a depth no nearer than the rasterized one
    /// (`early_depth_test(greater_equal)`), so the GPU can drop fragments its depth test would
    /// fail before shading them.
    early_z: bool,
    vertices: Vertices,
}

/// What a pipeline's vertices are: the draws' own words (`vs_main`), or a mesh's, which the
/// transforms on the GPU wrote (`vs_mesh`), drawn with GX's back face culling as the GPU's.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
struct Vertices {
    mesh: bool,
    /// The faces culled: none (0), the front (1) or the back (2), as the GPU faces them.
    cull: u8,
    /// Whether clockwise triangles face the front (a viewport mirrored horizontally).
    front_cw: bool,
}

impl PipelineKey {
    fn pack(&self) -> [u32; 8] {
        let (has_blend, src, dst, sub) = match self.blend {
            Some((s, d, sub)) => (1, s, d, u32::from(sub)),
            None => (0, 0, 0, 0),
        };
        [
            has_blend
                | sub << 1
                | u32::from(self.const_alpha) << 2
                | u32::from(self.early_z) << 3
                | u32::from(self.vertices.mesh) << 4
                | u32::from(self.vertices.cull) << 5
                | u32::from(self.vertices.front_cw) << 7,
            src,
            dst,
            u32::from(self.write_color),
            u32::from(self.write_alpha),
            self.depth_compare.map_or(8, |c| c & 7),
            u32::from(self.depth_write),
            0x4D47_5055, // a mark, so a stray list isn't taken for keys
        ]
    }

    fn unpack(k: [u32; 8]) -> Option<PipelineKey> {
        if k[7] != 0x4D47_5055 || k[1] > 7 || k[2] > 7 || k[5] > 8 {
            return None;
        }
        Some(PipelineKey {
            blend: (k[0] & 1 != 0).then_some((k[1], k[2], k[0] & 2 != 0)),
            const_alpha: k[0] & 4 != 0,
            write_color: k[3] != 0,
            write_alpha: k[4] != 0,
            depth_compare: (k[5] < 8).then_some(k[5]),
            depth_write: k[6] != 0,
            early_z: k[0] & 8 != 0,
            vertices: Vertices {
                mesh: k[0] & 16 != 0,
                cull: (k[0] >> 5 & 3) as u8,
                front_cw: k[0] & 128 != 0,
            },
        })
    }
}

/// What a draw call draws: its indices, from the frame's vertices or a mesh's.
#[derive(Clone, Copy)]
struct Geometry {
    first: u32,
    count: u32,
    vertices: Vertices,
}

struct Command {
    pipeline: PipelineKey,
    /// The draw's specialized shader (`tev::Specializer`), or `tev::UBER`.
    tev: u32,
    uniform: u32,
    textures: [u32; 8],
    /// The vertices' texture coordinates (the draw call's instance).
    texgens: u32,
    /// Its indices: in the frame's (`Renderer::indices`), or for a mesh's vertices
    /// (`pipeline.vertices.mesh`) in the flush's mesh indices, which name the transforms'
    /// output vertices.
    first: u32,
    count: u32,
    scissor: [u32; 4],
}

/// One value the EFB holds everywhere outside a rectangle drawn in since it was cleared whole.
#[derive(Clone, Copy)]
struct Outside<T> {
    value: T,
    /// The bounds (left, top, right, bottom) of every draw since, if any.
    drawn: Option<[u32; 4]>,
}

impl<T: Copy + PartialEq> Outside<T> {
    fn new(value: T) -> Self {
        Outside { value, drawn: None }
    }

    fn draw(&mut self, [x, y, w, h]: [u32; 4]) {
        if w == 0 || h == 0 {
            return;
        }
        let [l, t, r, b] = self.drawn.unwrap_or([x, y, x + w, y + h]);
        self.drawn = Some([l.min(x), t.min(y), r.max(x + w), b.max(y + h)]);
    }

    /// Whether clearing `rect` to `value` leaves what clearing all of the EFB to it would:
    /// `rect` is all of it, or everything outside it already holds the value.
    fn cleared_whole(&self, [x, y, w, h]: [u32; 4], value: T) -> bool {
        if [x, y, w, h] == [0, 0, EFB_WIDTH, EFB_HEIGHT] {
            return true;
        }
        self.value == value
            && self
                .drawn
                .is_none_or(|[l, t, r, b]| x <= l && y <= t && r <= x + w && b <= y + h)
    }
}

/// What the EFB is known to hold where nothing has drawn since its last clear of all of it, so
/// a clear of only part of it can still be made by clearing all of it. New targets hold zeros.
#[derive(Clone, Copy)]
struct Known {
    /// RGBA.
    color: Outside<[u8; 4]>,
    /// All of the EFB's alpha, while nothing writes alpha: in a format without alpha a clear
    /// keeps it, as the target's alpha channel still holds it.
    alpha: Option<u8>,
    depth: Outside<u32>,
}

impl Known {
    fn new() -> Known {
        Known {
            color: Outside::new([0; 4]),
            alpha: Some(0),
            depth: Outside::new(0),
        }
    }
}

/// A clear of all of the EFB made by the next render pass's load operations: RGBA, and the
/// depth as the EFB holds it (24 bits).
#[derive(Clone, Copy, Default)]
struct PendingClear {
    color: Option<[u8; 4]>,
    depth: Option<u32>,
}

struct TexEntry {
    view: wgpu::TextureView,
    _texture: wgpu::Texture,
    levels: u32,
    last_used: u64,
    /// Its texels' bytes, for a texture decoded from memory; 0 for a copy from the EFB's.
    decoded: u64,
}

/// Bytes of texels decoded from memory kept while nothing samples them: past this, the least
/// recently used go first ([`to_evict`]). A match's textures take about 15 MB (Fountain of
/// Dreams with Fox and Marth), so a match keeps every texture it has drawn, and one that comes
/// back (a joint shown again, an effect used again) isn't decoded again.
const TEXTURE_BUDGET: u64 = 128 << 20;

/// Frames a copy from the EFB's texture is kept while nothing samples it.
pub const COPY_KEPT_FOR: u64 = 120;

/// The textures to drop at frame `frame`, of `entries` (each its slot, the frame it was last
/// used and its decoded bytes, 0 for a copy's): copies unused for [`COPY_KEPT_FOR`] frames, and
/// while the decoded ones hold more than `budget` bytes, those not used this frame, least
/// recently used first.
fn to_evict(entries: &[(usize, u64, u64)], frame: u64, budget: u64) -> Vec<usize> {
    let mut gone: Vec<usize> = entries
        .iter()
        .filter(|&&(_, used, decoded)| decoded == 0 && used + COPY_KEPT_FOR < frame)
        .map(|e| e.0)
        .collect();
    let mut held: u64 = entries.iter().map(|e| e.2).sum();
    if held > budget {
        let mut old: Vec<&(usize, u64, u64)> = entries
            .iter()
            .filter(|&&(_, used, decoded)| decoded > 0 && used < frame)
            .collect();
        old.sort_by_key(|e| e.1);
        for &&(slot, _, decoded) in &old {
            if held <= budget {
                break;
            }
            gone.push(slot);
            held -= decoded;
        }
    }
    gone
}

/// A texture by what it's decoded from: its size, format and levels, the palette's format (0
/// without a palette) and the hash of its bytes and palette's, as [`TexKey`] has them.
type Content = (u32, u32, u32, u32, u32, u64);

/// A texture to make before it's drawn ([`Renderer::prepare_textures`]): an image's bytes (its
/// levels) and, for a palette format, its palette as texture memory holds it once loaded.
#[derive(Clone, Debug)]
pub struct TexturePrep {
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub levels: u32,
    pub tlut_format: u32,
    pub tlut: Vec<u8>,
    pub bytes: Arc<[u8]>,
}

impl TexturePrep {
    /// What it's decoded from as a draw's texture would key it ([`Content`]), the bytes its
    /// levels take; None when its bytes or palette are short of what a draw reads.
    fn content(&self) -> Option<(Content, usize)> {
        let max_levels = 32 - self.width.max(self.height).leading_zeros();
        let image = Image {
            address: 0,
            width: self.width,
            height: self.height,
            format: self.format,
            levels: self.levels.clamp(1, max_levels),
        };
        let size = image.size() as usize;
        let mut hash = hash_bytes(self.bytes.get(..size)?);
        let mut tlut_format = 0;
        if let Some(entries) = texture::palette_entries(self.format) {
            let len = entries as usize * 2;
            hash ^= hash_bytes(self.tlut.get(..len)?).rotate_left(17);
            tlut_format = self.tlut_format;
        }
        let c = (
            image.width,
            image.height,
            image.format,
            image.levels,
            tlut_format,
            hash,
        );
        Some((c, size))
    }
}

/// A texture as the cache keys it: its image, its palette, and a hash of their bytes.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct TexKey {
    image: (u32, u32, u32, u32, u32),
    tlut_format: u32,
    hash: u64,
}

/// A frame: a copy to the XFB, as shown.
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// The pixels, unless the frame stayed on the GPU (`xfb_on_gpu` without `xfb_readback`).
    pub rgba: Vec<u8>,
    /// The frame on the GPU, with `xfb_on_gpu`.
    pub texture: Option<wgpu::Texture>,
}

impl Frame {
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
    /// The queue, its writes to buffers and its submissions in order (on a thread of their
    /// own on the render thread: `submit`).
    queue: submit::Ordered,
    efb: wgpu::Texture,
    efb_view: wgpu::TextureView,
    /// The multisampled EFB the draws go to, with `samples` above 1, resolved into `efb`.
    efb_msaa: Option<wgpu::TextureView>,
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
    textures: Vec<Option<TexEntry>>,
    texture_ids: FxHashMap<TexKey, u32>,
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
    copies: Vec<(u32, Vec<u8>, u64)>,
    /// How many copies to textures there have been, which numbers them (copy::Footprints).
    pub(crate) copies_made: u64,
    /// What copies wrote since the host last took it (`Sink::take_written`).
    written: Vec<(u32, Vec<u8>)>,
    /// Copies from the EFB kept on the GPU instead, by the address they copied to.
    copier: copy::Copier,
    gpu_copies: FxHashMap<u32, copy::Copied>,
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
    on_cpu: FxHashSet<u32>,
    scratch: Scratch,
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
    /// Times each render pass on the GPU, when set ([`Renderer::set_timer`]).
    timer: Option<GpuTimer>,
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

/// The EFB's targets at a scale and width: what a resize makes again.
struct EfbTargets {
    efb: wgpu::Texture,
    efb_view: wgpu::TextureView,
    efb_msaa: Option<wgpu::TextureView>,
    depth_view: wgpu::TextureView,
}

impl EfbTargets {
    fn new(device: &wgpu::Device, scale: u32, width: u32, samples: u32) -> EfbTargets {
        let size = wgpu::Extent3d {
            width,
            height: EFB_HEIGHT * scale,
            depth_or_array_layers: 1,
        };
        let efb = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("efb"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: COLOR_FORMAT,
            // Written directly only by tests (`scaled_copy_tests`).
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let efb_msaa = (samples > 1).then(|| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some("efb, multisampled"),
                    size,
                    mip_level_count: 1,
                    sample_count: samples,
                    dimension: wgpu::TextureDimension::D2,
                    format: COLOR_FORMAT,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                    view_formats: &[],
                })
                .create_view(&Default::default())
        });
        let depth = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("efb depth"),
            size,
            mip_level_count: 1,
            sample_count: samples,
            dimension: wgpu::TextureDimension::D2,
            format: DEPTH_FORMAT,
            // Read by a depth copy (`copy::DepthReader`).
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        EfbTargets {
            efb_view: efb.create_view(&Default::default()),
            efb,
            efb_msaa,
            depth_view: depth.create_view(&Default::default()),
        }
    }
}

/// The texture coordinates the transform unit generates for a draw.
fn texgens(state: &State) -> usize {
    (state.xf[xform::NUM_TEXGENS] & 0xF).min(8) as usize
}

/// The texture maps a draw's TEV and indirect stages read.
fn texture_maps(state: &State) -> impl Iterator<Item = usize> + '_ {
    let genmode = state.bp[0x00];
    let tev = (0..=bits(genmode, 10, 4)).filter_map(move |n| {
        let order = state.bp[0x28 + (n as usize >> 1)];
        let shift = (n & 1) * 12;
        (bits(order, shift + 6, 1) != 0).then(|| bits(order, shift, 3) as usize)
    });
    let indirect =
        (0..bits(genmode, 16, 3).min(4)).map(move |i| bits(state.bp[0x27], 6 * i, 3) as usize);
    tev.chain(indirect)
}

/// The image texture map `map` samples, with no more levels than its size has.
fn sampled_image(state: &State, map: usize) -> Image {
    let image = Image::of(&state.bp, map);
    let max_levels = 32 - image.width.max(image.height).leading_zeros();
    Image {
        levels: image.levels.clamp(1, max_levels),
        ..image
    }
}

/// A fast hash of bytes, for telling textures apart.
fn hash_bytes(bytes: &[u8]) -> u64 {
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

/// Dolphin's rounding of a float to an integer: truncation, then up from a half or more. In
/// floats, as an `i32` saturates at 2^31 sixteenths of a pixel (134 million pixels), and a
/// vertex just behind the eye lies farther out: saturated, it moved in clip space.
fn iround(x: f32) -> f32 {
    let t = x.trunc();
    if x - t >= 0.5 { t + 1.0 } else { t }
}

/// A position in the EFB, snapped to the rasterizer's sixteenths and moved so the GPU's pixel
/// centers sample where the GameCube's rasterizer does (9/16 into a pixel, as Dolphin's has it).
fn snap(v: f32) -> f32 {
    (iround(16.0 * v) - 1.0) / 16.0
}

/// Makes sure every command has a pipeline to draw with: where its uber pipeline isn't made
/// yet (it's made on the shader threads), its specialized one made on the spot, the commands'
/// together on every shader thread and this one; a command only the uber shader draws waits for
/// its own. Nothing to do once every uber pipeline asked for is made.
fn ready(commands: &[Command], tev: &mut tev::Specializer) {
    if !tev.uber_pending() {
        return;
    }
    let mut wanted = Vec::new();
    let mut uber = Vec::new();
    for c in commands {
        if tev.uber(c.pipeline).is_some() || tev.pipeline(c.pipeline, c.tev).is_some() {
            continue;
        }
        if c.tev == tev::UBER {
            uber.push(c.pipeline);
        } else {
            wanted.push((c.pipeline, c.tev));
        }
    }
    if !wanted.is_empty() {
        tev.make_now(&wanted);
    }
    for key in uber {
        tev.uber_now(key);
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

/// A pipeline drawing with `vertex`'s `vs_main` or `vs_mesh` and `fragment`'s `fs_main` for what
/// `key` says.
fn make_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    cache: Option<&wgpu::PipelineCache>,
    samples: u32,
    key: PipelineKey,
    vertex: &wgpu::ShaderModule,
    fragment: &wgpu::ShaderModule,
) -> wgpu::RenderPipeline {
    let blend = key.blend.map(|(src, dst, subtract)| {
        let component = |is_alpha: bool| {
            if subtract {
                wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::One,
                    dst_factor: wgpu::BlendFactor::One,
                    operation: wgpu::BlendOperation::ReverseSubtract,
                }
            } else if is_alpha && key.const_alpha {
                wgpu::BlendComponent::REPLACE
            } else {
                wgpu::BlendComponent {
                    src_factor: blend_factor(src, true),
                    dst_factor: blend_factor(dst, false),
                    operation: wgpu::BlendOperation::Add,
                }
            }
        };
        wgpu::BlendState {
            color: component(false),
            alpha: component(true),
        }
    });
    let mut mask = wgpu::ColorWrites::empty();
    if key.write_color {
        mask |= wgpu::ColorWrites::COLOR;
    }
    if key.write_alpha {
        mask |= wgpu::ColorWrites::ALPHA;
    }
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: None,
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: vertex,
            entry_point: Some(if key.vertices.mesh {
                "vs_mesh"
            } else {
                "vs_main"
            }),
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState {
            front_face: if key.vertices.front_cw {
                wgpu::FrontFace::Cw
            } else {
                wgpu::FrontFace::Ccw
            },
            cull_mode: match key.vertices.cull {
                1 => Some(wgpu::Face::Front),
                2 => Some(wgpu::Face::Back),
                _ => None,
            },
            ..Default::default()
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: DEPTH_FORMAT,
            depth_write_enabled: Some(key.depth_write),
            depth_compare: Some(
                key.depth_compare
                    .map_or(wgpu::CompareFunction::Always, compare_function),
            ),
            stencil: Default::default(),
            bias: Default::default(),
        }),
        multisample: wgpu::MultisampleState {
            count: samples,
            ..Default::default()
        },
        fragment: Some(wgpu::FragmentState {
            module: fragment,
            entry_point: Some("fs_main"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: COLOR_FORMAT,
                blend,
                write_mask: mask,
            })],
        }),
        multiview_mask: None,
        cache,
    })
}

fn compare_function(func: u32) -> wgpu::CompareFunction {
    use wgpu::CompareFunction as C;
    match func {
        0 => C::Never,
        1 => C::Less,
        2 => C::Equal,
        3 => C::LessEqual,
        4 => C::Greater,
        5 => C::NotEqual,
        6 => C::GreaterEqual,
        _ => C::Always,
    }
}

/// A blend factor of BP 0x41 for the color or alpha component; src1 is the TEV's alpha.
fn blend_factor(factor: u32, is_src: bool) -> wgpu::BlendFactor {
    use wgpu::BlendFactor as F;
    match factor {
        0 => F::Zero,
        1 => F::One,
        2 => {
            if is_src {
                F::Dst
            } else {
                F::Src
            }
        }
        3 => {
            if is_src {
                F::OneMinusDst
            } else {
                F::OneMinusSrc
            }
        }
        4 => F::Src1Alpha,
        5 => F::OneMinusSrc1Alpha,
        6 => F::DstAlpha,
        _ => F::OneMinusDstAlpha,
    }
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
        let copier = copy::Copier::new(&device, &targets.efb_view);
        let passthrough = device.adapter_info().backend == wgpu::Backend::Vulkan
            && device
                .features()
                .contains(wgpu::Features::PASSTHROUGH_SHADERS)
            && std::env::var("MELEE_TEV_PASSTHROUGH").map_or(true, |v| v != "0" && v != "off");
        let dedup_shader_compile = device.adapter_info().backend == wgpu::Backend::Dx12;
        let tev = tev::Specializer::new(
            tev::TevMode::for_device(&device),
            tev::Maker {
                device: device.clone(),
                layout,
                cache: None,
                samples,
                checks,
                passthrough,
                uber: module,
                uber_early: early_module,
                dedup_shader_compile,
            },
        );
        let mut r = Renderer {
            efb_view: targets.efb_view,
            efb_msaa: targets.efb_msaa,
            samples,
            depth_view: targets.depth_view,
            efb: targets.efb,
            device,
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
            textures: Vec::new(),
            texture_ids: FxHashMap::default(),
            by_content: FxHashMap::default(),
            bind_groups: FxHashMap::default(),
            hashes: FxHashMap::default(),
            stable_hashes: FxHashMap::default(),
            held_hashes: FxHashMap::default(),
            copies: Vec::new(),
            copies_made: 0,
            written: Vec::new(),
            copier,
            gpu_copies: FxHashMap::default(),
            depth_reader: None,
            footprints: copy::Footprints::default(),
            track_copies: true,
            flush_at: None,
            on_cpu: Default::default(),
            copies_to_memory: Vec::new(),
            scratch: Scratch::default(),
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
            timer: None,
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

    /// Makes a driver pipeline cache on `device` from an earlier run's `data` (from
    /// [`Renderer::pipeline_cache_data`]), where the device has `Features::PIPELINE_CACHE`.
    /// Several renderers on one device can share the cache via [`Renderer::share_pipeline_cache`].
    pub fn create_pipeline_cache(
        device: &wgpu::Device,
        data: Option<&[u8]>,
    ) -> Option<wgpu::PipelineCache> {
        if !device.features().contains(wgpu::Features::PIPELINE_CACHE) {
            return None;
        }
        // Safety: the data comes from `get_data` of a cache made on this kind of device;
        // `fallback` has wgpu start afresh when it doesn't match the adapter.
        Some(unsafe {
            device.create_pipeline_cache(&wgpu::PipelineCacheDescriptor {
                label: Some("melee-gpu"),
                data,
                fallback: true,
            })
        })
    }

    /// Uses the driver's pipeline cache from an earlier run (`data`, from
    /// [`Renderer::pipeline_cache_data`]), where the device keeps one: pipelines it holds
    /// compile without the driver's work. Call before drawing.
    pub fn use_pipeline_cache(&mut self, data: Option<&[u8]>) {
        let cache = Self::create_pipeline_cache(&self.device, data);
        self.share_pipeline_cache(cache);
    }

    /// Uses `cache` as the driver's pipeline cache: several renderers on one device share one
    /// cache so `driver-pipelines.bin` is loaded once instead of once per renderer.
    pub fn share_pipeline_cache(&mut self, cache: Option<wgpu::PipelineCache>) {
        self.cache = cache;
        self.tev.maker.cache = self.cache.clone();
    }

    /// Whether specialized fragment shaders on this renderer hand SPIR-V directly to Vulkan
    /// (`PASSTHROUGH_SHADERS`) instead of keeping naga IR alive inside each pipeline.
    pub fn uses_passthrough_shaders(&self) -> bool {
        self.tev.maker.passthrough
    }

    /// The driver's pipeline cache's contents, to keep for the next run.
    pub fn pipeline_cache_data(&self) -> Option<Vec<u8>> {
        self.cache.as_ref().and_then(|c| c.get_data())
    }

    /// The pipelines made so far, by what they're made for, to make again at the next run's
    /// start ([`Renderer::warm`]): a frame never waits for a pipeline it has needed before. In
    /// the order first asked for, so the next run makes first what it's likely to need first.
    pub fn pipeline_keys(&self) -> Vec<[u32; 8]> {
        self.tev.uber_keys().map(|k| k.pack()).collect()
    }

    /// Makes the pipelines `keys` name, as [`Renderer::pipeline_keys`] gave them, on the shader
    /// threads, in their order, before the lists' specialized ones on a third of the threads (at
    /// once with `MELEE_TEV=0` or `sync`): a draw whose uber pipeline isn't made yet has its
    /// specialized one made on the spot instead.
    pub fn warm(&mut self, keys: &[[u32; 8]]) {
        for k in keys {
            if let Some(mut key) = PipelineKey::unpack(*k) {
                key.early_z &= self.early_z();
                self.tev.ask_uber(key, false);
            }
        }
    }

    /// [`Renderer::warm`] for the shipped list's uber pipelines: a wait for the player's own
    /// ([`Renderer::finish_specialized_within`]) doesn't wait for them.
    pub fn warm_shipped_pipelines(&mut self, keys: &[[u32; 8]]) {
        for k in keys {
            if let Some(mut key) = PipelineKey::unpack(*k) {
                key.early_z &= self.early_z();
                self.tev.ask_uber_shipped(key);
            }
        }
    }

    /// Whether this renderer's draws test depth before their shaders where they can.
    fn early_z(&self) -> bool {
        self.tev.maker.uber_early.is_some()
    }

    /// The pipelines with specialized shaders asked for so far, each what it's made for
    /// ([`Renderer::pipeline_keys`]' words) and then its TEV configuration's, to make again at
    /// the next run's start ([`Renderer::warm_specialized`]).
    pub fn specialized_keys(&self) -> Vec<Vec<u32>> {
        self.tev.keys()
    }

    /// The words of each of [`Renderer::specialized_keys`]' entries, and a mark that changes
    /// with what they hold, for a saved list.
    pub fn specialized_key_format() -> (usize, u32) {
        (8 + tev::UID_WORDS, tev::LIST_MARK)
    }

    /// Makes the pipelines `keys` name, as [`Renderer::specialized_keys`] gave them, on the
    /// shader threads behind any a draw needs (at once with `MELEE_TEV=sync`). An entry that
    /// isn't one this build reads is left out; one made for early z, on a renderer whose draws
    /// can't test depth early (no `SHADER_EARLY_DEPTH_TEST`, or samples), is made without it, as
    /// its draws ask for it there. Returns how many pipelines it asked for that weren't before.
    pub fn warm_specialized(&mut self, keys: &[Vec<u32>]) -> usize {
        self.warm_list(keys, false)
    }

    /// [`Renderer::warm_specialized`] for the shipped list (`data/pipelines`): made after the
    /// saved list's, and kept out of [`Renderer::specialized_keys`] until a draw asks for one.
    pub fn warm_shipped(&mut self, keys: &[Vec<u32>]) -> usize {
        self.warm_list(keys, true)
    }

    fn warm_list(&mut self, keys: &[Vec<u32>], shipped: bool) -> usize {
        let early_z = self.early_z();
        let aniso = self.aniso_enabled();
        let before = self.tev.asked();
        for k in keys {
            let Some((mut key, uid)) = Self::specialized_entry(k) else {
                continue;
            };
            key.early_z &= early_z;
            if shipped {
                self.tev.request_shipped(key, uid, aniso);
            } else {
                self.tev.request(key, uid, aniso, false);
            }
        }
        self.tev.asked() - before
    }

    /// A saved list's entry, if it's one this build reads: what its pipeline is made for and its
    /// TEV configuration.
    fn specialized_entry(k: &[u32]) -> Option<(PipelineKey, tev::Uid)> {
        let (n, _) = Self::specialized_key_format();
        if k.len() != n {
            return None;
        }
        let key = PipelineKey::unpack(k[..8].try_into().unwrap())?;
        Some((key, tev::Uid::from_words(&k[8..])?))
    }

    /// Whether `k` is a saved list's entry this build reads ([`Renderer::warm_specialized`]).
    pub fn reads_specialized_entry(k: &[u32]) -> bool {
        Self::specialized_entry(k).is_some()
    }

    /// Whether `k` is an uber pipeline's key this build reads ([`Renderer::warm`]).
    pub fn reads_pipeline_key(k: &[u32; 8]) -> bool {
        PipelineKey::unpack(*k).is_some()
    }

    /// What the specialized shaders have done.
    pub fn specialized_stats(&self) -> TevStats {
        self.tev.stats()
    }

    /// Holds `hash` as the hash of the memory at `range` that the game thread sent.
    pub(crate) fn hold(&mut self, range: (u32, u32), hash: u64) {
        if self.held_hashes.insert(range, hash) != Some(hash) {
            let start = range.0 & PHYS_MASK;
            self.materials.forget(start, start + range.1);
        }
    }

    /// Takes the specialized pipelines `shared` holds as this renderer asks for them, and puts
    /// those it makes there ([`SharedSpecialized`]; every renderer sharing one is on this
    /// device). Set it before [`Renderer::warm_specialized`], which then takes what's there.
    pub fn share_specialized(&mut self, shared: Option<SharedSpecialized>) {
        self.tev.shared = shared;
    }

    /// Makes this renderer one that draws a scene's first frames ahead of the renderer that
    /// will show them, for the specialized pipelines it makes, which it shares
    /// ([`Renderer::share_specialized`]; the other takes them at its draws). It makes no uber
    /// pipeline (seconds each with a cold driver cache, and a thread held while it's dropped):
    /// every draw is drawn with its specialized pipeline, made on the spot. What it draws is
    /// thrown away.
    pub fn draw_ahead(&mut self) {
        self.tev.ahead = true;
    }

    /// Filters textures seen at an angle with `a` from the next draw on.
    pub fn set_anisotropy(&mut self, a: Anisotropy) {
        self.anisotropy.store(a.samples(), Ordering::Relaxed);
    }

    /// Takes anisotropic filtering's setting from `shared` (an [`Anisotropy::samples`]) as each
    /// draw is pushed: the player's, which it changes for every renderer it made.
    pub fn share_anisotropy(&mut self, shared: Arc<AtomicU32>) {
        self.anisotropy = shared;
    }

    /// The anisotropic filtering draws take now.
    pub fn anisotropy(&self) -> Anisotropy {
        Anisotropy::new(self.anisotropy.load(Ordering::Relaxed))
    }

    /// Waits for every specialized pipeline asked for to be made, and counts the draw calls
    /// with and without them from here: the end of a warm-up.
    pub fn finish_specialized(&mut self) {
        self.tev.finish();
    }

    /// [`Renderer::finish_specialized`] for the player's own pipelines (not those the shipped
    /// list alone asked for), waiting at most `limit`; returns how many of the player's own
    /// specialized pipelines asked for are made, and how many were asked for. The rest go on
    /// being made in the order asked.
    pub fn finish_specialized_within(&mut self, limit: std::time::Duration) -> (usize, usize) {
        self.tev.finish_within(Some(limit), true);
        self.tev.made_of()
    }

    /// How draws get their specialized shaders from now on.
    pub fn set_tev_mode(&mut self, mode: TevMode) {
        self.tev.mode = mode;
        self.materials.clear();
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
    fn pass_time(&mut self, stage: gpu_time::Stage) -> Option<gpu_time::PassTime> {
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

    fn note(&mut self, what: &'static str) {
        *self.unsupported.entry(what).or_default() += 1;
    }

    fn add_texture(&mut self, width: u32, height: u32, levels: &[Vec<u8>]) -> u32 {
        let decoded = levels.iter().map(|l| l.len() as u64).sum::<u64>().max(1);
        let mip_count = levels.len() as u32;
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: mip_count,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Uint,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        for (level, rgba) in levels.iter().enumerate() {
            // Our level's size, as Dolphin's software renderer has it, against wgpu's.
            let (ow, oh) = (((width - 1) >> level) + 1, ((height - 1) >> level) + 1);
            let (gw, gh) = ((width >> level).max(1), (height >> level).max(1));
            let (w, h) = (ow.min(gw), oh.min(gh));
            let mut data = Vec::with_capacity((w * h * 4) as usize);
            for row in 0..h {
                let start = (row * ow * 4) as usize;
                data.extend_from_slice(&rgba[start..start + (w * 4) as usize]);
            }
            {
                let _g = lost::guard(lost::Op::QueueWrite);
                self.queue.raw().write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &texture,
                        mip_level: level as u32,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    &data,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(w * 4),
                        rows_per_image: Some(h),
                    },
                    wgpu::Extent3d {
                        width: w,
                        height: h,
                        depth_or_array_layers: 1,
                    },
                );
            }
        }
        self.insert_texture(texture, mip_count, decoded)
    }

    /// Makes the textures `preps` describe that aren't made yet, before anything draws them: a
    /// draw of the same bytes takes the one made ([`Content`]) rather than decoding its own.
    /// They're decoded on several threads. Returns how many were made.
    /// Makes the copy to the XFB on the GPU's pipelines and buffers, if they aren't (2.5 ms on
    /// this PC's driver): at the first copy, or ahead of a match's first frame
    /// ([`Renderer::prepare_textures`]).
    fn make_xfb(&mut self) {
        if self.gpu_xfb.is_none() {
            let start = std::time::Instant::now();
            let pipelines = self.xfb_pipelines();
            let x = xfb::GpuXfb::new(&self.device, &self.queue, &self.efb_view, pipelines);
            self.gpu_xfb = Some(x);
            made::add(made::What::Setup, start);
        }
    }

    /// The textures `preps` describe, made before a match's first frame (see
    /// [`TexturePrep`]); with the copy to the XFB on the GPU, its pipelines too, which the
    /// first frame would make. Returns how many textures were made.
    pub fn prepare_textures(&mut self, preps: &[TexturePrep]) -> usize {
        if self.xfb_on_gpu {
            self.make_xfb();
        }
        let mut todo: Vec<(&TexturePrep, Content)> = Vec::new();
        for p in preps {
            if let Some((c, _)) = p.content()
                && !self.by_content.contains_key(&c)
                && !todo.iter().any(|t| t.1 == c)
            {
                todo.push((p, c));
            }
        }
        let threads = std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .min(8);
        let chunk = todo.len().div_ceil(threads).max(1);
        let decoded: Vec<Vec<Vec<u8>>> = std::thread::scope(|scope| {
            let jobs: Vec<_> = todo
                .chunks(chunk)
                .map(|part| {
                    scope.spawn(move || {
                        part.iter()
                            .map(|(p, c)| {
                                texture::decode(
                                    &p.bytes, p.width, p.height, c.3, p.format, &p.tlut, c.4,
                                )
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            jobs.into_iter()
                .flat_map(|j| j.join().expect("a texture decoded"))
                .collect()
        });
        for ((p, c), levels) in todo.iter().zip(&decoded) {
            let id = self.add_texture(p.width, p.height, levels);
            self.by_content.insert(*c, id);
        }
        todo.len()
    }

    /// Gives `texture` an id, reusing a free one.
    fn insert_texture(&mut self, texture: wgpu::Texture, levels: u32, decoded: u64) -> u32 {
        let entry = TexEntry {
            view: texture.create_view(&Default::default()),
            _texture: texture,
            levels,
            last_used: self.frame,
            decoded,
        };
        let free = self
            .textures
            .iter()
            .skip(1)
            .position(Option::is_none)
            .map(|i| i + 1);
        match free {
            Some(i) => {
                self.textures[i] = Some(entry);
                i as u32
            }
            None => {
                self.textures.push(Some(entry));
                (self.textures.len() - 1) as u32
            }
        }
    }

    /// Memory as the GPU reads it: with what copies from the EFB wrote over it.
    fn read_memory(&self, mem: &dyn Memory, address: u32, len: u32) -> Vec<u8> {
        let mut buf = vec![0; len as usize];
        mem.read(address, &mut buf);
        let (start, end) = (address as u64, address as u64 + len as u64);
        for (at, bytes, _) in &self.copies {
            let (cs, ce) = (*at as u64, *at as u64 + bytes.len() as u64);
            let (from, to) = (start.max(cs), end.min(ce));
            if from < to {
                buf[(from - start) as usize..(to - start) as usize]
                    .copy_from_slice(&bytes[(from - cs) as usize..(to - cs) as usize]);
            }
        }
        buf
    }

    /// Whether a copy from the EFB this renderer encoded into memory lies over any of the
    /// range.
    fn copied_over(&self, address: u32, len: u32) -> bool {
        let (start, end) = (u64::from(address), u64::from(address) + u64::from(len));
        self.copies.iter().any(|(at, bytes, _)| {
            let (cs, ce) = (u64::from(*at), u64::from(*at) + bytes.len() as u64);
            start.max(cs) < end.min(ce)
        })
    }

    fn hash_memory(&mut self, mem: &dyn Memory, address: u32, len: u32) -> u64 {
        if let Some(&h) = self.hashes.get(&(address, len)) {
            return h;
        }
        let buf = self.read_memory(mem, address, len);
        let h = hash_bytes(&buf);
        self.hashes.insert((address, len), h);
        h
    }

    /// The texture texture map `map` samples, made if new.
    fn texture(&mut self, state: &State, map: usize, mem: &dyn Memory) -> (u32, u32) {
        let t = self.profile.is_some().then(std::time::Instant::now);
        let (id, levels, _) = self.texture_resolved(state, map, mem);
        if let (Some(p), Some(t)) = (&mut self.profile, t) {
            p.texture += t.elapsed();
        }
        (id, levels)
    }

    /// [`Renderer::texture`]'s texture and levels, and whether its bytes were hashed for this
    /// frame alone (memory neither the host holds as it is nor the game thread sent).
    pub(crate) fn texture_resolved(
        &mut self,
        state: &State,
        map: usize,
        mem: &dyn Memory,
    ) -> (u32, u32, bool) {
        let image = sampled_image(state, map);
        let tlut_reg = state.bp[texture::reg(texture::SETTLUT, map)];
        let tlut_offset = ((tlut_reg & 0x3FF) << 9) as usize;
        // The palette's format only for an image that reads one: another's key doesn't hold
        // what the last palette's texture left in the register (decoding never reads it), so
        // the texture isn't made again after a palette texture of another format.
        let tlut_format = if texture::palette_entries(image.format).is_some() {
            bits(tlut_reg, 10, 2)
        } else {
            0
        };
        let size = image.size();
        // A copy the game has written over since is gone, even within the frame.
        if self.track_copies
            && let Some(gone) = self.footprints.take_if_overwritten(image.address, mem)
        {
            self.forget(gone);
        }
        if let Some(c) = self.gpu_copies.get(&image.address) {
            if (c.format, c.width, c.height, image.levels)
                == (image.format, image.width, image.height, 1)
            {
                // The copy at the render's scale, its scale above the level count's bits
                // (gx.wgsl's `copy_scale`).
                let (id, levels) = match c.scaled {
                    Some((s, k)) => (s, 1 | k << 8),
                    None => (c.id, 1),
                };
                if let Some(Some(entry)) = self.textures.get_mut(id as usize) {
                    entry.last_used = self.frame;
                    return (id, levels, false);
                }
            }
            // Sampled some other way: from now on, its bytes as the encoder would have
            // written them.
            self.note("EFB copy read back to sample it another way");
            self.materialize(image.address);
        }
        // Bytes the host holds as they are and no copy lies over never change: their hash
        // is kept.
        let stable = mem
            .view(image.address, size as usize)
            .filter(|_| !self.copied_over(image.address, size));
        let mut per_frame = false;
        let mut hash = match stable {
            Some(bytes) => *self
                .stable_hashes
                .entry((image.address, size))
                .or_insert_with(|| hash_bytes(bytes)),
            // The hash the game thread sent with the bytes, unless a copy lies over them.
            None => match self.held_hashes.get(&(image.address, size)) {
                Some(&h) if !self.copied_over(image.address, size) => h,
                _ => {
                    per_frame = true;
                    self.hash_memory(mem, image.address, size)
                }
            },
        };
        let tlut = state.tmem.get(tlut_offset..).unwrap_or(&[]);
        if let Some(entries) = texture::palette_entries(image.format) {
            let len = (entries as usize * 2).min(tlut.len());
            hash ^= hash_bytes(&tlut[..len]).rotate_left(17);
        }
        let key = TexKey {
            image: (
                image.address,
                image.width,
                image.height,
                image.format,
                image.levels,
            ),
            tlut_format,
            hash,
        };
        if let Some(&id) = self.texture_ids.get(&key)
            && let Some(Some(entry)) = self.textures.get_mut(id as usize)
        {
            entry.last_used = self.frame;
            return (id, entry.levels, per_frame);
        }
        // Made already from the same bytes: prepared, or at another address.
        let content = (
            image.width,
            image.height,
            image.format,
            image.levels,
            tlut_format,
            hash,
        );
        if let Some(&id) = self.by_content.get(&content)
            && let Some(Some(entry)) = self.textures.get_mut(id as usize)
        {
            entry.last_used = self.frame;
            let levels = entry.levels;
            self.texture_ids.insert(key, id);
            return (id, levels, per_frame);
        }
        let made = std::time::Instant::now();
        let read;
        let data = match stable {
            Some(bytes) => bytes,
            None => {
                read = self.read_memory(mem, image.address, size);
                &read
            }
        };
        let levels = texture::decode(
            data,
            image.width,
            image.height,
            image.levels,
            image.format,
            tlut,
            tlut_format,
        );
        let id = self.add_texture(image.width, image.height, &levels);
        self.texture_ids.insert(key, id);
        self.by_content.insert(content, id);
        made::add(made::What::Texture, made);
        (id, image.levels, per_frame)
    }

    fn bind_group(&mut self, ids: [u32; 8]) {
        if let Some(entry) = self.bind_groups.get_mut(&ids) {
            entry.1 = self.frame;
            return;
        }
        let made = std::time::Instant::now();
        let views: Vec<_> = ids
            .iter()
            .map(|&id| {
                &self.textures[id as usize]
                    .as_ref()
                    .expect("bound texture")
                    .view
            })
            .collect();
        let entries: Vec<_> = views
            .iter()
            .enumerate()
            .map(|(i, v)| wgpu::BindGroupEntry {
                binding: i as u32,
                resource: wgpu::BindingResource::TextureView(v),
            })
            .collect();
        let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.texture_layout,
            entries: &entries,
        });
        self.bind_groups.insert(ids, (group, self.frame));
        made::add(made::What::BindGroup, made);
    }

    fn uniforms_of(state: &State, levels: [u32; 8], mode: [u32; 4]) -> Uniforms {
        let color = |ra: u32, bg: u32| {
            [
                sext(ra & 0x7FF, 11),
                sext(bg >> 12 & 0x7FF, 11),
                sext(bg & 0x7FF, 11),
                sext(ra >> 12 & 0x7FF, 11),
            ]
        };
        let mut u = Uniforms::zeroed();
        u.bp = state.bp;
        for i in 0..4 {
            u.colors[i] = color(state.color_ra[i], state.color_bg[i]);
            u.konsts[i] = color(state.konst_ra[i], state.konst_bg[i]);
        }
        let vp = Viewport::of(&state.xf);
        u.depth = [vp.z_range, vp.far_z, 0.0, 0.0];
        let float = |v: u32| {
            f32::from_bits(bits(v, 19, 1) << 31 | bits(v, 11, 8) << 23 | bits(v, 0, 11) << 12)
        };
        let (a, c) = (state.bp[0xEE], state.bp[0xF1]);
        let nan_case =
            bits(a, 11, 8) == 255 && bits(c, 11, 8) == 255 && bits(a, 19, 1) == bits(c, 19, 1);
        let (fa, fc) = if nan_case {
            (
                0.0,
                if bits(a, 19, 1) == 0 {
                    f32::NEG_INFINITY
                } else {
                    f32::INFINITY
                },
            )
        } else {
            (float(a), float(c))
        };
        u.fog = [fa, fc, vp.wd, 0.0];
        u.levels = [
            [levels[0], levels[1], levels[2], levels[3]],
            [levels[4], levels[5], levels[6], levels[7]],
        ];
        u.mode = mode;
        u
    }

    /// Queues a draw call; one that follows the last with the same state and the vertices
    /// right after its own joins it, as one call draws the same.
    fn push_command(&mut self, c: Command) {
        // Nothing draws outside its scissor.
        let key = c.pipeline;
        if key.write_color || key.write_alpha {
            self.known.color.draw(c.scissor);
        }
        if key.write_alpha {
            self.known.alpha = None;
        }
        if key.depth_write {
            self.known.depth.draw(c.scissor);
        }
        if let Some(last) = self.commands.last_mut()
            && last.pipeline == c.pipeline
            && last.tev == c.tev
            && last.uniform == c.uniform
            && last.textures == c.textures
            && last.texgens == c.texgens
            && last.scissor == c.scissor
            && last.first + last.count == c.first
        {
            last.count += c.count;
            return;
        }
        self.commands.push(c);
    }

    fn push_uniforms(&mut self, u: &Uniforms) -> u32 {
        let mut u = *u;
        // The shader's pixel coordinates are in scaled pixels: the vertical scale, and the
        // EFB's width for the console's 640.
        u.mode[3] = self.scale | (self.width << 4);
        u.filtering[0] = self.anisotropy().word();
        let bytes = bytemuck::bytes_of(&u);
        // The same state as the last draw's shares its uniforms, and so does the same state
        // as any draw's since the last flush.
        if self.uniforms.len() >= UNIFORM_STRIDE {
            let last = self.uniforms.len() - UNIFORM_STRIDE;
            if &self.uniforms[last..last + bytes.len()] == bytes {
                return last as u32;
            }
        }
        let hash = hash_bytes(bytes);
        if let Some(&at) = self.uniform_offsets.get(&hash)
            && &self.uniforms[at as usize..at as usize + bytes.len()] == bytes
        {
            return at;
        }
        let at = self.uniforms.len();
        self.uniforms.extend_from_slice(bytes);
        self.uniforms.resize(at + UNIFORM_STRIDE, 0);
        self.uniform_offsets.insert(hash, at as u32);
        at as u32
    }

    /// The scissor rectangle in the EFB, cut to the viewport (which the GameCube clips to), and
    /// the scissor's offset.
    pub(crate) fn scissor(state: &State, vp: &Viewport) -> ([u32; 4], (f32, f32)) {
        let tl = state.bp[0x20];
        let br = state.bp[0x21];
        let off = state.bp[0x59];
        let (xo, yo) = ((bits(off, 0, 9) * 2) as i32, (bits(off, 10, 9) * 2) as i32);
        let mut left = bits(tl, 12, 11) as i32 - xo;
        let mut top = bits(tl, 0, 11) as i32 - yo;
        let mut right = bits(br, 12, 11) as i32 - xo + 1;
        let mut bottom = bits(br, 0, 11) as i32 - yo + 1;
        let (vl, vr) = (
            vp.x_orig - vp.wd.abs() - xo as f32,
            vp.x_orig + vp.wd.abs() - xo as f32,
        );
        let (vt, vb) = (
            vp.y_orig - vp.ht.abs() - yo as f32,
            vp.y_orig + vp.ht.abs() - yo as f32,
        );
        left = left.max(vl.round() as i32);
        right = right.min(vr.round() as i32);
        top = top.max(vt.round() as i32);
        bottom = bottom.min(vb.round() as i32);
        let left = left.clamp(0, EFB_WIDTH as i32) as u32;
        let right = right.clamp(0, EFB_WIDTH as i32) as u32;
        let top = top.clamp(0, EFB_HEIGHT as i32) as u32;
        let bottom = bottom.clamp(0, EFB_HEIGHT as i32) as u32;
        (
            [
                left,
                top,
                right.saturating_sub(left),
                bottom.saturating_sub(top),
            ],
            (xo as f32, yo as f32),
        )
    }

    /// A vertex at `screen` in the EFB (the screen position of `o`, or a line's or point's
    /// corner beside it), back in clip space for the GPU to clip as the GameCube does.
    fn gpu_vertex(o: &Output, screen: [f32; 3], off: (f32, f32), vp: &Viewport) -> GpuVertex {
        GpuVertex {
            pos: Self::gpu_position(o.clip, screen, off, vp),
            c0: o.color[0],
            c1: o.color[1],
            tex: o.tex,
        }
    }

    /// [`Renderer::gpu_vertex`]'s position.
    fn gpu_position(clip: [f32; 4], screen: [f32; 3], off: (f32, f32), vp: &Viewport) -> [f32; 4] {
        let w = clip[3];
        let (hw, hh) = (EFB_WIDTH as f32 / 2.0, EFB_HEIGHT as f32 / 2.0);
        let x = snap(screen[0] - off.0) / hw - 1.0;
        let y = 1.0 - snap(screen[1] - off.1) / hh;
        // In the eye's plane (w = 0) it has no screen position, only a direction.
        let (x, y) = if x.is_finite() && y.is_finite() {
            (x * w, y * w)
        } else {
            (clip[0] * vp.wd / hw, -clip[1] * vp.ht / hh)
        };
        [x, y, clip[2] + w, w]
    }

    /// The pipeline and uniforms' mode for the state's blending and depth.
    fn pipeline_key(state: &State) -> PipelineKey {
        let zmode = state.bp[0x40];
        let blend = state.bp[0x41];
        let format = bits(state.bp[0x43], 0, 3);
        let has_alpha = format == 1;
        let test = bits(zmode, 0, 1) != 0;
        PipelineKey {
            blend: (bits(blend, 0, 1) != 0).then(|| {
                (
                    bits(blend, 8, 3),
                    bits(blend, 5, 3),
                    bits(blend, 11, 1) != 0,
                )
            }),
            const_alpha: bits(state.bp[0x42], 8, 1) != 0,
            write_color: bits(blend, 3, 1) != 0,
            write_alpha: bits(blend, 4, 1) != 0 && has_alpha,
            depth_compare: test.then(|| bits(zmode, 1, 3)),
            depth_write: test && bits(zmode, 4, 1) != 0,
            early_z: false,
            vertices: Vertices::default(),
        }
    }

    /// Whether a draw's depth test can run before its shader: it tests depth, and writes the
    /// depth it rasterized (no z texture replaces or adds to it, or the z test comes before
    /// texturing) through GXSetViewport's z range 0 to 1, for which `efb_depth` never comes
    /// out nearer than the rasterized depth (see gx.wgsl).
    fn depth_follows_raster(state: &State) -> bool {
        let vp = Viewport::of(&state.xf);
        let test = bits(state.bp[0x40], 0, 1) != 0;
        let ztex = bits(state.bp[0xF5], 2, 2) != 0;
        let early = bits(state.bp[0x43], 6, 1) != 0;
        test && (!ztex || early) && vp.z_range == 16_777_215.0 && vp.far_z == 16_777_215.0
    }

    /// Asks for the draw's uber pipeline: made on the shader threads, the draw waiting for it
    /// only where nothing else can draw it (`MELEE_TEV=0` or `sync`); until it's made, a draw
    /// is drawn with its specialized pipeline, made on the spot if it isn't (`ready`).
    fn pipeline(&mut self, key: PipelineKey) {
        self.tev.ask_uber(key, true);
    }

    /// Whether anisotropic filtering is currently on.
    pub(crate) fn aniso_enabled(&self) -> bool {
        !self.anisotropy().is_off()
    }

    /// The draw's specialized shader (`tev::UBER` for none), asked for if it hasn't been.
    fn specialized(&mut self, state: &State, key: PipelineKey, mode: u32) -> u32 {
        if !self.tev.mode.specializes() {
            return tev::UBER;
        }
        self.tev.request(
            key,
            tev::Uid::of(&state.bp, mode),
            self.aniso_enabled(),
            true,
        )
    }

    /// Clears `rect` of the EFB as a copy with the clear bit does: color, alpha and depth as
    /// their updates are enabled. A target the clear leaves as clearing all of it would is
    /// cleared by the next render pass's load operation instead: in a match every clear, as each
    /// covers what's been drawn and the rest of the EFB holds its values. What's left is drawn as
    /// a rectangle.
    fn clear(&mut self, state: &State, rect: [u32; 4]) {
        let blend = state.bp[0x41];
        let format = bits(state.bp[0x43], 0, 3);
        let mut color = state.bp[0x4F] << 16 | state.bp[0x50] & 0xFFFF;
        // As ARGB from the registers; to RGBA, dropping the precision the format lacks.
        let (a, r, g, b) = (
            color >> 24 & 0xFF,
            color >> 16 & 0xFF,
            color >> 8 & 0xFF,
            color & 0xFF,
        );
        let six = |v: u32| (v & 0xFC) | (v >> 6);
        color = match format {
            1 => six(r) << 24 | six(g) << 16 | six(b) << 8 | six(a),
            _ => r << 24 | g << 16 | b << 8 | a,
        };
        let mut key = PipelineKey {
            blend: None,
            const_alpha: false,
            write_color: bits(blend, 3, 1) != 0,
            write_alpha: bits(blend, 4, 1) != 0 && format == 1,
            depth_compare: Some(7),
            depth_write: bits(state.bp[0x40], 4, 1) != 0,
            early_z: false,
            vertices: Vertices::default(),
        };
        let z = state.bp[0x51] & 0xFF_FFFF;
        let [r, g, b, a] = color.to_be_bytes();
        // A load operation clears all four channels: alpha too, so one that keeps alpha
        // clears it to what all of it holds.
        let whole_color = match (key.write_color, key.write_alpha) {
            (true, true) => Some([r, g, b, a]),
            (true, false) => self.known.alpha.map(|a| [r, g, b, a]),
            _ => None,
        }
        .filter(|&c| self.known.color.cleared_whole(rect, c));
        let whole_depth = key
            .depth_write
            .then_some(z)
            .filter(|&z| self.known.depth.cleared_whole(rect, z));
        #[cfg(test)]
        let (whole_color, whole_depth) = if self.rect_clears {
            (None, None)
        } else {
            (whole_color, whole_depth)
        };
        if whole_color.is_some() || whole_depth.is_some() {
            // What's drawn before the clear is drawn first; clears in a row make one.
            if !self.commands.is_empty() {
                self.flush();
            }
            if let Some(c) = whole_color {
                self.pending_clear.color = Some(c);
                self.known.color = Outside::new(c);
                self.known.alpha = Some(c[3]);
                key.write_color = false;
                key.write_alpha = false;
            }
            if let Some(z) = whole_depth {
                self.pending_clear.depth = Some(z);
                self.known.depth = Outside::new(z);
                key.depth_write = false;
            }
        }
        if key.write_color || key.write_alpha || key.depth_write {
            self.push_rect(state, key, rect, [MODE_CLEAR, color, z, 0]);
        }
    }

    fn push_rect(&mut self, state: &State, key: PipelineKey, rect: [u32; 4], mode: [u32; 4]) {
        let [x, y, w, h] = rect;
        if w == 0 || h == 0 {
            return;
        }
        let first = self.indices.len() as u32;
        // At the depth the shader writes for it, the clear's own. On NVIDIA (Vulkan and D3D12)
        // with the GPU frames behind, the clear sometimes landed at its rasterized depth instead
        // of the one its shader wrote; at 0.5 that left the depth buffer nearer than the whole
        // scene, and the next frame drew only what doesn't test depth (its background color and
        // the HUD).
        let z = efb_depth(mode[2]);
        let corner = |px: u32, py: u32| {
            let nx = px as f32 / (EFB_WIDTH as f32 / 2.0) - 1.0;
            let ny = 1.0 - py as f32 / (EFB_HEIGHT as f32 / 2.0);
            GpuVertex {
                pos: [nx, ny, z, 1.0],
                ..GpuVertex::zeroed()
            }
        };
        let (a, b, c, d) = (
            corner(x, y),
            corner(x + w, y),
            corner(x + w, y + h),
            corner(x, y + h),
        );
        self.push_in_order(&[a, b, c, a, c, d], 0);
        let u = Self::uniforms_of(state, [1; 8], mode);
        let uniform = self.push_uniforms(&u);
        self.pipeline(key);
        self.bind_group([0; 8]);
        // The uber shader draws it, or where its pipeline isn't made yet a clear's specialized
        // one (the clear reads no register).
        if self.tev.uber(key).is_none() {
            self.tev.collect();
        }
        let tev = if self.tev.uber(key).is_none() && mode[0] == MODE_CLEAR {
            self.tev.request(key, tev::clear_uid(), false, true)
        } else {
            tev::UBER
        };
        self.push_command(Command {
            pipeline: key,
            tev,
            texgens: 0,
            uniform,
            textures: [0; 8],
            first,
            count: 6,
            scissor: rect,
        });
    }

    /// The render pass that draws into the EFB, making the pending clear first.
    fn efb_pass<'e>(
        &self,
        encoder: &'e mut wgpu::CommandEncoder,
        clear: PendingClear,
        time: &Option<gpu_time::PassTime>,
    ) -> wgpu::RenderPass<'e> {
        let color = clear.color.map_or(wgpu::LoadOp::Load, |c| {
            let unorm = |v: u8| f64::from(v) / 255.0;
            wgpu::LoadOp::Clear(wgpu::Color {
                r: unorm(c[0]),
                g: unorm(c[1]),
                b: unorm(c[2]),
                a: unorm(c[3]),
            })
        });
        // As gx.wgsl's clear writes it.
        let depth = clear
            .depth
            .map_or(wgpu::LoadOp::Load, |z| wgpu::LoadOp::Clear(efb_depth(z)));
        encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("efb"),
            // With samples, every sample is cleared and the pass resolves them into `efb`.
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: self.efb_msaa.as_ref().unwrap_or(&self.efb_view),
                depth_slice: None,
                resolve_target: self.efb_msaa.as_ref().map(|_| &self.efb_view),
                ops: wgpu::Operations {
                    load: color,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &self.depth_view,
                depth_ops: Some(wgpu::Operations {
                    load: depth,
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: gpu_time::writes(time),
            ..Default::default()
        })
    }

    /// Draws what's batched into the EFB, after the pending clear: everything that reads the
    /// EFB (copies, readbacks) flushes first, so a clear with nothing drawn after it still
    /// happens, in a pass of its own.
    fn flush(&mut self) {
        let t = self.profile.is_some().then(std::time::Instant::now);
        self.flush_untimed();
        if let (Some(p), Some(t)) = (&mut self.profile, t) {
            p.flush_all += t.elapsed();
        }
    }

    fn flush_untimed(&mut self) {
        let clear = std::mem::take(&mut self.pending_clear);
        if let Some(mut d) = self.digest.take() {
            d.flush(clear, self);
            self.digest = Some(d);
        }
        if self.commands.is_empty() {
            if let Some(m) = &mut self.gpu_meshes {
                m.drop_batch();
            }
            if clear.color.is_some() || clear.depth.is_some() {
                let mut encoder = self.device.create_command_encoder(&Default::default());
                let time = self.pass_time(gpu_time::Stage::Scene);
                drop(self.efb_pass(&mut encoder, clear, &time));
                self.queue.submit(encoder);
            }
            return;
        }
        if let Some(p) = &mut self.profile {
            p.words += self.vertices.len() as u64;
            p.indices += self.indices.len() as u64;
            p.calls += self.commands.len() as u64;
        }
        let mut encoder = self.device.create_command_encoder(&Default::default());
        // With the fast renderer's meshes, the meshes' vertices transformed first (F3), and every
        // draw drawn from their buffers: the other draws' words and indices after the meshes'.
        let place = self.gpu_meshes.as_mut().map(|m| {
            m.flush(
                &self.device,
                &self.queue,
                &self.vertex_layout,
                &mut encoder,
                &mut self.vertices,
                &mut self.indices,
            )
        });
        let time = self.pass_time(gpu_time::Stage::Scene);
        let frame = self.frame;
        for c in &self.commands {
            if let Some(entry) = self.bind_groups.get_mut(&c.textures) {
                entry.1 = frame;
            }
        }
        let vbytes: &[u8] = bytemuck::cast_slice(&self.vertices);
        if place.is_none()
            && self
                .vertex_buffer
                .as_ref()
                .is_none_or(|(b, _)| b.size() < vbytes.len() as u64)
        {
            let made = std::time::Instant::now();
            let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("vertices"),
                size: (vbytes.len() as u64).max(16).next_power_of_two(),
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &self.vertex_layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: buffer.as_entire_binding(),
                }],
            });
            self.vertex_buffer = Some((buffer, group));
            made::add(made::What::Buffer, made);
        }
        if self
            .uniform_buffer
            .as_ref()
            .is_none_or(|(b, _)| b.size() < self.uniforms.len() as u64)
        {
            let made = std::time::Instant::now();
            let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("uniforms"),
                size: (self.uniforms.len().max(UNIFORM_STRIDE) as u64).next_power_of_two(),
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &self.uniform_layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &buffer,
                        offset: 0,
                        size: wgpu::BufferSize::new(std::mem::size_of::<Uniforms>() as u64),
                    }),
                }],
            });
            self.uniform_buffer = Some((buffer, group));
            made::add(made::What::Buffer, made);
        }
        let ibytes: &[u8] = bytemuck::cast_slice(&self.indices);
        if place.is_none()
            && self
                .index_buffer
                .as_ref()
                .is_none_or(|b| b.size() < ibytes.len() as u64)
        {
            let made = std::time::Instant::now();
            self.index_buffer = Some(self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("indices"),
                size: (ibytes.len() as u64).max(16).next_power_of_two(),
                usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
            made::add(made::What::Buffer, made);
        }
        // The vertex and index buffers, and where the draws' own words and indices are in them.
        let (vgroup, ibuf, (words_at, indices_at)) = match (&self.gpu_meshes, place) {
            (Some(m), Some(place)) => (
                m.out_group.as_ref().expect("the meshes' output"),
                m.indices.as_ref().expect("the indices"),
                place,
            ),
            _ => {
                let (vbuf, vgroup) = self.vertex_buffer.as_ref().unwrap();
                let ibuf = self.index_buffer.as_ref().unwrap();
                self.queue.write_buffer(vbuf, 0, vbytes);
                self.queue.write_buffer(ibuf, 0, ibytes);
                (vgroup, ibuf, (0, 0))
            }
        };
        let (ubuf, ugroup) = self.uniform_buffer.as_ref().unwrap();
        self.queue.write_bytes(ubuf, 0, &mut self.uniforms);
        self.tev.collect();
        ready(&self.commands, &mut self.tev);
        let mut changes = [0u64; 4];
        let (mut specialized_calls, mut uber_calls) = (0, 0);
        {
            let mut pass = self.efb_pass(&mut encoder, clear, &time);
            pass.set_bind_group(2, vgroup, &[]);
            pass.set_index_buffer(ibuf.slice(..), wgpu::IndexFormat::Uint32);
            // Each state set only when it changes.
            let mut last: Option<(PipelineKey, u32)> = None;
            let mut uniform = None;
            let mut textures = None;
            let mut scissor = None;
            for c in &self.commands {
                // The specialized shader where it's made, else the uber shader, which draws the
                // same (`ready` made one of them).
                let (tev, pipeline) = match self.tev.pipeline(c.pipeline, c.tev) {
                    Some(p) => {
                        specialized_calls += 1;
                        (c.tev, p)
                    }
                    None => {
                        if c.tev != tev::UBER {
                            uber_calls += 1;
                            made::count(made::What::UberDraw);
                        }
                        let p = self.tev.uber(c.pipeline).expect("a pipeline made");
                        (tev::UBER, p)
                    }
                };
                if last != Some((c.pipeline, tev)) {
                    pass.set_pipeline(pipeline);
                    last = Some((c.pipeline, tev));
                    changes[0] += 1;
                }
                if uniform != Some(c.uniform) {
                    pass.set_bind_group(0, ugroup, &[c.uniform]);
                    uniform = Some(c.uniform);
                    changes[1] += 1;
                }
                if textures != Some(c.textures) {
                    pass.set_bind_group(1, &self.bind_groups[&c.textures].0, &[]);
                    textures = Some(c.textures);
                    changes[2] += 1;
                }
                if scissor != Some(c.scissor) {
                    let [x, y, w, h] = c.scissor;
                    let s = self.scale;
                    let (left, right) = (self.px_x(x), self.px_x(x + w));
                    pass.set_scissor_rect(left, y * s, right - left, h * s);
                    scissor = Some(c.scissor);
                    changes[3] += 1;
                }
                // A mesh's indices name the transforms' output vertices; a draw's own, its words
                // after them.
                let (first, base) = if c.pipeline.vertices.mesh {
                    (c.first, 0)
                } else {
                    (c.first + indices_at, words_at as i32)
                };
                pass.draw_indexed(first..first + c.count, base, c.texgens..c.texgens + 1);
            }
        }
        self.tev.stats.specialized_calls += specialized_calls;
        self.tev.stats.uber_calls += uber_calls;
        if let Some(p) = &mut self.profile {
            for (n, c) in p.changes.iter_mut().zip(changes) {
                *n += c;
            }
            p.flushes += 1;
        }
        self.queue.submit(encoder);
        self.vertices.clear();
        self.indices.clear();
        self.uniforms.clear();
        self.uniform_offsets.clear();
        self.materials.new_flush();
        self.commands.clear();
    }

    /// The EFB pixel column where the console's column `x` starts.
    fn px_x(&self, x: u32) -> u32 {
        (u64::from(x) * u64::from(self.width) / u64::from(EFB_WIDTH)) as u32
    }

    /// The EFB's color, read back: RGBA rows of 640.
    fn read_efb(&mut self) -> Vec<u8> {
        let (width, height) = (self.width, EFB_HEIGHT * self.scale);
        // Rows padded to what a copy to a buffer needs (an EFB as wide as 73:60's 584 isn't).
        let row = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("efb readback"),
            size: u64::from(row * height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &self.efb,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        self.queue.submit(encoder);
        self.queue.drain();
        let slice = buffer.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        // A lost device reads zeros (`lost`).
        let data = match lost::wait(&self.device).then(|| slice.get_mapped_range()) {
            Some(Ok(d)) => {
                let data = d.to_vec();
                drop(d);
                buffer.unmap();
                data
            }
            _ => vec![0; (row * height) as usize],
        };
        if self.scale == 1 && self.width == EFB_WIDTH && row == width * 4 {
            return data;
        }
        // At the console's size: each pixel the scaled block's middle sample.
        let s = self.scale as usize;
        let (w, h) = (EFB_WIDTH as usize, EFB_HEIGHT as usize);
        let mut out = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let px = (self.px_x(x as u32) + self.px_x(x as u32 + 1)) as usize / 2;
                let at = (y * s + s / 2) * row as usize + px * 4;
                out[(y * w + x) * 4..][..4].copy_from_slice(&data[at..at + 4]);
            }
        }
        out
    }

    /// The EFB's depth, read back as encode.rs takes it for a depth copy: RGBA rows of 640, each
    /// pixel its 24-bit z as (z >> 16, z >> 8 & 0xFF, z & 0xFF, 255), from the scaled block's
    /// middle sample as `read_efb` takes color (the first sample of a multisampled EFB).
    fn read_efb_depth(&mut self) -> Vec<u8> {
        if self.depth_reader.is_none() {
            self.take_copies_ahead();
        }
        let reader = self.depth_reader.get_or_insert_with(|| {
            copy::DepthReader::new(&self.device, self.samples, self.cache.as_ref())
        });
        let texture = reader.read(
            &self.device,
            &self.queue,
            &self.depth_view,
            (self.scale, self.width),
        );
        self.read_texture(&texture, EFB_WIDTH, EFB_HEIGHT)
    }

    /// A texture a copy from the EFB is made into.
    fn copy_texture(&mut self, width: u32, height: u32) -> u32 {
        let made = std::time::Instant::now();
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("efb copy"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Uint,
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let id = self.insert_texture(texture, 1, 0);
        made::add(made::What::CopyTexture, made);
        id
    }

    /// Makes a copy from the EFB into a texture of its own, on the GPU: at the game's size,
    /// which reads back to memory as the encoder would write it, and at a render scale above
    /// 1 also at that scale, which draws sample (`copy::Copied::scaled`), as Dolphin's scaled
    /// EFB copies are.
    fn gpu_copy(&mut self, r: &copy::Request) {
        let address = r.footprint.address;
        let live = |id: u32| matches!(self.textures.get(id as usize), Some(Some(_)));
        let reuse = self.gpu_copies.get(&address).and_then(|c| {
            ((c.format, c.width, c.height) == (r.format, r.width, r.height) && live(c.id))
                .then_some((c.id, c.scaled.filter(|&(s, k)| k == self.scale && live(s))))
        });
        let (id, scaled) = match reuse {
            Some(ids) => ids,
            None => (self.copy_texture(r.width, r.height), None),
        };
        let scaled = match scaled {
            Some((s, _)) => Some(s),
            None if self.scale > 1 => {
                Some(self.copy_texture(r.width * self.scale, r.height * self.scale))
            }
            None => None,
        };
        self.gpu_copies.insert(
            address,
            copy::Copied {
                id,
                copy: self.copies_made,
                format: r.format,
                width: r.width,
                height: r.height,
                footprint: r.footprint,
                scaled: scaled.map(|s| (s, self.scale)),
            },
        );
        for (target, factor) in std::iter::once((id, 1)).chain(scaled.map(|s| (s, self.scale))) {
            let time = self.pass_time(gpu_time::Stage::EfbCopy);
            let entry = self.textures[target as usize]
                .as_mut()
                .expect("copy texture");
            entry.last_used = self.frame;
            self.copier.copy(
                &self.device,
                &self.queue,
                &entry.view,
                r,
                (self.scale, self.width),
                factor,
                time,
            );
        }
        // What earlier copies read back left in memory there is gone.
        let f = r.footprint;
        let (start, end) = f.span();
        self.materials.forget(start & PHYS_MASK, end & PHYS_MASK);
        let before = self.copies.len();
        for row in 0..f.rows {
            let at = (f.address + row * f.stride) & PHYS_MASK;
            let end = u64::from(at) + u64::from(f.row_bytes);
            self.copies
                .retain(|(a, b, _)| !(*a >= at && *a as u64 + b.len() as u64 <= end));
        }
        if self.copies.len() != before {
            self.hashes.clear();
        }
    }

    /// Reads a copy kept on the GPU back and hands its bytes, as the encoder would have
    /// written them, to the host ([`Renderer::copies_to_memory`]), keeping it on the GPU.
    fn write_back(&mut self, address: u32) {
        let Some(c) = self.gpu_copies.get(&address) else {
            return;
        };
        let Some(Some(entry)) = self.textures.get(c.id as usize) else {
            return;
        };
        let texels = self.read_texture(&entry._texture, c.width, c.height);
        self.written.extend(copy::encode_texels(c, &texels));
    }

    /// Reads a copy kept on the GPU back and keeps its bytes as the encoder would have written
    /// them to memory, for a texture that samples it in another format or size.
    fn materialize(&mut self, address: u32) {
        let Some(c) = self.gpu_copies.remove(&address) else {
            return;
        };
        // Its later copies go to memory too, rather than back and forth.
        self.on_cpu.insert(address);
        let (start, end) = c.footprint.span();
        self.materials.forget(start & PHYS_MASK, end & PHYS_MASK);
        let Some(Some(entry)) = self.textures.get(c.id as usize) else {
            return;
        };
        let texels = self.read_texture(&entry._texture, c.width, c.height);
        for (at, row) in copy::encode_texels(&c, &texels) {
            let end = u64::from(at) + row.len() as u64;
            self.copies
                .retain(|(a, b, _)| !(*a >= at && *a as u64 + b.len() as u64 <= end));
            self.copies.push((at, row, c.copy));
        }
        self.hashes.clear();
    }

    /// Forgets what's kept of memory in `start..end` by address, which holds other bytes from
    /// now on (`Sink::forget_memory`): the hashes of its ranges, and the copies there.
    pub(crate) fn forget_memory(&mut self, start: u32, end: u32) {
        let keep = |&(a, len): &(u32, u32)| !melee_gx::overlaps(a, len, start, end);
        self.stable_hashes.retain(|k, _| keep(k));
        self.held_hashes.retain(|k, _| keep(k));
        self.footprints.forget(start, end);
        self.forget(copy::Gone::all(start, end));
    }

    /// Forgets what the copy `gone` and copies before it left in its span, which the game has
    /// written over since. Later copies there stay: if the game writes over one of them, its own
    /// footprint shows it.
    pub(crate) fn forget(&mut self, gone: copy::Gone) {
        let (start, end) = (gone.start, gone.end);
        self.materials.forget(start & PHYS_MASK, end & PHYS_MASK);
        self.gpu_copies.retain(|&a, c| !gone.takes(a, c.copy));
        self.on_cpu.retain(|a| !(start..end).contains(a));
        let (start, end) = (start & PHYS_MASK, end & PHYS_MASK);
        self.copies.retain(|(a, b, copy)| {
            *copy > gone.copy || *a as usize + b.len() <= start as usize || *a >= end
        });
        self.hashes.clear();
    }

    /// An RGBA8 texture's pixels, read back.
    fn read_texture(&self, texture: &wgpu::Texture, width: u32, height: u32) -> Vec<u8> {
        let row = width * 4;
        let padded = row.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("frame readback"),
            size: u64::from(padded * height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded),
                    rows_per_image: Some(height),
                },
            },
            texture.size(),
        );
        self.queue.submit(encoder);
        self.queue.drain();
        let slice = buffer.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        // A lost device reads zeros (`lost`).
        let Some(Ok(data)) = lost::wait(&self.device).then(|| slice.get_mapped_range()) else {
            return vec![0; (row * height) as usize];
        };
        let mut rgba = Vec::with_capacity((row * height) as usize);
        for r in data.chunks(padded as usize) {
            rgba.extend_from_slice(&r[..row as usize]);
        }
        drop(data);
        buffer.unmap();
        rgba
    }

    /// The FIFO player's clear before a log's first frame: all of the EFB.
    pub fn clear_efb(&mut self, state: &State) {
        self.clear(state, [0, 0, EFB_WIDTH, EFB_HEIGHT]);
    }

    /// Makes the EFB `scale` times the console's tall and `width` wide for its 640, between
    /// frames, as [`Renderer::with_device_efb`] would make it: a resized window's. Only what
    /// the EFB's size decides is made again: the EFB, its depth and multisampled targets, and
    /// the bind groups of the copies that read it (to textures and to the XFB, whose frames
    /// are made at each copy's size). The copies made from the old EFB are dropped, as their
    /// texels are its pixels averaged, with what they wrote to memory and the bind groups
    /// naming them, so the next copies are made from the new EFB as a new renderer's would be.
    /// Textures, pipelines (the sample count stays), samplers and buffers are kept. Clear the
    /// new EFB ([`Renderer::clear_efb`]) before drawing to it.
    pub fn resize_efb(&mut self, scale: u32, width: u32) {
        let (scale, width) = (scale.clamp(1, 8), width.max(1));
        if (scale, width) == (self.scale, self.width) {
            return;
        }
        self.flush();
        let t = EfbTargets::new(&self.device, scale, width, self.samples);
        self.copier.set_efb(&self.device, &t.efb_view);
        if let Some(x) = &mut self.gpu_xfb {
            x.set_efb(&self.device, &t.efb_view);
        }
        (self.efb, self.efb_view, self.efb_msaa, self.depth_view) =
            (t.efb, t.efb_view, t.efb_msaa, t.depth_view);
        self.known = Known::new();
        (self.scale, self.width) = (scale, width);
        for (_, c) in self.gpu_copies.drain() {
            self.textures[c.id as usize] = None;
            if let Some((s, _)) = c.scaled {
                self.textures[s as usize] = None;
            }
        }
        let textures = &self.textures;
        self.texture_ids
            .retain(|_, id| textures[*id as usize].is_some());
        self.by_content
            .retain(|_, id| textures[*id as usize].is_some());
        self.bind_groups
            .retain(|ids, _| ids.iter().all(|&id| textures[id as usize].is_some()));
        self.copies.clear();
        self.on_cpu.clear();
        self.footprints = copy::Footprints::default();
        self.hashes.clear();
        self.materials.clear();
    }

    /// Drops textures unused for a while ([`to_evict`]).
    fn evict(&mut self) {
        let entries: Vec<(usize, u64, u64)> = self
            .textures
            .iter()
            .enumerate()
            .skip(1)
            .filter_map(|(i, e)| e.as_ref().map(|e| (i, e.last_used, e.decoded)))
            .collect();
        let gone = to_evict(&entries, self.frame, TEXTURE_BUDGET);
        for &slot in &gone {
            self.textures[slot] = None;
        }
        if !gone.is_empty() {
            let textures = &self.textures;
            self.gpu_copies.retain(|_, c| {
                textures[c.id as usize].is_some()
                    && c.scaled.is_none_or(|(s, _)| textures[s as usize].is_some())
            });
            self.texture_ids
                .retain(|_, id| textures[*id as usize].is_some());
            self.by_content
                .retain(|_, id| textures[*id as usize].is_some());
            self.bind_groups
                .retain(|ids, _| ids.iter().all(|&id| textures[id as usize].is_some()));
            self.materials_forget_dropped();
        }
        // Prune stale texture bind groups even while decoded textures stay under budget.
        let frame = self.frame;
        let before = self.bind_groups.len();
        if before > BIND_GROUP_CAP {
            self.bind_groups.retain(|_, &mut (_, used)| used >= frame);
        } else if frame.is_multiple_of(60) {
            self.bind_groups
                .retain(|_, &mut (_, used)| frame.saturating_sub(used) < BIND_GROUP_KEPT_FOR);
        }
        if self.bind_groups.len() != before {
            self.materials.forget_bind_groups();
        }
    }
}

/// Frames an unused texture bind group is kept before periodic pruning.
const BIND_GROUP_KEPT_FOR: u64 = 600;
/// Cap above which bind groups unused in the last frame are pruned immediately.
const BIND_GROUP_CAP: usize = 2048;

impl Drop for Renderer {
    fn drop(&mut self) {
        if let Some(slot) = self.render_slot.take() {
            self.queue.drain();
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
            let mut bytes = Vec::new();
            let count = u32::from(draw.count);
            vertex::fetch(&state.cp, draw.layout, count, draw.data, mem, &mut bytes);
            let fetched = Draw {
                data: &bytes,
                fetched: true,
                ..*draw
            };
            self.draw_timed(state, &fetched, mem);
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

/// Draws' vertices as the GPU takes them: their words (`GpuVertex::write`), and the order the
/// GPU draws them in, each the offset of a vertex's first word from its draw's first. A
/// transform thread builds a batch's draws into one, which the renderer appends to its buffers.
#[derive(Default)]
pub(crate) struct Built {
    words: Vec<u32>,
    indices: Vec<u32>,
    /// Each draw built, or none for one whose scissor leaves nothing to draw.
    pub(crate) draws: Vec<Option<BuiltDraw>>,
    /// The normals the draws before left, for each mesh drawn on the GPU.
    pub(crate) normals: Vec<vertex::NormalCache>,
}

impl Built {
    pub(crate) fn clear(&mut self) {
        self.words.clear();
        self.indices.clear();
        self.draws.clear();
        self.normals.clear();
    }
}

/// One draw in a [`Built`].
pub(crate) struct BuiltDraw {
    /// Its words and indices in the `Built`'s.
    words: std::ops::Range<usize>,
    indices: std::ops::Range<usize>,
    /// The vertices it was given, and their texture coordinates.
    vertices: u32,
    texgens: u32,
    /// What it met that the renderer doesn't draw (exactly), and how many times.
    note: Option<(&'static str, u64)>,
    /// Its first vertex and that vertex's screen position, for tracing.
    first: Option<(Output, [f32; 3])>,
}

/// What building draws keeps from draw to draw: the normals a draw without them takes, and
/// buffers.
#[derive(Default)]
pub(crate) struct Scratch {
    pub(crate) normals: vertex::NormalCache,
    pub(crate) inputs: Vec<vertex::Input>,
    outs: Vec<Output>,
    screens: Vec<[f32; 3]>,
    clips: Vec<[f32; 4]>,
    /// The runs of the mesh last built (`mesh::build`): whether each is triangles, and where its
    /// indices end in the `Built`'s.
    pub(crate) runs: Vec<(bool, usize)>,
}

/// Decodes a draw's vertices and, unless its scissor leaves nothing to draw, transforms them
/// and builds them into `built`: the GPU's words for each, and its triangles (lines and points
/// as quads), back faces culled. `scratch`'s normals carry over between draws, so every draw
/// builds in order, or decodes its normals (`vertex::skip`).
pub(crate) fn build(
    state: &State,
    draw: &Draw<'_>,
    scratch: &mut Scratch,
    built: &mut Built,
) -> Option<BuiltDraw> {
    let xf_index = [state.xf[xform::MATINDEX_A], state.xf[xform::MATINDEX_A + 1]];
    let s = scratch;
    let (vat, n) = (usize::from(draw.vat), usize::from(draw.count));
    let vp = Viewport::of(&state.xf);
    let (scissor, off) = Renderer::scissor(state, &vp);
    if scissor[2] == 0 || scissor[3] == 0 {
        // Decoded only for the normals it leaves.
        vertex::skip(
            &state.cp,
            xf_index,
            vat,
            draw.data,
            n,
            &mut s.normals,
            &mut s.inputs,
        );
        return None;
    }
    // Each vertex decoded as it's transformed.
    let decoder = vertex::Decoder::new(&state.cp, xf_index, vat);
    let mut at = 0;
    let mut v = vertex::Input::default();
    // Every vertex through the draw's transform setup, from zeroed outputs.
    let setup = xform::Setup::new(&state.xf, &state.bp);
    let tg = texgens(state);
    let words = 6 + 3 * tg as u32;
    let (w0, i0) = (built.words.len(), built.indices.len());
    let mut first = None;
    let mut note = None;
    if draw.primitive < 0xA8 {
        // A triangle primitive's vertices, written once for its triangles to name.
        s.clips.clear();
        built.words.reserve(n * words as usize);
        for _ in 0..n {
            decoder.vertex(draw.data, &mut at, &mut s.normals, &mut v);
            let mut o = Output::default();
            setup.transform(&v, &mut o);
            let screen = vp.screen(o.clip);
            Renderer::gpu_vertex(&o, screen, off, &vp).write(tg, &mut built.words);
            s.clips.push(o.clip);
            if first.is_none() {
                first = Some((o, screen));
            }
        }
        let cull = bits(state.bp[0x00], 14, 2);
        let clips = &s.clips;
        let indices = &mut built.indices;
        let mut tri = |a: usize, b: usize, c: usize| {
            let backface = xform::is_backface(&state.xf, clips[a], clips[b], clips[c]);
            let culled = if backface {
                cull == 2 || cull == 3
            } else {
                cull == 1 || cull == 3
            };
            if !culled {
                indices.extend([a, b, c].map(|i| words * i as u32));
            }
        };
        match draw.primitive {
            0x80 | 0x88 => {
                let mut i = 3;
                while i < n {
                    tri(i - 3, i - 2, i - 1);
                    tri(i - 3, i - 1, i);
                    i += 4;
                }
                if i == n {
                    tri(n - 3, n - 2, n - 1);
                }
            }
            0x90 => {
                let mut i = 2;
                while i < n {
                    tri(i - 2, i - 1, i);
                    i += 3;
                }
            }
            0x98 => {
                for i in 2..n {
                    if i % 2 == 0 {
                        tri(i - 2, i - 1, i);
                    } else {
                        tri(i - 2, i, i - 1);
                    }
                }
            }
            _ => {
                for i in 2..n {
                    tri(0, i - 1, i);
                }
            }
        }
    } else {
        s.outs.clear();
        s.screens.clear();
        for _ in 0..n {
            decoder.vertex(draw.data, &mut at, &mut s.normals, &mut v);
            let mut o = Output::default();
            setup.transform(&v, &mut o);
            s.screens.push(vp.screen(o.clip));
            s.outs.push(o);
        }
        if n > 0 {
            first = Some((s.outs[0], s.screens[0]));
        }
        let (outs, screens) = (&s.outs, &s.screens);
        if draw.primitive == 0xA8 || draw.primitive == 0xB0 {
            let pairs = if draw.primitive == 0xA8 {
                n / 2
            } else {
                n.saturating_sub(1)
            };
            for k in 0..pairs {
                let (a, b) = if draw.primitive == 0xA8 {
                    (2 * k, 2 * k + 1)
                } else {
                    (k, k + 1)
                };
                line(
                    state,
                    &vp,
                    off,
                    (&outs[a], screens[a]),
                    (&outs[b], screens[b]),
                    w0,
                    built,
                );
            }
            if bits(state.bp[0x22], 16, 3) != 0 && pairs > 0 {
                note = Some(("line texture offsets", pairs as u64));
            }
        } else {
            for i in 0..n {
                point(state, &vp, off, &outs[i], screens[i], w0, built);
            }
            if bits(state.bp[0x22], 19, 3) != 0 && n > 0 {
                note = Some(("point texture offsets", n as u64));
            }
        }
    }
    Some(BuiltDraw {
        words: w0..built.words.len(),
        indices: i0..built.indices.len(),
        vertices: n as u32,
        texgens: tg as u32,
        note,
        first,
    })
}

/// A line: a quad its width wide, its caps vertical or horizontal by its slope.
fn line(
    state: &State,
    vp: &Viewport,
    off: (f32, f32),
    (a, sa): (&Output, [f32; 3]),
    (b, sb): (&Output, [f32; 3]),
    start: usize,
    built: &mut Built,
) {
    let half = bits(state.bp[0x22], 0, 8) as f32 / 12.0;
    let (dx, dy) = (sb[0] - sa[0], sb[1] - sa[1]);
    let (px, py) = if dx.abs() > dy.abs() {
        (0.0, if dx > 0.0 { -1.0 } else { 1.0 })
    } else {
        (if dy > 0.0 { 1.0 } else { -1.0 }, 0.0)
    };
    let at = |o: &Output, s: [f32; 3], sign: f32| {
        Renderer::gpu_vertex(
            o,
            [s[0] + sign * px * half, s[1] + sign * py * half, s[2]],
            off,
            vp,
        )
    };
    let (a0, b0, b1, a1) = (
        at(a, sa, 1.0),
        at(b, sb, 1.0),
        at(b, sb, -1.0),
        at(a, sa, -1.0),
    );
    // Triangles (b1, b0, a0) and (a0, a1, b1).
    quad(
        [b1, b0, a0, a1],
        [0, 1, 2, 2, 3, 0],
        texgens(state),
        start,
        built,
    );
}

/// A point: a square its size wide.
fn point(
    state: &State,
    vp: &Viewport,
    off: (f32, f32),
    o: &Output,
    s: [f32; 3],
    start: usize,
    built: &mut Built,
) {
    let r = bits(state.bp[0x22], 8, 8) as f32 / 12.0;
    let at = |x: f32, y: f32| Renderer::gpu_vertex(o, [s[0] + x * r, s[1] + y * r, s[2]], off, vp);
    let (ll, lr, ur, ul) = (at(-1.0, -1.0), at(1.0, -1.0), at(1.0, 1.0), at(-1.0, 1.0));
    // Triangles (ll, ul, lr) and (ur, lr, ul).
    quad(
        [ll, ul, lr, ur],
        [0, 1, 2, 3, 2, 1],
        texgens(state),
        start,
        built,
    );
}

/// Four vertices with `texgens` texture coordinates, and two triangles naming them.
fn quad(vs: [GpuVertex; 4], order: [u32; 6], texgens: usize, start: usize, built: &mut Built) {
    let words = (6 + 3 * texgens) as u32;
    let base = (built.words.len() - start) as u32;
    for v in &vs {
        v.write(texgens, &mut built.words);
    }
    built.indices.extend(order.map(|i| base + words * i));
}

impl Renderer {
    /// Draws a draw [`build`] built into `built`, or nothing for one whose scissor leaves
    /// nothing (`None`).
    pub(crate) fn draw_built(
        &mut self,
        state: &State,
        primitive: u8,
        built: &Built,
        d: Option<&BuiltDraw>,
        mem: &dyn Memory,
    ) {
        let t = self.profile.is_some().then(std::time::Instant::now);
        self.draws_this_frame += 1;
        if let Some(d) = d {
            self.draw_outs(state, primitive, built, d, mem);
        }
        if let (Some(p), Some(t)) = (&mut self.profile, t) {
            p.draw += t.elapsed();
        }
    }

    fn draw_timed(&mut self, state: &State, draw: &Draw<'_>, mem: &dyn Memory) {
        self.draws_this_frame += 1;
        if self.draw_limit.is_some_and(|n| self.draws_this_frame > n) {
            return;
        }
        // The draw's vertices, decoded, transformed and built, in buffers kept from draw to draw.
        let t = self.profile.is_some().then(std::time::Instant::now);
        let mut built = std::mem::take(&mut self.built);
        built.clear();
        let d = build(state, draw, &mut self.scratch, &mut built);
        if let (Some(p), Some(t)) = (&mut self.profile, t) {
            p.xform += t.elapsed();
        }
        if let Some(d) = &d {
            self.draw_outs(state, draw.primitive, &built, d, mem);
        }
        self.built = built;
    }

    /// Draws a mesh (the fast renderer's display list, decoded once) with the state as it
    /// stands, as the list's draws would be drawn: its vertices transformed on the GPU
    /// ([`Renderer::gpu_transforms`]), or here as the exact renderer's are (F2).
    /// While the transforms aren't made, its vertices built here ([`Renderer::cpu_frame`]).
    pub fn draw_mesh(&mut self, state: &State, mesh: &Arc<mesh::Mesh>, mem: &dyn Memory) {
        if self.gpu_transforms {
            let normals = self.scratch.normals;
            mesh.leave_normals(&mut self.scratch.normals);
            self.draw_gpu_mesh(state, mesh, &normals, mem);
            return;
        }
        let t = self.profile.is_some().then(std::time::Instant::now);
        self.draws_this_frame += 1;
        let mut built = std::mem::take(&mut self.built);
        built.clear();
        let d = mesh::build(state, mesh, &mut self.scratch, &mut built);
        if let (Some(p), Some(t)) = (&mut self.profile, t) {
            p.xform += t.elapsed();
        }
        if let Some(d) = &d {
            self.draw_outs(state, 0x90, &built, d, mem);
        }
        self.built = built;
    }

    fn gpu_meshes(&mut self) -> &mut gpu_mesh::GpuMeshes {
        self.take_made_ahead();
        let (device, checks) = (&self.device, self.checks);
        self.gpu_meshes
            .get_or_insert_with(|| gpu_mesh::GpuMeshes::new(device, checks, self.cache.as_ref()))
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
            let (device, cache, samples) = (self.device.clone(), self.cache.clone(), self.samples);
            self.making_xfb.0 = std::thread::Builder::new()
                .name("the copies' pipelines".to_owned())
                .spawn(move || {
                    let start = std::time::Instant::now();
                    let xfb = xfb::Pipelines::new(&device, cache.as_ref());
                    let made = start.elapsed();
                    let depth = copy::DepthReader::new(&device, samples, cache.as_ref());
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
        let (device, checks, cache) = (self.device.clone(), self.checks, self.cache.clone());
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
                let made = gpu_mesh::GpuMeshes::new(&device, checks, cache.as_ref());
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

    /// Holds the lists' pipelines back (those [`Renderer::warm`] and the like asked for) until
    /// what it returns is dropped; the draws' are made meanwhile ([`ListsHeld`]).
    pub fn hold_lists(&mut self) -> ListsHeld {
        self.tev.hold_lists()
    }

    /// [`Renderer::hold_lists`], the lists' first `n` specialized pipelines made meanwhile all
    /// the same, the transforms' hold or not: a power-on's first frames' (the lists are in the
    /// order first asked for, the shipped list in a first run's), made during its boot.
    pub fn hold_lists_after(&mut self, n: usize) -> ListsHeld {
        self.tev.hold_lists_after(n)
    }

    /// Whether the lists' pipelines are held back ([`Renderer::hold_lists`], [`Renderer::make_ahead`]).
    pub fn lists_held(&self) -> bool {
        self.tev.lists_held()
    }

    /// Takes what the shader threads have finished so far without waiting for the rest (tests).
    #[doc(hidden)]
    pub fn collect_specialized(&mut self) {
        self.tev.collect();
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
    fn take_copies_ahead(&mut self) {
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
        self.xfb_ahead
            .take()
            .unwrap_or_else(|| xfb::Pipelines::new(&self.device, self.cache.as_ref()))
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
    fn cpu_frame(&mut self) -> bool {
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
    fn take_made_ahead(&mut self) {
        if let Some(h) = self.making.0.take() {
            let start = std::time::Instant::now();
            if let Ok(m) = h.join() {
                self.gpu_meshes.get_or_insert(m);
            }
            made::add(made::What::Setup, start);
        }
    }

    /// Draws a mesh with its vertices transformed on the GPU (docs/fast-renderer.md, F3): the
    /// draw's record and XF state go to the transforms, and its runs are drawn from the mesh's
    /// indices kept on the GPU, triangles culled by the GPU as GX culls them. `normals` are
    /// those the draws before left.
    pub(crate) fn draw_gpu_mesh(
        &mut self,
        state: &State,
        mesh: &Arc<mesh::Mesh>,
        normals: &vertex::NormalCache,
        mem: &dyn Memory,
    ) {
        if self.cpu_frame() {
            self.draw_mesh_on_cpu(state, mesh, normals, mem);
            return;
        }
        let t = self.profile.is_some().then(std::time::Instant::now);
        self.draws_this_frame += 1;
        if self.draw_limit.is_some_and(|n| self.draws_this_frame > n) {
            return;
        }
        let vp = Viewport::of(&state.xf);
        let (scissor, off) = Self::scissor(state, &vp);
        if scissor[2] == 0 || scissor[3] == 0 || mesh.is_empty() {
            return;
        }
        let cull = gpu_mesh::cull_mode(state);
        let triangles_only = mesh.runs.iter().all(|r| r.0 == mesh::Kind::Triangles);
        if cull == 3 && triangles_only {
            return;
        }
        if let Some((what, n)) = mesh.note(state) {
            *self.unsupported.entry(what).or_default() += n;
        }
        if let Some(p) = &mut self.profile {
            p.vertices += u64::from(mesh.stream_vertices);
            p.texgens += texgens(state) as u64 * u64::from(mesh.stream_vertices);
        }
        // Draw calls queued so far go to the GPU while more come, a pass at a time.
        if self.flush_at.is_some_and(|n| self.commands.len() >= n) {
            self.flush();
        }
        let tg = texgens(state) as u32;
        let frame = self.frame;
        let mut runs = std::mem::take(&mut self.mesh_runs);
        self.take_made_ahead();
        let (device, checks) = (&self.device, self.checks);
        let meshes = self.gpu_meshes.get_or_insert_with(|| {
            let start = std::time::Instant::now();
            let m = gpu_mesh::GpuMeshes::new(device, checks, self.cache.as_ref());
            made::add(made::What::Setup, start);
            m
        });
        meshes.draw(
            device,
            &self.queue,
            state,
            mesh,
            normals,
            off,
            tg,
            frame,
            cull != 3,
            &mut runs,
        );
        if let (Some(p), Some(t)) = (&mut self.profile, t) {
            p.xform += t.elapsed();
        }
        // GX's front faces are the GPU's counter-clockwise ones, mirrored with the viewport's
        // width (the height's sign flips both: `xform::is_backface`).
        let front_cw = vp.wd < 0.0;
        let mut geometry = std::mem::take(&mut self.mesh_geometry);
        geometry.clear();
        geometry.extend(runs.iter().map(|(kind, r)| Geometry {
            first: r.start,
            count: r.end - r.start,
            vertices: Vertices {
                mesh: true,
                // Lines' and points' quads aren't culled.
                cull: if *kind == mesh::Kind::Triangles {
                    cull as u8
                } else {
                    0
                },
                front_cw,
            },
        }));
        self.mesh_runs = runs;
        self.push_state(state, tg, scissor, &geometry, mem);
        self.mesh_geometry = geometry;
    }

    /// [`Renderer::draw_gpu_mesh`] in a frame whose transforms aren't made
    /// ([`Renderer::cpu_frame`]): the mesh's vertices built here as the exact renderer builds
    /// them (`mesh::build`, from the normals the draws before left), drawn as the fast renderer
    /// draws a list's own vertices, each run with the pipeline the transforms' draw of it would
    /// ask for (the GPU culling the triangles the CPU kept as it would have), so a first frame
    /// drawn here finds the lists' pipelines made rather than ask for others.
    fn draw_mesh_on_cpu(
        &mut self,
        state: &State,
        mesh: &Arc<mesh::Mesh>,
        normals: &vertex::NormalCache,
        mem: &dyn Memory,
    ) {
        let t = self.profile.is_some().then(std::time::Instant::now);
        self.draws_this_frame += 1;
        self.scratch.normals = *normals;
        if self.draw_limit.is_some_and(|n| self.draws_this_frame > n) {
            mesh.leave_normals(&mut self.scratch.normals);
            return;
        }
        let vp = Viewport::of(&state.xf);
        let (scissor, _) = Self::scissor(state, &vp);
        let cull = gpu_mesh::cull_mode(state);
        let triangles_only = mesh.runs.iter().all(|r| r.0 == mesh::Kind::Triangles);
        if scissor[2] == 0 || scissor[3] == 0 || mesh.is_empty() || cull == 3 && triangles_only {
            mesh.leave_normals(&mut self.scratch.normals);
            return;
        }
        if let Some((what, n)) = mesh.note(state) {
            *self.unsupported.entry(what).or_default() += n;
        }
        if self.flush_at.is_some_and(|n| self.commands.len() >= n) {
            self.flush();
        }
        let mut built = std::mem::take(&mut self.built);
        built.clear();
        let d = mesh::build(state, mesh, &mut self.scratch, &mut built);
        if let (Some(p), Some(t)) = (&mut self.profile, t) {
            p.xform += t.elapsed();
        }
        let Some(d) = d else {
            self.built = built;
            return;
        };
        let tg = d.texgens;
        let stride = 6 + 3 * tg;
        let at = self.vertices.len().next_multiple_of(stride as usize);
        self.vertices.resize(at, 0);
        self.vertices
            .extend_from_slice(&built.words[d.words.clone()]);
        let base = at as u32;
        let mut geometry = std::mem::take(&mut self.mesh_geometry);
        geometry.clear();
        let mut from = d.indices.start;
        for &(_, end) in &self.scratch.runs {
            let first = self.indices.len() as u32;
            self.indices.extend(
                built.indices[from..end]
                    .iter()
                    .map(|&i| (base + i) / stride),
            );
            let count = (end - from) as u32;
            from = end;
            if count == 0 {
                continue;
            }
            geometry.push(Geometry {
                first,
                count,
                // `mesh::build` already culled back faces on the CPU; don't double-cull on the GPU.
                vertices: Vertices {
                    mesh: true,
                    cull: 0,
                    front_cw: false,
                },
            });
        }
        self.built = built;
        if !geometry.is_empty() {
            self.push_state(state, tg, scissor, &geometry, mem);
        }
        self.mesh_geometry = geometry;
    }

    /// The mesh's vertices' clip-space positions as the transforms on the GPU make them, drawn
    /// with the state as it stands and the normals the draws before left: for the comparison
    /// harness's geometry, read back from the GPU at once.
    pub fn mesh_clips(&mut self, state: &State, mesh: &Arc<mesh::Mesh>) -> Vec<[f32; 4]> {
        let (frame, normals) = (self.frame, self.scratch.normals);
        self.take_made_ahead();
        let (device, checks) = (&self.device, self.checks);
        self.gpu_meshes
            .get_or_insert_with(|| gpu_mesh::GpuMeshes::new(device, checks, self.cache.as_ref()))
            .clips(device, &self.queue, state, mesh, &normals, frame)
    }

    /// The rest of a draw, from its built vertices.
    fn draw_outs(
        &mut self,
        state: &State,
        primitive: u8,
        built: &Built,
        d: &BuiltDraw,
        mem: &dyn Memory,
    ) {
        let vp = Viewport::of(&state.xf);
        let (scissor, _) = Self::scissor(state, &vp);
        let tg = d.texgens as usize;
        if let Some(p) = &mut self.profile {
            p.vertices += u64::from(d.vertices);
            p.texgens += tg as u64 * u64::from(d.vertices);
        }
        if let Some((what, n)) = d.note {
            *self.unsupported.entry(what).or_default() += n;
        }
        // Draw calls queued so far go to the GPU while more come, a pass at a time.
        if self.flush_at.is_some_and(|n| self.commands.len() >= n) {
            self.flush();
        }
        let first = self.indices.len() as u32;
        let count = d.indices.len() as u32;
        if self.trace
            && self.frame == 0
            && let Some((o, s)) = &d.first
        {
            trace_draw(state, primitive, d.vertices, count, scissor, o, *s, mem);
        }
        if count == 0 {
            return;
        }
        let geometry = if self.gpu_transforms {
            // The fast renderer's: its indices name its vertices and are copied into the
            // flush's run with the meshes' (F3), so draws with the same state, a mesh's or
            // not, are drawn as one, the GPU culling triangles as for the meshes. In a frame
            // whose transforms aren't made, the flush's own run ([`Renderer::cpu_frame`]).
            let stride = 6 + 3 * tg as u32;
            let at = self.vertices.len().next_multiple_of(stride as usize);
            self.vertices.resize(at, 0);
            self.vertices
                .extend_from_slice(&built.words[d.words.clone()]);
            let base = at as u32;
            self.indices.extend(
                built.indices[d.indices.clone()]
                    .iter()
                    .map(|&i| (base + i) / stride),
            );
            let run = if self.cpu_frame() {
                first..first + count
            } else {
                self.gpu_meshes().draw_cpu(first..first + count, stride)
            };
            // `build` already culled back faces on the CPU; leave GPU culling off so Exact and
            // Fast agree even on eye-plane or snapped sliver triangles.
            Geometry {
                first: run.start,
                count,
                vertices: Vertices {
                    mesh: true,
                    cull: 0,
                    front_cw: false,
                },
            }
        } else {
            let base = self.vertices.len() as u32;
            self.vertices
                .extend_from_slice(&built.words[d.words.clone()]);
            self.indices
                .extend(built.indices[d.indices.clone()].iter().map(|&i| base + i));
            Geometry {
                first,
                count,
                vertices: Vertices::default(),
            }
        };
        self.push_state(state, tg as u32, scissor, &[geometry], mem);
    }

    /// Queues a draw's calls with its state: from its material's record (F4), or built from
    /// the registers (`push_draw`; also for the debugging modes that change every draw's).
    fn push_state(
        &mut self,
        state: &State,
        tg: u32,
        scissor: [u32; 4],
        geometry: &[Geometry],
        mem: &dyn Memory,
    ) {
        let t = self.profile.is_some().then(std::time::Instant::now);
        if self.material_records && !self.silhouettes && !self.opaque {
            self.push_material_draw(state, tg, scissor, geometry, mem);
        } else {
            self.push_draw(state, tg, scissor, geometry, mem);
        }
        if let (Some(p), Some(t)) = (&mut self.profile, t) {
            p.state += t.elapsed();
        }
    }

    /// Queues a draw's calls, one for each of its `geometry`'s, with its textures, uniforms and
    /// pipelines.
    fn push_draw(
        &mut self,
        state: &State,
        tg: u32,
        scissor: [u32; 4],
        geometry: &[Geometry],
        mem: &dyn Memory,
    ) {
        let mut ids = [0u32; 8];
        let mut levels = [1u32; 8];
        if bits(state.bp[0x00], 16, 3) != 0 {
            self.note("indirect texturing");
        }
        for map in texture_maps(state) {
            if ids[map] == 0 {
                let (id, l) = self.texture(state, map, mem);
                ids[map] = id;
                levels[map] = l;
            }
        }
        self.bind_group(ids);

        let mut key = Self::pipeline_key(state);
        key.early_z = self.early_z() && Self::depth_follows_raster(state);
        if self.opaque {
            key.blend = None;
        }
        let call = |key: PipelineKey, tev: u32, uniform: u32, g: &Geometry| Command {
            pipeline: PipelineKey {
                vertices: g.vertices,
                ..key
            },
            tev,
            texgens: tg,
            uniform,
            textures: ids,
            first: g.first,
            count: g.count,
            scissor,
        };
        if self.silhouettes {
            key = PipelineKey {
                blend: Some((1, 1, false)),
                const_alpha: false,
                write_color: true,
                write_alpha: true,
                depth_compare: None,
                depth_write: false,
                early_z: false,
                vertices: Vertices::default(),
            };
            let u = Self::uniforms_of(state, levels, [3, 0, 0, 0]);
            let uniform = self.push_uniforms(&u);
            for g in geometry {
                let c = call(key, tev::UBER, uniform, g);
                self.tev.uber_now(c.pipeline);
                self.push_command(c);
            }
            return;
        }
        let blend = state.bp[0x41];
        if bits(blend, 0, 1) == 0 && bits(blend, 1, 1) != 0 && bits(blend, 12, 4) != 3 {
            self.note("logic op");
        }
        if bits(state.bp[0x43], 0, 3) > 1 {
            self.note("EFB format other than RGB8 and RGBA6");
        }
        // A z test before texturing still updates depth where the alpha test then fails: a
        // depth pass, then color where depth now matches.
        let early = bits(state.bp[0x43], 6, 1) != 0;
        let at = state.bp[0xF3];
        let alpha_can_fail = match self.alpha_test {
            Some((last, fails)) if last == at => fails,
            _ => {
                let fails = !(0..=255).all(|a| alpha_passes(at, a));
                self.alpha_test = Some((at, fails));
                fails
            }
        };
        if early && key.depth_write && alpha_can_fail {
            let depth_key = PipelineKey {
                blend: None,
                write_color: false,
                write_alpha: false,
                ..key
            };
            let color_key = PipelineKey {
                depth_compare: Some(2),
                depth_write: false,
                ..key
            };
            let u = Self::uniforms_of(state, levels, [MODE_DEPTH_ONLY, 0, 0, 0]);
            let depth_uniform = self.push_uniforms(&u);
            let u = Self::uniforms_of(state, levels, [MODE_DRAW, 0, 0, 0]);
            let color_uniform = self.push_uniforms(&u);
            for g in geometry {
                let c = call(depth_key, 0, depth_uniform, g);
                self.pipeline(c.pipeline);
                let tev = self.specialized(state, c.pipeline, MODE_DEPTH_ONLY);
                self.push_command(Command { tev, ..c });
                let c = call(color_key, 0, color_uniform, g);
                self.pipeline(c.pipeline);
                let tev = self.specialized(state, c.pipeline, MODE_DRAW);
                self.push_command(Command { tev, ..c });
            }
        } else {
            let u = Self::uniforms_of(state, levels, [MODE_DRAW, 0, 0, 0]);
            let uniform = self.push_uniforms(&u);
            for g in geometry {
                let c = call(key, 0, uniform, g);
                self.pipeline(c.pipeline);
                let tev = self.specialized(state, c.pipeline, MODE_DRAW);
                self.push_command(Command { tev, ..c });
            }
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
        self.flush();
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
            let (frame, t2) = if self.xfb_on_gpu {
                self.make_xfb();
                let xfb_times = [
                    self.pass_time(gpu_time::Stage::Xfb),
                    self.pass_time(gpu_time::Stage::Xfb),
                ];
                let gpu = self.gpu_xfb.as_mut().expect("the XFB copy");
                let (texture, width, height) = gpu.copy(
                    &self.device,
                    &self.queue,
                    state,
                    value,
                    rect,
                    (self.scale, self.width),
                    xfb_times,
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
            && !self.on_cpu.contains(&request.footprint.address)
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
                    let end = e.address + e.rows.len() as u32 * e.stride;
                    self.materials
                        .forget(e.address & PHYS_MASK, end & PHYS_MASK);
                    self.gpu_copies
                        .retain(|&a, _| !(e.address..end).contains(&a));
                    for (i, row) in e.rows.into_iter().enumerate() {
                        let at = (e.address + i as u32 * e.stride) & PHYS_MASK;
                        let end = at as u64 + row.len() as u64;
                        self.copies.retain(|(a, b, _)| {
                            !(*a as u64 >= at as u64 && *a as u64 + b.len() as u64 <= end)
                        });
                        self.written.push((at, row.clone()));
                        self.copies.push((at, row, self.copies_made));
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

fn alpha_passes(at: u32, a: u32) -> bool {
    let cmp = |r: u32, f: u32| match f {
        0 => false,
        1 => a < r,
        2 => a == r,
        3 => a <= r,
        4 => a > r,
        5 => a != r,
        6 => a >= r,
        _ => true,
    };
    let c0 = cmp(bits(at, 0, 8), bits(at, 16, 3));
    let c1 = cmp(bits(at, 8, 8), bits(at, 19, 3));
    match bits(at, 22, 2) {
        0 => c0 && c1,
        1 => c0 || c1,
        2 => c0 != c1,
        _ => c0 == c1,
    }
}

impl Renderer {
    /// Vertices drawn in the order given, with `texgens` texture coordinates.
    fn push_in_order(&mut self, vs: &[GpuVertex], texgens: usize) {
        for v in vs {
            self.indices.push(self.vertices.len() as u32);
            v.write(texgens, &mut self.vertices);
        }
    }
}

/// Prints a draw and the state it's drawn with, for debugging (`trace`).
#[allow(clippy::too_many_arguments)]
fn trace_draw(
    state: &State,
    primitive: u8,
    vertices: u32,
    emitted: u32,
    scissor: [u32; 4],
    first: &Output,
    screen: [f32; 3],
    mem: &dyn Memory,
) {
    let bp = &state.bp;
    let stages = bits(bp[0], 10, 4) as usize + 1;
    eprintln!(
        "draw {:02X} vertices {} emitted {emitted} scissor {scissor:?} clip {:?} screen {screen:?} color {:?}",
        primitive, vertices, first.clip, first.color
    );
    eprintln!(
        "  genmode {:06x} zmode {:06x} blend {:06x} pe {:06x} alpha {:06x} ztex {:06x} {:06x} fog {:06x?}",
        bp[0x00],
        bp[0x40],
        bp[0x41],
        bp[0x43],
        bp[0xF3],
        bp[0xF4],
        bp[0xF5],
        &bp[0xEE..0xF3]
    );
    eprintln!(
        "  env {:06x?} orders {:06x?} ksel {:06x?} ind {:06x?}",
        &bp[0xC0..0xC0 + 2 * stages],
        &bp[0x28..0x28 + stages.div_ceil(2)],
        &bp[0xF6..0xFE],
        &bp[0x10..0x10 + stages]
    );
    eprintln!(
        "  colors {:06x?} {:06x?} konsts {:06x?} {:06x?}",
        state.color_ra, state.color_bg, state.konst_ra, state.konst_bg
    );
    let img = Image::of(bp, 0);
    let mut head = [0u8; 16];
    mem.read(img.address, &mut head);
    eprintln!(
        "  map 0: format {} {}x{} levels {} at {:08x} {:02x?}, tex 0 {:?}",
        img.format, img.width, img.height, img.levels, img.address, head, first.tex[0]
    );
}
