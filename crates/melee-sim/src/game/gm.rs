//! The game's modes and scenes (`melee/gm`): the scene loop that runs engine ticks, the
//! scenes' button maps, and the VS match.

pub mod adventure;
pub mod approach;
pub mod attract;
pub mod boot_mode;
pub mod camera_mode;
pub mod challenger;
pub mod classic;
pub mod classic_boss;
pub mod clear;
pub mod decisions;
pub mod endings;
pub mod erase;
pub mod event;
pub mod home_run;
pub mod howto;
pub mod input;
pub mod intro;
pub mod intro_allstar;
pub mod intro_horde;
pub mod machine;
pub mod main_lib;
pub mod match_exit;
pub mod memcard;
pub mod menu;
pub mod mode_init;
pub mod multi_man;
pub mod names;
pub mod one_player;
pub mod one_player_match;
pub mod opening;
pub mod opponents;
pub mod pause;
pub mod progressive;
pub mod records;
pub mod registry;
pub mod results;
pub mod results_exit;
pub mod results_fighters;
pub mod results_panel;
pub mod results_player;
pub mod results_scene;
pub mod results_stats;
pub mod results_tie;
pub mod scene;
pub mod setup_players;
pub mod special;
pub mod stamina;
pub mod title;
pub mod tournament;
pub mod training;
pub mod trophies;
pub mod types;
pub mod unlocks;
pub mod vs;
pub mod vs_melee;
pub mod vs_mode;

pub use registry::{GameMode, GameScene};

use super::handles::CodeRef;
use super::state::Game;
use crate::hsd::gobj::GObjId;

/// The game-mode layer's globals besides the scene loop's and the match's.
#[derive(melee_derive::CloneFrom, Debug, Default, PartialEq, melee_derive::StateEq)]
pub struct Globals {
    /// The debug level (`DbLevel`): 0 on a retail disc, where the debug menus, pause frame
    /// stepping and debug buttons never run; a session's developer setting raises it
    /// (`session::Develop`).
    pub db_level: i32,
    /// Whether the boot found `/develop.ini` (`db_804D6B20`): a development disc's, or a
    /// session's developer setting that marks it.
    pub develop_ini: bool,
    /// The buttons held on the first controller as the game started
    /// (`db_gameLaunchButtonState`, `db_GetGameLaunchButtonState`).
    pub launch_buttons: u16,
    /// The console's SRAM's progressive scan setting (its flags' 0x80): the setup's at
    /// power-on, set by the progressive scan prompt's yes (`OSSetProgressiveMode`). The
    /// console's, not memory of the game's; only the next power-on reads it.
    pub sram_progressive: bool,
    /// The running scene's frame function (`gm_801A4D34`'s `on_frame`).
    pub on_frame: Option<CodeRef>,
    /// The scene's own GObj (`gm_804D672C`), which the match gives its per-tick process.
    pub scene_gobj: Option<GObjId>,
    /// The scene's index in its mode (`state_machine.routing.curr_state_id`).
    pub scene_index: u8,
    /// The match's live standings (`gm_16F1.c`).
    pub ranks: vs::Ranks,
    /// The single-player matches' joining opponents (`lbl_8046B488`).
    pub opponents: opponents::Opponents,
    /// `lbl_8046B668`: All-Star's characters left, which its rest area's rules name.
    pub left: one_player_match::LeftList,
    /// The pause screen (`gmpause.c`).
    pub pause: pause::PauseScreen,
    /// What the save data has unlocked, which the stage's music choice reads.
    pub unlocks: Unlocks,
    /// Stamina Mode's statics (`gmstamina.c`).
    pub stamina: stamina::Stamina,
    /// The challenger approach's data (`gm_1736.c`'s `challenger_data`).
    pub challenger: unlocks::ChallengerData,
    /// Whether the trophies' data archive is loaded (`_Toy_sbss_804D6ED0` isn't null): the
    /// first stage load of a session loads it.
    pub trophy_data: bool,
    /// Whether that archive is the Japanese one (`getDataiDatFilename` with Japanese saved).
    pub trophy_data_jp: bool,
    /// Whether the standings' bonuses are off (`lbl_804D65A0.x0`): the results screen
    /// turns them on as it ends (`fn_801701AC`).
    pub bonuses_off: u8,
    /// The clock's seconds the boot's report read (`main`'s
    /// `gm_801692E8(lbTime_GetTimeInSeconds())`), whose calendar's `wday` and `yday` stay on
    /// the main stack where a tie's automatic handicaps can read them
    /// (`gm::results_tie`); none until a session's boot reads it.
    pub boot_report_secs: Option<u32>,
    /// The registers `main`'s frames keep through the modes' loop, which a tie's automatic
    /// handicaps can move (`gm::results_tie::MainRegs`).
    pub main_regs: results_tie::MainRegs,
}

