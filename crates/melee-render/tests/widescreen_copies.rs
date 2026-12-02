//! Widescreen proportions of EFB-to-texture copy cameras and full-screen copy draws, checked on
//! real rendered frames at 16:9 and 21:9 against 73:60, on both the exact and fast renderers:
//!
//! - End-of-match results screen portraits (`ResultsCopy`: losers' clapping portraits in both
//!   flames and columns, and winners' snapshot portrait once their pose finishes).
//! - Classic's horde intro splashes (`IntroCopy`: Team Mario portraits).
//! - Single-player trophy fall cut 1 (`ToyFallCopy`: both the falling fighter's offscreen copy
//!   and the frame's recursive blue-tinted feedback copy).
//! - Single-player stage clear screen (`BlurCopy` / `Draw::Blur`: the frozen match blurred and
//!   tinted across the full widescreen frame without squashing or black pillarboxes).
//!
//! Skips without `SSBM_DISC`, `SSBM_RS_LOCAL`, or a hardware GPU (fails under
//! `MELEE_CHECKS_REQUIRE_DATA=1`).

use std::path::Path;
use std::sync::OnceLock;

use melee_data::disc::Disc;
use melee_render::frame::{Frames, GAME_ASPECT};
use melee_render::gpu::{Frame, Gpu};
use melee_sim::game::inputs::Recording;
use melee_sim::game::session::{Console, Session, Setup};
use melee_sim::game::vs_match::DiscFile;
use melee_sim::hsd::display::Draw;
use melee_sim::input::controller::PadData;

const SCALE: u32 = 2;
const ASPECT_16_9: f32 = 16.0 / 9.0;
const ASPECT_21_9: f32 = 21.0 / 9.0;

/// Tolerances for comparing the 73:60 middle strip of a 2x widescreen frame against the 2x 73:60
/// frame: worst 16x16 console block signed mean channel error (`melee-render-check scaled`'s
/// `block_means`) and overall PSNR. Broken offscreen copies fail these by 40 to 100+ levels.
const MAX_BLOCK_ERR: f64 = 12.0;
const MIN_PSNR: f64 = 30.0;

fn shared_specialized() -> melee_gpu::SharedSpecialized {
    static SHARED: OnceLock<melee_gpu::SharedSpecialized> = OnceLock::new();
    SHARED
        .get_or_init(melee_gpu::SharedSpecialized::default)
        .clone()
}

struct SessionConsole<'a> {
    reads: &'a [PadData],
    next: usize,
    disc: &'a Disc,
}

impl Console for SessionConsole<'_> {
    fn read_pads(&mut self) -> PadData {
        let pads = self.reads[self.next.min(self.reads.len() - 1)];
        self.next += 1;
        pads
    }

    fn unread(&mut self, n: usize) {
        self.next -= n;
    }

    fn entrynum(&mut self, path: &str) -> Option<i32> {
        self.disc.entrynum(path.trim_start_matches('/')).ok()
    }

    fn file_info(&mut self, path: &str) -> (i32, u32) {
        let path = path.trim_start_matches('/');
        self.disc
            .file_info(path)
            .unwrap_or_else(|e| panic!("{path}: {e}"))
    }

    fn file(&mut self, path: &str) -> DiscFile {
        let path = path.trim_start_matches('/');
        DiscFile {
            entrynum: self
                .disc
                .entrynum(path)
                .unwrap_or_else(|e| panic!("{path}: {e}")),
            bytes: self
                .disc
                .read_file(path)
                .unwrap_or_else(|e| panic!("{path}: {e}")),
        }
    }
}

fn efb_width(scale: u32, aspect: f32) -> u32 {
    (480.0 * scale as f32 * aspect / 2.0).round() as u32 * 2
}

struct ViewDrawer {
    label: &'static str,
    frames: Frames,
    gpu: Gpu,
}

