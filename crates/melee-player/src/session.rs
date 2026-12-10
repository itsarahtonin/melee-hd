//! Simulation session lifecycle, console platform I/O, live-match handoff, and shared frame
//! helpers used across the windowed app, headless benchmarks, Slippi Dolphin playback, and
//! draw-ahead workers. Zero `winit` coupling.

use std::time::{Duration, Instant};

use melee_data::disc::Disc;
use melee_render::frame::Frames;
use melee_render::gpu::Gpu;
use melee_render::predict::Cost;
#[cfg(test)]
use melee_render::predict::{Beside, Predictor};
use melee_sim::audio::clock::{DiscSpeed, TB_HZ};
use melee_sim::game::gm::GameMode;
use melee_sim::game::gm::vs_mode::GameRules;
use melee_sim::game::state::Ruleset;
use melee_sim::game::vs_match::{DiscFile, Settings};
use melee_sim::gekko_fp::FpMode;
use melee_slippi::Replay;

use crate::cli::Args;
use crate::{
    TICK_RATE, comm, gates, handoff, hooks, jit, paced, pacing, pipelines, power, present,
    progress, recording, restore, saves, session_rec, settings, sound,
};

/// Classification of [`Session::start_with_classified`] errors so hidden queue mode skips only
/// replay-local failures and exits with failure on broken discs or fatal boot errors.
pub(crate) enum StartError {
    Replay(String),
    Fatal(String),
}

impl StartError {
    pub(crate) fn into_string(self) -> String {
        match self {
            StartError::Replay(s) | StartError::Fatal(s) => s,
        }
    }
}

/// The engine tick's length: a 60th of a second, or shorter in a game sped up (Lightning
/// Melee's, whose tick the game's clock sets at its speed, `lb_80019628`).
pub(crate) fn engine_tick(game: &melee_sim::game::state::Game) -> Duration {
    game.pacing.short_tick_nanos().map_or(
        Duration::from_secs_f64(1.0 / TICK_RATE),
        Duration::from_nanos,
    )
}

/// Monotonic per-process identifier assigned to each [`Session`] instance so rollback snapshots
/// cannot be restored across different sessions.
pub(crate) fn next_session_id() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// What the player runs and what drives it: the console from power-on with the controllers
/// ([`power`]), or a match (a replay's recorded inputs, or the command line's for developers).
pub(crate) struct Session {
    /// Unique identifier for this session instance.
    pub(crate) id: u64,
    /// Monotonic counter incremented whenever a committed tick crosses a scene or live-match
    /// boundary, binding rollback snapshots to one scene instance even across identical `Phase`s.
    pub(crate) scene_gen: u64,
    pub(crate) run: power::Run,
    /// The game's executable, whose static data the renderer reads (the default font): shared
    /// with the paced frames, which draw beside a tick ([`SceneRest`]).
    pub(crate) dol: std::sync::Arc<[u8]>,
    pub(crate) replay: Option<std::sync::Arc<Replay>>,
    pub(crate) ended: bool,
    pub(crate) sound: Option<sound::Sound>,
    /// Menus mixer stashed when [`crate::ext::TickContext::start_online_match`] swaps in a fresh
    /// online-match mixer, restored when the online match exits or hands back naturally.
    pub(crate) online_saved_mixer: Option<melee_audio::Mixer>,
    /// How much of Melee's time the last tick ran (its timeline's, when it has one): a tick
    /// that loads a scene runs the load's whole length ([`jit::Scheduler::took`]).
    pub(crate) length: Option<Duration>,
    /// The console's platform from power-on: the disc, the saves, the session's recording and
    /// the menus' gates.
    pub(crate) console: Option<Box<Platform>>,
    /// The floating point it runs in (`gekko_fp`'s mode is the thread's): the session's
    /// ruleset's (design call 10), a Slippi replay's Slippi Dolphin's, else the console's. Set
    /// before every tick and prediction, on whichever thread runs them: the power-on and a
    /// replay's start run on threads of their own.
    pub(crate) fp: FpMode,
    /// A replay a Slippi comm file named: the playback Dolphin's part of its play ([`comm`]),
    /// and the frame the last tick read with whether it's fast-forwarded (not shown).
    pub(crate) cli: Option<Box<comm::Player>>,
    pub(crate) cli_read: Option<(i32, bool)>,
    /// True when the disc's DOL or FST differs from retail NTSC 1.02 (modded ISO), so the player
    /// can show a non-blocking boot warning without refusing the image.
    pub(crate) modified_disc: bool,
    /// Non-blocking warning shown when a replay contains unrecognized or unsupported Gecko codes
    /// that were ignored during permissive playback.
    pub(crate) replay_code_warning: Option<String>,
}

