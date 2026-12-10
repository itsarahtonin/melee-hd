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
/// How long the bar shows after a control or pointer move while playing.
pub const BAR_SHOWS: Duration = Duration::from_secs(3);
/// How long a dragged seek-bar pointer pauses on one tick before firing a mid-drag seek.
pub const SCRUB_SETTLE: Duration = Duration::from_millis(200);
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

    /// Cycles through playback speeds: `Half -> Normal -> Double -> Fast -> Half`.
    pub fn cycle(self) -> Speed {
        match self {
            Speed::Half => Speed::Normal,
            Speed::Normal => Speed::Double,
            Speed::Double => Speed::Fast,
            Speed::Fast => Speed::Half,
        }
    }

    /// Compact speed label for the video-player overlay bar (`0.5x`, `1x`, `2x`, `Fast`).
    pub fn short_label(self) -> &'static str {
        match self {
            Speed::Half => "0.5x",
            Speed::Normal => "1x",
            Speed::Double => "2x",
            Speed::Fast => crate::text::Text::ViewerBarSpeedFast.get(),
        }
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
    /// Opens the settings panel on its last tab (a controller's Start).
    Settings,
    /// Opens the settings panel directly to the Recordings / Match Stats tab (the bar's Stats
    /// button).
    Stats,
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
    /// Whether the Esc settings panel is attached (shows the Stats button on the overlay bar).
    pub has_panel: bool,
    /// Whether the mouse pointer is currently over the visible overlay bar (pins it open).
    pub bar_hovered: bool,
    /// Hybrid seek-bar click/drag/settle scrub state.
    pub scrub: ScrubState,
    /// Tier 1 match summary and stock-loss timeline computed once from the replay.
    pub stats: Option<std::sync::Arc<melee_slippi::stats::MatchStats>>,
    /// Decoded online display names by controller port (`0..4`), cached once from the replay.
    pub player_names: [Option<String>; 4],
    /// Latest rendered frame's HUD camera + active player display names in HUD world space, kept
    /// alongside the presented frame so paused/seeking still frames project exact name plates.
    pub hud_names: Option<HudNameSnapshot>,
    /// Opacity transition for in-game player name plates (fades out while the seek bar is visible).
    pub name_fade: NamePlateFade,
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
        let player_names = std::array::from_fn(|p| r.player_display_name(p));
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
            has_panel: false,
            bar_hovered: false,
            scrub: ScrubState::default(),
            finished: false,
            leave: LEAVE_QUITS,
            stats,
            player_names,
            hud_names: None,
            name_fade: NamePlateFade::new(),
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
            for (p, slot) in self.player_names.iter_mut().enumerate() {
                if slot.is_none() {
                    *slot = r.player_display_name(p);
                }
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
        self.scrub.cancel();
    }

    /// Whether the bar shows at `now`.
    pub fn bar_shows(&self, now: Instant) -> bool {
        self.paused
            || self.seek.is_some()
            || self.rewinding.is_some()
            || self.speed != Speed::Normal
            || self.bar_hovered
            || self.scrub.is_dragging()
            || self.shown_until.is_some_and(|u| now < u)
    }

    /// The bar shows a while (a control or pointer movement occurred).
    pub fn show_bar(&mut self) {
        self.show_bar_at(Instant::now());
    }

    /// The bar shows for [`BAR_SHOWS`] from `now`.
    pub fn show_bar_at(&mut self, now: Instant) {
        self.shown_until = Some(now + BAR_SHOWS);
    }

    /// Updates whether the pointer hovers over the overlay bar; moving off starts the fade timer.
    pub fn set_bar_hovered(&mut self, hovered: bool, now: Instant) {
        let was = self.bar_hovered;
        self.bar_hovered = hovered;
        if was && !hovered {
            self.show_bar_at(now);
        }
    }

    /// Cancels any active seek-bar drag without firing a seek.
    pub fn cancel_scrub(&mut self) {
        self.scrub.cancel();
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
        let base_pos = self.position(tick);
        let display_tick = self.scrub.preview_tick().unwrap_or(tick);
        let p = if self.scrub.preview_tick().is_some() {
            base_pos.at_tick(display_tick)
        } else {
            base_pos
        };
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
        let markers = if self.clip_end.is_some_and(|e| e < base_pos.first) {
            Vec::new()
        } else {
            self.stats
                .as_ref()
                .map(|st| {
                    st.stock_losses
                        .iter()
                        .filter(|loss| (base_pos.first..=base_pos.last).contains(&loss.frame))
                        .map(|loss| {
                            let elapsed_frames =
                                (i64::from(loss.frame) - i64::from(base_pos.first)).max(0);
                            StockMarker {
                                fraction: base_pos.frame_fraction(loss.frame),
                                port: loss.victim_port,
                                frame: loss.frame,
                                percent: loss.percent,
                                kill_move_name: loss
                                    .kill_move_id
                                    .and_then(melee_slippi::stats::move_name),
                                self_destruct: loss.self_destruct,
                                elapsed_secs: (elapsed_frames / TICKS_A_SECOND)
                                    .min(i64::from(u32::MAX))
                                    as u32,
                            }
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        BarText {
            status,
            time: format!(
                "{} / {}",
                time_text(&p),
                clock(i64::from(base_pos.last) + 1 - i64::from(base_pos.first))
            ),
            progress: fraction_of_tick(display_tick, base_pos.end),
            meter,
            markers,
            position: base_pos,
            paused: self.paused,
            speed: self.speed,
            has_panel: self.has_panel,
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

/// Horizontal hit radius in logical egui points for snapping a seek-bar hover tooltip to a
/// stock-loss marker.
const MARKER_HOVER_RADIUS: f32 = 8.0;

/// Hybrid seek-bar click / drag / 200 ms settle state machine.
///
/// - Pressing anywhere on the track immediately commits that tick (`Control::SeekTo`).
/// - Dragging updates the live preview tick at full refresh rate without firing per-pixel seeks.
/// - Pausing on one tick for [`SCRUB_SETTLE`] (200 ms) during a drag commits one seek for that
///   tick; releasing commits the final tick if it has not already been committed.
/// - Focus loss, opening the panel, replay end/switch, or `CursorLeft` cancels cleanly.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScrubState {
    active: Option<ActiveScrub>,
    /// Set when [`ScrubState::cancel`] interrupts an active scrub so re-entering the window
    /// without a fresh primary button press can never restart a scrub.
    cancelled_until_release: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ActiveScrub {
    target: u64,
    changed_at: Instant,
    committed: Option<u64>,
}

impl ScrubState {
    /// Whether the user is actively dragging the seek track.
    pub fn is_dragging(&self) -> bool {
        self.active.is_some()
    }

    /// Current live preview tick while dragging (visually overrides the bar's progress and time).
    pub fn preview_tick(&self) -> Option<u64> {
        self.active.map(|a| a.target)
    }

    /// Starts a click or drag on the seek track at `tick`, immediately returning `Some(tick)` so
    /// single clicks seek without delay.
    pub fn on_press(&mut self, tick: u64, now: Instant) -> Option<u64> {
        self.cancelled_until_release = false;
        self.active = Some(ActiveScrub {
            target: tick,
            changed_at: now,
            committed: Some(tick),
        });
        Some(tick)
    }

    /// Updates the dragged target tick without firing an immediate seek.
    pub fn on_drag(&mut self, tick: u64, now: Instant) {
        if let Some(a) = &mut self.active
            && tick != a.target
        {
            a.target = tick;
            a.changed_at = now;
        }
    }

    /// Next instant when an uncommitted dragged target will settle and fire a seek.
    pub fn settle_deadline(&self) -> Option<Instant> {
        let a = self.active?;
        (a.committed != Some(a.target)).then_some(a.changed_at + SCRUB_SETTLE)
    }

    /// Fires a settled mid-drag seek once [`SCRUB_SETTLE`] has elapsed since the target stopped
    /// moving.
    pub fn poll_settle(&mut self, now: Instant) -> Option<u64> {
        let a = self.active.as_mut()?;
        if a.committed != Some(a.target)
            && now.saturating_duration_since(a.changed_at) >= SCRUB_SETTLE
        {
            a.committed = Some(a.target);
            Some(a.target)
        } else {
            None
        }
    }

    /// Ends the drag and returns `Some(tick)` if the final target has not yet been committed.
    pub fn on_release(&mut self) -> Option<u64> {
        self.cancelled_until_release = false;
        let a = self.active.take()?;
        (a.committed != Some(a.target)).then_some(a.target)
    }

    /// Cancels any active scrub without emitting a seek (focus loss, panel open, replay switch).
    pub fn cancel(&mut self) {
        if self.active.take().is_some() {
            self.cancelled_until_release = true;
        }
    }

    /// Clears the post-cancellation guard once the primary button is observed up or freshly
    /// pressed.
    fn note_pointer_up(&mut self) {
        self.cancelled_until_release = false;
    }

    /// Whether a previously cancelled scrub is still awaiting a fresh press.
    fn awaiting_fresh_press(&self) -> bool {
        self.cancelled_until_release
    }
}

/// Deterministic focus-aware guard for the `click-video-to-pause` canvas click action so clicking
/// an unfocused window to focus it never accidentally toggles pause, regardless of OS event
/// ordering or delivery latency.
#[derive(Clone, Copy, Debug)]
pub struct CanvasClickGuard {
    focused: bool,
    suppress_next_press: bool,
    absorbed_unfocused_press: bool,
}

impl Default for CanvasClickGuard {
    fn default() -> Self {
        Self::new(true)
    }
}

impl CanvasClickGuard {
    pub fn new(focused: bool) -> Self {
        Self {
            focused,
            suppress_next_press: false,
            absorbed_unfocused_press: false,
        }
    }

    /// Records window focus transitions.
    ///
    /// - If a press already arrived while unfocused (`absorbed_unfocused_press`), gaining focus
    ///   consumes that flag so the next deliberate click works immediately.
    /// - Otherwise, gaining focus arms `suppress_next_press` so the first ambiguous click after
    ///   `Focused(true)` is ignored regardless of delivery delay.
    pub fn on_focus(&mut self, focused: bool) {
        if !focused {
            self.focused = false;
            self.suppress_next_press = false;
            self.absorbed_unfocused_press = false;
        } else if !self.focused {
            self.focused = true;
            self.suppress_next_press = !std::mem::take(&mut self.absorbed_unfocused_press);
        }
    }

    /// Clears `suppress_next_press` when a non-synthetic keyboard key press arrives while focused,
    /// so focusing via Alt+Tab and pressing a shortcut key never swallows a subsequent deliberate
    /// click, while synthetic focus-in key-state replays (e.g. X11) never clear focus suppression.
    pub fn on_key_input(&mut self, is_synthetic: bool) {
        if self.focused && !is_synthetic {
            self.suppress_next_press = false;
        }
    }

    /// Records a left press consumed by the interactive seek bar so a focusing click on the bar
    /// does not leave `suppress_next_press` armed for a later canvas click.
    pub fn on_bar_press(&mut self) {
        if !self.focused {
            self.absorbed_unfocused_press = true;
        } else {
            self.suppress_next_press = false;
        }
    }

    /// Evaluates a left mouse button press; returns `true` iff `click-video-to-pause` should
    /// toggle `Control::PlayPause`.
    pub fn on_left_press(&mut self, enabled: bool, on_bar: bool) -> bool {
        if !self.focused {
            self.absorbed_unfocused_press = true;
            return false;
        }
        if std::mem::take(&mut self.suppress_next_press) {
            return false;
        }
        enabled && !on_bar
    }
}

/// Queued window pointer events fed into the standalone interactive replay bar.
#[derive(Default)]
pub struct BarInput {
    pointer_px: Option<(f32, f32)>,
    last_px: (f32, f32),
    left_pressed: bool,
    pending_cancel_release: bool,
    events: Vec<BarPointerEvent>,
    started: Option<Instant>,
}

/// Off-canvas egui point used when cancelling a held bar gesture so egui clears active widget
/// and drag state without hovering over or firing `clicked()` on any transport button.
const CANCEL_OFFSCREEN_POS: egui::Pos2 = egui::pos2(-10_000.0, -10_000.0);

#[derive(Clone, Copy, Debug)]
enum BarPointerEvent {
    Moved(f32, f32),
    LeftButton { x: f32, y: f32, pressed: bool },
    CancelLeftButton,
    Gone,
}

impl BarInput {
    /// Records pointer movement in physical window pixels, skipping unchanged coordinates and
    /// coalescing consecutive trailing moves so hidden/idle repeats never queue unboundedly.
    pub fn on_cursor_moved(&mut self, x: f32, y: f32) {
        if self.pointer_px == Some((x, y)) {
            return;
        }
        self.pointer_px = Some((x, y));
        self.last_px = (x, y);
        if let Some(BarPointerEvent::Moved(px, py)) = self.events.last_mut() {
            *px = x;
            *py = y;
        } else {
            self.events.push(BarPointerEvent::Moved(x, y));
        }
    }

    /// Records left mouse press/release. Releases emit at `pointer_px.unwrap_or(last_px)` only
    /// when a press was active on the bar, so stray or post-cancel releases never trigger widgets.
    pub fn on_left_button(&mut self, pressed: bool) {
        if pressed {
            let Some((x, y)) = self.pointer_px else {
                return;
            };
            self.left_pressed = true;
            self.last_px = (x, y);
            self.events.push(BarPointerEvent::LeftButton {
                x,
                y,
                pressed: true,
            });
        } else {
            if !self.left_pressed {
                return;
            }
            self.left_pressed = false;
            let (x, y) = self.pointer_px.unwrap_or(self.last_px);
            self.events.push(BarPointerEvent::LeftButton {
                x,
                y,
                pressed: false,
            });
        }
    }

    /// Records the pointer leaving the window, cancelling any held gesture off-canvas before
    /// `PointerGone` so egui clears held state without activating a transport button.
    pub fn on_cursor_left(&mut self) {
        if self.left_pressed {
            self.events.push(BarPointerEvent::CancelLeftButton);
            self.left_pressed = false;
            self.pending_cancel_release = true;
        }
        self.pointer_px = None;
        self.events.push(BarPointerEvent::Gone);
    }

    /// Clears queued pointer events and notifies egui that the pointer is gone (focus loss, panel
    /// open, replay switch), always enqueuing an off-canvas release before `PointerGone` so egui
    /// cannot remain stuck holding the primary button even if an ordinary mouse-up was discarded
    /// from the queue before the next paint. Preserves that release across repeated clears until
    /// [`Self::drain_for_egui`] delivers it to egui.
    pub fn clear(&mut self) {
        self.events.clear();
        self.events.push(BarPointerEvent::CancelLeftButton);
        self.left_pressed = false;
        self.pending_cancel_release = true;
        self.pointer_px = None;
        self.events.push(BarPointerEvent::Gone);
    }

    fn drain_for_egui(&mut self, ppp: f32, now: Instant) -> (Vec<egui::Event>, f64) {
        let ppp = if ppp.is_finite() && ppp > 0.0 {
            ppp
        } else {
            1.0
        };
        let mut events = Vec::with_capacity(self.events.len() + 1);
        for ev in self.events.drain(..) {
            match ev {
                BarPointerEvent::Moved(x, y) => {
                    events.push(egui::Event::PointerMoved(egui::pos2(x / ppp, y / ppp)));
                }
                BarPointerEvent::LeftButton { x, y, pressed } => {
                    events.push(egui::Event::PointerButton {
                        pos: egui::pos2(x / ppp, y / ppp),
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    });
                }
                BarPointerEvent::CancelLeftButton => {
                    self.pending_cancel_release = false;
                    events.push(egui::Event::PointerMoved(CANCEL_OFFSCREEN_POS));
                    events.push(egui::Event::PointerButton {
                        pos: CANCEL_OFFSCREEN_POS,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: egui::Modifiers::NONE,
                    });
                }
                BarPointerEvent::Gone => events.push(egui::Event::PointerGone),
            }
        }
        let started = *self.started.get_or_insert(now);
        (events, now.saturating_duration_since(started).as_secs_f64())
    }
}

/// Converts a normalized horizontal fraction (`0.0..=1.0`) along the seek track to a replay tick
/// clamped to `1..=end.max(1)`.
pub fn tick_at_fraction(end: u64, fraction: f32) -> u64 {
    let end = end.max(1);
    if end == 1 {
        return 1;
    }
    let f = if fraction.is_finite() {
        fraction.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let tick = 1 + (f * (end - 1) as f32).round() as u64;
    tick.clamp(1, end)
}

/// Converts a replay `tick` to a normalized horizontal fraction (`0.0..=1.0`) along a track of
/// length `end`.
pub fn fraction_of_tick(tick: u64, end: u64) -> f32 {
    let end = end.max(1);
    if end == 1 {
        return 1.0;
    }
    (tick.saturating_sub(1) as f32 / (end - 1) as f32).clamp(0.0, 1.0)
}

/// One stock-loss marker positioned along the seek bar.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StockMarker {
    /// Fractional horizontal position (`0.0..=1.0`).
    pub fraction: f32,
    /// Victim port (`0..4`) for color coding.
    pub port: u8,
    /// Slippi frame number when the stock was lost.
    pub frame: i32,
    /// Victim's damage percent right before the stock was lost.
    pub percent: f32,
    /// Human-readable finishing move name (from `@slippi/slippi-js`), if killed by a move.
    pub kill_move_name: Option<&'static str>,
    /// Whether the stock loss was a self-destruct / uncredited KO.
    pub self_destruct: bool,
    /// Elapsed seconds since the replay's first frame.
    pub elapsed_secs: u32,
}

impl StockMarker {
    /// Localized KO summary shown in the seek-bar hover tooltip (e.g. `P1 Neutral Air · 70%` or
    /// `P2 SD · 10%`).
    pub fn summary(&self) -> String {
        let port = self.port + 1;
        let percent = format!("{:.0}", self.percent.max(0.0));
        if self.self_destruct {
            crate::text::Text::ViewerMarkerSd.with(&[("port", &port), ("percent", &percent)])
        } else if let Some(move_name) = self.kill_move_name {
            crate::text::Text::ViewerMarkerMove.with(&[
                ("port", &port),
                ("move_name", &move_name),
                ("percent", &percent),
            ])
        } else {
            crate::text::Text::ViewerMarkerKo.with(&[("port", &port), ("percent", &percent)])
        }
    }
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
#[derive(Clone)]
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
    /// Position metadata for converting seek-track clicks/hovers to replay ticks and frames.
    pub position: Position,
    /// Whether playback is currently paused (chooses Play vs Pause transport icon and tooltip).
    pub paused: bool,
    /// Current playback speed (shown on the Speed button and cycled on click).
    pub speed: Speed,
    /// Whether the Esc settings panel is attached (shows the Stats button).
    pub has_panel: bool,
}

/// Result of painting one frame of the interactive replay bar (test convenience wrapper).
#[cfg(test)]
pub struct BarOutput {
    /// Bar bounds in physical window pixels (for cursor hover hit-testing).
    pub rect: crate::cursor::Rect,
}

/// Result of painting one frame of the combined replay overlay (in-game player name plates and/or
/// the interactive seek bar).
pub struct OverlayOutput {
    /// Bar bounds in physical window pixels when the seek bar was drawn this frame.
    pub bar_rect: Option<crate::cursor::Rect>,
    /// Control emitted by clicking a transport button or scrubbing the seek track this frame.
    pub control: Option<Control>,
    /// Earliest repaint delay requested by egui, lazy CJK font loading, or name-plate fading.
    pub repaint_after: Option<Duration>,
    /// GPU submission index of the overlay render pass, or `None` if the GPU device was lost.
    pub submission: Option<wgpu::SubmissionIndex>,
}

/// Slippi's `InitInGame.asm` horizontal offset from `ifAll_GetPlayerHUDPosition(slot).x` to the
/// center of the player name plate background in Melee HUD world space.
const SLIPPI_NAME_PLATE_X_OFFSET: f32 = 0.775;
/// Slippi's `InitInGame.asm` vertical coordinate (`BG_Y_POS`) in Melee HUD world space (kept for
/// `project_hud_point` world-space projection; screen-space vertical placement uses
/// [`HUD_PERCENT_BOTTOM_V`] so plates sit equidistant between the `%` HUD and the display bottom).
const SLIPPI_NAME_PLATE_Y: f32 = -24.06;
/// Normalized vertical position (`0..=1` from top to bottom of the rendered game picture) of the
/// bottom edge of Melee's `%` HUD digits including their black outline (measured at row 442/480).
const HUD_PERCENT_BOTTOM_V: f32 = 0.921;
/// Fade duration for player name plates when the bottom interactive replay seek bar appears/hides.
const NAME_PLATE_FADE_SECS: f32 = 0.16;

/// Vertical midpoint in logical egui points between the bottom of Melee's `%` HUD and the bottom
/// of the entire display (`screen_bottom`). Both player name plates and the replay seek bar center
/// on this line so top and bottom gaps match.
fn bottom_band_mid_y(pic_rect: egui::Rect, screen_bottom: f32) -> f32 {
    let hud_bottom = pic_rect.top() + HUD_PERCENT_BOTTOM_V * pic_rect.height();
    0.5 * (hud_bottom + screen_bottom)
}

/// One player's in-game replay name plate projected into normalized `[0, 1] × [0, 1]` coordinates
/// of the presented game picture (`present::picture`).
#[derive(Clone, Debug, PartialEq)]
pub struct PlayerNamePlate {
    /// Display name text (never includes a connect code).
    pub name: String,
    /// Horizontal center in `[0, 1]` across the presented game picture.
    pub u: f32,
    /// Vertical center in `[0, 1]` across the presented game picture.
    pub v: f32,
}

/// Snapshot of the rendered frame's HUD camera and active players' Slippi display names in Melee
/// HUD world space, captured purely from presentation state (never mutating `melee-sim`).
#[derive(Clone, Debug)]
pub struct HudNameSnapshot {
    pub cam: melee_sim::hsd::display::CameraView,
    pub entries: Vec<(String, [f32; 3])>,
}

impl HudNameSnapshot {
    /// Captures the active players' display names and HUD positions for the frame just rendered.
    /// Returns `None` when the HUD camera did not draw this frame, Melee is paused, or no active
    /// port has an online display name.
    pub fn capture(
        game: &melee_sim::game::state::Game,
        draws: &[melee_sim::hsd::display::Draw],
        player_names: &[Option<String>; 4],
    ) -> Option<Self> {
        if player_names.iter().all(Option::is_none)
            || game.is_hud_hidden()
            || game.gm.pause.slot != melee_sim::game::gm::pause::NO_PAUSER
        {
            return None;
        }
        let hud_gobj = game.hud_gobj()?;
        let Some(melee_sim::game::state::Obj::CObj(hud_cobj)) = game.world.gobj(hud_gobj).obj
        else {
            return None;
        };
        let cam_idx = draws.iter().find_map(|d| match *d {
            melee_sim::hsd::display::Draw::Camera(id, idx) if id == hud_cobj => Some(idx),
            _ => None,
        })?;
        let cam = *game.objs.display.cameras.get(usize::from(cam_idx))?;
        let mut entries = Vec::new();
        for slot in 0..4i32 {
            if game.player_pkind(slot) == melee_sim::game::pl::player::PlayerKind::None {
                continue;
            }
            let port = game.player_port(slot);
            if !(0..4).contains(&port) {
                continue;
            }
            let Some(name) = player_names[port as usize].as_ref() else {
                continue;
            };
            let pos = game.player_hud_position(slot);
            entries.push((
                name.clone(),
                [pos.x + SLIPPI_NAME_PLATE_X_OFFSET, SLIPPI_NAME_PLATE_Y, 0.0],
            ));
        }
        (!entries.is_empty()).then_some(Self { cam, entries })
    }

    /// Projects the captured HUD world positions into normalized game-picture coordinates for the
    /// current presentation `aspect` (matching `melee-render`'s widescreen camera widening).
    pub fn project(&self, aspect: crate::present::Aspect) -> Vec<PlayerNamePlate> {
        self.entries
            .iter()
            .filter_map(|(name, world)| {
                let (u, v) = project_hud_point(&self.cam, aspect, *world)?;
                Some(PlayerNamePlate {
                    name: name.clone(),
                    u,
                    v,
                })
            })
            .collect()
    }
}

/// Projects a Melee HUD world point `world` through the HUD camera `cam` widened for `aspect`,
/// returning normalized `(u, v)` coordinates in `[0, 1] × [0, 1]` of the 640×480 EFB frame.
fn project_hud_point(
    cam: &melee_sim::hsd::display::CameraView,
    aspect: crate::present::Aspect,
    world: [f32; 3],
) -> Option<(f32, f32)> {
    use melee_sim::hsd::cobj;
    use melee_sim::mtx::Mtx44;

    let mut proj = cam.projection;
    if let Some(w) = aspect.widescreen() {
        let k = w / melee_render::frame::GAME_ASPECT;
        match cam.projection_type {
            cobj::PERSPECTIVE => proj[1] *= k,
            cobj::FRUSTUM | cobj::ORTHO => {
                let [_, _, l, r] = proj;
                let (c, h) = ((l + r) * 0.5, (r - l) * 0.5 * k);
                proj[2] = c - h;
                proj[3] = c + h;
            }
            _ => {}
        }
    }
    let pm = match cam.projection_type {
        cobj::PERSPECTIVE => Mtx44::perspective(proj[0], proj[1], cam.near, cam.far),
        cobj::FRUSTUM => Mtx44::frustum(proj[0], proj[1], proj[2], proj[3], cam.near, cam.far),
        cobj::ORTHO => Mtx44::ortho(proj[0], proj[1], proj[2], proj[3], cam.near, cam.far),
        _ => return None,
    };

    let vm = &cam.view_mtx.m;
    let [wx, wy, wz] = world;
    let vx = vm[0][0] * wx + vm[0][1] * wy + vm[0][2] * wz + vm[0][3];
    let vy = vm[1][0] * wx + vm[1][1] * wy + vm[1][2] * wz + vm[1][3];
    let vz = vm[2][0] * wx + vm[2][1] * wy + vm[2][2] * wz + vm[2][3];

    let m = &pm.m;
    let cx = m[0][0] * vx + m[0][1] * vy + m[0][2] * vz + m[0][3];
    let cy = m[1][0] * vx + m[1][1] * vy + m[1][2] * vz + m[1][3];
    let cw = m[3][0] * vx + m[3][1] * vy + m[3][2] * vz + m[3][3];
    if !cw.is_finite() || cw.abs() <= 1e-6 {
        return None;
    }
    let ndc_x = cx / cw;
    let ndc_y = cy / cw;
    let [xmin, xmax, ymin, ymax] = cam.viewport;
    let fb_x = xmin + (ndc_x * 0.5 + 0.5) * (xmax - xmin);
    let fb_y = ymin + (0.5 - ndc_y * 0.5) * (ymax - ymin);
    let u = fb_x / 640.0;
    let v = fb_y / 480.0;
    (u.is_finite() && v.is_finite()).then_some((u, v))
}

/// Smooth opacity transition for in-game player name plates so they fade out when the interactive
/// replay seek bar is visible and fade back in once it hides.
#[derive(Clone, Copy, Debug)]
pub struct NamePlateFade {
    alpha: f32,
    last_at: Option<Instant>,
}

impl Default for NamePlateFade {
    fn default() -> Self {
        Self::new()
    }
}

impl NamePlateFade {
    pub fn new() -> Self {
        Self {
            alpha: 1.0,
            last_at: None,
        }
    }

    /// Resets the transition so the next sample snaps directly to its target opacity (used when
    /// toggling the setting or leaving a non-HUD scene).
    pub fn reset(&mut self) {
        self.last_at = None;
    }

    /// Advances opacity toward `visible` (`1.0` when true, `0.0` when false) at `now`, returning
    /// `(alpha, next_repaint_delay)`. Returns `None` for the delay once fully settled.
    pub fn advance(&mut self, visible: bool, now: Instant) -> (f32, Option<Duration>) {
        let target = if visible { 1.0 } else { 0.0 };
        let Some(prev) = self.last_at else {
            self.alpha = target;
            self.last_at = Some(now);
            return (self.alpha, None);
        };
        let dt = now.saturating_duration_since(prev).as_secs_f32();
        self.last_at = Some(now);
        let step = dt / NAME_PLATE_FADE_SECS;
        if self.alpha < target {
            self.alpha = (self.alpha + step).min(target);
        } else if self.alpha > target {
            self.alpha = (self.alpha - step).max(target);
        }
        let settling = (self.alpha - target).abs() > 1e-4;
        (self.alpha, settling.then_some(Duration::from_millis(16)))
    }
}

/// Paints Slippi-style player name plates directly onto a non-interactive background layer inside
/// `pic_rect` (logical egui coordinates of `present::picture`), horizontally aligned under each
/// player's `%` HUD and vertically centered between the `%` HUD's bottom edge and `screen_bottom`.
fn paint_name_plates(
    ctx: &egui::Context,
    plates: &[PlayerNamePlate],
    alpha: f32,
    pic_rect: egui::Rect,
    screen_bottom: f32,
) {
    let alpha = alpha.clamp(0.0, 1.0);
    if plates.is_empty() || alpha <= 1e-4 || pic_rect.height() <= 0.0 || pic_rect.width() <= 0.0 {
        return;
    }
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Background,
        egui::Id::new("melee-hd player name plates"),
    ));
    let pic_h = pic_rect.height();
    let hud_w = pic_h * melee_render::frame::GAME_ASPECT;
    let base_font_size = (pic_h * 0.024).max(9.0);
    let pad_x = base_font_size * 0.55;
    let pad_y = base_font_size * 0.22;
    let min_plate_w = hud_w * 0.105;
    let max_plate_w = (hud_w * 0.195).max(min_plate_w);
    let max_text_w = (max_plate_w - 2.0 * pad_x).max(base_font_size * 2.0);
    let uniform_h = base_font_size * 1.15 + 2.0 * pad_y;
    let fill = egui::Color32::from_rgba_unmultiplied(10, 12, 18, (170.0 * alpha).round() as u8);
    let stroke = egui::Stroke::new(
        (pic_h * 0.0018).clamp(0.75, 1.5),
        egui::Color32::from_rgba_unmultiplied(255, 255, 255, (38.0 * alpha).round() as u8),
    );
    let text_color =
        egui::Color32::from_rgba_unmultiplied(245, 247, 252, (255.0 * alpha).round() as u8);
    let shadow_color =
        egui::Color32::from_rgba_unmultiplied(0, 0, 0, (140.0 * alpha).round() as u8);
    let shadow_offset = egui::vec2(0.0, (pic_h * 0.0016).clamp(0.75, 1.5));
    let band_mid_y = bottom_band_mid_y(pic_rect, screen_bottom);

    for plate in plates {
        let layout_single_line = |size: f32, clamp_width: Option<f32>| {
            ctx.fonts_mut(|f| {
                let mut job = egui::text::LayoutJob::simple_singleline(
                    plate.name.clone(),
                    egui::FontId::proportional(size),
                    egui::Color32::PLACEHOLDER,
                );
                if let Some(w) = clamp_width {
                    job.wrap.max_width = w;
                    job.wrap.max_rows = 1;
                    job.wrap.break_anywhere = true;
                }
                f.layout_job(job)
            })
        };
        let initial = layout_single_line(base_font_size, None);
        let galley = if initial.size().x > max_text_w && initial.size().x > 0.0 {
            let shrunk = (base_font_size * (max_text_w / initial.size().x))
                .max((base_font_size * 0.65).max(8.0));
            layout_single_line(shrunk, Some(max_text_w))
        } else {
            initial
        };
        let plate_w = (galley.size().x + 2.0 * pad_x).clamp(min_plate_w, max_plate_w);
        let plate_h = uniform_h.max(galley.size().y + 2.0 * pad_y);
        let raw_cx = pic_rect.left() + plate.u * pic_rect.width();
        let min_cx = pic_rect.left() + plate_w * 0.5 + 2.0;
        let max_cx = (pic_rect.right() - plate_w * 0.5 - 2.0).max(min_cx);
        let min_cy = pic_rect.top() + plate_h * 0.5 + 2.0;
        let max_cy = (screen_bottom - plate_h * 0.5 - 2.0).max(min_cy);
        let center = egui::pos2(
            raw_cx.clamp(min_cx, max_cx),
            band_mid_y.clamp(min_cy, max_cy),
        );
        let rect = egui::Rect::from_center_size(center, egui::vec2(plate_w, plate_h));
        let radius = plate_h * 0.22;
        painter.rect(rect, radius, fill, stroke, egui::StrokeKind::Inside);
        let text_pos = egui::pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        );
        painter.galley(text_pos + shadow_offset, galley.clone(), shadow_color);
        painter.galley(text_pos, galley, text_color);
    }
}

/// A seek still running after this shows a meter of how far it's got.
pub const METER_AFTER: Duration = Duration::from_secs(1);

/// Paints a compact dark-glass transport button on the replay bar.
fn bar_button(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    let fill = if active {
        egui::Color32::from_rgba_unmultiplied(90, 160, 255, 70)
    } else {
        egui::Color32::from_white_alpha(20)
    };
    let stroke = if active {
        egui::Stroke::new(1.0, egui::Color32::from_rgb(120, 180, 255))
    } else {
        egui::Stroke::new(1.0, egui::Color32::from_white_alpha(36))
    };
    ui.add(
        egui::Button::new(
            egui::RichText::new(label)
                .color(egui::Color32::WHITE)
                .small(),
        )
        .fill(fill)
        .stroke(stroke)
        .corner_radius(4.0)
        .min_size(egui::vec2(24.0, 22.0)),
    )
}

/// Cardinal arrow direction painted as crisp vector strokes (egui's bundled fonts omit `←↑→↓`).
#[derive(Clone, Copy)]
pub(crate) enum ArrowDir {
    Left,
    Right,
    Up,
    Down,
}

/// Paints a crisp vector arrow centered at `c` with half-length `r`.
pub(crate) fn paint_arrow_in(
    painter: &egui::Painter,
    c: egui::Pos2,
    r: f32,
    dir: ArrowDir,
    color: egui::Color32,
) {
    let stroke = egui::Stroke::new(1.5, color);
    let head = r * 0.62;
    let (tail, tip, wing_a, wing_b) = match dir {
        ArrowDir::Left => (
            c + egui::vec2(r, 0.0),
            c + egui::vec2(-r, 0.0),
            c + egui::vec2(-r + head, -head),
            c + egui::vec2(-r + head, head),
        ),
        ArrowDir::Right => (
            c + egui::vec2(-r, 0.0),
            c + egui::vec2(r, 0.0),
            c + egui::vec2(r - head, -head),
            c + egui::vec2(r - head, head),
        ),
        ArrowDir::Up => (
            c + egui::vec2(0.0, r),
            c + egui::vec2(0.0, -r),
            c + egui::vec2(-head, -r + head),
            c + egui::vec2(head, -r + head),
        ),
        ArrowDir::Down => (
            c + egui::vec2(0.0, -r),
            c + egui::vec2(0.0, r),
            c + egui::vec2(-head, r - head),
            c + egui::vec2(head, r - head),
        ),
    };
    painter.line_segment([tail, tip], stroke);
    painter.line_segment([tip, wing_a], stroke);
    painter.line_segment([tip, wing_b], stroke);
}

#[derive(Clone, Copy)]
enum KeyCap<'a> {
    Text(&'a str),
    Arrow(ArrowDir),
    PrefixArrow(&'a str, ArrowDir),
    PrefixUpDown(&'a str),
}

/// Draws a styled keycap or controller-button pill inside the replay shortcut legend.
fn keycap(ui: &mut egui::Ui, cap: KeyCap<'_>) {
    let fg = egui::Color32::from_gray(244);
    let text = |s: &str| {
        egui::RichText::new(s)
            .color(fg)
            .monospace()
            .small()
            .strong()
    };
    let arrow = |ui: &mut egui::Ui, dir: ArrowDir| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(11.0, 11.0), egui::Sense::hover());
        paint_arrow_in(ui.painter(), rect.center(), 4.0, dir, fg);
    };
    egui::Frame::new()
        .fill(egui::Color32::from_rgb(44, 50, 62))
        .stroke(egui::Stroke::new(
            1.0,
            egui::Color32::from_rgb(108, 118, 138),
        ))
        .corner_radius(3.5)
        .inner_margin(egui::Margin::symmetric(5, 1))
        .show(ui, |ui| match cap {
            KeyCap::Text(s) => {
                ui.label(text(s));
            }
            KeyCap::Arrow(dir) => {
                arrow(ui, dir);
            }
            KeyCap::PrefixArrow(prefix, dir) => {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    ui.label(text(prefix));
                    arrow(ui, dir);
                });
            }
            KeyCap::PrefixUpDown(prefix) => {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    ui.label(text(prefix));
                    arrow(ui, ArrowDir::Up);
                    ui.label(text("/"));
                    arrow(ui, ArrowDir::Down);
                });
            }
        });
}

