// SPDX-License-Identifier: GPL-3.0-or-later
// Parsing follows Slippi Dolphin's SlippiGame (GPL-2.0-or-later).
// Ported from ssbm-rs's ssbm-slippi at the melee-hd-base tag.

//! Slippi replays (`.slp`): the raw event stream, and the game settings and per-frame data that
//! playback feeds the game.

use std::collections::BTreeMap;

/// Event command bytes.
pub mod event {
    pub const SPLIT_MESSAGE: u8 = 0x10;
    pub const PAYLOAD_SIZES: u8 = 0x35;
    pub const GAME_START: u8 = 0x36;
    pub const PRE_FRAME: u8 = 0x37;
    pub const POST_FRAME: u8 = 0x38;
    pub const GAME_END: u8 = 0x39;
    pub const FRAME_START: u8 = 0x3A;
    pub const ITEM: u8 = 0x3B;
    pub const FRAME_BOOKEND: u8 = 0x3C;
    pub const GECKO_LIST: u8 = 0x3D;
}

pub const GAME_INFO_HEADER_WORDS: usize = 78;
pub const UCF_TOGGLE_WORDS: usize = 8;
pub const NAMETAG_HALVES: usize = 8;
pub const DISPLAY_NAME_BYTES: usize = 31;
pub const GAME_FIRST_FRAME: i32 = -123;
const SPLIT_MESSAGE_DATA_LEN: usize = 512;
const GAME_SHEIK_INTERNAL: u8 = 0x07;
/// Maximum distinct frame entries retained from one replay (~4.6 hours at 60 Hz), preventing
/// memory blowup from sparse/corrupt frame indices even within the `.slpz` byte cap.
const MAX_FRAMES: usize = 1_000_000;
/// Minimum mandatory `GAME_START` payload bytes (4-byte version + 78 u32 game info header words).
const MIN_GAME_START_BYTES: usize = 4 + GAME_INFO_HEADER_WORDS * 4;
/// Minimum mandatory `PRE_FRAME` payload bytes (frame, port, follower, seed, anim, pos/facing,
/// sticks, trigger, buttons — Slippi v0.1.0 prefix).
const MIN_PRE_FRAME_BYTES: usize = 48;
/// Minimum mandatory `POST_FRAME` payload bytes (frame, port, follower, internal character).
const MIN_POST_FRAME_BYTES: usize = 7;
/// Offset of the language byte inside a `GAME_START` payload (Slippi >= 3.12).
const GAME_START_LANGUAGE_OFFSET: usize = 0x2BC;

/// One event: its command byte and payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub command: u8,
    pub payload: Vec<u8>,
}

/// What a pre-frame update records for one character: the inputs playback injects.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PlayerFrame {
    pub random_seed: u32,
    pub animation: u16,
    pub location_x: f32,
    pub location_y: f32,
    pub facing: f32,
    pub joystick_x: f32,
    pub joystick_y: f32,
    pub cstick_x: f32,
    pub cstick_y: f32,
    pub trigger: f32,
    pub buttons: u32,
    pub joystick_x_raw: u8,
    pub percent: f32,
    pub joystick_y_raw: u8,
    pub cstick_x_raw: u8,
    pub cstick_y_raw: u8,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Frame {
    pub random_seed: Option<u32>,
    /// Leaders and followers (Nana) by port.
    pub players: [Option<PlayerFrame>; 4],
    pub followers: [Option<PlayerFrame>; 4],
    /// A post-frame update arrived, so every input of the frame is known.
    pub complete: bool,
}

