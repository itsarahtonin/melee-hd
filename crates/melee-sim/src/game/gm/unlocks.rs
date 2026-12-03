//! The decisions the game makes before the main menu (`melee/gm/gm_1736.c`, `gm_16F1.c`): the
//! trophies the save has earned by its records and unlocks (`gm_80173EEC`), the special
//! messages it has (`gm_80172898`), and whether a challenger comes first (`gm_80173754`).
//! The title's Start and the movie's Start once the logo is up run them on their way to the
//! main menu.
//!
//! Each reads the save. A trophy or message new to the save takes the clock's time
//! (`lbTime_GetTimeInSeconds`, a time base read), so the decisions reach the timeline too.

use super::super::state::{Game, Running};
use super::code;
use crate::game::ft::CharacterKind;
use crate::game::gm::GameMode;

/// A selectable character's kind, `gm_SelKindToCKind` (`selkind_to_ckind_map`).
pub fn selkind_to_ckind(selkind: u8) -> u8 {
    SELKIND_TO_CKIND[usize::from(selkind)]
}

/// `selkind_to_ckind_map`.
pub(crate) const SELKIND_TO_CKIND: [u8; 25] = [
    0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x0E, 0x0F,
    0x10, 0x11, 0x12, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19,
];

/// `lbl_803B7978`, `lbl_803B79BC`, `lbl_803B7A00`: each character's Classic, Adventure and
/// All-Star trophies.
const CLASSIC: [i16; 34] = [
    0x1B, 0x03, 0x12, 0x39, 0x0F, 0x1E, 0x06, 0x2D, 0x00, 0x36, 0x33, 0x18, 0x21, 0x15, 0x24, 0x30,
    0x09, 0x0C, 0x27, 0x2A, 0x42, 0x45, 0x3C, 0x4B, 0x48, 0x3F, -1, -1, -1, -1, -1, -1, 0, 0,
];
const ADVENTURE: [i16; 34] = [
    0x1C, 0x04, 0x13, 0x3A, 0x10, 0x1F, 0x07, 0x2E, 0x01, 0x37, 0x34, 0x19, 0x22, 0x16, 0x25, 0x31,
    0x0A, 0x0D, 0x28, 0x2B, 0x43, 0x46, 0x3D, 0x4C, 0x49, 0x40, -1, -1, -1, -1, -1, -1, 0, 0,
];
const ALL_STAR: [i16; 34] = [
    0x1D, 0x05, 0x14, 0x3B, 0x11, 0x20, 0x08, 0x2F, 0x02, 0x38, 0x35, 0x1A, 0x23, 0x17, 0x26, 0x32,
    0x0B, 0x0E, 0x29, 0x2C, 0x44, 0x47, 0x3E, 0x4D, 0x4A, 0x41, -1, -1, -1, -1, -1, -1, 0, 0,
];

/// `CKind_Zelda`, `CKind_Seak`.
const ZELDA: u8 = 0x12;
const SEAK: u8 = 0x13;

/// `gm_80160474`: a character's trophy for clearing a mode (Classic, Adventure, or All-Star).
#[doc(alias = "gm_80160474")]
pub(crate) fn mode_trophy(ckind: u8, mode: GameMode) -> i32 {
    let t = match mode {
        GameMode::ClassicEnding | GameMode::Classic => &CLASSIC,
        GameMode::AdventureEnding | GameMode::Adventure => &ADVENTURE,
        _ => &ALL_STAR,
    };
    i32::from(t[usize::from(ckind)])
}

/// A bit of a set of words (`bitset_test`), past its words into the bytes after them as the
/// original reads them.
pub(crate) fn bit(words: &[u32], after: &[u8], n: u32) -> bool {
    let w = (n / 32) as usize;
    let word = match words.get(w) {
        Some(&v) => v,
        None => {
            let at = (w - words.len()) * 4;
            u32::from_be_bytes(after[at..at + 4].try_into().expect("a word"))
        }
    };
    word & (1 << (n % 32)) != 0
}

