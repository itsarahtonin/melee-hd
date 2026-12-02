// SPDX-License-Identifier: GPL-3.0-or-later

//! Anisotropic filtering (the player's Texture filtering): the choices, what the draws'
//! uniforms carry, and what gx.wgsl samples with it. A texture whose levels are each one color
//! shows which level a pixel sampled: on a surface whose footprint is 8 texels long and 1 wide,
//! GX takes level 3, and each doubling of the samples one level finer, down to level 0 at 8.
//! Skips without a GPU adapter, or on a software one.

use melee_gx::State;

use crate::tev_tests::{Rng, draw, quad, renderer, state, textures};
use crate::{Anisotropy, EFB_WIDTH, GpuVertex, MODE_DRAW, Renderer, TevMode};

/// The choices are off, 2, 4, 8 and 16; anything else is the largest not above it.
#[test]
fn the_choices_and_their_samples() {
    let samples: Vec<u32> = Anisotropy::CHOICES.iter().map(|a| a.samples()).collect();
    assert_eq!(samples, [1, 2, 4, 8, 16]);
    assert_eq!(Anisotropy::default().samples(), 1);
    assert!(Anisotropy::default().is_off() && Anisotropy::OFF.is_off());
    assert_eq!(Anisotropy::new(0), Anisotropy::OFF);
    assert_eq!(Anisotropy::new(3), Anisotropy::new(2));
    assert_eq!(Anisotropy::new(15).samples(), 8);
    assert_eq!(Anisotropy::new(99).samples(), 16);
    assert!(!Anisotropy::new(2).is_off());
}

/// The uniforms' filtering word: 0 when off, as every draw's was before the setting existed, and
/// the samples when on, set directly or through the shared setting the player changes.
#[test]
fn the_uniforms_carry_the_setting() {
    let Some(mut r) = renderer() else {
        return;
    };
    let word = |r: &mut Renderer| {
        let u = Renderer::uniforms_of(&State::new(), [1; 8], [MODE_DRAW, 0, 0, 0]);
        let at = r.push_uniforms(&u) as usize;
        let size = std::mem::size_of::<crate::Uniforms>();
        let pushed: crate::Uniforms = bytemuck::pod_read_unaligned(&r.uniforms[at..at + size]);
        pushed.filtering
    };
    assert_eq!(word(&mut r), [0; 4]);
    r.set_anisotropy(Anisotropy::new(16));
    assert_eq!(word(&mut r), [16, 0, 0, 0]);
    let shared = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(4));
    r.share_anisotropy(shared.clone());
    assert_eq!(word(&mut r), [4, 0, 0, 0]);
    shared.store(1, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(word(&mut r), [0; 4]);
    assert_eq!(r.anisotropy(), Anisotropy::OFF);
}

/// Each level's color.
const LEVEL_COLORS: [[u8; 4]; 7] = [
    [255, 0, 0, 255],
    [0, 255, 0, 255],
    [0, 0, 255, 255],
    [255, 255, 0, 255],
    [0, 255, 255, 255],
    [255, 0, 255, 255],
    [255, 255, 255, 255],
];

/// One stage drawing texture map 0's color, opaque, with map 0 a 64 by 64 texture of 7 levels
/// repeating, filtered linearly (`min_linear`) or nearest as it shrinks, its levels nearest.
fn level_state(min_linear: bool) -> State {
    let mut s = State::new();
    s.bp[0x00] = 1;
    // Stage 0: map 0, coordinate 0, enabled, no color channel.
    s.bp[0x28] = 1 << 6 | 7 << 7;
    // Color: d = the texture's; alpha: d = konstant 0 (255); clamped.
    s.bp[0xC0] = 15 << 12 | 15 << 8 | 15 << 4 | 8 | 1 << 19;
    s.bp[0xC1] = 7 << 13 | 7 << 10 | 7 << 7 | 6 << 4 | 1 << 19;
    // Swap table 0 as it is.
    s.bp[0xF6] = 1 << 2;
    s.bp[0xF7] = 2 | 3 << 2;
    // The alpha test always passes.
    s.bp[0xF3] = 7 << 16 | 7 << 19;
    // Map 0: repeat, magnified linear, levels nearest, shrunk linear or nearest; levels 0 to 6.
    s.bp[0x80] = 1 | 1 << 2 | 1 << 4 | 1 << 5 | u32::from(min_linear) << 7;
    s.bp[0x84] = (6 * 16) << 8;
    s.bp[0x88] = 63 | 63 << 10;
    s
}

