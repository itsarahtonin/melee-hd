// SPDX-License-Identifier: GPL-3.0-or-later

//! What melee-hd adds to a `.slp` file's metadata, beside Slippi's own keys: the unlocks a
//! Vanilla match read (`unlocks`, milestone 5's call of 2026-10-23), which melee-hd plays its
//! recording with and Slippi's tools leave alone, as they do any key they don't know.

use melee_sim::game::gm::{Unlocks, code};

/// The metadata key.
pub const UNLOCKS: &str = "unlocks";

/// The `unlocks` object's fields: the save's masks, language and records, the trophy and the
/// unlock codes' sites (`Unlocks::codes`, 0 under Vanilla), as numbers.
const CHARACTERS: &str = "characters";
const STAGES: &str = "stages";
const LANGUAGE: &str = "language";
const RECORDS: &str = "records";
const TROPHY_11A: &str = "trophy11A";
const CODES: &str = "codes";

/// The five booleans recordings carried before `codes` (2026-11-14, from `f8492689` to the
/// ruleset's sessions), read into the bits they stood for.
const OLD_CODES: [(&str, u16); 5] = [
    ("allCharactersCode", code::ALL_CHARACTERS),
    ("allStagesCode", code::ALL_STAGES),
    ("recordsIndexCode", code::SPECIAL_MESSAGES_OFF),
    ("recordsAllCode", code::RECORDS_ALL),
    ("trophiesAllCode", code::TROPHIES_ALL),
];

/// Writes `"unlocks": {...}`, a key and its object, into a UBJSON object.
pub fn write_unlocks(o: &mut Vec<u8>, u: &Unlocks) {
    key(o, UNLOCKS);
    o.push(b'{');
    let numbers = [
        (CHARACTERS, i64::from(u.characters)),
        (STAGES, i64::from(u.stages)),
        (LANGUAGE, i64::from(u.language)),
        (RECORDS, i64::from(u.records)),
        (TROPHY_11A, i64::from(u.trophy_11a)),
        (CODES, i64::from(u.codes)),
    ];
    for (k, v) in numbers {
        key(o, k);
        o.push(b'l');
        o.extend_from_slice(&(v as u32).to_be_bytes());
    }
    o.push(b'}');
}

/// An object key (or string length + bytes): its length in the smallest UBJSON integer type
/// that fits (`U` for <= 255, `I` for <= 32767, `l` for <= i32::MAX, else `L`) and its bytes.
pub(crate) fn key(o: &mut Vec<u8>, k: &str) {
    let len = k.len();
    if let Ok(n) = u8::try_from(len) {
        o.push(b'U');
        o.push(n);
    } else if let Ok(n) = i16::try_from(len) {
        o.push(b'I');
        o.extend_from_slice(&n.to_be_bytes());
    } else if let Ok(n) = i32::try_from(len) {
        o.push(b'l');
        o.extend_from_slice(&n.to_be_bytes());
    } else {
        o.push(b'L');
        o.extend_from_slice(&(len as i64).to_be_bytes());
    }
    o.extend_from_slice(k.as_bytes());
}

/// The unlocks a `.slp` file's metadata carries, if it has them, whole.
pub fn unlocks(file: &[u8]) -> Option<Unlocks> {
    unlocks_and_played_on(file).0
}

/// What played the match, as the metadata's `playedOn` says (`dolphin` for Slippi Dolphin,
/// `nintendont` for a console's Slippi, `ssbm-rs`, `melee-hd`), if it says.
pub fn played_on(file: &[u8]) -> Option<String> {
    unlocks_and_played_on(file).1
}

/// Both `unlocks` and `playedOn` from a `.slp` file's metadata in a single UBJSON pass.
pub fn unlocks_and_played_on(file: &[u8]) -> (Option<Unlocks>, Option<String>) {
    let m = parse_metadata(file).unwrap_or_default();
    (m.unlocks, m.played_on)
}

