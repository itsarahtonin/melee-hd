// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from @slippi/slippi-js (LGPL-3.0-or-later, v9.1.3): src/stats/actions.ts.

//! Action counters (rolls, air dodges, spot dodges, wavedashes, wavelands, dash dances,
//! ledgegrabs, L-cancels, edge cancels, attacks, grabs, throws, and techs) matching
//! `@slippi/slippi-js`'s `ActionsComputer`.

use crate::replay::{Frame, PostFrame};

use super::common::{PlayerPair, state};
use super::moves::aerial_landing_lag;

/// Per-player attack animation counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AttackCounts {
    pub jab1: u32,
    pub jab2: u32,
    pub jab3: u32,
    pub jabm: u32,
    pub dash: u32,
    pub ftilt: u32,
    pub utilt: u32,
    pub dtilt: u32,
    pub fsmash: u32,
    pub usmash: u32,
    pub dsmash: u32,
    pub nair: u32,
    pub fair: u32,
    pub bair: u32,
    pub uair: u32,
    pub dair: u32,
}

/// Per-player movement, defense, L-cancel, grab, throw, and tech counts matching
/// `@slippi/slippi-js`'s `ActionCountsType`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ActionCounts {
    pub wavedash_count: u32,
    pub waveland_count: u32,
    pub air_dodge_count: u32,
    pub dash_dance_count: u32,
    pub spot_dodge_count: u32,
    pub ledgegrab_count: u32,
    pub roll_count: u32,
    pub taunt_count: u32,
    pub edge_cancel_success: u32,
    pub edge_cancel_slow: u32,
    pub l_cancel_success: u32,
    pub l_cancel_fail: u32,
    pub attacks: AttackCounts,
    pub grab_success: u32,
    pub grab_fail: u32,
    pub throw_up: u32,
    pub throw_forward: u32,
    pub throw_back: u32,
    pub throw_down: u32,
    pub ground_tech_away: u32,
    pub ground_tech_in: u32,
    pub ground_tech_neutral: u32,
    pub ground_tech_fail: u32,
    pub wall_tech_success: u32,
    pub wall_tech_fail: u32,
}

#[derive(Default)]
struct PlayerActionState {
    counts: ActionCounts,
    animations: Vec<u16>,
    action_frame_counters: Vec<Option<f32>>,
    positions_y: Vec<f32>,
    last_l_cancel_status: u8,
    last_handled_air_dodge_end_index: Option<usize>,
}

pub struct ActionsComputer {
    /// `(player_port, optional opponent_port for opponent-relative ground tech direction)`.
    entries: Vec<(usize, Option<usize>)>,
    states: [PlayerActionState; 4],
}

impl ActionsComputer {
    pub fn from_singles(pairs: &[PlayerPair]) -> Self {
        Self {
            entries: pairs
                .iter()
                .map(|p| (p.player_index, Some(p.opponent_index)))
                .collect(),
            states: Default::default(),
        }
    }

    pub fn from_ports(ports: &[usize]) -> Self {
        Self {
            entries: ports.iter().map(|&p| (p, None)).collect(),
            states: Default::default(),
        }
    }

    pub fn process_frame(&mut self, frame: &Frame) {
        for &(port, opp_port) in &self.entries {
            let Some(player) = frame.post[port] else {
                continue;
            };
            let opp = opp_port.and_then(|o| frame.post[o]);
            handle_action_compute(&mut self.states[port], &player, opp.as_ref());
        }
    }

    pub fn counts(&self, port: usize) -> ActionCounts {
        self.states[port].counts
    }
}

fn is_miss_ground_tech(anim: u16) -> bool {
    anim == state::TECH_MISS_DOWN || anim == state::TECH_MISS_UP
}

fn is_rolling(anim: u16) -> bool {
    anim == state::ROLL_BACKWARD || anim == state::ROLL_FORWARD
}

fn is_grab_action(anim: u16) -> bool {
    anim > state::GRAB && anim <= state::THROW_DOWN && anim != state::DASH_GRAB
}

fn is_grabbing(anim: u16) -> bool {
    anim == state::GRAB || anim == state::DASH_GRAB
}

fn is_aerial_landing(anim: u16) -> bool {
    (state::AERIAL_LANDING_START..=state::AERIAL_LANDING_END).contains(&anim)
}

fn is_forward_tilt(anim: u16) -> bool {
    (state::ATTACK_FTILT_START..=state::ATTACK_FTILT_END).contains(&anim)
}

fn is_forward_smash(anim: u16) -> bool {
    (state::ATTACK_FSMASH_START..=state::ATTACK_FSMASH_END).contains(&anim)
}

fn is_taunting(anim: u16) -> bool {
    anim == state::TAUNT_LEFT || anim == state::TAUNT_RIGHT
}