enum SessionRecTarget<'a> {
    Explicit(&'a std::path::Path),
    Auto(&'a std::path::Path),
}

/// What the console from power-on reads from and writes to besides the game's state.
pub(crate) struct Platform {
    pub(crate) disc: Disc,
    /// Off-thread disc file prefetcher for bulk lazy-loaded submenus and trophies.
    pub(crate) prefetch: power::Prefetch,
    /// The disc's directory, read at the first prediction, which names files by it on its own
    /// thread.
    pub(crate) directory: std::sync::OnceLock<power::Directory>,
    /// The reads played back (`--inputs`), and the next; none: the controllers.
    pub(crate) feed: Option<(Vec<melee_sim::input::controller::PadData>, usize)>,
    /// The session's recording, and where it goes.
    pub(crate) rec: Option<session_rec::Writer>,
    pub(crate) rec_path: Option<std::path::PathBuf>,
    /// The saves folder, kept as the card changes.
    pub(crate) kept: Option<saves::Kept>,
    /// Where the card goes as the session ends (`--card-after`).
    pub(crate) card_after: Option<std::path::PathBuf>,
    /// Each VS match saved as a Slippi replay: to this folder (none: the settings folder's
    /// replays folder), when on.
    pub(crate) replays: Option<Option<String>>,
    /// The replays saved compressed, as `.slpz`.
    pub(crate) compress_replays: bool,
    /// The replay of the match playing, once it started, and whether it's kept (the title's
    /// attract match isn't).
    pub(crate) slp: Option<(recording::Recording, bool)>,
    /// Mirror of the in-progress Slippi replay so the GPU hang watchdog can save it if the main
    /// thread wedges inside a driver call.
    pub(crate) live_replay: recording::LiveSlot,
    /// Tick counter throttling [`LiveSlot::sync`] to every [`LIVE_SYNC_INTERVAL`] ticks while
    /// still flushing the very first recorded frame immediately.
    live_sync_ticks: u32,
    /// Offloads match-end `.slp`/`.slpz` compression and write off the simulation tick thread.
    pub(crate) replay_saver: recording::BackgroundSaver,
    pub(crate) gates: gates::Gates,
    /// The controllers' routes into the settings.
    pub(crate) hooks: hooks::Hooks,
}

/// How many simulation ticks elapse between live watchdog replay mirror syncs (~0.25 s at 60 Hz).
const LIVE_SYNC_INTERVAL: u32 = 15;

impl Platform {
    /// Clears the mirrored live replay and resets its throttle so the next match flushes frame 0.
    fn clear_live_replay(&mut self) {
        self.live_replay.clear();
        self.live_sync_ticks = 0;
    }

    /// The reads `live` handed the game, recorded, and the feed moved on.
    fn after(&mut self, next: usize) {
        if let Some((_, n)) = &mut self.feed {
            *n = next;
        }
    }

    /// Whether `r` has already started recording a match (so it is no longer an idle waiting
    /// recorder).
    fn recorder_dirty(r: &melee_sim::game::record::Recorder) -> bool {
        !r.raw().is_empty() || r.last_frame().is_some()
    }

    /// Discards any unended non-live recording and installs a fresh waiting recorder when
    /// replay saving is enabled.
    fn reset_waiting_recorder(&mut self, s: &mut melee_sim::game::session::Session) {
        use melee_sim::game::record::{Recorder, Setup};
        self.slp = None;
        self.clear_live_replay();
        s.game.recorder = (self.replays.is_some() && saves_replays(s.setup.ruleset))
            .then(|| Box::new(Recorder::new(Setup::slippi())));
    }

    /// The VS matches' Slippi replays, under the Slippi ruleset only ([`saves_replays`]): a
    /// recorder waits in the menus' game for the next match's start (it records nothing before
    /// it), which tells the handoff to record a live match (`Session::hand_off`), and the
    /// match's replay is saved at its end. A match the session runs in the menus' session
    /// instead (Sudden Death and the others design call 6 of `docs/slippi-ruleset.md` names)
    /// saves none. Under Vanilla no recorder waits: the session's recording is its exact record.
    pub(crate) fn replay(&mut self, s: &mut melee_sim::game::session::Session) {
        use melee_sim::game::gm::machine::Phase;
        use melee_sim::game::record::{Recorder, Setup};
        if s.game
            .recorder
            .as_deref()
            .is_some_and(|r| r.is_rollback_aware())
        {
            return;
        }
        let unrebuilt = !s.in_live_match();
        let saves = saves_replays(s.setup.ruleset);
        let g = &mut s.game;
        let Some(dir) = self.replays.as_ref().filter(|_| saves) else {
            if let Some(r) = g.recorder.take() {
                self.save_replay(r);
            } else {
                self.slp = None;
                self.clear_live_replay();
            }
            return;
        };
        match &g.recorder {
            None => {
                self.slp = None;
                self.clear_live_replay();
                g.recorder = Some(Box::new(Recorder::new(Setup::slippi())));
            }
            Some(r) => {
                if self.slp.is_none() && r.last_frame().is_some() && g.vs.start.match_kind == 3 {
                    // A Bonus match's placements at its end take its bonuses' tally
                    // (`fn_8016588C`), which the recorder, only reading, can't run: it isn't
                    // recorded (a fresh recorder waits for the next match's start).
                    eprintln!("a Bonus match isn't saved as a replay");
                    g.recorder = Some(Box::new(Recorder::new(Setup::slippi())));
                    return;
                }
                if self.slp.is_none() && r.last_frame().is_some() {
                    // The title's attract match plays itself: not the player's. A
                    // single-player mode's match isn't kept either (design call 8): Slippi
                    // Dolphin plays every replay back as a debug VS match, which can't set up
                    // the mode; the session's recording has it.
                    let attract = matches!(g.machine.phase, Phase::Scene { mode, .. }
                        if mode == GameMode::Title || mode == GameMode::Opening);
                    let single_player = melee_sim::game::gm::is_1p_mode(g);
                    if single_player {
                        eprintln!("a single-player mode's match isn't saved as a replay");
                    }
                    let unrebuilt = unrebuilt && !attract && !single_player;
                    if unrebuilt {
                        eprintln!(
                            "this match isn't saved as a replay: under the Slippi ruleset it runs as the console runs it, and Slippi Dolphin couldn't play it back"
                        );
                    }
                    self.slp = Some((
                        recording::Recording::new(dir.as_deref(), self.compress_replays),
                        !attract && !single_player && !unrebuilt,
                    ));
                    self.live_sync_ticks = 0;
                }
                if r.ended() {
                    let r = g.recorder.take().expect("the recorder");
                    self.save_replay(r);
                    g.recorder = Some(Box::new(Recorder::new(Setup::slippi())));
                } else if let Some((to, true)) = &self.slp {
                    if self.live_sync_ticks == 0 {
                        self.live_replay.sync(to, r);
                    }
                    self.live_sync_ticks = (self.live_sync_ticks + 1) % LIVE_SYNC_INTERVAL;
                }
            }
        }
    }

    /// Saves the match's replay asynchronously, if one started and is kept, transferring
    /// ownership from `live_replay` to `replay_saver` without a zero-coverage watchdog gap.
    fn save_replay(&mut self, r: Box<melee_sim::game::record::Recorder>) {
        if let Some(note) = r.playback_note() {
            eprintln!("the match's replay {note}");
        }
        if let Some((to, true)) = self.slp.take() {
            self.replay_saver
                .save_recorder_from_live(to, r, &self.live_replay);
            self.live_sync_ticks = 0;
        } else {
            self.clear_live_replay();
        }
    }

    /// Power-on: the boot to the first scene.
    fn boot(&mut self, s: &mut melee_sim::game::session::Session) {
        let pads =
            [melee_sim::input::pad::PadStatus::error(melee_sim::input::pad::ERR_NO_CONTROLLER); 4];
        let feed = self.feed.take();
        let next = {
            let source = match &feed {
                Some((reads, next)) => power::Source::Reads { reads, next: *next },
                None => power::Source::Now(pads),
            };
            let mut live = power::Live::with_prefetch(&self.disc, &mut self.prefetch, source);
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.boot(&mut live)));
            let next = live.record(self.rec.as_mut());
            (r, next)
        };
        self.feed = feed;
        if let Err(p) = next.0 {
            std::panic::resume_unwind(p);
        }
        self.after(next.1);
    }

    /// Saves a live match's replay or discards an unended non-live recording (Training Mode,
    /// title attract, etc.) right before a scene ends, so a dirty non-live recorder never
    /// poisons `aside.game` or subsequent VS matches.
    fn prepare_replay_step(&mut self, s: &mut melee_sim::game::session::Session) -> bool {
        let was_live = s.in_live_match();
        if s.game
            .recorder
            .as_deref()
            .is_some_and(|r| r.is_rollback_aware())
        {
            return was_live;
        }
        if s.game.scene.ending != 0 {
            if was_live {
                if let Some(r) = s.game.recorder.take() {
                    self.save_replay(r);
                }
            } else if s.game.recorder.as_deref().is_some_and(Self::recorder_dirty) {
                self.reset_waiting_recorder(s);
            } else if self.slp.is_some() {
                self.slp = None;
                self.clear_live_replay();
            }
        }
        was_live
    }

    /// Reconciles replay state after a console step, clearing any stale slot across live-match
    /// handoff/handback transitions before updating the recorder.
    fn finish_replay_step(&mut self, s: &mut melee_sim::game::session::Session, was_live: bool) {
        if s.game
            .recorder
            .as_deref()
            .is_some_and(|r| r.is_rollback_aware())
        {
            return;
        }
        let is_live = s.in_live_match();
        if was_live != is_live {
            self.slp = None;
            self.clear_live_replay();
            if !is_live && s.game.recorder.as_deref().is_some_and(Self::recorder_dirty) {
                self.reset_waiting_recorder(s);
            }
        }
        self.replay(s);
    }

    /// One tick with the controllers `pads`; the card's changes written to the saves folder.
    fn step(
        &mut self,
        s: &mut melee_sim::game::session::Session,
        pads: melee_sim::input::controller::PadData,
        menu_hook: Option<&mut dyn crate::ext::TickExtension>,
    ) -> melee_sim::game::vs_match::Frame {
        // A live match whose scene ended hands back in this tick, its game let go: its replay
        // is saved first, however it ended. A non-live scene that started recording without
        // firing `game_end` (Training Mode, attract mode) is discarded and replaced with a
        // fresh waiting recorder before the scene changes.
        let was_live = self.prepare_replay_step(s);
        let feed = self.feed.take();
        let gated = match &feed {
            Some(_) => pads,
            None => {
                let pads = self.gates.apply(&s.game, pads);
                match menu_hook {
                    Some(ext) => self.hooks.apply_with_ext(&s.game, pads, |place, action| {
                        ext.on_menu_action(place, action)
                    }),
                    None => self.hooks.apply(&s.game, pads),
                }
            }
        };
        let (f, next) = {
            let source = match &feed {
                Some((reads, next)) => power::Source::Reads { reads, next: *next },
                None => power::Source::Now(gated),
            };
            let mut live = power::Live::with_prefetch(&self.disc, &mut self.prefetch, source);
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                power::step(s, &mut live)
            }));
            let next = live.record(self.rec.as_mut());
            match r {
                Ok(f) => (f, next),
                Err(p) => {
                    self.feed = feed;
                    self.after(next);
                    std::panic::resume_unwind(p);
                }
            }
        };
        self.feed = feed;
        self.after(next);
        self.finish_replay_step(s, was_live);
        if let (Some(k), Some(card)) = (&mut self.kept, s.card.as_ref().and_then(|c| c.card())) {
            for name in k.update_card(card) {
                eprintln!("saved {name}");
            }
        }
        f
    }
}

impl Session {
    /// Flushes any pending save-card changes to disk before an in-place operation (such as
    /// Export or Unlock All) reads or updates the active save folder. Returns `true` when the
    /// canonical save folder matches all in-memory card files (or no card keeper is attached).
    pub(crate) fn flush_pending_saves(&mut self) -> bool {
        if let (Some(p), power::Run::Console(s)) = (&mut self.console, &self.run)
            && let (Some(k), Some(card)) = (&mut p.kept, s.card.as_ref().and_then(|c| c.card()))
        {
            let (written, clean) = k.flush_canonical_clean(card);
            for name in written {
                eprintln!("saved {name}");
            }
            return clean;
        }
        true
    }

    /// Whether this session's save keeper opened read-only because another import held the lock at
    /// startup.
    pub(crate) fn saves_read_only(&self) -> bool {
        self.console
            .as_ref()
            .and_then(|p| p.kept.as_ref())
            .is_some_and(saves::Kept::is_writes_disabled)
    }

    /// Drops the save keeper so shutting down or restarting after an external Save Import or
    /// Unlock All cannot flush deferred pre-import card changes over the newly written active save.
    pub(crate) fn discard_pending_saves(&mut self) {
        if let Some(p) = &mut self.console {
            p.kept = None;
        }
    }
}

