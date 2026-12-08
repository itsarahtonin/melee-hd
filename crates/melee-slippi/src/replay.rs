// SPDX-License-Identifier: GPL-3.0-or-later
// Parsing follows Slippi Dolphin's SlippiGame (GPL-2.0-or-later).
// Ported from ssbm-rs's ssbm-slippi at the melee-hd-base tag.

//! Slippi replays (`.slp`): the raw event stream, and the game settings and per-frame data that
//! playback feeds the game.

use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};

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
/// Maximum cumulative bytes assembled for a single `SPLIT_MESSAGE` event (valid Gecko lists are a
/// few KiB), preventing unbounded memory growth from unterminated `SPLIT_MESSAGE` streams.
const MAX_SPLIT_MESSAGE_BYTES: usize = 1 << 20;
const GAME_SHEIK_INTERNAL: u8 = 0x07;
/// Maximum distinct frame entries retained from one replay (~4.6 hours at 60 Hz, well above the
/// 99-minute VS timer), while [`MIN_BYTES_PER_FRAME`] prevents sparse-event memory amplification.
const MAX_FRAMES: usize = 1_000_000;
/// Minimum event bytes expected per distinct frame beyond `MIN_FREE_FRAMES` (`size_of::<Frame>()`
/// is ~640 bytes, so a crafted stream of 9-byte `FRAME_START`-only events would otherwise amplify
/// memory ~70x; `MIN_BYTES_PER_FRAME = 32` caps worst-case amplification to ~20x without affecting
/// real replays).
const MIN_BYTES_PER_FRAME: usize = 32;
const MIN_FREE_FRAMES: usize = 4096;
/// Bounded read chunk size for [`LiveParser::extend_file`] (strictly larger than the maximum
/// single Slippi event, 1 + u16::MAX = 65,536 bytes, so every complete event fits in one chunk).
const LIVE_CHUNK_BYTES: usize = 1 << 20;
/// Maximum trailing UBJSON metadata suffix accepted by [`LiveParser::extend_file`].
const MAX_LIVE_METADATA_BYTES: u64 = 16 << 20;
/// Maximum bytes staged in memory for a single atomic live append call.
const MAX_LIVE_STAGE_BYTES: usize = 512 << 20;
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
    pub physical_buttons: u16,
    pub physical_l_trigger: f32,
    pub physical_r_trigger: f32,
    pub joystick_x_raw: u8,
    pub percent: f32,
    pub joystick_y_raw: u8,
    pub cstick_x_raw: u8,
    pub cstick_y_raw: u8,
}

/// Compact post-frame leader snapshot captured during parsing so full match stats work
/// identically on [`Replay::parse`], [`Replay::parse_playback`], and [`LiveParser`] without
/// retaining raw [`Event`] buffers.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PostFrame {
    pub internal_char_id: u8,
    pub action_state_id: u16,
    pub position_x: f32,
    pub position_y: f32,
    pub facing: f32,
    pub percent: f32,
    pub shield_size: f32,
    pub last_attack_landed: u8,
    pub current_combo_count: u8,
    pub last_hit_by: u8,
    pub stocks: u8,
    pub action_state_counter: f32,
    pub has_action_state_counter: bool,
    pub airborne: u8,
    pub l_cancel: u8,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Frame {
    pub random_seed: Option<u32>,
    /// Leaders and followers (Nana) by port.
    pub players: [Option<PlayerFrame>; 4],
    pub followers: [Option<PlayerFrame>; 4],
    /// Compact leader `POST_FRAME` summary by port, cleared on rollback retry (`FRAME_START`).
    pub post: [Option<PostFrame>; 4],
    /// A post-frame update arrived, so every input of the frame is known.
    pub complete: bool,
}

impl PlayerFrame {
    /// Bitwise equality across simulation-input fields (including floats via `to_bits`), so
    /// byte-identical frames carrying a `NaN` sentinel (such as pre-frames without `percent`)
    /// compare equal. Stats-only physical inputs (`physical_buttons`, `physical_l_trigger`,
    /// `physical_r_trigger`) are excluded like [`Frame::post`] so `--comm` live-mirror integrity
    /// checks aren't perturbed by fields that never reach playback.
    pub fn bit_eq(&self, other: &Self) -> bool {
        self.random_seed == other.random_seed
            && self.animation == other.animation
            && self.location_x.to_bits() == other.location_x.to_bits()
            && self.location_y.to_bits() == other.location_y.to_bits()
            && self.facing.to_bits() == other.facing.to_bits()
            && self.joystick_x.to_bits() == other.joystick_x.to_bits()
            && self.joystick_y.to_bits() == other.joystick_y.to_bits()
            && self.cstick_x.to_bits() == other.cstick_x.to_bits()
            && self.cstick_y.to_bits() == other.cstick_y.to_bits()
            && self.trigger.to_bits() == other.trigger.to_bits()
            && self.buttons == other.buttons
            && self.joystick_x_raw == other.joystick_x_raw
            && self.percent.to_bits() == other.percent.to_bits()
            && self.joystick_y_raw == other.joystick_y_raw
            && self.cstick_x_raw == other.cstick_x_raw
            && self.cstick_y_raw == other.cstick_y_raw
    }
}

impl Frame {
    /// Bitwise equality across simulation-input fields (including floats via `to_bits`). Display-only
    /// [`Frame::post`] snapshots are excluded so live-mirror input-integrity checks aren't perturbed
    /// if a second port's `POST_FRAME` arrives after `complete` was already set.
    pub fn bit_eq(&self, other: &Self) -> bool {
        let opt_eq = |a: Option<PlayerFrame>, b: Option<PlayerFrame>| match (a, b) {
            (Some(x), Some(y)) => x.bit_eq(&y),
            (None, None) => true,
            _ => false,
        };
        self.random_seed == other.random_seed
            && self.complete == other.complete
            && (0..4).all(|i| opt_eq(self.players[i], other.players[i]))
            && (0..4).all(|i| opt_eq(self.followers[i], other.followers[i]))
    }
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
    /// Netplay display names from UBJSON metadata (`metadata.players["0".."3"].names.netplay`),
    /// used as a fallback for pre-3.9 Slippi Online replays whose `GAME_START` omits display names.
    pub metadata_names: [Option<String>; 4],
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
    /// Whether the `.slp` file's UBJSON `raw` length is still 0 (a live recording in progress).
    pub raw_live: bool,
    /// Whether `PAYLOAD_SIZES` declares Slippi 3.7+ 8-byte `FRAME_BOOKEND` finalization payloads.
    pub has_bookend_finalization: bool,
    /// The highest finalized frame reported by `FRAME_BOOKEND` (Slippi >= 3.7.0), if any.
    pub latest_finalized_frame: Option<i32>,
    /// The first byte of the last `GAME_END` event, if one was present.
    pub game_end_method: Option<u8>,
    /// The port (`0..4`) that initiated LRAS in the last `GAME_END` event, if recorded.
    pub lras_initiator: Option<u8>,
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

/// Decodes a NUL-terminated Slippi display name byte slice (`GAME_START.display_names`, up to 31
/// bytes), supporting UTF-8/ASCII as well as Shift-JIS full-width ASCII/punctuation and Japanese
/// Kana.
pub fn decode_display_name(raw: &[u8]) -> String {
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    let slice = &raw[..end];
    if slice.is_empty() {
        return String::new();
    }
    if let Ok(s) = std::str::from_utf8(slice) {
        return s.trim().to_owned();
    }
    let mut out = String::new();
    let mut i = 0;
    while i < slice.len() {
        let b = slice[i];
        if b < 0x80 {
            if b >= 0x20 {
                out.push(b as char);
            }
            i += 1;
        } else if (0xA1..=0xDF).contains(&b) {
            if let Some(c) = char::from_u32(0xFF61 + u32::from(b - 0xA1)) {
                out.push(c);
            }
            i += 1;
        } else if i + 1 < slice.len() {
            let next = slice[i + 1];
            let mapped = match (b, next) {
                (0x81, 0x40) => Some(' '),
                (0x81, 0x43) => Some(','),
                (0x81, 0x44) => Some('.'),
                (0x81, 0x46) => Some(':'),
                (0x81, 0x47) => Some(';'),
                (0x81, 0x48) => Some('?'),
                (0x81, 0x49) => Some('!'),
                (0x81, 0x4F) => Some('^'),
                (0x81, 0x51) => Some('_'),
                (0x81, 0x5B) => Some('ー'),
                (0x81, 0x5E) => Some('/'),
                (0x81, 0x5F) => Some('\\'),
                (0x81, 0x60) => Some('~'),
                (0x81, 0x62) => Some('|'),
                (0x81, 0x65) => Some('`'),
                (0x81, 0x66) => Some('\''),
                (0x81, 0x67 | 0x68) => Some('"'),
                (0x81, 0x69) => Some('('),
                (0x81, 0x6A) => Some(')'),
                (0x81, 0x6D) => Some('['),
                (0x81, 0x6E) => Some(']'),
                (0x81, 0x6F) => Some('{'),
                (0x81, 0x70) => Some('}'),
                (0x81, 0x7B) => Some('+'),
                (0x81, 0x7C) => Some('-'),
                (0x81, 0x81) => Some('='),
                (0x81, 0x83) => Some('<'),
                (0x81, 0x84) => Some('>'),
                (0x81, 0x90) => Some('$'),
                (0x81, 0x93) => Some('%'),
                (0x81, 0x94) => Some('#'),
                (0x81, 0x95) => Some('&'),
                (0x81, 0x96) => Some('*'),
                (0x81, 0x97) => Some('@'),
                (0x82, 0x4F..=0x58) => Some((b'0' + (next - 0x4F)) as char),
                (0x82, 0x60..=0x79) => Some((b'A' + (next - 0x60)) as char),
                (0x82, 0x81..=0x9A) => Some((b'a' + (next - 0x81)) as char),
                (0x82, 0x9F..=0xF1) => char::from_u32(0x3041 + u32::from(next - 0x9F)),
                (0x83, 0x40..=0x7E) => char::from_u32(0x30A1 + u32::from(next - 0x40)),
                (0x83, 0x80..=0x96) => char::from_u32(0x30A1 + u32::from(next - 0x41)),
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

/// The raw event stream inside a `.slp` file.
pub fn raw_events(file: &[u8]) -> Result<&[u8], ReplayError> {
    if file.first() == Some(&event::PAYLOAD_SIZES) {
        return Ok(file);
    }
    let header = crate::metadata::parse_raw_header(file).ok_or(ReplayError::NotSlippi)?;
    let end = header.raw_end.map_or(file.len(), |e| e.min(file.len()));
    Ok(&file[header.raw_offset..end])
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
            if split.len().saturating_add(block) > MAX_SPLIT_MESSAGE_BYTES {
                return Err(ReplayError::TooLarge);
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

/// Why [`LiveParser::extend_file`] could not incrementally advance the stream.
#[derive(Debug)]
pub enum LiveError {
    /// The file shrank, changed format, or needs a full re-parse.
    Reset,
    Io(std::io::Error),
    Replay(ReplayError),
}

impl From<std::io::Error> for LiveError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<ReplayError> for LiveError {
    fn from(e: ReplayError) -> Self {
        Self::Replay(e)
    }
}

/// OS-level file identity used to detect unlink+recreate or atomic-rename replacements at the
/// same path in O(1) before incrementally extending a live `.slp` stream or skipping a `comm.json`
/// reload.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileId {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(windows)]
    volume_serial: u32,
    #[cfg(windows)]
    file_index: u64,
}

impl FileId {
    /// Encodes this OS file identity as a compact, platform-tagged ASCII token suitable for
    /// persisting in cache verification sidecars.
    pub fn encode_token(&self) -> String {
        #[cfg(unix)]
        {
            format!("u:{:x}:{:x}", self.dev, self.ino)
        }
        #[cfg(windows)]
        {
            format!("w:{:x}:{:x}", self.volume_serial, self.file_index)
        }
        #[cfg(not(any(unix, windows)))]
        {
            "x".to_owned()
        }
    }
}

/// Returns the OS-level identity from path `Metadata` without opening the file, when the platform
/// exposes it (`dev` + `ino` on Unix; `None` on Windows, where a handle is required).
pub fn metadata_file_id(meta: &std::fs::Metadata) -> Option<FileId> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(FileId {
            dev: meta.dev(),
            ino: meta.ino(),
        })
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        None
    }
}

/// Returns the OS-level identity of an opened file handle, when available on this platform.
pub fn file_id(file: &std::fs::File) -> Option<FileId> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = file.metadata().ok()?;
        Some(FileId {
            dev: meta.dev(),
            ino: meta.ino(),
        })
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;

        #[repr(C)]
        struct FileTime {
            low: u32,
            high: u32,
        }
        #[repr(C)]
        struct ByHandleFileInformation {
            file_attributes: u32,
            creation_time: FileTime,
            last_access_time: FileTime,
            last_write_time: FileTime,
            volume_serial_number: u32,
            file_size_high: u32,
            file_size_low: u32,
            number_of_links: u32,
            file_index_high: u32,
            file_index_low: u32,
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetFileInformationByHandle(
                handle: *mut std::ffi::c_void,
                info: *mut ByHandleFileInformation,
            ) -> i32;
        }
        let mut info = std::mem::MaybeUninit::<ByHandleFileInformation>::zeroed();
        // SAFETY: `file.as_raw_handle()` is a live Win32 file handle and `info` points to a
        // properly aligned `ByHandleFileInformation` output struct.
        let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) };
        if ok == 0 {
            return None;
        }
        // SAFETY: `GetFileInformationByHandle` succeeded and initialized `info`.
        let info = unsafe { info.assume_init() };
        Some(FileId {
            volume_serial: info.volume_serial_number,
            file_index: (u64::from(info.file_index_high) << 32) | u64::from(info.file_index_low),
        })
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = file;
        None
    }
}

/// Number of leading `.slp` bytes fingerprinted for replacement detection: large enough to cover
/// the UBJSON header, `PAYLOAD_SIZES`, and the entire `GAME_START` event (including `random_seed`,
/// stage, characters, and match ID).
const HEADER_PREFIX_LEN: usize = 1024;

