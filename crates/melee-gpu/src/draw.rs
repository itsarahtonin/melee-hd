// SPDX-License-Identifier: GPL-3.0-or-later

//! Exact CPU vertex building (`build`, `line`, `point`), command batching, draw dispatch, and
//! render-pass flushing for [`Renderer`].

use std::sync::Arc;

use melee_gx::texture::Image;
use melee_gx::xform::{self, Output, Viewport};
use melee_gx::{Draw, Memory, State, vertex};

use crate::pipeline::{
    DrawPlan, PipelineKey, UNIFORM_STRIDE, Uniforms, Vertices, ready, tev_stages, texture_maps,
};
use crate::{
    EFB_HEIGHT, EFB_WIDTH, Renderer, bits, gpu_mesh, gpu_time, hash_bytes, made, mesh, tev,
};

/// A vertex as the GPU gets it: its position, its colors (RGBA) and its first `texgens`
/// texture coordinates, written as words to the vertex buffer (gx.wgsl's `vdata`).
#[derive(Clone, Copy)]
pub(crate) struct GpuVertex {
    pub(crate) pos: [f32; 4],
    pub(crate) c0: [u8; 4],
    pub(crate) c1: [u8; 4],
    pub(crate) tex: [[f32; 3]; 8],
}

impl GpuVertex {
    pub(crate) fn zeroed() -> GpuVertex {
        GpuVertex {
            pos: [0.0; 4],
            c0: [0; 4],
            c1: [0; 4],
            tex: [[0.0; 3]; 8],
        }
    }

