//! The replay viewer's controls (docs/milestone-7.md, task 15; docs/player.md, "Replay viewer
//! controls"): pause, frame advance, a seek bar with the time and the frame, rewind, and the
//! speed, on keys, a controller and the settings panel's Recordings tab, for a replay's match
//! (`--replay`, or Play in the Recordings tab).
//!
//! **What a seek restores.** The replay's keyframes, every [`KEYFRAME_TICKS`] ticks, are built
//! ahead on a thread of their own as the replay opens ([`Ahead`]), and kept as it plays (and as a
//! seek runs past one): the match's state (a clone, the predictor's `restore_from`) and the
//! mixer's (`melee_audio::Mixer`, a clone whose ARAM pages it shares). A seek draws stretches of
//! ticks unshown ([`Plan`]): the last [`WARM_FRAMES`] before its target, and on Pokémon Stadium
//! those its screens' copies need ([`Screens`]). It restores the latest keyframe before its first
//! stretch (or goes on from where the session is, when that's nearer), runs the ticks before each
//! stretch with the state-only display pass (`Display::state_only`), from a nearer keyframe when
//! there is one, and each stretch's with the full pass, their frames drawn by the frame builder
//! and renderer the player has and not shown, the target's shown. The mixer mixes every tick a
//! seek runs, so the mix after a seek is the straight run's from its first sample; what plays
//! fades in ([`crate::sound::FADE`]). Elsewhere a fresh frame builder and renderer draw the
//! straight run's frame at once; on Pokémon Stadium the renderer carries the stage's copies of
//! the frame, and a seek has it forget them ([`Viewer::take_forget`]) before drawing what the
//! straight run's screens hold.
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

mod screens;
pub use screens::Screens;

/// Ticks between keyframes (10 s at 60 fps): a seek runs at most this many with the state-only
/// pass before each stretch it draws.
pub const KEYFRAME_TICKS: u64 = 600;
/// The most keyframes kept (about 1.5–1.9 MB each with their mixers' own ARAM pages, so under
/// ~60 MB at most): past it every other one goes and they're twice as far apart (a replay longer
/// than 5:10 keeps them 1,200 ticks apart, one longer than 10:20 2,400).
pub const MAX_KEYFRAMES: usize = 32;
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
        let mixer = s.sound.as_ref().map(crate::sound::Sound::keep);
        let log = mixer
            .is_some()
            .then(|| s.game().audio.mix.clone())
            .flatten();
        self.insert(Keyframe {
            tick,
            run: s.run.clone(),
            mixer,
            log,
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

/// The interval between keyframes for a replay `end` ticks long: [`KEYFRAME_TICKS`], doubled
/// until its keyframes from the first tick to the end are at most [`MAX_KEYFRAMES`] (the
/// thinning rule's interval at the replay's end, so keyframes built ahead never thin).
pub fn interval(end: u64) -> u64 {
    let mut every = KEYFRAME_TICKS;
    while end / every + 1 > MAX_KEYFRAMES as u64 {
        every *= 2;
    }
    every
}

/// A replay's keyframes built ahead (docs/player.md, "Replay viewer controls"): a replay's
/// inputs are all known as it opens, so a thread of its own, at the lowest priority, plays the
/// replay's match on a copy of its own (the match, the mixer and the mix log as they were before
/// the first tick, as a keyframe holds them) with the state-only display pass, mixing every tick
/// quietly, and hands on a [`Keyframe`] at every interval, until the replay's end. The viewer
/// takes them as they come ([`Viewer::take_ahead`]), so a seek starts at most a keyframe's
/// stretch from its target once the thread has passed it. Nothing is shared but the archives
/// (read only) and ARAM's pages (copied on write): the shown run doesn't wait for it.
pub struct Ahead {
    made: std::sync::mpsc::Receiver<Made>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The ticks the thread has run, and whether it's done.
    reached: std::sync::Arc<std::sync::atomic::AtomicU64>,
    finished: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// When it started and, once done, how long it took (for the log).
    started: Instant,
    done: Option<Duration>,
}

impl Ahead {
    /// Starts building keyframes every `every` ticks up to `end` from the session `s` as it
    /// stands before its first tick, the thread at the lowest priority when `lowest`. None for a
    /// session that isn't a replay's match.
    pub fn start(s: &Session, every: u64, end: u64, lowest: bool) -> Option<Ahead> {
        use std::sync::atomic::{AtomicBool, AtomicU64};
        let replay = s.replay.clone()?;
        // Never build ahead on a live/growing comm replay: its snapshot can contain unfinalized
        // rolled-back frames that the foreground waits to finalize, and foreground playback does
        // not overwrite already-inserted keyframes.
        if s.cli.is_some() && !replay.game_ended && replay.raw_live {
            return None;
        }
        let Run::Match(_) = &s.run else { return None };
        let mixer = s.sound.as_ref().map(crate::sound::Sound::keep);
        let mut run = s.run.clone();
        run.game_mut().audio.mix = mixer
            .is_some()
            .then(|| s.game().audio.mix.clone())
            .flatten();
        let fp = s.fp;
        let end_frame = s
            .cli
            .as_ref()
            .map_or(i32::MAX, |p| p.comm.current.end_frame);
        let (tx, made) = std::sync::mpsc::channel();
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let reached = std::sync::Arc::new(AtomicU64::new(0));
        let finished = std::sync::Arc::new(AtomicBool::new(false));
        let (stop2, reached2, finished2) = (stop.clone(), reached.clone(), finished.clone());
        std::thread::Builder::new()
            .name("replay keyframes".into())
            .stack_size(crate::GAME_STACK)
            .spawn(move || {
                let _fp = crate::ResetFpMode;
                if lowest {
                    lowest_priority();
                }
                build(
                    run, mixer, &replay, end_frame, fp, every, end, &tx, &stop2, &reached2,
                );
                finished2.store(true, std::sync::atomic::Ordering::Release);
            })
            .ok()?;
        Some(Ahead {
            made,
            stop,
            reached,
            finished,
            started: Instant::now(),
            done: None,
        })
    }

    /// The ticks the thread has run so far.
    pub fn reached(&self) -> u64 {
        self.reached.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Whether the thread is done: every keyframe it makes is made (sent, if not yet taken).
    pub fn finished(&self) -> bool {
        self.finished.load(std::sync::atomic::Ordering::Acquire)
    }
}

impl Drop for Ahead {
    /// The thread stops at its next tick (it isn't waited for: at the lowest priority it may
    /// not run for a while).
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// What [`Ahead`]'s thread hands on.
enum Made {
    Keyframe(Box<Keyframe>),
    /// On Pokémon Stadium, what the ticks from this one on did with its screens
    /// ([`screens::tick_of`]).
    Screens(u64, Vec<u8>),
}

/// Replay input source bounded by a comm-file clip's `end_frame` so background keyframe building
/// terminates on the exact same terminal tick as foreground `comm::Feed` playback.
struct ClippedDevice<'a> {
    replay: &'a melee_slippi::Replay,
    end_frame: i32,
}

impl melee_sim::game::playback::Source for ClippedDevice<'_> {
    fn frame(&mut self, index: i32) -> melee_sim::game::playback::Frame {
        if index > self.end_frame {
            return melee_sim::game::playback::Frame::terminate();
        }
        melee_slippi::Device(self.replay).frame(index)
    }

    fn has_player(&mut self, index: i32, port: u8) -> bool {
        melee_slippi::Device(self.replay).has_player(index, port)
    }

    fn players(&mut self, index: i32) -> [bool; 4] {
        melee_slippi::Device(self.replay).players(index)
    }
}

/// [`Ahead`]'s thread: plays `run` with `replay`'s inputs (bounded by `end_frame`), mixing with
/// `mixer`, a keyframe sent every `every` ticks, until `end`, the match's end, `stop` or the
/// viewer gone. On Pokémon Stadium each tick runs the full display pass, whose draws say what it
/// did with the screens; elsewhere the state-only one.
#[allow(clippy::too_many_arguments)]
fn build(
    mut run: Run,
    mut mixer: Option<melee_audio::Mixer>,
    replay: &melee_slippi::Replay,
    end_frame: i32,
    fp: melee_sim::gekko_fp::FpMode,
    every: u64,
    end: u64,
    tx: &std::sync::mpsc::Sender<Made>,
    stop: &std::sync::atomic::AtomicBool,
    reached: &std::sync::atomic::AtomicU64,
) {
    use std::sync::atomic::Ordering;
    melee_sim::gekko_fp::set_fp_mode(fp);
    let mut tick = 0;
    // Whether the stage copies frames (known after the first tick, which runs the full pass).
    let mut stadium = false;
    // The screens' ticks not sent yet, the last this tick's.
    let mut batch: Vec<u8> = Vec::new();
    while tick < end && !stop.load(Ordering::Relaxed) {
        let Run::Match(m) = &mut run else { return };
        m.game.objs.display.state_only = tick > 0 && !stadium;
        let f = m.step_replay(&mut ClippedDevice { replay, end_frame });
        m.game.objs.display.state_only = false;
        stadium |= copies_frames(&m.game);
        if stadium {
            batch.push(screens::tick_of(&m.game, &f.draws));
        }
        let ended = f.ended;
        m.recycle(f);
        if let Some(mixer) = &mut mixer {
            crate::sound::mix_discard_with(mixer, &mut m.game.audio, &m.data);
        }
        tick += 1;
        reached.store(tick, Ordering::Relaxed);
        let keyframe = tick.is_multiple_of(every);
        if !batch.is_empty() && (ended || keyframe || batch.len() >= 60) {
            let from = tick + 1 - batch.len() as u64;
            if tx
                .send(Made::Screens(from, std::mem::take(&mut batch)))
                .is_err()
            {
                return;
            }
        }
        if ended {
            return;
        }
        if keyframe {
            let k = Keyframe {
                tick,
                run: run.clone(),
                log: mixer
                    .is_some()
                    .then(|| run.game().audio.mix.clone())
                    .flatten(),
                mixer: mixer.clone(),
            };
            if tx.send(Made::Keyframe(Box::new(k))).is_err() {
                return;
            }
        }
    }
}

/// The calling thread runs at the lowest priority there is: only when nothing else wants the
/// processor.
fn lowest_priority() {
    #[cfg(windows)]
    // SAFETY: the current thread's pseudo handle, always valid.
    unsafe {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_IDLE,
        };
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_IDLE);
    }
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ))]
    // SAFETY: a plain system call; on Linux `who` 0 names the calling thread alone.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 19);
    }
    #[cfg(target_os = "macos")]
    // SAFETY: a plain system call on the calling thread.
    unsafe {
        libc::setpriority(libc::PRIO_DARWIN_THREAD, 0, libc::PRIO_DARWIN_BG);
    }
}

