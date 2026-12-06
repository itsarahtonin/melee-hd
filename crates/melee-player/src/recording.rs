//! The player's matches saved as Slippi replays: melee-sim's recorder (`game::record`) runs
//! in every match of the player's own (not a replay's), and when the match is left its
//! recording goes to the replays folder as `Game_YYYYMMDDTHHMMSS.slp`, named by the local time
//! the match started, as Slippi Dolphin names its replays, or as `.slpz` with Compress replays
//! on (design call 12 of docs/milestone-7.md: off by default, as Slippi's own tools read only
//! `.slp`).

use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, TryLockError, Weak, mpsc};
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
        // Probe/create the target directory BEFORE serializing and compressing the replay so an
        // unwritable folder fails fast instead of recompressing retained failed jobs on every
        // match end.
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("{}: {e}", self.dir.display()))?;
        let mut file = melee_slippi::write::slp(raw, meta);
        let mut ext = "slp";
        if self.compress {
            match melee_slippi::slpz::compress(&file) {
                Ok(z) => (file, ext) = (z, melee_slippi::slpz::EXTENSION),
                // Never expected of the recorder's own file: kept uncompressed rather than lost.
                Err(e) => eprintln!("the replay is saved uncompressed: {e}"),
            }
        }
        let name = melee_slippi::write::file_name(self.local);
        let stem = name.trim_end_matches(".slp");
        // Two matches started in the same second keep both, compressed or not.
        let taken = |s: &str| {
            ["slp", melee_slippi::slpz::EXTENSION]
                .iter()
                .any(|x| self.dir.join(format!("{s}.{x}")).exists())
        };
        let mut n = 0usize;
        let path = loop {
            let base = if n == 0 {
                stem.to_owned()
            } else {
                format!("{stem}-{n}")
            };
            n += 1;
            if taken(&base) {
                continue;
            }
            let candidate = self.dir.join(format!("{base}.{ext}"));
            match melee_slippi::write::write_atomic_new(&candidate, &file) {
                Ok(()) => break candidate,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("{}: {e}", candidate.display())),
            }
        };
        Ok(Some(path))
    }
}

enum SaveJob {
    Recorder {
        recording: Recording,
        recorder: Box<Recorder>,
    },
    #[cfg_attr(not(test), allow(dead_code))]
    Raw {
        recording: Recording,
        raw: Vec<u8>,
        meta: Metadata,
    },
    #[cfg(test)]
    Delay(Duration),
}

/// Maximum failed replay save jobs retained for retry so a permanently unwritable drive cannot
/// accumulate unbounded memory over a long session.
const MAX_FAILED_JOBS: usize = 16;

impl SaveJob {
    fn try_run(&self) -> Result<Option<PathBuf>, String> {
        match self {
            SaveJob::Recorder {
                recording,
                recorder,
            } => recording.save(recorder),
            SaveJob::Raw {
                recording,
                raw,
                meta,
            } => recording.save_raw(raw, meta),
            #[cfg(test)]
            SaveJob::Delay(d) => {
                std::thread::sleep(*d);
                Ok(None)
            }
        }
    }

    /// Last-resort fallback into the OS temp folder when the configured replay folder stays
    /// unwritable at shutdown or watchdog exit.
    fn try_run_recovery(&self) -> Result<Option<PathBuf>, String> {
        let dir = std::env::temp_dir().join("melee-hd-unsaved-replays");
        match self {
            SaveJob::Recorder {
                recording,
                recorder,
            } => {
                let mut rec = recording.clone();
                rec.dir = dir;
                rec.save(recorder)
            }
            SaveJob::Raw {
                recording,
                raw,
                meta,
            } => {
                let mut rec = recording.clone();
                rec.dir = dir;
                rec.save_raw(raw, meta)
            }
            #[cfg(test)]
            SaveJob::Delay(_) => Ok(None),
        }
    }

    /// Runs the save with short bounded retries on transient I/O errors; returns `Some(self)` if
    /// all immediate attempts failed so the caller can retain it for later retry/recovery.
    fn run_with_retries(self) -> Option<Self> {
        let delays = [
            Duration::ZERO,
            Duration::from_millis(50),
            Duration::from_millis(150),
        ];
        let mut last_err = String::new();
        for delay in delays {
            if !delay.is_zero() {
                std::thread::sleep(delay);
            }
            match self.try_run() {
                Ok(Some(path)) => {
                    eprintln!("saved the replay {}", path.display());
                    return None;
                }
                Ok(None) => return None,
                Err(e) => last_err = e,
            }
        }
        eprintln!("the replay couldn't be saved (retained for retry): {last_err}");
        Some(self)
    }
}

