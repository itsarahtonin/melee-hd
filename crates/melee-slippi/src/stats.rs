// SPDX-License-Identifier: GPL-3.0-or-later

//! Tier 1 match summary and stock timeline computed directly from a parsed [`Replay`]:
//! stage, ruleset, end method, per-player damage/kills/deaths/SDs/L-cancel%/IPM, and a
//! chronological stock-loss timeline for click-to-seek navigation and seek-bar markers.

use melee_sim::game::slippi::{CodeSet, parse_codes};
use melee_sim::game::state::Rules;
use melee_sim::game::ucf::Ucf;

use crate::playback::playback_codes;
use crate::replay::{GAME_FIRST_FRAME, PostFrame, Replay};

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
        pal: bool,
    },
    /// Replay header Slippi version when its Gecko list didn't map to a recognized ruleset.
    SlippiVersion {
        version: [u8; 4],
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
    pub self_destruct: bool,
}

/// Per-port Tier 1 statistics for one active player in a replay.
#[derive(Clone, Debug, PartialEq)]
pub struct PlayerStats {
    pub port: u8,
    /// External Melee character ID (`CharacterKind`), adjusted for Sheik starts.
    pub character_kind: u8,
    /// CPU level (`1..=9`) for CPU slots, `None` for human players.
    pub cpu_level: Option<u8>,
    /// Display name from `GAME_START` if present (UTF-8/ASCII fallback).
    pub display_name: String,
    pub start_stocks: u8,
    pub end_stocks: u8,
    pub end_percent: f32,
    pub kills: u32,
    pub deaths: u32,
    pub self_destructs: u32,
    pub damage_dealt: f32,
    pub damage_taken: f32,
    pub avg_death_percent: Option<f32>,
    pub l_cancel_success: u32,
    pub l_cancel_fail: u32,
    /// Digital + analog inputs per minute over live gameplay frames (`frame >= 0`).
    pub inputs_per_minute: f32,
}

impl PlayerStats {
    /// L-cancel success percentage (`0.0..=100.0`), or `None` when no L-cancel attempts occurred.
    pub fn l_cancel_rate(&self) -> Option<f32> {
        let total = self.l_cancel_success + self.l_cancel_fail;
        (total > 0).then(|| 100.0 * self.l_cancel_success as f32 / total as f32)
    }
}

/// Complete Tier 1 match summary computed from a [`Replay`].
#[derive(Clone, Debug, PartialEq)]
pub struct MatchStats {
    pub stage_kind: u16,
    pub version: [u8; 4],
    pub rules: MatchRules,
    pub first_frame: i32,
    pub last_frame: i32,
    pub end_method: EndMethod,
    pub lras_initiator: Option<u8>,
    pub players: Vec<PlayerStats>,
    pub stock_losses: Vec<StockLoss>,
}