/// Incremental tail parser for a live, growing uncompressed `.slp` file.
///
/// Tracks the `PAYLOAD_SIZES` table, current byte offset into the raw event stream, OS file
/// identity plus a normalized header fingerprint (to detect same-path file replacement), and any
/// in-progress split-message buffer so live mirror playback parses only newly appended bytes in
/// O(delta) time instead of re-reading and re-parsing the whole file on every poll.
pub struct LiveParser {
    raw_offset: usize,
    raw_end: Option<usize>,
    /// `(offset, ubjson_marker, byte_width)` of the `raw` length field in the UBJSON header, or
    /// `None` for bare raw event streams without a UBJSON wrapper.
    raw_len_field: Option<(usize, u8, usize)>,
    trailing_header: crate::metadata::ObjectHeader,
    raw_at: usize,
    event_bytes: usize,
    sizes: [Option<usize>; 256],
    split: Vec<u8>,
    has_game_start: bool,
    first_post_seen: [bool; 4],
    file_id: Option<FileId>,
    header_prefix: Vec<u8>,
    tail_offset: u64,
    tail_check: Vec<u8>,
    metadata_parsed: bool,
    stopped: bool,
    buf: Vec<u8>,
}

/// Normalizes a `.slp` file prefix for replacement detection by zeroing any slice of the UBJSON
/// `raw` length field that overlaps the fingerprinted prefix, since that length legitimately
/// transitions from 0 to the final length when a live recording finishes.
fn normalized_prefix(bytes: &[u8], raw_len_field: Option<(usize, u8, usize)>) -> Vec<u8> {
    let mut prefix = bytes[..bytes.len().min(HEADER_PREFIX_LEN)].to_vec();
    if let Some((offset, _, width)) = raw_len_field {
        let lo = offset.min(prefix.len());
        let hi = offset.saturating_add(width).min(prefix.len());
        prefix[lo..hi].fill(0);
    }
    prefix
}

type PendingMeta = Option<Option<crate::metadata::ParsedMetadata>>;

struct PreparedExtend {
    file_len: u64,
    resolved_raw_end: Option<usize>,
    pending_meta: PendingMeta,
    staged: Vec<u8>,
    reused_buf: bool,
    valid_len: usize,
    hit_unknown: bool,
    mutates_replay: bool,
    will_close_live: bool,
    will_apply_meta: bool,
}

impl PreparedExtend {
    fn needs_replay_mut(&self) -> bool {
        self.mutates_replay || self.will_close_live || self.will_apply_meta
    }
}

impl LiveParser {
    /// Parses the initial bytes of an uncompressed `.slp` file and returns the replay along with
    /// an incremental parser positioned at the first incomplete trailing event.
    pub fn start(file: &[u8]) -> Result<(Replay, Self), ReplayError> {
        let (raw_offset, raw_end, raw_len_field, trailing_header, leading_meta) =
            if file.first() == Some(&event::PAYLOAD_SIZES) {
                (
                    0usize,
                    None,
                    None,
                    crate::metadata::ObjectHeader::Delimited,
                    None,
                )
            } else {
                let h = crate::metadata::parse_raw_header(file).ok_or(ReplayError::NotSlippi)?;
                (
                    h.raw_offset,
                    h.raw_end,
                    Some((h.len_offset, h.len_marker, h.len_width)),
                    h.trailing_header,
                    h.leading_meta,
                )
            };
        let end = raw_end.map_or(file.len(), |e| e.min(file.len()));
        let raw = &file[raw_offset..end];
        if raw.first() != Some(&event::PAYLOAD_SIZES) || raw.len() < 2 {
            return Err(ReplayError::NotSlippi);
        }
        let mut sizes = [None::<usize>; 256];
        let n = usize::from(raw[1]);
        sizes[usize::from(event::PAYLOAD_SIZES)] = Some(n);
        let table = raw.get(2..1 + n).ok_or(ReplayError::Truncated)?;
        for entry in table.as_chunks::<3>().0 {
            sizes[usize::from(entry[0])] =
                Some(usize::from(u16::from_be_bytes([entry[1], entry[2]])));
        }
        let mut parser = Self {
            raw_offset,
            raw_end,
            raw_len_field,
            trailing_header,
            raw_at: 0,
            event_bytes: 0,
            sizes,
            split: Vec::new(),
            has_game_start: false,
            first_post_seen: [false; 4],
            file_id: None,
            header_prefix: normalized_prefix(file, raw_len_field),
            tail_offset: 0,
            tail_check: Vec::new(),
            metadata_parsed: false,
            stopped: false,
            buf: Vec::new(),
        };
        let mut replay = Replay {
            header: vec![0; GAME_INFO_HEADER_WORDS],
            language: 1,
            raw_live: raw_len_field.is_some() && raw_end.is_none(),
            ..Replay::default()
        };
        if let Some(meta) = leading_meta {
            replay.unlocks = meta.unlocks;
            replay.played_on = meta.played_on;
            replay.metadata_names = meta.netplay_names;
            parser.metadata_parsed = true;
        }
        let (valid_len, hit_unknown, _) =
            parser
                .validate_raw(raw, &replay, None, false)
                .map_err(|e| match e {
                    LiveError::Replay(r) => r,
                    LiveError::Reset | LiveError::Io(_) => ReplayError::NotSlippi,
                })?;
        parser.consume_raw(&mut replay, &raw[..valid_len])?;
        parser.update_tail_checkpoint(&raw[..valid_len]);
        if hit_unknown {
            parser.stopped = true;
        }
        if !parser.has_game_start {
            return Err(ReplayError::Truncated);
        }
        // Defer booting a growing live replay while a split message (such as split `GECKO_LIST`)
        // is still in flight, while an ambiguous Zelda/Sheik port is waiting on its first-frame
        // `POST_FRAME` to distinguish Sheik from Zelda, or while a declared `GECKO_LIST` has not
        // yet arrived before any frames. Closed files (`raw_end.is_some()`) salvage their complete
        // prefix immediately.
        let unresolved_sheik = !replay.game_ended
            && !parser.stopped
            && replay
                .frames
                .range((GAME_FIRST_FRAME + 1)..)
                .next()
                .is_none()
            && (0..4).any(|port| {
                replay.player_exists(port)
                    && replay
                        .header
                        .get(24 + 9 * port)
                        .is_some_and(|w| matches!(w >> 24, 0x12 | 0x13))
                    && !parser.first_post_seen[port]
                    && !replay.sheik_start[port]
            });
        if raw_end.is_none()
            && !parser.stopped
            && (!parser.split.is_empty()
                || unresolved_sheik
                || (parser.sizes[usize::from(event::GECKO_LIST)].is_some()
                    && replay.gecko_codes.is_empty()
                    && replay.frames.is_empty()
                    && !replay.game_ended))
        {
            return Err(ReplayError::Truncated);
        }
        if let Some(raw_end) = raw_end
            && !parser.metadata_parsed
        {
            let tail_len = file.len().saturating_sub(raw_end);
            if tail_len as u64 > MAX_LIVE_METADATA_BYTES {
                parser.metadata_parsed = true;
            } else if raw_end <= file.len()
                && let Some(meta) = crate::metadata::parse_trailing_metadata(
                    &file[raw_end..],
                    parser.trailing_header,
                )
            {
                replay.unlocks = meta.unlocks;
                replay.played_on = meta.played_on;
                replay.metadata_names = meta.netplay_names;
                parser.metadata_parsed = true;
            }
        }
        Ok((replay, parser))
    }

    /// Records the OS file identity of the initial file handle used to create this parser so
    /// even the first [`LiveParser::extend_file_capped`] detects same-path unlink/rename
    /// replacements in O(1).
    pub fn bind_file(&mut self, file: &std::fs::File) {
        self.file_id = file_id(file);
    }

    /// Current byte offset in the `.slp` file where the next unparsed event starts.
    pub fn file_offset(&self) -> u64 {
        (self.raw_offset + self.raw_at) as u64
    }

    /// Whether the file's `raw` length is finalized (`raw_end.is_some()`) while trailing UBJSON
    /// metadata has not yet been parsed or skipped. Callers that want late-written EOF metadata
    /// (such as `unlocks` or `played_on` arriving in a second write right after the raw length is
    /// patched) can keep polling [`LiveParser::extend_file_capped_guarded`] through a bounded
    /// grace window.
    pub fn metadata_pending(&self) -> bool {
        self.raw_end.is_some() && !self.metadata_parsed
    }

    /// Whether trailing UBJSON metadata has already been parsed or skipped.
    pub fn metadata_done(&self) -> bool {
        self.metadata_parsed
    }

    /// Reads and parses only newly appended event bytes from `file` into `replay`, and parses
    /// trailing UBJSON metadata once the file finalizes. Validates appended events before mutating
    /// `replay` so a malformed append never leaves the active replay half-mutated.
    /// Returns `Ok(true)` if at least one complete event or finalized metadata was consumed.
    pub fn extend_file(
        &mut self,
        replay: &mut Replay,
        file: &mut std::fs::File,
    ) -> Result<bool, LiveError> {
        self.extend_file_capped(replay, file, u64::MAX)
    }

    /// Like [`LiveParser::extend_file`], but rejects files larger than `max_bytes` with
    /// `LiveError::Replay(ReplayError::TooLarge)` before reading appended bytes.
    pub fn extend_file_capped(
        &mut self,
        replay: &mut Replay,
        file: &mut std::fs::File,
        max_bytes: u64,
    ) -> Result<bool, LiveError> {
        self.extend_file_capped_guarded(replay, file, max_bytes, None, false)
    }

    /// Like [`LiveParser::extend_file_capped`], additionally rejecting incremental events that
    /// would mutate already-consumed frames (`<= consumed_through`) or overwrite boot-time fields
    /// (`GAME_START`, `GECKO_LIST`, or boot-altering EOF metadata when `boot_locked` is true).
    /// Violating appends return [`LiveError::Reset`] without mutating `replay`.
    pub fn extend_file_capped_guarded(
        &mut self,
        replay: &mut Replay,
        file: &mut std::fs::File,
        max_bytes: u64,
        consumed_through: Option<i32>,
        boot_locked: bool,
    ) -> Result<bool, LiveError> {
        let prepared =
            self.prepare_extend(replay, file, max_bytes, consumed_through, boot_locked)?;
        if !prepared.needs_replay_mut() {
            return self.apply_noop(prepared);
        }
        self.commit_extend(replay, prepared)
    }

    /// Like [`LiveParser::extend_file_capped_guarded`], operating on an `Arc<Replay>` so polls
    /// that read and dry-run without committing any change never trigger `Arc::make_mut` to
    /// deep-clone the replay's frame map when another reader (such as background keyframes) shares
    /// the `Arc`.
    pub fn extend_arc_capped_guarded(
        &mut self,
        replay: &mut std::sync::Arc<Replay>,
        file: &mut std::fs::File,
        max_bytes: u64,
        consumed_through: Option<i32>,
        boot_locked: bool,
    ) -> Result<bool, LiveError> {
        let prepared =
            self.prepare_extend(replay, file, max_bytes, consumed_through, boot_locked)?;
        if !prepared.needs_replay_mut() {
            return self.apply_noop(prepared);
        }
        self.commit_extend(std::sync::Arc::make_mut(replay), prepared)
    }