/// Renders the structured keyboard and controller shortcut legend shown when hovering `?`.
fn paint_shortcuts_tooltip(ui: &mut egui::Ui) {
    use crate::text::Text;

    let dpad = Text::ViewerShortcutDpad.get();
    let header = |s: &str| {
        egui::RichText::new(s)
            .color(egui::Color32::from_gray(168))
            .small()
            .strong()
    };
    let action = |s: &str| {
        egui::RichText::new(s)
            .color(egui::Color32::from_gray(232))
            .small()
    };
    let keys_cell = |ui: &mut egui::Ui, keys: &[KeyCap<'_>]| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            for &k in keys {
                keycap(ui, k);
            }
        });
    };

    egui::Grid::new("replay-shortcuts-tooltip")
        .num_columns(3)
        .spacing([14.0, 5.0])
        .show(ui, |ui| {
            ui.label("");
            ui.label(header(Text::Keyboard.get()));
            ui.label(header(Text::ViewerShortcutController.get()));
            ui.end_row();

            let rows: [(&str, &[KeyCap<'_>], &[KeyCap<'_>]); 6] = [
                (
                    Text::ViewerShortcutPlayPause.get(),
                    &[KeyCap::Text(Text::ViewerShortcutSpace.get())],
                    &[KeyCap::Text("A")],
                ),
                (
                    Text::ViewerShortcutStepFrame.get(),
                    &[KeyCap::Text(".")],
                    &[KeyCap::PrefixArrow(dpad, ArrowDir::Right)],
                ),
                (
                    Text::ViewerShortcutHoldRewind.get(),
                    &[KeyCap::Text(",")],
                    &[KeyCap::PrefixArrow(dpad, ArrowDir::Left)],
                ),
                (
                    Text::ViewerShortcutSeek5s.get(),
                    &[
                        KeyCap::Arrow(ArrowDir::Left),
                        KeyCap::Arrow(ArrowDir::Right),
                    ],
                    &[KeyCap::Text("L"), KeyCap::Text("R")],
                ),
                (
                    Text::Speed.get(),
                    &[KeyCap::Arrow(ArrowDir::Up), KeyCap::Arrow(ArrowDir::Down)],
                    &[KeyCap::PrefixUpDown(dpad)],
                ),
                (
                    Text::ViewerShortcutSettings.get(),
                    &[KeyCap::Text("Esc")],
                    &[KeyCap::Text("Start")],
                ),
            ];

            for (label, kb, pad) in rows {
                ui.label(action(label));
                keys_cell(ui, kb);
                keys_cell(ui, pad);
                ui.end_row();
            }
        });
}

