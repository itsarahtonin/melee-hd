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
//! screen later than its refresh ([`crate::jit::OnScreen`]) moves the next one on past the
//! frames queued behind it ([`Pacer::shown_late`]).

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
            self.refreshed = None;
        }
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

    /// Aligned, a frame was measured on screen `by` later than the refresh it was meant for
    /// ([`crate::jit::Verdict::Late`]): the frames presented since queue behind it, a refresh
    /// late each, so the next frame (and its due time) moves on by `by`, leaving a refresh empty
    /// for the queue to drain.
    pub fn shown_late(&mut self, by: Duration) {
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

    /// Aligned frames a refresh each at 60 Hz (Extrapolate's), against a simulated compositor
    /// that needs each frame `deadline` before its refresh (beyond the flip's latch) and shows
    /// frames in order, one a refresh, frame `hiccup` a refresh later still; the frames' lead
    /// as the player keeps it (`frame_lead`: the GPU's misses by the estimate), and when
    /// `feedback` the measured times through [`crate::jit::OnScreen`] once each has shown:
    /// (late frames in the last third, all frames there, what the measured misses added).
    fn paced_against(
        deadline: Duration,
        hiccup: Option<u64>,
        feedback: bool,
    ) -> (usize, usize, Duration) {
        use crate::jit::{LATCH, Lead, OnScreen, Verdict, shown_at};
        let t0 = Instant::now();
        let refresh = TICK;
        let grid = Grid {
            phase: t0,
            period: refresh,
        };
        let mut p = Pacer::new(TICK, refresh, false, t0);
        let mut lead = Lead::new(crate::jit::DEFAULT_MARGIN, TICK / 2);
        let mut on = OnScreen::default();
        let mut pending: std::collections::VecDeque<(u64, Instant)> = Default::default();
        let mut shown: Vec<(Instant, Instant, Instant)> = Vec::new();
        let mut last: Option<Instant> = None;
        p.align(t0, Some(grid), lead.get());
        let seconds = 60.0;
        let mut n = 0u64;
        loop {
            // The times of frames shown before the next is due come in while it waits.
            while let Some(&(k, at)) = pending.front()
                && at <= p.due()
            {
                pending.pop_front();
                if feedback && let Some(v) = on.displayed(k, at, refresh) {
                    match v {
                        Verdict::OnTime { .. } => lead.shown(false),
                        Verdict::Late { by, blame, .. } => {
                            p.shown_late(by);
                            if blame {
                                lead.shown(true);
                            }
                        }
                    }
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
            // Costs 4 to 5.5 ms, evenly spread.
            let cost = ms(4.0 + 1.5 * ((n as f64 * 0.618_034) % 1.0));
            let ready = now + cost;
            lead.add(cost);
            let missed = shown_at(grid, target, ready) > target;
            if missed {
                lead.missed();
            } else {
                lead.met();
            }
            on.sent(n, target, true);
            on.ready(n, missed);
            let mut at = grid.at_or_after(ready + LATCH + deadline);
            if let Some(l) = last {
                at = at.max(l + refresh);
            }
            if hiccup == Some(n) {
                at += refresh;
            }
            last = Some(at);
            pending.push_back((n, at));
            shown.push((now, target, at));
            p.align(now + ms(1.0), Some(grid), lead.get());
        }
        let third: Vec<_> = shown
            .iter()
            .filter(|f| (f.0 - t0).as_secs_f64() >= seconds * 2.0 / 3.0)
            .collect();
        let late = third.iter().filter(|f| f.2 > f.1 + refresh / 2).count();
        (late, third.len(), lead.screen())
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
}