fn recover_evicted(job: SaveJob) {
    match job.try_run_recovery() {
        Ok(Some(path)) => eprintln!(
            "failed replay queue full; recovered oldest replay to {}",
            path.display()
        ),
        Ok(None) => {}
        Err(e) => eprintln!(
            "failed replay queue full; oldest replay lost (recovery fallback failed: {e})"
        ),
    }
}

fn push_failed(failed: &Mutex<Vec<SaveJob>>, job: SaveJob) {
    let evicted = {
        let mut list = failed.lock().unwrap_or_else(|p| p.into_inner());
        let evicted = if list.len() >= MAX_FAILED_JOBS {
            Some(list.remove(0))
        } else {
            None
        };
        list.push(job);
        evicted
    };
    if let Some(old) = evicted {
        recover_evicted(old);
    }
}

fn retry_failed_jobs(
    failed: &Mutex<Vec<SaveJob>>,
    pending: Option<&Arc<(Mutex<usize>, Condvar)>>,
    recovery_fallback: bool,
) {
    // Keep recovery work counted as pending BEFORE taking jobs from `failed` so a concurrent
    // `ReplayDrain::wait` never observes `pending == 0 && failed.is_empty()` mid-write.
    let _guard = pending.map(PendingGuard::new);
    let jobs = {
        let mut list = failed.lock().unwrap_or_else(|p| p.into_inner());
        std::mem::take(&mut *list)
    };
    if jobs.is_empty() {
        return;
    }
    let mut still_failed = Vec::new();
    for job in jobs {
        match job.try_run() {
            Ok(Some(path)) => eprintln!("saved the replay {}", path.display()),
            Ok(None) => {}
            Err(e) => {
                if recovery_fallback {
                    match job.try_run_recovery() {
                        Ok(Some(path)) => {
                            eprintln!(
                                "the replay folder was unwritable ({e}); recovered replay to {}",
                                path.display()
                            );
                            continue;
                        }
                        Ok(None) => continue,
                        Err(e2) => {
                            eprintln!(
                                "the replay couldn't be saved ({e}; recovery fallback failed: {e2})"
                            );
                        }
                    }
                } else {
                    still_failed.push(job);
                }
            }
        }
    }
    let mut evicted = Vec::new();
    if !still_failed.is_empty() {
        let mut list = failed.lock().unwrap_or_else(|p| p.into_inner());
        for job in still_failed {
            if list.len() >= MAX_FAILED_JOBS {
                evicted.push(list.remove(0));
            }
            list.push(job);
        }
    }
    for old in evicted {
        recover_evicted(old);
    }
}

struct PendingGuard(Arc<(Mutex<usize>, Condvar)>);

impl PendingGuard {
    fn new(pending: &Arc<(Mutex<usize>, Condvar)>) -> Self {
        let mut count = pending.0.lock().unwrap_or_else(|p| p.into_inner());
        *count += 1;
        Self(Arc::clone(pending))
    }
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        let mut count = self.0.0.lock().unwrap_or_else(|p| p.into_inner());
        *count = count.saturating_sub(1);
        if *count == 0 {
            self.0.1.notify_all();
        }
    }
}

/// Weak handle that waits for an owner's [`BackgroundSaver`] to finish queued replay writes and
/// retries any retained failed jobs before the GPU hang watchdog terminates the process.
#[derive(Clone)]
pub struct ReplayDrain {
    pending: Weak<(Mutex<usize>, Condvar)>,
    failed: Weak<Mutex<Vec<SaveJob>>>,
}

impl ReplayDrain {
    /// Whether the owning [`BackgroundSaver`] is still alive.
    pub fn alive(&self) -> bool {
        self.pending.strong_count() > 0
    }

