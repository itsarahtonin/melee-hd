//! The transforms on the GPU (F3, xform.wgsl) as the CPU's, over mesh_tests' random display
//! lists, transform states and normals left by the draws before:
//!
//! - each vertex's clip-space position is the CPU's bit for bit (no multiply-add fused, no sum
//!   reordered: Metal's fast maths reassociates, NVIDIA's Vulkan compiler reorders), so what
//!   lies on the depth range's edge stays exactly there, on every backend (Metal is checked by
//!   CI's macOS runner alone);
//! - the words each draw's vertex shader reads (triangles' vertices, lines' and points' quads)
//!   are those `crate::build` writes, within float noise: positions within a 64th of a pixel
//!   (or both off the snap's grid), depth and w exact, colors within a level, texture
//!   coordinates within 1e-4 of their size, where the CPU's are finite.

use std::sync::Arc;

use melee_gx::vertex::NormalCache;
use melee_gx::xform::{Output, Viewport};

use crate::mesh::{self, Kind, Mesh};
use crate::mesh_tests::{Flat, Rng, format, list, state};
use crate::{Built, Renderer};

/// The words the CPU writes for the mesh's output vertices, in the transforms' order, and
/// whether each is a line's.
fn cpu_words(s: &melee_gx::State, m: &Mesh, normals: &NormalCache) -> (Vec<u32>, Vec<bool>) {
    let vp = Viewport::of(&s.xf);
    let (_, off) = Renderer::scissor(s, &vp);
    let tg = crate::texgens(s);
    let mut outs: Vec<Output> = Vec::new();
    m.transform(s, normals, |_, o| outs.push(*o));
    let screens: Vec<[f32; 3]> = outs.iter().map(|o| vp.screen(o.clip)).collect();
    let mut built = Built::default();
    let mut of_lines = Vec::new();
    if m.runs.iter().any(|r| r.0 == Kind::Triangles) {
        for (o, sc) in outs.iter().zip(&screens) {
            Renderer::gpu_vertex(o, *sc, off, &vp).write(tg, &mut built.words);
            of_lines.push(false);
        }
    }
    for (kind, run) in &m.runs {
        let els = &m.elements[run.start as usize..run.end as usize];
        match kind {
            Kind::Triangles => {}
            Kind::Lines => {
                for l in els.as_chunks::<2>().0 {
                    let (a, b) = (l[0] as usize, l[1] as usize);
                    crate::line(
                        s,
                        &vp,
                        off,
                        (&outs[a], screens[a]),
                        (&outs[b], screens[b]),
                        0,
                        &mut built,
                    );
                    of_lines.extend([true; 4]);
                }
            }
            Kind::Points => {
                for &i in els {
                    let i = i as usize;
                    mesh::point(s, &vp, off, &outs[i], screens[i], 0, &mut built);
                    of_lines.extend([false; 4]);
                }
            }
        }
    }
    (built.words, of_lines)
}

#[derive(Default, Debug)]
struct Counts {
    compared: u64,
    positions: u64,
    /// Lines' corners: float noise turns a line's caps the other way where its slope is near
    /// 45 degrees or it's nearly a point.
    line_corners: u64,
    depths: u64,
    colors: u64,
    tex: u64,
}

/// Compares one vertex's words; counts what's out of tolerance.
fn compare(want: &[u32], got: &[u32], line: bool, c: &mut Counts) {
    let f = |w: u32| f32::from_bits(w);
    if want[..4].iter().any(|&w| !f(w).is_finite()) || got[..4].iter().any(|&w| !f(w).is_finite()) {
        return;
    }
    c.compared += 1;
    let w = f(want[3]).abs().max(1e-6);
    // A sixty-fourth of a pixel, in clip space (x and y are NDC times w); or the snap's grid,
    // where float noise moves a position across a sixteenth's boundary.
    let tol = w * (1.0 / 64.0) / 264.0;
    let grid = w * (1.0 / 16.0) / 264.0 * 1.001;
    for k in 0..2 {
        let d = (f(want[k]) - f(got[k])).abs();
        // Far off screen, a few ulps of the position (the GPU divides otherwise).
        let ulps = 4.0 * f32::EPSILON * f(want[k]).abs();
        if d > tol && d > grid && d > ulps {
            if line {
                c.line_corners += 1;
            } else {
                c.positions += 1;
            }
        }
    }
    if want[2..4] != got[2..4] {
        c.depths += 1;
    }
    for k in 4..6 {
        let (a, b) = (want[k].to_le_bytes(), got[k].to_le_bytes());
        if a.iter().zip(&b).any(|(x, y)| x.abs_diff(*y) > 1) {
            c.colors += 1;
        }
    }
    for k in 6..want.len() {
        let (a, b) = (f(want[k]), f(got[k]));
        if a.is_finite() && (a - b).abs() > 1e-4 * a.abs().max(1.0) {
            c.tex += 1;
        }
    }
}

