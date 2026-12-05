//! Interpolate and Extrapolate across a tick that draws nothing (Melee's render skip, about
//! every 1001 ticks, [`crate::paced`]), with each tick run as the player runs it: on the tick's
//! own thread ([`Ticker`]) beside a frame of the tick before, drawn from the copy of what that
//! tick left, the copy of what it leaves and Extrapolate's prediction made there after it
//! ([`crate::fill_back`]). Plays the Fox ditto's benchmark replay through the player's
//! [`Paced`] and builds each frame's GX stream beside Off's from the real state:
//!
//! - every frame the paced modes draw from the copy at their ends (Interpolate at t = 1,
//!   Extrapolate at t = 0) is Off's frame command for command;
//! - Extrapolate's frame between ticks from the copy and the prediction made beside it is the
//!   frame from the real state and a prediction made on this thread, and so is that frame drawn
//!   again beside the next tick, while the tick changes the real state;
//! - on the tick that draws nothing they draw nothing and the image shown holds, as Off presents
//!   nothing; Extrapolate's image held through it is the tick before's own; and the next tick's
//!   Interpolate blends from the last tick that drew.
//!
//! It also shows why holding matters: the tick before's draws on the skipped tick's state make a
//! different stream from the image they drew. Skips without `SSBM_DISC`.

use std::time::Instant;

use melee_render::blend::{Blend, Capture};
use melee_render::frame::Frames;
use melee_render::predict::Predictor;
use melee_sim::game::state::Game;
use melee_sim::hsd::display::Draw;
use melee_sim::input::pad::PadStatus;

use crate::Session;
use crate::paced::{Paced, Ticker};
use crate::pacing::Mode;
use crate::predict_tests::{REPLAY, disc};

/// The bench replay's first tick that draws nothing (ticks counted from 0). The render skip's
/// phase follows the timeline: at Slippi Dolphin's fast disc speed (the replay's, since
/// 2026-11-22) the boot's longer reads put it at 1960, where the flat model's put it at 1986.
const SKIP: u32 = 1960;

/// A frame builder with no history, for streams compared one against one.
fn fresh(dol: &[u8]) -> Frames {
    let mut f = Frames::new();
    f.space.load_dol(dol);
    f
}

