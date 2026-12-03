// SPDX-License-Identifier: GPL-3.0-or-later

//! Checks the fast renderer's materials as records (material.rs) on the GPU: random
//! configurations (tev_tests' states) with random values in every register the pixels don't
//! read, drawn with the uniforms' registers cut to [`material::READ`] and with all of them, and
//! drawn from records and from the registers (`push_draw`), must leave the EFB's color and
//! depth bit for bit the same. Skips without a GPU adapter, or on a software one.

use melee_gx::{Memory, State, xform};

use crate::tev_tests::{Rng, quad, read_depth, renderer, state};
use crate::{
    EFB_HEIGHT, EFB_WIDTH, Geometry, GpuVertex, PendingClear, Renderer, TevMode, material,
};

/// Texture bytes for every map: the states' images all start at address 0.
struct Bytes(Vec<u8>);

impl Memory for Bytes {
    fn read(&self, phys: u32, out: &mut [u8]) {
        for (i, b) in out.iter_mut().enumerate() {
            *b = self.0[(phys as usize + i) % self.0.len()];
        }
    }

    fn view(&self, phys: u32, len: usize) -> Option<&[u8]> {
        self.0.get(phys as usize..phys as usize + len)
    }
}

/// Whether register `r` is one a draw's pixels read.
fn read(r: usize) -> bool {
    material::READ.iter().any(|range| range.contains(&r))
}

/// The registers that name a map's texture in memory (`SETIMAGE3` and `SETTLUT`), which the
/// states leave at 0.
fn names_texture(r: usize) -> bool {
    matches!(r, 0x94..=0x9B | 0xB4..=0xBB)
}

/// A random configuration with random values in the registers the pixels don't read, and a
/// viewport: a z range and far z that let the depth test run early or not, and a width fog's
/// range adjustment reads.
fn material_state(rng: &mut Rng) -> State {
    let mut s = state(rng);
    for r in 0..256 {
        if !read(r) && !names_texture(r) {
            s.bp[r] = rng.next() & 0xFF_FFFF;
        }
    }
    let vp = xform::VIEWPORT;
    let depth = if rng.below(4) == 0 {
        8_388_607.0f32
    } else {
        16_777_215.0
    };
    s.xf[vp] = (240.0 + rng.below(160) as f32).to_bits();
    s.xf[vp + 1] = (-240.0f32).to_bits();
    s.xf[vp + 2] = depth.to_bits();
    s.xf[vp + 3] = 662.0f32.to_bits();
    s.xf[vp + 4] = 582.0f32.to_bits();
    s.xf[vp + 5] = depth.to_bits();
    s
}

/// Draws each quad with its state on a cleared EFB, from records or not, and reads back its
/// color and depth.
fn draw(
    r: &mut Renderer,
    draws: &[(State, [GpuVertex; 6])],
    mem: &Bytes,
    records: bool,
    tev: TevMode,
) -> (Vec<u8>, Vec<u8>) {
    r.tev.mode = tev;
    r.material_records = records;
    r.pending_clear = PendingClear {
        color: Some([10, 200, 30, 140]),
        depth: Some(0x80_0000),
    };
    for (s, vs) in draws {
        let tg = (s.bp[0x00] & 0xF).min(8);
        let first = r.indices.len() as u32;
        r.push_in_order(vs, tg as usize);
        let g = Geometry {
            first,
            count: vs.len() as u32,
            vertices: Default::default(),
        };
        r.push_state(s, tg, [0, 0, EFB_WIDTH, EFB_HEIGHT], &[g], mem);
    }
    r.flush();
    (r.read_efb(), read_depth(r))
}

fn same(a: &(Vec<u8>, Vec<u8>), b: &(Vec<u8>, Vec<u8>), what: &str) {
    if let Some(at) = (0..a.0.len()).find(|&j| a.0[j] != b.0[j]) {
        let p = at / 4;
        panic!(
            "{what}: color differs at ({}, {}): {:?} against {:?}",
            p % EFB_WIDTH as usize,
            p / EFB_WIDTH as usize,
            &a.0[p * 4..p * 4 + 4],
            &b.0[p * 4..p * 4 + 4]
        );
    }
    if let Some(at) = (0..a.1.len()).find(|&j| a.1[j] != b.1[j]) {
        let p = at / 4;
        panic!(
            "{what}: depth differs at ({}, {})",
            p % EFB_WIDTH as usize,
            p / EFB_WIDTH as usize
        );
    }
}

fn memory(rng: &mut Rng) -> Bytes {
    Bytes((0..1 << 16).map(|_| rng.next() as u8).collect())
}

