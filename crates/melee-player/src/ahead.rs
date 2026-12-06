//! A replay's or a command-line match's first frames drawn ahead, before its window's first
//! frame, while the window shows the "Starting Melee…" meter. With an empty cache folder and a
//! cold driver cache the first frames' specialized pipelines are made at their draws (60 in the
//! first 15 ticks of `fox-marth-bf`, half a second each on this PC's driver with nothing cached),
//! which froze the first frame for 4 to 5 s with only the window's words showing, and the next
//! ones for a second or two each (docs/player.md, "Waits at startup"). The match is opened a
//! second time on a thread of its own and its first ticks played headless, each frame drawn by a
//! renderer of its own on the device ([`melee_gpu::Renderer::draw_ahead`]), which makes those
//! pipelines and shares them with the renderer that shows the match: its draws take them
//! (`melee_gpu`'s `Specializer::make_now`) rather than make them. The match the window plays
//! isn't touched, nor the thread its ticks run on: the second match is its own, opened from the
//! command line's arguments, and thrown away, its frames too.
//!
//! A replay goes on being drawn ahead while it plays, for its first minute ([`LOOKAHEAD`]): its
//! inputs are known, so its later frames' pipelines are made before it gets there. The drawing
//! keeps ahead of the replay's place ([`Pace`], the time since its first frame): where it has
//! fallen within [`MIN_LEAD`] of it, it plays on without drawing until it's [`LEAD`] ahead again
//! (a frame the replay is about to show is made at its draw anyway), and it waits rather than get
//! more than [`MAX_LEAD`] ahead. The renderer's lists wait meanwhile ([`melee_gpu::ListsHeld`]):
//! on the worker the drawing ahead, beside them, got to the replay's later pipelines no sooner
//! than the replay did, which froze it 1.0 to 1.4 s.
//!
//! With a saved list (not a first run) the same wait gives the player's own saved specialized
//! pipelines their few seconds instead ([`crate::pipelines::SAVED_LIST_WAIT`]), as before, and
//! draws ahead only if they weren't all made. On a first run the renderer's lists are asked for
//! only after the first frames are drawn ahead: the shipped list's first pipelines are the
//! boot's and the menus', not a match's, and made meanwhile they'd take the processor from the
//! first frames'.
//!
//! Drawing ahead writes nothing: the second match is a match's own session ([`second_match`]
//! refuses a console's, which would record a session, and turns off whatever records), muted.

use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::{Duration, Instant};

use crate::Args;
use crate::progress::{Progress, View};

/// How many ticks are drawn ahead before the first frame: the match's countdown and its GO. A
/// cold first run of `fox-marth-bf` made 62 pipelines at ticks 0 to 14 and 49 at 64 to 83 (its
/// GO), then a few at a time.
pub const TICKS: u32 = 90;

/// How far a replay is drawn ahead in all, the first [`TICKS`] included: its first minute.
pub const LOOKAHEAD: u32 = 3600;

/// How close to the replay's place the drawing ahead may fall before it plays on without drawing
/// (a second), how far ahead that takes it (two seconds), and the furthest ahead it goes (twenty).
pub const MIN_LEAD: u32 = 60;
pub const LEAD: u32 = 120;
pub const MAX_LEAD: u32 = 1200;

