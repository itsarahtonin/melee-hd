// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from slpz 1.3.0 (https://github.com/AlexanderHarrison/slpz, Copyright (c) 2018 Alex
// Harrison, MIT OR Apache-2.0; used here under MIT): the format, the event reordering and the
// compression's parameters, so a file this writes equals the slpz tool's byte for byte.

//! `.slpz`, the compressed form of a `.slp` that Slippi's community tools write (slpz, rwing):
//! the payload sizes, the game start and the metadata uncompressed, so a browser lists a
//! replay without decompressing it, then the rest of the event stream reordered into byte
//! columns and compressed with zstd at the slpz tool's default level.
//!
//! Ported rather than taken as a dependency: the `slpz` crate turns on zstd's `thin` feature,
//! which Cargo unifies into the one zstd every build links (`melee-data`'s, for RVZ discs and
//! the oracle's traces), building it for size with its fast decoders forced off.
//!
//! The layout (all big-endian), a 24-byte header and then its sections, contiguous:
//!
//! | Bytes | What |
//! | --- | --- |
//! | 0..4 | the version, 0 |
//! | 4..8 | the payload sizes' offset (24) |
//! | 8..12 | the game start's offset |
//! | 12..16 | the metadata's offset |
//! | 16..20 | the compressed events' offset, to the file's end |
//! | 20..24 | the reordered events' size, uncompressed |

use std::borrow::Cow;
use std::ops::Range;

/// The file extension, without its dot.
pub const EXTENSION: &str = "slpz";

/// The format's version: files of a later one aren't read.
pub const VERSION: u32 = 0;

/// The zstd level the slpz tool compresses at by default (its `--fast`).
pub const LEVEL: i32 = 3;

/// The header's size.
pub const HEADER: usize = 24;

/// Upper bound on uncompressed reordered events in a `.slpz` file (256 MiB): far beyond any real
/// match while preventing 4 GiB OOM bombs from crafted headers.
const MAX_EVENTS_SIZE: usize = 256 * 1024 * 1024;

const EVENT_PAYLOADS: u8 = 0x35;
const GAME_START: u8 = 0x36;
/// A `.slp`'s start: `{U\x03raw[$U#l`, the raw element's length following.
const RAW_HEADER: [u8; 11] = *b"{U\x03raw[$U#l";

/// Why a file couldn't be compressed or decompressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// The `.slp` isn't one the format can hold: no raw element's length (a game still being
    /// written), or an event stream cut short or with an unknown command.
    #[error("not a whole Slippi replay")]
    InvalidSlp,
    #[error("not a .slpz file")]
    InvalidSlpz,
    #[error("its compressed events are damaged")]
    Decompression,
    #[error("zstd couldn't compress it")]
    Compression,
}

/// Where a `.slpz`'s sections are, from its header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sections {
    pub payload_sizes: Range<usize>,
    pub game_start: Range<usize>,
    pub metadata: Range<usize>,
    /// The compressed events' offset: they run to the file's end.
    pub events: usize,
    /// The reordered events' size, uncompressed.
    pub events_size: usize,
}

/// The sections a `.slpz` header (its first [`HEADER`] bytes or more) gives, or none when it
/// isn't one: a later version, or offsets out of order. A `.slp` starts with `{` or the
/// payload sizes' command, never the version's zero byte, so the two can't be confused.
pub fn sections(head: &[u8]) -> Option<Sections> {
    let word = |i: usize| -> Option<usize> {
        let b = head.get(i * 4..i * 4 + 4)?;
        Some(u32::from_be_bytes(b.try_into().ok()?) as usize)
    };
    if word(0)? as u32 > VERSION {
        return None;
    }
    let (sizes, start, meta, events) = (word(1)?, word(2)?, word(3)?, word(4)?);
    if sizes < HEADER || sizes > start || start > meta || meta > events {
        return None;
    }
    Some(Sections {
        payload_sizes: sizes..start,
        game_start: start..meta,
        metadata: meta..events,
        events,
        events_size: word(5)?,
    })
}

/// Whether `file` is a `.slpz`, by its header and length (not by its name).
pub fn is_slpz(file: &[u8]) -> bool {
    sections(file).is_some_and(|s| file.len() >= s.events)
}

