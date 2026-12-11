//! The settings panel's Recordings tab (Sarah, 2026-11-14): the Slippi replays (`.slp`, and
//! `.slpz` since milestone 7's task 14) in a folder and its subfolders, newest first or sorted
//! by any column, each with its date, players, stage and length as read cheaply from its game
//! start and metadata, a search over them (task 16), and the chosen one played from start to
//! finish, as `--replay` plays one. Melee is set aside meanwhile, paused as the panel leaves
//! it, and comes back where it was when the replay ends (`App::play_replay` in `main.rs`).
//!
//! A file is read on a thread of its own: the first few KB for its game start and its end for
//! its metadata, never the frames between. A `.slpz` keeps both uncompressed after its header
//! (`melee_slippi::slpz`), so it's read the same way, never decompressed. A row is read when
//! it shows; a search, or a sort by anything but the date, reads every row in the background
//! and keeps what it read in an index in the cache folder ([`index`]), so a folder is read in
//! full once. A file the cloud keeps (OneDrive's files on demand: a placeholder until it's
//! opened) is never read unless the player asks, by choosing its row or with Read all…, since
//! reading it downloads it.
//!
//! A replay melee-hd refuses to play for its game start alone (one recorded on a modified Melee:
//! `vs_match::retail_kinds`, the refusal's own rule) is marked on its row, and its Play does
//! nothing: the panel says why without trying a boot.

mod index;

use std::borrow::Cow;
use std::cmp::{Ordering, Reverse};
use std::collections::{BinaryHeap, HashSet, VecDeque};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use melee_sim::game::{roster, vs_match};

use crate::front::Action;
use index::{Index, Key};

/// How deep the listing looks into subfolders (Slippi Launcher's monthly folders are one down).
const DEPTH: usize = 3;
/// The most files listed.
const MOST: usize = 20_000;
/// How much of a file's start is read for its game start: the payload sizes and the game
/// start come first, well within it.
const HEAD: usize = 4096;
/// The most of a file's end read for its metadata.
const TAIL: u64 = 64 << 10;
/// The most of a `.slpz`'s payload sizes and game start read: theirs are a few hundred bytes.
const SLPZ_START: usize = 16 << 10;
/// The raw event stream's first event, the payload sizes, and the game start's command.
const PAYLOAD_SIZES: u8 = 0x35;
const GAME_START: u8 = 0x36;
/// The game start's game info block: its offset in the payload (after the version) and size.
const INFO_AT: usize = 4;
const INFO_SIZE: usize = 0x138;
/// A replay's first frame: playback runs from it to the metadata's `lastFrame`.
const FIRST_FRAME: i64 = -123;

/// What a replay's row says of its match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Summary {
    /// The players' characters, a computer player's with its level.
    pub players: String,
    pub stage: String,
    /// The metadata's `lastFrame`, which says how long it plays, when it's there.
    pub last_frame: Option<i64>,
    /// The players' names and connect codes in the metadata (Slippi Dolphin's `netplay` and
    /// `code`), which the search reads.
    pub names: Vec<String>,
    /// Why melee-hd can't play it, from its game start alone (`vs_match::retail_kinds`, as
    /// `Settings::from_replay` refuses it): none when it may play.
    pub refused: Option<String>,
}

impl Summary {
    /// How long it plays, `M:SS`, when the metadata says.
    pub fn length(&self) -> Option<String> {
        self.last_frame.map(|f| {
            let s = f.saturating_sub(FIRST_FRAME).saturating_add(1).max(0) / 60;
            format!("{}:{:02}", s / 60, s % 60)
        })
    }
}

/// A character's name by its `CharacterKind` (the roster has all 26).
fn character(kind: u8) -> String {
    roster::character_by_kind(kind).map_or_else(|| format!("character {kind}"), |c| c.name.into())
}

/// A stage's name by its `StKind`.
fn stage(kind: u16) -> String {
    roster::stage_by_kind(kind).map_or_else(|| format!("stage {kind}"), |s| s.name.into())
}

/// The start of the raw event stream in a file's first bytes, how long the stream is (when
/// trailing metadata follows it), and any leading `metadata` byte range inside `head`.
fn raw_of(head: &[u8]) -> Option<(usize, Option<u64>, Option<std::ops::Range<usize>>)> {
    if head.first() == Some(&PAYLOAD_SIZES) {
        return Some((0, None, None));
    }
    let bounds = melee_slippi::metadata::raw_bounds(head)?;
    Some((bounds.raw_offset, bounds.raw_len, bounds.leading_meta_range))
}

/// Bytes from the start of a raw Slippi event stream required to hold `EVENT_PAYLOADS` and the
/// full `GAME_START` payload, or `None` if `raw` does not yet contain the payload table.
fn raw_game_start_needed(raw: &[u8]) -> Option<usize> {
    if raw.first() != Some(&PAYLOAD_SIZES) || raw.len() < 2 {
        return None;
    }
    let n = usize::from(raw[1]);
    let table = raw.get(2..1 + n)?;
    let size = table
        .as_chunks::<3>()
        .0
        .iter()
        .find(|e| e[0] == GAME_START)
        .map(|e| usize::from(u16::from_be_bytes([e[1], e[2]])))?;
    Some(1 + n + 1 + size)
}

/// The summary from a replay's first bytes (`head`) and its metadata (`tail`, the bytes after
/// the event stream).
pub fn summarize(head: &[u8], tail: &[u8]) -> Result<Summary, String> {
    let not = || "not a Slippi replay".to_owned();
    let (at, len, leading_meta) = raw_of(head).ok_or_else(not)?;
    let raw_end = match len {
        Some(declared) => at
            .saturating_add(usize::try_from(declared).unwrap_or(usize::MAX))
            .min(head.len()),
        None => head.len(),
    };
    let raw = &head[at..raw_end];
    if raw.first() != Some(&PAYLOAD_SIZES) || raw.len() < 2 {
        return Err(not());
    }
    let n = usize::from(raw[1]);
    let table = raw.get(2..1 + n).ok_or_else(not)?;
    let size = (table.as_chunks::<3>().0.iter())
        .find(|e| e[0] == GAME_START)
        .map(|e| usize::from(u16::from_be_bytes([e[1], e[2]])))
        .ok_or_else(not)?;
    let start = 1 + n;
    if raw.get(start) != Some(&GAME_START) || size < INFO_AT + INFO_SIZE {
        return Err(not());
    }
    let payload = raw
        .get(start + 1..start + 1 + size)
        .ok_or_else(|| "its game start is cut short".to_owned())?;
    let mut info = [0u8; INFO_SIZE];
    info.copy_from_slice(&payload[INFO_AT..INFO_AT + INFO_SIZE]);
    let nametags = melee_slippi::Replay::game_start_nametags(payload);
    vs_match::normalize_replay_info(&mut info, &nametags);
    let refused = vs_match::retail_kinds(&vs_match::Settings::from_game_info(&info, 0).start)
        .err()
        .map(|e| e.to_string());
    let players: Vec<String> = (0..4)
        .filter_map(|i| {
            let p = &info[0x60 + 0x24 * i..];
            // The slot's kind: human, computer, demo or none (3).
            match p[1] {
                3 => None,
                1 => Some(format!("{} (CPU {})", character(p[0]), p[0xF])),
                _ => Some(character(p[0])),
            }
        })
        .collect();
    let meta = if !tail.is_empty() {
        tail
    } else if let Some(range) = leading_meta {
        &head[range]
    } else {
        tail
    };
    let mut names = strings_after(meta, b"U\x07netplay");
    for code in strings_after(meta, b"U\x04code") {
        if !names.contains(&code) {
            names.push(code);
        }
    }
    Ok(Summary {
        players: players.join(" vs "),
        stage: stage(u16::from_be_bytes([info[0xE], info[0xF]])),
        last_frame: last_frame(meta),
        names,
        refused,
    })
}

/// A UBJSON integer of any width at the start of `v`: its value and how many bytes it took.
fn ubjson_int(v: &[u8]) -> Option<(i64, usize)> {
    let be = |n: usize| -> Option<(i64, usize)> {
        let b = v.get(1..1 + n)?;
        let mut x = if b[0] & 0x80 != 0 { -1i64 } else { 0 };
        for &byte in b {
            x = x << 8 | i64::from(byte);
        }
        Some((x, 1 + n))
    };
    match v.first()? {
        b'i' => be(1),
        b'U' => v.get(1).map(|&b| (i64::from(b), 2)),
        b'I' => be(2),
        b'l' => be(4),
        b'L' => be(8),
        _ => None,
    }
}

/// The metadata's `lastFrame`, found by its key: an integer of any UBJSON width.
fn last_frame(meta: &[u8]) -> Option<i64> {
    const KEY: &[u8] = b"U\x09lastFrame";
    let at = meta.windows(KEY.len()).position(|w| w == KEY)? + KEY.len();
    ubjson_int(meta.get(at..)?).map(|(v, _)| v)
}

/// Bounds on metadata strings extracted per key so malformed UBJSON cannot amplify memory beyond
/// the 64 KiB tail read limit.
const MAX_META_STRINGS: usize = 16;
const MAX_META_STRING_BYTES: usize = 4096;

/// Every string the metadata keeps under `key` (each player's `names.netplay` or
/// `names.code`), in order, but empty ones and repeats. Advances past each extracted string value
/// so key-shaped bytes inside one value are never re-scanned.
fn strings_after(meta: &[u8], key: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let mut total_bytes = 0usize;
    let mut from = 0;
    while out.len() < MAX_META_STRINGS
        && let Some(p) = meta[from..].windows(key.len()).position(|w| w == key)
    {
        let at = from + p + key.len();
        from = at;
        if meta.get(at) != Some(&b'S') {
            continue;
        }
        let Some((len, n)) = meta.get(at + 1..).and_then(ubjson_int) else {
            continue;
        };
        let Ok(len) = usize::try_from(len) else {
            continue;
        };
        let Some(end) = at
            .checked_add(1)
            .and_then(|x| x.checked_add(n))
            .and_then(|x| x.checked_add(len))
        else {
            continue;
        };
        let Some(b) = meta.get(at + 1 + n..end) else {
            continue;
        };
        from = end;
        let s = String::from_utf8_lossy(b).trim().to_owned();
        if !s.is_empty() && !out.contains(&s) {
            if total_bytes.saturating_add(s.len()) > MAX_META_STRING_BYTES {
                break;
            }
            total_bytes += s.len();
            out.push(s);
        }
    }
    out
}

/// Maximum on-disk byte size accepted when opening a Slippi replay (`.slp` or `.slpz`) for
/// playback so a sparse or oversized file cannot exhaust memory before the parser's caps apply,
/// while still accommodating multi-hour 4-player uncompressed replays written by the player.
pub(crate) const MAX_REPLAY_BYTES: u64 = 512 << 20;

/// Why [`read_regular_capped`] failed.
pub(crate) enum ReadCappedError {
    Io(std::io::Error),
    NotRegular,
    TooLarge(u64),
}

impl std::fmt::Display for ReadCappedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReadCappedError::Io(e) => e.fmt(f),
            ReadCappedError::NotRegular => f.write_str("not a regular file"),
            ReadCappedError::TooLarge(max) => {
                write!(f, "file exceeds {} MiB limit", max >> 20)
            }
        }
    }
}

/// Opens `path` only if it is a regular file (never blocking on a Unix FIFO / named pipe).
pub(crate) fn open_regular(path: &Path) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NONBLOCK);
    }
    let file = opts.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    Ok(file)
}

/// Regular-file read result carrying both pre- and post-read handle metadata so callers can
/// bind OS file identity without a second open or a read/stat race.
pub(crate) struct StampedRead {
    pub(crate) bytes: Vec<u8>,
    pub(crate) file: std::fs::File,
    pub(crate) pre_meta: std::fs::Metadata,
    pub(crate) post_meta: std::fs::Metadata,
}

/// Why [`read_regular_capped_stamped`] failed, carrying boxed handle metadata where available so
/// callers never reopen a rejected FIFO or oversized file while keeping `Result` small on Unix.
pub(crate) enum ReadStampedError {
    Io(std::io::Error),
    NotRegular(Box<std::fs::Metadata>),
    TooLarge(std::fs::File, Box<std::fs::Metadata>, u64),
}

/// Reads a regular file up to `max_bytes` without blocking on FIFOs or unboundedly allocating on
/// huge/sparse files, returning pre- and post-read handle metadata alongside the opened handle.
pub(crate) fn read_regular_capped_stamped(
    path: &Path,
    max_bytes: u64,
) -> Result<StampedRead, ReadStampedError> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NONBLOCK);
    }
    let mut file = opts.open(path).map_err(ReadStampedError::Io)?;
    let pre_meta = file.metadata().map_err(ReadStampedError::Io)?;
    if !pre_meta.is_file() {
        return Err(ReadStampedError::NotRegular(Box::new(pre_meta)));
    }
    if pre_meta.len() > max_bytes {
        return Err(ReadStampedError::TooLarge(
            file,
            Box::new(pre_meta),
            max_bytes,
        ));
    }
    let mut out = Vec::with_capacity((pre_meta.len() as usize).min(4 << 20));
    file.by_ref()
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut out)
        .map_err(ReadStampedError::Io)?;
    if out.len() as u64 > max_bytes {
        let meta = file.metadata().unwrap_or(pre_meta);
        return Err(ReadStampedError::TooLarge(file, Box::new(meta), max_bytes));
    }
    let post_meta = file.metadata().map_err(ReadStampedError::Io)?;
    Ok(StampedRead {
        bytes: out,
        file,
        pre_meta,
        post_meta,
    })
}

/// Reads a regular file up to `max_bytes` without blocking on FIFOs or unboundedly allocating on
/// huge/sparse files.
pub(crate) fn read_regular_capped(path: &Path, max_bytes: u64) -> Result<Vec<u8>, ReadCappedError> {
    read_regular_capped_stamped(path, max_bytes)
        .map(|r| r.bytes)
        .map_err(|e| match e {
            ReadStampedError::Io(io) => ReadCappedError::Io(io),
            ReadStampedError::NotRegular(_) => ReadCappedError::NotRegular,
            ReadStampedError::TooLarge(_, _, max) => ReadCappedError::TooLarge(max),
        })
}

/// Reads a replay's summary from its file: its first bytes and its end.
pub fn read(path: &Path) -> Result<Summary, String> {
    read_from(open_regular(path).map_err(|e| e.to_string())?)
}

/// `n` bytes of `f` from `at`, fewer where it ends.
fn read_at(f: &mut (impl Read + Seek), at: u64, n: u64) -> std::io::Result<Vec<u8>> {
    f.seek(SeekFrom::Start(at))?;
    let mut out = Vec::new();
    f.take(n).read_to_end(&mut out)?;
    Ok(out)
}

/// [`read`] from a file's bytes, a `.slp`'s or a `.slpz`'s.
fn read_from(mut f: impl Read + Seek) -> Result<Summary, String> {
    let e = |e: std::io::Error| e.to_string();
    const MAX_HEADER_READ: u64 = 128 * 1024;
    let mut head = read_at(&mut f, 0, HEAD as u64).map_err(e)?;
    if let Some(s) = melee_slippi::slpz::sections(&head) {
        // The payload sizes and the game start, a bare event stream's first events, then the
        // metadata, as a `.slp` holds them. Also verify the compressed events section starts
        // before EOF so tail-truncated `.slpz` files are rejected consistently with `decompress`
        // (without an extra seek when `head` already reaches past `s.events`).
        if s.events >= head.len() {
            let size = f.seek(SeekFrom::End(0)).map_err(e)?;
            if size <= s.events as u64 {
                return Err("not a Slippi replay".to_owned());
            }
        }
        let start = s.metadata.start - s.payload_sizes.start;
        if start > SLPZ_START {
            return Err("not a Slippi replay".to_owned());
        }
        let raw = if s.metadata.start <= head.len() {
            Cow::Borrowed(&head[s.payload_sizes.start..s.metadata.start])
        } else {
            Cow::Owned(read_at(&mut f, s.payload_sizes.start as u64, start as u64).map_err(e)?)
        };
        let sizes_len = s.payload_sizes.len();
        if raw.len() < start
            || melee_slippi::slpz::validate_fixed_sections(&raw[..sizes_len], &raw[sizes_len..])
                .is_none()
        {
            return Err("not a Slippi replay".to_owned());
        }
        let meta_len = s.metadata.len().min(TAIL as usize);
        let meta_end = s.metadata.start.saturating_add(meta_len);
        if meta_end <= head.len() {
            return summarize(&raw, &head[s.metadata.start..meta_end]);
        }
        let tail = read_at(&mut f, s.metadata.start as u64, meta_len as u64).map_err(e)?;
        return summarize(&raw, &tail);
    }
    // If a UBJSON root has leading metadata (or other keys) pushing `raw` past `HEAD` (4 KiB),
    // perform a single bounded larger header read so playback and the Recordings browser agree
    // without penalizing ordinary `.slp` files or metadata-first replays whose Game Start already
    // fits in the initial 4 KiB read.
    let mut header_limit = HEAD;
    if head.first() == Some(&b'{') && head.len() == HEAD && raw_of(&head).is_none() {
        head = read_at(&mut f, 0, MAX_HEADER_READ).map_err(e)?;
        header_limit = MAX_HEADER_READ as usize;
    }
    let mut tail = Vec::new();
    if let Some((at, len, meta_range)) = raw_of(&head) {
        if meta_range.is_none()
            && let Some(len) = len
        {
            let end = (at as u64).saturating_add(len);
            let size = f.seek(SeekFrom::End(0)).map_err(e)?;
            if size > end {
                tail = read_at(&mut f, end, TAIL).map_err(e)?;
            }
        }
        let raw_cap = len.map_or(usize::MAX, |n| usize::try_from(n).unwrap_or(usize::MAX));
        let raw_end = at.saturating_add(raw_cap).min(head.len());
        let raw = &head[at..raw_end];
        let needed = raw_game_start_needed(raw);
        let fits = needed.is_some_and(|need| raw.len() >= need);
        let truncated_by_head =
            head.len() >= header_limit && raw_end == head.len() && raw.len() < raw_cap;
        if !fits && truncated_by_head {
            let cap_u64 = len.unwrap_or(MAX_HEADER_READ).min(MAX_HEADER_READ);
            let to_read =
                (needed.unwrap_or(HEAD).clamp(HEAD, MAX_HEADER_READ as usize) as u64).min(cap_u64);
            let mut raw_head = read_at(&mut f, at as u64, to_read).map_err(e)?;
            // If the payload-sizes table straddled the initial header read, `needed` was unknown
            // above; compute it now and extend once within `cap_u64` if Game Start is larger.
            if needed.is_none()
                && let Some(actual_need) = raw_game_start_needed(&raw_head)
                && actual_need > raw_head.len()
                && (raw_head.len() as u64) < cap_u64
            {
                raw_head =
                    read_at(&mut f, at as u64, (actual_need as u64).min(cap_u64)).map_err(e)?;
            }
            let meta = meta_range.map_or(&tail[..], |r| &head[r]);
            return summarize(&raw_head, meta);
        }
    }
    summarize(&head, &tail)
}

