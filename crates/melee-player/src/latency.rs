//! The latency log (`--latency-log FILE`): for each tick, how old the controllers' input was
//! when the tick read it, how long the tick took to simulate, render and hand its frame to the
//! display, and how much sound was queued ahead of the tick's samples. It writes one CSV row a
//! tick and prints a summary when the player quits; docs/player.md says what each column means.
//! When a frame reached the screen is measured where the system says ([`crate::feedback`]:
//! DXGI's frame statistics on DX12, Wayland's presentation time) and estimated elsewhere, and the
//! log and the overlay say which; PresentMon measures it on Windows either way. F3 in a match
//! shows the last second's means over the frame ([`Live`], [`overlay`]).

use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::time::{Duration, Instant};

use melee_audio::OutputStats;
use melee_gpu::gpu_time::{FrameGpu, Stage};
use melee_input::InputAges;

use crate::present::Gpu;
use crate::ui::Painter;

/// When a frame's stages finished, from its tick's start.
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameTimes {
    /// The renderer has drawn the frame (its GPU work submitted).
    pub rendered: Duration,
    /// The time spent waiting for the swap chain's next image.
    pub acquire: Duration,
    /// The present call returned: the frame is the display's to show.
    pub presented: Duration,
    /// The GPU finished the frame.
    pub ready: Option<Duration>,
    /// The refresh the just-in-time tick meant the frame for.
    pub target: Option<Duration>,
    /// When it reached the screen: measured where the system says (`measured`), else estimated,
    /// the first refresh after it's ready where the refresh times are known and frames wait for
    /// them, else when it's ready.
    pub shown: Option<Duration>,
    pub measured: bool,
    /// Whether it came too late for the refresh it was meant for.
    pub missed: Option<bool>,
}

/// A presented frame's CPU time on the player's thread.
#[derive(Clone, Copy, Debug, Default)]
pub struct CpuTimes {
    /// Building the frame: its GX stream, and the renderer drawing it (its GPU work submitted).
    pub build: Duration,
    /// Waiting for the swap chain's next image.
    pub acquire: Duration,
    /// From the image to the present call's return: the blit, the overlay and the present.
    pub present: Duration,
}

/// One tick's measures.
#[derive(Clone, Copy, Debug, Default)]
pub struct Tick {
    /// When the tick started, and how long after it was due.
    pub at: Option<Instant>,
    pub late: Duration,
    pub ages: InputAges,
    /// The adapter's reports so far, for its rate.
    pub adapter_reports: Option<u64>,
    /// From the tick's start to the simulation's step (with the sound's mix) done.
    pub sim: Duration,
    pub frame: Option<FrameTimes>,
    pub audio: Option<OutputStats>,
    /// How much of Melee's time the tick ran (its timeline's), and the samples it mixed: a
    /// scene's load runs its whole length in one tick.
    pub length: Option<Duration>,
    pub samples: Option<usize>,
}

/// The log: the CSV file and every tick's row, for the summary.
pub struct Log {
    path: String,
    out: BufWriter<File>,
    start: Option<Instant>,
    rows: Vec<Tick>,
    /// The present mode and the added delay, for the summary.
    pub present_mode: String,
    pub added_delay: u32,
    /// How ticks were timed, and the just-in-time tick's counts, for the summary.
    pub timing: String,
    pub counts: crate::jit::Counts,
    /// The presentation feedback's source (None: shown times are estimated), and what it
    /// measured of the display, for the summary.
    pub feedback: Option<&'static str>,
    pub display: String,
}

const HEADER: &str = "tick,time_ms,late_ms,adapter_age_ms,keyboard_age_ms,gamepad_age_ms,adapter_reports,sim_ms,frame,rendered_ms,acquire_ms,presented_ms,ready_ms,target_ms,shown_ms,missed,audio_ring_ms,audio_device_ms,audio_total_ms,audio_callback_frames,audio_underruns,audio_skips,emulated_ms,audio_samples,audio_dry_ms,shown_measured";

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

struct OptMs(Option<Duration>);

impl std::fmt::Display for OptMs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(d) = self.0 {
            write!(f, "{:.3}", ms(d))
        } else {
            Ok(())
        }
    }
}

struct OptVal<T>(Option<T>);

impl<T: std::fmt::Display> std::fmt::Display for OptVal<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(v) = &self.0 {
            write!(f, "{v}")
        } else {
            Ok(())
        }
    }
}

impl Log {
    pub fn create(path: &str) -> Result<Log, String> {
        let file = File::create(path).map_err(|e| format!("{path}: {e}"))?;
        let mut out = BufWriter::new(file);
        writeln!(out, "{HEADER}").map_err(|e| format!("{path}: {e}"))?;
        Ok(Log {
            path: path.to_owned(),
            out,
            start: None,
            rows: Vec::with_capacity(60 * 600),
            present_mode: String::new(),
            added_delay: 0,
            timing: String::new(),
            counts: crate::jit::Counts::default(),
            feedback: None,
            display: String::new(),
        })
    }

    /// Records a tick and writes its row.
    pub fn tick(&mut self, t: Tick) {
        let at = t.at.unwrap_or_else(Instant::now);
        let start = *self.start.get_or_insert(at);
        let f = t.frame;
        let a = t.audio;
        if let Err(e) = writeln!(
            self.out,
            "{},{:.3},{:.3},{},{},{},{},{:.3},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            self.rows.len(),
            ms(at.saturating_duration_since(start)),
            ms(t.late),
            OptMs(t.ages.adapter),
            OptMs(t.ages.keyboard),
            OptMs(t.ages.gamepad),
            OptVal(t.adapter_reports),
            ms(t.sim),
            u8::from(f.is_some()),
            OptMs(f.map(|f| f.rendered)),
            OptMs(f.map(|f| f.acquire)),
            OptMs(f.map(|f| f.presented)),
            OptMs(f.and_then(|f| f.ready)),
            OptMs(f.and_then(|f| f.target)),
            OptMs(f.and_then(|f| f.shown)),
            OptVal(f.and_then(|f| f.missed).map(u8::from)),
            OptMs(a.map(|a| a.ring)),
            OptMs(a.map(|a| a.device)),
            OptMs(a.map(|a| a.total())),
            OptVal(a.map(|a| a.callback_frames)),
            OptVal(a.map(|a| a.underruns)),
            OptVal(a.map(|a| a.skips)),
            OptMs(t.length),
            OptVal(t.samples),
            OptMs(a.map(|a| a.dry)),
            OptVal(
                f.filter(|f| f.shown.is_some())
                    .map(|f| u8::from(f.measured))
            ),
        ) {
            eprintln!("{}: {e}", self.path);
        }
        self.rows.push(t);
    }

