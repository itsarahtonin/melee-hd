// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from @slippi/slippi-js (LGPL-3.0-or-later, v9.1.3): src/stats/common.ts.

//! Action state constants, timers, and state-classification helpers shared by the Slippi stats
//! calculators.

use crate::replay::PostFrame;

/// First playable frame in a Slippi replay (after the countdown finishes).
pub const FIRST_PLAYABLE_FRAME: i32 = -39;

/// Animation / action state IDs and ranges matching `@slippi/slippi-js`.
pub mod state {
    pub const DAMAGE_START: u16 = 0x4b;
    pub const DAMAGE_END: u16 = 0x5b;
    pub const CAPTURE_START: u16 = 0xdf;
    pub const CAPTURE_END: u16 = 0xe8;
    pub const GROUNDED_CONTROL_START: u16 = 0x0e;
    pub const GROUNDED_CONTROL_END: u16 = 0x18;
    pub const SQUAT_START: u16 = 0x27;
    pub const SQUAT_END: u16 = 0x29;
    pub const DOWN_START: u16 = 0xb7;
    pub const DOWN_END: u16 = 0xc6;
    pub const TECH_START: u16 = 0xc7;
    pub const TECH_END: u16 = 0xcc;
    pub const DYING_START: u16 = 0x00;
    pub const DYING_END: u16 = 0x0a;
    pub const CONTROLLED_JUMP_START: u16 = 0x18;
    pub const CONTROLLED_JUMP_END: u16 = 0x22;
    pub const GROUND_ATTACK_START: u16 = 0x2c;
    pub const GROUND_ATTACK_END: u16 = 0x40;
    pub const AERIAL_LANDING_START: u16 = 0x46;
    pub const AERIAL_LANDING_END: u16 = 0x4a;
    pub const ATTACK_FTILT_START: u16 = 0x33;
    pub const ATTACK_FTILT_END: u16 = 0x37;
    pub const ATTACK_FSMASH_START: u16 = 0x3a;
    pub const ATTACK_FSMASH_END: u16 = 0x3e;

    pub const ROLL_FORWARD: u16 = 0xe9;
    pub const ROLL_BACKWARD: u16 = 0xea;
    pub const SPOT_DODGE: u16 = 0xeb;
    pub const AIR_DODGE: u16 = 0xec;
    pub const ACTION_KNEE_BEND: u16 = 0x18;
    pub const TECH_MISS_UP: u16 = 0xb7;
    pub const JAB_RESET_UP: u16 = 0xb9;
    pub const TECH_MISS_DOWN: u16 = 0xbf;
    pub const JAB_RESET_DOWN: u16 = 0xc1;
    pub const NEUTRAL_TECH: u16 = 0xc7;
    pub const FORWARD_TECH: u16 = 0xc8;
    pub const BACKWARD_TECH: u16 = 0xc9;
    pub const WALL_TECH: u16 = 0xca;
    pub const MISSED_WALL_TECH: u16 = 0xf7;
    pub const DASH: u16 = 0x14;
    pub const TURN: u16 = 0x12;
    pub const LANDING_FALL_SPECIAL: u16 = 0x2b;
    pub const FALL: u16 = 0x1d;
    pub const GRAB: u16 = 0xd4;
    pub const DASH_GRAB: u16 = 0xd6;
    pub const CLIFF_CATCH: u16 = 0xfc;
    pub const THROW_FORWARD: u16 = 0xdb;
    pub const THROW_BACK: u16 = 0xdc;
    pub const THROW_UP: u16 = 0xdd;
    pub const THROW_DOWN: u16 = 0xde;
    pub const DAMAGE_FALL: u16 = 0x26;
    pub const ATTACK_JAB1: u16 = 0x2c;
    pub const ATTACK_JAB2: u16 = 0x2d;
    pub const ATTACK_JAB3: u16 = 0x2e;
    pub const ATTACK_JABM: u16 = 0x2f;
    pub const ATTACK_DASH: u16 = 0x32;
    pub const ATTACK_UTILT: u16 = 0x38;
    pub const ATTACK_DTILT: u16 = 0x39;
    pub const ATTACK_USMASH: u16 = 0x3f;
    pub const ATTACK_DSMASH: u16 = 0x40;
    pub const AERIAL_NAIR: u16 = 0x41;
    pub const AERIAL_FAIR: u16 = 0x42;
    pub const AERIAL_BAIR: u16 = 0x43;
    pub const AERIAL_UAIR: u16 = 0x44;
    pub const AERIAL_DAIR: u16 = 0x45;
    pub const AERIAL_NAIR_LANDING: u16 = 0x46;
    pub const AERIAL_FAIR_LANDING: u16 = 0x47;
    pub const AERIAL_BAIR_LANDING: u16 = 0x48;
    pub const AERIAL_UAIR_LANDING: u16 = 0x49;
    pub const AERIAL_DAIR_LANDING: u16 = 0x4a;
    pub const TEETER: u16 = 0xf5;