impl Drop for Session {
    /// Saves the match's recording, however it ended, joins any background replay saves so none
    /// are lost on quit, and with `--card-after` saves the console's card (atomically).
    fn drop(&mut self) {
        if let (Some(p), power::Run::Console(s)) = (&mut self.console, &mut self.run)
            && !s
                .game
                .recorder
                .as_deref()
                .is_some_and(|r| r.is_rollback_aware())
            && let Some(r) = s.game.recorder.take()
        {
            p.save_replay(r);
        }
        if let Some(p) = &mut self.console {
            p.replay_saver.finish();
        }
        if let (Some(p), power::Run::Console(s)) = (&mut self.console, &self.run)
            && let (Some(k), Some(card)) = (&mut p.kept, s.card.as_ref().and_then(|c| c.card()))
        {
            for name in k.flush_on_exit(card) {
                eprintln!("saved {name}");
            }
        }
        if let (Some(p), power::Run::Console(s)) = (&self.console, &self.run)
            && let Some(path) = &p.card_after
            && let Some(card) = s.card.as_ref().and_then(|c| c.card())
        {
            match card.save_atomic(path) {
                Ok(()) => eprintln!("the card after the session: {}", path.display()),
                Err(e) => eprintln!("{}: {e}", path.display()),
            }
        }
    }
}

