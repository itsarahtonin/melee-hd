// SPDX-License-Identifier: GPL-3.0-or-later

//! Tier 1 match summary and stock timeline computed directly from a parsed [`Replay`]:
//! stage, ruleset, end method, per-player damage/kills/deaths/SDs/L-cancel%/IPM, and a
//! chronological stock-loss timeline for click-to-seek navigation and seek-bar markers.

use std::collections::BTreeMap;

use melee_sim::game::slippi::parse_codes;
use melee_sim::game::state::Rules;

use crate::playback::playback_codes;
use crate::replay::{GAME_FIRST_FRAME, Replay, event};

/// How the match ended (`GAME_END` event byte 0).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndMethod {
    Time,
    Game,
    NoContest,
    Resolved,
    Unfinished,
    Unknown(u8),
}

impl EndMethod {
    fn from_raw(ended: bool, method: Option<u8>) -> Self {
        match (ended, method) {
            (_, Some(1)) => Self::Time,
            (_, Some(2)) => Self::Game,
            (_, Some(3)) => Self::NoContest,
            (_, Some(7)) => Self::Resolved,
            (_, Some(other)) => Self::Unknown(other),
            (false, None) => Self::Unfinished,
            (true, None) => Self::Game,
        }
    }

    pub fn label(self, lras_port: Option<u8>) -> String {
        match self {
            Self::Time => "Time".to_owned(),
            Self::Game => "Game".to_owned(),
            Self::Resolved => "Resolved".to_owned(),
            Self::NoContest => match lras_port {
                Some(p) => format!("No Contest (P{} LRAS)", p + 1),
                None => "No Contest".to_owned(),
            },
            Self::Unfinished => "Unfinished".to_owned(),
            Self::Unknown(code) => format!("End ({code})"),
        }
    }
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
    pub rules_label: String,
    pub first_frame: i32,
    pub last_frame: i32,
    pub end_method: EndMethod,
    pub lras_initiator: Option<u8>,
    pub players: Vec<PlayerStats>,
    pub stock_losses: Vec<StockLoss>,
}

impl MatchStats {
    /// Computes Tier 1 match statistics directly from a parsed [`Replay`].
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

        let rules_label = format_rules_label(replay);

        // Extract LRAS initiator byte from the last GAME_END event if present.
        let mut lras_initiator = None;
        for ev in &replay.events {
            if ev.command == event::GAME_END && ev.payload.len() >= 2 {
                let raw = ev.payload[1] as i8;
                lras_initiator = (0..4).contains(&raw).then_some(raw as u8);
            }
        }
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

        // Deduplicate leader POST_FRAME updates by (frame, port), keeping the latest (post-rollback).
        #[derive(Clone, Copy)]
        struct PostSample {
            percent: f32,
            last_hit_by: u8,
            stocks: u8,
            l_cancel: u8,
        }
        let mut post_by_frame: BTreeMap<i32, [Option<PostSample>; 4]> = BTreeMap::new();
        for ev in &replay.events {
            if ev.command != event::POST_FRAME || ev.payload.len() < 33 {
                continue;
            }
            let p = &ev.payload;
            // Skip follower (Nana) frames.
            if p[5] != 0 {
                continue;
            }
            let port = usize::from(p[4]);
            if port >= 4 || !active[port] {
                continue;
            }
            let frame = i32::from_be_bytes([p[0], p[1], p[2], p[3]]);
            let percent = f32::from_be_bytes([p[21], p[22], p[23], p[24]]);
            let last_hit_by = p[31];
            let stocks = p[32];
            let l_cancel = p.get(50).copied().unwrap_or(0);
            post_by_frame.entry(frame).or_default()[port] = Some(PostSample {
                percent: if percent.is_finite() && percent >= 0.0 {
                    percent
                } else {
                    0.0
                },
                last_hit_by,
                stocks,
                l_cancel,
            });
        }

        let mut prev: [Option<PostSample>; 4] = [None; 4];
        let mut death_percent_sum = [0.0f32; 4];
        let mut stock_losses = Vec::new();
        let active_count = active.iter().filter(|&&a| a).count();

