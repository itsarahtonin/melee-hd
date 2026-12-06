//! The display settings applied live while the settings panel shows change no gameplay and
//! leave the frames after it as they'd be had they been applied as the panel closed
//! ([`crate::display`]). A session plays twice side by side: at a few ticks the panel "opens"
//! over it, and in one run the display settings change step by step through
//! [`Change::between`]'s applying (one change of each kind: the resolution, Antialiasing, the
//! renderer, the aspect ratio, Slippi's cosmetic codes, and the present's own, Sharpening and the
//! Screen filter's CRT (royale); renderers made anew as the player makes them), the paused tick drawn
//! again after each step as `App::draw_still` draws it; in the other only the last step's
//! settings are applied, as the panel's closing applied them before. Every tick's output, mixed
//! sound and state are the same bit for bit (`StateEq`, as `cosmetic_tests` compares), and every
//! frame drawn after a pause is the same pixel for pixel. Drawing the paused tick again with
//! nothing changed draws the frame it drew. Texture filtering and Supersampling are left out:
//! they're the process's own (`present::set_filters`), which would reach the other tests' frames,
//! and the present does Supersampling's filter, Sharpening and the Screen filter over a frame
//! drawn as the others are.
//!
//! The benchmark match (a replay's session), with one change of each kind at two ticks; and
//! `pause-fd` (a console from power-on through a live match's handoff and handback,
//! `crate::handoff`), with one change in the live match that the frames after the handback must
//! keep (live-display's bug: the menus' frame builder kept the settings from before the match).
//! Until 2026-11-29 both played longer, with more pauses (about ten minutes). Skips without
//! `SSBM_DISC`, a hardware GPU, or (for the session) `SSBM_RS_LOCAL`.

use melee_render::frame::Frames;
use melee_render::gpu::Gpu;
use melee_sim::input::pad::PadStatus;
use melee_sim::state_eq::StateEq;
use melee_slippi::Replay;

use crate::display::{Change, Display, Kind};
use crate::front::Settings;
use crate::present::Aspect;
use crate::{Args, Session};

/// The ticks the benchmark match plays, and those the panel opens after.
const PLAYED: u32 = 450;
const PAUSES: [u32; 2] = [150, 300];
/// The ticks `pause-fd` plays: past its live match's handback (before tick 1757), and the one in
/// the live match (from tick 1018) the panel opens after.
const PAUSE_FD_PLAYED: u32 = 1850;
const PAUSE_FD_PAUSE: u32 = 1100;

/// The benchmark match's replay.
const REPLAY: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../data/bench/ganon-captain-fd.slp"
);

/// A frame builder and renderer drawing a session as the player does, with display settings
/// applied as `App::apply_display` applies them (its frame-side steps; the window's aren't here).
struct Viewer {
    frames: Frames,
    /// Always there but while a renderer is made anew.
    gpu: Option<Gpu>,
    shown: Display,
    args: Args,
    scale: u32,
    efb_width: u32,
    handoff: crate::handoff::Handoff<Gpu>,
}

/// A renderer as the player makes one (`pipelines::warmed`, on `present::Maker`), read back.
fn renderer(
    gpu: &crate::present::Gpu,
    scale: u32,
    kind: Kind,
    aspect: Aspect,
) -> melee_gpu::Renderer {
    let mut r = crate::pipelines::warmed(gpu.maker().renderer(scale, kind.msaa, aspect));
    r.xfb_readback = true;
    r
}

/// The display settings a step asks for (its scale fixed: the window's isn't here).
fn display(edit: impl FnOnce(&mut Settings)) -> Display {
    let mut s = Settings {
        scale: 1,
        msaa: false,
        fast_renderer: false,
        ..Settings::default()
    };
    edit(&mut s);
    Display::of(&s, false)
}

impl Viewer {
    fn new(gpu: &crate::present::Gpu, s: &mut Session, args: &Args, shown: Display) -> Viewer {
        let mut frames = Frames::new();
        frames.space.load_dol(&s.dol);
        let mut args = args.clone();
        args.aspect = shown.aspect;
        args.no_screen_shake = shown.no_screen_shake;
        args.pal_stock_icons = shown.pal_stock_icons;
        args.fod_reflection_ratio = shown.fod_reflection_ratio;
        args.stadium_screen_ratio = shown.stadium_screen_ratio;
        frames.hsd.widescreen = shown.aspect.widescreen();
        crate::cosmetic_frames(&mut frames, &args);
        s.set_aspect(shown.aspect);
        let scale = shown.scale;
        Viewer {
            frames,
            gpu: Some(crate::gpu_for(
                renderer(gpu, scale, shown.kind, shown.aspect),
                true,
                shown.kind.fast,
            )),
            efb_width: shown.aspect.efb_width(scale),
            scale,
            shown,
            args,
            handoff: crate::handoff::Handoff::default(),
        }
    }

