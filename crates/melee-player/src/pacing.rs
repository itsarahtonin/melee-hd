//! Frames between ticks, for displays faster than the game's 60 ticks a second
//! (docs/architecture.md, "Frame pacing and high refresh rates").
//!
//! [`Mode::Off`] draws each tick's frame as the tick renders it, one frame a tick.
//! [`Mode::Interpolate`] draws frames at the display's own rate, each between the last two
//! ticks (N-1 and N, `melee_render::blend`), so a frame shows at most a tick later than Off
//! would show it. [`Mode::Extrapolate`] draws them between the latest tick N and a prediction
//! of N+1 (`melee_render::predict`), adding no latency. Ticks still run at the game's rate on
//! their own schedule; frames fill the time between.
//!
//! **The blend's t comes from when the frame reaches the screen.** A frame drawn now shows
//! at its display time D: the next refresh after it's presented (FIFO), or when it's presented
//! (mailbox, immediate and variable refresh, which show a frame as soon as it's ready). The
//! pacer estimates D from the frame's measured start-to-present time and, presenting FIFO, the
//! refreshes it sees: with a swap chain one frame deep, the wait for the next image ends at a
//! refresh, so those waits' ends time the display's refreshes, and D snaps to the refresh grid
//! they set. Then t = (D - lead - s_N) / tick, s_N being when tick N was due and lead the
//! average of D less the frame's start, which keeps t between 0 and 1 while ticks are on time
//! and makes successive frames' t follow their display times, so motion on screen is even at
//! any refresh rate, 144 Hz's uneven frames a tick and variable refresh included.
//!
//! **Measured display times.** Where the system says when frames reached the screen
//! ([`crate::feedback`]), those times are refreshes exactly, and the display's measured kind
//! decides whether frames wait for one: a fixed-refresh display snaps D to the refreshes the
//! frames showed at, presenting mailbox as well as FIFO (mailbox shows a frame at the next
//! refresh too), and a variable-refresh one shows each frame when it's presented, FIFO or not.
//!
//! **Aligned frames.** Where the just-in-time tick knows the display's refresh times and aligns
//! to them ([`crate::jit`]), [`Pacer::align`] starts each frame its measured lead before the
//! refresh it's meant for, and that refresh is the frame's display time. A frame measured on
//! screen later than its refresh, or one the GPU finished too late for it by the estimate,
//! measured or not ([`crate::jit::OnScreen`]), moves the next one on past the frames queued
//! behind it ([`Pacer::shown_late`]), as one frame a tick takes the late refresh after a miss.

use std::time::{Duration, Instant};

use crate::jit::Grid;

/// How frames are drawn for displays faster than the game's ticks (`--high-refresh`).
///
/// The settings panel's High refresh is a plain toggle (Sarah, 2026-11-14), on by default: on is
/// [`Mode::Extrapolate`], which works at any refresh rate, variable refresh included, and at 60 Hz
/// draws a frame a tick. Interpolate is no longer offered there: Extrapolate with an added delay
/// is exact, and an added delay of 1 shows what Interpolate showed. It stays for developers
/// (`--high-refresh interpolate`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Mode {
    /// One frame a tick, as the tick renders it.
    Off,
    /// Frames at the display's rate between the last two ticks: up to a tick of added latency.
    Interpolate,
    /// Frames at the display's rate between the latest tick and the next, predicted: no added
    /// latency, a tick of correction when an input changes. The settings' default.
    #[default]
    Extrapolate,
}

impl Mode {
    /// The command line's `--high-refresh`: `on` is Extrapolate.
    pub fn parse(v: &str) -> Result<Mode, String> {
        match v {
            "off" => Ok(Mode::Off),
            "interpolate" => Ok(Mode::Interpolate),
            "extrapolate" | "on" => Ok(Mode::Extrapolate),
            _ => Err(format!(
                "--high-refresh on|off (or interpolate, extrapolate), not {v}"
            )),
        }
    }

    /// The settings file's `high-refresh`: on or off, with the older files' modes read as on.
    pub fn from_setting(v: &str) -> Option<Mode> {
        match v {
            "off" => Some(Mode::Off),
            "on" | "extrapolate" | "interpolate" => Some(Mode::Extrapolate),
            _ => None,
        }
    }

    /// What the settings file keeps: on or off.
    pub fn setting(self) -> &'static str {
        if self.paced() { "on" } else { "off" }
    }

    /// The name the command line and the settings file use.
    pub fn key(self) -> &'static str {
        match self {
            Mode::Off => "off",
            Mode::Interpolate => "interpolate",
            Mode::Extrapolate => "extrapolate",
        }
    }

    /// Whether frames are drawn at the display's rate, between two states.
    pub fn paced(self) -> bool {
        self != Mode::Off
    }

    /// The effective pacing mode for a scene: [`Mode::Extrapolate`] runs as
    /// [`Mode::Interpolate`] outside playable match scenes (menus, CSS, SSS, results, trophies,
    /// cutscenes, endings) so zero-inertia cursors never overshoot or snap back, while keeping
    /// [`Mode::Extrapolate`] for zero added latency during playable matches.
    pub fn for_scene(self, match_scene: bool) -> Mode {
        match self {
            Mode::Extrapolate if !match_scene => Mode::Interpolate,
            other => other,
        }
    }
}