/// Returns true if two paths refer to the same file (via canonicalization when resolvable, or
/// exact path equality otherwise), preventing `--record-session` from truncating `--inputs`.
fn same_file_path(a: &std::path::Path, b: &std::path::Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

impl Session {
    pub(crate) fn game(&self) -> &melee_sim::game::state::Game {
        self.run.game()
    }

    pub(crate) fn game_mut(&mut self) -> &mut melee_sim::game::state::Game {
        self.run.game_mut()
    }

    pub(crate) fn data(&self) -> &melee_data::archive::Archives {
        self.run.data()
    }

    pub(crate) fn recycle(&mut self, f: melee_sim::game::vs_match::Frame) {
        self.run.recycle(f);
    }

    /// A local [`present::EmergencySaver`] wired only to this session's recording and in-progress
    /// replay, so parallel tests never flush or save another test's session.
    #[cfg(test)]
    pub(crate) fn emergency_saver(&self) -> present::EmergencySaver {
        let saver = present::EmergencySaver::default();
        if let Some(p) = &self.console {
            if let Some(f) = p.rec.as_ref().and_then(session_rec::Writer::flusher) {
                saver.register_session(f);
            }
            saver.register_replay(p.live_replay.saver());
            saver.register_replay_drain(p.replay_saver.waiter());
        }
        saver
    }

    /// The console from power-on, on `args`' disc: the card from the saves folder (none with
    /// `saves` none: a blank card's), the session recorded into `rec` when given, the reads
    /// played from `feed` when given.
    #[cfg(test)]
    pub(crate) fn power_on(
        args: &Args,
        saves: Option<&std::path::Path>,
        feed: Option<melee_sim::game::inputs::Recording>,
        rec: Option<&std::path::Path>,
    ) -> Result<Session, String> {
        Session::power_on_inner(args, saves, feed, rec.map(SessionRecTarget::Explicit), None)
    }

    fn power_on_inner(
        args: &Args,
        saves: Option<&std::path::Path>,
        feed: Option<melee_sim::game::inputs::Recording>,
        rec: Option<SessionRecTarget<'_>>,
        disc: Option<Disc>,
    ) -> Result<Session, String> {
        melee_data::archive::share_data();
        let disc = match disc {
            Some(d) => d,
            None => {
                let step = Instant::now();
                let d = Disc::open(restore::playable(&args.disc))
                    .map_err(|e| format!("{}: {}", args.disc, settings::why(&e)))?;
                progress::took("power-on: the disc opened", step);
                d
            }
        };
        let (setup, kept, feed) = match feed {
            Some(r) => {
                let card = match &r.card {
                    Some(p) => Some(
                        crate::recordings::read_regular_capped(p, 16 * 1024 * 1024)
                            .map_err(|e| format!("{}: {e}", p.display()))?,
                    ),
                    None => None,
                };
                let setup = melee_sim::game::session::Setup {
                    disc: r.disc()?,
                    dsp: r.dsp(),
                    card,
                    power_on: r.power_on,
                    dtv: r.dtv,
                    sram_flags: r.sram_flags,
                    card_pull: None,
                    card_b: None,
                    card_b_pull: None,
                    develop: r.developer(),
                    ruleset: r.ruleset,
                };
                (setup, None, Some((r.reads, 0)))
            }
            None => {
                // Under Slippi with Memory card off, no card is inserted so the saves folder stays untouched.
                let use_card = args.ruleset == Ruleset::Vanilla || args.slippi_save;
                let saves = saves.filter(|_| use_card);
                let (card, kept) = match saves {
                    Some(dir) => {
                        let (card, kept) = saves::Kept::open(dir);
                        (card, Some(kept))
                    }
                    None => (saves::card_of(&Default::default()).0.into_image(), None),
                };
                if args.ruleset == Ruleset::Slippi && args.debug_level != 0 {
                    eprintln!(
                        "the debug level is Vanilla's only: under the Slippi ruleset Melee runs as sold"
                    );
                }
                (
                    power::setup(
                        card,
                        power::power_on_clock(),
                        args.debug_level,
                        args.ruleset,
                        args.slippi_save,
                        args.disc_speed.unwrap_or(crate::front::DEFAULT_DISC_SPEED),
                    ),
                    kept,
                    None,
                )
            }
        };
        let (rec, rec_path) = match rec {
            Some(SessionRecTarget::Explicit(p)) => match session_rec::Writer::create(p, &setup) {
                Ok(w) => {
                    eprintln!("recording the session in {}", p.display());
                    if let Some(f) = w.flusher() {
                        present::saver().register_session(f);
                    }
                    (Some(w), Some(p.to_path_buf()))
                }
                Err(e) => {
                    eprintln!("the session isn't recorded ({}): {e}", p.display());
                    (None, None)
                }
            },
            Some(SessionRecTarget::Auto(dir)) => {
                match session_rec::Writer::create_auto(dir, recording::local_now(), &setup) {
                    Ok((p, w)) => {
                        eprintln!("recording the session in {}", p.display());
                        if let Some(f) = w.flusher() {
                            present::saver().register_session(f);
                        }
                        (Some(w), Some(p))
                    }
                    Err(e) => {
                        eprintln!("the session isn't recorded ({}): {e}", dir.display());
                        (None, None)
                    }
                }
            }
            None => (None, None),
        };
        let live_replay = recording::LiveSlot::default();
        present::saver().register_replay(live_replay.saver());
        let replay_saver = recording::BackgroundSaver::default();
        present::saver().register_replay_drain(replay_saver.waiter());
        let play = args.bench.is_none()
            && !args.mute
            && setup.dsp == melee_sim::audio::dsp::DspModel::Samples;
        let open_now = play && !args.defer_audio;
        let step = Instant::now();
        let (s, sound) = sound::power_on(setup, play, open_now)?;
        progress::took("power-on: the sound started", step);
        if feed.as_ref().is_some_and(|f| f.0.is_empty()) {
            return Err("the recording has no reads".into());
        }
        let mut platform = Box::new(Platform {
            disc,
            prefetch: power::Prefetch::new(),
            directory: std::sync::OnceLock::new(),
            feed,
            rec_path,
            rec,
            kept,
            card_after: args.card_after.as_ref().map(std::path::PathBuf::from),
            // A benchmark's or a played-back session's matches are saved only to a folder the
            // command line names.
            replays: (args.record
                && (args.given.replays || (args.bench.is_none() && args.inputs.is_none())))
            .then(|| args.replays.clone()),
            compress_replays: args.compress_replays,
            slp: None,
            live_replay,
            live_sync_ticks: 0,
            replay_saver,
            gates: gates::Gates::default(),
            hooks: hooks::Hooks::default(),
        });
        let mut s = s;
        let step = Instant::now();
        let dol = platform
            .disc
            .dol()
            .map_err(|e| format!("main.dol: {e}"))?
            .into();
        let booted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            platform.boot(&mut s);
        }));
        progress::took("power-on: Melee booted", step);
        if let Err(p) = booted {
            return Err(format!("Melee stopped at power-on: {}", panic_text(&p)));
        }
        let modified_disc = matches!(platform.disc.is_retail(), Ok(false));
        if modified_disc {
            eprintln!(
                "warning: modified disc image (DOL/FST differs from retail NTSC 1.02); gameplay or assets may differ"
            );
        }
        let fp = s.setup.ruleset.fp_mode();
        let mut session = Session {
            id: next_session_id(),
            scene_gen: 0,
            run: power::Run::Console(Box::new(s)),
            dol,
            replay: None,
            ended: false,
            sound,
            online_saved_mixer: None,
            length: None,
            console: Some(platform),
            fp,
            cli: None,
            cli_read: None,
            modified_disc,
            replay_code_warning: None,
        };
        if let Some(snd) = &mut session.sound {
            let power::Run::Console(s) = &mut session.run else {
                unreachable!()
            };
            snd.mix(&mut s.game.audio, &s.data, false);
        }
        Ok(session)
    }

    /// What the command line asks for: the console from power-on, a replay's match or the
    /// command line's.
    pub(crate) fn open(a: &Args) -> Result<Session, String> {
        Session::open_with_disc(a, None)
    }

    /// [`Session::open`], reusing an already-opened [`Disc`] when provided.
    pub(crate) fn open_with_disc(a: &Args, disc: Option<Disc>) -> Result<Session, String> {
        if !(a.power_on || a.inputs.is_some()) {
            return Session::start_with_disc_arg(a, disc);
        }
        let feed = match &a.inputs {
            Some(p) => Some(melee_sim::game::inputs::Recording::read(
                std::path::Path::new(p),
            )?),
            None => None,
        };
        let auto_dir;
        let rec_target = match (&a.record_session, a.session_record) {
            (Some(p), _) => {
                if let Some(inp) = &a.inputs
                    && same_file_path(std::path::Path::new(inp), std::path::Path::new(p))
                {
                    return Err(format!(
                        "--record-session {p:?} points to the same file as --inputs {inp:?}; refusing to overwrite the input recording"
                    ));
                }
                Some(SessionRecTarget::Explicit(std::path::Path::new(p)))
            }
            // A benchmark or a played-back session isn't recorded unless asked.
            (None, true) if a.bench.is_none() && feed.is_none() => {
                auto_dir = session_rec::dir();
                Some(SessionRecTarget::Auto(&auto_dir))
            }
            (None, _) => None,
        };
        let saves = a
            .saves
            .as_ref()
            .map_or_else(saves::dir, std::path::PathBuf::from);
        let mut s = Session::power_on_inner(a, Some(&saves), feed, rec_target, disc)?;
        s.set_aspect(a.aspect);
        Ok(s)
    }

    #[cfg(test)]
    pub(crate) fn start(a: &Args) -> Result<Session, String> {
        Session::start_with_disc_arg(a, None)
    }

    /// Starts a replay or CLI match while checking `cancel` before expensive disc, archive, and
    /// audio stages so cancelling a replay boot exits promptly without contending on audio or I/O.
    pub(crate) fn start_cancellable(
        a: &Args,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<Session, String> {
        Session::start_with_disc_arg_inner(a, None, Some(cancel))
    }

    fn start_with_disc_arg(a: &Args, disc: Option<Disc>) -> Result<Session, String> {
        Session::start_with_disc_arg_inner(a, disc, None)
    }

    fn start_with_disc_arg_inner(
        a: &Args,
        disc: Option<Disc>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Session, String> {
        let cancelled = || cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Acquire));
        if cancelled() {
            return Err("cancelled".into());
        }
        melee_data::archive::share_data();
        let replay = match &a.replay {
            Some(path) => {
                let label = path.display().to_string();
                let bytes = crate::recordings::read_regular_capped(
                    path,
                    crate::recordings::MAX_REPLAY_BYTES,
                )
                .map_err(|e| format!("{label}: {e}"))?;
                if cancelled() {
                    return Err("cancelled".into());
                }
                Some((
                    Replay::parse_playback(&bytes).map_err(|e| format!("{label}: {e}"))?,
                    label,
                ))
            }
            None => None,
        };
        if cancelled() {
            return Err("cancelled".into());
        }
        Session::start_with_disc_inner(a, replay, disc, cancel)
    }

    /// [`Session::start`] with the replay read already (and its file's name, for errors),
    /// classifying replay-local errors separately from fatal disc/boot failures so queue mode
    /// skips only bad replays and fails fast on a broken disc.
    pub(crate) fn start_with_classified(
        a: &Args,
        replay: Option<(Replay, String)>,
    ) -> Result<Session, StartError> {
        Session::start_with_disc_classified(a, replay, None, None)
    }

    fn start_with_disc_inner(
        a: &Args,
        replay: Option<(Replay, String)>,
        disc: Option<Disc>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Session, String> {
        Session::start_with_disc_classified(a, replay, disc, cancel)
            .map_err(StartError::into_string)
    }

    fn start_with_disc_classified(
        a: &Args,
        replay: Option<(Replay, String)>,
        disc: Option<Disc>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Session, StartError> {
        let cancelled = || cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Acquire));
        if cancelled() {
            return Err(StartError::Fatal("cancelled".into()));
        }
        let disc = match disc {
            Some(d) => d,
            None => Disc::open(restore::playable(&a.disc))
                .map_err(|e| StartError::Fatal(format!("{}: {}", a.disc, settings::why(&e))))?,
        };
        if cancelled() {
            return Err(StartError::Fatal("cancelled".into()));
        }
        let (settings, replay, replay_code_warning) = match replay {
            Some((replay, path)) => {
                melee_sim::gekko_fp::set_fp_mode(replay_fp(&replay));
                let start = melee_slippi::start(&replay);
                let (s, warning) = if replay_allows_permissive(a) {
                    let (s, warnings) = Settings::from_replay_permissive(&start)
                        .map_err(|e| StartError::Replay(format!("{path}: {e}")))?;
                    let warning = format_replay_code_warning(&path, &warnings);
                    (s, warning)
                } else {
                    let s = Settings::from_replay(&start)
                        .map_err(|e| StartError::Replay(format!("{path}: {e}")))?;
                    (s, None)
                };
                (s, Some(replay), warning)
            }
            None => {
                // A developer's match plays Vanilla's rules, in the console's floating point.
                melee_sim::gekko_fp::set_fp_mode(FpMode::Hardware);
                let players: Vec<melee_sim::game::vs_match::Player> = (a.players.iter())
                    .enumerate()
                    .filter(|(_, p)| p.0 != 0xFF)
                    .map(
                        |(i, &(character, costume))| melee_sim::game::vs_match::Player {
                            character,
                            costume,
                            port: i as u8,
                            kind: 0,
                            cpu_level: 0,
                            team: i as u8,
                        },
                    )
                    .collect();
                let rules = GameRules::vs(a.stocks, a.minutes);
                let mut s = Settings::vs_special(a.stage, &players, &rules, &a.items, a.special);
                // A seed from the clock unless given: presentation-side, set once before the
                // match.
                s.seed = a.seed.unwrap_or_else(|| {
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.subsec_nanos())
                });
                (s, None, None)
            }
        };
        // A developer's match plays Vanilla's rules, so it saves no replay ([`saves_replays`]).
        // A replay always reads at Slippi's fast disc speed (`Settings::from_replay`), matching
        // Slippi Dolphin's `FastDiscSpeed`, unless `--disc-speed` was explicitly passed on the
        // command line (`a.given.disc_speed`): the user's console Disc speed setting never
        // overrides replay playback. A developer CLI match keeps its settings' pace unless
        // `--disc-speed` overrides it.
        let settings = Settings {
            disc: if replay.is_some() && !a.given.disc_speed {
                settings.disc
            } else {
                a.disc_speed.unwrap_or(settings.disc)
            },
            ..settings
        };
        if cancelled() {
            return Err(StartError::Fatal("cancelled".into()));
        }
        let mut s = Session::begin_inner(
            &disc,
            &settings,
            replay,
            a.bench.is_none() && !a.mute,
            a.bench.is_none() && !a.mute && !a.defer_audio,
            cancel,
        )?;
        s.replay_code_warning = replay_code_warning;
        s.set_aspect(a.aspect);
        Ok(s)
    }

    /// Draws for frames shown at `aspect`: in widescreen, whose added sides show what the
    /// game camera doesn't reach, every fighter it marks off screen draws, as Slippi's
    /// widescreen code draws them (a cosmetic toggle, `Cosmetic::draw_offscreen_fighters`).
    pub(crate) fn set_aspect(&mut self, aspect: present::Aspect) {
        self.game_mut().cosmetic.draw_offscreen_fighters = aspect.widescreen().is_some();
    }

    /// Starts the match `settings` set from `disc`, with its sound mixed (and played when
    /// `play`), driven by `replay` if there is one.
    #[cfg(test)]
    pub(crate) fn begin(
        disc: &Disc,
        settings: &Settings,
        replay: Option<Replay>,
        play: bool,
    ) -> Result<Session, String> {
        Session::begin_inner(disc, settings, replay, play, play, None)
            .map_err(StartError::into_string)
    }

    fn begin_inner(
        disc: &Disc,
        settings: &Settings,
        replay: Option<Replay>,
        play: bool,
        open_now: bool,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Session, StartError> {
        // Private markers unwound via `resume_unwind` so cancelling a boot or hitting a disc read
        // error never logs a fake crash panic and stays classified as `StartError::Fatal` (not a
        // replay-local error that hidden queue mode would silently skip).
        struct BootCancelled;
        struct DiscReadError(String);
        let cancelled = || cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Acquire));
        if cancelled() {
            return Err(StartError::Fatal("cancelled".into()));
        }
        let has_replay = replay.is_some();
        let mut load = |name: &str| {
            if cancelled() {
                std::panic::resume_unwind(Box::new(BootCancelled));
            }
            let entrynum = disc.entrynum(name).unwrap_or_else(|e| {
                std::panic::resume_unwind(Box::new(DiscReadError(format!("{name}: {e}"))))
            });
            let bytes = disc.read_file(name).unwrap_or_else(|e| {
                std::panic::resume_unwind(Box::new(DiscReadError(format!("{name}: {e}"))))
            });
            DiscFile { entrynum, bytes }
        };
        let (m, sound) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if cancelled() {
                return Err(StartError::Fatal("cancelled".to_owned()));
            }
            sound::start_cancellable(settings, play, open_now, cancel, &mut load)
                .map_err(StartError::Fatal)
        }))
        .map_err(|p| {
            if p.is::<BootCancelled>() {
                StartError::Fatal("cancelled".to_owned())
            } else if let Some(err) = p.downcast_ref::<DiscReadError>() {
                StartError::Fatal(format!("reading the disc failed: {}", err.0))
            } else {
                let msg = format!("the match couldn't start: {}", panic_text(&p));
                if has_replay {
                    StartError::Replay(msg)
                } else {
                    StartError::Fatal(msg)
                }
            }
        })??;
        let modified_disc = matches!(disc.is_retail(), Ok(false));
        if modified_disc {
            eprintln!(
                "warning: modified disc image (DOL/FST differs from retail NTSC 1.02); gameplay or assets may differ"
            );
        }
        Ok(Session {
            id: next_session_id(),
            scene_gen: 0,
            run: power::Run::Match(Box::new(m)),
            dol: disc
                .dol()
                .map_err(|e| StartError::Fatal(format!("main.dol: {e}")))?
                .into(),
            replay: replay.map(std::sync::Arc::new),
            ended: false,
            sound,
            online_saved_mixer: None,
            length: None,
            console: None,
            // The mode the match started in.
            fp: melee_sim::gekko_fp::fp_mode(),
            cli: None,
            cli_read: None,
            modified_disc,
            replay_code_warning: None,
        })
    }

    /// A muted, recording-free clone of a match session (never a console session), sharing the
    /// already-loaded executable, replay, and DAT archives so draw-ahead doesn't re-open the disc
    /// or re-parse the replay.
    pub(crate) fn clone_match_muted(&self) -> Option<Session> {
        let power::Run::Match(_) = &self.run else {
            return None;
        };
        let mut run = self.run.clone();
        run.game_mut().audio.mix = None;
        Some(Session {
            id: next_session_id(),
            scene_gen: 0,
            run,
            dol: self.dol.clone(),
            replay: self.replay.clone(),
            ended: self.ended,
            sound: None,
            online_saved_mixer: None,
            length: None,
            console: None,
            fp: self.fp,
            cli: None,
            cli_read: None,
            modified_disc: self.modified_disc,
            replay_code_warning: self.replay_code_warning.clone(),
        })
    }

    /// Whether a live match of the Slippi ruleset runs (`game::live`): its own game and
    /// archives, drawn by a frame builder and renderer of its own ([`handoff`]).
    pub(crate) fn in_live_match(&self) -> bool {
        matches!(&self.run, power::Run::Console(s) if s.in_live_match())
    }

    /// Whether it's a match's own session (a replay, or a match from the command line), whose
    /// first tick starts the match.
    pub(crate) fn is_match(&self) -> bool {
        matches!(&self.run, power::Run::Match(_))
    }

    /// The ruleset the console runs (none for a match's session).
    pub(crate) fn ruleset(&self) -> Option<Ruleset> {
        match &self.run {
            power::Run::Console(s) => Some(s.setup.ruleset),
            power::Run::Match(_) => None,
        }
    }

    /// Whether the console session has a memory card inserted (none for a match's session).
    pub(crate) fn has_card(&self) -> Option<bool> {
        match &self.run {
            power::Run::Console(s) => Some(s.has_card()),
            power::Run::Match(_) => None,
        }
    }

    /// The disc speed the console session runs (none for a match's session).
    pub(crate) fn disc_speed(&self) -> Option<DiscSpeed> {
        match &self.run {
            power::Run::Console(s) => Some(s.setup.disc),
            power::Run::Match(_) => None,
        }
    }

    /// Where Melee's timeline is, when the game has one.
    pub(crate) fn timeline(&self) -> Option<u64> {
        self.game().audio.clock.as_ref().map(|c| c.now)
    }

    /// One engine tick with these controllers; the frame's draws if it renders. Its length on
    /// Melee's timeline is kept, and a long tick's samples stream live as audio frames arrive so
    /// the output ring never runs dry during long scene loads.
    /// Non-blocking readiness check for a live comm-file replay in windowed playback. Returns
    /// `true` when the next tick can run immediately, or `false` when still waiting for the `.slp`
    /// file to grow (so the event loop stays responsive instead of blocking for up to 30 s).
    pub(crate) fn comm_wait_ready(&mut self, now: Instant) -> bool {
        let (power::Run::Match(m), Some(r), Some(p)) = (&self.run, &mut self.replay, &mut self.cli)
        else {
            return true;
        };
        let next = melee_sim::game::playback::Playback::next_index(&m.game);
        p.poll_wait(r, next, now)
    }

    pub(crate) fn tick(
        &mut self,
        pads: [melee_sim::input::pad::PadStatus; 4],
    ) -> melee_sim::game::vs_match::Frame {
        self.tick_inner(pads, None, None)
    }

    pub(crate) fn tick_with_menu_hook(
        &mut self,
        pads: [melee_sim::input::pad::PadStatus; 4],
        menu_hook: Option<&mut dyn crate::ext::TickExtension>,
    ) -> melee_sim::game::vs_match::Frame {
        self.tick_inner(pads, None, menu_hook)
    }

    /// Whether a legacy non-rollback recorder (`.inputs` session recording or a non-rollback-aware
    /// in-game `.slp` `Game::recorder`) is attached to this session.
    pub(crate) fn has_legacy_recorder(&self) -> bool {
        self.game()
            .recorder
            .as_deref()
            .is_some_and(|r| !r.is_rollback_aware())
            || self.console.as_ref().is_some_and(|p| p.rec.is_some())
    }

    fn sync_console_fp(&mut self) {
        if let power::Run::Console(s) = &self.run {
            let active = s.active_fp_mode();
            if self.fp != active {
                self.fp = active;
                melee_sim::gekko_fp::set_fp_mode(active);
            }
            if !s.in_live_match()
                && let Some(kept) = self.online_saved_mixer.take()
                && let Some(snd) = &mut self.sound
            {
                snd.restore(&kept);
            }
        }
    }

    fn bump_scene_gen(
        &mut self,
        prev_live: bool,
        prev_phase: melee_sim::game::gm::machine::Phase,
        prev_ending: i32,
    ) {
        if prev_ending != 0
            || self.in_live_match() != prev_live
            || self.game().machine.phase != prev_phase
        {
            self.scene_gen = self.scene_gen.wrapping_add(1);
        }
        self.sync_console_fp();
    }

    /// Replays one simulation tick during rollback without recording session reads, running menu
    /// gates/hooks, or committing legacy `.slp` replays. When `silent` is `true` (historical
    /// catch-up ticks `T0..T_now`), audio advances via [`sound::Sound::mix_silent`] without
    /// queuing PCM or consuming the rollback crossfade seam; when `silent` is `false` (present
    /// tick `T_now`), memory-card updates commit, `scene_gen` tracks scene transitions, and audio
    /// is emitted normally with the armed rollback crossfade.
    pub(crate) fn step_rollback_replay(
        &mut self,
        pads: [melee_sim::input::pad::PadStatus; 4],
        silent: bool,
    ) -> melee_sim::game::vs_match::Frame {
        self.sync_console_fp();
        melee_sim::gekko_fp::set_fp_mode(self.fp);
        let prev_live = self.in_live_match();
        let prev_phase = self.game().machine.phase;
        let prev_ending = self.game().scene.ending;
        let before = self.timeline();
        let tick = engine_tick(self.game());
        if !silent && let Some(snd) = &mut self.sound {
            snd.begin_tick();
        }
        let f = match (&mut self.run, &mut self.console) {
            (power::Run::Console(s), Some(p)) => {
                let mut live =
                    power::Live::with_prefetch(&p.disc, &mut p.prefetch, power::Source::Now(pads));
                let f = power::step(s, &mut live);
                if !silent
                    && let (Some(k), Some(card)) =
                        (&mut p.kept, s.card.as_ref().and_then(|c| c.card()))
                {
                    for name in k.update_card(card) {
                        eprintln!("saved {name}");
                    }
                }
                f
            }
            (power::Run::Match(m), _) => m.step(pads),
            (power::Run::Console(_), None) => unreachable!("a console without its platform"),
        };
        self.length = before.zip(self.timeline()).map(|(b, a)| melee_time(b, a));
        let long = self.length.is_some_and(|l| jit::is_long(l, tick));
        if let Some(snd) = &mut self.sound {
            let (game, data) = match &mut self.run {
                power::Run::Console(s) => (&mut s.game, &s.data),
                power::Run::Match(m) => (&mut *m.game, &m.data),
            };
            if silent {
                snd.mix_silent(&mut game.audio, data);
            } else {
                snd.finish_tick(&mut game.audio, data, long);
            }
        }
        if matches!(self.run, power::Run::Match(_)) {
            self.ended |= f.ended;
        }
        if !silent {
            self.bump_scene_gen(prev_live, prev_phase, prev_ending);
        }
        f
    }

    /// [`Session::tick`], optionally forwarding each streamed mid-tick audio chunk to `sink`
    /// (used by real-time audio-hitch tests driving `melee_audio::Simulated`).
    #[cfg(test)]
    pub(crate) fn tick_with_sink(
        &mut self,
        pads: [melee_sim::input::pad::PadStatus; 4],
        sink: Option<sound::ChunkSink<'_>>,
    ) -> melee_sim::game::vs_match::Frame {
        self.tick_inner(pads, sink, None)
    }

    fn tick_inner(
        &mut self,
        pads: [melee_sim::input::pad::PadStatus; 4],
        mut sink: Option<sound::ChunkSink<'_>>,
        menu_hook: Option<&mut dyn crate::ext::TickExtension>,
    ) -> melee_sim::game::vs_match::Frame {
        self.sync_console_fp();
        melee_sim::gekko_fp::set_fp_mode(self.fp);
        let prev_live = self.in_live_match();
        let prev_phase = self.game().machine.phase;
        let prev_ending = self.game().scene.ending;
        let before = self.timeline();
        let tick = engine_tick(self.game());
        let scene_ending = prev_ending != 0;
        if let Some(snd) = &mut self.sound {
            snd.begin_tick();
        }
        if let Some(rec) = self.game_mut().recorder.as_deref_mut() {
            rec.ensure_room();
        }
        let f = match (&mut self.run, &mut self.console) {
            (power::Run::Console(s), Some(p)) => {
                let f = if let Some(snd) = &mut self.sound {
                    let has_sink = sink.is_some();
                    let mut hook =
                        |audio: &mut melee_sim::audio::Audio,
                         data: &melee_data::archive::Archives| {
                            let mut forward = |chunk: &[[i16; 2]]| {
                                if let Some(cb) = sink.as_deref_mut() {
                                    cb(chunk);
                                }
                            };
                            snd.stream_ready(
                                audio,
                                data,
                                scene_ending,
                                has_sink.then_some(&mut forward as &mut dyn FnMut(&[[i16; 2]])),
                            );
                        };
                    melee_sim::audio::mix::with_frame_hook(&mut hook, || p.step(s, pads, menu_hook))
                } else {
                    p.step(s, pads, menu_hook)
                };
                // A scene's end isn't the session's; a played-back session's is its last read.
                if p.feed.as_ref().is_some_and(|(r, n)| *n >= r.len()) {
                    self.ended = true;
                }
                f
            }
            (power::Run::Match(m), _) => match (&mut self.replay, &mut self.cli) {
                (Some(r), Some(p)) => {
                    let next = melee_sim::game::playback::Playback::next_index(&m.game);
                    let (f, read) = if p.take_ready(next) {
                        comm::step_now(m, r, p)
                    } else {
                        comm::step(m, r, p)
                    };
                    self.cli_read = read;
                    f
                }
                (Some(r), None) => m.step_replay(&mut melee_slippi::Device(r)),
                (None, _) => m.step(pads),
            },
            (power::Run::Console(_), None) => unreachable!("a console without its platform"),
        };
        self.length = before.zip(self.timeline()).map(|(b, a)| melee_time(b, a));
        let long = self.length.is_some_and(|l| jit::is_long(l, tick));
        if let Some(snd) = &mut self.sound {
            let (game, data) = match &mut self.run {
                power::Run::Console(s) => (&mut s.game, &s.data),
                power::Run::Match(m) => (&mut *m.game, &m.data),
            };
            snd.finish_tick(&mut game.audio, data, long);
        }
        if matches!(self.run, power::Run::Match(_)) {
            self.ended |= f.ended;
        }
        self.bump_scene_gen(prev_live, prev_phase, prev_ending);
        f
    }

    /// Extrapolate's prediction of the next tick, on the predictor's copy of the match: with
    /// `pads` held (a replay's next frame for a replay). The session itself, its sound
    /// included, is only read.
    #[cfg(test)]
    pub(crate) fn predict(
        &self,
        predictor: &mut Predictor<power::Run>,
        pads: [melee_sim::input::pad::PadStatus; 4],
    ) -> Result<Cost, String> {
        predictor.predict(&self.run, self.predicted_step(pads))
    }

    /// [`Session::predict`] on the prediction's own thread while `here` (the real tick's first
    /// frame, which doesn't need it) runs on this one ([`Predictor::predict_beside`]).
    #[cfg(test)]
    pub(crate) fn predict_beside<R>(
        &self,
        predictor: &mut Predictor<power::Run>,
        pads: [melee_sim::input::pad::PadStatus; 4],
        here: impl FnOnce() -> R,
    ) -> (Result<Cost, String>, R, Beside) {
        predictor.predict_beside(&self.run, self.predicted_step(pads), here)
    }

    /// The predicted tick, on the predictor's copy, in the session's floating point (set on the
    /// thread it runs on): what it reads of the session (a replay's inputs, the disc's files)
    /// it only reads.
    pub(crate) fn predicted_step(
        &self,
        pads: [melee_sim::input::pad::PadStatus; 4],
    ) -> impl FnOnce(&mut power::Run) -> melee_sim::game::vs_match::Frame + Send + '_ {
        let fp = self.fp;
        let replay = self.replay.as_ref();
        let disc = (self.console.as_ref())
            .map(|p| p.directory.get_or_init(|| power::Directory::of(&p.disc)));
        move |c| {
            melee_sim::gekko_fp::set_fp_mode(fp);
            match c {
                power::Run::Match(m) => match replay {
                    Some(r) => m.step_replay(&mut melee_slippi::Device(r)),
                    None => m.step(pads),
                },
                power::Run::Console(s) => power::step_predicted(s, pads, disc),
            }
        }
    }
}