/// A quad over the middle of the EFB whose texture coordinates (all eight) change by `per_x`
/// texels a pixel across and `per_y` down.
pub(crate) fn level_quad(per_x: f32, per_y: f32) -> [GpuVertex; 6] {
    let (w, h) = (320.0, 264.0);
    let corner = |x: f32, y: f32, s: f32, t: f32| {
        let mut v = GpuVertex::zeroed();
        v.pos = [x, y, 0.5, 1.0];
        v.c0 = [255; 4];
        v.c1 = [255; 4];
        v.tex = [[s, t, 1.0]; 8];
        v
    };
    let a = corner(-0.5, 0.5, 0.0, 0.0);
    let b = corner(0.5, 0.5, w * per_x, 0.0);
    let c = corner(0.5, -0.5, w * per_x, h * per_y);
    let d = corner(-0.5, -0.5, 0.0, h * per_y);
    [a, b, c, a, c, d]
}

/// The color drawn at the EFB's middle with `a`, by the uber shader and by the specialized one
/// (which must agree).
fn drawn(r: &mut Renderer, s: &State, vs: &[GpuVertex], a: Anisotropy) -> [u8; 4] {
    let levels: Vec<Vec<u8>> = (0..7)
        .map(|l| {
            let side = 64usize >> l;
            LEVEL_COLORS[l].repeat(side * side)
        })
        .collect();
    let id = r.add_texture(64, 64, &levels);
    let (ids, counts) = ([id; 8], [7; 8]);
    r.set_anisotropy(a);
    let mut colors = Vec::new();
    for mode in [TevMode::Off, TevMode::Sync] {
        let (efb, _) = draw(r, s, vs, ids, counts, MODE_DRAW, mode);
        let at = (264 * EFB_WIDTH as usize + 320) * 4;
        colors.push([efb[at], efb[at + 1], efb[at + 2], efb[at + 3]]);
    }
    assert_eq!(
        colors[0], colors[1],
        "the specialized shader drew otherwise"
    );
    colors[0]
}

/// The level sampled on a footprint 8 texels long and 1 wide: GX's level 3 off, then one finer
/// for each doubling of the samples, down to level 0 at 8 and 16 (which take 8: the footprint's
/// length over its width).
#[test]
fn more_samples_take_finer_levels_along_a_long_footprint() {
    let Some(mut r) = renderer() else {
        return;
    };
    for (per_x, per_y) in [(1.0, 8.0), (8.0, 1.0)] {
        let s = level_state(true);
        let vs = level_quad(per_x, per_y);
        for (a, level) in Anisotropy::CHOICES.into_iter().zip([3, 2, 1, 0, 0]) {
            assert_eq!(
                drawn(&mut r, &s, &vs, a)[..3],
                LEVEL_COLORS[level][..3],
                "{a:?} along ({per_x}, {per_y})"
            );
        }
    }
}

/// GX's own sampling wherever filtering doesn't apply: a texture shrunk nearest, and a
/// footprint as wide as it's long.
#[test]
fn nearest_textures_and_square_footprints_sample_as_gx() {
    let Some(mut r) = renderer() else {
        return;
    };
    let cases = [
        (level_state(false), level_quad(1.0, 8.0), 3),
        (level_state(true), level_quad(8.0, 8.0), 3),
        (level_state(true), level_quad(2.0, 2.0), 1),
    ];
    for (s, vs, level) in cases {
        for a in Anisotropy::CHOICES {
            assert_eq!(
                drawn(&mut r, &s, &vs, a)[..3],
                LEVEL_COLORS[level][..3],
                "{a:?}"
            );
        }
    }
}

/// With anisotropic filtering on, the specialized shaders draw as the uber shader, bit for bit,
/// on random configurations (`tev_tests`' check, with 16 samples).
#[test]
fn specialized_shaders_filter_as_the_uber_shader() {
    let Some(mut r) = renderer() else {
        return;
    };
    if crate::needs::serial(&r.device) {
        eprintln!("skipped: GL draws no specialized shader (`TevMode::for_device`)");
        return;
    }
    let mut rng = Rng(0x4F1B_BCDC_BFA5_3E0B);
    let (ids, levels) = textures(&mut r, &mut rng);
    r.set_anisotropy(Anisotropy::new(16));
    for i in 0..24 {
        let s = state(&mut rng);
        let vs = quad(&mut rng);
        let uber = draw(&mut r, &s, &vs, ids, levels, MODE_DRAW, TevMode::Off);
        let special = draw(&mut r, &s, &vs, ids, levels, MODE_DRAW, TevMode::Sync);
        assert!(
            uber == special,
            "config {i}: the specialized shader drew otherwise"
        );
    }
}

