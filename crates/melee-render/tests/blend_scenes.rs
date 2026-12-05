//! Gamewide high-refresh blending across non-gameplay scenes, the in-match HUD, and 2D/UV/text
//! motion:
//!
//! - Results screen (`results-sessions/stock.inputs`): both `WINNER_CAMERA` (big 3D winner) and
//!   `PLAYER_CAMERA` (`ResultsCopy` clapping loser portraits) blend smoothly in 73:60 and 16:9
//!   widescreen, on both the Exact and Fast renderers.
//! - Menus / CSS (`select-sessions/cpus.inputs`): menu and CSS joints animate smoothly between
//!   ticks.
//! - Main menu `TObj` UV scroll (`menu-sessions/menu-idle.inputs`) and periodic loop wrap
//!   (`fox-fox-fd.slp`): scrolling texture UVs blend midway on static geometry (including flipbook
//!   `imagetbl` textures) and unwrap cleanly across `GX_MIRROR` / `GX_REPEAT` loop seams.
//! - `Draw::SisText` (`m6-endings-3/staffroll-play.inputs` 3D credits and
//!   `results-sessions/stock.inputs` 2D scrolling stats): both 3D views and 2D glyph quads blend
//!   midway at t = 0.5 and match Off at t = 1.0.
//! - `Draw::SObj` 2D sprites and `bgflash` wipes: sprites blend smoothly, snap on image swap or
//!   large jumps, and `bgflash` wipe cameras remain unblended.
//! - In-match HUD (`ganon-captain-fd.slp` with `no_screen_shake` and `pal_stock_icons`): the HUD
//!   and tags cameras blend cleanly on calm ticks, `no_screen_shake` snaps tags to B's unshaken
//!   placement during camera quakes, and `pal_stock_icons` stays exact.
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
    tex: Vec<[f32; 3]>,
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
        let num_texgens = (state.xf[xform::NUM_TEXGENS] & 0xF).min(8) as usize;
        let setup = xform::Setup::new(&state.xf, &state.bp);
        let mut screen = Vec::with_capacity(inputs.len());
        let mut tex = Vec::with_capacity(inputs.len() * num_texgens);
        for v in &inputs {
            let mut out = xform::Output::default();
            setup.transform(v, &mut out);
            screen.push(vp.screen(out.clip));
            tex.extend_from_slice(&out.tex[..num_texgens]);
        }
        self.draws.borrow_mut().push(DecodedDraw {
            primitive: draw.primitive,
            scissor_tl: state.bp[0x20],
            screen,
            tex,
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
        if !dol.is_empty() {
            frames.space.load_dol(dol);
        }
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
                if prev_draws[i].screen != db[i].screen {
                    moved += 1;
                    if d0[i].screen == prev_draws[i].screen
                        && d5[i].screen != prev_draws[i].screen
                        && d5[i].screen != db[i].screen
                    {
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
                        if prev_draws[i].screen != db[i].screen {
                            moved += 1;
                            if d0[i].screen == prev_draws[i].screen
                                && d5[i].screen != prev_draws[i].screen
                                && d5[i].screen != db[i].screen
                            {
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

/// In-match HUD (`ganon-captain-fd.slp` with `no_screen_shake` and `pal_stock_icons`):
/// - READY / GO! HUD banner and player tags blend smoothly at t = 0.5 on normal ticks and match
///   Off byte-for-byte at t = 1.0.
/// - During a real camera quake with `no_screen_shake` enabled, the tags camera snaps to B's
///   unshaken placement rather than leaking A's shaken offset, while still blending on calm ticks.
#[test]
fn in_match_hud_blends_and_cosmetics_stay_clean() {
    on_large_stack(|| {
        let Some(disc) = disc() else { return };
        let dol = disc.dol().expect("main.dol");
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Hardware);
        let bytes = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../data/bench/ganon-captain-fd.slp"
        ))
        .expect("ganon-captain-fd replay");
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
        let (mut off, mut at_1, mut at_5, mut tags_1, mut tags_5) = (
            StreamDecoder::new(&dol),
            StreamDecoder::new(&dol),
            StreamDecoder::new(&dol),
            StreamDecoder::new(&dol),
            StreamDecoder::new(&dol),
        );
        for side in [&mut off, &mut at_1, &mut at_5, &mut tags_1, &mut tags_5] {
            side.frames.hsd.no_screen_shake = true;
            side.frames.hsd.pal_stock_icons = true;
        }
        let mut capture = Capture::default();
        let mut prev_tags: Vec<DecodedDraw> = Vec::new();
        let mut calm_tags_blended = 0usize;
        let mut quake_tags_snapped = 0usize;
        let mut checked_full = 0usize;
        let mut n = 0u32;
        while n <= 3000 && (calm_tags_blended < 5 || quake_tags_snapped < 3) {
            let f = m.step_replay(&mut Device(&replay));
            if !f.draws.is_empty() {
                let tags_range = f.draws.iter().enumerate().find_map(|(i, d)| match d {
                    Draw::Camera(c, _) if melee_render::cosmetic::is_tags_camera(&m.game, *c) => {
                        let end = f.draws[i + 1..]
                            .iter()
                            .position(|x| matches!(x, Draw::Camera(..)))
                            .map_or(f.draws.len(), |off_i| i + 1 + off_i);
                        Some(i..end)
                    }
                    _ => None,
                });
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
                        checked_full += 1;
                    }
                    if let Some(range) = tags_range {
                        let tags_slice = &f.draws[range];
                        let has_draw = tags_slice.iter().any(|d| {
                            matches!(d, Draw::Shape { .. } | Draw::SisText(_) | Draw::SObj(_))
                        });
                        if has_draw {
                            let shaking = at_5.frames.hsd.pass_cameras.any_shaking(&m.game)
                                || capture.any_unshake();
                            tags_1.frames.hsd.pass_cameras = at_1.frames.hsd.pass_cameras;
                            tags_5.frames.hsd.pass_cameras = at_5.frames.hsd.pass_cameras;
                            let t1 = tags_1.frames.frame_blended(
                                &m.game,
                                &m.data,
                                tags_slice,
                                Some(Blend {
                                    from: &capture,
                                    t: 1.0,
                                }),
                            );
                            let t5 = tags_5.frames.frame_blended(
                                &m.game,
                                &m.data,
                                tags_slice,
                                Some(Blend {
                                    from: &capture,
                                    t: 0.5,
                                }),
                            );
                            let d1 = tags_1.run(&m.data, &t1, true);
                            let d5 = tags_5.run(&m.data, &t5, true);
                            if shaking {
                                if prev_tags.len() == d1.len() && prev_tags != d1 {
                                    assert_eq!(
                                        d5, d1,
                                        "tick {n}: tags camera leaked shaken A position during camera quake"
                                    );
                                    quake_tags_snapped += 1;
                                }
                            } else if d5 != d1 {
                                calm_tags_blended += 1;
                            }
                            prev_tags = d1;
                        }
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
            "in-match HUD+cosmetics [0..{n}]: {checked_full} blended frames, calm_tags_blended={calm_tags_blended}, quake_tags_snapped={quake_tags_snapped}"
        );
        assert!(
            checked_full > 100,
            "expected blended frames during match, got {checked_full}"
        );
        assert!(
            calm_tags_blended >= 5,
            "expected tags camera to blend smoothly on calm ticks, got {calm_tags_blended}"
        );
        assert!(
            quake_tags_snapped >= 3,
            "expected tags camera to snap cleanly on camera-quake ticks, got {quake_tags_snapped}"
        );
    });
}

/// Main menu scrolling `TObj` UV backgrounds (`menu-sessions/menu-idle.inputs`, frames 700..710)
/// plus a real periodic `TObj` loop wrap (`fox-fox-fd.slp`, ticks 595..605 where FD's `GX_MIRROR`
/// texture wraps `8.983 -> -1.000`):
/// - Static geometry whose `TObj` UV scrolls blends strictly midway at t = 0.5 and matches Off
///   byte-for-byte at t = 1.0 (verified on both GX decoded texcoords and GPU Exact/Fast output).
/// - Across a periodic `GX_MIRROR` loop wrap, the UV offset unwraps forward by half a tick step
///   instead of snapping to B or flying backwards across the texture.
#[test]
fn main_menu_tobj_uv_scroll_blends_and_unwraps_loops() {
    on_large_stack(|| {
        let Some(disc) = disc() else { return };
        let dol = disc.dol().expect("main.dol");
        let Some((rec, mut s)) = open_session("menu-sessions/menu-idle.inputs") else {
            return;
        };
        let mut console = SessionConsole {
            reads: &rec.reads,
            next: 0,
            disc: &disc,
        };
        s.boot(&mut console);

        let Some(mut exact) = GpuView::new("menu exact", GAME_ASPECT, false, &dol) else {
            return;
        };
        let Some(mut fast) = GpuView::new("menu fast", GAME_ASPECT, true, &dol) else {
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
        let mut uv_only_moved = 0usize;
        let mut uv_only_mid = 0usize;
        let mut n = 0u32;
        while n <= 710 {
            let (_, render) = s.step_tick(&mut console);
            if !render {
                continue;
            }
            let draws = s.render();
            if n < 700 {
                if n >= 694 {
                    let _ = exact.draw_blended(&s, &draws, None);
                    let _ = fast.draw_blended(&s, &draws, None);
                } else {
                    exact.follow(&s, &draws);
                    fast.follow(&s, &draws);
                }
                for dec in [&mut dec_off, &mut dec_0, &mut dec_5, &mut dec_1] {
                    let fifo = dec.frames.frame(&s.game, &s.data, &draws);
                    let decoded = dec.run(&s.data, &fifo, n == 699);
                    if n == 699 && prev_draws.is_empty() {
                        prev_draws = decoded;
                    }
                }
            } else {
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
                    for i in 0..db.len() {
                        if prev_draws[i].screen == db[i].screen && prev_draws[i].tex != db[i].tex {
                            uv_only_moved += 1;
                            if d0[i].tex == prev_draws[i].tex
                                && d5[i].tex != prev_draws[i].tex
                                && d5[i].tex != db[i].tex
                            {
                                uv_only_mid += 1;
                            } else {
                                let diff_idx = prev_draws[i]
                                    .tex
                                    .iter()
                                    .zip(&db[i].tex)
                                    .position(|(a, b)| a != b)
                                    .unwrap_or(0);
                                eprintln!(
                                    "  menu UV miss frame {n} draw {i} tex[{diff_idx}]: prev={:?} d0={:?} d5={:?} db={:?}",
                                    prev_draws[i].tex.get(diff_idx),
                                    d0[i].tex.get(diff_idx),
                                    d5[i].tex.get(diff_idx),
                                    db[i].tex.get(diff_idx),
                                );
                            }
                        }
                    }
                }
                prev_draws = db;
                if n == 702 {
                    for view in [&mut exact, &mut fast] {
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
                            "{}: t = 1.0 differs from Off",
                            view.label
                        );
                        let d05 = region_diff_count(&f_0, &f_5, 0, 0, f_0.width, f_0.height);
                        let d51 = region_diff_count(&f_5, &f_1, 0, 0, f_5.width, f_5.height);
                        assert!(
                            d05 > 50 && d51 > 50,
                            "{}: expected scrolling menu GPU diff at t=0.5 (d05={d05}, d51={d51})",
                            view.label
                        );
                    }
                } else {
                    let _ = exact.draw_blended(&s, &draws, None);
                    let _ = fast.draw_blended(&s, &draws, None);
                }
            }
            capture.fill(&s.game, &draws);
            n += 1;
        }
        eprintln!(
            "main menu TObj UV scroll [700..710]: {uv_only_mid}/{uv_only_moved} static-geometry UV-scrolling draws blended midway"
        );
        assert!(
            uv_only_moved >= 10 && uv_only_mid * 10 >= uv_only_moved * 9,
            "expected static-geometry scrolling TObj UVs to blend midway: {uv_only_mid}/{uv_only_moved}"
        );

        // Part B: real periodic TObj loop wrap on Final Destination (`fox-fox-fd.slp`, where FD's
        // GX_MIRROR / GX_REPEAT background textures wrap cleanly across their periodic seam).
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
        let (mut fd_a, mut fd_b, mut fd_5) = (
            StreamDecoder::new(&dol),
            StreamDecoder::new(&dol),
            StreamDecoder::new(&dol),
        );
        let mut fd_cap = Capture::default();
        let mut prev_mtx: HashMap<melee_sim::hsd::tobj::TObjId, [[f32; 4]; 3]> = HashMap::new();
        let mut unwrapped_seams = 0usize;
        let mut tick = 0u32;
        while tick <= 900 && unwrapped_seams == 0 {
            let f = m.step_replay(&mut Device(&replay));
            if !f.draws.is_empty() {
                if fd_cap.is_filled() {
                    let mut cur_cam: Option<Draw> = None;
                    for d in &f.draws {
                        match d {
                            Draw::Camera(..) => cur_cam = Some(d.clone()),
                            Draw::Shape { dobj, .. } => {
                                let Some(mo) = m
                                    .game
                                    .objs
                                    .dobjs
                                    .pool
                                    .get(dobj.raw())
                                    .and_then(|x| x.mobj)
                                    .and_then(|mid| m.game.objs.mobjs.pool.get(mid.raw()))
                                else {
                                    continue;
                                };
                                let wrapped = m.game.objs.tobjs.chain(mo.tobj).any(|t| {
                                    let o = &m.game.objs.tobjs[t];
                                    prev_mtx.get(&t).is_some_and(|pm| {
                                        [(0usize, o.wrap_s), (1usize, o.wrap_t)].into_iter().any(
                                            |(axis, wrap)| {
                                                let period = match wrap {
                                                    1 => 1.0_f32, // GX_REPEAT
                                                    2 => 2.0_f32, // GX_MIRROR
                                                    _ => return false,
                                                };
                                                let raw = o.mtx.m[axis][3] - pm[axis][3];
                                                let unw = raw - (raw / period).round() * period;
                                                raw.abs() > 0.5
                                                    && unw.abs() > 1e-4
                                                    && unw.abs() <= 0.25
                                            },
                                        )
                                    })
                                });
                                if wrapped && let Some(cam) = cur_cam.clone() {
                                    let pair = [cam, d.clone()];
                                    let fa = fd_a.frames.frame_blended(
                                        &m.game,
                                        &m.data,
                                        &pair,
                                        Some(Blend {
                                            from: &fd_cap,
                                            t: 0.0,
                                        }),
                                    );
                                    let fb = fd_b.frames.frame(&m.game, &m.data, &pair);
                                    let f5 = fd_5.frames.frame_blended(
                                        &m.game,
                                        &m.data,
                                        &pair,
                                        Some(Blend {
                                            from: &fd_cap,
                                            t: 0.5,
                                        }),
                                    );
                                    let da = fd_a.run(&m.data, &fa, true);
                                    let db = fd_b.run(&m.data, &fb, true);
                                    let d5 = fd_5.run(&m.data, &f5, true);
                                    if da.len() == db.len() && db.len() == d5.len() {
                                        for i in 0..db.len() {
                                            for ((pa, pb), p5) in
                                                da[i].tex.iter().zip(&db[i].tex).zip(&d5[i].tex)
                                            {
                                                for c in 0..2 {
                                                    let raw = (pb[c] - pa[c]).abs();
                                                    let step5 = (pb[c] - p5[c]).abs();
                                                    if raw > 100.0
                                                        && step5 > 1e-4
                                                        && step5 < raw * 0.05
                                                    {
                                                        unwrapped_seams += 1;
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    if unwrapped_seams > 0 {
                                        eprintln!(
                                            "FD periodic TObj wrap at tick {tick}: {unwrapped_seams} wrapped texcoords unwrapped smoothly"
                                        );
                                        break;
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                prev_mtx.clear();
                for d in &f.draws {
                    if let Draw::Shape { dobj, .. } = d
                        && let Some(mo) = m
                            .game
                            .objs
                            .dobjs
                            .pool
                            .get(dobj.raw())
                            .and_then(|x| x.mobj)
                            .and_then(|mid| m.game.objs.mobjs.pool.get(mid.raw()))
                    {
                        for t in m.game.objs.tobjs.chain(mo.tobj) {
                            prev_mtx.insert(t, m.game.objs.tobjs[t].mtx.m);
                        }
                    }
                }
                fd_cap.fill(&m.game, &f.draws);
                tick += 1;
            }
            m.recycle(f);
        }
        assert!(
            unwrapped_seams > 0,
            "expected real FD GX_MIRROR/GX_REPEAT TObj loop wrap to unwrap smoothly at t = 0.5"
        );
    });
}

/// Extracts only each `Draw::SisText` together with its enclosing `Draw::Camera` so tests can
/// verify `hsd/sis.rs` blending independently of joint motion.
fn sis_text_draws_only(draws: &[Draw], want_3d: bool) -> Vec<Draw> {
    let mut out = Vec::new();
    let mut cam: Option<Draw> = None;
    let mut emitted_cam = false;
    for d in draws {
        match d {
            Draw::Camera(..) => {
                cam = Some(d.clone());
                emitted_cam = false;
            }
            Draw::SisText(td) if td.view.is_some() == want_3d && !td.glyphs.is_empty() => {
                if !emitted_cam && let Some(c) = cam.clone() {
                    out.push(c);
                    emitted_cam = true;
                }
                out.push(d.clone());
            }
            _ => {}
        }
    }
    out
}

/// `Draw::SisText` blending across real scenes:
/// - 3D staff roll credits (`m6-endings-3/staffroll-play.inputs`, frames 1500..1505): `d.view`
///   blends smoothly midway at t = 0.5 and matches Off byte-for-byte at t = 1.0.
/// - 2D scrolling results stats (`results-sessions/stock.inputs`, frames 3102..3107): 2D glyph
///   rects blend smoothly midway at t = 0.5 and matches Off byte-for-byte at t = 1.0.
#[test]
fn sis_text_blends_3d_staff_roll_and_2d_results_scroll() {
    on_large_stack(|| {
        let Some(disc) = disc() else { return };
        let dol = disc.dol().expect("main.dol");

        // Part A: 3D scrolling staff roll (`d.view` is Some).
        let Some((rec, mut s)) = open_session("m6-endings-3/staffroll-play.inputs") else {
            return;
        };
        let mut console = SessionConsole {
            reads: &rec.reads,
            next: 0,
            disc: &disc,
        };
        s.boot(&mut console);
        let (mut full_off, mut full_1) = (StreamDecoder::new(&dol), StreamDecoder::new(&dol));
        let (mut sis_off, mut sis_0, mut sis_5) = (
            StreamDecoder::new(&dol),
            StreamDecoder::new(&dol),
            StreamDecoder::new(&dol),
        );
        let mut capture = Capture::default();
        let mut prev_sis: Vec<DecodedDraw> = Vec::new();
        let mut moved_3d = 0usize;
        let mut mid_3d = 0usize;
        let mut n = 0u32;
        while n <= 1506 {
            let (_, render) = s.step_tick(&mut console);
            if !render {
                continue;
            }
            let draws = s.render();
            if (1501..=1506).contains(&n) && capture.is_filled() {
                let fo = full_off.frames.frame(&s.game, &s.data, &draws);
                let f1 = full_1.frames.frame_blended(
                    &s.game,
                    &s.data,
                    &draws,
                    Some(Blend {
                        from: &capture,
                        t: 1.0,
                    }),
                );
                assert!(fo == f1, "staff roll frame {n}: t = 1.0 differs from Off");
                let only = sis_text_draws_only(&draws, true);
                let sb = sis_off.frames.frame(&s.game, &s.data, &only);
                let s0 = sis_0.frames.frame_blended(
                    &s.game,
                    &s.data,
                    &only,
                    Some(Blend {
                        from: &capture,
                        t: 0.0,
                    }),
                );
                let s5 = sis_5.frames.frame_blended(
                    &s.game,
                    &s.data,
                    &only,
                    Some(Blend {
                        from: &capture,
                        t: 0.5,
                    }),
                );
                let db = sis_off.run(&s.data, &sb, true);
                let d0 = sis_0.run(&s.data, &s0, true);
                let d5 = sis_5.run(&s.data, &s5, true);
                if prev_sis.len() == db.len() {
                    for i in 0..db.len() {
                        if prev_sis[i].screen != db[i].screen {
                            moved_3d += 1;
                            if d0[i].screen == prev_sis[i].screen
                                && d5[i].screen != prev_sis[i].screen
                                && d5[i].screen != db[i].screen
                            {
                                mid_3d += 1;
                            }
                        }
                    }
                }
                prev_sis = db;
            } else {
                let _ = full_off.frames.frame(&s.game, &s.data, &draws);
                let _ = full_1.frames.frame(&s.game, &s.data, &draws);
                if n == 1500 {
                    let only = sis_text_draws_only(&draws, true);
                    let sb = sis_off.frames.frame(&s.game, &s.data, &only);
                    prev_sis = sis_off.run(&s.data, &sb, true);
                    let s0 = sis_0.frames.frame(&s.game, &s.data, &only);
                    let _ = sis_0.run(&s.data, &s0, false);
                    let s5 = sis_5.frames.frame(&s.game, &s.data, &only);
                    let _ = sis_5.run(&s.data, &s5, false);
                }
            }
            capture.fill(&s.game, &draws);
            n += 1;
        }
        eprintln!(
            "staff roll 3D SisText [1501..1506]: {mid_3d}/{moved_3d} moved glyph quads blended midway"
        );
        assert!(
            moved_3d >= 20 && mid_3d * 10 >= moved_3d * 9,
            "expected 3D staff roll SisText quads to blend midway: {mid_3d}/{moved_3d}"
        );

        // Part B: 2D scrolling results stats (`d.view` is None, glyph rects scroll vertically).
        let Some((rec, mut s)) = open_session("results-sessions/stock.inputs") else {
            return;
        };
        let mut console = SessionConsole {
            reads: &rec.reads,
            next: 0,
            disc: &disc,
        };
        s.boot(&mut console);
        let (mut full_off, mut full_1) = (StreamDecoder::new(&dol), StreamDecoder::new(&dol));
        let (mut sis_off, mut sis_0, mut sis_5) = (
            StreamDecoder::new(&dol),
            StreamDecoder::new(&dol),
            StreamDecoder::new(&dol),
        );
        let mut capture = Capture::default();
        let mut prev_sis: Vec<DecodedDraw> = Vec::new();
        let mut moved_2d = 0usize;
        let mut mid_2d = 0usize;
        let mut n = 0u32;
        while n <= 3108 {
            let (_, render) = s.step_tick(&mut console);
            if !render {
                continue;
            }
            let draws = s.render();
            if (3104..=3108).contains(&n) && capture.is_filled() {
                let fo = full_off.frames.frame(&s.game, &s.data, &draws);
                let f1 = full_1.frames.frame_blended(
                    &s.game,
                    &s.data,
                    &draws,
                    Some(Blend {
                        from: &capture,
                        t: 1.0,
                    }),
                );
                assert!(
                    fo == f1,
                    "results stats frame {n}: t = 1.0 differs from Off"
                );
                let only = sis_text_draws_only(&draws, false);
                let sb = sis_off.frames.frame(&s.game, &s.data, &only);
                let s0 = sis_0.frames.frame_blended(
                    &s.game,
                    &s.data,
                    &only,
                    Some(Blend {
                        from: &capture,
                        t: 0.0,
                    }),
                );
                let s5 = sis_5.frames.frame_blended(
                    &s.game,
                    &s.data,
                    &only,
                    Some(Blend {
                        from: &capture,
                        t: 0.5,
                    }),
                );
                let db = sis_off.run(&s.data, &sb, true);
                let d0 = sis_0.run(&s.data, &s0, true);
                let d5 = sis_5.run(&s.data, &s5, true);
                if prev_sis.len() == db.len() {
                    for i in 0..db.len() {
                        if prev_sis[i].screen != db[i].screen {
                            moved_2d += 1;
                            if d0[i].screen == prev_sis[i].screen
                                && d5[i].screen != prev_sis[i].screen
                                && d5[i].screen != db[i].screen
                            {
                                mid_2d += 1;
                            }
                        }
                    }
                }
                prev_sis = db;
            } else {
                let _ = full_off.frames.frame(&s.game, &s.data, &draws);
                let _ = full_1.frames.frame(&s.game, &s.data, &draws);
                if n == 3103 {
                    let only = sis_text_draws_only(&draws, false);
                    let sb = sis_off.frames.frame(&s.game, &s.data, &only);
                    prev_sis = sis_off.run(&s.data, &sb, true);
                    let s0 = sis_0.frames.frame(&s.game, &s.data, &only);
                    let _ = sis_0.run(&s.data, &s0, false);
                    let s5 = sis_5.frames.frame(&s.game, &s.data, &only);
                    let _ = sis_5.run(&s.data, &s5, false);
                }
            }
            capture.fill(&s.game, &draws);
            n += 1;
        }
        eprintln!(
            "results 2D SisText [3104..3108]: {mid_2d}/{moved_2d} moved glyph quads blended midway"
        );
        assert!(
            moved_2d >= 10 && mid_2d * 10 >= moved_2d * 9,
            "expected 2D scrolling results SisText quads to blend midway: {mid_2d}/{moved_2d}"
        );
    });
}

/// End-to-end GX stream test (no disc required) for `Draw::SObj` 2D sprite blending and the
/// `bgflash` full-screen wipe snap rule:
/// - Moving `SObj` emits screen quads strictly midway at t = 0.5, exact A at t = 0.0, and
///   byte-for-byte Off at t = 1.0.
/// - Swapping `SObj::image` or jumping past `SOBJ_JUMP` snaps to B at t = 0.5.
/// - A `bgflash` wipe camera stays completely unblended at t = 0.5 (`t = 0.5 == t = 1.0`).
#[test]
fn sobj_blends_and_bgflash_stays_unblended_in_frame_stream() {
    on_large_stack(|| {
        use melee_sim::game::state::{Game, Obj};
        use melee_sim::hsd::cobj::{self, CObj, CObjId};
        use melee_sim::hsd::display::CameraView;
        use melee_sim::hsd::sobj::{Image, SObj, SObjId, Tex};
        use melee_sim::mtx::Mtx34;

        let data = Archives::default();
        let mut game = Box::new(Game::default());
        let cam_id = CObjId(game.objs.cobjs.pool.alloc(CObj::default()));
        let bg_id = CObjId(game.objs.cobjs.pool.alloc(CObj::default()));
        let bg_gobj = game.world.create(0, 0, 0);
        game.world.gobj_mut(bg_gobj).obj = Some(Obj::CObj(bg_id));
        game.bgflash.data.camera = Some(bg_gobj);

        let ortho = CameraView {
            viewport: [0.0, 640.0, 0.0, 480.0],
            scissor: [0, 640, 0, 480],
            projection_type: cobj::ORTHO,
            projection: [0.0, -480.0, 0.0, 640.0],
            near: -1.0,
            far: 1.0,
            view_mtx: Mtx34::IDENTITY,
        };
        let sprite = SObj {
            x: 100.0,
            y: 200.0,
            width: 64,
            height: 32,
            scale_x: 1.0,
            scale_y: 1.0,
            image: Image::Buffer {
                addr: 1,
                width: 64,
                height: 32,
                format: 6,
            },
            tex: Tex {
                width: 64,
                height: 32,
                format: 6,
                ..Tex::default()
            },
            ..SObj::default()
        };
        let sid = SObjId(game.objs.sobjs.alloc(sprite));

        let setup_draws = |game: &mut Game, c: CObjId| {
            game.objs.display.cameras.clear();
            game.objs.display.cameras.push(ortho);
            vec![
                Draw::Camera(c, 0),
                Draw::SpriteSetup,
                Draw::SObj(sid),
                Draw::SpriteEnd,
            ]
        };

        // Tick A: sprite at (100, 200).
        let draws_a = setup_draws(&mut game, cam_id);
        let mut cap = Capture::default();
        cap.fill(&game, &draws_a);
        let mut dec_a = StreamDecoder::new(&[]);
        let fifo_a = dec_a.frames.frame(&game, &data, &draws_a);
        let da = dec_a.run(&data, &fifo_a, true);
        assert_eq!(da.len(), 1);

        // Tick B: sprite moves continuously to (120, 210).
        game.objs.sobjs[sid.0].x = 120.0;
        game.objs.sobjs[sid.0].y = 210.0;
        let draws_b = setup_draws(&mut game, cam_id);
        let (mut dec_off, mut dec_0, mut dec_5, mut dec_1) = (
            StreamDecoder::new(&[]),
            StreamDecoder::new(&[]),
            StreamDecoder::new(&[]),
            StreamDecoder::new(&[]),
        );
        let fifo_off = dec_off.frames.frame(&game, &data, &draws_b);
        let fifo_1 =
            dec_1
                .frames
                .frame_blended(&game, &data, &draws_b, Some(Blend { from: &cap, t: 1.0 }));
        assert_eq!(
            fifo_off, fifo_1,
            "SObj t = 1.0 must match Off byte-for-byte"
        );
        let fifo_0 =
            dec_0
                .frames
                .frame_blended(&game, &data, &draws_b, Some(Blend { from: &cap, t: 0.0 }));
        let fifo_5 =
            dec_5
                .frames
                .frame_blended(&game, &data, &draws_b, Some(Blend { from: &cap, t: 0.5 }));
        let db = dec_off.run(&data, &fifo_off, true);
        let d0 = dec_0.run(&data, &fifo_0, true);
        let d5 = dec_5.run(&data, &fifo_5, true);
        assert_eq!(d0[0].screen, da[0].screen, "SObj t = 0.0 must equal A");
        for ((va, vb), v5) in da[0].screen.iter().zip(&db[0].screen).zip(&d5[0].screen) {
            let mid_x = 0.5 * (va[0] + vb[0]);
            let mid_y = 0.5 * (va[1] + vb[1]);
            assert!(
                (v5[0] - mid_x).abs() < 1e-3 && (v5[1] - mid_y).abs() < 1e-3,
                "SObj t = 0.5 vertex {:?} not midway between {:?} and {:?}",
                v5,
                va,
                vb
            );
        }

        // Image swap on Tick B snaps to B at t = 0.5.
        game.objs.sobjs[sid.0].image = Image::Buffer {
            addr: 2,
            width: 64,
            height: 32,
            format: 6,
        };
        let fifo_swap =
            dec_5
                .frames
                .frame_blended(&game, &data, &draws_b, Some(Blend { from: &cap, t: 0.5 }));
        let d_swap = dec_5.run(&data, &fifo_swap, true);
        assert_eq!(
            d_swap[0].screen, db[0].screen,
            "SObj image swap must snap to B at t = 0.5"
        );

        // Large jump (> SOBJ_JUMP) snaps to B at t = 0.5.
        game.objs.sobjs[sid.0].image = Image::Buffer {
            addr: 1,
            width: 64,
            height: 32,
            format: 6,
        };
        game.objs.sobjs[sid.0].x = 400.0;
        let fifo_jump_b = dec_off.frames.frame(&game, &data, &draws_b);
        let fifo_jump_5 =
            dec_5
                .frames
                .frame_blended(&game, &data, &draws_b, Some(Blend { from: &cap, t: 0.5 }));
        let d_jump_b = dec_off.run(&data, &fifo_jump_b, true);
        let d_jump_5 = dec_5.run(&data, &fifo_jump_5, true);
        assert_eq!(
            d_jump_5[0].screen, d_jump_b[0].screen,
            "SObj jump > SOBJ_JUMP must snap to B at t = 0.5"
        );

        // Full-screen wipe camera (`bgflash`): even a small continuous move stays unblended!
        game.objs.sobjs[sid.0].x = 100.0;
        game.objs.sobjs[sid.0].y = 200.0;
        let draws_bg_a = setup_draws(&mut game, bg_id);
        cap.fill(&game, &draws_bg_a);
        game.objs.sobjs[sid.0].x = 110.0;
        let draws_bg_b = setup_draws(&mut game, bg_id);
        let (mut dec_bg_1, mut dec_bg_5) = (StreamDecoder::new(&[]), StreamDecoder::new(&[]));
        let fifo_bg_1 = dec_bg_1.frames.frame_blended(
            &game,
            &data,
            &draws_bg_b,
            Some(Blend { from: &cap, t: 1.0 }),
        );
        let fifo_bg_5 = dec_bg_5.frames.frame_blended(
            &game,
            &data,
            &draws_bg_b,
            Some(Blend { from: &cap, t: 0.5 }),
        );
        assert_eq!(
            fifo_bg_5, fifo_bg_1,
            "bgflash full-screen wipe camera must remain unblended at t = 0.5"
        );
    });
}