/// A moving average: the mean of its first ten samples, then each new one counting a tenth.
#[derive(Clone, Copy, Debug, Default)]
struct Average {
    mean: f64,
    n: u32,
}

impl Average {
    fn add(&mut self, x: f64) {
        self.n = (self.n + 1).min(10);
        self.mean += (x - self.mean) / f64::from(self.n);
    }

    fn get(self) -> f64 {
        self.mean
    }
}

/// A wait for the swap chain's next image longer than this ended at a refresh.
const BLOCKED: Duration = Duration::from_micros(500);

/// When frames are drawn and what t each takes.
#[derive(Debug)]
pub struct Pacer {
    /// The ticks' period.
    tick: Duration,
    /// The display's refresh period: the frames' cadence.
    refresh: Duration,
    /// Frames are presented FIFO, waiting for a refresh to show; else they show when presented,
    /// unless `vrr` says otherwise.
    fifo: bool,
    /// The display measured variable-refresh (`Some(true)`, frames show when presented) or
    /// fixed (`Some(false)`, frames wait for a refresh, mailbox too).
    vrr: Option<bool>,
    /// From a frame's start to its present call returning, in seconds.
    latency: Average,
    /// From a frame's start to its estimated display time, in seconds.
    lead: Average,
    /// A refresh the waits for the swap chain's images saw.
    refreshed: Option<Instant>,
    /// When the next frame is due.
    next: Instant,
    /// Aligned: the refresh the next frame is meant for, and the last frame's.
    target: Option<Instant>,
    last_target: Option<Instant>,
}

impl Pacer {
    /// A pacer for ticks of `tick` and a display refreshing every `refresh`, presenting FIFO
    /// when `fifo`.
    pub fn new(tick: Duration, refresh: Duration, fifo: bool, now: Instant) -> Pacer {
        Pacer {
            tick,
            refresh,
            fifo,
            vrr: None,
            latency: Average::default(),
            lead: Average::default(),
            refreshed: None,
            next: now,
            target: None,
            last_target: None,
        }
    }

    /// The display's refresh period, which it may change (another monitor, another mode).
    pub fn set_refresh(&mut self, refresh: Duration, fifo: bool) {
        if (refresh, fifo) != (self.refresh, self.fifo) {
            self.refresh = refresh;
            self.fifo = fifo;
            self.reset_phase();
        }
    }

    /// Clears learned refresh phase anchors (for example when moving between equal-rate monitors).
    pub fn reset_phase(&mut self) {
        self.refreshed = None;
        self.target = None;
        self.last_target = None;
    }

    pub fn refresh(&self) -> Duration {
        self.refresh
    }

    /// The display measured variable-refresh (`Some(true)`), fixed (`Some(false)`), or not.
    pub fn set_display(&mut self, vrr: Option<bool>) {
        if vrr != self.vrr {
            self.vrr = vrr;
            self.refreshed = None;
        }
    }

    /// Whether frames wait for a refresh to show.
    fn waits(&self) -> bool {
        self.vrr.map_or(self.fifo, |v| !v)
    }

    /// A frame reached the screen at `at`, a refresh read as it came ([`crate::feedback`]).
    pub fn displayed(&mut self, at: Instant) {
        if self.waits() {
            self.refreshed = Some(at);
        }
    }

    /// When the next frame is due.
    pub fn due(&self) -> Instant {
        self.next
    }

    /// Starts a frame at `now`: schedules the next a refresh later, and returns t for this one,
    /// whose latest tick was due at `tick_due` (clamped to 0 to 1).
    pub fn start(&mut self, now: Instant, tick_due: Instant) -> f32 {
        // A frame late by more than a refresh (a stall) puts the cadence back on now.
        self.next = (self.next + self.refresh).max(now);
        let shown = match self.target.take() {
            Some(t) => {
                self.last_target = Some(t);
                t
            }
            None => self.display_time(now),
        };
        let lead = shown.saturating_duration_since(now).as_secs_f64();
        self.lead.add(lead);
        let since_tick = seconds_between(tick_due, shown);
        let t = (since_tick - self.lead.get()) / self.tick.as_secs_f64();
        t.clamp(0.0, 1.0) as f32
    }

    /// The refresh the next frame is meant for, when aligned.
    pub fn target(&self) -> Option<Instant> {
        self.target
    }

