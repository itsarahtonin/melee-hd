//! The replay viewer's controls (docs/milestone-7.md, task 15; docs/player.md, "Replay viewer
//! controls"): pause, frame advance, a seek bar with the time and the frame, rewind, and the
//! speed, on keys, a controller and the settings panel's Recordings tab, for a replay's match
//! (`--replay`, or Play in the Recordings tab).
//!
//! **What a seek restores.** The replay's session keeps a keyframe every [`KEYFRAME_TICKS`] ticks
//! as it plays (and as a seek runs past one): the match's state (a clone, the predictor's
//! `restore_from`) and the mixer's (`melee_audio::Mixer`, a clone whose ARAM pages it shares). A
//! seek restores the nearest keyframe at least [`WARM_FRAMES`] before the target (or goes on
//! from where the session is, when that's nearer), runs the ticks up to the warm-up with the
//! state-only display pass (`Display::state_only`), and the last [`WARM_FRAMES`] ticks with the
//! full pass, their frames drawn by the frame builder and renderer the player has and not shown,
//! the last of them shown. The mixer mixes every tick a seek runs, so the mix after a seek is
//! the straight run's from its first sample; what plays fades in ([`crate::sound::FADE`]). The
//! frame builder and renderer carry from frame to frame only what the stage copied from the
//! frames before: Pokémon Stadium's big screen shows textures copied from the frame, each until
//! its next copy, and the feed's frame shows the copy before. Elsewhere a fresh pair draws the
//! straight run's frame at once; there a seek runs every tick's full pass and draws each tick
//! that copies ([`copies_frames`]), and drawing the last [`WARM_FRAMES`] (a fresh pair's frames
//! there differ for up to 8) leaves the screens holding the straight run's pictures.
//!
//! **Rewinding** steps back a tick at a time at the speed's pace: within a keyframe's stretch, a
//! state every [`REWIND_EVERY`] ticks is kept once ([`Rewind`]), each step restores the nearest
//! and runs the few ticks after it, with the mix log off and the sound quiet. Its frames skip
//! the warm-up (only a screen showing the frame before shows the difference); letting go seeks
//! where it stopped, as any seek does, so what plays after it is exact again.
//!
//! **Nothing simulated changes.** Seeking only restores states the replay's own ticks made and
//! runs the replay's ticks from them: a straight run's every tick is reached by the same ticks
//! from the same state. `seek_tests` checks it: every tick's state, mix and frame after random
//! seeks equal the straight run's.
//!
//! **How the player drives it** (`main.rs`): [`Viewer::ticked`] after every tick the loop
//! runs, the controls ([`Control`]) from the keys, [`Pads`] and the panel, [`Viewer::begin_seek`]
//! and [`Viewer::seek_step`] for a seek, run a slice at a time so a long one doesn't stop the
//! window, [`Viewer::rewind_step`] while rewinding, and [`bar`] over the frames.

use std::time::{Duration, Instant};

use melee_sim::game::vs_match::Frame;
use melee_sim::hsd::display::Draw;
use melee_sim::input::pad::{
    BUTTON_A, BUTTON_DOWN, BUTTON_LEFT, BUTTON_RIGHT, BUTTON_START, BUTTON_UP, PadStatus,
    TRIGGER_L, TRIGGER_R,
};

use crate::Session;
use crate::power::Run;

/// Ticks between keyframes.
pub const KEYFRAME_TICKS: u64 = 300;
/// The most keyframes kept: past it every other one goes and they're twice as far apart.
pub const MAX_KEYFRAMES: usize = 96;
/// The ticks before a seek's target drawn without being shown ([`Viewer::begin_seek`]).
pub const WARM_FRAMES: u64 = 10;
/// Ticks between the states a rewind keeps ([`Rewind`]).
pub const REWIND_EVERY: u64 = 10;
/// A seek runs at most this long between the window's events; the rest runs after.
pub const SEEK_SLICE: Duration = Duration::from_millis(40);
/// How long the bar shows after a control while playing.
const BAR_SHOWS: Duration = Duration::from_secs(3);
/// How far a seek key moves: five seconds.
pub const SEEK_STEP: i64 = 300;
/// About a match's state's size (docs/milestone-7.md's survey: 1.45 MB), for the keyframes'
/// memory.
pub const STATE_BYTES: usize = 1_450_000;
/// The ticks a second.
const TICKS_A_SECOND: i64 = 60;

/// How fast a replay plays.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Speed {
    Half,
    #[default]
    Normal,
    Double,
    /// Every tick drawn and shown as soon as the last was: as fast as it draws.
    Fast,
}

impl Speed {
    pub const ALL: [Speed; 4] = [Speed::Half, Speed::Normal, Speed::Double, Speed::Fast];

