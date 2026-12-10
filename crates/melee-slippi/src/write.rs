// SPDX-License-Identifier: GPL-3.0-or-later

//! Writing a match's recording (`melee_sim::game::record`) as a `.slp` file: the UBJSON object
//! Slippi Dolphin writes, the raw event stream and then the metadata.

use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use melee_sim::game::record::{Recorder, Setup};

use crate::metadata::key;
use crate::replay::Replay;
#[cfg(test)]
use crate::replay::event;

/// Slippi netplay player identity written under `metadata.players.<port>.names`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlayerNames {
    /// Display name (`names.netplay`).
    pub netplay: String,
    /// Connect code (`names.code`, e.g. `"FOX#123"`).
    pub code: String,
}

/// What the metadata element holds.
#[derive(Clone, Debug)]
pub struct Metadata {
    /// When the match started (`startAt`, written in UTC).
    pub start_at: SystemTime,
    /// The last frame recorded (`lastFrame`).
    pub last_frame: i32,
    /// For each port with a player, the frames it was each internal character
    /// (`players.N.characters`).
    pub characters: [Vec<(u8, u32)>; 4],
    /// Optional online netplay display name and connect code per port (`players.N.names`).
    pub player_names: Option<Box<[Option<PlayerNames>; 4]>>,
    /// What played the match (`playedOn`).
    pub played_on: String,
    /// The unlocks a Vanilla match read (melee-hd's own key, `unlocks`).
    pub unlocks: Option<melee_sim::game::gm::Unlocks>,
    /// Why the match may not play back exactly (melee-hd's own key, `playbackNote`): the
    /// display-phase reads of design call 9 (`Recorder::playback_note`).
    pub playback_note: Option<String>,
}

impl Metadata {
    /// The metadata of a recording made by melee-hd, started at `start_at`.
    pub fn of(r: &Recorder, start_at: SystemTime) -> Metadata {
        Metadata {
            start_at,
            last_frame: r
                .last_frame()
                .unwrap_or(melee_sim::game::record::FIRST_FRAME - 1),
            characters: core::array::from_fn(|p| r.characters(p).to_vec()),
            player_names: None,
            played_on: "melee-hd".into(),
            unlocks: r.unlocks().copied(),
            playback_note: r.playback_note(),
        }
    }
}

/// Maximum raw stream length representable in a `.slp` file's UBJSON signed 32-bit length (`l`).
pub const MAX_RAW_LEN: usize = i32::MAX as usize;

fn check_raw_len(len: usize) -> io::Result<i32> {
    i32::try_from(len).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "raw replay stream length {len} exceeds UBJSON signed 32-bit limit ({MAX_RAW_LEN})"
            ),
        )
    })
}

/// A `.slp` file: `raw`, a raw event stream, and the metadata. Returns [`io::ErrorKind::InvalidInput`]
/// if `raw` exceeds [`MAX_RAW_LEN`] (the UBJSON signed 32-bit `l` container count limit).
pub fn try_slp(raw: &[u8], meta: &Metadata) -> io::Result<Vec<u8>> {
    let raw_len = check_raw_len(raw.len())?;
    let mut o = Vec::with_capacity(raw.len().saturating_add(512));
    o.push(b'{');
    key(&mut o, "raw");
    o.extend_from_slice(b"[$U#l");
    o.extend_from_slice(&raw_len.to_be_bytes());
    o.extend_from_slice(raw);
    key(&mut o, "metadata");
    o.push(b'{');
    key(&mut o, "startAt");
    string(&mut o, &iso8601(meta.start_at));
    key(&mut o, "lastFrame");
    o.push(b'l');
    o.extend_from_slice(&meta.last_frame.to_be_bytes());
    key(&mut o, "players");
    o.push(b'{');
    for (port, chars) in meta.characters.iter().enumerate() {
        if chars.is_empty() {
            continue;
        }
        key(&mut o, &port.to_string());
        o.push(b'{');
        key(&mut o, "names");
        if let Some(names) = meta.player_names.as_deref().and_then(|n| n[port].as_ref()) {
            o.push(b'{');
            if !names.netplay.is_empty() {
                key(&mut o, "netplay");
                string(&mut o, &names.netplay);
            }
            if !names.code.is_empty() {
                key(&mut o, "code");
                string(&mut o, &names.code);
            }
            o.push(b'}');
        } else {
            o.extend_from_slice(b"{}");
        }
        key(&mut o, "characters");
        o.push(b'{');
        for &(kind, frames) in chars {
            key(&mut o, &kind.to_string());
            o.push(b'l');
            o.extend_from_slice(&(frames as i32).to_be_bytes());
        }
        o.extend_from_slice(b"}}");
    }
    o.push(b'}');
    key(&mut o, "playedOn");
    string(&mut o, &meta.played_on);
    if let Some(u) = &meta.unlocks {
        crate::metadata::write_unlocks(&mut o, u);
    }
    if let Some(n) = &meta.playback_note {
        key(&mut o, "playbackNote");
        string(&mut o, n);
    }
    o.extend_from_slice(b"}}");
    Ok(o)
}