/// Maximum snapshots kept in a single rewind span so long replays with wide keyframe gaps cannot
/// allocate hundreds of megabytes of `Run` clones on the window thread.
const MAX_REWIND_STATES: usize = 32;

/// A rewind's states: after `from` ticks and every `step` ticks after, up to where the rewind
/// started.
struct Rewind {
    from: u64,
    step: u64,
    states: Vec<Run>,
}

/// An in-progress sliced rewind span build, replaying from keyframe `from` toward `target` across
/// UI slices so rewinding across a keyframe boundary never freezes the window thread.
struct RewindBuild {
    target: u64,
    from: u64,
    at: u64,
    step: u64,
    states: Vec<Run>,
    /// Spare `Run` buffers recycled from the previous rewind span via `clone_from`.
    reuse: Vec<Run>,
}

/// An in-progress sliced replay from a cached [`Rewind`] span snapshot toward `target` so large
/// keyframe gaps cannot stall the window thread past its per-slice deadline.
struct RewindReplay {
    target: u64,
    at: u64,
}

/// One slice of [`Viewer::rewind_slice`].
pub enum RewindStep {
    /// Still building the rewind span from the preceding keyframe; keep showing the last frame.
    Busy,
    /// Reached `now - 1` and produced its frame to show.
    Frame(Frame),
    /// Already at tick 1 (the replay's start).
    AtStart,
}

/// A seek under way: the session is at `at` ticks, going to `target` ([`Viewer::seek_step`]).
#[derive(Clone, Copy, Debug)]
pub struct Seek {
    pub target: u64,
    pub at: u64,
    /// Where it started from (a keyframe's tick, or where the replay was), for its meter.
    pub from: u64,
    /// When it started, for the log and the meter.
    pub started: Instant,
    /// Whether this seek already replanned after hitting `s.ended` on an unrendered pass (guards
    /// against repeated backward keyframe walks if `comm.json` switches replays mid-seek).
    replanned: bool,
}

impl Seek {
    /// How far it's got, 0 to 1.
    pub fn done(&self) -> f32 {
        let all = self.target.saturating_sub(self.from).max(1);
        (self.at.saturating_sub(self.from) as f32 / all as f32).clamp(0.0, 1.0)
    }
}

/// What a seek draws: stretches of ticks, in order and apart, the last ending at the target;
/// none while the ticks it needs aren't known yet (Pokémon Stadium's screens, [`Screens`]),
/// which it runs first.
struct Plan {
    stretches: Option<Vec<(u64, u64)>>,
    /// The stretches from the screens' ticks ([`Screens::plan`]): each stretch's start has the
    /// renderer forget the copies the straight run no longer holds.
    modeled: bool,
}

/// What a seek's tick did.
pub enum Step {
    /// Waiting for a live comm-file replay to write the next frame (non-blocking poll).
    Waiting,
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
    /// The keyframes built ahead ([`Viewer::build_ahead`]).
    ahead: Option<Ahead>,
    pub paused: bool,
    pub speed: Speed,
    /// Rewinding (held), and when its next step is due.
    pub rewinding: Option<Instant>,
    rewind: Option<Rewind>,
    rewind_build: Option<RewindBuild>,
    rewind_replay: Option<RewindReplay>,
    pub seek: Option<Seek>,
    /// The last seek as it finished (its ticks run), once over.
    pub sought: Option<Seek>,
    plan: Plan,
    /// The ticks' doings with Pokémon Stadium's screens, as known so far, and whether the
    /// stage has them.
    screens: Screens,
    stadium: bool,
    /// The screens whose copies the renderer forgets before it draws the next frame
    /// ([`Viewer::take_forget`]), as a mask.
    forget: u8,
    /// A rewind ran: its frames skip the warm-up, so what the renderer holds isn't the straight
    /// run's until a seek makes it so.
    rewound: bool,
    /// The replay reached its end and stays on its last frame, paused ([`Viewer::finish`]).
    pub finished: bool,
    /// How the replay is left, for the bar at its end ([`LEAVE_PANEL`], [`LEAVE_QUITS`]).
    pub leave: crate::text::Text,
    /// The replay's first and last frames (Slippi's numbering, the first -123).
    first: i32,
    last: i32,
    /// Optional comm-file clip `endFrame` cap so seeks and keyframes never go past the clip's end.
    clip_end: Option<i32>,
    /// Whether this replay is a still-growing live Slippi comm stream (`raw_live && !game_ended`):
    /// while growing, seeks clamp to `last` (the newest playable frame) instead of `last + 1`, so
    /// mirror seeks never block on an unfinalized/unwritten EOF tick.
    live_growing: bool,
    /// Ticks run less the frame read, as last seen (Slippi's frame is read a tick after the
    /// match's start, so 124 for a replay from -123).
    offset: i64,
    /// The replay's frame after the ticks run (its last read).
    pub frame: i32,
    /// The bar shows until then while playing (always while paused).
    pub shown_until: Option<Instant>,
    /// Tier 1 match summary and stock-loss timeline computed once from the replay.
    pub stats: Option<std::sync::Arc<melee_slippi::stats::MatchStats>>,
}

/// Where a replay is: the ticks its session has run, the replay's frame it last read, the
/// ticks to its end and its first and last frames.
/// Where a replay is: the ticks run, Slippi's frame number, the fixed `tick - frame` offset,
/// the ticks to its end, and its first and last frames.
#[derive(Clone, Copy, Debug)]
pub struct Position {
    pub tick: u64,
    pub frame: i32,
    pub offset: i64,
    pub end: u64,
    pub first: i32,
    pub last: i32,
}

/// Last frame index the viewer exposes for seeking: the replay's highest stored frame, capped at
/// the finalized edge ([`crate::comm::playable_latest`]) and any comm-file clip `endFrame`.
fn viewer_last(r: &melee_slippi::Replay, is_cli: bool, clip_end: Option<i32>) -> Option<i32> {
    let last_frame = *r.frames.keys().next_back()?;
    let mut last = if is_cli {
        let first = *r.frames.keys().next()?;
        crate::comm::playable_latest(r).map_or(first, |p| last_frame.min(p))
    } else {
        last_frame
    };
    if let Some(end_frame) = clip_end {
        last = last.min(end_frame);
    }
    Some(last)
}

impl Viewer {
    /// A viewer for the replay `s` plays, before its first tick: its start kept as the first
    /// keyframe.
    pub fn new(s: &Session) -> Option<Viewer> {
        let r = s.replay.as_ref()?;
        let first = *r.frames.keys().next()?;
        let clip_end = s.cli.as_ref().map(|p| p.comm.current.end_frame);
        let last = viewer_last(r, s.cli.is_some(), clip_end)?.max(first);
        let live_growing = s.cli.is_some()
            && r.raw_live
            && !r.game_ended
            && clip_end.is_none_or(|e| crate::comm::playable_latest(r).is_none_or(|p| p < e));
        let stats = (!live_growing)
            .then(|| std::sync::Arc::new(melee_slippi::stats::MatchStats::from_replay(r)));
        let mut v = Viewer {
            keyframes: Keyframes::new(KEYFRAME_TICKS, MAX_KEYFRAMES),
            ahead: None,
            paused: false,
            speed: Speed::Normal,
            rewinding: None,
            rewind: None,
            rewind_build: None,
            rewind_replay: None,
            seek: None,
            sought: None,
            plan: Plan {
                stretches: None,
                modeled: false,
            },
            screens: Screens::default(),
            stadium: copies_frames(s.game()),
            forget: 0,
            rewound: false,
            first,
            last,
            clip_end,
            live_growing,
            offset: 1 - i64::from(first),
            frame: first.saturating_sub(1),
            shown_until: None,
            finished: false,
            leave: LEAVE_QUITS,
            stats,
        };
        // The interval the thinning would come to at the replay's end, from the start.
        v.keyframes = Keyframes::new(interval(v.end()), MAX_KEYFRAMES);
        v.keyframes.keep(0, s);
        Some(v)
    }