/// A parsed replay.
#[derive(Clone, Debug, Default)]
pub struct Replay {
    /// Every event in order, split messages joined.
    pub events: Vec<Event>,
    pub version: [u8; 4],
    pub header: Vec<u32>,
    pub random_seed: u32,
    pub ucf_toggles: [u32; UCF_TOGGLE_WORDS],
    pub nametags: [[u16; NAMETAG_HALVES]; 4],
    pub is_pal: u8,
    pub is_frozen_ps: u8,
    /// Game language byte from `GAME_START` (default 1 = English when omitted in older versions).
    pub language: u8,
    pub display_names: [[u8; DISPLAY_NAME_BYTES]; 4],
    /// The Gecko code list the game ran with.
    pub gecko_codes: Vec<u8>,
    pub frames: BTreeMap<i32, Frame>,
    pub game_ended: bool,
    /// Ports whose character was Sheik on the first frame.
    pub sheik_start: [bool; 4],
    /// The unlocks a melee-hd recording of a Vanilla match carries in its metadata.
    pub unlocks: Option<melee_sim::game::gm::Unlocks>,
    /// What played the match (the metadata's `playedOn`), if the file says.
    pub played_on: Option<String>,
    /// The frame of the last `FRAME_START` or `PRE_FRAME` event (0 when none), matching Slippi
    /// Dolphin's `GetLatestIndex`.
    pub latest_index: i32,
    /// The first byte of the last `GAME_END` event, if one was present.
    pub game_end_method: Option<u8>,
}

#[derive(Debug, thiserror::Error)]
pub enum ReplayError {
    #[error("not a Slippi replay")]
    NotSlippi,
    #[error("replay is truncated")]
    Truncated,
    #[error("replay exceeds frame limit")]
    TooLarge,
    #[error("a .slpz that can't be read: {0}")]
    Slpz(#[from] crate::slpz::Error),
}

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn u8(&mut self) -> u8 {
        let v = self.data.get(self.at).copied().unwrap_or(0);
        self.at += 1;
        v
    }
    fn u16(&mut self) -> u16 {
        u16::from(self.u8()) << 8 | u16::from(self.u8())
    }
    fn u32(&mut self) -> u32 {
        u32::from(self.u16()) << 16 | u32::from(self.u16())
    }
    fn f32(&mut self) -> f32 {
        f32::from_bits(self.u32())
    }
    /// Like Slippi's readers: past the end, fields take `default`.
    fn f32_or(&mut self, default: f32) -> f32 {
        if self.at + 4 <= self.data.len() {
            self.f32()
        } else {
            self.at += 4;
            default
        }
    }
}

/// The raw event stream inside a `.slp` file.
pub fn raw_events(file: &[u8]) -> Result<&[u8], ReplayError> {
    if file.first() == Some(&event::PAYLOAD_SIZES) {
        return Ok(file);
    }
    // UBJSON: {U\x03raw[$U#l followed by a big-endian length.
    if file.len() < 15 || file[0] != b'{' || &file[3..6] != b"raw" {
        return Err(ReplayError::NotSlippi);
    }
    let len = u32::from_be_bytes(file[11..15].try_into().unwrap()) as usize;
    // A replay still being written records its length as 0 until it ends: all of it so far.
    let end = if len == 0 {
        file.len()
    } else {
        15usize.saturating_add(len).min(file.len())
    };
    Ok(&file[15..end])
}

