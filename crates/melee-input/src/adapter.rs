//! The Wii U GameCube controller adapter (WUP-028, and adapters that copy it, such as
//! Mayflash's in Wii U mode), read raw over USB as Dolphin's GCAdapter reads it, not through
//! SDL, which rescales the axes. On Windows it needs the WinUSB driver (Zadig installs it),
//! which HIDUSBF can overclock to 1000 Hz; on Linux, a udev rule giving the user its device
//! (`crates/melee-player/linux/51-melee-hd-gcadapter.rules`), and the kernel's HID driver is
//! detached from it as it's opened. On macOS the system's HID driver holds it and nothing short
//! of root can detach that, so it's read through the HID driver ([`hid`]), the same reports,
//! unless a driver such as GCAdapterDriver has taken it for raw reading. A thread keeps the
//! latest report and sends rumble; either way each report goes the same way from there
//! (`Shared::take`, PhobGCC's processing on the ports it's on for, then `decode`), so the
//! adapter's port `n` is `DeviceId::Adapter(n)` whichever path read it. [`Adapter::ports`] turns the report into what `PADRead` would return, with the origin
//! calibration the console's SI and PAD library do. Ported from ssbm-rs's player.

use std::collections::VecDeque;
use std::convert::Infallible;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use melee_sim::input::pad::{ERR_NONE, PadStatus};
use nusb::MaybeFuture;
use nusb::descriptors::{ConfigurationDescriptor, TransferType};
use nusb::transfer::{Buffer, Direction, In, Interrupt, Out};

#[cfg(target_os = "macos")]
mod hid;

/// Recognized GameCube controller adapters by USB `(vendor_id, product_id)`:
/// Nintendo WUP-028 (and clones such as Mayflash in Wii U mode), and the Input Integrity
/// Lossless Adapter in its lag-test mode (Slippi latency tester, same WUP-028 `0x13`/`0x21`
/// report protocol).
const ADAPTERS: [(u16, u16); 2] = [(0x057e, 0x0337), (0x2e8a, 0x102b)];
/// A report: this byte, then nine per port.
const REPORT: u8 = 0x21;
const REPORT_LEN: usize = 37;
/// Room for any report the adapter sends.
const MAX_REPORT: usize = 64;
/// Starts the reports.
const START: u8 = 0x13;
/// Sets the four motors.
const RUMBLE: u8 = 0x11;

/// What the system needs before the adapter can be read, for the message when it can't.
const NEEDS: &str = if cfg!(windows) {
    "on Windows it needs the WinUSB driver (Zadig)"
} else if cfg!(target_os = "linux") {
    "on Linux it needs a udev rule that lets you open it (README.md's Controllers)"
} else if cfg!(target_os = "macos") {
    "on macOS it's read through the system's HID driver, or directly where a driver such as      GCAdapterDriver has taken it"
} else {
    "it may need a driver or permission to open it"
};

// PADStatus buttons.
const R_BUTTON: u16 = 0x0020;
const L_BUTTON: u16 = 0x0040;
const X: u16 = 0x0400;
const Y: u16 = 0x0800;
const START_BUTTON: u16 = 0x1000;

/// State shared between [`Adapter`] and its background reader thread.
struct Inner {
    shared: Mutex<Shared>,
    stop: AtomicBool,
    wake_lock: Mutex<bool>,
    wake: Condvar,
}