/// Paints a custom vector Play triangle or Pause double-bar button (font-independent) at `size`.
fn play_pause_button_sized(ui: &mut egui::Ui, paused: bool, size: egui::Vec2) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    let fill = if resp.is_pointer_button_down_on() {
        egui::Color32::from_white_alpha(72)
    } else if resp.hovered() {
        egui::Color32::from_white_alpha(48)
    } else {
        egui::Color32::from_white_alpha(24)
    };
    let p = ui.painter();
    p.rect(
        rect,
        (size.y * 0.18).clamp(3.0, 4.0),
        fill,
        egui::Stroke::new(1.0, egui::Color32::from_white_alpha(42)),
        egui::StrokeKind::Inside,
    );
    let c = rect.center();
    let s = (size.y / 22.0).clamp(0.65, 1.0);
    if paused {
        let tri = vec![
            egui::pos2(c.x - 3.5 * s, c.y - 5.5 * s),
            egui::pos2(c.x - 3.5 * s, c.y + 5.5 * s),
            egui::pos2(c.x + 5.5 * s, c.y),
        ];
        p.add(egui::Shape::convex_polygon(
            tri,
            egui::Color32::WHITE,
            egui::Stroke::NONE,
        ));
    } else {
        let left = egui::Rect::from_min_max(
            egui::pos2(c.x - 4.5 * s, c.y - 5.5 * s),
            egui::pos2(c.x - 1.5 * s, c.y + 5.5 * s),
        );
        let right = egui::Rect::from_min_max(
            egui::pos2(c.x + 1.5 * s, c.y - 5.5 * s),
            egui::pos2(c.x + 4.5 * s, c.y + 5.5 * s),
        );
        p.rect_filled(left, 1.0, egui::Color32::WHITE);
        p.rect_filled(right, 1.0, egui::Color32::WHITE);
    }
    resp
}

/// Paints a custom vector Play triangle or Pause double-bar button (font-independent).
fn play_pause_button(ui: &mut egui::Ui, paused: bool) -> egui::Response {
    play_pause_button_sized(ui, paused, egui::vec2(28.0, 22.0))
}

/// Compact transport button sized for the single-row replay bar fallback (`16 pt` tall).
fn compact_bar_button(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    let fill = if active {
        egui::Color32::from_rgb(50, 110, 200)
    } else {
        egui::Color32::from_white_alpha(20)
    };
    let stroke = if active {
        egui::Color32::from_rgb(90, 160, 255)
    } else {
        egui::Color32::from_white_alpha(38)
    };
    ui.add(
        egui::Button::new(
            egui::RichText::new(label)
                .color(egui::Color32::WHITE)
                .size(10.0),
        )
        .fill(fill)
        .stroke(egui::Stroke::new(1.0, stroke))
        .corner_radius(3.0)
        .min_size(egui::vec2(22.0, 16.0)),
    )
}

/// Formats the primary hover line for a seek-track position (`M:SS · frame N`).
fn seek_tooltip_line(p: &Position) -> String {
    let first = i64::from(p.first);
    let end = i64::from(p.last) + 1;
    let frame = if first <= end {
        i64::from(p.frame).clamp(first, end)
    } else {
        i64::from(p.frame)
    };
    crate::text::Text::ViewerSeekTooltip.with(&[("time", &clock(frame - first)), ("frame", &frame)])
}

/// Paints a floating dark tooltip bubble above `anchor_x` / `bounds.top()`, clamped horizontally
/// to `bounds`'s left and right edges.
fn paint_seek_tooltip(
    ui: &egui::Ui,
    anchor_x: f32,
    bounds: egui::Rect,
    time_line: &str,
    marker: Option<&StockMarker>,
) {
    let p = ui.ctx().layer_painter(egui::LayerId::new(
        egui::Order::Tooltip,
        egui::Id::new("replay-seek-tooltip"),
    ));
    let font = egui::TextStyle::Small.resolve(ui.style());
    let mut job = egui::text::LayoutJob::default();
    job.append(
        time_line,
        0.0,
        egui::TextFormat::simple(font.clone(), egui::Color32::WHITE),
    );
    if let Some(m) = marker {
        job.append(
            "\n",
            0.0,
            egui::TextFormat::simple(font.clone(), egui::Color32::WHITE),
        );
        job.append(
            &m.summary(),
            0.0,
            egui::TextFormat::simple(font, port_color(m.port)),
        );
    }
    let galley = p.layout_job(job);
    let pad = egui::vec2(8.0, 5.0);
    let box_size = galley.size() + 2.0 * pad;
    let left = (anchor_x - box_size.x * 0.5).clamp(
        bounds.left(),
        (bounds.right() - box_size.x).max(bounds.left()),
    );
    let top = (bounds.top() - 6.0 - box_size.y).max(4.0);
    let rect = egui::Rect::from_min_size(egui::pos2(left, top), box_size);
    p.rect(
        rect,
        4.0,
        egui::Color32::from_black_alpha(232),
        egui::Stroke::new(1.0, egui::Color32::from_white_alpha(48)),
        egui::StrokeKind::Inside,
    );
    p.galley(rect.min + pad, galley, egui::Color32::WHITE);
}

/// Runs one egui frame of the interactive replay bar without painting to a GPU target (shared by
/// headless unit tests).
#[cfg(test)]
fn bar_ui(
    ctx: &egui::Context,
    input: egui::RawInput,
    text: &BarText,
    scrub: &mut ScrubState,
    now: Instant,
) -> (egui::Rect, Option<Control>, egui::FullOutput) {
    let (area_rect, control, out) = overlay_ui(
        ctx,
        input,
        Some(text),
        &[],
        0.0,
        egui::Rect::NOTHING,
        scrub,
        now,
    );
    (area_rect.unwrap_or(egui::Rect::NOTHING), control, out)
}