    /// Aligns the next frame to the refreshes of `grid`: meant for the first refresh at least
    /// `lead` after `now` that no frame took, and due `lead` before it. Without a grid the frames
    /// keep the cadence they have.
    pub fn align(&mut self, now: Instant, grid: Option<Grid>, lead: Duration) {
        let Some(g) = grid.filter(|g| !g.period.is_zero()) else {
            self.target = None;
            return;
        };
        let mut earliest = now + lead;
        if let Some(l) = self.last_target {
            earliest = earliest.max(l + g.period / 2);
        }
        let t = g.at_or_after(earliest);
        self.target = Some(t);
        self.next = t.checked_sub(lead).unwrap_or(now).max(now);
    }

    /// Aligned, a frame shows `by` later than the refresh it was meant for, measured or the GPU
    /// having missed it by the estimate ([`crate::jit::Verdict::Late`]): the frames presented
    /// since queue behind it, a refresh late each, so the next frame (and its due time) moves on
    /// by `by`, leaving a refresh empty for the queue to drain. A frame already presented when
    /// the miss is known is one of the queue: the frame after it moves on.
    pub fn shown_late(&mut self, by: Duration) {
        let cap = if self.refresh.is_zero() {
            self.tick.saturating_mul(4)
        } else {
            self.refresh.saturating_mul(4)
        };
        let by = by.min(cap);
        if let Some(l) = &mut self.last_target {
            *l += by;
        }
        if let Some(t) = &mut self.target {
            *t += by;
            self.next += by;
        }
    }

    /// When a frame started at `now` should reach the screen.
    fn display_time(&self, now: Instant) -> Instant {
        let ready = now + Duration::from_secs_f64(self.latency.get());
        match self.refreshed {
            Some(r) if self.waits() && !self.refresh.is_zero() => {
                // The first refresh of the grid the waits saw at or after `ready`.
                let since = ready.saturating_duration_since(r).as_secs_f64();
                let n = (since / self.refresh.as_secs_f64()).ceil();
                r + self.refresh.mul_f64(n)
            }
            _ => ready,
        }
    }

    /// A frame started at `start` waited `acquire` for the swap chain's image (the wait ending
    /// at `acquired`) and was presented at `presented`.
    pub fn presented(
        &mut self,
        start: Instant,
        acquire: Duration,
        acquired: Instant,
        presented: Instant,
    ) {
        self.latency
            .add(presented.saturating_duration_since(start).as_secs_f64());
        if self.fifo && acquire > BLOCKED {
            self.refreshed = Some(acquired);
        }
    }
}

/// `to - from` in seconds, negative when `to` comes first.
fn seconds_between(from: Instant, to: Instant) -> f64 {
    match to.checked_duration_since(from) {
        Some(d) => d.as_secs_f64(),
        None => -from.duration_since(to).as_secs_f64(),
    }
}