#[test]
fn the_gpu_transforms_as_the_cpu_does() {
    let Some(mut renderer) = crate::testing::renderer() else {
        return;
    };
    // The writes and submissions on a thread of their own, as the render thread makes them.
    let device = renderer.device.clone();
    let mut queue = crate::submit::Ordered::new(renderer.queue.raw().clone());
    queue.start();
    let layout = renderer.vertex_layout.clone();
    let meshes = renderer.gpu_meshes();
    let mut r = Rng(0x2545_F491_4F6C_DD1D);
    let mem = Flat((0..8192).map(|_| r.next() as u8).collect());
    let mut c = Counts::default();
    let (mut clips_compared, mut lines, mut points) = (0u64, 0, 0);
    for round in 0..1500 {
        let cp = format(&mut r);
        let list = list(&mut r, &cp);
        let s = state(&mut r, cp);
        let normals: NormalCache = std::array::from_fn(|_| std::array::from_fn(|_| r.float()));
        let m = Arc::new(Mesh::decode(&s.cp, &list, &mem).expect("a mesh"));
        if m.is_empty() {
            continue;
        }
        lines += usize::from(m.runs.iter().any(|r| r.0 == Kind::Lines));
        points += usize::from(m.runs.iter().any(|r| r.0 == Kind::Points));
        let mut want = Vec::new();
        m.transform(&s, &normals, |_, o| want.push(o.clip));
        let got = meshes.clips(&device, &queue, &s, &m, &normals, 0);
        let bits = |v: &[[f32; 4]]| -> Vec<[u32; 4]> {
            v.iter()
                .map(|c| c.map(|x| if x.is_nan() { u32::MAX } else { x.to_bits() }))
                .collect()
        };
        assert_eq!(
            bits(&got),
            bits(&want),
            "round {round}: the clip-space positions"
        );
        clips_compared += want.len() as u64;

        let vp = Viewport::of(&s.xf);
        let (_, off) = Renderer::scissor(&s, &vp);
        let (want, of_lines) = cpu_words(&s, &m, &normals);
        let got = meshes.words(&device, &queue, &layout, &s, &m, &normals, off);
        assert_eq!(got.len(), want.len(), "round {round}: the words");
        let n = 6 + 3 * crate::texgens(&s);
        for ((a, b), &line) in want.chunks(n).zip(got.chunks(n)).zip(&of_lines) {
            compare(a, b, line, &mut c);
        }
    }
    println!("{clips_compared} positions; {c:?}; {lines} with lines, {points} with points");
    assert!(lines > 100 && points > 100, "lines and points reached");
    assert!(c.compared > 10_000, "{c:?}");
    assert_eq!(c.depths, 0, "depths: {c:?}");
    // Float noise only: sqrt and divisions (normals, lighting, a post-transform's
    // normalization) round otherwise on the GPU.
    let limit = c.compared / 200;
    assert!(
        c.positions <= limit && c.colors <= limit && c.tex <= limit,
        "{c:?}"
    );
    assert!(c.line_corners <= c.compared / 50, "{c:?}");
}

/// A mesh stays on the GPU while anything else holds it (the mesh cache, a draw sent), however
/// long no draw uses it, and goes once nothing does (F5's fourth round: no upload again for a
/// mesh that comes back).
#[test]
fn a_mesh_stays_on_the_gpu_while_the_cache_holds_it() {
    let Some(mut renderer) = crate::testing::renderer() else {
        return;
    };
    let device = renderer.device.clone();
    let mut queue = crate::submit::Ordered::new(renderer.queue.raw().clone());
    queue.start();
    let meshes = renderer.gpu_meshes();
    let mut r = Rng(0x9E37_79B9_7F4A_7C15);
    let mem = Flat((0..8192).map(|_| r.next() as u8).collect());
    let normals: NormalCache = [[0.0; 3]; 3];
    let mut held = Vec::new();
    while held.len() < 2 {
        let cp = format(&mut r);
        let list = list(&mut r, &cp);
        let s = state(&mut r, cp);
        let m = Arc::new(Mesh::decode(&s.cp, &list, &mem).expect("a mesh"));
        if !m.is_empty() {
            meshes.clips(&device, &queue, &s, &m, &normals, 0);
            held.push(m);
        }
    }
    let uploaded = meshes.uploaded;
    meshes.end_frame(&device, &queue, 60 * 1000);
    assert_eq!(meshes.resident_count(), 2, "both kept while held");
    held.pop();
    meshes.end_frame(&device, &queue, 60 * 1001);
    assert_eq!(meshes.resident_count(), 1, "the one nothing holds goes");
    assert_eq!(meshes.uploaded, uploaded, "nothing uploaded again");
}