    /// Builds the replay's keyframes ahead on a thread of its own ([`Ahead`]), from `s` as it
    /// stands before its first tick.
    pub fn build_ahead(&mut self, s: &Session) {
        self.build_ahead_at(s, true);
    }

    /// [`Viewer::build_ahead`], the thread at the lowest priority when `lowest`; tests that
    /// wait for every keyframe run it at the normal one, which a loaded machine's other work
    /// doesn't starve.
    pub fn build_ahead_at(&mut self, s: &Session, lowest: bool) {
        let every = self.keyframes.every();
        // A keyframe past the estimated end too, should the replay read on further.
        self.ahead = Ahead::start(s, every, self.end() + every, lowest);
    }

    /// Takes the keyframes built ahead so far.
    pub fn take_ahead(&mut self) {
        let Some(a) = &mut self.ahead else { return };
        while let Ok(m) = a.made.try_recv() {
            match m {
                Made::Keyframe(k) => {
                    if self.keyframes.wants(k.tick) {
                        self.keyframes.insert(*k);
                    }
                }
                Made::Screens(from, ticks) => {
                    self.stadium = true;
                    for (t, b) in (from..).zip(ticks) {
                        self.screens.record(t, b);
                    }
                }
            }
        }
        if a.done.is_none() && a.finished() {
            a.done = Some(a.started.elapsed());
        }
    }

    /// The keyframes built ahead, when they are: the ticks the thread has run, and whether
    /// it's done.
    #[cfg(test)]
    pub fn ahead(&self) -> Option<(u64, bool)> {
        self.ahead.as_ref().map(|a| (a.reached(), a.finished()))
    }

    /// Where the replay is after `tick` ticks.
    pub fn position(&self, tick: u64) -> Position {
        Position {
            tick,
            frame: self.frame,
            offset: self.offset,
            end: self.end(),
            first: self.first,
            last: self.last,
        }
    }

    /// The ticks to the replay's end: the tick that reads past its last frame for a closed
    /// replay, or the tick reading the last playable finalized frame while a live mirror stream is
    /// still growing. A seek goes no further.
    pub fn end(&self) -> u64 {
        if self.clip_end.is_some_and(|e| e < self.first) {
            return 1;
        }
        let eof = i64::from(!self.live_growing);
        (i64::from(self.last) + eof + self.offset).max(1) as u64
    }

    /// Syncs the replay's latest finalized frame and live-growth flag when mirroring a live
    /// Slippi comm stream.
    fn sync_last(&mut self, s: &Session) {
        if let Some(p) = s.cli.as_ref()
            && let Some(r) = s.replay.as_ref()
        {
            let clip_end = p.comm.current.end_frame;
            self.clip_end = Some(clip_end);
            self.live_growing = r.raw_live
                && !r.game_ended
                && crate::comm::playable_latest(r).is_none_or(|lat| lat < clip_end);
            if let Some(last) = viewer_last(r, true, Some(clip_end)) {
                let cap = clip_end.max(self.first);
                self.last = self.last.max(last.max(self.first)).min(cap);
            }
        }
    }

    /// After a tick that left the session at `tick` ticks: a keyframe kept when one is due, the
    /// frame it read, and on Pokémon Stadium what it did with the screens, from `draws`, its full
    /// display pass's (none after the state-only pass).
    pub fn ticked(&mut self, s: &Session, tick: u64, draws: Option<&[Draw]>) {
        self.sync_last(s);
        self.take_ahead();
        self.stadium |= copies_frames(s.game());
        if let (true, Some(d)) = (self.stadium, draws) {
            self.screens.record(tick, screens::tick_of(s.game(), d));
        }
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
        let ahead = match &self.ahead {
            Some(a) => match a.done {
                Some(d) => format!(", built ahead in {:.1} s", d.as_secs_f64()),
                None => format!(", built ahead to tick {}", a.reached()),
            },
            None => String::new(),
        };
        format!(
            "the replay viewer kept {} keyframes, every {} ticks, about {} MB{ahead}",
            k.len(),
            k.every(),
            k.bytes(STATE_BYTES) >> 20
        )
    }

    /// Stops any active rewind and frees its cached span states (~up to 33 full `Run` clones).
    pub fn stop_rewind(&mut self) {
        self.rewinding = None;
        self.rewind = None;
        self.rewind_build = None;
        self.rewind_replay = None;
    }

    /// Whether a sliced rewind span build or cached-span replay is mid-flight, meaning
    /// `session.run` is at an intermediate replay tick that does not match the last committed
    /// still frame's draws.
    pub fn rewind_building(&self) -> bool {
        self.rewind_build.is_some() || self.rewind_replay.is_some()
    }

    /// Abandons an in-flight seek (e.g. when starting a rewind), marking presentation state dirty
    /// so any subsequent seek before the rewind runs cannot assume straight-run presentation state.
    pub fn abandon_seek(&mut self) {
        if self.seek.take().is_some() {
            self.rewound = true;
        }
    }

