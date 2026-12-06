//! The waits the player shows. A job that can take more than about a second (an NKit image's
//! restoring, Melee's power-on) runs on a thread of its own while the window goes on drawing: a
//! meter in egui (the label, a bar where the job knows how far it has come, else a spinner, and
//! Cancel where the job can stop cleanly) once the wait has lasted [`SHOW_AFTER`], so a short one
//! shows nothing. The startup's steps are also timed into the log ([`mark`]), which is how the
//! waits worth a meter were found (docs/player.md, "Waits at startup").

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How long a wait goes without a meter: one that ends sooner shows nothing (no meter flashing
/// up for a moment on a fast machine); a longer one shows it from then.
pub const SHOW_AFTER: Duration = Duration::from_millis(400);

/// How often the window draws while a meter shows.
pub const FRAME: Duration = Duration::from_millis(33);

/// When the player started, for [`mark`]; set by the first call.
static LAUNCHED: OnceLock<Instant> = OnceLock::new();

/// Notes the launch's time: call first thing.
pub fn launched() {
    LAUNCHED.get_or_init(Instant::now);
}

/// The time since the launch.
pub fn since_launch() -> Duration {
    LAUNCHED.get_or_init(Instant::now).elapsed()
}

/// Logs a step of the startup with the time since the launch: `startup: WHAT at 1.23 s`.
pub fn mark(what: &str) {
    eprintln!("startup: {what} at {:.2} s", since_launch().as_secs_f64());
}

/// Logs a step that started at `since` with how long it took: `WHAT in 12 ms`.
pub fn took(what: &str, since: Instant) {
    eprintln!("{what} in {:.0} ms", since.elapsed().as_secs_f64() * 1000.0);
}

/// How far a job has come, shared by the job's thread and the window: a label, a fraction
/// (none when the job can't tell) and whether it was asked to stop.
#[derive(Clone, Default)]
pub struct Progress(Arc<Shared>);

#[derive(Default)]
struct Shared {
    what: Mutex<String>,
    /// The fraction done, as an `f32`'s bits; [`UNKNOWN`] when the job can't tell.
    fraction: AtomicU64,
    cancel: Arc<AtomicBool>,
}

/// [`Shared::fraction`] for a job that can't tell how far it has come.
const UNKNOWN: u64 = u64::MAX;

impl Progress {
    /// A job labeled `what`, not knowing yet how far it has come.
    pub fn new(what: &str) -> Progress {
        let p = Progress::default();
        p.0.fraction.store(UNKNOWN, Relaxed);
        p.say(what);
        p
    }

    /// Labels the job `what` from now on.
    pub fn say(&self, what: &str) {
        let mut w = self.0.what.lock().unwrap();
        if *w != what {
            what.clone_into(&mut w);
        }
    }

    /// The job has come `fraction` of the way (kept within 0 to 1).
    pub fn set(&self, fraction: f32) {
        let f = if fraction.is_nan() {
            0.0
        } else {
            fraction.clamp(0.0, 1.0)
        };
        self.0.fraction.store(u64::from(f.to_bits()), Relaxed);
    }

    /// How far the job has come, if it can tell.
    pub fn fraction(&self) -> Option<f32> {
        let bits = self.0.fraction.load(Relaxed);
        (bits != UNKNOWN).then(|| f32::from_bits(bits as u32))
    }

    /// The job's label.
    pub fn what(&self) -> String {
        self.0.what.lock().unwrap().clone()
    }

    /// Asks the job to stop.
    pub fn cancel(&self) {
        self.0
            .cancel
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// Whether the job was asked to stop.
    pub fn cancelled(&self) -> bool {
        self.0.cancel.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Shared atomic cancellation flag tied to [`Progress::cancel`].
    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.0.cancel)
    }
}

/// A job on a thread of its own, with its [`Progress`]. Dropped before it's done, it's asked to
/// stop and waited for, so a cancelable job never leaves its work half done.
pub struct Wait<T> {
    started: Instant,
    progress: Progress,
    cancelable: bool,
    thread: Option<JoinHandle<T>>,
}

impl<T: Send + 'static> Wait<T> {
    /// Starts `job`, labeled `what`, which can stop cleanly when its progress says so
    /// (`cancelable`, offering Cancel).
    pub fn start(
        what: &str,
        cancelable: bool,
        job: impl FnOnce(&Progress) -> T + Send + 'static,
    ) -> Wait<T> {
        let progress = Progress::new(what);
        let p = progress.clone();
        let thread = std::thread::Builder::new()
            .name("melee-hd wait".into())
            .spawn(move || job(&p))
            .expect("a wait's thread");
        Wait {
            started: Instant::now(),
            progress,
            cancelable,
            thread: Some(thread),
        }
    }
}

