//! A console session from power-on: the boot (`main`), then the game modes' scenes, each engine
//! tick taking the controllers the session reads. Everything the console's platform hands the
//! game is an explicit input ([`Setup`], [`Console`]): the memory card, the disc's pace, whether
//! the DSP mixes sound, the real-time clock, the video interface's DTV status, and every
//! `PADRead`'s controllers, in the order the game reads them.
//!
//! [`Session::boot`] runs `main` to the first scene loop and stops at the first function no
//! port covers yet, naming it, as a match does (`code::unported_call`). Each
//! [`Session::step_tick`] runs an engine tick of the scene, and when a scene has ended, first
//! the modes' loops to the next scene (`gm::machine`). A session taken up from a state (an
//! imported trace tick, [`Session::resume`]) plays on with [`Session::step_tick`].

use crate::game::gr::GrKind;
use crate::game::mirror::Narrow;
use melee_data::archive::{Archive, Archives};

use super::gm::scene;
use super::state::{Game, Ruleset, Running};
use super::vs_match::{DiscFile, Frame};
use crate::audio::boot::{BootTimes, console_boot_delay};
use crate::audio::clock::{DiscSpeed, TB_HZ};
use crate::audio::dsp::DspModel;
use crate::game::ft::CharacterKind;
use crate::game::ft::FighterKind;
use crate::game::gm::{GameMode, GameScene};
use crate::game::pl::player::PlayerKind;
use crate::input::controller::PadData;
use crate::input::pad::{ERR_NONE, ERR_NOT_READY, ERR_TRANSFER};
use crate::lb::save::{CardDevice, CardLent, CardSlot};

/// What a session starts with besides its controllers: the console's setup.
#[derive(melee_derive::CloneFrom, Debug)]
pub struct Setup {
    /// How fast the disc reads (`vs_match::Settings::disc`).
    pub disc: DiscSpeed,
    /// Which DSP model the voices follow (`vs_match::Settings::dsp`).
    pub dsp: DspModel,
    /// The memory card in slot A as the session found it (its raw image), or none. The game
    /// reads and writes it through the native save (`lb::save`); the session keeps it as the
    /// console's device.
    pub card: Option<Vec<u8>>,
    /// The real-time clock at power-on, in time base ticks from 2000-01-01 (the OS's epoch):
    /// what the boot sets the time base to (ssbm-rs's `Regs::tb_power_on`, `SSBMINP1`
    /// version 2's `power_on`). It is an offset only the code's reads of the time base add
    /// (`OSGetTime`, `OSGetTick`, and the alarms' grid, [`crate::audio::clock::Clock::tb_power_on`]):
    /// the timeline still counts from power-on, so it moves no hardware timing. It reaches
    /// gameplay: the boot seeds the random seed from the time base's low word (`OSGetTick`)
    /// and the title draws from it once for each second of the clock's minute
    /// (`gmTitle_801A165C`).
    pub power_on: u64,
    /// The video interface's DTV status (`VIGetDTVStatus`): whether the console can show
    /// progressive scan, which with B held at power-on (or the SRAM's setting) asks for it.
    pub dtv: bool,
    /// The SRAM's flags (`OSSram::flags`), which the boot reads: 0x04 stereo
    /// (`OSGetSoundMode`, the synth's mode) and 0x80 progressive scan
    /// (`OSGetProgressiveMode`). The SRAM's language isn't here: Melee's is the save's.
    pub sram_flags: u8,
    /// The card pulled out of slot A at the start of a video field and put back at the
    /// start of another, or never (ssbm-rs's `CARD_REMOVE=F[,G]`).
    pub card_pull: Option<(u64, Option<u64>)>,
    /// The memory card in slot B as the session found it (ssbm-rs's `--card-b`), or none.
    pub card_b: Option<Vec<u8>>,
    /// The card pulled out of slot B and put back (ssbm-rs's `CARD_REMOVE_B=F[,G]`).
    pub card_b_pull: Option<(u64, Option<u64>)>,
    /// The developer setting that raises the debug level (milestone 5's task 19), none on a
    /// retail disc's console, the default. A session's own input, never a replay's.
    pub develop: Option<Develop>,
    /// The ruleset the session runs from power-on (`SSBMINP1`'s flag
    /// [`super::inputs::SLIPPI_RULESET`], ssbm-rs's `--ruleset`): Vanilla, or Slippi's, which
    /// runs with no memory card and no developer setting ([`Session::new`] refuses them).
    pub ruleset: Ruleset,
}

/// The debug level a developer setting raises `DbLevel` to, as ssbm-rs's runner does
/// (`--develop N`, `DBLEVEL=N`): from `db_InitScreenshot` on, after the boot's own
/// `gmMain_8015FDA4` set retail's level from the disc (no `/develop.ini`) and its USB host
/// check read it. The debug menus and the match's develop tools are reached past it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Develop {
    /// `DbLevel` (`DbLKind`: 0 Master, 1 NoDebugRom, 2 DebugDevelop, 3 DebugRom, 4 Develop).
    pub level: i32,
    /// Whether `/develop.ini` counts as found (`db_804D6B20`), as on a development disc and
    /// under ssbm-rs's `--develop`: at levels 3 and 4 the save's load then runs HAL's debug
    /// unlock-all (`gmMainLib_8015FA34`), which the game saves. `DBLEVEL=N` leaves it clear.
    pub ini: bool,
}

/// The SRAM flags of ssbm-rs's console, as Dolphin initializes them: stereo, setup done,
/// bit 5 (`SSBMINP1` version 1's).
pub const SRAM_FLAGS_DEFAULT: u8 = 0x2C;
/// `OSSram::flags`' stereo bit (`OSGetSoundMode`) and progressive scan bit
/// (`OSGetProgressiveMode`).
pub const SRAM_STEREO: u8 = 0x04;
pub const SRAM_PROGRESSIVE: u8 = 0x80;

impl Default for Setup {
    /// ssbm-rs's console with no card: Slippi's fast disc speed, the clock at 2000-01-01, no
    /// component cable, its SRAM's flags.
    fn default() -> Self {
        Setup {
            disc: DiscSpeed::default(),
            dsp: DspModel::default(),
            card: None,
            power_on: 0,
            dtv: false,
            sram_flags: SRAM_FLAGS_DEFAULT,
            card_pull: None,
            card_b: None,
            card_b_pull: None,
            develop: None,
            ruleset: Ruleset::Vanilla,
        }
    }
}

/// The console's card device for `setup`: a card in at power-on was seen by the OS's
/// probes at boot.
fn card_device(setup: &Setup) -> CardDevice {
    // The tenth of a second the OS's first probe at boot (`OSInit`'s `EXIInit`, at the boot's
    // start: `audio::boot::console_boot_delay`) saw a card at, as `__EXIProbe` counts them
    // on the code's time base.
    let slot = |image: &Option<Vec<u8>>, pull: Option<(u64, Option<u64>)>, b: bool| {
        let card = image.as_ref().map(|image| {
            melee_save::Card::from_image(image.clone()).expect("a 59-block card's image")
        });
        let seen = card
            .as_ref()
            .map_or(0, |_| crate::lb::save::probe_tenths(0, setup.power_on));
        // ssbm-rs's console: slot A keeps Dolphin's flash ID; slot B takes the one that
        // formatted its card, as Dolphin's `SetCardFlashID` does.
        let console = match card.as_ref() {
            Some(c) if b => melee_save::Console::ssbm_rs_slot_b(c),
            _ => melee_save::Console::ssbm_rs(),
        };
        CardSlot {
            card,
            console,
            pull: pull.map(|(out, back)| (field_start(out), back.map(field_start))),
            probe_start: seen,
            attached: false,
            // The OS's probes at boot read slot A's card's ID as it settled; nothing reads
            // slot B's before the game's first probe of it that finds it settled.
            id_time: if b { 0 } else { seen },
            extint_seen: 0,
            lost: false,
        }
    };
    CardDevice {
        slots: [
            slot(&setup.card, setup.card_pull, false),
            slot(&setup.card_b, setup.card_b_pull, true),
        ],
        waits: setup.card.is_some() || setup.card_b.is_some(),
        time_offset: setup.power_on,
        // Nothing before the first mount asks for the font encoding.
        font_encode_known: false,
        work_area: 0,
    }
}

/// The start of video field `n` on the time base (ssbm-rs's `field_start`: NTSC's
/// 60000/1001 fields a second).
pub fn field_start(n: u64) -> u64 {
    (u128::from(n) * u128::from(TB_HZ) * 1001 / 60_000) as u64
}

/// What the game asks the console's platform for as it runs.
pub trait Console {
    /// The controllers of the next `PADRead`, in the order the game reads them: the boot's
    /// (`db_GetGameLaunchButtonState`) and each of the pad alarm's (`HSD_PadRenewRawStatus`).
    fn read_pads(&mut self) -> PadData;
    /// A disc file's entry number, none if the disc hasn't it (`DVDConvertPathToEntrynum`).
    fn entrynum(&mut self, path: &str) -> Option<i32>;
    /// A disc file's bytes and entry number, for the frontend's loads before the session
    /// runs.
    fn file(&mut self, path: &str) -> DiscFile;
    /// The bytes a disc read of a file brings past its end, the disc's next bytes up to its
    /// length rounded up to 32, which the heap's image takes as the file's block's tail (none
    /// where the console doesn't give them: unknown).
    fn file_after(&mut self, path: &str) -> Vec<u8> {
        let _ = path;
        Vec::new()
    }
    /// A disc file's entry number and size (`DVDFastOpen`'s), for the preload cache's reads of
    /// files the simulation only times.
    fn file_info(&mut self, path: &str) -> (i32, u32) {
        let f = self.file(path);
        (f.entrynum, f.bytes.len() as u32)
    }
    /// Gives back the last `n` reads [`Console::read_pads`] handed out, which the next reads
    /// hand out again. Retained for trait compatibility; [`with_feed`] reads lazily on demand.
    fn unread(&mut self, n: usize) {
        assert!(n == 0, "this console can't give back {n} reads");
    }
    /// Whether this console can read new files from the disc during a step. Speculative
    /// prediction consoles return `false` so predicted ticks skip post-tick lazy loads that
    /// aren't needed for the predicted frame.
    fn can_read_disc(&self) -> bool {
        true
    }
    /// Hints that the session will soon need the disc file at `path`, allowing a live player
    /// console to read and pre-parse it on a background thread before a deterministic barrier
    /// tick ingests it.
    fn prefetch(&mut self, _path: &str) {}
    /// Marks existing background prefetches stale at the start of a scene transition so files
    /// prefetched for the incoming scene (such as the opening movie) survive its load barrier
    /// while unconsumed prefetches from abandoned submenus are swept at
    /// [`Console::end_scene_transition`].
    fn begin_scene_transition(&mut self) {}
    /// Releases any background prefetches still marked stale after the next scene has entered
    /// (neither consumed nor re-requested during the transition).
    fn end_scene_transition(&mut self) {}
    /// Returns an off-thread pre-parsed `.dat`/`.usd` archive `(entrynum, byte_len, archive)` if
    /// already cached by the host prefetcher, avoiding synchronous disc read and parse work at
    /// deterministic load barriers without changing `ArchiveId` assignment order or `StateEq`.
    fn prefetched_archive(&mut self, _path: &str) -> Option<(i32, u32, Archive)> {
        None
    }
}

type ConsolePtr = std::ptr::NonNull<dyn Console + 'static>;

thread_local! {
    /// The console lent to the current session step ([`with_feed`]), for the game's own
    /// `PADRead`s in its code ([`direct_read`]) as well as the step's polls.
    static FEED: std::cell::Cell<Option<ConsolePtr>> = const { std::cell::Cell::new(None) };
}