/// The ticks to draw ahead before the first frame: [`TICKS`], or `MELEE_AHEAD_TICKS` (0 draws
/// none: measuring without).
pub fn ticks() -> u32 {
    std::env::var("MELEE_AHEAD_TICKS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(TICKS)
}

/// The replay's actual playback position and pause state, updated by the player loop so pausing,
/// seeking, or changing playback speed never causes draw-ahead to drift on wall-clock time.
#[derive(Default)]
struct PaceState {
    playing: Option<u32>,
    paused: bool,
    cancelled: bool,
}

#[derive(Default)]
struct Pace {
    state: Mutex<PaceState>,
    wake: Condvar,
}

impl Pace {
    fn start(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.playing.is_none() {
            s.playing = Some(0);
            self.wake.notify_all();
        }
    }

    fn set(&self, tick: u32, paused: bool) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.playing != Some(tick) || s.paused != paused {
            s.playing = Some(tick);
            s.paused = paused;
            self.wake.notify_all();
        }
    }

    fn cancel(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.cancelled = true;
        self.wake.notify_all();
    }

    fn snapshot(&self) -> (Option<u32>, bool) {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        (s.playing, s.paused)
    }

    /// Waits while `step_at` still says [`Step::Wait`], the pause state matches `was_paused`, and
    /// the thread is not cancelled. Returning on pause transitions lets the caller immediately
    /// release or re-engage `ListsHeld` when the user pauses while draw-ahead is already waiting.
    fn wait_while_far_ahead(&self, tick: u32, catching: bool, was_paused: bool) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while !s.cancelled
            && s.paused == was_paused
            && step_at(tick, s.playing, s.paused, catching) == Step::Wait
        {
            s = self.wake.wait(s).unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// What the drawing ahead does next at `tick`, the replay at `playing` (none: not started).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// Play the tick and draw its frame.
    Draw,
    /// Play the tick without drawing: the replay is about to get there, or is past it.
    Catch,
    /// Wait: far enough ahead.
    Wait,
}

/// The drawing ahead's next step at `tick`, the replay at `playing` (with `paused`), `catching`
/// up already.
fn step_at(tick: u32, playing: Option<u32>, paused: bool, catching: bool) -> Step {
    let Some(at) = playing else {
        return Step::Draw;
    };
    let lead = tick.saturating_sub(at);
    if paused {
        if tick < at {
            Step::Catch
        } else if lead > MAX_LEAD {
            Step::Wait
        } else {
            Step::Draw
        }
    } else if tick < at.saturating_add(MIN_LEAD) || (catching && lead < LEAD) {
        Step::Catch
    } else if lead > MAX_LEAD {
        Step::Wait
    } else {
        Step::Draw
    }
}

/// The first frames being drawn ahead, then a replay's drawing ahead while it plays. Dropped, the
/// drawing stops and its thread is waited for.
pub struct Ahead {
    progress: Progress,
    started: Instant,
    pace: Arc<Pace>,
    own: mpsc::Receiver<melee_gpu::Renderer>,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// Result of polling [`Ahead::take`] for the main window's renderer.
pub enum Take {
    Ready(Box<melee_gpu::Renderer>),
    Waiting,
    /// The draw-ahead thread exited without returning the renderer (for example after a panic).
    Failed,
}

impl Ahead {
    /// The renderer that shows the match, once the first frames are drawn ahead: the replay plays
    /// from now, and the drawing ahead keeps ahead of it.
    pub fn take(&self) -> Take {
        match self.own.try_recv() {
            Ok(r) => {
                self.pace.start();
                Take::Ready(Box::new(r))
            }
            Err(mpsc::TryRecvError::Empty) => Take::Waiting,
            Err(mpsc::TryRecvError::Disconnected) => Take::Failed,
        }
    }

    /// Updates the replay's current playback tick and pause state so draw-ahead stays aligned with
    /// real playback instead of drifting with wall-clock time.
    pub fn set_playback(&self, tick: u32, paused: bool) {
        self.pace.set(tick, paused);
    }

    /// The meter at `now`, once the wait has lasted [`crate::progress::SHOW_AFTER`]: a spinner,
    /// then how far the first frames are drawn.
    pub fn view(&self, now: Instant) -> Option<View> {
        crate::progress::shown(self.started, now).then(|| View {
            what: self.progress.what(),
            fraction: self.progress.fraction(),
            cancelable: false,
        })
    }

    /// Waits for the thread's end (tests).
    #[cfg(test)]
    pub fn join(mut self) {
        if let Some(t) = self.thread.take() {
            t.join().unwrap_or_else(|p| std::panic::resume_unwind(p));
        }
    }
}

impl Drop for Ahead {
    fn drop(&mut self) {
        self.progress.cancel();
        self.pace.cancel();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The arguments the second match is opened with: `args`' match, muted, recording nothing, or
/// why it isn't drawn ahead (a console from power-on or a played-back session, whose second
/// power-on would record a session of its own in the player's folders).
fn second_match(args: &Args) -> Result<Args, String> {
    if args.power_on || args.inputs.is_some() || args.front {
        return Err("a console's session isn't drawn ahead".to_owned());
    }
    if args.comm.is_some() && args.replay.is_none() {
        return Err("a comm file's session needs its replay path to draw ahead".to_owned());
    }
    let mut a = args.clone();
    a.mute = true;
    a.record_session = None;
    a.session_record = false;
    a.saves = None;
    a.latency_log = None;
    a.perf_report = None;
    Ok(a)
}

/// On a thread of its own: with a saved list, asks `own` for its lists (`lists`: the player's;
/// tests ask for none) and waits for the saved specialized pipelines (a few seconds at most);
/// then, unless those were all made, draws the match `args` opens ahead for `n` ticks
/// ([`ticks`]) with `ahead` (a renderer on the same device, sharing its specialized pipelines
/// with `own`), and with no saved list asks `own` for its lists after, held while a replay is
/// drawn ahead. Then gives `own` back ([`Ahead::take`]), and a replay goes on being drawn ahead
/// to `lookahead` ticks in all, kept ahead of its place.
pub fn start(
    own: melee_gpu::Renderer,
    mut ahead: melee_gpu::Renderer,
    args: &Args,
    seeded: Option<crate::Session>,
    (one_thread, fast): (bool, bool),
    (n, lookahead, lists): (u32, u32, bool),
) -> Ahead {
    let second = second_match(args);
    let n = if second.is_ok() { n } else { 0 };
    let lookahead = if args.replay.is_some() { lookahead } else { n };
    let progress = Progress::new(crate::text::Text::StartingMelee.get());
    let pace = Arc::new(Pace::default());
    let (p, paced) = (progress.clone(), pace.clone());
    let (give, taken) = mpsc::channel();
    let thread = std::thread::Builder::new()
        .name("melee-hd ahead".into())
        .stack_size(crate::GAME_STACK)
        .spawn(move || {
            let _fp = crate::ResetFpMode;
            let mut own = Some(own);
            let prep = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let own_ref = own.as_mut().expect("renderer");
                let mode = melee_gpu::TevMode::for_device(own_ref.device());
                // On GL (Serial) nothing is made beside the drawing thread: the player draws
                // nothing ahead there.
                let draws = n > 0 && mode == melee_gpu::TevMode::Async;
                let saved_lists = lists.then(crate::pipelines::load_saved);
                let saved = saved_lists
                    .as_ref()
                    .is_some_and(|l| !l.specialized.is_empty());
                if saved || !draws {
                    if let Some(loaded) = &saved_lists {
                        crate::pipelines::warm_with(own_ref, None, loaded);
                    }
                    let start = Instant::now();
                    let deadline = start + crate::pipelines::SAVED_LIST_WAIT;
                    let (mut made, mut of) = (0, 0);
                    while !p.cancelled() {
                        let remaining = deadline.saturating_duration_since(Instant::now());
                        if remaining.is_zero() {
                            break;
                        }
                        let slice = remaining.min(Duration::from_millis(50));
                        let done;
                        (made, of, done) = own_ref.finish_specialized_step(slice);
                        if done || made == of {
                            break;
                        }
                    }
                    if of > 0 {
                        eprintln!(
                            "specialized pipelines: {made} of {of} made in {:.0} ms before the first frame",
                            start.elapsed().as_secs_f64() * 1000.0
                        );
                    }
                    if p.cancelled() || made == of || !draws {
                        return (None, None);
                    }
                }
                if p.cancelled() {
                    return (None, None);
                }
                ahead.draw_ahead();
                let start = Instant::now();
                let cancel = p.cancel_flag();
                // A panic drawing ahead (the second match's) leaves the window's match to make its
                // own pipelines: the renderer is given back whatever happens.
                let opened = second.and_then(|a| {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        Drawer::new(&a, seeded, own_ref, ahead, (one_thread, fast), &cancel)
                    }))
                    .unwrap_or_else(|p| Err(crate::panic_text(&p)))
                });
                let mut drawer = match opened {
                    Ok(d) => Some(d),
                    Err(e) => {
                        eprintln!("the first frames weren't drawn ahead: {e}");
                        None
                    }
                };
                if let Some(d) = &mut drawer {
                    let drew = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        while d.tick < n && !p.cancelled() && d.step(true) {
                            p.set(d.tick as f32 / n as f32);
                        }
                    }));
                    eprintln!(
                        "the first frames: {} ticks drawn ahead in {:.0} ms, pipelines made at ticks {}",
                        d.tick,
                        start.elapsed().as_secs_f64() * 1000.0,
                        d.made_at()
                    );
                    if drew.is_err() {
                        drawer = None;
                    }
                }
                // The lists from now: their pipelines aren't the first frames', and made meanwhile
                // they'd have kept the processor from those (a cold first run has no saved list).
                // They wait while a replay is drawn ahead.
                let held = (drawer.is_some() && lookahead > n).then(|| own_ref.hold_lists());
                if !saved
                    && let Some(loaded) = &saved_lists
                {
                    crate::pipelines::warm_with(own_ref, None, loaded);
                }
                (drawer, held)
            }));
            let (drawer, mut held) = match prep {
                Ok(res) => {
                    if let Some(r) = own.take() {
                        let _ = give.send(r);
                    }
                    res
                }
                Err(payload) => {
                    eprintln!(
                        "draw-ahead setup panicked: {}",
                        crate::panic_text(&payload)
                    );
                    if let Some(r) = own.take() {
                        let _ = give.send(r);
                    }
                    return;
                }
            };
            // A replay goes on, ahead of the window's.
            let Some(mut d) = drawer else { return };
            let (from, start) = (d.tick, Instant::now());
            d.at.clear();
            let mut caught = 0;
            let mut catching = false;
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                while d.tick < lookahead && !p.cancelled() {
                    let (playing, paused) = paced.snapshot();
                    let step = step_at(d.tick, playing, paused, catching);
                    catching = step == Step::Catch;
                    let goes_on = match step {
                        Step::Draw => d.step(true),
                        Step::Catch => {
                            caught += 1;
                            d.step(false)
                        }
                        Step::Wait => {
                            // Release the background warming hold ONLY while replay playback is
                            // paused; during active playback `Step::Wait` wakes ~60x/s as the
                            // playhead advances, and dropping the hold there would let multi-second
                            // list compiles preempt draw-ahead pipelines.
                            if paused
                                && let Some(h) = held.as_mut()
                            {
                                h.pause();
                            }
                            paced.wait_while_far_ahead(d.tick, catching, paused);
                            if paused
                                && !p.cancelled()
                                && let Some(h) = held.as_mut()
                            {
                                h.resume();
                            }
                            true
                        }
                    };
                    if !goes_on {
                        break;
                    }
                }
            }));
            drop(held);
            let ticks_drawn = d.tick;
            let made_at = d.made_at();
            drop(d);
            crate::pipelines::trim_heap();
            if ticks_drawn > from {
                eprintln!(
                    "drawn ahead while the replay played: ticks {from} to {ticks_drawn} in {:.0} ms ({caught} played without drawing to keep ahead), pipelines made at ticks {made_at}",
                    start.elapsed().as_secs_f64() * 1000.0,
                );
            }
        })
        .expect("the thread drawing ahead");
    Ahead {
        progress,
        started: Instant::now(),
        pace,
        own: taken,
        thread: Some(thread),
    }
}