/// Paints the interactive seek track (with KO stock-loss pins, playhead knob, hover/drag scrub
/// state, and floating preview tooltip) at `width × hit_h`, updating `control` on click/release.
fn paint_seek_track(
    ui: &mut egui::Ui,
    text: &BarText,
    scrub: &mut ScrubState,
    now: Instant,
    width: f32,
    hit_h: f32,
    control: &mut Option<Control>,
) {
    let (hit_rect, track_resp) =
        ui.allocate_exact_size(egui::vec2(width, hit_h), egui::Sense::click_and_drag());
    let (
        pointer_pos,
        press_pos,
        release_pos,
        same_batch_release_pos,
        primary_down,
        primary_pressed,
    ) = ui.input(|i| {
        let mut press_pos = None;
        let mut release_pos = None;
        let mut same_batch_press_on_track = false;
        let mut same_batch_release_pos = None;
        for ev in &i.events {
            match *ev {
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    ..
                } => {
                    if pressed {
                        if pos != CANCEL_OFFSCREEN_POS {
                            press_pos = Some(pos);
                            same_batch_press_on_track = hit_rect.contains(pos);
                            same_batch_release_pos = None;
                        }
                    } else if pos == CANCEL_OFFSCREEN_POS {
                        same_batch_press_on_track = false;
                        same_batch_release_pos = None;
                    } else {
                        release_pos = Some(pos);
                        if same_batch_press_on_track {
                            same_batch_release_pos = Some(pos);
                            same_batch_press_on_track = false;
                        }
                    }
                }
                egui::Event::PointerGone => {
                    same_batch_press_on_track = false;
                }
                _ => {}
            }
        }
        (
            i.pointer.latest_pos(),
            press_pos,
            release_pos,
            same_batch_release_pos,
            i.pointer.primary_down(),
            i.pointer.primary_pressed(),
        )
    });
    let tick_for_pos = |pos: egui::Pos2| {
        let x = pos.x.clamp(hit_rect.left(), hit_rect.right());
        let frac = ((x - hit_rect.left()) / hit_rect.width().max(1.0)).clamp(0.0, 1.0);
        tick_at_fraction(text.position.end, frac)
    };
    let pointer_x = pointer_pos.map(|pos| pos.x.clamp(hit_rect.left(), hit_rect.right()));
    let pointer_tick = pointer_pos.map(tick_for_pos);
    let press_tick = press_pos.map(tick_for_pos);
    let release_tick = release_pos.map(tick_for_pos);
    let same_batch_release_tick = same_batch_release_pos.map(tick_for_pos);
    if !primary_down || primary_pressed {
        scrub.note_pointer_up();
    }

    let fresh_press_on_track = !scrub.awaiting_fresh_press()
        && primary_pressed
        && (track_resp.is_pointer_button_down_on()
            || track_resp.drag_started_by(egui::PointerButton::Primary));
    let drag_releasing = track_resp.drag_stopped_by(egui::PointerButton::Primary) || !primary_down;

    if !scrub.is_dragging() && fresh_press_on_track {
        if let Some(tick) = press_tick.or(pointer_tick)
            && let Some(seek_tick) = scrub.on_press(tick, now)
        {
            *control = Some(Control::SeekTo(seek_tick));
        }
        if !drag_releasing
            && let Some(tick) = pointer_tick
            && press_tick != Some(tick)
        {
            scrub.on_drag(tick, now);
        }
    } else if scrub.is_dragging()
        && !drag_releasing
        && (track_resp.dragged_by(egui::PointerButton::Primary)
            || track_resp.is_pointer_button_down_on())
        && let Some(tick) = pointer_tick
    {
        scrub.on_drag(tick, now);
    }

    if scrub.is_dragging() && drag_releasing {
        if let Some(tick) = release_tick {
            scrub.on_drag(tick, now);
        }
        if let Some(seek_tick) = scrub.on_release() {
            *control = Some(Control::SeekTo(seek_tick));
        }
    } else if !scrub.is_dragging()
        && let Some(tick) = (!primary_down)
            .then_some(same_batch_release_tick)
            .flatten()
            .or_else(|| {
                track_resp
                    .clicked_by(egui::PointerButton::Primary)
                    .then(|| release_tick.or(press_tick).or(pointer_tick))
                    .flatten()
            })
    {
        // Single fast click or complete press -> move -> release within one paint batch (egui
        // 0.36.2 reports neither clicked() nor dragged() once a same-frame press/release moves
        // past click-slop distance).
        if let Some(seek_tick) = scrub.on_press(tick, now) {
            *control = Some(Control::SeekTo(seek_tick));
        }
        if let Some(seek_tick) = scrub.on_release() {
            *control = Some(Control::SeekTo(seek_tick));
        }
    }

    let track_active = track_resp.hovered() || scrub.is_dragging();
    let track_h = if track_active { 7.0 } else { 5.0 };
    let track_rect =
        egui::Rect::from_center_size(hit_rect.center(), egui::vec2(hit_rect.width(), track_h));
    let display_progress = scrub
        .preview_tick()
        .map_or(text.progress, |t| fraction_of_tick(t, text.position.end))
        .clamp(0.0, 1.0);
    let knob_x = track_rect.left() + track_rect.width() * display_progress;

    // Find closest stock marker under the pointer when hovering/scrubbing.
    let hovered_marker = if track_active && let Some(hx) = pointer_x {
        text.markers
            .iter()
            .filter_map(|m| {
                let mx = track_rect.left() + track_rect.width() * m.fraction.clamp(0.0, 1.0);
                let dist = (mx - hx).abs();
                (dist <= MARKER_HOVER_RADIUS).then_some((dist, m))
            })
            .min_by(|(a, _), (b, _)| a.total_cmp(b))
            .map(|(_, m)| m)
    } else {
        None
    };

    let p = ui.painter();
    p.rect_filled(track_rect, track_h * 0.5, egui::Color32::from_gray(72));
    let mut done = track_rect;
    done.set_width((knob_x - track_rect.left()).max(0.0));
    p.rect_filled(done, track_h * 0.5, egui::Color32::from_rgb(90, 160, 255));

    if track_resp.hovered()
        && !scrub.is_dragging()
        && let Some(hx) = pointer_x
    {
        p.line_segment(
            [
                egui::pos2(hx, track_rect.top() - 2.0),
                egui::pos2(hx, track_rect.bottom() + 2.0),
            ],
            egui::Stroke::new(1.0, egui::Color32::from_white_alpha(150)),
        );
    }

    for m in &text.markers {
        let x = track_rect.left() + track_rect.width() * m.fraction.clamp(0.0, 1.0);
        let is_hot = hovered_marker.is_some_and(|hm| std::ptr::eq(hm, m));
        let half_w = if is_hot { 1.75 } else { 1.25 };
        let top = if is_hot {
            hit_rect.top()
        } else {
            hit_rect.top() + 2.0
        };
        let bottom = if is_hot {
            hit_rect.bottom()
        } else {
            hit_rect.bottom() - 2.0
        };
        let m_rect =
            egui::Rect::from_min_max(egui::pos2(x - half_w, top), egui::pos2(x + half_w, bottom));
        p.rect_filled(m_rect, 1.0, port_color(m.port));
        if is_hot {
            p.rect_stroke(
                m_rect,
                1.0,
                egui::Stroke::new(1.0, egui::Color32::WHITE),
                egui::StrokeKind::Outside,
            );
        }
    }

    if let Some(m) = text.meter {
        // Draw the long-seek meter along the bottom edge of the track hit-rect so the bar's height
        // and layout never shift mid-seek.
        let meter_rect = egui::Rect::from_min_max(
            egui::pos2(hit_rect.left(), hit_rect.bottom() - 2.5),
            egui::pos2(hit_rect.right(), hit_rect.bottom()),
        );
        p.rect_filled(meter_rect, 1.25, egui::Color32::from_gray(70));
        let mut meter_done = meter_rect;
        meter_done.set_width(meter_rect.width() * m.clamp(0.0, 1.0));
        p.rect_filled(meter_done, 1.25, egui::Color32::from_rgb(255, 200, 80));
    }

    // Playhead knob.
    let knob_r = if track_active { 6.5 } else { 5.0 };
    let knob_center = egui::pos2(knob_x, track_rect.center().y);
    p.circle_filled(
        knob_center,
        knob_r + 1.0,
        egui::Color32::from_black_alpha(160),
    );
    p.circle_filled(knob_center, knob_r, egui::Color32::WHITE);

    // Floating hover / drag tooltip above the track.
    if track_active && let (Some(hx), Some(tick)) = (pointer_x, pointer_tick) {
        let hover_pos = text.position.at_tick(tick);
        let line = seek_tooltip_line(&hover_pos);
        paint_seek_tooltip(ui, hx, hit_rect, &line, hovered_marker);
    }
}

/// Runs one egui frame of the combined replay overlay (optional in-game player name plates plus
/// optional interactive seek bar) without painting to a GPU target.
#[allow(clippy::too_many_arguments)]
fn overlay_ui(
    ctx: &egui::Context,
    input: egui::RawInput,
    bar: Option<&BarText>,
    name_plates: &[PlayerNamePlate],
    name_alpha: f32,
    pic_rect: egui::Rect,
    scrub: &mut ScrubState,
    now: Instant,
) -> (Option<egui::Rect>, Option<Control>, egui::FullOutput) {
    if ctx.global_style().interaction.tooltip_delay != 0.0 {
        ctx.global_style_mut(|s| s.interaction.tooltip_delay = 0.0);
    }
    let size = input.screen_rect.expect("overlay screen rect").size();
    let effective_pic = if pic_rect.height() > 0.0 && pic_rect.width() > 0.0 {
        pic_rect
    } else {
        egui::Rect::from_min_size(egui::Pos2::ZERO, size)
    };
    let hud_bottom = effective_pic.top() + HUD_PERCENT_BOTTOM_V * effective_pic.height();
    let available_band = (size.y - hud_bottom).max(0.0);
    let band_mid_y = bottom_band_mid_y(effective_pic, size.y);
    // Select layout purely from viewport band height (independent of whether a seek meter is
    // showing, because the meter paints inside the seek track's hit rect) so the bar never
    // switches layout or shifts scrub coordinates mid-seek and always stays below Melee's % HUD.
    // Tight two-row renders at ~49 pt plus 3 pt top/bottom inset (55 pt total).
    const TWO_ROW_MIN_BAND: f32 = 56.0;
    const FULL_TWO_ROW_MIN_BAND: f32 = 66.0;
    let compact_single_row = available_band < TWO_ROW_MIN_BAND;
    let tight_two_row = !compact_single_row && available_band < FULL_TWO_ROW_MIN_BAND;
    let mut area_rect = None;
    let mut control = None;
    let out = ctx.run_ui(input, |ui| {
        if !name_plates.is_empty() && name_alpha > 1e-4 {
            paint_name_plates(ui.ctx(), name_plates, name_alpha, effective_pic, size.y);
        }
        let Some(text) = bar else {
            return;
        };
        let bar_id = egui::Id::new("replay-bar");
        let est_bar_h = if compact_single_row {
            20.0
        } else if tight_two_row {
            49.0
        } else {
            56.0
        };
        let edge_pad = if compact_single_row {
            1.0
        } else if tight_two_row {
            3.0
        } else {
            4.0
        };
        let bar_h = ui
            .ctx()
            .memory(|m| m.area_rect(bar_id))
            .map_or(est_bar_h, |r| {
                // Ignore stale heights from before a resize crossed the compact threshold.
                if (r.height() - est_bar_h).abs() > 24.0 {
                    est_bar_h
                } else {
                    r.height().max(est_bar_h)
                }
            });
        let min_center_y = bar_h * 0.5 + edge_pad;
        let max_center_y = (size.y - bar_h * 0.5 - edge_pad).max(min_center_y);
        let bar_center_y = band_mid_y.clamp(min_center_y, max_center_y);
        let frame_margin = if compact_single_row {
            egui::Margin::symmetric(8, 2)
        } else if tight_two_row {
            egui::Margin::symmetric(12, 4)
        } else {
            egui::Margin::symmetric(12, 6)
        };
        let resp = egui::Area::new(bar_id)
            .anchor(
                egui::Align2::CENTER_CENTER,
                [0.0, bar_center_y - size.y * 0.5],
            )
            .show(ui.ctx(), |ui| {
                egui::Frame::new()
                    .fill(egui::Color32::from_black_alpha(208))
                    .stroke(egui::Stroke::new(1.0, egui::Color32::from_white_alpha(28)))
                    .inner_margin(frame_margin)
                    .corner_radius(6.0)
                    .show(ui, |ui| {
                        let width = if compact_single_row {
                            (size.x - 24.0).clamp(240.0, 900.0)
                        } else {
                            (size.x - 48.0).clamp(260.0, 900.0)
                        };
                        ui.set_width(width);
                        ui.spacing_mut().item_spacing.y = if compact_single_row {
                            2.0
                        } else if tight_two_row {
                            3.0
                        } else {
                            4.0
                        };

                        let display_time = scrub.preview_tick().map(|t| {
                            format!(
                                "{} / {}",
                                time_text(&text.position.at_tick(t)),
                                clock(
                                    i64::from(text.position.last) + 1
                                        - i64::from(text.position.first)
                                )
                            )
                        });
                        let shown_time = display_time.as_deref().unwrap_or(&text.time);

                        if compact_single_row {
                            // Single-row compact fallback for tight bottom bands (e.g. 640x480,
                            // 1280x960, or 1080p at 125-150% DPI) so the replay bar stays strictly
                            // below Melee's % HUD while keeping every transport control directly
                            // clickable inside `bar_rect` (no external popup layer).
                            let narrow = width < 480.0;
                            let show_help = width >= 360.0;
                            let compact_time = if narrow {
                                let p = scrub
                                    .preview_tick()
                                    .map_or(text.position, |t| text.position.at_tick(t));
                                let first = i64::from(p.first);
                                let end = i64::from(p.last) + 1;
                                let frame = if first <= end {
                                    i64::from(p.frame).clamp(first, end)
                                } else {
                                    i64::from(p.frame)
                                };
                                Some(format!("{} / {}", clock(frame - first), clock(end - first)))
                            } else {
                                None
                            };
                            let compact_time_str = compact_time.as_deref().unwrap_or(shown_time);
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = if narrow { 3.0 } else { 5.0 };
                                if narrow {
                                    ui.spacing_mut().button_padding = egui::vec2(4.0, 1.0);
                                }
                                let pp_hover = if text.paused {
                                    crate::text::Text::ViewerBarPlayHover.get()
                                } else {
                                    crate::text::Text::ViewerBarPauseHover.get()
                                };
                                if play_pause_button_sized(ui, text.paused, egui::vec2(22.0, 16.0))
                                    .on_hover_text(pp_hover)
                                    .clicked()
                                {
                                    control = Some(Control::PlayPause);
                                }
                                if compact_bar_button(
                                    ui,
                                    crate::text::Text::ViewerBarStepBack.get(),
                                    false,
                                )
                                .on_hover_text(crate::text::Text::ViewerBarStepBackHover.get())
                                .clicked()
                                {
                                    control = Some(Control::Back);
                                }
                                if compact_bar_button(
                                    ui,
                                    crate::text::Text::ViewerBarStepForward.get(),
                                    false,
                                )
                                .on_hover_text(crate::text::Text::ViewerBarStepForwardHover.get())
                                .clicked()
                                {
                                    control = Some(Control::Step);
                                }
                                if compact_bar_button(
                                    ui,
                                    text.speed.short_label(),
                                    text.speed != Speed::Normal,
                                )
                                .on_hover_text(crate::text::Text::ViewerBarSpeedHover.get())
                                .clicked()
                                {
                                    control = Some(Control::Speed(text.speed.cycle()));
                                }
                                if text.has_panel
                                    && compact_bar_button(
                                        ui,
                                        crate::text::Text::ViewerBarStats.get(),
                                        false,
                                    )
                                    .on_hover_text(crate::text::Text::ViewerBarStatsHover.get())
                                    .clicked()
                                {
                                    control = Some(Control::Stats);
                                }
                                let right_reserve = if narrow {
                                    if show_help { 86.0 } else { 66.0 }
                                } else {
                                    104.0
                                };
                                let track_w = (ui.available_width() - right_reserve).max(60.0);
                                paint_seek_track(ui, text, scrub, now, track_w, 16.0, &mut control);
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        if show_help {
                                            let help_btn = egui::Button::new(
                                                egui::RichText::new("?")
                                                    .color(egui::Color32::from_gray(215))
                                                    .size(10.0)
                                                    .strong(),
                                            )
                                            .fill(egui::Color32::from_white_alpha(18))
                                            .stroke(egui::Stroke::new(
                                                1.0,
                                                egui::Color32::from_white_alpha(36),
                                            ))
                                            .corner_radius(8.0)
                                            .min_size(egui::vec2(16.0, 16.0));
                                            ui.add(help_btn).on_hover_ui(paint_shortcuts_tooltip);
                                        }
                                        ui.label(
                                            egui::RichText::new(compact_time_str)
                                                .color(egui::Color32::WHITE)
                                                .monospace()
                                                .size(10.0),
                                        );
                                    },
                                );
                            });
                            return;
                        }

                        // Standard 2-row video-player layout: interactive seek track above
                        // transport buttons.
                        let hit_h = if tight_two_row { 16.0 } else { 18.0 };
                        paint_seek_track(ui, text, scrub, now, width, hit_h, &mut control);

                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            let pp_hover = if text.paused {
                                crate::text::Text::ViewerBarPlayHover.get()
                            } else {
                                crate::text::Text::ViewerBarPauseHover.get()
                            };
                            if play_pause_button(ui, text.paused)
                                .on_hover_text(pp_hover)
                                .clicked()
                            {
                                control = Some(Control::PlayPause);
                            }
                            if bar_button(ui, crate::text::Text::ViewerBarStepBack.get(), false)
                                .on_hover_text(crate::text::Text::ViewerBarStepBackHover.get())
                                .clicked()
                            {
                                control = Some(Control::Back);
                            }
                            if bar_button(ui, crate::text::Text::ViewerBarStepForward.get(), false)
                                .on_hover_text(crate::text::Text::ViewerBarStepForwardHover.get())
                                .clicked()
                            {
                                control = Some(Control::Step);
                            }
                            if bar_button(ui, text.speed.short_label(), text.speed != Speed::Normal)
                                .on_hover_text(crate::text::Text::ViewerBarSpeedHover.get())
                                .clicked()
                            {
                                control = Some(Control::Speed(text.speed.cycle()));
                            }
                            if text.has_panel
                                && bar_button(ui, crate::text::Text::ViewerBarStats.get(), false)
                                    .on_hover_text(crate::text::Text::ViewerBarStatsHover.get())
                                    .clicked()
                            {
                                control = Some(Control::Stats);
                            }

                            ui.add_space(4.0);
                            ui.label(
                                egui::RichText::new(&text.status)
                                    .color(egui::Color32::from_gray(235))
                                    .small()
                                    .strong(),
                            );

                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = 8.0;
                                    let help_btn = egui::Button::new(
                                        egui::RichText::new("?")
                                            .color(egui::Color32::from_gray(215))
                                            .small()
                                            .strong(),
                                    )
                                    .fill(egui::Color32::from_white_alpha(18))
                                    .stroke(egui::Stroke::new(
                                        1.0,
                                        egui::Color32::from_white_alpha(36),
                                    ))
                                    .corner_radius(11.0)
                                    .min_size(egui::vec2(22.0, 22.0));
                                    ui.add(help_btn).on_hover_ui(paint_shortcuts_tooltip);

                                    ui.label(
                                        egui::RichText::new(shown_time)
                                            .color(egui::Color32::WHITE)
                                            .monospace()
                                            .small(),
                                    );
                                },
                            );
                        });
                    });
            });
        area_rect = Some(resp.response.rect);
    });
    (area_rect, control, out)
}

