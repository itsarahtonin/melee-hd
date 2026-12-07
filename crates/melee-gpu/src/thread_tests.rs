// SPDX-License-Identifier: GPL-3.0-or-later

//! Checks that a threaded renderer let go without `into_renderer` waits for its threads: the
//! render thread holds the device, and one left running dropped its last reference while the
//! player exited on Linux, where NVIDIA's driver crashed in `vkDestroyDevice` (`free(): invalid
//! size`). Skips without a GPU adapter, or on a software one.

use std::cell::RefCell;

use melee_gx::{Memory, Sink, State};

use crate::{PendingClear, Threaded};

#[test]
fn a_threaded_renderer_let_go_waits_for_its_render_thread() {
    let Some(r) = crate::testing::renderer() else {
        return;
    };
    let mut t = Threaded::spawn(r);
    // Work that keeps the render thread busy well after it's handed over: EFBs of 8x and back,
    // made and cleared, tens of milliseconds where letting the renderer go takes microseconds.
    let state = State::new();
    for _ in 0..4 {
        t.resize_efb(&state, 8, 640 * 8);
        t.resize_efb(&state, 1, 640);
    }
    t.send_now();
    let share = t.render_share();
    drop(t);
    assert!(
        share.upgrade().is_none(),
        "the render thread still runs after its renderer was let go"
    );
}

struct Ram(RefCell<Vec<u8>>);

impl Memory for Ram {
    fn read(&self, phys: u32, out: &mut [u8]) {
        let at = phys as usize;
        out.copy_from_slice(&self.0.borrow()[at..at + out.len()]);
    }
}

fn copy_state(format: u32, w: u32, h: u32, addr: u32, stride: u32) -> (State, u32) {
    let mut s = State::new();
    s.bp[0x43] = 0; // RGB8_Z24
    s.bp[0x4A] = (w - 1) | (h - 1) << 10;
    s.bp[0x4B] = addr >> 5;
    s.bp[0x4D] = stride >> 5;
    s.track_changes();
    (s, (format * 2) << 3 | 0x52 << 24)
}

/// `Threaded::take_written` preserves GPU-format copies requested via `set_copies_to_memory`,
/// attaching the pre-copy memory snapshot (`before`).
#[test]
fn copies_to_memory_returns_written_rows_with_before_snapshot() {
    let Some(mut r) = crate::testing::renderer() else {
        return;
    };
    r.pending_clear = PendingClear {
        color: Some([0x10, 0x80, 0xE0, 0xFF]),
        depth: Some(0x80_0000),
    };
    let mut t = Threaded::spawn_synced(r);
    t.set_keep_before(true);
    let ram = Ram(RefCell::new(vec![0x5A; 0x20_0000]));
    let addr = 0x0004_0000;
    // Format 4 (RGB565) is kept on the GPU unless also written back via `copies_to_memory`.
    t.set_copies_to_memory(vec![4]);
    let (s, v) = copy_state(4, 16, 16, addr, 4 * 32);
    t.copy(&s, v, &ram);
    let (end_s, _) = copy_state(4, 16, 16, 0, 4 * 32);
    t.copy(&end_s, 1 << 14 | 0x52 << 24, &ram);
    let written = t.take_written();
    assert!(
        !written.is_empty(),
        "Threaded::take_written dropped copies_to_memory writeback"
    );
    assert!(written.iter().any(|w| w.address == addr));
    for w in &written {
        assert_eq!(
            w.before.as_deref(),
            Some(vec![0x5A; w.bytes.len()].as_slice()),
            "missing pre-copy snapshot on copies_to_memory writeback"
        );
    }
}

