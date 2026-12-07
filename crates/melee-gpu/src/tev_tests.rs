// SPDX-License-Identifier: GPL-3.0-or-later

//! Checks the specialized TEV shaders against the uber shader: random configurations (stages,
//! inputs, operations, swaps, konstants, indirect stages, texture modes, alpha tests, fog, z
//! textures, EFB formats) with random data, drawn with each, must leave the EFB's color and
//! depth bit for bit the same. Skips without a GPU adapter, or on a software one.

use melee_gx::State;

use crate::{
    EFB_HEIGHT, EFB_WIDTH, GpuVertex, MODE_DEPTH_ONLY, MODE_DRAW, PendingClear, PipelineKey,
    Renderer, SharedSpecialized, TevMode,
    tev::{self, HELD_AT_MOST},
};

pub(crate) struct Rng(pub(crate) u64);

impl Rng {
    pub(crate) fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) as u32
    }

    pub(crate) fn below(&mut self, n: u32) -> u32 {
        self.next() % n
    }

    fn unit(&mut self) -> f32 {
        self.next() as f32 / u32::MAX as f32
    }
}

pub(crate) fn renderer() -> Option<Renderer> {
    let (device, queue) = crate::testing::device(crate::testing::FeatureSet::Plain)?;
    Some(Renderer::with_device(device, queue))
}

/// The textures' sizes, as the maps' image registers name them.
const SIZES: [(u32, u32); 8] = [
    (16, 16),
    (8, 32),
    (32, 8),
    (4, 4),
    (64, 64),
    (16, 8),
    (1, 1),
    (32, 32),
];

/// Random textures, the larger with mip levels.
pub(crate) fn textures(r: &mut Renderer, rng: &mut Rng) -> ([u32; 8], [u32; 8]) {
    let mut ids = [0; 8];
    let mut levels = [1; 8];
    for (map, &(w, h)) in SIZES.iter().enumerate() {
        let n = if w >= 16 && h >= 8 { 3 } else { 1 };
        let data: Vec<Vec<u8>> = (0..n)
            .map(|l| {
                let (lw, lh) = (((w - 1) >> l) + 1, ((h - 1) >> l) + 1);
                (0..lw * lh * 4).map(|_| rng.next() as u8).collect()
            })
            .collect();
        ids[map] = r.add_texture(w, h, &data);
        levels[map] = n;
    }
    (ids, levels)
}

/// A random configuration, with random data in the registers beside it.
pub(crate) fn state(rng: &mut Rng) -> State {
    let mut s = State::new();
    let ntex = 1 + rng.below(8);
    let nstages = rng.below(8);
    let nind = if rng.below(4) == 0 { rng.below(3) } else { 0 };
    s.bp[0x00] = ntex | nstages << 10 | nind << 16;
    // Indirect matrices, stages, scales and orders.
    for r in 0x06..=0x0E {
        s.bp[r] = rng.next() & 0xFF_FFFF;
    }
    for n in 0..16 {
        // Mostly no indirect texturing, as in the game.
        s.bp[0x10 + n] = if rng.below(3) == 0 {
            rng.next() & 0x1F_FFFF
        } else {
            0
        };
    }
    for r in 0x25..=0x27 {
        s.bp[r] = rng.next() & 0xFF_FFFF;
    }
    for r in 0x28..=0x2F {
        s.bp[r] = rng.next() & 0xFF_FFFF;
    }
    s.bp[0x41] = rng.next() & 0xFFFF;
    s.bp[0x42] = rng.next() & 0x1FF;
    s.bp[0x43] = rng.below(2) | rng.below(2) << 6;
    for (map, &(w, h)) in SIZES.iter().enumerate() {
        let at = (map & 3) + if map >= 4 { 0x20 } else { 0 };
        s.bp[0x80 + at] = rng.next() & 0x1_FFFF;
        s.bp[0x84 + at] = rng.below(64) | (rng.below(96) + 16) << 8;
        s.bp[0x88 + at] = (w - 1) | (h - 1) << 10;
    }
    for r in 0xC0..=0xDF {
        s.bp[r] = rng.next() & 0xFF_FFFF;
    }
    // Fog: A (0.5 to 4) and C (-1 to 1) as floats (sign 19, exponent 11 to 18, mantissa 0 to
    // 10), and the perspective fog's magnitude (2^23 to 2^24) and shift (at least 1), so its
    // value mostly lies between 0 and 1, where a rounding shows.
    let float = |sign: u32, exp: u32, mantissa: u32| sign << 19 | exp << 11 | mantissa;
    let a = float(0, 126 + rng.below(3), rng.below(2048));
    let c = float(rng.below(2), 120 + rng.below(7), rng.below(2048));
    s.bp[0xEE] = a;
    s.bp[0xEF] = 0x80_0000 | rng.next() & 0x7F_FFFF;
    s.bp[0xF0] = 1 + rng.below(4);
    s.bp[0xF1] = c | rng.below(2) << 20 | rng.below(8) << 21;
    s.bp[0xF2] = rng.next() & 0xFF_FFFF;
    s.bp[0xE8] = rng.next() & 0x7FF;
    for r in 0xE9..=0xED {
        s.bp[r] = rng.next() & 0xFF_FFFF;
    }
    s.bp[0xF3] = rng.next() & 0xFF_FFFF;
    s.bp[0xF4] = rng.next() & 0xFF_FFFF;
    s.bp[0xF5] = rng.below(16);
    for r in 0xF6..=0xFD {
        s.bp[r] = rng.next() & 0xFF_FFFF;
    }
    for i in 0..4 {
        s.color_ra[i] = rng.next() & 0x3F_FFFF;
        s.color_bg[i] = rng.next() & 0x3F_FFFF;
        s.konst_ra[i] = rng.next() & 0x3F_FFFF;
        s.konst_bg[i] = rng.next() & 0x3F_FFFF;
    }
    s
}

/// A quad over part of the EFB with random colors, depths and texture coordinates.
pub(crate) fn quad(rng: &mut Rng) -> [GpuVertex; 6] {
    let scale = 2f32.powi(rng.below(12) as i32 - 3);
    let perspective = rng.below(2) == 0;
    let corner = |rng: &mut Rng, x: f32, y: f32| {
        let mut v = GpuVertex::zeroed();
        v.pos = [x, y, rng.unit(), 1.0];
        v.c0 = (rng.next()).to_le_bytes();
        v.c1 = (rng.next()).to_le_bytes();
        for t in &mut v.tex {
            let q = if perspective {
                0.5 + rng.unit() * 1.5
            } else {
                1.0
            };
            *t = [
                (rng.unit() - 0.3) * 64.0 * scale * q,
                (rng.unit() - 0.3) * 64.0 * scale * q,
                q,
            ];
        }
        v
    };
    let (x0, y0) = (-0.95 + rng.unit() * 0.2, 0.95 - rng.unit() * 0.2);
    let (x1, y1) = (x0 + 1.0 + rng.unit() * 0.8, y0 - 1.0 - rng.unit() * 0.8);
    let a = corner(rng, x0, y0);
    let b = corner(rng, x1, y0);
    let c = corner(rng, x1, y1);
    let d = corner(rng, x0, y1);
    [a, b, c, a, c, d]
}