/// Active section inside the Match Stats card while a replay is playing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum StatsTab {
    #[default]
    Overall,
    Kills,
    Openings,
}

/// The replay viewer's controls under "Playing NAME." ([`crate::viewer`]): Pause or Play (which
/// closes the panel when `pause_on_settings` holds playback paused, or toggles live beside the
/// panel otherwise), Frame advance, Rewind (a frame back), the speed, and the seek bar with the
/// time and the frame. What was pressed.
fn viewer_controls(
    ui: &mut egui::Ui,
    v: &crate::front::ViewerView,
    stats_tab: &mut StatsTab,
) -> Option<crate::viewer::Control> {
    use crate::viewer::{Control, Speed, time_text};
    let mut out = None;
    ui.horizontal_wrapped(|ui| {
        let (label, c) = if v.paused {
            (crate::text::Text::Play.get(), Control::Play)
        } else {
            (crate::text::Text::Pause.get(), Control::Pause)
        };
        if ui.button(label).clicked() {
            out = Some(c);
        }
        if ui.button(crate::text::Text::FrameAdvance.get()).clicked() {
            out = Some(Control::Step);
        }
        if ui
            .button(crate::text::Text::Rewind.get())
            .on_hover_text(crate::text::Text::RewindHover.get())
            .clicked()
        {
            out = Some(Control::Back);
        }
        ui.label(crate::text::Text::Speed.get());
        egui::ComboBox::from_id_salt("replay-speed")
            .selected_text(v.speed.name())
            .show_ui(ui, |ui| {
                for s in Speed::ALL {
                    if ui.selectable_label(v.speed == s, s.name()).clicked() {
                        out = Some(Control::Speed(s));
                    }
                }
            });
    });
    let p = v.position;
    let mut tick = p.tick;
    let time_str = time_text(&p.at_tick(tick));
    let font = egui::TextStyle::Body.resolve(ui.style());
    let time_w = ui
        .painter()
        .layout_no_wrap(time_str.clone(), font, egui::Color32::WHITE)
        .size()
        .x;
    ui.horizontal(|ui| {
        let gap = ui.spacing().item_spacing.x;
        ui.spacing_mut().slider_width = (ui.available_width() - time_w - gap - 8.0).max(120.0);
        let slider = egui::Slider::new(&mut tick, 1..=p.end.max(1)).show_value(false);
        let resp = ui.add(slider);
        if resp.changed() {
            out = Some(Control::SeekTo(tick));
        }
        if let Some(stats) = &v.stats {
            let track = resp.rect;
            let painter = ui.painter();
            for loss in &stats.stock_losses {
                let x = track.left() + track.width() * p.frame_fraction(loss.frame);
                painter.rect_filled(
                    egui::Rect::from_min_max(
                        egui::pos2(x - 1.0, track.bottom() - 4.0),
                        egui::pos2(x + 1.0, track.bottom() + 1.0),
                    ),
                    0.5,
                    crate::viewer::port_color(loss.victim_port),
                );
            }
        }
        ui.label(time_str);
    });
    if let Some(stats) = &v.stats
        && let Some(seek) = match_stats_card(ui, stats, &p, stats_tab)
    {
        out = Some(seek);
    }
    out
}

/// Formats a [`melee_slippi::stats::EndMethod`] using localized [`crate::text::Text`] entries.
fn end_method_label(method: melee_slippi::stats::EndMethod, lras_port: Option<u8>) -> String {
    use crate::text::Text;
    use melee_slippi::stats::EndMethod;
    match method {
        EndMethod::Unresolved => Text::StatsEndUnresolved.get().to_owned(),
        EndMethod::Time => Text::StatsEndTime.get().to_owned(),
        EndMethod::Game => Text::StatsEndGame.get().to_owned(),
        EndMethod::Resolved => Text::StatsEndResolved.get().to_owned(),
        EndMethod::NoContest => match lras_port {
            Some(p) => Text::StatsEndNoContestLras.with(&[("port", &(p + 1))]),
            None => Text::StatsEndNoContest.get().to_owned(),
        },
        EndMethod::Unfinished => Text::StatsEndUnfinished.get().to_owned(),
        EndMethod::Unknown(code) => Text::StatsEndUnknown.with(&[("code", &code)]),
    }
}

/// Formats [`melee_slippi::stats::MatchRules`] into a readable, localized badge string.
fn match_rules_label(rules: melee_slippi::stats::MatchRules) -> String {
    use crate::text::Text;
    use melee_slippi::stats::MatchRules;
    match rules {
        MatchRules::Vanilla => Text::StatsRulesVanilla.get().to_owned(),
        MatchRules::Recognized {
            slippi_version,
            ucf,
            frozen_ps,
            player_codes,
            unrecognized_codes,
            pal,
        } => {
            let mut parts = Vec::new();
            match slippi_version {
                Some(v) => parts.push(Text::StatsRulesSlippi.with(&[("version", &v)])),
                None => parts.push(Text::StatsRulesCodes.get().to_owned()),
            }
            if let Some(u) = ucf {
                parts.push(Text::StatsRulesUcf.with(&[("ucf", &u)]));
            }
            if frozen_ps {
                parts.push(Text::StatsRulesFrozenPs.get().to_owned());
            }
            if player_codes {
                parts.push(Text::StatsRulesPlayerCodes.get().to_owned());
            }
            if unrecognized_codes {
                parts.push(Text::StatsRulesUnrecognizedCodes.get().to_owned());
            }
            if pal {
                parts.push(Text::StatsRulesPal.get().to_owned());
            }
            parts.join(" · ")
        }
        MatchRules::SlippiVersion {
            version,
            unrecognized_codes,
            pal,
        } => {
            let v = format!("{}.{}.{}", version[0], version[1], version[2]);
            let mut parts = vec![Text::StatsRulesSlippi.with(&[("version", &v)])];
            if unrecognized_codes {
                parts.push(Text::StatsRulesUnrecognizedCodes.get().to_owned());
            }
            if pal {
                parts.push(Text::StatsRulesPal.get().to_owned());
            }
            parts.join(" · ")
        }
    }
}

const STATS_GOLD: egui::Color32 = egui::Color32::from_rgb(245, 200, 66);
const STATS_CARD_BG: egui::Color32 = egui::Color32::from_rgba_premultiplied(16, 18, 22, 238);
const STATS_CARD_BORDER: egui::Color32 = egui::Color32::from_rgb(45, 50, 59);
const STATS_DIVIDER: egui::Color32 = egui::Color32::from_rgb(38, 43, 52);
const STATS_SECTION_RULE: egui::Color32 = egui::Color32::from_rgb(34, 39, 48);
const STATS_SECTION_TEXT: egui::Color32 = egui::Color32::from_rgb(141, 152, 171);
const STATS_TEXT_BRIGHT: egui::Color32 = egui::Color32::from_rgb(238, 241, 246);
const STATS_TEXT_LABEL: egui::Color32 = egui::Color32::from_rgb(199, 205, 216);
const STATS_TEXT_VALUE: egui::Color32 = egui::Color32::from_rgb(214, 219, 227);
const STATS_TEXT_MUTED: egui::Color32 = egui::Color32::from_rgb(150, 160, 176);
const STATS_SUBTITLE: egui::Color32 = egui::Color32::from_rgb(143, 152, 168);
const STATS_STRIPE_BG: egui::Color32 = egui::Color32::from_rgba_premultiplied(8, 8, 8, 8);
const DAMAGE_HIGH: egui::Color32 = egui::Color32::from_rgb(240, 110, 110);
const DAMAGE_MED: egui::Color32 = egui::Color32::from_rgb(245, 190, 75);
const DAMAGE_LOW: egui::Color32 = egui::Color32::from_rgb(130, 215, 140);

#[derive(Clone, Copy)]
enum Better {
    Higher,
    Lower,
}

fn format_frame_time(frame: i32, first_frame: i32) -> String {
    let secs = (i64::from(frame) - i64::from(first_frame)).max(0) / 60;
    format!("{}:{:02}", secs / 60, secs % 60)
}

fn player_header_label(ps: &melee_slippi::stats::PlayerStats) -> String {
    use crate::text::Text;
    let mut name = character(ps.character_kind);
    if !ps.display_name.is_empty() {
        name.push_str(&format!(" ({})", ps.display_name));
    } else if let Some(lvl) = ps.cpu_level {
        let cpu = Text::StatsCpuLevel.with(&[("level", &lvl)]);
        name.push_str(&format!(" ({cpu})"));
    }
    name
}

fn player_subtitle(ps: &melee_slippi::stats::PlayerStats) -> Option<String> {
    use crate::text::Text;
    if !ps.display_name.is_empty() {
        Some(ps.display_name.clone())
    } else {
        ps.cpu_level
            .map(|lvl| Text::StatsCpuLevel.with(&[("level", &lvl)]))
    }
}

fn render_player_badge(ui: &mut egui::Ui, ps: &melee_slippi::stats::PlayerStats) {
    let color = crate::viewer::port_color(ps.port);
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new(format!("P{}", ps.port + 1))
                .color(color)
                .strong(),
        );
        ui.strong(player_header_label(ps));
    });
}

fn table_header_cell(ui: &mut egui::Ui, width: f32, text: &str) {
    let row_h = ui.text_style_height(&egui::TextStyle::Body);
    ui.allocate_ui_with_layout(
        egui::vec2(width, row_h),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_width(width);
            ui.set_max_width(width);
            ui.add(
                egui::Label::new(egui::RichText::new(text).color(STATS_SECTION_TEXT).strong())
                    .truncate(),
            );
        },
    );
}

fn two_player_winners(a: Option<f64>, b: Option<f64>, better: Better) -> [bool; 2] {
    match (a, b) {
        (Some(x), Some(y)) => {
            if (x - y).abs() <= 1e-6 {
                [false, false]
            } else {
                match better {
                    Better::Higher => [x > y, y > x],
                    Better::Lower => [x < y, y < x],
                }
            }
        }
        (Some(_), None) => [true, false],
        (None, Some(_)) => [false, true],
        (None, None) => [false, false],
    }
}

fn clickable_cell(ui: &mut egui::Ui, text: egui::RichText, hover: &str) -> egui::Response {
    let resp = ui
        .add(egui::Label::new(text).sense(egui::Sense::click()))
        .on_hover_text(hover);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

/// Complete 3-section Match Stats card (`Overall`, `Kills`, `Openings & Conversions`) shown
/// inside the Replays tab while a replay is active.
fn match_stats_card(
    ui: &mut egui::Ui,
    stats: &melee_slippi::stats::MatchStats,
    pos: &crate::viewer::Position,
    stats_tab: &mut StatsTab,
) -> Option<crate::viewer::Control> {
    use crate::text::Text;
    let mut seek = None;
    let outer_w = ui.available_width();
    ui.add_space(6.0);
    egui::Frame::group(ui.style())
        .fill(STATS_CARD_BG)
        .stroke(egui::Stroke::new(1.0, STATS_CARD_BORDER))
        .inner_margin(egui::Margin::same(12))
        .corner_radius(6.0)
        .show(ui, |ui| {
            let inner_w = (outer_w - 26.0).max(160.0);
            ui.set_width(inner_w);
            ui.set_max_width(inner_w);
            ui.horizontal_wrapped(|ui| {
                ui.strong(stage(stats.stage_kind));
                ui.weak("·");
                ui.label(stats.duration_text());
                ui.weak("·");
                ui.label(end_method_label(stats.end_method, stats.lras_initiator));
                ui.weak("·");
                ui.weak(match_rules_label(stats.rules));
            });
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                for (tab, label) in [
                    (StatsTab::Overall, Text::StatsTabOverall),
                    (StatsTab::Kills, Text::StatsTabKills),
                    (StatsTab::Openings, Text::StatsTabOpenings),
                ] {
                    ui.selectable_value(stats_tab, tab, label.get());
                }
            });
            ui.separator();
            match *stats_tab {
                StatsTab::Overall => {
                    egui::ScrollArea::horizontal()
                        .id_salt("match-stats-overall-hscroll")
                        .max_width(inner_w)
                        .auto_shrink([false, true])
                        .show(ui, |ui| stats_overall_view(ui, stats, inner_w));
                }
                StatsTab::Kills => seek = stats_kills_view(ui, stats, pos, inner_w),
                StatsTab::Openings => seek = stats_openings_view(ui, stats, pos, inner_w),
            }
        });
    seek
}

struct OverallTable<'a> {
    ui: &'a mut egui::Ui,
    total_w: f32,
    pad_x: f32,
    label_w: f32,
    col_gap: f32,
    player_w: f32,
    is_singles: bool,
    compact: bool,
    first_section: bool,
    section_row: usize,
}

impl<'a> OverallTable<'a> {
    fn col_right(&self, i: usize, left: f32) -> f32 {
        left + self.pad_x
            + self.label_w
            + self.col_gap * (i + 1) as f32
            + self.player_w * (i + 1) as f32
    }

    fn render_headers(&mut self, players: &[melee_slippi::stats::PlayerStats]) {
        let body_font = egui::TextStyle::Body.resolve(self.ui.style());
        let sub_font = egui::TextStyle::Small.resolve(self.ui.style());
        let hdr_font = if self.compact {
            egui::FontId::proportional((body_font.size - 1.0).max(11.0))
        } else {
            body_font
        };

        let mut prepared = Vec::with_capacity(players.len());
        let mut max_l1_h = 0.0_f32;
        let mut max_l2_h = 0.0_f32;
        for ps in players {
            let color = crate::viewer::port_color(ps.port);
            let full = format!("P{} {}", ps.port + 1, player_header_label(ps));
            let mut l1_job = egui::text::LayoutJob::default();
            l1_job.append(
                &format!("P{} ", ps.port + 1),
                0.0,
                egui::TextFormat::simple(hdr_font.clone(), color),
            );
            l1_job.append(
                &character(ps.character_kind),
                0.0,
                egui::TextFormat::simple(hdr_font.clone(), STATS_TEXT_BRIGHT),
            );
            l1_job.wrap = egui::text::TextWrapping::truncate_at_width(self.player_w);
            let l1 = self.ui.painter().layout_job(l1_job);
            max_l1_h = max_l1_h.max(l1.size().y);

            let l2 = player_subtitle(ps).map(|sub| {
                let mut l2_job = egui::text::LayoutJob::single_section(
                    sub,
                    egui::TextFormat::simple(sub_font.clone(), STATS_SUBTITLE),
                );
                l2_job.wrap = egui::text::TextWrapping::truncate_at_width(self.player_w);
                let g = self.ui.painter().layout_job(l2_job);
                max_l2_h = max_l2_h.max(g.size().y);
                g
            });
            prepared.push((ps.port, full, l1, l2));
        }

        let header_h = max_l1_h + if max_l2_h > 0.0 { 2.0 + max_l2_h } else { 0.0 } + 8.0;
        let (rect, _) = self
            .ui
            .allocate_exact_size(egui::vec2(self.total_w, header_h), egui::Sense::hover());

        for (i, (port, full, l1, l2)) in prepared.into_iter().enumerate() {
            let right = self.col_right(i, rect.left());
            let left = right - self.player_w;
            let l1_pos = egui::pos2(
                right - l1.size().x,
                rect.top() + (max_l1_h - l1.size().y) * 0.5,
            );
            self.ui.painter().galley(l1_pos, l1, STATS_TEXT_BRIGHT);
            if let Some(l2) = l2 {
                let l2_pos = egui::pos2(right - l2.size().x, rect.top() + max_l1_h + 2.0);
                self.ui.painter().galley(l2_pos, l2, STATS_SUBTITLE);
            }
            let col_rect = egui::Rect::from_min_max(
                egui::pos2(left, rect.top()),
                egui::pos2(right, rect.bottom()),
            );
            self.ui
                .interact(
                    col_rect,
                    self.ui.make_persistent_id(("stats-overall-hdr", port)),
                    egui::Sense::hover(),
                )
                .on_hover_text(full);
        }

        self.ui.painter().line_segment(
            [
                egui::pos2(rect.left(), rect.bottom()),
                egui::pos2(rect.right(), rect.bottom()),
            ],
            egui::Stroke::new(1.0, STATS_DIVIDER),
        );
    }

    fn section(&mut self, title: crate::text::Text) {
        self.ui
            .add_space(if self.first_section { 8.0 } else { 12.0 });
        self.first_section = false;
        self.section_row = 0;

        let font = egui::FontId::proportional(11.0);
        let job = egui::text::LayoutJob::single_section(
            title.get().to_uppercase(),
            egui::TextFormat::simple(font, STATS_SECTION_TEXT),
        );
        let galley = self.ui.painter().layout_job(job);
        let row_h = galley.size().y + 4.0;
        let (rect, _) = self
            .ui
            .allocate_exact_size(egui::vec2(self.total_w, row_h), egui::Sense::hover());

        let text_x = rect.left() + self.pad_x;
        let text_y = rect.center().y - galley.size().y * 0.5;
        let rule_start = text_x + galley.size().x + 8.0;
        let rule_end = rect.right() - self.pad_x;
        self.ui
            .painter()
            .galley(egui::pos2(text_x, text_y), galley, STATS_SECTION_TEXT);
        if rule_start < rule_end {
            self.ui.painter().line_segment(
                [
                    egui::pos2(rule_start, rect.center().y),
                    egui::pos2(rule_end, rect.center().y),
                ],
                egui::Stroke::new(1.0, STATS_SECTION_RULE),
            );
        }
        self.ui.add_space(2.0);
    }

