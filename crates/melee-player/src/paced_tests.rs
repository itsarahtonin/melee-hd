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
                            Draw::Shape { jobj, .. } => Some(jobj.0),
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
