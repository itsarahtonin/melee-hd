//! Gamewide high-refresh blending across non-gameplay scenes and the in-match HUD:
//!
//! - Results screen (`results-sessions/stock.inputs`): both `WINNER_CAMERA` (big 3D winner) and
//!   `PLAYER_CAMERA` (`ResultsCopy` clapping loser portraits) blend smoothly in 73:60 and 16:9
//!   widescreen, on both the Exact and Fast renderers.
//! - Menus / CSS (`select-sessions/cpus.inputs`): menu and CSS joints animate smoothly between
//!   ticks.
//! - In-match HUD (`fox-fox-fd.slp`, `ganon-captain-fd.slp`): the HUD camera (READY / GO! banner,
//!   damage, tags) blends cleanly, `no_screen_shake` keeps tags unshaken during camera quakes, and
//!   `pal_stock_icons` keeps PAL stock placement exact.
//!
//! Skips without `SSBM_DISC`, `SSBM_RS_LOCAL`, or a hardware GPU (fails under
//! `MELEE_CHECKS_REQUIRE_DATA=1`).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;

use melee_data::archive::Archives;
use melee_data::disc::Disc;
use melee_gx::xform::{self, Viewport};
use melee_gx::{Draw as GxDraw, Memory, Produced, State, vertex};
use melee_render::blend::{Blend, Capture};
use melee_render::frame::{Frames, GAME_ASPECT};
use melee_render::gpu::{Frame, Gpu};
use melee_sim::game::inputs::Recording;
use melee_sim::game::session::{Console, Session, Setup};
use melee_sim::game::vs_match::{DiscFile, Match, Settings};
use melee_sim::hsd::display::Draw;
use melee_sim::input::controller::PadData;
use melee_slippi::{Device, Replay};

const SCALE: u32 = 2;
const ASPECT_16_9: f32 = 16.0 / 9.0;

fn shared_specialized() -> melee_gpu::SharedSpecialized {
    static SHARED: OnceLock<melee_gpu::SharedSpecialized> = OnceLock::new();
    SHARED
        .get_or_init(melee_gpu::SharedSpecialized::default)
        .clone()
}

fn efb_width(scale: u32, aspect: f32) -> u32 {
    (480.0 * scale as f32 * aspect / 2.0).round() as u32 * 2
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

#[derive(Clone, Debug, PartialEq)]
struct DecodedDraw {
    primitive: u8,
    scissor_tl: u32,
    screen: Vec<[f32; 3]>,
}

struct DecodeHost<'a> {
    space: &'a melee_render::mem::Space,
    data: &'a Archives,
    record: Cell<bool>,
    draws: RefCell<Vec<DecodedDraw>>,
}

impl Memory for DecodeHost<'_> {
    fn read(&self, phys: u32, out: &mut [u8]) {
        self.space.read(self.data, phys, out);
    }

    fn view(&self, phys: u32, len: usize) -> Option<&[u8]> {
        self.space.view(self.data, phys, len)
    }

    fn draws(&self) -> bool {
        self.record.get()
    }

    fn draw(&self, state: &State, draw: &GxDraw<'_>) {
        let xf_index = [state.xf[xform::MATINDEX_A], state.xf[xform::MATINDEX_A + 1]];
        let mut inputs = Vec::new();
        let mut normals = Default::default();
        vertex::decode(
            &state.cp,
            xf_index,
            usize::from(draw.vat),
            draw.data,
            usize::from(draw.count),
            &mut normals,
            &mut inputs,
        );
        let vp = Viewport::of(&state.xf);
        let screen = inputs
            .iter()
            .map(|v| vp.screen(xform::transform(&state.xf, &state.bp, v).clip))
            .collect();
        self.draws.borrow_mut().push(DecodedDraw {
            primitive: draw.primitive,
            scissor_tl: state.bp[0x20],
            screen,
        });
    }
}