fn is_wavedash_initiation(anim: u16) -> bool {
    anim == state::AIR_DODGE
        || (state::CONTROLLED_JUMP_START..=state::CONTROLLED_JUMP_END).contains(&anim)
}

fn prev_animation_length(animations: &[u16]) -> u32 {
    if animations.len() < 2 {
        return 0;
    }
    let start = animations.len() - 2;
    let target = animations[start];
    let mut i = start;
    let mut count = 0u32;
    loop {
        if animations[i] != target {
            break;
        }
        count += 1;
        if i == 0 {
            break;
        }
        i -= 1;
    }
    count
}

fn handle_action_compute(
    st: &mut PlayerActionState,
    player: &PostFrame,
    opponent: Option<&PostFrame>,
) {
    let cur_anim = player.action_state_id;
    let cur_counter = player
        .has_action_state_counter
        .then_some(player.action_state_counter);

    st.animations.push(cur_anim);
    st.action_frame_counters.push(cur_counter);
    st.positions_y.push(player.position_y);

    let len = st.animations.len();
    let prev_anim = (len >= 2).then(|| st.animations[len - 2]);
    let prev_counter = (len >= 2)
        .then(|| st.action_frame_counters[len - 2])
        .flatten();

    let counter_reset = match (prev_counter, cur_counter) {
        (Some(p), Some(c)) => p > c,
        _ => false,
    };
    let is_new_action = prev_anim != Some(cur_anim) || counter_reset;
    if !is_new_action {
        return;
    }

    let c = &mut st.counts;

    // Dash dance: [DASH, TURN, DASH] across the last 3 frames.
    if len >= 3
        && st.animations[len - 3] == state::DASH
        && st.animations[len - 2] == state::TURN
        && st.animations[len - 1] == state::DASH
    {
        c.dash_dance_count += 1;
    }

    if is_rolling(cur_anim) {
        c.roll_count += 1;
    }
    if cur_anim == state::SPOT_DODGE {
        c.spot_dodge_count += 1;
    }
    if cur_anim == state::AIR_DODGE {
        c.air_dodge_count += 1;
    }
    if cur_anim == state::CLIFF_CATCH {
        c.ledgegrab_count += 1;
    }
    if is_taunting(cur_anim) {
        c.taunt_count += 1;
    }

    // Grabs.
    if let Some(prev) = prev_anim {
        if is_grabbing(prev) {
            if is_grab_action(cur_anim) {
                c.grab_success += 1;
            } else {
                c.grab_fail += 1;
            }
        }
        if cur_anim == state::DASH_GRAB && prev == state::ATTACK_DASH {
            c.attacks.dash = c.attacks.dash.saturating_sub(1);
        }
    }

    // Basic attacks.
    match cur_anim {
        state::ATTACK_JAB1 => c.attacks.jab1 += 1,
        state::ATTACK_JAB2 => c.attacks.jab2 += 1,
        state::ATTACK_JAB3 => c.attacks.jab3 += 1,
        state::ATTACK_JABM => c.attacks.jabm += 1,
        state::ATTACK_DASH => c.attacks.dash += 1,
        a if is_forward_tilt(a) => c.attacks.ftilt += 1,
        state::ATTACK_UTILT => c.attacks.utilt += 1,
        state::ATTACK_DTILT => c.attacks.dtilt += 1,
        a if is_forward_smash(a) => c.attacks.fsmash += 1,
        state::ATTACK_USMASH => c.attacks.usmash += 1,
        state::ATTACK_DSMASH => c.attacks.dsmash += 1,
        state::AERIAL_NAIR => c.attacks.nair += 1,
        state::AERIAL_FAIR => c.attacks.fair += 1,
        state::AERIAL_BAIR => c.attacks.bair += 1,
        state::AERIAL_UAIR => c.attacks.uair += 1,
        state::AERIAL_DAIR => c.attacks.dair += 1,
        _ => {}
    }

    // Mr. Game & Watch unique animation IDs (`0x18`).
    if player.internal_char_id == 0x18 {
        match cur_anim {
            state::GNW_JAB1 => c.attacks.jab1 += 1,
            state::GNW_JABM => c.attacks.jabm += 1,
            state::GNW_DTILT => c.attacks.dtilt += 1,
            state::GNW_FSMASH => c.attacks.fsmash += 1,
            state::GNW_NAIR => c.attacks.nair += 1,
            state::GNW_BAIR => c.attacks.bair += 1,
            state::GNW_UAIR => c.attacks.uair += 1,
            _ => {}
        }
    }

    // Peach unique forward smash animation IDs (`0x09`).
    if player.internal_char_id == 0x09
        && matches!(
            cur_anim,
            state::PEACH_FSMASH1 | state::PEACH_FSMASH2 | state::PEACH_FSMASH3
        )
    {
        c.attacks.fsmash += 1;
    }

    // Throws.
    match cur_anim {
        state::THROW_UP => c.throw_up += 1,
        state::THROW_FORWARD => c.throw_forward += 1,
        state::THROW_DOWN => c.throw_down += 1,
        state::THROW_BACK => c.throw_back += 1,
        _ => {}
    }

    // Ground & wall techs.
    if is_miss_ground_tech(cur_anim) {
        c.ground_tech_fail += 1;
    }
    if cur_anim == state::NEUTRAL_TECH {
        c.ground_tech_neutral += 1;
    }
    if let Some(opp) = opponent {
        let opp_dir = if player.position_x > opp.position_x {
            -1.0
        } else {
            1.0
        };
        let facing_opp = player.facing == opp_dir;
        if (cur_anim == state::FORWARD_TECH && facing_opp)
            || (cur_anim == state::BACKWARD_TECH && !facing_opp)
        {
            c.ground_tech_in += 1;
        }
        if (cur_anim == state::BACKWARD_TECH && facing_opp)
            || (cur_anim == state::FORWARD_TECH && !facing_opp)
        {
            c.ground_tech_away += 1;
        }
    }
    if cur_anim == state::WALL_TECH {
        c.wall_tech_success += 1;
    }
    if cur_anim == state::MISSED_WALL_TECH {
        c.wall_tech_fail += 1;
    }

    // L-cancels.
    if is_aerial_landing(cur_anim) {
        match player.l_cancel {
            1 => c.l_cancel_success += 1,
            2 => c.l_cancel_fail += 1,
            _ => {}
        }
    }

    // Edge-canceled aerials.
    if let Some(prev) = prev_anim
        && is_aerial_landing(prev)
        && (cur_anim == state::FALL || cur_anim == state::TEETER)
        && let Some((landing_lag, l_canceled_lag)) =
            aerial_landing_lag(prev, player.internal_char_id)
    {
        let landing_frames = prev_animation_length(&st.animations);
        if landing_frames < l_canceled_lag {
            c.edge_cancel_success += 1;
        } else if landing_frames < landing_lag {
            c.edge_cancel_slow += 1;
        }
        if landing_frames <= l_canceled_lag && st.last_l_cancel_status == 2 {
            c.l_cancel_fail = c.l_cancel_fail.saturating_sub(1);
        }
    }

    // Wavedash & waveland detection.
    handle_action_wavedash(st);

    if player.l_cancel > 0 {
        st.last_l_cancel_status = player.l_cancel;
    }
}