    /// `new` applied over what's shown: whether the paused frame is drawn again for it.
    fn apply(&mut self, gpu: &crate::present::Gpu, s: &mut Session, new: Display) -> bool {
        let change = Change::between(Some(&self.shown), &new);
        if change.aspect {
            self.args.aspect = new.aspect;
            self.frames.hsd.widescreen = new.aspect.widescreen();
            s.set_aspect(new.aspect);
        }
        if change.cosmetic {
            self.args.no_screen_shake = new.no_screen_shake;
            self.args.pal_stock_icons = new.pal_stock_icons;
            self.args.fod_reflection_ratio = new.fod_reflection_ratio;
            self.args.stadium_screen_ratio = new.stadium_screen_ratio;
            crate::cosmetic_frames(&mut self.frames, &self.args);
        }
        if change.efb {
            self.scale = new.scale;
            self.efb_width = new.aspect.efb_width(new.scale);
            let (scale, width) = (self.scale, self.efb_width);
            self.gpu().resize_efb(scale, width);
        }
        if change.kind {
            // Made anew as `App::renew` makes it, going on from the old one's registers.
            let r = renderer(gpu, self.scale, new.kind, new.aspect);
            self.gpu = Some(crate::renew(self.gpu.take(), r, true, new.kind.fast, || false).0);
        }
        self.shown = new;
        change.redraws()
    }

    /// Follows the session into and out of a live match after a tick, as the player does.
    fn follow(&mut self, gpu: &crate::present::Gpu, s: &mut Session) {
        let shape = crate::handoff::Shape {
            scale: self.scale,
            efb_width: self.efb_width,
            msaa: self.shown.kind.msaa,
            fast: self.shown.kind.fast,
        };
        crate::bench_follow(
            &mut self.handoff,
            s,
            &mut self.frames,
            self.gpu.as_mut().expect("a renderer"),
            shape,
            gpu,
            &self.args,
        );
        // The menus' frame builder back takes what changed meanwhile (`App::follow_live`).
        self.frames.hsd.widescreen = self.args.aspect.widescreen();
        crate::cosmetic_frames(&mut self.frames, &self.args);
    }

    fn gpu(&mut self) -> &mut Gpu {
        self.gpu.as_mut().expect("a renderer")
    }

    fn draw(&mut self, s: &Session, draws: &[melee_sim::hsd::display::Draw]) -> Vec<u8> {
        let gpu = self.gpu.as_mut().expect("a renderer");
        let image = gpu.draw(&mut self.frames, s.game(), s.data(), draws, None);
        image.into_iter().last().expect("the frame copied").rgba
    }
}

/// What the runs saw.
#[derive(Debug, Default)]
struct Seen {
    ticks: u32,
    frames: u32,
    pauses: u32,
    redraws: u32,
    after: u32,
}

/// The ticks before the first pause whose frames are drawn: the frames before them aren't, to keep
/// the check short (both runs alike, so the frames after the pauses still compare).
const DRAWN_BEFORE: u32 = 60;