    /// Flushes the file and prints the summary.
    pub fn finish(mut self) {
        if let Err(e) = self.out.flush() {
            eprintln!("{}: {e}", self.path);
        }
        eprintln!("{}", self.summary());
    }

    /// The summary: medians, 99th percentiles and worsts of each measure.
    pub fn summary(&self) -> String {
        let rows = &self.rows;
        let frames: Vec<FrameTimes> = rows.iter().filter_map(|t| t.frame).collect();
        let mut s = format!(
            "latency log {}: {} ticks, {} frames, present mode {}, added delay {} frames, {}\n",
            self.path,
            rows.len(),
            frames.len(),
            self.present_mode,
            self.added_delay,
            self.timing
        );
        let mut line = |what: &str, v: Vec<Duration>| {
            if let Some(d) = Dist::of(v) {
                s += &format!("  {what}: {d}\n");
            }
        };
        line(
            "input age, adapter report",
            rows.iter().filter_map(|t| t.ages.adapter).collect(),
        );
        line(
            "input age, key event",
            rows.iter().filter_map(|t| t.ages.keyboard).collect(),
        );
        line(
            "input age, gamepad event",
            rows.iter().filter_map(|t| t.ages.gamepad).collect(),
        );
        line(
            "tick start after its due time",
            rows.iter().map(|t| t.late).collect(),
        );
        line(
            "tick start to simulated",
            rows.iter().map(|t| t.sim).collect(),
        );
        line(
            "tick start to rendered",
            frames.iter().map(|f| f.rendered).collect(),
        );
        line(
            "waiting for the swap chain",
            frames.iter().map(|f| f.acquire).collect(),
        );
        line(
            "tick start to presented (present call returned)",
            frames.iter().map(|f| f.presented).collect(),
        );
        line(
            "adapter report arrived to presented",
            rows.iter()
                .filter_map(|t| Some(t.ages.adapter? + t.frame?.presented))
                .collect(),
        );
        line(
            "tick start to GPU done",
            frames.iter().filter_map(|f| f.ready).collect(),
        );
        for (measured, how) in [(true, "measured"), (false, "estimated")] {
            line(
                &format!("tick start to shown ({how})"),
                frames
                    .iter()
                    .filter(|f| f.measured == measured)
                    .filter_map(|f| f.shown)
                    .collect(),
            );
            line(
                &format!("adapter report arrived to shown ({how})"),
                rows.iter()
                    .filter_map(|t| t.frame.map(|f| (t, f)))
                    .filter(|(_, f)| f.measured == measured)
                    .filter_map(|(t, f)| Some(t.ages.adapter? + f.shown?))
                    .collect(),
            );
        }
        let shown = frames.iter().filter(|f| f.shown.is_some()).count();
        let measured = frames.iter().filter(|f| f.measured).count();
        let shown_line = match self.feedback {
            Some(source) => format!(
                "  shown times: measured by {source} for {measured} of {shown} frames, the rest estimated; display: {}\n",
                self.display
            ),
            None => format!(
                "  shown times: estimated (no presentation feedback here); display: {}\n",
                self.display
            ),
        };
        let audio: Vec<OutputStats> = rows.iter().filter_map(|t| t.audio).collect();
        line(
            "audio queued in the ring at the tick's push",
            audio.iter().map(|a| a.ring).collect(),
        );
        line(
            "audio queued in the device",
            audio.iter().map(|a| a.device).collect(),
        );
        line(
            "audio latency (ring and device)",
            audio.iter().map(|a| a.total()).collect(),
        );
        if let Some(a) = audio.last() {
            s += &format!(
                "  audio: {}-sample device callbacks, {} underruns, {} backlogs dropped\n",
                a.callback_frames, a.underruns, a.skips
            );
        }
        s += &shown_line;
        let c = self.counts;
        if c.long > 0 {
            s += &format!(
                "  long ticks (scene loads): {}, waited {:.3} s in all
",
                c.long,
                c.long_time.as_secs_f64()
            );
        }
        if c.targeted > 0 || c.unshown > 0 || c.stalls > 0 {
            s += &format!(
                "  refreshes missed: {} of {} frames meant for one; ticks without a frame of their own: {}; stalls: {}\n",
                c.missed, c.targeted, c.unshown, c.stalls
            );
        }
        if c.drained > 0 {
            s += &format!(
                "  frames measured late on screen though the GPU finished them in time: {}; refreshes left empty for the frames queued behind a late one: {}\n",
                c.late_shown, c.drained
            );
        }
        if let Some(rate) = self.adapter_rate() {
            s += &format!("  adapter: {rate:.0} reports a second\n");
        }
        s.trim_end().to_owned()
    }

    /// The adapter's reports a second over the ticks it was open.
    fn adapter_rate(&self) -> Option<f64> {
        let mut with = self
            .rows
            .iter()
            .filter_map(|t| Some((t.at?, t.adapter_reports?)));
        let (t0, n0) = with.next()?;
        let (t1, n1) = with.next_back()?;
        let secs = t1.saturating_duration_since(t0).as_secs_f64();
        (secs > 0.5 && n1 > n0).then(|| (n1 - n0) as f64 / secs)
    }
}

/// Wall-clock duration shown across the scrolling frame-pacing line graph (2.5 seconds).
pub const PACING_WINDOW: Duration = Duration::from_millis(2500);

/// Hard cap on stored frame intervals (covers up to 480 Hz over [`PACING_WINDOW`]).
const PACING_MAX_SAMPLES: usize = 1200;

/// F3 performance and latency overlay mode (cycles Off -> Compact -> Full -> Off).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OverlayMode {
    #[default]
    Off,
    Compact,
    Full,
}

impl OverlayMode {
    pub fn next(self) -> Self {
        match self {
            OverlayMode::Off => OverlayMode::Compact,
            OverlayMode::Compact => OverlayMode::Full,
            OverlayMode::Full => OverlayMode::Off,
        }
    }

    pub fn is_open(self) -> bool {
        !matches!(self, OverlayMode::Off)
    }
}