/// Toggling anisotropic filtering live on a renderer using material records (the fast renderer's
/// path) switches its specialized shaders between the aniso-off and aniso-on variants without
/// leaving duplicate entries in the saved specialized list.
#[test]
fn toggling_anisotropy_live_updates_material_records_and_keeps_saved_keys_unique() {
    let Some(mut r) = renderer() else {
        return;
    };
    if crate::needs::serial(&r.device) {
        eprintln!("skipped: GL draws no specialized shader (`TevMode::for_device`)");
        return;
    }
    r.material_records = true;
    r.tev.mode = TevMode::Sync;

    // 64x64 RGBA8 texture in guest memory with 7 mip levels, each a distinct LEVEL_COLORS color.
    let addr = 0x0010_0000u32;
    let mut mem_bytes = Vec::new();
    for (l, c) in LEVEL_COLORS.iter().enumerate() {
        let side = 64usize >> l;
        // RGBA8 tiles are 4x4 (64 bytes per tile: 32 bytes AR, 32 bytes GB).
        let tx = side.div_ceil(4);
        let ty = side.div_ceil(4);
        for _ in 0..tx * ty {
            for _ in 0..16 {
                mem_bytes.push(c[3]);
                mem_bytes.push(c[0]);
            }
            for _ in 0..16 {
                mem_bytes.push(c[1]);
                mem_bytes.push(c[2]);
            }
        }
    }
    struct Mem(u32, Vec<u8>);
    impl melee_gx::Memory for Mem {
        fn read(&self, a: u32, dst: &mut [u8]) {
            dst.fill(0);
            if let Some(off) = a.checked_sub(self.0) {
                let off = off as usize;
                if off < self.1.len() {
                    let n = dst.len().min(self.1.len() - off);
                    dst[..n].copy_from_slice(&self.1[off..off + n]);
                }
            }
        }
    }
    let mem = Mem(addr, mem_bytes);

    let mut s = level_state(true);
    // RGBA8 format (6), 64x64, address `addr`, 7 levels.
    s.bp[0x88] = 63 | 63 << 10 | 6 << 20;
    s.bp[0x94] = addr >> 5;
    // Viewport and scissor covering the EFB.
    s.bp[0x20] = 0;
    s.bp[0x21] = (crate::EFB_WIDTH - 1) << 12 | (crate::EFB_HEIGHT - 1);
    s.bp[0x40] = 0x17;
    s.bp[0x41] = 1 << 3 | 1 << 4;
    s.bp[0x43] = 0;
    let vs = level_quad(1.0, 8.0);
    let draw_mat = |r: &mut Renderer, a: Anisotropy| -> [u8; 4] {
        r.set_anisotropy(a);
        r.pending_clear = crate::PendingClear {
            color: Some([0; 4]),
            depth: Some(0xFF_FFFF),
        };
        let first = r.indices.len() as u32;
        r.push_in_order(&vs, 1);
        let g = crate::Geometry {
            first,
            count: vs.len() as u32,
            vertices: Default::default(),
        };
        r.push_material_draw(
            &s,
            1,
            [0, 0, crate::EFB_WIDTH, crate::EFB_HEIGHT],
            &[g],
            &mem,
        );
        r.flush();
        let efb = r.read_efb();
        let at = (264 * EFB_WIDTH as usize + 320) * 4;
        [efb[at], efb[at + 1], efb[at + 2], efb[at + 3]]
    };

    assert_eq!(draw_mat(&mut r, Anisotropy::OFF)[..3], LEVEL_COLORS[3][..3]);
    assert_eq!(
        draw_mat(&mut r, Anisotropy::new(16))[..3],
        LEVEL_COLORS[0][..3]
    );
    assert_eq!(draw_mat(&mut r, Anisotropy::OFF)[..3], LEVEL_COLORS[3][..3]);

    let keys = r.specialized_keys();
    let unique: std::collections::HashSet<&Vec<u32>> = keys.iter().collect();
    assert_eq!(
        keys.len(),
        unique.len(),
        "saved specialized keys duplicated after toggling anisotropy"
    );
}