    /// The replay's match ended (Sarah, 2026-11-28: "stop without exiting"): it stays on its last
    /// frame, paused, the bar showing, so it can be rewound, sought or stepped back from there.
    /// Nothing reaches the game; a seek back takes it on again.
    pub fn finish(&mut self) {
        self.finished = true;
        self.paused = true;
        self.stop_rewind();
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
    /// the replay's end), its stretches to draw planned ([`Plan`]): from the latest keyframe
    /// before the first, restored, or from where the session is when that's no further and
    /// nothing before it is drawn again (a seek on a few ticks draws them all). The sound goes
    /// quiet while it runs. Rewinding stops.
    pub fn begin_seek(&mut self, s: &mut Session, now: u64, target: u64) {
        self.sync_last(s);
        let target = target.clamp(1, self.end().max(1));
        self.take_ahead();
        let in_flight_seek = self.seek.is_some();
        self.stop_rewind();
        self.finished = false;
        // After a rewind (its mix log off) or while retargeting an in-flight seek (whose renderer
        // may have jumped to a keyframe or run quiet ticks), the renderer and mixer are not in a
        // completed straight-run state: restore from a keyframe and rebuild any modeled copies.
        let rewound = std::mem::take(&mut self.rewound)
            || (s.sound.is_some() && s.game().audio.mix.is_none());
        let near = target > now && target - now <= WARM_FRAMES && !rewound && !in_flight_seek;
        self.plan = if near {
            // The frames up to now are the straight run's: drawing on keeps them so.
            Plan {
                stretches: Some(vec![(now + 1, target)]),
                modeled: false,
            }
        } else if self.stadium {
            Plan {
                stretches: (self.screens.known() >= target).then(|| self.screens.plan(target)),
                modeled: true,
            }
        } else {
            Plan {
                stretches: Some(vec![(
                    target.saturating_sub(WARM_FRAMES - 1).max(1),
                    target,
                )]),
                modeled: false,
            }
        };
        // The tick the seek's first drawn frame is, or (its ticks not known) the ticks known.
        let first = match &self.plan.stretches {
            Some(p) => p[0].0,
            None => self.screens.known() + 1,
        };
        let k = self.keyframes.at_or_before(first - 1);
        let from_now = target > now
            && !rewound
            && !in_flight_seek
            && now < first
            && k.is_none_or(|k| k.tick <= now);
        let at = if from_now {
            now
        } else {
            let k = k.expect("the start's keyframe");
            restore_keyframe(s, k);
            // What the frames before the seek left of the screens goes (perhaps copies from past
            // the target): the stretches draw what the straight run holds.
            if self.plan.modeled {
                self.forget = screens::ALL;
            }
            k.tick
        };
        if let Some(snd) = &mut s.sound {
            snd.set_quiet(true);
        }
        self.seek = Some(Seek {
            target,
            at,
            from: at,
            started: Instant::now(),
            replanned: false,
        });
    }

    /// The screens whose copies the renderer forgets before drawing a seek's next frame
    /// (melee-render's `Gpu::forget_images`), taken.
    pub fn take_forget(&mut self) -> Vec<melee_render::mem::Dynamic> {
        let m = std::mem::take(&mut self.forget);
        (0..3)
            .filter(|i| m & 1 << i != 0)
            .map(melee_render::mem::Dynamic::Screen)
            .collect()
    }

    /// Runs the seek's next tick; keyframes are kept on the way. Before its stretch to draw, the
    /// ticks run with the state-only pass, from the nearest keyframe before it when that's
    /// nearer (one built ahead since the seek started, say); a stretch's ticks run the full pass,
    /// their frames drawn unshown ([`Step::Warm`]), the target's shown. While the ticks it needs
    /// aren't known (Pokémon Stadium's screens past those known) it runs on with the full pass,
    /// learning them, then goes back to its first stretch. After [`Step::Done`] or [`Step::Ended`]
    /// the seek is over ([`Viewer::seek`] none).
    pub fn seek_step(&mut self, s: &mut Session) -> Step {
        let Some(mut seek) = self.seek.take() else {
            panic!("no seek under way");
        };
        if self.plan.stretches.is_none() {
            self.take_ahead();
            if self.screens.known() >= seek.target {
                let p = self.screens.plan(seek.target);
                // Back to the first stretch's keyframe, the screens as the straight run's.
                if p[0].0 <= seek.at {
                    let k = self
                        .keyframes
                        .at_or_before(p[0].0 - 1)
                        .expect("the start's keyframe");
                    restore_keyframe(s, k);
                    seek.at = k.tick;
                    self.forget = screens::ALL;
                }
                self.plan.stretches = Some(p);
            }
        }
        let draw = match &self.plan.stretches {
            None => {
                if !s.comm_wait_ready(Instant::now()) {
                    self.seek = Some(seek);
                    return Step::Waiting;
                }
                // Learning the screens' ticks: the full pass, nothing drawn.
                let f = self.seek_tick(s, &mut seek, true);
                if s.ended {
                    if Self::should_replan_at_end(s, &seek) {
                        // Hit match end before the learning pass installed a plan: treat the
                        // observed terminal tick as the target and replay the now-known warm
                        // stretches so the final picture has reconstructed Stadium screen copies.
                        self.replan_at_end(s, &mut seek);
                        s.recycle(f);
                        self.seek = Some(seek);
                        return Step::Quiet;
                    }
                    self.sought = Some(seek);
                    return Step::Ended(f);
                }
                return self.after_quiet(s, seek, f);
            }
            Some(p) => {
                let next = seek.at + 1;
                let &(lo, _) = p
                    .iter()
                    .find(|&&(_, hi)| hi >= next)
                    .expect("a stretch to the target");
                if next < lo {
                    // A keyframe nearer the stretch, restored.
                    if let Some(k) = self.keyframes.at_or_before(lo - 1)
                        && k.tick > seek.at + 1
                    {
                        restore_keyframe(s, k);
                        seek.at = k.tick;
                    }
                }
                let next = seek.at + 1;
                if next >= lo && self.plan.modeled {
                    self.forget |= self.screens.dead(next);
                }
                next >= lo
            }
        };
        if !s.comm_wait_ready(Instant::now()) {
            self.seek = Some(seek);
            return Step::Waiting;
        }
        let f = self.seek_tick(s, &mut seek, draw);
        if s.ended {
            if !draw && Self::should_replan_at_end(s, &seek) {
                // Reached match end on a state-only quiet tick before the planned warm-up stretch:
                // retarget to this terminal tick and run its warm stretch before ending.
                self.replan_at_end(s, &mut seek);
                s.recycle(f);
                self.seek = Some(seek);
                return Step::Quiet;
            }
            self.sought = Some(seek);
            return Step::Ended(f);
        }
        if !draw {
            return self.after_quiet(s, seek, f);
        }
        if seek.at >= seek.target {
            self.sought = Some(seek);
            return Step::Done(f);
        }
        self.seek = Some(seek);
        Step::Warm(f)
    }

    /// Whether an unrendered-pass EOF should replan and replay warm stretches: at most once per
    /// seek, and never when `comm.json` switched to a new replay or a live mirror timed out on a
    /// missing frame (which would otherwise walk backward through keyframes or wait another 30 s).
    fn should_replan_at_end(s: &mut Session, seek: &Seek) -> bool {
        !seek.replanned
            && !s
                .cli
                .as_mut()
                .is_some_and(|p| p.timed_out() || p.comm.is_new_replay())
    }

    /// Replans a seek that reached `s.ended` during an unrendered pass (either Stadium screen
    /// learning or a state-only quiet tick before the warm stretch) so the warm stretches ending
    /// at the observed terminal tick are rendered before completing the seek.
    fn replan_at_end(&mut self, s: &mut Session, seek: &mut Seek) {
        let terminal = seek.at.max(1);
        seek.target = terminal;
        seek.replanned = true;
        let p = if self.plan.modeled {
            self.screens.plan(terminal)
        } else {
            vec![(terminal.saturating_sub(WARM_FRAMES - 1).max(1), terminal)]
        };
        let k = self
            .keyframes
            .at_or_before(p[0].0 - 1)
            .expect("the start's keyframe");
        restore_keyframe(s, k);
        seek.at = k.tick;
        if self.plan.modeled {
            self.forget = screens::ALL;
        }
        self.plan.stretches = Some(p);
    }

    /// A seek's tick, with the full display pass or the state-only one.
    fn seek_tick(&mut self, s: &mut Session, seek: &mut Seek, full: bool) -> Frame {
        s.game_mut().objs.display.state_only = !full;
        let none = [PadStatus::default(); 4];
        let f = s.tick(none);
        s.game_mut().objs.display.state_only = false;
        seek.at += 1;
        self.ticked(s, seek.at, full.then_some(&f.draws[..]));
        f
    }

    /// After a seek's tick that drew nothing: on, or the match's end.
    fn after_quiet(&mut self, s: &mut Session, seek: Seek, f: Frame) -> Step {
        if s.ended {
            self.sought = Some(seek);
            return Step::Ended(f);
        }
        s.recycle(f);
        self.seek = Some(seek);
        Step::Quiet
    }

    /// One step back from `now` ticks while rewinding, slicing span rebuilds at `until` so
    /// crossing a keyframe boundary never blocks the window thread. Keeps the last shown frame
    /// until the target state is ready and recycles previous span buffers via `clone_from`.
    pub fn rewind_slice(&mut self, s: &mut Session, now: u64, until: Instant) -> RewindStep {
        let Some(target) = now.checked_sub(1).filter(|&t| t >= 1) else {
            return RewindStep::AtStart;
        };
        self.finished = false;
        self.rewound = true;
        if let Some(snd) = &mut s.sound {
            snd.set_quiet(true);
        }
        s.game_mut().audio.mix = None;
        let none = [PadStatus::default(); 4];
        let covered = self
            .rewind
            .as_ref()
            .is_some_and(|r| r.from < target && target <= r.from + r.step * r.states.len() as u64);
        if !covered {
            self.rewind_replay = None;
            let needs_start = self
                .rewind_build
                .as_ref()
                .is_none_or(|b| b.target != target);
            if needs_start {
                let Some(k) = self.keyframes.at_or_before(target - 1) else {
                    return RewindStep::AtStart;
                };
                restore(s, &k.run);
                let from = k.tick;
                let step = (target - from)
                    .div_ceil(MAX_REWIND_STATES as u64)
                    .max(REWIND_EVERY);
                let mut reuse = self
                    .rewind
                    .take()
                    .map(|r| r.states)
                    .or_else(|| self.rewind_build.take().map(|b| b.states))
                    .unwrap_or_default();
                let first_state = match reuse.pop() {
                    Some(mut buf) => {
                        buf.clone_from(&s.run);
                        buf
                    }
                    None => s.run.clone(),
                };
                self.rewind_build = Some(RewindBuild {
                    target,
                    from,
                    at: from,
                    step,
                    states: vec![first_state],
                    reuse,
                });
            }
            let b = self.rewind_build.as_mut().expect("rewind build active");
            s.game_mut().objs.display.state_only = true;
            while b.at + 1 < b.target {
                let f = s.tick(none);
                s.recycle(f);
                b.at += 1;
                if (b.at - b.from).is_multiple_of(b.step) {
                    let snap = match b.reuse.pop() {
                        Some(mut buf) => {
                            buf.clone_from(&s.run);
                            buf
                        }
                        None => s.run.clone(),
                    };
                    b.states.push(snap);
                }
                if b.at + 1 < b.target && Instant::now() >= until {
                    s.game_mut().objs.display.state_only = false;
                    return RewindStep::Busy;
                }
            }
            s.game_mut().objs.display.state_only = false;
            let b = self.rewind_build.take().expect("rewind build finished");
            let built_at = b.at;
            self.rewind = Some(Rewind {
                from: b.from,
                step: b.step,
                states: b.states,
            });
            // `s` is already positioned at `target - 1`, so step straight into `target` without
            // restoring a cached state and replaying the tail a second time.
            if built_at + 1 == target {
                let f = s.tick(none);
                self.read_frame(s, target);
                return RewindStep::Frame(f);
            }
        }
        let r = self.rewind.as_ref().expect("the rewind's states");
        let needs_replay_start = self
            .rewind_replay
            .as_ref()
            .is_none_or(|rr| rr.target != target);
        if needs_replay_start {
            let i = ((target - 1 - r.from) / r.step) as usize;
            let i = i.min(r.states.len() - 1);
            restore(s, &r.states[i]);
            let at = r.from + r.step * i as u64;
            self.rewind_replay = Some(RewindReplay { target, at });
        }
        let rr = self.rewind_replay.as_mut().expect("rewind replay active");
        s.game_mut().objs.display.state_only = true;
        while rr.at + 1 < rr.target {
            let f = s.tick(none);
            s.recycle(f);
            rr.at += 1;
            if rr.at + 1 < rr.target && Instant::now() >= until {
                s.game_mut().objs.display.state_only = false;
                return RewindStep::Busy;
            }
        }
        s.game_mut().objs.display.state_only = false;
        self.rewind_replay = None;
        let f = s.tick(none);
        self.read_frame(s, target);
        RewindStep::Frame(f)
    }

    /// One step back from `now` ticks while rewinding: the session at `now - 1`, run from the
    /// nearest state the rewind keeps (kept first, over the keyframe's stretch, if need be) with
    /// the mix log off and the sound quiet; the tick's frame to show, none at the first tick.
    #[cfg(test)]
    pub fn rewind_step(&mut self, s: &mut Session, now: u64) -> Option<Frame> {
        loop {
            match self.rewind_slice(s, now, Instant::now() + Duration::from_secs(60)) {
                RewindStep::Busy => continue,
                RewindStep::Frame(f) => return Some(f),
                RewindStep::AtStart => return None,
            }
        }
    }

    /// The bar's text for the replay at `tick` ticks.
    pub fn bar_text(&self, tick: u64) -> BarText {
        let p = self.position(tick);
        let meter = self
            .seek
            .filter(|s| s.started.elapsed() >= METER_AFTER)
            .map(|s| s.done());
        let status = if let Some(s) = self.seek {
            let time = time_text(&self.position(s.target).at_tick(s.target));
            match meter {
                Some(m) => crate::text::Text::ViewerSeekingPercent
                    .with(&[("time", &time), ("percent", &format!("{:.0}", m * 100.0))]),
                None => crate::text::Text::ViewerSeeking.with(&[("time", &time)]),
            }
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
        let markers = self
            .stats
            .as_ref()
            .map(|st| {
                st.stock_losses
                    .iter()
                    .map(|loss| StockMarker {
                        fraction: p.frame_fraction(loss.frame),
                        port: loss.victim_port,
                    })
                    .collect()
            })
            .unwrap_or_default();
        BarText {
            status,
            time: format!(
                "{} / {}",
                time_text(&p),
                clock(i64::from(p.last) + 1 - i64::from(p.first))
            ),
            progress: tick as f32 / p.end.max(1) as f32,
            meter,
            markers,
        }
    }
}

impl Position {
    /// The position `tick` would be at, its frame derived from the viewer's fixed tick/frame
    /// offset (so an in-flight seek whose `tick` is already the target does not skew it).
    pub fn at_tick(&self, tick: u64) -> Position {
        let frame =
            (tick as i64 - self.offset).clamp(i64::from(self.first) - 1, i64::from(self.last) + 1);
        Position {
            tick,
            frame: frame as i32,
            ..*self
        }
    }

    /// Converts a Slippi `frame` to the replay tick that shows it, clamped to `1..=self.end.max(1)`.
    pub fn tick_of_frame(&self, frame: i32) -> u64 {
        (i64::from(frame) + self.offset).clamp(1, self.end.max(1) as i64) as u64
    }

    /// Fractional position (`0.0..=1.0`) of a Slippi `frame` along the seek bar.
    pub fn frame_fraction(&self, frame: i32) -> f32 {
        let span = (i64::from(self.last) - i64::from(self.first) + 1).max(1) as f32;
        ((i64::from(frame) - i64::from(self.first)) as f32 / span).clamp(0.0, 1.0)
    }
}

/// Whether the stage copies frames into textures it shows later: Pokémon Stadium's big screen
/// (`game::gr::pokemon_stadium`'s three screens, each copied when it's asked to be and shown
/// until the next copy, a frozen picture perhaps for ten seconds). A seek there draws the frames
/// the screens' copies at its target need ([`Screens`]).
pub fn copies_frames(game: &melee_sim::game::state::Game) -> bool {
    (0..3).any(|i| game.gr.stadium_screen(i).is_some())
}

/// Restores the session from a keyframe: its match, and its mixer and mix log when it has sound.
fn restore_keyframe(s: &mut Session, k: &Keyframe) {
    restore(s, &k.run);
    if let (Some(snd), Some(m)) = (&mut s.sound, &k.mixer) {
        snd.restore(m);
        s.game_mut().audio.mix.clone_from(&k.log);
    }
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
    let first = i64::from(p.first);
    let end = i64::from(p.last) + 1;
    let frame = if first <= end {
        i64::from(p.frame).clamp(first, end)
    } else {
        i64::from(p.frame)
    };
    crate::text::Text::ViewerTime.with(&[("time", &clock(frame - first)), ("frame", &frame)])
}

/// `frames` as "M:SS".
fn clock(frames: i64) -> String {
    let s = frames.max(0) / TICKS_A_SECOND;
    format!("{}:{:02}", s / 60, s % 60)
}

/// The bar's status at the replay's end, and how it's left: from the Recordings tab, or from the
/// command line.
pub const END: crate::text::Text = crate::text::Text::ViewerEnd;
pub const LEAVE_PANEL: crate::text::Text = crate::text::Text::ViewerLeavePanel;
pub const LEAVE_PANEL_QUIT: crate::text::Text = crate::text::Text::ViewerLeavePanelQuit;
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
        if !at.is_finite() || at < 0.0 {
            return Err(bad());
        }
        let dur = Duration::try_from_secs_f64(at).map_err(|_| bad())?;
        let ticks = |n: &str| n.parse::<u64>().map_err(|_| bad());
        let signed_ticks = |n: &str| i64::try_from(ticks(n)?).map_err(|_| bad());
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
            w if w.starts_with("seek+") => Control::SeekBy(signed_ticks(&w[5..])?),
            w if w.starts_with("seek-") => {
                Control::SeekBy(signed_ticks(&w[5..])?.checked_neg().ok_or_else(bad)?)
            }
            w if w.starts_with("seek=") => Control::SeekTo(ticks(&w[5..])?),
            _ => return Err(bad()),
        };
        out.push((dur, c));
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
    /// Bitmask of controller ports (`0..4`) that initiated rewind via a fresh Left press.
    rewinding: u8,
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

/// One edge/repeat event observed by [`Pads::poll`], applied one-by-one via [`Pads::apply`] so
/// interleaved controls (such as a seek cancelling rewind or Settings opening mid-poll) keep
/// controller rewind port ownership exact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PadEvent {
    Control(Control),
    RewindPress(u8),
    RewindRelease(u8),
}