impl ViewDrawer {
    fn new(label: &'static str, aspect: f32, fast: bool, dol: &[u8]) -> Option<Self> {
        let mut r = melee_gpu::testing::renderer()?;
        r.share_specialized(Some(shared_specialized()));
        r.resize_efb(SCALE, efb_width(SCALE, aspect));
        r.xfb_on_gpu = true;
        r.xfb_readback = true;
        let mut frames = Frames::new();
        frames.space.load_dol(dol);
        frames.hsd.widescreen = (aspect > GAME_ASPECT + 0.001).then_some(aspect);
        let gpu = if fast {
            Gpu::fast(r, true)
        } else {
            Gpu::new(r)
        };
        Some(Self { label, frames, gpu })
    }

    fn step(&mut self, s: &Session, draws: &[Draw], draw: bool) -> Option<Frame> {
        if draw {
            self.gpu
                .draw(&mut self.frames, &s.game, &s.data, draws, None)
                .into_iter()
                .last()
        } else {
            let fifo = self.frames.frame(&s.game, &s.data, draws);
            self.gpu.follow(&self.frames.space, &s.data, &fifo);
            None
        }
    }
}

struct RenderedFrame {
    exact_base: Frame,
    exact_16_9: Frame,
    exact_21_9: Frame,
    fast_base: Frame,
    fast_16_9: Frame,
    fast_21_9: Frame,
}

/// Plays a recorded `.inputs` session under `$SSBM_RS_LOCAL/lockstep/` and captures each frame
/// in `capture` across 73:60, 16:9, and 21:9 on both Exact and Fast renderers. Calls
/// `should_draw(n, draws)` on every rendered tick so frames whose EFB copies are sampled later
/// (like one-shot portraits) are drawn too.
fn render_session(
    rel_inputs: &str,
    capture: &[u32],
    mut should_draw: impl FnMut(u32, &Session, &[Draw]) -> bool,
) -> Option<Vec<(u32, RenderedFrame)>> {
    let Some(disc_path) = std::env::var_os("SSBM_DISC") else {
        melee_local_data::skip!("skipped: SSBM_DISC names no disc");
        return None;
    };
    let inputs_path = melee_local_data::ssbm_rs_local(&format!("lockstep/{rel_inputs}"));
    if !Path::new(&inputs_path).exists() {
        melee_local_data::skip!("skipped: {inputs_path} missing (set SSBM_RS_LOCAL)");
        return None;
    }
    let disc = Disc::open(&disc_path).expect("the disc");
    let dol = disc.dol().expect("main.dol");
    let mut drawers = [
        ViewDrawer::new("exact 73:60", GAME_ASPECT, false, &dol)?,
        ViewDrawer::new("exact 16:9", ASPECT_16_9, false, &dol)?,
        ViewDrawer::new("exact 21:9", ASPECT_21_9, false, &dol)?,
        ViewDrawer::new("fast 73:60", GAME_ASPECT, true, &dol)?,
        ViewDrawer::new("fast 16:9", ASPECT_16_9, true, &dol)?,
        ViewDrawer::new("fast 21:9", ASPECT_21_9, true, &dol)?,
    ];

    melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Hardware);
    let rec = Recording::read(Path::new(&inputs_path)).expect("session recording");
    let card = rec
        .card
        .as_ref()
        .map(|p| std::fs::read(p).expect("memory card"));
    let setup = Setup {
        disc: rec.disc().expect("disc header"),
        dsp: rec.dsp(),
        card,
        power_on: rec.power_on,
        dtv: rec.dtv,
        sram_flags: rec.sram_flags,
        card_pull: None,
        card_b: None,
        card_b_pull: None,
        develop: rec.developer(),
        ruleset: rec.ruleset,
    };
    let mut console = SessionConsole {
        reads: &rec.reads,
        next: 0,
        disc: &disc,
    };
    let mut s = Session::new(setup);
    s.boot(&mut console);

    let last = *capture.iter().max().expect("at least one frame");
    let mut out = Vec::new();
    let mut n = 0u32;
    loop {
        let (_, render) = s.step_tick(&mut console);
        if render {
            let draws = s.render();
            let want = capture.contains(&n);
            let draw = want || should_draw(n, &s, &draws);
            let mut frames: Vec<Option<Frame>> = drawers
                .iter_mut()
                .map(|d| d.step(&s, &draws, draw))
                .collect();
            if want {
                let mut take = |i: usize| {
                    frames[i]
                        .take()
                        .unwrap_or_else(|| panic!("frame {n} {}: no frame", drawers[i].label))
                };
                out.push((
                    n,
                    RenderedFrame {
                        exact_base: take(0),
                        exact_16_9: take(1),
                        exact_21_9: take(2),
                        fast_base: take(3),
                        fast_16_9: take(4),
                        fast_21_9: take(5),
                    },
                ));
            }
            n += 1;
            if n > last {
                break;
            }
        }
    }
    Some(out)
}

