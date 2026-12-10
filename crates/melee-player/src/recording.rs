//! The player's matches saved as Slippi replays: melee-sim's recorder (`game::record`) runs
//! in every match of the player's own (not a replay's), and when the match is left its
//! recording goes to the replays folder as `Game_YYYYMMDDTHHMMSS.slp`, named by the local time
//! the match started, as Slippi Dolphin names its replays, or as `.slpz` with Compress replays
//! on (design call 12 of docs/milestone-7.md: off by default, as Slippi's own tools read only
//! `.slp`).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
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

/// Probes that `dir` exists (creating it if needed) and actually accepts new file creation so an
/// existing read-only or ACL-denied directory fails fast before serializing and compressing a
/// replay.
fn probe_dir_writable(dir: &Path) -> Result<(), String> {
    static NEXT_PROBE: AtomicU64 = AtomicU64::new(0);
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let pid = std::process::id();
    loop {
        let seq = NEXT_PROBE.fetch_add(1, Ordering::Relaxed);
        let probe = dir.join(format!(".melee-hd-probe-{pid}-{seq}.tmp"));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe)
        {
            Ok(file) => {
                drop(file);
                let _ = std::fs::remove_file(&probe);
                return Ok(());
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("{}: {e}", dir.display())),
        }
    }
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
    #[cfg(test)]
    pub fn save(&self, r: &Recorder) -> Result<Option<PathBuf>, String> {
        if r.last_frame().is_none() {
            return Ok(None);
        }
        self.save_raw(r.raw(), &Metadata::of(r, self.started))
    }

    /// Writes an already-captured raw event stream and metadata as a `.slp` or `.slpz` file.
    #[cfg(test)]
    pub fn save_raw(&self, raw: &[u8], meta: &Metadata) -> Result<Option<PathBuf>, String> {
        if raw.is_empty() {
            return Ok(None);
        }
        probe_dir_writable(&self.dir)?;
        let (file, ext) = self.encode_raw(raw, meta)?;
        self.write_encoded_in(&self.dir, &file, ext).map(Some)
    }

    fn encode_raw(&self, raw: &[u8], meta: &Metadata) -> Result<(Vec<u8>, &'static str), String> {
        let mut file = melee_slippi::write::try_slp(raw, meta).map_err(|e| e.to_string())?;
        let mut ext = "slp";
        if self.compress {
            match melee_slippi::slpz::compress(&file) {
                Ok(z) => (file, ext) = (z, melee_slippi::slpz::EXTENSION),
                // Never expected of the recorder's own file: kept uncompressed rather than lost.
                Err(e) => eprintln!("the replay is saved uncompressed: {e}"),
            }
        }
        Ok((file, ext))
    }

    fn write_encoded_in(&self, dir: &Path, file: &[u8], ext: &str) -> Result<PathBuf, String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let name = melee_slippi::write::file_name(self.local);
        let stem = name.trim_end_matches(".slp");
        // Two matches started in the same second keep both, compressed or not.
        let taken = |s: &str| {
            ["slp", melee_slippi::slpz::EXTENSION]
                .iter()
                .any(|x| dir.join(format!("{s}.{x}")).exists())
        };
        let mut n = 0usize;
        loop {
            let base = if n == 0 {
                stem.to_owned()
            } else {
                format!("{stem}-{n}")
            };
            n += 1;
            if taken(&base) {
                continue;
            }
            let candidate = dir.join(format!("{base}.{ext}"));
            match melee_slippi::write::write_atomic_new(&candidate, file) {
                Ok(()) => return Ok(candidate),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("{}: {e}", candidate.display())),
            }
        }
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
    /// Already serialized (and compressed when requested) replay bytes cached for retries and
    /// recovery so a failed write never re-serializes or re-compresses.
    Built {
        recording: Recording,
        bytes: Vec<u8>,
        ext: &'static str,
    },
    #[cfg(test)]
    Delay(Duration),
}