impl Game {
    /// Whether one of Slippi's general codes runs ([`super::code`]): never in a Vanilla
    /// session; from power-on in a Slippi-ruleset one.
    pub fn unlock_code(&self, c: u16) -> bool {
        self.gm.unlocks.code(c)
    }

    /// The save's unlocked features (`x186C`: 1 the score display, 2 the random stage
    /// switch, 4 All-Star, 8 the sound test) as their getters answer them
    /// (`gmMainLib_8015EE0C`, `gmMainLib_8015EE44`, `gmMainLib_8015EDD4`,
    /// `gmMainLib_8015EE90`): each set where the unlock-all code makes its getter answer 1.
    /// Every reader outside `gmmain_lib.c` goes through the getters, which only test.
    pub fn features(&self) -> u8 {
        [
            (1, code::SCORE_DISPLAY),
            (2, code::RANDOM_STAGE_SWITCH),
            (4, code::ALL_STAR),
            (8, code::SOUND_TEST),
        ]
        .into_iter()
        .filter(|&(_, c)| self.unlock_code(c))
        .fold(
            self.game_data.card.save_data.unlocked_features,
            |f, (b, _)| f | b,
        )
    }

    /// `gmMainLib_8015D94C`: whether the save has announced special message `n`; with
    /// Disable Special Messages the function returns at once with `n`, so every message but
    /// the first counts as announced, and with the unlock-all code past its test, every one.
    pub fn message_noted(&self, n: u32) -> bool {
        if self.unlock_code(code::SPECIAL_MESSAGES_OFF) {
            n != 0
        } else {
            self.unlock_code(code::RECORDS_ALL)
                || bit(&self.game_data.card.save_data.messages_noted, &[], n)
        }
    }
}

