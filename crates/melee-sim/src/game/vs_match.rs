//! A VS match as a whole: started from its settings and stepped a frame at a time with the
//! controllers, the way the VS scene runs it (`gm_801A4014`: the scene's setup, its entry
//! `gm_Scene_Vs_OnEnter`, then `gm_801A4D34`'s loop of engine ticks).
//!
//! The match calls into fighters, items, effects, the HUD and audio through
//! [`code::call`](super::code::call) and the scheduler's process table; until those ports fill
//! their arms in, a match stops at the first unported function it reaches, saying which.

use crate::game::gr::GrKind;
use crate::game::mirror::Narrow;
use crate::game::pl::player::PlayerKind;
use melee_data::archive::{Archive, ArchiveId, Archives};

use super::gm::{scene, vs, vs_mode};
use super::handles::CodeRef;
use super::hud;
use super::mirror::{Cx, Mem, Mirror};
use super::playback::{self, Playback};
use super::slippi::{self, CodeError};
use super::state::{Event, Game, Rules, Running};
use super::structs::StartMeleeData;
use super::ucf;
use crate::audio::clock::DiscSpeed;
use crate::audio::dsp::DspModel;
use crate::game::ft::CharacterKind;
use crate::game::ft::FighterKind;
use crate::game::gm::GameMode;
use crate::game::it::ItKind;
use crate::input::controller::{PadData, Requests};
use crate::input::pad::PadStatus;

/// What a match starts from.
#[derive(melee_derive::CloneFrom, Debug, melee_derive::StateEq)]
pub struct Settings {
    /// The match's rules and players (`StartMeleeData`): characters, costumes, ports, teams,
    /// stocks, timer, stage and the rest, as the character and stage selects leave them.
    pub start: StartMeleeData,
    /// The random seed when the match starts.
    pub seed: u32,
    /// The game mode the match runs in (`GameModeKind`): VS for an ordinary match.
    pub game_mode: u8,
    pub rules: Rules,
    /// Which DSP model the voices follow, which decides when sounds end and so the handles
    /// later sounds get: a recording keeps the one it was played with, as ssbm-rs's keep
    /// their sound flag.
    pub dsp: DspModel,
    /// How fast the disc reads, which decides when the music stream's reads land between
    /// audio frames and so which voices are free: a recording keeps the pace it was made at,
    /// as ssbm-rs's runs read at Slippi's fast disc speed unless told `DISC_RATE`, and the
    /// player reads at a drive's, as ssbm-rs's window does (`docs/engine.md`).
    pub disc: DiscSpeed,
    /// UCF's pad buffer as the match starts (with [`Rules::ucf`](super::state::Rules::ucf)).
    pub ucf: ucf::Pads,
    /// A Slippi replay drives the match through Slippi's playback codes
    /// ([`Match::step_replay`]).
    pub playback: bool,
    /// With `playback`, a live match built as playback builds a replay's, which the
    /// controllers drive ([`Settings::live`], [`Match::step_live_tick`]).
    pub live: bool,
    /// With `live`, the counters no scene resets as the console's menus leave them
    /// (`live::Counters`), which the match takes before its scene's entry, as Slippi Dolphin's
    /// live play carries them on; none starts them from playback's boot, as Slippi's playback
    /// does.
    pub counters: Option<super::live::Counters>,
    /// The addresses the original gives the match's fighters as it creates them, in creation
    /// order (`ft::Globals::address_seed`), where the frontend knows them: the oracle takes
    /// them from ssbm-rs's trace. Empty, the fighters' addresses are 0.
    pub fighter_addresses: Vec<u32>,
    /// How the scene's heap is laid out, for the allocator model (`hsd::heap`), which gives
    /// objects the addresses the original's allocators give them; none leaves it off.
    pub heap: Option<crate::hsd::heap::Layout>,
    /// What Slippi's playback codes allocate in the scene's heap for the replay's code list
    /// (`Playback/Core/RestoreGameInfo.asm`): the list, and the backup of the instructions
    /// its codes replace.
    pub playback_heap: Option<playback::CodeListHeap>,
    /// The game info response playback's first buffer holds until the first frame's read
    /// ([`ReplayStart::response`]); empty outside playback.
    pub playback_response: Vec<u8>,
    /// What the save data has unlocked, and whether the unlock-all codes run: the stage's
    /// music choice reads it (`gm_80164ABC`), and on some stages that decides whether it
    /// draws from the random seed (see engine.md). Slippi Dolphin runs the codes.
    pub unlocks: super::gm::Unlocks,
    /// Whether the match's start runs the boot's audio setup (`game::boot`) when what the
    /// boot leaves brought no audio timeline: the sound bank and the boot's banks loaded, and
    /// the timeline the audio frames run on. Without it the match runs without one: sounds
    /// start nothing and the match's bank loads go to the frontend as events.
    pub boot_audio: bool,
    /// Where the match's preload put the buffer Pokémon Stadium's transformation files load
    /// into (lbDvd's preload of entry 0x7D5): the preload cache, outside the simulation,
    /// places it; the stage keeps its address and its loads write there (a device command's
    /// destination). The oracle takes it from ssbm-rs's trace; else 0x80000000, as the
    /// other main-memory loads' destinations are.
    pub stadium_buffer: u32,
    /// Records the match as a Slippi replay (`game::record`), with what the recording reads
    /// from outside the match: presentation output, which changes nothing the match does.
    pub record: Option<super::record::Setup>,
    /// Under Slippi's rules, follow playback's camera beside the match's where it leaves it
    /// (`Game::follow_playback_camera`): the oracle's and the tests', never the player's.
    pub follow_playback_camera: bool,
}

/// What Slippi's playback hands the game at a replay's start (the Slippi EXI device's answer
/// to its game info request), from the replay's game start event.
#[derive(melee_derive::CloneFrom, Debug, melee_derive::StateEq)]
pub struct ReplayStart {
    /// The match's `StartMeleeData` as the replay recorded it (0x138 bytes), with the
    /// device's one change: a player who started the match as Sheik starts as Sheik.
    pub info: Vec<u8>,
    pub seed: u32,
    /// The players' nametags, eight characters each.
    pub nametags: [[u16; 8]; 4],
    /// The replay's code list as playback applies it: without the codes it leaves out, which
    /// leaves the codes that affect gameplay.
    pub codes: Vec<u8>,
    /// The device's whole answer to the game info request (`prepareGameInfo`: its code, the
    /// seed, the start data, the UCF toggles, the nametags, the PAL and Pokémon Stadium flags,
    /// the player names and the code list's length), which playback reads into its first
    /// buffer, where it stays until the first frame's read writes over it.
    pub response: Vec<u8>,
    /// The unlocks a melee-hd recording of a Vanilla match carries in its metadata, which
    /// melee-hd plays it with (`record::Setup::unlocks`); none for every other replay, which
    /// plays with Slippi's.
    pub unlocks: Option<super::gm::Unlocks>,
}

/// Whether the rules' item switch can spawn a Super Scope: items on (`it_8026D018`) with its
/// kind in the switch's mask, which the spawner, the containers and the Party Ball all follow.
fn scope_on(rules: &super::structs::StartMeleeRules) -> bool {
    rules.item_freq != -1 && rules.item_switch >> ItKind::SuperScope.id() & 1 != 0
}

/// A player in [`Settings::vs`].
#[derive(Clone, Copy, Debug, melee_derive::StateEq)]
pub struct Player {
    /// `CharacterKind`.
    pub character: u8,
    pub costume: u8,
    /// The controller port, 0 to 3.
    pub port: u8,
    /// `Gm_PKind`: human (0) or computer (1).
    pub kind: u8,
    pub cpu_level: u8,
    pub team: u8,
}

impl Settings {
    /// An ordinary VS match: stock (`stocks` above 0) or timed, with a time limit of
    /// `minutes` (0 for none), on `stage` (`StKind`), up to four players, and otherwise the VS
    /// menus' rules of a new save with the item switch off. [`Settings::vs_with`] takes any
    /// menu rules.
    pub fn vs(stage: u16, players: &[Player], stocks: u8, minutes: u8) -> Settings {
        Settings::vs_items(
            stage,
            players,
            stocks,
            minutes,
            &vs_mode::GamePrefs::items_off(),
        )
    }

    /// [`Settings::vs`] with the item frequency and switch of `prefs`
    /// ([`GamePrefs::items`](vs_mode::GamePrefs::items)), as the player's launcher starts a match.
    pub fn vs_items(
        stage: u16,
        players: &[Player],
        stocks: u8,
        minutes: u8,
        prefs: &vs_mode::GamePrefs,
    ) -> Settings {
        let rules = vs_mode::GameRules::vs(stocks, minutes);
        Settings::vs_with(stage, players, &rules, prefs)
    }

    /// A VS match as the VS mode starts it (`gmVsMelee_EnterVs`) from the menus' `rules` and
    /// `prefs`: the VS mode's start data with what the character select screen sets for each
    /// player (character, kind, costume, team and CPU level) and the stage select's stage.
    ///
    /// With a computer player or an Ice Climber among the players the allocator model is on,
    /// laid out as a console's VS match from the menus lays out the heap
    /// (`Layout::vanilla_vs`): a computer player's DI with no knockback, Nana's too, reads its
    /// `Fighter*`'s address, which the model gives (docs/engine.md, docs/player.md). So it is
    /// when the item switch can spawn a Super Scope: its one-shot charge takes the scope's GObj
    /// address for a level (docs/melee-bugs.md). Otherwise it stays off, which costs nothing.
    pub fn vs_with(
        stage: u16,
        players: &[Player],
        rules: &vs_mode::GameRules,
        prefs: &vs_mode::GamePrefs,
    ) -> Settings {
        Settings::vs_special(stage, players, rules, prefs, None)
    }

    /// [`Settings::vs_with`] in a Special Melee mode (`special`), as that mode's VS entry
    /// starts the match ([`vs_mode::Special::enter_vs`]), in the mode's game mode; none is VS
    /// mode's.
    pub fn vs_special(
        stage: u16,
        players: &[Player],
        rules: &vs_mode::GameRules,
        prefs: &vs_mode::GamePrefs,
        special: Option<vs_mode::Special>,
    ) -> Settings {
        assert!(players.len() <= 4, "a VS match has up to four players");
        let mut vs = vs_mode::start_defaults();
        vs.rules.stkind = Narrow::from_raw(stage);
        // What the character select leaves in the four ports' blocks as it sets up its coins
        // and doors on its first entry: a port with no character on the screen takes `0x1A`
        // (`CharacterKind::PLAYABLE`), and every port's computer level is at least 1 (docs/oracle.md,
        // the shortcut's check against the menus' match).
        for d in &mut vs.players[..4] {
            d.ckind = CharacterKind::MasterHand.into();
            d.cpu_level = d.cpu_level.max(1);
        }
        for p in players {
            let d = &mut vs.players[usize::from(p.port)];
            d.ckind = Narrow::from_raw(p.character as i8);
            d.slot_type = Narrow::from_raw(p.kind);
            d.color = p.costume;
            d.team = p.team;
            d.cpu_level = p.cpu_level.max(1);
        }
        let start = match special {
            Some(m) => m.enter_vs(&mut vs, rules, prefs),
            None => vs_mode::enter_vs(&mut vs, rules, prefs),
        };
        let heap = players
            .iter()
            .any(|p| p.kind == PlayerKind::Cpu || p.character == CharacterKind::IceClimbers)
            || scope_on(&start.rules);
        Settings {
            start,
            seed: 0,
            game_mode: special
                .map_or(GameMode::Vs, vs_mode::Special::game_mode)
                .id(),
            rules: Rules::default(),
            // A player hears the match: the voices play through their samples, and the music
            // needs a drive's pace to keep playing.
            dsp: DspModel::Samples,
            disc: DiscSpeed::Drive,
            ucf: ucf::Pads::default(),
            playback: false,
            live: false,
            counters: None,
            fighter_addresses: Vec::new(),
            heap: heap.then(crate::hsd::heap::Layout::vanilla_vs),
            playback_heap: None,
            playback_response: Vec::new(),
            unlocks: super::gm::Unlocks::slippi(),
            boot_audio: true,
            stadium_buffer: super::ft::data::MAIN_MEMORY,
            record: None,
            follow_playback_camera: false,
        }
    }