/// The floating point a replay plays in: Slippi Dolphin's JIT's for a Slippi replay, the console's
/// otherwise. A Slippi replay records its code list (Slippi Dolphin's, or the Slippi ruleset's in
/// melee-hd's recordings, `record::ruleset_codes`); a Vanilla recording of melee-hd's (the
/// oracle's, or one the player saved before 2026-11-19) records none and played in the
/// console's, and ssbm-rs's (`playedOn: ssbm-rs`, the benchmark matches in `data/bench`) were
/// played in the console's though they record Slippi's codes.
pub(crate) fn replay_fp(replay: &Replay) -> FpMode {
    if replay.uses_hardware_fp() {
        FpMode::Hardware
    } else {
        FpMode::Slippi
    }
}

/// Whether a session under `ruleset` saves its matches as Slippi replays (Sarah, 2026-11-19:
/// "Slippi only"): under the Slippi ruleset they play back exactly in melee-hd and Slippi
/// Dolphin; under Vanilla none is saved, and the session's recording (`session_rec`) is its
/// exact record. The panel's Save replays box follows it ([`crate::front::Panel`]).
pub(crate) fn saves_replays(ruleset: Ruleset) -> bool {
    ruleset == Ruleset::Slippi
}

/// Melee's time from `before` to `after` on its timeline.
pub(crate) fn melee_time(before: u64, after: u64) -> Duration {
    Duration::from_nanos(
        (after.saturating_sub(before) as u128 * 1_000_000_000 / u128::from(TB_HZ)) as u64,
    )
}

