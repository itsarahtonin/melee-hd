//! What the just-in-time tick needs from the OS: precise waits and the display's refresh
//! times. The scheduler ([`crate::jit`]) is portable; this is the per-OS layer under it.
//!
//! **Waiting.** The event loop sleeps until shortly before a tick or frame is due (winit's
//! wait, which wakes for window events too; on Windows it's a high-resolution waitable timer),
//! then [`sleep_until`] waits out the rest: on Windows a high-resolution waitable timer of its
//! own (`CreateWaitableTimerExW` with `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`) for all but the
//! last [`SPIN`], elsewhere the standard library's sleep (`nanosleep` on Linux and macOS), and a
//! spin for the last [`SPIN`]. [`Guard`] learns how late the event loop's wake-ups come, so the
//! precise wait starts before the worst of them.
//!
//! **Refresh times.** On Windows a per-monitor [`VblankClock`] runs a `THREAD_PRIORITY_TIME_CRITICAL`
//! thread calling `IDXGIOutput::WaitForVBlank()` on the window's current `HMONITOR` (for both
//! Vulkan and DX12, on primary and secondary monitors alike), smoothing the observed vblank
//! period and scanout phase into a lock-free snapshot. If `WaitForVBlank()` is unavailable or
//! stalls (RDP, headless, display sleep), [`refresh_grid_checked`] falls back to the desktop
//! compositor's timing (`DwmGetCompositionTimingInfo`) on the primary monitor when its period
//! matches the window's monitor's refresh rate. Elsewhere the window's presentation feedback
//! gives them ([`crate::feedback`]: Wayland's presentation-time protocol, macOS's
//! `CADisplayLink`); where nothing does (X11), the scheduler runs ticks at their own cadence.

#[cfg(any(windows, test))]
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicIsize, AtomicU64, AtomicUsize, Ordering};
#[cfg(any(windows, test))]
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::jit::Grid;

/// The last part of a precise wait, spun rather than slept: timers can wake this much late.
pub const SPIN: Duration = Duration::from_micros(300);

/// Waits for `d` using the platform's high-resolution timer.
pub(crate) fn sleep(d: Duration) {
    os::sleep(d);
}

/// Waits until `deadline`, precisely: a timer for most of it and a spin for the end.
pub fn sleep_until(deadline: Instant) {
    let now = Instant::now();
    if deadline > now + SPIN {
        os::sleep(deadline - SPIN - now);
    }
    while Instant::now() < deadline {
        std::hint::spin_loop();
    }
}

/// How long before a deadline the event loop's wait should end so the precise wait can take
/// over: a little more than its wake-ups' recent 99th percentile lateness.
#[derive(Debug)]
pub struct Guard {
    late: std::collections::VecDeque<Duration>,
    cached: Duration,
}

/// The guard's least and most.
const GUARD_MIN: Duration = Duration::from_micros(500);
const GUARD_MAX: Duration = Duration::from_millis(4);
/// Wake-ups kept for the percentile.
const GUARD_WINDOW: usize = 240;

impl Default for Guard {
    fn default() -> Guard {
        Guard {
            late: std::collections::VecDeque::with_capacity(GUARD_WINDOW),
            cached: Duration::from_millis(2),
        }
    }
}

impl Guard {
    /// The event loop woke at `woke`, having asked for `asked`.
    pub fn woke(&mut self, asked: Instant, woke: Instant) {
        if self.late.len() == GUARD_WINDOW {
            self.late.pop_front();
        }
        self.late.push_back(woke.saturating_duration_since(asked));
        let n = self.late.len();
        if n < 20 {
            self.cached = Duration::from_millis(2);
            return;
        }
        let mut buf = [Duration::ZERO; GUARD_WINDOW];
        for (dst, &src) in buf.iter_mut().zip(&self.late) {
            *dst = src;
        }
        let idx = ((n as f64 * 0.99).ceil() as usize).clamp(1, n) - 1;
        let (_, &mut p99, _) = buf[..n].select_nth_unstable(idx);
        self.cached = (p99 + Duration::from_micros(250)).clamp(GUARD_MIN, GUARD_MAX);
    }

    /// How long before a deadline to wake.
    pub fn get(&self) -> Duration {
        self.cached
    }
}

/// The display's refreshes, where the window's per-monitor clock (Windows DXGI `WaitForVBlank`,
/// Wayland `wp_presentation`, macOS `CADisplayLink`) or the OS compositor fallback (Windows DWM)
/// says when they come and the period matches `expected` (the window's monitor's refresh period)
/// within 1%.
#[cfg(test)]
pub fn refresh_grid(expected: Option<Duration>, window: Option<Grid>) -> Option<Grid> {
    refresh_grid_checked(expected, window, true).0
}

/// [`refresh_grid`], plus the raw mismatched period when both per-window and OS candidates
/// disagreed with `expected` by more than 1% (used to detect runtime display refresh-rate
/// switches without letting a wrong-monitor compositor grid mask a valid per-window grid).
/// Per-window timing (`window`, e.g. Windows per-monitor [`VblankClock`], Wayland
/// `wp_presentation`, or macOS `CADisplayLink`) takes priority; when it is absent or disagrees
/// with `expected` and `use_os` is `true` (e.g. primary monitor on Windows), falls back to the
/// OS-wide compositor grid (`DwmGetCompositionTimingInfo`).
pub fn refresh_grid_checked(
    expected: Option<Duration>,
    window: Option<Grid>,
    use_os: bool,
) -> (Option<Grid>, Option<Duration>) {
    if let Some(g) = window.and_then(|g| of_monitor(g, expected)) {
        return (Some(g), None);
    }
    let os_grid = use_os.then(os::refresh_grid).flatten();
    if let Some(g) = os_grid.and_then(|g| of_monitor(g, expected)) {
        return (Some(g), None);
    }
    (None, window.or(os_grid).map(|g| g.period))
}

/// `g`, if its period matches `expected` within 1%.
fn of_monitor(g: Grid, expected: Option<Duration>) -> Option<Grid> {
    let ok = expected.is_none_or(|e| {
        let r = g.period.as_secs_f64() / e.as_secs_f64();
        (0.99..=1.01).contains(&r)
    });
    ok.then_some(g)
}

/// Minimum and maximum plausible display refresh periods (1000 Hz .. 20 Hz).
#[cfg(any(windows, test))]
const VBLANK_MIN_PERIOD_NS: f64 = 1_000_000.0;
#[cfg(any(windows, test))]
const VBLANK_MAX_PERIOD_NS: f64 = 50_000_000.0;
/// Maximum gap between vblank samples before assuming sleep/wake or a stall and re-locking.
#[cfg(any(windows, test))]
const VBLANK_MAX_GAP_NS: f64 = 250_000_000.0;
/// Relative tolerance for treating an interval or phase error as matching the locked refresh rate,
/// floored at [`VBLANK_MIN_TOL_NS`] for high-refresh displays where OS wake-up jitter (tens of
/// microseconds) exceeds 2% of a 240-360 Hz period, and capped at [`VBLANK_MAX_TOL_FRAC`].
#[cfg(any(windows, test))]
const VBLANK_TOLERANCE: f64 = 0.02;
#[cfg(any(windows, test))]
const VBLANK_MIN_TOL_NS: f64 = 250_000.0;
#[cfg(any(windows, test))]
const VBLANK_MAX_TOL_FRAC: f64 = 0.10;
/// Consecutive consistent intervals needed to establish lock (4 samples = 3 intervals).
#[cfg(any(windows, test))]
const VBLANK_LOCK_INTERVALS: usize = 3;
/// Consecutive divergent samples before breaking lock and re-locking (survives a single wake-up
/// spike or skipped vblank while catching real refresh-rate switches in ~3 refreshes).
#[cfg(any(windows, test))]
const VBLANK_DIVERGE_LIMIT: u32 = 3;
/// Period EMA smoothing factor once locked (unbiased over raw inter-vblank deltas).
#[cfg(any(windows, test))]
const VBLANK_PERIOD_ALPHA: f64 = 0.04;
/// Phase pull factor when a wake-up arrives earlier than predicted: hardware vblank cannot fire
/// early, so an early wake proves our predicted phase was late.
#[cfg(any(windows, test))]
const VBLANK_PHASE_EARLY_GAIN: f64 = 0.5;
/// Phase pull factor when a wake-up arrives later than predicted: small so OS preemption spikes
/// barely perturb phase while crystal frequency drift stays bounded to microseconds.
#[cfg(any(windows, test))]
const VBLANK_PHASE_LATE_GAIN: f64 = 0.05;
/// Consecutive too-fast `WaitForVBlank()` returns before backing off (guards against broken
/// virtual/RDP drivers that return `S_OK` immediately without waiting).
#[cfg(any(windows, test))]
const VBLANK_TOO_FAST_LIMIT: u32 = 3;
/// Default bounded wait when joining the background vblank thread on shutdown.
#[cfg(windows)]
const VBLANK_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(250);
/// Minimum age before a published vblank snapshot is treated as stalled and ignored (triggering
/// DWM fallback on primary monitors).
#[cfg(any(windows, test))]
const VBLANK_STALE_MIN: Duration = Duration::from_millis(250);
/// Maximum staleness cutoff regardless of refresh rate.
#[cfg(any(windows, test))]
const VBLANK_STALE_MAX: Duration = Duration::from_secs(1);

/// Result of feeding one `(qpc, Instant)` vblank observation into [`VblankTracker`].
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VblankStep {
    /// Sample accepted; `Some` once locked on a stable refresh cadence, `None` while warming up.
    Sample(Option<VblankEstimate>),
    /// Sample arrived faster than [`VBLANK_MIN_PERIOD_NS`]; caller should back off if repeated.
    TooFast,
}