impl Inner {
    fn new() -> Inner {
        Inner {
            shared: Mutex::default(),
            stop: AtomicBool::new(false),
            wake_lock: Mutex::new(false),
            wake: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The adapter, while the thread reading it runs. Dropping it stops and joins the reader thread.
pub struct Adapter {
    inner: Arc<Inner>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

#[derive(Default)]
struct Shared {
    /// The latest report, while the adapter is open, and when it came.
    report: Option<([u8; REPORT_LEN], Instant)>,
    /// Whether the current adapter connection delivered at least one valid report (retained across
    /// early stall cleanup so `run` logs a disconnect rather than a driver/open failure).
    was_open: bool,
    ports: [Port; 4],
    /// Last established origin seen on each port, preserved across brief mid-match cable or
    /// port glitches so reconnecting while holding a stick or trigger does not lock it as neutral.
    rest_origin: [Option<[u8; 6]>; 4],
    /// Timestamp of the last connected report on each port, distinguishing brief `< 1 s`
    /// mid-match dropouts from physical controller swaps.
    last_seen: [Option<Instant>; 4],
    /// The motors the game wants on, and those the adapter was last confirmed told (`None` until
    /// an initial rumble write succeeds on the current connection).
    rumble: [bool; 4],
    sent: Option<[bool; 4]>,
    /// Reports read, for the polling rate.
    reports: u64,
    /// When the last second's reports came, oldest first, for [`Adapter::rate`].
    arrivals: VecDeque<Instant>,
    /// PhobGCC's processing, for the ports it's on for.
    phob: [Option<Phob>; 4],
    /// Pass-through diagnostic ring per port, recorded while software PhobGCC processing is off.
    diag: [RawDiag; 4],
    /// Per-port monotonic generation bumped whenever the active diagnostic ring switches or
    /// resets (Phob toggle, connect, disconnect), so `diag_samples_into` cannot collide on
    /// matching sequence numbers across rings.
    diag_gen: [u64; 4],
}

/// Pass-through diagnostic samples recorded on the adapter thread when software PhobGCC
/// processing is off, so live stick, snapback, and trigger views work for any controller.
#[derive(Default)]
struct RawDiag {
    diag: melee_phob::diag::Diag,
    last: Option<Instant>,
}

impl RawDiag {
    fn reset(&mut self) {
        self.diag.clear();
        self.last = None;
    }

    fn record(&mut self, pad: PadStatus, now: Instant) {
        let step_ms = match self.last {
            Some(prev) => (now.saturating_duration_since(prev).as_secs_f64() * 1000.0)
                .clamp(0.1, 1000.0) as f32,
            None => 8.0,
        };
        self.last = Some(now);
        self.diag.push(melee_phob::diag::Sample::passthrough(
            step_ms,
            [i32::from(pad.stick_x), i32::from(pad.stick_y)],
            [i32::from(pad.substick_x), i32::from(pad.substick_y)],
            [pad.trigger_left, pad.trigger_right],
            pad.button & L_BUTTON != 0,
            pad.button & R_BUTTON != 0,
        ));
    }
}

/// A port's PhobGCC processing: it runs on this thread for every report, so its filters see
/// every sample the adapter gives, and [`Adapter::ports`] hands its latest output to `status`.
struct Phob {
    processor: melee_phob::Processor,
    /// When the port's last report came, and the time between its reports, averaged, in
    /// milliseconds.
    last: Option<Instant>,
    interval: Option<f64>,
    /// The latest output, while a controller is plugged in.
    out: Option<melee_phob::Output>,
    /// Whether `[A, C]` sticks were uncalibrated passthrough on `out` (outside active calibration),
    /// so `read_with_time` keeps the ordinary adapter's origin-corrected axes bit-for-bit.
    passthrough: [bool; 2],
}

impl Phob {
    fn new(profile: melee_phob::Profile) -> Phob {
        Phob {
            processor: melee_phob::Processor::new(profile),
            last: None,
            interval: None,
            out: None,
            passthrough: [false, false],
        }
    }

    fn reset(&mut self) {
        if self.out.is_some() || self.last.is_some() || self.processor.calibration().is_some() {
            self.processor.reset_connection();
            self.last = None;
            self.interval = None;
            self.out = None;
            self.passthrough = [false, false];
        }
    }

    /// Returns `(filter_step_ms, raw_elapsed_ms)`: the rounded average USB interval for the Phob
    /// digital filter clock (so a late or bunched report doesn't jolt it), plus the actual elapsed
    /// milliseconds since the previous report for wall-clock holds like calibration cancel.
    fn step(&mut self, now: Instant) -> (f32, f32) {
        let elapsed_ms = if let Some(last) = self.last {
            let ms = now.saturating_duration_since(last).as_secs_f64() * 1000.0;
            let avg_ms = ms.clamp(0.5, 16.0);
            self.interval = Some(match self.interval {
                Some(avg) => avg + (avg_ms - avg) / 32.0,
                None => avg_ms,
            });
            ms.clamp(0.0, 1000.0) as f32
        } else {
            0.0
        };
        self.last = Some(now);
        let filter_step = self.interval.unwrap_or(8.0).round().clamp(1.0, 16.0) as f32;
        (filter_step, elapsed_ms)
    }
}

/// Maximum gap treated as a brief mid-match port or adapter dropout rather than a physical
/// controller swap (large enough to cover a 500 ms USB stall plus 1 s reopen cycle).
const GLITCH_WINDOW: Duration = Duration::from_secs(3);

/// Whether a controller report looks like genuine neutral rest (sticks within ±20 of center —
/// below Melee's 23-unit deadzone — triggers ≤ 60, neither digital L nor R held) rather than a
/// mid-match tilt, dash, or light-shield.
fn is_plausible_rest(button: u16, raw: [u8; 6]) -> bool {
    button & (L_BUTTON | R_BUTTON) == 0
        && raw[..4].iter().all(|&v| v.abs_diff(128) <= 20)
        && raw[4] <= 60
        && raw[5] <= 60
}

/// Chooses the origin when a port connects or reconnects at `now`:
/// - On cold connect or after being unplugged for `>= GLITCH_WINDOW` (real swap/replug), always
///   takes `raw` and records it in `rest_origin`.
/// - On a brief `< GLITCH_WINDOW` dropout, takes `raw` if it is genuinely at neutral rest
///   (handling fast neutral swaps), otherwise preserves the established `rest_origin` so a held
///   stick or trigger is never locked as neutral.
fn choose_origin(
    button: u16,
    raw: [u8; 6],
    now: Instant,
    last_seen: Option<Instant>,
    rest_origin: &mut Option<[u8; 6]>,
) -> [u8; 6] {
    let brief_glitch = last_seen.is_some_and(|t| now.saturating_duration_since(t) < GLITCH_WINDOW);
    if !brief_glitch || is_plausible_rest(button, raw) {
        *rest_origin = Some(raw);
        raw
    } else {
        rest_origin.unwrap_or(raw)
    }
}

/// Raises the adapter reader thread's priority on Windows so 1000 Hz USB IN completions are not
/// delayed behind frame rendering or OS background tasks.
#[cfg(windows)]
fn raise_reader_priority() {
    const THREAD_PRIORITY_HIGHEST: i32 = 2;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThread() -> *mut core::ffi::c_void;
        fn SetThreadPriority(h_thread: *mut core::ffi::c_void, n_priority: i32) -> i32;
    }
    // SAFETY: `GetCurrentThread` returns the calling thread's pseudo-handle and
    // `SetThreadPriority` is safe to call on it; failure is non-fatal.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
}

#[cfg(not(windows))]
fn raise_reader_priority() {}

/// A port's nine bytes of a report: the controller's kind (0 none, 1 wired, 2 wireless), its
/// buttons, and its sticks and triggers; `None` with no controller.
fn decode(d: &[u8]) -> Option<(u8, u16, [u8; 6])> {
    let kind = d[0] >> 4;
    let raw = [d[3], d[4], d[5], d[6], d[7], d[8]];
    // 1 wired, 2 wireless. A WaveBird that isn't on yet reports its sticks at 0.
    (kind != 0 && raw[..4] != [0; 4]).then(|| (kind, buttons(d[1], d[2]), raw))
}

impl Shared {
    /// Takes a report: kept for [`Adapter::ports`], counted, and run through PhobGCC's
    /// processing on the ports it's on for.
    fn take(&mut self, data: [u8; REPORT_LEN], now: Instant) {
        self.report = Some((data, now));
        self.reports += 1;
        self.arrivals.push_back(now);
        while let Some(&t) = self.arrivals.front()
            && now.saturating_duration_since(t) > RATE_SPAN
        {
            self.arrivals.pop_front();
        }
        for i in 0..4 {
            let Some((kind, button, raw)) = decode(&data[1 + 9 * i..][..9]) else {
                if self.ports[i].connected {
                    self.diag_gen[i] = self.diag_gen[i].wrapping_add(1);
                }
                self.ports[i].connected = false;
                self.ports[i].combo = None;
                self.diag[i].reset();
                if let Some(phob) = &mut self.phob[i] {
                    phob.reset();
                }
                continue;
            };
            let port = &mut self.ports[i];
            if !port.connected {
                let origin = choose_origin(
                    button,
                    raw,
                    now,
                    self.last_seen[i],
                    &mut self.rest_origin[i],
                );
                *port = Port {
                    connected: true,
                    wireless: kind == 2,
                    origin,
                    combo: None,
                };
                self.diag_gen[i] = self.diag_gen[i].wrapping_add(1);
                self.diag[i].reset();
                if let Some(phob) = &mut self.phob[i] {
                    phob.reset();
                }
            }
            self.last_seen[i] = Some(now);
            // X, Y and Start held alone for three seconds take the origin again, as on the
            // console. Commit the origin change right before processing so raw axes and PhobGCC
            // outputs share one coherent origin on the same report, and always save it to
            // `rest_origin` so explicit recalibration persists across subsequent brief dropouts.
            if button == X | Y | START_BUTTON {
                match port.combo {
                    None => port.combo = Some(now),
                    Some(t) if now.saturating_duration_since(t) >= Duration::from_secs(3) => {
                        port.origin = raw;
                        self.rest_origin[i] = Some(raw);
                        port.combo = None;
                    }
                    Some(_) => {}
                }
            } else {
                port.combo = None;
            }
            let origin = port.origin;
            if let Some(phob) = &mut self.phob[i] {
                let input = melee_phob::Input {
                    buttons: button,
                    sticks: [raw[0], raw[1], raw[2], raw[3]],
                    sliders: [
                        raw[4].saturating_sub(origin[4]),
                        raw[5].saturating_sub(origin[5]),
                    ],
                    origin: [origin[0], origin[1], origin[2], origin[3]],
                };
                let was_cal = phob.processor.calibration().is_some();
                let (step, elapsed_ms) = phob.step(now);
                phob.out = Some(phob.processor.process_with_dt(&input, step, elapsed_ms));
                phob.passthrough = if was_cal {
                    [false, false]
                } else {
                    [
                        !phob.processor.stick_calibrated(melee_phob::WhichStick::A),
                        !phob.processor.stick_calibrated(melee_phob::WhichStick::C),
                    ]
                };
            } else {
                self.diag[i].record(status(button, raw, origin), now);
            }
        }
    }

    /// Reports a second at `now`, from the reports of the second before it: those between the
    /// first and the last of them over the time between, so the number holds still while the
    /// reports' times jitter. None while the adapter is closed, or until its reports of the
    /// last second span half of it (just opened, or stopped reporting).
    fn rate(&self, now: Instant) -> Option<f64> {
        self.report?;
        let mut recent = (self.arrivals.iter())
            .filter(|t| now.saturating_duration_since(**t) <= RATE_SPAN && **t <= now);
        let first = *recent.next()?;
        let (between, last) = recent.fold((0u32, first), |(n, _), t| (n + 1, *t));
        let span = last.saturating_duration_since(first);
        (span >= RATE_SPAN / 2).then(|| f64::from(between) / span.as_secs_f64())
    }
}

/// How far back [`Adapter::rate`] looks.
const RATE_SPAN: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Default)]
struct Port {
    connected: bool,
    wireless: bool,
    /// Stick x and y, C-stick x and y, L and R, as the controller reported them when plugged in.
    origin: [u8; 6],
    /// Since when X, Y and Start alone have been held.
    combo: Option<Instant>,
}

impl Inner {
    fn run(&self) {
        raise_reader_priority();
        let mut said = String::new();
        while !self.stop.load(Ordering::Acquire) {
            let candidates: Vec<_> = nusb::list_devices()
                .wait()
                .ok()
                .into_iter()
                .flatten()
                .filter(|d| is_adapter(d.vendor_id(), d.product_id()))
                .collect();
            let mut last_open_err: Option<String> = None;
            let mut opened_any = false;
            for info in &candidates {
                if self.stop.load(Ordering::Acquire) {
                    return;
                }
                let Err(e) = self.read(info);
                let was_open = {
                    let mut s = self.lock();
                    s.sent = None;
                    s.arrivals.clear();
                    s.ports = Default::default();
                    for d in &mut s.diag {
                        d.reset();
                    }
                    for p in s.phob.iter_mut().flatten() {
                        p.reset();
                    }
                    let had_report = s.report.take().is_some();
                    std::mem::take(&mut s.was_open) || had_report
                };
                if self.stop.load(Ordering::Acquire) {
                    return;
                }
                if was_open {
                    eprintln!("input: GameCube adapter disconnected ({e})");
                    said.clear();
                    opened_any = true;
                    break;
                }
                last_open_err = Some(e);
            }
            if !opened_any && let Some(e) = last_open_err {
                let msg = format!(
                    "input: found a GameCube adapter but can't read it ({e}); {NEEDS}, and \
                     no other program (Dolphin) can have it open"
                );
                if msg != said {
                    eprintln!("{msg}");
                    said = msg;
                }
            }
            let guard = self.wake_lock.lock().unwrap_or_else(|e| e.into_inner());
            let _ = self
                .wake
                .wait_timeout_while(guard, Duration::from_secs(1), |stopped| !*stopped);
        }
    }

    /// Reads reports until the adapter goes away or the player closes: raw over USB, or on
    /// macOS, where the system's HID driver holds the adapter and only a driver of its own
    /// (GCAdapterDriver) frees it for that, through the HID driver.
    fn read(&self, info: &nusb::DeviceInfo) -> Result<Infallible, String> {
        let link: Box<dyn Link> = match Usb::open(info) {
            Ok(usb) => Box::new(usb),
            #[cfg(target_os = "macos")]
            Err(usb) => Box::new(
                hid::Hid::open(info.vendor_id(), info.product_id())
                    .map_err(|e| format!("{usb}; through macOS's HID driver: {e}"))?,
            ),
            #[cfg(not(target_os = "macos"))]
            Err(e) => return Err(e),
        };
        self.read_link(link)
    }