/// The trophies' data (`TyDatai.usd`, the English one: `getDataiDatFilename` takes
/// `TyDatai.dat` only with Japanese saved).
pub const TROPHY_DATA_FILE: &str = "TyDatai.usd";

impl super::state::Running<'_> {
    /// The trophies' bookkeeping a stage load does, `tyDisplay_8031C2CC` (`Toy_803124BC`):
    /// the trophies' data archive loads from the disc if it isn't loaded, then the trophies
    /// the region can't win are marked in the save data (`0x4000` on each of class 2) with
    /// two category bits. Nothing in a match reads the marks; a session from power-on keeps
    /// them, as its save is the console's (a replay's match has no save to keep them in).
    #[doc(alias = "tyDisplay_8031C2CC")]
    pub fn stage_trophies(&mut self) {
        self.load_trophy_data();
        if self.game.audio.dvd.is_some() {
            self.mark_class_two_trophies();
        }
    }

    /// The trophy a single-player stage's display shows, `tyDisplay_8031C2EC`: with class 5's
    /// trophies open, half the time (`HSD_Randi(2)`) one of class 2 or of class 5 marked (65%
    /// a new one), else one of class 2 marked (60%); -1 for none.
    #[doc(alias = "tyDisplay_8031C2EC")]
    pub fn stage_trophy_draw(&mut self) -> i32 {
        if self.toy_class_open(5) && self.game.objs.rng.below(2) == 0 {
            return self.toy_draw(2, 5, 1, 65.0);
        }
        self.toy_draw(2, 0, 1, 60.0)
    }

    /// The display's trophy loaded, `tyDisplay_8031C454`: the class marks (`Toy_803124BC`),
    /// then for a trophy the display's archives its model needs (its category's, the question
    /// mark's and the stand's, `_tyDisplay_804A2DE8`), each unless loaded; whether its
    /// category's was. -1 for none.
    #[doc(alias = "tyDisplay_8031C454")]
    pub fn stage_trophy_load(&mut self, id: i32) -> i32 {
        if self.game.audio.dvd.is_some() {
            self.mark_class_two_trophies();
        }
        if id == -1 {
            return -1;
        }
        let cat = usize::from(self.coll_entry(id).category);
        assert!(
            cat < 43,
            "a trophy's display category {cat}, past the archives' table"
        );
        let a = &mut self.game.toys.display_archives;
        if a.is_empty() {
            a.resize(43, None);
        }
        let mut result = 0;
        if self.game.toys.display_archives[cat].is_none() {
            let l = self.toy_load(super::ty::collection::archive_file(cat));
            self.game.toys.display_archives[cat] = Some(l);
        } else {
            result = 1;
        }
        for i in [42, 41] {
            if self.game.toys.display_archives[i].is_none() {
                let l = self.toy_load(super::ty::collection::archive_file(i));
                self.game.toys.display_archives[i] = Some(l);
            }
        }
        result
    }

    /// The trophies' data archive loaded from the disc if it isn't (the inline
    /// `loadTrophyMetadata`).
    pub fn load_trophy_data(&mut self) {
        if !self.game.gm.trophy_data {
            // A replay's match has no save: its files take English names.
            let jp = !self.files_us();
            self.game.gm.trophy_data_jp = jp;
            let name = self.game.trophy_data_file();
            self.disc_load(name, super::ft::data::MAIN_MEMORY);
            self.game.gm.trophy_data = true;
        }
    }
}

