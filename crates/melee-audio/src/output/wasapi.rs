//! The output device through WASAPI directly (Windows), for the smallest buffers it allows,
//! which cpal can't ask for. Shared, the stream asks the audio engine for its smallest period
//! (`IAudioClient3::InitializeSharedAudioStream`, available since Windows 10 where the driver
//! supports it, often 2 to 3 ms), else the engine's current period if another program holds it,
//! else the standard 10 ms; it wakes on either the engine's period event or a lock-free push
//! event when the game pushes samples, draining directly into the device buffer up to one period
//! plus adaptive margin instead of keeping two periods behind a separate ring. Exclusive, it takes
//! the device itself at its smallest period, in a format the device plays natively, and no other
//! program's sound plays until it lets go. A thread of its own, raised to the multimedia
//! scheduler's "Pro Audio" class, drives the device's buffer.
//!
//! The thread keeps the device: the system tells it of every device added, removed or changed
//! and of a new default (`IMMNotificationClient`), and when the device it plays on is no longer
//! the one it should (the one the options name while it's there, else the default), or fails
//! (`AUDCLNT_E_DEVICE_INVALIDATED` once it's unplugged, or its events stop), it opens the right
//! one and plays on.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use cpal::Sample as _;
use cpal::traits::{DeviceTrait, HostTrait};
use windows::Win32::Foundation::{
    CloseHandle, HANDLE, PROPERTYKEY, WAIT_EVENT, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED, AUDCLNT_SHAREMODE_EXCLUSIVE,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, DEVICE_STATE, EDataFlow, ERole,
    IAudioClient, IAudioClient3, IAudioClock, IAudioRenderClient, IMMDevice, IMMDeviceEnumerator,
    IMMNotificationClient, IMMNotificationClient_Impl, MMDeviceEnumerator, WAVE_FORMAT_PCM,
    WAVEFORMATEX, WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0, eConsole, eRender,
};
use windows::Win32::Media::KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE};
use windows::Win32::Media::Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW, SetEvent,
    WaitForMultipleObjects, WaitForSingleObject,
};
use windows::core::{HSTRING, Interface, PCWSTR, implement, w};

use super::{
    Control, DirectPlan, DirectShared, First, Info, MARGIN, OutputOptions, Player, Resampler, Ring,
    Started, direct_queue_cap, first_device,
};

/// RAII guard for COM initialization on the audio thread: calls `CoUninitialize` only when
/// `CoInitializeEx` succeeded.
struct ComGuard(bool);

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: matches a successful `CoInitializeEx` on this thread.
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// RAII guard for a Win32 event `HANDLE`.
struct EventHandle(HANDLE);