/// Runs `f` with `console` installed as the step's lazy `PADRead` source so `f`'s closure and
/// the game's [`direct_read`] pull from [`Console::read_pads`] on demand, restoring the previous
/// thread-local console on return or unwind.
pub fn with_feed<R>(
    console: &mut dyn Console,
    f: impl FnOnce(&mut dyn FnMut() -> PadData) -> R,
) -> R {
    // SAFETY: `ptr` is only dereferenced on this thread while `Guard` is live on the stack,
    // strictly within the lifetime of `console`, and `Guard::drop` restores `prev` even on unwind.
    // `direct_read` clears `FEED` around each `read_pads` call so no aliased `&mut` can exist.
    #[allow(clippy::transmute_ptr_to_ptr)]
    let ptr: ConsolePtr = unsafe {
        std::ptr::NonNull::new_unchecked(std::mem::transmute::<
            *mut (dyn Console + '_),
            *mut (dyn Console + 'static),
        >(console as *mut (dyn Console + '_)))
    };
    struct Guard(Option<ConsolePtr>);
    impl Drop for Guard {
        fn drop(&mut self) {
            FEED.with(|c| c.set(self.0));
        }
    }
    let prev = FEED.with(|c| c.replace(Some(ptr)));
    let _guard = Guard(prev);
    f(&mut direct_read)
}

/// The controllers of the console's next `PADRead` within a session's step: the game's own
/// reads (`HSD_PadRenewStatus`) and the step's polls.
pub fn direct_read() -> PadData {
    let mut ptr = FEED.with(|c| {
        c.replace(None)
            .expect("a PADRead outside a session's step isn't ported")
    });
    struct Restore(ConsolePtr);
    impl Drop for Restore {
        fn drop(&mut self) {
            FEED.with(|c| c.set(Some(self.0)));
        }
    }
    let _restore = Restore(ptr);
    // SAFETY: `ptr` was installed by an active `with_feed` on this thread and temporarily removed
    // from `FEED` above so there is no re-entrant aliasing while `read_pads` runs.
    unsafe { ptr.as_mut().read_pads() }
}

/// A running session: the game's state, the archives it has loaded, the console's setup and
/// its memory card.
#[derive(melee_derive::CloneFrom, Debug)]
pub struct Session {
    pub game: Game,
    pub data: Archives,
    pub setup: Setup,
    /// The memory cards in slots A and B and the console's card library's settings (each
    /// slot's flash ID): the console's, lent to each step.
    pub card: Option<CardDevice>,
    /// The files read for opponents joining mid-match, which a rollback's replay takes again.
    pub joiner_files: super::vs_match::JoinerFiles,
    /// While a live match of the Slippi ruleset runs (`game::live`): the menus' session set
    /// aside, its game and archives, which `game` and `data` (the match's own) give back to
    /// when the match's scene ends.
    pub aside: Option<Box<Aside>>,
    /// The live match's own archives by name, as its start loaded them (`vs_match::Match`'s
    /// `files`), while it runs.
    pub live_files: Vec<(String, melee_data::archive::ArchiveId)>,
    /// Whether a live match runs the allocator model, laid out as Slippi's playback lays out
    /// its heap (`Layout::slippi_playback`): the oracle's, which compares the match's addresses
    /// with the console's run. Off by default, as in the player (design call 8 of
    /// `docs/slippi-ruleset.md`, [`super::vs_match::Settings::live`]); the menus' session
    /// always runs the model.
    pub live_model: bool,
    /// Whether a live match follows playback's camera beside its own
    /// (`Game::follow_playback_camera`): the oracle's, off in the player.
    pub follow_playback_camera: bool,
    /// The song [`Session::read_song`] last looked up and its entry number: not state, a
    /// memo of the disc's file table, so a tick whose song the music stream has already asks
    /// the disc nothing.
    pub song_read: Option<([u8; 0x40], i32)>,
    /// Digest of `(image_reads, active preload cache entries, loaded archive count)` last ensured
    /// by [`Session::ensure_image_preload_reads`]: not state, lets steady-state ticks skip
    /// scanning the 80-entry preload table and archive list.
    preload_image_digest: Option<u64>,
    /// Memo of `(TyDataf.dat serial, files.archives digest)` when all trophy model archives are
    /// known present: not state, lets steady-state Trophy Lottery/Gallery ticks skip ~43k linear
    /// archive name scans per tick.
    trophy_models_all_present: Option<(u64, u64)>,
    /// Memo of `(TyDataf.dat serial, files.archives digest, scope digest)` after pre-barrier
    /// trophy prefetch hints have already been issued for the current scene state.
    trophy_models_prefetched: Option<(u64, u64, u64)>,
}

/// The menus' session set aside across a live match's scene ([`Session::aside`]): its game
/// as the VS scene's entry began, and the console's preload cache as the entry left it, with
/// the timeline then (its copy alarms' times): the cache stays out of the live match's audio
/// (`Audio::take_up`), and the menus' session takes it back at the handback, the reads the
/// entry waited for in.
#[derive(melee_derive::CloneFrom, Debug)]
pub struct Aside {
    pub game: Game,
    pub data: Archives,
    pub cache: Option<crate::lb::dvd::Dvd>,
    pub cache_clock: Option<crate::audio::clock::Clock>,
    /// What the console's VS scene's entry left that the live match doesn't start with
    /// (`live::ConsoleAt`), for the statics the menus' session takes back
    /// (`Game::take_match_statics`).
    pub console: super::live::ConsoleAt,
}

/// `DbLevel` before `main` sets it: `DbLKind_NoDebugRom`, as the executable's data holds it.
const DB_NO_DEBUG_ROM: i32 = 1;
/// `DbLKind_Master`, a retail disc's level.
const DB_MASTER: i32 = 0;

/// The disc files a session's ported scenes load, which the frontend reads before the session
/// starts: each scene's archives, and the preload cache's files (whose sizes it reads by).
pub const FILES: &[&str] = &[
    "LbRb.dat",
    "LbMcGame.usd",
    "NtMemAc.usd",
    "NtMsgWin.dat",
    "SdMsgBox.usd",
    "EfMnData.dat",
    "EfCoData.dat",
    "ItCo.usd",
    "IfAll.usd",
    "TyDatai.usd",
    "GmTtAll.usd",
    "NtProge.dat",
    "SdProge.usd",
    "LbMcSnap.usd",
    "MnMaAll.usd",
    "SdMenu.usd",
    // The menus in Japanese, which the language options change to.
    "MnMaAll.dat",
    "SdMenu.dat",
    "IfAll.dat",
    "NtMemAc.dat",
    "SdMsgBox.dat",
    "SdProge.dat",
    "SdToy.dat",
    "GmEvent.dat",
    "LbAd.dat",
    // The character and stage selects'.
    "MnSlChr.usd",
    "MnExtAll.usd",
    "SdSlChr.usd",
    "MnSlMap.usd",
    // The special messages' interface's.
    "IfPrize.usd",
    "SdPrize.usd",
    "IfPrize.dat",
    "SdPrize.dat",
    // The sound test debug mode's lists.
    "SmSt.dat",
    // The match's develop tools' names, at the debug ROM's level.
    "DbCo.dat",
    // The challenger approach's screen, in either language.
    "NtAppro.usd",
    "NtAppro.dat",
    // A match's (the attract loop's): `vs_match::Match::start`'s list.
    "LbRf.dat",
    "PdPm.dat",
    "GmPause.usd",
    // The pause screen's in Japanese, the saved language a match takes it in.
    "GmPause.dat",
    "SdIntro.dat",
    "IfCoGet.dat",
    "LbBf.dat",
    // Camera Mode's: its strings and its menu's models.
    "SdVsCam.usd",
    "IfVsCam.usd",
    "SdVsCam.dat",
    "IfVsCam.dat",
    // Training's: its strings and its menu's models.
    "SdTrain.usd",
    "GmTrain.usd",
    "SdTrain.dat",
    "GmTrain.dat",
    // The trophy screens' (the trophies' own models, which `TyDataf.dat` names, after).
    "TyDatai.dat",
    "TyDataf.dat",
    "TyMnView.usd",
    "TyMnView.dat",
    "TyMnBg.dat",
    "TyMnInfo.usd",
    "TyMnInfo.dat",
    "TyLight.dat",
    "TyStand.dat",
    "SdToy.usd",
    "SdToyExp.usd",
    "SdToyExp.dat",
    "TyMnFigp.usd",
    "TyMnFigp.dat",
    // The collection's: its scene and its categories' models.
    "TyMnDisp.usd",
    "TyMnDisp.dat",
    "TyQuesD.dat",
    "TyMycCmA.dat",
    "TyMycCmB.dat",
    "TyMycCmC.dat",
    "TyMycCmD.dat",
    "TyMycCmE.dat",
    "TyMycR1A.dat",
    "TyMycR1B.dat",
    "TyMycR1C.dat",
    "TyMycR1D.dat",
    "TyMycR1E.dat",
    "TyMycR2A.dat",
    "TyMycR2B.dat",
    "TyMycR2C.dat",
    "TyMycR2D.dat",
    "TyMycR2E.dat",
    "TyMapA.dat",
    "TyMapB.dat",
    "TyMapC.dat",
    "TyMapD.dat",
    "TyMapE.dat",
    "TySeriA.dat",
    "TySeriB.dat",
    "TySeriC.dat",
    "TySeriD.dat",
    "TySeriE.dat",
    "TyEtcA.dat",
    "TyEtcB.dat",
    "TyEtcC.dat",
    "TyEtcD.dat",
    "TyEtcE.dat",
    "TyPokeA.dat",
    "TyPokeB.dat",
    "TyPokeC.dat",
    "TyPokeD.dat",
    "TyPokeE.dat",
    "TyItemA.dat",
    "TyItemB.dat",
    "TyItemC.dat",
    "TyItemD.dat",
    "TyItemE.dat",
    "TyStandD.dat",
    // Tournament mode's: its scenes, its bracket's boxes and its strings.
    "GmTou1p.usd",
    "GmTou2p.usd",
    "GmTou3p.usd",
    "GmTou4p.usd",
    "TmBox.dat",
    "SdTou.usd",
    // The selects in Japanese, the saved language they take.
    "MnSlChr.dat",
    "MnExtAll.dat",
    "SdSlChr.dat",
    "MnSlMap.dat",
    // The single-player endings': game over's (its coin counter, turning stand and the
    // trophy's stand) and coming soon's.
    "GmGover.dat",
    "GmGoCoin.dat",
    "GmGoAnim.dat",
    "GmRgStnd.dat",
    "IfComSn.dat",
    // The single-player stage clear screen's scene and its two fonts, in either language.
    "GmRegClr.dat",
    "SdClr.usd",
    "SdClr.dat",
    "SdDec.usd",
    "SdDec.dat",
    // The Home-Run Contest's "no contest" sign and distance counter, in either language.
    "IfHrNoCn.usd",
    "IfHrReco.usd",
    "IfHrNoCn.dat",
    "IfHrReco.dat",
    // Multi-Man Melee's hordes' tables (`gm_80182174`).
    "GmKumite.dat",
];

/// The songs the ported scenes play (`lbAudioAx_80023F28`) but a match's stage's and the sound
/// test's, which [`Session::read_song`] reads as the stage or the test starts them: the
/// opening movie's, the menus' two, How to Play's, the Special Movie's and the lottery's, the
/// special messages' three, the results screen's fanfares (`ff_dk.hps` to `ff_yoshi.hps`,
/// each character's), which the screen's entry starts, Tournament's bracket's two, the
/// challenger approach's, game over's two, and the single-player stage clear's two
/// (`ff_1p01.hps`, `ff_1p02.hps`).
pub const SONGS: &[usize] = &[
    0x3E, 0x34, 0x36, 0x24, 0x52, 0x35, 0x43, 0x44, 0x45, 0x0D, 0x0E, 0x0F, 0x10, 0x11, 0x13, 0x14,
    0x15, 0x16, 0x17, 0x18, 0x19, 0x1D, 0x5D, 0x5E, 0x48, 0x05, 0x20, 0x0A, 0x0B,
];

/// The movies the ported scenes play (`lbMthp`), read whole before the session starts.
pub const MOVIES: &[&str] = &[
    super::gm::opening::MOVIE,
    super::gm::howto::HOWTO_MOVIE,
    super::gm::howto::OMAKE_MOVIE,
];

/// A time base read's time on ssbm-rs's clock, and a hardware register's.
pub(crate) const TB_READ: u64 = 16;
pub(crate) const REG_READ: u64 = 8;

/// The sound bank, in the US language's directory (the disc has `usa.ini`).
const SOUND_BANK: &str = "audio/us/smash2.sem";
const SOUND_BANK_JP: &str = "audio/smash2.sem";

impl Session {
    /// The console at power-on: nothing of the game has run, and memory holds what the
    /// executable's data holds.
    pub fn new(setup: Setup) -> Session {
        if !setup.ruleset.allows_develop() {
            assert!(
                setup.develop.is_none(),
                "the developer setting is Vanilla's only"
            );
        }
        let has_card = setup.card.is_some() || setup.card_b.is_some();
        // The ruleset's codes, from power-on: its gameplay rules in every match, and when no
        // memory card is inserted its general codes in the unlock getters and Skip Memcard
        // Prompt (`gm::memcard`). With a memory card under Slippi, the card's own save and
        // unlocks drive menus, progression, and match unlocks.
        let mut game = Game {
            ruleset: setup.ruleset,
            rules: setup.ruleset.rules(),
            ..Game::default()
        };
        if setup.ruleset.runs_general_codes() && !has_card {
            game.gm.unlocks.codes = super::gm::code::ALL;
        }
        game.gm.db_level = DB_NO_DEBUG_ROM;
        // What the executable's data holds that the comparison reads: the stage selected
        // (`selected_stage`, Fountain of Dreams) and the camera's default field of view
        // (`cm_803BCCA0`'s, 38 degrees).
        game.gr.set_stage_kind(2);
        game.camera.set_default_fov(38.0);
        game.audio.disc = setup.disc;
        game.audio.dsp = setup.dsp;
        // The heap's memory as the scenes leave it, for a match's leftovers.
        game.objs.heap.image = crate::hsd::image::Image::power_on();
        let card = Some(card_device(&setup));
        Session {
            game,
            data: Archives::default(),
            setup,
            card,
            joiner_files: Default::default(),
            aside: None,
            live_files: Vec::new(),
            live_model: false,
            follow_playback_camera: false,
            song_read: None,
            preload_image_digest: None,
            trophy_models_all_present: None,
            trophy_models_prefetched: None,
        }
    }

    /// Takes up a session from a state: one imported from a trace tick's end, say. Its
    /// timeline takes the setup's clock at power-on.
    pub fn resume(mut game: Game, data: Archives, setup: Setup) -> Session {
        // The ruleset's gameplay rules, which no import reads (its general codes and UCF's
        // buffer come from the state's memory).
        game.ruleset = setup.ruleset;
        game.rules = setup.ruleset.rules();
        game.audio.power_on = setup.power_on;
        game.audio.mono = setup.sram_flags & SRAM_STEREO == 0;
        if let Some(c) = game.audio.clock.as_mut() {
            c.tb_power_on = setup.power_on;
        }
        let card = Some(card_device(&setup));
        Session {
            game,
            data,
            setup,
            card,
            joiner_files: Default::default(),
            aside: None,
            live_files: Vec::new(),
            live_model: false,
            follow_playback_camera: false,
            song_read: None,
            preload_image_digest: None,
            trophy_models_all_present: None,
            trophy_models_prefetched: None,
        }
    }

    /// Reads the boot's files and populates disc metadata (`files.entries`, `Dvd::sizes`,
    /// `Dvd::names`) for all known session files before the session runs; non-boot archives,
    /// trophy models, movies, songs, sound banks, and fighter effect files are loaded lazily
    /// when a scene or submenu needs them.
    fn load_files(&mut self, console: &mut dyn Console) -> crate::lb::audio::SoundBank {
        let progressive = self.setup.sram_flags & SRAM_PROGRESSIVE != 0;
        let prog_first = self.setup.dtv
            && (self.game.gm.launch_buttons & crate::input::pad::BUTTON_B != 0 || progressive);
        let has_card = self.setup.card.is_some() || self.setup.card_b.is_some();

        let file = console.file(SOUND_BANK);
        let bank = crate::lb::audio::SoundBank {
            len: file.bytes.len() as u32,
            entrynum: file.entrynum,
            archive: self.data.add(Archive::raw(&file.bytes)),
        };
        // Japanese's sound bank: only needed at boot if a memory card may hold a Japanese save;
        // otherwise loaded lazily when entering the Language/Erase options.
        let bank_jp = has_card.then(|| {
            let file = console.file(SOUND_BANK_JP);
            crate::lb::audio::SoundBank {
                len: file.bytes.len() as u32,
                entrynum: file.entrynum,
                archive: self.data.add(Archive::raw(&file.bytes)),
            }
        });
        // The executable's data the dummy stage points into (the results screen's).
        self.game.gr.set_defaults(
            self.data
                .add(Archive::parse(&super::gr::exe_data::FILE).expect("the executable's data")),
        );
        self.game.audio.lang_banks = [bank_jp, Some(bank)];
        // Only the five banks `lbAudioAx_80028690` loads at boot (plus Japanese's four when a
        // card could switch the language during the memory card scene); all other `.ssm` banks
        // load lazily on demand.
        for slot in [0usize, 0x33, 1, 0x36, 2] {
            self.ensure_ssm_slot(slot, true, console);
        }
        if has_card {
            for slot in [0x33usize, 1, 0x36, 2] {
                self.ensure_ssm_slot(slot, false, console);
            }
        }
        let mut sizes = Vec::new();
        for &name in FILES {
            if is_boot_file(name, prog_first, has_card) {
                let file = console.file(name);
                let len = file.bytes.len() as u32;
                let a = Archive::parse_in(&file.bytes, &console.file_after(name))
                    .unwrap_or_else(|e| panic!("{name}: {e:?}"));
                let id = self.data.add(a);
                let files = &mut self.game.ft.data.files;
                files.entries.push((name.to_owned(), file.entrynum, len));
                files.archives.push((name.to_owned(), id));
                sizes.push((file.entrynum, len));
            } else {
                let (entrynum, len) = console.file_info(name);
                self.game
                    .ft
                    .data
                    .files
                    .entries
                    .push((name.to_owned(), entrynum, len));
                sizes.push((entrynum, len));
            }
        }
        // The trophies' models, each a file `TyDataf.dat`'s tables name (`ToyModelFile`): record
        // FST metadata at boot and defer reading/parsing the 293+ model archives until a trophy
        // or ending scene needs them.
        for name in all_trophy_model_names(&self.game, &self.data) {
            let (entrynum, len) = console.file_info(&name);
            self.game.ft.data.files.entries.push((name, entrynum, len));
            sizes.push((entrynum, len));
        }
        // The files a game cache can preload, by entry and size: the preload cache only times
        // their reads.
        let mut names = Vec::new();
        for name in crate::lb::dvd::game_cache_files() {
            let (entrynum, len) = console.file_info(&name);
            if !sizes.iter().any(|s| s.0 == entrynum) {
                sizes.push((entrynum, len));
            }
            names.push((name, entrynum));
        }
        self.game.audio.dvd = Some(crate::lb::dvd::Dvd {
            sizes: crate::state_eq::Shared::new(sizes),
            names: crate::state_eq::Shared::new(names),
            ..Default::default()
        });
        // Songs (`SONGS`) load lazily on scene entry or via `read_song`.
        // Common/menu effects (`EfCoData.dat`, `EfMnData.dat`) are already loaded above; record
        // FST metadata for fighter/Kirby effect files and defer reading/parsing until a match,
        // cutscene, or joiner needs them.
        for (i, f) in super::ef::FILES.iter().enumerate() {
            if let Some((name, _)) = f {
                if let Some(id) = self.game.ft.data.files.archive_id(name) {
                    self.game.ef.files[i] = Some(id);
                } else {
                    let (entrynum, len) = console.file_info(name);
                    self.game
                        .ft
                        .data
                        .files
                        .entries
                        .push(((*name).to_owned(), entrynum, len));
                }
            }
        }
        // Movies (`MOVIES`): load the opening movie (`MvOpen.mth`) at boot because every boot
        // transitions into OpeningMovie right after MemCard/ProgressiveScan and reading its ~150 MiB
        // payload mid-stream would starve the audio ring; defer How to Play and Special Movie until
        // their scenes or the Gallery submenu need them.
        for &name in MOVIES {
            if name == super::gm::opening::MOVIE {
                let file = console.file(name);
                let len = file.bytes.len() as u32;
                let id = self
                    .data
                    .find_raw(&file.bytes)
                    .unwrap_or_else(|| self.data.add(Archive::raw_owned(file.bytes)));
                self.game.audio.devcom.files.push((file.entrynum, id));
                self.game
                    .ft
                    .data
                    .files
                    .entries
                    .push((name.to_owned(), file.entrynum, len));
            } else {
                let (entrynum, len) = console.file_info(name);
                self.game
                    .ft
                    .data
                    .files
                    .entries
                    .push((name.to_owned(), entrynum, len));
            }
        }
        bank
    }

    /// The boot, `main`, to the first scene loop's start: the launch buttons, the debug
    /// level, HSD's setup, the random seed, the audio library, the pads' alarm, the game's
    /// libraries, the game's data reset, then the modes' loop to its first scene. It stops at
    /// the first function no port covers yet. `OSInit`, `VIInit`, `DVDInit`, `PADInit`,
    /// `CARDInit` and `OSInitAlarm` set up the console's own libraries, which the platform
    /// replaces: what they would read is the session's inputs.
    pub fn boot(&mut self, console: &mut dyn Console) {
        let _fp = super::vs_match::FpModeGuard::enter(self.setup.ruleset.fp_mode());
        let g = &mut self.game;
        g.gm.launch_buttons = launch_buttons(console);
        g.gm.db_level = db_level(g.gm.db_level, console);
        // `OSGetConsoleSimulatedMemSize` is 24 MB on a retail console, which leaves the arena
        // alone; `arena_size` only goes into the boot's report. HSD's setup
        // (`HSD_SetInitParameter`, the frame buffers and the GX FIFO, `HSD_InitComponent`'s
        // heaps and libraries, `GXSetMisc`) is the platform's video and the allocator
        // model's: the OS heaps it makes are the model's layouts (`hsd::heap`).
        let bank = self.load_files(console);
        let g = &mut self.game;
        // `*HSD_RandSeedPtr = OSGetTick()`: the time base's low word, on the code's time base
        // (the clock at power-on and the time since).
        let card_in = self.card.as_ref().is_some_and(|c| c.card().is_some());
        let card_b_in = self
            .card
            .as_ref()
            .is_some_and(|c| c.slots[1].card.is_some());
        let delay = if card_in {
            console_boot_delay(self.setup.power_on)
        } else {
            0
        };
        let tb = self.setup.power_on.wrapping_add(BootTimes::SEED + delay);
        g.objs.rng.seed = tb as u32;
        g.audio.boot_delay = delay;
        g.audio.console = true;
        g.audio.power_on = self.setup.power_on;
        g.audio.mono = self.setup.sram_flags & SRAM_STEREO == 0;
        self.with_card(|s| {
            let lent = s.game.lend_model();
            let mut r = Running {
                game: &mut s.game,
                data: &s.data,
            };
            let progressive = s.setup.sram_flags & SRAM_PROGRESSIVE != 0;
            let develop = s.setup.develop;
            r.boot_main(
                &bank,
                [card_in, card_b_in],
                (s.setup.dtv, progressive),
                develop,
                console,
            );
            lent.give_back(&mut s.game.objs.heap);
        });
    }

    /// Lends `self.card` for the duration of `f`, returning it on unwind as well if no card
    /// operation was interrupted mid-mutation so exit persistence never loses a consistent card.
    fn with_card<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let card = CardLent::take(&mut self.card);
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(self))) {
            Ok(out) => {
                card.give_back(&mut self.card);
                out
            }
            Err(p) => {
                card.give_back_on_unwind(&mut self.card);
                std::panic::resume_unwind(p);
            }
        }
    }

    /// One engine tick of the running scene, its polls taking the controllers' next reads from
    /// `console`, up to the frame's display pass (where ssbm-rs's state traces sample the
    /// original): the tick's frame without draws, and whether the pass is due
    /// ([`Session::render`]). When the last tick ended its scene, the modes' loops first run
    /// to the next scene.
    pub fn step_tick(&mut self, console: &mut dyn Console) -> (Frame, bool) {
        if self.aside.is_some() {
            if self.game.scene.ending == 0 {
                let _fp = super::vs_match::FpModeGuard::enter(self.active_fp_mode());
                return self.live_tick(console);
            }
            let _fp = super::vs_match::FpModeGuard::enter(self.active_fp_mode());
            self.hand_back();
        }
        let _fp = super::vs_match::FpModeGuard::enter(self.setup.ruleset.fp_mode());
        let stepped = self.with_card(|s| {
            if s.game.scene.ending != 0 {
                s.enter_next_scene(console);
            }
            if s.aside.is_some() {
                return None;
            }
            if console.can_read_disc() {
                s.ensure_image_preload_reads(console);
            }
            let lent = s.game.lend_model();
            let mut r = Running {
                game: &mut s.game,
                data: &s.data,
            };
            let (t, render) = with_feed(console, |read| {
                scene::step_session_tick(&mut r, read, false)
            });
            // The pad alarm's card probes in the tick, which nothing in it looked at since, as
            // the alarm's handler left them (`lb_8001C600`, `lbSnap_8001D2BC`).
            r.card_alarm_probes();
            lent.give_back(&mut s.game.objs.heap);
            Some((t, render))
        });
        let Some((t, render)) = stepped else {
            // The scene entered is a live match's: its first tick is the match's.
            let _fp = super::vs_match::FpModeGuard::enter(self.active_fp_mode());
            return self.live_tick(console);
        };
        // A song a scene started mid-scene (the sound test's): its reads come after the tick.
        self.read_song(console);
        if console.can_read_disc() {
            // Any background sound banks queued during the tick (e.g. Opening's attract demo).
            self.load_wanted_banks(console);
            // Submenu-specific assets (Gallery movies, Sound Test banks, Language/Erase switch,
            // Opening demo banks) loaded after the tick that opens the submenu, before input can
            // trigger use.
            self.load_post_tick_files(console);
        }
        // The files of opponents a single-player match's setup named in the tick.
        {
            let console = std::cell::RefCell::new(&mut *console);
            super::vs_match::load_joiner_files(
                &mut self.game,
                &mut self.data,
                &mut self.joiner_files,
                &mut |n| console.borrow_mut().file(n),
                &mut |n| console.borrow_mut().file_after(n),
            );
        }
        let out = Frame {
            events: std::mem::take(&mut self.game.events),
            pads: t.pads,
            ended: t.ended,
            draws: Vec::new(),
        };
        (out, render)
    }

    /// The modes' loops to the next scene (the card lent): lazy-loads each mode's and scene's
    /// deferred archives, banks, songs, movies, and trophy models right before they are used,
    /// then the pad alarm's reads meanwhile and the scene loop's start.
    fn enter_next_scene(&mut self, console: &mut dyn Console) {
        self.preload_image_digest = None;
        self.trophy_models_all_present = None;
        self.trophy_models_prefetched = None;
        console.begin_scene_transition();
        // 1. End the current scene in three steps: run the scene's `on_exit` first (e.g.
        //    `charsel_on_exit`, which queues background character `.ssm` banks), load wanted banks
        //    before the mode state's `on_exit` runs (1P CSS exits call `load_announcer_bank` ->
        //    `lb_wait_for_banks`, advancing the audio clock across pending bank loads), load any
        //    banks queued by the mode state's `on_exit`, then run `card_game_flush`,
        //    `card_complete_all_tasks`, `mthp_release`, and routing update.
        let lent = self.game.lend_model();
        let ending = with_feed(console, |_| {
            Running {
                game: &mut self.game,
                data: &self.data,
            }
            .step_end_scene_scene_exit()
        });
        lent.give_back(&mut self.game.objs.heap);
        self.load_wanted_banks(console);
        if let Some((mode, scene_mode, state, overridden)) = ending {
            let lent = self.game.lend_model();
            with_feed(console, |_| {
                Running {
                    game: &mut self.game,
                    data: &self.data,
                }
                .step_end_scene_mode_exit(scene_mode, state)
            });
            lent.give_back(&mut self.game.objs.heap);
            self.load_wanted_banks(console);
            let lent = self.game.lend_model();
            with_feed(console, |_| {
                Running {
                    game: &mut self.game,
                    data: &self.data,
                }
                .step_end_scene_flush(mode, scene_mode, overridden)
            });
            lent.give_back(&mut self.game.objs.heap);
        }

        // 2. Run any pending mode transition (`on_unload` + `on_load`) after loading mode files.
        loop {
            let next_mode = match self.game.machine.phase {
                super::gm::machine::Phase::StartMode => Some(self.game.machine.routing.curr_mode),
                super::gm::machine::Phase::ModeLoop { .. }
                    if self.game.machine.pending_mode_change =>
                {
                    Some(self.game.machine.routing.pending_mode)
                }
                _ => None,
            };
            let Some(mode) = next_mode else {
                break;
            };
            self.ensure_mode_files(mode, console);
            let lent = self.game.lend_model();
            with_feed(console, |_| {
                Running {
                    game: &mut self.game,
                    data: &self.data,
                }
                .step_mode_transition()
            });
            lent.give_back(&mut self.game.objs.heap);
            self.load_wanted_banks(console);
        }

        // 3. Resolve the next scene (running `get_override` once), load pre-entry files needed by
        //    `preload_state` or the mode state's `on_enter`, then enter up to `Phase::Entering`.
        let lent = self.game.lend_model();
        let next = with_feed(console, |_| {
            Running {
                game: &mut self.game,
                data: &self.data,
            }
            .resolve_next_scene()
        });
        lent.give_back(&mut self.game.objs.heap);
        if let Some((mode, scene_mode, overridden, scene)) = next {
            self.ensure_pre_enter_files(scene_mode, scene, console);
            self.ensure_image_preload_reads(console);
            let lent = self.game.lend_model();
            with_feed(console, |_| {
                Running {
                    game: &mut self.game,
                    data: &self.data,
                }
                .run_enter_scene(mode, scene_mode, overridden)
            });
            lent.give_back(&mut self.game.objs.heap);
        }
        self.load_wanted_banks(console);

        // 4. Slippi live-match handoff takes over before `finish_entering`.
        if self.game.machine.files_wanted
            && super::live::rebuild_refusal(&Running {
                game: &mut self.game,
                data: &self.data,
            })
            .is_none()
        {
            self.hand_off(console);
            console.end_scene_transition();
            return;
        }

        // 5. Load scene-specific deferred files before `scene_on_enter` (`finish_entering`).
        if let super::gm::machine::Phase::Entering { scene_mode, .. } = self.game.machine.phase
            && let Some(scene) = (Running {
                game: &mut self.game,
                data: &self.data,
            })
            .entering_scene()
        {
            self.ensure_scene_files(scene_mode, scene, console);
        }
        if std::mem::take(&mut self.game.machine.files_wanted) {
            let cutscene = Running {
                game: &mut self.game,
                data: &self.data,
            }
            .vi_scene_files();
            let cutscene = match cutscene {
                Some(f) => Some(f),
                None => Running {
                    game: &mut self.game,
                    data: &self.data,
                }
                .intro_scene_files(),
            };
            let cutscene = match cutscene {
                Some(f) => Some(f),
                None => Running {
                    game: &mut self.game,
                    data: &self.data,
                }
                .intro_allstar_scene_files(),
            };
            if let Some(files) = cutscene {
                let console = std::cell::RefCell::new(&mut *console);
                super::vi::load_scene_files(
                    &mut self.game,
                    &mut self.data,
                    &files,
                    &mut |n| console.borrow_mut().file(n),
                    &mut |n| console.borrow_mut().file_after(n),
                );
            } else {
                self.read_scene_files(console);
            }
        }
        self.ensure_image_preload_reads(console);
        let lent = self.game.lend_model();
        with_feed(console, |_| {
            Running {
                game: &mut self.game,
                data: &self.data,
            }
            .step_finish_entering()
        });
        lent.give_back(&mut self.game.objs.heap);

        // 6. Background banks (e.g. Title's `preload_title_demo`) and songs started by the scene's
        //    entry, before `begin_scene_loop` advances the audio timeline.
        self.load_wanted_banks(console);
        self.read_song(console);
        console.end_scene_transition();
        let lent = self.game.lend_model();
        let mut r = Running {
            game: &mut self.game,
            data: &self.data,
        };
        with_feed(console, |read| r.take_alarm_reads(read));
        r.begin_scene_loop();
        lent.give_back(&mut self.game.objs.heap);
    }

    /// Reads the files the VS scene about to enter loads, or the Result Test's results
    /// screen's.
    fn read_scene_files(&mut self, console: &mut dyn Console) {
        let (start, is_match) = Running {
            game: &mut self.game,
            data: &self.data,
        }
        .scene_files_data();
        if is_match {
            self.read_match_files(&start, console);
        } else {
            let console = std::cell::RefCell::new(&mut *console);
            super::vs_match::load_fighter_files_in(
                &mut self.game,
                &mut self.data,
                &start,
                &mut |n| console.borrow_mut().file(n),
                &mut |n| console.borrow_mut().file_after(n),
            );
            super::vs_match::load_results_files(
                &mut self.game,
                &mut self.data,
                &start,
                &mut |n| console.borrow_mut().file(n),
                &mut |n| console.borrow_mut().file_after(n),
            );
        }
    }

    /// Reads the files a match's scene loads (`files_wanted`): its fighters' (`PlCo.dat`, each
    /// character's data, costume and animations), its stage's and Pokémon Stadium's
    /// transformations', as `vs_match::Match::start` does.
    fn read_match_files(
        &mut self,
        start: &super::structs::StartMeleeData,
        console: &mut dyn Console,
    ) {
        let us = self.game.game_data.saved_language() == super::gm::main_lib::LANG_US;
        // Common match archives (also needed before `console_entry` / `Match::start_reusing`).
        for name in [
            "LbRf.dat",
            "PdPm.dat",
            "SdIntro.dat",
            "IfCoGet.dat",
            "LbBf.dat",
        ] {
            self.ensure_archive(name, console);
        }
        self.ensure_lang_archive(us, "GmPause.usd", "GmPause.dat", console);
        self.ensure_lang_archive(us, "IfAll.usd", "IfAll.dat", console);
        self.ensure_lang_archive(us, "TyDatai.usd", "TyDatai.dat", console);
        // Match `.ssm` sound banks in the active audio language (also reused by `hand_off`).
        let ssm_us = self.game.audio.lb.ssm_stem_pos == 10;
        for slot in super::boot::match_ssm_slots(start) {
            self.ensure_ssm_slot(slot, ssm_us, console);
        }
        // `vs_scene_on_enter` sets `vs.state.is_singleplayer` from `start.rules.opponent_list`
        // after `read_match_files`, so check `opponent_list` here as well.
        if self.game.vs_is_singleplayer() || start.rules.opponent_list.0 != 0 {
            let mut opp_banks = 0u64;
            for k in (0..3).map(|i| self.game.gm.opponents.kind(i)) {
                if k != CharacterKind::NONE as i8 {
                    opp_banks |= crate::lb::audio::character_banks(i32::from(k));
                    if k == CharacterKind::Kirby {
                        opp_banks |= 0x2_0000_4000;
                    }
                }
            }
            self.ensure_ssm_mask(opp_banks, ssm_us, console);
        }
        let grkind = crate::lb::audio::ground_kind(i32::from(start.rules.stkind.raw())) as i32;
        if super::gm::is_1p_mode(&self.game) {
            self.ensure_ssm_slot(4, ssm_us, console);
        }
        if super::gm::is_1p_mode(&self.game) || grkind == GrKind::FigureGet {
            for name in super::ty::collection::DISC_FILES {
                self.ensure_archive(name, console);
            }
        }
        {
            let console = std::cell::RefCell::new(&mut *console);
            super::vs_match::load_fighter_files_in(
                &mut self.game,
                &mut self.data,
                start,
                &mut |n| console.borrow_mut().file(n),
                &mut |n| console.borrow_mut().file_after(n),
            );
            super::vs_match::load_results_files(
                &mut self.game,
                &mut self.data,
                start,
                &mut |n| console.borrow_mut().file(n),
                &mut |n| console.borrow_mut().file_after(n),
            );
        }
        let mut names: Vec<&str> = Vec::new();
        if let Some(name) = super::gr::registry::stage(GrKind::from_raw(grkind)).file(us) {
            names.push(name.trim_start_matches('/'));
        }
        if grkind == super::gr::GrKind::PStadium {
            names.extend(super::gr::pokemon_stadium::FILES);
        }
        for name in names {
            let files = &self.game.ft.data.files;
            if files.archives.iter().any(|a| a.0 == name) {
                continue;
            }
            let file = console.file(name);
            let a = Archive::parse_in(&file.bytes, &console.file_after(name))
                .unwrap_or_else(|e| panic!("{name}: {e:?}"));
            let id = self.data.add(a);
            let files = &mut self.game.ft.data.files;
            files.archives.push((name.to_owned(), id));
            if !files.entries.iter().any(|e| e.0 == name) {
                files
                    .entries
                    .push((name.to_owned(), file.entrynum, file.bytes.len() as u32));
            }
        }
        if grkind == super::gr::GrKind::PStadium {
            for (i, name) in super::gr::pokemon_stadium::FILES.iter().enumerate() {
                let file = self.game.ft.data.files.archive(name);
                self.game.gr.set_stadium_file(i, file);
            }
        }
        // Training's entry loads its menu's files after the stage's song starts, so the
        // stream reads the song inside the entry: its candidates are read ahead.
        let training = Running {
            game: &mut self.game,
            data: &self.data,
        }
        .entering_scene()
            == Some(GameScene::Training);
        // Training's computer players join mid-match as its menu's count asks
        // (`gm_8016EDDC`): the fighters' files of every slot the match may make.
        if training {
            let mut joining = start.clone();
            for p in joining.players.iter_mut().take(4).skip(1) {
                // The 33 character kinds; past them a slot names no one.
                if (0..0x21).contains(&p.ckind.raw()) {
                    p.slot_type = PlayerKind::Cpu.into();
                }
            }
            let console = std::cell::RefCell::new(&mut *console);
            super::vs_match::load_fighter_files_in(
                &mut self.game,
                &mut self.data,
                &joining,
                &mut |n| console.borrow_mut().file(n),
                &mut |n| console.borrow_mut().file_after(n),
            );
        }
        // Classic's horde stages' opponents join in the costumes their setup drew, every one
        // of which the intro's game cache holds (color 0xFF).
        if self.game.game_mode == GameMode::Classic
            && self.game.one_player.classic.base.stage[0] & 8 != 0
        {
            let mut kinds: Vec<i32> = Vec::new();
            for &c in &self.game.gm.opponents.kinds {
                if (0..0x21).contains(&c) {
                    let m = super::pl::player::mapping(CharacterKind::from_raw(i32::from(c)));
                    for k in [m.internal_id, m.extra_internal_id] {
                        if k >= 0 && !kinds.contains(&i32::from(k)) {
                            kinds.push(i32::from(k));
                        }
                    }
                }
            }
            let console = std::cell::RefCell::new(&mut *console);
            super::vs_match::load_kind_files(
                &mut self.game,
                &mut self.data,
                &mut self.joiner_files,
                &kinds,
                &mut |n| console.borrow_mut().file(n),
                &mut |n| console.borrow_mut().file_after(n),
            );
        }
        // Classic's boss stage's start hook loads Crazy Hand's costume for his arrival
        // (`fn_8017C71C`'s `ftLib_LoadFighterCostume`).
        if start.rules.on_match_start
            == Some(super::handles::CodeRef(
                super::gm::one_player_match::BOSS_START,
            ))
        {
            let console = std::cell::RefCell::new(&mut *console);
            super::vs_match::load_kind_files(
                &mut self.game,
                &mut self.data,
                &mut self.joiner_files,
                &[FighterKind::CrazyHand.id()],
                &mut |n| console.borrow_mut().file(n),
                &mut |n| console.borrow_mut().file_after(n),
            );
        }
        // Adventure's matches' start hook loads its joining opponents' fighters whole.
        if start.rules.on_match_start
            == Some(super::handles::CodeRef(
                super::gm::adventure::ON_MATCH_START,
            ))
        {
            let kinds: Vec<i32> =
                super::gm::adventure::match_start_kinds(&self.game, start.rules.stkind.raw())
                    .iter()
                    .filter(|&&k| k != CharacterKind::NONE as i8)
                    .map(|&k| i32::from(k))
                    .collect();
            let console = std::cell::RefCell::new(&mut *console);
            super::vs_match::load_kind_files(
                &mut self.game,
                &mut self.data,
                &mut self.joiner_files,
                &kinds,
                &mut |n| console.borrow_mut().file(n),
                &mut |n| console.borrow_mut().file_after(n),
            );
            // Kirby's hats on Green Greens, and Kirby's data setup's copies (for both the
            // joiners' Kirby costume and P1's own costume when P1 plays Kirby).
            if kinds.contains(&FighterKind::Kirby.id()) {
                let a = self.game.one_player.adventure.base.player;
                let mut costumes =
                    vec![usize::from(a.ckind == CharacterKind::Kirby && a.color == 0)];
                if a.ckind == CharacterKind::Kirby {
                    let p1_color = usize::from(a.color);
                    if !costumes.contains(&p1_color) {
                        costumes.push(p1_color);
                    }
                }
                let playing: Vec<(i32, i32)> = start
                    .players
                    .iter()
                    .filter(|p| p.slot_type != PlayerKind::None)
                    .map(|p| {
                        let m =
                            super::pl::player::mapping(CharacterKind::from_raw(p.ckind.get().id()));
                        (i32::from(m.internal_id), i32::from(m.extra_internal_id))
                    })
                    .collect();
                super::vs_match::load_kirby_copy_files(
                    &mut self.game,
                    &mut self.data,
                    &mut self.joiner_files,
                    &costumes,
                    &playing,
                    &mut |n| console.borrow_mut().file(n),
                    &mut |n| console.borrow_mut().file_after(n),
                );
            }
        }
        // Multi-Man Melee's Wire Frames join from the mode's table as the match goes
        // (`fn_80181C80`): both of their fighters' files, in their first costume.
        let multi_man = super::gm::multi_man::is_multi_man(self.game.game_mode)
            && Running {
                game: &mut self.game,
                data: &self.data,
            }
            .entering_scene()
                == Some(GameScene::Vs);
        if multi_man {
            let mut joining = start.clone();
            for (i, ck) in [(1, CharacterKind::Boy), (2, CharacterKind::Girl)] {
                let p = &mut joining.players[i];
                p.ckind = ck.into();
                p.color = 0;
                p.slot_type = PlayerKind::Cpu.into();
            }
            let console = std::cell::RefCell::new(&mut *console);
            super::vs_match::load_fighter_files_in(
                &mut self.game,
                &mut self.data,
                &joining,
                &mut |n| console.borrow_mut().file(n),
                &mut |n| console.borrow_mut().file_after(n),
            );
        }
        // An event's players who join after the match's start (a crowd's, Event 36's later
        // opponents, Event 44's third player): their fighters' files, every costume of a
        // crowd's (it may shuffle all costumes, including Kirby's 6th), and with a copying
        // Kirby crowd his copies' files for every character and every Kirby costume.
        if self.game.game_mode == GameMode::Event {
            let r = Running {
                game: &mut self.game,
                data: &self.data,
            };
            if r.entering_scene() == Some(GameScene::Vs) {
                let (joiners, all_copies) = r.event_joiners();
                let mut joiner_banks = 0u64;
                let mut all_costume_kinds: Vec<i32> = Vec::new();
                let mut specific_joiners: Vec<(i8, u8)> = Vec::new();
                for &(ck, color) in &joiners {
                    joiner_banks |= crate::lb::audio::character_banks(i32::from(ck));
                    if ck == CharacterKind::Kirby {
                        joiner_banks |= 0x2_0000_4000;
                    }
                    match color {
                        Some(c) => specific_joiners.push((ck, c)),
                        None => {
                            let m =
                                super::pl::player::mapping(CharacterKind::from_raw(i32::from(ck)));
                            for k in [m.internal_id, m.extra_internal_id] {
                                if k >= 0 && !all_costume_kinds.contains(&i32::from(k)) {
                                    all_costume_kinds.push(i32::from(k));
                                }
                            }
                        }
                    }
                }
                self.ensure_ssm_mask(joiner_banks, ssm_us, console);
                let console = std::cell::RefCell::new(&mut *console);
                if !all_costume_kinds.is_empty() {
                    super::vs_match::load_kind_files(
                        &mut self.game,
                        &mut self.data,
                        &mut self.joiner_files,
                        &all_costume_kinds,
                        &mut |n| console.borrow_mut().file(n),
                        &mut |n| console.borrow_mut().file_after(n),
                    );
                }
                let free: Vec<usize> = (1..6)
                    .filter(|&i| start.players[i].slot_type == PlayerKind::None)
                    .collect();
                if !specific_joiners.is_empty() {
                    if free.is_empty() {
                        let mut kinds: Vec<i32> = Vec::new();
                        for &(ck, _) in &specific_joiners {
                            let m =
                                super::pl::player::mapping(CharacterKind::from_raw(i32::from(ck)));
                            for k in [m.internal_id, m.extra_internal_id] {
                                if k >= 0 && !kinds.contains(&i32::from(k)) {
                                    kinds.push(i32::from(k));
                                }
                            }
                        }
                        super::vs_match::load_kind_files(
                            &mut self.game,
                            &mut self.data,
                            &mut self.joiner_files,
                            &kinds,
                            &mut |n| console.borrow_mut().file(n),
                            &mut |n| console.borrow_mut().file_after(n),
                        );
                    } else {
                        for chunk in specific_joiners.chunks(free.len()) {
                            let mut joining = start.clone();
                            for (&i, &(ck, c)) in free.iter().zip(chunk) {
                                let t = super::ft::data::kind_tables(FighterKind::from_raw(
                                    super::pl::player::ckind_ftkind(i32::from(ck), 0),
                                ));
                                let p = &mut joining.players[i];
                                p.ckind = Narrow::from_raw(ck);
                                p.color = if c < t.costume_count { c } else { 0 };
                                p.slot_type = PlayerKind::Cpu.into();
                            }
                            super::vs_match::load_fighter_files_in(
                                &mut self.game,
                                &mut self.data,
                                &joining,
                                &mut |n| console.borrow_mut().file(n),
                                &mut |n| console.borrow_mut().file_after(n),
                            );
                        }
                    }
                }
                if all_copies {
                    let n_kirby = usize::from(super::playback::costume_count(4));
                    let mut pairs: Vec<(i32, usize)> = Vec::new();
                    for ck in 0..0x1Ai8 {
                        if i32::from(ck) == CharacterKind::Kirby {
                            continue;
                        }
                        for sub in 0..2 {
                            let kind = super::pl::player::ckind_ftkind(i32::from(ck), sub);
                            if kind >= 0 && kind != FighterKind::Kirby {
                                for c in 0..n_kirby {
                                    pairs.push((kind, c));
                                }
                            }
                        }
                    }
                    super::vs_match::load_kirby_copy_pairs(
                        &mut self.game,
                        &mut self.data,
                        &mut self.joiner_files,
                        &pairs,
                        &mut |n| console.borrow_mut().file(n),
                        &mut |n| console.borrow_mut().file_after(n),
                    );
                }
            }
        }
        // Single-player matches with joining opponents run `joiner_kirby_copies` and
        // `joiner_kirby_costumes` during `place_single_player`, loading Kirby copy costume
        // archives for every Kirby costume in play (Classic Kirby Team, Adventure Green
        // Greens, Event Match Kirby crowds).
        if start.rules.opponent_list.0 != 0 {
            let o = self.game.gm.opponents;
            let p1 = &start.players[0];
            let p1_active = p1.slot_type != PlayerKind::None;
            let p1_ckind = p1.ckind.raw();
            let mut kirby_costumes: Vec<usize> = Vec::new();
            if o.kinds.contains(&4) {
                if o.costume_mode == 0 {
                    let n = usize::from(super::playback::costume_count(4));
                    kirby_costumes.extend(0..n);
                } else {
                    kirby_costumes.push(usize::from(o.costume));
                    for &c in o
                        .costumes
                        .iter()
                        .take_while(|&&c| c != super::gm::opponents::END)
                    {
                        if c >= 0 {
                            let c = c as usize;
                            if !kirby_costumes.contains(&c) {
                                kirby_costumes.push(c);
                            }
                        }
                    }
                }
            }
            if p1_active && i32::from(p1_ckind) == CharacterKind::Kirby {
                let c = usize::from(p1.color);
                if !kirby_costumes.contains(&c) {
                    kirby_costumes.push(c);
                }
            }
            if !kirby_costumes.is_empty() {
                let mut copy_kinds: Vec<i32> = Vec::new();
                let mut push_ck = |ck: i8| {
                    if (0..0x21).contains(&ck) && i32::from(ck) != CharacterKind::Kirby {
                        for sub in 0..2 {
                            let kind = super::pl::player::ckind_ftkind(i32::from(ck), sub);
                            if kind >= 0
                                && kind != FighterKind::Kirby
                                && !copy_kinds.contains(&kind)
                            {
                                copy_kinds.push(kind);
                            }
                        }
                    }
                };
                for &k in &o.kinds {
                    push_ck(k);
                }
                if p1_active {
                    push_ck(p1_ckind);
                }
                if o.copy_mode != 0 {
                    for ck in 0..0x1Ai8 {
                        push_ck(ck);
                    }
                }
                let pairs: Vec<(i32, usize)> = copy_kinds
                    .iter()
                    .flat_map(|&k| kirby_costumes.iter().map(move |&c| (k, c)))
                    .collect();
                if !pairs.is_empty() {
                    let console = std::cell::RefCell::new(&mut *console);
                    super::vs_match::load_kirby_copy_pairs(
                        &mut self.game,
                        &mut self.data,
                        &mut self.joiner_files,
                        &pairs,
                        &mut |n| console.borrow_mut().file(n),
                        &mut |n| console.borrow_mut().file_after(n),
                    );
                }
            }
        }
        if training
            && let Some(name) = super::gr::registry::stage(GrKind::from_raw(grkind)).file(us)
        {
            let archive = self
                .game
                .ft
                .data
                .files
                .archive(name.trim_start_matches('/'));
            let stkind = i32::from(start.rules.stkind.raw());
            let songs: Vec<usize> = super::gr::setup::stage_songs(&self.data, archive, stkind)
                .into_iter()
                .map(|b| b as usize)
                .collect();
            for bgm in songs {
                self.ensure_song(bgm, console);
            }
        }
    }

    fn has_archive(&self, name: &str) -> bool {
        self.game.ft.data.files.archive_id(name).is_some()
    }

    /// Ensures DAT archive `name` is parsed into `self.data` and registered in `files.archives`
    /// (and `files.entries` if not already recorded at boot). Zero disc I/O once loaded.
    fn ensure_archive(&mut self, name: &str, console: &mut dyn Console) {
        if self.has_archive(name) {
            return;
        }
        let (entrynum, len, a) = if let Some(ready) = console.prefetched_archive(name) {
            ready
        } else {
            let file = console.file(name);
            let len = file.bytes.len() as u32;
            let a = Archive::parse_in(&file.bytes, &console.file_after(name))
                .unwrap_or_else(|e| panic!("{name}: {e:?}"));
            (file.entrynum, len, a)
        };
        let id = self.data.add(a);
        let files = &mut self.game.ft.data.files;
        files.archives.push((name.to_owned(), id));
        if !files.entries.iter().any(|e| e.0 == name) {
            files.entries.push((name.to_owned(), entrynum, len));
        }
    }

    fn ensure_lang_archive(&mut self, us: bool, usd: &str, dat: &str, console: &mut dyn Console) {
        self.ensure_archive(if us { usd } else { dat }, console);
    }

    fn ssm_slot_info(slot: usize, us: bool) -> Option<(i32, &'static str)> {
        let &name = crate::lb::audio::SSM_NAMES.get(slot)?;
        let entrynum = if us {
            crate::lb::audio::SSM_US[slot]
        } else {
            crate::lb::audio::SSM_JP[slot]
        };
        Some((entrynum, name))
    }

    fn has_ssm_slot(&self, slot: usize, us: bool) -> bool {
        let Some((entrynum, _)) = Self::ssm_slot_info(slot, us) else {
            return true;
        };
        self.game.audio.devcom.files.iter().any(|f| f.0 == entrynum)
    }

    /// Ensures `.ssm` sound bank `slot` for language `us` is loaded into `audio.devcom.files`.
    /// Checks static entry numbers first so already-loaded banks make zero `console` calls.
    fn ensure_ssm_slot(&mut self, slot: usize, us: bool, console: &mut dyn Console) {
        let Some((entrynum, name)) = Self::ssm_slot_info(slot, us) else {
            return;
        };
        if self.game.audio.devcom.files.iter().any(|f| f.0 == entrynum) {
            return;
        }
        let dir = if us { "audio/us/" } else { "audio/" };
        let file = console.file(&format!("{dir}{name}"));
        let id = self
            .data
            .find_raw(&file.bytes)
            .unwrap_or_else(|| self.data.add(Archive::raw_owned(file.bytes)));
        self.game.audio.devcom.files.push((file.entrynum, id));
    }

    fn ensure_ssm_mask(&mut self, mask: u64, us: bool, console: &mut dyn Console) {
        if mask == 0 {
            return;
        }
        for slot in 0..crate::lb::audio::SSM_NAMES.len() {
            if mask & (1u64 << slot) != 0 {
                self.ensure_ssm_slot(slot, us, console);
            }
        }
    }

    fn ensure_all_ssm(&mut self, us: bool, console: &mut dyn Console) {
        for slot in 0..crate::lb::audio::SSM_NAMES.len() {
            self.ensure_ssm_slot(slot, us, console);
        }
    }

    fn has_song(&self, bgm: usize) -> bool {
        let Some(&entrynum) = crate::lb::audio::HPS.get(bgm) else {
            return true;
        };
        self.game.audio.devcom.files.iter().any(|f| f.0 == entrynum)
    }

    /// Ensures `.hps` song `bgm` is loaded into `audio.devcom.files`. Zero `console` calls once
    /// loaded.
    fn ensure_song(&mut self, bgm: usize, console: &mut dyn Console) {
        if self.has_song(bgm) {
            return;
        }
        let name = crate::lb::audio::HPS_NAMES[bgm];
        let file = console.file(&format!("audio/{name}"));
        let id = self
            .data
            .find_raw(&file.bytes)
            .unwrap_or_else(|| self.data.add(Archive::raw_owned(file.bytes)));
        self.game.audio.devcom.files.push((file.entrynum, id));
    }

    fn has_movie(&self, name: &str) -> bool {
        self.game
            .ft
            .data
            .files
            .entries
            .iter()
            .find(|e| e.0 == name)
            .is_some_and(|(_, entrynum, _)| {
                self.game
                    .audio
                    .devcom
                    .files
                    .iter()
                    .any(|f| f.0 == *entrynum)
            })
    }

    /// Ensures `.mth` movie `name` is loaded into `audio.devcom.files`. Zero `console` calls once
    /// loaded.
    fn ensure_movie(&mut self, name: &str, console: &mut dyn Console) {
        if self.has_movie(name) {
            return;
        }
        let file = console.file(name);
        let len = file.bytes.len() as u32;
        if !self
            .game
            .audio
            .devcom
            .files
            .iter()
            .any(|f| f.0 == file.entrynum)
        {
            let id = self
                .data
                .find_raw(&file.bytes)
                .unwrap_or_else(|| self.data.add(Archive::raw_owned(file.bytes)));
            self.game.audio.devcom.files.push((file.entrynum, id));
        }
        if !self.game.ft.data.files.entries.iter().any(|e| e.0 == name) {
            self.game
                .ft
                .data
                .files
                .entries
                .push((name.to_owned(), file.entrynum, len));
        }
    }

    /// Ensures `smash2.sem` for language `lang` (0 JP, 1 US) is loaded into `audio.lang_banks`.
    fn ensure_lang_bank(&mut self, lang: usize, console: &mut dyn Console) {
        if self.game.audio.lang_banks[lang].is_some() {
            return;
        }
        let path = if lang == 0 { SOUND_BANK_JP } else { SOUND_BANK };
        let file = console.file(path);
        let len = file.bytes.len() as u32;
        let id = self
            .data
            .find_raw(&file.bytes)
            .unwrap_or_else(|| self.data.add(Archive::raw_owned(file.bytes)));
        self.game.audio.lang_banks[lang] = Some(crate::lb::audio::SoundBank {
            len,
            entrynum: file.entrynum,
            archive: id,
        });
    }

    /// Prefetches unloaded trophy model archives off-thread and ingests them in deterministic
    /// table order only when `barrier` is reached, so host background-thread timing never alters
    /// `ArchiveId` assignments or `StateEq` hashes.
    fn pace_trophy_models(&mut self, models: &[String], barrier: bool, console: &mut dyn Console) {
        for name in models {
            if self.has_archive(name) {
                continue;
            }
            if barrier {
                self.ensure_archive(name, console);
            } else {
                console.prefetch(name);
            }
        }
    }

    /// Prefetches the opposite language's sound bank, `.ssm` slots, and localized archives
    /// off-thread and ingests them in deterministic order only when `barrier` is reached before a
    /// language change or full-data erase can execute.
    fn pace_other_language_files(
        &mut self,
        other_lang: usize,
        barrier: bool,
        console: &mut dyn Console,
    ) {
        let other_us = other_lang != 0;
        if barrier {
            self.ensure_lang_bank(other_lang, console);
            for slot in [0x33usize, 1, 0x36, 2, 3] {
                self.ensure_ssm_slot(slot, other_us, console);
            }
            self.ensure_lang_archive(other_us, "IfAll.usd", "IfAll.dat", console);
            self.ensure_lang_archive(other_us, "TyDatai.usd", "TyDatai.dat", console);
            return;
        }
        if self.game.audio.lang_banks[other_lang].is_none() {
            let path = if other_lang == 0 {
                SOUND_BANK_JP
            } else {
                SOUND_BANK
            };
            console.prefetch(path);
        }
        let dir = if other_us { "audio/us/" } else { "audio/" };
        for slot in [0x33usize, 1, 0x36, 2, 3] {
            if self.has_ssm_slot(slot, other_us) {
                continue;
            }
            let Some((_, name)) = Self::ssm_slot_info(slot, other_us) else {
                continue;
            };
            console.prefetch(&format!("{dir}{name}"));
        }
        for name in [
            if other_us { "IfAll.usd" } else { "IfAll.dat" },
            if other_us {
                "TyDatai.usd"
            } else {
                "TyDatai.dat"
            },
        ] {
            if !self.has_archive(name) {
                console.prefetch(name);
            }
        }
    }

    /// Prefetches the Data menu's two movies and songs off-thread and ingests the hovered movie
    /// and song in deterministic order only once `barrier` is reached (the user can press A/Start).
    fn pace_gallery_movies(&mut self, hovered: u8, barrier: bool, console: &mut dyn Console) {
        let items: [(&str, usize); 2] = if hovered == 0 {
            [
                (super::gm::howto::OMAKE_MOVIE, 0x52),
                (super::gm::howto::HOWTO_MOVIE, 0x24),
            ]
        } else {
            [
                (super::gm::howto::HOWTO_MOVIE, 0x24),
                (super::gm::howto::OMAKE_MOVIE, 0x52),
            ]
        };
        if barrier {
            self.ensure_movie(items[0].0, console);
            self.ensure_song(items[0].1, console);
        }
        for (movie, song) in items {
            if !self.has_movie(movie) {
                console.prefetch(movie);
            }
            if !self.has_song(song) {
                let path = format!("audio/{}", crate::lb::audio::HPS_NAMES[song]);
                console.prefetch(&path);
            }
        }
    }

    /// Prefetches the opening movie and its song off-thread during the preceding boot scenes
    /// (`MemCard` / `ProgressiveScan`) so entering `OpeningMovie` doesn't stall audio on a
    /// synchronous ~160 MiB read.
    fn prefetch_opening_movie(&self, console: &mut dyn Console) {
        if !self.has_movie(super::gm::opening::MOVIE) {
            console.prefetch(super::gm::opening::MOVIE);
        }
        if !self.has_song(0x3E) {
            let path = format!("audio/{}", crate::lb::audio::HPS_NAMES[0x3E]);
            console.prefetch(&path);
        }
        let title_ar = if super::gm::language_setting_is_us() {
            "GmTtAll.usd"
        } else {
            "GmTtAll.dat"
        };
        if !self.has_archive(title_ar) {
            console.prefetch(title_ar);
        }
    }

    /// Prefetches all `.ssm` sound banks for Sound Test off-thread and ingests them in
    /// deterministic slot order only once `barrier` is reached (the player enters a category).
    fn pace_all_ssm(&mut self, us: bool, barrier: bool, console: &mut dyn Console) {
        if barrier {
            self.ensure_all_ssm(us, console);
            return;
        }
        let dir = if us { "audio/us/" } else { "audio/" };
        for slot in 0..crate::lb::audio::SSM_NAMES.len() {
            if self.has_ssm_slot(slot, us) {
                continue;
            }
            let Some((_, name)) = Self::ssm_slot_info(slot, us) else {
                continue;
            };
            console.prefetch(&format!("{dir}{name}"));
        }
    }

    /// Ensures any deferred archive recorded in `Dvd::image_reads` or queued in
    /// `Dvd::cache.entries` is parsed into `files.archives` before `image_preload_reads()` drains
    /// the queue, so the heap image always records `Src::File` identically to eager boot (zero
    /// heap-leftover divergence).
    fn ensure_image_preload_reads(&mut self, console: &mut dyn Console) {
        if !self.game.objs.heap.image.on {
            return;
        }
        let Some(d) = self.game.audio.dvd.as_ref() else {
            return;
        };
        let f = &self.game.ft.data.files;
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let mut mix = |v: u64| {
            h ^= v;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        };
        mix(f.entries.len() as u64);
        mix(f.archives.len() as u64);
        for &(_, id) in &f.archives {
            mix(id.0 as u64);
        }
        mix(d.image_reads.len() as u64);
        for &(_, _, entry) in &d.image_reads {
            mix(entry as u64);
        }
        for e in &d.cache.entries {
            if e.state != 0 && e.load_score > 0 && e.entry_num >= 0 && matches!(e.kind, 2..=4) {
                mix(((e.entry_num as u64) << 16)
                    | (u64::from(e.kind as u8) << 8)
                    | u64::from(e.state as u8));
            }
        }
        if self.preload_image_digest == Some(h) {
            return;
        }
        let mut needed: Vec<String> = Vec::new();
        let mut collect = |entry: i32| {
            if entry < 0 {
                return;
            }
            if let Some((name, _, _)) = f.entries.iter().find(|e| e.1 == entry)
                && f.archive_id(name).is_none()
                && !MOVIES.contains(&name.as_str())
                && name.rsplit_once('.').is_some_and(|(_, ext)| {
                    ext.eq_ignore_ascii_case("dat") || ext.eq_ignore_ascii_case("usd")
                })
                && !needed.iter().any(|n| n == name)
            {
                needed.push(name.clone());
            }
        };
        for &(_, _, entry) in &d.image_reads {
            collect(entry);
        }
        for e in &d.cache.entries {
            if e.state != 0 && e.load_score > 0 && e.entry_num >= 0 && matches!(e.kind, 2..=4) {
                collect(i32::from(e.entry_num));
            }
        }
        let loaded_any = !needed.is_empty();
        for name in needed {
            self.ensure_archive(&name, console);
        }
        self.preload_image_digest = if loaded_any { None } else { Some(h) };
    }

    /// Loads any `.ssm` sound banks currently wanted or queued in `audio.lb` / `synth.banks`.
    /// Makes zero `console` calls when all wanted banks are already loaded.
    fn load_wanted_banks(&mut self, console: &mut dyn Console) {
        let us = self.game.audio.lb.ssm_stem_pos == 10;
        let mut mask = 0u64;
        for slot in 0..crate::lb::audio::SSM_NAMES.len() {
            if self.game.audio.lb.bank_have[slot] == 1 || self.game.audio.lb.bank_want[slot] == 1 {
                mask |= 1u64 << slot;
            }
        }
        self.ensure_ssm_mask(mask, us, console);
        let load_count = (self.game.audio.synth.banks.load_count.max(0) as usize).min(6);
        let queued: [i32; 6] =
            std::array::from_fn(|i| self.game.audio.synth.banks.loads[i].entrynum);
        for &entrynum in &queued[..load_count] {
            if self.game.audio.devcom.files.iter().any(|f| f.0 == entrynum) {
                continue;
            }
            if let Some(slot) = crate::lb::audio::SSM_US.iter().position(|&e| e == entrynum) {
                self.ensure_ssm_slot(slot, true, console);
            } else if let Some(slot) = crate::lb::audio::SSM_JP.iter().position(|&e| e == entrynum)
            {
                self.ensure_ssm_slot(slot, false, console);
            }
        }
    }

    /// Post-tick lazy loads for submenus and mid-scene transitions that announce intent several
    /// ticks before loading (Gallery movies, Sound Test banks, Language/Erase switch, Trophy
    /// Lottery/Gallery models, Opening's attract demo). Prefetches non-blocking on live consoles
    /// and paces ingestion across ticks, with synchronous barriers before any tick that can
    /// consume a deferred file. Makes zero `console` calls once loaded.
    fn load_post_tick_files(&mut self, console: &mut dyn Console) {
        match super::gm::machine::scene_kind(self.game.machine.scene_info) {
            Some(GameScene::Menu) => {
                let cur = self.game.menu.flow.cur_menu;
                if cur == 0x1A {
                    let gd = self.game.gallery.gobj.and_then(|g| {
                        match self.game.world.gobj(g).user_data {
                            Some(super::state::UserData::GalleryList(a)) => {
                                self.game.gallery.data.get(&a).copied()
                            }
                            _ => None,
                        }
                    });
                    let hovered = gd.map_or(0, |d| d.hovered);
                    let barrier = gd.is_some_and(|d| d.state == 1);
                    self.pace_gallery_movies(hovered, barrier, console);
                } else if cur == super::mn::sound_test::SOUND_TEST {
                    let barrier = self
                        .game
                        .sound_test
                        .gobj
                        .and_then(|g| match self.game.world.gobj(g).user_data {
                            Some(super::state::UserData::SoundTest(a)) => {
                                self.game.sound_test.data.get(&a)
                            }
                            _ => None,
                        })
                        .is_some_and(|d| d.view == 2);
                    let us = self.game.audio.lb.ssm_stem_pos == 10;
                    self.pace_all_ssm(us, barrier, console);
                } else if cur == super::mn::options::LANGUAGE || cur == super::mn::options::ERASE {
                    let other_lang = usize::from(self.game.audio.lb.lang == 0);
                    let barrier = if cur == super::mn::options::LANGUAGE {
                        self.game
                            .options
                            .language
                            .gobj
                            .and_then(|g| match self.game.world.gobj(g).user_data {
                                Some(super::state::UserData::OptionMenu(a)) => {
                                    self.game.options.menus.get(&a)
                                }
                                _ => None,
                            })
                            .is_some_and(|m| m.setting != Some(m.cursor))
                    } else {
                        self.game
                            .options
                            .datadel
                            .gobj
                            .and_then(|g| match self.game.world.gobj(g).user_data {
                                Some(super::state::UserData::DataDel(a)) => {
                                    self.game.options.datadel.data.get(&a)
                                }
                                _ => None,
                            })
                            .is_some_and(|d| d.warning == 2 && d.yes != 0)
                    };
                    self.pace_other_language_files(other_lang, barrier, console);
                }
            }
            Some(GameScene::TrophyLottery) => {
                let l = &self.game.toys.lottery;
                let barrier = l.drawing != 0 && l.state == 6 && l.state_frames <= 1;
                let key = self.trophy_prefetch_key(0);
                if !barrier && key.is_some() && self.trophy_models_prefetched == key {
                    return;
                }
                if !self.any_trophy_model_missing_cached() {
                    return;
                }
                let models = all_trophy_model_names(&self.game, &self.data);
                self.pace_trophy_models(&models, barrier, console);
                self.trophy_models_prefetched = (!barrier).then_some(key).flatten();
            }
            Some(GameScene::TrophyGallery) => {
                let g = &self.game.toys.gallery;
                let list_open = self.game.toys.list.state.gobj.is_some();
                let editor_barrier = g.editor_step != 0;
                let neighbor_barrier =
                    g.cooldown <= 1 || g.debug_z != 0 || g.debug_l != 0 || list_open;
                let scope = trophy_gallery_scope_digest(&self.game);
                let key = self.trophy_prefetch_key(scope);
                if !editor_barrier
                    && !neighbor_barrier
                    && key.is_some()
                    && self.trophy_models_prefetched == key
                {
                    return;
                }
                if !self.any_trophy_model_missing_cached() {
                    return;
                }
                let g = &self.game.toys.gallery;
                if neighbor_barrier {
                    let mut ring_models: Vec<String> = Vec::new();
                    for e in &g.entries {
                        if let Some(file) = e.file {
                            let bytes =
                                &self.data.get(file.archive).data()[file.offset as usize + 4..];
                            let n = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
                            let raw = &bytes[..n];
                            if let Ok(s) = std::str::from_utf8(raw)
                                && self.has_archive(s)
                            {
                                continue;
                            }
                            let name = String::from_utf8_lossy(raw);
                            if !self.has_archive(&name)
                                && !ring_models.iter().any(|m| m == name.as_ref())
                            {
                                ring_models.push(name.into_owned());
                            }
                        }
                    }
                    let own_table = super::gm::is_1p_mode(&self.game)
                        || self.game.game_mode == GameMode::TrophyLottery;
                    let total = if own_table {
                        i32::from(self.game.toys.table.count)
                    } else {
                        i32::from(self.game.game_data.card.save_data.trophy_count)
                    };
                    if total > 0 && !g.order.is_empty() {
                        let total_usize = (total as usize).min(g.order.len());
                        let sel = i32::from(g.selected);
                        for delta in [-2i32, -1, 0, 1, 2] {
                            let idx = (sel + delta).rem_euclid(total_usize as i32) as usize;
                            let trophy = i32::from(g.order[idx]);
                            if let Some(raw) =
                                trophy_model_name_bytes(&self.game, &self.data, trophy)
                            {
                                if let Ok(s) = std::str::from_utf8(raw)
                                    && self.has_archive(s)
                                {
                                    continue;
                                }
                                let name = String::from_utf8_lossy(raw);
                                if !self.has_archive(&name)
                                    && !ring_models.iter().any(|m| m == name.as_ref())
                                {
                                    ring_models.push(name.into_owned());
                                }
                            }
                        }
                        if list_open {
                            let list_sel = i32::from(self.game.toys.list.state.selected);
                            for delta in [-1i32, 0, 1] {
                                let idx =
                                    (list_sel + delta).rem_euclid(total_usize as i32) as usize;
                                let trophy = i32::from(g.order[idx]);
                                if let Some(raw) =
                                    trophy_model_name_bytes(&self.game, &self.data, trophy)
                                {
                                    if let Ok(s) = std::str::from_utf8(raw)
                                        && self.has_archive(s)
                                    {
                                        continue;
                                    }
                                    let name = String::from_utf8_lossy(raw);
                                    if !self.has_archive(&name)
                                        && !ring_models.iter().any(|m| m == name.as_ref())
                                    {
                                        ring_models.push(name.into_owned());
                                    }
                                }
                            }
                        }
                    }
                    for name in ring_models {
                        self.ensure_archive(&name, console);
                    }
                }
                let key_after = self.trophy_prefetch_key(scope);
                if !editor_barrier
                    && key_after.is_some()
                    && self.trophy_models_prefetched == key_after
                {
                    return;
                }
                let models = if self.game.gm.db_level >= super::gm::DB_DEBUG_ROM {
                    all_trophy_model_names(&self.game, &self.data)
                } else {
                    owned_trophy_model_names(&self.game, &self.data)
                };
                self.pace_trophy_models(&models, editor_barrier, console);
                self.trophy_models_prefetched = (!editor_barrier).then_some(key_after).flatten();
            }
            Some(GameScene::OpeningMovie)
                if self.game.opening.logo_shown && !self.game.opening.preloaded =>
            {
                let d = self.game.boot_mode.demo;
                let mut banks = 4u64;
                for &c in &d.ckinds {
                    if c != 0x21 {
                        banks |= crate::lb::audio::character_banks(i32::from(c));
                    }
                }
                banks |= crate::lb::audio::stage_banks(i32::from(d.stkind as u8));
                let us = self.game.audio.lb.ssm_stem_pos == 10;
                self.ensure_ssm_mask(banks, us, console);
            }
            _ => {}
        }
    }

    /// Files needed before a game mode's `on_load` runs.
    fn ensure_mode_files(&mut self, mode: u8, console: &mut dyn Console) {
        let us = self.game.game_data.saved_language() == super::gm::main_lib::LANG_US;
        let ssm_us = self.game.audio.lb.ssm_stem_pos == 10;
        match GameMode::from_id(mode) {
            Some(GameMode::Event) => {
                self.ensure_archive("GmEvent.dat", console);
                self.ensure_lang_archive(us, "TyDatai.usd", "TyDatai.dat", console);
                self.ensure_ssm_slot(4, ssm_us, console);
            }
            Some(
                GameMode::Classic
                | GameMode::Adventure
                | GameMode::AllStar
                | GameMode::TargetTest
                | GameMode::HomeRunContest,
            ) => {
                self.ensure_lang_archive(us, "TyDatai.usd", "TyDatai.dat", console);
                self.ensure_ssm_slot(4, ssm_us, console);
            }
            Some(
                GameMode::TenMan
                | GameMode::HundredMan
                | GameMode::ThreeMinute
                | GameMode::FifteenMinute
                | GameMode::Endless
                | GameMode::Cruel,
            ) => {
                self.ensure_archive("GmKumite.dat", console);
                self.ensure_lang_archive(us, "TyDatai.usd", "TyDatai.dat", console);
                self.ensure_ssm_slot(4, ssm_us, console);
            }
            Some(GameMode::DebugSoundTest) => {
                self.ensure_archive("SmSt.dat", console);
                self.ensure_all_ssm(ssm_us, console);
            }
            Some(GameMode::Debug | GameMode::DebugVs) => {
                self.ensure_archive("DbCo.dat", console);
                self.ensure_archive("SmSt.dat", console);
                for slot in [3usize, 4, 5] {
                    self.ensure_ssm_slot(slot, ssm_us, console);
                }
            }
            Some(GameMode::Menu | GameMode::HanyuCss | GameMode::HanyuSss) => {
                self.ensure_ssm_slot(3, ssm_us, console);
            }
            Some(
                GameMode::Vs
                | GameMode::Tournament
                | GameMode::CameraMode
                | GameMode::ChallengerApproach
                | GameMode::SuperSuddenDeath
                | GameMode::Invisible
                | GameMode::SlowMo
                | GameMode::Lightning
                | GameMode::Tiny
                | GameMode::Giant
                | GameMode::Stamina
                | GameMode::FixedCamera
                | GameMode::SingleButton,
            ) => {
                self.ensure_ssm_slot(3, ssm_us, console);
                self.ensure_ssm_slot(5, ssm_us, console);
            }
            _ => {}
        }
        // Any 1P mode can call `gr::setup::select` -> `stage_trophy_load` on intros, cutscenes,
        // matches, bonus stages, results, or trophy-fall scenes (`gm::is_1p_mode`).
        if matches!(
            GameMode::from_id(mode),
            Some(
                GameMode::Classic
                    | GameMode::Adventure
                    | GameMode::AllStar
                    | GameMode::TargetTest
                    | GameMode::Training
                    | GameMode::HomeRunContest
                    | GameMode::TenMan
                    | GameMode::HundredMan
                    | GameMode::ThreeMinute
                    | GameMode::FifteenMinute
                    | GameMode::Endless
                    | GameMode::Cruel
                    | GameMode::Event
            )
        ) {
            for name in super::ty::collection::DISC_FILES {
                self.ensure_archive(name, console);
            }
        }
    }

    /// Files needed before `preload_state` and a mode state's `on_enter` run.
    fn ensure_pre_enter_files(
        &mut self,
        scene_mode: u8,
        scene: GameScene,
        console: &mut dyn Console,
    ) {
        self.ensure_mode_files(scene_mode, console);
        let us = self.game.game_data.saved_language() == super::gm::main_lib::LANG_US;
        let ssm_us = self.game.audio.lb.ssm_stem_pos == 10;
        self.ensure_lang_archive(us, "IfAll.usd", "IfAll.dat", console);
        self.ensure_lang_archive(us, "TyDatai.usd", "TyDatai.dat", console);
        // Many mode states' `on_enter` hooks call `card_game_load_archive(0)`.
        self.ensure_archive("LbMcGame.usd", console);
        self.ensure_lang_archive(us, "NtMemAc.usd", "NtMemAc.dat", console);
        // `menu_mode_on_enter`, `camera_enter_check`, and Debug Card Test call `snap_set_buffers`.
        if matches!(
            scene,
            GameScene::Menu | GameScene::CameraCardCheck | GameScene::DebugMenu
        ) || matches!(
            GameMode::from_id(scene_mode),
            Some(GameMode::Menu | GameMode::CameraMode)
        ) {
            self.ensure_archive("LbMcSnap.usd", console);
        }
        match scene {
            GameScene::MemCard => {
                self.ensure_archive("NtMsgWin.dat", console);
                self.ensure_lang_archive(us, "SdMsgBox.usd", "SdMsgBox.dat", console);
            }
            GameScene::Vs | GameScene::SuddenDeath | GameScene::Training => {
                self.ensure_ssm_slot(4, ssm_us, console);
                self.ensure_ssm_slot(5, ssm_us, console);
                if scene_mode == GameMode::Event {
                    self.ensure_all_ssm(ssm_us, console);
                }
            }
            GameScene::DebugMenu if scene_mode == GameMode::DebugSoundTest => {
                self.ensure_archive("SmSt.dat", console);
                self.ensure_all_ssm(ssm_us, console);
            }
            GameScene::Results if scene_mode == GameMode::Debug => {
                self.ensure_all_ssm(ssm_us, console);
            }
            _ => {}
        }
        self.load_wanted_banks(console);
    }

    /// Files needed before `scene_on_enter` (`finish_entering`) runs.
    fn ensure_scene_files(&mut self, scene_mode: u8, scene: GameScene, console: &mut dyn Console) {
        let us = self.game.game_data.saved_language() == super::gm::main_lib::LANG_US;
        let ssm_us = self.game.audio.lb.ssm_stem_pos == 10;
        match scene {
            GameScene::MemCard => {
                self.ensure_archive("LbMcGame.usd", console);
                self.ensure_lang_archive(us, "NtMemAc.usd", "NtMemAc.dat", console);
                self.ensure_archive("NtMsgWin.dat", console);
                self.ensure_lang_archive(us, "SdMsgBox.usd", "SdMsgBox.dat", console);
                // OpeningMovie follows MemCard (~60 ticks later) and needs the ~160 MiB opening
                // movie; start prefetching it off-thread so the transition doesn't starve audio.
                self.prefetch_opening_movie(console);
            }
            GameScene::ProgressiveScan => {
                self.ensure_archive("NtProge.dat", console);
                self.ensure_lang_archive(us, "SdProge.usd", "SdProge.dat", console);
                self.prefetch_opening_movie(console);
            }
            GameScene::OpeningMovie => {
                self.ensure_lang_archive(
                    super::gm::language_setting_is_us(),
                    "GmTtAll.usd",
                    "GmTtAll.dat",
                    console,
                );
                self.ensure_movie(super::gm::opening::MOVIE, console);
                self.ensure_song(0x3E, console);
                self.ensure_ssm_slot(2, ssm_us, console);
            }
            GameScene::Title => {
                self.ensure_lang_archive(
                    super::gm::language_setting_is_us(),
                    "GmTtAll.usd",
                    "GmTtAll.dat",
                    console,
                );
                self.ensure_ssm_slot(2, ssm_us, console);
            }
            GameScene::Menu => {
                self.ensure_lang_archive(us, "MnMaAll.usd", "MnMaAll.dat", console);
                self.ensure_lang_archive(us, "SdMenu.usd", "SdMenu.dat", console);
                self.ensure_archive("SdToy.dat", console);
                self.ensure_archive("GmEvent.dat", console);
                self.ensure_archive("LbAd.dat", console);
                self.ensure_archive("LbMcGame.usd", console);
                self.ensure_lang_archive(us, "NtMemAc.usd", "NtMemAc.dat", console);
                self.ensure_archive("LbMcSnap.usd", console);
                self.ensure_song(0x34, console);
                self.ensure_song(0x36, console);
                self.ensure_ssm_slot(3, ssm_us, console);
                let cur = self.game.menu.flow.cur_menu;
                if cur == super::mn::options::LANGUAGE || cur == super::mn::options::ERASE {
                    let other_lang = usize::from(self.game.audio.lb.lang == 0);
                    let other_us = other_lang != 0;
                    self.ensure_lang_bank(other_lang, console);
                    for slot in [0x33usize, 1, 0x36, 2, 3] {
                        self.ensure_ssm_slot(slot, other_us, console);
                    }
                }
            }
            GameScene::CharacterSelect => {
                self.ensure_lang_archive(us, "MnSlChr.usd", "MnSlChr.dat", console);
                self.ensure_lang_archive(us, "MnExtAll.usd", "MnExtAll.dat", console);
                self.ensure_lang_archive(us, "SdSlChr.usd", "SdSlChr.dat", console);
                self.ensure_archive("LbMcGame.usd", console);
                self.ensure_lang_archive(us, "NtMemAc.usd", "NtMemAc.dat", console);
                self.ensure_song(0x34, console);
                self.ensure_song(0x36, console);
                self.ensure_ssm_slot(3, ssm_us, console);
            }
            GameScene::StageSelect => {
                self.ensure_lang_archive(us, "MnSlMap.usd", "MnSlMap.dat", console);
                self.ensure_song(0x34, console);
                self.ensure_song(0x36, console);
                self.ensure_ssm_slot(3, ssm_us, console);
            }
            GameScene::Vs | GameScene::SuddenDeath | GameScene::Training => {
                for name in [
                    "LbRf.dat",
                    "PdPm.dat",
                    "SdIntro.dat",
                    "IfCoGet.dat",
                    "LbBf.dat",
                ] {
                    self.ensure_archive(name, console);
                }
                self.ensure_lang_archive(us, "GmPause.usd", "GmPause.dat", console);
                self.ensure_lang_archive(us, "IfAll.usd", "IfAll.dat", console);
                self.ensure_lang_archive(us, "TyDatai.usd", "TyDatai.dat", console);
                if scene == GameScene::Training {
                    self.ensure_lang_archive(us, "SdTrain.usd", "SdTrain.dat", console);
                    self.ensure_lang_archive(us, "GmTrain.usd", "GmTrain.dat", console);
                }
                if scene_mode == GameMode::CameraMode {
                    self.ensure_lang_archive(us, "SdVsCam.usd", "SdVsCam.dat", console);
                    self.ensure_lang_archive(us, "IfVsCam.usd", "IfVsCam.dat", console);
                    self.ensure_archive("LbMcSnap.usd", console);
                }
                if scene_mode == GameMode::HomeRunContest {
                    self.ensure_lang_archive(us, "IfHrNoCn.usd", "IfHrNoCn.dat", console);
                    self.ensure_lang_archive(us, "IfHrReco.usd", "IfHrReco.dat", console);
                }
                if scene_mode == GameMode::Event {
                    self.ensure_archive("GmEvent.dat", console);
                }
                if super::gm::multi_man::is_multi_man(scene_mode) {
                    self.ensure_archive("GmKumite.dat", console);
                }
                if super::gm::is_1p_mode(&self.game) {
                    for name in super::ty::collection::DISC_FILES {
                        self.ensure_archive(name, console);
                    }
                }
                if super::gm::is_1p_mode(&self.game) || self.game.vs_melee.start.rules.clear_scores
                {
                    self.ensure_archive("GmRegClr.dat", console);
                    self.ensure_lang_archive(us, "SdClr.usd", "SdClr.dat", console);
                    self.ensure_lang_archive(us, "SdDec.usd", "SdDec.dat", console);
                    self.ensure_song(0x0A, console);
                    self.ensure_song(0x0B, console);
                }
                if self.game.gm.db_level >= super::gm::DB_DEBUG_ROM {
                    self.ensure_archive("DbCo.dat", console);
                }
            }
            GameScene::HowToPlay => {
                self.ensure_movie(super::gm::howto::HOWTO_MOVIE, console);
                self.ensure_song(0x24, console);
            }
            GameScene::SpecialMovie => {
                self.ensure_movie(super::gm::howto::OMAKE_MOVIE, console);
                self.ensure_song(0x52, console);
            }
            GameScene::Results => {
                for name in ["IfCoGet.dat", "SdIntro.dat", "GmRegClr.dat", "LbMcGame.usd"] {
                    self.ensure_archive(name, console);
                }
                self.ensure_lang_archive(us, "GmRst.usd", "GmRst.dat", console);
                self.ensure_lang_archive(us, "SdRst.usd", "SdRst.dat", console);
                self.ensure_lang_archive(us, "SdClr.usd", "SdClr.dat", console);
                self.ensure_lang_archive(us, "SdDec.usd", "SdDec.dat", console);
                self.ensure_lang_archive(us, "NtMemAc.usd", "NtMemAc.dat", console);
                self.ensure_lang_archive(us, "IfAll.usd", "IfAll.dat", console);
                self.ensure_song(0x0A, console);
                self.ensure_song(0x0B, console);
                let themes: Vec<usize> = {
                    let r = Running {
                        game: &mut self.game,
                        data: &self.data,
                    };
                    r.results_enter()
                        .match_end
                        .player_standings
                        .iter()
                        .filter(|p| p.pkind != PlayerKind::None)
                        .map(|p| {
                            super::gm::results_stats::victory_theme(i32::from(p.ckind.raw()))
                                as usize
                        })
                        .collect()
                };
                for bgm in themes {
                    self.ensure_song(bgm, console);
                }
            }
            GameScene::CameraCardCheck => {
                for name in ["LbMcSnap.usd", "LbMcGame.usd", "NtMsgWin.dat"] {
                    self.ensure_archive(name, console);
                }
                self.ensure_lang_archive(us, "NtMemAc.usd", "NtMemAc.dat", console);
                self.ensure_lang_archive(us, "SdMsgBox.usd", "SdMsgBox.dat", console);
                self.ensure_lang_archive(us, "SdVsCam.usd", "SdVsCam.dat", console);
            }
            GameScene::TrophyGallery => {
                for name in ["TyDataf.dat", "TyMnBg.dat", "TyLight.dat", "TyStand.dat"] {
                    self.ensure_archive(name, console);
                }
                self.ensure_lang_archive(us, "TyDatai.usd", "TyDatai.dat", console);
                self.ensure_lang_archive(us, "TyMnView.usd", "TyMnView.dat", console);
                self.ensure_lang_archive(us, "TyMnInfo.usd", "TyMnInfo.dat", console);
                self.ensure_lang_archive(us, "SdToy.usd", "SdToy.dat", console);
                self.ensure_lang_archive(us, "SdToyExp.usd", "SdToyExp.dat", console);
                for song in [0x34usize, 0x35, 0x36] {
                    self.ensure_song(song, console);
                }
                let gallery_song = self.game.game_data.rules.gallery_song;
                if gallery_song >= 0 {
                    self.ensure_song(gallery_song as usize, console);
                }
                if let Some(trophy) = initial_gallery_trophy(&self.game, &self.data, us)
                    && let Some(name) = trophy_model_name(&self.game, &self.data, trophy)
                {
                    self.ensure_archive(&name, console);
                }
                let models = if self.game.gm.db_level >= super::gm::DB_DEBUG_ROM {
                    all_trophy_model_names(&self.game, &self.data)
                } else {
                    owned_trophy_model_names(&self.game, &self.data)
                };
                for name in models {
                    if !self.has_archive(&name) {
                        console.prefetch(&name);
                    }
                }
            }
            GameScene::TrophyLottery => {
                for name in ["TyDataf.dat", "TyLight.dat", "TyStand.dat", "LbMcGame.usd"] {
                    self.ensure_archive(name, console);
                }
                self.ensure_lang_archive(us, "TyDatai.usd", "TyDatai.dat", console);
                self.ensure_lang_archive(us, "TyMnFigp.usd", "TyMnFigp.dat", console);
                self.ensure_lang_archive(us, "SdToy.usd", "SdToy.dat", console);
                self.ensure_lang_archive(us, "NtMemAc.usd", "NtMemAc.dat", console);
                self.ensure_song(0x35, console);
                for name in all_trophy_model_names(&self.game, &self.data) {
                    if !self.has_archive(&name) {
                        console.prefetch(&name);
                    }
                }
            }
            GameScene::TrophyCollection => {
                for name in ["TyDataf.dat", "TyLight.dat"] {
                    self.ensure_archive(name, console);
                }
                for name in super::ty::collection::DISC_FILES {
                    self.ensure_archive(name, console);
                }
                self.ensure_lang_archive(us, "TyDatai.usd", "TyDatai.dat", console);
                self.ensure_lang_archive(us, "TyMnDisp.usd", "TyMnDisp.dat", console);
                self.ensure_lang_archive(us, "SdToy.usd", "SdToy.dat", console);
                for song in [0x34usize, 0x35, 0x36] {
                    self.ensure_song(song, console);
                }
                if self.game.gm.db_level >= super::gm::DB_DEBUG_ROM {
                    self.ensure_archive("TyStand.dat", console);
                    for name in all_trophy_model_names(&self.game, &self.data) {
                        self.ensure_archive(&name, console);
                    }
                }
            }
            GameScene::Prize => {
                self.ensure_lang_archive(us, "IfPrize.usd", "IfPrize.dat", console);
                self.ensure_lang_archive(us, "SdPrize.usd", "SdPrize.dat", console);
                for song in [0x43usize, 0x44, 0x45] {
                    self.ensure_song(song, console);
                }
            }
            GameScene::ChallengerApproach => {
                self.ensure_lang_archive(us, "NtAppro.usd", "NtAppro.dat", console);
                self.ensure_archive("LbMcGame.usd", console);
                self.ensure_lang_archive(us, "NtMemAc.usd", "NtMemAc.dat", console);
                self.ensure_song(0x48, console);
            }
            GameScene::TournamentSetup
            | GameScene::TournamentBracket
            | GameScene::TournamentAlt => {
                let tou_us = self.game.gm.unlocks.is_us();
                self.ensure_lang_archive(tou_us, "GmTou1p.usd", "GmTou1p.dat", console);
                self.ensure_lang_archive(tou_us, "GmTou2p.usd", "GmTou2p.dat", console);
                self.ensure_lang_archive(tou_us, "GmTou3p.usd", "GmTou3p.dat", console);
                self.ensure_lang_archive(tou_us, "GmTou4p.usd", "GmTou4p.dat", console);
                self.ensure_archive("TmBox.dat", console);
                self.ensure_lang_archive(tou_us, "SdTou.usd", "SdTou.dat", console);
                self.ensure_lang_archive(tou_us, "MnExtAll.usd", "MnExtAll.dat", console);
                self.ensure_archive("LbMcGame.usd", console);
                self.ensure_lang_archive(us, "NtMemAc.usd", "NtMemAc.dat", console);
                for song in [0x34usize, 0x36, 0x5D, 0x5E] {
                    self.ensure_song(song, console);
                }
                self.ensure_ssm_slot(3, ssm_us, console);
            }
            GameScene::DebugMenu => {
                if scene_mode == GameMode::DebugSoundTest {
                    self.ensure_archive("SmSt.dat", console);
                    self.ensure_all_ssm(ssm_us, console);
                } else {
                    self.ensure_archive("DbCo.dat", console);
                    self.ensure_archive("LbMcGame.usd", console);
                    self.ensure_lang_archive(us, "NtMemAc.usd", "NtMemAc.dat", console);
                    for slot in [3usize, 4, 5] {
                        self.ensure_ssm_slot(slot, ssm_us, console);
                    }
                }
            }
            GameScene::GameOver => {
                for name in [
                    "GmGover.dat",
                    "GmGoCoin.dat",
                    "GmGoAnim.dat",
                    "GmRgStnd.dat",
                    "SdIntro.dat",
                    "TyDataf.dat",
                ] {
                    self.ensure_archive(name, console);
                }
                self.ensure_lang_archive(us, "TyDatai.usd", "TyDatai.dat", console);
                self.ensure_song(0x05, console);
                self.ensure_song(0x20, console);
                let trophy = (Running {
                    game: &mut self.game,
                    data: &self.data,
                })
                .game_over_trophy_id(scene_mode);
                if let Some(name) = trophy_model_name(&self.game, &self.data, trophy) {
                    self.ensure_archive(&name, console);
                }
            }
            GameScene::ComingSoon => {
                self.ensure_archive("IfComSn.dat", console);
            }
            _ => {}
        }
    }

    /// Reads the song the scene's entry or its last tick started (`cur_hps_stem`: a match's
    /// stage's, the sound test's) unless the music stream has it already: its first reads come
    /// in the ticks after, behind the disc's latency.
    ///
    /// The session asks after every tick of a scene, so the song it last looked up is kept with
    /// its entry number ([`Session::song_read`]): while the stem names it and the stream has
    /// its entry, the disc's lookup (and its file's bytes, which only a song not had yet
    /// takes) would find nothing to add, and isn't made.
    fn read_song(&mut self, console: &mut dyn Console) {
        let stem = self.game.audio.lb.stem;
        if song_had(self.song_read, &stem, &self.game.audio.devcom.files) {
            return;
        }
        self.song_read = read_song(&mut self.game, &mut self.data, console).map(|e| (stem, e));
    }

    /// The VS scene about to enter starts a live match of the Slippi ruleset
    /// (`game::live`): the menus' session goes aside as the scene's entry leaves it, and the
    /// match, built from the game start its recording will hold as playback builds a
    /// replay's, becomes the session's game, at the session's disc pace and DSP model,
    /// recorded when the menus' game has a recorder waiting, and goes on from the console's
    /// timeline and audio as the scene's loop starts ([`Session::console_entry`]), the sounds
    /// its entry starts taking the handles the console's entry gave them
    /// (`live::with_entry_sounds`). Its files are the console's.
    fn hand_off(&mut self, console: &mut dyn Console) {
        let r = Running {
            game: &mut self.game,
            data: &self.data,
        };
        let d = r.scene_start_data().clone();
        let (start, setup) = super::record::live_start(r.game, &d);
        // The menus' session reads the match's files as the scene's entry does
        // (`read_match_files`): the scenes after it load them from there (the results
        // screen's fighters, Sudden Death's stage).
        self.read_match_files(&d, console);
        self.ensure_image_preload_reads(console);
        // The counters no scene resets, as the menus leave them (`live::Counters`): the
        // match takes them before its scene's entry, as Slippi Dolphin's live play has them.
        let counters = super::live::Counters::of(&self.game);
        let (at, sounds, console_at) = self.console_entry(console);
        let mut settings =
            super::vs_match::Settings::live(&start).expect("the ruleset's code list's rules");
        settings.disc = self.setup.disc;
        settings.dsp = self.setup.dsp;
        if self.live_model {
            settings.keep_model();
        }
        settings.follow_playback_camera = self.follow_playback_camera;
        settings.record = self.game.recorder.is_some().then_some(setup);
        let fresh = super::oracle_hooks::fresh_counters();
        settings.counters = (!fresh).then_some(counters);
        let reuse = super::vs_match::Reuse {
            data: &self.data,
            game: &self.game,
            skip_tail_check: !self.live_model,
        };
        let console = std::cell::RefCell::new(console);
        let mut m = super::live::with_entry_sounds(sounds, || {
            super::vs_match::Match::start_reusing(
                &settings,
                &mut |n| console.borrow_mut().file(n),
                &mut |n| console.borrow_mut().entrynum(n),
                &reuse,
            )
        });
        let (cache, cache_clock) = (at.audio.dvd.clone(), at.audio.clock.clone());
        m.game.take_console_statics(&console_at);
        m.game.go_on_from(at, &self.data, &mut m.data);
        m.game.objs.display.state_only = self.game.objs.display.state_only;
        self.live_files = m.files;
        let game = std::mem::replace(&mut self.game, *m.game);
        let data = std::mem::replace(&mut self.data, m.data);
        self.aside = Some(Box::new(Aside {
            game,
            data,
            cache,
            cache_clock,
            console: console_at,
        }));
    }

    /// Where the console stands as the VS scene's loop starts (`live::Timeline`), its entry's
    /// stall included: the scene's entry run on a copy of the menus' session as
    /// [`Session::enter_next_scene`] runs it (the console's own entry, its sound banks' loads
    /// waited for), the pad alarm's polls meanwhile taking the console's next reads, as the
    /// console's do, and the scene loop's start; with the audio as the console's has it then,
    /// and the sounds the scene's entry started with their handles
    /// (`live::record_entry_sounds`). The menus' session and the card stay as they were, but
    /// for the audio's mix log (presentation), which goes on in the console's entry and on
    /// with the audio, and for where its loads take their files: the entry's match takes them
    /// from the preload cache (`vs_scene_files`, `lbArchive_80017040`), and so do the scenes
    /// after it, the results screen's fighters among them, as the console's session does.
    fn console_entry(
        &mut self,
        console: &mut dyn Console,
    ) -> (
        super::live::Timeline,
        Vec<(i32, i32)>,
        super::live::ConsoleAt,
    ) {
        let mut probe = self.game.clone();
        probe.machine.files_wanted = false;
        probe.audio.mix = self.game.audio.mix.take();
        let mut sounds = Vec::new();
        crate::lb::save::with_card_copy(|| {
            let lent = probe.lend_model();
            (_, sounds) = super::live::record_entry_sounds(|| {
                with_feed(console, |_| {
                    Running {
                        game: &mut probe,
                        data: &self.data,
                    }
                    .next_scene()
                })
            });
            lent.give_back(&mut probe.objs.heap);
            read_song(&mut probe, &mut self.data, console);
            let lent = probe.lend_model();
            let mut r = Running {
                game: &mut probe,
                data: &self.data,
            };
            with_feed(console, |read| r.take_alarm_reads(read));
            r.begin_scene_loop();
            lent.give_back(&mut probe.objs.heap);
        });
        self.game.ft.data.files.from_cache = probe.ft.data.files.from_cache;
        let counters = super::live::ConsoleAt::of(&probe);
        (probe.leave_timeline(), sounds, counters)
    }

    /// One engine tick of the live match, as a console runs it: every poll the match's
    /// timeline queues takes the controllers' next read ([`super::vs_match::Match::step_live_tick`]),
    /// the pad alarm's handler probing the console's card slots.
    fn live_tick(&mut self, console: &mut dyn Console) -> (Frame, bool) {
        let (t, render) = self.with_card(|s| {
            let lent = s.game.lend_model();
            let mut r = Running {
                game: &mut s.game,
                data: &s.data,
            };
            let out = with_feed(console, |read| {
                scene::step_session_tick(&mut r, read, false)
            });
            lent.give_back(&mut s.game.objs.heap);
            out
        });
        let out = Frame {
            events: std::mem::take(&mut self.game.events),
            pads: t.pads,
            ended: t.ended,
            draws: Vec::new(),
        };
        (out, render)
    }

    /// The live match's scene has ended: the menus' session comes back and takes what the
    /// match leaves (`live::Back`), its VS scene ended.
    /// The menus' session goes on from the console's timeline and audio as the match leaves
    /// them (`live::Timeline`), with the console's preload cache as the scene's entry left it
    /// ([`Aside`]).
    fn hand_back(&mut self) {
        let aside = self.aside.take().expect("a live match");
        let lent = self.game.lend_model();
        let back = Running {
            game: &mut self.game,
            data: &self.data,
        }
        .live_match_back();
        lent.give_back(&mut self.game.objs.heap);
        let at = self.game.leave_timeline();
        self.live_files.clear();
        let Aside {
            game,
            data,
            cache,
            cache_clock,
            console,
        } = *aside;
        let live = std::mem::replace(&mut self.game, game);
        self.game.take_match_statics(&live, &console);
        self.game.forget_live_match_heap();
        // The preload cache as the console's entry left it, its copy alarms timed from then.
        self.game.audio.dvd = cache;
        self.game.audio.clock = cache_clock;
        let theirs = std::mem::replace(&mut self.data, data);
        let back_records = back.records;
        self.game.take_back_live_match(back);
        if self.game.gm.unlocks.codes == 0 {
            let mut r = Running {
                game: &mut self.game,
                data: &self.data,
            };
            for n in [super::gm::RECORD_MEW, super::gm::RECORD_CEREBI] {
                if back_records & (1 << n) != 0 {
                    r.record_rare_pokemon(n);
                }
            }
        }
        self.preload_image_digest = None;
        self.trophy_models_all_present = None;
        self.trophy_models_prefetched = None;
        self.game.go_on_from(at, &theirs, &mut self.data);
    }

    fn trophy_prefetch_key(&self, scope: u64) -> Option<(u64, u64, u64)> {
        let dataf = self.game.ft.data.files.archive_id("TyDataf.dat")?;
        Some((
            self.data.get(dataf).serial(),
            trophy_archives_digest(&self.game.ft.data.files.archives),
            scope,
        ))
    }

    /// Memoized [`any_trophy_model_missing`] keyed by `(TyDataf.dat serial, loaded archive digest)`.
    fn any_trophy_model_missing_cached(&mut self) -> bool {
        let Some(dataf) = self.game.ft.data.files.archive_id("TyDataf.dat") else {
            self.trophy_models_all_present = None;
            return false;
        };
        let key = (
            self.data.get(dataf).serial(),
            trophy_archives_digest(&self.game.ft.data.files.archives),
        );
        if self.trophy_models_all_present == Some(key) {
            return false;
        }
        let missing = any_trophy_model_missing(&self.game, &self.data);
        self.trophy_models_all_present = (!missing).then_some(key);
        missing
    }

    /// Whether a memory card was inserted in either slot at power-on.
    pub fn has_card(&self) -> bool {
        self.setup.card.is_some() || self.setup.card_b.is_some()
    }

    /// Whether a live match of the Slippi ruleset is running (`game::live`): the session's
    /// game and archives are the match's.
    pub fn in_live_match(&self) -> bool {
        self.aside.is_some()
    }

    /// Launches a Slippi online live match directly from the current menus session (setting the
    /// menus aside untouched in `self.aside`) using an explicit [`super::vs_match::ReplayStart`],
    /// `frozen_ps` toggle, and optional rollback-aware [`super::record::Setup`].
    pub fn start_online_match(
        &mut self,
        start: &super::vs_match::ReplayStart,
        frozen_ps: bool,
        record: Option<super::record::Setup>,
        console: &mut dyn Console,
    ) -> Result<(), String> {
        if self.aside.is_some() {
            return Err("online match is already active".to_owned());
        }
        let mut settings = super::vs_match::Settings::live_online(start, frozen_ps)
            .map_err(|e| format!("invalid online match setup: {e:?}"))?;
        settings.disc = self.setup.disc;
        settings.dsp = self.setup.dsp;
        if self.live_model {
            settings.keep_model();
        }
        settings.follow_playback_camera = self.follow_playback_camera;
        settings.record = record;
        let reuse = super::vs_match::Reuse {
            data: &self.data,
            game: &self.game,
            skip_tail_check: !self.live_model,
        };
        let enable_mix = self.game.audio.mix.is_some();
        let _fp = super::vs_match::FpModeGuard::enter(gekko_fp::FpMode::Slippi);
        let console = std::cell::RefCell::new(console);
        let mut m = super::vs_match::Match::start_reusing_from(
            &settings,
            &mut |n| console.borrow_mut().file(n),
            &mut |n| console.borrow_mut().entrynum(n),
            &reuse,
            &mut |game, _| {
                if enable_mix {
                    game.audio.mix = Some(crate::audio::mix::MixLog::default());
                }
            },
        );
        m.game.objs.display.state_only = self.game.objs.display.state_only;
        m.game.cosmetic = self.game.cosmetic.clone();
        if let Some(c) = m.game.audio.clock.as_mut() {
            c.online_1to1 = true;
            c.pads = 0;
            c.ticks_left = 0;
        }
        m.game
            .pads
            .flush_queue(crate::input::controller::Flush::Throwaway);
        let cache = self.game.audio.dvd.clone();
        let cache_clock = self.game.audio.clock.clone();
        let console_at = super::live::ConsoleAt::of(&self.game);
        self.live_files = m.files;
        let game = std::mem::replace(&mut self.game, *m.game);
        let data = std::mem::replace(&mut self.data, m.data);
        self.aside = Some(Box::new(Aside {
            game,
            data,
            cache,
            cache_clock,
            console: console_at,
        }));
        Ok(())
    }

    /// Exits an active live match started via [`Session::start_online_match`] and restores the
    /// saved menus session cleanly without entering Melee's offline VS results screen. Returns
    /// `true` if a live match was exited.
    pub fn exit_online_match(&mut self) -> bool {
        let Some(aside) = self.aside.take() else {
            return false;
        };
        self.live_files.clear();
        let Aside {
            game,
            data,
            cache,
            cache_clock,
            console: _,
        } = *aside;
        let cosmetic = self.game.cosmetic.clone();
        self.game = game;
        self.game.cosmetic = cosmetic;
        self.game.audio.dvd = cache;
        self.game.audio.clock = cache_clock;
        self.data = data;
        true
    }

    /// The `gekko_fp` rounding mode that applies to the currently running scene: `FpMode::Slippi`
    /// while an active Slippi live match is running in `self.aside` (even when the console's
    /// offline settings selected `Ruleset::Vanilla`), otherwise `self.setup.ruleset.fp_mode()`.
    #[inline]
    pub fn active_fp_mode(&self) -> gekko_fp::FpMode {
        if self.aside.is_some() && self.game.rules.is_slippi() {
            gekko_fp::FpMode::Slippi
        } else {
            self.setup.ruleset.fp_mode()
        }
    }

    /// Enters this session's active `gekko_fp` mode for direct simulation calls outside
    /// `boot`/`step_tick`/`render`, restoring the caller's prior mode when the guard drops.
    pub fn fp_guard(&self) -> super::vs_match::FpModeGuard {
        super::vs_match::FpModeGuard::enter(self.active_fp_mode())
    }

    /// Takes a frame's buffers back once the frontend is done with it, so later frames fill
    /// them rather than allocating new ones. Changes nothing the game reads.
    pub fn recycle(&mut self, mut frame: Frame) {
        frame.events.clear();
        // The texts' draws keep their storage for the next frame's layouts.
        let spares = &mut self.game.objs.display.spare_texts;
        for d in frame.draws.drain(..) {
            if let crate::hsd::display::Draw::SisText(t) = d {
                spares.push(t);
            }
        }
        if self.game.events.is_empty() && self.game.events.capacity() < frame.events.capacity() {
            self.game.events = frame.events;
        }
        let draws = &mut self.game.objs.display.draws;
        if draws.is_empty() && draws.capacity() < frame.draws.capacity() {
            *draws = frame.draws;
        }
    }

    /// The frame's display pass after [`Session::step_tick`]: its draw commands.
    pub fn render(&mut self) -> Vec<crate::hsd::display::Draw> {
        let _fp = super::vs_match::FpModeGuard::enter(self.active_fp_mode());
        if self.aside.is_some() {
            // A live match's, as playback's match renders ([`super::vs_match::Match::render`]);
            // the pass's wait can take the pad alarm.
            self.with_card(|s| {
                let lent = s.game.lend_model();
                scene::render_screen(&mut Running {
                    game: &mut s.game,
                    data: &s.data,
                });
                lent.give_back(&mut s.game.objs.heap);
            });
            return std::mem::take(&mut self.game.objs.display.draws);
        }
        // The pass's wait can take the pad alarm, whose handler probes the card.
        self.with_card(|s| {
            let lent = s.game.lend_model();
            let mut r = Running {
                game: &mut s.game,
                data: &s.data,
            };
            // The pass's wait starts a save a process marked (`lb_8001CC84`).
            r.card_writer_kick_due();
            r.game.audio.render_start(r.data);
            r.card_writer_take();
            scene::render_screen(&mut r);
            lent.give_back(&mut s.game.objs.heap);
        });
        std::mem::take(&mut self.game.objs.display.draws)
    }
}

/// Whether a `FILES` entry is read and parsed at `boot()` rather than lazily on scene entry.
/// Every other `FILES` entry still gets its `(entrynum, len)` recorded via `console.file_info`
/// so `files.entries` and `Dvd::sizes` stay identical at boot.
fn is_boot_file(name: &str, prog_first: bool, has_card: bool) -> bool {
    matches!(
        name,
        "LbRb.dat"
            | "EfMnData.dat"
            | "EfCoData.dat"
            | "ItCo.usd"
            | "IfAll.usd"
            | "TyDatai.usd"
            | "TyDataf.dat"
    ) || (!prog_first
        && matches!(
            name,
            "LbMcGame.usd" | "NtMemAc.usd" | "NtMsgWin.dat" | "SdMsgBox.usd"
        ))
        || (prog_first && matches!(name, "NtProge.dat" | "SdProge.usd"))
        || (has_card
            && matches!(
                name,
                "IfAll.dat" | "NtMemAc.dat" | "SdMsgBox.dat" | "TyDatai.dat"
            ))
}

/// All trophy model archive names from `TyDataf.dat`'s `tyModelFileTbl` and `tyModelFileUsTbl`,
/// deduplicated in table order.
fn all_trophy_model_names(game: &Game, data: &Archives) -> Vec<String> {
    let dataf = game.ft.data.files.archive("TyDataf.dat");
    let a = data.get(dataf);
    let mut models = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (table, n) in [
        ("tyModelFileTbl", super::ty::TROPHY_COUNT),
        ("tyModelFileUsTbl", 5),
    ] {
        let Some(at) = a.public(table).map(|o| o as usize) else {
            continue;
        };
        for i in 0..n {
            let Some(name) = a.data().get(at + 0x54 * i + 4..at + 0x54 * i + 0x24) else {
                break;
            };
            let len = name.iter().position(|&b| b == 0).unwrap_or(name.len());
            let name = String::from_utf8_lossy(&name[..len]).into_owned();
            if seen.insert(name.clone()) {
                models.push(name);
            }
        }
    }
    models
}

/// Borrowed trophy model archive name bytes for `trophy` in `TyDataf.dat` (no heap allocation).
fn trophy_model_name_bytes<'a>(game: &Game, data: &'a Archives, trophy: i32) -> Option<&'a [u8]> {
    let dataf = game.ft.data.files.archive_id("TyDataf.dat")?;
    let a = data.get(dataf);
    let bytes = a.data();
    let find_in = |table: &str, count: usize| -> Option<&'a [u8]> {
        let at = a.public(table)? as usize;
        for i in 0..count {
            let off = at + 0x54 * i;
            let id = u32::from_be_bytes(bytes[off..off + 4].try_into().ok()?) as i32;
            if id == trophy {
                let raw = &bytes[off + 4..off + 0x24];
                let len = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
                return Some(&raw[..len]);
            }
        }
        None
    };
    if super::gm::language_setting_is_us()
        && let Some(raw) = find_in("tyModelFileUsTbl", 5)
    {
        return Some(raw);
    }
    find_in("tyModelFileTbl", super::ty::TROPHY_COUNT)
}