    /// Reads reports and updates rumble over an opened [`Link`] until the adapter disconnects,
    /// stalls, or `self.stop` is set.
    fn read_link(&self, mut link: Box<dyn Link>) -> Result<Infallible, String> {
        const RUMBLE_BACKOFF_MIN: Duration = Duration::from_millis(50);
        const RUMBLE_BACKOFF_MAX: Duration = Duration::from_secs(1);
        const RUMBLE_RECOVERY_PROBE: Duration = Duration::from_secs(15);
        const MAX_RUMBLE_FAILURES: u32 = 4;

        // Explicitly silence motors on (re)open so a motor left running across reconnect/crash
        // doesn't stay stuck on; use non-blocking submission where supported so an unpowered or
        // stalled OUT rail never blocks controller IN polling.
        self.lock().sent = None;
        let mut rumble_backoff = Duration::ZERO;
        let mut rumble_retry_at: Option<Instant> = None;
        let mut rumble_failures: u32 = 0;
        let mut rumble_disabled = false;
        // Assume motors may be on at open (e.g. left running by a prior crash) or after any
        // non-off submission until an all-off command is acknowledged.
        let mut motor_possibly_on = true;
        let mut rumble_pending = Some([false; 4]);
        let handle_send_outcome = |res: Result<(), SendError>,
                                   link: &mut dyn Link,
                                   pending: &mut Option<[bool; 4]>,
                                   backoff: &mut Duration,
                                   retry_at: &mut Option<Instant>,
                                   failures: &mut u32,
                                   disabled: &mut bool,
                                   possibly_on: &mut bool|
         -> Result<(), String> {
            let sent_target = pending.take();
            match res {
                Ok(()) => {
                    if let Some(m) = sent_target {
                        self.lock().sent = Some(m);
                        *possibly_on = m.iter().any(|&on| on);
                    }
                    *backoff = Duration::ZERO;
                    *retry_at = None;
                    *failures = 0;
                    *disabled = false;
                    Ok(())
                }
                Err(SendError::Disconnected(e)) => Err(e),
                Err(SendError::Recoverable(_)) => {
                    *failures = failures.saturating_add(1);
                    if *failures >= MAX_RUMBLE_FAILURES {
                        // Repeated OUT failures (e.g. grey USB plug unplugged): throttle rumble to
                        // an infrequent non-blocking recovery probe so controller IN polling stays
                        // unaffected while rumble automatically recovers if the OUT rail returns.
                        // Only run the bounded close-silence on the first transition into disabled
                        // while a motor may still be running so periodic probes never stall IN.
                        let first_disable = !*disabled;
                        *disabled = true;
                        *retry_at = Some(Instant::now() + RUMBLE_RECOVERY_PROBE);
                        if first_disable && *possibly_on {
                            link.cancel_send();
                            if link.send_close_silence(&[RUMBLE, 0, 0, 0, 0]).is_ok() {
                                self.lock().sent = Some([false; 4]);
                                *possibly_on = false;
                            }
                        }
                    } else {
                        *backoff = if backoff.is_zero() {
                            RUMBLE_BACKOFF_MIN
                        } else {
                            (*backoff * 2).min(RUMBLE_BACKOFF_MAX)
                        };
                        *retry_at = Some(Instant::now() + *backoff);
                    }
                    Ok(())
                }
            }
        };

        if let Some(res) = link.send_async(&[RUMBLE, 0, 0, 0, 0]) {
            handle_send_outcome(
                res,
                link.as_mut(),
                &mut rumble_pending,
                &mut rumble_backoff,
                &mut rumble_retry_at,
                &mut rumble_failures,
                &mut rumble_disabled,
                &mut motor_possibly_on,
            )?;
        }
        let mut first = true;
        let mut data = [0; MAX_REPORT];
        let mut last_valid = Instant::now();
        loop {
            if self.stop.load(Ordering::Acquire) {
                link.cancel_send();
                if !rumble_disabled || motor_possibly_on {
                    let _ = link.send_close_silence(&[RUMBLE, 0, 0, 0, 0]);
                }
                return Err("closed".into());
            }
            if let Some(res) = link.poll_send() {
                handle_send_outcome(
                    res,
                    link.as_mut(),
                    &mut rumble_pending,
                    &mut rumble_backoff,
                    &mut rumble_retry_at,
                    &mut rumble_failures,
                    &mut rumble_disabled,
                    &mut motor_possibly_on,
                )?;
            }
            let stall_limit = if first {
                Duration::from_millis(1500)
            } else {
                Duration::from_millis(500)
            };
            let packet = match link.next(&mut data) {
                Ok(p) => p,
                Err(e) => {
                    link.cancel_send();
                    if motor_possibly_on {
                        let _ = link.send_close_silence(&[RUMBLE, 0, 0, 0, 0]);
                    }
                    return Err(e);
                }
            };
            let valid_report =
                packet.is_some_and(|(len, _)| len == REPORT_LEN && data[0] == REPORT);
            if valid_report {
                last_valid = Instant::now();
            } else if last_valid.elapsed() >= stall_limit {
                // No valid GameCube controller report within the watchdog window (either silent
                // after START, or only short/unrelated USB packets): clear cached inputs so held
                // sticks/buttons release, stop rumble, and reopen the link.
                let mut s = self.lock();
                s.report = None;
                s.ports = Default::default();
                s.sent = None;
                drop(s);
                link.cancel_send();
                let _ = link.send_close_silence(&[RUMBLE, 0, 0, 0, 0]);
                return Err(if first {
                    "adapter stalled (no valid report after start)".into()
                } else {
                    "adapter stalled (no valid reports for 500 ms)".into()
                });
            }
            let Some((len, at)) = packet else {
                continue;
            };
            let data = &data[..len];
            let rumble = {
                let mut s = self.lock();
                if valid_report {
                    s.take(data.try_into().unwrap(), at);
                    s.was_open = true;
                    if first {
                        eprintln!("input: GameCube adapter connected");
                        first = false;
                    }
                }
                // WaveBirds have no motor.
                let mut want = s.rumble;
                for (w, p) in want.iter_mut().zip(&s.ports) {
                    *w &= p.connected && !p.wireless;
                }
                (s.sent != Some(want)).then_some(want)
            };
            if (!rumble_disabled || rumble_retry_at.is_some_and(|t| Instant::now() >= t))
                && !link.send_in_flight()
                && let Some(m) = rumble
                && rumble_retry_at.is_none_or(|t| Instant::now() >= t)
            {
                // While disabled, probe non-blockingly with an all-off command so a failed probe
                // never sets `motor_possibly_on` or stalls controller IN polling; once the probe
                // succeeds, `rumble_disabled` clears and the real rumble target sends immediately.
                let send_m = if rumble_disabled { [false; 4] } else { m };
                if send_m.iter().any(|&on| on) {
                    motor_possibly_on = true;
                    // Clear the confirmed motor state before submitting a non-off transfer so a
                    // timed-out ON cannot leave `sent == Some([false; 4])` suppressing a later OFF.
                    self.lock().sent = None;
                }
                rumble_pending = Some(send_m);
                if let Some(res) = link.send_async(&[
                    RUMBLE,
                    send_m[0] as u8,
                    send_m[1] as u8,
                    send_m[2] as u8,
                    send_m[3] as u8,
                ]) {
                    handle_send_outcome(
                        res,
                        link.as_mut(),
                        &mut rumble_pending,
                        &mut rumble_backoff,
                        &mut rumble_retry_at,
                        &mut rumble_failures,
                        &mut rumble_disabled,
                        &mut motor_possibly_on,
                    )?;
                }
            }
        }
    }
}

impl Adapter {
    /// An adapter handle with no background USB thread (for offline tests that exercise
    /// [`Adapter::set_phob`] / [`Adapter::phob`] without touching host USB hardware).
    pub fn disconnected() -> Arc<Adapter> {
        Arc::new(Adapter {
            inner: Arc::new(Inner::new()),
            thread: Mutex::new(None),
        })
    }

    /// Starts reading the adapter, now and whenever it's plugged in later. The thread holds
    /// the adapter's interface only while it reads it; [`Adapter::close`] (or dropping the
    /// adapter) lets it go and joins the thread.
    pub fn start() -> Arc<Adapter> {
        let inner = Arc::new(Inner::new());
        let bg = inner.clone();
        let thread = std::thread::Builder::new()
            .name("gc-adapter".into())
            .spawn(move || bg.run())
            .expect("the adapter thread");
        Arc::new(Adapter {
            inner,
            thread: Mutex::new(Some(thread)),
        })
    }

    /// The four ports as `PADRead` would report them; `None` where no controller is plugged in.
    pub fn ports(&self) -> [Option<PadStatus>; 4] {
        self.ports_with_time().0
    }

    /// The four ports together with the arrival timestamp of the exact USB report they were
    /// decoded from, captured under one lock so latency attribution never mixes reports.
    pub fn ports_with_time(&self) -> ([Option<PadStatus>; 4], Option<Instant>) {
        let mut s = self.inner.lock();
        let Some((report, report_at)) = s.report else {
            s.ports = Default::default();
            return ([None; 4], None);
        };
        let mut out = [None; 4];
        let Shared {
            ports,
            rest_origin,
            last_seen,
            phob,
            ..
        } = &mut *s;
        for (i, port) in ports.iter_mut().enumerate() {
            let Some((kind, button, raw)) = decode(&report[1 + 9 * i..][..9]) else {
                port.connected = false;
                continue;
            };
            if !port.connected {
                let origin =
                    choose_origin(button, raw, report_at, last_seen[i], &mut rest_origin[i]);
                *port = Port {
                    connected: true,
                    wireless: kind == 2,
                    origin,
                    combo: None,
                };
            }
            last_seen[i] = Some(report_at);
            let base = status(button, raw, port.origin);
            out[i] = Some(base);
            // With PhobGCC's processing, its output, with the origin it reports. Uncalibrated
            // sticks outside calibration keep the ordinary adapter's origin-corrected axes.
            if let Some(p) = phob[i].as_ref()
                && let Some(o) = p.out
            {
                let [ax, ay, cx, cy] = o.sticks;
                let [l, r] = o.triggers;
                let mut s = status(
                    o.buttons,
                    [ax, ay, cx, cy, l, r],
                    melee_phob::processor::ORIGIN,
                );
                if p.passthrough[0] {
                    s.stick_x = base.stick_x;
                    s.stick_y = base.stick_y;
                }
                if p.passthrough[1] {
                    s.substick_x = base.substick_x;
                    s.substick_y = base.substick_y;
                }
                out[i] = Some(s);
            }
        }
        (out, Some(report_at))
    }

    /// Turns PhobGCC's processing on for an adapter port with `profile`, or off with `None`.
    /// On a port it's already on for, the new profile replaces the old (a calibration in
    /// progress is cancelled) and the filters keep their history.
    pub fn set_phob(&self, port: usize, profile: Option<melee_phob::Profile>) {
        let _ = self.swap_phob(port, profile, 0, (0, 0));
    }

