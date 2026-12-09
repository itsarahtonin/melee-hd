//! What Interpolate's and Extrapolate's frames draw ([`crate::pacing`]): the latest tick's draws
//! with its transforms blended toward the tick before or the next predicted.
//!
//! **A tick that draws nothing holds the image shown.** About every 1001 ticks Melee runs a
//! tick without its display pass (its alarm runs at 60 Hz, its video at 60000/1001 Hz), and
//! with high refresh off nothing new is presented for it, as on the console. A frame names
//! objects by handle and reads them live (world matrices, materials, particles, what exists),
//! and the tick moved the state on without a display pass, so the tick before's draws on the
//! new state are neither image: matrices the tick's logic recomputed sit beside ones only the
//! display pass would have, animations and particles have moved, and handles may be freed. So
//! the paced frames hold too until a tick draws again. Interpolate then blends from the last
//! tick that drew (its transforms are kept until another tick draws) to the new one, and
//! Extrapolate's prediction of a tick that draws nothing is no prediction, so the tick before
//! it is drawn as it is and held through it, Off's image.
//!
//! **A tick that loads holds the image shown too** ([`crate::jit::Hold`]): its frame is the
//! one drawn after the load, which shows only once the load's length has passed, and it's drawn
//! as it is then, never blended with the tick before the load.
//!
//! **The tick off the frames' path** (docs/fast-renderer.md, "The tick on a thread of its own").
//! The player's paced ticks run on a thread of their own ([`Ticker`]) while this thread goes on
//! drawing the latest tick's frames, so a tick and Extrapolate's prediction of the next run
//! beside the frames before, not in a frame's time. The frames don't read the live state, which
//! the tick is changing: they draw a copy of what the latest tick left ([`Shown`]), made on a
//! thread of its own right after the tick while the tick's thread predicts the next
//! ([`Back::fill`]). The copy and the prediction go to a back pair of buffers while the frames
//! read the front pair, and the tick's landing swaps them ([`Paced::landed`]). A copy is the
//! state cloned, so a frame drawn from it is the frame drawn from the real state command for
//! command (`paced_tests`), and the real state, its ticks, inputs and hashes are untouched.
//! Under the fixed timer the ticks stay on the frames' thread (a frame due while one runs waits
//! for it either way), and the frames draw the real state: no copy is made until a tick runs
//! beside them again ([`Paced::make_current`]).

use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use melee_data::archive::Archives;
use melee_render::blend::{Blend, Capture};
use melee_render::predict::{Cost, Predictor};
use melee_sim::game::state::Game;
use melee_sim::game::vs_match::Frame;
use melee_sim::hsd::display::Draw;

use crate::pacing::Mode;
use crate::power::Run;

/// The four controllers a tick reads.
pub type Pads = [melee_sim::input::pad::PadStatus; 4];

/// A copy of what a tick left that frames read: the state and the archives. It never ticks,
/// and it holds no mix log (the mixer reads the real state's).
pub struct Shown {
    game: Box<Game>,
    data: Archives,
}

impl Shown {
    pub fn game(&self) -> &Game {
        &self.game
    }

    pub fn data(&self) -> &Archives {
        &self.data
    }

    /// Makes `to` a copy of `game` and `data`, reusing its storage.
    pub fn copy(to: &mut Option<Shown>, game: &Game, data: &Archives) {
        match to {
            Some(s) => {
                (*s.game).clone_from(game);
                s.data.clone_from(data);
            }
            None => {
                let mut game = Box::new(game.clone());
                game.audio.mix = None;
                *to = Some(Shown {
                    game,
                    data: data.clone(),
                });
            }
        }
    }
}

/// What a tick's work fills on the tick's thread while the frames draw the tick before
/// ([`Ticker::beside`]): the copy of the state the tick left, and with Extrapolate the
/// prediction of the tick after it. [`Paced::landed`] swaps them in front.
#[derive(Default)]
pub struct Back {
    /// With Extrapolate: the next tick, predicted, into `toward`.
    pub predictor: Predictor<Run>,
    copy: Option<Shown>,
    toward: Capture,
    /// Whether the last fill made the copy.
    copied: bool,
    /// The thread the copy is made on beside the prediction, made at the first.
    copier: Option<rayon::ThreadPool>,
}