/// Whether `bytes` is a recognized `.slpz` prefix (either a valid complete 24-byte header whose
/// body has not finished writing yet, or an in-progress `< 24`-byte header prefix whose leading
/// big-endian version/offset words are consistent with a `.slpz` container). Returns `false` for
/// empty slices, raw `.slp` headers (which begin with `{` or `0x35`), and clearly invalid headers.
pub fn is_slpz_prefix(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    if bytes.len() >= HEADER {
        return sections(bytes).is_some();
    }
    // Version word (u32 big-endian, currently 0..=VERSION).
    if bytes.len() < 4 {
        // Every currently valid version has leading zero bytes in big-endian u32.
        return bytes.iter().all(|&b| b == 0);
    }
    let word = |i: usize| -> Option<usize> {
        let b = bytes.get(i * 4..i * 4 + 4)?;
        Some(u32::from_be_bytes(b.try_into().ok()?) as usize)
    };
    if word(0).is_none_or(|v| v as u32 > VERSION) {
        return false;
    }
    let Some(sizes) = word(1) else {
        return true;
    };
    if sizes < HEADER {
        return false;
    }
    let Some(start) = word(2) else {
        return true;
    };
    if sizes > start {
        return false;
    }
    let Some(meta) = word(3) else {
        return true;
    };
    if start > meta {
        return false;
    }
    let Some(events) = word(4) else {
        return true;
    };
    meta <= events
}

/// A replay file's `.slp` bytes: a `.slp` as it is, a `.slpz` decompressed.
pub fn slp(file: &[u8]) -> Result<Cow<'_, [u8]>, Error> {
    if is_slpz(file) {
        decompress(file).map(Cow::Owned)
    } else {
        Ok(Cow::Borrowed(file))
    }
}

/// The payload sizes event's table: each command's payload size (when listed), and how many
/// commands it lists. None when it's cut short or malformed.
fn payload_sizes(events: &[u8]) -> Option<([Option<u16>; 256], usize)> {
    let info = usize::from(*events.get(1)?);
    if info < 1 || (info - 1) % 3 != 0 {
        return None;
    }
    let count = (info - 1) / 3;
    let mut sizes = [None; 256];
    for i in 0..count {
        let e = events.get(2 + 3 * i..5 + 3 * i)?;
        sizes[usize::from(e[0])] = Some(u16::from_be_bytes([e[1], e[2]]));
    }
    Some((sizes, count))
}

/// Compresses a `.slp` to a `.slpz`, as the slpz tool does at its default level.
pub fn compress(slp: &[u8]) -> Result<Vec<u8>, Error> {
    if slp.len() < 16 || slp[..11] != RAW_HEADER {
        return Err(Error::InvalidSlp);
    }
    let raw_len = u32::from_be_bytes(slp[11..15].try_into().expect("four bytes")) as usize;
    let meta_at = 15usize.checked_add(raw_len).ok_or(Error::InvalidSlp)?;
    let metadata = slp.get(meta_at..).ok_or(Error::InvalidSlp)?;
    if slp[15] != EVENT_PAYLOADS {
        return Err(Error::InvalidSlp);
    }
    let (sizes, count) = payload_sizes(&slp[15..]).ok_or(Error::InvalidSlp)?;
    let sizes_len = 2 + count * 3;
    let sizes_payload = slp.get(15..15 + sizes_len).ok_or(Error::InvalidSlp)?;
    let start_at = 15 + sizes_len;
    let start_size = sizes[usize::from(GAME_START)].ok_or(Error::InvalidSlp)?;
    let start_len = usize::from(start_size) + 1;
    let start_end = start_at.checked_add(start_len).ok_or(Error::InvalidSlp)?;
    let start_payload = slp.get(start_at..start_end).ok_or(Error::InvalidSlp)?;
    if start_payload[0] != GAME_START {
        return Err(Error::InvalidSlp);
    }
    let others_at = start_end;
    if meta_at < others_at || meta_at - others_at > MAX_EVENTS_SIZE - 4 {
        return Err(Error::InvalidSlp);
    }

    let reordered = reorder(&slp[others_at..meta_at], &sizes)?;
    let bound = zstd::zstd_safe::compress_bound(reordered.len());
    let mut out = Vec::with_capacity(
        HEADER + sizes_payload.len() + start_payload.len() + metadata.len() + bound,
    );
    out.extend_from_slice(&VERSION.to_be_bytes());
    out.extend_from_slice(&[0; 20]);
    let section = |out: &mut Vec<u8>, word: usize, bytes: &[u8]| {
        let at = out.len() as u32;
        out[word * 4..word * 4 + 4].copy_from_slice(&at.to_be_bytes());
        out.extend_from_slice(bytes);
    };
    section(&mut out, 1, sizes_payload);
    section(&mut out, 2, start_payload);
    section(&mut out, 3, metadata);
    section(&mut out, 4, &[]);
    let events_at = out.len();

    out[20..24].copy_from_slice(&(reordered.len() as u32).to_be_bytes());
    out.reserve(bound);
    let mut cursor = std::io::Cursor::new(out);
    cursor.set_position(events_at as u64);
    zstd::bulk::Compressor::new(LEVEL)
        .and_then(|mut z| z.compress_to_buffer(&reordered, &mut cursor))
        .map_err(|_| Error::Compression)?;
    Ok(cursor.into_inner())
}