    fn row(
        &mut self,
        label: crate::text::Text,
        values: &[String],
        scores: &[Option<f64>],
        better: Option<Better>,
    ) {
        let body_font = egui::TextStyle::Body.resolve(self.ui.style());
        let val_font = if self.compact {
            egui::FontId::proportional((body_font.size - 1.5).max(11.0))
        } else {
            body_font.clone()
        };

        let mut label_job = egui::text::LayoutJob::single_section(
            label.get().to_owned(),
            egui::TextFormat::simple(body_font, STATS_TEXT_LABEL),
        );
        label_job.wrap.max_width = (self.label_w - 4.0).max(40.0);
        let label_galley = self.ui.painter().layout_job(label_job);

        let winners = match (self.is_singles, better) {
            (true, Some(b)) => two_player_winners(scores[0], scores[1], b),
            _ => [false, false],
        };
        let any_winner = winners[0] || winners[1];

        let mut val_galleys = Vec::with_capacity(values.len());
        let mut max_val_h = 0.0_f32;
        for (i, val) in values.iter().enumerate() {
            let color = if i < 2 && winners[i] {
                STATS_GOLD
            } else if any_winner {
                STATS_TEXT_MUTED
            } else {
                STATS_TEXT_VALUE
            };
            let mut val_job = egui::text::LayoutJob::single_section(
                val.clone(),
                egui::TextFormat::simple(val_font.clone(), color),
            );
            val_job.wrap = egui::text::TextWrapping::truncate_at_width(self.player_w);
            let g = self.ui.painter().layout_job(val_job);
            max_val_h = max_val_h.max(g.size().y);
            val_galleys.push((color, val, g));
        }

        let row_h = label_galley.size().y.max(max_val_h) + 10.0;
        let (rect, _) = self
            .ui
            .allocate_exact_size(egui::vec2(self.total_w, row_h), egui::Sense::hover());

        if self.section_row % 2 == 1 {
            self.ui.painter().rect_filled(rect, 3.0, STATS_STRIPE_BG);
        }
        self.section_row += 1;

        let label_pos = egui::pos2(
            rect.left() + self.pad_x,
            rect.center().y - label_galley.size().y * 0.5,
        );
        self.ui
            .painter()
            .galley(label_pos, label_galley, STATS_TEXT_LABEL);

        for (i, (color, val, galley)) in val_galleys.into_iter().enumerate() {
            let right = self.col_right(i, rect.left());
            let left = right - self.player_w;
            let elided = galley.elided;
            let pos = egui::pos2(
                right - galley.size().x,
                rect.center().y - galley.size().y * 0.5,
            );
            self.ui.painter().galley(pos, galley, color);
            if elided {
                let cell_rect = egui::Rect::from_min_max(
                    egui::pos2(left, rect.top()),
                    egui::pos2(right, rect.bottom()),
                );
                self.ui
                    .interact(
                        cell_rect,
                        self.ui
                            .make_persistent_id(("stats-overall-val", label as usize, i)),
                        egui::Sense::hover(),
                    )
                    .on_hover_text(val);
            }
        }
    }
}

fn stats_overall_view(ui: &mut egui::Ui, stats: &melee_slippi::stats::MatchStats, inner_w: f32) {
    use crate::text::Text;
    if stats.players.is_empty() {
        return;
    }
    let n = stats.players.len();
    let is_singles = n == 2;
    let compact = n > 2;
    let pad_x = 8.0_f32;
    let col_gap = if compact { 6.0 } else { 12.0 };
    let label_w = if compact {
        152.0_f32.min(inner_w * 0.34)
    } else {
        248.0_f32.min(inner_w * 0.48)
    };
    let remaining = (inner_w - 2.0 * pad_x - label_w - col_gap * n as f32).max(0.0);
    let player_w = (remaining / n as f32).max(if compact { 72.0 } else { 96.0 });
    let total_w = 2.0 * pad_x + label_w + col_gap * n as f32 + player_w * n as f32;

    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        let mut table = OverallTable {
            ui,
            total_w,
            pad_x,
            label_w,
            col_gap,
            player_w,
            is_singles,
            compact,
            first_section: true,
            section_row: 0,
        };
        table.render_headers(&stats.players);

        // Offense.
        table.section(Text::StatsGroupOffense);
        let kills_s: Vec<String> = stats.players.iter().map(|p| p.kills.to_string()).collect();
        let kills_v: Vec<Option<f64>> = stats
            .players
            .iter()
            .map(|p| Some(f64::from(p.kills)))
            .collect();
        table.row(
            Text::StatsRowKills,
            &kills_s,
            &kills_v,
            Some(Better::Higher),
        );

        let dmg_s: Vec<String> = stats
            .players
            .iter()
            .map(|p| format!("{:.1}", p.damage_done))
            .collect();
        let dmg_v: Vec<Option<f64>> = stats.players.iter().map(|p| Some(p.damage_done)).collect();
        table.row(
            Text::StatsRowDamageDone,
            &dmg_s,
            &dmg_v,
            Some(Better::Higher),
        );

        let ocr_s: Vec<String> = stats
            .players
            .iter()
            .map(|p| {
                if !is_singles {
                    return "—".to_owned();
                }
                let r = p.opening_conversion_rate;
                match r.percent() {
                    Some(pct) => format!("{pct:.1}% ({}/{})", r.count, r.total),
                    None => "—".to_owned(),
                }
            })
            .collect();
        let ocr_v: Vec<Option<f64>> = stats
            .players
            .iter()
            .map(|p| {
                is_singles
                    .then(|| p.opening_conversion_rate.ratio())
                    .flatten()
            })
            .collect();
        table.row(
            Text::StatsRowConversionRate,
            &ocr_s,
            &ocr_v,
            Some(Better::Higher),
        );

        let opk_s: Vec<String> = stats
            .players
            .iter()
            .map(|p| {
                if !is_singles {
                    return "—".to_owned();
                }
                p.openings_per_kill
                    .map_or_else(|| "—".to_owned(), |v| format!("{v:.1}"))
            })
            .collect();
        let opk_v: Vec<Option<f64>> = stats
            .players
            .iter()
            .map(|p| {
                if is_singles {
                    p.openings_per_kill
                } else {
                    None
                }
            })
            .collect();
        table.row(
            Text::StatsRowOpeningsPerKill,
            &opk_s,
            &opk_v,
            Some(Better::Lower),
        );

        let dpo_s: Vec<String> = stats
            .players
            .iter()
            .map(|p| {
                if !is_singles {
                    return "—".to_owned();
                }
                p.damage_per_opening
                    .map_or_else(|| "—".to_owned(), |v| format!("{v:.1}"))
            })
            .collect();
        let dpo_v: Vec<Option<f64>> = stats
            .players
            .iter()
            .map(|p| {
                if is_singles {
                    p.damage_per_opening
                } else {
                    None
                }
            })
            .collect();
        table.row(
            Text::StatsRowDamagePerOpening,
            &dpo_s,
            &dpo_v,
            Some(Better::Higher),
        );

        // Defense.
        table.section(Text::StatsGroupDefense);
        let def_s: Vec<String> = stats
            .players
            .iter()
            .map(|p| {
                if compact {
                    format!(
                        "{}/{}/{}",
                        p.actions.roll_count, p.actions.air_dodge_count, p.actions.spot_dodge_count
                    )
                } else {
                    format!(
                        "{} / {} / {}",
                        p.actions.roll_count, p.actions.air_dodge_count, p.actions.spot_dodge_count
                    )
                }
            })
            .collect();
        let none_v = vec![None; stats.players.len()];
        table.row(Text::StatsRowDefenseActions, &def_s, &none_v, None);

        // Neutral.
        table.section(Text::StatsGroupNeutral);
        let format_opening_ratio = |r: melee_slippi::stats::CountRatio| -> String {
            if !is_singles {
                return "—".to_owned();
            }
            let pct = r.percent().unwrap_or(0.0);
            format!("{} ({pct:.0}%)", r.count)
        };
        let opening_score = |r: melee_slippi::stats::CountRatio| -> Option<f64> {
            (is_singles && r.total > 0).then(|| f64::from(r.count))
        };

        let nw_s: Vec<String> = stats
            .players
            .iter()
            .map(|p| format_opening_ratio(p.neutral_wins))
            .collect();
        let nw_v: Vec<Option<f64>> = stats
            .players
            .iter()
            .map(|p| opening_score(p.neutral_wins))
            .collect();
        table.row(
            Text::StatsRowNeutralWins,
            &nw_s,
            &nw_v,
            Some(Better::Higher),
        );

        let ch_s: Vec<String> = stats
            .players
            .iter()
            .map(|p| format_opening_ratio(p.counter_hits))
            .collect();
        let ch_v: Vec<Option<f64>> = stats
            .players
            .iter()
            .map(|p| opening_score(p.counter_hits))
            .collect();
        table.row(
            Text::StatsRowCounterHits,
            &ch_s,
            &ch_v,
            Some(Better::Higher),
        );

        let bt_s: Vec<String> = stats
            .players
            .iter()
            .map(|p| format_opening_ratio(p.beneficial_trades))
            .collect();
        let bt_v: Vec<Option<f64>> = stats
            .players
            .iter()
            .map(|p| opening_score(p.beneficial_trades))
            .collect();
        table.row(
            Text::StatsRowBeneficialTrades,
            &bt_s,
            &bt_v,
            Some(Better::Higher),
        );

        let na_s: Vec<String> = stats
            .players
            .iter()
            .map(|p| {
                if compact {
                    format!(
                        "{}/{}/{}/{}",
                        p.actions.wavedash_count,
                        p.actions.waveland_count,
                        p.actions.dash_dance_count,
                        p.actions.ledgegrab_count
                    )
                } else {
                    format!(
                        "{} / {} / {} / {}",
                        p.actions.wavedash_count,
                        p.actions.waveland_count,
                        p.actions.dash_dance_count,
                        p.actions.ledgegrab_count
                    )
                }
            })
            .collect();
        table.row(Text::StatsRowNeutralActions, &na_s, &none_v, None);

        // General.
        table.section(Text::StatsGroupGeneral);
        let ipm_s: Vec<String> = stats
            .players
            .iter()
            .map(|p| format!("{:.1}", p.inputs_per_minute))
            .collect();
        let ipm_v: Vec<Option<f64>> = stats
            .players
            .iter()
            .map(|p| Some(p.inputs_per_minute))
            .collect();
        table.row(Text::StatsRowIpm, &ipm_s, &ipm_v, Some(Better::Higher));

        let dipm_s: Vec<String> = stats
            .players
            .iter()
            .map(|p| format!("{:.1}", p.digital_inputs_per_minute))
            .collect();
        let dipm_v: Vec<Option<f64>> = stats
            .players
            .iter()
            .map(|p| Some(p.digital_inputs_per_minute))
            .collect();
        table.row(
            Text::StatsRowDigitalIpm,
            &dipm_s,
            &dipm_v,
            Some(Better::Higher),
        );

        let lc_s: Vec<String> = stats
            .players
            .iter()
            .map(|p| {
                let total = p.actions.l_cancel_success + p.actions.l_cancel_fail;
                match p.l_cancel_rate() {
                    Some(rate) => {
                        format!("{rate:.0}% ({}/{total})", p.actions.l_cancel_success)
                    }
                    None => "—".to_owned(),
                }
            })
            .collect();
        let lc_v: Vec<Option<f64>> = stats.players.iter().map(|p| p.l_cancel_rate()).collect();
        table.row(Text::StatsRowLCancel, &lc_s, &lc_v, Some(Better::Higher));
    });
}

fn stats_kills_view(
    ui: &mut egui::Ui,
    stats: &melee_slippi::stats::MatchStats,
    pos: &crate::viewer::Position,
    max_width: f32,
) -> Option<crate::viewer::Control> {
    let mut seek = None;
    let side_by_side = stats.players.len() == 2 && max_width >= 660.0;
    egui::ScrollArea::both()
        .id_salt("match-stats-kills-scroll")
        .max_width(max_width)
        .max_height(300.0)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            let table_w = (max_width - 14.0).max(260.0);
            if side_by_side {
                ui.columns(2, |cols| {
                    for (idx, ps) in stats.players.iter().enumerate() {
                        let col_w = cols[idx].available_width();
                        if let Some(c) =
                            stats_kills_player_table(&mut cols[idx], stats, ps, pos, col_w)
                        {
                            seek = Some(c);
                        }
                    }
                });
            } else {
                for (idx, ps) in stats.players.iter().enumerate() {
                    if idx > 0 {
                        ui.add_space(8.0);
                    }
                    if let Some(c) = stats_kills_player_table(ui, stats, ps, pos, table_w) {
                        seek = Some(c);
                    }
                }
            }
        });
    seek
}

fn stats_kills_player_table(
    ui: &mut egui::Ui,
    stats: &melee_slippi::stats::MatchStats,
    ps: &melee_slippi::stats::PlayerStats,
    pos: &crate::viewer::Position,
    table_w: f32,
) -> Option<crate::viewer::Control> {
    use crate::text::Text;
    const LEAD_IN_FRAMES: i32 = 180;
    let is_singles = stats.players.len() == 2;
    let mut seek = None;

    render_player_badge(ui, ps);
    let mut rows: Vec<&melee_slippi::stats::Stock> = stats
        .stocks
        .iter()
        .filter(|s| {
            s.end_frame.is_some()
                && if is_singles {
                    s.victim_port != ps.port
                } else {
                    s.killer_port == Some(ps.port)
                }
        })
        .collect();
    rows.sort_by_key(|s| s.end_frame.unwrap_or(i32::MAX));

    if rows.is_empty() {
        ui.weak(Text::StatsNoKills.get());
        return None;
    }

    let col_gap = 8.0;
    let usable = (table_w - col_gap * 4.0).max(260.0);
    let col_widths = [
        usable * 0.13,
        usable * 0.13,
        usable * 0.36,
        usable * 0.20,
        usable * 0.18,
    ];
    egui::Grid::new(("match-stats-kills-grid", ps.port))
        .num_columns(5)
        .min_col_width(0.0)
        .spacing([col_gap, 4.0])
        .striped(true)
        .show(ui, |ui| {
            for (w, h) in col_widths.into_iter().zip([
                Text::StatsColStart,
                Text::StatsColEnd,
                Text::StatsColKillMove,
                Text::StatsColDirection,
                Text::StatsColPercent,
            ]) {
                table_header_cell(ui, w, h.get());
            }
            ui.end_row();

            for s in rows {
                let end_frame = s.end_frame.expect("ended stock");
                let start_ts = format_frame_time(s.start_frame, stats.first_frame);
                let end_ts = format_frame_time(end_frame, stats.first_frame);
                let move_label = if s.self_destruct {
                    Text::StatsSelfDestruct.get()
                } else {
                    s.kill_move_id
                        .and_then(melee_slippi::stats::move_name)
                        .unwrap_or("—")
                };
                let pct_label = format!("{:.0}%", s.end_percent.unwrap_or(s.current_percent));
                let hover = Text::StatsKillSeekHover.with(&[("frame", &end_frame)]);

                let mut clicked = false;
                clicked |=
                    clickable_cell(ui, egui::RichText::new(start_ts).monospace(), &hover).clicked();
                clicked |=
                    clickable_cell(ui, egui::RichText::new(end_ts).monospace(), &hover).clicked();
                let move_rich = if s.self_destruct {
                    egui::RichText::new(move_label).weak()
                } else {
                    egui::RichText::new(move_label)
                };
                clicked |= clickable_cell(ui, move_rich, &hover).clicked();
                if let Some(dir) = s.kill_direction {
                    let arrow_dir = match dir {
                        melee_slippi::stats::KillDirection::Up => crate::viewer::ArrowDir::Up,
                        melee_slippi::stats::KillDirection::Down => crate::viewer::ArrowDir::Down,
                        melee_slippi::stats::KillDirection::Left => crate::viewer::ArrowDir::Left,
                        melee_slippi::stats::KillDirection::Right => crate::viewer::ArrowDir::Right,
                    };
                    let (rect, resp) =
                        ui.allocate_exact_size(egui::vec2(16.0, 16.0), egui::Sense::click());
                    let resp = resp.on_hover_text(&hover);
                    if resp.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    crate::viewer::paint_arrow_in(
                        ui.painter(),
                        rect.center(),
                        4.5,
                        arrow_dir,
                        ui.visuals().text_color(),
                    );
                    clicked |= resp.clicked();
                } else {
                    clicked |= clickable_cell(ui, egui::RichText::new("—"), &hover).clicked();
                }
                clicked |= clickable_cell(ui, egui::RichText::new(pct_label), &hover).clicked();
                ui.end_row();

                if clicked {
                    let target = end_frame.saturating_sub(LEAD_IN_FRAMES);
                    seek = Some(crate::viewer::Control::SeekTo(pos.tick_of_frame(target)));
                }
            }
        });
    seek
}

fn stats_openings_view(
    ui: &mut egui::Ui,
    stats: &melee_slippi::stats::MatchStats,
    pos: &crate::viewer::Position,
    max_width: f32,
) -> Option<crate::viewer::Control> {
    use crate::text::Text;
    if stats.players.len() != 2 {
        ui.weak(Text::StatsSinglesOnly.get());
        return None;
    }
    let mut seek = None;
    egui::ScrollArea::both()
        .id_salt("match-stats-openings-scroll")
        .max_width(max_width)
        .max_height(320.0)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            let table_w = (max_width - 14.0).max(260.0);
            for (idx, ps) in stats.players.iter().enumerate() {
                if idx > 0 {
                    ui.add_space(10.0);
                }
                if let Some(c) = stats_openings_player_table(ui, stats, ps, pos, table_w) {
                    seek = Some(c);
                }
            }
        });
    seek
}