impl Back {
    /// After a tick, on the thread it ran on: with `copy`, copies what it left (`real`); with
    /// `step` (the next tick predicted on the predictor's copy) predicts the next tick, here,
    /// the copy made on a thread of its own beside it. The prediction runs on the tick's
    /// thread, right after the real tick and before the next, so the simulation's per-thread
    /// memos the one fills the other finds, as when both ran on the game thread. Both only read
    /// `real`. The prediction made, if one was.
    pub fn fill<F>(
        &mut self,
        real: &Run,
        step: Option<F>,
        copy: bool,
    ) -> Option<Result<Cost, String>>
    where
        F: FnOnce(&mut Run) -> Frame,
    {
        let Back {
            predictor,
            copy: to,
            toward,
            copied,
            copier,
        } = self;
        *copied = copy;
        match (step, copy) {
            (Some(step), true) => {
                let pool = copier.get_or_insert_with(|| {
                    rayon::ThreadPoolBuilder::new()
                        .num_threads(1)
                        // A game's first copy is built on the stack before it's boxed.
                        .stack_size(16 << 20)
                        .thread_name(|_| "copy".to_owned())
                        .build()
                        .expect("the copy's thread")
                });
                let mut made = None;
                pool.in_place_scope(|s| {
                    s.spawn(|_| Shown::copy(to, real.game(), real.data()));
                    made = Some(predictor.predict_to(toward, real, step));
                });
                made
            }
            (Some(step), false) => Some(predictor.predict_to(toward, real, step)),
            (None, copy) => {
                toward.clear();
                if copy {
                    Shown::copy(to, real.game(), real.data());
                }
                None
            }
        }
    }
}

/// The ticks the paced frames draw from.
#[derive(Default)]
pub struct Paced {
    /// The latest tick's frame and when the tick was due.
    latest: Option<(Frame, Instant)>,
    /// The effective mode the latest tick landed with, so frames drawn beside the next tick
    /// keep matching the latest tick's blend buffers across scene transitions.
    mode: Option<Mode>,
    /// The state the frames draw while the next tick runs beside them: a copy of what the latest
    /// tick left, when `current`. A tick that ran on the frames' thread makes none: the frames
    /// draw the real state until the next tick runs beside them ([`Paced::make_current`]).
    shown: Option<Shown>,
    current: bool,
    /// With Interpolate: the transforms of the tick that drew before the latest that did (A)
    /// and of that latest (B), kept for the next tick that draws.
    before: Capture,
    after: Capture,
    /// With Extrapolate: the latest tick's prediction of the next, which the frames blend
    /// toward.
    toward: Capture,
    /// What the next tick fills beside the frames, lent to its thread while it runs.
    pub back: Back,
}

impl Paced {
    /// Takes the latest tick's frame out (e.g. to preserve it as the paused still frame before
    /// clearing paced state).
    pub fn take_latest(&mut self) -> Option<Frame> {
        self.latest.take().map(|(f, _)| f)
    }

    /// The effective mode the latest tick landed with, if any.
    pub fn mode(&self) -> Option<Mode> {
        self.mode
    }

    /// Forgets every tick, for a new match or mode. What a tick that just ran filled in the
    /// back stays, for its landing ([`Paced::landed`]): the paced frames start again from it.
    pub fn clear(&mut self) {
        self.latest = None;
        self.mode = None;
        self.before.clear();
        self.after.clear();
        self.toward.clear();
        self.back.predictor.clear();
    }

    /// The real state changed other than by a tick (a replay viewer's seek, frame advance or
    /// rewind, [`crate::viewer`]): every tick is forgotten ([`Paced::clear`]), so no frame draws
    /// the latest tick's draws on another state, and the copy the frames draw is stale, so the
    /// next tick beside the frames copies the real state anew first ([`Paced::make_current`]).
    pub fn state_changed(&mut self) {
        self.clear();
        self.current = false;
    }