    /// A replay's match as Slippi's playback codes set it up (`fn_8016E730+0x18`): the
    /// replay's `StartMeleeData` with its callbacks cleared (the codes zero 0x40 to 0x5C) and
    /// the empty nametags of its human players dropped, its seed, and the rules its code list
    /// makes; Slippi's unlocks, or the ones a melee-hd recording of a Vanilla match carries. The replay's UCF toggles, PAL and Pokémon Stadium flags and player names go to
    /// places only codes these rules don't include read, and the HUD. A replay of a modified
    /// game, whose character or stage kinds are past the retail game's, is refused by name
    /// ([`CodeError::ModdedCharacter`], [`CodeError::ModdedStage`]) before anything reads them.
    pub fn from_replay(r: &ReplayStart) -> Result<Settings, CodeError> {
        let mut info = r.info.clone();
        normalize_replay_info(&mut info, &r.nametags);
        let codes = slippi::parse_codes(&r.codes);
        let mut s = Settings::from_game_info(&info, r.seed);
        retail_kinds(&s.start)?;
        // Playback boots into the debug VS mode, whose scene runs the match.
        s.game_mode = GameMode::DebugVs.id();
        s.rules = Rules::from_codes(&codes)?;
        // Marth's trail colors read his costume a fixed distance before his attribute block,
        // wherever the heap put it (`game::player_codes`): a match with Marth is refused.
        if s.rules.marth_trail()
            && s.start
                .players
                .iter()
                .any(|p| p.slot_type != PlayerKind::None && p.ckind == CharacterKind::Mars)
        {
            return Err(CodeError::Unknown {
                kind: 0xC2,
                addr: 0x8013_6510,
            });
        }
        s.ucf = ucf::Pads::from_codes(&codes).unwrap_or_default();
        if s.ucf.0.iter().any(|p| p.index > 3) {
            return Err(CodeError::Changed {
                addr: slippi::UCF_PAD_BUFFER,
            });
        }
        s.playback = true;
        // The allocator model as the rules choose (`docs/refactor.md`, task 6).
        s.heap = Settings::playback_needs_model(&s.rules, &s.start)
            .then(crate::hsd::heap::Layout::slippi_playback);
        s.playback_heap =
            Some(playback::CodeListHeap::try_of(&r.codes).ok_or(CodeError::Changed { addr: 0 })?);
        s.playback_response = r.response.clone();
        if let Some(u) = r.unlocks {
            s.unlocks = u;
        }
        Ok(s)
    }

    /// Permissive version of [`Settings::from_replay`] for interactive player playback: still
    /// refuses structural incompatibilities (`retail_kinds`: modded characters/stages, invalid
    /// ports/teams/spawns, unsupported CPU kinds), while allowing unrecognized or modified Gecko
    /// codes to play with warnings returned so the UI can notify the user.
    pub fn from_replay_permissive(
        r: &ReplayStart,
    ) -> Result<(Settings, Vec<CodeError>), CodeError> {
        let mut info = r.info.clone();
        normalize_replay_info(&mut info, &r.nametags);
        let codes = slippi::parse_codes(&r.codes);
        let mut s = Settings::from_game_info(&info, r.seed);
        retail_kinds(&s.start)?;
        s.game_mode = GameMode::DebugVs.id();
        let (rules, ucf, mut warnings) = Rules::from_codes_permissive_with_ucf(&codes);
        s.rules = rules;
        if s.rules.marth_trail()
            && s.start
                .players
                .iter()
                .any(|p| p.slot_type != PlayerKind::None && p.ckind == CharacterKind::Mars)
        {
            let w = CodeError::Unknown {
                kind: 0xC2,
                addr: 0x8013_6510,
            };
            if !warnings.contains(&w) {
                warnings.push(w);
            }
        }
        let ucf = ucf.unwrap_or_default();
        if ucf.0.iter().any(|p| p.index > 3) {
            let w = CodeError::Changed {
                addr: slippi::UCF_PAD_BUFFER,
            };
            if !warnings.contains(&w) {
                warnings.push(w);
            }
            s.ucf = ucf::Pads::default();
        } else {
            s.ucf = ucf;
        }
        s.playback = true;
        s.heap = Settings::playback_needs_model(&s.rules, &s.start)
            .then(crate::hsd::heap::Layout::slippi_playback);
        s.playback_heap = match playback::CodeListHeap::try_of(&r.codes) {
            Some(h) => Some(h),
            None => {
                let w = CodeError::Changed { addr: 0 };
                if !warnings.contains(&w) {
                    warnings.push(w);
                }
                None
            }
        };
        s.playback_response = r.response.clone();
        if let Some(u) = r.unlocks {
            s.unlocks = u;
        }
        Ok((s, warnings))
    }

    /// A live match of the Slippi ruleset (design call 3 of `docs/slippi-ruleset.md`): built
    /// from the game start its recording will hold (`record::live_start`) exactly as
    /// [`Settings::from_replay`] builds a replay's, so it starts in the state playback gives
    /// its recording (playback's heap and GObjs, the code list's buffers, the boot from
    /// Slippi's playback scene), and the controllers' polls drive it
    /// ([`Match::step_live_tick`]). The disc reads at Slippi's fast speed unless `disc` says
    /// otherwise (a session's match reads at the session's pace).
    ///
    /// The allocator model is off, as in a replay's playback under the same rules (design call
    /// 8 of `docs/slippi-ruleset.md`, [`Settings::playback_needs_model`]): under Slippi's rules
    /// nothing in a match reads a heap address but the Super Scope's one-shot charge, which
    /// takes its stand-in (`sscope::ADDRESS_STAND_IN`), and Samus's grapple swing, whose match
    /// runs with the model, laid out as playback's heap; anything else that reaches the model
    /// stops by name (`hsd::heap::with`). The oracle, which compares the match's addresses
    /// with the console's, turns it on in every live match ([`Settings::keep_model`],
    /// `session::Session::live_model`).
    pub fn live(r: &ReplayStart) -> Result<Settings, CodeError> {
        let mut s = Settings::from_replay(r)?;
        s.live = true;
        Ok(s)
    }

    /// [`Settings::live`] with Slippi's Frozen Pokémon Stadium toggle set explicitly (used by
    /// downstream Slippi online clients whose negotiated match settings specify `frozen_ps`).
    pub fn live_online(r: &ReplayStart, frozen_ps: bool) -> Result<Settings, CodeError> {
        let mut s = Settings::live(r)?;
        s.rules = s.rules.with_stadium_frozen(frozen_ps);
        Ok(s)
    }

    /// Whether a match built as Slippi's playback builds one (a replay's, a live match) with
    /// start data `d` runs with the allocator model, laid out as playback's heap: as `rules`
    /// choose ([`Rules::playback_runs_model`]). Under Vanilla's modelling (Vanilla's rules,
    /// 3.16's and 3.14's) always. Under Slippi 3.19's only when any of its players, human or
    /// computer, is Samus (Sarah, 2026-11-18: "Yes, model on"): her grapple beam's swing takes
    /// its grabbed-victim-only bit from her `ThrowN` joint's address
    /// (`samusgrapple::SwingSlot::SavedR31`), which only the model gives, laid out as
    /// playback's heap is, as Slippi Dolphin's playback and live play have it; without the
    /// model the read stops by name (`SwingSlot::Unmodeled`).
    pub fn playback_needs_model(rules: &Rules, d: &StartMeleeData) -> bool {
        rules.playback_runs_model(
            d.players
                .iter()
                .any(|p| p.slot_type != PlayerKind::None && p.ckind == CharacterKind::Samus),
        )
    }

    /// The allocator model on, laid out as playback's heap, in a match built as Slippi's
    /// playback builds one, whatever its rules choose: for the tools that compare the match's
    /// addresses and the heap with the original's (the oracle's `diff`, `record` and
    /// `session`), where an address the model gives is compared, not read by gameplay.
    pub fn keep_model(&mut self) {
        if self.playback {
            self.heap = Some(crate::hsd::heap::Layout::slippi_playback());
        }
    }

    /// The settings a Slippi replay's game start records: its game info block (the match's
    /// `StartMeleeData` as the game held it, 0x138 bytes) and random seed. A replay doesn't
    /// say how its sound played; this takes the sample-accurate model, as Slippi Dolphin
    /// recorded it and ssbm-rs plays replays unless told `AX=0`, so the two compare.
    /// [`DspModel::Silent`] stays available by setting `dsp`. The disc reads at Slippi's fast
    /// disc speed, as ssbm-rs's traces of replays and Slippi Dolphin's playback do (its
    /// `GALE01r2.ini`'s `FastDiscSpeed`); a drive's pace is `disc`.
    pub fn from_game_info(info: &[u8], seed: u32) -> Settings {
        assert_eq!(
            info.len(),
            StartMeleeData::SIZE as usize,
            "a game info block"
        );
        let mem = Mem {
            bytes: info,
            base: 0,
        };
        let start = StartMeleeData::import(&mem, 0, &mut NoPointers);
        Settings {
            start,
            seed,
            game_mode: GameMode::Vs.id(),
            rules: Rules::default(),
            ucf: ucf::Pads::default(),
            playback: false,
            live: false,
            counters: None,
            dsp: DspModel::Samples,
            disc: DiscSpeed::Fast,
            fighter_addresses: Vec::new(),
            heap: None,
            playback_heap: None,
            playback_response: Vec::new(),
            unlocks: super::gm::Unlocks::slippi(),
            boot_audio: true,
            stadium_buffer: super::ft::data::MAIN_MEMORY,
            record: None,
            follow_playback_camera: false,
        }
    }
}

/// Applies Slippi playback's `RestoreGameInfo` preprocessing (`fn_8016E730+0x18`): zeroes the
/// callback table (`0x40..0x5C`) and resets any human slot whose replay nametag string is empty
/// (`tag[0] >> 8 == 0`) to `0x78` (`NO_NAMETAG`). Shared by [`Settings::from_replay`] and the
/// Recordings browser so both apply the same game-start checks (`retail_kinds`).
pub fn normalize_replay_info(info: &mut [u8], nametags: &[[u16; 8]; 4]) {
    if info.len() < StartMeleeData::SIZE as usize {
        return;
    }
    info[0x40..0x5C].fill(0);
    for (i, tag) in nametags.iter().enumerate() {
        let p = 0x60 + 0x24 * i;
        if info[p + 1] == 0 && info[p + 10] != 0x78 && tag[0] >> 8 == 0 {
            info[p + 10] = 0x78;
        }
    }
}