fn stats_openings_player_table(
    ui: &mut egui::Ui,
    stats: &melee_slippi::stats::MatchStats,
    ps: &melee_slippi::stats::PlayerStats,
    pos: &crate::viewer::Position,
    table_w: f32,
) -> Option<crate::viewer::Control> {
    use crate::text::Text;
    use melee_slippi::stats::OpeningType;
    const OPENING_LEAD_IN_FRAMES: i32 = 60;
    let mut seek = None;

    render_player_badge(ui, ps);
    let convs: Vec<&melee_slippi::stats::Conversion> = stats
        .conversions
        .iter()
        .filter(|c| c.attacker_port == ps.port)
        .collect();

    if convs.is_empty() {
        ui.weak(Text::StatsNoOpenings.get());
        return None;
    }

    let col_gap = 8.0;
    let usable = (table_w - col_gap * 4.0).max(260.0);
    let col_widths = [
        usable * 0.13,
        usable * 0.13,
        usable * 0.31,
        usable * 0.14,
        usable * 0.29,
    ];
    egui::Grid::new(("match-stats-openings-grid", ps.port))
        .num_columns(5)
        .min_col_width(0.0)
        .spacing([col_gap, 4.0])
        .striped(true)
        .show(ui, |ui| {
            for (w, h) in col_widths.into_iter().zip([
                Text::StatsColStart,
                Text::StatsColEnd,
                Text::StatsColDamage,
                Text::StatsColMoves,
                Text::StatsColOpening,
            ]) {
                table_header_cell(ui, w, h.get());
            }
            ui.end_row();

            for c in convs {
                let start_ts = format_frame_time(c.start_frame, stats.first_frame);
                let end_ts = c.end_frame.map_or_else(
                    || "—".to_owned(),
                    |ef| format_frame_time(ef, stats.first_frame),
                );
                let dmg = c.damage();
                let dmg_label = format!(
                    "{dmg:.1}% ({:.0}%\u{2013}{:.0}%)",
                    c.start_percent,
                    c.final_percent()
                );
                let dmg_rich = if dmg >= 60.0 {
                    egui::RichText::new(dmg_label).color(DAMAGE_HIGH).strong()
                } else if dmg >= 30.0 {
                    egui::RichText::new(dmg_label).color(DAMAGE_MED)
                } else if dmg >= 15.0 {
                    egui::RichText::new(dmg_label).color(DAMAGE_LOW)
                } else {
                    egui::RichText::new(dmg_label)
                };
                let moves_label = c.moves.len().to_string();
                let opening_label = match c.opening_type {
                    OpeningType::NeutralWin => Text::StatsOpeningNeutral.get(),
                    OpeningType::CounterHit => Text::StatsOpeningCounterHit.get(),
                    OpeningType::Trade => Text::StatsOpeningTrade.get(),
                    OpeningType::Unknown => Text::StatsOpeningUnknown.get(),
                };
                let base_hover = Text::StatsOpeningSeekHover.with(&[("frame", &c.start_frame)]);
                let moves_hover = if c.moves.is_empty() {
                    base_hover.clone()
                } else {
                    let seq: Vec<&str> = c
                        .moves
                        .iter()
                        .map(|m| melee_slippi::stats::move_name(m.move_id).unwrap_or("?"))
                        .collect();
                    format!("{}\n{base_hover}", seq.join(" -> "))
                };

                let mut clicked = false;
                clicked |=
                    clickable_cell(ui, egui::RichText::new(start_ts).monospace(), &base_hover)
                        .clicked();
                clicked |= clickable_cell(ui, egui::RichText::new(end_ts).monospace(), &base_hover)
                    .clicked();
                clicked |= clickable_cell(ui, dmg_rich, &base_hover).clicked();
                clicked |=
                    clickable_cell(ui, egui::RichText::new(moves_label), &moves_hover).clicked();
                clicked |=
                    clickable_cell(ui, egui::RichText::new(opening_label), &base_hover).clicked();
                ui.end_row();

                if clicked {
                    let target = c.start_frame.saturating_sub(OPENING_LEAD_IN_FRAMES);
                    seek = Some(crate::viewer::Control::SeekTo(pos.tick_of_frame(target)));
                }

                if c.did_kill {
                    let rem = c.remaining_stocks_after_kill.unwrap_or(0);
                    let victim_color = crate::viewer::port_color(c.victim_port);
                    ui.label(egui::RichText::new("\u{25cf}").color(victim_color).small());
                    ui.label("");
                    ui.label(
                        egui::RichText::new(Text::StatsStockRemaining.with(&[("n", &rem)]))
                            .italics()
                            .weak()
                            .small(),
                    );
                    ui.label("");
                    ui.label("");
                    ui.end_row();
                }
            }
        });
    seek
}

pub(crate) fn is_replay(path: &Path) -> bool {
    path.extension().is_some_and(|x| {
        x.eq_ignore_ascii_case("slp") || x.eq_ignore_ascii_case(melee_slippi::slpz::EXTENSION)
    })
}

/// The date and time a replay's name gives, as Slippi names replays by the local time their
/// match started (`Game_YYYYMMDDTHHMMSS.slp`): `YYYY-MM-DD HH:MM`.
fn date_of_name(name: &str) -> Option<String> {
    let d = name.strip_prefix("Game_")?.get(..15)?;
    let digits =
        |r: std::ops::Range<usize>| d.get(r).filter(|s| s.bytes().all(|b| b.is_ascii_digit()));
    let (y, mo, da) = (digits(0..4)?, digits(4..6)?, digits(6..8)?);
    let (h, mi) = (digits(9..11)?, digits(11..13)?);
    (d.as_bytes()[8] == b'T').then(|| format!("{y}-{mo}-{da} {h}:{mi}"))
}

/// Windows' file attributes that say a file's data is in the cloud, not on this machine:
/// `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS` (OneDrive's files on demand), `..._RECALL_ON_OPEN`
/// and `..._OFFLINE`. Reading such a file downloads it.
#[cfg_attr(not(windows), allow(dead_code))]
const CLOUD_ATTRIBUTES: u32 = 0x0040_0000 | 0x0004_0000 | 0x0000_1000;

/// Whether a file with these attributes is a cloud placeholder.
#[cfg_attr(not(windows), allow(dead_code))]
fn is_cloud(attributes: u32) -> bool {
    attributes & CLOUD_ATTRIBUTES != 0
}

/// Whether a listed file is a cloud placeholder (by the attributes the folder's listing gives,
/// without opening it). Off Windows, never.
fn in_cloud(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        is_cloud(meta.file_attributes())
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        false
    }
}

/// What a row's summary is.
#[derive(Debug)]
enum State {
    Unread,
    /// Waiting in the background read's queue.
    Queued,
    Asked,
    Read(Result<std::sync::Arc<Summary>, String>),
}

/// A replay in the folder.
struct Entry {
    path: PathBuf,
    /// Its path in the folder, for the row's hover text and the search.
    shown: String,
    date: String,
    /// Lowercased `"{date} {shown}"`, computed once on listing.
    base_search: String,
    /// Its size and time, which the index knows it by.
    key: Option<Key>,
    /// A placeholder whose data is in the cloud ([`in_cloud`]).
    cloud: bool,
    summary: State,
    /// Lowercased sort and search keys derived from `summary` once when it arrives.
    players_lower: String,
    stage_lower: String,
    search_hay: String,
}

impl Entry {
    fn new(path: PathBuf, shown: String, date: String, key: Option<Key>, cloud: bool) -> Entry {
        let base_search = format!("{date} {shown}").to_lowercase();
        Entry {
            path,
            shown,
            date,
            base_search,
            key,
            cloud,
            summary: State::Unread,
            players_lower: String::new(),
            stage_lower: String::new(),
            search_hay: String::new(),
        }
    }

    /// Updates `summary` and precomputes its lowercased sort/search keys once.
    fn set_summary(&mut self, state: State) {
        match &state {
            State::Read(Ok(s)) => {
                self.players_lower = s.players.to_lowercase();
                self.stage_lower = s.stage.to_lowercase();
                let extra: usize = s.names.iter().map(|n| n.len() + 1).sum();
                let mut hay = String::with_capacity(
                    self.base_search.len()
                        + 1
                        + self.players_lower.len()
                        + 1
                        + self.stage_lower.len()
                        + extra,
                );
                hay.push_str(&self.base_search);
                hay.push(' ');
                hay.push_str(&self.players_lower);
                hay.push(' ');
                hay.push_str(&self.stage_lower);
                for name in &s.names {
                    hay.push(' ');
                    for c in name.chars() {
                        for lc in c.to_lowercase() {
                            hay.push(lc);
                        }
                    }
                }
                self.search_hay = hay;
            }
            _ => {
                self.players_lower.clear();
                self.stage_lower.clear();
                self.search_hay.clear();
            }
        }
        self.summary = state;
    }

    fn search_hay(&self) -> &str {
        if self.summary().is_some() {
            &self.search_hay
        } else {
            &self.base_search
        }
    }

    fn summary(&self) -> Option<&Summary> {
        match &self.summary {
            State::Read(Ok(s)) => Some(s),
            _ => None,
        }
    }

    /// Whether the entry has been read and cannot be played (either unreadable/corrupt or refused
    /// as a modified-game replay).
    fn unplayable(&self) -> bool {
        match &self.summary {
            State::Read(Err(_)) => true,
            State::Read(Ok(s)) => s.refused.is_some(),
            _ => false,
        }
    }

    /// Whether it's read only when the player asks: a placeholder not read yet.
    fn left_in_cloud(&self) -> bool {
        self.cloud && matches!(self.summary, State::Unread)
    }

    /// What its row's players, stage and length columns say.
    fn texts(&self) -> [String; 3] {
        match &self.summary {
            State::Read(Ok(s)) if s.refused.is_some() => [
                crate::text::Text::RowModified.get().into(),
                s.stage.clone(),
                s.length().unwrap_or_default(),
            ],
            State::Read(Ok(s)) => [
                s.players.clone(),
                s.stage.clone(),
                s.length().unwrap_or_default(),
            ],
            State::Read(Err(_)) => [
                crate::text::Text::RowUnreadable.get().into(),
                String::new(),
                String::new(),
            ],
            _ if self.left_in_cloud() => [
                crate::text::Text::RowCloud.get().into(),
                String::new(),
                String::new(),
            ],
            _ => ["\u{2026}".into(), String::new(), String::new()],
        }
    }
}

/// Wrapper ordering [`Entry`] by `(date, shown)` so a `BinaryHeap<Reverse<KeepEntry>>` retains
/// the [`MOST`] newest entries in bounded memory regardless of directory traversal order.
struct KeepEntry(Entry);

impl KeepEntry {
    fn key(&self) -> (&str, &str) {
        (&self.0.date, &self.0.shown)
    }
}

impl PartialEq for KeepEntry {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}

impl Eq for KeepEntry {}

impl PartialOrd for KeepEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for KeepEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        self.key().cmp(&other.key())
    }
}

struct Listed {
    entries: Vec<Entry>,
    total: usize,
    truncated: bool,
    incomplete: bool,
}

/// The replays in `dir` and its subfolders (to [`DEPTH`]), newest first, keeping the [`MOST`]
/// newest entries when more exist.
fn list(dir: &Path) -> std::io::Result<Listed> {
    list_capped(dir, MOST)
}

fn list_capped(dir: &Path, limit: usize) -> std::io::Result<Listed> {
    let mut heap: BinaryHeap<Reverse<KeepEntry>> = BinaryHeap::new();
    let mut total = 0usize;
    let mut incomplete = false;
    walk(dir, dir, 0, limit, &mut heap, &mut total, &mut incomplete)?;
    let mut entries: Vec<Entry> = heap.into_iter().map(|Reverse(k)| k.0).collect();
    entries.sort_by(|a, b| (&b.date, &b.shown).cmp(&(&a.date, &a.shown)));
    let truncated = total > entries.len();
    Ok(Listed {
        entries,
        total,
        truncated,
        incomplete,
    })
}

fn walk(
    root: &Path,
    dir: &Path,
    depth: usize,
    limit: usize,
    heap: &mut BinaryHeap<Reverse<KeepEntry>>,
    total: &mut usize,
    incomplete: &mut bool,
) -> std::io::Result<()> {
    for e in std::fs::read_dir(dir)? {
        let Ok(e) = e else {
            *incomplete = true;
            continue;
        };
        let path = e.path();
        let Ok(kind) = e.file_type() else {
            *incomplete = true;
            continue;
        };
        if kind.is_dir() {
            if depth < DEPTH {
                // A subfolder that can't be read is left out, and marks the listing incomplete so
                // previously indexed summaries inside it are not pruned.
                if walk(root, &path, depth + 1, limit, heap, total, incomplete).is_err() {
                    *incomplete = true;
                }
            }
            continue;
        }
        // Admit only regular files (or symlinks pointing to regular files), skipping FIFOs,
        // sockets, and device nodes that could stall the reader thread on Unix. Reuse the target
        // metadata for symlinks so replacing the target invalidates its cached summary key.
        let target_meta = kind
            .is_symlink()
            .then(|| std::fs::metadata(&path).ok())
            .flatten();
        let regular = kind.is_file() || target_meta.as_ref().is_some_and(|m| m.is_file());
        if !regular || !is_replay(&path) {
            continue;
        }
        // On Windows the listing's own record: the file isn't opened (except symlinks above).
        let meta = target_meta.or_else(|| e.metadata().ok());
        let written = meta.as_ref().and_then(|m| m.modified().ok());
        let name = e.file_name().to_string_lossy().into_owned();
        let date = date_of_name(&name)
            .unwrap_or_else(|| written.map_or_else(String::new, crate::front::written_at));
        let shown = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .display()
            .to_string();
        *total += 1;
        if limit == 0 {
            continue;
        }
        if heap.len() == limit
            && heap
                .peek()
                .is_some_and(|Reverse(oldest)| (date.as_str(), shown.as_str()) <= oldest.key())
        {
            continue;
        }
        let entry = Entry::new(
            path,
            shown,
            date,
            meta.as_ref()
                .zip(written)
                .and_then(|(m, w)| Key::new(m.len(), w)),
            meta.as_ref().is_some_and(in_cloud),
        );
        if heap.len() == limit {
            heap.pop();
        }
        heap.push(Reverse(KeepEntry(entry)));
    }
    Ok(())
}

/// The column the rows are sorted by.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Sort {
    #[default]
    Date,
    Players,
    Stage,
    Length,
}

impl Sort {
    const ALL: [(Sort, crate::text::Text); 4] = [
        (Sort::Date, crate::text::Text::ColumnDate),
        (Sort::Players, crate::text::Text::ColumnPlayers),
        (Sort::Stage, crate::text::Text::ColumnStage),
        (Sort::Length, crate::text::Text::ColumnLength),
    ];

    /// Its column's hover text.
    fn hover(self) -> crate::text::Text {
        match self {
            Sort::Date => crate::text::Text::SortByDate,
            Sort::Players => crate::text::Text::SortByPlayers,
            Sort::Stage => crate::text::Text::SortByStage,
            Sort::Length => crate::text::Text::SortByLength,
        }
    }
}

/// Whether a row holds every word of a search (lowercased): in its date, its file's name, its
/// characters, its stage or its players' names and connect codes, in any case.
fn matches(e: &Entry, words: &[String]) -> bool {
    let hay = e.search_hay();
    words.iter().all(|w| hay.contains(w.as_str()))
}

/// Two rows' order: by the column, its direction `descending`, ties newest first; a row whose
/// column isn't known (not read yet, or no length) goes after those whose is, either way.
fn compare(a: &Entry, b: &Entry, sort: Sort, descending: bool) -> Ordering {
    let newest = (&b.date, &b.shown).cmp(&(&a.date, &a.shown));
    let by = match sort {
        Sort::Date => newest.reverse(),
        Sort::Players => match (
            a.summary().map(|_| a.players_lower.as_str()),
            b.summary().map(|_| b.players_lower.as_str()),
        ) {
            (Some(x), Some(y)) => x.cmp(y),
            (Some(_), None) => return Ordering::Less,
            (None, Some(_)) => return Ordering::Greater,
            (None, None) => return newest,
        },
        Sort::Stage => match (
            a.summary().map(|_| a.stage_lower.as_str()),
            b.summary().map(|_| b.stage_lower.as_str()),
        ) {
            (Some(x), Some(y)) => x.cmp(y),
            (Some(_), None) => return Ordering::Less,
            (None, Some(_)) => return Ordering::Greater,
            (None, None) => return newest,
        },
        Sort::Length => match (
            a.summary().and_then(|s| s.last_frame),
            b.summary().and_then(|s| s.last_frame),
        ) {
            (Some(x), Some(y)) => x.cmp(&y),
            (Some(_), None) => return Ordering::Less,
            (None, Some(_)) => return Ordering::Greater,
            (None, None) => return newest,
        },
    };
    let by = if descending { by.reverse() } else { by };
    by.then(newest)
}

/// The rows a search shows, in the sort's order, by their place in `entries`.
fn view(entries: &[Entry], search: &str, sort: Sort, descending: bool) -> Vec<usize> {
    let words: Vec<String> = search.split_whitespace().map(str::to_lowercase).collect();
    let mut rows: Vec<usize> = (0..entries.len())
        .filter(|&i| words.is_empty() || matches(&entries[i], &words))
        .collect();
    rows.sort_by(|&a, &b| compare(&entries[a], &entries[b], sort, descending));
    rows
}

/// What the reading thread is asked.
enum Ask {
    /// A row that shows (or was chosen): read before the queue.
    Row(usize, PathBuf),
    /// Rows for the background read, after any row that shows.
    Queue(Vec<(usize, PathBuf)>),
}

/// The thread that reads the rows' summaries, for one listing.
struct Reader {
    ask: mpsc::Sender<Ask>,
    read: mpsc::Receiver<(usize, Result<Summary, String>)>,
}

impl Reader {
    fn new() -> Option<Reader> {
        let (ask, asked) = mpsc::channel::<Ask>();
        let (tell, read) = mpsc::channel();
        std::thread::Builder::new()
            .name("recordings".into())
            .spawn(move || {
                let mut queue = VecDeque::new();
                let mut sent = std::collections::HashSet::new();
                loop {
                    // A row that shows goes first; the queue between asks.
                    let next = if queue.is_empty() {
                        asked.recv().ok()
                    } else {
                        match asked.try_recv() {
                            Ok(a) => Some(a),
                            Err(mpsc::TryRecvError::Empty) => loop {
                                match queue.pop_front() {
                                    Some((i, p)) if !sent.contains(&i) => {
                                        break Some(Ask::Row(i, p));
                                    }
                                    Some(_) => continue,
                                    None => break asked.recv().ok(),
                                }
                            },
                            Err(mpsc::TryRecvError::Disconnected) => None,
                        }
                    };
                    match next {
                        Some(Ask::Row(i, path)) => {
                            if !sent.insert(i) {
                                continue;
                            }
                            if tell.send((i, self::read(&path))).is_err() {
                                break;
                            }
                        }
                        Some(Ask::Queue(rows)) => {
                            queue.extend(rows.into_iter().filter(|(i, _)| !sent.contains(i)));
                        }
                        None => break,
                    }
                }
            })
            .ok()?;
        Some(Reader { ask, read })
    }
}