    /// Its name in the panel and on the bar.
    pub fn name(self) -> &'static str {
        match self {
            Speed::Half => crate::text::Text::SpeedHalf,
            Speed::Normal => crate::text::Text::SpeedNormal,
            Speed::Double => crate::text::Text::SpeedDouble,
            Speed::Fast => crate::text::Text::SpeedFast,
        }
        .get()
    }

    /// A tick's length at this speed, for Melee's own `tick`; none as fast as it draws.
    pub fn tick(self, tick: Duration) -> Option<Duration> {
        match self {
            Speed::Half => Some(tick * 2),
            Speed::Normal => Some(tick),
            Speed::Double => Some(tick / 2),
            Speed::Fast => None,
        }
    }

    /// The next faster (`by` 1) or slower (-1), staying at the ends.
    pub fn step(self, by: i32) -> Speed {
        let i = Speed::ALL.iter().position(|&s| s == self).unwrap_or(1) as i32;
        Speed::ALL[(i + by).clamp(0, Speed::ALL.len() as i32 - 1) as usize]
    }
}

/// What the viewer is asked to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    /// Pauses if it plays, plays if it's paused.
    PlayPause,
    Pause,
    Play,
    /// Frame advance: a tick on, paused.
    Step,
    /// A tick back, paused.
    Back,
    /// Rewinding starts (held) or stops.
    Rewind(bool),
    /// Seeks this many ticks on (back when negative), or to a tick.
    SeekBy(i64),
    SeekTo(u64),
    Speed(Speed),
    /// The next speed faster or slower.
    Faster,
    Slower,
    /// The settings panel opens (a controller's Start).
    Settings,
    /// The replay is left as Esc and Back to Melee leave it (or Esc without the panel):
    /// `--viewer-script`'s only.
    Leave,
}

/// A replay's state and mix at a tick, to seek from.
pub struct Keyframe {
    /// The ticks run when it was kept.
    pub tick: u64,
    run: Run,
    mixer: Option<melee_audio::Mixer>,
    /// The simulation's mix log as it stood: what the next mix takes (the boot's audio setup
    /// before the first tick, else nothing) and the command list the next frame's DSP runs. A
    /// restored state keeps the session's own log (`Audio::mix`, presentation), so it's put back
    /// with the mixer.
    log: Option<melee_sim::audio::mix::MixLog>,
}

/// The keyframes kept, in tick order.
pub struct Keyframes {
    list: Vec<Keyframe>,
    every: u64,
    max: usize,
}

impl Keyframes {
    pub fn new(every: u64, max: usize) -> Keyframes {
        Keyframes {
            list: Vec::new(),
            every,
            max: max.max(2),
        }
    }

    /// Ticks between them now.
    pub fn every(&self) -> u64 {
        self.every
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    /// Whether one is wanted after `tick` ticks: on the interval and not kept yet.
    pub fn wants(&self, tick: u64) -> bool {
        tick.is_multiple_of(self.every) && self.find(tick).is_err()
    }

    fn find(&self, tick: u64) -> Result<usize, usize> {
        self.list.binary_search_by_key(&tick, |k| k.tick)
    }

    /// Keeps the session as it stands after `tick` ticks; past the most kept, every other one
    /// goes (the first stays) and they're twice as far apart.
    pub fn keep(&mut self, tick: u64, s: &Session) {
        if self.find(tick).is_ok() {
            return;
        }
        self.insert(Keyframe {
            tick,
            run: s.run.clone(),
            mixer: s.sound.as_ref().map(crate::sound::Sound::keep),
            log: s.game().audio.mix.clone(),
        });
    }

    fn insert(&mut self, k: Keyframe) {
        let Err(at) = self.find(k.tick) else { return };
        self.list.insert(at, k);
        while self.list.len() > self.max {
            self.every *= 2;
            let every = self.every;
            self.list.retain(|k| k.tick.is_multiple_of(every));
        }
    }

    /// The latest kept at or before `tick`.
    pub fn at_or_before(&self, tick: u64) -> Option<&Keyframe> {
        let i = match self.find(tick) {
            Ok(i) => i,
            Err(0) => return None,
            Err(i) => i - 1,
        };
        self.list.get(i)
    }

    /// About the memory they hold, `state` bytes a state: the states, the mixers, and the ARAM
    /// pages they hold between them (shared pages once; the session's own mixer shares some).
    pub fn bytes(&self, state: usize) -> usize {
        let mixers = self.list.iter().filter_map(|k| k.mixer.as_ref());
        let pages: std::collections::HashSet<usize> =
            mixers.clone().flat_map(|m| m.pages()).collect();
        self.list.len() * state
            + mixers
                .map(melee_audio::Mixer::bytes_beside_aram)
                .sum::<usize>()
            + pages.len() * melee_audio::Mixer::PAGE_BYTES
    }

    /// The ticks kept, in order.
    #[cfg(test)]
    pub fn ticks(&self) -> impl Iterator<Item = u64> + '_ {
        self.list.iter().map(|k| k.tick)
    }
}

/// A rewind's states: after `from` ticks and every [`REWIND_EVERY`] after, up to where the
/// rewind started.
struct Rewind {
    from: u64,
    states: Vec<Run>,
}

