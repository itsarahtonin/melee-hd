// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from @slippi/slippi-js (LGPL-3.0-or-later, v9.1.3): src/stats/overall.ts.

//! Aggregate per-player overall stats derived from inputs and conversions.

use super::conversions::{Conversion, OpeningType};
use super::inputs::InputCounts;

/// Integer count over total (e.g. successful conversions, neutral wins, counter hits, trades).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CountRatio {
    pub count: u32,
    pub total: u32,
}

impl CountRatio {
    /// Ratio in `0.0..=1.0`, or `None` when `total == 0`.
    pub fn ratio(&self) -> Option<f64> {
        (self.total > 0).then(|| f64::from(self.count) / f64::from(self.total))
    }

    /// Percentage in `0.0..=100.0`, or `None` when `total == 0`.
    pub fn percent(&self) -> Option<f64> {
        self.ratio().map(|r| r * 100.0)
    }
}

/// Overall per-player stats computed by `@slippi/slippi-js`'s `generateOverallStats`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct OverallPlayerStats {
    pub conversion_count: u32,
    pub total_damage: f64,
    pub kill_count: u32,
    pub successful_conversions: CountRatio,
    pub inputs_per_minute: f64,
    pub digital_inputs_per_minute: f64,
    pub openings_per_kill: Option<f64>,
    pub damage_per_opening: Option<f64>,
    pub neutral_wins: CountRatio,
    pub counter_hits: CountRatio,
    pub beneficial_trades: CountRatio,
}

pub struct PlayerMeta {
    pub port: usize,
    pub team_id: u8,
}

pub fn generate_overall_stats(
    players: &[PlayerMeta],
    is_teams: bool,
    inputs: &[InputCounts; 4],
    conversions: &[Conversion],
    playable_frame_count: u32,
) -> [OverallPlayerStats; 4] {
    let mut out = [OverallPlayerStats::default(); 4];
    let game_minutes = f64::from(playable_frame_count) / 3600.0;

    // Group conversions by first move's player index (`conv.moves[0]?.playerIndex`), matching
    // slippi-js `conversionsByPlayer`. Conversions without any moves belong to no player here.
    let mut by_player_neutral: [Vec<&Conversion>; 4] = Default::default();
    let mut by_player_counter: [Vec<&Conversion>; 4] = Default::default();
    let mut by_player_trade: [Vec<&Conversion>; 4] = Default::default();

    for conv in conversions {
        let Some(first_move) = conv.moves.first() else {
            continue;
        };
        let p = usize::from(first_move.player_index);
        if p >= 4 {
            continue;
        }
        match conv.opening_type {
            OpeningType::NeutralWin => by_player_neutral[p].push(conv),
            OpeningType::CounterHit => by_player_counter[p].push(conv),
            OpeningType::Trade => by_player_trade[p].push(conv),
            OpeningType::Unknown => {}
        }
    }

    for player in players {
        let port = player.port;
        let opp_ports: Vec<usize> = players
            .iter()
            .filter(|opp| opp.port != port && (!is_teams || opp.team_id != player.team_id))
            .map(|opp| opp.port)
            .collect();

        let mut conversion_count = 0u32;
        let mut successful_conversion_count = 0u32;
        let mut total_damage = 0.0f64;
        let mut kill_count = 0u32;

        for conv in conversions {
            if usize::from(conv.victim_port) == port {
                continue;
            }
            conversion_count += 1;
            if conv.did_kill && usize::from(conv.attacker_port) == port {
                kill_count += 1;
            }
            if conv.moves.len() > 1 && usize::from(conv.moves[0].player_index) == port {
                successful_conversion_count += 1;
            }
            for m in &conv.moves {
                if usize::from(m.player_index) == port {
                    total_damage += m.damage;
                }
            }
        }

        let neutral_count = by_player_neutral[port].len() as u32;
        let opp_neutral_count: u32 = opp_ports
            .iter()
            .map(|&o| by_player_neutral[o].len() as u32)
            .sum();

        let counter_count = by_player_counter[port].len() as u32;
        let opp_counter_count: u32 = opp_ports
            .iter()
            .map(|&o| by_player_counter[o].len() as u32)
            .sum();

        let player_trades = &by_player_trade[port];
        let opp_trades: Vec<&Conversion> = opp_ports
            .iter()
            .flat_map(|&o| by_player_trade[o].iter().copied())
            .collect();
        let mut beneficial_trades = 0u32;
        for (p_conv, o_conv) in player_trades.iter().zip(opp_trades.iter()) {
            let p_dmg = f64::from(p_conv.current_percent) - f64::from(p_conv.start_percent);
            let o_dmg = f64::from(o_conv.current_percent) - f64::from(o_conv.start_percent);
            if (p_conv.did_kill && !o_conv.did_kill) || p_dmg > o_dmg {
                beneficial_trades += 1;
            }
        }

        let inp = inputs[port];
        let ipm = if game_minutes > 0.0 {
            f64::from(inp.total) / game_minutes
        } else {
            0.0
        };
        let dipm = if game_minutes > 0.0 {
            f64::from(inp.buttons) / game_minutes
        } else {
            0.0
        };

        out[port] = OverallPlayerStats {
            conversion_count,
            total_damage,
            kill_count,
            successful_conversions: CountRatio {
                count: successful_conversion_count,
                total: conversion_count,
            },
            inputs_per_minute: ipm,
            digital_inputs_per_minute: dipm,
            openings_per_kill: (kill_count > 0)
                .then(|| f64::from(conversion_count) / f64::from(kill_count)),
            damage_per_opening: (conversion_count > 0)
                .then(|| total_damage / f64::from(conversion_count)),
            neutral_wins: CountRatio {
                count: neutral_count,
                total: neutral_count + opp_neutral_count,
            },
            counter_hits: CountRatio {
                count: counter_count,
                total: counter_count + opp_counter_count,
            },
            beneficial_trades: CountRatio {
                count: beneficial_trades,
                total: player_trades.len() as u32,
            },
        };
    }

    out
}