impl Running<'_> {
    /// `gmMainLib_8015D94C`: whether the save has announced special message `n`
    /// ([`Game::message_noted`]).
    #[doc(alias = "gmMainLib_8015D94C")]
    pub(super) fn message_noted(&self, n: u32) -> bool {
        self.game.message_noted(n)
    }

    /// The real-time clock's seconds as `lbTime_GetTimeInSeconds` reads them now.
    pub(crate) fn clock_seconds(&mut self) -> u32 {
        let tb = self.game.audio.tb_read();
        (tb / crate::audio::clock::TB_HZ).min(u64::from(u32::MAX)) as u32
    }

    /// `gmMainLib_8015D818`: special message `n`, if the save hasn't announced it, timed and
    /// marked pending and announced.
    #[doc(alias = "gmMainLib_8015D818")]
    #[doc(alias = "gmMainLib_8015D804")]
    #[doc(alias = "gmMainLib_8015D888")]
    #[doc(alias = "gmMainLib_8015D8FC")]
    pub(super) fn note_message(&mut self, n: u32) -> bool {
        if self.message_noted(n) {
            return false;
        }
        self.stamp_message(n);
        true
    }

    /// `gmMainLib_8015D818`'s writes once its test passes: the clock's time, pending, noted.
    fn stamp_message(&mut self, n: u32) {
        let now = self.clock_seconds();
        let s = &mut self.game.game_data.card.save_data;
        s.message_times[n as usize] = now;
        s.messages_pending[(n / 32) as usize] |= 1 << (n % 32);
        s.messages_noted[(n / 32) as usize] |= 1 << (n % 32);
    }

    /// A rare Pokémon's record when it comes out, `gm_80172BC4` (Mew) and `gm_80172C04`
    /// (Celebi): when the card's records (as the players' codes answer for them) haven't it,
    /// the matches' view takes it ([`super::Unlocks::record_rare`]) and the save takes it
    /// timed, pending and noted (`gmMainLib_8015D818`), so the next scene announces it.
    pub fn record_rare_pokemon(&mut self, n: u32) {
        if self.game.gm.unlocks.record_rare(n) {
            self.stamp_message(n);
        }
    }

    /// `fn_80172C78`: trophy `n` given to the save if it's new there (`gmMainLib_8015D984`:
    /// timed, flagged and marked for its notice), its notice then taken back
    /// (`gmMainLib_8015DA68`).
    #[doc(alias = "fn_80172C78")]
    #[doc(alias = "gmMainLib_8015D984")]
    #[doc(alias = "gmMainLib_8015D970")]
    #[doc(alias = "gmMainLib_8015D9F4")]
    #[doc(alias = "gmMainLib_8015DA40")]
    #[doc(alias = "gmMainLib_8015DA68")]
    #[doc(alias = "gmMainLib_8015DA90")]
    pub(crate) fn give_record_trophy(&mut self, n: i32) -> bool {
        let n = n as u32;
        if self.game.unlock_code(code::TROPHY_MESSAGES_OFF) {
            // Disable Trophy Messages: `gmMainLib_8015D984` returns at once with `n`, given
            // nothing, and a trophy but the first has its notice taken back.
            if n == 0 {
                return false;
            }
            self.game.game_data.card.save_data.trophies[(n / 32) as usize] &= !(1 << (n % 32));
            return true;
        }
        if bit(&self.game.game_data.card.save_data.trophies, &[], n) {
            if self.game.unlock_code(code::RECORD_TROPHY_HELD) {
                // The unlock-all code's answer for a trophy held: 1, its notice taken back.
                self.game.game_data.card.save_data.trophies[(n / 32) as usize] &= !(1 << (n % 32));
                return true;
            }
            return false;
        }
        let now = self.clock_seconds();
        let g = &mut self.game.game_data;
        g.trophy_notices.times[n as usize] = now;
        g.trophy_notices.flags[(n / 32) as usize] |= 1 << (n % 32);
        let s = &mut g.card.save_data;
        s.trophies[(n / 32) as usize] |= 1 << (n % 32);
        s.trophies[(n / 32) as usize] &= !(1 << (n % 32));
        true
    }

    /// `gm_80172C44`: record trophy `n` given again as `Toy_SetUnlockState` gives a class 1
    /// trophy: its record mark taken back (`gmMainLib_8015DA68`), then given as new
    /// (`gmMainLib_8015D984`, the mark now clear): timed, flagged for its notice and marked.
    #[doc(alias = "gm_80172C44")]
    pub(super) fn regive_record_trophy(&mut self, n: i32) {
        let n = n as u32;
        let (w, b) = ((n / 32) as usize, 1u32 << (n % 32));
        self.game.game_data.card.save_data.trophies[w] &= !b;
        if self.game.unlock_code(code::TROPHY_MESSAGES_OFF) {
            return;
        }
        let now = self.clock_seconds();
        let g = &mut self.game.game_data;
        g.trophy_notices.times[n as usize] = now;
        g.trophy_notices.flags[w] |= b;
        g.card.save_data.trophies[w] |= b;
    }

    /// `Toy_803048C0` over a list: whether the table in play holds every one.
    fn holds_all(&self, list: impl Iterator<Item = usize>) -> bool {
        list.into_iter().all(|i| self.trophy_count(i) != 0)
    }

    /// `gm_80173EEC`: the trophies the save's records and unlocks have earned: each
    /// character's Classic, Adventure and All-Star trophies by its clears (100, 200, 300),
    /// the unlockable characters', every character's, the score display's, the play time's,
    /// Mew's, each of the three trophy sets', and every event's.
    #[doc(alias = "gm_80173EEC")]
    #[doc(alias = "gmMainLib_8015EDBC")]
    #[doc(alias = "gm_SelKindToCKind")]
    #[doc(alias = "fn_80164B48")]
    #[doc(alias = "gmMainLib_8015EE90")]
    #[doc(alias = "gmMainLib_8015DADC")]
    #[doc(alias = "un_803045A0")]
    #[doc(alias = "un_80304690")]
    #[doc(alias = "un_80304780")]
    pub fn trophy_unlocks(&mut self) {
        self.game.sync_unlocks();
        for (selkind, &ck) in SELKIND_TO_CKIND.iter().enumerate().take(25) {
            let n = self.game.game_data.card.save_data.trophy_records.plays[selkind];
            for (min, mode) in [
                (100, GameMode::Classic),
                (200, GameMode::Adventure),
                (300, GameMode::AllStar),
            ] {
                if n >= min {
                    self.give_record_trophy(mode_trophy(ck, mode));
                    if ck == ZELDA {
                        self.give_record_trophy(mode_trophy(SEAK, mode));
                    }
                    if ck == SEAK {
                        self.give_record_trophy(mode_trophy(ZELDA, mode));
                    }
                }
            }
        }
        let u = self.game.gm.unlocks;
        // Dr. Mario, Ganondorf, Young Link, Falco, Pichu, Roy (`fn_80164B48`, which tests the
        // save's bits inline).
        if [0x16, 0x19, 0x15, 0x14, 0x18, 0x17]
            .iter()
            .all(|&c| u.ckind_unlocked_inline(c))
        {
            self.give_record_trophy(0xA0);
        }
        if u.all_characters() {
            self.give_record_trophy(0x9F);
        }
        if self.game.features() & 8 != 0 {
            self.give_record_trophy(0xDC);
        }
        if self.game.game_data.card.save_data.trophy_records.most_coins >= 10000 {
            self.give_record_trophy(0x10C);
        }
        if self.message_noted(0x1A) {
            self.give_record_trophy(0x96);
        }
        if self.holds_all((0..26).map(|i| 3 * i)) {
            self.give_record_trophy(0x116);
        }
        if self.holds_all((0..26).map(|i| 3 * i + 1)) {
            self.give_record_trophy(0xAF);
        }
        if self.holds_all((0..26).map(|i| 3 * i + 2)) {
            self.give_record_trophy(0x100);
        }
        let s = &self.game.game_data.card.save_data;
        let all = (0..0x100u32)
            .filter(|&j| !matches!(j, 9 | 0x29 | 0x42 | 0x43 | 0xB9 | 0xC9 | 0xCA))
            .all(|j| bit(&s.bonuses_seen, &s.bonuses_seen_rest, j));
        if all {
            self.give_record_trophy(0x123);
        }
    }

    /// `fn_8017279C(n, mask)`: whether special message `n` has come, by its row of
    /// `lbl_803D6300` whose mask `mask` matches (the rows `0x100` takes, the main menu's, and
    /// `4`, the lottery's: the same rows, those every mask takes).
    #[doc(alias = "fn_8017279C")]
    #[doc(alias = "fn_801735F0")]
    #[doc(alias = "fn_80173510")]
    #[doc(alias = "fn_8017367C")]
    #[doc(alias = "fn_80172698")]
    #[doc(alias = "fn_801726CC")]
    #[doc(alias = "fn_80172700")]
    #[doc(alias = "fn_80172734")]
    #[doc(alias = "fn_80172768")]
    #[doc(alias = "un_80304510")]
    #[doc(alias = "Toy_GetTrophyTotal")]
    #[doc(alias = "gmMainLib_8015EDC8")]
    #[doc(alias = "gmMainLib_8015EDA4")]
    pub(super) fn message_due(&mut self, n: u32, mask: u16) -> bool {
        if mask == 0xFFFF {
            // Every row of `lbl_803D6300` takes the full mask: the message's condition.
            return self.message_condition(n).unwrap_or(false);
        }
        assert!(
            mask == 0x100 || mask == 4,
            "fn_8017279C's mask {mask:#x} isn't ported"
        );

        let u = self.game.gm.unlocks;
        let total = self.toy_total();
        let every = self.holds_every_trophy();
        let held_all = (0..super::trophies::TROPHY_COUNT)
            .filter(|&i| self.trophy_count(i) != 0)
            .count() as i32;
        let s = &mut self.game.game_data.card.save_data;
        match n {
            0x16 => {
                if s.message_records.all_characters_shown == 0 && u.all_characters() {
                    s.message_records.all_characters_shown = 1;
                }
                s.message_records.all_characters_shown != 0
            }
            0x18 => {
                if s.message_records.stages_shown == 0
                    && (0..6).all(|i| s.unlocked_stages & (1 << i) != 0)
                {
                    s.message_records.stages_shown = 1;
                }
                s.message_records.stages_shown != 0
            }
            0x1B => {
                if s.message_records.everything_shown == 0 && u.all_characters() && u.all_stages() {
                    s.message_records.everything_shown = 1;
                }
                s.message_records.everything_shown != 0
            }
            0x1C => u.all_characters(),
            0x1D => u.all_stages(),
            0x37 => total >= 0x32,
            0x38 => total >= 0x64,
            0x39 => total >= 0x96,
            0x3A => total >= 0xC8,
            0x3B => total >= 0xFA,
            // `un_80304470`.
            0x3C => every,
            0x3D => {
                let sum: i32 = (0..9).map(super::trophies::class_size).sum();
                sum == held_all
            }
            _ => false,
        }
    }

    /// `gm_80172898`: each special message `mask` takes that has come and the save hasn't
    /// announced, announced; the two trophies' messages; and the features they unlock set
    /// (`fn_8017280C`). How many were new.
    #[doc(alias = "gm_80172898")]
    #[doc(alias = "Toy_803048C0")]
    pub fn special_unlocks(&mut self, mask: u16) -> i32 {
        self.game.sync_unlocks();
        let mut count = 0;
        for i in 0..0x42 {
            if !self.message_noted(i) && self.message_due_masked(i, mask) && self.note_message(i) {
                count += 1;
            }
        }
        let flags = |r: &Self, t: usize| r.trophy_count(t);
        if flags(self, 0xE6) > 0 && !self.message_noted(0x3F) {
            self.note_message(0x3F);
        }
        if flags(self, 0xC9) > 0 && !self.message_noted(0x40) {
            self.note_message(0x40);
        }
        self.features_from_messages();
        count
    }

    /// `fn_8017280C`: the features the special messages unlock: the stages' random switch
    /// (opened whole when it goes), the sound test, All-Star and the score display.
    #[doc(alias = "fn_8017280C")]
    #[doc(alias = "gmMainLib_8015EE54")]
    #[doc(alias = "gmMainLib_8015EE68")]
    #[doc(alias = "gmMainLib_8015EE1C")]
    #[doc(alias = "gmMainLib_8015EE30")]
    #[doc(alias = "gmMainLib_8015EDE4")]
    #[doc(alias = "gmMainLib_8015EDF8")]
    #[doc(alias = "gmMainLib_8015EEA0")]
    #[doc(alias = "gmMainLib_8015EEB4")]
    pub(crate) fn features_from_messages(&mut self) {
        let noted = [0x18, 0x17, 0x16, 0x1B].map(|n| self.message_noted(n));
        let s = &mut self.game.game_data.card.save_data;
        if noted[0] {
            s.unlocked_features |= 2;
        } else {
            s.unlocked_features &= !2;
            self.game.game_data.card.save_data.prefs.stage_mask = u32::MAX;
        }
        let s = &mut self.game.game_data.card.save_data;
        if noted[1] {
            s.unlocked_features |= 1;
        } else {
            s.unlocked_features &= !1;
        }
        if noted[2] {
            s.unlocked_features |= 4;
        } else {
            s.unlocked_features &= !4;
        }
        if noted[3] {
            s.unlocked_features |= 8;
        } else {
            s.unlocked_features &= !8;
        }
        self.game.sync_unlocks();
    }

    /// `gm_801721EC`: whether a special message or a trophy waits for its notice; never with
    /// the unlock-all code at its answer ([`code::NO_NOTICE`]), its tests read only.
    pub(super) fn notice_waits(&self) -> bool {
        if self.game.unlock_code(code::NO_NOTICE) {
            return false;
        }
        let g = &self.game.game_data;
        let s = &g.card.save_data;
        let message =
            (0..0x42).any(|i| self.game.message_noted(i) && bit(&s.messages_pending, &[], i));
        let trophy =
            (0..super::trophies::TROPHY_COUNT as u32).any(|j| bit(&g.trophy_notices.flags, &[], j));
        message || trophy
    }

    /// `fn_8017279C(n, mask)` for any mask: the row of `lbl_803D6300` for message `n` whose
    /// mask `mask` matches answers with its function (none: no).
    pub(super) fn message_due_masked(&mut self, n: u32, mask: u16) -> bool {
        if mask == 0x100 {
            return self.message_due(n, mask);
        }
        let Some(&(_, m)) = MESSAGE_MASKS.iter().find(|&&(k, _)| u32::from(k) == n) else {
            return false;
        };
        if m & mask == 0 || matches!(n, 0x19 | 0x1A) {
            return false;
        }
        self.message_condition(n).unwrap_or(false)
    }

    /// `gm_80173754`: when a trophy or special message waits for its notice, the challenger
    /// approach's scene comes first (none for its fighter, the mode to go back to); whether
    /// it does.
    #[doc(alias = "gm_80173754")]
    #[doc(alias = "gm_801721EC")]
    #[doc(alias = "gmMainLib_8015D8D8")]
    #[doc(alias = "gmMainLib_8015DA1C")]
    pub fn challenger_check(&mut self, mode: GameMode, slot: u8) -> bool {
        if self.notice_waits() {
            self.game.gm.challenger = ChallengerData {
                human_ckind: CharacterKind::NONE,
                human_slot: slot,
                curr_mode: mode.id(),
                ..ChallengerData::default()
            };
            self.set_pending_game_mode(GameMode::ChallengerApproach);
            self.set_new_game_mode_pending();
            // The unlock-all code's answer is 0 with the scene set up all the same.
            return !self.game.unlock_code(code::NO_APPROACH);
        }
        false
    }
}