    fn prepare_extend(
        &mut self,
        replay_ref: &Replay,
        file: &mut std::fs::File,
        max_bytes: u64,
        consumed_through: Option<i32>,
        boot_locked: bool,
    ) -> Result<PreparedExtend, LiveError> {
        // Verify OS file identity first so atomic-rename / unlink+recreate replacements at the
        // same path always fall back to `LiveError::Reset` and full consumed-prefix verification.
        let current_id = file_id(file);
        match (self.file_id, current_id) {
            (Some(expected), Some(got)) if expected != got => return Err(LiveError::Reset),
            (None, Some(got)) => self.file_id = Some(got),
            _ => {}
        }
        let file_len = file.metadata()?.len();
        if file_len > max_bytes {
            return Err(LiveError::Replay(ReplayError::TooLarge));
        }
        let offset = self.file_offset();
        if file_len < offset || file_len < self.header_prefix.len() as u64 {
            return Err(LiveError::Reset);
        }
        // Always verify the normalized header prefix (covering UBJSON, `PAYLOAD_SIZES`, and
        // `GAME_START`) so replacing or overwriting the file at the same pathname resets cleanly
        // instead of splicing two streams.
        let mut prefix = [0u8; HEADER_PREFIX_LEN];
        let prefix_len = self.header_prefix.len();
        file.seek(SeekFrom::Start(0))?;
        file.read_exact(&mut prefix[..prefix_len])?;
        let mut resolved_raw_end = self.raw_end;
        if let Some((len_offset, len_marker, len_width)) = self.raw_len_field {
            if resolved_raw_end.is_none() {
                let len_end = len_offset.saturating_add(len_width);
                let mut len_bytes = [0u8; 8];
                if len_end <= prefix_len {
                    len_bytes[..len_width].copy_from_slice(&prefix[len_offset..len_end]);
                } else if (len_end as u64) <= file_len && len_width <= len_bytes.len() {
                    file.seek(SeekFrom::Start(len_offset as u64))?;
                    file.read_exact(&mut len_bytes[..len_width])?;
                }
                if let Some(len) =
                    crate::metadata::decode_ubjson_len(len_marker, &len_bytes[..len_width])
                    && len != 0
                {
                    resolved_raw_end = Some(self.raw_offset.saturating_add(len));
                }
            }
            let lo = len_offset.min(prefix_len);
            let hi = len_offset.saturating_add(len_width).min(prefix_len);
            prefix[lo..hi].fill(0);
        }
        if prefix[..prefix_len] != self.header_prefix[..] {
            return Err(LiveError::Reset);
        }
        // Also verify continuity of the last committed bytes right before `offset`, catching
        // same-path replacements whose first 64 header bytes match a previous recording.
        if !self.tail_check.is_empty() {
            let mut got = [0u8; 64];
            let n = self.tail_check.len();
            file.seek(SeekFrom::Start(self.tail_offset))?;
            file.read_exact(&mut got[..n])?;
            if got[..n] != self.tail_check[..] {
                return Err(LiveError::Reset);
            }
        }

        // Pre-validate trailing UBJSON metadata (if `raw_end` is finalized and metadata bytes are
        // present) BEFORE consuming any raw events or flipping `replay.raw_live`, so conflicting
        // boot-locked metadata returns `LiveError::Reset` without mutating `replay`.
        let mut pending_meta: PendingMeta = None;
        let tail_needed = !matches!(
            self.trailing_header,
            crate::metadata::ObjectHeader::Counted(0)
                | crate::metadata::ObjectHeader::TypedCounted(_, 0)
        );
        if let Some(raw_end) = resolved_raw_end
            && !self.metadata_parsed
            && (if tail_needed {
                file_len > raw_end as u64
            } else {
                file_len >= raw_end as u64
            })
        {
            let tail_u64 = file_len - raw_end as u64;
            if tail_u64 > MAX_LIVE_METADATA_BYTES {
                // Metadata (`unlocks`/`played_on`) is optional: mark skipped after raw events.
                pending_meta = Some(None);
            } else {
                let tail_len = usize::try_from(tail_u64).map_err(|_| LiveError::Reset)?;
                let mut meta_buf = vec![0u8; tail_len];
                if tail_len > 0 {
                    file.seek(SeekFrom::Start(raw_end as u64))?;
                    let mut filled = 0;
                    while filled < tail_len {
                        let n = file.read(&mut meta_buf[filled..])?;
                        if n == 0 {
                            break;
                        }
                        filled += n;
                    }
                    meta_buf.truncate(filled);
                }
                if let Some(meta) =
                    crate::metadata::parse_trailing_metadata(&meta_buf, self.trailing_header)
                {
                    if boot_locked {
                        if meta.unlocks.is_some() && meta.unlocks != replay_ref.unlocks {
                            return Err(LiveError::Reset);
                        }
                        if meta.played_on.as_deref() == Some("ssbm-rs")
                            && replay_ref.played_on.as_deref() != Some("ssbm-rs")
                            && !replay_ref.gecko_codes.is_empty()
                        {
                            return Err(LiveError::Reset);
                        }
                    }
                    pending_meta = Some(Some(meta));
                }
            }
        }

        // Read the entire bounded append into memory ONCE and dry-run it before committing, so
        // there is never a fallible second disk read that could fail mid-commit. Small appends
        // (<= LIVE_CHUNK_BYTES) reuse `self.buf`; rare larger appends use a temporary snapshot
        // buffer so `self.buf` stays bounded at `LIVE_CHUNK_BYTES`.
        let limit = resolved_raw_end.map_or(file_len, |e| (e as u64).min(file_len));
        let start_offset = self.file_offset();
        let mut reused_buf = false;
        let mut staged: Vec<u8> = Vec::new();
        let mut valid_len = 0usize;
        let mut filled_len = 0usize;
        let mut hit_unknown = false;
        let mut mutates_replay = false;
        if !self.stopped && limit > start_offset {
            let to_read = usize::try_from(limit - start_offset)
                .ok()
                .filter(|&n| n <= MAX_LIVE_STAGE_BYTES)
                .ok_or(LiveError::Replay(ReplayError::TooLarge))?;
            if to_read <= LIVE_CHUNK_BYTES {
                reused_buf = true;
                staged = std::mem::take(&mut self.buf);
                staged.resize(to_read, 0);
            } else {
                staged.resize(to_read, 0);
            }
            let read_and_validate: Result<(usize, usize, bool, bool), LiveError> = (|| {
                file.seek(SeekFrom::Start(start_offset))?;
                let mut filled = 0;
                while filled < to_read {
                    let n = file.read(&mut staged[filled..])?;
                    if n == 0 {
                        break;
                    }
                    filled += n;
                }
                if filled == 0 {
                    if file.metadata()?.len() < start_offset {
                        return Err(LiveError::Reset);
                    }
                    return Ok((0, 0, false, false));
                }
                let (vlen, unknown, mutates) = self.validate_raw(
                    &staged[..filled],
                    replay_ref,
                    consumed_through,
                    boot_locked,
                )?;
                Ok((vlen, filled, unknown, mutates))
            })();
            match read_and_validate {
                Ok((vlen, flen, unknown, mutates)) => {
                    valid_len = vlen;
                    filled_len = flen;
                    hit_unknown = unknown;
                    mutates_replay = mutates;
                }
                Err(err) => {
                    if reused_buf {
                        self.buf = staged;
                    }
                    return Err(err);
                }
            }
        }

        // If the finalized raw section is completely present on disk through `raw_end` yet the
        // declared boundary lands mid-event (`valid_len < filled_len`), no future append can
        // complete that trailing event: stop after the valid prefix and close the live stream.
        let hit_truncated_end = resolved_raw_end.is_some_and(|raw_end| {
            start_offset + filled_len as u64 >= raw_end as u64 && valid_len < filled_len
        });
        let hit_stop = hit_unknown || hit_truncated_end;
        let will_stop = self.stopped || hit_stop;
        let will_close_live = resolved_raw_end.is_some_and(|raw_end| {
            replay_ref.raw_live
                && file_len >= raw_end as u64
                && (will_stop || start_offset + valid_len as u64 >= raw_end as u64)
        });
        let will_apply_meta = resolved_raw_end.is_some()
            && pending_meta
                .as_ref()
                .and_then(Option::as_ref)
                .is_some_and(|m| !m.is_empty());

        Ok(PreparedExtend {
            file_len,
            resolved_raw_end,
            pending_meta,
            staged,
            reused_buf,
            valid_len,
            hit_unknown: hit_stop,
            mutates_replay,
            will_close_live,
            will_apply_meta,
        })
    }

    fn apply_noop(&mut self, prepared: PreparedExtend) -> Result<bool, LiveError> {
        let PreparedExtend {
            resolved_raw_end,
            pending_meta,
            staged,
            reused_buf,
            valid_len,
            hit_unknown,
            ..
        } = prepared;
        let before = self.raw_at;
        if valid_len > 0 {
            let res = self.consume_parser_only(&staged[..valid_len]);
            if res.is_ok() {
                self.update_tail_checkpoint(&staged[..valid_len]);
            }
            if reused_buf {
                self.buf = staged;
            }
            res?;
        } else if reused_buf {
            self.buf = staged;
        }
        self.raw_end = resolved_raw_end;
        if hit_unknown {
            self.stopped = true;
        }
        if resolved_raw_end.is_some() && pending_meta.is_some() {
            self.metadata_parsed = true;
        }
        Ok(self.raw_at > before)
    }

    fn commit_extend(
        &mut self,
        replay: &mut Replay,
        prepared: PreparedExtend,
    ) -> Result<bool, LiveError> {
        let mut progressed = false;
        let PreparedExtend {
            file_len,
            resolved_raw_end,
            pending_meta,
            staged,
            reused_buf,
            valid_len,
            hit_unknown,
            ..
        } = prepared;
        if valid_len > 0 {
            let before = self.raw_at;
            let res = self.consume_raw(replay, &staged[..valid_len]);
            if res.is_ok() {
                self.update_tail_checkpoint(&staged[..valid_len]);
            }
            if reused_buf {
                self.buf = staged;
            }
            res?;
            progressed |= self.raw_at > before;
        } else if reused_buf {
            self.buf = staged;
        }
        if hit_unknown {
            self.stopped = true;
        }
        self.raw_end = resolved_raw_end;

        // Once the file's raw length is finalized and either parsing consumed through `raw_end` or
        // hit a terminal unknown command (`self.stopped`), mark the stream closed and apply the
        // pre-validated trailing UBJSON metadata suffix.
        if let Some(raw_end) = self.raw_end {
            if replay.raw_live
                && file_len >= raw_end as u64
                && (self.stopped || self.file_offset() >= raw_end as u64)
            {
                replay.raw_live = false;
                progressed = true;
            }
            if let Some(meta) = pending_meta {
                if let Some(meta) = meta {
                    if meta.unlocks.is_some() {
                        replay.unlocks = meta.unlocks;
                    }
                    if meta.played_on.is_some() {
                        replay.played_on = meta.played_on;
                    }
                    for (slot, name) in replay.metadata_names.iter_mut().zip(meta.netplay_names) {
                        if name.is_some() {
                            *slot = name;
                        }
                    }
                    progressed = true;
                }
                self.metadata_parsed = true;
            }
        }

        Ok(progressed)
    }

    fn update_tail_checkpoint(&mut self, consumed: &[u8]) {
        if consumed.is_empty() {
            return;
        }
        let end = self.file_offset();
        let take = consumed.len().min(64);
        if take == 64 || self.tail_check.is_empty() {
            self.tail_check.clear();
            self.tail_check
                .extend_from_slice(&consumed[consumed.len() - take..]);
            self.tail_offset = end - take as u64;
        } else {
            self.tail_check.extend_from_slice(consumed);
            if self.tail_check.len() > 64 {
                let drop_n = self.tail_check.len() - 64;
                self.tail_check.drain(..drop_n);
            }
            self.tail_offset = end - self.tail_check.len() as u64;
        }
    }

    /// Dry-runs complete events in `chunk` before mutating `replay` so malformed split messages,
    /// truncated `GAME_START` payloads, or distinct frame-key overflows (including split-message
    /// frame events) fail atomically without leaving partial mutations on `replay`. Returns the
    /// byte length of valid complete events, whether parsing stopped on an unknown command, and
    /// whether any complete event mutates `replay`.
    fn validate_raw(
        &self,
        chunk: &[u8],
        replay: &Replay,
        consumed_through: Option<i32>,
        boot_locked: bool,
    ) -> Result<(usize, bool, bool), LiveError> {
        let mut at = 0;
        let mut hit_unknown = false;
        let mut mutates_replay = false;
        let mut split_buf = self.split.clone();
        let mut new_keys: std::collections::HashSet<i32> = std::collections::HashSet::new();
        let mut extra_event_bytes = 0usize;
        let mut check_event = |cmd: u8, payload: &[u8]| -> Result<(), LiveError> {
            extra_event_bytes =
                extra_event_bytes.saturating_add(1usize.saturating_add(payload.len()));
            match cmd {
                event::PAYLOAD_SIZES => {
                    if !replay.has_bookend_finalization
                        && let Some(table) = payload.get(1..)
                        && table.as_chunks::<3>().0.iter().any(|entry| {
                            entry[0] == event::FRAME_BOOKEND
                                && u16::from_be_bytes([entry[1], entry[2]]) >= 8
                        })
                    {
                        mutates_replay = true;
                    }
                }
                event::GAME_START | event::GECKO_LIST if boot_locked => {
                    return Err(LiveError::Reset);
                }
                event::GAME_START if payload.len() < MIN_GAME_START_BYTES => {
                    return Err(LiveError::Replay(ReplayError::Truncated));
                }
                event::GAME_START | event::GECKO_LIST | event::GAME_END => {
                    mutates_replay = true;
                }
                event::FRAME_BOOKEND => {
                    if payload.len() >= 8 {
                        mutates_replay = true;
                    }
                }
                event::FRAME_START | event::PRE_FRAME | event::POST_FRAME => {
                    if let Some(frame) = frame_event_index(cmd, payload) {
                        if frame == i32::MIN {
                            return Err(LiveError::Replay(ReplayError::NotSlippi));
                        }
                        if consumed_through.is_some_and(|max| frame <= max) {
                            return Err(LiveError::Reset);
                        }
                        if boot_locked
                            && cmd == event::POST_FRAME
                            && frame == GAME_FIRST_FRAME
                            && payload[6] == GAME_SHEIK_INTERNAL
                            && !replay.sheik_start[usize::from(payload[4] & 3)]
                        {
                            return Err(LiveError::Reset);
                        }
                        let limit = frame_limit(self.event_bytes.saturating_add(extra_event_bytes));
                        if !replay.frames.contains_key(&frame)
                            && new_keys.insert(frame)
                            && replay.frames.len() + new_keys.len() > limit
                        {
                            return Err(LiveError::Replay(ReplayError::TooLarge));
                        }
                        mutates_replay = true;
                    }
                }
                _ => {}
            }
            Ok(())
        };
        while at < chunk.len() {
            let command = chunk[at];
            let Some(size) = self.sizes[usize::from(command)] else {
                hit_unknown = true;
                break;
            };
            let Some(payload) = chunk.get(at + 1..at + 1 + size) else {
                break;
            };
            at += 1 + size;
            if command == event::SPLIT_MESSAGE {
                if payload.len() < SPLIT_MESSAGE_DATA_LEN + 4 {
                    return Err(LiveError::Replay(ReplayError::Truncated));
                }
                let block = usize::from(u16::from_be_bytes([
                    payload[SPLIT_MESSAGE_DATA_LEN],
                    payload[SPLIT_MESSAGE_DATA_LEN + 1],
                ]));
                if block > SPLIT_MESSAGE_DATA_LEN {
                    return Err(LiveError::Replay(ReplayError::Truncated));
                }
                if split_buf.len().saturating_add(block) > MAX_SPLIT_MESSAGE_BYTES {
                    return Err(LiveError::Replay(ReplayError::TooLarge));
                }
                split_buf.extend_from_slice(&payload[..block]);
                if payload[SPLIT_MESSAGE_DATA_LEN + 3] != 0 {
                    let inner_cmd = payload[SPLIT_MESSAGE_DATA_LEN + 2];
                    check_event(inner_cmd, &split_buf)?;
                    split_buf.clear();
                }
                continue;
            }
            check_event(command, payload)?;
        }
        Ok((at, hit_unknown, mutates_replay))
    }

