//! Presenting frames: the GPU the renderer draws on, a window's surface, and the blit of the
//! XFB (the frame the renderer copied out) to it, letterboxed to the aspect ratio shown (the
//! game's 73:60 unless asked otherwise, see [`Aspect`]). The swap chain is kept one frame
//! deep, presenting each frame as soon as it's drawn, in the mode [`Present`] picks: mailbox
//! by default, where the display has it, else FIFO.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, mpsc};
use std::time::{Duration, Instant};

use melee_render::frame::GAME_ASPECT;
use winit::event_loop::ActiveEventLoop;
use winit::window::{Fullscreen, Window};

static SIZE: Mutex<(u32, u32)> = Mutex::new((1280, 960));
/// How frames reach the display.
static PRESENT: Mutex<Present> = Mutex::new(Present::Mailbox);
/// NVIDIA Reflex low-latency mode for newly opened windows.
static REFLEX: Mutex<crate::reflex::ReflexMode> = Mutex::new(crate::reflex::ReflexMode::Off);
/// Verified NVIDIA Reflex status published by the latest window (0 = no window yet).
static REFLEX_STATUS: AtomicU8 = AtomicU8::new(0);
/// The aspect ratio frames are shown at: the game's 73:60, wider in widescreen, or 4:3.
static ASPECT: Mutex<f32> = Mutex::new(GAME_ASPECT);
/// Windows let the flicker scan copy their images (`--flicker-scan`).
static SCANNED: AtomicBool = AtomicBool::new(false);
/// The player's GPU draws with OpenGL (the panel says what that turns off).
static OPENGL: AtomicBool = AtomicBool::new(false);

/// Process-wide registry of live session recordings and in-progress Slippi replays that the GPU
/// hang watchdog flushes and saves before terminating the process if the driver wedges.
#[derive(Default)]
pub struct EmergencySaver {
    sessions: Mutex<Vec<crate::session_rec::Flusher>>,
    replays: Mutex<Vec<crate::recording::ReplaySaver>>,
    drains: Mutex<Vec<crate::recording::ReplayDrain>>,
}

impl EmergencySaver {
    /// Registers a live session recording flusher, pruning dropped ones.
    pub fn register_session(&self, flusher: crate::session_rec::Flusher) {
        let mut sessions = self.sessions.lock().unwrap_or_else(|p| p.into_inner());
        sessions.retain(crate::session_rec::Flusher::alive);
        sessions.push(flusher);
    }

    /// Registers an in-progress Slippi replay saver, pruning dropped ones.
    pub fn register_replay(&self, saver: crate::recording::ReplaySaver) {
        let mut replays = self.replays.lock().unwrap_or_else(|p| p.into_inner());
        replays.retain(crate::recording::ReplaySaver::alive);
        replays.push(saver);
    }

    /// Registers a background replay saver drain handle, pruning dropped ones.
    pub fn register_replay_drain(&self, drain: crate::recording::ReplayDrain) {
        let mut drains = self.drains.lock().unwrap_or_else(|p| p.into_inner());
        drains.retain(crate::recording::ReplayDrain::alive);
        drains.push(drain);
    }

    /// Flushes every live session recording, saves every in-progress Slippi replay, and waits for
    /// queued background replay saves under one unified 2-second deadline. Live replay saves and
    /// session flushes run on separate helper threads so a stalled session volume can never starve
    /// live `.slp` recovery.
    pub fn save_all(&self) {
        let deadline = Instant::now() + Duration::from_secs(2);
        let sessions = self
            .sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let replays = self
            .replays
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let drains = self
            .drains
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        // Start session flushes FIRST so a wedged live-slot lock (up to 500 ms in `take_live`)
        // cannot delay session flushing, then sample live slots in memory to preserve
        // live-to-background handoff ordering before spawning live replay saves and background
        // drain recovery concurrently under the shared 2-second deadline.
        let mut waiters: Vec<mpsc::Receiver<()>> = Vec::new();
        if !sessions.is_empty() {
            let (tx, rx) = mpsc::channel();
            match std::thread::Builder::new()
                .name("watchdog session flush".into())
                .spawn(move || {
                    for s in sessions {
                        s.flush();
                    }
                    let _ = tx.send(());
                }) {
                Ok(_) => waiters.push(rx),
                Err(e) => eprintln!("watchdog session flush could not spawn helper thread: {e}"),
            }
        }
        let taken_replays: Vec<_> = replays.iter().filter_map(|r| r.take_live()).collect();
        if !drains.is_empty() {
            let (tx, rx) = mpsc::channel();
            match std::thread::Builder::new()
                .name("watchdog replay drain".into())
                .spawn(move || {
                    for d in drains {
                        let left = deadline.saturating_duration_since(Instant::now());
                        if left.is_zero() {
                            break;
                        }
                        let _ = d.wait(left);
                    }
                    let _ = tx.send(());
                }) {
                Ok(_) => waiters.push(rx),
                Err(e) => {
                    eprintln!("watchdog replay drain could not spawn helper thread: {e}");
                }
            }
        }
        if !taken_replays.is_empty() {
            let (tx, rx) = mpsc::channel();
            match std::thread::Builder::new()
                .name("watchdog replay save".into())
                .spawn(move || {
                    for r in taken_replays {
                        r.save();
                    }
                    let _ = tx.send(());
                }) {
                Ok(_) => waiters.push(rx),
                Err(e) => {
                    // Never run disk I/O synchronously on the watchdog thread: a stalled volume
                    // could block past `deadline` and prevent hang termination.
                    eprintln!("watchdog live replay save could not spawn helper thread: {e}");
                }
            }
        }
        for rx in waiters {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let _ = rx.recv_timeout(left);
        }
    }
}

static SAVER: LazyLock<Arc<EmergencySaver>> = LazyLock::new(|| Arc::new(EmergencySaver::default()));

/// The player's shared [`EmergencySaver`].
pub fn saver() -> &'static Arc<EmergencySaver> {
    &SAVER
}

/// Starts the GPU hang watchdog for `gpu`, flushing recordings via `saver`, reporting
/// [`crate::text::Text::GpuLost`], and terminating with status 1 if any watched GPU/driver call
/// stays wedged past [`melee_gpu::lost::hang_timeout`].
pub fn start_watchdog(gpu: &Gpu, saver: Arc<EmergencySaver>) -> Option<melee_gpu::lost::Watchdog> {
    let timeout = melee_gpu::lost::hang_timeout()?;
    let desc = describe(&gpu.adapter);
    Some(melee_gpu::lost::Watchdog::start(timeout, move |hang| {
        // Run stderr logging and stdio flushing on a bounded helper thread (concurrent with
        // `saver.save_all()`) so a stalled disk log volume in a double-clicked Windows release can
        // never block the watchdog thread before saving or reaching `terminate_after_hang()`.
        let msg = format!(
            "the GPU ({desc}) stopped responding in {} ({:.1} s)",
            hang.op.name(),
            hang.waited.as_secs_f64()
        );
        let gpu_lost = crate::text::Text::GpuLost.get().to_owned();
        let gpu_lost_log = gpu_lost.clone();
        let (log_tx, log_rx) = mpsc::channel();
        let log_spawned = std::thread::Builder::new()
            .name("watchdog log".into())
            .spawn(move || {
                eprintln!("{msg}");
                eprintln!("{gpu_lost_log}");
                crate::console::flush_std();
                let _ = log_tx.send(());
            })
            .is_ok();
        saver.save_all();
        if log_spawned {
            let _ = log_rx.recv_timeout(Duration::from_millis(500));
        }
        crate::console::watchdog_error_box(&gpu_lost);
        terminate_after_hang();
    }))
}

/// Exits with code 1 without running C++ / GPU driver `atexit` or `DllMain` teardown handlers,
/// which can deadlock or crash against a thread wedged inside the graphics driver, and without
/// blocking on stdio/log-file flushes on the watchdog deadline thread.
fn terminate_after_hang() -> ! {
    #[cfg(unix)]
    {
        // SAFETY: immediate process exit after bounded recording/log helper waits.
        unsafe { libc::_exit(1) };
    }
    #[cfg(windows)]
    {
        // SAFETY: immediate process termination with exit code 1 after bounded helper waits.
        unsafe {
            windows_sys::Win32::System::Threading::TerminateProcess(
                windows_sys::Win32::System::Threading::GetCurrentProcess(),
                1,
            );
        }
        std::process::abort();
    }
    #[cfg(not(any(unix, windows)))]
    {
        std::process::exit(1);
    }
}

/// Whether the player's GPU draws with OpenGL.
pub fn opengl() -> bool {
    OPENGL.load(Ordering::Relaxed)
}
/// The player's adapter's name when it's a software rasterizer (`melee_gpu::needs::software`),
/// which the panel's Display section warns of.
static SOFTWARE: Mutex<Option<String>> = Mutex::new(None);
/// The notice over the picture at start when the player draws in software.
static START_NOTICE: Mutex<StartNotice> = Mutex::new(StartNotice::new());

/// The player's adapter's name when it's a software rasterizer, not a GPU.
pub fn software() -> Option<String> {
    SOFTWARE.lock().unwrap_or_else(|e| e.into_inner()).clone()
}
/// The present's filters, Supersampling, Sharpening and the Screen filter (off: the plain
/// blit).
static FILTERS: Mutex<melee_gpu::post::Filters> = Mutex::new(melee_gpu::post::Filters::OFF);
/// Monotonic generation bumped on every [`set_filters`] call so [`Blit`] only clones `FILTERS`
/// when it actually changes.
static FILTERS_VER: AtomicU64 = AtomicU64::new(0);
/// The Screen filter's preset as the window's present last found it, with the [`FILTERS_VER`]
/// generation and filters it was asked for in ([`preset_state`]).
static PRESET: Mutex<Option<(u64, melee_gpu::post::Filters, melee_gpu::preset::State)>> =
    Mutex::new(None);
/// Since when the Screen filter's preset has been loading, as the window's present last found
/// it ([`preset_loading_since`]).
static PRESET_LOADING: Mutex<Option<Instant>> = Mutex::new(None);
/// How long the notice of a preset that failed stays over the picture ([`PresetNotice`]).
pub const NOTICE_TIME: Duration = Duration::from_secs(5);
/// Texture filtering's samples, which every renderer made here takes as it draws.
static ANISOTROPY: LazyLock<Arc<AtomicU32>> =
    LazyLock::new(|| Arc::new(AtomicU32::new(melee_gpu::Anisotropy::OFF.samples())));

/// The largest EFB side the renderer makes (wgpu's default limit on a texture's side).
const MAX_EFB_SIDE: u32 = 8192;

/// How frames are shown: the aspect ratio, and whether the drawn cameras widen to it.
///
/// The game's 640 by 480 picture is made for 73:60 ([`GAME_ASPECT`]), and that's how it's shown
/// by default, pillarboxed, with the proportions the game's cameras give it. Wider aspects
/// widen each full-screen camera to the shown aspect (`melee_render::frame::widen`), so the
/// frame keeps those proportions and sees more at the sides. 4:3 shows the 73:60 picture
/// stretched to 4:3, as the player did before and as Dolphin's "Force 4:3" does.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Aspect {
    /// Width over height of the frame shown.
    pub shown: f32,
    /// The drawn cameras widen to `shown`; otherwise the 73:60 picture is shown at it.
    pub widen: bool,
}

impl Aspect {
    /// The game's own 73:60.
    pub const GAME: Aspect = Aspect {
        shown: GAME_ASPECT,
        widen: false,
    };
    /// The 73:60 picture stretched to 4:3.
    pub const STRETCHED: Aspect = Aspect {
        shown: 4.0 / 3.0,
        widen: false,
    };

    /// The cameras widened to `shown`.
    pub const fn wide(shown: f32) -> Aspect {
        Aspect { shown, widen: true }
    }

    /// The settings panel's choices, with their names.
    pub const CHOICES: [(Aspect, crate::text::Text); 5] = [
        (Aspect::GAME, crate::text::Text::AspectGame),
        (Aspect::wide(16.0 / 9.0), crate::text::Text::Aspect16By9),
        (Aspect::wide(16.0 / 10.0), crate::text::Text::Aspect16By10),
        (Aspect::wide(21.0 / 9.0), crate::text::Text::Aspect21By9),
        (Aspect::STRETCHED, crate::text::Text::AspectStretched),
    ];

    /// `--aspect W:H`: 4:3 is the stretched picture, 73:60 the game's, anything wider widens
    /// the cameras to it.
    pub fn parse(v: &str) -> Result<Aspect, String> {
        let bad = || format!("--aspect W:H (73:60, 4:3 or wider), not {v}");
        let (w, h) = v.split_once(':').ok_or_else(bad)?;
        let w: f32 = w.parse().map_err(|_| bad())?;
        let h: f32 = h.parse().map_err(|_| bad())?;
        let r = w / h;
        if !(r.is_finite() && r > 0.0) {
            return Err(bad());
        }
        Ok(if (r - 4.0 / 3.0).abs() < 0.001 {
            Aspect::STRETCHED
        } else if (r - GAME_ASPECT).abs() < 0.001 {
            Aspect::GAME
        } else if r > GAME_ASPECT {
            Aspect::wide(r)
        } else {
            return Err(format!("--aspect {v} is narrower than the game's 73:60"));
        })
    }

    /// What the renderer's `Hsd::widescreen` takes: the aspect the cameras widen to.
    pub fn widescreen(self) -> Option<f32> {
        self.widen.then_some(self.shown)
    }

    /// The name the settings panel shows.
    pub fn name(self) -> String {
        Aspect::CHOICES
            .iter()
            .find(|(a, _)| *a == self)
            .map_or_else(
                || format!("{:.3}:1", self.shown),
                |(_, n)| n.get().to_owned(),
            )
    }

    /// The EFB's width at `scale` (480 times `scale` lines for the picture): as many pixels
    /// as the frame is shown wide, so they're square, and even, for the XFB's pairs.
    pub fn efb_width(self, scale: u32) -> u32 {
        let w = (480.0 * scale as f32 * self.shown / 2.0).round() as u32 * 2;
        w.clamp(2, MAX_EFB_SIDE)
    }

    /// The largest scale whose EFB fits the renderer's limit (8 at most).
    pub fn max_scale(self) -> u32 {
        (1..=8u32)
            .rev()
            .find(|&s| (480.0 * s as f32 * self.shown).round() as u32 <= MAX_EFB_SIDE)
            .unwrap_or(1)
    }
}

/// How frames reach the display (`--present`): the swap chain's present mode, where the
/// display has it.
///
/// Mailbox, the default, shows each frame at the display's next refresh without tearing and
/// without waiting: a newer frame replaces one still waiting. FIFO waits its turn in a queue
/// at each refresh (vsync), and Immediate shows it at once, tearing where the refresh is
/// partway through the screen, which is the lowest latency.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Present {
    Mailbox,
    Fifo,
    Immediate,
}

impl Present {
    /// The settings panel's choices, with their names.
    pub const CHOICES: [(Present, crate::text::Text); 3] = [
        (Present::Mailbox, crate::text::Text::PresentMailbox),
        (Present::Fifo, crate::text::Text::PresentFifo),
        (Present::Immediate, crate::text::Text::PresentImmediate),
    ];

    pub fn parse(v: &str) -> Result<Present, String> {
        match v {
            "mailbox" => Ok(Present::Mailbox),
            "fifo" | "vsync" => Ok(Present::Fifo),
            "immediate" => Ok(Present::Immediate),
            _ => Err(format!("--present mailbox|fifo|immediate, not {v}")),
        }
    }

    pub fn name(self) -> &'static str {
        Present::CHOICES
            .iter()
            .find(|(p, _)| *p == self)
            .map_or("?", |(_, n)| n.get())
    }

    /// The present mode for this choice among the display's: the one asked for, else the
    /// lowest-latency mode without tearing it has (mailbox, else FIFO, which every display
    /// has).
    pub fn mode(self, modes: &[wgpu::PresentMode]) -> wgpu::PresentMode {
        let want = match self {
            Present::Mailbox => wgpu::PresentMode::Mailbox,
            Present::Fifo => wgpu::PresentMode::Fifo,
            Present::Immediate => wgpu::PresentMode::Immediate,
        };
        [want, wgpu::PresentMode::Mailbox]
            .into_iter()
            .find(|m| modes.contains(m))
            .unwrap_or(wgpu::PresentMode::Fifo)
    }
}

/// How the next window presents.
pub fn set_present(present: Present) {
    *PRESENT.lock().unwrap_or_else(|e| e.into_inner()) = present;
}

/// NVIDIA Reflex mode for the next window opened.
pub fn set_reflex(mode: crate::reflex::ReflexMode) {
    *REFLEX.lock().unwrap_or_else(|e| e.into_inner()) = mode;
}

/// Verified NVIDIA Reflex status reported by the player's window.
pub fn reflex_status() -> crate::reflex::ReflexStatus {
    crate::reflex::ReflexStatus::from_code(REFLEX_STATUS.load(Ordering::Relaxed))
}

/// The aspect ratio to show frames at.
pub fn set_aspect(aspect: f32) {
    *ASPECT.lock().unwrap_or_else(|e| e.into_inner()) = aspect;
}

/// Texture filtering for every renderer from their next draw, and the present's filters from
/// the next frame.
pub fn set_filters(anisotropy: melee_gpu::Anisotropy, filters: melee_gpu::post::Filters) {
    ANISOTROPY.store(anisotropy.samples(), Ordering::Relaxed);
    let mut guard = FILTERS.lock().unwrap_or_else(|e| e.into_inner());
    *guard = filters;
    FILTERS_VER.fetch_add(1, Ordering::Release);
}