/// A smoothed vblank period and scanout phase anchored to the latest `(qpc, Instant)` observation.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VblankEstimate {
    pub phase: Instant,
    pub period: Duration,
    pub last_sample: Instant,
    pub last_qpc: i64,
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug)]
struct LockedVblank {
    /// Reference QPC tick for `phase_rel` (rebased periodically to preserve full `f64` precision).
    anchor_qpc: i64,
    /// Smoothed latest vblank edge in QPC ticks relative to `anchor_qpc`.
    phase_rel: f64,
    /// Smoothed refresh period in QPC ticks.
    period_ticks: f64,
}

/// Deterministic estimator turning raw `(qpc, Instant)` `WaitForVBlank()` wake-ups into a
/// smoothed [`VblankEstimate`].
///
/// Wake-up jitter on Windows is one-sided (the thread can wake late, never before the hardware
/// vblank interrupt). The tracker uses an unbiased EMA on raw inter-vblank deltas for the period
/// and an asymmetric phase pull (fast toward earlier wakes, slow toward later wakes) so phase
/// hugs the true scanout edge while ignoring OS preemption spikes and adapting rapidly to
/// refresh-rate changes or sleep/wake gaps.
#[cfg(any(windows, test))]
#[derive(Debug)]
pub(crate) struct VblankTracker {
    freq: i64,
    prev_qpc: Option<i64>,
    recent: [Option<(i64, Instant)>; VBLANK_LOCK_INTERVALS + 1],
    recent_len: usize,
    locked: Option<LockedVblank>,
    divergent_streak: u32,
}

#[cfg(any(windows, test))]
impl VblankTracker {
    pub fn new(freq: i64) -> Self {
        Self {
            freq,
            prev_qpc: None,
            recent: [None; VBLANK_LOCK_INTERVALS + 1],
            recent_len: 0,
            locked: None,
            divergent_streak: 0,
        }
    }

    pub fn reset(&mut self) {
        self.prev_qpc = None;
        self.recent = [None; VBLANK_LOCK_INTERVALS + 1];
        self.recent_len = 0;
        self.locked = None;
        self.divergent_streak = 0;
    }

    fn record_recent(&mut self, qpc: i64, at: Instant) {
        if self.recent_len < self.recent.len() {
            self.recent[self.recent_len] = Some((qpc, at));
            self.recent_len += 1;
        } else {
            self.recent.rotate_left(1);
            self.recent[self.recent.len() - 1] = Some((qpc, at));
        }
    }

    fn ticks_to_ns(&self, ticks: f64) -> f64 {
        ticks * 1e9 / self.freq as f64
    }

    fn tol_ticks(&self, period_ticks: f64) -> f64 {
        let floor_ticks = VBLANK_MIN_TOL_NS * self.freq as f64 / 1e9;
        (period_ticks * VBLANK_TOLERANCE)
            .max(floor_ticks)
            .min(period_ticks * VBLANK_MAX_TOL_FRAC)
    }

    fn estimate(&self, lock: LockedVblank, qpc: i64, at: Instant) -> Option<VblankEstimate> {
        let period_ns = self.ticks_to_ns(lock.period_ticks);
        if !period_ns.is_finite()
            || !(VBLANK_MIN_PERIOD_NS..=VBLANK_MAX_PERIOD_NS).contains(&period_ns)
        {
            return None;
        }
        let rel_qpc = (qpc - lock.anchor_qpc) as f64;
        let delta_ns = self.ticks_to_ns(rel_qpc - lock.phase_rel);
        if !delta_ns.is_finite() || delta_ns.abs() > VBLANK_MAX_GAP_NS {
            return None;
        }
        let phase = if delta_ns >= 0.0 {
            at.checked_sub(Duration::from_nanos(delta_ns.round() as u64))
                .unwrap_or(at)
        } else {
            at + Duration::from_nanos((-delta_ns).round() as u64)
        };
        Some(VblankEstimate {
            phase,
            period: Duration::from_nanos(period_ns.round() as u64),
            last_sample: at,
            last_qpc: qpc,
        })
    }

    fn try_lock_from_recent(&mut self, qpc: i64, at: Instant) -> Option<VblankEstimate> {
        if self.recent_len < self.recent.len() {
            return None;
        }
        let mut samples = [0i64; VBLANK_LOCK_INTERVALS + 1];
        for (dst, slot) in samples.iter_mut().zip(self.recent) {
            *dst = slot?.0;
        }
        let mut deltas = [0.0f64; VBLANK_LOCK_INTERVALS];
        for i in 0..VBLANK_LOCK_INTERVALS {
            let dt = samples[i + 1].saturating_sub(samples[i]);
            if dt <= 0 {
                return None;
            }
            let dt_f = dt as f64;
            let dt_ns = self.ticks_to_ns(dt_f);
            if !(VBLANK_MIN_PERIOD_NS..=VBLANK_MAX_PERIOD_NS).contains(&dt_ns) {
                return None;
            }
            deltas[i] = dt_f;
        }
        let mut sorted = deltas;
        sorted.sort_by(f64::total_cmp);
        let median = sorted[VBLANK_LOCK_INTERVALS / 2];
        let tol = self.tol_ticks(median);
        if deltas.iter().any(|&d| (d - median).abs() > tol) {
            return None;
        }
        let period_ticks = deltas.iter().sum::<f64>() / VBLANK_LOCK_INTERVALS as f64;
        // Project every warm-up wake-up to the latest vblank and pick the earliest (minimum),
        // since OS wake-up jitter is one-sided positive.
        let mut min_phase_rel = 0.0f64;
        for (i, &s) in samples.iter().enumerate() {
            let steps_to_latest = (VBLANK_LOCK_INTERVALS - i) as f64;
            let projected_rel = (s - qpc) as f64 + steps_to_latest * period_ticks;
            if projected_rel < min_phase_rel {
                min_phase_rel = projected_rel;
            }
        }
        // Guard against any slight period overestimate pulling the initial phase implausibly early.
        let min_bound = -self.tol_ticks(period_ticks);
        let lock = LockedVblank {
            anchor_qpc: qpc,
            phase_rel: min_phase_rel.max(min_bound),
            period_ticks,
        };
        self.locked = Some(lock);
        self.divergent_streak = 0;
        self.estimate(lock, qpc, at)
    }

    pub fn push(&mut self, qpc: i64, at: Instant) -> VblankStep {
        if self.freq <= 0 {
            return VblankStep::Sample(None);
        }
        let dt_ticks = if let Some(prev) = self.prev_qpc {
            let dt = qpc.saturating_sub(prev);
            if dt <= 0 {
                self.reset();
                self.prev_qpc = Some(qpc);
                self.record_recent(qpc, at);
                return VblankStep::Sample(None);
            }
            let dt_ns = self.ticks_to_ns(dt as f64);
            if dt_ns < VBLANK_MIN_PERIOD_NS {
                self.prev_qpc = Some(qpc);
                return VblankStep::TooFast;
            }
            if dt_ns > VBLANK_MAX_GAP_NS {
                self.reset();
                self.prev_qpc = Some(qpc);
                self.record_recent(qpc, at);
                return VblankStep::Sample(None);
            }
            Some(dt)
        } else {
            None
        };

        self.prev_qpc = Some(qpc);
        self.record_recent(qpc, at);

        let Some(mut lock) = self.locked else {
            return VblankStep::Sample(self.try_lock_from_recent(qpc, at));
        };

        // Rebase anchor every 60 seconds so relative QPC offsets keep full `f64` precision even
        // after months of system uptime.
        let since_anchor = qpc.saturating_sub(lock.anchor_qpc);
        if since_anchor > self.freq.saturating_mul(60) {
            lock.anchor_qpc = qpc;
            lock.phase_rel -= since_anchor as f64;
        }

        let rel_qpc = (qpc - lock.anchor_qpc) as f64;
        let steps_f = (rel_qpc - lock.phase_rel) / lock.period_ticks;
        let n = steps_f.round() as i64;
        let tol_ticks = self.tol_ticks(lock.period_ticks);

        if n == 1 {
            let expected = lock.phase_rel + lock.period_ticks;
            let err = rel_qpc - expected;
            if err.abs() <= tol_ticks {
                self.divergent_streak = 0;
                if let Some(dt) = dt_ticks {
                    let dt_f = dt as f64;
                    if (dt_f - lock.period_ticks).abs() <= tol_ticks {
                        lock.period_ticks += VBLANK_PERIOD_ALPHA * (dt_f - lock.period_ticks);
                    }
                }
                let gain = if err < 0.0 {
                    VBLANK_PHASE_EARLY_GAIN
                } else {
                    VBLANK_PHASE_LATE_GAIN
                };
                lock.phase_rel = expected + err * gain;
                self.locked = Some(lock);
                return VblankStep::Sample(self.estimate(lock, qpc, at));
            }
            self.divergent_streak += 1;
            if self.divergent_streak >= VBLANK_DIVERGE_LIMIT {
                self.locked = None;
                self.divergent_streak = 0;
                return VblankStep::Sample(self.try_lock_from_recent(qpc, at));
            }
            // Hold the predicted grid across a single >2% wake-up spike instead of shifting phase.
            lock.phase_rel = expected;
            self.locked = Some(lock);
            return VblankStep::Sample(self.estimate(lock, qpc, at));
        }

        self.divergent_streak += 1;
        if self.divergent_streak >= VBLANK_DIVERGE_LIMIT {
            self.locked = None;
            self.divergent_streak = 0;
            return VblankStep::Sample(self.try_lock_from_recent(qpc, at));
        }
        if (2..=4).contains(&n) {
            // Preserve phase across a transient skipped vblank while waiting to see if the next
            // sample returns to the locked rate or confirms a refresh-rate halving.
            lock.phase_rel += (n as f64) * lock.period_ticks;
            self.locked = Some(lock);
        }
        VblankStep::Sample(self.estimate(lock, qpc, at))
    }
}

