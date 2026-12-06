//! The just-in-time tick (docs/player.md, "Just-in-time ticks"): each tick starts as late as
//! it can and still have its frame ready for the refresh that will show it, so the controllers
//! it reads are as fresh as they can be when the frame reaches the screen.
//!
//! **Melee's clock.** Tick n is due at `anchor + n * tick`, 60 a second, as the player has
//! always run them. The scheduler never moves a tick before its due time nor past the next
//! tick's, so ticks stay one for one with that clock however the display runs; it only chooses
//! where in its slot a tick starts. A stall of more than four ticks puts the clock back on now
//! (as the fixed timer did), and a tick whose successor is due already runs at once.
//!
//! **Aligned** (a fixed-refresh display presenting FIFO or mailbox): the tick's frame is meant
//! for the first refresh D at or after `due + lead` that no earlier frame took, and the tick
//! starts at `D - lead`, where lead is the measured cost from a tick's start to the GPU having
//! finished its frame, at its 99th percentile over the last few seconds, plus a margin. Input
//! read to refresh is then `lead` every tick, where a timer that knows nothing of the display
//! adds anything from nothing to a refresh. When the refresh D would put the tick's start at or
//! past the next tick's due time (the display runs slower than the ticks, as 59.94 Hz against
//! 60 does once in 1000 ticks, or a late frame holds the refresh this tick would take), the
//! tick runs at its due time without a frame of its own: the display can't show every tick
//! then, and the tick's state shows in the next frame. A frame the GPU finishes after its
//! refresh shows a refresh late; the next tick's frame takes a later refresh, never the same.
//!
//! **Long ticks.** A tick that loads a scene runs the load's whole length on Melee's timeline
//! (melee-sim's: the game loop blocked in the load while the music plays on from interrupts,
//! up to two seconds from the menus), and plays all of it at once. The next tick waits that
//! long, as on a console, by moving Melee's clock on by what the tick ran beyond a tick
//! ([`Scheduler::took`]), and the sound plays the load's music whole. The tick's frame is the
//! one drawn after the load (the scene loop draws the old scene's last frame in the tick
//! before), so it's held back ([`Hold`]) and the screen keeps the frame from before the load,
//! as a console's video does, until the load's length has passed on Melee's clock. The few
//! ticks right after a load that run less than a tick (the scene loop's first frames catching
//! up to the retrace) come that much sooner, so the clock keeps Melee's timeline. A real stall
//! (the host late, not the tick long) keeps the rule above.
//!
//! **Cadence** (a variable-refresh display, which waits for frames, or presenting immediately,
//! or no refresh times known): ticks start at their due times, precisely, and frames are
//! presented as soon as they're ready.
//!
//! **The margin** adapts: a missed refresh widens it by a step (up to [`MAX_MARGIN`]; at most
//! once in [`WIDEN_EVERY`] frames, as one stall misses several in a row, and not before the
//! costs' percentile is measured), and every [`NARROW_AFTER`] frames on time narrow it by a
//! smaller step, back down to the margin asked for (`--jit-margin`, the trade between latency
//! and the odd late frame).
//!
//! **Measured misses** ([`OnScreen`], where the presentation feedback says when frames reached
//! the screen, [`crate::feedback`]). A frame the GPU finished in time can still show a refresh
//! late: GNOME's compositor on Wayland showed a quarter of Extrapolate's aligned frames late on
//! the worker (2026-11-28). Two things are measured and cured, and nothing changes where nothing
//! is measured or nothing measured is late:
//!
//! - *A late frame keeps the frames after it late.* The display shows frames in order, one a
//!   refresh, so the frames already presented after a late one queue behind it, each a refresh
//!   late, until a refresh comes that no frame was meant for (the worker's run: 351 frames in a
//!   row, six seconds, every one with 2 to 9 ms to spare). The GPU's misses already leave that
//!   refresh empty (the next tick takes a later one); a frame measured late does the same now
//!   ([`Scheduler::shown_late`], [`crate::pacing::Pacer::shown_late`]), and the frames queued
//!   behind it say nothing more. Interpolate's and Extrapolate's frames take the late refresh
//!   on the GPU's miss too, measured or not, as one frame a tick's do ([`OnScreen::ready`]):
//!   with nothing measured (Windows on Vulkan, X11) their queue drained only at a refresh no
//!   frame happened to be meant for.
//! - *The display needs frames earlier than the GPU's finishing time says.* A frame measured late
//!   though the GPU finished it in time is a measured miss, which [`Lead::shown`] counts against
//!   the frames measured on time: more than 1% of them late (the costs' percentile allows 1%) in
//!   at least [`WIDEN_EVERY`] frames widens the lead by [`SCREEN_STEP`] (up to [`MAX_SCREEN`]),
//!   and [`NARROW_AFTER`] frames at 1% or fewer narrow it by [`NARROW_STEP`], back to nothing:
//!   the least that keeps the misses to the percentile's 1%, found by trying, never estimated
//!   (Sarah, 2026-11-28: minimum latency stays the default).

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// How ticks are timed (`--tick-timing`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Timing {
    /// Just in time: aligned to the refreshes of a display measured to be fixed-refresh, at the
    /// ticks' cadence on one measured to be variable-refresh ([`crate::feedback::Vrr`]); until
    /// it's measured, or where nothing measures it, aligned when the display's rate is a
    /// multiple of the ticks' (60, 120, 240 Hz: even at that rate whether or not the display
    /// waits for frames), else at the ticks' cadence (a faster display that isn't a multiple is
    /// taken to be variable-refresh). The settings' default since 2026-11-14 (Sarah: "that's
    /// not experimental anymore, and it can be the default now").
    #[default]
    Auto,
    /// Just in time, aligned to the refreshes: a fixed-refresh display.
    Refresh,
    /// Just in time at the ticks' cadence, frames presented as soon as they're ready: a
    /// variable-refresh display (G-SYNC, FreeSync), which shows a frame when it comes.
    Vrr,
    /// The fixed 60 Hz timer: the event loop's wake-up, nothing aligned. The command line's
    /// default, for developers' runs and measures.
    Timer,
}

impl Timing {
    /// The settings panel's choices, with their names.
    pub const CHOICES: [(Timing, crate::text::Text); 4] = [
        (Timing::Auto, crate::text::Text::TimingAuto),
        (Timing::Refresh, crate::text::Text::TimingRefresh),
        (Timing::Vrr, crate::text::Text::TimingVrr),
        (Timing::Timer, crate::text::Text::TimingTimer),
    ];

    pub fn parse(v: &str) -> Result<Timing, String> {
        match v {
            "auto" | "jit" => Ok(Timing::Auto),
            "refresh" => Ok(Timing::Refresh),
            "vrr" => Ok(Timing::Vrr),
            "timer" | "off" => Ok(Timing::Timer),
            _ => Err(format!("--tick-timing auto|refresh|vrr|timer, not {v}")),
        }
    }

    /// The name the command line and the settings file use.
    pub fn key(self) -> &'static str {
        match self {
            Timing::Auto => "auto",
            Timing::Refresh => "refresh",
            Timing::Vrr => "vrr",
            Timing::Timer => "timer",
        }
    }

    /// The name the settings panel shows.
    pub fn name(self) -> &'static str {
        Timing::CHOICES
            .iter()
            .find(|(t, _)| *t == self)
            .map_or("?", |(_, n)| n.get())
    }

    /// How ticks are placed for a display refreshing at `grid` (when its refresh times are
    /// known), presenting immediately (tearing) when `immediate`, with ticks of `tick`, and
    /// measured to be variable-refresh (`Some(true)`), fixed (`Some(false)`) or not measured.
    pub fn policy(
        self,
        grid: Option<Grid>,
        immediate: bool,
        tick: Duration,
        vrr: Option<bool>,
    ) -> Policy {
        match (self, grid) {
            (Timing::Timer, _) => Policy::Timer,
            (_, None) | (Timing::Vrr, _) => Policy::Cadence,
            _ if immediate => Policy::Cadence,
            (Timing::Refresh, Some(_)) => Policy::Aligned,
            (Timing::Auto, Some(_)) if self.waits(grid, immediate, tick, vrr) => Policy::Aligned,
            (Timing::Auto, Some(_)) => Policy::Cadence,
        }
    }

    /// Whether frames wait for a refresh to show: unless they're presented at once or the
    /// display waits for them (variable refresh: measured so, chosen, or under `auto` unmeasured
    /// a rate that isn't a multiple of the ticks').
    pub fn waits(
        self,
        grid: Option<Grid>,
        immediate: bool,
        tick: Duration,
        vrr: Option<bool>,
    ) -> bool {
        grid.is_some_and(|g| {
            !immediate
                && match self {
                    Timing::Vrr => false,
                    Timing::Auto => vrr.map_or_else(|| multiple(g.period, tick), |v| !v),
                    Timing::Refresh | Timing::Timer => true,
                }
        })
    }
}

/// Whether `period` divides `tick` a whole number of times, within half a percent (59.94 Hz
/// and 119.88 Hz against 60 ticks a second included).
pub fn multiple(period: Duration, tick: Duration) -> bool {
    if period.is_zero() {
        return false;
    }
    let r = tick.as_secs_f64() / period.as_secs_f64();
    r >= 0.995 && (r - r.round()).abs() <= 0.005 * r
}

/// Where ticks start.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Policy {
    /// At their due times, as the event loop wakes (the old fixed timer).
    Timer,
    /// At their due times, waited for precisely; frames presented when ready.
    Cadence,
    /// Just before the refresh their frame is meant for.
    Aligned,
}

impl Policy {
    pub fn name(self) -> &'static str {
        match self {
            Policy::Timer => "fixed timer",
            Policy::Cadence => "just in time at the ticks' cadence",
            Policy::Aligned => "just in time, aligned to the refreshes",
        }
    }
}

/// The display's refreshes: one at `phase`, then every `period`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Grid {
    pub phase: Instant,
    pub period: Duration,
}

impl Grid {
    /// The first refresh at or after `t`.
    pub fn at_or_after(&self, t: Instant) -> Instant {
        let p = self.period.as_nanos().max(1) as i128;
        let d = nanos_between(self.phase, t);
        let k = d.div_euclid(p) + i128::from(d.rem_euclid(p) != 0);
        offset(self.phase, k * p)
    }
}

/// `to - from` in nanoseconds, negative when `to` comes first.
pub fn nanos_between(from: Instant, to: Instant) -> i128 {
    match to.checked_duration_since(from) {
        Some(d) => d.as_nanos() as i128,
        None => -(from.duration_since(to).as_nanos() as i128),
    }
}

/// `base` moved by `nanos`, either way.
fn offset(base: Instant, nanos: i128) -> Instant {
    if nanos >= 0 {
        base + Duration::from_nanos(nanos as u64)
    } else {
        base.checked_sub(Duration::from_nanos((-nanos) as u64))
            .unwrap_or(base)
    }
}

/// The refresh a frame meant for `target` and ready at `ready` shows at: `target` if it was ready
/// in time, else the first refresh after. The refresh times are read afresh as frames go, so
/// `target` may lie a little off the grid's refreshes now.
pub fn shown_at(grid: Grid, target: Instant, ready: Instant) -> Instant {
    let at = grid.at_or_after(ready + LATCH);
    if at <= target + grid.period / 2 {
        target
    } else {
        at
    }
}

/// By how much a frame meant for `target` and ready at `ready` misses it, the display
/// refreshing at `grid`: none when it shows at `target` ([`shown_at`]), else the whole refreshes
/// from `target` to the one it shows at (one at least). Without the refreshes, a frame not ready
/// a [`LATCH`] before `target` misses it by one refresh of `period`.
pub fn missed_by(
    grid: Option<Grid>,
    target: Instant,
    ready: Instant,
    period: Duration,
) -> Option<Duration> {
    match grid {
        Some(g) => {
            let at = shown_at(g, target, ready);
            (at > target).then(|| refreshes(nanos_between(target, at), g.period))
        }
        None => (ready + LATCH > target).then_some(period),
    }
}

/// `after` nanoseconds past a refresh in whole refreshes of `period`, rounded, one at least.
fn refreshes(after: i128, period: Duration) -> Duration {
    let p = period.as_nanos().max(1) as i128;
    period * ((after + p / 2) / p).max(1) as u32
}