impl Drop for EventHandle {
    fn drop(&mut self) {
        // SAFETY: handle owned by this guard, closed once.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Lock-free Win32 auto-reset event used to wake the WASAPI shared render loop as soon as
/// samples (or a discard/restart) are published to `Ring`, without calling `SetEvent` unless the
/// consumer explicitly armed `waiting` before sleeping.
pub(super) struct PushWake {
    event: Option<EventHandle>,
    waiting: AtomicBool,
}

// SAFETY: a Win32 event `HANDLE` can be signaled (`SetEvent`) and waited on
// (`WaitForMultipleObjects`) across threads; `EventHandle` closes it once when `Ring` drops.
unsafe impl Send for PushWake {}
unsafe impl Sync for PushWake {}

impl PushWake {
    pub(super) fn new() -> Self {
        // SAFETY: creating an unnamed auto-reset event with default security attributes.
        let event = unsafe { CreateEventW(None, false, false, None).ok().map(EventHandle) };
        Self {
            event,
            waiting: AtomicBool::new(false),
        }
    }

    /// Signals the waiting render loop if it armed `waiting`. Called from the producer right
    /// after publishing `head`, `cutoff_gen`, or `restart_asked` with `SeqCst` ordering.
    #[inline]
    pub(super) fn notify(&self) {
        if self.waiting.swap(false, Ordering::SeqCst)
            && let Some(ev) = &self.event
        {
            // SAFETY: `ev.0` is a valid event `HANDLE` owned by `self` until `Ring` drops.
            unsafe {
                let _ = SetEvent(ev.0);
            }
        }
    }

    /// Arms push-wake notification before the consumer re-checks `Ring` and enters
    /// `WaitForMultipleObjects`.
    #[inline]
    pub(super) fn arm(&self) {
        self.waiting.store(true, Ordering::SeqCst);
    }

    /// Clears push-wake notification after waking or skipping sleep.
    #[inline]
    pub(super) fn disarm(&self) {
        self.waiting.store(false, Ordering::Relaxed);
    }

    /// Raw Win32 event handle for `WaitForMultipleObjects`, if creation succeeded.
    #[inline]
    pub(super) fn handle(&self) -> Option<HANDLE> {
        self.event.as_ref().map(|e| e.0)
    }
}

/// RAII guard for an MMCSS task registration (`AvSetMmThreadCharacteristicsW`).
struct MmcssGuard(HANDLE);

impl Drop for MmcssGuard {
    fn drop(&mut self) {
        // SAFETY: handle returned by `AvSetMmThreadCharacteristicsW` on this thread.
        unsafe {
            let _ = AvRevertMmThreadCharacteristics(self.0);
        }
    }
}

/// Starts the output's thread on the device `control`'s options name (else the default): its
/// first device, none if it hadn't answered in `OPEN_WAIT` (`Player::spawn`).
pub(super) fn spawn(ring: &Arc<Ring>, control: &Arc<Control>) -> Started {
    let (ring, ctl) = (ring.clone(), control.clone());
    Player::spawn(control, move |tx| {
        // SAFETY: COM is initialized once on this thread and closed at its end if init
        // succeeded; every interface below is used on this thread only, except the
        // notification client, which only sets flags.
        unsafe {
            let _com = ComGuard(CoInitializeEx(None, COINIT_MULTITHREADED).is_ok());
            keep(&ring, &ctl, Some(tx));
        }
    })
}

/// Runs the WASAPI keep-alive loop on the current worker thread as an automatic fallback after an
/// ASIO backend fails asynchronously or stalls. Caller must have already exited STA COM before
/// calling this function so MTA COM can be initialized cleanly.
pub(super) fn run_fallback(ring: &Arc<Ring>, control: &Arc<Control>) {
    // SAFETY: Caller exited STA COM before invoking fallback; COM MTA is initialized once and
    // uninitialized on return.
    unsafe {
        let _com = ComGuard(CoInitializeEx(None, COINIT_MULTITHREADED).is_ok());
        keep(ring, control, None);
    }
}

/// Tells the output's thread of every change to the system's devices.
#[implement(IMMNotificationClient)]
struct Notify(Arc<Control>);

impl IMMNotificationClient_Impl for Notify_Impl {
    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> windows::core::Result<()> {
        self.0.recheck.store(true, Ordering::Relaxed);
        Ok(())
    }

    fn OnDeviceAdded(&self, _: &PCWSTR) -> windows::core::Result<()> {
        self.0.recheck.store(true, Ordering::Relaxed);
        Ok(())
    }

    fn OnDeviceRemoved(&self, _: &PCWSTR) -> windows::core::Result<()> {
        self.0.recheck.store(true, Ordering::Relaxed);
        Ok(())
    }

    fn OnDefaultDeviceChanged(
        &self,
        flow: EDataFlow,
        role: ERole,
        _: &PCWSTR,
    ) -> windows::core::Result<()> {
        if flow == eRender && role == eConsole {
            self.0.recheck.store(true, Ordering::Relaxed);
        }
        Ok(())
    }

    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> windows::core::Result<()> {
        Ok(())
    }
}

const WATCH_STARTING: u8 = 0;
const WATCH_ALIVE: u8 = 1;
const WATCH_DEAD: u8 = 2;

/// Off-render-thread watcher that resolves endpoint notifications / option changes without
/// blocking the Pro Audio render loop with mutex locks, COM calls, or CPAL device enumeration.
struct DeviceWatch {
    /// `(generation, active_endpoint)`: generation bumps on every `set_active` so a stale watcher
    /// comparison from an earlier stream can never force a spurious reopen of its replacement.
    active: std::sync::Mutex<(u64, Option<(String, bool)>)>,
    reopen: std::sync::atomic::AtomicBool,
    stop: std::sync::atomic::AtomicBool,
    /// Watcher thread lifecycle (`WATCH_STARTING` -> `WATCH_ALIVE` -> `WATCH_DEAD`) so the render
    /// loop falls back to handling `control.recheck` directly if the watcher fails to spawn or
    /// initialize COM.
    state: std::sync::atomic::AtomicU8,
}

impl DeviceWatch {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            active: std::sync::Mutex::new((0, None)),
            reopen: std::sync::atomic::AtomicBool::new(false),
            stop: std::sync::atomic::AtomicBool::new(false),
            state: std::sync::atomic::AtomicU8::new(WATCH_STARTING),
        })
    }

    fn is_dead(&self) -> bool {
        self.state.load(Ordering::Acquire) == WATCH_DEAD
    }

    fn is_alive(&self) -> bool {
        self.state.load(Ordering::Acquire) == WATCH_ALIVE
    }

    fn set_active(&self, active: Option<(String, bool)>) {
        let mut slot = self.active.lock().unwrap_or_else(|e| e.into_inner());
        slot.0 = slot.0.wrapping_add(1);
        slot.1 = active;
        self.reopen.store(false, Ordering::Release);
    }

    fn spawn(
        self: &Arc<Self>,
        control: &Arc<Control>,
        listening: bool,
    ) -> Option<std::thread::JoinHandle<()>> {
        struct DeadOnDrop(Arc<DeviceWatch>);
        impl Drop for DeadOnDrop {
            fn drop(&mut self) {
                self.0.state.store(WATCH_DEAD, Ordering::Release);
            }
        }
        let watch = Arc::clone(self);
        let control = Arc::clone(control);
        let handle = std::thread::Builder::new()
            .name("audio-watch".into())
            .spawn(move || {
                let _dead = DeadOnDrop(Arc::clone(&watch));
                // SAFETY: COM is initialized once on this watcher thread for its lifetime.
                unsafe {
                    let _com = ComGuard(CoInitializeEx(None, COINIT_MULTITHREADED).is_ok());
                    let enumerator: IMMDeviceEnumerator =
                        match CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) {
                            Ok(e) => e,
                            Err(_) => return,
                        };
                    watch.state.store(WATCH_ALIVE, Ordering::Release);
                    // Run an initial check once active in case the device or options changed while
                    // `Device::open` or watcher startup was in flight.
                    let mut pending_recheck = true;
                    let mut last_poll = std::time::Instant::now();
                    while !watch.stop.load(Ordering::Relaxed) && !control.stopping() {
                        if control.recheck.swap(false, Ordering::Acquire) {
                            pending_recheck = true;
                        }
                        if !listening && last_poll.elapsed() >= Duration::from_secs(1) {
                            last_poll = std::time::Instant::now();
                            pending_recheck = true;
                        }
                        if pending_recheck {
                            let (gen_seen, active) = watch
                                .active
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .clone();
                            if let Some((cur_id, cur_excl)) = active {
                                pending_recheck = false;
                                let options = control.options();
                                let wanted_id = endpoint(&enumerator, &options).map(|e| e.1);
                                if options.exclusive != cur_excl
                                    || wanted_id.as_deref() != Ok(cur_id.as_str())
                                {
                                    let slot =
                                        watch.active.lock().unwrap_or_else(|e| e.into_inner());
                                    if slot.0 == gen_seen && slot.1.is_some() {
                                        watch.reopen.store(true, Ordering::Release);
                                    }
                                }
                            }
                            // When no stream is active, keep `pending_recheck` local rather than
                            // re-setting `control.recheck`, so `Control::idle` honors its reopen
                            // backoff while device/option changes during `Device::open` are still
                            // checked once a stream becomes active.
                        }
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
            })
            .ok();
        if handle.is_none() {
            self.state.store(WATCH_DEAD, Ordering::Release);
        }
        handle
    }
}

/// The output's thread: opens the device it should play on and plays the ring on it until
/// asked to stop, opening another whenever that device fails or stops being the one. The first
/// device opened, or why none could be, goes to `first`.
///
/// # Safety
/// COM is initialized on this thread.
unsafe fn keep(ring: &Arc<Ring>, control: &Arc<Control>, first: Option<mpsc::Sender<First>>) {
    // SAFETY: plain COM calls on this thread's objects.
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            match CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) {
                Ok(e) => e,
                Err(e) => {
                    let e = format!("the device enumerator: {e}");
                    if let Some(first) = first {
                        match first.send(First::Failed(e.clone())) {
                            Ok(()) => return,
                            Err(_) if control.stopping() => return,
                            Err(_) => {}
                        }
                    } else if control.stopping() {
                        return;
                    }
                    eprintln!("sound: WASAPI: {e}; trying cpal");
                    super::run_cpal(ring, control, None);
                    return;
                }
            };
        let notify: IMMNotificationClient = Notify(control.clone()).into();
        let listening = enumerator
            .RegisterEndpointNotificationCallback(&notify)
            .is_ok();
        let watch = DeviceWatch::new();
        let watch_thread = watch.spawn(control, listening);
        let mut first = first;
        let mut said = false;
        while !control.stopping() {
            control.recheck.store(false, Ordering::Relaxed);
            watch.set_active(None);
            let options = control.options();
            let reopen = first.is_none();
            match Device::open(&enumerator, &options) {
                Ok(mut d) => {
                    said = false;
                    if control.stopping() {
                        break;
                    }
                    control.opened.fetch_add(1, Ordering::Relaxed);
                    let info = d.info();
                    match first.take() {
                        Some(tx) => {
                            let _ = first_device(tx, ring, control, Ok(info));
                        }
                        None => eprintln!("sound: now {} Hz, {}", info.rate, info.describe),
                    }
                    if control.stopping() {
                        break;
                    }
                    watch.set_active(Some((d.id.clone(), d.options.exclusive)));
                    if watch.is_alive() {
                        // Force a fresh check once active in case the user changed device/options
                        // while `Device::open` was in flight.
                        control.recheck.store(true, Ordering::Release);
                    } else if control.recheck.swap(false, Ordering::AcqRel) {
                        // Watcher still starting or unavailable: check right here (outside Pro
                        // Audio) without setting a stale `recheck` flag that could trigger a
                        // spurious reopen if watcher startup fails.
                        let cur_opts = control.options();
                        let wanted_id = endpoint(&enumerator, &cur_opts).map(|e| e.1);
                        if cur_opts.exclusive != d.options.exclusive
                            || wanted_id.as_deref() != Ok(d.id.as_str())
                        {
                            watch.set_active(None);
                            continue;
                        }
                    }
                    // Discard any stale PCM (including `keep`-marked long-tick backlog queued
                    // while `Device::open` was running) right before playback starts.
                    if reopen {
                        ring.restart();
                    }
                    let started_at = std::time::Instant::now();
                    let play_res = d.play(ring, control, &watch, &enumerator, listening);
                    watch.set_active(None);
                    if let Err(e) = play_res {
                        eprintln!("sound: {e}; opening the output again");
                        if started_at.elapsed() < Duration::from_millis(200) {
                            control.idle(Duration::from_millis(250));
                        }
                    }
                }
                Err(e) => {
                    if let Some(tx) = first.take() {
                        if first_device(tx, ring, control, Err(e)) {
                            break;
                        }
                        said = true;
                        control.idle(Duration::from_secs(1));
                        continue;
                    }
                    if !said {
                        eprintln!("sound: no output ({e}); trying again as the devices change");
                        said = true;
                    }
                    control.idle(Duration::from_secs(1));
                }
            }
        }
        watch.stop.store(true, Ordering::Relaxed);
        if let Some(t) = watch_thread {
            let _ = t.join();
        }
        if listening {
            let _ = enumerator.UnregisterEndpointNotificationCallback(&notify);
        }
    }
}

