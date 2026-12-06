//! Asynchronous scene-transition load execution: when a console tick ends its scene
//! (`scene.ending != 0`), the player already knows one tick early that the next tick will run
//! `enter_next_scene` (disc reads, archive relocation, and 0.1–2.7 s of emulated audio frames).
//! Running that tick on a persistent worker thread right after the scene-ending tick gives the
//! audio output ring an extra ~16 ms of headroom while keeping the window event loop responsive;
//! completed frames stream live to `melee_audio::Output` as `Audio::ax_frame` produces them, and
//! the result lands once `plan.start` arrives so the old scene's last frame still shows on time.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use crate::jit;

/// How often the event loop polls an in-flight scene load while keeping window events responsive.
pub const POLL: Duration = Duration::from_millis(2);

/// Persistent single-thread worker pool (on the game's 16 MiB stack) for scene-transition loads,
/// keeping per-thread simulation memos warm across loads without spawning a fresh OS thread.
pub struct Worker {
    pool: rayon::ThreadPool,
}

impl Default for Worker {
    fn default() -> Worker {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .stack_size(melee_render::predict::STACK)
            .thread_name(|_| "load".to_owned())
            .spawn_handler(crate::priority::spawn_boosted)
            // Let panics outside an inner `catch_unwind` unwind cleanly and surface through
            // `Pending::wait` rather than aborting the worker process.
            .panic_handler(|_| {})
            .build()
            .expect("the scene load worker thread");
        Worker { pool }
    }
}

impl Worker {
    /// Launches `run` on the worker thread with owned `state`, returning a handle whose result
    /// lands at or after `plan.start`. Any panic inside `run` is caught while retaining `state`
    /// so the caller can always recover its owned session and route the panic through the normal
    /// stop path.
    pub fn spawn<S, R>(
        &self,
        plan: jit::Plan,
        mut state: S,
        run: impl FnOnce(&mut S) -> R + Send + 'static,
    ) -> Pending<S, R>
    where
        S: Send + 'static,
        R: Send + 'static,
    {
        let (tx, rx) = mpsc::channel();
        let done = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&done);
        self.pool.spawn(move || {
            struct DoneGuard(Arc<AtomicBool>);
            impl Drop for DoneGuard {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::Release);
                }
            }
            let _done = DoneGuard(flag);
            let tx = tx;
            let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&mut state)))
                .map_err(|p| {
                    let msg = p
                        .downcast_ref::<&str>()
                        .map(|s| (*s).to_owned())
                        .or_else(|| p.downcast_ref::<String>().cloned())
                        .unwrap_or_else(|| "panic".to_owned());
                    (msg, crate::report::take_last())
                });
            let _ = tx.send((state, out));
        });
        Pending { plan, rx, done }
    }
}

/// Panic payload captured by [`Worker::spawn`] when `run` unwinds outside an inner catch.
pub type PanicError = (String, Option<crate::report::Stop>);

/// An in-flight scene-transition tick running on [`Worker`].
pub struct Pending<S, R> {
    plan: jit::Plan,
    rx: mpsc::Receiver<(S, Result<R, PanicError>)>,
    done: Arc<AtomicBool>,
}

impl<S, R> Pending<S, R> {
    /// When the tick was scheduled to land.
    pub fn start(&self) -> Instant {
        self.plan.start
    }

    /// Whether the worker has finished (even if `plan.start` has not arrived yet).
    pub fn is_done(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }

    /// Whether the worker has finished and `now` has reached `plan.start` (so the scene-ending
    /// tick's last frame has had its slot to draw before the load's hold takes over).
    pub fn ready_at(&self, now: Instant) -> bool {
        now >= self.plan.start && self.is_done()
    }

    /// Takes the completed state and result if [`Pending::ready_at`] is true.
    pub fn take_ready(self, now: Instant) -> Result<(jit::Plan, S, Result<R, PanicError>), Self> {
        if !self.ready_at(now) {
            return Err(self);
        }
        Ok(self.wait())
    }

    /// Takes the completed state and result as soon as [`Pending::is_done`] is true (used when
    /// Settings is paused over a finished load so the event loop never blocks waiting).
    pub fn take_done(self) -> Result<(jit::Plan, S, Result<R, PanicError>), Self> {
        if !self.is_done() {
            return Err(self);
        }
        Ok(self.wait())
    }

    /// Blocks until the worker finishes and returns `(plan, state, result)` (used when powering
    /// off, importing a save, or closing the window mid-load).
    pub fn wait(self) -> (jit::Plan, S, Result<R, PanicError>) {
        let (state, out) = self.rx.recv().expect("the scene load worker ended");
        (self.plan, state, out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_runs_early_and_lands_at_plan_start() {
        let worker = Worker::default();
        let now = Instant::now();
        let plan = jit::Plan {
            start: now + Duration::from_millis(20),
            due: now + Duration::from_millis(20),
            target: None,
            render: true,
        };
        let mut pending = worker.spawn(plan, 41u32, |s| {
            let boosted = crate::priority::active_on_current_thread();
            *s += 1;
            (*s * 2, boosted)
        });
        // Wait for the worker to finish well before `plan.start`.
        let deadline = Instant::now() + Duration::from_secs(1);
        while !pending.done.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(pending.done.load(Ordering::Acquire));
        // Still held before `plan.start` so the old scene's last frame keeps its slot.
        pending = match pending.take_ready(now) {
            Err(p) => p,
            Ok(_) => panic!("landed before plan.start"),
        };
        let (got_plan, state, res) = pending
            .take_ready(plan.start)
            .unwrap_or_else(|_| panic!("ready at plan.start"));
        let (out, boosted) = res.expect("load worker succeeded");
        assert!(boosted, "the load worker thread holds MMCSS Games priority");
        assert_eq!(got_plan, plan);
        assert_eq!((state, out), (42, 84));
    }

    #[test]
    fn worker_catches_unwind_and_preserves_state() {
        let worker = Worker::default();
        let now = Instant::now();
        let plan = jit::Plan {
            start: now,
            due: now,
            target: None,
            render: true,
        };
        let pending = worker.spawn(plan, 7u32, |s| -> u32 {
            *s = 99;
            panic!("simulated load worker unwind");
        });
        let deadline = Instant::now() + Duration::from_secs(1);
        while !pending.ready_at(Instant::now()) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            pending.ready_at(Instant::now()),
            "Pending::ready_at must turn true even when the worker closure panics"
        );
        let (_, state, res) = pending.wait();
        assert_eq!(state, 99, "owned state must be returned intact on panic");
        let (msg, _) = res.expect_err("panic must surface as Err");
        assert!(msg.contains("simulated load worker unwind"), "got: {msg}");
    }
}