/// Plays `live` and `plain` side by side for `ticks` ticks, the panel opening after each tick
/// in `pauses` with `steps` (the last step what `plain` applies); fails on any difference in a
/// tick's output, its mixed sound, the state after it or a frame drawn after the first pause.
/// Frames are drawn from [`DRAWN_BEFORE`] ticks before the first pause.
fn played(
    gpu: &crate::present::Gpu,
    args: &Args,
    mut live: Session,
    mut plain: Session,
    ticks: u32,
    pauses: &[(u32, Vec<Display>)],
    what: &str,
) -> Seen {
    let none = [PadStatus::default(); 4];
    let start = display(|_| {});
    let mut a = Viewer::new(gpu, &mut live, args, start.clone());
    let mut b = Viewer::new(gpu, &mut plain, args, start);
    let mut seen = Seen::default();
    let first = pauses.iter().map(|(t, _)| *t).min().unwrap_or(0);
    for tick in 0..ticks {
        let got = live.tick(none);
        let want = plain.tick(none);
        if let Some(d) = got.state_diff(&want) {
            panic!(
                "{what}: tick {tick}'s output differs with the settings changed live at frame{d}"
            );
        }
        if let (Some(x), Some(y)) = (live.sound.as_ref(), plain.sound.as_ref()) {
            assert!(
                x.samples() == y.samples(),
                "{what}: tick {tick}'s mixed sound differs with the settings changed live"
            );
        }
        a.follow(gpu, &mut live);
        b.follow(gpu, &mut plain);
        if !got.draws.is_empty() && tick + DRAWN_BEFORE >= first {
            let shown = a.draw(&live, &got.draws);
            let other = b.draw(&plain, &want.draws);
            if seen.pauses > 0 {
                assert!(
                    shown == other,
                    "{what}: tick {tick}'s frame differs after the settings changed live"
                );
                seen.after += 1;
            }
            seen.frames += 1;
            if let Some((_, steps)) = pauses.iter().find(|(t, _)| *t == tick) {
                // The panel opens: drawn again as it is, the paused tick draws the frame it drew.
                assert!(
                    a.draw(&live, &got.draws) == shown,
                    "{what}: tick {tick} drawn again differs from its frame"
                );
                for step in steps {
                    if a.apply(gpu, &mut live, step.clone()) {
                        a.draw(&live, &got.draws);
                        seen.redraws += 1;
                    }
                }
                b.apply(gpu, &mut plain, steps.last().expect("a step").clone());
                seen.pauses += 1;
            }
        }
        if let Some(d) = live.game().state_diff(plain.game()) {
            panic!(
                "{what}: the state after tick {tick} differs with the settings changed live at game{d}"
            );
        }
        seen.ticks = tick + 1;
        let ended = live.ended;
        live.recycle(got);
        plain.recycle(want);
        if ended {
            break;
        }
    }
    eprintln!("{what}: {seen:?}");
    seen
}

/// Each kind of display setting the paused picture shows, changed one after another and all
/// changed back, ending on `last`.
fn steps(last: Display) -> Vec<Display> {
    vec![
        display(|s| s.msaa = true),
        display(|s| {
            s.msaa = true;
            s.fast_renderer = true;
        }),
        display(|s| s.scale = 2),
        display(|s| s.aspect = Aspect::wide(16.0 / 9.0)),
        display(|s| {
            s.no_screen_shake = true;
            s.pal_stock_icons = true;
        }),
        display(|s| {
            s.sharpening = true;
            s.screen_filter = crate::front::ScreenFilter::Royale;
        }),
        display(|_| {}),
        last,
    ]
}

/// The pauses' steps, each ending somewhere else.
fn pauses(at: &[u32]) -> Vec<(u32, Vec<Display>)> {
    let lasts = [
        display(|s| {
            s.msaa = true;
            s.aspect = Aspect::STRETCHED;
            s.no_screen_shake = true;
        }),
        display(|_| {}),
    ];
    at.iter()
        .zip(lasts.into_iter().cycle())
        .map(|(&t, last)| (t, steps(last)))
        .collect()
}

/// The checks' command line: the player's defaults, headless and one thread.
fn args(disc: &str) -> Args {
    let mut args = crate::parse_args_from(Vec::new()).expect("the defaults");
    args.disc = disc.to_owned();
    args.mute = true;
    args.bench = Some(0);
    args.one_thread = true;
    args.shot = Some(String::new());
    args
}

/// The benchmark match with the display settings changed live at two of its ticks, and
/// `pause-fd`'s session with Antialiasing and the Screen filter's CRT (royale) changed live in
/// its live match, played on through the handback.
#[test]
fn display_settings_changed_live_change_no_gameplay() {
    crate::on_game_stack(|| {
        let Some(disc) = crate::predict_tests::disc() else {
            return;
        };
        let Some(gpu) = crate::present::Gpu::for_tests() else {
            eprintln!("skipped: no hardware GPU");
            return;
        };
        let disc_path = std::env::var("SSBM_DISC").expect("the disc's path");
        let a = args(&disc_path);
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Hardware);
        let bytes = std::fs::read(REPLAY).expect("the benchmark replay");
        let start = || {
            let replay = Replay::parse(&bytes).expect("a replay");
            let settings =
                melee_sim::game::vs_match::Settings::from_replay(&melee_slippi::start(&replay))
                    .expect("its settings");
            Session::begin(&disc, &settings, Some(replay), false).expect("the match")
        };
        let seen = played(&gpu, &a, start(), start(), PLAYED, &pauses(&PAUSES), REPLAY);
        assert!(seen.pauses == 2 && seen.redraws >= 2 * 5, "{seen:?}");
        assert!(seen.after > PLAYED - PAUSES[0] - 60, "{seen:?}");
        let Some((disc, path)) = crate::live_tests::pause_fd() else {
            melee_local_data::skip!("the session skipped: no ruleset sessions");
            return;
        };
        let a = args(&disc);
        // In the match: Antialiasing and CRT (royale) with the aspect and Slippi's codes, all
        // back, then Antialiasing and CRT (royale) alone, which the plain run applies at once.
        let in_the_match = vec![
            display(|s| {
                s.msaa = true;
                s.screen_filter = crate::front::ScreenFilter::Royale;
                s.aspect = Aspect::wide(16.0 / 9.0);
                s.no_screen_shake = true;
                s.pal_stock_icons = true;
            }),
            display(|_| {}),
            display(|s| {
                s.msaa = true;
                s.screen_filter = crate::front::ScreenFilter::Royale;
            }),
        ];
        let seen = played(
            &gpu,
            &a,
            crate::live_tests::powered_on(&a, &path),
            crate::live_tests::powered_on(&a, &path),
            PAUSE_FD_PLAYED,
            &[(PAUSE_FD_PAUSE, in_the_match)],
            "pause-fd",
        );
        assert!(seen.pauses == 1 && seen.redraws == 3, "{seen:?}");
        assert!(seen.after > 400, "{seen:?}");
    });
}