/// Crops the centered `want_w` columns of `wide` (RGB bytes) so they align with a `want_w` x `h`
/// 73:60 frame.
fn middle_rgb(wide: &Frame, want_w: u32) -> Vec<u8> {
    assert!(
        wide.width > want_w && (wide.width - want_w).is_multiple_of(2),
        "unexpected widescreen width {} against {want_w}",
        wide.width
    );
    let x0 = ((wide.width - want_w) / 2) as usize;
    let mut rgb = Vec::with_capacity((want_w * wide.height * 3) as usize);
    for y in 0..wide.height as usize {
        let row = y * wide.width as usize;
        for x in x0..x0 + want_w as usize {
            let p = &wide.rgba[(row + x) * 4..];
            rgb.extend_from_slice(&p[..3]);
        }
    }
    rgb
}

fn rgb_of(f: &Frame) -> Vec<u8> {
    let mut rgb = Vec::with_capacity((f.width * f.height * 3) as usize);
    for p in f.rgba.as_chunks::<4>().0 {
        rgb.extend_from_slice(&p[..3]);
    }
    rgb
}

/// Computes `(psnr_db, worst_block_mean, bx, by)` over whole `side` x `side` blocks.
fn compare_rgb(
    ours: &[u8],
    theirs: &[u8],
    width: u32,
    height: u32,
    side: u32,
) -> (f64, f64, u32, u32) {
    assert_eq!(ours.len(), theirs.len());
    let mut sq = 0u64;
    for (&a, &b) in ours.iter().zip(theirs) {
        let d = i64::from(a) - i64::from(b);
        sq += (d * d) as u64;
    }
    let psnr = if sq == 0 {
        f64::INFINITY
    } else {
        let mse = sq as f64 / ours.len() as f64;
        10.0 * (255.0_f64 * 255.0 / mse).log10()
    };

    let mut worst = 0.0f64;
    let (mut wx, mut wy) = (0u32, 0u32);
    let area = f64::from(side * side);
    for by in (0..=height.saturating_sub(side)).step_by(side as usize) {
        for bx in (0..=width.saturating_sub(side)).step_by(side as usize) {
            let mut sum = [0i64; 3];
            for dy in 0..side {
                let row = ((by + dy) * width + bx) as usize * 3;
                for dx in 0..side as usize {
                    let i = row + dx * 3;
                    for c in 0..3 {
                        sum[c] += i64::from(ours[i + c]) - i64::from(theirs[i + c]);
                    }
                }
            }
            let mean = sum
                .into_iter()
                .map(|s| (s as f64 / area).abs())
                .fold(0.0f64, f64::max);
            if mean > worst {
                worst = mean;
                (wx, wy) = (bx, by);
            }
        }
    }
    (psnr, worst, wx, wy)
}