/// Emboss texture coordinates (`type == 1` in `TEXMTX_INFO`) read the named slot of `t` on
/// every backend, including OpenGL (where dynamic indexing into `t` passed by value previously
/// miscompiled on NVIDIA's GLSL compiler and corrupted Fountain of Dreams' tower top).
#[test]
fn emboss_texgens_read_the_named_slot() {
    let Some(mut renderer) = crate::testing::renderer() else {
        return;
    };
    let device = renderer.device.clone();
    let mut queue = crate::submit::Ordered::new(renderer.queue.raw().clone());
    queue.start();
    let layout = renderer.vertex_layout.clone();
    let meshes = renderer.gpu_meshes();

    let mut mesh = Mesh::default();
    mesh.normal_count = 3;
    mesh.tex_count = 8;
    mesh.positions = vec![[1.0, 2.0, -5.0], [-2.0, 1.5, -6.0], [0.5, -1.0, -4.5]];
    mesh.normals = vec![
        [0.0, 0.0, 1.0],
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.2, 0.3, 0.9],
        [0.9, -0.2, 0.1],
        [-0.1, 0.8, -0.3],
        [-0.4, 0.5, 0.7],
        [0.6, 0.6, -0.2],
        [0.3, -0.5, 0.6],
    ];
    mesh.colors = vec![[[255; 4]; 2]; 3];
    mesh.tex = (0..3)
        .flat_map(|v| {
            (0..8).map(move |t| {
                [
                    0.1 * (t as f32 + 1.0) + 0.03 * v as f32,
                    0.2 * (t as f32 + 1.0),
                ]
            })
        })
        .collect();
    mesh.elements = vec![0, 1, 2];
    mesh.runs = vec![(Kind::Triangles, 0..3)];
    mesh.stream_vertices = 3;
    let mesh = Arc::new(mesh);
    let normals: NormalCache = [[0.0; 3]; 3];

    let base_state = || {
        let mut s = melee_gx::State::default();
        // Identity position matrix 0 and normal matrix 0.
        let id = [
            1.0f32, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0,
        ];
        for (i, &v) in id.iter().enumerate() {
            s.xf[melee_gx::xform::POS_MATRICES + i] = v.to_bits();
        }
        // Distinct 3x4 texture matrices 1..8 (indices 3, 6, 9, 12, 15, 18, 21, 24 -> *4 words).
        for m in 0..8usize {
            let at = melee_gx::xform::POS_MATRICES + ((m + 1) * 3) * 4;
            let scale = (m + 1) as f32 * 0.5;
            let mtx = [
                scale,
                0.0,
                0.0,
                (m as f32) * 0.1,
                0.0,
                scale,
                0.0,
                (m as f32) * 0.2,
                0.0,
                0.0,
                scale,
                (m as f32) * 0.3 + 1.0,
            ];
            for (i, &v) in mtx.iter().enumerate() {
                s.xf[at + i] = v.to_bits();
            }
        }
        let nm = [1.0f32, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
        for (i, &v) in nm.iter().enumerate() {
            s.xf[melee_gx::xform::NORMAL_MATRICES + i] = v.to_bits();
        }
        // Perspective projection and standard 640x480 viewport.
        let proj = [1.0f32, 0.0, 1.0, 0.0, -1.0, -0.1];
        for (i, &v) in proj.iter().enumerate() {
            s.xf[melee_gx::xform::PROJECTION + i] = v.to_bits();
        }
        let vp = [320.0f32, -240.0, 16777215.0, 320.0, 240.0, 16777215.0];
        for (i, &v) in vp.iter().enumerate() {
            s.xf[melee_gx::xform::VIEWPORT + i] = v.to_bits();
        }
        // Default texture matrices: slots 0..7 use matrix indices 3, 6, 9, 12, 15, 18, 21, 24.
        s.xf[melee_gx::xform::MATINDEX_A] = (3 << 6) | (6 << 12) | (9 << 18) | (12 << 24);
        s.xf[melee_gx::xform::MATINDEX_A + 1] = 15 | (18 << 6) | (21 << 12) | (24 << 18);
        // Eight distinct lights.
        for l in 0..8usize {
            let at = melee_gx::xform::LIGHTS + l * 16;
            let pos = [
                (l as f32 - 3.5) * 3.0,
                (l as f32) * 1.5 - 2.0,
                2.0 + l as f32,
            ];
            for (i, &v) in pos.iter().enumerate() {
                s.xf[at + 10 + i] = v.to_bits();
            }
        }
        s.xf[melee_gx::xform::NUM_TEXGENS] = 8;
        for n in 0..8 {
            s.bp[melee_gx::xform::SU_SSIZE + 2 * n] = 63 + n as u32 * 8;
            s.bp[melee_gx::xform::SU_SSIZE + 2 * n + 1] = 31 + n as u32 * 8;
        }
        s
    };

    // Pass 1: slots 0..3 regular (STQ), slots 4..7 emboss reading earlier slots (0, 2), a chained
    // emboss slot (4), and an unwritten later slot (7 from slot 5, still zero at step 5).
    // Pass 2: every source slot 0..7 read by an emboss coordinate in slot 7 (or 6 for slot 7).
    let mut configs = Vec::new();
    {
        let mut s = base_state();
        for n in 0..4u32 {
            // Regular (type 0), STQ (bit 1), row = 5 + n (input tex[n]).
            s.xf[melee_gx::xform::TEXMTX_INFO + n as usize] = (1 << 1) | ((5 + n) << 7);
        }
        // Slot 4 embosses slot 0 with light 1; slot 5 embosses unwritten slot 7 with light 2;
        // slot 6 embosses slot 2 with light 5; slot 7 chains off emboss slot 4 with light 6.
        for (slot, src, light) in [(4usize, 0u32, 1u32), (5, 7, 2), (6, 2, 5), (7, 4, 6)] {
            s.xf[melee_gx::xform::TEXMTX_INFO + slot] = (1 << 4) | (src << 12) | (light << 15);
        }
        configs.push(s);
    }
    for src in 0..8u32 {
        let mut s = base_state();
        let dst = if src == 7 { 6usize } else { 7usize };
        for n in 0..8u32 {
            if n as usize == dst {
                s.xf[melee_gx::xform::TEXMTX_INFO + dst] = (1 << 4) | (src << 12) | (src << 15);
            } else {
                s.xf[melee_gx::xform::TEXMTX_INFO + n as usize] = (1 << 1) | ((5 + n) << 7);
            }
        }
        configs.push(s);
    }

    let mut c = Counts::default();
    for (ci, s) in configs.iter().enumerate() {
        let vp = Viewport::of(&s.xf);
        let (_, off) = Renderer::scissor(s, &vp);
        let (want, of_lines) = cpu_words(s, &mesh, &normals);
        let got = meshes.words(&device, &queue, &layout, s, &mesh, &normals, off);
        assert_eq!(got.len(), want.len(), "config {ci}: word count");
        let stride = 6 + 3 * crate::texgens(s);
        for (vi, ((a, b), &line)) in want
            .chunks(stride)
            .zip(got.chunks(stride))
            .zip(&of_lines)
            .enumerate()
        {
            let before = c.tex;
            compare(a, b, line, &mut c);
            assert_eq!(
                c.tex, before,
                "config {ci} vertex {vi}: emboss texgen mismatch"
            );
        }
    }
    assert_eq!(c.compared, configs.len() as u64 * 3);
    assert_eq!(c.positions, 0);
    assert_eq!(c.depths, 0);
    assert_eq!(c.colors, 0);
    assert_eq!(c.tex, 0);
}

