//! Playing the mixed samples on the default output device. The game loop pushes each tick's
//! 32 kHz samples into a lock-free ring and never waits; the device's callback resamples them to
//! its rate, nudging the rate a little to keep the ring as short as it can without running dry.
//!
//! **Decision: the queue is as short as stays glitch-free.** A tick pushes about 16.7 ms of
//! samples at once, so the ring rises and falls by that much between ticks; what sets the
//! latency of a tick's first sample is how full the ring is at its lowest, just before a push.
//! The callback keeps that low point what one callback takes plus a small margin (2 ms), so a
//! tick that comes a callback later still finds samples, measured over each quarter second;
//! running dry anyway (an underrun, counted in [`OutputStats`]) adds a millisecond to the
//! margin, unless it was a stall that no margin would cover, and a minute without takes one
//! back.
//!
//! **Decision: a long tick's samples play whole.** A tick that loads a scene runs the load's
//! whole length on Melee's timeline, up to two seconds of music at once ([`Output::push_long`]);
//! the player then waits that long before its next tick, as a console plays on through the
//! load. Those samples are never dropped as a stall's catch-up, and while they play the rate
//! isn't nudged by the slack they bring. A stall's catch-up (the host late, not the tick long)
//! is still dropped. How long the ring had been dry when a long tick's samples came (its load
//! took the host longer than the ring held) is reported ([`OutputStats::dry`]), so the player
//! moves Melee's clock on by it rather than drop that much of the song later. The device's own
//! buffer is as small as the backend allows: on Windows the player talks to WASAPI directly
//! ([`wasapi`]), asking for the audio engine's smallest period (`IAudioClient3`, often 2 to 3 ms
//! where the driver allows it, else the standard 10 ms) and draining pushed samples directly into
//! the shared endpoint buffer on a push event (keeping one period plus adaptive margin queued
//! instead of two full periods behind a separate ring), or with [`OutputOptions::exclusive`] the
//! device itself in exclusive mode; elsewhere, and if that fails, it goes through cpal asking for
//! a 5 ms buffer (falling back to power-of-two candidates, then the device's default).
//!
//! **Decision: the output follows the device (2026-11-14).** The device used to be picked once
//! at the start, and when it went away (headphones unplugged) the output's thread ended or
//! waited on it forever: the game went silent until it restarted, and a new default device
//! (headphones plugged in) was never taken up. Now the output's thread keeps the device:
//! when the device fails, goes away, or the system's default changes while the output follows
//! it, the thread opens the device it should play on again (the one the options name while it's
//! there, else the system's default) and plays the ring on from its newest samples. Nothing
//! waits on it: the game's pushes go into the ring as before, and while no device plays they
//! fill it and are dropped. The options and the volume can change while it plays
//! ([`Output::configure`], [`Output::set_volume`]). None of it reaches the mix, let alone a
//! tick.
//!
//! **Decision: nothing waits long on the device (2026-11-29).** Opening the output waits at
//! most [`OPEN_WAIT`] for the first device. On the worker's Linux desktop a wedged desktop
//! portal held every PipeWire client's start for 75 s (three 25 s D-Bus timeouts asking it for
//! real-time scheduling); cpal's opening of ALSA's default device waited with it, and so did the
//! player's boot, which waited for the device: the power-on hung. Now a device that hasn't
//! answered by then leaves the output playing nothing while the game goes on; when it answers,
//! it plays from the newest samples (the log says so), and if it fails, the log says why.
//! Letting the output go doesn't wait for a thread still in the backend either
//! ([`CLOSE_WAIT`]).

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SizedSample};

#[cfg(windows)]
mod asio;
#[cfg(windows)]
mod wasapi;

/// The mixer's rate.
pub const RATE: u32 = 32_000;
/// The ring's size in stereo samples (about 8 s): room for the longest scene load's samples
/// (under 2 s from the menus) pushed at once.
const CAPACITY: usize = 1 << 18;
/// About what a tick pushes at once.
const TICK: usize = (RATE / 60) as usize;
/// The slack the ring keeps at its lowest to start with, and the most the underruns can raise
/// it to.
const MARGIN: usize = RATE as usize / 500;
const MARGIN_STEP: usize = RATE as usize / 1000;
const MARGIN_MAX: usize = RATE as usize / 50;
/// Past this much queued beyond what it takes to start playing, the backlog is dropped: the
/// catch-up after a stall (the game runs up to four late ticks at once), which the rate's
/// small nudge would take many seconds to play off. Playing, the ring stays a tick below it.
const TOO_LONG: usize = 2 * TICK;
/// The most the rate is nudged off nominal, either way.
const MAX_NUDGE: f64 = 0.005;
/// The longest opening the output waits for its first device: past it, the game goes on and the
/// device plays once it answers. A device opens in 40 to 150 ms (Windows and the worker's
/// PipeWire, 2026-11-28), and a wait at startup under a second shows nothing
/// (`docs/player.md`, "No silent waits").
pub const OPEN_WAIT: Duration = Duration::from_millis(500);
/// The longest letting the output go waits for its thread to end once a device has opened (the
/// thread looks every 20 ms); a thread still in the backend's first open isn't waited for at
/// all. A thread not waited for ends by itself when the backend lets it go.
const CLOSE_WAIT: Duration = Duration::from_secs(1);
/// Maximum time an active ASIO output may run without delivering its first real audio callback
/// (or falling back in-thread to WASAPI) before [`Output::alive`] marks it dead from outside the
/// vendor STA thread so recovery tears down and falls back to WASAPI on a fresh [`Ring`].
#[cfg(any(windows, test))]
const ASIO_STARTUP_DEADLINE: Duration = Duration::from_secs(5);
/// Minimum external post-playback callback-stall deadline (`max(5 s, 2 * internal stall timeout)`)
/// enforced by [`Output::alive`] after playback has started so a stalled ASIO driver that also
/// hangs inside vendor `stop()` is still detected and recovered onto WASAPI.
#[cfg(any(windows, test))]
const ASIO_STALL_DEADLINE: Duration = Duration::from_secs(5);

/// How to open the output.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OutputOptions {
    /// Windows: take the device in WASAPI's exclusive mode, the lowest latency the device has,
    /// at the cost of every other program's sound while the match plays. Elsewhere, and if the
    /// device refuses, the output is shared.
    pub exclusive: bool,
    /// Windows: use a native ASIO driver (by the name [`asio_devices`] gives it in `device`, or
    /// the first installed driver when `device` is `None`). Elsewhere, and if ASIO cannot open,
    /// falls back to the standard backend.
    pub asio: bool,
    /// The device to play on, by the name [`devices`] (or [`asio_devices`] when [`Self::asio`] is
    /// set) gives it, while it's there; none (or while it isn't there), the system's default,
    /// followed as it changes.
    pub device: Option<String>,
}