/// One presented frame's timestamped pacing interval for the scrolling frame-time line graph.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameSample {
    /// Seconds elapsed between this frame and the newest sample in the snapshot (`0.0` = newest).
    pub age_secs: f32,
    /// Elapsed time since the previous presented frame, in milliseconds.
    pub dt_ms: f32,
    /// True if this frame missed its target refresh or suffered a major pacing spike.
    pub missed: bool,
}

/// Snapshot of recent frame-to-frame pacing intervals and summary jitter stats over a fixed time
/// window.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PacingSnapshot {
    /// Chronological frame intervals (oldest first, newest last) across `window_secs`.
    pub samples: Vec<FrameSample>,
    /// Horizontal time span represented by the graph in seconds (default `2.5`).
    pub window_secs: f32,
    /// Target interval between presented frames in milliseconds (e.g. 16.67 at 60 Hz, 6.94 at 144 Hz).
    pub target_ms: f32,
    /// Mean frame interval across `samples` (ms).
    pub mean_ms: f32,
    /// Mean absolute deviation of frame intervals from `mean_ms` (ms).
    pub jitter_ms: f32,
    /// 99th-percentile frame interval across `samples` (ms).
    pub p99_ms: f32,
    /// Number of missed or spiked frames in `samples`.
    pub missed: usize,
}

impl PacingSnapshot {
    /// Copies `other` into `self`, reusing `self.samples`'s heap allocation.
    pub fn copy_from(&mut self, other: &PacingSnapshot) {
        self.samples.clone_from(&other.samples);
        self.window_secs = other.window_secs;
        self.target_ms = other.target_ms;
        self.mean_ms = other.mean_ms;
        self.jitter_ms = other.jitter_ms;
        self.p99_ms = other.p99_ms;
        self.missed = other.missed;
    }

    /// Clears the snapshot while retaining `samples`'s allocation.
    pub fn clear(&mut self) {
        self.samples.clear();
        self.window_secs = 0.0;
        self.target_ms = 0.0;
        self.mean_ms = 0.0;
        self.jitter_ms = 0.0;
        self.p99_ms = 0.0;
        self.missed = 0;
    }
}

/// The last second's ticks and frames, for the overlay.
#[derive(Default)]
pub struct Live {
    recent: VecDeque<Tick>,
    /// When the last second's frames were presented.
    frames: VecDeque<Instant>,
    /// The last second's frames' CPU times, and their GPU times as they're read back, with
    /// when each came.
    cpu: VecDeque<(Instant, CpuTimes)>,
    gpu: VecDeque<(Instant, FrameGpu)>,
    /// Timestamp of the last presented frame for interval calculation (cleared across pauses).
    last_frame_at: Option<Instant>,
    /// Rolling time-windowed history of raw presented frame intervals
    /// `(at, dt_ms, missed, frame_number)`.
    pacing_history: VecDeque<(Instant, f32, bool, Option<u64>)>,
    /// Reusable scratch buffer for p99 selection inside [`Live::pacing_snapshot`].
    p99_scratch: Vec<f32>,
}

/// Keeps the last second of `v`, up to `now`.
fn last_second<T>(v: &mut VecDeque<(Instant, T)>, now: Instant) {
    while v
        .front()
        .is_some_and(|(at, _)| now.saturating_duration_since(*at) > Duration::from_secs(1))
    {
        v.pop_front();
    }
}

impl Live {
    /// A frame's CPU times, presented `at`.
    pub fn cpu(&mut self, at: Instant, t: CpuTimes) {
        last_second(&mut self.cpu, at);
        self.cpu.push_back((at, t));
    }

    /// A frame's GPU times, read back `at`.
    pub fn gpu(&mut self, at: Instant, f: FrameGpu) {
        last_second(&mut self.gpu, at);
        self.gpu.push_back((at, f));
    }

    /// The GPU and CPU lines: the last second's means a frame, the GPU's stages largest
    /// first.
    fn frame_costs(&self) -> String {
        let n = self.gpu.len().max(1) as f64;
        let mean = |f: &dyn Fn(&FrameGpu) -> Duration| -> f64 {
            self.gpu.iter().map(|(_, g)| ms(f(g))).sum::<f64>() / n
        };
        let gpu = if self.gpu.is_empty() {
            "GPU -".to_owned()
        } else {
            let mut stages: Vec<(f64, &str)> = Stage::ALL
                .iter()
                .map(|&s| (mean(&|g| g.stage(s)), s.name()))
                .filter(|(v, _)| *v >= 0.005)
                .collect();
            stages.sort_by(|a, b| b.0.total_cmp(&a.0));
            let parts: Vec<String> = stages
                .iter()
                .map(|(v, name)| format!("{name} {v:.2}"))
                .collect();
            format!(
                "GPU {:.2} ms/frame: {}",
                mean(&FrameGpu::busy),
                parts.join(", ")
            )
        };
        let k = self.cpu.len().max(1) as f64;
        let cpu = |f: fn(&CpuTimes) -> Duration| -> String {
            if self.cpu.is_empty() {
                "-".to_owned()
            } else {
                format!(
                    "{:.2}",
                    self.cpu.iter().map(|(_, c)| ms(f(c))).sum::<f64>() / k
                )
            }
        };
        format!(
            "{gpu}\nCPU ms/frame: build {}, swap chain {}, present {}",
            cpu(|c| c.build),
            cpu(|c| c.acquire),
            cpu(|c| c.present)
        )
    }

    /// A frame presented `at` (assuming a 60 Hz frame target).
    #[cfg(test)]
    pub fn frame(&mut self, at: Instant) {
        self.frame_with_target(at, 1000.0 / 60.0, false);
    }

    /// A frame presented `at` against expected `target_ms`, with `missed_hint` when presentation
    /// feedback reported a missed refresh. Gaps over 2000 ms (OS sleeps/suspends) are skipped;
    /// intentional pauses call [`Live::reset_pacing_gap`].
    #[cfg(test)]
    pub fn frame_with_target(&mut self, at: Instant, target_ms: f32, missed_hint: bool) {
        self.frame_with_target_numbered(at, target_ms, missed_hint, None);
    }