/// Two overlapping triangle primitives in one display list under two-pass early-Z + alpha test:
/// the far primitive passes alpha (draws red), while the near primitive fails alpha (writes early
/// depth only). Both exact FIFO and fast `draw_gpu_mesh` must draw red (not erase it by batching
/// both depth passes ahead of both color passes). Also checks GPU-to-GPU pool compaction keeps
/// surviving meshes intact without re-uploading.
#[test]
fn two_pass_early_z_preserves_primitive_order_and_pool_compaction_keeps_survivors() {
    use melee_gx::vertex;

    let Some(mut exact) = crate::testing::renderer() else {
        return;
    };
    let Some(mut fast) = crate::testing::renderer() else {
        return;
    };
    fast.gpu_transforms = true;

    // Build a display list with two GX_DRAW_TRIANGLES (0x90) primitives:
    // direct float3 positions + direct RGBA8 color0.
    let mut state = melee_gx::State::new();
    // Clear color = opaque black, clear Z = 0xFF_FFFF.
    state.bp[0x4F] = 0xFF00;
    state.bp[0x50] = 0x0000;
    state.bp[0x51] = 0xFF_FFFF;
    // VCD_LO: pos=direct (1 << 9), clr0=direct (1 << 13).
    state.cp[vertex::VCD_LO as usize] = (1 << 9) | (1 << 13);
    // VAT_A: poscnt=XYZ (1<<0), posfmt=f32 (4<<1), clrcnt=RGBA (1<<13), clrfmt=RGBA8 (5<<14).
    state.cp[vertex::VAT_A as usize] = 1 | (4 << 1) | (1 << 13) | (5 << 14);
    // Identity modelview (mat 0) and orthographic projection [-1..1]x[-1..1], z in [-1..0].
    state.xf[0] = 1.0f32.to_bits();
    state.xf[5] = 1.0f32.to_bits();
    state.xf[10] = 1.0f32.to_bits();
    state.xf[0x1020] = 1.0f32.to_bits(); // ortho p[0] = 1
    state.xf[0x1022] = 1.0f32.to_bits(); // ortho p[2] = 1
    state.xf[0x1024] = 1.0f32.to_bits(); // ortho p[4] = 1 (z_clip = z)
    state.xf[0x1025] = 0.0f32.to_bits(); // ortho p[5] = 0
    state.xf[0x1026] = 1; // ortho
    // Viewport: full 640x480, z range 0..0xFF_FFFF.
    state.xf[0x101A] = 320.0f32.to_bits();
    state.xf[0x101B] = (-240.0f32).to_bits();
    state.xf[0x101C] = 16_777_215.0f32.to_bits();
    state.xf[0x101D] = (320.0f32 + 342.0).to_bits();
    state.xf[0x101E] = (240.0f32 + 342.0).to_bits();
    state.xf[0x101F] = 16_777_215.0f32.to_bits();
    // 1 color channel, vertex color directly (no lighting).
    state.xf[0x1009] = 1;
    state.xf[0x100E] = 1; // matsrc = vertex
    state.xf[0x1010] = 1; // alpha matsrc = vertex
    // Scissor full EFB, no culling, 1 color channel, 1 TEV stage.
    state.bp[0x00] = 1 << 4;
    state.bp[0x20] = 342 | (342 << 12);
    state.bp[0x21] = (342 + 479) | ((342 + 639) << 12);
    state.bp[0x59] = (342 >> 1) | ((342 >> 1) << 10);
    // TEV stage 0: pass RASC (d=10) and RASA (d=5) directly to PREV, identity swap table 0.
    state.bp[0xC0] = (15 << 12) | (15 << 8) | (15 << 4) | 10 | (1 << 19);
    state.bp[0xC1] = (7 << 13) | (7 << 10) | (7 << 7) | (5 << 4) | (1 << 19);
    state.bp[0x28] = 0; // stage 0 RASC = COLOR0A0
    state.bp[0xF6] = 1 << 2;
    state.bp[0xF7] = 2 | (3 << 2);
    // Depth test LEQUAL (3), depth enable (1), depth update (1).
    state.bp[0x40] = 1 | (3 << 1) | (1 << 4);
    // Blend off, color + alpha writes on.
    state.bp[0x41] = (1 << 3) | (1 << 4);
    // Early-Z before texture (bit 6 = 1).
    state.bp[0x43] = 1 << 6;
    // Alpha compare: alpha >= 128 AND alpha >= 128 (comp0=6 GEQUAL, comp1=6 GEQUAL, op=0 AND).
    state.bp[0xF3] = 128 | (128 << 8) | (6 << 16) | (6 << 19);

    let mut list = Vec::new();
    let push_tri = |buf: &mut Vec<u8>, z: f32, rgba: [u8; 4]| {
        buf.push(0x90); // GX_DRAW_TRIANGLES, VAT 0
        buf.extend(3u16.to_be_bytes());
        for [x, y] in [[-0.5f32, -0.5], [0.5, -0.5], [0.0, 0.5]] {
            buf.extend(x.to_be_bytes());
            buf.extend(y.to_be_bytes());
            buf.extend(z.to_be_bytes());
            buf.extend(rgba);
        }
    };
    // In GX clip space z in [-1, 0], -1 is near (screen z = 0) and 0 is far (screen z = max).
    // Prim 1 (far, z = -0.2): red, alpha = 255 (passes alpha test).
    push_tri(&mut list, -0.2, [255, 0, 0, 255]);
    // Prim 2 (near, z = -0.8): blue, alpha = 0 (fails alpha test, writes early depth).
    push_tri(&mut list, -0.8, [0, 0, 255, 0]);
    list.resize(list.len().next_multiple_of(32), 0);

    let mem = Flat(Vec::new());
    let mesh = Arc::new(Mesh::decode(&state.cp, &list, &mem).expect("decoded mesh"));
    assert_eq!(mesh.runs.len(), 1, "merged runs should coalesce");
    assert_eq!(
        mesh.prim_runs.len(),
        2,
        "prim_runs should keep both primitives"
    );

    // Draw via exact FIFO (two separate primitives).
    exact.clear_efb(&state);
    let mut fifo = Vec::new();
    fifo.extend_from_slice(&list);
    // Feed each primitive directly through draw_timed via Sink/Decoder.
    let layout = vertex::layout(&state.cp, 0);
    let mut at = 0;
    while at < list.len() && list[at] == 0x90 {
        let count = u16::from_be_bytes([list[at + 1], list[at + 2]]);
        let len = 3 + usize::from(count) * vertex::stream_size(&layout) as usize;
        let d = melee_gx::Draw {
            primitive: 0x90,
            vat: 0,
            count,
            layout: &layout,
            data: &list[at + 3..at + len],
            fetched: false,
        };
        exact.draw_timed(&state, &d, &mem);
        at += len;
    }
    exact.flush();
    let exact_px = exact.read_efb();

    // Draw via fast GPU mesh path.
    fast.clear_efb(&state);
    fast.draw_mesh(&state, &mesh, &mem);
    fast.flush();
    let fast_px = fast.read_efb();

    let center = ((240 * crate::EFB_WIDTH + 320) * 4) as usize;
    assert_eq!(
        &exact_px[center..center + 3],
        &[255, 0, 0],
        "exact FIFO must keep far red primitive"
    );
    assert_eq!(
        &fast_px[center..center + 3],
        &exact_px[center..center + 3],
        "fast GPU mesh must match exact FIFO on two-pass early-Z overlapping primitives"
    );

    // Also verify the serial F2 path (`gpu_transforms = false`) and threaded F2 path (`Threaded`
    // with `gpu_transforms = false`) match Exact FIFO on the same two-pass early-Z mesh.
    let Some(mut serial_f2) = crate::testing::renderer() else {
        return;
    };
    serial_f2.clear_efb(&state);
    serial_f2.draw_mesh(&state, &mesh, &mem);
    serial_f2.flush();
    let serial_f2_px = serial_f2.read_efb();
    assert_eq!(
        &serial_f2_px[center..center + 3],
        &[255, 0, 0],
        "serial F2 draw_mesh must match exact FIFO on two-pass early-Z overlapping primitives"
    );

    let Some(mut base_threaded) = crate::testing::renderer() else {
        return;
    };
    base_threaded.clear_efb(&state);
    let mut threaded_f2 = crate::Threaded::spawn_synced(base_threaded);
    state.track_changes();
    threaded_f2.draw_mesh(&state, &mesh, &mem);
    threaded_f2.send_now();
    let mut back = threaded_f2.into_renderer();
    back.flush();
    let threaded_f2_px = back.read_efb();
    assert_eq!(
        &threaded_f2_px[center..center + 3],
        &[255, 0, 0],
        "threaded F2 Packet::Mesh must match exact FIFO on two-pass early-Z overlapping primitives"
    );

    // Mixed unlike primitives (triangle followed by a line across the center): `prim_runs` is
    // empty because `runs` already has 2 distinct primitive runs, yet both serial F2 and threaded
    // F2 must still emit per-run boundaries for two-pass early-Z draws.
    let mut mixed_list = Vec::new();
    push_tri(&mut mixed_list, -0.2, [255, 0, 0, 255]);
    mixed_list.push(0xA8); // GX_DRAW_LINES, VAT 0
    mixed_list.extend(2u16.to_be_bytes());
    for [x, y] in [[-0.5f32, 0.0], [0.5, 0.0]] {
        mixed_list.extend(x.to_be_bytes());
        mixed_list.extend(y.to_be_bytes());
        mixed_list.extend((-0.8f32).to_be_bytes());
        mixed_list.extend([0u8, 0, 255, 0]);
    }
    mixed_list.resize(mixed_list.len().next_multiple_of(32), 0);
    // Thick line (width 24 in 1/6px units = 4px) so it reliably covers the center pixel.
    state.bp[0x22] = 24;
    let mixed_mesh = Arc::new(Mesh::decode(&state.cp, &mixed_list, &mem).expect("mixed mesh"));
    assert_eq!(mixed_mesh.runs.len(), 2);
    assert!(mixed_mesh.prim_runs.is_empty());

    serial_f2.clear_efb(&state);
    serial_f2.draw_mesh(&state, &mixed_mesh, &mem);
    serial_f2.flush();
    assert_eq!(
        &serial_f2.read_efb()[center..center + 3],
        &[255, 0, 0],
        "serial F2 must split unlike-primitive two-pass early-Z runs even when prim_runs is empty"
    );

    let Some(mut base_mixed_threaded) = crate::testing::renderer() else {
        return;
    };
    base_mixed_threaded.clear_efb(&state);
    let mut mixed_threaded = crate::Threaded::spawn_synced(base_mixed_threaded);
    state.track_changes();
    mixed_threaded.draw_mesh(&state, &mixed_mesh, &mem);
    mixed_threaded.send_now();
    let mut back_mixed = mixed_threaded.into_renderer();
    back_mixed.flush();
    assert_eq!(
        &back_mixed.read_efb()[center..center + 3],
        &[255, 0, 0],
        "threaded F2 must split unlike-primitive two-pass early-Z runs even when prim_runs is empty"
    );
    state.bp[0x22] = 0;

    // Trigger GPU-to-GPU pool compaction with dead meshes uploaded FIRST (so the surviving mesh
    // starts at a nonzero offset and is remapped to 0), verify cached bind groups are cleared so
    // old pools are released immediately, and verify empty-survivor compaction works too.
    let Some(mut compact) = crate::testing::renderer() else {
        return;
    };
    compact.gpu_transforms = true;
    let mut temps = Vec::new();
    for _ in 0..4 {
        let temp = Arc::new((*mesh).clone());
        compact.draw_mesh(&state, &temp, &mem);
        temps.push(temp);
    }
    compact.draw_mesh(&state, &mesh, &mem);
    compact.flush_unresolved();
    let uploaded_before = compact.gpu_meshes.as_ref().unwrap().uploaded;
    drop(temps);
    compact.frame = 60;
    compact
        .gpu_meshes
        .as_mut()
        .unwrap()
        .end_frame(&compact.device, &compact.queue, 60);
    let gm = compact.gpu_meshes.as_ref().unwrap();
    assert_eq!(
        gm.uploaded, uploaded_before,
        "GPU-to-GPU compaction must not re-upload surviving meshes"
    );
    assert_eq!(gm.resident_count(), 1);
    assert!(
        !gm.has_cached_groups(),
        "compaction must clear cached bind groups so old pools are released"
    );
    compact.clear_efb(&state);
    compact.draw_mesh(&state, &mesh, &mem);
    compact.flush();
    let after_compact = compact.read_efb();
    assert_eq!(
        &after_compact[center..center + 3],
        &[255, 0, 0],
        "surviving mesh must render identically after nonzero-to-zero GPU-to-GPU compaction"
    );
    // Drop the last mesh (and `fast`, which also holds a reference in its own pool) and compact
    // empty survivors back to minimum pool size cleanly.
    drop(fast);
    drop(mesh);
    compact.frame = 120;
    compact
        .gpu_meshes
        .as_mut()
        .unwrap()
        .end_frame(&compact.device, &compact.queue, 120);
    let gm = compact.gpu_meshes.as_ref().unwrap();
    assert_eq!(gm.resident_count(), 0);
    assert!(!gm.has_cached_groups());
}