/// `Threaded::take_written` still hands back rows when the render thread fell back to CPU
/// encoding (`Renderer::on_cpu`) even though the game thread did not snapshot `before`.
#[test]
fn on_cpu_fallback_returns_written_rows_instead_of_dropping() {
    let Some(mut r) = crate::testing::renderer() else {
        return;
    };
    let addr = 0x0004_0000;
    // Simulate a prior `materialize` having demoted this address to CPU encoding on the render
    // thread.
    r.on_cpu.insert(
        addr,
        (
            crate::copy::Footprint {
                address: addr,
                stride: 512,
                row_bytes: 512,
                rows: 1,
            },
            0,
        ),
    );
    let mut t = Threaded::spawn_synced(r);
    let ram = Ram(RefCell::new(vec![0x3C; 0x20_0000]));
    let (s, v) = copy_state(5, 16, 16, addr, 4 * 32);
    t.copy(&s, v, &ram);
    let (end_s, _) = copy_state(5, 16, 16, 0, 4 * 32);
    t.copy(&end_s, 1 << 14 | 0x52 << 24, &ram);
    let written = t.take_written();
    assert!(
        !written.is_empty(),
        "Threaded::take_written dropped on_cpu fallback writeback"
    );
    assert!(written.iter().any(|w| w.address == addr));
    assert!(written.iter().all(|w| w.before.is_none()));
}

/// `Threaded::send` recycles `Packets` batches back from the render thread once workers release
/// their `Arc` references, and caps oversized `data` capacities so a one-off burst does not
/// permanently ratchet subsequent batches.
#[test]
fn send_recycles_batches_and_caps_oversized_data() {
    let Some(r) = crate::testing::renderer() else {
        return;
    };
    let mut t = Threaded::spawn_synced(r);
    let ram = Ram(RefCell::new(vec![0; 0x20_0000]));
    let (end_s, _) = copy_state(4, 16, 16, 0, 4 * 32);

    // Trigger a 256 KiB burst in batch 0's `data`, then flush a frame so it travels through
    // workers and the render thread and returns via `spare_batches`.
    t.push_test_data(256 * 1024);
    t.copy(&end_s, 1 << 14 | 0x52 << 24, &ram);
    // Synced `copy` waits for `done.frames` before returning, and `run` recycles the batch right
    // after `for packet in &batch.packets`; run several more frames so recycled batches return.
    for _ in 0..4 {
        t.copy(&end_s, 1 << 14 | 0x52 << 24, &ram);
    }
    assert!(
        t.recycled_batches > 0,
        "expected Threaded::send to recycle completed Packets batches"
    );
    assert!(
        t.batch_data_capacity() <= 64 * 1024,
        "batch data capacity ratcheted to {} bytes after burst",
        t.batch_data_capacity()
    );
    let _ = t.into_renderer();
}

/// `Threaded` disables default mid-frame `FLUSH_AT` splits when `gpu_transforms` is enabled (and
/// keeps them when transforming on the CPU), unless `MELEE_GPU_FLUSH_AT` overrides it.
#[test]
fn gpu_transforms_disables_default_flush_at() {
    if std::env::var_os("MELEE_GPU_FLUSH_AT").is_some() {
        return;
    }
    let Some(mut r_gpu) = crate::testing::renderer() else {
        return;
    };
    r_gpu.gpu_transforms = true;
    let r_gpu = Threaded::spawn_synced(r_gpu).into_renderer();
    assert_eq!(r_gpu.flush_at, None);

    let Some(mut r_cpu) = crate::testing::renderer() else {
        return;
    };
    r_cpu.gpu_transforms = false;
    let r_cpu = Threaded::spawn_synced(r_cpu).into_renderer();
    assert_eq!(r_cpu.flush_at, Some(160));
}