    /// Advances parser state over `chunk` when `validate_raw` proved no event mutates `Replay`
    /// (e.g. `ITEM` events or incomplete `SPLIT_MESSAGE` chunks), avoiding `Arc::make_mut`.
    fn consume_parser_only(&mut self, chunk: &[u8]) -> Result<(), ReplayError> {
        let mut at = 0;
        while at < chunk.len() {
            let command = chunk[at];
            let Some(size) = self.sizes[usize::from(command)] else {
                break;
            };
            let Some(payload) = chunk.get(at + 1..at + 1 + size) else {
                break;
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
                if self.split.len().saturating_add(block) > MAX_SPLIT_MESSAGE_BYTES {
                    return Err(ReplayError::TooLarge);
                }
                self.split.extend_from_slice(&payload[..block]);
                if payload[SPLIT_MESSAGE_DATA_LEN + 3] != 0 {
                    self.event_bytes = self
                        .event_bytes
                        .saturating_add(1usize.saturating_add(self.split.len()));
                    self.split.clear();
                }
                continue;
            }
            self.event_bytes = self
                .event_bytes
                .saturating_add(1usize.saturating_add(payload.len()));
        }
        self.raw_at += at;
        Ok(())
    }

    fn record_first_post(&mut self, command: u8, payload: &[u8]) {
        if command == event::POST_FRAME
            && payload.len() >= MIN_POST_FRAME_BYTES
            && i32::from_be_bytes(payload[..4].try_into().unwrap()) == GAME_FIRST_FRAME
            && payload[5] == 0
        {
            self.first_post_seen[usize::from(payload[4] & 3)] = true;
        }
    }

    fn consume_raw(&mut self, replay: &mut Replay, chunk: &[u8]) -> Result<(), ReplayError> {
        let mut at = 0;
        while at < chunk.len() {
            let command = chunk[at];
            let Some(size) = self.sizes[usize::from(command)] else {
                break;
            };
            let Some(payload) = chunk.get(at + 1..at + 1 + size) else {
                break;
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
                if self.split.len().saturating_add(block) > MAX_SPLIT_MESSAGE_BYTES {
                    return Err(ReplayError::TooLarge);
                }
                self.split.extend_from_slice(&payload[..block]);
                if payload[SPLIT_MESSAGE_DATA_LEN + 3] != 0 {
                    let inner_cmd = payload[SPLIT_MESSAGE_DATA_LEN + 2];
                    replay.apply_event(
                        inner_cmd,
                        &self.split,
                        &mut self.has_game_start,
                        &mut self.event_bytes,
                    )?;
                    if inner_cmd == event::POST_FRAME
                        && self.split.len() >= MIN_POST_FRAME_BYTES
                        && i32::from_be_bytes(self.split[..4].try_into().unwrap())
                            == GAME_FIRST_FRAME
                        && self.split[5] == 0
                    {
                        self.first_post_seen[usize::from(self.split[4] & 3)] = true;
                    }
                    self.split.clear();
                }
                continue;
            }
            self.record_first_post(command, payload);
            replay.apply_event(
                command,
                payload,
                &mut self.has_game_start,
                &mut self.event_bytes,
            )?;
        }
        self.raw_at += at;
        Ok(())
    }
}

