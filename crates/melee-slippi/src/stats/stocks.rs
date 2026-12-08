// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from @slippi/slippi-js (LGPL-3.0-or-later, v9.1.3): src/stats/stocks.ts and src/melee/animationUtils.ts.

//! Stock lifetime tracking and KO blast-zone direction classification.

use std::collections::BTreeMap;

use crate::replay::Frame;

use super::common::{did_lose_stock, is_dead};

/// Blast-zone KO direction derived from the death animation state ID (`0x00..=0x0A`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KillDirection {
    Up,
    Down,
    Left,
    Right,
}

impl KillDirection {
    /// Maps a Melee dying action state ID (`0x00..=0x0A`) to its blast-zone direction,
    /// matching `@slippi/slippi-js`'s `getDeathDirection`.
    pub fn from_action_state(action_state_id: u16) -> Option<Self> {
        if action_state_id > 0x0a {
            return None;
        }
        Some(match action_state_id {
            0 => Self::Down,
            1 => Self::Left,
            2 => Self::Right,
            _ => Self::Up,
        })
    }

    /// Arrow glyph for compact UI display.
    pub fn arrow(self) -> &'static str {
        match self {
            Self::Up => "\u{2191}",
            Self::Down => "\u{2193}",
            Self::Left => "\u{2190}",
            Self::Right => "\u{2192}",
        }
    }
}

/// One stock lifecycle for a player (either lost during the match or still alive at match end).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stock {
    /// Port (`0..4`) that owns (or lost) this stock.
    pub victim_port: u8,
    /// Port (`0..4`) credited with the KO, or `None` if still alive or a self-destruct.
    pub killer_port: Option<u8>,
    pub start_frame: i32,
    /// Slippi frame when this stock ended, or `None` if still alive at match end.
    pub end_frame: Option<i32>,
    pub start_percent: f32,
    pub end_percent: Option<f32>,
    pub current_percent: f32,
    /// Stock count when this stock started (e.g., 4, 3, 2, 1).
    pub count: u8,
    /// Stocks remaining immediately after this stock ended (or `count` if still alive).
    pub stocks_left: u8,
    pub death_animation: Option<u16>,
    pub kill_direction: Option<KillDirection>,
    /// Slippi `lastAttackLanded` move ID of the finishing hit, if killed by an opponent move.
    pub kill_move_id: Option<u8>,
    pub self_destruct: bool,
}

pub struct StockComputer {
    ports: Vec<usize>,
    active: [Option<usize>; 4],
    stocks: Vec<Stock>,
}

impl StockComputer {
    pub fn new(ports: &[usize]) -> Self {
        Self {
            ports: ports.to_vec(),
            active: [None; 4],
            stocks: Vec::new(),
        }
    }

    pub fn process_frame(
        &mut self,
        frame_num: i32,
        frame: &Frame,
        all_frames: &BTreeMap<i32, Frame>,
    ) {
        let prev_frame = frame_num.checked_sub(1).and_then(|p| all_frames.get(&p));
        for &port in &self.ports {
            let Some(cur) = frame.post[port] else {
                continue;
            };
            let prev = prev_frame.and_then(|pf| pf.post[port]);
            if let Some(stock_idx) = self.active[port] {
                if let Some(p) = prev
                    && did_lose_stock(&cur, &p)
                {
                    let stock = &mut self.stocks[stock_idx];
                    stock.end_frame = Some(frame_num);
                    stock.end_percent = Some(p.percent);
                    stock.stocks_left = cur.stocks;
                    stock.death_animation = Some(cur.action_state_id);
                    stock.kill_direction = KillDirection::from_action_state(cur.action_state_id);
                    self.active[port] = None;
                } else {
                    self.stocks[stock_idx].current_percent = cur.percent;
                }
            } else if !is_dead(cur.action_state_id) {
                let idx = self.stocks.len();
                self.stocks.push(Stock {
                    victim_port: port as u8,
                    killer_port: None,
                    start_frame: frame_num,
                    end_frame: None,
                    start_percent: 0.0,
                    end_percent: None,
                    current_percent: 0.0,
                    count: cur.stocks,
                    stocks_left: cur.stocks,
                    death_animation: None,
                    kill_direction: None,
                    kill_move_id: None,
                    self_destruct: false,
                });
                self.active[port] = Some(idx);
            }
        }
    }

    pub fn finish(self) -> Vec<Stock> {
        self.stocks
    }
}