    /// Takes in a tick's frame, due at `due`, as `game` was left by it, with what the tick's
    /// work filled in the back ([`Back::fill`]): its copy, if it made one, becomes the state the
    /// frames draw, and its prediction the one they blend toward. Returns the frame it replaced,
    /// to recycle.
    pub fn landed(&mut self, mode: Mode, game: &Game, f: Frame, due: Instant) -> Option<Frame> {
        self.current = std::mem::take(&mut self.back.copied);
        if self.current {
            std::mem::swap(&mut self.shown, &mut self.back.copy);
        }
        std::mem::swap(&mut self.toward, &mut self.back.toward);
        if self.mode != Some(mode) {
            self.before.clear();
            self.after.clear();
            if mode != Mode::Extrapolate {
                self.toward.clear();
                self.back.toward.clear();
                self.back.predictor.clear();
            }
            self.mode = Some(mode);
        }
        if mode == Mode::Interpolate && !f.draws.is_empty() {
            // B is this tick; A, the last that drew, whose transforms were kept then.
            std::mem::swap(&mut self.before, &mut self.after);
            self.after.fill(game, &f.draws);
        }
        self.latest.replace((f, due)).map(|(old, _)| old)
    }

    /// Makes the copy the frames draw current, from `real` as the latest tick left it, if the
    /// latest tick made none: before the next tick runs beside the frames.
    pub fn make_current(&mut self, real: &Run) {
        if !self.current {
            Shown::copy(&mut self.shown, real.game(), real.data());
            self.current = true;
        }
    }

    /// A tick that ran on this thread, as `real` was left by it: [`Back::fill`] with the copy and
    /// without a prediction, then [`Paced::landed`].
    #[cfg(test)]
    pub fn ran(&mut self, mode: Mode, real: &Run, f: Frame, due: Instant) -> Option<Frame> {
        self.back.fill(real, None::<fn(&mut Run) -> Frame>, true);
        self.landed(mode, real.game(), f, due)
    }

    /// The next tick loads (a long tick, [`crate::jit::Hold`]): Interpolate's frames don't blend
    /// across the load, from the scene before it or the state before it, to what the load
    /// brought. The next tick that draws is drawn as it is (as Off draws it) until the one after.
    pub fn loading(&mut self) {
        self.after.clear();
    }

    /// Forgets the latest tick's prediction: frames draw the latest as it is.
    pub fn forget(&mut self) {
        self.toward.clear();
    }

    /// Freezes both interpolation and extrapolation on the latest authoritative tick (used while
    /// a tick extension stalls so neither Interpolate nor Extrapolate drifts past the stalled
    /// tick).
    pub fn hold_still(&mut self) {
        self.before.clear();
        self.toward.clear();
    }

    /// Whether the frames blend toward a prediction.
    #[cfg(test)]
    pub fn predicted(&self) -> bool {
        self.toward.is_filled()
    }

    /// Whether the frames blend from a captured previous tick (Interpolate's `before`).
    #[cfg(test)]
    pub fn interpolated(&self) -> bool {
        self.before.is_filled()
    }

    /// When the latest tick was due.
    pub fn due(&self) -> Option<Instant> {
        self.latest.as_ref().map(|(_, due)| *due)
    }

    /// The copy of what the latest tick left, when it's current; none: the frames draw the real
    /// state.
    pub fn shown(&self) -> Option<&Shown> {
        self.shown.as_ref().filter(|_| self.current)
    }

    /// What a frame `t` of the way from the tick before (Interpolate) or to the next tick
    /// (Extrapolate) draws: the latest tick's draws and the blend, on the copy when it's current
    /// ([`Paced::shown`]), else on the real state; none, holding the image shown, when the latest
    /// tick drew nothing.
    pub fn draws(&self, mode: Mode, t: f32) -> Option<(&[Draw], Blend<'_>)> {
        let (f, _) = self.latest.as_ref()?;
        if f.draws.is_empty() {
            return None;
        }
        let blend = match mode {
            Mode::Extrapolate => Blend {
                from: &self.toward,
                t: 1.0 - t.clamp(0.0, 1.0),
            },
            _ => Blend {
                from: &self.before,
                t,
            },
        };
        Some((&f.draws, blend))
    }

    /// [`Paced::draws`] with the copy, which the tests' ticks always make.
    #[cfg(test)]
    pub fn frame(&self, mode: Mode, t: f32) -> Option<(&Shown, &[Draw], Blend<'_>)> {
        let (draws, blend) = self.draws(mode, t)?;
        Some((self.shown().expect("a current copy"), draws, blend))
    }
}