/// Restores `gekko_fp`'s thread-local mode to `FpMode::Hardware` on scope exit or panic,
/// preventing background threads from leaking `SLIPPI_THREADS` counts.
pub(crate) struct ResetFpMode;

impl Drop for ResetFpMode {
    fn drop(&mut self) {
        melee_sim::gekko_fp::set_fp_mode(FpMode::Hardware);
    }
}

pub(crate) fn panic_text(p: &Box<dyn std::any::Any + Send>) -> String {
    p.downcast_ref::<String>()
        .cloned()
        .or_else(|| p.downcast_ref::<&str>().map(|s| (*s).to_owned()))
        .unwrap_or_else(|| "a panic".into())
}

/// A renderer drawing the frames as the console does (640 by 480, unwidened), never shown.
pub(crate) struct ConsoleView {
    pub(crate) frames: Frames,
    pub(crate) gpu: Gpu,
}

/// Camera Mode's snapshot (`snap_write::give_frame`): renders the console's 640x480 snapshot
/// frame, when the tick's draws copied one, for the game ([`Snap::give`]).
pub(crate) fn give_snapshot(
    view: &mut Option<ConsoleView>,
    gpu: &present::Gpu,
    s: &Session,
    draws: &[melee_sim::hsd::display::Draw],
) -> Option<Vec<u8>> {
    use melee_sim::game::gm::machine::Phase;
    use melee_sim::hsd::display::Draw;
    use melee_sim::lb::snap_write::IMAGE_SIZE;
    let camera =
        matches!(s.game().machine.phase, Phase::Scene { mode, .. } if mode == GameMode::CameraMode);
    if !camera {
        *view = None;
        return None;
    }
    if draws.is_empty() {
        return None;
    }
    let view = view.get_or_insert_with(|| {
        let mut frames = Frames::new();
        frames.space.load_dol(&s.dol);
        let mut r = pipelines::renderer(gpu, 1, 1, present::Aspect::STRETCHED);
        // Camera Mode renders offscreen snapshots only; keep them out of the foreground GpuTimer FIFO.
        r.set_timer(None);
        ConsoleView {
            frames,
            gpu: Gpu::new(r),
        }
    });
    let snapshot =
        s.game().camera_mode.snap.image != 0 && draws.iter().any(|d| matches!(d, Draw::SnapCopy));
    let fifo = view.frames.frame(s.game(), s.data(), draws);
    if snapshot {
        // RGB565, the snapshot copy's format (`snap_copy`).
        view.gpu.set_copies_to_memory(vec![4]);
    }
    let _ = view.gpu.run(&view.frames.space, s.data(), &fifo, None);
    if snapshot {
        view.gpu.set_copies_to_memory(Vec::new());
        let space = &view.frames.space;
        let at = space.dynamic(melee_render::mem::Dynamic::Snapshot, IMAGE_SIZE);
        let mut pixels = vec![0; IMAGE_SIZE as usize];
        space.read(s.data(), at, &mut pixels);
        return Some(pixels);
    }
    None
}