/// The preset `screen` draws through as the present last found it: loading, ready, or why it
/// can't draw (the settings panel says so); none while the present hasn't been asked for it.
pub fn preset_state(screen: &melee_gpu::post::Screen) -> Option<melee_gpu::preset::State> {
    let ver = FILTERS_VER.load(Ordering::Acquire);
    match &*PRESET.lock().unwrap_or_else(|e| e.into_inner()) {
        Some((v, filters, state)) if *v == ver && filters.screen == *screen => Some(state.clone()),
        _ => None,
    }
}

/// Since when the Screen filter's preset has been loading, while the window's present last
/// found it loading: the settings panel shows the meter once that's slow.
pub fn preset_loading_since() -> Option<Instant> {
    *PRESET_LOADING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Windows from now on let the flicker scan copy what they present ([`crate::flicker`]).
pub fn set_scanned(on: bool) {
    SCANNED.store(on, Ordering::Relaxed);
}

/// The window's first size.
pub fn set_size(size: (u32, u32)) {
    *SIZE.lock().unwrap_or_else(|e| e.into_inner()) = size;
}

/// The adapter's name and backend, for messages.
pub fn describe(adapter: &wgpu::Adapter) -> String {
    let info = adapter.get_info();
    format!("{}, {:?}", info.name, info.backend)
}

/// The log's line when the player draws with OpenGL, which it does only where nothing else
/// draws, or when `WGPU_BACKEND` asks for it.
fn opengl_line(chosen: melee_gpu::needs::Chosen, backend: wgpu::Backend) -> Option<&'static str> {
    match (chosen, backend) {
        (melee_gpu::needs::Chosen::Fallback, _) => {
            Some("drawing with OpenGL: neither Vulkan nor DirectX 12 is available")
        }
        (melee_gpu::needs::Chosen::FromEnv, wgpu::Backend::Gl) => {
            Some("drawing with OpenGL: WGPU_BACKEND asks for it")
        }
        _ => None,
    }
}

/// The log's line when the player's adapter (`info`'s) is a software rasterizer, which
/// `melee_gpu::needs::choose` takes only where no GPU draws.
fn software_line(info: &wgpu::AdapterInfo) -> Option<String> {
    melee_gpu::needs::software(info).then(|| {
        format!(
            "drawing in software ({}, {:?}): no graphics card melee-hd can use was found; expect a low frame rate and flaws in the picture",
            info.name, info.backend
        )
    })
}

/// Takes the player's adapter, `info`'s: a software rasterizer's name goes to `software` (the
/// panel's warning) and raises `notice` (at start); the log's line is returned the first time.
fn take_adapter(
    info: &wgpu::AdapterInfo,
    software: &mut Option<String>,
    notice: &mut StartNotice,
) -> Option<String> {
    let Some(line) = software_line(info) else {
        *software = None;
        notice.clear();
        return None;
    };
    let first = software.is_none();
    *software = Some(info.name.clone());
    notice.raise(crate::text::Text::SoftwareNotice);
    first.then_some(line)
}

/// The notice over the picture at start, for [`NOTICE_TIME`] from the first frame that shows it:
/// that the player draws in software. Raised once a run.
pub struct StartNotice {
    line: Option<crate::text::Text>,
    since: Option<Instant>,
}

impl StartNotice {
    pub const fn new() -> StartNotice {
        StartNotice {
            line: None,
            since: None,
        }
    }

    /// Raises the notice, unless it's been raised already.
    pub fn raise(&mut self, line: crate::text::Text) {
        if self.line.is_none() {
            self.line = Some(line);
        }
    }

    /// Drops the notice.
    pub fn clear(&mut self) {
        *self = StartNotice::new();
    }

    /// The notice's line at `now`, while it's shown: its time starts the first time it's asked.
    pub fn line(&mut self, now: Instant) -> Option<&'static str> {
        let line = self.line?;
        let since = *self.since.get_or_insert(now);
        (now.saturating_duration_since(since) < NOTICE_TIME).then(|| line.get())
    }
}

/// The notice at start at `now`, while it's shown.
pub fn start_notice(now: Instant) -> Option<&'static str> {
    START_NOTICE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .line(now)
}

/// Runs `primary`; if it fails and `can_fallback` is true (Windows automatic primary selection
/// chose Vulkan, `WGPU_BACKEND` unset), retries via `fallback` and reports whether fallback ran.
/// Explicit `WGPU_BACKEND` overrides set `can_fallback = false` so they stay strict.
fn open_with_dx12_fallback<T, E: std::fmt::Display>(
    can_fallback: bool,
    primary: impl FnOnce() -> Result<T, E>,
    fallback: impl FnOnce() -> Result<T, String>,
) -> Result<(T, bool), String> {
    match primary() {
        Ok(v) => Ok((v, false)),
        Err(e) if can_fallback => fallback()
            .map(|v| (v, true))
            .map_err(|fb| format!("{e}; DX12 fallback failed: {fb}")),
        Err(e) => Err(e.to_string()),
    }
}

/// Chooses a preferred surface texture format (non-sRGB first), returning an error if the adapter
/// advertises zero formats for the window surface.
fn pick_surface_format(
    formats: &[wgpu::TextureFormat],
    adapter_desc: &str,
) -> Result<wgpu::TextureFormat, String> {
    formats
        .iter()
        .copied()
        .find(|f| !f.is_srgb())
        .or_else(|| formats.first().copied())
        .ok_or_else(|| {
            format!("{adapter_desc} cannot present to this window (no supported surface formats)")
        })
}

/// The GPU: the renderer and the window share its device.
pub struct Gpu {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    /// Times every render pass by stage, where the device has timestamp queries (unless
    /// `MELEE_GPU_TIMING=0`): the renderer's, the blit's and the overlay's.
    pub timer: Option<melee_gpu::GpuTimer>,
    /// The specialized pipelines every renderer made on it has made: the menus' renderer makes
    /// the saved list's during the boot and the menus, and each match's renderer, made at its
    /// start, takes them instead of drawing with the uber shader while making them again.
    pub specialized: melee_gpu::SharedSpecialized,
    /// The driver's pipeline cache, lazily loaded from `driver-pipelines.bin`, shared across
    /// every renderer on this device, and released when background compilation goes idle.
    pipeline_cache: melee_gpu::SharedPipelineCache,
    /// Whether the GPU device enabled the Vulkan `VK_NV_low_latency2` extension.
    pub vulkan_low_latency2: bool,
    /// Whether Windows automatic selection (`WGPU_BACKEND` unset) picked Vulkan and may fall back
    /// to DX12 if device creation or initial window surface setup fails.
    can_fallback_dx12: bool,
    /// Whether the device was lost (a driver reset): the player then stops
    /// ([`melee_gpu::lost`]).
    pub lost: melee_gpu::lost::Watch,
}

impl Gpu {
    /// The GPU for drawing offscreen.
    pub fn new() -> Gpu {
        Gpu::for_display(None)
    }

    /// The GPU for drawing into windows on `display`, the event loop's connection to the window
    /// system: GL's instance needs it to make a window's surface on Linux (EGL on Wayland or X11).
    /// The adapter is [`melee_gpu::needs::choose`]'s: Vulkan's, DX12's or Metal's, else GL's.
    pub fn for_display(display: Option<Box<dyn wgpu::wgt::WgpuHasDisplayHandle>>) -> Gpu {
        let step = Instant::now();
        let (instance, adapter, chosen) = melee_gpu::needs::choose(display)
            .unwrap_or_else(|e| panic!("no GPU to draw with: {e}"));
        crate::progress::took("the GPU: its backends started and its adapter chosen", step);
        let backend = adapter.get_info().backend;
        let can_fallback_dx12 =
            melee_gpu::needs::allows_dx12_fallback(cfg!(target_os = "windows"), chosen, backend);
        // Once: on Linux a GL GPU started early is made again with the window's display.
        if let Some(line) = opengl_line(chosen, backend)
            && !OPENGL.load(Ordering::Relaxed)
        {
            eprintln!("{line}");
        }
        OPENGL.store(backend == wgpu::Backend::Gl, Ordering::Relaxed);
        let step = Instant::now();
        let (gpu, fell_back) = open_with_dx12_fallback(
            can_fallback_dx12,
            || Gpu::try_with_adapter(instance, adapter, can_fallback_dx12),
            || {
                eprintln!("gpu: Vulkan device creation failed; falling back to DX12");
                Gpu::try_open_dx12()
            },
        )
        .unwrap_or_else(|e| panic!("a GPU device: {e}"));
        if fell_back {
            OPENGL.store(false, Ordering::Relaxed);
        }
        if let Some(line) = take_adapter(
            &gpu.adapter.get_info(),
            &mut SOFTWARE.lock().unwrap_or_else(|e| e.into_inner()),
            &mut START_NOTICE.lock().unwrap_or_else(|e| e.into_inner()),
        ) {
            eprintln!("{line}");
        }
        crate::progress::took("the GPU: its device made", step);
        gpu
    }

    /// Opens a DX12 fallback GPU on Windows after automatic Vulkan selection failed.
    fn try_open_dx12() -> Result<Gpu, String> {
        #[cfg(target_os = "windows")]
        {
            let (instance, adapter) = melee_gpu::needs::choose_dx12()?;
            Gpu::try_with_adapter(instance, adapter, false)
        }
        #[cfg(not(target_os = "windows"))]
        {
            Err("DX12 fallback is only available on Windows".to_owned())
        }
    }

    /// The player's GPU on `adapter`, which `instance` gave.
    #[allow(dead_code)]
    pub fn with_adapter(instance: wgpu::Instance, adapter: wgpu::Adapter) -> Gpu {
        Gpu::try_with_adapter(instance, adapter, false)
            .unwrap_or_else(|e| panic!("a GPU device: {e}"))
    }

    fn try_with_adapter(
        instance: wgpu::Instance,
        adapter: wgpu::Adapter,
        can_fallback_dx12: bool,
    ) -> Result<Gpu, String> {
        let timing = std::env::var("MELEE_GPU_TIMING").map_or(true, |v| v != "0" && v != "off");
        let mut desc = melee_gpu::needs::descriptor(&adapter, "melee-hd", wgpu::Features::empty())
            .map_err(|e| format!("{}: {e}", melee_gpu::needs::describe(&adapter)))?;
        desc.required_features = Gpu::features(&adapter, timing);
        let (device, queue, vulkan_low_latency2) =
            crate::reflex::request_device_with_reflex(&adapter, &desc)
                .map_err(|e| format!("{}: {e}", melee_gpu::needs::describe(&adapter)))?;
        Ok(Gpu::with_device_reflex(
            instance,
            adapter,
            device,
            queue,
            vulkan_low_latency2,
            can_fallback_dx12,
        ))
    }

    /// The features the player asks `adapter` for: dual-source blending, and the driver's
    /// pipeline cache, early depth testing and (with `timing`) timestamps where it has them.
    /// `melee_gpu::testing::FeatureSet::Player` is these with `timing`.
    pub fn features(adapter: &wgpu::Adapter, timing: bool) -> wgpu::Features {
        let timestamps = if timing {
            wgpu::Features::TIMESTAMP_QUERY
        } else {
            wgpu::Features::empty()
        };
        melee_gpu::needs::REQUIRED
            | (adapter.features()
                & (melee_gpu::needs::OPTIONAL | wgpu::Features::PIPELINE_CACHE | timestamps))
    }

    /// The player's GPU for tests, on `melee_gpu::testing`'s device with the player's features
    /// (its GPU timing on), or `None` (skip).
    #[cfg(test)]
    pub fn for_tests() -> Option<Gpu> {
        let (instance, adapter) = melee_gpu::testing::instance_and_adapter()?;
        let (device, queue) = melee_gpu::testing::device(melee_gpu::testing::FeatureSet::Player)?;
        assert_eq!(
            device.features(),
            Gpu::features(&adapter, true),
            "melee_gpu::testing::FeatureSet::Player isn't the player's features"
        );
        Some(Gpu::with_device(instance, adapter, device, queue))
    }

    /// The player's GPU on `device`, made on `adapter` with [`Gpu::features`] (tests take
    /// theirs from [`Gpu::for_tests`]).
    #[cfg(test)]
    pub fn with_device(
        instance: wgpu::Instance,
        adapter: wgpu::Adapter,
        device: wgpu::Device,
        queue: wgpu::Queue,
    ) -> Gpu {
        Gpu::with_device_reflex(instance, adapter, device, queue, false, false)
    }

    fn with_device_reflex(
        instance: wgpu::Instance,
        adapter: wgpu::Adapter,
        device: wgpu::Device,
        queue: wgpu::Queue,
        vulkan_low_latency2: bool,
        can_fallback_dx12: bool,
    ) -> Gpu {
        let timer = melee_gpu::GpuTimer::new(&device, &queue);
        let gpu = describe(&adapter);
        let lost = melee_gpu::lost::Watch::new(&device, move |why| {
            eprintln!("the GPU ({gpu}) was lost: {why}");
        });
        let pipeline_cache = crate::pipelines::shared_driver_cache(&device);
        Gpu {
            instance,
            adapter,
            device,
            queue,
            timer,
            specialized: melee_gpu::SharedSpecialized::default(),
            pipeline_cache,
            vulkan_low_latency2,
            can_fallback_dx12,
            lost,
        }
    }

    /// A renderer on this GPU, leaving its frames on the GPU, with `samples` samples a pixel
    /// (1, or 4 for MSAA), its EFB `scale` times the console's tall and as wide as `aspect`
    /// shows it with square pixels.
    pub fn renderer(&self, scale: u32, samples: u32, aspect: Aspect) -> melee_gpu::Renderer {
        self.maker().renderer(scale, samples, aspect)
    }

    /// Scoped lease on the device's shared driver pipeline cache, initialized lazily on first use.
    /// Hold the returned guard across pipeline creation so idle/shutdown release cannot drop the
    /// cache mid-compile.
    pub(crate) fn pipeline_cache(&self) -> melee_gpu::PipelineCacheLease {
        self.pipeline_cache.lease()
    }

    /// Saves (if dirty) and releases the device's in-memory driver pipeline cache.
    pub(crate) fn flush_and_release_pipeline_cache(&self) {
        self.pipeline_cache.flush_and_release();
    }

    /// What makes renderers on this GPU, to make one on a thread of its own
    /// (`crate::display::Rebuild`).
    pub fn maker(&self) -> Maker {
        Maker {
            device: self.device.clone(),
            queue: self.queue.clone(),
            timer: self.timer.clone(),
            specialized: self.specialized.clone(),
            pipeline_cache: self.pipeline_cache.clone(),
        }
    }
}

/// [`Gpu::renderer`]'s makings, which a thread of its own can hold.
#[derive(Clone)]
pub struct Maker {
    device: wgpu::Device,
    queue: wgpu::Queue,
    timer: Option<melee_gpu::GpuTimer>,
    specialized: melee_gpu::SharedSpecialized,
    pipeline_cache: melee_gpu::SharedPipelineCache,
}

impl Maker {
    /// [`Gpu::renderer`].
    pub fn renderer(&self, scale: u32, samples: u32, aspect: Aspect) -> melee_gpu::Renderer {
        let mut r = melee_gpu::Renderer::with_device_efb(
            self.device.clone(),
            self.queue.clone(),
            scale,
            aspect.efb_width(scale),
            samples,
        );
        r.xfb_on_gpu = true;
        r.xfb_readback = false;
        r.set_timer(self.timer.clone());
        r.share_specialized(Some(self.specialized.clone()));
        self.pipeline_cache.preload();
        r.share_managed_pipeline_cache(self.pipeline_cache.clone());
        r.share_anisotropy(ANISOTROPY.clone());
        r
    }
}

impl Gpu {
    /// Ends a presented frame's GPU timing: its passes' timestamps are read back a few frames
    /// later ([`Gpu::gpu_times`]).
    pub fn end_frame(&self) {
        if let Some(t) = &self.timer {
            t.end_frame(&self.device, &self.queue);
        }
    }

    /// The presented frames' GPU times read back since the last call, oldest first.
    pub fn gpu_times(&self) -> Vec<melee_gpu::gpu_time::FrameGpu> {
        self.timer
            .as_ref()
            .map_or_else(Vec::new, melee_gpu::GpuTimer::collect)
    }

    /// Appends the presented frames' GPU times read back since the last call, oldest first, into
    /// `out` without allocating on the steady-state present path.
    pub fn gpu_times_into(&self, out: &mut Vec<melee_gpu::gpu_time::FrameGpu>) {
        if let Some(t) = &self.timer {
            t.collect_into(out);
        }
    }
}

const BLIT: &str = r#"
@group(0) @binding(0) var frame: texture_2d<f32>;
@group(0) @binding(1) var smp: sampler;

struct Out {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs(@builtin(vertex_index) i: u32) -> Out {
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    var o: Out;
    o.pos = vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
    o.uv = vec2<f32>(p.x, 1.0 - p.y);
    return o;
}

@fragment
fn fs(i: Out) -> @location(0) vec4<f32> {
    return textureSample(frame, smp, i.uv);
}
"#;

/// The notice over the picture when the Screen filter's preset fails, to load or drawing: a
/// line naming it and why, for [`NOTICE_TIME`] from when the present first finds it failed
/// (the panel and the log say so too). Each failure is told once, until the preset is dropped
/// or loads again.
#[derive(Default)]
pub struct PresetNotice {
    /// The failure last found: the preset and why.
    seen: Option<(std::path::PathBuf, String)>,
    /// The line shown, and since when.
    shown: Option<(String, Instant)>,
}

impl PresetNotice {
    /// Takes what the present found of the preset `screen` asks for at `now`: a failure not
    /// told yet raises the notice.
    pub fn found(
        &mut self,
        screen: &melee_gpu::post::Screen,
        state: &melee_gpu::preset::State,
        now: Instant,
    ) {
        if let melee_gpu::preset::State::Failed(why) = state
            && let Some(source) = screen.preset()
        {
            let path = source.path();
            if self
                .seen
                .as_ref()
                .is_none_or(|(p, w)| p != &path || w != why)
            {
                self.shown = Some((crate::front::preset_notice(&path, why), now));
                self.seen = Some((path, why.clone()));
            }
        } else {
            self.seen = None;
            self.shown = None;
        }
    }