/// A replay's character and stage kinds, refused when they are past the retail game's: a
/// replay recorded on a modified build (an extended roster or stages), which Slippi Dolphin
/// plays only on that build. Playback's start reads them unchecked (the playback scene's
/// bank of each slot's character, `lb::audio::character_slot`; the stage's ground kind,
/// `lb::audio::ground_kind`), as the match after it does; on the retail game the tables they
/// index end before them. Every slot is checked, as the playback scene reads every slot's
/// kind but the none (33), which only an empty slot (slot type 3) holds. The player's
/// Recordings tab marks such a replay unplayable by the same rule, from its game start.
pub fn retail_kinds(start: &StartMeleeData) -> Result<(), CodeError> {
    let teams = start.rules.is_teams != 0;
    for (slot, p) in start.players.iter().enumerate() {
        let kind = p.ckind.raw() as u8;
        if kind > CharacterKind::NONE
            || (kind == CharacterKind::NONE && p.slot_type != PlayerKind::None)
            || (slot >= 4 && p.slot_type != PlayerKind::None)
        {
            return Err(CodeError::ModdedCharacter {
                slot: slot as u8,
                kind,
            });
        }
        if p.slot_type != PlayerKind::None {
            if p.slot > 4 {
                return Err(CodeError::InvalidPort {
                    slot: slot as u8,
                    port: p.slot,
                });
            }
            if teams && p.team >= 3 {
                return Err(CodeError::InvalidTeam {
                    slot: slot as u8,
                    team: p.team,
                });
            }
            if !(-1..=4).contains(&p.spawn_pos) {
                return Err(CodeError::InvalidSpawn {
                    slot: slot as u8,
                    spawn: p.spawn_pos,
                });
            }
            if p.slot_type == PlayerKind::Human
                && usize::from(p.nametag) > super::gm::main_lib::NAMETAG_COUNT
            {
                return Err(CodeError::InvalidNametag {
                    slot: slot as u8,
                    nametag: p.nametag,
                });
            }
            if p.slot_type == PlayerKind::Cpu && p.cpu_kind.get() == super::ft::CpuKind::Unused26 {
                return Err(CodeError::UnsupportedCpuKind {
                    slot: slot as u8,
                    kind: p.cpu_kind.raw(),
                });
            }
        }
    }
    let stage = start.rules.stkind;
    if usize::from(stage.raw()) >= crate::lb::audio::STAGE_KINDS {
        return Err(CodeError::ModdedStage {
            kind: (stage).raw(),
        });
    }
    let grkind = GrKind::from_raw(crate::lb::audio::ground_kind(i32::from(stage.raw())) as i32);
    if grkind == GrKind::Dummy || super::gr::registry::try_stage(grkind).is_none() {
        return Err(CodeError::UnsupportedStage {
            kind: (stage).raw(),
        });
    }
    Ok(())
}

/// The rules hold no pointers that a replay can carry; any there are dropped.
struct NoPointers;

impl Cx for NoPointers {
    fn import_handle(&mut self, _: &'static str, _: u32) -> Option<u32> {
        None
    }
    fn import_data(&mut self, _: u32) -> Option<melee_data::archive::DataRef> {
        None
    }
    fn compare_handle(&mut self, _: &str, _: &'static str, _: Option<u32>, _: u32) {}
    fn compare_data(&mut self, _: &str, _: Option<melee_data::archive::DataRef>, _: u32) {}
    fn mismatch(&mut self, _: &str, _: String, _: String) {}
}

/// What a frame hands the frontend.
#[derive(melee_derive::CloneFrom, Debug, Default, PartialEq, melee_derive::StateEq)]
pub struct Frame {
    /// Sounds and the like, in the order the tick asked for them.
    pub events: Vec<Event>,
    /// What the pad library asks of the hardware (resets, rumble motors).
    pub pads: Requests,
    /// The scene asked to end: the match is over and its results would follow.
    pub ended: bool,
    /// The display pass's draw commands, for the presentation layer.
    pub draws: Vec<crate::hsd::display::Draw>,
}

/// A disc file as the frontend reads it: its entry number in the disc's file table and its
/// bytes.
pub struct DiscFile {
    pub entrynum: i32,
    pub bytes: Vec<u8>,
}

/// A running VS match: the game's state and the archives it has loaded.
#[derive(melee_derive::CloneFrom, Debug)]
pub struct Match {
    /// Boxed: a match moved or copied (a prediction's copy, a test's match) leaves no copy
    /// of the game in the frames it passes through, where a test thread's 2 MiB stack can't
    /// hold the few that would gather.
    pub game: Box<Game>,
    pub data: Archives,
    /// The archives the match's start loaded, by file name (an animation's as
    /// `FILE@OFFSET`), for tools that find them in the original's memory.
    pub files: Vec<(String, ArchiveId)>,
    /// The `gekko_fp` semantic mode captured when this match started or resumed, re-established
    /// around every step and render so cross-thread or interleaved runs stay deterministic.
    fp_mode: gekko_fp::FpMode,
}

/// Temporarily sets the thread-local `gekko_fp` mode for a `Match` or `Session` operation and
/// restores the caller's prior mode on drop (including across panics). `!Send` because it owns
/// thread-local state on the thread that created it.
pub struct FpModeGuard {
    prev: gekko_fp::FpMode,
    _not_send: std::marker::PhantomData<*const ()>,
}

impl FpModeGuard {
    pub fn enter(mode: gekko_fp::FpMode) -> Self {
        let prev = gekko_fp::fp_mode();
        if prev != mode {
            gekko_fp::set_fp_mode(mode);
        }
        Self {
            prev,
            _not_send: std::marker::PhantomData,
        }
    }
}

impl Drop for FpModeGuard {
    fn drop(&mut self) {
        if gekko_fp::fp_mode() != self.prev {
            gekko_fp::set_fp_mode(self.prev);
        }
    }
}

// The game stays boxed: a match is moved and copied on test threads' stacks.
const _: () = assert!(std::mem::size_of::<Match>() <= 1024);

// A ceiling on the game itself, 320.5 KiB today (328,232 bytes): a copy of it still lands in a
// frame wherever a `Game` is built, unboxed or moved, and test threads have 2 MiB. It grew from
// 121 KB to 325 KB between 2026-10-09 and 2026-11-05 (the menus and 1P modes; the largest step,
// the Event Match and staff roll state, 26 KB) and 3 KB in the twelve days since. 352 KiB fits
// one more step that size, not two.
const _: () = assert!(
    std::mem::size_of::<Game>() <= 352 << 10,
    "Game outgrew its ceiling (docs/engine.md, the object state): box the new part (a large \
     array or struct behind a Box, as Match boxes the game) or, if it must be inline, raise \
     the ceiling knowingly after checking the tests on 2 MiB threads still fit"
);

/// Already-loaded immutable archives from a menus' session (`Session::hand_off`), so a live
/// match shares them (`Archives::share`) instead of re-reading and re-parsing the same disc files.
pub(crate) struct Reuse<'a> {
    pub data: &'a Archives,
    pub game: &'a Game,
    /// True when the live match does not run the heap image model, so trailing padding bytes past
    /// a file's end (`Archive::parse_in`) are never read and any cached DAT archive can be shared.
    pub skip_tail_check: bool,
}

pub(crate) type EntrynumLookup<'a> = &'a mut dyn FnMut(&str) -> Option<i32>;

impl Reuse<'_> {
    fn entry(&self, name: &str) -> Option<(i32, u32)> {
        self.game
            .ft
            .data
            .files
            .entries
            .iter()
            .find(|e| e.0 == name)
            .map(|e| (e.1, e.2))
    }

    fn archive(&self, name: &str) -> Option<(i32, u32, ArchiveId)> {
        let (entrynum, len) = self.entry(name)?;
        if !self.skip_tail_check && !len.is_multiple_of(32) {
            return None;
        }
        let id = self
            .game
            .ft
            .data
            .files
            .archives
            .iter()
            .find(|a| a.0 == name)?
            .1;
        Some((entrynum, len, id))
    }

    fn anim_file(&self, name: &str) -> Option<(i32, u32, &super::ft::AnimFile)> {
        let (entrynum, len) = self.entry(name)?;
        let anim = &self
            .game
            .ft
            .data
            .files
            .anim_files
            .iter()
            .find(|a| a.0 == name)?
            .1;
        Some((entrynum, len, anim))
    }
}

impl Match {
    /// Starts a match: the boot's pad and frame-clock setup, the VS scene's setup
    /// (`gm_801A4BD4`) and entry (`gm_Scene_Vs_OnEnter`), loading the files the match's own
    /// code loads and its fighters need with `load` (a disc file's bytes, by name). The scene
    /// loop is then ready for [`Match::step`].
    pub fn start(settings: &Settings, load: &mut dyn FnMut(&str) -> DiscFile) -> Match {
        Match::start_from(settings, load, &mut |_, _| {})
    }

    /// [`Match::start`] with `boot` setting what the boot and the menus leave before the
    /// match's scene starts (the oracle seeds it from ssbm-rs's trace until the boot and the
    /// menus are ported): it runs on the new state, before anything of the scene's, and may
    /// add the archives the boot loaded.
    pub fn start_from(
        settings: &Settings,
        load: &mut dyn FnMut(&str) -> DiscFile,
        boot: &mut dyn FnMut(&mut Game, &mut Archives),
    ) -> Match {
        Match::start_with(settings, load, boot, None, None)
    }

    /// [`Match::start`] reusing already-loaded immutable archives from a menus' session
    /// (`Session::hand_off`), falling back to `load` for any file not already loaded.
    pub(crate) fn start_reusing(
        settings: &Settings,
        load: &mut dyn FnMut(&str) -> DiscFile,
        entrynum: &mut dyn FnMut(&str) -> Option<i32>,
        reuse: &Reuse<'_>,
    ) -> Match {
        Match::start_reusing_from(settings, load, entrynum, reuse, &mut |_, _| {})
    }

    /// [`Match::start_reusing`] with a `boot` hook run on the fresh [`Game`] before audio boot
    /// and scene entry (used by `Session::start_online_match` to turn on [`MixLog`] before ARAM
    /// sound bank uploads run).
    pub(crate) fn start_reusing_from(
        settings: &Settings,
        load: &mut dyn FnMut(&str) -> DiscFile,
        entrynum: &mut dyn FnMut(&str) -> Option<i32>,
        reuse: &Reuse<'_>,
        boot: &mut dyn FnMut(&mut Game, &mut Archives),
    ) -> Match {
        Match::start_with(settings, load, boot, Some(reuse), Some(entrynum))
    }