/// The refresh period of a display refreshing `millihertz` times a thousand seconds; 60 Hz when
/// the system doesn't say.
pub fn refresh_period(millihertz: Option<u32>) -> Duration {
    let hz = millihertz
        .filter(|&m| m >= 1000)
        .map_or(60.0, |m| f64::from(m) / 1000.0);
    Duration::from_secs_f64(1.0 / hz)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TICK: Duration = Duration::from_nanos(16_666_667);

    fn ms(x: f64) -> Duration {
        Duration::from_secs_f64(x / 1000.0)
    }

    #[test]
    fn modes_parse_and_name_themselves() {
        assert_eq!(Mode::parse("off"), Ok(Mode::Off));
        assert_eq!(Mode::parse("interpolate"), Ok(Mode::Interpolate));
        assert_eq!(Mode::parse("extrapolate"), Ok(Mode::Extrapolate));
        assert_eq!(Mode::parse("on"), Ok(Mode::Extrapolate));
        assert!(Mode::parse("predict").is_err());
        for m in [Mode::Off, Mode::Interpolate, Mode::Extrapolate] {
            assert_eq!(Mode::parse(m.key()), Ok(m));
        }
        assert_eq!(Mode::default(), Mode::Extrapolate);
    }

    #[test]
    fn for_scene_uses_interpolate_outside_matches_and_extrapolate_in_matches() {
        assert_eq!(Mode::Off.for_scene(false), Mode::Off);
        assert_eq!(Mode::Off.for_scene(true), Mode::Off);
        assert_eq!(Mode::Interpolate.for_scene(false), Mode::Interpolate);
        assert_eq!(Mode::Interpolate.for_scene(true), Mode::Interpolate);
        assert_eq!(Mode::Extrapolate.for_scene(false), Mode::Interpolate);
        assert_eq!(Mode::Extrapolate.for_scene(true), Mode::Extrapolate);
    }

    /// The settings file keeps on or off, and reads an older file's Interpolate as on.
    #[test]
    fn the_setting_is_on_or_off() {
        assert_eq!(Mode::Off.setting(), "off");
        assert_eq!(Mode::Extrapolate.setting(), "on");
        assert_eq!(Mode::Interpolate.setting(), "on");
        for (v, m) in [
            ("on", Mode::Extrapolate),
            ("off", Mode::Off),
            ("extrapolate", Mode::Extrapolate),
            ("interpolate", Mode::Extrapolate),
        ] {
            assert_eq!(Mode::from_setting(v), Some(m), "{v}");
        }
        assert_eq!(Mode::from_setting("sometimes"), None);
    }

    #[test]
    fn refresh_rates_from_the_system() {
        assert_eq!(refresh_period(None), Duration::from_secs_f64(1.0 / 60.0));
        assert_eq!(refresh_period(Some(0)), Duration::from_secs_f64(1.0 / 60.0));
        assert_eq!(
            refresh_period(Some(143_998)),
            Duration::from_secs_f64(1.0 / 143.998)
        );
    }

    /// Frames every refresh at `hz` for two seconds of ticks every 16.7 ms, presented `took` ms
    /// after they start, with the swap chain's wait ending at each refresh when `fifo`: each
    /// frame's (display time, t, tick due).
    fn run(hz: f64, took: f64, fifo: bool) -> Vec<(f64, f32, f64)> {
        run_at(hz, took, fifo, 0.0)
    }

    /// [`run`] with the display's refreshes `phase` ms after the first tick's due time.
    fn run_at(hz: f64, took: f64, fifo: bool, phase: f64) -> Vec<(f64, f32, f64)> {
        let t0 = Instant::now();
        let start = t0 + ms(phase);
        let refresh = Duration::from_secs_f64(1.0 / hz);
        let mut p = Pacer::new(TICK, refresh, fifo, start);
        let mut out = Vec::new();
        let mut now = start;
        while now < t0 + Duration::from_secs(2) {
            // The ticks run when due; the latest due by now is the one drawn.
            let n = (now - t0).as_nanos() / TICK.as_nanos();
            let tick_due = t0 + TICK * n as u32;
            let t = p.start(now, tick_due);
            let presented = now + ms(took);
            // FIFO: shown at the first refresh after it's presented; the next image comes then.
            let shown = if fifo {
                let k = ((presented - start).as_secs_f64() / refresh.as_secs_f64()).ceil();
                start + refresh.mul_f64(k)
            } else {
                presented
            };
            let (acquire, acquired) = if fifo {
                (ms(1.0), shown)
            } else {
                (Duration::ZERO, now)
            };
            p.presented(now, acquire, acquired, presented);
            out.push(((shown - t0).as_secs_f64(), t, (tick_due - t0).as_secs_f64()));
            now = if fifo { shown } else { p.due() };
        }
        out
    }

    /// Where each frame shows the game, in seconds of game time: tick N-1's time plus t ticks.
    fn game_time(f: &(f64, f32, f64)) -> f64 {
        f.2 - TICK.as_secs_f64() + f64::from(f.1) * TICK.as_secs_f64()
    }

    /// After the averages settle, the game time each frame shows moves on as its display time
    /// does: even motion, at 240 Hz, 144 Hz and 50 Hz, FIFO or not.
    #[test]
    fn motion_follows_the_display_time() {
        for (hz, took, fifo) in [
            (240.0, 2.0, false),
            (144.0, 3.0, false),
            (144.0, 3.0, true),
            (50.0, 5.0, true),
            (165.0, 1.0, true),
        ] {
            let frames = run(hz, took, fifo);
            let settled = &frames[frames.len() / 4..];
            for w in settled.windows(2) {
                let shown = w[1].0 - w[0].0;
                let moved = game_time(&w[1]) - game_time(&w[0]);
                assert!(
                    (moved - shown).abs() < 0.0005,
                    "{hz} Hz, fifo {fifo}: shown {shown} apart but moved {moved}"
                );
            }
            assert!(settled.iter().all(|f| (0.0..=1.0).contains(&f.1)));
        }
    }

    /// High refresh is on by default, so a 60 Hz display draws Extrapolate's frames too: one a
    /// tick, each showing the tick after the frame before's, and motion as even as Off's (each
    /// frame's game time moves on by its display time), whatever the refreshes' phase against
    /// the ticks. A 59.94 Hz display, a little slower than the ticks, passes over a tick when
    /// its phase crosses a tick's due time (the first refresh at 16 ms lands there after about
    /// 40 frames), never showing one twice, and the motion stays even across it.
    #[test]
    fn sixty_hertz_draws_a_frame_a_tick() {
        let tick = TICK.as_secs_f64();
        for fifo in [false, true] {
            for phase in [0.5, 4.0, 8.3, 12.0, 16.0] {
                let frames = run_at(60.0, 5.0, fifo, phase);
                let settled = &frames[frames.len() / 4..];
                for w in settled.windows(2) {
                    let ticks = (w[1].2 - w[0].2) / tick;
                    assert!(
                        (ticks - 1.0).abs() < 1e-6,
                        "fifo {fifo}, phase {phase}: {ticks} ticks between frames"
                    );
                    let shown = w[1].0 - w[0].0;
                    let moved = game_time(&w[1]) - game_time(&w[0]);
                    assert!((moved - shown).abs() < 0.0005, "fifo {fifo}, phase {phase}");
                }
            }
            let frames = run_at(59.94, 5.0, fifo, 16.0);
            let settled = &frames[frames.len() / 4..];
            let mut passed_over = 0;
            for w in settled.windows(2) {
                let ticks = ((w[1].2 - w[0].2) / tick).round();
                assert!(
                    ticks == 1.0 || ticks == 2.0,
                    "59.94 Hz, fifo {fifo}: {ticks}"
                );
                passed_over += usize::from(ticks == 2.0);
                let shown = w[1].0 - w[0].0;
                let moved = game_time(&w[1]) - game_time(&w[0]);
                assert!((moved - shown).abs() < 0.0005, "59.94 Hz, fifo {fifo}");
            }
            assert_eq!(passed_over, 1, "59.94 Hz, fifo {fifo}");
        }
    }

    /// Aligned, each frame starts its lead before the next refresh no frame took, and that
    /// refresh is its display time: t follows it.
    #[test]
    fn aligned_frames_start_their_lead_before_their_refresh() {
        let t0 = Instant::now();
        let refresh = ms(1000.0 / 144.0);
        let grid = Grid {
            phase: t0 + ms(1.0),
            period: refresh,
        };
        let mut p = Pacer::new(TICK, refresh, false, t0);
        p.align(t0, Some(grid), ms(3.0));
        // The first refresh at least 3 ms away is 1 + 6.94 = 7.94 ms.
        let first = t0 + ms(1.0) + refresh;
        assert_eq!(p.target(), Some(first));
        assert_eq!(p.due(), first - ms(3.0));
        let start = p.due();
        p.start(start, t0);
        // The frame took long: the next is still the refresh after its own.
        p.align(first + ms(4.0), Some(grid), ms(3.0));
        assert_eq!(p.target(), Some(first + refresh * 2));
        // Without a grid the cadence goes on.
        p.align(first, None, ms(3.0));
        assert_eq!(p.target(), None);
    }

    /// Mailbox on a fixed 144 Hz display, frames taking 9 ms to present (longer than a refresh,
    /// so they show one or two refreshes apart): the swap chain's waits never block, so without
    /// feedback the pacer takes each frame to show when it's presented, and the game time moves
    /// on by 9 ms a frame where the screen moves on by 6.9 or 13.9. The measured display times
    /// give it the refreshes, and motion follows the display time again.
    #[test]
    fn measured_refreshes_pace_mailbox_on_a_fixed_display() {
        let hz = 144.0;
        let refresh = Duration::from_secs_f64(1.0 / hz);
        let worst = |feedback: bool| {
            let t0 = Instant::now();
            let mut p = Pacer::new(TICK, refresh, false, t0);
            let mut frames = Vec::new();
            let mut now = t0 + ms(0.4);
            while now < t0 + Duration::from_secs(2) {
                let n = (now - t0).as_nanos() / TICK.as_nanos();
                let tick_due = t0 + TICK * n as u32;
                let t = p.start(now, tick_due);
                let presented = now + ms(9.0);
                let k = ((presented - t0).as_secs_f64() / refresh.as_secs_f64()).ceil();
                let shown = t0 + refresh.mul_f64(k);
                p.presented(now, Duration::ZERO, now, presented);
                if feedback {
                    p.set_display(Some(false));
                    p.displayed(shown);
                }
                frames.push(((shown - t0).as_secs_f64(), t, (tick_due - t0).as_secs_f64()));
                now = p.due().max(presented);
            }
            // Frames whose t the clamp to 0 and 1 left alone (a frame showing up to a refresh
            // after its estimate falls past the tick's end now and then).
            let settled = &frames[frames.len() / 4..];
            settled
                .windows(2)
                .filter(|w| w.iter().all(|f| f.1 > 0.001 && f.1 < 0.999))
                .map(|w| ((game_time(&w[1]) - game_time(&w[0])) - (w[1].0 - w[0].0)).abs())
                .fold(0.0, f64::max)
        };
        let (without, with) = (worst(false), worst(true));
        assert!(without > 0.002, "estimated: worst {without} s off");
        assert!(with < 0.0005, "measured: worst {with} s off");
    }

    /// A display measured variable-refresh shows each frame when it's presented, FIFO or not:
    /// the swap chain's waits no longer set a grid; one measured fixed snaps mailbox's frames.
    #[test]
    fn the_measured_kind_decides_whether_frames_wait() {
        let t0 = Instant::now();
        let mut p = Pacer::new(TICK, ms(5.0), true, t0);
        assert!(p.waits());
        p.presented(t0, ms(2.0), t0 + ms(1.0), t0 + ms(2.0));
        assert_eq!(p.display_time(t0), t0 + ms(6.0), "FIFO: the next refresh");
        p.set_display(Some(true));
        assert!(!p.waits());
        p.displayed(t0 + ms(3.0));
        assert_eq!(p.display_time(t0), t0 + ms(2.0), "variable: when presented");
        let mut p = Pacer::new(TICK, ms(5.0), false, t0);
        p.presented(t0, Duration::ZERO, t0, t0 + ms(2.0));
        assert_eq!(p.display_time(t0), t0 + ms(2.0), "mailbox, unmeasured");
        p.set_display(Some(false));
        p.displayed(t0 + ms(4.0));
        assert_eq!(p.display_time(t0), t0 + ms(4.0), "mailbox, measured fixed");
        assert_eq!(p.display_time(t0 + ms(3.0)), t0 + ms(9.0));
    }

    /// A measured late frame moves the aligned frames on by as much: the one already aligned
    /// and its due time, and the refresh the next is aligned after.
    #[test]
    fn a_late_frame_moves_the_aligned_frames_on() {
        let t0 = Instant::now();
        let refresh = ms(10.0);
        let grid = Grid {
            phase: t0,
            period: refresh,
        };
        let mut p = Pacer::new(TICK, refresh, false, t0);
        p.align(t0, Some(grid), ms(3.0));
        assert_eq!(p.target(), Some(t0 + refresh));
        p.start(p.due(), t0);
        p.align(t0 + ms(8.0), Some(grid), ms(3.0));
        assert_eq!(
            (p.target(), p.due()),
            (Some(t0 + refresh * 2), t0 + ms(17.0))
        );
        p.shown_late(refresh);
        assert_eq!(
            (p.target(), p.due()),
            (Some(t0 + refresh * 3), t0 + ms(27.0))
        );
        p.start(p.due(), t0);
        p.shown_late(refresh);
        p.align(t0 + ms(28.0), Some(grid), ms(3.0));
        assert_eq!(
            p.target(),
            Some(t0 + refresh * 5),
            "after the moved last one"
        );
    }

    /// A simulated display for [`paced`]: aligned frames a refresh each (Extrapolate's), the
    /// display refreshing `hz` times a second and showing frames in order, one a refresh (FIFO,
    /// or a compositor's queue), each once it's ready and `deadline` before its refresh beyond
    /// the flip's latch, frame `hiccup` a refresh later still.
    struct Display {
        hz: f64,
        deadline: Duration,
        hiccup: Option<u64>,
        /// Frame n's cost from its start to the GPU having finished it, in ms.
        cost: fn(u64) -> f64,
        /// The measured times come back through [`crate::jit::OnScreen`] once each frame has
        /// shown.
        feedback: bool,
        /// A frame the GPU missed its refresh with moves the next on as its GPU time comes in
        /// ([`crate::jit::OnScreen::ready`]); without, main's pacer before 2026-11-28, which
        /// left the frames queued behind it.
        drain: bool,
    }

    /// What [`paced`] ran: each frame's (start, refresh meant for, refresh shown at), the GPU's
    /// estimated misses, the refreshes left empty, and what the measured misses added.
    struct Paced {
        frames: Vec<(Instant, Instant, Instant)>,
        missed: usize,
        drained: usize,
        added: Duration,
        t0: Instant,
        refresh: Duration,
    }

    impl Paced {
        /// Frames shown a refresh or more after the refresh they were meant for, of those
        /// started from `from` seconds on, and all of them.
        fn late(&self, from: f64) -> (usize, usize) {
            let after: Vec<_> = (self.frames.iter())
                .filter(|f| (f.0 - self.t0).as_secs_f64() >= from)
                .collect();
            let late = after.iter().filter(|f| f.2 > f.1 + self.refresh / 2);
            (late.count(), after.len())
        }

        /// Each frame's start and refresh, from the first.
        fn timing(&self) -> Vec<(Duration, Duration)> {
            (self.frames.iter())
                .map(|f| (f.0 - self.t0, f.1 - self.t0))
                .collect()
        }
    }

    /// Runs `seconds` of aligned paced frames against `d`, the frames' lead as the player keeps
    /// it (`frame_lead`: the GPU's misses by the estimate), the GPU's finishing times and the
    /// measured times coming in when they happen, before the next frame due after them.
    fn paced(d: &Display, seconds: f64) -> Paced {
        use crate::jit::{LATCH, Lead, OnScreen, Verdict, missed_by};
        let t0 = Instant::now();
        let refresh = Duration::from_secs_f64(1.0 / d.hz);
        let grid = Grid {
            phase: t0,
            period: refresh,
        };
        let mut p = Pacer::new(TICK, refresh, false, t0);
        let mut lead = Lead::new(crate::jit::DEFAULT_MARGIN, TICK / 2);
        let mut on = OnScreen::default();
        // (when it comes, frame, Some(the GPU's lateness, if it missed) or None (its time on
        // screen)), by when.
        let mut pending: Vec<(Instant, u64, Option<Option<Duration>>)> = Vec::new();
        let mut frames = Vec::new();
        let (mut missed, mut drained) = (0, 0);
        let mut last: Option<Instant> = None;
        p.align(t0, Some(grid), lead.get());
        let mut n = 0u64;
        loop {
            pending.sort_by_key(|e| e.0);
            while let Some(&(at, k, what)) = pending.first()
                && at <= p.due()
            {
                pending.remove(0);
                let verdict = match what {
                    Some(late) => on.ready(k, late).filter(|_| d.drain),
                    None if d.feedback => on.displayed(k, at, refresh),
                    None => None,
                };
                match verdict {
                    Some(Verdict::OnTime { .. }) => lead.shown(false),
                    Some(Verdict::Late { by, blame, .. }) => {
                        p.shown_late(by);
                        drained += 1;
                        if blame {
                            lead.shown(true);
                        }
                    }
                    None => {}
                }
            }
            let now = p.due();
            if (now - t0).as_secs_f64() >= seconds {
                break;
            }
            let target = p.target().expect("aligned");
            let tick_due = t0 + TICK * ((now - t0).as_nanos() / TICK.as_nanos()) as u32;
            p.start(now, tick_due);
            n += 1;
            let cost = ms((d.cost)(n));
            let ready = now + cost;
            lead.add(cost);
            let late = missed_by(Some(grid), target, ready, refresh);
            if late.is_some() {
                missed += 1;
                lead.missed();
            } else {
                lead.met();
            }
            on.sent(n, target, true);
            pending.push((ready, n, Some(late)));
            let mut at = grid.at_or_after(ready + LATCH + d.deadline);
            if let Some(l) = last {
                at = at.max(l + refresh);
            }
            if d.hiccup == Some(n) {
                at += refresh;
            }
            last = Some(at);
            pending.push((at, n, None));
            frames.push((now, target, at));
            p.align(now + ms(1.0), Some(grid), lead.get());
        }
        Paced {
            frames,
            missed,
            drained,
            added: lead.screen(),
            t0,
            refresh,
        }
    }

    /// Costs of 4 to 5.5 ms, evenly spread: a 60 Hz display's frames never miss.
    fn even(n: u64) -> f64 {
        4.0 + 1.5 * ((n as f64 * 0.618_034) % 1.0)
    }

    /// Aligned paced frames at 60 Hz against a compositor needing each `deadline` before its
    /// refresh, frame `hiccup` shown a refresh late: (late frames in the last third, all frames
    /// there, what the measured misses added).
    fn paced_against(
        deadline: Duration,
        hiccup: Option<u64>,
        feedback: bool,
    ) -> (usize, usize, Duration) {
        let d = Display {
            hz: 1.0 / TICK.as_secs_f64(),
            deadline,
            hiccup,
            cost: even,
            feedback,
            drain: true,
        };
        let r = paced(&d, 60.0);
        let (late, all) = r.late(40.0);
        (late, all, r.added)
    }

    /// Aligned paced frames against a compositor with a deadline: estimated, nearly all show a
    /// refresh late; measured, at most 1% do, the lead having grown by no more than the
    /// deadline's worth. No deadline: nothing added and nothing late, measured or not. One frame
    /// shown late keeps all after it late, estimated; measured, a refresh is left empty and they
    /// show on time.
    #[test]
    fn measured_misses_pace_aligned_frames_against_a_compositor() {
        let d = ms(2.5);
        let (late, all, added) = paced_against(d, None, false);
        assert!(late * 2 > all, "estimated: {late} of {all}");
        assert_eq!(added, Duration::ZERO);
        let (late, all, added) = paced_against(d, None, true);
        eprintln!(
            "paced, 2.5 ms compositor deadline, last 20 s: measured {late} of {all} late, {:.2} ms added",
            added.as_secs_f64() * 1000.0
        );
        assert!(late * 100 <= all, "measured: {late} of {all}");
        assert!(
            added >= ms(1.0) && added <= d + crate::jit::SCREEN_STEP,
            "{added:?}"
        );
        for feedback in [false, true] {
            assert_eq!(
                paced_against(Duration::ZERO, None, feedback),
                (0, 1200, Duration::ZERO),
                "no deadline, feedback {feedback}"
            );
        }
        let (late, all, _) = paced_against(Duration::ZERO, Some(300), false);
        assert_eq!(late, all, "estimated: the queue never drains");
        assert_eq!(
            paced_against(Duration::ZERO, Some(300), true),
            (0, 1200, Duration::ZERO)
        );
    }

    /// The GPU missing a paced frame's refresh (a spike every 300 frames), at 60 Hz (costs of 4
    /// to 5.5 ms) and 144 Hz (2 to 3 ms), nothing measured: the frames after it queued behind
    /// it, each a refresh late, until a refresh no frame was meant for, which aligned frames a
    /// refresh each never leave (main's pacer: nearly every frame after the first spike late).
    /// Taking the late refresh on the GPU's estimate, as one frame a tick does, the queue drains
    /// at once: the missed frames are late and at most one frame queued behind each (presented
    /// before the miss was known). Measured (Wayland, DX12), the same, the miss answered by the
    /// estimate before its time on screen comes.
    #[test]
    fn an_estimated_miss_drains_the_frames_queued_behind_it() {
        fn spikes60(n: u64) -> f64 {
            even(n) + if n % 300 == 150 { 14.0 } else { 0.0 }
        }
        fn spikes144(n: u64) -> f64 {
            2.0 + ((n as f64 * 0.618_034) % 1.0) + if n % 300 == 150 { 7.0 } else { 0.0 }
        }
        for (hz, cost) in [
            (1.0 / TICK.as_secs_f64(), spikes60 as fn(u64) -> f64),
            (144.0, spikes144),
        ] {
            let run = |feedback, drain| {
                let d = Display {
                    hz,
                    deadline: Duration::ZERO,
                    hiccup: None,
                    cost,
                    feedback,
                    drain,
                };
                paced(&d, 30.0)
            };
            let main = run(false, false);
            let (late, all) = main.late(0.0);
            let first = main.frames.len().min(150);
            assert!(main.missed >= 6, "{hz} Hz: {} missed", main.missed);
            assert!(
                late >= (all - first) * 9 / 10,
                "{hz} Hz, main: {late} of {all} late"
            );
            for feedback in [false, true] {
                let r = run(feedback, true);
                let (late, all) = r.late(0.0);
                eprintln!(
                    "{hz:.0} Hz, a GPU miss every 300 frames, feedback {feedback}: {late} of {all} late ({} missed, {} refreshes left empty); main {} of {}",
                    r.missed,
                    r.drained,
                    main.late(0.0).0,
                    main.late(0.0).1
                );
                assert!(r.missed >= 6);
                assert!(
                    late <= r.missed * 2,
                    "{hz} Hz, feedback {feedback}: {late} late"
                );
                assert!(r.drained >= r.missed / 2 && r.drained <= r.missed);
                assert_eq!(r.added, Duration::ZERO, "the display never missed");
            }
        }
    }

    /// No miss, the GPU's or the display's: taking the late refresh on the estimate changes
    /// nothing, every frame starting at the same time for the same refresh as main's pacer, at
    /// 60 and 144 Hz, measured or not.
    #[test]
    fn no_misses_leave_the_frames_timing_as_it_was() {
        fn quick(n: u64) -> f64 {
            1.5 + ((n as f64 * 0.618_034) % 1.0)
        }
        for hz in [1.0 / TICK.as_secs_f64(), 144.0] {
            for feedback in [false, true] {
                let run = |drain| {
                    let d = Display {
                        hz,
                        deadline: Duration::ZERO,
                        hiccup: None,
                        cost: if hz < 100.0 { even } else { quick },
                        feedback,
                        drain,
                    };
                    paced(&d, 30.0)
                };
                let (with, without) = (run(true), run(false));
                assert_eq!((with.missed, with.drained), (0, 0), "{hz} Hz");
                assert_eq!(with.late(0.0).0, 0);
                assert_eq!(
                    with.timing(),
                    without.timing(),
                    "{hz} Hz, feedback {feedback}"
                );
            }
        }
    }

    #[test]
    fn a_stall_puts_the_cadence_back_on_now() {
        let t0 = Instant::now();
        let mut p = Pacer::new(TICK, ms(4.0), false, t0);
        p.start(t0, t0);
        assert_eq!(p.due(), t0 + ms(4.0));
        let late = t0 + ms(100.0);
        p.start(late, late);
        assert_eq!(p.due(), late);
    }

    #[test]
    fn refresh_change_clears_armed_target_from_old_grid() {
        let t0 = Instant::now();
        let old_refresh = ms(1000.0 / 60.0);
        let new_refresh = ms(1000.0 / 144.0);
        let mut p = Pacer::new(TICK, old_refresh, true, t0);
        let grid = crate::jit::Grid {
            phase: t0,
            period: old_refresh,
        };
        p.align(t0, Some(grid), ms(2.0));
        assert!(p.target().is_some());
        p.set_refresh(new_refresh, true);
        assert!(
            p.target().is_none(),
            "old grid target must be invalidated when refresh rate changes"
        );
    }

    #[test]
    fn shown_late_caps_multi_second_stall_delay() {
        let t0 = Instant::now();
        let refresh = ms(1000.0 / 144.0);
        let mut p = Pacer::new(TICK, refresh, true, t0);
        let grid = crate::jit::Grid {
            phase: t0,
            period: refresh,
        };
        p.align(t0, Some(grid), ms(2.0));
        p.start(t0, t0);
        let before = p.last_target.expect("last_target set after aligned start");
        p.shown_late(Duration::from_secs(10));
        assert_eq!(p.last_target, Some(before + refresh * 4));
    }
}