/// An endpoint's ID.
///
/// # Safety
/// COM is initialized on this thread.
unsafe fn id_of(device: &IMMDevice) -> Result<String, String> {
    // SAFETY: the ID is a string COM allocated, read and freed once.
    unsafe {
        let p = device.GetId().map_err(err("the device's ID"))?;
        let id = p.to_string().map_err(|e| format!("the device's ID: {e}"));
        CoTaskMemFree(Some(p.0 as *const _));
        id
    }
}

/// The device `options` name while it's there (found by name among the active outputs, as
/// cpal lists them: WASAPI's endpoints and their friendly names), else the default, with its
/// ID and name.
///
/// # Safety
/// COM is initialized on this thread.
unsafe fn endpoint(
    enumerator: &IMMDeviceEnumerator,
    options: &OutputOptions,
) -> Result<(IMMDevice, String, String), String> {
    // SAFETY: plain COM calls.
    unsafe {
        let named = |want: &str| -> Option<(IMMDevice, String)> {
            let mut all = cpal::default_host().output_devices().ok()?;
            let id = all
                .find(|d| super::device_name(d).as_deref() == Some(want))?
                .id()
                .ok()?;
            let device = enumerator.GetDevice(&HSTRING::from(id.id())).ok()?;
            Some((device, id.id().to_owned()))
        };
        if !options.asio
            && let Some(want) = &options.device
            && let Some((device, id)) = named(want)
        {
            return Ok((device, id, want.clone()));
        }
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(err("no default audio output device"))?;
        let id = id_of(&device)?;
        let name = cpal::default_host()
            .output_devices()
            .ok()
            .and_then(|mut all| all.find(|d| d.id().is_ok_and(|i| i.id() == id)))
            .and_then(|d| super::device_name(&d))
            .unwrap_or_else(|| "the default device".to_owned());
        Ok((device, id, name))
    }
}

/// The device's sample format.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Sample {
    F32,
    I16,
    /// 32-bit words, of which `bits` are valid (24 or 32).
    I32 {
        bits: u16,
    },
}

impl Sample {
    fn bytes(self) -> u16 {
        match self {
            Sample::I16 => 2,
            _ => 4,
        }
    }

    fn name(self) -> String {
        match self {
            Sample::F32 => "float".into(),
            Sample::I16 => "16-bit".into(),
            Sample::I32 { bits } => format!("{bits}-bit"),
        }
    }
}

/// A format: the structure WASAPI takes, and what it means.
#[derive(Clone, Copy)]
struct Format {
    wave: WAVEFORMATEXTENSIBLE,
    sample: Sample,
    channels: usize,
    rate: u32,
}

impl Format {
    /// A format of our own making (`WAVEFORMATEXTENSIBLE`).
    fn new(rate: u32, channels: u16, sample: Sample) -> Format {
        let bytes = sample.bytes();
        let block = bytes * channels;
        let wave = WAVEFORMATEXTENSIBLE {
            Format: WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
                nChannels: channels,
                nSamplesPerSec: rate,
                nAvgBytesPerSec: rate * u32::from(block),
                nBlockAlign: block,
                wBitsPerSample: bytes * 8,
                cbSize: (size_of::<WAVEFORMATEXTENSIBLE>() - size_of::<WAVEFORMATEX>()) as u16,
            },
            Samples: WAVEFORMATEXTENSIBLE_0 {
                wValidBitsPerSample: match sample {
                    Sample::I32 { bits } => bits,
                    _ => bytes * 8,
                },
            },
            // Front left and right, then whatever follows.
            dwChannelMask: if channels == 2 { 0x3 } else { 0 },
            SubFormat: if sample == Sample::F32 {
                KSDATAFORMAT_SUBTYPE_IEEE_FLOAT
            } else {
                KSDATAFORMAT_SUBTYPE_PCM
            },
        };
        Format {
            wave,
            sample,
            channels: usize::from(channels),
            rate,
        }
    }

    /// Plain `WAVEFORMATEX` format for mono/stereo exclusive drivers that reject
    /// `WAVE_FORMAT_EXTENSIBLE`.
    fn plain(rate: u32, channels: u16, sample: Sample) -> Format {
        let bytes = sample.bytes();
        let block = bytes * channels;
        let tag = if sample == Sample::F32 {
            WAVE_FORMAT_IEEE_FLOAT as u16
        } else {
            WAVE_FORMAT_PCM as u16
        };
        let wave = WAVEFORMATEXTENSIBLE {
            Format: WAVEFORMATEX {
                wFormatTag: tag,
                nChannels: channels,
                nSamplesPerSec: rate,
                nAvgBytesPerSec: rate * u32::from(block),
                nBlockAlign: block,
                wBitsPerSample: bytes * 8,
                cbSize: 0,
            },
            ..Default::default()
        };
        Format {
            wave,
            sample,
            channels: usize::from(channels),
            rate,
        }
    }

    /// Validates a copied `WAVEFORMATEX` (and its extensible tail when `wFormatTag ==
    /// WAVE_FORMAT_EXTENSIBLE`).
    fn from_raw(base: WAVEFORMATEX, ext: Option<WAVEFORMATEXTENSIBLE>) -> Result<Format, String> {
        let rate = base.nSamplesPerSec;
        let channels = usize::from(base.nChannels);
        if rate == 0 || channels == 0 {
            return Err(format!(
                "the mix format has invalid geometry ({rate} Hz, {channels} channels)"
            ));
        }
        let tag = u32::from(base.wFormatTag);
        let extensible_min = (size_of::<WAVEFORMATEXTENSIBLE>() - size_of::<WAVEFORMATEX>()) as u16;
        let (wave, float, pcm, valid) = if tag == WAVE_FORMAT_EXTENSIBLE {
            let cb = base.cbSize;
            let Some(wave) = ext.filter(|_| cb >= extensible_min) else {
                return Err(format!(
                    "the mix format (extensible, cbSize {cb}) is truncated"
                ));
            };
            let sub = wave.SubFormat;
            let samples = wave.Samples;
            // SAFETY: for PCM/float extensible audio formats, the union holds wValidBitsPerSample.
            let valid = unsafe { samples.wValidBitsPerSample };
            (
                wave,
                sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
                sub == KSDATAFORMAT_SUBTYPE_PCM,
                valid,
            )
        } else {
            let wave = WAVEFORMATEXTENSIBLE {
                Format: base,
                ..Default::default()
            };
            (
                wave,
                tag == WAVE_FORMAT_IEEE_FLOAT,
                tag == WAVE_FORMAT_PCM,
                base.wBitsPerSample,
            )
        };
        let sample = match (float, pcm, base.wBitsPerSample) {
            (true, _, 32) => Sample::F32,
            (_, true, 16) => Sample::I16,
            (_, true, 32) if valid == 0 || valid <= 32 => Sample::I32 {
                bits: if valid == 0 { 32 } else { valid },
            },
            _ => {
                let bits = base.wBitsPerSample;
                return Err(format!(
                    "the mix format (tag {tag:#x}, {bits} bits) isn't one the player writes"
                ));
            }
        };
        let expected_block = base.nChannels.checked_mul(sample.bytes());
        if expected_block != Some(base.nBlockAlign) {
            let got = base.nBlockAlign;
            return Err(format!(
                "the mix format has mismatched block alignment ({got} bytes for {channels}x{} bytes)",
                sample.bytes()
            ));
        }
        Ok(Format {
            wave,
            sample,
            channels,
            rate,
        })
    }

    /// The format WASAPI hands back (the engine's mix format), copied, and freed.
    ///
    /// # Safety
    /// `p` is a `WAVEFORMATEX` (or the extensible one its tag and `cbSize` say) from
    /// `CoTaskMemAlloc`.
    unsafe fn take(p: *mut WAVEFORMATEX) -> Result<Format, String> {
        if p.is_null() {
            return Err("the mix format was null".into());
        }
        // SAFETY: as the caller promises; the extensible part is read only when both the tag
        // and `cbSize` confirm those bytes are present, and `p` is always freed once.
        let (base, ext) = unsafe {
            let base = p.read_unaligned();
            let extensible_min =
                (size_of::<WAVEFORMATEXTENSIBLE>() - size_of::<WAVEFORMATEX>()) as u16;
            let ext = if u32::from(base.wFormatTag) == WAVE_FORMAT_EXTENSIBLE
                && base.cbSize >= extensible_min
            {
                Some(p.cast::<WAVEFORMATEXTENSIBLE>().read_unaligned())
            } else {
                None
            };
            CoTaskMemFree(Some(p as *const _));
            (base, ext)
        };
        Format::from_raw(base, ext)
    }

    fn ptr(&self) -> *const WAVEFORMATEX {
        &self.wave.Format
    }
}