/// Maximum failed replay save jobs retained for retry so a permanently unwritable drive cannot
/// accumulate unbounded memory over a long session.
const MAX_FAILED_JOBS: usize = 16;

fn recovery_dir() -> PathBuf {
    std::env::temp_dir().join("melee-hd-unsaved-replays")
}

impl SaveJob {
    /// Drops any 12 MiB `Box<Recorder>` pre-reserve before retaining a failed job so retained
    /// failures hold only the exact recorded bytes.
    fn into_compact(self) -> Self {
        match self {
            SaveJob::Recorder {
                recording,
                recorder,
            } => {
                let raw = recorder.raw().to_vec();
                let meta = Metadata::of(&recorder, recording.started);
                SaveJob::Raw {
                    recording,
                    raw,
                    meta,
                }
            }
            other => other,
        }
    }

    fn try_run(&mut self) -> Result<Option<PathBuf>, String> {
        self.try_run_in(None)
    }

    /// Last-resort fallback into the OS temp folder when the configured replay folder stays
    /// unwritable at shutdown or watchdog exit.
    fn try_run_recovery(&mut self) -> Result<Option<PathBuf>, String> {
        let dir = recovery_dir();
        self.try_run_in(Some(&dir))
    }

    fn try_run_in(&mut self, override_dir: Option<&Path>) -> Result<Option<PathBuf>, String> {
        match self {
            SaveJob::Built {
                recording,
                bytes,
                ext,
            } => {
                let dir = override_dir.unwrap_or(&recording.dir);
                recording.write_encoded_in(dir, bytes, ext).map(Some)
            }
            SaveJob::Recorder {
                recording,
                recorder,
            } => {
                if recorder.last_frame().is_none() {
                    return Ok(None);
                }
                let dir = override_dir.unwrap_or(&recording.dir);
                probe_dir_writable(dir)?;
                let meta = Metadata::of(recorder, recording.started);
                let (bytes, ext) = recording.encode_raw(recorder.raw(), &meta)?;
                let recording = recording.clone();
                *self = SaveJob::Built {
                    recording,
                    bytes,
                    ext,
                };
                self.try_run_in(override_dir)
            }
            SaveJob::Raw {
                recording,
                raw,
                meta,
            } => {
                if raw.is_empty() {
                    return Ok(None);
                }
                let dir = override_dir.unwrap_or(&recording.dir);
                probe_dir_writable(dir)?;
                let (bytes, ext) = recording.encode_raw(raw, meta)?;
                let recording = recording.clone();
                *self = SaveJob::Built {
                    recording,
                    bytes,
                    ext,
                };
                self.try_run_in(override_dir)
            }
            #[cfg(test)]
            SaveJob::Delay(d) => {
                if override_dir.is_none() {
                    std::thread::sleep(*d);
                }
                Ok(None)
            }
        }
    }

    /// Runs the save with short bounded retries on transient I/O errors; returns `Some(self)` if
    /// all immediate attempts failed so the caller can retain it for later retry/recovery.
    fn run_with_retries(mut self) -> Option<Self> {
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

#[derive(Default)]
struct SaverState {
    pending: usize,
    failed: Vec<SaveJob>,
    /// True while a single owner (background worker, `finish()`, or `ReplayDrain::wait` helper)
    /// is actively running final recovery on taken failed jobs.
    recovering: bool,
}

fn recover_evicted(mut job: SaveJob) {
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

fn push_failed(state: &Arc<(Mutex<SaverState>, Condvar)>, job: SaveJob) {
    let job = job.into_compact();
    let evicted = {
        let mut guard = state.0.lock().unwrap_or_else(|p| p.into_inner());
        let evicted = if guard.failed.len() >= MAX_FAILED_JOBS {
            Some(guard.failed.remove(0))
        } else {
            None
        };
        guard.failed.push(job);
        evicted
    };
    if let Some(old) = evicted {
        recover_evicted(old);
    }
}

fn run_recovery_jobs(
    state: &Arc<(Mutex<SaverState>, Condvar)>,
    jobs: Vec<SaveJob>,
    recovery_fallback: bool,
) {
    let mut still_failed = Vec::new();
    for mut job in jobs {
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
                    still_failed.push(job.into_compact());
                }
            }
        }
    }
    let mut evicted = Vec::new();
    if !still_failed.is_empty() {
        let mut guard = state.0.lock().unwrap_or_else(|p| p.into_inner());
        for job in still_failed {
            if guard.failed.len() >= MAX_FAILED_JOBS {
                evicted.push(guard.failed.remove(0));
            }
            guard.failed.push(job);
        }
    }
    for old in evicted {
        recover_evicted(old);
    }
}

