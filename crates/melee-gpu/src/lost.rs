// SPDX-License-Identifier: GPL-3.0-or-later

//! A GPU device lost: a driver reset (an NVIDIA Xid, Windows' TDR) takes the device away, and
//! everything made on it with it. wgpu then calls the device's loss callback once, from whatever
//! call found the loss, and every call after works on nothing: a resource made after the loss is
//! invalid, and using it is a validation error, which wgpu's default handler for errors nobody
//! captured makes a panic (`Queue::write_buffer` on the invalid "xfb rows", on the worker on
//! 2026-11-29); `Device::poll` panics outright on a lost device ("Parent device is lost").
//!
//! [`Watch`] notes the loss and lets those errors go once it's lost, while any other error still
//! panics as wgpu's handler does; [`poll`] polls without the panic, quietly ([`quiet`]), so the
//! threads that touch the device (the submission thread, the player's `gpu-done`, the renderer's)
//! go on or end without panicking, and the player stops cleanly when it sees [`Watch::lost`].

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

/// How long an error with the device not (yet) noted lost waits to see it lost before it's
/// taken as a bug: wgpu marks the device lost a moment before it calls the loss callback, and a
/// call on another thread can fail in between.
const GRACE: Duration = Duration::from_secs(1);

/// How long a single blocking GPU or driver call may stay stuck before the watchdog treats the
/// driver as hung. Well past Windows' 2 s TDR and wgpu's 1 s swap-chain acquire timeout.
pub const DEFAULT_HANG_TIMEOUT: Duration = Duration::from_secs(10);

/// Concurrent threads that can hold a watched GPU call at once.
const SLOTS: usize = 64;

/// A blocking GPU or driver call watched for hangs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Op {
    SurfaceAcquire = 0,
    SurfaceConfigure = 1,
    Present = 2,
    QueueSubmit = 3,
    QueueWrite = 4,
    DevicePoll = 5,
    Readback = 6,
    GpuDrop = 7,
}

impl Op {
    /// Human-readable name for logs.
    pub const fn name(self) -> &'static str {
        match self {
            Op::SurfaceAcquire => "surface acquire",
            Op::SurfaceConfigure => "surface configure",
            Op::Present => "present",
            Op::QueueSubmit => "queue submit",
            Op::QueueWrite => "queue write",
            Op::DevicePoll => "device poll",
            Op::Readback => "GPU readback",
            Op::GpuDrop => "GPU shutdown",
        }
    }

    /// Parses a short test-hook name (for `MELEE_HANG_GPU_AT`).
    pub fn parse(s: &str) -> Option<Op> {
        match s {
            "acquire" | "surface-acquire" => Some(Op::SurfaceAcquire),
            "configure" | "surface-configure" => Some(Op::SurfaceConfigure),
            "present" => Some(Op::Present),
            "submit" | "queue-submit" => Some(Op::QueueSubmit),
            "write" | "queue-write" => Some(Op::QueueWrite),
            "poll" | "device-poll" => Some(Op::DevicePoll),
            "readback" => Some(Op::Readback),
            "drop" | "gpu-drop" => Some(Op::GpuDrop),
            _ => None,
        }
    }

    fn from_u8(v: u8) -> Op {
        match v {
            0 => Op::SurfaceAcquire,
            1 => Op::SurfaceConfigure,
            2 => Op::Present,
            3 => Op::QueueSubmit,
            4 => Op::QueueWrite,
            5 => Op::DevicePoll,
            6 => Op::Readback,
            _ => Op::GpuDrop,
        }
    }
}

/// What the watchdog found when a GPU call stopped responding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hang {
    pub op: Op,
    pub waited: Duration,
}

/// Configured hang timeout from `MELEE_GPU_HANG_TIMEOUT_MS` (ms, `0` or `off` disables it),
/// defaulting to [`DEFAULT_HANG_TIMEOUT`].
pub fn hang_timeout() -> Option<Duration> {
    parse_hang_timeout(std::env::var("MELEE_GPU_HANG_TIMEOUT_MS").ok().as_deref())
}