/// Bit in [`Pads::rewinding`] reserved for keyboard rewind (`Comma`) so keyboard and controller
/// rewind holds share one ownership mask and stop only when the last held input releases.
const KEY_REWIND_BIT: u8 = 1 << 4;

impl Pads {
    /// What's held now is held from before.
    pub fn reset(&mut self, pads: &[PadStatus; 4]) {
        for (i, p) in pads.iter().enumerate() {
            let b = buttons(p);
            self.held[i] = b;
            self.repeat[i] = None;
        }
        self.rewinding = 0;
    }

    /// Clears tracked active rewind inputs (controllers and keyboard) when rewind is cancelled
    /// externally (focus loss, seek, or settings panel open).
    pub fn clear_rewind(&mut self) {
        self.rewinding = 0;
    }

    /// Updates rewind ownership for keyboard `Comma` press/release so keyboard and controller
    /// rewind holds do not cancel each other while the other remains held.
    pub fn apply_key_rewind(&mut self, pressed: bool) -> Option<Control> {
        if pressed {
            self.rewinding |= KEY_REWIND_BIT;
            Some(Control::Rewind(true))
        } else if self.rewinding & KEY_REWIND_BIT != 0 {
            self.rewinding &= !KEY_REWIND_BIT;
            (self.rewinding == 0).then_some(Control::Rewind(false))
        } else {
            None
        }
    }