/// Validates a `.slpz`'s two fixed uncompressed sections (`payload_sizes` and `game_start`) for
/// exact command tags and lengths so full decompression and summary readers agree on boundaries.
pub fn validate_fixed_sections(
    sizes_bytes: &[u8],
    start_bytes: &[u8],
) -> Option<[Option<u16>; 256]> {
    if sizes_bytes.first() != Some(&EVENT_PAYLOADS) {
        return None;
    }
    let (sizes, count) = payload_sizes(sizes_bytes)?;
    if sizes_bytes.len() != 2 + count * 3 {
        return None;
    }
    let start_size = usize::from(sizes[usize::from(GAME_START)]?);
    if start_bytes.first() != Some(&GAME_START) || start_bytes.len() != 1 + start_size {
        return None;
    }
    Some(sizes)
}

/// Decompresses a `.slpz` to the `.slp` it was made from.
pub fn decompress(slpz: &[u8]) -> Result<Vec<u8>, Error> {
    use std::io::Read;

    let s = sections(slpz).ok_or(Error::InvalidSlpz)?;
    if slpz.len() < s.events {
        return Err(Error::InvalidSlpz);
    }
    if s.events_size > MAX_EVENTS_SIZE {
        return Err(Error::Decompression);
    }
    let sizes_bytes = &slpz[s.payload_sizes.clone()];
    let start_bytes = &slpz[s.game_start.clone()];
    let sizes = validate_fixed_sections(sizes_bytes, start_bytes).ok_or(Error::InvalidSlpz)?;
    let decoder =
        zstd::stream::read::Decoder::new(&slpz[s.events..]).map_err(|_| Error::Decompression)?;
    let initial = s
        .events_size
        .min(slpz.len().saturating_mul(16))
        .min(MAX_EVENTS_SIZE);
    let mut reordered = Vec::with_capacity(initial);
    decoder
        .take(s.events_size as u64 + 1)
        .read_to_end(&mut reordered)
        .map_err(|_| Error::Decompression)?;
    if reordered.len() != s.events_size {
        return Err(Error::Decompression);
    }
    let mut slp = Vec::with_capacity(
        15 + sizes_bytes.len()
            + s.game_start.len()
            + reordered.len().saturating_sub(4)
            + s.metadata.len(),
    );
    slp.extend_from_slice(&RAW_HEADER);
    slp.extend_from_slice(&[0; 4]);
    slp.extend_from_slice(sizes_bytes);
    slp.extend_from_slice(&slpz[s.game_start.clone()]);
    unorder(&reordered, &sizes, &mut slp)?;
    let raw_len = slp.len() - 15;
    slp.extend_from_slice(&slpz[s.metadata.clone()]);
    slp[11..15].copy_from_slice(&(raw_len as u32).to_be_bytes());
    Ok(slp)
}

/// Each command's count in an event stream; an unknown command (no payload size) is refused.
fn counts(events: &[u8], sizes: &[Option<u16>; 256]) -> Result<[u32; 256], Error> {
    let mut counts = [0u32; 256];
    let mut i = 0;
    while i < events.len() {
        let e = usize::from(events[i]);
        let size = sizes[e].ok_or(Error::InvalidSlp)?;
        counts[e] += 1;
        i += 1 + usize::from(size);
    }
    Ok(counts)
}