#[test]
fn paced_frames_hold_through_a_tick_that_draws_nothing() {
    crate::on_game_stack(|| {
        let Some(disc) = disc() else { return };
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Hardware);
        let bytes = std::fs::read(REPLAY).expect("the benchmark replay");
        let replay = melee_slippi::Replay::parse(&bytes).expect("a replay");
        let settings =
            melee_sim::game::vs_match::Settings::from_replay(&melee_slippi::start(&replay))
                .expect("its settings");
        let mut session = Session::begin(&disc, &settings, Some(replay), false).expect("the match");
        let dol = session.dol.clone();
        let none = [PadStatus::default(); 4];
        // Off's frames, and Interpolate's and Extrapolate's at their ends, each built by a frame
        // builder of its own that builds one frame for each tick that draws, as Off's does.
        let (mut off, mut at_1, mut at_0) = (fresh(&dol), fresh(&dol), fresh(&dol));
        let mut interpolate = Paced::default();
        // Extrapolate as the player runs it: each tick beside the frames on the tick's thread.
        let mut extrapolate = Paced::default();
        let ticker = Ticker::default();
        // The prediction made on this thread from the real state after each tick, as the player
        // made it before the tick's thread.
        let mut reference = Predictor::<crate::power::Run>::default();
        // Extrapolate's frame halfway to the next tick, from the real state and the reference
        // prediction, for the frame drawn from the copy beside the next tick.
        let mut halfway: Option<Vec<u8>> = None;
        // The last tick that drew: its state and draws.
        let mut last: Option<(Game, Vec<Draw>)> = None;
        // The last tick that drew whose next tick Extrapolate couldn't predict (it drew nothing).
        let mut unpredicted = None;
        let mut skips = Vec::new();
        let mut after_skip = false;
        let mut tick = 0u32;
        let mut beside = 0u32;
        while tick < SKIP + 4 {
            // The tick on its own thread, the frame halfway from the tick before drawn from its
            // copy meanwhile.
            let mut back = std::mem::take(&mut extrapolate.back);
            let ((f, made), drawn) = ticker.beside(
                || {
                    let f = session.tick(none);
                    let made =
                        crate::fill_back(&mut back, &session, Mode::Extrapolate, &f, none, true);
                    (f, made)
                },
                |done| {
                    let frame = extrapolate
                        .frame(Mode::Extrapolate, 0.5)
                        .map(|(s, d, b)| fresh(&dol).frame_blended(s.game(), s.data(), d, Some(b)));
                    done.wait();
                    frame
                },
            );
            extrapolate.back = back;
            assert!(
                drawn == halfway,
                "tick {tick}: the frame drawn from the copy beside the tick isn't the one from the real state before it"
            );
            beside += u32::from(drawn.is_some());
            assert!(!f.ended, "the replay ended at tick {tick}, skips {skips:?}");
            let due = Instant::now();
            let draws = f.draws.clone();
            let old = [
                interpolate.ran(Mode::Interpolate, &session.run, f.clone(), due),
                extrapolate.landed(Mode::Extrapolate, session.game(), f, due),
            ];
            for f in old.into_iter().flatten() {
                session.recycle(f);
            }
            let m = (session.game(), session.data());
            if draws.is_empty() {
                reference.forget();
                halfway = None;
                if last.is_some() {
                    skips.push(tick);
                }
                for t in [0.0, 0.25, 0.5, 1.0] {
                    assert!(
                        interpolate.frame(Mode::Interpolate, t).is_none()
                            && extrapolate.frame(Mode::Extrapolate, t).is_none(),
                        "tick {tick} draws nothing, but a paced frame at t = {t} draws"
                    );
                }
                assert!(made.is_none(), "tick {tick}: predicted after no draws");
                if let Some((game, drawn)) = &last {
                    assert_eq!(
                        unpredicted,
                        Some(tick - 1),
                        "Extrapolate predicted tick {tick}, which draws nothing"
                    );
                    // The bug the hold fixes: the last draws on this tick's state aren't the image
                    // they drew.
                    let held = fresh(&dol).frame(game, m.1, drawn);
                    let stale = fresh(&dol).frame(m.0, m.1, drawn);
                    let joints: std::collections::BTreeSet<u32> = drawn
                        .iter()
                        .filter_map(|d| match d {
                            Draw::Shape { jobj, .. } => Some(jobj.raw()),
                            _ => None,
                        })
                        .collect();
                    let (was, now) = (&game.objs.jobjs.pool, &m.0.objs.jobjs.pool);
                    let moved = joints.iter().filter(|&&j| was[j].mtx != now[j].mtx).count();
                    let dirty = joints.iter().filter(|&&j| now[j].mtx_is_dirty()).count();
                    let differ = held.iter().zip(&stale).filter(|(a, b)| a != b).count()
                        + held.len().abs_diff(stale.len());
                    eprintln!(
                        "tick {tick} draws nothing: of the {} joints whose shapes the tick before \
                     drew, {moved} have new world matrices and {dirty} wait for a display pass \
                     to recompute theirs; its draws on this state differ from its frame in \
                     {differ} of {} stream bytes",
                        joints.len(),
                        held.len()
                    );
                    assert!(held != stale, "tick {tick}: the state didn't change");
                    after_skip = true;
                }
            } else {
                if let Some(Err(why)) = &made {
                    panic!("tick {tick}'s prediction stopped: {why}");
                }
                assert!(made.is_some(), "tick {tick}: no prediction made");
                session
                    .predict(&mut reference, none)
                    .unwrap_or_else(|why| panic!("tick {tick}'s reference prediction: {why}"));
                let own = off.frame(m.0, m.1, &draws);
                let (s, d, blend) = interpolate.frame(Mode::Interpolate, 1.0).expect("a frame");
                assert!(d == draws.as_slice(), "tick {tick}: Interpolate's draws");
                assert!(
                    at_1.frame_blended(s.game(), s.data(), d, Some(blend)) == own,
                    "tick {tick}: Interpolate's frame at t = 1 from the copy isn't Off's"
                );
                let (s, d, blend) = extrapolate.frame(Mode::Extrapolate, 0.0).expect("a frame");
                assert!(
                    at_0.frame_blended(s.game(), s.data(), d, Some(blend)) == own,
                    "tick {tick}: Extrapolate's frame at t = 0 from the copy isn't Off's"
                );
                let want = fresh(&dol).frame_blended(m.0, m.1, &draws, Some(reference.blend(0.5)));
                let (s, d, blend) = extrapolate.frame(Mode::Extrapolate, 0.5).expect("a frame");
                assert!(
                    fresh(&dol).frame_blended(s.game(), s.data(), d, Some(blend)) == want,
                    "tick {tick}: at t = 0.5 the copy and the prediction made beside it draw otherwise than the real state and one made here"
                );
                halfway = Some(want);
                if !extrapolate.predicted() {
                    // Nothing to blend toward: every frame until the next tick that draws is this
                    // tick's own, which is the image held through a tick that draws nothing.
                    unpredicted = Some(tick);
                    assert!(
                        !reference.is_filled(),
                        "tick {tick}: predicted here, not beside the copy"
                    );
                    let (s, d, blend) = extrapolate.frame(Mode::Extrapolate, 0.5).expect("a frame");
                    assert!(
                        fresh(&dol).frame_blended(s.game(), s.data(), d, Some(blend))
                            == fresh(&dol).frame(m.0, m.1, &draws),
                        "tick {tick}: Extrapolate's unpredicted frame isn't the tick's own"
                    );
                }
                if std::mem::take(&mut after_skip) {
                    // Interpolate's A is the last tick that drew, before the skip.
                    let (game, drawn) = last.as_ref().expect("a tick before");
                    let mut a = Capture::default();
                    a.fill(game, drawn);
                    for t in [0.0, 0.5] {
                        let (s, d, blend) =
                            interpolate.frame(Mode::Interpolate, t).expect("a frame");
                        let want = Blend { from: &a, t };
                        assert!(
                            fresh(&dol).frame_blended(s.game(), s.data(), d, Some(blend))
                                == fresh(&dol).frame_blended(m.0, m.1, &draws, Some(want)),
                            "tick {tick}: Interpolate at t = {t} doesn't blend from the last tick that drew"
                        );
                    }
                }
                match &mut last {
                    Some((game, drawn)) => {
                        game.clone_from(m.0);
                        drawn.clone_from(&draws);
                    }
                    None => last = Some((m.0.clone(), draws)),
                }
            }
            tick += 1;
        }
        assert_eq!(skips, [SKIP], "the ticks that draw nothing");
        assert!(
            beside > SKIP - 10,
            "only {beside} frames drawn beside a tick"
        );
    });
}