/// A seek under way: the session is at `at` ticks, going to `target`, drawing the ticks from
/// `warm` on.
#[derive(Clone, Copy, Debug)]
pub struct Seek {
    pub target: u64,
    pub at: u64,
    warm: u64,
    /// When it started, for the log.
    pub started: Instant,
}

/// What a seek's tick did.
pub enum Step {
    /// Ran with the state-only pass.
    Quiet,
    /// A warm-up tick: its frame to draw without showing it.
    Warm(Frame),
    /// The target's tick: its frame to show.
    Done(Frame),
    /// The replay's match ended on the way (its frame).
    Ended(Frame),
}

/// The replay viewer's state beside the replay's session.
pub struct Viewer {
    pub keyframes: Keyframes,
    pub paused: bool,
    pub speed: Speed,
    /// Rewinding (held), and when its next step is due.
    pub rewinding: Option<Instant>,
    rewind: Option<Rewind>,
    pub seek: Option<Seek>,
    /// The replay reached its end and stays on its last frame, paused ([`Viewer::finish`]).
    pub finished: bool,
    /// How the replay is left, for the bar at its end ([`LEAVE_PANEL`], [`LEAVE_QUITS`]).
    pub leave: crate::text::Text,
    /// The replay's first and last frames (Slippi's numbering, the first -123).
    first: i32,
    last: i32,
    /// Ticks run less the frame read, as last seen (Slippi's frame is read a tick after the
    /// match's start, so 124 for a replay from -123).
    offset: i64,
    /// The replay's frame after the ticks run (its last read).
    pub frame: i32,
    /// The bar shows until then while playing (always while paused).
    pub shown_until: Option<Instant>,
}

/// Where a replay is: the ticks its session has run, the replay's frame it last read, the
/// ticks to its end and its first and last frames.
#[derive(Clone, Copy, Debug)]
pub struct Position {
    pub tick: u64,
    pub frame: i32,
    pub end: u64,
    pub first: i32,
    pub last: i32,
}

impl Viewer {
    /// A viewer for the replay `s` plays, before its first tick: its start kept as the first
    /// keyframe.
    pub fn new(s: &Session) -> Option<Viewer> {
        let r = s.replay.as_ref()?;
        let first = *r.frames.keys().next()?;
        let last = *r.frames.keys().next_back()?;
        let mut keyframes = Keyframes::new(KEYFRAME_TICKS, MAX_KEYFRAMES);
        keyframes.keep(0, s);
        Some(Viewer {
            keyframes,
            paused: false,
            speed: Speed::Normal,
            rewinding: None,
            rewind: None,
            seek: None,
            first,
            last,
            offset: 1 - i64::from(first),
            frame: first - 1,
            shown_until: None,
            finished: false,
            leave: LEAVE_QUITS,
        })
    }

    /// Where the replay is after `tick` ticks.
    pub fn position(&self, tick: u64) -> Position {
        Position {
            tick,
            frame: self.frame,
            end: self.end(),
            first: self.first,
            last: self.last,
        }
    }

    /// The ticks to the replay's end: the tick that reads past its last frame. A seek goes no
    /// further (the match plays its end from there).
    pub fn end(&self) -> u64 {
        (i64::from(self.last) + 1 + self.offset).max(1) as u64
    }

    /// After a tick that left the session at `tick` ticks: a keyframe kept when one is due, and
    /// the frame it read.
    pub fn ticked(&mut self, s: &Session, tick: u64) {
        self.read_frame(s, tick);
        if self.keyframes.wants(tick) && self.rewinding.is_none() {
            self.keyframes.keep(tick, s);
        }
    }

    fn read_frame(&mut self, s: &Session, tick: u64) {
        if let Some(p) = s.game().playback.as_ref() {
            if p.frame_index > self.frame && p.frame_index <= self.last {
                self.offset = tick as i64 - i64::from(p.frame_index);
            }
            self.frame = p.frame_index;
        }
    }

    /// What the keyframes came to, for the log as the replay ends.
    pub fn summary(&self) -> String {
        let k = &self.keyframes;
        format!(
            "the replay viewer kept {} keyframes, every {} ticks, about {} MB",
            k.len(),
            k.every(),
            k.bytes(STATE_BYTES) >> 20
        )
    }

    /// The replay's match ended (Sarah, 2026-11-28: "stop without exiting"): it stays on its last
    /// frame, paused, the bar showing, so it can be rewound, sought or stepped back from there.
    /// Nothing reaches the game; a seek back takes it on again.
    pub fn finish(&mut self) {
        self.finished = true;
        self.paused = true;
        self.rewinding = None;
    }

    /// Whether the bar shows at `now`.
    pub fn bar_shows(&self, now: Instant) -> bool {
        self.paused
            || self.seek.is_some()
            || self.rewinding.is_some()
            || self.speed != Speed::Normal
            || self.shown_until.is_some_and(|u| now < u)
    }