    fn start_with(
        settings: &Settings,
        load: &mut dyn FnMut(&str) -> DiscFile,
        boot: &mut dyn FnMut(&mut Game, &mut Archives),
        reuse: Option<&Reuse<'_>>,
        mut entrynum: Option<EntrynumLookup<'_>>,
    ) -> Match {
        let mut game = Box::<Game>::default();
        game.game_mode = settings.game_mode;
        game.rules = settings.rules.clone();
        game.follow_playback_camera = settings.follow_playback_camera;
        game.pacing = crate::lb::pacing::Pacing::new();
        // The stage's code reads the same game mode (`gm_GetCurrentGameMode`).
        game.gr.set_game_mode(settings.game_mode);
        game.objs.rng.seed = settings.seed;
        game.ucf = settings.ucf;
        game.recorder = settings
            .record
            .clone()
            .map(|s| Box::new(super::record::Recorder::new(s)));
        if settings.playback {
            game.playback = Some(Playback {
                start_seed: settings.seed,
                code_list_heap: settings.playback_heap,
                frame: playback::Frame::response(&settings.playback_response),
                live: settings.live,
                ..Playback::default()
            });
            // A live match's pad library is the console's.
            game.pads.playback = !settings.live;
            // Playback reaches the match's scene from Slippi's playback scene (`game::boot`),
            // which runs one tick, its game clock due, and ends: the scene loop's counts it
            // leaves (`gm_80479D58`, as every trace of ssbm-rs's playback has them at the boot
            // state) last until the loop's setup clears them, after the scene's entry. The
            // sound log takes their game ticks for the frame of a sound the entry starts (Big
            // Blue's first cars' engines): 1, past the last frame logged, the current slot.
            game.scene.ticks = 1;
            game.scene.game_ticks = 1;
            game.scene.ending = 1;
        }
        game.ft.address_seed = settings.fighter_addresses.iter().copied().collect();
        game.gm.unlocks = settings.unlocks;
        game.gr.set_stadium_buffer(settings.stadium_buffer);
        // `main` turns the items' own spawning on (`db_EnableItemSpawns`; `gmMain_804D6594`
        // is false on a retail disc).
        game.it.db_menu.ItemSpawnsEnabled = 1;
        let mut data = Archives::default();
        boot(&mut game, &mut data);
        // Before the boot's audio setup reads the disc, and over a seeded boot state's.
        game.audio.disc = settings.disc;
        let ran_boot = settings.boot_audio && game.audio.clock.is_none();
        if ran_boot {
            let has_entrynum = entrynum.is_some();
            let mut lookup = |p: &str| entrynum.as_deref_mut().and_then(|f| f(p));
            super::boot::boot_with(
                &mut game,
                &mut data,
                settings,
                load,
                reuse,
                has_entrynum.then_some(&mut lookup as &mut dyn FnMut(&str) -> Option<i32>),
            );
        }
        // After the boot's state, which may bring its own audio library.
        game.audio.dsp = settings.dsp;
        if game.audio.clock.is_some() && !ran_boot {
            // The sound banks the match's bank choice may load, for the device command queue
            // to read (boot_with already loaded them when `ran_boot`).
            for slot in super::boot::match_ssm_slots(&settings.start) {
                let name = crate::lb::audio::SSM_NAMES[slot];
                let path = format!("audio/us/{name}");
                if let (Some(r), Some(lookup)) = (reuse, entrynum.as_deref_mut())
                    && let Some(e) = lookup(&path)
                    && let Some(&(_, id)) = r.game.audio.devcom.files.iter().find(|f| f.0 == e)
                {
                    if !game.audio.devcom.files.iter().any(|f| f.0 == e) {
                        let shared = data.share(r.data, id);
                        game.audio.devcom.files.push((e, shared));
                    }
                    continue;
                }
                let file = load(&path);
                if !game.audio.devcom.files.iter().any(|f| f.0 == file.entrynum) {
                    let id = data.add(Archive::raw(&file.bytes));
                    game.audio.devcom.files.push((file.entrynum, id));
                }
            }
        }
        let reuse_ref = reuse;
        // `lb_80014534`: the rumble scripts, then the match's own files in the order its
        // setup loads them, each with its disc entry for the loads the audio timeline times.
        let entries = &mut game.ft.data.files.entries;
        let mut add_archive = |data: &mut Archives, name: &str| -> ArchiveId {
            let clean = name.trim_start_matches('/');
            if let Some(r) = reuse_ref
                && let Some((entrynum, len, id)) = r.archive(clean)
            {
                entries.push((name.to_owned(), entrynum, len));
                return data.share(r.data, id);
            }
            let file = load(name);
            entries.push((name.to_owned(), file.entrynum, file.bytes.len() as u32));
            let a = Archive::parse(&file.bytes).unwrap_or_else(|e| panic!("{name}: {e:?}"));
            data.add(a)
        };
        let rumble = add_archive(&mut data, "LbRb.dat");
        let table = data.get(rumble).public("lbRumbleData");
        let files = vs::MatchArchives {
            // `lbRefract_800222A4`'s refraction table.
            lb_rf: add_archive(&mut data, "LbRf.dat"),
            pdpm: add_archive(&mut data, "PdPm.dat"),
            gm_pause: add_archive(&mut data, "GmPause.usd"),
            // `ifAll_802F390C`'s: `IfAll`, the names' font, the coin counter.
            hud: hud::all::HudArchives {
                if_all: add_archive(&mut data, "IfAll.usd"),
                sd_intro: add_archive(&mut data, "SdIntro.dat"),
                if_coget: add_archive(&mut data, "IfCoGet.dat"),
            },
            // `lbBgFlash_Init`'s.
            lb_bf: add_archive(&mut data, "LbBf.dat"),
            // `Item_80266F70`'s.
            it_co: add_archive(&mut data, "ItCo.usd"),
            // `Stage_802251E8`'s stage archive.
            stage: {
                let grkind =
                    crate::lb::audio::ground_kind(i32::from(settings.start.rules.stkind.raw()));
                super::gr::registry::stage(GrKind::from_raw(grkind as i32))
                    .data
                    .file
                    .map(|name| add_archive(&mut data, name))
            },
        };
        // Pokémon Stadium's transformation files, which it loads during the match: disc data
        // the frontend loads with the match's archives, as the fighters' files are.
        let stadium_files: Vec<(&str, ArchiveId)> = if super::gr::registry::stage(GrKind::from_raw(
            crate::lb::audio::ground_kind(i32::from(settings.start.rules.stkind.raw())) as i32,
        ))
        .kind
            == super::gr::GrKind::PStadium
        {
            super::gr::pokemon_stadium::FILES
                .iter()
                .map(|&name| (name, add_archive(&mut data, name)))
                .collect()
        } else {
            Vec::new()
        };
        for (i, &(_, id)) in stadium_files.iter().enumerate() {
            game.gr.set_stadium_file(i, id);
        }
        // The trophies' data the stage load reads in (`Toy_803124BC`), for its disc load's
        // timing.
        if let Some((entrynum, len)) = reuse_ref.and_then(|r| r.entry(super::gm::TROPHY_DATA_FILE))
        {
            entries.push((super::gm::TROPHY_DATA_FILE.to_owned(), entrynum, len));
        } else {
            let ty = load(super::gm::TROPHY_DATA_FILE);
            entries.push((
                super::gm::TROPHY_DATA_FILE.to_owned(),
                ty.entrynum,
                ty.bytes.len() as u32,
            ));
        }
        load_fighter_files_with(&mut game, &mut data, &settings.start, load, None, reuse_ref);
        // The common and menu effect files (`EfCoData.dat`, `EfMnData.dat`): the scene preloads
        // those and the match's setup registers them (`efAsync_LoadSync(0)` and `(0x1F)`); each
        // participating fighter's and Kirby copy's effect file was loaded above.
        for i in [0usize, 0x1F] {
            if let Some((name, _)) = super::ef::FILES[i]
                && game.ef.files[i].is_none()
            {
                if let Some(r) = reuse_ref
                    && let Some((entrynum, len, id)) = r.archive(name)
                {
                    game.ef.files[i] = Some(data.share(r.data, id));
                    if !game.ft.data.files.entries.iter().any(|e| e.0 == name) {
                        game.ft
                            .data
                            .files
                            .entries
                            .push((name.to_owned(), entrynum, len));
                    }
                    continue;
                }
                let file = load(name);
                let a = Archive::parse(&file.bytes).unwrap_or_else(|e| panic!("{name}: {e:?}"));
                game.ef.files[i] = Some(data.add(a));
                if !game.ft.data.files.entries.iter().any(|e| e.0 == name) {
                    game.ft.data.files.entries.push((
                        name.to_owned(),
                        file.entrynum,
                        file.bytes.len() as u32,
                    ));
                }
            }
        }
        if settings.heap.is_some_and(|l| l.from_menus) {
            let (files, buffers) = preloaded_files(&settings.start, true);
            *game.ft.data.files.preloaded = files;
            *game.ft.data.files.preloaded_buffers = buffers;
        }
        let mut names: Vec<(String, ArchiveId)> = [
            ("LbRb.dat", rumble),
            ("LbRf.dat", files.lb_rf),
            ("PdPm.dat", files.pdpm),
            ("GmPause.usd", files.gm_pause),
            ("IfAll.usd", files.hud.if_all),
            ("SdIntro.dat", files.hud.sd_intro),
            ("IfCoGet.dat", files.hud.if_coget),
            ("LbBf.dat", files.lb_bf),
            ("ItCo.usd", files.it_co),
        ]
        .into_iter()
        .map(|(n, id)| (n.to_owned(), id))
        .collect();
        let grkind = crate::lb::audio::ground_kind(i32::from(settings.start.rules.stkind.raw()));
        if let (Some(name), Some(id)) = (
            super::gr::registry::stage(GrKind::from_raw(grkind as i32))
                .data
                .file,
            files.stage,
        ) {
            // The stage table's paths start at the disc's root.
            names.push((name.trim_start_matches('/').to_owned(), id));
        }
        names.extend(stadium_files.iter().map(|&(n, id)| (n.to_owned(), id)));
        let ft_files = &game.ft.data.files;
        names.extend(ft_files.archives.iter().cloned());
        for (name, file) in &ft_files.anim_files {
            names.extend(
                file.anims
                    .iter()
                    .map(|&(off, id)| (format!("{name}@{off:#x}"), id)),
            );
        }
        for (f, id) in super::ef::FILES.iter().zip(&game.ef.files) {
            if let (Some((name, _)), Some(id)) = (f, id)
                && !names.iter().any(|(n, _)| n == *name)
            {
                names.push(((*name).to_owned(), *id));
            }
        }
        let mut m = Match {
            game,
            data,
            files: names,
            fp_mode: gekko_fp::fp_mode(),
        };
        m.game.rumble_data = table.map(|offset| melee_data::archive::DataRef {
            archive: rumble,
            offset,
        });
        if let Some(c) = &settings.counters {
            c.put(&mut m.game);
        }
        // The match models memory where its settings start the model, or its rules model it.
        let models = settings.heap.is_some() || m.game.models_memory();
        let lent = crate::hsd::heap::Lent::take(&mut m.game.objs.heap, models);
        let mut r = m.running();
        // The boot's last scene ends (its tick's end is where the boot state was taken), then
        // the VS mode's step before the match's scene (`gmVsMelee_EnterVs`, which a replay's
        // playback takes too): the announcer's bank.
        if r.game.audio.clock.is_some() {
            r.game.audio.end_scene_loop(r.data);
        }
        // The match's scene is current from here, where the sound codes act.
        if let Some(p) = r.game.playback.as_mut() {
            p.match_scene = true;
        }
        r.load_announcer();
        // The scene's heap, made anew (`lbHeap_80015900`, `HSD_CreateMainHeap`).
        if let Some(layout) = &settings.heap {
            crate::hsd::heap::start_scene_lent(layout);
        }
        // `preloadState`: the scene's text arena (0x4800 bytes for a match).
        r.game.sis.init(0x4800);
        crate::hsd::heap::mem_alloc(0x4800);
        init_scene(&mut r);
        r.game.gm.on_frame = Some(CodeRef(vs::ON_FRAME));
        r.vs_on_enter(&settings.start, files);
        // The polls the pad alarm queued while the scene set up, which the timeline counted
        // (`HSD_PadRenewRawStatus` from the alarm): controllers at rest, as a replay's are.
        // The timeline's count starts from the boot state's queue, which the seeded pad library
        // already holds: only the alarms since are new polls.
        let polls = r.game.audio.clock.as_ref().map_or(0, |c| {
            c.pads.saturating_sub(u32::from(r.game.pads.lib.qcount))
        });
        for _ in 0..polls {
            r.game
                .pads
                .renew_raw(r.data, [PadStatus::default(); 4], false, false);
        }
        r.game.start_scene_loop();
        // The scene loop's prologue on the audio timeline: its pad queue's flush and a first
        // round without a render.
        if r.game.audio.clock.is_some() {
            r.game.audio.start_scene_loop(r.data);
        }
        lent.give_back(&mut m.game.objs.heap);
        // The song the stage started, for the device command queue to read: its first reads
        // finish in the scene's first ticks.
        let stem = m.game.audio.lb.stem;
        let len = stem.iter().position(|&c| c == 0).unwrap_or(stem.len());
        if m.game.audio.clock.is_some() && len > 1 {
            let path = std::str::from_utf8(&stem[1..len]).expect("a music path");
            let reused = if let (Some(r), Some(lookup)) = (reuse, entrynum)
                && let Some(e) = lookup(path)
                && let Some(&(_, id)) = r.game.audio.devcom.files.iter().find(|f| f.0 == e)
            {
                if !m.game.audio.devcom.files.iter().any(|f| f.0 == e) {
                    let shared = m.data.share(r.data, id);
                    m.game.audio.devcom.files.push((e, shared));
                }
                true
            } else {
                false
            };
            if !reused {
                let file = load(path);
                if !m
                    .game
                    .audio
                    .devcom
                    .files
                    .iter()
                    .any(|f| f.0 == file.entrynum)
                {
                    let id = m.data.add(Archive::raw_owned(file.bytes));
                    m.game.audio.devcom.files.push((file.entrynum, id));
                }
            }
        }
        // Mushroom Kingdom's or Mushroom Kingdom II's fast song, which its last 20 seconds
        // start.
        if m.game.audio.clock.is_some()
            && matches!(
                m.game.stage_info.ground_kind(),
                super::gr::GrKind::Inishie1 | super::gr::GrKind::Inishie2
            )
            && let Some(fast) = super::gr::mushroom_kingdom::fast_song(m.game.stage_info.bgm())
        {
            let name = crate::lb::audio::HPS_NAMES[fast as usize];
            let file = load(&format!("audio/{name}"));
            if !m
                .game
                .audio
                .devcom
                .files
                .iter()
                .any(|f| f.0 == file.entrynum)
            {
                let id = m.data.add(Archive::raw_owned(file.bytes));
                m.game.audio.devcom.files.push((file.entrynum, id));
            }
        }
        m
    }