/// The margin asked for when none is (`--jit-margin`).
pub const DEFAULT_MARGIN: Duration = Duration::from_millis(1);
/// The widest the margin grows after missed refreshes: past the costs' 99th percentile, a wider
/// one buys little but latency.
pub const MAX_MARGIN: Duration = Duration::from_millis(4);
/// What a missed refresh adds to the margin.
pub const MISS_STEP: Duration = Duration::from_millis(1);
/// Frames between two widenings: a second of ticks.
pub const WIDEN_EVERY: u32 = 60;
/// What a run of frames on time takes back.
pub const NARROW_STEP: Duration = Duration::from_micros(250);
/// Frames on time in a row before the margin narrows (ten seconds of ticks).
pub const NARROW_AFTER: u32 = 600;
/// From the GPU finishing a frame to its flip being ready for a refresh, which the miss check
/// allows for (PresentMon measured about 0.3 ms here).
pub const LATCH: Duration = Duration::from_micros(300);
/// What too many frames measured late on screen add to the lead: half the margin's step, as
/// the misses are measured, so the lead can come near the least that cures them.
pub const SCREEN_STEP: Duration = Duration::from_micros(500);
/// The most the measured misses add to the lead, as much as the margin's widest.
pub const MAX_SCREEN: Duration = Duration::from_millis(4);
/// Frames measured late on screen before they count as too many (one-off late frames, the
/// compositor busy elsewhere, aren't cured by starting earlier).
const SCREEN_LATE_MIN: u32 = 3;
/// Costs kept for the percentile: five seconds of ticks.
const WINDOW: usize = 300;
/// Costs measured before the percentile is trusted; until then the lead is half a tick.
const WARM_UP: usize = 20;

/// The recent costs of something (a tick and its frame, a frame, a tick alone) and the margin
/// added to their 99th percentile, which misses widen and runs on time narrow.
#[derive(Clone, Debug)]
pub struct Lead {
    costs: VecDeque<Duration>,
    sorted: Vec<Duration>,
    /// The margin asked for, and the margin now.
    base: Duration,
    margin: Duration,
    /// Frames on time since the margin last changed, and frames since it last widened.
    on_time: u32,
    since_widen: u32,
    /// Until enough costs are measured.
    default: Duration,
    /// What frames measured late on screen though the GPU finished them in time added
    /// ([`Lead::shown`]), and the frames measured since it last changed and those late.
    screen: Duration,
    seen: u32,
    late: u32,
}

impl Lead {
    /// A lead with `margin` over the costs' percentile, `default` until costs are measured.
    pub fn new(margin: Duration, default: Duration) -> Lead {
        Lead {
            costs: VecDeque::with_capacity(WINDOW),
            sorted: Vec::with_capacity(WINDOW),
            base: margin,
            margin,
            on_time: 0,
            since_widen: WIDEN_EVERY,
            default,
            screen: Duration::ZERO,
            seen: 0,
            late: 0,
        }
    }

    /// What the frames measured late on screen add to the margin now.
    pub fn screen(&self) -> Duration {
        self.screen
    }

    /// A frame the GPU finished in time was measured on screen: at its refresh, or `late`. More
    /// than 1% late (and at least [`SCREEN_LATE_MIN`]) over at least [`WIDEN_EVERY`] frames
    /// widens the lead by [`SCREEN_STEP`]; [`NARROW_AFTER`] frames without that narrow it by
    /// [`NARROW_STEP`]. Each change starts the count again, so the next one measures it. Not
    /// before the costs' percentile is measured.
    pub fn shown(&mut self, late: bool) {
        if self.percentile().is_none() {
            return;
        }
        self.seen += 1;
        self.late += u32::from(late);
        let too_many = self.late >= SCREEN_LATE_MIN && self.late * 100 > self.seen;
        if too_many && self.seen >= WIDEN_EVERY {
            self.screen = (self.screen + SCREEN_STEP).min(MAX_SCREEN);
        } else if self.seen >= NARROW_AFTER {
            self.screen = self.screen.saturating_sub(NARROW_STEP);
        } else {
            return;
        }
        self.seen = 0;
        self.late = 0;
    }

    pub fn add(&mut self, cost: Duration) {
        if self.costs.len() == WINDOW
            && let Some(old) = self.costs.pop_front()
            && let Ok(i) = self.sorted.binary_search(&old)
        {
            self.sorted.remove(i);
        }
        self.costs.push_back(cost);
        let i = self.sorted.partition_point(|&c| c <= cost);
        self.sorted.insert(i, cost);
    }

    /// The costs' 99th percentile, once enough are measured.
    pub fn percentile(&self) -> Option<Duration> {
        let n = self.sorted.len();
        (n >= WARM_UP).then(|| self.sorted[((n as f64 * 0.99).ceil() as usize).clamp(1, n) - 1])
    }

    pub fn margin(&self) -> Duration {
        self.margin
    }

    /// The costs' median, once enough are measured.
    pub fn median(&self) -> Option<Duration> {
        let n = self.sorted.len();
        (n >= WARM_UP).then(|| self.sorted[n / 2])
    }

    /// Whether starting just before a refresh (input to refresh: this lead) beats starting at
    /// the due time and waiting for the next refresh (on average the median cost and half a
    /// refresh), with half a millisecond of hysteresis either way from `aligned`, the choice
    /// now. What measured misses added counts on both sides: a frame started at its due time
    /// has to be ready as early before its refresh as an aligned one (on the worker, 2026-11-28,
    /// counting it on one side alone moved a quarter of Extrapolate's frames to the cadence).
    /// Until the costs are measured, it's taken to.
    pub fn pays(&self, period: Duration, aligned: bool) -> bool {
        let Some(median) = self.median() else {
            return true;
        };
        let waiting = median + period / 2 + self.screen;
        let hysteresis = Duration::from_micros(500);
        if aligned {
            self.get() < waiting + hysteresis
        } else {
            self.get() + hysteresis < waiting
        }
    }

    /// The percentile and the margin, with what measured misses added.
    pub fn get(&self) -> Duration {
        self.percentile().unwrap_or(self.default) + self.margin + self.screen
    }

    /// A deadline was missed: the margin widens, unless it widened within the last second or
    /// the costs aren't measured yet.
    pub fn missed(&mut self) {
        self.on_time = 0;
        if self.since_widen >= WIDEN_EVERY && self.percentile().is_some() {
            self.margin = (self.margin + MISS_STEP).min(MAX_MARGIN.max(self.base));
            self.since_widen = 0;
        } else {
            self.since_widen += 1;
        }
    }

    /// A deadline was met: after a run of them, the margin narrows toward the one asked for.
    pub fn met(&mut self) {
        self.since_widen = self.since_widen.saturating_add(1);
        self.on_time += 1;
        if self.on_time >= NARROW_AFTER {
            self.on_time = 0;
            self.margin = self.margin.saturating_sub(NARROW_STEP).max(self.base);
        }
    }
}

/// When the next tick starts, and what it's for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    /// When it starts.
    pub start: Instant,
    /// When Melee's clock has it due.
    pub due: Instant,
    /// The refresh its frame is meant for (aligned).
    pub target: Option<Instant>,
    /// Whether its frame is drawn: not when the next tick is due already, or (aligned) when the
    /// display has no refresh for it before the next tick's.
    pub render: bool,
}

/// The counts the latency log and the statistics line report.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Frames meant for a refresh, and those the GPU finished too late for it.
    pub targeted: u64,
    pub missed: u64,
    /// Ticks run without a frame of their own: the next tick was due already, or the display
    /// had no refresh for it.
    pub unshown: u64,
    /// Times Melee's clock was put back on now after a stall.
    pub stalls: u64,
    /// Long ticks (scene loads) waited for, and the time they added.
    pub long: u64,
    pub long_time: Duration,
    /// Frames measured on screen a refresh or more late though the GPU finished them in time
    /// ([`OnScreen`]), and refreshes left empty so the frames queued behind a late one show on
    /// time again.
    pub late_shown: u64,
    pub drained: u64,
}

impl Counts {
    /// A frame was measured late on screen ([`Verdict::Late`]): a refresh is left empty, and
    /// when `blame` the display needed it earlier.
    pub fn shown_late(&mut self, blame: bool) {
        self.drained += 1;
        self.late_shown += u64::from(blame);
    }
}

/// What a frame's time on screen, measured, says ([`OnScreen::displayed`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// It showed at the refresh it was meant for, the GPU having finished it in time.
    OnTime { paced: bool },
    /// It showed `by` (whole refreshes) after the refresh it was meant for. The frames presented
    /// after it queue behind it, each as late, until a refresh no frame is meant for: the next
    /// frame's refresh moves on by `by`. `blame`: the GPU had finished it in time, so the display
    /// needed it earlier, a measured miss ([`Lead::shown`]).
    Late {
        by: Duration,
        paced: bool,
        blame: bool,
    },
}

/// A frame meant for a refresh, waiting to hear when it reached the screen.
#[derive(Clone, Copy, Debug)]
pub struct Sent {
    number: u64,
    target: Instant,
    paced: bool,
    /// The GPU's finishing time missed the refresh, once known.
    missed: Option<bool>,
}

/// A deferred [`Sent`] entry together with the newest present submitted when its display
/// notification arrived, so resolving it later drains only presents that were already queued
/// behind it rather than newer presents submitted afterward.
#[derive(Clone, Copy, Debug)]
pub struct DeferredSent {
    sent: Sent,
    newest: u64,
}

impl DeferredSent {
    pub fn number(&self) -> u64 {
        self.sent.number
    }

    pub fn gpu_missed(&self) -> Option<bool> {
        self.sent.missed
    }
}

/// The frames meant for refreshes, matched to when they reached the screen where the
/// presentation feedback says (docs/player.md, "Presentation feedback"): the measured misses.
#[derive(Debug, Default)]
pub struct OnScreen {
    sent: VecDeque<Sent>,
    /// The newest frame presented, and the newest queued behind a late frame already answered.
    newest: u64,
    drained: u64,
}

/// Frames kept waiting for their times on screen.
const SENT_KEPT: usize = 64;

impl OnScreen {
    /// The window's present `number` was meant for the refresh at `target`, drawn on the frames'
    /// own schedule when `paced`.
    pub fn sent(&mut self, number: u64, target: Instant, paced: bool) {
        if self.sent.len() >= SENT_KEPT {
            self.sent.pop_front();
        }
        self.sent.push_back(Sent {
            number,
            target,
            paced,
            missed: None,
        });
        self.newest = self.newest.max(number);
    }

    /// The GPU finished present `number`, missing its refresh by the estimate by `late` (whole
    /// refreshes, [`missed_by`]). A frame drawn on the frames' own schedule that missed shows
    /// that much late, and the frames presented since queue behind it, so its verdict comes now,
    /// measured or not: [`Verdict::Late`], not the display's miss, and the frames queued behind
    /// it say nothing more. One frame a tick's schedule takes the late refresh itself
    /// ([`Scheduler::ready`]), and a frame queued behind a late one already answered is late by
    /// that one's lateness: nothing for them.
    pub fn ready(&mut self, number: u64, late: Option<Duration>) -> Option<Verdict> {
        let s = self.sent.iter_mut().find(|s| s.number == number)?;
        s.missed = Some(late.is_some());
        let by = late.filter(|_| s.paced && number > self.drained)?;
        self.drained = self.newest;
        Some(Verdict::Late {
            by,
            paced: true,
            blame: false,
        })
    }

    /// Records present `number`'s GPU completion status on its queued `Sent` entry without
    /// advancing `self.drained`, returning a [`DeferredGpuMiss`] if a paced GPU miss must emit
    /// later in present order once older unresolved display notifications have drained.
    pub fn ready_deferred(
        &mut self,
        number: u64,
        late: Option<Duration>,
    ) -> Option<DeferredGpuMiss> {
        let s = self.sent.iter_mut().find(|s| s.number == number)?;
        s.missed = Some(late.is_some());
        let by = late.filter(|_| s.paced && number > self.drained)?;
        Some(DeferredGpuMiss {
            number,
            by,
            newest: self.newest,
        })
    }

    /// Resolves a previously deferred [`DeferredGpuMiss`] in present order.
    pub fn resolve_gpu_miss(&mut self, g: DeferredGpuMiss) -> Option<Verdict> {
        if g.number <= self.drained {
            return None;
        }
        self.drained = self.drained.max(g.newest);
        Some(Verdict::Late {
            by: g.by,
            paced: true,
            blame: false,
        })
    }

    /// Whether an older present (`s.number < number`) that has not yet been drained is still
    /// awaiting its OS display notification.
    pub fn has_older_unshown(&self, number: u64) -> bool {
        self.sent
            .iter()
            .any(|s| s.number < number && s.number > self.drained)
    }

    /// Discards queued presents through `number` when an OS display notification cannot steer
    /// pacing (for example, a coalesced DXGI display with `exact: false` or before a refresh grid
    /// is known), so stale entries never make later GPU misses wait out `GPU_MISS_DISPLAY_WAIT`.
    pub fn discard_through(&mut self, number: u64) {
        while self.sent.front().is_some_and(|s| s.number <= number) {
            self.sent.pop_front();
        }
    }

