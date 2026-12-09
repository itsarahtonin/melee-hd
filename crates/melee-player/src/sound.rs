//! The match's sound: the match starts with the boot's audio setup (melee-sim's `game::boot`),
//! which the mixer sees from its first frame; each tick's audio frames are then mixed
//! (`melee_audio::Mixer`) and queued on the output device. A long tick's (a scene's load, which
//! runs the load's whole length on Melee's timeline) are queued to play whole, as the player
//! waits that long before its next tick (`jit::Scheduler::took`).

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

use melee_audio::{Mixer, Output, OutputOptions, OutputStats};
use melee_data::archive::Archives;
use melee_sim::game::session::{Session, Setup};
use melee_sim::game::vs_match::{DiscFile, Match, Settings};

/// Optional mid-tick chunk observer for real-time audio-hitch tests.
pub type ChunkSink<'a> = &'a mut dyn FnMut(&[[i16; 2]]);

/// How the output device is opened (`--audio-exclusive`, `--audio-asio`, the settings panel's Audio).
static OPTIONS: Mutex<OutputOptions> = Mutex::new(OutputOptions {
    exclusive: false,
    asio: false,
    device: None,
});
/// The volume, in percent.
static VOLUME: AtomicU32 = AtomicU32::new(100);
/// The music's volume within it, in percent.
static MUSIC: AtomicU32 = AtomicU32::new(100);
/// Whether a sound effect starts a mix frame sooner where it can (the panel's Early sound
/// effects, on by default: minimum latency is the default).
static EARLY: AtomicBool = AtomicBool::new(true);

/// Opens the matches' output devices this way from now on.
pub fn set_output(options: OutputOptions) {
    *OPTIONS.lock().unwrap_or_else(|e| e.into_inner()) = options;
}

/// Plays the matches' sound at `percent` of its volume from now on.
pub fn set_volume(percent: u32) {
    VOLUME.store(percent.min(100), Ordering::Relaxed);
}

/// Plays the music at `percent` of its volume within the volume from the next tick's mix: the
/// stream's voices scaled in the mix (`Mixer::set_music`), on the same curve as the volume.
pub fn set_music(percent: u32) {
    MUSIC.store(percent.min(100), Ordering::Relaxed);
}

/// Starts each sound effect a mix frame (5 ms) sooner where it can, from the next tick's mix
/// (`Mixer::set_early`); off, the mix is the console's.
pub fn set_early(on: bool) {
    EARLY.store(on, Ordering::Relaxed);
}

/// What the samples are multiplied by at `percent`: the square, which a listener hears as
/// about even steps (50% is a quarter, 12 dB down); 100% plays the mix as it is.
pub fn gain(percent: u32) -> f32 {
    let v = percent.min(100) as f32 / 100.0;
    v * v
}

/// What the music's voices are scaled by: the music's volume on the volume's curve.
fn music_gain() -> f32 {
    gain(MUSIC.load(Ordering::Relaxed))
}