#[cfg(any(windows, test))]
fn offset_instant(base: Instant, nanos: i64) -> Option<Instant> {
    if nanos >= 0 {
        base.checked_add(Duration::from_nanos(nanos as u64))
    } else {
        base.checked_sub(Duration::from_nanos(nanos.unsigned_abs()))
    }
}

/// Maximum number of detached wedged DXGI vblank workers allowed in flight before new clocks
/// refuse to spawn additional `TIME_CRITICAL` threads and fall back cleanly to timer pacing.
#[cfg(any(windows, test))]
const MAX_WEDGED_VBLANK_WORKERS: usize = 1;

#[cfg(windows)]
fn global_wedged_workers() -> Arc<AtomicUsize> {
    static WEDGED: std::sync::OnceLock<Arc<AtomicUsize>> = std::sync::OnceLock::new();
    Arc::clone(WEDGED.get_or_init(|| Arc::new(AtomicUsize::new(0))))
}

/// Synchronized exit/detach handshake between [`VblankClockInner::stop`] and [`vblank_worker`].
#[cfg(any(windows, test))]
struct WorkerExitState {
    finished: bool,
    detached: bool,
}

/// Lock-free seqlock + control state shared between [`VblankClock`] and its background worker.
#[cfg(any(windows, test))]
struct VblankShared {
    epoch: Instant,
    /// Seqlock sequence counter: even = consistent snapshot, odd = write in progress.
    seq: AtomicU64,
    /// `target_gen` that the published snapshot belongs to.
    snap_gen: AtomicU64,
    /// Smoothed vblank phase in signed nanoseconds relative to `epoch`.
    phase_ns: AtomicI64,
    /// Smoothed vblank period in nanoseconds (`0` when unlocked or unavailable).
    period_ns: AtomicU64,
    /// Timestamp of the latest actual `WaitForVBlank()` return in signed nanoseconds from `epoch`.
    last_sample_ns: AtomicI64,
    /// Exact raw QPC counter value captured beside `last_sample_ns`.
    last_qpc: AtomicI64,
    /// Current target monitor (`HMONITOR` as `isize`, `0` if none).
    target_monitor: AtomicIsize,
    /// Bumped on every monitor change or explicit reset so readers immediately ignore stale
    /// snapshots from a previous monitor/mode and the worker re-binds promptly.
    target_gen: AtomicU64,
    /// Signals the worker to exit.
    stop: AtomicBool,
    /// Wakes the worker immediately out of error/no-output backoff on monitor change or shutdown.
    ctrl_lock: Mutex<()>,
    ctrl_cv: Condvar,
    /// Signaled by the worker right before exiting so shutdown can join cleanly with a bound
    /// and coordinate detached wedged-worker accounting without races.
    done_lock: Mutex<WorkerExitState>,
    done_cv: Condvar,
    /// Shared count of currently detached wedged workers (decremented once a wedged worker
    /// unblocks and releases its DXGI COM objects).
    wedged_workers: Arc<AtomicUsize>,
}

#[cfg(any(windows, test))]
impl VblankShared {
    fn new(initial_monitor: isize, wedged_workers: Arc<AtomicUsize>) -> Self {
        Self {
            epoch: Instant::now(),
            seq: AtomicU64::new(0),
            snap_gen: AtomicU64::new(0),
            phase_ns: AtomicI64::new(0),
            period_ns: AtomicU64::new(0),
            last_sample_ns: AtomicI64::new(0),
            last_qpc: AtomicI64::new(0),
            target_monitor: AtomicIsize::new(initial_monitor),
            target_gen: AtomicU64::new(1),
            stop: AtomicBool::new(false),
            ctrl_lock: Mutex::new(()),
            ctrl_cv: Condvar::new(),
            done_lock: Mutex::new(WorkerExitState {
                finished: false,
                detached: false,
            }),
            done_cv: Condvar::new(),
            wedged_workers,
        }
    }

    /// Publishes a new vblank snapshot.
    ///
    /// Single-writer seqlock protocol: ONLY the background [`vblank_worker`] thread may call this.
    /// Stopping/resetting threads invalidate readers via `stop` and `target_gen` without ever
    /// writing to `seq` or the snapshot fields.
    fn publish(&self, generation: u64, est: Option<VblankEstimate>) {
        let s = self.seq.load(Ordering::Relaxed);
        self.seq.store(s.wrapping_add(1), Ordering::Relaxed);
        std::sync::atomic::fence(Ordering::Release);

        self.snap_gen.store(generation, Ordering::Relaxed);
        match est {
            Some(e) => {
                let phase_ns = crate::jit::nanos_between(self.epoch, e.phase)
                    .clamp(i64::MIN as i128, i64::MAX as i128)
                    as i64;
                let last_ns = crate::jit::nanos_between(self.epoch, e.last_sample)
                    .clamp(i64::MIN as i128, i64::MAX as i128) as i64;
                let period_ns = e.period.as_nanos().min(u64::MAX as u128) as u64;
                self.phase_ns.store(phase_ns, Ordering::Relaxed);
                self.period_ns.store(period_ns, Ordering::Relaxed);
                self.last_sample_ns.store(last_ns, Ordering::Relaxed);
                self.last_qpc.store(e.last_qpc, Ordering::Relaxed);
            }
            None => {
                self.period_ns.store(0, Ordering::Relaxed);
            }
        }

        self.seq.store(s.wrapping_add(2), Ordering::Release);
    }

    fn read_grid(&self, now: Instant) -> Option<Grid> {
        if self.stop.load(Ordering::Acquire) {
            return None;
        }
        let want_gen = self.target_gen.load(Ordering::Acquire);
        for _ in 0..8 {
            let s1 = self.seq.load(Ordering::Acquire);
            if s1 & 1 != 0 {
                std::hint::spin_loop();
                continue;
            }
            let snap_gen = self.snap_gen.load(Ordering::Relaxed);
            let period_ns = self.period_ns.load(Ordering::Relaxed);
            let phase_ns = self.phase_ns.load(Ordering::Relaxed);
            let last_sample_ns = self.last_sample_ns.load(Ordering::Relaxed);
            std::sync::atomic::fence(Ordering::Acquire);
            let s2 = self.seq.load(Ordering::Relaxed);
            if s1 != s2 {
                std::hint::spin_loop();
                continue;
            }
            if self.stop.load(Ordering::Acquire) || snap_gen != want_gen || period_ns == 0 {
                return None;
            }
            let period = Duration::from_nanos(period_ns);
            let last_sample = offset_instant(self.epoch, last_sample_ns)?;
            let stale_limit = VBLANK_STALE_MIN
                .max(period.saturating_mul(6))
                .min(VBLANK_STALE_MAX);
            if now.saturating_duration_since(last_sample) > stale_limit {
                return None;
            }
            let phase = offset_instant(self.epoch, phase_ns)?;
            return Some(Grid { phase, period });
        }
        None
    }

    fn wait_backoff(&self, dur: Duration, seen_gen: u64) {
        let deadline = Instant::now() + dur;
        let mut guard = self.ctrl_lock.lock().unwrap_or_else(|e| e.into_inner());
        while !self.stop.load(Ordering::Acquire)
            && self.target_gen.load(Ordering::Acquire) == seen_gen
        {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let (g, res) = self
                .ctrl_cv
                .wait_timeout(guard, left)
                .unwrap_or_else(|e| e.into_inner());
            guard = g;
            if res.timed_out() {
                break;
            }
        }
    }

    fn notify_ctrl(&self) {
        let _guard = self.ctrl_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.ctrl_cv.notify_all();
    }
}

/// Platform/mock source of per-monitor vblank wake-ups consumed by [`vblank_worker`].
#[cfg(any(windows, test))]
trait VblankSource: Send + 'static {
    /// Called once on the worker thread before entering the wait loop.
    fn on_thread_start(&self) {}
    /// Resolves the output for `monitor` (refreshing topology when `force_refresh` is true).
    fn bind(&mut self, monitor: isize, force_refresh: bool) -> bool;
    /// Releases the currently bound output.
    fn unbind(&mut self);
    /// Whether the underlying display topology/factory is still current.
    fn is_current(&self) -> bool;
    /// Blocks until the next vblank on the bound output and returns `(qpc, Instant)`.
    fn wait_vblank(&mut self) -> Result<(i64, Instant), ()>;
    /// QPC ticks per second.
    fn qpc_freq(&self) -> i64;
}

#[cfg(any(windows, test))]
struct WorkerExitGuard {
    shared: Arc<VblankShared>,
}

#[cfg(any(windows, test))]
impl Drop for WorkerExitGuard {
    fn drop(&mut self) {
        let mut state = self
            .shared
            .done_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        state.finished = true;
        if state.detached {
            self.shared.wedged_workers.fetch_sub(1, Ordering::AcqRel);
        }
        self.shared.done_cv.notify_all();
    }
}