    /// Its words, with `texgens` texture coordinates.
    pub(crate) fn write(&self, texgens: usize, out: &mut Vec<u32>) {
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

/// What a draw call draws: its indices, from the frame's vertices or a mesh's.
#[derive(Clone, Copy)]
pub(crate) struct Geometry {
    pub(crate) first: u32,
    pub(crate) count: u32,
    pub(crate) vertices: Vertices,
}

#[derive(Clone, Copy)]
pub(crate) struct Command {
    pub(crate) pipeline: PipelineKey,
    /// The draw's specialized shader (`tev::Specializer`), or `tev::UBER`.
    pub(crate) tev: u32,
    pub(crate) uniform: u32,
    pub(crate) textures: [u32; 8],
    /// The vertices' texture coordinates (the draw call's instance).
    pub(crate) texgens: u32,
    /// Its indices: in the frame's (`Renderer::indices`), or for a mesh's vertices
    /// (`pipeline.vertices.mesh`) in the flush's mesh indices, which name the transforms'
    /// output vertices.
    pub(crate) first: u32,
    pub(crate) count: u32,
    pub(crate) scissor: [u32; 4],
}

/// Rounds `req` up to the next power of two without crossing `limit` when `req <= limit`.
fn capped_pow2(req: u64, limit: u64) -> u64 {
    let rounded = req.next_power_of_two();
    if req <= limit && rounded > limit {
        limit
    } else {
        rounded
    }
}

/// The texture coordinates the transform unit generates for a draw.
pub(crate) fn texgens(state: &State) -> usize {
    (state.xf[xform::NUM_TEXGENS] & 0xF).min(8) as usize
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
pub(crate) fn snap(v: f32) -> f32 {
    (iround(16.0 * v) - 1.0) / 16.0
}

/// Draws' vertices as the GPU takes them: their words (`GpuVertex::write`), and the order the
/// GPU draws them in, each the offset of a vertex's first word from its draw's first. A
/// transform thread builds a batch's draws into one, which the renderer appends to its buffers.
#[derive(Default)]
pub(crate) struct Built {
    pub(crate) words: Vec<u32>,
    pub(crate) indices: Vec<u32>,
    /// Per-primitive ending offsets into `indices` for meshes that merged adjacent primitives,
    /// sliced by [`BuiltDraw::run_ends`].
    pub(crate) run_ends: Vec<usize>,
    /// Each draw built, or none for one whose scissor leaves nothing to draw.
    pub(crate) draws: Vec<Option<BuiltDraw>>,
    /// The normals the draws before left, for each mesh drawn on the GPU.
    pub(crate) normals: Vec<vertex::NormalCache>,
}

impl Built {
    pub(crate) fn clear(&mut self) {
        self.words.clear();
        self.indices.clear();
        self.run_ends.clear();
        self.draws.clear();
        self.normals.clear();
    }
}

/// One draw in a [`Built`].
pub(crate) struct BuiltDraw {
    /// Its words and indices in the `Built`'s.
    pub(crate) words: std::ops::Range<usize>,
    pub(crate) indices: std::ops::Range<usize>,
    /// Per-primitive ending offsets in `Built::run_ends` (empty unless a mesh merged primitives).
    pub(crate) run_ends: std::ops::Range<usize>,
    /// The vertices it was given, and their texture coordinates.
    pub(crate) vertices: u32,
    pub(crate) texgens: u32,
    /// What it met that the renderer doesn't draw (exactly), and how many times.
    pub(crate) note: Option<(&'static str, u64)>,
    /// Its first vertex and that vertex's screen position, for tracing.
    pub(crate) first: Option<(Output, [f32; 3])>,
}

/// What building draws keeps from draw to draw: the normals a draw without them takes, and
/// buffers.
#[derive(Default)]
pub(crate) struct Scratch {
    pub(crate) normals: vertex::NormalCache,
    pub(crate) inputs: Vec<vertex::Input>,
    pub(crate) outs: Vec<Output>,
    pub(crate) screens: Vec<[f32; 3]>,
    pub(crate) clips: Vec<[f32; 4]>,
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
        let cull = gpu_mesh::cull_mode(state);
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
        run_ends: 0..0,
        vertices: n as u32,
        texgens: tg as u32,
        note,
        first,
    })
}

/// A line: a quad its width wide, its caps vertical or horizontal by its slope.
pub(crate) fn line(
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
    let stages = tev_stages(bp);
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

impl Renderer {
    /// Queues a draw call; one that follows the last with the same state and the vertices
    /// right after its own joins it, as one call draws the same.
    pub(crate) fn push_command(&mut self, c: Command) {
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

    pub(crate) fn push_uniforms(&mut self, u: &Uniforms) -> u32 {
        let mut u = *u;
        u.set_render_params(self.scale, self.width, self.anisotropy().word());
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

    /// Flushes queued draws if appending `add_vwords`, `add_indices`, and up to
    /// `add_uniform_slots` would exceed the device's storage-binding or buffer-size limits.
    pub(crate) fn ensure_batch_fits(
        &mut self,
        add_vwords: usize,
        add_indices: usize,
        add_uniform_slots: usize,
    ) {
        if self.commands.is_empty() {
            return;
        }
        let next_vbytes = (self.vertices.len().saturating_add(add_vwords) as u64).saturating_mul(4);
        let next_ibytes = (self.indices.len().saturating_add(add_indices) as u64).saturating_mul(4);
        let next_ubytes = self
            .uniforms
            .len()
            .saturating_add(add_uniform_slots.saturating_mul(UNIFORM_STRIDE))
            as u64;
        if next_vbytes > self.max_storage_buffer_binding_size
            || next_ibytes > self.max_buffer_size
            || next_ubytes > self.max_buffer_size
        {
            self.flush_unresolved();
        }
    }

    pub(crate) fn uniforms_need_flush(&self, added_slots: usize) -> bool {
        let next = self
            .uniforms
            .len()
            .saturating_add(added_slots.saturating_mul(UNIFORM_STRIDE)) as u64;
        next > self.max_buffer_size
    }

    /// Vertices drawn in the order given, with `texgens` texture coordinates.
    pub(crate) fn push_in_order(&mut self, vs: &[GpuVertex], texgens: usize) {
        for v in vs {
            self.indices.push(self.vertices.len() as u32);
            v.write(texgens, &mut self.vertices);
        }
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
    pub(crate) fn gpu_vertex(
        o: &Output,
        screen: [f32; 3],
        off: (f32, f32),
        vp: &Viewport,
    ) -> GpuVertex {
        GpuVertex {
            pos: Self::gpu_position(o.clip, screen, off, vp),
            c0: o.color[0],
            c1: o.color[1],
            tex: o.tex,
        }
    }

    /// [`Renderer::gpu_vertex`]'s position.
    pub(crate) fn gpu_position(
        clip: [f32; 4],
        screen: [f32; 3],
        off: (f32, f32),
        vp: &Viewport,
    ) -> [f32; 4] {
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
        // Reversed-Z (`-clip.z / w` in [0, 1], near = 1, far = 0) avoids the f32 cancellation
        // `clip.z + w` suffers at far distances (e.g. Dream Land 64 Star KO camera, w > 512).
        [x, y, -clip[2], w]
    }

    /// Draws what's batched into the EFB, after the pending clear, resolving the multisampled EFB
    /// into `self.efb` so any subsequent reader (copies, readbacks) sees up-to-date color pixels.
    pub(crate) fn flush(&mut self) {
        self.flush_mode(true);
    }

    /// Draws what's batched into the EFB without resolving the multisampled EFB (for mid-frame
    /// batch splits, pre-clear flushes, depth-only copies, and resize).
    pub(crate) fn flush_unresolved(&mut self) {
        self.flush_mode(false);
    }

    fn flush_mode(&mut self, resolve: bool) {
        let t = self.profile.is_some().then(std::time::Instant::now);
        self.flush_untimed(resolve);
        if let (Some(p), Some(t)) = (&mut self.profile, t) {
            p.flush_all += t.elapsed();
        }
    }

    fn flush_untimed(&mut self, resolve: bool) {
        let clear = std::mem::take(&mut self.pending_clear);
        if let Some(mut d) = self.digest.take() {
            d.flush(clear, self);
            self.digest = Some(d);
        }
        if self.commands.is_empty() {
            if let Some(m) = &mut self.gpu_meshes {
                m.drop_batch();
            }
            let has_clear = clear.color.is_some() || clear.depth.is_some();
            let need_resolve = resolve
                && self.efb_msaa.is_some()
                && (self.efb_msaa_dirty || clear.color.is_some());
            if has_clear || need_resolve {
                let mut encoder = self.device.create_command_encoder(&Default::default());
                // Omit timestamp writes on drawless clear/resolve passes only on Metal: Metal
                // samples pass timestamps at vertex/fragment stage boundaries, so a drawless pass
                // leaves the queries unwritten and would mark the whole frame untimed. Vulkan and
                // D3D12 time clear/resolve passes accurately, keeping MSAA resolves in Scene time.
                let time = if self.is_metal {
                    None
                } else {
                    self.pass_time(gpu_time::Stage::Scene)
                };
                drop(self.efb_pass(&mut encoder, clear, need_resolve, &time));
                self.queue.submit(encoder);
                if need_resolve {
                    self.efb_msaa_dirty = false;
                } else if clear.color.is_some() && self.efb_msaa.is_some() {
                    self.efb_msaa_dirty = true;
                }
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
        let mut last_textures = None;
        for c in &self.commands {
            if last_textures != Some(c.textures) {
                if let Some(entry) = self.bind_groups.get_mut(&c.textures) {
                    entry.1 = frame;
                }
                last_textures = Some(c.textures);
            }
        }
        let vbytes_len = (self.vertices.len() * 4) as u64;
        if place.is_none()
            && self
                .vertex_buffer
                .as_ref()
                .is_none_or(|(b, _)| b.size() < vbytes_len)
        {
            let made = std::time::Instant::now();
            let alloc = capped_pow2(vbytes_len.max(16), self.max_storage_buffer_binding_size);
            let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("vertices"),
                size: alloc,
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
            let alloc = capped_pow2(
                self.uniforms.len().max(UNIFORM_STRIDE) as u64,
                self.max_buffer_size,
            );
            let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("uniforms"),
                size: alloc,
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
        let ibytes_len = (self.indices.len() * 4) as u64;
        if place.is_none()
            && self
                .index_buffer
                .as_ref()
                .is_none_or(|b| b.size() < ibytes_len)
        {
            let made = std::time::Instant::now();
            let alloc = capped_pow2(ibytes_len.max(16), self.max_buffer_size);
            self.index_buffer = Some(self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("indices"),
                size: alloc,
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
                self.queue.write_words(vbuf, 0, &mut self.vertices);
                self.queue.write_words(ibuf, 0, &mut self.indices);
                (vgroup, ibuf, (0, 0))
            }
        };
        let (ubuf, ugroup) = self.uniform_buffer.as_ref().unwrap();
        self.queue.write_bytes(ubuf, 0, &mut self.uniforms);
        self.tev.collect();
        ready(&self.commands, &mut self.tev);
        let mut changes = [0u64; 4];
        let (mut specialized_calls, mut uber_calls) = (0, 0);
        let do_resolve = resolve && self.efb_msaa.is_some();
        {
            let mut pass = self.efb_pass(&mut encoder, clear, do_resolve, &time);
            pass.set_bind_group(2, vgroup, &[]);
            pass.set_index_buffer(ibuf.slice(..), wgpu::IndexFormat::Uint32);
            // Each state set only when it changes. Also remember the last requested
            // `(PipelineKey, tev)` resolution within this flush so adjacent draws skip
            // redundant HashMap lookups while preserving exact counters.
            let mut last: Option<(PipelineKey, u32)> = None;
            let mut last_req: Option<(PipelineKey, u32, Option<bool>)> = None;
            let mut uniform = None;
            let mut textures = None;
            let mut scissor = None;
            for c in &self.commands {
                match last_req {
                    Some((k, t, Some(true))) if k == c.pipeline && t == c.tev => {
                        specialized_calls += 1;
                    }
                    Some((k, t, Some(false))) if k == c.pipeline && t == c.tev => {
                        if c.tev != tev::UBER {
                            uber_calls += 1;
                            made::count(made::What::UberDraw);
                        }
                    }
                    Some((k, t, None)) if k == c.pipeline && t == c.tev => {
                        if c.tev != tev::UBER {
                            uber_calls += 1;
                            made::count(made::What::UberDraw);
                        }
                        continue;
                    }
                    _ => {
                        // The specialized shader where it's made, else the uber shader, which
                        // draws the same (`ready` made one of them).
                        let (tev, pipeline, hit_specialized) =
                            match self.tev.pipeline(c.pipeline, c.tev) {
                                Some(p) => {
                                    specialized_calls += 1;
                                    (c.tev, p, true)
                                }
                                None => {
                                    if c.tev != tev::UBER {
                                        uber_calls += 1;
                                        made::count(made::What::UberDraw);
                                    }
                                    let Some(p) = self.tev.uber(c.pipeline) else {
                                        // Both specialized and uber pipelines failed to compile;
                                        // skip this draw rather than panicking the renderer loop.
                                        last_req = Some((c.pipeline, c.tev, None));
                                        continue;
                                    };
                                    (tev::UBER, p, false)
                                }
                            };
                        last_req = Some((c.pipeline, c.tev, Some(hit_specialized)));
                        if last != Some((c.pipeline, tev)) {
                            pass.set_pipeline(pipeline);
                            last = Some((c.pipeline, tev));
                            changes[0] += 1;
                        }
                    }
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
        if self.efb_msaa.is_some() {
            self.efb_msaa_dirty = !do_resolve;
        }
        self.queue.submit(encoder);
        self.vertices.clear();
        self.indices.clear();
        self.uniforms.clear();
        self.uniform_offsets.clear();
        self.materials.new_flush();
        self.commands.clear();
    }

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
        } else {
            self.touch_sampled_gpu_copies(state);
        }
        if let (Some(p), Some(t)) = (&mut self.profile, t) {
            p.draw += t.elapsed();
        }
    }

    pub(crate) fn draw_timed(&mut self, state: &State, draw: &Draw<'_>, mem: &dyn Memory) {
        self.draws_this_frame += 1;
        if self.draw_limit.is_some_and(|n| self.draws_this_frame > n) {
            self.touch_sampled_gpu_copies(state);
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
        } else {
            self.touch_sampled_gpu_copies(state);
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
        let two_passes = mesh.runs_for(true).len() > 1
            && DrawPlan::is_two_pass(state, |at| self.alpha_can_fail(at));
        let mut built = std::mem::take(&mut self.built);
        built.clear();
        let d = mesh::build_runs(state, mesh, &mut self.scratch, &mut built, two_passes);
        if let (Some(p), Some(t)) = (&mut self.profile, t) {
            p.xform += t.elapsed();
        }
        if let Some(d) = &d {
            self.draw_outs(state, 0x90, &built, d, mem);
        } else {
            self.touch_sampled_gpu_copies(state);
        }
        self.built = built;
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
            self.touch_sampled_gpu_copies(state);
            return;
        }
        let vp = Viewport::of(&state.xf);
        let (scissor, off) = Self::scissor(state, &vp);
        if scissor[2] == 0 || scissor[3] == 0 || mesh.is_empty() {
            self.touch_sampled_gpu_copies(state);
            return;
        }
        let cull = gpu_mesh::cull_mode(state);
        let triangles_only = mesh.runs.iter().all(|r| r.0 == mesh::Kind::Triangles);
        if cull == 3 && triangles_only {
            self.touch_sampled_gpu_copies(state);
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
        if self.flush_at.is_some_and(|n| self.commands.len() >= n)
            || (!self.commands.is_empty() && self.uniforms_need_flush(2))
        {
            self.flush_unresolved();
        }
        let tg = texgens(state) as u32;
        let frame = self.frame;
        let two_passes = mesh.runs_for(true).len() > 1
            && DrawPlan::is_two_pass(state, |at| self.alpha_can_fail(at));
        let mut runs = std::mem::take(&mut self.mesh_runs);
        self.take_made_ahead();
        if self.gpu_meshes.is_none() {
            let start = std::time::Instant::now();
            let lease = self.pipeline_cache_lease_loaded();
            let m = gpu_mesh::GpuMeshes::new(&self.device, self.checks, lease.as_ref());
            made::add(made::What::Setup, start);
            self.gpu_meshes = Some(m);
        }
        let device = &self.device;
        let meshes = self.gpu_meshes.as_mut().expect("gpu_meshes");
        let mut drew = meshes.draw(
            device,
            &self.queue,
            state,
            mesh,
            normals,
            off,
            tg,
            frame,
            cull != 3,
            two_passes,
            self.vertices.len(),
            self.indices.len(),
            &mut runs,
        );
        let should_flush_retry = match drew {
            Ok(_) => false,
            Err(gpu_mesh::DrawReject::BatchLimit) => !self.commands.is_empty(),
            Err(gpu_mesh::DrawReject::PoolLimit) => {
                !self.commands.is_empty() && !meshes.compact_exhausted(frame)
            }
        };
        if should_flush_retry {
            // Split the batch (on `BatchLimit`) or flush queued draws so `meshes.draw` can run a
            // forced dead-mesh compaction (on `PoolLimit`), then retry once.
            self.mesh_runs = runs;
            self.flush_unresolved();
            runs = std::mem::take(&mut self.mesh_runs);
            let meshes = self.gpu_meshes.as_mut().expect("gpu_meshes initialized");
            drew = meshes.draw(
                &self.device,
                &self.queue,
                state,
                mesh,
                normals,
                off,
                tg,
                frame,
                cull != 3,
                two_passes,
                self.vertices.len(),
                self.indices.len(),
                &mut runs,
            );
        }
        if drew.is_err() {
            // The live working set or a single draw still exceeds the device's storage buffer
            // limit: fall back to CPU streaming for this draw instead of panicking on buffer
            // creation. Undo pre-draw counters that `draw_mesh_on_cpu` records itself.
            self.mesh_runs = runs;
            self.draws_this_frame -= 1;
            if let Some((what, n)) = mesh.note(state)
                && let Some(entry) = self.unsupported.get_mut(&what)
            {
                *entry = entry.saturating_sub(n);
            }
            if let Some(p) = &mut self.profile {
                p.vertices = p.vertices.saturating_sub(u64::from(mesh.stream_vertices));
                p.texgens = p
                    .texgens
                    .saturating_sub(texgens(state) as u64 * u64::from(mesh.stream_vertices));
            }
            self.draw_mesh_on_cpu(state, mesh, normals, mem);
            return;
        }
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
            // Lines' and points' quads aren't culled.
            vertices: Vertices::for_mesh(
                if *kind == mesh::Kind::Triangles {
                    cull as u8
                } else {
                    0
                },
                front_cw,
            ),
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
            self.touch_sampled_gpu_copies(state);
            return;
        }
        let vp = Viewport::of(&state.xf);
        let (scissor, _) = Self::scissor(state, &vp);
        let cull = gpu_mesh::cull_mode(state);
        let triangles_only = mesh.runs.iter().all(|r| r.0 == mesh::Kind::Triangles);
        if scissor[2] == 0 || scissor[3] == 0 || mesh.is_empty() || cull == 3 && triangles_only {
            mesh.leave_normals(&mut self.scratch.normals);
            self.touch_sampled_gpu_copies(state);
            return;
        }
        if let Some((what, n)) = mesh.note(state) {
            *self.unsupported.entry(what).or_default() += n;
        }
        if self.flush_at.is_some_and(|n| self.commands.len() >= n) {
            self.flush_unresolved();
        }
        let two_passes = mesh.runs_for(true).len() > 1
            && DrawPlan::is_two_pass(state, |at| self.alpha_can_fail(at));
        let mut built = std::mem::take(&mut self.built);
        built.clear();
        let d = mesh::build_runs(state, mesh, &mut self.scratch, &mut built, two_passes);
        if let (Some(p), Some(t)) = (&mut self.profile, t) {
            p.xform += t.elapsed();
        }
        let Some(d) = d else {
            self.built = built;
            self.touch_sampled_gpu_copies(state);
            return;
        };
        let tg = d.texgens;
        let stride = 6 + 3 * tg;
        let use_gpu_copy = self.gpu_meshes.is_some() && !self.cpu_frame();
        let added_copy_indices = if use_gpu_copy { d.indices.len() } else { 0 };
        if !self.commands.is_empty() && self.uniforms_need_flush(2) {
            self.flush_unresolved();
        }
        if !self.commands.is_empty()
            && let Some(meshes) = &self.gpu_meshes
        {
            let next_words = self.vertices.len().next_multiple_of(stride as usize) + d.words.len();
            let next_indices = self.indices.len() + d.indices.len();
            if !meshes.can_append_cpu(&self.device, next_words, next_indices, added_copy_indices) {
                self.flush_unresolved();
            }
        }
        // If even on an empty batch this single expanded mesh exceeds the device's storage buffer
        // limit (e.g. hundreds of thousands of expanded point/line quads), stream its primitive
        // runs in chunks bounded by `Pool::max_bytes` so we never allocate an oversized GPU buffer.
        let single_fits = match &self.gpu_meshes {
            Some(meshes) => meshes.can_append_cpu(
                &self.device,
                self.vertices.len().next_multiple_of(stride as usize) + d.words.len(),
                self.indices.len() + d.indices.len(),
                added_copy_indices,
            ),
            None => {
                let max_bytes = gpu_mesh::Pool::max_bytes(&self.device);
                let w_bytes = (self.vertices.len().next_multiple_of(stride as usize)
                    + d.words.len())
                .saturating_mul(4) as u64;
                let i_bytes = (self.indices.len() + d.indices.len()).saturating_mul(4) as u64;
                w_bytes <= max_bytes && i_bytes <= max_bytes
            }
        };
        if !single_fits {
            if !self.commands.is_empty() {
                self.flush_unresolved();
            }
            let max_bytes = gpu_mesh::Pool::max_bytes(&self.device);
            let stride_us = stride as usize;
            let max_tris_words = (max_bytes / (4 * u64::from(stride) * 3)).max(1) as usize;
            let idx_per_tri = if use_gpu_copy { 6u64 } else { 3u64 };
            let max_tris_idx = (max_bytes / (4 * idx_per_tri)).max(1) as usize;
            let max_chunk_indices = max_tris_words.min(max_tris_idx) * 3;
            let front_cw = vp.wd < 0.0;
            let mut from = d.indices.start;
            let runs = std::mem::take(&mut self.scratch.runs);
            let mut drew = false;
            for &(triangles, end) in &runs {
                let mut cur = from;
                from = end;
                while cur < end {
                    let chunk_end = (cur + max_chunk_indices).min(end);
                    let at = self.vertices.len().next_multiple_of(stride_us);
                    self.vertices.resize(at, 0);
                    let first = self.indices.len() as u32;
                    for &word_off in &built.indices[cur..chunk_end] {
                        let v_idx = (self.vertices.len() / stride_us) as u32;
                        let src_start = d.words.start + word_off as usize;
                        self.vertices
                            .extend_from_slice(&built.words[src_start..src_start + stride_us]);
                        self.indices.push(v_idx);
                    }
                    let count = (chunk_end - cur) as u32;
                    let run_first = if use_gpu_copy {
                        self.gpu_meshes()
                            .draw_cpu(first..first + count, stride)
                            .start
                    } else {
                        first
                    };
                    let g = Geometry {
                        first: run_first,
                        count,
                        vertices: Vertices::for_mesh(
                            if triangles { cull as u8 } else { 0 },
                            front_cw,
                        ),
                    };
                    self.push_state(state, tg, scissor, &[g], mem);
                    self.flush_unresolved();
                    drew = true;
                    cur = chunk_end;
                }
            }
            if !drew {
                self.touch_sampled_gpu_copies(state);
            }
            self.scratch.runs = runs;
            self.built = built;
            return;
        }
        let at = self.vertices.len().next_multiple_of(stride as usize);
        self.vertices.resize(at, 0);
        self.vertices
            .extend_from_slice(&built.words[d.words.clone()]);
        let base = at as u32;
        let mut geometry = std::mem::take(&mut self.mesh_geometry);
        geometry.clear();
        let mut from = d.indices.start;
        let front_cw = vp.wd < 0.0;
        for &(triangles, end) in &self.scratch.runs {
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
            // In a fast-renderer frame whose flush runs `GpuMeshes::flush`, CPU-fallback mesh
            // indices must be routed through `draw_cpu` so they sit in the merged mesh index
            // buffer with `words_at` vertex offset applied instead of aliasing GPU mesh slices.
            let run_first = if use_gpu_copy {
                self.gpu_meshes
                    .as_mut()
                    .expect("gpu_meshes initialized")
                    .draw_cpu(first..first + count, stride)
                    .start
            } else {
                first
            };
            geometry.push(Geometry {
                first: run_first,
                count,
                // Match `draw_gpu_mesh`'s pipeline key so a first frame built on the CPU while
                // transforms compile hits the shipped first-run pipeline list.
                vertices: Vertices::for_mesh(if triangles { cull as u8 } else { 0 }, front_cw),
            });
        }
        self.built = built;
        if !geometry.is_empty() {
            self.push_state(state, tg, scissor, &geometry, mem);
        } else {
            self.touch_sampled_gpu_copies(state);
        }
        self.mesh_geometry = geometry;
    }

    /// The mesh's vertices' clip-space positions as the transforms on the GPU make them, drawn
    /// with the state as it stands and the normals the draws before left: for the comparison
    /// harness's geometry, read back from the GPU at once.
    pub fn mesh_clips(&mut self, state: &State, mesh: &Arc<mesh::Mesh>) -> Vec<[f32; 4]> {
        let (frame, normals) = (self.frame, self.scratch.normals);
        self.take_made_ahead();
        if self.gpu_meshes.is_none() {
            let lease = self.pipeline_cache_lease_loaded();
            self.gpu_meshes = Some(gpu_mesh::GpuMeshes::new(
                &self.device,
                self.checks,
                lease.as_ref(),
            ));
        }
        let device = &self.device;
        self.gpu_meshes.as_mut().expect("gpu_meshes").clips(
            device,
            &self.queue,
            state,
            mesh,
            &normals,
            frame,
        )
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
        if self.flush_at.is_some_and(|n| self.commands.len() >= n)
            || (!self.commands.is_empty() && self.uniforms_need_flush(2))
        {
            self.flush_unresolved();
        }
        let count = d.indices.len() as u32;
        if self.trace
            && self.frame == 0
            && let Some((o, s)) = &d.first
        {
            trace_draw(state, primitive, d.vertices, count, scissor, o, *s, mem);
        }
        if count == 0 {
            self.touch_sampled_gpu_copies(state);
            return;
        }
        let base_geometry = if self.gpu_transforms {
            // The fast renderer's: its indices name its vertices and are copied into the
            // flush's run with the meshes' (F3), so draws with the same state, a mesh's or
            // not, are drawn as one, the GPU culling triangles as for the meshes. In a frame
            // whose transforms aren't made, the flush's own run ([`Renderer::cpu_frame`]).
            let stride = 6 + 3 * tg as u32;
            let cpu_frame = self.cpu_frame();
            if !self.commands.is_empty() {
                let mut need_flush = self.uniforms_need_flush(2);
                if !need_flush && let Some(meshes) = &self.gpu_meshes {
                    let next_words =
                        self.vertices.len().next_multiple_of(stride as usize) + d.words.len();
                    let next_indices = self.indices.len() + d.indices.len();
                    let added_copy_indices = if cpu_frame { 0 } else { d.indices.len() };
                    need_flush = !meshes.can_append_cpu(
                        &self.device,
                        next_words,
                        next_indices,
                        added_copy_indices,
                    );
                }
                if need_flush {
                    self.flush_unresolved();
                }
            }
            let first = self.indices.len() as u32;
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
            let run = if cpu_frame {
                first..first + count
            } else {
                self.gpu_meshes().draw_cpu(first..first + count, stride)
            };
            // `build` already culled back faces on the CPU; leave GPU culling off so Exact and
            // Fast agree even on eye-plane or snapped sliver triangles.
            Geometry {
                first: run.start,
                count,
                vertices: Vertices::cpu_mesh(),
            }
        } else {
            self.ensure_batch_fits(d.words.len(), d.indices.len(), 2);
            let draw_vbytes = (d.words.len() as u64).saturating_mul(4);
            let draw_ibytes = (d.indices.len() as u64).saturating_mul(4);
            if draw_vbytes > self.max_storage_buffer_binding_size
                || draw_ibytes > self.max_buffer_size
            {
                // Single draw exceeds device buffer limits even on an empty batch: emit in
                // triangle chunks, flushing each chunk so GPU buffers stay within device limits.
                let stride = 6 + 3 * tg;
                let max_tris_words = (self.max_storage_buffer_binding_size
                    / (4 * stride as u64 * 3))
                    .max(1) as usize;
                let max_tris_idx = (self.max_buffer_size / 12).max(1) as usize;
                let max_chunk_indices = max_tris_words.min(max_tris_idx) * 3;
                let run_ends = &built.run_ends[d.run_ends.clone()];
                let split_runs = run_ends.len() > 1
                    && DrawPlan::is_two_pass(state, |at| self.alpha_can_fail(at));
                let emit_span = |r: &mut Self, span_start: usize, span_end: usize| {
                    let mut cur = span_start;
                    while cur < span_end {
                        let chunk_end = (cur + max_chunk_indices).min(span_end);
                        let first = r.indices.len() as u32;
                        for &word_off in &built.indices[cur..chunk_end] {
                            let dst_off = r.vertices.len() as u32;
                            let src_start = d.words.start + word_off as usize;
                            r.vertices
                                .extend_from_slice(&built.words[src_start..src_start + stride]);
                            r.indices.push(dst_off);
                        }
                        let g = Geometry {
                            first,
                            count: (chunk_end - cur) as u32,
                            vertices: Vertices::default(),
                        };
                        r.push_state(state, tg as u32, scissor, &[g], mem);
                        r.flush_unresolved();
                        cur = chunk_end;
                    }
                };
                if split_runs {
                    let mut from = d.indices.start;
                    for &end in run_ends {
                        if end > from {
                            emit_span(self, from, end);
                        }
                        from = end;
                    }
                } else {
                    emit_span(self, d.indices.start, d.indices.end);
                }
                return;
            }
            let first = self.indices.len() as u32;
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
        let run_ends = &built.run_ends[d.run_ends.clone()];
        let split_runs =
            run_ends.len() > 1 && DrawPlan::is_two_pass(state, |at| self.alpha_can_fail(at));
        if split_runs {
            let mut geometry = std::mem::take(&mut self.mesh_geometry);
            geometry.clear();
            let mut from = d.indices.start;
            for &end in run_ends {
                let sub_count = (end - from) as u32;
                if sub_count > 0 {
                    let offset = (from - d.indices.start) as u32;
                    geometry.push(Geometry {
                        first: base_geometry.first + offset,
                        count: sub_count,
                        vertices: base_geometry.vertices,
                    });
                }
                from = end;
            }
            self.push_state(state, tg as u32, scissor, &geometry, mem);
            self.mesh_geometry = geometry;
        } else {
            self.push_state(state, tg as u32, scissor, &[base_geometry], mem);
        }
    }

    /// Queues a draw's calls with its state: from its material's record (F4), or built from
    /// the registers (`push_draw`; also for the debugging modes that change every draw's).
    pub(crate) fn push_state(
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
    pub(crate) fn push_draw(
        &mut self,
        state: &State,
        tg: u32,
        scissor: [u32; 4],
        geometry: &[Geometry],
        mem: &dyn Memory,
    ) {
        let mut ids = [0u32; 8];
        let mut levels = [1u32; 8];
        for map in texture_maps(state) {
            if ids[map] == 0 {
                let (id, l) = self.texture(state, map, mem);
                ids[map] = id;
                levels[map] = l;
            }
        }
        self.bind_group(ids);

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
            if bits(state.bp[0x00], 16, 3) != 0 {
                self.note("indirect texturing");
            }
            let key = PipelineKey {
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
        let allow_early_z = self.early_z();
        let opaque = self.opaque;
        let plan = DrawPlan::of(state, allow_early_z, opaque, |at| self.alpha_can_fail(at));
        for note in DrawPlan::unsupported_notes(plan.notes) {
            self.note(note);
        }
        let mut uniforms = [0u32; 2];
        for (slot, pass) in uniforms.iter_mut().zip(plan.passes()) {
            let u = Self::uniforms_of(state, levels, [pass.mode, 0, 0, 0]);
            *slot = self.push_uniforms(&u);
        }
        // On the strict early-Z fallback (`LESS`/`GREATER`/`NEQUAL` with alpha discard), emit
        // color-then-depth per triangle so an earlier nearer alpha-failing triangle writes depth
        // before a later farther alpha-passing triangle in the same draw tests depth.
        let strict_per_tri = plan.two_passes
            && plan.passes[0].mode == crate::pipeline::MODE_DRAW
            && plan.passes[1].mode == crate::pipeline::MODE_DEPTH_ONLY;
        for g in geometry {
            let mut resolved = [None; 2];
            for (slot, (pass, &uniform)) in
                resolved.iter_mut().zip(plan.passes().iter().zip(&uniforms))
            {
                let c = call(pass.key, 0, uniform, g);
                self.pipeline(c.pipeline);
                let tev = self.specialized(state, c.pipeline, pass.mode);
                *slot = Some(Command { tev, ..c });
            }
            if strict_per_tri && g.count > 3 {
                let [Some(c0), Some(c1)] = resolved else {
                    unreachable!();
                };
                let end = g.first + g.count;
                let mut first = g.first;
                while first < end {
                    let count = (end - first).min(3);
                    self.push_command(Command { first, count, ..c0 });
                    self.push_command(Command { first, count, ..c1 });
                    first += count;
                }
            } else {
                for c in resolved.into_iter().flatten() {
                    self.push_command(c);
                }
            }
        }
    }
}