/// `Threaded::send_textures` skips reading and hashing mutable backing memory for a live packed
/// GPU-resident EFB copy sampled in its own format and size, and resumes reading if the copy is
/// overwritten or sampled with a different format.
#[test]
fn send_textures_skips_read_for_live_packed_gpu_copy() {
    use melee_gx::texture::{SETIMAGE0, SETIMAGE3, reg};
    use std::cell::Cell;

    struct CountingRam {
        bytes: RefCell<Vec<u8>>,
        reads: Cell<usize>,
    }
    impl Memory for CountingRam {
        fn read(&self, phys: u32, out: &mut [u8]) {
            self.reads.set(self.reads.get() + 1);
            let at = phys as usize;
            out.copy_from_slice(&self.bytes.borrow()[at..at + out.len()]);
        }
    }

    let Some(r) = crate::testing::renderer() else {
        return;
    };
    let mut t = Threaded::spawn_synced(r);
    let ram = CountingRam {
        bytes: RefCell::new(vec![0x22; 0x20_0000]),
        reads: Cell::new(0),
    };
    let addr = 0x0004_0000;
    // Record a packed 16x16 RGB565 GPU copy.
    let (copy_s, copy_v) = copy_state(4, 16, 16, addr, 4 * 32);
    t.copy(&copy_s, copy_v, &ram);

    // Draw state sampling map 0 at `addr` as 16x16 RGB565 (1 level).
    let mut draw_s = State::new();
    draw_s.bp[0x28] = 1 << 6; // TREF0: enable map 0 on stage 0
    draw_s.bp[reg(SETIMAGE0, 0)] = 15 | (15 << 10) | (4 << 20);
    draw_s.bp[reg(SETIMAGE3, 0)] = addr >> 5;
    draw_s.track_changes();

    // Footprint check reads 4 probe bytes once; texture read would read the whole 512-byte image.
    ram.reads.set(0);
    t.send_textures(&draw_s, &ram);
    // Only the footprint probe read (if any); no full texture read occurred and `held` is empty.
    assert!(
        t.held_count() == 0,
        "live packed GPU copy should not be hashed or sent via Packet::Memory"
    );

    // Sampling the same address in a different format (RGB5A3 = 5) demotes to CPU and reads RAM.
    let mut mismatch_s = draw_s;
    mismatch_s.bp[reg(SETIMAGE0, 0)] = 15 | (15 << 10) | (5 << 20);
    t.send_textures(&mismatch_s, &ram);
    assert!(
        t.held_count() > 0,
        "mismatched format sample must fall back to reading and sending backing memory"
    );
    let _ = t.into_renderer();
}

/// With `keep_before` opted in, a GPU-supported format copy to an address previously demoted into
/// `on_cpu` (without `copies_to_memory`) still snapshots pre-copy backing bytes into
/// `Written::before`.
#[test]
fn on_cpu_demoted_copy_captures_before_snapshot_when_opted_in() {
    let Some(mut r) = crate::testing::renderer() else {
        return;
    };
    r.pending_clear = PendingClear {
        color: Some([0x20, 0x90, 0xD0, 0xFF]),
        depth: Some(0x80_0000),
    };
    let addr = 0x0004_0000;
    let (s, v) = copy_state(4, 16, 16, addr, 4 * 32);
    let fp = crate::copy::footprint(&s, v).expect("copy footprint");
    r.on_cpu.insert(addr, (fp, 0));
    let mut t = Threaded::spawn_synced(r);
    t.set_keep_before(true);
    let ram = Ram(RefCell::new(vec![0x5A; 0x20_0000]));
    // Format 4 (RGB565) is normally GPU-only, but `on_cpu` demotes it to CPU writeback.
    t.copy(&s, v, &ram);
    let (end_s, _) = copy_state(4, 16, 16, 0, 4 * 32);
    t.copy(&end_s, 1 << 14 | 0x52 << 24, &ram);
    let written = t.take_written();
    assert!(
        !written.is_empty(),
        "on_cpu-demoted copy must emit Written rows"
    );
    for w in &written {
        assert_eq!(
            w.before.as_deref(),
            Some(vec![0x5A; w.bytes.len()].as_slice()),
            "opt-in keep_before must snapshot pre-copy bytes for on_cpu-demoted copies"
        );
    }
    let _ = t.into_renderer();
}

/// Threaded texture source snapshots evict oldest entries when exceeding `held_budget` while
/// keeping textures sampled by the current draw resident.
#[test]
fn threaded_held_memory_respects_budget_and_evicts_oldest() {
    use melee_gx::texture::{SETIMAGE0, SETIMAGE3, reg};

    let Some(r) = crate::testing::renderer() else {
        return;
    };
    let mut t = Threaded::spawn_synced(r);
    // Each 16x16 RGBA8 texture is 1024 bytes; budget of 2048 bytes holds at most 2 snapshots.
    t.set_held_budget(2048);

    struct ViewRam(Vec<u8>);
    impl Memory for ViewRam {
        fn read(&self, phys: u32, out: &mut [u8]) {
            let at = phys as usize;
            out.copy_from_slice(&self.0[at..at + out.len()]);
        }
        fn view(&self, phys: u32, len: usize) -> Option<&[u8]> {
            let at = phys as usize;
            self.0.get(at..at + len)
        }
    }
    let ram = ViewRam(vec![0x77; 0x10_000]);
    let mut s = State::new();
    s.bp[0x28] = 1 << 6; // TREF0: enable map 0 on stage 0
    s.bp[reg(SETIMAGE0, 0)] = 15 | (15 << 10) | (6 << 20); // 16x16 RGBA8 = 1024 bytes
    s.track_changes();

    for k in 0..4u32 {
        s.bp[reg(SETIMAGE3, 0)] = (0x1000 + k * 0x1000) >> 5;
        t.send_textures(&s, &ram);
    }
    assert!(
        t.held_bytes() <= 2048,
        "held source bytes ({}) must stay within 2048-byte budget",
        t.held_bytes()
    );
    assert_eq!(t.held_count(), 2);
    t.send_now();
    let _ = t.into_renderer();
}

