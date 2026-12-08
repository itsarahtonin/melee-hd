// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from @slippi/slippi-js (LGPL-3.0-or-later, v9.1.3): src/melee/moves.json and src/melee/framedata.json.

//! Melee move names and per-character aerial landing lag data used by stats calculators and UI.

use super::common::state;

/// Full Melee move name for a Slippi `lastAttackLanded` move ID.
pub fn move_name(move_id: u8) -> Option<&'static str> {
    Some(match move_id {
        1 => "Miscellaneous",
        2..=4 => "Jab",
        5 => "Rapid Jabs",
        6 => "Dash Attack",
        7 => "Forward Tilt",
        8 => "Up Tilt",
        9 => "Down Tilt",
        10 => "Forward Smash",
        11 => "Up Smash",
        12 => "Down Smash",
        13 => "Neutral Air",
        14 => "Forward Air",
        15 => "Back Air",
        16 => "Up Air",
        17 => "Down Air",
        18 => "Neutral B",
        19 => "Side B",
        20 => "Up B",
        21 => "Down B",
        50 => "Getup Attack",
        51 => "Getup Attack (Slow)",
        52 => "Grab Pummel",
        53 => "Forward Throw",
        54 => "Back Throw",
        55 => "Up Throw",
        56 => "Down Throw",
        61 => "Edge Attack (Slow)",
        62 => "Edge Attack",
        _ => return None,
    })
}

/// Short Melee move name for a Slippi `lastAttackLanded` move ID.
pub fn move_short_name(move_id: u8) -> Option<&'static str> {
    Some(match move_id {
        1 => "misc",
        2..=4 => "jab",
        5 => "rapid-jabs",
        6 => "dash",
        7 => "ftilt",
        8 => "utilt",
        9 => "dtilt",
        10 => "fsmash",
        11 => "usmash",
        12 => "dsmash",
        13 => "nair",
        14 => "fair",
        15 => "bair",
        16 => "uair",
        17 => "dair",
        18 => "neutral-b",
        19 => "side-b",
        20 => "up-b",
        21 => "down-b",
        50 => "getup",
        51 => "getup-slow",
        52 => "pummel",
        53 => "fthrow",
        54 => "bthrow",
        55 => "uthrow",
        56 => "dthrow",
        61 => "edge-slow",
        62 => "edge",
        _ => return None,
    })
}

/// `(landing_lag, l_cancelled_landing_lag)` per internal character ID (`0x00..=0x1A`) for
/// `[nair, fair, bair, uair, dair]`, matching `@slippi/slippi-js` `framedata.json`.
const AERIAL_LANDING_LAG: [[(u32, u32); 5]; 27] = [
    /* 0x00 Mario */ [(16, 8), (21, 10), (15, 7), (15, 7), (23, 11)],
    /* 0x01 Fox */ [(15, 7), (22, 11), (20, 10), (18, 9), (18, 9)],
    /* 0x02 Captain Falcon */ [(15, 7), (19, 9), (18, 9), (15, 7), (24, 12)],
    /* 0x03 Donkey Kong */ [(20, 10), (30, 15), (15, 7), (25, 12), (31, 15)],
    /* 0x04 Kirby */ [(15, 7), (20, 10), (15, 7), (15, 7), (20, 10)],
    /* 0x05 Bowser */ [(30, 15), (30, 15), (35, 17), (30, 15), (40, 20)],
    /* 0x06 Link */ [(15, 7), (15, 7), (15, 7), (30, 15), (50, 25)],
    /* 0x07 Sheik */ [(16, 8), (16, 8), (16, 8), (24, 12), (20, 10)],
    /* 0x08 Ness */ [(22, 11), (18, 9), (18, 9), (18, 9), (28, 14)],
    /* 0x09 Peach */ [(17, 8), (25, 12), (15, 7), (15, 7), (15, 7)],
    /* 0x0a Popo */ [(20, 10), (20, 10), (20, 10), (32, 16), (25, 12)],
    /* 0x0b Nana */ [(20, 10), (20, 10), (20, 10), (32, 16), (25, 12)],
    /* 0x0c Pikachu */ [(15, 7), (20, 10), (30, 15), (26, 13), (40, 20)],
    /* 0x0d Samus */ [(15, 7), (15, 7), (15, 7), (15, 7), (15, 7)],
    /* 0x0e Yoshi */ [(15, 7), (21, 10), (15, 7), (19, 9), (26, 13)],
    /* 0x0f Jigglypuff */ [(20, 10), (20, 10), (20, 10), (20, 10), (30, 15)],
    /* 0x10 Mewtwo */ [(26, 13), (25, 12), (28, 14), (20, 10), (28, 14)],
    /* 0x11 Luigi */ [(15, 7), (25, 12), (15, 7), (15, 7), (18, 9)],
    /* 0x12 Marth */ [(15, 7), (15, 7), (24, 12), (15, 7), (32, 16)],
    /* 0x13 Zelda */ [(18, 9), (18, 9), (18, 9), (25, 12), (24, 12)],
    /* 0x14 Young Link */ [(15, 7), (15, 7), (15, 7), (30, 15), (50, 25)],
    /* 0x15 Dr. Mario */ [(18, 9), (25, 12), (18, 9), (18, 9), (24, 12)],
    /* 0x16 Falco */ [(15, 7), (22, 11), (20, 10), (18, 9), (18, 9)],
    /* 0x17 Pichu */ [(12, 6), (15, 7), (18, 9), (18, 9), (26, 13)],
    /* 0x18 Mr. Game & Watch */ [(15, 7), (25, 12), (18, 9), (15, 7), (20, 10)],
    /* 0x19 Ganondorf */ [(25, 12), (25, 12), (25, 12), (25, 12), (35, 17)],
    /* 0x1a Roy */ [(20, 10), (20, 10), (24, 12), (18, 9), (32, 16)],
];

/// Returns `(landing_lag, l_cancelled_landing_lag)` for an aerial landing animation and internal
/// character ID, if recognized.
pub fn aerial_landing_lag(animation: u16, internal_char_id: u8) -> Option<(u32, u32)> {
    let aerial_idx = match animation {
        state::AERIAL_NAIR_LANDING => 0,
        state::AERIAL_FAIR_LANDING => 1,
        state::AERIAL_BAIR_LANDING => 2,
        state::AERIAL_UAIR_LANDING => 3,
        state::AERIAL_DAIR_LANDING => 4,
        _ => return None,
    };
    AERIAL_LANDING_LAG
        .get(usize::from(internal_char_id))
        .map(|row| row[aerial_idx])
}
