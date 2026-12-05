//! What the boot leaves for a match's scene, as far as the port runs it: `main`'s audio setup
//! and the save data's reset of the sound settings (`lbAudioAx_8002838C`,
//! `lbAudioAx_80028690`), on ssbm-rs's timeline from the audio setup's start to the end of the
//! boot's first engine tick, where a replay's match takes the VS scene up
//! (`vs_match::Match::start`).
//!
//! A Slippi replay boots into Slippi's playback scene, whose one tick asks the Slippi device
//! for the replay's game and preloads its banks ([`Running::playback_scene_audio`]). A match
//! from its settings boots the same way, with a first tick that does nothing: there is no
//! original to follow between the boot and a VS match nobody picked in the menus.

use melee_data::archive::{Archive, Archives};

use super::state::{Game, Running};
use super::vs_match::{DiscFile, Settings};
use crate::audio::boot::BootTimes;
use crate::audio::clock::Wait;
use crate::audio::devcom::Preload;
use crate::lb::audio::{SSM_NAMES, SoundBank};

/// The sound bank, in the US language's directory (the disc has `usa.ini`).
const SOUND_BANK: &str = "audio/us/smash2.sem";

/// What the boot's first scene preloads (its preload class's files: the rumble data, the
/// menus' and the common effects, the common items and the HUD's), in the order the preload
/// cache reads them: their entries in GALE01 revision 2's file table, where the preload heap
/// puts them (each after the last and its archive's header), their sizes rounded up to 32
/// bytes, and their entries in the cache.
pub const PRELOADS: [Preload; 5] = [
    Preload {
        entrynum: 0x1EC,
        dest: 0x806D_FB20,
        size: 0x420,
        index: 0,
    },
    Preload {
        entrynum: 0xEF,
        dest: 0x806E_0320,
        size: 0x6A0,
        index: 1,
    },
    Preload {
        entrynum: 0xD7,
        dest: 0x806E_0A20,
        size: 0x14_5B60,
        index: 2,
    },
    Preload {
        entrynum: 0x1E5,
        dest: 0x8082_65E0,
        size: 0x2D_5F00,
        index: 3,
    },
    Preload {
        entrynum: 0x1CC,
        dest: 0x80AF_C540,
        size: 0xD_C1C0,
        index: 4,
    },
];

/// Runs the boot's audio setup on `game` (a new match's state), loading the sound bank and the
/// bank files with `load`, through the end of the boot's first tick.
pub fn boot(
    game: &mut Game,
    data: &mut Archives,
    settings: &Settings,
    load: &mut dyn FnMut(&str) -> DiscFile,
) {
    boot_with(game, data, settings, load, None, None);
}

/// The `.ssm` sound bank slots a match needs (the boot's five, the VS announcer, each
/// non-`NONE` player slot's character banks — matching `playback_scene_audio`, which reads every
/// slot whose `ckind != NO_CHARACTER` regardless of `slot_type` — and the stage's bank).
pub(crate) fn match_ssm_slots(start: &super::structs::StartMeleeData) -> Vec<usize> {
    use crate::lb::audio::{
        SSM_NAMES, character_banks, character_slot, ground_kind, ground_slot, stage_banks,
    };
    let mut mask: u64 = (1 << 0) | (1 << 0x33) | (1 << 1) | (1 << 0x36) | (1 << 2) | (1 << 5);
    for p in &start.players {
        let raw = p.ckind.raw() as u8 as usize;
        if raw < usize::from(super::ft::CharacterKind::NONE) {
            mask |= character_banks(i32::from(p.ckind.raw()));
            let slot = character_slot(raw);
            if slot < SSM_NAMES.len() {
                mask |= 1u64 << slot;
            }
        }
    }
    let stkind = i32::from(start.rules.stkind.raw());
    if stkind == super::gr::StKind::Corneria217 || stkind == super::gr::StKind::Greens229 {
        mask |= 0x2_0000_4000;
    }
    if stkind == super::gr::StKind::AdventureCorneria
        || stkind == super::gr::StKind::AdventureCorneria2
    {
        mask |= 0xC00;
    }
    mask |= stage_banks(stkind);
    let gslot = ground_slot(ground_kind(stkind));
    if gslot < SSM_NAMES.len() {
        mask |= 1u64 << gslot;
    }
    (0..SSM_NAMES.len())
        .filter(|&slot| mask & (1u64 << slot) != 0)
        .collect()
}