/// A `.slp` file: `raw`, a raw event stream, and the metadata.
///
/// Panics if `raw.len()` exceeds [`MAX_RAW_LEN`]; use [`try_slp`] to handle oversized streams.
pub fn slp(raw: &[u8], meta: &Metadata) -> Vec<u8> {
    try_slp(raw, meta).expect("raw replay stream fits UBJSON signed 32-bit length")
}

/// A recorder's `.slp` file, its match started at `start_at`.
pub fn recording(r: &Recorder, start_at: SystemTime) -> Vec<u8> {
    slp(r.raw(), &Metadata::of(r, start_at))
}

/// Removes the temp file on drop unless disarmed after a successful rename.
struct TempGuard {
    path: PathBuf,
    active: bool,
}

impl TempGuard {
    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Writes `bytes` to `path` without overwriting an existing file: returns
/// [`io::ErrorKind::AlreadyExists`] if another writer already created `path`. Uses an atomic
/// `hard_link` from a synced temp file where supported, falling back to `create_new` + `sync_all`
/// (removing the partial file on error) on filesystems without hard links (e.g. FAT32/exFAT).
pub fn write_atomic_new(path: impl AsRef<Path>, bytes: &[u8]) -> io::Result<()> {
    write_atomic_inner(path.as_ref(), bytes, false)
}

/// Writes `bytes` (a `.slp` or `.slpz` replay) to `path` crash-safely: creates a unique sibling
/// temp file in the destination directory, writes all bytes, calls `sync_all`, closes the handle,
/// and atomically replaces `path`. On any error the temp file is removed and any pre-existing
/// `path` is left intact.
pub fn write_atomic(path: impl AsRef<Path>, bytes: &[u8]) -> io::Result<()> {
    write_atomic_inner(path.as_ref(), bytes, true)
}

fn write_atomic_inner(path: &Path, bytes: &[u8], replace: bool) -> io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let file_name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))?;
    let dir = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let pid = std::process::id();

    let (tmp_path, file) = loop {
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut name = OsString::from(".");
        name.push(file_name);
        name.push(format!(".{pid}.{seq}.tmp"));
        let candidate = dir.join(name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(f) => break (candidate, f),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    };

    // Guard declared before the write block so `file` is always closed before cleanup.
    let mut guard = TempGuard {
        path: tmp_path,
        active: true,
    };
    {
        let mut file = file;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    if replace {
        rename_with_retry(&guard.path, path)?;
        guard.disarm();
    } else {
        match std::fs::hard_link(&guard.path, path) {
            Ok(()) => {
                // Leave guard active so the temp link is removed cleanly on drop.
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Err(e),
            Err(e) if is_hard_link_unsupported(&e) => {
                // Filesystems or mounts without hard links (e.g. FAT32/exFAT/SMB/FUSE): publish
                // the already-synced temp file atomically via a no-clobber rename first, falling
                // back to `create_new` only when the kernel/filesystem also rejects exclusive rename.
                match rename_no_clobber_with_retry(&guard.path, path) {
                    Ok(()) => {
                        guard.disarm();
                    }
                    Err(err) if err.kind() == io::ErrorKind::AlreadyExists => return Err(err),
                    Err(err) if is_no_clobber_rename_unsupported(&err) => {
                        let mut f = OpenOptions::new().write(true).create_new(true).open(path)?;
                        if let Err(werr) = f.write_all(bytes).and_then(|()| f.sync_all()) {
                            drop(f);
                            let _ = std::fs::remove_file(path);
                            return Err(werr);
                        }
                    }
                    Err(err) => return Err(err),
                }
            }
            Err(e) => return Err(e),
        }
    }
    #[cfg(unix)]
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

/// Whether a `hard_link` error means the target filesystem or mount does not support hard links
/// (including Windows FAT32/exFAT `ERROR_INVALID_FUNCTION` = 1 and SMB `ERROR_NOT_SUPPORTED` = 50,
/// which `std` maps to `ErrorKind::Uncategorized`).
fn is_hard_link_unsupported(e: &io::Error) -> bool {
    if matches!(
        e.kind(),
        io::ErrorKind::Unsupported
            | io::ErrorKind::PermissionDenied
            | io::ErrorKind::CrossesDevices
    ) {
        return true;
    }
    #[cfg(target_os = "macos")]
    if matches!(e.raw_os_error(), Some(1 | 18 | 45 | 78 | 102)) {
        return true;
    }
    #[cfg(target_os = "linux")]
    if matches!(e.raw_os_error(), Some(1 | 18 | 38 | 95)) {
        return true;
    }
    #[cfg(windows)]
    if matches!(e.raw_os_error(), Some(1 | 50)) {
        return true;
    }
    false
}

fn is_no_clobber_rename_unsupported(e: &io::Error) -> bool {
    if e.kind() == io::ErrorKind::Unsupported {
        return true;
    }
    #[cfg(target_os = "linux")]
    if matches!(e.raw_os_error(), Some(22 | 38 | 95)) {
        return true;
    }
    #[cfg(target_os = "macos")]
    if matches!(e.raw_os_error(), Some(22 | 45 | 78 | 102)) {
        return true;
    }
    false
}

fn rename_no_clobber_with_retry(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        const ERROR_SHARING_VIOLATION: i32 = 32;
        const ERROR_LOCK_VIOLATION: i32 = 33;
        let retryable = |e: &io::Error| {
            e.kind() == io::ErrorKind::PermissionDenied
                || matches!(
                    e.raw_os_error(),
                    Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)
                )
        };
        let mut last_err = None;
        for delay_ms in [0u64, 20, 40, 80, 160] {
            if delay_ms > 0 {
                std::thread::sleep(std::time::Duration::from_millis(delay_ms));
            }
            match rename_no_clobber_once(from, to) {
                Ok(()) => return Ok(()),
                Err(e) if retryable(&e) => last_err = Some(e),
                Err(e) => return Err(e),
            }
        }
        Err(last_err.expect("loop ran at least once"))
    }
    #[cfg(not(windows))]
    {
        rename_no_clobber_once(from, to)
    }
}

fn rename_no_clobber_once(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
        }
        let from_w: Vec<u16> = from.as_os_str().encode_wide().chain([0]).collect();
        let to_w: Vec<u16> = to.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: Both pointers are valid NUL-terminated UTF-16 strings; flags = 0 forbids
        // replacing an existing destination (failing with ERROR_ALREADY_EXISTS / ERROR_FILE_EXISTS).
        let ok = unsafe { MoveFileExW(from_w.as_ptr(), to_w.as_ptr(), 0) };
        if ok != 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if matches!(err.raw_os_error(), Some(80 | 183)) {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, err));
        }
        Err(err)
    }
    #[cfg(target_os = "linux")]
    {
        use std::ffi::{CString, c_char, c_int, c_uint};
        use std::os::unix::ffi::OsStrExt;
        const AT_FDCWD: c_int = -100;
        const RENAME_NOREPLACE: c_uint = 1;
        unsafe extern "C" {
            fn renameat2(
                olddirfd: c_int,
                oldpath: *const c_char,
                newdirfd: c_int,
                newpath: *const c_char,
                flags: c_uint,
            ) -> c_int;
        }
        let from_c = CString::new(from.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL byte in path"))?;
        let to_c = CString::new(to.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL byte in path"))?;
        // SAFETY: Valid NUL-terminated C strings passed to `renameat2(..., RENAME_NOREPLACE)`.
        let rc = unsafe {
            renameat2(
                AT_FDCWD,
                from_c.as_ptr(),
                AT_FDCWD,
                to_c.as_ptr(),
                RENAME_NOREPLACE,
            )
        };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    #[cfg(target_os = "macos")]
    {
        use std::ffi::{CString, c_char, c_int, c_uint};
        use std::os::unix::ffi::OsStrExt;
        const RENAME_EXCL: c_uint = 0x0000_0004;
        unsafe extern "C" {
            fn renamex_np(from: *const c_char, to: *const c_char, flags: c_uint) -> c_int;
        }
        let from_c = CString::new(from.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL byte in path"))?;
        let to_c = CString::new(to.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL byte in path"))?;
        // SAFETY: Valid NUL-terminated C strings passed to `renamex_np(..., RENAME_EXCL)`.
        let rc = unsafe { renamex_np(from_c.as_ptr(), to_c.as_ptr(), RENAME_EXCL) };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = (from, to);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "exclusive rename unavailable",
        ))
    }
}

fn rename_with_retry(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        const ERROR_SHARING_VIOLATION: i32 = 32;
        const ERROR_LOCK_VIOLATION: i32 = 33;
        let retryable = |e: &io::Error| {
            e.kind() == io::ErrorKind::PermissionDenied
                || matches!(
                    e.raw_os_error(),
                    Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)
                )
        };
        let mut last_err = None;
        for delay_ms in [0u64, 20, 40, 80, 160] {
            if delay_ms > 0 {
                std::thread::sleep(std::time::Duration::from_millis(delay_ms));
            }
            match std::fs::rename(from, to) {
                Ok(()) => return Ok(()),
                Err(e) if retryable(&e) => last_err = Some(e),
                Err(e) => return Err(e),
            }
        }
        Err(last_err.expect("loop ran at least once"))
    }
    #[cfg(not(windows))]
    {
        std::fs::rename(from, to)
    }
}