impl Game {
    /// The trophies' data archive loaded (`TyDatai.dat` when the saved language was Japanese
    /// as it loaded, else [`TROPHY_DATA_FILE`]).
    pub fn trophy_data_file(&self) -> &'static str {
        if self.gm.trophy_data_jp {
            "TyDatai.dat"
        } else {
            TROPHY_DATA_FILE
        }
    }
}

/// `DbLKind_DebugRom`: the debug level from which debug-only behavior turns on.
pub const DB_DEBUG_ROM: i32 = 3;

/// Whether the current game mode is a single-player one (Classic, Adventure, All-Star, the
/// stadium and multi-man modes, training and events), `gm_IsCurrently1PMode_inline`.
#[doc(alias = "gm_IsCurrently1PMode_inline")]
pub fn is_1p_mode(game: &Game) -> bool {
    matches!(
        GameMode::from_id(game.game_mode),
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
    )
}

/// [`is_1p_mode`] as the C-stick's readers call it (`gm_IsCurrently1PMode_inline`'s calls in
/// `Fighter_procInput`, `8006AE04` and `8006AE9C`, and `Camera_8002B0E0`'s, `8002B0F8`):
/// never under the Slippi ruleset's C-stick rule
/// ([`Rules::c_stick_1p`](super::state::Rules::c_stick_1p)), so the C-stick works as in VS.
/// The function's other callers keep [`is_1p_mode`].
pub fn is_1p_mode_for_c_stick(game: &Game) -> bool {
    !game.rules.c_stick_1p() && is_1p_mode(game)
}

/// Whether the game is in training mode, `gm_8018841C`.
#[doc(alias = "gm_8018841C")]
pub fn is_training(game: &Game) -> bool {
    game.game_mode == GameMode::Training
}

/// What the memory card's save data has unlocked and recorded, and which of Slippi Dolphin's
/// general codes run ([`UNLOCK_CODES`]: the unlock-all codes, which patch the unlock getters
/// to answer everything unlocked whatever the save says, and the special and trophy messages
/// off, which cut the records' tests short): an input to a match, which reads it and writes
/// only a rare Pokémon's record (see engine.md), and in a session the menus' getters' patches.
#[derive(Clone, Copy, Debug, Default, PartialEq, melee_derive::StateEq)]
pub struct Unlocks {
    /// The unlockable characters, a bit each by unlock index (`save_data.unlocked_characters`,
    /// at the card data's `0x1868`).
    pub characters: u16,
    /// The unlockable stages (`save_data.x186A`).
    pub stages: u16,
    /// The game preferences' saved language (`GamePrefs::saved_language`, at the card data's
    /// `0x1CC6`): [`LANG_JP`] or [`LANG_US`], which picks the strings some screens show.
    pub language: u8,
    /// The card's records, a bit each (`save_data.x1B4C`'s first word, at the card data's
    /// `0x1B4C`): the Pokémon trophies Celebi waits for (0 to 0x1B), Mew's (0x19) and
    /// Celebi's own (0x1A).
    pub records: u32,
    /// How many of trophy 0x11A the card holds (`save_data.trophy_flags[0x11A]`'s low byte, at
    /// the card data's `0x1F08`), which Big Blue's alternate song waits for.
    pub trophy_11a: u8,
    /// Which of [`UNLOCK_CODES`] run, a bit each by its index there ([`code`]).
    pub codes: u16,
}

/// Slippi Dolphin's general codes as its playback set has them (`Required: General Codes`,
/// 3.19.1's bytes): Unlock All Characters and Stages' 14 writes, Disable Special Messages and
/// Disable Trophy Messages, each an address and the word it writes. Slippi's playback runs
/// them, and the Slippi ruleset from power-on ([`super::state::Ruleset`]).
pub const UNLOCK_CODES: [(u32, u32); 16] = [
    (0x8015_EE98, LI_R3_1),
    (0x8015_EDDC, LI_R3_1),
    (0x8016_4B14, LI_R3_1),
    (0x8016_48F4, LI_R3_1),
    (0x8015_EE4C, LI_R3_1),
    (0x8015_EE14, LI_R3_1),
    (0x8015_D968, LI_R3_1),
    (0x8015_D9D8, LI_R3_1),
    (0x8017_229C, LI_R3_0),
    (0x8017_37B0, LI_R3_0),
    (0x8016_4658, LI_R3_1),
    (0x8016_44E8, LI_R3_1),
    (0x8030_490C, LI_R3_0X63),
    (0x8030_44F0, LI_R3_1),
    (0x8015_D94C, BLR),
    (0x8015_D984, BLR),
];