    /// Takes up a match from a state: one imported from a capture of the original, say, at
    /// the start of an engine tick. Captures the calling thread's current `gekko_fp` mode.
    pub fn resume(game: Box<Game>, data: Archives) -> Match {
        Match {
            game,
            data,
            files: Vec::new(),
            fp_mode: gekko_fp::fp_mode(),
        }
    }

    /// The `gekko_fp` mode carried by this match.
    pub fn fp_mode(&self) -> gekko_fp::FpMode {
        self.fp_mode
    }

    /// Overrides the `gekko_fp` mode used when stepping or rendering this match.
    pub fn set_fp_mode(&mut self, mode: gekko_fp::FpMode) {
        self.fp_mode = mode;
    }

    fn running(&mut self) -> Running<'_> {
        Running {
            game: &mut self.game,
            data: &self.data,
        }
    }

    /// One frame of a replay's match: what the tick may ask the Slippi device, answered from
    /// `source`, and a poll of four connected controllers at rest, as a replay run's
    /// controllers report.
    pub fn step_replay(&mut self, source: &mut dyn playback::Source) -> Frame {
        let (mut out, render) = self.step_replay_tick(source);
        if render {
            out.draws = self.render();
        }
        out
    }

    /// [`Match::step_replay`] up to the frame's display pass, where ssbm-rs's state traces
    /// sample the original: whether the pass is due, which [`Match::render`] runs.
    pub fn step_replay_tick(&mut self, source: &mut dyn playback::Source) -> (Frame, bool) {
        let _fp = FpModeGuard::enter(self.fp_mode);
        // Query the caller-supplied replay source BEFORE lending this match's heap so a reentrant
        // source callback cannot observe or clobber this match's thread-local heap loan.
        let answers = Playback::answers(&self.game, source);
        let lent = self.game.lend_model();
        let out = self.step_replay_tick_lent(answers);
        lent.give_back(&mut self.game.objs.heap);
        out
    }

    fn step_replay_tick_lent(&mut self, answers: playback::Answers) -> (Frame, bool) {
        self.game
            .playback
            .as_mut()
            .expect("a replay's match")
            .answers = Some(answers);
        let (t, render) = scene::step_tick(&mut self.running(), [PadStatus::default(); 4], false);
        self.game
            .playback
            .as_mut()
            .expect("a replay's match")
            .answers = None;
        let out = Frame {
            events: std::mem::take(&mut self.game.events),
            pads: t.pads,
            ended: t.ended,
            draws: Vec::new(),
        };
        (out, render)
    }

    /// The frame's display pass after [`Match::step_replay_tick`]: its draw commands.
    pub fn render(&mut self) -> Vec<crate::hsd::display::Draw> {
        let _fp = FpModeGuard::enter(self.fp_mode);
        let lent = self.game.lend_model();
        scene::render_screen(&mut self.running());
        lent.give_back(&mut self.game.objs.heap);
        std::mem::take(&mut self.game.objs.display.draws)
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

    /// One engine tick of a live match ([`Settings::live`]) up to the frame's display pass, as
    /// a console runs it: every poll the pad alarm's timeline queues takes the controllers'
    /// next read from `reads` (the loop's own, when it finds none queued, too). Whether the
    /// pass is due, which [`Match::render`] runs.
    pub fn step_live_tick(&mut self, reads: &mut dyn FnMut() -> PadData) -> (Frame, bool) {
        let _fp = FpModeGuard::enter(self.fp_mode);
        let lent = self.game.lend_model();
        let (t, render) = scene::step_session_tick(&mut self.running(), reads, false);
        lent.give_back(&mut self.game.objs.heap);
        let out = Frame {
            events: std::mem::take(&mut self.game.events),
            pads: t.pads,
            ended: t.ended,
            draws: Vec::new(),
        };
        (out, render)
    }

    /// [`Match::step`] up to the frame's display pass, where ssbm-rs's state traces sample the
    /// original: the tick's frame without draws, and whether the pass is due, which
    /// [`Match::render`] runs.
    pub fn step_tick(&mut self, pads: PadData) -> (Frame, bool) {
        let _fp = FpModeGuard::enter(self.fp_mode);
        let lent = self.game.lend_model();
        let (t, render) = scene::step_tick(&mut self.running(), pads, false);
        lent.give_back(&mut self.game.objs.heap);
        let out = Frame {
            events: std::mem::take(&mut self.game.events),
            pads: t.pads,
            ended: t.ended,
            draws: Vec::new(),
        };
        (out, render)
    }

    /// One frame: the controllers' poll queued, then one engine tick.
    pub fn step(&mut self, pads: PadData) -> Frame {
        let _fp = FpModeGuard::enter(self.fp_mode);
        let lent = self.game.lend_model();
        let t = scene::step(&mut self.running(), pads, false);
        lent.give_back(&mut self.game.objs.heap);
        Frame {
            events: std::mem::take(&mut self.game.events),
            pads: t.pads,
            ended: t.ended,
            draws: std::mem::take(&mut self.game.objs.display.draws),
        }
    }
}

/// A scene's setup before its entry, `gm_801A4BD4`: the debug pause buttons, no hook before
/// the processes, the 60 Hz frame clock, an empty scheduler, the debug text, the scene's own
/// GObj with an empty process, and the button maps.
pub fn init_scene(r: &mut Running) {
    let g = &mut *r.game;
    g.default_db_pause_handlers();
    g.set_pre_gobj_proc(0);
    g.set_clock_mask(0);
    g.pacing
        .request(crate::lb::pacing::seconds_to_ticks(gekko_fp::fdivs(
            1.0,
            gekko_fp::frsp(60.0),
        )));
    g.world.renew();
    // `HSD_GObjInit`'s lists: the process links' heads and tails, the render links' heads and
    // tails, the process priorities' heads, the processes by link and priority, and the
    // functions' table.
    crate::hsd::heap::mirror(|h| {
        for size in [0x100, 0x100, 0x104, 0x104, 0x64, 0x1900, 0x14] {
            h.mem_alloc(size);
        }
    });
    let g = &mut *r.game;
    g.setup_scene_text(r.data);
    let gobj = g.world.create(14, 0, 0);
    g.world.setup_proc(gobj, CodeRef(vs::SCENE_PROC), 0);
    g.gm.scene_gobj = Some(gobj);
    g.reset_controller_map();
    // Slippi's `Common/AllocSceneBuffer.asm` (at `gm_801A4BD4+0xE0`, in its playback set):
    // a buffer for the scene, the last scene's freed with that scene's heap.
    if g.runs_playback_codes() {
        crate::hsd::heap::mem_alloc(0x80);
    }
    g.lb_reset_sound_objects();
}

/// The files and buffers the VS mode's character and stage selects leave in the preload cache
/// for a match (`lbDvd_80017960` from the game cache they fill): the stage's archive and the
/// buffers its stage asks for (`Ground_801C06B8`: Fountain of Dreams' reflection, Pokémon
/// Stadium's screens and transformation buffer, by preload entry), and for each playing
/// slot's characters (`Player_80031CB0`, `ftData_800855C8`) their data file, the costume's
/// file, their effect file and their animation file.
pub fn preloaded_files(start: &StartMeleeData, saved_us: bool) -> (Vec<String>, Vec<i32>) {
    use super::ft::data::kind_tables;
    let mut out: Vec<String> = Vec::new();
    let mut add = |name: &str| {
        if !out.iter().any(|n| n == name) {
            out.push(name.to_owned());
        }
    };
    let grkind = crate::lb::audio::ground_kind(i32::from(start.rules.stkind.raw())) as i32;
    if let Some(name) = super::gr::registry::stage(GrKind::from_raw(grkind)).file(saved_us) {
        add(name);
    }
    // `grIzumi_801CD2D4` and `grStadium_801D511C`.
    let buffers = match super::gr::GrKind::from_id(grkind) {
        Some(super::gr::GrKind::Izumi) => vec![2001],
        Some(super::gr::GrKind::PStadium) => vec![0x7D2, 0x7D3, 0x7D4, 0x7D5],
        _ => Vec::new(),
    };
    for p in &start.players {
        if p.slot_type == PlayerKind::None {
            continue;
        }
        let m = super::pl::player::mapping(CharacterKind::from_raw(p.ckind.get().id()));
        for kind in [m.internal_id, m.extra_internal_id] {
            if kind < 0 {
                continue;
            }
            let t = kind_tables(FighterKind::from_raw(i32::from(kind)));
            if let Some(name) = t.dat_file {
                add(name);
            }
            let c = usize::from(p.color);
            let c = if c >= usize::from(t.costume_count) {
                0
            } else {
                c
            };
            if let Some(name) = t.costumes[c].disc_file() {
                add(&name);
            }
            if let Some(Some((name, _))) = super::ef::FILES.get(usize::from(t.effect_file)) {
                add(name);
            }
            if let Some(name) = t.anim_file {
                add(name);
            }
        }
    }
    (out, buffers)
}

/// Where the fighters' animation files start in ARAM (the ARAM heap's start, where the debug
/// VS mode's loads put the first one).
const ARAM_ANIM_BASE: u32 = 0x0062_9EA0;

/// Loads the files the match's fighters need, as the character select's preloading does
/// before the match: `PlCo.dat`, and for each playing slot's characters their data file, the
/// costume's file and the animation file (to ARAM, one archive per animation). The ARAM
/// addresses are laid out one after another from [`ARAM_ANIM_BASE`] in slot order, as the
/// debug VS mode's loads lay them out; a preloaded match's could differ (see
/// `docs/engine.md`), and only their identity matters to the simulation.
pub fn load_fighter_files(
    game: &mut Game,
    data: &mut Archives,
    start: &StartMeleeData,
    load: &mut dyn FnMut(&str) -> DiscFile,
) {
    load_fighter_files_with(game, data, start, load, None, None);
}

/// Like [`load_fighter_files`], also preserving each archive's 32-byte-aligned disc tail via
/// `after` (`Archive::parse_in`) for heap-image parity in full sessions.
pub fn load_fighter_files_in(
    game: &mut Game,
    data: &mut Archives,
    start: &StartMeleeData,
    load: &mut dyn FnMut(&str) -> DiscFile,
    after: &mut dyn FnMut(&str) -> Vec<u8>,
) {
    load_fighter_files_with(game, data, start, load, Some(after), None);
}

type FileTail<'a> = &'a mut dyn FnMut(&str) -> Vec<u8>;