/// Installed Windows ASIO drivers' display names, as [`OutputOptions::device`] takes them when
/// [`OutputOptions::asio`] is set (always empty off Windows).
pub fn asio_devices() -> Vec<String> {
    #[cfg(windows)]
    {
        asio::devices()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// Returns a device's display name via `description()` without panicking if a broken endpoint
/// fails `OpenPropertyStore` (unlike `Device::to_string()`, whose `Display` impl returns
/// `fmt::Error` on failure in cpal 0.18).
pub(crate) fn device_name(device: &cpal::Device) -> Option<String> {
    device.description().ok().map(|d| d.name().to_owned())
}

/// The output devices' names, as [`OutputOptions::device`] takes them.
pub fn devices() -> Vec<String> {
    // On a thread of its own: the backend sets COM up for itself, which a window's thread may
    // have set up differently.
    std::thread::spawn(|| {
        cpal::default_host()
            .output_devices()
            .map(|d| d.filter_map(|d| device_name(&d)).collect())
            .unwrap_or_default()
    })
    .join()
    .unwrap_or_default()
}

/// What the output measures as it plays, for the latency log.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct OutputStats {
    /// The samples queued in the ring when the last tick's samples were pushed: how long that
    /// tick's first sample waits before the device's callback takes it.
    pub ring: Duration,
    /// How long the device's last callback's first sample waits before it's heard: what the
    /// device and the system's mixer hold (the backend's measure).
    pub device: Duration,
    /// The device's last callback, in device samples.
    pub callback_frames: u32,
    /// Callbacks that ran out of samples while playing (each one a gap), and backlogs dropped.
    pub underruns: u32,
    pub skips: u32,
    /// How long the ring had been dry, having run out while playing, when the last tick's
    /// samples were pushed: zero unless they came late.
    pub dry: Duration,
}

impl OutputStats {
    /// The whole queue a tick's first sample waits through: the ring and the device.
    pub fn total(&self) -> Duration {
        self.ring + self.device
    }
}

/// The measures, kept as atomics the callback and the game's thread share.
#[derive(Default)]
struct Meters {
    ring_at_push: AtomicU32,
    device_us: AtomicU32,
    callback_frames: AtomicU32,
    underruns: AtomicU32,
    skips: AtomicU32,
    /// Source samples' worth of silence the callback played since the ring ran dry while
    /// playing (zero while it plays), and that as the last push found it.
    silent: AtomicU32,
    dry_at_push: AtomicU32,
    /// Cumulative source samples' worth of silence played after underruns since start.
    silent_total: AtomicUsize,
    /// Samples dropped as a stall's backlog, and pushed with no room for them.
    dropped: AtomicUsize,
    overflowed: AtomicUsize,
}

impl Meters {
    fn device(&self, d: Duration) {
        let us = u32::try_from(d.as_micros()).unwrap_or(u32::MAX);
        self.device_us.store(us, Ordering::Relaxed);
    }
}

/// Low 48 bits of [`Ring::head_and_gen`] hold the monotonic producer sample index (278 years at
/// 32 kHz); high 16 bits hold the wrapping [`Ring::restart`] generation so handoff writes can
/// publish `head` conditionally on the restart generation in one atomic CAS.
const HEAD_BITS: u32 = 48;
const HEAD_MASK: u64 = (1u64 << HEAD_BITS) - 1;
const RESTART_STEP: u64 = 1u64 << HEAD_BITS;

/// A single-producer, single-consumer ring of stereo samples packed in words.
struct Ring {
    buf: Box<[AtomicU32]>,
    /// Packed `(restart_gen << HEAD_BITS) | (head & HEAD_MASK)` so `restart()` and conditional
    /// handoff pushes serialize atomically on one word.
    head_and_gen: AtomicU64,
    tail: AtomicUsize,
    /// Where the last long tick's samples end: the samples before it play whole, never dropped
    /// as a stall's backlog.
    keep: AtomicUsize,
    /// Producer-head cutoff for timeline switches (replay handoff / seek): the consumer discards
    /// only samples older than `cutoff` without dropping newly pushed samples after it.
    cutoff: AtomicUsize,
    /// Monotonic generation bumped on every [`Ring::discard_queued`] so the consumer resets its
    /// resampler/low-pass state and ramps even when `tail == cutoff` (exact drain boundary).
    cutoff_gen: AtomicU64,
    /// What each sample is multiplied by as it's played (the volume), as `f32` bits: 1 plays
    /// the mix as it is.
    gain: AtomicU32,
    /// A restart asked for while a device may be playing ([`Ring::ask_restart`]): the device's
    /// callback makes it.
    restart_asked: AtomicBool,
    /// Lock-free Win32 push-event waker for direct WASAPI shared mode.
    #[cfg(windows)]
    push_wake: wasapi::PushWake,
    meters: Meters,
}

impl Ring {
    fn new() -> Ring {
        Ring {
            buf: (0..CAPACITY).map(|_| AtomicU32::new(0)).collect(),
            head_and_gen: AtomicU64::new(0),
            tail: AtomicUsize::new(0),
            keep: AtomicUsize::new(0),
            cutoff: AtomicUsize::new(0),
            cutoff_gen: AtomicU64::new(0),
            gain: AtomicU32::new(1.0f32.to_bits()),
            restart_asked: AtomicBool::new(false),
            #[cfg(windows)]
            push_wake: wasapi::PushWake::new(),
            meters: Meters::default(),
        }
    }

    /// Allocates a fresh `Ring` when replacing a backend whose previous worker thread failed to
    /// join cleanly, preserving the current volume and advancing the restart generation so two
    /// consumers can never touch the same SPSC ring concurrently.
    #[cfg(any(windows, test))]
    fn fresh_replacement(previous: &Ring) -> Arc<Ring> {
        let next = Ring::new();
        next.set_gain(previous.gain());
        let next_gen = previous.restarts().wrapping_add(1);
        next.head_and_gen
            .store(next_gen << HEAD_BITS, Ordering::Release);
        Arc::new(next)
    }

    fn head(&self, order: Ordering) -> usize {
        (self.head_and_gen.load(order) & HEAD_MASK) as usize
    }

    fn restarts(&self) -> u64 {
        self.head_and_gen.load(Ordering::Acquire) >> HEAD_BITS
    }

    fn gain(&self) -> f32 {
        f32::from_bits(self.gain.load(Ordering::Relaxed))
    }

    fn set_gain(&self, gain: f32) {
        if gain.is_finite() {
            self.gain
                .store(gain.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
        }
    }

    /// A new device's start: what was queued for the last one is dropped (while no device
    /// played, that's the first seconds after it went, the ring full), so the new one plays the
    /// next tick's samples, and no dry spell carries over. The consumer's to call, between
    /// devices.
    fn restart(&self) {
        // Atomically bump the restart generation in the high 16 bits and read the current `head`
        // in one operation: any concurrent `push_for_restart` either committed before this RMW
        // (and is discarded by `tail = w` here) or fails its CAS (publishing zero stale samples).
        let prev = self.head_and_gen.fetch_add(RESTART_STEP, Ordering::AcqRel);
        let w = (prev & HEAD_MASK) as usize;
        self.tail.store(w, Ordering::Release);
        self.meters.silent.store(0, Ordering::Relaxed);
    }

    /// [`Ring::restart`] from any thread while a device may be playing: the device's next
    /// callback makes it. A device that answered late, its stream started, plays the newest
    /// samples, not those queued while it didn't answer.
    fn ask_restart(&self) {
        self.restart_asked.store(true, Ordering::SeqCst);
        #[cfg(windows)]
        self.push_wake.notify();
    }

    /// Marks every sample currently queued in the ring as abandoned (for replay handoffs and
    /// timeline seeks): the consumer discards pre-cutoff PCM and resets interpolation without
    /// dropping any new samples pushed after this call.
    fn discard_queued(&self) {
        // Even/odd seqlock on `cutoff_gen`: an odd value marks a discard in progress so the
        // real-time callback never observes cleared `keep` paired with the old generation, and
        // serializes any concurrent callers so `cutoff_gen` cannot double-increment to even.
        loop {
            let g = self.cutoff_gen.load(Ordering::Acquire);
            if g & 1 != 0 {
                std::hint::spin_loop();
                continue;
            }
            if self
                .cutoff_gen
                .compare_exchange_weak(g, g.wrapping_add(1), Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                break;
            }
        }
        let w = self.head(Ordering::Relaxed);
        self.cutoff.fetch_max(w, Ordering::Release);
        let _ = self
            .keep
            .fetch_update(Ordering::AcqRel, Ordering::Relaxed, |k| {
                (k <= w).then_some(0)
            });
        // Publish the completed even generation (SeqCst) so a consumer observing it also sees
        // both the updated `cutoff` and cleared `keep`, and wakes immediately if waiting.
        self.cutoff_gen.fetch_add(1, Ordering::SeqCst);
        #[cfg(windows)]
        self.push_wake.notify();
    }

    /// Whether `discard_queued` marked queued samples that the audio callback has not yet
    /// discarded from the ring.
    fn has_pending_discard(&self) -> bool {
        self.tail.load(Ordering::Acquire) < self.cutoff.load(Ordering::Acquire)
    }

    /// Appends what fits and returns how many samples were accepted; the rest is dropped. A long
    /// tick's samples (`whole`) are kept from the stall rule's drop.
    fn push(&self, samples: &[[i16; 2]], whole: bool) -> usize {
        self.push_inner(samples, whole, None)
            .expect("unconditional push never fails restart check")
    }

    /// Like [`Ring::push`], but publishes `head` conditionally on the ring's restart generation
    /// still matching `expected_restarts`. Returns `None` without publishing any samples if a
    /// device restart raced with the write, preventing stale handoff PCM from reaching callbacks.
    fn push_for_restart(
        &self,
        samples: &[[i16; 2]],
        whole: bool,
        expected_restarts: u64,
    ) -> Option<usize> {
        self.push_inner(samples, whole, Some(expected_restarts))
    }

    fn push_inner(
        &self,
        samples: &[[i16; 2]],
        whole: bool,
        expected_restarts: Option<u64>,
    ) -> Option<usize> {
        let cur = self.head_and_gen.load(Ordering::Acquire);
        let w = (cur & HEAD_MASK) as usize;
        let restart_gen = cur >> HEAD_BITS;
        if expected_restarts.is_some_and(|e| e != restart_gen) {
            return None;
        }
        let r = self.tail.load(Ordering::Acquire);
        let m = &self.meters;
        m.ring_at_push.store((w - r) as u32, Ordering::Relaxed);
        m.dry_at_push
            .store(m.silent.load(Ordering::Relaxed), Ordering::Relaxed);
        let n = samples.len().min(CAPACITY - (w - r));
        for (i, s) in samples[..n].iter().enumerate() {
            let word = u32::from(s[0] as u16) | (u32::from(s[1] as u16) << 16);
            self.buf[(w + i) % CAPACITY].store(word, Ordering::Relaxed);
        }
        // The mark before the samples, so a callback that sees them sees it.
        if whole && n > 0 {
            self.keep.store(w + n, Ordering::Release);
        }
        if expected_restarts.is_some() {
            let next = (restart_gen << HEAD_BITS) | (((w + n) as u64) & HEAD_MASK);
            if self
                .head_and_gen
                .compare_exchange(cur, next, Ordering::SeqCst, Ordering::Acquire)
                .is_err()
            {
                if whole && n > 0 {
                    let _ = self
                        .keep
                        .fetch_update(Ordering::AcqRel, Ordering::Relaxed, |k| {
                            (k == w + n).then_some(0)
                        });
                }
                return None;
            }
        } else {
            // Live push: advance `head` unconditionally while preserving any concurrent restart
            // generation increment in the high 16 bits (`SeqCst` pairs with `push_wake` arming).
            self.head_and_gen.fetch_add(n as u64, Ordering::SeqCst);
        }
        if n > 0 {
            #[cfg(windows)]
            self.push_wake.notify();
        }
        m.overflowed.fetch_add(samples.len() - n, Ordering::Relaxed);
        Some(n)
    }

    fn stats(&self) -> OutputStats {
        let m = &self.meters;
        OutputStats {
            ring: Duration::from_secs_f64(
                f64::from(m.ring_at_push.load(Ordering::Relaxed)) / f64::from(RATE),
            ),
            device: Duration::from_micros(m.device_us.load(Ordering::Relaxed).into()),
            callback_frames: m.callback_frames.load(Ordering::Relaxed),
            underruns: m.underruns.load(Ordering::Relaxed),
            skips: m.skips.load(Ordering::Relaxed),
            dry: Duration::from_secs_f64(
                f64::from(m.dry_at_push.load(Ordering::Relaxed)) / f64::from(RATE),
            ),
        }
    }

    fn silent_total(&self) -> Duration {
        Duration::from_secs_f64(
            self.meters.silent_total.load(Ordering::Relaxed) as f64 / f64::from(RATE),
        )
    }

    fn get(&self, at: usize) -> [f32; 2] {
        let word = self.buf[at % CAPACITY].load(Ordering::Relaxed);
        let s = |v: u32| f32::from(v as u16 as i16) / 32768.0;
        [s(word), s(word >> 16)]
    }
}

/// 4-stage cascaded first-order (all-real-pole) anti-aliasing low-pass filter run on 32 kHz
/// source samples before linear interpolation whenever `device_rate < RATE`. Because every pole
/// is real, its impulse response is strictly non-negative and unit-sum, guaranteeing zero step
/// overshoot / zero clipping while providing ~24 dB/octave attenuation above the device Nyquist.
/// Processes each source sample index strictly once across callback boundaries without needing
/// extra ring lookahead.
struct DownsampleLp {
    alpha: f64,
    stages: [[f64; 2]; 4],
    cur: [f32; 2],
    next: [f32; 2],
    primed: bool,
    have_cur: bool,
    have_next: bool,
}

impl DownsampleLp {
    fn new(device_rate: u32) -> Self {
        let fs = f64::from(RATE);
        let fc = (0.32 * f64::from(device_rate)).clamp(100.0, 0.45 * fs);
        let alpha = 1.0 - (-std::f64::consts::TAU * fc / fs).exp();
        Self {
            alpha,
            stages: [[0.0; 2]; 4],
            cur: [0.0; 2],
            next: [0.0; 2],
            primed: false,
            have_cur: false,
            have_next: false,
        }
    }

    fn reset(&mut self) {
        self.stages = [[0.0; 2]; 4];
        self.cur = [0.0; 2];
        self.next = [0.0; 2];
        self.primed = false;
        self.have_cur = false;
        self.have_next = false;
    }

    #[inline]
    fn filter(&mut self, s: [f32; 2]) -> [f32; 2] {
        let a = self.alpha;
        let mut v = [f64::from(s[0]), f64::from(s[1])];
        for stage in &mut self.stages {
            stage[0] += a * (v[0] - stage[0]);
            stage[1] += a * (v[1] - stage[1]);
            v = *stage;
        }
        [v[0] as f32, v[1] as f32]
    }

    /// Returns the filtered pair `(y[r], y[r + 1])`, seeding the filter on first sample after a
    /// reset or filling any missing endpoint when the prior callback drained to `r == w` or
    /// `r + 1 == w`.
    #[inline]
    fn pair(&mut self, ring: &Ring, r: usize) -> ([f32; 2], [f32; 2]) {
        if !self.primed {
            self.stages = [[0.0; 2]; 4];
            self.cur = self.filter(ring.get(r));
            self.next = self.filter(ring.get(r + 1));
            self.primed = true;
            self.have_cur = true;
            self.have_next = true;
        } else {
            if !self.have_cur {
                self.cur = self.filter(ring.get(r));
                self.have_cur = true;
            }
            if !self.have_next {
                self.next = self.filter(ring.get(r + 1));
                self.have_next = true;
            }
        }
        (self.cur, self.next)
    }

    /// Advances the filtered window by one source sample (`r` just incremented), filtering the
    /// newly exposed sample(s) if available in the ring.
    #[inline]
    fn advance(&mut self, ring: &Ring, r: usize, w: usize) {
        if self.have_next {
            self.cur = self.next;
            self.have_cur = true;
            self.have_next = false;
        } else {
            self.have_cur = false;
        }
        if !self.have_cur && r < w {
            self.cur = self.filter(ring.get(r));
            self.have_cur = true;
        }
        if self.have_cur && r + 1 < w {
            self.next = self.filter(ring.get(r + 1));
            self.have_next = true;
        }
    }
}

/// The callback's resampler, and the control that keeps the ring short.
struct Resampler {
    ring: Arc<Ring>,
    /// Source samples per device sample at the nominal rates.
    step: f64,
    /// Where between the next two source samples the next output falls.
    frac: f64,
    /// Anti-aliasing low-pass filter active only when `device_rate < RATE`.
    down_lp: Option<DownsampleLp>,
    /// Whether the ring has filled enough to play since it last ran dry.
    primed: bool,
    /// The slack to keep at the ring's lowest, in source samples, and the device samples since
    /// it last changed (it comes back down a step after a minute without running dry).
    margin: usize,
    calm: usize,
    /// Device samples played silent since the last underrun, if one raised the margin: a
    /// dry spell of more than two ticks was a stall (a window being dragged, the first frame's
    /// pipelines), which no margin covers, so the margin goes back down.
    dry: Option<usize>,
    /// Source samples' worth of silence played since the ring ran dry while playing.
    silent: f64,
    /// The least slack a callback found, over the current window, and what the last callback
    /// took.
    low: usize,
    need: usize,
    /// Device samples left in the window, and in each window (a quarter second).
    window_left: usize,
    window: usize,
    /// How far off nominal the rate is nudged.
    nudge: f64,
    /// Last stereo output sample emitted, for clickless fade-out on underrun or cutoff.
    last_out: [f32; 2],
    /// ~1 ms clickless ramp length in device frames.
    fade_len: usize,
    /// Remaining frames of fade-out from `last_out` to silence after underrun or cutoff.
    fade_out_rem: usize,
    /// Remaining frames of fade-in when re-priming after an underrun, pause, or cutoff.
    fade_in_rem: usize,
    /// Last emitted sample before a catch-up cursor skip and remaining ramp frames bridging it.
    skip_from: [f32; 2],
    skip_rem: usize,
    /// Whether the next prime should fade in (false on initial cold prime so boot audio is exact).
    need_fade_in: bool,
    /// Smoothed playback gain and its per-frame linear ramp step (~10 ms full-scale).
    gain: f32,
    gain_step: f32,
    /// Last observed [`Ring::cutoff_gen`] so exact-boundary timeline switches still reset state.
    cutoff_gen: u64,
}

impl Resampler {
    fn try_new(ring: Arc<Ring>, device_rate: u32) -> Result<Resampler, String> {
        if device_rate == 0 {
            return Err("the audio device reported a 0 Hz sample rate".into());
        }
        let window = (device_rate as usize / 4).max(1);
        let fade_len = (device_rate as usize / 1000).max(1);
        let gain_step = 1.0 / (device_rate as f32 * 0.010).max(1.0);
        let gain = ring.gain();
        let cutoff_gen = {
            let g = ring.cutoff_gen.load(Ordering::Acquire);
            let r = ring.tail.load(Ordering::Relaxed);
            let c = ring.cutoff.load(Ordering::Acquire);
            // If a discard is mid-flight (odd `g`) or its cutoff is still ahead of `tail`, leave
            // `cutoff_gen` at an earlier even value so the first `fill()` after completion applies
            // it.
            let even = g & !1;
            if g & 1 != 0 {
                even
            } else if c > r {
                even.wrapping_sub(2)
            } else {
                even
            }
        };
        Ok(Resampler {
            ring,
            step: f64::from(RATE) / f64::from(device_rate),
            frac: 0.0,
            down_lp: (device_rate < RATE).then(|| DownsampleLp::new(device_rate)),
            primed: false,
            margin: MARGIN,
            calm: 0,
            dry: None,
            silent: 0.0,
            low: usize::MAX,
            need: 0,
            window_left: window,
            window,
            nudge: 0.0,
            last_out: [0.0; 2],
            fade_len,
            fade_out_rem: 0,
            fade_in_rem: 0,
            skip_from: [0.0; 2],
            skip_rem: 0,
            need_fade_in: false,
            gain,
            gain_step,
            cutoff_gen,
        })
    }

    fn new(ring: Arc<Ring>, device_rate: u32) -> Resampler {
        Resampler::try_new(ring, device_rate).expect("device_rate must be non-zero")
    }

    fn reset_filter(&mut self) {
        if let Some(lp) = &mut self.down_lp {
            lp.reset();
        }
    }

    #[inline]
    fn step_gain(&mut self, target_gain: f32) {
        if self.gain != target_gain {
            let d = target_gain - self.gain;
            if d.abs() <= self.gain_step {
                self.gain = target_gain;
            } else {
                self.gain += self.gain_step * d.signum();
            }
        }
    }

    fn try_prime(&mut self, w: usize, r: usize, start: usize, held: bool, meters: &Meters) -> bool {
        if self.primed || self.fade_out_rem > 0 || w - r < start {
            return false;
        }
        // Two ticks' worth of device samples (a window is a quarter second), or a long tick's
        // samples that came late because its load took the host that long: a stall, not a margin
        // too small.
        if self
            .dry
            .take()
            .is_some_and(|d| held || d > self.window * 4 * 2 / 60)
        {
            self.margin = (self.margin - MARGIN_STEP).max(MARGIN);
        }
        self.primed = true;
        self.fade_out_rem = 0;
        if self.need_fade_in {
            self.fade_in_rem = self.fade_len;
            self.need_fade_in = false;
        }
        self.silent = 0.0;
        meters.silent.store(0, Ordering::Relaxed);
        self.low = usize::MAX;
        self.window_left = self.window;
        true
    }

    /// Makes `frames` device samples, handing each to `put`.
    fn fill(&mut self, frames: usize, mut put: impl FnMut([f32; 2])) {
        let ring = Arc::clone(&self.ring);
        if ring.restart_asked.swap(false, Ordering::Acquire) {
            // Snapshot the last completed even `cutoff_gen` before `ring.restart()` so a
            // concurrent or in-progress `discard_queued()` remains pending for the check below.
            let pre_gen = ring.cutoff_gen.load(Ordering::Acquire) & !1;
            ring.restart();
            self.cutoff_gen = pre_gen;
            if self.primed && self.last_out != [0.0; 2] {
                self.fade_out_rem = self.fade_len;
            }
            self.frac = 0.0;
            self.reset_filter();
            self.primed = false;
            self.skip_rem = 0;
            self.dry = None;
            self.silent = 0.0;
            self.need_fade_in = true;
        }
        let meters = &ring.meters;
        meters
            .callback_frames
            .store(frames as u32, Ordering::Relaxed);
        // Snapshot `(cutoff_gen, head, cutoff, keep)` consistently under the even/odd seqlock on
        // `cutoff_gen`. Because `discard_queued` flips `cutoff_gen` odd before mutating `cutoff`
        // and `keep` and flips it even afterward, an even matching `(g1 == g2)` snapshot can never
        // observe half of a discard or pair a pre-discard generation with post-discard samples.
        let mut snapshot = None;
        for _ in 0..8 {
            let g1 = ring.cutoff_gen.load(Ordering::Acquire);
            if g1 & 1 != 0 {
                std::hint::spin_loop();
                continue;
            }
            let w = ring.head(Ordering::Acquire);
            let cutoff = ring.cutoff.load(Ordering::Acquire);
            let keep = ring.keep.load(Ordering::Acquire);
            let g2 = ring.cutoff_gen.load(Ordering::Acquire);
            if g1 == g2 {
                snapshot = Some((g1, w, cutoff, keep));
                break;
            }
        }
        let Some((cutoff_gen, w, cutoff, keep)) = snapshot else {
            // Bounded wait-free fallback if the producer is preempted mid-discard: ramp smoothly
            // to silence without advancing `tail` or reading half-discarded state, and pick up the
            // finished discard on the next callback.
            if self.primed && self.last_out != [0.0; 2] {
                self.fade_out_rem = self.fade_len;
            }
            self.primed = false;
            self.frac = 0.0;
            self.reset_filter();
            self.skip_rem = 0;
            self.need_fade_in = true;
            for _ in 0..frames {
                let s = if self.fade_out_rem > 0 {
                    self.fade_out_rem -= 1;
                    let k = self.fade_out_rem as f32 / self.fade_len as f32;
                    [self.last_out[0] * k, self.last_out[1] * k]
                } else {
                    self.last_out = [0.0; 2];
                    [0.0; 2]
                };
                put(s);
            }
            return;
        };
        let mut r = ring.tail.load(Ordering::Relaxed);
        if cutoff_gen != self.cutoff_gen {
            let cutoff = cutoff.min(w);
            self.cutoff_gen = cutoff_gen;
            if self.primed && self.last_out != [0.0; 2] {
                self.fade_out_rem = self.fade_len;
            }
            r = r.max(cutoff);
            self.frac = 0.0;
            self.reset_filter();
            self.primed = false;
            self.skip_rem = 0;
            self.dry = None;
            self.silent = 0.0;
            self.need_fade_in = true;
            meters.silent.store(0, Ordering::Relaxed);
        }
        // A long tick's samples (before `keep`) play whole, at the nominal rate, so they last
        // the time the player waits for them: a backlog is a stall's catch-up only once
        // they've played.
        let held = r < keep;
        let step = if held {
            self.step
        } else {
            self.step * (1.0 + self.nudge)
        };
        // What this callback takes, and what the ring needs to start playing: that, the
        // margin, and a tick's worth, so it lasts until the next tick's samples.
        let need = ((frames as f64 * step).ceil() as usize).saturating_add(1);
        self.need = need;
        let start = need
            .saturating_add(self.margin)
            .saturating_add(TICK)
            .min(CAPACITY - 1);
        if !held && w - r > start.saturating_add(TOO_LONG) {
            meters.dropped.fetch_add(w - start - r, Ordering::Relaxed);
            r = w - start;
            self.frac = 0.0;
            self.reset_filter();
            if self.primed {
                self.skip_from = self.last_out;
                self.skip_rem = self.fade_len;
            }
            meters.skips.fetch_add(1, Ordering::Relaxed);
        }
        self.try_prime(w, r, start, held, meters);
        if let (false, Some(d)) = (self.primed, &mut self.dry) {
            *d += frames;
            let prev = self.silent as u32;
            self.silent += frames as f64 * step;
            let now = self.silent as u32;
            meters.silent.store(now, Ordering::Relaxed);
            meters
                .silent_total
                .fetch_add(now.saturating_sub(prev) as usize, Ordering::Relaxed);
        }
        let mut playing = self.primed;
        // How much more than this callback takes the ring holds: the next callback runs dry
        // unless that's at least what it takes, or a tick's samples come first.
        let slack = (w - r).saturating_sub(need);
        let target_gain = ring.gain();
        let mut silent_in_loop = 0usize;
        for _ in 0..frames {
            self.step_gain(target_gain);
            // If a cutoff/restart fade-out just reached silence mid-callback and enough new audio
            // is already queued, re-prime immediately instead of idling the rest of the callback.
            if !self.primed && self.fade_out_rem == 0 && self.try_prime(w, r, start, held, meters) {
                playing = true;
            }
            let was_primed = self.primed;
            self.primed &= w - r >= 2;
            let s = if self.primed {
                let (a, b) = match &mut self.down_lp {
                    Some(lp) => lp.pair(&ring, r),
                    None => (ring.get(r), ring.get(r + 1)),
                };
                let t = self.frac as f32;
                self.frac += step;
                while self.frac >= 1.0 && r < w {
                    self.frac -= 1.0;
                    r += 1;
                    if let Some(lp) = &mut self.down_lp {
                        lp.advance(&ring, r, w);
                    }
                }
                let ran_dry = self.frac >= 1.0;
                if ran_dry {
                    self.primed = false;
                    self.frac = 0.0;
                    self.reset_filter();
                }
                let mut g = self.gain;
                if self.fade_in_rem > 0 {
                    let k = 1.0 - (self.fade_in_rem as f32 / self.fade_len as f32);
                    g *= k;
                    self.fade_in_rem -= 1;
                }
                let mut out = [
                    (a[0] + (b[0] - a[0]) * t) * g,
                    (a[1] + (b[1] - a[1]) * t) * g,
                ];
                if self.skip_rem > 0 {
                    let k = self.skip_rem as f32 / (self.fade_len + 1) as f32;
                    out = [
                        self.skip_from[0] * k + out[0] * (1.0 - k),
                        self.skip_from[1] * k + out[1] * (1.0 - k),
                    ];
                    self.skip_rem -= 1;
                }
                self.last_out = out;
                // When a >1.0 step exhausts the ring on this sample, `primed` is already false
                // before the next iteration sees `was_primed`; arm the clickless fade-out now so
                // the following frame ramps smoothly from `out` instead of stepping straight to 0.
                if ran_dry && out != [0.0; 2] {
                    self.fade_out_rem = self.fade_len;
                }
                out
            } else {
                self.frac = 0.0;
                self.reset_filter();
                self.skip_rem = 0;
                if playing {
                    silent_in_loop += 1;
                }
                if was_primed && self.last_out != [0.0; 2] {
                    self.fade_out_rem = self.fade_len;
                }
                if self.fade_out_rem > 0 {
                    self.fade_out_rem -= 1;
                    let k = self.fade_out_rem as f32 / self.fade_len as f32;
                    [self.last_out[0] * k, self.last_out[1] * k]
                } else {
                    self.last_out = [0.0; 2];
                    [0.0; 2]
                }
            };
            put(s);
        }
        if playing && !self.primed {
            self.frac = 0.0;
            self.need_fade_in = true;
            meters.underruns.fetch_add(1, Ordering::Relaxed);
            self.margin = (self.margin + MARGIN_STEP).min(MARGIN_MAX);
            self.calm = 0;
            self.dry = Some(silent_in_loop);
            if silent_in_loop > 0 {
                let prev = self.silent as u32;
                self.silent += silent_in_loop as f64 * step;
                let now = self.silent as u32;
                meters.silent.store(now, Ordering::Relaxed);
                meters
                    .silent_total
                    .fetch_add(now.saturating_sub(prev) as usize, Ordering::Relaxed);
            }
        }
        if self.primed {
            self.calm += frames;
            if self.calm >= 60 * 4 * self.window {
                self.margin = (self.margin - MARGIN_STEP).max(MARGIN);
                self.calm = 0;
            }
            // A long tick's samples aren't the slack the ticks leave: the rate isn't nudged by
            // them.
            if !held {
                self.low = self.low.min(slack);
            }
            self.window_left = self.window_left.saturating_sub(frames);
            if self.window_left == 0 {
                self.adjust();
            }
        }
        ring.tail.store(r, Ordering::Release);
    }

    /// At each window's end: nudges the rate so the least slack comes to what a callback
    /// takes and the margin (so the ring lasts a callback more when a tick's samples come a
    /// callback later), closing the difference over about half a second. The game's ticks
    /// bring a little more than 32 kHz (the console's 59.94 frames a second come 60 times),
    /// so the slack settles a fraction of a millisecond above that, on the safe side.
    fn adjust(&mut self) {
        self.window_left = self.window;
        if self.low == usize::MAX {
            // A long tick's samples played through the whole window: nothing measured.
            return;
        }
        let target = self.need + self.margin;
        let err = (self.low as f64 - target as f64) / f64::from(RATE);
        self.low = usize::MAX;
        self.nudge = (2.0 * err).clamp(-MAX_NUDGE, MAX_NUDGE);
    }
}

/// Target device queue depth (in device frames) for push-woken direct shared mode: one engine
/// period plus the current adaptive margin, clamped to `[period.min(buffer), buffer]`.
#[cfg(any(windows, test))]
fn direct_queue_cap(period: u32, buffer: u32, device_rate: u32, margin_src: usize) -> u32 {
    let period = period.max(1).min(buffer);
    let margin_frames = ((margin_src as u64 * u64::from(device_rate)).div_ceil(u64::from(RATE)))
        .min(u64::from(u32::MAX)) as u32;
    period.saturating_add(margin_frames).min(buffer)
}

/// Exact count of device frames that can be linearly resampled from `avail_src` source samples at
/// `(frac, step)` without hitting `w - r < 2` or `ran_dry`.
#[cfg(any(windows, test))]
fn playable_frames(avail_src: usize, frac: f64, step: f64, cap: usize) -> usize {
    if avail_src < 2 || cap == 0 || !step.is_finite() || step <= 0.0 {
        return 0;
    }
    let k1 = (((avail_src - 1) as f64 - frac) / step).ceil();
    let k2 = (((avail_src + 1) as f64 - frac) / step).ceil() - 1.0;
    let raw = k1.min(k2);
    if raw <= 0.0 {
        return 0;
    }
    let mut k = (raw as usize).min(cap);
    while k > 0 {
        let last_pos = frac + (k - 1) as f64 * step;
        let end_pos = frac + k as f64 * step;
        if last_pos < (avail_src - 1) as f64 - 1e-9 && end_pos < (avail_src + 1) as f64 - 1e-9 {
            break;
        }
        k -= 1;
    }
    k
}

/// Pre-computed direct write plan for one wake of push-woken WASAPI shared mode, sized before
/// calling `IAudioRenderClient::GetBuffer(plan.frames)`.
#[cfg(any(windows, test))]
struct DirectPlan {
    frames: u32,
    fade_out_frames: usize,
    audio_frames: usize,
    w: usize,
    r: usize,
    step: f64,
    held: bool,
    prime_after_fade: bool,
    start_direct: usize,
    period_src: usize,
    padding_before: u32,
}

/// Push-woken direct shared-mode scheduler driving a [`Resampler`] straight into an endpoint
/// buffer. Collapses the two-stage (`Ring` + 2-period device) buffer into one combined queue of
/// `1 period + adaptive margin`, draining pushed samples immediately when woken by `push_event`
/// or `wasapi_event`.
#[cfg(any(windows, test))]
struct DirectShared {
    resampler: Resampler,
    device_rate: u32,
    period: u32,
    buffer: u32,
    /// Producer `head` last observed so each push is measured once and `has_work` does not spin.
    last_seen_head: usize,
    /// Device frames known to remain queued after the previous wake, used to distinguish true
    /// engine starvation from a normal empty-after-exact-pull boundary.
    last_padding_after_write: u32,
}

#[cfg(any(windows, test))]
impl DirectShared {
    fn try_new(
        ring: Arc<Ring>,
        device_rate: u32,
        period: u32,
        buffer: u32,
        initial_padding: u32,
    ) -> Result<Self, String> {
        let last_seen_head = ring.tail.load(Ordering::Acquire);
        let resampler = Resampler::try_new(ring, device_rate)?;
        Ok(Self {
            resampler,
            device_rate,
            period: period.max(1),
            buffer: buffer.max(1),
            last_seen_head,
            last_padding_after_write: initial_padding,
        })
    }

    fn queue_cap(&self) -> u32 {
        direct_queue_cap(
            self.period,
            self.buffer,
            self.device_rate,
            self.resampler.margin,
        )
    }

    /// Whether `Ring` has actionable work (a new push, cutoff, restart, or pending fade-out with
    /// buffer room). Called with `SeqCst` loads right after arming `push_wake`; because `plan()`
    /// always advances `last_seen_head` to `w`, this returns `false` until the producer publishes
    /// new state, so the render thread never spins.
    #[cfg(windows)]
    fn has_work(&self, padding: u32) -> bool {
        let ring = &self.resampler.ring;
        if ring.restart_asked.load(Ordering::SeqCst) {
            return true;
        }
        let g = ring.cutoff_gen.load(Ordering::SeqCst);
        if g & 1 == 0 && g != self.resampler.cutoff_gen {
            return true;
        }
        if ring.head(Ordering::SeqCst) != self.last_seen_head {
            return true;
        }
        self.resampler.fade_out_rem > 0 && padding < self.buffer
    }

    /// Plans how many device frames to write on this wake without running dry.
    fn plan(
        &mut self,
        padding: u32,
        rem_in_period: u32,
        on_wasapi_event: bool,
        elapsed_periods: u32,
    ) -> DirectPlan {
        let ring = Arc::clone(&self.resampler.ring);
        let meters = &ring.meters;
        meters.callback_frames.store(self.period, Ordering::Relaxed);
        if ring.restart_asked.swap(false, Ordering::Acquire) {
            let pre_gen = ring.cutoff_gen.load(Ordering::Acquire) & !1;
            ring.restart();
            self.resampler.cutoff_gen = pre_gen;
            if self.resampler.primed && self.resampler.last_out != [0.0; 2] {
                self.resampler.fade_out_rem = self.resampler.fade_len;
            }
            self.resampler.frac = 0.0;
            self.resampler.reset_filter();
            self.resampler.primed = false;
            self.resampler.skip_rem = 0;
            self.resampler.dry = None;
            self.resampler.silent = 0.0;
            self.resampler.need_fade_in = true;
            self.last_seen_head = ring.tail.load(Ordering::Relaxed);
        }

        // Snapshot `(cutoff_gen, head, cutoff, keep)` under the even/odd seqlock on `cutoff_gen`.
        let mut snapshot = None;
        for _ in 0..8 {
            let g1 = ring.cutoff_gen.load(Ordering::Acquire);
            if g1 & 1 != 0 {
                std::hint::spin_loop();
                continue;
            }
            let w = ring.head(Ordering::Acquire);
            let cutoff = ring.cutoff.load(Ordering::Acquire);
            let keep = ring.keep.load(Ordering::Acquire);
            let g2 = ring.cutoff_gen.load(Ordering::Acquire);
            if g1 == g2 {
                snapshot = Some((g1, w, cutoff, keep));
                break;
            }
        }
        let Some((cutoff_gen, w, cutoff, keep)) = snapshot else {
            if self.resampler.primed && self.resampler.last_out != [0.0; 2] {
                self.resampler.fade_out_rem = self.resampler.fade_len;
            }
            self.resampler.primed = false;
            self.resampler.frac = 0.0;
            self.resampler.reset_filter();
            self.resampler.skip_rem = 0;
            self.resampler.need_fade_in = true;
            let fade_space = self.buffer.saturating_sub(padding) as usize;
            let fade_out_frames = self.resampler.fade_out_rem.min(fade_space);
            self.last_padding_after_write = padding;
            return DirectPlan {
                frames: fade_out_frames as u32,
                fade_out_frames,
                audio_frames: 0,
                w: 0,
                r: ring.tail.load(Ordering::Relaxed),
                step: self.resampler.step,
                held: false,
                prime_after_fade: false,
                start_direct: 0,
                period_src: 0,
                padding_before: padding,
            };
        };

        let mut r = ring.tail.load(Ordering::Relaxed);
        let mut tail_dirty = false;
        if cutoff_gen != self.resampler.cutoff_gen {
            let cutoff = cutoff.min(w);
            self.resampler.cutoff_gen = cutoff_gen;
            if self.resampler.primed && self.resampler.last_out != [0.0; 2] {
                self.resampler.fade_out_rem = self.resampler.fade_len;
            }
            r = r.max(cutoff);
            tail_dirty = true;
            self.resampler.frac = 0.0;
            self.resampler.reset_filter();
            self.resampler.primed = false;
            self.resampler.skip_rem = 0;
            self.resampler.dry = None;
            self.resampler.silent = 0.0;
            self.resampler.need_fade_in = true;
            meters.silent.store(0, Ordering::Relaxed);
            self.last_seen_head = self.last_seen_head.max(r);
        }

        let held = r < keep;
        let step = if held {
            self.resampler.step
        } else {
            self.resampler.step * (1.0 + self.resampler.nudge)
        };
        let period_src = ((f64::from(self.period) * step).ceil() as usize).saturating_add(1);
        self.resampler.need = period_src;

        // Detect true device starvation at engine period boundaries and accumulate dry time.
        if on_wasapi_event {
            let consumed_needed = elapsed_periods.max(1).saturating_mul(self.period);
            let device_starved = padding == 0 && self.last_padding_after_write < consumed_needed;
            if self.resampler.primed && device_starved {
                let silent_frames =
                    consumed_needed.saturating_sub(self.last_padding_after_write) as usize;
                meters.underruns.fetch_add(1, Ordering::Relaxed);
                self.resampler.margin = (self.resampler.margin + MARGIN_STEP).min(MARGIN_MAX);
                self.resampler.calm = 0;
                if w - r < 2 {
                    self.resampler.primed = false;
                    self.resampler.frac = 0.0;
                    self.resampler.reset_filter();
                    self.resampler.skip_rem = 0;
                    self.resampler.last_out = [0.0; 2];
                    self.resampler.fade_out_rem = 0;
                    self.resampler.need_fade_in = true;
                    self.resampler.dry = Some(silent_frames);
                    let prev = self.resampler.silent as u32;
                    self.resampler.silent += silent_frames as f64 * step;
                    let now = self.resampler.silent as u32;
                    meters.silent.store(now, Ordering::Relaxed);
                    meters
                        .silent_total
                        .fetch_add(now.saturating_sub(prev) as usize, Ordering::Relaxed);
                } else {
                    // Consumer preemption or just-arrived late tick while Ring already has audio:
                    // margin is already bumped; fade back in cleanly from silence without idling.
                    self.resampler.last_out = [0.0; 2];
                    self.resampler.fade_out_rem = 0;
                    self.resampler.fade_in_rem = self.resampler.fade_len;
                }
            } else if !self.resampler.primed
                && let Some(d) = &mut self.resampler.dry
            {
                let silent_frames = consumed_needed as usize;
                *d += silent_frames;
                let prev = self.resampler.silent as u32;
                self.resampler.silent += silent_frames as f64 * step;
                let now = self.resampler.silent as u32;
                meters.silent.store(now, Ordering::Relaxed);
                meters
                    .silent_total
                    .fetch_add(now.saturating_sub(prev) as usize, Ordering::Relaxed);
            }
        }
        self.last_padding_after_write = padding;

        let start_direct = period_src
            .saturating_add(self.resampler.margin)
            .saturating_add(TICK)
            .min(CAPACITY - 1);
        let mut skipped = false;
        if !held && w - r > start_direct.saturating_add(TOO_LONG) {
            meters
                .dropped
                .fetch_add(w - start_direct - r, Ordering::Relaxed);
            r = w - start_direct;
            tail_dirty = true;
            skipped = true;
            self.resampler.frac = 0.0;
            self.resampler.reset_filter();
            if self.resampler.primed {
                self.resampler.skip_from = self.resampler.last_out;
                self.resampler.skip_rem = self.resampler.fade_len;
            }
            meters.skips.fetch_add(1, Ordering::Relaxed);
            self.last_seen_head = self.last_seen_head.max(r);
        }

        // Measure total push-to-pull latency (`Ring_before + padding + rem_in_period`) once per
        // tick push so the rate controller holds `L == period + margin` across every phase.
        let new_push = w > self.last_seen_head;
        if self.resampler.primed && !held && !skipped && new_push {
            let ring_before = self.last_seen_head.saturating_sub(r);
            let device_and_phase_src =
                (f64::from(padding.saturating_add(rem_in_period)) * step).floor() as usize;
            let total_latency_src = ring_before.saturating_add(device_and_phase_src);
            self.resampler.low = self.resampler.low.min(total_latency_src);
        }
        self.last_seen_head = w;

        self.resampler.try_prime(w, r, start_direct, held, meters);

        let queue_cap = self.queue_cap();
        let avail_space = queue_cap.saturating_sub(padding) as usize;
        let mut fade_out_frames = 0usize;
        let mut audio_frames = 0usize;
        let mut prime_after_fade = false;

        if self.resampler.fade_out_rem > 0 {
            let fade_space = (self.buffer.saturating_sub(padding) as usize).max(avail_space);
            fade_out_frames = self.resampler.fade_out_rem.min(fade_space);
            let rem_space = avail_space.saturating_sub(fade_out_frames);
            if fade_out_frames == self.resampler.fade_out_rem
                && !self.resampler.primed
                && w - r >= start_direct
                && rem_space > 0
            {
                prime_after_fade = true;
                audio_frames = playable_frames(w - r, 0.0, step, rem_space);
            }
        } else if self.resampler.primed && avail_space > 0 {
            audio_frames = playable_frames(w - r, self.resampler.frac, step, avail_space);
        }

        if tail_dirty {
            ring.tail.store(r, Ordering::Release);
        }

        DirectPlan {
            frames: (fade_out_frames + audio_frames) as u32,
            fade_out_frames,
            audio_frames,
            w,
            r,
            step,
            held,
            prime_after_fade,
            start_direct,
            period_src,
            padding_before: padding,
        }
    }

    /// Emits exactly `plan.frames` device samples (using the exact linear resampler) into `put`.
    fn emit(&mut self, plan: &DirectPlan, mut put: impl FnMut([f32; 2])) {
        if plan.frames == 0 {
            return;
        }
        let ring = Arc::clone(&self.resampler.ring);
        let meters = &ring.meters;
        let target_gain = ring.gain();
        let mut r = plan.r;
        let w = plan.w;
        let step = plan.step;

        for _ in 0..plan.fade_out_frames {
            self.resampler.step_gain(target_gain);
            let s = if self.resampler.fade_out_rem > 0 {
                self.resampler.fade_out_rem -= 1;
                let k = self.resampler.fade_out_rem as f32 / self.resampler.fade_len as f32;
                [
                    self.resampler.last_out[0] * k,
                    self.resampler.last_out[1] * k,
                ]
            } else {
                self.resampler.last_out = [0.0; 2];
                [0.0; 2]
            };
            if self.resampler.fade_out_rem == 0 {
                self.resampler.last_out = [0.0; 2];
            }
            put(s);
        }

        if plan.prime_after_fade {
            self.resampler
                .try_prime(w, r, plan.start_direct, plan.held, meters);
        }

        for _ in 0..plan.audio_frames {
            self.resampler.step_gain(target_gain);
            let s = if self.resampler.primed && w - r >= 2 {
                let (a, b) = match &mut self.resampler.down_lp {
                    Some(lp) => lp.pair(&ring, r),
                    None => (ring.get(r), ring.get(r + 1)),
                };
                let t = self.resampler.frac as f32;
                self.resampler.frac += step;
                while self.resampler.frac >= 1.0 && r < w {
                    self.resampler.frac -= 1.0;
                    r += 1;
                    if let Some(lp) = &mut self.resampler.down_lp {
                        lp.advance(&ring, r, w);
                    }
                }
                let mut g = self.resampler.gain;
                if self.resampler.fade_in_rem > 0 {
                    let k =
                        1.0 - (self.resampler.fade_in_rem as f32 / self.resampler.fade_len as f32);
                    g *= k;
                    self.resampler.fade_in_rem -= 1;
                }
                let mut out = [
                    (a[0] + (b[0] - a[0]) * t) * g,
                    (a[1] + (b[1] - a[1]) * t) * g,
                ];
                if self.resampler.skip_rem > 0 {
                    let k = self.resampler.skip_rem as f32 / (self.resampler.fade_len + 1) as f32;
                    out = [
                        self.resampler.skip_from[0] * k + out[0] * (1.0 - k),
                        self.resampler.skip_from[1] * k + out[1] * (1.0 - k),
                    ];
                    self.resampler.skip_rem -= 1;
                }
                self.resampler.last_out = out;
                out
            } else {
                self.resampler.last_out = [0.0; 2];
                [0.0; 2]
            };
            put(s);
        }

        if self.resampler.primed && plan.audio_frames > 0 {
            self.resampler.calm += plan.audio_frames;
            if self.resampler.calm >= 60 * 4 * self.resampler.window {
                self.resampler.margin = (self.resampler.margin - MARGIN_STEP).max(MARGIN);
                self.resampler.calm = 0;
            }
            self.resampler.window_left =
                self.resampler.window_left.saturating_sub(plan.audio_frames);
            if self.resampler.window_left == 0 {
                self.resampler.need = plan.period_src;
                self.resampler.adjust();
            }
        }

        ring.tail.store(r, Ordering::Release);
        self.last_padding_after_write = plan.padding_before.saturating_add(plan.frames);
    }
}

/// What the output's thread and the player share: the options to play by and the requests to
/// look at the devices again or to stop.
struct Control {
    options: Mutex<OutputOptions>,
    /// The options changed or the system's devices did: the thread looks at whether the
    /// device it plays on is still the one it should.
    recheck: AtomicBool,
    /// The device failed, as a backend reported it from another thread (cpal's error callback).
    lost: AtomicBool,
    /// Recoverable backend stream errors (xrun, device-changed, realtime-denied) counted on the
    /// audio callback thread and logged from the owner thread so callbacks never block on stderr.
    recoverable_errors: AtomicU32,
    /// Fatal backend stream errors counted on the audio callback thread and logged on the owner.
    fatal_errors: AtomicU32,
    stop: AtomicBool,
    /// Set by the output worker thread on exit (normal return or unwind) so callers can detect a
    /// dead worker even after [`OPEN_WAIT`] timed out.
    exited: AtomicBool,
    /// When the worker control was created, for the external ASIO playback-progress deadline.
    #[cfg(any(windows, test))]
    started_at: Instant,
    /// Bounded startup deadline enforced by [`Output::alive`] outside the ASIO STA thread before
    /// the first real audio callback is seen.
    #[cfg(any(windows, test))]
    asio_startup_deadline: Duration,
    /// Bounded post-playback callback-stall deadline in milliseconds (`>= max(5 s, 2 * internal
    /// stall timeout)`) enforced by [`Output::alive`] outside the ASIO STA thread after playback
    /// has started.
    #[cfg(any(windows, test))]
    asio_stall_deadline_ms: AtomicU64,
    /// Set by the ASIO audio callback (`render_buffer`) or pump loop once at least one real audio
    /// callback has executed for this worker.
    #[cfg(any(windows, test))]
    asio_first_callback_seen: AtomicBool,
    /// Monotonic milliseconds since `started_at` when the most recent ASIO audio callback was
    /// observed (updated lock-free by `render_buffer` and `run_pump_with`).
    #[cfg(any(windows, test))]
    asio_last_callback_ms: AtomicU64,
    /// Set `true` only while this worker actually owns the global ASIO callback slot (`SLOT`),
    /// so a waiting opener that never acquired the slot cannot poison an active session's slot.
    #[cfg(any(windows, test))]
    #[cfg_attr(not(test), allow(dead_code))]
    owns_asio_slot: AtomicBool,
    /// Set once the external progress watchdog abandons a wedged ASIO worker so [`Output::alive`]
    /// remains `false` and poisons/logs at most once.
    #[cfg(any(windows, test))]
    asio_progress_timed_out: AtomicBool,
    /// Set by the Windows ASIO worker when delayed startup failure, sustained callback stall,
    /// pre-playback reset loop, progress timeout, or slot poisoning forced fallback to WASAPI.
    #[cfg(any(windows, test))]
    asio_fallback: AtomicBool,
    /// Devices opened, the first included.
    opened: AtomicU32,
    /// A test's stand-in for a device that goes away.
    #[cfg(test)]
    fail: AtomicBool,
}

impl Control {
    fn new(options: OutputOptions) -> Control {
        #[cfg(any(windows, test))]
        {
            Self::with_asio_deadlines(options, ASIO_STARTUP_DEADLINE, ASIO_STALL_DEADLINE)
        }
        #[cfg(not(any(windows, test)))]
        {
            Control {
                options: Mutex::new(options),
                recheck: AtomicBool::new(false),
                lost: AtomicBool::new(false),
                recoverable_errors: AtomicU32::new(0),
                fatal_errors: AtomicU32::new(0),
                stop: AtomicBool::new(false),
                exited: AtomicBool::new(false),
                opened: AtomicU32::new(0),
            }
        }
    }

    #[cfg(test)]
    fn with_asio_deadline(options: OutputOptions, asio_startup_deadline: Duration) -> Control {
        Self::with_asio_deadlines(options, asio_startup_deadline, ASIO_STALL_DEADLINE)
    }

    #[cfg(any(windows, test))]
    fn with_asio_deadlines(
        options: OutputOptions,
        asio_startup_deadline: Duration,
        asio_stall_deadline: Duration,
    ) -> Control {
        let stall_ms = u64::try_from(asio_stall_deadline.as_millis()).unwrap_or(u64::MAX);
        Control {
            options: Mutex::new(options),
            recheck: AtomicBool::new(false),
            lost: AtomicBool::new(false),
            recoverable_errors: AtomicU32::new(0),
            fatal_errors: AtomicU32::new(0),
            stop: AtomicBool::new(false),
            exited: AtomicBool::new(false),
            started_at: Instant::now(),
            asio_startup_deadline,
            asio_stall_deadline_ms: AtomicU64::new(stall_ms),
            asio_first_callback_seen: AtomicBool::new(false),
            asio_last_callback_ms: AtomicU64::new(0),
            owns_asio_slot: AtomicBool::new(false),
            asio_progress_timed_out: AtomicBool::new(false),
            asio_fallback: AtomicBool::new(false),
            opened: AtomicU32::new(0),
            #[cfg(test)]
            fail: AtomicBool::new(false),
        }
    }

    /// Records lock-free progress from an ASIO audio callback (`render_buffer` or `run_pump_with`).
    #[cfg(any(windows, test))]
    fn record_asio_callback(&self) {
        let now_ms = u64::try_from(self.started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.asio_last_callback_ms.store(now_ms, Ordering::Release);
        if !self.asio_first_callback_seen.load(Ordering::Relaxed) {
            self.asio_first_callback_seen.store(true, Ordering::Release);
        }
    }

    /// External ASIO playback-progress deadline check run by [`Output::alive`] outside the vendor
    /// STA thread. Returns `false` if an active ASIO output has not transitioned in-thread to
    /// WASAPI and either has not delivered its first audio callback before
    /// `self.asio_startup_deadline` or has stalled after playback started for at least
    /// `self.asio_stall_deadline_ms`.
    #[cfg(any(windows, test))]
    fn check_asio_progress_deadline(&self, asio_active: bool) -> bool {
        if !asio_active {
            return true;
        }
        if self.asio_progress_timed_out.load(Ordering::Acquire) {
            return false;
        }
        if self.asio_fallback.load(Ordering::Acquire) {
            return true;
        }
        let first_seen = self.asio_first_callback_seen.load(Ordering::Acquire);
        let timed_out = if !first_seen {
            self.started_at.elapsed() >= self.asio_startup_deadline
        } else {
            let last_ms = self.asio_last_callback_ms.load(Ordering::Acquire);
            let now_ms = u64::try_from(self.started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
            let stall_ms = self.asio_stall_deadline_ms.load(Ordering::Acquire);
            now_ms.saturating_sub(last_ms) >= stall_ms
        };
        if !timed_out {
            return true;
        }
        if !self.asio_progress_timed_out.swap(true, Ordering::AcqRel) {
            self.asio_fallback.store(true, Ordering::Release);
            self.stop.store(true, Ordering::Release);
            // Leave global ASIO slot poisoning strictly to the owning `AsioSession::teardown`
            // under `ASIO_OWNER_LOCK` so an external watchdog can never race past teardown and
            // poison a replacement session; recovery checks `Output::fell_back_from_asio()` and
            // opens WASAPI directly on a fresh `Ring`.
            if !first_seen {
                eprintln!(
                    "sound: ASIO worker delivered no audio callbacks within {:.1} s; falling back to WASAPI",
                    self.asio_startup_deadline.as_secs_f64()
                );
            } else {
                let stall_secs =
                    self.asio_stall_deadline_ms.load(Ordering::Acquire) as f64 / 1000.0;
                eprintln!(
                    "sound: ASIO worker delivered no audio callbacks for {:.1} s; falling back to WASAPI",
                    stall_secs
                );
            }
        }
        false
    }

    fn options(&self) -> OutputOptions {
        self.options
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Returns whether the configured device target differs from `(current_name, pinned)` without
    /// cloning `OutputOptions` on every 20 ms poll tick. When the open stream is default-following
    /// (`!pinned`), polling stays active even if the user later pinned `current_name` explicitly
    /// (since CoreAudio builds default-following vs pinned streams differently).
    fn wants_device_poll(&self, current_name: &str, pinned: bool) -> bool {
        let opts = self.options.lock().unwrap_or_else(|e| e.into_inner());
        !pinned || opts.device.as_deref() != Some(current_name)
    }

    fn stopping(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Waits up to `most`, or until asked to look at the devices again or to stop.
    fn idle(&self, most: Duration) {
        let until = Instant::now() + most;
        while Instant::now() < until && !self.stopping() && !self.recheck.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// A test's device going away: the backend takes it as the device failing.
    #[cfg(test)]
    fn failed(&self) -> bool {
        self.fail.swap(false, Ordering::Relaxed)
    }
}

/// What a device was opened as, for the log.
struct Info {
    rate: u32,
    /// Its callback's size in device samples, where fixed.
    buffer: Option<u32>,
    describe: String,
}

/// What an output worker reports on its first attempt to open a device.
enum First {
    /// Opened a device immediately.
    Opened(Info),
    /// Initial open failed recoverably, and this final backend keeps retrying in the background
    /// until a device becomes available.
    Retrying(String),
    /// Backend failed and its worker is exiting so the caller can try another backend or return
    /// an error.
    Failed(String),
}

/// First-attempt startup outcome returned by [`Player::spawn`].
enum FirstState {
    Opened(Info),
    Retrying(String),
    TimedOut,
}

/// The output's thread started, with its first device outcome, or why it couldn't open one.
type Started = Result<(Player, FirstState), String>;

/// The output's thread, which keeps a device playing the ring; dropping it stops the thread
/// and lets the device go.
struct Player {
    control: Arc<Control>,
    thread: Option<JoinHandle<()>>,
}

impl Player {
    /// Starts `run` on the output's thread and waits up to [`OPEN_WAIT`] for its first device:
    /// `run` sends what it opened, whether it is retrying, or why it couldn't, once
    /// ([`first_device`] / [`first_device_retrying`]). No answer by then is [`FirstState::TimedOut`]:
    /// the thread goes on, and plays once the device answers.
    fn spawn(
        control: &Arc<Control>,
        run: impl FnOnce(mpsc::Sender<First>) + Send + 'static,
    ) -> Started {
        struct ExitedGuard(Arc<Control>);
        impl Drop for ExitedGuard {
            fn drop(&mut self) {
                self.0.exited.store(true, Ordering::Release);
            }
        }
        let (tx, rx) = mpsc::channel();
        let exit_ctl = Arc::clone(control);
        let thread = std::thread::Builder::new()
            .name("audio-out".into())
            .spawn(move || {
                let _exited = ExitedGuard(exit_ctl);
                run(tx);
            })
            .map_err(|e| format!("the audio thread: {e}"))?;
        let mut player = Player {
            control: control.clone(),
            thread: Some(thread),
        };
        match rx.recv_timeout(OPEN_WAIT) {
            Ok(First::Opened(info)) => Ok((player, FirstState::Opened(info))),
            Ok(First::Retrying(reason)) => Ok((player, FirstState::Retrying(reason))),
            Ok(First::Failed(e)) => {
                player.close();
                Err(e)
            }
            Err(mpsc::RecvTimeoutError::Timeout) => Ok((player, FirstState::TimedOut)),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                player.close();
                Err("the audio thread stopped".into())
            }
        }
    }

    /// Stops the thread and waits for it to end: up to [`CLOSE_WAIT`] once a device has opened,
    /// not at all before (the thread is still in the backend's first open). Returns `true` iff the
    /// worker thread exited cleanly (no lingering consumer holds its `Arc<Ring>`).
    fn close(&mut self) -> bool {
        self.close_within(CLOSE_WAIT)
    }

    fn close_within(&mut self, max_wait: Duration) -> bool {
        self.control.stop.store(true, Ordering::Relaxed);
        let Some(t) = self.thread.take() else {
            return true;
        };
        let most = if self.control.opened.load(Ordering::Relaxed) > 0 {
            max_wait
        } else {
            Duration::ZERO
        };
        let until = Instant::now() + most;
        while !t.is_finished() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        if t.is_finished() {
            let _ = t.join();
            true
        } else {
            false
        }
    }
}

/// Closes `old_player` and always allocates and installs a fresh `Arc<Ring>` in `ring_slot` for
/// the replacement backend consumer. Even when the old worker thread joins within `close_wait`,
/// a poisoned ASIO teardown may have intentionally leaked a `RenderState` (and its `Arc<Ring>`)
/// to a hung callback thread, so never reuse the previous `Ring` across backend switches.
#[cfg(any(windows, test))]
fn switch_backend_ring(
    ring_slot: &Mutex<Arc<Ring>>,
    old_player: &mut Player,
    close_wait: Duration,
) -> Arc<Ring> {
    let _ = old_player.close_within(close_wait);
    let mut cur = ring_slot.lock().unwrap_or_else(|e| e.into_inner());
    let fresh = Ring::fresh_replacement(&cur);
    *cur = fresh.clone();
    fresh
}

/// The output's thread's first device, or why it couldn't open one, to the opener, once. An
/// opener that stopped waiting ([`OPEN_WAIT`]) is gone: then the log says what came (unless the
/// output was let go meanwhile), and a device that opened plays the newest samples
/// ([`Ring::ask_restart`]). Returns `true` when the opener was still waiting and received the
/// answer.
fn first_device(
    tx: mpsc::Sender<First>,
    ring: &Ring,
    control: &Control,
    first: Result<Info, String>,
) -> bool {
    let msg = match first {
        Ok(info) => First::Opened(info),
        Err(e) => First::Failed(e),
    };
    match tx.send(msg) {
        Ok(()) => true,
        Err(_) if control.stopping() => false,
        Err(mpsc::SendError(First::Opened(info))) => {
            ring.ask_restart();
            eprintln!(
                "sound: the output device answered late: {} Hz, {}",
                info.rate, info.describe
            );
            false
        }
        Err(mpsc::SendError(First::Failed(e))) => {
            eprintln!("no sound: {e}");
            false
        }
        Err(mpsc::SendError(First::Retrying(_))) => unreachable!(),
    }
}

/// Reports a recoverable initial open failure from the final backend while keeping its worker
/// alive to retry as devices change.
fn first_device_retrying(tx: mpsc::Sender<First>, control: &Control, reason: String) {
    match tx.send(First::Retrying(reason)) {
        Ok(()) => {}
        Err(_) if control.stopping() => {}
        Err(mpsc::SendError(First::Retrying(e))) => {
            eprintln!("sound: no output ({e}); trying again as the devices change");
        }
        Err(_) => unreachable!(),
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(windows)]
struct ActiveBackend {
    asio: bool,
    last_options: OutputOptions,
    control: Arc<Control>,
    player: Player,
}

/// The audio output: push each tick's samples.
pub struct Output {
    ring: Mutex<Arc<Ring>>,
    #[cfg(windows)]
    backend: Mutex<ActiveBackend>,
    #[cfg(not(windows))]
    control: Arc<Control>,
    #[cfg(not(windows))]
    _player: Player,
    #[cfg(all(not(windows), test))]
    asio_active: bool,
    /// The first device's rate, its callback's size in samples where fixed, and what plays
    /// them, for the log (the thread logs each device it opens after it).
    pub rate: u32,
    pub buffer: Option<u32>,
    pub describe: String,
    /// The first device hadn't answered in [`OPEN_WAIT`]: nothing plays until it does (the
    /// thread logs it then), and `rate`, `buffer` and `describe` say only that.
    pub waiting: bool,
}

impl Output {
    /// Opens the default output device, shared.
    pub fn open() -> Result<Output, String> {
        Output::open_with(OutputOptions::default())
    }

    /// Opens the output device the options name (else the default), and keeps one playing
    /// until it's dropped.
    /// A device that hasn't answered in [`OPEN_WAIT`] is no error: the output plays nothing
    /// until it does ([`Output::waiting`]); on Windows, if ASIO is requested and fails to open,
    /// it falls back to WASAPI, and if WASAPI fails fatally before opening a device, its worker
    /// falls back to cpal.
    pub fn open_with(options: OutputOptions) -> Result<Output, String> {
        let ring = Arc::new(Ring::new());
        #[cfg(windows)]
        {
            let (actual_asio, control, player, info) =
                Self::spawn_windows_backend(&ring, &options)?;
            Ok(Output::with_windows(
                ring,
                control,
                player,
                info,
                actual_asio,
                options,
            ))
        }
        #[cfg(not(windows))]
        {
            let mut opts = options;
            if opts.asio {
                eprintln!("sound: ASIO is Windows only; using default backend");
                opts.asio = false;
            } else if opts.exclusive {
                eprintln!("sound: exclusive mode is Windows only; sharing the device");
            }
            Output::open_by(opts, ring, spawn_cpal)
        }
    }

    #[cfg(windows)]
    fn spawn_windows_backend(
        ring: &Arc<Ring>,
        options: &OutputOptions,
    ) -> Result<(bool, Arc<Control>, Player, FirstState), String> {
        if options.asio {
            let control = Arc::new(Control::new(options.clone()));
            match asio::spawn(ring, &control) {
                Ok((player, info)) => return Ok((true, control, player, info)),
                Err(e) => eprintln!("sound: ASIO: {e}; falling back to WASAPI"),
            }
        }
        let mut wasapi_opts = options.clone();
        wasapi_opts.asio = false;
        let control = Arc::new(Control::new(wasapi_opts.clone()));
        match wasapi::spawn(ring, &control) {
            Ok((player, info)) => Ok((false, control, player, info)),
            Err(e) => {
                eprintln!("sound: WASAPI: {e}; trying cpal");
                let control = Arc::new(Control::new(wasapi_opts));
                let (player, info) = spawn_cpal(ring, &control)?;
                Ok((false, control, player, info))
            }
        }
    }

    /// The output on the device `spawn`'s thread opens.
    #[allow(dead_code)]
    fn open_by(
        options: OutputOptions,
        ring: Arc<Ring>,
        spawn: impl FnOnce(&Arc<Ring>, &Arc<Control>) -> Started,
    ) -> Result<Output, String> {
        let control = Arc::new(Control::new(options.clone()));
        Self::open_by_with_control(options, ring, control, spawn)
    }

    #[allow(dead_code)]
    fn open_by_with_control(
        #[cfg_attr(not(any(windows, test)), allow(unused_variables))] options: OutputOptions,
        ring: Arc<Ring>,
        control: Arc<Control>,
        spawn: impl FnOnce(&Arc<Ring>, &Arc<Control>) -> Started,
    ) -> Result<Output, String> {
        let (player, info) = spawn(&ring, &control)?;
        #[cfg(windows)]
        {
            Ok(Output::with_windows(
                ring,
                control,
                player,
                info,
                options.asio,
                options,
            ))
        }
        #[cfg(not(windows))]
        {
            #[cfg(test)]
            let asio_active = options.asio;
            Ok(Output::with(
                ring,
                control,
                player,
                info,
                #[cfg(test)]
                asio_active,
            ))
        }
    }

    #[cfg(windows)]
    fn with_windows(
        ring: Arc<Ring>,
        control: Arc<Control>,
        player: Player,
        first: FirstState,
        asio: bool,
        last_options: OutputOptions,
    ) -> Output {
        let (rate, buffer, describe, waiting) = Self::first_fields(first);
        let backend = Mutex::new(ActiveBackend {
            asio,
            last_options,
            control: control.clone(),
            player,
        });
        Output {
            ring: Mutex::new(ring),
            backend,
            rate,
            buffer,
            describe,
            waiting,
        }
    }

    /// The output playing on `player`'s thread, with its first startup outcome.
    #[cfg(not(windows))]
    fn with(
        ring: Arc<Ring>,
        control: Arc<Control>,
        player: Player,
        first: FirstState,
        #[cfg(test)] asio_active: bool,
    ) -> Output {
        let (rate, buffer, describe, waiting) = Self::first_fields(first);
        Output {
            ring: Mutex::new(ring),
            control,
            _player: player,
            #[cfg(test)]
            asio_active,
            rate,
            buffer,
            describe,
            waiting,
        }
    }

    #[inline]
    fn ring_arc(&self) -> Arc<Ring> {
        self.ring.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    #[inline]
    fn ring_mut(&mut self) -> &Arc<Ring> {
        self.ring.get_mut().unwrap_or_else(|e| e.into_inner())
    }

    fn first_fields(first: FirstState) -> (u32, Option<u32>, String, bool) {
        match first {
            FirstState::Opened(info) => (info.rate, info.buffer, info.describe, false),
            FirstState::Retrying(reason) => (
                0,
                None,
                format!("no output ({reason}); trying again as the devices change"),
                true,
            ),
            FirstState::TimedOut => (
                0,
                None,
                format!(
                    "no device yet: it didn't answer in {:.1} s",
                    OPEN_WAIT.as_secs_f64()
                ),
                true,
            ),
        }
    }

    /// Queues 32 kHz stereo samples; never waits (what doesn't fit is dropped). Takes `&mut self`
    /// so the borrow checker enforces the SPSC ring's single-producer invariant.
    pub fn push(&mut self, samples: &[[i16; 2]]) -> usize {
        self.ring_mut().push(samples, false)
    }

    /// Queues a long tick's samples (a scene's load: more than a tick of Melee's time), which
    /// play whole however long they last, never dropped as a stall's catch-up: the player waits
    /// their length before its next tick. Returns how many samples fit in the ring.
    pub fn push_long(&mut self, samples: &[[i16; 2]]) -> usize {
        self.ring_mut().push(samples, true)
    }

    /// Publishes buffered handoff samples only if the output's restart generation still equals
    /// `expected_restarts`; returns `None` without advancing `head` if a device restart raced
    /// with the write.
    pub fn push_for_restart(
        &mut self,
        samples: &[[i16; 2]],
        whole: bool,
        expected_restarts: u64,
    ) -> Option<usize> {
        self.ring_mut()
            .push_for_restart(samples, whole, expected_restarts)
    }

    /// Whether [`Output::discard_queued`] is still waiting for the audio callback to free
    /// abandoned pre-cutoff ring slots.
    pub fn has_pending_discard(&self) -> bool {
        self.ring_arc().has_pending_discard()
    }

    /// Wrapping restart generation incremented each time the output device restarts its ring to
    /// play only the newest samples (device switch or slow first open).
    pub fn restarts(&self) -> u64 {
        self.ring_arc().restarts()
    }

    /// What the output has measured.
    pub fn stats(&self) -> OutputStats {
        self.ring_arc().stats()
    }

    /// Cumulative silence played after underruns since the output started.
    pub fn silent_total(&self) -> Duration {
        self.ring_arc().silent_total()
    }

    /// Discards samples currently queued in the ring (e.g. on replay handoff or timeline seek)
    /// without dropping any new samples pushed after this call.
    pub fn discard_queued(&mut self) {
        self.ring_mut().discard_queued();
    }

    /// Plays every sample from now on multiplied by `gain`, 0 to 1 (1 plays the mix as it is,
    /// 0 is silence). Non-finite values are ignored.
    pub fn set_volume(&self, gain: f32) {
        self.ring_arc().set_gain(gain);
    }

    /// Plays by `options` from now on: the device is opened again if they change which device
    /// it should be or how it's opened.
    pub fn configure(&self, options: &OutputOptions) {
        #[cfg(windows)]
        {
            let mut slot = self.backend.lock().unwrap_or_else(|e| e.into_inner());
            if slot.last_options == *options {
                return;
            }
            slot.last_options = options.clone();
            let backend_switched = options.asio != slot.asio
                || (options.asio && slot.control.asio_fallback.load(Ordering::Acquire));
            if backend_switched {
                let target_ring = switch_backend_ring(&self.ring, &mut slot.player, CLOSE_WAIT);
                match Self::spawn_windows_backend(&target_ring, options) {
                    Ok((actual_asio, control, player, first)) => {
                        if let FirstState::Opened(info) = first {
                            eprintln!("sound: now {} Hz, {}", info.rate, info.describe);
                        }
                        slot.asio = actual_asio;
                        slot.control = control;
                        slot.player = player;
                    }
                    Err(e) => {
                        eprintln!("sound: switching audio backend failed: {e}");
                    }
                }
                return;
            }
            let mut o = slot
                .control
                .options
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if *o != *options {
                *o = options.clone();
                slot.control.recheck.store(true, Ordering::Release);
            }
        }
        #[cfg(not(windows))]
        {
            let mut o = self
                .control
                .options
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if *o != *options {
                *o = options.clone();
                self.control.recheck.store(true, Ordering::Release);
            }
        }
    }

    /// How many devices the output has opened, the first included.
    pub fn opened(&self) -> u32 {
        #[cfg(windows)]
        {
            self.backend
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .control
                .opened
                .load(Ordering::Relaxed)
        }
        #[cfg(not(windows))]
        {
            self.control.opened.load(Ordering::Relaxed)
        }
    }

    /// Whether the output's worker thread is still alive. Returns `false` if the worker exited
    /// unexpectedly or panicked after [`OPEN_WAIT`] timed out, or if an active ASIO output failed
    /// to deliver its first real audio callback within [`ASIO_STARTUP_DEADLINE`] or stalled past
    /// its post-playback callback deadline.
    pub fn alive(&self) -> bool {
        #[cfg(windows)]
        {
            let slot = self.backend.lock().unwrap_or_else(|e| e.into_inner());
            if slot.control.exited.load(Ordering::Acquire) {
                return false;
            }
            slot.control.check_asio_progress_deadline(slot.asio)
        }
        #[cfg(not(windows))]
        {
            if self.control.exited.load(Ordering::Acquire) {
                return false;
            }
            #[cfg(test)]
            if !self.control.check_asio_progress_deadline(self.asio_active) {
                return false;
            }
            true
        }
    }

    /// Whether this output's ASIO backend hit its external progress watchdog or fell back to
    /// WASAPI, so caller recovery should open WASAPI directly on a fresh `Ring` rather than
    /// retrying the same ASIO driver.
    pub fn fell_back_from_asio(&self) -> bool {
        #[cfg(windows)]
        {
            let slot = self.backend.lock().unwrap_or_else(|e| e.into_inner());
            slot.control.asio_progress_timed_out.load(Ordering::Acquire)
                || slot.control.asio_fallback.load(Ordering::Acquire)
        }
        #[cfg(all(not(windows), test))]
        {
            self.control.asio_progress_timed_out.load(Ordering::Acquire)
                || self.control.asio_fallback.load(Ordering::Acquire)
        }
        #[cfg(all(not(windows), not(test)))]
        {
            false
        }
    }

    #[cfg(test)]
    fn active_control(&self) -> Arc<Control> {
        #[cfg(windows)]
        {
            self.backend
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .control
                .clone()
        }
        #[cfg(not(windows))]
        {
            self.control.clone()
        }
    }
}

/// An output with no device, whose callback the caller runs: the ring and the resampler as the
/// device's thread runs them, for checking what a player's pushes play (its tests).
pub struct Simulated {
    ring: Arc<Ring>,
    resampler: Resampler,
}

impl Simulated {
    /// An output whose device plays at `device_rate`.
    pub fn new(device_rate: u32) -> Simulated {
        let ring = Arc::new(Ring::new());
        Simulated {
            resampler: Resampler::new(ring.clone(), device_rate),
            ring,
        }
    }

    /// As [`Output::push`]. Requires `&mut self` to preserve the SPSC ring's single-producer
    /// invariant.
    pub fn push(&mut self, samples: &[[i16; 2]]) {
        self.ring.push(samples, false);
    }

    /// As [`Output::push_long`]. Requires `&mut self` to preserve the SPSC ring's single-producer
    /// invariant.
    pub fn push_long(&mut self, samples: &[[i16; 2]]) {
        self.ring.push(samples, true);
    }

    /// The device's callback, for `frames` device samples, each handed to `put`.
    pub fn fill(&mut self, frames: usize, put: impl FnMut([f32; 2])) {
        self.resampler.fill(frames, put);
    }

    /// The samples pushed and the samples played or dropped so far.
    pub fn pushed(&self) -> usize {
        self.ring.head(Ordering::Relaxed)
    }

    pub fn taken(&self) -> usize {
        self.ring.tail.load(Ordering::Relaxed)
    }

    /// The samples dropped as a stall's backlog, and those pushed with no room for them.
    pub fn dropped(&self) -> usize {
        self.ring.meters.dropped.load(Ordering::Relaxed)
    }

    pub fn overflowed(&self) -> usize {
        self.ring.meters.overflowed.load(Ordering::Relaxed)
    }

    /// As [`Output::stats`].
    pub fn stats(&self) -> OutputStats {
        self.ring.stats()
    }

    /// As [`Output::silent_total`].
    pub fn silent_total(&self) -> Duration {
        self.ring.silent_total()
    }
}

/// The output's thread through cpal: it keeps the device the options name (else the default)
/// playing, opening one again when its stream fails, the options change, or, following the
/// default, the system's default changes (cpal tells of none, so it looks every second).
fn spawn_cpal(ring: &Arc<Ring>, control: &Arc<Control>) -> Started {
    let (ring, ctl) = (ring.clone(), control.clone());
    Player::spawn(control, move |tx| {
        run_cpal(&ring, &ctl, Some(tx));
    })
}

/// Runs the cpal keep-alive loop on the current worker thread. When `first` is `None` (e.g.,
/// late in-thread fallback from WASAPI after [`OPEN_WAIT`] timed out), the first opened stream
/// restarts the ring so stale queued PCM is discarded and logs like a device switch.
fn run_cpal(ring: &Arc<Ring>, ctl: &Arc<Control>, mut first: Option<mpsc::Sender<First>>) {
    let host = cpal::default_host();
    let mut said = false;
    while !ctl.stopping() {
        ctl.recheck.store(false, Ordering::Relaxed);
        ctl.lost.store(false, Ordering::Relaxed);
        let options = ctl.options();
        let reopen = first.is_none();
        let opened = cpal_device(&host, &options).and_then(|(device, name, id, pinned)| {
            open_cpal(&device, ring, ctl, reopen).map(|o| (o, name, id, pinned))
        });
        match opened {
            Ok(((stream, rate, buffer), name, id, pinned)) => {
                said = false;
                ctl.opened.fetch_add(1, Ordering::Relaxed);
                let info = Info {
                    rate,
                    buffer,
                    describe: format!(
                        "cpal, shared, {}, on {name}",
                        buffer.map_or("the device's buffer".into(), |n| format!(
                            "{n}-sample buffers"
                        ))
                    ),
                };
                match first.take() {
                    Some(tx) => {
                        let _ = first_device(tx, ring, ctl, Ok(info));
                    }
                    None => eprintln!("sound: now {} Hz, {}", info.rate, info.describe),
                }
                let mut looked = Instant::now();
                loop {
                    std::thread::sleep(Duration::from_millis(20));
                    if ctl.stopping() {
                        break;
                    }
                    let rec = ctl.recoverable_errors.swap(0, Ordering::Relaxed);
                    if rec > 0 {
                        eprintln!("audio output: {rec} recoverable stream error(s)");
                    }
                    let fatal = ctl.fatal_errors.swap(0, Ordering::Relaxed);
                    if fatal > 0 {
                        eprintln!("audio output: {fatal} stream error(s)");
                    }
                    #[cfg(test)]
                    if ctl.failed() {
                        ctl.lost.store(true, Ordering::Relaxed);
                    }
                    if ctl.lost.load(Ordering::Relaxed) {
                        eprintln!("sound: the device stopped; opening the output again");
                        break;
                    }
                    let recheck = ctl.recheck.swap(false, Ordering::AcqRel);
                    let look = recheck
                        || (looked.elapsed() >= Duration::from_secs(1)
                            && ctl.wants_device_poll(&name, pinned));
                    if look {
                        looked = Instant::now();
                        let opts = ctl.options();
                        let same = match cpal_device(&host, &opts) {
                            Ok((_, wanted_name, wanted_id, wanted_pinned)) => {
                                // On macOS, CoreAudio's default-following AudioUnit reroutes in
                                // place when the system default output changes; avoid tearing down
                                // and discarding queued PCM when both current and wanted streams
                                // are default-following.
                                if cfg!(target_os = "macos") && !pinned && !wanted_pinned {
                                    true
                                } else {
                                    wanted_pinned == pinned
                                        && match (&id, &wanted_id) {
                                            (Some(a), Some(b)) => a == b,
                                            _ => wanted_name == name,
                                        }
                                }
                            }
                            Err(_) => false,
                        };
                        if !same {
                            break;
                        }
                    }
                }
                drop(stream);
            }
            Err(e) => {
                if let Some(tx) = first.take() {
                    first_device_retrying(tx, ctl, e);
                    said = true;
                    ctl.idle(Duration::from_secs(1));
                    continue;
                }
                if !said {
                    eprintln!("sound: no output ({e}); trying again as the devices change");
                    said = true;
                }
                ctl.idle(Duration::from_secs(1));
            }
        }
    }
}

/// The device `options` name while it's there, else the default, its name, its stable ID when
/// the backend provides one, and whether the device was explicitly pinned (`true`) vs resolved
/// via `default_output_device()` (`false`, which on macOS CoreAudio follows system default changes).
fn cpal_device(
    host: &cpal::Host,
    options: &OutputOptions,
) -> Result<(cpal::Device, String, Option<cpal::DeviceId>, bool), String> {
    if let Some(want) = &options.device
        && let Ok(mut all) = host.output_devices()
        && let Some(d) = all.find(|d| device_name(d).as_deref() == Some(want.as_str()))
    {
        let id = d.id().ok();
        return Ok((d, want.clone(), id, true));
    }
    let d = host
        .default_output_device()
        .ok_or("no audio output device")?;
    let id = d.id().ok();
    let name = device_name(&d).unwrap_or_else(|| "the default device".to_owned());
    Ok((d, name, id, false))
}

/// Ordered `cpal::BufferSize::Fixed` candidates for Linux PipeWire/ALSA, macOS CoreAudio, and
/// Windows fallback: put the proven 5 ms target (`sample_rate / 200`) first, followed by its
/// next power-of-two quantum (~5.3–5.8 ms for backends requiring power-of-two periods) and a
/// smaller power-of-two quantum (~2.7 ms), clamped to the device's advertised `[min, max]` range
/// and deduplicated.
fn cpal_buffer_candidates(sample_rate: u32, supported: &cpal::SupportedBufferSize) -> Vec<u32> {
    let cpal::SupportedBufferSize::Range { min, max } = *supported else {
        return Vec::new();
    };
    let safe_5ms = (sample_rate / 200).max(1);
    let pow2_5ms = safe_5ms.next_power_of_two();
    let low_latency = (sample_rate / 375).max(1).next_power_of_two();
    let mut out = Vec::with_capacity(3);
    for want in [safe_5ms, pow2_5ms, low_latency] {
        let clamped = want.clamp(min, max);
        if !out.contains(&clamped) {
            out.push(clamped);
        }
    }
    out
}

/// Tries each `Fixed(n)` buffer candidate in order and then `Default`, running `play` inside the
/// candidate loop and dropping any stream whose `play` fails before trying the next candidate.
fn open_cpal_with_candidates<S>(
    candidates: &[u32],
    stopping: impl Fn() -> bool,
    mut on_before_play: impl FnMut(),
    mut build: impl FnMut(cpal::BufferSize) -> Result<S, String>,
    mut play: impl FnMut(&S) -> Result<(), String>,
) -> Result<(S, Option<u32>), String> {
    let mut last_err = None;
    for (buf_size, chosen) in candidates
        .iter()
        .copied()
        .map(|n| (cpal::BufferSize::Fixed(n), Some(n)))
        .chain(std::iter::once((cpal::BufferSize::Default, None)))
    {
        if stopping() {
            return Err("stopping".into());
        }
        let stream = match build(buf_size) {
            Ok(s) => s,
            Err(e) => {
                last_err = Some(e);
                continue;
            }
        };
        if stopping() {
            drop(stream);
            return Err("stopping".into());
        }
        on_before_play();
        match play(&stream) {
            Ok(()) => return Ok((stream, chosen)),
            Err(e) => {
                drop(stream);
                last_err = Some(format!("starting the audio stream: {e}"));
            }
        }
    }
    Err(last_err.unwrap_or_else(|| "opening the audio stream failed".into()))
}

/// A device through cpal, shared, requesting a 5 ms buffer first (falling back to power-of-two
/// candidates, then the device's default).
fn open_cpal(
    device: &cpal::Device,
    ring: &Arc<Ring>,
    control: &Arc<Control>,
    reopen: bool,
) -> Result<(cpal::Stream, u32, Option<u32>), String> {
    let supported = device
        .default_output_config()
        .map_err(|e| format!("the audio device's configuration: {e}"))?;
    let supported = if cpal_format_supported(supported.sample_format()) {
        supported
    } else {
        device
            .supported_output_configs()
            .ok()
            .and_then(|configs| {
                configs
                    .filter(|c| cpal_format_supported(c.sample_format()))
                    .map(|c| c.with_max_sample_rate())
                    .next()
            })
            .ok_or_else(|| {
                format!(
                    "the audio device advertises no supported sample format (default {:?})",
                    supported.sample_format()
                )
            })?
    };
    let mut config = supported.config();
    if config.sample_rate == 0 || config.channels == 0 {
        return Err(format!(
            "the audio device reported invalid geometry ({} Hz, {} channels)",
            config.sample_rate, config.channels
        ));
    }
    let format = supported.sample_format();
    let sample_rate = config.sample_rate;
    let candidates = cpal_buffer_candidates(sample_rate, supported.buffer_size());
    let (stream, buffer) = open_cpal_with_candidates(
        &candidates,
        || control.stopping(),
        || {
            // Request a consumer-side restart right before `play()` so stale PCM queued during a
            // slow reopen is dropped even on cpal backends that auto-start callbacks inside
            // `build_output_stream`.
            if reopen {
                ring.ask_restart();
            }
        },
        |buf_size| {
            config.buffer_size = buf_size;
            match format {
                cpal::SampleFormat::I8 => stream::<i8>(device, &config, ring, control),
                cpal::SampleFormat::U8 => stream::<u8>(device, &config, ring, control),
                cpal::SampleFormat::I16 => stream::<i16>(device, &config, ring, control),
                cpal::SampleFormat::U16 => stream::<u16>(device, &config, ring, control),
                cpal::SampleFormat::I32 => stream::<i32>(device, &config, ring, control),
                cpal::SampleFormat::U32 => stream::<u32>(device, &config, ring, control),
                cpal::SampleFormat::F32 => stream::<f32>(device, &config, ring, control),
                cpal::SampleFormat::F64 => stream::<f64>(device, &config, ring, control),
                other => Err(format!("unsupported audio sample format: {other:?}")),
            }
        },
        |s| s.play().map_err(|e| e.to_string()),
    )?;
    Ok((stream, sample_rate, buffer))
}

fn cpal_format_supported(format: cpal::SampleFormat) -> bool {
    matches!(
        format,
        cpal::SampleFormat::I8
            | cpal::SampleFormat::U8
            | cpal::SampleFormat::I16
            | cpal::SampleFormat::U16
            | cpal::SampleFormat::I32
            | cpal::SampleFormat::U32
            | cpal::SampleFormat::F32
            | cpal::SampleFormat::F64
    )
}

fn stream<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    ring: &Arc<Ring>,
    control: &Arc<Control>,
) -> Result<cpal::Stream, String> {
    let channels = usize::from(config.channels);
    let mut r = Resampler::try_new(ring.clone(), config.sample_rate)?;
    let control = control.clone();
    device
        .build_output_stream(
            *config,
            move |out: &mut [T], info: &cpal::OutputCallbackInfo| {
                let t = info.timestamp();
                r.ring.meters.device(t.playback.duration_since(t.callback));
                let n = out.len() / channels.max(1);
                let mut frames = out.chunks_mut(channels.max(1));
                r.fill(n, |s| {
                    if let Some(frame) = frames.next() {
                        put_frame(frame, s);
                    }
                });
            },
            move |e: cpal::Error| {
                // Never log to stderr from the realtime audio callback thread (cpal's ALSA
                // backend runs this before recovering from xruns); count atomically and log from
                // the owner thread's poll loop instead.
                use cpal::ErrorKind::{DeviceChanged, RealtimeDenied, Xrun};
                if matches!(e.kind(), Xrun | DeviceChanged | RealtimeDenied) {
                    control.recoverable_errors.fetch_add(1, Ordering::Relaxed);
                } else {
                    control.fatal_errors.fetch_add(1, Ordering::Relaxed);
                    control.lost.store(true, Ordering::Relaxed);
                }
            },
            None,
        )
        .map_err(|e| format!("opening the audio stream: {e}"))
}

/// Writes a stereo sample to a device frame of any channel count: both channels averaged for
/// mono, left and right to the first two, silence on the rest.
fn put_frame<T: cpal::Sample + FromSample<f32>>(frame: &mut [T], s: [f32; 2]) {
    let channels = frame.len();
    for (c, o) in frame.iter_mut().enumerate() {
        let v = match (channels, c) {
            (1, _) => 0.5 * (s[0] + s[1]),
            (_, 0) => s[0],
            (_, 1) => s[1],
            _ => 0.0,
        };
        *o = T::from_sample(v);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(n: usize, from: usize) -> Vec<[i16; 2]> {
        (from..from + n)
            .map(|i| {
                let v = (8000.0 * (i as f64 * 0.05).sin()) as i16;
                [v, -v]
            })
            .collect()
    }

    /// A tone through the ring and the resampler at 48 kHz: silence until the ring holds what
    /// a callback needs, the margin and a tick, then the tone at the device's rate, with no
    /// gaps while the ring has samples.
    #[test]
    fn resamples_after_priming() {
        let ring = Arc::new(Ring::new());
        let mut r = Resampler::new(ring.clone(), 48_000);
        let src = tone(2 * TICK, 0);
        ring.push(&src[..TICK / 2], false);
        let mut out = Vec::new();
        r.fill(480, |s| out.push(s));
        assert!(
            out.iter().all(|s| *s == [0.0; 2]),
            "plays before it can last"
        );
        ring.push(&src[TICK / 2..], false);
        out.clear();
        r.fill(480, |s| out.push(s));
        assert!(r.primed);
        // Left and right stay opposite, and consecutive outputs stay close (no jumps).
        for s in &out {
            assert!((s[0] + s[1]).abs() < 1e-4);
        }
        for w in out.windows(2) {
            assert!((w[0][0] - w[1][0]).abs() < 0.02);
        }
        let read = ring.tail.load(Ordering::Relaxed);
        assert!(
            (310..=330).contains(&read),
            "{read} source samples for 480 at 48 kHz"
        );
    }

    /// Plays `seconds` of the game's pushes (a tick's samples 60 times a second, a little more
    /// than 32 kHz, as the console's 59.94 Hz frames come at 60, each up to `jitter` µs late)
    /// against callbacks of `period` samples at 48 kHz (each up to a fifth of the jitter late):
    /// the stats, and the mean ring at a push over the last half.
    fn simulate(period: usize, jitter: u64, seconds: u64) -> (OutputStats, f64) {
        let ring = Arc::new(Ring::new());
        let mut r = Resampler::new(ring.clone(), 48_000);
        let per_tick = 32_000.0 / 59.94;
        let mut pushed = 0.0f64;
        let mut rng = 0x1234_5678u32;
        let mut late = |max: u64| {
            rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            u64::from(rng >> 8) % (max + 1)
        };
        // In microseconds: when the next tick and callback are due.
        let call_period = period as f64 * 1e6 / 48_000.0;
        let (mut tick, mut call) = (0u64, 0u64);
        let (mut tick_at, mut call_at) = (0u64, 0u64);
        let (mut sum, mut n) = (0.0, 0);
        while tick_at < seconds * 1_000_000 {
            if tick_at <= call_at {
                let k = ((pushed + per_tick) as usize) - pushed as usize;
                ring.push(&tone(k, pushed as usize), false);
                pushed += per_tick;
                if tick_at > seconds * 500_000 {
                    sum += ring.stats().ring.as_secs_f64();
                    n += 1;
                }
                tick += 1;
                tick_at = tick * 16_667 + late(jitter);
            } else {
                r.fill(period, |_| {});
                call += 1;
                call_at = (call as f64 * call_period) as u64 + late(jitter / 5);
            }
        }
        (ring.stats(), sum / f64::from(n) * 1000.0)
    }

    /// With the engine's small periods and with the standard 10 ms, the ring settles a few
    /// milliseconds deep at a push and never runs dry, through a millisecond and a half of
    /// timing jitter.
    #[test]
    fn keeps_the_ring_short_without_running_dry() {
        for (period, most) in [(128, 8.0), (480, 16.0)] {
            let (stats, ring_ms) = simulate(period, 1500, 30);
            assert_eq!(stats.underruns, 0, "{period}: ran dry");
            assert_eq!(stats.skips, 0, "{period}");
            assert!(
                ring_ms < most,
                "{period}-sample callbacks: {ring_ms:.2} ms queued at a push"
            );
        }
    }

    /// A stall (no ticks for 150 ms, then the late ticks at once) runs the ring dry, but
    /// leaves the margin as it was, and the backlog is dropped.
    #[test]
    fn a_stall_leaves_the_margin() {
        let ring = Arc::new(Ring::new());
        let mut r = Resampler::new(ring.clone(), 48_000);
        let mut pushed = 0;
        let mut push = |ticks: usize| {
            for _ in 0..ticks {
                ring.push(&tone(TICK, pushed), false);
                pushed += TICK;
            }
        };
        // A second of ticks against 128-sample callbacks (six or seven a tick), a stall of
        // nine ticks, the late ones at once, and another second.
        for t in 0..60 {
            push(1);
            for _ in 0..if t % 4 == 0 { 7 } else { 6 } {
                r.fill(128, |_| {});
            }
        }
        assert_eq!(ring.stats().underruns, 0, "before the stall");
        for _ in 0..56 {
            r.fill(128, |_| {});
        }
        push(8);
        for t in 0..60 {
            push(1);
            for _ in 0..if t % 4 == 0 { 7 } else { 6 } {
                r.fill(128, |_| {});
            }
        }
        let s = ring.stats();
        assert_eq!(s.underruns, 1);
        assert_eq!(s.skips, 1);
        assert_eq!(r.margin, MARGIN);
    }

    /// A second of ticks against 128-sample callbacks at 48 kHz (six or seven a tick), as
    /// [`a_stall_leaves_the_margin`] plays them.
    fn ticks(ring: &Ring, r: &mut Resampler, pushed: &mut usize, n: usize) {
        for t in 0..n {
            ring.push(&tone(TICK, *pushed), false);
            *pushed += TICK;
            for _ in 0..if t % 4 == 0 { 7 } else { 6 } {
                r.fill(128, |_| {});
            }
        }
    }

    /// A long tick (a scene's load: 1.8 s of Melee's time pushed at once) plays whole while the
    /// player waits its length, and the ticks go on after it as before: nothing dropped, no
    /// gap, the margin and the rate as they were.
    #[test]
    fn a_long_tick_plays_whole() {
        let ring = Arc::new(Ring::new());
        let mut r = Resampler::new(ring.clone(), 48_000);
        let mut pushed = 0;
        ticks(&ring, &mut r, &mut pushed, 60);
        // The rate nudged as far as it goes: the long tick plays at the nominal rate anyway.
        r.nudge = MAX_NUDGE;
        let long = 57_600;
        ring.push(&tone(long, pushed), true);
        pushed += long;
        r.fill(128, |_| {});
        let from = ring.tail.load(Ordering::Relaxed);
        // Its length less the tick it's in, at 48 kHz: 1.8 s less a tick.
        let calls = (long - TICK) * 3 / 2 / 128;
        for _ in 0..calls {
            r.fill(128, |_| {});
        }
        let read = ring.tail.load(Ordering::Relaxed) - from;
        assert!(
            read.abs_diff(calls * 128 * 2 / 3) <= 1,
            "{read} samples played in {calls} callbacks"
        );
        assert_eq!(r.nudge, MAX_NUDGE, "the rate nudged by the long tick");
        ticks(&ring, &mut r, &mut pushed, 120);
        let s = ring.stats();
        assert_eq!((s.underruns, s.skips), (0, 0));
        assert_eq!(r.margin, MARGIN);
        let queued = pushed - ring.tail.load(Ordering::Relaxed);
        assert!(
            queued < 2 * TICK,
            "{queued} samples queued after it: none dropped, none left over"
        );
    }

    /// The same long tick with the old rule (pushed as a tick's samples): its samples past
    /// two ticks are dropped as a stall's backlog, which is what made the menus' music skip
    /// ahead at every scene's load.
    #[test]
    fn a_long_tick_pushed_as_a_tick_is_dropped() {
        let ring = Arc::new(Ring::new());
        let mut r = Resampler::new(ring.clone(), 48_000);
        let mut pushed = 0;
        ticks(&ring, &mut r, &mut pushed, 60);
        ring.push(&tone(57_600, pushed), false);
        r.fill(128, |_| {});
        assert_eq!(ring.stats().skips, 1);
    }

    /// A stall in the middle of a long tick's samples (the player's ticks late after its wait)
    /// still has its catch-up dropped once the long tick's samples have played.
    #[test]
    fn a_stall_after_a_long_tick_still_drops_its_catch_up() {
        let ring = Arc::new(Ring::new());
        let mut r = Resampler::new(ring.clone(), 48_000);
        let mut pushed = 0;
        ticks(&ring, &mut r, &mut pushed, 60);
        ring.push(&tone(16_000, pushed), true);
        pushed += 16_000;
        // Ten ticks' catch-up pushed at once while the long tick's samples play.
        for _ in 0..10 {
            ring.push(&tone(TICK, pushed), false);
            pushed += TICK;
        }
        r.fill(128, |_| {});
        assert_eq!(ring.stats().skips, 0, "the long tick's samples kept");
        for _ in 0..(16_000 + 2 * TICK) * 3 / 2 / 128 {
            r.fill(128, |_| {});
        }
        assert_eq!(ring.stats().skips, 1, "the catch-up after them dropped");
    }

    /// A long tick whose samples come after the ring ran dry (its load took the host longer
    /// than the ring held): the dry spell is reported for the player's clock, and it's a
    /// stall, which leaves the margin as it was.
    #[test]
    fn a_late_long_tick_reports_the_dry_spell() {
        let ring = Arc::new(Ring::new());
        let mut r = Resampler::new(ring.clone(), 48_000);
        let mut pushed = 0;
        ticks(&ring, &mut r, &mut pushed, 60);
        // 60 ms of callbacks without a push.
        for _ in 0..22 {
            r.fill(128, |_| {});
        }
        ring.push(&tone(9_600, pushed), true);
        let s = ring.stats();
        assert_eq!(s.underruns, 1);
        let dry = s.dry.as_secs_f64() * 1000.0;
        assert!((40.0..60.0).contains(&dry), "dry {dry:.2} ms");
        r.fill(128, |_| {});
        assert!(r.primed);
        assert_eq!(r.margin, MARGIN);
        ring.push(&tone(TICK, pushed), false);
        assert_eq!(ring.stats().dry, Duration::ZERO, "playing again");
    }

    /// The volume scales what's played, and at 1 plays the mix as it is.
    #[test]
    fn the_volume_scales_the_samples() {
        let play = |gain: f32| {
            let ring = Arc::new(Ring::new());
            ring.gain.store(gain.to_bits(), Ordering::Relaxed);
            // At the mixer's own rate every output is a source sample; enough to start
            // playing at once, too little to drop as a backlog.
            let mut r = Resampler::new(ring.clone(), RATE);
            ring.push(&tone(1200, 0), false);
            let mut out = Vec::new();
            r.fill(TICK, |s| out.push(s));
            out
        };
        let (full, quarter) = (play(1.0), play(0.25));
        let src = tone(1200, 0);
        assert!(full.iter().any(|s| *s != [0.0; 2]), "played");
        for (i, (f, q)) in full.iter().zip(&quarter).enumerate() {
            let s = src[i];
            assert_eq!(
                *f,
                [f32::from(s[0]) / 32768.0, f32::from(s[1]) / 32768.0],
                "sample {i} at full volume"
            );
            assert_eq!(*q, [f[0] * 0.25, f[1] * 0.25], "sample {i} at a quarter");
        }
    }

    /// A new device after the last went away: the ring filled while nothing played, and the
    /// new device plays the ticks pushed from then on, not the seconds queued, with no gap
    /// counted and nothing dropped as a backlog.
    #[test]
    fn a_new_device_plays_from_the_newest_samples() {
        let ring = Arc::new(Ring::new());
        let mut r = Resampler::new(ring.clone(), 48_000);
        let mut pushed = 0;
        ticks(&ring, &mut r, &mut pushed, 60);
        // The device goes: ten seconds of ticks with nothing taking them.
        for _ in 0..600 {
            ring.push(&tone(TICK, pushed), false);
            pushed += TICK;
        }
        assert!(
            ring.meters.overflowed.load(Ordering::Relaxed) > 0,
            "the ring filled"
        );
        ring.restart();
        let mut r = Resampler::new(ring.clone(), 48_000);
        ticks(&ring, &mut r, &mut pushed, 120);
        let s = ring.stats();
        assert_eq!((s.underruns, s.skips), (0, 0));
        assert_eq!(s.dry, Duration::ZERO);
        let queued = ring.head(Ordering::Relaxed) - ring.tail.load(Ordering::Relaxed);
        assert!(
            queued < 2 * TICK,
            "{queued} samples queued after the new device's start"
        );
    }

    /// Pushes silence as the game loop does for `ms` milliseconds.
    fn play_silence(out: &mut Output, ms: u64) {
        let silence = vec![[0i16; 2]; TICK];
        let start = Instant::now();
        for tick in 0..ms * 60 / 1000 {
            let due = start + Duration::from_secs_f64(tick as f64 / 60.0);
            if let Some(wait) = due.checked_duration_since(Instant::now()) {
                std::thread::sleep(wait);
            }
            out.push(&silence);
        }
    }

    /// The device going away while it plays (a test's stand-in for headphones unplugged, which
    /// the backend sees as the device failing): the output opens a device again and plays on.
    /// Options that pick the same device open nothing new. Ignored: it needs an audio device;
    /// it plays silence.
    #[test]
    #[ignore = "needs an audio output device"]
    fn opens_a_device_again_when_it_goes() {
        let mut out = Output::open().expect("an audio device");
        eprintln!("{} Hz: {}", out.rate, out.describe);
        play_silence(&mut out, 500);
        assert_eq!(out.opened(), 1);
        out.active_control().fail.store(true, Ordering::Relaxed);
        play_silence(&mut out, 1000);
        assert_eq!(out.opened(), 2, "a device opened again");
        let taken = out.ring_arc().tail.load(Ordering::Relaxed);
        play_silence(&mut out, 500);
        let played = out.ring_arc().tail.load(Ordering::Relaxed) - taken;
        assert!(
            played > RATE as usize * 4 / 10,
            "{played} samples played in the half second after"
        );
        // On CPAL (macOS/Linux/fallback), pinning the default device by its name switches routing
        // mode (System Default -> pinned) and must reopen once; native Windows WASAPI compares
        // endpoint ID + exclusive mode, so pinning the already-open default endpoint does not
        // reopen. Re-applying the same configuration must never reopen on either backend.
        let default = cpal::default_host()
            .default_output_device()
            .and_then(|d| device_name(&d));
        let mut expected_opens = 2u32;
        let routes_via_cpal = !out.describe.contains("WASAPI");
        if let Some(name) = default {
            let matching_count = cpal::default_host().output_devices().map_or(0, |all| {
                all.filter(|d| device_name(d).as_deref() == Some(name.as_str()))
                    .count()
            });
            // On WASAPI, duplicate friendly names can resolve to a different endpoint than the
            // system default; only assert exact open counts when the name is unique (or on CPAL).
            if matching_count == 1 || (routes_via_cpal && matching_count > 0) {
                out.configure(&OutputOptions {
                    device: Some(name.clone()),
                    ..OutputOptions::default()
                });
                play_silence(&mut out, 300);
                if routes_via_cpal {
                    expected_opens += 1;
                }
                assert_eq!(
                    out.opened(),
                    expected_opens,
                    "pinning default device by name reopen behavior mismatch"
                );
                out.configure(&OutputOptions {
                    device: Some(name),
                    ..OutputOptions::default()
                });
                play_silence(&mut out, 300);
                assert_eq!(
                    out.opened(),
                    expected_opens,
                    "re-applying the same pinned device must not reopen"
                );
                // Falling back via a missing device name switches back to unpinned System Default.
                out.configure(&OutputOptions {
                    device: Some("no such device".to_owned()),
                    ..OutputOptions::default()
                });
                play_silence(&mut out, 300);
                if routes_via_cpal {
                    expected_opens += 1;
                }
                assert_eq!(
                    out.opened(),
                    expected_opens,
                    "switching from pinned device back to unpinned default reopen behavior mismatch"
                );
            }
        }
        // Re-applying an unpinned fallback/default configuration when already unpinned must not reopen.
        for device in [Some("no such device".to_owned()), None] {
            out.configure(&OutputOptions {
                device,
                ..OutputOptions::default()
            });
            play_silence(&mut out, 300);
            assert_eq!(
                out.opened(),
                expected_opens,
                "opened again for the same unpinned default device"
            );
        }
    }

    /// Ticks up to 6 ms late: the ring settles deeper, as deep as their lateness needs.
    #[test]
    fn absorbs_late_ticks() {
        let (stats, ring_ms) = simulate(128, 6000, 30);
        assert!(stats.underruns <= 1, "{} underruns", stats.underruns);
        assert!(ring_ms < 12.0, "{ring_ms:.2} ms queued at a push");
    }

    /// How long a test waits for something another thread does, which comes at once unless the
    /// code is wrong: only a broken test runs it out.
    const PATIENCE: Duration = Duration::from_secs(60);

    /// Waits up to [`PATIENCE`] for `ready`.
    fn wait_for(ready: impl Fn() -> bool) {
        let until = Instant::now() + PATIENCE;
        while !ready() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// A stand-in backend whose thread opens its "device" when `release` says (or gives up
    /// after [`PATIENCE`], sending nothing), as a backend's open stuck in the system's sound
    /// service would: `answer` then goes to the opener. Sets `done` when the thread ends.
    fn stuck_backend(
        release: mpsc::Receiver<()>,
        answer: Result<Info, String>,
        done: Arc<AtomicBool>,
    ) -> impl FnOnce(&Arc<Ring>, &Arc<Control>) -> Started {
        move |ring, control| {
            let (ring, ctl) = (ring.clone(), control.clone());
            Player::spawn(control, move |tx| {
                if release.recv_timeout(PATIENCE).is_ok() {
                    if answer.is_ok() {
                        ctl.opened.fetch_add(1, Ordering::Relaxed);
                    }
                    first_device(tx, &ring, &ctl, answer);
                    while !ctl.stopping() {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                }
                done.store(true, Ordering::Relaxed);
            })
        }
    }

    fn info() -> Info {
        Info {
            rate: 48_000,
            buffer: Some(240),
            describe: "a stand-in device".into(),
        }
    }

    /// A device that never answers (its open stuck in the system's sound service, as PipeWire's
    /// was behind a wedged desktop portal on the worker, 2026-11-29): opening the output gives
    /// up on it after `OPEN_WAIT` and the game goes on, pushing as ever; letting the output go
    /// doesn't wait for the stuck thread, which ends by itself once the backend lets it go. The
    /// backend is still stuck when each returns, whatever the timing; how soon each returns is a
    /// wall-clock claim a busy machine can stall, so the best of three tries counts.
    #[test]
    fn a_device_that_never_answers_holds_nothing_up() {
        let (mut opening, mut letting_go) = (Duration::MAX, Duration::MAX);
        for _ in 0..3 {
            let (release, released) = mpsc::channel();
            let done = Arc::new(AtomicBool::new(false));
            let start = Instant::now();
            let backend = stuck_backend(released, Ok(info()), done.clone());
            let mut out = Output::open_by(OutputOptions::default(), Arc::new(Ring::new()), backend)
                .expect("an output, waiting for its device");
            let took = start.elapsed();
            assert!(took >= OPEN_WAIT, "opening took {took:?}");
            assert!(
                !done.load(Ordering::Relaxed),
                "opening waited for the stuck thread"
            );
            assert!(out.waiting);
            assert_eq!((out.rate, out.buffer), (0, None));
            assert_eq!(out.opened(), 0);
            out.push(&tone(TICK, 0));
            let start = Instant::now();
            drop(out);
            let dropped = start.elapsed();
            assert!(!done.load(Ordering::Relaxed), "the backend still stuck");
            release.send(()).expect("the stuck thread");
            wait_for(|| done.load(Ordering::Relaxed));
            assert!(done.load(Ordering::Relaxed), "the thread ended once let go");
            opening = opening.min(took);
            letting_go = letting_go.min(dropped);
            if opening < OPEN_WAIT + Duration::from_millis(400)
                && letting_go < Duration::from_millis(200)
            {
                break;
            }
        }
        assert!(
            opening < OPEN_WAIT + Duration::from_millis(400),
            "opening took {opening:?} at best"
        );
        assert!(
            letting_go < Duration::from_millis(200),
            "letting the output go took {letting_go:?} at best"
        );
    }

    /// A device that answers in time is waited for: the output plays on it from the start. It
    /// answers 100 ms after the opener starts waiting, so an opener that doesn't wait misses
    /// it; a busy machine can delay the answer past `OPEN_WAIT`, so one of three tries counts.
    #[test]
    fn a_device_that_answers_in_time_is_waited_for() {
        let mut late = 0;
        let out = loop {
            let (release, released) = mpsc::channel();
            let done = Arc::new(AtomicBool::new(false));
            let backend = stuck_backend(released, Ok(info()), done);
            let answering = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(100));
                let _ = release.send(());
            });
            let out = Output::open_by(OutputOptions::default(), Arc::new(Ring::new()), backend)
                .expect("an output");
            answering.join().unwrap();
            if !out.waiting {
                break out;
            }
            late += 1;
            assert!(late < 3, "the answer missed in all {late} tries");
        };
        assert!(!out.waiting);
        assert_eq!((out.rate, out.buffer), (48_000, Some(240)));
        assert_eq!(out.describe, "a stand-in device");
        assert_eq!(out.opened(), 1);
    }

    /// A device that answers after `OPEN_WAIT` plays the newest samples, not the seconds queued
    /// while it didn't answer; one that fails in time is the opener's error.
    #[test]
    fn a_device_that_answers_late_plays_the_newest_samples() {
        let (release, released) = mpsc::channel();
        let done = Arc::new(AtomicBool::new(false));
        let backend = stuck_backend(released, Ok(info()), done.clone());
        let mut out = Output::open_by(OutputOptions::default(), Arc::new(Ring::new()), backend)
            .expect("an output, waiting for its device");
        assert!(out.waiting);
        for tick in 0..60 {
            out.push(&tone(TICK, tick * TICK));
        }
        release.send(()).expect("the stuck thread");
        // The thread counts the device opened before it hands the answer on: wait for the
        // answer's restart too, or the callback below can come between the two.
        wait_for(|| out.opened() > 0 && out.ring_arc().restart_asked.load(Ordering::Acquire));
        assert_eq!(out.opened(), 1, "the device answered");
        // The device's first callback.
        let ring = out.ring_arc();
        let mut r = Resampler::new(ring.clone(), 48_000);
        r.fill(240, |_| {});
        let (head, tail) = (
            ring.head(Ordering::Relaxed),
            ring.tail.load(Ordering::Relaxed),
        );
        assert_eq!(head, 60 * TICK);
        assert_eq!(tail, head, "the second queued while waiting dropped");
        drop(out);

        // Answered before the opener waits, the error comes at once; a busy machine can still
        // hold the thread past `OPEN_WAIT`, so one of three tries counts.
        let mut late = 0;
        let e = loop {
            let (release, released) = mpsc::channel();
            let backend = stuck_backend(released, Err("no device".into()), done.clone());
            release.send(()).unwrap();
            match Output::open_by(OutputOptions::default(), Arc::new(Ring::new()), backend) {
                Err(e) => break e,
                Ok(out) => assert!(out.waiting, "opened on a device that failed"),
            }
            late += 1;
            assert!(late < 3, "the error missed the opener in all {late} tries");
        };
        assert_eq!(e, "no device");
    }

    #[test]
    fn sub_32khz_underrun_resets_frac_without_extrapolation_pop() {
        let ring = Arc::new(Ring::new());
        // 16 kHz device -> step = 2.0 (Bluetooth HFP / telephony headset).
        let mut r = Resampler::new(ring.clone(), 16_000);
        // Prime and play until underrun with a non-zero frac.
        ring.push(&tone(2000, 0), false);
        r.frac = 0.5;
        r.fill(2000, |_| {});
        assert!(!r.primed, "drained into underrun");
        assert_eq!(r.frac, 0.0, "frac reset on underrun");

        // Refill with a step edge from -0.5 to +0.5: any frac >= 1.0 would extrapolate outside
        // [-0.5, 0.5].
        let mut block = vec![[-16_384i16, -16_384i16]; 2];
        block.extend(vec![[16_384i16, 16_384i16]; 2000]);
        ring.push(&block, false);
        let mut out = Vec::new();
        r.fill(64, |s| out.push(s));
        assert!(r.primed);
        for s in &out {
            assert!(
                s[0].abs() <= 0.5001 && s[1].abs() <= 0.5001,
                "extrapolated sample: {s:?}"
            );
        }

        // Also check restart_asked resets frac and primed.
        r.frac = 0.75;
        ring.ask_restart();
        r.fill(16, |_| {});
        assert_eq!(r.frac, 0.0);
        assert!(!r.primed);
    }

    #[test]
    fn low_rate_underrun_arms_clickless_fade_out_mid_and_end_of_callback() {
        // 8 kHz device -> step = 4.0: exhausting the ring on `frac >= 1.0` clears `primed` before
        // the next frame checks `was_primed`; verify fade-out still ramps smoothly down from +0.5
        // instead of dropping straight to 0.0 (both mid-callback and across a callback boundary).
        let ring = Arc::new(Ring::new());
        let mut r = Resampler::new(ring.clone(), 8_000);
        // Push 2003 samples (not a multiple of 4) so the final playable sample ends with 3 source
        // samples remaining and hits the `self.frac >= 1.0` exhaustion path.
        ring.push(&vec![[16_384i16, 16_384i16]; 2003], false);
        let mut pre = Vec::new();
        r.fill(80, |s| pre.push(s));
        assert!(r.primed, "8 kHz callback should prime on 2003 samples");
        assert!(
            pre.last().unwrap()[0] > 0.45,
            "expected steady +0.5 after prime, got {:?}",
            pre.last()
        );
        // Drain past the remaining ~1683 source samples (>420 device frames at step=4.0).
        let mut out = Vec::new();
        r.fill(500, |s| out.push(s));
        assert!(!r.primed, "8 kHz callback must drain into underrun");
        let peak_idx = out
            .iter()
            .rposition(|s| s[0] > 0.45)
            .expect("reached steady +0.5 before underrun");
        let tail = &out[peak_idx..];
        let mut max_step = 0.0f32;
        for w in tail.windows(2) {
            max_step = max_step.max((w[1][0] - w[0][0]).abs());
        }
        assert!(
            max_step < 0.12,
            "8 kHz underrun dropped abruptly (max_step={max_step}, tail={:?})",
            &tail[..tail.len().min(12)]
        );
        assert!(
            tail.last().unwrap()[0].abs() < 1e-4,
            "fade-out should settle to silence, got {:?}",
            tail.last()
        );
    }

    #[test]
    fn non_finite_volume_and_zero_rate_are_rejected() {
        let ring = Arc::new(Ring::new());
        ring.set_gain(0.5);
        ring.set_gain(f32::NAN);
        assert_eq!(ring.gain(), 0.5);
        ring.set_gain(f32::INFINITY);
        assert_eq!(ring.gain(), 0.5);
        ring.set_gain(f32::NEG_INFINITY);
        assert_eq!(ring.gain(), 0.5);
        ring.set_gain(2.0);
        assert_eq!(ring.gain(), 1.0);

        assert!(Resampler::try_new(ring.clone(), 0).is_err());

        // Huge callback frame count caps `start < CAPACITY` so a full ring can still prime.
        let mut r = Resampler::new(ring.clone(), 48_000);
        ring.push(&vec![[1000i16, 1000i16]; CAPACITY], false);
        let mut nonzero = false;
        r.fill(CAPACITY * 2, |s| nonzero |= s != [0.0; 2]);
        assert!(nonzero, "ring primed despite oversized callback");
    }

    #[test]
    fn late_first_open_error_returns_false_so_retry_loop_continues() {
        let ring = Arc::new(Ring::new());
        let control = Arc::new(Control::new(OutputOptions::default()));
        let (tx, rx) = mpsc::channel();
        drop(rx); // Caller timed out past OPEN_WAIT.
        assert!(!first_device(tx, &ring, &control, Err("busy".into())));

        let (tx, rx) = mpsc::channel();
        assert!(first_device(tx, &ring, &control, Err("busy".into())));
        assert!(matches!(rx.recv().unwrap(), First::Failed(ref e) if e == "busy"));
    }

    /// The callback where starvation begins must count its silent tail frames in both `dry` and
    /// `silent_total`, so the player's clock compensation sees even single-callback underruns.
    #[test]
    fn initial_underrun_callback_counts_its_silent_frames() {
        let ring = Arc::new(Ring::new());
        let mut r = Resampler::new(ring.clone(), RATE);
        // Prime the ring with 128-frame callbacks, then drain until 48 source samples remain.
        ring.push(&tone(1200, 0), false);
        for _ in 0..9 {
            r.fill(128, |_| {});
        }
        assert!(r.primed);
        assert_eq!(
            ring.head(Ordering::Relaxed) - ring.tail.load(Ordering::Relaxed),
            48
        );

        // Next 128-frame callback emits ~47 audio samples and ~81 silent frames.
        r.fill(128, |_| {});
        assert!(!r.primed);
        assert_eq!(ring.stats().underruns, 1);
        assert!(
            ring.silent_total() >= Duration::from_millis(2),
            "initial underrun callback omitted silent frames: {:?}",
            ring.silent_total()
        );
        ring.push(&tone(1200, 1200), false);
        assert!(
            ring.stats().dry >= Duration::from_millis(2),
            "dry_at_push missed initial underrun gap: {:?}",
            ring.stats().dry
        );
    }

    /// `discard_queued` discards pre-cutoff PCM (including long-tick holds) without dropping new
    /// samples pushed after the cutoff, and ramps out/in cleanly without a hard step click.
    #[test]
    fn discard_queued_drops_only_old_timeline_and_ramps_cleanly() {
        let ring = Arc::new(Ring::new());
        let mut r = Resampler::new(ring.clone(), RATE);
        // Push old timeline (+0.5 constant, marked long-tick) and prime playback.
        ring.push(&vec![[16_384i16, 16_384i16]; 2000], true);
        let mut pre = Vec::new();
        r.fill(128, |s| pre.push(s));
        assert!(r.primed);
        assert!((pre.last().unwrap()[0] - 0.5).abs() < 1e-3);

        // Switch timelines: discard queued old samples, then push new timeline (-0.5).
        ring.discard_queued();
        ring.push(&vec![[-16_384i16, -16_384i16]; 2000], false);

        // Within the same callback, playback fades smoothly from +0.5 down to 0 over `fade_len`,
        // immediately re-primes on the new timeline (-0.5) without idling the rest of the callback,
        // and ramps cleanly from 0 down to -0.5 without leaking abandoned old +0.5 samples.
        let mut transition = Vec::new();
        r.fill(128, |s| transition.push(s));
        assert!(
            r.primed,
            "should re-prime inside the same callback once fade-out reaches silence"
        );
        let fade_len = r.fade_len;
        assert!(
            (transition[0][0] - 0.5).abs() < 0.05 && transition[fade_len - 1][0].abs() < 1e-4,
            "expected smooth fade-out from +0.5 to 0 over {fade_len} frames, got first={:?} end={:?}",
            transition[0],
            transition[fade_len - 1]
        );
        assert!(
            transition[fade_len][0].abs() < 1e-4,
            "expected fade-in start near 0 right after fade-out, got {:?}",
            transition[fade_len]
        );
        assert!(
            transition[fade_len..].iter().all(|s| s[0] <= 1e-4),
            "old timeline leaked past discard_queued: {:?}",
            &transition[fade_len..fade_len + 8]
        );
        let mut max_step = (transition[0][0] - pre.last().unwrap()[0]).abs();
        for w in transition.windows(2) {
            max_step = max_step.max((w[1][0] - w[0][0]).abs());
        }
        assert!(
            max_step < 0.05,
            "cutoff transition caused hard step {max_step}"
        );
        assert!(
            (transition.last().unwrap()[0] - (-0.5)).abs() < 1e-3,
            "expected settled new timeline -0.5 inside the same callback, got {:?}",
            transition.last()
        );
    }

    /// Downsampling (`device_rate < RATE`) low-pass filters above the device Nyquist so high
    /// frequencies don't alias into the audible band, while passing low frequencies cleanly across
    /// callback boundaries.
    #[test]
    fn downsampling_attenuates_above_nyquist_and_preserves_passband() {
        let rms_of = |freq_hz: f64| -> f64 {
            let ring = Arc::new(Ring::new());
            let mut r = Resampler::new(ring.clone(), 16_000);
            let make = |from: usize, n: usize| -> Vec<[i16; 2]> {
                (from..from + n)
                    .map(|i| {
                        let s = (20_000.0
                            * (std::f64::consts::TAU * freq_hz * i as f64 / f64::from(RATE)).sin())
                            as i16;
                        [s, -s]
                    })
                    .collect()
            };
            // Prime with 1600 source samples, then feed 320 source samples per 160-frame (10 ms)
            // callback at 16 kHz to exercise continuous streaming across callback boundaries.
            let mut cursor = 1600;
            ring.push(&make(0, cursor), false);
            let mut out = Vec::new();
            for _ in 0..8 {
                r.fill(160, |s| out.push(s));
                ring.push(&make(cursor, 320), false);
                cursor += 320;
            }
            assert!(r.primed);
            // Measure steady-state RMS after initial transient.
            let steady = &out[256..];
            let sum_sq: f64 = steady
                .iter()
                .map(|s| f64::from(s[0]) * f64::from(s[0]))
                .sum();
            (sum_sq / steady.len() as f64).sqrt()
        };
        let passband = rms_of(1_000.0);
        let stopband = rms_of(13_000.0);
        let attenuation_db = 20.0 * (passband / stopband.max(1e-9)).log10();
        assert!(
            passband > 0.35,
            "1 kHz passband tone overly attenuated: rms={passband}"
        );
        assert!(
            attenuation_db > 18.0,
            "13 kHz tone above 8 kHz Nyquist aliased too strongly: pass={passband}, stop={stopband}, atten={attenuation_db:.1} dB"
        );
    }

    /// A catch-up cursor skip bridges from `last_out` with a short ramp instead of emitting a
    /// full-scale discontinuity step when opposite-polarity waveforms meet across the jump.
    #[test]
    fn catch_up_skip_ramps_smoothly_from_last_sample() {
        let ring = Arc::new(Ring::new());
        let mut r = Resampler::new(ring.clone(), RATE);
        // Prime on +0.5 constant samples.
        ring.push(&vec![[16_384i16, 16_384i16]; 2000], false);
        let mut pre = Vec::new();
        r.fill(128, |s| pre.push(s));
        assert!(r.primed);
        let prev_out = pre.last().unwrap()[0];
        assert!((prev_out - 0.5).abs() < 1e-3);

        // Push a large backlog of -0.5 samples so the next callback triggers a catch-up skip.
        let skips_before = ring.meters.skips.load(Ordering::Relaxed);
        ring.push(&vec![[-16_384i16, -16_384i16]; TOO_LONG + 4000], false);
        let mut post = Vec::new();
        r.fill(128, |s| post.push(s));
        assert_eq!(ring.meters.skips.load(Ordering::Relaxed), skips_before + 1);

        // Step from prev_out (+0.5) into post[0] must be ramped, not a ~1.0 hard step.
        let mut max_step = (post[0][0] - prev_out).abs();
        for w in post.windows(2) {
            max_step = max_step.max((w[1][0] - w[0][0]).abs());
        }
        assert!(
            max_step < 0.08,
            "catch-up skip caused hard click step {max_step} (prev={prev_out}, first={})",
            post[0][0]
        );
        assert!(
            (post.last().unwrap()[0] - (-0.5)).abs() < 1e-3,
            "expected settled -0.5 after ramp, got {:?}",
            post.last()
        );
    }

    /// Even when `tail == head` at the moment `discard_queued` runs, advancing `cutoff_gen` forces
    /// the resampler to reset its filter/interpolation history and ramp smoothly into the new
    /// timeline instead of leaking pre-cutoff state across the boundary.
    #[test]
    fn discard_queued_at_exact_drain_boundary_still_resets_resampler_and_ramps() {
        let ring = Arc::new(Ring::new());
        let mut r = Resampler::new(ring.clone(), 16_000);
        // Push 1600 source samples (+0.5) and drain five 160-frame (10 ms) callbacks at 16 kHz
        // (step = 2.0, 320 source samples per callback) so `tail` lands right on `head` while
        // `r.primed` stays true with warm downsampling filter state.
        ring.push(&vec![[16_384i16, 16_384i16]; 1600], false);
        let mut pre = Vec::new();
        for _ in 0..5 {
            r.fill(160, |s| pre.push(s));
        }
        assert!(r.primed);
        let drained = ring.head(Ordering::Relaxed);
        assert_eq!(ring.tail.load(Ordering::Relaxed), drained);
        assert!(
            (pre.last().unwrap()[0] - 0.5).abs() < 0.05,
            "expected +0.5 before cutoff, got {:?}",
            pre.last()
        );

        // Call `discard_queued` with `tail == head`, then immediately push the new timeline (-0.5).
        ring.discard_queued();
        ring.push(&vec![[-16_384i16, -16_384i16]; 2000], false);

        let mut post = Vec::new();
        r.fill(160, |s| post.push(s));
        let fade_len = r.fade_len;
        // Must fade out from +0.5 to 0 over `fade_len` and then ramp smoothly into -0.5 without
        // emitting a hard ~1.0 discontinuity or leaking old +0.5 low-pass state past fade_len.
        assert!(
            post[fade_len - 1][0].abs() < 1e-4,
            "expected fade-out to silence at exact drain cutoff, got {:?}",
            post[fade_len - 1]
        );
        assert!(
            post[fade_len..].iter().all(|s| s[0] <= 1e-4),
            "pre-cutoff downsampler state leaked past exact-drain discard_queued: {:?}",
            &post[fade_len..fade_len + 8]
        );
        let mut max_step = (post[0][0] - pre.last().unwrap()[0]).abs();
        for w in post.windows(2) {
            max_step = max_step.max((w[1][0] - w[0][0]).abs());
        }
        assert!(
            max_step < 0.08,
            "exact-drain discard_queued caused hard click step {max_step}"
        );
        assert!(
            (post.last().unwrap()[0] - (-0.5)).abs() < 0.05,
            "expected settled -0.5 after cutoff, got {:?}",
            post.last()
        );
    }

    /// A replacement `Resampler` created after `ring.restart()` and a subsequent `discard_queued()`
    /// must still skip pre-cutoff samples rather than treating the pending cutoff as already seen.
    #[test]
    fn replacement_resampler_honors_pending_cutoff_ahead_of_tail() {
        let ring = Arc::new(Ring::new());
        ring.restart();
        // Old timeline pushed after restart, then discarded before the new resampler is constructed.
        ring.push(&vec![[16_384i16, 16_384i16]; 1600], false);
        ring.discard_queued();
        ring.push(&vec![[-16_384i16, -16_384i16]; 2000], false);

        let mut r = Resampler::new(ring.clone(), 48_000);
        let mut out = Vec::new();
        r.fill(480, |s| out.push(s));
        assert!(
            out.iter().all(|s| s[0] <= 1e-4),
            "replacement resampler emitted pre-cutoff positive samples: {:?}",
            &out[..8]
        );
        assert!(
            (out.last().unwrap()[0] - (-0.5)).abs() < 0.05,
            "expected post-cutoff -0.5 samples, got {:?}",
            out.last()
        );
    }

    /// A final backend that fails recoverably before `OPEN_WAIT` reports `waiting = true`
    /// immediately without exiting its retry loop, and recovers once a device becomes available.
    #[test]
    fn quick_recoverable_startup_failure_keeps_retrying() {
        let ready = Arc::new(AtomicBool::new(false));
        let ready_worker = ready.clone();
        let backend = move |ring: &Arc<Ring>, control: &Arc<Control>| -> Started {
            let (ring, ctl) = (ring.clone(), control.clone());
            Player::spawn(control, move |tx| {
                let mut first = Some(tx);
                while !ctl.stopping() {
                    if first.is_none() {
                        ring.restart();
                    }
                    if ready_worker.load(Ordering::Acquire) {
                        ctl.opened.fetch_add(1, Ordering::Relaxed);
                        if let Some(tx) = first.take() {
                            let _ = first_device(tx, &ring, &ctl, Ok(info()));
                        }
                        while !ctl.stopping() {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        return;
                    }
                    if let Some(tx) = first.take() {
                        first_device_retrying(tx, &ctl, "no audio output device".into());
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            })
        };
        let start = Instant::now();
        let mut out = Output::open_by(OutputOptions::default(), Arc::new(Ring::new()), backend)
            .expect("final backend should stay alive retrying");
        assert!(
            start.elapsed() < OPEN_WAIT,
            "retrying startup should not block for OPEN_WAIT"
        );
        assert!(out.waiting);
        assert_eq!(out.opened(), 0);
        assert!(out.describe.contains("no audio output device"));
        out.push(&tone(TICK * 10, 0));

        ready.store(true, Ordering::Release);
        wait_for(|| out.opened() == 1);
        assert_eq!(out.opened(), 1);
        // `ring.restart()` on the retry iteration drops stale queued backlog.
        let ring = out.ring_arc();
        let mut r = Resampler::new(ring.clone(), 48_000);
        r.fill(240, |_| {});
        assert_eq!(
            ring.tail.load(Ordering::Relaxed),
            ring.head(Ordering::Relaxed)
        );
    }

    /// `Ring::push_for_restart` rejects stale handoff PCM atomically when a concurrent
    /// `Ring::restart()` bumped the generation, publishing zero stale samples to callbacks.
    #[test]
    fn push_for_restart_rejects_stale_handoff_without_publishing() {
        let ring = Arc::new(Ring::new());
        let gen0 = ring.restarts();
        assert_eq!(ring.push_for_restart(&tone(64, 0), false, gen0), Some(64));
        assert_eq!(ring.head(Ordering::Relaxed), 64);

        ring.restart();
        let gen1 = ring.restarts();
        assert_ne!(gen0, gen1);
        assert_eq!(ring.tail.load(Ordering::Relaxed), 64);

        // Stale handoff chunk referencing `gen0` must fail without advancing `head` or `keep`.
        assert_eq!(ring.push_for_restart(&tone(2000, 0), true, gen0), None);
        assert_eq!(ring.head(Ordering::Relaxed), 64);
        assert_eq!(ring.keep.load(Ordering::Relaxed), 0);

        // Live push advances `head` cleanly while preserving `gen1`.
        assert_eq!(ring.push(&tone(128, 0), false), 128);
        assert_eq!(ring.restarts(), gen1);
        assert_eq!(ring.head(Ordering::Relaxed), 64 + 128);
    }

    /// If a callback arrives while `discard_queued` is mid-flight (odd `cutoff_gen` after `keep`
    /// was cleared), the seqlock takes its bounded silent fallback instead of running the
    /// backlog-skip path on old long-tick PCM, and applies the cutoff once the discard finishes.
    #[test]
    fn mid_discard_odd_seqlock_avoids_skipping_into_old_long_tick_pcm() {
        let ring = Arc::new(Ring::new());
        let mut r = Resampler::new(ring.clone(), RATE);
        // Queue a long-tick whole burst larger than `TOO_LONG` with constant +0.5 PCM.
        let long_burst = vec![[16_384i16, 16_384i16]; TOO_LONG + TICK * 8];
        let n = ring.push(&long_burst, true);
        assert!(n > TOO_LONG + TICK * 4);
        // Prime and emit one callback cleanly.
        let mut primed = Vec::new();
        r.fill(240, |s| primed.push(s));
        assert!(primed.last().unwrap()[0] > 0.4);
        let tail_before = ring.tail.load(Ordering::Relaxed);

        // Simulate producer mid-discard: odd `cutoff_gen`, updated `cutoff`, cleared `keep`.
        ring.cutoff_gen.store(1, Ordering::Release);
        ring.cutoff.store(n, Ordering::Release);
        ring.keep.store(0, Ordering::Release);

        let mut mid = Vec::new();
        r.fill(240, |s| mid.push(s));
        // Must neither skip backlog nor advance `tail` into old PCM.
        assert_eq!(ring.meters.skips.load(Ordering::Relaxed), 0);
        assert_eq!(ring.tail.load(Ordering::Relaxed), tail_before);
        // After the short fade-out, the rest of the callback is silent.
        assert_eq!(*mid.last().unwrap(), [0.0, 0.0]);

        // Finish the discard (even `cutoff_gen = 2`) and push new timeline (-0.5).
        ring.cutoff_gen.store(2, Ordering::Release);
        let new_pcm = vec![[-16_384i16, -16_384i16]; TICK * 4];
        ring.push(&new_pcm, false);
        let mut after = Vec::new();
        r.fill(240, |s| after.push(s));
        assert!(ring.tail.load(Ordering::Relaxed) >= n);
        assert!(
            after.iter().all(|s| s[0] <= 0.0),
            "old positive PCM leaked after discard completed: {:?}",
            after.iter().find(|s| s[0] > 0.0)
        );
    }

    /// If a worker thread exits (or panics) after `OPEN_WAIT` timed out, `Output::alive()`
    /// transitions to `false` so callers do not stay stuck on a dead audio worker.
    #[test]
    fn output_alive_reports_false_after_late_worker_exit() {
        let ring = Arc::new(Ring::new());
        let gate = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let worker_gate = Arc::clone(&gate);
        let out = Output::open_by(OutputOptions::default(), ring, move |_ring, control| {
            Player::spawn(control, move |_tx| {
                let (lock, cv) = &*worker_gate;
                let mut release = lock.lock().unwrap();
                while !*release {
                    release = cv.wait(release).unwrap();
                }
            })
        })
        .expect("timed-out open returns a waiting Output");
        assert!(out.waiting);
        assert!(out.alive());

        {
            let (lock, cv) = &*gate;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while out.alive() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            !out.alive(),
            "Output::alive() must become false once the worker thread exits"
        );
    }

    /// Simulates push-woken direct WASAPI shared mode (`DirectShared`) for `seconds` of 60 Hz
    /// game pushes (up to `jitter` µs late) against periodic engine pulls of `period` device
    /// frames at `device_rate` starting at `phase_us` offset, returning
    /// `(stats, device_underruns, mean_ring_ms, mean_total_push_to_pull_ms)`.
    fn simulate_direct(
        device_rate: u32,
        period: u32,
        buffer: u32,
        phase_us: u64,
        jitter: u64,
        seconds: u64,
    ) -> (OutputStats, u32, f64, f64) {
        let ring = Arc::new(Ring::new());
        let mut direct = DirectShared::try_new(
            ring.clone(),
            device_rate,
            period,
            buffer,
            period.min(buffer),
        )
        .unwrap();
        let per_tick = 32_000.0 / 59.94;
        let mut pushed = 0.0f64;
        let mut rng = 0x9E37_79B9u32 ^ (period.wrapping_mul(2654435761)) ^ (phase_us as u32);
        let mut late = |max: u64| {
            if max == 0 {
                return 0;
            }
            rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            u64::from(rng >> 8) % (max + 1)
        };
        let period_us = f64::from(period) * 1e6 / f64::from(device_rate);
        let mut padding = period.min(buffer);
        let mut device_underruns = 0u32;
        let mut last_pull_us = 0.0f64;
        let (mut tick, mut pull) = (0u64, 1u64);
        let mut tick_at = 0u64;
        let mut pull_at = phase_us.max(1);
        let (mut ring_sum, mut total_sum, mut n) = (0.0f64, 0.0f64, 0u32);

        while tick_at < seconds * 1_000_000 {
            if tick_at <= pull_at {
                let now_us = tick_at as f64;
                let elapsed_us = (now_us - last_pull_us).clamp(0.0, period_us);
                let rem_in_period = period
                    .saturating_sub(((elapsed_us * f64::from(device_rate)) / 1e6).floor() as u32);
                let ring_before = ring.head(Ordering::Relaxed) - ring.tail.load(Ordering::Relaxed);
                let k = ((pushed + per_tick) as usize) - pushed as usize;
                ring.push(&tone(k, pushed as usize), false);
                pushed += per_tick;

                if tick_at > seconds * 500_000 {
                    let ring_ms = ring_before as f64 * 1000.0 / f64::from(RATE);
                    let dev_ms =
                        f64::from(padding + rem_in_period) * 1000.0 / f64::from(device_rate);
                    ring_sum += ring_ms;
                    total_sum += ring_ms + dev_ms;
                    n += 1;
                }

                // Push event wakes the render thread immediately on every tick push (measuring
                // exact push-to-pull latency and draining straight into WASAPI up to `queue_cap`).
                let plan = direct.plan(padding, rem_in_period, false, 0);
                if plan.frames > 0 {
                    let mut emitted = 0u32;
                    direct.emit(&plan, |_| emitted += 1);
                    assert_eq!(emitted, plan.frames);
                    padding = padding.checked_add(plan.frames).unwrap();
                    assert!(padding <= buffer, "overfilled device buffer");
                }

                tick += 1;
                tick_at = tick * 16_667 + late(jitter);
            } else {
                // WASAPI engine pulls one period of frames.
                if direct.resampler.primed && padding < period {
                    device_underruns += 1;
                }
                padding = padding.saturating_sub(period);
                last_pull_us = pull_at as f64;
                let plan = direct.plan(padding, period, true, 1);
                if plan.frames > 0 {
                    let mut emitted = 0u32;
                    direct.emit(&plan, |_| emitted += 1);
                    assert_eq!(emitted, plan.frames);
                    padding = padding.checked_add(plan.frames).unwrap();
                    assert!(padding <= buffer, "overfilled device buffer");
                }
                pull += 1;
                pull_at = phase_us + (pull as f64 * period_us) as u64;
            }
        }
        (
            ring.stats(),
            device_underruns,
            ring_sum / f64::from(n),
            total_sum / f64::from(n),
        )
    }

    /// On a 10 ms-locked WASAPI shared engine (480 frames @ 48 kHz, 1056-frame buffer),
    /// push-woken direct fills collapse the ring+device queue from ~32 ms down to ~12-14 ms
    /// across both worst-case tick/engine phases without underruns under 1.5 ms jitter.
    #[test]
    fn direct_shared_10ms_locked_collapses_latency_without_underruns() {
        for phase_us in [10, 3_333, 6_667, 9_990] {
            let (stats, dev_underruns, ring_ms, total_ms) =
                simulate_direct(48_000, 480, 1056, phase_us, 1_500, 30);
            assert_eq!(dev_underruns, 0, "phase {phase_us} us: device underran");
            assert_eq!(stats.underruns, 0, "phase {phase_us} us: reported underrun");
            assert_eq!(stats.skips, 0, "phase {phase_us} us: skipped backlog");
            assert!(
                ring_ms < 1.5,
                "phase {phase_us} us: ring_ms={ring_ms:.2} should drain straight to WASAPI"
            );
            assert!(
                total_ms < 14.5,
                "phase {phase_us} us: total push-to-pull latency {total_ms:.2} ms exceeded 14.5 ms"
            );
        }
    }

    /// On low-latency `IAudioClient3` endpoints (2.67 ms @ 48 kHz and 2.0 ms @ 96 kHz),
    /// push-woken direct mode stays well under 10 ms total with zero underruns under 1.5 ms jitter.
    #[test]
    fn direct_shared_low_latency_client3_stays_sub_10ms() {
        for (rate, period, buffer, max_ms) in [
            (48_000, 128, 256, 7.5),
            (96_000, 192, 384, 7.0),
            (44_100, 441, 970, 14.5),
        ] {
            let (stats, dev_underruns, ring_ms, total_ms) =
                simulate_direct(rate, period, buffer, 500, 1_500, 30);
            assert_eq!(dev_underruns, 0, "{rate}/{period}: device underran");
            assert_eq!(stats.underruns, 0, "{rate}/{period}: reported underrun");
            assert_eq!(stats.skips, 0, "{rate}/{period}: skipped");
            assert!(
                total_ms < max_ms,
                "{rate}/{period}: total push-to-pull latency {total_ms:.2} ms (ring {ring_ms:.2} ms) >= {max_ms:.2} ms"
            );
        }
    }

    /// On a 96 kHz / 2 ms endpoint, consumer preemption or short tick underruns bump the adaptive
    /// margin (keeping healthy endpoints at the 2 ms floor), a long stall reverts its bump, and a
    /// minute of calm playback decays the margin back down.
    #[test]
    fn direct_shared_96khz_2ms_adaptive_margin_recovers_and_decays() {
        let ring = Arc::new(Ring::new());
        let mut direct = DirectShared::try_new(ring.clone(), 96_000, 192, 384, 192).unwrap();
        assert_eq!(direct.queue_cap(), 384);
        assert_eq!(direct.resampler.margin, MARGIN);

        // Prime with 2 ticks of tone.
        ring.push(&tone(2 * TICK, 0), false);
        let plan = direct.plan(0, 192, true, 1);
        assert!(direct.resampler.primed);
        assert_eq!(plan.frames, 384);
        direct.emit(&plan, |_| {});
        assert_eq!(ring.stats().underruns, 0);

        // 1. Consumer preemption: 3 periods elapsed (576 frames needed) with only 384 queued
        // while Ring still holds samples -> bumps margin, arms fade-in, keeps playing.
        let plan = direct.plan(0, 192, true, 3);
        assert_eq!(ring.stats().underruns, 1);
        assert_eq!(direct.resampler.margin, MARGIN + MARGIN_STEP);
        assert!(direct.resampler.primed);
        assert_eq!(direct.resampler.fade_in_rem, direct.resampler.fade_len);
        assert_eq!(plan.frames, 384);
        let mut resumed = Vec::new();
        direct.emit(&plan, |s| resumed.push(s));
        assert!(
            resumed[0][0].abs() < 1e-4,
            "preemption recovery should fade in from 0, got {:?}",
            resumed[0]
        );

        // 2. Drain Ring completely and starve for > 2 ticks (a host stall): underrun bumps margin
        // transiently, then re-priming after > 2 ticks reverts that stall's bump.
        let margin_before_stall = direct.resampler.margin;
        ring.tail
            .store(ring.head(Ordering::Relaxed), Ordering::Release);
        let _ = direct.plan(0, 192, true, 3); // drains last_padding_after_write=384 -> starved
        assert!(!direct.resampler.primed);
        assert_eq!(direct.resampler.margin, margin_before_stall + MARGIN_STEP);
        for _ in 0..25 {
            // 25 * 2 ms = 50 ms > 2 ticks of silence
            let p = direct.plan(0, 192, true, 1);
            assert_eq!(p.frames, 0);
        }
        assert!(ring.silent_total() >= Duration::from_millis(45));
        ring.push(&tone(3 * TICK, 10_000), false);
        let p = direct.plan(0, 192, false, 0);
        assert!(direct.resampler.primed);
        assert_eq!(
            direct.resampler.margin, margin_before_stall,
            "stall > 2 ticks must not permanently raise margin"
        );
        direct.emit(&p, |_| {});

        // 3. 60 seconds of calm playback decays `margin_before_stall` back down to `MARGIN`.
        let mut cursor = 20_000usize;
        for _ in 0..30_500 {
            if ring.head(Ordering::Relaxed) - ring.tail.load(Ordering::Relaxed) < TICK {
                ring.push(&tone(TICK, cursor), false);
                cursor += TICK;
            }
            let p = direct.plan(192, 192, true, 1);
            direct.emit(&p, |_| {});
        }
        assert_eq!(
            direct.resampler.margin, MARGIN,
            "margin should decay back to floor after 60 s calm"
        );
    }

    /// `DirectShared` honors `push_long` without skips and handles `discard_queued` with an
    /// immediate `tail` advance (`has_pending_discard() == false`) plus clickless fade-out/in.
    #[test]
    fn direct_shared_discard_queued_and_long_tick_behavior() {
        let ring = Arc::new(Ring::new());
        let mut direct = DirectShared::try_new(ring.clone(), 48_000, 480, 1056, 480).unwrap();

        // Queue a 1.5 s long tick of +0.5 and verify zero skips and bounded device writes.
        ring.push(&vec![[16_384i16, 16_384i16]; 48_000], true);
        let p = direct.plan(0, 480, true, 1);
        assert_eq!(p.frames, direct.queue_cap());
        assert_eq!(ring.stats().skips, 0);
        let mut pre = Vec::new();
        direct.emit(&p, |s| pre.push(s));
        assert!((pre.last().unwrap()[0] - 0.5).abs() < 1e-3);

        // Discard queued old timeline and push new timeline (-0.5).
        ring.discard_queued();
        assert!(ring.has_pending_discard());
        ring.push(&vec![[-16_384i16, -16_384i16]; 4 * TICK], false);

        let p = direct.plan(96, 480, true, 1);
        assert!(
            !ring.has_pending_discard(),
            "direct plan must advance tail immediately to clear pending discard"
        );
        assert!(p.fade_out_frames > 0 && p.audio_frames > 0);
        let mut transition = Vec::new();
        direct.emit(&p, |s| transition.push(s));
        let fade_len = direct.resampler.fade_len;
        assert!(transition[fade_len - 1][0].abs() < 1e-4);
        assert!(transition[fade_len..].iter().all(|s| s[0] <= 1e-4));
        assert!((transition.last().unwrap()[0] - (-0.5)).abs() < 1e-3);
    }

    /// Verifies `direct_queue_cap` sizing across standard/low-latency endpoints and confirms
    /// `playable_frames` never exhausts `Ring` across sub-32 kHz through 96 kHz device rates.
    #[test]
    fn direct_queue_cap_and_playable_frames_edge_cases() {
        assert_eq!(direct_queue_cap(480, 1056, 48_000, MARGIN), 576);
        assert_eq!(direct_queue_cap(128, 256, 48_000, MARGIN), 224);
        assert_eq!(direct_queue_cap(192, 384, 96_000, MARGIN), 384);
        assert_eq!(direct_queue_cap(441, 970, 44_100, MARGIN), 530);
        assert_eq!(direct_queue_cap(480, 1056, 48_000, MARGIN_MAX), 1056);
        assert_eq!(direct_queue_cap(480, 200, 48_000, MARGIN), 200);

        for device_rate in [8_000u32, 16_000, 32_000, 44_100, 48_000, 96_000] {
            let step = f64::from(RATE) / f64::from(device_rate);
            for avail in 0..=40 {
                for frac in [0.0, 0.25, 0.5, 0.99] {
                    let k = playable_frames(avail, frac, step, 1024);
                    // Simulate stepping `k` frames and ensure every frame has `r + 1 < avail`
                    // and never ends in `ran_dry`.
                    let mut r = 0usize;
                    let mut f = frac;
                    for _ in 0..k {
                        assert!(
                            r + 1 < avail,
                            "rate={device_rate} avail={avail} frac={frac} k={k}: r={r} overflow"
                        );
                        f += step;
                        while f >= 1.0 && r < avail {
                            f -= 1.0;
                            r += 1;
                        }
                        assert!(
                            f < 1.0,
                            "rate={device_rate} avail={avail} frac={frac} k={k}: hit ran_dry"
                        );
                    }
                }
            }
        }
    }

    /// `cpal_buffer_candidates` puts the proven 5 ms target first, followed by power-of-two
    /// fallbacks, respects `[min, max]` constraints, and deduplicates clamped values.
    #[test]
    fn cpal_buffer_candidates_prefers_5ms_first_with_pow2_fallbacks() {
        let range = |min, max| cpal::SupportedBufferSize::Range { min, max };
        assert_eq!(
            cpal_buffer_candidates(48_000, &range(14, 4096)),
            vec![240, 256, 128]
        );
        assert_eq!(
            cpal_buffer_candidates(44_100, &range(14, 4096)),
            vec![220, 256, 128]
        );
        assert_eq!(
            cpal_buffer_candidates(96_000, &range(14, 8192)),
            vec![480, 512, 256]
        );
        assert_eq!(cpal_buffer_candidates(48_000, &range(256, 4096)), vec![256]);
        assert_eq!(cpal_buffer_candidates(48_000, &range(32, 96)), vec![96]);
        assert_eq!(
            cpal_buffer_candidates(48_000, &cpal::SupportedBufferSize::Unknown),
            Vec::<u32>::new()
        );
    }

    /// Moving `stream.play()` inside the candidate loop ensures a `play()` failure drops that
    /// stream immediately before building the next buffer candidate, and falls through cleanly to
    /// later `Fixed` candidates and finally `Default`.
    #[test]
    fn open_cpal_play_failure_drops_stream_and_falls_through_to_next_candidate() {
        struct MockStream {
            size: cpal::BufferSize,
            live_count: Arc<AtomicUsize>,
        }
        impl Drop for MockStream {
            fn drop(&mut self) {
                self.live_count.fetch_sub(1, Ordering::SeqCst);
            }
        }

        let live = Arc::new(AtomicUsize::new(0));
        let mut built = Vec::new();
        let mut restarts = 0usize;
        let (stream, chosen) = open_cpal_with_candidates(
            &[240, 256, 128],
            || false,
            || restarts += 1,
            |buf_size| {
                // Previous failed stream must already be dropped before building the next one.
                assert_eq!(
                    live.load(Ordering::SeqCst),
                    0,
                    "previous stream still alive when building {buf_size:?}"
                );
                built.push(buf_size);
                live.fetch_add(1, Ordering::SeqCst);
                Ok(MockStream {
                    size: buf_size,
                    live_count: live.clone(),
                })
            },
            |s| match s.size {
                cpal::BufferSize::Fixed(240) => Err("PipeWire rejected 240 on play()".into()),
                cpal::BufferSize::Fixed(256) => Ok(()),
                other => panic!("unexpected play() attempt for {other:?}"),
            },
        )
        .expect("second candidate should succeed after first play() failed");

        assert_eq!(chosen, Some(256));
        assert_eq!(
            built,
            vec![cpal::BufferSize::Fixed(240), cpal::BufferSize::Fixed(256)]
        );
        assert_eq!(restarts, 2);
        assert_eq!(live.load(Ordering::SeqCst), 1);
        drop(stream);
        assert_eq!(live.load(Ordering::SeqCst), 0);

        // If every `Fixed` candidate fails `play()`, fall through to `BufferSize::Default`.
        let mut built_default = Vec::new();
        let (stream, chosen) = open_cpal_with_candidates(
            &[240, 256],
            || false,
            || {},
            |buf_size| {
                assert_eq!(live.load(Ordering::SeqCst), 0);
                built_default.push(buf_size);
                live.fetch_add(1, Ordering::SeqCst);
                Ok(MockStream {
                    size: buf_size,
                    live_count: live.clone(),
                })
            },
            |s| match s.size {
                cpal::BufferSize::Default => Ok(()),
                _ => Err("fixed buffer rejected on play()".into()),
            },
        )
        .expect("Default buffer should succeed after Fixed candidates fail play()");
        assert_eq!(chosen, None);
        assert_eq!(
            built_default,
            vec![
                cpal::BufferSize::Fixed(240),
                cpal::BufferSize::Fixed(256),
                cpal::BufferSize::Default,
            ]
        );
        drop(stream);
        assert_eq!(live.load(Ordering::SeqCst), 0);
    }

    /// When `Player::close` times out with the old worker still running, `switch_backend_ring`
    /// allocates a brand-new `Arc<Ring>` (preserving volume and advancing the restart generation)
    /// and installs it in `ring_slot` so the replacement consumer NEVER shares a `Ring` with the
    /// lingering old worker.
    #[test]
    fn timed_out_worker_close_allocates_fresh_ring_for_replacement_consumer() {
        use std::sync::Condvar;

        let initial_ring = Arc::new(Ring::new());
        initial_ring.set_gain(0.42);
        let gen_before = initial_ring.restarts();
        let ring_slot = Mutex::new(initial_ring.clone());

        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let worker_gate = gate.clone();
        let old_ring_seen = initial_ring.clone();
        let old_ctl = Arc::new(Control::new(OutputOptions::default()));
        let old_ctl_worker = old_ctl.clone();
        let (mut old_player, first) = Player::spawn(&old_ctl, move |tx| {
            old_ctl_worker.opened.fetch_add(1, Ordering::Relaxed);
            let _ = tx.send(First::Opened(info()));
            // Simulate a stuck backend worker that ignores `stopping()` while still owning
            // `old_ring_seen` (and consuming from it once unblocked).
            let (lock, cv) = &*worker_gate;
            let mut release = lock.lock().unwrap();
            while !*release {
                release = cv.wait(release).unwrap();
            }
            let mut r = Resampler::new(old_ring_seen, 48_000);
            r.fill(128, |_| {});
        })
        .expect("old worker opened");
        assert!(matches!(first, FirstState::Opened(_)));

        // Switch backend while old worker is stuck -> close times out and must allocate a fresh Ring.
        let replacement_ring =
            switch_backend_ring(&ring_slot, &mut old_player, Duration::from_millis(30));
        assert!(
            !Arc::ptr_eq(&initial_ring, &replacement_ring),
            "replacement consumer must NEVER share the old Ring after a timed-out close"
        );
        let active_ring = ring_slot.lock().unwrap().clone();
        assert!(
            Arc::ptr_eq(&active_ring, &replacement_ring),
            "Output's ring slot must point to the newly allocated Ring"
        );
        assert_eq!(replacement_ring.gain(), 0.42, "volume must carry over");
        assert_eq!(
            replacement_ring.restarts(),
            gen_before.wrapping_add(1),
            "restart generation must advance monotonically"
        );

        // Producer pushes into the replacement ring are consumed independently of the stuck worker.
        replacement_ring.push(&tone(2 * TICK, 0), false);
        let mut new_consumer = Resampler::new(replacement_ring.clone(), 48_000);
        let mut played = Vec::new();
        new_consumer.fill(480, |s| played.push(s));
        assert!(played.iter().any(|s| *s != [0.0; 2]));
        assert_eq!(initial_ring.head(Ordering::Relaxed), 0);

        // Unblock the old stuck worker and let it finish cleanly.
        {
            let (lock, cv) = &*gate;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while !old_player.control.exited.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(old_player.control.exited.load(Ordering::Acquire));

        // Clean close (worker joined cleanly) MUST ALSO allocate a fresh Ring (e.g. a poisoned
        // ASIO worker joins while a hung callback can still hold a clone of the old Ring).
        let gen_before_clean = replacement_ring.restarts();
        let leaked_callback_ring = replacement_ring.clone();
        let clean_ctl = Arc::new(Control::new(OutputOptions::default()));
        let clean_ctl_worker = clean_ctl.clone();
        let (mut clean_player, _) = Player::spawn(&clean_ctl, move |tx| {
            clean_ctl_worker.opened.fetch_add(1, Ordering::Relaxed);
            let _ = tx.send(First::Opened(info()));
            while !clean_ctl_worker.stopping() {
                std::thread::sleep(Duration::from_millis(5));
            }
        })
        .expect("clean worker opened");
        let fresh_after_clean = switch_backend_ring(&ring_slot, &mut clean_player, CLOSE_WAIT);
        assert!(
            !Arc::ptr_eq(&fresh_after_clean, &replacement_ring),
            "backend switch must ALWAYS allocate a fresh Ring even when the old worker joined cleanly"
        );
        assert!(
            !Arc::ptr_eq(&fresh_after_clean, &leaked_callback_ring),
            "replacement consumer must never share the Ring held by a leaked callback"
        );
        assert!(Arc::ptr_eq(&ring_slot.lock().unwrap(), &fresh_after_clean));
        assert_eq!(fresh_after_clean.gain(), 0.42);
        assert_eq!(
            fresh_after_clean.restarts(),
            gen_before_clean.wrapping_add(1)
        );
    }

    /// Even when a wedged ASIO worker hangs forever inside vendor `init()`/`stop()` and never
    /// exits, [`Output::alive`] enforces the external startup-progress deadline outside the vendor
    /// thread so recovery tears down and falls back to WASAPI on a fresh [`Ring`], while healthy
    /// playback (first callback seen) or in-thread WASAPI fallback stays alive past the deadline.
    #[test]
    fn asio_external_startup_watchdog_marks_wedged_worker_dead_for_fallback() {
        use std::sync::Condvar;

        #[cfg(windows)]
        let _slot_guard = asio::test_slot_lock();
        #[cfg(windows)]
        struct SlotCleanup;
        #[cfg(windows)]
        impl Drop for SlotCleanup {
            fn drop(&mut self) {
                asio::reset_test_slot();
            }
        }
        #[cfg(windows)]
        let _slot_cleanup = SlotCleanup;

        let asio_opts = OutputOptions {
            asio: true,
            ..OutputOptions::default()
        };

        // 1. Wedged ASIO worker that acquired the slot and never delivers a callback (simulating
        // hung vendor `createBuffers()`/`start()`).
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let worker_gate = gate.clone();
        let control = Arc::new(Control::with_asio_deadline(
            asio_opts.clone(),
            Duration::from_millis(120),
        ));
        control.owns_asio_slot.store(true, Ordering::Release);
        let out = Output::open_by_with_control(
            asio_opts.clone(),
            Arc::new(Ring::new()),
            control.clone(),
            move |_ring, ctl| {
                Player::spawn(ctl, move |tx| {
                    // Send `Opened` immediately so the test does not block on `OPEN_WAIT`, then
                    // wedge forever without ever firing a real audio callback.
                    let _ = tx.send(First::Opened(info()));
                    let (lock, cv) = &*worker_gate;
                    let mut done = lock.lock().unwrap();
                    while !*done {
                        done = cv.wait(done).unwrap();
                    }
                })
            },
        )
        .expect("wedged ASIO test output spawned");

        struct GateCleanup(Arc<(Mutex<bool>, Condvar)>);
        impl Drop for GateCleanup {
            fn drop(&mut self) {
                let (lock, cv) = &*self.0;
                *lock.lock().unwrap() = true;
                cv.notify_all();
            }
        }
        let _gate_cleanup = GateCleanup(gate);

        assert!(
            out.alive(),
            "ASIO output should still be alive before startup deadline"
        );
        std::thread::sleep(Duration::from_millis(160));
        assert!(
            !out.alive(),
            "external startup watchdog must mark wedged ASIO output dead past deadline"
        );
        assert!(
            !out.alive(),
            "alive() must remain false on subsequent ticks"
        );
        assert!(control.asio_fallback.load(Ordering::Acquire));
        assert!(out.fell_back_from_asio());
        assert!(control.stopping());
        #[cfg(windows)]
        assert!(
            !asio::is_slot_poisoned(),
            "external watchdog abandons only its own Output and leaves slot poisoning to owner teardown"
        );
        drop(out);

        // 2. Active ASIO worker delivering real callbacks stays alive past startup deadline.
        let ok_ctl = Arc::new(Control::with_asio_deadline(
            asio_opts.clone(),
            Duration::from_millis(40),
        ));
        let ok_out = Output::open_by_with_control(
            asio_opts.clone(),
            Arc::new(Ring::new()),
            ok_ctl.clone(),
            |_ring, ctl| {
                let wctl = ctl.clone();
                Player::spawn(ctl, move |tx| {
                    let _ = tx.send(First::Opened(info()));
                    wctl.record_asio_callback();
                    while !wctl.stopping() {
                        wctl.record_asio_callback();
                        std::thread::sleep(Duration::from_millis(5));
                    }
                })
            },
        )
        .expect("healthy ASIO test output spawned");
        std::thread::sleep(Duration::from_millis(80));
        assert!(
            ok_out.alive(),
            "ASIO output that delivered audio callbacks must stay alive past startup deadline"
        );
        drop(ok_out);

        // 3. ASIO worker that already transitioned in-thread to WASAPI fallback stays alive.
        let fb_ctl = Arc::new(Control::with_asio_deadline(
            asio_opts.clone(),
            Duration::from_millis(40),
        ));
        let fb_out = Output::open_by_with_control(
            asio_opts,
            Arc::new(Ring::new()),
            fb_ctl.clone(),
            |_ring, ctl| {
                let wctl = ctl.clone();
                Player::spawn(ctl, move |tx| {
                    let _ = tx.send(First::Opened(info()));
                    wctl.asio_fallback.store(true, Ordering::Release);
                    while !wctl.stopping() {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                })
            },
        )
        .expect("fallback test output spawned");
        std::thread::sleep(Duration::from_millis(80));
        assert!(
            fb_out.alive(),
            "in-thread WASAPI fallback must stay alive past ASIO startup deadline"
        );
        drop(fb_out);
    }

    /// Even after an ASIO driver delivers healthy callbacks past startup, if callbacks later stall
    /// and vendor `stop()` blocks forever on the STA thread, [`Output::alive`] must still detect
    /// the post-playback stall externally, return `false`, and mark WASAPI fallback.
    #[test]
    fn asio_external_watchdog_detects_post_playback_stall_with_blocked_stop() {
        use std::sync::Condvar;

        #[cfg(windows)]
        let _slot_guard = asio::test_slot_lock();
        #[cfg(windows)]
        struct SlotCleanup;
        #[cfg(windows)]
        impl Drop for SlotCleanup {
            fn drop(&mut self) {
                asio::reset_test_slot();
            }
        }
        #[cfg(windows)]
        let _slot_cleanup = SlotCleanup;

        let asio_opts = OutputOptions {
            asio: true,
            ..OutputOptions::default()
        };

        let playing = Arc::new(AtomicBool::new(true));
        let stop_gate = Arc::new((Mutex::new(false), Condvar::new()));
        let worker_playing = playing.clone();
        let worker_stop_gate = stop_gate.clone();

        let control = Arc::new(Control::with_asio_deadlines(
            asio_opts.clone(),
            Duration::from_millis(80),
            Duration::from_millis(120),
        ));
        control.owns_asio_slot.store(true, Ordering::Release);

        let out = Output::open_by_with_control(
            asio_opts.clone(),
            Arc::new(Ring::new()),
            control.clone(),
            move |_ring, ctl| {
                let wctl = ctl.clone();
                Player::spawn(ctl, move |tx| {
                    let _ = tx.send(First::Opened(info()));
                    // Phase 1: healthy playback callbacks advancing `asio_last_callback_ms`.
                    while worker_playing.load(Ordering::Acquire) {
                        wctl.record_asio_callback();
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    // Phase 2: callbacks stopped and vendor `stop()` hangs indefinitely on the STA
                    // thread before `asio_fallback` can be set in-thread.
                    let (lock, cv) = &*worker_stop_gate;
                    let mut release = lock.lock().unwrap();
                    while !*release {
                        release = cv.wait(release).unwrap();
                    }
                })
            },
        )
        .expect("post-playback stall test output spawned");

        struct Cleanup {
            playing: Arc<AtomicBool>,
            stop_gate: Arc<(Mutex<bool>, Condvar)>,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                self.playing.store(false, Ordering::Release);
                let (lock, cv) = &*self.stop_gate;
                *lock.lock().unwrap() = true;
                cv.notify_all();
            }
        }
        let _cleanup = Cleanup {
            playing: playing.clone(),
            stop_gate,
        };

        // Stay alive well past the 80 ms startup deadline while callbacks are actively firing.
        std::thread::sleep(Duration::from_millis(130));
        assert!(control.asio_first_callback_seen.load(Ordering::Acquire));
        assert!(
            out.alive(),
            "healthy ASIO playback must stay alive past startup deadline"
        );

        // Stall callbacks and wedge inside simulated vendor `stop()`.
        playing.store(false, Ordering::Release);
        std::thread::sleep(Duration::from_millis(180));
        assert!(
            !out.alive(),
            "external watchdog must detect post-playback callback stall even when stop() hangs"
        );
        assert!(
            !out.alive(),
            "alive() must remain false on subsequent ticks after post-playback stall"
        );
        assert!(control.asio_fallback.load(Ordering::Acquire));
        assert!(out.fell_back_from_asio());
        assert!(control.stopping());
        #[cfg(windows)]
        assert!(
            !asio::is_slot_poisoned(),
            "external watchdog abandons only its own Output and leaves slot poisoning to owner teardown"
        );
        drop(out);

        // Verify a non-owning Control hitting its deadline marks fallback/dead WITHOUT poisoning
        // the ASIO slot.
        #[cfg(windows)]
        asio::reset_test_slot();
        let waiter_ctl = Arc::new(Control::with_asio_deadlines(
            asio_opts,
            Duration::from_millis(30),
            Duration::from_millis(30),
        ));
        assert!(!waiter_ctl.owns_asio_slot.load(Ordering::Acquire));
        std::thread::sleep(Duration::from_millis(50));
        assert!(!waiter_ctl.check_asio_progress_deadline(true));
        assert!(waiter_ctl.asio_fallback.load(Ordering::Acquire));
        assert!(waiter_ctl.stopping());
        #[cfg(windows)]
        assert!(
            !asio::is_slot_poisoned(),
            "non-owning opener timing out must NEVER poison an active ASIO slot"
        );
    }
}