/// Each of [`UNLOCK_CODES`]' bits in [`Unlocks::codes`], by what it patches.
pub mod code {
    /// `gmMainLib_8015EE90` (the sound test unlocked) answers 1.
    pub const SOUND_TEST: u16 = 1 << 0;
    /// `gmMainLib_8015EDD4` (All-Star unlocked) answers 1.
    pub const ALL_STAR: u16 = 1 << 1;
    /// `gm_80164ABC` (every character unlocked) answers 1.
    pub const ALL_CHARACTERS: u16 = 1 << 2;
    /// `gm_IsCKindUnlocked` answers 1 for every character.
    pub const CHARACTER: u16 = 1 << 3;
    /// `gmMainLib_8015EE44` (the random stage switch unlocked) answers 1.
    pub const RANDOM_STAGE_SWITCH: u16 = 1 << 4;
    /// `gmMainLib_8015EE0C` (the score display unlocked) answers 1.
    pub const SCORE_DISPLAY: u16 = 1 << 5;
    /// `gmMainLib_8015D94C` (a special message noted) answers 1, past the test.
    pub const RECORDS_ALL: u16 = 1 << 6;
    /// `gmMainLib_8015D984` (a record trophy given) answers 1 when it had it.
    pub const RECORD_TROPHY_HELD: u16 = 1 << 7;
    /// `gm_801721EC` (a notice waits) answers 0.
    pub const NO_NOTICE: u16 = 1 << 8;
    /// `gm_80173754` (the challenger approach's scene first) answers 0 once it has set it up.
    pub const NO_APPROACH: u16 = 1 << 9;
    /// `gm_80164600` (every stage unlocked) answers 1.
    pub const ALL_STAGES: u16 = 1 << 10;
    /// `gm_80164430` (a stage unlocked) answers 1 for every stage.
    pub const STAGE: u16 = 1 << 11;
    /// `Toy_803048C0` (a trophy's count) answers 99.
    pub const TROPHIES_ALL: u16 = 1 << 12;
    /// `un_80304470` (every trophy held) answers 1.
    pub const EVERY_TROPHY: u16 = 1 << 13;
    /// Disable Special Messages: `gmMainLib_8015D94C` returns at once, answering the index it
    /// was asked about.
    pub const SPECIAL_MESSAGES_OFF: u16 = 1 << 14;
    /// Disable Trophy Messages: `gmMainLib_8015D984` returns at once, answering the index it
    /// was asked about, giving nothing.
    pub const TROPHY_MESSAGES_OFF: u16 = 1 << 15;
    /// All sixteen.
    pub const ALL: u16 = u16::MAX;
}

/// `LANG_JP` and `LANG_US`.
pub const LANG_JP: u8 = 0;
pub const LANG_US: u8 = 1;

/// `gmMainLib_804D3EE0`, the memory card's data, and `li r3, 1`.
const CARD_DATA: u32 = 0x804D_3EE0;
const LI_R3_1: u32 = 0x3860_0001;
const LI_R3_0: u32 = 0x3860_0000;
const LI_R3_0X63: u32 = 0x3860_0063;
/// `blr`.
const BLR: u32 = 0x4E80_0020;

/// The records `gm_80165084` asks for (all to 0x1B but Celebi's), Mew's and Celebi's.
const POKEMON_TROPHIES: u32 = 0x1B;
pub const RECORD_MEW: u32 = 0x19;
pub const RECORD_CEREBI: u32 = 0x1A;

/// `NUM_UNLOCKABLE_CHARACTERS` and `NUM_UNLOCKABLE_STAGES`.
const UNLOCKABLE: u32 = 11;