fn retry_failed_jobs(state: &Arc<(Mutex<SaverState>, Condvar)>, recovery_fallback: bool) {
    let (jobs, _pending_guard, _claim_guard) = {
        let mut guard = state.0.lock().unwrap_or_else(|p| p.into_inner());
        if guard.recovering || guard.failed.is_empty() {
            return;
        }
        let jobs = std::mem::take(&mut guard.failed);
        if recovery_fallback {
            guard.recovering = true;
            (
                jobs,
                None,
                Some(RecoveryClaim {
                    state: Arc::clone(state),
                    jobs: Vec::new(),
                }),
            )
        } else {
            guard.pending += 1;
            (jobs, Some(PendingGuard(Arc::clone(state))), None)
        }
    };
    run_recovery_jobs(state, jobs, recovery_fallback);
}

struct PendingGuard(Arc<(Mutex<SaverState>, Condvar)>);

impl PendingGuard {
    fn new(state: &Arc<(Mutex<SaverState>, Condvar)>) -> Self {
        let mut guard = state.0.lock().unwrap_or_else(|p| p.into_inner());
        guard.pending += 1;
        Self(Arc::clone(state))
    }
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        let mut guard = self.0.0.lock().unwrap_or_else(|p| p.into_inner());
        guard.pending = guard.pending.saturating_sub(1);
        if guard.pending == 0 && !guard.recovering {
            self.0.1.notify_all();
        }
    }
}

/// Single-owner recovery claim guard: on drop, atomically restores any untaken jobs back into
/// `SaverState::failed`, clears `SaverState::recovering`, and wakes all waiters under the same
/// mutex lock so a failed helper-thread spawn can never create a drop-order race.
struct RecoveryClaim {
    state: Arc<(Mutex<SaverState>, Condvar)>,
    jobs: Vec<SaveJob>,
}

impl RecoveryClaim {
    fn take(&mut self) -> Vec<SaveJob> {
        std::mem::take(&mut self.jobs)
    }
}

impl Drop for RecoveryClaim {
    fn drop(&mut self) {
        let mut guard = self.state.0.lock().unwrap_or_else(|p| p.into_inner());
        if !self.jobs.is_empty() {
            let mut restored = std::mem::take(&mut self.jobs);
            restored.append(&mut guard.failed);
            guard.failed = restored;
        }
        guard.recovering = false;
        self.state.1.notify_all();
    }
}

/// Weak handle that waits for an owner's [`BackgroundSaver`] to finish queued replay writes and
/// retries any retained failed jobs before the GPU hang watchdog terminates the process.
#[derive(Clone)]
pub struct ReplayDrain {
    state: Weak<(Mutex<SaverState>, Condvar)>,
}

impl ReplayDrain {
    /// Whether the owning [`BackgroundSaver`] is still alive.
    pub fn alive(&self) -> bool {
        self.state.strong_count() > 0
    }