/// The fragment shader and the pipelines read no register outside [`material::READ`]: a state
/// drawn as it is and with every other register zero leaves the same EFB.
#[test]
fn the_pixels_read_only_the_material_s_registers() {
    let Some(mut r) = renderer() else {
        eprintln!("skipped: no hardware GPU adapter");
        return;
    };
    let mut rng = Rng(0x2545_F491_4F6C_DD1D);
    let mem = memory(&mut rng);
    let mut drawn = 0;
    for i in 0..64 {
        let s = material_state(&mut rng);
        let mut cut = s.clone_state();
        cut.bp = material::read_registers(&s.bp);
        for reg in (0..256).filter(|&reg| names_texture(reg)) {
            cut.bp[reg] = s.bp[reg];
        }
        let vs = quad(&mut rng);
        let whole = draw(&mut r, &[(s, vs)], &mem, false, TevMode::Off);
        let read = draw(&mut r, &[(cut, vs)], &mem, false, TevMode::Off);
        same(&whole, &read, &format!("config {i}"));
        if whole.0.chunks(4).any(|c| c != [10, 200, 30, 140]) {
            drawn += 1;
        }
    }
    assert!(drawn > 16, "only {drawn} of 64 drew");
}

/// Draws from records leave what draws from their registers leave: each config drawn twice in
/// a flush (the second time with other colors, konstants, texture sizes and viewport width:
/// the same record with other data) and once more in the next, with the uber shader and with
/// the specialized ones.
#[test]
fn draws_from_records_draw_as_from_their_registers() {
    let Some(mut r) = renderer() else {
        eprintln!("skipped: no hardware GPU adapter");
        return;
    };
    let mut rng = Rng(0x9E6C_63D0_676A_9A99);
    let mem = memory(&mut rng);
    let mut drawn = 0;
    for i in 0..40 {
        let s = material_state(&mut rng);
        let mut other = s.clone_state();
        for c in 0..4 {
            other.color_ra[c] = rng.next() & 0x3F_FFFF;
            other.konst_bg[c] = rng.next() & 0x3F_FFFF;
        }
        for map in 0..8 {
            let at = 0x88 + (map & 3) + if map >= 4 { 0x20 } else { 0 };
            let (w, h) = (1 + rng.below(64), 1 + rng.below(64));
            other.bp[at] = other.bp[at] & !0xF_FFFF | (w - 1) | (h - 1) << 10;
        }
        other.xf[xform::VIEWPORT] = (240.0 + rng.below(160) as f32).to_bits();
        for reg in (0..256).filter(|&reg| !read(reg) && !names_texture(reg)) {
            other.bp[reg] = rng.next() & 0xFF_FFFF;
        }
        let draws = [(s.clone_state(), quad(&mut rng)), (other, quad(&mut rng))];
        let tev = if i % 5 == 0 {
            TevMode::Sync
        } else {
            TevMode::Off
        };
        let from_registers = draw(&mut r, &draws, &mem, false, tev);
        let from_records = draw(&mut r, &draws, &mem, true, tev);
        same(&from_registers, &from_records, &format!("config {i}"));
        let again = draw(&mut r, &draws, &mem, true, tev);
        same(&from_registers, &again, &format!("config {i}, again"));
        if from_registers.0.chunks(4).any(|c| c != [10, 200, 30, 140]) {
            drawn += 1;
        }
    }
    assert!(drawn > 10, "only {drawn} of 40 drew");
}

/// With texture filtering on (`Anisotropy`), draws from records filter as draws from their
/// registers do, and some draw differs from it off: the records' uniforms carry the setting.
/// Random configurations whose maps repeat and are filtered linearly, on a footprint 8 texels
/// long and 1 wide.
#[test]
fn draws_from_records_filter_textures_as_from_their_registers() {
    let Some(mut r) = renderer() else {
        eprintln!("skipped: no hardware GPU adapter");
        return;
    };
    let mut rng = Rng(0x3C6E_F372_FE94_F82B);
    let mem = memory(&mut rng);
    let mut changed = 0;
    for i in 0..24 {
        let mut s = material_state(&mut rng);
        for map in 0..8 {
            let at = (map & 3) + if map >= 4 { 0x20 } else { 0 };
            s.bp[0x80 + at] = 1 | 1 << 2 | 1 << 4 | 1 << 7;
        }
        let draws = [(s, crate::anisotropy_tests::level_quad(1.0, 8.0))];
        r.set_anisotropy(crate::Anisotropy::new(16));
        let from_registers = draw(&mut r, &draws, &mem, false, TevMode::Off);
        let from_records = draw(&mut r, &draws, &mem, true, TevMode::Off);
        same(&from_registers, &from_records, &format!("config {i}"));
        r.set_anisotropy(crate::Anisotropy::OFF);
        let off = draw(&mut r, &draws, &mem, true, TevMode::Off);
        if off != from_records {
            changed += 1;
        }
    }
    assert!(changed > 0, "texture filtering changed no draw");
}

