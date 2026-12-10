//! Slippi Dolphin's playback command line and comm file (docs/milestone-7.md, task 13): the
//! file `-i comm.json` names, which tools that drive Slippi Dolphin's playback write
//! (Slippi Launcher, slp2mp4 and its kind; Slippi's `COMM_SPEC.md`), read and followed as the
//! playback Dolphin follows it, and the `--cout` lines it prints as it plays.
//!
//! **What is followed** is the playback Dolphin's own code (Ishiiruka's `SlippiReplayComm.cpp`
//! and `EXI_DeviceSlippi.cpp`'s `prepareIsFileReady` and `prepareFrameData`), checked against
//! the copied playback Dolphin 3.7.0 (`-i play.json -b -e ISO --cout`, docs/player.md's
//! "Slippi Dolphin's command line"):
//!
//! - The file is read again whenever its modified time changes ([`Comm::load`]): `mode`
//!   (`normal`, `mirror` or `queue`), `replay`, `startFrame` (-123 by default), `endFrame`
//!   (`i32::MAX`), `commandId`, `outputOverlayFiles`, `isRealTimeMode`, `shouldResync`,
//!   `rollbackDisplayMethod`, `gameStation`, and in queue mode `queue`, each entry's `path`,
//!   `startFrame`, `endFrame`, `gameStartAt` and `gameStation`. A file that isn't JSON resets
//!   the settings (a bare string is the replay's path); a field of the wrong type is refused the
//!   same way, where the playback Dolphin's JSON library throws and it stops.
//! - A replay is new ([`Comm::is_new_replay`]) when its path, the `commandId` or the queue's
//!   front entry changed; a new one ends the replay playing at its next frame.
//! - Each replay loaded prints `[FILE_PATH]`, `[LRAS]` when the game ended by LRAS or wasn't
//!   ended, `[PLAYBACK_START_FRAME]`, `[GAME_END_FRAME]` (the last frame the file holds) and
//!   `[PLAYBACK_END_FRAME]`; each frame the game reads from the start frame on prints
//!   `[CURRENT_FRAME] N`, the frame after the end frame included, which ends the replay; a queue
//!   left empty prints `[NO_GAME]` once.
//! - The frames before the start frame are fast-forwarded: run, neither drawn nor heard. Mirror
//!   mode fast-forwards to the newest frame the file holds when it starts, and with
//!   `isRealTimeMode` whenever it falls more than 2 frames behind.
//!
//! **Slippi's defects kept** (docs/slippi-bugs.md): `--cout` prints in mirror mode too (the
//! playback Dolphin decides whether to print before it has read the comm file, so its check for
//! mirror mode never sees it), and whether the frames print carries over from one replay to the
//! next (a replay that played to its end without an end frame leaves the next printing its
//! frames from its first, whatever its start frame).
//!
//! **Not followed:** `shouldResync` and `rollbackDisplayMethod` (melee-hd's playback has no
//! resync and no rollbacks to show); `isRealTimeMode`'s soft fast-forward plays frames at the
//! speed they come instead of skipping one in 15. The playback Dolphin reads the file's modified
//! time to the second; melee-hd reads it to the file system's precision, so two writes in one
//! second both count.

use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use melee_slippi::Replay;
use melee_slippi::replay::{GAME_FIRST_FRAME, LiveParser};

/// A JSON value, as the comm file holds them.
#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<Json>),
    /// The members in the file's order; a repeated name's last one counts (the JSON library's
    /// map keeps the last).
    Object(Vec<(String, Json)>),
}

impl Json {
    /// Parses a whole JSON text (RFC 8259, no comments).
    pub fn parse(text: &str) -> Result<Json, String> {
        let mut p = Parser {
            s: text.as_bytes(),
            at: 0,
        };
        p.space();
        let v = p.value(0)?;
        p.space();
        if p.at != p.s.len() {
            return Err(format!("something after the JSON value at byte {}", p.at));
        }
        Ok(v)
    }

    /// A member of an object (its last, if it's repeated).
    pub fn get(&self, name: &str) -> Option<&Json> {
        match self {
            Json::Object(m) => m.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v),
            _ => None,
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            Json::Null => "null",
            Json::Bool(_) => "a boolean",
            Json::Number(_) => "a number",
            Json::String(_) => "a string",
            Json::Array(_) => "an array",
            Json::Object(_) => "an object",
        }
    }
}

/// How deep arrays and objects may nest.
const MAX_DEPTH: usize = 64;

struct Parser<'a> {
    s: &'a [u8],
    at: usize,
}

impl Parser<'_> {
    fn space(&mut self) {
        while let Some(b' ' | b'\t' | b'\n' | b'\r') = self.s.get(self.at) {
            self.at += 1;
        }
    }

    fn err<T>(&self, what: &str) -> Result<T, String> {
        Err(format!("{what} at byte {}", self.at))
    }

    fn literal(&mut self, word: &str, v: Json) -> Result<Json, String> {
        if self.s[self.at..].starts_with(word.as_bytes()) {
            self.at += word.len();
            Ok(v)
        } else {
            self.err("not JSON")
        }
    }

    fn value(&mut self, depth: usize) -> Result<Json, String> {
        if depth > MAX_DEPTH {
            return self.err("nested too deep");
        }
        match self.s.get(self.at) {
            None => self.err("the text ends where a value should be"),
            Some(b'{') => {
                self.at += 1;
                let mut members = Vec::new();
                self.space();
                if self.s.get(self.at) == Some(&b'}') {
                    self.at += 1;
                    return Ok(Json::Object(members));
                }
                loop {
                    self.space();
                    if self.s.get(self.at) != Some(&b'"') {
                        return self.err("a member's name should be a string");
                    }
                    let name = self.string()?;
                    self.space();
                    if self.s.get(self.at) != Some(&b':') {
                        return self.err("':' expected");
                    }
                    self.at += 1;
                    self.space();
                    let v = self.value(depth + 1)?;
                    members.push((name, v));
                    self.space();
                    match self.s.get(self.at) {
                        Some(b',') => self.at += 1,
                        Some(b'}') => {
                            self.at += 1;
                            return Ok(Json::Object(members));
                        }
                        _ => return self.err("',' or '}' expected"),
                    }
                }
            }
            Some(b'[') => {
                self.at += 1;
                let mut items = Vec::new();
                self.space();
                if self.s.get(self.at) == Some(&b']') {
                    self.at += 1;
                    return Ok(Json::Array(items));
                }
                loop {
                    self.space();
                    items.push(self.value(depth + 1)?);
                    self.space();
                    match self.s.get(self.at) {
                        Some(b',') => self.at += 1,
                        Some(b']') => {
                            self.at += 1;
                            return Ok(Json::Array(items));
                        }
                        _ => return self.err("',' or ']' expected"),
                    }
                }
            }
            Some(b'"') => self.string().map(Json::String),
            Some(b't') => self.literal("true", Json::Bool(true)),
            Some(b'f') => self.literal("false", Json::Bool(false)),
            Some(b'n') => self.literal("null", Json::Null),
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(_) => self.err("not JSON"),
        }
    }

    fn number(&mut self) -> Result<Json, String> {
        let start = self.at;
        let digits = |p: &mut Parser| {
            let from = p.at;
            while let Some(b'0'..=b'9') = p.s.get(p.at) {
                p.at += 1;
            }
            p.at - from
        };
        if self.s.get(self.at) == Some(&b'-') {
            self.at += 1;
        }
        let int_start = self.at;
        let n = digits(self);
        if n == 0 || (n > 1 && self.s[int_start] == b'0') {
            return self.err("a malformed number");
        }
        if self.s.get(self.at) == Some(&b'.') {
            self.at += 1;
            if digits(self) == 0 {
                return self.err("a malformed number");
            }
        }
        if let Some(b'e' | b'E') = self.s.get(self.at) {
            self.at += 1;
            if let Some(b'+' | b'-') = self.s.get(self.at) {
                self.at += 1;
            }
            if digits(self) == 0 {
                return self.err("a malformed number");
            }
        }
        let text = std::str::from_utf8(&self.s[start..self.at]).expect("ASCII");
        text.parse()
            .map(Json::Number)
            .or_else(|_| self.err("a malformed number"))
    }

    fn hex4(&mut self) -> Result<u32, String> {
        let h = self
            .s
            .get(self.at..self.at + 4)
            .ok_or("a short \\u escape")?;
        let h = std::str::from_utf8(h).map_err(|_| "a malformed \\u escape")?;
        let v = u32::from_str_radix(h, 16).map_err(|_| "a malformed \\u escape")?;
        self.at += 4;
        Ok(v)
    }

    fn string(&mut self) -> Result<String, String> {
        self.at += 1;
        let mut out = Vec::new();
        loop {
            let Some(&b) = self.s.get(self.at) else {
                return self.err("a string that doesn't end");
            };
            self.at += 1;
            match b {
                b'"' => break,
                b'\\' => {
                    let Some(&e) = self.s.get(self.at) else {
                        return self.err("a string that doesn't end");
                    };
                    self.at += 1;
                    let c = match e {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => {
                            let hi = self.hex4()?;
                            let code = if (0xD800..0xDC00).contains(&hi) {
                                if !self.s[self.at..].starts_with(b"\\u") {
                                    return self.err("a lone surrogate");
                                }
                                self.at += 2;
                                let lo = self.hex4()?;
                                if !(0xDC00..0xE000).contains(&lo) {
                                    return self.err("a lone surrogate");
                                }
                                0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00)
                            } else {
                                hi
                            };
                            match char::from_u32(code) {
                                Some(c) => c,
                                None => return self.err("a lone surrogate"),
                            }
                        }
                        _ => return self.err("a malformed escape"),
                    };
                    let mut buf = [0; 4];
                    out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                }
                0..0x20 => return self.err("a control character in a string"),
                _ => out.push(b),
            }
        }
        String::from_utf8(out).or_else(|_| self.err("a string that isn't UTF-8"))
    }
}

/// One replay to watch: the comm file's own (normal and mirror modes) or a queue's entry.
#[derive(Clone, Debug, PartialEq)]
pub struct Watch {
    pub path: String,
    pub start_frame: i32,
    pub end_frame: i32,
    pub game_start_at: String,
    pub game_station: String,
    /// Its place in the queue as the file listed it.
    pub index: usize,
}

impl Default for Watch {
    fn default() -> Watch {
        Watch {
            path: String::new(),
            start_frame: GAME_FIRST_FRAME,
            end_frame: i32::MAX,
            game_start_at: String::new(),
            game_station: String::new(),
            index: 0,
        }
    }
}

/// What the comm file says.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub mode: String,
    pub replay: String,
    pub start_frame: i32,
    pub end_frame: i32,
    pub command_id: String,
    pub output_overlay_files: bool,
    pub real_time: bool,
    pub should_resync: bool,
    pub rollback_display: String,
    pub game_station: String,
    pub queue: VecDeque<Watch>,
}

impl Default for Settings {
    /// As the playback Dolphin starts, before it reads the file: every string empty (so the
    /// mode isn't "mirror" yet), the frames the whole game.
    fn default() -> Settings {
        Settings {
            mode: String::new(),
            replay: String::new(),
            start_frame: GAME_FIRST_FRAME,
            end_frame: i32::MAX,
            command_id: String::new(),
            output_overlay_files: false,
            real_time: false,
            should_resync: false,
            rollback_display: String::new(),
            game_station: String::new(),
            queue: VecDeque::new(),
        }
    }
}

/// A member's value as the JSON library's `value(name, default)` gives it: the default when
/// it's missing, an error when it's of another type (a number truncated to an integer, and a
/// boolean read as a number, as the library converts them).
fn int(o: &Json, name: &str, default: i32) -> Result<i32, String> {
    match o.get(name) {
        None => Ok(default),
        // `as` saturates where C++'s conversion is undefined: frames are far from either end.
        Some(Json::Number(n)) => Ok(*n as i32),
        Some(Json::Bool(b)) => Ok(i32::from(*b)),
        Some(v) => Err(format!("{name} is {}, not a number", v.kind())),
    }
}

fn boolean(o: &Json, name: &str, default: bool) -> Result<bool, String> {
    match o.get(name) {
        None => Ok(default),
        Some(Json::Bool(b)) => Ok(*b),
        Some(v) => Err(format!("{name} is {}, not a boolean", v.kind())),
    }
}

fn string(o: &Json, name: &str, default: &str) -> Result<String, String> {
    match o.get(name) {
        None => Ok(default.to_owned()),
        Some(Json::String(s)) => Ok(s.clone()),
        Some(v) => Err(format!("{name} is {}, not a string", v.kind())),
    }
}

impl Settings {
    /// The settings a file that can't be read leaves (`loadFile`'s reset): the queue as it was.
    fn reset(&mut self) {
        self.mode = "normal".into();
        self.replay.clear();
        self.start_frame = GAME_FIRST_FRAME;
        self.end_frame = i32::MAX;
        self.command_id.clear();
        self.output_overlay_files = false;
        self.real_time = false;
        self.should_resync = true;
        self.rollback_display = "off".into();
        self.game_station.clear();
    }

    /// Reads the file's text over these settings, as `loadFile` does: whether the text was
    /// read (else the settings are reset, and the file is read again next time even unchanged),
    /// and whether a queue was read (`queueWasEmpty` then false).
    fn read(&mut self, text: &str) -> (Result<(), String>, bool) {
        let json = match Json::parse(text) {
            Ok(j @ Json::Object(_)) => j,
            Ok(Json::String(path)) => {
                self.reset();
                self.replay = path;
                return (Ok(()), false);
            }
            Ok(other) => {
                self.reset();
                return (
                    Err(format!("the file is {}, not an object", other.kind())),
                    false,
                );
            }
            Err(e) => {
                self.reset();
                return (Err(e), false);
            }
        };
        match self.read_object(&json) {
            Ok(queued) => (Ok(()), queued),
            Err(e) => {
                self.reset();
                (Err(e), false)
            }
        }
    }

    fn read_object(&mut self, o: &Json) -> Result<bool, String> {
        let mut s = Settings {
            mode: string(o, "mode", "normal")?,
            replay: string(o, "replay", "")?,
            start_frame: int(o, "startFrame", GAME_FIRST_FRAME)?,
            end_frame: int(o, "endFrame", i32::MAX)?,
            command_id: string(o, "commandId", "")?,
            output_overlay_files: boolean(o, "outputOverlayFiles", false)?,
            real_time: boolean(o, "isRealTimeMode", false)?,
            should_resync: boolean(o, "shouldResync", true)?,
            rollback_display: string(o, "rollbackDisplayMethod", "off")?,
            game_station: string(o, "gameStation", "")?,
            // The queue as it was unless a new one is read whole.
            queue: self.queue.clone(),
        };
        let mut queued = false;
        if s.mode == "queue"
            && let Some(Json::Array(entries)) = o.get("queue")
        {
            let mut queue = VecDeque::new();
            for (index, e) in entries.iter().enumerate() {
                if !matches!(e, Json::Object(_)) {
                    return Err(format!("the queue's entry {index} is {}", e.kind()));
                }
                queue.push_back(Watch {
                    path: string(e, "path", "")?,
                    start_frame: int(e, "startFrame", GAME_FIRST_FRAME)?,
                    end_frame: int(e, "endFrame", i32::MAX)?,
                    game_start_at: string(e, "gameStartAt", "")?,
                    game_station: string(e, "gameStation", "")?,
                    index,
                });
            }
            s.queue = queue;
            queued = true;
        }
        *self = s;
        Ok(queued)
    }

    pub fn queue_mode(&self) -> bool {
        self.mode == "queue"
    }

    pub fn mirror(&self) -> bool {
        self.mode == "mirror"
    }
}

/// File identity and modification stamp captured from an opened replay handle (or path metadata
/// when opening would fail or block, e.g. FIFOs or locked files) so pre-boot caches catch
/// same-length, same-mtime atomic replacements as well as in-place edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ReplayStamp {
    len: u64,
    modified: SystemTime,
    file_id: Option<melee_slippi::replay::FileId>,
    is_regular: bool,
}

impl ReplayStamp {
    fn from_metadata(meta: &std::fs::Metadata) -> Option<Self> {
        let modified = meta.modified().ok()?;
        Some(Self {
            len: meta.len(),
            modified,
            file_id: melee_slippi::replay::metadata_file_id(meta),
            is_regular: meta.is_file(),
        })
    }