fn assert_middle_matches(tag: &str, base: &Frame, wide: &Frame) {
    assert_eq!(base.height, wide.height, "{tag}: height mismatch");
    let mid = middle_rgb(wide, base.width);
    let ref_rgb = rgb_of(base);
    let side = 16 * SCALE;
    let (psnr, worst, bx, by) = compare_rgb(&mid, &ref_rgb, base.width, base.height, side);
    eprintln!(
        "  {tag}: PSNR {psnr:.2} dB, worst block {worst:.2} levels at ({}, {})",
        bx / SCALE,
        by / SCALE
    );
    assert!(
        worst <= MAX_BLOCK_ERR && psnr >= MIN_PSNR,
        "{tag} out of tolerance: PSNR {psnr:.2} dB, worst block {worst:.2} levels at ({}, {})",
        bx / SCALE,
        by / SCALE
    );
}

fn assert_all_views_match(name: &str, f: &RenderedFrame) {
    assert_middle_matches(&format!("{name} exact 16:9"), &f.exact_base, &f.exact_16_9);
    assert_middle_matches(&format!("{name} exact 21:9"), &f.exact_base, &f.exact_21_9);
    assert_middle_matches(&format!("{name} fast 16:9"), &f.fast_base, &f.fast_16_9);
    assert_middle_matches(&format!("{name} fast 21:9"), &f.fast_base, &f.fast_21_9);
}

/// Mean RGB brightness of the added left and right widescreen margins inside rows `y0..y1`.
fn margin_brightness(wide: &Frame, base_w: u32, y0: u32, y1: u32) -> (f64, f64) {
    let margin = ((wide.width - base_w) / 2) as usize;
    let (mut left_sum, mut right_sum, mut count) = (0u64, 0u64, 0u64);
    for y in y0 as usize..y1 as usize {
        let row = y * wide.width as usize;
        for x in 0..margin {
            let lp = &wide.rgba[(row + x) * 4..];
            let rp = &wide.rgba[(row + wide.width as usize - margin + x) * 4..];
            left_sum += u64::from(lp[0]) + u64::from(lp[1]) + u64::from(lp[2]);
            right_sum += u64::from(rp[0]) + u64::from(rp[1]) + u64::from(rp[2]);
            count += 3;
        }
    }
    (
        left_sum as f64 / count as f64,
        right_sum as f64 / count as f64,
    )
}

fn is_winner_slot(s: &Session, slot: usize) -> bool {
    let me = &s.game.results.fighters.state.match_end;
    let p = &me.player_standings[slot];
    if p.pkind == melee_sim::game::pl::player::PlayerKind::None {
        return false;
    }
    let place = if me.is_teams == 0 {
        p.is_big_loser
    } else {
        me.team_standings[usize::from(p.team)].is_big_loser
    };
    place == 0
}

#[test]
fn results_portraits_keep_73_60_proportions_in_widescreen() {
    let mut saw_flame_copy = false;
    let mut saw_loser_col_copy = false;
    let mut saw_winner_copy = false;
    // Frame 2450: losers clapping in flames; frame 3200: results columns with clapping loser
    // and (if taken by then) winner snapshot.
    let Some(frames) = render_session(
        "results-sessions/stock.inputs",
        &[2450, 3200],
        |n, s, draws| {
            let mut winner_copy = false;
            for d in draws {
                if let Draw::ResultsCopy { image, .. } = *d {
                    if image < 4 {
                        saw_flame_copy = true;
                    } else if image < 8 {
                        if is_winner_slot(s, usize::from(image - 4)) {
                            saw_winner_copy = true;
                            winner_copy = true;
                        } else {
                            saw_loser_col_copy = true;
                        }
                    }
                }
            }
            winner_copy || (2442..=2450).contains(&n) || (3192..=3200).contains(&n)
        },
    ) else {
        return;
    };
    assert!(
        saw_flame_copy && saw_loser_col_copy && saw_winner_copy,
        "expected loser flame ({saw_flame_copy}), loser column ({saw_loser_col_copy}), and winner snapshot ({saw_winner_copy}) copies"
    );
    for (n, f) in &frames {
        assert_all_views_match(&format!("results-stock {n}"), f);
    }
}