fn options() -> OutputOptions {
    OPTIONS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// How long the sound fades in after a replay viewer's seek or pause ([`Sound::fade_in`]): 20 ms
/// of samples.
pub const FADE: usize = 640;

/// Advances `mixer` through all frames logged in `audio` as [`Sound::mix`] does (the music's
/// volume and early starts as they're set) without unpacking output PCM: a replay viewer's
/// keyframes built ahead advance their own mixer's copy this way (`viewer::Ahead`).
pub fn mix_discard_with(mixer: &mut Mixer, audio: &mut melee_sim::audio::Audio, data: &Archives) {
    mixer.set_music(music_gain());
    mixer.set_early(EARLY.load(Ordering::Relaxed));
    mixer.mix_discard(audio, data);
}

/// How many audio frames logged inside one tick trigger mid-tick streaming even when the tick
/// did not start with `scene.ending != 0` (e.g. a trophy model loading mid-scene: 6 frames =
/// 30 ms > 1.5 ticks, so the tick is guaranteed long).
const STREAM_THRESHOLD: usize = 6;

/// Post-handoff/seek audio waiting for the audio callback to publish a pending ring discard so
/// the first new-timeline samples are not dropped against a full ring.
const MAX_HANDOFF_PENDING: usize = melee_audio::output::RATE as usize / 2;

#[derive(Default)]
struct HandoffQueue {
    samples: Vec<[i16; 2]>,
    /// Run-length encoding of `(len, is_long)` covering `samples`, coalescing adjacent runs.
    runs: Vec<(usize, bool)>,
    /// Output device restart counter observed when the queued samples were buffered; a change
    /// means the device restarted to play only newest samples, so held samples are stale.
    restart_gen: u64,
}

trait HandoffSink {
    fn restarts(&self) -> u64;
    fn push_chunk(
        &mut self,
        chunk: &[[i16; 2]],
        is_long: bool,
        expected_restarts: Option<u64>,
    ) -> Option<usize>;
    fn has_pending_discard(&self) -> bool;
}

impl HandoffSink for Output {
    fn restarts(&self) -> u64 {
        Output::restarts(self)
    }

    fn push_chunk(
        &mut self,
        chunk: &[[i16; 2]],
        is_long: bool,
        expected_restarts: Option<u64>,
    ) -> Option<usize> {
        match expected_restarts {
            Some(restart_gen) => self.push_for_restart(chunk, is_long, restart_gen),
            None => Some(if is_long {
                self.push_long(chunk)
            } else {
                self.push(chunk)
            }),
        }
    }

    fn has_pending_discard(&self) -> bool {
        Output::has_pending_discard(self)
    }
}

impl HandoffQueue {
    fn clear(&mut self) {
        self.samples.clear();
        self.runs.clear();
    }

    fn append(&mut self, chunk: &[[i16; 2]], long: bool, restarts: u64) {
        let room = MAX_HANDOFF_PENDING.saturating_sub(self.samples.len());
        let take = chunk.len().min(room);
        if take == 0 {
            return;
        }
        if self.runs.is_empty() {
            self.restart_gen = restarts;
        }
        self.samples.extend_from_slice(&chunk[..take]);
        if let Some(last) = self.runs.last_mut()
            && last.1 == long
        {
            last.0 += take;
        } else {
            self.runs.push((take, long));
        }
    }

    fn drain_front(&mut self, sent: usize) {
        if sent == 0 {
            return;
        }
        self.samples.drain(..sent);
        let mut rem = sent;
        while rem > 0 && !self.runs.is_empty() {
            if self.runs[0].0 <= rem {
                rem -= self.runs[0].0;
                self.runs.remove(0);
            } else {
                self.runs[0].0 -= rem;
                rem = 0;
            }
        }
    }

    fn push_to(&mut self, played: &[[i16; 2]], long: bool, sink: &mut impl HandoffSink) {
        let cur_restarts = sink.restarts();
        if !self.runs.is_empty() && cur_restarts != self.restart_gen {
            self.clear();
        }
        fn try_push(
            sink: &mut impl HandoffSink,
            chunk: &[[i16; 2]],
            is_long: bool,
            expected_restarts: Option<u64>,
        ) -> Option<(usize, bool)> {
            let mut sent = sink.push_chunk(chunk, is_long, expected_restarts)?;
            if sent == chunk.len() {
                return Some((sent, false));
            }
            // Observe `has_pending_discard` once per short write so a callback publishing the
            // discard between two checks triggers a retry instead of dropping unsent PCM.
            let pending = sink.has_pending_discard();
            if !pending {
                sent += sink.push_chunk(&chunk[sent..], is_long, expected_restarts)?;
            }
            Some((sent, pending))
        }

        while let Some(&(end, is_long)) = self.runs.first() {
            // Publish buffered handoff chunks conditionally on `self.restart_gen` in the ring's
            // atomic `head_and_gen` CAS so a concurrent device restart never exposes stale PCM to
            // a callback.
            let Some((sent, pending)) =
                try_push(sink, &self.samples[..end], is_long, Some(self.restart_gen))
            else {
                self.clear();
                break;
            };
            self.drain_front(sent);
            if sent < end {
                if pending {
                    self.append(played, long, cur_restarts);
                    return;
                }
                self.clear();
                break;
            }
        }

        let live_restarts = sink.restarts();
        let (sent, pending) = try_push(sink, played, long, None)
            .expect("unconditional live push never fails restart check");
        if sent < played.len() && pending {
            self.append(&played[sent..], long, live_restarts);
        }
    }

    #[cfg(test)]
    fn push_with(
        &mut self,
        played: &[[i16; 2]],
        long: bool,
        restarts: impl FnMut() -> u64,
        push_chunk: impl FnMut(&[[i16; 2]], bool, Option<u64>) -> Option<usize>,
        has_pending_discard: impl FnMut() -> bool,
    ) {
        struct ClosureSink<R, P, D> {
            restarts: std::cell::RefCell<R>,
            push_chunk: P,
            has_pending_discard: std::cell::RefCell<D>,
        }
        impl<R, P, D> HandoffSink for ClosureSink<R, P, D>
        where
            R: FnMut() -> u64,
            P: FnMut(&[[i16; 2]], bool, Option<u64>) -> Option<usize>,
            D: FnMut() -> bool,
        {
            fn restarts(&self) -> u64 {
                (self.restarts.borrow_mut())()
            }
            fn push_chunk(
                &mut self,
                chunk: &[[i16; 2]],
                is_long: bool,
                expected_restarts: Option<u64>,
            ) -> Option<usize> {
                (self.push_chunk)(chunk, is_long, expected_restarts)
            }
            fn has_pending_discard(&self) -> bool {
                (self.has_pending_discard.borrow_mut())()
            }
        }
        let mut sink = ClosureSink {
            restarts: std::cell::RefCell::new(restarts),
            push_chunk,
            has_pending_discard: std::cell::RefCell::new(has_pending_discard),
        };
        self.push_to(played, long, &mut sink);
    }
}

/// Mixes each tick's audio frames and plays them.
pub struct Sound {
    mixer: Mixer,
    output: Option<Output>,
    /// Whether this sound instance wants live audio playback (allows [`Sound::configure`],
    /// [`hand_over`], and [`Sound::check_alive`] to open or recover an output device).
    play: bool,
    /// Latched when an active output's worker thread exits unexpectedly or a hand-over fails to
    /// open a replacement, so [`Sound::check_alive`] retries asynchronously with exponential
    /// backoff without stalling gameplay ticks or polling machines with no audio device at startup.
    recover_needed: bool,
    /// When set, the last ASIO output hit its external progress watchdog or fell back to WASAPI
    /// under these exact options, so background recovery opens WASAPI directly on a fresh `Ring`
    /// instead of retrying the wedged ASIO driver until the user selects different audio options.
    failed_asio_options: Option<OutputOptions>,
    last_recover: Option<Instant>,
    recover_backoff: Duration,
    output_opened_at: Option<Instant>,
    /// In-flight background reopen spawned off the game tick thread.
    recovering: Option<mpsc::Receiver<Option<Output>>>,
    samples: Vec<[i16; 2]>,
    /// Mixing without playing: a replay viewer's seek, pause or speed other than normal
    /// ([`crate::viewer`]). The mix goes on as ever, so it's the exact one when playing again.
    pub quiet: bool,
    /// Samples into the fade-in, while one runs, and the faded samples played.
    fade: Option<usize>,
    faded: Vec<[i16; 2]>,
    /// Whether the current tick streamed chunks mid-tick via [`Sound::stream_ready`].
    streamed: bool,
    /// How many samples of `samples` have already been pushed to the output this tick.
    pushed: usize,
    /// Cumulative output silence at the start of the current tick, and silence accumulated during
    /// the last finished tick.
    dry_start: Duration,
    tick_dry: Duration,
    /// Music gain and Early SFX flag snapshotted at [`Sound::begin_tick`] so live settings edits
    /// during long async-load ticks take effect cleanly on the next tick boundary.
    tick_music: f32,
    tick_early: bool,
    /// Post-handoff/seek samples waiting for the audio callback to finish discarding abandoned
    /// pre-cutoff samples from a full ring so the first new-timeline chunk is not dropped.
    pending_handoff: HandoffQueue,
}

/// Initial interval between automatic recovery attempts after an audio worker exits.
const RECOVER_BACKOFF: Duration = Duration::from_secs(2);
/// Upper bound for exponential audio recovery backoff when a backend repeatedly fails.
const RECOVER_MAX_BACKOFF: Duration = Duration::from_secs(30);
/// Continuous alive duration required before resetting recovery backoff to [`RECOVER_BACKOFF`].
const RECOVER_STABLE: Duration = Duration::from_secs(5);

impl Sound {
    /// Mixing with `mixer`, played on the output device when `play`. When `open_now` is false,
    /// opening the OS device is deferred until [`hand_over`] transfers an existing session's
    /// output (while preserving `play` so a dead source worker is still replaced).
    fn new(mixer: Mixer, play: bool, open_now: bool) -> Sound {
        let out = output(play && open_now);
        let opened_at = out.as_ref().map(|_| Instant::now());
        Sound {
            mixer,
            output: out,
            play,
            recover_needed: false,
            failed_asio_options: None,
            last_recover: None,
            recover_backoff: RECOVER_BACKOFF,
            output_opened_at: opened_at,
            recovering: None,
            samples: Vec::new(),
            quiet: false,
            fade: None,
            faded: Vec::new(),
            streamed: false,
            pushed: 0,
            dry_start: Duration::ZERO,
            tick_dry: Duration::ZERO,
            tick_music: music_gain(),
            tick_early: EARLY.load(Ordering::Relaxed),
            pending_handoff: HandoffQueue::default(),
        }
    }

    fn recovery_options(&mut self) -> OutputOptions {
        let mut opts = options();
        if let Some(failed) = &self.failed_asio_options {
            if *failed == opts {
                opts.asio = false;
                opts.device = None;
            } else {
                self.failed_asio_options = None;
            }
        }
        opts
    }

    /// Starts a non-blocking background output reopen so `begin_tick` and `hand_over` never stall
    /// gameplay waiting up to `OPEN_WAIT` (500 ms) for an OS audio device.
    fn start_recover(&mut self) {
        if !self.play || self.recovering.is_some() {
            return;
        }
        self.last_recover = Some(Instant::now());
        let opts = self.recovery_options();
        let (tx, rx) = mpsc::sync_channel(1);
        match std::thread::Builder::new()
            .name("melee-audio-recover".into())
            .spawn(move || {
                let _ = tx.send(output_with(true, opts));
            }) {
            Ok(_) => {
                self.recovering = Some(rx);
            }
            Err(_) => {
                self.recover_needed = true;
                self.recover_backoff = (self.recover_backoff * 2).min(RECOVER_MAX_BACKOFF);
            }
        }
    }

    /// Polls any in-flight background audio reopen without blocking.
    fn poll_recover(&mut self) {
        let Some(rx) = &self.recovering else {
            return;
        };
        match rx.try_recv() {
            Ok(Some(out)) => {
                self.recovering = None;
                // Re-apply the latest user options and volume in case Settings changed while the
                // background open was in flight, honoring any latched ASIO fallback.
                let opts = self.recovery_options();
                out.configure(&opts);
                out.set_volume(gain(VOLUME.load(Ordering::Relaxed)));
                self.output = Some(out);
                self.output_opened_at = Some(Instant::now());
                self.recover_needed = false;
                self.fade_in();
            }
            Ok(None) | Err(mpsc::TryRecvError::Disconnected) => {
                self.recovering = None;
                self.recover_needed = true;
                self.recover_backoff = (self.recover_backoff * 2).min(RECOVER_MAX_BACKOFF);
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
    }

    /// Cheap non-blocking per-tick check that recovers asynchronously if an active audio worker
    /// thread exited.
    fn check_alive(&mut self) {
        if !self.play {
            return;
        }
        self.poll_recover();
        if let Some(out) = &self.output {
            if out.alive() {
                if self.recover_backoff > RECOVER_BACKOFF
                    && self
                        .output_opened_at
                        .is_some_and(|t| t.elapsed() >= RECOVER_STABLE)
                {
                    self.recover_backoff = RECOVER_BACKOFF;
                }
                return;
            }
            if out.fell_back_from_asio() {
                self.failed_asio_options = Some(options());
            }
            self.output = None;
            if self
                .output_opened_at
                .take()
                .is_some_and(|t| t.elapsed() < RECOVER_STABLE)
            {
                self.recover_backoff = (self.recover_backoff * 2).min(RECOVER_MAX_BACKOFF);
            }
            self.recover_needed = true;
        }
        if !self.recover_needed || self.recovering.is_some() {
            return;
        }
        if self
            .last_recover
            .is_some_and(|t| t.elapsed() < self.recover_backoff)
        {
            return;
        }
        self.start_recover();
    }

    /// Prepares for a tick that may stream audio frames mid-tick via [`Sound::stream_ready`].
    pub fn begin_tick(&mut self) {
        self.check_alive();
        self.samples.clear();
        self.streamed = false;
        self.pushed = 0;
        self.tick_music = music_gain();
        self.tick_early = EARLY.load(Ordering::Relaxed);
        self.dry_start = self
            .output
            .as_ref()
            .map_or(Duration::ZERO, Output::silent_total);
        self.tick_dry = Duration::ZERO;
    }

    /// Mixes and pushes any completed audio frames logged so far during a long tick (known scene
    /// transition `scene_ending`, or a mid-scene load past [`STREAM_THRESHOLD`] frames), keeping
    /// the latest frame in `audio.mix` for exact early-start lookahead. Does nothing when neither
    /// a live output device nor a test `sink` is active, or on normal 3–4 frame ticks.
    pub fn stream_ready(
        &mut self,
        audio: &mut melee_sim::audio::Audio,
        data: &Archives,
        scene_ending: bool,
        mut sink: Option<ChunkSink<'_>>,
    ) -> usize {
        let has_dest = (!self.quiet && self.output.is_some()) || sink.is_some();
        if !has_dest {
            return 0;
        }
        if !self.streamed
            && !scene_ending
            && audio
                .mix
                .as_ref()
                .is_none_or(|m| m.frames.len() < STREAM_THRESHOLD)
        {
            return 0;
        }
        self.mixer.set_music(self.tick_music);
        self.mixer.set_early(self.tick_early);
        let prev = self.samples.len();
        let mixed = self.mixer.mix_ready(audio, data, &mut self.samples);
        if mixed > 0 {
            self.streamed = true;
            if let Some(s) = &mut sink {
                s(&self.samples[prev..]);
            }
            self.push_range(prev, true);
            self.pushed = self.samples.len();
        }
        mixed
    }

    /// Mixes any frames remaining in `audio.mix` at the end of a tick and queues the unpushed tail
    /// (to play whole when the tick was `long` or streamed mid-tick); never waits.
    pub fn finish_tick(
        &mut self,
        audio: &mut melee_sim::audio::Audio,
        data: &Archives,
        long: bool,
    ) {
        self.mixer.set_music(self.tick_music);
        self.mixer.set_early(self.tick_early);
        self.mixer.mix(audio, data, &mut self.samples);
        let whole = long || self.streamed;
        self.push_range(self.pushed, whole);
        self.pushed = self.samples.len();
        if let Some(out) = &self.output {
            self.tick_dry = out.silent_total().saturating_sub(self.dry_start);
        }
    }

    /// Mixes the frames the tick ran and queues them, to play whole when the tick was `long`;
    /// never waits.
    pub fn mix(&mut self, audio: &mut melee_sim::audio::Audio, data: &Archives, long: bool) {
        self.begin_tick();
        self.finish_tick(audio, data, long);
    }

    /// Pushes `self.samples[from..]` to the output device (applying fade-in if active).
    fn push_range(&mut self, from: usize, long: bool) {
        if self.quiet || from >= self.samples.len() {
            return;
        }
        let slice = &self.samples[from..];
        let played = match self.fade.take() {
            Some(at) => {
                self.faded.clear();
                self.faded
                    .extend(slice.iter().enumerate().map(|(i, s)| faded(*s, at + i)));
                let at = at + slice.len();
                self.fade = (at < FADE).then_some(at);
                &self.faded
            }
            None => slice,
        };
        let Some(out) = &mut self.output else {
            return;
        };
        self.pending_handoff.push_to(played, long, out);
    }

    /// Whether the last tick streamed chunks mid-tick.
    #[cfg(test)]
    pub fn streamed_last_tick(&self) -> bool {
        self.streamed
    }

    /// Direct read-only view of the active mixer (for zero-allocation rollback snapshot reuse).
    pub fn mixer(&self) -> &Mixer {
        &self.mixer
    }

    /// The mixer as it stands, to go on from later ([`Sound::restore`]).
    pub fn keep(&self) -> Mixer {
        self.mixer.clone()
    }

    /// Goes on from `kept` ([`Sound::keep`], earlier): the mix from then is the one mixed after
    /// it was kept. Discards abandoned pre-seek PCM in the ring and fades in the new timeline.
    pub fn restore(&mut self, kept: &Mixer) {
        self.mixer.restore(kept);
        self.pending_handoff.clear();
        if let Some(out) = &mut self.output {
            out.discard_queued();
        }
        self.fade_in();
    }

    /// Restores the mixer from a rollback snapshot (`kept`), bridging smoothly across the
    /// discontinuity via [`Mixer::rollback_restore`] without flushing the live output ring.
    pub fn rollback_restore(&mut self, kept: &Mixer, audio: &mut melee_sim::audio::Audio) {
        self.mixer.rollback_restore(kept, audio);
        self.pending_handoff.clear();
    }

    /// Advances the mixer silently across a replayed historical rollback tick (`T0..T_now`) so
    /// ARAM, ADPCM predictors, depop sums, and aux effects catch up without emitting PCM or
    /// spending the rollback crossfade seam.
    pub fn mix_silent(&mut self, audio: &mut melee_sim::audio::Audio, data: &Archives) {
        self.mixer.mix_silent(audio, data);
    }

    /// Switches quiet mixing on or off: entering quiet mode abandons queued PCM so stale audio
    /// does not play across pause, speed changes, seeks, or rewind; leaving quiet mode arms a
    /// fade-in.
    pub fn set_quiet(&mut self, quiet: bool) {
        if self.quiet == quiet {
            return;
        }
        self.quiet = quiet;
        if quiet {
            self.pending_handoff.clear();
            if let Some(out) = &mut self.output {
                out.discard_queued();
            }
        } else {
            self.fade_in();
        }
    }

    /// The samples played from the next mix fade in over [`FADE`] samples (the mix itself, and
    /// [`Sound::samples`], untouched): the jump a seek or a pause makes in what plays isn't a
    /// click.
    pub fn fade_in(&mut self) {
        self.fade = Some(0);
    }

    /// The samples the last tick mixed.
    pub fn samples(&self) -> &[[i16; 2]] {
        &self.samples
    }

    /// Whether this session currently holds an active audio output device whose worker thread is
    /// still alive.
    pub fn has_output(&self) -> bool {
        self.output.as_ref().is_some_and(Output::alive)
    }

    /// What the output device has measured, while it plays.
    pub fn stats(&self) -> Option<OutputStats> {
        self.output.as_ref().map(|o| {
            let mut s = o.stats();
            if self.streamed {
                s.dry = self.tick_dry;
            } else {
                s.dry = s.dry.max(self.tick_dry);
            }
            s
        })
    }

    /// Plays by the output's options and volume as they stand now (the device is opened again
    /// if they name another or open it another way, or opened asynchronously if none was
    /// available). Only how the sound is heard changes: the mix, let alone the game, never sees
    /// it.
    pub fn configure(&mut self) {
        self.poll_recover();
        if let Some(out) = &self.output
            && !out.alive()
        {
            if out.fell_back_from_asio() {
                self.failed_asio_options = Some(options());
            }
            self.output = None;
            self.recover_needed = true;
        }
        if self.output.is_some() {
            let opts = self.recovery_options();
            if let Some(out) = &self.output {
                out.configure(&opts);
                out.set_volume(gain(VOLUME.load(Ordering::Relaxed)));
            }
        } else if self.play {
            self.recover_backoff = RECOVER_BACKOFF;
            self.recover_needed = true;
            // Keep any in-flight background open instead of orphaning its thread or blocking the
            // UI thread; `poll_recover` will apply the latest options/volume as soon as it lands.
            if self.recovering.is_none() {
                self.start_recover();
            }
        }
    }
}

/// Sample `s`, the `at`th of a fade-in: from silence to the mix over [`FADE`] samples.
fn faded(s: [i16; 2], at: usize) -> [i16; 2] {
    if at >= FADE {
        return s;
    }
    let g = at as f32 / FADE as f32;
    s.map(|v| (f32::from(v) * g) as i16)
}

/// Hands `from`'s output device to `to` (a replay played from the panel takes Melee's, and
/// gives it back), so the player never holds two: an exclusive one can't be opened twice.
/// Discards queued PCM from `from`'s timeline and fades in `to`. If `from`'s worker died or was
/// absent while `to` wants live audio, transfers any in-flight background reopen or starts one so
/// `to` is never stranded silent without orphaning open threads.
pub fn hand_over(from: Option<&mut Sound>, to: Option<&mut Sound>) {
    let Some(to) = to else { return };
    to.pending_handoff.clear();
    let mut from_recovering = None;
    if let Some(from) = from {
        from.pending_handoff.clear();
        from_recovering = from.recovering.take();
        if let Some(mut out) = from.output.take()
            && out.alive()
        {
            out.discard_queued();
            to.recovering = None;
            to.output = Some(out);
            to.output_opened_at = Some(Instant::now());
            to.recover_backoff = RECOVER_BACKOFF;
            to.recover_needed = false;
            to.fade_in();
            return;
        }
    }
    if to.play && to.output.is_none() {
        to.recover_needed = true;
        if to.recovering.is_none() {
            if let Some(rx) = from_recovering {
                to.recovering = Some(rx);
                to.poll_recover();
            } else {
                to.start_recover();
            }
        }
    }
}

/// The output device when `play`, else none. A device that doesn't answer at once (within
/// `melee_audio::output::OPEN_WAIT`) holds nothing up: the sound plays once it answers.
fn output(play: bool) -> Option<Output> {
    output_with(play, options())
}

fn output_with(play: bool, opts: OutputOptions) -> Option<Output> {
    if !play {
        return None;
    }
    match Output::open_with(opts) {
        Ok(o) if o.waiting => {
            eprintln!(
                "sound: {}: going on without sound until a device is ready",
                o.describe
            );
            o.set_volume(gain(VOLUME.load(Ordering::Relaxed)));
            Some(o)
        }
        Ok(o) => {
            eprintln!("sound: {} Hz, {}", o.rate, o.describe);
            o.set_volume(gain(VOLUME.load(Ordering::Relaxed)));
            Some(o)
        }
        Err(e) => {
            eprintln!("no sound: {e}");
            None
        }
    }
}

/// The console at power-on, its sound mixed from the boot's audio setup on and played on the
/// output device when `play` (opened immediately when `open_now`, else deferred for [`hand_over`]):
/// the boot is the caller's, the sound's first mix after it.
pub fn power_on(
    setup: Setup,
    play: bool,
    open_now: bool,
) -> Result<(Session, Option<Sound>), String> {
    let mut s = Session::new(setup);
    let mut mixer = Mixer::new();
    mixer.start(&mut s.game.audio, None);
    Ok((s, Some(Sound::new(mixer, play, open_now))))
}

/// Starts the match, with its sound played on the output device when `play`.
#[cfg(test)]
pub fn start(
    settings: &Settings,
    play: bool,
    load: &mut dyn FnMut(&str) -> DiscFile,
) -> Result<(Match, Option<Sound>), String> {
    start_cancellable(settings, play, play, None, load)
}

/// Starts the match, with its sound played on the output device when `play` (opened immediately
/// when `open_now`, else deferred for [`hand_over`]), aborting before opening host audio if
/// `cancel` is signalled.
pub fn start_cancellable(
    settings: &Settings,
    play: bool,
    open_now: bool,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    load: &mut dyn FnMut(&str) -> DiscFile,
) -> Result<(Match, Option<Sound>), String> {
    let mut mixer = Mixer::new();
    // The mix log turned on before the boot's audio setup runs, so the mixer sees its ARAM
    // writes and frames.
    let mut m = Match::start_from(settings, load, &mut |game, _| {
        mixer.start(&mut game.audio, None);
    });
    if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Acquire)) {
        return Err("cancelled".to_owned());
    }
    if m.game.audio.clock.is_none() {
        eprintln!("no audio timeline: the match runs silent");
        m.game.audio.mix = None;
        return Ok((m, None));
    }
    Ok((m, Some(Sound::new(mixer, play, open_now))))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The music's volume follows the volume's curve, and 100% leaves the mix alone.
    #[test]
    fn the_music_follows_the_volumes_curve() {
        for percent in [0, 1, 50, 99, 100] {
            set_music(percent);
            assert_eq!(music_gain(), gain(percent));
        }
        assert_eq!(music_gain(), 1.0);
        set_music(50);
        assert_eq!(music_gain(), 0.25);
        set_music(250);
        assert_eq!(music_gain(), 1.0);
    }

    /// The fade-in runs from silence to the mix over [`FADE`] samples, and leaves the rest.
    #[test]
    fn the_fade_in_rises_to_the_mix() {
        let s = [1000, -1000];
        assert_eq!(faded(s, 0), [0, 0]);
        assert_eq!(faded(s, FADE / 2), [500, -500]);
        assert_eq!(faded(s, FADE - 1)[0], 998);
        assert_eq!(faded(s, FADE), s);
        assert_eq!(faded(s, 10 * FADE), s);
    }

    /// A muted `Sound` (created with `play = false`) reports `has_output() == false`.
    #[test]
    fn muted_sound_reports_no_output() {
        let s = Sound::new(Mixer::new(), false, false);
        assert!(!s.has_output());
    }

    /// Real-match rollback audio test (Fox vs Marth on FD): injects a 5-tick input misprediction
    /// (Fox Down+B shine on the mispredicted timeline vs running + jab on the corrected timeline),
    /// rolls back both simulation (`Ahead::restore_from`) and audio (`Mixer::rollback_restore` +
    /// `Mixer::mix_silent`), and verifies zero duplicate samples, smooth seam continuity, and
    /// bit-for-bit convergence with a straight match from 3 ms after the rollback onward.
    #[test]
    fn real_match_rollback_audio_converges_bit_for_bit_without_clicks() {
        use melee_render::predict::Ahead;
        use melee_sim::game::roster;
        use melee_sim::game::vs_match::Player;
        use melee_sim::input::pad::PadStatus;

        crate::on_game_stack(|| {
            let Ok(disc_path) = std::env::var("SSBM_DISC") else {
                melee_local_data::skip!("no SSBM_DISC: skipping");
                return;
            };
            let disc = melee_data::disc::Disc::open(&disc_path).expect("disc");
            let mut load = |path: &str| {
                let p = path.trim_start_matches('/');
                DiscFile {
                    entrynum: disc.entrynum(p).unwrap_or_else(|e| panic!("{p}: {e}")),
                    bytes: disc.read_file(p).unwrap_or_else(|e| panic!("{p}: {e}")),
                }
            };
            melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Hardware);
            let player = |key: &str, port: u8| Player {
                character: roster::character(key).expect("ported").vs_kind(),
                costume: 0,
                port,
                kind: 0,
                cpu_level: 0,
                team: port,
            };
            let players = [player("fox", 0), player("marth", 1)];
            let stage = roster::stage("fd").expect("ported").vs_kind();
            let settings = Settings::vs(stage, &players, 4, 8);

            let (mut straight_match, straight_sound) =
                start(&settings, false, &mut load).expect("straight match");
            let mut straight_mixer = straight_sound.expect("audio").mixer;
            straight_mixer.set_early(true);

            let (mut rb_match, rb_sound) = start(&settings, false, &mut load).expect("rb match");
            let mut rb_mixer = rb_sound.expect("audio").mixer;
            rb_mixer.set_early(true);

            // Advance both matches past "READY... GO!" into live play (tick 220).
            const ROLLBACK_TO: usize = 220;
            const ROLLBACK_DEPTH: usize = 5;
            const END_TICK: usize = 260;

            let neutral = [PadStatus::default(); 4];
            for _ in 0..ROLLBACK_TO {
                let f1 = straight_match.step(neutral);
                straight_match.recycle(f1);
                straight_mixer.mix(
                    &mut straight_match.game.audio,
                    &straight_match.data,
                    &mut Vec::new(),
                );

                let f2 = rb_match.step(neutral);
                rb_match.recycle(f2);
                rb_mixer.mix(&mut rb_match.game.audio, &rb_match.data, &mut Vec::new());
            }

            let snap_match = rb_match.clone();
            let snap_mixer = rb_mixer.clone();

            // Straight reference for ticks ROLLBACK_TO..END_TICK (P1 runs right and jabs).
            let corrected_pad = |t: usize| {
                let mut p = neutral;
                p[0].stick_x = 80;
                if t == ROLLBACK_TO + 10 {
                    p[0].button |= 0x0100; // A
                }
                p
            };
            let mut straight_audio = Vec::new();
            for t in ROLLBACK_TO..END_TICK {
                let f = straight_match.step(corrected_pad(t));
                straight_match.recycle(f);
                let mut out = Vec::new();
                straight_mixer.mix(
                    &mut straight_match.game.audio,
                    &straight_match.data,
                    &mut out,
                );
                straight_audio.push(out);
            }

            // Mispredicted timeline for ROLLBACK_DEPTH ticks: P1 triggers Fox Down+B (shine SFX).
            let mut last_heard = [0i16; 2];
            for t in ROLLBACK_TO..ROLLBACK_TO + ROLLBACK_DEPTH {
                let mut wrong = neutral;
                wrong[0].stick_y = -80;
                if t == ROLLBACK_TO {
                    wrong[0].button |= 0x0200; // B
                }
                let f = rb_match.step(wrong);
                rb_match.recycle(f);
                let mut out = Vec::new();
                rb_mixer.mix(&mut rb_match.game.audio, &rb_match.data, &mut out);
                if let Some(&s) = out.last() {
                    last_heard = s;
                }
            }

            // Roll back to ROLLBACK_TO, silently catch up ROLLBACK_DEPTH ticks, then resume live.
            rb_match.restore_from(&snap_match);
            rb_mixer.rollback_restore(&snap_mixer, &mut rb_match.game.audio);
            let mut silent_frames = 0usize;
            for t in ROLLBACK_TO..ROLLBACK_TO + ROLLBACK_DEPTH {
                let f = rb_match.step(corrected_pad(t));
                rb_match.recycle(f);
                silent_frames += rb_mixer.mix_silent(&mut rb_match.game.audio, &rb_match.data);
            }
            assert!(
                silent_frames >= 15,
                "5 ticks should catch up ~16-17 AX frames, got {silent_frames}"
            );

            // First emitted tick after rollback bridges from `last_heard` and converges after 3 ms.
            let present = ROLLBACK_TO + ROLLBACK_DEPTH;
            let f = rb_match.step(corrected_pad(present));
            rb_match.recycle(f);
            let mut present_out = Vec::new();
            rb_mixer.mix(&mut rb_match.game.audio, &rb_match.data, &mut present_out);
            let expected_present = &straight_audio[ROLLBACK_DEPTH];
            assert_eq!(present_out.len(), expected_present.len());
            assert_eq!(present_out[0], last_heard);
            assert_eq!(
                &present_out[melee_audio::ROLLBACK_FADE_SAMPLES..],
                &expected_present[melee_audio::ROLLBACK_FADE_SAMPLES..],
                "post-fade samples on rollback tick must match straight match bit-for-bit"
            );

            // All subsequent ticks match straight run bit-for-bit with zero drift.
            for t in present + 1..END_TICK {
                let f = rb_match.step(corrected_pad(t));
                rb_match.recycle(f);
                let mut out = Vec::new();
                rb_mixer.mix(&mut rb_match.game.audio, &rb_match.data, &mut out);
                assert_eq!(
                    out,
                    straight_audio[t - ROLLBACK_TO],
                    "tick {t} audio diverged after rollback"
                );
            }
            assert_eq!(rb_mixer.stats.rollbacks, 1);
            assert_eq!(rb_mixer.stats.drift, 0);
        });
    }

    #[test]
    fn handoff_queue_preserves_normal_long_normal_runs_and_single_discard_observation() {
        let mut q = HandoffQueue::default();
        let mut emitted: Vec<(Vec<[i16; 2]>, bool)> = Vec::new();

        // While discard is pending and the ring accepts 0 samples, queue normal -> long -> normal.
        let n1 = [[1, 1], [2, 2]];
        let l1 = [[3, 3], [4, 4], [5, 5]];
        let n2 = [[6, 6]];
        q.push_with(&n1, false, || 0, |_, _, _| Some(0), || true);
        q.push_with(&l1, true, || 0, |_, _, _| Some(0), || true);
        q.push_with(&n2, false, || 0, |_, _, _| Some(0), || true);
        assert_eq!(q.runs, vec![(2, false), (3, true), (1, false)]);

        // Once discard clears (with same restart generation), each run keeps its `long` flag.
        let n3 = [[7, 7]];
        q.push_with(
            &n3,
            false,
            || 0,
            |chunk, is_long, _| {
                emitted.push((chunk.to_vec(), is_long));
                Some(chunk.len())
            },
            || false,
        );
        assert!(q.samples.is_empty());
        assert!(q.runs.is_empty());
        assert_eq!(
            emitted,
            vec![
                (n1.to_vec(), false),
                (l1.to_vec(), true),
                (n2.to_vec(), false),
                (n3.to_vec(), false),
            ]
        );

        // Single discard observation: if `has_pending_discard()` returns true once and would flip
        // to false on a second call, samples must still be retained rather than dropped.
        let mut checks = 0usize;
        q.push_with(
            &n1,
            false,
            || 0,
            |_, _, _| Some(0),
            || {
                checks += 1;
                checks == 1
            },
        );
        assert_eq!(checks, 1);
        assert_eq!(q.samples, n1);
        assert_eq!(q.runs, vec![(2, false)]);

        // A device restart advances the restart generation: stale buffered samples are dropped
        // so the newly opened/restarted device plays only the newest tick.
        emitted.clear();
        q.push_with(
            &n3,
            false,
            || 1,
            |chunk, is_long, _| {
                emitted.push((chunk.to_vec(), is_long));
                Some(chunk.len())
            },
            || false,
        );
        assert!(q.samples.is_empty());
        assert_eq!(emitted, vec![(n3.to_vec(), false)]);

        // Mid-push race: conditional handoff push rejects stale generation atomically (`None`),
        // publishing zero stale samples and falling straight through to the live tick.
        q.push_with(&n1, false, || 1, |_, _, _| Some(0), || true);
        emitted.clear();
        q.push_with(
            &n3,
            false,
            || 1,
            |chunk, is_long, expected_restarts| {
                if expected_restarts.is_some() {
                    return None;
                }
                emitted.push((chunk.to_vec(), is_long));
                Some(chunk.len())
            },
            || false,
        );
        assert!(q.samples.is_empty());
        assert_eq!(emitted, vec![(n3.to_vec(), false)]);
    }

    #[test]
    fn deferred_sound_preserves_play_and_muted_hand_over_stays_silent() {
        // Muted session never opens an output even on hand_over from a missing source.
        let mut muted = Sound::new(Mixer::new(), false, false);
        assert!(!muted.play);
        assert!(!muted.has_output());
        hand_over(None, Some(&mut muted));
        assert!(!muted.has_output());
        assert!(!muted.recover_needed);

        // Deferred session preserves `play = true` without opening an output at construction.
        let deferred = Sound::new(Mixer::new(), true, false);
        assert!(deferred.play);
        assert!(!deferred.has_output());

        // Async recovery polls non-blockingly and backs off exponentially when reopen fails.
        let mut recovering = Sound::new(Mixer::new(), true, false);
        let (tx, rx) = mpsc::sync_channel(1);
        recovering.recovering = Some(rx);
        recovering.poll_recover();
        assert!(recovering.recovering.is_some());
        tx.send(None).unwrap();
        recovering.poll_recover();
        assert!(recovering.recovering.is_none());
        assert!(recovering.recover_needed);
        assert_eq!(recovering.recover_backoff, RECOVER_BACKOFF * 2);

        // `configure()` keeps an in-flight background recovery receiver (never dropping it or
        // blocking synchronously) and resets backoff.
        let (tx, rx) = mpsc::sync_channel(1);
        recovering.recovering = Some(rx);
        recovering.configure();
        assert!(
            recovering.recovering.is_some(),
            "configure must retain an in-flight recovery instead of orphaning it"
        );
        assert_eq!(recovering.recover_backoff, RECOVER_BACKOFF);

        // `hand_over()` transfers `from`'s in-flight recovery to `to` rather than dropping it.
        let mut target = Sound::new(Mixer::new(), true, false);
        hand_over(Some(&mut recovering), Some(&mut target));
        assert!(recovering.recovering.is_none());
        assert!(
            target.recovering.is_some(),
            "hand_over must transfer from's in-flight recovery receiver to target"
        );
        tx.send(None).unwrap();
        target.poll_recover();
        assert!(target.recovering.is_none());
        assert!(target.recover_needed);
    }
}