    /// The bar shows a while (a control was used).
    pub fn show_bar(&mut self) {
        self.shown_until = Some(Instant::now() + BAR_SHOWS);
    }

    /// Whether the session's ticks run on the clock now: playing forward, nothing else under
    /// way.
    pub fn plays(&self) -> bool {
        !self.paused && self.seek.is_none() && self.rewinding.is_none()
    }

    /// Whether what plays is heard: playing forward at normal speed.
    pub fn heard(&self) -> bool {
        self.plays() && self.speed == Speed::Normal
    }

    /// Starts a seek of the session at `now` ticks to `target` (kept between the first tick and
    /// the replay's end): from the latest keyframe at least [`WARM_FRAMES`] before it, restored,
    /// or from where the session is if it's no further. The sound goes quiet while it runs.
    /// Rewinding stops.
    pub fn begin_seek(&mut self, s: &mut Session, now: u64, target: u64) {
        let target = target.clamp(1, self.end().max(1));
        self.rewind = None;
        self.finished = false;
        let k = self
            .keyframes
            .at_or_before(target.saturating_sub(WARM_FRAMES))
            .or_else(|| self.keyframes.at_or_before(target - 1));
        // After a rewind (its mix log off) the mixer is behind: a keyframe restores it.
        let rewound = s.sound.is_some() && s.game().audio.mix.is_none();
        let from_now = target > now && !rewound && k.is_none_or(|k| k.tick <= now);
        let at = if from_now {
            now
        } else {
            let k = k.expect("the start's keyframe");
            restore(s, &k.run);
            if let (Some(snd), Some(m)) = (&mut s.sound, &k.mixer) {
                snd.restore(m);
                s.game_mut().audio.mix.clone_from(&k.log);
            }
            k.tick
        };
        if let Some(snd) = &mut s.sound {
            snd.quiet = true;
        }
        self.seek = Some(Seek {
            target,
            at,
            warm: target.saturating_sub(WARM_FRAMES - 1).max(at + 1),
            started: Instant::now(),
        });
    }

    /// Runs the seek's next tick; keyframes are kept on the way. After [`Step::Done`] or
    /// [`Step::Ended`] the seek is over ([`Viewer::seek`] none).
    pub fn seek_step(&mut self, s: &mut Session) -> Step {
        let Some(mut seek) = self.seek.take() else {
            panic!("no seek under way");
        };
        let warm = seek.at + 1 >= seek.warm;
        // Where the stage copies frames into its textures, every tick builds its draws, and one
        // that copies is drawn ([`copies_frames`]).
        let copies = copies_frames(s.game());
        s.game_mut().objs.display.state_only = !warm && !copies;
        let none = [PadStatus::default(); 4];
        let f = s.tick(none);
        s.game_mut().objs.display.state_only = false;
        seek.at += 1;
        self.ticked(s, seek.at);
        if s.ended {
            return Step::Ended(f);
        }
        let copied = || f.draws.iter().any(|d| matches!(d, Draw::ScreenCopy { .. }));
        if !warm && !(copies && copied()) {
            s.recycle(f);
            self.seek = Some(seek);
            return Step::Quiet;
        }
        if seek.at >= seek.target {
            return Step::Done(f);
        }
        self.seek = Some(seek);
        Step::Warm(f)
    }

    /// One step back from `now` ticks while rewinding: the session at `now - 1`, run from the
    /// nearest state the rewind keeps (kept first, over the keyframe's stretch, if need be) with
    /// the mix log off and the sound quiet; the tick's frame to show, none at the first tick.
    pub fn rewind_step(&mut self, s: &mut Session, now: u64) -> Option<Frame> {
        let target = now.checked_sub(1).filter(|&t| t >= 1)?;
        self.finished = false;
        if let Some(snd) = &mut s.sound {
            snd.quiet = true;
        }
        s.game_mut().audio.mix = None;
        let none = [PadStatus::default(); 4];
        let covered = self.rewind.as_ref().is_some_and(|r| {
            r.from < target && target <= r.from + REWIND_EVERY * r.states.len() as u64
        });
        if !covered {
            let k = self.keyframes.at_or_before(target - 1)?;
            restore(s, &k.run);
            let from = k.tick;
            let mut states = vec![s.run.clone()];
            s.game_mut().objs.display.state_only = true;
            for t in from + 1..target {
                let f = s.tick(none);
                s.recycle(f);
                if (t - from).is_multiple_of(REWIND_EVERY) {
                    states.push(s.run.clone());
                }
            }
            s.game_mut().objs.display.state_only = false;
            self.rewind = Some(Rewind { from, states });
        }
        let r = self.rewind.as_ref().expect("the rewind's states");
        let i = ((target - 1 - r.from) / REWIND_EVERY) as usize;
        let i = i.min(r.states.len() - 1);
        restore(s, &r.states[i]);
        let at = r.from + REWIND_EVERY * i as u64;
        s.game_mut().objs.display.state_only = true;
        for _ in at + 1..target {
            let f = s.tick(none);
            s.recycle(f);
        }
        s.game_mut().objs.display.state_only = false;
        let f = s.tick(none);
        self.read_frame(s, target);
        Some(f)
    }