/// Walks a raw event stream in order, joining split messages in a single scratch buffer without
/// allocating per event.
fn visit_events(
    raw: &[u8],
    mut f: impl FnMut(u8, &[u8]) -> Result<(), ReplayError>,
) -> Result<(), ReplayError> {
    if raw.first() != Some(&event::PAYLOAD_SIZES) || raw.len() < 2 {
        return Err(ReplayError::NotSlippi);
    }
    let mut sizes = [None::<usize>; 256];
    let n = usize::from(raw[1]);
    sizes[usize::from(event::PAYLOAD_SIZES)] = Some(n);
    let table = raw.get(2..1 + n).ok_or(ReplayError::Truncated)?;
    for entry in table.as_chunks::<3>().0 {
        sizes[usize::from(entry[0])] = Some(usize::from(u16::from_be_bytes([entry[1], entry[2]])));
    }
    let mut split = Vec::new();
    let mut at = 0;
    while at < raw.len() {
        let command = raw[at];
        let Some(size) = sizes[usize::from(command)] else {
            break; // unknown command: Slippi stops here too
        };
        let Some(payload) = raw.get(at + 1..at + 1 + size) else {
            break; // a truncated last event, as in replays of games still in progress
        };
        at += 1 + size;
        if command == event::SPLIT_MESSAGE {
            if payload.len() < SPLIT_MESSAGE_DATA_LEN + 4 {
                return Err(ReplayError::Truncated);
            }
            let block = usize::from(u16::from_be_bytes([
                payload[SPLIT_MESSAGE_DATA_LEN],
                payload[SPLIT_MESSAGE_DATA_LEN + 1],
            ]));
            if block > SPLIT_MESSAGE_DATA_LEN {
                return Err(ReplayError::Truncated);
            }
            split.extend_from_slice(&payload[..block]);
            if payload[SPLIT_MESSAGE_DATA_LEN + 3] != 0 {
                f(payload[SPLIT_MESSAGE_DATA_LEN + 2], &split)?;
                split.clear();
            }
            continue;
        }
        f(command, payload)?;
    }
    Ok(())
}

/// Splits a raw event stream into events, joining split messages.
pub fn parse_events(raw: &[u8]) -> Result<Vec<Event>, ReplayError> {
    let mut events = Vec::new();
    visit_events(raw, |command, payload| {
        events.push(Event {
            command,
            payload: payload.to_vec(),
        });
        Ok(())
    })?;
    Ok(events)
}

impl Replay {
    /// A replay from its file, a `.slp` or a `.slpz` (decompressed first, [`crate::slpz`]),
    /// keeping the raw event list for callers that inspect it (such as `melee-oracle`).
    pub fn parse(file: &[u8]) -> Result<Self, ReplayError> {
        Self::parse_inner(file, true)
    }

    /// Like [`Replay::parse`], but skips retaining [`Replay::events`] (leaving it empty) so
    /// playback doesn't allocate a `Vec<u8>` for each of the 100k+ raw events.
    pub fn parse_playback(file: &[u8]) -> Result<Self, ReplayError> {
        Self::parse_inner(file, false)
    }

    fn parse_inner(file: &[u8], keep_events: bool) -> Result<Self, ReplayError> {
        let file = &*crate::slpz::slp(file)?;
        let raw = raw_events(file)?;
        let mut replay = Replay {
            header: vec![0; GAME_INFO_HEADER_WORDS],
            language: 1,
            ..Replay::default()
        };
        let mut has_game_start = false;
        visit_events(raw, |command, payload| {
            replay.apply_event(command, payload, &mut has_game_start)?;
            if keep_events {
                replay.events.push(Event {
                    command,
                    payload: payload.to_vec(),
                });
            }
            Ok(())
        })?;
        if !has_game_start {
            return Err(ReplayError::Truncated);
        }
        let (unlocks, played_on) = crate::metadata::unlocks_and_played_on(file);
        replay.unlocks = unlocks;
        replay.played_on = played_on;
        Ok(replay)
    }

    fn frame_mut(&mut self, frame: i32) -> Result<&mut Frame, ReplayError> {
        if !self.frames.contains_key(&frame) && self.frames.len() >= MAX_FRAMES {
            return Err(ReplayError::TooLarge);
        }
        Ok(self.frames.entry(frame).or_default())
    }