/// Each command's reordered bytes' start, from its payload size and count, and their end.
fn columns(sizes: &[Option<u16>; 256], counts: &[u32; 256]) -> Option<([usize; 256], usize)> {
    let mut at = [0; 256];
    let mut end = 0usize;
    for e in 0..256 {
        at[e] = end;
        if counts[e] == 0 {
            continue;
        }
        let size = usize::from(sizes[e]?);
        let span = size.checked_mul(counts[e] as usize)?;
        end = end.checked_add(span)?;
    }
    Some((at, end))
}

/// The events reordered: their count, their commands in order, then each command's payloads'
/// first bytes, second bytes and so on, command by command.
fn reorder(events: &[u8], sizes: &[Option<u16>; 256]) -> Result<Vec<u8>, Error> {
    let counts = counts(events, sizes)?;
    let total = counts.iter().map(|&c| c as usize).sum::<usize>();
    let (at, size) = columns(sizes, &counts).ok_or(Error::InvalidSlp)?;
    // A last event cut short.
    if size != events.len() - total {
        return Err(Error::InvalidSlp);
    }
    let mut data = vec![0; 4 + total + size];
    data[..4].copy_from_slice(&(total as u32).to_be_bytes());
    let (order, columns) = data[4..].split_at_mut(total);
    let mut written = [0usize; 256];
    let mut i = 0;
    for slot in order.iter_mut() {
        let e = usize::from(events[i]);
        *slot = events[i];
        let (n, stride) = (usize::from(sizes[e].unwrap_or(0)), counts[e] as usize);
        let start = at[e] + written[e];
        for j in 0..n {
            columns[start + j * stride] = events[i + 1 + j];
        }
        written[e] += 1;
        i += 1 + n;
    }
    Ok(data)
}