    /// The bar's text for the replay at `tick` ticks.
    pub fn bar_text(&self, tick: u64) -> BarText {
        let p = self.position(tick);
        let status = if let Some(s) = self.seek {
            let time = time_text(&self.position(s.target).at_tick(s.target));
            crate::text::Text::ViewerSeeking.with(&[("time", &time)])
        } else if self.rewinding.is_some() {
            crate::text::Text::ViewerRewinding.get().to_owned()
        } else if self.finished {
            format!("{END} {}", self.leave)
        } else if self.paused {
            crate::text::Text::ViewerPaused.get().to_owned()
        } else if self.speed != Speed::Normal {
            crate::text::Text::ViewerSpeed.with(&[("speed", &self.speed.name())])
        } else {
            crate::text::Text::ViewerPlaying.get().to_owned()
        };
        BarText {
            status,
            time: format!("{} / {}", time_text(&p), clock(p.last + 1 - p.first)),
            progress: tick as f32 / p.end.max(1) as f32,
        }
    }
}

impl Position {
    /// The position `tick` would be at, its frame read from the ticks.
    pub fn at_tick(&self, tick: u64) -> Position {
        let offset = self.tick as i64 - i64::from(self.frame);
        let frame =
            (tick as i64 - offset).clamp(i64::from(self.first) - 1, i64::from(self.last) + 1);
        Position {
            tick,
            frame: frame as i32,
            ..*self
        }
    }
}

/// Whether the stage copies frames into textures it shows later: Pokémon Stadium's big screen
/// (`game::gr::pokemon_stadium`'s three screens, each copied when it's asked to be and shown
/// until the next copy, a zoomed view perhaps for seconds). A copy is drawn from the frame, which
/// shows the copy before it on the big screen, so a seek draws every tick that copies, not only
/// the last few: the screens then hold what they held in the straight run.
pub fn copies_frames(game: &melee_sim::game::state::Game) -> bool {
    (0..3).any(|i| game.gr.stadium_screen(i).is_some())
}

/// Restores the session's match from a state kept earlier: it plays on from there as it did.
fn restore(s: &mut Session, from: &Run) {
    use melee_render::predict::Ahead;
    s.run.restore_from(from);
    s.ended = false;
    s.length = None;
}

/// "M:SS (frame N)": the time since the replay's first frame, and Slippi's frame number.
pub fn time_text(p: &Position) -> String {
    let frame = p.frame.clamp(p.first, p.last + 1);
    crate::text::Text::ViewerTime.with(&[("time", &clock(frame - p.first)), ("frame", &frame)])
}

/// `frames` as "M:SS".
fn clock(frames: i32) -> String {
    let s = i64::from(frames.max(0)) / TICKS_A_SECOND;
    format!("{}:{:02}", s / 60, s % 60)
}

/// The bar's status at the replay's end, and how it's left: from the Recordings tab, or from the
/// command line.
pub const END: crate::text::Text = crate::text::Text::ViewerEnd;
pub const LEAVE_PANEL: crate::text::Text = crate::text::Text::ViewerLeavePanel;
pub const LEAVE_QUITS: crate::text::Text = crate::text::Text::ViewerLeaveQuits;

/// A key's control (winit's key code's name), and whether it's the rewind key (held).
pub fn key_control(name: &str, pressed: bool, repeat: bool) -> Option<Control> {
    let c = match (name, pressed) {
        ("Comma", p) if !repeat => Control::Rewind(p),
        ("Comma", _) => return None,
        (_, false) => return None,
        ("Space", true) if !repeat => Control::PlayPause,
        ("Period", true) => Control::Step,
        ("ArrowLeft", true) => Control::SeekBy(-SEEK_STEP),
        ("ArrowRight", true) => Control::SeekBy(SEEK_STEP),
        ("ArrowUp", true) if !repeat => Control::Faster,
        ("ArrowDown", true) if !repeat => Control::Slower,
        _ => return None,
    };
    Some(c)
}

/// Whether a key is one of the viewer's (so not the keyboard controller's).
pub fn is_key(name: &str) -> bool {
    matches!(
        name,
        "Comma" | "Space" | "Period" | "ArrowLeft" | "ArrowRight" | "ArrowUp" | "ArrowDown"
    )
}