/// The trophy model archive name for `trophy` in `TyDataf.dat` (matching `Running::toy_model_file`).
pub(crate) fn trophy_model_name(game: &Game, data: &Archives, trophy: i32) -> Option<String> {
    trophy_model_name_bytes(game, data, trophy).map(|raw| String::from_utf8_lossy(raw).into_owned())
}

/// Fast digest of `files.archives` (length + archive IDs) used to validate the non-state
/// `trophy_models_all_present` memo across archive loads or snapshot restores.
fn trophy_archives_digest(archives: &[(String, melee_data::archive::ArchiveId)]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ (archives.len() as u64);
    for &(_, id) in archives {
        h ^= u64::from(id.0);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Returns `true` if any trophy model archive listed in `TyDataf.dat` is not yet parsed into
/// `files.archives` (zero heap allocation fast-path check).
fn any_trophy_model_missing(game: &Game, data: &Archives) -> bool {
    let Some(dataf) = game.ft.data.files.archive_id("TyDataf.dat") else {
        return false;
    };
    let a = data.get(dataf);
    for (table, n) in [
        ("tyModelFileTbl", super::ty::TROPHY_COUNT),
        ("tyModelFileUsTbl", 5),
    ] {
        let Some(at) = a.public(table) else {
            continue;
        };
        let at = at as usize;
        for i in 0..n {
            let raw = &a.data()[at + 0x54 * i + 4..at + 0x54 * i + 0x24];
            let len = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
            if let Ok(name) = std::str::from_utf8(&raw[..len])
                && game.ft.data.files.archive_id(name).is_none()
            {
                return true;
            }
        }
    }
    false
}

/// The single trophy model `toy_gallery` loads on entry into `GameScene::TrophyGallery`, matching
/// `toy_on_enter` (`t.sort = 0, t.sort_dir = 0`) -> `toy_sort_keys` -> `toy_order(0, false)` ->
/// `toy_display_list(false)`.
fn initial_gallery_trophy(game: &Game, data: &Archives, us: bool) -> Option<i32> {
    let own_table = super::gm::is_1p_mode(game) || game.game_mode == GameMode::TrophyLottery;
    let (flags, count) = if own_table {
        (&game.toys.table.flags, i32::from(game.toys.table.count))
    } else {
        (
            &game.game_data.card.save_data.trophy_flags,
            i32::from(game.game_data.card.save_data.trophy_count),
        )
    };
    if count <= 0 {
        return None;
    }
    let datai_name = if us { "TyDatai.usd" } else { "TyDatai.dat" };
    let datai = game.ft.data.files.archive_id(datai_name)?;
    let a = data.get(datai);
    let at = a.public("tyModelSortTbl")? as usize;
    let bytes = a.data();
    let mut sort0 = Vec::with_capacity(count as usize);
    for (i, &flag) in flags.iter().enumerate().take(super::ty::TROPHY_COUNT) {
        if flag as u8 != 0 {
            let off = at + 0xC * i;
            let k = u16::from_be_bytes(bytes[off..off + 2].try_into().ok()?) as i16;
            sort0.push(k);
        }
    }
    let total = count as usize;
    let t = &game.toys.table;
    if sort0.iter().take(total).any(|&k| k == t.selected_trophy) {
        return Some(i32::from(t.selected_trophy));
    }
    let sel = if t.selected < 0 || i32::from(t.selected) > count {
        0usize
    } else {
        t.selected as usize
    };
    Some(i32::from(sort0.get(sel).copied().unwrap_or(0)))
}

fn trophy_gallery_scope_digest(game: &Game) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ 1;
    let mix = |h: &mut u64, v: u64| {
        *h ^= v;
        *h = h.wrapping_mul(0x0000_0100_0000_01b3);
    };
    mix(
        &mut h,
        u64::from(game.gm.db_level >= super::gm::DB_DEBUG_ROM),
    );
    mix(&mut h, u64::from(super::gm::language_setting_is_us()));
    for &b in &game.game_data.card.save_data.trophy_flags {
        mix(&mut h, u64::from(b as u8 != 0));
    }
    for &b in &game.toys.table.flags {
        mix(&mut h, u64::from(b as u8 != 0));
    }
    h
}

/// The trophy model archive names currently owned in the save or trophy table.
fn owned_trophy_model_names(game: &Game, data: &Archives) -> Vec<String> {
    let Some(dataf) = game.ft.data.files.archive_id("TyDataf.dat") else {
        return Vec::new();
    };
    let a = data.get(dataf);
    let bytes = a.data();
    let mut by_id: std::collections::HashMap<i32, &str> =
        std::collections::HashMap::with_capacity(super::ty::TROPHY_COUNT);
    if let Some(at) = a.public("tyModelFileTbl").map(|o| o as usize) {
        for i in 0..super::ty::TROPHY_COUNT {
            let off = at + 0x54 * i;
            if let Some(id_bytes) = bytes.get(off..off + 4) {
                let id = u32::from_be_bytes(id_bytes.try_into().unwrap()) as i32;
                let raw = &bytes[off + 4..off + 0x24];
                let len = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
                if let Ok(name) = std::str::from_utf8(&raw[..len]) {
                    by_id.entry(id).or_insert(name);
                }
            }
        }
    }
    if super::gm::language_setting_is_us()
        && let Some(at) = a.public("tyModelFileUsTbl").map(|o| o as usize)
    {
        for i in 0..5 {
            let off = at + 0x54 * i;
            if let Some(id_bytes) = bytes.get(off..off + 4) {
                let id = u32::from_be_bytes(id_bytes.try_into().unwrap()) as i32;
                let raw = &bytes[off + 4..off + 0x24];
                let len = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
                if let Ok(name) = std::str::from_utf8(&raw[..len]) {
                    by_id.insert(id, name);
                }
            }
        }
    }
    let mut models = Vec::new();
    let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let save = &game.game_data.card.save_data.trophy_flags;
    let table = &game.toys.table.flags;
    for i in 0..super::ty::TROPHY_COUNT {
        if (save[i] as u8 > 0 || table[i] as u8 > 0)
            && let Some(&name) = by_id.get(&(i as i32))
            && seen.insert(name)
        {
            models.push(name.to_owned());
        }
    }
    models
}

/// Whether the song `stem` names is one the music stream has (`files`, by entry number),
/// known without the disc: the last song looked up (`read`, with its entry number) is `stem`'s
/// and its entry is there. A different song, or the same one after a restore took its entry
/// away, is looked up on the disc again.
fn song_had(
    read: Option<([u8; 0x40], i32)>,
    stem: &[u8; 0x40],
    files: &[(i32, melee_data::archive::ArchiveId)],
) -> bool {
    read.is_some_and(|(r, entrynum)| r == *stem && files.iter().any(|f| f.0 == entrynum))
}

/// [`Session::read_song`] for `game`, its file added to `data`: the song's entry number, none
/// when no song is named.
fn read_song(game: &mut Game, data: &mut Archives, console: &mut dyn Console) -> Option<i32> {
    let stem = game.audio.lb.stem;
    let len = stem.iter().position(|&c| c == 0).unwrap_or(stem.len());
    if len <= 1 {
        return None;
    }
    let path = std::str::from_utf8(&stem[1..len]).expect("a music path");
    if let Some(entrynum) = console.entrynum(path)
        && game.audio.devcom.files.iter().any(|f| f.0 == entrynum)
    {
        return Some(entrynum);
    }
    let file = console.file(path);
    if !game.audio.devcom.files.iter().any(|f| f.0 == file.entrynum) {
        // A song read again after a rollback's restore (`session-sync`) takes the archive
        // its first read added: the archives are shared, never part of a snapshot.
        let id = match data.find_raw(&file.bytes) {
            Some(id) => id,
            None => data.add(Archive::raw_owned(file.bytes)),
        };
        game.audio.devcom.files.push((file.entrynum, id));
    }
    Some(file.entrynum)
}

impl Running<'_> {
    /// `main` from the audio setup to the modes' loop's first scene.
    #[doc(alias = "db_EnableItemSpawns")]
    #[doc(alias = "main")]
    #[doc(alias = "gmMain_8015FDA0")]
    fn boot_main(
        &mut self,
        bank: &crate::lb::audio::SoundBank,
        [card_in, card_b_in]: [bool; 2],
        (dtv, progressive): (bool, bool),
        develop: Option<Develop>,
        console: &mut dyn Console,
    ) {
        // `lbAudioAx_8002838C`, then `lb_80019AAC(gmMain_8015FD24)`: the frame clocks and the
        // pads, whose alarm the timeline runs from the audio setup.
        let aram_next = self.game.audio.lb_boot(self.data);
        if let Some(c) = self.game.audio.clock.as_mut() {
            c.alarm_times = Some(Vec::new());
        }
        self.game.pacing = crate::lb::pacing::Pacing::new();
        // The VI callbacks (`gmMain_8015FDA0` does nothing, `HSD_VIDrawDoneXFB`) and
        // `HSD_VISetBlack` are the platform's video.
        let d = self.dvd_mut();
        d.memory.init(aram_next);
        let arena = (
            crate::hsd::heap::arena_lo(crate::hsd::heap::CONSOLE_HEAPS)
                + crate::hsd::heap::AUDIO_HEAP_SIZE,
            crate::hsd::heap::ARENA_HI,
        );
        let mem = std::mem::take(&mut d.memory);
        d.heaps.init(arena, &mem);
        d.memory = mem;
        d.init_cache();
        // `lbArq_80014D2C`: the ARAM request queue, which the timeline's ARAM loads stand for.
        self.game.card_tasks.init();
        self.game.card_game.init(card_in);
        let card_b = if card_b_in && self.game.audio.boot_delay != 0 {
            self.boot_probe_slot_b()
        } else {
            card_b_in
        };
        self.game.snap.init([card_in, card_b]);
        self.init_main_lib();
        self.game.audio.movie.init();
        // `HSD_SisLib_803A6048(0xC000)`: the boot's text heap, in HSD's boot heap, which the
        // first scene's heap replaces.
        self.game.sis.init(0xC000);
        self.reset_game_data(bank);
        // The USB host check reads the level `gmMain_8015FDA4` set (retail's: no host), and
        // `db_InitScreenshot` clears the screenshot's state. A developer setting raises the
        // level from here, where ssbm-rs's runner does.
        self.game.db_init_screenshot();
        if let Some(d) = develop {
            assert!(
                (0..=4).contains(&d.level),
                "DbLevel {} isn't a DbLKind",
                d.level
            );
            self.game.gm.db_level = d.level;
            self.game.gm.develop_ini |= d.ini;
        }
        // The boot's report (`OSReport`) changes nothing but reads the clock
        // (`lbTime_GetTimeInSeconds`); `db_EnableItemSpawns` (`gmMain_804D6594` is false on
        // a retail disc), `db_ClearFPUExceptions`.
        self.game.audio.clock_read(self.data, TB_READ);
        self.game.gm.boot_report_secs = Some(self.session_seconds());
        self.game.it.db_menu.ItemSpawnsEnabled = 1;
        self.start_modes(dtv, progressive);
        self.next_scene();
        self.take_alarm_reads(&mut || console.read_pads());
        self.begin_scene_loop();
    }

    /// The pad alarm's firings so far in a scene's entry run their frames of rumble now,
    /// ahead of their reads ([`Self::take_alarm_reads`]): a rumble the entry starts begins
    /// after them, as the original's alarm handlers ran each in its time.
    pub fn alarm_rumble_catch_up(&mut self) {
        super::gm::scene::alarm_rumble_catch_up(self.game, self.data);
    }

    /// `HSD_PadRenewStatus` from the game's code (the trophy screens'): the pad alarm's reads
    /// the timeline counted meanwhile queued, then a `PADRead` of its own (the console's next
    /// read) queued after them (`HSD_PadRenewRawStatus(0)`), and the master, copy and game
    /// statuses renewed from the oldest.
    #[doc(alias = "HSD_PadRenewStatus")]
    pub fn pads_renew_status(&mut self) {
        // `PADRead`'s serial interface registers: three reads, as the alarm handler's.
        self.game.audio.clock_read(self.data, 3 * REG_READ);
        self.take_alarm_reads(&mut direct_read);
        let before = u32::from(self.game.pads.lib.qcount);
        let now = direct_read();
        let p = &mut self.game.pads;
        p.renew_raw(self.data, now, false, false);
        p.renew_master();
        p.renew_copy();
        p.renew_game();
        // Its own poll queued and the oldest taken: the polls the scene's loop can take are
        // one fewer when the queue was full (`qtype` 0 merges the newest into the oldest).
        let after = u32::from(self.game.pads.lib.qcount);
        if let Some(c) = self.game.audio.clock.as_mut() {
            c.pads = (c.pads + after).saturating_sub(before);
        }
    }

    /// The pad alarm's reads while the boot or a scene's preparation ran, which the
    /// timeline counted (`HSD_PadRenewRawStatus` from the alarm, a `PADRead` each), into the
    /// pad library's queue; the scene loop's start then keeps the newest.
    pub fn take_alarm_reads(&mut self, read: &mut dyn FnMut() -> PadData) {
        let Some(c) = self.game.audio.clock.as_ref() else {
            return;
        };
        // Each firing since the last tick is a read; the ones the last tick already read
        // are in the queue.
        let n = c.pads.saturating_sub(u32::from(self.game.pads.lib.qcount));
        for _ in 0..n {
            let now = read();
            self.game.pads.renew_raw(self.data, now, false, false);
        }
        let qcount = u32::from(self.game.pads.lib.qcount);
        if let Some(c) = &mut self.game.audio.clock {
            c.pads = c.pads.min(qcount);
        }
    }
}