/// Camera Mode's frames for the game ([`give_snapshot`]), handed to the session's rollback state
/// right before its next tick runs.
#[derive(Default)]
pub(crate) struct Snap {
    /// The player renders every snapshot's frame (from the first tick after which it looked).
    pub(crate) gives: bool,
    /// The last tick's snapshot's frame, to hand over.
    pub(crate) frame: Option<Vec<u8>>,
}

impl Snap {
    /// Hands the game what it's owed, directly into the session's rollback state: every snapshot's
    /// frame is the player's, the first too (no copy takes the buffer's bytes), and the last
    /// tick's.
    pub(crate) fn give(&mut self, session: &mut Session) {
        if self.gives {
            session.run.game_mut().will_give_snapshot_frames();
        }
        if let Some(pixels) = self.frame.take() {
            session.run.game_mut().give_snapshot_frame(pixels);
            eprintln!("Camera Mode: the snapshot's frame handed to the game");
        }
    }
}

/// What a frame reads besides its draws: the state a tick left and its archives (the session's,
/// or with Interpolate and Extrapolate the copy the frames draw, [`paced::Shown`]), the
/// executable, and what the console's platform said after the tick.
#[derive(Clone, Copy)]
pub(crate) struct Scene<'a> {
    pub(crate) game: &'a melee_sim::game::state::Game,
    pub(crate) data: &'a melee_data::archive::Archives,
    pub(crate) dol: &'a [u8],
    /// A console from power-on's (not a match's session), and the menus' gate it last refused.
    pub(crate) console: bool,
    pub(crate) refused: Option<(&'static melee_sim::game::menus_audit::Gate, Instant)>,
}

impl<'a> Scene<'a> {
    pub(crate) fn of(s: &'a Session) -> Scene<'a> {
        Scene {
            game: s.game(),
            data: s.data(),
            dol: &s.dol,
            console: s.console.is_some(),
            refused: s.console.as_ref().and_then(|p| p.gates.refused),
        }
    }
}

/// [`Scene`]'s parts besides the state, as the latest tick left them, for the paced frames
/// drawn from its copy while the session is the next tick's.
#[derive(Clone, Default)]
pub(crate) struct SceneRest {
    dol: Option<std::sync::Arc<[u8]>>,
    console: bool,
    refused: Option<(&'static melee_sim::game::menus_audit::Gate, Instant)>,
}

impl SceneRest {
    pub(crate) fn of(s: &Session) -> SceneRest {
        SceneRest {
            dol: Some(s.dol.clone()),
            console: s.console.is_some(),
            refused: s.console.as_ref().and_then(|p| p.gates.refused),
        }
    }