    /// The notice's line at `now`, while it's shown.
    pub fn line(&mut self, now: Instant) -> Option<&str> {
        if self
            .shown
            .as_ref()
            .is_some_and(|(_, at)| now.saturating_duration_since(*at) >= NOTICE_TIME)
        {
            self.shown = None;
        }
        self.shown.as_ref().map(|(line, _)| line.as_str())
    }
}

/// Builds an `egui::RawInput` for standalone overlays at physical size `w` by `h` and window
/// DPI scale factor `scale`, returning the input and effective `pixels_per_point`.
pub(crate) fn overlay_input(
    ctx: &egui::Context,
    w: u32,
    h: u32,
    scale: f32,
) -> (egui::RawInput, f32) {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let ppp = scale * ctx.zoom_factor();
    let mut input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(w as f32, h as f32) / ppp,
        )),
        ..Default::default()
    };
    input
        .viewports
        .entry(egui::ViewportId::ROOT)
        .or_default()
        .native_pixels_per_point = Some(scale);
    (input, ppp)
}

/// Draws the notice's `line` over the picture in `view` (`w` by `h`), centered near its top, on
/// one line (cut short, if it's wider than the window).
pub fn draw_notice(
    painter: &mut crate::ui::Painter,
    gpu: &Gpu,
    line: &str,
    view: &wgpu::TextureView,
    w: u32,
    h: u32,
    scale: f32,
) -> Option<wgpu::SubmissionIndex> {
    let (input, _) = overlay_input(&painter.ctx, w, h, scale);
    let size = input.screen_rect.expect("overlay screen rect").size();
    // Laid out and painted directly rather than in an egui area, which fades in and is placed by
    // its last frame's size: the notice is whole and in place from its first frame.
    let out = painter.ctx.run_ui(input, |ui| {
        let p = ui.ctx().layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::new("preset-notice"),
        ));
        let margin = egui::vec2(12.0, 8.0);
        let mut job = egui::text::LayoutJob::single_section(
            line.to_owned(),
            egui::TextFormat::simple(
                egui::TextStyle::Body.resolve(ui.style()),
                egui::Color32::WHITE,
            ),
        );
        job.wrap = egui::text::TextWrapping::truncate_at_width(size.x * 0.9 - 2.0 * margin.x);
        let galley = p.layout_job(job);
        let top = (size.y * 0.04).round();
        let rect = egui::Rect::from_min_size(
            egui::pos2(((size.x - galley.size().x) / 2.0).round() - margin.x, top),
            galley.size() + 2.0 * margin,
        );
        p.rect_filled(rect, 4.0, egui::Color32::from_black_alpha(210));
        p.galley(rect.min + margin, galley, egui::Color32::WHITE);
    });
    painter.paint(gpu, out, view, w, h)
}

/// Maximum cached `(Texture -> (TextureView, BindGroup))` entries on [`Blit`]: sized to 4 so a
/// rolling 3-frame consumer window (`AHEAD = 2` + `last_image` + rendering slot) stays 100% cache
/// hit without pinning orphaned XFB textures across resolution changes.
const BLIT_CACHE_CAP: usize = 4;

struct BlitCacheEntry {
    texture: wgpu::Texture,
    _view: wgpu::TextureView,
    group: wgpu::BindGroup,
}

#[derive(Default)]
struct BlitBindCache {
    entries: Vec<BlitCacheEntry>,
    #[cfg(test)]
    hits: u64,
    #[cfg(test)]
    misses: u64,
}

impl BlitBindCache {
    fn clear(&mut self) {
        self.entries.clear();
    }

    fn get_or_insert(
        &mut self,
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        sampler: &wgpu::Sampler,
        frame: &wgpu::Texture,
    ) -> wgpu::BindGroup {
        let size = frame.size();
        let format = frame.format();
        // Drop old-resolution or old-format XFB textures immediately on resize/format change.
        self.entries
            .retain(|e| e.texture.size() == size && e.texture.format() == format);
        if let Some(pos) = self.entries.iter().position(|e| e.texture == *frame) {
            if pos > 0 {
                let entry = self.entries.remove(pos);
                self.entries.insert(0, entry);
            }
            #[cfg(test)]
            {
                self.hits += 1;
            }
            return self.entries[0].group.clone();
        }
        let fview = frame.create_view(&Default::default());
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&fview),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(sampler),
                },
            ],
        });
        self.entries.insert(
            0,
            BlitCacheEntry {
                texture: frame.clone(),
                _view: fview,
                group: group.clone(),
            },
        );
        self.entries.truncate(BLIT_CACHE_CAP);
        #[cfg(test)]
        {
            self.misses += 1;
        }
        group
    }
}

/// The blit's pipeline and sampler for one target format.
pub struct Blit {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    format: wgpu::TextureFormat,
    /// Small LRU cache of per-XFB-slot `(TextureView, BindGroup)` pairs so steady-state blits
    /// don't allocate new GPU descriptors every frame at 144–240 Hz.
    bind_cache: Mutex<BlitBindCache>,
    /// The present's filters' passes, made the first time one is on ([`set_filters`]).
    post: Mutex<Option<melee_gpu::post::Post>>,
    /// Cached copy of [`FILTERS`] keyed by [`FILTERS_VER`] so steady-state frames don't clone
    /// `Screen::Preset(PathBuf)` on every present.
    filters_cache: Mutex<(u64, melee_gpu::post::Filters)>,
    /// The notice of a preset that failed, which the window draws over the picture.
    notice: Mutex<PresetNotice>,
}

impl Blit {
    pub fn new(gpu: &Gpu, format: wgpu::TextureFormat) -> Blit {
        let device = &gpu.device;
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("blit"),
            source: wgpu::ShaderSource::Wgsl(BLIT.into()),
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let cache = gpu.pipeline_cache();
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("blit"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: cache.as_ref(),
        });
        Blit {
            pipeline,
            layout,
            sampler,
            format,
            bind_cache: Mutex::new(BlitBindCache::default()),
            post: Mutex::new(None),
            filters_cache: Mutex::new((u64::MAX, melee_gpu::post::Filters::OFF)),
            notice: Mutex::new(PresetNotice::default()),
        }
    }

    /// Runs `f` with the current [`FILTERS`] and its [`FILTERS_VER`], refreshing the per-`Blit`
    /// cache only when [`FILTERS_VER`] advances.
    fn with_filters<R>(&self, f: impl FnOnce(u64, &melee_gpu::post::Filters) -> R) -> R {
        let mut cache = self.filters_cache.lock().unwrap_or_else(|e| e.into_inner());
        let ver = FILTERS_VER.load(Ordering::Acquire);
        if cache.0 != ver {
            let guard = FILTERS.lock().unwrap_or_else(|e| e.into_inner());
            cache.1.clone_from(&guard);
            cache.0 = FILTERS_VER.load(Ordering::Acquire);
        }
        f(cache.0, &cache.1)
    }

    /// The notice of a preset that failed, at `now`, while it's shown.
    pub fn notice(&self, now: Instant) -> Option<String> {
        self.notice
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .line(now)
            .map(str::to_owned)
    }

    /// Draws `frame` into `view` (`w` by `h`), letterboxed to the aspect ratio shown; with no
    /// frame, only the black around it. With Supersampling or Sharpening on, through their
    /// passes ([`melee_gpu::post`]); else the plain blit. Submits directly and returns the
    /// queue submission index.
    pub fn draw(
        &self,
        gpu: &Gpu,
        frame: Option<&wgpu::Texture>,
        view: &wgpu::TextureView,
        w: u32,
        h: u32,
    ) -> Option<wgpu::SubmissionIndex> {
        self.with_filters(|ver, filters| {
            self.draw_filtered_ver(gpu, frame, view, w, h, ver, filters)
        })
    }

    /// Encodes [`Blit::draw`] into `encoder` without submitting it so the caller can fold
    /// [`melee_gpu::GpuTimer::end_frame_into`] into the same submission.
    pub fn encode(
        &self,
        gpu: &Gpu,
        encoder: &mut wgpu::CommandEncoder,
        frame: Option<&wgpu::Texture>,
        view: &wgpu::TextureView,
        w: u32,
        h: u32,
    ) {
        self.with_filters(|ver, filters| {
            self.encode_filtered(gpu, encoder, frame, view, (w, h), ver, filters)
        });
    }

    /// [`Blit::draw`] through `filters`.
    #[cfg(test)]
    fn draw_filtered(
        &self,
        gpu: &Gpu,
        frame: Option<&wgpu::Texture>,
        view: &wgpu::TextureView,
        w: u32,
        h: u32,
        filters: &melee_gpu::post::Filters,
    ) -> Option<wgpu::SubmissionIndex> {
        let ver = FILTERS_VER.load(Ordering::Acquire);
        self.draw_filtered_ver(gpu, frame, view, w, h, ver, filters)
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_filtered_ver(
        &self,
        gpu: &Gpu,
        frame: Option<&wgpu::Texture>,
        view: &wgpu::TextureView,
        w: u32,
        h: u32,
        ver: u64,
        filters: &melee_gpu::post::Filters,
    ) -> Option<wgpu::SubmissionIndex> {
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        self.encode_filtered(gpu, &mut encoder, frame, view, (w, h), ver, filters);
        let submission = {
            let _g = melee_gpu::lost::guard(melee_gpu::lost::Op::QueueSubmit);
            gpu.queue.submit([encoder.finish()])
        };
        Some(submission)
    }

    /// Encodes [`Blit::draw`] through `filters` into `encoder`.
    #[allow(clippy::too_many_arguments)]
    fn encode_filtered(
        &self,
        gpu: &Gpu,
        encoder: &mut wgpu::CommandEncoder,
        frame: Option<&wgpu::Texture>,
        view: &wgpu::TextureView,
        (w, h): (u32, u32),
        ver: u64,
        filters: &melee_gpu::post::Filters,
    ) {
        let device = &gpu.device;
        if let Some(frame) = frame
            && !filters.is_off()
        {
            self.bind_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
            let mut post = self.post.lock().unwrap_or_else(|e| e.into_inner());
            let post = post.get_or_insert_with(|| {
                let cache = gpu.pipeline_cache();
                melee_gpu::post::Post::with_cache(device, self.format, cache.as_ref())
            });
            post.draw_into(
                device,
                &gpu.queue,
                encoder,
                frame,
                view,
                picture(w, h),
                filters,
                gpu.timer.as_ref(),
            );
            let (state, loading_since) = post.preset_status();
            if FILTERS_VER.load(Ordering::Acquire) == ver {
                *PRESET_LOADING.lock().unwrap_or_else(|e| e.into_inner()) = loading_since;
                (self.notice.lock().unwrap_or_else(|e| e.into_inner())).found(
                    &filters.screen,
                    &state,
                    Instant::now(),
                );
                let mut preset = PRESET.lock().unwrap_or_else(|e| e.into_inner());
                if preset
                    .as_ref()
                    .is_none_or(|(v, f, s)| *v != ver || f != filters || s != &state)
                {
                    *preset = Some((ver, filters.clone(), state));
                }
            }
            return;
        }
        if filters.is_off()
            && let Some(post) = self.post.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
        {
            // Drop any unused preset and post-processing intermediates only when filters are off
            // (a blank flicker-scan frame `frame = None` with filters on must keep the loader).
            post.forget_preset(device, &gpu.queue);
            post.release_unused(&melee_gpu::post::Filters::OFF);
            *PRESET_LOADING.lock().unwrap_or_else(|e| e.into_inner()) = None;
            *PRESET.lock().unwrap_or_else(|e| e.into_inner()) = None;
            (self.notice.lock().unwrap_or_else(|e| e.into_inner())).found(
                &melee_gpu::post::Screen::None,
                &melee_gpu::preset::State::Off,
                Instant::now(),
            );
        }
        let group = frame.map(|frame| {
            self.bind_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_or_insert(device, &self.layout, &self.sampler, frame)
        });
        let time = gpu
            .timer
            .as_ref()
            .and_then(|t| t.pass(melee_gpu::gpu_time::Stage::Present));
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("present"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                timestamp_writes: melee_gpu::gpu_time::writes(&time),
                ..Default::default()
            });
            if let Some(group) = &group {
                let [x, y, vw, vh] = picture(w, h);
                pass.set_viewport(x, y, vw, vh, 0.0, 1.0);
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, group, &[]);
                pass.draw(0..3, 0..1);
            }
        }
    }
}

/// Where the frame goes in an image `w` by `h`, letterboxed to `aspect`: left, top, width and
/// height, clamped cleanly inside `[0, w] × [0, h]`.
fn picture_for(w: u32, h: u32, aspect: f32) -> [f32; 4] {
    let (sw, sh) = (w as f32, h as f32);
    let scale = (sw / aspect).min(sh);
    let vw = (aspect * scale).min(sw);
    let vh = scale.min(sh);
    let x = ((sw - vw) / 2.0).max(0.0);
    let y = ((sh - vh) / 2.0).max(0.0);
    [x, y, vw.min(sw - x), vh.min(sh - y)]
}

/// Where the frame goes in an image `w` by `h`, letterboxed to the aspect ratio shown: left,
/// top, width and height.
pub fn picture(w: u32, h: u32) -> [f32; 4] {
    let aspect = *ASPECT.lock().unwrap_or_else(|e| e.into_inner());
    picture_for(w, h, aspect)
}

/// The window and its swap chain.
pub struct Shown {
    pub window: Arc<Window>,
    surface: Option<wgpu::Surface<'static>>,
    config: wgpu::SurfaceConfiguration,
    blit: Blit,
    /// Draws the notice of a preset that failed, while it's shown.
    notice: Option<crate::ui::Painter>,
    /// The present modes the display has.
    modes: Vec<wgpu::PresentMode>,
    /// The caller's requested present mode (preserved across surface loss/recreation).
    requested_present: Present,
    /// Set after `Suboptimal` so the swapchain reconfigures cleanly before the next acquire.
    reconfigure_needed: bool,
    /// Consecutive `Timeout` retries scheduled so paused windows recover without spinning.
    timeout_retries: u8,
    /// The flicker scan can copy its images (else it draws the frame again).
    copyable: bool,
    /// When presented frames reached the screen, where the system says
    /// ([`crate::feedback`]), the presents numbered from 1, the frames shown that a present
    /// polled before the caller asked, and the refresh period when the display is known to be
    /// fixed.
    feedback: crate::feedback::Feedback,
    /// Per-monitor hardware vblank clock (Windows DXGI `IDXGIOutput::WaitForVBlank()`, a no-op
    /// elsewhere), shared across Vulkan and DX12 so JIT scheduling locks to the window's monitor.
    vblank: crate::timing::VblankClock,
    /// Clean-room NVIDIA Reflex controller (`VK_NV_low_latency2` on Vulkan, dynamic `nvapi64.dll`
    /// on DX12, zero-cost no-op on other GPUs/backends).
    reflex: crate::reflex::Reflex,
    /// Caller's requested Reflex mode (re-applied across swapchain reconfigurations).
    requested_reflex: crate::reflex::ReflexMode,
    presents: u64,
    /// Presents numbered `<= steer_after` were submitted before the latest monitor/refresh switch
    /// so any late OS feedback for them still updates latency logs without steering pacing.
    steer_after: u64,
    displayed: Vec<crate::feedback::Displayed>,
    fixed_period: Option<Duration>,
    /// Next retry time when surface recreation failed transiently, plus backoff & once-log state.
    surface_retry_at: Option<Instant>,
    surface_backoff: Duration,
    surface_failed_logged: bool,
}

/// The window's icon (icon/window.rgba, 64 by 64 RGBA pixels, which icon/make.py draws).
fn window_icon() -> winit::window::Icon {
    const RGBA: &[u8] = include_bytes!("../icon/window.rgba");
    winit::window::Icon::from_rgba(RGBA.to_vec(), 64, 64).expect("the window icon")
}

/// The window's attributes: its title, icon and first size, borderless fullscreen on its monitor
/// when `fullscreen`.
pub fn window_attributes(fullscreen: bool) -> winit::window::WindowAttributes {
    let (w, h) = *SIZE.lock().unwrap_or_else(|e| e.into_inner());
    Window::default_attributes()
        .with_title(crate::channel::title())
        .with_window_icon(Some(window_icon()))
        .with_inner_size(winit::dpi::PhysicalSize::new(w, h))
        .with_fullscreen(fullscreen.then_some(Fullscreen::Borderless(None)))
}

fn clamp_surface_size(gpu: &Gpu, width: u32, height: u32) -> (u32, u32) {
    let max_dim = gpu.device.limits().max_texture_dimension_2d.max(1);
    (width.clamp(1, max_dim), height.clamp(1, max_dim))
}

/// Outcome of configuring a swapchain surface under wgpu validation and out-of-memory error
/// scopes.
#[derive(Debug, PartialEq, Eq)]
enum SurfaceConfigure {
    Configured,
    /// Transient `GpuWaitTimeout` while the GPU was busy compiling or drawing; retry on next redraw.
    Timeout,
    /// Hard validation, out-of-memory, or device-loss error during surface configuration.
    Failed(String),
}

