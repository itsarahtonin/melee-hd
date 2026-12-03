//! The console from power-on (milestone 5's task 18): the player boots Melee as a console does,
//! through the memory card check, the opening movie and the title into the menus, and every
//! match starts from the game's own menus. melee-sim's `game::session` runs it; what the
//! console's platform hands the game is the player's: the controllers as they are when the
//! game reads them, the disc, the memory card made from the saves folder ([`crate::saves`]),
//! the host's local time at power-on as the real-time clock, no component cable, the SRAM's
//! stereo setting, a drive's pace and the DSP mixing sound.
//!
//! Every read the game takes is recorded ([`crate::session_rec`]), so a session played here is
//! one ssbm-rs and the oracle can play again.

use melee_data::disc::Disc;
use melee_render::predict::Ahead;
use melee_sim::audio::clock::{DiscSpeed, TB_HZ};
use melee_sim::audio::dsp::DspModel;
use melee_sim::game::session::{self, Session, Setup};
use melee_sim::game::state::{Game, Ruleset};
use melee_sim::game::vs_match::{DiscFile, Frame, Match};
use melee_sim::input::controller::PadData;

use crate::session_rec::Writer;

/// What the player runs: a match (a replay's, or the command line's for developers), or the
/// console from power-on.
#[derive(Clone)]
pub enum Run {
    Match(Box<Match>),
    Console(Box<Session>),
}

impl Run {
    pub fn game(&self) -> &Game {
        match self {
            Run::Match(m) => &m.game,
            Run::Console(s) => &s.game,
        }
    }

    pub fn game_mut(&mut self) -> &mut Game {
        match self {
            Run::Match(m) => &mut m.game,
            Run::Console(s) => &mut s.game,
        }
    }

    pub fn data(&self) -> &melee_data::archive::Archives {
        match self {
            Run::Match(m) => &m.data,
            Run::Console(s) => &s.data,
        }
    }

    /// Whether this run is currently in a playable match scene (VS, Sudden Death, Training, or
    /// any standalone or Slippi live match), as opposed to menus, character/stage select,
    /// results, trophies, cutscenes, or endings.
    pub fn is_match_scene(&self) -> bool {
        match self {
            Run::Match(_) => true,
            Run::Console(s) => {
                s.in_live_match()
                    || melee_sim::game::gm::machine::is_match_scene(
                        melee_sim::game::gm::machine::scene_kind(s.game.machine.scene_info),
                    )
            }
        }
    }

    /// Takes a frame's buffers back.
    pub fn recycle(&mut self, f: Frame) {
        match self {
            Run::Match(m) => m.recycle(f),
            Run::Console(s) => {
                let g = &mut s.game;
                let (mut events, mut draws) = (f.events, f.draws);
                events.clear();
                draws.clear();
                if g.events.is_empty() && g.events.capacity() < events.capacity() {
                    g.events = events;
                }
                let d = &mut g.objs.display.draws;
                if d.is_empty() && d.capacity() < draws.capacity() {
                    *d = draws;
                }
            }
        }
    }
}

impl Ahead for Run {
    fn game(&self) -> &Game {
        Run::game(self)
    }

    fn game_mut(&mut self) -> &mut Game {
        Run::game_mut(self)
    }

    fn restore_from(&mut self, real: &Self) {
        match (self, real) {
            (Run::Match(c), Run::Match(r)) => (**c).restore_from(r),
            (Run::Console(c), Run::Console(r)) => {
                c.game.clone_from(&r.game);
                // The archives are shared: each a reference counted.
                c.data.clone_from(&r.data);
                // `setup` (including the initial 512 KiB memory card image) is immutable after
                // `Session::new`, so a copy of the same console session already holds it.
                if c.setup.power_on != r.setup.power_on || c.setup.ruleset != r.setup.ruleset {
                    c.setup.clone_from(&r.setup);
                }
                c.card.clone_from(&r.card);
                c.joiner_files.clone_from(&r.joiner_files);
                // A live match's tick and display pass are the match's own
                // (`Session::in_live_match`), so the copy steps as the session does. A predicted
                // tick never hands off or back ([`step_predicted`]) and so never reads the
                // menus set aside: they're taken only when the session goes into or out of a
                // live match, not every tick.
                if c.in_live_match() != r.in_live_match() {
                    c.aside.clone_from(&r.aside);
                }
                c.live_files.clone_from(&r.live_files);
                c.live_model = r.live_model;
                c.follow_playback_camera = r.follow_playback_camera;
                c.song_read = r.song_read;
            }
            (c, r) => {
                *c = r.clone();
                c.game_mut().audio.mix = None;
            }
        }
    }