    /// Polls controller button edges and repeats at `now` without mutating rewind ownership yet;
    /// callers dispatch each returned [`PadEvent`] through [`Pads::apply`] in order.
    pub fn poll(&mut self, pads: &[PadStatus; 4], now: Instant) -> Vec<PadEvent> {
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
            ] {
                if pressed & bit != 0 {
                    out.push(PadEvent::Control(c));
                }
            }
            if pressed & BUTTON_LEFT != 0 {
                out.push(PadEvent::RewindPress(i as u8));
            }
            if released & BUTTON_LEFT != 0 {
                out.push(PadEvent::RewindRelease(i as u8));
            }
            for (bit, c) in [
                (BUTTON_RIGHT, Control::Step),
                (TRIGGER_L, Control::SeekBy(-SEEK_STEP)),
                (TRIGGER_R, Control::SeekBy(SEEK_STEP)),
            ] {
                if pressed & bit != 0 {
                    out.push(PadEvent::Control(c));
                    self.repeat[i] = Some((bit, now + PAD_FIRST_REPEAT));
                } else if b & bit != 0
                    && let Some((r, at)) = self.repeat[i]
                    && r == bit
                    && now >= at
                {
                    out.push(PadEvent::Control(c));
                    self.repeat[i] = Some((bit, now + PAD_REPEAT));
                }
            }
            if self.repeat[i].is_some_and(|(r, _)| b & r == 0) {
                self.repeat[i] = None;
            }
        }
        out
    }

    /// Applies one polled [`PadEvent`] to rewind port ownership and yields the viewer [`Control`]
    /// to dispatch, if any.
    pub fn apply(&mut self, event: PadEvent) -> Option<Control> {
        match event {
            PadEvent::Control(c) => Some(c),
            PadEvent::RewindPress(port) => {
                self.rewinding |= 1u8 << port;
                // Always emit `Rewind(true)` on a fresh Left press so another port can start
                // rewinding even if an earlier rewind was stopped externally (e.g. by a seek or
                // keyboard Comma release) while another port was still holding Left.
                Some(Control::Rewind(true))
            }
            PadEvent::RewindRelease(port) => {
                let port_bit = 1u8 << port;
                if self.rewinding & port_bit != 0 {
                    self.rewinding &= !port_bit;
                    if self.rewinding == 0 {
                        return Some(Control::Rewind(false));
                    }
                }
                None
            }
        }
    }

    /// The controls from the controllers as read at `now` (convenience wrapper when no external
    /// cancellation interleaves between events of the same poll).
    #[cfg(test)]
    pub fn read(&mut self, pads: &[PadStatus; 4], now: Instant) -> Vec<Control> {
        self.poll(pads, now)
            .into_iter()
            .filter_map(|ev| self.apply(ev))
            .collect()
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

/// One stock-loss marker positioned along the seek bar.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StockMarker {
    /// Fractional horizontal position (`0.0..=1.0`).
    pub fraction: f32,
    /// Victim port (`0..4`) for color coding.
    pub port: u8,
}

/// Classic Melee port accent colors (P1 red, P2 blue, P3 yellow, P4 green).
pub fn port_color(port: u8) -> egui::Color32 {
    match port {
        0 => egui::Color32::from_rgb(239, 83, 80),
        1 => egui::Color32::from_rgb(66, 165, 245),
        2 => egui::Color32::from_rgb(255, 202, 40),
        _ => egui::Color32::from_rgb(102, 187, 106),
    }
}

/// What the bar shows.
pub struct BarText {
    pub status: String,
    /// "M:SS (frame N) / M:SS".
    pub time: String,
    /// How far through the replay, 0 to 1.
    pub progress: f32,
    /// How far a seek has got, 0 to 1, once it's taken [`METER_AFTER`].
    pub meter: Option<f32>,
    /// Stock-loss markers to paint along the seek bar.
    pub markers: Vec<StockMarker>,
}

/// A seek still running after this shows a meter of how far it's got.
pub const METER_AFTER: Duration = Duration::from_secs(1);