/// `--viewer-script`'s controls (for testing the player's viewer without keys): `SECONDS:CONTROL`
/// pairs separated by commas, the seconds from the replay's start, each control one of `pause`,
/// `play`, `step`, `back`, `rewind` and `rewind-end` (held and let go), `seek+N` and `seek-N`
/// (ticks), `seek=N` (to a tick), `half`, `normal`, `double`, `fast`, and `leave` (as Esc and
/// Back to Melee leave it, or Esc without the panel).
pub fn parse_script(script: &str) -> Result<Vec<(Duration, Control)>, String> {
    let mut out = Vec::new();
    for item in script.split(',').map(str::trim).filter(|i| !i.is_empty()) {
        let bad = || format!("--viewer-script: {item:?} isn't SECONDS:CONTROL");
        let (at, what) = item.split_once(':').ok_or_else(bad)?;
        let at: f64 = at.parse().map_err(|_| bad())?;
        let ticks = |n: &str| n.parse::<u64>().map_err(|_| bad());
        let c = match what {
            "pause" => Control::Pause,
            "play" => Control::Play,
            "step" => Control::Step,
            "back" => Control::Back,
            "rewind" => Control::Rewind(true),
            "rewind-end" => Control::Rewind(false),
            "half" => Control::Speed(Speed::Half),
            "normal" => Control::Speed(Speed::Normal),
            "double" => Control::Speed(Speed::Double),
            "fast" => Control::Speed(Speed::Fast),
            "leave" => Control::Leave,
            w if w.starts_with("seek+") => Control::SeekBy(ticks(&w[5..])? as i64),
            w if w.starts_with("seek-") => Control::SeekBy(-(ticks(&w[5..])? as i64)),
            w if w.starts_with("seek=") => Control::SeekTo(ticks(&w[5..])?),
            _ => return Err(bad()),
        };
        out.push((Duration::from_secs_f64(at.max(0.0)), c));
    }
    out.sort_by_key(|(at, _)| *at);
    Ok(out)
}

/// A held button repeats after this, then every [`PAD_REPEAT`].
const PAD_FIRST_REPEAT: Duration = Duration::from_millis(400);
const PAD_REPEAT: Duration = Duration::from_millis(100);

/// The controllers' presses as the viewer's controls: A pauses and plays, the D-pad's right
/// steps a frame (repeating while held), its left rewinds while held, L and R seek five seconds
/// back and on (repeating), its up and down change the speed, Start opens the settings. A
/// button held when it started (the press that closed the panel) does nothing until let go.
#[derive(Default)]
pub struct Pads {
    held: [u16; 4],
    /// The repeating button held, and when it repeats.
    repeat: [Option<(u16, Instant)>; 4],
}

/// The buttons the viewer reads.
const PAD_BUTTONS: u16 = BUTTON_A
    | BUTTON_LEFT
    | BUTTON_RIGHT
    | BUTTON_UP
    | BUTTON_DOWN
    | TRIGGER_L
    | TRIGGER_R
    | BUTTON_START;

impl Pads {
    /// What's held now is held from before.
    pub fn reset(&mut self, pads: &[PadStatus; 4]) {
        for (i, p) in pads.iter().enumerate() {
            let b = buttons(p);
            self.held[i] = b;
            self.repeat[i] = None;
        }
    }

    /// The controls from the controllers as read at `now`.
    pub fn read(&mut self, pads: &[PadStatus; 4], now: Instant) -> Vec<Control> {
        let mut out = Vec::new();
        for (i, p) in pads.iter().enumerate() {
            let b = buttons(p);
            let pressed = b & !self.held[i];
            let released = self.held[i] & !b;
            self.held[i] = b;
            for (bit, c) in [
                (BUTTON_A, Control::PlayPause),
                (BUTTON_UP, Control::Faster),
                (BUTTON_DOWN, Control::Slower),
                (BUTTON_START, Control::Settings),
                (BUTTON_LEFT, Control::Rewind(true)),
            ] {
                if pressed & bit != 0 {
                    out.push(c);
                }
            }
            if released & BUTTON_LEFT != 0 {
                out.push(Control::Rewind(false));
            }
            for (bit, c) in [
                (BUTTON_RIGHT, Control::Step),
                (TRIGGER_L, Control::SeekBy(-SEEK_STEP)),
                (TRIGGER_R, Control::SeekBy(SEEK_STEP)),
            ] {
                if pressed & bit != 0 {
                    out.push(c);
                    self.repeat[i] = Some((bit, now + PAD_FIRST_REPEAT));
                } else if b & bit != 0
                    && let Some((r, at)) = self.repeat[i]
                    && r == bit
                    && now >= at
                {
                    out.push(c);
                    self.repeat[i] = Some((bit, now + PAD_REPEAT));
                }
            }
            if self.repeat[i].is_some_and(|(r, _)| b & r == 0) {
                self.repeat[i] = None;
            }
        }
        out
    }
}

/// A controller's buttons the viewer reads (none from one that isn't there).
fn buttons(p: &PadStatus) -> u16 {
    if p.err != 0 {
        0
    } else {
        p.button & PAD_BUTTONS
    }
}

/// What the bar shows.
pub struct BarText {
    pub status: String,
    /// "M:SS (frame N) / M:SS".
    pub time: String,
    /// How far through the replay, 0 to 1.
    pub progress: f32,
}