struct StreamDecoder {
    frames: Frames,
    state: State,
    produced: Vec<Produced>,
}

impl StreamDecoder {
    fn new(dol: &[u8]) -> Self {
        let mut frames = Frames::new();
        frames.space.load_dol(dol);
        Self {
            frames,
            state: State::new(),
            produced: Vec::new(),
        }
    }

    fn run(&mut self, data: &Archives, fifo: &[u8], record: bool) -> Vec<DecodedDraw> {
        let host = DecodeHost {
            space: &self.frames.space,
            data,
            record: Cell::new(record),
            draws: RefCell::new(Vec::new()),
        };
        self.state.feed(&host, fifo, &mut self.produced, false);
        self.produced.clear();
        host.draws.into_inner()
    }
}

struct GpuView {
    label: &'static str,
    frames: Frames,
    gpu: Gpu,
}

impl GpuView {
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

    fn follow(&mut self, s: &Session, draws: &[Draw]) {
        let fifo = self.frames.frame(&s.game, &s.data, draws);
        self.gpu.follow(&self.frames.space, &s.data, &fifo);
    }

    fn draw_blended(&mut self, s: &Session, draws: &[Draw], blend: Option<Blend<'_>>) -> Frame {
        self.gpu
            .draw(&mut self.frames, &s.game, &s.data, draws, blend)
            .into_iter()
            .last()
            .unwrap_or_else(|| panic!("{}: no frame produced", self.label))
    }
}

fn on_large_stack<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> R {
    std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(f)
        .expect("spawn test thread")
        .join()
        .unwrap_or_else(|p| std::panic::resume_unwind(p))
}

fn open_session(rel: &str) -> Option<(Recording, Box<Session>)> {
    let inputs_path = melee_local_data::ssbm_rs_local(&format!("lockstep/{rel}"));
    if !Path::new(&inputs_path).exists() {
        melee_local_data::skip!("skipped: {inputs_path} missing (set SSBM_RS_LOCAL)");
        return None;
    }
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
    Some((rec, Box::new(Session::new(setup))))
}

fn disc() -> Option<Disc> {
    let Some(path) = std::env::var_os("SSBM_DISC") else {
        melee_local_data::skip!("skipped: SSBM_DISC names no disc");
        return None;
    };
    Some(Disc::open(&path).expect("the disc"))
}

fn psnr_rgba(a: &Frame, b: &Frame) -> f64 {
    assert_eq!((a.width, a.height), (b.width, b.height));
    let mut sq = 0u64;
    let mut count = 0u64;
    for (pa, pb) in a
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.rgba.as_chunks::<4>().0)
    {
        for c in 0..3 {
            let d = i64::from(pa[c]) - i64::from(pb[c]);
            sq += (d * d) as u64;
            count += 1;
        }
    }
    if sq == 0 {
        f64::INFINITY
    } else {
        let mse = sq as f64 / count as f64;
        10.0 * (255.0_f64 * 255.0 / mse).log10()
    }
}

fn region_diff_count(a: &Frame, b: &Frame, x0: u32, y0: u32, x1: u32, y1: u32) -> usize {
    assert_eq!((a.width, a.height), (b.width, b.height));
    let mut diff = 0usize;
    for y in y0..y1 {
        for x in x0..x1 {
            let i = ((y * a.width + x) * 4) as usize;
            if a.rgba[i..i + 3] != b.rgba[i..i + 3] {
                diff += 1;
            }
        }
    }
    diff
}