/// `lbl_803D6300`'s messages and masks (`0x42` ends it).
const MESSAGE_MASKS: [(u8, u16); 41] = [
    (0x16, 0xFFFF),
    (0x17, 0x0001),
    (0x18, 0xFFFF),
    (0x19, 0xFFFF),
    (0x1A, 0xFFFF),
    (0x1B, 0xFFFF),
    (0x1C, 0xFFFF),
    (0x1D, 0xFFFF),
    (0x1E, 0x0040),
    (0x1F, 0x0040),
    (0x20, 0x0040),
    (0x21, 0x0040),
    (0x22, 0x0040),
    (0x23, 0x0040),
    (0x24, 0x0010),
    (0x25, 0x0010),
    (0x26, 0x0080),
    (0x27, 0x0020),
    (0x28, 0x0020),
    (0x29, 0x0040),
    (0x2A, 0x0040),
    (0x2B, 0x0040),
    (0x2C, 0x0040),
    (0x2D, 0x0040),
    (0x2E, 0x0040),
    (0x2F, 0x0001),
    (0x30, 0x0001),
    (0x31, 0x0001),
    (0x32, 0x0001),
    (0x33, 0x0001),
    (0x34, 0x0001),
    (0x35, 0x0001),
    (0x36, 0x0001),
    (0x37, 0xFFFF),
    (0x38, 0xFFFF),
    (0x39, 0xFFFF),
    (0x3A, 0xFFFF),
    (0x3B, 0xFFFF),
    (0x3C, 0xFFFF),
    (0x3D, 0xFFFF),
    (0x41, 0x0010),
];