/// The unlockable characters' kinds and unlock indices (`ckind_to_selkind_map` through
/// `lbl_803B78C8`): Mr. Game & Watch, Luigi, Marth, Mewtwo, Jigglypuff, Falco, Young Link,
/// Dr. Mario, Roy, Pichu and Ganondorf.
const UNLOCK_INDEX: [(u8, u32); 11] = [
    (0x03, 0),
    (0x07, 1),
    (0x09, 2),
    (0x0A, 3),
    (0x0F, 4),
    (0x14, 5),
    (0x15, 6),
    (0x16, 7),
    (0x17, 8),
    (0x18, 9),
    (0x19, 10),
];

/// A character's unlock index, `gm_CKindToUnlockIndex` (none for one never locked).
#[doc(alias = "gm_CKindToUnlockIndex")]
pub fn unlock_index(ckind: u8) -> Option<u32> {
    UNLOCK_INDEX
        .iter()
        .find(|&&(k, _)| k == ckind)
        .map(|&(_, i)| i)
}

/// The character of an unlock index, `gm_GetCKindByUnlockIndex`.
pub fn ckind_by_unlock_index(i: u8) -> u8 {
    UNLOCK_INDEX
        .iter()
        .find(|&&(_, n)| n == u32::from(i))
        .map(|&(k, _)| k)
        .unwrap_or_else(|| panic!("no character has unlock index {i}"))
}

impl Unlocks {
    /// What Slippi Dolphin plays with: its codes unlock everything.
    pub fn slippi() -> Unlocks {
        Unlocks {
            characters: 0xFFFF,
            stages: 0xFFFF,
            language: LANG_US,
            records: 0,
            trophy_11a: 0,
            codes: code::ALL,
        }
    }

    /// The save data's masks and the codes' sites in the original's memory (`word` reads a
    /// word at an address).
    pub fn from_memory(word: &dyn Fn(u32) -> u32) -> Unlocks {
        let card = word(CARD_DATA);
        let masks = word(card + 0x1868);
        Unlocks {
            characters: (masks >> 16) as u16,
            stages: masks as u16,
            language: (word(card + 0x1CC4) >> 8) as u8,
            records: word(card + 0x1B4C),
            trophy_11a: (word(card + 0x1F08) >> 16) as u8,
            codes: UNLOCK_CODES
                .iter()
                .enumerate()
                .filter(|&(_, &(at, w))| word(at) == w)
                .fold(0, |m, (i, _)| m | 1 << i),
        }
    }

    /// Whether code `c` ([`code`]) runs.
    pub fn code(&self, c: u16) -> bool {
        self.codes & c != 0
    }

    /// Whether record `i` is set, `gmMainLib_8015D94C`: its bit, or `i` itself with the test
    /// cut short, or 1 with it patched to answer 1. Only the first word of the records is kept,
    /// all that a match asks about.
    #[doc(alias = "gmMainLib_8015D94C")]
    pub fn record(&self, i: u32) -> u32 {
        assert!(
            i < 32,
            "record {i:#x}: only the first word of the records is kept"
        );
        if self.code(code::SPECIAL_MESSAGES_OFF) {
            i
        } else if self.code(code::RECORDS_ALL) {
            1
        } else {
            self.records & 1 << i
        }
    }

    /// Records `i` if it isn't, `gmMainLib_8015D818`: its bit set (`gmMainLib_8015D8FC`).
    /// The time it took and the record's other bit (`x1B80[i]`, from the console's clock, and
    /// `x1B40`) aren't kept: nothing in a match reads them.
    #[doc(alias = "gmMainLib_8015D818")]
    #[doc(alias = "gmMainLib_8015D8FC")]
    pub fn mark(&mut self, i: u32) -> bool {
        if self.record(i) != 0 {
            return false;
        }
        self.records |= 1 << i;
        true
    }

    /// Whether every Pokémon trophy is recorded, Celebi's own record aside, `gm_80165084`: what
    /// lets Celebi out of a Poké Ball. With Slippi's codes the test of record 0 answers 0, so
    /// never.
    #[doc(alias = "gm_80165084")]
    pub fn pokemon_trophies(&self) -> bool {
        (0..=POKEMON_TROPHIES).all(|i| i == RECORD_CEREBI || self.record(i) != 0)
    }