#[cfg(any(windows, test))]
fn vblank_worker<S: VblankSource>(shared: Arc<VblankShared>, source: S, min_backoff: Duration) {
    // Declared before `source` so `source` (and any DXGI COM objects it owns) drops first on
    // normal exit or unwind, before signaling completion and decrementing `wedged_workers`.
    let _exit_guard = WorkerExitGuard {
        shared: Arc::clone(&shared),
    };
    let mut source = source;
    source.on_thread_start();

    let freq = source.qpc_freq();
    let mut tracker = VblankTracker::new(freq);
    let mut bound_gen = u64::MAX;
    let mut bound_monitor = 0isize;
    let mut bound = false;
    let mut force_factory_refresh = false;
    let mut backoff = min_backoff;
    let mut too_fast_streak = 0u32;
    let mut vblanks_since_current_check = 0u32;

    while !shared.stop.load(Ordering::Acquire) {
        let target_gen = shared.target_gen.load(Ordering::Acquire);
        let target_monitor = shared.target_monitor.load(Ordering::Acquire);

        if !bound || bound_gen != target_gen || bound_monitor != target_monitor {
            let target_changed = bound_gen != target_gen || bound_monitor != target_monitor;
            let force_refresh = force_factory_refresh || target_changed || !source.is_current();
            if target_changed {
                backoff = min_backoff;
            }
            source.unbind();
            tracker.reset();
            shared.publish(target_gen, None);
            too_fast_streak = 0;
            vblanks_since_current_check = 0;
            bound_gen = target_gen;
            bound_monitor = target_monitor;
            bound = target_monitor != 0 && source.bind(target_monitor, force_refresh);
            if !bound {
                force_factory_refresh = true;
                shared.wait_backoff(backoff, target_gen);
                backoff = (backoff * 2).min(Duration::from_secs(1));
                continue;
            }
            force_factory_refresh = false;
        }

        match source.wait_vblank() {
            Ok((qpc, at)) => {
                if shared.stop.load(Ordering::Acquire) {
                    break;
                }
                if shared.target_gen.load(Ordering::Acquire) != bound_gen {
                    continue;
                }
                match tracker.push(qpc, at) {
                    VblankStep::Sample(est) => {
                        too_fast_streak = 0;
                        if est.is_some() {
                            backoff = min_backoff;
                        }
                        shared.publish(bound_gen, est);
                    }
                    VblankStep::TooFast => {
                        too_fast_streak += 1;
                        if too_fast_streak >= VBLANK_TOO_FAST_LIMIT {
                            // Virtual/broken output returning immediately without waiting: drop
                            // the output and back off so we never spin at TIME_CRITICAL priority.
                            source.unbind();
                            bound = false;
                            force_factory_refresh = true;
                            tracker.reset();
                            shared.publish(bound_gen, None);
                            let wait = backoff.max(min_backoff.saturating_mul(2));
                            shared.wait_backoff(wait, bound_gen);
                            backoff = (wait * 2).min(Duration::from_secs(1));
                            continue;
                        }
                    }
                }
                vblanks_since_current_check += 1;
                if vblanks_since_current_check >= 60 {
                    vblanks_since_current_check = 0;
                    if !source.is_current() {
                        source.unbind();
                        bound = false;
                        force_factory_refresh = true;
                    }
                }
            }
            Err(()) => {
                source.unbind();
                bound = false;
                force_factory_refresh = true;
                tracker.reset();
                shared.publish(bound_gen, None);
                if shared.stop.load(Ordering::Acquire) {
                    break;
                }
                shared.wait_backoff(backoff, bound_gen);
                backoff = (backoff * 2).min(Duration::from_secs(1));
            }
        }
    }

    source.unbind();
}

/// Inner thread handle shared by Windows [`VblankClock`] and cross-platform unit tests.
#[cfg(any(windows, test))]
struct VblankClockInner {
    shared: Arc<VblankShared>,
    thread: Option<std::thread::JoinHandle<()>>,
    shutdown_timeout: Duration,
    #[cfg(test)]
    detached_on_stop: bool,
}

#[cfg(any(windows, test))]
impl VblankClockInner {
    #[cfg(test)]
    fn start<S: VblankSource>(
        initial_monitor: isize,
        source: S,
        min_backoff: Duration,
        shutdown_timeout: Duration,
    ) -> Self {
        Self::start_with_wedged(
            initial_monitor,
            source,
            min_backoff,
            shutdown_timeout,
            Arc::new(AtomicUsize::new(0)),
        )
    }

    fn start_with_wedged<S: VblankSource>(
        initial_monitor: isize,
        source: S,
        min_backoff: Duration,
        shutdown_timeout: Duration,
        wedged_workers: Arc<AtomicUsize>,
    ) -> Self {
        let shared = Arc::new(VblankShared::new(
            initial_monitor,
            Arc::clone(&wedged_workers),
        ));
        // If a previous worker wedged inside DXGI `WaitForVBlank()` and has not yet returned,
        // avoid piling up additional `TIME_CRITICAL` threads/COM objects and fall back cleanly
        // to timer pacing (`grid_at` stays `None`).
        if wedged_workers.load(Ordering::Acquire) >= MAX_WEDGED_VBLANK_WORKERS {
            return Self {
                shared,
                thread: None,
                shutdown_timeout,
                #[cfg(test)]
                detached_on_stop: false,
            };
        }
        let worker_shared = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("vblank clock".into())
            .spawn(move || vblank_worker(worker_shared, source, min_backoff))
            .ok();
        Self {
            shared,
            thread,
            shutdown_timeout,
            #[cfg(test)]
            detached_on_stop: false,
        }
    }

    fn set_monitor(&self, monitor: isize) {
        if self.shared.target_monitor.load(Ordering::Acquire) == monitor {
            return;
        }
        self.shared.target_monitor.store(monitor, Ordering::Release);
        self.shared.target_gen.fetch_add(1, Ordering::AcqRel);
        self.shared.notify_ctrl();
    }

    fn reset(&self) {
        self.shared.target_gen.fetch_add(1, Ordering::AcqRel);
        self.shared.notify_ctrl();
    }

    fn grid_at(&self, now: Instant) -> Option<Grid> {
        self.shared.read_grid(now)
    }

    fn stop(&mut self) {
        // Invalidate readers immediately via atomic `stop` and `target_gen` without writing to
        // the seqlock snapshot (strictly single-writer: owned exclusively by `vblank_worker`).
        // Win32 `IDXGIOutput::WaitForVBlank()` has no OS cancellation primitive, so we wait up to
        // `shutdown_timeout` and detach (capped by `MAX_WEDGED_VBLANK_WORKERS`) with timer-pacing
        // fallback if a driver call is wedged.
        self.shared.stop.store(true, Ordering::Release);
        self.shared.target_gen.fetch_add(1, Ordering::AcqRel);
        self.shared.notify_ctrl();
        let Some(handle) = self.thread.take() else {
            return;
        };

        let deadline = Instant::now() + self.shutdown_timeout;
        let mut state = self
            .shared
            .done_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        while !state.finished {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let (g, res) = self
                .shared
                .done_cv
                .wait_timeout(state, left)
                .unwrap_or_else(|e| e.into_inner());
            state = g;
            if res.timed_out() {
                break;
            }
        }
        let finished = state.finished;
        if !finished {
            // Mark detached while still holding `done_lock` so `WorkerExitGuard::drop` is
            // guaranteed to see `detached == true` and decrement `wedged_workers` if the driver
            // call later unblocks.
            state.detached = true;
            self.shared.wedged_workers.fetch_add(1, Ordering::AcqRel);
            #[cfg(test)]
            {
                self.detached_on_stop = true;
            }
            #[cfg(not(test))]
            eprintln!(
                "timing: DXGI vblank worker timed out on stop; detaching and falling back to timer pacing"
            );
        }
        drop(state);
        if finished {
            let _ = handle.join();
        }
    }
}

#[cfg(any(windows, test))]
impl Drop for VblankClockInner {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Per-monitor hardware vblank clock: on Windows, tracks the window's current `HMONITOR` via a
/// dedicated `THREAD_PRIORITY_TIME_CRITICAL` thread calling `IDXGIOutput::WaitForVBlank()` and
/// publishes its smoothed [`Grid`] lock-free for both Vulkan and DX12; a no-op elsewhere.
pub struct VblankClock {
    #[cfg(windows)]
    inner: VblankClockInner,
}

impl VblankClock {
    /// Starts tracking vblanks for `window`'s current monitor.
    pub fn new(window: &winit::window::Window) -> VblankClock {
        #[cfg(windows)]
        {
            let monitor = os::window_monitor(window).unwrap_or(0);
            VblankClock {
                inner: VblankClockInner::start_with_wedged(
                    monitor,
                    os::DxgiVblankSource::new(),
                    Duration::from_millis(50),
                    VBLANK_SHUTDOWN_TIMEOUT,
                    global_wedged_workers(),
                ),
            }
        }
        #[cfg(not(windows))]
        {
            let _ = window;
            VblankClock {}
        }
    }

    /// Updates the tracked monitor from `window` (no-op if the window is still on the same
    /// monitor).
    pub fn sync_monitor(&self, window: &winit::window::Window) {
        #[cfg(windows)]
        self.inner
            .set_monitor(os::window_monitor(window).unwrap_or(0));
        #[cfg(not(windows))]
        let _ = window;
    }

    /// Clears the published vblank phase/period after a monitor or display-mode change so the
    /// worker re-checks DXGI topology and re-locks cleanly.
    pub fn reset(&self) {
        #[cfg(windows)]
        self.inner.reset();
    }

    /// The latest fresh per-monitor refresh grid, or `None` while warming up, unavailable
    /// (RDP/headless), or stalled.
    pub fn grid(&self) -> Option<Grid> {
        #[cfg(windows)]
        {
            self.inner.grid_at(Instant::now())
        }
        #[cfg(not(windows))]
        {
            None
        }
    }