/// `ChallengerData` (`gm_1736.c`'s `challenger_data`): who meets the challenger and the
/// modes before and after.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, melee_derive::StateEq)]
pub struct ChallengerData {
    pub human_ckind: u8,
    pub human_color: u8,
    pub human_slot: u8,
    pub human_nametag: u8,
    pub cpu_ckind: u8,
    pub curr_mode: u8,
    pub prev_mode: u8,
    #[doc(alias("x8"))]
    pub unused: u16,
}

#[cfg(test)]
mod tests {
    use super::super::{UNLOCK_CODES, Unlocks, code};
    use crate::game::state::{Game, Ruleset};

    /// The general codes as the original's memory holds them: each of the 16 writes found at
    /// its address sets its bit, so a Slippi-ruleset trace's boot memory reads as all of them
    /// and a vanilla one as none.
    #[test]
    fn the_general_codes_read_from_memory() {
        let read = |patched: &[usize]| {
            Unlocks::from_memory(&|a| {
                UNLOCK_CODES
                    .iter()
                    .enumerate()
                    .find(|&(i, &(at, _))| at == a && patched.contains(&i))
                    .map_or(0x6000_0000, |(_, &(_, w))| w)
            })
            .codes
        };
        assert_eq!(read(&[]), 0);
        assert_eq!(read(&(0..16).collect::<Vec<_>>()), code::ALL);
        assert_eq!(read(&[3]), code::CHARACTER);
        assert_eq!(read(&[14]), code::SPECIAL_MESSAGES_OFF);
    }

