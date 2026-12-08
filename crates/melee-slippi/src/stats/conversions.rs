// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from @slippi/slippi-js (LGPL-3.0-or-later, v9.1.3): src/stats/conversions.ts.

//! Opening & conversion tracking and neutral/counter-hit/trade classification matching
//! `@slippi/slippi-js`'s `ConversionComputer`.

use std::collections::BTreeMap;

use crate::replay::{Frame, PostFrame};

use super::combos::{MoveHit, action_frame_counter_reset};
use super::common::{
    PUNISH_RESET_FRAMES, PlayerPair, calc_damage_taken, did_lose_stock, is_command_grabbed,
    is_damaged, is_grabbed, is_in_control,
};

/// How a conversion started, matching `@slippi/slippi-js`'s `openingType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpeningType {
    NeutralWin,
    CounterHit,
    Trade,
    Unknown,
}

/// One opening / conversion dealt by `attacker_port` against `victim_port`.
#[derive(Clone, Debug, PartialEq)]
pub struct Conversion {
    pub victim_port: u8,
    pub attacker_port: u8,
    pub start_frame: i32,
    pub end_frame: Option<i32>,
    pub start_percent: f32,
    pub current_percent: f32,
    pub end_percent: Option<f32>,
    pub moves: Vec<MoveHit>,
    pub did_kill: bool,
    pub opening_type: OpeningType,
    /// Victim's stocks remaining immediately after a killing conversion (for UI stock dividers).
    pub remaining_stocks_after_kill: Option<u8>,
}

impl Conversion {
    /// Effective percent at the end of the conversion (`end_percent`, falling back to
    /// `current_percent` if the match ended mid-conversion).
    pub fn final_percent(&self) -> f32 {
        self.end_percent.unwrap_or(self.current_percent)
    }

    /// Damage dealt over the conversion (`final_percent - start_percent`).
    pub fn damage(&self) -> f64 {
        f64::from(self.final_percent()) - f64::from(self.start_percent)
    }
}

#[derive(Default)]
struct PairState {
    conv_idx: Option<usize>,
    reset_counter: u32,
    last_hit_animation: Option<u16>,
}

pub struct ConversionComputer {
    pairs: Vec<PlayerPair>,
    states: Vec<PairState>,
    conversions: Vec<Conversion>,
}

impl ConversionComputer {
    pub fn new(pairs: Vec<PlayerPair>) -> Self {
        let n = pairs.len();
        Self {
            pairs,
            states: (0..n).map(|_| PairState::default()).collect(),
            conversions: Vec::new(),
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
            handle_conversion_compute(
                frame_num,
                pair,
                state,
                &player,
                &opp,
                prev_player.as_ref(),
                prev_opp.as_ref(),
                &mut self.conversions,
            );
        }
    }

    pub fn finish(mut self) -> Vec<Conversion> {
        populate_conversion_types(&mut self.conversions);
        self.conversions
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_conversion_compute(
    frame_num: i32,
    pair: &PlayerPair,
    state: &mut PairState,
    player: &PostFrame,
    opp: &PostFrame,
    prev_player: Option<&PostFrame>,
    prev_opp: Option<&PostFrame>,
    conversions: &mut Vec<Conversion>,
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
        if state.conv_idx.is_none() {
            let idx = conversions.len();
            conversions.push(Conversion {
                victim_port: pair.opponent_index as u8,
                attacker_port: pair.player_index as u8,
                start_frame: frame_num,
                end_frame: None,
                start_percent: prev_opp.map_or(0.0, |p| p.percent),
                current_percent: opp.percent,
                end_percent: None,
                moves: Vec::new(),
                did_kill: false,
                opening_type: OpeningType::Unknown,
                remaining_stocks_after_kill: None,
            });
            state.conv_idx = Some(idx);
        }
        if opp_damage_taken != 0.0 {
            let conv = &mut conversions[state.conv_idx.expect("active conversion")];
            if state.last_hit_animation.is_none() {
                conv.moves.push(MoveHit {
                    player_index: pair.player_index as u8,
                    frame: frame_num,
                    move_id: player.last_attack_landed,
                    hit_count: 0,
                    damage: 0.0,
                });
            }
            if let Some(m) = conv.moves.last_mut() {
                m.hit_count += 1;
                m.damage += opp_damage_taken;
            }
            state.last_hit_animation = prev_player.map(|p| p.action_state_id);
        }
    }

    let Some(conv_idx) = state.conv_idx else {
        return;
    };

    let opp_in_control = is_in_control(opp_state);
    let opp_lost_stock = prev_opp.is_some_and(|p| did_lose_stock(opp, p));

    let conv = &mut conversions[conv_idx];
    if !opp_lost_stock {
        conv.current_percent = opp.percent;
    }

    if opp_is_damaged || opp_is_grabbed || opp_is_cmd_grabbed {
        state.reset_counter = 0;
    }

    let should_start_reset = state.reset_counter == 0 && opp_in_control;
    let should_continue_reset = state.reset_counter > 0;
    if should_start_reset || should_continue_reset {
        state.reset_counter += 1;
    }

    let mut should_terminate = false;
    if opp_lost_stock {
        conv.did_kill = true;
        conv.remaining_stocks_after_kill = Some(opp.stocks);
        should_terminate = true;
    }
    if state.reset_counter > PUNISH_RESET_FRAMES {
        should_terminate = true;
    }
    if should_terminate {
        conv.end_frame = Some(frame_num);
        conv.end_percent = Some(prev_opp.map_or(0.0, |p| p.percent));
        state.conv_idx = None;
    }
}

fn populate_conversion_types(conversions: &mut [Conversion]) {
    let mut grouped: BTreeMap<i32, Vec<usize>> = BTreeMap::new();
    for (idx, conv) in conversions.iter().enumerate() {
        if conv.opening_type == OpeningType::Unknown {
            grouped.entry(conv.start_frame).or_default().push(idx);
        }
    }
    let mut last_end_frame_by_opp: [Option<i32>; 4] = [None; 4];
    for indices in grouped.values() {
        let is_trade = indices.len() >= 2;
        for &idx in indices {
            let victim = usize::from(conversions[idx].victim_port);
            if victim < 4 {
                last_end_frame_by_opp[victim] = conversions[idx].end_frame;
            }
            if is_trade {
                conversions[idx].opening_type = OpeningType::Trade;
                continue;
            }
            let check_port = usize::from(
                conversions[idx]
                    .moves
                    .last()
                    .map_or(conversions[idx].victim_port, |m| m.player_index),
            );
            let opp_end = last_end_frame_by_opp.get(check_port).copied().flatten();
            // Matches JS `oppEndFrame && oppEndFrame > conversion.startFrame`.
            let is_counter = opp_end.is_some_and(|ef| ef != 0 && ef > conversions[idx].start_frame);
            conversions[idx].opening_type = if is_counter {
                OpeningType::CounterHit
            } else {
                OpeningType::NeutralWin
            };
        }
    }
}