#[test]
fn strict_less_early_z_writes_depth_on_alpha_fail_and_rejects_coplanar() {
    use melee_gx::vertex;

    let Some(mut exact) = crate::testing::renderer() else {
        return;
    };
    let Some(mut fast) = crate::testing::renderer() else {
        return;
    };
    fast.gpu_transforms = true;

    let mut state = melee_gx::State::new();
    state.bp[0x4F] = 0xFF00;
    state.bp[0x50] = 0x0000;
    state.bp[0x51] = 0xFF_FFFF;
    state.cp[vertex::VCD_LO as usize] = (1 << 9) | (1 << 13);
    state.cp[vertex::VAT_A as usize] = 1 | (4 << 1) | (1 << 13) | (5 << 14);
    state.xf[0] = 1.0f32.to_bits();
    state.xf[5] = 1.0f32.to_bits();
    state.xf[10] = 1.0f32.to_bits();
    state.xf[0x1020] = 1.0f32.to_bits();
    state.xf[0x1022] = 1.0f32.to_bits();
    state.xf[0x1024] = 1.0f32.to_bits();
    state.xf[0x1025] = 0.0f32.to_bits();
    state.xf[0x1026] = 1;
    state.xf[0x101A] = 320.0f32.to_bits();
    state.xf[0x101B] = (-240.0f32).to_bits();
    state.xf[0x101C] = 16_777_215.0f32.to_bits();
    state.xf[0x101D] = (320.0f32 + 342.0).to_bits();
    state.xf[0x101E] = (240.0f32 + 342.0).to_bits();
    state.xf[0x101F] = 16_777_215.0f32.to_bits();
    state.xf[0x1009] = 1;
    state.xf[0x100E] = 1;
    state.xf[0x1010] = 1;
    state.bp[0x00] = 1 << 4;
    state.bp[0x20] = 342 | (342 << 12);
    state.bp[0x21] = (342 + 479) | ((342 + 639) << 12);
    state.bp[0x59] = (342 >> 1) | ((342 >> 1) << 10);
    state.bp[0xC0] = (15 << 12) | (15 << 8) | (15 << 4) | 10 | (1 << 19);
    state.bp[0xC1] = (7 << 13) | (7 << 10) | (7 << 7) | (5 << 4) | (1 << 19);
    state.bp[0x28] = 0;
    state.bp[0xF6] = 1 << 2;
    state.bp[0xF7] = 2 | (3 << 2);
    // Depth test LESS (1), depth enable (1), depth update (1).
    state.bp[0x40] = 1 | (1 << 1) | (1 << 4);
    state.bp[0x41] = (1 << 3) | (1 << 4);
    // Early-Z before texture (bit 6 = 1).
    state.bp[0x43] = 1 << 6;
    // Alpha compare: alpha >= 128 AND alpha >= 128.
    state.bp[0xF3] = 128 | (128 << 8) | (6 << 16) | (6 << 19);

    let make_tri = |x0: f32, x1: f32, z: f32, rgba: [u8; 4]| -> Vec<u8> {
        let mut buf = Vec::new();
        buf.push(0x90);
        buf.extend(3u16.to_be_bytes());
        let xm = (x0 + x1) * 0.5;
        for [x, y] in [[x0, -0.5f32], [x1, -0.5], [xm, 0.5]] {
            buf.extend(x.to_be_bytes());
            buf.extend(y.to_be_bytes());
            buf.extend(z.to_be_bytes());
            buf.extend(rgba);
        }
        buf.resize(buf.len().next_multiple_of(32), 0);
        buf
    };

    // Left half [-0.9, -0.1]:
    // 1) Base opaque red at z = -0.25 (farther)
    // 2) Early-Z LESS + alpha-fail green at z = -0.75 (nearer) -> writes depth -0.75, no color
    // 3) Opaque yellow at z = -0.50 (middle) -> must be OCCLUDED by (2)'s depth write -> stays RED!
    // Right half [0.1, 0.9]:
    // 1) Base opaque red at z = -0.25
    // 2) Early-Z LESS + alpha-pass blue at z = -0.25 (coplanar) -> must be REJECTED -> stays RED!
    let d1_left = make_tri(-0.9, -0.1, -0.25, [255, 0, 0, 255]);
    let d2_left = make_tri(-0.9, -0.1, -0.75, [0, 255, 0, 0]);
    let d3_left = make_tri(-0.9, -0.1, -0.50, [255, 255, 0, 255]);
    let d1_right = make_tri(0.1, 0.9, -0.25, [255, 0, 0, 255]);
    let d2_right = make_tri(0.1, 0.9, -0.25, [0, 0, 255, 255]);

    let mem = Flat(Vec::new());
    let layout = vertex::layout(&state.cp, 0);
    let draw_exact = |r: &mut crate::Renderer, s: &melee_gx::State, list: &[u8]| {
        let count = u16::from_be_bytes([list[1], list[2]]);
        let len = 3 + usize::from(count) * vertex::stream_size(&layout) as usize;
        let d = melee_gx::Draw {
            primitive: 0x90,
            vat: 0,
            count,
            layout: &layout,
            data: &list[3..len],
            fetched: false,
        };
        r.draw_timed(s, &d, &mem);
    };

    let meshes: Vec<Arc<Mesh>> = [&d1_left, &d2_left, &d3_left, &d1_right, &d2_right]
        .into_iter()
        .map(|l| Arc::new(Mesh::decode(&state.cp, l, &mem).expect("decoded mesh")))
        .collect();

    exact.clear_efb(&state);
    for l in [&d1_left, &d2_left, &d3_left, &d1_right, &d2_right] {
        draw_exact(&mut exact, &state, l);
    }
    exact.flush();
    let exact_px = exact.read_efb();

    fast.clear_efb(&state);
    for m in &meshes {
        fast.draw_mesh(&state, m, &mem);
    }
    fast.flush();
    let fast_px = fast.read_efb();

    // Sample interior of left triangle (x = 160, y = 240) and right triangle (x = 480, y = 240).
    let left_px = ((240 * crate::EFB_WIDTH + 160) * 4) as usize;
    let right_px = ((240 * crate::EFB_WIDTH + 480) * 4) as usize;
    assert_eq!(
        &exact_px[left_px..left_px + 3],
        &[255, 0, 0],
        "exact LESS early-Z alpha-fail must write depth and occlude later middle triangle"
    );
    assert_eq!(
        &exact_px[right_px..right_px + 3],
        &[255, 0, 0],
        "exact LESS early-Z must reject coplanar alpha-passing triangle"
    );
    assert_eq!(
        &fast_px[left_px..left_px + 3],
        &exact_px[left_px..left_px + 3],
        "fast LESS early-Z alpha-fail depth write must match exact"
    );
    assert_eq!(
        &fast_px[right_px..right_px + 3],
        &exact_px[right_px..right_px + 3],
        "fast LESS early-Z coplanar reject must match exact"
    );

    // Single-command intra-draw occlusion: near alpha-passing red triangle followed by far
    // alpha-passing yellow triangle in ONE GX_TRIANGLES command under strict LESS early-Z must
    // keep the near red triangle on both Exact and Fast.
    let mut single_cmd = Vec::new();
    single_cmd.push(0x90);
    single_cmd.extend(6u16.to_be_bytes());
    for (z, rgba) in [(-0.75f32, [255u8, 0, 0, 255]), (-0.25, [255, 255, 0, 255])] {
        for [x, y] in [[-0.5f32, -0.5], [0.5, -0.5], [0.0, 0.5]] {
            single_cmd.extend(x.to_be_bytes());
            single_cmd.extend(y.to_be_bytes());
            single_cmd.extend(z.to_be_bytes());
            single_cmd.extend(rgba);
        }
    }
    single_cmd.resize(single_cmd.len().next_multiple_of(32), 0);
    let single_mesh = Arc::new(Mesh::decode(&state.cp, &single_cmd, &mem).expect("decoded mesh"));

    exact.clear_efb(&state);
    draw_exact(&mut exact, &state, &single_cmd);
    exact.flush();
    let exact_intra = exact.read_efb();

    fast.clear_efb(&state);
    fast.draw_mesh(&state, &single_mesh, &mem);
    fast.flush();
    let fast_intra = fast.read_efb();

    let center_px = ((240 * crate::EFB_WIDTH + 320) * 4) as usize;
    assert_eq!(
        &exact_intra[center_px..center_px + 3],
        &[255, 0, 0],
        "exact strict LESS early-Z must preserve intra-draw occlusion within one GX_TRIANGLES command"
    );
    assert_eq!(
        &fast_intra[center_px..center_px + 3],
        &[255, 0, 0],
        "fast strict LESS early-Z must preserve intra-draw occlusion within one GX_TRIANGLES command"
    );

    // Single-command alpha-fail-first occlusion: near alpha-failing green triangle (alpha = 0)
    // followed by far alpha-passing yellow triangle (alpha = 255) in ONE GX_TRIANGLES command
    // under strict LESS early-Z must write the nearer depth first and occlude the yellow triangle.
    let mut alpha_fail_first = Vec::new();
    alpha_fail_first.push(0x90);
    alpha_fail_first.extend(6u16.to_be_bytes());
    for (z, rgba) in [(-0.75f32, [0u8, 255, 0, 0]), (-0.25, [255, 255, 0, 255])] {
        for [x, y] in [[-0.5f32, -0.5], [0.5, -0.5], [0.0, 0.5]] {
            alpha_fail_first.extend(x.to_be_bytes());
            alpha_fail_first.extend(y.to_be_bytes());
            alpha_fail_first.extend(z.to_be_bytes());
            alpha_fail_first.extend(rgba);
        }
    }
    alpha_fail_first.resize(alpha_fail_first.len().next_multiple_of(32), 0);
    let aff_mesh =
        Arc::new(Mesh::decode(&state.cp, &alpha_fail_first, &mem).expect("decoded mesh"));

    exact.clear_efb(&state);
    draw_exact(&mut exact, &state, &alpha_fail_first);
    exact.flush();
    let exact_aff = exact.read_efb();

    fast.clear_efb(&state);
    fast.draw_mesh(&state, &aff_mesh, &mem);
    fast.flush();
    let fast_aff = fast.read_efb();

    assert_eq!(
        &exact_aff[center_px..center_px + 3],
        &[0, 0, 0],
        "exact strict LESS early-Z must let an earlier alpha-failing triangle occlude a later farther triangle in the same draw"
    );
    assert_eq!(
        &fast_aff[center_px..center_px + 3],
        &[0, 0, 0],
        "fast strict LESS early-Z must let an earlier alpha-failing triangle occlude a later farther triangle in the same draw"
    );
}