    /// Removes present `number` (and any older unshown presents) from the queue so display
    /// attribution can wait until a delayed GPU callback resolves whether the GPU missed instead
    /// of prematurely blaming the display. Captures `self.newest` at notification time so later
    /// resolution only drains presents that were actually queued behind this one.
    pub fn defer_displayed(&mut self, number: u64) -> Option<DeferredSent> {
        while self.sent.front().is_some_and(|s| s.number < number) {
            self.sent.pop_front();
        }
        let sent = self.sent.front().filter(|s| s.number == number).copied()?;
        self.sent.pop_front();
        (number > self.drained).then_some(DeferredSent {
            sent,
            newest: self.newest,
        })
    }

    /// Resolves a previously deferred [`DeferredSent`] entry once its late GPU completion arrives
    /// (or once earlier deferred entries ahead of it have been resolved).
    pub fn resolve_deferred(
        &mut self,
        d: DeferredSent,
        at: Instant,
        period: Duration,
        gpu: DeferredGpu,
    ) -> Option<Verdict> {
        if d.sent.number <= self.drained || period.is_zero() {
            return None;
        }
        let after = nanos_between(d.sent.target, at);
        let p = period.as_nanos() as i128;
        if after <= p / 2 {
            return (gpu != DeferredGpu::Missed).then_some(Verdict::OnTime {
                paced: d.sent.paced,
            });
        }
        if gpu == DeferredGpu::Missed && !d.sent.paced {
            return None;
        }
        self.drained = self.drained.max(d.newest);
        Some(Verdict::Late {
            by: refreshes(after, period),
            paced: d.sent.paced,
            blame: gpu == DeferredGpu::Met,
        })
    }

    /// Present `number` reached the screen at `at`, the display refreshing every `period`: what
    /// it says, if anything. Nothing for frames queued behind a late one already answered (a
    /// paced frame the GPU missed with among them: its estimate answered it), for a frame the
    /// estimate counted missed that showed on time, or for one the ticks' schedule took the late
    /// refresh for already (the GPU's miss with one frame a tick, [`Scheduler::ready`]).
    pub fn displayed(&mut self, number: u64, at: Instant, period: Duration) -> Option<Verdict> {
        // Presents reach the screen in order: those before it that never said won't now.
        while self.sent.front().is_some_and(|s| s.number < number) {
            self.sent.pop_front();
        }
        let s = self.sent.front().filter(|s| s.number == number).copied()?;
        self.sent.pop_front();
        if number <= self.drained || period.is_zero() {
            return None;
        }
        let missed = s.missed.unwrap_or(false);
        let after = nanos_between(s.target, at);
        let p = period.as_nanos() as i128;
        if after <= p / 2 {
            return (!missed).then_some(Verdict::OnTime { paced: s.paced });
        }
        if missed && !s.paced {
            return None;
        }
        self.drained = self.newest;
        Some(Verdict::Late {
            by: refreshes(after, period),
            paced: s.paced,
            blame: !missed,
        })
    }
}

/// A paced GPU-miss verdict deferred behind an older unresolved display notification so a newer
/// GPU miss cannot advance `OnScreen::drained` and suppress the older display verdict.
#[derive(Clone, Copy, Debug)]
pub struct DeferredGpuMiss {
    number: u64,
    by: Duration,
    newest: u64,
}

/// GPU completion outcome for a deferred display notification.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeferredGpu {
    Met,
    Missed,
    /// GPU callback expired or was evicted before arriving: still emits `OnTime` or advances
    /// `drained` on late frames without falsely blaming the display.
    Unknown,
}

impl DeferredGpu {
    pub fn from_missed(missed: bool) -> Self {
        if missed { Self::Missed } else { Self::Met }
    }
}

/// How long an unresolved display notification waits for its late GPU callback before expiring.
const PENDING_DISPLAY_TIMEOUT: Duration = Duration::from_millis(500);
/// How long a newer paced GPU miss waits for an older unshown present's OS display notification
/// on exact-feedback backends before emitting anyway if the OS dropped that notification.
const GPU_MISS_DISPLAY_WAIT: Duration = Duration::from_millis(100);
/// Maximum newer displays allowed behind an unresolved head before expiring the head so verdicts
/// are never dropped silently.
const PENDING_DISPLAY_MAX_BEHIND: usize = 8;

struct PendingDisplay {
    sent: DeferredSent,
    at: Instant,
    period: Duration,
    /// `Some` once the GPU status is known (immediately, via late callback, or expiry); `None`
    /// while still awaiting a late GPU callback.
    gpu: Option<DeferredGpu>,
    deadline: Instant,
}

enum PendingEntry {
    Display(PendingDisplay),
    GpuMiss(DeferredGpuMiss, Instant),
}

impl PendingEntry {
    /// Orders a `GpuMiss` ahead of a `Display` for the same present number so a GPU miss verdict
    /// drains its own display just like the synchronous `ready()` -> `displayed()` path.
    fn order_key(&self) -> (u64, u8) {
        match self {
            Self::GpuMiss(g, _) => (g.number, 0),
            Self::Display(p) => (p.sent.number(), 1),
        }
    }
}

/// Present-ordered queue of deferred display notifications and GPU-miss verdicts so batched late
/// callbacks never emit verdicts out of order, newer GPU misses never suppress older unresolved
/// display verdicts, and missing callbacks expire cleanly without stalling or blaming the display.
#[derive(Default)]
pub struct PendingDisplays {
    entries: VecDeque<PendingEntry>,
}

impl PendingDisplays {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Whether an unresolved display notification with present number `< number` is waiting ahead
    /// of `number`.
    pub fn has_older_unresolved(&self, number: u64) -> bool {
        self.entries.iter().any(|e| {
            matches!(
                e,
                PendingEntry::Display(p) if p.gpu.is_none() && p.sent.number() < number
            )
        })
    }

    fn insert_ordered(&mut self, entry: PendingEntry) {
        let key = entry.order_key();
        let pos = self
            .entries
            .iter()
            .position(|e| e.order_key() > key)
            .unwrap_or(self.entries.len());
        self.entries.insert(pos, entry);
    }

    pub fn push(
        &mut self,
        sent: DeferredSent,
        at: Instant,
        period: Duration,
        gpu: Option<DeferredGpu>,
        now: Instant,
    ) {
        self.insert_ordered(PendingEntry::Display(PendingDisplay {
            sent,
            at,
            period,
            gpu,
            deadline: now + PENDING_DISPLAY_TIMEOUT,
        }));
    }

    pub fn push_gpu_miss(&mut self, g: DeferredGpuMiss, now: Instant) {
        self.insert_ordered(PendingEntry::GpuMiss(g, now + GPU_MISS_DISPLAY_WAIT));
    }

    pub fn mark_gpu(&mut self, number: u64, gpu: DeferredGpu) {
        if let Some(PendingEntry::Display(p)) = self
            .entries
            .iter_mut()
            .find(|e| matches!(e, PendingEntry::Display(p) if p.sent.number() == number))
        {
            p.gpu = Some(gpu);
        }
    }

    pub fn mark_unknown(&mut self, number: u64) {
        if let Some(PendingEntry::Display(p)) = self
            .entries
            .iter_mut()
            .find(|e| matches!(e, PendingEntry::Display(p) if p.sent.number() == number))
        {
            p.gpu.get_or_insert(DeferredGpu::Unknown);
        }
    }

    pub fn drain(
        &mut self,
        on_screen: &mut OnScreen,
        now: Instant,
        wait_for_older_display: bool,
        mut on_verdict: impl FnMut(u64, Verdict, bool),
    ) {
        loop {
            let display_count = self
                .entries
                .iter()
                .filter(|e| matches!(e, PendingEntry::Display(_)))
                .count();
            let Some(front) = self.entries.front_mut() else {
                break;
            };
            match front {
                PendingEntry::GpuMiss(g, deadline) => {
                    if wait_for_older_display
                        && on_screen.has_older_unshown(g.number)
                        && now < *deadline
                    {
                        break;
                    }
                    let Some(PendingEntry::GpuMiss(g, _)) = self.entries.pop_front() else {
                        unreachable!()
                    };
                    if let Some(v) = on_screen.resolve_gpu_miss(g) {
                        on_verdict(g.number, v, false);
                    }
                }
                PendingEntry::Display(p) => {
                    if p.gpu.is_none() {
                        if now >= p.deadline || display_count > PENDING_DISPLAY_MAX_BEHIND + 1 {
                            p.gpu = Some(DeferredGpu::Unknown);
                        } else {
                            break;
                        }
                    }
                    let Some(PendingEntry::Display(p)) = self.entries.pop_front() else {
                        unreachable!()
                    };
                    let number = p.sent.number();
                    let gpu = p.gpu.unwrap_or(DeferredGpu::Unknown);
                    if let Some(v) = on_screen.resolve_deferred(p.sent, p.at, p.period, gpu) {
                        on_verdict(number, v, true);
                    }
                }
            }
        }
    }
}

/// A stall longer than this many ticks puts Melee's clock back on now.
const STALL_TICKS: u32 = 4;

/// Whether a tick that ran `length` of Melee's time, its ticks `tick` long, is a long one (a
/// scene's load): more than a tick and a half. A tick's length otherwise strays from a tick
/// by a fraction of a millisecond (the video's 59.94 Hz fields against the 60 Hz pad alarm),
/// and the ticks around a two-field one (33 ms) balance it.
pub fn is_long(length: Duration, tick: Duration) -> bool {
    length > tick + tick / 2
}

/// A long tick's frame, held back through its load. A console's game loop is blocked in the
/// load, so its video keeps scanning out the last frame copied before it (the old scene's,
/// which the scene loop drew in the tick before the load), and the frame drawn after the load
/// shows only once the load is done. The long tick runs the whole load at once and returns that
/// frame, so it waits: it shows `later` after the tick's due time (what [`Scheduler::took`]
/// moved Melee's clock on by), where the load ends on Melee's clock, a tick before the next
/// tick is due as any frame is; the screen keeps the frame shown before meanwhile.
#[derive(Debug)]
pub struct Hold<F> {
    /// When the held frame shows, while one is held.
    until: Option<Instant>,
    /// The frame to present then: Off's; the paced frames draw theirs from then on.
    frame: Option<F>,
}

impl<F> Default for Hold<F> {
    fn default() -> Self {
        Hold {
            until: None,
            frame: None,
        }
    }
}

impl<F> Hold<F> {
    /// A tick due at `due` drew `frame`, and its load moved the next tick `later` later: the
    /// frame to present now, or none when it's held.
    pub fn tick(&mut self, frame: Option<F>, due: Instant, later: Duration) -> Option<F> {
        if later.is_zero() {
            return frame;
        }
        self.until = Some(due + later);
        self.frame = frame;
        None
    }

    /// When the held frame shows, while one is held.
    pub fn until(&self) -> Option<Instant> {
        self.until
    }

    /// Whether the screen holds the frame shown before a load at `now`.
    pub fn holds(&self, now: Instant) -> bool {
        self.until.is_some_and(|u| now < u)
    }

    /// Ends the hold once `now` reaches its end: the held frame to present, if one was held.
    pub fn end(&mut self, now: Instant) -> Option<F> {
        if self.until.is_some_and(|u| now >= u) {
            self.take()
        } else {
            None
        }
    }

    /// Ends the hold whenever it was to end (the next tick about to run, the session going):
    /// the held frame, if one was held.
    pub fn take(&mut self) -> Option<F> {
        self.until = None;
        self.frame.take()
    }
}

/// Places ticks on Melee's clock, just in time for their refreshes.
#[derive(Clone, Debug)]
pub struct Scheduler {
    tick: Duration,
    /// Tick `n0` was due at `anchor`.
    anchor: Instant,
    n0: u64,
    n: u64,
    /// From a tick's start to the GPU having finished its frame.
    pub lead: Lead,
    /// The refresh the last frame shows at (or is meant to), so the next takes a later one.
    last_slot: Option<Instant>,
    /// The last tick was long, or one of the short ticks right after a long one.
    after_long: bool,
    pub counts: Counts,
}

impl Scheduler {
    /// Ticks of `tick`, the first due at `now`, with `margin` over the costs' percentile.
    pub fn new(tick: Duration, margin: Duration, now: Instant) -> Scheduler {
        Scheduler {
            tick,
            anchor: now,
            n0: 0,
            n: 0,
            lead: Lead::new(margin, tick / 2),
            last_slot: None,
            after_long: false,
            counts: Counts::default(),
        }
    }

    pub fn tick(&self) -> Duration {
        self.tick
    }

    /// Ticks of `tick` from the next one due on (a game sped up shortens Melee's tick).
    pub fn set_tick(&mut self, tick: Duration) {
        self.anchor = self.due();
        self.n0 = self.n;
        self.tick = tick;
    }