/// The buttons held as the game starts, `db_GetGameLaunchButtonState`: the first port with a
/// controller, read until no port is busy (each read after a retrace, which the platform
/// times). Holding B asks for the progressive scan prompt (`gm_801A4510`).
#[doc(alias = "db_GetGameLaunchButtonState")]
fn launch_buttons(console: &mut dyn Console) -> u16 {
    // Real consoles settle pad polling within a few retraces; bound the loop so a finite recorded
    // input stream whose tail stays ERR_NOT_READY / ERR_TRANSFER cannot hang boot forever.
    const MAX_POLLS: usize = 600;
    let mut status = [crate::input::pad::PadStatus::default(); 4];
    for _ in 0..MAX_POLLS {
        status = console.read_pads();
        if !status
            .iter()
            .any(|s| s.err == ERR_NOT_READY || s.err == ERR_TRANSFER)
        {
            break;
        }
    }
    status
        .iter()
        .find(|s| s.err == ERR_NONE)
        .map_or(0, |s| s.button)
}

/// The debug level, `gmMain_8015FDA4`: a disc with `/develop.ini` is a development one, whose
/// levels the launch buttons pick; a retail disc runs at `DbLKind_Master`.
#[doc(alias = "gmMain_8015FDA4")]
fn db_level(level: i32, console: &mut dyn Console) -> i32 {
    if console.entrynum("/develop.ini").is_some() {
        panic!("a development disc (/develop.ini): its debug levels aren't ported");
    }
    assert_eq!(level, DB_NO_DEBUG_ROM, "DbLevel == DbLKind_NoDebugRom");
    DB_MASTER
}