    /// Records a rare Pokémon's appearance if it isn't, `gm_80172BC4` (Mew, [`RECORD_MEW`]) and
    /// `gm_80172C04` (Celebi, [`RECORD_CEREBI`]): whether it was new.
    #[doc(alias = "gm_80172BC4")]
    #[doc(alias = "gm_80172C04")]
    pub fn record_rare(&mut self, i: u32) -> bool {
        if self.record(i) != 0 {
            return false;
        }
        self.mark(i);
        true
    }
    /// How many of a trophy the card holds, `Toy_803048C0` (in VS mode, the card's count; 99
    /// with the unlock-all code): only trophy 0x11A, the one a VS stage's music asks about, is
    /// kept.
    #[doc(alias = "Toy_803048C0")]
    pub fn trophy_count(&self, trophy: u32) -> u32 {
        assert!(
            trophy == 0x11A,
            "trophy {trophy:#x}: only trophy 0x11A is kept"
        );
        if self.code(code::TROPHIES_ALL) {
            0x63
        } else {
            u32::from(self.trophy_11a)
        }
    }

    /// Whether every unlockable character is unlocked, `gm_80164ABC`.
    #[doc(alias = "gm_80164ABC")]
    pub fn all_characters(&self) -> bool {
        self.code(code::ALL_CHARACTERS) || (0..UNLOCKABLE).all(|i| self.characters & (1 << i) != 0)
    }

    /// Whether a character is unlocked, `gm_IsCKindUnlocked`: its bit in the save data's mask
    /// (by its unlock index, `gm_SelKindToUnlockIndex`), or always for a character that is
    /// never locked; always with the unlock-all code at its locked answer
    /// ([`code::CHARACTER`]).
    #[doc(alias = "gm_IsCKindUnlocked")]
    #[doc(alias = "gm_SelKindToUnlockIndex")]
    #[doc(alias = "gmMainLib_GetUnlockedCharactersBitmaskPtr")]
    pub fn ckind_unlocked(&self, ckind: u8) -> bool {
        self.code(code::CHARACTER) || self.ckind_unlocked_inline(ckind)
    }

    /// [`Unlocks::ckind_unlocked`] as `gm_1601.c`'s inline copies test it (`fn_80164B48`'s):
    /// the save's bit alone, which the unlock-all code doesn't patch.
    pub fn ckind_unlocked_inline(&self, ckind: u8) -> bool {
        match UNLOCK_INDEX.iter().find(|&&(k, _)| k == ckind) {
            Some(&(_, i)) => self.characters & (1 << i) != 0,
            None => true,
        }
    }

    /// Whether every unlockable stage is unlocked, `gm_80164600`.
    #[doc(alias = "gm_80164600")]
    pub fn all_stages(&self) -> bool {
        self.code(code::ALL_STAGES) || (0..UNLOCKABLE).all(|i| self.stages & (1 << i) != 0)
    }

    /// Whether the saved language is Japanese, `lbLang_IsSavedLanguageJP`.
    #[doc(alias = "lbLang_IsSavedLanguageJP")]
    pub fn is_jp(&self) -> bool {
        self.language == LANG_JP
    }

    /// Whether the saved language is English, `lbLang_IsSavedLanguageUS`.
    #[doc(alias = "lbLang_IsSavedLanguageUS")]
    pub fn is_us(&self) -> bool {
        self.language == LANG_US
    }

    /// Whether a VS match with these unlocks can behave differently from Slippi Dolphin's
    /// all-unlocked set ([`Unlocks::slippi`]): alternate stage music (characters, stages, or
    /// trophy 0x11A), Mew (all characters), Celebi (all Pokémon trophies, which Slippi's
    /// `SPECIAL_MESSAGES_OFF` keeps off), or Pokémon Stadium's saved language (Japanese).
    pub fn differs_from_slippi_vs(&self) -> bool {
        !self.all_characters()
            || !self.all_stages()
            || self.trophy_count(0x11A) == 0
            || self.pokemon_trophies()
            || self.is_jp()
    }
}