/// Optional fields parsed from a `.slp` file's `metadata` UBJSON object in one streaming pass.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ParsedMetadata {
    pub unlocks: Option<Unlocks>,
    pub played_on: Option<String>,
    pub netplay_names: [Option<String>; 4],
}

impl ParsedMetadata {
    pub(crate) fn is_empty(&self) -> bool {
        self.unlocks.is_none()
            && self.played_on.is_none()
            && self.netplay_names.iter().all(Option::is_none)
    }
}

/// Located `raw` stream bounds inside a `.slp` UBJSON root object, shared between replay playback
/// and the recordings browser so counted roots and leading-metadata files behave identically.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawBounds {
    pub raw_offset: usize,
    pub raw_len: Option<u64>,
    pub leading_meta_range: Option<std::ops::Range<usize>>,
}

/// Parses a `.slp` UBJSON root header to locate the `raw` event stream and any leading `metadata`
/// object slice inside `file`.
pub fn raw_bounds(file: &[u8]) -> Option<RawBounds> {
    let h = parse_raw_header(file)?;
    Some(RawBounds {
        raw_offset: h.raw_offset,
        raw_len: h.raw_len,
        leading_meta_range: h.leading_meta_range,
    })
}

/// Located `raw` byte-array header inside a `.slp` UBJSON root object.
pub(crate) struct RawHeader {
    pub raw_offset: usize,
    pub raw_len: Option<u64>,
    pub raw_end: Option<usize>,
    /// File offset, UBJSON integer marker (`i`/`U`/`I`/`l`/`L`), and byte width of the `raw`
    /// array's length field so live finalization can detect length patching regardless of root
    /// layout or key ordering.
    pub len_offset: usize,
    pub len_marker: u8,
    pub len_width: usize,
    /// Remaining root-object framing right after the `raw` byte array.
    pub trailing_header: ObjectHeader,
    /// Metadata (`unlocks`, `played_on`, `netplay_names`) if a `metadata` entry appeared before `raw`.
    pub leading_meta: Option<ParsedMetadata>,
    /// Byte range in `file` covering a leading `metadata` object value, if present.
    pub leading_meta_range: Option<std::ops::Range<usize>>,
}

/// Decodes a non-negative UBJSON integer length of type `marker` from `bytes`.
pub(crate) fn decode_ubjson_len(marker: u8, bytes: &[u8]) -> Option<usize> {
    let mut r = Ubjson::new(bytes);
    usize::try_from(r.int(marker)?).ok()
}

/// Locates the `raw` byte-array payload inside a `.slp` UBJSON root object, supporting both
/// standard delimited roots (`{...}`) and counted/typed-counted roots (`{#...}` / `{$...#...}`).
/// Returns `None` if the file does not start with a valid UBJSON root containing a `[$U#...`
/// `raw` entry within the parser's step budget.
pub(crate) fn parse_raw_header(file: &[u8]) -> Option<RawHeader> {
    let mut r = Ubjson::new(file);
    if r.byte()? != b'{' {
        return None;
    }
    r.depth += 1;
    let mut header = r.object_header()?;
    let mut leading_meta = None;
    let mut leading_meta_range = None;
    while let Some((k, fixed_ty)) = r.next_object_entry(&mut header)? {
        let m = match fixed_ty {
            Some(t) => t,
            None => r.byte()?,
        };
        if k == b"raw" {
            if m != b'[' || r.byte()? != b'$' || r.byte()? != b'U' || r.byte()? != b'#' {
                return None;
            }
            let len_marker = r.byte()?;
            let len_offset = r.at;
            let len_u64 = u64::try_from(r.int(len_marker)?).ok()?;
            let len_width = r.at - len_offset;
            let start = r.at;
            let raw_len = (len_u64 != 0).then_some(len_u64);
            let end =
                raw_len.map(|l| usize::try_from(l).map_or(usize::MAX, |n| start.saturating_add(n)));
            return Some(RawHeader {
                raw_offset: start,
                raw_len,
                raw_end: end,
                len_offset,
                len_marker,
                len_width,
                trailing_header: header,
                leading_meta,
                leading_meta_range,
            });
        }
        if leading_meta.is_none() && k == b"metadata" {
            let meta_start = r.at;
            if m == b'{' {
                leading_meta = Some(r.parse_metadata_object()?);
                leading_meta_range = Some(meta_start..r.at);
            } else {
                leading_meta = Some(ParsedMetadata::default());
                r.skip_value_of(m)?;
            }
        } else {
            r.skip_value_of(m)?;
        }
    }
    None
}