    fn apply_event(
        &mut self,
        command: u8,
        payload: &[u8],
        has_game_start: &mut bool,
    ) -> Result<(), ReplayError> {
        let mut r = Reader {
            data: payload,
            at: 0,
        };
        match command {
            event::GAME_START => {
                if payload.len() < MIN_GAME_START_BYTES {
                    return Err(ReplayError::Truncated);
                }
                self.game_start(&mut r);
                *has_game_start = true;
            }
            event::GECKO_LIST => self.gecko_codes = payload.to_vec(),
            event::FRAME_START => {
                if payload.len() < 8 {
                    return Ok(());
                }
                let frame = r.u32() as i32;
                let seed = r.u32();
                self.latest_index = frame;
                self.frame_mut(frame)?.random_seed = Some(seed);
            }
            event::PRE_FRAME => {
                if payload.len() < MIN_PRE_FRAME_BYTES {
                    return Ok(());
                }
                let frame = r.u32() as i32;
                let port = usize::from(r.u8() & 3);
                let follower = r.u8() != 0;
                let p = pre_frame(&mut r);
                self.latest_index = frame;
                let f = self.frame_mut(frame)?;
                if follower {
                    f.followers[port] = Some(p);
                } else {
                    f.players[port] = Some(p);
                }
            }
            event::POST_FRAME => {
                if payload.len() < MIN_POST_FRAME_BYTES {
                    return Ok(());
                }
                let frame = r.u32() as i32;
                let port = usize::from(r.u8() & 3);
                let _follower = r.u8();
                if frame == GAME_FIRST_FRAME && r.u8() == GAME_SHEIK_INTERNAL {
                    self.sheik_start[port] = true;
                }
                self.frame_mut(frame)?.complete = true;
            }
            event::GAME_END => {
                self.game_ended = true;
                self.game_end_method = payload.first().copied();
            }
            _ => {}
        }
        Ok(())
    }

    fn game_start(&mut self, r: &mut Reader) {
        for v in &mut self.version {
            *v = r.u8();
        }
        for w in &mut self.header {
            *w = r.u32();
        }
        self.random_seed = r.u32();
        let has_ucf = self.version[0] >= 1;
        for t in &mut self.ucf_toggles {
            *t = if has_ucf { r.u32() } else { 0 };
        }
        for tag in &mut self.nametags {
            for h in tag.iter_mut() {
                *h = r.u16();
            }
        }
        self.is_pal = r.u8();
        self.is_frozen_ps = r.u8();
        let _minor_scene = r.u8();
        let _major_scene = r.u8();
        for name in &mut self.display_names {
            for b in name.iter_mut() {
                *b = r.u8();
            }
        }
        self.language = r.data.get(GAME_START_LANGUAGE_OFFSET).copied().unwrap_or(1);
    }

    pub fn player_exists(&self, port: usize) -> bool {
        port < 4
            && self
                .header
                .get(24 + 9 * port)
                .is_some_and(|w| w >> 16 & 0xFF != 3)
    }

    pub fn version_at_least(&self, major: u8, minor: u8) -> bool {
        (self.version[0], self.version[1]) >= (major, minor)
    }
}