    /// Signals the background vblank thread to stop and joins it with a bounded timeout.
    pub fn stop(&mut self) {
        #[cfg(windows)]
        self.inner.stop();
    }
}

#[cfg(windows)]
mod os {
    use std::cell::OnceCell;
    use std::time::{Duration, Instant};

    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1, IDXGIOutput};
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND};
    use windows_sys::Win32::Graphics::Dwm::{DWM_TIMING_INFO, DwmGetCompositionTimingInfo};
    use windows_sys::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
    use windows_sys::Win32::System::Performance::{
        QueryPerformanceCounter, QueryPerformanceFrequency,
    };
    use windows_sys::Win32::System::Threading::{
        CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, GetCurrentThread, INFINITE,
        SetThreadPriority, SetWaitableTimer, THREAD_PRIORITY_TIME_CRITICAL, TIMER_ALL_ACCESS,
        WaitForSingleObject,
    };
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    use super::VblankSource;
    use crate::jit::Grid;

    /// A thread's high-resolution waitable timer.
    struct Timer(HANDLE);

    impl Drop for Timer {
        fn drop(&mut self) {
            // SAFETY: the handle is the timer this thread made and nothing else closes it.
            unsafe { CloseHandle(self.0) };
        }
    }

    thread_local! {
        static TIMER: OnceCell<Option<Timer>> = const { OnceCell::new() };
    }

    pub fn sleep(d: Duration) {
        let slept = TIMER.with(|t| {
            let timer = t.get_or_init(|| {
                // SAFETY: no attributes or name; the handle is checked.
                let h = unsafe {
                    CreateWaitableTimerExW(
                        std::ptr::null(),
                        std::ptr::null(),
                        CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                        TIMER_ALL_ACCESS,
                    )
                };
                (!h.is_null()).then_some(Timer(h))
            });
            let Some(timer) = timer else { return false };
            // Relative due times are negative, in 100 ns units.
            let due = -((d.as_nanos() / 100).max(1) as i64);
            // SAFETY: a valid timer handle and due time, no completion routine.
            unsafe {
                SetWaitableTimer(timer.0, &due, 0, None, std::ptr::null(), 0) != 0
                    && WaitForSingleObject(timer.0, INFINITE) == 0
            }
        });
        if !slept {
            std::thread::sleep(d);
        }
    }

    /// Returns the window's current `HMONITOR` as an opaque `isize`.
    pub fn window_monitor(window: &winit::window::Window) -> Option<isize> {
        let RawWindowHandle::Win32(h) = window.window_handle().ok()?.as_raw() else {
            return None;
        };
        let hwnd = h.hwnd.get() as HWND;
        // SAFETY: `hwnd` is the live winit window handle; `MonitorFromWindow` returns the nearest
        // monitor handle or null on failure.
        let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        (!hmon.is_null()).then_some(hmon as isize)
    }

    /// DXGI `IDXGIOutput::WaitForVBlank()` source owned exclusively by the vblank worker thread.
    pub(super) struct DxgiVblankSource {
        factory: Option<IDXGIFactory1>,
        output: Option<IDXGIOutput>,
        freq: i64,
    }

    impl DxgiVblankSource {
        pub fn new() -> Self {
            let mut freq = 0i64;
            // SAFETY: `freq` is a plain output integer.
            unsafe { QueryPerformanceFrequency(&mut freq) };
            Self {
                factory: None,
                output: None,
                freq,
            }
        }

        fn ensure_factory(&mut self, force_refresh: bool) -> Option<&IDXGIFactory1> {
            let stale = force_refresh
                || self
                    .factory
                    .as_ref()
                    // SAFETY: querying whether our thread-owned factory still reflects current
                    // display topology.
                    .is_none_or(|f| !unsafe { f.IsCurrent() }.as_bool());
            if stale {
                self.output = None;
                // SAFETY: creating a fresh DXGI 1.1 factory on this worker thread.
                self.factory = unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }.ok();
            }
            self.factory.as_ref()
        }
    }

    impl VblankSource for DxgiVblankSource {
        fn on_thread_start(&self) {
            // SAFETY: `GetCurrentThread()` returns the pseudo-handle for this worker thread.
            unsafe {
                SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
            }
        }

        fn bind(&mut self, monitor: isize, force_refresh: bool) -> bool {
            self.output = None;
            let Some(factory) = self.ensure_factory(force_refresh) else {
                return false;
            };
            let mut adapter_idx = 0u32;
            loop {
                // SAFETY: enumerating DXGI adapters on our valid factory until
                // `DXGI_ERROR_NOT_FOUND`.
                let Ok(adapter) = (unsafe { factory.EnumAdapters1(adapter_idx) }) else {
                    break;
                };
                adapter_idx += 1;
                let mut output_idx = 0u32;
                loop {
                    // SAFETY: enumerating DXGI outputs on the adapter until
                    // `DXGI_ERROR_NOT_FOUND`.
                    let Ok(output) = (unsafe { adapter.EnumOutputs(output_idx) }) else {
                        break;
                    };
                    output_idx += 1;
                    // SAFETY: querying output descriptor on a valid `IDXGIOutput`.
                    if let Ok(desc) = unsafe { output.GetDesc() }
                        && desc.AttachedToDesktop.as_bool()
                        && desc.Monitor.0 as isize == monitor
                    {
                        self.output = Some(output);
                        return true;
                    }
                }
            }
            false
        }

        fn unbind(&mut self) {
            self.output = None;
        }

        fn is_current(&self) -> bool {
            self.factory
                .as_ref()
                // SAFETY: querying `IsCurrent` on our thread-owned factory.
                .is_some_and(|f| unsafe { f.IsCurrent() }.as_bool())
        }

        fn wait_vblank(&mut self) -> Result<(i64, Instant), ()> {
            let output = self.output.as_ref().ok_or(())?;
            // SAFETY: valid `IDXGIOutput` owned exclusively by this worker thread.
            unsafe { output.WaitForVBlank() }.map_err(|_| ())?;
            let mut qpc = 0i64;
            // SAFETY: plain output counter captured immediately on `WaitForVBlank()` return.
            unsafe { QueryPerformanceCounter(&mut qpc) };
            let at = Instant::now();
            Ok((qpc, at))
        }

        fn qpc_freq(&self) -> i64 {
            self.freq
        }
    }

    pub fn refresh_grid() -> Option<Grid> {
        let mut info = DWM_TIMING_INFO {
            cbSize: size_of::<DWM_TIMING_INFO>() as u32,
            ..Default::default()
        };
        let (mut freq, mut qpc) = (0i64, 0i64);
        // SAFETY: the struct is sized as the call wants; the counters are plain outputs.
        let (hr, now) = unsafe {
            let hr = DwmGetCompositionTimingInfo(std::ptr::null_mut(), &mut info);
            let now = Instant::now();
            QueryPerformanceCounter(&mut qpc);
            QueryPerformanceFrequency(&mut freq);
            (hr, now)
        };
        // The struct is packed: copy the fields out.
        let (period, vblank) = (info.qpcRefreshPeriod, info.qpcVBlank);
        if hr < 0 || freq <= 0 || period == 0 || vblank == 0 {
            return None;
        }
        let ticks = |n: u64| Duration::from_secs_f64(n as f64 / freq as f64);
        let qpc = qpc as u64;
        // A recent refresh, or the next one: one further than a second either way means the
        // clock is stale.
        let phase = if vblank <= qpc {
            now.checked_sub(ticks(qpc - vblank))?
        } else {
            now + ticks(vblank - qpc)
        };
        if phase.max(now) - phase.min(now) > Duration::from_secs(1) {
            return None;
        }
        Some(Grid {
            phase,
            period: ticks(period),
        })
    }
}

#[cfg(not(windows))]
mod os {
    use std::time::Duration;

    use crate::jit::Grid;

    pub fn sleep(d: Duration) {
        std::thread::sleep(d);
    }