/// On the character select screen (CSS), `Mode::Extrapolate` resolves to `Mode::Interpolate`
/// via `Mode::for_scene(run.is_match_scene())`, skipping `Predictor::predict_to` and blending
/// `N-1 -> N`. Releasing the stick abruptly after moving the P1 CSS hand right produces zero
/// overshoot and zero backward snapback across sub-frames, whereas raw `Mode::Extrapolate` on
/// the same CSS ticks overshoots past the resting X and snaps back when the release lands.
/// Skips without `SSBM_DISC` and `SSBM_RS_LOCAL`.
#[test]
fn css_stick_release_uses_interpolate_with_zero_hand_snapback() {
    crate::on_game_stack(|| {
        use melee_sim::game::gm::GameScene;
        use melee_sim::game::gm::machine::scene_kind;
        use melee_sim::hsd::jobj::JObjId;

        let Some((disc, path)) = crate::live_tests::ruleset_session("select-sessions/cpus.inputs")
        else {
            melee_local_data::skip!("skipped: no disc or no select-sessions/cpus.inputs");
            return;
        };
        let mut args = crate::parse_args_from(Vec::new()).expect("the defaults");
        args.disc = disc;
        args.mute = true;
        args.bench = Some(0);
        let mut session = crate::live_tests::powered_on(&args, &path);
        let none = [PadStatus::default(); 4];

        // Advance using the recorded feed until we are settled inside CharacterSelect.
        let mut css_ticks = 0u32;
        for _ in 0..2000 {
            let f = session.tick(none);
            session.recycle(f);
            if scene_kind(session.game().machine.scene_info) == Some(GameScene::CharacterSelect) {
                css_ticks += 1;
                if css_ticks >= 30 {
                    break;
                }
            }
        }
        assert_eq!(
            scene_kind(session.game().machine.scene_info),
            Some(GameScene::CharacterSelect),
            "did not reach CSS"
        );
        assert!(
            !session.run.is_match_scene(),
            "CSS must not classify as a match scene"
        );

        // Detach the recorded feed so we drive live CSS stick inputs directly.
        if let Some(p) = session.console.as_mut() {
            p.feed = None;
        }

        // First settle P1's stick at neutral for a few ticks, then hold right, then release.
        let mut right = [PadStatus::default(); 4];
        right[0].stick_x = 100;
        let script: Vec<[PadStatus; 4]> = std::iter::repeat_n(none, 4)
            .chain(std::iter::repeat_n(right, 10))
            .chain(std::iter::repeat_n(none, 6))
            .collect();

        let mut effective_paced = Paced::default();
        let mut raw_extrapolate = Paced::default();

        // Track every drawn joint's X translation across the hold and release ticks.
        let mut eff_trace: std::collections::BTreeMap<u32, Vec<f32>> = Default::default();
        let mut raw_trace: std::collections::BTreeMap<u32, Vec<f32>> = Default::default();
        let mut tick_xs: std::collections::BTreeMap<u32, Vec<f32>> = Default::default();

        for (step, &pads) in script.iter().enumerate() {
            let f = session.tick(pads);
            let effective = Mode::Extrapolate.for_scene(session.run.is_match_scene());
            assert_eq!(
                effective,
                Mode::Interpolate,
                "step {step}: CSS must resolve Extrapolate to Interpolate"
            );

            // Effective mode path (as App runs it): no prediction made on CSS.
            let eff_made = crate::fill_back(
                &mut effective_paced.back,
                &session,
                effective,
                &f,
                pads,
                true,
            );
            assert!(
                eff_made.is_none(),
                "step {step}: Interpolate must skip Predictor::predict_to on CSS"
            );

            // Control path: raw Extrapolate with held stick input.
            let raw_made = crate::fill_back(
                &mut raw_extrapolate.back,
                &session,
                Mode::Extrapolate,
                &f,
                pads,
                true,
            );
            if !f.draws.is_empty() {
                assert!(
                    raw_made.as_ref().is_some_and(Result::is_ok),
                    "step {step}: control raw Extrapolate should predict on CSS"
                );
            }

            let due = Instant::now();
            let drawn_joints: std::collections::BTreeSet<u32> = f
                .draws
                .iter()
                .filter_map(|d| match d {
                    Draw::Shape { jobj, .. } => Some(jobj.raw()),
                    _ => None,
                })
                .collect();

            if let Some(old) = effective_paced.landed(effective, session.game(), f.clone(), due) {
                session.recycle(old);
            }
            if let Some(old) = raw_extrapolate.landed(Mode::Extrapolate, session.game(), f, due) {
                session.recycle(old);
            }
            assert!(
                !effective_paced.predicted(),
                "step {step}: CSS must hold no Extrapolate prediction"
            );

            // Only record after the neutral warm-up (steps 4..20: 10 hold-right + 6 release).
            if step >= 4 {
                for &j in &drawn_joints {
                    let x = session.game().objs.jobjs.pool[j].mtx.m[0][3];
                    tick_xs.entry(j).or_default().push(x);
                }
                for t in [0.0, 0.25, 0.5, 0.75, 1.0] {
                    if let Some((s, _, b)) = effective_paced.frame(effective, t) {
                        for &j in &drawn_joints {
                            let x = b.joint(&s.game().objs, JObjId::new(j)).m[0][3];
                            eff_trace.entry(j).or_default().push(x);
                        }
                    }
                    if let Some((s, _, b)) = raw_extrapolate.frame(Mode::Extrapolate, t) {
                        for &j in &drawn_joints {
                            let x = b.joint(&s.game().objs, JObjId::new(j)).m[0][3];
                            raw_trace.entry(j).or_default().push(x);
                        }
                    }
                }
            }
        }

        // Find the CSS hand joints: drawn on every recorded tick, moved significantly right
        // during the hold phase, and stopped completely during the release phase.
        let hand_joints: Vec<u32> = tick_xs
            .iter()
            .filter(|(_, xs)| {
                if xs.len() < 16 {
                    return false;
                }
                let moved_right = xs[9] - xs[0] > 1.0;
                let monotone_hold = xs[..10].windows(2).all(|w| w[1] >= w[0] - 1e-4);
                let stopped_on_release =
                    (xs[11] - xs[10]).abs() < 1e-4 && (xs[15] - xs[10]).abs() < 1e-4;
                moved_right && monotone_hold && stopped_on_release
            })
            .map(|(&j, _)| j)
            .collect();
        assert!(
            !hand_joints.is_empty(),
            "expected to find moving P1 CSS hand joint(s)"
        );

        let mut raw_snapped_back = false;
        for j in &hand_joints {
            let resting_x = *tick_xs[j].last().expect("resting x");
            let eff = &eff_trace[j];
            for (i, w) in eff.windows(2).enumerate() {
                assert!(
                    w[1] >= w[0] - 1e-4,
                    "joint {j:?} snapped backward under effective Interpolate at sample {i}: {} -> {}",
                    w[0],
                    w[1]
                );
            }
            let max_eff = eff.iter().copied().fold(f32::NEG_INFINITY, f32::max);
            assert!(
                max_eff <= resting_x + 1e-4,
                "joint {j:?} overshot resting X {resting_x} under effective Interpolate (max {max_eff})"
            );

            // Confirm the bug exists under raw Extrapolate: the hand overshoots past resting_x
            // on the last hold tick and then snaps backward when the stick release lands.
            let raw = &raw_trace[j];
            let max_raw = raw.iter().copied().fold(f32::NEG_INFINITY, f32::max);
            let backward = raw.windows(2).any(|w| w[1] < w[0] - 0.05);
            if max_raw > resting_x + 0.05 && backward {
                raw_snapped_back = true;
            }
        }
        assert!(
            raw_snapped_back,
            "control check failed: expected raw Extrapolate to overshoot and snap back on CSS stick release"
        );
    });
}