/// Test convenience wrapper around [`overlay`] that paints only the interactive replay bar.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn bar(
    painter: &mut crate::ui::Painter,
    gpu: &crate::present::Gpu,
    text: &BarText,
    bar_input: &mut BarInput,
    scrub: &mut ScrubState,
    now: Instant,
    view: &wgpu::TextureView,
    w: u32,
    h: u32,
    scale: f32,
) -> BarOutput {
    let out = overlay(
        painter,
        gpu,
        Some(text),
        &[],
        0.0,
        bar_input,
        scrub,
        now,
        view,
        w,
        h,
        scale,
    );
    BarOutput {
        rect: out.bar_rect.unwrap_or(crate::cursor::Rect {
            min_x: 0.0,
            min_y: 0.0,
            max_x: 0.0,
            max_y: 0.0,
        }),
    }
}

/// Paints the combined replay overlay (in-game player name plates and/or the interactive replay
/// seek bar) in a single egui pass over a frame `w` by `h`.
#[allow(clippy::too_many_arguments)]
pub fn overlay(
    painter: &mut crate::ui::Painter,
    gpu: &crate::present::Gpu,
    bar: Option<&BarText>,
    name_plates: &[PlayerNamePlate],
    name_alpha: f32,
    bar_input: &mut BarInput,
    scrub: &mut ScrubState,
    now: Instant,
    view: &wgpu::TextureView,
    w: u32,
    h: u32,
    scale: f32,
) -> OverlayOutput {
    painter.sync_fonts();
    let (mut input, ppp) = crate::present::overlay_input(&painter.ctx, w, h, scale);
    if bar.is_some() {
        let (events, time) = bar_input.drain_for_egui(ppp, now);
        input.events = events;
        input.time = Some(time);
    }
    let pic = crate::present::picture(w, h);
    let pic_rect = egui::Rect::from_min_size(
        egui::pos2(pic[0] / ppp, pic[1] / ppp),
        egui::vec2(pic[2] / ppp, pic[3] / ppp),
    );
    let (area_rect, control, out) = overlay_ui(
        &painter.ctx,
        input,
        bar,
        name_plates,
        name_alpha,
        pic_rect,
        scrub,
        now,
    );
    let egui_repaint = out
        .viewport_output
        .get(&egui::ViewportId::ROOT)
        .map(|v| v.repaint_delay)
        .filter(|d| *d < Duration::from_secs(60));
    let font_repaint = painter.finish_overlay_fonts(&out.shapes);
    let repaint_after = match (egui_repaint, font_repaint) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    let out_ppp = out.pixels_per_point;
    let submission = painter.paint(gpu, out, view, w, h);
    OverlayOutput {
        bar_rect: area_rect.map(|r| crate::cursor::Rect {
            min_x: r.min.x * out_ppp,
            min_y: r.min.y * out_ppp,
            max_x: r.max.x * out_ppp,
            max_y: r.max.y * out_ppp,
        }),
        control,
        repaint_after,
        submission,
    }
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
            id: crate::session::next_session_id(),
            scene_gen: 0,
            run: dummy(),
            dol: std::sync::Arc::from([]),
            replay: Some(std::sync::Arc::new(replay)),
            ended: false,
            sound: None,
            online_saved_mixer: None,
            length: None,
            console: None,
            fp: melee_sim::gekko_fp::FpMode::Hardware,
            cli,
            cli_read: None,
            modified_disc: false,
            replay_code_warning: None,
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

    #[test]
    fn speed_cycles_and_short_labels_match_bar_order() {
        assert_eq!(Speed::Half.cycle(), Speed::Normal);
        assert_eq!(Speed::Normal.cycle(), Speed::Double);
        assert_eq!(Speed::Double.cycle(), Speed::Fast);
        assert_eq!(Speed::Fast.cycle(), Speed::Half);
        assert_eq!(Speed::Half.short_label(), "0.5x");
        assert_eq!(Speed::Normal.short_label(), "1x");
        assert_eq!(Speed::Double.short_label(), "2x");
        assert_eq!(Speed::Fast.short_label(), "Fast");
    }

    #[test]
    fn scrub_state_handles_click_drag_settle_release_and_cancel() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);

        // Single click seeks immediately on press and does not duplicate on release.
        let mut s = ScrubState::default();
        assert!(!s.is_dragging());
        assert_eq!(s.preview_tick(), None);
        assert_eq!(s.settle_deadline(), None);
        assert_eq!(s.on_press(500, t0), Some(500));
        assert!(s.is_dragging());
        assert_eq!(s.preview_tick(), Some(500));
        assert_eq!(s.settle_deadline(), None);
        assert_eq!(s.poll_settle(ms(300)), None);
        assert_eq!(s.on_release(), None);
        assert!(!s.is_dragging());
        assert_eq!(s.preview_tick(), None);

        // Fast drag previews without emitting seeks, commits once after 200 ms settle, then a
        // release at the same tick emits nothing.
        assert_eq!(s.on_press(200, ms(0)), Some(200));
        s.on_drag(400, ms(16));
        s.on_drag(650, ms(32));
        s.on_drag(900, ms(48));
        assert_eq!(s.preview_tick(), Some(900));
        assert_eq!(s.settle_deadline(), Some(ms(48) + SCRUB_SETTLE));
        assert_eq!(s.poll_settle(ms(247)), None);
        assert_eq!(s.poll_settle(ms(248)), Some(900));
        // Settled tick is committed once; further polls or release at 900 do not repeat it.
        assert_eq!(s.settle_deadline(), None);
        assert_eq!(s.poll_settle(ms(500)), None);
        assert_eq!(s.on_release(), None);
        assert!(!s.is_dragging());

        // Dragging further after a settle and releasing before 200 ms commits the final tick on
        // release.
        assert_eq!(s.on_press(100, ms(1000)), Some(100));
        s.on_drag(300, ms(1020));
        assert_eq!(s.poll_settle(ms(1220)), Some(300));
        s.on_drag(777, ms(1250));
        assert_eq!(s.preview_tick(), Some(777));
        assert_eq!(s.on_release(), Some(777));
        assert!(!s.is_dragging());

        // Cancel clears drag, preview, and settle deadline without emitting a seek.
        assert_eq!(s.on_press(100, ms(2000)), Some(100));
        s.on_drag(888, ms(2050));
        assert!(s.is_dragging());
        assert!(s.settle_deadline().is_some());
        s.cancel();
        assert!(!s.is_dragging());
        assert_eq!(s.preview_tick(), None);
        assert_eq!(s.settle_deadline(), None);
        assert_eq!(s.poll_settle(ms(3000)), None);
        assert_eq!(s.on_release(), None);
    }

    #[test]
    fn bar_shows_pins_while_hovered_or_scrubbing_and_fades_after_timeout() {
        let s = dummy_session(bench_replay("fox-fox-fd.slp"), None);
        let mut v = Viewer::new(&s).expect("viewer");
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);

        // Hidden by default while playing at normal speed.
        assert!(!v.bar_shows(t0));

        // Pointer movement wakes the bar for BAR_SHOWS (3 s), then it fades out.
        v.show_bar_at(t0);
        assert!(v.bar_shows(ms(2999)));
        assert!(!v.bar_shows(ms(3000)));

        // Hovering over the bar pins it open indefinitely, even past 3 s.
        v.set_bar_hovered(true, ms(4000));
        assert!(v.bar_shows(ms(4000)));
        assert!(v.bar_shows(ms(60_000)));

        // Moving off the bar starts a fresh 3 s fade timer.
        v.set_bar_hovered(false, ms(60_000));
        assert!(v.bar_shows(ms(62_999)));
        assert!(!v.bar_shows(ms(63_000)));

        // Dragging/scrubbing pins the bar open even if not hovering over the bar.
        let _ = v.scrub.on_press(500, ms(70_000));
        assert!(v.bar_shows(ms(120_000)));
        v.cancel_scrub();
        assert!(!v.bar_shows(ms(120_000)));
    }

    #[test]
    fn canvas_click_guard_is_deterministic_without_focus_timers() {
        let mut g = CanvasClickGuard::new(true);
        // Setting disabled: never toggles.
        assert!(!g.on_left_press(false, false));
        // Clicking on the visible bar: never toggles canvas pause.
        assert!(!g.on_left_press(true, true));
        // Focused click outside bar (or bar hidden): toggles.
        assert!(g.on_left_press(true, false));

        // Case 1: Unfocused press arrives BEFORE Focused(true).
        // The unfocused press is absorbed, and the paired Focused(true) does NOT suppress the
        // next deliberate click.
        g.on_focus(false);
        assert!(!g.on_left_press(true, false));
        g.on_focus(true);
        assert!(
            g.on_left_press(true, false),
            "deliberate click after already-absorbed unfocused press must toggle"
        );

        // Case 2: Focused(true) arrives BEFORE MouseInput(Pressed) (even arbitrarily late, e.g. >500ms).
        // First ambiguous click is absorbed; deliberate second click toggles immediately.
        g.on_focus(false);
        g.on_focus(true);
        assert!(
            !g.on_left_press(true, false),
            "first ambiguous click after focus gain must not toggle pause"
        );
        assert!(
            g.on_left_press(true, false),
            "deliberate second click after absorbed focus click must toggle"
        );

        // Case 3: Alt+Tab in (Focused(true)) followed by a real keyboard press clears suppression
        // so the next deliberate click toggles pause immediately.
        g.on_focus(false);
        g.on_key_input(false); // ignored while unfocused
        g.on_focus(true);
        g.on_key_input(false);
        assert!(
            g.on_left_press(true, false),
            "click after Alt+Tab + key press must toggle pause"
        );

        // Case 4: Focusing click lands on the interactive bar -> next canvas click toggles.
        g.on_focus(false);
        g.on_focus(true);
        g.on_bar_press();
        assert!(g.on_left_press(true, false));
    }

    #[test]
    fn canvas_click_guard_ignores_synthetic_key_press_after_focus_gain() {
        let mut g = CanvasClickGuard::new(false);
        // Exact X11 focus-in sequence: unfocused -> Focused(true) -> synthetic key press
        // (is_synthetic = true) -> activating left mouse press (must still be suppressed!) ->
        // real key press (is_synthetic = false) -> deliberate left mouse press (allowed!).
        g.on_focus(true);
        g.on_key_input(true);
        assert!(
            !g.on_left_press(true, false),
            "synthetic key press on focus gain must not clear focus-click suppression"
        );
        g.on_key_input(false);
        assert!(
            g.on_left_press(true, false),
            "deliberate click after real key press must toggle pause"
        );

        // Also verify a real key press clears suppression directly without a prior absorbed click.
        g.on_focus(false);
        g.on_focus(true);
        g.on_key_input(true);
        g.on_key_input(false);
        assert!(
            g.on_left_press(true, false),
            "real key press after synthetic key press must clear suppression"
        );
    }

    #[test]
    fn stock_marker_summaries_and_interactive_bar_controls() {
        let ko = StockMarker {
            fraction: 0.5,
            port: 0,
            frame: 1200,
            percent: 70.4,
            kill_move_name: Some("Neutral Air"),
            self_destruct: false,
            elapsed_secs: 22,
        };
        assert_eq!(ko.summary(), "P1 Neutral Air \u{00b7} 70%");
        let sd = StockMarker {
            fraction: 0.75,
            port: 1,
            frame: 2400,
            percent: 10.2,
            kill_move_name: None,
            self_destruct: true,
            elapsed_secs: 42,
        };
        assert_eq!(sd.summary(), "P2 SD \u{00b7} 10%");
        let generic = StockMarker {
            kill_move_name: None,
            self_destruct: false,
            ..ko
        };
        assert_eq!(generic.summary(), "P1 KO \u{00b7} 70%");

        // Tick <-> fraction helpers stay within bounds and round-trip endpoints.
        assert_eq!(tick_at_fraction(1000, 0.0), 1);
        assert_eq!(tick_at_fraction(1000, 1.0), 1000);
        assert_eq!(tick_at_fraction(1, 0.5), 1);
        assert!((fraction_of_tick(1, 1000) - 0.0).abs() < 1e-6);
        assert!((fraction_of_tick(1000, 1000) - 1.0).abs() < 1e-6);

        // Headless egui interaction check: clicking the seek track commits a seek immediately and
        // dragging updates preview without firing per-pixel seeks until release.
        let ctx = crate::ui::context();
        let text = BarText {
            status: "Paused".into(),
            time: "0:05 (frame 177) / 0:20".into(),
            progress: 0.25,
            meter: None,
            markers: vec![ko, sd],
            position: Position {
                tick: 300,
                frame: 177,
                offset: 124,
                end: 1200,
                first: -123,
                last: 1076,
            },
            paused: true,
            speed: Speed::Normal,
            has_panel: true,
        };
        let mut scrub = ScrubState::default();
        let t0 = Instant::now();
        let make_input = |events: Vec<egui::Event>, secs: f64| {
            let (mut inp, _) = crate::present::overlay_input(&ctx, 1920, 1080, 1.0);
            inp.events = events;
            inp.time = Some(secs);
            inp
        };
        // Settle anchored Area layout over two warm-up frames.
        let _ = bar_ui(&ctx, make_input(Vec::new(), 0.0), &text, &mut scrub, t0);
        let (area, _, _) = bar_ui(&ctx, make_input(Vec::new(), 0.016), &text, &mut scrub, t0);

        // Press near the midpoint of the seek track (top of the bar inside inner margin).
        let track_y = area.top() + 8.0 + 9.0;
        let mid_x = area.center().x;
        let (_, ctrl, _) = bar_ui(
            &ctx,
            make_input(
                vec![
                    egui::Event::PointerMoved(egui::pos2(mid_x, track_y)),
                    egui::Event::PointerButton {
                        pos: egui::pos2(mid_x, track_y),
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                0.032,
            ),
            &text,
            &mut scrub,
            t0 + Duration::from_millis(32),
        );
        let Some(Control::SeekTo(pressed_tick)) = ctrl else {
            panic!("expected immediate SeekTo on track press, got {ctrl:?}");
        };
        assert!(
            (550..=650).contains(&pressed_tick),
            "pressed_tick={pressed_tick}"
        );
        assert!(scrub.is_dragging());

        // Drag to 75% across the bar: preview updates smoothly without firing a seek.
        let drag_x = area.left() + area.width() * 0.75;
        let (_, ctrl, _) = bar_ui(
            &ctx,
            make_input(
                vec![egui::Event::PointerMoved(egui::pos2(drag_x, track_y))],
                0.048,
            ),
            &text,
            &mut scrub,
            t0 + Duration::from_millis(48),
        );
        assert_eq!(ctrl, None, "dragging must not emit per-pixel seeks");
        let preview = scrub.preview_tick().expect("preview tick while dragging");
        assert!(
            preview > pressed_tick + 200,
            "preview={preview} vs {pressed_tick}"
        );

        // Release commits the dragged tick once and clears drag state.
        let (_, ctrl, _) = bar_ui(
            &ctx,
            make_input(
                vec![egui::Event::PointerButton {
                    pos: egui::pos2(drag_x, track_y),
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                0.064,
            ),
            &text,
            &mut scrub,
            t0 + Duration::from_millis(64),
        );
        assert_eq!(ctrl, Some(Control::SeekTo(preview)));
        assert!(!scrub.is_dragging());

        // Clicking Play/Pause button (leftmost button on row 2) emits Control::PlayPause.
        let btn_y = area.bottom() - 8.0 - 11.0;
        let pp_x = area.left() + 12.0 + 14.0;
        let (_, ctrl, _) = bar_ui(
            &ctx,
            make_input(
                vec![
                    egui::Event::PointerMoved(egui::pos2(pp_x, btn_y)),
                    egui::Event::PointerButton {
                        pos: egui::pos2(pp_x, btn_y),
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                    egui::Event::PointerButton {
                        pos: egui::pos2(pp_x, btn_y),
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                0.100,
            ),
            &text,
            &mut scrub,
            t0 + Duration::from_millis(100),
        );
        assert_eq!(ctrl, Some(Control::PlayPause));
    }

    #[test]
    fn bar_input_deduplicates_moves_and_cancelled_scrub_never_restarts_on_reentry() {
        // Deduplication & coalescing: repeated identical or consecutive moves stay bounded.
        let mut bi = BarInput::default();
        bi.on_cursor_moved(100.0, 200.0);
        bi.on_cursor_moved(100.0, 200.0);
        for i in 0..50 {
            bi.on_cursor_moved(100.0 + i as f32, 200.0);
        }
        let t0 = Instant::now();
        let (drained, _) = bi.drain_for_egui(1.0, t0);
        assert_eq!(drained.len(), 1, "consecutive moves must coalesce into one");

        // End-to-end C-F7 regression: press on track -> paint -> CursorLeft (cancel) -> release
        // outside -> re-enter -> move (must NOT restart scrub until a fresh press).
        let ctx = crate::ui::context();
        let text = BarText {
            status: "Paused".into(),
            time: "0:05 (frame 177) / 0:20".into(),
            progress: 0.25,
            meter: None,
            markers: Vec::new(),
            position: Position {
                tick: 300,
                frame: 177,
                offset: 124,
                end: 1200,
                first: -123,
                last: 1076,
            },
            paused: true,
            speed: Speed::Normal,
            has_panel: true,
        };
        let mut scrub = ScrubState::default();
        let mut bar_input = BarInput::default();
        let paint = |bar_input: &mut BarInput, scrub: &mut ScrubState, ms: u64| {
            let now = t0 + Duration::from_millis(ms);
            let (mut inp, ppp) = crate::present::overlay_input(&ctx, 1920, 1080, 1.0);
            let (events, secs) = bar_input.drain_for_egui(ppp, now);
            inp.events = events;
            inp.time = Some(secs);
            bar_ui(&ctx, inp, &text, scrub, now)
        };

        // Warm up layout.
        let _ = paint(&mut bar_input, &mut scrub, 0);
        let (area, _, out) = paint(&mut bar_input, &mut scrub, 16);
        let ppp = out.pixels_per_point;
        let track_y = (area.top() + 8.0 + 9.0) * ppp;
        let mid_x = area.center().x * ppp;

        // 1. Press on track -> starts scrub and seeks immediately.
        bar_input.on_cursor_moved(mid_x, track_y);
        bar_input.on_left_button(true);
        let (_, ctrl, _) = paint(&mut bar_input, &mut scrub, 32);
        assert!(matches!(ctrl, Some(Control::SeekTo(_))));
        assert!(scrub.is_dragging());

        // 2. Cursor leaves window while button is held -> cancels scrub and synthesizes release.
        bar_input.on_cursor_left();
        scrub.cancel();
        let (_, ctrl, _) = paint(&mut bar_input, &mut scrub, 48);
        assert_eq!(ctrl, None);
        assert!(!scrub.is_dragging());

        // 3. Release outside (even if OS drops or delivers it while pointer_px is None).
        bar_input.on_left_button(false);
        let (_, ctrl, _) = paint(&mut bar_input, &mut scrub, 64);
        assert_eq!(ctrl, None);

        // 4. Re-enter and move across the track WITHOUT pressing -> must NOT restart scrub.
        let drag_x = (area.left() + area.width() * 0.75) * ppp;
        bar_input.on_cursor_moved(drag_x, track_y);
        let (_, ctrl, _) = paint(&mut bar_input, &mut scrub, 80);
        assert_eq!(
            ctrl, None,
            "re-entry move must not restart a cancelled scrub"
        );
        assert!(!scrub.is_dragging());

        bar_input.on_cursor_moved(drag_x + 40.0 * ppp, track_y);
        let (_, ctrl, _) = paint(&mut bar_input, &mut scrub, 96);
        assert_eq!(ctrl, None);
        assert!(!scrub.is_dragging());

        // 5. Fresh press on track -> starts a new scrub normally.
        bar_input.on_left_button(true);
        let (_, ctrl, _) = paint(&mut bar_input, &mut scrub, 112);
        assert!(matches!(ctrl, Some(Control::SeekTo(_))));
        assert!(scrub.is_dragging());
    }

    #[test]
    fn bar_stats_button_emits_stats_distinct_from_controller_start_settings() {
        // Controller Start emits Control::Settings (preserving last tab).
        let mut pads = Pads::default();
        let mut p = [PadStatus {
            err: ERR_NO_CONTROLLER,
            ..PadStatus::default()
        }; 4];
        p[0] = PadStatus {
            button: BUTTON_START,
            ..PadStatus::default()
        };
        assert_eq!(pads.read(&p, Instant::now()), vec![Control::Settings]);

        // Bar Stats button emits Control::Stats (opening Recordings / Match Stats).
        let ctx = crate::ui::context();
        let text = BarText {
            status: "Paused".into(),
            time: "0:05 (frame 177) / 0:20".into(),
            progress: 0.25,
            meter: None,
            markers: Vec::new(),
            position: Position {
                tick: 300,
                frame: 177,
                offset: 124,
                end: 1200,
                first: -123,
                last: 1076,
            },
            paused: true,
            speed: Speed::Normal,
            has_panel: true,
        };
        let mut scrub = ScrubState::default();
        let t0 = Instant::now();
        let make_input = |events: Vec<egui::Event>, secs: f64| {
            let (mut inp, _) = crate::present::overlay_input(&ctx, 1920, 1080, 1.0);
            inp.events = events;
            inp.time = Some(secs);
            inp
        };
        let _ = bar_ui(&ctx, make_input(Vec::new(), 0.0), &text, &mut scrub, t0);
        let (area, _, _) = bar_ui(&ctx, make_input(Vec::new(), 0.016), &text, &mut scrub, t0);

        // Scan across row 2 buttons to find and click the Stats button reliably.
        let btn_y = area.bottom() - 8.0 - 11.0;
        let mut saw_stats = false;
        let mut step = 0usize;
        let mut x = area.left() + 14.0;
        while x < area.left() + 260.0 {
            let secs = 0.05 + step as f64 * 0.02;
            let (_, ctrl, _) = bar_ui(
                &ctx,
                make_input(
                    vec![
                        egui::Event::PointerMoved(egui::pos2(x, btn_y)),
                        egui::Event::PointerButton {
                            pos: egui::pos2(x, btn_y),
                            button: egui::PointerButton::Primary,
                            pressed: true,
                            modifiers: egui::Modifiers::NONE,
                        },
                        egui::Event::PointerButton {
                            pos: egui::pos2(x, btn_y),
                            button: egui::PointerButton::Primary,
                            pressed: false,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                    secs,
                ),
                &text,
                &mut scrub,
                t0 + Duration::from_millis(50 + step as u64 * 20),
            );
            if ctrl == Some(Control::Stats) {
                saw_stats = true;
                break;
            }
            assert_ne!(
                ctrl,
                Some(Control::Settings),
                "bar buttons must never emit Control::Settings"
            );
            x += 12.0;
            step += 1;
        }
        assert!(
            saw_stats,
            "clicking the bar's Stats button must emit Control::Stats"
        );
    }

    #[test]
    fn stationary_hover_over_help_and_track_settles_without_busy_spin() {
        let ctx = crate::ui::context();
        let text = BarText {
            status: "Paused".into(),
            time: "0:05 (frame 177) / 0:20".into(),
            progress: 0.25,
            meter: None,
            markers: Vec::new(),
            position: Position {
                tick: 300,
                frame: 177,
                offset: 124,
                end: 1200,
                first: -123,
                last: 1076,
            },
            paused: true,
            speed: Speed::Normal,
            has_panel: true,
        };
        let mut scrub = ScrubState::default();
        let t0 = Instant::now();
        let make_input = |events: Vec<egui::Event>, secs: f64| {
            let (mut inp, _) = crate::present::overlay_input(&ctx, 1920, 1080, 1.0);
            inp.events = events;
            inp.time = Some(secs);
            inp
        };
        let _ = bar_ui(&ctx, make_input(Vec::new(), 0.0), &text, &mut scrub, t0);
        let (area, _, _) = bar_ui(&ctx, make_input(Vec::new(), 0.016), &text, &mut scrub, t0);

        // Hover stationary over the `?` badge (rightmost button on row 2) and over the seek track.
        let targets = [
            (
                "help badge",
                area.right() - 12.0 - 11.0,
                area.bottom() - 8.0 - 11.0,
            ),
            ("seek track", area.center().x, area.top() + 8.0 + 9.0),
        ];
        let mut secs = 0.05;
        for (name, x, y) in targets {
            let _ = bar_ui(
                &ctx,
                make_input(vec![egui::Event::PointerMoved(egui::pos2(x, y))], secs),
                &text,
                &mut scrub,
                t0 + Duration::from_secs_f64(secs),
            );
            let mut settled = false;
            for _ in 0..16 {
                secs += 0.02;
                let (_, _, out) = bar_ui(
                    &ctx,
                    make_input(Vec::new(), secs),
                    &text,
                    &mut scrub,
                    t0 + Duration::from_secs_f64(secs),
                );
                let delay = out
                    .viewport_output
                    .get(&egui::ViewportId::ROOT)
                    .map_or(Duration::MAX, |v| v.repaint_delay);
                if delay >= Duration::from_secs(60) {
                    settled = true;
                    break;
                }
            }
            assert!(
                settled,
                "stationary hover over {name} must settle to idle without busy-spinning"
            );
        }
    }

    #[test]
    fn bar_cancel_on_cursor_left_or_focus_loss_never_clicks_transport_button() {
        let ctx = crate::ui::context();
        let text = BarText {
            status: "Paused".into(),
            time: "0:05 (frame 177) / 0:20".into(),
            progress: 0.25,
            meter: None,
            markers: Vec::new(),
            position: Position {
                tick: 300,
                frame: 177,
                offset: 124,
                end: 1200,
                first: -123,
                last: 1076,
            },
            paused: true,
            speed: Speed::Normal,
            has_panel: true,
        };
        let mut scrub = ScrubState::default();
        let mut bar_input = BarInput::default();
        let t0 = Instant::now();
        let paint = |bar_input: &mut BarInput, scrub: &mut ScrubState, ms: u64| {
            let now = t0 + Duration::from_millis(ms);
            let (mut inp, ppp) = crate::present::overlay_input(&ctx, 1920, 1080, 1.0);
            let (events, secs) = bar_input.drain_for_egui(ppp, now);
            inp.events = events;
            inp.time = Some(secs);
            bar_ui(&ctx, inp, &text, scrub, now)
        };

        let _ = paint(&mut bar_input, &mut scrub, 0);
        let (area, _, out) = paint(&mut bar_input, &mut scrub, 16);
        let ppp = out.pixels_per_point;
        let btn_y = (area.bottom() - 8.0 - 11.0) * ppp;
        let pp_x = (area.left() + 12.0 + 14.0) * ppp;

        // Case 1: Press Play/Pause -> paint -> CursorLeft -> paint must NOT emit PlayPause.
        bar_input.on_cursor_moved(pp_x, btn_y);
        bar_input.on_left_button(true);
        let (_, ctrl, _) = paint(&mut bar_input, &mut scrub, 32);
        assert_eq!(ctrl, None);
        bar_input.on_cursor_left();
        let (_, ctrl, _) = paint(&mut bar_input, &mut scrub, 48);
        assert_eq!(
            ctrl, None,
            "on_cursor_left while holding Play/Pause must not trigger PlayPause"
        );
        // Late OS release after CursorLeft must also do nothing.
        bar_input.on_left_button(false);
        let (_, ctrl, _) = paint(&mut bar_input, &mut scrub, 64);
        assert_eq!(ctrl, None);

        // Case 2: Press Play/Pause -> paint -> focus loss (clear) -> paint must NOT emit PlayPause.
        bar_input.on_cursor_moved(pp_x, btn_y);
        bar_input.on_left_button(true);
        let (_, ctrl, _) = paint(&mut bar_input, &mut scrub, 80);
        assert_eq!(ctrl, None);
        bar_input.clear();
        let (_, ctrl, _) = paint(&mut bar_input, &mut scrub, 96);
        assert_eq!(
            ctrl, None,
            "clear() on focus loss while holding Play/Pause must not trigger PlayPause"
        );

        // Subsequent fresh press & release on Play/Pause works normally.
        bar_input.on_cursor_moved(pp_x, btn_y);
        bar_input.on_left_button(true);
        let (_, ctrl, _) = paint(&mut bar_input, &mut scrub, 112);
        assert_eq!(ctrl, None);
        bar_input.on_left_button(false);
        let (_, ctrl, _) = paint(&mut bar_input, &mut scrub, 128);
        assert_eq!(
            ctrl,
            Some(Control::PlayPause),
            "fresh Play/Pause click after cancellation must work normally"
        );
    }

    #[test]
    fn scrub_commit_uses_release_coordinates_not_later_move_in_same_batch() {
        let ctx = crate::ui::context();
        let text = BarText {
            status: "Paused".into(),
            time: "0:05 (frame 177) / 0:20".into(),
            progress: 0.25,
            meter: None,
            markers: Vec::new(),
            position: Position {
                tick: 300,
                frame: 177,
                offset: 124,
                end: 1200,
                first: -123,
                last: 1076,
            },
            paused: true,
            speed: Speed::Normal,
            has_panel: true,
        };
        let mut scrub = ScrubState::default();
        let mut bar_input = BarInput::default();
        let t0 = Instant::now();
        let paint = |bar_input: &mut BarInput, scrub: &mut ScrubState, ms: u64| {
            let now = t0 + Duration::from_millis(ms);
            let (mut inp, ppp) = crate::present::overlay_input(&ctx, 1920, 1080, 1.0);
            let (events, secs) = bar_input.drain_for_egui(ppp, now);
            inp.events = events;
            inp.time = Some(secs);
            bar_ui(&ctx, inp, &text, scrub, now)
        };

        let _ = paint(&mut bar_input, &mut scrub, 0);
        let (area, _, out) = paint(&mut bar_input, &mut scrub, 16);
        let ppp = out.pixels_per_point;
        let track_left = area.left() + 12.0;
        let track_width = area.width() - 24.0;
        let track_y = (area.top() + 8.0 + 9.0) * ppp;
        let start_x = (track_left + track_width * 0.20) * ppp;
        let pos_a_x = (track_left + track_width * 0.45) * ppp;
        let pos_b_x = (track_left + track_width * 0.90) * ppp;
        let tick_b = tick_at_fraction(text.position.end, 0.90);

        // Baseline: single press+release at A measures the exact tick `hit_rect` maps A to.
        bar_input.on_cursor_moved(pos_a_x, track_y);
        bar_input.on_left_button(true);
        let (_, ctrl, _) = paint(&mut bar_input, &mut scrub, 24);
        let Some(Control::SeekTo(exact_a)) = ctrl else {
            panic!("expected SeekTo at A, got {ctrl:?}");
        };
        assert!((535..=545).contains(&exact_a), "exact_a={exact_a}");
        bar_input.on_left_button(false);
        let (_, ctrl, _) = paint(&mut bar_input, &mut scrub, 28);
        assert_eq!(ctrl, None);

        // Press at 20% -> paint, then drag to A (45%) + release at A + move to B (90%) all in
        // the same frame before paint: commit must target exact_a, NOT B.
        bar_input.on_cursor_moved(start_x, track_y);
        bar_input.on_left_button(true);
        let (_, ctrl, _) = paint(&mut bar_input, &mut scrub, 32);
        assert!(matches!(ctrl, Some(Control::SeekTo(_))));
        assert!(scrub.is_dragging());

        bar_input.on_cursor_moved(pos_a_x, track_y);
        bar_input.on_left_button(false);
        bar_input.on_cursor_moved(pos_b_x, track_y);
        let (_, ctrl, _) = paint(&mut bar_input, &mut scrub, 48);
        assert_eq!(
            ctrl,
            Some(Control::SeekTo(exact_a)),
            "scrub commit must use release coordinate A ({exact_a}), not subsequent move B ({tick_b})"
        );
        assert!(!scrub.is_dragging());

        // Also test press(A) -> paint -> release(A) -> move(B) in the same batch: release at A
        // already matches the pressed tick, so no bogus SeekTo(B) may fire.
        bar_input.on_cursor_moved(pos_a_x, track_y);
        bar_input.on_left_button(true);
        let (_, ctrl, _) = paint(&mut bar_input, &mut scrub, 64);
        assert_eq!(ctrl, Some(Control::SeekTo(exact_a)));
        bar_input.on_left_button(false);
        bar_input.on_cursor_moved(pos_b_x, track_y);
        let (_, ctrl, _) = paint(&mut bar_input, &mut scrub, 80);
        assert_eq!(
            ctrl, None,
            "releasing at press coordinate A followed by move(B) must not jump to B"
        );
        assert!(!scrub.is_dragging());
    }

    #[test]
    fn clipped_replay_filters_stock_markers_to_seekable_interval() {
        let s = dummy_session(bench_replay("fox-fox-fd.slp"), None);
        let mut v = Viewer::new(&s).expect("viewer");

        // Replace stats stock losses with known frames before, inside, and past the clipped range.
        let mut stats = (*v.stats.clone().expect("match stats")).clone();
        stats.stock_losses = vec![
            melee_slippi::stats::StockLoss {
                frame: 50,
                victim_port: 0,
                killer_port: Some(1),
                stocks_left: 3,
                percent: 90.0,
                kill_move_id: Some(14),
                self_destruct: false,
            },
            melee_slippi::stats::StockLoss {
                frame: 200,
                victim_port: 1,
                killer_port: Some(0),
                stocks_left: 3,
                percent: 110.0,
                kill_move_id: Some(11),
                self_destruct: false,
            },
            melee_slippi::stats::StockLoss {
                frame: 400,
                victim_port: 0,
                killer_port: Some(1),
                stocks_left: 2,
                percent: 120.0,
                kill_move_id: Some(15),
                self_destruct: false,
            },
            melee_slippi::stats::StockLoss {
                frame: 800,
                victim_port: 1,
                killer_port: Some(0),
                stocks_left: 2,
                percent: 130.0,
                kill_move_id: Some(16),
                self_destruct: false,
            },
        ];
        v.stats = Some(std::sync::Arc::new(stats));

        // Clip seekable interval to [100, 500].
        v.first = 100;
        v.last = 500;
        v.clip_end = Some(500);
        v.offset = 1 - i64::from(v.first);

        let bar = v.bar_text(1);
        let frames: Vec<i32> = bar.markers.iter().map(|m| m.frame).collect();
        assert_eq!(
            frames,
            vec![200, 400],
            "markers outside [first, last] must be excluded"
        );
        let pos = v.position(1);
        for m in &bar.markers {
            assert!(
                (m.fraction - pos.frame_fraction(m.frame)).abs() < 1e-6,
                "in-range marker at frame {} must keep exact fraction",
                m.frame
            );
        }
        // Full-match stats remain untouched for the Replays/Stats panel.
        assert_eq!(v.stats.as_ref().unwrap().stock_losses.len(), 4);

        // Degenerate clip ending before `first` emits zero markers.
        v.clip_end = Some(50);
        assert!(v.bar_text(1).markers.is_empty());
    }

    #[test]
    fn repeated_cancellations_before_paint_preserve_release_for_egui() {
        let ctx = crate::ui::context();
        let text = BarText {
            status: "Paused".into(),
            time: "0:05 (frame 177) / 0:20".into(),
            progress: 0.25,
            meter: None,
            markers: Vec::new(),
            position: Position {
                tick: 300,
                frame: 177,
                offset: 124,
                end: 1200,
                first: -123,
                last: 1076,
            },
            paused: true,
            speed: Speed::Normal,
            has_panel: true,
        };
        let mut scrub = ScrubState::default();
        let mut bar_input = BarInput::default();
        let t0 = Instant::now();
        let paint = |bar_input: &mut BarInput, scrub: &mut ScrubState, ms: u64| {
            let now = t0 + Duration::from_millis(ms);
            let (mut inp, ppp) = crate::present::overlay_input(&ctx, 1920, 1080, 1.0);
            let (events, secs) = bar_input.drain_for_egui(ppp, now);
            inp.events = events;
            inp.time = Some(secs);
            bar_ui(&ctx, inp, &text, scrub, now)
        };

        let _ = paint(&mut bar_input, &mut scrub, 0);
        let (area, _, out) = paint(&mut bar_input, &mut scrub, 16);
        let ppp = out.pixels_per_point;
        let btn_y = (area.bottom() - 8.0 - 11.0) * ppp;
        let pp_x = (area.left() + 12.0 + 14.0) * ppp;
        let track_y = (area.top() + 8.0 + 9.0) * ppp;
        let mid_x = area.center().x * ppp;

        // Case 1: Press Play/Pause -> paint -> on_cursor_left() -> clear() (focus loss before
        // paint) -> paint must still deliver the off-canvas release so egui clears primary_down
        // without triggering PlayPause.
        bar_input.on_cursor_moved(pp_x, btn_y);
        bar_input.on_left_button(true);
        let (_, ctrl, _) = paint(&mut bar_input, &mut scrub, 32);
        assert_eq!(ctrl, None);
        assert!(ctx.input(|i| i.pointer.primary_down()));

        bar_input.on_cursor_left();
        bar_input.clear();
        let (_, ctrl, _) = paint(&mut bar_input, &mut scrub, 48);
        assert_eq!(
            ctrl, None,
            "on_cursor_left followed by clear() before paint must not click Play/Pause"
        );
        assert!(
            ctx.input(|i| !i.pointer.primary_down()),
            "egui must observe primary_down == false after repeated cancellations before paint"
        );

        // Case 2: Press seek track -> paint -> on_cursor_left() -> repeated clear() calls before
        // paint -> paint -> re-enter move must clear primary_down and never restart a scrub.
        bar_input.on_cursor_moved(mid_x, track_y);
        bar_input.on_left_button(true);
        let (_, ctrl, _) = paint(&mut bar_input, &mut scrub, 64);
        assert!(matches!(ctrl, Some(Control::SeekTo(_))));
        assert!(scrub.is_dragging());
        assert!(ctx.input(|i| i.pointer.primary_down()));

        bar_input.on_cursor_left();
        scrub.cancel();
        bar_input.clear();
        bar_input.clear();
        let (_, ctrl, _) = paint(&mut bar_input, &mut scrub, 80);
        assert_eq!(ctrl, None);
        assert!(!scrub.is_dragging());
        assert!(
            ctx.input(|i| !i.pointer.primary_down()),
            "egui must observe primary_down == false after repeated clears during scrub cancel"
        );

        let drag_x = (area.left() + area.width() * 0.75) * ppp;
        bar_input.on_cursor_moved(drag_x, track_y);
        let (_, ctrl, _) = paint(&mut bar_input, &mut scrub, 96);
        assert_eq!(
            ctrl, None,
            "re-entry move after repeated pre-paint cancellations must not restart scrub"
        );
        assert!(!scrub.is_dragging());

        // Case 3: Press Play/Pause -> paint -> ordinary release -> clear() before paint -> paint
        // must still release egui's primary_down state without triggering PlayPause.
        bar_input.on_cursor_moved(pp_x, btn_y);
        bar_input.on_left_button(true);
        let (_, ctrl, _) = paint(&mut bar_input, &mut scrub, 112);
        assert_eq!(ctrl, None);
        assert!(ctx.input(|i| i.pointer.primary_down()));

        bar_input.on_left_button(false);
        bar_input.clear();
        let (_, ctrl, _) = paint(&mut bar_input, &mut scrub, 128);
        assert_eq!(
            ctrl, None,
            "ordinary release followed by clear() before paint must not click Play/Pause"
        );
        assert!(
            ctx.input(|i| !i.pointer.primary_down()),
            "egui must observe primary_down == false when clear() discards an ordinary release"
        );
    }

    #[test]
    fn same_batch_press_move_release_on_track_commits_at_release() {
        let ctx = crate::ui::context();
        let text = BarText {
            status: "Paused".into(),
            time: "0:05 (frame 177) / 0:20".into(),
            progress: 0.25,
            meter: None,
            markers: Vec::new(),
            position: Position {
                tick: 300,
                frame: 177,
                offset: 124,
                end: 1200,
                first: -123,
                last: 1076,
            },
            paused: true,
            speed: Speed::Normal,
            has_panel: true,
        };
        let mut scrub = ScrubState::default();
        let mut bar_input = BarInput::default();
        let t0 = Instant::now();
        let paint = |bar_input: &mut BarInput, scrub: &mut ScrubState, ms: u64| {
            let now = t0 + Duration::from_millis(ms);
            let (mut inp, ppp) = crate::present::overlay_input(&ctx, 1920, 1080, 1.0);
            let (events, secs) = bar_input.drain_for_egui(ppp, now);
            inp.events = events;
            inp.time = Some(secs);
            bar_ui(&ctx, inp, &text, scrub, now)
        };

        let _ = paint(&mut bar_input, &mut scrub, 0);
        let (area, _, out) = paint(&mut bar_input, &mut scrub, 16);
        let ppp = out.pixels_per_point;
        let track_left = area.left() + 12.0;
        let track_width = area.width() - 24.0;
        let track_y = (area.top() + 8.0 + 9.0) * ppp;
        let pos_a_x = (track_left + track_width * 0.20) * ppp;
        let pos_b_x = (track_left + track_width * 0.75) * ppp;

        // Baseline: single press at B measures the exact tick `hit_rect` maps B to.
        bar_input.on_cursor_moved(pos_b_x, track_y);
        bar_input.on_left_button(true);
        let (_, ctrl, _) = paint(&mut bar_input, &mut scrub, 24);
        let Some(Control::SeekTo(exact_b)) = ctrl else {
            panic!("expected baseline SeekTo at B, got {ctrl:?}");
        };
        assert!((895..=905).contains(&exact_b), "exact_b={exact_b}");
        bar_input.on_left_button(false);
        let (_, ctrl, _) = paint(&mut bar_input, &mut scrub, 28);
        assert_eq!(ctrl, None);
        assert!(!scrub.is_dragging());

        // Single paint batch: press(A) -> move(B, far past click slop) -> release(B) -> paint.
        bar_input.on_cursor_moved(pos_a_x, track_y);
        bar_input.on_left_button(true);
        bar_input.on_cursor_moved(pos_b_x, track_y);
        bar_input.on_left_button(false);
        let (_, ctrl, _) = paint(&mut bar_input, &mut scrub, 48);
        assert_eq!(
            ctrl,
            Some(Control::SeekTo(exact_b)),
            "same-batch press -> move -> release on track must commit at release position B"
        );
        assert!(!scrub.is_dragging());

        // Idle follow-up paint emits no extra seek.
        let (_, ctrl, _) = paint(&mut bar_input, &mut scrub, 64);
        assert_eq!(ctrl, None);

        // Cancelled same-batch gesture (press -> move -> CursorLeft) must NOT commit.
        bar_input.on_cursor_moved(pos_a_x, track_y);
        bar_input.on_left_button(true);
        bar_input.on_cursor_moved(pos_b_x, track_y);
        bar_input.on_cursor_left();
        let (_, ctrl, _) = paint(&mut bar_input, &mut scrub, 80);
        assert_eq!(ctrl, None);
        assert!(!scrub.is_dragging());

        // Press outside the track dragged onto the track and released in one batch must NOT seek.
        let outside_y = (area.top() - 40.0) * ppp;
        bar_input.on_cursor_moved(pos_a_x, outside_y);
        bar_input.on_left_button(true);
        bar_input.on_cursor_moved(pos_b_x, track_y);
        bar_input.on_left_button(false);
        let (_, ctrl, _) = paint(&mut bar_input, &mut scrub, 96);
        assert_eq!(ctrl, None);
        assert!(!scrub.is_dragging());
    }

    #[test]
    fn hud_projection_keeps_plates_centered_in_widescreen_middle() {
        use crate::present::Aspect;
        use melee_render::frame::GAME_ASPECT;
        use melee_sim::hsd::cobj;
        use melee_sim::hsd::display::CameraView;
        use melee_sim::mtx::Mtx34;

        // Perspective HUD camera centered at z = 60 looking at origin (standard Melee IfAll setup).
        let persp = CameraView {
            viewport: [0.0, 640.0, 0.0, 480.0],
            scissor: [0, 640, 0, 480],
            projection_type: cobj::PERSPECTIVE,
            projection: [45.0, GAME_ASPECT, 0.1, 1000.0],
            near: 0.1,
            far: 1000.0,
            view_mtx: Mtx34::translation(0.0, 0.0, -60.0),
        };
        let p = [10.0 + SLIPPI_NAME_PLATE_X_OFFSET, SLIPPI_NAME_PLATE_Y, 0.0];
        let (u_base, v_base) = project_hud_point(&persp, Aspect::GAME, p).expect("native proj");
        let (u_wide, v_wide) =
            project_hud_point(&persp, Aspect::wide(16.0 / 9.0), p).expect("16:9 proj");
        let (u_ultra, v_ultra) =
            project_hud_point(&persp, Aspect::wide(21.0 / 9.0), p).expect("21:9 proj");

        // Vertical position is invariant under widescreen widening; horizontal offset from center
        // shrinks by `GAME_ASPECT / shown_aspect` so the plate stays locked to the 73:60 HUD.
        assert!((v_base - v_wide).abs() < 1e-5);
        assert!((v_base - v_ultra).abs() < 1e-5);
        assert!(v_base > 0.85 && v_base < 1.0, "v_base={v_base}");
        let k16 = (16.0 / 9.0) / GAME_ASPECT;
        let k21 = (21.0 / 9.0) / GAME_ASPECT;
        assert!(((u_wide - 0.5) - (u_base - 0.5) / k16).abs() < 1e-4);
        assert!(((u_ultra - 0.5) - (u_base - 0.5) / k21).abs() < 1e-4);

        // Orthographic HUD camera obeys the same center-preserving widening rule.
        let ortho = CameraView {
            viewport: [0.0, 640.0, 0.0, 480.0],
            scissor: [0, 640, 0, 480],
            projection_type: cobj::ORTHO,
            projection: [26.0, -26.0, -31.633, 31.633],
            near: -100.0,
            far: 100.0,
            view_mtx: Mtx34::IDENTITY,
        };
        let (ou_base, ov_base) = project_hud_point(&ortho, Aspect::GAME, p).expect("ortho base");
        let (ou_wide, ov_wide) =
            project_hud_point(&ortho, Aspect::wide(16.0 / 9.0), p).expect("ortho wide");
        assert!((ov_base - ov_wide).abs() < 1e-5);
        assert!(((ou_wide - 0.5) - (ou_base - 0.5) / k16).abs() < 1e-4);
    }

    #[test]
    fn name_plate_fade_transitions_and_settles_without_spurious_repaints() {
        let t0 = Instant::now();
        let mut fade = NamePlateFade::new();

        // First sample snaps straight to target (no initial flash when starting paused with bar).
        let (a, r) = fade.advance(false, t0);
        assert_eq!(a, 0.0);
        assert_eq!(r, None);

        // Bar hides -> smoothly fades in toward 1.0 over NAME_PLATE_FADE_SECS.
        let (a1, r1) = fade.advance(true, t0 + Duration::from_millis(80));
        assert!(a1 > 0.3 && a1 < 0.7, "mid fade-in alpha={a1}");
        assert!(r1.is_some());

        // After full fade duration, settles at 1.0 with zero repaint delay.
        let (a2, r2) = fade.advance(true, t0 + Duration::from_millis(200));
        assert_eq!(a2, 1.0);
        assert_eq!(r2, None);

        // Bar appears -> fades back out smoothly and settles at 0.0.
        let (a3, r3) = fade.advance(false, t0 + Duration::from_millis(280));
        assert!(a3 > 0.3 && a3 < 0.7, "mid fade-out alpha={a3}");
        assert!(r3.is_some());
        let (a4, r4) = fade.advance(false, t0 + Duration::from_millis(450));
        assert_eq!(a4, 0.0);
        assert_eq!(r4, None);

        // Reset makes the next sample snap cleanly again.
        fade.reset();
        let (a5, r5) = fade.advance(true, t0 + Duration::from_millis(460));
        assert_eq!(a5, 1.0);
        assert_eq!(r5, None);
    }

    #[test]
    fn overlay_ui_paints_name_plates_without_seek_bar_and_hides_at_zero_alpha() {
        let ctx = egui::Context::default();
        let now = Instant::now();
        let mut scrub = ScrubState::default();
        let pic_rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1280.0, 720.0));
        let plates = vec![
            PlayerNamePlate {
                name: "Zain".to_owned(),
                u: 0.3,
                v: 0.94,
            },
            PlayerNamePlate {
                name: "VeryLongNetplayDisplayNamePlayer".to_owned(),
                u: 0.7,
                v: 0.94,
            },
        ];

        let run = |alpha: f32, scrub: &mut ScrubState| {
            let (input, _) = crate::present::overlay_input(&ctx, 1280, 720, 1.0);
            overlay_ui(&ctx, input, None, &plates, alpha, pic_rect, scrub, now)
        };

        let (bar_rect, ctrl, out_visible) = run(1.0, &mut scrub);
        assert!(bar_rect.is_none(), "no bar rect when seek bar is hidden");
        assert_eq!(ctrl, None);
        assert!(
            !out_visible.shapes.is_empty(),
            "visible name plates must emit egui shapes"
        );

        let (bar_rect2, ctrl2, out_hidden) = run(0.0, &mut scrub);
        assert!(bar_rect2.is_none());
        assert_eq!(ctrl2, None);
        assert!(
            out_hidden.shapes.is_empty(),
            "zero-alpha name plates must emit no shapes"
        );
    }

    #[test]
    fn name_plates_and_replay_bar_center_equidistantly_below_percent_hud() {
        let ctx = egui::Context::default();
        let now = Instant::now();
        let mut scrub = ScrubState::default();
        // Simulate 4K @ 150% DPI with `ui::ZOOM = 1.5` (logical screen 1706.7 x 960).
        let (w, h) = (3840u32, 2160u32);
        let scale = 1.5f32;
        ctx.options_mut(|o| o.zoom_factor = crate::ui::ZOOM);
        let (input, ppp) = crate::present::overlay_input(&ctx, w, h, scale);
        let screen = input.screen_rect.expect("screen rect");
        let pic_rect = screen;
        let hud_bottom = pic_rect.top() + HUD_PERCENT_BOTTOM_V * pic_rect.height();
        let expected_mid = 0.5 * (hud_bottom + screen.bottom());
        assert!((bottom_band_mid_y(pic_rect, screen.bottom()) - expected_mid).abs() < 1e-3);

        // Replay bar settles centered on `expected_mid` with equal gaps above and below.
        let text = BarText {
            position: Position {
                tick: 600,
                frame: 477,
                offset: 123,
                end: 1200,
                first: -123,
                last: 1077,
            },
            progress: 0.5,
            paused: true,
            speed: Speed::Normal,
            status: "Paused".to_owned(),
            time: "0:10 / 0:20".to_owned(),
            meter: None,
            markers: Vec::new(),
            has_panel: true,
        };
        let mut bar_rect = egui::Rect::NOTHING;
        for _ in 0..2 {
            let (inp, _) = crate::present::overlay_input(&ctx, w, h, scale);
            let (r, _, _) = overlay_ui(&ctx, inp, Some(&text), &[], 0.0, pic_rect, &mut scrub, now);
            bar_rect = r.expect("bar rect");
        }
        let top_gap = bar_rect.top() - hud_bottom;
        let bottom_gap = screen.bottom() - bar_rect.bottom();
        assert!(
            top_gap > 0.0 && bottom_gap > 0.0 && (top_gap - bottom_gap).abs() < 1.5,
            "replay bar must sit equidistantly below % HUD (top_gap={top_gap:.2}, bottom_gap={bottom_gap:.2}, ppp={ppp})"
        );

        // Name plates also center on `expected_mid` (verify emitted background rect bounds).
        let plates = vec![PlayerNamePlate {
            name: "Zain".to_owned(),
            u: 0.35,
            v: 0.99,
        }];
        let (inp, _) = crate::present::overlay_input(&ctx, w, h, scale);
        let (_, _, out) = overlay_ui(&ctx, inp, None, &plates, 1.0, pic_rect, &mut scrub, now);
        let plate_rect = out
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::epaint::Shape::Rect(r) => Some(r.rect),
                _ => None,
            })
            .expect("name plate rect");
        let p_top_gap = plate_rect.top() - hud_bottom;
        let p_bottom_gap = screen.bottom() - plate_rect.bottom();
        assert!(
            p_top_gap > 0.0 && p_bottom_gap > 0.0 && (p_top_gap - p_bottom_gap).abs() < 1.0,
            "name plate must sit equidistantly below % HUD (top_gap={p_top_gap:.2}, bottom_gap={p_bottom_gap:.2})"
        );
    }

    #[test]
    fn replay_bar_uses_compact_fallback_without_overlapping_hud_at_640x480() {
        let ctx = egui::Context::default();
        let now = Instant::now();
        let mut scrub = ScrubState::default();
        ctx.options_mut(|o| o.zoom_factor = crate::ui::ZOOM);
        let (w, h, scale) = (640u32, 480u32, 1.0f32);
        let (input, _) = crate::present::overlay_input(&ctx, w, h, scale);
        let screen = input.screen_rect.expect("screen rect");
        let hud_bottom = HUD_PERCENT_BOTTOM_V * screen.height();

        let text = BarText {
            position: Position {
                tick: 600,
                frame: 477,
                offset: 123,
                end: 1200,
                first: -123,
                last: 1077,
            },
            progress: 0.5,
            paused: true,
            speed: Speed::Normal,
            status: "Paused".to_owned(),
            time: "0:10 / 0:20".to_owned(),
            meter: None,
            markers: Vec::new(),
            has_panel: true,
        };
        let mut bar_rect = egui::Rect::NOTHING;
        let mut bar_out = egui::FullOutput::default();
        for _ in 0..2 {
            let (inp, _) = crate::present::overlay_input(&ctx, w, h, scale);
            let (r, _, out) = overlay_ui(&ctx, inp, Some(&text), &[], 0.0, screen, &mut scrub, now);
            bar_rect = r.expect("bar rect");
            bar_out = out;
        }
        assert!(
            bar_rect.top() >= hud_bottom - 0.5 && bar_rect.bottom() <= screen.bottom() + 0.5,
            "compact replay bar at 640x480 must stay below % HUD (hud_bottom={hud_bottom:.2}, bar={bar_rect:?}, screen={screen:?})"
        );
        // At 640x480 @ 1.0 (426.7 pt logical width), every transport button must render inline
        // inside `bar_rect` and register clicks gated through `bar_rect.contains(pos)` (matching
        // `App`'s `cursor.bar_hovered()` window-event filter).
        for (label, expected) in [
            (crate::text::Text::ViewerBarStepBack.get(), Control::Back),
            (crate::text::Text::ViewerBarStepForward.get(), Control::Step),
            (
                Speed::Normal.short_label(),
                Control::Speed(Speed::Normal.cycle()),
            ),
            (crate::text::Text::ViewerBarStats.get(), Control::Stats),
        ] {
            let btn_center = bar_out
                .shapes
                .iter()
                .find_map(|cs| match &cs.shape {
                    egui::epaint::Shape::Text(t) if t.galley.text() == label => {
                        Some(egui::Rect::from_min_size(t.pos, t.galley.size()).center())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("640x480 bar missing inline button {label:?}"));
            assert!(
                bar_rect.contains(btn_center),
                "640x480 button {label:?} at {btn_center:?} must lie inside bar_rect {bar_rect:?}"
            );
            let (mut press_inp, _) = crate::present::overlay_input(&ctx, w, h, scale);
            press_inp.events = vec![
                egui::Event::PointerMoved(btn_center),
                egui::Event::PointerButton {
                    pos: btn_center,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ];
            let _ = overlay_ui(
                &ctx,
                press_inp,
                Some(&text),
                &[],
                0.0,
                screen,
                &mut scrub,
                now,
            );
            let (mut rel_inp, _) = crate::present::overlay_input(&ctx, w, h, scale);
            rel_inp.events = vec![egui::Event::PointerButton {
                pos: btn_center,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }];
            let (_, ctrl, _) = overlay_ui(
                &ctx,
                rel_inp,
                Some(&text),
                &[],
                0.0,
                screen,
                &mut scrub,
                now,
            );
            assert_eq!(
                ctrl,
                Some(expected),
                "clicking 640x480 button {label:?} inside bar_rect must trigger {expected:?}"
            );
        }

        // At 1920x1080 @ 150% DPI (common laptop scale), the compact single-row bar stays below
        // the % HUD AND keeps Step, Speed, and Stats inline.
        let (w_lap, h_lap, s_lap) = (1920u32, 1080u32, 1.5f32);
        let (inp_lap, _) = crate::present::overlay_input(&ctx, w_lap, h_lap, s_lap);
        let screen_lap = inp_lap.screen_rect.expect("laptop screen rect");
        let hud_lap = HUD_PERCENT_BOTTOM_V * screen_lap.height();
        let mut lap_rect = egui::Rect::NOTHING;
        let mut lap_out = egui::FullOutput::default();
        for _ in 0..2 {
            let (inp, _) = crate::present::overlay_input(&ctx, w_lap, h_lap, s_lap);
            let (r, _, out) = overlay_ui(
                &ctx,
                inp,
                Some(&text),
                &[],
                0.0,
                screen_lap,
                &mut scrub,
                now,
            );
            lap_rect = r.expect("laptop bar rect");
            lap_out = out;
        }
        assert!(
            lap_rect.top() >= hud_lap - 0.5 && lap_rect.bottom() <= screen_lap.bottom() + 0.5,
            "1080p@1.5 bar must stay below % HUD (hud={hud_lap:.2}, bar={lap_rect:?})"
        );
        let texts: Vec<String> = lap_out
            .shapes
            .iter()
            .filter_map(|cs| match &cs.shape {
                egui::epaint::Shape::Text(t) => Some(t.galley.text().to_owned()),
                _ => None,
            })
            .collect();
        for needed in [
            crate::text::Text::ViewerBarStepBack.get(),
            crate::text::Text::ViewerBarStepForward.get(),
            Speed::Normal.short_label(),
            crate::text::Text::ViewerBarStats.get(),
        ] {
            assert!(
                texts.iter().any(|t| t == needed),
                "compact bar at 1080p@1.5 must preserve control {needed:?}; got {texts:?}"
            );
        }

        // Test BOTH sides of the two-row threshold (1280x960 @ 1.0: 50.6 pt band -> compact;
        // 1920x1080 @ 1.0: 56.9 pt band -> tight two-row): neither may overlap the % HUD, and
        // showing a seek meter must NOT change the bar's rect or switch layout mid-seek.
        let mut meter_text = text.clone();
        meter_text.meter = Some(0.5);
        for (vw, vh, vs, label) in [
            (1280u32, 960u32, 1.0f32, "1280x960@1.0"),
            (1920u32, 1080u32, 1.0f32, "1920x1080@1.0"),
        ] {
            let ctx_case = egui::Context::default();
            ctx_case.options_mut(|o| o.zoom_factor = crate::ui::ZOOM);
            let (inp_probe, _) = crate::present::overlay_input(&ctx_case, vw, vh, vs);
            let scr = inp_probe.screen_rect.expect("case screen rect");
            let hud_y = HUD_PERCENT_BOTTOM_V * scr.height();
            let mut idle_rect = egui::Rect::NOTHING;
            for _ in 0..2 {
                let (inp, _) = crate::present::overlay_input(&ctx_case, vw, vh, vs);
                let (r, _, _) =
                    overlay_ui(&ctx_case, inp, Some(&text), &[], 0.0, scr, &mut scrub, now);
                idle_rect = r.expect("idle rect");
            }
            let mut seeking_rect = egui::Rect::NOTHING;
            for _ in 0..2 {
                let (inp, _) = crate::present::overlay_input(&ctx_case, vw, vh, vs);
                let (r, _, _) = overlay_ui(
                    &ctx_case,
                    inp,
                    Some(&meter_text),
                    &[],
                    0.0,
                    scr,
                    &mut scrub,
                    now,
                );
                seeking_rect = r.expect("seeking rect");
            }
            assert!(
                idle_rect.top() >= hud_y - 0.5 && idle_rect.bottom() <= scr.bottom() + 0.5,
                "{label} idle bar must stay below % HUD (hud={hud_y:.2}, bar={idle_rect:?})"
            );
            assert!(
                seeking_rect.top() >= hud_y - 0.5 && seeking_rect.bottom() <= scr.bottom() + 0.5,
                "{label} seeking bar must stay below % HUD (hud={hud_y:.2}, bar={seeking_rect:?})"
            );
            assert_eq!(
                idle_rect, seeking_rect,
                "{label} bar rect must stay invariant when seek meter appears (no mid-seek layout switch)"
            );
        }
    }

    #[test]
    fn help_button_hover_renders_styled_keycap_grid() {
        let ctx = crate::ui::context();
        let text = BarText {
            status: "Paused".into(),
            time: "0:05 (frame 177) / 0:20".into(),
            progress: 0.25,
            meter: None,
            markers: Vec::new(),
            position: Position {
                tick: 300,
                frame: 177,
                offset: 124,
                end: 1200,
                first: -123,
                last: 1076,
            },
            paused: true,
            speed: Speed::Normal,
            has_panel: true,
        };
        let mut scrub = ScrubState::default();
        let t0 = Instant::now();
        let make_input = |events: Vec<egui::Event>, secs: f64| {
            let (mut inp, _) = crate::present::overlay_input(&ctx, 1920, 1080, 1.0);
            inp.events = events;
            inp.time = Some(secs);
            inp
        };
        let _ = bar_ui(&ctx, make_input(Vec::new(), 0.0), &text, &mut scrub, t0);
        let (area, _, baseline) =
            bar_ui(&ctx, make_input(Vec::new(), 0.016), &text, &mut scrub, t0);
        let baseline_rects = baseline
            .shapes
            .iter()
            .filter(|s| matches!(s.shape, egui::epaint::Shape::Rect(_)))
            .count();

        // Hover over the `?` badge and advance past egui's tooltip hover delay.
        let help_pos = egui::pos2(area.right() - 12.0 - 11.0, area.bottom() - 8.0 - 11.0);
        let _ = bar_ui(
            &ctx,
            make_input(vec![egui::Event::PointerMoved(help_pos)], 0.05),
            &text,
            &mut scrub,
            t0 + Duration::from_millis(50),
        );
        let (_, _, hovered) = bar_ui(
            &ctx,
            make_input(Vec::new(), 1.0),
            &text,
            &mut scrub,
            t0 + Duration::from_secs(1),
        );
        let hovered_rects = hovered
            .shapes
            .iter()
            .filter(|s| matches!(s.shape, egui::epaint::Shape::Rect(_)))
            .count();
        // Tooltip container + 15 keycap pill frames (Space, ., ,, ←, →, ↑, ↓, Esc, A, D-pad →,
        // D-pad ←, L, R, D-pad ↑ / ↓, Start) must appear on hover, with arrows painted as crisp
        // vector line segments rather than missing-glyph Unicode characters.
        assert!(
            hovered_rects >= baseline_rects + 15,
            "expected keycap pill frames in shortcut tooltip (baseline={baseline_rects}, hovered={hovered_rects})"
        );
        let arrow_lines = hovered
            .shapes
            .iter()
            .filter(|s| matches!(s.shape, egui::epaint::Shape::LineSegment { .. }))
            .count();
        // 8 vector arrows (←, →, ↑, ↓, D-pad →, D-pad ←, D-pad ↑, D-pad ↓) x 3 segments each.
        assert!(
            arrow_lines >= 24,
            "expected >= 24 vector arrow segments in shortcut tooltip (got {arrow_lines})"
        );
        let has_tofu_arrow_glyph = hovered.shapes.iter().any(|s| match &s.shape {
            egui::epaint::Shape::Text(t) => t
                .galley
                .text()
                .chars()
                .any(|c| matches!(c, '\u{2190}'..='\u{2193}')),
            _ => false,
        });
        assert!(
            !has_tofu_arrow_glyph,
            "shortcut tooltip must paint vector arrows, not missing Unicode arrow glyphs"
        );
    }
}