/// 100-nanosecond units to and from device samples.
fn hns_to_frames(hns: i64, rate: u32) -> u32 {
    ((hns * i64::from(rate) + 5_000_000) / 10_000_000) as u32
}

fn frames_to_hns(frames: u32, rate: u32) -> i64 {
    (i64::from(frames) * 10_000_000 + i64::from(rate) / 2) / i64::from(rate)
}

fn err(what: &str) -> impl Fn(windows::core::Error) -> String + '_ {
    move |e| format!("{what}: {e}")
}

/// An opened device stream.
struct Device {
    client: IAudioClient,
    render: IAudioRenderClient,
    clock: IAudioClock,
    event: EventHandle,
    format: Format,
    exclusive: bool,
    /// The period the events come at, and the device buffer, in device samples.
    period: u32,
    buffer: u32,
    /// The device samples kept queued (shared mode), and the engine's own latency.
    queue: u32,
    stream_latency: Duration,
    /// Audio clock frequency and initial silent frames primed before `Start`.
    freq: u64,
    initial_written: u64,
    how: String,
    /// The endpoint's ID and name, and the options it was opened by.
    id: String,
    name: String,
    options: OutputOptions,
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: `Stop` is idempotent on an initialized `IAudioClient`.
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

impl Device {
    /// The device `options` name (else the default), opened by them.
    ///
    /// # Safety
    /// COM is initialized on this thread.
    unsafe fn open(
        enumerator: &IMMDeviceEnumerator,
        options: &OutputOptions,
    ) -> Result<Device, String> {
        // SAFETY: plain COM calls on interfaces this thread made.
        unsafe {
            let (device, id, name) = endpoint(enumerator, options)?;
            let opened = match options.exclusive {
                true => match Device::open_exclusive(&device) {
                    Ok(d) => Ok(d),
                    Err(e) => {
                        eprintln!("sound: exclusive mode: {e}; sharing the device");
                        Device::open_shared(&device)
                    }
                },
                false => Device::open_shared(&device),
            };
            opened.map(|mut d| {
                d.id = id;
                d.name = name;
                d.options = options.clone();
                d
            })
        }
    }

    /// The engine's smallest period, or its current one, or the standard way.
    unsafe fn open_shared(device: &IMMDevice) -> Result<Device, String> {
        // SAFETY: plain COM calls; the formats outlive the calls that read them.
        unsafe {
            let client3: IAudioClient3 = device
                .Activate(CLSCTX_ALL, None)
                .map_err(err("the audio client"))?;
            let format = Format::take(client3.GetMixFormat().map_err(err("the mix format"))?)?;
            let (mut default, mut fundamental, mut min, mut max) = (0, 0, 0, 0);
            let periods = client3
                .GetSharedModeEnginePeriod(
                    format.ptr(),
                    &mut default,
                    &mut fundamental,
                    &mut min,
                    &mut max,
                )
                .is_ok();
            let mut current = 0;
            let mut current_format = std::ptr::null_mut();
            if client3
                .GetCurrentSharedModeEnginePeriod(&mut current_format, &mut current)
                .is_ok()
            {
                CoTaskMemFree(Some(current_format as *const _));
            }
            let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
            let mut low: Option<(IAudioClient3, u32)> = None;
            if periods && min > 0 && min < default {
                let mut candidates = Vec::with_capacity(2);
                candidates.push(min);
                if current > 0 && current < default && current != min {
                    candidates.push(current);
                }
                let mut next_client = Some(client3);
                for p in candidates {
                    // A client whose initialization failed can't be initialized again.
                    let c: IAudioClient3 = match next_client.take() {
                        Some(c) => c,
                        None => device
                            .Activate(CLSCTX_ALL, None)
                            .map_err(err("the audio client"))?,
                    };
                    if c.InitializeSharedAudioStream(flags, p, format.ptr(), None)
                        .is_ok()
                    {
                        low = Some((c, p));
                        break;
                    }
                }
            }
            let (client, period, how) = match low {
                Some((c, p)) => (
                    c.cast::<IAudioClient>().map_err(err("IAudioClient"))?,
                    p,
                    format!(
                        "WASAPI shared, low-latency engine period (smallest {min}, standard {default})"
                    ),
                ),
                None => {
                    // A client whose initialization failed can't be initialized again.
                    let client: IAudioClient = device
                        .Activate(CLSCTX_ALL, None)
                        .map_err(err("the audio client"))?;
                    client
                        .Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 0, 0, format.ptr(), None)
                        .map_err(err("initializing the shared stream"))?;
                    let mut hns = 0;
                    client
                        .GetDevicePeriod(Some(&mut hns), None)
                        .map_err(err("the device period"))?;
                    let why = if periods && min < default {
                        "the engine's period is held at the standard by another program"
                    } else {
                        "the driver has no smaller engine period"
                    };
                    (
                        client,
                        hns_to_frames(hns, format.rate),
                        format!("WASAPI shared, standard engine period ({why})"),
                    )
                }
            };
            Device::finish(client, format, false, period, how)
        }
    }