fn handle_action_wavedash(st: &mut PlayerActionState) {
    let len = st.animations.len();
    if len < 2 {
        return;
    }
    let cur_anim = st.animations[len - 1];
    let prev_anim = st.animations[len - 2];
    if cur_anim != state::LANDING_FALL_SPECIAL || !is_wavedash_initiation(prev_anim) {
        return;
    }

    const LOOKBACK: usize = 15;
    let start = len.saturating_sub(LOOKBACK);
    let recent = &st.animations[start..];

    let mut unique = [0u16; LOOKBACK];
    let mut unique_len = 0usize;
    let mut has_air_dodge = false;
    let mut has_knee_bend = false;
    for &anim in recent {
        if anim == state::AIR_DODGE {
            has_air_dodge = true;
        }
        if anim == state::ACTION_KNEE_BEND {
            has_knee_bend = true;
        }
        if !unique[..unique_len].contains(&anim) {
            unique[unique_len] = anim;
            unique_len += 1;
        }
    }

    let air_dodge_end_idx = (start..len)
        .rev()
        .find(|&i| st.animations[i] == state::AIR_DODGE);

    if unique_len == 2 && has_air_dodge {
        if let Some(idx) = air_dodge_end_idx {
            st.last_handled_air_dodge_end_index = Some(idx);
        }
        return;
    }

    if has_air_dodge
        && let Some(idx) = air_dodge_end_idx
        && st
            .last_handled_air_dodge_end_index
            .is_none_or(|prev| idx > prev)
    {
        st.counts.air_dodge_count = st.counts.air_dodge_count.saturating_sub(1);
        st.last_handled_air_dodge_end_index = Some(idx);
    }

    if has_knee_bend {
        let airborne_jump_start = state::CONTROLLED_JUMP_START + 1;
        let jump_frames = recent
            .iter()
            .filter(|&&a| (airborne_jump_start..=state::CONTROLLED_JUMP_END).contains(&a))
            .count();
        let recent_y = &st.positions_y[start..];
        let knee_bend_rel = recent
            .iter()
            .rposition(|&a| a == state::ACTION_KNEE_BEND)
            .expect("has_knee_bend");
        let y_diff = f64::from(recent_y[recent_y.len() - 1]) - f64::from(recent_y[knee_bend_rel]);
        if jump_frames >= 5 && y_diff.abs() > 0.1 {
            st.counts.waveland_count += 1;
        } else {
            st.counts.wavedash_count += 1;
        }
    } else {
        st.counts.waveland_count += 1;
    }
}