/// Classifies the outcome of `surface.configure` from its `Validation` and `OutOfMemory` error
/// scopes and the device-lost flag.
fn classify_surface_configure(
    val_err: Option<wgpu::Error>,
    oom_err: Option<wgpu::Error>,
    device_lost: bool,
) -> SurfaceConfigure {
    let Some(err) = oom_err.or(val_err) else {
        if device_lost {
            return SurfaceConfigure::Failed("device lost during surface configuration".to_owned());
        }
        return SurfaceConfigure::Configured;
    };
    if device_lost {
        return SurfaceConfigure::Failed(format!(
            "device lost during surface configuration: {err}"
        ));
    }
    if matches!(
        &err,
        wgpu::Error::Validation { description, .. }
            if description.contains("Failed to wait for GPU to come idle")
    ) {
        return SurfaceConfigure::Timeout;
    }
    SurfaceConfigure::Failed(err.to_string())
}

/// Configures `surface` on `gpu` under the watchdog and both `Validation` and `OutOfMemory` error
/// scopes, returning a structured outcome so initial window creation can fall back to DX12 on hard
/// Vulkan surface configuration or swapchain allocation errors while runtime reconfigures still
/// defer transient timeouts.
fn try_configure_surface(
    gpu: &Gpu,
    surface: &wgpu::Surface<'_>,
    config: &wgpu::SurfaceConfiguration,
) -> SurfaceConfigure {
    let _scope_lock = melee_gpu::preset::lock_error_scope();
    let val_scope = gpu.device.push_error_scope(wgpu::ErrorFilter::Validation);
    let oom_scope = gpu.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    {
        let _g = melee_gpu::lost::guard(melee_gpu::lost::Op::SurfaceConfigure);
        surface.configure(&gpu.device, config);
    }
    // Pop in LIFO order: inner (`OutOfMemory`) first, outer (`Validation`) second.
    let oom_err = pollster::block_on(oom_scope.pop());
    let val_err = pollster::block_on(val_scope.pop());
    classify_surface_configure(val_err, oom_err, gpu.lost.lost())
}

/// Retries a pending swapchain configuration before `surface.get_current_texture()`.
///
/// `reconfigure` returns `true` once `surface.configure` succeeded and `false` if configuration is
/// still pending (for example, after a repeated transient `GpuWaitTimeout`). Returns `false`
/// whenever `reconfigure_needed` remains `true` or the window has zero area, so callers skip
/// `surface.get_current_texture()` cleanly instead of panicking on an unconfigured surface.
fn ensure_surface_configured(
    reconfigure_needed: &mut bool,
    size: (u32, u32),
    reconfigure: impl FnOnce(u32, u32) -> bool,
) -> bool {
    if !*reconfigure_needed {
        return true;
    }
    if size.0 == 0 || size.1 == 0 {
        return false;
    }
    let configured = reconfigure(size.0, size.1);
    *reconfigure_needed = !configured;
    configured
}

/// Configures `surface` on `gpu` under the watchdog and a validation error scope, returning
/// `false` if wgpu hit a transient `GpuWaitTimeout` while the GPU was busy compiling or drawing.
fn configure_surface(
    gpu: &Gpu,
    surface: &wgpu::Surface<'_>,
    config: &wgpu::SurfaceConfiguration,
) -> bool {
    match try_configure_surface(gpu, surface, config) {
        SurfaceConfigure::Configured => true,
        SurfaceConfigure::Timeout => false,
        SurfaceConfigure::Failed(_) if gpu.lost.lost() => true,
        SurfaceConfigure::Failed(err) => panic!("wgpu error: {err}\n"),
    }
}

/// Maps an initial `try_configure_surface` outcome into `Ok(configured)` (true if configured now,
/// false if a transient `GpuWaitTimeout` should retry on the next redraw) or `Err` so automatic
/// Windows Vulkan selection can drop the surface and fall back to DX12.
fn initial_configure_result(outcome: SurfaceConfigure, adapter_desc: &str) -> Result<bool, String> {
    match outcome {
        SurfaceConfigure::Configured => Ok(true),
        SurfaceConfigure::Timeout => Ok(false),
        SurfaceConfigure::Failed(err) => Err(format!(
            "{adapter_desc}: failed to configure window surface ({err})"
        )),
    }
}

struct InitialSurface {
    surface: wgpu::Surface<'static>,
    caps: wgpu::SurfaceCapabilities,
    config: wgpu::SurfaceConfiguration,
    configured: bool,
    copyable: bool,
}

impl Shown {
    /// The window, borderless fullscreen on its monitor when `fullscreen`.
    pub fn new(gpu: &mut Gpu, event_loop: &ActiveEventLoop, fullscreen: bool) -> Shown {
        let window = Arc::new(
            event_loop
                .create_window(window_attributes(fullscreen))
                .expect("a window"),
        );
        Shown::with_window(gpu, window)
    }