    /// Waits up to `timeout` for all queued replay saves to reach 0, then retries any failed jobs
    /// (with temp-dir recovery fallback if the configured replay directory is still unwritable).
    pub fn wait(&self, timeout: Duration) -> bool {
        let Some(pending) = self.pending.upgrade() else {
            return true;
        };
        let deadline = Instant::now() + timeout;
        let mut count = pending.0.lock().unwrap_or_else(|p| p.into_inner());
        let mut drained = true;
        while *count > 0 {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                drained = false;
                break;
            };
            let (guard, res) = pending
                .1
                .wait_timeout(count, left)
                .unwrap_or_else(|p| p.into_inner());
            count = guard;
            if res.timed_out() && *count > 0 {
                drained = false;
                break;
            }
        }
        drop(count);
        if let Some(failed) = self.failed.upgrade() {
            let has_failed = !failed.lock().unwrap_or_else(|p| p.into_inner()).is_empty();
            if has_failed {
                let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                    return false;
                };
                // Run final recovery on a helper thread bounded by `deadline` so an unresponsive
                // replay directory can never trap the GPU hang watchdog past its timeout.
                let (done_tx, done_rx) = mpsc::channel();
                let failed_clone = Arc::clone(&failed);
                let pending_clone = Arc::clone(&pending);
                match std::thread::Builder::new()
                    .name("replay recovery".into())
                    .spawn(move || {
                        retry_failed_jobs(&failed_clone, Some(&pending_clone), true);
                        let _ = done_tx.send(());
                    }) {
                    Ok(_) => {
                        if done_rx.recv_timeout(left).is_err() {
                            drained = false;
                        }
                    }
                    Err(_) => {
                        retry_failed_jobs(&failed, Some(&pending), true);
                    }
                }
            }
        }
        drained
    }
}

/// Offloads match-end `.slp`/`.slpz` compression and atomic writes onto a single FIFO background
/// thread (preserving filename deduplication ordering), retains transiently failed saves for retry
/// and recovery, and joins cleanly on drop so queued replays are never lost on quit.
#[derive(Default)]
pub struct BackgroundSaver {
    tx: Option<mpsc::Sender<(SaveJob, PendingGuard)>>,
    thread: Option<std::thread::JoinHandle<()>>,
    pending: Arc<(Mutex<usize>, Condvar)>,
    failed: Arc<Mutex<Vec<SaveJob>>>,
}

impl BackgroundSaver {
    /// Weak handle for the GPU hang watchdog to wait for queued replay writes before exiting.
    pub fn waiter(&self) -> ReplayDrain {
        ReplayDrain {
            pending: Arc::downgrade(&self.pending),
            failed: Arc::downgrade(&self.failed),
        }
    }

    /// Queues `recorder`'s completed replay for background compression and atomic write, clearing
    /// `live` only after the pending background count is published so a concurrent GPU hang
    /// watchdog never observes a zero-copy gap between the live mirror and background saver.
    pub fn save_recorder_from_live(
        &mut self,
        recording: Recording,
        recorder: Box<Recorder>,
        live: &LiveSlot,
    ) {
        if recorder.last_frame().is_none() {
            live.clear();
            return;
        }
        self.enqueue(
            SaveJob::Recorder {
                recording,
                recorder,
            },
            Some(live),
        );
    }

    /// Queues an already-captured raw event stream and metadata for background saving.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn save_raw(&mut self, recording: Recording, raw: Vec<u8>, meta: Metadata) {
        if raw.is_empty() {
            return;
        }
        self.enqueue(
            SaveJob::Raw {
                recording,
                raw,
                meta,
            },
            None,
        );
    }

    #[cfg(test)]
    pub(crate) fn enqueue_delay(&mut self, delay: Duration) {
        self.enqueue(SaveJob::Delay(delay), None);
    }

    #[cfg(test)]
    pub(crate) fn pending_count(&self) -> usize {
        *self.pending.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    #[cfg(test)]
    pub(crate) fn failed_count(&self) -> usize {
        self.failed.lock().unwrap_or_else(|p| p.into_inner()).len()
    }

    fn enqueue(&mut self, job: SaveJob, live: Option<&LiveSlot>) {
        // Increment `pending` BEFORE clearing `live` so EmergencySaver always sees at least one
        // live copy or an active pending drain at every instant during handoff.
        let guard = PendingGuard::new(&self.pending);
        if let Some(slot) = live {
            slot.clear();
        }
        if self.tx.is_none() {
            let (tx, rx) = mpsc::channel::<(SaveJob, PendingGuard)>();
            let failed = Arc::clone(&self.failed);
            let pending = Arc::clone(&self.pending);
            match std::thread::Builder::new()
                .name("replay saver".into())
                .spawn(move || {
                    while let Ok((job, _guard)) = rx.recv() {
                        retry_failed_jobs(&failed, Some(&pending), false);
                        if let Some(job) = job.run_with_retries() {
                            push_failed(&failed, job);
                        }
                    }
                    retry_failed_jobs(&failed, Some(&pending), true);
                }) {
                Ok(handle) => {
                    self.tx = Some(tx);
                    self.thread = Some(handle);
                }
                Err(_) => {
                    retry_failed_jobs(&self.failed, Some(&self.pending), false);
                    if let Some(job) = job.run_with_retries() {
                        push_failed(&self.failed, job);
                    }
                    return;
                }
            }
        }
        if let Some(tx) = &self.tx
            && let Err(mpsc::SendError((job, _guard))) = tx.send((job, guard))
        {
            retry_failed_jobs(&self.failed, Some(&self.pending), false);
            if let Some(job) = job.run_with_retries() {
                push_failed(&self.failed, job);
            }
        }
    }

    /// Drains all queued replay saves, retries any retained failed saves (with recovery fallback),
    /// and waits for the background thread to finish.
    pub fn finish(&mut self) {
        // Hold a pending guard across worker shutdown and final recovery so a concurrent
        // `ReplayDrain::wait` never sees `pending == 0 && failed.is_empty()` mid-recovery.
        let _shutdown_guard = PendingGuard::new(&self.pending);
        self.tx = None;
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        retry_failed_jobs(&self.failed, Some(&self.pending), true);
    }
}