/// The second match and what draws it.
struct Drawer {
    session: crate::Session,
    renderer: melee_render::gpu::Gpu,
    frames: melee_render::frame::Frames,
    /// Ticks played.
    tick: u32,
    /// The ticks whose frames made pipelines, how many and the time it took.
    at: Vec<(u32, u64, f64)>,
}

impl Drawer {
    /// The match `args` opens ([`second_match`]'s), or `seeded` (a muted clone of the already-loaded
    /// match session), drawn by `renderer` (`own`'s transforms taken, not made again).
    fn new(
        args: &Args,
        seeded: Option<crate::Session>,
        own: &mut melee_gpu::Renderer,
        mut renderer: melee_gpu::Renderer,
        (one_thread, fast): (bool, bool),
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<Drawer, String> {
        // A match's own session: never a power-on, which would record a session of its own.
        let session = match seeded {
            Some(s) if s.is_match() => s,
            _ => crate::Session::start_cancellable(args, cancel)?,
        };
        if fast {
            renderer.share_transforms(own);
        }
        let frames = crate::session::make_match_frames(&session.dol, args.aspect, args);
        Ok(Drawer {
            session,
            renderer: crate::gpu_for(renderer, one_thread, fast),
            frames,
            tick: 0,
            at: Vec::new(),
        })
    }

    /// Plays a tick and, with `draw`, draws its frame; whether the match goes on.
    fn step(&mut self, draw: bool) -> bool {
        let rest = [melee_sim::input::pad::PadStatus::default(); 4];
        let f = self.session.tick(rest);
        if draw && !f.draws.is_empty() {
            let before = melee_gpu::made::Made::now();
            let (game, data) = (self.session.game(), self.session.data());
            if self.renderer.is_fast() {
                self.renderer
                    .draw(&mut self.frames, game, data, &f.draws, None);
            } else {
                let fifo = self.frames.frame(game, data, &f.draws);
                self.renderer.run(&self.frames.space, data, &fifo, None);
            }
            let made = before.since();
            let what = melee_gpu::made::What::OnTheSpot;
            if made.count(what) > 0 {
                let ms = made.time(what).as_secs_f64() * 1000.0;
                self.at.push((self.tick, made.count(what), ms));
            }
        }
        self.session.recycle(f);
        self.tick += 1;
        !self.session.ended
    }

    /// [`Drawer::at`] as "0: 40 in 3200 ms, 7: 2 in 600 ms".
    fn made_at(&self) -> String {
        let at: Vec<String> = (self.at.iter())
            .map(|(t, n, ms)| format!("{t}: {n} in {ms:.0} ms"))
            .collect();
        at.join(", ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Drawing ahead writes nothing to the player's folders: a console's session (from power-on,
    /// or a recorded session played back, or the front end's) isn't drawn ahead at all, since its
    /// second power-on would record a session in the settings folder (an early version's test
    /// did), and a match's second copy records nothing and plays no sound.
    #[test]
    fn drawing_ahead_records_nothing() {
        let defaults = crate::parse_args_from(Vec::new()).expect("the defaults");
        let mut replay = defaults.clone();
        replay.front = false;
        replay.power_on = false;
        replay.replay = Some(std::path::PathBuf::from("r.slp"));
        replay.record_session = Some("x.inputs".to_owned());
        replay.latency_log = Some("l.csv".to_owned());
        let a = second_match(&replay).expect("a replay's drawn ahead");
        assert!(a.mute && !a.session_record);
        assert!(a.record_session.is_none() && a.saves.is_none());
        assert!(a.latency_log.is_none() && a.perf_report.is_none());
        for (name, f) in [
            (
                "power-on",
                (|a: &mut Args| a.power_on = true) as fn(&mut Args),
            ),
            ("inputs", |a: &mut Args| {
                a.inputs = Some("s.inputs".to_owned())
            }),
            ("front", |a: &mut Args| a.front = true),
            ("comm without replay", |a: &mut Args| {
                a.comm = Some("play.json".to_owned());
                a.replay = None;
            }),
        ] {
            let mut a = replay.clone();
            f(&mut a);
            assert!(second_match(&a).is_err(), "{name} drawn ahead");
        }
        // A comm file with its resolved replay path is drawn ahead as that replay.
        let mut comm_with_replay = replay.clone();
        comm_with_replay.comm = Some("play.json".to_owned());
        let a = second_match(&comm_with_replay).expect("comm with replay path");
        assert_eq!(a.replay.as_deref(), Some(std::path::Path::new("r.slp")));
    }

    /// The drawing ahead keeps ahead of the replay: it draws before the replay starts and while
    /// it's at least a second ahead; nearer, it plays without drawing until it's two seconds
    /// ahead; past twenty, it waits. When paused, it stays aligned with the real playhead instead
    /// of drifting into `Catch` on wall-clock time.
    #[test]
    fn the_drawing_ahead_keeps_ahead_of_the_replay() {
        assert_eq!(step_at(500, None, false, false), Step::Draw);
        assert_eq!(step_at(500, Some(100), false, false), Step::Draw);
        assert_eq!(step_at(150, Some(100), false, false), Step::Catch);
        assert_eq!(step_at(50, Some(100), false, false), Step::Catch);
        assert_eq!(step_at(100 + LEAD - 1, Some(100), false, true), Step::Catch);
        assert_eq!(step_at(100 + LEAD, Some(100), false, true), Step::Draw);
        assert_eq!(
            step_at(100 + MIN_LEAD + 1, Some(100), false, false),
            Step::Draw
        );
        assert_eq!(
            step_at(100 + MAX_LEAD + 1, Some(100), false, false),
            Step::Wait
        );
        // Paused at tick 100: ticks at or ahead of 100 draw up to MAX_LEAD, then wait (never Catch).
        assert_eq!(step_at(100, Some(100), true, false), Step::Draw);
        assert_eq!(step_at(120, Some(100), true, false), Step::Draw);
        assert_eq!(
            step_at(100 + MAX_LEAD + 1, Some(100), true, false),
            Step::Wait
        );
        // Paused after seeking ahead to 500: ticks behind the playhead catch up without drawing.
        assert_eq!(step_at(120, Some(500), true, false), Step::Catch);
    }

    #[test]
    fn take_reports_failed_when_sender_drops_without_renderer() {
        let (tx, rx) = mpsc::channel();
        let ahead = Ahead {
            progress: Progress::new("starting"),
            started: Instant::now(),
            pace: Arc::new(Pace::default()),
            own: rx,
            thread: None,
        };
        assert!(matches!(ahead.take(), Take::Waiting));
        drop(tx);
        assert!(matches!(ahead.take(), Take::Failed));
    }

    #[test]
    fn wait_while_far_ahead_wakes_on_pause_transition() {
        let pace = Arc::new(Pace::default());
        pace.set(0, false);
        let p2 = pace.clone();
        let handle = std::thread::spawn(move || {
            p2.wait_while_far_ahead(MAX_LEAD + 10, false, false);
        });
        std::thread::sleep(Duration::from_millis(20));
        // Pausing while still far ahead must wake and return so the outer loop can pause `ListsHeld`.
        pace.set(0, true);
        handle
            .join()
            .expect("wait_while_far_ahead must wake on pause");
    }
}