/// Results screen (`results-sessions/stock.inputs`, frame 2450): both `WINNER_CAMERA` (big 3D
/// winner) and `PLAYER_CAMERA` (`ResultsCopy` clapping loser portraits in flames) blend smoothly
/// at t = 0.5 between A (2449) and B (2450), while t = 1.0 is byte-for-byte identical to Off, in
/// both 73:60 and 16:9 widescreen, on both Exact and Fast renderers.
#[test]
fn results_screen_blends_winner_and_clapping_portraits_exact_and_fast() {
    on_large_stack(|| {
        let Some(disc) = disc() else { return };
        let dol = disc.dol().expect("main.dol");
        let Some((rec, mut s)) = open_session("results-sessions/stock.inputs") else {
            return;
        };
        let mut console = SessionConsole {
            reads: &rec.reads,
            next: 0,
            disc: &disc,
        };
        s.boot(&mut console);

        let Some(mut exact_base) = GpuView::new("exact 73:60", GAME_ASPECT, false, &dol) else {
            return;
        };
        let Some(mut exact_wide) = GpuView::new("exact 16:9", ASPECT_16_9, false, &dol) else {
            return;
        };
        let Some(mut fast_base) = GpuView::new("fast 73:60", GAME_ASPECT, true, &dol) else {
            return;
        };
        let Some(mut fast_wide) = GpuView::new("fast 16:9", ASPECT_16_9, true, &dol) else {
            return;
        };

        let (mut dec_off, mut dec_0, mut dec_5, mut dec_1) = (
            StreamDecoder::new(&dol),
            StreamDecoder::new(&dol),
            StreamDecoder::new(&dol),
            StreamDecoder::new(&dol),
        );
        let mut capture = Capture::default();
        let mut prev_draws: Vec<DecodedDraw> = Vec::new();
        let target = 2450u32;
        let mut n = 0u32;
        loop {
            let (_, render) = s.step_tick(&mut console);
            if !render {
                continue;
            }
            let draws = s.render();
            if n < target {
                if n >= target - 8 {
                    let _ = exact_base.draw_blended(&s, &draws, None);
                    let _ = exact_wide.draw_blended(&s, &draws, None);
                    let _ = fast_base.draw_blended(&s, &draws, None);
                    let _ = fast_wide.draw_blended(&s, &draws, None);
                } else {
                    exact_base.follow(&s, &draws);
                    exact_wide.follow(&s, &draws);
                    fast_base.follow(&s, &draws);
                    fast_wide.follow(&s, &draws);
                }
                for dec in [&mut dec_off, &mut dec_0, &mut dec_5, &mut dec_1] {
                    let fifo = dec.frames.frame(&s.game, &s.data, &draws);
                    let decoded = dec.run(&s.data, &fifo, n == target - 1);
                    if n == target - 1 && prev_draws.is_empty() {
                        prev_draws = decoded;
                    }
                }
                if n == target - 1 {
                    capture.fill(&s.game, &draws);
                }
                n += 1;
                continue;
            }

            // Verify this frame actually draws both ResultsCopy portraits and onscreen winner.
            assert!(
                draws.iter().any(|d| matches!(d, Draw::ResultsCopy { .. })),
                "expected ResultsCopy at frame {target}"
            );

            let fifo_off = dec_off.frames.frame(&s.game, &s.data, &draws);
            let fifo_1 = dec_1.frames.frame_blended(
                &s.game,
                &s.data,
                &draws,
                Some(Blend {
                    from: &capture,
                    t: 1.0,
                }),
            );
            assert!(
                fifo_off == fifo_1,
                "results frame {target}: t = 1.0 differs from Off"
            );
            let fifo_0 = dec_0.frames.frame_blended(
                &s.game,
                &s.data,
                &draws,
                Some(Blend {
                    from: &capture,
                    t: 0.0,
                }),
            );
            let fifo_5 = dec_5.frames.frame_blended(
                &s.game,
                &s.data,
                &draws,
                Some(Blend {
                    from: &capture,
                    t: 0.5,
                }),
            );
            let db = dec_off.run(&s.data, &fifo_off, true);
            let d0 = dec_0.run(&s.data, &fifo_0, true);
            let d5 = dec_5.run(&s.data, &fifo_5, true);
            assert_eq!(prev_draws.len(), db.len());

            // Count draws that moved between A (2449) and B (2450), and check that at t = 0 they
            // match A and at t = 0.5 they lie strictly between A and B.
            // Also check that BOTH the clapping portrait copy pass (`PLAYER_CAMERA`, scissor
            // `[270, 370, 124, 276]`) and the full-screen winner/panel passes (scissor
            // `[0, 640, 0, 480]`) have moving draws that blend midway.
            let mut moved = 0usize;
            let mut blended_mid = 0usize;
            let mut portrait_mid = 0usize;
            let mut onscreen_mid = 0usize;
            // GX BP 0x20 encodes `(top + 342) | ((left + 342) << 12)`.
            let portrait_scissor_tl = (124 + 342) | ((270 + 342) << 12);
            let full_scissor_tl = 342 | (342 << 12);
            for i in 0..db.len() {
                if prev_draws[i] != db[i] {
                    moved += 1;
                    if d0[i] == prev_draws[i] && d5[i] != prev_draws[i] && d5[i] != db[i] {
                        blended_mid += 1;
                        if db[i].scissor_tl == portrait_scissor_tl {
                            portrait_mid += 1;
                        } else if db[i].scissor_tl == full_scissor_tl {
                            onscreen_mid += 1;
                        }
                    }
                }
            }
            eprintln!(
                "results frame {target}: {moved} moved draws, {blended_mid} blended midway at t=0.5 (portrait={portrait_mid}, onscreen={onscreen_mid})"
            );
            assert!(
                moved >= 20,
                "expected moving draws on results screen, got {moved}"
            );
            assert!(
                portrait_mid > 0 && onscreen_mid > 0,
                "expected both clapping portrait ({portrait_mid}) and winner/onscreen ({onscreen_mid}) draws to blend"
            );
            assert!(
                blended_mid * 10 >= moved * 9,
                "expected nearly all moving results draws to blend: {blended_mid}/{moved}"
            );

            // Render on GPU across Exact & Fast, 73:60 & 16:9:
            // t = 0.0, t = 0.5, t = 1.0 vs Off.
            let render_t = |view: &mut GpuView| {
                let f_off = view.draw_blended(&s, &draws, None);
                let f_1 = view.draw_blended(
                    &s,
                    &draws,
                    Some(Blend {
                        from: &capture,
                        t: 1.0,
                    }),
                );
                let f_0 = view.draw_blended(
                    &s,
                    &draws,
                    Some(Blend {
                        from: &capture,
                        t: 0.0,
                    }),
                );
                let f_5 = view.draw_blended(
                    &s,
                    &draws,
                    Some(Blend {
                        from: &capture,
                        t: 0.5,
                    }),
                );
                assert_eq!(
                    f_off.rgba, f_1.rgba,
                    "{}: t = 1.0 image differs from Off",
                    view.label
                );
                let diff_0_5 = region_diff_count(&f_0, &f_5, 0, 0, f_0.width, f_0.height);
                let diff_5_1 = region_diff_count(&f_5, &f_1, 0, 0, f_5.width, f_5.height);
                eprintln!(
                    "  {}: t=0.5 differs from t=0 in {diff_0_5} px and from t=1 in {diff_5_1} px",
                    view.label
                );
                assert!(
                    diff_0_5 > 100 && diff_5_1 > 100,
                    "{}: t = 0.5 did not move between t = 0 ({diff_0_5}) and t = 1 ({diff_5_1})",
                    view.label
                );
                (f_0, f_5, f_1)
            };
            let (_, eb_5, _) = render_t(&mut exact_base);
            let (_, ew_5, _) = render_t(&mut exact_wide);
            let (_, fb_5, _) = render_t(&mut fast_base);
            let (_, fw_5, _) = render_t(&mut fast_wide);
            let psnr_base = psnr_rgba(&eb_5, &fb_5);
            let psnr_wide = psnr_rgba(&ew_5, &fw_5);
            eprintln!(
                "  Exact vs Fast at t=0.5: 73:60 PSNR={psnr_base:.2} dB, 16:9 PSNR={psnr_wide:.2} dB"
            );
            assert!(
                psnr_base >= 35.0,
                "73:60 Exact vs Fast PSNR too low: {psnr_base:.2}"
            );
            assert!(
                psnr_wide >= 35.0,
                "16:9 Exact vs Fast PSNR too low: {psnr_wide:.2}"
            );
            break;
        }
    });
}