    /// Waits up to `timeout` for all queued replay saves and any active final recovery to finish,
    /// then claims and dispatches remaining failed jobs onto a bounded helper thread (never
    /// performing synchronous filesystem I/O on the watchdog thread).
    pub fn wait(&self, timeout: Duration) -> bool {
        let Some(state) = self.state.upgrade() else {
            return true;
        };
        let deadline = Instant::now() + timeout;
        let mut guard = state.0.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            while guard.pending > 0 || guard.recovering {
                let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                    return false;
                };
                let (next, res) = state
                    .1
                    .wait_timeout(guard, left)
                    .unwrap_or_else(|p| p.into_inner());
                guard = next;
                if res.timed_out() && (guard.pending > 0 || guard.recovering) {
                    return false;
                }
            }
            if guard.failed.is_empty() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            // Atomically claim single-owner final recovery BEFORE releasing the lock so neither
            // `BackgroundSaver::finish()` nor another drain can race or return mid-write.
            let jobs = std::mem::take(&mut guard.failed);
            guard.recovering = true;
            drop(guard);
            let mut claim = RecoveryClaim {
                state: Arc::clone(&state),
                jobs,
            };
            let state_clone = Arc::clone(&state);
            match std::thread::Builder::new()
                .name("replay recovery".into())
                .spawn(move || {
                    let jobs = claim.take();
                    run_recovery_jobs(&state_clone, jobs, true);
                }) {
                Ok(_) => {
                    guard = state.0.lock().unwrap_or_else(|p| p.into_inner());
                }
                Err(e) => {
                    // `claim` drops on spawn error, atomically restoring `jobs`, clearing
                    // `recovering`, and notifying waiters under one lock.
                    eprintln!("watchdog replay recovery could not spawn helper thread: {e}");
                    return false;
                }
            }
        }
    }
}

/// Offloads match-end `.slp`/`.slpz` compression and atomic writes onto a single FIFO background
/// thread (preserving filename deduplication ordering), retains transiently failed saves for retry
/// and recovery, and joins cleanly on drop so queued replays are never lost on quit.
#[derive(Default)]
pub struct BackgroundSaver {
    tx: Option<mpsc::Sender<(SaveJob, PendingGuard)>>,
    thread: Option<std::thread::JoinHandle<()>>,
    state: Arc<(Mutex<SaverState>, Condvar)>,
}