/// Undoes [`reorder`], appending the event stream to `out`.
fn unorder(b: &[u8], sizes: &[Option<u16>; 256], out: &mut Vec<u8>) -> Result<(), Error> {
    let total = u32::from_be_bytes(
        b.get(..4)
            .ok_or(Error::Decompression)?
            .try_into()
            .expect("four bytes"),
    ) as usize;
    let order_end = 4usize.checked_add(total).ok_or(Error::Decompression)?;
    let order = b.get(4..order_end).ok_or(Error::Decompression)?;
    let columns_bytes = &b[order_end..];
    let mut counts = [0u32; 256];
    for &e in order {
        let idx = usize::from(e);
        if sizes[idx].is_none() {
            return Err(Error::Decompression);
        }
        counts[idx] += 1;
    }
    let (at, size) = columns(sizes, &counts).ok_or(Error::Decompression)?;
    if size != columns_bytes.len() {
        return Err(Error::Decompression);
    }
    let base = out.len();
    out.resize(base + size + total, 0);
    let data = &mut out[base..];
    let mut written = [0usize; 256];
    let mut i = 0;
    for &cmd in order {
        let e = usize::from(cmd);
        data[i] = cmd;
        let (n, stride) = (usize::from(sizes[e].unwrap_or(0)), counts[e] as usize);
        let start = at[e] + written[e];
        for j in 0..n {
            data[i + 1 + j] = columns_bytes[start + j * stride];
        }
        written[e] += 1;
        i += 1 + n;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn bench() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/bench")
    }

    /// The tool's own reordering test: events of three commands, sizes 3, 1 and 5.
    #[test]
    fn reordering_round_trips() {
        #[rustfmt::skip]
        let events = [
            3, 1, 2, 3, 4, 5,
            1, 0, 1, 2,
            1, 10, 11, 12,
            2, 1,
            2, 2,
            3, 1, 2, 3, 4, 5,
            1, 20, 21, 22,
        ];
        let mut sizes = [None; 256];
        sizes[1] = Some(3);
        sizes[2] = Some(1);
        sizes[3] = Some(5);
        let r = reorder(&events, &sizes).unwrap();
        #[rustfmt::skip]
        assert_eq!(r, [
            0, 0, 0, 7, 3, 1, 1, 2, 2, 3, 1,
            0, 10, 20, 1, 11, 21, 2, 12, 22,
            1, 2,
            1, 1, 2, 2, 3, 3, 4, 4, 5, 5,
        ]);
        let mut back = Vec::new();
        unorder(&r, &sizes, &mut back).unwrap();
        assert_eq!(back, events);
        // An unknown command, and a last event cut short.
        assert_eq!(reorder(&[4, 0], &sizes), Err(Error::InvalidSlp));
        assert_eq!(
            reorder(&events[..events.len() - 1], &sizes),
            Err(Error::InvalidSlp)
        );
        // Unorder also rejects unlisted commands instead of treating them as 0-byte payloads.
        let mut bad_order = r.clone();
        bad_order[4] = 99;
        assert_eq!(
            unorder(&bad_order, &sizes, &mut Vec::new()),
            Err(Error::Decompression)
        );
    }

    /// Every benchmark replay compresses and decompresses back to its bytes, its sections
    /// uncompressed where the header says, and reads as a replay either way.
    #[test]
    fn the_benchmark_replays_round_trip() {
        let mut n = 0;
        for e in std::fs::read_dir(bench()).unwrap() {
            let path = e.unwrap().path();
            if path.extension().is_none_or(|x| x != "slp") {
                continue;
            }
            let slp = std::fs::read(&path).unwrap();
            let slpz = compress(&slp).unwrap();
            assert!(is_slpz(&slpz) && !is_slpz(&slp), "{}", path.display());
            assert!(
                slpz.len() * 4 < slp.len(),
                "{}: {}",
                path.display(),
                slpz.len()
            );
            assert_eq!(decompress(&slpz).unwrap(), slp, "{}", path.display());
            assert!(matches!(self::slp(&slp), Ok(Cow::Borrowed(_))));
            let s = sections(&slpz).unwrap();
            let raw = crate::replay::raw_events(&slp).unwrap();
            let start = s.game_start.len() + s.payload_sizes.len();
            assert_eq!(slpz[s.payload_sizes.start..s.game_start.end], raw[..start]);
            let meta_at = 15 + raw.len();
            assert_eq!(slpz[s.metadata.clone()], slp[meta_at..]);
            let a = crate::Replay::parse(&slp).unwrap();
            let b = crate::Replay::parse(&slpz).unwrap();
            assert_eq!((a.events, a.header), (b.events, b.header));
            n += 1;
        }
        assert!(n >= 6, "{n} benchmark replays");
    }

    /// The `.slp` files in `dir` and its subfolders, by their path in it.
    fn replays_in(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let path = e.unwrap().path();
            if path.is_dir() {
                replays_in(root, &path, out);
            } else if path.extension().is_some_and(|x| x == "slp") {
                out.push(path.strip_prefix(root).unwrap().to_owned());
            }
        }
    }

    /// Every replay under `SLIPPI_REPLAYS` and every benchmark replay compresses and
    /// decompresses back to its bytes. With `SLPZ_REFERENCE` naming a copy of both that the slpz
    /// tool compressed (built from its source; `slippi/` holding `SLIPPI_REPLAYS`, `bench/` the
    /// benchmark replays, after `slpz -r -x` each `.slpz` beside its `.slp`), each `.slpz` of
    /// ours equals the tool's byte for byte, and the tool's decompresses to the replay. The
    /// bytes are equal only when the tool links the zstd melee-hd does (1.5.7): zstd's output
    /// changes between its versions (1.5.6's differs for 211 of 214), as any version's reads.
    #[test]
    fn every_replay_round_trips_and_equals_the_tools() {
        let Some(dir) = std::env::var_os("SLIPPI_REPLAYS") else {
            melee_local_data::skip!("skipped: SLIPPI_REPLAYS isn't set");
            return;
        };
        let reference = std::env::var_os("SLPZ_REFERENCE").map(PathBuf::from);
        let mut n = (0, 0);
        for (root, key) in [(PathBuf::from(dir), "slippi"), (bench(), "bench")] {
            let mut found = Vec::new();
            replays_in(&root, &root, &mut found);
            for rel in found {
                let slp = std::fs::read(root.join(&rel)).unwrap();
                let slpz = compress(&slp).unwrap_or_else(|e| panic!("{}: {e}", rel.display()));
                assert_eq!(decompress(&slpz).unwrap(), slp, "{}", rel.display());
                n.0 += 1;
                let Some(r) = &reference else { continue };
                let theirs = std::fs::read(r.join(key).join(&rel).with_extension(EXTENSION))
                    .unwrap_or_else(|e| panic!("{}'s reference: {e}", rel.display()));
                assert!(slpz == theirs, "{}: not the tool's bytes", rel.display());
                assert_eq!(decompress(&theirs).unwrap(), slp, "{}", rel.display());
                n.1 += 1;
            }
        }
        eprintln!("{} replays round trip, {} equal the tool's", n.0, n.1);
        assert!(n.0 > 6);
    }

    /// What isn't a whole `.slp` isn't compressed, what isn't a `.slpz` isn't decompressed, and
    /// a damaged one is refused rather than read.
    #[test]
    fn damaged_files_are_refused() {
        let slp = std::fs::read(bench().join("fox-fox-fd.slp")).unwrap();
        assert_eq!(compress(b"hello"), Err(Error::InvalidSlp));
        // A game still being written: Slippi fills in the raw element's length at its end.
        let mut open = slp.clone();
        open[11..15].fill(0);
        assert_eq!(compress(&open), Err(Error::InvalidSlp));
        assert_eq!(decompress(&slp), Err(Error::InvalidSlpz));
        let slpz = compress(&slp).unwrap();
        // Cut short, a later version, offsets out of order.
        assert_eq!(decompress(&slpz[..100]), Err(Error::InvalidSlpz));
        assert_eq!(
            decompress(&slpz[..slpz.len() - 10]),
            Err(Error::Decompression)
        );
        let mut later = slpz.clone();
        later[3] = 1;
        assert_eq!(decompress(&later), Err(Error::InvalidSlpz));
        let mut order = slpz.clone();
        order[8..12].copy_from_slice(&(slpz.len() as u32 + 1).to_be_bytes());
        assert_eq!(decompress(&order), Err(Error::InvalidSlpz));
        // The events' count past the reordered bytes.
        let s = sections(&slpz).unwrap();
        let mut bytes = zstd::bulk::decompress(&slpz[s.events..], s.events_size).unwrap();
        bytes[..4].copy_from_slice(&u32::MAX.to_be_bytes());
        let mut sizes = [None; 256];
        sizes[0x36] = Some(1);
        assert_eq!(
            unorder(&bytes, &sizes, &mut Vec::new()),
            Err(Error::Decompression)
        );
        assert_eq!(
            unorder(&[0, 0], &sizes, &mut Vec::new()),
            Err(Error::Decompression)
        );
    }

    #[test]
    fn short_replay_round_trips_through_slpz() {
        // Test short replays across a range of extra-event counts (including 0..32 bytes of
        // incompressible events) where `out.len()` lands just under `slp.len()` so
        // `Vec::with_capacity(slp.len())` alone lacks `zstd::compress_bound` spare capacity.
        for extra in 0..=8u8 {
            let mut raw = vec![EVENT_PAYLOADS, 7, GAME_START, 0, 4, 0x39, 0, 2];
            raw.extend_from_slice(&[GAME_START, 3, 14, 0, 0]);
            for k in 0..extra {
                raw.extend_from_slice(&[0x39, k.wrapping_mul(73) ^ 0x5A, k.wrapping_mul(137)]);
            }
            let mut slp = Vec::new();
            slp.extend_from_slice(&RAW_HEADER);
            slp.extend_from_slice(&(raw.len() as u32).to_be_bytes());
            slp.extend_from_slice(&raw);
            slp.extend_from_slice(b"U\x08metadata{}}");
            let compressed = compress(&slp).expect("short replay compresses");
            assert_eq!(decompress(&compressed).expect("decompresses"), slp);
        }
    }

    #[test]
    fn huge_events_size_is_rejected_without_oom() {
        let mut crafted = vec![0u8; HEADER + 10];
        // version = 0, sizes = 24..29, start = 29..31, meta = 31..31, events = 31, events_size = u32::MAX
        crafted[4..8].copy_from_slice(&24u32.to_be_bytes());
        crafted[8..12].copy_from_slice(&29u32.to_be_bytes());
        crafted[12..16].copy_from_slice(&31u32.to_be_bytes());
        crafted[16..20].copy_from_slice(&31u32.to_be_bytes());
        crafted[20..24].copy_from_slice(&u32::MAX.to_be_bytes());
        crafted[24..29].copy_from_slice(&[EVENT_PAYLOADS, 4, GAME_START, 0, 1]);
        crafted[29..31].copy_from_slice(&[GAME_START, 0]);
        assert_eq!(decompress(&crafted), Err(Error::Decompression));
        // Even below MAX_EVENTS_SIZE, a garbage payload fails without allocating events_size.
        crafted[20..24].copy_from_slice(&(200_000_000u32).to_be_bytes());
        assert_eq!(decompress(&crafted), Err(Error::Decompression));
    }

    #[test]
    fn malformed_fixed_section_boundaries_are_rejected() {
        // Empty `game_start` section must be rejected as InvalidSlpz even when offsets are ordered.
        let mut empty_start = vec![0u8; HEADER + 8];
        empty_start[4..8].copy_from_slice(&24u32.to_be_bytes());
        empty_start[8..12].copy_from_slice(&29u32.to_be_bytes());
        empty_start[12..16].copy_from_slice(&29u32.to_be_bytes());
        empty_start[16..20].copy_from_slice(&29u32.to_be_bytes());
        empty_start[20..24].copy_from_slice(&4u32.to_be_bytes());
        empty_start[24..29].copy_from_slice(&[EVENT_PAYLOADS, 4, GAME_START, 0, 1]);
        assert_eq!(decompress(&empty_start), Err(Error::InvalidSlpz));
        assert!(validate_fixed_sections(&empty_start[24..29], &empty_start[29..29]).is_none());

        // Trailing garbage inside `payload_sizes` section must also be rejected.
        let mut extra_sizes = vec![0u8; HEADER + 11];
        extra_sizes[4..8].copy_from_slice(&24u32.to_be_bytes());
        extra_sizes[8..12].copy_from_slice(&30u32.to_be_bytes());
        extra_sizes[12..16].copy_from_slice(&32u32.to_be_bytes());
        extra_sizes[16..20].copy_from_slice(&32u32.to_be_bytes());
        extra_sizes[20..24].copy_from_slice(&4u32.to_be_bytes());
        extra_sizes[24..30].copy_from_slice(&[EVENT_PAYLOADS, 4, GAME_START, 0, 1, 0x99]);
        extra_sizes[30..32].copy_from_slice(&[GAME_START, 0]);
        assert_eq!(decompress(&extra_sizes), Err(Error::InvalidSlpz));
    }

    #[test]
    fn slpz_prefix_distinguishes_partial_slpz_from_raw_slp_and_garbage() {
        assert!(!is_slpz_prefix(b""));
        assert!(!is_slpz_prefix(b"{U\x03raw"));
        assert!(!is_slpz_prefix(b"\x35\x04"));
        assert!(!is_slpz_prefix(b"not a slippi file"));
        // Split header (< 24 bytes): valid version & ordered offsets so far.
        assert!(is_slpz_prefix(b"\x00\x00"));
        assert!(is_slpz_prefix(b"\x00\x00\x00\x00"));
        assert!(is_slpz_prefix(b"\x00\x00\x00\x00\x00\x00\x00\x18"));
        // Reject impossible version or sizes < HEADER.
        assert!(!is_slpz_prefix(b"\x00\x00\x00\x09"));
        assert!(!is_slpz_prefix(b"\x00\x00\x00\x00\x00\x00\x00\x04"));
        // Complete 24-byte header whose body hasn't reached `events` yet.
        let mut head = [0u8; HEADER];
        head[4..8].copy_from_slice(&24u32.to_be_bytes());
        head[8..12].copy_from_slice(&40u32.to_be_bytes());
        head[12..16].copy_from_slice(&80u32.to_be_bytes());
        head[16..20].copy_from_slice(&120u32.to_be_bytes());
        head[20..24].copy_from_slice(&256u32.to_be_bytes());
        assert!(!is_slpz(&head));
        assert!(is_slpz_prefix(&head));
    }
}