/// Minimum interval between `view()` re-sorts/re-filters while background indexing is active.
const VIEW_THROTTLE: Duration = Duration::from_millis(250);

/// Background directory walker so opening the Recordings tab never freezes the UI thread on
/// cold HDDs, OneDrive folders, network shares, or initial index loading.
struct Lister {
    seq: u64,
    folder: PathBuf,
    done: mpsc::Receiver<(std::io::Result<Listed>, Option<Index>)>,
}

impl Lister {
    fn start(
        seq: u64,
        folder: PathBuf,
        index_file: Option<PathBuf>,
        busy: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Option<Lister> {
        let (tx, done) = mpsc::channel();
        let target = folder.clone();
        if std::thread::Builder::new()
            .name("recordings list".into())
            .spawn(move || {
                struct ClearOnDrop(std::sync::Arc<std::sync::atomic::AtomicBool>);
                impl Drop for ClearOnDrop {
                    fn drop(&mut self) {
                        self.0.store(false, std::sync::atomic::Ordering::Release);
                    }
                }
                let guard = ClearOnDrop(busy);
                let loaded_index = index_file.as_deref().map(Index::load);
                let res = (list(&target), loaded_index);
                // Clear `busy` before sending so a receiver that immediately kicks off a follow-up
                // listing never races against thread unwind and sees a stale busy flag.
                drop(guard);
                let _ = tx.send(res);
            })
            .is_err()
        {
            return None;
        }
        Some(Lister { seq, folder, done })
    }
}

/// The Recordings tab: the folder's replays as last listed, and the one chosen.
pub struct Recordings {
    /// The folder the rows are from, once listed.
    listed: Option<PathBuf>,
    entries: Vec<Entry>,
    /// Total replay count found on the last listing, whether it exceeded [`MOST`], and whether any
    /// subfolder could not be read (preventing destructive index pruning).
    total: usize,
    truncated: bool,
    incomplete: bool,
    /// Why the folder couldn't be listed.
    error: Option<String>,
    chosen: Option<PathBuf>,
    reader: Option<Reader>,
    lister: Option<Lister>,
    /// Bounds directory walking to at most one in-flight thread so slow shares never pile up
    /// walkers across repeated Settings reopens.
    lister_busy: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Pending folder to re-list once the in-flight walker exits.
    lister_pending: Option<PathBuf>,
    list_seq: u64,
    stale: bool,
    /// The search box's words.
    search: String,
    sort: Sort,
    descending: bool,
    /// The rows shown, in order, by their place in `entries`, unless `view_stale`.
    view: Vec<usize>,
    view_stale: bool,
    /// Rebuild `view` immediately (user search/sort/list change or indexing finished), bypassing
    /// [`VIEW_THROTTLE`].
    view_urgent: bool,
    /// When `view` was last rebuilt, for throttling while [`Recordings::reading`].
    view_built: Option<Instant>,
    store: Store,
    /// How many rows the background read was asked for, while it runs.
    queued: Option<usize>,
    /// Active section (`Overall`, `Kills`, `Openings & Conversions`) in the Match Stats card.
    pub(crate) stats_tab: StatsTab,
}

impl Default for Recordings {
    fn default() -> Self {
        Recordings {
            listed: None,
            entries: Vec::new(),
            total: 0,
            truncated: false,
            incomplete: false,
            error: None,
            chosen: None,
            reader: None,
            lister: None,
            lister_busy: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            lister_pending: None,
            list_seq: 0,
            stale: false,
            search: String::new(),
            sort: Sort::Date,
            descending: true,
            view: Vec::new(),
            view_stale: true,
            view_urgent: true,
            view_built: None,
            store: Store::default(),
            queued: None,
            stats_tab: StatsTab::default(),
        }
    }
}

/// Snapshot sent to [`IndexSaver`] so sorting, text formatting, and atomic file I/O all run off
/// the UI thread.
type IndexRows = Vec<(std::sync::Arc<Path>, Key, std::sync::Arc<Summary>)>;

/// Background worker that sorts, formats, and writes `recordings-index.txt` off the UI thread and
/// joins cleanly on drop.
#[derive(Default)]
struct IndexSaver {
    tx: Option<mpsc::Sender<(PathBuf, IndexRows)>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl IndexSaver {
    fn write(&mut self, file: PathBuf, mut rows: IndexRows) {
        if self.tx.is_none() {
            let (tx, rx) = mpsc::channel::<(PathBuf, IndexRows)>();
            match std::thread::Builder::new()
                .name("recordings index".into())
                .spawn(move || {
                    while let Ok((file, mut rows)) = rx.recv() {
                        let text = Index::format_rows(&mut rows);
                        Index::write_file(&file, &text);
                    }
                }) {
                Ok(handle) => {
                    self.tx = Some(tx);
                    self.thread = Some(handle);
                }
                Err(_) => {
                    let text = Index::format_rows(&mut rows);
                    Index::write_file(&file, &text);
                    return;
                }
            }
        }
        if let Some(tx) = &self.tx
            && let Err(mpsc::SendError((file, mut rows))) = tx.send((file, rows))
        {
            let text = Index::format_rows(&mut rows);
            Index::write_file(&file, &text);
        }
    }

    fn finish(&mut self) {
        self.tx = None;
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for IndexSaver {
    fn drop(&mut self) {
        self.finish();
    }
}

/// The index and its file: none until the tab first lists, and no file without a cache
/// folder. What changed since it was last kept is kept as the tab goes.
#[derive(Default)]
struct Store {
    index: Option<Index>,
    file: Option<Option<PathBuf>>,
    saver: IndexSaver,
}

impl Store {
    /// A store with its file given (none: kept nowhere), not the cache folder's.
    #[cfg(test)]
    fn at(file: Option<PathBuf>) -> Store {
        Store {
            index: None,
            file: Some(file),
            saver: IndexSaver::default(),
        }
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        if let (Some(index), Some(Some(file))) = (&mut self.index, &self.file)
            && index.dirty
        {
            let rows = index.snapshot_for_save(Path::new(""), false, |_| true);
            self.saver.write(file.clone(), rows);
        }
        self.saver.finish();
    }
}

/// A row's height, in points.
const ROW: f32 = 22.0;

impl Recordings {
    /// Lists the folder again when the tab next shows (a replay may have been saved since).
    pub fn refresh(&mut self) {
        self.stale = true;
    }

    /// The replay chosen to play: none if not in the current listing, unreadable, or refused
    /// (`Recordings::refusal`).
    pub fn chosen(&self) -> Option<&Path> {
        let chosen = self.chosen.as_deref()?;
        let entry = self.entries.iter().find(|e| e.path == chosen)?;
        (!entry.unplayable()).then_some(chosen)
    }

    /// Why the chosen replay can't be played, once its row is read.
    fn refusal(&self) -> Option<&str> {
        let chosen = self.chosen.as_deref()?;
        let e = self.entries.iter().find(|e| e.path == chosen)?;
        e.summary().and_then(|s| s.refused.as_deref())
    }

    /// Whether a row is still being read.
    pub fn reading(&self) -> bool {
        self.entries
            .iter()
            .any(|e| matches!(e.summary, State::Asked | State::Queued))
    }

    /// Whether every row's summary is wanted: a search, or a sort by more than the date.
    fn wants_all(&self) -> bool {
        !self.search.trim().is_empty() || self.sort != Sort::Date
    }

    /// The index, read from the cache folder the first time (fallback when background loading did
    /// not populate it first).
    fn index(&mut self) -> &mut Index {
        let store = &mut self.store;
        let file = store
            .file
            .get_or_insert_with(|| crate::pipelines::dir().map(|d| d.join(index::FILE)));
        store
            .index
            .get_or_insert_with(|| file.as_deref().map_or_else(Index::default, Index::load))
    }

    /// Keeps the index if it changed, forgetting the listed folder's files gone since (unless the
    /// listing was capped at [`MOST`], in which case omitted files may still exist).
    fn save_index(&mut self) {
        let (Some(index), Some(Some(file)), Some(listed)) =
            (&mut self.store.index, &self.store.file, &self.listed)
        else {
            return;
        };
        if index.dirty {
            let prune = !self.truncated && !self.incomplete;
            let found: HashSet<&Path> = self.entries.iter().map(|e| e.path.as_path()).collect();
            let rows = index.snapshot_for_save(listed, prune, |p| found.contains(p));
            self.store.saver.write(file.clone(), rows);
        }
    }

    fn apply_listed(
        &mut self,
        folder: PathBuf,
        res: std::io::Result<Listed>,
        loaded_index: Option<Index>,
    ) {
        if self.store.index.is_none()
            && let Some(idx) = loaded_index
        {
            self.store.index = Some(idx);
        }
        self.listed = Some(folder);
        self.reader = None;
        self.queued = None;
        self.view_stale = true;
        self.view_urgent = true;
        match res {
            Ok(mut listed) => {
                // What the index knows of each file as it is: read already.
                let index = self.index();
                for e in &mut listed.entries {
                    if let Some(s) = e.key.and_then(|k| index.get_arc(&e.path, k))
                        && s.refused.is_none()
                    {
                        e.set_summary(State::Read(Ok(s)));
                    }
                }
                self.entries = listed.entries;
                self.total = listed.total;
                self.truncated = listed.truncated;
                self.incomplete = listed.incomplete;
                self.error = None;
                if let Some(chosen) = &self.chosen
                    && !self.entries.iter().any(|e| &e.path == chosen)
                {
                    self.chosen = None;
                }
            }
            Err(e) => {
                self.entries.clear();
                self.chosen = None;
                self.total = 0;
                self.truncated = false;
                self.incomplete = true;
                self.error = Some(match e.kind() {
                    std::io::ErrorKind::NotFound => {
                        crate::text::Text::FolderMissing.get().to_owned()
                    }
                    _ => crate::text::Text::FolderUnreadable.with(&[("error", &e)]),
                });
            }
        }
        if self.error.is_some() || self.entries.is_empty() {
            self.view.clear();
            self.view_stale = false;
            self.view_urgent = false;
        }
    }

    fn take_listed(&mut self) {
        let got = match &self.lister {
            Some(l) => match l.done.try_recv() {
                Ok(res) => Some(Some(res)),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => Some(None),
            },
            None => None,
        };
        if let Some(res) = got {
            let lister = self.lister.take().expect("lister");
            if lister.seq == self.list_seq
                && let Some((res, loaded_index)) = res
            {
                self.apply_listed(lister.folder, res, loaded_index);
            }
        }
    }

    fn list_if_needed(&mut self, folder: &Path) {
        self.take_listed();
        let pending_matches = self.lister_pending.as_deref().is_some_and(|p| p == folder);
        if !self.stale && !pending_matches && self.listed.as_deref() == Some(folder) {
            return;
        }
        if !self.stale && self.lister.as_ref().is_some_and(|l| l.folder == folder) {
            return;
        }
        // Never pile up blocked directory-walker threads on slow shares: if a previous walker is
        // still in flight, remember the latest requested folder and launch it once the active
        // walker clears `lister_busy`. If the user switched to a different folder, invalidate the
        // in-flight walker's sequence and clear the old folder's rows immediately so stale entries
        // are never shown or clickable under the new folder's heading.
        if self
            .lister_busy
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .is_err()
        {
            let walking_same = self.lister.as_ref().is_some_and(|l| l.folder == folder);
            if self.listed.as_deref() != Some(folder) && !walking_same {
                self.list_seq = self.list_seq.wrapping_add(1);
                self.listed = None;
                self.chosen = None;
                self.entries.clear();
                self.total = 0;
                self.truncated = false;
                self.incomplete = false;
                self.error = None;
                self.reader = None;
                self.queued = None;
                self.view.clear();
            }
            self.lister_pending = Some(folder.to_owned());
            return;
        }
        self.lister_pending = None;
        self.save_index();
        self.stale = false;
        if self.listed.as_deref() != Some(folder) {
            self.listed = None;
            self.chosen = None;
            self.entries.clear();
            self.total = 0;
            self.truncated = false;
            self.incomplete = false;
            self.error = None;
            self.reader = None;
            self.queued = None;
            self.view.clear();
        }
        self.list_seq = self.list_seq.wrapping_add(1);
        let load_index = if self.store.index.is_none() {
            self.store
                .file
                .get_or_insert_with(|| crate::pipelines::dir().map(|d| d.join(index::FILE)))
                .clone()
        } else {
            None
        };
        if let Some(lister) = Lister::start(
            self.list_seq,
            folder.to_owned(),
            load_index,
            std::sync::Arc::clone(&self.lister_busy),
        ) {
            self.lister = Some(lister);
        } else {
            self.lister_busy
                .store(false, std::sync::atomic::Ordering::Release);
            // Thread spawn failed: fall back synchronously rather than leaving the tab empty.
            self.lister = None;
            let res = list(folder);
            self.apply_listed(folder.to_owned(), res, None);
        }
    }

    #[cfg(test)]
    fn list_sync(&mut self, folder: &Path) {
        self.list_if_needed(folder);
        if let Some(lister) = self.lister.take() {
            let (res, loaded_index) = lister
                .done
                .recv_timeout(Duration::from_secs(60))
                .expect("lister finished");
            self.apply_listed(lister.folder, res, loaded_index);
        }
    }

    /// The reading thread, started when first wanted.
    fn reader(&mut self) -> Option<&Reader> {
        if self.reader.is_none() {
            self.reader = Reader::new();
        }
        self.reader.as_ref()
    }

    /// Asks for row `i` to be read now.
    fn ask_row(&mut self, i: usize) {
        let path = self.entries[i].path.clone();
        if self
            .reader()
            .is_some_and(|r| r.ask.send(Ask::Row(i, path)).is_ok())
        {
            self.entries[i].summary = State::Asked;
        }
    }

    /// Queues every row not read yet for the background read, but the placeholders unless
    /// `cloud` (the player's Read all…).
    fn queue_unread(&mut self, cloud: bool) {
        let rows: Vec<(usize, PathBuf)> = (self.entries.iter().enumerate())
            .filter(|(_, e)| matches!(e.summary, State::Unread) && (cloud || !e.cloud))
            .map(|(i, e)| (i, e.path.clone()))
            .collect();
        if rows.is_empty() {
            return;
        }
        let n = rows.len();
        let marked: Vec<usize> = rows.iter().map(|&(i, _)| i).collect();
        if self
            .reader()
            .is_some_and(|r| r.ask.send(Ask::Queue(rows)).is_ok())
        {
            for i in marked {
                self.entries[i].summary = State::Queued;
            }
            *self.queued.get_or_insert(0) += n;
        }
    }

    /// The background read's progress: how many of the rows it was asked for are read.
    fn progress(&self) -> Option<(usize, usize)> {
        let total = self.queued?;
        let left = (self.entries.iter())
            .filter(|e| matches!(e.summary, State::Queued | State::Asked))
            .count();
        Some((total.saturating_sub(left), total))
    }

    /// Takes in the summaries read since the last frame, keeping them in the index.
    fn take_read(&mut self) {
        let Some(r) = &self.reader else { return };
        let read: Vec<_> = r.read.try_iter().collect();
        self.took(read);
    }

    /// Takes in summaries read.
    fn took(&mut self, read: Vec<(usize, Result<Summary, String>)>) {
        if read.is_empty() {
            return;
        }
        for (i, s) in read {
            let Some(e) = self.entries.get_mut(i) else {
                continue;
            };
            let s = s.map(std::sync::Arc::new);
            if let (Ok(s), Some(key)) = (&s, e.key) {
                let path = e.path.clone();
                self.index().put_arc(&path, key, s);
            }
            self.entries[i].set_summary(State::Read(s));
        }
        if self.wants_all() {
            self.view_stale = true;
        }
        if !self.reading() {
            if self.view_stale {
                self.view_urgent = true;
            }
            if self.queued.is_some() {
                self.queued = None;
                self.save_index();
            }
        }
    }

    /// The rows shown, in order. While background indexing is active, re-sorts/re-filters are
    /// throttled to at most once per [`VIEW_THROTTLE`]; user query/sort changes and completion
    /// rebuild immediately.
    fn view(&mut self) -> &[usize] {
        let due = self.view_urgent
            || !self.reading()
            || self.view_built.is_none_or(|t| t.elapsed() >= VIEW_THROTTLE);
        if self.view_stale && due {
            self.view = view(&self.entries, &self.search, self.sort, self.descending);
            self.view_stale = false;
            self.view_urgent = false;
            self.view_built = Some(Instant::now());
        }
        &self.view
    }

    /// Sorts by `sort`; the column already sorted by turns around.
    fn sort_by(&mut self, sort: Sort) {
        if self.sort == sort {
            self.descending = !self.descending;
        } else {
            self.sort = sort;
            // The newest first, the rest from A, the shortest.
            self.descending = sort == Sort::Date;
        }
        self.view_stale = true;
        self.view_urgent = true;
    }

    /// Whether the tab needs another repaint soon (background folder walk or summary reads in
    /// flight, or a throttled view rebuild pending for a non-empty, error-free listing).
    fn needs_repaint(&self) -> bool {
        self.lister.is_some()
            || self.lister_pending.is_some()
            || self.reading()
            || (self.view_stale && self.error.is_none() && !self.entries.is_empty())
    }

    /// Lays the tab out for the replays in `folder` (`custom`: picked rather than the replays
    /// folder), with the replay playing if one is; what was pressed. Nothing starts while
    /// `busy` (Melee or a replay loading).
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        folder: &Path,
        custom: bool,
        playing: Option<(&str, bool)>,
        viewer: Option<&crate::front::ViewerView>,
        busy: bool,
    ) -> Option<Action> {
        let mut action = None;
        self.list_if_needed(folder);
        self.take_read();
        if self.wants_all() {
            self.queue_unread(false);
        }
        if let Some((name, standalone_replay)) = playing {
            ui.horizontal_wrapped(|ui| {
                ui.label(crate::text::Text::Playing.with(&[("name", &name)]));
                let (leave_label, leave_action) = if standalone_replay {
                    (crate::text::Text::QuitReplay.get(), Action::Quit)
                } else {
                    (crate::text::Text::BackToMelee.get(), Action::BackToMelee)
                };
                if ui.button(leave_label).clicked() {
                    action = Some(leave_action);
                }
            });
            if let Some(v) = viewer
                && let Some(c) = viewer_controls(ui, v, &mut self.stats_tab)
            {
                action = Some(Action::Viewer(c));
            }
            ui.add_space(8.0);
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(crate::text::Text::Folder.get());
            ui.weak(folder.display().to_string());
        });
        let cloud = self.entries.iter().filter(|e| e.left_in_cloud()).count();
        ui.horizontal_wrapped(|ui| {
            if ui.button(crate::text::Text::ChangeFolder.get()).clicked() {
                action = Some(Action::ChooseFolder);
            }
            if custom
                && ui
                    .button(crate::text::Text::UseReplaysFolder.get())
                    .clicked()
            {
                action = Some(Action::ReplaysFolder);
            }
            if ui.button(crate::text::Text::Refresh.get()).clicked() {
                self.stale = true;
            }
            if cloud > 0
                && ui
                    .button(crate::text::Text::ReadAll.get())
                    .on_hover_text(crate::text::Text::ReadAllHelp.with(&[("n", &cloud)]))
                    .clicked()
            {
                self.queue_unread(true);
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label(crate::text::Text::Search.get());
            let r = ui.add(egui::TextEdit::singleline(&mut self.search).desired_width(175.0));
            if r.changed() {
                self.view_stale = true;
                self.view_urgent = true;
            }
            ui.add_space(12.0);
            ui.label(crate::text::Text::SortBy.get());
            let mut sort = self.sort;
            egui::ComboBox::from_id_salt("recordings-sort")
                .selected_text(
                    Sort::ALL
                        .iter()
                        .find(|(s, _)| *s == sort)
                        .map_or("", |s| s.1.get()),
                )
                .width(90.0)
                .show_ui(ui, |ui| {
                    for (s, name) in Sort::ALL {
                        ui.selectable_value(&mut sort, s, name.get());
                    }
                });
            if sort != self.sort {
                self.sort_by(sort);
            }
            if ui.button(crate::text::Text::Reverse.get()).clicked() {
                self.descending = !self.descending;
                self.view_stale = true;
                self.view_urgent = true;
            }
        });
        if let Some((done, total)) = self.progress() {
            ui.weak(
                crate::text::Text::ReadingForSearch.with(&[("done", &done), ("total", &total)]),
            );
        }
        if self.truncated {
            ui.weak(format!(
                "Showing the {} newest of {} replays.",
                self.entries.len(),
                self.total
            ));
        }
        ui.add_space(8.0);
        if let Some(e) = &self.error {
            ui.weak(e);
        } else if self.entries.is_empty() && self.lister.is_some() {
            ui.spinner();
        } else if self.entries.is_empty() {
            ui.weak(crate::text::Text::NoReplays.get());
        } else {
            action = action.or(self.rows(ui, busy));
        }
        ui.add_space(8.0);
        if let Some(why) = self.refusal() {
            ui.label(crate::text::Text::ReplayRefused.with(&[("why", &why)]));
            ui.add_space(4.0);
        }
        ui.horizontal(|ui| {
            let play = ui.add_enabled(
                self.chosen().is_some() && !busy,
                egui::Button::new(crate::text::Text::Play.get()).min_size(egui::vec2(90.0, 26.0)),
            );
            if play.clicked() {
                action = Some(Action::Play);
            }
            ui.vertical(|ui| {
                ui.add(
                    egui::Label::new(egui::RichText::new(crate::text::Text::PlayHelp.get()).weak())
                        .wrap(),
                );
            });
        });
        if self.needs_repaint() {
            ui.ctx().request_repaint_after(Duration::from_millis(50));
        }
        action
    }

    /// The list: a header whose columns sort, and a row a replay, those that show read as they
    /// come into view (but placeholders).
    fn rows(&mut self, ui: &mut egui::Ui, busy: bool) -> Option<Action> {
        let mut action = None;
        let width = ui.available_width();
        // Date, players, stage and length, the players taking what's left.
        let font = egui::TextStyle::Body.resolve(ui.style());
        // The length column as wide as its heading, in a language where that is longer.
        let length = Sort::ALL[3].1.get().to_owned();
        let length = (ui.painter())
            .layout_no_wrap(length, font.clone(), egui::Color32::WHITE)
            .size()
            .x;
        let last = (length + 8.0).max(52.0);
        let cols = [
            124.0,
            (width - 124.0 - 132.0 - last).max(120.0),
            132.0,
            last,
        ];
        let cells = |rect: egui::Rect| {
            let mut x = rect.left() + 4.0;
            cols.map(|w| {
                let cell = egui::Rect::from_min_size(
                    egui::pos2(x, rect.top()),
                    egui::vec2(w - 8.0, rect.height()),
                );
                x += w;
                cell
            })
        };
        let row = |ui: &mut egui::Ui, rect: egui::Rect, texts: [&str; 4], color: egui::Color32| {
            for (cell, text) in cells(rect).into_iter().zip(texts) {
                ui.painter().with_clip_rect(cell).text(
                    egui::pos2(cell.left(), rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    text,
                    font.clone(),
                    color,
                );
            }
        };
        let (head, _) = ui.allocate_exact_size(egui::vec2(width, ROW), egui::Sense::hover());
        let strong = ui.visuals().strong_text_color();
        for (cell, (sort, name)) in cells(head).into_iter().zip(Sort::ALL) {
            let r = ui
                .interact(
                    cell,
                    ui.id().with(("recordings-head", name)),
                    egui::Sense::click(),
                )
                .on_hover_text(sort.hover().get());
            if r.clicked() {
                self.sort_by(sort);
            }
        }
        row(ui, head, Sort::ALL.map(|(_, name)| name.get()), strong);
        // The sorted column's arrow after its name, drawn (the fonts have no arrows): down for
        // the newest, Z or the longest first.
        if let Some(k) = Sort::ALL.iter().position(|(s, _)| *s == self.sort) {
            let cell = cells(head)[k];
            let name = Sort::ALL[k].1.get().to_owned();
            let w = ui
                .painter()
                .layout_no_wrap(name, font.clone(), strong)
                .size()
                .x;
            let c = egui::pos2(cell.left() + w + 9.0, head.center().y);
            let (tip, base) = if self.descending {
                (4.0, -3.0)
            } else {
                (-4.0, 3.0)
            };
            ui.painter().add(egui::Shape::convex_polygon(
                vec![
                    c + egui::vec2(-4.5, base),
                    c + egui::vec2(4.5, base),
                    c + egui::vec2(0.0, tip),
                ],
                strong,
                egui::Stroke::NONE,
            ));
        }
        let n = self.view().len();
        if n == 0 {
            ui.weak(crate::text::Text::NoMatches.get());
            return None;
        }
        egui::ScrollArea::vertical()
            .max_height(ROW * 14.0)
            .min_scrolled_height(ROW * 14.0)
            .auto_shrink([false, true])
            .show_rows(ui, ROW, n, |ui, range| {
                for k in range {
                    let i = self.view[k];
                    if matches!(self.entries[i].summary, State::Queued)
                        || (matches!(self.entries[i].summary, State::Unread)
                            && !self.entries[i].cloud)
                    {
                        self.ask_row(i);
                    }
                    let e = &self.entries[i];
                    let (rect, resp) =
                        ui.allocate_exact_size(egui::vec2(width, ROW), egui::Sense::click());
                    let chosen = self.chosen.as_deref() == Some(e.path.as_path());
                    let visuals = ui.visuals();
                    if chosen {
                        ui.painter()
                            .rect_filled(rect, 2.0, visuals.selection.bg_fill);
                    } else if resp.hovered() {
                        ui.painter()
                            .rect_filled(rect, 2.0, visuals.widgets.hovered.weak_bg_fill);
                    }
                    let color = if chosen {
                        visuals.selection.stroke.color
                    } else {
                        visuals.text_color()
                    };
                    let [players, stage, length] = e.texts();
                    row(ui, rect, [&e.date, &players, &stage, &length], color);
                    let refused = e.summary().and_then(|s| s.refused.as_deref());
                    let resp = match (&e.summary, refused) {
                        (State::Read(Err(why)), _) => resp.on_hover_text(
                            crate::text::Text::RowUnreadableHover
                                .with(&[("file", &e.shown), ("why", &why)]),
                        ),
                        (_, Some(why)) => {
                            resp.on_hover_text(crate::text::Text::RowRefusedHover.with(&[
                                ("file", &e.shown),
                                ("why", &why),
                                ("players", &e.summary().map_or("", |s| s.players.as_str())),
                            ]))
                        }
                        _ => resp.on_hover_text(e.shown.as_str()),
                    };
                    let unplayable = e.unplayable();
                    if resp.clicked() || resp.double_clicked() {
                        self.chosen = Some(e.path.clone());
                        // A placeholder chosen is read: the player asked.
                        if self.entries[i].left_in_cloud() {
                            self.ask_row(i);
                        }
                    }
                    if resp.double_clicked() && !busy && !unplayable {
                        action = Some(Action::Play);
                    }
                }
            });
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The benchmark replays' names say what they hold; ssbm-rs wrote them, with no
    /// `lastFrame`.
    #[test]
    fn the_benchmark_replays_are_summarized() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/bench");
        let s = read(&dir.join("fox-fox-fd.slp")).unwrap();
        assert_eq!(
            s,
            Summary {
                players: "Fox vs Fox".into(),
                stage: "Final Destination".into(),
                last_frame: None,
                names: vec![],
                refused: None,
            }
        );
        // ssbm-rs played the computer players' inputs, but recorded human slots.
        let s = read(&dir.join("ics-peach-ps.slp")).unwrap();
        assert_eq!(
            (s.players.as_str(), s.stage.as_str()),
            ("Ice Climbers vs Peach", "Pokémon Stadium")
        );
        // The second port made a computer player at level 7, in the game start's block.
        let mut head = std::fs::read(dir.join("fox-marth-bf.slp")).unwrap();
        head.truncate(HEAD);
        let (at, _, _) = raw_of(&head).unwrap();
        let block = at + 1 + usize::from(head[at + 1]) + 1 + INFO_AT + 0x60 + 0x24;
        (head[block + 1], head[block + 0xF]) = (1, 7);
        assert_eq!(
            summarize(&head, b"").unwrap().players,
            "Fox vs Marth (CPU 7)"
        );
        // Every one reads, and agrees with the whole file's parse.
        for e in list(&dir).unwrap().entries {
            let s = read(&e.path).unwrap();
            let bytes = std::fs::read(&e.path).unwrap();
            let r = melee_slippi::Replay::parse(&bytes).unwrap();
            let stage = r.header[3] & 0xFFFF;
            assert_eq!(s.stage, super::stage(stage as u16), "{}", e.shown);
            let names: Vec<String> = (0..4)
                .filter(|&p| r.player_exists(p))
                .map(|p| character((r.header[24 + 9 * p] >> 24) as u8))
                .collect();
            assert!(
                s.players.starts_with(&names[0]),
                "{}: {}",
                e.shown,
                s.players
            );
        }
    }

    /// The metadata's `lastFrame` in each of UBJSON's integer widths, as Slippi Dolphin writes
    /// it (`l`), gives the replay's length from its first frame.
    #[test]
    fn the_length_comes_from_the_last_frame() {
        let meta = |t: u8, v: &[u8]| {
            let mut m =
                b"U\x08metadata{U\x07startAtSU\x142026-10-09T01:36:05ZU\x09lastFrame".to_vec();
            m.push(t);
            m.extend_from_slice(v);
            m.extend_from_slice(b"}");
            m
        };
        assert_eq!(last_frame(&meta(b'l', &[0, 0, 0x23, 0x46])), Some(0x2346));
        assert_eq!(last_frame(&meta(b'I', &[0xFF, 0x85])), Some(-123));
        assert_eq!(last_frame(&meta(b'U', &[200])), Some(200));
        assert_eq!(last_frame(b"U\x08metadata{}"), None);
        // 9,030 frames from -123: 2:30.
        let head = std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/bench/fox-fox-fd.slp"),
        )
        .unwrap();
        let s = summarize(&head[..HEAD], &meta(b'l', &8906i32.to_be_bytes())).unwrap();
        assert_eq!(s.length().as_deref(), Some("2:30"));
    }

    /// A replay recorded on a modified Melee (Sarah's 31 of 2026-09-15 and 16: character kinds
    /// 34 to 57, some stage kinds past 285) is marked by the refusal's own rule
    /// (`vs_match::retail_kinds`), in its words, and the tab won't play it: Play stays off and
    /// the chosen replay is none, so no boot is tried.
    #[test]
    fn a_modified_games_replay_is_marked_unplayable() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/bench");
        let mut head = std::fs::read(dir.join("fox-fox-fd.slp")).unwrap();
        head.truncate(HEAD);
        assert_eq!(summarize(&head, b"").unwrap().refused, None);
        let (at, _, _) = raw_of(&head).unwrap();
        let info = at + 1 + usize::from(head[at + 1]) + 1 + INFO_AT;
        // Port 1's character kind 49, as `Game_20260915T224214`'s.
        let mut modded = head.clone();
        modded[info + 0x60] = 49;
        let s = summarize(&modded, b"").unwrap();
        assert_eq!(
            s.refused.as_deref(),
            Some(
                "recorded on a modified Melee: port 1's character (kind 49) isn't one of the game's"
            )
        );
        assert_eq!(s.players, "character 49 vs Fox");
        // A stage kind past the game's, as `Game_20260915T235145`'s 305.
        let mut stage = head.clone();
        stage[info + 0xE..info + 0x10].copy_from_slice(&305u16.to_be_bytes());
        assert_eq!(
            summarize(&stage, b"").unwrap().refused.as_deref(),
            Some("recorded on a modified Melee: its stage (kind 305) isn't one of the game's")
        );
        // Chosen in the tab: refused, so nothing plays; the retail one plays.
        let entry = |name: &str, summary: Summary| {
            let mut e = Entry::new(PathBuf::from(name), name.into(), String::new(), None, false);
            e.set_summary(State::Read(Ok(std::sync::Arc::new(summary))));
            e
        };
        let mut tab = Recordings {
            entries: vec![
                entry("modded.slp", s),
                entry("retail.slp", summarize(&head, b"").unwrap()),
            ],
            ..Default::default()
        };
        tab.chosen = Some(PathBuf::from("modded.slp"));
        assert_eq!(tab.chosen(), None);
        assert!(
            tab.refusal()
                .is_some_and(|w| w.starts_with("recorded on a modified Melee"))
        );
        tab.chosen = Some(PathBuf::from("retail.slp"));
        assert_eq!(tab.chosen(), Some(Path::new("retail.slp")));
        assert_eq!(tab.refusal(), None);
    }

    /// A `.slpz`'s row says what its `.slp`'s does, read from its uncompressed sections: each
    /// benchmark replay's, each under `SLIPPI_REPLAYS`, and with a metadata's `lastFrame`. The
    /// listing takes `.slpz` files in any case, and only replays.
    #[test]
    fn a_slpz_reads_as_its_slp() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/bench");
        let mut files: Vec<PathBuf> = list(&dir)
            .unwrap()
            .entries
            .into_iter()
            .map(|e| e.path)
            .collect();
        if let Some(d) = std::env::var_os("SLIPPI_REPLAYS") {
            files.extend(
                list(Path::new(&d))
                    .unwrap()
                    .entries
                    .into_iter()
                    .map(|e| e.path),
            );
        }
        let mut n = 0;
        for p in &files {
            let slp = std::fs::read(p).unwrap();
            let Ok(slpz) = melee_slippi::slpz::compress(&slp) else {
                continue;
            };
            let ours = read_from(std::io::Cursor::new(&slpz));
            assert_eq!(ours, read(p), "{}", p.display());
            n += 1;
        }
        assert!(n >= 6, "{n}");
        // A length from the metadata, as Slippi Dolphin writes it.
        let slp = std::fs::read(dir.join("fox-fox-fd.slp")).unwrap();
        let raw = melee_slippi::replay::raw_events(&slp).unwrap();
        let mut timed = slp[..15 + raw.len()].to_vec();
        timed.extend_from_slice(b"U\x08metadata{U\x09lastFrameI\x23\x46}}");
        let slpz = melee_slippi::slpz::compress(&timed).unwrap();
        let s = read_from(std::io::Cursor::new(&slpz)).unwrap();
        assert_eq!(s.length().as_deref(), Some("2:32"));
        assert_eq!(Ok(s), read_from(std::io::Cursor::new(&timed)));
        // Cut short in its game start.
        let s = melee_slippi::slpz::sections(&slpz).unwrap();
        assert!(read_from(std::io::Cursor::new(&slpz[..s.game_start.start + 8])).is_err());
        assert!(is_replay(Path::new("a/Game_1.SLPZ")) && is_replay(Path::new("b.slp")));
        assert!(!is_replay(Path::new("c.slpzz")) && !is_replay(Path::new("d.txt")));
    }