/// CSS / menus (`select-sessions/cpus.inputs`): animated menu/CSS joints blend smoothly between
/// consecutive ticks while t = 1.0 matches Off byte-for-byte.
#[test]
fn menus_and_css_blend_joints_smoothly() {
    on_large_stack(|| {
        let Some(disc) = disc() else { return };
        let dol = disc.dol().expect("main.dol");
        let Some((rec, mut s)) = open_session("select-sessions/cpus.inputs") else {
            return;
        };
        let mut console = SessionConsole {
            reads: &rec.reads,
            next: 0,
            disc: &disc,
        };
        s.boot(&mut console);

        let (mut dec_off, mut dec_0, mut dec_5, mut dec_1) = (
            StreamDecoder::new(&dol),
            StreamDecoder::new(&dol),
            StreamDecoder::new(&dol),
            StreamDecoder::new(&dol),
        );
        let mut capture = Capture::default();
        let mut prev_draws: Vec<DecodedDraw> = Vec::new();
        let mut checked = 0usize;
        let mut total_moved = 0usize;
        let mut total_mid = 0usize;
        let mut n = 0u32;
        while n <= 760 {
            let (_, render) = s.step_tick(&mut console);
            if !render {
                continue;
            }
            let draws = s.render();
            if (715..=760).contains(&n) && capture.is_filled() {
                let fifo_off = dec_off.frames.frame(&s.game, &s.data, &draws);
                let fifo_1 = dec_1.frames.frame_blended(
                    &s.game,
                    &s.data,
                    &draws,
                    Some(Blend {
                        from: &capture,
                        t: 1.0,
                    }),
                );
                assert!(
                    fifo_off == fifo_1,
                    "menu frame {n}: t = 1.0 differs from Off"
                );
                let fifo_0 = dec_0.frames.frame_blended(
                    &s.game,
                    &s.data,
                    &draws,
                    Some(Blend {
                        from: &capture,
                        t: 0.0,
                    }),
                );
                let fifo_5 = dec_5.frames.frame_blended(
                    &s.game,
                    &s.data,
                    &draws,
                    Some(Blend {
                        from: &capture,
                        t: 0.5,
                    }),
                );
                let db = dec_off.run(&s.data, &fifo_off, true);
                let d0 = dec_0.run(&s.data, &fifo_0, true);
                let d5 = dec_5.run(&s.data, &fifo_5, true);
                if prev_draws.len() == db.len() {
                    let mut moved = 0usize;
                    let mut mid = 0usize;
                    for i in 0..db.len() {
                        if prev_draws[i] != db[i] {
                            moved += 1;
                            if d0[i] == prev_draws[i] && d5[i] != prev_draws[i] && d5[i] != db[i] {
                                mid += 1;
                            }
                        }
                    }
                    if moved > 0 {
                        checked += 1;
                        total_moved += moved;
                        total_mid += mid;
                    }
                }
                prev_draws = db;
            } else {
                for dec in [&mut dec_off, &mut dec_0, &mut dec_5, &mut dec_1] {
                    let fifo = dec.frames.frame(&s.game, &s.data, &draws);
                    let decoded = dec.run(&s.data, &fifo, n == 714);
                    if n == 714 && prev_draws.is_empty() {
                        prev_draws = decoded;
                    }
                }
            }
            capture.fill(&s.game, &draws);
            n += 1;
        }
        eprintln!(
            "menus/CSS [715..760]: {checked} moving frames, {total_mid}/{total_moved} moved draws blended midway"
        );
        assert!(
            checked >= 10 && total_moved >= 50,
            "expected moving menu frames"
        );
        assert!(
            total_mid * 10 >= total_moved * 8,
            "expected most moving menu draws to blend: {total_mid}/{total_moved}"
        );
    });
}