/// The bar over a frame `w` by `h`: what plays, a line of how far, the time and the frame, and
/// the keys' and the controller's help.
pub fn bar(
    painter: &mut crate::ui::Painter,
    gpu: &crate::present::Gpu,
    text: &BarText,
    view: &wgpu::TextureView,
    w: u32,
    h: u32,
) {
    let zoom = painter.ctx.zoom_factor();
    let size = egui::vec2(w as f32, h as f32) / zoom;
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
        ..Default::default()
    };
    let out = painter.ctx.run_ui(input, |ui| {
        egui::Area::new(egui::Id::new("replay-bar"))
            .anchor(egui::Align2::CENTER_BOTTOM, [0.0, -12.0])
            .show(ui.ctx(), |ui| {
                egui::Frame::new()
                    .fill(egui::Color32::from_black_alpha(200))
                    .inner_margin(10.0)
                    .corner_radius(4.0)
                    .show(ui, |ui| {
                        let width = (size.x - 48.0).clamp(200.0, 900.0);
                        ui.set_width(width);
                        let white = egui::Color32::WHITE;
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new(&text.status).color(white).strong());
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.label(
                                        egui::RichText::new(&text.time).color(white).monospace(),
                                    );
                                },
                            );
                        });
                        let (rect, _) =
                            ui.allocate_exact_size(egui::vec2(width, 6.0), egui::Sense::hover());
                        let p = ui.painter();
                        p.rect_filled(rect, 3.0, egui::Color32::from_gray(70));
                        let mut done = rect;
                        done.set_width(rect.width() * text.progress.clamp(0.0, 1.0));
                        p.rect_filled(done, 3.0, egui::Color32::from_rgb(90, 160, 255));
                        let grey = egui::Color32::from_gray(190);
                        ui.label(
                            egui::RichText::new(crate::text::Text::ViewerKeys.get())
                                .color(grey)
                                .small(),
                        );
                        ui.label(
                            egui::RichText::new(crate::text::Text::ViewerPad.get())
                                .color(grey)
                                .small(),
                        );
                    });
            });
    });
    painter.paint(gpu, out, view, w, h);
}

#[cfg(test)]
mod tests {
    use super::*;
    use melee_sim::input::pad::ERR_NO_CONTROLLER;

    #[test]
    fn the_speeds_scale_the_tick_and_step_within_their_ends() {
        let t = Duration::from_millis(16);
        assert_eq!(Speed::Half.tick(t), Some(Duration::from_millis(32)));
        assert_eq!(Speed::Normal.tick(t), Some(t));
        assert_eq!(Speed::Double.tick(t), Some(Duration::from_millis(8)));
        assert_eq!(Speed::Fast.tick(t), None);
        assert_eq!(Speed::Normal.step(1), Speed::Double);
        assert_eq!(Speed::Double.step(1), Speed::Fast);
        assert_eq!(Speed::Fast.step(1), Speed::Fast);
        assert_eq!(Speed::Normal.step(-1), Speed::Half);
        assert_eq!(Speed::Half.step(-1), Speed::Half);
    }

    #[test]
    fn the_time_reads_minutes_seconds_and_slippis_frame() {
        let p = Position {
            tick: 0,
            frame: -123,
            end: 0,
            first: -123,
            last: 13461,
        };
        assert_eq!(time_text(&p), "0:00 (frame -123)");
        let p = Position { frame: 3477, ..p };
        assert_eq!(time_text(&p), "1:00 (frame 3477)");
        // Before the first frame's read, and past the last.
        assert_eq!(
            time_text(&Position { frame: -124, ..p }),
            "0:00 (frame -123)"
        );
        assert_eq!(
            time_text(&Position { frame: 20000, ..p }),
            "3:46 (frame 13462)"
        );
        assert_eq!(clock(-5), "0:00");
        // Slippi's frame is the tick's less its offset.
        let at = Position {
            tick: 1000,
            frame: 876,
            ..p
        }
        .at_tick(301);
        assert_eq!(at.frame, 177);
    }

    #[test]
    fn the_script_reads_its_controls_in_time_order() {
        let s =
            parse_script("2:seek=900, 1.5:pause,3:seek-300,4:seek+60,5:fast,6:rewind,7:rewind-end")
                .unwrap();
        let at = |secs: f64| Duration::from_secs_f64(secs);
        assert_eq!(
            s,
            vec![
                (at(1.5), Control::Pause),
                (at(2.0), Control::SeekTo(900)),
                (at(3.0), Control::SeekBy(-300)),
                (at(4.0), Control::SeekBy(60)),
                (at(5.0), Control::Speed(Speed::Fast)),
                (at(6.0), Control::Rewind(true)),
                (at(7.0), Control::Rewind(false)),
            ]
        );
        assert!(parse_script("1:jump").is_err());
        assert!(parse_script("x:pause").is_err());
        assert!(parse_script("1:seek=x").is_err());
        assert_eq!(parse_script("").unwrap(), vec![]);
    }