/// Changing anisotropy mid-flush (between two draws of the same material and data before `flush`)
/// emits distinct uniforms so material records draw identically to `push_draw`.
#[test]
fn mid_flush_anisotropy_change_matches_registers() {
    let Some(mut r) = renderer() else {
        eprintln!("skipped: no hardware GPU adapter");
        return;
    };
    let mut rng = Rng(0x7A4B_219E_5512_C301);
    let mem = memory(&mut rng);
    let mut s = material_state(&mut rng);
    s.bp[0x00] = 1; // 1 texcoord, 1 stage
    s.bp[0x28] = 1 << 6; // stage 0 samples map 0
    s.bp[0x40] = 0x17;
    s.bp[0x41] = 0b11_000;
    s.bp[0x43] = 0;
    s.bp[0x80] = 1 | 1 << 2 | 1 << 4 | 1 << 7; // linear min/mag, wrap repeat
    s.bp[0x88] = 63 | 63 << 10;
    s.bp[0xC0] = 8 << 12; // c = tex color
    s.bp[0xC1] = 4 << 12; // a = tex alpha
    s.bp[0xF3] = 0xFF_0000;

    let left = crate::anisotropy_tests::level_quad(1.0, 8.0);
    let mut right = left;
    for v in &mut right {
        v.pos[0] += 0.5;
    }

    let run = |r: &mut Renderer, records: bool, second: crate::Anisotropy| -> (Vec<u8>, Vec<u8>) {
        r.tev.mode = TevMode::Off;
        r.material_records = records;
        r.pending_clear = PendingClear {
            color: Some([10, 200, 30, 140]),
            depth: Some(0x80_0000),
        };
        let tg = 1u32;
        r.set_anisotropy(crate::Anisotropy::new(16));
        let first0 = r.indices.len() as u32;
        r.push_in_order(&left, tg as usize);
        let g0 = Geometry {
            first: first0,
            count: left.len() as u32,
            vertices: Default::default(),
        };
        r.push_state(&s, tg, [0, 0, EFB_WIDTH / 2, EFB_HEIGHT], &[g0], &mem);

        // Change anisotropy mid-flush for the exact same material and data.
        r.set_anisotropy(second);
        let first1 = r.indices.len() as u32;
        r.push_in_order(&right, tg as usize);
        let g1 = Geometry {
            first: first1,
            count: right.len() as u32,
            vertices: Default::default(),
        };
        r.push_state(
            &s,
            tg,
            [EFB_WIDTH / 2, 0, EFB_WIDTH / 2, EFB_HEIGHT],
            &[g1],
            &mem,
        );
        r.flush();
        (r.read_efb(), read_depth(r))
    };

    let from_registers = run(&mut r, false, crate::Anisotropy::OFF);
    let from_records = run(&mut r, true, crate::Anisotropy::OFF);
    let both_on = run(&mut r, true, crate::Anisotropy::new(16));
    assert!(
        from_registers != both_on,
        "test setup must distinguish anisotropy on vs off"
    );
    same(
        &from_registers,
        &from_records,
        "mid-flush anisotropy change",
    );
}

/// Switching `TevMode` via `Renderer::set_tev_mode` invalidates cached material records so
/// previously cached materials start (or stop) specializing immediately.
#[test]
fn set_tev_mode_invalidates_cached_material_records() {
    let Some(mut r) = renderer() else {
        eprintln!("skipped: no hardware GPU adapter");
        return;
    };
    if crate::needs::serial(&r.device) {
        eprintln!("skipped: GL draws no specialized shader");
        return;
    }
    let mut rng = Rng(0x4123_9876_ABCD_0001);
    let mem = memory(&mut rng);
    let s = material_state(&mut rng);
    let vs = quad(&mut rng);
    r.material_records = true;

    let push_and_flush = |r: &mut Renderer| {
        r.pending_clear = PendingClear {
            color: Some([10, 200, 30, 140]),
            depth: Some(0x80_0000),
        };
        let tg = (s.bp[0x00] & 0xF).min(8);
        let first = r.indices.len() as u32;
        r.push_in_order(&vs, tg as usize);
        let g = Geometry {
            first,
            count: vs.len() as u32,
            vertices: Default::default(),
        };
        r.push_state(&s, tg, [0, 0, EFB_WIDTH, EFB_HEIGHT], &[g], &mem);
        r.flush();
    };

    r.set_tev_mode(TevMode::Off);
    push_and_flush(&mut r);
    assert_eq!(r.tev.stats.specialized_calls, 0);

    r.set_tev_mode(TevMode::Sync);
    push_and_flush(&mut r);
    assert!(
        r.tev.stats.specialized_calls > 0,
        "set_tev_mode(Sync) left cached material records unspecialized"
    );

    let before = r.tev.stats.specialized_calls;
    r.set_tev_mode(TevMode::Off);
    push_and_flush(&mut r);
    assert_eq!(
        r.tev.stats.specialized_calls, before,
        "set_tev_mode(Off) kept using specialized pipelines from cached records"
    );
}