    /// Atomically harvests any uncollected stick calibrations completed on `port`'s outgoing
    /// processor (relative to `prev_rev` / `(prev_a, prev_c)`) and replaces or disables the
    /// processor under one adapter lock so a calibration finished during `ports.txt` writes is
    /// never dropped.
    #[allow(clippy::type_complexity)]
    pub fn swap_phob(
        &self,
        port: usize,
        profile: Option<melee_phob::Profile>,
        prev_rev: u64,
        prev_sticks: (u64, u64),
    ) -> Option<(
        Option<Option<melee_phob::StickCal>>,
        Option<Option<melee_phob::StickCal>>,
    )> {
        let mut s = self.inner.lock();
        if port >= s.phob.len() {
            return None;
        }
        let harvested = s.phob[port].as_ref().and_then(|p| {
            let rev = p.processor.revision();
            if rev == prev_rev {
                return None;
            }
            let (a_rev, c_rev) = p.processor.stick_revisions();
            let new_a = (a_rev != prev_sticks.0).then_some(p.processor.profile().a);
            let new_c = (c_rev != prev_sticks.1).then_some(p.processor.profile().c);
            Some((new_a, new_c))
        });
        match (&mut s.phob[port], profile) {
            (slot, None) => {
                if slot.is_some() {
                    *slot = None;
                    s.diag_gen[port] = s.diag_gen[port].wrapping_add(1);
                    s.diag[port].reset();
                }
            }
            (Some(p), Some(profile)) => p.processor.set_profile(profile),
            (slot, Some(profile)) => {
                *slot = Some(Phob::new(profile));
                s.diag[port].reset();
                s.diag_gen[port] = s.diag_gen[port].wrapping_add(1);
            }
        }
        harvested
    }

    /// Runs `f` on an adapter port's PhobGCC processing, while it's on: for its settings, its
    /// calibration and the diagnostic views.
    pub fn phob<R>(
        &self,
        port: usize,
        f: impl FnOnce(&mut melee_phob::Processor) -> R,
    ) -> Option<R> {
        let mut s = self.inner.lock();
        s.phob.get_mut(port)?.as_mut().map(|p| f(&mut p.processor))
    }

    /// Recent diagnostic samples for adapter `port`, oldest first: processed and unfiltered
    /// samples while software PhobGCC processing is on, pass-through samples from the raw
    /// GameCube report while it is off, or empty if `port >= 4` or disconnected.
    pub fn diag_samples(&self, port: usize) -> Vec<melee_phob::diag::Sample> {
        self.diag_samples_with_seq(port).0
    }

    /// Recent diagnostic samples for adapter `port`, oldest first, together with the diagnostic
    /// buffer's monotonic sample sequence number (`Diag::seq`), read under one lock: processed
    /// and unfiltered samples while software PhobGCC processing is on, pass-through samples from
    /// the raw GameCube report while it is off, or `(Vec::new(), 0)` if `port >= 4` or
    /// disconnected.
    pub fn diag_samples_with_seq(&self, port: usize) -> (Vec<melee_phob::diag::Sample>, u64) {
        if port >= 4 {
            return (Vec::new(), 0);
        }
        let s = self.inner.lock();
        if !s.ports[port].connected {
            return (Vec::new(), 0);
        }
        let diag = match &s.phob[port] {
            Some(phob) => phob.processor.diag(),
            None => &s.diag[port].diag,
        };
        (diag.samples().copied().collect(), diag.seq())
    }

    /// Refreshes `dst` with the recent diagnostic samples for adapter `port` only when the ring's
    /// monotonic sequence number differs from `*last_seq` (or clears `dst` when disconnected).
    /// Reuses `dst`'s capacity and skips copying completely on redraws with no new reports.
    pub fn diag_samples_into(
        &self,
        port: usize,
        last_seq: &mut u64,
        dst: &mut Vec<melee_phob::diag::Sample>,
    ) {
        if port >= 4 {
            dst.clear();
            *last_seq = 0;
            return;
        }
        let s = self.inner.lock();
        if !s.ports[port].connected {
            dst.clear();
            *last_seq = 0;
            return;
        }
        let diag = match &s.phob[port] {
            Some(phob) => phob.processor.diag(),
            None => &s.diag[port].diag,
        };
        let epoch = s.diag_gen[port].wrapping_add(1);
        let seq = diag.seq();
        let token = (epoch << 40) | (seq & ((1u64 << 40) - 1));
        if token == *last_seq && !dst.is_empty() {
            return;
        }
        dst.clear();
        dst.extend(diag.samples().copied());
        *last_seq = token;
    }

    /// Whether a controller is plugged into an adapter port, by the latest report.
    pub fn plugged(&self, port: usize) -> bool {
        if port >= 4 {
            return false;
        }
        let s = self.inner.lock();
        s.report
            .is_some_and(|(r, _)| decode(&r[1 + 9 * port..][..9]).is_some())
    }

    /// Reports read so far, for measuring the polling rate.
    pub fn reports(&self) -> u64 {
        self.inner.lock().reports
    }

    /// The adapter's polling rate, in reports a second, measured over the last second (125 on a
    /// stock adapter, about 1000 overclocked); none while it's closed or until it has reported
    /// for half a second.
    pub fn rate(&self) -> Option<f64> {
        self.inner.lock().rate(Instant::now())
    }

    /// When the latest report arrived, while the adapter is open: [`Adapter::ports`] reads it.
    pub fn report_time(&self) -> Option<Instant> {
        self.inner.lock().report.map(|(_, t)| t)
    }

    /// Turns the motors on or off, for ports with a controller that has one.
    pub fn rumble(&self, on: [bool; 4]) {
        self.inner.lock().rumble = on;
    }

    /// Stops the motors and lets the adapter go, waking and joining the reader thread.
    pub fn close(&self) {
        self.rumble([false; 4]);
        self.inner.stop.store(true, Ordering::Release);
        {
            let mut stopped = self
                .inner
                .wake_lock
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *stopped = true;
            self.inner.wake.notify_all();
        }
        if let Some(t) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = t.join();
        }
    }
}

impl Drop for Adapter {
    fn drop(&mut self) {
        self.close();
    }
}

/// Whether a USB or HID device is a recognized GameCube adapter, by its vendor and product, so
/// that the gamepad layer can leave alone what this module reads (macOS's HID driver shows it to
/// gilrs).
pub fn is_adapter(vendor: u16, product: u16) -> bool {
    ADAPTERS.contains(&(vendor, product))
}

/// Discovers the adapter's `(interface_number, alt_setting, out_endpoint, in_endpoint)` from its
/// active USB configuration descriptor. Prefers interface 0's default alternate setting (and
/// WUP-028's `0x02`/`0x81` endpoints), then any other interface's default alternate setting, then
/// any non-default alternate setting exposing an Interrupt OUT + IN pair.
fn select_endpoints(cfg: ConfigurationDescriptor<'_>) -> Option<(u8, u8, u8, u8)> {
    let find_pair = |intf: nusb::descriptors::InterfaceDescriptor<'_>| -> Option<(u8, u8)> {
        let mut out_ep = None;
        let mut in_ep = None;
        for ep in intf.endpoints() {
            if ep.transfer_type() != TransferType::Interrupt {
                continue;
            }
            match ep.direction() {
                Direction::Out => {
                    if ep.address() == 0x02 || out_ep.is_none() {
                        out_ep = Some(ep.address());
                    }
                }
                Direction::In => {
                    if ep.address() == 0x81 || in_ep.is_none() {
                        in_ep = Some(ep.address());
                    }
                }
            }
        }
        Some((out_ep?, in_ep?))
    };
    for group in cfg.interfaces() {
        let first = group.first_alt_setting();
        if group.interface_number() == 0
            && let Some((out_ep, in_ep)) = find_pair(first.clone())
        {
            return Some((0, first.alternate_setting(), out_ep, in_ep));
        }
    }
    for group in cfg.interfaces() {
        let first = group.first_alt_setting();
        if group.interface_number() != 0
            && let Some((out_ep, in_ep)) = find_pair(first.clone())
        {
            return Some((
                group.interface_number(),
                first.alternate_setting(),
                out_ep,
                in_ep,
            ));
        }
    }
    for group in cfg.interfaces() {
        for alt in group.alt_settings().skip(1) {
            if let Some((out_ep, in_ep)) = find_pair(alt.clone()) {
                return Some((
                    group.interface_number(),
                    alt.alternate_setting(),
                    out_ep,
                    in_ep,
                ));
            }
        }
    }
    None
}

/// Outcome of an OUT command sent to the adapter.
enum SendError {
    /// The adapter was physically removed / disconnected.
    Disconnected(String),
    /// A transient or OUT-only failure (timeout, stall, unpowered rumble rail) while IN reports
    /// may still be healthy.
    Recoverable(String),
}

impl SendError {
    fn into_string(self) -> String {
        match self {
            SendError::Disconnected(s) | SendError::Recoverable(s) => s,
        }
    }
}

/// A way to the adapter: raw over USB ([`Usb`]), or macOS's HID driver ([`hid::Hid`]).
trait Link {
    /// Sends a command synchronously (used for `START` during open, and as fallback for HID).
    fn send(&mut self, bytes: &[u8]) -> Result<(), SendError>;

    /// Submits a steady-state rumble command without blocking IN polling where supported.
    /// Returns `None` if submitted asynchronously (check [`Link::poll_send`]), or `Some(res)` if
    /// completed synchronously.
    fn send_async(&mut self, bytes: &[u8]) -> Option<Result<(), SendError>> {
        Some(self.send(bytes))
    }

