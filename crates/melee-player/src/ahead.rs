//! A replay's or a command-line match's first frames drawn ahead, before its window's first
//! frame, while the window shows the "Starting Melee…" meter. With an empty cache folder and a
//! cold driver cache the first frames' specialized pipelines are made at their draws (60 in the
//! first 15 ticks of `fox-marth-bf`, half a second each on this PC's driver with nothing cached),
//! which froze the first frame for 4 to 5 s with only the window's words showing, and the next
//! ones for a second or two each (docs/player.md, "Waits at startup"). The match is opened a
//! second time on a thread of its own and its first ticks played headless, each frame drawn by a
//! renderer of its own on the device ([`melee_gpu::Renderer::draw_ahead`]), which makes those
//! pipelines and shares them with the renderer that shows the match: its draws take them
//! (`melee_gpu`'s `Specializer::make_now`) rather than make them. A replay's goes on drawing
//! ahead while the replay plays, for its first minute ([`LOOKAHEAD`]): the replay's inputs are
//! known, so its later frames' pipelines are made before it gets there. The match the window
//! plays isn't touched: the second one is thrown away, its frames too.
//!
//! With a saved list (not a first run) the same wait gives the player's own saved specialized
//! pipelines their few seconds instead ([`crate::pipelines::SAVED_LIST_WAIT`]), as before, and
//! draws ahead only if they weren't all made. On a first run the renderer's lists are asked for
//! only after the first frames are drawn ahead: the shipped list's first pipelines are the
//! boot's and the menus', not a match's, and made meanwhile they'd take the processor from the
//! first frames'.

use std::sync::mpsc;
use std::time::Instant;

use crate::Args;
use crate::progress::{Progress, View};

/// How many ticks are drawn ahead before the first frame: the match's countdown and its GO. A
/// cold first run of `fox-marth-bf` made 62 pipelines at ticks 0 to 14 and 49 at 64 to 83 (its
/// GO), then a few at a time.
pub const TICKS: u32 = 90;

/// How far a replay is drawn ahead in all, the first [`TICKS`] included: its first minute.
pub const LOOKAHEAD: u32 = 3600;

/// The ticks to draw ahead before the first frame: [`TICKS`], or `MELEE_AHEAD_TICKS` (0 draws
/// none: measuring without).
pub fn ticks() -> u32 {
    std::env::var("MELEE_AHEAD_TICKS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(TICKS)
}

/// The first frames being drawn ahead, then a replay's drawing ahead while it plays. Dropped, the
/// drawing stops and its thread is waited for.
pub struct Ahead {
    progress: Progress,
    started: Instant,
    own: mpsc::Receiver<melee_gpu::Renderer>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Ahead {
    /// The renderer that shows the match, once the first frames are drawn ahead.
    pub fn take(&self) -> Option<melee_gpu::Renderer> {
        self.own.try_recv().ok()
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
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// On a thread of its own: with a saved list, asks `own` for its lists (`lists`: the player's;
/// tests ask for none) and waits for the saved specialized pipelines (a few seconds at most);
/// then, unless those were all made, draws the match `args` opens ahead for `n` ticks
/// ([`ticks`]) with `ahead` (a renderer on the same device, sharing its specialized pipelines
/// with `own`), and with no saved list asks `own` for its lists after. Then gives `own` back
/// ([`Ahead::take`]), and a replay goes on being drawn ahead to [`LOOKAHEAD`] (`lookahead`
/// ticks in all).
pub fn start(
    mut own: melee_gpu::Renderer,
    mut ahead: melee_gpu::Renderer,
    args: &Args,
    (one_thread, fast): (bool, bool),
    (n, lookahead, lists): (u32, u32, bool),
) -> Ahead {
    let mut args = args.clone();
    // The second match plays no sound.
    args.mute = true;
    let lookahead = if args.replay.is_some() { lookahead } else { n };
    let progress = Progress::new(crate::STARTING);
    let p = progress.clone();
    let (give, taken) = mpsc::channel();
    let thread = std::thread::Builder::new()
        .name("melee-hd ahead".into())
        .stack_size(crate::GAME_STACK)
        .spawn(move || {
            let draws = n > 0 && melee_gpu::TevMode::from_env() == melee_gpu::TevMode::Async;
            let saved = lists && crate::pipelines::saved();
            if saved || !draws {
                if lists {
                    crate::pipelines::warm(&mut own);
                }
                let start = Instant::now();
                let (made, of) = own.finish_specialized_within(crate::pipelines::SAVED_LIST_WAIT);
                if of > 0 {
                    eprintln!(
                        "specialized pipelines: {made} of {of} made in {:.0} ms before the first frame",
                        start.elapsed().as_secs_f64() * 1000.0
                    );
                }
                if made == of || !draws {
                    let _ = give.send(own);
                    return;
                }
            }
            ahead.draw_ahead();
            let start = Instant::now();
            let mut drawer = match Drawer::new(&args, &mut own, ahead, (one_thread, fast)) {
                Ok(d) => Some(d),
                Err(e) => {
                    eprintln!("the first frames weren't drawn ahead: {e}");
                    None
                }
            };
            if let Some(d) = &mut drawer {
                while d.tick < n && !p.cancelled() && d.step() {
                    p.set(d.tick as f32 / n as f32);
                }
                eprintln!(
                    "the first frames: {} ticks drawn ahead in {:.0} ms, pipelines made at ticks {}",
                    d.tick,
                    start.elapsed().as_secs_f64() * 1000.0,
                    d.made_at()
                );
            }
            // The lists from now: their pipelines aren't the first frames', and made meanwhile
            // they'd have kept the processor from those (a cold first run has no saved list).
            if lists && !saved {
                crate::pipelines::warm(&mut own);
            }
            let _ = give.send(own);
            // A replay goes on, ahead of the window's.
            let Some(mut d) = drawer else { return };
            let (from, start) = (d.tick, Instant::now());
            d.at.clear();
            while d.tick < lookahead && !p.cancelled() && d.step() {}
            if d.tick > from {
                eprintln!(
                    "drawn ahead while the replay played: ticks {from} to {} in {:.0} ms, pipelines made at ticks {}",
                    d.tick,
                    start.elapsed().as_secs_f64() * 1000.0,
                    d.made_at()
                );
            }
        })
        .expect("the thread drawing ahead");
    Ahead {
        progress,
        started: Instant::now(),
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
    /// The match `args` opens, drawn by `renderer` (`own`'s transforms taken, not made again).
    fn new(
        args: &Args,
        own: &mut melee_gpu::Renderer,
        mut renderer: melee_gpu::Renderer,
        (one_thread, fast): (bool, bool),
    ) -> Result<Drawer, String> {
        // A match's own session: never a power-on, which would record a session of its own.
        let session = crate::Session::start(args)?;
        if fast {
            renderer.share_transforms(own);
        }
        let mut frames = melee_render::frame::Frames::new();
        frames.space.load_dol(&session.dol);
        frames.hsd.widescreen = args.aspect.widescreen();
        crate::cosmetic_frames(&mut frames, args);
        Ok(Drawer {
            session,
            renderer: crate::gpu_for(renderer, one_thread, fast),
            frames,
            tick: 0,
            at: Vec::new(),
        })
    }

    /// Plays a tick and draws its frame; whether the match goes on.
    fn step(&mut self) -> bool {
        let rest = [melee_sim::input::pad::PadStatus::default(); 4];
        let f = self.session.tick(rest);
        if !f.draws.is_empty() {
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