    /// The device itself at its smallest period, in the first format it takes natively.
    unsafe fn open_exclusive(device: &IMMDevice) -> Result<Device, String> {
        // SAFETY: plain COM calls; the formats outlive the calls that read them.
        unsafe {
            let client: IAudioClient = device
                .Activate(CLSCTX_ALL, None)
                .map_err(err("the audio client"))?;
            let mix = Format::take(client.GetMixFormat().map_err(err("the mix format"))?)?;
            let (mut default, mut min) = (0i64, 0i64);
            client
                .GetDevicePeriod(Some(&mut default), Some(&mut min))
                .map_err(err("the device period"))?;
            let mut rates = Vec::with_capacity(3);
            for r in [mix.rate, 48_000, 44_100] {
                if !rates.contains(&r) {
                    rates.push(r);
                }
            }
            let mut channels = vec![2, mix.channels as u16];
            channels.dedup();
            let samples = [
                Sample::F32,
                Sample::I32 { bits: 32 },
                Sample::I32 { bits: 24 },
                Sample::I16,
            ];
            let mut candidates = Vec::new();
            for &r in &rates {
                for &c in &channels {
                    for &s in &samples {
                        candidates.push(Format::new(r, c, s));
                        if c <= 2 && !matches!(s, Sample::I32 { bits } if bits != 32) {
                            candidates.push(Format::plain(r, c, s));
                        }
                    }
                }
            }
            let format = candidates
                .into_iter()
                .find(|f| {
                    client
                        .IsFormatSupported(AUDCLNT_SHAREMODE_EXCLUSIVE, f.ptr(), None)
                        .is_ok()
                })
                .ok_or("the device takes none of the formats the player writes")?;
            let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
            let init = |c: &IAudioClient, hns: i64| {
                c.Initialize(
                    AUDCLNT_SHAREMODE_EXCLUSIVE,
                    flags,
                    hns,
                    hns,
                    format.ptr(),
                    None,
                )
            };
            let client = match init(&client, min) {
                Ok(()) => client,
                Err(e) if e.code() == AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED => {
                    // The period the device can do near the smallest, on a new client; release
                    // the rejected client first per WASAPI's alignment retry sequence.
                    let frames = client.GetBufferSize().map_err(err("the buffer size"))?;
                    drop(client);
                    let client: IAudioClient = device
                        .Activate(CLSCTX_ALL, None)
                        .map_err(err("the audio client"))?;
                    init(&client, frames_to_hns(frames, format.rate))
                        .map_err(err("initializing the exclusive stream"))?;
                    client
                }
                Err(e) => return Err(format!("initializing the exclusive stream: {e}")),
            };
            let period = client.GetBufferSize().map_err(err("the buffer size"))?;
            let how = format!(
                "WASAPI exclusive (no other program's sound plays; smallest device period {:.2} ms)",
                min as f64 / 10_000.0
            );
            Device::finish(client, format, true, period, how)
        }
    }

    /// The event, the services and the sizes of an initialized client.
    unsafe fn finish(
        client: IAudioClient,
        format: Format,
        exclusive: bool,
        period: u32,
        how: String,
    ) -> Result<Device, String> {
        // SAFETY: plain COM and kernel calls on this thread's objects. `event` is bound before
        // `client` so any early error drops `client` (and its services) before `CloseHandle`.
        unsafe {
            let event =
                EventHandle(CreateEventW(None, false, false, None).map_err(err("an event"))?);
            let client = client;
            client
                .SetEventHandle(event.0)
                .map_err(err("the stream's event"))?;
            let buffer = client.GetBufferSize().map_err(err("the buffer size"))?;
            let render: IAudioRenderClient =
                client.GetService().map_err(err("the render client"))?;
            let clock: IAudioClock = client.GetService().map_err(err("the audio clock"))?;
            let freq = clock.GetFrequency().map_err(err("the clock's rate"))?;
            let hns = client.GetStreamLatency().unwrap_or(0);
            let period = period.max(1);
            let queue = direct_queue_cap(period, buffer, format.rate, MARGIN);
            // Prime silence and start the stream as part of opening so failures fall back from
            // exclusive -> shared or WASAPI -> cpal before publishing `opened`. Shared mode primes
            // one period instead of two so push-woken direct fills start without an extra period
            // of initial silence queued ahead of the first tick.
            let first = if exclusive {
                buffer
            } else {
                period.min(buffer)
            };
            render
                .GetBuffer(first)
                .map_err(err("the device's buffer"))?;
            render
                .ReleaseBuffer(first, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)
                .map_err(err("the device's buffer"))?;
            client.Start().map_err(err("starting the stream"))?;
            Ok(Device {
                client,
                render,
                clock,
                event,
                format,
                exclusive,
                period,
                buffer,
                queue,
                stream_latency: Duration::from_nanos(hns.max(0) as u64 * 100),
                freq,
                initial_written: u64::from(first),
                how,
                id: String::new(),
                name: String::new(),
                options: OutputOptions::default(),
            })
        }
    }

    fn info(&self) -> Info {
        let rate = self.format.rate;
        let ms = |n: u32| f64::from(n) * 1000.0 / f64::from(rate);
        Info {
            rate,
            buffer: Some(self.period),
            describe: format!(
                "{}, {}-sample period ({:.2} ms), {} kept queued of a {}-sample buffer, {} Hz {} x{}, on {}",
                self.how,
                self.period,
                ms(self.period),
                if self.exclusive {
                    "one period".to_owned()
                } else {
                    format!("push-woken direct, {} samples target", self.queue)
                },
                self.buffer,
                rate,
                self.format.sample.name(),
                self.format.channels,
                self.name
            ),
        }
    }