    pub(crate) fn with<'a>(&'a self, shown: &'a paced::Shown) -> Scene<'a> {
        Scene {
            game: shown.game(),
            data: shown.data(),
            dol: self.dol.as_deref().unwrap_or_default(),
            console: self.console,
            refused: self.refused,
        }
    }
}

/// After a paced tick, on the thread it ran on: with `copy` (a tick beside the frames), the copy
/// of what it left for the frames and, with Extrapolate after a tick that drew, the next tick
/// predicted with `next` beside the copy ([`paced::Back::fill`]).
pub(crate) fn fill_back(
    back: &mut paced::Back,
    s: &Session,
    mode: pacing::Mode,
    f: &melee_sim::game::vs_match::Frame,
    next: paced::Pads,
    copy: bool,
) -> Option<Result<Cost, String>> {
    let step =
        (mode == pacing::Mode::Extrapolate && !f.draws.is_empty()).then(|| s.predicted_step(next));
    back.fill(&s.run, step, copy)
}

/// The GPU's side of the frames: the renderer on threads of its own (each frame done before
/// it's presented), or on this one with `--one-thread`.
pub(crate) fn gpu_for(renderer: melee_gpu::Renderer, one_thread: bool, fast: bool) -> Gpu {
    // On GL the renderer's thread and this one would wait on the context's one lock, which
    // wgpu gives up on after a second (`melee_gpu::needs::serial`): one thread draws
    // (docs/player.md, "The GL fallback").
    let gl = melee_gpu::needs::serial(renderer.device());
    let one_thread = one_thread || gl;
    if fast {
        Gpu::fast(renderer, !one_thread)
    } else if one_thread {
        Gpu::new(renderer)
    } else {
        Gpu::threaded(renderer)
    }
}

/// The internal resolution's scale: as asked, or the smallest whose 480 lines cover the
/// window's height, times `supersampling` (the present filters it down), at most what
/// the aspect's EFB width allows.
pub(crate) fn scale_for(
    asked: u32,
    size: (u32, u32),
    aspect: present::Aspect,
    supersampling: u32,
) -> u32 {
    let scale = if asked != 0 {
        asked
    } else {
        size.1.div_ceil(480)
    };
    (scale * supersampling.max(1)).clamp(1, aspect.max_scale())
}

/// Presentation frame settings the command line or the settings turned on, to the frames, which
/// do them (`melee_render::cosmetic`, corner-copy resolutions).
pub(crate) fn cosmetic_frames(frames: &mut Frames, args: &Args) {
    frames.hsd.no_deflicker = !crate::ext::brand().default_deflicker;
    frames.hsd.no_screen_shake = args.no_screen_shake;
    frames.hsd.pal_stock_icons = args.pal_stock_icons;
    frames.hsd.fod_reflection_ratio = args.fod_reflection_ratio;
    frames.hsd.stadium_screen_ratio = args.stadium_screen_ratio;
}

/// Builds a fresh frame builder configured with `dol`, `aspect`, and `args`' cosmetic settings.
pub(crate) fn make_match_frames(dol: &[u8], aspect: present::Aspect, args: &Args) -> Frames {
    let mut frames = Frames::new();
    frames.space.load_dol(dol);
    frames.hsd.widescreen = aspect.widescreen();
    cosmetic_frames(&mut frames, args);
    frames
}

/// A match's renderer makes the textures and meshes of what the game holds before the match's
/// first frame (`Gpu::prepare_textures`, `Gpu::prepare_meshes`), so its first frames don't.
pub(crate) fn prepare_match(renderer: &mut Gpu, frames: &Frames, session: &Session) {
    let start = Instant::now();
    let textures = renderer.prepare_textures(session.game(), session.data());
    let meshes = renderer.prepare_meshes(&frames.space, session.game(), session.data());
    eprintln!(
        "before the match: {textures} textures and {meshes} meshes made in {:.0} ms",
        start.elapsed().as_secs_f64() * 1000.0
    );
}

/// Outcome of [`follow_live`] when the session crossed into or out of a live Slippi match.
pub(crate) struct LiveHandoff {
    /// Pipeline summary from the match renderer saved on handback, if any.
    pub(crate) specialized: Option<String>,
    /// Whether the returned menus renderer needs renewal because MSAA or fast/exact changed
    /// while the live match ran.
    pub(crate) needs_renew: bool,
}

/// Shared live-match handoff for both the windowed app (`App::follow_live`) and headless
/// benchmarks (`cli::bench`, `cli::bench_paced`): into a live match, a fresh frame builder and
/// renderer of its own; out of one, the menus' back, refreshed and resized for `shape`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn follow_live(
    handoff: &mut handoff::Handoff<Option<Gpu>>,
    session: &mut Session,
    frames: &mut Frames,
    renderer: &mut Option<Gpu>,
    shape: handoff::Shape,
    gpu: &present::Gpu,
    aspect: present::Aspect,
    one_thread: bool,
    xfb_readback: bool,
    args: &Args,
) -> Option<LiveHandoff> {
    let live = session.in_live_match();
    if live == handoff.live() {
        return None;
    }
    let dol = &session.dol;
    let fresh_pair = if live && !handoff.live() {
        let frames = make_match_frames(dol, aspect, args);
        let mut r = gpu.renderer(shape.scale, shape.msaa, aspect);
        if shape.fast
            && let Some(g) = renderer.as_ref()
            && let Some(mut donor) = g.renderer()
        {
            r.share_transforms(&mut donor);
        }
        let mut r = pipelines::warmed(r);
        r.xfb_readback = xfb_readback;
        Some((frames, Some(gpu_for(r, one_thread, shape.fast))))
    } else {
        None
    };
    let mut fresh_pair = fresh_pair;
    let moved = handoff.follow(live, frames, renderer, shape, || {
        fresh_pair.take().expect("fresh match renderer")
    });
    if live
        && matches!(moved, handoff::Moved::Off | handoff::Moved::Stayed)
        && let Some(r) = renderer.as_mut()
    {
        prepare_match(r, frames, session);
    }
    let mut specialized = None;
    let mut needs_renew = false;
    if let handoff::Moved::Back {
        shape: was,
        renderer: old,
    } = moved
    {
        if let Some(g) = old {
            let raw = g.into_renderer();
            specialized = pipelines::save_lists_with_prune(&raw, !gpu.lost.lost());
        }
        frames.hsd.widescreen = aspect.widescreen();
        cosmetic_frames(frames, args);
        if (was.msaa, was.fast) != (shape.msaa, shape.fast) {
            needs_renew = true;
        } else if (was.scale, was.efb_width) != (shape.scale, shape.efb_width)
            && let Some(g) = renderer.as_mut()
        {
            g.resize_efb(shape.scale, shape.efb_width);
        }
    }
    session.set_aspect(aspect);
    Some(LiveHandoff {
        specialized,
        needs_renew,
    })
}

/// Non-optional `Handoff<Gpu>` live-match helper for tests (`display_tests`, `live_tests`).
#[cfg(test)]
pub(crate) fn bench_follow(
    handoff: &mut handoff::Handoff<Gpu>,
    session: &mut Session,
    frames: &mut Frames,
    renderer: &mut Gpu,
    shape: handoff::Shape,
    gpu: &present::Gpu,
    args: &Args,
) {
    let live = session.in_live_match();
    if live == handoff.live() {
        return;
    }
    let mut fresh_pair = if live && !handoff.live() {
        let f = make_match_frames(&session.dol, args.aspect, args);
        let mut r = gpu.renderer(shape.scale, shape.msaa, args.aspect);
        if shape.fast
            && let Some(mut donor) = renderer.renderer()
        {
            r.share_transforms(&mut donor);
        }
        let mut r = pipelines::warmed(r);
        r.xfb_readback = args.shot.is_some();
        Some((f, gpu_for(r, args.one_thread, shape.fast)))
    } else {
        None
    };
    let moved = handoff.follow(live, frames, renderer, shape, || {
        fresh_pair.take().expect("fresh match renderer")
    });
    if live && matches!(moved, handoff::Moved::Off | handoff::Moved::Stayed) {
        prepare_match(renderer, frames, session);
    }
    if let handoff::Moved::Back {
        shape: was,
        renderer: r,
    } = moved
    {
        let raw = r.into_renderer();
        pipelines::save_lists_with_prune(&raw, !gpu.lost.lost());
        if (was.scale, was.efb_width) != (shape.scale, shape.efb_width) {
            renderer.resize_efb(shape.scale, shape.efb_width);
        }
    }
    session.set_aspect(args.aspect);
}

/// Whether replay startup may use permissive Gecko-code fallback (interactive viewing only).
/// Non-interactive CLI runs (`--bench`, PGO training, `--hidden`, and frame/audio dumps) stay
/// strict so automated outputs never silently diverge from the original recording.
fn replay_allows_permissive(a: &Args) -> bool {
    a.bench.is_none() && !a.hidden && !(a.comm.is_some() && crate::dolphin::dump_config(a).any())
}

/// Maximum number of individual Gecko code warnings expanded into stderr for one replay.
const MAX_LOGGED_CODE_WARNINGS: usize = 8;

/// Logs detailed Gecko code warnings to stderr (bounded to [`MAX_LOGGED_CODE_WARNINGS`] samples)
/// and returns the concise on-screen notice text shown at replay start when permissive code
/// parsing skipped unrecognized codes.
fn format_replay_code_warning(
    path: &str,
    warnings: &[melee_sim::game::slippi::CodeError],
) -> Option<String> {
    if warnings.is_empty() {
        return None;
    }
    let sample: Vec<String> = warnings
        .iter()
        .take(MAX_LOGGED_CODE_WARNINGS)
        .map(ToString::to_string)
        .collect();
    let suffix = if warnings.len() > MAX_LOGGED_CODE_WARNINGS {
        format!(", … (+{} more)", warnings.len() - MAX_LOGGED_CODE_WARNINGS)
    } else {
        String::new()
    };
    eprintln!(
        "warning: replay {path} has {} unrecognized or unsupported Gecko code(s) ({}{}); playback may differ from the original recording",
        warnings.len(),
        sample.join(", "),
        suffix,
    );
    if warnings.len() == 1 {
        Some(format!("Replay has {} — playback may differ", sample[0]))
    } else {
        Some(format!(
            "Replay has {} unrecognized Gecko codes (e.g. {}) — playback may differ",
            warnings.len(),
            sample[0],
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_replay_code_warning_handles_empty_single_and_multiple() {
        use melee_sim::game::slippi::CodeError;
        assert_eq!(format_replay_code_warning("a.slp", &[]), None);
        let one = format_replay_code_warning(
            "a.slp",
            &[CodeError::Unknown {
                kind: 0xC2,
                addr: 0x8012_3456,
            }],
        )
        .expect("single warning");
        assert!(one.contains("0x80123456"));
        assert!(one.contains("playback may differ"));
        let many = format_replay_code_warning(
            "a.slp",
            &[
                CodeError::Unknown {
                    kind: 0xC2,
                    addr: 0x8012_3456,
                },
                CodeError::Changed { addr: 0x800D_4C1C },
            ],
        )
        .expect("multiple warnings");
        assert!(many.contains("2 unrecognized Gecko codes"));
        assert!(many.contains("0x80123456"));

        // Large warning lists stay bounded in formatting without blowing up.
        let huge: Vec<CodeError> = (0..100u32)
            .map(|i| CodeError::Unknown {
                kind: 0xC2,
                addr: 0x8010_0000 + i * 4,
            })
            .collect();
        let summary = format_replay_code_warning("a.slp", &huge).expect("huge warning");
        assert!(summary.contains("100 unrecognized Gecko codes"));
    }

    #[test]
    fn replay_allows_permissive_only_for_interactive_playback() {
        let mut a = crate::cli::parse_args_from(Vec::new()).expect("default args");
        assert!(replay_allows_permissive(&a));
        a.bench = Some(600);
        assert!(!replay_allows_permissive(&a));
        a.bench = None;
        a.hidden = true;
        assert!(!replay_allows_permissive(&a));
    }

    /// `scale_for` applies explicit supersampling directly without reading global state, treats 0
    /// as 1x, and clamps to the aspect's maximum EFB scale.
    #[test]
    fn scale_for_applies_explicit_supersampling() {
        let fhd = (1920, 1080);
        let base_auto = scale_for(0, fhd, present::Aspect::GAME, 1);
        assert_eq!(base_auto, 3);
        assert_eq!(scale_for(0, fhd, present::Aspect::GAME, 2), 6);
        assert_eq!(
            scale_for(0, fhd, present::Aspect::GAME, 4),
            present::Aspect::GAME.max_scale()
        );
        // Explicit requested scale multiplied by supersampling.
        assert_eq!(scale_for(2, (1280, 960), present::Aspect::GAME, 1), 2);
        assert_eq!(scale_for(2, (1280, 960), present::Aspect::GAME, 2), 4);
        assert_eq!(scale_for(2, (1280, 960), present::Aspect::GAME, 4), 8);
        // Zero supersampling behaves as 1x rather than clamping the scale down to 1.
        assert_eq!(scale_for(3, (1280, 960), present::Aspect::GAME, 0), 3);
        // Widescreen clamps to its narrower max_scale().
        let wide = present::Aspect::wide(16.0 / 9.0);
        assert_eq!(scale_for(4, (1280, 960), wide, 4), wide.max_scale());
    }
}