    /// The players' names and connect codes in the metadata, as Slippi Dolphin writes them for
    /// a netplay match (`players.N.names`), in order, but empty ones and repeats.
    #[test]
    fn the_names_come_from_the_metadata() {
        let names = |netplay: &[u8], code: &[u8]| {
            let mut m = b"U\x05names{U\x07netplaySU".to_vec();
            m.push(netplay.len() as u8);
            m.extend_from_slice(netplay);
            m.extend_from_slice(b"U\x04codeSU");
            m.push(code.len() as u8);
            m.extend_from_slice(code);
            m.push(b'}');
            m
        };
        let mut meta = b"U\x08metadata{U\x07players{U\x010{".to_vec();
        meta.extend(names(b"aitch", b"AITCH#1"));
        meta.extend_from_slice(b"}U\x011{");
        meta.extend(names("Zé".as_bytes(), b"ZE#22"));
        meta.extend_from_slice(b"}U\x012{");
        meta.extend(names(b"", b""));
        meta.extend_from_slice(b"}U\x013{");
        meta.extend(names(b"aitch", b"AITCH#1"));
        meta.extend_from_slice(b"}}}");
        let head = std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/bench/fox-fox-fd.slp"),
        )
        .unwrap();
        let s = summarize(&head[..HEAD], &meta).unwrap();
        assert_eq!(s.names, ["aitch", "Zé", "AITCH#1", "ZE#22"]);
        // A string cut short is left out.
        assert_eq!(
            strings_after(b"U\x07netplaySU\x09ab", b"U\x07netplay"),
            [] as [String; 0]
        );
    }