/// Early-out draws (such as empty scissor) that sample a live GPU-resident EFB copy must refresh
/// `Renderer::gpu_copies`'s `last_used` in lockstep with `Threaded::send_textures` so the copy is
/// not evicted on the render thread while the game thread still assumes it is resident.
#[test]
fn early_out_draw_keeps_gpu_copy_alive_in_lockstep_with_threaded() {
    use melee_gx::texture::{SETIMAGE0, SETIMAGE3, reg};

    let Some(r) = crate::testing::renderer() else {
        return;
    };
    let mut t = Threaded::spawn_synced(r);
    let ram = Ram(RefCell::new(vec![0x33; 0x20_0000]));
    let addr = 0x0004_0000;
    let (mut s, copy_v) = copy_state(4, 16, 16, addr, 4 * 32);
    t.copy(&s, copy_v, &ram);

    s.bp[0x20] = (100 << 12) | 100; // scissor top-left > bottom-right -> empty scissor
    s.bp[0x21] = (50 << 12) | 50;
    s.bp[0x28] = 1 << 6; // TREF0: enable map 0 on stage 0
    s.bp[reg(SETIMAGE0, 0)] = 15 | (15 << 10) | (4 << 20);
    s.bp[reg(SETIMAGE3, 0)] = addr >> 5;
    s.track_changes();

    let empty_draw = melee_gx::Draw {
        primitive: 0x90,
        vat: 0,
        count: 0,
        layout: &[],
        data: &[],
        fetched: false,
    };

    // Advance past `COPY_KEPT_FOR` (120) frames while only early-out draws sample the copy.
    for _ in 0..130 {
        t.draw(&s, &empty_draw, &ram);
        t.copy(&s, 1 << 14 | 0x52 << 24, &ram);
    }

    let r = t.into_renderer();
    assert!(
        r.gpu_copies.get(&addr).is_some(),
        "early-out draws sampling a GPU copy must prevent render-thread eviction while Threaded tracks it"
    );
}

/// Narrowing a GPU-resident EFB copy at the same base address (such as Pokemon Stadium changing
/// aspect ratio) preserves uncovered tail rows in `copies` without demoting `address` into
/// `on_cpu`, so subsequent refreshes at that address stay on the fast GPU-copy path.
#[test]
fn narrowing_gpu_copy_at_same_address_keeps_address_on_gpu() {
    let Some(mut r) = crate::testing::renderer() else {
        return;
    };
    r.pending_clear = PendingClear {
        color: Some([0x18, 0x60, 0xB0, 0xFF]),
        depth: Some(0x80_0000),
    };
    let mut t = Threaded::spawn_synced(r);
    let ram = Ram(RefCell::new(vec![0x44; 0x20_0000]));
    let addr = 0x0004_0000;
    // Initial wider 32x16 RGB565 GPU copy at `addr`.
    let (wide_s, wide_v) = copy_state(4, 32, 16, addr, 8 * 32);
    t.copy(&wide_s, wide_v, &ram);
    // Narrower 16x16 RGB565 GPU copy at the same `addr`, followed by a second refresh.
    let (narrow_s, narrow_v) = copy_state(4, 16, 16, addr, 4 * 32);
    t.copy(&narrow_s, narrow_v, &ram);
    t.copy(&narrow_s, narrow_v, &ram);
    let (end_s, _) = copy_state(4, 16, 16, 0, 4 * 32);
    t.copy(&end_s, 1 << 14 | 0x52 << 24, &ram);

    let r = t.into_renderer();
    assert!(
        !r.on_cpu.contains_key(&addr),
        "narrowing a GPU copy at the same base address must not demote it to on_cpu"
    );
    assert!(
        r.gpu_copies.get(&addr).is_some(),
        "narrowed copy at the same base address must remain GPU-resident"
    );
}