impl Drop for BackgroundSaver {
    fn drop(&mut self) {
        self.finish();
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
    /// Copies any newly recorded raw bytes and updates metadata in place from `r`, avoiding
    /// per-sync `Metadata` / character `Vec` allocations.
    pub fn sync(&self, recording: &Recording, r: &Recorder) {
        let Some(last_frame) = r.last_frame() else {
            return;
        };
        let raw = r.raw();
        let mut guard = self.0.lock().unwrap_or_else(|p| p.into_inner());
        match guard.as_mut() {
            Some(live) if live.raw.len() <= raw.len() => {
                live.raw.extend_from_slice(&raw[live.raw.len()..]);
                live.meta.last_frame = last_frame;
                for (p, chars) in live.meta.characters.iter_mut().enumerate() {
                    chars.clear();
                    chars.extend_from_slice(r.characters(p));
                }
                live.meta.unlocks = r.unlocks().copied();
                let note = r.playback_note();
                if live.meta.playback_note != note {
                    live.meta.playback_note = note;
                }
            }
            _ => {
                let mut raw_buf = Vec::with_capacity(r.raw_capacity().max(raw.len()));
                raw_buf.extend_from_slice(raw);
                *guard = Some(LiveReplay {
                    recording: recording.clone(),
                    raw: raw_buf,
                    meta: Metadata::of(r, recording.started),
                });
            }
        }
    }

    /// Mirrors `raw` and `meta` into the slot, appending only new bytes when growing.
    #[cfg_attr(not(test), allow(dead_code))]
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Dropping [`BackgroundSaver`] drains and joins its worker thread so queued `.slp` and
    /// `.slpz` replays are always written atomically in FIFO order (with collision-free names)
    /// before drop returns.
    #[test]
    fn background_saver_joins_on_drop_and_saves_slp_and_slpz() {
        let bench = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../data/bench/fox-fox-fd.slp");
        let slp_bytes = std::fs::read(&bench).expect("bench replay");
        let raw = melee_slippi::replay::raw_events(&slp_bytes)
            .expect("raw events")
            .to_vec();
        let dir =
            std::env::temp_dir().join(format!("melee-hd-bg-saver-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let dir_str = dir.to_string_lossy().into_owned();
        let started = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let local = [2026, 12, 2, 12, 34, 56];
        let rec_slp = Recording {
            dir: PathBuf::from(&dir_str),
            compress: false,
            started,
            local,
        };
        let rec_slpz = Recording {
            dir: PathBuf::from(&dir_str),
            compress: true,
            started,
            local,
        };
        let meta = Metadata {
            start_at: started,
            last_frame: 100,
            characters: [const { Vec::new() }; 4],
            played_on: "melee-hd".into(),
            unlocks: None,
            playback_note: None,
        };
        {
            let mut saver = BackgroundSaver::default();
            saver.save_raw(rec_slp, raw.clone(), meta.clone());
            saver.save_raw(rec_slpz, raw, meta);
            // Drop must join before returning.
        }
        let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
            .expect("replays dir")
            .map(|e| e.unwrap().path())
            .collect();
        files.sort();
        assert_eq!(files.len(), 2, "expected both queued replays: {files:?}");
        assert!(files.iter().any(|p| {
            p.file_name()
                .is_some_and(|n| n == "Game_20261202T123456.slp")
        }));
        assert!(files.iter().any(|p| {
            p.file_name()
                .is_some_and(|n| n == "Game_20261202T123456-1.slpz")
        }));
        let expected = melee_slippi::Replay::parse_playback(&slp_bytes).unwrap();
        for f in &files {
            let parsed = melee_slippi::Replay::parse_playback(&std::fs::read(f).unwrap()).unwrap();
            assert_eq!(parsed.frames, expected.frames, "{}", f.display());
            assert!(parsed.events.is_empty());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Transient write failure retains the `SaveJob` instead of dropping it, and recovers the
    /// replay into the configured directory on shutdown/drain retry once the obstacle clears.
    #[test]
    fn transient_save_failure_retains_job_and_recovers_on_finish() {
        let bench = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../data/bench/fox-fox-fd.slp");
        let slp_bytes = std::fs::read(&bench).expect("bench replay");
        let raw = melee_slippi::replay::raw_events(&slp_bytes)
            .expect("raw events")
            .to_vec();
        let root =
            std::env::temp_dir().join(format!("melee-hd-bg-saver-retry-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let blocker = root.join("blocked-dir");
        // Block directory creation with a regular file so initial retries fail.
        std::fs::write(&blocker, b"not a dir").unwrap();

        let started = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let local = [2026, 12, 2, 12, 34, 56];
        let rec = Recording {
            dir: blocker.clone(),
            compress: false,
            started,
            local,
        };
        let meta = Metadata {
            start_at: started,
            last_frame: 100,
            characters: [const { Vec::new() }; 4],
            played_on: "melee-hd".into(),
            unlocks: None,
            playback_note: None,
        };

        let mut saver = BackgroundSaver::default();
        saver.save_raw(rec, raw, meta);
        // Wait for the initial job + its immediate retries to complete and land in `failed`.
        let deadline = Instant::now() + Duration::from_secs(3);
        while (saver.pending_count() > 0 || saver.failed_count() == 0) && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(saver.failed_count(), 1, "failed job must be retained");

        // Clear the obstacle and finish: the retained job must retry and write the valid replay.
        std::fs::remove_file(&blocker).unwrap();
        saver.finish();
        assert_eq!(saver.failed_count(), 0);
        let saved = blocker.join("Game_20261202T123456.slp");
        assert!(
            saved.is_file(),
            "expected recovered replay at {}",
            saved.display()
        );
        let parsed = melee_slippi::Replay::parse_playback(&std::fs::read(&saved).unwrap()).unwrap();
        assert!(!parsed.frames.is_empty());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn failed_queue_eviction_recovers_oldest_to_temp_dir() {
        let bench = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../data/bench/fox-fox-fd.slp");
        let slp_bytes = std::fs::read(&bench).expect("bench replay");
        let raw = melee_slippi::replay::raw_events(&slp_bytes)
            .expect("raw events")
            .to_vec();
        let root =
            std::env::temp_dir().join(format!("melee-hd-bg-saver-evict-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let blocker = root.join("blocked-dir");
        std::fs::write(&blocker, b"not a dir").unwrap();

        let started = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        // Unique timestamp unlikely to collide with other recovery files.
        let oldest_local = [2099, 1, 2, 3, 4, 5];
        let recovered_path = std::env::temp_dir()
            .join("melee-hd-unsaved-replays")
            .join("Game_20990102T030405.slp");
        let _ = std::fs::remove_file(&recovered_path);

        let failed: Mutex<Vec<SaveJob>> = Mutex::new(Vec::new());
        for i in 0..=MAX_FAILED_JOBS {
            let local = if i == 0 {
                oldest_local
            } else {
                [2099, 1, 2, 3, 5, i as u32]
            };
            let job = SaveJob::Raw {
                recording: Recording {
                    dir: blocker.clone(),
                    compress: false,
                    started,
                    local,
                },
                raw: raw.clone(),
                meta: Metadata {
                    start_at: started,
                    last_frame: 100,
                    characters: [const { Vec::new() }; 4],
                    played_on: "melee-hd".into(),
                    unlocks: None,
                    playback_note: None,
                },
            };
            push_failed(&failed, job);
        }
        assert_eq!(failed.lock().unwrap().len(), MAX_FAILED_JOBS);
        assert!(
            recovered_path.is_file(),
            "evicted oldest failed job must recover to {}",
            recovered_path.display()
        );
        let _ = std::fs::remove_file(&recovered_path);
        let _ = std::fs::remove_dir_all(&root);
    }
}