    fn recycle(&mut self, frame: Frame) {
        Run::recycle(self, frame);
    }
}

/// The console's clock at power-on: the host's local time, in time base ticks from 2000-01-01
/// (the OS's epoch), as a console's real-time clock holds the time its owner set.
pub fn power_on_clock() -> u64 {
    let [y, mo, d, h, mi, s] = crate::recording::local_now();
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |t| u64::from(t.subsec_millis()));
    let days = days_since_2000(y, mo, d);
    let seconds = days * 86_400 + u64::from(h * 3600 + mi * 60 + s);
    seconds * TB_HZ + ms * TB_HZ / 1000
}

/// Days from 2000-01-01 to a date of the Gregorian calendar (0 before it).
pub(crate) fn days_since_2000(y: u32, m: u32, d: u32) -> u64 {
    let days_from_civil = |y: i64, m: i64, d: i64| {
        let y = if m <= 2 { y - 1 } else { y };
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + doe
    };
    let n = days_from_civil(i64::from(y), i64::from(m), i64::from(d)) - days_from_civil(2000, 1, 1);
    n.max(0) as u64
}

/// The console the player's sessions run on: a drive's pace, the DSP mixing, the card, the
/// clock at power-on, no component cable and the SRAM's stereo setting (ssbm-rs's defaults),
/// and the developer setting's debug level (0 for retail's): `DbLevel` raised alone, as an
/// Action Replay code raises it, with no `/develop.ini` (Sarah, 2026-10-29: no debug
/// unlock-all written to the player's save). Under the Slippi ruleset (the panel's Ruleset)
/// the console has no memory card, as Slippi Dolphin has none, and runs at retail's level: the
/// developer setting is Vanilla's only, since playback can't rebuild a raised level.
pub fn setup(card: Vec<u8>, power_on: u64, debug_level: i32, ruleset: Ruleset) -> Setup {
    let vanilla = ruleset == Ruleset::Vanilla;
    Setup {
        disc: DiscSpeed::Drive,
        dsp: DspModel::Samples,
        card: vanilla.then_some(card),
        power_on,
        dtv: false,
        sram_flags: session::SRAM_FLAGS_DEFAULT,
        card_pull: None,
        card_b: None,
        card_b_pull: None,
        develop: (vanilla && debug_level != 0).then_some(melee_sim::game::session::Develop {
            level: debug_level,
            ini: false,
        }),
        ruleset,
    }
}

/// Where a step's reads come from: the controllers as they are now, or a recording's reads
/// (`--inputs`), the last again past its end as ssbm-rs's playback does.
pub enum Source<'a> {
    Now(PadData),
    Reads { reads: &'a [PadData], next: usize },
}

/// The console's platform while a step runs: every read takes the controllers from its
/// source, each read the game keeps recorded; the disc's files read as the game asks.
pub struct Live<'a> {
    source: Source<'a>,
    pub disc: &'a Disc,
    /// The reads handed out since the last record, of which the game may give some back.
    handed: usize,
}

impl<'a> Live<'a> {
    pub fn new(disc: &'a Disc, source: Source<'a>) -> Live<'a> {
        Live {
            source,
            disc,
            handed: 0,
        }
    }

    /// The reads the game kept since the last call, into the recording; the source's next
    /// read.
    pub fn record(&mut self, rec: Option<&mut Writer>) -> usize {
        let next = match self.source {
            Source::Now(_) => 0,
            Source::Reads { next, .. } => next,
        };
        if let Some(w) = rec {
            match self.source {
                Source::Now(p) => {
                    for _ in 0..self.handed {
                        w.read(&p, None);
                    }
                }
                Source::Reads { reads, next } => {
                    for i in next - self.handed..next {
                        w.read(&reads[i.min(reads.len() - 1)], None);
                    }
                }
            }
        }
        self.handed = 0;
        next
    }
}