    /// Like [`Live::frame_with_target`], also tagging the sample with its swapchain presentation
    /// `number` so asynchronous OS presentation feedback can flag late refreshes via
    /// [`Live::mark_missed`].
    pub fn frame_with_target_numbered(
        &mut self,
        at: Instant,
        target_ms: f32,
        missed_hint: bool,
        number: Option<u64>,
    ) {
        while self
            .frames
            .front()
            .is_some_and(|&f| at.saturating_duration_since(f) > Duration::from_secs(1))
        {
            self.frames.pop_front();
        }
        self.frames.push_back(at);

        if let Some(prev) = self.last_frame_at {
            let dt_ms = at.saturating_duration_since(prev).as_secs_f32() * 1000.0;
            // Pause and load boundaries call `reset_pacing_gap`; keep up to 2 s hitches visible
            // in the graph, p99, and missed count while still filtering multi-second OS sleeps.
            if dt_ms > 0.05 && dt_ms <= 2000.0 {
                let target = target_ms.max(1.0);
                let missed = missed_hint || dt_ms > target * 1.45;
                while self
                    .pacing_history
                    .front()
                    .is_some_and(|(t, _, _, _)| at.saturating_duration_since(*t) > PACING_WINDOW)
                {
                    self.pacing_history.pop_front();
                }
                if self.pacing_history.len() >= PACING_MAX_SAMPLES {
                    self.pacing_history.pop_front();
                }
                self.pacing_history.push_back((at, dt_ms, missed, number));
            }
        }
        self.last_frame_at = Some(at);
    }

    /// Marks the recorded sample for presentation `number` as missed once OS presentation feedback
    /// reports it reached the screen late.
    pub fn mark_missed(&mut self, number: u64) {
        if let Some(entry) = self
            .pacing_history
            .iter_mut()
            .rev()
            .find(|(_, _, _, n)| *n == Some(number))
        {
            entry.2 = true;
        }
    }

    /// Breaks the inter-frame interval chain across a pause without erasing recent history.
    pub fn reset_pacing_gap(&mut self) {
        self.last_frame_at = None;
    }

    /// Snapshot of all raw frame intervals across [`PACING_WINDOW`] and their jitter stats.
    #[cfg(test)]
    pub fn pacing_snapshot(&mut self, target_ms: f32) -> PacingSnapshot {
        let mut out = PacingSnapshot::default();
        self.pacing_snapshot_into(target_ms, &mut out);
        out
    }

    /// Populates `out` with the raw frame intervals across [`PACING_WINDOW`] and their jitter
    /// stats, reusing `out.samples` capacity across frames.
    pub fn pacing_snapshot_into(&mut self, target_ms: f32, out: &mut PacingSnapshot) {
        let target_ms = target_ms.max(1.0);
        let window_secs = PACING_WINDOW.as_secs_f32();
        out.samples.clear();
        out.window_secs = window_secs;
        out.target_ms = target_ms;
        let Some(&(newest, _, _, _)) = self.pacing_history.back() else {
            out.mean_ms = 0.0;
            out.jitter_ms = 0.0;
            out.p99_ms = 0.0;
            out.missed = 0;
            return;
        };
        out.samples.extend(
            self.pacing_history
                .iter()
                .map(|&(at, dt_ms, missed, _)| FrameSample {
                    age_secs: newest.saturating_duration_since(at).as_secs_f32(),
                    dt_ms,
                    missed,
                }),
        );
        let n = out.samples.len();
        let mean_ms = out.samples.iter().map(|s| s.dt_ms).sum::<f32>() / n as f32;
        let jitter_ms = out
            .samples
            .iter()
            .map(|s| (s.dt_ms - mean_ms).abs())
            .sum::<f32>()
            / n as f32;
        self.p99_scratch.clear();
        self.p99_scratch.extend(out.samples.iter().map(|s| s.dt_ms));
        let p99_idx = ((n as f64 * 0.99).ceil() as usize).clamp(1, n) - 1;
        let (_, p99, _) = self
            .p99_scratch
            .select_nth_unstable_by(p99_idx, f32::total_cmp);
        out.mean_ms = mean_ms;
        out.jitter_ms = jitter_ms;
        out.p99_ms = *p99;
        out.missed = out.samples.iter().filter(|s| s.missed).count();
    }

    pub fn tick(&mut self, t: Tick) {
        if self.recent.len() == 60 {
            self.recent.pop_front();
        }
        self.recent.push_back(t);
    }

    /// Rolling last-second summary for the CRT-feel calculator:
    /// `(mean_input_ms, mean_shown_ms, shown_measured, adapter_hz)`.
    pub fn snapshot(&self) -> (Option<f64>, Option<f64>, bool, Option<f64>) {
        fn mean_iter(iter: impl Iterator<Item = Duration>) -> Option<f64> {
            let (sum, n) = iter.fold((Duration::ZERO, 0usize), |(s, n), d| (s + d, n + 1));
            (n > 0).then(|| ms(sum) / n as f64)
        }
        let r = &self.recent;
        let input = mean_iter(r.iter().filter_map(|t| t.ages.adapter))
            .or_else(|| mean_iter(r.iter().filter_map(|t| t.ages.keyboard.or(t.ages.gamepad))));
        let shown = mean_iter(r.iter().filter_map(|t| t.frame?.shown));
        let (measured, all) = r
            .iter()
            .filter_map(|t| t.frame.filter(|f| f.shown.is_some()))
            .fold((0, 0), |(m, n), f| (m + usize::from(f.measured), n + 1));
        let shown_measured = all > 0 && measured * 2 > all;
        let adapter_hz = match (r.front(), r.back()) {
            (Some(a), Some(b)) => match (a.at, b.at, a.adapter_reports, b.adapter_reports) {
                (Some(t0), Some(t1), Some(n0), Some(n1)) if t1 > t0 => {
                    Some((n1 - n0) as f64 / (t1 - t0).as_secs_f64())
                }
                _ => None,
            },
            _ => None,
        };
        (input, shown, shown_measured, adapter_hz)
    }