    /// Plays the ring until asked to stop or the watcher reports the target device/mode changed
    /// (`Ok`), or until it fails (`Err`). Never performs COM enumeration or mutex locks inside
    /// the Pro Audio render loop.
    unsafe fn play(
        &mut self,
        ring: &Arc<Ring>,
        control: &Control,
        watch: &DeviceWatch,
        enumerator: &IMMDeviceEnumerator,
        listening: bool,
    ) -> Result<(), String> {
        enum LoopExit {
            Stop,
            DeviceChanged,
            Lost,
            #[cfg(test)]
            TestFailed,
            Error(&'static str, windows::core::Error),
        }
        // SAFETY: plain COM and kernel calls on this thread's objects; each buffer WASAPI hands
        // out is written within the frames asked for, in its format, before it's released.
        unsafe {
            if control.stopping() {
                return Ok(());
            }
            let freq = self.freq;
            let mut qpc = 0;
            let _ = QueryPerformanceFrequency(&mut qpc);
            let rate = f64::from(self.format.rate);
            let mut written = self.initial_written;
            let exit = if self.exclusive {
                let mut resampler = Resampler::try_new(ring.clone(), self.format.rate)?;
                let mut task = 0;
                let _mmcss = AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task)
                    .ok()
                    .map(MmcssGuard);
                let mut last_fallback_poll = std::time::Instant::now();
                let mut missed_events = 0u32;
                const MAX_MISSED_EVENTS: u32 = 10;
                loop {
                    if control.stopping() {
                        break LoopExit::Stop;
                    }
                    #[cfg(test)]
                    if control.failed() {
                        break LoopExit::TestFailed;
                    }
                    if watch.reopen.swap(false, Ordering::Acquire) {
                        break LoopExit::DeviceChanged;
                    }
                    if watch.is_dead()
                        && (control.recheck.swap(false, Ordering::AcqRel)
                            || (!listening
                                && last_fallback_poll.elapsed() >= Duration::from_secs(1)))
                    {
                        last_fallback_poll = std::time::Instant::now();
                        let cur_opts = control.options();
                        let wanted_id = endpoint(enumerator, &cur_opts).map(|e| e.1);
                        if cur_opts.exclusive != self.options.exclusive
                            || wanted_id.as_deref() != Ok(self.id.as_str())
                        {
                            break LoopExit::DeviceChanged;
                        }
                    }
                    if control.lost.swap(false, Ordering::Relaxed) {
                        break LoopExit::Lost;
                    }
                    match WaitForSingleObject(self.event.0, 200) {
                        WAIT_OBJECT_0 => {
                            missed_events = 0;
                        }
                        WAIT_TIMEOUT => {
                            // No period for 200 ms: the device may be gone, which only its calls
                            // say (AUDCLNT_E_DEVICE_INVALIDATED), or the driver stopped signaling
                            // render events without invalidating the client.
                            if let Err(e) = self.client.GetCurrentPadding() {
                                break LoopExit::Error("the device's queue", e);
                            }
                            missed_events += 1;
                            if missed_events >= MAX_MISSED_EVENTS {
                                break LoopExit::Lost;
                            }
                            continue;
                        }
                        _ => {
                            break LoopExit::Lost;
                        }
                    }
                    let frames = self.buffer;
                    if frames == 0 {
                        continue;
                    }
                    // When the first sample written now is heard: what the device still holds
                    // (less what it played since it took the position, which moves a period at a
                    // time), and the engine's latency.
                    let (mut position, mut at) = (0, 0);
                    if self.clock.GetPosition(&mut position, Some(&mut at)).is_ok() && freq > 0 {
                        let mut now = 0;
                        let since = if QueryPerformanceCounter(&mut now).is_ok() && qpc > 0 {
                            (now as f64 / qpc as f64 - at as f64 / 1e7).max(0.0)
                        } else {
                            0.0
                        };
                        let held = written as f64 / rate - position as f64 / freq as f64 - since;
                        let d = Duration::from_secs_f64(held.max(0.0)) + self.stream_latency;
                        resampler.ring.meters.device(d);
                    }
                    let data = match self.render.GetBuffer(frames) {
                        Ok(p) => p,
                        Err(e) => break LoopExit::Error("the device's buffer", e),
                    };
                    let n = frames as usize;
                    let ch = self.format.channels;
                    let flags = if write(&mut resampler, data, n, ch, self.format.sample) {
                        0
                    } else {
                        AUDCLNT_BUFFERFLAGS_SILENT.0 as u32
                    };
                    if let Err(e) = self.render.ReleaseBuffer(frames, flags) {
                        break LoopExit::Error("the device's buffer", e);
                    }
                    written += u64::from(frames);
                }
            } else {
                // Push-woken direct shared mode: wake on either `wasapi_event` or `push_event`,
                // draining `Ring` straight into `IAudioRenderClient` up to `1 period + margin`.
                let mut direct = DirectShared::try_new(
                    ring.clone(),
                    self.format.rate,
                    self.period,
                    self.buffer,
                    self.initial_written.min(u64::from(u32::MAX)) as u32,
                )?;
                let mut task = 0;
                let _mmcss = AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task)
                    .ok()
                    .map(MmcssGuard);
                let mut last_fallback_poll = std::time::Instant::now();
                let mut last_wasapi_event = std::time::Instant::now();
                let period_secs = f64::from(self.period) / rate;
                let mut on_wasapi_event = false;
                let mut elapsed_periods = 0u32;
                const WATCHDOG: Duration = Duration::from_secs(2);
                const WAIT_PUSH_EVENT: WAIT_EVENT = WAIT_EVENT(WAIT_OBJECT_0.0 + 1);
                loop {
                    if control.stopping() {
                        break LoopExit::Stop;
                    }
                    #[cfg(test)]
                    if control.failed() {
                        break LoopExit::TestFailed;
                    }
                    if watch.reopen.swap(false, Ordering::Acquire) {
                        break LoopExit::DeviceChanged;
                    }
                    if watch.is_dead()
                        && (control.recheck.swap(false, Ordering::AcqRel)
                            || (!listening
                                && last_fallback_poll.elapsed() >= Duration::from_secs(1)))
                    {
                        last_fallback_poll = std::time::Instant::now();
                        let cur_opts = control.options();
                        let wanted_id = endpoint(enumerator, &cur_opts).map(|e| e.1);
                        if cur_opts.exclusive != self.options.exclusive
                            || wanted_id.as_deref() != Ok(self.id.as_str())
                        {
                            break LoopExit::DeviceChanged;
                        }
                    }
                    if control.lost.swap(false, Ordering::Relaxed) {
                        break LoopExit::Lost;
                    }
                    if !on_wasapi_event && last_wasapi_event.elapsed() >= WATCHDOG {
                        break LoopExit::Lost;
                    }

                    let mut padding = match self.client.GetCurrentPadding() {
                        Ok(p) => p,
                        Err(e) => break LoopExit::Error("the device's queue", e),
                    };
                    // If `wasapi_event` fired concurrently with a push wake, consume it now and
                    // re-read `padding` so `padding` and `last_wasapi_event` stay consistent.
                    if !on_wasapi_event && WaitForSingleObject(self.event.0, 0) == WAIT_OBJECT_0 {
                        let elapsed = last_wasapi_event.elapsed();
                        last_wasapi_event = std::time::Instant::now();
                        elapsed_periods =
                            (elapsed.as_secs_f64() / period_secs).round().max(1.0) as u32;
                        on_wasapi_event = true;
                        padding = match self.client.GetCurrentPadding() {
                            Ok(p) => p,
                            Err(e) => break LoopExit::Error("the device's queue", e),
                        };
                    }

                    let rem_in_period = if on_wasapi_event {
                        self.period
                    } else {
                        let elapsed_frames =
                            (last_wasapi_event.elapsed().as_secs_f64() * rate) as u32;
                        self.period.saturating_sub(elapsed_frames)
                    };
                    let plan =
                        direct.plan(padding, rem_in_period, on_wasapi_event, elapsed_periods);
                    on_wasapi_event = false;
                    elapsed_periods = 0;

                    if plan.frames > 0 {
                        let padding_secs = f64::from(padding) / rate;
                        let mut held_secs = padding_secs + f64::from(rem_in_period) / rate;
                        let (mut position, mut at) = (0, 0);
                        if self.clock.GetPosition(&mut position, Some(&mut at)).is_ok() && freq > 0
                        {
                            let pos_frames = (position as f64 * rate / freq as f64).round() as u64;
                            let min_written = pos_frames.saturating_add(u64::from(padding));
                            if written < min_written {
                                written = min_written;
                            }
                            let mut now = 0;
                            let since = if QueryPerformanceCounter(&mut now).is_ok() && qpc > 0 {
                                (now as f64 / qpc as f64 - at as f64 / 1e7).max(0.0)
                            } else {
                                0.0
                            };
                            let clock_held =
                                written as f64 / rate - position as f64 / freq as f64 - since;
                            held_secs = clock_held.max(padding_secs);
                        }
                        let d = Duration::from_secs_f64(held_secs.max(0.0)) + self.stream_latency;
                        direct.resampler.ring.meters.device(d);

                        let data = match self.render.GetBuffer(plan.frames) {
                            Ok(p) => p,
                            Err(e) => break LoopExit::Error("the device's buffer", e),
                        };
                        let ch = self.format.channels;
                        let flags =
                            if write_direct(&mut direct, &plan, data, ch, self.format.sample) {
                                0
                            } else {
                                AUDCLNT_BUFFERFLAGS_SILENT.0 as u32
                            };
                        if let Err(e) = self.render.ReleaseBuffer(plan.frames, flags) {
                            break LoopExit::Error("the device's buffer", e);
                        }
                        written += u64::from(plan.frames);
                    }

                    let padding_now = padding.saturating_add(plan.frames);
                    if let Some(push_handle) = ring.push_wake.handle() {
                        ring.push_wake.arm();
                        if direct.has_work(padding_now) {
                            ring.push_wake.disarm();
                            continue;
                        }
                        let handles = [self.event.0, push_handle];
                        let wait = WaitForMultipleObjects(&handles, false, 200);
                        ring.push_wake.disarm();
                        match wait {
                            WAIT_OBJECT_0 => {
                                let elapsed = last_wasapi_event.elapsed();
                                last_wasapi_event = std::time::Instant::now();
                                elapsed_periods =
                                    (elapsed.as_secs_f64() / period_secs).round().max(1.0) as u32;
                                on_wasapi_event = true;
                            }
                            WAIT_PUSH_EVENT => {}
                            WAIT_TIMEOUT => {
                                if let Err(e) = self.client.GetCurrentPadding() {
                                    break LoopExit::Error("the device's queue", e);
                                }
                            }
                            _ => {
                                break LoopExit::Lost;
                            }
                        }
                    } else {
                        match WaitForSingleObject(self.event.0, 200) {
                            WAIT_OBJECT_0 => {
                                let elapsed = last_wasapi_event.elapsed();
                                last_wasapi_event = std::time::Instant::now();
                                elapsed_periods =
                                    (elapsed.as_secs_f64() / period_secs).round().max(1.0) as u32;
                                on_wasapi_event = true;
                            }
                            WAIT_TIMEOUT => {
                                if let Err(e) = self.client.GetCurrentPadding() {
                                    break LoopExit::Error("the device's queue", e);
                                }
                            }
                            _ => {
                                break LoopExit::Lost;
                            }
                        }
                    }
                }
            };
            let _ = self.client.Stop();
            match exit {
                LoopExit::Stop => Ok(()),
                LoopExit::DeviceChanged => {
                    eprintln!("sound: the output device changed");
                    Ok(())
                }
                LoopExit::Lost => Err("the device stopped".to_owned()),
                #[cfg(test)]
                LoopExit::TestFailed => Err("the device went away (a test's)".to_owned()),
                LoopExit::Error(what, e) => Err(format!("{what}: {e}")),
            }
        }
    }
}