impl session::Console for Live<'_> {
    fn read_pads(&mut self) -> PadData {
        self.handed += 1;
        match &mut self.source {
            Source::Now(p) => *p,
            Source::Reads { reads, next } => {
                let p = reads[(*next).min(reads.len() - 1)];
                *next += 1;
                p
            }
        }
    }

    fn unread(&mut self, n: usize) {
        self.handed -= n;
        if let Source::Reads { next, .. } = &mut self.source {
            *next -= n;
        }
    }

    fn entrynum(&mut self, path: &str) -> Option<i32> {
        self.disc.entrynum(path.trim_start_matches('/')).ok()
    }

    fn file_info(&mut self, path: &str) -> (i32, u32) {
        let path = path.trim_start_matches('/');
        self.disc
            .file_info(path)
            .unwrap_or_else(|e| panic!("{path}: {e}"))
    }

    fn file_after(&mut self, path: &str) -> Vec<u8> {
        let path = path.trim_start_matches('/');
        self.disc
            .read_after(path)
            .unwrap_or_else(|e| panic!("{path}: {e}"))
    }

    fn file(&mut self, path: &str) -> DiscFile {
        let path = path.trim_start_matches('/');
        DiscFile {
            entrynum: self
                .disc
                .entrynum(path)
                .unwrap_or_else(|e| panic!("{path}: {e}")),
            bytes: self
                .disc
                .read_file(path)
                .unwrap_or_else(|e| panic!("{path}: {e}")),
        }
    }
}

/// Extrapolate's console: the controllers held, and no disc reads. A predicted tick that would
/// read a file (a scene's entry, a song started) stops, and the frames draw the real tick. The
/// song playing, which the session looks up on the disc after every tick of the menus
/// (`Session::read_song`, which adds it only if the session hasn't it), is named by its entry
/// number alone: the session has its bytes.
struct Held<'a> {
    pads: PadData,
    /// The disc's directory, for entry numbers, and the files the session has read already.
    disc: Option<&'a Directory>,
    read: &'a [i32],
}

/// The disc's directory: each file's entry number by its path, found as `Disc::entrynum` finds
/// it (any case, the slashes around and between names trimmed), read once. A prediction runs on
/// a thread of its own and names files by it: the disc's reader isn't shared between threads.
#[derive(Debug, Default)]
pub struct Directory(std::collections::HashMap<String, i32>);

impl Directory {
    pub fn of(disc: &Disc) -> Directory {
        Directory(
            (disc.entries().unwrap_or_default().into_iter())
                .map(|(entrynum, path)| (directory_key(&path), entrynum))
                .collect(),
        )
    }

    pub fn entrynum(&self, path: &str) -> Option<i32> {
        self.0.get(&directory_key(path)).copied()
    }
}

/// A path as the file system table's lookup compares it: its names, any case.
fn directory_key(path: &str) -> String {
    let names: Vec<&str> = path.split('/').filter(|n| !n.is_empty()).collect();
    names.join("/").to_ascii_lowercase()
}

impl session::Console for Held<'_> {
    fn read_pads(&mut self) -> PadData {
        self.pads
    }

    fn unread(&mut self, _: usize) {}

    fn can_read_disc(&self) -> bool {
        false
    }

    fn entrynum(&mut self, path: &str) -> Option<i32> {
        panic!("the prediction asks the disc for {path}")
    }

    fn file(&mut self, path: &str) -> DiscFile {
        let entrynum = self.disc.and_then(|d| d.entrynum(path));
        match entrynum {
            Some(entrynum) if self.read.contains(&entrynum) => DiscFile {
                entrynum,
                bytes: Vec::new(),
            },
            _ => panic!("the prediction reads {path}"),
        }
    }
}

/// One tick of the console with `console`'s controllers, its display pass drawn when due.
pub fn step(s: &mut Session, console: &mut dyn session::Console) -> Frame {
    let (mut f, render) = s.step_tick(console);
    if render {
        f.draws = s.render();
        // The display pass's wait can write the card and start the save's events.
        f.events.append(&mut s.game.events);
    }
    f
}