#[test]
fn results_winner_snapshot_keeps_73_60_proportions_in_widescreen() {
    let mut saw_winner_copy = false;
    // Team battle results: captures winners' portrait snapshots once their victory poses end
    // after flames clear.
    let Some(frames) = render_session("results-sessions/teams.inputs", &[3300], |n, s, draws| {
        let mut winner_copy = false;
        for d in draws {
            if let Draw::ResultsCopy { image, .. } = *d
                && (4..8).contains(&image)
                && is_winner_slot(s, usize::from(image - 4))
            {
                saw_winner_copy = true;
                winner_copy = true;
            }
        }
        winner_copy || (3292..=3300).contains(&n)
    }) else {
        return;
    };
    assert!(
        saw_winner_copy,
        "expected winner snapshot copy in results-teams"
    );
    for (n, f) in &frames {
        assert_all_views_match(&format!("results-teams {n}"), f);
    }
}

#[test]
fn horde_intro_portraits_keep_73_60_proportions_in_widescreen() {
    let mut saw_intro_copy = false;
    let Some(frames) = render_session(
        "recordings/classic-clear.inputs",
        &[11499],
        |n, _, draws| {
            let copy = draws.iter().any(|d| matches!(d, Draw::IntroCopy { .. }));
            if copy {
                saw_intro_copy = true;
            }
            copy || (11491..=11499).contains(&n)
        },
    ) else {
        return;
    };
    assert!(saw_intro_copy, "expected IntroCopy before frame 11499");
    assert_all_views_match("classic-horde 11499", &frames[0].1);
}

#[test]
fn toy_fall_copies_keep_73_60_proportions_in_widescreen() {
    let mut saw_fighter_copy = false;
    let mut saw_frame_copy = false;
    // Draw from 1780..=1849 so both fighter copies (every frame) and multiple 8-frame feedback
    // copies (`images[4..6]`) run.
    let Some(frames) = render_session("m6-endings-2/regend-adv.inputs", &[1849], |n, _, draws| {
        if (1780..=1849).contains(&n) {
            for d in draws {
                if let Draw::ToyFallCopy { image, clear, .. } = *d {
                    if clear {
                        saw_fighter_copy = true;
                    } else if matches!(image, 4 | 5) {
                        saw_frame_copy = true;
                    }
                }
            }
            true
        } else {
            false
        }
    }) else {
        return;
    };
    assert!(
        saw_fighter_copy && saw_frame_copy,
        "expected both fighter ({saw_fighter_copy}) and frame ({saw_frame_copy}) copies"
    );
    assert_all_views_match("toy-fall 1849", &frames[0].1);
}

#[test]
fn clear_screen_blur_fills_widescreen_without_squashing() {
    let Some(frames) = render_session("m6-1p-setups/as-win.inputs", &[6249], |n, _, _| {
        (6241..=6249).contains(&n)
    }) else {
        return;
    };
    let f = &frames[0].1;
    assert_all_views_match("clear-blur 6249", f);
    // Inside the cinema band (console lines 120..390), the added widescreen sides must show the
    // blurred stage instead of black pillarboxes.
    for (tag, base, wide) in [
        ("exact 16:9", &f.exact_base, &f.exact_16_9),
        ("exact 21:9", &f.exact_base, &f.exact_21_9),
        ("fast 16:9", &f.fast_base, &f.fast_16_9),
        ("fast 21:9", &f.fast_base, &f.fast_21_9),
    ] {
        let (left, right) = margin_brightness(wide, base.width, 120 * SCALE, 390 * SCALE);
        eprintln!("  clear-blur 6249 {tag} margins: left {left:.1}, right {right:.1}");
        assert!(
            left > 20.0 && right > 20.0,
            "clear-blur 6249 {tag}: widescreen margins are black (left {left:.1}, right {right:.1})"
        );
    }
}