        for (frame, row) in &post_by_frame {
            for port in 0..4usize {
                let Some(cur) = row[port] else { continue };
                if let Some(p) = prev[port] {
                    // Damage taken / dealt (same stock, positive delta).
                    if cur.stocks == p.stocks && cur.percent > p.percent {
                        let delta = cur.percent - p.percent;
                        if let Some(victim) = &mut players_by_port[port] {
                            victim.damage_taken += delta;
                        }
                        let attacker =
                            resolve_attacker(cur.last_hit_by, port, &active, active_count);
                        if let Some(att) = attacker
                            && let Some(dealer) = &mut players_by_port[usize::from(att)]
                        {
                            dealer.damage_dealt += delta;
                        }
                    }

                    // Stock loss event.
                    if cur.stocks < p.stocks {
                        let killer_port = (cur.last_hit_by < 4
                            && usize::from(cur.last_hit_by) != port
                            && active[usize::from(cur.last_hit_by)])
                        .then_some(cur.last_hit_by);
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
                            frame: *frame,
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
                prev[port] = Some(cur);
            }
        }

        // Inputs per minute (IPM) from deduplicated PRE_FRAME inputs over live frames (`frame >= 0`).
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
            if frame < 0 {
                continue;
            }
            playable_frames += 1;
            for port in 0..4usize {
                if !active[port] {
                    continue;
                }
                let Some(pf) = f.players[port] else { continue };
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
            rules_label,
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

fn resolve_attacker(
    last_hit_by: u8,
    victim_port: usize,
    active: &[bool; 4],
    _active_count: usize,
) -> Option<u8> {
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

fn format_rules_label(replay: &Replay) -> String {
    let applied = parse_codes(&playback_codes(&replay.gecko_codes));
    match Rules::from_codes(&applied) {
        Ok(rules) if rules == Rules::VANILLA => "Vanilla".to_owned(),
        Ok(rules) => {
            let mut parts = vec![format!("Slippi {}", rules.short_name())];
            if replay.is_pal != 0 {
                parts.push("PAL".to_owned());
            }
            parts.join(" · ")
        }
        Err(_) => format!(
            "Slippi {}.{}.{}",
            replay.version[0], replay.version[1], replay.version[2]
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replay::{Event, Frame, PlayerFrame};

    #[test]
    fn computes_stock_losses_damage_l_cancels_and_ipm() {
        let mut r = Replay {
            version: [3, 20, 0, 0],
            header: vec![0u32; 78],
            game_ended: true,
            game_end_method: Some(2),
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

        let make_post = |frame: i32, port: u8, pct: f32, hit_by: u8, stocks: u8, lc: u8| {
            let mut payload = vec![0u8; 52];
            payload[0..4].copy_from_slice(&frame.to_be_bytes());
            payload[4] = port;
            payload[5] = 0; // leader
            payload[21..25].copy_from_slice(&pct.to_be_bytes());
            payload[31] = hit_by;
            payload[32] = stocks;
            payload[50] = lc;
            Event {
                command: event::POST_FRAME,
                payload,
            }
        };

        // Frame 0: both at 0%, 4 stocks.
        r.events.push(make_post(0, 0, 0.0, 6, 4, 0));
        r.events.push(make_post(0, 1, 0.0, 6, 4, 0));
        // Frame 10: P0 hits P1 for 12% and hits an L-cancel.
        r.events.push(make_post(10, 0, 0.0, 6, 4, 1));
        r.events.push(make_post(10, 1, 12.0, 0, 4, 0));
        // Frame 20: P0 misses an L-cancel; P1 loses a stock at 12% hit by P0.
        r.events.push(make_post(20, 0, 0.0, 6, 4, 2));
        r.events.push(make_post(20, 1, 0.0, 0, 3, 0));
        // Frame 30: P0 SDs at 0% (last_hit_by = 6).
        r.events.push(make_post(30, 0, 0.0, 6, 3, 0));
        r.events.push(make_post(30, 1, 0.0, 6, 3, 0));

        // Add 60 playable frames (1 second = 1/60 min) with 2 button presses for P0 -> 120 IPM.
        for f in 0..60 {
            let mut fr = Frame::default();
            let mut p0 = PlayerFrame::default();
            if f == 5 {
                p0.buttons = 0x0100; // A
            } else if f == 15 {
                p0.buttons = 0x0200; // B
            }
            fr.players[0] = Some(p0);
            fr.players[1] = Some(PlayerFrame::default());
            r.frames.insert(f, fr);
        }

        let stats = MatchStats::from_replay(&r);
        assert_eq!(stats.stage_kind, 31);
        assert_eq!(stats.end_method, EndMethod::Game);
        assert_eq!(stats.players.len(), 2);

        let p0 = &stats.players[0];
        assert_eq!(p0.display_name, "Sarah");
        assert_eq!(p0.kills, 1);
        assert_eq!(p0.deaths, 1);
        assert_eq!(p0.self_destructs, 1);
        assert!((p0.damage_dealt - 12.0).abs() < 0.01);
        assert_eq!(p0.l_cancel_success, 1);
        assert_eq!(p0.l_cancel_fail, 1);
        assert_eq!(p0.l_cancel_rate(), Some(50.0));
        assert!((p0.inputs_per_minute - 120.0).abs() < 0.5);

        let p1 = &stats.players[1];
        assert_eq!(p1.cpu_level, Some(9));
        assert_eq!(p1.deaths, 1);
        assert_eq!(p1.self_destructs, 0);
        assert_eq!(p1.avg_death_percent, Some(12.0));

        assert_eq!(stats.stock_losses.len(), 2);
        assert_eq!(stats.stock_losses[0].frame, 20);
        assert_eq!(stats.stock_losses[0].victim_port, 1);
        assert_eq!(stats.stock_losses[0].killer_port, Some(0));
        assert!(!stats.stock_losses[0].self_destruct);
        assert_eq!(stats.stock_losses[1].frame, 30);
        assert_eq!(stats.stock_losses[1].victim_port, 0);
        assert!(stats.stock_losses[1].self_destruct);
    }

    #[test]
    fn parses_real_bench_replay_stats() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../data/bench/fox-marth-bf.slp"
        );
        let bytes = std::fs::read(path).expect("bench replay");
        let replay = Replay::parse(&bytes).expect("parse replay");
        let stats = MatchStats::from_replay(&replay);
        assert_eq!(stats.players.len(), 2);
        assert!(!stats.stock_losses.is_empty());
        assert!(stats.players.iter().any(|p| p.damage_dealt > 0.0));
    }
}
