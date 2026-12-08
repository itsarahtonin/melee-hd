// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from @slippi/slippi-js (LGPL-3.0-or-later, v9.1.3): src/stats/combos.ts.

//! Combo string tracking matching `@slippi/slippi-js`'s `ComboComputer`.

use std::collections::BTreeMap;

use crate::replay::{Frame, PostFrame};

use super::common::{
    COMBO_STRING_RESET_FRAMES, PlayerPair, calc_damage_taken, did_lose_stock, is_command_grabbed,
    is_damaged, is_dead, is_down, is_grabbed, is_teching,
};

/// One move (possibly multi-hit, e.g. Fox dair or up-throw) recorded inside a combo or conversion.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MoveHit {
    pub player_index: u8,
    pub frame: i32,
    pub move_id: u8,
    pub hit_count: u32,
    pub damage: f64,
}

/// One combo string matching `@slippi/slippi-js`'s `ComboType`.
#[derive(Clone, Debug, PartialEq)]
pub struct Combo {
    pub victim_port: u8,
    pub attacker_port: u8,
    pub start_frame: i32,
    pub end_frame: Option<i32>,
    pub start_percent: f32,
    pub current_percent: f32,
    pub end_percent: Option<f32>,
    pub moves: Vec<MoveHit>,
    pub did_kill: bool,
}

#[derive(Default)]
struct PairState {
    combo_idx: Option<usize>,
    reset_counter: u32,
    last_hit_animation: Option<u16>,
}

pub struct ComboComputer {
    pairs: Vec<PlayerPair>,
    states: Vec<PairState>,
    combos: Vec<Combo>,
}

impl ComboComputer {
    pub fn new(pairs: Vec<PlayerPair>) -> Self {
        let n = pairs.len();
        Self {
            pairs,
            states: (0..n).map(|_| PairState::default()).collect(),
            combos: Vec::new(),
        }
    }

    pub fn process_frame(
        &mut self,
        frame_num: i32,
        frame: &Frame,
        all_frames: &BTreeMap<i32, Frame>,
    ) {
        let prev_frame = frame_num.checked_sub(1).and_then(|p| all_frames.get(&p));
        for (pair, state) in self.pairs.iter().zip(self.states.iter_mut()) {
            let (Some(player), Some(opp)) = (
                frame.post[pair.player_index],
                frame.post[pair.opponent_index],
            ) else {
                continue;
            };
            let prev_player = prev_frame.and_then(|pf| pf.post[pair.player_index]);
            let prev_opp = prev_frame.and_then(|pf| pf.post[pair.opponent_index]);
            handle_combo_compute(
                frame_num,
                pair,
                state,
                &player,
                &opp,
                prev_player.as_ref(),
                prev_opp.as_ref(),
                &mut self.combos,
            );
        }
    }

    pub fn finish(self) -> Vec<Combo> {
        self.combos
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_combo_compute(
    frame_num: i32,
    pair: &PlayerPair,
    state: &mut PairState,
    player: &PostFrame,
    opp: &PostFrame,
    prev_player: Option<&PostFrame>,
    prev_opp: Option<&PostFrame>,
    combos: &mut Vec<Combo>,
) {
    let opp_state = opp.action_state_id;
    let opp_is_damaged = is_damaged(opp_state);
    let opp_is_grabbed = is_grabbed(opp_state);
    let opp_is_cmd_grabbed = is_command_grabbed(opp_state);
    let opp_damage_taken = prev_opp.map_or(0.0, |p| calc_damage_taken(opp, p));

    let action_changed = Some(player.action_state_id) != state.last_hit_animation;
    let action_counter_reset = action_frame_counter_reset(player, prev_player);
    if action_changed || action_counter_reset {
        state.last_hit_animation = None;
    }

    if opp_is_damaged || opp_is_grabbed || opp_is_cmd_grabbed {
        if state.combo_idx.is_none() {
            let idx = combos.len();
            combos.push(Combo {
                victim_port: pair.opponent_index as u8,
                attacker_port: pair.player_index as u8,
                start_frame: frame_num,
                end_frame: None,
                start_percent: prev_opp.map_or(0.0, |p| p.percent),
                current_percent: opp.percent,
                end_percent: None,
                moves: Vec::new(),
                did_kill: false,
            });
            state.combo_idx = Some(idx);
        }
        if opp_damage_taken != 0.0 {
            let combo = &mut combos[state.combo_idx.expect("active combo")];
            if state.last_hit_animation.is_none() {
                combo.moves.push(MoveHit {
                    player_index: pair.player_index as u8,
                    frame: frame_num,
                    move_id: player.last_attack_landed,
                    hit_count: 0,
                    damage: 0.0,
                });
            }
            if let Some(m) = combo.moves.last_mut() {
                m.hit_count += 1;
                m.damage += opp_damage_taken;
            }
            state.last_hit_animation = prev_player.map(|p| p.action_state_id);
        }
    }

    let Some(combo_idx) = state.combo_idx else {
        return;
    };

    let opp_is_teching = is_teching(opp_state);
    let opp_is_down = is_down(opp_state);
    let opp_lost_stock = prev_opp.is_some_and(|p| did_lose_stock(opp, p));
    let opp_is_dying = is_dead(opp_state);

    let combo = &mut combos[combo_idx];
    if !opp_lost_stock {
        combo.current_percent = opp.percent;
    }

    if opp_is_damaged
        || opp_is_grabbed
        || opp_is_cmd_grabbed
        || opp_is_teching
        || opp_is_down
        || opp_is_dying
    {
        state.reset_counter = 0;
    } else {
        state.reset_counter += 1;
    }

    let mut should_terminate = false;
    if opp_lost_stock {
        combo.did_kill = true;
        should_terminate = true;
    }
    if state.reset_counter > COMBO_STRING_RESET_FRAMES {
        should_terminate = true;
    }
    if should_terminate {
        combo.end_frame = Some(frame_num);
        combo.end_percent = Some(prev_opp.map_or(0.0, |p| p.percent));
        state.combo_idx = None;
    }
}

/// Mirrors `actionCounter < prevActionCounter` in slippi-js, treating missing counters (pre-0.2.0
/// replays) as `undefined` so comparisons evaluate to `false`.
pub(super) fn action_frame_counter_reset(
    player: &PostFrame,
    prev_player: Option<&PostFrame>,
) -> bool {
    if !player.has_action_state_counter {
        return false;
    }
    let prev = match prev_player {
        Some(p) if p.has_action_state_counter => p.action_state_counter,
        Some(_) => return false,
        None => 0.0,
    };
    player.action_state_counter < prev
}