    /// Creates a swapchain surface, selects a supported format, and runs the initial
    /// `surface.configure` on `gpu`. Drops the surface before returning `Err` if any step fails so
    /// a DX12 fallback never sees an in-use HWND.
    fn try_open_and_configure_surface(
        gpu: &Gpu,
        window: Arc<Window>,
        requested_present: Present,
    ) -> Result<InitialSurface, String> {
        let adapter_desc = describe(&gpu.adapter);
        let surface = gpu
            .instance
            .create_surface(window.clone())
            .map_err(|e| format!("{adapter_desc}: failed to create window surface ({e})"))?;
        let caps = surface.get_capabilities(&gpu.adapter);
        let format = pick_surface_format(&caps.formats, &adapter_desc)?;
        let size = window.inner_size();
        let (width, height) = clamp_surface_size(gpu, size.width, size.height);
        let present_mode = requested_present.mode(&caps.present_modes);
        let copyable =
            SCANNED.load(Ordering::Relaxed) && caps.usages.contains(wgpu::TextureUsages::COPY_SRC);
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | if copyable {
                    wgpu::TextureUsages::COPY_SRC
                } else {
                    wgpu::TextureUsages::empty()
                },
            format,
            width,
            height,
            present_mode,
            desired_maximum_frame_latency: 1,
            alpha_mode: caps
                .alpha_modes
                .first()
                .copied()
                .unwrap_or(wgpu::CompositeAlphaMode::Auto),
            view_formats: vec![],
            color_space: wgpu::SurfaceColorSpace::Auto,
        };
        let configured =
            initial_configure_result(try_configure_surface(gpu, &surface, &config), &adapter_desc)?;
        Ok(InitialSurface {
            surface,
            caps,
            config,
            configured,
            copyable,
        })
    }

    /// The window `window` (opened before the GPU was up, [`crate::early`]), drawn on `gpu`
    /// from now. If Windows automatic backend selection chose Vulkan and surface creation, format
    /// selection, or initial `surface.configure` fails, switches `gpu` to DX12 and retries before
    /// any device-owned renderers are created.
    pub fn with_window(gpu: &mut Gpu, window: Arc<Window>) -> Shown {
        let requested_present = *PRESENT.lock().unwrap_or_else(|e| e.into_inner());
        let ((initial, fallback_gpu), fell_back) = open_with_dx12_fallback(
            gpu.can_fallback_dx12,
            || {
                Shown::try_open_and_configure_surface(gpu, window.clone(), requested_present)
                    .map(|s| (s, None))
            },
            || {
                eprintln!("gpu: Vulkan window surface unavailable; falling back to DX12");
                let dx_gpu = Gpu::try_open_dx12()?;
                let surface_ready = Shown::try_open_and_configure_surface(
                    &dx_gpu,
                    window.clone(),
                    requested_present,
                )?;
                Ok((surface_ready, Some(dx_gpu)))
            },
        )
        .unwrap_or_else(|e| panic!("{e}"));
        if let Some(dx_gpu) = fallback_gpu {
            *gpu = dx_gpu;
        }
        if fell_back {
            OPENGL.store(false, Ordering::Relaxed);
            if let Some(line) = take_adapter(
                &gpu.adapter.get_info(),
                &mut SOFTWARE.lock().unwrap_or_else(|e| e.into_inner()),
                &mut START_NOTICE.lock().unwrap_or_else(|e| e.into_inner()),
            ) {
                eprintln!("{line}");
            }
        }
        let InitialSurface {
            surface,
            caps,
            config,
            configured,
            copyable,
        } = initial;
        let format = config.format;
        let present_mode = config.present_mode;
        let blit = Blit::new(gpu, format);
        eprintln!(
            "window: {}x{}, {present_mode:?}, {}",
            config.width,
            config.height,
            describe(&gpu.adapter)
        );
        let feedback = crate::feedback::Feedback::new(&gpu.adapter, &surface, &window);
        let vblank = crate::timing::VblankClock::new(&window);
        let requested_reflex = *REFLEX.lock().unwrap_or_else(|e| e.into_inner());
        let reflex = crate::reflex::Reflex::new(
            &gpu.adapter,
            &gpu.device,
            Some(&surface),
            gpu.vulkan_low_latency2,
            requested_reflex,
        );
        REFLEX_STATUS.store(reflex.status().code(), Ordering::Relaxed);
        if let crate::reflex::ReflexStatus::Active(kind) = reflex.status()
            && let Some(label) = kind.label()
        {
            eprintln!("NVIDIA Reflex: {label} ({requested_reflex})");
        }
        Shown {
            window,
            surface: Some(surface),
            config,
            blit,
            notice: None,
            modes: caps.present_modes,
            requested_present,
            reconfigure_needed: !configured,
            timeout_retries: 0,
            copyable,
            feedback,
            vblank,
            reflex,
            requested_reflex,
            presents: 0,
            steer_after: 0,
            displayed: Vec::new(),
            fixed_period: None,
            surface_retry_at: None,
            surface_backoff: Duration::from_millis(50),
            surface_failed_logged: false,
        }
    }

    /// Next deadline to retry recreating a lost surface while paused/idle, if recreation failed.
    pub fn surface_retry_at(&self) -> Option<Instant> {
        self.surface_retry_at
    }

    /// The window's presentation feedback.
    pub fn feedback(&self) -> &crate::feedback::Feedback {
        &self.feedback
    }

    /// The window's per-monitor refresh grid: Windows DXGI `WaitForVBlank` where active, else the
    /// presentation feedback's refresh grid (Wayland `wp_presentation`, macOS `CADisplayLink`).
    pub fn refresh_grid(&self) -> Option<crate::jit::Grid> {
        self.vblank.grid().or_else(|| self.feedback.grid())
    }

    /// Keeps the per-monitor vblank clock locked to this window's current monitor after moves,
    /// resizes, or display changes.
    pub fn sync_vblank_monitor(&self) {
        self.vblank.sync_monitor(&self.window);
    }

    /// Ends the presentation feedback and per-monitor vblank clock while the event loop's display
    /// connection still lives ([`crate::feedback::Feedback::end`]).
    pub fn end_feedback(&mut self) {
        self.feedback.end();
        self.vblank.stop();
    }

    /// Leaks the presentation feedback, if it's still open, without touching it: for after the
    /// event loop's display connection is gone ([`crate::feedback::Feedback::forget`]). The
    /// per-monitor vblank clock has no display-connection dependency and still stops cleanly.
    pub fn forget_feedback(&mut self) {
        self.feedback.forget();
        self.vblank.stop();
    }

    /// Clears any cached display refresh grid after the window moves to another monitor or
    /// changes refresh rate ([`crate::feedback::Feedback::reset_grid`]) and prevents already
    /// buffered or late-arriving pre-move feedback samples from steering pacing while keeping
    /// their log timestamps.
    pub fn reset_feedback_grid(&mut self) {
        self.feedback.reset_grid();
        self.vblank.reset();
        self.steer_after = self.presents;
        for d in &mut self.displayed {
            d.steers_pacing = false;
        }
    }

    /// The display's refresh period while it's known to be fixed, else None: a frame's time can
    /// then be worked back from a later refresh's.
    pub fn set_fixed_period(&mut self, period: Option<Duration>) {
        self.fixed_period = period;
    }

    /// Drains the presents that reached the screen since the last call into `out`, retaining both
    /// buffers' capacity.
    pub fn drain_displayed(&mut self, out: &mut Vec<crate::feedback::Displayed>) {
        self.poll_displayed();
        out.clear();
        out.append(&mut self.displayed);
    }

    /// Polls and discards OS present-feedback completions while paused so they don't pile up.
    pub fn discard_displayed(&mut self) {
        self.poll_displayed();
        self.displayed.clear();
    }

    fn poll_displayed(&mut self) {
        const MAX_DISPLAYED: usize = 64;
        if let Some(surface) = &self.surface {
            let prev = self.displayed.len();
            self.feedback
                .poll_into(surface, self.fixed_period, &mut self.displayed);
            for d in &mut self.displayed[prev..] {
                if d.number <= self.steer_after {
                    d.steers_pacing = false;
                }
            }
        }
        if self.displayed.len() > MAX_DISPLAYED {
            let excess = self.displayed.len() - MAX_DISPLAYED;
            self.displayed.drain(..excess);
        }
    }

    /// Reconfigures the swap chain under the GPU watchdog, skipped once the device is lost.
    /// Captures transient `GpuWaitTimeout` validation errors while the GPU is busy compiling
    /// pipelines or drawing ahead and retries on the next redraw instead of aborting. Returns
    /// `true` once the surface is configured and ready for `get_current_texture()`, or `false` if
    /// configuration is still pending.
    fn configure(&mut self, gpu: &Gpu) -> bool {
        if gpu.lost.lost() {
            self.reconfigure_needed = true;
            return false;
        }
        let Some(surface) = &self.surface else {
            self.reconfigure_needed = true;
            return false;
        };
        if !configure_surface(gpu, surface, &self.config) {
            self.reconfigure_needed = true;
            self.window.request_redraw();
            return false;
        }
        if gpu.lost.lost() {
            self.reconfigure_needed = true;
            return false;
        }
        self.reconfigure_needed = false;
        self.reflex
            .configure(self.requested_reflex, self.surface.as_ref(), true);
        REFLEX_STATUS.store(self.reflex.status().code(), Ordering::Relaxed);
        true
    }

    fn record_surface_retry(&mut self, why: &str) {
        if !self.surface_failed_logged {
            eprintln!("window surface lost and could not be recreated yet: {why}");
            self.surface_failed_logged = true;
        }
        let now = Instant::now();
        self.surface_retry_at = Some(now + self.surface_backoff);
        self.surface_backoff = (self.surface_backoff * 2).min(Duration::from_millis(500));
    }

    /// Recreates the window's swap-chain surface after `CurrentSurfaceTexture::Lost`, dropping
    /// the old surface first so Vulkan/DXGI never report the window in use, preserving the
    /// surface format when still supported (or rebuilding `Blit` if it changed), and rebinding
    /// presentation feedback.
    fn recreate_surface(&mut self, gpu: &Gpu) {
        if gpu.lost.lost() {
            return;
        }
        if let Some(surface) = &self.surface {
            self.reflex.disable_on_surface(surface);
        }
        self.feedback.end_surface();
        self.surface = None;
        let surface = match gpu.instance.create_surface(self.window.clone()) {
            Ok(s) => s,
            Err(e) => {
                self.record_surface_retry(&e.to_string());
                return;
            }
        };
        let caps = surface.get_capabilities(&gpu.adapter);
        if caps.formats.is_empty() {
            self.record_surface_retry("no supported surface formats");
            return;
        }
        let format = if caps.formats.contains(&self.config.format) {
            self.config.format
        } else {
            caps.formats
                .iter()
                .copied()
                .find(|f| !f.is_srgb())
                .unwrap_or(caps.formats[0])
        };
        let present_mode = self.requested_present.mode(&caps.present_modes);
        let copyable =
            SCANNED.load(Ordering::Relaxed) && caps.usages.contains(wgpu::TextureUsages::COPY_SRC);
        let size = self.window.inner_size();
        let (width, height) = clamp_surface_size(gpu, size.width, size.height);
        self.config.format = format;
        self.config.width = width;
        self.config.height = height;
        self.config.present_mode = present_mode;
        self.config.usage = wgpu::TextureUsages::RENDER_ATTACHMENT
            | if copyable {
                wgpu::TextureUsages::COPY_SRC
            } else {
                wgpu::TextureUsages::empty()
            };
        self.config.alpha_mode = caps
            .alpha_modes
            .first()
            .copied()
            .unwrap_or(wgpu::CompositeAlphaMode::Auto);
        self.modes = caps.present_modes;
        self.copyable = copyable;
        let configured = configure_surface(gpu, &surface, &self.config);
        if self.blit.format != format {
            self.blit = Blit::new(gpu, format);
            self.notice = None;
        }
        self.feedback.retire_pending(self.presents);
        self.feedback
            .rebind_surface(&gpu.adapter, &surface, &self.window);
        self.displayed.clear();
        self.surface = Some(surface);
        if configured {
            self.reflex
                .configure(self.requested_reflex, self.surface.as_ref(), true);
            REFLEX_STATUS.store(self.reflex.status().code(), Ordering::Relaxed);
        }
        self.reconfigure_needed = !configured;
        self.timeout_retries = 0;
        self.surface_retry_at = None;
        self.surface_backoff = Duration::from_millis(50);
        self.surface_failed_logged = false;
        self.window.request_redraw();
    }

    /// Acquires the swap chain's next image under the GPU watchdog. Reconfigures when the
    /// surface is outdated (or after a prior `Suboptimal`) using the current window size and
    /// recreates the surface when it is lost; `Timeout`, `Occluded`, and `Validation` skip the
    /// frame without calling `surface.configure` (which invokes an unbounded `vkDeviceWaitIdle` on
    /// Vulkan and would wedge immediately after a driver fault or on a hidden Wayland window).
    fn acquire(&mut self, gpu: &Gpu) -> Option<wgpu::SurfaceTexture> {
        if gpu.lost.lost() {
            return None;
        }
        if self.surface.is_none() {
            if self.surface_retry_at.is_none_or(|at| Instant::now() >= at) {
                self.recreate_surface(gpu);
            }
            return None;
        }
        // Consume any prior `Timeout` retry deadline as soon as the retry runs so a subsequent
        // `Occluded` or `Validation` result does not leave an expired deadline spinning redraws.
        self.surface_retry_at = None;
        if self.reconfigure_needed {
            let size = self.window.inner_size();
            let mut pending = true;
            let configured = ensure_surface_configured(
                &mut pending,
                (size.width, size.height),
                |width, height| {
                    let (w, h) = clamp_surface_size(gpu, width, height);
                    self.config.width = w;
                    self.config.height = h;
                    self.configure(gpu)
                },
            );
            self.reconfigure_needed = pending;
            if !configured {
                return None;
            }
        }
        let surface = self.surface.as_ref()?;
        let tex = {
            let _g = melee_gpu::lost::guard(melee_gpu::lost::Op::SurfaceAcquire);
            surface.get_current_texture()
        };
        match tex {
            wgpu::CurrentSurfaceTexture::Success(t) => {
                self.timeout_retries = 0;
                self.surface_retry_at = None;
                Some(t)
            }
            wgpu::CurrentSurfaceTexture::Suboptimal(t) => {
                self.timeout_retries = 0;
                self.surface_retry_at = None;
                // Only schedule a reconfigure when the clamped window size actually differs from
                // the configured swap chain; some Vulkan drivers report `Suboptimal` persistently
                // (e.g. compositor pre-transform mismatch) and reconfiguring every frame would
                // invoke an unbounded `vkDeviceWaitIdle` every frame.
                let size = self.window.inner_size();
                if size.width > 0 && size.height > 0 {
                    let (w, h) = clamp_surface_size(gpu, size.width, size.height);
                    if (w, h) != (self.config.width, self.config.height) {
                        self.reconfigure_needed = true;
                    }
                }
                Some(t)
            }
            wgpu::CurrentSurfaceTexture::Outdated => {
                self.surface_retry_at = None;
                let size = self.window.inner_size();
                if size.width == 0 || size.height == 0 {
                    return None;
                }
                let (w, h) = clamp_surface_size(gpu, size.width, size.height);
                self.config.width = w;
                self.config.height = h;
                let _ = self.configure(gpu);
                // Request a fresh redraw so paused/idle windows never stay blank after dropping
                // the outdated acquire.
                self.window.request_redraw();
                None
            }
            wgpu::CurrentSurfaceTexture::Lost => {
                self.recreate_surface(gpu);
                None
            }
            wgpu::CurrentSurfaceTexture::Timeout => {
                if self.timeout_retries < 3 {
                    self.timeout_retries += 1;
                    self.window.request_redraw();
                } else {
                    // After three immediate timeouts, schedule a bounded timed retry rather than
                    // leaving an idle surface permanently silent or calling `surface.configure`.
                    self.surface_retry_at = Some(Instant::now() + Duration::from_millis(200));
                }
                None
            }
            wgpu::CurrentSurfaceTexture::Occluded | wgpu::CurrentSurfaceTexture::Validation => None,
        }
    }

    /// Updates the window's NVIDIA Reflex low-latency mode live.
    pub fn set_reflex(&mut self, mode: crate::reflex::ReflexMode) {
        self.requested_reflex = mode;
        self.reflex.configure(mode, self.surface.as_ref(), false);
        let status = self.reflex.status();
        REFLEX_STATUS.store(status.code(), Ordering::Relaxed);
        if let crate::reflex::ReflexStatus::DisableFailed(kind) = status {
            if let Some(label) = kind.label() {
                eprintln!(
                    "NVIDIA Reflex: driver rejected disabling sleep mode ({label}); stopped sleep and markers"
                );
            } else {
                eprintln!(
                    "NVIDIA Reflex: driver rejected disabling sleep mode; stopped sleep and markers"
                );
            }
        }
    }

    /// Runs the NVIDIA Reflex pre-simulation sleep (`vkLatencySleepNV` / `NvAPI_D3D_Sleep`).
    pub fn reflex_sleep(&mut self) {
        self.reflex.sleep(self.surface.as_ref());
    }

    /// Allocates the next monotonically increasing Reflex frame ID.
    pub fn reflex_begin_frame(&mut self) -> u64 {
        self.reflex.begin_frame()
    }

    /// Emits a Reflex pipeline latency marker for `frame_id`.
    pub fn reflex_marker(&self, frame_id: u64, marker: crate::reflex::Marker) {
        self.reflex.marker(self.surface.as_ref(), frame_id, marker);
    }

    /// Presents `out`, telling the feedback and Reflex: the present's number.
    fn queue_present(
        &mut self,
        gpu: &Gpu,
        out: wgpu::SurfaceTexture,
        reflex_present: Option<(u64, bool)>,
    ) -> u64 {
        self.presents += 1;
        self.feedback.presenting(self.presents);
        self.window.pre_present_notify();
        if let Some((fid, oob)) = reflex_present {
            let m = if oob {
                crate::reflex::Marker::OutOfBandPresentStart
            } else {
                crate::reflex::Marker::PresentStart
            };
            self.reflex.marker(self.surface.as_ref(), fid, m);
        }
        // Capture `before_present` right before the native present call so post-present thread
        // descheduling cannot cause DXGI feedback to reject valid flip timestamps.
        let before_present = Instant::now();
        {
            let _g = melee_gpu::lost::guard(melee_gpu::lost::Op::Present);
            gpu.queue.present(out);
        }
        if let Some((fid, oob)) = reflex_present {
            let m = if oob {
                crate::reflex::Marker::OutOfBandPresentEnd
            } else {
                crate::reflex::Marker::PresentEnd
            };
            self.reflex.marker(self.surface.as_ref(), fid, m);
        }
        if let Some(surface) = &self.surface {
            self.feedback
                .presented(surface, self.presents, before_present);
        }
        self.presents
    }

    /// Presents as `present` asks from the next frame on.
    pub fn set_present(&mut self, gpu: &Gpu, present: Present) {
        self.requested_present = present;
        let mode = present.mode(&self.modes);
        if mode != self.config.present_mode {
            eprintln!("present mode: {mode:?}");
            self.config.present_mode = mode;
            self.configure(gpu);
        }
    }

    pub fn resize(&mut self, gpu: &Gpu, w: u32, h: u32) {
        if w == 0 || h == 0 {
            return;
        }
        let (w, h) = clamp_surface_size(gpu, w, h);
        if !self.reconfigure_needed
            && self.surface.is_some()
            && self.config.width == w
            && self.config.height == h
        {
            return;
        }
        self.config.width = w;
        self.config.height = h;
        let _ = self.configure(gpu);
    }

    /// The swap chain's format.
    pub fn format(&self) -> wgpu::TextureFormat {
        self.config.format
    }

    /// Whether the window is fullscreen.
    pub fn fullscreen(&self) -> bool {
        self.window.fullscreen().is_some()
    }

    /// Makes the window borderless fullscreen on the monitor it's on, or a window again. The
    /// surface follows the resize the window then gets.
    pub fn set_fullscreen(&mut self, on: bool) {
        if on != self.fullscreen() {
            self.window
                .set_fullscreen(on.then(|| Fullscreen::Borderless(self.window.current_monitor())));
        }
    }

    /// Draws into the window's next image with `draw` (given its view, width and height) and
    /// shows it. Treated as out-of-band for Reflex (paused Settings panel / splash paints) so the
    /// live gameplay latency estimator stays clean.
    pub fn paint(&mut self, gpu: &Gpu, draw: impl FnOnce(&wgpu::TextureView, u32, u32)) {
        let Some(out) = self.acquire(gpu) else {
            return;
        };
        let fid = self.reflex.begin_frame();
        self.reflex.marker(
            self.surface.as_ref(),
            fid,
            crate::reflex::Marker::OutOfBandRenderSubmitStart,
        );
        let view = out.texture.create_view(&Default::default());
        draw(&view, self.config.width, self.config.height);
        self.reflex.marker(
            self.surface.as_ref(),
            fid,
            crate::reflex::Marker::OutOfBandRenderSubmitEnd,
        );
        self.queue_present(gpu, out, Some((fid, true)));
    }

    /// The swap chain's present mode.
    pub fn present_mode(&self) -> wgpu::PresentMode {
        self.config.present_mode
    }

    /// Shows a frame now with no extra overlay, folding the blit/post pass and GPU timestamp
    /// resolve into a single `CommandEncoder` / `queue.submit` whenever no notice or flicker scan
    /// is active. When `gpu_done` is given, registers its completion callback right after the
    /// frame's final submission and before `queue_present`.
    ///
    /// Pass `reflex_frame = Some(id)` for a live gameplay frame (whose `RenderSubmitStart` marker
    /// was already emitted before GPU encoding), or `None` for out-of-band redraws (held/paused
    /// frames) so Reflex marks them out-of-band instead of skewing its estimator.
    pub fn present_frame(
        &mut self,
        gpu: &Gpu,
        frame: &melee_gpu::Frame,
        scan: Option<(&mut crate::flicker::Scan, crate::flicker::Meta)>,
        gpu_done: Option<&mut GpuDone>,
        reflex_frame: Option<u64>,
    ) -> Option<Presented> {
        self.present_inner(
            gpu,
            frame,
            scan,
            gpu_done,
            reflex_frame,
            None::<fn(&wgpu::TextureView, u32, u32) -> Option<wgpu::SubmissionIndex>>,
        )
    }

    /// Shows a frame now, with the notice of a preset that failed (else the notice at start) and
    /// `over` drawn over it (`over` given the image's view, width and height); the flicker scan,
    /// when on, scans the image before them. When `gpu_done` is given, registers its completion
    /// callback right after the frame's final submission and before `queue_present`.
    #[allow(clippy::too_many_arguments)]
    pub fn present(
        &mut self,
        gpu: &Gpu,
        frame: &melee_gpu::Frame,
        scan: Option<(&mut crate::flicker::Scan, crate::flicker::Meta)>,
        gpu_done: Option<&mut GpuDone>,
        reflex_frame: Option<u64>,
        over: impl FnOnce(&wgpu::TextureView, u32, u32) -> Option<wgpu::SubmissionIndex>,
    ) -> Option<Presented> {
        self.present_inner(gpu, frame, scan, gpu_done, reflex_frame, Some(over))
    }

    #[allow(clippy::too_many_arguments)]
    fn present_inner(
        &mut self,
        gpu: &Gpu,
        frame: &melee_gpu::Frame,
        scan: Option<(&mut crate::flicker::Scan, crate::flicker::Meta)>,
        gpu_done: Option<&mut GpuDone>,
        reflex_frame: Option<u64>,
        over: Option<impl FnOnce(&wgpu::TextureView, u32, u32) -> Option<wgpu::SubmissionIndex>>,
    ) -> Option<Presented> {
        let Some(texture) = frame.texture.as_ref() else {
            if let Some(fid) = reflex_frame {
                self.reflex.marker(
                    self.surface.as_ref(),
                    fid,
                    crate::reflex::Marker::RenderSubmitEnd,
                );
            }
            return None;
        };
        // The statistics name only the latest frame shown: read them each frame.
        self.poll_displayed();
        let asked = Instant::now();
        let Some(out) = self.acquire(gpu) else {
            if let Some(fid) = reflex_frame {
                self.reflex.marker(
                    self.surface.as_ref(),
                    fid,
                    crate::reflex::Marker::RenderSubmitEnd,
                );
            }
            return None;
        };
        let (fid, oob) = match reflex_frame {
            Some(id) => (id, false),
            None => {
                let id = self.reflex.begin_frame();
                self.reflex.marker(
                    self.surface.as_ref(),
                    id,
                    crate::reflex::Marker::OutOfBandRenderSubmitStart,
                );
                (id, true)
            }
        };
        let acquired = Instant::now();
        let acquire = acquired - asked;
        let view = out.texture.create_view(&Default::default());
        let (w, h) = (self.config.width, self.config.height);
        let blank = scan.as_ref().is_some_and(|(s, _)| s.blank_next());
        let shown = (!blank).then_some(texture);
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        self.blit.encode(gpu, &mut encoder, shown, &view, w, h);
        let now = Instant::now();
        let notice = (self.blit.notice(now)).or_else(|| start_notice(now).map(str::to_owned));
        if scan.is_none() && notice.is_none() && over.is_none() {
            self.notice = None;
            let resolved = gpu.timer.as_ref().map(|t| t.end_frame_into(&mut encoder));
            {
                let _g = melee_gpu::lost::guard(melee_gpu::lost::Op::QueueSubmit);
                gpu.queue.submit([encoder.finish()]);
            }
            if gpu.lost.lost() {
                return None;
            }
            if let Some(r) = resolved {
                r.map();
            }
        } else {
            {
                let _g = melee_gpu::lost::guard(melee_gpu::lost::Op::QueueSubmit);
                gpu.queue.submit([encoder.finish()]);
            }
            if gpu.lost.lost() {
                return None;
            }
            if let Some((scan, meta)) = scan {
                let [x, y, vw, vh] = picture(w, h).map(|v| v.round() as u32);
                let blit = &self.blit;
                let fill = |ring: &wgpu::TextureView| {
                    blit.draw(gpu, shown, ring, w, h);
                };
                scan.record(gpu, &out.texture, self.copyable, fill, [x, y, vw, vh], meta);
            }
            match notice {
                Some(line) => {
                    let format = self.config.format;
                    let scale = self.window.scale_factor() as f32;
                    let painter = self.notice.get_or_insert_with(|| {
                        let mut p = crate::ui::Painter::new(gpu, format);
                        p.clear = false;
                        p
                    });
                    let _ = draw_notice(painter, gpu, &line, &view, w, h, scale);
                }
                None => self.notice = None,
            }
            if gpu.lost.lost() {
                return None;
            }
            if let Some(over) = over {
                let _ = over(&view, w, h);
            }
            if gpu.lost.lost() {
                return None;
            }
            gpu.end_frame();
        }
        self.reflex.marker(
            self.surface.as_ref(),
            fid,
            if oob {
                crate::reflex::Marker::OutOfBandRenderSubmitEnd
            } else {
                crate::reflex::Marker::RenderSubmitEnd
            },
        );
        let done_id = gpu_done.map(GpuDone::watch);
        let number = self.queue_present(gpu, out, Some((fid, oob)));
        Some(Presented {
            acquire,
            acquired,
            presented: Instant::now(),
            number,
            done_id,
        })
    }
}

impl Drop for Shown {
    fn drop(&mut self) {
        if let Some(surface) = &self.surface {
            self.reflex.disable_on_surface(surface);
        }
    }
}

/// A frame shown: how long the swap chain's next image took to come, when it came, when the
/// present call returned, the window's number for the present (which the feedback names it
/// by, [`Shown::displayed`]), and the optional GPU completion watch ID registered right after
/// its final submission.
pub struct Presented {
    pub acquire: Duration,
    pub acquired: Instant,
    pub presented: Instant,
    pub number: u64,
    pub done_id: Option<u64>,
}

/// When the GPU finishes frames: each watched frame registers a `Queue::on_submitted_work_done`
/// completion callback, and on non-serial backends a background worker drives callbacks with
/// non-blocking `Device::poll(PollType::Poll)` (avoiding `PollType::Wait`'s `snatchable_lock`
/// read-lock stall against `Queue::present` and DX12's per-probe Win32 event creation) while
/// holding one watchdog guard per oldest outstanding submission. On GL (`melee_gpu::needs::serial`)
/// there is no worker thread; [`GpuDone::finished_into`] polls non-blockingly on the caller thread.
pub struct GpuDone {
    queue: wgpu::Queue,
    tell: mpsc::Sender<(u64, Instant)>,
    done: mpsc::Receiver<(u64, Instant)>,
    completed_id: Arc<AtomicU64>,
    wake: Arc<(Mutex<GpuDoneWake>, Condvar)>,
    next: u64,
    thread: Option<std::thread::JoinHandle<()>>,
    /// On GL (`needs::serial`): the device polled non-blockingly inside `finished_into`.
    serial_device: Option<wgpu::Device>,
}

#[derive(Default)]
struct GpuDoneWake {
    pending: VecDeque<u64>,
    stop: bool,
}