/// The thread the player's paced ticks run on beside the frames ([`Ticker::beside`]): one kept
/// as long as the player runs, on the game's stack, so the simulation's per-thread memos stay
/// warm from tick to tick.
pub struct Ticker {
    pool: rayon::ThreadPool,
}

impl Default for Ticker {
    fn default() -> Ticker {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .stack_size(melee_render::predict::STACK)
            .thread_name(|_| "tick".to_owned())
            .spawn_handler(crate::priority::spawn_boosted)
            .build()
            .expect("the tick's thread");
        Ticker { pool }
    }
}

impl Ticker {
    /// Runs `tick` on the tick's thread while `frames` runs on this one, `frames` seeing when
    /// the tick is done through the [`Done`] it's handed; returns what both returned once both
    /// are done. A panic in either comes out of here once both have ended.
    pub fn beside<T: Send, R>(
        &self,
        tick: impl FnOnce() -> T + Send,
        frames: impl FnOnce(&Done) -> R,
    ) -> (T, R) {
        let done = Done::default();
        let mut out = None;
        let r = self.pool.in_place_scope(|s| {
            let (marks, into) = (&done, &mut out);
            s.spawn(move |_| {
                // Done however the tick ends, a panic included, so `frames` stops waiting.
                let _mark = Mark(marks);
                *into = Some(tick());
            });
            frames(&done)
        });
        (out.expect("the tick ran"), r)
    }
}

/// Marks the tick done when dropped.
struct Mark<'a>(&'a Done);

impl Drop for Mark<'_> {
    fn drop(&mut self) {
        *self.0.done.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.0.woke.notify_all();
    }
}

/// Whether the tick [`Ticker::beside`] runs is done, and waits for it.
#[derive(Default)]
pub struct Done {
    done: Mutex<bool>,
    woke: Condvar,
}

/// How often [`Done::wait_until`] looks while it waits for a deadline.
const LOOK: Duration = Duration::from_micros(250);