/// The bar over a frame `w` by `h`: what plays, a line of how far, the time and the frame, and
/// the keys' and the controller's help. Returns the bar's bounds in physical window pixels.
pub fn bar(
    painter: &mut crate::ui::Painter,
    gpu: &crate::present::Gpu,
    text: &BarText,
    view: &wgpu::TextureView,
    w: u32,
    h: u32,
    scale: f32,
) -> (crate::cursor::Rect, wgpu::SubmissionIndex) {
    let (input, _) = crate::present::overlay_input(&painter.ctx, w, h, scale);
    let size = input.screen_rect.expect("overlay screen rect").size();
    let mut area_rect = egui::Rect::NOTHING;
    let out = painter.ctx.run_ui(input, |ui| {
        let resp = egui::Area::new(egui::Id::new("replay-bar"))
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
                        let (outer, _) =
                            ui.allocate_exact_size(egui::vec2(width, 10.0), egui::Sense::hover());
                        let rect = egui::Rect::from_min_max(
                            egui::pos2(outer.left(), outer.top() + 2.0),
                            egui::pos2(outer.right(), outer.bottom() - 2.0),
                        );
                        let p = ui.painter();
                        p.rect_filled(rect, 3.0, egui::Color32::from_gray(70));
                        let mut done = rect;
                        done.set_width(rect.width() * text.progress.clamp(0.0, 1.0));
                        p.rect_filled(done, 3.0, egui::Color32::from_rgb(90, 160, 255));
                        for m in &text.markers {
                            let x = rect.left() + rect.width() * m.fraction.clamp(0.0, 1.0);
                            p.rect_filled(
                                egui::Rect::from_min_max(
                                    egui::pos2(x - 1.25, outer.top()),
                                    egui::pos2(x + 1.25, outer.bottom()),
                                ),
                                1.0,
                                port_color(m.port),
                            );
                        }
                        if let Some(m) = text.meter {
                            // A long seek's meter, under the line of how far through.
                            let (rect, _) = ui
                                .allocate_exact_size(egui::vec2(width, 6.0), egui::Sense::hover());
                            let p = ui.painter();
                            p.rect_filled(rect, 3.0, egui::Color32::from_gray(70));
                            let mut done = rect;
                            done.set_width(rect.width() * m.clamp(0.0, 1.0));
                            p.rect_filled(done, 3.0, egui::Color32::from_rgb(255, 200, 80));
                        }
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
        area_rect = resp.response.rect;
    });
    let ppp = out.pixels_per_point;
    let sub = painter.paint(gpu, out, view, w, h);
    (
        crate::cursor::Rect {
            min_x: area_rect.min.x * ppp,
            min_y: area_rect.min.y * ppp,
            max_x: area_rect.max.x * ppp,
            max_y: area_rect.max.y * ppp,
        },
        sub,
    )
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
            offset: 124,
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

        // Multi-port rewind tracking: a port that already held Left on reset releasing Left must
        // not emit Rewind(false) or cancel another port's active rewind, and releasing one of two
        // actively rewinding ports keeps rewinding until the last port releases.
        let pads_of = |p0: u16, p1: u16| -> [PadStatus; 4] {
            let mut ps = [PadStatus {
                err: ERR_NO_CONTROLLER,
                ..PadStatus::default()
            }; 4];
            ps[0] = PadStatus {
                button: p0,
                ..PadStatus::default()
            };
            ps[1] = PadStatus {
                button: p1,
                ..PadStatus::default()
            };
            ps
        };
        let mut mp = Pads::default();
        mp.reset(&pads_of(BUTTON_LEFT, 0));
        // Port 0 already held Left at reset; port 1 starts rewinding.
        assert_eq!(
            mp.read(&pads_of(BUTTON_LEFT, BUTTON_LEFT), ms(1900)),
            vec![Control::Rewind(true)]
        );
        // Port 0 releases its pre-held Left: port 1's rewind must NOT stop.
        assert_eq!(mp.read(&pads_of(0, BUTTON_LEFT), ms(1910)), vec![]);
        // Port 0 freshly presses Left while port 1 still holds Left: emits `Rewind(true)` so a
        // fresh press always restarts rewind even if a seek stopped port 1's rewind earlier.
        assert_eq!(
            mp.read(&pads_of(BUTTON_LEFT, BUTTON_LEFT), ms(1920)),
            vec![Control::Rewind(true)]
        );
        // Port 1 releases Left while port 0 still holds Left: still rewinding.
        assert_eq!(mp.read(&pads_of(BUTTON_LEFT, 0), ms(1930)), vec![]);
        // Port 0 (the last active rewind source) releases Left: now Rewind(false) fires.
        assert_eq!(
            mp.read(&pads_of(0, 0), ms(1940)),
            vec![Control::Rewind(false)]
        );
        // Clearing rewind on seek keeps held-button history intact while allowing another port's
        // fresh Left press to restart rewind cleanly.
        assert_eq!(
            mp.read(&pads_of(BUTTON_LEFT, 0), ms(1950)),
            vec![Control::Rewind(true)]
        );
        mp.clear_rewind();
        assert_eq!(
            mp.read(&pads_of(BUTTON_LEFT, BUTTON_LEFT), ms(1960)),
            vec![Control::Rewind(true)]
        );
        assert_eq!(mp.read(&pads_of(0, BUTTON_LEFT), ms(1970)), vec![]);
        assert_eq!(
            mp.read(&pads_of(0, 0), ms(1980)),
            vec![Control::Rewind(false)]
        );
    }

    #[test]
    fn a_seeks_meter_counts_its_ticks_and_the_interval_its_keyframes() {
        let seek = Seek {
            target: 1100,
            at: 350,
            from: 100,
            started: Instant::now(),
            replanned: false,
        };
        assert_eq!(seek.done(), 0.25);
        assert_eq!(Seek { at: 1100, ..seek }.done(), 1.0);
        // At most `MAX_KEYFRAMES` kept from the first tick to the end, every `KEYFRAME_TICKS` or
        // twice that.
        assert_eq!(interval(31 * KEYFRAME_TICKS), KEYFRAME_TICKS);
        assert_eq!(interval(32 * KEYFRAME_TICKS), KEYFRAME_TICKS * 2);
        assert_eq!(interval(40_000), KEYFRAME_TICKS * 4);
    }

    #[test]
    fn keyframes_bound_count_and_memory_across_replay_lengths() {
        for end in [
            1,
            7_200,
            12_068,
            15_576,
            (MAX_KEYFRAMES as u64 - 1) * KEYFRAME_TICKS,
            MAX_KEYFRAMES as u64 * KEYFRAME_TICKS,
            28_800,
            54_000,
            216_000,
        ] {
            let every = interval(end);
            assert!(every >= KEYFRAME_TICKS && every.is_multiple_of(KEYFRAME_TICKS));
            let count = end / every + 1;
            assert!(
                count <= MAX_KEYFRAMES as u64,
                "end {end}: interval {every} yields {count} > {MAX_KEYFRAMES} keyframes"
            );
        }

        // Every benchmark replay stays at the base 10 s interval with <= 26 keyframes (4x fewer
        // than the old 150-tick / 128-cap layout).
        for name in [
            "fox-fox-fd.slp",
            "fox-marth-bf.slp",
            "fox-marth-fd.slp",
            "fox-marth-ps.slp",
            "ganon-captain-fd.slp",
            "ics-peach-ps.slp",
        ] {
            let s = dummy_session(bench_replay(name), None);
            let v = Viewer::new(&s).expect("viewer");
            let end = v.end();
            let every = v.keyframes.every();
            let count = end / every + 1;
            assert_eq!(every, KEYFRAME_TICKS, "{name}: end {end}");
            assert!(
                count <= 26 && count <= MAX_KEYFRAMES as u64,
                "{name}: end {end}, count {count}"
            );
        }
    }

    #[test]
    fn keyframes_thinning_preserves_tick_zero_and_strictly_bounds_len() {
        let mut k = Keyframes::new(KEYFRAME_TICKS, MAX_KEYFRAMES);
        let frame = |tick| Keyframe {
            tick,
            run: dummy(),
            mixer: None,
            log: None,
        };
        let mut tick = 0;
        while tick <= 54_000 {
            if k.wants(tick) {
                k.insert(frame(tick));
            }
            assert!(
                k.len() <= MAX_KEYFRAMES,
                "tick {tick}: len {} > {MAX_KEYFRAMES}",
                k.len()
            );
            assert_eq!(k.at_or_before(0).map(|f| f.tick), Some(0));
            let nearest = k.at_or_before(tick).expect("tick 0").tick;
            assert!(
                tick - nearest < k.every(),
                "tick {tick}: nearest {nearest} further than every {}",
                k.every()
            );
            let kept: Vec<u64> = k.ticks().collect();
            assert!(kept.windows(2).all(|w| w[0] < w[1]));
            assert!(kept.iter().all(|&t| t.is_multiple_of(k.every())));
            assert!(k.bytes(STATE_BYTES) <= MAX_KEYFRAMES * STATE_BYTES);
            tick += KEYFRAME_TICKS;
        }
        assert_eq!(k.every(), KEYFRAME_TICKS * 4);
    }

    #[test]
    fn keyframes_keep_omits_mix_log_when_unmixed() {
        let mut s = dummy_session(bench_replay("fox-fox-fd.slp"), None);
        s.game_mut().audio.mix = Some(melee_sim::audio::mix::MixLog::default());
        let mut k = Keyframes::new(KEYFRAME_TICKS, MAX_KEYFRAMES);
        k.keep(0, &s);
        let kf = k.at_or_before(0).expect("kept keyframe");
        assert!(kf.mixer.is_none());
        assert!(kf.log.is_none());
        assert_eq!(k.bytes(STATE_BYTES), STATE_BYTES);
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

    /// A lightweight session around a parsed replay, for viewer state-machine unit tests that do
    /// not execute simulation ticks.
    fn dummy_session(
        replay: melee_slippi::Replay,
        cli: Option<Box<crate::comm::Player>>,
    ) -> Session {
        Session {
            run: dummy(),
            dol: std::sync::Arc::from([]),
            replay: Some(std::sync::Arc::new(replay)),
            ended: false,
            sound: None,
            length: None,
            console: None,
            fp: melee_sim::gekko_fp::FpMode::Hardware,
            cli,
            cli_read: None,
            modified_disc: false,
        }
    }

    fn bench_replay(name: &str) -> melee_slippi::Replay {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../data/bench")
            .join(name);
        melee_slippi::Replay::parse(&std::fs::read(&path).expect("bench replay"))
            .expect("parsed replay")
    }

    /// Starting a seek while rewinding stops rewind immediately.
    #[test]
    fn begin_seek_clears_rewinding() {
        let mut s = dummy_session(bench_replay("fox-fox-fd.slp"), None);
        let mut v = Viewer::new(&s).expect("viewer");
        v.rewinding = Some(Instant::now());
        v.begin_seek(&mut s, 50, 20);
        assert!(v.rewinding.is_none(), "begin_seek must clear rewinding");
        assert!(v.rewind.is_none());
        assert!(v.rewind_build.is_none());
        assert_eq!(v.seek.map(|seek| seek.target), Some(20));
    }

    /// Retargeting an in-flight seek within `WARM_FRAMES` must not take the `near` shortcut
    /// (which assumes the renderer already holds the straight run's completed presentation state).
    #[test]
    fn retargeting_in_flight_seek_does_not_assume_straight_run_near_shortcut() {
        let mut s = dummy_session(bench_replay("fox-fox-fd.slp"), None);
        let mut v = Viewer::new(&s).expect("viewer");
        v.stadium = true;
        v.begin_seek(&mut s, 0, 200);
        // Simulate an in-flight seek whose current simulation tick is 5 ticks behind the new target.
        v.seek.as_mut().unwrap().at = 100;
        v.begin_seek(&mut s, 100, 105);
        assert!(
            v.plan.modeled,
            "retargeting an in-flight Stadium seek must rebuild a modeled plan instead of taking the near shortcut"
        );
        assert_eq!(
            v.seek.map(|seek| seek.at),
            Some(0),
            "retargeting an in-flight seek must restore from a known keyframe rather than continuing from partial seek state"
        );
    }

    /// In live mirror mode (`s.cli.is_some()`), `Viewer::end()` grows as `s.replay` receives new
    /// frames, both during `ticked` and before `begin_seek` clamps its target.
    #[test]
    fn live_mirror_syncs_last_frame_as_replay_grows() {
        let full = bench_replay("fox-fox-fd.slp");
        let mut partial = full.clone();
        partial.frames.retain(|&f, _| f <= 0);
        assert!(full.frames.len() > partial.frames.len());
        let cli = Box::new(crate::comm::Player::new(
            "comm.json",
            false,
            Box::new(std::io::sink()),
        ));
        let mut s = dummy_session(partial.clone(), Some(cli));
        let mut v = Viewer::new(&s).expect("viewer");
        let initial_end = v.end();

        // Append frames up to frame 200 and confirm `ticked` extends `end()`.
        let mut mid = full.clone();
        mid.frames.retain(|&f, _| f <= 200);
        let mid_last = *mid.frames.keys().next_back().unwrap();
        s.replay = Some(std::sync::Arc::new(mid));
        v.ticked(&s, 1, None);
        assert_eq!(v.last, mid_last);
        assert_eq!(v.end(), initial_end + mid_last as u64);

        // Append all remaining frames and confirm `begin_seek` syncs before clamping `target`.
        let full_last = *full.frames.keys().next_back().unwrap();
        s.replay = Some(std::sync::Arc::new(full));
        let target = initial_end + full_last as u64;
        v.begin_seek(&mut s, 1, target);
        assert_eq!(v.last, full_last);
        assert_eq!(v.end(), target);
        assert_eq!(v.seek.map(|seek| seek.target), Some(target));

        // On a live `raw_live` comm replay with bookend finalization, `Ahead::start` stays off so
        // seeks never capture rolled-back inputs, and `Viewer::new` clamps `last` to finalized.
        let mut live = bench_replay("fox-fox-fd.slp");
        live.frames.retain(|&f, _| f <= 20);
        live.game_ended = false;
        live.raw_live = true;
        live.version = [3, 14, 0, 0];
        live.has_bookend_finalization = true;
        live.latest_index = 20;
        live.latest_finalized_frame = Some(12);
        let cli2 = Box::new(crate::comm::Player::new(
            "comm.json",
            false,
            Box::new(std::io::sink()),
        ));
        let mut s_live = dummy_session(live.clone(), Some(cli2));
        let mut v_live = Viewer::new(&s_live).expect("live viewer");
        assert_eq!(v_live.last, 12);
        assert!(Ahead::start(&s_live, KEYFRAME_TICKS, 100, false).is_none());
        // While live mirror is still growing, `end()` clamps to frame 12 (the last finalized
        // playable frame) rather than frame 13 so startup seeks never block waiting on frame 13.
        let expected_playable_end = (12 + v_live.offset) as u64;
        assert_eq!(v_live.end(), expected_playable_end);
        v_live.begin_seek(&mut s_live, 0, expected_playable_end + 100);
        assert_eq!(
            v_live.seek.map(|seek| seek.target),
            Some(expected_playable_end)
        );
        // Once the live replay closes (`game_ended`), `end()` restores the extra EOF tick.
        live.game_ended = true;
        s_live.replay = Some(std::sync::Arc::new(live));
        v_live.ticked(&s_live, 1, None);
        assert_eq!(v_live.end(), (20 + 1 + v_live.offset) as u64);
    }

    /// A Pokémon Stadium replay starts with `stadium == true` at tick 0 so an immediate seek
    /// before any tick runs uses the modeled screen plan.
    #[test]
    fn pokemon_stadium_viewer_models_tick_zero_seek() {
        crate::on_game_stack(|| {
            let Ok(disc_path) = std::env::var("SSBM_DISC") else {
                melee_local_data::skip!("skipped: no disc");
                return;
            };
            let disc =
                melee_data::disc::Disc::open(std::path::Path::new(&disc_path)).expect("open disc");
            let replay = bench_replay("fox-marth-ps.slp");
            let settings =
                melee_sim::game::vs_match::Settings::from_replay(&melee_slippi::start(&replay))
                    .expect("settings");
            let mut s =
                Session::begin(&disc, &settings, Some(replay), false).expect("stadium session");
            let mut v = Viewer::new(&s).expect("viewer");
            assert!(
                v.stadium,
                "Viewer::new must detect Pokémon Stadium at tick 0"
            );
            v.begin_seek(&mut s, 0, 100);
            assert!(
                v.plan.modeled,
                "tick-0 seek on Pokémon Stadium must use modeled screen plan"
            );

            // Truncate replay so EOF lands before target while `screens.known() == 0`; the
            // learning pass must replan at the observed terminal tick and render warm frames
            // instead of returning `Step::Ended` directly from the unrendered learning pass.
            let mut short = bench_replay("fox-marth-ps.slp");
            let first = *short.frames.keys().next().unwrap();
            short.frames.retain(|&f, _| f <= first + 15);
            let mut s2 =
                Session::begin(&disc, &settings, Some(short), false).expect("short stadium");
            let mut v2 = Viewer::new(&s2).expect("short stadium viewer");
            v2.begin_seek(&mut s2, 0, v2.end() + 50);
            let mut warm = 0usize;
            let ended_draws = loop {
                match v2.seek_step(&mut s2) {
                    Step::Quiet => {}
                    Step::Warm(f) => {
                        warm += 1;
                        s2.recycle(f);
                    }
                    Step::Ended(f) => {
                        let draws = f.draws.len();
                        s2.recycle(f);
                        break draws;
                    }
                    Step::Done(f) => {
                        s2.recycle(f);
                        panic!("expected short replay seek to end at EOF");
                    }
                    Step::Waiting => panic!("closed replay should never wait"),
                }
            };
            assert!(
                warm > 0,
                "Stadium seek hitting EOF during learning pass must render warm stretches before ending"
            );
            assert!(
                ended_draws > 0,
                "final Step::Ended frame must carry full display draws"
            );
        });
    }

    #[test]
    fn extreme_frame_numbers_and_malformed_scripts_do_not_panic() {
        let p = Position {
            tick: 0,
            offset: 124,
            end: 1,
            frame: i32::MAX,
            first: -123,
            last: i32::MAX,
        };
        let t = time_text(&p);
        assert!(t.contains(&i32::MAX.to_string()), "{t}");
        let span = clock(i64::from(p.last) + 1 - i64::from(p.first));
        assert!(!span.is_empty());

        for bad in [
            "inf:pause",
            "nan:pause",
            "-1:pause",
            "1e30:pause",
            "0:seek+9223372036854775808",
            "0:seek-9223372036854775808",
        ] {
            assert!(parse_script(bad).is_err(), "{bad} should fail cleanly");
        }
        assert!(parse_script("1.5:pause,2:seek+60,3:seek-60").is_ok());
    }

    #[test]
    fn pads_poll_and_apply_keep_rewind_ownership_across_same_poll_seek_and_handoff() {
        let t0 = Instant::now();
        let pad = |button| PadStatus {
            button,
            ..PadStatus::default()
        };
        let none = PadStatus::default();

        // Case 1: Port 0 presses Trigger L (seek -> clears rewind) and Port 1 presses Left in the
        // same poll. Port 1's rewind press is applied AFTER the seek clears rewind, so releasing
        // Port 1 on the next poll cleanly emits `Rewind(false)`.
        let mut pads = Pads::default();
        let events = pads.poll(&[pad(TRIGGER_L), pad(BUTTON_LEFT), none, none], t0);
        let mut dispatched = Vec::new();
        for ev in events {
            if let Some(c) = pads.apply(ev) {
                if matches!(c, Control::SeekBy(_)) {
                    pads.clear_rewind();
                }
                dispatched.push(c);
            }
        }
        assert_eq!(
            dispatched,
            vec![Control::SeekBy(-SEEK_STEP), Control::Rewind(true)]
        );
        assert_eq!(
            pads.read(&[pad(TRIGGER_L), none, none, none], t0 + PAD_REPEAT / 2),
            vec![Control::Rewind(false)]
        );

        // Case 2: Port 1 is already rewinding; in the same poll Port 0 presses Left and Port 1
        // releases Left. Applying Port 0's press before Port 1's release keeps rewind active.
        let mut pads = Pads::default();
        assert_eq!(
            pads.read(&[none, pad(BUTTON_LEFT), none, none], t0),
            vec![Control::Rewind(true)]
        );
        assert_eq!(
            pads.read(&[pad(BUTTON_LEFT), none, none, none], t0 + PAD_REPEAT / 2),
            vec![Control::Rewind(true)]
        );
        assert_eq!(
            pads.read(&[none, none, none, none], t0 + PAD_REPEAT),
            vec![Control::Rewind(false)]
        );

        // Case 3: Keyboard Comma and controller Left share rewind ownership so releasing one while
        // the other stays held never stops rewind prematurely (both directions).
        let mut pads = Pads::default();
        assert_eq!(
            pads.read(&[pad(BUTTON_LEFT), none, none, none], t0),
            vec![Control::Rewind(true)]
        );
        assert_eq!(pads.apply_key_rewind(true), Some(Control::Rewind(true)));
        assert_eq!(pads.apply_key_rewind(false), None);
        assert_eq!(
            pads.read(&[none, none, none, none], t0 + PAD_REPEAT),
            vec![Control::Rewind(false)]
        );
        assert_eq!(pads.apply_key_rewind(true), Some(Control::Rewind(true)));
        assert_eq!(
            pads.read(&[pad(BUTTON_LEFT), none, none, none], t0 + PAD_REPEAT * 2),
            vec![Control::Rewind(true)]
        );
        assert_eq!(
            pads.read(&[none, none, none, none], t0 + PAD_REPEAT * 3),
            Vec::<Control>::new()
        );
        assert_eq!(pads.apply_key_rewind(false), Some(Control::Rewind(false)));
    }

    #[test]
    fn clip_end_frame_caps_viewer_last_and_clipped_device() {
        use melee_sim::game::playback::Source;
        let mut r = melee_slippi::Replay {
            game_ended: true,
            latest_index: 500,
            ..Default::default()
        };
        for f in -123..=500 {
            r.frames.insert(
                f,
                melee_slippi::replay::Frame {
                    complete: true,
                    ..Default::default()
                },
            );
        }
        assert_eq!(viewer_last(&r, true, Some(200)), Some(200));
        assert_eq!(viewer_last(&r, true, Some(i32::MAX)), Some(500));
        assert_eq!(viewer_last(&r, false, None), Some(500));

        let mut dev = ClippedDevice {
            replay: &r,
            end_frame: 200,
        };
        assert_ne!(
            dev.frame(200),
            melee_sim::game::playback::Frame::terminate()
        );
        assert_eq!(
            dev.frame(201),
            melee_sim::game::playback::Frame::terminate()
        );
    }

    #[test]
    fn position_maps_frames_to_ticks_and_seek_bar_fractions() {
        let p = Position {
            tick: 1,
            frame: -123,
            offset: 124,
            end: 625,
            first: -123,
            last: 500,
        };
        assert_eq!(p.tick_of_frame(-123), 1);
        assert_eq!(p.tick_of_frame(0), 124);
        assert_eq!(p.tick_of_frame(500), 624);
        assert_eq!(p.tick_of_frame(-500), 1);
        assert_eq!(p.tick_of_frame(9999), 625);

        // During an active seek, `tick` holds the target while `frame` is still the last
        // simulated frame (`tick != frame + offset`); `tick_of_frame` and `at_tick` must still
        // use the viewer's fixed `offset`.
        let mid_seek = Position {
            tick: 500,
            frame: -100,
            ..p
        };
        assert_eq!(mid_seek.tick_of_frame(0), 124);
        assert_eq!(mid_seek.tick_of_frame(200), 324);
        assert_eq!(mid_seek.at_tick(500).frame, 376);

        assert!((p.frame_fraction(-123) - 0.0).abs() < 1e-6);
        let mid = p.frame_fraction(188);
        assert!(mid > 0.49 && mid < 0.51, "mid={mid}");
        assert!((p.frame_fraction(501) - 1.0).abs() < 1e-6);
    }
}