/// Fills `frames` frames of `channels` samples at `data` from the resampler using unaligned-safe
/// writes into potentially uninitialized WASAPI buffer memory. Returns `false` if the buffer could
/// not be written and must be released with `AUDCLNT_BUFFERFLAGS_SILENT`.
///
/// # Safety
/// `data` points at `frames * channels * sample.bytes()` writable bytes (need not be initialized).
unsafe fn write(
    resampler: &mut Resampler,
    data: *mut u8,
    frames: usize,
    channels: usize,
    sample: Sample,
) -> bool {
    if data.is_null() || frames == 0 || channels == 0 {
        return false;
    }
    let Some(total_bytes) = frames
        .checked_mul(channels)
        .and_then(|n| n.checked_mul(usize::from(sample.bytes())))
    else {
        return false;
    };
    // SAFETY: `data` is non-null and points at `total_bytes` writable bytes; `MaybeUninit<u8>` has
    // alignment 1 and does not require the backing WASAPI packet memory to be initialized.
    let out = unsafe {
        std::slice::from_raw_parts_mut(data.cast::<std::mem::MaybeUninit<u8>>(), total_bytes)
    };
    write_uninit(resampler, out, frames, channels, sample);
    true
}

/// Fills `plan.frames` frames of `channels` samples at `data` from `DirectShared` using
/// unaligned-safe writes into potentially uninitialized WASAPI buffer memory.
///
/// # Safety
/// `data` points at `plan.frames * channels * sample.bytes()` writable bytes.
unsafe fn write_direct(
    direct: &mut DirectShared,
    plan: &DirectPlan,
    data: *mut u8,
    channels: usize,
    sample: Sample,
) -> bool {
    let frames = plan.frames as usize;
    if data.is_null() || frames == 0 || channels == 0 {
        return false;
    }
    let Some(total_bytes) = frames
        .checked_mul(channels)
        .and_then(|n| n.checked_mul(usize::from(sample.bytes())))
    else {
        return false;
    };
    // SAFETY: `data` is non-null and points at `total_bytes` writable bytes; `MaybeUninit<u8>` has
    // alignment 1 and does not require the backing WASAPI packet memory to be initialized.
    let out = unsafe {
        std::slice::from_raw_parts_mut(data.cast::<std::mem::MaybeUninit<u8>>(), total_bytes)
    };
    write_uninit_with(out, channels, sample, |put| direct.emit(plan, put));
    true
}

/// Fills an uninitialized raw byte buffer of `frames` frames of `channels` samples in `sample`'s
/// native-endian format, with no alignment or prior initialization requirement on `out`.
fn write_uninit(
    resampler: &mut Resampler,
    out: &mut [std::mem::MaybeUninit<u8>],
    frames: usize,
    channels: usize,
    sample: Sample,
) {
    write_uninit_with(out, channels, sample, |put| resampler.fill(frames, put));
}

