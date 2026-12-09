// SPDX-License-Identifier: GPL-3.0-or-later
// Stats calculators, action-state predicates, move table, and aerial landing-lag data are ported
// from @slippi/slippi-js (LGPL-3.0-or-later, v9.1.3).

//! Full `@slippi/slippi-js`-compatible match statistics computed directly from a parsed
//! [`Replay`]: overall offense/defense/neutral/general metrics, per-player action counts,
//! chronological stocks/kills with kill move and blast-zone direction, openings & conversions,
//! and combos.

pub mod actions;
pub mod combos;
pub mod common;
pub mod conversions;
pub mod inputs;
pub mod moves;
pub mod overall;
pub mod stocks;

use std::collections::HashMap;

use melee_sim::game::slippi::{CodeSet, parse_codes};
use melee_sim::game::state::Rules;
use melee_sim::game::ucf::Ucf;

use crate::playback::playback_codes;
use crate::replay::{GAME_FIRST_FRAME, PostFrame, Replay};

pub use actions::{ActionCounts, AttackCounts};
pub use combos::{Combo, MoveHit};
pub use conversions::{Conversion, OpeningType};
pub use inputs::InputCounts;
pub use moves::{move_name, move_short_name};
pub use overall::CountRatio;
pub use stocks::{KillDirection, Stock};

use actions::ActionsComputer;
use combos::ComboComputer;
use common::{FIRST_PLAYABLE_FRAME, singles_pairs};
use conversions::ConversionComputer;
use inputs::InputComputer;
use overall::{PlayerMeta, generate_overall_stats};
use stocks::StockComputer;

/// How the match ended (`GAME_END` event byte 0, per the Slippi specification).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndMethod {
    /// `0`: Unresolved (Slippi v0.1 / pre-2.0 LRAS or unresolved finish).
    Unresolved,
    /// `1`: Time expired.
    Time,
    /// `2`: Game (stock finish / normal conclusion).
    Game,
    /// `3`: Resolved (Slippi >= 2.0 normal conclusion).
    Resolved,
    /// `7`: No Contest (LRAS).
    NoContest,
    /// Replay ended before a `GAME_END` event was recorded.
    Unfinished,
    /// Any other `GAME_END` method byte.
    Unknown(u8),
}

impl EndMethod {
    fn from_raw(ended: bool, method: Option<u8>) -> Self {
        match (ended, method) {
            (_, Some(0)) => Self::Unresolved,
            (_, Some(1)) => Self::Time,
            (_, Some(2)) => Self::Game,
            (_, Some(3)) => Self::Resolved,
            (_, Some(7)) => Self::NoContest,
            (_, Some(other)) => Self::Unknown(other),
            (false, None) => Self::Unfinished,
            (true, None) => Self::Game,
        }
    }
}

/// Structured summary of the ruleset active in a replay, for localized display in the player UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatchRules {
    Vanilla,
    Recognized {
        /// Slippi code set version (`"3.20"`, `"3.19"`, `"3.16"`, `"3.14"`), or `None` for non-Slippi codes.
        slippi_version: Option<&'static str>,
        /// UCF version string (`"0.84"` or `"0.8"`), if enabled.
        ucf: Option<&'static str>,
        frozen_ps: bool,
        player_codes: bool,
        /// True when unrecognized/modified Gecko codes were skipped via permissive fallback so the
        /// UI clearly distinguishes this replay from a strictly recognized unmodified Slippi match.
        unrecognized_codes: bool,
        pal: bool,
    },
    /// Replay header Slippi version when its Gecko list didn't map to a recognized ruleset.
    SlippiVersion {
        version: [u8; 4],
        /// True when unrecognized/modified Gecko codes were skipped during permissive parsing.
        unrecognized_codes: bool,
        pal: bool,
    },
}

/// One stock lost during the match, ordered chronologically for click-to-seek and seek-bar ticks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StockLoss {
    /// Slippi frame number when the stock count decremented.
    pub frame: i32,
    /// Port (`0..4`) that lost the stock.
    pub victim_port: u8,
    /// Port (`0..4`) credited with the KO, or `None` for a self-destruct / stage KO.
    pub killer_port: Option<u8>,
    /// Stocks remaining for `victim_port` immediately after this loss.
    pub stocks_left: u8,
    /// Victim's damage percent right before the stock was lost.
    pub percent: f32,
    /// Slippi `lastAttackLanded` move ID of the finishing hit, if killed by an opponent move.
    pub kill_move_id: Option<u8>,
    pub self_destruct: bool,
}

/// Complete per-port statistics for one active player in a replay.
#[derive(Clone, Debug, PartialEq)]
pub struct PlayerStats {
    pub port: u8,
    /// External Melee character ID (`CharacterKind`), adjusted for Sheik starts.
    pub character_kind: u8,
    /// CPU level (`1..=9`) for CPU slots, `None` for human players.
    pub cpu_level: Option<u8>,
    pub team_id: u8,
    /// Display name from `GAME_START` if present (UTF-8/Shift-JIS fallback).
    pub display_name: String,
    pub start_stocks: u8,
    pub end_stocks: u8,
    pub end_percent: f32,
    pub kills: u32,
    pub deaths: u32,
    pub self_destructs: u32,
    pub damage_done: f64,
    pub damage_taken: f64,
    pub avg_death_percent: Option<f32>,
    pub conversion_count: u32,
    pub opening_conversion_rate: CountRatio,
    pub openings_per_kill: Option<f64>,
    pub damage_per_opening: Option<f64>,
    pub neutral_wins: CountRatio,
    pub counter_hits: CountRatio,
    pub beneficial_trades: CountRatio,
    pub input_counts: InputCounts,
    /// Total inputs per minute over playable frames (`frame >= -39`), matching `@slippi/slippi-js`.
    pub inputs_per_minute: f64,
    /// Digital button inputs per minute over playable frames, matching `@slippi/slippi-js`.
    pub digital_inputs_per_minute: f64,
    pub actions: ActionCounts,
}

impl PlayerStats {
    /// L-cancel success percentage (`0.0..=100.0`), or `None` when no L-cancel attempts occurred.
    pub fn l_cancel_rate(&self) -> Option<f64> {
        let total = self.actions.l_cancel_success + self.actions.l_cancel_fail;
        (total > 0).then(|| 100.0 * f64::from(self.actions.l_cancel_success) / f64::from(total))
    }
}

/// Complete match statistics computed from a [`Replay`].
#[derive(Clone, Debug, PartialEq)]
pub struct MatchStats {
    pub stage_kind: u16,
    pub version: [u8; 4],
    pub rules: MatchRules,
    pub first_frame: i32,
    pub last_frame: i32,
    pub playable_frames: u32,
    pub end_method: EndMethod,
    pub lras_initiator: Option<u8>,
    pub game_complete: bool,
    pub players: Vec<PlayerStats>,
    pub stocks: Vec<Stock>,
    pub stock_losses: Vec<StockLoss>,
    pub conversions: Vec<Conversion>,
    pub combos: Vec<Combo>,
}

/// Upper frame bound for processing frames during [`MatchStats::from_replay`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FrameBound {
    /// Finished replay or legacy replay without Slippi 3.7+ bookend finalization.
    Unbounded,
    /// Unfinished replay with bookend finalization up through the latest finalized frame.
    UpTo(i32),
    /// Unfinished replay declaring bookend finalization before any `FRAME_BOOKEND` has arrived.
    NoneYet,
}

impl FrameBound {
    fn allows(self, frame: i32) -> bool {
        match self {
            Self::Unbounded => true,
            Self::UpTo(fin) => frame <= fin,
            Self::NoneYet => false,
        }
    }
}