fn string(o: &mut Vec<u8>, s: &str) {
    o.push(b'S');
    key(o, s);
}

/// `YYYY-MM-DDTHH:MM:SSZ`, as Slippi writes `startAt`.
pub fn iso8601(t: SystemTime) -> String {
    let [y, mo, d, h, mi, s] = civil(t);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

/// A time's UTC date and time of day: year, month, day, hours, minutes, seconds.
pub fn civil(t: SystemTime) -> [u32; 6] {
    let secs = t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Howard Hinnant's days-to-civil.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    [
        y as u32,
        m as u32,
        d as u32,
        (rem / 3600) as u32,
        (rem / 60 % 60) as u32,
        (rem % 60) as u32,
    ]
}

/// Slippi's file name for a match started at this date and time of day:
/// `Game_YYYYMMDDTHHMMSS.slp`.
pub fn file_name([y, mo, d, h, mi, s]: [u32; 6]) -> String {
    format!("Game_{y:04}{mo:02}{d:02}T{h:02}{mi:02}{s:02}.slp")
}

/// What a recording of a replay's match reads from outside it, from the replay: the code list
/// it ran, its players' nametags, the PAL and frozen Pokémon Stadium toggles and the language,
/// and whether it carries a Vanilla match's unlocks.
pub fn setup(r: &Replay) -> Setup {
    Setup {
        codes: r.gecko_codes.clone(),
        nametags: r.nametags,
        pal: r.is_pal != 0,
        frozen_ps: r.is_frozen_ps != 0,
        language: r.language,
        unlocks: r.unlocks.is_some(),
        unlocks_differ: false,
        scene: None,
        ..Setup::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn write_atomic_new_refuses_to_overwrite_existing_file() {
        let dir =
            std::env::temp_dir().join(format!("melee-slippi-atomic-new-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("Game_20261204T000000.slp");
        write_atomic_new(&p, b"first").unwrap();
        let err = write_atomic_new(&p, b"second").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&p).unwrap(), b"first");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dates() {
        let t = UNIX_EPOCH + Duration::from_secs(1_529_653_979);
        assert_eq!(iso8601(t), "2018-06-22T07:52:59Z");
        assert_eq!(iso8601(UNIX_EPOCH), "1970-01-01T00:00:00Z");
        let leap = UNIX_EPOCH + Duration::from_secs(951_782_400);
        assert_eq!(iso8601(leap), "2000-02-29T00:00:00Z");
        assert_eq!(file_name(civil(t)), "Game_20180622T075259.slp");
    }

    #[test]
    fn file_reads_back() {
        let raw = [event::PAYLOAD_SIZES, 4, event::GAME_END, 0, 6];
        let meta = Metadata {
            start_at: UNIX_EPOCH,
            last_frame: 100,
            characters: [vec![(1, 224)], vec![], vec![(18, 3), (19, 221)], vec![]],
            player_names: Default::default(),
            played_on: "melee-hd".into(),
            unlocks: None,
            playback_note: None,
        };
        let file = slp(&raw, &meta);
        assert_eq!(crate::replay::raw_events(&file).unwrap(), raw);
        let tail = &file[15 + raw.len()..];
        assert!(tail.starts_with(b"U\x08metadata{U\x07startAtSU\x141970-01-01T00:00:00Z"));
        assert!(tail.ends_with(b"U\x08playedOnSU\x08melee-hd}}"));
        assert_eq!(crate::metadata::unlocks(&file), None);
        assert_eq!(
            crate::metadata::played_on(&file).as_deref(),
            Some("melee-hd")
        );
    }

    /// A match whose display-phase reads went either way (design call 9) says so in its
    /// metadata, after `playedOn`; Slippi's parsers skip the key.
    #[test]
    fn a_playback_note_goes_in_the_metadata() {
        let raw = [event::PAYLOAD_SIZES, 4, event::GAME_END, 0, 6];
        let meta = Metadata {
            start_at: UNIX_EPOCH,
            last_frame: 100,
            characters: [vec![(1, 224)], vec![], vec![], vec![]],
            player_names: Default::default(),
            played_on: "melee-hd".into(),
            unlocks: None,
            playback_note: Some("may not play back exactly".into()),
        };
        let file = slp(&raw, &meta);
        assert_eq!(crate::replay::raw_events(&file).unwrap(), raw);
        assert!(file.ends_with(
            b"U\x08playedOnSU\x08melee-hdU\x0cplaybackNoteSU\x19may not play back exactly}}"
        ));
    }

    /// The Slippi ruleset's list as Slippi's playback takes it from a recording: the 16 unlock
    /// and message writes left out (playback runs its own), and the 27 codes left make 3.19's
    /// online rules.
    #[test]
    fn the_ruleset_list_plays_back_as_3_19() {
        use melee_sim::game::slippi::parse_codes;
        use melee_sim::game::state::Rules;
        let list = Setup::slippi().codes;
        let applied = parse_codes(&crate::playback::playback_codes(&list));
        assert_eq!(parse_codes(&list).len(), 43);
        assert_eq!(applied.len(), 27);
        assert_eq!(Rules::from_codes(&applied), Ok(Rules::slippi_online()));
    }

    /// A Vanilla match's unlocks go into the metadata and read back whole; Slippi's own
    /// parsers skip the key, which the file's UBJSON keeps well formed.
    #[test]
    fn unlocks_read_back() {
        use melee_sim::game::gm::Unlocks;
        let raw = [event::PAYLOAD_SIZES, 4, event::GAME_END, 0, 6];
        let u = Unlocks {
            characters: 0x0405,
            stages: 0x7FF,
            language: 0,
            records: 0x0200_0001,
            trophy_11a: 2,
            codes: melee_sim::game::gm::code::TROPHIES_ALL,
        };
        let meta = Metadata {
            start_at: UNIX_EPOCH,
            last_frame: 100,
            characters: [vec![(1, 224)], vec![], vec![], vec![]],
            player_names: Default::default(),
            played_on: "melee-hd".into(),
            unlocks: Some(u),
            playback_note: None,
        };
        let file = slp(&raw, &meta);
        assert_eq!(crate::metadata::unlocks(&file), Some(u));
        assert!(file.ends_with(b"U\x05codesl\x00\x00\x10\x00}}}"));
    }

    #[test]
    fn long_metadata_strings_round_trip() {
        let raw = [event::PAYLOAD_SIZES, 4, event::GAME_END, 0, 6];
        let long_note = "note ".repeat(80);
        let long_played_on = "p".repeat(300);
        let meta = Metadata {
            start_at: UNIX_EPOCH,
            last_frame: 10,
            characters: [vec![], vec![], vec![], vec![]],
            player_names: Default::default(),
            played_on: long_played_on.clone(),
            unlocks: None,
            playback_note: Some(long_note),
        };
        let file = slp(&raw, &meta);
        assert_eq!(
            crate::metadata::played_on(&file).as_deref(),
            Some(long_played_on.as_str())
        );
    }

    #[test]
    fn write_atomic_round_trips_slp_and_cleans_up_on_error() {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "melee-slippi-atomic-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let tmp_count = || {
            std::fs::read_dir(&dir)
                .unwrap()
                .filter_map(|e| e.ok())
                .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
                .count()
        };

        let raw = [event::PAYLOAD_SIZES, 4, event::GAME_END, 0, 6];
        let meta1 = Metadata {
            start_at: UNIX_EPOCH,
            last_frame: 10,
            characters: [vec![], vec![], vec![], vec![]],
            player_names: Default::default(),
            played_on: "melee-hd".into(),
            unlocks: None,
            playback_note: None,
        };
        let meta2 = Metadata {
            last_frame: 25,
            played_on: "melee-hd-v2".into(),
            ..meta1.clone()
        };
        let bytes1 = slp(&raw, &meta1);
        let bytes2 = slp(&raw, &meta2);
        let path = dir.join("Game_20260101T000000.slp");

        write_atomic(&path, &bytes1).unwrap();
        assert_eq!(
            crate::metadata::played_on(&std::fs::read(&path).unwrap()).as_deref(),
            Some("melee-hd")
        );
        write_atomic(&path, &bytes2).unwrap();
        assert_eq!(
            crate::metadata::played_on(&std::fs::read(&path).unwrap()).as_deref(),
            Some("melee-hd-v2")
        );
        assert_eq!(tmp_count(), 0);

        // Missing parent directory fails without modifying existing target.
        let missing = dir.join("missing").join("replay.slp");
        assert_eq!(
            write_atomic(&missing, &bytes1).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert_eq!(std::fs::read(&path).unwrap(), bytes2);
        assert_eq!(tmp_count(), 0);

        // Target is an existing directory: rename fails and cleans up temp file.
        let target_dir = dir.join("as-dir");
        std::fs::create_dir(&target_dir).unwrap();
        assert!(write_atomic(&target_dir, &bytes1).is_err());
        assert!(target_dir.is_dir());
        assert_eq!(tmp_count(), 0);

        // Empty path fails with InvalidInput.
        assert_eq!(
            write_atomic(Path::new(""), &bytes1).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn raw_len_limit_rejects_above_signed_i32_max() {
        assert_eq!(check_raw_len(0).unwrap(), 0);
        assert_eq!(check_raw_len(MAX_RAW_LEN).unwrap(), i32::MAX);
        assert_eq!(
            check_raw_len(MAX_RAW_LEN + 1).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn rename_no_clobber_moves_or_rejects_existing() {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "melee-slippi-nocl-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let src = dir.join("src.tmp");
        let dst = dir.join("dst.slp");
        std::fs::write(&src, b"fresh").unwrap();
        match rename_no_clobber_with_retry(&src, &dst) {
            Ok(()) => {
                assert!(!src.exists());
                assert_eq!(std::fs::read(&dst).unwrap(), b"fresh");
            }
            Err(e) if is_no_clobber_rename_unsupported(&e) => {
                let _ = std::fs::remove_dir_all(&dir);
                return;
            }
            Err(e) => panic!("unexpected exclusive rename error: {e}"),
        }

        let src2 = dir.join("src2.tmp");
        std::fs::write(&src2, b"clobber").unwrap();
        let err = rename_no_clobber_with_retry(&src2, &dst).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&dst).unwrap(), b"fresh");
        assert!(src2.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn metadata_serializes_online_player_names_and_connect_codes() {
        let mut meta = Metadata {
            start_at: UNIX_EPOCH,
            last_frame: 10,
            characters: [vec![(2, 134)], vec![(9, 134)], Vec::new(), Vec::new()],
            player_names: Some(Box::new([
                Some(PlayerNames {
                    netplay: "PlayerOne".to_owned(),
                    code: "ONE#123".to_owned(),
                }),
                Some(PlayerNames {
                    netplay: "PlayerTwo".to_owned(),
                    code: "TWO#456".to_owned(),
                }),
                None,
                None,
            ])),
            played_on: "dolphin".to_owned(),
            unlocks: None,
            playback_note: None,
        };
        let bytes = try_slp(&[], &meta).expect("valid slp");
        assert!(bytes.windows(b"PlayerOne".len()).any(|w| w == b"PlayerOne"));
        assert!(bytes.windows(b"ONE#123".len()).any(|w| w == b"ONE#123"));
        assert!(bytes.windows(b"PlayerTwo".len()).any(|w| w == b"PlayerTwo"));
        assert!(bytes.windows(b"TWO#456".len()).any(|w| w == b"TWO#456"));
        // Empty player_names keeps `{}` unchanged.
        meta.player_names = None;
        let plain = try_slp(&[], &meta).expect("plain slp");
        assert!(!plain.windows(b"netplay".len()).any(|w| w == b"netplay"));
    }
}