    /// The overlay's lines: the last second's means, and `display`, what's known of it.
    pub fn text(
        &self,
        present_mode: &str,
        added_delay: u32,
        sim_delay: f32,
        display: &str,
    ) -> String {
        fn mean_iter(iter: impl Iterator<Item = Duration>) -> Option<f64> {
            let (sum, n) = iter.fold((Duration::ZERO, 0usize), |(s, n), d| (s + d, n + 1));
            (n > 0).then(|| ms(sum) / n as f64)
        }
        let show = |v: Option<f64>| v.map_or("-".to_owned(), |v| format!("{v:.1} ms"));
        let r = &self.recent;
        let (input, shown, shown_measured, adapter_hz) = self.snapshot();
        let presented = mean_iter(r.iter().filter_map(|t| Some(t.frame?.presented)));
        let how = if shown_measured {
            "measured"
        } else {
            "estimated"
        };
        let audio = mean_iter(r.iter().filter_map(|t| Some(t.audio?.total())));
        let underruns = r.back().and_then(|t| t.audio).map_or(0, |a| a.underruns);
        let rate = adapter_hz.map_or(String::new(), |hz| format!(", {hz:.0} Hz"));
        // Events a second over the span from the first to the last.
        let per_second =
            |first: Option<Instant>, last: Option<Instant>, n: usize| match (first, last) {
                (Some(a), Some(b)) if b > a && n > 1 => {
                    format!("{:.0}", (n - 1) as f64 / (b - a).as_secs_f64())
                }
                _ => "-".to_owned(),
            };
        let ticks = r.iter().filter_map(|t| t.at);
        let tick_rate = per_second(
            ticks.clone().next(),
            ticks.clone().next_back(),
            ticks.count(),
        );
        let f = &self.frames;
        let frame_rate = per_second(f.front().copied(), f.back().copied(), f.len());
        let delay_str = if sim_delay > 0.0 {
            format!("added delay {added_delay} (+{sim_delay:.2}f sim)")
        } else {
            format!("added delay {added_delay}")
        };
        format!(
            "{tick_rate} ticks/s, {frame_rate} frames/s\n{}\ninput age {}{rate}\ntick to present {}, to screen ({how}) {}\naudio queue {}, underruns {underruns}\n{present_mode}, {delay_str}\n{display}",
            self.frame_costs(),
            show(input),
            show(presented),
            show(shown),
            show(audio),
        )
    }
    /// Concise 2-line telemetry summary for the Compact F3 overlay beneath the pacing bars.
    pub fn compact_text(
        &self,
        added_delay: u32,
        sim_delay: f32,
        pacing: &PacingSnapshot,
    ) -> String {
        let show = |v: Option<f64>| v.map_or("-".to_owned(), |v| format!("{v:.1} ms"));
        let (input, shown, shown_measured, _) = self.snapshot();
        let how = if shown_measured { "meas" } else { "est" };
        let f = &self.frames;
        let fps = match (f.front().copied(), f.back().copied()) {
            (Some(a), Some(b)) if b > a && f.len() > 1 => {
                format!("{:.0}", (f.len() - 1) as f64 / (b - a).as_secs_f64())
            }
            _ if !pacing.samples.is_empty() && pacing.mean_ms > 0.1 => {
                format!("{:.0}", 1000.0 / pacing.mean_ms)
            }
            _ => "-".to_owned(),
        };
        let line1 = if pacing.samples.is_empty() {
            format!("{fps} fps · waiting for frames")
        } else {
            let missed = if pacing.missed > 0 {
                format!(" · {} missed", pacing.missed)
            } else {
                String::new()
            };
            format!(
                "{fps} fps · {:.1} ms (±{:.2} ms, p99 {:.1}){missed}",
                pacing.mean_ms, pacing.jitter_ms, pacing.p99_ms
            )
        };
        let delay_str = if sim_delay > 0.0 {
            format!("{added_delay}+{sim_delay:.2}f")
        } else {
            format!("{added_delay}f")
        };
        format!(
            "{line1}\ninput {} · screen ({how}) {} · delay {delay_str}",
            show(input),
            show(shown),
        )
    }
}

// Scrolling frame-pacing line/area colors (warm steady gold, amber jitter, coral-red spike/miss).
const COL_TRACE_STEADY: egui::Color32 = egui::Color32::from_rgb(0xE2, 0xA8, 0x6B);
const COL_TRACE_JITTER: egui::Color32 = egui::Color32::from_rgb(0xF2, 0x80, 0x38);
const COL_TRACE_SPIKE: egui::Color32 = egui::Color32::from_rgb(0xEC, 0x4E, 0x4E);

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum SampleSeverity {
    Steady = 0,
    Jitter = 1,
    Spike = 2,
}

fn sample_severity(sample: FrameSample, target_ms: f32, jitter_warn: f32) -> SampleSeverity {
    if sample.missed || sample.dt_ms > target_ms * 1.35 || sample.dt_ms < target_ms * 0.65 {
        SampleSeverity::Spike
    } else if (sample.dt_ms - target_ms).abs() > jitter_warn {
        SampleSeverity::Jitter
    } else {
        SampleSeverity::Steady
    }
}

fn severity_color(sev: SampleSeverity) -> egui::Color32 {
    match sev {
        SampleSeverity::Steady => COL_TRACE_STEADY,
        SampleSeverity::Jitter => COL_TRACE_JITTER,
        SampleSeverity::Spike => COL_TRACE_SPIKE,
    }
}

