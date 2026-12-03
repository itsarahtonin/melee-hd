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
#[derive(Clone, Debug)]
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
#[derive(Clone, Debug)]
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
}

/// The menus' session set aside across a live match's scene ([`Session::aside`]): its game
/// as the VS scene's entry began, and the console's preload cache as the entry left it, with
/// the timeline then (its copy alarms' times): the cache stays out of the live match's audio
/// (`Audio::take_up`), and the menus' session takes it back at the handback, the reads the
/// entry waited for in.
#[derive(Clone, Debug)]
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
        if !setup.ruleset.allows_card_and_develop() {
            assert!(
                setup.card.is_none() && setup.card_b.is_none(),
                "the Slippi ruleset runs with no memory card"
            );
            assert!(
                setup.develop.is_none(),
                "the developer setting is Vanilla's only"
            );
        }
        // The ruleset's codes, from power-on: its gameplay rules in every match, its general
        // codes in the unlock getters, Skip Memcard Prompt (`gm::memcard`).
        let mut game = Game {
            ruleset: setup.ruleset,
            rules: setup.ruleset.rules(),
            ..Game::default()
        };
        if setup.ruleset.runs_general_codes() {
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
        crate::lb::snap_write::forget_frame();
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
        }
    }

    /// Takes up a session from a state: one imported from a trace tick's end, say. Its
    /// timeline takes the setup's clock at power-on.
    pub fn resume(mut game: Game, data: Archives, setup: Setup) -> Session {
        gekko_fp::set_fp_mode(setup.ruleset.fp_mode());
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
        }
    }

    /// Reads the files the boot and the ported scenes load, before the session runs.
    fn load_files(&mut self, console: &mut dyn Console) -> crate::lb::audio::SoundBank {
        let file = console.file(SOUND_BANK);
        let bank = crate::lb::audio::SoundBank {
            len: file.bytes.len() as u32,
            entrynum: file.entrynum,
            archive: self.data.add(Archive::raw(&file.bytes)),
        };
        // Japanese's, which the language options load.
        let file = console.file(SOUND_BANK_JP);
        let bank_jp = crate::lb::audio::SoundBank {
            len: file.bytes.len() as u32,
            entrynum: file.entrynum,
            archive: self.data.add(Archive::raw(&file.bytes)),
        };
        // The executable's data the dummy stage points into (the results screen's).
        self.game.gr.set_defaults(
            self.data
                .add(Archive::parse(&super::gr::exe_data::FILE).expect("the executable's data")),
        );
        let audio = &mut self.game.audio;
        audio.lang_banks = [Some(bank_jp), Some(bank)];
        for dir in ["audio/us/", "audio/"] {
            for name in crate::lb::audio::SSM_NAMES {
                let file = console.file(&format!("{dir}{name}"));
                if !audio.devcom.files.iter().any(|f| f.0 == file.entrynum) {
                    let id = self.data.add(Archive::raw(&file.bytes));
                    audio.devcom.files.push((file.entrynum, id));
                }
            }
        }
        let mut sizes = Vec::new();
        for &name in FILES {
            let file = console.file(name);
            let len = file.bytes.len() as u32;
            let a = Archive::parse_in(&file.bytes, &console.file_after(name))
                .unwrap_or_else(|e| panic!("{name}: {e:?}"));
            let id = self.data.add(a);
            let files = &mut self.game.ft.data.files;
            files.entries.push((name.to_owned(), file.entrynum, len));
            files.archives.push((name.to_owned(), id));
            sizes.push((file.entrynum, len));
        }
        // The trophies' models, each a file `TyDataf.dat`'s tables name (`ToyModelFile`).
        let dataf = self.game.ft.data.files.archive("TyDataf.dat");
        let a = self.data.get(dataf);
        let mut models = Vec::new();
        for (table, n) in [
            ("tyModelFileTbl", super::ty::TROPHY_COUNT),
            ("tyModelFileUsTbl", 5),
        ] {
            let at = a.public(table).expect("TyDataf.dat's tables") as usize;
            for i in 0..n {
                let name = &a.data()[at + 0x54 * i + 4..at + 0x54 * i + 0x24];
                let len = name.iter().position(|&b| b == 0).unwrap_or(name.len());
                let name = String::from_utf8_lossy(&name[..len]).into_owned();
                if !models.contains(&name) {
                    models.push(name);
                }
            }
        }
        for name in models {
            let file = console.file(&name);
            let len = file.bytes.len() as u32;
            let a = Archive::parse_in(&file.bytes, &console.file_after(&name))
                .unwrap_or_else(|e| panic!("{name}: {e:?}"));
            let id = self.data.add(a);
            let files = &mut self.game.ft.data.files;
            files.entries.push((name.clone(), file.entrynum, len));
            files.archives.push((name, id));
            sizes.push((file.entrynum, len));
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
            sizes,
            names,
            ..Default::default()
        });
        // The songs the ported scenes play, which the music stream reads.
        for &bgm in SONGS {
            let name = crate::lb::audio::HPS_NAMES[bgm];
            let file = console.file(&format!("audio/{name}"));
            if !self
                .game
                .audio
                .devcom
                .files
                .iter()
                .any(|f| f.0 == file.entrynum)
            {
                let id = self.data.add(Archive::raw(&file.bytes));
                self.game.audio.devcom.files.push((file.entrynum, id));
            }
        }
        // The effect files a match registers as it and its fighters ask for them
        // (`efAsync_LoadSync`): disc data, each read before it's needed.
        for (i, f) in super::ef::FILES.iter().enumerate() {
            if let Some((name, _)) = f {
                let loaded = self
                    .game
                    .ft
                    .data
                    .files
                    .archives
                    .iter()
                    .find(|a| a.0 == *name);
                let id = match loaded {
                    Some(&(_, id)) => id,
                    None => {
                        let file = console.file(name);
                        let a = Archive::parse_in(&file.bytes, &console.file_after(name))
                            .unwrap_or_else(|e| panic!("{name}: {e:?}"));
                        let id = self.data.add(a);
                        let files = &mut self.game.ft.data.files;
                        files.entries.push((
                            (*name).to_owned(),
                            file.entrynum,
                            file.bytes.len() as u32,
                        ));
                        // Named, so the comparer finds it where the original loads it.
                        files.archives.push(((*name).to_owned(), id));
                        id
                    }
                };
                self.game.ef.files[i] = Some(id);
            }
        }
        // The movies, whose frames the movie player reads through the device command queue.
        for &name in MOVIES {
            let file = console.file(name);
            let id = self.data.add(Archive::raw(&file.bytes));
            self.game.audio.devcom.files.push((file.entrynum, id));
            let len = file.bytes.len() as u32;
            let files = &mut self.game.ft.data.files;
            files.entries.push((name.to_owned(), file.entrynum, len));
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
        // The ruleset's floating point for the whole session (the thread's mode).
        gekko_fp::set_fp_mode(self.setup.ruleset.fp_mode());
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
        let card = CardLent::take(&mut self.card);
        let lent = self.game.lend_model();
        let mut r = Running {
            game: &mut self.game,
            data: &self.data,
        };
        let progressive = self.setup.sram_flags & SRAM_PROGRESSIVE != 0;
        let develop = self.setup.develop;
        r.boot_main(
            &bank,
            [card_in, card_b_in],
            (self.setup.dtv, progressive),
            develop,
            console,
        );
        lent.give_back(&mut self.game.objs.heap);
        card.give_back(&mut self.card);
    }

    /// One engine tick of the running scene, its polls taking the controllers' next reads from
    /// `console`, up to the frame's display pass (where ssbm-rs's state traces sample the
    /// original): the tick's frame without draws, and whether the pass is due
    /// ([`Session::render`]). When the last tick ended its scene, the modes' loops first run
    /// to the next scene.
    pub fn step_tick(&mut self, console: &mut dyn Console) -> (Frame, bool) {
        if self.aside.is_some() {
            if self.game.scene.ending == 0 {
                return self.live_tick(console);
            }
            self.hand_back();
        }
        let card = CardLent::take(&mut self.card);
        if self.game.scene.ending != 0 {
            self.enter_next_scene(console);
        }
        if self.aside.is_some() {
            // The scene entered is a live match's: its first tick is the match's.
            card.give_back(&mut self.card);
            return self.live_tick(console);
        }
        let lent = self.game.lend_model();
        let mut r = Running {
            game: &mut self.game,
            data: &self.data,
        };
        let (t, render) = with_feed(console, |read| {
            scene::step_session_tick(&mut r, read, false)
        });
        // The pad alarm's card probes in the tick, which nothing in it looked at since, as
        // the alarm's handler left them (`lb_8001C600`, `lbSnap_8001D2BC`).
        r.card_alarm_probes();
        lent.give_back(&mut self.game.objs.heap);
        card.give_back(&mut self.card);
        // A song a scene started mid-scene (the sound test's): its reads come after the tick.
        self.read_song(console);
        // The files of opponents a single-player match's setup named in the tick.
        super::vs_match::load_joiner_files(
            &mut self.game,
            &mut self.data,
            &mut self.joiner_files,
            &mut |n| console.file(n),
        );
        let out = Frame {
            events: std::mem::take(&mut self.game.events),
            pads: t.pads,
            ended: t.ended,
            draws: Vec::new(),
        };
        (out, render)
    }

    /// The modes' loops to the next scene (the card lent): its files read first when its
    /// entry loads a match's, then the pad alarm's reads meanwhile and the scene loop's start.
    fn enter_next_scene(&mut self, console: &mut dyn Console) {
        let lent = self.game.lend_model();
        with_feed(console, |_| {
            Running {
                game: &mut self.game,
                data: &self.data,
            }
            .next_scene()
        });
        lent.give_back(&mut self.game.objs.heap);
        if self.game.machine.files_wanted
            && super::live::rebuild_refusal(&Running {
                game: &mut self.game,
                data: &self.data,
            })
            .is_none()
        {
            self.hand_off(console);
            return;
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
            let lent = self.game.lend_model();
            with_feed(console, |_| {
                Running {
                    game: &mut self.game,
                    data: &self.data,
                }
                .next_scene()
            });
            lent.give_back(&mut self.game.objs.heap);
        }
        // The song the scene's entry started (a match's stage's, the results' fanfare).
        self.read_song(console);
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
            super::vs_match::load_fighter_files(&mut self.game, &mut self.data, &start, &mut |n| {
                console.file(n)
            });
            super::vs_match::load_results_files(&mut self.game, &mut self.data, &start, &mut |n| {
                console.file(n)
            });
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
        super::vs_match::load_fighter_files(&mut self.game, &mut self.data, start, &mut |n| {
            console.file(n)
        });
        super::vs_match::load_results_files(&mut self.game, &mut self.data, start, &mut |n| {
            console.file(n)
        });
        let grkind = crate::lb::audio::ground_kind(i32::from(start.rules.stkind.raw())) as i32;
        let mut names: Vec<&str> = Vec::new();
        let us = self.game.game_data.saved_language() == super::gm::main_lib::LANG_US;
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
            files
                .entries
                .push((name.to_owned(), file.entrynum, file.bytes.len() as u32));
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
            super::vs_match::load_fighter_files(
                &mut self.game,
                &mut self.data,
                &joining,
                &mut |n| console.file(n),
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
            super::vs_match::load_kind_files(
                &mut self.game,
                &mut self.data,
                &mut self.joiner_files,
                &kinds,
                &mut |n| console.file(n),
            );
        }
        // Classic's boss stage's start hook loads Crazy Hand's costume for his arrival
        // (`fn_8017C71C`'s `ftLib_LoadFighterCostume`).
        if start.rules.on_match_start
            == Some(super::handles::CodeRef(
                super::gm::one_player_match::BOSS_START,
            ))
        {
            super::vs_match::load_kind_files(
                &mut self.game,
                &mut self.data,
                &mut self.joiner_files,
                &[FighterKind::CrazyHand.id()],
                &mut |n| console.file(n),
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
            super::vs_match::load_kind_files(
                &mut self.game,
                &mut self.data,
                &mut self.joiner_files,
                &kinds,
                &mut |n| console.file(n),
            );
            // Kirby's hats on Green Greens, and Kirby's data setup's copies.
            if kinds.contains(&FighterKind::Kirby.id()) {
                let a = self.game.one_player.adventure.base.player;
                let costume = usize::from(a.ckind == CharacterKind::Kirby && a.color == 0);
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
                    costume,
                    &playing,
                    &mut |n| console.file(n),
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
            super::vs_match::load_fighter_files(
                &mut self.game,
                &mut self.data,
                &joining,
                &mut |n| console.file(n),
            );
        }
        // An event's players who join after the match's start (a crowd's, Event 36's later
        // opponents, Event 44's third player): their fighters' files, each costume of a
        // crowd's (it may shuffle them), and with a Kirby among them his copies' (every
        // character's for a crowd that copies).
        if self.game.game_mode == GameMode::Event {
            let r = Running {
                game: &mut self.game,
                data: &self.data,
            };
            if r.entering_scene() == Some(GameScene::Vs) {
                let (joiners, all_copies) = r.event_joiners();
                let mut sets: Vec<Vec<(i8, u8)>> = Vec::new();
                for &(ck, color) in &joiners {
                    match color {
                        Some(c) => sets.push(vec![(ck, c)]),
                        None => sets.push((0..5).map(|c| (ck, c)).collect()),
                    }
                }
                if all_copies {
                    for chunk in (0..0x19i8).collect::<Vec<_>>().chunks(4) {
                        let mut set: Vec<(i8, u8)> = vec![(4, 0)];
                        set.extend(chunk.iter().map(|&c| (c, 0)));
                        sets.push(set);
                    }
                }
                for set in sets {
                    let mut joining = start.clone();
                    let free: Vec<usize> = (1..6)
                        .filter(|&i| joining.players[i].slot_type == PlayerKind::None)
                        .collect();
                    for (&i, &(ck, c)) in free.iter().zip(&set) {
                        let t = super::ft::data::kind_tables(FighterKind::from_raw(
                            super::pl::player::ckind_ftkind(i32::from(ck), 0),
                        ));
                        let p = &mut joining.players[i];

                        p.ckind = Narrow::from_raw(ck);
                        p.color = if c < t.costume_count { c } else { 0 };
                        p.slot_type = PlayerKind::Cpu.into();
                    }
                    super::vs_match::load_fighter_files(
                        &mut self.game,
                        &mut self.data,
                        &joining,
                        &mut |n| console.file(n),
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
            for bgm in super::gr::setup::stage_songs(&self.data, archive, stkind) {
                let path = format!("audio/{}", crate::lb::audio::HPS_NAMES[bgm as usize]);
                let file = console.file(&path);
                let files = &self.game.audio.devcom.files;
                if !files.iter().any(|f| f.0 == file.entrynum) {
                    let id = self.data.add(Archive::raw(&file.bytes));
                    self.game.audio.devcom.files.push((file.entrynum, id));
                }
            }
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
        let card = CardLent::take(&mut self.card);
        let lent = self.game.lend_model();
        let mut r = Running {
            game: &mut self.game,
            data: &self.data,
        };
        let (t, render) = with_feed(console, |read| {
            scene::step_session_tick(&mut r, read, false)
        });
        lent.give_back(&mut self.game.objs.heap);
        card.give_back(&mut self.card);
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
        self.game.take_back_live_match(back);
        self.game.go_on_from(at, &theirs, &mut self.data);
    }

    /// Whether a live match of the Slippi ruleset is running (`game::live`): the session's
    /// game and archives are the match's.
    pub fn in_live_match(&self) -> bool {
        self.aside.is_some()
    }

    /// The frame's display pass after [`Session::step_tick`]: its draw commands.
    pub fn render(&mut self) -> Vec<crate::hsd::display::Draw> {
        if self.aside.is_some() {
            // A live match's, as playback's match renders ([`super::vs_match::Match::render`]);
            // the pass's wait can take the pad alarm.
            let card = CardLent::take(&mut self.card);
            let lent = self.game.lend_model();
            scene::render_screen(&mut Running {
                game: &mut self.game,
                data: &self.data,
            });
            lent.give_back(&mut self.game.objs.heap);
            card.give_back(&mut self.card);
            return std::mem::take(&mut self.game.objs.display.draws);
        }
        // The pass's wait can take the pad alarm, whose handler probes the card.
        let card = CardLent::take(&mut self.card);
        let lent = self.game.lend_model();
        let mut r = Running {
            game: &mut self.game,
            data: &self.data,
        };
        // The pass's wait starts a save a process marked (`lb_8001CC84`).
        r.card_writer_kick_due();
        r.game.audio.render_start(r.data);
        r.card_writer_take();
        scene::render_screen(&mut r);
        lent.give_back(&mut self.game.objs.heap);
        card.give_back(&mut self.card);
        std::mem::take(&mut self.game.objs.display.draws)
    }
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
    let file = console.file(path);
    if !game.audio.devcom.files.iter().any(|f| f.0 == file.entrynum) {
        // A song read again after a rollback's restore (`session-sync`) takes the archive
        // its first read added: the archives are shared, never part of a snapshot.
        let id = match data.find_raw(&file.bytes) {
            Some(id) => id,
            None => data.add(Archive::raw(&file.bytes)),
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
    let status = loop {
        let status = console.read_pads();
        if !status
            .iter()
            .any(|s| s.err == ERR_NOT_READY || s.err == ERR_TRANSFER)
        {
            break status;
        }
    };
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
}