fn pre_frame(r: &mut Reader) -> PlayerFrame {
    let mut p = PlayerFrame {
        random_seed: r.u32(),
        animation: r.u16(),
        location_x: r.f32(),
        location_y: r.f32(),
        facing: r.f32(),
        joystick_x: r.f32(),
        joystick_y: r.f32(),
        cstick_x: r.f32(),
        cstick_y: r.f32(),
        trigger: r.f32(),
        buttons: r.u32(),
        ..PlayerFrame::default()
    };
    let _physical_buttons = r.u16();
    let _l = r.f32();
    let _r = r.f32();
    p.joystick_x_raw = r.u8();
    p.percent = r.f32_or(f32::from_bits(0xFFFF_FFFF));
    p.joystick_y_raw = r.u8();
    p.cstick_x_raw = r.u8();
    p.cstick_y_raw = r.u8();
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A replay still being written records its event stream's length as 0 (Slippi writes it
    /// at the end): it's read to the file's end, its last event cut short left out.
    #[test]
    fn a_replay_still_being_written_reads_to_its_end() {
        let path = melee_local_data::bench_replay("ganon-captain-fd");
        let whole = std::fs::read(&path).expect("the benchmark replay");
        let done = Replay::parse(&whole).expect("the replay");
        let len = u32::from_be_bytes(whole[11..15].try_into().unwrap()) as usize;
        let mut written = whole[..15 + len].to_vec();
        written[11..15].copy_from_slice(&[0; 4]);
        let r = Replay::parse(&written).expect("the replay so far");
        assert_eq!(r.frames, done.frames);
        assert!(r.game_ended);
        // Cut in the middle of an event: the frames before it are all there.
        written.truncate(15 + len / 2 + 3);
        let r = Replay::parse(&written).expect("half the replay");
        assert!(!r.game_ended);
        let last = *r.frames.keys().next_back().unwrap();
        assert!(last > 5000 && last < *done.frames.keys().next_back().unwrap());
        assert!(r.frames.range(..last).all(|(i, f)| done.frames[i] == *f));
    }

    #[test]
    fn malformed_split_message_returns_error_instead_of_panicking() {
        // SPLIT_MESSAGE declared with payload size smaller than 516 bytes.
        let short_split = [
            event::PAYLOAD_SIZES,
            4,
            event::SPLIT_MESSAGE,
            0,
            4,
            event::SPLIT_MESSAGE,
            1,
            2,
            3,
            4,
        ];
        assert!(matches!(
            parse_events(&short_split),
            Err(ReplayError::Truncated)
        ));

        // SPLIT_MESSAGE with valid 516-byte payload but block length > 512.
        let mut bad_block = vec![
            event::PAYLOAD_SIZES,
            4,
            event::SPLIT_MESSAGE,
            (516u16 >> 8) as u8,
            (516u16 & 0xFF) as u8,
            event::SPLIT_MESSAGE,
        ];
        let mut payload = vec![0u8; 516];
        payload[512..514].copy_from_slice(&600u16.to_be_bytes());
        bad_block.extend_from_slice(&payload);
        assert!(matches!(
            parse_events(&bad_block),
            Err(ReplayError::Truncated)
        ));
    }

    #[test]
    fn replay_without_game_start_is_rejected_and_language_survives_parse_playback() {
        // Payload sizes table only, no GAME_START event -> Truncated.
        let no_start = [
            event::PAYLOAD_SIZES,
            4,
            event::GAME_END,
            0,
            1,
            event::GAME_END,
            1,
        ];
        assert!(matches!(
            Replay::parse(&no_start),
            Err(ReplayError::Truncated)
        ));

        // Build minimal replay with GAME_START carrying language = 0 (Japanese) at 0x2BC.
        let gs_len: u16 = 0x2BD;
        let mut raw = vec![
            event::PAYLOAD_SIZES,
            4,
            event::GAME_START,
            (gs_len >> 8) as u8,
            (gs_len & 0xFF) as u8,
            event::GAME_START,
        ];
        let mut gs = vec![0u8; usize::from(gs_len)];
        gs[0] = 3;
        gs[1] = 12;
        gs[0x2BC] = 0; // Japanese
        raw.extend_from_slice(&gs);
        let parsed = Replay::parse_playback(&raw).expect("valid minimal game start");
        assert!(parsed.events.is_empty());
        assert_eq!(parsed.language, 0);
        assert_eq!(crate::write::setup(&parsed).language, 0);
    }

    #[test]
    fn parse_playback_matches_parse_without_retaining_events() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/bench");
        let mut checked = 0;
        for entry in std::fs::read_dir(&dir).expect("bench dir") {
            let path = entry.unwrap().path();
            if path.extension().is_none_or(|x| x != "slp") {
                continue;
            }
            let slp = std::fs::read(&path).unwrap();
            let slpz = crate::slpz::compress(&slp).unwrap();
            for (kind, bytes) in [("slp", slp.as_slice()), ("slpz", slpz.as_slice())] {
                let full = Replay::parse(bytes).unwrap();
                let play = Replay::parse_playback(bytes).unwrap();
                assert!(!full.events.is_empty(), "{}: {kind}", path.display());
                assert!(play.events.is_empty(), "{}: {kind}", path.display());
                assert_eq!(play.version, full.version);
                assert_eq!(play.header, full.header);
                assert_eq!(play.random_seed, full.random_seed);
                assert_eq!(play.ucf_toggles, full.ucf_toggles);
                assert_eq!(play.nametags, full.nametags);
                assert_eq!(play.is_pal, full.is_pal);
                assert_eq!(play.is_frozen_ps, full.is_frozen_ps);
                assert_eq!(play.display_names, full.display_names);
                assert_eq!(play.gecko_codes, full.gecko_codes);
                assert_eq!(play.frames, full.frames);
                assert_eq!(play.game_ended, full.game_ended);
                assert_eq!(play.sheik_start, full.sheik_start);
                assert_eq!(play.unlocks, full.unlocks);
                assert_eq!(play.played_on, full.played_on);
                let expected_latest = full
                    .events
                    .iter()
                    .rev()
                    .find(|e| matches!(e.command, event::FRAME_START | event::PRE_FRAME))
                    .and_then(|e| e.payload.get(..4))
                    .map_or(0, |b| i32::from_be_bytes(b.try_into().unwrap()));
                let expected_end = full
                    .events
                    .iter()
                    .rev()
                    .find(|e| e.command == event::GAME_END)
                    .and_then(|e| e.payload.first().copied());
                assert_eq!(play.latest_index, expected_latest);
                assert_eq!(full.latest_index, expected_latest);
                assert_eq!(play.game_end_method, expected_end);
                assert_eq!(full.game_end_method, expected_end);
            }
            checked += 1;
        }
        assert!(checked >= 6);

        // Verify metadata single-pass extracts both unlocks and playedOn, and LRAS game_end_method.
        let gs_len = MIN_GAME_START_BYTES as u16;
        let mut raw = vec![
            event::PAYLOAD_SIZES,
            10,
            event::GAME_START,
            (gs_len >> 8) as u8,
            (gs_len & 0xFF) as u8,
            event::FRAME_START,
            0,
            8,
            event::GAME_END,
            0,
            2,
        ];
        raw.push(event::GAME_START);
        let mut gs = vec![0u8; MIN_GAME_START_BYTES];
        gs[0] = 3;
        gs[1] = 14;
        raw.extend_from_slice(&gs);
        raw.push(event::FRAME_START);
        raw.extend_from_slice(&42i32.to_be_bytes());
        raw.extend_from_slice(&0x1234_5678u32.to_be_bytes());
        raw.extend_from_slice(&[event::GAME_END, 7, 0]);
        let unlocks = melee_sim::game::gm::Unlocks {
            characters: 0x3FF,
            stages: 0x1FF,
            language: 1,
            records: 99,
            trophy_11a: 3,
            codes: 5,
        };
        let mut slp = b"{U\x03raw[$U#l".to_vec();
        slp.extend_from_slice(&(raw.len() as u32).to_be_bytes());
        slp.extend_from_slice(&raw);
        slp.extend_from_slice(b"U\x08metadata{U\x08playedOnSU\x08melee-hd");
        crate::metadata::write_unlocks(&mut slp, &unlocks);
        slp.extend_from_slice(b"}}");
        let full = Replay::parse(&slp).unwrap();
        let play = Replay::parse_playback(&slp).unwrap();
        assert!(play.events.is_empty());
        assert_eq!(play.latest_index, 42);
        assert_eq!(play.game_end_method, Some(7));
        assert_eq!(play.unlocks, Some(unlocks));
        assert_eq!(play.played_on.as_deref(), Some("melee-hd"));
        assert_eq!(full.latest_index, 42);
        assert_eq!(full.game_end_method, Some(7));
        assert_eq!(full.unlocks, Some(unlocks));
        assert_eq!(full.played_on.as_deref(), Some("melee-hd"));
    }
}
