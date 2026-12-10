//! melee-hd's player library: Melee from power-on in a window, or a VS match.
//!
//! Downstream binaries depending on `melee-player` with `default-features = false` must supply
//! their own binary-level platform configuration:
//! - Windows GUI subsystem: `#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]`
//!   in the binary crate root (`src/main.rs`).
//! - Windows dual-GPU hint exports (`NvOptimusEnablement`, `AmdPowerXpressRequestHighPerformance`)
//!   plus Windows icon/manifest resources if desired.
//! - macOS first-thread stack size linker flag (`-Wl,-stack_size,0x20000000`, matching
//!   [`GAME_STACK`], 512 MiB) in the binary crate's `build.rs`.
//!
//! ```text
//! melee-hd [--saves DIR] [--no-session-record]     boots Melee from power-on with the native save
//! melee-hd [--p1 fox] [--p2 marth] [--stage fd] [--stocks 4] [--minutes 8] [--disc ISO]
//!          [--replay FILE.slp] [--widescreen | --aspect W:H] [--no-screen-shake] [--pal-stock-icons] [--scale N] [--msaa 4] [--renderer fast|exact] [--one-thread]
//!          [--texture-filtering off|2|4|8|16] [--supersampling off|2|4] [--sharpening off|STRENGTH]
//!          [--screen-filter none|crt|crt-royale|PRESET.slangp]
//!          [--no-adapter] [--mute] [--size WxH] [--fullscreen] [--disc-speed fast|fast-flat|drive] [--ticks N]
//! melee-hd --bench TICKS [--size WxH] [--resize-at TICK:WxH] [...]
//!                                               plays headless, timing each frame
//! melee-hd --settings-shot FILE.png [--size WxH] draws the settings panel to a PNG
//! latency: [--latency-log FILE.csv] [--latency-overlay] [--present mailbox|fifo|immediate]
//!          [--reflex off|on|boost] [--added-delay FRAMES] [--audio-exclusive]
//!          [--tick-timing timer|auto|refresh|vrr] [--jit-margin MS] [--probe-flash]
//! frames: [--high-refresh on|off|interpolate|extrapolate] [--frames-per-tick N (with --bench)]
//! debug:   [--flicker-scan]
//! perf:    [--perf-report FILE] [--refresh HZ] [--seed N]
//! ```
//!
//! The disc comes from `--disc`, else `SSBM_DISC`, else the settings folder, where the disc
//! picker keeps the one it asks for the first time ([`settings`]). Characters and stages are melee-sim's
//! `game::roster`, what it has ported (`--help` lists them); a match the command line names is a
//! developer's. With no `--p1` to `--p4`, `--stage`, `--replay` or `--inputs`, Melee boots from
//! power-on with the native save ([`saves`]), its menus gated where they lead into unported
//! code ([`gates`]), each session recorded ([`session_rec`]); Esc opens the settings ([`front`]),
//! and so do Z on Melee's Options list and Z held in its main menu ([`hooks`]), the panel then
//! worked from a controller too ([`pad_nav`]).
//! Controllers: GameCube controllers on a Wii U adapter play their own ports;
//! gamepads and the keyboard play the first ports left (arrows: stick, IJKL: C-stick, X/Z/C/S:
//! A/B/X/Y, D: Z, Q/W: L/R, Enter: start, left shift: half stick). F11 or Alt+Enter toggles
//! borderless fullscreen; F12 saves a bug capture ([`capture`]), and `--flicker-scan` saves one by
//! itself when a presented frame drops out for one frame ([`flicker`]). Escape opens the settings
//! over Melee, or quits a match the command line named.
//!
//! The disc reads at a drive's pace, as ssbm-rs's window reads it, which the music needs
//! (`melee_sim::audio::clock::DiscSpeed`), but in a replay's match, which reads at Slippi's
//! fast disc speed as Slippi Dolphin's playback and the replay checks do; `--disc-speed`
//! sets either for any match (or `fast-flat`, the flat model ssbm-rs's older sessions ran at).
//!
//! Frames are shown at the game's 73:60, pillarboxed; `--widescreen` (16:9) or `--aspect W:H`
//! widens the drawn cameras to a wider aspect, and `--aspect 4:3` stretches the picture to 4:3
//! ([`present::Aspect`]). `--no-screen-shake` and `--pal-stock-icons` turn on Slippi's two
//! cosmetic codes, which the frames do (`melee_render::cosmetic`).
//!
//! The loop keeps latency as short as it can: each tick reads the controllers just before it
//! runs, and the frame it renders is drawn and presented at once, on a swap chain one frame deep
//! (mailbox by default, `--present` picks; [`present::Present`]). Ticks run just in time for the
//! refresh that shows their frame, the settings' default ([`jit`], `--tick-timing`), waited for
//! precisely ([`timing`]), or on a fixed 60 Hz timer, the command line's default. `--added-delay N` adds input
//! latency back on purpose, `--latency-log FILE` measures it all ([`latency`]), and F3 shows
//! the measures over the frame, with each frame's GPU time by stage.
//!
//! `--perf-report FILE` measures a run in the window as it plays ([`perf`]): with a replay, or a
//! match with a fixed `--seed` and no one at the controllers, and `--ticks`, a repeatable
//! benchmark. `--refresh HZ` draws Interpolate's and Extrapolate's frames at that
//! rate instead of the display's.
//!
//! `--high-refresh on` (or `extrapolate`) draws frames at the display's rate between the latest
//! tick and a prediction of the next (`melee_render::predict`), each placed by when it reaches
//! the screen ([`pacing`]): the settings panel's High refresh, on by default. `interpolate`, for
//! developers, draws them between the last two ticks; off, the command line's default, draws a
//! frame a tick.
//!
//! The release build on Windows opens no console window; started from a terminal it prints to
//! the terminal, and double-clicked it logs to the settings folder ([`console`]).

mod ahead;
#[cfg(test)]
mod ahead_tests;
mod bench_frames;
mod capture;
mod channel;
mod cli;
mod comm;
#[cfg(test)]
mod comm_tests;
mod console;
mod controllers;
#[cfg(test)]
mod cosmetic_tests;
mod crt_feel;
mod cursor;
mod dialogs;
mod display;
#[cfg(test)]
mod display_tests;
mod dolphin;
mod dump;
#[cfg(windows)]
mod early;
pub mod ext;
mod feedback;
mod flicker;
mod fonts;
mod front;
mod gates;
mod handoff;
mod holds;
mod hooks;
mod jit;
mod latency;
#[cfg(test)]
mod live_tests;
mod load;
#[cfg(test)]
mod load_tests;
mod monitor;
mod paced;
#[cfg(test)]
mod paced_tests;
mod pacing;
mod pad_nav;
mod perf;
mod phob_ui;
mod pipelines;
mod power;
#[cfg(test)]
mod power_tests;
#[cfg(test)]
mod predict_tests;
#[cfg(test)]
mod prepare_tests;
mod present;
mod priority;
mod probe;
mod progress;
mod quick;
#[cfg(test)]
mod rebind_tests;
#[cfg(test)]
mod record_tests;
mod recording;
mod recordings;
mod reflex;
mod report;
mod restore;
#[cfg(test)]
mod roster_tests;
mod saves;
#[cfg(test)]
mod seek_tests;
mod session;
mod session_rec;
mod settings;
mod sound;
#[cfg(test)]
mod state_only_tests;
mod text;
mod timing;
mod ui;
mod update;
mod viewer;

use std::collections::VecDeque;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use melee_data::disc::Disc;
use melee_input::Inputs;
use melee_render::blend::Blend;
use melee_render::frame::Frames;
use melee_render::gpu::Gpu;
use melee_render::predict::Cost;
use melee_sim::game::roster;
use melee_sim::game::state::Ruleset;
#[cfg(test)]
use melee_sim::gekko_fp::FpMode;
use winit::application::ApplicationHandler;
use winit::event::{ElementState, KeyEvent, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::WindowId;

#[cfg(test)]
pub(crate) use cli::parse_args_from;
pub(crate) use cli::{Args, parse_args, settings_of, usage, with_settings};
pub(crate) use session::{
    ConsoleView, ResetFpMode, Scene, SceneRest, Session, Snap, cosmetic_frames, engine_tick,
    fill_back, follow_live, give_snapshot, gpu_for, melee_time, panic_text, prepare_match,
    saves_replays, scale_for,
};
#[cfg(test)]
pub(crate) use session::{bench_follow, replay_fp};

pub use egui;
pub use ext::{
    Brand, CosmeticOverrides, Extension, FriendlyIndicator, FriendlyKind, HeadlessConsoleSession,
    HeadlessStep, HudContext, MenuAction, MenuIntercept, MenuPlace, NoopExtension,
    OnlineMatchConfig, OnlinePlayer, PanelContext, Snapshot, SnapshotError, TabSpec, TickContext,
    TickExtension, TickOutcome, brand,
};
pub use melee_input;
pub use melee_render;
pub use melee_sim;
pub use melee_slippi;

/// Ticks a second: the engine's pad-polling rate.
const TICK_RATE: f64 = 60.0;

/// The stack the game runs on: the simulation recurses as the original does (joint trees).
///
/// Downstream macOS binaries must request at least this stack size from the linker
/// (`-Wl,-stack_size,0x20000000`) because winit requires running on the process's first thread.
pub const GAME_STACK: usize = 512 << 20;

/// Builds a fresh [`Frames`] with brand-level presentation defaults applied (`no_deflicker`).
fn new_frames() -> Frames {
    let mut frames = Frames::new();
    frames.hsd.no_deflicker = !ext::brand().default_deflicker;
    frames
}

/// Runs a test's body on the game's stack ([`GAME_STACK`]), as every test that starts a
/// [`Session`] does: a test thread's is the standard library's 2 MiB. The tests' sessions share
/// the bytes of the disc's files (`melee_data::archive::share_data`): a console's are about
/// 1 GB, and tests run several at once.
#[cfg(test)]
fn on_game_stack(body: impl FnOnce() + Send + 'static) {
    melee_data::archive::share_data();
    std::thread::Builder::new()
        .stack_size(GAME_STACK)
        .spawn(body)
        .expect("the test's thread")
        .join()
        .unwrap_or_else(|p| std::panic::resume_unwind(p));
}

/// A key's name as the keyboard controller's bindings name it: winit's for its key code (`KeyX`,
/// `ArrowLeft`), which the default bindings use (`melee_input::Bindings::keyboard`).
fn key_name(code: KeyCode) -> String {
    format!("{code:?}")
}

/// The frame time statistics the loop logs.
#[derive(Default)]
struct Stats {
    ticks: u64,
    frames: u64,
    work: Duration,
    worst: Duration,
    /// Extrapolate's predictions and their time, and how many ticks ran beside a frame
    /// ([`App::tick_beside`]).
    predictions: u64,
    predicting: Duration,
    beside: u64,
    since: Option<Instant>,
    /// What melee-gpu had made at the last frame, with `MELEE_TEV_STATS`: a long frame logs
    /// what it made.
    made: Option<melee_gpu::made::Made>,
    /// When the last frame ended, with `MELEE_TEV_STATS`: a wait between frames is no frame's
    /// work, so the worst frame doesn't count it.
    ended: Option<Instant>,
}

/// Cached `MELEE_TEV_STATS` env check so `Stats::frame` avoids per-frame OS env lookups.
static TEV_STATS: std::sync::LazyLock<bool> =
    std::sync::LazyLock::new(|| std::env::var_os("MELEE_TEV_STATS").is_some());

impl Stats {
    fn frame(&mut self, work: Duration) {
        if *TEV_STATS {
            let now = melee_gpu::made::Made::now();
            let gap = self.ended.map_or(Duration::ZERO, |e| e.elapsed());
            if gap > Duration::from_millis(100) {
                eprintln!(
                    "frame gap: {:.1} ms since the last frame ended, {:.1} ms of it this frame's work, at frame {}",
                    gap.as_secs_f64() * 1000.0,
                    work.as_secs_f64() * 1000.0,
                    self.frames
                );
            }
            self.ended = Some(Instant::now());
            if work > Duration::from_millis(100) {
                let since = self.made.map_or(now, |m| m.since());
                eprintln!(
                    "long frame: {:.1} ms at frame {} ({})",
                    work.as_secs_f64() * 1000.0,
                    self.frames,
                    since.summary()
                );
            }
            self.made = Some(now);
        }
        self.frames += 1;
        self.work += work;
        self.worst = self.worst.max(work);
        let since = *self.since.get_or_insert_with(Instant::now);
        let t = since.elapsed();
        if t >= Duration::from_secs(5) {
            let s = t.as_secs_f64();
            let predicting = if self.predictions > 0 {
                format!(
                    ", predicting a tick {:.2} ms average",
                    self.predicting.as_secs_f64() * 1000.0 / self.predictions as f64,
                )
            } else {
                String::new()
            };
            let beside = if self.beside > 0 {
                format!(", {} of {} ticks beside a frame", self.beside, self.ticks)
            } else {
                String::new()
            };
            eprintln!(
                "{:.2} ticks/s, {:.2} frames/s, tick+frame {:.2} ms average, {:.2} ms worst{predicting}{beside}",
                self.ticks as f64 / s,
                self.frames as f64 / s,
                self.work.as_secs_f64() * 1000.0 / self.frames.max(1) as f64,
                self.worst.as_secs_f64() * 1000.0
            );
            *self = Stats {
                since: Some(Instant::now()),
                made: self.made,
                ended: self.ended,
                ..Stats::default()
            };
        }
    }
}

/// A frame the GPU is drawing, until the GPU's timing thread says it finished.
struct InFlight {
    id: u64,
    /// When its tick started (Off), or the frame (Interpolate, Extrapolate).
    start: Instant,
    /// The refresh it's meant for.
    target: Option<Instant>,
    /// Drawn on the frames' own schedule (Interpolate, Extrapolate).
    paced: bool,
    /// The window's number for its present, which the presentation feedback names it by.
    number: u64,
    /// Display generation when submitted, so GPU completions that finish after a monitor or
    /// refresh-rate change still attribute latency log rows without steering the new display.
    display_gen: u64,
    /// Completion timestamp once the GPU callback arrives, buffered so out-of-order wakeups still
    /// drive pacing updates in submission order.
    done_at: Option<Instant>,
}

/// An `InFlight` frame whose display feedback arrived ahead of its `gpu-done` callback (or whose
/// stalled head was skipped past 4 newer completions), retained so a late GPU callback still feeds
/// `frame_lead`/`jit` accounting and marks any matching entry in `pending_displays`.
struct LateInFlight {
    frame: InFlight,
}

/// A latency log row, waiting for its frame's GPU time and, where the system says, the time it
/// reached the screen.
struct Row {
    id: Option<u64>,
    number: Option<u64>,
    tick: latency::Tick,
    done: bool,
    queued: Instant,
}

/// How long a row waits for its frame's GPU time before it's written without it.
const ROW_WAIT: Duration = Duration::from_millis(500);
/// How long a row whose GPU time is in waits for the time its frame reached the screen: a frame
/// replaced before it showed, or one the feedback missed, keeps its estimate.
const SHOWN_WAIT: Duration = Duration::from_millis(100);

/// Melee set aside while a replay from the Recordings tab plays: the console's session and
/// what draws it (its frame builder and renderer, whose state carries from frame to frame),
/// untouched until the replay ends, as the settings panel leaves Melee paused. Nothing of the
/// replay reaches it: a session is its own state, and between ticks the simulation keeps
/// nothing outside it but caches (`power_tests`' `a_replay_leaves_melee_as_it_was`).
struct Aside {
    session: Session,
    frames: Frames,
    renderer: Option<Gpu>,
    scale: u32,
    efb_width: u32,
    msaa: u32,
    fast: bool,
    console_view: Option<ConsoleView>,
    last_image: Option<melee_gpu::Frame>,
    still: Option<melee_sim::game::vs_match::Frame>,
    hold: jit::Hold<melee_sim::game::vs_match::Frame>,
    ticks: u64,
    motors: [bool; 4],
    /// The menus' frame builder and renderer, while Melee was in a live match.
    handoff: handoff::Handoff<Option<Gpu>>,
}

/// The settings panel, when the player boots the console: its settings, and its egui state
/// once the window exists.
struct Front {
    panel: front::Panel,
    window: Option<ui::Window>,
}

/// A power-on's session, or why there's none: what to say, and the stop when the boot stopped.
type Booted = Result<Session, (String, Option<report::Stop>)>;

/// An NKit image restoring while the window shows how far it has come ([`restore`]): its file's
/// name, and what follows.
struct Restoring {
    wait: progress::Wait<Result<(), Option<String>>>,
    file: String,
    then: Restored,
}

/// What follows an NKit image's restore.
enum Restored {
    /// Melee powers on: the image was the disc to play at launch.
    PowerOn,
    /// The disc changes to the image at this path, confirmed first: Change disc… chose it.
    ChangeDisc(String),
}

/// A replay's or a command-line match's session, held while its renderer waits for the saved
/// lists and its first frames are drawn ahead ([`ahead`]), the window showing the meter.
struct First {
    ahead: ahead::Ahead,
    session: Session,
}

/// A power-on's renderer made as it starts, with its scale, samples and aspect and the hold on
/// its lists ([`App::make_next_renderer`]).
type NextRenderer = (
    melee_gpu::Renderer,
    (u32, u32, present::Aspect),
    Option<melee_gpu::ListsHeld>,
);

/// Console settings and controller handback deferred until an in-flight async scene load returns
/// `self.session`.
struct PendingPanelSync {
    replays: Option<(Option<Option<String>>, bool)>,
    after_panel: Vec<(melee_sim::input::controller::PadData, [bool; 4])>,
}

/// Identity of the monitor a window currently occupies, used to reset refresh-phase state when
/// moving between equal-rate displays.
#[derive(Clone, PartialEq, Eq)]
struct MonitorId {
    name: Option<String>,
    pos: (i32, i32),
    size: (u32, u32),
}

/// A background power-on or replay-load thread paired with its cancellation signal so cancelling
/// a replay boot never detaches the loader or races shutdown.
struct BootJob {
    handle: std::thread::JoinHandle<Booted>,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl BootJob {
    fn from_handle(handle: std::thread::JoinHandle<Booted>) -> Self {
        Self {
            handle,
            cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    fn is_finished(&self) -> bool {
        self.handle.is_finished()
    }

    fn cancel(&self) {
        self.cancel
            .store(true, std::sync::atomic::Ordering::Release);
    }

    fn join(self) -> std::thread::Result<Booted> {
        self.handle.join()
    }
}

struct App {
    /// The console (or a command line's match) playing; none while it powers on.
    session: Option<Session>,
    /// The window opened before the GPU was up, which the player draws in once it is.
    early_window: Option<std::sync::Arc<winit::window::Window>>,
    /// The power-on running in the background, which makes the next session (a replay's
    /// match while `replay` is set), or says why it couldn't (with the stop, when it stopped).
    booting: Option<BootJob>,
    /// Cancelled background replay boot jobs kept until their threads finish so repeated
    /// cancellations cannot stack unboundedly or escape shutdown joins.
    retired_boots: Vec<BootJob>,
    /// A replay boot queued while two cancelled boots are still winding down, launched
    /// non-blockingly in `about_to_wait` once a retired boot finishes.
    pending_replay_boot: Option<std::path::PathBuf>,
    /// When that power-on started, for its meter.
    boot_started: Instant,
    /// The renderer for the console that power-on makes, made as it starts so its pipelines are
    /// made during the boot rather than at the first frames, with its scale, samples and aspect,
    /// and its lists held until it's taken up but for the ruleset's first few
    /// ([`pipelines::booting`]).
    next_renderer: Option<NextRenderer>,
    /// Ruleset for a startup boot whose renderer creation is deferred until `resumed()` finalizes
    /// `self.gpu` (including any automatic Windows Vulkan -> DX12 surface fallback).
    pending_next_renderer: Option<Ruleset>,
    /// GPU hang watchdog guarding blocking GPU calls; replaced if `resumed()` switches backends
    /// and taken before `drop(app)` so final device teardown remains guarded.
    watchdog: Option<melee_gpu::lost::Watchdog>,
    /// A command line's match waiting for its first frames' pipelines ([`First`]).
    first: Option<First>,
    /// A replay drawn ahead while it plays, for its pipelines ([`ahead`]).
    ahead: Option<ahead::Ahead>,
    /// The meter's egui in the window where there's no settings panel (a command line's match).
    meter: Option<ui::Window>,
    /// An NKit image restoring, nothing else starting meanwhile.
    restoring: Option<Restoring>,
    /// When a wait's meter was last drawn.
    meter_drawn: Instant,
    /// The replay from the Recordings tab playing or loading, by its file's name.
    replay: Option<String>,
    /// Melee, set aside while that replay plays.
    aside: Option<Box<Aside>>,
    /// The settings panel, when the player boots the console.
    front: Option<Front>,
    /// The command line, with the settings applied.
    args: Args,
    /// The last frame shown, which the panel draws over.
    last_image: Option<melee_gpu::Frame>,
    /// The menus' gate note's painter, once it's shown.
    note_painter: Option<ui::Painter>,
    frames: Frames,
    /// The host's times for the debug performance monitor.
    host_times: monitor::HostTimes,
    gpu: present::Gpu,
    renderer: Option<Gpu>,
    shown: Option<present::Shown>,
    /// Lent to the tick's thread while a tick runs beside the frames ([`App::tick_beside`]).
    inputs: Lent<Inputs>,
    /// The controllers' moves in the settings panel while it shows.
    pad_nav: pad_nav::PadNav,
    /// Each port's rumble motor as the match last set it (`PADControlMotor`'s commands):
    /// the controllers' rumble output, which the save's rumble options decide.
    motors: [bool; 4],
    /// Places the ticks on Melee's clock, just in time for their refreshes.
    jit: jit::Scheduler,
    /// How ticks are timed and its margin, how they're placed now, and whether frames wait for
    /// refreshes.
    timing: jit::Timing,
    margin: Duration,
    policy: Option<jit::Policy>,
    waits: bool,
    /// The refreshes when known, as last read.
    grid: Option<jit::Grid>,
    /// The window's monitor's refresh rate, which the refresh times must match.
    monitor_hz: Option<u32>,
    /// The window's current monitor identity so moving between equal-rate monitors still resets
    /// VRR/refresh phase state.
    monitor_id: Option<MonitorId>,
    /// Bumped whenever the monitor or refresh rate changes so pre-switch `InFlight` GPU
    /// completions attribute their latency rows without steering the new display's pacing.
    display_gen: u64,
    /// Whether the window is on the primary monitor (or the primary monitor is unknown), gating
    /// Windows DWM's primary-display vblank timing.
    on_primary_monitor: bool,
    /// How early the event loop's wait ends for the precise wait.
    guard: timing::Guard,
    /// Whether the display is variable-refresh, from when frames reached the screen, and the
    /// answer last said in the log.
    vrr: feedback::Vrr,
    vrr_said: Option<bool>,
    /// Reusable scratch buffer for draining OS present-feedback completions without per-frame
    /// heap allocations.
    displayed_buf: Vec<feedback::Displayed>,
    /// Reusable scratch buffer for draining GPU completion timestamps without per-frame
    /// allocations.
    done_buf: Vec<(u64, Instant)>,
    matched_late_buf: Vec<LateInFlight>,
    /// Reusable scratch buffer for F3 / Advanced pacing graph snapshots without per-frame
    /// allocations.
    pacing_buf: latency::PacingSnapshot,
    /// Consecutive `sync()` ticks whose OS/window refresh grid disagreed with `monitor_hz`, plus
    /// backoff and last seen mismatched period so mixed-refresh multi-monitor setups don't
    /// re-query the monitor every 500 ms on the tick thread.
    grid_mismatch_streak: u8,
    last_refresh_probe: Option<Instant>,
    last_mismatch_period: Option<Duration>,
    mismatch_backoff: Duration,
    /// Swap-chain format the cached UI/overlay painters were built for.
    surface_format: Option<wgpu::TextureFormat>,
    /// When the GPU finishes frames, and the frames it hasn't yet.
    gpu_done: Option<present::GpuDone>,
    inflight: VecDeque<InFlight>,
    /// Bounded tail of `InFlight` frames whose latency log row was retired on OS display feedback
    /// before the GPU callback arrived, so late callbacks still feed `frame_lead`/`jit` accounting.
    late_inflight: VecDeque<LateInFlight>,
    /// Present-ordered queue of display notifications waiting for their own or an earlier late GPU
    /// callback to arrive (or expire) so verdicts always emit in present order.
    pending_displays: jit::PendingDisplays,
    /// Reusable scratch buffer for draining ready verdicts without per-drain heap allocation.
    ready_verdicts: Vec<(u64, jit::Verdict, bool)>,
    /// Reusable scratch buffer for draining GPU timestamps without per-frame heap allocation.
    gpu_times_buf: Vec<melee_gpu::gpu_time::FrameGpu>,
    /// With Interpolate or Extrapolate: a frame's lead before its refresh.
    frame_lead: jit::Lead,
    /// The frames meant for refreshes, matched to when they reached the screen where the
    /// presentation feedback says: the measured misses.
    on_screen: jit::OnScreen,
    /// Latency log rows waiting for their frames' GPU times.
    rows: VecDeque<Row>,
    stats: Stats,
    quit: bool,
    ticks: u64,
    max_ticks: Option<u64>,
    scale: u32,
    /// How frames are shown, and the renderer's EFB width for it at `scale`.
    aspect: present::Aspect,
    efb_width: u32,
    one_thread: bool,
    msaa: u32,
    /// Draws with the fast renderer.
    fast: bool,
    /// The window's size, which the internal resolution follows.
    window_size: (u32, u32),
    /// Alt is held (Alt+Enter toggles fullscreen).
    alt: bool,
    /// Why the match stopped, for the panel to show.
    stopped: Option<report::Stop>,
    /// The last stop this run, the session's recording (playing or last played) and when the
    /// run started, for Report a bug.
    last_stop: Option<report::Stop>,
    session_rec: Option<std::path::PathBuf>,
    started: std::time::SystemTime,
    /// The latency log, with `--latency-log`.
    latency: Option<latency::Log>,
    /// The input latency added back on purpose.
    delay: melee_input::Delay,
    /// Fractional sub-frame simulation delay (`Settings::sim_delay`, 0.00..=0.95 frames).
    sim_delay_frames: f32,
    sim_delay: Duration,
    /// Pre-sampled controller read taken `sim_delay` before `plan.start`, keyed by `self.ticks`.
    pending_sample: Option<(u64, [melee_sim::input::pad::PadStatus; 4])>,
    /// Active NVIDIA Reflex mode and in-flight frame ID bridging simulation markers to present.
    reflex: reflex::ReflexMode,
    reflex_frame_id: Option<u64>,
    /// The last second's latency, and the overlay showing it (F3), while it's on.
    live: latency::Live,
    overlay: Option<ui::Painter>,
    overlay_mode: latency::OverlayMode,
    /// Actions emitted by the Settings overlay while composited over live frames, dispatched in
    /// `about_to_wait` where `&ActiveEventLoop` is available.
    pending_panel_actions: VecDeque<front::Action>,
    /// True while `self.session` is temporarily lent out (`draw_frame`, `draw_now`, `tick_beside`)
    /// so `has_session` / `panel_pauses` do not misread a lent session as paused/missing.
    session_lent: bool,
    /// Set when the live Settings overlay drew a frame; flushed safely in `about_to_wait` instead
    /// of mutating pacing/clock state mid-draw or mid-`tick_beside`.
    panel_settings_dirty: bool,
    /// Per-port controller connection status (`ERR_NONE` / `ERR_NO_CONTROLLER`) cached from real
    /// reads while Settings is open so neutral gameplay pads never report unplugged ports plugged in.
    panel_port_err: [i8; 4],
    /// Last controller poll timestamp while Settings is open and unpaused.
    last_panel_poll: Instant,
    /// Last Controllers-tab `inputs.look()` refresh timestamp (throttled to `pad_nav::POLL`).
    last_controllers_look: Instant,
    /// Whether the currently open Settings panel paused Melee (so `close_panel` knows whether to
    /// reset clocks/pacing on close).
    panel_was_paused: bool,
    /// Deferred console handback and recording-setting sync when unpaused Settings closes while
    /// `self.session` is temporarily lent to an in-flight async scene load.
    pending_panel_sync: Option<PendingPanelSync>,
    /// Deferred single-frame step waiting on a live replay's next frame at the live edge.
    pending_step: bool,
    /// Last audio config applied live while Settings is open, to avoid resetting audio when unchanged.
    last_live_audio: Option<(u32, u32, bool, String, String, front::AudioMode)>,
    /// True when audio settings changed while `self.session` was on the async scene loader, so
    /// `snd.configure()` runs as soon as the session returns.
    audio_dirty_during_load: bool,
    /// True when tick timing or jitter margin changed in unpaused Settings while an async scene
    /// load was in flight, deferring `start_clock()` until the load lands so the held scene frame
    /// and next tick stay on one clock.
    clock_dirty_during_load: bool,
    /// `--probe-flash`'s square and the probe key's events.
    probe: Option<probe::Flash>,
    /// F12 was pressed, or the flicker scan hit: the next frame drawn is captured into this
    /// folder ([`capture`]).
    capture_next: Option<std::path::PathBuf>,
    /// Transient on-screen note after an F12 capture completes or fails.
    capture_note: Option<(String, Instant)>,
    /// Non-blocking boot warning shown for a few seconds when running a modified disc image.
    boot_note: Option<(String, Instant)>,
    /// `--flicker-scan`'s scan of the presented frames.
    scan: Option<flicker::Scan>,
    /// How frames are drawn between ticks (the user/CLI choice), the effective mode for the
    /// current scene (`Mode::Extrapolate` becomes `Mode::Interpolate` outside playable matches),
    /// and when paced frames are due.
    mode: pacing::Mode,
    effective_mode: pacing::Mode,
    pacer: Option<pacing::Pacer>,
    /// With Interpolate or Extrapolate: the ticks the frames draw from.
    paced: paced::Paced,
    /// A scene's load: the screen keeps the frame shown before it until the load's length has
    /// passed, and Off's frame from after it waits until then.
    hold: jit::Hold<melee_sim::game::vs_match::Frame>,
    /// Persistent worker and in-flight state for asynchronous scene-transition loads ([`load`]).
    loader: Option<load::Worker>,
    loading: Option<load::Pending<LoadState, Ran>>,
    /// With Extrapolate: a prediction stopped, which is said once.
    prediction_failed: bool,
    /// With Interpolate or Extrapolate: a tick's latency measures, waiting for the first frame
    /// after it.
    pending: Option<latency::Tick>,
    /// The run's measures, with `--perf-report`.
    perf: Option<perf::Perf>,
    /// What the specialized shaders did, when the renderer last went.
    specialized: Option<String>,
    /// Camera Mode's frames drawn as the console draws them, for its snapshots
    /// ([`App::give_snapshot`]).
    console_view: Option<ConsoleView>,
    /// While a live match of the Slippi ruleset runs, which draws with a frame builder and
    /// renderer of its own: the menus' ([`handoff`]).
    handoff: handoff::Handoff<Option<Gpu>>,
    /// The replay viewer's controls, while a replay's match plays ([`viewer`]), the controllers'
    /// presses for them and when they were last read, and the bar's painter once it's shown.
    viewer: Option<viewer::Viewer>,
    viewer_pads: viewer::Pads,
    pads_read: Option<Instant>,
    bar_painter: Option<ui::Painter>,
    bar_input: viewer::BarInput,
    bar_repaint_at: Option<Instant>,
    bar_zero_repaints: u8,
    pending_viewer_controls: VecDeque<viewer::Control>,
    /// `--viewer-script`'s controls still to come, and when the replay started.
    script: VecDeque<(Duration, viewer::Control)>,
    script_from: Option<Instant>,
    /// `--viewer-script`'s `leave`: the replay is left as Esc and Back to Melee leave it.
    leave_asked: bool,
    /// The frames drawn now aren't shown: a seek's warm-up, or under the panel.
    unshown: bool,
    /// With Interpolate or Extrapolate: the thread the ticks run on beside the frames, made at
    /// the first ([`App::tick_beside`]); a paced frame's time on this thread; and what the
    /// frames read of the session besides the copy of its state, as the latest tick left it.
    ticker: Option<paced::Ticker>,
    frame_cpu: jit::Lead,
    scene_rest: SceneRest,
    /// Camera Mode's frames for the game, handed over before its next tick.
    snap: Snap,
    /// The display settings the frames, the renderer and the window show, as last applied
    /// ([`App::apply_display`]); none: everything is applied next.
    displayed: Option<display::Display>,
    /// A renderer being made anew while the settings panel shows, for a change of Antialiasing
    /// or the renderer: what it was made at (its scale and EFB width).
    rebuild: display::Rebuild<(melee_gpu::Renderer, u32, u32)>,
    /// With Off, the latest tick's frame, if it drew: its draws on the state it left are drawn
    /// again while the settings panel shows ([`App::draw_still`]).
    still: Option<melee_sim::game::vs_match::Frame>,
    /// A display setting changed while the panel shows: the paused frame is drawn again.
    redraw: bool,
    /// `MELEE_LOSE_GPU_AT=TICK` (tests): the GPU device is lost on purpose once the match has
    /// run this many ticks ([`melee_gpu::lost::Watch::lose`]).
    lose_at: Option<u64>,
    /// `MELEE_HANG_GPU_AT=OP:TICK` (tests): parks the next thread entering `OP` once the match
    /// has run `TICK` ticks ([`melee_gpu::lost::hang_next`]).
    hang_at: Option<(melee_gpu::lost::Op, u64)>,
    /// The GPU device was lost: the player stopped ([`App::gpu_lost`]).
    gpu_lost: bool,
    /// A command-line power-on failed: exit unsuccessfully once the event loop ends.
    failed: bool,
    /// Hides the OS mouse cursor over the game window during live play (and after 2 s idle in
    /// the replay viewer).
    hide_cursor: bool,
    /// Left-clicking the video canvas outside the replay bar toggles pause/play (off by default).
    click_video_to_pause: bool,
    /// Draws Slippi-style online player name plates beneath each fighter's HUD during replays.
    show_player_names: bool,
    canvas_click: viewer::CanvasClickGuard,
    cursor: cursor::CursorVisibility,
    /// Downstream extension hooks (`NoopExtension` for `melee-hd`).
    ext: Box<dyn ext::Extension>,
    /// Optional tick-thread extension (`None` for `melee-hd` -> zero tick overhead).
    tick_ext: Option<Box<dyn ext::TickExtension>>,
    /// Cached `TickExtension::drives_rollback()` sampled once at startup so legacy-recorder opt-out
    /// stays consistent even while `tick_ext` is temporarily lent to the tick thread.
    drives_rollback: bool,
    /// Lazily allocated interactive egui window for `Extension::paint_hud` (never created when
    /// `wants_hud()` is false).
    hud_window: Option<ui::Window>,
    /// Controller navigation state while `Extension::hud_takes_pad()` is active.
    hud_pad_nav: pad_nav::PadNav,
    /// Tracks whether the HUD owned GameCube pad focus on the previous check so enter/exit
    /// transitions run the full controller handoff (port err sync, delay neutralization, and
    /// post-close held-button masking).
    hud_had_pad: bool,
    /// True when the interactive HUD egui context currently captures keyboard focus (e.g. typing
    /// in a Direct connect-code box), keeping key presses out of Melee's keyboard controller.
    hud_wants_keyboard: bool,
    /// True while the most recent tick slot returned [`ext::TickOutcome::Stall`], so the display
    /// can keep redrawing the interactive HUD over `last_image` without advancing simulation.
    stalled: bool,
    /// Deferred Settings-panel open request emitted by `TickContext` or `HudContext`.
    ext_open_panel: bool,
    /// Optional extension tab id to activate when opening the Settings panel.
    ext_open_tab: Option<&'static str>,
}

/// A value lent out for a while (the controllers, to the tick's thread while a tick runs beside
/// the frames, [`App::tick_beside`]): it's used as the value, which must be back by then.
struct Lent<T>(Option<T>);

impl<T> Lent<T> {
    fn new(v: T) -> Lent<T> {
        Lent(Some(v))
    }

    fn lend(&mut self) -> T {
        self.0.take().expect("lent out already")
    }

    fn give_back(&mut self, v: T) {
        self.0 = Some(v);
    }

    fn as_ref(&self) -> Option<&T> {
        self.0.as_ref()
    }

    fn as_mut(&mut self) -> Option<&mut T> {
        self.0.as_mut()
    }
}

impl<T> std::ops::Deref for Lent<T> {
    type Target = T;

    fn deref(&self) -> &T {
        self.0.as_ref().expect("lent out")
    }
}

impl<T> std::ops::DerefMut for Lent<T> {
    fn deref_mut(&mut self) -> &mut T {
        self.0.as_mut().expect("lent out")
    }
}

/// A tick that ran ([`App::run_tick`] on this thread, [`App::tick_beside`] on the tick's own):
/// when it started, how long it simulated, its frame or why it stopped (and the stop's place,
/// taken on its thread), Extrapolate's prediction made after it, and when that was done.
struct Ran {
    start: Instant,
    simulated: Duration,
    f: Result<Option<melee_sim::game::vs_match::Frame>, (String, Option<report::Stop>)>,
    made: Option<Result<Cost, String>>,
    rolled_back: bool,
    open_panel: bool,
    done: Instant,
}

/// Drives one simulation tick through an optional [`ext::TickExtension`], returning
/// `(frame_or_stall, committed_pads, rolled_back, open_panel)`. With `tick_ext == None`, commits
/// `delay.apply` and calls `session.tick` directly with zero overhead. On `TickOutcome::Stall`,
/// `delay` is left unadvanced so queued inputs are not dropped.
#[allow(clippy::too_many_arguments)]
fn step_with_ext(
    session: &mut Session,
    tick_ext: &mut Option<Box<dyn ext::TickExtension>>,
    delay: &mut melee_input::Delay,
    raw_pads: [melee_sim::input::pad::PadStatus; 4],
    holds: Option<[melee_sim::input::pad::PadStatus; 4]>,
    panel_open: bool,
    tick: u64,
) -> (
    Option<melee_sim::game::vs_match::Frame>,
    [melee_sim::input::pad::PadStatus; 4],
    bool,
    bool,
) {
    let Some(ext) = tick_ext.as_mut() else {
        let delayed = delay.apply(raw_pads);
        let pads = holds.unwrap_or(delayed);
        let next = delay.next().unwrap_or(pads);
        return (Some(session.tick(pads)), next, false, false);
    };
    let peeked = holds.unwrap_or_else(|| delay.peek(raw_pads));
    let mut ctx = ext::TickContext::new(session, raw_pads, peeked, panel_open, tick);
    let outcome = ext.step(&mut ctx);
    let rolled_back = ctx.rolled_back;
    let open_panel = ctx.open_panel;
    let last_replay_pads = ctx.last_replay_pads;
    let predicted_override = ctx.predicted_pads;
    match outcome {
        ext::TickOutcome::Run(p) => {
            let _ = delay.apply(raw_pads);
            let f = session.tick_with_menu_hook(p, Some(ext.as_mut()));
            let next = predicted_override.or_else(|| delay.next()).unwrap_or(p);
            (Some(f), next, rolled_back, open_panel)
        }
        ext::TickOutcome::Handled(f) => {
            let _ = delay.apply(raw_pads);
            // Never fall back to raw physical `peeked` or `delay.next()` on `Handled`: online
            // extensions remap physical controller ports and own their own input delay.
            let next = predicted_override.or(last_replay_pads).unwrap_or(peeked);
            (Some(f), next, rolled_back, open_panel)
        }
        ext::TickOutcome::Stall => (None, peeked, rolled_back, open_panel),
    }
}

/// Whether `action` would interrupt, replace, or synchronously block (via an OS modal picker) an
/// active online session and must be vetoed while [`ext::Extension::online_locked`] is `true`.
pub(crate) fn online_lock_blocks_action(action: &front::Action) -> bool {
    matches!(
        action,
        front::Action::Restart
            | front::Action::ChangeDisc
            | front::Action::Import
            | front::Action::Export
            | front::Action::UnlockAll
            | front::Action::ConfirmAccepted
            | front::Action::Play
            | front::Action::BackToMelee
            | front::Action::ChooseFolder
            | front::Action::ChooseReplaysFolder
            | front::Action::ChoosePresetFolder
    )
}

/// State lent to [`load::Worker`] while a scene-transition tick runs off the event-loop thread.
struct LoadState {
    session: Session,
    snap: Snap,
    back: paced::Back,
}

/// Whether the sim-delay pre-sampler may read physical pads without stealing latched taps from
/// an active Settings panel or pad-owning interactive HUD.
fn should_presample_physical_pads(panel_open: bool, wants_hud: bool, hud_takes_pad: bool) -> bool {
    !panel_open && !(wants_hud && hud_takes_pad)
}

/// Whether `WindowEvent::RedrawRequested` should route directly to `App::redraw_panel` (when
/// Settings pauses gameplay, or when an unpaused panel sits over a stalled, held, or loading frame).
fn panel_needs_redraw_now(
    panel_pauses: bool,
    paneled: bool,
    stalled: bool,
    holding: bool,
    loading: bool,
) -> bool {
    panel_pauses || (paneled && (stalled || holding || loading))
}

impl App {
    fn has_session(&self) -> bool {
        self.session.is_some() || self.loading.is_some() || self.session_lent
    }

    fn drives_rollback(&self) -> bool {
        self.drives_rollback
    }

    /// Neutral controller inputs while Settings is open, preserving each port's real connection
    /// status (`ERR_NO_CONTROLLER` for empty ports) instead of reporting all four ports plugged in.
    fn neutral_pads(&self) -> [melee_sim::input::pad::PadStatus; 4] {
        std::array::from_fn(|i| melee_sim::input::pad::PadStatus {
            err: self.panel_port_err[i],
            ..melee_sim::input::pad::PadStatus::default()
        })
    }

    fn panel_open(&self) -> bool {
        self.front.as_ref().is_some_and(|f| f.panel.open)
    }

    /// True when the Settings panel is open AND should pause the simulation loop (explicitly
    /// enabled by `pause_on_settings`, or halted / non-playing replay / booting / restoring / no
    /// session).
    fn panel_pauses(&self) -> bool {
        let Some(f) = &self.front else {
            return false;
        };
        // Online-clean guardrail: opening Settings never pauses simulation during an active online
        // match so netplay never stalls or desyncs.
        if self.ext.online_locked()
            && self.has_session()
            && !f.panel.halted
            && self.booting.is_none()
            && self.restoring.is_none()
        {
            return false;
        }
        panel_should_pause(
            f.panel.open,
            f.panel.settings.pause_on_settings,
            f.panel.halted,
            self.viewer.as_ref().map(viewer::Viewer::plays),
            self.has_session(),
            self.booting.is_some(),
            self.restoring.is_some(),
        )
    }

    /// Expected interval between presented frames in milliseconds for the scrolling pacing graph.
    fn target_frame_ms(&self) -> f32 {
        if self.effective_mode.paced() {
            if let Some(p) = &self.pacer {
                return (p.refresh().as_secs_f64() * 1000.0) as f32;
            }
            if let Some(g) = self.grid
                && !g.period.is_zero()
            {
                return (g.period.as_secs_f64() * 1000.0) as f32;
            }
            if let Some(m) = self.monitor_hz
                && m > 0
            {
                return 1_000_000.0 / m as f32;
            }
        }
        (self.tick_length().as_secs_f64() * 1000.0) as f32
    }

    fn ended(&self) -> bool {
        if self.loading.is_some() {
            return false;
        }
        self.session.as_ref().is_none_or(|s| s.ended)
    }

    fn cursor_context(&self) -> cursor::Context {
        let paneled = self.front.as_ref().is_some_and(|f| f.panel.open);
        let active_session = self.has_session()
            && self.booting.is_none()
            && self.restoring.is_none()
            && self.first.is_none();
        cursor::Context {
            hide_cursor: self.hide_cursor,
            active_session,
            paneled,
            viewer: self.viewer.is_some(),
        }
    }

    fn sync_cursor(&mut self, now: Instant) {
        let ctx = self.cursor_context();
        if let Some(visible) = self.cursor.sync(ctx, now)
            && let Some(s) = &self.shown
        {
            s.window.set_cursor_visible(visible);
        }
    }

    fn clamp_cursor_wait(&self, flow: ControlFlow, now: Instant) -> ControlFlow {
        let mut deadline = self.cursor.hide_deadline(self.cursor_context(), now);
        if !self.panel_open() {
            if let Some(settle) = self.viewer.as_ref().and_then(|v| v.scrub.settle_deadline()) {
                deadline = Some(deadline.map_or(settle, |d| d.min(settle)));
            }
            if self.viewer.as_ref().is_some_and(|v| !v.plays())
                && let Some(repaint) = self.bar_repaint_at
            {
                deadline = Some(deadline.map_or(repaint, |d| d.min(repaint)));
            }
        }
        let Some(deadline) = deadline else {
            return flow;
        };
        match flow {
            ControlFlow::Wait => ControlFlow::WaitUntil(deadline),
            ControlFlow::WaitUntil(t) => ControlFlow::WaitUntil(t.min(deadline)),
            ControlFlow::Poll => ControlFlow::Poll,
        }
    }

    /// Requests a redraw when a lost-surface retry deadline has expired or a preset is still
    /// loading/deferred, and clamps `flow` so paused/idle windows wake up instead of staying
    /// black or unfiltered.
    fn clamp_surface_retry(&mut self, mut flow: ControlFlow, now: Instant) -> ControlFlow {
        if present::preset_loading_since().is_some() {
            let next = self.meter_drawn + progress::FRAME;
            if now >= next {
                self.meter_drawn = now;
                if let Some(s) = &self.shown {
                    s.window.request_redraw();
                }
                let wake = now + progress::FRAME;
                flow = match flow {
                    ControlFlow::Wait => ControlFlow::WaitUntil(wake),
                    ControlFlow::WaitUntil(t) => ControlFlow::WaitUntil(t.min(wake)),
                    ControlFlow::Poll => ControlFlow::Poll,
                };
            } else {
                flow = match flow {
                    ControlFlow::Wait => ControlFlow::WaitUntil(next),
                    ControlFlow::WaitUntil(t) => ControlFlow::WaitUntil(t.min(next)),
                    ControlFlow::Poll => ControlFlow::Poll,
                };
            }
        }
        let Some(at) = self
            .shown
            .as_ref()
            .and_then(present::Shown::surface_retry_at)
        else {
            return flow;
        };
        if at <= now {
            if let Some(s) = &self.shown {
                s.window.request_redraw();
            }
            return match flow {
                ControlFlow::Wait => ControlFlow::WaitUntil(now + Duration::from_millis(50)),
                ControlFlow::WaitUntil(t) => {
                    ControlFlow::WaitUntil(t.min(now + Duration::from_millis(50)))
                }
                ControlFlow::Poll => ControlFlow::Poll,
            };
        }
        match flow {
            ControlFlow::Wait => ControlFlow::WaitUntil(at),
            ControlFlow::WaitUntil(t) => ControlFlow::WaitUntil(t.min(at)),
            ControlFlow::Poll => ControlFlow::Poll,
        }
    }

    /// How ticks are placed now, with the display's refreshes where they're known; says so when
    /// it changes.
    fn sync(&mut self) -> (jit::Policy, Option<jit::Grid>) {
        let mut expected = self.monitor_hz.map(|m| pacing::refresh_period(Some(m)));
        let window = self.shown.as_ref().and_then(present::Shown::refresh_grid);
        let (mut grid, mismatched_period) =
            timing::refresh_grid_checked(expected, window, self.on_primary_monitor);
        if let Some(period) = mismatched_period
            && self.args.refresh.is_none()
        {
            self.grid_mismatch_streak = self.grid_mismatch_streak.saturating_add(1);
            let period_changed = self.last_mismatch_period.is_none_or(|prev| {
                let r = period.as_secs_f64() / prev.as_secs_f64();
                !(0.99..=1.01).contains(&r)
            });
            let ready = if period_changed {
                true
            } else {
                self.last_refresh_probe
                    .is_none_or(|t| t.elapsed() >= self.mismatch_backoff)
            };
            if self.grid_mismatch_streak >= 8 && ready {
                self.grid_mismatch_streak = 0;
                self.last_refresh_probe = Some(Instant::now());
                self.last_mismatch_period = Some(period);
                let prev_hz = self.monitor_hz;
                self.update_refresh();
                if self.monitor_hz != prev_hz {
                    self.mismatch_backoff = Duration::from_millis(500);
                } else {
                    self.mismatch_backoff =
                        (self.mismatch_backoff * 2).min(Duration::from_secs(30));
                }
                expected = self.monitor_hz.map(|m| pacing::refresh_period(Some(m)));
                let window = self.shown.as_ref().and_then(present::Shown::refresh_grid);
                grid = timing::refresh_grid_checked(expected, window, self.on_primary_monitor).0;
            }
        } else {
            self.grid_mismatch_streak = 0;
            self.last_mismatch_period = None;
            self.mismatch_backoff = Duration::from_millis(500);
            // On a non-primary monitor without a per-window refresh grid (e.g. X11, or Windows
            // when DXGI WaitForVBlank is unavailable), probe the nominal monitor rate periodically
            // so rate-only switches without a move or resize event still update pacing while
            // keeping the primary-only DWM phase gate.
            if !self.on_primary_monitor
                && grid.is_none()
                && self.args.refresh.is_none()
                && self
                    .last_refresh_probe
                    .is_none_or(|t| t.elapsed() >= Duration::from_secs(5))
            {
                self.last_refresh_probe = Some(Instant::now());
                self.update_refresh();
                expected = self.monitor_hz.map(|m| pacing::refresh_period(Some(m)));
                let window = self.shown.as_ref().and_then(present::Shown::refresh_grid);
                grid = timing::refresh_grid_checked(expected, window, self.on_primary_monitor).0;
            }
        }
        let immediate = self
            .shown
            .as_ref()
            .is_some_and(|s| s.present_mode() == wgpu::PresentMode::Immediate);
        let tick = self.jit.tick();
        // Whether the display is variable-refresh, measured from when frames reached the
        // screen against its refreshes' period (its nominal one where the times aren't known).
        self.vrr.set_period(grid.map(|g| g.period).or(expected));
        let vrr = self.vrr.answer();
        if let Some(s) = &mut self.shown {
            s.set_fixed_period(grid.filter(|_| vrr == Some(false)).map(|g| g.period));
        }
        if let Some(p) = &mut self.pacer {
            p.set_display(vrr);
        }
        let mut policy = self.timing.policy(grid, immediate, tick, vrr);
        // The automatic choice aligns only where it pays: when the lead is shorter than the
        // median cost and the half refresh a frame waits on average.
        let lead = if self.mode.paced() {
            &self.frame_lead
        } else {
            &self.jit.lead
        };
        if let (jit::Timing::Auto, jit::Policy::Aligned, Some(g)) = (self.timing, policy, grid)
            && !lead.pays(g.period, self.policy == Some(jit::Policy::Aligned))
        {
            policy = jit::Policy::Cadence;
        }
        // Frames wait for a refresh unless they're presented at once or the display waits for
        // them (variable refresh: measured so, or, unmeasured, what the automatic choice takes a
        // display to be when its rate isn't a multiple of the ticks').
        self.waits = self.timing.waits(grid, immediate, tick, vrr);
        self.grid = grid;
        if self.policy != Some(policy) {
            let at = grid.map_or(String::new(), |g| {
                format!(
                    ", refreshes every {:.3} ms",
                    g.period.as_secs_f64() * 1000.0
                )
            });
            let costs = lead.median().map_or(String::new(), |m| {
                format!(
                    " (lead {:.2} ms, median cost {:.2} ms)",
                    lead.get().as_secs_f64() * 1000.0,
                    m.as_secs_f64() * 1000.0
                )
            });
            eprintln!("tick timing: {}{at}{costs}", policy.name());
            self.policy = Some(policy);
        }
        (policy, grid)
    }

    /// Plans the next tick: just in time for its refresh, or with Interpolate and Extrapolate
    /// for the first frame that will show it.
    fn plan_tick(&mut self, now: Instant) -> jit::Plan {
        let (policy, grid) = self.sync();
        match &self.pacer {
            Some(p) if self.mode.paced() => {
                let period = match (policy, grid) {
                    (jit::Policy::Aligned, Some(g)) => g.period,
                    _ => p.refresh(),
                };
                self.jit.plan_before_frames(now, policy, p.due(), period)
            }
            _ => self.jit.plan(now, policy, grid),
        }
    }

    /// Whether the next console tick is a known scene transition (`scene.ending != 0`) that can
    /// start immediately on the load worker thread, giving the audio ring ~16 ms of extra cushion
    /// while keeping the window event loop responsive.
    fn can_start_early_load(&self, now: Instant) -> bool {
        if self.tick_ext.is_some()
            || self.loading.is_some()
            || self.ended()
            || self.hold.holds(now)
            || self.viewer.is_some()
            || self.max_ticks.is_some_and(|n| self.ticks >= n)
        {
            return false;
        }
        self.session
            .as_ref()
            .is_some_and(|s| !s.is_match() && s.game().scene.ending != 0)
    }

    /// Launches a scene-transition tick asynchronously on [`load::Worker`].
    fn start_async_load(&mut self, plan: jit::Plan) {
        let held = self.hold.take();
        self.show_held(held);
        let mut session = self.session.take().expect("a console session");
        if self.mode.paced() {
            self.paced.make_current(&session.run);
        }
        let mut raw = if self.panel_open() {
            self.neutral_pads()
        } else {
            self.inputs.read()
        };
        if !self.panel_open()
            && self.delay.frames() > 0
            && let Some(p) = session.console.as_mut()
        {
            p.hooks.mask_held(&mut raw);
        }
        let mut pads = self.delay.apply(raw);
        if let Some(h) = &self.args.holds {
            pads = h.at(self.ticks);
        }
        let next = self.delay.next().unwrap_or(pads);
        let mode = self.mode;
        let state = LoadState {
            session,
            snap: std::mem::take(&mut self.snap),
            back: std::mem::take(&mut self.paced.back),
        };
        let worker = self.loader.get_or_insert_with(load::Worker::default);
        let pending = worker.spawn(plan, state, move |st| {
            let _fp = ResetFpMode;
            let start = Instant::now();
            st.snap.give(&mut st.session);
            let f =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| st.session.tick(pads)))
                    .map(Some)
                    .map_err(|p| (panic_text(&p), report::take_last()));
            let simulated = start.elapsed();
            let effective = mode.for_scene(st.session.run.is_match_scene());
            let made = match &f {
                Ok(Some(f)) if effective.paced() => {
                    fill_back(&mut st.back, &st.session, effective, f, next, true)
                }
                _ => None,
            };
            Ran {
                start,
                simulated,
                f,
                made,
                rolled_back: false,
                open_panel: false,
                done: Instant::now(),
            }
        });
        self.loading = Some(pending);
    }

    /// Applies any console recording-setting or controller handback deferred when unpaused
    /// Settings closed while `self.session` was on the async scene loader.
    fn flush_pending_panel_sync(&mut self) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let Some(sync) = self.pending_panel_sync.take() else {
            return;
        };
        let Some(p) = session.console.as_mut() else {
            return;
        };
        if let Some((replays, compress)) = sync.replays {
            p.replays = replays;
            p.compress_replays = compress;
        }
        for (pads, drove) in sync.after_panel {
            p.hooks.after_panel(&pads, drove);
        }
    }

    /// Reapplies live cosmetic and audio settings that may have changed while `self.session` was
    /// running a scene transition on the async load worker.
    fn reconcile_session_after_load(&mut self) {
        let aspect = self.aspect;
        let audio_dirty = std::mem::take(&mut self.audio_dirty_during_load);
        if let Some(s) = &mut self.session {
            s.set_aspect(aspect);
            if audio_dirty && let Some(snd) = s.sound.as_mut() {
                snd.configure();
            }
        }
    }

    /// Restores owned state after an async scene load completes and routes any worker panic
    /// through [`App::record_stop`] instead of panicking on the UI thread.
    fn land_loaded(
        &mut self,
        mut plan: jit::Plan,
        state: LoadState,
        res: Result<Ran, load::PanicError>,
        paused: bool,
    ) {
        self.session = Some(state.session);
        self.snap = state.snap;
        self.paced.back = state.back;
        self.flush_pending_panel_sync();
        self.reconcile_session_after_load();
        if paused {
            plan.render = false;
        }
        match res {
            Ok(ran) => {
                self.after_tick(plan, ran);
            }
            Err((why, last)) => {
                self.record_stop(why, last);
            }
        }
        if std::mem::take(&mut self.clock_dirty_during_load) && !paused {
            self.start_clock();
        }
        if paused && let Some(s) = &self.shown {
            s.window.request_redraw();
        }
    }

    /// Lands an in-flight scene load once the worker finishes and `now >= plan.start`.
    fn poll_loading(&mut self, now: Instant) -> bool {
        let Some(pending) = self.loading.take() else {
            return false;
        };
        match pending.take_ready(now) {
            Ok((plan, state, res)) => {
                self.land_loaded(plan, state, res, false);
                true
            }
            Err(pending) => {
                self.loading = Some(pending);
                false
            }
        }
    }

    /// Lands an in-flight scene load non-blockingly while Settings is open and paused so opening
    /// Settings mid-load never freezes the event loop waiting for the worker thread.
    fn poll_loading_paused(&mut self) -> bool {
        let Some(pending) = self.loading.take() else {
            return false;
        };
        match pending.take_done() {
            Ok((plan, state, res)) => {
                self.land_loaded(plan, state, res, true);
                true
            }
            Err(pending) => {
                self.loading = Some(pending);
                false
            }
        }
    }

    /// Blocks until any in-flight scene load finishes and restores `self.session`.
    fn finish_loading(&mut self) {
        let Some(pending) = self.loading.take() else {
            return;
        };
        let (plan, state, res) = pending.wait();
        let paused = self.panel_pauses();
        self.land_loaded(plan, state, res, paused);
    }

    /// Blocks until any in-flight scene load finishes and restores `self.session` without running
    /// `after_tick`, for teardown and power-off paths where issuing new GPU work or reopening
    /// audio devices is unsafe/wasteful.
    fn drain_loading(&mut self) {
        let Some(pending) = self.loading.take() else {
            return;
        };
        let (_plan, state, _res) = pending.wait();
        self.session = Some(state.session);
        self.snap = state.snap;
        self.paced.back = state.back;
        // Flush deferred console recording-setting and controller-handback state (pure CPU state,
        // no GPU or audio device work).
        self.flush_pending_panel_sync();
    }

    /// Runs the ticks that are due: controllers read, tick, and with Off its frame drawn and
    /// presented. Uses the caller's shared `(turn_ticks, turn_start)` budget across repeated calls
    /// in one `about_to_wait` turn, returning `(next_start, yielded)` where `yielded` is true when
    /// the budget tripped and `about_to_wait` must yield back to winit.
    fn run_due(&mut self, turn_ticks: &mut u32, turn_start: Instant) -> (Instant, bool) {
        const MAX_TICKS_PER_TURN: u32 = 4;
        const MAX_TURN_BUDGET: Duration = Duration::from_millis(50);
        loop {
            self.collect_done();
            let now = Instant::now();
            if self.poll_loading(now) {
                *turn_ticks += 1;
                if *turn_ticks >= MAX_TICKS_PER_TURN || turn_start.elapsed() >= MAX_TURN_BUDGET {
                    return (Instant::now(), true);
                }
            }
            if let Some(pending) = &self.loading {
                let poll = now + load::POLL;
                let next = if pending.start() > now {
                    poll.min(pending.start())
                } else {
                    poll
                };
                return (next, false);
            }
            let held = self.hold.end(now);
            self.show_held(held);
            if self.can_start_early_load(now) {
                let plan = self.plan_tick(now);
                self.start_async_load(plan);
                return (now + load::POLL, false);
            }
            let plan = self.plan_tick(now);
            if !self.sim_delay.is_zero() && !self.ended() {
                let poll_at = plan.start.checked_sub(self.sim_delay).unwrap_or(plan.start);
                let have = self.pending_sample.is_some_and(|(t, _)| t == self.ticks);
                if !have {
                    if now < poll_at {
                        return (poll_at, false);
                    }
                    self.sync_hud_pad_handoff();
                    let pads = if should_presample_physical_pads(
                        self.panel_open(),
                        self.ext.wants_hud(),
                        self.ext.hud_takes_pad(),
                    ) {
                        self.inputs.read()
                    } else {
                        self.neutral_pads()
                    };
                    self.pending_sample = Some((self.ticks, pads));
                }
            }
            if self.ended() || now < plan.start {
                return (plan.start, false);
            }
            if let Some(s) = &mut self.session
                && !s.comm_wait_ready(now)
            {
                return (now + comm::WAIT_POLL, false);
            }
            if self.ticks == 0
                && self.viewer.is_none()
                && let Some(s) = self.session.as_ref()
                && s.replay.is_some()
            {
                self.viewer = self.viewer_of(s);
                self.start_script();
            }
            let first_tick_of_turn = *turn_ticks == 0;
            let ran = if self.ticks_beside() {
                self.tick_beside(plan, None, first_tick_of_turn)
            } else {
                self.run_tick(plan, first_tick_of_turn)
            };
            if !ran {
                return (plan.start, false);
            }
            // Yield back to the winit event loop between bursts on slow machines so window
            // close, resize, Settings, focus, and device-loss events are never starved.
            *turn_ticks += 1;
            if *turn_ticks >= MAX_TICKS_PER_TURN || turn_start.elapsed() >= MAX_TURN_BUDGET {
                return (Instant::now(), true);
            }
        }
    }

    /// Presents Off's frame from after a scene's load, which waited for the load's length
    /// ([`jit::Hold`]), drawn now as the tick left the state: no tick has run since.
    fn show_held(&mut self, held: Option<melee_sim::game::vs_match::Frame>) {
        let Some(f) = held else { return };
        let start = Instant::now();
        self.draw_frame(&f.draws, start, None);
        self.stats.frame(start.elapsed());
        self.keep_still(f);
    }

    /// Shows the last frame shown again: the window resized, or the settings panel closed,
    /// while the screen holds it through a scene's load.
    fn show_again(&mut self) {
        if let (Some(shown), Some(image)) = (&mut self.shown, &self.last_image) {
            let _ = shown.present_frame(&self.gpu, image, None, None, None);
        }
    }

    /// Re-presents the last authoritative game frame with the live interactive HUD composited over
    /// it while simulation is stalled (`TickOutcome::Stall`), so HUD input, text entry, and
    /// controller navigation stay responsive in High Refresh Off without advancing ticks.
    fn redraw_stalled_hud(&mut self) {
        if !self.ext.wants_hud() || self.panel_open() {
            return;
        }
        self.sync_surface_format();
        let (Some(shown), Some(image)) = (&mut self.shown, &self.last_image) else {
            return;
        };
        if self.hud_window.is_none() {
            self.hud_window = Some(ui::Window::new(&self.gpu, shown));
        }
        let Some(hw) = self.hud_window.as_mut() else {
            return;
        };
        let game = self.session.as_ref().map(Session::game);
        let menu_place = match (&self.session, game) {
            (Some(s), Some(g)) if s.console.is_some() => hooks::menu_place(g),
            _ => ext::MenuPlace::Elsewhere,
        };
        let hovered = if menu_place != ext::MenuPlace::Elsewhere {
            game.map(|g| g.menu.flow.hovered_selection)
        } else {
            None
        };
        let ext_cosmetics = self.ext.cosmetics();
        let friendly = ext_cosmetics
            .friendly_indicator_port
            .and_then(|port| {
                self.session.as_ref().map(|s| {
                    melee_render::cosmetic::friendly_indicators(
                        s.game(),
                        s.data(),
                        &self.frames.hsd.pass_cameras,
                        port,
                        self.frames.hsd.widescreen,
                    )
                })
            })
            .unwrap_or_default();
        let mut hud = ext::HudContext::new(
            game,
            menu_place,
            hovered,
            false,
            self.aspect.shown,
            self.ticks,
            &friendly,
        );
        let ext = &mut *self.ext;
        let (out, wants_kb, _wants_ptr) = hw.prepare_hud(shown, |ctx| {
            ext.paint_hud(ctx, &mut hud);
        });
        self.hud_wants_keyboard = wants_kb;
        let open_req = hud.take_open_request();
        let mut hud_out = Some(out);
        let gpu = &self.gpu;
        let _ = shown.present(gpu, image, None, None, None, |view, w, h| {
            hud_out
                .take()
                .and_then(|o| hw.paint_over(gpu, o, view, w, h))
        });
        if let Some(o) = hud_out {
            hw.defer_deltas(o.textures_delta);
        }
        if open_req.0 {
            self.ext_open_panel = true;
            if let Some(tab) = open_req.1 {
                self.ext_open_tab = Some(tab);
            }
        }
    }

    /// Runs a tick as planned on this thread (with Off, its frame drawn and presented after
    /// it); false when the match stopped.
    fn run_tick(&mut self, plan: jit::Plan, first_tick_of_turn: bool) -> bool {
        // A frame still held (the clock put back on now since) shows before the tick moves on.
        let held = self.hold.take();
        self.show_held(held);
        let live_reflex = !self.unshown
            && !self.panel_pauses()
            && !self.viewer.as_ref().is_some_and(|v| !v.plays());
        let presampled =
            !self.panel_open() && self.pending_sample.is_some_and(|(t, _)| t == self.ticks);
        let sleep_now = should_reflex_sleep(
            live_reflex,
            first_tick_of_turn,
            plan,
            Instant::now(),
            presampled,
        );
        let reflex_fid = if live_reflex && let Some(shown) = self.shown.as_mut() {
            if sleep_now {
                shown.reflex_sleep();
            }
            let fid = shown.reflex_begin_frame();
            shown.reflex_marker(fid, reflex::Marker::SimulationStart);
            self.reflex_frame_id = Some(fid);
            Some(fid)
        } else {
            self.reflex_frame_id = None;
            None
        };
        let start = Instant::now();
        if let (Some(shown), Some(fid)) = (&self.shown, reflex_fid) {
            shown.reflex_marker(fid, reflex::Marker::InputSample);
        }
        self.sync_hud_pad_handoff();
        let neutral_for_melee =
            self.panel_open() || (self.ext.wants_hud() && self.ext.hud_takes_pad());
        let mut raw_pads = if neutral_for_melee {
            self.pending_sample = None;
            self.neutral_pads()
        } else {
            self.pending_sample
                .take()
                .filter(|(t, _)| *t == self.ticks)
                .map_or_else(|| self.inputs.read(), |(_, p)| p)
        };
        if !neutral_for_melee
            && self.delay.frames() > 0
            && let Some(p) = self.session.as_mut().and_then(|s| s.console.as_mut())
        {
            p.hooks.mask_held(&mut raw_pads);
        }
        let holds = self.args.holds.as_ref().map(|h| h.at(self.ticks));
        let panel_open = self.panel_open();
        let tick_idx = self.ticks;
        let session = self.session.as_mut().expect("a match");
        self.snap.give(session);
        let mut tick_ext = self.tick_ext.take();
        let delay = &mut self.delay;
        let stepped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            step_with_ext(
                session,
                &mut tick_ext,
                delay,
                raw_pads,
                holds,
                panel_open,
                tick_idx,
            )
        }))
        .map_err(|p| (panic_text(&p), report::take_last()));
        self.tick_ext = tick_ext;
        let (f, pads, rolled_back, open_panel) = match stepped {
            Ok((f, p, rb, op)) => (Ok(f), p, rb, op),
            Err(e) => (Err(e), raw_pads, false, false),
        };
        if let (Some(shown), Some(fid)) = (&self.shown, reflex_fid) {
            shown.reflex_marker(fid, reflex::Marker::SimulationEnd);
        }
        let simulated = start.elapsed();
        // Paced frames draw the session itself until a tick runs beside them: no copy.
        let effective = self.mode.for_scene(session.run.is_match_scene());
        let made = match &f {
            Ok(Some(f)) if effective.paced() => {
                fill_back(&mut self.paced.back, session, effective, f, pads, false)
            }
            _ => None,
        };
        let done = Instant::now();
        self.after_tick(
            plan,
            Ran {
                start,
                simulated,
                f,
                made,
                rolled_back,
                open_panel,
                done,
            },
        )
    }

    /// With Interpolate or Extrapolate, runs the tick `plan` places on the tick's own thread
    /// ([`paced::Ticker`]) while this thread draws the latest tick's frames from the copy of
    /// what it left: with `first`, the frame due then, which would still be drawing when the
    /// tick starts; then any frame due before the frame the tick is meant for, which waits for
    /// the tick (it shows it). The tick reads the controllers when it starts, as on this thread,
    /// and after it the copy of what it left and the next tick's prediction are made beside each
    /// other ([`fill_back`]). False when the match stopped.
    fn tick_beside(
        &mut self,
        plan: jit::Plan,
        first: Option<Instant>,
        first_tick_of_turn: bool,
    ) -> bool {
        let held = self.hold.take();
        self.show_held(held);
        let live_reflex = !self.unshown && !self.panel_pauses();
        let presampled =
            !self.panel_open() && self.pending_sample.is_some_and(|(t, _)| t == self.ticks);
        let sleep_now = first.is_none()
            && should_reflex_sleep(
                live_reflex,
                first_tick_of_turn,
                plan,
                Instant::now(),
                presampled,
            );
        let reflex_fid = if live_reflex && let Some(shown) = self.shown.as_mut() {
            // Only sleep on the first on-time tick of a turn, never on catch-up ticks, late
            // ticks, pre-sampled sim-delay ticks, or speculative high-refresh sub-frames
            // (`first.is_some()`).
            if sleep_now {
                shown.reflex_sleep();
            }
            let fid = shown.reflex_begin_frame();
            shown.reflex_marker(fid, reflex::Marker::SimulationStart);
            shown.reflex_marker(fid, reflex::Marker::InputSample);
            Some(fid)
        } else {
            None
        };
        // Synchronize HUD controller ownership BEFORE lending `self.session`, so an exit transition
        // can hand held buttons/stick straight to `session.console.hooks.after_panel`.
        self.sync_hud_pad_handoff();
        let mut session = self.session.take().expect("a match");
        self.session_lent = true;
        // The frames meanwhile draw a copy of what the latest tick left: made now if that tick
        // ran on this thread.
        self.paced.make_current(&session.run);
        let neutral = self.panel_open() || (self.ext.wants_hud() && self.ext.hud_takes_pad());
        let panel_open = self.panel_open();
        let neutral_pads = self.neutral_pads();
        let mut inputs = (!neutral).then(|| self.inputs.lend());
        let delay_frames = self.delay.frames();
        let mut delay = std::mem::replace(
            &mut self.delay,
            melee_input::Delay::placeholder(delay_frames),
        );
        let sim_delay = self.sim_delay;
        let presampled = if neutral {
            self.pending_sample = None;
            None
        } else {
            self.pending_sample
                .take()
                .filter(|(t, _)| *t == self.ticks)
                .map(|(_, p)| p)
        };
        let holds = self.args.holds.as_ref().map(|h| h.at(self.ticks));
        let mut back = std::mem::take(&mut self.paced.back);
        let mut snap = std::mem::take(&mut self.snap);
        let mut tick_ext = self.tick_ext.take();
        let tick_idx = self.ticks;
        let mode = self.mode;
        let ticker = self.ticker.take().unwrap_or_default();
        let (ran, drawn) = ticker.beside(
            || {
                let mut raw_pads = match (&mut inputs, presampled) {
                    (None, _) => {
                        timing::sleep_until(plan.start);
                        neutral_pads
                    }
                    (_, Some(p)) => {
                        timing::sleep_until(plan.start);
                        p
                    }
                    (Some(inp), None) if !sim_delay.is_zero() => {
                        let poll_at = plan.start.checked_sub(sim_delay).unwrap_or(plan.start);
                        timing::sleep_until(poll_at);
                        let p = inp.read();
                        timing::sleep_until(plan.start);
                        p
                    }
                    (Some(inp), None) => {
                        timing::sleep_until(plan.start);
                        inp.read()
                    }
                };
                if !neutral
                    && delay.frames() > 0
                    && let Some(p) = session.console.as_mut()
                {
                    p.hooks.mask_held(&mut raw_pads);
                }
                let start = Instant::now();
                snap.give(&mut session);
                let stepped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    step_with_ext(
                        &mut session,
                        &mut tick_ext,
                        &mut delay,
                        raw_pads,
                        holds,
                        panel_open,
                        tick_idx,
                    )
                }))
                .map_err(|p| (panic_text(&p), report::take_last()));
                let (f, pads, rolled_back, open_panel) = match stepped {
                    Ok((f, p, rb, op)) => (Ok(f), p, rb, op),
                    Err(e) => (Err(e), raw_pads, false, false),
                };
                let simulated = start.elapsed();
                let effective = mode.for_scene(session.run.is_match_scene());
                let made = match &f {
                    Ok(Some(f)) => fill_back(&mut back, &session, effective, f, pads, true),
                    _ => None,
                };
                Ran {
                    start,
                    simulated,
                    f,
                    made,
                    rolled_back,
                    open_panel,
                    done: Instant::now(),
                }
            },
            |done| self.frames_beside(&plan, done, first),
        );
        self.ticker = Some(ticker);
        self.tick_ext = tick_ext;
        self.session = Some(session);
        self.session_lent = false;
        if let Some(inputs) = inputs {
            self.inputs.give_back(inputs);
        }
        self.delay = delay;
        self.paced.back = back;
        self.snap = snap;
        self.stats.beside += u64::from(drawn > 0);
        if let (Some(shown), Some(fid)) = (&self.shown, reflex_fid) {
            shown.reflex_marker(fid, reflex::Marker::SimulationEnd);
        }
        self.reflex_frame_id = reflex_fid;
        self.after_tick(plan, ran)
    }

    /// The latest tick's frames while the next runs on the tick's thread ([`App::tick_beside`]):
    /// the one due at `first`, then each that comes due before the frame the tick is meant for
    /// (`plan`'s target), until the tick is done. The frame meant for the tick, and any after
    /// it, wait for the tick: they show it. How many were drawn.
    fn frames_beside(
        &mut self,
        plan: &jit::Plan,
        done: &paced::Done,
        first: Option<Instant>,
    ) -> u32 {
        let mut drawn = 0;
        if let Some(now) = first {
            self.draw_now(now);
            drawn += 1;
        }
        let half = self
            .pacer
            .as_ref()
            .map_or(Duration::ZERO, |p| p.refresh() / 2);
        loop {
            if done.is_done() {
                break;
            }
            let before = self
                .frame_due(Instant::now())
                .filter(|&d| plan.target.is_some_and(|t| d + half < t));
            let Some(due) = before else {
                done.wait();
                break;
            };
            if done.wait_until(due) {
                break;
            }
            // The frames the GPU finished meanwhile, as [`App::run_due`] takes them in before a
            // frame drawn without a tick beside it: one that missed its refresh moves this one on
            // past the frames queued behind it ([`jit::OnScreen::ready`]).
            self.collect_done();
            if self.pacer.as_ref().is_some_and(|p| p.due() > due) {
                continue;
            }
            self.draw_now(Instant::now());
            drawn += 1;
        }
        drawn
    }

    /// What follows a tick that ran (`ran`), on this thread or beside the frames: the rumble,
    /// a live match's handoff, Melee's clock, and with Off the tick's frame drawn and presented,
    /// with Interpolate and Extrapolate the frames' new tick; false when the match stopped.
    fn after_tick(&mut self, plan: jit::Plan, ran: Ran) -> bool {
        let Ran {
            start,
            simulated,
            f,
            made,
            rolled_back,
            open_panel,
            done,
        } = ran;
        if rolled_back {
            self.frames.notify_rollback();
        }
        if open_panel {
            self.ext_open_panel = true;
        }
        let f = match f {
            Ok(Some(f)) => {
                self.stalled = false;
                f
            }
            Ok(None) => {
                // Extension requested `TickOutcome::Stall`: freeze both interpolation and
                // extrapolation on the last authoritative image and keep Settings / interactive HUD
                // alive in High Refresh Off without advancing simulation.
                self.stalled = true;
                self.paced.hold_still();
                self.jit.ran(&plan);
                if !self.effective_mode.paced() {
                    if self.panel_open() {
                        if let Some(s) = &self.shown {
                            s.window.request_redraw();
                        }
                    } else if self.ext.wants_hud() {
                        self.redraw_stalled_hud();
                    }
                }
                return true;
            }
            Err((why, last)) => {
                self.stalled = false;
                self.record_stop(why, last);
                return false;
            }
        };
        self.host_times.sim(simulated);
        // Counted, and whether it's to be forgotten, before the handoff below forgets the
        // predictor's copy.
        let forget = self.predicted(made);
        let panel_open = self.panel_open();
        let session = self.session.as_mut().expect("a match");
        // The tick before's draws don't draw the state this one left.
        if let Some(old) = self.still.take() {
            session.recycle(old);
        }
        let replay = session.replay.is_some();
        // The pad library's motor commands this tick, to the controllers (suppressed while the
        // settings overlay is open or during replay playback so controllers stay quiet).
        if f.pads.motors.iter().any(Option::is_some) {
            for (on, m) in self.motors.iter_mut().zip(f.pads.motors) {
                if let Some(m) = m {
                    *on = m == melee_sim::input::rumble::Motor::Rumble;
                }
            }
            if !panel_open && !replay {
                self.inputs
                    .rumble(host_rumble(self.motors, panel_open, replay));
            }
        }
        let audio = session.sound.as_ref().and_then(sound::Sound::stats);
        let samples = session.sound.as_ref().map(|s| s.samples().len());
        let length = session.length;
        self.follow_live();
        let tick = self.tick_length();
        let wall = length.map(|l| self.wall(l));
        // A match's own session: its first tick starts the match.
        if self.ticks == 0
            && let (Some(r), Some(s)) = (&mut self.renderer, &self.session)
            && s.is_match()
        {
            prepare_match(r, &self.frames, s);
        }
        self.give_snapshot(&f.draws);
        self.jit.ran(&plan);
        // A long tick (a scene's load) holds the next tick back by its length on Melee's
        // timeline, as a console plays on through the load, and by the dry spell its own
        // computing caused (a longer one is a stall's, the host late before the tick).
        let dry = audio.map_or(Duration::ZERO, |a| a.dry.min(simulated));
        let later = wall.map_or(Duration::ZERO, |l| self.jit.took(l, dry));
        self.stats.ticks += 1;
        self.ticks += 1;
        let session = self.session.as_mut().expect("a match");
        if let Some(v) = &mut self.viewer {
            v.ticked(session, self.ticks, Some(&f.draws));
        }
        if self.max_ticks.is_some_and(|n| self.ticks >= n) {
            session.ended = true;
        }
        self.sync_ahead_playback();
        if tick != self.jit.tick() {
            // A game sped up (Lightning Melee) runs its engine ticks more often: Melee's clock
            // follows from the next tick, and the frames between ticks too.
            self.jit.set_tick(tick);
            if self.mode.paced() {
                self.start_pacing(self.mode);
            }
        }
        let mut frame = None;
        let mut id = None;
        let long = !later.is_zero();
        let effective = self
            .mode
            .for_scene(self.session.as_ref().expect("a match").run.is_match_scene());
        self.effective_mode = effective;
        if self.mode.paced() {
            // A tick that draws nothing is kept too: the frames hold the image shown until a
            // tick draws again, rather than draw the last tick's draws on the new state
            // ([`paced`]).
            let session = self.session.as_mut().expect("a match");
            // After a long tick the frames hold the image shown before the load until the
            // load's length has passed, then draw the tick as it is (Interpolate blends nothing
            // across the load; Extrapolate's frame then is the tick's own) and move on from
            // there as the tick's due time then says.
            if long {
                self.hold.tick(None, plan.due, later);
                self.paced.loading();
            }
            // The copy of what the tick left and the next tick's prediction, made after it on
            // its thread (the controllers the next tick will see if they're known, an added delay
            // having read them, else these held), become what the frames draw.
            self.scene_rest = SceneRest::of(session);
            if let Some(old) = self
                .paced
                .landed(effective, session.game(), f, plan.due + later)
            {
                session.recycle(old);
            }
            if forget {
                self.paced.forget();
            }
            if !long {
                self.jit.tick_done(start, done, plan.target);
            }
        } else if long && !f.draws.is_empty() {
            // A long tick's frame is the scene's first after the load: it waits until the load's
            // length has passed, the frame from before the load on screen meanwhile.
            self.live.reset_pacing_gap();
            self.hold.tick(Some(f), plan.due, later);
        } else {
            let drew = !f.draws.is_empty() && plan.render && !self.panel_pauses();
            if drew {
                if let Some((mut times, shown)) = self.draw_frame_timed(&f.draws, start, None) {
                    times.target = plan.target.map(|t| t.saturating_duration_since(start));
                    id = Some(self.watch(&shown, start, plan.target, false));
                    frame = Some(times);
                }
                self.stats.frame(start.elapsed());
            }
            // Kept to draw again while the settings panel shows ([`App::draw_still`]).
            if drew || (self.panel_pauses() && !f.draws.is_empty()) {
                self.still = Some(f);
            } else {
                self.session.as_mut().expect("a match").recycle(f);
            }
        }
        let t = latency::Tick {
            at: Some(start),
            late: start.saturating_duration_since(plan.start),
            ages: self.inputs.ages,
            adapter_reports: self.inputs.adapter.as_ref().map(|a| a.reports()),
            sim: simulated,
            frame,
            audio,
            length,
            samples,
        };
        if self.mode.paced() && !long {
            // Logged with the first frame drawn after it.
            if let Some(p) = self.pending.replace(t) {
                self.queue_row(None, p);
            }
        } else {
            // A long tick's frame waits for its load's length on purpose: its row has none.
            if let Some(p) = self.pending.take() {
                self.queue_row(None, p);
            }
            self.queue_row(id, t);
        }
        true
    }

    /// Has the GPU's timing thread note when the frame `shown` presented is done: a frame
    /// started at `start` (its tick's start with Off) and meant for `target`.
    fn watch(
        &mut self,
        shown: &present::Presented,
        start: Instant,
        target: Option<Instant>,
        paced: bool,
    ) -> u64 {
        let id = shown.done_id.unwrap_or_else(|| {
            let device = &self.gpu.device;
            let queue = &self.gpu.queue;
            let g = self
                .gpu_done
                .get_or_insert_with(|| present::GpuDone::new(device, queue));
            g.watch()
        });
        if let Some(t) = target {
            self.on_screen.sent(shown.number, t, paced);
        }
        if self.inflight.len() >= 64
            && let Some(old) = self.inflight.pop_front()
        {
            self.retire_inflight(old, false);
        }
        self.inflight.push_back(InFlight {
            id,
            start,
            target,
            paced,
            number: shown.number,
            display_gen: self.display_gen,
            done_at: None,
        });
        id
    }

    /// Records GPU completion timing (`frame_lead` / `jit.counts` / `jit.ready`) for `f` and
    /// optionally updates `on_screen` (true for in-order completions before OS display feedback,
    /// false for late callbacks arriving after `on_screen.displayed` already consumed `f.number`).
    /// Finishes an `InFlight` frame whose GPU completion timestamp arrived. When `in_order` is
    /// false (a late callback retired ahead of display feedback), records non-ordering totals
    /// (`frame_lead.add` and `jit.counts`) without updating out-of-order streaks (`met`/`missed`,
    /// `jit.ready`). Returns whether the GPU missed its refresh deadline.
    fn finish_inflight(&mut self, f: InFlight, in_order: bool) -> bool {
        let id = f.id;
        let at = f.done_at.expect("completed");
        let same_display = f.display_gen == self.display_gen;
        if !same_display {
            if let Some(r) = self.rows.iter_mut().find(|r| r.id == Some(id)) {
                let from = r.tick.at.unwrap_or(f.start);
                if let Some(t) = &mut r.tick.frame {
                    t.ready = Some(at.saturating_duration_since(from));
                    if !t.measured {
                        t.shown = Some(at.saturating_duration_since(from));
                    }
                    t.missed = None;
                }
                r.done = true;
                r.queued = Instant::now();
            }
            return false;
        }
        let shown = match (self.waits, self.grid, f.target) {
            (true, Some(g), Some(t)) => jit::shown_at(g, t, at),
            (true, Some(g), None) => g.at_or_after(at + jit::LATCH),
            _ => at,
        };
        // By how much the frame missed its refresh, if it did.
        let late = if f.paced {
            self.frame_lead.add(at.saturating_duration_since(f.start));
            let period = self.pacer.as_ref().map_or(Duration::ZERO, |p| p.refresh());
            f.target.map(|t| {
                let late = jit::missed_by(self.grid, t, at, period);
                self.jit.counts.targeted += 1;
                if late.is_some() {
                    self.jit.counts.missed += 1;
                    if in_order {
                        self.frame_lead.missed();
                    }
                } else if in_order {
                    self.frame_lead.met();
                }
                late
            })
        } else if in_order {
            // One frame a tick's schedule takes the late refresh itself
            // ([`jit::Scheduler::ready`]): only whether it missed matters here.
            (self.jit.ready(f.start, f.target, at, self.grid)).map(|m| m.then_some(Duration::ZERO))
        } else {
            // Late out-of-order completion on the 1-frame-per-tick schedule: record lead cost and
            // grid-gated totals without disturbing out-of-order streak state.
            self.jit
                .record_late(f.start, f.target, at, self.grid)
                .map(|m| m.then_some(Duration::ZERO))
        };
        let missed = late.map(|l| l.is_some());
        // A paced frame that missed: the frames queued behind it are passed over now, as one
        // frame a tick's are, measured or not. If an older display verdict is still unresolved in
        // `pending_displays`, or an older present is still awaiting exact OS display feedback,
        // defer the paced GPU-miss verdict into `pending_displays` so it cannot advance `drained`
        // and suppress the older display verdict.
        if in_order && let Some(l) = late {
            let wait_display = l.is_some()
                && self.exact_steering_feedback()
                && self.on_screen.has_older_unshown(f.number);
            if self.pending_displays.has_older_unresolved(f.number) || wait_display {
                if let Some(g) = self.on_screen.ready_deferred(f.number, l) {
                    self.pending_displays.push_gpu_miss(g, Instant::now());
                }
            } else if let Some(v) = self.on_screen.ready(f.number, l) {
                self.measured(v);
            }
        }
        if let Some(r) = self.rows.iter_mut().find(|r| r.id == Some(id)) {
            let from = r.tick.at.unwrap_or(f.start);
            if let Some(t) = &mut r.tick.frame {
                t.ready = Some(at.saturating_duration_since(from));
                if !t.measured {
                    t.shown = Some(shown.saturating_duration_since(from));
                }
                t.missed = missed;
            }
            r.done = true;
            r.queued = Instant::now();
        }
        missed.unwrap_or(false)
    }

    /// Whether the active presentation backend delivers exact OS display feedback that steers
    /// pacing/lead (`measures_frames() && steers()`).
    fn exact_steering_feedback(&self) -> bool {
        self.shown
            .as_ref()
            .is_some_and(|s| s.feedback().measures_frames() && s.feedback().steers())
    }

    /// Emits ready verdicts from `pending_displays` strictly in present order.
    fn drain_pending_displays(&mut self, now: Instant) {
        let wait_older = self.exact_steering_feedback();
        let mut pending = std::mem::take(&mut self.pending_displays);
        let mut ready = std::mem::take(&mut self.ready_verdicts);
        ready.clear();
        pending.drain(
            &mut self.on_screen,
            now,
            wait_older,
            |number, v, from_display| {
                ready.push((number, v, from_display));
            },
        );
        self.pending_displays = pending;
        for (number, v, from_display) in ready.drain(..) {
            if from_display && matches!(v, jit::Verdict::Late { .. }) {
                self.live.mark_missed(number);
            }
            self.measured(v);
        }
        self.ready_verdicts = ready;
    }

    /// Retires an `InFlight` frame's latency log row so later rows never block 500 ms on it while
    /// preserving `r.number` for OS display feedback. When `keep_for_late` is true, keeps a bounded
    /// entry in `late_inflight` so a late GPU callback still feeds `frame_lead` / `jit.counts` and
    /// resolves any deferred display verdict without mis-blaming the display for a GPU miss.
    fn retire_inflight(&mut self, f: InFlight, keep_for_late: bool) {
        if let Some(r) = self.rows.iter_mut().find(|r| r.id == Some(f.id)) {
            r.done = true;
            r.queued = Instant::now();
        }
        if keep_for_late && f.display_gen == self.display_gen {
            let evicted = if self.late_inflight.len() >= 8 {
                self.late_inflight.pop_front()
            } else {
                None
            };
            self.late_inflight.push_back(LateInFlight { frame: f });
            if let Some(old) = evicted {
                self.pending_displays.mark_unknown(old.frame.number);
                self.drain_pending_displays(Instant::now());
            }
        }
    }

    /// Drains newly completed GPU timestamps into `inflight` and `late_inflight`.
    fn absorb_gpu_done(&mut self) {
        let mut done = std::mem::take(&mut self.done_buf);
        if let Some(g) = &self.gpu_done {
            g.finished_into(&mut done);
        } else {
            done.clear();
        }
        let mut matched_late = std::mem::take(&mut self.matched_late_buf);
        matched_late.clear();
        for (id, at) in done.drain(..) {
            if let Some(f) = self.inflight.iter_mut().find(|f| f.id == id) {
                f.done_at = Some(at);
            } else if let Some(pos) = self.late_inflight.iter().position(|e| e.frame.id == id) {
                let mut e = self.late_inflight.remove(pos).expect("late inflight");
                e.frame.done_at = Some(at);
                matched_late.push(e);
            }
        }
        self.done_buf = done;
        if !matched_late.is_empty() {
            matched_late.sort_by_key(|e| e.frame.number);
            for e in matched_late.drain(..) {
                let number = e.frame.number;
                let same_display = e.frame.display_gen == self.display_gen;
                let gpu_missed = self.finish_inflight(e.frame, false);
                if same_display {
                    self.pending_displays
                        .mark_gpu(number, jit::DeferredGpu::from_missed(gpu_missed));
                }
            }
            self.drain_pending_displays(Instant::now());
        }
        self.matched_late_buf = matched_late;
    }

    /// Takes in the frames the GPU finished: their costs and missed refreshes, and their log
    /// rows' times; writes the rows that are complete.
    fn collect_done(&mut self) {
        // Stage OS display feedback first, then absorb GPU completion timestamps so any GPU
        // callback delivered alongside `drain_displayed` is available immediately, and any older
        // unresolved display enters `pending_displays` before newer GPU misses are processed.
        let mut displayed = std::mem::take(&mut self.displayed_buf);
        displayed.clear();
        let (measures, steers) = match &mut self.shown {
            Some(s) => {
                s.drain_displayed(&mut displayed);
                (s.feedback().measures_frames(), s.feedback().steers())
            }
            None => (false, true),
        };
        self.absorb_gpu_done();
        for &d in &displayed {
            // Watched only (`MELEE_PRESENT_FEEDBACK=watch`): attribute measured timestamps to
            // log rows without changing GPU retirement or pacing/lead bookkeeping.
            if steers {
                // A displayed present proves all earlier presents are past: flush any
                // already-completed `inflight` entries up to `d.number` in submission order
                // BEFORE calling `on_screen.displayed(d.number)` so GPU misses are never
                // mis-blamed on the display, and retire any entry without a GPU callback while
                // retaining a bounded late slot so a slightly delayed callback still feeds
                // pacing/lead accounting.
                while self.inflight.front().is_some_and(|f| f.number <= d.number) {
                    let f = self.inflight.pop_front().expect("the frame");
                    if f.done_at.is_some() {
                        self.finish_inflight(f, true);
                    } else {
                        self.retire_inflight(f, true);
                    }
                }
                if d.exact {
                    if d.steers_pacing {
                        self.vrr.add(d.at);
                        if let Some(p) = &mut self.pacer {
                            p.displayed(d.at);
                        }
                    }
                    // A frame meant for a refresh: shown late, the frames queued behind it wait a
                    // refresh fewer, and the lead takes the measured miss ([`jit::OnScreen`]). If
                    // this frame's GPU callback is still pending in `late_inflight`, defer
                    // attribution until the GPU timestamp arrives (or expires) rather than assuming
                    // the GPU met its deadline and mis-blaming the display.
                    if let Some(g) = self.grid {
                        let awaiting_gpu = self
                            .late_inflight
                            .iter()
                            .any(|e| e.frame.number == d.number);
                        if awaiting_gpu || !self.pending_displays.is_empty() {
                            if let Some(sent) = self.on_screen.defer_displayed(d.number) {
                                let gpu = if awaiting_gpu {
                                    None
                                } else {
                                    Some(jit::DeferredGpu::from_missed(
                                        sent.gpu_missed().unwrap_or(false),
                                    ))
                                };
                                let now = Instant::now();
                                self.pending_displays.push(sent, d.at, g.period, gpu, now);
                                self.drain_pending_displays(now);
                            }
                        } else if let Some(v) = self.on_screen.displayed(d.number, d.at, g.period) {
                            if matches!(v, jit::Verdict::Late { .. }) {
                                self.live.mark_missed(d.number);
                            }
                            self.measured(v);
                        }
                    } else {
                        self.on_screen.discard_through(d.number);
                    }
                } else {
                    self.on_screen.discard_through(d.number);
                }
            } else {
                self.on_screen.discard_through(d.number);
            }
            if let Some(r) = self.rows.iter_mut().find(|r| r.number == Some(d.number))
                && let Some(t) = &mut r.tick.frame
            {
                let from = r.tick.at.unwrap_or(d.at);
                t.shown = Some(d.at.saturating_duration_since(from));
                t.measured = true;
            }
        }
        displayed.clear();
        self.displayed_buf = displayed;
        // Drain remaining completed frames strictly in submission order so out-of-order callback
        // wakeups never reorder `Lead::met`/`missed` streaks or `OnScreen::drained` verdicts; skip
        // a stalled head only once 4 later frames have already completed ahead of it.
        while let Some(front) = self.inflight.front() {
            if front.done_at.is_none() {
                let completed_after = self
                    .inflight
                    .iter()
                    .skip(1)
                    .filter(|f| f.done_at.is_some())
                    .count();
                if completed_after >= 4 {
                    let stale = self.inflight.pop_front().expect("stalled head");
                    self.retire_inflight(stale, true);
                    continue;
                }
                break;
            }
            let f = self.inflight.pop_front().expect("the frame");
            self.finish_inflight(f, true);
        }
        if !self.pending_displays.is_empty() {
            self.drain_pending_displays(Instant::now());
        }
        if self.vrr.answer() != self.vrr_said {
            self.vrr_said = self.vrr.answer();
            eprintln!("display: {}", self.vrr.describe());
        }
        let now = Instant::now();
        while let Some(r) = self.rows.front() {
            let measured = r.tick.frame.is_some_and(|f| f.measured);
            let complete = r.done && (measured || !measures || now - r.queued > SHOWN_WAIT);
            if !(r.id.is_none() || complete || now - r.queued > ROW_WAIT) {
                break;
            }
            let r = self.rows.pop_front().expect("a row");
            self.log_tick(r.tick);
        }
    }

    /// What a frame's time on screen said, measured or (a paced frame the GPU missed, by the
    /// estimate, [`jit::OnScreen::ready`]) not: to the frames' lead and pacer with Interpolate or
    /// Extrapolate, else to the ticks' schedule.
    fn measured(&mut self, v: jit::Verdict) {
        match v {
            jit::Verdict::OnTime { paced: true } => self.frame_lead.shown(false),
            jit::Verdict::OnTime { paced: false } => self.jit.lead.shown(false),
            jit::Verdict::Late {
                by,
                paced: true,
                blame,
            } => {
                if let Some(p) = &mut self.pacer {
                    p.shown_late(by);
                }
                self.jit.counts.shown_late(blame);
                if blame {
                    self.frame_lead.shown(true);
                }
            }
            jit::Verdict::Late {
                by,
                paced: false,
                blame,
            } => self.jit.shown_late(by, blame),
        }
    }

    /// Queues a tick's row, to be written once its frame's GPU time is in.
    fn queue_row(&mut self, id: Option<u64>, tick: latency::Tick) {
        let number = id
            .and_then(|i| self.inflight.iter().find(|f| f.id == i))
            .map(|f| f.number);
        self.rows.push_back(Row {
            id,
            number,
            tick,
            done: false,
            queued: Instant::now(),
        });
    }

    /// With Extrapolate, after the latest tick's prediction was made beside the copy of what it
    /// left (`made`, None when there was none to make): it's counted, and said once if it
    /// stopped. After a tick without a display pass the frames hold the image shown, and
    /// nothing is predicted. Whether it's to be forgotten: a predicted tick that loads (a
    /// trophy's model: the copy ran long; a new scene's isn't predicted at all) is, as its frame
    /// is the one after the load, which the screen shows only once the load's length has
    /// passed, so the frames until the real tick draw the latest as it is.
    fn predicted(&mut self, made: Option<Result<Cost, String>>) -> bool {
        let session = self.session.as_ref().expect("a match");
        match made {
            Some(Ok(cost)) => {
                self.stats.predictions += 1;
                self.stats.predicting += cost.total();
                let predicted = (self.paced.back.predictor.predicted())
                    .and_then(|c| c.game().audio.clock.as_ref().map(|c| c.now));
                session
                    .timeline()
                    .zip(predicted)
                    .map(|(b, a)| melee_time(b, a))
                    .is_some_and(|length| jit::is_long(self.wall(length), self.jit.tick()))
            }
            Some(Err(why)) if !self.prediction_failed => {
                eprintln!("the next tick's prediction stopped (frames draw the latest): {why}");
                self.prediction_failed = true;
                false
            }
            Some(Err(_)) | None => false,
        }
    }

    fn log_tick(&mut self, t: latency::Tick) {
        if let Some(p) = &mut self.perf {
            p.sim(t.sim);
        }
        self.live.tick(t);
        if let Some(log) = &mut self.latency {
            log.tick(t);
        }
    }

    /// With Interpolate or Extrapolate, draws the frame that's due, if one is: between the last
    /// two ticks, or the latest and the next predicted, at the fraction its display time gives
    /// ([`pacing`]). Aligned to the refreshes, each frame starts its lead before the refresh
    /// it's meant for. After a tick that drew nothing its refreshes keep the image shown.
    /// Charges any beside-frame tick to `turn_ticks` and skips launching another tick when
    /// `allow_tick` is false (budget already spent). Returns `(next_due, ticked)`.
    fn draw_due(&mut self, allow_tick: bool, turn_ticks: &mut u32) -> (Option<Instant>, bool) {
        let now = Instant::now();
        let Some(due) = self.frame_due(now) else {
            return (None, false);
        };
        if now < due {
            return (Some(due), false);
        }
        // The next tick would start while this frame is drawing: it runs on its own thread
        // beside the frame rather than wait for it to end ([`App::tick_beside`]).
        let mut ticked = false;
        match allow_tick.then(|| self.tick_within(now)).flatten() {
            Some(plan) => {
                if self.tick_beside(plan, Some(now), false) {
                    *turn_ticks += 1;
                    ticked = true;
                }
            }
            None => self.draw_now(now),
        }
        (self.pacer.as_ref().map(pacing::Pacer::due), ticked)
    }

    /// When the next paced frame is due, its alignment to the refreshes brought up to date; none
    /// without a pacer or a tick to draw.
    fn frame_due(&mut self, now: Instant) -> Option<Instant> {
        let aligned = self
            .grid
            .filter(|_| self.policy == Some(jit::Policy::Aligned));
        let lead = self.frame_lead.get();
        let (Some(pacer), Some(_)) = (&mut self.pacer, self.paced.due()) else {
            return None;
        };
        if aligned.is_some() != pacer.target().is_some() {
            pacer.align(now, aligned, lead);
        }
        Some(pacer.due())
    }

    /// With Interpolate or Extrapolate, the next tick's plan when it starts within a frame
    /// started at `now` (the frames' recent cost on this thread), so it runs beside the frame.
    fn tick_within(&mut self, now: Instant) -> Option<jit::Plan> {
        if self.session.is_none() || self.ended() || self.hold.holds(now) {
            return None;
        }
        if let Some(s) = &mut self.session
            && !s.comm_wait_ready(now)
        {
            return None;
        }
        let plan = self.plan_tick(now);
        (self.ticks_beside() && plan.start < now + self.frame_cpu.get()).then_some(plan)
    }

    /// Whether ticks run on their own thread beside the frames ([`App::tick_beside`]): with
    /// Interpolate or Extrapolate, unless the ticks keep the fixed timer. Its ticks start at their
    /// due times whatever the frames do, so every frame due while one runs waits for it either
    /// way, and a tick beside a frame runs slower for the processor they share (on the worker,
    /// 2026-11-28, the tick 1.1 to 1.4 ms on Fountain of Dreams): the tick runs on this thread
    /// there, before the frames that show it, as it did before.
    fn ticks_beside(&self) -> bool {
        self.mode.paced() && self.policy != Some(jit::Policy::Timer)
    }

    /// Draws the paced frame due at `now` ([`App::draw_due`]) from the copy of what the latest
    /// tick left, and aligns the next.
    fn draw_now(&mut self, now: Instant) {
        let aligned = self
            .grid
            .filter(|_| self.policy == Some(jit::Policy::Aligned));
        let (Some(pacer), Some(due)) = (&mut self.pacer, self.paced.due()) else {
            return;
        };
        let target = pacer.target();
        let t = pacer.start(now, due);
        let paced = std::mem::take(&mut self.paced);
        let rest = std::mem::take(&mut self.scene_rest);
        // None after a tick that drew nothing, or through a scene's load: the refresh shows the
        // image shown before.
        let drawn = if self.hold.holds(now) {
            None
        } else {
            let draw_mode = paced.mode().unwrap_or(self.effective_mode);
            paced
                .draws(draw_mode, t)
                .and_then(|(draws, blend)| match paced.shown() {
                    Some(shown) => {
                        Some(self.draw_frame_of(&rest.with(shown), draws, now, Some(blend), true))
                    }
                    // No tick beside the frames: the session as the latest tick left it.
                    None => {
                        let s = self.session.take()?;
                        self.session_lent = true;
                        let drawn =
                            self.draw_frame_of(&Scene::of(&s), draws, now, Some(blend), true);
                        self.session = Some(s);
                        self.session_lent = false;
                        Some(drawn)
                    }
                })
        };
        self.paced = paced;
        self.scene_rest = rest;
        if drawn.is_some() {
            let cpu = now.elapsed();
            self.stats.frame(cpu);
            self.frame_cpu.add(cpu);
        }
        if let Some((mut times, shown)) = drawn.flatten() {
            if let Some(p) = &mut self.pacer {
                p.presented(now, times.acquire, shown.acquired, shown.presented);
            }
            times.target = target.map(|t| t.saturating_duration_since(now));
            let id = self.watch(&shown, now, target, true);
            if let Some(mut p) = self.pending.take() {
                // Timed from the tick's start, so the row measures from its controller read.
                let since =
                    p.at.map_or(Duration::ZERO, |at| now.saturating_duration_since(at));
                times.rendered += since;
                times.presented += since;
                times.target = times.target.map(|t| t + since);
                p.frame = Some(times);
                self.queue_row(Some(id), p);
            }
        }
        let lead = self.frame_lead.get();
        if let Some(pacer) = &mut self.pacer {
            pacer.align(Instant::now(), aligned, lead);
        }
    }

    /// The display's refresh period and whether frames wait for a refresh, for the pacer; the
    /// monitor's rate and identity are kept for the refresh times and VRR phase detection.
    fn display_refresh(&mut self) -> (Duration, bool) {
        let Some(s) = &self.shown else {
            return (pacing::refresh_period(None), false);
        };
        s.sync_vblank_monitor();
        let mon = s.window.current_monitor();
        self.on_primary_monitor = match (&mon, s.window.primary_monitor()) {
            (Some(cur), Some(pri)) => *cur == pri,
            _ => true,
        };
        self.monitor_id = mon.as_ref().map(|m| {
            let pos = m.position();
            let size = m.size();
            MonitorId {
                name: m.name(),
                pos: (pos.x, pos.y),
                size: (size.width, size.height),
            }
        });
        self.monitor_hz = match self.args.refresh {
            Some(hz) => Some((hz * 1000.0).round() as u32),
            None => mon.and_then(|m| m.refresh_rate_millihertz()),
        };
        (
            pacing::refresh_period(self.monitor_hz),
            s.present_mode() == wgpu::PresentMode::Fifo,
        )
    }

    /// Starts Melee's clock at the next tick, now, with the timing and margin chosen; a long
    /// tick's wait still to run (the settings panel opened and closed during a scene's load)
    /// is kept, as its sound plays on.
    fn start_clock(&mut self) {
        self.clock_dirty_during_load = false;
        self.display_refresh();
        let tick = self.tick_length();
        reset_clock_state(
            &mut self.jit,
            tick,
            self.margin,
            &mut self.frame_lead,
            &mut self.on_screen,
            &mut self.policy,
            &mut self.inflight,
            &mut self.late_inflight,
            &mut self.pending_displays,
            Instant::now(),
        );
    }

    /// Starts drawing frames as `mode` says, from the next tick.
    fn start_pacing(&mut self, mode: pacing::Mode) {
        self.mode = mode;
        self.effective_mode = self
            .session
            .as_ref()
            .map_or(mode, |s| mode.for_scene(s.run.is_match_scene()));
        self.paced.clear();
        self.pending = None;
        self.prediction_failed = false;
        let (refresh, fifo) = self.display_refresh();
        self.pacer = mode.paced().then(|| {
            eprintln!(
                "high refresh: {}, display at {:.2} Hz",
                mode.key(),
                1.0 / refresh.as_secs_f64()
            );
            pacing::Pacer::new(self.jit.tick(), refresh, fifo, Instant::now())
        });
    }

    /// The display may have changed its rate or output (another monitor, fullscreen).
    fn update_refresh(&mut self) {
        let prev_hz = self.monitor_hz;
        let prev_id = self.monitor_id.clone();
        let (refresh, fifo) = self.display_refresh();
        if self.monitor_hz != prev_hz || self.monitor_id != prev_id {
            self.display_gen = self.display_gen.wrapping_add(1);
            self.grid = None;
            if let Some(s) = &mut self.shown {
                s.reset_feedback_grid();
            }
            self.vrr.reset();
            self.on_screen = jit::OnScreen::default();
            self.pending_displays.clear();
            self.policy = None;
            if let Some(p) = &mut self.pacer {
                p.reset_phase();
            }
        }
        if let Some(p) = &mut self.pacer {
            if p.refresh() != refresh {
                eprintln!("display at {:.2} Hz", 1.0 / refresh.as_secs_f64());
            }
            p.set_refresh(refresh, fifo);
        }
    }

    /// Draws and presents an untimed frame (held/step/rewind/seek), without registering a GPU
    /// completion timing callback.
    fn draw_frame(
        &mut self,
        draws: &[melee_sim::hsd::display::Draw],
        start: Instant,
        blend: Option<Blend<'_>>,
    ) -> Option<(latency::FrameTimes, present::Presented)> {
        self.draw_frame_inner(draws, start, blend, false)
    }

    /// Draws and presents a timed gameplay frame, registering a GPU completion timing callback
    /// right after its final queue submission.
    fn draw_frame_timed(
        &mut self,
        draws: &[melee_sim::hsd::display::Draw],
        start: Instant,
        blend: Option<Blend<'_>>,
    ) -> Option<(latency::FrameTimes, present::Presented)> {
        self.draw_frame_inner(draws, start, blend, true)
    }

    fn draw_frame_inner(
        &mut self,
        draws: &[melee_sim::hsd::display::Draw],
        start: Instant,
        blend: Option<Blend<'_>>,
        timed: bool,
    ) -> Option<(latency::FrameTimes, present::Presented)> {
        let session = self.session.take().expect("a match");
        self.session_lent = true;
        let drawn = self.draw_frame_of(&Scene::of(&session), draws, start, blend, timed);
        self.session = Some(session);
        self.session_lent = false;
        drawn
    }

    /// The internal resolution as the window's size asks unless the settings or `--scale` fixed
    /// it, and the EFB's width as the aspect asks: the renderer's EFB is made again at a new
    /// one, in place.
    fn follow_scale(&mut self) {
        let scale = scale_for(
            self.args.scale,
            self.window_size,
            self.aspect,
            self.args.filters.supersampling,
        );
        let width = self.aspect.efb_width(scale);
        if (scale, width) != (self.scale, self.efb_width) {
            eprintln!("internal resolution: {scale}x ({width}x{})", 480 * scale);
            self.scale = scale;
            self.efb_width = width;
            if let Some(g) = &mut self.renderer {
                g.resize_efb(scale, width);
            }
        }
    }

    /// Draws the paused frame again with the display settings as they are now ([`display`]):
    /// the latest tick's draws on the state it left, as they are (Off's frame; with high
    /// refresh, the tick unblended), kept for the panel to show over. False when there's none
    /// to draw (no tick drew since the session started or came back, a scene's load holds the
    /// screen, Melee stopped): the frame shown stays, under the present's settings. The frame
    /// builder and the renderer draw it as they draw any frame, as high refresh draws a tick
    /// several times; the state is only read (`display_tests`).
    fn draw_still(&mut self) -> bool {
        if self.renderer.is_none()
            || (self.ended() && !self.viewer.as_ref().is_some_and(|v| v.finished))
            || self.viewer.as_ref().is_some_and(|v| v.rewind_building())
            || self.hold.holds(Instant::now())
        {
            return false;
        }
        let Some(session) = self.session.take() else {
            return false;
        };
        let paced = std::mem::take(&mut self.paced);
        let still = self.still.take();
        let draw_mode = paced.mode().unwrap_or(self.effective_mode);
        let draws = (self.mode.paced())
            .then(|| paced.draws(draw_mode, 1.0).map(|(d, _)| d))
            .flatten()
            .or_else(|| still.as_ref().map(|f| f.draws.as_slice()));
        let image = match draws.filter(|d| !d.is_empty()) {
            Some(draws) => {
                self.follow_scale();
                let m = Scene::of(&session);
                (self.renderer.as_mut())
                    .and_then(|g| g.draw(&mut self.frames, m.game, m.data, draws, None).pop())
            }
            None => None,
        };
        self.session = Some(session);
        self.paced = paced;
        self.still = still;
        let drawn = image.is_some();
        if image.is_some() {
            self.last_image = image;
        }
        drawn
    }

    /// Saves a bug capture of a freshly drawn frame into `dir` and records brief feedback.
    #[allow(clippy::too_many_arguments)]
    fn save_capture(
        &mut self,
        dir: &std::path::Path,
        tex: &wgpu::Texture,
        m: &Scene<'_>,
        draws: &[melee_sim::hsd::display::Draw],
        blend: Option<Blend<'_>>,
        before: capture::Regs,
        after: capture::Regs,
        fifo: &[u8],
    ) -> bool {
        let about = capture::About {
            mode: self.effective_mode.key(),
            tick: self.ticks,
            scale: self.scale,
            msaa: self.msaa,
            aspect: self.aspect,
            widescreen: self.frames.hsd.widescreen,
            cosmetic: (
                self.frames.hsd.no_screen_shake,
                self.frames.hsd.pal_stock_icons,
            ),
            corner_copies: (
                self.frames.hsd.fod_reflection_ratio,
                self.frames.hsd.stadium_screen_ratio,
            ),
            notes: format!("{:?}", self.frames.hsd.notes),
        };
        let live = capture::Live {
            before,
            after,
            fifo,
            space: &self.frames.space,
            hsd: format!("{:?}", self.frames.hsd.state),
        };
        match capture::save(
            dir, &self.gpu, tex, m.game, m.data, m.dol, draws, blend, &about, &live,
        ) {
            Ok(()) => {
                eprintln!("captured to {}", dir.display());
                let name = dir
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let note = if name.is_empty() {
                    "Captured frame for bug report".to_owned()
                } else {
                    format!("Captured frame ({name})")
                };
                self.capture_note = Some((note, Instant::now()));
                true
            }
            Err(e) => {
                eprintln!("the capture failed: {e}");
                self.capture_note = Some((format!("Capture failed: {e}"), Instant::now()));
                false
            }
        }
    }

    /// Captures the paused frame immediately if a capture is pending (`self.capture_next`) and
    /// paused draws are available (e.g. F12 pressed while paused/paneled, or flushing before
    /// `report_bug()`). Returns true when a capture was written.
    fn capture_still(&mut self) -> bool {
        if self.capture_next.is_none()
            || self.renderer.is_none()
            || (self.ended() && !self.viewer.as_ref().is_some_and(|v| v.finished))
            || self.viewer.as_ref().is_some_and(|v| v.rewind_building())
            || self.hold.holds(Instant::now())
        {
            return false;
        }
        let Some(session) = self.session.take() else {
            return false;
        };
        let paced = std::mem::take(&mut self.paced);
        let still = self.still.take();
        let draw_mode = paced.mode().unwrap_or(self.effective_mode);
        let draws = (self.mode.paced())
            .then(|| paced.draws(draw_mode, 1.0).map(|(d, _)| d))
            .flatten()
            .or_else(|| still.as_ref().map(|f| f.draws.as_slice()));
        let mut saved = false;
        if let Some(draws) = draws.filter(|d| !d.is_empty()) {
            self.follow_scale();
            let m = Scene::of(&session);
            if let Some(gpu) = self.renderer.as_mut() {
                let before = capture::Regs::of(&gpu.state);
                let fifo = self.frames.frame_blended(m.game, m.data, draws, None);
                let images = gpu.run(&self.frames.space, m.data, &fifo, None);
                if let Some(t) = &self.gpu.timer {
                    for _ in 0..images.len() {
                        t.discard_render();
                    }
                }
                let after = capture::Regs::of(&gpu.state);
                if let Some(tex) = images.last().and_then(|f| f.texture.as_ref())
                    && let Some(dir) = self.capture_next.take()
                {
                    saved = self.save_capture(&dir, tex, &m, draws, None, before, after, &fifo);
                }
                self.frames.give_back_fifo(fifo);
            }
        }
        self.session = Some(session);
        self.paced = paced;
        self.still = still;
        saved
    }

    /// Rebuilds cached UI/overlay painters if `Shown::recreate_surface` changed the swap-chain
    /// pixel format after a `SurfaceError::Lost` event.
    fn sync_surface_format(&mut self) {
        let Some(shown) = &self.shown else {
            return;
        };
        let format = shown.format();
        if self.surface_format == Some(format) {
            return;
        }
        self.surface_format = Some(format);
        self.note_painter = None;
        self.bar_painter = None;
        self.hud_window = None;
        if self.overlay.is_some() {
            self.overlay = None;
            self.set_overlay_mode(self.overlay_mode);
        }
        if let Some(shown) = &self.shown {
            if let Some(f) = &mut self.front
                && f.window.is_some()
            {
                f.window = Some(ui::Window::new(&self.gpu, shown));
            }
            if self.meter.is_some() {
                self.meter = Some(ui::Window::new(&self.gpu, shown));
            }
        }
    }

    /// [`App::draw_frame`] of `m`: the session's state, or the paced frames' copy of it while
    /// the session is the next tick's.
    fn draw_frame_of(
        &mut self,
        m: &Scene<'_>,
        draws: &[melee_sim::hsd::display::Draw],
        start: Instant,
        blend: Option<Blend<'_>>,
        timed: bool,
    ) -> Option<(latency::FrameTimes, present::Presented)> {
        let entered = Instant::now();
        self.sync_surface_format();
        self.follow_scale();
        let reflex_frame = if timed && !self.unshown && !self.panel_pauses() {
            let fid = self
                .reflex_frame_id
                .take()
                .or_else(|| self.shown.as_mut().map(present::Shown::reflex_begin_frame));
            if let (Some(shown), Some(id)) = (&self.shown, fid) {
                shown.reflex_marker(id, reflex::Marker::RenderSubmitStart);
            }
            fid
        } else {
            None
        };
        let ext_cosmetics = self.ext.cosmetics();
        self.frames.hsd.lagless_fod = ext_cosmetics.lagless_fod;
        self.frames.hsd.freeze_fd_background = ext_cosmetics.freeze_fd_background;
        self.frames.hsd.center_align_2p_hud = ext_cosmetics.center_align_2p_hud;
        self.frames.hsd.flash_red_lcancel_ports = ext_cosmetics.flash_red_lcancel_ports;
        let last = self.frames.hsd.perf_host.take();
        self.frames.hsd.perf_host = Some(self.host_times.host(last));
        let gpu = self.renderer.get_or_insert_with(|| {
            gpu_for(
                pipelines::renderer(&self.gpu, self.scale, self.msaa, self.aspect),
                self.one_thread,
                self.fast,
            )
        });
        let before = self
            .capture_next
            .is_some()
            .then(|| capture::Regs::of(&gpu.state));
        // A capture keeps the frame's stream whole; otherwise the fast renderer runs it as
        // it's built (`Gpu::draw`).
        let (images, fifo) = if before.is_some() {
            let fifo = self.frames.frame_blended(m.game, m.data, draws, blend);
            (gpu.run(&self.frames.space, m.data, &fifo, None), fifo)
        } else {
            let images = gpu.draw(&mut self.frames, m.game, m.data, draws, blend);
            (images, Vec::new())
        };
        let after = before.as_ref().map(|_| capture::Regs::of(&gpu.state));
        if let (Some(before), Some(after), Some(tex)) = (
            before,
            after,
            images.last().and_then(|f| f.texture.as_ref()),
        ) && let Some(dir) = self.capture_next.take()
        {
            self.save_capture(&dir, tex, m, draws, blend, before, after, &fifo);
        }
        if !fifo.is_empty() {
            self.frames.give_back_fifo(fifo);
        }
        let rendered = start.elapsed();
        let built = Instant::now();
        let panel_open = self.panel_open();
        let panel_pauses = self.panel_pauses();
        let live_panel = panel_open && !panel_pauses && !self.unshown;
        let target_ms = self.target_frame_ms();
        let overlay_mode = self.overlay_mode;
        let need_overlay = self.overlay.is_some() && overlay_mode.is_open();
        let need_panel_pacing = live_panel
            && self
                .front
                .as_ref()
                .is_some_and(|f| f.panel.tab == front::Tab::Advanced);
        if need_overlay || need_panel_pacing {
            self.live
                .pacing_snapshot_into(target_ms, &mut self.pacing_buf);
        }
        if live_panel {
            self.sync_panel_state(need_panel_pacing);
        }
        let image_count = images.len();
        let Some(frame) = images.into_iter().last() else {
            if let (Some(shown), Some(id)) = (&self.shown, reflex_frame) {
                shown.reflex_marker(id, reflex::Marker::RenderSubmitEnd);
            }
            return None;
        };
        if let Some(t) = &self.gpu.timer {
            for _ in 1..image_count {
                t.discard_oldest_render();
            }
        }
        if let Some(v) = self.viewer.as_mut() {
            v.hud_names = viewer::HudNameSnapshot::capture(m.game, draws, &v.player_names);
        }
        if self.unshown || panel_pauses {
            // Kept to draw the panel over, or drawn only for what later frames show of it.
            // Discard its render timing slot so the next presented frame doesn't inherit it.
            if let Some(t) = &self.gpu.timer {
                t.discard_render();
            }
            if let (Some(shown), Some(id)) = (&self.shown, reflex_frame) {
                shown.reflex_marker(id, reflex::Marker::RenderSubmitEnd);
            }
            self.last_image = Some(frame);
            return None;
        }
        let overlay_text = if need_overlay {
            let present_str = self
                .shown
                .as_ref()
                .map_or_else(String::new, |s| format!("{:?}", s.present_mode()));
            let text = match overlay_mode {
                latency::OverlayMode::Compact => self.live.compact_text(
                    self.delay.frames(),
                    self.sim_delay_frames,
                    &self.pacing_buf,
                ),
                latency::OverlayMode::Full | latency::OverlayMode::Off => self.live.text(
                    &present_str,
                    self.delay.frames(),
                    self.sim_delay_frames,
                    &display_text(self.grid, self.monitor_hz, &self.vrr),
                ),
            };
            Some(text)
        } else {
            None
        };
        let Some(shown) = self.shown.as_mut() else {
            if let Some(t) = &self.gpu.timer {
                t.discard_render();
            }
            return None;
        };
        // The menus' gate note, an F12 capture's note, or a non-blocking modified-disc boot note.
        let note = (m.refused)
            .filter(|(_, at)| at.elapsed() < gates::NOTE)
            .map(|(g, _)| gates::note_text(g))
            .or_else(|| {
                self.capture_note
                    .as_ref()
                    .filter(|(_, at)| at.elapsed() < gates::NOTE)
                    .map(|(t, _)| t.clone())
            })
            .or_else(|| {
                self.boot_note
                    .as_ref()
                    .filter(|(_, at)| at.elapsed() < Duration::from_secs(6))
                    .map(|(t, _)| t.clone())
            });
        // The line under Melee's Options list: Z there opens the settings ([`hooks`]).
        let options = !panel_open
            && note.is_none()
            && self.front.is_some()
            && self.replay.is_none()
            && m.console
            && hooks::place(m.game) == hooks::Place::Options;
        if (note.is_some() || options) && self.note_painter.is_none() {
            let mut p = ui::Painter::new(&self.gpu, shown.format());
            p.clear = false;
            self.note_painter = Some(p);
        }
        let (gpu, overlay, note_painter, pacing_buf) = (
            &self.gpu,
            &mut self.overlay,
            &mut self.note_painter,
            &self.pacing_buf,
        );
        let probe = self.probe.as_mut().map(|p| {
            p.frame(self.ticks);
            (p, shown.format())
        });
        let aspect = self.aspect;
        let meta = flicker::Meta {
            tick: self.ticks,
            t: blend.map(|b| b.t),
            draws: draws.len(),
        };
        let scan = self.scan.as_mut().map(|s| (s, meta));
        // The replay viewer's bar (hidden while the settings panel is open or with
        // `--hide-seekbar`) and in-game player name plates (presentation-only, fading out while
        // the seek bar is visible).
        let bar_now = Instant::now();
        let bar = (self.viewer.as_ref())
            .filter(|v| !panel_open && v.bar_shows(bar_now) && !self.args.hide_seekbar)
            .map(|v| v.bar_text(self.ticks));
        let (name_plates, name_alpha, name_fade_repaint) = if let Some(v) = self.viewer.as_mut() {
            if self.show_player_names && !panel_open {
                let plates = v
                    .hud_names
                    .as_ref()
                    .map(|snap| snap.project(aspect))
                    .unwrap_or_default();
                if plates.is_empty() {
                    v.name_fade.reset();
                    (plates, 0.0, None)
                } else {
                    let (alpha, delay) = v.name_fade.advance(bar.is_none(), bar_now);
                    (plates, alpha, delay)
                }
            } else {
                v.name_fade.reset();
                (Vec::new(), 0.0, None)
            }
        } else {
            (Vec::new(), 0.0, None)
        };
        let draw_names = !name_plates.is_empty() && name_alpha > 1e-4;
        if (bar.is_some() || draw_names) && self.bar_painter.is_none() {
            let mut p = ui::Painter::new(&self.gpu, shown.format());
            p.clear = false;
            self.bar_painter = Some(p);
        }
        let bar_painter = &mut self.bar_painter;
        let bar_input = &mut self.bar_input;
        let viewer_scrub = self.viewer.as_mut().map(|v| &mut v.scrub);
        let wants_hud = self.ext.wants_hud();
        if wants_hud && self.hud_window.is_none() {
            self.hud_window = Some(ui::Window::new(&self.gpu, shown));
        }
        let hud_window = &mut self.hud_window;
        let ext = &mut *self.ext;
        let front = &mut self.front;
        let restoring = &self.restoring;
        let mut panel_out = if live_panel
            && let Some(f) = front.as_mut()
            && let Some(w) = &mut f.window
        {
            let (action, out) = w.prepare_with_ext(shown, &mut f.panel, ext);
            if let Some(d) = f.panel.controllers.needs_baseline()
                && d != melee_input::DeviceId::Keyboard
                && let Some(inputs) = self.inputs.as_mut()
            {
                let held = inputs.active_with_config(&d, &f.panel.settings.controllers);
                f.panel.controllers.offer(held);
            }
            if w.take_cancel()
                && let Some(r) = restoring
            {
                r.wait.cancel();
            }
            if let Some(action) = action {
                self.pending_panel_actions.push_back(action);
            }
            Some(out)
        } else {
            None
        };
        let mut drawn_bar = None;
        let mut emitted_bar_control = None;
        let mut bar_repaint_after = name_fade_repaint;
        let mut hud_open_req = (false, None);
        let ext_cosmetics = ext.cosmetics();
        let friendly = if wants_hud {
            ext_cosmetics
                .friendly_indicator_port
                .map(|port| {
                    melee_render::cosmetic::friendly_indicators(
                        m.game,
                        m.data,
                        &self.frames.hsd.pass_cameras,
                        port,
                        self.frames.hsd.widescreen,
                    )
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let (mut hud_out, hud_wants_kb) = if wants_hud && let Some(hw) = hud_window.as_mut() {
            let hud_menu_place = if m.console {
                hooks::menu_place(m.game)
            } else {
                ext::MenuPlace::Elsewhere
            };
            let hud_hovered = (hud_menu_place != ext::MenuPlace::Elsewhere)
                .then_some(m.game.menu.flow.hovered_selection);
            let mut hud = ext::HudContext::new(
                Some(m.game),
                hud_menu_place,
                hud_hovered,
                panel_open,
                aspect.shown,
                self.ticks,
                &friendly,
            );
            let (out, wants_kb, _wants_ptr) = hw.prepare_hud(shown, |ctx| {
                ext.paint_hud(ctx, &mut hud);
            });
            hud_open_req = hud.take_open_request();
            (Some(out), wants_kb)
        } else {
            (None, false)
        };
        self.hud_wants_keyboard = hud_wants_kb;
        let has_over = (overlay.is_some() && overlay_text.is_some())
            || (bar_painter.is_some() && (bar.is_some() || draw_names))
            || (note_painter.is_some() && (note.is_some() || options))
            || hud_out.is_some()
            || panel_out.is_some()
            || probe.is_some();
        let gpu_done = timed.then(|| {
            self.gpu_done
                .get_or_insert_with(|| present::GpuDone::new(&gpu.device, &gpu.queue))
        });
        let presented = if has_over {
            let scale = shown.window.scale_factor() as f32;
            shown.present(gpu, &frame, scan, gpu_done, reflex_frame, |view, w, h| {
                let mut sub = None;
                if let (Some(p), Some(text)) = (overlay, &overlay_text) {
                    sub =
                        latency::overlay(p, gpu, overlay_mode, pacing_buf, text, view, w, h, scale);
                }
                if let (Some(p), Some(scrub)) = (bar_painter, viewer_scrub)
                    && (bar.is_some() || draw_names)
                {
                    let out = viewer::overlay(
                        p,
                        gpu,
                        bar.as_ref(),
                        &name_plates,
                        name_alpha,
                        bar_input,
                        scrub,
                        bar_now,
                        view,
                        w,
                        h,
                        scale,
                    );
                    drawn_bar = out.bar_rect;
                    if let Some(c) = out.control {
                        emitted_bar_control = Some(c);
                    }
                    bar_repaint_after = match (bar_repaint_after, out.repaint_after) {
                        (Some(a), Some(b)) => Some(a.min(b)),
                        (a, b) => a.or(b),
                    };
                    if out.submission.is_some() {
                        sub = out.submission;
                    }
                }
                match (note_painter, note) {
                    (Some(p), Some(text)) => {
                        if let Some(s) = front::note(p, gpu, &text, view, w, h, scale) {
                            sub = Some(s);
                        }
                    }
                    (Some(p), None) if options => {
                        if let Some(s) = front::options_line(p, gpu, aspect, view, w, h, scale) {
                            sub = Some(s);
                        }
                    }
                    _ => {}
                }
                if let (Some(out), Some(hw)) = (hud_out.take(), hud_window.as_mut())
                    && let Some(s) = hw.paint_over(gpu, out, view, w, h)
                {
                    sub = Some(s);
                }
                if let (Some(out), Some(f)) = (panel_out.take(), front.as_mut())
                    && let Some(pw) = &mut f.window
                    && let Some(s) = pw.paint_over(gpu, out, view, w, h)
                {
                    sub = Some(s);
                }
                // Last, over everything.
                if let Some((p, format)) = probe {
                    sub = Some(p.draw(&gpu.device, &gpu.queue, view, format, w, h));
                }
                sub
            })
        } else {
            shown.present_frame(gpu, &frame, scan, gpu_done, reflex_frame)
        };
        if let (Some(out), Some(hw)) = (hud_out, self.hud_window.as_mut()) {
            hw.defer_deltas(out.textures_delta);
        }
        if hud_open_req.0 {
            self.ext_open_panel = true;
            if let Some(tab) = hud_open_req.1 {
                self.ext_open_tab = Some(tab);
            }
        }
        if let (Some(out), Some(f)) = (panel_out, self.front.as_mut())
            && let Some(pw) = &mut f.window
        {
            pw.defer_deltas(out.textures_delta);
        }
        if bar.is_none() || drawn_bar.is_some() {
            self.cursor.set_bar_rect(drawn_bar);
            if let Some(v) = &mut self.viewer {
                v.set_bar_hovered(self.cursor.bar_hovered(), bar_now);
            }
        }
        self.bar_repaint_at = bar_repaint_after.and_then(|d| bar_now.checked_add(d));
        self.bar_zero_repaints = 0;
        if let Some(c) = emitted_bar_control {
            self.pending_viewer_controls.push_back(c);
        }
        if self.last_image.is_none()
            && !FIRST_FRAME.swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            progress::mark("the first frame shown");
        }
        // Kept to draw the settings panel over.
        self.last_image = Some(frame);
        if let Some(s) = &mut self.scan
            && let Some(dir) = s.collect(gpu, self.effective_mode.key()).pop()
        {
            self.capture_next = Some(dir.join("after"));
        }
        let Some(presented) = presented else {
            if let Some(t) = &self.gpu.timer {
                t.discard_render();
            }
            return None;
        };
        if let Some(p) = &mut self.probe {
            p.presented(presented.presented, presented.number);
        }
        self.host_times.frame(
            built - entered,
            presented.presented.saturating_duration_since(start),
            presented.presented,
        );
        self.live.frame_with_target_numbered(
            presented.presented,
            target_ms,
            false,
            Some(presented.number),
        );
        self.measure(
            presented.presented,
            latency::CpuTimes {
                build: built - entered,
                acquire: presented.acquire,
                present: presented.presented - presented.acquired,
            },
        );
        if live_panel {
            self.panel_settings_dirty = true;
        }
        Some((
            latency::FrameTimes {
                rendered,
                acquire: presented.acquire,
                presented: presented.presented.saturating_duration_since(start),
                ..Default::default()
            },
            presented,
        ))
    }

    /// Follows the session into and out of a live match of the Slippi ruleset, after a tick:
    /// the match draws with a frame builder and renderer of its own, made fresh, the menus' set
    /// aside meanwhile and taken back at the handback, made again or resized for what the
    /// settings changed meanwhile ([`handoff`]). The paced frames start again from the tick, as
    /// after a load, and the session's game takes the frames' cosmetic toggles.
    fn follow_live(&mut self) {
        let Some(session) = &mut self.session else {
            return;
        };
        let shape = handoff::Shape {
            scale: self.scale,
            efb_width: self.efb_width,
            msaa: self.msaa,
            fast: self.fast,
        };
        let Some(changed) = follow_live(
            &mut self.handoff,
            session,
            &mut self.frames,
            &mut self.renderer,
            shape,
            &self.gpu,
            self.aspect,
            self.one_thread,
            false,
            &self.args,
        ) else {
            return;
        };
        if changed.specialized.is_some() {
            self.specialized = changed.specialized;
        }
        if changed.needs_renew {
            // Switching between the menus' session and a live match changes the backing memory
            // space, so never carry retained EFB copies across the session boundary.
            self.renew_fresh(self.scale, self.msaa, self.aspect, self.fast, false);
        }
        self.paced.clear();
        if let Some(p) = self.pending.take() {
            self.queue_row(None, p);
        }
    }

    /// Camera Mode's snapshot (`snap_write::give_frame`): its pixels are what a console's
    /// renderer leaves in the buffer, so they're drawn as the console draws, whatever the
    /// player shows: while a Camera Mode match runs, each tick's frame is drawn again by a
    /// renderer of its own at the console's 640 by 480 (scale 1, no MSAA, unwidened, as the
    /// frames checks draw), never presented; a frame that copies the snapshot
    /// (`Draw::SnapCopy`) while the game waits for one has that copy read back to memory and
    /// handed to the game. Nothing of the player's settings reaches the snapshot.
    fn give_snapshot(&mut self, draws: &[melee_sim::hsd::display::Draw]) {
        if let Some(s) = &self.session {
            self.snap.gives = true;
            if let Some(pixels) = give_snapshot(&mut self.console_view, &self.gpu, s, draws) {
                self.snap.frame = Some(pixels);
            }
        }
    }

    /// A frame presented `at` with its CPU times, and the GPU times read back since the last:
    /// for the overlay and the perf report.
    fn measure(&mut self, at: Instant, cpu: latency::CpuTimes) {
        self.live.cpu(at, cpu);
        self.gpu_times_buf.clear();
        self.gpu.gpu_times_into(&mut self.gpu_times_buf);
        for &f in &self.gpu_times_buf {
            self.live.gpu(at, f);
        }
        if let Some(p) = &mut self.perf {
            p.ticks(self.ticks);
            p.frame(at, cpu);
            for &f in &self.gpu_times_buf {
                p.gpu(f);
            }
        }
    }

    /// The run's settings, for the perf report.
    fn perf_config(&self) -> String {
        let window = self.shown.as_ref().map_or("no window".to_owned(), |s| {
            let size = s.window.inner_size();
            format!(
                "{}x{}{}, {:?}",
                size.width,
                size.height,
                if s.fullscreen() { " fullscreen" } else { "" },
                s.present_mode()
            )
        });
        let what = match &self.args.replay {
            Some(r) => format!("replay {}", r.display()),
            None => {
                let names: Vec<&str> = self
                    .args
                    .players
                    .iter()
                    .filter_map(|&(c, _)| roster::character_by_kind(c).map(|c| c.keys[0]))
                    .collect();
                let stage = roster::stage_by_kind(self.args.stage).map_or("?", |s| s.keys[0]);
                format!(
                    "{} on {stage}, seed {}",
                    names.join(" vs "),
                    self.args
                        .seed
                        .map_or("from the clock".to_owned(), |s| s.to_string())
                )
            }
        };
        format!(
            "{what}; {} ticks; window {window}; internal {}x (EFB {}x{}), MSAA {}; high refresh {}, display {:.2} Hz; {}",
            self.ticks,
            self.scale,
            self.efb_width,
            528 * self.scale,
            self.msaa,
            self.mode.key(),
            self.monitor_hz.map_or(60.0, |m| f64::from(m) / 1000.0),
            present::describe(&self.gpu.adapter)
        )
    }

    /// Whether the GPU device has been lost (either observed by the event loop or flagged on the
    /// wgpu watch callback), used to avoid pruning healthy shader keys on device-lost teardown.
    fn gpu_is_lost(&self) -> bool {
        self.gpu_lost || self.gpu.lost.lost()
    }

    /// Saves the renderer's pipeline lists and lets it go, with the match.
    fn drop_renderer(&mut self) {
        if let Some(g) = self.renderer.take() {
            let raw = g.into_renderer();
            self.specialized = pipelines::save_lists_with_prune(&raw, !self.gpu_is_lost());
            let _teardown = self
                .gpu_is_lost()
                .then(|| melee_gpu::lost::guard(melee_gpu::lost::Op::GpuDrop));
            drop(raw);
        }
    }

    /// Saves the pipelines of the menus' renderer set aside while a live match draws, if one
    /// is, and lets it go (its threads joined, `melee_gpu::Threaded`'s drop).
    fn drop_handoff(&mut self) {
        let gpu_lost = self.gpu_lost;
        let lost = self.gpu.lost.clone();
        save_menus(std::mem::take(&mut self.handoff), || {
            gpu_lost || lost.lost()
        });
    }

    /// The window's new size: the surface follows it at once, and the internal resolution at
    /// the next frame.
    fn resized(&mut self, w: u32, h: u32) {
        if let Some(s) = &mut self.shown {
            s.resize(&self.gpu, w, h);
        }
        if w > 0 && h > 0 {
            self.window_size = (w, h);
        }
    }

    /// Sets the F3 latency/pacing overlay mode (`Off`, `Compact`, or `Full`).
    fn set_overlay_mode(&mut self, mode: latency::OverlayMode) {
        self.overlay_mode = mode;
        if mode.is_open() {
            if self.overlay.is_none()
                && let Some(s) = &self.shown
            {
                let mut p = ui::Painter::new_ascii(&self.gpu, s.format());
                p.clear = false;
                self.overlay = Some(p);
            }
        } else {
            self.overlay = None;
        }
    }

    /// Cycles the F3 overlay: Off -> Compact -> Full -> Off.
    fn toggle_overlay(&mut self) {
        self.set_overlay_mode(self.overlay_mode.next());
    }

    fn toggle_fullscreen(&mut self) {
        if let Some(s) = &mut self.shown {
            s.set_fullscreen(!s.fullscreen());
            if let Some(f) = &mut self.front {
                f.panel.settings.fullscreen = s.fullscreen();
                f.panel.settings.keep();
                s.window.request_redraw();
            }
        }
    }

    /// Shows frames at `aspect` from the next frame on.
    fn set_aspect(&mut self, aspect: present::Aspect) {
        self.aspect = aspect;
        self.frames.hsd.widescreen = aspect.widescreen();
        if let Some(s) = &mut self.session {
            s.set_aspect(aspect);
        }
        present::set_aspect(aspect.shown);
    }

    /// Powers the console on in the background (its disc files read, the boot run), the
    /// window black meanwhile, as a console's is, with a meter when that's slow.
    fn power_on(&mut self) {
        self.stalled = false;
        let args = power_on_args(
            &self.args,
            self.front.as_ref().map(|f| &f.panel.settings),
            self.front
                .as_ref()
                .is_some_and(|f| f.panel.disc_speed_edited),
            self.drives_rollback(),
        );
        let ruleset = args.ruleset;
        // The session's recording is known once the power-on made it.
        self.session_rec = None;
        self.boot_started = Instant::now();
        self.booting = Some(BootJob::from_handle(boot(args, None)));
        if self.shown.is_some() {
            self.make_next_renderer(ruleset);
        } else {
            self.pending_next_renderer = Some(ruleset);
        }
    }

    /// Creates all device-owned startup renderers and diagnostics once `Shown` has finalized
    /// `self.gpu` (after any automatic Windows Vulkan -> DX12 surface fallback), guaranteeing zero
    /// cross-device resources exist across a backend switch.
    fn init_device_state(&mut self) {
        if self.args.flicker_scan && self.scan.is_none() {
            self.scan = Some(flicker::Scan::new(&self.gpu));
        }
        if let Some(ruleset) = self.pending_next_renderer.take() {
            self.make_next_renderer(ruleset);
        }
        // The pipelines the last runs needed, made before the first tick. A replay or a match from
        // the command line has no menus to make the saved specialized pipelines during, so it waits
        // for them before its first frame, a few seconds at most (a cold driver cache can take a
        // minute), and with none saved draws its first frames ahead for theirs ([`ahead`]); the
        // rest are made while the match draws. The window shows the meter meanwhile, the match held
        // until the wait is done ([`App::first`]). On GL nothing is drawn ahead or waited for: no
        // pipeline may be made beside the drawing thread there (`melee_gpu::needs::serial`), and
        // each is made at its draw on that thread.
        if self.session.is_some() && melee_gpu::needs::serial(&self.gpu.device) {
            let r = pipelines::renderer(&self.gpu, self.scale, self.msaa, self.aspect);
            self.renderer = Some(gpu_for(r, self.one_thread, self.fast));
        } else if let Some(session) = self.session.take() {
            let r = pipelines::bare(&self.gpu, self.scale, self.msaa, self.aspect);
            let mut other = self.gpu.renderer(1, self.msaa, self.aspect);
            // Auxiliary draw-ahead frames are never presented; keep them out of the foreground
            // GpuTimer FIFO.
            other.set_timer(None);
            let how = (self.one_thread, self.fast);
            // A match's first frames (a replay's, or a match's from the command line), never a
            // console's: a second power-on would record a session of its own. For windowed `-i
            // comm.json`, point `ahead` at the replay the comm file loaded rather than warming the
            // default match.
            let mut ahead_args = self.args.clone();
            if ahead_args.replay.is_none()
                && let Some(p) = &session.cli
            {
                ahead_args.replay = Some(std::path::PathBuf::from(&p.comm.current.path));
            }
            // Skip draw-ahead seeding on growing live-mirror comm replays (matching the viewer's
            // keyframe worker guard) so the foreground's first live refresh keeps
            // `Arc::strong_count` at 1 instead of deep-cloning the replay's frame map via
            // `Arc::make_mut`.
            let growing_live = session
                .cli
                .as_ref()
                .is_some_and(|p| session.replay.as_ref().is_some_and(|r| p.can_grow(r)));
            let n = if session.is_match() && !growing_live {
                ahead::ticks()
            } else {
                0
            };
            let seeded = (n > 0).then(|| session.clone_match_muted()).flatten();
            let ahead = ahead::start(
                r,
                other,
                &ahead_args,
                seeded,
                how,
                (n, ahead::LOOKAHEAD, true),
            );
            self.first = Some(First { ahead, session });
        }
    }

    /// Joins any retired cancelled boot jobs whose threads have finished.
    fn reap_retired_boots(&mut self) {
        let mut i = 0;
        while i < self.retired_boots.len() {
            if self.retired_boots[i].is_finished() {
                let job = self.retired_boots.swap_remove(i);
                let _ = job.join();
            } else {
                i += 1;
            }
        }
    }

    /// Signals cancellation and joins the active boot thread plus any retired cancelled boots.
    fn join_all_boots(&mut self) {
        self.pending_replay_boot = None;
        if let Some(job) = self.booting.take() {
            job.cancel();
            let _ = job.join();
        }
        for job in &self.retired_boots {
            job.cancel();
        }
        for job in self.retired_boots.drain(..) {
            let _ = job.join();
        }
    }

    /// Synchronizes the background draw-ahead thread with the replay's real playback tick and
    /// pause state so pausing, seeking, or speed changes never drift on wall-clock time.
    fn sync_ahead_playback(&self) {
        if let Some(ahead) = &self.ahead {
            let paused = self.panel_pauses()
                || self.viewer.as_ref().is_some_and(|v| !v.plays())
                || self.ended();
            ahead.set_playback(self.ticks.min(u64::from(u32::MAX)) as u32, paused);
        }
    }

    /// The renderer for the console powering on under `ruleset`, made now: on a first run its
    /// own pipelines take seconds to make, and the boot takes a few. Its lists, but for
    /// `ruleset`'s first frames', wait for the console.
    fn make_next_renderer(&mut self, ruleset: Ruleset) {
        let step = Instant::now();
        let made = (self.scale, self.msaa, self.aspect);
        let (r, held) = pipelines::booting(&self.gpu, made.0, made.1, made.2, ruleset);
        self.next_renderer = Some((r, made, held));
        progress::took("the renderer made", step);
    }

    /// Takes up the console the power-on made.
    fn powered_on(&mut self, session: Session) {
        // A replay's match isn't recorded: the recording stays Melee's, set aside.
        if let Some(p) = &session.console {
            self.session_rec = p.rec_path.clone();
        }
        self.frames = new_frames();
        self.frames.space.load_dol(&session.dol);
        // Slippi's cosmetic codes, to the new frame builder.
        cosmetic_frames(&mut self.frames, &self.args);
        self.drop_handoff();
        self.still = None;
        self.meter = None;
        self.boot_note = boot_notice(
            session.modified_disc,
            session.replay_code_warning.as_deref(),
        )
        .map(|text| (text, Instant::now()));
        self.session = Some(session);
        self.flush_pending_panel_sync();
        self.reconcile_session_after_load();
        let aspect = self.aspect;
        self.set_aspect(aspect);
        let wanted = (self.scale, self.msaa, aspect);
        // Its lists go on from here (the hold is dropped with the tuple).
        let renderer = match self.next_renderer.take() {
            Some((r, made, _)) if made == wanted => r,
            _ => {
                let step = Instant::now();
                let mut r = self.gpu.renderer(self.scale, self.msaa, aspect);
                if self.fast
                    && let Some(aside) = self.aside.as_ref()
                    && let Some(g) = aside.renderer.as_ref()
                    && let Some(mut donor) = g.renderer()
                {
                    r.share_transforms(&mut donor);
                }
                let r = pipelines::warmed(r);
                progress::took("the renderer made", step);
                r
            }
        };
        self.renderer = Some(gpu_for(renderer, self.one_thread, self.fast));
        // What the controllers did meanwhile doesn't reach the game.
        let pads = self.inputs.read();
        self.viewer = self.session.as_ref().and_then(|s| self.viewer_of(s));
        self.viewer_pads.reset(&pads);
        self.start_script();
        self.ticks = 0;
        self.pending_sample = None;
        self.stats = Stats::default();
        self.start_clock();
        let mode = if self.front.is_some() {
            self.mode
        } else {
            self.args.high_refresh
        };
        self.start_pacing(mode);
        self.sync_cursor(Instant::now());
    }

    /// Powers the console off: the session ends (its recordings saved), its renderer goes.
    fn power_off(&mut self) {
        self.drain_loading();
        self.join_all_boots();
        self.ahead = None;
        self.next_renderer = None;
        self.drop_viewer();
        self.paced.clear();
        self.hold = jit::Hold::default();
        self.session = None;
        self.drop_renderer();
        self.drop_handoff();
        self.console_view = None;
        self.last_image = None;
        self.still = None;
        self.pending_panel_actions.clear();
        self.panel_settings_dirty = false;
        self.panel_was_paused = false;
        self.pending_panel_sync = None;
        self.audio_dirty_during_load = false;
        self.clock_dirty_during_load = false;
        self.motors = [false; 4];
        self.inputs.rumble(self.motors);
        self.sync_cursor(Instant::now());
    }

    /// Opens the settings panel over the game (pausing playback only when `pause_on_settings` is
    /// on, halted, or the replay is already paused/seeking/finished). Never blocks the event loop
    /// on an in-flight async scene load; `about_to_wait` lands the finished load non-blockingly in
    /// the background.
    fn open_panel(&mut self) {
        let Some(f) = &mut self.front else { return };
        f.panel.open = true;
        f.panel.look_at_save_async();
        f.panel.look_at_devices();
        f.panel.recordings.refresh();
        let s = f.panel.settings.clone();
        self.last_live_audio = Some((
            s.volume,
            s.music,
            s.early_sfx,
            s.audio_device,
            s.audio_asio_device,
            s.audio_mode,
        ));
        // Every key goes up and rumble stops: none stays held into the game.
        self.inputs.release_keyboard();
        self.inputs.rumble([false; 4]);
        self.pending_sample = None;
        self.pending_panel_actions.clear();
        self.panel_settings_dirty = false;
        // End any active replay rewind or seek-bar drag: release events won't reach the viewer.
        self.cancel_rewind();
        if let Some(v) = &mut self.viewer {
            v.cancel_scrub();
            v.set_bar_hovered(false, Instant::now());
        }
        self.bar_input.clear();
        self.bar_repaint_at = None;
        self.bar_zero_repaints = 0;
        self.pending_viewer_controls.clear();
        // What the controllers hold as it opens (the Z that opened it) does nothing in it, and
        // any delayed inputs already queued for Melee are replaced with connected-port neutral.
        let pads = self.inputs.read();
        self.panel_port_err = pads.map(|p| p.err);
        self.delay.neutralize(self.neutral_pads());
        self.pad_nav.reset(&pads);
        let now = Instant::now();
        self.last_panel_poll = now;
        self.last_controllers_look = now - pad_nav::POLL;
        self.panel_was_paused = self.panel_pauses();
        if self.panel_was_paused {
            self.live.reset_pacing_gap();
        }
        self.sync_ahead_playback();
        if let Some(s) = &self.shown {
            s.window.request_redraw();
        }
        self.sync_cursor(Instant::now());
    }

    /// Persists open Settings edits without resuming or issuing GPU work (used on Quit / Close).
    fn save_open_panel_settings(&mut self) {
        if let Some(f) = &mut self.front
            && f.panel.open
        {
            f.panel.settings.keep();
        }
    }

    /// Closes the panel: its settings kept and applied, resuming Melee's clock if paused.
    fn close_panel(&mut self) {
        let Some(f) = &mut self.front else { return };
        f.panel.open = false;
        f.panel.confirm = None;
        f.panel.message = None;
        f.panel.controllers.stop();
        if let Some(w) = &mut f.window {
            w.clear_pad_keys();
        }
        if let Some(warn) = f.panel.settings.keep() {
            f.panel.message = Some(warn);
            f.panel.message_ok = false;
        }
        let s = f.panel.settings.clone();
        self.pending_panel_actions.clear();
        self.panel_settings_dirty = false;
        let prev_ports = self.inputs.config().ports.clone();
        let was_paused = std::mem::take(&mut self.panel_was_paused);
        if was_paused {
            self.apply(&s);
        } else {
            // Unpaused Settings already live-applied display/audio/latency/pacing changes; poll
            // any ready renderer rebuild without stalling live gameplay, and sync controller and
            // recording settings without resetting clocks or queues needlessly.
            self.apply_live_panel_settings();
            self.follow_kind(false);
            self.inputs.set_config(s.controllers.clone());
            self.args.record = s.record && !self.drives_rollback();
            self.args.replays = Some(s.replays.clone()).filter(|d| !d.is_empty());
            self.args.compress_replays = s.compress_replays;
            let replays = self.args.record.then(|| self.args.replays.clone());
            if let Some(p) = self.session.as_mut().and_then(|s| s.console.as_mut()) {
                p.replays = replays;
                p.compress_replays = s.compress_replays;
            }
        }
        let deferred_replays = (self.session.is_none()
            && self.replay.is_none()
            && (self.loading.is_some() || self.booting.is_some()))
        .then(|| {
            (
                (s.record && !self.drives_rollback()).then(|| self.args.replays.clone()),
                s.compress_replays,
            )
        });
        let redraw_paused = self.redraw && self.viewer.as_ref().is_some_and(|v| !v.plays());
        // The next tick draws as the settings are.
        self.redraw = false;
        // A controller that worked the panel hands the game nothing it still holds (read on
        // the ports the settings just applied give it). If controller port assignments changed
        // while the panel was open, suppress held inputs on all ports until neutral so a
        // controller moved between ports cannot leak held menu input into Melee.
        let mut drove = self.pad_nav.drove;
        if s.controllers.ports != prev_ports {
            drove = [true; 4];
        }
        let pads = self.inputs.read();
        if let Some(p) = self.session.as_mut().and_then(|s| s.console.as_mut()) {
            p.hooks.after_panel(&pads, drove);
            self.pending_panel_sync = None;
        } else if self.replay.is_none() && (self.loading.is_some() || self.booting.is_some()) {
            let sync = self
                .pending_panel_sync
                .get_or_insert_with(|| PendingPanelSync {
                    replays: None,
                    after_panel: Vec::new(),
                });
            if let Some(replays) = deferred_replays {
                sync.replays = Some(replays);
            }
            sync.after_panel.push((pads, drove));
        }
        self.viewer_pads.reset(&pads);
        self.inputs
            .rumble(host_rumble(self.motors, false, self.is_replay_session()));
        let viewer_plays = self.viewer.as_ref().map(viewer::Viewer::plays);
        if should_resume_clock_after_panel(was_paused, viewer_plays) {
            self.live.reset_pacing_gap();
            self.start_clock();
            self.start_pacing(self.pacing_mode());
        }
        if self.viewer.as_ref().is_some_and(|v| !v.plays()) {
            // Apply any pending MSAA/Renderer/Display redraw before showing the paused frame.
            if redraw_paused {
                self.draw_still();
            }
            // A paused replay shows its frame again, with the bar.
            self.show_still();
        }
        if self.hold.holds(Instant::now()) {
            // Through a scene's load the frame held shows again, not the panel over it.
            self.show_again();
        }
        self.sync_ahead_playback();
        self.sync_cursor(Instant::now());
    }

    /// A controller asked for the settings ([`hooks`]) in Melee from power-on.
    fn panel_asked(&self) -> bool {
        self.front.as_ref().is_some_and(|f| !f.panel.open)
            && self.replay.is_none()
            && (self.session.as_ref())
                .and_then(|s| s.console.as_ref())
                .is_some_and(|p| p.hooks.asked)
    }

    /// The controllers read while the panel shows: their moves to it, and what it then does.
    fn poll_pads(&mut self, event_loop: &ActiveEventLoop) {
        // While Rebind… waits for an input, a controller's press is its binding, not a move.
        let capturing =
            (self.front.as_ref()).is_some_and(|f| f.panel.controllers.capturing().is_some());
        // While the live PhobGCC workspace is visible, let the control stick drive the stick
        // tester without moving menu focus (D-pad, face buttons, and mouse still navigate).
        let ignore_stick = self.front.as_ref().is_some_and(|f| {
            f.panel.tab == front::Tab::Controllers && f.panel.controllers.phob_stick_live()
        });
        let inputs = &mut self.inputs;
        let port_err = &mut self.panel_port_err;
        let navs = self.pad_nav.poll(
            capturing,
            ignore_stick,
            || {
                let pads = inputs.read();
                *port_err = pads.map(|p| p.err);
                pads
            },
            Instant::now(),
        );
        let (Some(f), Some(shown)) = (&mut self.front, &self.shown) else {
            return;
        };
        let halted = f.panel.halted;
        let Some(w) = &mut f.window else { return };
        if let Some(a) = w.pad(shown, &navs, halted) {
            self.act(a, event_loop);
        }
    }

    /// Mirrors Settings' controller handoff when [`ext::Extension::hud_takes_pad`] turns on or
    /// off: preserves real port connection status in `panel_port_err`, neutralizes queued delayed
    /// inputs and resets `hud_pad_nav` on entry, and masks held buttons/stick until release on
    /// exit so closing an overlay HUD menu never leaks `B`/`Start` into Melee.
    fn sync_hud_pad_handoff(&mut self) {
        let wants = !self.panel_open() && self.ext.wants_hud() && self.ext.hud_takes_pad();
        if wants == self.hud_had_pad {
            return;
        }
        let pads = self.inputs.read();
        if wants {
            self.panel_port_err = pads.map(|p| p.err);
            self.delay.neutralize(self.neutral_pads());
            self.hud_pad_nav.reset(&pads);
            self.pending_sample = None;
        } else {
            let drove = self.hud_pad_nav.drove;
            if let Some(hw) = &mut self.hud_window {
                hw.clear_pad_keys();
            }
            if let Some(p) = self.session.as_mut().and_then(|s| s.console.as_mut()) {
                p.hooks.after_panel(&pads, drove);
            } else if self.replay.is_none() && (self.loading.is_some() || self.booting.is_some()) {
                let sync = self
                    .pending_panel_sync
                    .get_or_insert_with(|| PendingPanelSync {
                        replays: None,
                        after_panel: Vec::new(),
                    });
                sync.after_panel.push((pads, drove));
            }
        }
        self.hud_had_pad = wants;
    }

    /// Routes controller navigation into the interactive HUD window while
    /// [`ext::Extension::hud_takes_pad`] owns focus.
    fn poll_hud_pads(&mut self) {
        let Some(inputs) = self.inputs.as_mut() else {
            return;
        };
        let mut latest_err = None;
        let navs = self.hud_pad_nav.poll(
            false,
            false,
            || {
                let p = inputs.read();
                latest_err = Some(p.map(|pad| pad.err));
                p
            },
            Instant::now(),
        );
        if let Some(err) = latest_err {
            self.panel_port_err = err;
        }
        if let (Some(hw), Some(shown)) = (&mut self.hud_window, &self.shown) {
            hw.pad_hud(shown, &navs);
        }
    }

    /// The settings to the frames, the latency and the recordings: everything, as the panel
    /// closes (the display settings again, applied as they changed while it showed).
    fn apply(&mut self, s: &front::Settings) {
        self.inputs.set_config(s.controllers.clone());
        self.apply_display(display::Display::of(s, present::opengl()), true);
        self.delay = melee_input::Delay::new(s.added_delay);
        self.sim_delay_frames = crt_feel::snap_sim_delay(s.sim_delay);
        self.sim_delay = Duration::from_secs_f64(f64::from(self.sim_delay_frames) / TICK_RATE);
        self.pending_sample = None;
        self.timing = s.tick_timing;
        self.margin = Duration::from_secs_f64(f64::from(s.jit_margin) / 1000.0);
        self.reflex = s.reflex;
        present::set_reflex(s.reflex);
        if let Some(sh) = &mut self.shown {
            sh.set_reflex(s.reflex);
        }
        self.mode = s.high_refresh;
        self.effective_mode = self.session.as_ref().map_or(s.high_refresh, |sess| {
            s.high_refresh.for_scene(sess.run.is_match_scene())
        });
        self.hide_cursor = s.hide_cursor;
        self.click_video_to_pause = s.click_video_to_pause;
        if self.show_player_names != s.show_player_names {
            self.show_player_names = s.show_player_names;
            if let Some(v) = self.viewer.as_mut() {
                v.name_fade.reset();
            }
        }
        self.args.record = s.record && !self.drives_rollback();
        self.args.replays = Some(s.replays.clone()).filter(|d| !d.is_empty());
        self.args.compress_replays = s.compress_replays;
        let replays = self.args.record.then(|| self.args.replays.clone());
        if let Some(p) = self.session.as_mut().and_then(|s| s.console.as_mut()) {
            p.replays = replays;
            p.compress_replays = s.compress_replays;
        }
        // The sound's device and volume, taken at once (the device opened again if need be).
        sound::set_output(s.output());
        sound::set_volume(s.volume);
        sound::set_music(s.music);
        sound::set_early(s.early_sfx);
        if let Some(snd) = self.session.as_mut().and_then(|s| s.sound.as_mut()) {
            snd.configure();
            self.audio_dirty_during_load = false;
        } else if self.loading.is_some()
            || self.booting.is_some()
            || self.pending_replay_boot.is_some()
        {
            self.audio_dirty_during_load = true;
        }
    }

    /// The display settings `new` to the frames, the renderer and the window, as far as they
    /// changed since they were last applied ([`display`]); a change the paused frame shows has
    /// it drawn again ([`App::redraw`]). A change of Antialiasing or the renderer makes a
    /// renderer anew on a thread of its own while the old one draws ([`App::follow_kind`]); with
    /// `finish` (the panel closing) it's waited for.
    fn apply_display(&mut self, new: display::Display, finish: bool) {
        let change = display::Change::between(self.displayed.as_ref(), &new);
        if change.texture_filtering || change.filters {
            present::set_filters(new.anisotropy, new.filters.clone());
        }
        self.args.anisotropy = new.anisotropy;
        self.args.filters = new.filters.clone();
        if change.aspect {
            self.set_aspect(new.aspect);
        }
        if change.cosmetic {
            self.args.no_screen_shake = new.no_screen_shake;
            self.args.pal_stock_icons = new.pal_stock_icons;
            self.args.fod_reflection_ratio = new.fod_reflection_ratio;
            self.args.stadium_screen_ratio = new.stadium_screen_ratio;
            cosmetic_frames(&mut self.frames, &self.args);
        }
        self.args.scale = new.scale;
        if change.efb {
            self.follow_scale();
        }
        if let Some(sh) = &mut self.shown {
            if change.present {
                sh.set_present(&self.gpu, new.present);
            }
            if sh.fullscreen() != new.fullscreen {
                sh.set_fullscreen(new.fullscreen);
            }
        }
        if change.present {
            self.update_refresh();
        }
        self.redraw |= change.redraws();
        self.displayed = Some(new);
        self.follow_kind(finish);
    }

    /// The renderer as Antialiasing and the renderer ask: one made anew on a thread of its own
    /// when they changed (the paused frame drawn again once it's in), one change at a time
    /// ([`display::Rebuild`]); with `finish` (the panel closing) the one being made is waited
    /// for, and one still to make is made here.
    fn follow_kind(&mut self, finish: bool) {
        let made = if finish {
            self.rebuild.finish()
        } else {
            self.rebuild.take_done()
        };
        if let Some((kind, (r, scale, width))) = made {
            if self.renderer.is_some() {
                self.renew(r, kind.fast);
                if (scale, width) != (self.scale, self.efb_width)
                    && let Some(g) = &mut self.renderer
                {
                    g.resize_efb(self.scale, self.efb_width);
                }
                self.redraw = true;
            } else {
                // The session went meanwhile: the next renderer is made as the settings say.
                self.specialized = pipelines::save_lists_with_prune(&r, !self.gpu_is_lost());
            }
            (self.msaa, self.fast) = (kind.msaa, kind.fast);
        }
        let Some(want) = self.displayed.as_ref().map(|d| d.kind) else {
            return;
        };
        let have = display::Kind::on(self.msaa, self.fast, present::opengl());
        if have == want || self.rebuild.busy() {
            return;
        }
        if self.renderer.is_none() {
            // Made as asked when it's next needed.
            (self.msaa, self.fast) = (want.msaa, want.fast);
            return;
        }
        let (scale, aspect) = (self.scale, self.aspect);
        if finish {
            self.renew_fresh(scale, want.msaa, aspect, want.fast, true);
            (self.msaa, self.fast) = (want.msaa, want.fast);
            return;
        }
        let maker = self.gpu.maker();
        self.rebuild.want(have, want, move |k| {
            let step = Instant::now();
            let r = pipelines::warmed(maker.renderer(scale, k.msaa, aspect));
            progress::took("the renderer made anew", step);
            (r, scale, aspect.efb_width(scale))
        });
    }

    /// The renderer made anew as `r` (the fast one when `fast`), in place of the one drawing
    /// ([`renew`]).
    fn renew(&mut self, r: melee_gpu::Renderer, fast: bool) {
        let gpu_lost = self.gpu_lost;
        let lost = self.gpu.lost.clone();
        let (g, said) = renew(self.renderer.take(), r, self.one_thread, fast, || {
            gpu_lost || lost.lost()
        });
        self.renderer = Some(g);
        if said.is_some() {
            self.specialized = said;
        }
    }

    /// Builds and warms a fresh renderer synchronously in place of the current one, sharing
    /// transforms from the old renderer before warming so `xform`/`xfb`/`depth_copy` aren't
    /// recompiled from scratch.
    fn renew_fresh(
        &mut self,
        scale: u32,
        msaa: u32,
        aspect: present::Aspect,
        fast: bool,
        share_copies: bool,
    ) {
        let mut r = self.gpu.renderer(scale, msaa, aspect);
        let mut old_state = None;
        let said = self.renderer.take().and_then(|o| {
            let mut s = melee_gx::State::new();
            s.registers_from(&o.state);
            old_state = Some(s);
            let mut old_r = o.into_renderer();
            if share_copies {
                r.share_efb_copies(&mut old_r);
            }
            if fast {
                r.share_transforms(&mut old_r);
            }
            pipelines::save_lists_with_prune(&old_r, !self.gpu_is_lost())
        });
        let r = pipelines::warmed(r);
        let mut g = gpu_for(r, self.one_thread, fast);
        if let Some(s) = &old_state {
            g.state.registers_from(s);
        }
        self.renderer = Some(g);
        if said.is_some() {
            self.specialized = said;
        }
    }

    /// Melee stopped, or couldn't start: the panel shows why, and it can be restarted. A stop
    /// (the simulation stopping by name) shows as one, with Report a bug.
    fn halted(&mut self, why: String, stop: Option<report::Stop>) {
        if let Some(f) = &mut self.front {
            match &stop {
                Some(s) => {
                    f.panel.stop = Some(s.why.clone());
                    f.panel.message = None;
                }
                None => f.panel.message = Some(why),
            }
            f.panel.message_ok = false;
            f.panel.halted = true;
        }
        if stop.is_some() {
            self.last_stop = stop;
        }
        self.open_panel();
    }

    /// The GPU device was lost (a driver reset): nothing can be drawn any more, the panel
    /// included, so the player stops as a quit does, its sessions' recordings saved, and says
    /// why once the window is gone ([`run`]). Making the device and everything on it anew
    /// would keep it going, but everything that draws holds the device.
    fn gpu_lost(&mut self, event_loop: &ActiveEventLoop) {
        self.gpu_lost = true;
        self.quit = true;
        event_loop.exit();
    }

    /// Report a bug: the zip saved in the settings folder and shown; what the panel says, and
    /// whether it went well.
    fn report_bug(&mut self) -> (String, bool) {
        // Flush any pending F12 capture (e.g. pressed while paused or right before opening the
        // panel) so it is included in the zip.
        if self.capture_next.is_some() {
            self.capture_still();
        }
        // The session's recording as it stands (Melee's, set aside while a replay plays),
        // written out first.
        let aside = self.aside.as_mut().map(|a| &mut a.session);
        for s in self.session.iter_mut().chain(aside) {
            if let Some(rec) = s.console.as_mut().and_then(|p| p.rec.as_mut()) {
                rec.flush();
            }
        }
        let r = report::Report {
            stop: self.last_stop.as_ref(),
            session: self.session_rec.as_deref(),
            started: self.started,
            now: recording::local_now(),
        };
        match report::gather(&r) {
            Ok((path, size)) => {
                eprintln!("saved the bug report {}", path.display());
                report::reveal(&path);
                let name = path.file_name().map_or_else(
                    || path.display().to_string(),
                    |n| n.to_string_lossy().into_owned(),
                );
                let said = text::Text::ReportSaved
                    .with(&[("file", &name), ("size", &report::size_text(size))]);
                (said, true)
            }
            Err(e) => (text::Text::ReportFailed.with(&[("error", &e)]), false),
        }
    }

    /// Populates the panel's live view state (session info, wait meter, CRT telemetry + pacing
    /// snapshot, and Controllers devices) prior to drawing either paused or composited live.
    fn sync_panel_state(&mut self, use_pacing_buf: bool) {
        let live_running = self.panel_open() && !self.panel_pauses();
        let target_ms = self.target_frame_ms();
        let on_advanced = self
            .front
            .as_ref()
            .is_some_and(|f| f.panel.tab == front::Tab::Advanced);
        let (measured_input_ms, measured_shown_ms, shown_measured, live_adapter_hz) =
            self.live.snapshot();
        let refresh_hz = self
            .grid
            .filter(|g| !g.period.is_zero())
            .map(|g| 1.0 / g.period.as_secs_f64())
            .or_else(|| self.monitor_hz.map(|m| f64::from(m) / 1000.0));
        let adapter_hz = self
            .inputs
            .as_ref()
            .and_then(|i| i.adapter.as_deref())
            .and_then(|a| a.rate())
            .or(live_adapter_hz);
        let Some(f) = &mut self.front else { return };
        let Some(w) = &mut f.window else { return };
        f.panel.busy = self.booting.is_some()
            || self.pending_replay_boot.is_some()
            || self.restoring.is_some();
        let now = Instant::now();
        w.set_wait(
            (self.restoring.as_ref())
                .and_then(|r| r.wait.view(now))
                .or_else(|| self.rebuild.view(now))
                .or_else(|| display::preset_meter(present::preset_loading_since(), now)),
        );
        f.panel.playing = self.replay.clone();
        let panel_open = f.panel.open;
        let pause_on_settings = f.panel.settings.pause_on_settings;
        let halted = f.panel.halted;
        f.panel.viewer = self.viewer.as_ref().map(|v| {
            let (paused, _) =
                panel_viewer_state(v.paused, v.plays(), panel_open, pause_on_settings, halted);
            front::ViewerView {
                paused,
                speed: v.speed,
                position: v.position(v.seek.map_or(self.ticks, |s| s.target)),
                stats: v.stats.clone(),
            }
        });
        // Melee's ruleset (set aside while a replay plays); while it powers on or during a
        // direct replay launch without Melee booted, fall back to the setting's.
        let melee = match &self.aside {
            Some(a) => Some(&a.session),
            None if self.replay.is_none() => self.session.as_ref(),
            None => None,
        };
        f.panel.running = melee
            .and_then(Session::ruleset)
            .unwrap_or(f.panel.settings.ruleset);
        f.panel.running_card = melee.and_then(Session::has_card).unwrap_or(
            f.panel.settings.ruleset == Ruleset::Vanilla || f.panel.settings.slippi_save,
        );
        f.panel.cli_disc_speed = self.args.cli_disc_speed;
        f.panel.running_disc_speed = melee
            .and_then(Session::disc_speed)
            .unwrap_or_else(|| f.panel.next_boot_disc_speed());
        let t = &mut f.panel.latency_telemetry;
        t.refresh_hz = refresh_hz;
        t.vrr = self.vrr.answer();
        t.adapter_hz = adapter_hz;
        t.measured_input_ms = measured_input_ms;
        t.measured_shown_ms = measured_shown_ms;
        t.shown_measured = shown_measured;
        t.live_running = live_running;
        if use_pacing_buf {
            t.pacing.copy_from(&self.pacing_buf);
        } else if on_advanced {
            self.live.pacing_snapshot_into(target_ms, &mut t.pacing);
        } else {
            t.pacing.clear();
        }
        // The Controllers tab: the devices there are now, and what the one being rebound holds.
        // Throttled to `pad_nav::POLL` so live high-refresh rendering doesn't re-enumerate USB/SDL
        // every present.
        if f.panel.tab == front::Tab::Controllers
            && let Some(inputs) = self.inputs.as_mut()
            && (now >= self.last_controllers_look + pad_nav::POLL
                || f.panel.controllers.capturing().is_some())
        {
            self.last_controllers_look = now;
            let c = &mut f.panel.controllers;
            c.devices = inputs.look(&f.panel.settings.controllers);
            c.adapter.clone_from(&inputs.adapter);
            if let Some(d) = c
                .capturing()
                .filter(|d| **d != melee_input::DeviceId::Keyboard)
            {
                let held = inputs.active_with_config(&d.clone(), &f.panel.settings.controllers);
                c.offer(held);
            }
        }
    }

    /// Applies settings that can change live while the Settings panel is open (display, latency,
    /// pacing, audio, and pause-on-settings transitions), mutating runtime state only on actual
    /// changes so live playback never stutters or resets queues unnecessarily.
    fn apply_live_panel_settings(&mut self) {
        let Some(s) = self.front.as_ref().map(|f| f.panel.settings.clone()) else {
            return;
        };
        let display = display::Display::of(&s, present::opengl());
        self.apply_display(display, false);
        if !self.panel_pauses() {
            self.redraw = false;
        }
        if s.added_delay != self.delay.frames() {
            self.delay = melee_input::Delay::new(s.added_delay);
        }
        let snapped_sim = crt_feel::snap_sim_delay(s.sim_delay);
        if (snapped_sim - self.sim_delay_frames).abs() > 1e-4 {
            self.sim_delay_frames = snapped_sim;
            self.sim_delay = Duration::from_secs_f64(f64::from(self.sim_delay_frames) / TICK_RATE);
            self.pending_sample = None;
        }
        let new_margin = Duration::from_secs_f64(f64::from(s.jit_margin) / 1000.0);
        if s.tick_timing != self.timing || new_margin != self.margin {
            self.timing = s.tick_timing;
            self.margin = new_margin;
            if !self.panel_pauses() {
                if self.loading.is_some() {
                    self.clock_dirty_during_load = true;
                } else {
                    self.start_clock();
                }
            }
        }
        if s.high_refresh != self.mode {
            self.mode = s.high_refresh;
            self.effective_mode = self.session.as_ref().map_or(s.high_refresh, |sess| {
                s.high_refresh.for_scene(sess.run.is_match_scene())
            });
            if !self.panel_pauses() {
                self.start_pacing(self.pacing_mode());
            }
        }
        self.hide_cursor = s.hide_cursor;
        self.click_video_to_pause = s.click_video_to_pause;
        if self.show_player_names != s.show_player_names {
            self.show_player_names = s.show_player_names;
            if let Some(v) = self.viewer.as_mut() {
                v.name_fade.reset();
            }
        }
        if s.reflex != self.reflex {
            self.reflex = s.reflex;
            present::set_reflex(s.reflex);
            if let Some(sh) = &mut self.shown {
                sh.set_reflex(s.reflex);
            }
        }
        let audio_changed = self.last_live_audio.as_ref().is_none_or(|prev| {
            prev.0 != s.volume
                || prev.1 != s.music
                || prev.2 != s.early_sfx
                || prev.3 != s.audio_device
                || prev.4 != s.audio_asio_device
                || prev.5 != s.audio_mode
        });
        if audio_changed {
            sound::set_output(s.output());
            sound::set_volume(s.volume);
            sound::set_music(s.music);
            sound::set_early(s.early_sfx);
            if let Some(snd) = self.session.as_mut().and_then(|sess| sess.sound.as_mut()) {
                snd.configure();
                self.audio_dirty_during_load = false;
            } else if self.loading.is_some()
                || self.booting.is_some()
                || self.pending_replay_boot.is_some()
            {
                self.audio_dirty_during_load = true;
            }
            self.last_live_audio = Some((
                s.volume,
                s.music,
                s.early_sfx,
                s.audio_device.clone(),
                s.audio_asio_device.clone(),
                s.audio_mode,
            ));
        }
        // Handle live toggling of "Pause game in Settings" while the panel is open.
        if self.panel_open() {
            let pauses_now = self.panel_pauses();
            if pauses_now != self.panel_was_paused {
                self.panel_was_paused = pauses_now;
                self.live.reset_pacing_gap();
                self.sync_ahead_playback();
                if !pauses_now {
                    self.start_clock();
                    self.start_pacing(self.pacing_mode());
                } else if let Some(sh) = &self.shown {
                    sh.window.request_redraw();
                }
            }
        }
    }

    /// Draws the panel over the last frame (paused path or scene-load fallback), doing what it
    /// was asked.
    fn redraw_panel(&mut self, event_loop: &ActiveEventLoop) {
        if self.front.is_none() || self.shown.is_none() {
            return;
        }
        self.sync_surface_format();
        self.sync_panel_state(false);
        let (Some(f), Some(shown)) = (&mut self.front, &mut self.shown) else {
            return;
        };
        let Some(w) = &mut f.window else { return };
        let (action, out) = w.prepare_with_ext(shown, &mut f.panel, &mut *self.ext);
        // Seed the held-input baseline right after egui prepares the panel and BEFORE GPU paint /
        // present so a gamepad press made while GPU work runs is never absorbed as "already held".
        if let Some(d) = f.panel.controllers.needs_baseline()
            && d != melee_input::DeviceId::Keyboard
            && let Some(inputs) = self.inputs.as_mut()
        {
            let held = inputs.active_with_config(&d, &f.panel.settings.controllers);
            f.panel.controllers.offer(held);
        }
        w.paint_prepared(&self.gpu, shown, out, self.last_image.as_ref());
        // Drain OS present-feedback completions while paused so they don't pile up.
        shown.discard_displayed();
        if w.take_cancel()
            && let Some(r) = &self.restoring
        {
            r.wait.cancel();
        }
        self.apply_live_panel_settings();
        if self.panel_pauses() {
            self.show_redrawn();
        }
        if let Some(a) = action {
            self.act(a, event_loop);
        }
    }

    /// Draws the paused frame again when a display setting changed ([`App::draw_still`]),
    /// unless a renderer is being made anew (it's drawn once that's in), and has the panel show
    /// it.
    fn show_redrawn(&mut self) {
        if !self.redraw || self.rebuild.busy() {
            return;
        }
        self.redraw = false;
        if self.draw_still()
            && let Some(s) = &self.shown
        {
            s.window.request_redraw();
        }
    }

    /// What the panel asked for: resume, restart, quit, or a change to the save or the disc
    /// (each confirmed first, each restarting Melee).
    fn act(&mut self, action: front::Action, event_loop: &ActiveEventLoop) {
        use front::Action;
        // While an NKit image restores, the panel waits for it (its meter's Cancel stops it),
        // and only quitting goes ahead, stopping it.
        if self.restoring.is_some() && !matches!(action, Action::Quit) {
            return;
        }
        // While a power-on or replay load (active or queued) is in flight, refuse console
        // actions that would restart it or block on retired boots; `BackToMelee` stays allowed
        // while a replay is loading so the user can cancel an in-flight or queued replay boot.
        if (self.booting.is_some() || self.pending_replay_boot.is_some())
            && matches!(
                action,
                Action::Restart
                    | Action::ChangeDisc
                    | Action::Import
                    | Action::UnlockAll
                    | Action::ConfirmAccepted
            )
        {
            return;
        }
        if self.ext.online_locked() && online_lock_blocks_action(&action) {
            if let Some(f) = &mut self.front {
                f.panel.confirm = None;
                f.panel.message = Some("Disabled while an online match is active.".to_owned());
                f.panel.message_ok = false;
            }
            return;
        }
        let parent = self
            .shown
            .as_ref()
            .map(|s| std::sync::Arc::clone(&s.window));
        let parent = parent.as_deref();
        match action {
            Action::Resume => {
                if !self
                    .front
                    .as_mut()
                    .is_some_and(|f| f.panel.dismiss_confirm())
                {
                    self.close_panel();
                }
            }
            Action::Quit => {
                self.save_open_panel_settings();
                self.quit = true;
                event_loop.exit();
            }
            Action::Restart => {
                if let Some(f) = &mut self.front {
                    f.panel.confirm = Some(front::Confirm {
                        question: text::Text::RestartQuestion.get().to_owned(),
                        yes: text::Text::Restart.get().to_owned(),
                        kind: front::ConfirmKind::Restart,
                    });
                }
            }
            Action::ChangeDisc => match dialogs::pick_change_disc(parent) {
                Some(dialogs::Change::To(disc)) => {
                    if let Some(f) = &mut self.front {
                        f.panel.confirm = Some(front::Confirm {
                            question: dialogs::change_disc_question(&disc),
                            yes: text::Text::ChangeAndRestart.get().to_owned(),
                            kind: front::ConfirmKind::ChangeDisc(disc),
                        });
                    }
                }
                Some(dialogs::Change::Restore(disc, r)) => {
                    self.restore(r, Restored::ChangeDisc(disc));
                }
                None => {}
            },
            Action::Import => {
                if let Some(pending) = dialogs::pick_import(parent)
                    && let Some(f) = &mut self.front
                {
                    f.panel.confirm = Some(front::Confirm {
                        question: pending.question,
                        yes: text::Text::ImportAndRestart.get().to_owned(),
                        kind: front::ConfirmKind::Import(pending.import),
                    });
                }
            }
            Action::Export => {
                // Land any in-flight scene-exit load and flush both active and set-aside console
                // sessions so Export reads up-to-date save data from disk, refusing to report a
                // clean export if unsaved in-session changes could not be persisted first.
                self.finish_loading();
                let flushed_active = self
                    .session
                    .as_mut()
                    .is_none_or(Session::flush_pending_saves);
                let flushed_aside = self
                    .aside
                    .as_mut()
                    .is_none_or(|a| a.session.flush_pending_saves());
                if !flushed_active || !flushed_aside {
                    let read_only = self.session.as_ref().is_some_and(Session::saves_read_only)
                        || self
                            .aside
                            .as_ref()
                            .is_some_and(|a| a.session.saves_read_only());
                    let msg = if read_only {
                        "This session opened the save folder read-only (another save import was in progress at startup), so in-session changes have not been written to the save folder; Export was cancelled so it doesn't export an older save."
                    } else {
                        "Couldn't flush unsaved in-session save changes to the save folder; Export was cancelled so it doesn't export stale data."
                    };
                    settings::error_box_for(parent, msg);
                } else {
                    let save_dir = self.save_dir();
                    if let Some(f) = &mut self.front {
                        // Only its success says anything here (a failure is a message box).
                        f.panel.message = dialogs::export(parent, &save_dir);
                        f.panel.message_ok = true;
                    }
                }
            }
            Action::UnlockAll => {
                if let Some(f) = &mut self.front {
                    f.panel.confirm = Some(front::Confirm {
                        question: text::Text::UnlockQuestion.get().to_owned(),
                        yes: text::Text::UnlockAndRestart.get().to_owned(),
                        kind: front::ConfirmKind::UnlockAll,
                    });
                }
            }
            Action::ConfirmAccepted => {
                let confirm = self.front.as_mut().and_then(|f| f.panel.take_confirm());
                match confirm.map(|c| c.kind) {
                    Some(front::ConfirmKind::Restart) => self.restart(None),
                    Some(front::ConfirmKind::ChangeDisc(disc)) => {
                        settings::keep_disc(&disc);
                        self.change_disc(disc);
                    }
                    Some(front::ConfirmKind::Import(import)) => {
                        // Land any in-flight scene-exit load (which may still be flushing the old
                        // save card) before importing a replacement save onto disk, and discard
                        // any deferred pre-import save flushes on active/aside sessions before
                        // restarting.
                        self.finish_loading();
                        let save_dir = self.save_dir();
                        if dialogs::finish_import(parent, &save_dir, &import) {
                            if let Some(s) = &mut self.session {
                                s.discard_pending_saves();
                            }
                            if let Some(a) = &mut self.aside {
                                a.session.discard_pending_saves();
                            }
                            self.restart(None);
                        }
                    }
                    Some(front::ConfirmKind::UnlockAll) => {
                        // Land any in-flight scene-exit load and flush pending in-session card
                        // changes (such as snapshots or other GCI files) before rewriting the save
                        // GCI on disk, refusing to proceed if unsaved in-session changes could not
                        // be persisted to the canonical save folder.
                        self.finish_loading();
                        let flushed_active = self
                            .session
                            .as_mut()
                            .is_none_or(Session::flush_pending_saves);
                        let flushed_aside = self
                            .aside
                            .as_mut()
                            .is_none_or(|a| a.session.flush_pending_saves());
                        if !flushed_active || !flushed_aside {
                            settings::error_box_for(
                                parent,
                                "Couldn't flush unsaved in-session save changes to the save folder; Unlock All was cancelled so those changes aren't lost.",
                            );
                        } else {
                            let save_dir = self.save_dir();
                            if dialogs::finish_unlock_all(parent, &save_dir) {
                                if let Some(s) = &mut self.session {
                                    s.discard_pending_saves();
                                }
                                if let Some(a) = &mut self.aside {
                                    a.session.discard_pending_saves();
                                }
                                self.restart(None);
                            }
                        }
                    }
                    None => {}
                }
            }
            Action::ReportBug => {
                let (said, ok) = self.report_bug();
                if let Some(f) = &mut self.front {
                    f.panel.message = Some(said);
                    f.panel.message_ok = ok;
                }
            }
            Action::Play => {
                let chosen = (self.front.as_ref())
                    .and_then(|f| f.panel.recordings.chosen())
                    .map(std::path::Path::to_path_buf);
                if let Some(path) = chosen {
                    self.play_replay(path);
                }
            }
            Action::BackToMelee => self.end_replay(None, event_loop),
            Action::Viewer(c) => {
                self.viewer_control(c);
                // When the settings panel itself holds playback paused, clicking Play resumes
                // immediately by closing the panel; otherwise Play resumes live beside the panel.
                let close_on_play = c == viewer::Control::Play
                    && self.front.as_ref().is_some_and(|f| {
                        let v_paused = self.viewer.as_ref().is_some_and(|v| v.paused);
                        let v_plays = self.viewer.as_ref().is_some_and(viewer::Viewer::plays);
                        panel_viewer_state(
                            v_paused,
                            v_plays,
                            f.panel.open,
                            f.panel.settings.pause_on_settings,
                            f.panel.halted,
                        )
                        .1
                    });
                if close_on_play {
                    self.close_panel();
                }
            }
            Action::ChooseFolder => {
                if let Some(f) = &mut self.front
                    && let Some(dir) =
                        dialogs::recordings_folder(parent, &f.panel.settings.recordings_folder())
                {
                    f.panel.settings.recordings = dir.display().to_string();
                    if let Some(warn) = f.panel.settings.keep() {
                        f.panel.message = Some(warn);
                        f.panel.message_ok = false;
                    }
                }
            }
            Action::ReplaysFolder => {
                if let Some(f) = &mut self.front {
                    f.panel.settings.recordings.clear();
                    if let Some(warn) = f.panel.settings.keep() {
                        f.panel.message = Some(warn);
                        f.panel.message_ok = false;
                    }
                }
            }
            Action::ChooseReplaysFolder => {
                if let Some(f) = &mut self.front
                    && let Some(dir) = dialogs::replays_folder(parent, &f.panel.settings.replays)
                {
                    f.panel.settings.replays = dir.display().to_string();
                    if let Some(warn) = f.panel.settings.keep() {
                        f.panel.message = Some(warn);
                        f.panel.message_ok = false;
                    }
                }
            }
            Action::ChoosePresetFolder => {
                if let Some(f) = &mut self.front
                    && let Some(dir) =
                        dialogs::preset_folder(parent, &f.panel.settings.preset_folder)
                {
                    let s = &mut f.panel.settings;
                    let dir = dir.display().to_string();
                    if dir != s.preset_folder {
                        s.preset_folder = dir;
                        s.preset.clear();
                    }
                    f.panel.look_at_presets();
                    if let Some(warn) = f.panel.settings.keep() {
                        f.panel.message = Some(warn);
                        f.panel.message_ok = false;
                    }
                }
            }
        }
        if let Some(s) = &self.shown {
            s.window.request_redraw();
        }
    }

    /// Plays a replay from the Recordings tab: Melee is set aside as the panel left it (a
    /// replay playing already makes way), and the replay's match loads in the background, then
    /// plays from its start with the panel closed. Its end, or Back to Melee, brings Melee back
    /// ([`App::end_replay`]).
    fn play_replay(&mut self, path: std::path::PathBuf) {
        if self.booting.is_some() {
            return;
        }
        let name = path.file_name().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        if self.pending_replay_boot.is_some() {
            self.replay = Some(name);
            self.pending_replay_boot = Some(path);
            return;
        }
        if self.replay.is_some() {
            self.drain_loading();
            self.drop_session();
        } else {
            // Land the in-flight scene load through `after_tick` so Melee's parked `ticks`,
            // `still`, `hold`, and renderer handoff match the loaded scene when it returns.
            // If that landing stopped or ended Melee, drop it instead of parking a dead session
            // or leaking Melee's `self.stopped` onto the replay.
            self.finish_loading();
            if self.stopped.is_some() || (self.session.is_some() && self.ended()) {
                if let Some(stop) = self.stopped.take() {
                    self.last_stop = Some(stop);
                }
                self.power_off();
            } else {
                self.set_aside();
            }
        }
        self.replay = Some(name);
        if let Some(f) = &mut self.front {
            f.panel.halted = false;
            f.panel.stop = None;
            f.panel.message = None;
        }
        self.reap_retired_boots();
        self.boot_started = Instant::now();
        // Bound concurrent cancelled replay loaders without blocking the UI thread: if two
        // cancelled boots are still winding down, queue this replay and launch it in
        // `about_to_wait` once a retired boot finishes.
        if self.retired_boots.len() >= 2 {
            for job in &self.retired_boots {
                job.cancel();
            }
            self.pending_replay_boot = Some(path);
            return;
        }
        self.spawn_replay_boot(path);
    }

    /// Plays a `.slp` or `.slpz` file dropped onto a front-end window (including interactive
    /// direct replay windows). Non-front-end automated/CLI/comm sessions ignore file drops so
    /// automation and exit behavior stay untouched.
    fn open_dropped_replay(&mut self, path: std::path::PathBuf) {
        if self.args.comm.is_some()
            || self.restoring.is_some()
            || self.booting.is_some()
            || self.ext.online_locked()
        {
            return;
        }
        let Some(f) = &mut self.front else {
            return;
        };
        f.panel.confirm = None;
        self.play_replay(path);
        if let Some(s) = &self.shown {
            s.window.request_redraw();
        }
    }

    /// Spawns the background thread that loads `path` for the currently active `self.replay`.
    fn spawn_replay_boot(&mut self, path: std::path::PathBuf) {
        eprintln!("playing the replay {}", path.display());
        let mut args = cli::replay_launch_args(&self.args, path);
        // Melee's output device plays the replay's sound (`sound::hand_over`) when Melee is set
        // aside with an active output; defer opening a second output here while keeping `mute` as
        // the user's preference so `hand_over` still opens a replacement if Melee's worker died.
        if self
            .aside
            .as_ref()
            .and_then(|a| a.session.sound.as_ref())
            .is_some_and(sound::Sound::has_output)
        {
            args.defer_audio = true;
        }
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cancel_worker = std::sync::Arc::clone(&cancel);
        let handle = std::thread::Builder::new()
            .stack_size(GAME_STACK)
            .spawn(move || {
                let _fp = ResetFpMode;
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    Session::start_cancellable(&args, &cancel_worker)
                })) {
                    Ok(Ok(s)) if cancel_worker.load(std::sync::atomic::Ordering::Acquire) => {
                        // Drop the cancelled session on the worker thread so audio/resource
                        // teardown never blocks the UI thread during `reap_retired_boots`.
                        drop(s);
                        Err(("cancelled".to_owned(), None))
                    }
                    Ok(r) => r.map_err(|e| (e, None)),
                    Err(p) => Err((panic_text(&p), report::take_last())),
                }
            })
            .expect("the replay's thread");
        self.booting = Some(BootJob { handle, cancel });
    }

    /// The replay's match, loaded: it plays from its start, the panel closed.
    fn replay_loaded(&mut self, mut session: Session) {
        if let Some(a) = &mut self.aside {
            sound::hand_over(a.session.sound.as_mut(), session.sound.as_mut());
        }
        self.powered_on(session);
        self.close_panel();
    }

    /// Sets Melee aside, paused as the panel leaves it, with what draws it.
    fn set_aside(&mut self) {
        let Some(session) = self.session.take() else {
            return;
        };
        let still = self.still.take().or_else(|| self.paced.take_latest());
        self.paced.clear();
        self.pending = None;
        self.aside = Some(Box::new(Aside {
            session,
            frames: std::mem::replace(&mut self.frames, new_frames()),
            renderer: self.renderer.take(),
            scale: self.scale,
            efb_width: self.efb_width,
            msaa: self.msaa,
            fast: self.fast,
            console_view: self.console_view.take(),
            last_image: self.last_image.take(),
            still,
            hold: std::mem::take(&mut self.hold),
            ticks: self.ticks,
            motors: self.motors,
            handoff: std::mem::take(&mut self.handoff),
        }));
        self.motors = [false; 4];
        self.inputs.rumble(self.motors);
    }

    /// Ends the session playing (a replay's) and lets its renderer go.
    fn drop_session(&mut self) {
        self.ahead = None;
        self.drop_viewer();
        self.paced.clear();
        self.pending = None;
        self.hold = jit::Hold::default();
        if let (Some(s), Some(a)) = (&mut self.session, &mut self.aside) {
            sound::hand_over(s.sound.as_mut(), a.session.sound.as_mut());
        }
        self.session = None;
        self.drop_renderer();
        self.console_view = None;
        self.last_image = None;
        self.still = None;
        self.motors = [false; 4];
        self.inputs.rumble(self.motors);
    }

    /// Lets Melee set aside go, its recordings saved as a session's end saves them.
    fn drop_aside(&mut self) {
        if let Some(a) = self.aside.take() {
            let Aside {
                session,
                renderer,
                handoff,
                ..
            } = *a;
            drop(session);
            if let Some(g) = renderer {
                let raw = g.into_renderer();
                self.specialized = pipelines::save_lists_with_prune(&raw, !self.gpu_is_lost());
            }
            let gpu_lost = self.gpu_lost;
            let lost = self.gpu.lost.clone();
            save_menus(handoff, || gpu_lost || lost.lost());
        }
    }

    /// Whether this window launched directly into a replay (`--replay` or positional `.slp`/`.slpz`)
    /// with the interactive pause panel attached and no Melee session behind it.
    fn standalone_replay(&self) -> bool {
        !self.args.front && self.front.is_some()
    }

    /// Whether the player is currently playing or loading a replay session.
    fn is_replay_session(&self) -> bool {
        self.replay.is_some() || self.session.as_ref().is_some_and(|s| s.replay.is_some())
    }

    /// The replay ended (or stopped, `why`, or Back to Melee / Leave was pressed).
    ///
    /// - When a Melee session was parked aside, Melee returns paused with the panel open on the
    ///   Recordings tab (showing `why`, if any).
    /// - On a direct interactive replay launch (`standalone_replay`, no Melee behind it): an
    ///   explicit leave (`why` is `None`) quits cleanly, while a load failure or runtime stop
    ///   keeps the panel open on the Recordings tab displaying `why` so the user can pick another
    ///   replay or quit without silently booting Melee.
    /// - In a normal front-end session whose Melee had already stopped (`aside` is `None`), a
    ///   failure stays in-panel showing `why`, and Back to Melee powers Melee on again.
    fn end_replay(&mut self, why: Option<String>, event_loop: &ActiveEventLoop) {
        if self.replay.take().is_none() {
            return;
        }
        if let Some(w) = &why {
            eprintln!("{w}");
        }
        // A replay still loading is cancelled and retained until its thread finishes so it never
        // detaches or escapes shutdown joins.
        self.pending_replay_boot = None;
        if let Some(job) = self.booting.take() {
            job.cancel();
            self.retired_boots.push(job);
        }
        self.reap_retired_boots();
        self.stopped = None;
        self.drop_session();
        let Some(a) = self.aside.take() else {
            if self.standalone_replay() && why.is_none() {
                self.save_open_panel_settings();
                self.quit = true;
                event_loop.exit();
                return;
            }
            if why.is_some() {
                if let Some(f) = &mut self.front {
                    f.panel.tab = front::Tab::Recordings;
                    f.panel.message = why;
                    f.panel.message_ok = false;
                    f.panel.halted = true;
                }
                self.open_panel();
                return;
            }
            self.power_on();
            if let Some(f) = &mut self.front {
                f.panel.open = false;
            }
            return;
        };
        let a = *a;
        self.session = Some(a.session);
        self.frames = a.frames;
        self.renderer = a.renderer;
        // The renderer as it was: the panel's closing makes it the settings' again.
        (self.scale, self.efb_width, self.msaa, self.fast) = (a.scale, a.efb_width, a.msaa, a.fast);
        self.console_view = a.console_view;
        self.last_image = a.last_image;
        self.still = a.still;
        self.hold = a.hold;
        self.ticks = a.ticks;
        self.motors = a.motors;
        self.handoff = a.handoff;
        self.inputs
            .rumble(host_rumble(self.motors, self.front.is_some(), false));
        let aspect = self.aspect;
        self.set_aspect(aspect);
        if std::mem::take(&mut self.audio_dirty_during_load)
            && let Some(snd) = self.session.as_mut().and_then(|s| s.sound.as_mut())
        {
            snd.configure();
        }
        // Melee's frame builder and renderer take the display settings as the panel shows them.
        self.displayed = None;
        if let Some(f) = &mut self.front {
            f.panel.tab = front::Tab::Recordings;
            f.panel.message = why;
            f.panel.message_ok = false;
        }
        self.open_panel();
    }

    /// A comm file's replay starting ([`comm`]): the frames before its start frame (in mirror
    /// mode, before the newest frame the file holds) fast-forwarded by a seek, which shows none.
    fn comm_start(&mut self) {
        let Some(s) = &self.session else { return };
        let Some(p) = &s.cli else { return };
        let Some(first) = (s.replay.as_ref()).and_then(|r| r.frames.keys().next().copied()) else {
            return;
        };
        let target = if p.comm.settings.mirror() {
            let Some(playable) = s.replay.as_ref().and_then(|r| comm::playable_latest(r)) else {
                return;
            };
            playable
        } else {
            p.comm.current.start_frame
        };
        if target > first {
            self.viewer_seek((i64::from(target) - i64::from(first) + 1) as u64);
        }
    }

    /// The comm file looked at once the comm file's replay playing ended: the next replay it
    /// names replaces it (its sound on the same output). Whether one did.
    fn comm_next(&mut self) -> bool {
        let Some(s) = &mut self.session else {
            return false;
        };
        if !s.ended || self.stopped.is_some() {
            return false;
        }
        let Some(mut p) = s.cli.take() else {
            return false;
        };
        let prev_active = p.take_active();
        let loaded = p.poll_candidate().or_else(|| {
            p.comm
                .settings
                .queue_mode()
                .then(|| p.poll_candidate())
                .flatten()
        });
        let Some(loaded) = loaded else {
            p.restore_active(prev_active);
            s.cli = Some(p);
            return false;
        };
        let mut args = self.args.clone();
        if s.sound.as_ref().is_some_and(sound::Sound::has_output) {
            args.defer_audio = true;
        }
        eprintln!("playing the replay {}", loaded.watch.path);
        match dolphin::session_for(&args, loaded, *p) {
            Ok(mut next) => {
                sound::hand_over(s.sound.as_mut(), next.sound.as_mut());
                self.drop_session();
                self.powered_on(next);
                self.comm_start();
                true
            }
            Err((e, mut p)) => {
                p.restore_active(prev_active);
                eprintln!("{e}");
                if let Some(s) = &mut self.session {
                    s.cli = Some(p);
                }
                false
            }
        }
    }

    /// `--viewer-script`'s controls from now, for a replay with the viewer.
    fn start_script(&mut self) {
        if self.viewer.is_some() {
            self.script = self.args.viewer_script.iter().copied().collect();
            self.script_from = Some(Instant::now());
        }
    }

    /// Lets the replay viewer go, saying what its keyframes came to.
    fn drop_viewer(&mut self) {
        self.cursor.set_bar_rect(None);
        self.bar_input.clear();
        self.bar_repaint_at = None;
        self.bar_zero_repaints = 0;
        self.pending_viewer_controls.clear();
        if let Some(v) = self.viewer.take() {
            eprintln!("{}", v.summary());
        }
    }

    /// The replay viewer for `s`, when it's a replay's match (not a benchmark's).
    fn viewer_of(&self, s: &Session) -> Option<viewer::Viewer> {
        if self.args.bench.is_some() {
            return None;
        }
        let mut v = viewer::Viewer::new(s)?;
        // Its keyframes built ahead on a thread of their own, so any seek is short.
        v.build_ahead(s);
        if self.standalone_replay() {
            v.leave = viewer::LEAVE_PANEL_QUIT;
            v.has_panel = true;
        } else if self.front.is_some() {
            v.leave = viewer::LEAVE_PANEL;
            v.has_panel = true;
        }
        Some(v)
    }

    /// The replay viewer's speed (normal without one).
    fn speed(&self) -> viewer::Speed {
        self.viewer
            .as_ref()
            .map_or(viewer::Speed::Normal, |v| v.speed)
    }

    /// A tick's length on the player's clock: Melee's (a sped-up game's shorter), at the replay
    /// viewer's speed.
    fn tick_length(&self) -> Duration {
        let tick = self.session.as_ref().map_or_else(
            || Duration::from_secs_f64(1.0 / TICK_RATE),
            |s| engine_tick(s.game()),
        );
        self.speed().tick(tick).unwrap_or(tick)
    }

    /// Melee's time `d` on the player's clock, at the replay viewer's speed.
    fn wall(&self, d: Duration) -> Duration {
        match self.speed() {
            viewer::Speed::Half => d * 2,
            viewer::Speed::Double => d / 2,
            viewer::Speed::Normal | viewer::Speed::Fast => d,
        }
    }

    /// How frames are drawn between ticks: as the settings say (the command line's without the
    /// panel), and a frame a tick while a replay plays as fast as it draws.
    fn pacing_mode(&self) -> pacing::Mode {
        if self.speed() == viewer::Speed::Fast {
            return pacing::Mode::Off;
        }
        match &self.front {
            Some(f) => f.panel.settings.high_refresh,
            None if self.session.is_some() => self.args.high_refresh,
            None => self.mode,
        }
    }

    /// The replay's frame shown again, with the viewer's bar and/or player name plates over it,
    /// while it doesn't play.
    fn show_still(&mut self) {
        self.sync_surface_format();
        let panel_open = self.panel_open();
        let aspect = self.aspect;
        let show_player_names = self.show_player_names;
        let hide_seekbar = self.args.hide_seekbar;
        let (Some(shown), Some(image)) = (&mut self.shown, &self.last_image) else {
            return;
        };
        let bar_now = Instant::now();
        let bar = (self.viewer.as_ref())
            .filter(|_| !hide_seekbar)
            .map(|v| v.bar_text(v.seek.map_or(self.ticks, |s| s.at)));
        let (name_plates, name_alpha, name_fade_repaint) = if let Some(v) = self.viewer.as_mut() {
            if show_player_names && !panel_open {
                let plates = v
                    .hud_names
                    .as_ref()
                    .map(|snap| snap.project(aspect))
                    .unwrap_or_default();
                if plates.is_empty() {
                    v.name_fade.reset();
                    (plates, 0.0, None)
                } else {
                    let (alpha, delay) = v.name_fade.advance(bar.is_none(), bar_now);
                    (plates, alpha, delay)
                }
            } else {
                v.name_fade.reset();
                (Vec::new(), 0.0, None)
            }
        } else {
            (Vec::new(), 0.0, None)
        };
        let draw_names = !name_plates.is_empty() && name_alpha > 1e-4;
        if (bar.is_some() || draw_names) && self.bar_painter.is_none() {
            let mut p = ui::Painter::new(&self.gpu, shown.format());
            p.clear = false;
            self.bar_painter = Some(p);
        }
        let (gpu, painter, bar_input) = (&self.gpu, &mut self.bar_painter, &mut self.bar_input);
        let viewer_scrub = self.viewer.as_mut().map(|v| &mut v.scrub);
        let mut drawn_bar = None;
        let mut emitted_bar_control = None;
        let mut bar_repaint_after = name_fade_repaint;
        if let (Some(p), Some(scrub)) = (painter.as_mut(), viewer_scrub)
            && (bar.is_some() || draw_names)
        {
            let scale = shown.window.scale_factor() as f32;
            let _ = shown.present(gpu, image, None, None, None, |view, w, h| {
                let out = viewer::overlay(
                    p,
                    gpu,
                    bar.as_ref(),
                    &name_plates,
                    name_alpha,
                    bar_input,
                    scrub,
                    bar_now,
                    view,
                    w,
                    h,
                    scale,
                );
                drawn_bar = out.bar_rect;
                if let Some(c) = out.control {
                    emitted_bar_control = Some(c);
                }
                bar_repaint_after = match (bar_repaint_after, out.repaint_after) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
                out.submission
            });
        } else {
            let _ = shown.present_frame(gpu, image, None, None, None);
        }
        if bar.is_none() || drawn_bar.is_some() {
            self.cursor.set_bar_rect(drawn_bar);
            if let Some(v) = &mut self.viewer {
                v.set_bar_hovered(self.cursor.bar_hovered(), bar_now);
            }
        }
        if let Some(delay) = bar_repaint_after {
            if delay.is_zero() {
                if self.bar_zero_repaints == 0 {
                    // Allow a single immediate layout-settle pass; pace any further
                    // `Duration::ZERO` animation ticks at ~60 Hz so Mailbox never busy-spins.
                    self.bar_zero_repaints = 1;
                    self.bar_repaint_at = None;
                    if let Some(s) = &self.shown {
                        s.window.request_redraw();
                    }
                } else {
                    self.bar_repaint_at = bar_now.checked_add(Duration::from_millis(16));
                }
            } else {
                self.bar_zero_repaints = 0;
                self.bar_repaint_at = bar_now.checked_add(delay);
            }
        } else {
            self.bar_zero_repaints = 0;
            self.bar_repaint_at = None;
        }
        if let Some(c) = emitted_bar_control {
            self.pending_viewer_controls.push_back(c);
        }
    }

    /// The sound as the viewer has it: heard while it plays forward at normal speed (fading in
    /// as it starts again), mixed quietly otherwise.
    fn viewer_sound(&mut self) {
        let heard = self.viewer.as_ref().is_some_and(viewer::Viewer::heard);
        if let Some(snd) = self.session.as_mut().and_then(|s| s.sound.as_mut()) {
            snd.set_quiet(!heard);
        }
    }

    /// The replay plays on the clock again from now (after a pause, a seek, a rewind, a change
    /// of speed): Melee's clock started anew, the frames paced from the tick.
    fn viewer_resume(&mut self) {
        // The state the frames go on from is the session's as the viewer left it.
        self.paced.state_changed();
        self.hold = jit::Hold::default();
        self.live.reset_pacing_gap();
        self.start_clock();
        self.start_pacing(self.pacing_mode());
        self.viewer_sound();
    }

    /// Stops the replay on the clock: what's shown stays, the bar over it. A seek, a step and a
    /// rewind run their ticks on this thread with the session in hand: with Interpolate and
    /// Extrapolate a tick beside the frames ([`App::tick_beside`]) has always landed by the time
    /// the viewer acts (it takes the session to its thread and gives it back before the loop
    /// goes on), and the paced frames' copy of the state is marked stale here, as the state is
    /// about to change ([`paced::Paced::state_changed`]). When `keep_still` is true (the session
    /// state has not changed yet: pause, finish, rewind start, step), the latest paced tick's
    /// draws are preserved in `self.still` so live display previews and F12 captures keep working.
    fn viewer_hold(&mut self, keep_still: bool) {
        assert!(self.inputs.0.is_some(), "a tick still beside the frames");
        if let Some(f) = self.paced.take_latest() {
            if keep_still {
                self.keep_still(f);
            } else if let Some(s) = &mut self.session {
                s.recycle(f);
            }
        }
        self.paced.state_changed();
        if let Some(p) = self.pending.take() {
            self.queue_row(None, p);
        }
        self.hold = jit::Hold::default();
        self.live.reset_pacing_gap();
        self.viewer_sound();
    }

    /// Does what the viewer was asked.
    fn viewer_control(&mut self, c: viewer::Control) {
        use viewer::Control;
        let Some(v) = &mut self.viewer else { return };
        v.show_bar();
        let was_playing = v.plays();
        let at = v.seek.map_or(self.ticks, |s| s.target);
        match c {
            Control::PlayPause | Control::Pause | Control::Play => {
                self.pending_step = false;
                // At the replay's end there's nothing to play: it stays paused.
                v.paused = v.finished
                    || match c {
                        Control::Pause => true,
                        Control::Play => false,
                        _ => !v.paused,
                    };
            }
            Control::Step => {
                v.paused = true;
                if v.seek.is_none() && v.rewinding.is_none() {
                    self.viewer_hold(true);
                    self.pending_step = !self.step_frame();
                }
            }
            Control::Back => {
                self.pending_step = false;
                v.paused = true;
                self.viewer_seek(at.saturating_sub(1));
            }
            Control::Rewind(true) => {
                self.pending_step = false;
                v.cancel_scrub();
                if v.rewinding.is_none() {
                    v.rewinding = Some(Instant::now());
                    v.abandon_seek();
                }
            }
            Control::Rewind(false) => {
                self.pending_step = false;
                if v.rewinding.take().is_some() {
                    // Where it stopped, exact again: the seek restores the mix too.
                    self.viewer_seek(self.ticks);
                }
            }
            Control::SeekBy(d) => {
                self.pending_step = false;
                v.cancel_scrub();
                self.viewer_seek(at.saturating_add_signed(d));
            }
            Control::SeekTo(t) => {
                self.pending_step = false;
                self.viewer_seek(t);
            }
            Control::Speed(sp) => v.speed = sp,
            Control::Faster => v.speed = v.speed.step(1),
            Control::Slower => v.speed = v.speed.step(-1),
            Control::Settings => {
                self.pending_step = false;
                v.cancel_scrub();
                self.open_panel();
                return;
            }
            Control::Stats => {
                self.pending_step = false;
                v.cancel_scrub();
                if let Some(f) = &mut self.front {
                    f.panel.tab = front::Tab::Recordings;
                }
                self.open_panel();
                return;
            }
            Control::Leave => {
                self.pending_step = false;
                v.cancel_scrub();
                self.leave_asked = true;
                return;
            }
        }
        let plays = self.viewer.as_ref().is_some_and(viewer::Viewer::plays);
        match (was_playing, plays) {
            (_, true) => self.viewer_resume(),
            (true, false) => self.viewer_hold(true),
            (false, false) => self.viewer_sound(),
        }
        if !plays {
            self.show_still_if_unchanged();
        }
        if self.panel_open() {
            self.panel_was_paused = self.panel_pauses();
        }
        self.sync_ahead_playback();
        if let Some(s) = &self.shown {
            s.window.request_redraw();
        }
    }

    /// Shows the still frame with the bar, outside the panel (which draws its own).
    fn show_still_if_unchanged(&mut self) {
        if !self.front.as_ref().is_some_and(|f| f.panel.open) {
            self.show_still();
        }
    }

    /// Records a simulation panic as a clean stop so the loop hands control back to the panel
    /// (or returns to Melee if a replay stopped) instead of unwinding out of the event loop.
    fn record_stop(&mut self, why: String, last: Option<report::Stop>) {
        let what = if self.replay.is_some() {
            "The replay"
        } else if self.front.is_some() {
            "Melee"
        } else {
            "the match"
        };
        eprintln!("{what} stopped: {why}");
        if let Some(s) = &mut self.session {
            s.ended = true;
        }
        if let Some(v) = &mut self.viewer {
            v.seek = None;
            v.stop_rewind();
            v.finished = false;
        }
        let at = last.and_then(|l| l.at);
        self.stopped = Some(report::Stop { why, at });
    }

    /// Keeps `f` as the paused frame's draws (`self.still`) when it drew, recycling any
    /// previous frame (or `f` itself when it drew nothing).
    fn keep_still(&mut self, f: melee_sim::game::vs_match::Frame) {
        if let Some(old) = self.still.take()
            && let Some(s) = &mut self.session
        {
            s.recycle(old);
        }
        if !f.draws.is_empty() {
            self.still = Some(f);
        } else if let Some(s) = &mut self.session {
            s.recycle(f);
        }
    }

    /// Ends an active replay-viewer rewind (for focus loss or opening the settings panel, where
    /// the key or button release will not reach the viewer).
    fn cancel_rewind(&mut self) {
        self.viewer_pads.clear_rewind();
        if self.viewer.as_ref().is_some_and(|v| v.rewinding.is_some()) {
            self.viewer_control(viewer::Control::Rewind(false));
        }
    }

    /// Starts a seek to `target` ticks, run a slice at a time ([`App::run_viewer`]).
    fn viewer_seek(&mut self, target: u64) {
        self.viewer_pads.clear_rewind();
        let (Some(v), Some(s)) = (&mut self.viewer, &mut self.session) else {
            return;
        };
        if let Some(old) = self.still.take() {
            s.recycle(old);
        }
        let now = v.seek.map_or(self.ticks, |s| s.at);
        v.begin_seek(s, now, target);
        // The ticks the session has run: a keyframe's, when one was restored.
        self.ticks = v.seek.map_or(now, |s| s.at);
        self.viewer_hold(false);
    }

    /// Frame advance: the next tick, drawn and shown. Returns `true` once completed or no longer
    /// waiting (ended/stopped), and `false` if waiting on the live replay's next frame.
    fn step_frame(&mut self) -> bool {
        let Some(s) = &mut self.session else {
            return true;
        };
        if s.ended {
            return true;
        }
        if !s.comm_wait_ready(Instant::now()) {
            return false;
        }
        let f = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            s.tick([melee_sim::input::pad::PadStatus::default(); 4])
        })) {
            Ok(f) => f,
            Err(p) => {
                self.record_stop(panic_text(&p), report::take_last());
                return true;
            }
        };
        self.ticks += 1;
        if let (Some(v), Some(s)) = (&mut self.viewer, &self.session) {
            v.ticked(s, self.ticks, Some(&f.draws));
        }
        if !f.draws.is_empty() {
            self.draw_frame(&f.draws, Instant::now(), None);
        }
        self.keep_still(f);
        true
    }

    /// The replay viewer's part of the loop, outside the panel and in it: the controllers read
    /// (outside it), a seek's slice ([`viewer::SEEK_SLICE`]) or a rewind's step run. What the
    /// loop does next while the replay doesn't play on the clock, none while it does (or
    /// there's no viewer).
    fn run_viewer(&mut self, paneled: bool) -> Option<ControlFlow> {
        // A replay that ended goes as one always has, unless it stays on its last frame.
        if self
            .viewer
            .as_ref()
            .is_none_or(|v| self.ended() && !v.finished)
        {
            return None;
        }
        let now = Instant::now();
        while !paneled && let Some(c) = self.pending_viewer_controls.pop_front() {
            self.viewer_control(c);
            if self.front.as_ref().is_some_and(|f| f.panel.open) {
                return None;
            }
        }
        if !paneled && let Some(tick) = self.viewer.as_mut().and_then(|v| v.scrub.poll_settle(now))
        {
            self.viewer_control(viewer::Control::SeekTo(tick));
        }
        if !paneled
            && self.viewer.as_ref().is_some_and(|v| !v.plays())
            && self.bar_repaint_at.is_some_and(|t| now >= t)
        {
            self.bar_repaint_at = None;
            if let Some(s) = &self.shown {
                s.window.request_redraw();
            }
        }
        while let (Some(&(at, c)), Some(from)) = (self.script.front(), self.script_from)
            && from.checked_add(at).is_some_and(|due| now >= due)
        {
            self.script.pop_front();
            eprintln!("replay viewer: {c:?} (--viewer-script)");
            self.viewer_control(c);
        }
        if !paneled && self.pads_read.is_none_or(|t| now >= t + pad_nav::POLL) {
            self.pads_read = Some(now);
            let pads = self.inputs.read();
            for ev in self.viewer_pads.poll(&pads, now) {
                if let Some(c) = self.viewer_pads.apply(ev) {
                    self.viewer_control(c);
                    if self.front.as_ref().is_some_and(|f| f.panel.open) {
                        return None;
                    }
                }
            }
        }
        if self.viewer.as_ref()?.seek.is_some() {
            if self.seek_slice(now + viewer::SEEK_SLICE) {
                return Some(ControlFlow::WaitUntil(now + comm::WAIT_POLL));
            }
            return Some(ControlFlow::Poll);
        }
        if self.pending_step {
            if self.step_frame() {
                self.pending_step = false;
                if let Some(s) = &self.shown {
                    s.window.request_redraw();
                }
            } else {
                return Some(ControlFlow::WaitUntil(now + comm::WAIT_POLL));
            }
        }
        if paneled {
            return None;
        }
        let v = self.viewer.as_ref()?;
        let poll = now + pad_nav::POLL;
        if let Some(due) = v.rewinding {
            if now < due {
                return Some(ControlFlow::WaitUntil(due.min(poll)));
            }
            let (Some(v), Some(s)) = (&mut self.viewer, &mut self.session) else {
                return None;
            };
            let rewound = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                v.rewind_slice(s, self.ticks, now + viewer::SEEK_SLICE)
            })) {
                Ok(step) => step,
                Err(p) => {
                    self.record_stop(panic_text(&p), report::take_last());
                    return None;
                }
            };
            match rewound {
                viewer::RewindStep::Busy => return Some(ControlFlow::Poll),
                viewer::RewindStep::Frame(f) => {
                    self.ticks -= 1;
                    self.sync_ahead_playback();
                    if !f.draws.is_empty() {
                        self.draw_frame(&f.draws, now, None);
                    }
                    self.keep_still(f);
                }
                viewer::RewindStep::AtStart => {
                    return Some(ControlFlow::WaitUntil(poll));
                }
            }
            let period = match self.speed() {
                viewer::Speed::Fast => Duration::ZERO,
                sp => sp
                    .tick(Duration::from_secs_f64(1.0 / TICK_RATE))
                    .unwrap_or_default(),
            };
            let next = (due + period).max(now);
            if let Some(v) = &mut self.viewer {
                v.rewinding = Some(next);
            }
            return Some(ControlFlow::WaitUntil(next.min(poll)));
        }
        if v.paused {
            return Some(ControlFlow::WaitUntil(poll));
        }
        None
    }

    /// Runs the seek under way until it's done or `until`: the warm-up's frames drawn and not
    /// shown, the target's shown; done, the replay plays on or stays paused. Returns `true` when
    /// waiting on a live comm-file replay to write the next frame.
    fn seek_slice(&mut self, until: Instant) -> bool {
        loop {
            let (Some(v), Some(s)) = (&mut self.viewer, &mut self.session) else {
                return false;
            };
            if v.seek.is_none() {
                return false;
            }
            let step =
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| v.seek_step(s))) {
                    Ok(step) => step,
                    Err(p) => {
                        self.record_stop(panic_text(&p), report::take_last());
                        return false;
                    }
                };
            // A seek's start on Pokémon Stadium, and each stretch it draws, have the renderer
            // forget screens' copies first (`viewer::Screens`).
            let forget = v.take_forget();
            if let (false, Some(r)) = (forget.is_empty(), &mut self.renderer) {
                r.forget_images(&self.frames.space, &forget);
            }
            let Some(seek) = v.seek.or(v.sought) else {
                return false;
            };
            self.ticks = seek.at;
            match step {
                viewer::Step::Waiting => return true,
                viewer::Step::Quiet => {}
                viewer::Step::Warm(f) => {
                    self.unshown = true;
                    if !f.draws.is_empty() {
                        self.draw_frame(&f.draws, Instant::now(), None);
                    }
                    self.unshown = false;
                    if let Some(s) = &mut self.session {
                        s.recycle(f);
                    }
                }
                viewer::Step::Done(f) | viewer::Step::Ended(f) => {
                    if let Some(v) = &self.viewer {
                        eprintln!(
                            "replay viewer: at {} after a seek of {:.0} ms",
                            viewer::time_text(&v.position(self.ticks)),
                            seek.started.elapsed().as_secs_f64() * 1000.0
                        );
                    }
                    if !f.draws.is_empty() {
                        self.draw_frame(&f.draws, Instant::now(), None);
                    }
                    self.keep_still(f);
                    let plays = self.viewer.as_ref().is_some_and(viewer::Viewer::plays);
                    if plays && !self.panel_pauses() {
                        self.viewer_resume();
                    } else {
                        self.viewer_sound();
                        self.show_still_if_unchanged();
                    }
                    if self.panel_open() {
                        self.panel_was_paused = self.panel_pauses();
                    }
                    self.sync_ahead_playback();
                    if let Some(s) = &self.shown {
                        s.window.request_redraw();
                    }
                    return false;
                }
            }
            if Instant::now() >= until {
                // A long seek shows how far it's got.
                self.sync_ahead_playback();
                self.show_still_if_unchanged();
                return false;
            }
        }
    }

    /// The meter over the black window at `now`: a restore's, else a slow power-on's.
    fn meter(&self, now: Instant) -> Option<progress::View> {
        if let Some(r) = &self.restoring {
            return r.wait.view(now);
        }
        if let Some(f) = &self.first {
            return f.ahead.view(now);
        }
        let paneled = self.front.as_ref().is_some_and(|f| f.panel.open);
        ((self.booting.is_some() || self.pending_replay_boot.is_some())
            && !paneled
            && progress::shown(self.boot_started, now))
        .then(|| progress::View {
            what: text::Text::StartingMelee.get().to_owned(),
            fraction: None,
            cancelable: false,
        })
    }

    /// Restores the NKit image `r` on a thread of its own, the window showing how far it has
    /// come, then does what `then` says ([`App::restored`]).
    fn restore(&mut self, r: restore::Pending, then: Restored) {
        let file = r.file();
        let label = if r.is_verify_only() {
            restore::CHECKING.get()
        } else {
            restore::RESTORING.get()
        };
        let wait = progress::Wait::start(label, true, move |p| {
            r.run(|what, fraction| {
                p.say(what.get());
                p.set(fraction);
                if p.cancelled() {
                    std::ops::ControlFlow::Break(())
                } else {
                    std::ops::ControlFlow::Continue(())
                }
            })
        });
        self.restoring = Some(Restoring { wait, file, then });
        if let Some(s) = &self.shown {
            s.window.request_redraw();
        }
    }

    /// An NKit image's restore is done (`done`, why not: none when cancelled): Melee powers on
    /// with it, or the disc changes to it, confirmed first; one that didn't restore is said so.
    fn restored(&mut self, done: Result<(), Option<String>>, file: String, then: Restored) {
        let why = match done {
            Ok(()) => None,
            Err(None) => Some(restore::CANCELLED.get().to_owned()),
            Err(Some(why)) => Some(
                text::Text::CantPlay
                    .with(&[("file", &file), ("why", &settings::capitalized(&why))]),
            ),
        };
        match (then, why) {
            (Restored::PowerOn, None) => self.power_on(),
            // The panel says why, offering Change disc…; Restart Melee… says the image isn't
            // restored yet.
            (Restored::PowerOn, Some(why)) => self.halted(why, None),
            (Restored::ChangeDisc(disc), None) => {
                if let Some(f) = &mut self.front {
                    f.panel.open = true;
                    f.panel.confirm = Some(front::Confirm {
                        question: dialogs::change_disc_question(&disc),
                        yes: text::Text::ChangeAndRestart.get().to_owned(),
                        kind: front::ConfirmKind::ChangeDisc(disc),
                    });
                } else {
                    let parent = self
                        .shown
                        .as_ref()
                        .map(|s| std::sync::Arc::clone(&s.window));
                    if dialogs::confirm_for(
                        parent.as_deref(),
                        &dialogs::change_disc_question(&disc),
                        text::Text::ChangeAndRestart.get(),
                    ) {
                        settings::keep_disc(&disc);
                        self.change_disc(disc);
                    }
                }
            }
            (Restored::ChangeDisc(_), Some(why)) => {
                if let Some(f) = &mut self.front {
                    f.panel.message = Some(why);
                    f.panel.message_ok = false;
                }
            }
        }
        if let Some(s) = &self.shown {
            s.window.request_redraw();
        }
    }

    /// Changes the disc to the one at `disc`, kept already, and restarts Melee with it.
    fn change_disc(&mut self, disc: String) {
        self.args.disc = disc.clone();
        if let Some(f) = &mut self.front {
            f.panel.disc = disc;
        }
        self.restart(None);
    }

    /// Active save folder (`--saves DIR` when supplied, otherwise the default saves folder).
    fn save_dir(&self) -> std::path::PathBuf {
        self.args
            .saves
            .as_deref()
            .map_or_else(saves::dir, std::path::PathBuf::from)
    }

    /// Powers off and on again, the panel closed (a replay playing ends, and Melee set aside
    /// with it). If triggered from a direct replay launch, transitions cleanly into full front-end
    /// Melee mode.
    fn restart(&mut self, _said: Option<String>) {
        self.power_off();
        self.stopped = None;
        self.replay = None;
        self.args.replay = None;
        self.args.front = true;
        self.args.power_on = true;
        self.drop_aside();
        if let Some(f) = &mut self.front {
            f.panel.standalone_replay = false;
            f.panel.halted = false;
            f.panel.message = None;
            f.panel.stop = None;
            f.panel.look_at_save();
            f.panel.open = false;
            if let Some(warn) = f.panel.settings.keep() {
                f.panel.message = Some(warn);
                f.panel.message_ok = false;
            }
            let s = f.panel.settings.clone();
            self.displayed = None;
            self.apply(&s);
        }
        self.power_on();
    }
}

impl ApplicationHandler for App {
    fn new_events(&mut self, _event_loop: &ActiveEventLoop, cause: StartCause) {
        // How late the event loop's timed wake-ups come, for the precise wait's guard.
        if let StartCause::ResumeTimeReached {
            start,
            requested_resume,
        } = cause
        {
            self.guard.woke(requested_resume, start);
        }
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.shown.is_none() {
            let prev_backend = self.gpu.adapter.get_info().backend;
            let shown = match self.early_window.take() {
                Some(w) => present::Shown::with_window(&mut self.gpu, w),
                None => present::Shown::new(&mut self.gpu, event_loop, self.args.fullscreen),
            };
            if self.gpu.adapter.get_info().backend != prev_backend {
                self.watchdog = None;
                self.watchdog = present::start_watchdog(&self.gpu, present::saver().clone());
                progress::mark(&format!(
                    "the GPU switched ({})",
                    present::describe(&self.gpu.adapter)
                ));
            }
            // Sync the real window size right away (on Windows fullscreen launch, `early`
            // already consumed the initial `Resized` event before `App` took over the window).
            let inner = shown.window.inner_size();
            self.window_size = sync_window_size(self.window_size, (inner.width, inner.height));
            self.follow_scale();
            // Build all device-owned renderers/diagnostics only after `Shown` has finalized
            // `self.gpu` so a Vulkan -> DX12 surface fallback never leaves stale-device resources.
            self.init_device_state();
            if let Some(f) = &mut self.front {
                f.window = Some(ui::Window::new(&self.gpu, &shown));
            } else if self.first.is_some() || self.booting.is_some() {
                self.meter = Some(ui::Window::new(&self.gpu, &shown));
            }
            progress::mark("the window shown");
            self.surface_format = Some(shown.format());
            self.cursor.on_focus(shown.window.has_focus());
            self.canvas_click = viewer::CanvasClickGuard::new(shown.window.has_focus());
            if self.front.as_ref().is_some_and(|f| f.panel.open) {
                shown.window.request_redraw();
            }
            self.shown = Some(shown);
            self.start_clock();
            if self.args.latency_overlay {
                self.set_overlay_mode(latency::OverlayMode::Full);
            }
            if self.session.is_some() {
                self.start_pacing(self.pacing_mode());
            }
            self.sync_cursor(Instant::now());
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        // With `--probe-flash`, the probe's key is the flash's alone: nothing below sees it.
        if let (
            Some(p),
            WindowEvent::KeyboardInput {
                event:
                    KeyEvent {
                        physical_key: PhysicalKey::Code(code),
                        state,
                        ..
                    },
                ..
            },
        ) = (&mut self.probe, &event)
            && p.takes(
                *code,
                *state == ElementState::Pressed,
                self.ticks,
                self.delay.frames(),
            )
        {
            return;
        }
        if let WindowEvent::KeyboardInput {
            event:
                KeyEvent {
                    state: ElementState::Pressed,
                    ..
                },
            is_synthetic,
            ..
        } = &event
        {
            self.canvas_click.on_key_input(*is_synthetic);
        }
        // F11 and Alt+Enter toggle fullscreen, in Melee and with the settings open alike.
        if let WindowEvent::KeyboardInput {
            event:
                KeyEvent {
                    physical_key: PhysicalKey::Code(code),
                    state: ElementState::Pressed,
                    repeat: false,
                    ..
                },
            ..
        } = &event
            && (*code == KeyCode::F11 || (*code == KeyCode::Enter && self.alt))
        {
            self.toggle_fullscreen();
            return;
        }
        // F12 captures the next frame drawn (or the paused frame immediately), for a bug report.
        if let WindowEvent::KeyboardInput {
            event:
                KeyEvent {
                    physical_key: PhysicalKey::Code(KeyCode::F12),
                    state: ElementState::Pressed,
                    repeat: false,
                    ..
                },
            ..
        } = &event
        {
            if self.session.is_some() {
                let dir = capture::folder("");
                eprintln!("F12: queued capture to {}", dir.display());
                self.capture_next = Some(dir);
                let paused_panel = self.panel_pauses();
                let paused_viewer = self.viewer.as_ref().is_some_and(|v| !v.plays());
                if paused_panel || paused_viewer {
                    let saved = self.capture_still();
                    if paused_panel && let Some(f) = &mut self.front {
                        f.panel.message = Some(if saved {
                            self.capture_note.as_ref().map_or_else(
                                || "Captured frame for bug report".to_owned(),
                                |(t, _)| t.clone(),
                            )
                        } else {
                            "Capture queued for the next frame.".to_owned()
                        });
                        f.panel.message_ok = true;
                        if let Some(s) = &self.shown {
                            s.window.request_redraw();
                        }
                    }
                }
            }
            return;
        }
        // F3 shows or hides the latency overlay.
        if let WindowEvent::KeyboardInput {
            event:
                KeyEvent {
                    physical_key: PhysicalKey::Code(KeyCode::F3),
                    state: ElementState::Pressed,
                    repeat: false,
                    ..
                },
            ..
        } = &event
        {
            self.toggle_overlay();
            return;
        }
        let paneled = self.front.as_ref().is_some_and(|f| f.panel.open);
        // A replay's viewer keys, outside the panel (held keys repeat: a seek, a step).
        if !paneled
            && self.viewer.is_some()
            && let WindowEvent::KeyboardInput {
                event:
                    KeyEvent {
                        physical_key: PhysicalKey::Code(code),
                        state,
                        repeat,
                        ..
                    },
                ..
            } = &event
            && viewer::is_key(&key_name(*code))
        {
            let pressed = *state == ElementState::Pressed;
            if let Some(c) = viewer::key_control(&key_name(*code), pressed, *repeat) {
                let c = match c {
                    viewer::Control::Rewind(p) => self.viewer_pads.apply_key_rewind(p),
                    other => Some(other),
                };
                if let Some(c) = c {
                    self.viewer_control(c);
                }
            }
            return;
        }
        // While Rebind… runs, the keys are its, not the panel's (Enter doesn't press a button).
        let rebinding = (self.front.as_ref())
            .is_some_and(|f| f.panel.controllers.capturing().is_some())
            && matches!(event, WindowEvent::KeyboardInput { .. });
        // The panel takes the window's events, and so does a meter over the black window (its
        // Cancel, the window's size and scale).
        if (paneled || !self.has_session())
            && !rebinding
            && let (
                Some(Front {
                    window: Some(w), ..
                }),
                Some(shown),
            ) = (&mut self.front, &self.shown)
        {
            w.event(shown, &event);
        }
        if !paneled
            && self.has_session()
            && self.ext.wants_hud()
            && let (Some(hw), Some(shown)) = (&mut self.hud_window, &self.shown)
        {
            hw.event(shown, &event);
        }
        if let (Some(w), Some(shown)) = (&mut self.meter, &self.shown) {
            w.event(shown, &event);
        }
        match event {
            WindowEvent::CloseRequested => {
                self.save_open_panel_settings();
                self.quit = true;
                event_loop.exit();
            }
            WindowEvent::Resized(size) => {
                self.resized(size.width, size.height);
                self.update_refresh();
                let holding = self.hold.holds(Instant::now()) || self.loading.is_some();
                if (self.panel_pauses() || (paneled && holding))
                    && let Some(s) = &self.shown
                {
                    s.window.request_redraw();
                } else if !paneled && holding {
                    // The swap chain is new: the frame held through the load, at the new size.
                    self.show_again();
                } else if !paneled && self.viewer.as_ref().is_some_and(|v| !v.plays()) {
                    self.show_still();
                }
            }
            WindowEvent::Moved(_) | WindowEvent::ScaleFactorChanged { .. } => self.update_refresh(),
            WindowEvent::ModifiersChanged(m) => self.alt = m.state().alt_key(),
            WindowEvent::Focused(focused) => {
                let now = Instant::now();
                self.cursor.on_focus(focused);
                self.canvas_click.on_focus(focused);
                if focused {
                    self.update_refresh();
                } else {
                    // Alt+Tab or clicking away drops release events: clear Alt, held keyboard
                    // inputs, keyboard box-mode SOCD state, and any active replay-viewer rewind
                    // or seek-bar scrub.
                    self.alt = false;
                    self.inputs.release_keyboard();
                    self.pending_sample = None;
                    self.cancel_rewind();
                    if let Some(v) = &mut self.viewer {
                        v.cancel_scrub();
                        v.set_bar_hovered(false, now);
                    }
                    self.bar_input.clear();
                    self.bar_repaint_at = None;
                    self.bar_zero_repaints = 0;
                }
                self.sync_cursor(now);
            }
            WindowEvent::CursorEntered { .. } => {
                self.cursor.on_cursor_entered();
                self.sync_cursor(Instant::now());
            }
            WindowEvent::CursorLeft { .. } => {
                let now = Instant::now();
                self.cursor.on_cursor_left();
                if !paneled && self.viewer.is_some() && !self.args.hide_seekbar {
                    self.bar_input.on_cursor_left();
                    if let Some(v) = &mut self.viewer {
                        v.set_bar_hovered(false, now);
                        v.cancel_scrub();
                        if !v.plays()
                            && let Some(s) = &self.shown
                        {
                            s.window.request_redraw();
                        }
                    }
                }
                self.sync_cursor(now);
            }
            WindowEvent::CursorMoved { position, .. } => {
                let now = Instant::now();
                let (x, y) = (position.x as f32, position.y as f32);
                let moved = self.cursor.on_cursor_moved(x, y, now);
                if !paneled && self.viewer.is_some() && !self.args.hide_seekbar {
                    let hovered = self.cursor.bar_hovered();
                    self.bar_input.on_cursor_moved(x, y);
                    if let Some(v) = &mut self.viewer {
                        if moved {
                            v.show_bar_at(now);
                        }
                        v.set_bar_hovered(hovered, now);
                        if !v.plays()
                            && let Some(s) = &self.shown
                        {
                            s.window.request_redraw();
                        }
                    }
                }
                self.sync_cursor(now);
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let now = Instant::now();
                let pressed = state == ElementState::Pressed;
                self.cursor.on_mouse_input(pressed, now);
                if paneled && pressed && button == winit::event::MouseButton::Left {
                    self.canvas_click.on_bar_press();
                } else if !paneled
                    && self.viewer.is_some()
                    && button == winit::event::MouseButton::Left
                {
                    let on_bar = self.cursor.bar_hovered();
                    let bar_active = !self.args.hide_seekbar
                        && (self.cursor.bar_visible()
                            || self.viewer.as_ref().is_some_and(|v| v.scrub.is_dragging()));
                    if pressed {
                        if bar_active && on_bar {
                            self.canvas_click.on_bar_press();
                            self.bar_input.on_left_button(true);
                            if let Some(v) = &mut self.viewer {
                                v.show_bar_at(now);
                                if !v.plays()
                                    && let Some(s) = &self.shown
                                {
                                    s.window.request_redraw();
                                }
                            }
                        } else if !self.args.hide_seekbar
                            && self.canvas_click.on_left_press(
                                canvas_click_pause_enabled(
                                    self.click_video_to_pause,
                                    self.args.hide_seekbar,
                                ),
                                on_bar,
                            )
                        {
                            self.viewer_control(viewer::Control::PlayPause);
                        }
                    } else if !self.args.hide_seekbar {
                        self.bar_input.on_left_button(false);
                        if bar_active
                            && let Some(v) = &self.viewer
                            && !v.plays()
                            && let Some(s) = &self.shown
                        {
                            s.window.request_redraw();
                        }
                    }
                }
                self.sync_cursor(now);
            }
            WindowEvent::RedrawRequested if self.gpu.lost.lost() => {
                self.gpu_lost(event_loop);
            }
            WindowEvent::RedrawRequested
                if panel_needs_redraw_now(
                    self.panel_pauses(),
                    paneled,
                    self.stalled,
                    self.hold.holds(Instant::now()),
                    self.loading.is_some(),
                ) =>
            {
                self.redraw_panel(event_loop);
            }
            WindowEvent::RedrawRequested if !self.has_session() => {
                self.sync_surface_format();
                let wait = self.meter(Instant::now());
                if let (Some(w), Some(shown)) = (&mut self.meter, &mut self.shown) {
                    w.set_wait(wait.clone());
                    w.black(&self.gpu, shown);
                }
                if let (
                    Some(Front {
                        window: Some(w), ..
                    }),
                    Some(shown),
                ) = (&mut self.front, &mut self.shown)
                {
                    w.set_wait(wait);
                    w.black(&self.gpu, shown);
                    if w.take_cancel()
                        && let Some(r) = &self.restoring
                    {
                        r.wait.cancel();
                    }
                }
            }
            WindowEvent::RedrawRequested
                if !paneled && self.viewer.as_ref().is_some_and(|v| !v.plays()) =>
            {
                self.show_still();
            }
            WindowEvent::RedrawRequested
                if !paneled && (self.hold.holds(Instant::now()) || self.loading.is_some()) =>
            {
                self.show_again();
            }
            WindowEvent::RedrawRequested if !paneled && self.stalled && self.ext.wants_hud() => {
                self.redraw_stalled_hud();
            }
            WindowEvent::DroppedFile(path) => {
                if recordings::is_replay(&path) {
                    self.open_dropped_replay(path);
                }
            }
            WindowEvent::KeyboardInput {
                event:
                    KeyEvent {
                        physical_key: PhysicalKey::Code(code),
                        state,
                        repeat: false,
                        ..
                    },
                ..
            } => {
                if code == KeyCode::Escape
                    && state == ElementState::Pressed
                    && let Some(r) = &self.restoring
                {
                    // Escape cancels a restore, as its meter's Cancel does.
                    r.wait.cancel();
                    return;
                }
                if code == KeyCode::Escape && state == ElementState::Pressed {
                    // Escape opens the settings panel over the console, and closes it again (a
                    // drop-down or in-panel confirmation open in it closes first); without the
                    // panel, it quits.
                    match &mut self.front {
                        // While Rebind… runs, it skips the input asked for.
                        Some(f) if f.panel.open && f.panel.controllers.capturing().is_some() => {
                            f.panel.controllers.skip();
                        }
                        Some(f) if f.panel.open && f.panel.confirm.is_some() => {
                            f.panel.dismiss_confirm();
                            if let Some(s) = &self.shown {
                                s.window.request_redraw();
                            }
                        }
                        Some(f) if f.panel.open => {
                            let popup = f.window.as_ref().is_some_and(ui::Window::popup_open);
                            if !popup && !f.panel.halted {
                                self.close_panel();
                            }
                        }
                        Some(_) => self.open_panel(),
                        None => {
                            self.quit = true;
                            event_loop.exit();
                        }
                    }
                    return;
                }
                // The panel's key presses aren't the keyboard controller's (while Rebind… reads
                // the keyboard, they're its); releases always are, so no key stays held.
                let pressed = state == ElementState::Pressed;
                let name = key_name(code);
                if paneled && pressed {
                    if let Some(f) = &mut self.front {
                        f.panel.controllers.key(&name);
                    }
                } else if self.hud_wants_keyboard && pressed {
                    // Key presses consumed by an active HUD input widget stay out of Melee's
                    // keyboard controller; releases still pass through so no key sticks held.
                } else {
                    self.inputs.key(&name, pressed);
                }
            }
            _ => {}
        }
    }

    /// The event loop is ending: the window's presentation feedback goes now, while winit's
    /// display connection (Wayland's, which its objects live on) still does; the window and the
    /// rest go after `run_app` returns.
    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        if let Some(f) = &mut self.front {
            let adapter = self.inputs.adapter.as_deref();
            f.panel.phob.take_all_calibrations(adapter);
            f.panel.phob.flush_pending_saves_now(adapter);
        }
        self.drain_loading();
        end_feedback(&mut self.shown);
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.quit {
            return;
        }
        if let Some(f) = &mut self.front {
            let adapter = self.inputs.adapter.as_deref();
            f.panel.phob.take_all_calibrations(adapter);
            f.panel.phob.flush_pending_saves(adapter);
        }
        if self.lose_at.is_some_and(|t| self.ticks >= t) {
            self.lose_at = None;
            eprintln!("the GPU lost on purpose at tick {}", self.ticks);
            self.gpu.lost.lose(&self.gpu.device);
        }
        if let Some((op, t)) = self.hang_at
            && self.ticks >= t
        {
            self.hang_at = None;
            eprintln!("arming GPU hang in {} at tick {}", op.name(), self.ticks);
            melee_gpu::lost::hang_next(op);
        }
        if self.gpu.lost.lost() {
            self.gpu_lost(event_loop);
            return;
        }
        if std::mem::take(&mut self.leave_asked) {
            if self.replay.is_some() {
                self.end_replay(None, event_loop);
                if self.quit {
                    return;
                }
            } else if self.front.is_none() {
                self.quit = true;
                event_loop.exit();
                return;
            }
        }
        // The power-on's console, once its boot ran. Its renderer's transforms may still be
        // being made (on a cold first run they take longer than the boot): its first frames are
        // built on the CPU meanwhile rather than wait (`melee_gpu::Renderer::cpu_frame`).
        self.reap_retired_boots();
        if self.booting.is_none()
            && self.retired_boots.len() < 2
            && let Some(path) = self.pending_replay_boot.take()
        {
            self.spawn_replay_boot(path);
        }
        if self.booting.as_ref().is_some_and(BootJob::is_finished) {
            let r = (self.booting.take().expect("the power-on").join())
                .unwrap_or_else(|p| Err((format!("Melee stopped: {}", panic_text(&p)), None)));
            match r {
                Ok(s) if self.replay.is_some() => self.replay_loaded(s),
                Ok(s) => self.powered_on(s),
                Err((e, stop)) if self.replay.is_some() => {
                    if stop.is_some() {
                        self.last_stop = stop;
                    }
                    self.end_replay(
                        Some(text::Text::ReplayFailed.with(&[("error", &e)])),
                        event_loop,
                    );
                }
                Err((e, stop)) if self.front.is_some() => {
                    eprintln!("{e}");
                    self.halted(e, stop);
                }
                Err((e, _)) => {
                    console::fatal(&e);
                    self.failed = true;
                    self.quit = true;
                    event_loop.exit();
                    return;
                }
            }
        }
        // A command line's match, once its first frames' wait is done.
        let ready = self
            .shown
            .as_ref()
            .and(self.first.as_ref())
            .map(|f| f.ahead.take());
        match ready {
            Some(ahead::Take::Ready(renderer)) => {
                let First { ahead, session } = self.first.take().expect("the first frames' wait");
                self.ahead = Some(ahead);
                self.renderer = Some(gpu_for(*renderer, self.one_thread, self.fast));
                self.session = Some(session);
                self.meter = None;
                // What the controllers did meanwhile doesn't reach the game, nor the viewer; its
                // script's seconds count from the first frame.
                let pads = self.inputs.read();
                self.viewer_pads.reset(&pads);
                self.start_script();
                self.start_clock();
                self.start_pacing(self.pacing_mode());
                self.sync_ahead_playback();
            }
            Some(ahead::Take::Failed) => {
                eprintln!(
                    "draw-ahead thread exited without returning the renderer; falling back to a fresh renderer"
                );
                let First { ahead, session } = self.first.take().expect("the first frames' wait");
                drop(ahead);
                let renderer = pipelines::renderer(&self.gpu, self.scale, self.msaa, self.aspect);
                self.renderer = Some(gpu_for(renderer, self.one_thread, self.fast));
                self.session = Some(session);
                self.meter = None;
                let pads = self.inputs.read();
                self.viewer_pads.reset(&pads);
                self.start_script();
                self.start_clock();
                self.start_pacing(self.pacing_mode());
            }
            Some(ahead::Take::Waiting) | None => {}
        }
        if self.restoring.as_ref().is_some_and(|r| r.wait.done()) {
            let r = self.restoring.take().expect("the restore");
            let done = r.wait.join();
            self.restored(done, r.file, r.then);
        }
        let panel_asked = self.panel_asked();
        let ext_open = std::mem::take(&mut self.ext_open_panel);
        if panel_asked || ext_open {
            if let Some(p) = self.session.as_mut().and_then(|s| s.console.as_mut()) {
                p.hooks.asked = false;
            }
            if let (Some(tab), Some(f)) = (self.ext_open_tab.take(), self.front.as_mut()) {
                f.panel.tab = front::Tab::Extension(tab);
            }
            self.open_panel();
        }
        // A comm file's replay that ended: what the file names next plays.
        if self.comm_next() {
            event_loop.set_control_flow(ControlFlow::Poll);
            return;
        }
        self.sync_cursor(Instant::now());
        if std::mem::take(&mut self.panel_settings_dirty) {
            self.apply_live_panel_settings();
        }
        while let Some(action) = self.pending_panel_actions.pop_front() {
            self.act(action, event_loop);
            if self.quit {
                return;
            }
        }
        // Poll any background renderer rebuild unconditionally so closing unpaused Settings
        // still picks up the rebuilt renderer once ready without stalling gameplay, and a
        // rebuild completing while paused immediately redraws the preview and clears the meter.
        if self.rebuild.busy() {
            self.follow_kind(false);
            if !self.rebuild.busy() && self.panel_open() {
                if self.panel_pauses()
                    || self.viewer.as_ref().is_some_and(|v| v.paused || v.finished)
                {
                    self.show_redrawn();
                }
                if let Some(s) = &self.shown {
                    s.window.request_redraw();
                }
            }
        }
        // While Settings is open and unpaused, poll controller navigation alongside live gameplay;
        // likewise when the interactive HUD owns controller focus.
        self.sync_hud_pad_handoff();
        if self.panel_open() && !self.panel_pauses() {
            let now = Instant::now();
            if now >= self.last_panel_poll + pad_nav::POLL {
                self.last_panel_poll = now;
                self.poll_pads(event_loop);
                if self.quit {
                    return;
                }
            }
        } else if !self.panel_open() && self.ext.wants_hud() && self.ext.hud_takes_pad() {
            let now = Instant::now();
            if now >= self.last_panel_poll + pad_nav::POLL {
                self.last_panel_poll = now;
                self.poll_hud_pads();
            }
        }
        let paneled = self.panel_open();
        // A replay's viewer: its controllers read, a seek's slice or a rewind's step run; while
        // it doesn't play on the clock, the loop waits on it.
        if let Some(flow) = self.run_viewer(paneled) {
            let now = Instant::now();
            let flow = self.clamp_cursor_wait(flow, now);
            let flow = self.clamp_surface_retry(flow, now);
            event_loop.set_control_flow(flow);
            return;
        }
        // A controller's Start may have opened the panel.
        let paneled = self.panel_open();
        let paused_by_panel = self.panel_pauses();
        let fast = self
            .viewer
            .as_ref()
            .is_some_and(|v| v.speed == viewer::Speed::Fast);
        if self.session.is_some() && !paused_by_panel && fast {
            // As fast as it draws: a tick and its frame, then the next (without blocking or
            // terminating early while waiting on a live comm-file replay to grow).
            if !self.ended() {
                let now = Instant::now();
                if let Some(s) = &mut self.session
                    && !s.comm_wait_ready(now)
                {
                    event_loop.set_control_flow(
                        self.clamp_cursor_wait(ControlFlow::WaitUntil(now + comm::WAIT_POLL), now),
                    );
                    return;
                }
                self.run_tick(
                    jit::Plan {
                        start: now,
                        due: now,
                        target: None,
                        render: true,
                    },
                    false,
                );
            }
            if std::mem::take(&mut self.panel_settings_dirty) {
                self.apply_live_panel_settings();
            }
            while let Some(action) = self.pending_panel_actions.pop_front() {
                self.act(action, event_loop);
                if self.quit {
                    return;
                }
            }
            if !self.ended() && !self.panel_pauses() {
                event_loop.set_control_flow(ControlFlow::Poll);
                return;
            }
        }
        if self.has_session() && !paused_by_panel && !fast {
            // Ticks and frames that are due run; the event loop sleeps until shortly before the
            // next (it wakes for window events too), and a precise wait takes it the rest of the
            // way. The fixed timer only sleeps.
            let turn_start = Instant::now();
            let mut turn_ticks = 0u32;
            const MAX_TICKS_PER_TURN: u32 = 4;
            const MAX_TURN_BUDGET: Duration = Duration::from_millis(50);
            for _ in 0..32 {
                let (next_tick, mut yielded) = self.run_due(&mut turn_ticks, turn_start);
                if self.ended()
                    || self.panel_asked()
                    || !self.pending_panel_actions.is_empty()
                    || !self.pending_viewer_controls.is_empty()
                    || self.panel_settings_dirty
                    || self.panel_pauses()
                {
                    break;
                }
                let allow_tick = !yielded
                    && turn_ticks < MAX_TICKS_PER_TURN
                    && turn_start.elapsed() < MAX_TURN_BUDGET;
                let (next_frame, ticked) = self.draw_due(allow_tick, &mut turn_ticks);
                if ticked
                    && (turn_ticks >= MAX_TICKS_PER_TURN || turn_start.elapsed() >= MAX_TURN_BUDGET)
                {
                    yielded = true;
                }
                if !self.panel_open()
                    && let Some(tick) = self
                        .viewer
                        .as_mut()
                        .and_then(|v| v.scrub.poll_settle(Instant::now()))
                {
                    self.pending_viewer_controls
                        .push_back(viewer::Control::SeekTo(tick));
                }
                let next = next_frame.map_or(next_tick, |f| f.min(next_tick));
                if yielded
                    || !self.pending_panel_actions.is_empty()
                    || !self.pending_viewer_controls.is_empty()
                    || self.panel_settings_dirty
                    || self.panel_pauses()
                {
                    break;
                }
                let hud_pad_active =
                    !self.panel_open() && self.ext.wants_hud() && self.ext.hud_takes_pad();
                if (self.panel_open() || hud_pad_active)
                    && Instant::now() >= self.last_panel_poll + pad_nav::POLL
                {
                    break;
                }
                // A frame held through a scene's load shows when the load's length has passed.
                let next = self.hold.until().map_or(next, |h| h.min(next));
                // Keep controller nav responsive at 125 Hz while Settings or interactive HUD owns
                // controller focus.
                let next = if self.panel_open() || hud_pad_active {
                    next.min(self.last_panel_poll + pad_nav::POLL)
                } else {
                    next
                };
                if self.loading.is_some() {
                    event_loop.set_control_flow(ControlFlow::WaitUntil(next));
                    return;
                }
                if self.policy == Some(jit::Policy::Timer) {
                    event_loop.set_control_flow(
                        self.clamp_cursor_wait(ControlFlow::WaitUntil(next), Instant::now()),
                    );
                    return;
                }
                let guard = self.guard.get();
                if next > Instant::now() + guard {
                    event_loop.set_control_flow(
                        self.clamp_cursor_wait(
                            ControlFlow::WaitUntil(next - guard),
                            Instant::now(),
                        ),
                    );
                    return;
                }
                timing::sleep_until(next);
            }
            if std::mem::take(&mut self.panel_settings_dirty) {
                self.apply_live_panel_settings();
            }
            while let Some(action) = self.pending_panel_actions.pop_front() {
                self.act(action, event_loop);
                if self.quit {
                    return;
                }
            }
            while !self.panel_open()
                && let Some(c) = self.pending_viewer_controls.pop_front()
            {
                self.viewer_control(c);
            }
            if !self.ended() && !self.panel_pauses() {
                event_loop.set_control_flow(ControlFlow::Poll);
                return;
            }
        }
        // A replay that reached its own end (not a stop, nor `--ticks`) stays on its last frame,
        // paused, the viewer's controls working from there.
        if self.session.is_some()
            && self.ended()
            && self.stopped.is_none()
            && self.max_ticks.is_none_or(|n| self.ticks < n)
            && let Some(v) = &mut self.viewer
            && !v.finished
        {
            v.finish();
            v.show_bar();
            eprintln!("the replay ended: it stays on its last frame");
            self.viewer_hold(true);
            if self.panel_open() {
                self.panel_was_paused = self.panel_pauses();
            }
            self.sync_ahead_playback();
            self.show_still_if_unchanged();
            if self.panel_open()
                && let Some(s) = &self.shown
            {
                s.window.request_redraw();
            }
        }
        if self.viewer.as_ref().is_some_and(|v| v.finished) && !paneled {
            let now = Instant::now();
            let flow = self.clamp_cursor_wait(ControlFlow::WaitUntil(now + pad_nav::POLL), now);
            let flow = self.clamp_surface_retry(flow, now);
            event_loop.set_control_flow(flow);
            return;
        }
        if self.session.is_some() && !self.panel_pauses() && self.ended() {
            if self.replay.is_some() {
                // Melee comes back, the panel over it, saying why the replay stopped; the
                // stop is kept for a bug report.
                let stop = self.stopped.take();
                let why =
                    (stop.as_ref()).map(|s| text::Text::MeleeStoppedWhy.with(&[("why", &s.why)]));
                if stop.is_some() {
                    self.last_stop = stop;
                }
                self.end_replay(why, event_loop);
            } else if self.front.is_none() {
                eprintln!("the match ended");
                self.quit = true;
                event_loop.exit();
                return;
            } else {
                let stop = self.stopped.take();
                self.power_off();
                self.halted(text::Text::MeleeStopped.get().to_owned(), stop);
            }
        }
        // A wait's meter draws while it shows.
        let now = Instant::now();
        if now >= self.meter_drawn + progress::FRAME
            && (self.restoring.is_some()
                || self.meter(now).is_some()
                || self.rebuild.busy()
                || present::preset_loading_since().is_some())
            && let Some(s) = &self.shown
        {
            self.meter_drawn = now;
            s.window.request_redraw();
        }
        if self.restoring.is_some() && !paneled {
            event_loop.set_control_flow(ControlFlow::WaitUntil(now + progress::FRAME));
            return;
        }
        if self.booting.is_some() || self.pending_replay_boot.is_some() || self.first.is_some() {
            // Keep controller navigation and egui repaint deadlines (such as Rebind sampling and
            // timeouts) responsive while Settings is open during a replay boot.
            let mut wait_until = Instant::now() + Duration::from_millis(10);
            if self.front.as_ref().is_some_and(|f| f.panel.open) {
                self.poll_pads(event_loop);
                let now = Instant::now();
                if let Some(w) = self.front.as_mut().and_then(|f| f.window.as_mut())
                    && let Some(t) = w.repaint_at
                {
                    if t <= now {
                        w.repaint_at = None;
                        if let Some(s) = &self.shown {
                            s.window.request_redraw();
                        }
                    } else {
                        wait_until = wait_until.min(t);
                    }
                }
            }
            // The window stays black while the console powers on, or a command line's match
            // waits for its first frames, with a meter when that's slow.
            event_loop.set_control_flow(ControlFlow::WaitUntil(wait_until));
            return;
        }
        // The panel: woken by events, when egui asked for its next frame, and to read the
        // controllers.
        let paneled = self.front.as_ref().is_some_and(|f| f.panel.open);
        if paneled && self.panel_pauses() && self.loading.is_some() {
            self.poll_loading_paused();
        }
        if paneled && self.rebuild.busy() {
            // A renderer made anew comes in once it's made, and the paused frame is drawn with it.
            self.follow_kind(false);
            if !self.rebuild.busy() {
                self.show_redrawn();
                if let Some(s) = &self.shown {
                    s.window.request_redraw();
                }
            }
        }
        if paneled {
            if self
                .front
                .as_ref()
                .is_some_and(|f| f.panel.take_scan_ready())
                && let Some(s) = &self.shown
            {
                s.window.request_redraw();
            }
            self.poll_pads(event_loop);
            if !self.front.as_ref().is_some_and(|f| f.panel.open) {
                // Closed from a controller: the ticks go on at once.
                event_loop.set_control_flow(ControlFlow::Poll);
                return;
            }
        }
        let now = Instant::now();
        let poll = now + pad_nav::POLL;
        let flow = match self.front.as_mut().and_then(|f| f.window.as_mut()) {
            Some(w) if paneled => {
                if w.repaint_at.is_none() && fonts::loading() {
                    w.repaint_at = Some(now + Duration::from_millis(50));
                }
                match w.repaint_at {
                    Some(t) if t <= now => {
                        w.repaint_at = None;
                        if let Some(s) = &self.shown {
                            s.window.request_redraw();
                        }
                        ControlFlow::WaitUntil(poll)
                    }
                    Some(t) => ControlFlow::WaitUntil(t.min(poll)),
                    None => ControlFlow::WaitUntil(poll),
                }
            }
            _ => ControlFlow::Wait,
        };
        let flow = self.clamp_surface_retry(flow, now);
        event_loop.set_control_flow(flow);
    }
}

/// Maximum lateness past `plan.start` for which pre-simulation NVIDIA Reflex sleep still runs.
/// Normal on-time wakeups land within a fraction of a millisecond of `plan.start`; late ticks
/// skip Reflex sleep so they never fall further behind Melee's 60 Hz clock.
const REFLEX_LATE_TOLERANCE: Duration = Duration::from_millis(1);

/// Whether pre-simulation NVIDIA Reflex sleep should run before this tick.
///
/// Only runs on the first live tick of a turn when the tick is on time, will render, and has not
/// already pre-sampled input for sub-frame sim delay.
fn should_reflex_sleep(
    live_reflex: bool,
    first_tick_of_turn: bool,
    plan: jit::Plan,
    now: Instant,
    presampled: bool,
) -> bool {
    live_reflex
        && first_tick_of_turn
        && plan.render
        && !presampled
        && now.saturating_duration_since(plan.start) <= REFLEX_LATE_TOLERANCE
}

/// Non-blocking boot warning text combining modified-disc and unrecognized-replay-code notices.
fn boot_notice(modified_disc: bool, replay_code_warning: Option<&str>) -> Option<String> {
    match (modified_disc, replay_code_warning) {
        (true, Some(w)) => Some(format!("Modified disc image; {w}")),
        (true, None) => Some(
            "Modified disc image — gameplay or assets may differ from retail NTSC 1.02".to_owned(),
        ),
        (false, Some(w)) => Some(w.to_owned()),
        (false, None) => None,
    }
}

/// Host rumble motor targets sent to physical controllers: suppressed whenever the settings
/// overlay is open or a replay is playing (matching Slippi Playback's silent-controller default).
fn host_rumble(motors: [bool; 4], panel_open: bool, replay: bool) -> [bool; 4] {
    if panel_open || replay {
        [false; 4]
    } else {
        motors
    }
}

/// Whether an open settings panel pauses the simulation loop.
fn panel_should_pause(
    panel_open: bool,
    pause_on_settings: bool,
    halted: bool,
    viewer_playing: Option<bool>,
    has_session: bool,
    booting: bool,
    restoring: bool,
) -> bool {
    if !panel_open {
        return false;
    }
    pause_on_settings
        || halted
        || viewer_playing == Some(false)
        || !has_session
        || booting
        || restoring
}

/// Returns `(shown_paused, close_on_play)` for the Recordings tab's Pause/Play button:
/// `shown_paused` is true whenever the replay is effectively paused (either explicitly or because
/// `pause_on_settings` / halt freezes playback), and `close_on_play` closes the panel on Play
/// only when `pause_on_settings` was holding playback paused and the replay can now play.
fn panel_viewer_state(
    viewer_paused: bool,
    viewer_playing: bool,
    panel_open: bool,
    pause_on_settings: bool,
    halted: bool,
) -> (bool, bool) {
    let shown_paused = viewer_paused || (panel_open && (pause_on_settings || halted));
    let close_on_play = pause_on_settings && viewer_playing;
    (shown_paused, close_on_play)
}

/// What a power-on runs with: the command line's `args`, with the panel's `settings` (when
/// there's a panel) for what a session records and the ruleset it runs. When `has_tick_ext` is
/// `true`, legacy non-rollback `.inputs` and `.slp` recorders are disabled so a rollback-driving
/// extension cannot corrupt single-timeline legacy recordings.
fn power_on_args(
    args: &Args,
    settings: Option<&front::Settings>,
    disc_speed_edited: bool,
    has_tick_ext: bool,
) -> Args {
    let mut args = args.clone();
    args.replay = None;
    args.power_on = true;
    if let Some(s) = settings {
        args.session_record = s.record_sessions;
        args.debug_level = s.debug_level;
        args.record = s.record;
        args.replays = Some(s.replays.clone()).filter(|d| !d.is_empty());
        args.compress_replays = s.compress_replays;
        args.ruleset = s.ruleset;
        args.slippi_save = s.slippi_save;
        args.disc_speed = Some(front::next_boot_disc_speed(
            s.disc_speed,
            args.cli_disc_speed,
            disc_speed_edited,
        ));
    }
    if has_tick_ext {
        args.session_record = false;
        args.record_session = None;
        args.record = false;
    }
    args
}

/// Powers the console on with `args` on a thread of its own ([`App::power_on`]), reusing an
/// already-opened [`Disc`] when provided.
fn boot(args: Args, disc: Option<Disc>) -> std::thread::JoinHandle<Booted> {
    progress::mark("power on");
    std::thread::Builder::new()
        .stack_size(GAME_STACK)
        .spawn(move || {
            let _fp = ResetFpMode;
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                Session::open_with_disc(&args, disc)
            }));
            // A boot that stopped panicked on this thread; a disc that can't be read didn't.
            let stop = report::take_last();
            match r {
                Ok(Ok(s)) => Ok(s),
                Ok(Err(e)) => Err((e, stop)),
                Err(p) => {
                    let why = panic_text(&p);
                    let at = stop.and_then(|s| s.at);
                    Err((
                        format!("Melee stopped: {why}"),
                        Some(report::Stop { why, at }),
                    ))
                }
            }
        })
        .expect("the power-on's thread")
}

/// A background thread handle that joins on drop unless explicitly taken, preventing detached
/// startup threads (GPU driver init, disc boot) from racing process `exit()` on early error or
/// cancel paths.
struct JoinOnDrop<T>(Option<std::thread::JoinHandle<T>>);

impl<T> JoinOnDrop<T> {
    fn new(handle: std::thread::JoinHandle<T>) -> Self {
        Self(Some(handle))
    }

    fn take_handle(mut self) -> std::thread::JoinHandle<T> {
        self.0.take().expect("JoinOnDrop handle already taken")
    }
}

impl<T> Drop for JoinOnDrop<T> {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            let _ = handle.join();
        }
    }
}

/// The GPU, started on a thread of its own as the player starts: it takes about a second, which
/// the launch's dialogs and Melee's boot hide.
type GpuStart = JoinOnDrop<present::Gpu>;

/// Starts the GPU ([`GpuStart`]).
fn start_gpu() -> GpuStart {
    JoinOnDrop::new(
        std::thread::Builder::new()
            .name("melee-hd gpu start".into())
            .spawn(present::Gpu::new)
            .expect("the GPU's start thread"),
    )
}

/// The GPU's side of the frames: the renderer on threads of its own (each frame done before
/// it's presented), or on this one with `--one-thread`.
/// Saves the pipelines of the menus' renderer `handoff` set aside, if a live match drew, and
/// lets it go: quitting during a Slippi live match saves the menus' pipelines as the match's.
fn save_menus(handoff: handoff::Handoff<Option<Gpu>>, is_lost: impl Fn() -> bool) {
    if let Some(Some(g)) = handoff.into_menus() {
        let raw = g.into_renderer();
        let lost = is_lost();
        pipelines::save_lists_with_prune(&raw, !lost);
        let _teardown = lost.then(|| melee_gpu::lost::guard(melee_gpu::lost::Op::GpuDrop));
        drop(raw);
    }
}

/// A renderer made anew (`r`, the fast one when `fast`) in place of `old` mid-session, for a
/// change of Antialiasing or the renderer: it goes on from the GX registers the frames before
/// set, which a frame's stream sets only as they change (`melee_gx::State::registers_from`;
/// without them the frames after drew black). Shares `old`'s transforms when `r` has not yet
/// started building its own, warms `r`, and saves `old`'s pipeline lists.
fn renew(
    old: Option<Gpu>,
    mut r: melee_gpu::Renderer,
    one_thread: bool,
    fast: bool,
    is_lost: impl Fn() -> bool,
) -> (Gpu, Option<String>) {
    let mut old_state = None;
    let said = old.and_then(|o| {
        let mut s = melee_gx::State::new();
        s.registers_from(&o.state);
        old_state = Some(s);
        let mut old_r = o.into_renderer();
        r.share_efb_copies(&mut old_r);
        if fast {
            r.share_transforms(&mut old_r);
        }
        pipelines::save_lists_with_prune(&old_r, !is_lost())
    });
    let mut g = gpu_for(r, one_thread, fast);
    if let Some(state) = &old_state {
        g.state.registers_from(state);
    }
    (g, said)
}

/// Ends the window's presentation feedback, if there's a window.
fn end_feedback(shown: &mut Option<present::Shown>) {
    if let Some(s) = shown {
        s.end_feedback();
    }
}

/// What the overlay says of the display: its rate (the refreshes' period where they're known,
/// else the monitor's) and whether it's variable-refresh as measured.
fn display_text(grid: Option<jit::Grid>, monitor_hz: Option<u32>, vrr: &feedback::Vrr) -> String {
    let hz = grid.map_or_else(
        || monitor_hz.map_or(60.0, |m| f64::from(m) / 1000.0),
        |g| 1.0 / g.period.as_secs_f64(),
    );
    format!("display {hz:.2} Hz, {}", vrr.describe())
}

/// Updates the tracked window size with `inner` when both dimensions are non-zero (minimized
/// windows report 0x0 on Windows and should keep the last non-zero size).
fn sync_window_size(current: (u32, u32), inner: (u32, u32)) -> (u32, u32) {
    if inner.0 > 0 && inner.1 > 0 {
        inner
    } else {
        current
    }
}

/// Whether a command-line replay launch is an interactive viewing session (double-clicking a
/// `.slp`/`.slpz` or running `--replay FILE` without automation/comm/bench/batch/dump flags), so
/// it loads saved user settings and attaches the Esc settings/pause panel.
fn is_interactive_replay(args: &Args) -> bool {
    !args.front
        && args.replay.is_some()
        && args.comm.is_none()
        && args.bench.is_none()
        && args.viewer_script.is_empty()
        && args.shot.is_none()
        && args.ticks.is_none()
        && args.perf_report.is_none()
        && !args.batch
        && args.output_dir.is_none()
        && args.output_base.is_none()
        && !args.hidden
}

/// Whether canvas click-to-pause is active (requires both the setting and a visible seekbar, so
/// `--hide-seekbar` suppresses interactive canvas click-to-pause along with the bar).
fn canvas_click_pause_enabled(click_video_to_pause: bool, hide_seekbar: bool) -> bool {
    click_video_to_pause && !hide_seekbar
}

/// Routes an initial replay-open failure on an interactive direct replay launch to the halted
/// Recordings recovery panel so the user sees the error and can pick another replay or quit.
fn apply_initial_replay_error(panel: &mut front::Panel, error: &str) {
    panel.tab = front::Tab::Recordings;
    panel.standalone_replay = true;
    panel.message = Some(text::Text::ReplayFailed.with(&[("error", &error)]));
    panel.message_ok = false;
    panel.halted = true;
    panel.open = true;
}

/// The player, with the NKit image the player said yes to restoring, if any ([`restore`]), which
/// is restored in the window before Melee powers on, the GPU if it was started already, and the
/// disc if already opened during the NKit check.
fn run_inner(
    args: Args,
    restore: Option<restore::Pending>,
    gpu: Option<GpuStart>,
    mut opened_disc: Option<Disc>,
    mut ext: Box<dyn ext::Extension>,
) -> ExitCode {
    ext.init(settings::folder());
    if let Some(path) = &args.settings_shot {
        let gpu = present::Gpu::new();
        let _watchdog = present::start_watchdog(&gpu, present::saver().clone());
        let save_dir = args
            .saves
            .as_deref()
            .map_or_else(saves::dir, std::path::PathBuf::from);
        let mut panel =
            front::Panel::new_with_saves_dir(settings_of(&args), args.disc.clone(), save_dir);
        panel.open = true;
        panel.tab = args.settings_tab;
        // Kept open while the panel is drawn: dropped, it closes the adapter.
        let mut inputs = None;
        if panel.tab == front::Tab::Controllers {
            let inputs = inputs.insert(Inputs::new(args.adapter));
            // The adapter's controllers and its polling rate, once it has reported for a
            // second (three seconds at most, for one that doesn't open).
            if let Some(a) = &inputs.adapter {
                let until = Instant::now() + Duration::from_secs(3);
                let mut since: Option<Instant> = None;
                while Instant::now() < until
                    && since.is_none_or(|t| t.elapsed() < Duration::from_millis(1100))
                {
                    if since.is_none() && a.report_time().is_some() {
                        since = Some(Instant::now());
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
            panel.controllers.devices = inputs.look(&panel.settings.controllers);
            panel.controllers.adapter.clone_from(&inputs.adapter);
        }
        // The meter over the panel as Change disc… restores an NKit image.
        let wait = args.shot_wait.map(|f| {
            let what = if f < restore::WRITING_SHARE {
                restore::RESTORING
            } else {
                restore::CHECKING
            };
            progress::View {
                what: what.get().to_owned(),
                fraction: Some(f),
                cancelable: true,
            }
        });
        if let Some(op) = std::env::var("MELEE_HANG_GPU_AT").ok().and_then(|v| {
            let op = v.split_once(':').map_or(v.as_str(), |(op, _)| op);
            melee_gpu::lost::Op::parse(op)
        }) {
            melee_gpu::lost::hang_next(op);
        }
        let shot = ui::shot_with_ext(
            &gpu,
            &mut panel,
            wait,
            None,
            args.size,
            std::path::Path::new(path),
            &mut *ext,
        );
        drop(inputs);
        return match shot {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                console::fatal(&format!("{path}: {e}"));
                ExitCode::FAILURE
            }
        };
    }
    sound::set_output(melee_audio::OutputOptions {
        exclusive: args.audio_exclusive,
        asio: args.audio_asio,
        device: None,
    });
    present::set_present(args.present);
    present::set_reflex(args.reflex);
    present::set_scanned(args.flicker_scan);
    present::set_filters(args.anisotropy, args.filters.clone());
    if let Some(ticks) = args.bench {
        return cli::bench(&args, ticks);
    }
    if args.comm.is_some() && args.hidden {
        return dolphin::run(&args);
    }
    let _priority = priority::boost_game_thread();
    // Interactive replay launches (double-clicking a `.slp`/`.slpz` or running `--replay FILE`
    // without automation/comm/bench flags) load the user's saved settings and attach the Esc
    // settings/pause panel on the Replays tab so settings and match stats are available live.
    let interactive_replay = is_interactive_replay(&args);
    let has_front = args.front || interactive_replay;
    let mut front = has_front.then(|| {
        let settings = settings_of(&args);
        let save_dir = args
            .saves
            .as_deref()
            .map_or_else(saves::dir, std::path::PathBuf::from);
        let mut panel = front::Panel::new_with_saves_dir(settings, args.disc.clone(), save_dir);
        panel.cli_disc_speed = args.cli_disc_speed;
        panel.running_disc_speed = panel.next_boot_disc_speed();
        if interactive_replay {
            panel.tab = front::Tab::Recordings;
            panel.standalone_replay = true;
        }
        // Once a day, in release builds, on a thread of its own (`update`).
        panel.update = update::start(panel.settings.update_check);
        Front {
            panel,
            window: None,
        }
    });
    let mut args = match &front {
        Some(f) => with_settings(args, &f.panel.settings),
        None => args,
    };
    // Never let the console Disc speed setting override replay playback's Slippi fast disc speed
    // unless `--disc-speed` was explicitly passed on the command line.
    if interactive_replay {
        cli::apply_replay_disc_speed(&mut args);
    }
    if let Some(f) = &front {
        sound::set_output(f.panel.settings.output());
        sound::set_volume(f.panel.settings.volume);
        sound::set_music(f.panel.settings.music);
        sound::set_early(f.panel.settings.early_sfx);
        present::set_present(f.panel.settings.present);
        present::set_reflex(f.panel.settings.reflex);
        present::set_filters(f.panel.settings.anisotropy, f.panel.settings.filters());
    }
    // A command-line console (`--power-on` or `--inputs`) boots on a thread of its own too,
    // using the same renderer hold and per-ruleset startup order as the player's own power-on.
    let cli_console = !args.front && (args.power_on || args.inputs.is_some());
    let cli_ruleset = if cli_console && let Some(path) = &args.inputs {
        match melee_sim::game::inputs::Recording::read(std::path::Path::new(path)) {
            Ok(r) => r.ruleset,
            Err(e) => {
                console::fatal(&e);
                return ExitCode::FAILURE;
            }
        }
    } else {
        args.ruleset
    };
    // Take the tick extension before booting so rollback-driving extensions opt out of legacy
    // non-rollback `.inputs` and `.slp` recorders before `Session::open_with_disc` starts, while
    // menu-only extensions (`drives_rollback() == false`) keep built-in recording intact.
    let tick_ext = ext.take_tick_extension();
    let drives_rollback = tick_ext
        .as_deref()
        .is_some_and(ext::TickExtension::drives_rollback);
    if drives_rollback {
        args.session_record = false;
        args.record_session = None;
        args.record = false;
        if let Some(f) = &mut front {
            f.panel.recording_disabled_by_rollback = true;
        }
    }
    // Melee powers on from now, while the GPU starts and the window opens (an NKit image to
    // restore first powers on once it's restored).
    let early_boot = match (&front, &restore) {
        (Some(f), None) if args.front => Some((
            JoinOnDrop::new(boot(
                power_on_args(&args, Some(&f.panel.settings), false, drives_rollback),
                opened_disc.take(),
            )),
            Instant::now(),
        )),
        (None, None) if cli_console => Some((
            JoinOnDrop::new(boot(args.clone(), opened_disc.take())),
            Instant::now(),
        )),
        _ => None,
    };
    let mut initial_replay_failed = false;
    let session = if args.front || cli_console {
        None
    } else {
        match dolphin::open(&args)
            .unwrap_or_else(|| Session::open_with_disc(&args, opened_disc.take()))
        {
            Ok(s) => {
                progress::mark("the match loaded");
                Some(s)
            }
            Err(e) if interactive_replay => {
                eprintln!("{e}");
                if let Some(f) = &mut front {
                    apply_initial_replay_error(&mut f.panel, &e);
                }
                initial_replay_failed = true;
                None
            }
            Err(e) => {
                console::fatal(&e);
                return ExitCode::FAILURE;
            }
        }
    };
    // Discover gamepads and open the GameCube adapter concurrently with event loop setup and GPU
    // initialization (`Inputs: Send`, as `App::tick_beside` already moves it across threads).
    let use_adapter = args.adapter;
    let inputs_start = std::thread::Builder::new()
        .name("melee-hd inputs start".into())
        .spawn(move || Inputs::new(use_adapter))
        .expect("the inputs' start thread");
    present::set_size(args.size);
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut event_loop = {
        let mut b = EventLoop::builder();
        // The player runs on a thread with a deep stack (see `main`), not the process's first.
        #[cfg(windows)]
        winit::platform::windows::EventLoopBuilderExtWindows::with_any_thread(&mut b, true);
        // X11's and Wayland's are one switch; without it winit refuses any thread but the first.
        #[cfg(any(
            target_os = "linux",
            target_os = "dragonfly",
            target_os = "freebsd",
            target_os = "netbsd",
            target_os = "openbsd"
        ))]
        winit::platform::x11::EventLoopBuilderExtX11::with_any_thread(&mut b, true);
        b.build().expect("an event loop")
    };
    progress::mark("the event loop made");
    // On Windows the window opens now, saying Melee is starting, and the player takes it over
    // once the GPU is up; elsewhere it opens then.
    #[cfg(windows)]
    let (gpu, early_window) = match gpu {
        Some(g) => {
            let started = early::wait_for_gpu(&mut event_loop, g.take_handle(), args.fullscreen);
            if started.closed {
                // Closed before the GPU was up: the power-on and inputs end before quitting.
                drop(early_boot);
                if let Ok(mut inputs) = inputs_start.join() {
                    inputs.close();
                }
                return ExitCode::SUCCESS;
            }
            (
                started.gpu.expect("GPU initialized before open"),
                started.window,
            )
        }
        None => (present::Gpu::new(), None),
    };
    #[cfg(not(windows))]
    let (gpu, early_window) = (
        match gpu {
            Some(g) => g
                .take_handle()
                .join()
                .unwrap_or_else(|p| std::panic::resume_unwind(p)),
            None => present::Gpu::new(),
        },
        None::<std::sync::Arc<winit::window::Window>>,
    );
    // GL's instance makes a window's surface on Linux and the BSDs (EGL) only on the event loop's
    // display, which didn't exist when the GPU started: there a GL GPU is made again with it.
    #[cfg(not(any(windows, target_os = "macos")))]
    let gpu = if gpu.adapter.get_info().backend == wgpu::Backend::Gl {
        drop(gpu);
        present::Gpu::for_display(Some(Box::new(event_loop.owned_display_handle())))
    } else {
        gpu
    };
    progress::mark(&format!(
        "the GPU ready ({})",
        present::describe(&gpu.adapter)
    ));
    let mut frames = new_frames();
    if let Some(s) = &session {
        frames.space.load_dol(&s.dol);
    }
    frames.hsd.widescreen = args.aspect.widescreen();
    cosmetic_frames(&mut frames, &args);
    present::set_aspect(args.aspect.shown);
    // The command line with the settings in it is what the frames and the window start with.
    let displayed =
        (front.as_ref()).map(|f| display::Display::of(&f.panel.settings, present::opengl()));
    let initial_size = early_window.as_ref().map_or(args.size, |w| {
        let s = w.inner_size();
        sync_window_size(args.size, (s.width, s.height))
    });
    let initial_scale = scale_for(
        args.scale,
        initial_size,
        args.aspect,
        args.filters.supersampling,
    );
    let hide_cursor = front.as_ref().is_none_or(|f| f.panel.settings.hide_cursor);
    let click_video_to_pause = front
        .as_ref()
        .is_some_and(|f| f.panel.settings.click_video_to_pause);
    let show_player_names = front
        .as_ref()
        .is_none_or(|f| f.panel.settings.show_player_names);
    let inputs = inputs_start
        .join()
        .unwrap_or_else(|p| std::panic::resume_unwind(p));
    let initial_modified_disc = session.as_ref().is_some_and(|s| s.modified_disc);
    let initial_replay_code_warning = session.as_ref().and_then(|s| s.replay_code_warning.clone());
    let initial_replay = (interactive_replay && !initial_replay_failed).then(|| {
        args.replay.as_ref().map_or_else(String::new, |p| {
            p.file_name().map_or_else(
                || p.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            )
        })
    });
    let mut app = App {
        session,
        early_window,
        booting: None,
        retired_boots: Vec::new(),
        pending_replay_boot: None,
        boot_started: Instant::now(),
        next_renderer: None,
        pending_next_renderer: None,
        watchdog: None,
        first: None,
        ahead: None,
        meter: None,
        restoring: None,
        meter_drawn: Instant::now(),
        replay: initial_replay,
        aside: None,
        front,
        last_image: None,
        note_painter: None,
        frames,
        host_times: monitor::HostTimes::default(),
        gpu,
        renderer: None,
        shown: None,
        inputs: Lent::new(inputs),
        pad_nav: pad_nav::PadNav::default(),
        motors: [false; 4],
        jit: jit::Scheduler::new(
            Duration::from_secs_f64(1.0 / TICK_RATE),
            args.jit_margin,
            Instant::now(),
        ),
        timing: args.tick_timing,
        margin: args.jit_margin,
        policy: None,
        waits: false,
        grid: None,
        monitor_hz: None,
        monitor_id: None,
        display_gen: 0,
        on_primary_monitor: true,
        guard: timing::Guard::default(),
        vrr: feedback::Vrr::default(),
        vrr_said: None,
        displayed_buf: Vec::new(),
        done_buf: Vec::new(),
        matched_late_buf: Vec::new(),
        pacing_buf: latency::PacingSnapshot::default(),
        grid_mismatch_streak: 0,
        last_refresh_probe: None,
        last_mismatch_period: None,
        mismatch_backoff: Duration::from_millis(500),
        surface_format: None,
        gpu_done: None,
        inflight: VecDeque::new(),
        late_inflight: VecDeque::new(),
        pending_displays: jit::PendingDisplays::default(),
        ready_verdicts: Vec::new(),
        gpu_times_buf: Vec::new(),
        frame_lead: jit::Lead::new(args.jit_margin, Duration::from_secs_f64(0.5 / TICK_RATE)),
        on_screen: jit::OnScreen::default(),
        rows: VecDeque::new(),
        stats: Stats::default(),
        quit: false,
        ticks: 0,
        max_ticks: args.ticks,
        scale: initial_scale,
        aspect: args.aspect,
        efb_width: args.aspect.efb_width(initial_scale),
        one_thread: args.one_thread,
        msaa: args.msaa,
        fast: args.fast,
        window_size: initial_size,
        alt: false,
        stopped: None,
        last_stop: None,
        session_rec: None,
        started: std::time::SystemTime::now(),
        latency: None,
        delay: melee_input::Delay::new(args.added_delay),
        sim_delay_frames: crt_feel::snap_sim_delay(args.sim_delay),
        sim_delay: Duration::from_secs_f64(
            f64::from(crt_feel::snap_sim_delay(args.sim_delay)) / TICK_RATE,
        ),
        pending_sample: None,
        reflex: args.reflex,
        reflex_frame_id: None,
        live: latency::Live::default(),
        overlay: None,
        overlay_mode: latency::OverlayMode::Off,
        pending_panel_actions: VecDeque::new(),
        session_lent: false,
        panel_settings_dirty: false,
        panel_port_err: [melee_sim::input::pad::ERR_NO_CONTROLLER; 4],
        last_panel_poll: Instant::now(),
        last_controllers_look: Instant::now(),
        panel_was_paused: false,
        pending_panel_sync: None,
        pending_step: false,
        last_live_audio: None,
        audio_dirty_during_load: false,
        clock_dirty_during_load: false,
        probe: args.probe_flash.then(probe::Flash::new),
        capture_next: None,
        capture_note: None,
        boot_note: boot_notice(
            initial_modified_disc,
            initial_replay_code_warning.as_deref(),
        )
        .map(|text| (text, Instant::now())),
        scan: None,
        mode: if has_front {
            args.high_refresh
        } else {
            pacing::Mode::Off
        },
        effective_mode: if has_front {
            args.high_refresh
        } else {
            pacing::Mode::Off
        },
        pacer: None,
        paced: paced::Paced::default(),
        hold: jit::Hold::default(),
        loader: None,
        loading: None,
        prediction_failed: false,
        pending: None,
        perf: args.perf_report.as_deref().map(perf::Perf::new),
        specialized: None,
        console_view: None,
        handoff: handoff::Handoff::default(),
        viewer: None,
        viewer_pads: viewer::Pads::default(),
        pads_read: None,
        bar_painter: None,
        bar_input: viewer::BarInput::default(),
        bar_repaint_at: None,
        bar_zero_repaints: 0,
        pending_viewer_controls: VecDeque::new(),
        script: VecDeque::new(),
        script_from: None,
        leave_asked: false,
        unshown: false,
        ticker: None,
        frame_cpu: jit::Lead::new(
            Duration::from_micros(500),
            Duration::from_secs_f64(0.25 / TICK_RATE),
        ),
        scene_rest: SceneRest::default(),
        snap: Snap::default(),
        displayed,
        rebuild: display::Rebuild::default(),
        still: None,
        redraw: false,
        lose_at: std::env::var("MELEE_LOSE_GPU_AT")
            .ok()
            .and_then(|v| v.parse().ok()),
        hang_at: std::env::var("MELEE_HANG_GPU_AT").ok().and_then(|v| {
            let (op, tick) = v.split_once(':')?;
            Some((melee_gpu::lost::Op::parse(op)?, tick.parse().ok()?))
        }),
        gpu_lost: false,
        failed: false,
        hide_cursor,
        click_video_to_pause,
        show_player_names,
        canvas_click: viewer::CanvasClickGuard::default(),
        cursor: cursor::CursorVisibility::default(),
        tick_ext,
        drives_rollback,
        ext,
        hud_window: None,
        hud_pad_nav: pad_nav::PadNav::default(),
        hud_had_pad: false,
        hud_wants_keyboard: false,
        stalled: false,
        ext_open_panel: false,
        ext_open_tab: None,
        args,
    };
    progress::mark("the controllers opened");
    // A replay from the command line has the viewer's controls.
    app.viewer = app.session.as_ref().and_then(|s| app.viewer_of(s));
    app.start_script();
    app.comm_start();
    // The player's ports and bindings (the Controllers tab's).
    if let Some(f) = &app.front {
        app.inputs.set_config(f.panel.settings.controllers.clone());
    }
    // PhobGCC's processing on the adapter ports it's on for, whether or not the panel shows.
    match &app.front {
        Some(f) => f.panel.phob.apply(app.inputs.adapter.as_deref()),
        None => phob_ui::PhobPanel::default().apply(app.inputs.adapter.as_deref()),
    }
    if let Some(path) = &app.args.latency_log {
        match latency::Log::create(path) {
            Ok(log) => app.latency = Some(log),
            Err(e) => {
                console::fatal(&e);
                return ExitCode::FAILURE;
            }
        }
    }
    if app.args.front {
        match (restore, early_boot) {
            (Some(r), _) => app.restore(r, Restored::PowerOn),
            (None, Some((booting, started))) => {
                (app.booting, app.boot_started) =
                    (Some(BootJob::from_handle(booting.take_handle())), started);
                app.pending_next_renderer = Some(app.args.ruleset);
            }
            (None, None) => app.power_on(),
        }
    } else if let Some((booting, started)) = early_boot {
        (app.booting, app.boot_started) =
            (Some(BootJob::from_handle(booting.take_handle())), started);
        app.pending_next_renderer = Some(cli_ruleset);
    }
    app.watchdog = present::start_watchdog(&app.gpu, present::saver().clone());
    // Catch unwinds escaping winit's `run_app` (which consumes and drops the event loop/display
    // connection on unwind) so Wayland presentation feedback is leaked via `forget_feedback()`
    // instead of segfaulting in `Drop` against the freed display before our panic report runs.
    let r = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        event_loop.run_app(&mut app)
    })) {
        Ok(r) => r,
        Err(payload) => {
            if let Some(s) = &mut app.shown {
                s.forget_feedback();
            }
            std::panic::resume_unwind(payload);
        }
    };
    // Drain any in-flight scene load even if `run_app` returned without calling `exiting()`, so
    // the live `Session` is moved back into `app.session` and dropped cleanly below.
    app.drain_loading();
    if let (Some(ext), Some(session)) = (app.tick_ext.as_mut(), app.session.as_mut()) {
        let neutral = [melee_sim::input::pad::PadStatus::default(); 4];
        let mut ctx = ext::TickContext::new(session, neutral, neutral, false, app.ticks);
        ext.on_shutdown(&mut ctx);
    }
    // Drop both active and set-aside sessions first so their recordings and in-progress replays
    // save cleanly (and aren't double-saved by `save_all()`) before joining any GPU threads that
    // may be wedged after a driver fault.
    app.session = None;
    let aside_gpu = app.aside.take().map(|a| {
        let Aside {
            session,
            renderer,
            console_view,
            last_image,
            handoff,
            ..
        } = *a;
        drop(session);
        (renderer, console_view, last_image, handoff)
    });
    if app.gpu_lost {
        present::saver().save_all();
    }
    {
        // Only guard teardown as `GpuDrop` when the device is already lost; on a normal quit,
        // `drop_renderer` and `ahead` legitimately wait for in-flight shader/pipeline compiles to
        // finish, while any wedged worker GPU call is still caught by its own guard.
        let _teardown = app
            .gpu_lost
            .then(|| melee_gpu::lost::guard(melee_gpu::lost::Op::GpuDrop));
        // A restore still running stops, its part deleted; so does drawing a match's first frames
        // ahead, rebuilding a renderer, or building replay keyframes.
        app.restoring = None;
        app.first = None;
        app.ahead = None;
        app.viewer = None;
        app.rebuild = display::Rebuild::default();
        app.next_renderer = None;
        // `exiting` ended the presentation feedback while winit's display connection lived; if the
        // loop returned without calling it, the connection is gone now and dropping the feedback's
        // objects would touch freed memory, so it's leaked instead (the process is ending).
        if let Some(s) = &mut app.shown {
            s.forget_feedback();
        }
        app.inputs.close();
        // A power-on or cancelled replay load still running ends, its session's recordings saved
        // as it goes.
        app.join_all_boots();
        app.drop_renderer();
        app.drop_handoff();
        if let Some((renderer, console_view, last_image, handoff)) = aside_gpu {
            if let Some(g) = renderer {
                let raw = g.into_renderer();
                let lost = app.gpu_is_lost();
                app.specialized = pipelines::save_lists_with_prune(&raw, !lost);
                let _drop = lost.then(|| melee_gpu::lost::guard(melee_gpu::lost::Op::GpuDrop));
                drop(raw);
            }
            save_menus(handoff, || app.gpu_is_lost());
            let _drop = app
                .gpu_is_lost()
                .then(|| melee_gpu::lost::guard(melee_gpu::lost::Op::GpuDrop));
            drop(console_view);
            drop(last_image);
        }
        if !app.gpu_is_lost() {
            pipelines::save_driver_cache(&app.gpu);
        }
        {
            let _drop = app
                .gpu_is_lost()
                .then(|| melee_gpu::lost::guard(melee_gpu::lost::Op::GpuDrop));
            app.console_view = None;
            app.last_image = None;
            app.scan = None;
            app.note_painter = None;
            app.bar_painter = None;
            app.overlay = None;
        }
        // The rows still waiting for their frames' GPU times.
        app.collect_done();
        app.gpu_done = None;
    }
    for r in std::mem::take(&mut app.rows) {
        app.log_tick(r.tick);
    }
    if let Some(p) = &app.perf {
        let untimed = app.gpu.timer.as_ref().map(melee_gpu::GpuTimer::untimed);
        p.finish(&app.perf_config(), untimed, app.specialized.as_deref());
    }
    if let Some(mut log) = app.latency.take() {
        if let Some(s) = &app.shown {
            log.present_mode = format!("{:?}", s.present_mode());
            log.feedback = s
                .feedback()
                .measures_frames()
                .then(|| s.feedback().name())
                .flatten();
        }
        log.display = display_text(app.grid, app.monitor_hz, &app.vrr);
        log.added_delay = app.delay.frames();
        let lead = if app.mode.paced() {
            &app.frame_lead
        } else {
            &app.jit.lead
        };
        log.timing = format!(
            "tick timing {}: {}{}, margin {:.2} ms at the end{}",
            app.timing.key(),
            app.policy.map_or("no ticks", jit::Policy::name),
            app.grid.map_or(String::new(), |g| format!(
                ", refreshes every {:.3} ms",
                g.period.as_secs_f64() * 1000.0
            )),
            lead.margin().as_secs_f64() * 1000.0,
            // Only where frames were measured late on screen ([`jit::OnScreen`]); a GPU miss's
            // refresh left empty is no measurement.
            if lead.screen().is_zero() && app.jit.counts.late_shown == 0 {
                String::new()
            } else {
                format!(
                    ", and {:.2} ms more for frames measured late on screen",
                    lead.screen().as_secs_f64() * 1000.0
                )
            }
        );
        log.counts = app.jit.counts;
        log.finish();
    }
    if let (Some(p), Some(log)) = (&app.probe, &app.args.latency_log) {
        p.write(log);
    }
    let gpu_lost = app.gpu_is_lost();
    let failed = app.failed;
    let watchdog = app.watchdog.take();
    // Only guard final GPU/device teardown as `GpuDrop` when the device is already lost; on a
    // normal quit, Vulkan/DX12 device teardown legitimately drains deferred shader/pipeline
    // destruction without being a hang.
    {
        let _teardown = gpu_lost.then(|| melee_gpu::lost::guard(melee_gpu::lost::Op::GpuDrop));
        app.front = None;
        app.meter = None;
        app.probe = None;
        app.shown = None;
        drop(app);
    }
    drop(watchdog);
    if gpu_lost {
        // Said with the window gone, which a fullscreen window's message box could be under.
        console::fatal(text::Text::GpuLost.get());
        return ExitCode::FAILURE;
    }
    if failed {
        return ExitCode::FAILURE;
    }
    if let Err(e) = r {
        console::fatal(&format!("the window failed: {e}"));
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

/// Whether the run's first frame was shown ([`progress::mark`]).
static FIRST_FRAME: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Launches the player with the given [`Brand`] identity and [`Extension`] hooks.
pub fn run(brand: Brand, ext: Box<dyn Extension>) -> ExitCode {
    ext::init_brand(brand);
    progress::launched();
    console::attach();
    // Each panic's place, kept for the bug report.
    report::install_hook();
    // Which build this is, and the folders it keeps (a dev build's are its own).
    eprintln!(
        "{}; settings in {}, caches in {}",
        channel::stamp(),
        settings::folder().display(),
        pipelines::dir().map_or("none".into(), |d| d.display().to_string())
    );
    let mut args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            let usage = usage();
            console::fatal(&if e.is_empty() {
                usage
            } else {
                format!("{e}\n{usage}")
            });
            return ExitCode::from(2);
        }
    };
    let dir = args
        .saves
        .as_ref()
        .map_or_else(saves::dir, std::path::PathBuf::from);
    if let Some(path) = &args.export_save {
        let raw = [".raw", ".card"]
            .iter()
            .any(|x| path.to_lowercase().ends_with(x));
        let bytes = if raw {
            Some(saves::export_raw(&dir))
        } else {
            saves::export_gci(&dir)
        };
        let Some(bytes) = bytes else {
            console::fatal(&format!("{} has no save to export", dir.display()));
            return ExitCode::FAILURE;
        };
        return match melee_save::card::write_atomic(path, &bytes) {
            Ok(()) => {
                eprintln!("exported to {path}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                console::fatal(&format!("{path}: {e}"));
                ExitCode::FAILURE
            }
        };
    }
    if args.unlock_all {
        let r = match saves::unlocked(&dir) {
            Some(true) => Ok("everything is unlocked already".to_owned()),
            Some(false) => {
                let now = (power::power_on_clock() / melee_sim::audio::clock::TB_HZ) as u32;
                saves::unlock_all(&dir, now).map(|()| "unlocked everything".to_owned())
            }
            None => Err(format!("{} has no save to unlock", dir.display())),
        };
        return match r {
            Ok(m) => {
                eprintln!("{m}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                console::fatal(&e);
                ExitCode::FAILURE
            }
        };
    }
    if let Some(path) = &args.import_save {
        const MAX_SAVE_IMPORT_BYTES: u64 = 16 << 20;
        let r = recordings::read_regular_capped(std::path::Path::new(path), MAX_SAVE_IMPORT_BYTES)
            .map_err(|e| e.to_string())
            .and_then(|b| saves::import(&b))
            .and_then(|i| {
                saves::replace(&dir, &i)
                    .map(|()| i)
                    .map_err(|e| e.to_string())
            });
        return match r {
            Ok(i) => {
                eprintln!(
                    "imported {path} into {}: the save and {} snapshots",
                    dir.display(),
                    i.snapshots()
                );
                ExitCode::SUCCESS
            }
            Err(e) => {
                console::fatal(&format!("{path}: {e}"));
                ExitCode::FAILURE
            }
        };
    }
    // The GPU starts beside the launch's dialogs and checks (a benchmark and the panel's
    // screenshot start their own).
    // Slippi Dolphin's command line plays hidden when asked, and when it dumps ([`dolphin`]).
    if args.comm.is_some() {
        args.hidden |= dolphin::dump_config(&args).any();
    }
    let hidden = args.comm.is_some() && args.hidden;
    // On Linux, if `MELEE_VULKAN_FILTER_ICDS=1` opted into startup ICD filtering, probe hardware
    // Vulkan strictly single-threaded before spawning any worker thread; by default this is a
    // no-op so native Khronos Vulkan discovery runs unfiltered.
    melee_gpu::needs::prefer_hardware_vulkan();
    let gpu = (args.bench.is_none() && args.settings_shot.is_none() && !hidden).then(start_gpu);
    // Load the kept language (and any CJK system font it needs) after spawning `start_gpu()` so
    // font disk I/O / `fc-list` overlaps with GPU init and never runs for headless CLI subcommands.
    if args.bench.is_none() && !hidden {
        text::choose(front::Settings::kept_language());
    }
    // The disc picker on the main thread, where macOS wants its dialogs. An NKit image the player
    // said yes to restoring is restored in the window, which shows how far it has come.
    let mut restore = None;
    let mut opened_disc = None;
    if args.disc.is_empty() && args.settings_shot.is_none() {
        match settings::disc() {
            Some((disc, r)) => (args.disc, restore) = (disc, r),
            None => return ExitCode::SUCCESS,
        }
    } else if args.settings_shot.is_none() {
        // An NKit image named by --disc or SSBM_DISC, restored first as a picked one is; reuse
        // the opened `Disc` for non-NKit images so the header and FST are parsed once.
        let path = std::path::Path::new(&args.disc);
        match Disc::open(path) {
            Ok(disc) => opened_disc = Some(disc),
            Err(melee_data::disc::DiscError::NKit) => {
                let file = path
                    .file_name()
                    .map_or_else(|| args.disc.clone(), |n| n.to_string_lossy().into_owned());
                match restore::prepare(path, &file) {
                    Ok(r) => restore = r,
                    Err(None) => return ExitCode::SUCCESS,
                    Err(Some(why)) => {
                        console::fatal(&format!(
                            "{} can't play {}: {why}",
                            ext::brand().name,
                            args.disc
                        ));
                        return ExitCode::FAILURE;
                    }
                }
            }
            Err(_) => {}
        }
    }
    progress::mark("the disc chosen");
    // A match or replay the command line asks for opens its window once it has started: its
    // restore prints how far it has come instead.
    if !args.front
        && let Some(r) = restore.take()
        && let Err(why) = r.run_printed()
    {
        let why = why.unwrap_or_else(|| restore::CANCELLED.get().to_owned());
        console::fatal(&format!(
            "{} can't play {}: {why}",
            ext::brand().name,
            args.disc
        ));
        return ExitCode::FAILURE;
    }
    // macOS runs winit's event loop on the process's first thread only, and its dialogs there.
    #[cfg(target_os = "macos")]
    let done = run_on_first_thread(args, restore, gpu, opened_disc, ext);
    // Elsewhere the game gets its stack by running everything on a thread that is itself the
    // event loop's only user.
    #[cfg(not(target_os = "macos"))]
    let done = std::thread::Builder::new()
        .stack_size(GAME_STACK)
        .spawn(move || run_inner(args, restore, gpu, opened_disc, ext))
        .expect("the player's thread")
        .join();
    done.unwrap_or_else(|p| {
        console::fatal(&format!(
            "{} stopped: {}",
            ext::brand().name,
            panic_text(&p)
        ));
        ExitCode::FAILURE
    })
}

/// The player on macOS's first thread, where winit's event loop must run (it refuses any other
/// there, and has no switch for it as on Windows and Linux), on the stack the linker gives that
/// thread: build.rs asks for [`GAME_STACK`] (`-stack_size`), and `tests/mac_stack.rs` reads it
/// back from the executable. A panic is caught as the other systems' thread join catches it.
#[cfg(target_os = "macos")]
fn run_on_first_thread(
    args: Args,
    restore: Option<restore::Pending>,
    gpu: Option<GpuStart>,
    opened_disc: Option<Disc>,
    ext: Box<dyn ext::Extension>,
) -> std::thread::Result<ExitCode> {
    // SAFETY: both only read the calling thread's attributes.
    let stack = unsafe { libc::pthread_get_stacksize_np(libc::pthread_self()) };
    if stack < GAME_STACK {
        eprintln!(
            "the first thread's stack is {} MiB, less than the game's {} MiB: a deep recursion may overflow it",
            stack >> 20,
            GAME_STACK >> 20
        );
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_inner(args, restore, gpu, opened_disc, ext)
    }))
}

/// Whether closing a settings panel should restart the tick clock and clear stale frame queues.
/// Never restarts an already-paused or finished replay (`viewer_plays == Some(false)`).
fn should_resume_clock_after_panel(was_paused: bool, viewer_plays: Option<bool>) -> bool {
    was_paused && viewer_plays.unwrap_or(true)
}

/// Resets the tick scheduler and clears all pre-pause in-flight / display-feedback queues as the
/// single implementation behind [`App::start_clock`].
#[allow(clippy::too_many_arguments)]
fn reset_clock_state(
    sched: &mut jit::Scheduler,
    tick: Duration,
    margin: Duration,
    frame_lead: &mut jit::Lead,
    on_screen: &mut jit::OnScreen,
    policy: &mut Option<jit::Policy>,
    inflight: &mut VecDeque<InFlight>,
    late_inflight: &mut VecDeque<LateInFlight>,
    pending_displays: &mut jit::PendingDisplays,
    now: Instant,
) {
    *sched = jit::Scheduler::new(tick, margin, sched.due().max(now));
    *frame_lead = jit::Lead::new(margin, sched.tick() / 2);
    *on_screen = jit::OnScreen::default();
    *policy = None;
    inflight.clear();
    late_inflight.clear();
    pending_displays.clear();
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    /// Adopting an early fullscreen window syncs `window_size` from `inner_size()` so Auto
    /// internal resolution matches the real display instead of staying stuck at 2x (`1280x960`).
    /// Minimized `(0, 0)` sizes keep the previous non-zero size.
    #[test]
    fn fullscreen_window_size_syncs_auto_scale() {
        let default = (1280, 960);
        assert_eq!(scale_for(0, default, present::Aspect::GAME, 1), 2);
        let qhd = sync_window_size(default, (2560, 1440));
        assert_eq!(qhd, (2560, 1440));
        assert_eq!(scale_for(0, qhd, present::Aspect::GAME, 1), 3);
        let uhd = sync_window_size(default, (3840, 2160));
        assert_eq!(uhd, (3840, 2160));
        assert_eq!(scale_for(0, uhd, present::Aspect::GAME, 1), 5);
        assert_eq!(sync_window_size(qhd, (0, 0)), qhd);
        assert_eq!(sync_window_size(qhd, (1920, 0)), qhd);
    }

    /// `ResetFpMode` always restores `FpMode::Hardware` on normal exit and on panic unwind so
    /// background threads cannot leak `gekko_fp::SLIPPI_THREADS`.
    #[test]
    fn reset_fp_mode_restores_hardware_on_return_and_panic() {
        std::thread::spawn(|| {
            {
                let _fp = ResetFpMode;
                melee_sim::gekko_fp::set_fp_mode(FpMode::Slippi);
                assert_eq!(melee_sim::gekko_fp::fp_mode(), FpMode::Slippi);
            }
            assert_eq!(melee_sim::gekko_fp::fp_mode(), FpMode::Hardware);
            let panicked = std::panic::catch_unwind(|| {
                let _fp = ResetFpMode;
                melee_sim::gekko_fp::set_fp_mode(FpMode::Slippi);
                panic!("simulated worker panic");
            });
            assert!(panicked.is_err());
            assert_eq!(melee_sim::gekko_fp::fp_mode(), FpMode::Hardware);
        })
        .join()
        .expect("fp guard test thread");
    }

    /// `JoinOnDrop` joins a running startup thread on early return (preventing detached threads
    /// from racing process `exit()`), while `take_handle` transfers ownership cleanly.
    #[test]
    fn join_on_drop_waits_for_thread_before_returning() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        let done = Arc::new(AtomicBool::new(false));
        let done_bg = Arc::clone(&done);
        {
            let _guard = JoinOnDrop::new(std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(30));
                done_bg.store(true, Ordering::Release);
            }));
        }
        assert!(
            done.load(Ordering::Acquire),
            "JoinOnDrop must join its background thread before returning from drop"
        );

        let guard = JoinOnDrop::new(std::thread::spawn(|| 42u32));
        assert_eq!(guard.take_handle().join().unwrap(), 42);
    }

    #[test]
    fn interactive_replay_detects_direct_viewing_and_excludes_automated_modes() {
        let parse = |xs: &[&str]| {
            cli::parse_args_from(xs.iter().map(|s| (*s).to_owned()).collect()).expect("parse args")
        };
        assert!(is_interactive_replay(&parse(&["match.slp"])));
        assert!(is_interactive_replay(&parse(&["--replay", "match.slpz"])));
        assert!(!is_interactive_replay(&parse(&[])));
        assert!(!is_interactive_replay(&parse(&[
            "match.slp",
            "--bench",
            "60"
        ])));
        assert!(!is_interactive_replay(&parse(&[
            "match.slp",
            "--viewer-script",
            "1:pause"
        ])));
        assert!(!is_interactive_replay(&parse(&[
            "match.slp",
            "--ticks",
            "100"
        ])));
        assert!(!is_interactive_replay(&parse(&[
            "match.slp",
            "--shot",
            "out.png"
        ])));
        assert!(!is_interactive_replay(&parse(&["match.slp", "--hidden"])));
        assert!(!is_interactive_replay(&parse(&["match.slp", "--batch"])));
        assert!(!is_interactive_replay(&parse(&[
            "match.slp",
            "-i",
            "comm.json"
        ])));
        assert!(!is_interactive_replay(&parse(&[
            "match.slp",
            "--output-directory",
            "dumps"
        ])));
    }

    #[test]
    fn initial_replay_load_error_opens_halted_recordings_recovery_panel() {
        let mut panel = front::Panel::new(front::Settings::default(), String::new());
        panel.tab = front::Tab::Settings;
        panel.open = false;
        panel.halted = false;
        apply_initial_replay_error(&mut panel, "replay is truncated");
        assert_eq!(panel.tab, front::Tab::Recordings);
        assert!(panel.standalone_replay);
        assert!(panel.halted);
        assert!(panel.open);
        assert!(!panel.message_ok);
        assert!(
            panel
                .message
                .as_deref()
                .is_some_and(|m| m.contains("replay is truncated"))
        );
    }

    #[test]
    fn hide_seekbar_suppresses_canvas_click_to_pause() {
        let mut guard = viewer::CanvasClickGuard::new(true);
        assert!(guard.on_left_press(canvas_click_pause_enabled(true, false), false));
        assert!(!guard.on_left_press(canvas_click_pause_enabled(true, true), false));
        assert!(!guard.on_left_press(canvas_click_pause_enabled(false, false), false));
    }

    #[test]
    fn power_on_args_transitions_direct_replay_launch_to_console_boot() {
        let direct = cli::parse_args_os(vec![std::ffi::OsString::from("match.slp")])
            .expect("positional replay args");
        assert!(!direct.front);
        assert!(!direct.power_on);
        assert!(direct.replay.is_some());

        let booted = power_on_args(&direct, Some(&front::Settings::default()), false, false);
        assert!(booted.power_on);
        assert!(booted.replay.is_none());
        assert!(booted.record);
        assert!(booted.session_record);

        // When a TickExtension is active, legacy non-rollback `.inputs` and `.slp` recorders are
        // opted out before boot so rollback cannot corrupt single-timeline recordings.
        let mut with_rec = direct.clone();
        with_rec.record_session = Some("out.inputs".to_owned());
        let ext_booted = power_on_args(&with_rec, Some(&front::Settings::default()), false, true);
        assert!(!ext_booted.session_record);
        assert!(ext_booted.record_session.is_none());
        assert!(!ext_booted.record);

        // Launch with `--disc-speed fast-flat` while saved `settings.txt` has `drive`:
        // initial power-on honors `FastFlat`, closing Settings with no edit keeps `Drive` saved,
        // and editing Disc speed in Settings switches subsequent restarts to the panel choice.
        let cli_fast_flat =
            cli::parse_args_from(vec!["--disc-speed".to_owned(), "fast-flat".to_owned()])
                .expect("parse --disc-speed fast-flat");
        let saved_drive = front::Settings {
            disc_speed: melee_sim::audio::clock::DiscSpeed::Drive,
            ..front::Settings::default()
        };
        let mut panel = front::Panel::new(saved_drive.clone(), String::new());
        panel.cli_disc_speed = cli_fast_flat.cli_disc_speed;
        panel.running_disc_speed = melee_sim::audio::clock::DiscSpeed::FastFlat;
        assert!(
            !panel.game_needs_restart(),
            "saved Drive + --disc-speed fast-flat must not show a restart notice before editing"
        );
        let initial = power_on_args(
            &cli_fast_flat,
            Some(&panel.settings),
            panel.disc_speed_edited,
            false,
        );
        assert_eq!(
            initial.disc_speed,
            Some(melee_sim::audio::clock::DiscSpeed::FastFlat)
        );
        assert_eq!(initial.disc_speed, Some(panel.next_boot_disc_speed()));

        panel.disc_speed_edited = true;
        assert!(panel.game_needs_restart());
        let after_edit = power_on_args(
            &cli_fast_flat,
            Some(&panel.settings),
            panel.disc_speed_edited,
            false,
        );
        assert_eq!(
            after_edit.disc_speed,
            Some(melee_sim::audio::clock::DiscSpeed::Drive)
        );
        assert_eq!(after_edit.disc_speed, Some(panel.next_boot_disc_speed()));
    }

    #[test]
    fn reflex_sleep_guard_blocks_catchup_late_unrendered_and_presampled_ticks() {
        let t0 = Instant::now();
        let on_time = jit::Plan {
            start: t0,
            due: t0,
            target: None,
            render: true,
        };
        // First live tick on time with no pre-sampled input sleeps.
        assert!(should_reflex_sleep(true, true, on_time, t0, false));
        assert!(should_reflex_sleep(
            true,
            true,
            on_time,
            t0 + Duration::from_micros(500),
            false
        ));
        // Catch-up ticks (2..4) must never sleep.
        assert!(!should_reflex_sleep(true, false, on_time, t0, false));
        // Late ticks past `plan.start` must not sleep.
        assert!(!should_reflex_sleep(
            true,
            true,
            on_time,
            t0 + REFLEX_LATE_TOLERANCE + Duration::from_micros(1),
            false
        ));
        // Ticks whose input was already read by sub-frame sim delay must not sleep.
        assert!(!should_reflex_sleep(true, true, on_time, t0, true));
        // Unrendered catch-up ticks and non-live ticks must not sleep.
        let unrendered = jit::Plan {
            render: false,
            ..on_time
        };
        assert!(!should_reflex_sleep(true, true, unrendered, t0, false));
        assert!(!should_reflex_sleep(false, true, on_time, t0, false));
    }

    #[test]
    fn host_rumble_silences_controllers_during_replay_or_open_panel() {
        let active = [true, false, true, false];
        assert_eq!(host_rumble(active, false, false), active);
        assert_eq!(host_rumble(active, true, false), [false; 4]);
        assert_eq!(host_rumble(active, false, true), [false; 4]);
        assert_eq!(host_rumble(active, true, true), [false; 4]);
    }

    #[test]
    fn boot_notice_combines_modified_disc_and_replay_code_warning() {
        assert_eq!(boot_notice(false, None), None);
        assert!(
            boot_notice(true, None)
                .unwrap()
                .contains("Modified disc image")
        );
        assert_eq!(
            boot_notice(false, Some("Replay warning")).as_deref(),
            Some("Replay warning")
        );
        let both = boot_notice(true, Some("Replay warning")).unwrap();
        assert!(both.contains("Modified disc image"));
        assert!(both.contains("Replay warning"));
    }

    #[test]
    fn panel_pause_honors_setting_for_playing_replays() {
        // Playing replay with pause_on_settings off stays live beside the left-docked panel.
        assert!(!panel_should_pause(
            true,
            false,
            false,
            Some(true),
            true,
            false,
            false
        ));
        // Playing replay with pause_on_settings on freezes while the panel is open.
        assert!(panel_should_pause(
            true,
            true,
            false,
            Some(true),
            true,
            false,
            false
        ));
        // Paused / finished / seeking replay always uses the paused panel draw path.
        assert!(panel_should_pause(
            true,
            false,
            false,
            Some(false),
            true,
            false,
            false
        ));
        // Closed panel never reports paused-by-panel.
        assert!(!panel_should_pause(
            false,
            true,
            true,
            Some(false),
            false,
            true,
            true
        ));
    }

    #[test]
    fn panel_viewer_button_matches_effective_pause_and_close_behavior() {
        // pause_on_settings off + playing replay -> shows Pause, Play keeps panel open.
        assert_eq!(
            panel_viewer_state(false, true, true, false, false),
            (false, false)
        );
        // pause_on_settings off + paused replay -> shows Play, clicking Play stays open.
        assert_eq!(
            panel_viewer_state(true, false, true, false, false),
            (true, false)
        );
        // pause_on_settings on + unpaused replay -> panel holds it frozen, so button shows Play
        // (never a dead Pause button) and clicking Play closes the panel in one click.
        assert_eq!(
            panel_viewer_state(false, true, true, true, false),
            (true, true)
        );
        // pause_on_settings on + finished replay (cannot play) -> shows Play, does not close.
        assert_eq!(
            panel_viewer_state(true, false, true, true, false),
            (true, false)
        );
    }

    /// Exercises the production `panel_should_pause` + `should_resume_clock_after_panel` +
    /// `reset_clock_state` transition across Esc open/close cycles for both `pause_on_settings =
    /// true` and `false`, proving that:
    /// 1. Closing Esc over an already-paused replay never restarts the clock or steps a tick.
    /// 2. Resuming a paused-by-panel replay rebases `due >= now` AND clears pre-pause `inflight`,
    ///    `late_inflight`, and `pending_displays` completions so stale GPU feedback cannot steer
    ///    post-resume pacing.
    /// 3. With `pause_on_settings = false`, closing Esc leaves the live scheduler and queues intact.
    #[test]
    fn esc_open_close_cycle_preserves_paused_replay_tick_and_resets_clock_on_unpause() {
        let tick = Duration::from_nanos(16_666_667);
        let margin = Duration::from_millis(2);
        let t0 = Instant::now();
        let stale_due = t0 - Duration::from_secs(2);
        let mut sched = jit::Scheduler::new(tick, margin, stale_due);
        let mut frame_lead = jit::Lead::new(margin, tick / 2);
        let mut on_screen = jit::OnScreen::default();
        let mut policy = Some(jit::Policy::Aligned);
        let sample_inflight = |id: u64| InFlight {
            id,
            start: t0 - Duration::from_millis(30),
            target: Some(t0 - Duration::from_millis(10)),
            paced: false,
            number: id,
            display_gen: 1,
            done_at: Some(t0 - Duration::from_millis(20)),
        };
        let mut inflight = VecDeque::from([sample_inflight(1)]);
        let mut late_inflight = VecDeque::from([LateInFlight {
            frame: sample_inflight(2),
        }]);
        on_screen.sent(1, t0 - Duration::from_millis(10), true);
        let deferred = on_screen
            .ready_deferred(1, Some(Duration::from_millis(5)))
            .expect("deferred GPU miss");
        let mut pending_displays = jit::PendingDisplays::default();
        pending_displays.push_gpu_miss(deferred, t0);

        // Case 1: Already-paused replay -> Esc opens (`panel_should_pause = true`) and closes:
        // production `panel_viewer_state` keeps the paused badge shown, `should_resume_clock_after_panel`
        // returns false, and the scheduler/queues are never restarted.
        let viewer_plays = false;
        assert_eq!(
            panel_viewer_state(true, viewer_plays, true, true, false),
            (true, false)
        );
        let was_paused =
            panel_should_pause(true, true, false, Some(viewer_plays), true, false, false);
        assert!(was_paused);
        let resumed = should_resume_clock_after_panel(was_paused, Some(viewer_plays));
        assert!(
            !resumed,
            "closing Esc over an already-paused replay must not restart the tick clock"
        );
        assert_eq!(
            panel_viewer_state(true, viewer_plays, false, true, false),
            (true, false)
        );
        assert_eq!(sched.due(), stale_due);
        assert_eq!(inflight.len(), 1);
        assert_eq!(late_inflight.len(), 1);
        assert!(!pending_displays.is_empty());

        // Case 2: Playing replay with `pause_on_settings = true` -> Esc pauses playback and close
        // runs production `reset_clock_state` (backing `App::start_clock`), rebasing `due >= now`
        // AND clearing pre-pause `inflight`, `late_inflight`, and `pending_displays`.
        let was_paused = panel_should_pause(true, true, false, Some(true), true, false, false);
        assert!(was_paused);
        assert!(should_resume_clock_after_panel(was_paused, Some(true)));
        let now = Instant::now();
        reset_clock_state(
            &mut sched,
            tick,
            margin,
            &mut frame_lead,
            &mut on_screen,
            &mut policy,
            &mut inflight,
            &mut late_inflight,
            &mut pending_displays,
            now,
        );
        assert!(
            sched.due() >= now,
            "closing Esc after pausing a playing replay must rebase due to >= now"
        );
        assert!(policy.is_none());
        assert!(
            inflight.is_empty(),
            "start_clock reset must clear pre-pause inflight completions"
        );
        assert!(
            late_inflight.is_empty(),
            "start_clock reset must clear pre-pause late_inflight completions"
        );
        assert!(
            pending_displays.is_empty(),
            "start_clock reset must clear pre-pause pending_displays"
        );

        // Case 3: Playing replay with `pause_on_settings = false` -> panel never pauses playback
        // and closing never resets the live scheduler or clears active frame queues.
        inflight.push_back(sample_inflight(3));
        let before = sched.due();
        let was_paused = panel_should_pause(true, false, false, Some(true), true, false, false);
        assert!(!was_paused);
        assert!(!should_resume_clock_after_panel(was_paused, Some(true)));
        assert_eq!(sched.due(), before);
        assert_eq!(inflight.len(), 1);
    }

    #[test]
    fn online_lock_blocks_only_session_interrupting_panel_actions() {
        use front::Action;
        for blocked in [
            Action::Restart,
            Action::ChangeDisc,
            Action::Import,
            Action::Export,
            Action::UnlockAll,
            Action::ConfirmAccepted,
            Action::Play,
            Action::BackToMelee,
            Action::ChooseFolder,
            Action::ChooseReplaysFolder,
            Action::ChoosePresetFolder,
        ] {
            assert!(
                online_lock_blocks_action(&blocked),
                "{blocked:?} must be vetoed while online_locked is true"
            );
        }
        for allowed in [
            Action::Resume,
            Action::Quit,
            Action::ReportBug,
            Action::ReplaysFolder,
        ] {
            assert!(
                !online_lock_blocks_action(&allowed),
                "{allowed:?} must remain allowed while online_locked is true"
            );
        }
    }

    #[test]
    fn hud_pad_handoff_preserves_port_status_neutralizes_delay_and_masks_exit_press() {
        use melee_sim::input::pad::{BUTTON_A, BUTTON_B, ERR_NO_CONTROLLER, PadStatus};

        // Port 0 connected (`err == 0`), ports 1..4 disconnected.
        let mut live = [PadStatus {
            err: ERR_NO_CONTROLLER,
            ..PadStatus::default()
        }; 4];
        live[0] = PadStatus {
            err: 0,
            button: BUTTON_A,
            stick_x: 80,
            ..PadStatus::default()
        };

        // Pre-fill added delay with gameplay input before HUD takes pad ownership.
        let mut delay = melee_input::Delay::new(2);
        let _ = delay.apply(live);
        let _ = delay.apply(live);

        // Entering HUD pad ownership preserves connected port err, neutralizes queued delay, and
        // absorbs currently held buttons in `PadNav::reset`.
        let port_err = live.map(|p| p.err);
        let neutral = std::array::from_fn(|i| PadStatus {
            err: port_err[i],
            ..PadStatus::default()
        });
        assert_eq!(
            neutral[0].err, 0,
            "connected port must not appear disconnected"
        );
        assert_eq!(neutral[1].err, ERR_NO_CONTROLLER);
        delay.neutralize(neutral);
        assert_eq!(delay.apply(neutral)[0].button, 0);
        assert_eq!(delay.apply(neutral)[0].err, 0);

        let mut nav = pad_nav::PadNav::default();
        nav.reset(&live);
        let now = Instant::now();
        // Pressing B in the HUD closes it and marks port 0 as having driven the HUD.
        let mut close_press = neutral;
        close_press[0].button = BUTTON_B;
        let navs = nav.poll(false, false, || close_press, now);
        assert_eq!(navs, vec![pad_nav::Nav::Back]);
        assert!(nav.drove[0]);

        // Leaving HUD pad ownership hands held B to `Hooks::after_panel`, so B does not leak into
        // Melee's Main Menu until the player releases it.
        let mut hooks = hooks::Hooks::default();
        hooks.after_panel(&close_press, nav.drove);
        let mut still_held = close_press;
        hooks.mask_held(&mut still_held);
        assert_eq!(still_held[0].button, 0);
        assert_eq!(still_held[0].err, 0);

        // Release re-arms port 0 cleanly.
        let mut released = neutral;
        hooks.mask_held(&mut released);
        let mut fresh_b = neutral;
        fresh_b[0].button = BUTTON_B;
        hooks.mask_held(&mut fresh_b);
        assert_eq!(fresh_b[0].button, BUTTON_B);
    }

    #[test]
    fn stalled_redraw_and_presample_guards_keep_panel_and_hud_responsive() {
        // High Refresh Off during an online stall keeps Settings unpaused (`panel_pauses = false`),
        // yet `panel_needs_redraw_now` must route redraws to `redraw_panel` when the panel is open.
        assert!(panel_needs_redraw_now(false, true, true, false, false));
        assert!(!panel_needs_redraw_now(false, false, true, false, false));
        assert!(panel_needs_redraw_now(true, true, false, false, false));

        // Sim-delay pre-sampling must not read physical pads while either Settings or a pad-owning
        // HUD owns controller focus, so latched quick taps are never stolen.
        assert!(should_presample_physical_pads(false, false, false));
        assert!(should_presample_physical_pads(false, true, false));
        assert!(!should_presample_physical_pads(false, true, true));
        assert!(!should_presample_physical_pads(true, false, false));
    }
}