/// [`boot`], optionally reusing already-loaded immutable bank archives from `reuse` (a menus'
/// session handing off to a live match).
pub(crate) fn boot_with(
    game: &mut Game,
    data: &mut Archives,
    settings: &Settings,
    load: &mut dyn FnMut(&str) -> DiscFile,
    reuse: Option<&super::vs_match::Reuse<'_>>,
    mut entrynum: Option<super::vs_match::EntrynumLookup<'_>>,
) {
    let bank = if let Some(r) = reuse
        && let Some(b) = r.game.audio.lang_banks[super::gm::main_lib::LANG_US as usize]
    {
        SoundBank {
            len: b.len,
            entrynum: b.entrynum,
            archive: data.share(r.data, b.archive),
        }
    } else {
        let file = load(SOUND_BANK);
        SoundBank {
            len: file.bytes.len() as u32,
            entrynum: file.entrynum,
            archive: data.add(Archive::raw_owned(file.bytes)),
        }
    };
    let audio = &mut game.audio;
    audio.dsp = settings.dsp;
    audio.disc = settings.disc;
    // The bank files the device command queue reads for this match.
    for slot in match_ssm_slots(&settings.start) {
        let name = SSM_NAMES[slot];
        let path = format!("audio/us/{name}");
        if let (Some(r), Some(lookup)) = (reuse, entrynum.as_deref_mut())
            && let Some(e) = lookup(&path)
            && let Some(&(_, id)) = r.game.audio.devcom.files.iter().find(|f| f.0 == e)
        {
            if !audio.devcom.files.iter().any(|f| f.0 == e) {
                let shared = data.share(r.data, id);
                audio.devcom.files.push((e, shared));
            }
            continue;
        }
        let file = load(&path);
        if !audio.devcom.files.iter().any(|f| f.0 == file.entrynum) {
            let id = data.add(Archive::raw_owned(file.bytes));
            audio.devcom.files.push((file.entrynum, id));
        }
    }
    let _ = audio.lb_boot(data);
    audio.lb_reset(data, &bank);
    // `main` after the save data's reset, as on a console's boot (`game::session`): the boot's
    // report reads the clock (`lbTime_GetTimeInSeconds`), and the modes' loop the video
    // interface's DTV status (`VIGetDTVStatus`), before the first scene's preparation
    // (`preloadState`) asks for its first file. ssbm-rs's probe of both disc speeds' boots has
    // the read 32 after the bank's last relay read's ARAM request: the ARAM interrupt's
    // handler (8), the clock (16) and the register (8).
    audio.clock_read(data, super::session::TB_READ);
    audio.clock_read(data, super::session::REG_READ);
    // The first scene's preparation: its preload reads its files one after another, each
    // read's callback starting the next, and the scene waits for the first before its loop
    // ticks.
    audio.devcom.preloads = PRELOADS.to_vec();
    audio.preload_next(data);
    audio.with_clock(data, |c, f| {
        c.wait_until(f, Wait::Preloaded(1));
        c.first_tick(c.now + BootTimes::FIRST_TICK_AFTER_PRELOAD, f);
    });
    let mut r = Running { game, data };
    if settings.playback {
        r.playback_scene_audio(&settings.start);
    }
    r.game.audio.tick_end(r.data);
    // The pad library's queue keeps its newest polls, overwriting the oldest: at a drive's pace
    // the playback scene's wait for its preloads queues more than it holds.
    let qnum = u32::from(r.game.pads.lib.qnum);
    if let Some(c) = &mut r.game.audio.clock {
        c.pads = c.pads.min(qnum);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::gr::StKind;

    #[test]
    fn match_ssm_slots_includes_special_stage_banks() {
        let mut start = super::super::structs::StartMeleeData::default();
        for p in &mut start.players {
            p.ckind =
                super::super::mirror::Narrow::from_raw(super::super::ft::CharacterKind::NONE as i8);
        }

        // Adventure Corneria stages also need falco.ssm (10) and fox.ssm (11) (`0xC00`).
        for st in [StKind::AdventureCorneria, StKind::AdventureCorneria2] {
            start.rules.stkind = super::super::mirror::Narrow::from_raw(st.id() as u16);
            let slots = match_ssm_slots(&start);
            assert!(slots.contains(&10), "{st:?} should include falco.ssm (10)");
            assert!(slots.contains(&11), "{st:?} should include fox.ssm (11)");
        }

        // Corneria217 and Greens229 also need kirby.ssm (14) and kirbytm.ssm (33) (`0x2_0000_4000`).
        for st in [StKind::Corneria217, StKind::Greens229] {
            start.rules.stkind = super::super::mirror::Narrow::from_raw(st.id() as u16);
            let slots = match_ssm_slots(&start);
            assert!(slots.contains(&14), "{st:?} should include kirby.ssm (14)");
            assert!(
                slots.contains(&33),
                "{st:?} should include kirbytm.ssm (33)"
            );
        }
    }
}