impl MatchStats {
    /// Computes full match statistics directly from a parsed [`Replay`]. Works identically on
    /// [`Replay::parse`], [`Replay::parse_playback`], and [`crate::replay::LiveParser`].
    pub fn from_replay(replay: &Replay) -> Self {
        let stage_kind = header_u16(&replay.header, 0x0E);
        let is_teams = header_u8(&replay.header, 0x08) != 0;
        let first_frame = replay
            .frames
            .keys()
            .next()
            .copied()
            .unwrap_or(GAME_FIRST_FRAME);
        // For unfinished replays with Slippi 3.7+ bookend finalization, stop at the latest
        // finalized frame so provisional rollback frames never leak into stats. Before the first
        // `FRAME_BOOKEND` arrives (`latest_finalized_frame == None`), zero frames are finalized;
        // finished replays and legacy replays without bookend finalization remain unbounded.
        let frame_bound = if replay.game_ended {
            FrameBound::Unbounded
        } else if let Some(fin) = replay.latest_finalized_frame {
            FrameBound::UpTo(fin)
        } else if replay.has_bookend_finalization {
            FrameBound::NoneYet
        } else {
            FrameBound::Unbounded
        };

        let rules = summarize_rules(replay);
        let lras_initiator = replay.lras_initiator;
        let end_method = EndMethod::from_raw(replay.game_ended, replay.game_end_method);
        let game_complete = replay.game_ended;

        // Discover active ports from GAME_START header (`0x60 + 0x24 * port`).
        let mut active = [false; 4];
        let mut active_ports = Vec::new();
        let mut player_metas = Vec::new();
        let mut players_by_port: [Option<PlayerStats>; 4] = Default::default();
        for port in 0..4usize {
            let base = 0x60 + 0x24 * port;
            let slot_type = header_u8(&replay.header, base + 0x01);
            // Slot types: 0 = Human, 1 = CPU, 2 = Demo, 3 = None.
            if slot_type >= 3 {
                continue;
            }
            active[port] = true;
            active_ports.push(port);
            let mut character_kind = header_u8(&replay.header, base);
            // External Zelda is 18, Sheik is 19.
            if character_kind == 18 && replay.sheik_start[port] {
                character_kind = 19;
            }
            let start_stocks = header_u8(&replay.header, base + 0x02);
            let team_id = header_u8(&replay.header, base + 0x09);
            let cpu_level = (slot_type == 1).then(|| header_u8(&replay.header, base + 0x0F));
            let display_name = replay.player_display_name(port).unwrap_or_default();
            player_metas.push(PlayerMeta { port, team_id });
            players_by_port[port] = Some(PlayerStats {
                port: port as u8,
                character_kind,
                cpu_level,
                team_id,
                display_name,
                start_stocks,
                end_stocks: start_stocks,
                end_percent: 0.0,
                kills: 0,
                deaths: 0,
                self_destructs: 0,
                damage_done: 0.0,
                damage_taken: 0.0,
                avg_death_percent: None,
                conversion_count: 0,
                opening_conversion_rate: CountRatio::default(),
                openings_per_kill: None,
                damage_per_opening: None,
                neutral_wins: CountRatio::default(),
                counter_hits: CountRatio::default(),
                beneficial_trades: CountRatio::default(),
                input_counts: InputCounts::default(),
                inputs_per_minute: 0.0,
                digital_inputs_per_minute: 0.0,
                actions: ActionCounts::default(),
            });
        }

        let is_singles = active_ports.len() == 2;
        let pairs = singles_pairs(&active_ports);

        let mut actions_comp = if is_singles {
            ActionsComputer::from_singles(&pairs)
        } else {
            ActionsComputer::from_ports(&active_ports)
        };
        let mut combo_comp = ComboComputer::new(pairs.clone());
        let mut conversion_comp = ConversionComputer::new(pairs);
        let mut input_comp = InputComputer::new(&active_ports);
        let mut stock_comp = StockComputer::new(&active_ports);

        let mut prev_post: [Option<PostFrame>; 4] = [None; 4];
        let mut damage_taken = [0.0f64; 4];
        let mut ffa_damage_done = [0.0f64; 4];
        let mut ffa_kills = [0u32; 4];
        let mut ffa_last_hit: [Option<(u8, Option<u8>)>; 4] = [None; 4];
        let mut ffa_last_hit_on_death: HashMap<(i32, u8), (Option<u8>, Option<u8>)> =
            HashMap::new();
        let mut last_processed_frame: Option<i32> = None;

        if is_singles {
            // Walk sequential completed frames starting at `first_frame` (normally -123),
            // matching `@slippi/slippi-js`'s `Stats.process()`, stopping at the finalization
            // boundary on unfinished replays or at the first missing/incomplete frame.
            let mut idx = first_frame;
            while frame_bound.allows(idx) {
                let Some(frame) = replay.frames.get(&idx) else {
                    break;
                };
                if !active_ports.iter().all(|&p| frame.post[p].is_some()) {
                    break;
                }
                actions_comp.process_frame(frame);
                combo_comp.process_frame(idx, frame, &replay.frames);
                conversion_comp.process_frame(idx, frame, &replay.frames);
                input_comp.process_frame(idx, frame, &replay.frames);
                stock_comp.process_frame(idx, frame, &replay.frames);

                for &port in &active_ports {
                    if let Some(cur) = frame.post[port] {
                        if let Some(prev) = prev_post[port]
                            && cur.stocks == prev.stocks
                            && cur.percent > prev.percent
                        {
                            damage_taken[port] += f64::from(cur.percent) - f64::from(prev.percent);
                        }
                        if let Some(ps) = &mut players_by_port[port] {
                            ps.end_stocks = cur.stocks;
                            ps.end_percent = cur.percent;
                        }
                        prev_post[port] = Some(cur);
                    }
                }
                last_processed_frame = Some(idx);
                let Some(next) = idx.checked_add(1) else {
                    break;
                };
                idx = next;
            }
        } else {
            // Non-singles (1P / 3P / 4P): still compute inputs, stocks, actions, damage, and KOs.
            for (&idx, frame) in &replay.frames {
                if !frame_bound.allows(idx) {
                    break;
                }
                if !active_ports.iter().any(|&p| frame.post[p].is_some()) {
                    continue;
                }
                actions_comp.process_frame(frame);
                input_comp.process_frame(idx, frame, &replay.frames);
                stock_comp.process_frame(idx, frame, &replay.frames);

                for &port in &active_ports {
                    if let Some(cur) = frame.post[port] {
                        let cur_att = resolve_attacker(cur.last_hit_by, port, &active);
                        if cur_att.is_none() {
                            ffa_last_hit[port] = None;
                        }
                        if let Some(prev) = prev_post[port] {
                            let took_damage =
                                cur.stocks == prev.stocks && cur.percent > prev.percent;
                            if took_damage {
                                let delta = f64::from(cur.percent) - f64::from(prev.percent);
                                damage_taken[port] += delta;
                                if let Some(att) = cur_att {
                                    ffa_damage_done[usize::from(att)] += delta;
                                }
                            }
                            let in_hit_state = common::is_damaged(cur.action_state_id)
                                || common::is_grabbed(cur.action_state_id)
                                || common::is_command_grabbed(cur.action_state_id);
                            let entered_hit = in_hit_state
                                && (cur.action_state_id != prev.action_state_id
                                    || cur.last_hit_by != prev.last_hit_by
                                    || (cur.has_action_state_counter
                                        && prev.has_action_state_counter
                                        && cur.action_state_counter < prev.action_state_counter));
                            if cur.stocks == prev.stocks
                                && (took_damage || entered_hit)
                                && let Some(att) = cur_att
                            {
                                let observed_move = frame.post[usize::from(att)]
                                    .map(|kp| kp.last_attack_landed)
                                    .filter(|&m| m != 0);
                                ffa_last_hit[port] = Some((att, observed_move));
                            }
                            if cur.stocks < prev.stocks {
                                let kill_move = cur_att.and_then(|k| {
                                    ffa_last_hit[port]
                                        .filter(|&(att, _)| att == k)
                                        .and_then(|(_, m)| m)
                                });
                                if let Some(k) = cur_att {
                                    ffa_kills[usize::from(k)] += 1;
                                }
                                ffa_last_hit_on_death
                                    .entry((idx, port as u8))
                                    .or_insert((cur_att, kill_move));
                                ffa_last_hit[port] = None;
                            }
                        } else if let Some(att) = cur_att
                            && (common::is_damaged(cur.action_state_id)
                                || common::is_grabbed(cur.action_state_id)
                                || common::is_command_grabbed(cur.action_state_id))
                        {
                            let observed_move = frame.post[usize::from(att)]
                                .map(|kp| kp.last_attack_landed)
                                .filter(|&m| m != 0);
                            ffa_last_hit[port] = Some((att, observed_move));
                        }
                        if let Some(ps) = &mut players_by_port[port] {
                            ps.end_stocks = cur.stocks;
                            ps.end_percent = cur.percent;
                        }
                        prev_post[port] = Some(cur);
                    }
                }
                last_processed_frame = Some(idx);
            }
        }

        // Use the exact last processed frame endpoint for duration, playable frames, and IPM/APM.
        let last_frame = last_processed_frame.unwrap_or(first_frame);
        let playable_frames = match last_processed_frame {
            Some(lf) if lf >= FIRST_PLAYABLE_FRAME => {
                (i64::from(lf) - i64::from(FIRST_PLAYABLE_FRAME)).clamp(0, i64::from(u32::MAX))
                    as u32
            }
            _ => 0,
        };

        let mut stocks = stock_comp.finish();
        let conversions = conversion_comp.finish();
        let combos = combo_comp.finish();

        let mut inputs_by_port = [InputCounts::default(); 4];
        for &port in &active_ports {
            inputs_by_port[port] = input_comp.counts(port);
        }

        let overall_by_port = generate_overall_stats(
            &player_metas,
            is_teams,
            &inputs_by_port,
            &conversions,
            playable_frames,
        );

        // Enrich ended stocks with killer port, finishing move ID, and self-destruct flag in O(S + C).
        let singles_kill_map: HashMap<(i32, u8), (u8, Option<u8>)> = if is_singles {
            let mut map = HashMap::with_capacity(conversions.len());
            for c in &conversions {
                if c.did_kill
                    && let Some(ef) = c.end_frame
                {
                    map.entry((ef, c.victim_port))
                        .or_insert_with(|| (c.attacker_port, c.moves.last().map(|m| m.move_id)));
                }
            }
            map
        } else {
            HashMap::new()
        };
        for stock in &mut stocks {
            let Some(end_frame) = stock.end_frame else {
                continue;
            };
            if is_singles {
                if let Some(&(attacker_port, kill_move_id)) =
                    singles_kill_map.get(&(end_frame, stock.victim_port))
                {
                    stock.killer_port = Some(attacker_port);
                    stock.kill_move_id = kill_move_id;
                    stock.self_destruct = false;
                } else {
                    stock.killer_port = None;
                    stock.kill_move_id = None;
                    stock.self_destruct = true;
                }
            } else if let Some(&(killer, kill_move)) =
                ffa_last_hit_on_death.get(&(end_frame, stock.victim_port))
            {
                stock.killer_port = killer;
                stock.kill_move_id = kill_move;
                stock.self_destruct = killer.is_none();
            } else {
                stock.self_destruct = true;
            }
        }

        // Chronological stock-loss summary list for seek-bar tick markers.
        let mut stock_losses: Vec<StockLoss> = stocks
            .iter()
            .filter_map(|s| {
                let frame = s.end_frame?;
                Some(StockLoss {
                    frame,
                    victim_port: s.victim_port,
                    killer_port: s.killer_port,
                    stocks_left: s.stocks_left,
                    percent: s.end_percent.unwrap_or(s.current_percent),
                    kill_move_id: s.kill_move_id,
                    self_destruct: s.self_destruct,
                })
            })
            .collect();
        stock_losses.sort_by_key(|l| (l.frame, l.victim_port));

        let mut death_count = [0u32; 4];
        let mut sd_count = [0u32; 4];
        let mut death_pct_sum = [0.0f64; 4];
        for s in &stocks {
            if s.end_frame.is_some() {
                let p = usize::from(s.victim_port);
                if p < 4 {
                    death_count[p] += 1;
                    if s.self_destruct {
                        sd_count[p] += 1;
                    }
                    death_pct_sum[p] += f64::from(s.end_percent.unwrap_or(s.current_percent));
                }
            }
        }

        let mut players = Vec::new();
        for port in 0..4usize {
            if let Some(mut ps) = players_by_port[port].take() {
                let ov = overall_by_port[port];
                ps.deaths = death_count[port];
                ps.self_destructs = sd_count[port];
                ps.damage_taken = damage_taken[port];
                if ps.deaths > 0 {
                    ps.avg_death_percent =
                        Some((death_pct_sum[port] / f64::from(ps.deaths)) as f32);
                }
                ps.input_counts = inputs_by_port[port];
                ps.inputs_per_minute = ov.inputs_per_minute;
                ps.digital_inputs_per_minute = ov.digital_inputs_per_minute;
                ps.actions = actions_comp.counts(port);
                if is_singles {
                    ps.kills = ov.kill_count;
                    ps.damage_done = ov.total_damage;
                    ps.conversion_count = ov.conversion_count;
                    ps.opening_conversion_rate = ov.successful_conversions;
                    ps.openings_per_kill = ov.openings_per_kill;
                    ps.damage_per_opening = ov.damage_per_opening;
                    ps.neutral_wins = ov.neutral_wins;
                    ps.counter_hits = ov.counter_hits;
                    ps.beneficial_trades = ov.beneficial_trades;
                } else {
                    ps.kills = ffa_kills[port];
                    ps.damage_done = ffa_damage_done[port];
                }
                players.push(ps);
            }
        }

        Self {
            stage_kind,
            version: replay.version,
            rules,
            first_frame,
            last_frame,
            playable_frames,
            end_method,
            lras_initiator,
            game_complete,
            players,
            stocks,
            stock_losses,
            conversions,
            combos,
        }
    }