    /// What the getters answer on a fresh save (nothing unlocked, nothing noted) under each
    /// ruleset: everything unlocked under Slippi's, the special messages counted as noted
    /// but the first, the inline copies of the getters left to the save.
    #[test]
    fn the_getters_follow_the_codes() {
        for ruleset in [Ruleset::Vanilla, Ruleset::Slippi] {
            let mut g = Game::default();
            if ruleset == Ruleset::Slippi {
                g.gm.unlocks.codes = code::ALL;
            }
            let slippi = ruleset == Ruleset::Slippi;
            assert_eq!(g.features(), if slippi { 0xF } else { 0 });
            assert_eq!(g.message_noted(0x1A), slippi);
            assert!(!g.message_noted(0));
            // Luigi.
            assert_eq!(g.gm.unlocks.ckind_unlocked(7), slippi);
            assert!(!g.gm.unlocks.ckind_unlocked_inline(7));
            assert_eq!(g.gm.unlocks.all_characters(), slippi);
            assert_eq!(g.gm.unlocks.all_stages(), slippi);
            assert_eq!(g.trophy_count(5), if slippi { 0x63 } else { 0 });
        }
    }

    /// `Unlocks::differs_from_slippi_vs` matches Slippi's all-unlocked set when every VS-match
    /// unlock getter answers the same as `Unlocks::slippi()` and flags any difference.
    #[test]
    fn differs_from_slippi_vs_checks_every_match_unlock() {
        use super::super::{LANG_JP, LANG_US, RECORD_CEREBI};
        assert!(!Unlocks::slippi().differs_from_slippi_vs());

        // A memory card with all 11 characters, all 11 stages, trophy 0x11A, US language, and
        // without all 27 Pokémon trophies matches Slippi Dolphin in VS matches.
        let matching = Unlocks {
            characters: 0x07FF,
            stages: 0x07FF,
            language: LANG_US,
            records: 0,
            trophy_11a: 1,
            codes: 0,
        };
        assert!(!matching.differs_from_slippi_vs());

        // Missing any character, missing any stage, missing trophy 0x11A, Japanese language, or
        // having all Pokémon trophies (enabling Celebi) all differ from Slippi Dolphin.
        assert!(
            Unlocks {
                characters: 0x07FE,
                ..matching
            }
            .differs_from_slippi_vs()
        );
        assert!(
            Unlocks {
                stages: 0x07FE,
                ..matching
            }
            .differs_from_slippi_vs()
        );
        assert!(
            Unlocks {
                trophy_11a: 0,
                ..matching
            }
            .differs_from_slippi_vs()
        );
        assert!(
            Unlocks {
                language: LANG_JP,
                ..matching
            }
            .differs_from_slippi_vs()
        );
        let all_pokemon = ((1u32 << 0x1C) - 1) & !(1u32 << RECORD_CEREBI);
        assert!(
            Unlocks {
                records: all_pokemon,
                ..matching
            }
            .differs_from_slippi_vs()
        );
    }
}