/// `Materials::end_frame` prunes expired per-frame (`frame: Some(old)`) and stale unused
/// resolved texture entries every 60 frames while keeping current and recently used entries.
#[test]
fn end_frame_prunes_expired_and_stale_resolved_textures() {
    let mut materials = material::Materials::default();
    let expired_per_frame = [1, 0, 0, 0, 0];
    let current_per_frame = [2, 0, 0, 0, 0];
    let stale_persistent = [3, 0, 0, 0, 0];
    let recent_persistent = [4, 0, 0, 0, 0];

    materials.insert_test_texture(expired_per_frame, Some(59), 59);
    materials.insert_test_texture(current_per_frame, Some(60), 60);
    materials.insert_test_texture(stale_persistent, None, 0);
    materials.insert_test_texture(recent_persistent, None, 120);

    // Non-multiple of 60 does not prune.
    materials.end_frame(59);
    assert_eq!(materials.texture_count(), 4);

    // Frame 60 prunes the expired per-frame entry (frame 59 != 60) and keeps the rest.
    materials.end_frame(60);
    assert!(!materials.has_texture(&expired_per_frame));
    assert!(materials.has_texture(&current_per_frame));
    assert!(materials.has_texture(&stale_persistent));
    assert!(materials.has_texture(&recent_persistent));

    // Frame 660 prunes the now-expired per-frame entry and the stale persistent entry
    // (660 - 0 >= 600), while keeping the recently used entry (660 - 120 = 540 < 600).
    materials.end_frame(660);
    assert!(!materials.has_texture(&current_per_frame));
    assert!(!materials.has_texture(&stale_persistent));
    assert!(materials.has_texture(&recent_persistent));
}

/// A cache hit in `Renderer::material_textures` refreshes `Resolved::last_used` so repeatedly
/// sampled textures survive `Materials::end_frame`, while un-hit and per-frame entries are pruned.
#[test]
fn material_textures_hit_refreshes_last_used_and_end_frame_prunes_stale() {
    let Some(mut r) = renderer() else {
        eprintln!("skipped: no hardware GPU adapter");
        return;
    };
    struct DynamicMem(Vec<u8>);
    impl Memory for DynamicMem {
        fn read(&self, phys: u32, out: &mut [u8]) {
            for (i, b) in out.iter_mut().enumerate() {
                *b = self.0[(phys as usize + i) % self.0.len()];
            }
        }
    }

    let mut rng = Rng(0x51C0_FFEE_1234_5678);
    let stable_mem = memory(&mut rng);
    let dynamic_mem = DynamicMem(stable_mem.0.clone());

    let tex_state = |addr: u32| {
        let mut s = State::new();
        s.bp[0x88] = 7 | (7 << 10) | (6 << 20); // 8x8 RGBA8
        s.bp[0x94] = addr >> 5;
        s
    };
    let s_kept = tex_state(0x0000);
    let s_stale = tex_state(0x1000);
    let s_per_frame = tex_state(0x2000);

    // Frame 1: resolve all three textures (two stable, one per-frame).
    r.frame = 1;
    let _ = r.material_textures(&s_kept, 1, &stable_mem);
    let _ = r.material_textures(&s_stale, 1, &stable_mem);
    let _ = r.material_textures(&s_per_frame, 1, &dynamic_mem);
    assert_eq!(r.materials.texture_count(), 3);

    // Frame 300: hit only `s_kept` (must refresh its `last_used` to 300).
    r.frame = 300;
    let kept_before = r.materials.stats.textures_kept;
    let _ = r.material_textures(&s_kept, 1, &stable_mem);
    assert_eq!(r.materials.stats.textures_kept, kept_before + 1);

    // Frame 660: `s_per_frame` (frame 1 != 660) and `s_stale` (660 - 1 >= 600) are pruned,
    // while `s_kept` (660 - 300 = 360 < 600) survives.
    r.materials.end_frame(660);
    assert_eq!(
        r.materials.texture_count(),
        1,
        "only the recently hit texture entry should survive end_frame(660)"
    );
}

trait CloneState {
    fn clone_state(&self) -> State;
}

impl CloneState for State {
    fn clone_state(&self) -> State {
        let mut s = State::new();
        s.bp = self.bp;
        s.cp = self.cp;
        s.xf.clone_from(&self.xf);
        s.tmem.clone_from(&self.tmem);
        (s.color_ra, s.color_bg, s.konst_ra, s.konst_bg) =
            (self.color_ra, self.color_bg, self.konst_ra, self.konst_bg);
        s
    }
}