/// Full menu -> live match -> results -> CSS transition through `Paced` with `Mode::Extrapolate`
/// resolved per scene via `Mode::for_scene(run.is_match_scene())`, ticking on `Ticker::beside`
/// as the player does: menus/CSS/SSS/results run `Interpolate` (no predictions, exact at t = 1),
/// the live match runs `Extrapolate` (predictions active, exact at t = 0), and both transitions
/// clear stale blend buffers cleanly. Skips without `SSBM_DISC` and `SSBM_RS_LOCAL`.
#[test]
fn menu_match_results_transitions_switch_effective_mode_cleanly() {
    crate::on_game_stack(|| {
        let Some((disc, path)) = crate::live_tests::pause_fd() else {
            melee_local_data::skip!("skipped: no disc or no ruleset sessions");
            return;
        };
        let mut args = crate::parse_args_from(Vec::new()).expect("the defaults");
        args.disc = disc;
        args.mute = true;
        args.bench = Some(0);
        let mut session = crate::live_tests::powered_on(&args, &path);
        let dol = session.dol.clone();
        let none = [PadStatus::default(); 4];
        let mut paced = Paced::default();
        let ticker = Ticker::default();

        let (mut pre_match_interp, mut match_extrap, mut post_match_interp) = (0u32, 0u32, 0u32);
        let mut prev_mode: Option<Mode> = None;

        for tick in 0..3100u32 {
            let mut back = std::mem::take(&mut paced.back);
            let ((f, effective, made), _) = ticker.beside(
                || {
                    let f = session.tick(none);
                    let effective = Mode::Extrapolate.for_scene(session.run.is_match_scene());
                    let made = crate::fill_back(&mut back, &session, effective, &f, none, true);
                    (f, effective, made)
                },
                |done| {
                    // Draw a mid-tick frame from the copy using the previous tick's landed mode,
                    // just as `App::frames_beside` does across scene transitions.
                    if let Some(m) = paced.mode() {
                        let _ = paced.frame(m, 0.5);
                    }
                    done.wait();
                },
            );
            paced.back = back;

            let draws = f.draws.clone();
            let due = Instant::now();
            if let Some(old) = paced.landed(effective, session.game(), f, due) {
                session.recycle(old);
            }
            assert_eq!(paced.mode(), Some(effective), "tick {tick}");

            let transitioned = prev_mode.is_some_and(|p| p != effective);
            match effective {
                Mode::Interpolate => {
                    assert!(made.is_none(), "tick {tick}: Interpolate must not predict");
                    assert!(
                        !paced.predicted(),
                        "tick {tick}: Interpolate must hold no prediction"
                    );
                    if transitioned && !draws.is_empty() {
                        assert!(
                            !paced.interpolated(),
                            "tick {tick}: first Interpolate tick after match must not blend from stale capture"
                        );
                        // First tick after transition draws exact at t = 0, 0.5, and 1.
                        let own = fresh(&dol).frame(session.game(), session.data(), &draws);
                        for t in [0.0, 0.5, 1.0] {
                            let (s, d, b) = paced.frame(effective, t).expect("a frame");
                            assert_eq!(
                                fresh(&dol).frame_blended(s.game(), s.data(), d, Some(b)),
                                own,
                                "tick {tick}: transition frame at t = {t} must be exact"
                            );
                        }
                    } else if !draws.is_empty() && tick % 250 == 0 {
                        let own = fresh(&dol).frame(session.game(), session.data(), &draws);
                        let (s, d, b) = paced.frame(effective, 1.0).expect("a frame");
                        assert_eq!(
                            fresh(&dol).frame_blended(s.game(), s.data(), d, Some(b)),
                            own,
                            "tick {tick}: Interpolate at t = 1 must equal Off"
                        );
                    }
                    if match_extrap == 0 {
                        pre_match_interp += 1;
                    } else {
                        post_match_interp += 1;
                    }
                }
                Mode::Extrapolate => {
                    assert!(
                        !paced.interpolated(),
                        "tick {tick}: Extrapolate must not keep stale Interpolate capture"
                    );
                    if !draws.is_empty() {
                        assert!(
                            made.as_ref().is_some_and(Result::is_ok),
                            "tick {tick}: Extrapolate must predict in match ({made:?})"
                        );
                        if transitioned || tick % 250 == 0 {
                            let own = fresh(&dol).frame(session.game(), session.data(), &draws);
                            let (s, d, b) = paced.frame(effective, 0.0).expect("a frame");
                            assert_eq!(
                                fresh(&dol).frame_blended(s.game(), s.data(), d, Some(b)),
                                own,
                                "tick {tick}: Extrapolate at t = 0 must equal Off"
                            );
                        }
                    }
                    match_extrap += 1;
                }
                Mode::Off => unreachable!(),
            }
            prev_mode = Some(effective);
        }

        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Hardware);
        assert!(
            pre_match_interp > 800,
            "expected menu/CSS/SSS Interpolate ticks, got {pre_match_interp}"
        );
        assert!(
            match_extrap > 600,
            "expected live match Extrapolate ticks, got {match_extrap}"
        );
        assert!(
            post_match_interp > 1000,
            "expected results/CSS Interpolate ticks after match, got {post_match_interp}"
        );
    });
}