    /// A made-up listing: a row a replay, read or not, in the cloud or not.
    fn listing() -> Vec<Entry> {
        let read = |date: &str, name: &str, players: &str, stage: &str, last: Option<i64>| {
            let mut e = Entry::new(
                PathBuf::from(format!("D:/Slippi/{name}")),
                name.into(),
                date.into(),
                None,
                false,
            );
            e.set_summary(State::Read(Ok(std::sync::Arc::new(Summary {
                players: players.into(),
                stage: stage.into(),
                last_frame: last,
                names: vec!["aitch".into(), "AITCH#1".into()],
                refused: None,
            }))));
            e
        };
        let unread = Entry::new(
            PathBuf::from("D:/Slippi/Game_20261102T100000.slp"),
            "Game_20261102T100000.slp".into(),
            "2026-11-02 10:00".into(),
            None,
            false,
        );
        let cloud = Entry::new(
            PathBuf::from("D:/Slippi/2026-11/Game_20261104T100000.slpz"),
            "2026-11/Game_20261104T100000.slpz".into(),
            "2026-11-04 10:00".into(),
            None,
            true,
        );
        let mut named = Entry::new(
            PathBuf::from("D:/Slippi/Game_20261105T100000.slp"),
            "Game_20261105T100000.slp".into(),
            "2026-11-05 10:00".into(),
            None,
            false,
        );
        named.set_summary(State::Read(Ok(std::sync::Arc::new(Summary {
            players: "Peach vs Sheik".into(),
            stage: "Battlefield".into(),
            last_frame: Some(9000),
            names: vec!["zain".into(), "ZAIN#0".into()],
            refused: None,
        }))));
        vec![
            read(
                "2026-11-01 10:00",
                "Game_20261101T100000.slp",
                "Fox vs Marth",
                "Final Destination",
                Some(3000),
            ),
            unread,
            read(
                "2026-11-03 10:00",
                "Game_20261103T100000.slp",
                "Ice Climbers vs Fox (CPU 9)",
                "Pokémon Stadium",
                None,
            ),
            cloud,
            named,
            read(
                "2026-11-06 10:00",
                "Game_20261106T100000.slp",
                "falco vs Fox",
                "Final Destination",
                Some(1000),
            ),
        ]
    }

    /// Sorting by each column, either way: a row whose column isn't known (not read, in the
    /// cloud, no length) goes last both ways, ties newest first; the date sorts every row.
    #[test]
    fn rows_sort_by_any_column() {
        let rows = listing();
        let order = |sort, descending| view(&rows, "", sort, descending);
        assert_eq!(order(Sort::Date, true), [5, 4, 3, 2, 1, 0]);
        assert_eq!(order(Sort::Date, false), [0, 1, 2, 3, 4, 5]);
        // Players from A, in any case; the two unread last, newest first.
        assert_eq!(order(Sort::Players, false), [5, 0, 2, 4, 3, 1]);
        assert_eq!(order(Sort::Players, true), [4, 2, 0, 5, 3, 1]);
        // Final Destination twice: the newer first.
        assert_eq!(order(Sort::Stage, false), [4, 5, 0, 2, 3, 1]);
        assert_eq!(order(Sort::Stage, true), [2, 5, 0, 4, 3, 1]);
        // The shortest first; no length last.
        assert_eq!(order(Sort::Length, false), [5, 0, 4, 3, 2, 1]);
        assert_eq!(order(Sort::Length, true), [4, 0, 5, 3, 2, 1]);
        // The tab's own switch: a column picked again turns around, a new one starts from A.
        let mut tab = Recordings::default();
        assert_eq!((tab.sort, tab.descending), (Sort::Date, true));
        tab.sort_by(Sort::Date);
        assert_eq!((tab.sort, tab.descending), (Sort::Date, false));
        tab.sort_by(Sort::Stage);
        assert_eq!((tab.sort, tab.descending), (Sort::Stage, false));
        tab.sort_by(Sort::Stage);
        assert!(tab.descending);
    }

    /// The search: every word somewhere in the date, the file's name, the characters, the
    /// stage or the names and codes, in any case; a row not read yet only by its date and name.
    #[test]
    fn the_search_matches_every_word() {
        let rows = listing();
        let found = |search| view(&rows, search, Sort::Date, true);
        assert_eq!(found(""), [5, 4, 3, 2, 1, 0]);
        assert_eq!(found("fox"), [5, 2, 0]);
        assert_eq!(found("FOX final"), [5, 0]);
        assert_eq!(found("cpu 9"), [2]);
        assert_eq!(found("pokémon"), [2]);
        assert_eq!(found("zain#0"), [4]);
        assert_eq!(found("aitch"), [5, 2, 0]);
        assert_eq!(found("2026-11-02"), [1]);
        assert_eq!(found("2026-11/"), [3]);
        assert_eq!(found(".slpz"), [3]);
        assert_eq!(found("fox  sheik"), [] as [usize; 0]);
    }

    /// A placeholder in the cloud (OneDrive's files on demand, its attribute faked) isn't
    /// queued for the background read, nor read as its row shows, and its row says so; Read
    /// all… queues it, as choosing its row reads it.
    #[test]
    fn a_placeholder_is_left_unread() {
        assert!(is_cloud(0x0040_0000) && is_cloud(0x0004_0000) && is_cloud(0x0000_1000));
        assert!(!is_cloud(0x20) && !is_cloud(0x80));
        let mut tab = Recordings {
            entries: listing(),
            store: Store::at(None),
            ..Default::default()
        };
        assert!(tab.entries[3].left_in_cloud());
        assert_eq!(tab.entries[3].texts()[0], crate::text::Text::RowCloud.get());
        tab.queue_unread(false);
        assert!(matches!(tab.entries[1].summary, State::Queued));
        assert!(matches!(tab.entries[3].summary, State::Unread));
        assert_eq!(tab.progress(), Some((0, 1)));
        tab.queue_unread(true);
        assert!(matches!(tab.entries[3].summary, State::Queued));
        assert_eq!(tab.progress(), Some((0, 2)));
    }

    /// Waits for the reading thread's next summary, then takes in what it read.
    fn wait_read(tab: &mut Recordings) {
        let r = tab.reader.as_ref().expect("the reader");
        let first = r
            .read
            .recv_timeout(Duration::from_secs(60))
            .expect("a summary");
        let read: Vec<_> = std::iter::once(first).chain(r.read.try_iter()).collect();
        tab.took(read);
    }