    #[test]
    fn the_keys_make_their_controls() {
        assert_eq!(key_control("Space", true, false), Some(Control::PlayPause));
        assert_eq!(key_control("Space", true, true), None);
        assert_eq!(key_control("Space", false, false), None);
        assert_eq!(key_control("Period", true, true), Some(Control::Step));
        assert_eq!(
            key_control("Comma", true, false),
            Some(Control::Rewind(true))
        );
        assert_eq!(key_control("Comma", true, true), None);
        assert_eq!(
            key_control("Comma", false, false),
            Some(Control::Rewind(false))
        );
        assert_eq!(
            key_control("ArrowLeft", true, true),
            Some(Control::SeekBy(-300))
        );
        assert_eq!(
            key_control("ArrowRight", true, false),
            Some(Control::SeekBy(300))
        );
        assert_eq!(key_control("ArrowUp", true, false), Some(Control::Faster));
        assert_eq!(key_control("ArrowDown", true, false), Some(Control::Slower));
        assert_eq!(key_control("KeyX", true, false), None);
        assert!(is_key("Comma") && !is_key("KeyX"));
    }

    fn pad(button: u16) -> [PadStatus; 4] {
        let mut p = [PadStatus {
            err: ERR_NO_CONTROLLER,
            ..PadStatus::default()
        }; 4];
        p[1] = PadStatus {
            button,
            ..PadStatus::default()
        };
        p
    }

    #[test]
    fn the_controllers_make_their_controls() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut p = Pads::default();
        // Held when it started: nothing until let go.
        p.reset(&pad(BUTTON_A));
        assert_eq!(p.read(&pad(BUTTON_A), ms(0)), vec![]);
        assert_eq!(p.read(&pad(0), ms(10)), vec![]);
        assert_eq!(p.read(&pad(BUTTON_A), ms(20)), vec![Control::PlayPause]);
        assert_eq!(p.read(&pad(BUTTON_A), ms(30)), vec![]);
        // The D-pad's right steps, then repeats while held.
        assert_eq!(p.read(&pad(BUTTON_RIGHT), ms(40)), vec![Control::Step]);
        assert_eq!(p.read(&pad(BUTTON_RIGHT), ms(300)), vec![]);
        assert_eq!(p.read(&pad(BUTTON_RIGHT), ms(450)), vec![Control::Step]);
        assert_eq!(p.read(&pad(BUTTON_RIGHT), ms(500)), vec![]);
        assert_eq!(p.read(&pad(BUTTON_RIGHT), ms(560)), vec![Control::Step]);
        // Its left rewinds while held.
        assert_eq!(
            p.read(&pad(BUTTON_LEFT), ms(600)),
            vec![Control::Rewind(true)]
        );
        assert_eq!(p.read(&pad(BUTTON_LEFT), ms(1600)), vec![]);
        assert_eq!(p.read(&pad(0), ms(1700)), vec![Control::Rewind(false)]);
        assert_eq!(
            p.read(&pad(TRIGGER_L), ms(1800)),
            vec![Control::SeekBy(-300)]
        );
        assert_eq!(
            p.read(&pad(TRIGGER_R), ms(1810)),
            vec![Control::SeekBy(300)]
        );
        assert_eq!(p.read(&pad(BUTTON_UP), ms(1820)), vec![Control::Faster]);
        assert_eq!(p.read(&pad(BUTTON_DOWN), ms(1830)), vec![Control::Slower]);
        assert_eq!(
            p.read(&pad(BUTTON_START), ms(1840)),
            vec![Control::Settings]
        );
        // A controller that isn't there presses nothing.
        let mut gone = pad(BUTTON_A);
        gone[1].err = ERR_NO_CONTROLLER;
        assert_eq!(p.read(&gone, ms(1850)), vec![]);
    }

    #[test]
    fn keyframes_thin_out_past_the_most_kept() {
        let mut k = Keyframes::new(10, 4);
        // Only on the interval, once.
        assert!(k.wants(0) && k.wants(30) && !k.wants(15));
        let ticks = |k: &Keyframes| k.ticks().collect::<Vec<_>>();
        let frame = |tick| Keyframe {
            tick,
            run: dummy(),
            mixer: None,
            log: None,
        };
        for t in [0, 10, 20, 30] {
            k.insert(frame(t));
        }
        assert!(!k.wants(20));
        assert_eq!(k.at_or_before(25).map(|f| f.tick), Some(20));
        assert_eq!(k.at_or_before(20).map(|f| f.tick), Some(20));
        assert_eq!(k.at_or_before(9).map(|f| f.tick), Some(0));
        k.insert(frame(40));
        assert_eq!(ticks(&k), vec![0, 20, 40]);
        assert_eq!(k.every(), 20);
        assert!(!k.wants(50) && k.wants(60));
    }

    /// A state the keyframes' bookkeeping tests hold, never run.
    fn dummy() -> Run {
        let game = Box::new(melee_sim::game::state::Game::default());
        Run::Match(Box::new(melee_sim::game::vs_match::Match::resume(
            game,
            Default::default(),
        )))
    }
}