    fn from_file_and_meta(file: &std::fs::File, meta: &std::fs::Metadata) -> Option<Self> {
        let modified = meta.modified().ok()?;
        let file_id = melee_slippi::replay::metadata_file_id(meta)
            .or_else(|| melee_slippi::replay::file_id(file));
        Some(Self {
            len: meta.len(),
            modified,
            file_id,
            is_regular: meta.is_file(),
        })
    }

    #[cfg(test)]
    fn from_file(file: &std::fs::File) -> Option<Self> {
        let meta = file.metadata().ok()?;
        Self::from_file_and_meta(file, &meta)
    }

    /// Checks whether `path` still refers to the same file at the same
    /// `(is_regular, len, modified, file_id)`. On Windows, where path `metadata()` lacks `FileId`,
    /// re-opens regular files at most every [`COMM_ID_RECHECK`] (or immediately when
    /// `force_id_check` is true, e.g. before committing deferred bytes after `PATIENCE`) via
    /// `open_regular`, never blocking on non-regular entries.
    fn matches_path(
        &self,
        path: &Path,
        now: Instant,
        last_id_check: &mut Instant,
        force_id_check: bool,
    ) -> bool {
        let Ok(meta) = std::fs::metadata(path) else {
            return false;
        };
        let Ok(modified) = meta.modified() else {
            return false;
        };
        if meta.is_file() != self.is_regular || meta.len() != self.len || modified != self.modified
        {
            return false;
        }
        let path_id = melee_slippi::replay::metadata_file_id(&meta);
        if path_id.is_some() {
            return path_id == self.file_id;
        }
        if self.is_regular
            && self.file_id.is_some()
            && (force_id_check || now.saturating_duration_since(*last_id_check) >= COMM_ID_RECHECK)
        {
            *last_id_check = now;
            let Ok(f) = crate::recordings::open_regular(path) else {
                return false;
            };
            let Ok(fmeta) = f.metadata() else {
                return false;
            };
            let Some(cur) = Self::from_file_and_meta(&f, &fmeta) else {
                return false;
            };
            return cur == *self;
        }
        true
    }
}

/// Cached outcome of pre-boot replay inspection for a given `(path, stamp)` so unchanged deferred
/// or rejected replay files are not re-read and re-parsed on every poll (or twice in queue mode).
enum BootCacheKind {
    Deferred { bytes: Vec<u8>, since: Instant },
    Failed,
    Io { retry_at: Instant },
}

struct BootCache {
    path: String,
    stamp: ReplayStamp,
    last_id_check: Instant,
    kind: BootCacheKind,
}

/// How often Windows re-opens `comm.json` to check its `FileId` when `(len, mtime)` is unchanged,
/// avoiding a per-frame `open()` (and AV filter-driver scan) on 60 Hz playback ticks while still
/// catching same-length, same-mtime atomic replacements promptly.
const COMM_ID_RECHECK: std::time::Duration = std::time::Duration::from_millis(250);

/// The comm file as the playback Dolphin follows it (`SlippiReplayComm`).
pub struct Comm {
    path: PathBuf,
    /// When the file was last read (none: read it at the next look).
    read_at: Option<(u64, SystemTime, Option<melee_slippi::replay::FileId>)>,
    /// When `comm.json` was last opened to verify its OS `FileId` (used on Windows, where path
    /// `metadata()` does not return `FileId`).
    last_open: Option<Instant>,
    pub settings: Settings,
    previous_replay: String,
    previous_command: String,
    previous_index: Option<usize>,
    queue_was_empty: bool,
    /// The replay playing.
    pub current: Watch,
    /// The last reason the file couldn't be read, said once.
    said: Option<String>,
    /// Cached pre-boot inspection state for the pending replay path so unchanged deferred/failed
    /// files avoid repeated full-file reads while stalled truncated recordings still fall back
    /// after [`PATIENCE`].
    defer_wait: Option<BootCache>,
}

