//! The player's matches saved as Slippi replays: melee-sim's recorder (`game::record`) runs
//! in every match of the player's own (not a replay's), and when the match is left its
//! recording goes to the replays folder as `Game_YYYYMMDDTHHMMSS.slp`, named by the local time
//! the match started, as Slippi Dolphin names its replays, or as `.slpz` with Compress replays
//! on (design call 12 of docs/milestone-7.md: off by default, as Slippi's own tools read only
//! `.slp`).

use std::path::PathBuf;
use std::sync::{Arc, Mutex, TryLockError, Weak};
use std::time::{Duration, Instant, SystemTime};

use melee_sim::game::record::Recorder;
use melee_slippi::write::Metadata;

/// Where a match's recording goes, and when it started.
#[derive(Clone)]
pub struct Recording {
    dir: PathBuf,
    /// Saved compressed, as `.slpz` (`melee_slippi::slpz`).
    compress: bool,
    started: SystemTime,
    local: [u32; 6],
}

impl Recording {
    /// A recording of a match starting now, for `dir`, or the settings folder's replays folder,
    /// compressed or not.
    pub fn new(dir: Option<&str>, compress: bool) -> Recording {
        Recording {
            compress,
            dir: dir
                .filter(|d| !d.is_empty())
                .map_or_else(default_dir, PathBuf::from),
            started: SystemTime::now(),
            local: local_now(),
        }
    }

    /// Writes the recording, unless nothing was recorded: the file's path.
    pub fn save(&self, r: &Recorder) -> Result<Option<PathBuf>, String> {
        if r.last_frame().is_none() {
            return Ok(None);
        }
        self.save_raw(r.raw(), &Metadata::of(r, self.started))
    }

    /// Writes an already-captured raw event stream and metadata as a `.slp` or `.slpz` file.
    pub fn save_raw(&self, raw: &[u8], meta: &Metadata) -> Result<Option<PathBuf>, String> {
        if raw.is_empty() {
            return Ok(None);
        }
        let mut file = melee_slippi::write::slp(raw, meta);
        let mut ext = "slp";
        if self.compress {
            match melee_slippi::slpz::compress(&file) {
                Ok(z) => (file, ext) = (z, melee_slippi::slpz::EXTENSION),
                // Never expected of the recorder's own file: kept uncompressed rather than lost.
                Err(e) => eprintln!("the replay is saved uncompressed: {e}"),
            }
        }
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("{}: {e}", self.dir.display()))?;
        let name = melee_slippi::write::file_name(self.local);
        let stem = name.trim_end_matches(".slp");
        // Two matches started in the same second keep both, compressed or not.
        let taken = |s: &str| {
            ["slp", melee_slippi::slpz::EXTENSION]
                .iter()
                .any(|x| self.dir.join(format!("{s}.{x}")).exists())
        };
        let mut base = stem.to_owned();
        let mut n = 1;
        while taken(&base) {
            base = format!("{stem}-{n}");
            n += 1;
        }
        let path = self.dir.join(format!("{base}.{ext}"));
        melee_slippi::write::write_atomic(&path, &file)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Some(path))
    }
}

/// Mirror of an in-progress Slippi replay so the GPU hang watchdog can save it even if the main
/// thread is wedged inside a driver call.
pub struct LiveReplay {
    recording: Recording,
    raw: Vec<u8>,
    meta: Metadata,
}

/// Shared slot holding a session's in-progress [`LiveReplay`], updated incrementally each tick
/// and cleared once the match saves normally.
#[derive(Clone, Default)]
pub struct LiveSlot(Arc<Mutex<Option<LiveReplay>>>);

impl LiveSlot {
    /// Copies any newly recorded raw bytes and updated metadata from `r`.
    pub fn sync(&self, recording: &Recording, r: &Recorder) {
        if r.last_frame().is_none() {
            return;
        }
        self.sync_raw(recording, r.raw(), Metadata::of(r, recording.started));
    }

    /// Mirrors `raw` and `meta` into the slot, appending only new bytes when growing.
    pub fn sync_raw(&self, recording: &Recording, raw: &[u8], meta: Metadata) {
        let mut guard = self.0.lock().unwrap_or_else(|p| p.into_inner());
        match guard.as_mut() {
            Some(live) if live.raw.len() <= raw.len() => {
                live.raw.extend_from_slice(&raw[live.raw.len()..]);
                live.meta = meta;
            }
            _ => {
                *guard = Some(LiveReplay {
                    recording: recording.clone(),
                    raw: raw.to_vec(),
                    meta,
                });
            }
        }
    }

    /// Clears the mirrored replay once the match saves normally or ends.
    pub fn clear(&self) {
        *self.0.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }

    /// Weak saver handle for the GPU hang watchdog.
    pub fn saver(&self) -> ReplaySaver {
        ReplaySaver(Arc::downgrade(&self.0))
    }
}

/// Weak handle that saves an in-progress [`LiveReplay`] on GPU hang.
#[derive(Clone)]
pub struct ReplaySaver(Weak<Mutex<Option<LiveReplay>>>);

impl ReplaySaver {
    /// Whether the owning session is still alive.
    pub fn alive(&self) -> bool {
        self.0.strong_count() > 0
    }

    /// Saves the mirrored replay if one is in progress (taking it so it is saved at most once).
    pub fn save(&self) {
        let Some(slot) = self.0.upgrade() else {
            return;
        };
        let deadline = Instant::now() + Duration::from_millis(500);
        let live = loop {
            match slot.try_lock() {
                Ok(mut guard) => break guard.take(),
                Err(TryLockError::Poisoned(p)) => break p.into_inner().take(),
                Err(TryLockError::WouldBlock) => {
                    if Instant::now() >= deadline {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        };
        if let Some(live) = live {
            if let Some(note) = &live.meta.playback_note {
                eprintln!("the match's replay {note}");
            }
            match live.recording.save_raw(&live.raw, &live.meta) {
                Ok(Some(path)) => eprintln!("saved the replay {}", path.display()),
                Ok(None) => {}
                Err(e) => eprintln!("the replay couldn't be saved: {e}"),
            }
        }
    }
}

/// The settings folder's `replays` (before 2026-11-14, `replays` beside the executable, which
/// stays as it was: written nowhere, nothing moved).
pub fn default_dir() -> PathBuf {
    crate::settings::folder().join("replays")
}

/// The local date and time of day, as Slippi names replays by: on Windows the system's local
/// time, elsewhere UTC.
pub fn local_now() -> [u32; 6] {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::SYSTEMTIME;
        use windows_sys::Win32::System::SystemInformation::GetLocalTime;
        let mut t = SYSTEMTIME {
            wYear: 0,
            wMonth: 0,
            wDayOfWeek: 0,
            wDay: 0,
            wHour: 0,
            wMinute: 0,
            wSecond: 0,
            wMilliseconds: 0,
        };
        // SAFETY: GetLocalTime fills the struct it's given.
        unsafe { GetLocalTime(&mut t) };
        [t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond].map(u32::from)
    }
    #[cfg(not(windows))]
    {
        melee_slippi::write::civil(SystemTime::now())
    }
}
