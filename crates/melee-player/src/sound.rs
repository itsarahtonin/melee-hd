//! The match's sound: the match starts with the boot's audio setup (melee-sim's `game::boot`),
//! which the mixer sees from its first frame; each tick's audio frames are then mixed
//! (`melee_audio::Mixer`) and queued on the output device. A long tick's (a scene's load, which
//! runs the load's whole length on Melee's timeline) are queued to play whole, as the player
//! waits that long before its next tick (`jit::Scheduler::took`).

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use melee_audio::{Mixer, Output, OutputOptions, OutputStats};
use melee_data::archive::Archives;
use melee_sim::game::session::{Session, Setup};
use melee_sim::game::vs_match::{DiscFile, Match, Settings};

/// Optional mid-tick chunk observer for real-time audio-hitch tests.
pub type ChunkSink<'a> = &'a mut dyn FnMut(&[[i16; 2]]);

/// How the output device is opened (`--audio-exclusive`, the settings panel's Audio).
static OPTIONS: Mutex<OutputOptions> = Mutex::new(OutputOptions {
    exclusive: false,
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

/// Mixes the frames a tick ran with `mixer` as [`Sound::mix`] mixes them (the music's volume
/// and the early starts as they're set), appending the samples to `out`: a replay viewer's
/// keyframes built ahead mix their own mixer's copy this way (`viewer::Ahead`).
pub fn mix_with(
    mixer: &mut Mixer,
    audio: &mut melee_sim::audio::Audio,
    data: &Archives,
    out: &mut Vec<[i16; 2]>,
) {
    mixer.set_music(music_gain());
    mixer.set_early(EARLY.load(Ordering::Relaxed));
    mixer.mix(audio, data, out);
}

/// How many audio frames logged inside one tick trigger mid-tick streaming even when the tick
/// did not start with `scene.ending != 0` (e.g. a trophy model loading mid-scene: 6 frames =
/// 30 ms > 1.5 ticks, so the tick is guaranteed long).
const STREAM_THRESHOLD: usize = 6;

/// Mixes each tick's audio frames and plays them.
pub struct Sound {
    mixer: Mixer,
    output: Option<Output>,
    /// Whether this sound instance wants live audio playback (allows [`Sound::configure`] to
    /// open an output later if startup had no available audio device).
    play: bool,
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
    pending_handoff: Vec<[i16; 2]>,
    /// Start index within `pending_handoff` from which samples belong to a long tick (`push_long`).
    pending_handoff_long_from: Option<usize>,
}

impl Sound {
    /// Mixing with `mixer`, played on the output device when `play`.
    fn new(mixer: Mixer, play: bool) -> Sound {
        Sound {
            mixer,
            output: output(play),
            play,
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
            pending_handoff: Vec::new(),
            pending_handoff_long_from: None,
        }
    }

    /// Prepares for a tick that may stream audio frames mid-tick via [`Sound::stream_ready`].
    pub fn begin_tick(&mut self) {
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
        let Some(out) = &self.output else {
            return;
        };
        const MAX_HANDOFF_PENDING: usize = melee_audio::output::RATE as usize / 2;
        let push_chunk = |out: &Output, chunk: &[[i16; 2]], is_long: bool| -> usize {
            if is_long {
                out.push_long(chunk)
            } else {
                out.push(chunk)
            }
        };
        while !self.pending_handoff.is_empty() {
            let (end, is_long) = match self.pending_handoff_long_from {
                Some(0) => (self.pending_handoff.len(), true),
                Some(at) => (at, false),
                None => (self.pending_handoff.len(), false),
            };
            let mut sent = push_chunk(out, &self.pending_handoff[..end], is_long);
            if sent < end && !out.has_pending_discard() {
                // Callback may have finished publishing the discard between `push` and
                // `has_pending_discard()`; retry once before concluding the ring is genuinely full.
                sent += push_chunk(out, &self.pending_handoff[sent..end], is_long);
            }
            if sent > 0 {
                self.pending_handoff.drain(..sent);
                self.pending_handoff_long_from = self
                    .pending_handoff_long_from
                    .map(|at| at.saturating_sub(sent))
                    .filter(|_| !self.pending_handoff.is_empty());
            }
            if sent < end {
                if out.has_pending_discard() {
                    let room = MAX_HANDOFF_PENDING.saturating_sub(self.pending_handoff.len());
                    let take = played.len().min(room);
                    if take > 0 {
                        if long && self.pending_handoff_long_from.is_none() {
                            self.pending_handoff_long_from = Some(self.pending_handoff.len());
                        }
                        self.pending_handoff.extend_from_slice(&played[..take]);
                    }
                    return;
                }
                self.pending_handoff.clear();
                self.pending_handoff_long_from = None;
                break;
            }
        }
        let mut sent = push_chunk(out, played, long);
        if sent < played.len() && !out.has_pending_discard() {
            sent += push_chunk(out, &played[sent..], long);
        }
        if sent < played.len() && out.has_pending_discard() {
            let rem = &played[sent..];
            let take = rem.len().min(MAX_HANDOFF_PENDING);
            self.pending_handoff.extend_from_slice(&rem[..take]);
            self.pending_handoff_long_from = long.then_some(0);
        }
    }

    /// Whether the last tick streamed chunks mid-tick.
    #[cfg(test)]
    pub fn streamed_last_tick(&self) -> bool {
        self.streamed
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
        self.pending_handoff_long_from = None;
        if let Some(out) = &self.output {
            out.discard_queued();
        }
        self.fade_in();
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
            self.pending_handoff_long_from = None;
            if let Some(out) = &self.output {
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

    /// Whether this session currently holds an active audio output device.
    pub fn has_output(&self) -> bool {
        self.output.is_some()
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
    /// if they name another or open it another way, or opened for the first time if none was
    /// available at startup). Only how the sound is heard changes: the mix, let alone the game,
    /// never sees it.
    pub fn configure(&mut self) {
        if let Some(out) = &self.output {
            out.configure(&options());
            out.set_volume(gain(VOLUME.load(Ordering::Relaxed)));
        } else if self.play {
            self.output = output(true);
            if self.output.is_some() {
                self.fade_in();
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
/// Discards queued PCM from `from`'s timeline and fades in `to`.
pub fn hand_over(from: Option<&mut Sound>, to: Option<&mut Sound>) {
    if let (Some(from), Some(to)) = (from, to)
        && let Some(out) = from.output.take()
    {
        from.pending_handoff.clear();
        from.pending_handoff_long_from = None;
        to.pending_handoff.clear();
        to.pending_handoff_long_from = None;
        out.discard_queued();
        to.output = Some(out);
        to.fade_in();
    }
}

/// The output device when `play`, else none. A device that doesn't answer at once (within
/// `melee_audio::output::OPEN_WAIT`) holds nothing up: the sound plays once it answers.
fn output(play: bool) -> Option<Output> {
    if !play {
        return None;
    }
    match Output::open_with(options()) {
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
/// output device when `play`: the boot is the caller's, the sound's first mix after it.
pub fn power_on(setup: Setup, play: bool) -> Result<(Session, Option<Sound>), String> {
    let mut s = Session::new(setup);
    let mut mixer = Mixer::new();
    mixer.start(&mut s.game.audio, None);
    Ok((s, Some(Sound::new(mixer, play))))
}

/// Starts the match, with its sound played on the output device when `play`.
pub fn start(
    settings: &Settings,
    play: bool,
    load: &mut dyn FnMut(&str) -> DiscFile,
) -> Result<(Match, Option<Sound>), String> {
    let mut mixer = Mixer::new();
    // The mix log turned on before the boot's audio setup runs, so the mixer sees its ARAM
    // writes and frames.
    let mut m = Match::start_from(settings, load, &mut |game, _| {
        mixer.start(&mut game.audio, None);
    });
    if m.game.audio.clock.is_none() {
        eprintln!("no audio timeline: the match runs silent");
        m.game.audio.mix = None;
        return Ok((m, None));
    }
    Ok((m, Some(Sound::new(mixer, play))))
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
        let s = Sound::new(Mixer::new(), false);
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
}