    /// Polls any in-flight asynchronous rumble command without blocking.
    fn poll_send(&mut self) -> Option<Result<(), SendError>> {
        None
    }

    /// Whether an asynchronous rumble command is currently in flight.
    fn send_in_flight(&self) -> bool {
        false
    }

    /// Cancels any in-flight asynchronous rumble command.
    fn cancel_send(&mut self) {}

    /// Best-effort short-timeout motor silence on close/stall.
    fn send_close_silence(&mut self, bytes: &[u8]) -> Result<(), SendError> {
        self.send(bytes)
    }

    /// The next report into `out`, its length and when it arrived (PhobGCC's filters step
    /// by the time between reports); none when none came within about 100 ms. An error when
    /// the adapter has gone.
    fn next(&mut self, out: &mut [u8; MAX_REPORT]) -> Result<Option<(usize, Instant)>, String>;
}

/// The adapter's interface claimed over USB with nusb, four reads kept in flight.
struct Usb {
    out: nusb::Endpoint<Interrupt, Out>,
    out_submitted_at: Option<Instant>,
    /// True after a timed-out OUT transfer was cancelled and its completion has not yet been
    /// reaped from `self.out`. While true, `send_in_flight()` stays true so no second transfer is
    /// submitted and the late cancelled completion is never attributed to a subsequent command.
    out_cancelling: bool,
    input: nusb::Endpoint<Interrupt, In>,
}

impl Usb {
    /// Claims the adapter's interface and starts its reports.
    fn open(info: &nusb::DeviceInfo) -> Result<Usb, String> {
        let device = info.open().wait().map_err(|e| e.to_string())?;
        let (intf_num, alt_setting, out_addr, in_addr) = device
            .active_configuration()
            .ok()
            .and_then(select_endpoints)
            .unwrap_or((0, 0, 0x02, 0x81));
        // On Linux the kernel's HID driver takes the adapter's interface as it's plugged in, so
        // it's let go of first, as Dolphin does; elsewhere this is a plain claim.
        let intf = device
            .detach_and_claim_interface(intf_num)
            .wait()
            .map_err(|e| e.to_string())?;
        if alt_setting != 0 {
            intf.set_alt_setting(alt_setting)
                .wait()
                .map_err(|e| e.to_string())?;
        }
        let out = intf
            .endpoint::<Interrupt, Out>(out_addr)
            .map_err(|e| e.to_string())?;
        let input = intf
            .endpoint::<Interrupt, In>(in_addr)
            .map_err(|e| e.to_string())?;
        let mut usb = Usb {
            out,
            out_submitted_at: None,
            out_cancelling: false,
            input,
        };
        usb.send(&[START]).map_err(SendError::into_string)?;
        let len = usb.input.max_packet_size();
        for _ in 0..4 {
            usb.input.submit(Buffer::new(len));
        }
        Ok(usb)
    }

    fn drain_out_pending(&mut self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while self.out.pending() > 0 {
            let rem = deadline.saturating_duration_since(Instant::now());
            if self.out.wait_next_complete(rem).is_none() {
                break;
            }
        }
    }

    fn map_out_status(status: Result<(), nusb::transfer::TransferError>) -> Result<(), SendError> {
        status.map_err(|e| match e {
            nusb::transfer::TransferError::Disconnected => SendError::Disconnected(e.to_string()),
            _ => SendError::Recoverable(e.to_string()),
        })
    }
}

impl Link for Usb {
    fn send(&mut self, bytes: &[u8]) -> Result<(), SendError> {
        let mut b = Buffer::new(bytes.len());
        b.extend_from_slice(bytes);
        Self::map_out_status(
            self.out
                .transfer_blocking(b, Duration::from_millis(100))
                .status,
        )
    }

    fn send_async(&mut self, bytes: &[u8]) -> Option<Result<(), SendError>> {
        if self.out.pending() > 0 {
            return Some(Err(SendError::Recoverable(
                "previous rumble transfer still draining".into(),
            )));
        }
        let mut b = Buffer::new(bytes.len());
        b.extend_from_slice(bytes);
        self.out.submit(b);
        self.out_submitted_at = Some(Instant::now());
        self.out_cancelling = false;
        None
    }

    fn poll_send(&mut self) -> Option<Result<(), SendError>> {
        if self.out_cancelling {
            while self.out.pending() > 0 {
                self.out.wait_next_complete(Duration::ZERO)?;
            }
            self.out_cancelling = false;
            self.out_submitted_at = None;
            return None;
        }
        let submitted_at = self.out_submitted_at?;
        if let Some(c) = self.out.wait_next_complete(Duration::ZERO) {
            self.out_submitted_at = None;
            return Some(Self::map_out_status(c.status));
        }
        if submitted_at.elapsed() >= Duration::from_millis(250) {
            self.out.cancel_all();
            self.drain_out_pending(Duration::from_millis(5));
            self.out_submitted_at = None;
            self.out_cancelling = self.out.pending() > 0;
            return Some(Err(SendError::Recoverable(
                "rumble transfer timed out".into(),
            )));
        }
        None
    }

    fn send_in_flight(&self) -> bool {
        self.out_submitted_at.is_some() || self.out_cancelling || self.out.pending() > 0
    }

    fn cancel_send(&mut self) {
        if self.out_submitted_at.take().is_some() || self.out_cancelling || self.out.pending() > 0 {
            self.out.cancel_all();
            self.drain_out_pending(Duration::from_millis(15));
            self.out_cancelling = self.out.pending() > 0;
        }
    }

    fn send_close_silence(&mut self, bytes: &[u8]) -> Result<(), SendError> {
        if self.out.pending() > 0 {
            self.out.cancel_all();
            self.drain_out_pending(Duration::from_millis(10));
        }
        if self.out.pending() > 0 {
            self.out_cancelling = true;
            return Err(SendError::Recoverable(
                "rumble endpoint busy while closing".into(),
            ));
        }
        self.out_cancelling = false;
        self.out_submitted_at = None;
        let mut b = Buffer::new(bytes.len());
        b.extend_from_slice(bytes);
        self.out.submit(b);
        if let Some(c) = self.out.wait_next_complete(Duration::from_millis(20)) {
            Self::map_out_status(c.status)
        } else {
            self.out.cancel_all();
            self.drain_out_pending(Duration::from_millis(5));
            self.out_cancelling = self.out.pending() > 0;
            Err(SendError::Recoverable(
                "close silence transfer timed out".into(),
            ))
        }
    }

    fn next(&mut self, out: &mut [u8; MAX_REPORT]) -> Result<Option<(usize, Instant)>, String> {
        let Some(c) = self.input.wait_next_complete(Duration::from_millis(100)) else {
            return Ok(None);
        };
        c.status.map_err(|e| e.to_string())?;
        let len = c.actual_len.min(MAX_REPORT);
        out[..len].copy_from_slice(&c.buffer[..len]);
        self.input.submit(c.buffer);
        Ok(Some((len, Instant::now())))
    }
}

/// A report from macOS's HID driver as the adapter sent it over USB: the HID driver passes a
/// numbered report with its number first, but should it pass one without, the number goes back
/// in front.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn as_sent(id: u32, report: &[u8], out: &mut [u8; MAX_REPORT]) -> usize {
    if report.len() == REPORT_LEN - 1 && id == u32::from(REPORT) {
        out[0] = REPORT;
        out[1..REPORT_LEN].copy_from_slice(report);
        REPORT_LEN
    } else {
        let len = report.len().min(MAX_REPORT);
        out[..len].copy_from_slice(&report[..len]);
        len
    }
}

/// The adapter's two button bytes as `PADStatus` buttons.
fn buttons(b1: u8, b2: u8) -> u16 {
    const BITS: [(u8, u8, u16); 12] = [
        (0, 0x01, 0x0100), // A
        (0, 0x02, 0x0200), // B
        (0, 0x04, X),
        (0, 0x08, Y),
        (0, 0x10, 0x0001), // left
        (0, 0x20, 0x0002), // right
        (0, 0x40, 0x0004), // down
        (0, 0x80, 0x0008), // up
        (1, 0x01, START_BUTTON),
        (1, 0x02, 0x0010), // Z
        (1, 0x04, 0x0020), // R
        (1, 0x08, 0x0040), // L
    ];
    let mut out = 0;
    for (byte, bit, b) in BITS {
        if [b1, b2][byte as usize] & bit != 0 {
            out |= b;
        }
    }
    out
}

/// What the PAD library makes of a controller's raw values (`SPEC2_MakeStatus` in analog mode
/// 3, the default), given its origin (`UpdateOrigin`).
pub(crate) fn status(button: u16, raw: [u8; 6], origin: [u8; 6]) -> PadStatus {
    let centered = |v: u8| v.wrapping_sub(128) as i8;
    let mut org = origin.map(centered);
    // The X patch, for controllers that report a bad stick x origin.
    if org[0] > 0x40 {
        org[0] = 0;
    }
    PadStatus {
        button,
        stick_x: clamp_s8(centered(raw[0]), org[0]),
        stick_y: clamp_s8(centered(raw[1]), org[1]),
        substick_x: clamp_s8(centered(raw[2]), org[2]),
        substick_y: clamp_s8(centered(raw[3]), org[3]),
        trigger_left: raw[4].max(origin[4]) - origin[4],
        trigger_right: raw[5].max(origin[5]) - origin[5],
        analog_a: 0,
        analog_b: 0,
        err: ERR_NONE,
    }
}