/// Screenshots of a live change, the panel over the benchmark match's paused frame as the window
/// shows it: before, after the aspect ratio (16:9) and Antialiasing changed (the frame drawn
/// again as `App::draw_still` draws it), and with the Screen filter's CRT. Into
/// `LIVE_SHOTS_DIR`; by hand (`--ignored`), as the shots are looked at, not compared.
#[test]
#[ignore]
fn live_change_shots() {
    crate::on_game_stack(|| {
        let Some(dir) = std::env::var_os("LIVE_SHOTS_DIR") else {
            eprintln!("skipped: no LIVE_SHOTS_DIR");
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        let Some(disc) = crate::predict_tests::disc() else {
            return;
        };
        let Some(gpu) = crate::present::Gpu::for_tests() else {
            eprintln!("skipped: no hardware GPU");
            return;
        };
        let a = args(&std::env::var("SSBM_DISC").expect("the disc's path"));
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Hardware);
        let bytes = std::fs::read(REPLAY).expect("the benchmark replay");
        let replay = Replay::parse(&bytes).expect("a replay");
        let settings =
            melee_sim::game::vs_match::Settings::from_replay(&melee_slippi::start(&replay))
                .expect("its settings");
        let mut s = Session::begin(&disc, &settings, Some(replay), false).expect("the match");
        let mut panel_settings = Settings {
            scale: 2,
            msaa: false,
            ..Settings::default()
        };
        let mut v = Viewer::new(&gpu, &mut s, &a, Display::of(&panel_settings, false));
        let none = [PadStatus::default(); 4];
        let mut last = None;
        for _ in 0..610 {
            if let Some(f) = last.take() {
                s.recycle(f);
            }
            let f = s.tick(none);
            last = Some(f);
        }
        let f = last.expect("a tick");
        let size = (1600, 900);
        let mut panel = crate::front::Panel::new(panel_settings.clone(), "disc.iso".into());
        panel.open = true;
        let shoot = |v: &mut Viewer, s: &Session, panel: &mut crate::front::Panel, name: &str| {
            let gpu_r = v.gpu.as_mut().expect("a renderer");
            let image = gpu_r
                .draw(&mut v.frames, s.game(), s.data(), &f.draws, None)
                .pop()
                .expect("the frame");
            crate::present::set_aspect(panel.settings.aspect.shown);
            crate::present::set_filters(panel.settings.anisotropy, panel.settings.filters());
            crate::ui::shot(&gpu, panel, None, Some(&image), size, &dir.join(name))
                .expect("the shot");
        };
        shoot(&mut v, &s, &mut panel, "live-1-before.png");
        panel_settings.aspect = Aspect::wide(16.0 / 9.0);
        panel_settings.msaa = true;
        panel.settings = panel_settings.clone();
        v.apply(&gpu, &mut s, Display::of(&panel_settings, false));
        shoot(&mut v, &s, &mut panel, "live-2-widescreen-msaa.png");
        panel_settings.screen_filter = crate::front::ScreenFilter::Crt;
        panel.settings = panel_settings.clone();
        v.apply(&gpu, &mut s, Display::of(&panel_settings, false));
        shoot(&mut v, &s, &mut panel, "live-3-crt.png");
        crate::present::set_filters(melee_gpu::Anisotropy::OFF, melee_gpu::post::Filters::OFF);
    });
}
