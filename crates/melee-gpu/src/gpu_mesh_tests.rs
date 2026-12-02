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