impl Comm {
    pub fn new(path: impl Into<PathBuf>) -> Comm {
        Comm {
            path: path.into(),
            read_at: None,
            last_open: None,
            settings: Settings::default(),
            previous_replay: String::new(),
            previous_command: String::new(),
            previous_index: None,
            queue_was_empty: true,
            current: Watch::default(),
            said: None,
            defer_wait: None,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Reads the file again if its size, modified time, or OS file identity changed (`loadFile`).
    /// Uses a cheap path `metadata()` check on every frame (which already carries `dev`/`ino` on
    /// Unix, and avoids opening the file 60 times/sec on Windows unless `(len, mtime)` changed or
    /// [`COMM_ID_RECHECK`] elapsed). When opened, reads from that same `open_regular` handle
    /// (capped at 16 MiB) so a Unix FIFO cannot block playback and transient open/read errors (such
    /// as a Windows sharing violation) preserve the current settings and queue instead of wiping
    /// them.
    pub fn load(&mut self) {
        self.load_at(Instant::now());
    }

    fn load_at(&mut self, now: Instant) {
        use std::io::Read as _;
        /// Maximum comm JSON file size accepted (plenty for large Slippi playback queues).
        const MAX_COMM_BYTES: u64 = 16 << 20;
        let reset_missing = |this: &mut Self| {
            this.read_at = None;
            this.last_open = None;
            let (r, queued) = this.settings.read("");
            if queued {
                this.queue_was_empty = false;
            }
            if let Err(e) = r
                && this.said.as_ref() != Some(&e)
            {
                eprintln!("the comm file {} can't be read: {e}", this.path.display());
                this.said = Some(e);
            }
        };
        let note_transient = |this: &mut Self, err: &std::io::Error| {
            this.read_at = None;
            this.last_open = None;
            let e = err.to_string();
            if this.said.as_ref() != Some(&e) {
                eprintln!("the comm file {} can't be read: {e}", this.path.display());
                this.said = Some(e);
            }
        };
        match std::fs::metadata(&self.path) {
            Ok(meta) => {
                if !meta.is_file() {
                    self.read_at = None;
                    self.last_open = None;
                    self.settings.reset();
                    let e = "not a regular file".to_owned();
                    if self.said.as_ref() != Some(&e) {
                        eprintln!("the comm file {} can't be read: {e}", self.path.display());
                        self.said = Some(e);
                    }
                    return;
                }
                if let (Ok(modified), Some((prev_len, prev_mod, prev_id))) =
                    (meta.modified(), self.read_at)
                    && meta.len() == prev_len
                    && modified == prev_mod
                {
                    let stat_id = melee_slippi::replay::metadata_file_id(&meta);
                    if stat_id.is_some() && stat_id == prev_id {
                        return;
                    }
                    if stat_id.is_none()
                        && self
                            .last_open
                            .is_some_and(|t| now.saturating_duration_since(t) < COMM_ID_RECHECK)
                    {
                        return;
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                reset_missing(self);
                return;
            }
            Err(e) => {
                note_transient(self, &e);
                return;
            }
        }
        let file = match crate::recordings::open_regular(&self.path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::InvalidInput => {
                self.read_at = None;
                self.last_open = None;
                self.settings.reset();
                let e = "not a regular file".to_owned();
                if self.said.as_ref() != Some(&e) {
                    eprintln!("the comm file {} can't be read: {e}", self.path.display());
                    self.said = Some(e);
                }
                return;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                reset_missing(self);
                return;
            }
            Err(e) => {
                note_transient(self, &e);
                return;
            }
        };
        let meta = match file.metadata() {
            Ok(m) => m,
            Err(e) => {
                note_transient(self, &e);
                return;
            }
        };
        self.last_open = Some(now);
        let stamp = meta
            .modified()
            .ok()
            .map(|m| (meta.len(), m, melee_slippi::replay::file_id(&file)));
        if stamp.is_some() && stamp == self.read_at {
            return;
        }
        if meta.len() > MAX_COMM_BYTES {
            self.read_at = stamp;
            self.settings.reset();
            let e = "comm file exceeds size limit".to_owned();
            if self.said.as_ref() != Some(&e) {
                eprintln!("the comm file {} can't be read: {e}", self.path.display());
                self.said = Some(e);
            }
            return;
        }
        let mut buf = Vec::with_capacity((meta.len() as usize).min(4 << 20));
        let read_res = file
            .take(MAX_COMM_BYTES.saturating_add(1))
            .read_to_end(&mut buf);
        let text = match read_res {
            Ok(_) if buf.len() as u64 > MAX_COMM_BYTES => {
                self.read_at = stamp;
                self.settings.reset();
                let e = "comm file exceeds size limit".to_owned();
                if self.said.as_ref() != Some(&e) {
                    eprintln!("the comm file {} can't be read: {e}", self.path.display());
                    self.said = Some(e);
                }
                return;
            }
            Ok(_) => {
                self.read_at = stamp;
                String::from_utf8_lossy(&buf).into_owned()
            }
            Err(e) => {
                note_transient(self, &e);
                return;
            }
        };
        let (r, queued) = self.settings.read(&text);
        if queued {
            self.queue_was_empty = false;
        }
        match r {
            Ok(()) => self.said = None,
            Err(e) => {
                // A bare string is read; anything else unreadable is read again next time (the
                // file may be being written).
                self.read_at = None;
                if self.said.as_ref() != Some(&e) {
                    eprintln!("the comm file {} can't be read: {e}", self.path.display());
                    self.said = Some(e);
                }
            }
        }
    }

    /// The replay the file names now: its own, or the queue's front in queue mode.
    fn replay_path(&self) -> &str {
        if self.settings.queue_mode() {
            self.settings.queue.front().map_or("", |w| &w.path)
        } else {
            &self.settings.replay
        }
    }

    /// Whether the file names a replay other than the one last loaded (`isNewReplay`): another
    /// path, another command id or another queue entry.
    pub fn is_new_replay(&mut self) -> bool {
        self.load();
        let path = self.replay_path();
        let changed = path != self.previous_replay
            || self.settings.command_id != self.previous_command
            || (self.settings.queue_mode()
                && (self.settings.queue.front())
                    .is_some_and(|w| Some(w.index) != self.previous_index));
        !path.is_empty() && changed
    }

    /// Moves the queue on (`nextReplay`); a queue left empty says `[NO_GAME]` once.
    pub fn next_replay(&mut self, out: &mut dyn Write) {
        if self.settings.queue.pop_front().is_none() {
            if !self.queue_was_empty {
                line(out, "[NO_GAME]");
            }
            self.queue_was_empty = true;
        }
    }

    /// Loads the replay the file names (`loadGame`): none when it can't be read yet (it's read
    /// again at the next look). Once loaded it's no longer new.
    #[cfg(test)]
    pub fn load_game(&mut self) -> Option<Replay> {
        match self.load_game_live() {
            LoadOutcome::Loaded(pair) => Some(pair.0),
            LoadOutcome::Pending | LoadOutcome::TerminalFailed => None,
        }
    }

    fn load_game_live(&mut self) -> LoadOutcome {
        const IO_RETRY_BACKOFF: std::time::Duration = std::time::Duration::from_millis(250);
        let path = self.replay_path().to_owned();
        let now = Instant::now();
        let mut fallback_bytes: Option<(Vec<u8>, ReplayStamp)> = None;
        if let Some(cache) = &mut self.defer_wait
            && cache.path == path
        {
            let force_check = matches!(
                cache.kind,
                BootCacheKind::Deferred { since, .. }
                    if now.saturating_duration_since(since) > PATIENCE
            );
            if cache.stamp.matches_path(
                Path::new(&path),
                now,
                &mut cache.last_id_check,
                force_check,
            ) {
                match &cache.kind {
                    // An unchanged rejected file stays cached until its size, mtime, or file
                    // identity changes (avoiding periodic re-reads of large corrupt replays).
                    BootCacheKind::Failed => return LoadOutcome::TerminalFailed,
                    BootCacheKind::Io { retry_at } if now < *retry_at => {
                        return LoadOutcome::Pending;
                    }
                    BootCacheKind::Io { .. } => {}
                    BootCacheKind::Deferred { since, .. } => {
                        if now.saturating_duration_since(*since) <= PATIENCE {
                            return LoadOutcome::Pending;
                        }
                        if let Some(BootCache {
                            stamp,
                            kind: BootCacheKind::Deferred { bytes, .. },
                            ..
                        }) = self.defer_wait.take()
                        {
                            fallback_bytes = Some((bytes, stamp));
                        }
                    }
                }
            } else {
                self.defer_wait = None;
            }
        }
        let (replay, parser) = if let Some((bytes, stamp)) = fallback_bytes {
            match Replay::parse_playback(&bytes) {
                Ok(r) => (r, None),
                Err(_) => {
                    self.defer_wait = Some(BootCache {
                        path,
                        stamp,
                        last_id_check: now,
                        kind: BootCacheKind::Failed,
                    });
                    return LoadOutcome::TerminalFailed;
                }
            }
        } else {
            match read_replay_live(Path::new(&path)) {
                Ok(loaded) => {
                    self.defer_wait = None;
                    loaded
                }
                Err(LiveReadError::Deferred { bytes, stamp }) => {
                    // Cache ONLY when the opened handle's stamp is available and still matches
                    // `path` after the read completes, so concurrent writes or atomic replacements
                    // never pair truncated bytes with a newer file's identity.
                    let mut check_now = now;
                    if let Some(s) = stamp
                        && s.matches_path(Path::new(&path), now, &mut check_now, true)
                    {
                        self.defer_wait = Some(BootCache {
                            path,
                            stamp: s,
                            last_id_check: now,
                            kind: BootCacheKind::Deferred { bytes, since: now },
                        });
                    } else {
                        self.defer_wait = None;
                    }
                    return LoadOutcome::Pending;
                }
                Err(LiveReadError::Failed { stamp }) => {
                    let mut check_now = now;
                    if let Some(s) = stamp
                        && s.matches_path(Path::new(&path), now, &mut check_now, true)
                    {
                        self.defer_wait = Some(BootCache {
                            path,
                            stamp: s,
                            last_id_check: now,
                            kind: BootCacheKind::Failed,
                        });
                        return LoadOutcome::TerminalFailed;
                    } else {
                        self.defer_wait = None;
                        return LoadOutcome::Pending;
                    }
                }
                Err(LiveReadError::Io) => {
                    // Use path metadata (never reopening) so Windows sharing violations or Unix
                    // permission errors on regular files get the retry backoff, while non-regular
                    // entries that fail open (e.g. directories on Windows) cache as `Failed`.
                    if let Ok(meta) = std::fs::metadata(&path)
                        && let Some(s) = ReplayStamp::from_metadata(&meta)
                    {
                        let kind = if s.is_regular {
                            BootCacheKind::Io {
                                retry_at: now + IO_RETRY_BACKOFF,
                            }
                        } else {
                            BootCacheKind::Failed
                        };
                        let terminal = matches!(kind, BootCacheKind::Failed);
                        self.defer_wait = Some(BootCache {
                            path,
                            stamp: s,
                            last_id_check: now,
                            kind,
                        });
                        return if terminal {
                            LoadOutcome::TerminalFailed
                        } else {
                            LoadOutcome::Pending
                        };
                    } else {
                        self.defer_wait = None;
                        return LoadOutcome::Pending;
                    }
                }
            }
        };
        self.mark_current_seen(&path);
        let watch = match self.settings.queue.front() {
            Some(w) if self.settings.queue_mode() => w.clone(),
            _ => Watch {
                path,
                start_frame: self.settings.start_frame,
                end_frame: self.settings.end_frame,
                game_station: self.settings.game_station.clone(),
                ..Watch::default()
            },
        };
        self.current = watch;
        LoadOutcome::Loaded(Box::new((replay, parser)))
    }

    fn mark_current_seen(&mut self, path: &str) {
        self.previous_replay = path.to_owned();
        self.previous_command = self.settings.command_id.clone();
        if self.settings.queue_mode()
            && let Some(w) = self.settings.queue.front()
        {
            self.previous_index = Some(w.index);
        }
    }
}

enum LoadOutcome {
    Loaded(Box<(Replay, Option<LiveParser>)>),
    Pending,
    TerminalFailed,
}

/// A replay file, `.slp` or `.slpz`.
#[cfg(test)]
pub fn read_replay(path: &Path) -> Result<Replay, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Replay::parse_playback(&bytes).map_err(|e| format!("{}: {e}", path.display()))
}

enum LiveReadError {
    Io,
    Deferred {
        bytes: Vec<u8>,
        stamp: Option<ReplayStamp>,
    },
    Failed {
        stamp: Option<ReplayStamp>,
    },
}

/// Reads a replay file and, when uncompressed `.slp`, returns an incremental [`LiveParser`] so
/// subsequent live-growth polls read only newly appended bytes.
fn read_replay_live(path: &Path) -> Result<(Replay, Option<LiveParser>), LiveReadError> {
    let sr = match crate::recordings::read_regular_capped_stamped(
        path,
        crate::recordings::MAX_REPLAY_BYTES,
    ) {
        Ok(r) => r,
        Err(crate::recordings::ReadStampedError::Io(_)) => return Err(LiveReadError::Io),
        Err(crate::recordings::ReadStampedError::NotRegular(meta)) => {
            return Err(LiveReadError::Failed {
                stamp: ReplayStamp::from_metadata(&meta),
            });
        }
        Err(crate::recordings::ReadStampedError::TooLarge(file, meta, max)) => {
            // Only cache `Failed` when the stamped handle still exceeds `max`; if the file was
            // truncated or replaced back within the cap before the post-read stat, leave `stamp`
            // as `None` so the next poll retries the now-valid file.
            return Err(LiveReadError::Failed {
                stamp: ReplayStamp::from_file_and_meta(&file, &meta).filter(|s| s.len > max),
            });
        }
    };
    let pre = ReplayStamp::from_file_and_meta(&sr.file, &sr.pre_meta);
    let post = ReplayStamp::from_file_and_meta(&sr.file, &sr.post_meta);
    // Only trust the stamp when pre- and post-read handle metadata agree and match the read byte
    // count, eliminating read/stat races with concurrent writers.
    let stamp = pre.filter(|p| Some(*p) == post && p.len == sr.bytes.len() as u64);
    if sr.bytes.is_empty() {
        // An empty file may have just been created by a live writer before flushing its header;
        // defer through `PATIENCE` before treating it as a terminal failure.
        return Err(LiveReadError::Deferred {
            bytes: sr.bytes,
            stamp,
        });
    }
    if melee_slippi::slpz::is_slpz(&sr.bytes) {
        Replay::parse_playback(&sr.bytes)
            .map(|r| (r, None))
            .map_err(|_| LiveReadError::Deferred {
                bytes: sr.bytes,
                stamp,
            })
    } else if melee_slippi::slpz::is_slpz_prefix(&sr.bytes) {
        // A recognized `.slpz` header (split header or complete header before body bytes reach the
        // events offset) may still be mid-write; defer through `PATIENCE` instead of falling into
        // the raw `.slp` parser and skipping it immediately.
        Err(LiveReadError::Deferred {
            bytes: sr.bytes,
            stamp,
        })
    } else {
        match LiveParser::start(&sr.bytes) {
            Ok((r, mut p)) => {
                p.bind_file(&sr.file);
                Ok((r, Some(p)))
            }
            Err(melee_slippi::replay::ReplayError::Truncated) => Err(LiveReadError::Deferred {
                bytes: sr.bytes,
                stamp,
            }),
            // A short prefix starting with UBJSON `{` may still be mid-header write.
            Err(_) if sr.bytes[0] == b'{' && sr.bytes.len() < 32 => Err(LiveReadError::Deferred {
                bytes: sr.bytes,
                stamp,
            }),
            Err(_) => Err(LiveReadError::Failed { stamp }),
        }
    }
}

/// Whether live Slippi 3.7+ `FRAME_BOOKEND` finalization gating applies to `r`.
/// Applies only to growing live recordings (`raw_live`) so closed/truncated files without
/// `GAME_END` or `FRAME_BOOKEND` play every complete frame they contain.
fn finalization_gated(r: &Replay) -> bool {
    !r.game_ended && r.raw_live && r.has_bookend_finalization && r.version_at_least(3, 7)
}

/// The newest complete, playable frame index that [`holds`] accepts without waiting, or `None`
/// while a live stream has not yet completed (and finalized, when Slippi 3.7+ bookends apply) any
/// playable frame. Matches [`holds`] so mirror startup seeks never target an unplayable frame.
pub fn playable_latest(r: &Replay) -> Option<i32> {
    if r.game_ended {
        return Some(r.latest_index);
    }
    if finalization_gated(r) {
        let fin = r.latest_finalized_frame?;
        return r
            .frames
            .range(..=fin)
            .rev()
            .find(|(_, f)| f.complete)
            .map(|(&idx, _)| idx);
    }
    if r.raw_live {
        return r
            .frames
            .iter()
            .rev()
            .find(|(_, f)| f.complete)
            .map(|(&idx, _)| idx);
    }
    Some(r.latest_index)
}

/// The last frame the replay holds, as the playback Dolphin counts it (`GetLatestIndex`): the
/// frame of the last frame start or pre-frame update read.
pub fn latest_index(r: &Replay) -> i32 {
    r.latest_index
}

/// How the game ended (`GetGameEndMethod`): the game end's first byte, 0 without one.
pub fn game_end_method(r: &Replay) -> u8 {
    r.game_end_method.unwrap_or(0)
}

/// A line of `--cout`, flushed at once as `std::endl` flushes.
fn line(out: &mut dyn Write, text: &str) {
    let _ = writeln!(out, "{text}");
    let _ = out.flush();
}

/// Where `--cout`'s lines go: the standard output.
pub fn stdout() -> Box<dyn Write + Send> {
    Box::new(std::io::stdout())
}

/// Non-blocking wait state for a replay file that is still being recorded.
struct LiveWait {
    next: i32,
    since: Instant,
    last_latest: i32,
    last_finalized: Option<i32>,
    last_stat: Option<(u64, Option<SystemTime>)>,
    last_attempted_stat: Option<(u64, Option<SystemTime>)>,
    retry_after: Option<Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RefreshOutcome {
    Progressed,
    Idle,
    RetryableIo,
}

/// The playback Dolphin's part of a replay's play: the comm file, the `--cout` lines and the
/// fast-forwarding (`CEXISlippi`'s playback and `SlippiPlaybackStatus`).
pub struct Player {
    pub comm: Comm,
    /// `--cout` (`shouldOutput`, decided before the file is read: in mirror mode too).
    cout: bool,
    /// The frames print: from the first at or past the start frame (`outputCurrentFrame`,
    /// which carries over from one replay to the next).
    printing: bool,
    out: Box<dyn Write + Send>,
    hard_ffw: bool,
    /// The newest frame the replay holds, as last looked at.
    pub latest: i32,
    /// Incremental tail parser for live uncompressed `.slp` growth (avoiding O(N^2) re-reads).
    live_parser: Option<LiveParser>,
    /// Set once a live replay file is replaced by a different match (different header or seed), so
    /// subsequent polls never splice the replacement match into the active simulation state.
    live_replaced: bool,
    /// File `(len, modified)` latched after a deterministic parse failure so polling does not
    /// repeatedly full-reparse an unchanged malformed file (never set for transient I/O errors).
    live_failed_stat: Option<(u64, Option<SystemTime>)>,
    /// File length at which `ReplayError::TooLarge` was hit: appending further bytes to the same
    /// stream cannot shrink it back under the limit, so full re-reads stay suppressed until the
    /// file shrinks/replaces.
    live_too_large_len: Option<u64>,
    /// Active non-blocking live-wait state for windowed playback.
    live_wait: Option<LiveWait>,
    /// One-shot frame index certified ready (or timed out) by [`Player::poll_wait`], consumed by
    /// the next tick so callers that skip `poll_wait` never accidentally terminate early.
    ready_for: Option<i32>,
    /// Highest frame index already consumed by the active simulation so a live-file full reparse
    /// never splices in a replacement take whose header and seed match but whose played prefix
    /// differs.
    last_consumed: Option<i32>,
    /// Set if [`Player::poll_wait`] timed out waiting on a missing live frame so EOF replanning
    /// does not replay the same missing frame and wait out another 30-second timeout.
    timed_out_at: Option<i32>,
    /// Whether the active replay was loaded in mirror mode; latched on [`Player::poll`] so a
    /// transient truncated/unparseable `comm.json` rewrite during `ends_at` never clears mirror
    /// growth eligibility and terminates an active live mirror replay.
    live_mirror: bool,
    /// Effective floating-point mode latched when the active replay booted, so a live replacement
    /// cannot flip `played_on == "ssbm-rs"` / hardware FP on an already-booted match.
    boot_fp: Option<melee_sim::gekko_fp::FpMode>,
    /// Unlocks latched when the active replay booted.
    boot_unlocks: Option<melee_sim::game::gm::Unlocks>,
    /// Whether the active replay started as a live growing `.slp` (`raw_live == true`) so only
    /// originally live streams wait through [`METADATA_GRACE`] for split-write EOF metadata.
    started_live: bool,
    /// Start of the bounded grace window waiting for trailing UBJSON metadata after `raw_end`
    /// finalizes.
    metadata_grace_since: Option<Instant>,
    /// Latched once [`METADATA_GRACE`] elapses without usable metadata so salvage proceeds cleanly.
    metadata_timed_out: bool,
    /// Last file `(len, modified)` observed during opportunistic pending-metadata polling.
    metadata_last_stat: Option<(u64, Option<SystemTime>)>,
    /// Queue-mode entries skipped internally as permanently unreadable (`TerminalFailed`) since
    /// the caller last drained this count via [`Player::take_skipped_terminal`].
    skipped_terminal: u32,
}

/// Snapshot of the currently active replay's runtime state on [`Player`], saved before polling a
/// replacement replay so a failed match boot restores the still-playing replay's clip bounds and
/// live-growth state while leaving the rejected command/queue entry marked as seen.
pub(crate) struct ActiveState {
    current: Watch,
    printing: bool,
    hard_ffw: bool,
    latest: i32,
    live_parser: Option<LiveParser>,
    live_replaced: bool,
    live_failed_stat: Option<(u64, Option<SystemTime>)>,
    live_too_large_len: Option<u64>,
    live_wait: Option<LiveWait>,
    ready_for: Option<i32>,
    last_consumed: Option<i32>,
    timed_out_at: Option<i32>,
    live_mirror: bool,
    boot_fp: Option<melee_sim::gekko_fp::FpMode>,
    boot_unlocks: Option<melee_sim::game::gm::Unlocks>,
    started_live: bool,
    metadata_grace_since: Option<Instant>,
    metadata_timed_out: bool,
    metadata_last_stat: Option<(u64, Option<SystemTime>)>,
}

/// Identity of a pending candidate replay so callers key per-entry wait timeouts to the specific
/// candidate rather than carrying an earlier skipped entry's elapsed time across queue entries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingKey {
    command_id: String,
    queue_index: Option<usize>,
    path: String,
}

/// Outcome of [`Player::poll_status`]: distinguishes an idle/exhausted comm file from a new
/// candidate replay that is temporarily pending (IO retry backoff or mid-write deferred file).
pub enum PollOutcome {
    Loaded(Box<Loaded>),
    Pending(PendingKey),
    Idle,
}

/// A replay the comm file named, loaded.
pub struct Loaded {
    pub replay: Replay,
    pub watch: Watch,
}

/// Whether `index` is at stream end for playback: not held yet, or the game ended without a
/// complete frame at `index` (matching `melee_slippi::playback::Device::frame`, which requires
/// `complete` and otherwise terminates playback).
fn at_stream_end(replay: &Replay, index: i32) -> bool {
    !holds(replay, index)
        || (replay.game_ended && !replay.frames.get(&index).is_some_and(|f| f.complete))
}

impl Player {
    pub fn new(comm: impl Into<PathBuf>, cout: bool, out: Box<dyn Write + Send>) -> Player {
        Player {
            comm: Comm::new(comm),
            cout,
            printing: false,
            out,
            hard_ffw: false,
            latest: GAME_FIRST_FRAME,
            live_parser: None,
            live_replaced: false,
            live_failed_stat: None,
            live_too_large_len: None,
            live_wait: None,
            ready_for: None,
            last_consumed: None,
            timed_out_at: None,
            live_mirror: false,
            boot_fp: None,
            boot_unlocks: None,
            started_live: false,
            metadata_grace_since: None,
            metadata_timed_out: false,
            metadata_last_stat: None,
            skipped_terminal: 0,
        }
    }

    /// Captures and detaches the active replay's runtime state prior to polling a candidate
    /// replacement replay. Call [`Player::restore_active`] if polling yields no replay or booting
    /// the candidate replay fails.
    pub(crate) fn take_active(&mut self) -> ActiveState {
        ActiveState {
            current: std::mem::take(&mut self.comm.current),
            printing: self.printing,
            hard_ffw: self.hard_ffw,
            latest: self.latest,
            live_parser: self.live_parser.take(),
            live_replaced: self.live_replaced,
            live_failed_stat: self.live_failed_stat,
            live_too_large_len: self.live_too_large_len,
            live_wait: self.live_wait.take(),
            ready_for: self.ready_for,
            last_consumed: self.last_consumed,
            timed_out_at: self.timed_out_at,
            live_mirror: self.live_mirror,
            boot_fp: self.boot_fp,
            boot_unlocks: self.boot_unlocks,
            started_live: self.started_live,
            metadata_grace_since: self.metadata_grace_since,
            metadata_timed_out: self.metadata_timed_out,
            metadata_last_stat: self.metadata_last_stat,
        }
    }

    /// Restores a previously captured active replay state after a candidate switch did not boot,
    /// leaving `comm`'s seen command/queue cursor advanced so the rejected entry is not retried.
    pub(crate) fn restore_active(&mut self, prev: ActiveState) {
        self.comm.current = prev.current;
        self.printing = prev.printing;
        self.hard_ffw = prev.hard_ffw;
        self.latest = prev.latest;
        self.live_parser = prev.live_parser;
        self.live_replaced = prev.live_replaced;
        self.live_failed_stat = prev.live_failed_stat;
        self.live_too_large_len = prev.live_too_large_len;
        self.live_wait = prev.live_wait;
        self.ready_for = prev.ready_for;
        self.last_consumed = prev.last_consumed;
        self.timed_out_at = prev.timed_out_at;
        self.live_mirror = prev.live_mirror;
        self.boot_fp = prev.boot_fp;
        self.boot_unlocks = prev.boot_unlocks;
        self.started_live = prev.started_live;
        self.metadata_grace_since = prev.metadata_grace_since;
        self.metadata_timed_out = prev.metadata_timed_out;
        self.metadata_last_stat = prev.metadata_last_stat;
    }

    /// Polls for the next playable candidate replay, distinguishing an idle/exhausted comm file
    /// ([`PollOutcome::Idle`]) from a queued/named entry that is temporarily waiting on disk I/O
    /// or mid-write growth ([`PollOutcome::Pending`]). In queue mode, permanently unreadable
    /// entries (`TerminalFailed`) are skipped so later queued replays are not stranded.
    pub fn poll_status(&mut self) -> PollOutcome {
        loop {
            if !self.comm.is_new_replay() {
                if self.comm.settings.queue_mode()
                    && self
                        .comm
                        .settings
                        .queue
                        .front()
                        .is_some_and(|w| w.path.is_empty())
                {
                    eprintln!("skipping empty queued replay path");
                    self.skipped_terminal += 1;
                    self.comm.next_replay(&mut *self.out);
                    continue;
                }
                self.comm.next_replay(&mut *self.out);
                return PollOutcome::Idle;
            }
            let pending_key = |c: &Comm| PendingKey {
                command_id: c.settings.command_id.clone(),
                queue_index: c.settings.queue.front().map(|w| w.index),
                path: c.replay_path().to_owned(),
            };
            let (replay, parser) = match self.comm.load_game_live() {
                LoadOutcome::Loaded(pair) => *pair,
                LoadOutcome::Pending => return PollOutcome::Pending(pending_key(&self.comm)),
                LoadOutcome::TerminalFailed => {
                    if self.comm.settings.queue_mode() {
                        let bad = self.comm.replay_path().to_owned();
                        eprintln!("skipping unreadable queued replay {bad}");
                        self.skipped_terminal += 1;
                        self.comm.mark_current_seen(&bad);
                        self.comm.next_replay(&mut *self.out);
                        continue;
                    }
                    return PollOutcome::Pending(pending_key(&self.comm));
                }
            };
            self.live_parser = parser;
            self.live_replaced = false;
            self.live_failed_stat = None;
            self.live_too_large_len = None;
            self.live_wait = None;
            self.ready_for = None;
            self.last_consumed = None;
            self.timed_out_at = None;
            self.live_mirror = self.comm.settings.mirror();
            self.boot_fp = Some(crate::session::replay_fp(&replay));
            self.boot_unlocks = replay.unlocks;
            self.started_live = replay.raw_live;
            self.metadata_grace_since = None;
            self.metadata_timed_out = false;
            self.metadata_last_stat = None;
            let watch = self.comm.current.clone();
            self.latest = latest_index(&replay);
            // `resetPlayback`, then the game's start (`prepareGameInfo`): reset fast-forward for
            // each new replay; mirror mode starts fast-forwarding.
            self.hard_ffw = self.comm.settings.mirror();
            return PollOutcome::Loaded(Box::new(Loaded { replay, watch }));
        }
    }

    /// Returns and resets the number of permanently unreadable queue entries skipped internally
    /// by [`Player::poll_status`] so callers can distinguish an exhausted all-corrupt queue from
    /// an initially empty one.
    pub(crate) fn take_skipped_terminal(&mut self) -> u32 {
        std::mem::take(&mut self.skipped_terminal)
    }

    /// Marks the currently stuck queue entry as seen and advances past it (used by hidden-mode
    /// queue playback after a pending entry exceeds its retry budget).
    pub(crate) fn skip_pending_queue_entry(&mut self) {
        let stuck = self.comm.replay_path().to_owned();
        eprintln!("timed out waiting for queued replay {stuck}; skipping");
        self.comm.mark_current_seen(&stuck);
        self.comm.next_replay(&mut *self.out);
    }

    /// Polls for the next playable candidate replay without publishing `--cout` headers or stream
    /// overlay files yet; callers that boot a session must invoke [`Player::commit_start`] once
    /// boot succeeds so rejected candidates never leak to external consumers.
    pub fn poll_candidate(&mut self) -> Option<Loaded> {
        match self.poll_status() {
            PollOutcome::Loaded(loaded) => Some(*loaded),
            PollOutcome::Pending(_) | PollOutcome::Idle => None,
        }
    }

    /// Publishes stream overlay files (`Slippi/out-station.txt`, `out-time.txt`) and `--cout`
    /// playback headers for a candidate replay after match boot succeeds.
    pub fn commit_start(&mut self, watch: &Watch, lras: bool) {
        if self.comm.settings.output_overlay_files {
            // Beside the program, in a `Slippi` folder that must exist already, as the playback
            // Dolphin writes them.
            if let Some(dir) = std::env::current_exe()
                .ok()
                .and_then(|e| e.parent().map(|d| d.join("Slippi")))
            {
                let _ = std::fs::write(dir.join("out-station.txt"), &watch.game_station);
                let _ = std::fs::write(dir.join("out-time.txt"), &watch.game_start_at);
            }
        }
        if self.cout {
            line(&mut *self.out, &format!("[FILE_PATH] {}", watch.path));
            if lras {
                line(&mut *self.out, "[LRAS]");
            }
            line(
                &mut *self.out,
                &format!("[PLAYBACK_START_FRAME] {}", watch.start_frame),
            );
            line(&mut *self.out, &format!("[GAME_END_FRAME] {}", self.latest));
            line(
                &mut *self.out,
                &format!("[PLAYBACK_END_FRAME] {}", watch.end_frame),
            );
        }
    }

    /// Whether `replay` ended via LRAS (used by [`Player::commit_start`]).
    pub fn is_lras(replay: &Replay) -> bool {
        matches!(game_end_method(replay), 0 | 7)
    }

    /// The playback scene's look for a replay (`prepareIsFileReady`): the next replay the comm
    /// file names, loaded, its lines printed; else the queue moves on.
    #[cfg(test)]
    pub fn poll(&mut self) -> Option<Loaded> {
        let loaded = self.poll_candidate()?;
        self.commit_start(&loaded.watch, Self::is_lras(&loaded.replay));
        Some(loaded)
    }

    /// Whether the answer to a read of frame `index` ends the replay: it's past the end frame,
    /// or the comm file names a new replay.
    pub fn ends_at(&mut self, index: i32) -> bool {
        index > self.comm.current.end_frame || self.comm.is_new_replay()
    }

    /// Whether the active replay file can still receive newly appended frames and therefore merits
    /// waiting at EOF. Closed recordings (`!raw_live`, e.g. `.slp` with finalized non-zero `raw`
    /// length or `.slpz`), non-mirror modes (`normal`/`queue`), finished games (`game_ended`), and
    /// streams latched after replacement or exceeding `MAX_REPLAY_BYTES` cannot grow further.
    pub fn can_grow(&self, replay: &Replay) -> bool {
        self.live_mirror
            && !replay.game_ended
            && replay.raw_live
            && !self.live_replaced
            && self.live_too_large_len.is_none()
    }

    /// Whether [`Player::poll_wait`] timed out waiting for a live frame on the active replay.
    pub fn timed_out(&self) -> bool {
        self.timed_out_at.is_some()
    }

    /// Clears a latched live-wait timeout once the stream recovers past the timed-out frame or
    /// finishes cleanly, so later seeks on the same replay can replan warm stretches at real EOF.
    fn clear_timeout_if_recovered(&mut self, replay: &Replay) {
        if self
            .timed_out_at
            .is_some_and(|t| holds(replay, t) || replay.game_ended || !replay.raw_live)
        {
            self.timed_out_at = None;
        }
    }

    fn note_consumed(&mut self, index: i32) {
        self.last_consumed = Some(self.last_consumed.map_or(index, |m| m.max(index)));
    }

    /// The game read frame `index` (`prepareFrameData`), the replay holding frames up to
    /// `latest`: its line printed, and whether the frame is fast-forwarded (run, not drawn nor
    /// heard).
    pub fn read(&mut self, index: i32, latest: i32) -> bool {
        self.note_consumed(index);
        let w = &self.comm.current;
        if self.cout && !self.printing && index >= w.start_frame {
            self.printing = true;
        }
        if self.cout && self.printing {
            line(&mut *self.out, &format!("[CURRENT_FRAME] {index}"));
            if index >= w.end_frame {
                self.printing = false;
            }
        }
        if index > w.end_frame {
            return false;
        }
        self.latest = latest;
        if w.start_frame > GAME_FIRST_FRAME {
            if index < w.start_frame {
                self.hard_ffw = true;
            } else if index == w.start_frame {
                self.hard_ffw = false;
            }
        }
        let s = &self.comm.settings;
        // Real time mode's soft fast-forward (more than 2 behind) only speeds frames up, which
        // the hidden window does anyway; more than 25 behind it skips them.
        if latest - index > 2 && s.mirror() && s.real_time && !self.hard_ffw {
            self.hard_ffw = latest - index > 25;
        }
        if latest == index {
            self.hard_ffw = false;
        }
        self.hard_ffw
    }

    /// Incrementally reads newly appended bytes of the active live replay into `replay`, falling
    /// back to a full re-parse only if the file shrank, was replaced, or isn't uncompressed `.slp`.
    fn refresh_live(&mut self, replay: &mut Arc<Replay>, path: &Path) -> RefreshOutcome {
        if self.live_replaced {
            return RefreshOutcome::Idle;
        }
        let stat = std::fs::metadata(path)
            .map(|m| (m.len(), m.modified().ok()))
            .ok();
        if let Some(too_large_len) = self.live_too_large_len {
            if stat.is_some_and(|(len, _)| len >= too_large_len) {
                return RefreshOutcome::Idle;
            }
            self.live_too_large_len = None;
        }
        if self.live_parser.is_none() && stat.is_some() && stat == self.live_failed_stat {
            return RefreshOutcome::Idle;
        }
        if let Some(parser) = &mut self.live_parser {
            let mut file = match crate::recordings::open_regular(path) {
                Ok(f) => f,
                Err(e) if e.kind() == std::io::ErrorKind::InvalidInput => {
                    // Path was replaced with a non-regular file (e.g. FIFO/directory): drop the
                    // live parser and latch the stat so polling never blocks or retries tightly.
                    self.live_parser = None;
                    self.live_failed_stat = stat;
                    return RefreshOutcome::Idle;
                }
                Err(_) => return RefreshOutcome::RetryableIo,
            };
            match parser.extend_arc_capped_guarded(
                replay,
                &mut file,
                crate::recordings::MAX_REPLAY_BYTES,
                self.last_consumed,
                true,
            ) {
                Ok(progressed) => {
                    self.live_failed_stat = None;
                    self.latest = latest_index(replay);
                    if progressed {
                        self.clear_timeout_if_recovered(replay);
                    }
                    return if progressed {
                        RefreshOutcome::Progressed
                    } else {
                        RefreshOutcome::Idle
                    };
                }
                Err(melee_slippi::replay::LiveError::Io(_)) => {
                    return RefreshOutcome::RetryableIo;
                }
                Err(melee_slippi::replay::LiveError::Replay(
                    melee_slippi::replay::ReplayError::TooLarge,
                )) => {
                    // Don't fall back to a full-file read on an oversized stream, and stay latched
                    // even if further bytes are appended until the file shrinks or is replaced.
                    self.live_parser = None;
                    self.live_too_large_len = file
                        .metadata()
                        .ok()
                        .map(|m| m.len())
                        .or_else(|| stat.map(|(len, _)| len))
                        .or(Some(crate::recordings::MAX_REPLAY_BYTES.saturating_add(1)));
                    self.live_failed_stat = stat;
                    return RefreshOutcome::Idle;
                }
                Err(melee_slippi::replay::LiveError::Reset)
                | Err(melee_slippi::replay::LiveError::Replay(_)) => {
                    self.live_parser = None;
                }
            }
        }
        match read_replay_live(path) {
            Ok((r, parser)) => {
                // On every full re-parse, verify full boot identity (version, effective FP mode,
                // header, seed, UCF/PAL/Frozen PS/language, nametags, display names, unlocks,
                // filtered Gecko codes, Sheik starts) plus consumed-frame prefix so a replacement
                // take cannot splice new inputs into a match booted under different rules, FP
                // mode, or code heaps. Late trailing metadata (`played_on`) is allowed when it
                // leaves the effective boot FP mode and unlocks unchanged.
                let expected_fp = self
                    .boot_fp
                    .unwrap_or_else(|| crate::session::replay_fp(replay));
                let boot_matches = r.version == replay.version
                    && crate::session::replay_fp(&r) == expected_fp
                    && r.header == replay.header
                    && r.random_seed == replay.random_seed
                    && r.ucf_toggles == replay.ucf_toggles
                    && r.nametags == replay.nametags
                    && r.display_names == replay.display_names
                    && r.unlocks == self.boot_unlocks
                    && r.is_pal == replay.is_pal
                    && r.is_frozen_ps == replay.is_frozen_ps
                    && r.language == replay.language
                    && r.gecko_codes == replay.gecko_codes
                    && r.sheik_start == replay.sheik_start;
                let prefix_changed = match self.last_consumed {
                    Some(max_read) => replay
                        .frames
                        .range(..=max_read)
                        .filter(|(_, f)| f.complete)
                        .any(|(&idx, old_f)| {
                            !r.frames.get(&idx).is_some_and(|new_f| new_f.bit_eq(old_f))
                        }),
                    None => false,
                };
                if !boot_matches || prefix_changed {
                    self.live_replaced = true;
                    self.live_parser = None;
                    self.live_failed_stat = None;
                    self.live_too_large_len = None;
                    return RefreshOutcome::Idle;
                }
                *replay = Arc::new(r);
                self.live_parser = parser;
                self.live_failed_stat = None;
                self.live_too_large_len = None;
                self.latest = latest_index(replay);
                self.clear_timeout_if_recovered(replay);
                RefreshOutcome::Progressed
            }
            Err(LiveReadError::Io) => RefreshOutcome::RetryableIo,
            Err(LiveReadError::Deferred { .. }) => RefreshOutcome::Idle,
            Err(LiveReadError::Failed { .. }) => {
                self.live_failed_stat = stat;
                RefreshOutcome::Idle
            }
        }
    }

    /// Consumes the one-shot readiness certificate produced by [`Player::poll_wait`] for frame
    /// `next`. Returns `true` only if `poll_wait` just certified this exact frame ready or gave up.
    pub fn take_ready(&mut self, next: i32) -> bool {
        if self.ready_for == Some(next) {
            self.ready_for = None;
            true
        } else {
            false
        }
    }

    /// Whether the active live replay has ended or finalized its `raw` length (`replay.game_ended`
    /// or `!replay.raw_live`) while trailing UBJSON metadata has not yet been parsed/skipped and is
    /// within its bounded [`METADATA_GRACE`] window. Covers both 2-write finalization (raw length
    /// patched before metadata completes) and 3-write finalization (`GAME_END` appended before raw
    /// length is patched and metadata is written). Only starts/advances the grace clock when
    /// `start_grace` is true (at stream end) so opportunistic polling during earlier frames cannot
    /// expire the grace window before playback reaches EOF.
    fn awaiting_metadata(&mut self, replay: &Replay, now: Instant, start_grace: bool) -> bool {
        if !self.live_mirror
            || !self.started_live
            || (!replay.game_ended && replay.raw_live)
            || self.live_replaced
            || self.live_too_large_len.is_some()
            || self.metadata_timed_out
            || !self
                .live_parser
                .as_ref()
                .is_some_and(|p| !p.metadata_done())
        {
            self.metadata_grace_since = None;
            return false;
        }
        if !start_grace {
            return true;
        }
        let since = *self.metadata_grace_since.get_or_insert(now);
        if now.saturating_duration_since(since) > METADATA_GRACE {
            self.metadata_timed_out = true;
            self.metadata_grace_since = None;
            return false;
        }
        true
    }

    /// Opportunistically refreshes pending split-write EOF metadata while frames are still being
    /// played so late-arriving `unlocks` / `played_on` reaches the boot-identity guard without
    /// stalling playback.
    fn poll_pending_metadata(&mut self, replay: &mut Arc<Replay>, now: Instant) {
        if !self.awaiting_metadata(replay, now, false) {
            return;
        }
        let path = PathBuf::from(&self.comm.current.path);
        let stat = std::fs::metadata(&path)
            .map(|m| (m.len(), m.modified().ok()))
            .ok();
        if stat != self.metadata_last_stat {
            let outcome = self.refresh_live(replay, &path);
            if outcome != RefreshOutcome::RetryableIo {
                self.metadata_last_stat = stat;
            }
        }
    }

    /// Non-blocking poll for frame `index` on a live replay (windowed playback): returns `true`
    /// when ready to step (the frame arrived, the replay ended/changed, or [`PATIENCE`] elapsed
    /// without monotonic frame progress), and `false` while still waiting so the event loop stays
    /// responsive.
    pub fn poll_wait(&mut self, replay: &mut Arc<Replay>, index: i32, now: Instant) -> bool {
        let at_end = at_stream_end(replay, index);
        if !at_end {
            self.poll_pending_metadata(replay, now);
        }
        let waiting_meta =
            at_end && !self.ends_at(index) && self.awaiting_metadata(replay, now, true);
        if !at_end || self.ends_at(index) || (!self.can_grow(replay) && !waiting_meta) {
            if self.timed_out_at.is_some_and(|t| holds(replay, t)) {
                self.timed_out_at = None;
            }
            self.live_wait = None;
            self.ready_for = Some(index);
            return true;
        }
        let path = PathBuf::from(&self.comm.current.path);
        let latest_before = latest_index(replay);
        let finalized_before = replay.latest_finalized_frame;
        let wait = self.live_wait.get_or_insert(LiveWait {
            next: index,
            since: now,
            last_latest: latest_before,
            last_finalized: finalized_before,
            last_stat: None,
            last_attempted_stat: None,
            retry_after: None,
        });
        if wait.next != index {
            *wait = LiveWait {
                next: index,
                since: now,
                last_latest: latest_before,
                last_finalized: finalized_before,
                last_stat: None,
                last_attempted_stat: None,
                retry_after: None,
            };
        }
        let stat = std::fs::metadata(&path)
            .map(|m| (m.len(), m.modified().ok()))
            .ok();
        let changed = stat != wait.last_stat && stat != wait.last_attempted_stat;
        let retry_due = wait.retry_after.is_some_and(|t| now >= t);
        if changed || retry_due {
            let outcome = self.refresh_live(replay, &path);
            let wait = self.live_wait.as_mut().expect("live wait");
            if outcome == RefreshOutcome::RetryableIo {
                // Keep `last_stat` uncommitted and record `last_attempted_stat` so a transient
                // sharing violation or AV lock retries on the 50 ms backoff rather than hammering
                // `open` every tick, while a fresh stat change still retries immediately.
                wait.last_attempted_stat = stat;
                wait.retry_after = Some(now + std::time::Duration::from_millis(50));
            } else {
                wait.last_stat = stat;
                wait.last_attempted_stat = None;
                wait.retry_after = None;
            }
            let at_end_now = at_stream_end(replay, index);
            let still_meta =
                at_end_now && !self.ends_at(index) && self.awaiting_metadata(replay, now, true);
            if !at_end_now || self.ends_at(index) || (!self.can_grow(replay) && !still_meta) {
                self.live_wait = None;
                self.ready_for = Some(index);
                return true;
            }
        }
        if !self.can_grow(replay) {
            if !self.awaiting_metadata(replay, now, true) {
                self.live_wait = None;
                self.ready_for = Some(index);
                return true;
            }
            self.ready_for = None;
            return false;
        }
        let latest = latest_index(replay);
        let finalized = replay.latest_finalized_frame;
        let wait = self.live_wait.as_mut().expect("live wait");
        if latest > wait.last_latest || finalized > wait.last_finalized {
            wait.last_latest = wait.last_latest.max(latest);
            wait.last_finalized = wait.last_finalized.max(finalized);
            wait.since = now;
        }
        if now.saturating_duration_since(wait.since) > PATIENCE {
            self.live_wait = None;
            self.timed_out_at = Some(index);
            self.ready_for = Some(index);
            return true;
        }
        self.ready_for = None;
        false
    }

    /// The file's reading again until it holds frame `index` complete or its game ended, as the
    /// game waits on a replay still being recorded (`FRAME_RESP_WAIT`). `give_up` says when to
    /// stop waiting: then the replay is played as it stands (it ends at its last frame).
    pub fn wait_for(
        &mut self,
        replay: &mut Arc<Replay>,
        index: i32,
        mut give_up: impl FnMut(&Replay) -> bool,
    ) {
        let path = PathBuf::from(&self.comm.current.path);
        let mut last_stat = None;
        let mut last_attempted_stat = None;
        let mut retry_after: Option<Instant> = None;
        loop {
            let now = Instant::now();
            let at_end = at_stream_end(replay, index);
            if !at_end || self.ends_at(index) {
                if !at_end {
                    self.poll_pending_metadata(replay, now);
                }
                break;
            }
            if !self.can_grow(replay) && !self.awaiting_metadata(replay, now, true) {
                break;
            }
            let stat = std::fs::metadata(&path)
                .map(|m| (m.len(), m.modified().ok()))
                .ok();
            let changed = stat != last_stat && stat != last_attempted_stat;
            if changed || retry_after.is_some_and(|t| now >= t) {
                match self.refresh_live(replay, &path) {
                    RefreshOutcome::Progressed => {
                        last_stat = stat;
                        last_attempted_stat = None;
                        retry_after = None;
                        continue;
                    }
                    RefreshOutcome::Idle => {
                        last_stat = stat;
                        last_attempted_stat = None;
                        retry_after = None;
                    }
                    RefreshOutcome::RetryableIo => {
                        last_attempted_stat = stat;
                        retry_after = Some(now + std::time::Duration::from_millis(20));
                    }
                }
            }
            if give_up(replay) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }
}

/// How long a replay that stops growing is waited for before it's played as it stands: a
/// mirrored game paused this long ends.
pub const PATIENCE: std::time::Duration = std::time::Duration::from_secs(30);

/// Bounded grace window after a live mirror replay finalizes its `raw` length to receive
/// split-write trailing UBJSON metadata (`unlocks` / `played_on`) while still salvaging files
/// without usable metadata promptly.
pub const METADATA_GRACE: std::time::Duration = std::time::Duration::from_millis(500);

/// How often the windowed event loop polls a growing live replay while waiting for the next frame.
pub const WAIT_POLL: std::time::Duration = std::time::Duration::from_millis(4);

/// One tick of a replay's match the comm file named, blocking until the next frame is ready
/// (for headless `--hidden` / dumping playback).
pub fn step(
    m: &mut melee_sim::game::vs_match::Match,
    replay: &mut Arc<Replay>,
    player: &mut Player,
) -> (melee_sim::game::vs_match::Frame, Option<(i32, bool)>) {
    use melee_sim::game::playback::Playback;
    let next = Playback::next_index(&m.game);
    let now = Instant::now();
    let at_end = at_stream_end(replay, next);
    if !at_end {
        player.poll_pending_metadata(replay, now);
    } else if !player.ends_at(next)
        && (player.can_grow(replay) || player.awaiting_metadata(replay, now, true))
    {
        let mut since = now;
        let mut last_latest = latest_index(replay);
        let mut last_finalized = replay.latest_finalized_frame;
        player.wait_for(replay, next, |replay| {
            let latest = latest_index(replay);
            let finalized = replay.latest_finalized_frame;
            if latest > last_latest || finalized > last_finalized {
                last_latest = last_latest.max(latest);
                last_finalized = last_finalized.max(finalized);
                since = Instant::now();
            }
            since.elapsed() > PATIENCE
        });
    }
    step_now(m, replay, player)
}

/// One tick of a comm-file replay without blocking on file growth (used by windowed playback
/// after [`Player::poll_wait`] confirmed the frame is ready or timed out).
pub fn step_now(
    m: &mut melee_sim::game::vs_match::Match,
    replay: &mut Arc<Replay>,
    player: &mut Player,
) -> (melee_sim::game::vs_match::Frame, Option<(i32, bool)>) {
    let before = (m.game.playback.as_ref()).map(|p| (p.frame_index, p.frame.clone()));
    let f = m.step_replay(&mut Feed { replay, player });
    let after = (m.game.playback.as_ref()).map(|p| (p.frame_index, p.frame.clone()));
    // A tick that counts the next frame reads it, unless the match was decided as it counted
    // (`vs_match_over` at the count, which leaves the match decided and the last answer kept).
    // A read whose answer equals the last one, in the tick that decides the match, is the one
    // case this takes for no read: none of the checked replays has it.
    let decided = m.game.vs.state.match_result != melee_sim::game::gm::vs::OUTCOME_NONE;
    let read = match (before, after) {
        (Some((bi, bf)), Some((ai, af))) if ai != bi && (af != bf || !decided) => Some(ai),
        _ => None,
    };
    let playable = playable_latest(replay).unwrap_or_else(|| latest_index(replay));
    (f, read.map(|i| (i, player.read(i, playable))))
}

/// The command line with Dolphin's `--name=value` long options split in two, as its parser
/// takes them.
pub fn split_long_values(args: Vec<String>) -> Vec<String> {
    const WITH_VALUES: [&str; 9] = [
        "--exec",
        "--slippi-input",
        "--user",
        "--output-directory",
        "--output-filename-base",
        "--video_backend",
        "--audio_emulation",
        "--confirm",
        "--slippi-spectator-port",
    ];
    let mut out = Vec::with_capacity(args.len());
    for a in args {
        match a.split_once('=') {
            Some((name, value)) if WITH_VALUES.contains(&name) => {
                out.push(name.to_owned());
                out.push(value.to_owned());
            }
            _ => out.push(a),
        }
    }
    out
}

/// Whether the replay answers a read of frame `index` without waiting: it holds the frame
/// complete (and finalized when live Slippi 3.7+ `FRAME_BOOKEND` finalization is active), or its
/// game ended (reads past it end the replay).
pub fn holds(r: &Replay, index: i32) -> bool {
    if r.game_ended {
        return true;
    }
    if finalization_gated(r) && r.latest_finalized_frame.is_none_or(|fin| index > fin) {
        return false;
    }
    r.frames.get(&index).is_some_and(|f| f.complete)
}

/// The device's answers for a replay played from the comm file: the replay's, but the end past
/// the end frame or when the file names a new replay.
pub struct Feed<'a> {
    pub replay: &'a Replay,
    pub player: &'a mut Player,
}

impl melee_sim::game::playback::Source for Feed<'_> {
    fn frame(&mut self, index: i32) -> melee_sim::game::playback::Frame {
        // A replay waited for that stopped growing ends where it stands.
        if self.player.ends_at(index) || !holds(self.replay, index) {
            return melee_sim::game::playback::Frame::terminate();
        }
        self.player.note_consumed(index);
        melee_slippi::Device(self.replay).frame(index)
    }

    fn has_player(&mut self, index: i32, port: u8) -> bool {
        melee_slippi::Device(self.replay).has_player(index, port)
    }

    fn players(&mut self, index: i32) -> [bool; 4] {
        melee_slippi::Device(self.replay).players(index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// A writer the test reads back.
    #[derive(Clone, Default)]
    struct Lines(Arc<Mutex<Vec<u8>>>);

    impl Write for Lines {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Lines {
        fn take(&self) -> Vec<String> {
            let b = std::mem::take(&mut *self.0.lock().unwrap());
            String::from_utf8(b)
                .unwrap()
                .lines()
                .map(str::to_owned)
                .collect()
        }
    }

    fn settings(text: &str) -> (Settings, Result<(), String>, bool) {
        let mut s = Settings::default();
        let (r, q) = s.read(text);
        (s, r, q)
    }

    #[test]
    fn json_parses_what_the_comm_files_hold() {
        let j = Json::parse(
            r#" {"a": [1, -2.5e2, true, false, null], "b": "x\"\\\/\b\f\n\r\t\u00e9\ud83d\ude00", "c": {}, "d": []} "#,
        )
        .unwrap();
        assert_eq!(
            j.get("a"),
            Some(&Json::Array(vec![
                Json::Number(1.0),
                Json::Number(-250.0),
                Json::Bool(true),
                Json::Bool(false),
                Json::Null
            ]))
        );
        assert_eq!(
            j.get("b"),
            Some(&Json::String(
                "x\"\\/\u{8}\u{c}\n\r\t\u{e9}\u{1F600}".into()
            ))
        );
        assert_eq!(j.get("c"), Some(&Json::Object(vec![])));
        // A repeated name's last value counts.
        assert_eq!(
            Json::parse(r#"{"a":1,"a":2}"#).unwrap().get("a"),
            Some(&Json::Number(2.0))
        );
        for bad in [
            "",
            "{",
            "{\"a\"}",
            "[1,]",
            "{\"a\":1,}",
            "01",
            "1.",
            "-",
            "\"\\x\"",
            "\"a",
            "tru",
            "{} {}",
            "\"\\ud800\"",
            "\"\u{1}\"",
            "// c\n{}",
        ] {
            assert!(Json::parse(bad).is_err(), "{bad:?} parsed");
        }
        assert!(Json::parse(&"[".repeat(100)).is_err());
    }

    #[test]
    fn the_settings_default_as_the_playback_dolphin_reads_them() {
        let (s, r, q) = settings(r#"{"replay": "C:\\a.slp"}"#);
        assert_eq!(r, Ok(()));
        assert!(!q);
        assert_eq!(s.mode, "normal");
        assert_eq!(s.replay, "C:\\a.slp");
        assert_eq!((s.start_frame, s.end_frame), (-123, i32::MAX));
        assert_eq!(s.command_id, "");
        assert!(!s.output_overlay_files && !s.real_time && s.should_resync);
        assert_eq!(s.rollback_display, "off");
    }

    #[test]
    fn every_field_is_read() {
        let (s, r, q) = settings(
            r#"{"mode":"mirror","replay":"r.slp","startFrame":300,"endFrame":900.7,
                "commandId":"abc","outputOverlayFiles":true,"isRealTimeMode":true,
                "shouldResync":false,"rollbackDisplayMethod":"visible","gameStation":"S1"}"#,
        );
        assert_eq!(r, Ok(()));
        assert!(!q);
        assert!(s.mirror());
        assert_eq!((s.start_frame, s.end_frame), (300, 900));
        assert_eq!(s.command_id, "abc");
        assert!(s.output_overlay_files && s.real_time && !s.should_resync);
        assert_eq!(s.rollback_display, "visible");
        assert_eq!(s.game_station, "S1");
        // A boolean reads as a number, as the JSON library converts it.
        assert_eq!(settings(r#"{"startFrame":true}"#).0.start_frame, 1);
    }

    #[test]
    fn a_queue_is_read_in_queue_mode_only() {
        let text = r#"{"mode":"queue","queue":[{"path":"a.slp","startFrame":5,"endFrame":9,
            "gameStartAt":"t","gameStation":"g"},{"path":"b.slp"}]}"#;
        let (s, r, q) = settings(text);
        assert_eq!(r, Ok(()));
        assert!(q);
        assert_eq!(s.queue.len(), 2);
        assert_eq!(
            s.queue[0],
            Watch {
                path: "a.slp".into(),
                start_frame: 5,
                end_frame: 9,
                game_start_at: "t".into(),
                game_station: "g".into(),
                index: 0
            }
        );
        assert_eq!((s.queue[1].start_frame, s.queue[1].index), (-123, 1));
        let (s, _, q) = settings(&text.replace("\"queue\",", "\"normal\","));
        assert!(!q);
        assert!(s.queue.is_empty());
    }

    #[test]
    fn a_file_that_cant_be_read_resets_the_settings_but_not_the_queue() {
        let mut s = Settings::default();
        let _ = s.read(r#"{"mode":"queue","commandId":"7","queue":[{"path":"a.slp"}]}"#);
        for bad in [
            "not json",
            "[1]",
            r#"{"startFrame":"300"}"#,
            r#"{"replay":5}"#,
            r#"{"isRealTimeMode":1}"#,
            r#"{"mode":"queue","queue":[1]}"#,
            r#"{"mode":"queue","queue":[{"path":true}]}"#,
        ] {
            let mut t = s.clone();
            let (r, q) = t.read(bad);
            assert!(r.is_err(), "{bad} read");
            assert!(!q);
            assert_eq!(t.mode, "normal");
            assert_eq!(t.command_id, "");
            assert!(t.should_resync);
            assert_eq!(t.queue.len(), 1, "{bad}");
        }
        // A bare string is the replay's path.
        let (r, _) = s.read(r#""C:\\b.slp""#);
        assert_eq!(r, Ok(()));
        assert_eq!(
            (s.mode.as_str(), s.replay.as_str()),
            ("normal", "C:\\b.slp")
        );
    }

    /// A comm file in a test folder of its own, written with a modified time that moves on.
    struct File {
        dir: PathBuf,
        n: u64,
    }

    impl File {
        fn new(name: &str) -> File {
            let dir =
                std::env::temp_dir().join(format!("melee-hd-comm-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            File { dir, n: 0 }
        }
        fn comm(&self) -> PathBuf {
            self.dir.join("comm.json")
        }
        fn write(&mut self, text: &str) {
            let p = self.comm();
            std::fs::write(&p, text).unwrap();
            self.n += 1;
            let t = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000 + self.n);
            std::fs::File::options()
                .write(true)
                .open(&p)
                .unwrap()
                .set_modified(t)
                .unwrap();
        }
        /// A replay file: a benchmark replay's copy.
        fn replay(&self, name: &str) -> String {
            let p = self.dir.join(name);
            std::fs::copy(bench("fox-fox-fd"), &p).unwrap();
            p.display().to_string()
        }
    }

    impl Drop for File {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn bench(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../data/bench")
            .join(format!("{name}.slp"))
    }

    fn json_str(s: &str) -> String {
        s.replace('\\', "\\\\")
    }

    #[test]
    fn a_replay_is_new_when_its_path_command_or_queue_entry_changes() {
        let mut f = File::new("new");
        let a = json_str(&f.replay("a.slp"));
        let b = json_str(&f.replay("b.slp"));
        let mut c = Comm::new(f.comm());
        // No file, no replay.
        assert!(!c.is_new_replay());
        f.write(&format!(r#"{{"replay":"{a}","commandId":"1"}}"#));
        assert!(c.is_new_replay());
        assert!(c.load_game().is_some());
        assert!(!c.is_new_replay());
        // The same file again with the same command isn't new; another command is.
        f.write(&format!(r#"{{"replay":"{a}","commandId":"1"}}"#));
        assert!(!c.is_new_replay());
        f.write(&format!(r#"{{"replay":"{a}","commandId":"2"}}"#));
        assert!(c.is_new_replay());
        c.load_game();
        f.write(&format!(r#"{{"replay":"{b}","commandId":"2"}}"#));
        assert!(c.is_new_replay());
        c.load_game();
        // A queue of the same replay twice: each entry is new in turn.
        f.write(&format!(
            r#"{{"mode":"queue","commandId":"2","queue":[{{"path":"{b}"}},{{"path":"{b}","endFrame":10}}]}}"#
        ));
        assert!(c.is_new_replay());
        c.load_game();
        assert_eq!(c.current.end_frame, i32::MAX);
        assert!(!c.is_new_replay());
        let mut out = Vec::new();
        c.next_replay(&mut out);
        assert!(c.is_new_replay());
        c.load_game();
        assert_eq!((c.current.index, c.current.end_frame), (1, 10));
        c.next_replay(&mut out);
        assert!(out.is_empty());
        assert!(!c.is_new_replay());
        // The queue left empty says so once.
        c.next_replay(&mut out);
        c.next_replay(&mut out);
        assert_eq!(String::from_utf8(out).unwrap(), "[NO_GAME]\n");
    }

    #[test]
    fn a_replay_that_cant_be_read_stays_new() {
        let mut f = File::new("unread");
        let missing = json_str(&f.dir.join("later.slp").display().to_string());
        f.write(&format!(r#"{{"replay":"{missing}"}}"#));
        let mut c = Comm::new(f.comm());
        assert!(c.is_new_replay());
        assert!(c.load_game().is_none());
        assert!(c.is_new_replay());
        f.replay("later.slp");
        assert!(c.load_game().is_some());
        assert!(!c.is_new_replay());
    }

    /// The lines a replay's reads print, from its load to its end.
    fn play(p: &mut Player, out: &Lines, frames: std::ops::RangeInclusive<i32>) -> Vec<String> {
        let loaded = p.poll().expect("a replay");
        let latest = latest_index(&loaded.replay);
        for i in frames {
            p.read(i, latest);
            if p.ends_at(i) {
                break;
            }
        }
        out.take()
    }

    #[test]
    fn the_lines_follow_the_playback_dolphins() {
        let mut f = File::new("lines");
        let a = f.replay("a.slp");
        let out = Lines::default();
        let mut p = Player::new(f.comm(), true, Box::new(out.clone()));
        f.write(&format!(
            r#"{{"replay":"{}","startFrame":300,"endFrame":303,"commandId":"x"}}"#,
            json_str(&a)
        ));
        let lines = play(&mut p, &out, -123..=15451);
        assert_eq!(
            lines,
            [
                format!("[FILE_PATH] {a}"),
                "[PLAYBACK_START_FRAME] 300".into(),
                "[GAME_END_FRAME] 15451".into(),
                "[PLAYBACK_END_FRAME] 303".into(),
                "[CURRENT_FRAME] 300".into(),
                "[CURRENT_FRAME] 301".into(),
                "[CURRENT_FRAME] 302".into(),
                "[CURRENT_FRAME] 303".into(),
                // The frame after the end frame prints, and ends the replay.
                "[CURRENT_FRAME] 304".into(),
            ]
        );
        // Nothing until the comm file names another replay.
        assert!(p.poll().is_none());
        assert!(out.take().is_empty());
    }

    #[test]
    fn printing_carries_over_to_the_next_replay() {
        let mut f = File::new("carry");
        let a = json_str(&f.replay("a.slp"));
        let out = Lines::default();
        let mut p = Player::new(f.comm(), true, Box::new(out.clone()));
        f.write(&format!(
            r#"{{"mode":"queue","queue":[{{"path":"{a}"}},{{"path":"{a}","startFrame":0}},{{"path":"{a}","startFrame":0}}]}}"#
        ));
        // The first plays to its end without an end frame: still printing.
        let first = play(&mut p, &out, -123..=-120);
        assert_eq!(first.last().unwrap(), "[CURRENT_FRAME] -120");
        assert!(p.poll().is_none());
        // So the second prints from its first frame, though it starts at 0 (Slippi's).
        let second = play(&mut p, &out, -123..=-122);
        assert_eq!(
            second[4..],
            ["[CURRENT_FRAME] -123", "[CURRENT_FRAME] -122"]
        );
        // Without --cout nothing prints but the queue's end.
        let quiet = Lines::default();
        let mut p = Player::new(f.comm(), false, Box::new(quiet.clone()));
        for _ in 0..3 {
            play(&mut p, &quiet, -123..=-120);
            assert!(p.poll().is_none());
        }
        assert!(p.poll().is_none());
        assert_eq!(quiet.take(), ["[NO_GAME]"]);
    }

    #[test]
    fn frames_before_the_start_are_fast_forwarded() {
        let mut f = File::new("ffw");
        let a = json_str(&f.replay("a.slp"));
        f.write(&format!(r#"{{"replay":"{a}","startFrame":10}}"#));
        let mut p = Player::new(f.comm(), false, Box::new(Lines::default()));
        p.poll().unwrap();
        assert!(p.read(-123, 1000));
        assert!(p.read(9, 1000));
        assert!(!p.read(10, 1000));
        assert!(!p.read(11, 1000));
        // Mirror mode runs to the newest frame, and with real time mode catches up when behind.
        f.write(&format!(
            r#"{{"mode":"mirror","replay":"{a}","isRealTimeMode":true,"commandId":"m"}}"#
        ));
        p.poll().unwrap();
        assert!(p.read(-123, 50));
        assert!(!p.read(50, 50));
        assert!(!p.read(51, 53));
        assert!(!p.read(52, 55));
        assert!(p.read(53, 80));
        assert!(!p.read(80, 80));
    }

    #[test]
    fn the_last_frame_and_end_method_are_the_playback_dolphins() {
        let r = read_replay(&bench("fox-fox-fd")).unwrap();
        assert_eq!(latest_index(&r), 15451);
        assert_ne!(game_end_method(&r), 0);
        assert_eq!(game_end_method(&Replay::default()), 0);
    }

    #[test]
    fn wait_for_returns_immediately_on_end_frame_or_new_replay() {
        let mut f = File::new("wait-early-bail");
        // Write an incomplete replay (no GAME_END event, only the first few frames) so
        // `read_replay` keeps `game_ended == false` and `!holds(&replay, 10)`.
        let full = Replay::parse(&std::fs::read(bench("fox-fox-fd")).unwrap()).unwrap();
        let mut raw = Vec::new();
        for ev in full.events.iter().take(40) {
            if ev.command == melee_slippi::replay::event::GAME_END {
                break;
            }
            raw.push(ev.command);
            raw.extend_from_slice(&ev.payload);
        }
        let meta = melee_slippi::write::Metadata {
            start_at: SystemTime::UNIX_EPOCH,
            last_frame: GAME_FIRST_FRAME,
            characters: Default::default(),
            player_names: None,
            played_on: "melee-hd".into(),
            unlocks: None,
            playback_note: None,
        };
        let live_path = f.dir.join("live.slp");
        let closed_bytes = melee_slippi::write::slp(&raw, &meta);
        // Zero out the UBJSON `raw` byte-length field (bytes 11..15) so the file models a live
        // in-progress Slippi recording (`raw_live == true`) rather than a closed file.
        let mut live_bytes = closed_bytes.clone();
        live_bytes[11..15].copy_from_slice(&0u32.to_be_bytes());
        std::fs::write(&live_path, &live_bytes).unwrap();
        let live = json_str(&live_path.display().to_string());

        // (a) Reaching `endFrame` on an incomplete replay bails out immediately without waiting.
        f.write(&format!(
            r#"{{"mode":"mirror","replay":"{live}","endFrame":5,"commandId":"a"}}"#
        ));
        let mut p = Player::new(f.comm(), false, Box::new(Lines::default()));
        let mut replay = Arc::new(p.poll().expect("incomplete replay loads").replay);
        assert!(!replay.game_ended);
        assert!(replay.raw_live);
        assert!(!holds(&replay, 6));
        let start = std::time::Instant::now();
        let mut polls = 0usize;
        p.wait_for(&mut replay, 6, |_| {
            polls += 1;
            true
        });
        assert_eq!(polls, 0, "wait_for must bail immediately past endFrame");
        assert!(start.elapsed() < std::time::Duration::from_millis(200));

        // (b) Writing a new replay to comm.json during mirror wait bails out immediately.
        f.write(&format!(
            r#"{{"mode":"mirror","replay":"{live}","commandId":"b"}}"#
        ));
        let mut replay = Arc::new(p.poll().expect("mirror replay loads").replay);
        assert!(!holds(&replay, 10));
        assert!(!p.ends_at(10));
        assert!(p.can_grow(&replay));
        let next = json_str(&f.replay("next.slp"));
        let start = std::time::Instant::now();
        let mut polls = 0usize;
        p.wait_for(&mut replay, 10, |_| {
            polls += 1;
            if polls == 1 {
                f.write(&format!(
                    r#"{{"mode":"mirror","replay":"{next}","commandId":"c"}}"#
                ));
            }
            polls >= 25
        });
        assert_eq!(
            polls, 1,
            "wait_for must stop on the next iteration once comm.json names a new replay"
        );
        assert!(p.ends_at(10));
        assert!(start.elapsed() < std::time::Duration::from_millis(200));

        // (c) Closed recordings without GAME_END (finalized non-zero `raw` length, or non-mirror
        // `normal` mode) must return ready immediately at EOF without waiting `PATIENCE`.
        let closed_path = f.dir.join("closed.slp");
        std::fs::write(&closed_path, &closed_bytes).unwrap();
        let closed = json_str(&closed_path.display().to_string());
        for (mode, path_json, cmd_id) in [
            ("mirror", closed.as_str(), "d"),
            ("normal", live.as_str(), "e"),
        ] {
            f.write(&format!(
                r#"{{"mode":"{mode}","replay":"{path_json}","commandId":"{cmd_id}"}}"#
            ));
            let mut replay = Arc::new(p.poll().expect("closed replay loads").replay);
            assert!(!replay.game_ended);
            assert!(!holds(&replay, 10));
            assert!(!p.can_grow(&replay));
            assert!(
                p.poll_wait(&mut replay, 10, Instant::now()),
                "{mode} closed recording without GAME_END must not stall in poll_wait"
            );
            let mut polls = 0usize;
            p.wait_for(&mut replay, 10, |_| {
                polls += 1;
                true
            });
            assert_eq!(
                polls, 0,
                "{mode} closed recording must not wait in wait_for"
            );
        }

        // (d) A transient partial/truncated rewrite of `comm.json` while waiting at EOF on an
        // active live mirror replay must NOT clear `can_grow` and terminate playback.
        f.write(&format!(
            r#"{{"mode":"mirror","replay":"{live}","commandId":"f"}}"#
        ));
        let mut replay = Arc::new(p.poll().expect("live mirror replay loads").replay);
        assert!(p.can_grow(&replay));
        f.write("{");
        assert!(
            !p.poll_wait(&mut replay, 10, Instant::now()),
            "partial comm.json rewrite must keep waiting instead of terminating mirror playback"
        );
        assert!(p.can_grow(&replay));
    }

    #[test]
    fn load_game_populates_game_station_in_normal_and_mirror_modes() {
        let mut f = File::new("station");
        let a = json_str(&f.replay("a.slp"));
        let mut c = Comm::new(f.comm());

        f.write(&format!(
            r#"{{"mode":"normal","replay":"{a}","commandId":"1","gameStation":"Setup 3"}}"#
        ));
        assert!(c.is_new_replay());
        assert!(c.load_game().is_some());
        assert_eq!(c.current.game_station, "Setup 3");

        f.write(&format!(
            r#"{{"mode":"mirror","replay":"{a}","commandId":"2","gameStation":"Stream A"}}"#
        ));
        assert!(c.is_new_replay());
        assert!(c.load_game().is_some());
        assert_eq!(c.current.game_station, "Stream A");
    }

    #[test]
    fn holds_waits_for_bookend_finalization_on_live_slippi_3_7_streams() {
        let mut r = Replay {
            version: [3, 14, 0, 0],
            raw_live: true,
            has_bookend_finalization: true,
            latest_index: 14,
            ..Replay::default()
        };
        let frame = melee_slippi::replay::Frame {
            complete: true,
            ..Default::default()
        };
        r.frames.insert(10, frame);

        // Before any FRAME_BOOKEND arrives, frame 10 is still rollbackable and playable_latest is None.
        assert!(!holds(&r, 10));
        assert_eq!(playable_latest(&r), None);
        // Bookend finalized only through frame 9: frame 10 is still held back and no complete
        // frame <= 9 exists yet.
        r.latest_finalized_frame = Some(9);
        assert!(!holds(&r, 10));
        assert_eq!(playable_latest(&r), None);
        // Bookend finalized through frame 10: now safe to feed, and playable_latest matches 10
        // so mirror fast-forward clears even while latest_index is ahead at 14.
        r.latest_finalized_frame = Some(10);
        assert!(holds(&r, 10));
        assert_eq!(playable_latest(&r), Some(10));
        // Closed file (raw_live == false) without GAME_END plays complete frames without waiting
        // on bookend finalization.
        r.raw_live = false;
        r.latest_finalized_frame = None;
        assert!(holds(&r, 10));
        assert_eq!(playable_latest(&r), Some(14));
        // GAME_END overrides waiting for further bookends even on live streams.
        r.raw_live = true;
        r.latest_finalized_frame = Some(8);
        r.game_ended = true;
        assert!(holds(&r, 10));
        assert_eq!(playable_latest(&r), Some(14));
    }

    #[test]
    fn refresh_live_latches_failed_stat_on_oversized_split_without_full_reparse() {
        let dir =
            std::env::temp_dir().join(format!("melee-hd-comm-failed-stat-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let slp_path = dir.join("live.slp");
        let comm_path = dir.join("comm.json");

        let gs_len = 4 + 78 * 4usize;
        let split_len = 516u16;
        let mut raw = vec![
            melee_slippi::replay::event::PAYLOAD_SIZES,
            7,
            melee_slippi::replay::event::GAME_START,
            (gs_len >> 8) as u8,
            (gs_len & 0xFF) as u8,
            melee_slippi::replay::event::SPLIT_MESSAGE,
            (split_len >> 8) as u8,
            (split_len & 0xFF) as u8,
        ];
        raw.push(melee_slippi::replay::event::GAME_START);
        let mut gs = vec![0u8; gs_len];
        gs[0] = 3;
        gs[1] = 14;
        raw.extend_from_slice(&gs);
        let mut slp = b"{U\x03raw[$U#l\0\0\0\0".to_vec();
        slp.extend_from_slice(&raw);
        std::fs::write(&slp_path, &slp).unwrap();

        let (replay, parser) = melee_slippi::replay::LiveParser::start(&slp).unwrap();
        let mut replay = Arc::new(replay);
        let mut player = Player::new(&comm_path, false, Box::new(Vec::new()));
        player.live_parser = Some(parser);

        // Append > 1 MiB of unterminated SPLIT_MESSAGE chunks so extend_file returns TooLarge.
        let mut chunk = vec![0u8; 516];
        chunk[512..514].copy_from_slice(&512u16.to_be_bytes());
        chunk[514] = melee_slippi::replay::event::GECKO_LIST;
        chunk[515] = 0;
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .append(true)
                .open(&slp_path)
                .unwrap();
            for _ in 0..2049 {
                f.write_all(&[melee_slippi::replay::event::SPLIT_MESSAGE])
                    .unwrap();
                f.write_all(&chunk).unwrap();
            }
        }

        assert_eq!(
            player.refresh_live(&mut replay, &slp_path),
            RefreshOutcome::Idle
        );
        assert!(player.live_parser.is_none());
        assert!(player.live_too_large_len.is_some());
        // Even if further bytes are appended to the oversized stream, polling stays latched.
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .append(true)
                .open(&slp_path)
                .unwrap();
            f.write_all(&[0u8; 32]).unwrap();
        }
        let latched_len = player.live_too_large_len;
        assert_eq!(
            player.refresh_live(&mut replay, &slp_path),
            RefreshOutcome::Idle
        );
        assert_eq!(player.live_too_large_len, latched_len);

        // A transient I/O error (missing path) must return RetryableIo and NEVER latch failed_stat.
        let missing = dir.join("missing.slp");
        let mut p2 = Player::new(&comm_path, false, Box::new(Vec::new()));
        assert_eq!(
            p2.refresh_live(&mut replay, &missing),
            RefreshOutcome::RetryableIo
        );
        assert!(p2.live_failed_stat.is_none());

        // Replacing a live file with another take having the exact same header and seed but
        // different inputs in an already-consumed frame must latch `live_replaced` rather than
        // splicing the replacement take under the active simulation.
        let make_take = |buttons: u32| {
            let mut raw = Vec::new();
            raw.push(melee_slippi::replay::event::PAYLOAD_SIZES);
            raw.push(1 + 3 * 3);
            raw.push(melee_slippi::replay::event::GAME_START);
            raw.extend_from_slice(&350u16.to_be_bytes());
            raw.push(melee_slippi::replay::event::PRE_FRAME);
            raw.extend_from_slice(&63u16.to_be_bytes());
            raw.push(melee_slippi::replay::event::POST_FRAME);
            raw.extend_from_slice(&52u16.to_be_bytes());
            raw.push(melee_slippi::replay::event::GAME_START);
            raw.resize(raw.len() + 350, 0);
            raw.push(melee_slippi::replay::event::PRE_FRAME);
            let pre_start = raw.len();
            raw.resize(pre_start + 63, 0);
            raw[pre_start..pre_start + 4].copy_from_slice(&(-123i32).to_be_bytes());
            raw[pre_start + 44..pre_start + 48].copy_from_slice(&buttons.to_be_bytes());
            raw.push(melee_slippi::replay::event::POST_FRAME);
            let post_start = raw.len();
            raw.resize(post_start + 52, 0);
            raw[post_start..post_start + 4].copy_from_slice(&(-123i32).to_be_bytes());
            raw[post_start + 7..post_start + 11].copy_from_slice(&buttons.to_be_bytes());
            let mut file = b"{U\x03raw[$U#l".to_vec();
            file.extend_from_slice(&0u32.to_be_bytes());
            file.extend_from_slice(&raw);
            file
        };
        let take_path = dir.join("take.slp");
        let take1 = make_take(0x0100);
        std::fs::write(&take_path, &take1).unwrap();
        let (r1, parser1) = read_replay_live(&take_path)
            .ok()
            .expect("initial take parses");
        let mut replay_arc = Arc::new(r1);
        let mut p3 = Player::new(&comm_path, false, Box::new(Vec::new()));
        p3.live_parser = parser1;
        p3.note_consumed(-123);
        let take2 = make_take(0x0200);
        std::fs::write(&take_path, &take2).unwrap();
        assert_eq!(
            p3.refresh_live(&mut replay_arc, &take_path),
            RefreshOutcome::Idle
        );
        assert!(
            p3.live_replaced,
            "replacement take with altered consumed frame must latch live_replaced"
        );
        assert_eq!(
            replay_arc.frames[&-123].players[0].unwrap().buttons,
            0x0100,
            "original replay must not be spliced with replacement take"
        );

        // A latched live-wait timeout clears once the stalled frame arrives so later seeks on the
        // same replay can replan warm stretches at real EOF.
        let mut p4 = Player::new(&comm_path, false, Box::new(Vec::new()));
        p4.live_mirror = true;
        p4.timed_out_at = Some(-122);
        assert!(p4.timed_out());
        let mut grow_replay = Arc::new(Replay {
            raw_live: true,
            ..Replay::default()
        });
        Arc::make_mut(&mut grow_replay).frames.insert(
            -123,
            melee_slippi::replay::Frame {
                complete: true,
                ..Default::default()
            },
        );
        // Frame -122 has not arrived yet: polling an earlier frame must not clear the timeout.
        assert!(p4.poll_wait(&mut grow_replay, -123, Instant::now()));
        assert!(
            p4.timed_out(),
            "polling an earlier frame must not clear timed_out before the stalled frame arrives"
        );
        Arc::make_mut(&mut grow_replay).frames.insert(
            -122,
            melee_slippi::replay::Frame {
                complete: true,
                ..Default::default()
            },
        );
        assert!(p4.poll_wait(&mut grow_replay, -122, Instant::now()));
        assert!(
            !p4.timed_out(),
            "timed_out must clear once the stalled frame arrives"
        );

        // Replacing a live file with another take that preserves header, seed, and consumed
        // frames but alters boot-relevant Gecko codes must also latch `live_replaced`.
        let make_coded_take = |code_byte: u8| {
            let mut raw = Vec::new();
            raw.push(melee_slippi::replay::event::PAYLOAD_SIZES);
            raw.push(1 + 4 * 3);
            raw.push(melee_slippi::replay::event::GAME_START);
            raw.extend_from_slice(&350u16.to_be_bytes());
            raw.push(melee_slippi::replay::event::GECKO_LIST);
            raw.extend_from_slice(&8u16.to_be_bytes());
            raw.push(melee_slippi::replay::event::PRE_FRAME);
            raw.extend_from_slice(&63u16.to_be_bytes());
            raw.push(melee_slippi::replay::event::POST_FRAME);
            raw.extend_from_slice(&52u16.to_be_bytes());
            raw.push(melee_slippi::replay::event::GAME_START);
            raw.resize(raw.len() + 350, 0);
            raw.push(melee_slippi::replay::event::GECKO_LIST);
            raw.extend_from_slice(&[code_byte, 0, 0, 0, 0, 0, 0, 1]);
            raw.push(melee_slippi::replay::event::PRE_FRAME);
            let pre_start = raw.len();
            raw.resize(pre_start + 63, 0);
            raw[pre_start..pre_start + 4].copy_from_slice(&(-123i32).to_be_bytes());
            raw.push(melee_slippi::replay::event::POST_FRAME);
            let post_start = raw.len();
            raw.resize(post_start + 52, 0);
            raw[post_start..post_start + 4].copy_from_slice(&(-123i32).to_be_bytes());
            let mut file = b"{U\x03raw[$U#l".to_vec();
            file.extend_from_slice(&0u32.to_be_bytes());
            file.extend_from_slice(&raw);
            file
        };
        let code_path = dir.join("coded.slp");
        std::fs::write(&code_path, make_coded_take(0x04)).unwrap();
        let (rc1, pc1) = read_replay_live(&code_path).ok().expect("coded take 1");
        let mut rc_arc = Arc::new(rc1);
        let mut p5 = Player::new(&comm_path, false, Box::new(Vec::new()));
        p5.live_parser = pc1;
        p5.note_consumed(-123);
        let tmp_code = dir.join("coded2.slp");
        std::fs::write(&tmp_code, make_coded_take(0x05)).unwrap();
        std::fs::rename(&tmp_code, &code_path).unwrap();
        assert_eq!(
            p5.refresh_live(&mut rc_arc, &code_path),
            RefreshOutcome::Idle
        );
        assert!(
            p5.live_replaced,
            "replacement take with altered Gecko codes must latch live_replaced"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn split_write_eof_metadata_polls_within_grace_and_salvages_after_timeout() {
        let dir =
            std::env::temp_dir().join(format!("melee-hd-comm-meta-grace-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let make_live = || {
            let mut raw = Vec::new();
            raw.push(melee_slippi::replay::event::PAYLOAD_SIZES);
            raw.push(1 + 4 * 3);
            raw.push(melee_slippi::replay::event::GAME_START);
            raw.extend_from_slice(&350u16.to_be_bytes());
            raw.push(melee_slippi::replay::event::PRE_FRAME);
            raw.extend_from_slice(&63u16.to_be_bytes());
            raw.push(melee_slippi::replay::event::POST_FRAME);
            raw.extend_from_slice(&52u16.to_be_bytes());
            raw.push(melee_slippi::replay::event::GAME_END);
            raw.extend_from_slice(&1u16.to_be_bytes());
            raw.push(melee_slippi::replay::event::GAME_START);
            raw.resize(raw.len() + 350, 0);
            raw.push(melee_slippi::replay::event::PRE_FRAME);
            let pre = raw.len();
            raw.resize(pre + 63, 0);
            raw[pre..pre + 4].copy_from_slice(&(-123i32).to_be_bytes());
            raw.push(melee_slippi::replay::event::POST_FRAME);
            let post = raw.len();
            raw.resize(post + 52, 0);
            raw[post..post + 4].copy_from_slice(&(-123i32).to_be_bytes());
            let mut file = b"{U\x03raw[$U#l".to_vec();
            file.extend_from_slice(&0u32.to_be_bytes());
            file.extend_from_slice(&raw);
            file
        };

        // Case 1: `raw` length finalizes with partial metadata in write 1, then completes in write 2.
        let slp1 = dir.join("split-meta.slp");
        let mut bytes = make_live();
        std::fs::write(&slp1, &bytes).unwrap();
        let comm_path = dir.join("comm.json");
        let json = format!(
            r#"{{"mode":"mirror","replay":"{}","commandId":"m1"}}"#,
            slp1.display().to_string().replace('\\', "\\\\")
        );
        std::fs::write(&comm_path, json).unwrap();
        let mut player = Player::new(&comm_path, false, Box::new(Vec::new()));
        let loaded = player.poll().expect("live replay loads");
        let mut replay = Arc::new(loaded.replay);
        assert!(replay.raw_live);

        // Finalize raw length + GAME_END + incomplete metadata tail (write 1).
        bytes.push(melee_slippi::replay::event::GAME_END);
        bytes.push(2);
        let raw_len = (bytes.len() - 15) as u32;
        bytes[11..15].copy_from_slice(&raw_len.to_be_bytes());
        bytes.extend_from_slice(b"U\x08metadata{U\x07players{}");
        std::fs::write(&slp1, &bytes).unwrap();

        let t0 = Instant::now();
        // Polling past the last frame (-122) consumes write 1 (clearing `raw_live`), but stays
        // waiting within METADATA_GRACE because metadata is still pending.
        assert!(
            !player.poll_wait(&mut replay, -122, t0),
            "poll_wait must keep polling within METADATA_GRACE for incomplete EOF metadata"
        );
        assert!(!replay.raw_live);
        assert_eq!(replay.played_on, None);

        // Write 2 finishes the metadata object -> poll_wait parses it and finishes immediately.
        bytes.extend_from_slice(b"U\x08playedOnSU\x08melee-hd}}");
        std::fs::write(&slp1, &bytes).unwrap();
        assert!(
            player.poll_wait(&mut replay, -122, t0 + std::time::Duration::from_millis(20)),
            "poll_wait must complete immediately once split-write EOF metadata arrives"
        );
        assert_eq!(replay.played_on.as_deref(), Some("melee-hd"));
        assert!(!player.timed_out());

        // Case 2: finalized live file with no usable metadata salvages after METADATA_GRACE.
        let slp2 = dir.join("no-meta.slp");
        let mut bytes2 = make_live();
        std::fs::write(&slp2, &bytes2).unwrap();
        let json2 = format!(
            r#"{{"mode":"mirror","replay":"{}","commandId":"m2"}}"#,
            slp2.display().to_string().replace('\\', "\\\\")
        );
        std::fs::write(&comm_path, json2).unwrap();
        let loaded2 = player.poll().expect("second live replay loads");
        let mut replay2 = Arc::new(loaded2.replay);
        bytes2.push(melee_slippi::replay::event::GAME_END);
        bytes2.push(2);
        let raw_len2 = (bytes2.len() - 15) as u32;
        bytes2[11..15].copy_from_slice(&raw_len2.to_be_bytes());
        std::fs::write(&slp2, &bytes2).unwrap();

        let t1 = Instant::now();
        assert!(!player.poll_wait(&mut replay2, -122, t1));
        assert!(
            player.poll_wait(
                &mut replay2,
                -122,
                t1 + METADATA_GRACE + std::time::Duration::from_millis(10)
            ),
            "missing EOF metadata must salvage cleanly once METADATA_GRACE expires"
        );
        assert!(!player.timed_out());

        // Case 3: 3-write finalization (GAME_END first while raw_len is still 0, then raw_len
        // patch, then metadata): opportunistic polling while playing earlier frames (`!at_stream_end`)
        // must NOT start/expire METADATA_GRACE; once at EOF it waits within METADATA_GRACE AND does
        // not deep-clone a shared Arc when a poll has no committable changes.
        let slp3 = dir.join("three-write.slp");
        let mut bytes3 = make_live();
        std::fs::write(&slp3, &bytes3).unwrap();
        let json3 = format!(
            r#"{{"mode":"mirror","replay":"{}","commandId":"m3"}}"#,
            slp3.display().to_string().replace('\\', "\\\\")
        );
        std::fs::write(&comm_path, json3).unwrap();
        let loaded3 = player.poll().expect("third live replay loads");
        let mut replay3 = Arc::new(loaded3.replay);

        // Write 1: GAME_END appended while raw_len stays 0 (`raw_live == true`, `game_ended == true`).
        bytes3.push(melee_slippi::replay::event::GAME_END);
        bytes3.push(2);
        std::fs::write(&slp3, &bytes3).unwrap();
        let t_early = Instant::now();
        // Polling while still on frame -123 (`!at_stream_end`) must NOT expire METADATA_GRACE even
        // if >500ms passes before playback reaches EOF (-122).
        assert!(player.poll_wait(&mut replay3, -123, t_early));
        assert!(player.poll_wait(
            &mut replay3,
            -123,
            t_early + METADATA_GRACE + std::time::Duration::from_secs(1)
        ));

        let t2 = t_early + METADATA_GRACE + std::time::Duration::from_secs(2);
        assert!(
            !player.poll_wait(&mut replay3, -122, t2),
            "GAME_END before raw_len patch must still wait within METADATA_GRACE at stream end"
        );
        assert!(replay3.game_ended && replay3.raw_live);

        // Write 2: raw_len patched + incomplete metadata tail. Hold a second Arc reference and
        // verify a subsequent incomplete-metadata growth does NOT deep-clone `replay3`.
        let raw_len3 = (bytes3.len() - 15) as u32;
        bytes3[11..15].copy_from_slice(&raw_len3.to_be_bytes());
        bytes3.extend_from_slice(b"U\x08metadata{");
        std::fs::write(&slp3, &bytes3).unwrap();
        assert!(!player.poll_wait(
            &mut replay3,
            -122,
            t2 + std::time::Duration::from_millis(10)
        ));
        assert!(!replay3.raw_live);

        let shared_ref = Arc::clone(&replay3);
        bytes3.extend_from_slice(b"U\x07players{}");
        std::fs::write(&slp3, &bytes3).unwrap();
        assert!(!player.poll_wait(
            &mut replay3,
            -122,
            t2 + std::time::Duration::from_millis(20)
        ));
        assert!(
            Arc::ptr_eq(&replay3, &shared_ref),
            "no-op incomplete metadata poll must not deep-clone shared Arc<Replay>"
        );
        drop(shared_ref);

        // Write 3: complete metadata -> parsed & completes immediately.
        bytes3.extend_from_slice(b"U\x08playedOnSU\x08melee-hd}}");
        std::fs::write(&slp3, &bytes3).unwrap();
        assert!(
            player.poll_wait(
                &mut replay3,
                -122,
                t2 + std::time::Duration::from_millis(30)
            ),
            "3-write EOF metadata completion must finish immediately"
        );
        assert_eq!(replay3.played_on.as_deref(), Some("melee-hd"));

        // Case 4: incomplete final frame (PRE_FRAME without POST_FRAME) followed by GAME_END must
        // be treated as stream end so METADATA_GRACE still runs before termination. Also verify
        // atomic replacement of `comm.json` with identical length and mtime still reloads.
        let slp4 = dir.join("incomplete-end.slp");
        let mut bytes4 = make_live();
        std::fs::write(&slp4, &bytes4).unwrap();
        let fixed_time = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let write_comm_same_mtime = |path: &Path, json: &str| {
            let tmp = dir.join("comm.tmp");
            std::fs::write(&tmp, json).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&tmp)
                .unwrap()
                .set_modified(fixed_time)
                .unwrap();
            std::fs::rename(&tmp, path).unwrap();
        };
        let json4a = format!(
            r#"{{"mode":"mirror","replay":"{}","commandId":"a4"}}"#,
            slp4.display().to_string().replace('\\', "\\\\")
        );
        let json4b = format!(
            r#"{{"mode":"mirror","replay":"{}","commandId":"b4"}}"#,
            slp4.display().to_string().replace('\\', "\\\\")
        );
        assert_eq!(json4a.len(), json4b.len());
        write_comm_same_mtime(&comm_path, &json4a);
        let _ = player.poll().expect("case 4a loads");
        write_comm_same_mtime(&comm_path, &json4b);
        // Simulate the periodic FileId recheck interval having elapsed on Windows (on Unix `stat`
        // detects the new inode immediately).
        player.comm.last_open = None;
        let loaded4 = player
            .poll()
            .expect("atomic same-len same-mtime comm replacement must reload via file_id");
        let mut replay4 = Arc::new(loaded4.replay);

        // Append PRE_FRAME for frame -122 (no POST_FRAME!) + GAME_END.
        bytes4.push(melee_slippi::replay::event::PRE_FRAME);
        let pre = bytes4.len();
        bytes4.resize(pre + 63, 0);
        bytes4[pre..pre + 4].copy_from_slice(&(-122i32).to_be_bytes());
        bytes4.push(melee_slippi::replay::event::GAME_END);
        bytes4.push(2);
        std::fs::write(&slp4, &bytes4).unwrap();
        let t4 = Instant::now();
        assert!(
            !player.poll_wait(&mut replay4, -122, t4),
            "incomplete final frame after GAME_END must enter METADATA_GRACE instead of terminating"
        );
        assert!(replay4.game_ended);
        assert!(replay4.frames.get(&-122).is_some_and(|f| !f.complete));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn comm_load_preserves_queue_on_transient_error_and_rechecks_after_interval() {
        let dir = std::env::temp_dir().join(format!(
            "melee-hd-comm-recheck-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let comm_path = dir.join("comm.json");
        let fixed_time = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let write_same_mtime = |json: &str| {
            let tmp = dir.join("comm.tmp");
            std::fs::write(&tmp, json).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&tmp)
                .unwrap()
                .set_modified(fixed_time)
                .unwrap();
            std::fs::rename(&tmp, &comm_path).unwrap();
        };
        let q1 = r#"{"mode":"queue","queue":[{"path":"a.slp"},{"path":"b.slp"}],"commandId":"1"}"#;
        let q2 = r#"{"mode":"queue","queue":[{"path":"c.slp"},{"path":"d.slp"}],"commandId":"2"}"#;
        assert_eq!(q1.len(), q2.len());
        write_same_mtime(q1);

        let t0 = Instant::now();
        let mut comm = Comm::new(&comm_path);
        comm.load_at(t0);
        assert_eq!(comm.settings.queue.len(), 2);
        assert_eq!(comm.settings.command_id, "1");
        // Advance queue to the second entry.
        comm.settings.queue.pop_front();
        assert_eq!(comm.settings.queue.front().unwrap().path, "b.slp");

        // On Windows, a transient sharing violation on open must preserve the active queue rather
        // than calling `settings.read("")` and restarting from entry 0.
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;
            let _lock = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(0)
                .open(&comm_path)
                .unwrap();
            comm.load_at(t0 + COMM_ID_RECHECK);
            assert_eq!(comm.settings.mode, "queue");
            assert_eq!(comm.settings.command_id, "1");
            assert_eq!(comm.settings.queue.len(), 1);
            assert_eq!(comm.settings.queue.front().unwrap().path, "b.slp");
        }

        // After replacing atomically with identical len & mtime, `load_at(t0 + COMM_ID_RECHECK)`
        // must detect the new file identity and reload `q2`.
        write_same_mtime(q2);
        comm.load_at(t0 + COMM_ID_RECHECK * 2);
        assert_eq!(comm.settings.command_id, "2");
        assert_eq!(comm.settings.queue.front().unwrap().path, "c.slp");

        // Deleting the file (`NotFound`) still resets settings (leaving `queue` intact, matching
        // `a_file_that_cant_be_read_resets_the_settings_but_not_the_queue`).
        std::fs::remove_file(&comm_path).unwrap();
        comm.load_at(t0 + COMM_ID_RECHECK * 3);
        assert_eq!(comm.settings.mode, "normal");
        assert_eq!(comm.settings.command_id, "");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn replay_stamp_catches_same_len_same_mtime_atomic_replacement() {
        let dir = std::env::temp_dir().join(format!(
            "melee-hd-replay-stamp-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("game.slp");
        let fixed_time = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let write_fixed = |bytes: &[u8]| {
            let tmp = dir.join("game.tmp");
            std::fs::write(&tmp, bytes).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&tmp)
                .unwrap()
                .set_modified(fixed_time)
                .unwrap();
            std::fs::rename(&tmp, &target).unwrap();
        };

        write_fixed(b"AAAA-replay-bytes");
        let f1 = std::fs::File::open(&target).unwrap();
        let stamp1 = ReplayStamp::from_file(&f1).expect("stamp1");
        drop(f1);

        let t0 = Instant::now();
        let mut last_check = t0;
        assert!(stamp1.matches_path(&target, t0, &mut last_check, true));

        // Atomically replace with identical length and identical mtime.
        write_fixed(b"BBBB-replay-bytes");
        assert!(
            !stamp1.matches_path(&target, t0, &mut last_check, true),
            "force_id_check must catch same-len, same-mtime atomic replacement"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn non_regular_and_locked_replays_cache_without_reopening_or_blocking() {
        let dir = std::env::temp_dir().join(format!(
            "melee-hd-comm-nonreg-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        // 1. Directory path (non-regular on all OSes): fails promptly and caches Failed without
        // reopening.
        let sub = dir.join("subdir.slp");
        std::fs::create_dir_all(&sub).unwrap();
        let mut comm = Comm::new(dir.join("comm.json"));
        comm.settings.mode = "normal".into();
        comm.settings.replay = sub.to_string_lossy().into_owned();
        assert!(comm.load_game().is_none());
        assert!(matches!(
            comm.defer_wait
                .as_ref()
                .map(|c| (&c.kind, c.stamp.is_regular)),
            Some((BootCacheKind::Failed, false))
        ));
        // Second poll hits cache without panicking or clearing it.
        assert!(comm.load_game().is_none());
        assert!(matches!(
            comm.defer_wait.as_ref().map(|c| &c.kind),
            Some(BootCacheKind::Failed)
        ));

        // 2. Unix FIFO: must return promptly without blocking and cache Failed with !is_regular.
        #[cfg(unix)]
        {
            use std::ffi::CString;
            use std::os::unix::ffi::OsStrExt as _;
            let fifo = dir.join("pipe.slp");
            let c_path = CString::new(fifo.as_os_str().as_bytes()).unwrap();
            let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
            assert_eq!(rc, 0, "mkfifo failed: {}", std::io::Error::last_os_error());
            comm.settings.replay = fifo.to_string_lossy().into_owned();
            comm.defer_wait = None;
            assert!(comm.load_game().is_none());
            assert!(matches!(
                comm.defer_wait
                    .as_ref()
                    .map(|c| (&c.kind, c.stamp.is_regular)),
                Some((BootCacheKind::Failed, false))
            ));
            // Repeated poll hits cache without opening the FIFO.
            assert!(comm.load_game().is_none());
        }

        // 3. Windows sharing violation: Io error still populates the 250 ms retry backoff using
        // path metadata instead of trying to reopen the locked file.
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;
            let locked = dir.join("locked.slp");
            std::fs::write(&locked, b"not-yet-unlocked").unwrap();
            let _hold = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(0)
                .open(&locked)
                .unwrap();
            comm.settings.replay = locked.to_string_lossy().into_owned();
            comm.defer_wait = None;
            assert!(comm.load_game().is_none());
            assert!(matches!(
                comm.defer_wait.as_ref().map(|c| &c.kind),
                Some(BootCacheKind::Io { .. })
            ));
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_switch_restore_active_preserves_current_clip_and_skips_rejected_candidate() {
        let mut f = File::new("restore-active");
        let a_raw = f.replay("a.slp");
        let b_raw = f.replay("b.slp");
        let a_str = json_str(&a_raw);
        let b_str = json_str(&b_raw);
        f.write(&format!(
            r#"{{"mode":"normal","replay":"{a_str}","commandId":"cmd-a","startFrame":-123,"endFrame":500}}"#
        ));

        let mut p = Player::new(f.comm(), false, Box::new(Lines::default()));
        let loaded_a = p.poll().expect("replay A loads");
        assert_eq!(loaded_a.watch.end_frame, 500);
        p.note_consumed(5);

        // Queue candidate B with an earlier endFrame, poll it, then simulate boot rejection.
        f.write(&format!(
            r#"{{"mode":"normal","replay":"{b_str}","commandId":"cmd-b","startFrame":-123,"endFrame":2}}"#
        ));
        let prev = p.take_active();
        let loaded_b = p.poll().expect("replay B parses");
        assert_eq!(loaded_b.watch.end_frame, 2);
        assert_eq!(p.comm.current.end_frame, 2);

        p.restore_active(prev);
        assert_eq!(p.comm.current.end_frame, 500);
        assert_eq!(p.comm.current.path, a_raw);
        assert_eq!(p.last_consumed, Some(5));
        assert!(
            !p.ends_at(4),
            "still-playing replay A must keep its own endFrame (500) rather than rejected B's (2)"
        );
        assert!(
            !p.comm.is_new_replay(),
            "rejected candidate B must stay marked as seen so it is not retried in a loop"
        );
    }

    #[test]
    fn poll_candidate_defers_cout_until_commit_and_skips_corrupt_queue_entry() {
        let mut f = File::new("candidate-and-queue");
        let a_raw = f.replay("a.slp");
        let c_raw = f.replay("c.slp");
        let bad_path = f.dir.join("bad.slp");
        std::fs::write(&bad_path, b"not a valid slippi replay").unwrap();
        let bad_raw = bad_path.display().to_string();

        let (a_str, bad_str, c_str) = (json_str(&a_raw), json_str(&bad_raw), json_str(&c_raw));
        f.write(&format!(
            r#"{{"mode":"queue","queue":[{{"path":"{a_str}"}},{{"path":"{bad_str}"}},{{"path":"{c_str}"}}]}}"#
        ));

        let lines = Lines::default();
        let mut p = Player::new(f.comm(), true, Box::new(lines.clone()));
        let loaded_a = p.poll_candidate().expect("queue entry A loads");
        assert!(
            lines.take().is_empty(),
            "poll_candidate must not print --cout headers before match boot commits"
        );
        p.commit_start(&loaded_a.watch, Player::is_lras(&loaded_a.replay));
        assert!(lines.take().contains(&format!("[FILE_PATH] {a_raw}")));

        // After A finishes, advance queue: corrupt B is skipped immediately and valid C loads.
        assert!(p.poll_candidate().is_none()); // pops A
        let loaded_c = p
            .poll_candidate()
            .expect("corrupt queue entry B must be skipped so valid C loads");
        assert_eq!(loaded_c.watch.path, c_raw);
        assert!(
            lines.take().is_empty(),
            "skipped corrupt entry and uncommitted C must emit no --cout headers"
        );
        p.commit_start(&loaded_c.watch, Player::is_lras(&loaded_c.replay));
        assert!(lines.take().contains(&format!("[FILE_PATH] {c_raw}")));
    }

    #[test]
    fn empty_or_partial_header_queue_entry_stays_pending_until_completed() {
        let mut f = File::new("pending-empty");
        let growing = f.dir.join("growing.slp");
        std::fs::write(&growing, b"").unwrap();
        let growing_raw = growing.display().to_string();
        let growing_str = json_str(&growing_raw);
        f.write(&format!(
            r#"{{"mode":"queue","queue":[{{"path":"{growing_str}"}}]}}"#
        ));

        let mut p = Player::new(f.comm(), false, Box::new(Lines::default()));
        // 0-byte newly created file must remain Pending, not skipped as TerminalFailed.
        assert!(matches!(p.poll_status(), PollOutcome::Pending(_)));
        // Incomplete `{` UBJSON prefix must also remain Pending.
        std::fs::write(&growing, b"{U\x03raw").unwrap();
        assert!(matches!(p.poll_status(), PollOutcome::Pending(_)));
        // Split `.slpz` header (< 24 bytes) must also remain Pending.
        std::fs::write(&growing, b"\x00\x00\x00\x00\x00\x00\x00\x18").unwrap();
        assert!(matches!(p.poll_status(), PollOutcome::Pending(_)));
        // Complete 24-byte `.slpz` header whose body has not reached `events` offset yet must
        // remain Pending instead of falling into the raw `.slp` parser and skipping immediately.
        let mut partial_slpz = Vec::with_capacity(32);
        partial_slpz.extend_from_slice(&0u32.to_be_bytes()); // version 0
        partial_slpz.extend_from_slice(&24u32.to_be_bytes()); // payload_sizes
        partial_slpz.extend_from_slice(&40u32.to_be_bytes()); // game_start
        partial_slpz.extend_from_slice(&80u32.to_be_bytes()); // metadata
        partial_slpz.extend_from_slice(&120u32.to_be_bytes()); // events (past current EOF)
        partial_slpz.extend_from_slice(&256u32.to_be_bytes()); // events_size
        partial_slpz.extend_from_slice(&[0u8; 8]);
        std::fs::write(&growing, &partial_slpz).unwrap();
        assert!(matches!(p.poll_status(), PollOutcome::Pending(_)));
        // Once the full replay lands, it loads cleanly without having been dropped from the queue.
        std::fs::copy(bench("fox-fox-fd"), &growing).unwrap();
        match p.poll_status() {
            PollOutcome::Loaded(loaded) => assert_eq!(loaded.watch.path, growing_raw),
            _ => panic!("completed replay must load cleanly after pending header write"),
        }
    }

    #[test]
    fn pending_key_changes_when_queue_skips_terminal_entry_to_next_pending() {
        let mut f = File::new("pending-key");
        let a = f.dir.join("a_corrupt.slp");
        let b = f.dir.join("b_growing.slp");
        std::fs::write(&a, b"").unwrap();
        std::fs::write(&b, b"").unwrap();
        let a_str = json_str(&a.display().to_string());
        let b_raw = b.display().to_string();
        let b_str = json_str(&b_raw);
        f.write(&format!(
            r#"{{"mode":"queue","queue":[{{"path":"{a_str}"}},{{"path":"{b_str}"}}]}}"#
        ));
        let mut p = Player::new(f.comm(), false, Box::new(Lines::default()));
        let key_a = match p.poll_status() {
            PollOutcome::Pending(k) => k,
            _ => panic!("expected Pending for a"),
        };
        // Turn A into a terminal corrupt file so the next poll skips A and lands on pending B.
        std::fs::write(&a, b"not a slippi file at all").unwrap();
        let key_b = match p.poll_status() {
            PollOutcome::Pending(k) => k,
            _ => panic!("expected Pending for b after skipping corrupt a"),
        };
        assert_ne!(
            key_a, key_b,
            "pending key must change when queue advances to a different pending entry"
        );
        assert_eq!(key_b.path, b_raw);
        assert_eq!(key_b.queue_index, Some(1));
    }

    #[test]
    fn all_corrupt_queue_reports_skipped_terminal_and_becomes_idle() {
        let mut f = File::new("all-corrupt-queue");
        let corrupt = f.dir.join("corrupt.slp");
        std::fs::write(&corrupt, b"not a valid slippi replay").unwrap();
        let subdir = f.dir.join("dir_entry");
        std::fs::create_dir_all(&subdir).unwrap();
        let corrupt_str = json_str(&corrupt.display().to_string());
        let dir_str = json_str(&subdir.display().to_string());
        f.write(&format!(
            r#"{{"mode":"queue","queue":[{{"path":"{corrupt_str}"}},{{"path":"{dir_str}"}}]}}"#
        ));

        let mut p = Player::new(f.comm(), false, Box::new(Lines::default()));
        assert!(matches!(p.poll_status(), PollOutcome::Idle));
        assert_eq!(
            p.take_skipped_terminal(),
            2,
            "both unreadable queue entries must be reported as skipped"
        );
        assert_eq!(p.take_skipped_terminal(), 0);
        assert!(matches!(p.poll_status(), PollOutcome::Idle));
    }

    #[test]
    fn empty_path_queue_entry_is_skipped_without_exiting_before_valid_tail() {
        let mut f = File::new("empty-path-queue");
        let valid1 = f.dir.join("valid1.slp");
        let valid2 = f.dir.join("valid2.slp");
        std::fs::copy(bench("fox-fox-fd"), &valid1).unwrap();
        std::fs::copy(bench("fox-fox-fd"), &valid2).unwrap();
        let v1_raw = valid1.display().to_string();
        let v2_raw = valid2.display().to_string();
        let v1_str = json_str(&v1_raw);
        let v2_str = json_str(&v2_raw);
        f.write(&format!(
            r#"{{"mode":"queue","queue":[{{"path":"{v1_str}"}},{{"path":""}},{{"path":"{v2_str}"}}]}}"#
        ));

        let mut p = Player::new(f.comm(), false, Box::new(Lines::default()));
        match p.poll_status() {
            PollOutcome::Loaded(l) => assert_eq!(l.watch.path, v1_raw),
            _ => panic!("expected first valid replay"),
        }
        // First Idle pops finished valid1.
        assert!(matches!(p.poll_status(), PollOutcome::Idle));
        assert_eq!(p.take_skipped_terminal(), 0);
        // Next poll must skip the empty-path middle entry internally and load valid2 directly
        // instead of returning a second Idle that would prematurely end hidden playback.
        match p.poll_status() {
            PollOutcome::Loaded(l) => assert_eq!(l.watch.path, v2_raw),
            _ => panic!("expected second valid replay after skipping empty path entry"),
        }
        assert_eq!(p.take_skipped_terminal(), 1);
    }
}