fn load_fighter_files_with(
    game: &mut Game,
    data: &mut Archives,
    start: &StartMeleeData,
    load: &mut dyn FnMut(&str) -> DiscFile,
    mut after: Option<FileTail<'_>>,
    reuse: Option<&Reuse<'_>>,
) {
    use super::ft::data::{LoadedFiles, kind_tables};
    let mut add = |files: &mut LoadedFiles, data: &mut Archives, name: &str| -> ArchiveId {
        if let Some(id) = files.archive_id(name) {
            return id;
        }
        if let Some(r) = reuse
            && let Some((entrynum, len, id)) = r.archive(name)
        {
            let shared = data.share(r.data, id);
            files.archives.push((name.to_owned(), shared));
            if !files.entries.iter().any(|e| e.0 == name) {
                files.entries.push((name.to_owned(), entrynum, len));
            }
            return shared;
        }
        let file = load(name);
        let a = match after.as_deref_mut() {
            Some(tail) => Archive::parse_in(&file.bytes, &tail(name)),
            None => Archive::parse(&file.bytes),
        }
        .unwrap_or_else(|e| panic!("{name}: {e:?}"));
        let id = data.add(a);
        files.archives.push((name.to_owned(), id));
        if !files.entries.iter().any(|e| e.0 == name) {
            files
                .entries
                .push((name.to_owned(), file.entrynum, file.bytes.len() as u32));
        }
        id
    };
    let files = &mut game.ft.data.files;
    add(files, data, "PlCo.dat");
    let mut anims: Vec<&'static str> = Vec::new();
    let mut effects: Vec<usize> = Vec::new();
    for p in &start.players {
        if p.slot_type == PlayerKind::None {
            continue;
        }
        let m = super::pl::player::mapping(CharacterKind::from_raw(p.ckind.get().id()));
        for kind in [m.internal_id, m.extra_internal_id] {
            if kind < 0 {
                continue;
            }
            let t = kind_tables(FighterKind::from_raw(i32::from(kind)));
            add(
                files,
                data,
                t.dat_file.expect("a fighter kind without a data file"),
            );
            let c = usize::from(p.color);
            let c = if c >= usize::from(t.costume_count) {
                0
            } else {
                c
            };
            add(
                files,
                data,
                &t.costumes[c].disc_file().expect("a costume without a file"),
            );
            if t.effect_file != 0xFF {
                let ef = usize::from(t.effect_file);
                if !effects.contains(&ef) {
                    effects.push(ef);
                }
            }
            let name = t.anim_file.expect("a fighter kind without animations");
            if !anims.contains(&name) {
                anims.push(name);
            }
        }
    }
    // Kirby's copies of the other players' characters (`fn_8016E124`,
    // `ftKb_SpecialN_800EED50`): each kind's copy file, and for the kinds whose copy wears his
    // costume's colors, the file for each Kirby's costume.
    let kirby_costumes: Vec<usize> = start
        .players
        .iter()
        .filter(|p| {
            p.slot_type != PlayerKind::None && i32::from(p.ckind.raw()) == CharacterKind::Kirby
        })
        .map(|p| usize::from(p.color))
        .collect();
    if !kirby_costumes.is_empty() {
        use super::ft::kirby::init::{COPY_EFFECTS, COPY_FILES, copy_costume_files};
        for p in &start.players {
            if p.slot_type == PlayerKind::None {
                continue;
            }
            let m = super::pl::player::mapping(CharacterKind::from_raw(p.ckind.get().id()));
            for kind in [m.internal_id, m.extra_internal_id] {
                if kind < 0 || i32::from(kind) == FighterKind::Kirby {
                    continue;
                }
                if let Some((file, _)) = COPY_FILES[kind as usize] {
                    add(files, data, file);
                }
                for &c in &kirby_costumes {
                    if let Some((file, _, _)) = copy_costume_files(kind as usize, c) {
                        add(files, data, &file);
                    }
                }
                let ef = usize::from(COPY_EFFECTS[kind as usize]);
                if ef != 0 && !effects.contains(&ef) {
                    effects.push(ef);
                }
            }
        }
    }
    for ef in effects {
        if let Some(Some((name, _))) = super::ef::FILES.get(ef)
            && game.ef.files[ef].is_none()
        {
            let id = add(&mut game.ft.data.files, data, name);
            game.ef.files[ef] = Some(id);
        }
    }
    let files = &mut game.ft.data.files;
    let mut aram = ARAM_ANIM_BASE;
    for name in anims {
        aram += read_anim_file(files, data, name, aram, load, reuse);
    }
}

/// Reads animation file `name` for ARAM at `aram`, one archive per animation: its size in
/// ARAM.
fn read_anim_file(
    files: &mut super::ft::data::LoadedFiles,
    data: &mut Archives,
    name: &str,
    aram: u32,
    load: &mut dyn FnMut(&str) -> DiscFile,
    reuse: Option<&Reuse<'_>>,
) -> u32 {
    if let Some(r) = reuse
        && let Some((entrynum, len, prev)) = r.anim_file(name)
    {
        files.entries.push((name.to_owned(), entrynum, len));
        let anims = prev
            .anims
            .iter()
            .map(|&(off, id)| (off, data.share(r.data, id)))
            .collect();
        files
            .anim_files
            .push((name.to_owned(), super::ft::AnimFile { aram, anims }));
        return len.next_multiple_of(32);
    }
    let DiscFile { entrynum, bytes } = load(name);
    files
        .entries
        .push((name.to_owned(), entrynum, bytes.len() as u32));
    let mut file = super::ft::AnimFile {
        aram,
        anims: Vec::new(),
    };
    // One archive per animation, each starting at a 32-byte boundary.
    let mut off = 0usize;
    let word = |i: usize| u32::from_be_bytes(bytes[i..i + 4].try_into().unwrap()) as usize;
    while off + 0x20 <= bytes.len() {
        let size = word(off);
        if size < 0x20 || off + size > bytes.len() {
            break;
        }
        // The copy into a fighter's buffer takes the size rounded up to 32 bytes
        // (`lbArq_80014BD0`), so the file's next bytes come along.
        let after = &bytes[off + size..(off + size).next_multiple_of(32).min(bytes.len())];
        let a = Archive::parse_in(&bytes[off..off + size], after)
            .unwrap_or_else(|e| panic!("{name}@{off:#x}: {e:?}"));
        file.anims.push((off as u32, data.add(a)));
        off = (off + size).next_multiple_of(32);
    }
    files.anim_files.push((name.to_owned(), file));
    (bytes.len() as u32).next_multiple_of(32)
}

#[derive(melee_derive::CloneFrom, Debug, PartialEq, Eq)]
struct CachedOpponents {
    characters: [i8; super::gm::opponents::LIST_LEN],
    costumes: [i8; super::gm::opponents::LIST_LEN],
    names: Vec<(std::borrow::Cow<'static, str>, bool)>,
}

/// The files a session's frontend read for opponents joining mid-match
/// ([`load_joiner_files`]), outside the game's state: a tick played again after a rollback
/// takes the same archives rather than reading them again.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct JoinerFiles {
    /// Each file by name: its disc entry and size, and its archive or, for an animation file,
    /// its animations.
    pub files: Vec<(String, i32, u32, JoinerFile)>,
    /// Cached deduplicated file manifest for the last seen `opponents.(characters, costumes)` pair,
    /// avoiding per-tick allocation and quadratic dedup during horde matches.
    last_opponents: Option<CachedOpponents>,
}

impl Clone for JoinerFiles {
    fn clone(&self) -> Self {
        Self {
            files: self.files.clone(),
            last_opponents: self.last_opponents.clone(),
        }
    }

    fn clone_from(&mut self, source: &Self) {
        // Tuple `Clone` does not specialize `clone_from`, so cloning each `(String, ...)` entry
        // unconditionally would allocate on every predicted-tick restore even when unchanged.
        if self.files != source.files {
            self.files.clone_from(&source.files);
        }
        if self.last_opponents != source.last_opponents {
            self.last_opponents.clone_from(&source.last_opponents);
        }
    }
}

#[derive(melee_derive::CloneFrom, Debug, PartialEq, Eq)]
pub enum JoinerFile {
    Archive(ArchiveId),
    Anims(Vec<(u32, ArchiveId)>),
}

/// Gives the match the files of the opponents still to join a single-player match
/// (`game::gm::opponents`) that it didn't load: each one's characters' data and animation
/// files and its costume's file, which `Fighter_Create` reads from the disc mid-tick when it
/// joins (`ftData_8008572C`'s and `ftData_80085820`'s `lbArchive_80017040`,
/// `ftData_80085A14`'s `lbFile_800168A0` into ARAM). The frontend reads them once the setup
/// names them, between ticks (into `read`, once a session); the simulation's loads then time
/// each read and place each block. An animation file's ARAM address is the ARAM heap's block
/// (`Running::init_anim_buffers`), not this one.
pub fn load_joiner_files(
    game: &mut Game,
    data: &mut Archives,
    read: &mut JoinerFiles,
    load: &mut dyn FnMut(&str) -> DiscFile,
    after: &mut dyn FnMut(&str) -> Vec<u8>,
) {
    use super::ft::data::kind_tables;
    use super::gm::opponents::{END, JOINING, LIST_LEN, NONE};
    let o = &game.gm.opponents;
    if o.flags & JOINING == 0 || o.left == 0 {
        return;
    }
    let cache_hit = read
        .last_opponents
        .as_ref()
        .is_some_and(|c| c.characters == o.characters && c.costumes == o.costumes);
    let cached = if cache_hit {
        read.last_opponents.take()
    } else {
        let mut names = read.last_opponents.take().map_or_else(Vec::new, |mut c| {
            c.names.clear();
            c.names
        });
        for i in 0..LIST_LEN {
            let (ckind, color) = (o.characters[i], o.costumes[i]);
            if ckind == END || color == END {
                break;
            }
            if !(0..NONE).contains(&ckind) {
                continue;
            }
            let m = super::pl::player::mapping(CharacterKind::from_raw(i32::from(ckind)));
            for kind in [m.internal_id, m.extra_internal_id] {
                if kind < 0 {
                    continue;
                }
                let t = kind_tables(FighterKind::from_raw(i32::from(kind)));
                let c = usize::try_from(color).unwrap_or(0);
                let c = if c >= usize::from(t.costume_count) {
                    0
                } else {
                    c
                };
                for name in [
                    (
                        std::borrow::Cow::Borrowed(
                            t.dat_file.expect("a fighter kind without a data file"),
                        ),
                        false,
                    ),
                    (
                        t.costumes[c].disc_file().expect("a costume without a file"),
                        false,
                    ),
                    (
                        std::borrow::Cow::Borrowed(
                            t.anim_file.expect("a fighter kind without animations"),
                        ),
                        true,
                    ),
                ] {
                    if !names.contains(&name) {
                        names.push(name);
                    }
                }
                if let Some(Some((ef, _))) = super::ef::FILES.get(usize::from(t.effect_file)) {
                    let entry = (std::borrow::Cow::Borrowed(*ef), false);
                    if !names.contains(&entry) {
                        names.push(entry);
                    }
                }
            }
        }
        Some(CachedOpponents {
            characters: o.characters,
            costumes: o.costumes,
            names,
        })
    };
    if let Some(cached) = cached {
        give_files(game, data, read, &cached.names, load, after);
        read.last_opponents = Some(cached);
    }
}