/// Extrapolate's step on the copy: none (no draws) when the tick starts a new scene, whose
/// files only the real console reads, or takes a Camera Mode snapshot, whose frame is the real
/// tick's. `disc`'s directory names the files the copy has read already ([`Held`]).
pub fn step_predicted(s: &mut Session, pads: PadData, disc: Option<&Directory>) -> Frame {
    let busy = s.game.scene.ending != 0 || s.game.camera_mode.snap.image != 0;
    if busy {
        return Frame {
            events: Vec::new(),
            pads: Default::default(),
            ended: false,
            draws: Vec::new(),
        };
    }
    let read: Vec<i32> = s.game.audio.devcom.files.iter().map(|f| f.0).collect();
    step(
        s,
        &mut Held {
            pads,
            disc,
            read: &read,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clock_counts_from_2000() {
        assert_eq!(days_since_2000(2000, 1, 1), 0);
        assert_eq!(days_since_2000(2000, 3, 1), 60);
        assert_eq!(days_since_2001(), 366);
        assert_eq!(days_since_2000(2026, 10, 28), 9797);
    }

    fn days_since_2001() -> u64 {
        days_since_2000(2001, 1, 1)
    }

    /// The directory a prediction names files by gives every file the entry number the disc's
    /// own lookup does, in any case and with slashes around and between its names, and none for
    /// a file that isn't there. Skips without `SSBM_DISC`.
    #[test]
    fn the_directory_names_files_as_the_disc_does() {
        let Some(disc) = crate::predict_tests::disc() else {
            return;
        };
        let dir = Directory::of(&disc);
        let files = disc.files().expect("the files");
        assert!(files.len() > 1000, "{} files", files.len());
        for path in &files {
            let want = disc.entrynum(path.trim_start_matches('/')).ok();
            assert!(want.is_some(), "{path}: not on the disc");
            assert_eq!(dir.entrynum(path), want, "{path}");
            let odd = format!("//{}", path.to_ascii_uppercase().replace('/', "//"));
            assert_eq!(dir.entrynum(&odd), want, "{odd}");
        }
        assert_eq!(
            dir.entrynum("/MnSlChr.usd"),
            disc.entrynum("MnSlChr.usd").ok()
        );
        assert_eq!(dir.entrynum("/no-such-file.dat"), None);
    }

    /// `Ahead::restore_from` for `Run::Console` copies `joiner_files` and `song_read` so
    /// Extrapolate predictions in Classic/Adventure/Multi-Man don't miss joiner loads.
    #[test]
    fn restore_from_copies_joiner_files_and_song_read() {
        crate::on_game_stack(|| {
            use melee_data::archive::Archive;
            use melee_sim::game::vs_match::JoinerFile;

            let mut real_s = Session::new(Setup::default());
            let id = real_s.data.add(Archive::raw(&[1, 2, 3, 4]));
            real_s
                .joiner_files
                .files
                .push(("PlFx.dat".to_owned(), 42, 4, JoinerFile::Archive(id)));
            let mut stem = [0u8; 0x40];
            stem[..4].copy_from_slice(b"test");
            real_s.song_read = Some((stem, 99));
            real_s.live_model = true;
            real_s.follow_playback_camera = true;

            let copy_s = Session::new(Setup::default());
            let real = Run::Console(Box::new(real_s));
            let mut copy = Run::Console(Box::new(copy_s));
            copy.restore_from(&real);
            let Run::Console(c) = copy else {
                unreachable!()
            };
            assert_eq!(c.joiner_files.files.len(), 1);
            assert_eq!(c.joiner_files.files[0].0, "PlFx.dat");
            assert_eq!(c.joiner_files.files[0].1, 42);
            assert_eq!(c.song_read, Some((stem, 99)));
            assert!(c.live_model);
            assert!(c.follow_playback_camera);
        });
    }

    /// Scene classification for high-refresh pacing: playable match scenes (VS, Sudden Death,
    /// Training, 1P stages, Target Test, HRC, Multi-Man, Events, Tournament matches, standalone
    /// matches, and Slippi live matches) use Extrapolate; menus, CSS, SSS, results, trophies,
    /// cutscenes, intros, endings, and staff roll use Interpolate.
    #[test]
    fn is_match_scene_classifies_all_modes_and_scenes() {
        crate::on_game_stack(|| {
            use crate::pacing::Mode;
            use melee_sim::game::gm::registry::{MODES, states};
            use melee_sim::game::gm::{GameMode, GameScene};
            use melee_sim::game::vs_match::Match;

            // Standalone match / replay is always a match scene.
            let standalone =
                Run::Match(Box::new(Match::resume(Box::default(), Default::default())));
            assert!(standalone.is_match_scene());
            assert_eq!(
                Mode::Extrapolate.for_scene(standalone.is_match_scene()),
                Mode::Extrapolate
            );

            // Console session before entering a scene (boot).
            let mut s = Session::new(Setup::default());
            let mut run = Run::Console(Box::new(s.clone()));
            assert!(!run.is_match_scene());

            // Slippi live match (`in_live_match() == true`) is always a match scene even though
            // the live match's `Game` has `machine.scene_info == None`.
            s.aside = Some(Box::new(melee_sim::game::session::Aside {
                game: Game::default(),
                data: Default::default(),
                cache: None,
                cache_clock: None,
                console: melee_sim::game::live::ConsoleAt::of(&s.game),
            }));
            let live_run = Run::Console(Box::new(s));
            assert!(live_run.is_match_scene());
            assert_eq!(
                Mode::Extrapolate.for_scene(live_run.is_match_scene()),
                Mode::Extrapolate
            );

            // Helper to check a specific `(GameMode, GameScene)` entry in the registry.
            let check = |run: &mut Run, mode: GameMode, scene: GameScene, want: bool| {
                let idx = states(mode.id())
                    .iter()
                    .position(|st| st.scene == scene)
                    .unwrap_or_else(|| panic!("{mode:?} has no {scene:?} state"));
                run.game_mut().machine.scene_info = Some((mode.id(), idx as u8));
                assert_eq!(
                    run.is_match_scene(),
                    want,
                    "{mode:?} / {scene:?}: expected is_match_scene={want}"
                );
                let expected_mode = if want {
                    Mode::Extrapolate
                } else {
                    Mode::Interpolate
                };
                assert_eq!(
                    Mode::Extrapolate.for_scene(run.is_match_scene()),
                    expected_mode,
                    "{mode:?} / {scene:?}"
                );
            };

            // Playable gameplay/match scenes -> Extrapolate.
            for (mode, scene) in [
                (GameMode::Vs, GameScene::Vs),
                (GameMode::Vs, GameScene::SuddenDeath),
                (GameMode::Training, GameScene::Training),
                (GameMode::Classic, GameScene::Vs),
                (GameMode::Adventure, GameScene::Vs),
                (GameMode::AllStar, GameScene::Vs),
                (GameMode::TargetTest, GameScene::Vs),
                (GameMode::HomeRunContest, GameScene::Vs),
                (GameMode::TenMan, GameScene::Vs),
                (GameMode::HundredMan, GameScene::Vs),
                (GameMode::ThreeMinute, GameScene::Vs),
                (GameMode::FifteenMinute, GameScene::Vs),
                (GameMode::Endless, GameScene::Vs),
                (GameMode::Cruel, GameScene::Vs),
                (GameMode::Event, GameScene::Vs),
                (GameMode::Tournament, GameScene::Vs),
                (GameMode::Tournament, GameScene::SuddenDeath),
                (GameMode::Stamina, GameScene::Vs),
                (GameMode::Lightning, GameScene::Vs),
                (GameMode::CameraMode, GameScene::Vs),
                (GameMode::ChallengerApproach, GameScene::Vs),
                (GameMode::DebugVs, GameScene::Vs),
            ] {
                check(&mut run, mode, scene, true);
            }

            // Menus, selects, results, trophies, cutscenes, intros, endings, staff roll -> Interpolate.
            for (mode, scene) in [
                (GameMode::Title, GameScene::Title),
                (GameMode::Menu, GameScene::Menu),
                (GameMode::Vs, GameScene::CharacterSelect),
                (GameMode::Vs, GameScene::StageSelect),
                (GameMode::Vs, GameScene::Results),
                (GameMode::TrophyGallery, GameScene::TrophyGallery),
                (GameMode::TrophyLottery, GameScene::TrophyLottery),
                (GameMode::TrophyCollection, GameScene::TrophyCollection),
                (GameMode::Classic, GameScene::CharacterSelect),
                (GameMode::Classic, GameScene::ClassicIntro),
                (GameMode::Classic, GameScene::GameOver),
                (GameMode::Adventure, GameScene::AdventureIntro),
                (GameMode::Adventure, GameScene::CutsceneLuigi),
                (GameMode::Adventure, GameScene::CutsceneBrinstar),
                (GameMode::ClassicEnding, GameScene::TrophyFall),
                (GameMode::ClassicEnding, GameScene::StaffRoll),
                (GameMode::ClassicEnding, GameScene::EndingMovie),
                (GameMode::ClassicEnding, GameScene::Congratulations),
                (GameMode::Tournament, GameScene::TournamentSetup),
                (GameMode::Tournament, GameScene::TournamentBracket),
                (GameMode::Tournament, GameScene::TournamentAlt),
                (GameMode::Tournament, GameScene::StageSelect),
                (GameMode::Tournament, GameScene::Results),
                (GameMode::Boot, GameScene::MemCard),
                (GameMode::ProgressiveScan, GameScene::ProgressiveScan),
                (GameMode::Debug, GameScene::DebugMenu),
            ] {
                check(&mut run, mode, scene, false);
            }

            // Exhaustive check across every mode state in the registry.
            for mode in &MODES {
                for (i, st) in mode.states.iter().enumerate() {
                    run.game_mut().machine.scene_info = Some((mode.kind.id(), i as u8));
                    let want = matches!(
                        st.scene,
                        GameScene::Vs | GameScene::SuddenDeath | GameScene::Training
                    );
                    assert_eq!(
                        run.is_match_scene(),
                        want,
                        "{:?} state {} ({:?})",
                        mode.kind,
                        st.id,
                        st.scene
                    );
                }
            }
        });
    }
}