impl Replay {
    /// Whether this replay played in hardware (console) floating point rather than Slippi
    /// Dolphin's JIT floating point. A Slippi replay records its Gecko code list (Slippi
    /// Dolphin's, or the Slippi ruleset's in melee-hd's recordings); a Vanilla recording records
    /// none and played in hardware FP, and ssbm-rs recordings (`playedOn: ssbm-rs`, such as the
    /// benchmark matches in `data/bench`) played in hardware FP despite recording Slippi's codes.
    pub fn uses_hardware_fp(&self) -> bool {
        self.gecko_codes.is_empty() || self.played_on.as_deref() == Some("ssbm-rs")
    }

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
        let (raw, raw_live, header) = if file.first() == Some(&event::PAYLOAD_SIZES) {
            (file, false, None)
        } else {
            let header = crate::metadata::parse_raw_header(file).ok_or(ReplayError::NotSlippi)?;
            let end = header.raw_end.map_or(file.len(), |e| e.min(file.len()));
            (
                &file[header.raw_offset..end],
                header.raw_end.is_none(),
                Some(header),
            )
        };
        let mut replay = Replay {
            header: vec![0; GAME_INFO_HEADER_WORDS],
            language: 1,
            raw_live,
            ..Replay::default()
        };
        let mut has_game_start = false;
        let mut event_bytes = 0usize;
        visit_events(raw, |command, payload| {
            replay.apply_event(command, payload, &mut has_game_start, &mut event_bytes)?;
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
        let meta = match header {
            Some(h) if h.leading_meta.is_some() => h.leading_meta.unwrap(),
            Some(h) => match h.raw_end {
                Some(raw_end) if raw_end <= file.len() => {
                    crate::metadata::parse_trailing_metadata(&file[raw_end..], h.trailing_header)
                        .unwrap_or_default()
                }
                _ => crate::metadata::ParsedMetadata::default(),
            },
            None => crate::metadata::ParsedMetadata::default(),
        };
        replay.unlocks = meta.unlocks;
        replay.played_on = meta.played_on;
        replay.metadata_names = meta.netplay_names;
        Ok(replay)
    }

    /// Display name for controller `port` (`0..4`), preferring `GAME_START`'s `display_names`
    /// (Slippi 3.9+) and falling back to UBJSON `metadata.players["0".."3"].names.netplay`
    /// (pre-3.9 Slippi Online). Returns `None` when neither carries a non-empty name.
    pub fn player_display_name(&self, port: usize) -> Option<String> {
        let raw = self.display_names.get(port)?;
        let decoded = decode_display_name(raw);
        if !decoded.is_empty() {
            return Some(decoded);
        }
        self.metadata_names
            .get(port)
            .and_then(|n| n.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    }

    fn frame_mut(&mut self, frame: i32, limit: usize) -> Result<&mut Frame, ReplayError> {
        if frame == i32::MIN {
            return Err(ReplayError::NotSlippi);
        }
        if self.frames.len() >= limit && !self.frames.contains_key(&frame) {
            return Err(ReplayError::TooLarge);
        }
        Ok(self.frames.entry(frame).or_default())
    }

    fn apply_event(
        &mut self,
        command: u8,
        payload: &[u8],
        has_game_start: &mut bool,
        event_bytes: &mut usize,
    ) -> Result<(), ReplayError> {
        *event_bytes = event_bytes.saturating_add(1usize.saturating_add(payload.len()));
        let limit = frame_limit(*event_bytes);
        let mut r = Reader {
            data: payload,
            at: 0,
        };
        match command {
            event::PAYLOAD_SIZES => {
                if let Some(table) = payload.get(1..) {
                    for entry in table.as_chunks::<3>().0 {
                        if entry[0] == event::FRAME_BOOKEND
                            && u16::from_be_bytes([entry[1], entry[2]]) >= 8
                        {
                            self.has_bookend_finalization = true;
                        }
                    }
                }
            }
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
                // A rollback retry re-emits `FRAME_START` for an existing frame index; reset the
                // slot so stale leader/follower inputs or `complete` from the discarded attempt
                // cannot bleed into the finalized frame.
                *self.frame_mut(frame, limit)? = Frame {
                    random_seed: Some(seed),
                    ..Frame::default()
                };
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
                let f = self.frame_mut(frame, limit)?;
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
                let raw_port = r.u8();
                let port = usize::from(raw_port & 3);
                let follower = r.u8() != 0;
                if frame == GAME_FIRST_FRAME && r.u8() == GAME_SHEIK_INTERNAL {
                    self.sheik_start[port] = true;
                }
                let slot = self.frame_mut(frame, limit)?;
                slot.complete = true;
                if !follower && raw_port < 4 && payload.len() >= 33 {
                    let f32_at = |i: usize| {
                        let v = f32::from_be_bytes([
                            payload[i],
                            payload[i + 1],
                            payload[i + 2],
                            payload[i + 3],
                        ]);
                        if v.is_finite() { v } else { 0.0 }
                    };
                    let percent = f32_at(21);
                    let (action_state_counter, has_action_state_counter) = if payload.len() >= 37 {
                        let v = f32::from_be_bytes([
                            payload[33],
                            payload[34],
                            payload[35],
                            payload[36],
                        ]);
                        if v.is_finite() {
                            (v, true)
                        } else {
                            (0.0, false)
                        }
                    } else {
                        (0.0, false)
                    };
                    slot.post[port] = Some(PostFrame {
                        internal_char_id: payload[6],
                        action_state_id: u16::from_be_bytes([payload[7], payload[8]]),
                        position_x: f32_at(9),
                        position_y: f32_at(13),
                        facing: f32_at(17),
                        percent: if percent >= 0.0 { percent } else { 0.0 },
                        shield_size: f32_at(25),
                        last_attack_landed: payload[29],
                        current_combo_count: payload[30],
                        last_hit_by: payload[31],
                        stocks: payload[32],
                        action_state_counter,
                        has_action_state_counter,
                        airborne: payload.get(46).copied().unwrap_or(0),
                        l_cancel: payload.get(50).copied().unwrap_or(0),
                    });
                }
            }
            event::FRAME_BOOKEND => {
                if payload.len() >= 8 {
                    let _frame = r.u32() as i32;
                    let finalized = r.u32() as i32;
                    self.latest_finalized_frame = Some(
                        self.latest_finalized_frame
                            .map_or(finalized, |prev| prev.max(finalized)),
                    );
                }
            }
            event::GAME_END => {
                self.game_ended = true;
                self.game_end_method = payload.first().copied();
                self.lras_initiator = payload.get(1).and_then(|&b| {
                    let raw = b as i8;
                    (0..4).contains(&raw).then_some(raw as u8)
                });
            }
            _ => {}
        }
        Ok(())
    }

    const fn game_start_nametags_offset(major: u8) -> usize {
        4 + GAME_INFO_HEADER_WORDS * 4 + 4 + if major >= 1 { UCF_TOGGLE_WORDS * 4 } else { 0 }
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
        debug_assert_eq!(r.at, Self::game_start_nametags_offset(self.version[0]));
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

    /// Extracts the four players' 8-halfword nametags from a raw `GAME_START` event payload,
    /// matching [`Replay::game_start`]'s version-dependent UCF toggle offset and zero-padding
    /// truncated tails.
    pub fn game_start_nametags(payload: &[u8]) -> [[u16; NAMETAG_HALVES]; 4] {
        let major = payload.first().copied().unwrap_or(0);
        let at = Self::game_start_nametags_offset(major).min(payload.len());
        let mut r = Reader { data: payload, at };
        let mut out = [[0u16; NAMETAG_HALVES]; 4];
        for tag in &mut out {
            for h in tag.iter_mut() {
                *h = r.u16();
            }
        }
        out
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

fn frame_limit(event_bytes: usize) -> usize {
    (event_bytes / MIN_BYTES_PER_FRAME).clamp(MIN_FREE_FRAMES, MAX_FRAMES)
}

/// Extracts the frame index for a frame-keyed event only when `payload` meets the minimum length
/// that [`Replay::apply_event`] actually ingests, so `LiveParser::validate_raw` and offline
/// parsing agree on short/truncated frame events.
fn frame_event_index(cmd: u8, payload: &[u8]) -> Option<i32> {
    let min_len = match cmd {
        event::FRAME_START => 8,
        event::PRE_FRAME => MIN_PRE_FRAME_BYTES,
        event::POST_FRAME => MIN_POST_FRAME_BYTES,
        _ => return None,
    };
    if payload.len() < min_len {
        return None;
    }
    Some(i32::from_be_bytes(payload[..4].try_into().unwrap()))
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
    p.physical_buttons = r.u16();
    p.physical_l_trigger = r.f32();
    p.physical_r_trigger = r.f32();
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

    #[test]
    fn live_parser_matches_full_parse_across_partial_writes_and_finalization() {
        let bench = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../data/bench/fox-fox-fd.slp");
        let full_bytes = std::fs::read(&bench).expect("bench replay");
        let expected = Replay::parse_playback(&full_bytes).expect("full parse");
        let raw_len = u32::from_be_bytes(full_bytes[11..15].try_into().unwrap()) as usize;
        let raw_end = 15 + raw_len;

        // Simulate a live recording: UBJSON raw length starts at 0 and bytes trickle in across
        // partial event boundaries, then the writer patches the raw length and appends metadata.
        let mut live_bytes = full_bytes[..raw_end].to_vec();
        live_bytes[11..15].copy_from_slice(&0u32.to_be_bytes());

        let tmp =
            std::env::temp_dir().join(format!("melee_slippi_live_test_{}.slp", std::process::id()));
        // Start at 4 KiB (past PAYLOAD_SIZES + GAME_START, mid-split GECKO_LIST): `LiveParser::start`
        // must defer until the split Gecko list completes so playback never boots without codes.
        let mut written = 4096.min(live_bytes.len());
        let mut step = 137usize;
        let (mut replay, mut parser) = loop {
            std::fs::write(&tmp, &live_bytes[..written]).unwrap();
            match LiveParser::start(&live_bytes[..written]) {
                Ok(started) => break started,
                Err(ReplayError::Truncated) if written < live_bytes.len() => {
                    written = (written + step).min(live_bytes.len());
                    step = (step * 3 + 17).min(16384);
                }
                Err(e) => panic!("live start: {e:?}"),
            }
        };
        assert_eq!(
            replay.gecko_codes, expected.gecko_codes,
            "live replay must have the complete Gecko list before starting playback"
        );

        // Append uneven chunks (137, 251, 997, 8192 bytes...) to cut right through events.
        step = 137;
        while written < live_bytes.len() {
            let next = (written + step).min(live_bytes.len());
            {
                use std::io::Write;
                let mut f = std::fs::OpenOptions::new().append(true).open(&tmp).unwrap();
                f.write_all(&live_bytes[written..next]).unwrap();
            }
            written = next;
            let mut f = std::fs::File::open(&tmp).unwrap();
            let _ = parser.extend_file(&mut replay, &mut f).unwrap();
            step = (step * 3 + 17).min(16384);
        }

        // Finalize file: patch raw length and append UBJSON metadata after raw_end.
        std::fs::write(&tmp, &full_bytes).unwrap();
        let mut f = std::fs::File::open(&tmp).unwrap();
        let _ = parser.extend_file(&mut replay, &mut f).unwrap();
        let _ = std::fs::remove_file(&tmp);

        assert_eq!(replay.frames.len(), expected.frames.len());
        assert_eq!(replay.latest_index, expected.latest_index);
        assert_eq!(replay.game_ended, expected.game_ended);
        assert_eq!(replay.game_end_method, expected.game_end_method);
        assert_eq!(replay.sheik_start, expected.sheik_start);
        assert_eq!(replay.gecko_codes, expected.gecko_codes);
        assert_eq!(replay.unlocks, expected.unlocks);
        assert_eq!(replay.played_on, expected.played_on);
        for (&idx, exp) in &expected.frames {
            let got = replay.frames.get(&idx).expect("frame present");
            assert_eq!(got.complete, exp.complete, "frame {idx}");
            assert_eq!(got.random_seed, exp.random_seed, "frame {idx}");
            for p in 0..4 {
                assert_eq!(got.players[p].is_some(), exp.players[p].is_some());
                assert_eq!(got.followers[p].is_some(), exp.followers[p].is_some());
            }
        }
    }

    #[test]
    fn live_parser_rejects_replaced_file_and_corrupt_append_atomically() {
        let gs_len = MIN_GAME_START_BYTES as u16;
        let sm_len = (SPLIT_MESSAGE_DATA_LEN + 4) as u16;
        let mut raw = vec![
            event::PAYLOAD_SIZES,
            10,
            event::GAME_START,
            (gs_len >> 8) as u8,
            (gs_len & 0xFF) as u8,
            event::GAME_END,
            0,
            2,
            event::SPLIT_MESSAGE,
            (sm_len >> 8) as u8,
            (sm_len & 0xFF) as u8,
        ];
        raw.push(event::GAME_START);
        let mut gs = vec![0u8; MIN_GAME_START_BYTES];
        gs[0] = 3;
        gs[1] = 14;
        raw.extend_from_slice(&gs);
        let mut slp = b"{U\x03raw[$U#l\0\0\0\0".to_vec();
        slp.extend_from_slice(&raw);

        let tmp = std::env::temp_dir().join(format!(
            "melee_slippi_live_atomic_{}.slp",
            std::process::id()
        ));
        std::fs::write(&tmp, &slp).unwrap();
        let (mut replay, mut parser) =
            LiveParser::start(&std::fs::read(&tmp).unwrap()).expect("live start");

        // Append a valid GAME_END followed by a corrupt SPLIT_MESSAGE (block size > 512):
        // must fail atomically without leaving `replay.game_ended == true`.
        let mut bad = slp.clone();
        bad.extend_from_slice(&[event::GAME_END, 2, 0]);
        bad.push(event::SPLIT_MESSAGE);
        let mut sm = vec![0u8; SPLIT_MESSAGE_DATA_LEN + 4];
        sm[SPLIT_MESSAGE_DATA_LEN..SPLIT_MESSAGE_DATA_LEN + 2]
            .copy_from_slice(&((SPLIT_MESSAGE_DATA_LEN as u16) + 1).to_be_bytes());
        bad.extend_from_slice(&sm);
        std::fs::write(&tmp, &bad).unwrap();
        let mut f = std::fs::File::open(&tmp).unwrap();
        assert!(matches!(
            parser.extend_file(&mut replay, &mut f),
            Err(LiveError::Replay(ReplayError::Truncated))
        ));
        assert!(
            !replay.game_ended,
            "rejected append must not leave GAME_END applied on active replay"
        );

        // Replacing the file with a larger recording sharing the same first 64 header bytes but
        // differing in later committed bytes must also return Reset (tail checkpoint check).
        let mut same_header = slp.clone();
        let tail_pos = same_header.len() - 4;
        same_header[tail_pos] ^= 0xFF;
        same_header.extend_from_slice(&[0u8; 64]);
        std::fs::write(&tmp, &same_header).unwrap();
        let mut f = std::fs::File::open(&tmp).unwrap();
        assert!(matches!(
            parser.extend_file(&mut replay, &mut f),
            Err(LiveError::Reset)
        ));
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn live_parser_defers_split_gecko_waits_for_full_metadata_and_tracks_bookend() {
        let gs_len = MIN_GAME_START_BYTES as u16;
        let sm_len = (SPLIT_MESSAGE_DATA_LEN + 4) as u16;
        let raw_header = vec![
            event::PAYLOAD_SIZES,
            19,
            event::GAME_START,
            (gs_len >> 8) as u8,
            (gs_len & 0xFF) as u8,
            event::GECKO_LIST,
            0,
            0,
            event::SPLIT_MESSAGE,
            (sm_len >> 8) as u8,
            (sm_len & 0xFF) as u8,
            event::POST_FRAME,
            0,
            MIN_POST_FRAME_BYTES as u8,
            event::FRAME_BOOKEND,
            0,
            8,
            event::GAME_END,
            0,
            2,
        ];
        let mut gs = vec![0u8; MIN_GAME_START_BYTES];
        gs[0] = 3;
        gs[1] = 14;

        // 1. Live file with GECKO_LIST declared in PAYLOAD_SIZES but not yet written defers start.
        let mut slp = b"{U\x03raw[$U#l\0\0\0\0".to_vec();
        slp.extend_from_slice(&raw_header);
        slp.push(event::GAME_START);
        slp.extend_from_slice(&gs);
        assert!(matches!(
            LiveParser::start(&slp),
            Err(ReplayError::Truncated)
        ));

        // 2. Partial split GECKO_LIST (last_message = 0) still defers start.
        let mut sm1 = vec![0u8; SPLIT_MESSAGE_DATA_LEN + 4];
        sm1[..4].copy_from_slice(&[0xC2, 0x01, 0x02, 0x03]);
        sm1[SPLIT_MESSAGE_DATA_LEN..SPLIT_MESSAGE_DATA_LEN + 2]
            .copy_from_slice(&4u16.to_be_bytes());
        sm1[SPLIT_MESSAGE_DATA_LEN + 2] = event::GECKO_LIST;
        sm1[SPLIT_MESSAGE_DATA_LEN + 3] = 0;
        slp.push(event::SPLIT_MESSAGE);
        slp.extend_from_slice(&sm1);
        assert!(matches!(
            LiveParser::start(&slp),
            Err(ReplayError::Truncated)
        ));

        // 3. Final split chunk completes GECKO_LIST and allows LiveParser::start.
        let mut sm2 = vec![0u8; SPLIT_MESSAGE_DATA_LEN + 4];
        sm2[..4].copy_from_slice(&[0x04, 0x05, 0x06, 0x07]);
        sm2[SPLIT_MESSAGE_DATA_LEN..SPLIT_MESSAGE_DATA_LEN + 2]
            .copy_from_slice(&4u16.to_be_bytes());
        sm2[SPLIT_MESSAGE_DATA_LEN + 2] = event::GECKO_LIST;
        sm2[SPLIT_MESSAGE_DATA_LEN + 3] = 1;
        slp.push(event::SPLIT_MESSAGE);
        slp.extend_from_slice(&sm2);
        let (mut replay, mut parser) = LiveParser::start(&slp).expect("complete gecko starts live");
        assert_eq!(
            replay.gecko_codes,
            vec![0xC2, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07]
        );
        assert!(replay.has_bookend_finalization);
        assert_eq!(replay.latest_finalized_frame, None);

        // 4. Append POST_FRAME(-123) and FRAME_BOOKEND(-123, -124) then FRAME_BOOKEND(-122, -123).
        let tmp = std::env::temp_dir().join(format!(
            "melee_slippi_live_bookend_meta_{}.slp",
            std::process::id()
        ));
        slp.push(event::POST_FRAME);
        slp.extend_from_slice(&GAME_FIRST_FRAME.to_be_bytes());
        slp.extend_from_slice(&[0, 0, 0]);
        slp.push(event::FRAME_BOOKEND);
        slp.extend_from_slice(&GAME_FIRST_FRAME.to_be_bytes());
        slp.extend_from_slice(&(GAME_FIRST_FRAME - 1).to_be_bytes());
        std::fs::write(&tmp, &slp).unwrap();
        let mut f = std::fs::File::open(&tmp).unwrap();
        assert!(parser.extend_file(&mut replay, &mut f).unwrap());
        assert_eq!(replay.latest_finalized_frame, Some(GAME_FIRST_FRAME - 1));

        slp.push(event::FRAME_BOOKEND);
        slp.extend_from_slice(&(GAME_FIRST_FRAME + 1).to_be_bytes());
        slp.extend_from_slice(&GAME_FIRST_FRAME.to_be_bytes());
        // Finalize raw length, then write a partial metadata object ending on an inner `}`.
        let raw_len = (slp.len() - 15) as u32;
        slp[11..15].copy_from_slice(&raw_len.to_be_bytes());
        slp.extend_from_slice(b"U\x08metadata{U\x07players{}");
        std::fs::write(&tmp, &slp).unwrap();
        let mut f = std::fs::File::open(&tmp).unwrap();
        assert!(parser.extend_file(&mut replay, &mut f).unwrap());
        assert_eq!(replay.latest_finalized_frame, Some(GAME_FIRST_FRAME));
        assert_eq!(replay.played_on, None);
        assert!(parser.metadata_pending());

        // Completing the metadata object later must still parse `playedOn`.
        slp.extend_from_slice(b"U\x08playedOnSU\x08melee-hd}}");
        std::fs::write(&tmp, &slp).unwrap();
        let mut f = std::fs::File::open(&tmp).unwrap();
        assert!(parser.extend_file(&mut replay, &mut f).unwrap());
        assert_eq!(replay.played_on.as_deref(), Some("melee-hd"));
        assert!(!replay.raw_live);
        assert!(!parser.metadata_pending());
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn guarded_multi_chunk_append_rejects_second_chunk_violation_atomically() {
        let gs_len = MIN_GAME_START_BYTES as u16;
        let mut slp = Vec::new();
        slp.extend_from_slice(b"{U\x03raw[$U#l");
        slp.extend_from_slice(&0u32.to_be_bytes());
        slp.extend_from_slice(&[
            event::PAYLOAD_SIZES,
            13,
            event::GAME_START,
            (gs_len >> 8) as u8,
            (gs_len & 0xFF) as u8,
            event::FRAME_START,
            0,
            8,
            event::PRE_FRAME,
            0,
            MIN_PRE_FRAME_BYTES as u8,
            event::POST_FRAME,
            0,
            MIN_POST_FRAME_BYTES as u8,
        ]);
        let mut gs = vec![0u8; MIN_GAME_START_BYTES];
        gs[0] = 3;
        gs[1] = 14;
        slp.push(event::GAME_START);
        slp.extend_from_slice(&gs);
        // Initial frame -123.
        let mut pre = vec![0u8; MIN_PRE_FRAME_BYTES];
        pre[..4].copy_from_slice(&GAME_FIRST_FRAME.to_be_bytes());
        slp.push(event::PRE_FRAME);
        slp.extend_from_slice(&pre);
        slp.push(event::POST_FRAME);
        slp.extend_from_slice(&GAME_FIRST_FRAME.to_be_bytes());
        slp.extend_from_slice(&[0, 0, 0]);

        let (mut replay, mut parser) = LiveParser::start(&slp).unwrap();
        let offset_before = parser.file_offset();
        let latest_before = replay.latest_index;
        let keys_before: Vec<i32> = replay.frames.keys().copied().collect();

        // Append > LIVE_CHUNK_BYTES (1 MiB) of valid frames (> GAME_FIRST_FRAME), followed by a
        // violating event in chunk 2 that rewrites already-consumed frame GAME_FIRST_FRAME.
        let mut frame_idx = GAME_FIRST_FRAME + 1;
        while slp.len() < LIVE_CHUNK_BYTES + 64 * 1024 {
            let mut p = vec![0u8; MIN_PRE_FRAME_BYTES];
            p[..4].copy_from_slice(&frame_idx.to_be_bytes());
            slp.push(event::PRE_FRAME);
            slp.extend_from_slice(&p);
            slp.push(event::POST_FRAME);
            slp.extend_from_slice(&frame_idx.to_be_bytes());
            slp.extend_from_slice(&[0, 0, 0]);
            frame_idx += 1;
        }
        // Violating consumed-frame rewrite in chunk 2.
        slp.push(event::FRAME_START);
        slp.extend_from_slice(&GAME_FIRST_FRAME.to_be_bytes());
        slp.extend_from_slice(&0u32.to_be_bytes());

        let tmp = std::env::temp_dir().join(format!(
            "melee-slippi-multichunk-{}.slp",
            std::process::id()
        ));
        std::fs::write(&tmp, &slp).unwrap();
        let mut f = std::fs::File::open(&tmp).unwrap();
        let err = parser
            .extend_file_capped_guarded(&mut replay, &mut f, u64::MAX, Some(GAME_FIRST_FRAME), true)
            .unwrap_err();
        assert!(
            matches!(err, LiveError::Reset),
            "expected Reset, got {err:?}"
        );
        assert_eq!(
            parser.file_offset(),
            offset_before,
            "parser offset must stay untouched on multi-chunk Reset"
        );
        assert_eq!(
            replay.latest_index, latest_before,
            "latest_index must stay untouched on multi-chunk Reset"
        );
        assert_eq!(
            replay.frames.keys().copied().collect::<Vec<_>>(),
            keys_before,
            "chunk 1 frames must not be committed when chunk 2 violates consumed_through"
        );
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn rollback_frame_start_clears_stale_follower_and_closed_split_prefix_loads() {
        let gs_len = MIN_GAME_START_BYTES as u16;
        let sm_len = (SPLIT_MESSAGE_DATA_LEN + 4) as u16;
        let mut raw = vec![
            event::PAYLOAD_SIZES,
            19,
            event::GAME_START,
            (gs_len >> 8) as u8,
            (gs_len & 0xFF) as u8,
            event::FRAME_START,
            0,
            8,
            event::PRE_FRAME,
            0,
            MIN_PRE_FRAME_BYTES as u8,
            event::POST_FRAME,
            0,
            MIN_POST_FRAME_BYTES as u8,
            event::FRAME_BOOKEND,
            0,
            8,
            event::SPLIT_MESSAGE,
            (sm_len >> 8) as u8,
            (sm_len & 0xFF) as u8,
        ];
        let mut gs = vec![0u8; MIN_GAME_START_BYTES];
        gs[0] = 3;
        gs[1] = 14;
        raw.push(event::GAME_START);
        raw.extend_from_slice(&gs);
        // Attempt 1 for frame 5: leader + follower (Nana) + POST_FRAME.
        raw.push(event::FRAME_START);
        raw.extend_from_slice(&5i32.to_be_bytes());
        raw.extend_from_slice(&1u32.to_be_bytes());
        let mut pre_leader = vec![0u8; MIN_PRE_FRAME_BYTES];
        pre_leader[..4].copy_from_slice(&5i32.to_be_bytes());
        pre_leader[4] = 0;
        pre_leader[5] = 0;
        raw.push(event::PRE_FRAME);
        raw.extend_from_slice(&pre_leader);
        let mut pre_follower = vec![0u8; MIN_PRE_FRAME_BYTES];
        pre_follower[..4].copy_from_slice(&5i32.to_be_bytes());
        pre_follower[4] = 0;
        pre_follower[5] = 1;
        raw.push(event::PRE_FRAME);
        raw.extend_from_slice(&pre_follower);
        raw.push(event::POST_FRAME);
        raw.extend_from_slice(&5i32.to_be_bytes());
        raw.extend_from_slice(&[0, 0, 0]);
        // Rollback retry for frame 5: only leader arrives (Nana absent on corrected timeline),
        // followed by a trailing unfinished split chunk inside a closed file with no metadata key.
        raw.push(event::FRAME_START);
        raw.extend_from_slice(&5i32.to_be_bytes());
        raw.extend_from_slice(&2u32.to_be_bytes());
        raw.push(event::PRE_FRAME);
        raw.extend_from_slice(&pre_leader);
        let mut unfinished = vec![0u8; SPLIT_MESSAGE_DATA_LEN + 4];
        unfinished[SPLIT_MESSAGE_DATA_LEN..SPLIT_MESSAGE_DATA_LEN + 2]
            .copy_from_slice(&4u16.to_be_bytes());
        unfinished[SPLIT_MESSAGE_DATA_LEN + 2] = event::GECKO_LIST;
        unfinished[SPLIT_MESSAGE_DATA_LEN + 3] = 0;
        raw.push(event::SPLIT_MESSAGE);
        raw.extend_from_slice(&unfinished);

        let mut slp = b"{U\x03raw[$U#l".to_vec();
        slp.extend_from_slice(&(raw.len() as u32).to_be_bytes());
        slp.extend_from_slice(&raw);
        slp.push(b'}'); // complete top-level object with no metadata key

        let (replay, parser) =
            LiveParser::start(&slp).expect("closed file salvages prefix past unfinished split");
        assert!(!replay.raw_live);
        assert!(parser.metadata_parsed);
        let f5 = replay.frames.get(&5).expect("frame 5 present");
        assert_eq!(f5.random_seed, Some(2));
        assert!(f5.players[0].is_some());
        assert!(
            f5.followers[0].is_none(),
            "rollback FRAME_START must clear stale follower input from discarded attempt"
        );
        assert!(
            !f5.complete,
            "rollback FRAME_START must clear stale complete flag until replacement POST_FRAME"
        );
    }

    #[test]
    fn live_parser_latches_unknown_command_and_bounds_metadata_and_chunk_reads() {
        let gs_len = MIN_GAME_START_BYTES as u16;
        let pre_len = MIN_PRE_FRAME_BYTES as u16;
        let mut raw = vec![
            event::PAYLOAD_SIZES,
            7,
            event::GAME_START,
            (gs_len >> 8) as u8,
            (gs_len & 0xFF) as u8,
            event::PRE_FRAME,
            (pre_len >> 8) as u8,
            (pre_len & 0xFF) as u8,
        ];
        let mut gs = vec![0u8; MIN_GAME_START_BYTES];
        gs[0] = 3;
        gs[1] = 14;
        raw.push(event::GAME_START);
        raw.extend_from_slice(&gs);

        let mut slp = b"{U\x03raw[$U#l".to_vec();
        slp.extend_from_slice(&0u32.to_be_bytes());
        slp.extend_from_slice(&raw);

        let tmp = std::env::temp_dir().join(format!(
            "melee-slippi-live-bounds-{}.slp",
            std::process::id()
        ));
        std::fs::write(&tmp, &slp).unwrap();

        let (mut replay, mut parser) = LiveParser::start(&slp).unwrap();
        assert!(!parser.stopped);

        // Append more than one LIVE_CHUNK_BYTES of valid PRE_FRAME events (distinct frames),
        // then an unknown command byte (0xEE) followed by trailing garbage.
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().append(true).open(&tmp).unwrap();
            let ev_len = 1 + MIN_PRE_FRAME_BYTES;
            let count = (LIVE_CHUNK_BYTES / ev_len) + 32;
            let mut batch = Vec::with_capacity(count * ev_len + 64);
            let mut pre = [0u8; MIN_PRE_FRAME_BYTES];
            for i in 0..count {
                pre[0..4].copy_from_slice(&(i as i32).to_be_bytes());
                batch.push(event::PRE_FRAME);
                batch.extend_from_slice(&pre);
            }
            batch.push(0xEE); // unknown command
            batch.extend_from_slice(&[0xAA; 63]);
            f.write_all(&batch).unwrap();
        }

        let mut f = std::fs::File::open(&tmp).unwrap();
        assert!(parser.extend_file(&mut replay, &mut f).unwrap());
        assert!(parser.stopped, "unknown command should latch stop state");
        assert!(
            parser.buf.len() <= LIVE_CHUNK_BYTES,
            "live buffer exceeded chunk cap: {}",
            parser.buf.len()
        );
        // Subsequent poll must not re-read the stopped tail or report progress.
        let before_pos = parser.file_offset();
        assert!(!parser.extend_file(&mut replay, &mut f).unwrap());
        assert_eq!(parser.file_offset(), before_pos);

        // Finalize with an oversized trailing metadata suffix (> MAX_LIVE_METADATA_BYTES) and
        // verify it skips optional metadata cleanly without erroring or re-reading on later polls.
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().write(true).open(&tmp).unwrap();
            f.seek(SeekFrom::Start(11)).unwrap();
            f.write_all(&(raw.len() as u32).to_be_bytes()).unwrap();
            f.set_len(15 + raw.len() as u64 + MAX_LIVE_METADATA_BYTES + 16)
                .unwrap();
        }
        let mut f = std::fs::File::open(&tmp).unwrap();
        assert!(parser.extend_file(&mut replay, &mut f).unwrap());
        assert!(!replay.raw_live);
        assert!(parser.metadata_parsed);
        assert!(!parser.extend_file(&mut replay, &mut f).unwrap());
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn oversized_split_message_is_rejected_in_full_and_live_parsers() {
        let gs_len = MIN_GAME_START_BYTES as u16;
        let split_len = (SPLIT_MESSAGE_DATA_LEN + 4) as u16;
        let mut raw = vec![
            event::PAYLOAD_SIZES,
            7,
            event::GAME_START,
            (gs_len >> 8) as u8,
            (gs_len & 0xFF) as u8,
            event::SPLIT_MESSAGE,
            (split_len >> 8) as u8,
            (split_len & 0xFF) as u8,
        ];
        raw.push(event::GAME_START);
        let mut gs = vec![0u8; MIN_GAME_START_BYTES];
        gs[0] = 3;
        gs[1] = 14;
        raw.extend_from_slice(&gs);

        let mut chunk = vec![0u8; SPLIT_MESSAGE_DATA_LEN + 4];
        chunk[SPLIT_MESSAGE_DATA_LEN..SPLIT_MESSAGE_DATA_LEN + 2]
            .copy_from_slice(&(SPLIT_MESSAGE_DATA_LEN as u16).to_be_bytes());
        chunk[SPLIT_MESSAGE_DATA_LEN + 2] = event::GECKO_LIST;
        chunk[SPLIT_MESSAGE_DATA_LEN + 3] = 0; // never terminated

        // Full parser rejects once split bytes exceed MAX_SPLIT_MESSAGE_BYTES.
        let mut full = raw.clone();
        let chunks_to_overflow = (MAX_SPLIT_MESSAGE_BYTES / SPLIT_MESSAGE_DATA_LEN) + 1;
        for _ in 0..chunks_to_overflow {
            full.push(event::SPLIT_MESSAGE);
            full.extend_from_slice(&chunk);
        }
        assert!(matches!(
            Replay::parse_playback(&full),
            Err(ReplayError::TooLarge)
        ));

        // Live parser starts cleanly on valid prefix, then rejects oversized appended split stream
        // without leaving partial state mutated.
        let mut slp = b"{U\x03raw[$U#l\0\0\0\0".to_vec();
        slp.extend_from_slice(&raw);
        let tmp =
            std::env::temp_dir().join(format!("melee-hd-split-cap-{}.slp", std::process::id()));
        std::fs::write(&tmp, &slp).unwrap();
        let (mut replay, mut parser) = LiveParser::start(&slp).unwrap();
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().append(true).open(&tmp).unwrap();
            for _ in 0..chunks_to_overflow {
                f.write_all(&[event::SPLIT_MESSAGE]).unwrap();
                f.write_all(&chunk).unwrap();
            }
        }
        let mut f = std::fs::File::open(&tmp).unwrap();
        assert!(matches!(
            parser.extend_file(&mut replay, &mut f),
            Err(LiveError::Replay(ReplayError::TooLarge))
        ));
        assert!(parser.split.len() <= MAX_SPLIT_MESSAGE_BYTES);
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn sparse_frame_start_bomb_is_rejected_with_too_large() {
        let mut raw = Vec::new();
        // PAYLOAD_SIZES: GAME_START (MIN_GAME_START_BYTES), FRAME_START (8 bytes).
        raw.push(event::PAYLOAD_SIZES);
        raw.push(1 + 2 * 3);
        raw.push(event::GAME_START);
        raw.extend_from_slice(&(MIN_GAME_START_BYTES as u16).to_be_bytes());
        raw.push(event::FRAME_START);
        raw.extend_from_slice(&8u16.to_be_bytes());
        raw.push(event::GAME_START);
        raw.resize(raw.len() + MIN_GAME_START_BYTES, 0);
        // Append 5,000 distinct 9-byte FRAME_START events (~45 KB total): exceeds
        // `(event_bytes / 32).max(4096)` without ever approaching MAX_FRAMES.
        for f in 0..5_000i32 {
            raw.push(event::FRAME_START);
            raw.extend_from_slice(&f.to_be_bytes());
            raw.extend_from_slice(&0u32.to_be_bytes());
        }
        let mut full = b"{U\x03raw[$U#l".to_vec();
        full.extend_from_slice(&(raw.len() as u32).to_be_bytes());
        full.extend_from_slice(&raw);
        full.push(b'}');
        assert!(matches!(
            Replay::parse_playback(&full),
            Err(ReplayError::TooLarge)
        ));
    }

    #[test]
    fn extend_file_capped_enforces_max_bytes_before_reading() {
        let mut raw = Vec::new();
        raw.push(event::PAYLOAD_SIZES);
        raw.push(1 + 2 * 3);
        raw.push(event::GAME_START);
        raw.extend_from_slice(&(MIN_GAME_START_BYTES as u16).to_be_bytes());
        raw.push(event::FRAME_START);
        raw.extend_from_slice(&8u16.to_be_bytes());
        raw.push(event::GAME_START);
        raw.resize(raw.len() + MIN_GAME_START_BYTES, 0);
        let mut slp = b"{U\x03raw[$U#l\0\0\0\0".to_vec();
        slp.extend_from_slice(&raw);
        let tmp = std::env::temp_dir().join(format!(
            "melee-hd-extend-file-cap-{}.slp",
            std::process::id()
        ));
        std::fs::write(&tmp, &slp).unwrap();
        let (mut replay, mut parser) = LiveParser::start(&slp).unwrap();
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().append(true).open(&tmp).unwrap();
            f.write_all(&[event::FRAME_START, 0, 0, 0, 1, 0, 0, 0, 2])
                .unwrap();
        }
        let mut f = std::fs::File::open(&tmp).unwrap();
        let cap = slp.len() as u64;
        assert!(matches!(
            parser.extend_file_capped(&mut replay, &mut f, cap),
            Err(LiveError::Replay(ReplayError::TooLarge))
        ));
        assert!(replay.frames.is_empty());
        assert!(
            parser
                .extend_file_capped(&mut replay, &mut f, cap + 64)
                .unwrap()
        );
        assert!(replay.frames.contains_key(&1));
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn frame_index_i32_min_is_rejected_in_full_and_live_parsers() {
        let mut raw = Vec::new();
        raw.push(event::PAYLOAD_SIZES);
        raw.push(1 + 2 * 3);
        raw.push(event::GAME_START);
        raw.extend_from_slice(&(MIN_GAME_START_BYTES as u16).to_be_bytes());
        raw.push(event::FRAME_START);
        raw.extend_from_slice(&8u16.to_be_bytes());
        raw.push(event::GAME_START);
        raw.resize(raw.len() + MIN_GAME_START_BYTES, 0);
        raw.push(event::FRAME_START);
        raw.extend_from_slice(&i32::MIN.to_be_bytes());
        raw.extend_from_slice(&0u32.to_be_bytes());
        let mut full = b"{U\x03raw[$U#l".to_vec();
        full.extend_from_slice(&(raw.len() as u32).to_be_bytes());
        full.extend_from_slice(&raw);
        full.push(b'}');
        assert!(matches!(
            Replay::parse_playback(&full),
            Err(ReplayError::NotSlippi)
        ));
        assert!(matches!(
            LiveParser::start(&full),
            Err(ReplayError::NotSlippi)
        ));
    }

    /// A live stream whose header later acquires a nonzero `raw_end` must not clear `raw_live`
    /// unless parsing actually consumed through `raw_end` (e.g. if a short read stops early).
    #[test]
    fn short_read_before_raw_end_does_not_falsely_close_live_replay() {
        let mut raw = Vec::new();
        raw.push(event::PAYLOAD_SIZES);
        raw.push(1 + 2 * 3);
        raw.push(event::GAME_START);
        raw.extend_from_slice(&(MIN_GAME_START_BYTES as u16).to_be_bytes());
        raw.push(event::FRAME_START);
        raw.extend_from_slice(&8u16.to_be_bytes());
        raw.push(event::GAME_START);
        raw.resize(raw.len() + MIN_GAME_START_BYTES, 0);

        let mut initial = b"{U\x03raw[$U#l".to_vec();
        initial.extend_from_slice(&0u32.to_be_bytes()); // live (raw_len == 0)
        initial.extend_from_slice(&raw);

        let (mut replay, mut parser) = LiveParser::start(&initial).unwrap();
        assert!(replay.raw_live);

        // Write a truncated file whose header claims a longer raw payload than the file contains
        // (simulating an incomplete/truncated event at EOF after raw_len is finalized).
        let declared_raw_len = (raw.len() + 9) as u32; // one 9-byte FRAME_START declared
        let mut truncated = b"{U\x03raw[$U#l".to_vec();
        truncated.extend_from_slice(&declared_raw_len.to_be_bytes());
        truncated.extend_from_slice(&raw);
        truncated.push(event::FRAME_START); // only 1 byte of the 9-byte event present
        // Pad enough trailing bytes only if needed — here `truncated.len() < raw_end`, or even if
        // trailing metadata bytes made `file_len >= raw_end`, parsing stopped before `raw_end`!
        let tmp = std::env::temp_dir().join(format!(
            "melee-slippi-short-close-{}.slp",
            std::process::id()
        ));
        std::fs::write(&tmp, &truncated).unwrap();
        let mut f = std::fs::File::open(&tmp).unwrap();
        let _ = parser.extend_file_capped(&mut replay, &mut f, 1024 * 1024);
        assert!(
            replay.raw_live,
            "live replay must stay raw_live when parser did not consume through raw_end"
        );
        let _ = std::fs::remove_file(&tmp);
    }

    /// Once a growing replay hits a terminal unknown command (`stopped = true`) and later
    /// finalizes its UBJSON `raw` length, `extend_file_capped` must close `raw_live` so mirror
    /// playback does not stall for 30 s waiting for bytes the parser can never consume.
    #[test]
    fn terminal_unknown_command_closes_live_replay_once_raw_end_is_present() {
        let mut raw = Vec::new();
        raw.push(event::PAYLOAD_SIZES);
        raw.push(1 + 2 * 3);
        raw.push(event::GAME_START);
        raw.extend_from_slice(&(MIN_GAME_START_BYTES as u16).to_be_bytes());
        raw.push(event::FRAME_START);
        raw.extend_from_slice(&8u16.to_be_bytes());
        raw.push(event::GAME_START);
        raw.resize(raw.len() + MIN_GAME_START_BYTES, 0);

        let mut initial = b"{U\x03raw[$U#l".to_vec();
        initial.extend_from_slice(&0u32.to_be_bytes()); // live
        initial.extend_from_slice(&raw);
        let (mut replay, mut parser) = LiveParser::start(&initial).unwrap();
        assert!(replay.raw_live);

        // Append an unknown command (0xFF) followed by trailing bytes and finalize raw length.
        let mut finalized_raw = raw.clone();
        finalized_raw.push(0xFF);
        finalized_raw.extend_from_slice(&[0u8; 16]);
        let mut finalized = b"{U\x03raw[$U#l".to_vec();
        finalized.extend_from_slice(&(finalized_raw.len() as u32).to_be_bytes());
        finalized.extend_from_slice(&finalized_raw);
        finalized.push(b'}');

        let tmp = std::env::temp_dir().join(format!(
            "melee-slippi-unknown-close-{}.slp",
            std::process::id()
        ));
        std::fs::write(&tmp, &finalized).unwrap();
        let mut f = std::fs::File::open(&tmp).unwrap();
        let progressed = parser
            .extend_file_capped(&mut replay, &mut f, 1024 * 1024)
            .unwrap();
        assert!(progressed);
        assert!(
            !replay.raw_live,
            "finalized replay stopped at unknown command must clear raw_live"
        );
        let _ = std::fs::remove_file(&tmp);
    }

    /// Replacing a live `.slp` file at the same path (unlink+create / rename) with another file
    /// that preserves both the leading header prefix and trailing 64-byte checkpoint while
    /// modifying an interior frame must return `LiveError::Reset` via OS file identity.
    #[test]
    fn same_path_file_replacement_resets_via_file_id_even_with_matching_prefix_and_tail() {
        let make_stream = |mid_buttons: u32, extra_frame: bool| {
            let mut raw = Vec::new();
            raw.push(event::PAYLOAD_SIZES);
            raw.push(1 + 2 * 3);
            raw.push(event::GAME_START);
            raw.extend_from_slice(&(MIN_GAME_START_BYTES as u16).to_be_bytes());
            raw.push(event::PRE_FRAME);
            raw.extend_from_slice(&63u16.to_be_bytes());
            raw.push(event::GAME_START);
            raw.resize(raw.len() + MIN_GAME_START_BYTES, 0);
            // Push enough frames so frame -100 lies past HEADER_PREFIX_LEN (1024) and before the
            // 64-byte tail checkpoint.
            for idx in -123..-90i32 {
                raw.push(event::PRE_FRAME);
                let start = raw.len();
                raw.resize(start + 63, 0);
                raw[start..start + 4].copy_from_slice(&idx.to_be_bytes());
                if idx == -100 {
                    raw[start + 44..start + 48].copy_from_slice(&mid_buttons.to_be_bytes());
                }
            }
            if extra_frame {
                raw.push(event::PRE_FRAME);
                let start = raw.len();
                raw.resize(start + 63, 0);
                raw[start..start + 4].copy_from_slice(&(-90i32).to_be_bytes());
            }
            let mut file = b"{U\x03raw[$U#l".to_vec();
            file.extend_from_slice(&0u32.to_be_bytes());
            file.extend_from_slice(&raw);
            file
        };

        let dir = std::env::temp_dir().join(format!("melee-slippi-file-id-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("live.slp");
        let replacement = dir.join("replacement.slp");

        let take1 = make_stream(0x1111, false);
        std::fs::write(&path, &take1).unwrap();
        let f1 = std::fs::File::open(&path).unwrap();
        let (mut replay, mut parser) = LiveParser::start(&take1).unwrap();
        parser.bind_file(&f1);
        drop(f1);

        // Replace via fresh file + rename so prefix and tail match while interior frame -100 differs.
        let take2 = make_stream(0x2222, true);
        std::fs::write(&replacement, &take2).unwrap();
        std::fs::rename(&replacement, &path).unwrap();
        let mut f2 = std::fs::File::open(&path).unwrap();
        assert!(
            matches!(
                parser.extend_file_capped(&mut replay, &mut f2, 1024 * 1024),
                Err(LiveError::Reset)
            ),
            "replacing live file with a new inode/file-id must trigger Reset"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn guarded_live_append_rejects_consumed_frame_rewrite_and_duplicate_game_start() {
        let mut raw = Vec::new();
        raw.push(event::PAYLOAD_SIZES);
        raw.push(1 + 3 * 4);
        raw.push(event::GAME_START);
        raw.extend_from_slice(&(MIN_GAME_START_BYTES as u16).to_be_bytes());
        raw.push(event::FRAME_START);
        raw.extend_from_slice(&8u16.to_be_bytes());
        raw.push(event::PRE_FRAME);
        raw.extend_from_slice(&63u16.to_be_bytes());
        raw.push(event::POST_FRAME);
        raw.extend_from_slice(&35u16.to_be_bytes());
        raw.push(event::GAME_START);
        raw.resize(raw.len() + MIN_GAME_START_BYTES, 0);
        // Frame -123 complete
        raw.push(event::FRAME_START);
        raw.extend_from_slice(&(-123i32).to_be_bytes());
        raw.extend_from_slice(&1u32.to_be_bytes());
        raw.push(event::POST_FRAME);
        let p0 = raw.len();
        raw.resize(p0 + 35, 0);
        raw[p0..p0 + 4].copy_from_slice(&(-123i32).to_be_bytes());
        let mut file_bytes = b"{U\x03raw[$U#l".to_vec();
        file_bytes.extend_from_slice(&0u32.to_be_bytes());
        file_bytes.extend_from_slice(&raw);

        let dir =
            std::env::temp_dir().join(format!("melee-slippi-guarded-live-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("live.slp");
        std::fs::write(&path, &file_bytes).unwrap();
        let f = std::fs::File::open(&path).unwrap();
        let (mut replay, mut parser) = LiveParser::start(&file_bytes).unwrap();
        parser.bind_file(&f);
        drop(f);

        // Append a FRAME_START targeting already-consumed frame -123: must reject with Reset
        // without mutating `replay.frames[-123]`.
        let mut with_rewrite = file_bytes.clone();
        with_rewrite.push(event::FRAME_START);
        with_rewrite.extend_from_slice(&(-123i32).to_be_bytes());
        with_rewrite.extend_from_slice(&999u32.to_be_bytes());
        {
            use std::io::Write;
            let mut w = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
            w.write_all(&with_rewrite).unwrap();
        }
        let mut f = std::fs::File::open(&path).unwrap();
        assert!(matches!(
            parser.extend_file_capped_guarded(&mut replay, &mut f, 1024 * 1024, Some(-123), true),
            Err(LiveError::Reset)
        ));
        assert_eq!(replay.frames[&-123].random_seed, Some(1));
        assert!(replay.frames[&-123].complete);

        // Unconsumed frame -122 rollback retry is allowed, while a duplicate GAME_START is rejected.
        let mut with_dup_gs = file_bytes.clone();
        with_dup_gs.push(event::GAME_START);
        with_dup_gs.resize(with_dup_gs.len() + MIN_GAME_START_BYTES, 0xAA);
        {
            use std::io::Write;
            let mut w = std::fs::OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(&path)
                .unwrap();
            w.write_all(&with_dup_gs).unwrap();
        }
        let mut f = std::fs::File::open(&path).unwrap();
        assert!(matches!(
            parser.extend_file_capped_guarded(&mut replay, &mut f, 1024 * 1024, Some(-123), true),
            Err(LiveError::Reset)
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn frame_bit_eq_treats_nan_sentinels_as_equal_and_parser_only_item_avoids_arc_clone() {
        let mut p1 = PlayerFrame {
            percent: f32::from_bits(0xFFFF_FFFF),
            joystick_x: 0.5,
            ..PlayerFrame::default()
        };
        let p2 = p1;
        let f1 = Frame {
            random_seed: Some(7),
            players: [Some(p1), None, None, None],
            followers: [None; 4],
            post: [None; 4],
            complete: true,
        };
        let f2 = Frame {
            players: [Some(p2), None, None, None],
            ..f1.clone()
        };
        assert_ne!(f1, f2, "PartialEq treats NaN percent sentinels as unequal");
        assert!(
            f1.bit_eq(&f2),
            "bit_eq must treat identical NaN bits as equal"
        );
        p1.percent = 0.0;
        let f3 = Frame {
            players: [Some(p1), None, None, None],
            ..f1.clone()
        };
        assert!(!f1.bit_eq(&f3));

        // Build a growing live replay with Zelda (0x12) on port 0: LiveParser::start must defer
        // until port 0's first-frame POST_FRAME arrives, and an ITEM-only append must not clone a
        // shared Arc<Replay>.
        let mut raw = Vec::new();
        raw.push(event::PAYLOAD_SIZES);
        raw.push(1 + 3 * 5);
        raw.push(event::GAME_START);
        raw.extend_from_slice(&(MIN_GAME_START_BYTES as u16).to_be_bytes());
        raw.push(event::PRE_FRAME);
        raw.extend_from_slice(&63u16.to_be_bytes());
        raw.push(event::POST_FRAME);
        raw.extend_from_slice(&35u16.to_be_bytes());
        raw.push(event::ITEM);
        raw.extend_from_slice(&42u16.to_be_bytes());
        raw.push(event::GAME_END);
        raw.extend_from_slice(&1u16.to_be_bytes());
        raw.push(event::GAME_START);
        let gs = raw.len();
        raw.resize(gs + MIN_GAME_START_BYTES, 0);
        // Header word 24 (offset 4 + 24*4 = 100 in GAME_START): port 0 CSS character = 0x12 (Zelda),
        // slot type = 0 (human).
        let p0_word = gs + 4 + 24 * 4;
        raw[p0_word..p0_word + 4].copy_from_slice(&(0x12u32 << 24).to_be_bytes());
        // Mark ports 1..4 as None (slot type 3).
        for port in 1..4 {
            let pw = gs + 4 + (24 + 9 * port) * 4;
            raw[pw..pw + 4].copy_from_slice(&(3u32 << 16).to_be_bytes());
        }
        let mut file_bytes = b"{U\x03raw[$U#l".to_vec();
        file_bytes.extend_from_slice(&0u32.to_be_bytes());
        file_bytes.extend_from_slice(&raw);
        assert!(
            matches!(LiveParser::start(&file_bytes), Err(ReplayError::Truncated)),
            "growing live replay with Zelda/Sheik port must defer boot until -123 POST_FRAME"
        );

        // Append -123 POST_FRAME for port 0 as Zelda (internal 0x12 != Sheik 0x07): now boots.
        file_bytes.push(event::POST_FRAME);
        let p0 = file_bytes.len();
        file_bytes.resize(p0 + 35, 0);
        file_bytes[p0..p0 + 4].copy_from_slice(&GAME_FIRST_FRAME.to_be_bytes());
        file_bytes[p0 + 4] = 0;
        file_bytes[p0 + 5] = 0;
        file_bytes[p0 + 6] = 0x12;

        let dir =
            std::env::temp_dir().join(format!("melee-slippi-item-noclone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("live.slp");
        std::fs::write(&path, &file_bytes).unwrap();
        let f = std::fs::File::open(&path).unwrap();
        let (replay, mut parser) = LiveParser::start(&file_bytes).unwrap();
        parser.bind_file(&f);
        drop(f);
        assert!(!replay.sheik_start[0]);
        let mut arc = std::sync::Arc::new(replay);
        let shared = std::sync::Arc::clone(&arc);

        // Append a complete ITEM event: parser must advance without cloning `arc`.
        file_bytes.push(event::ITEM);
        file_bytes.resize(file_bytes.len() + 42, 0);
        {
            use std::io::Write;
            let mut w = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
            w.write_all(&file_bytes).unwrap();
        }
        let off_before = parser.file_offset();
        let mut f = std::fs::File::open(&path).unwrap();
        let progressed = parser
            .extend_arc_capped_guarded(&mut arc, &mut f, 1024 * 1024, None, true)
            .unwrap();
        assert!(progressed);
        assert!(parser.file_offset() > off_before);
        assert!(
            std::sync::Arc::ptr_eq(&arc, &shared),
            "ITEM-only append must not call Arc::make_mut on shared Replay"
        );

        // Appending a late -123 Sheik POST_FRAME while boot_locked must trigger Reset instead of
        // flipping `sheik_start` post-boot.
        file_bytes.push(event::POST_FRAME);
        let p1 = file_bytes.len();
        file_bytes.resize(p1 + 35, 0);
        file_bytes[p1..p1 + 4].copy_from_slice(&GAME_FIRST_FRAME.to_be_bytes());
        file_bytes[p1 + 4] = 0;
        file_bytes[p1 + 5] = 0;
        file_bytes[p1 + 6] = GAME_SHEIK_INTERNAL;
        {
            use std::io::Write;
            let mut w = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
            w.write_all(&file_bytes).unwrap();
        }
        let mut f = std::fs::File::open(&path).unwrap();
        assert!(matches!(
            parser.extend_arc_capped_guarded(&mut arc, &mut f, 1024 * 1024, None, true),
            Err(LiveError::Reset)
        ));
        assert!(!arc.sheik_start[0]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn finalized_stream_with_truncated_final_event_closes_live_preserving_prefix() {
        let mut raw = Vec::new();
        raw.push(event::PAYLOAD_SIZES);
        raw.push(1 + 3 * 2);
        raw.push(event::GAME_START);
        raw.extend_from_slice(&(MIN_GAME_START_BYTES as u16).to_be_bytes());
        raw.push(event::ITEM);
        raw.extend_from_slice(&42u16.to_be_bytes());
        raw.push(event::GAME_START);
        let gs_start = raw.len();
        raw.resize(gs_start + MIN_GAME_START_BYTES, 0);
        raw[gs_start..gs_start + 4].copy_from_slice(&[3, 19, 0, 0]);
        for port in 0..4 {
            let pw = gs_start + 4 + (24 + 9 * port) * 4;
            raw[pw..pw + 4].copy_from_slice(&(3u32 << 16).to_be_bytes());
        }
        let prefix_len = raw.len();

        let mut file_bytes = Vec::new();
        file_bytes.extend_from_slice(b"{U\x03raw[$U#l");
        file_bytes.extend_from_slice(&0u32.to_be_bytes());
        let raw_start = file_bytes.len();
        file_bytes.extend_from_slice(&raw);

        let dir = std::env::temp_dir().join(format!(
            "melee-slippi-truncated-final-event-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("live.slp");
        std::fs::write(&path, &file_bytes).unwrap();
        let f = std::fs::File::open(&path).unwrap();
        let (replay, mut parser) = LiveParser::start(&file_bytes).unwrap();
        parser.bind_file(&f);
        drop(f);
        assert!(replay.raw_live);
        let mut arc = std::sync::Arc::new(replay);

        // Append one valid ITEM event followed by a 10-byte truncated ITEM event, then finalize
        // the declared raw length to include the truncated tail.
        file_bytes.push(event::ITEM);
        file_bytes.resize(file_bytes.len() + 42, 0);
        file_bytes.push(event::ITEM);
        file_bytes.resize(file_bytes.len() + 10, 0);
        let final_raw_len = (file_bytes.len() - raw_start) as u32;
        file_bytes[raw_start - 4..raw_start].copy_from_slice(&final_raw_len.to_be_bytes());
        file_bytes.push(b'}');
        std::fs::write(&path, &file_bytes).unwrap();

        let mut f = std::fs::File::open(&path).unwrap();
        let progressed = parser
            .extend_arc_capped_guarded(&mut arc, &mut f, 1024 * 1024, None, true)
            .unwrap();
        assert!(progressed);
        assert!(
            !arc.raw_live,
            "finalized stream whose raw_end lands mid-event must close immediately"
        );
        assert_eq!(
            parser.file_offset() as usize,
            raw_start + prefix_len + 43,
            "complete prefix before the truncated tail must still be consumed"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Full `.slp` files whose UBJSON root object uses counted `{#...}` framing (and optional
    /// metadata before or after `raw`) must parse identically through `raw_events`, `Replay::parse`,
    /// and `LiveParser::start`.
    #[test]
    fn counted_ubjson_root_parses_through_replay_and_live_loaders() {
        let mut raw = Vec::new();
        raw.push(event::PAYLOAD_SIZES);
        raw.push(1 + 2 * 3);
        raw.push(event::GAME_START);
        raw.extend_from_slice(&0x180u16.to_be_bytes());
        raw.push(event::GAME_END);
        raw.extend_from_slice(&2u16.to_be_bytes());
        raw.push(event::GAME_START);
        let mut gs = vec![0u8; 0x180];
        gs[0] = 3;
        gs[1] = 16;
        gs[2] = 0;
        raw.extend_from_slice(&gs);
        raw.push(event::GAME_END);
        raw.extend_from_slice(&[2, 0]);

        // Counted UBJSON root `{#U\x02` with `metadata` first, then `raw`.
        let mut slp = vec![b'{', b'#', b'U', 2];
        slp.extend_from_slice(&[b'U', 8]);
        slp.extend_from_slice(b"metadata");
        slp.extend_from_slice(&[b'{', b'#', b'U', 1, b'U', 8]);
        slp.extend_from_slice(b"playedOn");
        slp.extend_from_slice(&[b'S', b'U', 7]);
        slp.extend_from_slice(b"ssbm-rs");
        slp.extend_from_slice(&[b'U', 3]);
        slp.extend_from_slice(b"raw");
        slp.extend_from_slice(b"[$U#l");
        slp.extend_from_slice(&(raw.len() as u32).to_be_bytes());
        slp.extend_from_slice(&raw);

        assert_eq!(raw_events(&slp).unwrap(), raw.as_slice());
        let parsed = Replay::parse(&slp).unwrap();
        assert_eq!(parsed.played_on.as_deref(), Some("ssbm-rs"));
        assert!(!parsed.raw_live);
        let (live, _parser) = LiveParser::start(&slp).unwrap();
        assert_eq!(live.played_on.as_deref(), Some("ssbm-rs"));
        assert!(!live.raw_live);

        // Unfinished live replay (raw len == 0) with leading metadata before `raw`: static
        // `Replay::parse` and `LiveParser::start` must both preserve leading `played_on`.
        let mut live_leading = vec![b'{', b'#', b'U', 2];
        live_leading.extend_from_slice(&[b'U', 8]);
        live_leading.extend_from_slice(b"metadata");
        live_leading.extend_from_slice(&[b'{', b'#', b'U', 1, b'U', 8]);
        live_leading.extend_from_slice(b"playedOn");
        live_leading.extend_from_slice(&[b'S', b'U', 7]);
        live_leading.extend_from_slice(b"ssbm-rs");
        live_leading.extend_from_slice(&[b'U', 3]);
        live_leading.extend_from_slice(b"raw");
        live_leading.extend_from_slice(b"[$U#l");
        live_leading.extend_from_slice(&0u32.to_be_bytes());
        live_leading.extend_from_slice(&raw);

        let parsed_live = Replay::parse(&live_leading).unwrap();
        let (stream_live, _) = LiveParser::start(&live_leading).unwrap();
        assert!(parsed_live.raw_live);
        assert!(stream_live.raw_live);
        assert_eq!(parsed_live.played_on.as_deref(), Some("ssbm-rs"));
        assert_eq!(stream_live.played_on.as_deref(), Some("ssbm-rs"));
    }

    /// A live counted-root `.slp` (`{#U\x02` with `raw` first and `metadata` second, starting with
    /// `raw` length 0 at an offset != 15) must report `raw_live = true` on both `Replay::parse`
    /// and `LiveParser::start`, and finalize smoothly without `LiveError::Reset` when the writer
    /// patches the length and appends `metadata`.
    #[test]
    fn counted_ubjson_root_live_growth_and_finalization() {
        use std::io::Write;

        let mut raw_head = Vec::new();
        raw_head.push(event::PAYLOAD_SIZES);
        raw_head.push(1 + 2 * 3);
        raw_head.push(event::GAME_START);
        raw_head.extend_from_slice(&0x180u16.to_be_bytes());
        raw_head.push(event::GAME_END);
        raw_head.extend_from_slice(&2u16.to_be_bytes());
        raw_head.push(event::GAME_START);
        let mut gs = vec![0u8; 0x180];
        gs[0] = 3;
        gs[1] = 16;
        gs[2] = 0;
        raw_head.extend_from_slice(&gs);
        let raw_tail = [event::GAME_END, 2, 0];

        // Counted root `{#U\x02` with `raw` length initially 0 (offset 14..18, raw_offset = 18 != 15).
        let mut live_bytes = vec![b'{', b'#', b'U', 2, b'U', 3];
        live_bytes.extend_from_slice(b"raw");
        live_bytes.extend_from_slice(b"[$U#l");
        let len_offset = live_bytes.len();
        live_bytes.extend_from_slice(&0u32.to_be_bytes());
        live_bytes.extend_from_slice(&raw_head);

        // Both Replay::parse and LiveParser::start report raw_live = true.
        assert!(Replay::parse(&live_bytes).unwrap().raw_live);
        let (mut replay, mut parser) = LiveParser::start(&live_bytes).unwrap();
        assert!(replay.raw_live);

        let dir =
            std::env::temp_dir().join(format!("melee-slippi-counted-live-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("counted-live.slp");
        std::fs::write(&path, &live_bytes).unwrap();
        let mut f = std::fs::File::open(&path).unwrap();
        parser.bind_file(&f);

        // Append GAME_END, patch the raw length field in place, and append counted trailing metadata
        // (no closing `}` in a counted root).
        let total_raw = (raw_head.len() + raw_tail.len()) as u32;
        let mut finalized = live_bytes;
        finalized[len_offset..len_offset + 4].copy_from_slice(&total_raw.to_be_bytes());
        finalized.extend_from_slice(&raw_tail);
        finalized.extend_from_slice(&[b'U', 8]);
        finalized.extend_from_slice(b"metadata");
        finalized.extend_from_slice(&[b'{', b'U', 8]);
        finalized.extend_from_slice(b"playedOn");
        finalized.extend_from_slice(&[b'S', b'U', 7]);
        finalized.extend_from_slice(b"dolphin");
        finalized.push(b'}');

        let mut wf = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        wf.write_all(&finalized).unwrap();
        wf.flush().unwrap();

        let progressed = parser.extend_file(&mut replay, &mut f).unwrap();
        assert!(progressed);
        assert!(!replay.raw_live);
        assert!(replay.game_ended);
        assert_eq!(replay.played_on.as_deref(), Some("dolphin"));
        assert!(parser.metadata_done());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn frame_bit_eq_ignores_stats_only_physical_inputs() {
        let base_player = PlayerFrame {
            random_seed: 0x1234_5678,
            animation: 14,
            joystick_x: 0.5,
            trigger: 0.25,
            buttons: 0x0100,
            physical_buttons: 0x0100,
            physical_l_trigger: 0.25,
            physical_r_trigger: 0.0,
            percent: f32::NAN,
            ..Default::default()
        };
        let mut stats_diff = base_player;
        stats_diff.physical_buttons = 0x0FFF;
        stats_diff.physical_l_trigger = 1.0;
        stats_diff.physical_r_trigger = 0.75;

        let f1 = Frame {
            random_seed: Some(0x1234_5678),
            players: [Some(base_player), None, None, None],
            complete: true,
            ..Default::default()
        };
        let f2 = Frame {
            random_seed: Some(0x1234_5678),
            players: [Some(stats_diff), None, None, None],
            complete: true,
            ..Default::default()
        };
        assert!(f1.bit_eq(&f2));

        let mut sim_diff = base_player;
        sim_diff.buttons ^= 0x0200;
        let f3 = Frame {
            random_seed: Some(0x1234_5678),
            players: [Some(sim_diff), None, None, None],
            complete: true,
            ..Default::default()
        };
        assert!(!f1.bit_eq(&f3));
    }

    #[test]
    fn decode_display_name_handles_shift_jis_punctuation_and_kana() {
        // Full-width "A1-_!" + space
        let ascii_fw = [
            0x82, 0x60, 0x82, 0x50, 0x81, 0x7C, 0x81, 0x51, 0x81, 0x49, 0x81, 0x40, 0x00,
        ];
        assert_eq!(decode_display_name(&ascii_fw), "A1-_!");

        // Shift-JIS Katakana "アムサ" (ア=83 41, ム=83 80, サ=83 54)
        let kana = [0x83, 0x41, 0x83, 0x80, 0x83, 0x54, 0x00];
        assert_eq!(decode_display_name(&kana), "アムサ");

        // Plain UTF-8 trimmed
        assert_eq!(decode_display_name(b"  Zain \0garbage"), "Zain");
    }

    #[test]
    fn player_display_name_prefers_game_start_and_falls_back_to_metadata() {
        let mut r = Replay::default();
        r.display_names[0][..4].copy_from_slice(b"Zain");
        r.metadata_names[0] = Some("OldZain".to_owned());
        r.metadata_names[1] = Some("Cody".to_owned());
        r.metadata_names[2] = Some("   ".to_owned());

        assert_eq!(r.player_display_name(0).as_deref(), Some("Zain"));
        assert_eq!(r.player_display_name(1).as_deref(), Some("Cody"));
        assert_eq!(r.player_display_name(2), None);
        assert_eq!(r.player_display_name(3), None);
        assert_eq!(r.player_display_name(4), None);
    }
}