/// Draws the scrolling time-based frame-pacing line/area graph (every raw frame plotted at its
/// actual wall-clock timestamp over `pacing.window_secs`, oldest on left, newest on right).
/// Used by both the Settings CRT latency guide (`hud_style = false`) and the F3 overlay
/// (`hud_style = true`).
pub fn draw_pacing_graph(ui: &mut egui::Ui, pacing: &PacingSnapshot, height: f32, hud_style: bool) {
    let width = ui.available_width().max(220.0);
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
    let painter = ui.painter_at(rect);

    let bg = if hud_style {
        egui::Color32::from_rgba_unmultiplied(12, 12, 16, 175)
    } else {
        ui.visuals().extreme_bg_color
    };
    let text_col = if hud_style {
        egui::Color32::from_rgb(0xDF, 0xDF, 0xE5)
    } else {
        ui.visuals().text_color()
    };
    let weak_col = if hud_style {
        egui::Color32::from_rgb(0xA4, 0xA4, 0xB0)
    } else {
        ui.visuals().weak_text_color()
    };
    let rule_col = weak_col.gamma_multiply(0.42);

    painter.rect_filled(rect, 4.0, bg);

    let pad_x = 6.0;
    let header_h = 14.0;
    let pad_bottom = 4.0;
    let plot = egui::Rect::from_min_max(
        egui::pos2(rect.left() + pad_x, rect.top() + header_h),
        egui::pos2(rect.right() - pad_x, rect.bottom() - pad_bottom),
    );
    let target_ms = pacing.target_ms.max(1.0);
    let target_hz = (1000.0 / target_ms).round();
    let window_secs = if pacing.window_secs > 0.1 {
        pacing.window_secs
    } else {
        PACING_WINDOW.as_secs_f32()
    };

    // Header row inside the top of the graph box: target rate on left, live jitter on right.
    painter.text(
        egui::pos2(plot.left(), rect.top() + 2.0),
        egui::Align2::LEFT_TOP,
        format!("{target_hz:.0} Hz · {target_ms:.1} ms"),
        egui::FontId::monospace(10.0),
        weak_col,
    );
    if !pacing.samples.is_empty() {
        let right_text = if pacing.missed > 0 {
            format!("±{:.2} ms · {} missed", pacing.jitter_ms, pacing.missed)
        } else {
            format!("±{:.2} ms", pacing.jitter_ms)
        };
        let right_col = if pacing.missed > 0 {
            COL_TRACE_SPIKE
        } else {
            text_col
        };
        painter.text(
            egui::pos2(plot.right(), rect.top() + 2.0),
            egui::Align2::RIGHT_TOP,
            right_text,
            egui::FontId::monospace(10.0),
            right_col,
        );
    }

    // Y scale: target line sits near 54% height so steady frames sit cleanly in the middle while
    // 1.5x-1.85x spikes rise clearly above the target line without cramping normal motion.
    let scale_max_ms = target_ms * 1.85;
    let y_of = |dt_ms: f32| -> f32 {
        let frac = (dt_ms / scale_max_ms).clamp(0.0, 1.0);
        plot.bottom() - frac * plot.height()
    };
    let x_of = |age_secs: f32| -> f32 {
        let frac = (age_secs / window_secs).clamp(0.0, 1.0);
        plot.right() - frac * plot.width()
    };
    let target_y = y_of(target_ms);

    // Baseline and dashed horizontal target rule.
    painter.line_segment(
        [
            egui::pos2(plot.left(), plot.bottom()),
            egui::pos2(plot.right(), plot.bottom()),
        ],
        egui::Stroke::new(1.0, rule_col),
    );
    let mut dash_x = plot.left();
    while dash_x < plot.right() {
        let seg_end = (dash_x + 4.0).min(plot.right());
        painter.line_segment(
            [egui::pos2(dash_x, target_y), egui::pos2(seg_end, target_y)],
            egui::Stroke::new(1.0, rule_col),
        );
        dash_x += 7.0;
    }

    if pacing.samples.is_empty() {
        let waiting = if hud_style {
            "Waiting for frames..."
        } else {
            crate::text::Text::CrtPacingWaiting.get()
        };
        painter.text(
            plot.center(),
            egui::Align2::CENTER_CENTER,
            waiting,
            egui::FontId::proportional(11.0),
            weak_col,
        );
        return;
    }

    let jitter_warn = (target_ms * 0.12).max(0.8);
    let fade_span = (window_secs * 0.12).min(0.3);
    let left_fade = |age_secs: f32| -> f32 {
        let remaining = (window_secs - age_secs).max(0.0);
        if remaining < fade_span {
            0.15 + (remaining / fade_span) * 0.85
        } else {
            1.0
        }
    };

    // Single mesh for the translucent gradient fill beneath the continuous frametime curve,
    // followed by crisp anti-aliased line segments painted on top.
    let mut fill_mesh = egui::Mesh::default();
    let mut segments: Vec<(egui::Pos2, egui::Pos2, f32, egui::Color32)> =
        Vec::with_capacity(pacing.samples.len());
    let mut prev: Option<(FrameSample, egui::Pos2, SampleSeverity, f32)> = None;

    for &sample in &pacing.samples {
        let pos = egui::pos2(x_of(sample.age_secs), y_of(sample.dt_ms));
        let sev = sample_severity(sample, target_ms, jitter_warn);
        let fade = left_fade(sample.age_secs);

        if let Some((p_sample, p_pos, p_sev, p_fade)) = prev {
            // Break the curve cleanly across pauses (> 250 ms timestamp gap) so we don't draw a
            // misleading line across paused time.
            let gap_secs = (p_sample.age_secs - sample.age_secs).abs();
            if gap_secs <= 0.25 {
                let seg_sev = p_sev.max(sev);
                let col = severity_color(seg_sev);
                let seg_fade = p_fade.min(fade);

                let top_alpha0 = ((if hud_style { 50.0 } else { 42.0 }) * p_fade) as u8;
                let top_alpha1 = ((if hud_style { 50.0 } else { 42.0 }) * fade) as u8;
                let bot_alpha0 = (6.0 * p_fade) as u8;
                let bot_alpha1 = (6.0 * fade) as u8;

                let top0 =
                    egui::Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), top_alpha0);
                let top1 =
                    egui::Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), top_alpha1);
                let bot0 =
                    egui::Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), bot_alpha0);
                let bot1 =
                    egui::Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), bot_alpha1);

                let base = fill_mesh.vertices.len() as u32;
                fill_mesh.colored_vertex(p_pos, top0);
                fill_mesh.colored_vertex(pos, top1);
                fill_mesh.colored_vertex(egui::pos2(pos.x, plot.bottom()), bot1);
                fill_mesh.colored_vertex(egui::pos2(p_pos.x, plot.bottom()), bot0);
                fill_mesh.add_triangle(base, base + 1, base + 2);
                fill_mesh.add_triangle(base, base + 2, base + 3);

                let stroke_w = match seg_sev {
                    SampleSeverity::Steady => 1.5,
                    SampleSeverity::Jitter => 1.75,
                    SampleSeverity::Spike => 2.0,
                };
                segments.push((p_pos, pos, stroke_w, col.gamma_multiply(seg_fade)));
            }
        }
        prev = Some((sample, pos, sev, fade));
    }

    if !fill_mesh.is_empty() {
        painter.add(egui::Shape::mesh(fill_mesh));
    }
    for (p0, p1, stroke_w, col) in segments {
        painter.line_segment([p0, p1], egui::Stroke::new(stroke_w, col));
    }

    if pacing.samples.len() == 1
        && let Some((_, pos, sev, _)) = prev
    {
        painter.circle_filled(pos, 2.0, severity_color(sev));
    }

    // Interactive crosshair + tooltip in Settings (`!hud_style`).
    if !hud_style
        && let Some(hover) = response.hover_pos()
        && plot.contains(hover)
    {
        let nearest = pacing.samples.iter().copied().min_by(|a, b| {
            (x_of(a.age_secs) - hover.x)
                .abs()
                .total_cmp(&(x_of(b.age_secs) - hover.x).abs())
        });
        if let Some(sample) = nearest {
            let sx = x_of(sample.age_secs);
            let sy = y_of(sample.dt_ms);
            if (sx - hover.x).abs() <= 10.0 {
                let sev = sample_severity(sample, target_ms, jitter_warn);
                let col = severity_color(sev);
                painter.line_segment(
                    [egui::pos2(sx, plot.top()), egui::pos2(sx, plot.bottom())],
                    egui::Stroke::new(1.0, weak_col.gamma_multiply(0.55)),
                );
                painter.circle_filled(egui::pos2(sx, sy), 3.0, col);
                let miss_str = if sample.missed { " — missed" } else { "" };
                response.on_hover_text(format!(
                    "-{:.2} s: {:.2} ms (target {target_ms:.2} ms){miss_str}",
                    sample.age_secs, sample.dt_ms
                ));
            }
        }
    }
}