    /// When Melee's clock has tick `n` due.
    fn due_of(&self, n: u64) -> Instant {
        self.anchor + self.tick * (n - self.n0) as u32
    }

    /// When the next tick is due.
    pub fn due(&self) -> Instant {
        self.due_of(self.n)
    }

    /// Puts Melee's clock back on `now` for the next tick, if it's more than a stall behind.
    fn catch_up(&mut self, now: Instant) {
        if now > self.due() + self.tick * STALL_TICKS {
            // Time is dropped from the clock, not ticks from the game: the next is due now.
            self.anchor = now;
            self.n0 = self.n;
            self.last_slot = None;
            self.counts.stalls += 1;
        }
    }

    /// Plans the next tick at `now` under `policy`, the display refreshing at `grid`.
    pub fn plan(&mut self, now: Instant, policy: Policy, grid: Option<Grid>) -> Plan {
        self.catch_up(now);
        let due = self.due();
        let next_due = self.due_of(self.n + 1);
        let at_due = |render| Plan {
            start: due,
            due,
            target: None,
            render,
        };
        // Behind Melee's clock: this tick runs at once, and the latest due draws the frame (the
        // fixed timer drew every one).
        if now >= next_due {
            return at_due(policy == Policy::Timer);
        }
        let grid = match (policy, grid) {
            (Policy::Aligned, Some(g)) if !g.period.is_zero() => g,
            _ => return at_due(true),
        };
        let lead = self.lead.get().min(self.tick);
        let mut earliest = due + lead;
        if let Some(s) = self.last_slot {
            earliest = earliest.max(s + grid.period / 2);
        }
        let target = grid.at_or_after(earliest);
        let start = target.checked_sub(lead).unwrap_or(due).max(due);
        if start >= next_due {
            return at_due(false);
        }
        Plan {
            start,
            due,
            target: Some(target),
            render: true,
        }
    }

    /// Plans the next tick at `now` when frames are drawn on their own schedule (Interpolate,
    /// Extrapolate): it starts just before the first frame at least its lead after its due
    /// time, frames starting at `next_frame` and every `frame_period` after.
    pub fn plan_before_frames(
        &mut self,
        now: Instant,
        policy: Policy,
        next_frame: Instant,
        frame_period: Duration,
    ) -> Plan {
        self.catch_up(now);
        let due = self.due();
        let next_due = self.due_of(self.n + 1);
        let at_due = Plan {
            start: due,
            due,
            target: None,
            render: true,
        };
        if policy == Policy::Timer || now >= next_due || frame_period.is_zero() {
            return at_due;
        }
        let lead = self.lead.get().min(self.tick);
        let frames = Grid {
            phase: next_frame,
            period: frame_period,
        };
        let frame = frames.at_or_after(due + lead).max(next_frame);
        let start = frame.checked_sub(lead).unwrap_or(due).max(due);
        if start >= next_due {
            return at_due;
        }
        Plan {
            start,
            due,
            target: Some(frame),
            render: true,
        }
    }

    /// The planned tick ran.
    pub fn ran(&mut self, plan: &Plan) {
        self.n += 1;
        if !plan.render {
            self.counts.unshown += 1;
        }
        if let Some(t) = plan.target
            && plan.render
        {
            self.last_slot = Some(self.last_slot.map_or(t, |s| s.max(t)));
        }
    }

    /// The tick that ran took `length` of Melee's time, and its samples came `dry` after the
    /// sound ran out: a long tick (a scene's load) moves Melee's clock on by what it ran
    /// beyond a tick, and by the dry spell (the load took the host longer than the sound
    /// queued held, and the song paused that long; moving on by it plays the song on from there
    /// rather than drop as much of it later); the ticks right after it that run less than a
    /// tick come sooner by what they lack. Returns how much later the next tick is due.
    pub fn took(&mut self, length: Duration, dry: Duration) -> Duration {
        if is_long(length, self.tick) {
            let later = length - self.tick + dry;
            self.anchor += later;
            self.after_long = true;
            self.counts.long += 1;
            self.counts.long_time += later;
            return later;
        }
        if self.after_long && length < self.tick {
            let sooner = self.tick - length;
            self.anchor = self.anchor.checked_sub(sooner).unwrap_or(self.anchor);
        } else {
            self.after_long = false;
        }
        Duration::ZERO
    }

    /// A tick that started at `start`, its frame meant for `target`, had the frame finished by
    /// the GPU at `ready`, the display refreshing at `grid`: the cost is kept, and a refresh
    /// missed widens the margin. True when it missed.
    pub fn ready(
        &mut self,
        start: Instant,
        target: Option<Instant>,
        ready: Instant,
        grid: Option<Grid>,
    ) -> Option<bool> {
        self.lead.add(ready.saturating_duration_since(start));
        let (target, grid) = (target?, grid?);
        self.counts.targeted += 1;
        let shown = shown_at(grid, target, ready);
        if shown > target {
            self.counts.missed += 1;
            self.lead.missed();
            // The refresh it shows at is taken too.
            self.last_slot = Some(self.last_slot.map_or(shown, |s| s.max(shown)));
            Some(true)
        } else {
            self.lead.met();
            Some(false)
        }
    }

    /// Late out-of-order GPU completion on the 1-frame-per-tick schedule: records cost and
    /// grid-gated totals (`targeted`/`missed`) without disturbing out-of-order streak state or
    /// `last_slot`.
    pub fn record_late(
        &mut self,
        start: Instant,
        target: Option<Instant>,
        ready: Instant,
        grid: Option<Grid>,
    ) -> Option<bool> {
        self.lead.add(ready.saturating_duration_since(start));
        let (target, grid) = (target?, grid?);
        self.counts.targeted += 1;
        let missed = shown_at(grid, target, ready) > target;
        if missed {
            self.counts.missed += 1;
        }
        Some(missed)
    }

    /// A frame was measured on screen `by` later than the refresh it was meant for
    /// ([`Verdict::Late`]): the frames presented since queue behind it, so the next tick's frame
    /// takes the refresh after theirs, leaving one empty for the queue to drain; when `blame`,
    /// a measured miss for the lead.
    pub fn shown_late(&mut self, by: Duration, blame: bool) {
        let by = by.min(self.tick.saturating_mul(4));
        if let Some(s) = &mut self.last_slot {
            *s += by;
        }
        self.counts.shown_late(blame);
        if blame {
            self.lead.shown(true);
        }
    }