/// Encodes stereo `f32` samples produced by `emit` into an uninitialized raw WASAPI byte buffer.
fn write_uninit_with(
    out: &mut [std::mem::MaybeUninit<u8>],
    channels: usize,
    sample: Sample,
    emit: impl FnOnce(&mut dyn FnMut([f32; 2])),
) {
    let bytes = usize::from(sample.bytes());
    let frame_bytes = channels.max(1) * bytes;
    let mut it = out.chunks_exact_mut(frame_bytes);
    let mut encode = |s: [f32; 2]| {
        if let Some(frame) = it.next() {
            for (c, slot) in frame.chunks_exact_mut(bytes).enumerate() {
                let v = match (channels, c) {
                    (1, _) => 0.5 * (s[0] + s[1]),
                    (_, 0) => s[0],
                    (_, 1) => s[1],
                    _ => 0.0,
                };
                match sample {
                    Sample::F32 => {
                        for (dst, b) in slot.iter_mut().zip(v.to_ne_bytes()) {
                            dst.write(b);
                        }
                    }
                    Sample::I16 => {
                        for (dst, b) in slot.iter_mut().zip(i16::from_sample(v).to_ne_bytes()) {
                            dst.write(b);
                        }
                    }
                    Sample::I32 { bits } => {
                        let mut sample_i32 = i32::from_sample(v);
                        let pad = 32u32.saturating_sub(u32::from(bits));
                        if pad > 0 && pad < 32 {
                            sample_i32 &= !((1i32 << pad) - 1);
                        }
                        for (dst, b) in slot.iter_mut().zip(sample_i32.to_ne_bytes()) {
                            dst.write(b);
                        }
                    }
                }
            }
        }
    };
    emit(&mut encode);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn periods_convert() {
        assert_eq!(hns_to_frames(100_000, 48_000), 480);
        assert_eq!(hns_to_frames(26_667, 48_000), 128);
        assert_eq!(frames_to_hns(480, 48_000), 100_000);
        assert_eq!(frames_to_hns(144, 48_000), 30_000);
    }

    #[test]
    fn formats_describe_themselves() {
        let f = Format::new(48_000, 2, Sample::I32 { bits: 24 });
        let base = f.wave.Format;
        assert_eq!({ base.nBlockAlign }, 8);
        assert_eq!({ base.nAvgBytesPerSec }, 384_000);
        assert_eq!({ base.cbSize }, 22);
        let samples = f.wave.Samples;
        assert_eq!(unsafe { samples.wValidBitsPerSample }, 24);

        let plain = Format::plain(48_000, 2, Sample::I16);
        let pbase = plain.wave.Format;
        assert_eq!({ pbase.wFormatTag }, WAVE_FORMAT_PCM as u16);
        assert_eq!({ pbase.nBlockAlign }, 4);
        assert_eq!({ pbase.cbSize }, 0);
        assert!(Format::from_raw(pbase, None).is_ok());
    }

    #[test]
    fn from_raw_rejects_bad_extensible_and_zero_geometry() {
        let valid = Format::new(48_000, 2, Sample::F32).wave;
        assert!(Format::from_raw(valid.Format, Some(valid)).is_ok());

        // Truncated WAVEFORMATEXTENSIBLE (cbSize < 22).
        let mut short = valid;
        short.Format.cbSize = 10;
        assert!(Format::from_raw(short.Format, Some(short)).is_err());

        // Unknown SubFormat (neither PCM nor IEEE_FLOAT).
        let mut unknown = valid;
        unknown.SubFormat =
            windows::core::GUID::from_u128(0x1122_3344_5566_7788_99aa_bbcc_ddee_ff00);
        assert!(Format::from_raw(unknown.Format, Some(unknown)).is_err());

        // Zero sample rate or zero channels.
        let mut zero_rate = valid;
        zero_rate.Format.nSamplesPerSec = 0;
        assert!(Format::from_raw(zero_rate.Format, Some(zero_rate)).is_err());

        let mut zero_ch = valid;
        zero_ch.Format.nChannels = 0;
        assert!(Format::from_raw(zero_ch.Format, Some(zero_ch)).is_err());

        // Mismatched nBlockAlign.
        let mut bad_align = valid;
        bad_align.Format.nBlockAlign = 4;
        assert!(Format::from_raw(bad_align.Format, Some(bad_align)).is_err());
    }

    #[test]
    fn write_uninit_handles_unaligned_and_24_in_32_buffers() {
        let ring = Arc::new(Ring::new());
        let src = vec![[16_384i16, -16_384i16]; 1200];
        ring.push(&src, false);
        let mut r = Resampler::new(ring.clone(), super::super::RATE);
        let mut raw = [std::mem::MaybeUninit::<u8>::uninit(); 1 + 4 * 2 * 4];
        write_uninit(&mut r, &mut raw[1..], 4, 2, Sample::F32);
        let init: [u8; 8] = std::array::from_fn(|i| unsafe { raw[1 + i].assume_init() });
        let l = f32::from_ne_bytes(init[0..4].try_into().unwrap());
        let r_ch = f32::from_ne_bytes(init[4..8].try_into().unwrap());
        assert!((l - 0.5).abs() < 1e-4, "left={l}");
        assert!((r_ch + 0.5).abs() < 1e-4, "right={r_ch}");

        let mut raw24 = [std::mem::MaybeUninit::<u8>::uninit(); 4 * 2 * 4];
        write_uninit(&mut r, &mut raw24, 4, 2, Sample::I32 { bits: 24 });
        for chunk in raw24.as_chunks::<4>().0 {
            let b: [u8; 4] = std::array::from_fn(|i| unsafe { chunk[i].assume_init() });
            let v = i32::from_ne_bytes(b);
            assert_eq!(v & 0xFF, 0, "24-in-32 low padding byte must be zeroed");
        }
    }

    #[test]
    fn push_wake_signals_wait_for_multiple_objects_only_when_armed() {
        let ring = Arc::new(Ring::new());
        let push_handle = ring.push_wake.handle().expect("Win32 push event");
        // SAFETY: creating a local auto-reset event for `WaitForMultipleObjects` testing.
        let wasapi_ev = EventHandle(unsafe { CreateEventW(None, false, false, None).unwrap() });
        let handles = [wasapi_ev.0, push_handle];
        const WAIT_PUSH: WAIT_EVENT = WAIT_EVENT(WAIT_OBJECT_0.0 + 1);

        // Pushing while unarmed must NOT signal the Win32 event.
        ring.push(&[[100, -100]; 64], false);
        assert_eq!(
            unsafe { WaitForMultipleObjects(&handles, false, 0) },
            WAIT_TIMEOUT,
            "unarmed push must not signal push_event"
        );

        // Arming and pushing from another thread wakes `WaitForMultipleObjects` on `push_event`.
        ring.push_wake.arm();
        let producer_ring = Arc::clone(&ring);
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(5));
            producer_ring.push(&[[200, -200]; 64], false);
        });
        let w = unsafe { WaitForMultipleObjects(&handles, false, 2000) };
        ring.push_wake.disarm();
        t.join().unwrap();
        assert_eq!(
            w, WAIT_PUSH,
            "push must wake WaitForMultipleObjects on push_event"
        );

        // `discard_queued` and `ask_restart` also wake an armed consumer immediately.
        ring.push_wake.arm();
        ring.discard_queued();
        assert_eq!(
            unsafe { WaitForMultipleObjects(&handles, false, 100) },
            WAIT_PUSH,
            "discard_queued must wake push_event"
        );
        ring.push_wake.disarm();

        ring.push_wake.arm();
        ring.ask_restart();
        assert_eq!(
            unsafe { WaitForMultipleObjects(&handles, false, 100) },
            WAIT_PUSH,
            "ask_restart must wake push_event"
        );
        ring.push_wake.disarm();

        // When both `wasapi_event` and `push_event` are signaled, index 0 (`wasapi_event`) wins.
        ring.push_wake.arm();
        ring.push(&[[300, -300]; 32], false);
        unsafe {
            let _ = SetEvent(wasapi_ev.0);
        }
        assert_eq!(
            unsafe { WaitForMultipleObjects(&handles, false, 100) },
            WAIT_OBJECT_0,
            "wasapi_event must take priority over push_event when both are signaled"
        );
        ring.push_wake.disarm();
    }
}