/// Draws the F3 performance/latency overlay (scrolling pacing line graph + Compact or Full text)
/// in the frame's top left corner, over the game frame.
#[allow(clippy::too_many_arguments)]
pub fn overlay(
    painter: &mut Painter,
    gpu: &Gpu,
    mode: OverlayMode,
    pacing: &PacingSnapshot,
    text: &str,
    view: &wgpu::TextureView,
    w: u32,
    h: u32,
    scale: f32,
) -> Option<wgpu::SubmissionIndex> {
    let (input, _) = crate::present::overlay_input(&painter.ctx, w, h, scale);
    let out = painter.ctx.run_ui(input, |ui| {
        egui::Area::new(egui::Id::new("latency"))
            .fixed_pos([8.0, 8.0])
            .show(ui.ctx(), |ui| {
                egui::Frame::new()
                    .fill(egui::Color32::from_black_alpha(195))
                    .corner_radius(4.0)
                    .inner_margin(8.0)
                    .show(ui, |ui| {
                        let graph_w = match mode {
                            OverlayMode::Compact => 300.0,
                            OverlayMode::Full | OverlayMode::Off => 340.0,
                        };
                        let graph_h = match mode {
                            OverlayMode::Compact => 48.0,
                            OverlayMode::Full | OverlayMode::Off => 52.0,
                        };
                        ui.set_min_width(graph_w);
                        ui.allocate_ui(egui::vec2(graph_w, graph_h), |ui| {
                            draw_pacing_graph(ui, pacing, graph_h, true);
                        });
                        ui.add_space(4.0);
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(text)
                                    .monospace()
                                    .size(if mode == OverlayMode::Compact {
                                        11.5
                                    } else {
                                        12.0
                                    })
                                    .color(egui::Color32::WHITE),
                            )
                            .extend(),
                        );
                    });
            });
    });
    painter.paint(gpu, out, view, w, h)
}

/// A measure's median, 99th percentile and worst.
struct Dist {
    n: usize,
    p50: Duration,
    p99: Duration,
    max: Duration,
    mean: Duration,
}

impl Dist {
    fn of(mut v: Vec<Duration>) -> Option<Dist> {
        if v.is_empty() {
            return None;
        }
        v.sort();
        let at = |p: f64| v[((v.len() as f64 * p).ceil() as usize).clamp(1, v.len()) - 1];
        Some(Dist {
            n: v.len(),
            p50: at(0.5),
            p99: at(0.99),
            max: v[v.len() - 1],
            mean: v.iter().sum::<Duration>() / v.len() as u32,
        })
    }
}