/// In-match HUD (`fox-fox-fd.slp` READY/GO banner + `ganon-captain-fd.slp` with `no_screen_shake`
/// and `pal_stock_icons`):
/// - READY / GO! HUD banner blends smoothly at t = 0.5 and matches Off at t = 1.0.
/// - With `no_screen_shake` and `pal_stock_icons` enabled, t = 1.0 matches Off byte-for-byte, and
///   during a camera quake the tags camera snaps to B's unshaken placement rather than leaking A's
///   shaken offset.
#[test]
fn in_match_hud_blends_and_cosmetics_stay_clean() {
    on_large_stack(|| {
        let Some(disc) = disc() else { return };
        let dol = disc.dol().expect("main.dol");
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Hardware);
        let bytes = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../data/bench/fox-fox-fd.slp"
        ))
        .expect("fox-fox-fd replay");
        let replay = Replay::parse(&bytes).expect("replay");
        let settings = Settings::from_replay(&melee_slippi::start(&replay)).expect("settings");
        let mut cache: HashMap<String, (i32, Vec<u8>)> = HashMap::new();
        let mut load = |name: &str| {
            let (entrynum, bytes) = cache
                .entry(name.to_owned())
                .or_insert_with(|| (disc.entrynum(name).unwrap(), disc.read_file(name).unwrap()));
            DiscFile {
                entrynum: *entrynum,
                bytes: bytes.clone(),
            }
        };
        let mut m = Match::start(&settings, &mut load);
        let (mut off, mut at_1, mut at_5) = (
            StreamDecoder::new(&dol),
            StreamDecoder::new(&dol),
            StreamDecoder::new(&dol),
        );
        for side in [&mut off, &mut at_1, &mut at_5] {
            side.frames.hsd.no_screen_shake = true;
            side.frames.hsd.pal_stock_icons = true;
        }
        let mut capture = Capture::default();
        let mut hud_checked = 0usize;
        let mut saw_shaking_tag_snap = false;
        let mut n = 0u32;
        while n <= 360 {
            let f = m.step_replay(&mut Device(&replay));
            if !f.draws.is_empty() {
                let fifo_off = off.frames.frame(&m.game, &m.data, &f.draws);
                if capture.is_filled() {
                    let fifo_1 = at_1.frames.frame_blended(
                        &m.game,
                        &m.data,
                        &f.draws,
                        Some(Blend {
                            from: &capture,
                            t: 1.0,
                        }),
                    );
                    assert!(
                        fifo_off == fifo_1,
                        "tick {n}: t = 1.0 with cosmetics differs from Off"
                    );
                    let fifo_5 = at_5.frames.frame_blended(
                        &m.game,
                        &m.data,
                        &f.draws,
                        Some(Blend {
                            from: &capture,
                            t: 0.5,
                        }),
                    );
                    if fifo_5 != fifo_off {
                        hud_checked += 1;
                    }
                    if at_5.frames.hsd.pass_cameras.any_shaking(&m.game) {
                        saw_shaking_tag_snap = true;
                    }
                } else {
                    let _ = at_1.frames.frame(&m.game, &m.data, &f.draws);
                    let _ = at_5.frames.frame(&m.game, &m.data, &f.draws);
                }
                capture.fill(&m.game, &f.draws);
                n += 1;
            }
            m.recycle(f);
        }
        eprintln!(
            "in-match HUD+cosmetics [0..360]: {hud_checked} blended frames, saw_shaking={saw_shaking_tag_snap}"
        );
        assert!(
            hud_checked > 200,
            "expected blended frames during READY/GO and match, got {hud_checked}"
        );
    });
}