fn parse_hang_timeout(val: Option<&str>) -> Option<Duration> {
    match val {
        None => Some(DEFAULT_HANG_TIMEOUT),
        Some("0" | "off" | "OFF") => None,
        Some(v) => v
            .parse::<u64>()
            .ok()
            .filter(|&ms| ms > 0)
            .map(Duration::from_millis)
            .or(Some(DEFAULT_HANG_TIMEOUT)),
    }
}

struct Slot {
    claimed: AtomicBool,
    /// Even when idle, odd while inside a watched GPU call. Incremented once on outermost enter
    /// (even -> odd) and once on outermost exit (odd -> even); nested guards keep the same odd
    /// value so a retry loop inside one outer guard still counts as stuck.
    state: AtomicU64,
    /// The active [`Op`] while `state` is odd.
    op: AtomicU8,
}

impl Slot {
    const fn new() -> Slot {
        Slot {
            claimed: AtomicBool::new(false),
            state: AtomicU64::new(0),
            op: AtomicU8::new(0),
        }
    }
}

/// Tracks in-flight blocking GPU calls across threads with lock-free atomic slots.
pub struct Tracker {
    slots: [Slot; SLOTS],
}

impl Default for Tracker {
    fn default() -> Tracker {
        Tracker::new()
    }
}

impl Tracker {
    pub const fn new() -> Tracker {
        Tracker {
            slots: [const { Slot::new() }; SLOTS],
        }
    }

    fn claim(&self) -> Option<usize> {
        for (i, slot) in self.slots.iter().enumerate() {
            if slot
                .claimed
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                return Some(i);
            }
        }
        None
    }

    /// Enters a watched call on this tracker (for isolated tests; production code uses
    /// [`guard`] on the process-wide tracker).
    pub fn enter(&self, op: Op) -> LocalGuard<'_> {
        let slot = self.claim();
        if let Some(i) = slot {
            self.slots[i].op.store(op as u8, Ordering::Relaxed);
            self.slots[i].state.fetch_add(1, Ordering::Release);
        }
        LocalGuard {
            tracker: self,
            slot,
        }
    }
}

/// RAII guard for [`Tracker::enter`].
pub struct LocalGuard<'a> {
    tracker: &'a Tracker,
    slot: Option<usize>,
}

impl Drop for LocalGuard<'_> {
    fn drop(&mut self) {
        if let Some(i) = self.slot {
            let s = &self.tracker.slots[i];
            s.state.fetch_add(1, Ordering::Release);
            s.claimed.store(false, Ordering::Release);
        }
    }
}

static GLOBAL: LazyLock<Arc<Tracker>> = LazyLock::new(|| Arc::new(Tracker::new()));

/// Test hook: `0` = off, `op as u8 + 1` = park forever on the next [`guard`] for `op`.
static HANG_NEXT: AtomicU8 = AtomicU8::new(0);

/// Test hook: parks the next thread that enters [`guard`] for `op` forever, simulating a wedged
/// driver call inside that operation.
pub fn hang_next(op: Op) {
    HANG_NEXT.store(op as u8 + 1, Ordering::Release);
}

struct Claim {
    slot: Option<usize>,
    depth: Cell<u32>,
}

impl Drop for Claim {
    fn drop(&mut self) {
        if let Some(i) = self.slot {
            let s = &GLOBAL.slots[i];
            if s.state.load(Ordering::Acquire) & 1 == 1 {
                s.state.fetch_add(1, Ordering::Release);
            }
            s.claimed.store(false, Ordering::Release);
        }
    }
}

thread_local! {
    static CLAIM: Claim = Claim {
        slot: GLOBAL.claim(),
        depth: Cell::new(0),
    };
}

/// RAII guard for a blocking GPU call on the current thread ([`guard`]).
///
/// `!Send` because `Drop` decrements the calling thread's TLS depth.
pub struct Guard {
    active: bool,
    _not_send: std::marker::PhantomData<*const ()>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let _ = CLAIM.try_with(|c| {
            let prev = c.depth.get();
            if prev == 0 {
                return;
            }
            let next = prev - 1;
            c.depth.set(next);
            if next == 0
                && let Some(i) = c.slot
            {
                GLOBAL.slots[i].state.fetch_add(1, Ordering::Release);
            }
        });
    }
}