impl std::fmt::Display for Dist {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(
            f,
            "mean {:.2} ms, p50 {:.2}, p99 {:.2}, max {:.2} ({} samples)",
            ms(self.mean),
            ms(self.p50),
            ms(self.p99),
            ms(self.max),
            self.n
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_and_summary() {
        let dir = std::env::temp_dir().join(format!("melee-hd-latency-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("log.csv");
        let mut log = Log::create(path.to_str().unwrap()).unwrap();
        log.present_mode = "Mailbox".into();
        let t0 = Instant::now();
        for i in 0..120u32 {
            log.tick(Tick {
                at: Some(t0 + Duration::from_micros(16_667 * u64::from(i))),
                late: Duration::from_micros(100),
                ages: InputAges {
                    adapter: Some(Duration::from_micros(500 + u64::from(i % 8) * 100)),
                    ..InputAges::default()
                },
                adapter_reports: Some(u64::from(i) * 1000 / 60),
                sim: Duration::from_millis(1),
                frame: (i % 2 == 0).then_some(FrameTimes {
                    rendered: Duration::from_millis(4),
                    acquire: Duration::ZERO,
                    presented: Duration::from_millis(5),
                    ready: Some(Duration::from_millis(6)),
                    target: Some(Duration::from_millis(7)),
                    shown: Some(Duration::from_millis(7)),
                    measured: i % 4 == 0,
                    missed: Some(i == 10),
                }),
                audio: None,
                length: Some(Duration::from_micros(16_683)),
                samples: Some(533),
            });
        }
        let mut live = Live::default();
        for t in &log.rows {
            live.tick(*t);
        }
        for i in 0..200u64 {
            live.frame(t0 + Duration::from_micros(11_111 * i));
        }
        let text = live.text(
            "Mailbox",
            0,
            0.0,
            "display 144 Hz, fixed refresh (measured)",
        );
        assert!(
            text.starts_with("60 ticks/s, 90 frames/s\nGPU -\n"),
            "{text}"
        );
        let us = Duration::from_micros;
        for i in 0..4u64 {
            let mut g = FrameGpu::default();
            g.stages[Stage::Scene as usize] = us(5000 + 1000 * i);
            g.stages[Stage::Xfb as usize] = us(500);
            g.stages[Stage::Present as usize] = us(250);
            live.gpu(t0 + us(10_000 * i), g);
            let c = CpuTimes {
                build: us(2000),
                acquire: us(100),
                present: us(300),
            };
            live.cpu(t0 + us(10_000 * i), c);
        }
        let text = live.text(
            "Mailbox",
            0,
            0.0,
            "display 144 Hz, fixed refresh (measured)",
        );
        assert!(
            text.contains("\nGPU 7.25 ms/frame: scene 6.50, XFB copy 0.50, present 0.25\nCPU ms/frame: build 2.00, swap chain 0.10, present 0.30\n"),
            "{text}"
        );
        assert!(text.contains("input age 0.9 ms, 1000 Hz"), "{text}");
        assert!(text.contains("tick to present 5.0 ms"), "{text}");
        // Half the frames measured is not most.
        assert!(text.contains("to screen (estimated) 7.0 ms"), "{text}");
        assert!(
            text.ends_with("\ndisplay 144 Hz, fixed refresh (measured)"),
            "{text}"
        );
        let mut all = Live::default();
        for t in &log.rows {
            let mut t = *t;
            if let Some(f) = &mut t.frame {
                f.measured = true;
            }
            all.tick(t);
        }
        assert!(
            all.text("Mailbox", 1, 0.3, "")
                .contains("to screen (measured) 7.0 ms")
        );
        assert!(
            all.text("Mailbox", 1, 0.3, "")
                .contains("added delay 1 (+0.30f sim)")
        );
        let summary = log.summary();
        assert!(summary.contains("120 ticks, 60 frames"), "{summary}");
        assert!(
            summary.contains("adapter: 1000 reports a second"),
            "{summary}"
        );
        assert!(summary.contains("tick start to presented"), "{summary}");
        assert!(
            summary.contains("tick start to shown (measured)"),
            "{summary}"
        );
        assert!(
            summary.contains("tick start to shown (estimated)"),
            "{summary}"
        );
        assert!(
            summary.contains("shown times: estimated (no presentation feedback here)"),
            "{summary}"
        );
        log.feedback = Some("DXGI frame statistics");
        log.display = "variable refresh (measured)".into();
        let summary = log.summary();
        assert!(
            summary.contains("shown times: measured by DXGI frame statistics for 30 of 60 frames, the rest estimated; display: variable refresh (measured)"),
            "{summary}"
        );
        assert!(!summary.contains("measured late on screen"), "{summary}");
        log.counts.shown_late(true);
        log.counts.shown_late(false);
        let summary = log.summary();
        assert!(
            summary.contains("frames measured late on screen though the GPU finished them in time: 1; refreshes left empty for the frames queued behind a late one: 2"),
            "{summary}"
        );
        log.finish();
        let csv = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = csv.lines().collect();
        assert_eq!(lines.len(), 121);
        assert!(lines[0].ends_with(",shown_measured"));
        assert!(lines[1].ends_with(",1") && lines[3].ends_with(",0") && lines[2].ends_with(','));
        assert_eq!(
            lines[0].split(',').count(),
            lines[1].split(',').count(),
            "{}",
            lines[1]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn overlay_mode_cycles_off_compact_full_off() {
        assert!(!OverlayMode::Off.is_open());
        assert_eq!(OverlayMode::Off.next(), OverlayMode::Compact);
        assert!(OverlayMode::Compact.is_open());
        assert_eq!(OverlayMode::Compact.next(), OverlayMode::Full);
        assert!(OverlayMode::Full.is_open());
        assert_eq!(OverlayMode::Full.next(), OverlayMode::Off);
    }

    #[test]
    fn pacing_history_tracks_jitter_ignores_pauses_and_keeps_time_window() {
        let mut live = Live::default();
        let mut t = Instant::now();
        let target = 1000.0 / 144.0;
        live.frame_with_target(t, target, false);
        // Simulate 4 seconds at ~144 Hz (~576 frames), with one 14 ms hitch near the end.
        for i in 0..576u64 {
            let step_us = if i == 500 {
                14_000
            } else if i % 2 == 0 {
                6_700
            } else {
                7_200
            };
            t += Duration::from_micros(step_us);
            live.frame_with_target(t, target, false);
        }
        // A 3-second OS sleep gap must not add a giant spike, while a real 400 ms hitch does.
        t += Duration::from_secs(3);
        live.frame_with_target(t, target, false);
        // Nor should an explicit pause reset drop history.
        live.reset_pacing_gap();
        t += Duration::from_millis(50);
        live.frame_with_target(t, target, false);

        let snap = live.pacing_snapshot(target);
        // 2.5 s at 144 Hz holds ~360 raw frames (not capped at 60).
        assert!(
            snap.samples.len() > 300 && snap.samples.len() <= 370,
            "samples={}",
            snap.samples.len()
        );
        assert_eq!(snap.missed, 1);
        assert!((snap.window_secs - 2.5).abs() < 1e-3);
        assert!(snap.samples.first().unwrap().age_secs <= 2.51);
        assert!(snap.samples.last().unwrap().age_secs.abs() < 1e-4);
        assert!((snap.mean_ms - 6.97).abs() < 0.15, "mean={}", snap.mean_ms);
        assert!(
            snap.jitter_ms > 0.2 && snap.jitter_ms < 0.6,
            "jitter={}",
            snap.jitter_ms
        );
        assert!(snap.p99_ms >= 7.1, "p99={}", snap.p99_ms);

        let compact = live.compact_text(1, 0.25, &snap);
        assert!(compact.contains("1 missed"), "{compact}");
        assert!(compact.contains("delay 1+0.25f"), "{compact}");

        // A real 400 ms shader/hitch stall (previously hidden by the 250 ms filter) is recorded
        // (the earlier 3 s sleep pushed the previous hitch outside the 2.5 s window).
        t += Duration::from_millis(400);
        live.frame_with_target(t, target, false);
        let snap2 = live.pacing_snapshot(target);
        assert_eq!(snap2.missed, 1);
        assert!(snap2.samples.last().unwrap().dt_ms >= 399.0);
        assert!(snap2.p99_ms >= 399.0, "p99={}", snap2.p99_ms);

        // Presentation feedback can retroactively mark a steady-interval frame as missed.
        t += Duration::from_micros(6944);
        live.frame_with_target_numbered(t, target, false, Some(77));
        assert_eq!(live.pacing_snapshot(target).missed, 1);
        live.mark_missed(77);
        assert_eq!(live.pacing_snapshot(target).missed, 2);

        // Reusing a PacingSnapshot buffer yields the exact same result without reallocating.
        let expected = live.pacing_snapshot(target);
        let mut reused = PacingSnapshot::default();
        live.pacing_snapshot_into(target, &mut reused);
        assert_eq!(reused, expected);
        let ptr_before = reused.samples.as_ptr();
        let cap_before = reused.samples.capacity();
        live.pacing_snapshot_into(target, &mut reused);
        assert_eq!(reused, expected);
        assert_eq!(reused.samples.as_ptr(), ptr_before);
        assert_eq!(reused.samples.capacity(), cap_before);
    }
}