    pub fn refresh_grid() -> Option<Grid> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "measures wall-clock waits: run on a quiet machine, with the benchmarks"]
    fn precise_waits_end_at_their_deadline() {
        for us in [0u64, 200, 1500, 4000] {
            // The spin ends it within microseconds; a busy machine can preempt the spin, so
            // only a gross overshoot on every one of three tries fails.
            let late = (0..3)
                .map(|_| {
                    let deadline = Instant::now() + Duration::from_micros(us);
                    sleep_until(deadline);
                    Instant::now().saturating_duration_since(deadline)
                })
                .min()
                .unwrap();
            assert!(late < Duration::from_millis(5), "{us} us: {late:?} late");
        }
    }

    #[test]
    fn the_guard_follows_the_wake_ups() {
        let mut g = Guard::default();
        assert_eq!(g.get(), Duration::from_millis(2));
        let t = Instant::now();
        for i in 0..200u64 {
            g.woke(t, t + Duration::from_micros(100 + (i % 10) * 50));
        }
        // The 99th percentile is 550 us, plus 250.
        assert_eq!(g.get(), Duration::from_micros(800));
        for _ in 0..240 {
            g.woke(t, t);
        }
        assert_eq!(g.get(), GUARD_MIN);
    }

    #[test]
    fn the_guard_matches_sorted_p99_across_window_sizes() {
        let mut g = Guard::default();
        let mut reference = std::collections::VecDeque::new();
        let t = Instant::now();
        for i in 0..320u64 {
            let d = Duration::from_micros(((i * 73) % 5000) + 100);
            g.woke(t, t + d);
            if reference.len() == GUARD_WINDOW {
                reference.pop_front();
            }
            reference.push_back(d);
            let want = if reference.len() < 20 {
                Duration::from_millis(2)
            } else {
                let mut v: Vec<Duration> = reference.iter().copied().collect();
                v.sort();
                let idx = ((v.len() as f64 * 0.99).ceil() as usize).clamp(1, v.len()) - 1;
                (v[idx] + Duration::from_micros(250)).clamp(GUARD_MIN, GUARD_MAX)
            };
            assert_eq!(g.get(), want, "step {i}");
        }
    }

    #[test]
    fn a_refresh_grid_matches_the_monitor_or_is_left_out() {
        // Whatever the system says, a grid whose period is far from the monitor's isn't used.
        assert_eq!(refresh_grid(Some(Duration::from_secs(1)), None), None);
        let before = Instant::now();
        if let Some(g) = refresh_grid(None, None) {
            assert!(g.period > Duration::from_millis(2) && g.period < Duration::from_millis(50));
            // A recent refresh or the next one, within a second of the call.
            let second = Duration::from_secs(1);
            assert!(g.phase + second >= before && g.phase <= Instant::now() + second);
        }
        // Per-window grids take priority over OS fallback when matching `expected`, on both
        // primary (`use_os = true`) and secondary (`use_os = false`) monitors.
        let window = Grid {
            phase: before,
            period: Duration::from_secs_f64(1.0 / 59.95),
        };
        let sixty = Some(Duration::from_secs_f64(1.0 / 60.0));
        assert_eq!(of_monitor(window, sixty), Some(window));
        assert_eq!(of_monitor(window, Some(Duration::from_millis(7))), None);
        assert_eq!(refresh_grid(sixty, Some(window)), Some(window));
        // When the window grid matches `expected`, it must not be masked by a wrong-monitor OS
        // grid; when neither matches, `refresh_grid_checked` reports the mismatched period.
        let one_forty_four = Duration::from_secs_f64(1.0 / 144.0);
        let win_144 = Grid {
            phase: before,
            period: one_forty_four,
        };
        let (matched, mismatch) = refresh_grid_checked(Some(one_forty_four), Some(win_144), true);
        assert_eq!(matched, Some(win_144));
        assert_eq!(mismatch, None);
        let (none, mismatch) =
            refresh_grid_checked(Some(Duration::from_secs(1)), Some(win_144), true);
        assert_eq!(none, None);
        assert_eq!(mismatch, Some(one_forty_four));
        // With `use_os = false` (secondary monitor on Windows), the OS grid is skipped so the
        // window grid is returned directly and `None` window yields `(None, None)`.
        assert_eq!(
            refresh_grid_checked(Some(one_forty_four), Some(win_144), false),
            (Some(win_144), None)
        );
        assert_eq!(refresh_grid_checked(sixty, None, false), (None, None));
        // When `window` is `None` (e.g. `WaitForVBlank` unavailable or stalled), `use_os = true`
        // falls back cleanly to the OS compositor grid when available.
        let os_grid = os::refresh_grid();
        let (fallback, mismatch) = refresh_grid_checked(None, None, true);
        assert_eq!(mismatch, None);
        assert_eq!(fallback.map(|g| g.period), os_grid.map(|g| g.period));
    }

    /// Feeds a synthetic stream at `hz` with deterministic one-sided wake-up jitter and checks
    /// that [`VblankTracker`] locks quickly with accurate period and minimum-jitter scanout phase.
    #[test]
    fn vblank_tracker_locks_period_and_minimum_phase_under_jitter() {
        const FREQ: i64 = 10_000_000; // 10 MHz QPC
        let base_instant = Instant::now();
        for hz in [59.94_f64, 60.0, 120.0, 144.0, 240.0, 360.0] {
            let period_s = 1.0 / hz;
            let period_ns = period_s * 1e9;
            let mut tracker = VblankTracker::new(FREQ);
            let mut last_est = None;
            for i in 0..120u64 {
                let true_ns = i as f64 * period_ns;
                // One-sided wake-up jitter between 10 us and 120 us (zero early wakes).
                let jitter_us = 10 + ((i * 37) % 111);
                let sample_ns = true_ns + jitter_us as f64 * 1_000.0;
                let qpc = (sample_ns * FREQ as f64 / 1e9).round() as i64;
                let at = base_instant + Duration::from_nanos(sample_ns.round() as u64);
                match tracker.push(qpc, at) {
                    VblankStep::Sample(est) => {
                        if i < VBLANK_LOCK_INTERVALS as u64 {
                            assert!(est.is_none(), "{hz} Hz locked too early at {i}");
                        } else {
                            let e = est.unwrap_or_else(|| panic!("{hz} Hz unlocked at {i}"));
                            last_est = Some((i, e));
                        }
                    }
                    VblankStep::TooFast => panic!("{hz} Hz flagged TooFast at {i}"),
                }
            }
            let (last_i, est) = last_est.expect("locked estimate");
            let period_err_us = (est.period.as_secs_f64() - period_s).abs() * 1e6;
            assert!(
                period_err_us < 15.0,
                "{hz} Hz period error {period_err_us:.2} us too large"
            );
            // Phase should hug the bottom of the one-sided jitter distribution (near true vblank +
            // minimum 10 us wake floor), well below the mean wake-up offset (~65 us).
            let true_latest =
                base_instant + Duration::from_nanos((last_i as f64 * period_ns).round() as u64);
            let phase_offset_us =
                crate::jit::nanos_between(true_latest, est.phase) as f64 / 1_000.0;
            assert!(
                (-25.0..=50.0).contains(&phase_offset_us),
                "{hz} Hz phase offset {phase_offset_us:.1} us out of expected range"
            );
        }
    }

    #[test]
    fn vblank_tracker_survives_single_spike_and_skipped_vblank() {
        const FREQ: i64 = 10_000_000;
        let t0 = Instant::now();
        let period_ns = 1e9 / 144.0;
        let mut tracker = VblankTracker::new(FREQ);

        let push = |tracker: &mut VblankTracker, ns: f64| -> Option<VblankEstimate> {
            let qpc = (ns * FREQ as f64 / 1e9).round() as i64;
            let at = t0 + Duration::from_nanos(ns.round() as u64);
            match tracker.push(qpc, at) {
                VblankStep::Sample(e) => e,
                VblankStep::TooFast => panic!("unexpected TooFast"),
            }
        };

        for i in 0..20u64 {
            let e = push(&mut tracker, i as f64 * period_ns);
            if i >= VBLANK_LOCK_INTERVALS as u64 {
                assert!(e.is_some());
            }
        }
        // Single 1.5 ms OS preemption spike at frame 20 (>20% of 144 Hz period): must keep lock
        // and hold predicted phase without shifting by 1.5 ms.
        let spiked = push(&mut tracker, 20.0 * period_ns + 1_500_000.0).expect("stays locked");
        let true_20 = t0 + Duration::from_nanos((20.0 * period_ns).round() as u64);
        assert!(
            crate::jit::nanos_between(true_20, spiked.phase).abs() < 50_000,
            "single spike shifted phase"
        );
        // Frame 21 wakes back on time: must stay locked and recover immediately.
        let recovered = push(&mut tracker, 21.0 * period_ns).expect("stays locked");
        assert!((recovered.period.as_secs_f64() - 1.0 / 144.0).abs() < 1e-5);

        // Skip frame 22 completely (2x period gap): must stay locked on the 144 Hz grid.
        let after_skip = push(&mut tracker, 23.0 * period_ns).expect("stays locked across skip");
        assert!((after_skip.period.as_secs_f64() - 1.0 / 144.0).abs() < 1e-5);
        let back = push(&mut tracker, 24.0 * period_ns).expect("stays locked after skip");
        let true_24 = t0 + Duration::from_nanos((24.0 * period_ns).round() as u64);
        assert!(crate::jit::nanos_between(true_24, back.phase).abs() < 50_000);
    }

    #[test]
    fn vblank_tracker_relocks_on_refresh_rate_changes() {
        const FREQ: i64 = 10_000_000;
        let t0 = Instant::now();
        for (from_hz, to_hz) in [
            (60.0_f64, 144.0_f64),
            (144.0, 60.0),
            (120.0, 60.0),
            (60.0, 50.0),
        ] {
            let mut tracker = VblankTracker::new(FREQ);
            let mut now_ns = 0.0f64;
            let p1 = 1e9 / from_hz;
            let p2 = 1e9 / to_hz;

            for _ in 0..16 {
                now_ns += p1;
                let qpc = (now_ns * FREQ as f64 / 1e9).round() as i64;
                let at = t0 + Duration::from_nanos(now_ns.round() as u64);
                let _ = tracker.push(qpc, at);
            }
            // Switch refresh rate and feed 10 frames at the new rate.
            let mut latest = None;
            for _ in 0..10 {
                now_ns += p2;
                let qpc = (now_ns * FREQ as f64 / 1e9).round() as i64;
                let at = t0 + Duration::from_nanos(now_ns.round() as u64);
                if let VblankStep::Sample(e) = tracker.push(qpc, at) {
                    latest = e;
                }
            }
            let est = latest.unwrap_or_else(|| panic!("{from_hz} -> {to_hz} failed to re-lock"));
            let err_pct = (est.period.as_secs_f64() * to_hz - 1.0).abs();
            assert!(
                err_pct < 0.005,
                "{from_hz} -> {to_hz}: locked period {:?} off by {:.3}%",
                est.period,
                err_pct * 100.0
            );
        }
    }

    #[test]
    fn vblank_tracker_resets_on_sleep_wake_gap_and_rejects_vrr_jitter() {
        const FREQ: i64 = 10_000_000;
        let t0 = Instant::now();
        let p = 1e9 / 60.0;
        let mut tracker = VblankTracker::new(FREQ);
        let mut now_ns = 0.0;

        for _ in 0..10 {
            now_ns += p;
            let qpc = (now_ns * FREQ as f64 / 1e9).round() as i64;
            let _ = tracker.push(qpc, t0 + Duration::from_nanos(now_ns.round() as u64));
        }
        // Sleep/wake 2-second gap: must drop lock immediately, then re-lock after 3 fresh intervals.
        now_ns += 2_000_000_000.0;
        let qpc = (now_ns * FREQ as f64 / 1e9).round() as i64;
        assert_eq!(
            tracker.push(qpc, t0 + Duration::from_nanos(now_ns.round() as u64)),
            VblankStep::Sample(None)
        );
        for step in 0..3 {
            now_ns += p;
            let qpc = (now_ns * FREQ as f64 / 1e9).round() as i64;
            let res = tracker.push(qpc, t0 + Duration::from_nanos(now_ns.round() as u64));
            if step < 2 {
                assert_eq!(res, VblankStep::Sample(None));
            } else {
                assert!(matches!(res, VblankStep::Sample(Some(_))));
            }
        }

        // Erratic VRR-like intervals (alternating 7 ms, 13 ms, 10 ms, 16 ms): must stay unlocked.
        let mut vrr = VblankTracker::new(FREQ);
        let mut t_ns = 0.0;
        for &ms in &[7.0, 13.0, 10.0, 16.0, 8.0, 15.0, 9.5, 14.5, 7.5, 12.0] {
            t_ns += ms * 1_000_000.0;
            let qpc = (t_ns * FREQ as f64 / 1e9).round() as i64;
            let res = vrr.push(qpc, t0 + Duration::from_nanos(t_ns.round() as u64));
            assert_eq!(res, VblankStep::Sample(None));
        }
    }

    #[test]
    fn vblank_tracker_flags_too_fast_returns_and_rebases_large_qpc() {
        const FREQ: i64 = 10_000_000;
        let t0 = Instant::now();
        let mut tracker = VblankTracker::new(FREQ);
        assert_eq!(tracker.push(1_000_000, t0), VblankStep::Sample(None));
        // 50 us later (< 1 ms minimum period): flagged as TooFast.
        assert_eq!(
            tracker.push(1_000_500, t0 + Duration::from_micros(50)),
            VblankStep::TooFast
        );

        // Start at a huge QPC (~30 days uptime at 10 MHz) and run past a 60-second rebase.
        let mut high = VblankTracker::new(FREQ);
        let base_qpc: i64 = 26_000_000_000_000;
        let period_ticks = FREQ / 100; // exact 100 Hz = 10 ms = 100_000 ticks
        let mut last = None;
        // 65 seconds worth of 100 Hz ticks triggers anchor rebasing at 60 s.
        for i in 0..6500i64 {
            let qpc = base_qpc + i * period_ticks;
            let at = t0 + Duration::from_millis((i * 10) as u64);
            if let VblankStep::Sample(e) = high.push(qpc, at) {
                last = e;
            }
        }
        let est = last.expect("locked across rebase");
        assert_eq!(est.period, Duration::from_millis(10));
        assert_eq!(est.last_qpc, base_qpc + 6499 * period_ticks);
        assert_eq!(est.phase, t0 + Duration::from_millis(64_990));
    }

    /// Deterministic mock [`VblankSource`] for testing [`VblankClockInner`] lifecycle, monitor
    /// switches, errors/no-output fallback, too-fast guards, stalls, and clean shutdown.
    struct MockSource {
        state: Arc<Mutex<MockState>>,
        bound_monitor: Option<isize>,
        qpc: i64,
    }

    struct MockState {
        /// Map monitor ID -> refresh period (in QPC ticks at 10 MHz); absent = no output.
        monitors: std::collections::HashMap<isize, i64>,
        /// Next error count to inject from `wait_vblank()`.
        fail_next: usize,
        /// If true, `wait_vblank()` returns tiny 50 us steps to trigger `TooFast` backoff.
        too_fast: bool,
        /// If true, `wait_vblank()` blocks on `unblock_cv` until `unblock` becomes true.
        block_wait: bool,
        blocked: bool,
        unblock: bool,
        /// Track bind calls `(monitor, force_refresh)`.
        binds: Vec<(isize, bool)>,
        unbinds: usize,
        current: bool,
        /// Real wall-clock pacing per mock vblank (small so tests run fast).
        wait_delay: Duration,
    }

    struct MockControl {
        state: Arc<Mutex<MockState>>,
        cv: Arc<Condvar>,
        wait_calls: Arc<AtomicUsize>,
    }

    impl MockSource {
        fn pair() -> (Self, MockControl) {
            let state = Arc::new(Mutex::new(MockState {
                monitors: std::collections::HashMap::new(),
                fail_next: 0,
                too_fast: false,
                block_wait: false,
                blocked: false,
                unblock: false,
                binds: Vec::new(),
                unbinds: 0,
                current: true,
                wait_delay: Duration::from_millis(1),
            }));
            let cv = Arc::new(Condvar::new());
            let wait_calls = Arc::new(AtomicUsize::new(0));
            let src = Self {
                state: Arc::clone(&state),
                bound_monitor: None,
                qpc: 1_000_000,
            };
            let ctrl = MockControl {
                state,
                cv,
                wait_calls,
            };
            (src, ctrl)
        }
    }

    struct MockSourceWithCv {
        inner: MockSource,
        cv: Arc<Condvar>,
        wait_calls: Arc<AtomicUsize>,
    }

    impl VblankSource for MockSourceWithCv {
        fn bind(&mut self, monitor: isize, force_refresh: bool) -> bool {
            let mut st = self.inner.state.lock().unwrap();
            st.binds.push((monitor, force_refresh));
            st.current = true;
            if st.monitors.contains_key(&monitor) {
                self.inner.bound_monitor = Some(monitor);
                true
            } else {
                self.inner.bound_monitor = None;
                false
            }
        }

        fn unbind(&mut self) {
            if self.inner.bound_monitor.take().is_some() {
                self.inner.state.lock().unwrap().unbinds += 1;
            }
        }

        fn is_current(&self) -> bool {
            self.inner.state.lock().unwrap().current
        }

        fn wait_vblank(&mut self) -> Result<(i64, Instant), ()> {
            self.wait_calls.fetch_add(1, Ordering::Relaxed);
            let (step, delay, fail) = {
                let mut st = self.inner.state.lock().unwrap();
                if st.block_wait {
                    st.blocked = true;
                    while !st.unblock {
                        st = self.cv.wait(st).unwrap();
                    }
                    st.blocked = false;
                    return Err(());
                }
                if st.fail_next > 0 {
                    st.fail_next -= 1;
                    (0, st.wait_delay, true)
                } else if st.too_fast {
                    (500, Duration::ZERO, false) // 50 us at 10 MHz
                } else if let Some(mon) = self.inner.bound_monitor
                    && let Some(&ticks) = st.monitors.get(&mon)
                {
                    (ticks, st.wait_delay, false)
                } else {
                    (0, st.wait_delay, true)
                }
            };
            if !delay.is_zero() {
                std::thread::sleep(delay);
            }
            if fail {
                return Err(());
            }
            self.inner.qpc += step;
            let at = Instant::now();
            Ok((self.inner.qpc, at))
        }

        fn qpc_freq(&self) -> i64 {
            10_000_000
        }
    }

    fn wait_until<T>(timeout: Duration, mut pred: impl FnMut() -> Option<T>) -> Option<T> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Some(v) = pred() {
                return Some(v);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        pred()
    }

    #[test]
    fn vblank_clock_publishes_switches_monitors_and_resets_cleanly() {
        let (src, ctrl) = MockSource::pair();
        {
            let mut st = ctrl.state.lock().unwrap();
            // Monitor 1: 60 Hz (166_667 ticks @ 10 MHz); Monitor 2: 144 Hz (69_444 ticks @ 10 MHz).
            st.monitors.insert(1, 166_667);
            st.monitors.insert(2, 69_444);
        }
        let mut clock = VblankClockInner::start(
            1,
            MockSourceWithCv {
                inner: src,
                cv: Arc::clone(&ctrl.cv),
                wait_calls: Arc::clone(&ctrl.wait_calls),
            },
            Duration::from_millis(5),
            Duration::from_millis(250),
        );

        let g1 = wait_until(Duration::from_secs(2), || clock.grid_at(Instant::now()))
            .expect("monitor 1 should lock");
        let sixty = Duration::from_secs_f64(1.0 / 60.0);
        assert!(
            (g1.period.as_secs_f64() - sixty.as_secs_f64()).abs() < 1e-4,
            "unexpected monitor 1 period {:?}",
            g1.period
        );

        // Switching to monitor 2 must immediately hide monitor 1's snapshot and lock onto 144 Hz.
        clock.set_monitor(2);
        assert_eq!(clock.grid_at(Instant::now()), None);
        let g2 = wait_until(Duration::from_secs(2), || clock.grid_at(Instant::now()))
            .expect("monitor 2 should lock");
        let one_forty_four = Duration::from_secs_f64(1.0 / 144.0);
        assert!(
            (g2.period.as_secs_f64() - one_forty_four.as_secs_f64()).abs() < 1e-4,
            "unexpected monitor 2 period {:?}",
            g2.period
        );

        // Explicit reset immediately invalidates the snapshot and re-locks on the same monitor.
        clock.reset();
        assert_eq!(clock.grid_at(Instant::now()), None);
        let g2_again = wait_until(Duration::from_secs(2), || clock.grid_at(Instant::now()))
            .expect("monitor 2 should re-lock after reset");
        assert!((g2_again.period.as_secs_f64() - one_forty_four.as_secs_f64()).abs() < 1e-4);

        // Staleness check: querying > 250 ms in the future treats the snapshot as stalled.
        assert_eq!(
            clock.grid_at(Instant::now() + Duration::from_millis(400)),
            None
        );

        clock.stop();
        assert!(clock.thread.is_none());
        let st = ctrl.state.lock().unwrap();
        assert!(st.binds.iter().any(|&(m, _)| m == 1));
        assert!(st.binds.iter().any(|&(m, _)| m == 2));
        assert!(st.unbinds >= 2);
    }

    #[test]
    fn vblank_clock_falls_back_on_errors_no_output_and_too_fast() {
        let (src, ctrl) = MockSource::pair();
        // Start with no outputs (RDP/headless scenario).
        let mut clock = VblankClockInner::start(
            99,
            MockSourceWithCv {
                inner: src,
                cv: Arc::clone(&ctrl.cv),
                wait_calls: Arc::clone(&ctrl.wait_calls),
            },
            Duration::from_millis(5),
            Duration::from_millis(250),
        );
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(clock.grid_at(Instant::now()), None);
        // Fallback path in `refresh_grid_checked` cleanly yields DWM (or None when use_os = false).
        assert_eq!(
            refresh_grid_checked(
                Some(Duration::from_secs_f64(1.0 / 60.0)),
                clock.grid_at(Instant::now()),
                false
            ),
            (None, None)
        );

        // Output becomes available (monitor attached / RDP reconnected): recovers cleanly.
        ctrl.state.lock().unwrap().monitors.insert(99, 100_000); // 100 Hz
        clock.reset();
        let g = wait_until(Duration::from_secs(2), || clock.grid_at(Instant::now()))
            .expect("should recover once output appears");
        assert!((g.period.as_secs_f64() - 0.01).abs() < 1e-4);

        // Inject transient WaitForVBlank error: clears snapshot and recovers automatically.
        ctrl.state.lock().unwrap().fail_next = 2;
        let cleared = wait_until(Duration::from_secs(2), || {
            clock.grid_at(Instant::now()).is_none().then_some(())
        });
        assert!(cleared.is_some(), "error must clear published snapshot");
        let recovered = wait_until(Duration::from_secs(2), || clock.grid_at(Instant::now()))
            .expect("should recover after transient WaitForVBlank errors");
        assert!((recovered.period.as_secs_f64() - 0.01).abs() < 1e-4);

        // Broken virtual output returning instantaneously: triggers TooFast backoff instead of
        // spinning and clears the snapshot.
        {
            let mut st = ctrl.state.lock().unwrap();
            st.too_fast = true;
            st.wait_delay = Duration::ZERO;
        }
        let cleared = wait_until(Duration::from_secs(2), || {
            clock.grid_at(Instant::now()).is_none().then_some(())
        });
        assert!(cleared.is_some(), "TooFast must clear published snapshot");
        let before = ctrl.wait_calls.load(Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(30));
        let after = ctrl.wait_calls.load(Ordering::Relaxed);
        assert!(
            after - before < 10,
            "TooFast guard failed to back off: {} calls in 30 ms",
            after - before
        );

        clock.stop();
    }

    #[test]
    fn vblank_clock_shutdown_joins_cleanly_and_bounds_wedged_driver() {
        let (src, ctrl) = MockSource::pair();
        {
            let mut st = ctrl.state.lock().unwrap();
            st.monitors.insert(7, 166_667);
            st.block_wait = true;
        }
        let mut clock = VblankClockInner::start(
            7,
            MockSourceWithCv {
                inner: src,
                cv: Arc::clone(&ctrl.cv),
                wait_calls: Arc::clone(&ctrl.wait_calls),
            },
            Duration::from_millis(5),
            Duration::from_millis(40),
        );
        // Wait until the worker enters the blocked `wait_vblank()` call.
        assert!(
            wait_until(Duration::from_secs(1), || {
                (ctrl.wait_calls.load(Ordering::Relaxed) >= 1).then_some(())
            })
            .is_some()
        );
        // Even with a wedged driver, `stop()` returns promptly within the bounded shutdown timeout.
        let t0 = Instant::now();
        clock.stop();
        assert!(
            t0.elapsed() < Duration::from_millis(250),
            "shutdown hung on wedged driver: {:?}",
            t0.elapsed()
        );
        // Release the mock thread so it exits cleanly before test teardown.
        {
            let mut st = ctrl.state.lock().unwrap();
            st.unblock = true;
            ctrl.cv.notify_all();
        }
    }

    #[test]
    fn wedged_vblank_worker_caps_detached_threads_and_falls_back_to_timer_pacing() {
        let wedged = Arc::new(AtomicUsize::new(0));
        let (src1, ctrl1) = MockSource::pair();
        {
            let mut st = ctrl1.state.lock().unwrap();
            st.monitors.insert(7, 166_667);
            st.block_wait = true;
        }
        let mut clock1 = VblankClockInner::start_with_wedged(
            7,
            MockSourceWithCv {
                inner: src1,
                cv: Arc::clone(&ctrl1.cv),
                wait_calls: Arc::clone(&ctrl1.wait_calls),
            },
            Duration::from_millis(5),
            Duration::from_millis(40),
            Arc::clone(&wedged),
        );
        assert!(
            wait_until(Duration::from_secs(1), || {
                (ctrl1.wait_calls.load(Ordering::Relaxed) >= 1).then_some(())
            })
            .is_some()
        );

        // `stop()` detaches cleanly when wedged and records the stuck worker.
        clock1.stop();
        assert!(clock1.detached_on_stop);
        assert_eq!(wedged.load(Ordering::Acquire), 1);
        assert_eq!(clock1.grid_at(Instant::now()), None);

        // A subsequent start while the wedged worker is still stuck must NOT spawn another
        // thread and must fall back cleanly to timer pacing (`grid_at` == `None`).
        let (src2, ctrl2) = MockSource::pair();
        ctrl2.state.lock().unwrap().monitors.insert(7, 166_667);
        let clock2 = VblankClockInner::start_with_wedged(
            7,
            MockSourceWithCv {
                inner: src2,
                cv: Arc::clone(&ctrl2.cv),
                wait_calls: Arc::clone(&ctrl2.wait_calls),
            },
            Duration::from_millis(5),
            Duration::from_millis(40),
            Arc::clone(&wedged),
        );
        assert!(
            clock2.thread.is_none(),
            "must not pile up additional vblank workers while one is wedged"
        );
        assert_eq!(clock2.grid_at(Instant::now()), None);
        assert_eq!(
            refresh_grid_checked(
                Some(Duration::from_secs_f64(1.0 / 60.0)),
                clock2.grid_at(Instant::now()),
                false
            ),
            (None, None)
        );
        drop(clock2);

        // Once the wedged driver call eventually unblocks, `WorkerExitGuard` decrements the
        // wedged counter and fresh clocks can resume normal vblank tracking.
        {
            let mut st = ctrl1.state.lock().unwrap();
            st.unblock = true;
            ctrl1.cv.notify_all();
        }
        assert!(
            wait_until(Duration::from_secs(1), || {
                (wedged.load(Ordering::Acquire) == 0).then_some(())
            })
            .is_some(),
            "wedged counter must decrement after detached worker exits"
        );

        let (src3, ctrl3) = MockSource::pair();
        ctrl3.state.lock().unwrap().monitors.insert(7, 166_667);
        let mut clock3 = VblankClockInner::start_with_wedged(
            7,
            MockSourceWithCv {
                inner: src3,
                cv: Arc::clone(&ctrl3.cv),
                wait_calls: Arc::clone(&ctrl3.wait_calls),
            },
            Duration::from_millis(5),
            Duration::from_millis(250),
            Arc::clone(&wedged),
        );
        assert!(clock3.thread.is_some());
        assert!(
            wait_until(Duration::from_secs(2), || clock3.grid_at(Instant::now())).is_some(),
            "fresh vblank clock should recover once previous wedged worker exits"
        );
        clock3.stop();
    }

    #[test]
    fn stop_invalidates_readers_without_mutating_snapshot_seqlock() {
        let (src, ctrl) = MockSource::pair();
        ctrl.state.lock().unwrap().monitors.insert(7, 166_667);
        let mut clock = VblankClockInner::start(
            7,
            MockSourceWithCv {
                inner: src,
                cv: Arc::clone(&ctrl.cv),
                wait_calls: Arc::clone(&ctrl.wait_calls),
            },
            Duration::from_millis(5),
            Duration::from_millis(40),
        );
        // Wait for the worker to lock and publish a valid grid.
        assert!(
            wait_until(Duration::from_secs(2), || clock.grid_at(Instant::now())).is_some(),
            "worker should publish an initial locked grid"
        );

        // Wedge the worker on its next `wait_vblank()` call so it cannot touch `seq` after we
        // sample `seq_before`, then verify `stop()` invalidates readers without writing `seq`.
        ctrl.state.lock().unwrap().block_wait = true;
        assert!(
            wait_until(Duration::from_secs(1), || {
                ctrl.state.lock().unwrap().blocked.then_some(())
            })
            .is_some(),
            "worker should enter blocked wait_vblank()"
        );
        let seq_before = clock.shared.seq.load(Ordering::Acquire);
        assert_eq!(seq_before & 1, 0, "seqlock must be even while quiescent");
        assert!(seq_before > 0);
        assert!(clock.grid_at(Instant::now()).is_some());

        clock.stop();

        assert_eq!(
            clock.grid_at(Instant::now()),
            None,
            "readers must observe fallback None immediately after stop()"
        );
        assert_eq!(
            clock.shared.seq.load(Ordering::Acquire),
            seq_before,
            "stop() must never write to the single-writer snapshot seqlock"
        );

        // Release the blocked mock thread cleanly.
        {
            let mut st = ctrl.state.lock().unwrap();
            st.unblock = true;
            ctrl.cv.notify_all();
        }
    }

    #[cfg(windows)]
    #[test]
    fn dxgi_vblank_clock_starts_and_stops_cleanly() {
        use windows_sys::Win32::Foundation::POINT;
        use windows_sys::Win32::Graphics::Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint};

        // SAFETY: querying the primary monitor handle at origin (0, 0) for smoke-testing DXGI
        // enumeration and clean shutdown (gracefully passes headless/RDP if null).
        let hmon = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
        let mut clock = VblankClockInner::start(
            hmon as isize,
            os::DxgiVblankSource::new(),
            Duration::from_millis(50),
            VBLANK_SHUTDOWN_TIMEOUT,
        );
        if !hmon.is_null() {
            // Give a live desktop up to 500 ms to lock; headless/RDP sessions may leave it None.
            if let Some(g) =
                wait_until(Duration::from_millis(500), || clock.grid_at(Instant::now()))
            {
                assert!(
                    g.period >= Duration::from_millis(1) && g.period <= Duration::from_millis(50),
                    "unexpected DXGI vblank period {:?}",
                    g.period
                );
            }
        }
        let t0 = Instant::now();
        clock.stop();
        assert!(
            t0.elapsed() < Duration::from_millis(500),
            "DXGI vblank clock shutdown took too long: {:?}",
            t0.elapsed()
        );
    }
}