/// `ClampS8`: the value less the origin, kept in range.
fn clamp_s8(v: i8, org: i8) -> i8 {
    let v = if org > 0 {
        v.max(i8::MIN + org)
    } else if org < 0 {
        v.min(i8::MAX + org)
    } else {
        v
    };
    v.wrapping_sub(org)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_calibration() {
        // At rest at the origin: centered.
        let origin = [0x7f, 0x80, 0x82, 0x7e, 0x20, 0x00];
        let p = status(0, origin, origin);
        assert_eq!(
            (p.stick_x, p.stick_y, p.substick_x, p.substick_y),
            (0, 0, 0, 0)
        );
        assert_eq!((p.trigger_left, p.trigger_right), (0, 0));
        // Full left from an origin of -1: clamped to -127 rather than wrapping.
        let p = status(0, [0x00, 0xff, 0x82, 0x7e, 0x10, 0xff], origin);
        assert_eq!((p.stick_x, p.stick_y), (-127, 127));
        // Triggers below their origin read 0.
        assert_eq!((p.trigger_left, p.trigger_right), (0, 0xff));
        // The X patch: a stick x origin past 0x40 counts as 0.
        let p = status(
            0,
            [0xd0, 0x80, 0x80, 0x80, 0, 0],
            [0xd0, 0x80, 0x80, 0x80, 0, 0],
        );
        assert_eq!(p.stick_x, 0x50);
    }

    #[test]
    fn adapter_buttons() {
        assert_eq!(buttons(0x01, 0x00), 0x0100);
        assert_eq!(buttons(0x0c, 0x01), X | Y | START_BUTTON);
        assert_eq!(buttons(0x80, 0x0e), 0x0008 | 0x0010 | 0x0020 | 0x0040);
    }

    #[test]
    fn a_report_reads_as_sent() {
        let mut usb = [0; REPORT_LEN];
        usb[0] = REPORT;
        usb[1] = 0x10;
        usb[36] = 0x7f;
        let mut out = [0; MAX_REPORT];
        // With its number, as IOKit passes a numbered report.
        assert_eq!(as_sent(u32::from(REPORT), &usb, &mut out), REPORT_LEN);
        assert_eq!(out[..REPORT_LEN], usb);
        // Without it, should IOKit pass it so.
        out = [0; MAX_REPORT];
        assert_eq!(as_sent(u32::from(REPORT), &usb[1..], &mut out), REPORT_LEN);
        assert_eq!(out[..REPORT_LEN], usb);
        // Any other report as it came.
        assert_eq!(as_sent(0x22, &usb[1..], &mut out), REPORT_LEN - 1);
        assert_eq!(out[..REPORT_LEN - 1], usb[1..]);
    }

    fn adapter() -> Adapter {
        Adapter {
            inner: Arc::new(Inner::new()),
            thread: Mutex::new(None),
        }
    }

    /// A made-up report sequence: controllers plugged and unplugged, WaveBirds waking, sticks
    /// and triggers anywhere, every button.
    fn reports(n: usize) -> Vec<[u8; REPORT_LEN]> {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut kinds = [1u8, 2, 0, 1];
        (0..n)
            .map(|_| {
                let mut r = [0u8; REPORT_LEN];
                r[0] = REPORT;
                for (i, kind) in kinds.iter_mut().enumerate() {
                    if next() % 200 == 0 {
                        *kind = (next() % 3) as u8;
                    }
                    let d = &mut r[1 + 9 * i..][..9];
                    d[0] = *kind << 4;
                    for b in &mut d[1..] {
                        *b = next() as u8;
                    }
                    match next() % 50 {
                        0 => d[3..7].fill(0),
                        // Some sticks' bytes at 0 but not all: still plugged in.
                        1 => d[3..6].fill(0),
                        _ => {}
                    }
                }
                r
            })
            .collect()
    }

    /// What `ports` gives without PhobGCC's processing (the adapter's own path), kept as an
    /// independent reference for the check below.
    fn ports_before(
        report: &[u8; REPORT_LEN],
        now: Instant,
        ports: &mut [Port; 4],
        rest_origin: &mut [Option<[u8; 6]>; 4],
        last_seen: &mut [Option<Instant>; 4],
    ) -> [Option<PadStatus>; 4] {
        let mut out = [None; 4];
        for (i, port) in ports.iter_mut().enumerate() {
            let d = &report[1 + 9 * i..][..9];
            let kind = d[0] >> 4;
            let raw = [d[3], d[4], d[5], d[6], d[7], d[8]];
            if kind == 0 || raw[..4] == [0; 4] {
                port.connected = false;
                continue;
            }
            let button = buttons(d[1], d[2]);
            if !port.connected {
                let origin = choose_origin(button, raw, now, last_seen[i], &mut rest_origin[i]);
                *port = Port {
                    connected: true,
                    wireless: kind == 2,
                    origin,
                    combo: None,
                };
            }
            last_seen[i] = Some(now);
            out[i] = Some(status(button, raw, port.origin));
        }
        out
    }

    #[test]
    fn without_phob_the_ports_are_as_before() {
        let a = adapter();
        let mut before: [Port; 4] = Default::default();
        let mut rest: [Option<[u8; 6]>; 4] = Default::default();
        let mut seen: [Option<Instant>; 4] = Default::default();
        for r in reports(20_000) {
            let now = Instant::now();
            a.inner.lock().take(r, now);
            assert_eq!(
                a.ports(),
                ports_before(&r, now, &mut before, &mut rest, &mut seen)
            );
        }
        // Turned on and off again, a port is as before too.
        a.set_phob(1, Some(melee_phob::Profile::default()));
        a.set_phob(1, None);
        for r in reports(1_000) {
            let now = Instant::now();
            a.inner.lock().take(r, now);
            assert_eq!(
                a.ports(),
                ports_before(&r, now, &mut before, &mut rest, &mut seen)
            );
        }
    }

    /// A report with one wired controller in port 0.
    fn one(button: u16, raw: [u8; 6]) -> [u8; REPORT_LEN] {
        let mut r = [0u8; REPORT_LEN];
        r[0] = REPORT;
        r[1] = 0x10;
        let mut b = [0u8; 2];
        for (byte, bit, pad) in [
            (0, 0x01, 0x0100u16),
            (1, 0x04, R_BUTTON),
            (1, 0x08, L_BUTTON),
        ] {
            if button & pad != 0 {
                b[byte] |= bit;
            }
        }
        r[2] = b[0];
        r[3] = b[1];
        r[4..10].copy_from_slice(&raw);
        r
    }

    #[test]
    fn phob_runs_every_report() {
        let a = adapter();
        // The L trigger in PhobGCC's digital-only mode.
        let mut profile = melee_phob::Profile::default();
        profile.settings.l_mode = 1;
        a.set_phob(0, Some(profile));
        let origin = [128, 126, 129, 127, 30, 25];
        let t = Instant::now();
        let mut s = a.inner.lock();
        s.take(one(0, origin), t);
        drop(s);
        a.ports();
        // Uncalibrated, the sticks pass through about the controller's origin; the triggers are
        // PhobGCC's: L digital only, R's slider less its origin.
        for k in 1..=40u32 {
            a.inner.lock().take(
                one(0x0040, [200, 60, 129, 127, 130, 25]),
                t + Duration::from_millis(8 * k as u64),
            );
        }
        let p = a.ports()[0].unwrap();
        assert_eq!((p.stick_x, p.stick_y), (72, -66));
        assert_eq!((p.substick_x, p.substick_y), (0, 0));
        assert_eq!((p.trigger_left, p.trigger_right), (0, 0));
        assert_eq!(p.button, 0x0040);
        assert_eq!(a.phob(0, |p| p.diag().samples().len()), Some(41));
        // Each report's step: the 8 ms between them.
        let steps: Vec<f32> = a
            .phob(0, |p| p.diag().samples().map(|s| s.step_ms).collect())
            .unwrap();
        assert_eq!(steps[40], 8.0);
        assert_eq!(a.phob(1, |_| ()), None);
    }

    /// The polling rate over a made-up clock: a stock adapter's 8 ms between reports, jittered
    /// or not, reads 125; an overclocked one's 1 ms, 1000; only the last second counts; and
    /// there's none while the adapter is closed, just opened or not reporting.
    #[test]
    fn the_rate_over_the_last_second() {
        let ms = Duration::from_millis;
        let t0 = Instant::now();
        let mut s = Shared::default();
        assert_eq!(s.rate(t0), None, "closed");
        let report = one(0, [128; 6]);
        // Reports at the given times, then the rate as the last came.
        let mut at = t0;
        let mut feed = |s: &mut Shared, gaps: &mut dyn Iterator<Item = Duration>| {
            for gap in gaps {
                at += gap;
                s.take(report, at);
            }
            at
        };
        let now = feed(&mut s, &mut std::iter::repeat_n(ms(8), 60));
        assert_eq!(s.rate(now), None, "under half a second of reports");
        let now = feed(&mut s, &mut std::iter::repeat_n(ms(8), 200));
        assert_eq!(s.rate(now), Some(125.0));
        assert_eq!(
            s.rate(now + ms(4)).map(f64::round),
            Some(125.0),
            "between reports"
        );
        // USB's jitter: 7 and 9 ms in turn.
        let now = feed(&mut s, &mut [ms(7), ms(9)].into_iter().cycle().take(250));
        assert_eq!(s.rate(now).map(f64::round), Some(125.0));
        // Overclocked: the second before is all at 1 ms.
        let now = feed(&mut s, &mut std::iter::repeat_n(ms(1), 1500));
        assert_eq!(s.rate(now), Some(1000.0));
        assert!(s.arrivals.len() <= 1001, "only the last second is kept");
        // Half a second after the reports stopped, half a second's are left; then none.
        assert_eq!(s.rate(now + ms(400)).map(f64::round), Some(1000.0));
        assert_eq!(s.rate(now + ms(600)), None, "not reporting");
        // An odd rate isn't rounded to a USB frame: 4 ms is 250.
        let now = feed(&mut s, &mut std::iter::repeat_n(ms(4), 400));
        assert_eq!(s.rate(now), Some(250.0));
        s.report = None;
        assert_eq!(s.rate(now), None, "closed again");
    }

    #[test]
    fn disconnect_reconnect_between_ticks_retakes_origin_and_resets_phob() {
        let a = adapter();
        a.set_phob(0, Some(melee_phob::Profile::default()));
        let t = Instant::now();
        // First controller plugged in with origin (120, 120).
        a.inner.lock().take(one(0, [120, 120, 128, 128, 20, 20]), t);
        a.ports();
        // Unplugged and replugged with a different resting origin (136, 136) before the next tick.
        let mut empty = [0u8; REPORT_LEN];
        empty[0] = REPORT;
        a.inner.lock().take(empty, t + Duration::from_millis(2));
        a.inner.lock().take(
            one(0, [136, 136, 128, 128, 30, 30]),
            t + Duration::from_millis(4),
        );
        let p = a.ports()[0].unwrap();
        assert_eq!(
            (p.stick_x, p.stick_y),
            (0, 0),
            "new controller origin taken"
        );
        // Diagnostics reset on reconnect, so only the post-reconnect sample is present.
        assert_eq!(a.phob(0, |p| p.diag().samples().len()), Some(1));
        // Out-of-range port indexes do not panic.
        assert!(!a.plugged(4));
        assert!(a.phob(4, |_| ()).is_none());
        a.set_phob(4, None);
    }

    #[test]
    fn dropping_adapter_wakes_and_joins_thread_promptly() {
        let a = Adapter::start();
        let start = Instant::now();
        drop(a);
        assert!(
            start.elapsed() < Duration::from_millis(500),
            "Adapter::drop waited for the 1s sleep"
        );
    }

    #[test]
    fn diag_samples_records_passthrough_switches_to_phob_and_clears_on_disconnect() {
        let a = adapter();
        let t = Instant::now();
        // Empty when disconnected or out of range.
        assert!(a.diag_samples(0).is_empty());
        assert!(a.diag_samples(4).is_empty());

        // Pass-through mode (Phob OFF): records live raw samples directly from decoded reports.
        let origin = [128, 126, 129, 127, 30, 25];
        a.inner.lock().take(one(0, origin), t);
        a.inner.lock().take(
            one(L_BUTTON | R_BUTTON, [200, 60, 149, 107, 170, 74]),
            t + Duration::from_millis(8),
        );
        let samples = a.diag_samples(0);
        assert_eq!(samples.len(), 2);
        let s = samples[1];
        assert_eq!(s.step_ms, 8.0);
        assert_eq!(s.a, [72, -66]);
        assert_eq!(s.a_unfiltered, [72.0, -66.0]);
        assert_eq!(s.c, [20, -20]);
        assert_eq!(s.c_unfiltered, [20.0, -20.0]);
        assert_eq!(s.sliders, [140, 49]);
        assert_eq!(s.triggers, [140, 49]);
        assert!((s.l, s.r) == (true, true));
        assert!(a.phob(0, |_| ()).is_none());

        // Switching Phob ON switches diag_samples to processed + raw samples.
        let mut profile = melee_phob::Profile::default();
        profile.settings.l_mode = 1; // Digital only: analog L sent is 0 while slider stays 140.
        a.set_phob(0, Some(profile));
        assert!(a.diag_samples(0).is_empty());
        a.inner.lock().take(
            one(L_BUTTON, [200, 60, 149, 107, 170, 74]),
            t + Duration::from_millis(16),
        );
        let phob_samples = a.diag_samples(0);
        assert_eq!(phob_samples.len(), 1);
        assert_eq!(phob_samples[0].sliders, [140, 49]);
        assert_eq!(phob_samples[0].triggers, [0, 49]);
        assert!(phob_samples[0].l && !phob_samples[0].r);
        assert_eq!(
            Some(phob_samples),
            a.phob(0, |p| p.diag().samples().copied().collect())
        );

        // Switching Phob OFF resets back to clean pass-through recording.
        a.set_phob(0, None);
        assert!(a.diag_samples(0).is_empty());
        for k in 0..(melee_phob::diag::Diag::CAPACITY as u64 + 10) {
            a.inner.lock().take(
                one(0, [138, 126, 129, 127, 30, 25]),
                t + Duration::from_millis(24 + k),
            );
        }
        assert_eq!(a.diag_samples(0).len(), melee_phob::diag::Diag::CAPACITY);

        // Disconnecting clears pass-through diagnostics immediately.
        let mut empty = [0u8; REPORT_LEN];
        empty[0] = REPORT;
        a.inner.lock().take(empty, t + Duration::from_millis(2000));
        assert!(a.diag_samples(0).is_empty());
        assert_eq!(a.diag_samples_with_seq(0), (Vec::new(), 0));
    }

    #[test]
    fn diag_samples_with_seq_tracks_monotonic_count_across_ring_evictions() {
        let a = adapter();
        let t = Instant::now();
        assert_eq!(a.diag_samples_with_seq(0), (Vec::new(), 0));
        assert_eq!(a.diag_samples_with_seq(4), (Vec::new(), 0));

        // Pass-through mode: seq grows monotonically even past ring capacity.
        let total = melee_phob::diag::Diag::CAPACITY as u64 + 37;
        for k in 0..total {
            a.inner.lock().take(
                one(0, [128, 128, 128, 128, 0, 0]),
                t + Duration::from_millis(k),
            );
        }
        let (samples, seq) = a.diag_samples_with_seq(0);
        assert_eq!(samples.len(), melee_phob::diag::Diag::CAPACITY);
        assert_eq!(seq, total);

        // Switching to Phob starts a fresh Processor at seq == 0 and counts its reports.
        a.set_phob(0, Some(melee_phob::Profile::default()));
        let (samples, seq) = a.diag_samples_with_seq(0);
        assert!(samples.is_empty());
        assert_eq!(seq, 0);
        for k in 0..5u64 {
            a.inner.lock().take(
                one(0, [140, 128, 128, 128, 0, 0]),
                t + Duration::from_millis(total + 1 + k),
            );
        }
        let (samples, seq) = a.diag_samples_with_seq(0);
        assert_eq!(samples.len(), 5);
        assert_eq!(seq, 5);
    }

    #[test]
    fn diag_samples_into_does_not_collide_across_phob_ring_switch() {
        let a = adapter();
        let t = Instant::now();
        let mut token = 0u64;
        let mut buf = Vec::new();

        // One raw sample -> ring seq == 1.
        a.inner.lock().take(one(0, [128, 128, 128, 128, 0, 0]), t);
        a.diag_samples_into(0, &mut token, &mut buf);
        assert_eq!(buf.len(), 1);
        assert_eq!(buf[0].triggers, [0, 0]);

        // Toggle Phob on and push one sample -> new ring also has seq == 1, but generation bumped.
        let mut profile = melee_phob::Profile::default();
        profile.settings.l_mode = 1;
        a.set_phob(0, Some(profile));
        a.inner.lock().take(
            one(L_BUTTON, [128, 128, 128, 128, 140, 0]),
            t + Duration::from_millis(8),
        );
        a.diag_samples_into(0, &mut token, &mut buf);
        assert_eq!(buf.len(), 1);
        assert_eq!(buf[0].sliders, [140, 0]);
        assert!(buf[0].l);
    }

    #[test]
    fn recoverable_rumble_error_keeps_in_polling_alive_with_backoff() {
        use std::sync::atomic::AtomicUsize;

        struct MockLink {
            inner: Arc<Inner>,
            remaining: usize,
            sends: Arc<AtomicUsize>,
            fail_kind: fn() -> SendError,
        }

        impl Link for MockLink {
            fn send(&mut self, _bytes: &[u8]) -> Result<(), SendError> {
                self.sends.fetch_add(1, Ordering::Relaxed);
                Err((self.fail_kind)())
            }

            fn next(
                &mut self,
                out: &mut [u8; MAX_REPORT],
            ) -> Result<Option<(usize, Instant)>, String> {
                if self.remaining == 0 {
                    self.inner.stop.store(true, Ordering::Release);
                    return Ok(None);
                }
                self.remaining -= 1;
                let report = one(0x0100, [150, 128, 128, 128, 0, 0]);
                out[..REPORT_LEN].copy_from_slice(&report);
                Ok(Some((REPORT_LEN, Instant::now())))
            }
        }

        // Recoverable OUT errors (e.g. unpowered rumble rail / timeout) must NOT kill IN polling.
        let a = adapter();
        a.rumble([true, false, false, false]);
        let sends = Arc::new(AtomicUsize::new(0));
        let err = a
            .inner
            .read_link(Box::new(MockLink {
                inner: a.inner.clone(),
                remaining: 25,
                sends: sends.clone(),
                fail_kind: || SendError::Recoverable("timeout".into()),
            }))
            .unwrap_err();
        assert_eq!(err, "closed");
        assert_eq!(a.reports(), 25);
        assert!(a.plugged(0));
        // Backoff bounds retries: initial silence + at most one stop-silence on close, not 25+.
        assert!(
            sends.load(Ordering::Relaxed) <= 3,
            "expected backoff to bound retries, got {}",
            sends.load(Ordering::Relaxed)
        );

        // Fatal Disconnected OUT error tears down immediately.
        let b = adapter();
        let sends_b = Arc::new(AtomicUsize::new(0));
        let err = b
            .inner
            .read_link(Box::new(MockLink {
                inner: b.inner.clone(),
                remaining: 10,
                sends: sends_b,
                fail_kind: || SendError::Disconnected("unplugged".into()),
            }))
            .unwrap_err();
        assert_eq!(err, "unplugged");
        assert_eq!(b.reports(), 0);
    }

    #[test]
    fn rumble_disable_and_close_still_attempt_silence_when_motor_was_on() {
        use std::sync::atomic::AtomicUsize;

        struct DisableMockLink {
            inner: Arc<Inner>,
            step: usize,
            silence_attempts: Arc<AtomicUsize>,
        }

        impl Link for DisableMockLink {
            fn send(&mut self, bytes: &[u8]) -> Result<(), SendError> {
                if self.step == 0 {
                    // Initial silence succeeds.
                    return Ok(());
                }
                if bytes == [RUMBLE, 1, 0, 0, 0] && self.step <= 2 {
                    // Turning motor ON succeeds once.
                    return Ok(());
                }
                Err(SendError::Recoverable("transient timeout".into()))
            }

            fn send_close_silence(&mut self, bytes: &[u8]) -> Result<(), SendError> {
                assert_eq!(bytes, [RUMBLE, 0, 0, 0, 0]);
                self.silence_attempts.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }

            fn next(
                &mut self,
                out: &mut [u8; MAX_REPORT],
            ) -> Result<Option<(usize, Instant)>, String> {
                self.step += 1;
                if self.step == 3 {
                    // Turn motor off so repeated OUT attempts fail and trip `rumble_disabled`.
                    self.inner.lock().rumble = [false; 4];
                }
                if self.step > 12 {
                    self.inner.stop.store(true, Ordering::Release);
                    return Ok(None);
                }
                if self.step >= 4 {
                    std::thread::sleep(Duration::from_millis(60));
                }
                let report = one(0x0100, [150, 128, 128, 128, 0, 0]);
                out[..REPORT_LEN].copy_from_slice(&report);
                Ok(Some((REPORT_LEN, Instant::now())))
            }
        }

        let a = adapter();
        a.rumble([true, false, false, false]);
        let silence_attempts = Arc::new(AtomicUsize::new(0));
        let err = a
            .inner
            .read_link(Box::new(DisableMockLink {
                inner: a.inner.clone(),
                step: 0,
                silence_attempts: silence_attempts.clone(),
            }))
            .unwrap_err();
        assert_eq!(err, "closed");
        assert!(
            silence_attempts.load(Ordering::Relaxed) >= 1,
            "expected close/disable silence attempt even when rumble was disabled"
        );
    }

    #[test]
    fn uncalibrated_phob_matches_adapter_bad_x_origin_and_full_range() {
        let a = adapter();
        a.set_phob(0, Some(melee_phob::Profile::default()));
        let t0 = Instant::now();
        // Plug in with bad X origin 200 (> 128 + 0x40), then release to 128.
        a.inner.lock().take(one(0, [200, 128, 128, 128, 0, 0]), t0);
        a.inner.lock().take(
            one(0, [128, 128, 128, 128, 0, 0]),
            t0 + Duration::from_millis(8),
        );
        let pad = a.ports()[0].expect("port 0");
        assert_eq!(pad.stick_x, 0, "bad X origin should patch to 0 at rest");
        // Full-left raw X = 0 matches ordinary adapter (-128).
        a.inner.lock().take(
            one(0, [0, 128, 128, 128, 0, 0]),
            t0 + Duration::from_millis(16),
        );
        let pad = a.ports()[0].expect("port 0");
        assert_eq!(pad.stick_x, -128);
    }

    #[test]
    fn recognizes_wup028_and_lossless_lag_test_adapters() {
        assert!(is_adapter(0x057e, 0x0337));
        assert!(is_adapter(0x2e8a, 0x102b));
        // HayBox Pico (0x2e8a:0x000a) must NOT match as a GameCube adapter.
        assert!(!is_adapter(0x2e8a, 0x000a));
        assert!(!is_adapter(0x057e, 0x2009));
    }

    #[test]
    fn selects_usb_interrupt_endpoints_from_configuration_descriptor() {
        type IntfSpec<'a> = (u8, u8, &'a [(u8, u8)]);
        let make_cfg = |interfaces: &[IntfSpec<'_>]| -> Vec<u8> {
            let mut body = Vec::new();
            for &(intf_num, alt_setting, eps) in interfaces {
                // Standard 9-byte interface descriptor with explicit alternate setting.
                body.extend_from_slice(&[9, 4, intf_num, alt_setting, eps.len() as u8, 3, 0, 0, 0]);
                for &(addr, attr) in eps {
                    // Standard 7-byte endpoint descriptor.
                    body.extend_from_slice(&[7, 5, addr, attr, 64, 0, 1]);
                }
            }
            let total = (9 + body.len()) as u16;
            let mut cfg = vec![
                9,
                2,
                total as u8,
                (total >> 8) as u8,
                interfaces.len() as u8,
                1,
                0,
                0x80,
                250,
            ];
            cfg.extend_from_slice(&body);
            cfg
        };

        // Standard WUP-028 / Mayflash layout (interface 0, alt 0, 0x81 IN, 0x02 OUT).
        let wup = make_cfg(&[(0, 0, &[(0x81, 0x03), (0x02, 0x03)])]);
        let cfg = ConfigurationDescriptor::new(&wup).unwrap();
        assert_eq!(select_endpoints(cfg), Some((0, 0, 0x02, 0x81)));

        // Alternate third-party interface (interface 0 bulk only; interface 1 alt 0 has 0x83/0x04).
        let other_intf = make_cfg(&[
            (0, 0, &[(0x81, 0x02), (0x02, 0x02)]),
            (1, 0, &[(0x83, 0x03), (0x04, 0x03)]),
        ]);
        let cfg = ConfigurationDescriptor::new(&other_intf).unwrap();
        assert_eq!(select_endpoints(cfg), Some((1, 0, 0x04, 0x83)));

        // Alternate setting on the same interface: alt 0 has no interrupt pair, alt 1 has 0x85/0x06.
        let other_alt = make_cfg(&[(0, 0, &[]), (0, 1, &[(0x85, 0x03), (0x06, 0x03)])]);
        let cfg = ConfigurationDescriptor::new(&other_alt).unwrap();
        assert_eq!(select_endpoints(cfg), Some((0, 1, 0x06, 0x85)));

        // Missing OUT interrupt endpoint returns None (caller falls back to defaults).
        let missing_out = make_cfg(&[(0, 0, &[(0x81, 0x03)])]);
        let cfg = ConfigurationDescriptor::new(&missing_out).unwrap();
        assert_eq!(select_endpoints(cfg), None);
    }

    #[test]
    fn preserves_resting_origin_across_held_glitch_but_retakes_on_neutral_swap_and_combo() {
        let a = adapter();
        let t0 = Instant::now();
        // Plug in at rest with slight stick offset (130, 126) and trigger rest (20, 15).
        let rest_a = [130, 126, 128, 128, 20, 15];
        a.inner.lock().take(one(0, rest_a), t0);
        let p = a.ports()[0].unwrap();
        assert_eq!((p.stick_x, p.stick_y, p.trigger_left), (0, 0, 0));

        // Brief port dropout while tilting (stick=160) and light-shielding (L=140, no digital click).
        let mut empty = [0u8; REPORT_LEN];
        empty[0] = REPORT;
        a.inner.lock().take(empty, t0 + Duration::from_millis(8));
        a.inner.lock().take(
            one(0, [160, 126, 128, 128, 140, 15]),
            t0 + Duration::from_millis(16),
        );
        // Must reuse `rest_a` rather than locking tilt=160 / light-shield L=140 as neutral.
        let p = a.ports()[0].unwrap();
        assert_eq!(p.stick_x, 30);
        assert_eq!(p.trigger_left, 120);

        // Returning stick to `rest_a` reads centered again.
        a.inner
            .lock()
            .take(one(0, rest_a), t0 + Duration::from_millis(24));
        let p = a.ports()[0].unwrap();
        assert_eq!((p.stick_x, p.stick_y, p.trigger_left), (0, 0, 0));

        // Fast neutral swap (within ±20 stick, <= 60 triggers) updates origin immediately.
        let rest_b = [122, 134, 128, 128, 30, 25];
        a.inner.lock().take(empty, t0 + Duration::from_millis(32));
        a.inner
            .lock()
            .take(one(0, rest_b), t0 + Duration::from_millis(40));
        let p = a.ports()[0].unwrap();
        assert_eq!((p.stick_x, p.stick_y, p.trigger_left), (0, 0, 0));

        // Slow swap (>= 3s unplugged) takes a controller's own origin even if far off-center.
        let weird = [170, 128, 128, 128, 90, 25];
        a.inner.lock().take(empty, t0 + Duration::from_millis(50));
        a.inner
            .lock()
            .take(one(0, weird), t0 + Duration::from_millis(3_500));
        let p = a.ports()[0].unwrap();
        assert_eq!((p.stick_x, p.trigger_left), (0, 0));

        // Explicit X+Y+Start held for 3s recalibrates unconditionally AND persists across a brief glitch.
        let custom = [165, 128, 128, 128, 80, 25];
        let mut combo = one(0, custom);
        combo[2] = 0x0c; // X | Y
        combo[3] = 0x01; // Start
        a.inner
            .lock()
            .take(combo, t0 + Duration::from_millis(4_000));
        a.inner
            .lock()
            .take(combo, t0 + Duration::from_millis(7_100));
        let p = a.ports()[0].unwrap();
        assert_eq!((p.stick_x, p.trigger_left), (0, 0));
        // Brief dropout while holding stick left after recalibration keeps `custom`, not `rest_b`.
        a.inner
            .lock()
            .take(empty, t0 + Duration::from_millis(7_110));
        a.inner.lock().take(
            one(0, [165, 128, 128, 128, 180, 25]),
            t0 + Duration::from_millis(7_120),
        );
        let p = a.ports()[0].unwrap();
        assert_eq!((p.stick_x, p.trigger_left), (0, 100));
    }
}