/// The EFB's depth as stored, read back; nothing on GL, which can't copy a depth texture to a
/// buffer (wgpu's `DEPTH_TEXTURE_AND_BUFFER_COPIES`: the renderers never do, the tests alone read
/// depth that way).
pub(crate) fn read_depth(r: &Renderer) -> Vec<u8> {
    if crate::needs::serial(&r.device) || r.samples > 1 {
        return Vec::new();
    }
    let (width, height) = (EFB_WIDTH, EFB_HEIGHT);
    let row = width * 4;
    let buffer = r.device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: u64::from(row * height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = r.device.create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: r.depth_view.texture(),
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::DepthOnly,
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
    r.queue.submit(encoder);
    r.queue.drain();
    let slice = buffer.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    r.device
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("GPU readback");
    slice.get_mapped_range().expect("mapped").to_vec()
}

/// Draws the quad with the state in `mode` (uber or specialized) on a cleared EFB, and reads
/// back its color and depth.
pub(crate) fn draw(
    r: &mut Renderer,
    s: &State,
    vs: &[GpuVertex],
    ids: [u32; 8],
    levels: [u32; 8],
    draw_mode: u32,
    tev_mode: TevMode,
) -> (Vec<u8>, Vec<u8>) {
    r.tev.mode = tev_mode;
    r.pending_clear = PendingClear {
        color: Some([10, 200, 30, 140]),
        depth: Some(0x80_0000),
    };
    let key = PipelineKey {
        blend: None,
        const_alpha: false,
        write_color: true,
        write_alpha: true,
        depth_compare: Some(7),
        depth_write: true,
        early_z: false,
        vertices: Default::default(),
    };
    let first = r.indices.len() as u32;
    let tg = (s.bp[0x00] & 0xF).min(8) as usize;
    r.push_in_order(vs, tg);
    let mut u = Renderer::uniforms_of(s, levels, [draw_mode, 0, 0, 0]);
    u.depth = [16_777_215.0, 16_777_215.0, 0.0, 0.0];
    u.fog[2] = 320.0;
    let uniform = r.push_uniforms(&u);
    r.pipeline(key);
    r.bind_group(ids);
    let tev = r.specialized(s, key, draw_mode);
    assert_eq!(tev != tev::UBER, tev_mode.specializes());
    r.push_command(crate::Command {
        pipeline: key,
        tev,
        uniform,
        textures: ids,
        texgens: tg as u32,
        first,
        count: vs.len() as u32,
        scissor: [0, 0, EFB_WIDTH, EFB_HEIGHT],
    });
    r.flush();
    (r.read_efb(), read_depth(r))
}

/// [`renderer`] for a test of the specialized shaders made on threads and from lists, or `None`
/// on GL, which makes neither (`TevMode::for_device`).
fn threads_renderer() -> Option<Renderer> {
    let r = renderer()?;
    if crate::needs::serial(&r.device) {
        eprintln!("skipped: GL makes no specialized pipeline, on a thread or from a list");
        return None;
    }
    Some(r)
}

/// Waits until `done`, or panics with `else_` after [`HELD_AT_MOST`].
fn wait_until(else_: &str, mut done: impl FnMut() -> bool) {
    let start = std::time::Instant::now();
    while !done() {
        assert!(start.elapsed() < HELD_AT_MOST, "{else_}");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

fn check(seed: u64, configs: u32) {
    let Some(mut r) = renderer() else {
        eprintln!("skipped: no hardware GPU adapter");
        return;
    };
    if crate::needs::serial(&r.device) {
        // GL draws with the uber shader alone (`TevMode::for_device`): its specialized shaders
        // draw wrong, 13 of these 48 configurations.
        eprintln!("skipped: GL draws no specialized shader");
        return;
    }
    let mut rng = Rng(seed);
    let (ids, levels) = textures(&mut r, &mut rng);
    let mut drawn = 0;
    for i in 0..configs {
        let s = state(&mut rng);
        let vs = quad(&mut rng);
        let mode = if rng.below(6) == 0 {
            MODE_DEPTH_ONLY
        } else {
            MODE_DRAW
        };
        let uber = draw(&mut r, &s, &vs, ids, levels, mode, TevMode::Off);
        let special = draw(&mut r, &s, &vs, ids, levels, mode, TevMode::Sync);
        if let Some(at) = (0..uber.0.len()).find(|&j| uber.0[j] != special.0[j]) {
            let p = at / 4;
            panic!(
                "config {i} (seed {seed}): color differs at ({}, {}): uber {:?}, specialized {:?}\n{}",
                p % EFB_WIDTH as usize,
                p / EFB_WIDTH as usize,
                &uber.0[p * 4..p * 4 + 4],
                &special.0[p * 4..p * 4 + 4],
                tev::Uid::of(&s.bp, mode).source(false, false)
            );
        }
        if let Some(at) = (0..uber.1.len()).find(|&j| uber.1[j] != special.1[j]) {
            let p = at / 4;
            panic!(
                "config {i} (seed {seed}): depth differs at ({}, {})",
                p % EFB_WIDTH as usize,
                p / EFB_WIDTH as usize
            );
        }
        // Something drew: not everything discarded.
        if uber.0.chunks(4).any(|c| c != [10, 200, 30, 140]) {
            drawn += 1;
        }
    }
    let info = r.device.adapter_info();
    eprintln!(
        "{drawn} of {configs} drew; {} pipelines made in {:?}, longest {:?} ({} {:?})",
        r.tev.stats.made, r.tev.stats.compile, r.tev.stats.longest, info.name, info.backend
    );
    assert!(drawn > configs / 4, "only {drawn} of {configs} drew");
}

#[test]
fn specialized_shaders_draw_as_the_uber_shader() {
    check(0x9E37_79B9_7F4A_7C15, 48);
}

/// Same check with a multisampled EFB (`samples = 4`), verifying uber-vs-specialized parity
/// and draw determinism under MSAA across Vulkan and DirectX 12.
#[test]
fn specialized_shaders_draw_as_the_uber_shader_msaa() {
    let Some((device, queue)) = crate::testing::device(crate::testing::FeatureSet::Plain) else {
        eprintln!("skipped: no hardware GPU adapter");
        return;
    };
    if crate::needs::serial(&device) {
        eprintln!("skipped: GL draws one sample a pixel and no specialized shader");
        return;
    }
    let mut r = Renderer::with_device_msaa(device, queue, 1, 4);
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let (ids, levels) = textures(&mut r, &mut rng);
    let mut drawn = 0;
    let configs = 24;
    for i in 0..configs {
        let s = state(&mut rng);
        let vs = quad(&mut rng);
        let mode = if rng.below(6) == 0 {
            MODE_DEPTH_ONLY
        } else {
            MODE_DRAW
        };
        let uber = draw(&mut r, &s, &vs, ids, levels, mode, TevMode::Off);
        let uber2 = draw(&mut r, &s, &vs, ids, levels, mode, TevMode::Off);
        if let Some(at) = (0..uber.0.len()).find(|&j| uber.0[j] != uber2.0[j]) {
            let p = at / 4;
            panic!(
                "msaa config {i}: uber non-deterministic at ({}, {}): {:?} vs {:?}",
                p % EFB_WIDTH as usize,
                p / EFB_WIDTH as usize,
                &uber.0[p * 4..p * 4 + 4],
                &uber2.0[p * 4..p * 4 + 4],
            );
        }
        let special = draw(&mut r, &s, &vs, ids, levels, mode, TevMode::Sync);
        if let Some(at) = (0..uber.0.len()).find(|&j| uber.0[j] != special.0[j]) {
            let p = at / 4;
            panic!(
                "msaa config {i}: color differs at ({}, {}): uber {:?}, specialized {:?}\n{}",
                p % EFB_WIDTH as usize,
                p / EFB_WIDTH as usize,
                &uber.0[p * 4..p * 4 + 4],
                &special.0[p * 4..p * 4 + 4],
                tev::Uid::of(&s.bp, mode).source(false, false)
            );
        }
        if uber.0.chunks(4).any(|c| c != [10, 200, 30, 140]) {
            drawn += 1;
        }
    }
    assert!(drawn > configs / 4, "only {drawn} of {configs} drew");
}

/// Many more configurations (minutes: each specialized pipeline compiles).
#[test]
#[ignore]
fn specialized_shaders_draw_as_the_uber_shader_many() {
    check(0xD1B5_4A32_D192_ED03, 1000);
}

/// Fog range adjustment configurations (130 and 242 of the 1,000-config seed) that caught FXC's
/// float reassociation and FMA differences on DirectX 12 when fog's branches were folded away.
#[test]
fn fog_range_configs_draw_as_the_uber_shader() {
    let Some(mut r) = renderer() else {
        eprintln!("skipped: no hardware GPU adapter");
        return;
    };
    if crate::needs::serial(&r.device) {
        eprintln!("skipped: GL draws no specialized shader");
        return;
    }
    let mut rng = Rng(0xD1B5_4A32_D192_ED03);
    let (ids, levels) = textures(&mut r, &mut rng);
    let mut checked = 0;
    for i in 0..=242 {
        let s = state(&mut rng);
        let vs = quad(&mut rng);
        let mode = if rng.below(6) == 0 {
            MODE_DEPTH_ONLY
        } else {
            MODE_DRAW
        };
        if i == 130 || i == 242 {
            let uber = draw(&mut r, &s, &vs, ids, levels, mode, TevMode::Off);
            let special = draw(&mut r, &s, &vs, ids, levels, mode, TevMode::Sync);
            assert!(
                uber == special,
                "fog range config {i}: specialized shader differed from uber"
            );
            checked += 1;
        }
    }
    assert_eq!(checked, 2);
}

/// Fog-range packing (`GXSetFogRangeAdj`: even in bits 0..12, odd in bits 12..24), screen-center
/// `upper = min(lower + 1, 9)` clamping, and `denom == 0` / `kk == 0.0` / `st.fog.z == 0.0` guards
/// match between the uber shader (`gx.wgsl`) and specialized shaders (`tev_gen.rs`).
#[test]
fn fog_range_packing_and_zero_denom_parity() {
    let Some(mut r) = renderer() else {
        eprintln!("skipped: no hardware GPU adapter");
        return;
    };
    let (ids, levels) = textures(&mut r, &mut Rng(0x1234_5678_9ABC_DEF0));

    let full_quad = |z: f32| {
        let corner = |x: f32, y: f32| {
            let mut v = GpuVertex::zeroed();
            v.pos = [x, y, z, 1.0];
            v.c0 = [0, 0, 0, 255];
            v
        };
        let (a, b, c, d) = (
            corner(-1.0, 1.0),
            corner(1.0, 1.0),
            corner(1.0, -1.0),
            corner(-1.0, -1.0),
        );
        [a, b, c, a, c, d]
    };

    let base_fog_state = || {
        let mut s = State::new();
        s.bp[0x00] = 0; // 1 TEV stage, 0 texgens, 0 indirect
        s.bp[0x28] = 0; // stage 0: ras0, no texture
        // Output ras0 (black) so fog blends cleanly toward white fog color.
        s.bp[0xC0] = 15 << 12 | 15 << 8 | 15 << 4 | 10 | 1 << 19;
        s.bp[0xC1] = 7 << 13 | 7 << 10 | 7 << 7 | 5 << 4 | 1 << 19;
        s.bp[0xF3] = 7 << 16 | 7 << 19; // alpha test always pass
        s.bp[0xF2] = 0xFF_FFFF; // white fog color
        s
    };

    // Case 1: Ortho linear fog with range adjustment; even table entries small (0x040 -> k=0.25),
    // odd entries large (0x400 -> k=4.0), packed per GXSetFogRangeAdj (even in bits 0..12, odd in
    // bits 12..24). At ex=0 (index=0, lower=0), fixed packing uses even entry 0x040 (kk=1.0 ->
    // scale sqrt(2) -> fi ~ 90), whereas swapped packing would read 0x400 (kk=16.0 -> fi ~ 64).
    // At screen center ex=320 (index=9, lower=9), upper clamps to 9 instead of reading BP 0xEE.
    let mut s = base_fog_state();
    // A = 0.5 (f32 bits 0x3F00_0000 -> exp 126, mant 0), C = 0.0, ortho (bit 20 = 1), linear (fsel = 2).
    s.bp[0xEE] = 126 << 11;
    s.bp[0xF1] = (2 << 21) | (1 << 20);
    s.bp[0xE8] = (1 << 10) | (320 + 342);
    for reg in 0xE9..=0xED {
        s.bp[reg] = 0x040 | (0x400 << 12);
    }
    let vs = full_quad(0.5); // screen_z = 16777215 * 0.5 -> ze before range = 0.25
    let uber = draw(&mut r, &s, &vs, ids, levels, MODE_DRAW, TevMode::Off);
    let edge_r = uber.0[0];
    let center_r = uber.0[320 * 4];
    assert!(
        edge_r > 80,
        "expected even fog_k(0)=0x040 at ex=0 (fi~90), got {edge_r}"
    );
    assert!(
        (60..=68).contains(&center_r),
        "expected clamped fog_k(9)=0x400 at screen center (fi~64), got {center_r}"
    );
    if !crate::needs::serial(&r.device) {
        let special = draw(&mut r, &s, &vs, ids, levels, MODE_DRAW, TevMode::Sync);
        assert_eq!(uber, special, "fog-range packing uber vs specialized");
    }

    // Case 2: Perspective fog with denom == 0 and all-zero fog_k table (kk == 0.0).
    // Must not produce NaN or diverge between uber and specialized.
    let mut s2 = base_fog_state();
    // z at pos.z=0.5 is i32(16777215.0 * 0.5) = 8388607; with b_shift=0, b_m=8388607 makes denom=0.
    s2.bp[0xEE] = 127 << 11; // A = 1.0
    s2.bp[0xEF] = 8_388_607;
    s2.bp[0xF0] = 0;
    s2.bp[0xF1] = 2 << 21; // perspective linear fog, C = 0.0
    s2.bp[0xE8] = (1 << 10) | (320 + 342);
    for reg in 0xE9..=0xED {
        s2.bp[reg] = 0; // kk == 0.0 everywhere
    }
    let uber2 = draw(&mut r, &s2, &vs, ids, levels, MODE_DRAW, TevMode::Off);
    assert_eq!(uber2.0[0], 0, "denom == 0 should yield zero fog");
    if !crate::needs::serial(&r.device) {
        let special2 = draw(&mut r, &s2, &vs, ids, levels, MODE_DRAW, TevMode::Sync);
        assert_eq!(uber2, special2, "zero-denom / zero-kk uber vs specialized");
    }

    // Case 3: st.fog.z == 0.0 (uninitialized viewport width) with range adjustment enabled.
    let draw_zero_fog_z = |r: &mut Renderer, s: &State, tev_mode: TevMode| {
        r.tev.mode = tev_mode;
        r.pending_clear = PendingClear {
            color: Some([10, 200, 30, 140]),
            depth: Some(0x80_0000),
        };
        let key = PipelineKey {
            blend: None,
            const_alpha: false,
            write_color: true,
            write_alpha: true,
            depth_compare: Some(7),
            depth_write: true,
            early_z: false,
            vertices: Default::default(),
        };
        let first = r.indices.len() as u32;
        r.push_in_order(&vs, 0);
        let mut u = Renderer::uniforms_of(s, levels, [MODE_DRAW, 0, 0, 0]);
        u.depth = [16_777_215.0, 16_777_215.0, 0.0, 0.0];
        u.fog[2] = 0.0;
        let uniform = r.push_uniforms(&u);
        r.pipeline(key);
        r.bind_group(ids);
        let tev = r.specialized(s, key, MODE_DRAW);
        r.push_command(crate::Command {
            pipeline: key,
            tev,
            uniform,
            textures: ids,
            texgens: 0,
            first,
            count: vs.len() as u32,
            scissor: [0, 0, EFB_WIDTH, EFB_HEIGHT],
        });
        r.flush();
        r.read_efb()
    };
    let uber3 = draw_zero_fog_z(&mut r, &s, TevMode::Off);
    assert!(
        (60..=68).contains(&uber3[0]),
        "st.fog.z == 0.0 should skip range adjustment cleanly (fi~64), got {}",
        uber3[0]
    );
    if !crate::needs::serial(&r.device) {
        let special3 = draw_zero_fog_z(&mut r, &s, TevMode::Sync);
        assert_eq!(uber3, special3, "st.fog.z == 0.0 uber vs specialized");
    }
}

/// Specialized WGSL emits only the configuration's active stages, maps and modes — never the
/// full uber `bp` switch or dead helpers (which made FXC take tens of seconds per shader on
/// DX12) — and omits anisotropic sampling when anisotropic filtering is off or the texture
/// shrinks nearest.
#[test]
fn specialized_source_emits_only_active_stages_and_modes() {
    // Clear draws skip the entire TEV.
    let clear = tev::clear_uid();
    assert!(!clear.has_min_linear());
    let clear_src = clear.source(false, false);
    assert!(
        clear_src.len() < 7000,
        "clear shader too large: {} B",
        clear_src.len()
    );
    assert!(!clear_src.contains("texel_"));
    assert!(!clear_src.contains("fog_k("));

    // One-stage textured draw on map 0 with linear minification and no fog/ztex/indirect.
    let mut s = State::new();
    s.bp[0x00] = 1;
    s.bp[0x28] = 1 << 6 | 7 << 7;
    s.bp[0xC0] = 15 << 12 | 15 << 8 | 15 << 4 | 8 | 1 << 19;
    s.bp[0xC1] = 7 << 13 | 7 << 10 | 7 << 7 | 4 << 4 | 1 << 19;
    s.bp[0xF3] = 7 << 16 | 7 << 19;
    s.bp[0x80] = 1 << 4 | 1 << 7;
    let uid = tev::Uid::of(&s.bp, MODE_DRAW);
    assert!(uid.has_min_linear());
    assert!(!uid.can_discard());

    let no_aniso = uid.source(false, false);
    assert!(
        no_aniso.len() < 12_000,
        "1-stage shader too large: {} B",
        no_aniso.len()
    );
    assert!(!no_aniso.contains("switch i {"), "emitted uber bp switch");
    assert!(no_aniso.contains("texel_0(") && !no_aniso.contains("texel_1("));
    assert!(
        !no_aniso.contains("sample_aniso_"),
        "aniso emitted while off"
    );
    assert!(
        !no_aniso.contains("discard;"),
        "always-pass alpha test emitted discard"
    );
    assert!(
        !no_aniso.contains("fn alpha_test("),
        "always-pass alpha test emitted alpha_test helper"
    );

    let with_aniso = uid.source(false, true);
    assert!(
        with_aniso.contains("sample_aniso_0("),
        "aniso missing when on"
    );

    // Nearest minification: anisotropy doesn't apply even when requested.
    s.bp[0x80] = 1 << 4;
    let nearest = tev::Uid::of(&s.bp, MODE_DRAW);
    assert!(!nearest.has_min_linear());
    assert!(!nearest.source(false, true).contains("sample_aniso_"));
}

/// Concurrent pipeline builds sharing one shader module (multiple keys for one uid, and uber
/// pipelines) all complete and draw identically with DX12's per-module compile dedup enabled.
#[test]
fn concurrent_builds_sharing_a_module_complete_cleanly() {
    let Some(mut r) = threads_renderer() else {
        eprintln!("skipped: no hardware GPU adapter");
        return;
    };
    r.tev.maker.dedup_shader_compile = true;
    let mut rng = Rng(0xA5A5_1234_5678_9ABC);
    let s = state(&mut rng);
    let uid = tev::Uid::of(&s.bp, MODE_DRAW);
    let base = PipelineKey {
        early_z: false,
        ..Renderer::pipeline_key(&s)
    };
    let mut ids = Vec::new();
    for i in 0..6u32 {
        let key = PipelineKey {
            depth_compare: Some(i),
            write_alpha: i % 2 == 0,
            ..base
        };
        r.tev.ask_uber(key, false);
        let id = r.tev.request(key, uid, false, true);
        ids.push((key, id));
    }
    r.finish_specialized();
    for (key, id) in ids {
        assert!(
            r.tev.pipeline(key, id).is_some(),
            "specialized {key:?} missing"
        );
        assert!(r.tev.uber(key).is_some(), "uber {key:?} missing");
    }
}

/// A uid's words round trip, and two draws with the same configuration and other data share
/// one.
#[test]
fn uids_round_trip_and_ignore_data() {
    let mut rng = Rng(7);
    for _ in 0..200 {
        let mut s = state(&mut rng);
        let uid = tev::Uid::of(&s.bp, MODE_DRAW);
        assert_eq!(tev::Uid::from_words(&uid.0), Some(uid));
        // Data: konstant and register values, reference values, fog's constants, sizes.
        s.bp[0xF3] ^= 0xFFFF;
        s.bp[0xEE] ^= 0x1234;
        s.bp[0x88] ^= 0x3FF;
        s.bp[0xF4] ^= 0xFF;
        assert_eq!(tev::Uid::of(&s.bp, MODE_DRAW), uid);
        s.bp[0xC0] ^= 1;
        assert_ne!(tev::Uid::of(&s.bp, MODE_DRAW), uid);
    }
}

/// Two renderers on one device sharing their specialized pipelines (the player's menus' and a
/// match's): the second takes every pipeline the first made, making none, and draws with them
/// as the first did, bit for bit, with its own bind groups.
#[test]
fn a_renderer_draws_with_the_specialized_pipelines_another_made() {
    let Some(mut a) = renderer() else {
        eprintln!("skipped: no hardware GPU adapter");
        return;
    };
    let mut b = Renderer::with_device(a.device.clone(), a.queue().clone());
    let shared = SharedSpecialized::default();
    a.share_specialized(Some(shared.clone()));
    b.share_specialized(Some(shared.clone()));
    let seed = 0x2545_F491_4F6C_DD1D;
    let (ids_a, levels) = textures(&mut a, &mut Rng(seed));
    let (ids_b, _) = textures(&mut b, &mut Rng(seed));
    let mut rng = Rng(seed ^ 1);
    let configs = 12;
    for i in 0..configs {
        let s = state(&mut rng);
        let vs = quad(&mut rng);
        let made = draw(&mut a, &s, &vs, ids_a, levels, MODE_DRAW, TevMode::Sync);
        // Sync makes any pipeline the shared ones lack: none must be.
        let taken = draw(&mut b, &s, &vs, ids_b, levels, MODE_DRAW, TevMode::Sync);
        assert!(
            made == taken,
            "config {i}: the shared pipeline drew differently"
        );
    }
    assert_eq!(b.tev.stats.made, 0, "the second renderer made its own");
    assert_eq!(b.tev.stats.shared as usize, shared.len());
    assert_eq!(a.tev.stats.made as usize, shared.len());
    assert!(shared.len() > configs / 2);
}

/// The saved list keeps the order the pipelines were first asked for (so the next run makes
/// first what it's likely to need first), through a renderer warmed from it; a bounded wait for
/// them returns with what's made, and the rest are made after.
#[test]
fn the_saved_list_keeps_the_order_first_asked_for() {
    let Some(mut a) = threads_renderer() else {
        eprintln!("skipped: no hardware GPU adapter");
        return;
    };
    let mut rng = Rng(0x5DEE_CE66);
    let mut asked = Vec::new();
    for _ in 0..8 {
        let s = state(&mut rng);
        let key = Renderer::pipeline_key(&s);
        a.tev
            .request(key, tev::Uid::of(&s.bp, MODE_DRAW), false, false);
        let mut words = key.pack().to_vec();
        words.extend_from_slice(&tev::Uid::of(&s.bp, MODE_DRAW).0);
        if !asked.contains(&words) {
            asked.push(words);
        }
    }
    asked.reverse();
    let mut b = Renderer::with_device(a.device.clone(), a.queue().clone());
    b.warm_specialized(&asked);
    assert_eq!(b.specialized_keys(), asked, "in the order asked for");
    let (made, of) = b.finish_specialized_within(std::time::Duration::ZERO);
    assert!(made <= of && of == asked.len());
    b.finish_specialized();
    assert_eq!(b.tev.made_of(), (asked.len(), asked.len()));
}

/// A draw whose uber pipeline isn't made yet never waits for it (on the worker's NVIDIA driver
/// one took 1.4 to 2.8 s): the flush makes the draw's specialized pipeline on the spot (here
/// with the shader threads paused, so it makes it itself) and draws with it, the uber pipeline
/// still on the threads, and the frame is the uber shader's. A clear drawn as a rectangle the
/// same, with a clear's specialized pipeline. Then the threads make the uber pipelines.
#[test]
fn a_draw_whose_uber_pipeline_isnt_made_draws_with_its_specialized_one_made_on_the_spot() {
    let Some(mut r) = threads_renderer() else {
        eprintln!("skipped: no hardware GPU adapter");
        return;
    };
    let mut uber = Renderer::with_device(r.device.clone(), r.queue().clone());
    let seed = 0x6A09_E667_F3BC_C908;
    let (ids, levels) = textures(&mut r, &mut Rng(seed));
    let (uber_ids, _) = textures(&mut uber, &mut Rng(seed));
    r.tev.mode = TevMode::Async;
    r.tev.pause(true);
    let mut rng = Rng(seed ^ 1);
    let s = state(&mut rng);
    let vs = quad(&mut rng);
    let drawn = draw(&mut r, &s, &vs, ids, levels, MODE_DRAW, TevMode::Async);
    let key = PipelineKey {
        blend: None,
        const_alpha: false,
        write_color: true,
        write_alpha: true,
        depth_compare: Some(7),
        depth_write: true,
        early_z: false,
        vertices: Default::default(),
    };
    assert!(
        r.tev.uber(key).is_none(),
        "the uber pipeline was made at the draw"
    );
    let st = r.tev.stats;
    assert_eq!(
        (
            st.on_the_spot,
            st.specialized_calls,
            st.uber_calls,
            st.uber_waited
        ),
        (1, 1, 0, 0),
        "drawn with its specialized pipeline made on the spot"
    );
    let expected = draw(
        &mut uber,
        &s,
        &vs,
        uber_ids,
        levels,
        MODE_DRAW,
        TevMode::Off,
    );
    assert!(
        drawn == expected,
        "drawn otherwise than the uber shader draws it"
    );

    // A clear of part of the EFB, drawn as a rectangle.
    let mut c = State::new();
    c.bp[0x40] = 0x17;
    c.bp[0x41] = 1 << 3 | 1 << 4;
    c.bp[0x43] = 1;
    c.bp[0x4F] = 0x80FF;
    c.bp[0x50] = 0x4012;
    c.bp[0x51] = 0x34_5678;
    let rect = [24, 40, 200, 120];
    let clear_key = PipelineKey {
        depth_compare: Some(7),
        ..Renderer::pipeline_key(&c)
    };
    for x in [&mut r, &mut uber] {
        x.rect_clears = true;
        x.clear(&c, rect);
        x.flush();
    }
    assert!(r.tev.uber(clear_key).is_none());
    assert_eq!(r.tev.stats.on_the_spot, 2, "the clear's made on the spot");
    assert_eq!(r.tev.stats.uber_waited, 0);
    assert!(
        (r.read_efb(), read_depth(&r)) == (uber.read_efb(), read_depth(&uber)),
        "the clear drawn otherwise than the uber shader draws it"
    );

    // The threads make the uber pipelines.
    r.tev.pause(false);
    r.finish_specialized();
    assert!(r.tev.uber(key).is_some() && r.tev.uber(clear_key).is_some());
    assert_eq!(r.tev.stats.uber_waited, 0);
}

/// A renderer on GL makes its pipelines serially, elsewhere on its threads (`MELEE_TEV` unset).
#[test]
fn a_renderer_on_gl_makes_its_pipelines_serially() {
    let Some(r) = renderer() else {
        eprintln!("skipped: no hardware GPU adapter");
        return;
    };
    if std::env::var_os("MELEE_TEV").is_some() {
        eprintln!("skipped: MELEE_TEV is set");
        return;
    }
    let gl = r.device.adapter_info().backend == wgpu::Backend::Gl;
    let want = if gl { TevMode::Serial } else { TevMode::Async };
    assert_eq!(TevMode::for_device(&r.device), want);
}

/// A renderer on GL draws one sample a pixel whatever it's asked for (its multisampled depth
/// reads back as 0 there), elsewhere the four asked for.
#[test]
fn a_renderer_on_gl_draws_one_sample_a_pixel() {
    let Some((device, queue)) = crate::testing::device(crate::testing::FeatureSet::Plain) else {
        return;
    };
    let gl = crate::needs::serial(&device);
    let r = Renderer::with_device_efb(device, queue, 1, EFB_WIDTH, 4);
    assert_eq!(r.samples, if gl { 1 } else { 4 });
}

/// `Serial`, GL's mode (`needs::serial`): the uber shader alone, nothing made on a thread or
/// ahead of the draws. A list's pipelines aren't made, a draw makes its uber pipeline where it's
/// drawn and no specialized one, and the frame is `MELEE_TEV=0`'s.
#[test]
fn serially_a_draw_makes_its_own_uber_pipeline_and_nothing_else() {
    let Some(mut r) = renderer() else {
        eprintln!("skipped: no hardware GPU adapter");
        return;
    };
    let mut uber = Renderer::with_device(r.device.clone(), r.queue().clone());
    let seed = 0x3C6E_F372_FE94_F82B;
    let (ids, levels) = textures(&mut r, &mut Rng(seed));
    let (uber_ids, _) = textures(&mut uber, &mut Rng(seed));
    r.tev.mode = TevMode::Serial;
    let mut rng = Rng(seed ^ 1);
    let s = state(&mut rng);
    let vs = quad(&mut rng);
    let listed = PipelineKey {
        early_z: false,
        ..Renderer::pipeline_key(&state(&mut rng))
    };
    r.warm(&[listed.pack()]);
    let other = state(&mut rng);
    let mut entry = Renderer::pipeline_key(&other).pack().to_vec();
    entry.extend_from_slice(&tev::Uid::of(&other.bp, MODE_DRAW).0);
    r.warm_specialized(std::slice::from_ref(&entry));
    r.warm_shipped(&[entry]);
    assert!(
        r.tev.uber(listed).is_none(),
        "a list's uber pipeline made ahead"
    );
    assert_eq!(
        (r.tev.stats.made, r.tev.stats.uber_made),
        (0, 0),
        "a list's pipelines made ahead"
    );
    let drawn = draw(&mut r, &s, &vs, ids, levels, MODE_DRAW, TevMode::Serial);
    let key = PipelineKey {
        blend: None,
        const_alpha: false,
        write_color: true,
        write_alpha: true,
        depth_compare: Some(7),
        depth_write: true,
        early_z: false,
        vertices: Default::default(),
    };
    assert!(
        r.tev.uber(key).is_some(),
        "the draw's uber pipeline wasn't made"
    );
    assert!(!r.tev.threads_started(), "a shader thread was started");
    let st = r.tev.stats;
    assert_eq!(
        (st.made, st.uber_made, st.uber_waited, st.specialized_calls),
        (0, 1, 1, 0),
        "drawn with its uber pipeline, made at the draw, and nothing specialized"
    );
    let expected = draw(
        &mut uber,
        &s,
        &vs,
        uber_ids,
        levels,
        MODE_DRAW,
        TevMode::Off,
    );
    assert!(drawn == expected, "the frame isn't the uber shader's");
}

/// Warming a list's uber pipelines doesn't make them before the first frame: they're made on
/// the threads, and the run's keys hold them all the same, in the order first asked for (a
/// saved list's then makes first what the next run needs first).
#[test]
fn a_list_s_uber_pipelines_are_made_on_the_threads() {
    let Some(mut r) = threads_renderer() else {
        eprintln!("skipped: no hardware GPU adapter");
        return;
    };
    r.tev.mode = TevMode::Async;
    r.tev.pause(true);
    let mut rng = Rng(0xBB67_AE85);
    let mut keys = Vec::new();
    for _ in 0..4 {
        let key = PipelineKey {
            early_z: false,
            ..Renderer::pipeline_key(&state(&mut rng))
        };
        keys.push(key.pack());
    }
    keys.sort_unstable();
    keys.dedup();
    // Not in the keys' order.
    keys.reverse();
    r.warm(&keys);
    assert_eq!(r.tev.stats.uber_made, 0, "made before the first frame");
    assert!(keys.len() > 1);
    assert_eq!(r.pipeline_keys(), keys, "in the order first asked for");
    r.tev.pause(false);
    r.finish_specialized();
    assert_eq!(r.tev.stats.uber_made as usize, keys.len());
    assert_eq!(r.tev.stats.uber_waited, 0);
}

/// A list's entries are taken only where this build reads them: one whose key's mark or
/// configuration isn't this build's, or cut short, is left out, and one made for early z is made
/// without it where the renderer's draws can't test depth early (this test's device has no
/// `SHADER_EARLY_DEPTH_TEST`). The shipped list's are made, but kept out of the saved list until
/// a draw asks for one.
#[test]
fn a_list_s_entries_are_taken_where_this_build_reads_them() {
    let Some(mut r) = threads_renderer() else {
        eprintln!("skipped: no hardware GPU adapter");
        return;
    };
    assert!(!r.early_z());
    r.tev.mode = TevMode::Async;
    r.tev.pause(true);
    let entry = |k: PipelineKey, u: &tev::Uid| {
        let mut v = k.pack().to_vec();
        v.extend_from_slice(&u.0);
        v
    };
    let mut rng = Rng(0x3C6E_F372);
    let mut config = || {
        let s = state(&mut rng);
        (Renderer::pipeline_key(&s), tev::Uid::of(&s.bp, MODE_DRAW))
    };
    let (a, ua) = config();
    let (b, ub) = config();
    let (c, uc) = config();
    let early = |k: PipelineKey| PipelineKey { early_z: true, ..k };
    let mut bad_mark = entry(a, &ua);
    bad_mark[7] ^= 1;
    let mut silhouettes = entry(a, &ua);
    *silhouettes.last_mut().unwrap() = 3;
    let mut unmasked = entry(a, &ua);
    // A bit of the configuration's words no draw's has (a stage the stage count leaves out).
    let at = 8
        + (0..ua.0.len())
            .find(|&i| {
                let mut w = ua.0;
                w[i] ^= 1 << 31;
                tev::Uid::from_words(&w).is_none()
            })
            .expect("a bit no configuration has");
    unmasked[at] ^= 1 << 31;
    let mut short = entry(a, &ua);
    short.pop();
    let list = [
        entry(a, &ua),
        entry(early(a), &ua),
        entry(early(b), &ub),
        bad_mark,
        silhouettes,
        unmasked,
        short,
    ];
    assert_eq!(r.warm_specialized(&list), 2);
    assert_eq!(r.specialized_keys(), vec![entry(a, &ua), entry(b, &ub)]);
    assert_eq!(r.warm_shipped(&[entry(c, &uc), entry(a, &ua)]), 1);
    assert_eq!(
        r.specialized_keys().len(),
        2,
        "a shipped one listed before a draw asked"
    );
    r.tev.request(c, uc, false, true);
    assert_eq!(
        r.specialized_keys(),
        vec![entry(a, &ua), entry(b, &ub), entry(c, &uc)]
    );
    r.tev.pause(false);
    r.finish_specialized();
    assert_eq!(r.tev.made_of(), (3, 3));
}

/// A match's renderer makes what its first frame would otherwise make: the transforms'
/// pipelines on a thread of their own from when the renderer is made
/// (`Renderer::make_ahead`), taken at the first mesh drawn, and the copy to the XFB's on a
/// thread of their own from then too (a console's first copy took them 3.6 s to make on the
/// worker, cold), taken with the textures prepared before the match.
#[test]
fn a_match_s_first_frame_finds_its_renderer_s_own_pipelines_made() {
    let Some(mut r) = threads_renderer() else {
        eprintln!("skipped: no hardware GPU adapter");
        return;
    };
    r.tev.mode = TevMode::Async;
    // Held, so they aren't made (and the lists let go) before the checks.
    let release = r.hold_transforms(HELD_AT_MOST);
    r.make_ahead();
    assert!(r.making.0.is_some(), "the transforms not made ahead");
    assert!(r.tev.lists_held(), "the lists not held for the transforms");
    // Made, not taken yet: the player then takes up a console's first frame.
    release.send(()).expect("the transforms held");
    wait_until("what was made ahead never said so", || r.made_ahead());
    assert!(r.making.0.is_some() && r.making_xfb.0.is_some());
    assert!(
        r.making_xfb.0.is_some(),
        "the copy to the XFB's pipelines not made ahead"
    );
    r.gpu_meshes();
    assert!(r.making.0.is_none() && r.gpu_meshes.is_some());
    assert!(!r.tev.lists_held(), "the lists still held");
    r.xfb_on_gpu = true;
    assert!(r.gpu_xfb.is_none());
    r.prepare_textures(&[]);
    assert!(
        r.gpu_xfb.is_some(),
        "the copy to the XFB's pipelines not made before the match"
    );
    assert!(
        r.depth_reader.is_some(),
        "the depth readback's pipeline not made ahead"
    );
    assert!(r.making_xfb.0.is_none(), "those made ahead not taken");
}

/// A replay's wait before its first frame waits for the player's own specialized pipelines, not
/// the shipped list's (1,847 pipelines took the worker's driver 3.6 s with its cache warm) nor
/// any uber pipeline (with a cold driver cache the saved list's ran the wait's whole 3 s on this
/// PC): here, with the shader threads paused, the own pipeline made by hand, the wait returns at
/// once with the shipped one and an own uber one still to make, and counts only the player's
/// own.
#[test]
fn a_replay_s_wait_is_for_the_player_s_own_pipelines() {
    let Some(mut r) = threads_renderer() else {
        eprintln!("skipped: no hardware GPU adapter");
        return;
    };
    r.tev.mode = TevMode::Async;
    r.tev.pause(true);
    let mut rng = Rng(0x510E_527F);
    let mut config = || {
        let s = state(&mut rng);
        (Renderer::pipeline_key(&s), tev::Uid::of(&s.bp, MODE_DRAW))
    };
    let (a, ua) = config();
    let (c, uc) = config();
    let entry = |k: PipelineKey, u: &tev::Uid| {
        let mut v = k.pack().to_vec();
        v.extend_from_slice(&u.0);
        v
    };
    r.warm_specialized(&[entry(a, &ua)]);
    r.warm_shipped(&[entry(c, &uc)]);
    r.warm_shipped_pipelines(&[c.pack()]);
    let own_uber = PipelineKey {
        depth_compare: Some(if c.depth_compare == Some(5) { 6 } else { 5 }),
        ..c
    };
    r.warm(&[own_uber.pack()]);
    let id = r.tev.request(a, ua, false, false);
    r.tev.make_now(&[(a, id)]);
    // Nothing of the player's own is left: a wait with no time at all finds everything made.
    assert!(
        r.tev.finish_within(Some(std::time::Duration::ZERO), true),
        "the wait counts the shipped list's or an uber pipeline"
    );
    // With the threads paused, a wait for anything else runs its limit out; this one doesn't
    // wait.
    let made = r.finish_specialized_within(std::time::Duration::from_millis(1));
    assert_eq!(
        r.tev.ran_out, 0,
        "waited for the shipped list or an uber pipeline"
    );
    assert_eq!(made, (1, 1));
    // As a wait for everything does.
    assert!(!r.tev.finish_within(Some(std::time::Duration::ZERO), false));
    assert_eq!(r.tev.ran_out, 1);
    assert!(r.tev.uber(c).is_none() && r.tev.uber(own_uber).is_none());
    r.tev.pause(false);
    r.finish_specialized();
    assert!(r.tev.uber(c).is_some() && r.tev.uber(own_uber).is_some());
}

/// A renderer's draw whose specialized pipeline another renderer on the device has made since
/// it asked (its job still waiting in a list) takes that one rather than make it on the spot,
/// and its job goes: what the player's first frames do after a replay's first frames were
/// drawn ahead (`Renderer::draw_ahead`).
#[test]
fn a_pipeline_another_renderer_made_since_is_taken_at_the_draw() {
    let Some(mut a) = threads_renderer() else {
        eprintln!("skipped: no hardware GPU adapter");
        return;
    };
    let mut b = Renderer::with_device(a.device.clone(), a.queue().clone());
    let shared = SharedSpecialized::default();
    a.share_specialized(Some(shared.clone()));
    b.share_specialized(Some(shared.clone()));
    a.tev.mode = TevMode::Async;
    a.tev.pause(true);
    let s = state(&mut Rng(0x9B05_688C));
    let key = PipelineKey {
        early_z: false,
        ..Renderer::pipeline_key(&s)
    };
    let uid = tev::Uid::of(&s.bp, MODE_DRAW);
    let mut entry = key.pack().to_vec();
    entry.extend_from_slice(&uid.0);
    // `a` asks first, from a list; `b` makes it after.
    assert_eq!(a.warm_shipped(&[entry]), 1);
    assert_eq!(a.tev.queued().0, 1);
    b.tev.mode = TevMode::Sync;
    b.tev.request(key, uid, false, true);
    assert_eq!(shared.len(), 1);
    let id = a.tev.request(key, uid, false, true);
    a.tev.make_now(&[(key, id)]);
    let st = a.tev.stats;
    assert_eq!(
        (st.on_the_spot, st.shared, st.made),
        (0, 1, 0),
        "made again at the draw"
    );
    assert!(a.tev.pipeline(key, id).is_some());
    assert_eq!(a.tev.queued().0, 0, "its job left to make it again");
    a.tev.pause(false);
}

/// A renderer drawing ahead for another (`Renderer::draw_ahead`) makes no uber pipeline: its
/// draws are drawn with their specialized pipelines, made on the spot, and no uber job waits
/// on its threads (with a cold driver cache one held a thread seconds as the renderer was let
/// go). It draws as the uber shader does.
#[test]
fn a_renderer_drawing_ahead_makes_no_uber_pipeline() {
    let Some(mut r) = threads_renderer() else {
        eprintln!("skipped: no hardware GPU adapter");
        return;
    };
    let mut uber = Renderer::with_device(r.device.clone(), r.queue().clone());
    let seed = 0x1F83_D9AB_FB41_BD6B;
    let (ids, levels) = textures(&mut r, &mut Rng(seed));
    let (uber_ids, _) = textures(&mut uber, &mut Rng(seed));
    r.draw_ahead();
    r.tev.mode = TevMode::Async;
    r.tev.pause(true);
    let mut rng = Rng(seed ^ 1);
    let s = state(&mut rng);
    let vs = quad(&mut rng);
    let drawn = draw(&mut r, &s, &vs, ids, levels, MODE_DRAW, TevMode::Async);
    assert_eq!(r.tev.stats.on_the_spot, 1);
    assert_eq!(r.tev.queued().1, 0, "an uber pipeline asked for");
    assert_eq!(r.tev.stats.uber_made + r.tev.stats.uber_waited, 0);
    let expected = draw(
        &mut uber,
        &s,
        &vs,
        uber_ids,
        levels,
        MODE_DRAW,
        TevMode::Off,
    );
    assert!(
        drawn == expected,
        "drawn otherwise than the uber shader draws it"
    );
    r.tev.pause(false);
}

/// A renderer drawing ahead takes the transforms' and the copy to the XFB's pipelines of the
/// renderer it draws for, rather than make them again (2.9 s with this PC's driver cache cold).
#[test]
fn a_renderer_drawing_ahead_takes_the_other_s_transforms() {
    let Some(mut a) = threads_renderer() else {
        eprintln!("skipped: no hardware GPU adapter");
        return;
    };
    let mut b = Renderer::with_device(a.device.clone(), a.queue().clone());
    a.make_ahead();
    b.share_transforms(&mut a);
    assert!(b.making.0.is_none());
    let (ma, mb) = (
        a.gpu_meshes.as_ref().unwrap(),
        b.gpu_meshes.as_ref().unwrap(),
    );
    assert!(ma.same_pipelines(mb), "made again");
    let (xa, xb) = (a.gpu_xfb.as_ref().unwrap(), b.gpu_xfb.as_ref().unwrap());
    assert!(
        xa.pipelines.same(&xb.pipelines),
        "the XFB copy's made again"
    );
}

/// The uber pipelines take no more than a third of the shader threads at once, so a flush's
/// specialized pipelines made on the spot find threads free. The uber pipelines taken are held
/// before they're made, so what the threads take doesn't hang on how fast the driver makes
/// them: a third of the threads hold uber pipelines, and the rest make a list's specialized
/// ones, queued behind the uber ones, meanwhile.
#[test]
fn uber_pipelines_take_a_third_of_the_threads_at_most() {
    let Some(mut r) = threads_renderer() else {
        eprintln!("skipped: no hardware GPU adapter");
        return;
    };
    r.tev.mode = TevMode::Async;
    r.tev.pause(true);
    let mut rng = Rng(0x7137_449E);
    let mut list = Vec::new();
    for _ in 0..6 {
        let s = state(&mut rng);
        let mut entry = Renderer::pipeline_key(&s).pack().to_vec();
        entry.extend_from_slice(&tev::Uid::of(&s.bp, MODE_DRAW).0);
        list.push(entry);
    }
    let listed = r.warm_specialized(&list);
    assert!(listed > 1, "{listed} listed");
    let mut keys = Vec::new();
    for cull in 0..3u8 {
        for front_cw in [false, true] {
            for write_alpha in [false, true] {
                let key = PipelineKey {
                    blend: Some((4, 5, false)),
                    const_alpha: false,
                    write_color: true,
                    write_alpha,
                    depth_compare: Some(3),
                    depth_write: true,
                    early_z: false,
                    vertices: crate::Vertices {
                        mesh: true,
                        cull,
                        front_cw,
                    },
                };
                r.tev.ask_uber(key, true);
                keys.push(key);
            }
        }
    }
    let most = (tev::threads() / 3).max(1);
    assert!(
        keys.len() > tev::threads(),
        "uber pipelines enough for every thread"
    );
    r.tev.hold(tev::Hold::Uber);
    r.tev.pause(false);
    // A list's specialized pipeline is taken only once the uber ones being made reach their
    // cap: with every thread on an uber pipeline, none would be made.
    let start = std::time::Instant::now();
    while r.tev.made_of() != (listed, listed) {
        assert!(
            start.elapsed() < HELD_AT_MOST,
            "the list's pipelines weren't made beside the uber ones ({} uber pipelines made at once, {:?} of the list's)",
            r.tev.making_uber(),
            r.tev.made_of()
        );
        r.tev.collect();
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert_eq!(
        r.tev.making_uber(),
        most,
        "uber pipelines made at once, with threads free and uber ones waiting"
    );
    assert!(keys.iter().all(|&k| r.tev.uber(k).is_none()));
    r.tev.hold(tev::Hold::Nothing);
    r.finish_specialized();
    assert!(keys.iter().all(|&k| r.tev.uber(k).is_some()));
    assert_eq!(r.tev.making_uber(), 0);
}

/// No draw waits on a shader thread's make, however long the driver takes over it: a draw whose
/// uber pipeline isn't made, and whose specialized one a thread is making, waits for the thread
/// [`tev::THREAD_PATIENCE`] and then makes it itself. Here the threads hold every job they take
/// (a stand-in for the worker's warm power-on whose longest pipeline took 15 s while a frame
/// waited 14 s): the draw ends with its job still held, so it can't have waited for it, however
/// long it took on a loaded machine, and draws as the uber shader does.
#[test]
fn a_draw_never_waits_long_for_a_thread_s_make() {
    if draw_beside_a_held_make().is_none() {
        eprintln!("skipped: no hardware GPU adapter");
    }
}

/// [`a_draw_never_waits_long_for_a_thread_s_make`]'s check: how long the draw took.
fn draw_beside_a_held_make() -> Option<std::time::Duration> {
    let mut r = threads_renderer()?;
    let mut uber = Renderer::with_device(r.device.clone(), r.queue().clone());
    let seed = 0x5BE0_CD19_137E_2179;
    let (ids, levels) = textures(&mut r, &mut Rng(seed));
    let (uber_ids, _) = textures(&mut uber, &mut Rng(seed));
    r.tev.mode = TevMode::Async;
    r.tev.hold(tev::Hold::All);
    let mut rng = Rng(seed ^ 1);
    let s = state(&mut rng);
    let vs = quad(&mut rng);
    let key = PipelineKey {
        blend: None,
        const_alpha: false,
        write_color: true,
        write_alpha: true,
        depth_compare: Some(7),
        depth_write: true,
        early_z: false,
        vertices: Default::default(),
    };
    // Asked for, and taken by a thread, before the draw that needs it. The draw asks for its
    // uber pipeline, held too if a thread takes it.
    let id = r.specialized(&s, key, MODE_DRAW);
    wait_until("no thread took the job", || r.tev.holds(key, id));
    let start = std::time::Instant::now();
    let drawn = draw(&mut r, &s, &vs, ids, levels, MODE_DRAW, TevMode::Async);
    let took = start.elapsed();
    assert!(
        r.tev.holds(key, id),
        "the draw waited {took:?} for a thread's make"
    );
    // What it does wait is bounded whatever the hold.
    const {
        assert!(tev::THREAD_PATIENCE.as_millis() <= 250);
    }
    assert!(
        r.tev.uber(key).is_none(),
        "the uber pipeline made meanwhile"
    );
    assert_eq!(r.tev.stats.on_the_spot, 1);
    let expected = draw(
        &mut uber,
        &s,
        &vs,
        uber_ids,
        levels,
        MODE_DRAW,
        TevMode::Off,
    );
    assert!(
        drawn == expected,
        "drawn otherwise than the uber shader draws it"
    );
    Some(took)
}

/// A simple state for drawing random meshes: no texture, the rasterized color and alpha written
/// whole, depth tested always and written; the transform state and scissor random as
/// `mesh_tests::state` makes them.
fn plain_mesh_state(rng: &mut crate::mesh_tests::Rng) -> State {
    let cp = crate::mesh_tests::format(rng);
    let mut s = crate::mesh_tests::state(rng, cp);
    let scissor = [s.bp[0x20], s.bp[0x21], s.bp[0x59]];
    s.bp = [0; 256];
    [s.bp[0x20], s.bp[0x21], s.bp[0x59]] = scissor;
    s.bp[0x40] = 0x17;
    s.bp[0x41] = 1 << 3 | 1 << 4;
    s.bp[0x43] = 1;
    // Stage 0: color the rasterized color, alpha the rasterized alpha (the rest zero).
    s.bp[0xC0] = 0xFFFA;
    s.bp[0xC1] = 0xFFD0;
    // The alpha test passes always.
    s.bp[0xF3] = 0x3F_0000;
    s
}

/// No frame waits for the fast renderer's transforms made ahead (`Renderer::make_ahead`; on the
/// worker with nothing cached they took 2.4 to 8 s, and a command-line power-on's frame froze
/// for them): until they're made, a frame's meshes are built on the CPU as the exact renderer
/// builds them, from the draw on the game's thread and from the render thread's alike (a mesh's
/// and a list's built on a transform thread); the frame
/// draws as the exact renderer's does, with the pipelines a frame with the transforms asks for
/// (those the lists hold: asking for others, a cold first run made them at their draws). Here
/// the transforms are held back (a stand-in): the frame ends with them still held, so it can't
/// have waited for them, however long it took on a loaded machine. The first frame settled after
/// they're made takes them.
#[test]
fn a_frame_never_waits_for_the_transforms() {
    if frame_beside_held_transforms().is_none() {
        eprintln!("skipped: no hardware GPU adapter");
    }
}

/// [`a_frame_never_waits_for_the_transforms`]'s check: how long the frame took.
fn frame_beside_held_transforms() -> Option<std::time::Duration> {
    let mut r = threads_renderer()?;
    let mut exact = Renderer::with_device(r.device.clone(), r.queue().clone());
    // A fast renderer with its transforms made.
    let mut made = Renderer::with_device(r.device.clone(), r.queue().clone());
    for x in [&mut r, &mut exact, &mut made] {
        x.tev.mode = TevMode::Off;
    }
    // As `Gpu::fast` makes it.
    for x in [&mut r, &mut made] {
        x.gpu_transforms = true;
        x.material_records = true;
    }
    made.gpu_meshes();
    let release = r.hold_transforms(HELD_AT_MOST);
    r.make_ahead();
    let mut rng = crate::mesh_tests::Rng(0x3C6E_F372_FE94_F82B);
    let mem = crate::mesh_tests::Flat((0..8192).map(|_| rng.next() as u8).collect());
    // The time the held renderer's own draws took.
    let mut took = std::time::Duration::ZERO;
    for x in [&mut r, &mut exact] {
        x.pending_clear = PendingClear {
            color: Some([10, 200, 30, 140]),
            depth: Some(0x80_0000),
        };
    }
    let mut drawn = 0;
    for i in 0..40 {
        let s = plain_mesh_state(&mut rng);
        let list = crate::mesh_tests::list(&mut rng, &s.cp);
        let Some(m) = crate::mesh::Mesh::decode(&s.cp, &list, &mem) else {
            continue;
        };
        if m.is_empty() {
            continue;
        }
        let m = std::sync::Arc::new(m);
        drawn += 1;
        let t = std::time::Instant::now();
        match i % 3 {
            0 => r.draw_mesh(&s, &m, &mem),
            1 => {
                // As the render thread draws it, from the normals the draws before left.
                let normals = r.scratch.normals;
                m.leave_normals(&mut r.scratch.normals);
                r.draw_gpu_mesh(&s, &m, &normals, &mem);
            }
            _ => {
                // Built on a transform thread, as a list the renderer holds no mesh for.
                let (mut built, mut scratch) = (crate::Built::default(), crate::Scratch::default());
                scratch.normals = r.scratch.normals;
                let d = crate::mesh::build(&s, &m, &mut scratch, &mut built);
                m.leave_normals(&mut r.scratch.normals);
                r.draw_built(&s, 0x90, &built, d.as_ref(), &mem);
            }
        }
        took += t.elapsed();
        exact.draw_mesh(&s, &m, &mem);
        made.draw_mesh(&s, &m, &mem);
    }
    let t = std::time::Instant::now();
    r.flush();
    took += t.elapsed();
    exact.flush();
    made.flush();
    assert!(drawn > 10, "only {drawn} meshes");
    assert!(
        r.gpu_meshes.is_none() && r.making.0.is_some(),
        "the transforms taken: the frame waited {took:?} for them"
    );
    let (got, want) = (r.read_efb(), exact.read_efb());
    assert!(
        want.chunks(4).any(|c| c != [10, 200, 30, 140]),
        "nothing drawn"
    );
    assert!(got == want, "drawn otherwise than the exact renderer");
    let keys = |x: &Renderer| -> std::collections::HashSet<PipelineKey> {
        x.tev.uber_keys().copied().collect()
    };
    assert!(!keys(&made).is_empty());
    assert_eq!(
        keys(&r),
        keys(&made),
        "the pipelines asked for aren't a frame with the transforms'"
    );
    // Held throughout: letting them go reaches the thread. Once made, the next frame takes them.
    assert!(
        release.send(()).is_ok(),
        "the frame waited {took:?} for the transforms"
    );
    wait_until("the transforms never made", || r.made_ahead());
    let m = loop {
        let s = plain_mesh_state(&mut rng);
        let list = crate::mesh_tests::list(&mut rng, &s.cp);
        if let Some(m) = crate::mesh::Mesh::decode(&s.cp, &list, &mem)
            && !m.is_empty()
        {
            break (s, std::sync::Arc::new(m));
        }
    };
    r.draw_mesh(&m.0, &m.1, &mem);
    assert!(r.gpu_meshes.is_none(), "taken within the frame");
    r.frame += 1;
    r.draw_mesh(&m.0, &m.1, &mem);
    r.flush();
    assert!(
        r.gpu_meshes.is_some() && r.making.0.is_none(),
        "the next frame didn't take them"
    );
    Some(took)
}

/// How long the draw and the frame beside held makes take themselves, the quickest of three:
/// under 3 s (a fraction of a second on a quiet machine). Only a quiet machine can say, so it's
/// run by hand (docs/oracle.md, "Tests that pass under load").
#[test]
#[ignore]
fn a_draw_and_a_frame_beside_held_makes_are_quick() {
    for (what, took) in [
        ("draw", draw_beside_a_held_make as fn() -> Option<_>),
        ("frame", frame_beside_held_transforms),
    ] {
        let best = (0..3).filter_map(|_| took()).min();
        let Some(best) = best else {
            eprintln!("skipped: no hardware GPU adapter");
            return;
        };
        eprintln!("the {what} took {best:?}");
        assert!(
            best < std::time::Duration::from_secs(3),
            "the {what} took {best:?}"
        );
    }
}

/// On Vulkan, specialized fragment shaders go through `PASSTHROUGH_SHADERS` (SPIR-V) and leave
/// the EFB's color and depth bit for bit identical to the uber shader, both with and without
/// early depth testing; and once queued pipelines finish, no shader modules stay cached.
#[test]
fn passthrough_specialized_shaders_match_uber_and_evict_modules() {
    let Some((device, queue)) = crate::testing::device(crate::testing::FeatureSet::Renderer) else {
        eprintln!("skipped: no hardware GPU adapter");
        return;
    };
    if crate::needs::serial(&device) {
        eprintln!("skipped: GL draws no specialized shader");
        return;
    }
    let mut r = Renderer::with_device(device.clone(), queue.clone());
    if device.adapter_info().backend == wgpu::Backend::Vulkan
        && device
            .features()
            .contains(wgpu::Features::PASSTHROUGH_SHADERS)
    {
        assert!(
            r.uses_passthrough_shaders(),
            "Vulkan renderer should hand specialized SPIR-V through PASSTHROUGH_SHADERS"
        );
    }
    let mut rng = Rng(0x243F_6A88_85A3_08D3);
    let (ids, levels) = textures(&mut r, &mut rng);
    let mut drawn = 0;
    for i in 0..48 {
        let s = state(&mut rng);
        let vs = quad(&mut rng);
        let mode = if rng.below(6) == 0 {
            MODE_DEPTH_ONLY
        } else {
            MODE_DRAW
        };
        let uber = draw(&mut r, &s, &vs, ids, levels, mode, TevMode::Off);
        let special = draw(&mut r, &s, &vs, ids, levels, mode, TevMode::Sync);
        assert_eq!(uber.0, special.0, "config {i}: color differs");
        assert_eq!(uber.1, special.1, "config {i}: depth differs");
        if uber.0.chunks(4).any(|c| c != [10, 200, 30, 140]) {
            drawn += 1;
        }
    }
    assert!(drawn > 12, "only {drawn} of 48 drew");
    assert_eq!(
        r.tev.module_cache_counts(),
        (0, 0),
        "sync specialized builds must not retain shader modules"
    );

    // Async warming with two keys sharing one uid: reused while queued, evicted once finished.
    let mut r2 = Renderer::with_device(device, queue);
    let mut s = State::default();
    s.bp[0x00] = 0;
    let uid = tev::Uid::of(&s.bp, MODE_DRAW);
    let ka = PipelineKey {
        blend: None,
        const_alpha: false,
        write_color: true,
        write_alpha: true,
        depth_compare: Some(3),
        depth_write: true,
        early_z: false,
        vertices: Default::default(),
    };
    let mut kb = ka;
    kb.write_alpha = !ka.write_alpha;
    let entry = |k: PipelineKey| -> Vec<u32> {
        let mut v = k.pack().to_vec();
        v.extend_from_slice(&uid.0);
        v
    };
    assert_eq!(r2.warm_specialized(&[entry(ka), entry(kb)]), 2);
    r2.finish_specialized();
    assert_eq!(
        r2.tev.module_cache_counts(),
        (0, 0),
        "finished warming must retain zero cached shader modules"
    );
}

/// Two renderers sharing one driver pipeline cache via [`Renderer::share_pipeline_cache`] both
/// build pipelines through it without loading `driver-pipelines.bin` twice.
#[test]
fn share_pipeline_cache_installs_shared_cache() {
    let Some((device, queue)) = crate::testing::device(crate::testing::FeatureSet::Player) else {
        eprintln!("skipped: no hardware GPU adapter");
        return;
    };
    let cache = Renderer::create_pipeline_cache(&device, None);
    let mut a = Renderer::with_device(device.clone(), queue.clone());
    let mut b = Renderer::with_device(device, queue);
    a.share_pipeline_cache(cache.clone());
    b.share_pipeline_cache(cache.clone());
    assert_eq!(a.cache.is_some(), cache.is_some());
    assert_eq!(b.cache.is_some(), cache.is_some());
    assert_eq!(a.tev.maker.cache.is_available(), cache.is_some());
    assert_eq!(b.tev.maker.cache.is_available(), cache.is_some());
}

/// Draws that differ only in draw-uniform wrap modes (`wrap_s`/`wrap_t`), fog mode/range,
/// epilogue flags (`RGBA6`, dither, `dst_alpha`, early-z depth select), or discarding alpha-test
/// opcodes collapse to the same `Uid` (preserving `can_discard = false` for always-pass draws)
/// and produce bit-identical color and depth compared to the uber shader.
#[test]
fn collapsed_uid_matches_uber_across_wrap_fog_epilogue_and_alpha_ops() {
    let Some(mut r) = renderer() else {
        eprintln!("skipped: no hardware GPU adapter");
        return;
    };
    if crate::needs::serial(&r.device) {
        eprintln!("skipped: GL draws no specialized shader");
        return;
    }
    let mut rng = Rng(0xA11C_E501_C011_A95E);
    let (ids, levels) = textures(&mut r, &mut rng);
    let vs = quad(&mut rng);

    let make_base = || {
        let mut s = State::new();
        s.bp[0x00] = 1; // 1 tex coord, 1 TEV stage
        s.bp[0x28] = 1 << 6; // stage 0 samples map 0, ras0
        s.bp[0x80] = 1 << 4 | 1 << 7; // linear mag & min, clamp wrap
        s.bp[0x88] = 15 | (15 << 10); // 16x16 map 0
        s.bp[0xC0] = 15 << 12 | 15 << 8 | 15 << 4 | 8 | 1 << 19;
        s.bp[0xC1] = 7 << 13 | 7 << 10 | 7 << 7 | 4 << 4 | 1 << 19;
        s.bp[0xF3] = 7 << 16 | 7 << 19; // always pass -> can_discard = false
        s.bp[0xEE] = 127 << 11; // fog A = 1.0
        s.bp[0xEF] = 0x80_0000;
        s.bp[0xF0] = 2;
        s.bp[0xF2] = 0xCC_8844;
        for reg in 0xE9..=0xED {
            s.bp[reg] = 0x100 | (0x200 << 12);
        }
        s
    };

    let base = make_base();
    let opaque_uid = tev::Uid::of(&base.bp, MODE_DRAW);
    assert!(!opaque_uid.can_discard());
    assert!(!opaque_uid.source(false, false).contains("discard;"));

    // Vary wrap_s/wrap_t, fog mode & range-adj, RGBA6/dither, and dst_alpha on the exact same Uid.
    let opaque_variants = [
        (0u32, 0u32, 0u32, 0u32, 0u32, 0u32),
        (1, 2, (2 << 21) | (1 << 20), (1 << 10) | 662, 1, 0),
        (2, 1, 4 << 21, 0, 1 | (1 << 6), (1 << 8) | 0xA5),
        (3, 0, 5 << 21, (1 << 10) | 600, 1, 0),
        (1, 1, 6 << 21, 0, 0, (1 << 8) | 0x3C),
        (2, 2, 7 << 21, (1 << 10) | 662, 1, (1 << 8) | 0xFF),
    ];
    for (idx, &(ws, wt, f1, e8, pe, dst_a)) in opaque_variants.iter().enumerate() {
        let mut s = make_base();
        s.bp[0x80] = (1 << 4) | (1 << 7) | ws | (wt << 2);
        s.bp[0xF1] = f1;
        s.bp[0xE8] = e8;
        s.bp[0x41] = if idx % 2 == 1 { 1 << 2 } else { 0 }; // toggle dither (blend off)
        s.bp[0x42] = dst_a;
        s.bp[0x43] = pe;
        assert_eq!(
            tev::Uid::of(&s.bp, MODE_DRAW),
            opaque_uid,
            "opaque variant {idx} must share one collapsed Uid"
        );
        let uber = draw(&mut r, &s, &vs, ids, levels, MODE_DRAW, TevMode::Off);
        let spec = draw(&mut r, &s, &vs, ids, levels, MODE_DRAW, TevMode::Sync);
        assert_eq!(uber, spec, "opaque variant {idx} differed from uber");
    }

    // All discarding alpha-compare opcodes share a single `can_discard = true` Uid and match uber.
    let mut discard_base = make_base();
    discard_base.bp[0xF3] = (4 << 16) | (7 << 19) | 64; // > 64 && ALWAYS
    let discard_uid = tev::Uid::of(&discard_base.bp, MODE_DRAW);
    assert!(discard_uid.can_discard());
    assert_ne!(discard_uid, opaque_uid);
    assert!(discard_uid.source(false, false).contains("discard;"));

    let alpha_ops = [
        (4 << 16) | (7 << 19) | 64,                          // a > 64 && ALWAYS
        (1 << 16) | (7 << 19) | 180,                         // a < 180 && ALWAYS
        (6 << 16) | (3 << 19) | 32 | (200 << 8),             // a >= 32 && a <= 200
        (2 << 16) | (5 << 19) | (1 << 22) | 128 | (64 << 8), // a == 128 || a != 64
        (4 << 16) | (4 << 19) | (2 << 22) | 50 | (150 << 8), // (a > 50) ^ (a > 150)
        0,                                                   // NEVER && NEVER (all discard)
    ];
    for (idx, &f3) in alpha_ops.iter().enumerate() {
        let mut s = make_base();
        s.bp[0xF3] = f3;
        s.bp[0x80] = (1 << 4) | (1 << 7) | ((idx as u32) & 3) | (((idx as u32 + 1) & 3) << 2);
        s.bp[0xF1] = if idx % 2 == 0 { 2 << 21 } else { 0 };
        assert_eq!(
            tev::Uid::of(&s.bp, MODE_DRAW),
            discard_uid,
            "discard variant {idx} must share one collapsed Uid"
        );
        let uber = draw(&mut r, &s, &vs, ids, levels, MODE_DRAW, TevMode::Off);
        let spec = draw(&mut r, &s, &vs, ids, levels, MODE_DRAW, TevMode::Sync);
        assert_eq!(uber, spec, "discard variant {idx} differed from uber");
    }
    // Only 2 specialized pipelines (opaque + discard) should have been compiled across all 12 draws!
    assert_eq!(r.tev.stats.made, 2);
}

/// A managed [`crate::SharedPipelineCache`] loads lazily on first compilation, saves and drops its
/// in-memory `VkPipelineCache` once background compilation goes idle, and reloads cleanly when an
/// unseen pipeline is compiled later.
#[test]
fn managed_pipeline_cache_releases_when_idle_and_reloads_on_demand() {
    let Some((device, queue)) = crate::testing::device(crate::testing::FeatureSet::Player) else {
        eprintln!("skipped: no hardware GPU adapter");
        return;
    };
    if crate::needs::serial(&device) || !device.features().contains(wgpu::Features::PIPELINE_CACHE)
    {
        eprintln!("skipped: no async PIPELINE_CACHE on this device");
        return;
    }
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    };
    let stored: Arc<Mutex<Option<Vec<u8>>>> = Arc::new(Mutex::new(None));
    let loads = Arc::new(AtomicUsize::new(0));
    let saves = Arc::new(AtomicUsize::new(0));
    let cache = crate::SharedPipelineCache::managed(
        device.clone(),
        {
            let stored = stored.clone();
            let loads = loads.clone();
            move || {
                loads.fetch_add(1, Ordering::Relaxed);
                stored.lock().unwrap().clone()
            }
        },
        {
            let stored = stored.clone();
            let saves = saves.clone();
            move |bytes| {
                saves.fetch_add(1, Ordering::Relaxed);
                *stored.lock().unwrap() = Some(bytes.to_vec());
            }
        },
    );
    assert!(cache.is_available());
    assert!(!cache.is_loaded(), "managed cache must load lazily");
    assert_eq!(loads.load(Ordering::Relaxed), 0);

    let mut r = Renderer::with_device(device, queue);
    r.share_managed_pipeline_cache(cache.clone());
    r.tev.mode = TevMode::Async;

    let mut rng = Rng(0xCAFE_BABE_1234_5678);
    let make_entry = |rng: &mut Rng| {
        let s = state(rng);
        let key = PipelineKey {
            early_z: false,
            ..Renderer::pipeline_key(&s)
        };
        let mut entry = key.pack().to_vec();
        entry.extend_from_slice(&tev::Uid::of(&s.bp, MODE_DRAW).0);
        entry
    };

    // Warm first pipeline: shader worker loads cache, compiles, then releases when idle.
    assert_eq!(r.warm_specialized(&[make_entry(&mut rng)]), 1);
    r.finish_specialized();
    wait_until("managed cache was not released after idle drain", || {
        !cache.is_loaded()
    });
    assert_eq!(loads.load(Ordering::Relaxed), 1);
    assert!(
        saves.load(Ordering::Relaxed) >= 1,
        "dirty cache should save before release"
    );

    // Compile a second unseen pipeline later: reloads from saved bytes, then releases again.
    let saves_before = saves.load(Ordering::Relaxed);
    assert_eq!(r.warm_specialized(&[make_entry(&mut rng)]), 1);
    r.finish_specialized();
    wait_until("managed cache was not released after second burst", || {
        !cache.is_loaded()
    });
    assert_eq!(loads.load(Ordering::Relaxed), 2);
    assert!(
        saves.load(Ordering::Relaxed) > saves_before,
        "second compile burst should persist updated cache before release"
    );

    // Preloading warms the cache for render-thread `lease_loaded()` without marking it dirty, so
    // releasing an unused preloaded cache never triggers a redundant save.
    let saves_after_bursts = saves.load(Ordering::Relaxed);
    cache.preload();
    assert!(cache.is_loaded());
    {
        let render_lease = cache.lease_loaded();
        assert!(
            render_lease.as_ref().is_some(),
            "preloaded cache must be available to render-thread lease_loaded()"
        );
    }
    assert!(cache.release_if_idle());
    assert!(!cache.is_loaded());

    // Preload again without compiling anything: release must skip saving (not dirty).
    let saves_before_clean = saves.load(Ordering::Relaxed);
    cache.preload();
    assert!(cache.is_loaded());
    assert!(cache.release_if_idle());
    assert_eq!(
        saves.load(Ordering::Relaxed),
        saves_before_clean,
        "preloaded cache with no compiles must not invoke saver on idle release"
    );
    assert!(saves_before_clean >= saves_after_bursts);

    // An active lease defers release until the lease drops and `release_if_pending` runs.
    let lease = cache.lease();
    assert!(cache.is_loaded());
    assert!(!cache.release_if_idle(), "active lease must defer release");
    assert!(cache.is_loaded());
    drop(lease);
    assert!(cache.release_if_pending());
    assert!(!cache.is_loaded());
}

#[test]
fn merge_pipelines_script_matches_uid_words() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tools/bench/merge-pipelines.py");
    let text = std::fs::read_to_string(&path).expect("read tools/bench/merge-pipelines.py");
    let found = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("UID_WORDS = "))
        .and_then(|v| v.trim().parse::<usize>().ok())
        .expect("UID_WORDS = N constant in tools/bench/merge-pipelines.py");
    assert_eq!(
        found,
        tev::UID_WORDS,
        "tools/bench/merge-pipelines.py UID_WORDS must match tev::UID_WORDS"
    );
}