impl Done {
    pub fn is_done(&self) -> bool {
        *self.done.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Waits for the tick to be done.
    pub fn wait(&self) {
        let mut done = self.done.lock().unwrap_or_else(|e| e.into_inner());
        while !*done {
            done = self.woke.wait(done).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Waits until the tick is done or `deadline` comes, whichever is first: whether the tick is
    /// done. The deadline is met precisely (a frame's start): the wait looks every [`LOOK`] and
    /// ends with [`crate::timing::sleep_until`].
    pub fn wait_until(&self, deadline: Instant) -> bool {
        loop {
            if self.is_done() {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let left = deadline - now;
            if left <= crate::timing::SPIN {
                crate::timing::sleep_until(deadline);
                return self.is_done();
            }
            crate::timing::sleep((left - crate::timing::SPIN).min(LOOK));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The frames' side sees the tick's end, and both sides' results come back. The tick runs
    /// until the frames' side lets it end, so the checks before then hold however late either
    /// thread is scheduled.
    #[test]
    fn a_tick_beside_the_frames_hands_both_back() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let ticker = Ticker::default();
        let (end, ending) = std::sync::mpsc::channel::<()>();
        let ended = &AtomicBool::new(false);
        let (tick, frames) = ticker.beside(
            move || {
                assert!(
                    crate::priority::active_on_current_thread(),
                    "the tick thread holds MMCSS Games priority"
                );
                // Never waits forever: a frames' side that failed doesn't let it end.
                let _ = ending.recv_timeout(Duration::from_secs(60));
                ended.store(true, Ordering::Relaxed);
                std::thread::current().name().map(str::to_owned)
            },
            |done| {
                assert!(!done.is_done(), "done before the tick ran");
                let early = Instant::now() + Duration::from_millis(2);
                assert!(!done.wait_until(early), "a deadline before the tick's end");
                assert!(Instant::now() >= early, "woke before the deadline");
                assert!(!done.is_done(), "done before the tick ended");
                end.send(()).expect("the tick");
                done.wait();
                assert!(done.is_done());
                assert!(
                    ended.load(Ordering::Relaxed),
                    "the wait ended before the tick"
                );
                assert!(
                    done.wait_until(Instant::now() + Duration::from_secs(1)),
                    "the tick ended"
                );
                7
            },
        );
        assert_eq!(
            tick.as_deref(),
            Some("tick"),
            "the tick ran on the tick's thread"
        );
        assert_eq!(frames, 7);
    }

    /// A tick that panics still ends the frames' wait, and its panic comes out.
    #[test]
    fn a_tick_that_panics_ends_the_wait() {
        let ticker = Ticker::default();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            ticker.beside(|| -> u32 { panic!("the tick stopped") }, |done| done.wait())
        }));
        assert!(r.is_err(), "the tick's panic came out");
        // The thread is still there for the next tick.
        let (t, ()) = ticker.beside(|| 1u32, |done| done.wait());
        assert_eq!(t, 1);
    }

    /// `take_latest` extracts the latest tick's frame before `clear()` drops it, so `Aside`
    /// swaps can keep the paused frame's draws for live display previews.
    #[test]
    fn take_latest_preserves_frame_before_clear() {
        let mut p = Paced::default();
        let f = Frame {
            events: Vec::new(),
            pads: Default::default(),
            ended: false,
            draws: vec![melee_sim::hsd::display::Draw::SnapCopy],
        };
        p.latest = Some((f, Instant::now()));
        let taken = p.take_latest().expect("latest frame");
        assert_eq!(taken.draws.len(), 1);
        assert!(p.take_latest().is_none());
        p.clear();
    }

    /// Switching effective modes (`Interpolate -> Extrapolate -> Interpolate`) in `Paced::landed`
    /// clears stale blend captures so scene transitions never blend across unrelated scenes.
    #[test]
    fn mode_transitions_clear_stale_blend_buffers() {
        crate::on_game_stack(|| {
            let game = Box::<Game>::default();
            let mut p = Paced::default();
            let frame = || Frame {
                events: Vec::new(),
                pads: Default::default(),
                ended: false,
                draws: vec![melee_sim::hsd::display::Draw::SnapCopy],
            };
            let due = Instant::now();

            // Two menu ticks in Interpolate: tick 0 fills `after` (`before` empty), tick 1 fills `before`.
            p.landed(Mode::Interpolate, &game, frame(), due);
            assert_eq!(p.mode(), Some(Mode::Interpolate));
            assert!(!p.interpolated());
            assert!(!p.predicted());
            p.landed(Mode::Interpolate, &game, frame(), due);
            assert!(p.interpolated());
            assert!(!p.predicted());

            // Enter a match in Extrapolate with a predicted `back.toward`: `before`/`after` clear,
            // `toward` takes the prediction.
            p.back.toward.fill(&game, &frame().draws);
            p.landed(Mode::Extrapolate, &game, frame(), due);
            assert_eq!(p.mode(), Some(Mode::Extrapolate));
            assert!(!p.interpolated(), "stale Interpolate capture must clear");
            assert!(p.predicted());

            // Exit match back to Results/CSS in Interpolate: `toward` clears, and tick 0 has an
            // empty `before` (drawn exact, no stale blend from before the match).
            p.landed(Mode::Interpolate, &game, frame(), due);
            assert_eq!(p.mode(), Some(Mode::Interpolate));
            assert!(!p.predicted(), "stale Extrapolate prediction must clear");
            assert!(
                !p.interpolated(),
                "first Interpolate tick after Extrapolate must not blend from stale before"
            );

            // Second Interpolate tick starts blending `N-1 -> N` normally.
            p.landed(Mode::Interpolate, &game, frame(), due);
            assert!(p.interpolated());
            assert!(!p.predicted());

            // Stalling freezes Interpolate (clears `before`) and Extrapolate (clears `toward`).
            p.hold_still();
            assert!(
                !p.interpolated(),
                "hold_still must freeze Interpolate blend"
            );
            assert!(!p.predicted());
            p.back.toward.fill(&game, &frame().draws);
            p.landed(Mode::Extrapolate, &game, frame(), due);
            assert!(p.predicted());
            p.hold_still();
            assert!(!p.predicted(), "hold_still must freeze Extrapolate blend");
            assert!(!p.interpolated());
        });
    }
}