impl GpuDone {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> GpuDone {
        let (tell, done) = mpsc::channel();
        let completed_id = Arc::new(AtomicU64::new(0));
        let wake = Arc::new((Mutex::new(GpuDoneWake::default()), Condvar::new()));
        if melee_gpu::needs::serial(device) {
            return GpuDone {
                queue: queue.clone(),
                tell,
                done,
                completed_id,
                wake,
                next: 0,
                thread: None,
                serial_device: Some(device.clone()),
            };
        }
        let device = device.clone();
        let completed = Arc::clone(&completed_id);
        let wake_worker = Arc::clone(&wake);
        let thread = std::thread::Builder::new()
            .name("gpu-done".into())
            .spawn(move || {
                // Drive `on_submitted_work_done` callbacks with non-blocking `PollType::Poll`:
                // skips `raw().wait(...)` completely (no Win32 event creation on DX12 and no
                // blocking hold of wgpu-core's `snatchable_lock.read()` against `Queue::present`).
                const POLL_CADENCE: Duration = Duration::from_micros(200);
                let mut state = wake_worker.0.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    while state.pending.is_empty() && !state.stop {
                        state = wake_worker.1.wait(state).unwrap_or_else(|e| e.into_inner());
                    }
                    if state.stop {
                        return;
                    }
                    let oldest_id = *state.pending.front().expect("non-empty pending");
                    drop(state);
                    // Hold one outer watchdog guard for the oldest outstanding submission across
                    // poll retries so a wedged GPU still trips the watchdog while releasing wgpu's
                    // snatch lock between polls.
                    let _g = melee_gpu::lost::guard(melee_gpu::lost::Op::DevicePoll);
                    loop {
                        if completed.load(Ordering::Acquire) >= oldest_id {
                            break;
                        }
                        match melee_gpu::lost::poll(&device, wgpu::PollType::Poll) {
                            Ok(_) => {}
                            Err(melee_gpu::lost::Failed::Lost) => {
                                let mut state =
                                    wake_worker.0.lock().unwrap_or_else(|e| e.into_inner());
                                state.stop = true;
                                state.pending.clear();
                                return;
                            }
                            Err(melee_gpu::lost::Failed::Poll(_)) => break,
                        }
                        if completed.load(Ordering::Acquire) >= oldest_id {
                            break;
                        }
                        let guard = wake_worker.0.lock().unwrap_or_else(|e| e.into_inner());
                        if guard.stop {
                            return;
                        }
                        let (guard, _) = wake_worker
                            .1
                            .wait_timeout(guard, POLL_CADENCE)
                            .unwrap_or_else(|e| e.into_inner());
                        if guard.stop {
                            return;
                        }
                    }
                    state = wake_worker.0.lock().unwrap_or_else(|e| e.into_inner());
                    let done_up_to = completed.load(Ordering::Acquire).max(oldest_id);
                    while state.pending.front().is_some_and(|&id| id <= done_up_to) {
                        state.pending.pop_front();
                    }
                }
            })
            .expect("the GPU timing thread");
        GpuDone {
            queue: queue.clone(),
            tell,
            done,
            completed_id,
            wake,
            next: 0,
            thread: Some(thread),
            serial_device: None,
        }
    }

    /// Notes when the GPU finishes all work submitted up to this frame: the frame's number, for
    /// [`GpuDone::finished_into`].
    pub fn watch(&mut self) -> u64 {
        self.next += 1;
        let id = self.next;
        let tell = self.tell.clone();
        let completed = Arc::clone(&self.completed_id);
        let wake = Arc::clone(&self.wake);
        {
            // `on_submitted_work_done` flushes pending queue writes and can submit synchronously
            // inside `wgpu-core`, so guard it independently of the worker's poll watchdog.
            let _g = melee_gpu::lost::guard(melee_gpu::lost::Op::QueueSubmit);
            self.queue.on_submitted_work_done(move || {
                let now = Instant::now();
                completed.fetch_max(id, Ordering::Release);
                let _ = tell.send((id, now));
                wake.1.notify_one();
            });
        }
        if self.thread.is_some() {
            let mut state = self.wake.0.lock().unwrap_or_else(|e| e.into_inner());
            if !state.stop {
                state.pending.push_back(id);
                drop(state);
                self.wake.1.notify_one();
            }
        }
        id
    }

    /// Drains the frames finished since the last call into `out`, reusing its allocation.
    pub fn finished_into(&self, out: &mut Vec<(u64, Instant)>) {
        out.clear();
        if let Some(device) = &self.serial_device {
            let _ = melee_gpu::lost::poll(device, wgpu::PollType::Poll);
        }
        out.extend(self.done.try_iter());
    }
}