    /// A tick alone (Interpolate, Extrapolate) that started at `start` was done at `done`, its
    /// frame starting at `frame`: the cost is kept, and a frame it held up widens the margin.
    pub fn tick_done(&mut self, start: Instant, done: Instant, frame: Option<Instant>) {
        self.lead.add(done.saturating_duration_since(start));
        if let Some(f) = frame {
            self.counts.targeted += 1;
            if done > f {
                self.counts.missed += 1;
                self.lead.missed();
            } else {
                self.lead.met();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TICK: Duration = Duration::from_nanos(16_666_667);

    fn ms(x: f64) -> Duration {
        Duration::from_secs_f64(x / 1000.0)
    }

    fn secs(from: Instant, to: Instant) -> f64 {
        nanos_between(from, to) as f64 / 1e9
    }

    /// A deterministic stream of costs: mostly `base` with jitter, and a spike now and then.
    struct Costs {
        state: u64,
        base: f64,
        jitter: f64,
        spike_every: u64,
        spike: f64,
        n: u64,
    }

    impl Costs {
        fn new(base: f64, jitter: f64, spike_every: u64, spike: f64) -> Costs {
            Costs {
                state: 0x9E37_79B9_7F4A_7C15,
                base,
                jitter,
                spike_every,
                spike,
                n: 0,
            }
        }

        fn next(&mut self) -> Duration {
            self.state ^= self.state << 13;
            self.state ^= self.state >> 7;
            self.state ^= self.state << 17;
            self.n += 1;
            let u = (self.state >> 11) as f64 / (1u64 << 53) as f64;
            let mut c = self.base + self.jitter * u;
            if self.spike_every > 0 && self.n.is_multiple_of(self.spike_every) {
                c += self.spike;
            }
            ms(c)
        }
    }

    /// What a simulated run gave.
    struct Run {
        /// Each tick's (due, start, rendered).
        ticks: Vec<(Instant, Instant, bool)>,
        /// Each shown frame's (input read, refresh it shows at), and the frames a newer one
        /// replaced before they showed.
        shown: Vec<(Instant, Instant)>,
        replaced: u32,
        counts: Counts,
        t0: Instant,
        margin: Duration,
    }

    /// Runs `seconds` of ticks against a display refreshing every `refresh` (phase `phase` ms),
    /// under `policy`, each tick's frame costing what `costs` gives; mailbox: a frame shows at
    /// the first refresh after it's ready, unless a newer frame is ready for that refresh.
    fn simulate(policy: Policy, refresh: Duration, phase: f64, seconds: f64, costs: Costs) -> Run {
        simulate_on(policy, refresh, phase, seconds, costs, false)
    }

    /// [`simulate`] on a variable-refresh display when `vrr`: a frame shows as soon as it's
    /// ready (its flip latched), at most `refresh` often.
    fn simulate_on(
        policy: Policy,
        refresh: Duration,
        phase: f64,
        seconds: f64,
        mut costs: Costs,
        vrr: bool,
    ) -> Run {
        let t0 = Instant::now();
        let grid = Grid {
            phase: t0 + ms(phase),
            period: refresh,
        };
        let mut s = Scheduler::new(TICK, DEFAULT_MARGIN, t0);
        let mut now = t0;
        let mut ticks = Vec::new();
        let mut shown: Vec<(Instant, Instant)> = Vec::new();
        let mut replaced = 0;
        while secs(t0, now) < seconds {
            let p = s.plan(now, policy, Some(grid));
            // The loop wakes at the start (a fake clock: precisely).
            now = now.max(p.start);
            let start = now;
            s.ran(&p);
            let ready = start + costs.next();
            if p.render {
                s.ready(start, p.target, ready, Some(grid));
                let at = if vrr {
                    (ready + LATCH).max(shown.last().map_or(t0, |l| l.1 + refresh))
                } else {
                    grid.at_or_after(ready + LATCH)
                };
                if shown.last().is_some_and(|l| l.1 == at) {
                    shown.pop();
                    replaced += 1;
                }
                shown.push((start, at));
            }
            ticks.push((p.due, start, p.render));
            // The next tick can't start before this one's frame is presented.
            now = now.max(ready);
        }
        Run {
            ticks,
            shown,
            replaced,
            counts: s.counts,
            t0,
            margin: s.lead.margin(),
        }
    }

    fn mean_latency(r: &Run) -> f64 {
        let v: Vec<f64> = r.shown.iter().map(|(i, d)| secs(*i, *d) * 1000.0).collect();
        v.iter().sum::<f64>() / v.len() as f64
    }

    #[test]
    fn timings_parse_and_name_themselves() {
        for (t, _) in Timing::CHOICES {
            assert_eq!(Timing::parse(t.key()), Ok(t));
        }
        assert_eq!(Timing::parse("off"), Ok(Timing::Timer));
        assert!(Timing::parse("sometimes").is_err());
        assert_eq!(Timing::default(), Timing::Auto);
    }

    #[test]
    fn policies_follow_the_display() {
        let g = |hz: f64| {
            Some(Grid {
                phase: Instant::now(),
                period: Duration::from_secs_f64(1.0 / hz),
            })
        };
        // A multiple of the ticks' rate aligns even when the display might wait for frames.
        for hz in [60.0, 59.94, 60.05, 120.0, 119.88, 240.0] {
            assert_eq!(
                Timing::Auto.policy(g(hz), false, TICK, None),
                Policy::Aligned,
                "{hz}"
            );
        }
        for hz in [144.0, 143.998, 165.0, 75.0, 50.0] {
            assert_eq!(
                Timing::Auto.policy(g(hz), false, TICK, None),
                Policy::Cadence,
                "{hz}"
            );
            assert_eq!(
                Timing::Refresh.policy(g(hz), false, TICK, None),
                Policy::Aligned
            );
        }
        assert_eq!(
            Timing::Refresh.policy(None, false, TICK, None),
            Policy::Cadence
        );
        assert_eq!(
            Timing::Refresh.policy(g(60.0), true, TICK, None),
            Policy::Cadence
        );
        assert_eq!(
            Timing::Vrr.policy(g(60.0), false, TICK, None),
            Policy::Cadence
        );
        assert_eq!(
            Timing::Timer.policy(g(60.0), false, TICK, None),
            Policy::Timer
        );
        // A measured answer decides `auto` whatever the rate; the explicit choices keep theirs.
        for hz in [60.0, 144.0, 165.0, 240.0] {
            assert_eq!(
                Timing::Auto.policy(g(hz), false, TICK, Some(false)),
                Policy::Aligned,
                "{hz} Hz measured fixed"
            );
            assert_eq!(
                Timing::Auto.policy(g(hz), false, TICK, Some(true)),
                Policy::Cadence,
                "{hz} Hz measured variable"
            );
            assert!(Timing::Auto.waits(g(hz), false, TICK, Some(false)));
            assert!(!Timing::Auto.waits(g(hz), false, TICK, Some(true)));
            assert_eq!(
                Timing::Refresh.policy(g(hz), false, TICK, Some(true)),
                Policy::Aligned
            );
            assert_eq!(
                Timing::Vrr.policy(g(hz), false, TICK, Some(false)),
                Policy::Cadence
            );
        }
        assert_eq!(
            Timing::Auto.policy(g(144.0), true, TICK, Some(false)),
            Policy::Cadence,
            "presenting at once never aligns"
        );
        assert!(!Timing::Auto.waits(None, false, TICK, Some(false)));
    }

    #[test]
    fn the_grid_finds_the_next_refresh_either_side_of_its_phase() {
        let t0 = Instant::now() + Duration::from_secs(10);
        let g = Grid {
            phase: t0,
            period: ms(10.0),
        };
        assert_eq!(g.at_or_after(t0), t0);
        assert_eq!(g.at_or_after(t0 + ms(0.001)), t0 + ms(10.0));
        assert_eq!(g.at_or_after(t0 + ms(25.0)), t0 + ms(30.0));
        assert_eq!(g.at_or_after(t0 - ms(25.0)), t0 - ms(20.0));
        assert_eq!(g.at_or_after(t0 - ms(30.0)), t0 - ms(30.0));
    }

    #[test]
    fn a_frame_shows_at_its_refresh_if_ready_in_time() {
        let t0 = Instant::now();
        let g = Grid {
            phase: t0,
            period: ms(10.0),
        };
        // A target read off an earlier grid, a few microseconds from this one's refresh.
        let target = t0 + ms(20.0) - Duration::from_micros(5);
        assert_eq!(shown_at(g, target, t0 + ms(15.0)), target);
        assert_eq!(shown_at(g, target, t0 + ms(19.8)), t0 + ms(30.0));
        assert_eq!(shown_at(g, target, t0 + ms(31.0)), t0 + ms(40.0));
    }

    /// A missed refresh's lateness in whole refreshes, from a target a little off the grid;
    /// without the refreshes, one refresh when not ready a latch before the target.
    #[test]
    fn a_miss_is_late_by_whole_refreshes() {
        let t0 = Instant::now();
        let p = ms(10.0);
        let g = Some(Grid {
            phase: t0,
            period: p,
        });
        let target = t0 + ms(20.0) - Duration::from_micros(5);
        assert_eq!(missed_by(g, target, t0 + ms(15.0), p), None);
        assert_eq!(missed_by(g, target, t0 + ms(19.8), p), Some(p));
        assert_eq!(missed_by(g, target, t0 + ms(31.0), p), Some(p * 2));
        // A target a little after the grid's refresh: 19.995 ms to the refresh shown is two.
        let target = t0 + ms(20.0) + Duration::from_micros(5);
        assert_eq!(missed_by(g, target, t0 + ms(31.0), p), Some(p * 2));
        let target = t0 + ms(20.0);
        assert_eq!(missed_by(None, target, t0 + ms(19.0), ms(7.0)), None);
        assert_eq!(
            missed_by(None, target, t0 + ms(19.8), ms(7.0)),
            Some(ms(7.0))
        );
    }

    #[test]
    fn the_lead_is_the_percentile_and_the_margin() {
        let mut l = Lead::new(ms(1.0), ms(8.0));
        assert_eq!(l.get(), ms(9.0));
        for i in 0..200 {
            l.add(ms(if i % 60 == 59 { 9.0 } else { 3.0 }));
        }
        // Three in 200 at 9 ms: the 99th percentile is the 198th, 9 ms.
        assert_eq!(l.percentile(), Some(ms(9.0)));
        for _ in 0..WINDOW {
            l.add(ms(9.0));
        }
        assert_eq!(l.percentile(), Some(ms(9.0)));
        for _ in 0..WINDOW {
            l.add(ms(3.0));
        }
        // The spikes left the window.
        assert_eq!(l.get(), ms(4.0));
        assert!(l.percentile().is_some());
    }

    #[test]
    fn aligning_pays_when_the_lead_is_under_the_average_wait() {
        let mut l = Lead::new(ms(1.0), ms(8.0));
        assert!(l.pays(ms(1000.0 / 240.0), false));
        for i in 0..100 {
            l.add(ms(if i % 10 == 0 { 9.0 } else { 6.0 }));
        }
        // Lead 9 + 1 = 10 ms against 6 ms and half a refresh.
        assert!(l.pays(ms(1000.0 / 60.0), false));
        assert!(!l.pays(ms(1000.0 / 144.0), false));
        assert!(!l.pays(ms(1000.0 / 240.0), true));
        // 120 Hz: 10 against 10.17, within the hysteresis: it keeps the choice it has.
        assert!(l.pays(ms(1000.0 / 120.0), true));
        assert!(!l.pays(ms(1000.0 / 120.0), false));
    }

    /// What measured misses add to the lead counts against waiting for a refresh too: a frame
    /// started at its due time needs it as much. At 60 Hz, costs of 4 to 11 ms (lead 11 + 1 ms,
    /// against 4 ms and half a refresh, within the hysteresis) keep the choice they have with
    /// 2 ms added as without.
    #[test]
    fn measured_misses_count_on_both_sides_of_aligning() {
        let mut l = Lead::new(ms(1.0), ms(8.0));
        for i in 0..100 {
            l.add(ms(if i % 10 == 0 { 11.0 } else { 4.0 }));
        }
        let sixty = ms(1000.0 / 60.0);
        assert!(l.pays(sixty, true) && !l.pays(sixty, false));
        for _ in 0..4 {
            for i in 0..WIDEN_EVERY {
                l.shown(i < 3);
            }
        }
        assert_eq!(l.screen(), ms(2.0));
        assert!(l.pays(sixty, true) && !l.pays(sixty, false));
    }

    #[test]
    fn misses_widen_the_margin_and_runs_on_time_narrow_it_slowly() {
        let mut l = Lead::new(ms(1.0), ms(8.0));
        // Not before the costs are measured.
        l.missed();
        assert_eq!(l.margin(), ms(1.0));
        for _ in 0..WARM_UP {
            l.add(ms(3.0));
        }
        for _ in 0..WIDEN_EVERY {
            l.met();
        }
        // A run of misses widens once.
        for _ in 0..10 {
            l.missed();
        }
        assert_eq!(l.margin(), ms(2.0));
        for _ in 0..WIDEN_EVERY {
            l.missed();
        }
        assert_eq!(l.margin(), ms(3.0));
        for _ in 0..WIDEN_EVERY * 20 {
            l.missed();
        }
        assert_eq!(l.margin(), MAX_MARGIN);
        for _ in 0..NARROW_AFTER - 1 {
            l.met();
        }
        assert_eq!(l.margin(), MAX_MARGIN);
        l.met();
        assert_eq!(l.margin(), MAX_MARGIN - NARROW_STEP);
        for _ in 0..NARROW_AFTER * 100 {
            l.met();
        }
        assert_eq!(l.margin(), ms(1.0));
    }

    /// Aligned at 60 Hz: each tick starts its lead before a refresh, and its frame shows at
    /// that refresh, so input read to refresh is the lead, every tick.
    #[test]
    fn aligned_ticks_finish_just_before_their_refresh() {
        let r = simulate(
            Policy::Aligned,
            TICK,
            5.3,
            10.0,
            Costs::new(4.0, 1.0, 0, 0.0),
        );
        let settled = &r.shown[r.shown.len() / 2..];
        for (read, shown) in settled {
            let l = secs(*read, *shown) * 1000.0;
            // The costs' 99th percentile (under 5 ms) plus the 1 ms margin.
            assert!((4.9..=6.1).contains(&l), "input to refresh {l} ms");
        }
        assert_eq!(r.counts.missed, 0);
        assert_eq!(r.margin, DEFAULT_MARGIN);
    }

    /// Against the fixed timer on the same simulated displays: the latency drops by about half
    /// a refresh on average, and never a skipped refresh.
    #[test]
    fn aligned_ticks_beat_the_timer() {
        for (hz, phase) in [(60.0, 3.1), (59.94, 11.0), (144.0, 2.0), (120.0, 7.5)] {
            let refresh = Duration::from_secs_f64(1.0 / hz);
            let costs = || Costs::new(4.0, 1.5, 0, 0.0);
            let timer = simulate(Policy::Timer, refresh, phase, 20.0, costs());
            let jit = simulate(Policy::Aligned, refresh, phase, 20.0, costs());
            let (t, j) = (mean_latency(&timer), mean_latency(&jit));
            assert!(j < t, "{hz} Hz: just in time {j:.2} ms, timer {t:.2} ms");
            assert!(j < 7.0, "{hz} Hz: {j:.2} ms");
        }
    }

    /// Input read to refresh, simulated against displays that wait for refreshes (FIFO or
    /// mailbox at a fixed rate), the fixed timer at eight phases against the refreshes and
    /// aligned ticks, for a quiet machine's costs (4 to 5.5 ms) and a busy one's (as measured
    /// here beside other agents' builds: 7.5 to 11.5 ms, a 6 ms spike every 50th): mean, 99th
    /// percentile, refreshes missed and ticks unshown, printed with `--nocapture`. Aligned
    /// beats the timer at 60 Hz on both; at 144 Hz only where the costs spread less than half
    /// a refresh, which is why the automatic choice checks ([`Lead::pays`]).
    #[test]
    fn simulated_latencies() {
        let quiet = || Costs::new(4.0, 1.5, 0, 0.0);
        let busy = || Costs::new(7.5, 4.0, 50, 6.0);
        for (hz, name, costs) in [
            (60.0, "quiet", &quiet as &dyn Fn() -> Costs),
            (60.0, "busy", &busy),
            (59.94, "busy", &busy),
            (120.0, "quiet", &quiet),
            (144.0, "quiet", &quiet),
            (144.0, "busy", &busy),
        ] {
            let refresh = Duration::from_secs_f64(1.0 / hz);
            let mut row = Vec::new();
            for policy in [Policy::Timer, Policy::Aligned] {
                let mut lat = Vec::new();
                let (mut missed, mut unshown) = (0, 0);
                for k in 0..8 {
                    let phase = refresh.as_secs_f64() * 1000.0 * f64::from(k) / 8.0;
                    let r = simulate(policy, refresh, phase, 30.0, costs());
                    lat.extend(
                        r.shown[r.shown.len() / 10..]
                            .iter()
                            .map(|(i, d)| secs(*i, *d) * 1000.0),
                    );
                    missed += r.counts.missed;
                    unshown += r.counts.unshown;
                }
                lat.sort_by(f64::total_cmp);
                let mean = lat.iter().sum::<f64>() / lat.len() as f64;
                let p99 = lat[(lat.len() as f64 * 0.99) as usize];
                row.push((mean, p99, missed, unshown));
            }
            let ((tm, tp, _, _), (jm, jp, jmiss, jun)) = (row[0], row[1]);
            eprintln!(
                "{hz} Hz, {name}: timer mean {tm:.2} ms, p99 {tp:.2}; aligned mean {jm:.2} ms, p99 {jp:.2}, {jmiss} refreshes missed, {jun} ticks unshown (8 x 30 s)"
            );
            if hz < 61.0 {
                assert!(
                    jm < tm,
                    "{hz} Hz {name}: aligned {jm:.2} ms, timer {tm:.2} ms"
                );
            }
        }
    }

    /// The presentation feedback's times from simulated displays decide `auto`: frames shown on
    /// a fixed display's refreshes measure fixed, and `auto` then aligns even at 144 Hz, which
    /// isn't a multiple of the ticks' rate, cutting input to refresh against the ticks' cadence;
    /// frames shown as they come measure variable, and `auto` runs at the cadence even at 60 Hz,
    /// where unmeasured it would align.
    #[test]
    fn measured_displays_choose_auto_s_policy() {
        let quiet = || Costs::new(4.0, 1.5, 0, 0.0);
        let busy = || Costs::new(7.5, 4.0, 50, 6.0);
        for (hz, vrr, name, costs) in [
            (60.0, false, "quiet", &quiet as &dyn Fn() -> Costs),
            (120.0, false, "quiet", &quiet),
            (144.0, false, "quiet", &quiet),
            (144.0, false, "busy", &busy),
            (144.0, true, "quiet", &quiet),
            (60.0, true, "busy", &busy),
            (120.0, true, "busy", &busy),
        ] {
            let refresh = Duration::from_secs_f64(1.0 / hz);
            // Measured under the policy `auto` starts with before an answer.
            let grid = Some(Grid {
                phase: Instant::now(),
                period: refresh,
            });
            let start = Timing::Auto.policy(grid, false, TICK, None);
            let r = simulate_on(start, refresh, 2.3, 10.0, costs(), vrr);
            let mut v = crate::feedback::Vrr::default();
            v.set_period(Some(refresh));
            for (_, at) in &r.shown {
                v.add(*at);
            }
            let what = format!("{hz} Hz, vrr {vrr}, {name}: spread {:?}", v.spread());
            assert_eq!(v.answer(), Some(vrr), "{what}");
            let chosen = Timing::Auto.policy(grid, false, TICK, v.answer());
            assert_eq!(
                chosen,
                if vrr {
                    Policy::Cadence
                } else {
                    Policy::Aligned
                },
                "{what}"
            );
            if !vrr && name == "quiet" {
                let aligned = mean_latency(&simulate(Policy::Aligned, refresh, 2.3, 20.0, costs()));
                let cadence = mean_latency(&simulate(Policy::Cadence, refresh, 2.3, 20.0, costs()));
                assert!(
                    aligned < cadence,
                    "{what}: aligned {aligned:.2} ms, cadence {cadence:.2} ms"
                );
            }
        }
    }

    /// A simulated display whose compositor needs each frame `deadline` (at `t` seconds in)
    /// before the refresh that shows it, beyond the flip's latch, and shows frames in order, one
    /// a refresh, as GNOME's did on the worker: a frame shows at the first refresh it's ready for,
    /// and not before the refresh after the frame before it's. The frames numbered in `hiccups`
    /// show a refresh later still (the compositor busy elsewhere).
    struct Compositor {
        grid: Grid,
        deadline: fn(f64) -> Duration,
        hiccups: Vec<u64>,
        last: Option<Instant>,
    }

    impl Compositor {
        fn show(&mut self, n: u64, ready: Instant, t: f64) -> Instant {
            let mut at = self.grid.at_or_after(ready + LATCH + (self.deadline)(t));
            if let Some(l) = self.last {
                at = at.max(l + self.grid.period);
            }
            if self.hiccups.contains(&n) {
                at += self.grid.period;
            }
            self.last = Some(at);
            at
        }
    }

    /// What a run against a [`Compositor`] gave.
    struct Measured {
        /// Each frame's (start, refresh meant for, refresh shown at).
        frames: Vec<(Instant, Instant, Instant)>,
        /// What measured misses added to the lead, after each tick: (seconds in, added).
        screen: Vec<(f64, Duration)>,
        counts: Counts,
        t0: Instant,
        period: Duration,
    }

    impl Measured {
        fn late(&self, from: f64, to: f64) -> (usize, usize) {
            let p = self.period / 2;
            let v: Vec<_> = self
                .frames
                .iter()
                .filter(|f| (from..to).contains(&secs(self.t0, f.0)))
                .collect();
            (v.iter().filter(|f| f.2 > f.1 + p).count(), v.len())
        }

        fn screen_at(&self, t: f64) -> Duration {
            self.screen
                .iter()
                .take_while(|s| s.0 <= t)
                .last()
                .map_or(Duration::ZERO, |s| s.1)
        }
    }

    /// Runs `seconds` of aligned ticks at 60 Hz against `comp`, each tick's frame costing what
    /// `costs` gives; when `feedback`, the times frames showed at come back once they've shown
    /// (as Wayland's presentation feedback does) through [`OnScreen`] to the scheduler.
    fn simulate_measured(
        seconds: f64,
        mut costs: Costs,
        mut comp: Compositor,
        feedback: bool,
    ) -> Measured {
        let t0 = comp.grid.phase;
        let period = comp.grid.period;
        let mut s = Scheduler::new(TICK, DEFAULT_MARGIN, t0);
        let mut on = OnScreen::default();
        let mut pending: VecDeque<(u64, Instant)> = VecDeque::new();
        let (mut frames, mut screen) = (Vec::new(), Vec::new());
        let mut n = 0;
        let mut now = t0;
        while secs(t0, now) < seconds {
            // The times of frames shown before the tick starts come in while it waits.
            let p = loop {
                let p = s.plan(now, Policy::Aligned, Some(comp.grid));
                match pending.front() {
                    Some(&(k, at)) if at <= p.start => {
                        pending.pop_front();
                        now = now.max(at);
                        if feedback && let Some(v) = on.displayed(k, at, period) {
                            match v {
                                Verdict::OnTime { .. } => s.lead.shown(false),
                                Verdict::Late { by, blame, .. } => s.shown_late(by, blame),
                            }
                        }
                    }
                    _ => break p,
                }
            };
            now = now.max(p.start);
            let start = now;
            s.ran(&p);
            let ready = start + costs.next();
            if p.render {
                n += 1;
                let target = p.target.expect("aligned");
                on.sent(n, target, false);
                if let Some(m) = s.ready(start, p.target, ready, Some(comp.grid)) {
                    assert_eq!(on.ready(n, m.then_some(period)), None, "the schedule's own");
                }
                let at = comp.show(n, ready, secs(t0, ready));
                pending.push_back((n, at));
                frames.push((start, target, at));
            }
            now = now.max(ready);
            screen.push((secs(t0, now), s.lead.screen()));
        }
        Measured {
            frames,
            screen,
            counts: s.counts,
            t0,
            period,
        }
    }

    fn compositor(deadline: fn(f64) -> Duration, hiccups: Vec<u64>) -> Compositor {
        Compositor {
            grid: Grid {
                phase: Instant::now(),
                period: TICK,
            },
            deadline,
            hiccups,
            last: None,
        }
    }

    /// A compositor needing frames 2.5 ms before their refresh: estimated from the GPU alone,
    /// nearly every frame shows a refresh late (each queued behind the one before); measured,
    /// the late frames drain and widen the lead until at most 1% show late, and the lead grows
    /// by no more than the deadline's worth.
    #[test]
    fn a_compositor_deadline_widens_the_lead_until_frames_show_on_time() {
        let deadline = |_| Duration::from_micros(2500);
        let costs = || Costs::new(4.0, 1.5, 0, 0.0);
        let without = simulate_measured(60.0, costs(), compositor(deadline, vec![]), false);
        let (late, all) = without.late(40.0, 60.0);
        assert!(late * 2 > all, "estimated: {late} of {all} late");
        assert_eq!(without.screen_at(60.0), Duration::ZERO);
        let with = simulate_measured(60.0, costs(), compositor(deadline, vec![]), true);
        let (late, all) = with.late(40.0, 60.0);
        let added = with.screen_at(60.0);
        eprintln!(
            "2.5 ms compositor deadline, last 20 s: estimated {} of {} late; measured {late} of {all} late, {:.2} ms added, {:?}",
            without.late(40.0, 60.0).0,
            without.late(40.0, 60.0).1,
            added.as_secs_f64() * 1000.0,
            with.counts
        );
        assert!(late * 100 <= all, "measured: {late} of {all} late");
        assert!(
            added >= ms(1.0) && added <= ms(2.5) + SCREEN_STEP,
            "measured: {added:?} added"
        );
        assert!(with.counts.late_shown > 0 && with.counts.drained >= with.counts.late_shown);
        assert_eq!(with.counts.missed, 0, "the GPU never missed");
    }

    /// No compositor deadline and no hiccups: the measured times change nothing, with the GPU's
    /// own misses (spikes) and without, at 60 Hz: every tick starts as without them, and nothing
    /// is added to the lead.
    #[test]
    fn no_measured_misses_leave_the_lead_as_it_was() {
        for costs in [
            || Costs::new(4.0, 1.5, 0, 0.0),
            || Costs::new(3.0, 2.0, 97, 9.0),
        ] {
            let none = |_| Duration::ZERO;
            let without = simulate_measured(60.0, costs(), compositor(none, vec![]), false);
            let with = simulate_measured(60.0, costs(), compositor(none, vec![]), true);
            let starts = |m: &Measured| {
                m.frames
                    .iter()
                    .map(|f| nanos_between(m.t0, f.0))
                    .collect::<Vec<_>>()
            };
            assert_eq!(starts(&with), starts(&without));
            assert_eq!(with.counts, without.counts);
            assert!(with.screen.iter().all(|s| s.1.is_zero()));
            assert_eq!((with.counts.drained, with.counts.late_shown), (0, 0));
        }
    }

    /// The compositor's deadline goes after 30 seconds (3 ms, then none): what the measured
    /// misses added comes off again, back to nothing.
    #[test]
    fn the_lead_returns_when_measured_misses_stop() {
        let deadline = |t: f64| {
            if t < 30.0 {
                Duration::from_millis(3)
            } else {
                Duration::ZERO
            }
        };
        let m = simulate_measured(
            250.0,
            Costs::new(4.0, 1.5, 0, 0.0),
            compositor(deadline, vec![]),
            true,
        );
        assert!(m.screen_at(30.0) >= ms(1.5), "{:?}", m.screen_at(30.0));
        assert_eq!(m.screen_at(250.0), Duration::ZERO);
        let (late, _) = m.late(31.0, 250.0);
        assert_eq!(late, 0);
    }

    /// A frame the compositor shows a refresh late (busy elsewhere) keeps every frame after it
    /// a refresh late, queued behind it, until a refresh no frame is meant for: estimated, at
    /// 60 Hz that never comes. Measured, one refresh is left empty and the frames after show on
    /// time again; two such frames aren't too many, so nothing is added to the lead.
    #[test]
    fn a_frame_shown_late_doesnt_keep_the_frames_after_it_late() {
        let none = |_| Duration::ZERO;
        let costs = || Costs::new(4.0, 1.5, 0, 0.0);
        let without = simulate_measured(60.0, costs(), compositor(none, vec![300, 1500]), false);
        let (late, all) = without.late(0.0, 60.0);
        assert!(late > all * 9 / 10, "estimated: {late} of {all} late");
        let with = simulate_measured(60.0, costs(), compositor(none, vec![300, 1500]), true);
        let (late, _) = with.late(0.0, 60.0);
        assert!(late <= 2 * 3, "measured: {late} late");
        assert_eq!((with.counts.drained, with.counts.late_shown), (2, 2));
        assert!(with.screen.iter().all(|s| s.1.is_zero()));
    }

    /// What a frame's measured time says: on time; late (the next refresh moves on, the frames
    /// queued behind it say nothing); a frame the GPU missed with one a tick says nothing (the
    /// schedule took its refresh already), with the frames' own schedule it drains on the
    /// estimate, when the GPU's time comes, measured or not, but isn't the display's miss, and
    /// its measured time says nothing more; frames whose times never came are passed over.
    #[test]
    fn measured_times_say_what_they_mean() {
        let t0 = Instant::now();
        let p = ms(10.0);
        let mut on = OnScreen::default();
        for n in 1..=4 {
            on.sent(n, t0 + p * n as u32, false);
            assert_eq!(on.ready(n, None), None);
        }
        assert_eq!(
            on.displayed(1, t0 + p + ms(0.01), p),
            Some(Verdict::OnTime { paced: false })
        );
        assert_eq!(
            on.displayed(2, t0 + p * 3, p),
            Some(Verdict::Late {
                by: p,
                paced: false,
                blame: true
            })
        );
        // 3 and 4 were presented before 2's time came: queued behind it.
        assert_eq!(on.displayed(3, t0 + p * 4, p), None);
        assert_eq!(on.displayed(4, t0 + p * 5, p), None);
        on.sent(5, t0 + p * 6, false);
        assert_eq!(on.ready(5, Some(p)), None, "the schedule's own");
        assert_eq!(on.displayed(5, t0 + p * 8, p), None, "the schedule took it");
        let drains = |by| {
            Some(Verdict::Late {
                by,
                paced: true,
                blame: false,
            })
        };
        on.sent(6, t0 + p * 9, true);
        assert_eq!(on.ready(6, Some(p)), drains(p));
        assert_eq!(
            on.displayed(6, t0 + p * 9, p),
            None,
            "the estimate was wrong"
        );
        on.sent(7, t0 + p * 10, true);
        assert_eq!(on.ready(7, Some(p * 2)), drains(p * 2));
        assert_eq!(
            on.displayed(7, t0 + p * 12 + ms(1.0), p),
            None,
            "answered by the estimate"
        );
        // A paced miss presented behind a late one already answered: queued, nothing more.
        on.sent(8, t0 + p * 13, true);
        on.sent(9, t0 + p * 14, true);
        assert_eq!(on.ready(8, Some(p)), drains(p));
        assert_eq!(on.ready(9, Some(p)), None, "queued behind 8");
        assert_eq!(on.displayed(9, t0 + p * 16, p), None);
        for n in 10..=11 {
            on.sent(n, t0 + p * (n as u32 + 7), true);
        }
        // 10's time never came; 11's GPU time hasn't either.
        assert_eq!(
            on.displayed(11, t0 + p * 18, p),
            Some(Verdict::OnTime { paced: true })
        );
        let mut c = Counts::default();
        c.shown_late(true);
        c.shown_late(false);
        assert_eq!((c.late_shown, c.drained), (1, 2));
    }

    #[test]
    fn deferred_displayed_waits_for_late_gpu_status_before_blaming_display() {
        let t0 = Instant::now();
        let p = Duration::from_nanos(16_666_667);
        let mut on = OnScreen::default();
        on.sent(1, t0 + p, true);
        let s1 = on.defer_displayed(1).expect("sent entry 1");
        // Submit present 2 AFTER present 1 was deferred: resolving present 1 late must drain only
        // up to newest at defer time (1), never suppressing present 2.
        on.sent(2, t0 + p * 3, true);
        assert_eq!(
            on.resolve_deferred(s1, t0 + p * 2, p, DeferredGpu::Missed),
            Some(Verdict::Late {
                by: p,
                paced: true,
                blame: false,
            })
        );

        let s2 = on.defer_displayed(2).expect("sent entry 2");
        assert_eq!(
            on.resolve_deferred(s2, t0 + p * 4, p, DeferredGpu::Met),
            Some(Verdict::Late {
                by: p,
                paced: true,
                blame: true,
            })
        );
    }

    /// The lead's measured part: nothing before the costs are measured; one-off late frames
    /// add nothing; more than 1% in a second's frames add a step, at most once a second, up to
    /// the most; ten seconds at 1% or fewer take a smaller step off, back to nothing.
    #[test]
    fn measured_misses_widen_the_lead_and_frames_on_time_narrow_it() {
        let mut l = Lead::new(ms(1.0), ms(8.0));
        for _ in 0..100 {
            l.shown(true);
        }
        assert_eq!(l.screen(), Duration::ZERO, "not before the costs");
        for _ in 0..WARM_UP {
            l.add(ms(3.0));
        }
        let lead = l.get();
        // Two in ten seconds' frames, one in the first second: one-offs.
        for i in 0..NARROW_AFTER {
            l.shown(i == 7 || i == 30);
        }
        assert_eq!(l.screen(), Duration::ZERO);
        // Three late in the first 59: a step at the 60th, and none until the next 60.
        for i in 0..WIDEN_EVERY {
            l.shown(i < 3);
        }
        assert_eq!(l.screen(), SCREEN_STEP);
        assert_eq!(l.get(), lead + SCREEN_STEP);
        for _ in 0..WIDEN_EVERY - 1 {
            l.shown(true);
        }
        assert_eq!(l.screen(), SCREEN_STEP);
        l.shown(true);
        assert_eq!(l.screen(), SCREEN_STEP * 2);
        for _ in 0..WIDEN_EVERY * 100 {
            l.shown(true);
        }
        assert_eq!(l.screen(), MAX_SCREEN);
        // 1% late is the percentile's: ten seconds of it narrow.
        for i in 0..NARROW_AFTER {
            l.shown(i % 100 == 99);
        }
        assert_eq!(l.screen(), MAX_SCREEN - NARROW_STEP);
        for _ in 0..NARROW_AFTER * 100 {
            l.shown(false);
        }
        assert_eq!(l.screen(), Duration::ZERO);
        assert_eq!(l.get(), lead);
    }

    /// Ticks stay one for one with Melee's clock over minutes, whatever the display's rate,
    /// with spikes that miss refreshes: none skipped or doubled, each in its slot.
    #[test]
    fn ticks_keep_melee_s_clock() {
        for hz in [60.0, 59.94, 60.05, 144.0, 143.998, 50.0, 240.0] {
            for policy in [Policy::Aligned, Policy::Cadence, Policy::Timer] {
                let refresh = Duration::from_secs_f64(1.0 / hz);
                let seconds = 300.0;
                let r = simulate(policy, refresh, 1.7, seconds, Costs::new(3.0, 2.0, 97, 9.0));
                let n = r.ticks.len() as f64;
                assert!(
                    (n - seconds * 60.0).abs() <= 2.0,
                    "{hz} Hz {policy:?}: {n} ticks in {seconds} s"
                );
                for (k, &(due, start, _)) in r.ticks.iter().enumerate() {
                    // Tick k is due at k ticks of Melee's clock, starts no earlier, and before
                    // the next is due.
                    let want = r.t0 + TICK * k as u32;
                    assert!(nanos_between(want, due).abs() <= 1, "{hz} Hz tick {k}");
                    assert!(start >= due && start < due + TICK, "{hz} Hz tick {k}");
                }
                assert_eq!(r.counts.stalls, 0);
            }
        }
    }

    /// A late frame shows a refresh late, and the next tick's frame takes a later refresh, never
    /// the same one: frames reach the screen in order, one a refresh at most.
    #[test]
    fn a_missed_refresh_makes_one_late_frame() {
        for hz in [60.0, 59.94, 144.0] {
            let refresh = Duration::from_secs_f64(1.0 / hz);
            let r = simulate(
                Policy::Aligned,
                refresh,
                0.4,
                60.0,
                Costs::new(3.0, 1.0, 211, 12.0),
            );
            assert!(r.counts.missed > 0, "{hz} Hz");
            // Each spike misses at most once: the margin and the percentile take it in.
            assert!(r.counts.missed <= 3600 / 211 + 1, "{hz} Hz: {:?}", r.counts);
            // The late frame shows; no frame is meant for its refresh too.
            assert_eq!(r.replaced, 0, "{hz} Hz: two frames for one refresh");
        }
    }

    /// 59.94 Hz against 60 ticks a second: once in about 1000 ticks the display has no refresh
    /// for a tick, which runs at its due time without a frame; the frames that do show keep
    /// their lead.
    #[test]
    fn a_slower_display_leaves_a_tick_unshown_now_and_then() {
        let r = simulate(
            Policy::Aligned,
            Duration::from_secs_f64(1.0 / 59.94),
            8.0,
            100.0,
            Costs::new(4.0, 1.0, 0, 0.0),
        );
        // 6000 ticks against 5994 refreshes.
        assert!((4..=8).contains(&r.counts.unshown), "{:?}", r.counts);
        assert_eq!(r.counts.missed, 0);
        let settled = &r.shown[100..];
        assert!(settled.iter().all(|(i, d)| secs(*i, *d) < 0.0065));
    }

    /// Runs the next tick as planned at `now` (cadence) and has it take `length` of Melee's
    /// time: when it started.
    fn run(s: &mut Scheduler, now: Instant, length: f64) -> Instant {
        let p = s.plan(now, Policy::Cadence, None);
        s.ran(&p);
        s.took(ms(length), Duration::ZERO);
        p.start
    }

    /// A tick that loads a scene (1.8 s of Melee's time, then the scene loop's first frames
    /// catching up to the retrace in less than a tick each, as the trophy gallery's loads run)
    /// holds the next tick back by its length, and the ticks after keep Melee's timeline.
    #[test]
    fn a_long_tick_waits_its_length() {
        let t0 = Instant::now();
        let mut s = Scheduler::new(TICK, DEFAULT_MARGIN, t0);
        assert_eq!(run(&mut s, t0, 16.683), t0);
        assert_eq!(
            s.due(),
            t0 + TICK,
            "a tick's length strays: nothing changes"
        );
        run(&mut s, t0 + TICK, 1800.0);
        // The load's tick started a tick in: the next tick comes 1.8 s after it.
        assert_eq!(s.due(), t0 + TICK + ms(1800.0));
        assert_eq!(s.counts.long, 1);
        let mut at = s.due();
        for short in [2.0, 0.001, 0.001] {
            assert_eq!(run(&mut s, at, short), at);
            at += ms(short);
            assert_eq!(s.due(), at, "a short tick after it comes sooner");
        }
        assert_eq!(run(&mut s, at, 16.683), at);
        at += TICK;
        // A short tick away from a load (the 59.94 Hz fields' every thousandth) changes
        // nothing, as before.
        assert_eq!(run(&mut s, at, 0.251), at);
        assert_eq!(s.due(), at + TICK);
        assert_eq!(s.counts.stalls, 0);
    }

    /// Runs the next tick as planned at `now` (the fixed timer), which took `length` of Melee's
    /// time and drew `frame`, through `hold`: when it was due, how much later its load made the
    /// next tick, and the frame to present now.
    fn run_held<'a>(
        s: &mut Scheduler,
        hold: &mut Hold<&'a str>,
        now: Instant,
        length: f64,
        dry: f64,
        frame: &'a str,
    ) -> (Instant, Duration, Option<&'a str>) {
        let p = s.plan(now, Policy::Timer, None);
        s.ran(&p);
        let later = s.took(ms(length), ms(dry));
        (p.due, later, hold.tick(Some(frame), p.due, later))
    }

    /// An ordinary tick's frame shows at once. A long tick's (the scene's first, drawn after the
    /// load) shows when the load ends on Melee's clock, a tick before the next tick is due, and
    /// the frame from before the load stays on screen until then, as a console's video keeps
    /// scanning it out.
    #[test]
    fn a_long_tick_s_frame_shows_when_its_load_ends() {
        let t0 = Instant::now();
        let mut s = Scheduler::new(TICK, DEFAULT_MARGIN, t0);
        let mut hold = Hold::default();
        let (_, later, shown) = run_held(&mut s, &mut hold, t0, 16.683, 0.0, "menu");
        assert_eq!((later, shown), (Duration::ZERO, Some("menu")));
        assert_eq!(hold.until(), None);
        let (due, later, shown) = run_held(&mut s, &mut hold, t0 + TICK, 1800.0, 0.0, "select");
        assert_eq!(shown, None, "the load's frame waits");
        let shows = due + later;
        assert_eq!(shows, t0 + TICK + ms(1800.0) - TICK);
        assert_eq!(hold.until(), Some(shows));
        assert_eq!(
            s.due(),
            shows + TICK,
            "the next tick a tick after it, as after any frame"
        );
        for at in [due, due + ms(900.0), shows - ms(0.001)] {
            assert!(hold.holds(at));
            assert_eq!(
                hold.end(at),
                None,
                "the menu stays on screen through the load"
            );
        }
        assert!(!hold.holds(shows));
        assert_eq!(hold.end(shows), Some("select"));
        assert_eq!((hold.until(), hold.end(shows + TICK)), (None, None));
        let next = s.due();
        let (_, _, shown) = run_held(&mut s, &mut hold, next, 16.683, 0.0, "next");
        assert_eq!(
            shown,
            Some("next"),
            "an ordinary tick's frame at once again"
        );
        // A load whose samples came after the sound ran dry shows that much later, where the
        // music it plays on from is.
        let now = s.due();
        let (due, later, shown) = run_held(&mut s, &mut hold, now, 600.0, 40.0, "match");
        assert_eq!(shown, None);
        assert_eq!(hold.until(), Some(due + ms(600.0) - TICK + ms(40.0)));
        assert_eq!(hold.until().map(|u| u + TICK), Some(s.due()));
        // The paced frames hold through the load with no frame of Off's.
        let mut paced = Hold::<&str>::default();
        assert_eq!(paced.tick(None, due, later), None);
        assert!(paced.holds(due) && !paced.holds(due + later));
        assert_eq!(paced.end(due + later), None);
        assert_eq!(paced.until(), None);
        // A tick about to run takes a frame still held, to present first.
        assert_eq!(hold.take(), Some("match"));
        assert_eq!(hold.until(), None);
    }

    /// A long tick whose samples came after the sound ran dry (its load took the host that
    /// long) moves Melee's clock on by the dry spell too.
    #[test]
    fn a_late_long_tick_moves_the_clock_by_its_dry_spell() {
        let t0 = Instant::now();
        let mut s = Scheduler::new(TICK, DEFAULT_MARGIN, t0);
        let p = s.plan(t0, Policy::Timer, None);
        s.ran(&p);
        assert_eq!(s.took(ms(600.0), ms(40.0)), ms(600.0) - TICK + ms(40.0));
        assert_eq!(s.due(), t0 + ms(640.0));
        // A tick's length with a dry spell is a stall's, which the clock doesn't follow.
        let p = s.plan(t0 + ms(640.0), Policy::Timer, None);
        s.ran(&p);
        assert_eq!(s.took(ms(16.683), ms(30.0)), Duration::ZERO);
        assert_eq!(s.due(), t0 + ms(640.0) + TICK);
    }

    /// A stall after a long tick's wait (the host later still) puts Melee's clock back on now
    /// as before.
    #[test]
    fn a_stall_after_a_long_tick_puts_the_clock_on_now() {
        let t0 = Instant::now();
        let mut s = Scheduler::new(TICK, DEFAULT_MARGIN, t0);
        run(&mut s, t0, 500.0);
        let late = t0 + ms(500.0) + ms(200.0);
        let p = s.plan(late, Policy::Cadence, None);
        assert_eq!(p.due, late);
        assert_eq!(s.counts.stalls, 1);
    }

    #[test]
    fn a_stall_puts_melee_s_clock_back_on_now() {
        let t0 = Instant::now();
        let mut s = Scheduler::new(TICK, DEFAULT_MARGIN, t0);
        let p = s.plan(t0, Policy::Cadence, None);
        assert_eq!(p.start, t0);
        s.ran(&p);
        let late = t0 + ms(200.0);
        let p = s.plan(late, Policy::Cadence, None);
        assert_eq!((p.due, p.render), (late, true));
        assert_eq!(s.counts.stalls, 1);
        // Two ticks behind but not a stall: they run at once, the first without its frame.
        s.ran(&p);
        let p = s.plan(late + TICK * 3, Policy::Cadence, None);
        assert_eq!((p.due, p.render), (late + TICK, false));
    }

    #[test]
    fn ticks_go_just_before_the_frames_that_show_them() {
        let t0 = Instant::now();
        let mut s = Scheduler::new(TICK, DEFAULT_MARGIN, t0);
        for _ in 0..WARM_UP {
            s.lead.add(ms(1.0));
        }
        // Frames every 6.94 ms from 3 ms: the first at least 2 ms (1 + 1) after the due time is
        // at 3 ms, so the tick starts at 1 ms.
        let frame = ms(1000.0 / 144.0);
        let p = s.plan_before_frames(t0, Policy::Cadence, t0 + ms(3.0), frame);
        assert_eq!((p.start, p.target), (t0 + ms(1.0), Some(t0 + ms(3.0))));
        s.ran(&p);
        // The next is due at 16.67: its frame is the one at 3 + 3 * 6.94 = 23.8 ms.
        let p = s.plan_before_frames(t0 + ms(2.0), Policy::Cadence, t0 + ms(3.0) + frame, frame);
        let f = t0 + ms(3.0) + frame * 3;
        assert!(nanos_between(f, p.target.unwrap()).abs() < 1000);
        assert!(nanos_between(f - ms(2.0), p.start).abs() < 1000);
        // The old timer runs it at its due time.
        let p = s.plan_before_frames(t0 + ms(2.0), Policy::Timer, t0 + ms(3.0) + frame, frame);
        assert_eq!(p.start, p.due);
    }

    #[test]
    fn shown_late_caps_multi_second_stall_delay() {
        let t0 = Instant::now();
        let mut s = Scheduler::new(TICK, DEFAULT_MARGIN, t0);
        let grid = Grid {
            phase: t0,
            period: TICK,
        };
        let p = s.plan(t0, Policy::Aligned, Some(grid));
        s.ran(&p);
        let before = s.last_slot.expect("last_slot set after aligned tick");
        s.shown_late(Duration::from_secs(10), true);
        assert_eq!(s.last_slot, Some(before + TICK * 4));
    }

    #[test]
    fn plan_before_frames_never_targets_refresh_before_next_frame() {
        let t0 = Instant::now();
        let mut s = Scheduler::new(TICK, DEFAULT_MARGIN, t0);
        for _ in 0..WARM_UP {
            s.lead.add(ms(1.0));
        }
        // Presentation feedback advanced `next_frame` two refreshes past `due + lead` (e.g.
        // 144 Hz refresh = 6.94 ms; `due + lead` = 2 ms, `next_frame` = 16 ms).
        let frame = ms(1000.0 / 144.0);
        let next_frame = t0 + frame * 2;
        let p = s.plan_before_frames(t0, Policy::Cadence, next_frame, frame);
        assert!(
            p.target.is_none_or(|target| target >= next_frame),
            "planned target {:?} precedes next_frame {:?}",
            p.target,
            next_frame
        );
        // When `next_frame` is still within the tick window (`start < next_due`), it targets
        // `next_frame` itself rather than an already-skipped refresh before `next_frame`.
        assert_eq!(p.target, Some(next_frame));
    }

    #[test]
    fn pending_displays_preserve_present_order_when_batched_late_callbacks_arrive() {
        let t0 = Instant::now();
        let period = ms(1000.0 / 60.0);
        let mut on_screen = OnScreen::default();
        let mut pending = PendingDisplays::default();

        // Present 40, 41, 42 one refresh apart; each notification arrives before the next present.
        on_screen.sent(40, t0, true);
        let d40 = on_screen.defer_displayed(40).unwrap();
        pending.push(d40, t0, period, None, t0);

        on_screen.sent(41, t0 + period, true);
        let d41 = on_screen.defer_displayed(41).unwrap();
        pending.push(
            d41,
            t0 + period,
            period,
            Some(DeferredGpu::Met),
            t0 + period,
        );

        on_screen.sent(42, t0 + period * 2, true);
        let d42 = on_screen.defer_displayed(42).unwrap();
        // Frame 42 arrived 1 refresh late on screen, awaiting its own late GPU callback.
        pending.push(d42, t0 + period * 3, period, None, t0 + period * 3);

        // Both late GPU callbacks (40 and 42) arrive in the same batch before draining.
        pending.mark_gpu(40, DeferredGpu::Met);
        pending.mark_gpu(42, DeferredGpu::Met);
        let mut emitted = Vec::new();
        pending.drain(
            &mut on_screen,
            t0 + period * 3,
            false,
            |n, v, from_display| {
                assert!(from_display);
                emitted.push((n, v));
            },
        );

        // Verdicts must emit strictly in order 40 -> 41 -> 42; 42 being Late must NOT suppress 41.
        assert_eq!(emitted.len(), 3);
        assert_eq!(emitted[0], (40, Verdict::OnTime { paced: true }));
        assert_eq!(emitted[1], (41, Verdict::OnTime { paced: true }));
        assert!(matches!(
            emitted[2],
            (
                42,
                Verdict::Late {
                    paced: true,
                    blame: true,
                    ..
                }
            )
        ));
    }

    #[test]
    fn pending_displays_expire_missing_gpu_callback_without_blaming_display() {
        let t0 = Instant::now();
        let period = ms(1000.0 / 60.0);
        let mut on_screen = OnScreen::default();
        let mut pending = PendingDisplays::default();

        // Frame 10 arrives late on screen, but its GPU callback is permanently lost.
        on_screen.sent(10, t0, true);
        let d10 = on_screen.defer_displayed(10).unwrap();
        pending.push(d10, t0 + period, period, None, t0 + period);

        // Frame 11 arrives on time with its GPU status already known.
        on_screen.sent(11, t0 + period, true);
        let d11 = on_screen.defer_displayed(11).unwrap();
        pending.push(
            d11,
            t0 + period,
            period,
            Some(DeferredGpu::Met),
            t0 + period,
        );

        let mut emitted = Vec::new();
        // Before timeout, neither emits.
        pending.drain(&mut on_screen, t0 + ms(100.0), false, |n, v, _| {
            emitted.push((n, v))
        });
        assert!(emitted.is_empty());

        // Once the deadline expires, frame 10 resolves with `blame: false` (never falsely blaming
        // the display for an unknown GPU callback), and frame 11 drains cleanly behind it.
        pending.drain(
            &mut on_screen,
            t0 + period + PENDING_DISPLAY_TIMEOUT,
            false,
            |n, v, from_display| {
                assert!(from_display);
                emitted.push((n, v));
            },
        );
        assert_eq!(emitted.len(), 2);
        assert!(matches!(
            emitted[0],
            (
                10,
                Verdict::Late {
                    paced: true,
                    blame: false,
                    ..
                }
            )
        ));
        assert_eq!(emitted[1], (11, Verdict::OnTime { paced: true }));
    }

    #[test]
    fn newer_paced_gpu_miss_does_not_suppress_older_unresolved_display_verdict() {
        let t0 = Instant::now();
        let period = ms(1000.0 / 60.0);
        let mut on_screen = OnScreen::default();
        let mut pending = PendingDisplays::default();

        // Present 40 reaches the screen before its GPU callback arrives.
        on_screen.sent(40, t0, true);
        let d40 = on_screen.defer_displayed(40).unwrap();
        pending.push(d40, t0, period, None, t0);

        // Present 41 is sent and its GPU callback finishes late while 40 is still unresolved.
        on_screen.sent(41, t0 + period, true);
        assert!(pending.has_older_unresolved(41));
        let g41 = on_screen
            .ready_deferred(41, Some(period))
            .expect("paced GPU miss");
        pending.push_gpu_miss(g41, t0 + period);

        // Nothing drains yet because 40 is still unresolved at the head.
        let mut emitted = Vec::new();
        pending.drain(&mut on_screen, t0 + period, true, |n, v, from_display| {
            emitted.push((n, v, from_display))
        });
        assert!(emitted.is_empty());

        // When 40's GPU callback arrives, 40 emits FIRST (display), followed by 41's GPU miss SECOND.
        pending.mark_gpu(40, DeferredGpu::Met);
        pending.drain(&mut on_screen, t0 + period, true, |n, v, from_display| {
            emitted.push((n, v, from_display))
        });
        assert_eq!(emitted.len(), 2);
        assert_eq!(emitted[0], (40, Verdict::OnTime { paced: true }, true));
        assert_eq!(
            emitted[1],
            (
                41,
                Verdict::Late {
                    by: period,
                    paced: true,
                    blame: false,
                },
                false
            )
        );
    }

    #[test]
    fn newer_gpu_miss_waits_for_older_unshown_display_with_bounded_expiry() {
        let t0 = Instant::now();
        let period = ms(1000.0 / 60.0);
        let mut on_screen = OnScreen::default();
        let mut pending = PendingDisplays::default();

        // Present 50 met its GPU deadline, still awaiting OS display feedback.
        on_screen.sent(50, t0, true);
        assert!(on_screen.ready(50, None).is_none());

        // Present 51 misses its GPU deadline before 50's OS display notification arrives.
        on_screen.sent(51, t0 + period, true);
        assert!(on_screen.has_older_unshown(51));
        let g51 = on_screen
            .ready_deferred(51, Some(period))
            .expect("paced GPU miss");
        pending.push_gpu_miss(g51, t0 + period);

        // Exact-feedback backend waits while 50 is unshown and before deadline.
        let mut emitted = Vec::new();
        pending.drain(&mut on_screen, t0 + period, true, |n, v, from_display| {
            emitted.push((n, v, from_display))
        });
        assert!(emitted.is_empty());

        // 50 arrives late on screen one poll later: 50 emits its display-blamed miss first,
        // draining 51 behind it so 50's display miss is never suppressed.
        let d50 = on_screen.defer_displayed(50).expect("50 still queued");
        pending.push(
            d50,
            t0 + period * 2,
            period,
            Some(DeferredGpu::Met),
            t0 + period * 2,
        );
        pending.drain(
            &mut on_screen,
            t0 + period * 2,
            true,
            |n, v, from_display| emitted.push((n, v, from_display)),
        );
        assert_eq!(emitted.len(), 1);
        assert!(matches!(
            emitted[0],
            (
                50,
                Verdict::Late {
                    paced: true,
                    blame: true,
                    ..
                },
                true
            )
        ));

        // If an older unshown OS display notification is dropped completely, the newer GPU miss
        // expires cleanly after GPU_MISS_DISPLAY_WAIT rather than stalling indefinitely.
        let mut on_screen = OnScreen::default();
        let mut pending = PendingDisplays::default();
        on_screen.sent(60, t0, true);
        on_screen.sent(61, t0 + period, true);
        let g61 = on_screen
            .ready_deferred(61, Some(period))
            .expect("paced GPU miss");
        pending.push_gpu_miss(g61, t0 + period);
        let mut emitted = Vec::new();
        pending.drain(
            &mut on_screen,
            t0 + period + GPU_MISS_DISPLAY_WAIT,
            true,
            |n, v, from_display| emitted.push((n, v, from_display)),
        );
        assert_eq!(emitted.len(), 1);
        assert_eq!(
            emitted[0],
            (
                61,
                Verdict::Late {
                    by: period,
                    paced: true,
                    blame: false,
                },
                false
            )
        );

        // Discarding a coalesced/non-exact display through present 70 clears stale entries so
        // present 71's GPU miss does not wait on 70.
        let mut on_screen = OnScreen::default();
        on_screen.sent(70, t0, true);
        on_screen.sent(71, t0 + period, true);
        assert!(on_screen.has_older_unshown(71));
        on_screen.discard_through(70);
        assert!(!on_screen.has_older_unshown(71));
    }
}