/// Marks the current thread as inside blocking GPU operation `op` until the returned [`Guard`]
/// is dropped. Nested calls on the same thread keep the outermost call's generation so a retry
/// loop (such as `gpu-done` retrying timed-out polls) still trips the watchdog if it never
/// completes.
pub fn guard(op: Op) -> Guard {
    let active = CLAIM
        .try_with(|c| {
            let prev = c.depth.get();
            c.depth.set(prev + 1);
            if prev == 0
                && let Some(i) = c.slot
            {
                let s = &GLOBAL.slots[i];
                s.op.store(op as u8, Ordering::Relaxed);
                s.state.fetch_add(1, Ordering::Release);
            }
            true
        })
        .unwrap_or(false);
    let g = Guard {
        active,
        _not_send: std::marker::PhantomData,
    };
    let want = op as u8 + 1;
    if HANG_NEXT.load(Ordering::Relaxed) == want
        && HANG_NEXT
            .compare_exchange(want, 0, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
    {
        let current = std::thread::current();
        let who = current.name().unwrap_or("unnamed");
        eprintln!("the GPU hung on purpose in {} on thread {who}", op.name());
        loop {
            std::thread::park();
        }
    }
    g
}

/// Pure hang-detection state machine: counts active time on each stuck slot while capping each
/// poll step at `poll_interval` so OS sleep, hibernation, or debugger pauses advance the
/// counter by at most one tick instead of false-triggering.
struct Monitor {
    timeout: Duration,
    poll_interval: Duration,
    observed: [(u64, Duration); SLOTS],
}

impl Monitor {
    fn new(timeout: Duration) -> Monitor {
        let poll_interval =
            (timeout / 20).clamp(Duration::from_millis(10), Duration::from_millis(250));
        Monitor {
            timeout,
            poll_interval,
            observed: [(0, Duration::ZERO); SLOTS],
        }
    }

    fn step(&mut self, tracker: &Tracker, dt: Duration) -> Option<Hang> {
        let step = dt.min(self.poll_interval);
        for (i, slot) in tracker.slots.iter().enumerate() {
            let state = slot.state.load(Ordering::Acquire);
            if state & 1 == 1 {
                if self.observed[i].0 == state {
                    self.observed[i].1 += step;
                    if self.observed[i].1 >= self.timeout {
                        let op = Op::from_u8(slot.op.load(Ordering::Relaxed));
                        return Some(Hang {
                            op,
                            waited: self.observed[i].1,
                        });
                    }
                } else {
                    self.observed[i] = (state, Duration::ZERO);
                }
            } else {
                self.observed[i] = (0, Duration::ZERO);
            }
        }
        None
    }
}

/// Background thread watching [`guard`]-protected GPU calls and invoking a rescue callback if
/// any call stops responding for `timeout`. Stopped and joined cleanly on [`Drop`].
pub struct Watchdog {
    stop: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Watchdog {
    /// Starts watching the process-wide GPU call tracker.
    pub fn start(timeout: Duration, on_hang: impl FnOnce(Hang) + Send + 'static) -> Watchdog {
        Self::with_tracker(GLOBAL.clone(), timeout, on_hang)
    }

    /// Starts watching a specific [`Tracker`] (for isolated tests).
    pub fn with_tracker(
        tracker: Arc<Tracker>,
        timeout: Duration,
        on_hang: impl FnOnce(Hang) + Send + 'static,
    ) -> Watchdog {
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let stop_bg = stop.clone();
        let thread = std::thread::Builder::new()
            .name("gpu-watchdog".to_owned())
            .spawn(move || {
                let mut monitor = Monitor::new(timeout);
                let mut last = Instant::now();
                let mut stopped = stop_bg.0.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if *stopped {
                        return;
                    }
                    let (guard, _) = stop_bg
                        .1
                        .wait_timeout(stopped, monitor.poll_interval)
                        .unwrap_or_else(|e| e.into_inner());
                    stopped = guard;
                    if *stopped {
                        return;
                    }
                    let now = Instant::now();
                    let dt = now.saturating_duration_since(last);
                    last = now;
                    if let Some(hang) = monitor.step(&tracker, dt) {
                        drop(stopped);
                        on_hang(hang);
                        return;
                    }
                }
            })
            .expect("the GPU watchdog thread");
        Watchdog {
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        *self.stop.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.stop.1.notify_all();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[derive(Default)]
struct Inner {
    lost: AtomicBool,
    why: Mutex<Option<String>>,
    /// Errors let go since the loss.
    ignored: AtomicU64,
}

impl Inner {
    fn note(&self, why: String) {
        let mut w = self.why.lock().unwrap_or_else(|p| p.into_inner());
        w.get_or_insert(why);
        self.lost.store(true, Ordering::Release);
    }

    fn lost_within(&self, wait: Duration) -> bool {
        let until = Instant::now() + wait;
        loop {
            if self.lost.load(Ordering::Acquire) {
                return true;
            }
            if Instant::now() >= until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// Whether a device was lost, and why: its loss callback and its handler of uncaptured errors.
#[derive(Clone, Default)]
pub struct Watch {
    inner: Arc<Inner>,
}

impl Watch {
    /// Watches `device`, replacing its loss callback and its handler of uncaptured errors;
    /// `said` is called with the loss's line once it's lost.
    pub fn new(device: &wgpu::Device, said: impl Fn(&str) + Send + 'static) -> Watch {
        let w = Watch::default();
        let inner = w.inner.clone();
        device.set_device_lost_callback(move |reason, message| {
            let why = format!("{reason:?}: {message}");
            said(&why);
            inner.note(why);
        });
        let inner = w.inner.clone();
        device.on_uncaptured_error(Arc::new(move |error: wgpu::Error| {
            if inner.lost_within(GRACE) {
                inner.ignored.fetch_add(1, Ordering::Relaxed);
                return;
            }
            // As wgpu's own handler.
            panic!("wgpu error: {error}\n");
        }));
        w
    }

    /// Whether the device is lost.
    pub fn lost(&self) -> bool {
        self.inner.lost.load(Ordering::Acquire)
    }

    /// Why it was lost, as wgpu said.
    pub fn why(&self) -> Option<String> {
        self.inner
            .why
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// The errors let go since the loss.
    pub fn ignored(&self) -> u64 {
        self.inner.ignored.load(Ordering::Relaxed)
    }

    /// Loses `device` on purpose (`Device::destroy`), for tests: noted lost first, as a driver
    /// reset is (wgpu calls the loss callback of a destroyed device only once it's idle).
    pub fn lose(&self, device: &wgpu::Device) {
        self.inner.note("Destroyed: lost on purpose".to_owned());
        device.destroy();
    }

    /// Runs `f` while suppressing the panic hook if the device is lost (or becomes lost within
    /// `GRACE`, matching [`Watch::new`]'s uncaptured-error handler). Returns `Some(v)` on success,
    /// `None` when `self.lost()` is already true or `f` panicked due to device loss (such as
    /// `egui-wgpu`'s `write_buffer_with` staging-buffer `.expect`), and flushes any stashed panic
    /// details before re-unwinding a panic unrelated to device loss.
    pub fn try_or_lost<T>(&self, f: impl FnOnce() -> T) -> Option<T> {
        if self.lost() {
            return None;
        }
        let before = QUIET.with(|q| q.replace(true));
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        QUIET.with(|q| q.set(before));
        match r {
            Ok(v) => {
                clear_quiet_panic();
                Some(v)
            }
            Err(payload) => {
                if self.inner.lost_within(GRACE) {
                    clear_quiet_panic();
                    self.inner.ignored.fetch_add(1, Ordering::Relaxed);
                    None
                } else {
                    flush_quiet_panic();
                    std::panic::resume_unwind(payload);
                }
            }
        }
    }
}

type QuietPanicFn = fn();

static RETHROW_HOOK: Mutex<(Option<QuietPanicFn>, Option<QuietPanicFn>)> = Mutex::new((None, None));

/// Registers callbacks invoked by [`Watch::try_or_lost`] to flush a suppressed panic before
/// re-unwinding (on non-device-loss panics) or discard it (on device loss / success).
pub fn set_quiet_panic_hooks(flush: QuietPanicFn, clear: QuietPanicFn) {
    let mut g = RETHROW_HOOK.lock().unwrap_or_else(|p| p.into_inner());
    *g = (Some(flush), Some(clear));
}

fn flush_quiet_panic() {
    if let Some(f) = RETHROW_HOOK.lock().unwrap_or_else(|p| p.into_inner()).0 {
        f();
    }
}

fn clear_quiet_panic() {
    if let Some(f) = RETHROW_HOOK.lock().unwrap_or_else(|p| p.into_inner()).1 {
        f();
    }
}

thread_local! {
    /// A [`poll`] or [`Watch::try_or_lost`] runs on this thread.
    static QUIET: Cell<bool> = const { Cell::new(false) };
}

/// Whether a panic now is [`poll`]'s, which a panic hook leaves unsaid: wgpu's on a lost device.
pub fn quiet() -> bool {
    QUIET.with(Cell::get)
}

/// Why [`poll`] failed.
#[derive(Debug)]
pub enum Failed {
    /// wgpu's own failure: a timeout, or an index not yet submitted.
    Poll(wgpu::PollError),
    /// The device is lost (wgpu panicked: its `Device::poll` takes any other failure as fatal).
    Lost,
}

/// `device.poll(how)`, or [`Failed::Lost`] where wgpu panics on a lost device, the panic quiet.
pub fn poll(device: &wgpu::Device, how: wgpu::PollType) -> Result<wgpu::PollStatus, Failed> {
    let _g = guard(Op::DevicePoll);
    match quietly(|| device.poll(how)) {
        Some(r) => r.map_err(Failed::Poll),
        None => Err(Failed::Lost),
    }
}

/// `f`, or None where it panicked, the panic quiet ([`quiet`]).
fn quietly<T>(f: impl FnOnce() -> T) -> Option<T> {
    let before = QUIET.with(|q| q.replace(true));
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    QUIET.with(|q| q.set(before));
    r.ok()
}

/// Waits for everything submitted on `device`: false when it's lost (the readbacks' wait, which
/// then reads zeros).
pub fn wait(device: &wgpu::Device) -> bool {
    let _g = guard(Op::Readback);
    poll(device, wgpu::PollType::wait_indefinitely()).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn op_names_and_parsing_round_trip() {
        let cases = [
            ("acquire", Op::SurfaceAcquire, "surface acquire"),
            ("configure", Op::SurfaceConfigure, "surface configure"),
            ("present", Op::Present, "present"),
            ("submit", Op::QueueSubmit, "queue submit"),
            ("write", Op::QueueWrite, "queue write"),
            ("poll", Op::DevicePoll, "device poll"),
            ("readback", Op::Readback, "GPU readback"),
            ("drop", Op::GpuDrop, "GPU shutdown"),
        ];
        for (key, op, name) in cases {
            assert_eq!(Op::parse(key), Some(op), "{key}");
            assert_eq!(op.name(), name, "{key}");
            assert_eq!(Op::from_u8(op as u8), op, "{key}");
        }
        assert_eq!(Op::parse("unknown"), None);
    }

    #[test]
    fn hang_timeout_parses_env_override() {
        assert_eq!(parse_hang_timeout(None), Some(DEFAULT_HANG_TIMEOUT));
        assert_eq!(parse_hang_timeout(Some("0")), None);
        assert_eq!(parse_hang_timeout(Some("off")), None);
        assert_eq!(
            parse_hang_timeout(Some("1500")),
            Some(Duration::from_millis(1500))
        );
        assert_eq!(parse_hang_timeout(Some("bad")), Some(DEFAULT_HANG_TIMEOUT));
    }

    #[test]
    fn watchdog_fires_on_stuck_guard() {
        let tracker = Arc::new(Tracker::new());
        let (tx, rx) = mpsc::channel();
        let _dog = Watchdog::with_tracker(tracker.clone(), Duration::from_millis(150), move |h| {
            let _ = tx.send(h);
        });
        let _stuck = tracker.enter(Op::Present);
        let hang = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("watchdog did not fire on stuck guard");
        assert_eq!(hang.op, Op::Present);
        assert!(hang.waited >= Duration::from_millis(150));
    }

    #[test]
    fn watchdog_ignores_progressing_guards() {
        let tracker = Arc::new(Tracker::new());
        let fired = Arc::new(AtomicBool::new(false));
        let f = fired.clone();
        let _dog = Watchdog::with_tracker(tracker.clone(), Duration::from_millis(150), move |_| {
            f.store(true, Ordering::Release);
        });
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(450) {
            let _g = tracker.enter(Op::QueueSubmit);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            !fired.load(Ordering::Acquire),
            "watchdog false-triggered on progressing GPU calls"
        );
    }

    #[test]
    fn watchdog_ignores_idle_and_unguarded_work() {
        let tracker = Arc::new(Tracker::new());
        let fired = Arc::new(AtomicBool::new(false));
        let f = fired.clone();
        let _dog = Watchdog::with_tracker(tracker, Duration::from_millis(120), move |_| {
            f.store(true, Ordering::Release);
        });
        // Simulates paused game / settings panel open / slow shader compilation outside guards.
        std::thread::sleep(Duration::from_millis(360));
        assert!(
            !fired.load(Ordering::Acquire),
            "watchdog false-triggered while idle or compiling"
        );
    }

    #[test]
    fn watchdog_ignores_wall_clock_jump_from_sleep_or_debugger() {
        let tracker = Tracker::new();
        let mut monitor = Monitor::new(Duration::from_secs(10));
        let g = tracker.enter(Op::Present);
        assert_eq!(monitor.step(&tracker, Duration::from_millis(250)), None);
        // Simulate a 1-hour OS suspend or debugger breakpoint during a single present call.
        assert_eq!(monitor.step(&tracker, Duration::from_secs(3600)), None);
        // Call finishes immediately after wake; next tick resets the counter.
        drop(g);
        assert_eq!(monitor.step(&tracker, Duration::from_millis(250)), None);
        // A genuinely stuck call over 41 normal ticks (10.25 s) fires.
        let _stuck = tracker.enter(Op::QueueSubmit);
        let mut fired = None;
        for _ in 0..45 {
            if let Some(h) = monitor.step(&tracker, Duration::from_millis(250)) {
                fired = Some(h);
                break;
            }
        }
        let h = fired.expect("stuck call did not fire");
        assert_eq!(h.op, Op::QueueSubmit);
        assert!(h.waited >= Duration::from_secs(10));
    }

    #[test]
    fn nested_global_guards_keep_outer_generation_stable() {
        let outer = guard(Op::DevicePoll);
        let slot = CLAIM.with(|c| c.slot.expect("claimed slot"));
        let before = GLOBAL.slots[slot].state.load(Ordering::Acquire);
        assert_eq!(before & 1, 1, "outer guard must mark slot active");
        for _ in 0..5 {
            let inner = guard(Op::DevicePoll);
            assert_eq!(
                GLOBAL.slots[slot].state.load(Ordering::Acquire),
                before,
                "nested guard must not reset outer stuck generation"
            );
            drop(inner);
            assert_eq!(GLOBAL.slots[slot].state.load(Ordering::Acquire), before);
        }
        drop(outer);
        let after = GLOBAL.slots[slot].state.load(Ordering::Acquire);
        assert_eq!(after & 1, 0, "dropping outer guard must mark slot idle");
        assert_eq!(after, before + 1);
    }

    #[test]
    fn watchdog_stops_cleanly_on_drop() {
        let tracker = Arc::new(Tracker::new());
        let dog = Watchdog::with_tracker(tracker, Duration::from_secs(60), |_| {});
        let start = Instant::now();
        drop(dog);
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "watchdog drop took too long"
        );
    }

    /// A panic in [`quietly`] comes back as None, said to be quiet while it unwinds, and the
    /// thread isn't quiet after.
    #[test]
    fn a_quiet_panic_comes_back_as_none() {
        let seen = Arc::new(AtomicBool::new(false));
        let s = seen.clone();
        let r: Option<()> = quietly(move || {
            s.store(quiet(), Ordering::Relaxed);
            panic!("Error in Device::poll: Validation Error")
        });
        assert!(r.is_none());
        assert!(seen.load(Ordering::Relaxed), "not quiet inside");
        assert!(!quiet(), "still quiet after");
        assert_eq!(quietly(|| 3), Some(3));
    }

    /// A device lost on purpose while the renderer's submission thread writes and submits on
    /// it: a buffer made after the loss is invalid and writing it is a validation error (the
    /// worker's "xfb rows"), which the watch lets go, so the thread goes on (draining it would
    /// panic were it gone); polling doesn't panic, a readback reads zeros, and the loss is
    /// noted with why. Skips without a GPU.
    #[test]
    fn a_lost_device_panics_no_thread() {
        let Some((device, queue)) = crate::testing::device_to_lose() else {
            return;
        };
        let watch = Watch::new(&device, |_| {});
        let mut ordered = crate::submit::Ordered::new(queue.clone());
        ordered.start();
        let buffer = |label| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: 256,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let before = buffer("before");
        ordered.write_buffer(&before, 0, &[1; 256]);
        ordered.submit(device.create_command_encoder(&Default::default()));
        ordered.drain();
        assert!(!watch.lost());
        watch.lose(&device);
        for _ in 0..3 {
            let rows = buffer("xfb rows");
            ordered.write_buffer(&rows, 0, &[2; 256]);
            ordered.write_buffer(&before, 0, &[3; 256]);
            ordered.submit(device.create_command_encoder(&Default::default()));
            ordered.drain();
        }
        assert!(poll(&device, wgpu::PollType::wait_indefinitely()).is_ok());
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width: 4,
                height: 4,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        assert_eq!(
            crate::post::read_rgba8(&device, &queue, &texture),
            vec![0; 64]
        );
        drop(ordered);
        assert!(watch.lost());
        assert!(watch.ignored() > 0, "no error let go");
        assert_eq!(watch.why().as_deref(), Some("Destroyed: lost on purpose"));
    }

    #[test]
    fn guard_is_not_send() {
        // Compile-time proof that `Guard` is `!Send` (its Drop mutates TLS on the owning thread):
        // if `Guard` implemented `Send`, the inherent/trait ambiguity below would fail to compile.
        trait NotSendFallback {
            const IS_SEND: bool = false;
        }
        impl<T> NotSendFallback for T {}
        struct Check<T>(std::marker::PhantomData<T>);
        impl<T: Send> Check<T> {
            const IS_SEND: bool = true;
        }
        const {
            assert!(Check::<u32>::IS_SEND);
            assert!(!Check::<Guard>::IS_SEND);
        }
    }

    #[test]
    fn try_or_lost_skips_when_lost_catches_racing_loss_and_rethrows_healthy_panics() {
        // Healthy watch: returns value directly.
        let healthy = Watch::default();
        assert_eq!(healthy.try_or_lost(|| 42), Some(42));
        assert_eq!(healthy.ignored(), 0);

        // Already lost: skips closure completely and returns None.
        let lost = Watch::default();
        lost.inner.note("Device is lost".to_owned());
        let ran = AtomicBool::new(false);
        assert_eq!(
            lost.try_or_lost(|| {
                ran.store(true, Ordering::Relaxed);
                1
            }),
            None
        );
        assert!(!ran.load(Ordering::Relaxed));

        // Racing loss: closure panics (like egui-wgpu's write_buffer_with expect) right before the
        // device-lost callback marks the watch lost within GRACE -> suppressed and counted.
        let racing = Watch::default();
        let notify = racing.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            notify.inner.note("Unknown: Device is lost".to_owned());
        });
        let res: Option<()> = racing.try_or_lost(|| {
            panic!("Failed to create staging buffer for index data");
        });
        t.join().unwrap();
        assert_eq!(res, None);
        assert_eq!(racing.ignored(), 1);

        // Healthy watch panic: never swallowed; resumes unwinding.
        let healthy2 = Watch::default();
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            healthy2.try_or_lost(|| panic!("unrelated bug"));
        }));
        assert!(caught.is_err());
        assert_eq!(healthy2.ignored(), 0);
    }
}
