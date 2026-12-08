// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from @slippi/slippi-js (LGPL-3.0-or-later, v9.1.3): src/stats/inputs.ts.

//! Digital and analog controller input counting matching `@slippi/slippi-js`.

use std::collections::BTreeMap;

use crate::replay::Frame;

use super::common::FIRST_PLAYABLE_FRAME;

/// Per-player digital and analog input totals over playable frames (`frame >= -39`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputCounts {
    pub buttons: u32,
    pub triggers: u32,
    pub cstick: u32,
    pub joystick: u32,
    pub total: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JoystickRegion {
    Dz = 0,
    Ne = 1,
    Se = 2,
    Sw = 3,
    Nw = 4,
    N = 5,
    E = 6,
    S = 7,
    W = 8,
}

pub struct InputComputer {
    ports: Vec<usize>,
    counts: [InputCounts; 4],
}

impl InputComputer {
    pub fn new(ports: &[usize]) -> Self {
        Self {
            ports: ports.to_vec(),
            counts: [InputCounts::default(); 4],
        }
    }

    pub fn process_frame(
        &mut self,
        frame_num: i32,
        frame: &Frame,
        all_frames: &BTreeMap<i32, Frame>,
    ) {
        if frame_num < FIRST_PLAYABLE_FRAME {
            return;
        }
        let Some(prev_frame) = frame_num.checked_sub(1).and_then(|p| all_frames.get(&p)) else {
            return;
        };
        for &port in &self.ports {
            let (Some(cur), Some(prev)) = (frame.players[port], prev_frame.players[port]) else {
                continue;
            };
            let c = &mut self.counts[port];

            // Digital button rising edges across bits 0..12 (`0x0FFF`, matching slippi-js).
            let button_changes = (!prev.physical_buttons) & cur.physical_buttons & 0x0FFF;
            let new_buttons = button_changes.count_ones();
            c.buttons += new_buttons;
            c.total += new_buttons;

            // Main control stick region transitions (ignoring return to deadzone).
            let prev_stick = joystick_region(prev.joystick_x, prev.joystick_y);
            let cur_stick = joystick_region(cur.joystick_x, cur.joystick_y);
            if prev_stick != cur_stick && cur_stick != JoystickRegion::Dz {
                c.joystick += 1;
                c.total += 1;
            }

            // C-stick region transitions (ignoring return to deadzone).
            let prev_cstick = joystick_region(prev.cstick_x, prev.cstick_y);
            let cur_cstick = joystick_region(cur.cstick_x, cur.cstick_y);
            if prev_cstick != cur_cstick && cur_cstick != JoystickRegion::Dz {
                c.cstick += 1;
                c.total += 1;
            }

            // Analog L/R trigger presses crossing 0.3 independently (f64 comparison matching JS).
            if f64::from(prev.physical_l_trigger) < 0.3 && f64::from(cur.physical_l_trigger) >= 0.3
            {
                c.triggers += 1;
                c.total += 1;
            }
            if f64::from(prev.physical_r_trigger) < 0.3 && f64::from(cur.physical_r_trigger) >= 0.3
            {
                c.triggers += 1;
                c.total += 1;
            }
        }
    }

    pub fn counts(&self, port: usize) -> InputCounts {
        self.counts[port]
    }
}

fn joystick_region(x: f32, y: f32) -> JoystickRegion {
    // Widen to f64 before comparing against 0.2875 (exact JS DataView.getFloat32 -> number
    // semantics; 23/80 in f32 is 0.2874999940395355 < 0.2875_f64).
    let x = f64::from(x);
    let y = f64::from(y);
    if x >= 0.2875 && y >= 0.2875 {
        JoystickRegion::Ne
    } else if x >= 0.2875 && y <= -0.2875 {
        JoystickRegion::Se
    } else if x <= -0.2875 && y <= -0.2875 {
        JoystickRegion::Sw
    } else if x <= -0.2875 && y >= 0.2875 {
        JoystickRegion::Nw
    } else if y >= 0.2875 {
        JoystickRegion::N
    } else if x >= 0.2875 {
        JoystickRegion::E
    } else if y <= -0.2875 {
        JoystickRegion::S
    } else if x <= -0.2875 {
        JoystickRegion::W
    } else {
        JoystickRegion::Dz
    }
}