/// Whether the language setting is Japanese, `lbLang_IsSettingJP`. The boot sets it from the
/// disc (`gmMainLib_8015FBA4`: English where the disc has `usa.ini`, as the US disc does) and
/// nothing changes it afterwards, unlike the saved language ([`Unlocks::is_jp`]).
#[doc(alias = "lbLang_IsSettingJP")]
pub const fn language_setting_is_jp() -> bool {
    false
}

/// Whether the language setting is English, `lbLang_IsSettingUS` (see
/// [`language_setting_is_jp`]).
#[doc(alias = "lbLang_IsSettingUS")]
pub const fn language_setting_is_us() -> bool {
    true
}

/// Whether the game mode is Super Sudden Death, `gm_8016B3A0`.
#[doc(alias = "gm_8016B3A0")]
pub fn is_super_sudden_death(game: &Game) -> bool {
    game.game_mode == GameMode::SuperSuddenDeath
}

/// The fixed camera, `gm_80165290`: Fixed-Camera Mode's unpause hook
/// (`StartMeleeRules::on_unpause_override`), which the match's start also calls.
pub const FIXED_CAMERA: u32 = 0x8016_5290;

/// Camera Mode's pause and unpause camera, `gm_80165268`.
pub const PAUSE_CAMERA: u32 = 0x8016_5268;

/// `gm_80165268`: the camera Camera Mode's pause and unpause leave (`Camera_8002FC7C(4, 3)`),
/// whoever paused.
#[doc(alias = "gm_80165268")]
pub fn pause_camera(r: &mut super::state::Running) {
    super::camera::set_up_free_2(r.game, 4, 3);
}

/// The game modes' functions the match calls by address: the rules' hooks.
#[melee_callbacks::callbacks(Call)]
pub fn call(
    r: &mut super::state::Running,
    f: u32,
    args: &[super::code::Val],
) -> Option<super::code::Val> {
    match f {
        FIXED_CAMERA => {
            fixed_camera(r);
            Some(super::code::Val::None)
        }
        attract::ON_MATCH_START => {
            r.attract_match_start();
            Some(super::code::Val::None)
        }
        adventure::ON_MATCH_START => {
            r.adventure_match_start();
            Some(super::code::Val::None)
        }
        home_run::ON_MATCH_START => {
            r.homerun_match_start();
            Some(super::code::Val::None)
        }
        event::ON_MATCH_START => {
            r.event_match_start();
            Some(super::code::Val::None)
        }
        multi_man::ON_MATCH_START => {
            r.multi_man_match_start();
            Some(super::code::Val::None)
        }
        multi_man::ON_MATCH_END => {
            r.multi_man_match_end();
            Some(super::code::Val::None)
        }

        opponents::ON_JOINED => {
            r.opponent_joined(args[0].int());
            Some(super::code::Val::None)
        }
        adventure::ESCAPE_END => {
            r.adventure_escape_end(args[0].int() as u8);
            Some(super::code::Val::None)
        }
        adventure::BOWSER_END => {
            r.adventure_bowser_end(args[0].int() as u8);
            Some(super::code::Val::None)
        }
        f if event::JOIN_CALLBACK_ADDRS.contains(&f) => {
            event::run_join_callback(r, f, args[0].int(), args[1].int());
            Some(super::code::Val::None)
        }

        one_player_match::BONUS_START => {
            r.one_player_race_start();
            Some(super::code::Val::None)
        }
        one_player_match::BOSS_START => {
            r.classic_boss_start();
            Some(super::code::Val::None)
        }
        one_player_match::BONUS_END => {
            r.one_player_trophies_end();
            Some(super::code::Val::None)
        }
        one_player_match::REST_MATCH_END => {
            r.allstar_rest_end();
            Some(super::code::Val::None)
        }
        training::ON_PAUSE => {
            training::on_pause();
            Some(super::code::Val::None)
        }
        _ => camera_mode::call(r, f, args).or_else(|| stamina::call(r, f, args)),
    }
}

/// `gm_80165290`: the camera fixed (`Camera_SetModeToFixed`), whoever unpaused.
#[doc(alias = "gm_80165290")]
pub fn fixed_camera(r: &mut super::state::Running) {
    r.game.camera.set_fixed();
}