#[cfg(test)]
mod tests {
    use super::*;
    use melee_data::archive::ArchiveId;

    fn stem(name: &str) -> [u8; 0x40] {
        let mut s = [0; 0x40];
        s[..name.len()].copy_from_slice(name.as_bytes());
        s
    }

    #[test]
    fn a_song_had_skips_the_disc_only_while_its_entry_is_there() {
        let menu = stem("/menu01.hps");
        let files = [(5, ArchiveId(1)), (9, ArchiveId(2))];
        // Nothing looked up yet: the disc.
        assert!(!song_had(None, &menu, &files));
        // The song looked up last, its entry in the stream: no lookup.
        assert!(song_had(Some((menu, 9)), &menu, &files));
        // Another song named: looked up.
        assert!(!song_had(Some((menu, 9)), &stem("/fod.hps"), &files));
        // The same song after a restore took its entry away: looked up again.
        assert!(!song_had(Some((menu, 9)), &menu, &files[..1]));
    }

    #[test]
    fn with_feed_reads_lazily_and_restores_across_panic_and_nesting() {
        struct CountingConsole {
            tag: u16,
            reads: usize,
            unreads: usize,
        }
        impl Console for CountingConsole {
            fn read_pads(&mut self) -> PadData {
                self.reads += 1;
                let mut data = PadData::default();
                data[0].button = self.tag + self.reads as u16;
                data
            }
            fn entrynum(&mut self, _: &str) -> Option<i32> {
                None
            }
            fn file(&mut self, _: &str) -> DiscFile {
                unreachable!()
            }
            fn unread(&mut self, n: usize) {
                self.unreads += n;
            }
        }

        let mut console = CountingConsole {
            tag: 0x100,
            reads: 0,
            unreads: 0,
        };
        // Zero reads inside `with_feed` calls `read_pads` zero times.
        with_feed(&mut console, |_| {});
        assert_eq!((console.reads, console.unreads), (0, 0));

        // Panic unwind restores `FEED` cleanly; only the single read before the panic occurred.
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            with_feed(&mut console, |read| {
                let first = read();
                assert_eq!(first[0].button, 0x101);
                panic!("simulated step panic");
            });
        }));
        assert!(panicked.is_err());
        assert_eq!((console.reads, console.unreads), (1, 0));

        // Outside `with_feed`, `direct_read` panics cleanly (no dangling pointer left behind).
        let outside = std::panic::catch_unwind(direct_read);
        assert!(outside.is_err());

        // Subsequent `with_feed` and nested `with_feed` (both returning and unwinding) invoke
        // `read_pads` exactly once per read and restore the outer console on exit.
        let mut inner = CountingConsole {
            tag: 0x200,
            reads: 0,
            unreads: 0,
        };
        let ok = with_feed(&mut console, |read| {
            let a = read();
            assert_eq!(a[0].button, 0x102);
            let nested = with_feed(&mut inner, |inner_read| {
                let b = inner_read();
                let c = direct_read();
                (b[0].button, c[0].button)
            });
            assert_eq!(nested, (0x201, 0x202));
            let inner_panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                with_feed(&mut inner, |inner_read| {
                    let _ = inner_read();
                    panic!("inner panic");
                });
            }));
            assert!(inner_panicked.is_err());
            let d = direct_read();
            assert_eq!(d[0].button, 0x103);
            42
        });
        assert_eq!(ok, 42);
        assert_eq!((console.reads, console.unreads), (3, 0));
        assert_eq!((inner.reads, inner.unreads), (3, 0));
    }

    struct CountingDisc<'a> {
        disc: &'a melee_data::disc::Disc,
        pads: PadData,
        file_calls: usize,
        file_bytes: u64,
        info_calls: usize,
    }

    impl<'a> CountingDisc<'a> {
        fn new(disc: &'a melee_data::disc::Disc) -> Self {
            Self {
                disc,
                pads: PadData::default(),
                file_calls: 0,
                file_bytes: 0,
                info_calls: 0,
            }
        }
    }

    impl Console for CountingDisc<'_> {
        fn read_pads(&mut self) -> PadData {
            self.pads
        }
        fn entrynum(&mut self, path: &str) -> Option<i32> {
            self.disc.entrynum(path.trim_start_matches('/')).ok()
        }
        fn file_info(&mut self, path: &str) -> (i32, u32) {
            self.info_calls += 1;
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
            let bytes = self
                .disc
                .read_file(path)
                .unwrap_or_else(|e| panic!("{path}: {e}"));
            self.file_calls += 1;
            self.file_bytes += bytes.len() as u64;
            DiscFile {
                entrynum: self
                    .disc
                    .entrynum(path)
                    .unwrap_or_else(|e| panic!("{path}: {e}")),
                bytes,
            }
        }
    }

    #[test]
    fn lazy_boot_defers_non_boot_files_and_loads_on_demand() {
        let Ok(disc_path) = std::env::var("SSBM_DISC") else {
            melee_local_data::skip!("no SSBM_DISC: skipping");
            return;
        };
        let disc = melee_data::disc::Disc::open(&disc_path).expect("disc");

        // 1. Boot with no card defers non-boot archives, trophy models, movies, songs, sound
        //    banks, and fighter effects while keeping all FST metadata complete.
        let mut console = CountingDisc::new(&disc);
        let mut s = Session::new(Setup {
            ruleset: Ruleset::Slippi,
            ..Setup::default()
        });
        s.boot(&mut console);
        assert_eq!(console.file_calls, 18, "only boot files read at power-on");
        let (_, open_len) = s.game.ft.data.files.entry(crate::game::gm::opening::MOVIE);
        assert!(
            console.file_bytes - u64::from(open_len) < 16 * 1024 * 1024,
            "boot read too much non-movie data: {} bytes",
            console.file_bytes - u64::from(open_len)
        );
        let dvd = s.game.audio.dvd.as_ref().expect("preload cache");
        assert_eq!(s.game.ft.data.files.entries.len(), 469);
        assert_eq!(dvd.sizes.len(), 779);
        assert_eq!(dvd.names.len(), 346);
        assert_eq!(s.game.ft.data.files.archives.len(), 11);
        assert_eq!(s.game.audio.devcom.files.len(), 6);
        assert!(s.game.audio.lang_banks[0].is_none());
        assert!(s.game.audio.lang_banks[1].is_some());

        // Deferred trophy models, optional movies, songs, sound banks, and fighter effects are
        // absent at boot, yet their FST entries are already known (`MvOpen.mth` loads at boot to
        // keep the immediate MemCard -> OpeningMovie transition audio-glitch-free).
        let mario_trophy =
            trophy_model_name(&s.game, &s.data, 0).expect("trophy 0 model in TyDataf.dat");
        assert!(s.game.ft.data.files.archive_id(&mario_trophy).is_none());
        let _ = s.game.ft.data.files.entry(&mario_trophy);
        for &movie in MOVIES {
            let (e, _) = s.game.ft.data.files.entry(movie);
            let expected = movie == crate::game::gm::opening::MOVIE;
            assert_eq!(
                s.game.audio.devcom.files.iter().any(|f| f.0 == e),
                expected,
                "{movie}"
            );
        }
        for &bgm in SONGS {
            let e = crate::lb::audio::HPS[bgm];
            assert!(!s.game.audio.devcom.files.iter().any(|f| f.0 == e));
        }
        assert!(
            !s.game
                .audio
                .devcom
                .files
                .iter()
                .any(|f| f.0 == crate::lb::audio::SSM_US[5])
        );
        assert!(s.game.ef.files[3].is_none());
        let _ = s.game.ft.data.files.entry("EfFxData.dat");

        // 2. Stepping past MemCard into OpeningMovie lazily loads MvOpen.mth and song 0x3E
        //    without touching HowTo/Omake movies or trophy models.
        let mut reached_opening = false;
        for _ in 0..120 {
            let (_, render) = s.step_tick(&mut console);
            if render {
                s.render();
            }
            if crate::game::gm::machine::scene_kind(s.game.machine.scene_info)
                == Some(GameScene::OpeningMovie)
            {
                reached_opening = true;
                break;
            }
        }
        assert!(reached_opening, "Slippi boot should reach OpeningMovie");
        let (open_e, _) = s.game.ft.data.files.entry(crate::game::gm::opening::MOVIE);
        assert!(s.game.audio.devcom.files.iter().any(|f| f.0 == open_e));
        assert!(
            s.game
                .audio
                .devcom
                .files
                .iter()
                .any(|f| f.0 == crate::lb::audio::HPS[0x3E])
        );
        let (howto_e, _) = s
            .game
            .ft
            .data
            .files
            .entry(crate::game::gm::howto::HOWTO_MOVIE);
        assert!(!s.game.audio.devcom.files.iter().any(|f| f.0 == howto_e));
        assert!(s.game.ft.data.files.archive_id(&mario_trophy).is_none());

        // 3. On-demand lazy loaders read each deferred trophy/movie/song/bank/lang-bank once
        //    and cache it with zero repeat disc reads and no duplicate `entries`.
        let entries_before = s.game.ft.data.files.entries.len();
        let before = console.file_calls;
        s.ensure_archive(&mario_trophy, &mut console);
        assert_eq!(console.file_calls, before + 1);
        assert!(s.game.ft.data.files.archive_id(&mario_trophy).is_some());
        s.ensure_archive(&mario_trophy, &mut console);
        assert_eq!(console.file_calls, before + 1);

        let before = console.file_calls;
        s.ensure_movie(crate::game::gm::howto::HOWTO_MOVIE, &mut console);
        assert_eq!(console.file_calls, before + 1);
        assert!(s.game.audio.devcom.files.iter().any(|f| f.0 == howto_e));
        s.ensure_movie(crate::game::gm::howto::HOWTO_MOVIE, &mut console);
        assert_eq!(console.file_calls, before + 1);

        let before = console.file_calls;
        s.ensure_song(0x35, &mut console);
        assert_eq!(console.file_calls, before + 1);
        assert!(
            s.game
                .audio
                .devcom
                .files
                .iter()
                .any(|f| f.0 == crate::lb::audio::HPS[0x35])
        );
        s.ensure_song(0x35, &mut console);
        assert_eq!(console.file_calls, before + 1);

        let before = console.file_calls;
        s.ensure_ssm_slot(5, true, &mut console);
        assert_eq!(console.file_calls, before + 1);
        assert!(
            s.game
                .audio
                .devcom
                .files
                .iter()
                .any(|f| f.0 == crate::lb::audio::SSM_US[5])
        );
        s.ensure_ssm_slot(5, true, &mut console);
        assert_eq!(console.file_calls, before + 1);

        let before = console.file_calls;
        s.ensure_lang_bank(0, &mut console);
        assert_eq!(console.file_calls, before + 1);
        assert!(s.game.audio.lang_banks[0].is_some());
        s.ensure_lang_bank(0, &mut console);
        assert_eq!(console.file_calls, before + 1);

        assert_eq!(
            s.game.ft.data.files.entries.len(),
            entries_before,
            "lazy loading pre-indexed files must not duplicate entries"
        );
    }

    #[test]
    fn step_end_scene_loads_wanted_banks_before_card_wait() {
        let Ok(disc_path) = std::env::var("SSBM_DISC") else {
            melee_local_data::skip!("no SSBM_DISC: skipping");
            return;
        };
        let disc = melee_data::disc::Disc::open(&disc_path).expect("disc");
        let mut console = CountingDisc::new(&disc);
        let mut s = Session::new(Setup {
            card: Some(melee_save::Card::blank().into_image()),
            ..Setup::default()
        });
        s.boot(&mut console);
        // Let the boot's initial preload reads drain so `devcom` is idle when CSS exits, as on a
        // real console reaching CSS.
        for _ in 0..30 {
            let _ = s.step_tick(&mut console);
        }
        // Fox's sound bank (slot 11) is deferred at boot.
        assert!(
            !s.game
                .audio
                .devcom
                .files
                .iter()
                .any(|f| f.0 == crate::lb::audio::SSM_US[11]),
            "fox.ssm should be deferred at boot"
        );
        // Put the session in VS Character Select with P1 = Fox ready to exit to Stage Select.
        let css_state = crate::game::gm::registry::states(GameMode::Vs.id())
            .iter()
            .position(|st| st.scene == GameScene::CharacterSelect)
            .expect("VS CSS state") as u8;
        s.game.game_mode = GameMode::Vs.id();
        s.game.machine.routing.curr_mode = GameMode::Vs.id();
        s.game.machine.routing.curr_state_id = css_state;
        s.game.machine.phase = crate::game::gm::machine::Phase::Scene {
            mode: GameMode::Vs.id(),
            scene_mode: GameMode::Vs.id(),
            state: css_state,
            overridden: false,
        };
        s.game.scene.ending = 1;
        s.game.charsel.entered = true;
        s.game.charsel.entered_mode = GameMode::Vs.id();
        s.game.charsel.pending = 0;
        s.game.charsel.doors_used = 0;
        for p in &mut s.game.vs_melee.css.vs.start.players {
            p.slot_type = PlayerKind::None.into();
            p.ckind = Narrow::from_raw(CharacterKind::NONE as i8);
        }
        s.game.vs_melee.css.vs.start.players[0].slot_type = PlayerKind::Human.into();
        s.game.vs_melee.css.vs.start.players[0].ckind = CharacterKind::Fox.into();
        s.game.charsel.tokens[0] = Some(crate::game::mn::charsel::Token {
            addr: 0,
            gobj: crate::hsd::gobj::GObjId(0),
            door: 0,
            held_by: 0,
            color: 0,
            timer: 0,
            target_x: 0.0,
            target_y: 0.0,
            x: 0.0,
            y: 0.0,
        });
        assert!(
            s.card.as_ref().is_some_and(|c| c.waits),
            "memory card device must enable card waits"
        );
        // Queue pending memory card write steps (~600 ms total; `end_scene_loop_after` may consume
        // a couple of steps before `charsel_on_exit`, leaving the rest for `card_game_flush()` to
        // advance the audio clock past `fox.ssm`'s DVD transfer latency during `step_end_scene_flush()`).
        s.game.card_game.write_state = 1;
        s.game.audio.card_writer.steps = vec![
            crate::audio::clock::CardWork {
                step: true,
                ticks: TB_HZ / 10,
                chain: None,
                unmount: false,
            };
            6
        ];
        s.game.audio.card_writer.next = 0;
        s.game.audio.card_writer.done = Some((0, true));

        // Exiting CSS with a memory card runs `charsel_on_exit` (queuing `fox.ssm`) and then
        // `card_complete_all_tasks` (advancing the audio clock); `enter_next_scene` must load
        // wanted banks between those two halves so `devcom_dvd_done` never panics on missing files.
        let card = CardLent::take(&mut s.card);
        s.enter_next_scene(&mut console);
        card.give_back(&mut s.card);

        assert!(
            s.game
                .audio
                .devcom
                .files
                .iter()
                .any(|f| f.0 == crate::lb::audio::SSM_US[11]),
            "fox.ssm should be loaded before card waits finish its devcom transfer"
        );
    }

    #[test]
    fn ensure_image_preload_reads_resolves_deferred_archives_as_file_src() {
        let Ok(disc_path) = std::env::var("SSBM_DISC") else {
            melee_local_data::skip!("no SSBM_DISC: skipping");
            return;
        };
        let disc = melee_data::disc::Disc::open(&disc_path).expect("disc");
        let mut console = CountingDisc::new(&disc);
        let mut s = Session::new(Setup {
            ruleset: Ruleset::Slippi,
            ..Setup::default()
        });
        s.boot(&mut console);

        let deferred = "MnSlChr.usd";
        assert!(
            s.game.ft.data.files.archive_id(deferred).is_none(),
            "{deferred} should be deferred at boot"
        );
        let (dat_entry, dat_len) = s.game.ft.data.files.entry(deferred);
        let (movie_entry, movie_len) = s.game.ft.data.files.entry(MOVIES[0]);
        let dat_at = 0x8090_0000;
        let movie_at = 0x80B0_0000;
        let dvd = s.game.audio.dvd.as_mut().expect("preload cache");
        dvd.image_reads.clear();
        dvd.image_reads
            .push((dat_at, dat_len.next_multiple_of(32), dat_entry));
        dvd.image_reads
            .push((movie_at, movie_len.next_multiple_of(32), movie_entry));

        s.ensure_image_preload_reads(&mut console);
        assert!(
            s.game.ft.data.files.archive_id(deferred).is_some(),
            "deferred DAT archive in image_reads must be parsed before draining"
        );
        assert!(
            s.game.ft.data.files.archive_id(MOVIES[0]).is_none(),
            "non-DAT movie entry in image_reads must not be parsed as an archive"
        );

        let lent = s.game.lend_model();
        Running {
            game: &mut s.game,
            data: &s.data,
        }
        .image_preload_reads();
        lent.give_back(&mut s.game.objs.heap);

        let (_, known) = s.game.objs.heap.image.bytes(&s.data, dat_at, 32);
        assert!(
            known.iter().all(|&k| k),
            "preloaded deferred archive must record known Src::File bytes, not Src::Unknown"
        );
        assert!(
            s.game.objs.heap.image.live_unknown(dat_at, 32).is_empty(),
            "preloaded deferred archive must not leave unknown regions in heap image"
        );
    }

    #[test]
    fn step_tick_skips_post_tick_lazy_loads_when_console_cannot_read_disc() {
        let Ok(disc_path) = std::env::var("SSBM_DISC") else {
            melee_local_data::skip!("no SSBM_DISC: skipping");
            return;
        };
        let disc = melee_data::disc::Disc::open(&disc_path).expect("disc");
        let mut console = CountingDisc::new(&disc);
        let mut s = Session::new(Setup {
            ruleset: Ruleset::Slippi,
            ..Setup::default()
        });
        s.boot(&mut console);

        // Step until OpeningMovie is active.
        let mut reached_opening = false;
        for _ in 0..120 {
            let (_, render) = s.step_tick(&mut console);
            if render {
                s.render();
            }
            if crate::game::gm::machine::scene_kind(s.game.machine.scene_info)
                == Some(GameScene::OpeningMovie)
            {
                reached_opening = true;
                break;
            }
        }
        assert!(reached_opening);

        // Arm the Opening attract demo post-tick bank preload for Fox (not yet loaded).
        s.game.opening.logo_shown = true;
        s.game.opening.preloaded = false;
        s.game.boot_mode.demo.ckinds = [
            CharacterKind::Fox.id() as u8,
            CharacterKind::NONE,
            CharacterKind::NONE,
            CharacterKind::NONE,
        ];
        assert!(
            !s.game
                .audio
                .devcom
                .files
                .iter()
                .any(|f| f.0 == crate::lb::audio::SSM_US[11]),
            "fox.ssm should not yet be loaded"
        );

        struct NoDiscConsole;
        impl Console for NoDiscConsole {
            fn read_pads(&mut self) -> PadData {
                PadData::default()
            }
            fn entrynum(&mut self, path: &str) -> Option<i32> {
                panic!("prediction must not query entrynum({path})")
            }
            fn file(&mut self, path: &str) -> DiscFile {
                panic!("prediction must not read disc file({path})")
            }
            fn can_read_disc(&self) -> bool {
                false
            }
        }

        let mut no_disc = NoDiscConsole;
        let _ = s.step_tick(&mut no_disc);
        assert!(
            !s.game
                .audio
                .devcom
                .files
                .iter()
                .any(|f| f.0 == crate::lb::audio::SSM_US[11]),
            "can_read_disc()==false must skip post-tick lazy loads"
        );

        // On a real console (`can_read_disc() == true`), the next tick loads `fox.ssm`.
        let _ = s.step_tick(&mut console);
        assert!(
            s.game
                .audio
                .devcom
                .files
                .iter()
                .any(|f| f.0 == crate::lb::audio::SSM_US[11]),
            "real console tick should still lazy-load fox.ssm"
        );
    }

    #[test]
    fn read_match_files_and_pre_enter_cover_kirby_opponents_figure_get_and_debug_results() {
        let Ok(disc_path) = std::env::var("SSBM_DISC") else {
            melee_local_data::skip!("no SSBM_DISC: skipping");
            return;
        };
        let disc = melee_data::disc::Disc::open(&disc_path).expect("disc");
        let mut console = CountingDisc::new(&disc);

        let mut start = super::super::structs::StartMeleeData::default();
        for p in &mut start.players {
            p.slot_type = PlayerKind::None.into();
            p.ckind = Narrow::from_raw(CharacterKind::NONE as i8);
        }
        start.players[0].slot_type = PlayerKind::Human.into();
        start.players[0].ckind = CharacterKind::Mario.into();
        start.rules.stkind = Narrow::from_raw(2);

        // 1. Single-player opponent Kirby loads `kirbytm.ssm` (slot 33).
        #[inline(never)]
        fn check_kirby_opponent(
            start: &super::super::structs::StartMeleeData,
            console: &mut CountingDisc<'_>,
        ) {
            let mut s = Session::new(Setup::default());
            s.boot(console);
            let mut sp_start = start.clone();
            sp_start.rules.opponent_list = crate::game::handles::RawPtr(0x8047_9D30);
            s.game.game_mode = GameMode::Classic.id();
            s.game.gm.opponents.kinds = [
                CharacterKind::Kirby.id() as i8,
                CharacterKind::NONE as i8,
                CharacterKind::NONE as i8,
            ];
            assert!(
                !s.game
                    .audio
                    .devcom
                    .files
                    .iter()
                    .any(|f| f.0 == crate::lb::audio::SSM_US[33])
            );
            s.read_match_files(&sp_start, console);
            assert!(
                s.game
                    .audio
                    .devcom
                    .files
                    .iter()
                    .any(|f| f.0 == crate::lb::audio::SSM_US[33]),
                "single-player Kirby opponent must load kirbytm.ssm (slot 33)"
            );
        }

        // 2. GrKind::FigureGet in DebugVs loads `ty::collection::DISC_FILES`.
        #[inline(never)]
        fn check_figure_get(
            start: &super::super::structs::StartMeleeData,
            console: &mut CountingDisc<'_>,
        ) {
            let mut s = Session::new(Setup::default());
            s.boot(console);
            let figure_get_stkind = (0..crate::lb::audio::STAGE_KINDS)
                .find(|&st| crate::lb::audio::ground_kind(st as i32) as i32 == GrKind::FigureGet)
                .expect("FigureGet stage kind") as u16;
            let mut fg_start = start.clone();
            fg_start.rules.stkind = Narrow::from_raw(figure_get_stkind);
            s.game.game_mode = GameMode::DebugVs.id();
            assert!(
                s.game
                    .ft
                    .data
                    .files
                    .archive_id(crate::game::ty::collection::DISC_FILES[0])
                    .is_none()
            );
            s.read_match_files(&fg_start, console);
            for name in crate::game::ty::collection::DISC_FILES {
                assert!(
                    s.game.ft.data.files.archive_id(name).is_some(),
                    "FigureGet in DebugVs must load {name}"
                );
            }
        }

        // 3. Debug Menu -> Result Test pre-enter loads all character `.ssm` banks + announcer.
        #[inline(never)]
        fn check_debug_results(console: &mut CountingDisc<'_>) {
            let mut s = Session::new(Setup::default());
            s.boot(console);
            assert!(
                !s.game
                    .audio
                    .devcom
                    .files
                    .iter()
                    .any(|f| f.0 == crate::lb::audio::SSM_US[30])
            );
            s.ensure_pre_enter_files(GameMode::Debug.id(), GameScene::Results, console);
            for slot in [5usize, 11, 14, 30] {
                assert!(
                    s.game
                        .audio
                        .devcom
                        .files
                        .iter()
                        .any(|f| f.0 == crate::lb::audio::SSM_US[slot]),
                    "Debug Result Test must pre-load ssm slot {slot}"
                );
            }
        }

        check_kirby_opponent(&start, &mut console);
        check_figure_get(&start, &mut console);
        check_debug_results(&mut console);
    }

    #[test]
    fn classic_css_exit_loads_character_bank_before_mode_exit_announcer_wait() {
        let Ok(disc_path) = std::env::var("SSBM_DISC") else {
            melee_local_data::skip!("no SSBM_DISC: skipping");
            return;
        };
        let disc = melee_data::disc::Disc::open(&disc_path).expect("disc");
        let mut console = CountingDisc::new(&disc);
        let mut s = Session::new(Setup::default());
        s.boot(&mut console);
        for _ in 0..30 {
            let _ = s.step_tick(&mut console);
        }
        // Enter Classic mode's CSS through the real mode load + scene entry sequence.
        s.game.machine.routing.curr_mode = GameMode::Classic.id();
        s.game.machine.phase = crate::game::gm::machine::Phase::StartMode;
        s.game.machine.get_override = None;
        let card = CardLent::take(&mut s.card);
        s.enter_next_scene(&mut console);
        card.give_back(&mut s.card);
        assert_eq!(
            crate::game::gm::machine::scene_kind(s.game.machine.scene_info),
            Some(GameScene::CharacterSelect)
        );
        assert!(
            !s.game
                .audio
                .devcom
                .files
                .iter()
                .any(|f| f.0 == crate::lb::audio::SSM_US[11]),
            "fox.ssm should still be deferred before Classic CSS exits"
        );

        // Select Fox on port 0 with coin placed down and exit Classic CSS.
        s.game.scene.ending = 1;
        s.game.charsel.pending = 0;
        s.game.one_player.css.vs.start.players[0].slot_type = PlayerKind::Human.into();
        s.game.one_player.css.vs.start.players[0].ckind = CharacterKind::Fox.into();
        if let Some(t) = s.game.charsel.tokens[0].as_mut() {
            t.held_by = 0;
        } else {
            s.game.charsel.tokens[0] = Some(crate::game::mn::charsel::Token {
                addr: 0,
                gobj: crate::hsd::gobj::GObjId(0),
                door: 0,
                held_by: 0,
                color: 0,
                timer: 0,
                target_x: 0.0,
                target_y: 0.0,
                x: 0.0,
                y: 0.0,
            });
        }

        let card = CardLent::take(&mut s.card);
        s.enter_next_scene(&mut console);
        card.give_back(&mut s.card);

        assert!(
            s.game
                .audio
                .devcom
                .files
                .iter()
                .any(|f| f.0 == crate::lb::audio::SSM_US[11]),
            "fox.ssm should be loaded between charsel_on_exit and classic_exit_css"
        );
        assert_eq!(
            crate::game::gm::machine::scene_kind(s.game.machine.scene_info),
            Some(GameScene::ClassicIntro)
        );
    }

    #[test]
    fn event_match_entry_loads_event_banks_before_announcer_wait() {
        let Ok(disc_path) = std::env::var("SSBM_DISC") else {
            melee_local_data::skip!("no SSBM_DISC: skipping");
            return;
        };
        let disc = melee_data::disc::Disc::open(&disc_path).expect("disc");
        let mut console = CountingDisc::new(&disc);
        let mut s = Session::new(Setup::default());
        s.boot(&mut console);
        for _ in 0..30 {
            let _ = s.step_tick(&mut console);
        }
        // Event 1 ("Trouble King") pits Mario (slot 19) against Bowser (slot 15) on Battlefield.
        assert!(
            !s.game
                .audio
                .devcom
                .files
                .iter()
                .any(|f| f.0 == crate::lb::audio::SSM_US[15]),
            "koopa.ssm should be deferred at boot"
        );
        s.game.game_data.vs.event.event = 0;
        s.game.machine.routing.curr_mode = GameMode::Event.id();
        s.game.machine.phase = crate::game::gm::machine::Phase::StartMode;
        s.game.machine.get_override = None;

        let card = CardLent::take(&mut s.card);
        s.enter_next_scene(&mut console);
        card.give_back(&mut s.card);

        assert!(
            s.game
                .audio
                .devcom
                .files
                .iter()
                .any(|f| f.0 == crate::lb::audio::SSM_US[15]),
            "event_enter_vs must have Event 1's character/stage banks loaded before announcer wait"
        );
        assert_eq!(
            crate::game::gm::machine::scene_kind(s.game.machine.scene_info),
            Some(GameScene::Vs)
        );
    }

    #[test]
    fn ensure_image_preload_reads_loads_queued_cache_entries() {
        let Ok(disc_path) = std::env::var("SSBM_DISC") else {
            melee_local_data::skip!("no SSBM_DISC: skipping");
            return;
        };
        let disc = melee_data::disc::Disc::open(&disc_path).expect("disc");
        let mut console = CountingDisc::new(&disc);
        let mut s = Session::new(Setup {
            ruleset: Ruleset::Slippi,
            ..Setup::default()
        });
        s.boot(&mut console);

        let deferred = "EfFxData.dat";
        assert!(
            s.game.ft.data.files.archive_id(deferred).is_none(),
            "{deferred} should be deferred at boot"
        );
        let (entry_num, len) = s.game.ft.data.files.entry(deferred);
        let dvd = s.game.audio.dvd.as_mut().expect("preload cache");
        dvd.image_reads.clear();
        let slot = dvd
            .cache
            .entries
            .iter_mut()
            .find(|e| e.state == 0)
            .expect("free preload cache entry");
        slot.state = 1;
        slot.kind = 3;
        slot.load_score = 100;
        slot.entry_num = entry_num as i16;
        slot.size = len;
        assert!(dvd.image_reads.is_empty());

        s.ensure_image_preload_reads(&mut console);
        assert!(
            s.game.ft.data.files.archive_id(deferred).is_some(),
            "queued deferred effect archive in Dvd::cache.entries must be loaded even when image_reads is empty"
        );
    }

    #[test]
    fn camera_card_check_loads_sd_vs_cam_before_entering() {
        let Ok(disc_path) = std::env::var("SSBM_DISC") else {
            melee_local_data::skip!("no SSBM_DISC: skipping");
            return;
        };
        let disc = melee_data::disc::Disc::open(&disc_path).expect("disc");
        let mut console = CountingDisc::new(&disc);
        let mut s = Session::new(Setup::default());
        s.boot(&mut console);
        for _ in 0..30 {
            let _ = s.step_tick(&mut console);
        }
        assert!(
            s.game.ft.data.files.archive_id("SdVsCam.usd").is_none(),
            "SdVsCam.usd should be deferred at boot"
        );
        s.game.machine.routing.curr_mode = GameMode::CameraMode.id();
        s.game.machine.phase = crate::game::gm::machine::Phase::StartMode;
        s.game.machine.get_override = None;

        let card = CardLent::take(&mut s.card);
        s.enter_next_scene(&mut console);
        card.give_back(&mut s.card);

        assert!(
            s.game.ft.data.files.archive_id("SdVsCam.usd").is_some(),
            "CameraCardCheck must load SdVsCam.usd before camera_check_on_enter"
        );
        assert_eq!(
            crate::game::gm::machine::scene_kind(s.game.machine.scene_info),
            Some(GameScene::CameraCardCheck)
        );
    }

    #[test]
    fn stage_clear_loads_reg_clr_and_fonts_in_1p_vs_under_lazy_boot() {
        let Ok(disc_path) = std::env::var("SSBM_DISC") else {
            melee_local_data::skip!("no SSBM_DISC: skipping");
            return;
        };
        let disc = melee_data::disc::Disc::open(&disc_path).expect("disc");
        let mut console = CountingDisc::new(&disc);
        let mut s = Session::new(Setup::default());
        s.boot(&mut console);
        for _ in 0..30 {
            let _ = s.step_tick(&mut console);
        }
        for deferred in ["GmRegClr.dat", "SdClr.usd", "SdDec.usd"] {
            assert!(
                s.game.ft.data.files.archive_id(deferred).is_none(),
                "{deferred} should be deferred at boot"
            );
        }
        s.game.game_mode = GameMode::Classic.id();
        s.ensure_scene_files(GameMode::Classic.id(), GameScene::Vs, &mut console);
        for needed in ["GmRegClr.dat", "SdClr.usd", "SdDec.usd"] {
            assert!(
                s.game.ft.data.files.archive_id(needed).is_some(),
                "1P GameScene::Vs must preload {needed} for Stage Clear"
            );
        }
        assert!(
            s.game
                .audio
                .devcom
                .files
                .iter()
                .any(|f| f.0 == crate::lb::audio::HPS[0x0A]),
            "1P GameScene::Vs must preload Stage Clear song 0x0A"
        );
        assert!(
            s.game
                .audio
                .devcom
                .files
                .iter()
                .any(|f| f.0 == crate::lb::audio::HPS[0x0B]),
            "1P GameScene::Vs must preload Stage Clear song 0x0B"
        );
    }

    #[test]
    fn event_kirby_crowd_loads_all_costumes_and_copy_costumes() {
        let Ok(disc_path) = std::env::var("SSBM_DISC") else {
            melee_local_data::skip!("no SSBM_DISC: skipping");
            return;
        };
        let disc = melee_data::disc::Disc::open(&disc_path).expect("disc");
        let mut console = CountingDisc::new(&disc);
        let mut s = Session::new(Setup::default());
        s.boot(&mut console);
        for _ in 0..30 {
            let _ = s.step_tick(&mut console);
        }
        // Find a copying Kirby crowd event from `GmEvent.dat` (e.g. Event 28 "Puffballs
        // Unite!"), enter its Vs scene, and verify Kirby costume 5 (`PlKbWh.dat`) and all 6
        // Kirby costume copy archives (`PlKbWhCpDk.dat`, `PlKbWhCpFc.dat`, etc.) are loaded
        // before `place_single_player`.
        s.ensure_archive("GmEvent.dat", &mut console);
        let a = s.game.ft.data.files.archive("GmEvent.dat");
        s.game.menu.event_levels = s
            .data
            .get(a)
            .public("sqEventInitDataLevelTbl")
            .map(|offset| melee_data::archive::DataRef { archive: a, offset });
        let copy_event = (0..crate::game::gm::event::EVENTS)
            .find(|&n| {
                s.game.game_data.vs.event.event = n;
                Running {
                    game: &mut s.game,
                    data: &s.data,
                }
                .event_joiners()
                .1
            })
            .expect("GmEvent.dat has a copying Kirby crowd event");
        s.game.game_data.vs.event.event = copy_event;
        s.game.game_data.vs.event.chosen_char = CharacterKind::Donkey.id() as i8;
        s.game.machine.routing.curr_mode = GameMode::Event.id();
        s.game.machine.phase = crate::game::gm::machine::Phase::StartMode;
        s.game.machine.get_override = None;
        let card = CardLent::take(&mut s.card);
        s.enter_next_scene(&mut console);
        if crate::game::gm::machine::scene_kind(s.game.machine.scene_info)
            == Some(GameScene::CharacterSelect)
        {
            s.game.event.css.vs.start.players[0].ckind = CharacterKind::Donkey.into();
            s.game.event.css.pending_scene_change = 1;
            s.enter_next_scene(&mut console);
        }
        card.give_back(&mut s.card);
        assert_eq!(
            crate::game::gm::machine::scene_kind(s.game.machine.scene_info),
            Some(GameScene::Vs)
        );
        for name in [
            "PlKbWh.dat",
            "PlKbNrCpDk.dat",
            "PlKbWhCpDk.dat",
            "PlKbWhCpFc.dat",
        ] {
            assert!(
                s.game.ft.data.files.archive_id(name).is_some(),
                "Event {} copying Kirby crowd must load {name}",
                copy_event + 1
            );
        }
    }

    #[test]
    fn classic_kirby_team_loads_all_six_kirby_copy_costumes() {
        let Ok(disc_path) = std::env::var("SSBM_DISC") else {
            melee_local_data::skip!("no SSBM_DISC: skipping");
            return;
        };
        let disc = melee_data::disc::Disc::open(&disc_path).expect("disc");
        let mut console = CountingDisc::new(&disc);
        let mut s = Session::new(Setup::default());
        s.boot(&mut console);
        let mut start = crate::game::structs::StartMeleeData::default();
        start.rules.stkind = Narrow::from_raw(2);
        start.rules.opponent_list = crate::game::handles::RawPtr(1);
        start.players[0].ckind = CharacterKind::Donkey.into();
        start.players[0].slot_type = PlayerKind::Human.into();
        s.game.game_mode = GameMode::Classic.id();
        s.game.one_player.classic.base.stage[0] = 8;
        s.game.gm.opponents.kinds = [CharacterKind::Kirby.id() as i8, 0x21, 0x21];
        s.game.gm.opponents.costume_mode = 0;
        s.read_match_files(&start, &mut console);
        for name in ["PlKbNrCpDk.dat", "PlKbWhCpDk.dat"] {
            assert!(
                s.game.ft.data.files.archive_id(name).is_some(),
                "Classic Kirby Team with P1 DK must load {name}"
            );
        }
    }

    #[test]
    fn adventure_green_greens_loads_p1_kirby_copy_costumes() {
        let Ok(disc_path) = std::env::var("SSBM_DISC") else {
            melee_local_data::skip!("no SSBM_DISC: skipping");
            return;
        };
        let disc = melee_data::disc::Disc::open(&disc_path).expect("disc");
        let mut console = CountingDisc::new(&disc);
        let mut s = Session::new(Setup::default());
        s.boot(&mut console);
        let mut start = crate::game::structs::StartMeleeData::default();
        start.rules.stkind = Narrow::from_raw(0x2A); // Adventure Green Greens
        start.rules.on_match_start = Some(crate::game::handles::CodeRef(
            crate::game::gm::adventure::ON_MATCH_START,
        ));
        start.rules.opponent_list = crate::game::handles::RawPtr(1);
        start.players[0].ckind = CharacterKind::Kirby.into();
        start.players[0].color = 0;
        start.players[0].slot_type = PlayerKind::Human.into();
        s.game.game_mode = GameMode::Adventure.id();
        s.game.one_player.adventure.base.player.ckind = CharacterKind::Kirby.id() as i8;
        s.game.one_player.adventure.base.player.color = 0;
        s.game.gm.opponents.kinds = [CharacterKind::Kirby.id() as i8, 0x21, 0x21];
        s.game.gm.opponents.costume_mode = 1;
        s.game.gm.opponents.costume = 1;
        s.game.gm.opponents.copy_mode = 1;
        s.read_match_files(&start, &mut console);
        for name in ["PlKbNrCpDk.dat", "PlKbYeCpDk.dat"] {
            assert!(
                s.game.ft.data.files.archive_id(name).is_some(),
                "Adventure Green Greens with P1 Kirby color 0 must load {name}"
            );
        }
    }

    #[test]
    fn deferred_ef_file_preserves_disc_tail_via_load_fighter_files_in() {
        let Ok(disc_path) = std::env::var("SSBM_DISC") else {
            melee_local_data::skip!("no SSBM_DISC: skipping");
            return;
        };
        let disc = melee_data::disc::Disc::open(&disc_path).expect("disc");
        let mut console = CountingDisc::new(&disc);
        let mut s = Session::new(Setup::default());
        s.boot(&mut console);
        // Find a fighter whose deferred `Ef*.dat` has a non-empty 32-byte-aligned disc tail,
        // and verify `read_match_files` -> `load_fighter_files_in` preserves those tail bytes.
        let (ckind, ef_name, expected_tail) = (0..0x1Ai32)
            .find_map(|ck| {
                let kind = crate::game::pl::player::ckind_ftkind(ck, 0);
                if kind < 0 {
                    return None;
                }
                let ef = usize::from(
                    crate::game::ft::data::kind_tables(FighterKind::from_raw(kind)).effect_file,
                );
                let (name, _) = crate::game::ef::FILES.get(ef).copied().flatten()?;
                if s.game.ft.data.files.archive_id(name).is_some() {
                    return None;
                }
                let tail = console.file_after(name);
                (!tail.is_empty()).then_some((ck, name, tail))
            })
            .expect("at least one deferred fighter Ef*.dat has a non-empty 32-byte tail");
        let mut start = crate::game::structs::StartMeleeData::default();
        start.rules.stkind = Narrow::from_raw(2);
        start.players[0].ckind = Narrow::from_raw(ckind as i8);
        start.players[0].slot_type = PlayerKind::Human.into();
        s.read_match_files(&start, &mut console);
        let id = s
            .game
            .ft
            .data
            .files
            .archive_id(ef_name)
            .expect("deferred Ef*.dat loaded");
        let (_, len) = s.game.ft.data.files.entry(ef_name);
        let arch = s.data.get(id);
        let actual_tail: Vec<u8> = (0..expected_tail.len() as u32)
            .map(|i| {
                arch.file_byte(len + i)
                    .unwrap_or_else(|| panic!("{ef_name} missing tail byte at +{i}"))
            })
            .collect();
        assert_eq!(actual_tail, expected_tail);
    }

    #[test]
    fn event_44_mewtwo_color_clash_loads_bumped_costume_archive() {
        let Ok(disc_path) = std::env::var("SSBM_DISC") else {
            melee_local_data::skip!("no SSBM_DISC: skipping");
            return;
        };
        let disc = melee_data::disc::Disc::open(&disc_path).expect("disc");
        let mut console = CountingDisc::new(&disc);
        let mut s = Session::new(Setup::default());
        s.boot(&mut console);
        for _ in 0..30 {
            let _ = s.step_tick(&mut console);
        }
        // Event 44 ("Mewtwo Strikes!", index 43): P1 picks Mewtwo color 0 on CSS, so
        // `event_enter_vs` bumps the joining Mewtwo (`ev.colors[2]`) to color 1 (`PlMtRe.dat`).
        s.game.game_data.vs.event.event = 43;
        s.game.game_data.vs.event.chosen_char = CharacterKind::Mewtwo.id() as i8;
        s.game.game_data.vs.event.chosen_color = 0;
        s.game.machine.routing.curr_mode = GameMode::Event.id();
        s.game.machine.phase = crate::game::gm::machine::Phase::StartMode;
        s.game.machine.get_override = None;
        let card = CardLent::take(&mut s.card);
        s.enter_next_scene(&mut console);
        assert_eq!(
            crate::game::gm::machine::scene_kind(s.game.machine.scene_info),
            Some(GameScene::CharacterSelect)
        );
        s.game.event.css.vs.start.players[0].ckind = CharacterKind::Mewtwo.into();
        s.game.event.css.vs.start.players[0].color = 0;
        s.game.event.css.pending_scene_change = 1;
        s.enter_next_scene(&mut console);
        card.give_back(&mut s.card);
        assert_eq!(
            crate::game::gm::machine::scene_kind(s.game.machine.scene_info),
            Some(GameScene::Vs)
        );
        assert!(
            s.game.ft.data.files.archive_id("PlMtRe.dat").is_some(),
            "Event 44 with P1 Mewtwo color 0 must load bumped joiner costume PlMtRe.dat"
        );
    }

    #[test]
    fn vi_load_scene_files_preserves_disc_tail_for_deferred_ef() {
        let Ok(disc_path) = std::env::var("SSBM_DISC") else {
            melee_local_data::skip!("no SSBM_DISC: skipping");
            return;
        };
        let disc = melee_data::disc::Disc::open(&disc_path).expect("disc");
        let mut console = CountingDisc::new(&disc);
        let mut s = Session::new(Setup::default());
        s.boot(&mut console);
        let (ckind, ef_name, expected_tail) = (0..0x1Ai32)
            .find_map(|ck| {
                let kind = crate::game::pl::player::ckind_ftkind(ck, 0);
                if kind < 0 {
                    return None;
                }
                let ef = usize::from(
                    crate::game::ft::data::kind_tables(FighterKind::from_raw(kind)).effect_file,
                );
                let (name, _) = crate::game::ef::FILES.get(ef).copied().flatten()?;
                if s.game.ft.data.files.archive_id(name).is_some() {
                    return None;
                }
                let tail = console.file_after(name);
                (!tail.is_empty()).then_some((ck, name, tail))
            })
            .expect("at least one deferred fighter Ef*.dat has a non-empty 32-byte tail");
        let mut players = crate::game::structs::StartMeleeData::default();
        players.players[0].ckind = Narrow::from_raw(ckind as i8);
        players.players[0].slot_type = PlayerKind::Human.into();
        let files = crate::game::vi::SceneFiles {
            names: Vec::new(),
            players,
            anims: Vec::new(),
            songs: Vec::new(),
            copies: Vec::new(),
            raws: Vec::new(),
            movies: Vec::new(),
            banks: 0,
        };
        let c = std::cell::RefCell::new(&mut console);
        crate::game::vi::load_scene_files(
            &mut s.game,
            &mut s.data,
            &files,
            &mut |n| c.borrow_mut().file(n),
            &mut |n| c.borrow_mut().file_after(n),
        );
        let id = s
            .game
            .ft
            .data
            .files
            .archive_id(ef_name)
            .expect("deferred Ef*.dat loaded via vi::load_scene_files");
        let (_, len) = s.game.ft.data.files.entry(ef_name);
        let arch = s.data.get(id);
        let actual_tail: Vec<u8> = (0..expected_tail.len() as u32)
            .map(|i| {
                arch.file_byte(len + i)
                    .unwrap_or_else(|| panic!("{ef_name} missing tail byte at +{i}"))
            })
            .collect();
        assert_eq!(actual_tail, expected_tail);
    }

    #[test]
    fn load_results_files_preserves_sd_rst_disc_tail() {
        let Ok(disc_path) = std::env::var("SSBM_DISC") else {
            melee_local_data::skip!("no SSBM_DISC: skipping");
            return;
        };
        let disc = melee_data::disc::Disc::open(&disc_path).expect("disc");
        let mut console = CountingDisc::new(&disc);
        let mut s = Session::new(Setup::default());
        s.boot(&mut console);
        assert!(s.game.ft.data.files.archive_id("SdRst.usd").is_none());
        let expected_tail = console.file_after("SdRst.usd");
        assert!(!expected_tail.is_empty(), "SdRst.usd has a 21-byte tail");
        let mut start = crate::game::structs::StartMeleeData::default();
        start.rules.stkind = Narrow::from_raw(2);
        start.players[0].ckind = CharacterKind::Fox.into();
        start.players[0].slot_type = PlayerKind::Human.into();
        s.read_match_files(&start, &mut console);
        let id = s
            .game
            .ft
            .data
            .files
            .archive_id("SdRst.usd")
            .expect("SdRst.usd loaded by read_match_files -> load_results_files");
        let (_, len) = s.game.ft.data.files.entry("SdRst.usd");
        let arch = s.data.get(id);
        let actual_tail: Vec<u8> = (0..expected_tail.len() as u32)
            .map(|i| {
                arch.file_byte(len + i)
                    .unwrap_or_else(|| panic!("SdRst.usd missing tail byte at +{i}"))
            })
            .collect();
        assert_eq!(actual_tail, expected_tail);
    }

    /// Mock console that separates non-blocking `prefetch` hints from synchronous `file` reads,
    /// optionally serving pre-parsed archives via `prefetched_archive`.
    struct AsyncMockDisc<'a> {
        disc: &'a melee_data::disc::Disc,
        ready: std::collections::HashSet<String>,
        prefetched: Vec<String>,
        file_calls: Vec<String>,
        prefetched_archive_hits: Vec<String>,
    }

    impl<'a> AsyncMockDisc<'a> {
        fn new(disc: &'a melee_data::disc::Disc) -> Self {
            Self {
                disc,
                ready: std::collections::HashSet::new(),
                prefetched: Vec::new(),
                file_calls: Vec::new(),
                prefetched_archive_hits: Vec::new(),
            }
        }
    }

    impl Console for AsyncMockDisc<'_> {
        fn read_pads(&mut self) -> PadData {
            [crate::input::pad::PadStatus::error(crate::input::pad::ERR_NO_CONTROLLER); 4]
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
            self.file_calls.push(path.to_owned());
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

        fn prefetch(&mut self, path: &str) {
            let path = path.trim_start_matches('/').to_owned();
            if !self.prefetched.contains(&path) {
                self.prefetched.push(path);
            }
        }

        fn prefetched_archive(&mut self, path: &str) -> Option<(i32, u32, Archive)> {
            let path = path.trim_start_matches('/');
            if !self.ready.remove(path) {
                return None;
            }
            self.prefetched_archive_hits.push(path.to_owned());
            let entrynum = self
                .disc
                .entrynum(path)
                .unwrap_or_else(|e| panic!("{path}: {e}"));
            let bytes = self
                .disc
                .read_file(path)
                .unwrap_or_else(|e| panic!("{path}: {e}"));
            let tail = self
                .disc
                .read_after(path)
                .unwrap_or_else(|e| panic!("{path}: {e}"));
            let len = bytes.len() as u32;
            let archive =
                Archive::parse_in(&bytes, &tail).unwrap_or_else(|e| panic!("{path}: {e:?}"));
            Some((entrynum, len, archive))
        }
    }

    #[test]
    fn trophy_lottery_defers_models_paces_ingestion_and_honors_barrier() {
        use crate::state_eq::StateEq;
        let Ok(disc_path) = std::env::var("SSBM_DISC") else {
            melee_local_data::skip!("no SSBM_DISC: skipping");
            return;
        };
        let disc = melee_data::disc::Disc::open(&disc_path).expect("disc");
        let mut console_a = AsyncMockDisc::new(&disc);
        let mut s_a = Session::new(Setup::default());
        s_a.boot(&mut console_a);
        let mut s_b = s_a.clone();
        let mut console_b = AsyncMockDisc::new(&disc);
        console_a.file_calls.clear();
        console_a.prefetched.clear();

        let models = all_trophy_model_names(&s_a.game, &s_a.data);
        assert!(models.len() > 200, "expected ~293 trophy models");

        // Scene entry loads only the lightweight scene files and queues trophy models via prefetch.
        s_a.ensure_scene_files(
            GameMode::TrophyLottery.id(),
            GameScene::TrophyLottery,
            &mut console_a,
        );
        s_b.ensure_scene_files(
            GameMode::TrophyLottery.id(),
            GameScene::TrophyLottery,
            &mut console_b,
        );
        for name in &models {
            assert!(
                s_a.game.ft.data.files.archive_id(name).is_none(),
                "{name} must not block scene entry"
            );
        }
        assert_eq!(console_a.prefetched.len(), models.len());

        // Set scene_info to TrophyLottery. Pre-barrier ticks only hint prefetch and never mutate
        // `Session::data` or `files.archives`, even when background prefetch finishes out of order.
        let lot_state = crate::game::gm::registry::states(GameMode::TrophyLottery.id())
            .iter()
            .position(|st| st.scene == GameScene::TrophyLottery)
            .expect("lottery state") as u8;
        s_a.game.machine.scene_info = Some((GameMode::TrophyLottery.id(), lot_state));
        s_b.game.machine.scene_info = Some((GameMode::TrophyLottery.id(), lot_state));
        console_a.file_calls.clear();
        console_b.file_calls.clear();
        // Mark a reverse-order subset ready ONLY on console_a; state must stay bit-identical to s_b.
        for name in models.iter().rev().take(10) {
            console_a.ready.insert(name.clone());
        }
        s_a.load_post_tick_files(&mut console_a);
        s_b.load_post_tick_files(&mut console_b);
        assert!(
            console_a.file_calls.is_empty() && console_a.prefetched_archive_hits.is_empty(),
            "pre-barrier ticks must not ingest archives into simulation state"
        );
        assert_eq!(s_a.game.state_diff(&s_b.game), None);

        // Safety barrier one tick before `lot_reveal` (`drawing != 0 && state == 6 && state_frames <= 1`)
        // ingests all trophy models in deterministic table order, using pre-parsed archives when ready.
        for s in [&mut s_a, &mut s_b] {
            s.game.toys.lottery.drawing = 1;
            s.game.toys.lottery.state = 6;
            s.game.toys.lottery.state_frames = 1;
        }
        s_a.load_post_tick_files(&mut console_a);
        s_b.load_post_tick_files(&mut console_b);
        assert_eq!(console_a.prefetched_archive_hits.len(), 10);
        assert!(console_b.prefetched_archive_hits.is_empty());
        for name in &models {
            assert!(
                s_a.game.ft.data.files.archive_id(name).is_some(),
                "barrier must ensure {name}"
            );
        }
        // Regardless of which archives finished prefetching off-thread, both sessions arrive at the
        // exact same `ArchiveId`s and `StateEq` state.
        assert_eq!(
            s_a.game.state_diff(&s_b.game),
            None,
            "prefetch readiness timing must never alter simulation state or ArchiveIds"
        );

        // Steady state after all models are loaded makes zero console calls.
        console_a.file_calls.clear();
        s_a.load_post_tick_files(&mut console_a);
        assert!(console_a.file_calls.is_empty());
    }

    #[test]
    fn language_and_sound_test_defer_bulk_reads_and_honor_barriers() {
        let Ok(disc_path) = std::env::var("SSBM_DISC") else {
            melee_local_data::skip!("no SSBM_DISC: skipping");
            return;
        };
        let disc = melee_data::disc::Disc::open(&disc_path).expect("disc");
        let mut console = AsyncMockDisc::new(&disc);
        let mut s = Session::new(Setup::default());
        s.boot(&mut console);

        let menu_state = crate::game::gm::registry::states(GameMode::Menu.id())
            .iter()
            .position(|st| st.scene == GameScene::Menu)
            .expect("menu state") as u8;
        s.game.machine.scene_info = Some((GameMode::Menu.id(), menu_state));

        // Language Options: pre-barrier ticks defer all 8 opposite-language files into prefetch
        // without mutating simulation state even if some are ready.
        s.game.menu.flow.cur_menu = crate::game::mn::options::LANGUAGE;
        let lang_gobj = s.game.world.create(0, 1, 0);
        s.game.world.init_user_data(
            lang_gobj,
            0,
            crate::game::state::UserData::OptionMenu(0x1000),
        );
        s.game.options.language.gobj = Some(lang_gobj);
        s.game.options.menus.insert(
            0x1000,
            crate::game::mn::options::OptionMenu {
                cursor: 1,
                setting: Some(1),
                state: Some(0),
                ..Default::default()
            },
        );
        console.file_calls.clear();
        console.prefetched.clear();
        s.load_post_tick_files(&mut console);
        assert!(
            console.file_calls.is_empty(),
            "entering Language Options must make zero blocking reads"
        );
        assert_eq!(console.prefetched.len(), 8);

        for p in console.prefetched.iter().take(3) {
            console.ready.insert(p.clone());
        }
        s.load_post_tick_files(&mut console);
        assert!(
            console.file_calls.is_empty(),
            "pre-barrier Language Options tick must not ingest based on host readiness"
        );

        // Moving cursor to the other language triggers the barrier so all 8 are loaded deterministically.
        s.game.options.menus.get_mut(&0x1000).unwrap().cursor = 0;
        s.load_post_tick_files(&mut console);
        assert!(s.game.audio.lang_banks[0].is_some());
        assert!(s.game.ft.data.files.archive_id("IfAll.dat").is_some());
        assert!(s.game.ft.data.files.archive_id("TyDatai.dat").is_some());

        // Sound Test: defers unloaded `.ssm` banks into prefetch and ingests deterministically on view==2.
        s.game.menu.flow.cur_menu = crate::game::mn::sound_test::SOUND_TEST;
        let st_gobj = s.game.world.create(0, 1, 0);
        s.game
            .world
            .init_user_data(st_gobj, 0, crate::game::state::UserData::SoundTest(0x2000));
        s.game.sound_test.gobj = Some(st_gobj);
        s.game.sound_test.data.insert(
            0x2000,
            crate::game::mn::sound_test::SoundTestData {
                view: 0,
                ..Default::default()
            },
        );
        console.file_calls.clear();
        console.prefetched.clear();
        console.ready.clear();
        s.load_post_tick_files(&mut console);
        assert!(
            console.file_calls.is_empty(),
            "entering Sound Test must make zero blocking reads"
        );
        assert!(console.prefetched.len() > 20);

        for p in console.prefetched.iter().take(5) {
            console.ready.insert(p.clone());
        }
        s.load_post_tick_files(&mut console);
        assert!(
            console.file_calls.is_empty(),
            "pre-barrier Sound Test tick must not ingest based on host readiness"
        );

        s.game.sound_test.data.get_mut(&0x2000).unwrap().view = 2;
        s.load_post_tick_files(&mut console);
        let us = s.game.audio.lb.ssm_stem_pos == 10;
        for slot in 0..crate::lb::audio::SSM_NAMES.len() {
            assert!(
                s.has_ssm_slot(slot, us),
                "Sound Test view==2 barrier must load slot {slot}"
            );
        }
    }

    #[test]
    fn trophy_gallery_defers_non_initial_models_and_honors_neighbor_barrier() {
        let Ok(disc_path) = std::env::var("SSBM_DISC") else {
            melee_local_data::skip!("no SSBM_DISC: skipping");
            return;
        };
        let disc = melee_data::disc::Disc::open(&disc_path).expect("disc");
        let mut console = AsyncMockDisc::new(&disc);
        let mut s = Session::new(Setup::default());
        s.boot(&mut console);

        // Give the save 15 owned trophies (indices 0..15).
        for i in 0..15 {
            s.game.game_data.card.save_data.trophy_flags[i] = 1;
        }
        s.game.game_data.card.save_data.trophy_count = 15;
        s.game.toys.table.selected = 0;
        s.game.toys.table.selected_trophy = 0;
        console.file_calls.clear();
        console.prefetched.clear();

        let owned = owned_trophy_model_names(&s.game, &s.data);
        assert_eq!(owned.len(), 15);

        s.ensure_scene_files(
            GameMode::TrophyGallery.id(),
            GameScene::TrophyGallery,
            &mut console,
        );
        let loaded_on_entry = owned
            .iter()
            .filter(|n| s.game.ft.data.files.archive_id(n).is_some())
            .count();
        assert_eq!(
            loaded_on_entry, 1,
            "Trophy Gallery entry must synchronously load only the initial trophy model"
        );
        assert_eq!(console.prefetched.len(), 14);

        // Simulate being inside TrophyGallery with cooldown == 1 and an order of trophies 0..15.
        let gal_state = crate::game::gm::registry::states(GameMode::TrophyGallery.id())
            .iter()
            .position(|st| st.scene == GameScene::TrophyGallery)
            .expect("gallery state") as u8;
        s.game.machine.scene_info = Some((GameMode::TrophyGallery.id(), gal_state));
        s.game.toys.gallery.order = (0..15i16).collect();
        s.game.toys.gallery.selected = 0;
        s.game.toys.gallery.cooldown = 1;
        s.load_post_tick_files(&mut console);
        for trophy in [13, 14, 0, 1, 2] {
            let name = trophy_model_name(&s.game, &s.data, trophy).expect("model");
            assert!(
                s.game.ft.data.files.archive_id(&name).is_some(),
                "neighbor barrier must load ±2 trophy {trophy} ({name})"
            );
        }
        let still_deferred = owned
            .iter()
            .filter(|n| s.game.ft.data.files.archive_id(n).is_none())
            .count();
        assert!(still_deferred >= 9, "non-neighbor trophies remain deferred");

        // Opening the Trophy List and scrolling to a non-adjacent trophy must ensure its model
        // (and immediate list neighbors) before A can immediately reopen the 3D view on it.
        let list_gobj = s.game.world.create(0, 0, 0);
        s.game.toys.list.state.gobj = Some(list_gobj);
        s.game.toys.list.state.selected = 7;
        s.game.toys.gallery.cooldown = 10;
        s.load_post_tick_files(&mut console);
        for trophy in [6, 7, 8] {
            let name = trophy_model_name(&s.game, &s.data, trophy).expect("model");
            assert!(
                s.game.ft.data.files.archive_id(&name).is_some(),
                "open Trophy List must load list-selected trophy {trophy} ({name})"
            );
        }
    }

    #[test]
    fn launch_buttons_bounds_stuck_not_ready_poll() {
        struct StuckConsole {
            reads: usize,
        }
        impl Console for StuckConsole {
            fn read_pads(&mut self) -> PadData {
                self.reads += 1;
                let mut p = [crate::input::pad::PadStatus::default(); 4];
                p[0].err = ERR_NOT_READY;
                p
            }
            fn unread(&mut self, _: usize) {}
            fn entrynum(&mut self, _: &str) -> Option<i32> {
                None
            }
            fn file(&mut self, p: &str) -> DiscFile {
                panic!("unexpected file read: {p}");
            }
            fn file_after(&mut self, p: &str) -> Vec<u8> {
                panic!("unexpected file_after: {p}");
            }
        }
        let mut c = StuckConsole { reads: 0 };
        assert_eq!(launch_buttons(&mut c), 0);
        assert_eq!(c.reads, 600);
    }

    #[test]
    fn read_song_skips_disc_read_when_entrynum_already_loaded() {
        struct SongConsole {
            file_reads: usize,
        }
        impl Console for SongConsole {
            fn read_pads(&mut self) -> PadData {
                Default::default()
            }
            fn unread(&mut self, _: usize) {}
            fn entrynum(&mut self, path: &str) -> Option<i32> {
                (path == "audio/menumain.hps").then_some(42)
            }
            fn file(&mut self, p: &str) -> DiscFile {
                self.file_reads += 1;
                panic!("unexpected disc read for already-loaded song: {p}");
            }
            fn file_after(&mut self, p: &str) -> Vec<u8> {
                panic!("unexpected file_after: {p}");
            }
        }
        let mut game = Game::default();
        let mut data = Archives::default();
        let id = data.add(Archive::raw_owned(vec![1, 2, 3, 4]));
        game.audio.devcom.files.push((42, id));
        game.audio.lb.stem = stem("/audio/menumain.hps");
        let mut c = SongConsole { file_reads: 0 };
        assert_eq!(read_song(&mut game, &mut data, &mut c), Some(42));
        assert_eq!(c.file_reads, 0);
    }

    #[test]
    fn session_recycle_reclaims_sis_text_boxes() {
        let mut s = Session::new(Setup::default());
        let text = Box::new(crate::hsd::sis::TextDraw::empty());
        let frame = Frame {
            events: Vec::with_capacity(4),
            pads: Default::default(),
            ended: false,
            draws: vec![crate::hsd::display::Draw::SisText(text)],
        };
        s.recycle(frame);
        assert_eq!(s.game.objs.display.spare_texts.len(), 1);
        assert!(s.game.objs.display.draws.capacity() >= 1);
    }

    #[test]
    fn session_render_enforces_and_restores_fp_mode() {
        std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(|| {
                let prev = gekko_fp::fp_mode();
                gekko_fp::set_fp_mode(gekko_fp::FpMode::Slippi);
                let mut s = Session::new(Setup {
                    ruleset: Ruleset::Vanilla,
                    ..Setup::default()
                });
                assert_eq!(s.setup.ruleset.fp_mode(), gekko_fp::FpMode::Hardware);
                // `Session::new` must not clobber the caller's thread FP mode.
                assert_eq!(gekko_fp::fp_mode(), gekko_fp::FpMode::Slippi);
                // `Session::render` enforces the session's FP mode while running and restores on exit.
                let _ = s.render();
                assert_eq!(gekko_fp::fp_mode(), gekko_fp::FpMode::Slippi);
                // `Session::resume` must likewise leave caller mode intact.
                let Session {
                    game, data, setup, ..
                } = s;
                let mut s = Session::resume(game, data, setup);
                assert_eq!(gekko_fp::fp_mode(), gekko_fp::FpMode::Slippi);
                let _ = s.render();
                assert_eq!(gekko_fp::fp_mode(), gekko_fp::FpMode::Slippi);
                gekko_fp::set_fp_mode(prev);
            })
            .expect("spawn fp_mode test thread")
            .join()
            .expect("fp_mode test thread");
    }
}