    /// The index over a folder: the background read reads every replay once, the index keeps
    /// each summary, and the next listing has every row read from it, the same as read from
    /// the file, without reading one; a file changed since is read again. Over the benchmark
    /// replays (copied, one compressed), and `SLIPPI_REPLAYS`' newest month when it's set (read
    /// where it is, the index in a folder of the test's own).
    #[test]
    fn the_index_is_read_once_and_reused() {
        let dir = std::env::temp_dir().join(format!("melee-hd-index-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let folder = dir.join("replays");
        std::fs::create_dir_all(folder.join("bench")).unwrap();
        let bench = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/bench");
        for e in list(&bench).unwrap().entries {
            std::fs::copy(&e.path, folder.join("bench").join(&e.shown)).unwrap();
        }
        // And one compressed.
        let slp = std::fs::read(bench.join("fox-fox-fd.slp")).unwrap();
        let slpz = melee_slippi::slpz::compress(&slp).unwrap();
        std::fs::write(folder.join("fox-fox-fd.slpz"), slpz).unwrap();
        let mut replays = None;
        if let Some(d) = std::env::var_os("SLIPPI_REPLAYS") {
            let found = list(Path::new(&d)).unwrap().entries;
            replays = found
                .first()
                .map(|e| Path::new(&d).join(Path::new(&e.shown).parent().unwrap()));
        }
        let file = dir.join("cache").join(index::FILE);
        let open = |folder: &Path| {
            let mut tab = Recordings {
                store: Store::at(Some(file.clone())),
                search: "fox".into(),
                ..Default::default()
            };
            tab.list_sync(folder);
            tab
        };
        for folder in std::iter::once(folder.clone()).chain(replays) {
            let mut tab = open(&folder);
            let n = tab.entries.len();
            assert!(n >= 7 || folder != dir.join("replays"), "{n}");
            assert!(
                tab.entries
                    .iter()
                    .all(|e| matches!(e.summary, State::Unread))
            );
            tab.queue_unread(false);
            assert_eq!(tab.progress(), Some((0, n)));
            while tab.reading() {
                wait_read(&mut tab);
            }
            assert_eq!(tab.queued, None);
            for e in &tab.entries {
                assert!(
                    matches!(&e.summary, State::Read(Ok(_))),
                    "{}: {:?}",
                    e.shown,
                    e.summary
                );
            }
            drop(tab);
            // Listed again: every row from the index, as read from its file.
            let tab = open(&folder);
            assert!(tab.reader.is_none());
            for e in &tab.entries {
                let State::Read(Ok(s)) = &e.summary else {
                    panic!("{}: not from the index: {:?}", e.shown, e.summary);
                };
                assert_eq!(Ok(s.as_ref()), read(&e.path).as_ref(), "{}", e.shown);
            }
            assert!(tab.store.index.as_ref().unwrap().len() >= n);
        }
        // A file written since is read again; one gone is forgotten.
        std::fs::OpenOptions::new()
            .write(true)
            .open(folder.join("fox-fox-fd.slpz"))
            .unwrap()
            .set_len(slp.len() as u64 / 20)
            .unwrap();
        std::fs::remove_file(folder.join("bench").join("ics-peach-ps.slp")).unwrap();
        let mut tab = open(&folder);
        let changed = tab
            .entries
            .iter()
            .find(|e| e.shown == "fox-fox-fd.slpz")
            .unwrap();
        assert!(matches!(changed.summary, State::Unread));
        // Forgotten at the next save (the index changed); dropping joins the background writer.
        tab.index().dirty = true;
        tab.save_index();
        drop(tab);
        let kept = std::fs::read_to_string(&file).unwrap();
        assert!(!kept.contains("ics-peach-ps"), "{kept}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A `.slpz` whose uncompressed sections fit inside the initial [`HEAD`] read is summarized
    /// with a single seek and no extra reads.
    #[test]
    fn slpz_summary_reads_in_one_slice_when_within_head() {
        struct CountingCursor<'a> {
            inner: std::io::Cursor<&'a [u8]>,
            seeks: usize,
        }
        impl Read for CountingCursor<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                self.inner.read(buf)
            }
        }
        impl Seek for CountingCursor<'_> {
            fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
                self.seeks += 1;
                self.inner.seek(pos)
            }
        }
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/bench/fox-fox-fd.slp");
        let slp = std::fs::read(&path).unwrap();
        let slpz = melee_slippi::slpz::compress(&slp).unwrap();
        let sections = melee_slippi::slpz::sections(&slpz).unwrap();
        assert!(sections.metadata.end <= HEAD);
        let mut cursor = CountingCursor {
            inner: std::io::Cursor::new(&slpz),
            seeks: 0,
        };
        let got = read_from(&mut cursor).unwrap();
        assert_eq!(got, read(&path).unwrap());
        assert_eq!(cursor.seeks, 1, "expected single head seek for .slpz");
    }

    /// While background indexing is active, `view()` throttles re-sorts/re-filters to
    /// [`VIEW_THROTTLE`], while user sort/search changes and indexing completion rebuild
    /// immediately using precomputed lowercased keys.
    #[test]
    fn view_throttles_while_reading_and_rebuilds_immediately_on_user_change_or_finish() {
        let mut tab = Recordings {
            entries: listing(),
            store: Store::at(None),
            search: "fox".into(),
            ..Default::default()
        };
        // Mark row 1 as actively reading so `tab.reading()` stays true during the batch.
        tab.entries[1].summary = State::Queued;
        assert_eq!(tab.view(), &[5, 2, 0]);
        // A new summary arrives while still reading: marked stale, but throttled within 250 ms.
        let new_summary = Summary {
            players: "Fox vs Falco".into(),
            stage: "Yoshi's Story".into(),
            last_frame: Some(2000),
            names: vec!["mango".into()],
            refused: None,
        };
        tab.entries[3].summary = State::Queued;
        tab.took(vec![(1, Ok(new_summary))]);
        assert!(tab.reading());
        assert!(tab.view_stale);
        assert_eq!(tab.view(), &[5, 2, 0], "throttled mid-read");
        assert!(tab.view_stale);
        // A user sort change bypasses the throttle immediately and includes the new row.
        tab.sort_by(Sort::Stage);
        assert_eq!(tab.view(), &[5, 0, 2, 1]);
        assert!(!tab.view_stale);
        // When the last queued row finishes, `view()` rebuilds immediately without waiting.
        tab.took(vec![(
            3,
            Ok(Summary {
                players: "Fox vs Sheik".into(),
                stage: "Battlefield".into(),
                last_frame: Some(1500),
                names: vec![],
                refused: None,
            }),
        )]);
        assert!(!tab.reading());
        assert_eq!(tab.view(), &[3, 5, 0, 2, 1]);
    }

    #[test]
    fn names_give_the_date() {
        assert_eq!(
            date_of_name("Game_20261008T213605.slp").as_deref(),
            Some("2026-10-08 21:36")
        );
        assert_eq!(
            date_of_name("Game_20261008T213605-1.slp").as_deref(),
            Some("2026-10-08 21:36")
        );
        assert_eq!(date_of_name("fox-fox-fd.slp"), None);
        assert_eq!(date_of_name("Game_2026100xT213605.slp"), None);
    }

    #[test]
    fn empty_and_missing_folder_do_not_spin_repaint() {
        let base = std::env::temp_dir().join(format!(
            "melee-hd-recordings-empty-test-{}",
            std::process::id()
        ));
        let empty = base.join("empty");
        let missing = base.join("missing");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&empty).unwrap();

        let mut tab = Recordings {
            store: Store::at(None),
            ..Default::default()
        };
        tab.list_sync(&empty);
        assert!(tab.error.is_none());
        assert!(tab.entries.is_empty());
        assert!(tab.view.is_empty());
        assert!(!tab.view_stale, "empty folder must clear view_stale");
        assert!(!tab.needs_repaint(), "empty folder must not spin repaint");
        // Changing sort on an empty folder still must not trigger repaint spin.
        tab.sort_by(Sort::Stage);
        assert!(!tab.needs_repaint());

        tab.list_sync(&missing);
        assert!(tab.error.is_some());
        assert!(tab.entries.is_empty());
        assert!(tab.view.is_empty());
        assert!(!tab.view_stale, "missing folder must clear view_stale");
        assert!(!tab.needs_repaint(), "missing folder must not spin repaint");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn strings_after_advances_past_values_and_caps_total_bytes() {
        let key = b"U\x04code";
        // Key-shaped bytes nested inside a single string value must not be re-scanned.
        let mut inner = Vec::new();
        for i in 0..8 {
            inner.extend_from_slice(key);
            inner.push(b'S');
            inner.push(b'U');
            inner.push(4);
            inner.extend_from_slice(format!("A#{i:02}").as_bytes());
        }
        let mut meta = Vec::new();
        meta.extend_from_slice(key);
        meta.push(b'S');
        meta.push(b'I');
        meta.extend_from_slice(&(inner.len() as u16).to_be_bytes());
        meta.extend_from_slice(&inner);
        let got = strings_after(&meta, key);
        assert_eq!(got.len(), 1);

        // Many distinct large values are capped by count and total byte budget.
        let mut big = Vec::new();
        for i in 0..32u8 {
            big.extend_from_slice(key);
            big.push(b'S');
            big.push(b'I');
            big.extend_from_slice(&512u16.to_be_bytes());
            big.push(b'A' + (i % 26));
            big.resize(big.len() + 511, b'x');
        }
        let capped = strings_after(&big, key);
        let bytes: usize = capped.iter().map(String::len).sum();
        assert!(capped.len() <= MAX_META_STRINGS);
        assert!(bytes <= MAX_META_STRING_BYTES);
    }

    #[test]
    fn list_capped_retains_newest_across_subfolders() {
        let dir = std::env::temp_dir().join(format!(
            "melee-hd-recordings-cap-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("2023-01")).unwrap();
        std::fs::create_dir_all(dir.join("2026-12")).unwrap();
        std::fs::write(dir.join("2023-01").join("Game_20230101T000001.slp"), b"").unwrap();
        std::fs::write(dir.join("2023-01").join("Game_20230101T000002.slp"), b"").unwrap();
        std::fs::write(dir.join("2026-12").join("Game_20261204T120000.slp"), b"").unwrap();
        std::fs::write(dir.join("Game_20261204T130000.slp"), b"").unwrap();

        let listed = list_capped(&dir, 2).unwrap();
        assert!(listed.truncated);
        assert_eq!(listed.total, 4);
        assert_eq!(listed.entries.len(), 2);
        assert_eq!(listed.entries[0].date, "2026-12-04 13:00");
        assert_eq!(listed.entries[1].date, "2026-12-04 12:00");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_isnt_a_replay_is_refused() {
        assert!(summarize(b"", b"").is_err());
        assert!(summarize(b"{U\x03raw[$U#l\x00\x00\x00\x10\x35", b"").is_err());
        assert!(summarize(b"hello, world, this is text", b"").is_err());
    }

    #[test]
    fn read_regular_capped_rejects_oversized_and_lister_busy_prevents_pileup() {
        let dir =
            std::env::temp_dir().join(format!("melee-hd-read-capped-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("big.slp");
        std::fs::write(&file, vec![0x42u8; 64]).unwrap();
        assert_eq!(
            read_regular_capped(&file, 64).ok().map(|b| b.len()),
            Some(64)
        );
        assert!(matches!(
            read_regular_capped(&file, 32),
            Err(ReadCappedError::TooLarge(32))
        ));
        assert!(matches!(
            read_regular_capped(&dir, 64),
            Err(ReadCappedError::NotRegular | ReadCappedError::Io(_))
        ));

        let mut recs = Recordings::default();
        recs.lister_busy
            .store(true, std::sync::atomic::Ordering::Release);
        recs.list_if_needed(&dir);
        assert!(recs.lister.is_none());
        assert_eq!(recs.lister_pending.as_deref(), Some(dir.as_path()));
        assert!(recs.needs_repaint());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn summary_length_saturates_extreme_last_frames() {
        let with = |last_frame| Summary {
            players: String::new(),
            stage: String::new(),
            last_frame,
            names: Vec::new(),
            refused: None,
        };
        assert_eq!(with(None).length(), None);
        assert_eq!(with(Some(-123)).length().as_deref(), Some("0:00"));
        assert_eq!(with(Some(3476)).length().as_deref(), Some("1:00"));
        assert_eq!(with(Some(i64::MIN)).length().as_deref(), Some("0:00"));
        let max_s = i64::MAX / 60;
        assert_eq!(
            with(Some(i64::MAX)).length().as_deref(),
            Some(format!("{}:{:02}", max_s / 60, max_s % 60).as_str())
        );
    }

    #[test]
    fn tail_truncated_slpz_is_rejected_by_summary_reader() {
        let slp = std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../data/bench/fox-fox-fd.slp"),
        )
        .expect("bench replay");
        let slpz = melee_slippi::slpz::compress(&slp).expect("compress bench replay");
        let secs = melee_slippi::slpz::sections(&slpz).expect("slpz sections");
        // Intact fixed sections and metadata, but truncated right at the compressed events offset.
        let truncated = &slpz[..secs.events];
        assert!(read_from(std::io::Cursor::new(truncated)).is_err());
        assert!(read_from(std::io::Cursor::new(&slpz)).is_ok());
    }

    #[test]
    fn unreadable_replay_entry_is_not_chosen_for_play() {
        let path = PathBuf::from("broken.slpz");
        let mut entry = Entry::new(
            path.clone(),
            "broken.slpz".into(),
            String::new(),
            None,
            false,
        );
        entry.set_summary(State::Read(Err("not a Slippi replay".to_owned())));
        assert!(entry.unplayable());
        let mut recs = Recordings::default();
        recs.entries.push(entry);
        recs.chosen = Some(path);
        assert!(
            recs.chosen().is_none(),
            "unreadable replay must not enable Play"
        );
    }

    #[test]
    fn counted_root_leading_metadata_replay_summarizes_cleanly() {
        let slp = std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../data/bench/fox-fox-fd.slp"),
        )
        .expect("bench replay");
        let bounds = melee_slippi::metadata::raw_bounds(&slp).expect("standard bench bounds");
        let raw_len = bounds.raw_len.expect("finalized raw len") as usize;
        let raw = &slp[bounds.raw_offset..bounds.raw_offset + raw_len];

        // Build a counted UBJSON root with `metadata` BEFORE `raw`.
        let mut leading = Vec::new();
        leading.extend_from_slice(b"{#U\x02");
        leading.extend_from_slice(b"U\x08metadata{");
        leading.extend_from_slice(b"U\x09lastFramel");
        leading.extend_from_slice(&1234i32.to_be_bytes());
        leading.extend_from_slice(b"U\x07netplaySU\x05Sarah");
        leading.push(b'}');
        leading.extend_from_slice(b"U\x03raw[$U#l");
        leading.extend_from_slice(&(raw.len() as u32).to_be_bytes());
        leading.extend_from_slice(raw);

        let sum = read_from(std::io::Cursor::new(&leading))
            .expect("recordings browser must accept counted-root leading-metadata replay");
        assert_eq!(sum.last_frame, Some(1234));
        assert_eq!(sum.names, vec!["Sarah"]);
        assert!(sum.stage.contains("Final Destination"), "{}", sum.stage);

        // Extend leading metadata past `HEAD` (4 KiB) so `raw` starts beyond the fast 4 KiB read.
        let pad = "x".repeat(5000);
        let mut big_leading = Vec::new();
        big_leading.extend_from_slice(b"{#U\x02");
        big_leading.extend_from_slice(b"U\x08metadata{");
        big_leading.extend_from_slice(b"U\x03padSI");
        big_leading.extend_from_slice(&(pad.len() as i16).to_be_bytes());
        big_leading.extend_from_slice(pad.as_bytes());
        big_leading.extend_from_slice(b"U\x09lastFramel");
        big_leading.extend_from_slice(&5678i32.to_be_bytes());
        big_leading.extend_from_slice(b"U\x07netplaySU\x05Sarah");
        big_leading.push(b'}');
        big_leading.extend_from_slice(b"U\x03raw[$U#l");
        big_leading.extend_from_slice(&(raw.len() as u32).to_be_bytes());
        big_leading.extend_from_slice(raw);

        let big_sum = read_from(std::io::Cursor::new(&big_leading))
            .expect("recordings browser must accept >4 KiB leading-metadata replay");
        assert_eq!(big_sum.last_frame, Some(5678));
        assert_eq!(big_sum.names, vec!["Sarah"]);
        assert!(
            big_sum.stage.contains("Final Destination"),
            "{}",
            big_sum.stage
        );

        // 3. Counting reader: a metadata-first replay whose Game Start already fits inside the
        // first 4 KiB (`HEAD`) must NOT trigger the 128 KiB header re-read.
        struct CountingCursor<'a> {
            inner: std::io::Cursor<&'a [u8]>,
            bytes_read: usize,
        }
        impl std::io::Read for CountingCursor<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let n = self.inner.read(buf)?;
                self.bytes_read += n;
                Ok(n)
            }
        }
        impl std::io::Seek for CountingCursor<'_> {
            fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
                self.inner.seek(pos)
            }
        }
        let mut small_leading = Vec::new();
        let pad_2k = "y".repeat(2000);
        small_leading.extend_from_slice(b"{#U\x02");
        small_leading.extend_from_slice(b"U\x08metadata{");
        small_leading.extend_from_slice(b"U\x03padSI");
        small_leading.extend_from_slice(&(pad_2k.len() as i16).to_be_bytes());
        small_leading.extend_from_slice(pad_2k.as_bytes());
        small_leading.extend_from_slice(b"U\x09lastFramel");
        small_leading.extend_from_slice(&42i32.to_be_bytes());
        small_leading.push(b'}');
        small_leading.extend_from_slice(b"U\x03raw[$U#l");
        small_leading.extend_from_slice(&(raw.len() as u32).to_be_bytes());
        small_leading.extend_from_slice(raw);
        let mut cc = CountingCursor {
            inner: std::io::Cursor::new(&small_leading),
            bytes_read: 0,
        };
        let small_sum = read_from(&mut cc).expect("2 KiB leading metadata replay summarizes");
        assert_eq!(small_sum.last_frame, Some(42));
        assert_eq!(
            cc.bytes_read, HEAD,
            "metadata-first replay whose Game Start fits in 4 KiB must read only HEAD"
        );

        // 4. A non-metadata leading extension key that pushes `raw` near 4 KiB so Game Start
        // crosses the 4 KiB boundary must still succeed.
        let mut ext_leading = Vec::new();
        let pad_ext = "z".repeat(4060);
        ext_leading.extend_from_slice(b"{U\x03extSI");
        ext_leading.extend_from_slice(&(pad_ext.len() as i16).to_be_bytes());
        ext_leading.extend_from_slice(pad_ext.as_bytes());
        ext_leading.extend_from_slice(b"U\x03raw[$U#l");
        ext_leading.extend_from_slice(&(raw.len() as u32).to_be_bytes());
        ext_leading.extend_from_slice(raw);
        ext_leading.extend_from_slice(b"U\x08metadata{U\x09lastFramel");
        ext_leading.extend_from_slice(&999i32.to_be_bytes());
        ext_leading.extend_from_slice(b"}}");
        let ext_sum = read_from(std::io::Cursor::new(&ext_leading))
            .expect("non-metadata leading key crossing 4 KiB Game Start must summarize");
        assert_eq!(ext_sum.last_frame, Some(999));
        assert!(
            ext_sum.stage.contains("Final Destination"),
            "{}",
            ext_sum.stage
        );

        // 5. A declared UBJSON `raw` span shorter than Game Start must never read past `raw` into
        // trailing bytes (whether inside `HEAD` or across the `HEAD` boundary).
        let mut short_raw = Vec::new();
        short_raw.extend_from_slice(b"{U\x03raw[$U#l");
        let short_len = 64u32;
        short_raw.extend_from_slice(&short_len.to_be_bytes());
        short_raw.extend_from_slice(&raw[..short_len as usize]);
        // Append the remaining Game Start bytes immediately after declared `raw` as fake trailing
        // bytes: if `raw` is not clipped to `short_len`, `summarize` would mistakenly parse them.
        short_raw.extend_from_slice(&raw[short_len as usize..]);
        assert!(
            read_from(std::io::Cursor::new(&short_raw)).is_err(),
            "declared raw span shorter than Game Start must fail rather than reading trailing bytes"
        );

        // 6. A bare event stream (`at == 0`) with a >4 KiB Game Start payload must summarize.
        let orig_table_len = usize::from(raw[1]);
        let orig_gs_at = 1 + orig_table_len;
        assert_eq!(raw[orig_gs_at], GAME_START);
        let orig_gs_size = raw_game_start_needed(raw).unwrap() - orig_gs_at - 1;
        let padded_gs_size: u16 = 5000;
        let mut big_bare = Vec::new();
        big_bare.extend_from_slice(&raw[..orig_gs_at]);
        // Patch the GAME_START size in the payload-sizes table to 5000 bytes.
        for entry in big_bare[2..1 + orig_table_len].as_chunks_mut::<3>().0 {
            if entry[0] == GAME_START {
                entry[1..3].copy_from_slice(&padded_gs_size.to_be_bytes());
            }
        }
        big_bare.push(GAME_START);
        big_bare.extend_from_slice(&raw[orig_gs_at + 1..orig_gs_at + 1 + orig_gs_size]);
        big_bare.resize(
            big_bare.len() + usize::from(padded_gs_size) - orig_gs_size,
            0,
        );
        let bare_sum = read_from(std::io::Cursor::new(&big_bare))
            .expect("bare event stream with >4 KiB Game Start must summarize");
        assert!(
            bare_sum.stage.contains("Final Destination"),
            "{}",
            bare_sum.stage
        );

        // 7. A UBJSON file whose payload-sizes table straddles `HEAD` (4 KiB) AND whose Game Start
        // exceeds 4 KiB must still summarize cleanly via the bounded second read.
        let mut straddle = Vec::new();
        // Push `raw` to start at byte 4094 (inside 4 KiB, with the payload-sizes table straddling
        // 4096): 10-byte `{U\x03extSI` + 2-byte length + `pad_len` + 14-byte `U\x03raw[$U#l` + len.
        straddle.extend_from_slice(b"{U\x03extSI");
        let pad_len: usize = 4094 - 10 - 14;
        straddle.extend_from_slice(&(pad_len as i16).to_be_bytes());
        straddle.extend(std::iter::repeat_n(b'p', pad_len));
        straddle.extend_from_slice(b"U\x03raw[$U#l");
        straddle.extend_from_slice(&(big_bare.len() as u32).to_be_bytes());
        assert_eq!(straddle.len(), 4094);
        straddle.extend_from_slice(&big_bare);
        straddle.extend_from_slice(b"U\x08metadata{U\x09lastFramel");
        straddle.extend_from_slice(&777i32.to_be_bytes());
        straddle.extend_from_slice(b"}}");
        let straddle_sum = read_from(std::io::Cursor::new(&straddle))
            .expect("straddling payload table with >4 KiB Game Start must summarize");
        assert_eq!(straddle_sum.last_frame, Some(777));
        assert!(
            straddle_sum.stage.contains("Final Destination"),
            "{}",
            straddle_sum.stage
        );

        // 8. Recordings summary must apply the same empty-nametag normalization as
        // `Settings::from_replay`: an out-of-range nametag index with an empty nametag string is
        // normalized to 0x78 (accepted), whereas with a non-empty nametag string it is refused.
        let mut empty_tag_slp = raw.to_vec();
        let gs_payload_at = orig_gs_at + 1;
        let p0_at = gs_payload_at + INFO_AT + 0x60;
        empty_tag_slp[p0_at + 1] = 0; // Human
        empty_tag_slp[p0_at + 10] = 0x79; // out of range
        // Zero port 0's 16-byte nametag string in GAME_START (offset: 4 + 0x138 + 4 + 32 = 352).
        let tag0_at = gs_payload_at
            + 4
            + INFO_SIZE
            + 4
            + if empty_tag_slp[gs_payload_at] >= 1 {
                32
            } else {
                0
            };
        empty_tag_slp[tag0_at..tag0_at + 16].fill(0);
        let empty_sum = summarize(&empty_tag_slp, &[]).expect("summarizes");
        assert!(
            empty_sum.refused.is_none(),
            "empty nametag string must normalize to 0x78 matching playback: {:?}",
            empty_sum.refused
        );
        let mut nonempty_tag_slp = empty_tag_slp.clone();
        nonempty_tag_slp[tag0_at..tag0_at + 2].copy_from_slice(&0x8260u16.to_be_bytes());
        let nonempty_sum = summarize(&nonempty_tag_slp, &[]).expect("summarizes");
        assert!(
            nonempty_sum
                .refused
                .as_deref()
                .is_some_and(|s| s.contains("invalid nametag")),
            "non-empty out-of-range nametag must be refused: {:?}",
            nonempty_sum.refused
        );
    }

    #[test]
    fn stats_overall_view_aligns_columns_and_never_overlaps_wrapped_labels() {
        use melee_slippi::stats::{
            ActionCounts, CountRatio, EndMethod, InputCounts, MatchRules, MatchStats, PlayerStats,
        };

        fn sample_player(port: u8, name: &str, kills: u32, dmg: f64) -> PlayerStats {
            PlayerStats {
                port,
                character_kind: 2, // Fox
                cpu_level: None,
                team_id: port,
                display_name: name.to_owned(),
                start_stocks: 4,
                end_stocks: 2,
                end_percent: 40.0,
                kills,
                deaths: 2,
                self_destructs: 0,
                damage_done: dmg,
                damage_taken: 250.0,
                avg_death_percent: Some(110.0),
                conversion_count: 10,
                opening_conversion_rate: CountRatio {
                    count: 7,
                    total: 12,
                },
                openings_per_kill: Some(3.0),
                damage_per_opening: Some(21.9),
                neutral_wins: CountRatio {
                    count: 10,
                    total: 15,
                },
                counter_hits: CountRatio { count: 2, total: 6 },
                beneficial_trades: CountRatio { count: 0, total: 0 },
                input_counts: InputCounts::default(),
                inputs_per_minute: 629.4,
                digital_inputs_per_minute: 314.4,
                actions: ActionCounts {
                    wavedash_count: 45,
                    waveland_count: 12,
                    dash_dance_count: 49,
                    ledgegrab_count: 17,
                    l_cancel_success: 10,
                    l_cancel_fail: 0,
                    ..ActionCounts::default()
                },
            }
        }

        fn collect_texts(shape: &egui::Shape, out: &mut Vec<(String, egui::Rect)>) {
            match shape {
                egui::Shape::Text(ts) => {
                    out.push((
                        ts.galley.text().to_owned(),
                        ts.galley.rect.translate(ts.pos.to_vec2()),
                    ));
                }
                egui::Shape::Vec(v) => {
                    for s in v {
                        collect_texts(s, out);
                    }
                }
                _ => {}
            }
        }

        for players in [
            vec![
                sample_player(0, "fox_d3_cancer12", 4, 263.2),
                sample_player(1, "fox_d3_control3", 2, 274.5),
            ],
            vec![
                sample_player(0, "FOX#001", 5, 412.6),
                sample_player(1, "MRT#002", 3, 388.0),
                sample_player(2, "FLC#003", 4, 351.4),
                sample_player(3, "SHK#004", 2, 294.2),
            ],
        ] {
            let n = players.len();
            let stats = MatchStats {
                stage_kind: 32,
                version: [3, 18, 0, 0],
                rules: MatchRules::SlippiVersion {
                    version: [3, 18, 0, 0],
                    unrecognized_codes: false,
                    pal: false,
                },
                first_frame: -123,
                last_frame: 6000,
                playable_frames: 6000,
                end_method: EndMethod::Game,
                lras_initiator: None,
                game_complete: true,
                players,
                stocks: Vec::new(),
                stock_losses: Vec::new(),
                conversions: Vec::new(),
                combos: Vec::new(),
            };

            let ctx = egui::Context::default();
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(600.0, 900.0),
                )),
                ..Default::default()
            };
            let out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    stats_overall_view(ui, &stats, 514.0);
                });
            });

            let mut texts = Vec::new();
            for cs in &out.shapes {
                collect_texts(&cs.shape, &mut texts);
            }
            let find = |needle: &str| -> egui::Rect {
                texts
                    .iter()
                    .find(|(t, _)| t == needle)
                    .unwrap_or_else(|| panic!("missing painted text {needle:?} in {n}P stats"))
                    .1
            };

            // Wrapped multi-line Neutral Actions label must sit strictly above the GENERAL header.
            let wd = find(crate::text::Text::StatsRowNeutralActions.get());
            let general = find(&crate::text::Text::StatsGroupGeneral.get().to_uppercase());
            assert!(
                wd.max.y + 4.0 < general.min.y,
                "{n}P wrapped label overlapped GENERAL header: wd={wd:?}, general={general:?}"
            );

            // Row label and values must share the exact same vertical center (no baseline drift).
            let kills_lbl = find(crate::text::Text::StatsRowKills.get());
            let p1_kills = find(if n == 2 { "4" } else { "5" });
            assert!(
                (kills_lbl.center().y - p1_kills.center().y).abs() < 0.75,
                "{n}P Kills label and value vertically misaligned: lbl={kills_lbl:?}, val={p1_kills:?}"
            );

            // Values in the same player column must share a crisp right edge.
            if n == 2 {
                let p1_dmg = find("263.2");
                let p2_dmg = find("274.5");
                let p2_kills = find("2");
                assert!(
                    (p1_kills.max.x - p1_dmg.max.x).abs() < 1.0,
                    "P1 values not right-aligned: kills={p1_kills:?}, dmg={p1_dmg:?}"
                );
                assert!(
                    (p2_kills.max.x - p2_dmg.max.x).abs() < 1.0,
                    "P2 values not right-aligned: kills={p2_kills:?}, dmg={p2_dmg:?}"
                );
            }
        }
    }
}