/// An early-out (empty-scissor or fully-culled) draw that samples a GPU copy with mismatched
/// format/size must not demote `Threaded`'s GPU-copy tracking, so a subsequent exact-match draw
/// keeps hitting the GPU copy without hashing or uploading backing RAM.
#[test]
fn culled_mismatch_then_exact_keeps_gpu_copy_on_threaded() {
    use melee_gx::texture::{SETIMAGE0, SETIMAGE3, reg};

    let Some(r) = crate::testing::renderer() else {
        return;
    };
    let mut t = Threaded::spawn_synced(r);
    let ram = Ram(RefCell::new(vec![0x55; 0x20_0000]));
    let addr = 0x0004_0000;
    let (mut s, copy_v) = copy_state(4, 16, 16, addr, 4 * 32);
    t.copy(&s, copy_v, &ram);

    // 1. Empty-scissor draw sampling `addr` with a mismatched size (32x16).
    s.bp[0x00] = 0;
    s.bp[0x20] = (100 << 12) | 100;
    s.bp[0x21] = (50 << 12) | 50;
    s.bp[0x28] = 1 << 6;
    s.bp[reg(SETIMAGE0, 0)] = 31 | (15 << 10) | (4 << 20); // mismatched 32x16
    s.bp[reg(SETIMAGE3, 0)] = addr >> 5;
    s.track_changes();
    let empty_scissor_draw = melee_gx::Draw {
        primitive: 0x90,
        vat: 0,
        count: 3,
        layout: &[],
        data: &[],
        fetched: false,
    };
    t.draw(&s, &empty_scissor_draw, &ram);
    assert_eq!(
        t.held_count(),
        0,
        "empty-scissor mismatched draw must neither demote the GPU copy nor hash/send backing RAM"
    );

    // 2. Non-empty scissor + non-zero viewport, cull-all (`cull == 3`) quads2 (`0x88`) draw with
    // mismatched size.
    let vp = [320.0f32, -240.0, 16_777_215.0, 662.0, 582.0, 16_777_215.0];
    for (i, v) in vp.into_iter().enumerate() {
        s.xf[melee_gx::xform::VIEWPORT + i] = v.to_bits();
    }
    s.bp[0x00] = 3 << 14; // GENMODE cull = all
    s.bp[0x20] = (342 << 12) | 342;
    s.bp[0x21] = ((342 + 639) << 12) | (342 + 527);
    s.bp[0x59] = (171 << 10) | 171;
    let (eff_scissor, _) = crate::Renderer::scissor(&s, &melee_gx::xform::Viewport::of(&s.xf));
    assert!(
        eff_scissor[2] > 0 && eff_scissor[3] > 0,
        "cull-only 0x88 test must have a non-empty effective scissor"
    );
    let culled_quads2 = melee_gx::Draw {
        primitive: 0x88,
        vat: 0,
        count: 4,
        layout: &[],
        data: &[],
        fetched: false,
    };
    t.draw(&s, &culled_quads2, &ram);
    assert_eq!(
        t.held_count(),
        0,
        "fully culled 0x88 quads2 draw with non-empty scissor must not demote or upload RAM"
    );

    // Subsequent normal exact-match sample at 16x16 must still hit the GPU copy with zero RAM uploads.
    s.bp[0x00] = 0;
    s.bp[0x20] = 0;
    s.bp[0x21] = (15 << 12) | 15;
    s.bp[reg(SETIMAGE0, 0)] = 15 | (15 << 10) | (4 << 20); // exact 16x16 RGB565
    t.send_textures(&s, &ram);
    assert_eq!(
        t.held_count(),
        0,
        "later exact sample must stay on the GPU copy without hashing backing RAM"
    );

    t.copy(&s, 1 << 14 | 0x52 << 24, &ram);
    let r = t.into_renderer();
    assert!(
        !r.on_cpu.contains_key(&addr),
        "early-out mismatched draw must not demote copy to on_cpu"
    );
    assert!(
        r.gpu_copies.get(&addr).is_some(),
        "GPU copy must stay resident on Renderer"
    );
}