    pub const TAUNT_LEFT: u16 = 0x108;
    pub const TAUNT_RIGHT: u16 = 0x109;

    // Mr. Game & Watch unique animation IDs.
    pub const GNW_JAB1: u16 = 0x155;
    pub const GNW_JABM: u16 = 0x156;
    pub const GNW_DTILT: u16 = 0x159;
    pub const GNW_FSMASH: u16 = 0x15a;
    pub const GNW_NAIR: u16 = 0x15b;
    pub const GNW_BAIR: u16 = 0x15c;
    pub const GNW_UAIR: u16 = 0x15d;

    // Peach unique forward smash animation IDs.
    pub const PEACH_FSMASH1: u16 = 0x15d;
    pub const PEACH_FSMASH2: u16 = 0x15e;
    pub const PEACH_FSMASH3: u16 = 0x15f;

    // Command grabs.
    pub const BARREL_WAIT: u16 = 0x125;
    pub const COMMAND_GRAB_RANGE1_START: u16 = 0x10a;
    pub const COMMAND_GRAB_RANGE1_END: u16 = 0x130;
    pub const COMMAND_GRAB_RANGE2_START: u16 = 0x147;
    pub const COMMAND_GRAB_RANGE2_END: u16 = 0x152;
}

pub const PUNISH_RESET_FRAMES: u32 = 45;
pub const COMBO_STRING_RESET_FRAMES: u32 = 45;

#[derive(Clone, Copy, Debug)]
pub struct PlayerPair {
    pub player_index: usize,
    pub opponent_index: usize,
}

pub fn singles_pairs(active_ports: &[usize]) -> Vec<PlayerPair> {
    if active_ports.len() != 2 {
        return Vec::new();
    }
    vec![
        PlayerPair {
            player_index: active_ports[0],
            opponent_index: active_ports[1],
        },
        PlayerPair {
            player_index: active_ports[1],
            opponent_index: active_ports[0],
        },
    ]
}

pub fn did_lose_stock(cur: &PostFrame, prev: &PostFrame) -> bool {
    prev.stocks > cur.stocks
}

pub fn is_in_control(s: u16) -> bool {
    let ground = (state::GROUNDED_CONTROL_START..=state::GROUNDED_CONTROL_END).contains(&s);
    let squat = (state::SQUAT_START..=state::SQUAT_END).contains(&s);
    // Matches slippi-js exactly (`state > GROUND_ATTACK_START && state <= GROUND_ATTACK_END`).
    let ground_attack = s > state::GROUND_ATTACK_START && s <= state::GROUND_ATTACK_END;
    let is_grab = s == state::GRAB;
    ground || squat || ground_attack || is_grab
}

pub fn is_teching(s: u16) -> bool {
    (state::TECH_START..=state::TECH_END).contains(&s)
}

pub fn is_down(s: u16) -> bool {
    (state::DOWN_START..=state::DOWN_END).contains(&s)
}

pub fn is_damaged(s: u16) -> bool {
    (state::DAMAGE_START..=state::DAMAGE_END).contains(&s)
        || s == state::DAMAGE_FALL
        || s == state::JAB_RESET_UP
        || s == state::JAB_RESET_DOWN
}

pub fn is_grabbed(s: u16) -> bool {
    (state::CAPTURE_START..=state::CAPTURE_END).contains(&s)
}

pub fn is_command_grabbed(s: u16) -> bool {
    ((state::COMMAND_GRAB_RANGE1_START..=state::COMMAND_GRAB_RANGE1_END).contains(&s)
        || (state::COMMAND_GRAB_RANGE2_START..=state::COMMAND_GRAB_RANGE2_END).contains(&s))
        && s != state::BARREL_WAIT
}

pub fn is_dead(s: u16) -> bool {
    (state::DYING_START..=state::DYING_END).contains(&s)
}

pub fn calc_damage_taken(cur: &PostFrame, prev: &PostFrame) -> f64 {
    f64::from(cur.percent) - f64::from(prev.percent)
}