/// Gives the match every costume's file of fighter kinds `kinds`, with their data and
/// animation files, that it didn't load: Adventure's matches' start hook loads them all
/// (`ftLib_LoadFighterAllCostumes`, `gm_8017C838`) in the scene's entry, from the disc as
/// [`load_joiner_files`]'s.
pub fn load_kind_files(
    game: &mut Game,
    data: &mut Archives,
    read: &mut JoinerFiles,
    kinds: &[i32],
    load: &mut dyn FnMut(&str) -> DiscFile,
    after: &mut dyn FnMut(&str) -> Vec<u8>,
) {
    use super::ft::data::kind_tables;
    let mut names: Vec<(std::borrow::Cow<'static, str>, bool)> = Vec::new();
    for &kind in kinds {
        let t = kind_tables(FighterKind::from_raw(kind));
        names.push((
            std::borrow::Cow::Borrowed(t.dat_file.expect("a fighter kind without a data file")),
            false,
        ));
        for c in 0..usize::from(t.costume_count) {
            names.push((
                t.costumes[c].disc_file().expect("a costume without a file"),
                false,
            ));
        }
        names.push((
            std::borrow::Cow::Borrowed(t.anim_file.expect("a fighter kind without animations")),
            true,
        ));
        if let Some(Some((ef, _))) = super::ef::FILES.get(usize::from(t.effect_file)) {
            names.push((std::borrow::Cow::Borrowed(*ef), false));
        }
    }
    give_files(game, data, read, &names, load, after);
}

/// Gives the match Kirby's copy archives (`PlKbCp*.dat`, `PlKb*Cp*.dat`, and copy effect
/// archives) for every `(fighter_kind, kirby_costume)` pair in `pairs`.
pub fn load_kirby_copy_pairs(
    game: &mut Game,
    data: &mut Archives,
    read: &mut JoinerFiles,
    pairs: &[(i32, usize)],
    load: &mut dyn FnMut(&str) -> DiscFile,
    after: &mut dyn FnMut(&str) -> Vec<u8>,
) {
    use super::ft::kirby::init::{COPY_EFFECTS, COPY_FILES, copy_costume_files};
    let mut names: Vec<(std::borrow::Cow<'static, str>, bool)> = Vec::new();
    for &(kind, c) in pairs {
        if kind < 0 || kind == FighterKind::Kirby {
            continue;
        }
        if let Some((file, _)) = COPY_FILES[kind as usize] {
            let entry = (std::borrow::Cow::Borrowed(file), false);
            if !names.contains(&entry) {
                names.push(entry);
            }
        }
        if let Some((file, _, _)) = copy_costume_files(kind as usize, c) {
            let entry = (std::borrow::Cow::Owned(file), false);
            if !names.contains(&entry) {
                names.push(entry);
            }
        }
        if let Some(Some((ef, _))) = super::ef::FILES.get(usize::from(COPY_EFFECTS[kind as usize]))
        {
            let entry = (std::borrow::Cow::Borrowed(*ef), false);
            if !names.contains(&entry) {
                names.push(entry);
            }
        }
    }
    give_files(game, data, read, &names, load, after);
}

/// Gives the match the copy files Kirby's hats on Green Greens load (`ftLib_LoadKirbyHats`, for
/// each Kirby costume in `costumes`) and Kirby's data setup does (`ftData_800857E0`: the playing
/// slots' copies, first costume), in the scene's entry, as [`load_kind_files`]'s.
pub fn load_kirby_copy_files(
    game: &mut Game,
    data: &mut Archives,
    read: &mut JoinerFiles,
    costumes: &[usize],
    playing: &[(i32, i32)],
    load: &mut dyn FnMut(&str) -> DiscFile,
    after: &mut dyn FnMut(&str) -> Vec<u8>,
) {
    use super::gm::adventure::{hat_fighters, kirby_hat_characters};
    let mut pairs: Vec<(i32, usize)> = Vec::new();
    for ckind in kirby_hat_characters(game) {
        for sub in 0..hat_fighters(ckind) {
            let kind = super::pl::player::ckind_ftkind(i32::from(ckind), sub);
            for &costume in costumes {
                pairs.push((kind, costume));
            }
        }
    }
    for &(kind, extra) in playing {
        for &costume in costumes {
            pairs.push((kind, costume));
            pairs.push((extra, costume));
        }
    }
    load_kirby_copy_pairs(game, data, read, &pairs, load, after);
}

/// The files `names` (animation files flagged) the match hasn't, read once into `read` and
/// given to it.
fn give_files(
    game: &mut Game,
    data: &mut Archives,
    read: &mut JoinerFiles,
    names: &[(std::borrow::Cow<'static, str>, bool)],
    load: &mut dyn FnMut(&str) -> DiscFile,
    after: &mut dyn FnMut(&str) -> Vec<u8>,
) {
    for (name, anim) in names {
        let anim = *anim;
        let name: &str = name.as_ref();
        let have = if anim {
            game.ft.data.files.anim_files.iter().any(|(n, _)| n == name)
        } else {
            game.ft.data.files.archive_id(name).is_some()
        };
        if have {
            if !anim
                && let Some(id) = game.ft.data.files.archive_id(name)
                && let Some(i) = super::ef::FILES
                    .iter()
                    .position(|f| f.is_some_and(|(n, _)| n == name))
            {
                game.ef.files[i] = Some(id);
            }
            continue;
        }
        if !read.files.iter().any(|f| f.0 == name) {
            let mut scratch = super::ft::data::LoadedFiles::default();
            let (entrynum, len, file) = if anim {
                read_anim_file(&mut scratch, data, name, 0, load, None);
                let (_, f) = scratch
                    .anim_files
                    .pop()
                    .expect("the animation file just read");
                let (_, e, len) = scratch.entries[0];
                (e, len, JoinerFile::Anims(f.anims))
            } else {
                let f = load(name);
                let a = Archive::parse_in(&f.bytes, &after(name))
                    .unwrap_or_else(|e| panic!("{name}: {e:?}"));
                (
                    f.entrynum,
                    f.bytes.len() as u32,
                    JoinerFile::Archive(data.add(a)),
                )
            };
            read.files.push((name.to_owned(), entrynum, len, file));
        }
        let (n, entrynum, len, file) = read
            .files
            .iter()
            .find(|f| f.0 == name)
            .expect("the file just read");
        if !game.ft.data.files.entries.iter().any(|e| e.0 == *n) {
            game.ft
                .data
                .files
                .entries
                .push((n.clone(), *entrynum, *len));
        }
        match file {
            JoinerFile::Archive(id) => {
                game.ft.data.files.archives.push((n.clone(), *id));
                if let Some(i) = super::ef::FILES
                    .iter()
                    .position(|f| f.is_some_and(|(f_name, _)| f_name == n))
                {
                    game.ef.files[i] = Some(*id);
                }
            }
            JoinerFile::Anims(anims) => game.ft.data.files.anim_files.push((
                n.clone(),
                super::ft::AnimFile {
                    aram: 0,
                    anims: anims.clone(),
                },
            )),
        }
    }
}

/// Reads the files the results screen after a match loads: its panel's and texts'
/// (`GmRst`, `SdRst`), each player's character's results file (Zelda's and Sheik's both),
/// and each demo animation those hold, one archive each, as `ftData_80085CD8` parses it
/// from its copy (the animation's own size).
pub fn load_results_files(
    game: &mut Game,
    data: &mut Archives,
    start: &StartMeleeData,
    load: &mut dyn FnMut(&str) -> DiscFile,
    after: &mut dyn FnMut(&str) -> Vec<u8>,
) {
    use super::ft::data::kind_tables;
    let files = &mut game.ft.data.files;
    let mut add = |files: &mut super::ft::data::LoadedFiles, data: &mut Archives, name: &str| {
        if let Some(id) = files.archive_id(name) {
            return id;
        }
        let file = load(name);
        let a = Archive::parse_in(&file.bytes, &after(name))
            .unwrap_or_else(|e| panic!("{name}: {e:?}"));
        let id = data.add(a);
        files.archives.push((name.to_owned(), id));
        if !files.entries.iter().any(|e| e.0 == name) {
            files
                .entries
                .push((name.to_owned(), file.entrynum, file.bytes.len() as u32));
        }
        id
    };
    for name in ["GmRst.usd", "SdRst.usd", "GmRst.dat", "SdRst.dat"] {
        add(files, data, name);
    }
    for p in &start.players {
        if p.slot_type == PlayerKind::None {
            continue;
        }
        let ck = i32::from(p.ckind.raw());
        let cks: &[i32] = if ck == CharacterKind::Zelda || ck == CharacterKind::Seak {
            &[0x12, 0x13]
        } else {
            &[ck]
        };
        for &ck in cks {
            let Some(name) = super::gm::results_stats::results_file(ck) else {
                continue;
            };
            let results = add(files, data, name);
            let m = super::pl::player::mapping(CharacterKind::from_raw(ck));
            for kind in [m.internal_id, m.extra_internal_id] {
                if kind < 0 {
                    continue;
                }
                let kind = i32::from(kind);
                let Some(sym) = super::ft::demo::result_symbol(kind) else {
                    continue;
                };
                let Some(base) = data.get(results).public(&sym) else {
                    continue;
                };
                let t = kind_tables(FighterKind::from_raw(kind));
                let dat = files.archive(t.dat_file.expect("a fighter kind without a data file"));
                let ft_data = super::ft::data::public(
                    data,
                    dat,
                    t.data_symbol.expect("a fighter kind without data"),
                );
                let Some(list) = data.ptr(ft_data.at(0x14)) else {
                    continue;
                };
                // The results' poses take the first ten (`ftDemo_CreateFighter`'s 0 to 9); the
                // others are the intros', endings' and waits' files'.
                for i in 0..10 {
                    let e = list.at(0x18 * i);
                    let (anim_offset, anim_size) = (data.u32(e.at(4)), data.u32(e.at(8)));
                    let off = base.wrapping_add(anim_offset);
                    if anim_size == 0 || files.demo_anim(results, off).is_some() {
                        continue;
                    }
                    let bytes = &data.get(results).data()[off as usize..(off + anim_size) as usize];
                    let a = Archive::parse(bytes)
                        .unwrap_or_else(|e| panic!("{name}'s {sym}@{anim_offset:#x}: {e:?}"));
                    let id = data.add(a);
                    files.demo_anims.push((results, off, id));
                    // Named by its offset in the file (past the header), as the oracle finds
                    // it in a fighter's buffer.
                    files
                        .archives
                        .push((format!("{name}@{:#x}", off + 0x20), id));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{CharacterKind, CodeError, Player, PlayerKind, Settings};

    fn player(character: u8, port: u8) -> Player {
        Player {
            character,
            costume: 0,
            port,
            kind: 0,
            cpu_level: 0,
            team: port,
        }
    }

    #[test]
    fn ice_climbers_turn_on_the_allocator_model() {
        let fox = player(2, 0);
        let ics = player(14, 1);
        assert_eq!(Settings::vs(32, &[fox, player(9, 1)], 4, 8).heap, None);
        assert_eq!(
            Settings::vs(32, &[fox, ics], 4, 8).heap,
            Some(crate::hsd::heap::Layout::vanilla_vs())
        );
    }

    #[test]
    fn a_super_scope_turns_on_the_allocator_model() {
        use super::vs_mode::{GamePrefs, GameRules};
        let players = [player(2, 0), player(9, 1)];
        let heap = |item_freq, item_mask| {
            let prefs = GamePrefs {
                item_freq,
                item_mask,
                ..Default::default()
            };
            Settings::vs_with(32, &players, &GameRules::default(), &prefs).heap
        };
        // The item switch's entry 24 is the Super Scope.
        let scope = 1 << 24;
        assert_eq!(heap(2, scope), Some(crate::hsd::heap::Layout::vanilla_vs()));
        assert_eq!(heap(2, !scope), None);
        assert_eq!(heap(0xFF, u64::MAX), None);
    }

    /// The Slippi ruleset's live match runs without the allocator model (design call 8 of
    /// `docs/slippi-ruleset.md`), where the replay it records plays back with playback's layout,
    /// but with Samus in it, human or computer, on any port, with it, laid out as playback's
    /// heap (Sarah, 2026-11-18: "Yes, model on"): her grapple swing reads her `ThrowN` joint's
    /// address.
    #[test]
    fn a_live_match_with_samus_runs_the_allocator_model() {
        let mut g = crate::game::state::Game {
            rules: crate::game::state::Rules::slippi_online(),
            ..Default::default()
        };
        g.machine.routing.curr_mode = crate::game::gm::GameMode::Vs.id();
        // Character kind 16 is Samus; 2 Fox, 14 the Ice Climbers.
        for (players, on) in [
            ([player(16, 0), player(2, 1)], true),
            ([player(2, 0), player(16, 1)], true),
            ([player(2, 0), player(14, 1)], false),
        ] {
            let mut start = Settings::vs(32, &players, 4, 8).start;
            let (r, _) = crate::game::record::live_start(&g, &start);
            let want = on.then(crate::hsd::heap::Layout::slippi_playback);
            assert_eq!(Settings::live(&r).expect("the ruleset's codes").heap, want);
            // A computer Samus too.
            start.players[1].slot_type = PlayerKind::Cpu.into();
            let (r, _) = crate::game::record::live_start(&g, &start);
            assert_eq!(Settings::live(&r).expect("the ruleset's codes").heap, want);
        }
    }

    /// A replay recorded on a modified build, with a character or stage kind past the retail
    /// game's (Sarah's 31 of 2026-09-15 and 16: characters 34 to 57, stages 293 to 370), is
    /// refused by name before the boot, where playback's start would index its tables with
    /// them (`lb::audio::character_slot`: "the len is 33 but the index is 49").
    #[test]
    fn a_modified_games_replay_is_refused_by_name() {
        let mut g = crate::game::state::Game {
            rules: crate::game::state::Rules::slippi_online(),
            ..Default::default()
        };
        g.machine.routing.curr_mode = 2;
        let start = Settings::vs(32, &[player(2, 0), player(9, 1)], 4, 8).start;
        let (retail, _) = crate::game::record::live_start(&g, &start);
        assert!(Settings::from_replay(&retail).is_ok());
        let with = |at: usize, byte: u8| {
            let mut r = retail.clone();
            r.info[at] = byte;
            Settings::from_replay(&r).err()
        };
        // A slot's character kind is its first byte (0x60 on, 0x24 apart), its slot type the
        // next; slot 3 is empty (type 3).
        let ckind = |slot: usize| 0x60 + 0x24 * slot;
        assert_eq!(
            with(ckind(0), 49),
            Some(CodeError::ModdedCharacter { slot: 0, kind: 49 })
        );
        assert_eq!(
            with(ckind(1), 34),
            Some(CodeError::ModdedCharacter { slot: 1, kind: 34 })
        );
        assert_eq!(
            with(ckind(3), 53),
            Some(CodeError::ModdedCharacter { slot: 3, kind: 53 })
        );
        assert_eq!(
            with(ckind(5), 0xFF),
            Some(CodeError::ModdedCharacter {
                slot: 5,
                kind: 0xFF
            })
        );
        // The none only in an empty slot.
        assert_eq!(retail.info[ckind(2) + 1], 3);
        assert_eq!(with(ckind(2), CharacterKind::NONE), None);
        assert_eq!(
            with(ckind(0), CharacterKind::NONE),
            Some(CodeError::ModdedCharacter { slot: 0, kind: 33 })
        );
        // Active slots 5 and 6 (indices 4..6) exceed Slippi's 4-port frame data and must be refused.
        let mut extra_port = retail.clone();
        extra_port.info[ckind(4)] = 2; // Fox
        extra_port.info[ckind(4) + 1] = 0; // Human
        assert_eq!(
            Settings::from_replay(&extra_port).err(),
            Some(CodeError::ModdedCharacter { slot: 4, kind: 2 })
        );
        // The last retail character, Sandbag.
        assert_eq!(with(ckind(0), 32), None);
        // The stage kind is the half at 0xE: 305, as `Game_20260915T235145`'s; 285 is the
        // game's last.
        let stage = |kind: u16| {
            let mut r = retail.clone();
            r.info[0xE..0x10].copy_from_slice(&kind.to_be_bytes());
            Settings::from_replay(&r).err()
        };
        assert_eq!(stage(305), Some(CodeError::ModdedStage { kind: 305 }));
        assert_eq!(stage(286), Some(CodeError::ModdedStage { kind: 286 }));
        assert_eq!(stage(285), None);
        assert_eq!(
            CodeError::ModdedCharacter { slot: 0, kind: 49 }.to_string(),
            "recorded on a modified Melee: port 1's character (kind 49) isn't one of the game's"
        );
        // Invalid controller port (`slot > 4`) and invalid team (`team >= 3` in teams mode) must
        // be refused before match setup indexes fixed-size port/team tables.
        let mut bad_port = retail.clone();
        bad_port.info[ckind(0) + 0x04] = 5;
        assert_eq!(
            Settings::from_replay(&bad_port).err(),
            Some(CodeError::InvalidPort { slot: 0, port: 5 })
        );
        let mut max_ok_port = retail.clone();
        max_ok_port.info[ckind(0) + 0x04] = 4;
        assert_eq!(Settings::from_replay(&max_ok_port).err(), None);
        let mut bad_team = retail.clone();
        bad_team.info[0x08] = 1; // is_teams
        bad_team.info[ckind(0) + 0x09] = 3;
        assert_eq!(
            Settings::from_replay(&bad_team).err(),
            Some(CodeError::InvalidTeam { slot: 0, team: 3 })
        );
        // Non-team matches ignore `team`, and team indices 0..=2 are accepted in teams mode.
        let mut ok_non_team = retail.clone();
        ok_non_team.info[0x08] = 0;
        ok_non_team.info[ckind(0) + 0x09] = 3;
        assert_eq!(Settings::from_replay(&ok_non_team).err(), None);
        let mut ok_team = retail.clone();
        ok_team.info[0x08] = 1;
        ok_team.info[ckind(0) + 0x09] = 2;
        assert_eq!(Settings::from_replay(&ok_team).err(), None);
        // Unported retail stage kind 21 (`Gr_Kind_Unk26`) and the dummy stage (`StKind 0` /
        // `GrKind::Dummy`, which has no spawn points) must be rejected cleanly instead of
        // panicking during match setup.
        assert_eq!(stage(0), Some(CodeError::UnsupportedStage { kind: 0 }));
        assert_eq!(stage(21), Some(CodeError::UnsupportedStage { kind: 21 }));
        // Invalid spawn points (< -1 or > 4) and out-of-range human nametag indices (> 0x78) must
        // be refused before match setup indexes fixed tables.
        let mut bad_spawn_neg = retail.clone();
        bad_spawn_neg.info[ckind(0) + 0x05] = (-2i8) as u8;
        assert_eq!(
            Settings::from_replay(&bad_spawn_neg).err(),
            Some(CodeError::InvalidSpawn { slot: 0, spawn: -2 })
        );
        let mut bad_spawn_hi = retail.clone();
        bad_spawn_hi.info[ckind(0) + 0x05] = 5;
        assert_eq!(
            Settings::from_replay(&bad_spawn_hi).err(),
            Some(CodeError::InvalidSpawn { slot: 0, spawn: 5 })
        );
        let mut ok_spawn = retail.clone();
        ok_spawn.info[ckind(0) + 0x05] = 4;
        assert_eq!(Settings::from_replay(&ok_spawn).err(), None);
        let mut bad_tag = retail.clone();
        bad_tag.info[ckind(0) + 0x01] = 0; // Human
        bad_tag.info[ckind(0) + 0x0A] = 0x79;
        bad_tag.nametags[0][0] = 0x8260; // non-empty Shift-JIS tag survives empty-tag rewrite
        assert_eq!(
            Settings::from_replay(&bad_tag).err(),
            Some(CodeError::InvalidNametag {
                slot: 0,
                nametag: 0x79
            })
        );
        let mut ok_tag = retail.clone();
        ok_tag.info[ckind(0) + 0x01] = 0;
        ok_tag.info[ckind(0) + 0x0A] = 0x78; // NO_NAMETAG
        assert_eq!(Settings::from_replay(&ok_tag).err(), None);
        // CPU slot with unported `CpuKind::Unused26` (26) must be refused; human slots ignore
        // `cpu_kind`.
        let mut bad_cpu = retail.clone();
        bad_cpu.info[ckind(0) + 0x01] = 1; // Cpu
        bad_cpu.info[ckind(0) + 0x0E] = 26;
        assert_eq!(
            Settings::from_replay(&bad_cpu).err(),
            Some(CodeError::UnsupportedCpuKind { slot: 0, kind: 26 })
        );
        let mut human_cpu26 = retail.clone();
        human_cpu26.info[ckind(0) + 0x01] = 0; // Human
        human_cpu26.info[ckind(0) + 0x0E] = 26;
        assert_eq!(Settings::from_replay(&human_cpu26).err(), None);
    }

    #[test]
    fn a_live_match_leaves_the_allocator_model_off() {
        let mut g = crate::game::state::Game {
            rules: crate::game::state::Rules::slippi_online(),
            ..Default::default()
        };
        g.machine.routing.curr_mode = crate::game::gm::GameMode::Vs.id();
        let start = Settings::vs(32, &[player(2, 0), player(14, 1)], 4, 8).start;
        let (r, _) = crate::game::record::live_start(&g, &start);
        assert_eq!(Settings::live(&r).expect("the ruleset's codes").heap, None);
        // Its replay's playback runs without the model too, the same rules choosing
        // (`docs/refactor.md`, task 6), unless a tool keeps it to compare addresses.
        let mut played = Settings::from_replay(&r).expect("its codes");
        assert_eq!(played.heap, None);
        played.keep_model();
        assert_eq!(
            played.heap,
            Some(crate::hsd::heap::Layout::slippi_playback())
        );
        // Under 3.16's codes, whose NanaDeterminism leaves r5, playback keeps Vanilla's
        // modelling.
        let rules = crate::game::state::Rules::slippi_online()
            .with_fixes(Some(crate::game::slippi::CodeSet::V3_16));
        assert!(Settings::playback_needs_model(&rules, &start));
        assert!(Settings::playback_needs_model(
            &crate::game::state::Rules::VANILLA,
            &start
        ));
        assert!(!Settings::playback_needs_model(
            &crate::game::state::Rules::slippi_online(),
            &start
        ));
    }

    #[test]
    fn match_carries_fp_mode_across_threads_and_restores_caller_mode() {
        let prev = gekko_fp::fp_mode();
        gekko_fp::set_fp_mode(gekko_fp::FpMode::Slippi);
        let m = super::Match::resume(Box::default(), Default::default());
        assert_eq!(m.fp_mode(), gekko_fp::FpMode::Slippi);
        gekko_fp::set_fp_mode(prev);

        // Moving `m` to a fresh thread (defaulting to Hardware) keeps `m.fp_mode() == Slippi` and
        // `FpModeGuard` restores the thread's prior mode on exit.
        let observed = std::thread::spawn(move || {
            assert_eq!(gekko_fp::fp_mode(), gekko_fp::FpMode::Hardware);
            let inside = {
                let _g = super::FpModeGuard::enter(m.fp_mode());
                gekko_fp::fp_mode()
            };
            assert_eq!(gekko_fp::fp_mode(), gekko_fp::FpMode::Hardware);
            inside
        })
        .join()
        .unwrap();
        assert_eq!(observed, gekko_fp::FpMode::Slippi);
    }

    #[test]
    fn from_replay_permissive_warns_on_unknown_code_but_refuses_modded_character() {
        let mut g = crate::game::state::Game {
            rules: crate::game::state::Rules::slippi_online(),
            ..Default::default()
        };
        g.machine.routing.curr_mode = crate::game::gm::GameMode::Vs.id();
        let start = Settings::vs(32, &[player(2, 0), player(14, 1)], 4, 8).start;
        let (mut r, _) = crate::game::record::live_start(&g, &start);
        // Insert an unknown C2 Gecko code before the trailing F0/FE/FF terminator.
        let mut raw = Vec::with_capacity(r.codes.len() + 16);
        raw.extend_from_slice(&0xC212_3456u32.to_be_bytes());
        raw.extend_from_slice(&1u32.to_be_bytes());
        raw.extend_from_slice(&0x6000_0000u32.to_be_bytes());
        raw.extend_from_slice(&0u32.to_be_bytes());
        raw.extend_from_slice(&r.codes);
        r.codes = raw;

        assert!(matches!(
            Settings::from_replay(&r),
            Err(super::CodeError::Unknown {
                kind: 0xC2,
                addr: 0x8012_3456
            })
        ));
        let (played, warnings) = Settings::from_replay_permissive(&r).expect("permissive ok");
        assert_eq!(played.rules, crate::game::state::Rules::slippi_online());
        assert_eq!(
            warnings,
            vec![super::CodeError::Unknown {
                kind: 0xC2,
                addr: 0x8012_3456,
            }]
        );

        // Structural incompatibilities (modded character kind) are still refused strictly.
        r.info[0x60] = 49;
        assert_eq!(
            Settings::from_replay_permissive(&r).unwrap_err(),
            super::CodeError::ModdedCharacter { slot: 0, kind: 49 }
        );
    }
}