    /// Match duration formatted as `M:SS`.
    pub fn duration_text(&self) -> String {
        let frames = (i64::from(self.last_frame) - i64::from(self.first_frame) + 1).max(0);
        let secs = frames / 60;
        format!("{}:{:02}", secs / 60, secs % 60)
    }
}

fn resolve_attacker(last_hit_by: u8, victim_port: usize, active: &[bool; 4]) -> Option<u8> {
    if last_hit_by < 4
        && usize::from(last_hit_by) != victim_port
        && active[usize::from(last_hit_by)]
    {
        Some(last_hit_by)
    } else {
        None
    }
}

fn header_u8(header: &[u32], offset: usize) -> u8 {
    let Some(&word) = header.get(offset / 4) else {
        return 0;
    };
    word.to_be_bytes()[offset % 4]
}

fn header_u16(header: &[u32], offset: usize) -> u16 {
    u16::from_be_bytes([header_u8(header, offset), header_u8(header, offset + 1)])
}

fn summarize_rules(replay: &Replay) -> MatchRules {
    let pal = replay.is_pal != 0;
    let applied = parse_codes(&playback_codes(&replay.gecko_codes));
    let (rules, unrecognized_codes) = match Rules::from_codes(&applied) {
        Ok(rules) if rules == Rules::VANILLA => return MatchRules::Vanilla,
        Ok(rules) => (Some(rules), false),
        Err(_) => {
            let (permissive, warnings) = Rules::from_codes_permissive(&applied);
            (
                (permissive != Rules::VANILLA).then_some(permissive),
                !warnings.is_empty(),
            )
        }
    };
    match rules {
        Some(rules) => {
            let slippi_version = rules.is_slippi().then_some(match rules.code_set() {
                CodeSet::V3_20 => "3.20",
                CodeSet::V3_19 => "3.19",
                CodeSet::V3_16 => "3.16",
                CodeSet::V3_14 => "3.14",
            });
            let ucf = match rules.ucf() {
                Ucf::Off => None,
                Ucf::V0_8 => Some("0.8"),
                Ucf::V0_84 => Some("0.84"),
            };
            MatchRules::Recognized {
                slippi_version,
                ucf,
                frozen_ps: rules.stadium_frozen(),
                player_codes: rules.has_player_codes(),
                unrecognized_codes,
                pal,
            }
        }
        None => MatchRules::SlippiVersion {
            version: replay.version,
            unrecognized_codes,
            pal,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replay::{Frame, LiveParser, PlayerFrame};
    use common::state;

    #[test]
    fn computes_stock_losses_damage_l_cancels_and_ipm() {
        let mut r = Replay {
            version: [3, 20, 0, 0],
            header: vec![0u32; 78],
            game_ended: true,
            game_end_method: Some(7),
            lras_initiator: Some(1),
            ..Default::default()
        };
        // Stage = Battlefield (31) at offset 0x0E (word 3, low 16 bits).
        r.header[3] = 31;
        // Port 0: Fox (2), Human (0), 4 stocks.
        r.header[0x60 / 4] = u32::from_be_bytes([2, 0, 4, 0]);
        // Port 1: Marth (9), CPU (1), 4 stocks, level 9 at +0x0F.
        r.header[(0x60 + 0x24) / 4] = u32::from_be_bytes([9, 1, 4, 0]);
        r.header[(0x60 + 0x24 + 0x0C) / 4] = u32::from_be_bytes([0, 0, 0, 9]);
        // Ports 2 and 3: empty (slot_type = 3).
        r.header[(0x60 + 0x24 * 2) / 4] = u32::from_be_bytes([0, 3, 0, 0]);
        r.header[(0x60 + 0x24 * 3) / 4] = u32::from_be_bytes([0, 3, 0, 0]);
        r.display_names[0][..5].copy_from_slice(b"Sarah");

        let post = |anim: u16, percent: f32, attack: u8, stocks: u8, l_cancel: u8| PostFrame {
            internal_char_id: 0x01,
            action_state_id: anim,
            percent,
            last_attack_landed: attack,
            stocks,
            l_cancel,
            ..Default::default()
        };

        let mut frame = |idx: i32, p0: PostFrame, p1: PostFrame, pf0: PlayerFrame| {
            r.frames.insert(
                idx,
                Frame {
                    players: [Some(pf0), Some(PlayerFrame::default()), None, None],
                    post: [Some(p0), Some(p1), None, None],
                    complete: true,
                    ..Default::default()
                },
            );
        };

        // Frame 0: both idle at 0%, 4 stocks.
        frame(
            0,
            post(0x0E, 0.0, 0, 4, 0),
            post(0x0E, 0.0, 0, 4, 0),
            PlayerFrame::default(),
        );
        // Frame 1: P0 hits P1 with nair (13) for 12% and lands an L-cancel; P0 presses A.
        frame(
            1,
            post(state::AERIAL_NAIR_LANDING, 0.0, 13, 4, 1),
            post(state::DAMAGE_START, 12.0, 0, 4, 0),
            PlayerFrame {
                physical_buttons: 0x0100,
                ..Default::default()
            },
        );
        // Frame 2: P0 hits P1 with upsmash (11) to 85% and misses an L-cancel on fair landing;
        // P0 flicks stick right.
        frame(
            2,
            post(state::AERIAL_FAIR_LANDING, 0.0, 11, 4, 2),
            post(state::DAMAGE_START, 85.0, 0, 4, 0),
            PlayerFrame {
                joystick_x: 0.9,
                ..Default::default()
            },
        );
        // Frame 3: P1 loses a stock (KO'd upward by P0 at 85%).
        frame(
            3,
            post(0x0E, 0.0, 11, 4, 0),
            post(0x07, 0.0, 0, 3, 0),
            PlayerFrame::default(),
        );
        // Frame 4: P0 self-destructs downward (no active opponent conversion).
        frame(
            4,
            post(0x00, 0.0, 0, 3, 0),
            post(0x07, 0.0, 0, 3, 0),
            PlayerFrame::default(),
        );

        let stats = MatchStats::from_replay(&r);
        assert_eq!(stats.stage_kind, 31);
        assert_eq!(stats.end_method, EndMethod::NoContest);
        assert_eq!(stats.lras_initiator, Some(1));
        assert_eq!(stats.players.len(), 2);

        let p0 = &stats.players[0];
        assert_eq!(p0.display_name, "Sarah");
        assert_eq!(p0.kills, 1);
        assert_eq!(p0.deaths, 1);
        assert_eq!(p0.self_destructs, 1);
        assert!((p0.damage_done - 85.0).abs() < 0.01);
        assert_eq!(p0.actions.l_cancel_success, 1);
        assert_eq!(p0.actions.l_cancel_fail, 1);
        assert!((p0.l_cancel_rate().unwrap() - 50.0).abs() < 0.01);
        assert_eq!(p0.input_counts.buttons, 1);
        assert_eq!(p0.input_counts.joystick, 1);
        assert_eq!(p0.input_counts.total, 2);
        assert!(p0.inputs_per_minute > 100.0);
        assert!(p0.digital_inputs_per_minute > 50.0);

        let p1 = &stats.players[1];
        assert_eq!(p1.cpu_level, Some(9));
        assert_eq!(p1.kills, 0);
        assert_eq!(p1.deaths, 1);
        assert_eq!(p1.self_destructs, 0);
        assert!((p1.damage_taken - 85.0).abs() < 0.01);
        assert!((p1.avg_death_percent.unwrap() - 85.0).abs() < 0.01);

        assert_eq!(stats.stock_losses.len(), 2);
        assert_eq!(stats.stock_losses[0].victim_port, 1);
        assert_eq!(stats.stock_losses[0].killer_port, Some(0));
        assert_eq!(stats.stock_losses[0].kill_move_id, Some(11));
        assert!(!stats.stock_losses[0].self_destruct);
        assert_eq!(stats.stock_losses[1].victim_port, 0);
        assert_eq!(stats.stock_losses[1].killer_port, None);
        assert_eq!(stats.stock_losses[1].kill_move_id, None);
        assert!(stats.stock_losses[1].self_destruct);

        let p1_lost_stock = stats
            .stocks
            .iter()
            .find(|s| s.victim_port == 1 && s.end_frame == Some(3))
            .expect("P1 lost stock");
        assert_eq!(p1_lost_stock.kill_move_id, Some(11));
        assert_eq!(p1_lost_stock.kill_direction, Some(KillDirection::Up));
        assert_eq!(move_name(11), Some("Up Smash"));
    }

    #[test]
    fn end_method_matches_slippi_spec_codes() {
        assert_eq!(EndMethod::from_raw(true, Some(0)), EndMethod::Unresolved);
        assert_eq!(EndMethod::from_raw(true, Some(1)), EndMethod::Time);
        assert_eq!(EndMethod::from_raw(true, Some(2)), EndMethod::Game);
        assert_eq!(EndMethod::from_raw(true, Some(3)), EndMethod::Resolved);
        assert_eq!(EndMethod::from_raw(true, Some(7)), EndMethod::NoContest);
        assert_eq!(EndMethod::from_raw(false, None), EndMethod::Unfinished);
    }

    #[test]
    fn parse_playback_and_live_parser_produce_identical_stats_on_real_replay() {
        let path = melee_local_data::bench_replay("ganon-captain-fd");
        let bytes = std::fs::read(&path).expect("benchmark replay");
        let full = Replay::parse(&bytes).expect("full parse");
        let playback = Replay::parse_playback(&bytes).expect("playback parse");
        let (live, _) = LiveParser::start(&bytes).expect("live parse");
        assert!(playback.events.is_empty());

        let full_stats = MatchStats::from_replay(&full);
        let play_stats = MatchStats::from_replay(&playback);
        let live_stats = MatchStats::from_replay(&live);
        assert_eq!(full_stats, play_stats);
        assert_eq!(full_stats, live_stats);
        assert_eq!(play_stats.players.len(), 2);
        assert!(!play_stats.stock_losses.is_empty());
        assert!(!play_stats.conversions.is_empty());
        assert!(!play_stats.combos.is_empty());
        assert!(play_stats.players.iter().all(|p| p.inputs_per_minute > 0.0));
        assert!(
            play_stats
                .players
                .iter()
                .all(|p| p.digital_inputs_per_minute > 0.0)
        );
    }

    #[test]
    fn decodes_shift_jis_fullwidth_display_name() {
        // Shift-JIS for "A1 "
        let raw = [0x82, 0x60, 0x82, 0x50, 0x81, 0x40, 0x00];
        assert_eq!(crate::replay::decode_display_name(&raw), "A1");
    }

    #[test]
    fn kill_direction_and_move_names_match_slippi() {
        assert_eq!(
            KillDirection::from_action_state(0),
            Some(KillDirection::Down)
        );
        assert_eq!(
            KillDirection::from_action_state(1),
            Some(KillDirection::Left)
        );
        assert_eq!(
            KillDirection::from_action_state(2),
            Some(KillDirection::Right)
        );
        assert_eq!(KillDirection::from_action_state(7), Some(KillDirection::Up));
        assert_eq!(
            KillDirection::from_action_state(10),
            Some(KillDirection::Up)
        );
        assert_eq!(KillDirection::from_action_state(11), None);
        assert_eq!(move_name(13), Some("Neutral Air"));
        assert_eq!(move_name(15), Some("Back Air"));
        assert_eq!(move_name(21), Some("Down B"));
        assert_eq!(move_name(55), Some("Up Throw"));
        assert_eq!(move_name(0), None);
    }

    #[test]
    fn bench_replays_match_slippi_js_reference_values() {
        let path = melee_local_data::bench_replay("fox-fox-fd");
        let bytes = std::fs::read(&path).expect("fox-fox-fd replay");
        let replay = Replay::parse_playback(&bytes).expect("playback parse");
        let stats = MatchStats::from_replay(&replay);

        assert_eq!(stats.last_frame, 15451);
        assert_eq!(stats.playable_frames, 15490);
        assert_eq!(stats.stocks.len(), 8);
        assert_eq!(stats.conversions.len(), 89);
        assert_eq!(stats.combos.len(), 104);

        let p0 = &stats.players[0];
        assert_eq!(p0.kills, 4);
        assert!((p0.damage_done - 609.09).abs() < 0.02);
        assert_eq!(
            p0.opening_conversion_rate,
            CountRatio {
                count: 29,
                total: 44
            }
        );
        assert!((p0.openings_per_kill.unwrap() - 11.0).abs() < 1e-6);
        assert_eq!(
            p0.neutral_wins,
            CountRatio {
                count: 20,
                total: 36
            }
        );
        assert_eq!(
            p0.counter_hits,
            CountRatio {
                count: 22,
                total: 50
            }
        );
        assert_eq!(p0.beneficial_trades, CountRatio { count: 1, total: 1 });
        assert_eq!(p0.input_counts.buttons, 979);
        assert_eq!(p0.input_counts.triggers, 197);
        assert_eq!(p0.input_counts.joystick, 644);
        assert_eq!(p0.input_counts.total, 1820);
        assert_eq!(p0.actions.roll_count, 17);
        assert_eq!(p0.actions.ledgegrab_count, 2);
        assert_eq!(p0.actions.l_cancel_fail, 16);

        let p1 = &stats.players[1];
        assert_eq!(p1.kills, 3);
        assert!((p1.damage_done - 470.87).abs() < 0.02);
        assert_eq!(
            p1.opening_conversion_rate,
            CountRatio {
                count: 29,
                total: 45
            }
        );
        assert_eq!(p1.beneficial_trades, CountRatio { count: 0, total: 1 });
        assert_eq!(p1.input_counts.total, 2167);
        assert_eq!(p1.actions.roll_count, 22);
        assert_eq!(p1.actions.air_dodge_count, 1);
    }

    /// Differential test helper invoked with `MELEE_STATS_DUMP_SLP=/path/to/file.slp --ignored --nocapture`
    /// to emit JSON comparable field-for-field against `@slippi/slippi-js`.
    #[test]
    #[ignore]
    fn dump_stats_json_for_oracle() {
        use std::fmt::Write;
        let paths: Vec<String> = match std::env::var("MELEE_STATS_DUMP_SLP") {
            Ok(p) if !p.is_empty() => p.split(';').map(str::to_owned).collect(),
            _ => [
                "fox-fox-fd",
                "fox-marth-bf",
                "fox-marth-fd",
                "fox-marth-ps",
                "ganon-captain-fd",
                "ics-peach-ps",
            ]
            .into_iter()
            .map(|name| melee_local_data::bench_replay(name).display().to_string())
            .collect(),
        };

        let mut out = String::from("[");
        for (i, path) in paths.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let bytes = std::fs::read(path).expect("read slp");
            let replay = Replay::parse_playback(&bytes).expect("parse playback");
            let s = MatchStats::from_replay(&replay);
            let _ = write!(
                out,
                "{{\"file\":{:?},\"lastFrame\":{},\"playableFrameCount\":{},\"gameComplete\":{},",
                path, s.last_frame, s.playable_frames, s.game_complete
            );

            out.push_str("\"overall\":[");
            for (pi, p) in s.players.iter().enumerate() {
                if pi > 0 {
                    out.push(',');
                }
                let opt_f64 = |v: Option<f64>| match v {
                    Some(x) => format!("{x:.12}"),
                    None => "null".to_owned(),
                };
                let _ = write!(
                    out,
                    "{{\"playerIndex\":{},\"killCount\":{},\"totalDamage\":{:.12},\"conversionCount\":{},\"successfulConversions\":[{},{}],\"openingsPerKill\":{},\"damagePerOpening\":{},\"neutralWinRatio\":[{},{}],\"counterHitRatio\":[{},{}],\"beneficialTradeRatio\":[{},{}],\"inputsPerMinute\":{:.12},\"digitalInputsPerMinute\":{:.12},\"inputCounts\":{{\"buttons\":{},\"triggers\":{},\"cstick\":{},\"joystick\":{},\"total\":{}}}}}",
                    p.port,
                    p.kills,
                    p.damage_done,
                    p.conversion_count,
                    p.opening_conversion_rate.count,
                    p.opening_conversion_rate.total,
                    opt_f64(p.openings_per_kill),
                    opt_f64(p.damage_per_opening),
                    p.neutral_wins.count,
                    p.neutral_wins.total,
                    p.counter_hits.count,
                    p.counter_hits.total,
                    p.beneficial_trades.count,
                    p.beneficial_trades.total,
                    p.inputs_per_minute,
                    p.digital_inputs_per_minute,
                    p.input_counts.buttons,
                    p.input_counts.triggers,
                    p.input_counts.cstick,
                    p.input_counts.joystick,
                    p.input_counts.total,
                );
            }

            out.push_str("],\"actionCounts\":[");
            for (pi, p) in s.players.iter().enumerate() {
                if pi > 0 {
                    out.push(',');
                }
                let a = p.actions;
                let _ = write!(
                    out,
                    "{{\"playerIndex\":{},\"wavedashCount\":{},\"wavelandCount\":{},\"airDodgeCount\":{},\"dashDanceCount\":{},\"spotDodgeCount\":{},\"ledgegrabCount\":{},\"rollCount\":{},\"tauntCount\":{},\"edgeCancelCount\":[{},{}],\"lCancelCount\":[{},{}],\"grabCount\":[{},{}],\"throwCount\":[{},{},{},{}],\"groundTechCount\":[{},{},{},{}],\"wallTechCount\":[{},{}],\"attackCount\":[{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}]}}",
                    p.port,
                    a.wavedash_count,
                    a.waveland_count,
                    a.air_dodge_count,
                    a.dash_dance_count,
                    a.spot_dodge_count,
                    a.ledgegrab_count,
                    a.roll_count,
                    a.taunt_count,
                    a.edge_cancel_success,
                    a.edge_cancel_slow,
                    a.l_cancel_success,
                    a.l_cancel_fail,
                    a.grab_success,
                    a.grab_fail,
                    a.throw_up,
                    a.throw_forward,
                    a.throw_back,
                    a.throw_down,
                    a.ground_tech_away,
                    a.ground_tech_in,
                    a.ground_tech_neutral,
                    a.ground_tech_fail,
                    a.wall_tech_success,
                    a.wall_tech_fail,
                    a.attacks.jab1,
                    a.attacks.jab2,
                    a.attacks.jab3,
                    a.attacks.jabm,
                    a.attacks.dash,
                    a.attacks.ftilt,
                    a.attacks.utilt,
                    a.attacks.dtilt,
                    a.attacks.fsmash,
                    a.attacks.usmash,
                    a.attacks.dsmash,
                    a.attacks.nair,
                    a.attacks.fair,
                    a.attacks.bair,
                    a.attacks.uair,
                    a.attacks.dair,
                );
            }

            out.push_str("],\"stocks\":[");
            for (si, st) in s.stocks.iter().enumerate() {
                if si > 0 {
                    out.push(',');
                }
                let opt_i32 =
                    |v: Option<i32>| v.map_or_else(|| "null".to_owned(), |x| x.to_string());
                let opt_u16 =
                    |v: Option<u16>| v.map_or_else(|| "null".to_owned(), |x| x.to_string());
                let opt_f32 =
                    |v: Option<f32>| v.map_or_else(|| "null".to_owned(), |x| format!("{x:.6}"));
                let _ = write!(
                    out,
                    "{{\"playerIndex\":{},\"startFrame\":{},\"endFrame\":{},\"startPercent\":{:.6},\"endPercent\":{},\"currentPercent\":{:.6},\"count\":{},\"deathAnimation\":{}}}",
                    st.victim_port,
                    st.start_frame,
                    opt_i32(st.end_frame),
                    st.start_percent,
                    opt_f32(st.end_percent),
                    st.current_percent,
                    st.count,
                    opt_u16(st.death_animation),
                );
            }

            out.push_str("],\"conversions\":[");
            for (ci, c) in s.conversions.iter().enumerate() {
                if ci > 0 {
                    out.push(',');
                }
                let opt_i32 =
                    |v: Option<i32>| v.map_or_else(|| "null".to_owned(), |x| x.to_string());
                let opt_f32 =
                    |v: Option<f32>| v.map_or_else(|| "null".to_owned(), |x| format!("{x:.6}"));
                let otype = match c.opening_type {
                    OpeningType::NeutralWin => "neutral-win",
                    OpeningType::CounterHit => "counter-attack",
                    OpeningType::Trade => "trade",
                    OpeningType::Unknown => "unknown",
                };
                let _ = write!(
                    out,
                    "{{\"playerIndex\":{},\"lastHitBy\":{},\"startFrame\":{},\"endFrame\":{},\"startPercent\":{:.6},\"currentPercent\":{:.6},\"endPercent\":{},\"didKill\":{},\"openingType\":{:?},\"moves\":[",
                    c.victim_port,
                    c.attacker_port,
                    c.start_frame,
                    opt_i32(c.end_frame),
                    c.start_percent,
                    c.current_percent,
                    opt_f32(c.end_percent),
                    c.did_kill,
                    otype,
                );
                for (mi, m) in c.moves.iter().enumerate() {
                    if mi > 0 {
                        out.push(',');
                    }
                    let _ = write!(
                        out,
                        "{{\"playerIndex\":{},\"frame\":{},\"moveId\":{},\"hitCount\":{},\"damage\":{:.12}}}",
                        m.player_index, m.frame, m.move_id, m.hit_count, m.damage
                    );
                }
                out.push_str("]}");
            }
            let _ = write!(out, "],\"comboCount\":{}}}", s.combos.len());
        }
        out.push(']');
        println!("STATS_JSON:{out}");
    }

    fn make_header(active_ports: &[(usize, u8, u8)]) -> Vec<u32> {
        let mut header = vec![0u32; 78];
        header[3] = 31; // Battlefield
        for port in 0..4usize {
            // Default to empty slot (slot_type = 3).
            header[(0x60 + 0x24 * port) / 4] = u32::from_be_bytes([0, 3, 0, 0]);
        }
        for &(port, character, stocks) in active_ports {
            header[(0x60 + 0x24 * port) / 4] = u32::from_be_bytes([character, 0, stocks, 0]);
        }
        header
    }

    #[test]
    fn boundary_frame_indices_never_hang_or_overflow() {
        let post = |stocks: u8| PostFrame {
            internal_char_id: 0x01,
            action_state_id: 0x0E,
            stocks,
            ..Default::default()
        };

        // Frame at i32::MAX with both players' post-frames present must terminate immediately
        // and compute playable_frames without overflowing i32.
        let mut r_max = Replay {
            version: [3, 20, 0, 0],
            header: make_header(&[(0, 2, 4), (1, 9, 4)]),
            game_ended: true,
            ..Default::default()
        };
        r_max.frames.insert(
            i32::MAX,
            Frame {
                players: [
                    Some(PlayerFrame::default()),
                    Some(PlayerFrame::default()),
                    None,
                    None,
                ],
                post: [Some(post(4)), Some(post(4)), None, None],
                complete: true,
                ..Default::default()
            },
        );
        let stats_max = MatchStats::from_replay(&r_max);
        assert_eq!(stats_max.first_frame, i32::MAX);
        assert_eq!(stats_max.last_frame, i32::MAX);
        assert_eq!(
            stats_max.playable_frames,
            (i64::from(i32::MAX) - i64::from(FIRST_PLAYABLE_FRAME)) as u32
        );

        // Consecutive i32::MAX - 1 and i32::MAX frames.
        let mut r_pair = r_max.clone();
        r_pair.frames.insert(
            i32::MAX - 1,
            Frame {
                players: [
                    Some(PlayerFrame::default()),
                    Some(PlayerFrame::default()),
                    None,
                    None,
                ],
                post: [Some(post(4)), Some(post(4)), None, None],
                complete: true,
                ..Default::default()
            },
        );
        let stats_pair = MatchStats::from_replay(&r_pair);
        assert_eq!(stats_pair.first_frame, i32::MAX - 1);
        assert_eq!(stats_pair.last_frame, i32::MAX);
        assert_eq!(
            stats_pair.playable_frames,
            (i64::from(i32::MAX) - i64::from(FIRST_PLAYABLE_FRAME)) as u32
        );

        // Negative-only countdown frames before FIRST_PLAYABLE_FRAME (-39): playable_frames == 0.
        let mut r_neg = Replay {
            version: [3, 20, 0, 0],
            header: make_header(&[(0, 2, 4), (1, 9, 4)]),
            game_ended: true,
            ..Default::default()
        };
        for f in -123..=-50 {
            r_neg.frames.insert(
                f,
                Frame {
                    players: [
                        Some(PlayerFrame::default()),
                        Some(PlayerFrame::default()),
                        None,
                        None,
                    ],
                    post: [Some(post(4)), Some(post(4)), None, None],
                    complete: true,
                    ..Default::default()
                },
            );
        }
        let stats_neg = MatchStats::from_replay(&r_neg);
        assert_eq!(stats_neg.first_frame, -123);
        assert_eq!(stats_neg.last_frame, -50);
        assert_eq!(stats_neg.playable_frames, 0);
        assert_eq!(stats_neg.players[0].inputs_per_minute, 0.0);

        // Programmatic i32::MIN frame must not panic on frame_num - 1 lookup.
        let mut r_min = Replay {
            version: [3, 20, 0, 0],
            header: make_header(&[(0, 2, 4), (1, 9, 4)]),
            game_ended: true,
            ..Default::default()
        };
        r_min.frames.insert(
            i32::MIN,
            Frame {
                players: [
                    Some(PlayerFrame::default()),
                    Some(PlayerFrame::default()),
                    None,
                    None,
                ],
                post: [Some(post(4)), Some(post(4)), None, None],
                complete: true,
                ..Default::default()
            },
        );
        let stats_min = MatchStats::from_replay(&r_min);
        assert_eq!(stats_min.first_frame, i32::MIN);
        assert_eq!(stats_min.last_frame, i32::MIN);
        assert_eq!(stats_min.playable_frames, 0);
    }

    #[test]
    fn thousands_of_stock_transitions_enrich_in_linear_time() {
        let mut r = Replay {
            version: [3, 20, 0, 0],
            header: make_header(&[(0, 2, 200), (1, 9, 200)]),
            game_ended: true,
            ..Default::default()
        };
        let idle = |stocks: u8| PostFrame {
            internal_char_id: 0x01,
            action_state_id: 0x0E,
            stocks,
            ..Default::default()
        };

        // 2,500 stock losses (1,250 each) = 10,000 sequential frames.
        const ROUNDS: usize = 2_500;
        let mut f = 0i32;
        let mut s0: u8 = 255;
        let mut s1: u8 = 255;
        for round in 0..ROUNDS {
            let p0_kills = round % 2 == 0;
            // Respawn / alive frame.
            r.frames.insert(
                f,
                Frame {
                    post: [Some(idle(s0)), Some(idle(s1)), None, None],
                    complete: true,
                    ..Default::default()
                },
            );
            f += 1;
            // Hit frame.
            let (p0_hit, p1_hit) = if p0_kills {
                (
                    PostFrame {
                        internal_char_id: 0x01,
                        action_state_id: 0x0E,
                        last_attack_landed: 11, // Up Smash
                        stocks: s0,
                        ..Default::default()
                    },
                    PostFrame {
                        internal_char_id: 0x01,
                        action_state_id: state::DAMAGE_START,
                        percent: 80.0,
                        stocks: s1,
                        ..Default::default()
                    },
                )
            } else {
                (
                    PostFrame {
                        internal_char_id: 0x01,
                        action_state_id: state::DAMAGE_START,
                        percent: 80.0,
                        stocks: s0,
                        ..Default::default()
                    },
                    PostFrame {
                        internal_char_id: 0x01,
                        action_state_id: 0x0E,
                        last_attack_landed: 14, // Fair
                        stocks: s1,
                        ..Default::default()
                    },
                )
            };
            r.frames.insert(
                f,
                Frame {
                    post: [Some(p0_hit), Some(p1_hit), None, None],
                    complete: true,
                    ..Default::default()
                },
            );
            f += 1;
            // Stock loss frame (cycles stock counter 255 -> 254 -> 255 across rounds).
            let (next_s0, next_s1) = if p0_kills {
                (s0, s1.saturating_sub(1))
            } else {
                (s0.saturating_sub(1), s1)
            };
            let (p0_ko, p1_ko) = if p0_kills {
                (
                    idle(next_s0),
                    PostFrame {
                        internal_char_id: 0x01,
                        action_state_id: 0x07, // Up KO
                        stocks: next_s1,
                        ..Default::default()
                    },
                )
            } else {
                (
                    PostFrame {
                        internal_char_id: 0x01,
                        action_state_id: 0x02, // Right KO
                        stocks: next_s0,
                        ..Default::default()
                    },
                    idle(next_s1),
                )
            };
            r.frames.insert(
                f,
                Frame {
                    post: [Some(p0_ko), Some(p1_ko), None, None],
                    complete: true,
                    ..Default::default()
                },
            );
            f += 1;
            // Reset high stock count on respawn frame so every round triggers a fresh stock loss.
            s0 = 255;
            s1 = 255;
        }

        let start = std::time::Instant::now();
        let stats = MatchStats::from_replay(&r);
        let elapsed = start.elapsed();
        assert_eq!(stats.stock_losses.len(), ROUNDS);
        assert_eq!(stats.players[0].kills as usize, ROUNDS / 2);
        assert_eq!(stats.players[1].kills as usize, ROUNDS / 2);
        for (i, loss) in stats.stock_losses.iter().enumerate() {
            if i % 2 == 0 {
                assert_eq!(loss.victim_port, 1);
                assert_eq!(loss.killer_port, Some(0));
                assert_eq!(loss.kill_move_id, Some(11));
                assert!(!loss.self_destruct);
            } else {
                assert_eq!(loss.victim_port, 0);
                assert_eq!(loss.killer_port, Some(1));
                assert_eq!(loss.kill_move_id, Some(14));
                assert!(!loss.self_destruct);
            }
        }
        assert!(
            elapsed < std::time::Duration::from_secs(5),
            "linear KO enrichment took unexpectedly long: {elapsed:?}"
        );
    }

    #[test]
    fn truncated_partial_tail_does_not_depress_ipm_or_duration() {
        let mut r = Replay {
            version: [3, 20, 0, 0],
            header: make_header(&[(0, 2, 4), (1, 9, 4)]),
            game_ended: true,
            ..Default::default()
        };
        let idle = PostFrame {
            internal_char_id: 0x01,
            action_state_id: 0x0E,
            stocks: 4,
            ..Default::default()
        };
        // 600 complete frames (-39..=560) with 10 button presses by P0.
        for f in FIRST_PLAYABLE_FRAME..=560 {
            let buttons = if (0..20).contains(&f) && f % 2 == 0 {
                0x0100
            } else {
                0
            };
            r.frames.insert(
                f,
                Frame {
                    players: [
                        Some(PlayerFrame {
                            physical_buttons: buttons,
                            ..Default::default()
                        }),
                        Some(PlayerFrame::default()),
                        None,
                        None,
                    ],
                    post: [Some(idle), Some(idle), None, None],
                    complete: true,
                    ..Default::default()
                },
            );
        }
        let baseline = MatchStats::from_replay(&r);

        // Append 3,600 trailing frames missing P1's post-frame (simulating truncated partial tail).
        for f in 561..=4160 {
            r.frames.insert(
                f,
                Frame {
                    players: [
                        Some(PlayerFrame::default()),
                        Some(PlayerFrame::default()),
                        None,
                        None,
                    ],
                    post: [Some(idle), None, None, None],
                    complete: false,
                    ..Default::default()
                },
            );
        }
        let with_partial_tail = MatchStats::from_replay(&r);
        assert_eq!(with_partial_tail.last_frame, baseline.last_frame);
        assert_eq!(with_partial_tail.playable_frames, baseline.playable_frames);
        assert_eq!(with_partial_tail.duration_text(), baseline.duration_text());
        assert_eq!(
            with_partial_tail.players[0].inputs_per_minute,
            baseline.players[0].inputs_per_minute
        );
        assert_eq!(
            with_partial_tail.players[0].digital_inputs_per_minute,
            baseline.players[0].digital_inputs_per_minute
        );
    }

    #[test]
    fn unfinished_replay_ignores_provisional_frames_past_finalized_frame() {
        let mut r = Replay {
            version: [3, 20, 0, 0],
            header: make_header(&[(0, 2, 4), (1, 9, 4)]),
            game_ended: false,
            has_bookend_finalization: true,
            latest_finalized_frame: Some(100),
            ..Default::default()
        };
        let idle = |stocks: u8| PostFrame {
            internal_char_id: 0x01,
            action_state_id: 0x0E,
            stocks,
            ..Default::default()
        };
        // Finalized frames 0..=100: both alive with 4 stocks.
        for f in 0..=100 {
            r.frames.insert(
                f,
                Frame {
                    players: [
                        Some(PlayerFrame::default()),
                        Some(PlayerFrame::default()),
                        None,
                        None,
                    ],
                    post: [Some(idle(4)), Some(idle(4)), None, None],
                    complete: true,
                    ..Default::default()
                },
            );
        }
        // Provisional rollback frames 101..=103: P0 hits P1 and P1 loses a stock at 102.
        r.frames.insert(
            101,
            Frame {
                players: [
                    Some(PlayerFrame::default()),
                    Some(PlayerFrame::default()),
                    None,
                    None,
                ],
                post: [
                    Some(PostFrame {
                        internal_char_id: 0x01,
                        action_state_id: 0x0E,
                        last_attack_landed: 11,
                        stocks: 4,
                        ..Default::default()
                    }),
                    Some(PostFrame {
                        internal_char_id: 0x01,
                        action_state_id: state::DAMAGE_START,
                        percent: 90.0,
                        stocks: 4,
                        ..Default::default()
                    }),
                    None,
                    None,
                ],
                complete: true,
                ..Default::default()
            },
        );
        r.frames.insert(
            102,
            Frame {
                players: [
                    Some(PlayerFrame::default()),
                    Some(PlayerFrame::default()),
                    None,
                    None,
                ],
                post: [
                    Some(idle(4)),
                    Some(PostFrame {
                        internal_char_id: 0x01,
                        action_state_id: 0x07,
                        stocks: 3,
                        ..Default::default()
                    }),
                    None,
                    None,
                ],
                complete: true,
                ..Default::default()
            },
        );

        let provisional = MatchStats::from_replay(&r);
        assert_eq!(provisional.last_frame, 100);
        assert_eq!(
            provisional.playable_frames,
            (100 - FIRST_PLAYABLE_FRAME) as u32
        );
        assert!(provisional.stock_losses.is_empty());
        assert_eq!(provisional.players[0].kills, 0);
        assert_eq!(provisional.players[1].deaths, 0);

        // Once FRAME_BOOKEND finalizes past 102, the stock loss is counted.
        r.latest_finalized_frame = Some(102);
        let finalized = MatchStats::from_replay(&r);
        assert_eq!(finalized.last_frame, 102);
        assert_eq!(
            finalized.playable_frames,
            (102 - FIRST_PLAYABLE_FRAME) as u32
        );
        assert_eq!(finalized.stock_losses.len(), 1);
        assert_eq!(finalized.players[0].kills, 1);
        assert_eq!(finalized.players[1].deaths, 1);
    }

    #[test]
    fn multiplayer_ko_attributes_victims_hit_move_not_later_third_player_hit() {
        let mut r = Replay {
            version: [3, 20, 0, 0],
            header: make_header(&[(0, 0, 4), (1, 2, 4), (2, 9, 4)]),
            game_ended: true,
            ..Default::default()
        };
        let post = |anim: u16, pct: f32, attack: u8, hit_by: u8, stocks: u8| PostFrame {
            internal_char_id: 0x00,
            action_state_id: anim,
            percent: pct,
            last_attack_landed: attack,
            last_hit_by: hit_by,
            stocks,
            ..Default::default()
        };

        // Frame 0: P0, P1, P2 all idle at 0%, 4 stocks.
        r.frames.insert(
            0,
            Frame {
                post: [
                    Some(post(0x0E, 0.0, 0, 6, 4)),
                    Some(post(0x0E, 0.0, 0, 6, 4)),
                    Some(post(0x0E, 0.0, 0, 6, 4)),
                    None,
                ],
                complete: true,
                ..Default::default()
            },
        );
        // Frame 1: P0 hits P1 with Forward Air (Knee, move 14) for 18%.
        r.frames.insert(
            1,
            Frame {
                post: [
                    Some(post(0x0E, 0.0, 14, 6, 4)),
                    Some(post(state::DAMAGE_START, 18.0, 0, 0, 4)),
                    Some(post(0x0E, 0.0, 0, 6, 4)),
                    None,
                ],
                complete: true,
                ..Default::default()
            },
        );
        // Frame 2: While P1 is flying toward the blast zone, P0 hits P2 with Jab (move 2) for 3%.
        r.frames.insert(
            2,
            Frame {
                post: [
                    Some(post(0x0E, 0.0, 2, 6, 4)),
                    Some(post(state::DAMAGE_START, 18.0, 0, 0, 4)),
                    Some(post(state::DAMAGE_START, 3.0, 0, 0, 4)),
                    None,
                ],
                complete: true,
                ..Default::default()
            },
        );
        // Frame 3: P1 crosses the right blast zone (stocks 4 -> 3, last_hit_by = 0).
        // P0's current `last_attack_landed` is 2 (Jab), NOT 14 (Knee).
        r.frames.insert(
            3,
            Frame {
                post: [
                    Some(post(0x0E, 0.0, 2, 6, 4)),
                    Some(post(0x02, 0.0, 0, 0, 3)),
                    Some(post(0x0E, 3.0, 0, 0, 4)),
                    None,
                ],
                complete: true,
                ..Default::default()
            },
        );

        let stats = MatchStats::from_replay(&r);
        assert_eq!(stats.stock_losses.len(), 1);
        let loss = stats.stock_losses[0];
        assert_eq!(loss.victim_port, 1);
        assert_eq!(loss.killer_port, Some(0));
        assert_eq!(loss.kill_move_id, Some(14));
        assert_eq!(move_name(loss.kill_move_id.unwrap()), Some("Forward Air"));
        assert!(!loss.self_destruct);
    }

    #[test]
    fn live_bookend_replay_counts_zero_frames_before_first_bookend_then_counts_on_arrival() {
        let idle = |stocks: u8| PostFrame {
            internal_char_id: 0x01,
            action_state_id: 0x0E,
            stocks,
            ..Default::default()
        };
        let mut r = Replay {
            version: [3, 20, 0, 0],
            header: make_header(&[(0, 2, 4), (1, 9, 4)]),
            game_ended: false,
            raw_live: true,
            has_bookend_finalization: true,
            latest_finalized_frame: None,
            ..Default::default()
        };
        // Provisional frames 0..=3 with a roll action on P0 and a stock loss on P1 at frame 2,
        // before any `FRAME_BOOKEND` event has arrived.
        r.frames.insert(
            0,
            Frame {
                players: [
                    Some(PlayerFrame::default()),
                    Some(PlayerFrame::default()),
                    None,
                    None,
                ],
                post: [Some(idle(4)), Some(idle(4)), None, None],
                complete: true,
                ..Default::default()
            },
        );
        r.frames.insert(
            1,
            Frame {
                players: [
                    Some(PlayerFrame::default()),
                    Some(PlayerFrame::default()),
                    None,
                    None,
                ],
                post: [
                    Some(PostFrame {
                        internal_char_id: 0x01,
                        action_state_id: state::ROLL_FORWARD,
                        last_attack_landed: 11,
                        stocks: 4,
                        ..Default::default()
                    }),
                    Some(PostFrame {
                        internal_char_id: 0x01,
                        action_state_id: state::DAMAGE_START,
                        percent: 85.0,
                        stocks: 4,
                        ..Default::default()
                    }),
                    None,
                    None,
                ],
                complete: true,
                ..Default::default()
            },
        );
        r.frames.insert(
            2,
            Frame {
                players: [
                    Some(PlayerFrame::default()),
                    Some(PlayerFrame::default()),
                    None,
                    None,
                ],
                post: [
                    Some(idle(4)),
                    Some(PostFrame {
                        internal_char_id: 0x01,
                        action_state_id: 0x07,
                        stocks: 3,
                        ..Default::default()
                    }),
                    None,
                    None,
                ],
                complete: true,
                ..Default::default()
            },
        );
        r.frames.insert(
            3,
            Frame {
                players: [
                    Some(PlayerFrame::default()),
                    Some(PlayerFrame::default()),
                    None,
                    None,
                ],
                post: [
                    Some(PostFrame {
                        internal_char_id: 0x01,
                        action_state_id: state::ROLL_BACKWARD,
                        stocks: 4,
                        ..Default::default()
                    }),
                    Some(idle(3)),
                    None,
                    None,
                ],
                complete: true,
                ..Default::default()
            },
        );

        // Before the first FRAME_BOOKEND arrives, zero provisional frames are counted.
        let before_bookend = MatchStats::from_replay(&r);
        assert_eq!(before_bookend.playable_frames, 0);
        assert!(before_bookend.stocks.is_empty());
        assert!(before_bookend.stock_losses.is_empty());
        assert_eq!(before_bookend.players[0].actions.roll_count, 0);
        assert_eq!(before_bookend.players[0].kills, 0);
        assert_eq!(before_bookend.players[1].deaths, 0);

        // Once the first FRAME_BOOKEND finalizes frame 2, frames 0..=2 count while frame 3 stays
        // excluded as provisional.
        r.latest_finalized_frame = Some(2);
        let after_first_bookend = MatchStats::from_replay(&r);
        assert_eq!(after_first_bookend.last_frame, 2);
        assert_eq!(after_first_bookend.stock_losses.len(), 1);
        assert_eq!(after_first_bookend.players[0].actions.roll_count, 1);
        assert_eq!(after_first_bookend.players[0].kills, 1);
        assert_eq!(after_first_bookend.players[1].deaths, 1);

        // Legacy unfinished replay without bookend finalization remains unbounded.
        r.has_bookend_finalization = false;
        r.latest_finalized_frame = None;
        let legacy = MatchStats::from_replay(&r);
        assert_eq!(legacy.last_frame, 3);
        assert_eq!(legacy.stock_losses.len(), 1);
        assert_eq!(legacy.players[0].actions.roll_count, 2);
    }

    #[test]
    fn multiplayer_new_hit_without_move_id_clears_stale_cached_move() {
        let post = |anim: u16, pct: f32, attack: u8, hit_by: u8, stocks: u8| PostFrame {
            internal_char_id: 0x00,
            action_state_id: anim,
            percent: pct,
            last_attack_landed: attack,
            last_hit_by: hit_by,
            stocks,
            ..Default::default()
        };

        // Case 1: P0 hits P1 with Knee (move 14), then hits P1 again on a frame where P0's
        // post-frame is missing, and P1 loses a stock -> kill_move_id must be None, not Knee.
        let mut r_missing_post = Replay {
            version: [3, 20, 0, 0],
            header: make_header(&[(0, 0, 4), (1, 2, 4), (2, 9, 4)]),
            game_ended: true,
            ..Default::default()
        };
        r_missing_post.frames.insert(
            0,
            Frame {
                post: [
                    Some(post(0x0E, 0.0, 0, 6, 4)),
                    Some(post(0x0E, 0.0, 0, 6, 4)),
                    Some(post(0x0E, 0.0, 0, 6, 4)),
                    None,
                ],
                complete: true,
                ..Default::default()
            },
        );
        // Frame 1: P0 hits P1 with Knee (move 14).
        r_missing_post.frames.insert(
            1,
            Frame {
                post: [
                    Some(post(0x0E, 0.0, 14, 6, 4)),
                    Some(post(state::DAMAGE_START, 18.0, 0, 0, 4)),
                    Some(post(0x0E, 0.0, 0, 6, 4)),
                    None,
                ],
                complete: true,
                ..Default::default()
            },
        );
        // Frame 2: P1 recovers.
        r_missing_post.frames.insert(
            2,
            Frame {
                post: [
                    Some(post(0x0E, 0.0, 14, 6, 4)),
                    Some(post(0x0E, 18.0, 0, 0, 4)),
                    Some(post(0x0E, 0.0, 0, 6, 4)),
                    None,
                ],
                complete: true,
                ..Default::default()
            },
        );
        // Frame 3: P0 hits P1 again (damage increases & enters hitstun), but P0's post-frame is missing.
        r_missing_post.frames.insert(
            3,
            Frame {
                post: [
                    None,
                    Some(post(state::DAMAGE_START, 32.0, 0, 0, 4)),
                    Some(post(0x0E, 0.0, 0, 6, 4)),
                    None,
                ],
                complete: true,
                ..Default::default()
            },
        );
        // Frame 4: P1 loses a stock credited to P0.
        r_missing_post.frames.insert(
            4,
            Frame {
                post: [
                    Some(post(0x0E, 0.0, 14, 6, 4)),
                    Some(post(0x02, 0.0, 0, 0, 3)),
                    Some(post(0x0E, 0.0, 0, 6, 4)),
                    None,
                ],
                complete: true,
                ..Default::default()
            },
        );

        let stats_missing = MatchStats::from_replay(&r_missing_post);
        assert_eq!(stats_missing.stock_losses.len(), 1);
        let loss_missing = stats_missing.stock_losses[0];
        assert_eq!(loss_missing.victim_port, 1);
        assert_eq!(loss_missing.killer_port, Some(0));
        assert_eq!(
            loss_missing.kill_move_id, None,
            "missing attacker post-frame on newer hit must clear stale Knee"
        );
        assert!(!loss_missing.self_destruct);

        // Case 2: Same sequence where P0's post-frame is present on the second hit with
        // `last_attack_landed == 0` -> kill_move_id must also be None.
        let mut r_zero_attack = r_missing_post;
        r_zero_attack.frames.get_mut(&3).unwrap().post[0] = Some(post(0x0E, 0.0, 0, 6, 4));
        let stats_zero = MatchStats::from_replay(&r_zero_attack);
        assert_eq!(stats_zero.stock_losses.len(), 1);
        assert_eq!(stats_zero.stock_losses[0].killer_port, Some(0));
        assert_eq!(
            stats_zero.stock_losses[0].kill_move_id, None,
            "unknown move ID (0) on newer hit must clear stale Knee"
        );
    }

    #[test]
    fn summarize_rules_flags_unrecognized_codes_alongside_permissive_ruleset() {
        let slippi_codes = melee_sim::game::record::Setup::slippi().codes;
        let mut replay = Replay {
            version: [3, 19, 0, 0],
            gecko_codes: slippi_codes.clone(),
            ..Default::default()
        };

        let clean = summarize_rules(&replay);
        assert!(
            matches!(
                clean,
                MatchRules::Recognized {
                    slippi_version: Some("3.19"),
                    unrecognized_codes: false,
                    ..
                }
            ),
            "expected strictly recognized ruleset without custom-codes flag, got {clean:?}"
        );

        // Prepend an unrecognized Gecko write (0x80123456 <- 0x60000000) so strict parsing fails
        // and permissive parsing keeps the recognized Slippi rules while flagging custom codes.
        let mut with_custom = vec![0x04, 0x12, 0x34, 0x56, 0x60, 0x00, 0x00, 0x00];
        with_custom.extend_from_slice(&slippi_codes);
        replay.gecko_codes = with_custom;

        let permissive = summarize_rules(&replay);
        assert!(
            matches!(
                permissive,
                MatchRules::Recognized {
                    slippi_version: Some("3.19"),
                    unrecognized_codes: true,
                    ..
                }
            ),
            "expected permissive ruleset with unrecognized_codes=true, got {permissive:?}"
        );

        // Replay containing ONLY an unrecognized code (surviving rules == VANILLA) must also
        // preserve `unrecognized_codes: true` on the SlippiVersion fallback variant.
        let custom_only = Replay {
            version: [3, 19, 0, 0],
            gecko_codes: vec![0x04, 0x12, 0x34, 0x56, 0x60, 0x00, 0x00, 0x00],
            ..Default::default()
        };
        assert_eq!(
            summarize_rules(&custom_only),
            MatchRules::SlippiVersion {
                version: [3, 19, 0, 0],
                unrecognized_codes: true,
                pal: false,
            }
        );
    }
}