impl<T> Wait<T> {
    /// Whether the job is done.
    pub fn done(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// The job's result, waiting for it if need be (its panic goes on here).
    pub fn join(mut self) -> T {
        let thread = self.thread.take().expect("a wait joined once");
        thread
            .join()
            .unwrap_or_else(|p| std::panic::resume_unwind(p))
    }

    /// Asks the job to stop, if it can.
    pub fn cancel(&self) {
        if self.cancelable {
            self.progress.cancel();
        }
    }

    /// What the window shows of it at `now`: nothing until it has lasted [`SHOW_AFTER`].
    pub fn view(&self, now: Instant) -> Option<View> {
        shown(self.started, now).then(|| View {
            what: self.progress.what(),
            fraction: self.progress.fraction(),
            cancelable: self.cancelable && !self.progress.cancelled(),
        })
    }
}

impl<T> Drop for Wait<T> {
    fn drop(&mut self) {
        if let Some(t) = self.thread.take() {
            self.cancel();
            let _ = t.join();
        }
    }
}

/// Whether a wait started at `started` shows its meter at `now`.
pub fn shown(started: Instant, now: Instant) -> bool {
    now.saturating_duration_since(started) >= SHOW_AFTER
}

/// What a meter shows.
#[derive(Clone, Debug, PartialEq)]
pub struct View {
    pub what: String,
    /// How far, when the job can tell; else a spinner.
    pub fraction: Option<f32>,
    /// Whether it offers Cancel.
    pub cancelable: bool,
}

/// Draws `view` as a box in the middle of `ctx`'s screen, over whatever is under it, which it
/// keeps from being used meanwhile; whether Cancel was pressed.
pub fn show(ctx: &egui::Context, view: &View) -> bool {
    let mut cancel = false;
    egui::Modal::new(egui::Id::new("melee-hd wait")).show(ctx, |ui| {
        ui.set_width(360.0);
        ui.set_max_width(360.0);
        ui.vertical_centered(|ui| {
            ui.add_space(4.0);
            ui.label(egui::RichText::new(&view.what).heading());
            ui.add_space(10.0);
            match view.fraction {
                Some(f) => {
                    ui.add(
                        egui::ProgressBar::new(f)
                            .desired_width(320.0)
                            .show_percentage(),
                    );
                }
                None => {
                    ui.add(egui::Spinner::new().size(28.0));
                }
            }
            if view.cancelable {
                ui.add_space(10.0);
                let b = ui.add(
                    egui::Button::new(crate::text::Text::Cancel.get())
                        .min_size(egui::vec2(110.0, 28.0)),
                );
                if b.clicked() {
                    cancel = true;
                }
            }
            ui.add_space(4.0);
        });
    });
    cancel
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A wait shows nothing until it has lasted [`SHOW_AFTER`], then its meter.
    #[test]
    fn a_short_wait_shows_nothing() {
        let t = Instant::now();
        assert!(!shown(t, t));
        assert!(!shown(t, t + SHOW_AFTER - Duration::from_millis(1)));
        assert!(shown(t, t + SHOW_AFTER));
        assert!(shown(t, t + Duration::from_secs(9)));
        // A clock read before the start counts as no time.
        assert!(!shown(t + Duration::from_secs(1), t));
        assert!(SHOW_AFTER < Duration::from_secs(1));
    }

    /// The thread's progress reaches the window's view: the label, the fraction (kept within
    /// 0 to 1, none until the job tells one) and a cancel.
    #[test]
    fn progress_reaches_the_view() {
        let p = Progress::new("Starting");
        assert_eq!(p.fraction(), None);
        p.set(0.25);
        assert_eq!(p.fraction(), Some(0.25));
        p.set(1.5);
        assert_eq!(p.fraction(), Some(1.0));
        p.set(-1.0);
        assert_eq!(p.fraction(), Some(0.0));
        p.set(f32::NAN);
        assert_eq!(p.fraction(), Some(0.0));
        p.say("Checking");
        assert_eq!(p.what(), "Checking");
        assert!(!p.cancelled());
        p.clone().cancel();
        assert!(p.cancelled());
    }

    /// A job's result comes back once it's done; Cancel reaches a cancelable job and stops it,
    /// and isn't offered once pressed; a job that can't stop isn't asked to.
    #[test]
    fn a_wait_runs_its_job_and_cancels_it() {
        let w = Wait::start("Adding", false, |p| {
            p.set(0.5);
            2 + 2
        });
        assert_eq!(w.join(), 4);

        let w = Wait::start("Waiting", true, |p| {
            p.set(0.1);
            while !p.cancelled() {
                std::thread::sleep(Duration::from_millis(1));
            }
            "stopped"
        });
        let later = Instant::now() + SHOW_AFTER;
        let v = w.view(later).expect("shown");
        assert!(v.cancelable);
        assert_eq!(v.what, "Waiting");
        assert!(!w.done());
        w.cancel();
        assert!(!w.view(later).unwrap().cancelable);
        assert_eq!(w.join(), "stopped");

        // The job reads whether it was asked to stop only after the cancel below, and the meter
        // is looked at before the wait started, so neither check hangs on the threads' timing.
        let (go, going) = std::sync::mpsc::channel::<()>();
        let before = Instant::now();
        let w = Wait::start("Booting", false, move |p| {
            let _ = going.recv_timeout(Duration::from_secs(60));
            p.cancelled()
        });
        assert_eq!(w.view(before), None);
        assert_eq!(w.view(before + SHOW_AFTER - Duration::from_millis(1)), None);
        w.cancel();
        go.send(()).expect("the job");
        assert!(!w.join(), "a job that can't stop was asked to");
    }

    /// A wait let go before its job is done asks the job to stop and waits for it: a restore
    /// dropped (the window closed) deletes its part before the player quits.
    #[test]
    fn a_wait_let_go_stops_its_job() {
        let ended = Arc::new(AtomicBool::new(false));
        let e = ended.clone();
        let w = Wait::start("Restoring", true, move |p| {
            // Never waits forever: only a wait that's never let go runs this out.
            let until = Instant::now() + Duration::from_secs(60);
            while !p.cancelled() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(1));
            }
            e.store(p.cancelled(), Relaxed);
        });
        drop(w);
        assert!(ended.load(Relaxed));
    }

    /// The meter draws in egui with and without a fraction and Cancel; Cancel is pressed by a
    /// click on it.
    #[test]
    fn the_meter_draws_and_cancels() {
        let ctx = egui::Context::default();
        let view = View {
            what: "Restoring the NKit image\u{2026}".into(),
            fraction: Some(0.4),
            cancelable: true,
        };
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0));
        let input = |events: Vec<egui::Event>| egui::RawInput {
            screen_rect: Some(screen),
            events,
            ..Default::default()
        };
        let mut button = None;
        let mut pressed = false;
        // Laid out once, then the button found and clicked.
        for _ in 0..2 {
            let _ = ctx.run_ui(input(vec![]), |ui| pressed |= show(ui.ctx(), &view));
        }
        let _ = ctx.run_ui(input(vec![]), |ui| {
            pressed |= show(ui.ctx(), &view);
            button = find_button(ui.ctx());
        });
        let at = button.expect("the Cancel button").center();
        let click = |pressed: bool| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let _ = ctx.run_ui(
            input(vec![egui::Event::PointerMoved(at), click(true)]),
            |ui| {
                pressed |= show(ui.ctx(), &view);
            },
        );
        let _ = ctx.run_ui(input(vec![click(false)]), |ui| {
            pressed |= show(ui.ctx(), &view);
        });
        assert!(pressed, "Cancel wasn't pressed");
        // A spinner, no Cancel: nothing to press.
        let spinner = View {
            fraction: None,
            cancelable: false,
            ..view
        };
        let mut pressed = false;
        let _ = ctx.run_ui(input(vec![click(true)]), |ui| {
            pressed |= show(ui.ctx(), &spinner)
        });
        let _ = ctx.run_ui(input(vec![click(false)]), |ui| {
            pressed |= show(ui.ctx(), &spinner)
        });
        assert!(!pressed);
    }

    /// Where the meter's Cancel button is, as egui last laid it out.
    fn find_button(ctx: &egui::Context) -> Option<egui::Rect> {
        let mut found = None;
        ctx.viewport(|v| {
            for w in v.this_pass.widgets.layers().flat_map(|(_, w)| w) {
                // The button, not the backdrop that covers the screen.
                let r = w.rect;
                if w.sense.senses_click()
                    && (100.0..200.0).contains(&r.width())
                    && r.height() >= 20.0
                {
                    found = Some(r);
                }
            }
        });
        found
    }
}