/// Parses optional trailing root entries right after `raw` (using the `trailing_header` saved by
/// [`parse_raw_header`]), returning `None` when the trailing root object is still incomplete or
/// exceeds the parser's step budget.
pub(crate) fn parse_trailing_metadata(
    tail: &[u8],
    mut header: ObjectHeader,
) -> Option<ParsedMetadata> {
    let mut r = Ubjson::new(tail);
    let mut out = ParsedMetadata::default();
    let mut seen_metadata = false;
    r.depth += 1;
    while let Some((k, fixed_ty)) = r.next_object_entry(&mut header)? {
        let m = match fixed_ty {
            Some(t) => t,
            None => r.byte()?,
        };
        if !seen_metadata && k == b"metadata" {
            seen_metadata = true;
            if m == b'{' {
                out = r.parse_metadata_object()?;
            } else {
                r.skip_value_of(m)?;
            }
        } else {
            r.skip_value_of(m)?;
        }
    }
    Some(out)
}

/// Like [`unlocks_and_played_on`], returning `None` when the buffer does not yet hold a complete
/// top-level UBJSON object (e.g. a live `.slp` whose trailing metadata is still being written) or
/// exceeds the parser's depth/step budget, and `Some(ParsedMetadata::default())` when the
/// top-level object is complete but omits `metadata`. Streams directly without building an
/// intermediate UBJSON tree.
pub(crate) fn parse_metadata(file: &[u8]) -> Option<ParsedMetadata> {
    let mut r = Ubjson::new(file);
    if r.byte()? != b'{' {
        return None;
    }
    let mut out = ParsedMetadata::default();
    let mut seen_metadata = false;
    r.depth += 1;
    let mut header = r.object_header()?;
    while let Some((k, fixed_ty)) = r.next_object_entry(&mut header)? {
        let m = match fixed_ty {
            Some(t) => t,
            None => r.byte()?,
        };
        if !seen_metadata && k == b"metadata" {
            seen_metadata = true;
            if m == b'{' {
                out = r.parse_metadata_object()?;
            } else {
                r.skip_value_of(m)?;
            }
        } else {
            r.skip_value_of(m)?;
        }
    }
    Some(out)
}

const MAX_UBJSON_DEPTH: usize = 64;
/// Maximum UBJSON items/entries traversed while scanning optional metadata so crafted shallow
/// objects cannot cause excessive CPU work or unbounded heap allocations.
const MAX_UBJSON_STEPS: usize = 256_000;
/// Maximum byte length retained for the optional `playedOn` label.
const MAX_PLAYED_ON_BYTES: usize = 4096;
/// Maximum byte length retained for an optional `players[port].names.netplay` display name.
const MAX_NETPLAY_NAME_BYTES: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ObjectHeader {
    Delimited,
    Counted(usize),
    TypedCounted(u8, usize),
}

struct Ubjson<'a> {
    data: &'a [u8],
    at: usize,
    depth: usize,
    steps_left: usize,
}

impl<'a> Ubjson<'a> {
    fn new(data: &'a [u8]) -> Self {
        Ubjson {
            data,
            at: 0,
            depth: 0,
            steps_left: MAX_UBJSON_STEPS,
        }
    }

    #[inline]
    fn step(&mut self) -> Option<()> {
        self.steps_left = self.steps_left.checked_sub(1)?;
        Some(())
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(n)?;
        let b = self.data.get(self.at..end)?;
        self.at = end;
        Some(b)
    }

    fn byte(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }

    /// A number of the type `marker` names.
    fn int(&mut self, marker: u8) -> Option<i64> {
        let n = match marker {
            b'i' => i64::from(self.byte()? as i8),
            b'U' => i64::from(self.byte()?),
            b'I' => i64::from(i16::from_be_bytes(self.take(2)?.try_into().ok()?)),
            b'l' => i64::from(i32::from_be_bytes(self.take(4)?.try_into().ok()?)),
            b'L' => i64::from_be_bytes(self.take(8)?.try_into().ok()?),
            _ => return None,
        };
        Some(n)
    }

    fn len(&mut self) -> Option<usize> {
        let m = self.byte()?;
        usize::try_from(self.int(m)?).ok()
    }

    fn key_bytes(&mut self) -> Option<&'a [u8]> {
        let n = self.len()?;
        self.take(n)
    }

    fn object_header(&mut self) -> Option<ObjectHeader> {
        if self.data.get(self.at) == Some(&b'$') {
            self.at += 1;
            let t = self.byte()?;
            if self.byte()? != b'#' {
                return None;
            }
            let n = self.len()?;
            // Every object entry carries at least a 2-byte key length prefix.
            if n > self.data.len() - self.at {
                return None;
            }
            Some(ObjectHeader::TypedCounted(t, n))
        } else if self.data.get(self.at) == Some(&b'#') {
            self.at += 1;
            let n = self.len()?;
            if n > self.data.len() - self.at {
                return None;
            }
            Some(ObjectHeader::Counted(n))
        } else {
            Some(ObjectHeader::Delimited)
        }
    }

    fn next_object_entry(
        &mut self,
        header: &mut ObjectHeader,
    ) -> Option<Option<(&'a [u8], Option<u8>)>> {
        match header {
            ObjectHeader::Delimited => {
                if self.data.get(self.at) == Some(&b'}') {
                    self.at += 1;
                    return Some(None);
                }
                self.step()?;
                Some(Some((self.key_bytes()?, None)))
            }
            ObjectHeader::Counted(rem) => {
                if *rem == 0 {
                    return Some(None);
                }
                *rem -= 1;
                self.step()?;
                Some(Some((self.key_bytes()?, None)))
            }
            ObjectHeader::TypedCounted(ty, rem) => {
                if *rem == 0 {
                    return Some(None);
                }
                *rem -= 1;
                self.step()?;
                Some(Some((self.key_bytes()?, Some(*ty))))
            }
        }
    }

    fn parse_metadata_object(&mut self) -> Option<ParsedMetadata> {
        if self.depth >= MAX_UBJSON_DEPTH {
            return None;
        }
        self.depth += 1;
        let mut out = ParsedMetadata::default();
        let mut seen_unlocks = false;
        let mut seen_played_on = false;
        let mut seen_players = false;
        let mut header = self.object_header()?;
        while let Some((k, fixed_ty)) = self.next_object_entry(&mut header)? {
            let m = match fixed_ty {
                Some(t) => t,
                None => self.byte()?,
            };
            if !seen_unlocks && k == UNLOCKS.as_bytes() {
                seen_unlocks = true;
                if m == b'{' {
                    out.unlocks = self.parse_unlocks_object()?;
                } else {
                    self.skip_value_of(m)?;
                }
            } else if !seen_played_on && k == b"playedOn" {
                seen_played_on = true;
                if matches!(m, b'S' | b'H') {
                    let bytes = self.key_bytes()?;
                    if bytes.len() <= MAX_PLAYED_ON_BYTES {
                        out.played_on = Some(String::from_utf8_lossy(bytes).into_owned());
                    }
                } else {
                    self.skip_value_of(m)?;
                }
            } else if !seen_players && k == b"players" {
                seen_players = true;
                if m == b'{' {
                    out.netplay_names = self.parse_players_names_object()?;
                } else {
                    self.skip_value_of(m)?;
                }
            } else {
                self.skip_value_of(m)?;
            }
        }
        self.depth -= 1;
        Some(out)
    }

    fn parse_players_names_object(&mut self) -> Option<[Option<String>; 4]> {
        if self.depth >= MAX_UBJSON_DEPTH {
            return None;
        }
        self.depth += 1;
        let mut names: [Option<String>; 4] = Default::default();
        let mut seen = [false; 4];
        let mut header = self.object_header()?;
        while let Some((k, fixed_ty)) = self.next_object_entry(&mut header)? {
            let m = match fixed_ty {
                Some(t) => t,
                None => self.byte()?,
            };
            let port = match k {
                b"0" => Some(0usize),
                b"1" => Some(1usize),
                b"2" => Some(2usize),
                b"3" => Some(3usize),
                _ => None,
            };
            if let Some(p) = port
                && !seen[p]
            {
                seen[p] = true;
                if m == b'{' {
                    names[p] = self.parse_player_entry_name()?;
                } else {
                    self.skip_value_of(m)?;
                }
            } else {
                self.skip_value_of(m)?;
            }
        }
        self.depth -= 1;
        Some(names)
    }

    fn parse_player_entry_name(&mut self) -> Option<Option<String>> {
        if self.depth >= MAX_UBJSON_DEPTH {
            return None;
        }
        self.depth += 1;
        let mut netplay = None;
        let mut seen_names = false;
        let mut header = self.object_header()?;
        while let Some((k, fixed_ty)) = self.next_object_entry(&mut header)? {
            let m = match fixed_ty {
                Some(t) => t,
                None => self.byte()?,
            };
            if !seen_names && k == b"names" {
                seen_names = true;
                if m == b'{' {
                    netplay = self.parse_names_netplay()?;
                } else {
                    self.skip_value_of(m)?;
                }
            } else {
                self.skip_value_of(m)?;
            }
        }
        self.depth -= 1;
        Some(netplay)
    }

    fn parse_names_netplay(&mut self) -> Option<Option<String>> {
        if self.depth >= MAX_UBJSON_DEPTH {
            return None;
        }
        self.depth += 1;
        let mut netplay = None;
        let mut seen_netplay = false;
        let mut header = self.object_header()?;
        while let Some((k, fixed_ty)) = self.next_object_entry(&mut header)? {
            let m = match fixed_ty {
                Some(t) => t,
                None => self.byte()?,
            };
            if !seen_netplay && k == b"netplay" {
                seen_netplay = true;
                if matches!(m, b'S' | b'H') {
                    let bytes = self.key_bytes()?;
                    if bytes.len() <= MAX_NETPLAY_NAME_BYTES {
                        let s = String::from_utf8_lossy(bytes);
                        let trimmed = s.trim();
                        if !trimmed.is_empty() {
                            netplay = Some(trimmed.to_owned());
                        }
                    }
                } else {
                    self.skip_value_of(m)?;
                }
            } else {
                self.skip_value_of(m)?;
            }
        }
        self.depth -= 1;
        Some(netplay)
    }

    fn parse_unlocks_object(&mut self) -> Option<Option<Unlocks>> {
        if self.depth >= MAX_UBJSON_DEPTH {
            return None;
        }
        self.depth += 1;
        let mut characters: Option<i64> = None;
        let mut stages: Option<i64> = None;
        let mut language: Option<i64> = None;
        let mut records: Option<i64> = None;
        let mut trophy_11a: Option<i64> = None;
        let mut codes_int: Option<i64> = None;
        let mut old_bits = 0u16;
        let mut seen_scalar = [false; 6];
        let mut seen_old = [false; OLD_CODES.len()];
        let mut header = self.object_header()?;
        while let Some((k, fixed_ty)) = self.next_object_entry(&mut header)? {
            let m = match fixed_ty {
                Some(t) => t,
                None => self.byte()?,
            };
            let as_int = |r: &mut Self, m: u8| -> Option<Option<i64>> {
                if matches!(m, b'i' | b'U' | b'I' | b'l' | b'L') {
                    Some(Some(r.int(m)?))
                } else {
                    r.skip_value_of(m)?;
                    Some(None)
                }
            };
            if k == CHARACTERS.as_bytes() && !seen_scalar[0] {
                seen_scalar[0] = true;
                characters = as_int(self, m)?;
            } else if k == STAGES.as_bytes() && !seen_scalar[1] {
                seen_scalar[1] = true;
                stages = as_int(self, m)?;
            } else if k == LANGUAGE.as_bytes() && !seen_scalar[2] {
                seen_scalar[2] = true;
                language = as_int(self, m)?;
            } else if k == RECORDS.as_bytes() && !seen_scalar[3] {
                seen_scalar[3] = true;
                records = as_int(self, m)?;
            } else if k == TROPHY_11A.as_bytes() && !seen_scalar[4] {
                seen_scalar[4] = true;
                trophy_11a = as_int(self, m)?;
            } else if k == CODES.as_bytes() && !seen_scalar[5] {
                seen_scalar[5] = true;
                codes_int = as_int(self, m)?;
            } else if let Some((idx, &(_, bit))) = OLD_CODES
                .iter()
                .enumerate()
                .find(|(i, (name, _))| !seen_old[*i] && k == name.as_bytes())
            {
                seen_old[idx] = true;
                if m == b'T' {
                    old_bits |= bit;
                } else if m != b'F' {
                    self.skip_value_of(m)?;
                }
            } else {
                self.skip_value_of(m)?;
            }
        }
        self.depth -= 1;
        let built = (|| -> Option<Unlocks> {
            let codes = match codes_int {
                Some(c) => u16::try_from(c).ok()?,
                None => old_bits,
            };
            Some(Unlocks {
                characters: u16::try_from(characters?).ok()?,
                stages: u16::try_from(stages?).ok()?,
                language: u8::try_from(language?).ok()?,
                records: records? as u32,
                trophy_11a: u8::try_from(trophy_11a?).ok()?,
                codes,
            })
        })();
        Some(built)
    }

    fn skip_value(&mut self) -> Option<()> {
        let m = self.byte()?;
        self.skip_value_of(m)
    }

    fn skip_value_of(&mut self, m: u8) -> Option<()> {
        match m {
            b'i' | b'U' | b'I' | b'l' | b'L' => {
                self.int(m)?;
            }
            b'T' | b'F' | b'Z' | b'N' => {}
            b'd' => {
                self.take(4)?;
            }
            b'D' => {
                self.take(8)?;
            }
            b'C' => {
                self.take(1)?;
            }
            b'S' | b'H' => {
                let n = self.len()?;
                self.take(n)?;
            }
            b'{' => {
                if self.depth >= MAX_UBJSON_DEPTH {
                    return None;
                }
                self.depth += 1;
                let mut header = self.object_header()?;
                while let Some((_, fixed_ty)) = self.next_object_entry(&mut header)? {
                    match fixed_ty {
                        Some(t) => self.skip_value_of(t)?,
                        None => self.skip_value()?,
                    }
                }
                self.depth -= 1;
            }
            b'[' => {
                if self.depth >= MAX_UBJSON_DEPTH {
                    return None;
                }
                self.depth += 1;
                // Typed counted (`$` type `#` count), count-only (`#` count), or values up to `]`.
                if self.data.get(self.at) == Some(&b'$') {
                    self.at += 1;
                    let t = self.byte()?;
                    if self.byte()? != b'#' {
                        return None;
                    }
                    let n = self.len()?;
                    let size = match t {
                        // Zero-byte element types carry no payload regardless of count.
                        b'Z' | b'T' | b'F' | b'N' => {
                            self.depth -= 1;
                            return Some(());
                        }
                        b'U' | b'i' | b'C' => 1,
                        b'I' => 2,
                        b'l' | b'd' => 4,
                        b'L' | b'D' => 8,
                        _ => 0,
                    };
                    if size > 0 {
                        self.take(n.checked_mul(size)?)?;
                    } else {
                        if n > self.data.len() - self.at {
                            return None;
                        }
                        for _ in 0..n {
                            self.step()?;
                            self.skip_value_of(t)?;
                        }
                    }
                } else if self.data.get(self.at) == Some(&b'#') {
                    self.at += 1;
                    let n = self.len()?;
                    if n > self.data.len() - self.at {
                        return None;
                    }
                    for _ in 0..n {
                        self.step()?;
                        self.skip_value()?;
                    }
                } else {
                    while self.data.get(self.at) != Some(&b']') {
                        self.step()?;
                        self.skip_value()?;
                    }
                    self.at += 1;
                }
                self.depth -= 1;
            }
            _ => return None,
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A recording made before `codes` (its five booleans) reads into the same bits.
    #[test]
    fn old_code_flags_read_as_bits() {
        let mut o = vec![b'{'];
        key(&mut o, "metadata");
        o.push(b'{');
        key(&mut o, UNLOCKS);
        o.push(b'{');
        for k in [CHARACTERS, STAGES, LANGUAGE, RECORDS, TROPHY_11A] {
            key(&mut o, k);
            o.push(b'l');
            o.extend_from_slice(&1u32.to_be_bytes());
        }
        for (k, _) in OLD_CODES {
            key(&mut o, k);
            o.push(if k.starts_with("all") { b'T' } else { b'F' });
        }
        o.extend_from_slice(b"}}}");
        let u = unlocks(&o).expect("the old unlocks");
        assert_eq!(u.codes, code::ALL_CHARACTERS | code::ALL_STAGES);
        assert_eq!((u.characters, u.trophy_11a), (1, 1));
    }

    #[test]
    fn long_strings_zero_byte_arrays_and_deep_nesting() {
        // String > 255 bytes round-trips via `key` + `Ubjson::string` (no u8 truncation).
        let long = "x".repeat(400);
        let mut o = vec![b'{'];
        key(&mut o, "metadata");
        o.push(b'{');
        key(&mut o, "playedOn");
        o.push(b'S');
        key(&mut o, &long);
        o.extend_from_slice(b"}}");
        assert_eq!(played_on(&o).as_deref(), Some(long.as_str()));

        // Zero-byte typed arrays with huge count finish in O(1) instead of infinite-looping.
        for ty in *b"ZTFN" {
            let mut crafted = vec![b'{'];
            key(&mut crafted, "skip");
            crafted.extend_from_slice(&[b'[', b'$', ty, b'#', b'L']);
            crafted.extend_from_slice(&i64::MAX.to_be_bytes());
            key(&mut crafted, "metadata");
            crafted.push(b'{');
            key(&mut crafted, "playedOn");
            crafted.push(b'S');
            key(&mut crafted, "ok");
            crafted.extend_from_slice(b"}}");
            assert_eq!(played_on(&crafted).as_deref(), Some("ok"));
        }

        // Deeply nested containers are rejected before overflowing the stack.
        let mut deep = vec![b'['; 1024];
        deep.extend(std::iter::repeat_n(b']', 1024));
        assert_eq!(played_on(&deep), None);

        // Huge string length doesn't overflow `self.at + n`.
        let mut overflow = vec![b'{', b'U', 1, b'a', b'S', b'L'];
        overflow.extend_from_slice(&i64::MAX.to_be_bytes());
        assert_eq!(played_on(&overflow), None);

        // Huge shallow object exceeding MAX_UBJSON_STEPS is rejected cleanly without tree OOM.
        let mut wide = vec![b'{'];
        for _ in 0..=MAX_UBJSON_STEPS {
            wide.extend_from_slice(&[b'U', 0, b'Z']);
        }
        wide.push(b'}');
        assert_eq!(parse_metadata(&wide), None);
    }

    #[test]
    fn skips_counted_arrays_and_optimized_objects_before_played_on() {
        let mut o = vec![b'{'];
        key(&mut o, "metadata");
        o.push(b'{');
        // Count-only array `[#<count> ...` (no closing `]`)
        key(&mut o, "countedArr");
        o.extend_from_slice(&[b'[', b'#', b'U', 3, b'T', b'U', 7, b'Z']);
        // Count-only object `{#<count> ...` (no closing `}`)
        key(&mut o, "countedObj");
        o.extend_from_slice(&[b'{', b'#', b'U', 2]);
        key(&mut o, "a");
        o.push(b'F');
        key(&mut o, "b");
        o.extend_from_slice(&[b'U', 42]);
        // Typed+counted object `{$U#<count> ...` (no value markers, no closing `}`)
        key(&mut o, "typedObj");
        o.extend_from_slice(&[b'{', b'$', b'U', b'#', b'U', 2]);
        key(&mut o, "x");
        o.push(1);
        key(&mut o, "y");
        o.push(2);
        // Zero-byte typed+counted object `{$T#<count> ...` (keys still present, 0-byte values)
        key(&mut o, "zeroObj");
        o.extend_from_slice(&[b'{', b'$', b'T', b'#', b'U', 1]);
        key(&mut o, "flag");
        key(&mut o, "playedOn");
        o.push(b'S');
        key(&mut o, "ssbm-rs");
        o.extend_from_slice(b"}}");

        assert_eq!(played_on(&o).as_deref(), Some("ssbm-rs"));

        // Counted root, `metadata`, and typed-counted `unlocks` objects parse directly.
        let mut c = vec![b'{', b'#', b'U', 1];
        key(&mut c, "metadata");
        c.extend_from_slice(&[b'{', b'#', b'U', 2]);
        key(&mut c, UNLOCKS);
        c.extend_from_slice(&[b'{', b'$', b'U', b'#', b'U', 6]);
        for (name, val) in [
            (CHARACTERS, 3u8),
            (STAGES, 5),
            (LANGUAGE, 1),
            (RECORDS, 7),
            (TROPHY_11A, 1),
            (CODES, 9),
        ] {
            key(&mut c, name);
            c.push(val);
        }
        key(&mut c, "playedOn");
        c.push(b'S');
        key(&mut c, "ssbm-rs");
        let m = parse_metadata(&c).expect("counted objects parse");
        assert_eq!(m.played_on.as_deref(), Some("ssbm-rs"));
        let u = m.unlocks.expect("typed-counted unlocks");
        assert_eq!(
            (
                u.characters,
                u.stages,
                u.language,
                u.records,
                u.trophy_11a,
                u.codes
            ),
            (3, 5, 1, 7, 1, 9)
        );
    }

    #[test]
    fn parses_metadata_players_netplay_names_without_connect_code() {
        let mut o = vec![b'{'];
        key(&mut o, "metadata");
        o.push(b'{');
        key(&mut o, "players");
        o.push(b'{');
        // Port 0: netplay + connect code (connect code must be ignored).
        key(&mut o, "0");
        o.push(b'{');
        key(&mut o, "names");
        o.push(b'{');
        key(&mut o, "code");
        o.push(b'S');
        key(&mut o, "MANG#0");
        key(&mut o, "netplay");
        o.push(b'S');
        key(&mut o, "  Mang0  ");
        o.push(b'}');
        o.push(b'}');
        // Port 2: non-contiguous port, UTF-8 Japanese name.
        key(&mut o, "2");
        o.push(b'{');
        key(&mut o, "names");
        o.push(b'{');
        key(&mut o, "netplay");
        o.push(b'S');
        key(&mut o, "アムサ");
        o.push(b'}');
        o.push(b'}');
        // Port 3: blank netplay name -> None.
        key(&mut o, "3");
        o.push(b'{');
        key(&mut o, "names");
        o.push(b'{');
        key(&mut o, "netplay");
        o.push(b'S');
        key(&mut o, "   ");
        o.push(b'}');
        o.push(b'}');
        o.extend_from_slice(b"}}}");

        let m = parse_metadata(&o).expect("metadata parses");
        assert_eq!(
            m.netplay_names,
            [
                Some("Mang0".to_owned()),
                None,
                Some("アムサ".to_owned()),
                None,
            ]
        );
    }
}