impl MatchStats {
    /// Computes Tier 1 match statistics directly from a parsed [`Replay`]. Works identically on
    /// [`Replay::parse`], [`Replay::parse_playback`], and [`crate::replay::LiveParser`].
    pub fn from_replay(replay: &Replay) -> Self {
        let stage_kind = header_u16(&replay.header, 0x0E);
        let first_frame = replay
            .frames
            .keys()
            .next()
            .copied()
            .unwrap_or(GAME_FIRST_FRAME);
        let last_frame = replay
            .frames
            .keys()
            .next_back()
            .copied()
            .unwrap_or(first_frame);

        let rules = summarize_rules(replay);
        let lras_initiator = replay.lras_initiator;
        let end_method = EndMethod::from_raw(replay.game_ended, replay.game_end_method);

        // Discover active ports from GAME_START header (`0x60 + 0x24 * port`).
        let mut active = [false; 4];
        let mut players_by_port: [Option<PlayerStats>; 4] = Default::default();
        for port in 0..4usize {
            let base = 0x60 + 0x24 * port;
            let slot_type = header_u8(&replay.header, base + 0x01);
            // Slot types: 0 = Human, 1 = CPU, 2 = Demo, 3 = None.
            if slot_type >= 3 {
                continue;
            }
            active[port] = true;
            let mut character_kind = header_u8(&replay.header, base);
            // External Zelda is 18, Sheik is 19.
            if character_kind == 18 && replay.sheik_start[port] {
                character_kind = 19;
            }
            let start_stocks = header_u8(&replay.header, base + 0x02);
            let cpu_level = (slot_type == 1).then(|| header_u8(&replay.header, base + 0x0F));
            let display_name = decode_display_name(&replay.display_names[port]);
            players_by_port[port] = Some(PlayerStats {
                port: port as u8,
                character_kind,
                cpu_level,
                display_name,
                start_stocks,
                end_stocks: start_stocks,
                end_percent: 0.0,
                kills: 0,
                deaths: 0,
                self_destructs: 0,
                damage_dealt: 0.0,
                damage_taken: 0.0,
                avg_death_percent: None,
                l_cancel_success: 0,
                l_cancel_fail: 0,
                inputs_per_minute: 0.0,
            });
        }

        // Walk deduplicated frames (already cleared on rollback retries via FRAME_START) for both
        // post-frame stats (damage, stock losses, L-cancels) and pre-frame IPM.
        let mut prev_post: [Option<PostFrame>; 4] = [None; 4];
        let mut death_percent_sum = [0.0f32; 4];
        let mut stock_losses = Vec::new();

        let mut prev_buttons = [0u32; 4];
        let mut prev_stick = [0u8; 4];
        let mut prev_cstick = [0u8; 4];
        let mut prev_trig = [false; 4];
        let mut saw_pre = [false; 4];
        let mut input_counts = [0u32; 4];
        let mut playable_frames = 0u32;
        // 12 physical GC buttons: D-pad (0x000F), Z (0x0010), R (0x0020), L (0x0040),
        // A (0x0100), B (0x0200), X (0x0400), Y (0x0800), Start (0x1000).
        const PHYSICAL_BUTTONS: u32 = 0x1F7F;

        for (&frame, f) in &replay.frames {
            if frame >= 0 {
                playable_frames += 1;
            }
            for port in 0..4usize {
                if !active[port] {
                    continue;
                }
                if let Some(cur) = f.post[port] {
                    if let Some(p) = prev_post[port] {
                        // Damage taken / dealt (same stock, positive delta).
                        if cur.stocks == p.stocks && cur.percent > p.percent {
                            let delta = cur.percent - p.percent;
                            if let Some(victim) = &mut players_by_port[port] {
                                victim.damage_taken += delta;
                            }
                            if let Some(att) = resolve_attacker(cur.last_hit_by, port, &active)
                                && let Some(dealer) = &mut players_by_port[usize::from(att)]
                            {
                                dealer.damage_dealt += delta;
                            }
                        }

                        // Stock loss event.
                        if cur.stocks < p.stocks {
                            let killer_port = resolve_attacker(cur.last_hit_by, port, &active);
                            let self_destruct = killer_port.is_none();
                            if let Some(victim) = &mut players_by_port[port] {
                                victim.deaths += 1;
                                if self_destruct {
                                    victim.self_destructs += 1;
                                }
                            }
                            if let Some(k) = killer_port
                                && let Some(killer) = &mut players_by_port[usize::from(k)]
                            {
                                killer.kills += 1;
                            }
                            death_percent_sum[port] += p.percent;
                            stock_losses.push(StockLoss {
                                frame,
                                victim_port: port as u8,
                                killer_port,
                                stocks_left: cur.stocks,
                                percent: p.percent,
                                self_destruct,
                            });
                        }

                        // L-cancel event (1 = success, 2 = fail; Slippi sets it on the landing frame).
                        if cur.l_cancel != 0
                            && cur.l_cancel != p.l_cancel
                            && let Some(ps) = &mut players_by_port[port]
                        {
                            match cur.l_cancel {
                                1 => ps.l_cancel_success += 1,
                                2 => ps.l_cancel_fail += 1,
                                _ => {}
                            }
                        }
                    }
                    if let Some(ps) = &mut players_by_port[port] {
                        ps.end_stocks = cur.stocks;
                        ps.end_percent = cur.percent;
                    }
                    prev_post[port] = Some(cur);
                }

                if frame >= 0
                    && let Some(pf) = f.players[port]
                {
                    let btns = pf.buttons & PHYSICAL_BUTTONS;
                    let stick = stick_region(pf.joystick_x, pf.joystick_y);
                    let cstick = stick_region(pf.cstick_x, pf.cstick_y);
                    let trig = pf.trigger >= 0.3;
                    if saw_pre[port] {
                        let newly_pressed = btns & !prev_buttons[port];
                        input_counts[port] += newly_pressed.count_ones();
                        if stick != 0 && stick != prev_stick[port] {
                            input_counts[port] += 1;
                        }
                        if cstick != 0 && cstick != prev_cstick[port] {
                            input_counts[port] += 1;
                        }
                        // Count analog trigger press only when digital L/R didn't also fire on this frame.
                        if trig && !prev_trig[port] && (newly_pressed & 0x0060) == 0 {
                            input_counts[port] += 1;
                        }
                    }
                    prev_buttons[port] = btns;
                    prev_stick[port] = stick;
                    prev_cstick[port] = cstick;
                    prev_trig[port] = trig;
                    saw_pre[port] = true;
                }
            }
        }
        let minutes = playable_frames as f32 / 3600.0;

        let mut players = Vec::new();
        for port in 0..4usize {
            if let Some(mut ps) = players_by_port[port].take() {
                if ps.deaths > 0 {
                    ps.avg_death_percent = Some(death_percent_sum[port] / ps.deaths as f32);
                }
                if minutes > 0.0 {
                    ps.inputs_per_minute = input_counts[port] as f32 / minutes;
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
            end_method,
            lras_initiator,
            players,
            stock_losses,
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

/// 0 = deadzone, 1..=8 = 8 directional octants (matching Slippi's joystick region heuristic).
fn stick_region(x: f32, y: f32) -> u8 {
    const DEADZONE: f32 = 0.2875;
    if !x.is_finite() || !y.is_finite() || (x.abs() < DEADZONE && y.abs() < DEADZONE) {
        return 0;
    }
    match (x >= DEADZONE, x <= -DEADZONE, y >= DEADZONE, y <= -DEADZONE) {
        (true, _, false, false) => 1,
        (true, _, true, _) => 2,
        (false, false, true, _) => 3,
        (_, true, true, _) => 4,
        (_, true, false, false) => 5,
        (_, true, _, true) => 6,
        (false, false, _, true) => 7,
        (true, _, _, true) => 8,
        _ => 0,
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

fn decode_display_name(raw: &[u8]) -> String {
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    let slice = &raw[..end];
    if slice.is_empty() {
        return String::new();
    }
    // Slippi display names may be Shift-JIS (full-width ASCII 0x82 xx) or plain UTF-8/ASCII.
    if let Ok(s) = std::str::from_utf8(slice) {
        return s.trim().to_owned();
    }
    let mut out = String::new();
    let mut i = 0;
    while i < slice.len() {
        let b = slice[i];
        if b < 0x80 {
            out.push(b as char);
            i += 1;
        } else if i + 1 < slice.len() {
            let next = slice[i + 1];
            // Shift-JIS full-width digits/letters commonly used in Melee tags.
            let mapped = match (b, next) {
                (0x81, 0x40) => Some(' '),
                (0x82, 0x4F..=0x58) => Some((b'0' + (next - 0x4F)) as char),
                (0x82, 0x60..=0x79) => Some((b'A' + (next - 0x60)) as char),
                (0x82, 0x81..=0x9A) => Some((b'a' + (next - 0x81)) as char),
                _ => None,
            };
            if let Some(c) = mapped {
                out.push(c);
            }
            i += 2;
        } else {
            break;
        }
    }
    out.trim().to_owned()
}

fn summarize_rules(replay: &Replay) -> MatchRules {
    let pal = replay.is_pal != 0;
    let applied = parse_codes(&playback_codes(&replay.gecko_codes));
    match Rules::from_codes(&applied) {
        Ok(rules) if rules == Rules::VANILLA => MatchRules::Vanilla,
        Ok(rules) => {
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
                pal,
            }
        }
        Err(_) => MatchRules::SlippiVersion {
            version: replay.version,
            pal,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replay::{Frame, PlayerFrame};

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

        let post = |percent: f32, last_hit_by: u8, stocks: u8, l_cancel: u8| PostFrame {
            percent,
            last_hit_by,
            stocks,
            l_cancel,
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

        // Frame 0: both at 0%, 4 stocks.
        frame(
            0,
            post(0.0, 6, 4, 0),
            post(0.0, 6, 4, 0),
            PlayerFrame::default(),
        );
        // Frame 1: P0 hits P1 for 12% and lands an L-cancel; P0 presses A.
        frame(
            1,
            post(0.0, 6, 4, 1),
            post(12.0, 0, 4, 0),
            PlayerFrame {
                buttons: 0x0100,
                ..Default::default()
            },
        );
        // Frame 2: P0 hits P1 to 85% and misses an L-cancel; P0 flicks stick right.
        frame(
            2,
            post(0.0, 6, 4, 2),
            post(85.0, 0, 4, 0),
            PlayerFrame {
                joystick_x: 0.9,
                ..Default::default()
            },
        );
        // Frame 3: P1 loses a stock (KO'd by P0 at 85%).
        frame(
            3,
            post(0.0, 6, 4, 0),
            post(0.0, 0, 3, 0),
            PlayerFrame::default(),
        );
        // Frame 4: P0 self-destructs (last_hit_by = 6).
        frame(
            4,
            post(0.0, 6, 3, 0),
            post(0.0, 6, 3, 0),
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
        assert!((p0.damage_dealt - 85.0).abs() < 0.01);
        assert_eq!(p0.l_cancel_success, 1);
        assert_eq!(p0.l_cancel_fail, 1);
        assert!((p0.l_cancel_rate().unwrap() - 50.0).abs() < 0.01);
        assert!(p0.inputs_per_minute > 100.0);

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
        assert!(!stats.stock_losses[0].self_destruct);
        assert_eq!(stats.stock_losses[1].victim_port, 0);
        assert_eq!(stats.stock_losses[1].killer_port, None);
        assert!(stats.stock_losses[1].self_destruct);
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
    fn parse_playback_produces_identical_nonzero_stats_on_real_replay() {
        let path = melee_local_data::bench_replay("ganon-captain-fd");
        let bytes = std::fs::read(&path).expect("benchmark replay");
        let full = Replay::parse(&bytes).expect("full parse");
        let playback = Replay::parse_playback(&bytes).expect("playback parse");
        assert!(playback.events.is_empty());

        let full_stats = MatchStats::from_replay(&full);
        let play_stats = MatchStats::from_replay(&playback);
        assert_eq!(full_stats, play_stats);
        assert_eq!(play_stats.players.len(), 2);
        assert!(!play_stats.stock_losses.is_empty());
        let total_damage: f32 = play_stats.players.iter().map(|p| p.damage_dealt).sum();
        let total_deaths: u32 = play_stats.players.iter().map(|p| p.deaths).sum();
        let total_kills_and_sds: u32 = play_stats
            .players
            .iter()
            .map(|p| p.kills + p.self_destructs)
            .sum();
        assert!(total_damage > 100.0);
        assert_eq!(total_deaths as usize, play_stats.stock_losses.len());
        assert_eq!(total_kills_and_sds, total_deaths);
        assert!(play_stats.players.iter().all(|p| p.inputs_per_minute > 0.0));
    }

    #[test]
    fn decodes_shift_jis_fullwidth_display_name() {
        // Shift-JIS for "A1 "
        let raw = [0x82, 0x60, 0x82, 0x50, 0x81, 0x40, 0x00];
        assert_eq!(decode_display_name(&raw), "A1");
    }
}