impl Drop for GpuDone {
    fn drop(&mut self) {
        // Wake and join the worker thread before dropping the device: on Linux NVIDIA's driver
        // crashes if the last device reference drops while the process exits.
        {
            let mut state = self.wake.0.lock().unwrap_or_else(|e| e.into_inner());
            state.stop = true;
        }
        self.wake.1.notify_all();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// An offscreen target of a display's size, for timing the presentation without a window.
pub struct Offscreen {
    _texture: wgpu::Texture,
    view: wgpu::TextureView,
    width: u32,
    height: u32,
    blit: Blit,
}

impl Offscreen {
    pub fn new(gpu: &Gpu, width: u32, height: u32) -> Offscreen {
        let (width, height) = clamp_surface_size(gpu, width, height);
        let format = wgpu::TextureFormat::Bgra8Unorm;
        let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("offscreen"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        Offscreen {
            _texture: texture,
            view,
            width,
            height,
            blit: Blit::new(gpu, format),
        }
    }

    /// Draws a frame into the target and waits for the GPU to finish it. Returns when the
    /// present was submitted, before the wait.
    pub fn present(&mut self, gpu: &Gpu, frame: &melee_gpu::Frame) -> std::time::Instant {
        self.present_queued(gpu, frame);
        let submitted = std::time::Instant::now();
        let _ = melee_gpu::lost::wait(&gpu.device);
        submitted
    }

    /// Draws a frame into the target without waiting, folding blit/post and GPU timestamp resolve
    /// into one `CommandEncoder` / `queue.submit` as a window's present does.
    pub fn present_queued(
        &mut self,
        gpu: &Gpu,
        frame: &melee_gpu::Frame,
    ) -> Option<wgpu::SubmissionIndex> {
        let texture = frame.texture.as_ref()?;
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        self.blit.encode(
            gpu,
            &mut encoder,
            Some(texture),
            &self.view,
            self.width,
            self.height,
        );
        let resolved = gpu.timer.as_ref().map(|t| t.end_frame_into(&mut encoder));
        let sub = {
            let _g = melee_gpu::lost::guard(melee_gpu::lost::Op::QueueSubmit);
            gpu.queue.submit([encoder.finish()])
        };
        if let Some(r) = resolved {
            r.map();
        }
        Some(sub)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Held by the tests that draw through a preset: the present keeps what it found of one in
    /// statics ([`preset_state`], [`preset_loading_since`]).
    static PRESET_TESTS: Mutex<()> = Mutex::new(());

    #[test]
    fn aspects_parse_to_the_game_s_stretched_or_widened() {
        assert_eq!(Aspect::parse("73:60"), Ok(Aspect::GAME));
        assert_eq!(Aspect::parse("4:3"), Ok(Aspect::STRETCHED));
        assert_eq!(Aspect::parse("16:9"), Ok(Aspect::wide(16.0 / 9.0)));
        assert_eq!(Aspect::parse("21:9"), Ok(Aspect::wide(21.0 / 9.0)));
        assert_eq!(Aspect::GAME.widescreen(), None);
        assert_eq!(Aspect::STRETCHED.widescreen(), None);
        assert_eq!(Aspect::wide(16.0 / 9.0).widescreen(), Some(16.0 / 9.0));
        assert!(Aspect::parse("1:1").is_err());
        assert!(Aspect::parse("16x9").is_err());
        assert!(Aspect::parse("16:0").is_err());
    }

    #[test]
    fn present_choices_fall_back_to_a_mode_the_display_has() {
        use wgpu::PresentMode::{Fifo, Immediate, Mailbox};
        assert_eq!(Present::parse("immediate"), Ok(Present::Immediate));
        assert_eq!(Present::parse("vsync"), Ok(Present::Fifo));
        assert!(Present::parse("adaptive").is_err());
        let all = [Fifo, Mailbox, Immediate];
        assert_eq!(Present::Mailbox.mode(&all), Mailbox);
        assert_eq!(Present::Immediate.mode(&all), Immediate);
        assert_eq!(Present::Fifo.mode(&all), Fifo);
        // No mailbox (Metal, some X11): FIFO, never tearing unasked.
        assert_eq!(Present::Mailbox.mode(&[Fifo, Immediate]), Fifo);
        assert_eq!(Present::Immediate.mode(&[Fifo, Mailbox]), Mailbox);
        assert_eq!(Present::Immediate.mode(&[Fifo]), Fifo);
    }

    /// A preset's failure raises the notice once, for [`NOTICE_TIME`], naming it and why on one
    /// line; loading, ready, off or no preset raise none; the same preset failing again after
    /// it was dropped raises it again.
    #[test]
    fn a_failure_raises_the_notice_once_for_a_while() {
        use melee_gpu::post::Screen;
        use melee_gpu::preset::State;
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let a = Screen::Preset("presets/crt/a.slangp".into());
        let b = Screen::Preset("presets/b.slangp".into());
        let failed = State::Failed("ERROR: 0:12: 'x' :\n  no such function".to_owned());
        let mut n = PresetNotice::default();
        for (screen, state) in [
            (&Screen::None, &State::Off),
            (&Screen::Crt, &State::Off),
            (&a, &State::Loading),
            (&a, &State::Ready),
        ] {
            n.found(screen, state, t0);
            assert_eq!(n.line(t0), None, "{screen:?} {state:?}");
        }
        n.found(&a, &failed, at(1));
        let line = "The preset a.slangp couldn't be loaded: ERROR: 0:12: 'x' : no such function";
        assert_eq!(n.line(at(1)), Some(line));
        // Found failed again each frame: still the first notice, gone after its time.
        n.found(&a, &failed, at(3));
        assert_eq!(n.line(at(5)), Some(line));
        n.found(&a, &failed, at(6));
        assert_eq!(n.line(at(6)), None);
        n.found(&a, &failed, at(7));
        assert_eq!(n.line(at(7)), None);
        // Another preset failing replaces it.
        n.found(&b, &State::Failed("missing".to_owned()), at(8));
        assert_eq!(
            n.line(at(8)),
            Some("The preset b.slangp couldn't be loaded: missing")
        );
        // Dropped, then asked for and failing the same way again: told again.
        n.found(&Screen::None, &State::Off, at(20));
        assert_eq!(n.line(at(20)), None);
        n.found(&b, &State::Loading, at(21));
        n.found(&b, &State::Failed("missing".to_owned()), at(22));
        assert_eq!(
            n.line(at(22)),
            Some("The preset b.slangp couldn't be loaded: missing")
        );
        // CRT (royale) failing is told as its preset's file.
        let royale = Screen::Royale("cache/presets".into());
        n.found(&royale, &State::Failed("no space".to_owned()), at(40));
        assert_eq!(
            n.line(at(40)),
            Some("The preset crt-royale.slangp couldn't be loaded: no space")
        );
    }

    /// An RGBA8 frame `w` by `h` of `rgba`, as the renderer leaves them on the GPU.
    fn frame_texture(gpu: &Gpu, w: u32, h: u32, rgba: &[u8]) -> wgpu::Texture {
        let size = wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        };
        let t = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        gpu.queue.write_texture(
            t.as_image_copy(),
            rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w * 4),
                rows_per_image: Some(h),
            },
            size,
        );
        t
    }

    /// The present's target, `w` by `h`.
    fn target(gpu: &Gpu, w: u32, h: u32) -> wgpu::Texture {
        gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        })
    }

    /// `blit` drawing `frame` into `view` through a preset at `path`, after it has loaded or
    /// failed: what the present found of it.
    fn draw_preset(
        gpu: &Gpu,
        blit: &Blit,
        frame: &wgpu::Texture,
        view: &wgpu::TextureView,
        size: (u32, u32),
        path: &std::path::Path,
    ) -> melee_gpu::preset::State {
        let screen = melee_gpu::post::Screen::Preset(path.to_path_buf());
        draw_screen(gpu, blit, frame, view, size, screen)
    }

    /// `blit` drawing `frame` into `view` through the screen filter `screen`, after its preset
    /// has loaded or failed: what the present found of it.
    fn draw_screen(
        gpu: &Gpu,
        blit: &Blit,
        frame: &wgpu::Texture,
        view: &wgpu::TextureView,
        (w, h): (u32, u32),
        screen: melee_gpu::post::Screen,
    ) -> melee_gpu::preset::State {
        let filters = melee_gpu::post::Filters {
            screen,
            ..melee_gpu::post::Filters::OFF
        };
        blit.draw_filtered(gpu, Some(frame), view, w, h, &filters);
        (blit.post.lock().unwrap().as_mut())
            .expect("the filters' passes")
            .wait_for_preset(&gpu.device, &gpu.queue, &filters);
        blit.draw_filtered(gpu, Some(frame), view, w, h, &filters);
        let _ = melee_gpu::lost::wait(&gpu.device);
        preset_state(&filters.screen).expect("the present's preset")
    }

    /// The Screen filter's CRT (royale) loads through the window's present: the present says
    /// since when while it loads and nothing once it's ready, and raises no notice.
    #[test]
    fn crt_royale_loads_through_the_present() {
        use melee_gpu::preset::State;
        let _one = PRESET_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let Some(gpu) = Gpu::for_tests() else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("melee-hd-royale-{}", std::process::id()));
        let screen = melee_gpu::post::Screen::Royale(dir.clone());
        let (w, h) = (320, 240);
        let rgba: Vec<u8> = (0..w * h).flat_map(|i| [i as u8, 90, 200, 255]).collect();
        let frame = frame_texture(&gpu, w, h, &rgba);
        let out = target(&gpu, w * 2, h * 2);
        let view = out.create_view(&Default::default());
        let blit = Blit::new(&gpu, wgpu::TextureFormat::Rgba8Unorm);
        let filters = melee_gpu::post::Filters {
            screen: screen.clone(),
            ..melee_gpu::post::Filters::OFF
        };
        blit.draw_filtered(&gpu, Some(&frame), &view, w * 2, h * 2, &filters);
        if preset_state(&screen) == Some(State::Loading) {
            assert!(preset_loading_since().is_some(), "loading, since when");
        }
        let state = draw_screen(&gpu, &blit, &frame, &view, (w * 2, h * 2), screen);
        assert_eq!(state, State::Ready);
        assert_eq!(preset_loading_since(), None, "loaded");
        assert_eq!(blit.notice(Instant::now()), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The present raises the notice when the preset it draws through fails to load (task 18's
    /// broken preset), naming it, and not for one that loads and draws.
    #[test]
    fn a_failing_preset_raises_the_notice_and_a_working_one_doesnt() {
        use melee_gpu::preset::State;
        let _one = PRESET_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let Some(gpu) = Gpu::for_tests() else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("melee-hd-notice-{}", std::process::id()));
        let invert =
            melee_gpu::testing::write_preset(&dir, "invert", melee_gpu::testing::INVERT_PRESET);
        let broken =
            melee_gpu::testing::write_preset(&dir, "broken", melee_gpu::testing::BROKEN_PRESET);
        let (w, h) = (64, 48);
        let rgba: Vec<u8> = (0..w * h).flat_map(|i| [i as u8, 90, 200, 255]).collect();
        let frame = frame_texture(&gpu, w, h, &rgba);
        let out = target(&gpu, w, h);
        let view = out.create_view(&Default::default());
        let blit = Blit::new(&gpu, wgpu::TextureFormat::Rgba8Unorm);
        let state = draw_preset(&gpu, &blit, &frame, &view, (w, h), &invert);
        assert_eq!(state, State::Ready);
        assert_eq!(blit.notice(Instant::now()), None, "a preset that works");
        // Looked at as of before the present found it failed: the notice's first moment, however
        // slowly this thread gets there.
        let before = Instant::now();
        let state = draw_preset(&gpu, &blit, &frame, &view, (w, h), &broken);
        assert!(matches!(state, State::Failed(_)), "{state:?}");
        let line = blit.notice(before).expect("the notice");
        assert!(
            line.starts_with("The preset broken.slangp couldn't be loaded: ") && line.len() > 45,
            "{line}"
        );
        assert!(!line.contains('\n'), "{line}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The notice drawn as the window draws it, over the picture of a frame in a PNG
    /// (`MELEE_HD_NOTICE_SHOT=FRAME.png,OUT.png`, a window `MELEE_HD_NOTICE_SIZE=WxH`, 1920x1080
    /// unless given), the picture drawn through task 18's broken preset: for looking at.
    #[test]
    #[ignore]
    fn notice_shot() {
        let Some(gpu) = Gpu::for_tests() else {
            return;
        };
        let shot = std::env::var("MELEE_HD_NOTICE_SHOT").expect("MELEE_HD_NOTICE_SHOT");
        let (input, output) = shot.split_once(',').expect("FRAME.png,OUT.png");
        let (w, h) = std::env::var("MELEE_HD_NOTICE_SIZE").map_or((1920, 1080), |s| {
            let (w, h) = s.split_once('x').expect("WxH");
            (w.parse().unwrap(), h.parse().unwrap())
        });
        let decoder =
            png::Decoder::new(std::io::BufReader::new(std::fs::File::open(input).unwrap()));
        let mut reader = decoder.read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buf).unwrap();
        let pixels = &buf[..info.buffer_size()];
        let rgba: Vec<u8> = match info.color_type {
            png::ColorType::Rgba => pixels.to_vec(),
            png::ColorType::Rgb => pixels
                .chunks(3)
                .flat_map(|p| [p[0], p[1], p[2], 255])
                .collect(),
            c => panic!("an RGB or RGBA PNG, not {c:?}"),
        };
        let frame = frame_texture(&gpu, info.width, info.height, &rgba);
        let dir = std::env::temp_dir().join(format!("melee-hd-shot-{}", std::process::id()));
        let broken =
            melee_gpu::testing::write_preset(&dir, "broken", melee_gpu::testing::BROKEN_PRESET);
        let out = target(&gpu, w, h);
        let view = out.create_view(&Default::default());
        let blit = Blit::new(&gpu, wgpu::TextureFormat::Rgba8Unorm);
        draw_preset(&gpu, &blit, &frame, &view, (w, h), &broken);
        let line = blit.notice(Instant::now()).expect("the notice");
        let mut painter = crate::ui::Painter::new(&gpu, wgpu::TextureFormat::Rgba8Unorm);
        painter.clear = false;
        // egui sizes a new area in its first frame and draws it from the next.
        for _ in 0..2 {
            blit.draw_filtered(
                &gpu,
                Some(&frame),
                &view,
                w,
                h,
                &melee_gpu::post::Filters {
                    screen: melee_gpu::post::Screen::Preset(broken.clone()),
                    ..melee_gpu::post::Filters::OFF
                },
            );
            draw_notice(&mut painter, &gpu, &line, &view, w, h, 1.0);
        }
        let row = (4 * w).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(row * h),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            out.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: Some(h),
                },
            },
            out.size(),
        );
        {
            let _g = melee_gpu::lost::guard(melee_gpu::lost::Op::QueueSubmit);
            gpu.queue.submit([encoder.finish()]);
        }
        buffer.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        let _ = melee_gpu::lost::wait(&gpu.device);
        let bytes = buffer.slice(..).get_mapped_range().unwrap();
        let rgba: Vec<u8> = bytes
            .chunks(row as usize)
            .flat_map(|r| &r[..4 * w as usize])
            .copied()
            .collect();
        let file = std::io::BufWriter::new(std::fs::File::create(output).unwrap());
        let mut encoder = png::Encoder::new(file, w, h);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&rgba)
            .unwrap();
        eprintln!("{line}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_efb_is_as_wide_as_the_frame_is_shown() {
        assert_eq!(Aspect::STRETCHED.efb_width(1), 640);
        assert_eq!(Aspect::STRETCHED.efb_width(3), 1920);
        assert_eq!(Aspect::GAME.efb_width(1), 584);
        assert_eq!(Aspect::GAME.efb_width(3), 1752);
        assert_eq!(Aspect::wide(16.0 / 9.0).efb_width(3), 2560);
        assert_eq!(Aspect::wide(16.0 / 9.0).efb_width(1), 854);
        assert_eq!(Aspect::wide(21.0 / 9.0).max_scale(), 7);
        assert_eq!(Aspect::GAME.max_scale(), 8);
    }

    fn info(
        name: &str,
        device_type: wgpu::DeviceType,
        backend: wgpu::Backend,
    ) -> wgpu::AdapterInfo {
        wgpu::AdapterInfo {
            name: name.to_owned(),
            vendor: 0,
            device: 0,
            device_type,
            device_pci_bus_id: String::new(),
            driver: String::new(),
            driver_info: String::new(),
            backend,
            subgroup_min_size: 0,
            subgroup_max_size: 0,
            transient_saves_memory: None,
            limit_bucket: None,
        }
    }

    /// A software rasterizer raises the warning, in the log once, over the picture for
    /// [`NOTICE_TIME`] from the first frame that shows it, and in the panel (its name); a GPU none.
    #[test]
    fn only_a_software_adapter_raises_the_warning() {
        use wgpu::Backend::{Gl, Vulkan};
        use wgpu::DeviceType::{Cpu, DiscreteGpu, Other};
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut software = None;
        let mut notice = StartNotice::new();
        for gpu in [
            info("NVIDIA GeForce GTX 1080 Ti", DiscreteGpu, Vulkan),
            info("NVIDIA GeForce RTX 5070 Ti/PCIe/SSE2", Other, Gl),
        ] {
            assert_eq!(take_adapter(&gpu, &mut software, &mut notice), None);
            assert_eq!(software, None);
            assert_eq!(notice.line(t0), None);
        }
        let llvmpipe = info("llvmpipe (LLVM 21.1.2, 256 bits)", Cpu, Gl);
        assert_eq!(
            take_adapter(&llvmpipe, &mut software, &mut notice).as_deref(),
            Some(
                "drawing in software (llvmpipe (LLVM 21.1.2, 256 bits), Gl): no graphics card \
                 melee-hd can use was found; expect a low frame rate and flaws in the picture"
            )
        );
        assert_eq!(
            software.as_deref(),
            Some("llvmpipe (LLVM 21.1.2, 256 bits)")
        );
        // Not shown until a frame asks; then for its time.
        assert_eq!(
            notice.line(at(2)),
            Some(crate::text::Text::SoftwareNotice.get())
        );
        assert_eq!(
            notice.line(at(6)),
            Some(crate::text::Text::SoftwareNotice.get())
        );
        // The GPU made again with the window's display (Linux): no second line or notice.
        assert_eq!(take_adapter(&llvmpipe, &mut software, &mut notice), None);
        assert_eq!(notice.line(at(7)), None);
        assert_eq!(notice.line(at(30)), None);
        assert!(software.is_some());
    }

    #[test]
    fn the_log_says_when_the_player_draws_with_opengl() {
        use melee_gpu::needs::Chosen;
        use wgpu::Backend;
        assert_eq!(
            opengl_line(Chosen::Fallback, Backend::Gl),
            Some("drawing with OpenGL: neither Vulkan nor DirectX 12 is available")
        );
        assert_eq!(
            opengl_line(Chosen::FromEnv, Backend::Gl),
            Some("drawing with OpenGL: WGPU_BACKEND asks for it")
        );
        assert_eq!(opengl_line(Chosen::FromEnv, Backend::Vulkan), None);
        assert_eq!(opengl_line(Chosen::Primary, Backend::Vulkan), None);
        assert_eq!(opengl_line(Chosen::Primary, Backend::Dx12), None);
    }

    /// The emergency saver flushes an open session recording before its 120-read auto-flush
    /// without dropping the `Writer`, and saves an incrementally synced in-progress Slippi
    /// replay without dropping its owner (saving once and never double-saving after `clear`).
    #[test]
    fn emergency_saver_flushes_session_and_saves_live_replay() {
        use melee_sim::audio::clock::DiscSpeed;
        use melee_sim::audio::dsp::DspModel;
        use melee_sim::game::inputs::Recording as SessionRecording;
        use melee_sim::game::session::Setup;
        use melee_sim::game::state::Ruleset;
        use melee_sim::input::pad::PadStatus;

        let dir = std::env::temp_dir().join(format!("melee-hd-emergency-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let session_path = dir.join("s.inputs");
        let setup = Setup {
            disc: DiscSpeed::Drive,
            dsp: DspModel::Samples,
            card: None,
            power_on: 1234,
            dtv: false,
            sram_flags: 0,
            card_pull: None,
            card_b: None,
            card_b_pull: None,
            develop: None,
            ruleset: Ruleset::Vanilla,
        };
        let mut writer = crate::session_rec::Writer::create(&session_path, &setup).unwrap();
        let header_len = std::fs::metadata(&session_path).unwrap().len();
        assert!(header_len > 0, "session header should be flushed on create");
        let saver = EmergencySaver::default();
        saver.register_session(writer.flusher().expect("flusher"));
        let pad = [PadStatus {
            button: 0x0100,
            ..PadStatus::default()
        }; 4];
        for _ in 0..40 {
            writer.read(&pad, None);
        }
        // Fewer than 120 reads: reads are still buffered in memory, not yet flushed past the header.
        assert_eq!(
            std::fs::metadata(&session_path).unwrap().len(),
            header_len,
            "writer unexpectedly flushed reads before 120 reads"
        );

        // Mirror an in-progress Slippi replay in two incremental syncs (simulating live ticks).
        let replay_dir = dir.join("replays");
        let bench_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../data/bench/fox-fox-fd.slp");
        let bench = melee_slippi::Replay::parse(&std::fs::read(&bench_path).unwrap()).unwrap();
        let mut raw = Vec::new();
        for ev in &bench.events {
            raw.push(ev.command);
            raw.extend_from_slice(&ev.payload);
        }
        let rec = crate::recording::Recording::new(Some(&replay_dir.display().to_string()), false);
        let slot = crate::recording::LiveSlot::default();
        saver.register_replay(slot.saver());
        let meta = melee_slippi::write::Metadata {
            start_at: std::time::SystemTime::UNIX_EPOCH,
            last_frame: 100,
            characters: Default::default(),
            player_names: None,
            played_on: "melee-hd".into(),
            unlocks: None,
            playback_note: None,
        };
        let half = raw.len() / 2;
        slot.sync_raw(&rec, &raw[..half], meta.clone());
        slot.sync_raw(&rec, &raw, meta.clone());

        // Trigger emergency save while both `writer` and `slot` are still alive (main thread
        // wedged).
        saver.save_all();
        let parsed = SessionRecording::read(&session_path).expect("flushed session reads back");
        assert_eq!(parsed.reads.len(), 40);
        let saved: Vec<_> = std::fs::read_dir(&replay_dir)
            .expect("replays dir")
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(saved.len(), 1, "expected 1 saved replay, got {saved:?}");
        let parsed_slp = melee_slippi::Replay::parse(&std::fs::read(&saved[0]).unwrap())
            .expect("emergency-saved .slp parses");
        assert_eq!(parsed_slp.events.len(), bench.events.len());

        // Calling save_all again (or after clear) does not write a duplicate replay.
        saver.save_all();
        slot.sync_raw(&rec, &raw, meta);
        slot.clear();
        saver.save_all();
        let saved_after: Vec<_> = std::fs::read_dir(&replay_dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(saved_after.len(), 1, "duplicate replay written");

        drop(writer);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// [`EmergencySaver::save_all`] waits for in-flight [`crate::recording::BackgroundSaver`]
    /// jobs to finish writing their files before returning to the watchdog's hard exit.
    #[test]
    fn emergency_saver_waits_for_in_flight_background_replay_save() {
        let dir = std::env::temp_dir().join(format!(
            "melee-hd-emergency-bg-drain-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let bench_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../data/bench/fox-fox-fd.slp");
        let slp_bytes = std::fs::read(&bench_path).expect("bench replay");
        let raw = melee_slippi::replay::raw_events(&slp_bytes)
            .expect("raw events")
            .to_vec();
        let rec = crate::recording::Recording::new(Some(&dir.display().to_string()), false);
        let meta = melee_slippi::write::Metadata {
            start_at: std::time::SystemTime::UNIX_EPOCH,
            last_frame: 100,
            characters: Default::default(),
            player_names: None,
            played_on: "melee-hd".into(),
            unlocks: None,
            playback_note: None,
        };
        let mut bg = crate::recording::BackgroundSaver::default();
        let saver = EmergencySaver::default();
        saver.register_replay_drain(bg.waiter());

        // Delay the worker briefly before the replay write so `save_all()` must genuinely wait.
        bg.enqueue_delay(Duration::from_millis(80));
        bg.save_raw(rec, raw, meta);

        // Do NOT drop `bg` first: simulate watchdog firing while the session is still alive.
        saver.save_all();

        let saved: Vec<_> = std::fs::read_dir(&dir)
            .expect("replays dir created before save_all returned")
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(
            saved.len(),
            1,
            "background replay must finish writing before save_all returns, got {saved:?}"
        );
        melee_slippi::Replay::parse(&std::fs::read(&saved[0]).unwrap())
            .expect("drained replay parses cleanly");

        drop(bg);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// [`Blit`] reuses cached `(TextureView, BindGroup)` entries across repeated draws of the same
    /// XFB textures, returns a [`wgpu::SubmissionIndex`] directly on the plain blit path, bounds
    /// its cache to [`BLIT_CACHE_CAP`] with LRU eviction, and drops stale-size entries on resize.
    #[test]
    fn blit_caches_bind_groups_and_returns_submission_index() {
        let Some(gpu) = Gpu::for_tests() else {
            eprintln!("skipped: no hardware GPU");
            return;
        };
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let blit = Blit::new(&gpu, format);
        let make_tex = |w: u32, h: u32| {
            gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("blit-cache-test"),
                size: wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            })
        };
        let target = make_tex(64, 48);
        let target_view = target.create_view(&Default::default());
        let off = melee_gpu::post::Filters::OFF;
        let frames: Vec<_> = (0..5).map(|_| make_tex(32, 24)).collect();

        // First draw of frames 0 and 1: 2 misses, 0 hits, each returning a SubmissionIndex.
        assert!(
            blit.draw_filtered(&gpu, Some(&frames[0]), &target_view, 64, 48, &off)
                .is_some()
        );
        assert!(
            blit.draw_filtered(&gpu, Some(&frames[1]), &target_view, 64, 48, &off)
                .is_some()
        );
        // Second draw of frames 0 and 1: both hit the cache.
        assert!(
            blit.draw_filtered(&gpu, Some(&frames[0]), &target_view, 64, 48, &off)
                .is_some()
        );
        assert!(
            blit.draw_filtered(&gpu, Some(&frames[1]), &target_view, 64, 48, &off)
                .is_some()
        );
        {
            let c = blit.bind_cache.lock().unwrap();
            assert_eq!((c.misses, c.hits, c.entries.len()), (2, 2, 2));
        }
        // Fill past BLIT_CACHE_CAP (4): frames[0] is LRU and gets evicted by frames[4].
        for f in &frames[2..5] {
            blit.draw_filtered(&gpu, Some(f), &target_view, 64, 48, &off);
        }
        {
            let c = blit.bind_cache.lock().unwrap();
            assert_eq!(c.entries.len(), BLIT_CACHE_CAP);
            assert_eq!((c.misses, c.hits), (5, 2));
        }
        // Drawing frames[1] still hits, while evicted frames[0] misses.
        blit.draw_filtered(&gpu, Some(&frames[1]), &target_view, 64, 48, &off);
        blit.draw_filtered(&gpu, Some(&frames[0]), &target_view, 64, 48, &off);
        {
            let c = blit.bind_cache.lock().unwrap();
            assert_eq!((c.misses, c.hits, c.entries.len()), (6, 3, BLIT_CACHE_CAP));
        }
        // A resized frame evicts all old-resolution entries immediately.
        let resized = make_tex(64, 48);
        blit.draw_filtered(&gpu, Some(&resized), &target_view, 64, 48, &off);
        {
            let c = blit.bind_cache.lock().unwrap();
            assert_eq!((c.misses, c.hits, c.entries.len()), (7, 3, 1));
        }
        // Entering the filtered post path clears `bind_cache` so old XFB textures aren't pinned.
        let filtered = melee_gpu::post::Filters {
            sharpening: Some(50),
            ..melee_gpu::post::Filters::OFF
        };
        blit.draw_filtered(&gpu, Some(&resized), &target_view, 64, 48, &filtered);
        {
            let c = blit.bind_cache.lock().unwrap();
            assert!(
                c.entries.is_empty(),
                "filtered post path must clear bind_cache"
            );
        }
    }

    /// `Offscreen::present_queued` encodes both the blit pass and `GpuTimer::end_frame_into` into
    /// one submission and maps the timestamp readback cleanly after submit.
    #[test]
    fn offscreen_present_queued_resolves_gpu_times_in_single_submit() {
        let Some(gpu) = Gpu::for_tests() else {
            eprintln!("skipped: no hardware GPU");
            return;
        };
        let (w, h) = (64, 48);
        let rgba: Vec<u8> = (0..w * h).flat_map(|i| [i as u8, 40, 120, 255]).collect();
        let tex = frame_texture(&gpu, w, h, &rgba);
        let frame = melee_gpu::Frame::from_texture(w, h, tex);
        let mut off = Offscreen::new(&gpu, w, h);
        let mut last_sub = None;
        for _ in 0..3 {
            let sub = off.present_queued(&gpu, &frame);
            assert!(sub.is_some());
            last_sub = sub;
        }
        let _ = gpu.device.poll(wgpu::PollType::Wait {
            submission_index: last_sub,
            timeout: Some(Duration::from_secs(2)),
        });
        if gpu.timer.is_some() {
            // On the shared test device, another parallel test's `device.poll` can handle this
            // readback and dispatch our `map_async` callback right after `poll` releases its
            // internal lock; retry briefly so callback delivery never flakes.
            let deadline = Instant::now() + Duration::from_secs(1);
            let mut times = gpu.gpu_times();
            while times.is_empty() && Instant::now() < deadline {
                let _ = melee_gpu::lost::poll(&gpu.device, wgpu::PollType::Poll);
                times = gpu.gpu_times();
                if times.is_empty() {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            assert!(
                !times.is_empty(),
                "single-submit Offscreen::present_queued must resolve and map GPU timestamps"
            );
        }
    }

    /// `picture_for` clamps the letterboxed viewport strictly within `[0, w] × [0, h]` across
    /// every width `1..=3840`, representative heights, and every aspect choice so `set_viewport`
    /// never panics from f32 rounding overshoot.
    #[test]
    fn picture_stays_within_viewport_bounds_across_widths_and_aspects() {
        let heights = [1u32, 240, 480, 600, 720, 960, 1080, 1440, 2160];
        for (aspect, _) in Aspect::CHOICES {
            for &h in &heights {
                let sh = h as f32;
                for w in 1..=3840u32 {
                    let sw = w as f32;
                    let [x, y, vw, vh] = picture_for(w, h, aspect.shown);
                    assert!(
                        x >= 0.0
                            && y >= 0.0
                            && vw >= 0.0
                            && vh >= 0.0
                            && x + vw <= sw
                            && y + vh <= sh,
                        "viewport out of bounds for {w}x{h} aspect {:?}: [{x}, {y}, {vw}, {vh}] (x+vw={}, y+vh={})",
                        aspect,
                        x + vw,
                        y + vh
                    );
                }
            }
        }
    }

    /// Standalone overlays (`overlay_input`, `viewer::bar`) honour HiDPI `scale_factor()` via
    /// `native_pixels_per_point`, size `screen_rect` by `scale * zoom_factor`, clamp invalid
    /// scales to `1.0`, and return physical-pixel bounds for `viewer::bar`.
    #[test]
    fn overlays_scale_cleanly_for_hidpi() {
        let ctx = crate::ui::context();
        assert_eq!(ctx.zoom_factor(), crate::ui::ZOOM);
        let (w, h) = (1920u32, 1080u32);

        let (in1, ppp1) = overlay_input(&ctx, w, h, 1.0);
        let (in2, ppp2) = overlay_input(&ctx, w, h, 2.0);
        assert_eq!(ppp1, 1.5);
        assert_eq!(ppp2, 3.0);
        assert_eq!(
            in1.viewports[&egui::ViewportId::ROOT].native_pixels_per_point,
            Some(1.0)
        );
        assert_eq!(
            in2.viewports[&egui::ViewportId::ROOT].native_pixels_per_point,
            Some(2.0)
        );
        assert_eq!(in1.screen_rect.unwrap().size(), egui::vec2(1280.0, 720.0));
        assert_eq!(in2.screen_rect.unwrap().size(), egui::vec2(640.0, 360.0));

        // egui produces matching output pixels_per_point for both scales.
        let out1 = ctx.run_ui(in1, |_| {});
        let out2 = ctx.run_ui(in2, |_| {});
        assert_eq!(out1.pixels_per_point, 1.5);
        assert_eq!(out2.pixels_per_point, 3.0);

        // Non-finite or non-positive scale factors fall back to 1.0.
        for bad in [0.0, -2.0, f32::NAN, f32::INFINITY] {
            let (inp, ppp) = overlay_input(&ctx, w, h, bad);
            assert_eq!(ppp, 1.5, "bad scale {bad:?}");
            assert_eq!(
                inp.viewports[&egui::ViewportId::ROOT].native_pixels_per_point,
                Some(1.0)
            );
        }

        // End-to-end check on `viewer::bar`:
        // 1. At 2x HiDPI (3840x2160 @ scale 2.0, same 1280x720 logical viewport as 1920x1080 @
        //    scale 1.0), the bar scales cleanly in physical pixels (> 1.5x).
        // 2. At a cramped 1920x1080 @ scale 2.0 (640x360 logical), the compact single-row
        //    fallback keeps the bar inside bounds and below Melee's % HUD.
        if let Some(gpu) = Gpu::for_tests() {
            let out = target(&gpu, w, h);
            let view = out.create_view(&Default::default());
            let mut painter = crate::ui::Painter::new(&gpu, wgpu::TextureFormat::Rgba8Unorm);
            assert_eq!(painter.ctx.zoom_factor(), crate::ui::ZOOM);
            painter.clear = false;
            let bar_text = crate::viewer::BarText {
                status: "Paused".into(),
                time: "0:10 (frame 477) / 2:00".into(),
                progress: 0.25,
                meter: None,
                markers: Vec::new(),
                position: crate::viewer::Position {
                    tick: 600,
                    frame: 477,
                    offset: 124,
                    end: 7200,
                    first: -123,
                    last: 7076,
                },
                paused: true,
                speed: crate::viewer::Speed::Normal,
                has_panel: true,
            };
            let mut bar_input = crate::viewer::BarInput::default();
            let mut scrub = crate::viewer::ScrubState::default();
            let now = Instant::now();
            // Warm up two frames at each scale so egui settles the anchored Area size.
            let _ = crate::viewer::bar(
                &mut painter,
                &gpu,
                &bar_text,
                &mut bar_input,
                &mut scrub,
                now,
                &view,
                w,
                h,
                1.0,
            );
            let r1 = crate::viewer::bar(
                &mut painter,
                &gpu,
                &bar_text,
                &mut bar_input,
                &mut scrub,
                now,
                &view,
                w,
                h,
                1.0,
            )
            .rect;

            let (w2, h2_px) = (w * 2, h * 2);
            let out_hi = target(&gpu, w2, h2_px);
            let view_hi = out_hi.create_view(&Default::default());
            let _ = crate::viewer::bar(
                &mut painter,
                &gpu,
                &bar_text,
                &mut bar_input,
                &mut scrub,
                now,
                &view_hi,
                w2,
                h2_px,
                2.0,
            );
            let r_hi = crate::viewer::bar(
                &mut painter,
                &gpu,
                &bar_text,
                &mut bar_input,
                &mut scrub,
                now,
                &view_hi,
                w2,
                h2_px,
                2.0,
            )
            .rect;

            let _ = crate::viewer::bar(
                &mut painter,
                &gpu,
                &bar_text,
                &mut bar_input,
                &mut scrub,
                now,
                &view,
                w,
                h,
                2.0,
            );
            let r_cramped = crate::viewer::bar(
                &mut painter,
                &gpu,
                &bar_text,
                &mut bar_input,
                &mut scrub,
                now,
                &view,
                w,
                h,
                2.0,
            )
            .rect;

            let h1 = r1.max_y - r1.min_y;
            let h_hi = r_hi.max_y - r_hi.min_y;
            assert!(
                r1.min_x >= 0.0 && r1.max_x <= w as f32 && r1.min_y >= 0.0 && r1.max_y <= h as f32,
                "scale 1.0 bar out of bounds: {r1:?}"
            );
            assert!(
                r_hi.min_x >= 0.0
                    && r_hi.max_x <= w2 as f32
                    && r_hi.min_y >= 0.0
                    && r_hi.max_y <= h2_px as f32,
                "4K scale 2.0 bar out of bounds: {r_hi:?}"
            );
            assert!(
                h_hi > h1 * 1.5,
                "expected 4K scale 2.0 bar physical height ({h_hi}) > 1.5x 1080p scale 1.0 ({h1})"
            );
            let hud_bottom_px = 0.921 * h as f32;
            assert!(
                r_cramped.min_x >= 0.0
                    && r_cramped.max_x <= w as f32
                    && r_cramped.min_y >= hud_bottom_px - 1.5
                    && r_cramped.max_y <= h as f32 + 1.5,
                "cramped scale 2.0 bar must stay inside bounds and below % HUD ({hud_bottom_px:.1}): {r_cramped:?}"
            );
        }
    }

    #[test]
    fn windows_vulkan_fallback_retries_dx12_only_when_automatic() {
        // Primary succeeds: fallback must never be invoked.
        let mut fallback_called = false;
        let res = open_with_dx12_fallback(
            true,
            || Ok::<_, &str>("vulkan-gpu"),
            || {
                fallback_called = true;
                Ok("dx12-gpu")
            },
        );
        assert_eq!(res, Ok(("vulkan-gpu", false)));
        assert!(!fallback_called);

        // Primary device/surface failure with automatic selection falls back to DX12.
        let res = open_with_dx12_fallback(
            true,
            || Err::<&str, _>("vulkan device failed"),
            || Ok("dx12-gpu"),
        );
        assert_eq!(res, Ok(("dx12-gpu", true)));

        // Explicit `WGPU_BACKEND` (`can_fallback = false`) stays strict and does not retry DX12.
        let mut strict_fallback_called = false;
        let res = open_with_dx12_fallback(
            false,
            || Err::<&str, _>("vulkan surface has no formats"),
            || {
                strict_fallback_called = true;
                Ok("dx12-gpu")
            },
        );
        assert_eq!(res, Err("vulkan surface has no formats".to_owned()));
        assert!(!strict_fallback_called);

        // Both primary and DX12 fallback failing reports both causes.
        let res = open_with_dx12_fallback(
            true,
            || Err::<&str, _>("vulkan failed"),
            || Err("dx12 failed".to_owned()),
        );
        assert_eq!(
            res,
            Err("vulkan failed; DX12 fallback failed: dx12 failed".to_owned())
        );

        // Empty surface formats returns an error so `open_with_dx12_fallback` can recover cleanly.
        assert!(pick_surface_format(&[], "RTX, Vulkan").is_err());
        assert_eq!(
            pick_surface_format(
                &[
                    wgpu::TextureFormat::Bgra8UnormSrgb,
                    wgpu::TextureFormat::Bgra8Unorm
                ],
                "RTX, Vulkan"
            ),
            Ok(wgpu::TextureFormat::Bgra8Unorm)
        );
        assert_eq!(
            pick_surface_format(&[wgpu::TextureFormat::Rgba8UnormSrgb], "RTX, Vulkan"),
            Ok(wgpu::TextureFormat::Rgba8UnormSrgb)
        );
    }

    #[test]
    fn initial_surface_fallback_covers_empty_formats_and_configure_failure_without_mixing_devices()
    {
        use std::cell::RefCell;

        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum MockBackend {
            Vulkan,
            Dx12,
        }

        // Simulate `Shown::with_window` + deferred `App::init_device_state`: surface open, format
        // pick, and initial `surface.configure` run inside `open_with_dx12_fallback`, and
        // device-owned renderers are only constructed AFTER the final GPU is chosen.
        let run_startup = |can_fallback: bool,
                           vk_formats: &[wgpu::TextureFormat],
                           vk_configure: SurfaceConfigure|
         -> Result<
            (MockBackend, MockBackend, bool, Vec<&'static str>),
            String,
        > {
            let log: RefCell<Vec<&'static str>> = RefCell::new(Vec::new());
            let mut active_gpu = MockBackend::Vulkan;

            let ((surface_backend, configured, replacement), fell_back) = open_with_dx12_fallback(
                can_fallback,
                || {
                    log.borrow_mut().push("vk-create-surface");
                    let _fmt = pick_surface_format(vk_formats, "Mock, Vulkan")?;
                    log.borrow_mut().push("vk-configure");
                    let configured = initial_configure_result(vk_configure, "Mock, Vulkan")?;
                    Ok::<_, String>((MockBackend::Vulkan, configured, None))
                },
                || {
                    log.borrow_mut().push("dx12-open-gpu");
                    log.borrow_mut().push("dx12-create-surface");
                    let _fmt =
                        pick_surface_format(&[wgpu::TextureFormat::Bgra8Unorm], "Mock, Dx12")?;
                    log.borrow_mut().push("dx12-configure");
                    let configured =
                        initial_configure_result(SurfaceConfigure::Configured, "Mock, Dx12")?;
                    Ok((MockBackend::Dx12, configured, Some(MockBackend::Dx12)))
                },
            )?;
            if let Some(dx_gpu) = replacement {
                active_gpu = dx_gpu;
            }
            // Deferred renderer creation sees only the finalized `active_gpu`.
            log.borrow_mut().push("build-renderers");
            let renderer_backend = active_gpu;
            assert_eq!(
                surface_backend, renderer_backend,
                "renderer must never be created on a different backend than the swapchain"
            );
            Ok((
                surface_backend,
                renderer_backend,
                fell_back && configured,
                log.into_inner(),
            ))
        };

        // 1. Empty Vulkan surface formats triggers DX12 fallback before any renderer is built.
        let (surf, rend, fell_back, events) =
            run_startup(true, &[], SurfaceConfigure::Configured).expect("DX12 fallback");
        assert_eq!(
            (surf, rend, fell_back),
            (MockBackend::Dx12, MockBackend::Dx12, true)
        );
        assert_eq!(
            events,
            vec![
                "vk-create-surface",
                "dx12-open-gpu",
                "dx12-create-surface",
                "dx12-configure",
                "build-renderers",
            ]
        );

        // 2. Hard initial `configure_surface` failure on Vulkan triggers DX12 fallback before any
        //    renderer is built.
        let (surf, rend, fell_back, events) = run_startup(
            true,
            &[wgpu::TextureFormat::Bgra8Unorm],
            SurfaceConfigure::Failed("VK_ERROR_SURFACE_LOST_KHR".to_owned()),
        )
        .expect("DX12 fallback on configure failure");
        assert_eq!(
            (surf, rend, fell_back),
            (MockBackend::Dx12, MockBackend::Dx12, true)
        );
        assert_eq!(
            events,
            vec![
                "vk-create-surface",
                "vk-configure",
                "dx12-open-gpu",
                "dx12-create-surface",
                "dx12-configure",
                "build-renderers",
            ]
        );

        // 3. Transient `GpuWaitTimeout` stays on Vulkan (marks `reconfigure_needed`, no fallback).
        let (surf, rend, fell_back, events) = run_startup(
            true,
            &[wgpu::TextureFormat::Bgra8Unorm],
            SurfaceConfigure::Timeout,
        )
        .expect("Vulkan timeout retries later");
        assert_eq!(
            (surf, rend, fell_back),
            (MockBackend::Vulkan, MockBackend::Vulkan, false)
        );
        assert_eq!(
            events,
            vec!["vk-create-surface", "vk-configure", "build-renderers"]
        );

        // 4. Explicit `WGPU_BACKEND` (`can_fallback = false`) stays strict on both failures.
        assert!(run_startup(false, &[], SurfaceConfigure::Configured).is_err());
        assert!(
            run_startup(
                false,
                &[wgpu::TextureFormat::Bgra8Unorm],
                SurfaceConfigure::Failed("VK_ERROR_INCOMPATIBLE_DRIVER".to_owned()),
            )
            .is_err()
        );
    }

    #[test]
    fn oom_initial_configure_error_triggers_dx12_fallback() {
        let oom = wgpu::Error::OutOfMemory {
            source: Box::new(std::io::Error::other("swapchain allocation out of memory")),
        };
        let outcome = classify_surface_configure(None, Some(oom), false);
        assert!(
            matches!(
                &outcome,
                SurfaceConfigure::Failed(msg) if msg.to_ascii_lowercase().contains("out of memory")
            ),
            "OutOfMemory error must classify as hard Failed, got {outcome:?}"
        );

        let fallback = open_with_dx12_fallback(
            true,
            || initial_configure_result(outcome, "Mock, Vulkan").map(|_| "vulkan"),
            || Ok("dx12"),
        );
        assert_eq!(fallback, Ok(("dx12", true)));

        // Even if a transient validation timeout were simultaneously present, OutOfMemory wins.
        let timeout_val = wgpu::Error::Validation {
            source: Box::new(std::io::Error::other("timeout")),
            description: "Failed to wait for GPU to come idle".to_owned(),
        };
        let oom2 = wgpu::Error::OutOfMemory {
            source: Box::new(std::io::Error::other("swapchain OOM")),
        };
        let combined = classify_surface_configure(Some(timeout_val), Some(oom2), false);
        assert!(matches!(combined, SurfaceConfigure::Failed(_)));

        // Explicit `WGPU_BACKEND` (`can_fallback = false`) surfaces the OOM error without fallback.
        let strict = open_with_dx12_fallback(
            false,
            || initial_configure_result(combined, "Mock, Vulkan").map(|_| "vulkan"),
            || Ok("dx12"),
        );
        assert!(strict.is_err());
    }

    #[test]
    fn repeated_configure_timeout_keeps_reconfigure_needed_and_skips_acquire() {
        // Initial configure timed out: `initial_configure_result` succeeds with `configured=false`,
        // leaving `reconfigure_needed = true`.
        let configured = initial_configure_result(SurfaceConfigure::Timeout, "Mock, Vulkan")
            .expect("timeout ok");
        assert!(!configured);
        let mut reconfigure_needed = !configured;
        assert!(reconfigure_needed);

        let mut configure_calls = 0usize;
        let mut acquire_calls = 0usize;
        let step_acquire = |reconfigure_needed: &mut bool,
                            configure_calls: &mut usize,
                            acquire_calls: &mut usize,
                            size: (u32, u32),
                            configure_outcome: SurfaceConfigure| {
            let ready = ensure_surface_configured(reconfigure_needed, size, |_, _| {
                *configure_calls += 1;
                matches!(configure_outcome, SurfaceConfigure::Configured)
            });
            if !ready {
                return None;
            }
            *acquire_calls += 1;
            Some("frame")
        };

        // Retry 1 times out again: `reconfigure_needed` stays true and `get_current_texture` is
        // never called on the never-configured surface.
        assert_eq!(
            step_acquire(
                &mut reconfigure_needed,
                &mut configure_calls,
                &mut acquire_calls,
                (1280, 720),
                SurfaceConfigure::Timeout,
            ),
            None
        );
        assert!(reconfigure_needed);
        assert_eq!((configure_calls, acquire_calls), (1, 0));

        // Minimized window `(0, 0)` skips both configure and acquire cleanly.
        assert_eq!(
            step_acquire(
                &mut reconfigure_needed,
                &mut configure_calls,
                &mut acquire_calls,
                (0, 0),
                SurfaceConfigure::Configured,
            ),
            None
        );
        assert!(reconfigure_needed);
        assert_eq!((configure_calls, acquire_calls), (1, 0));

        // Retry 2 times out again: still keeps `reconfigure_needed` and skips acquire.
        assert_eq!(
            step_acquire(
                &mut reconfigure_needed,
                &mut configure_calls,
                &mut acquire_calls,
                (1280, 720),
                SurfaceConfigure::Timeout,
            ),
            None
        );
        assert!(reconfigure_needed);
        assert_eq!((configure_calls, acquire_calls), (2, 0));

        // Retry 3 succeeds: clears `reconfigure_needed` and proceeds to acquire.
        assert_eq!(
            step_acquire(
                &mut reconfigure_needed,
                &mut configure_calls,
                &mut acquire_calls,
                (1280, 720),
                SurfaceConfigure::Configured,
            ),
            Some("frame")
        );
        assert!(!reconfigure_needed);
        assert_eq!((configure_calls, acquire_calls), (3, 1));

        // Subsequent frame acquires directly without reconfiguring.
        assert_eq!(
            step_acquire(
                &mut reconfigure_needed,
                &mut configure_calls,
                &mut acquire_calls,
                (1280, 720),
                SurfaceConfigure::Timeout,
            ),
            Some("frame")
        );
        assert!(!reconfigure_needed);
        assert_eq!((configure_calls, acquire_calls), (3, 2));
    }
}