impl BackgroundSaver {
    /// Weak handle for the GPU hang watchdog to wait for queued replay writes before exiting.
    pub fn waiter(&self) -> ReplayDrain {
        ReplayDrain {
            state: Arc::downgrade(&self.state),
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
        self.state
            .0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pending
    }

    #[cfg(test)]
    pub(crate) fn failed_count(&self) -> usize {
        self.state
            .0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .failed
            .len()
    }

    fn enqueue(&mut self, job: SaveJob, live: Option<&LiveSlot>) {
        // Increment `pending` BEFORE clearing `live` so EmergencySaver always sees at least one
        // live copy or an active pending drain at every instant during handoff.
        let guard = PendingGuard::new(&self.state);
        if let Some(slot) = live {
            slot.clear();
        }
        if self.tx.is_none() {
            let (tx, rx) = mpsc::channel::<(SaveJob, PendingGuard)>();
            let state = Arc::clone(&self.state);
            match std::thread::Builder::new()
                .name("replay saver".into())
                .spawn(move || {
                    while let Ok((job, _guard)) = rx.recv() {
                        retry_failed_jobs(&state, false);
                        if let Some(job) = job.run_with_retries() {
                            push_failed(&state, job);
                        }
                    }
                    retry_failed_jobs(&state, true);
                }) {
                Ok(handle) => {
                    self.tx = Some(tx);
                    self.thread = Some(handle);
                }
                Err(_) => {
                    retry_failed_jobs(&self.state, false);
                    if let Some(job) = job.run_with_retries() {
                        push_failed(&self.state, job);
                    }
                    return;
                }
            }
        }
        if let Some(tx) = &self.tx
            && let Err(mpsc::SendError((job, _guard))) = tx.send((job, guard))
        {
            retry_failed_jobs(&self.state, false);
            if let Some(job) = job.run_with_retries() {
                push_failed(&self.state, job);
            }
        }
    }

    /// Drains all queued replay saves, runs or joins single-owner final recovery (with temp-dir
    /// fallback), and waits until every in-flight write and any restored failed job has finished
    /// before returning.
    pub fn finish(&mut self) {
        // Hold a pending guard across worker shutdown and final recovery handoff so a concurrent
        // `ReplayDrain::wait` never sees `pending == 0 && !recovering && failed.is_empty()`
        // mid-shutdown.
        let shutdown_guard = PendingGuard::new(&self.state);
        self.tx = None;
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        retry_failed_jobs(&self.state, true);
        drop(shutdown_guard);
        // If a concurrent `ReplayDrain::wait` helper already claimed final recovery before
        // `finish()` ran, wait for it to finish; if its thread spawn failed and restored jobs back
        // into `failed`, pick them up and recover them here before returning.
        loop {
            let mut guard = self.state.0.lock().unwrap_or_else(|p| p.into_inner());
            while guard.pending > 0 || guard.recovering {
                guard = self.state.1.wait(guard).unwrap_or_else(|p| p.into_inner());
            }
            if guard.failed.is_empty() {
                return;
            }
            drop(guard);
            retry_failed_jobs(&self.state, true);
        }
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
    note_key: Option<(Option<(u32, u32)>, bool)>,
}

/// Shared slot holding a session's in-progress [`LiveReplay`], updated incrementally each tick
/// and cleared once the match saves normally.
#[derive(Clone, Default)]
pub struct LiveSlot(Arc<Mutex<Option<LiveReplay>>>);

impl LiveSlot {
    /// Copies any newly recorded raw bytes and updates metadata in place from `r`, avoiding
    /// per-sync `Metadata` / character `Vec` / `playback_note` allocations and matching the
    /// recorder's 4 MiB headroom steps.
    pub fn sync(&self, recording: &Recording, r: &Recorder) {
        let Some(last_frame) = r.last_frame() else {
            return;
        };
        let raw = r.raw();
        let target_cap = r.raw_capacity().max(raw.len());
        let note_key = r.playback_note_key();
        let mut guard = self.0.lock().unwrap_or_else(|p| p.into_inner());
        match guard.as_mut() {
            Some(live) if live.raw.len() <= raw.len() => {
                if live.raw.capacity() < target_cap {
                    live.raw
                        .reserve_exact(target_cap.saturating_sub(live.raw.len()));
                }
                live.raw.extend_from_slice(&raw[live.raw.len()..]);
                live.meta.last_frame = last_frame;
                for (p, chars) in live.meta.characters.iter_mut().enumerate() {
                    chars.clear();
                    chars.extend_from_slice(r.characters(p));
                }
                live.meta.unlocks = r.unlocks().copied();
                if live.note_key != Some(note_key) {
                    live.note_key = Some(note_key);
                    live.meta.playback_note = r.playback_note();
                }
            }
            _ => {
                let mut raw_buf = Vec::with_capacity(target_cap);
                raw_buf.extend_from_slice(raw);
                let mut meta = Metadata::of(r, recording.started);
                for chars in &mut meta.characters {
                    if chars.capacity() < 4 {
                        chars.reserve_exact(4usize.saturating_sub(chars.len()));
                    }
                }
                *guard = Some(LiveReplay {
                    recording: recording.clone(),
                    raw: raw_buf,
                    meta,
                    note_key: Some(note_key),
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
                live.note_key = None;
            }
            _ => {
                *guard = Some(LiveReplay {
                    recording: recording.clone(),
                    raw: raw.to_vec(),
                    meta,
                    note_key: None,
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

impl LiveReplay {
    /// Writes this mirrored live replay snapshot to disk, falling back to [`recovery_dir`] if
    /// the configured replay folder is unwritable so GPU-hang emergency saves never discard data.
    pub(crate) fn save(self) {
        if let Some(note) = &self.meta.playback_note {
            eprintln!("the match's replay {note}");
        }
        let mut job = SaveJob::Raw {
            recording: self.recording,
            raw: self.raw,
            meta: self.meta,
        };
        match job.try_run() {
            Ok(Some(path)) => eprintln!("saved the replay {}", path.display()),
            Ok(None) => {}
            Err(e) => {
                eprintln!("the replay couldn't be saved: {e}");
                match job.try_run_recovery() {
                    Ok(Some(path)) => {
                        eprintln!("saved recovery replay to {}", path.display());
                    }
                    Ok(None) => {}
                    Err(re) => eprintln!("recovery replay save also failed: {re}"),
                }
            }
        }
    }
}

impl ReplaySaver {
    /// Whether the owning session is still alive.
    pub fn alive(&self) -> bool {
        self.0.strong_count() > 0
    }

    /// Takes the mirrored live replay out of its slot (at most once) without performing disk I/O,
    /// so [`crate::present::EmergencySaver::save_all`] can sample live slots before launching
    /// background drain recovery concurrently with live writes and session flushes.
    pub(crate) fn take_live(&self) -> Option<LiveReplay> {
        let slot = self.0.upgrade()?;
        let deadline = Instant::now() + Duration::from_millis(500);
        loop {
            match slot.try_lock() {
                Ok(mut guard) => return guard.take(),
                Err(TryLockError::Poisoned(p)) => return p.into_inner().take(),
                Err(TryLockError::WouldBlock) => {
                    if Instant::now() >= deadline {
                        return None;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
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
            player_names: None,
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
            player_names: None,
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

        let state = Arc::new((Mutex::new(SaverState::default()), Condvar::new()));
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
                    player_names: None,
                    played_on: "melee-hd".into(),
                    unlocks: None,
                    playback_note: None,
                },
            };
            push_failed(&state, job);
        }
        assert_eq!(state.0.lock().unwrap().failed.len(), MAX_FAILED_JOBS);
        assert!(
            recovered_path.is_file(),
            "evicted oldest failed job must recover to {}",
            recovered_path.display()
        );
        let _ = std::fs::remove_file(&recovered_path);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn recovery_claim_drop_restores_jobs_and_finish_recovers_after_release() {
        let bench = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../data/bench/fox-fox-fd.slp");
        let slp_bytes = std::fs::read(&bench).expect("bench replay");
        let raw = melee_slippi::replay::raw_events(&slp_bytes)
            .expect("raw events")
            .to_vec();
        let root =
            std::env::temp_dir().join(format!("melee-hd-bg-saver-claim-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let started = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let local = [2098, 6, 7, 8, 9, 10];
        let job = SaveJob::Raw {
            recording: Recording {
                dir: root.clone(),
                compress: false,
                started,
                local,
            },
            raw,
            meta: Metadata {
                start_at: started,
                last_frame: 100,
                characters: [const { Vec::new() }; 4],
                player_names: None,
                played_on: "melee-hd".into(),
                unlocks: None,
                playback_note: None,
            },
        };

        let mut saver = BackgroundSaver::default();
        // Simulate a concurrent drain that claimed recovery (setting `recovering = true` and
        // taking `jobs`), then failed to spawn its helper thread while `finish()` was waiting.
        let claim = {
            let mut guard = saver.state.0.lock().unwrap();
            guard.recovering = true;
            RecoveryClaim {
                state: Arc::clone(&saver.state),
                jobs: vec![job],
            }
        };
        let dropper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            drop(claim);
        });
        saver.finish();
        dropper.join().unwrap();
        assert_eq!(saver.failed_count(), 0);
        let saved = root.join("Game_20980607T080910.slp");
        assert!(
            saved.is_file(),
            "finish() must recover jobs restored by a dropped RecoveryClaim at {}",
            saved.display()
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
