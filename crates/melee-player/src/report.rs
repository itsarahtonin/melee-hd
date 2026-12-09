//! When Melee stops, and Report a bug (Sarah, 2026-11-14). The simulation stops by name where
//! the original would crash or where melee-hd can't follow (a panic, which the player catches);
//! the settings panel then says so in plain words, with what stopped it and a Report a bug
//! button, which the panel also offers at any time.
//!
//! Report a bug gathers what it takes to see the problem again into one zip in the settings
//! folder, `melee-hd-bug-YYYYMMDDTHHMMSS.zip`, and shows it in the system's file browser:
//! `report.txt` (the build, the system, the last stop and where in the code it happened, what
//! the zip holds), the session recordings (`session_rec`: the session playing or last played,
//! which replays it from power-on with the card it started from, and the two before it), the
//! log, the captures this run took (F12, the flicker scan) and `settings.txt`. Nothing is sent
//! anywhere: the player shares the zip themselves. The home folder's path in the log, the
//! settings and the report reads `~`, so the zip doesn't carry the user's name. A typical zip,
//! without captures, is about 100 KB (three sessions' recordings with their cards, the log and
//! the settings); a capture adds its PNGs, 15 to 55 MB at 5x.

use std::cell::RefCell;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Where the simulation stopped: the panic's message and where in the code it was raised.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stop {
    pub why: String,
    pub at: Option<String>,
}

thread_local! {
    /// The last panic on this thread, as the hook saw it.
    static LAST: RefCell<Option<Stop>> = const { RefCell::new(None) };
    /// A panic stashed while `melee_gpu::lost::quiet()` was set: discarded if the device was
    /// lost, or flushed to [`LAST`] and stderr if `try_or_lost` re-unwinds a genuine panic.
    static QUIET_LAST: RefCell<Option<Stop>> = const { RefCell::new(None) };
}

fn flush_quiet_panic() {
    let stashed = QUIET_LAST
        .try_with(|l| l.borrow_mut().take())
        .ok()
        .flatten();
    if let Some(stop) = stashed {
        match &stop.at {
            Some(at) => eprintln!("thread panicked at {at}:\n{}", stop.why),
            None => eprintln!("thread panicked:\n{}", stop.why),
        }
        let _ = LAST.try_with(|l| *l.borrow_mut() = Some(stop));
    }
}

fn clear_quiet_panic() {
    let _ = QUIET_LAST.try_with(|l| *l.borrow_mut() = None);
}

/// Keeps each panic's message and place for [`take_last`], then reports it as before (the
/// default hook's line goes to the console or the log). wgpu's panic on a lost device, which
/// `melee_gpu::lost::poll` / `Watch::try_or_lost` catches, is stashed quietly and discarded if
/// the device was lost, or flushed before re-unwinding if the panic was unrelated to device loss.
pub fn install_hook() {
    melee_gpu::lost::set_quiet_panic_hooks(flush_quiet_panic, clear_quiet_panic);
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let p = info.payload();
        let why = p
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| p.downcast_ref::<&str>().map(|s| (*s).to_owned()))
            .unwrap_or_else(|| "a panic".into());
        let at = info.location().map(|l| l.to_string());
        if melee_gpu::lost::quiet() {
            let _ = QUIET_LAST.try_with(|l| *l.borrow_mut() = Some(Stop { why, at }));
            return;
        }
        let _ = LAST.try_with(|l| *l.borrow_mut() = Some(Stop { why, at }));
        default(info);
    }));
}

/// The last panic on this thread since the last call, if any.
pub fn take_last() -> Option<Stop> {
    LAST.try_with(|l| l.borrow_mut().take()).ok().flatten()
}

/// What goes into a report besides the files the settings folder keeps.
pub struct Report<'a> {
    /// The last stop this run, if any.
    pub stop: Option<&'a Stop>,
    /// The session's recording, playing or last played; none when it isn't recorded.
    pub session: Option<&'a Path>,
    /// When this run started: the captures taken since are its own.
    pub started: SystemTime,
    /// The local time now, for the zip's name and its files' times.
    pub now: [u32; 6],
}

/// The settings folder's zip of what the player can share to report a bug: where it went and
/// its size.
pub fn gather(r: &Report) -> Result<(PathBuf, u64), String> {
    let folder = crate::settings::folder();
    std::fs::create_dir_all(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    write_unique(r, &folder)
}

/// Atomically commits a finished `.part` zip to a unique `melee-hd-bug-<ts>[-N].zip` path in
/// `folder`, retrying `-1`, `-2`, ... on `AlreadyExists` so concurrent processes never overwrite
/// each other's reports.
fn commit_unique_report(part: &Path, folder: &Path, now: [u32; 6]) -> Result<PathBuf, String> {
    let [y, mo, d, h, mi, s] = now;
    let base = format!("melee-hd-bug-{y:04}{mo:02}{d:02}T{h:02}{mi:02}{s:02}");
    for n in 0u32.. {
        let name = if n == 0 {
            format!("{base}.zip")
        } else {
            format!("{base}-{n}.zip")
        };
        let candidate = folder.join(name);
        match std::fs::hard_link(part, &candidate) {
            Ok(()) => {
                let _ = std::fs::remove_file(part);
                return Ok(candidate);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) if is_hard_link_unsupported(&e) => {
                // On filesystems without hard links (e.g. FAT/exFAT), use an atomic no-clobber
                // rename so concurrent reports can neither overwrite each other nor expose a
                // 0-byte placeholder, retrying transient Windows sharing/antivirus locks.
                match rename_no_clobber_with_retry(part, &candidate) {
                    Ok(()) => return Ok(candidate),
                    Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(err) => return Err(format!("{}: {err}", candidate.display())),
                }
            }
            Err(e) => return Err(format!("{}: {e}", candidate.display())),
        }
    }
    Err(format!("{}: exhausted report names", folder.display()))
}

fn is_hard_link_unsupported(e: &std::io::Error) -> bool {
    if matches!(
        e.kind(),
        std::io::ErrorKind::Unsupported
            | std::io::ErrorKind::PermissionDenied
            | std::io::ErrorKind::CrossesDevices
    ) {
        return true;
    }
    #[cfg(unix)]
    if matches!(
        e.raw_os_error(),
        Some(libc::EPERM | libc::EOPNOTSUPP | libc::ENOSYS | libc::EXDEV)
    ) || e.raw_os_error() == Some(libc::ENOTSUP)
    {
        return true;
    }
    #[cfg(windows)]
    if matches!(e.raw_os_error(), Some(1 | 50)) {
        return true;
    }
    false
}

/// Renames `from` to `to` without replacing an existing `to` (returning `AlreadyExists` if `to`
/// already exists), retrying transient Windows sharing/lock/AV errors (`PermissionDenied`,
/// `ERROR_SHARING_VIOLATION` 32, `ERROR_LOCK_VIOLATION` 33).
fn rename_no_clobber_with_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut last_err = None;
    for attempt in 0..4 {
        match rename_no_clobber_once(from, to) {
            Ok(()) => return Ok(()),
            Err(err) if is_transient_win_rename_error(&err) && attempt < 3 => {
                last_err = Some(err);
                std::thread::sleep(std::time::Duration::from_millis(20 << attempt));
            }
            Err(err) => return Err(err),
        }
    }
    Err(last_err.expect("retry loop recorded error"))
}

fn is_transient_win_rename_error(e: &std::io::Error) -> bool {
    #[cfg(windows)]
    {
        e.kind() == std::io::ErrorKind::PermissionDenied
            || matches!(e.raw_os_error(), Some(32 | 33))
    }
    #[cfg(not(windows))]
    {
        let _ = e;
        false
    }
}

fn rename_no_clobber_once(from: &Path, to: &Path) -> std::io::Result<()> {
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
        let err = std::io::Error::last_os_error();
        if matches!(err.raw_os_error(), Some(80 | 183)) {
            return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, err));
        }
        Err(err)
    }
    #[cfg(target_os = "linux")]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        const RENAME_NOREPLACE: libc::c_uint = 1;
        let from_c = CString::new(from.as_os_str().as_bytes()).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL byte in path")
        })?;
        let to_c = CString::new(to.as_os_str().as_bytes()).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL byte in path")
        })?;
        // SAFETY: Valid NUL-terminated C strings passed to `renameat2` with `RENAME_NOREPLACE`.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                libc::AT_FDCWD,
                from_c.as_ptr(),
                libc::AT_FDCWD,
                to_c.as_ptr(),
                RENAME_NOREPLACE,
            )
        };
        if rc == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if !matches!(err.raw_os_error(), Some(libc::ENOSYS | libc::EINVAL)) {
            return Err(err);
        }
    }
    #[cfg(target_os = "macos")]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        const RENAME_EXCL: libc::c_uint = 0x0000_0004;
        unsafe extern "C" {
            fn renamex_np(
                from: *const libc::c_char,
                to: *const libc::c_char,
                flags: libc::c_uint,
            ) -> libc::c_int;
        }
        let from_c = CString::new(from.as_os_str().as_bytes()).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL byte in path")
        })?;
        let to_c = CString::new(to.as_os_str().as_bytes()).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL byte in path")
        })?;
        // SAFETY: Valid NUL-terminated C strings passed to `renamex_np` with `RENAME_EXCL`
        // (atomic no-clobber rename on macOS 10.12+).
        let rc = unsafe { renamex_np(from_c.as_ptr(), to_c.as_ptr(), RENAME_EXCL) };
        if rc == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if !matches!(
            err.raw_os_error(),
            Some(libc::ENOSYS | libc::ENOTSUP | libc::EINVAL)
        ) {
            return Err(err);
        }
    }
    #[cfg(not(windows))]
    {
        // Best-effort fallback only when neither `hard_link` nor the kernel's atomic no-clobber
        // rename (`renameat2` / `renamex_np`) is supported by the filesystem.
        if to.exists() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "destination already exists",
            ));
        }
        std::fs::rename(from, to)
    }
}

/// Whether `path` is a real directory and NOT a symlink or Windows reparse point/junction.
fn is_safe_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| !is_link(&m) && m.is_dir())
}

/// Per-file and total archive caps so bug report bundling cannot exhaust memory or overflow ZIP32
/// 32-bit sizes/offsets or 16-bit entry counts.
const MAX_FILE_BYTES: u64 = 64 << 20;
const MAX_TOTAL_BYTES: u64 = 128 << 20;
const MAX_ENTRIES: usize = 1024;

/// Opens `path` without following symlinks/reparse points and reads up to `max_bytes`, refusing
/// non-regular files, links, and oversized files before allocating.
fn read_regular_capped(path: &Path, max_bytes: u64) -> Result<Vec<u8>, String> {
    let sm = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if is_link(&sm) || !sm.is_file() {
        return Err("symlink or non-regular file".to_owned());
    }
    if sm.len() > max_bytes {
        return Err(format!("exceeds {} MiB limit", max_bytes >> 20));
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let f = opts.open(path).map_err(|e| e.to_string())?;
    let meta = f.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("not a regular file".to_owned());
    }
    if meta.len() > max_bytes {
        return Err(format!("exceeds {} MiB limit", max_bytes >> 20));
    }
    use std::io::Read as _;
    let mut out = Vec::with_capacity(meta.len().min(max_bytes) as usize);
    f.take(max_bytes + 1)
        .read_to_end(&mut out)
        .map_err(|e| e.to_string())?;
    if out.len() as u64 > max_bytes {
        return Err(format!("exceeds {} MiB limit", max_bytes >> 20));
    }
    Ok(out)
}

/// Candidate `melee-hd*.log` files in `logs/` (newest first) followed by legacy `melee-hd.log`,
/// excluding `exclude` (such as this run's already-tried active log path).
fn fallback_logs(folder: &Path, exclude: Option<&Path>) -> Vec<PathBuf> {
    let logs_dir = folder.join("logs");
    let mut found: Vec<(SystemTime, PathBuf)> = if is_safe_dir(&logs_dir) {
        std::fs::read_dir(&logs_dir)
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "logs dir is not a real directory",
        ))
    }
    .map(|rd| {
        rd.flatten()
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                let stem = &crate::ext::brand().log_stem;
                if !name.starts_with(stem.as_str()) || !name.ends_with(".log") {
                    return None;
                }
                let path = e.path();
                if exclude.is_some_and(|ex| ex == path) {
                    return None;
                }
                let sm = std::fs::symlink_metadata(&path).ok()?;
                if is_link(&sm) || !sm.is_file() {
                    return None;
                }
                let mtime = sm.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                Some((mtime, path))
            })
            .collect()
    })
    .unwrap_or_default();
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    let mut out: Vec<PathBuf> = found.into_iter().map(|(_, p)| p).collect();
    let legacy = folder.join(format!("{}.log", crate::ext::brand().log_stem));
    if exclude.is_none_or(|ex| ex != legacy)
        && std::fs::symlink_metadata(&legacy).is_ok_and(|sm| !is_link(&sm) && sm.is_file())
    {
        out.push(legacy);
    }
    out
}

/// Streams a bug report into a unique `.part` file in `folder` and commits it without
/// overwriting existing reports (`commit_unique_report`).
fn write_unique(r: &Report, folder: &Path) -> Result<(PathBuf, u64), String> {
    let [y, mo, d, h, mi, s] = r.now;
    let pid = std::process::id();
    let (part, file) = {
        let mut seq = 0u32;
        loop {
            let cand = folder.join(format!(
                "melee-hd-bug-{y:04}{mo:02}{d:02}T{h:02}{mi:02}{s:02}.{pid}.{seq}.part"
            ));
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&cand)
            {
                Ok(f) => break (cand, f),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    seq = seq.wrapping_add(1)
                }
                Err(e) => return Err(format!("{}: {e}", cand.display())),
            }
        }
    };
    let mut guard = PartGuard {
        path: part,
        active: true,
    };
    let total = write_zip_into(r, folder, &guard.path, file)?;
    let committed = commit_unique_report(&guard.path, folder, r.now)?;
    guard.active = false;
    Ok((committed, total))
}

struct PartGuard {
    path: PathBuf,
    active: bool,
}

impl Drop for PartGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Writes the report to `path`, from the settings folder `folder`, streaming directly into a
/// sibling temporary file so the full archive is never held in memory.
#[cfg(test)]
fn write(r: &Report, folder: &Path, path: &Path) -> Result<u64, String> {
    let part = path.with_extension(format!("zip.{}.part", std::process::id()));
    let file = std::fs::File::create(&part).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut guard = PartGuard {
        path: part,
        active: true,
    };
    let total = write_zip_into(r, folder, path, file)?;
    std::fs::rename(&guard.path, path).map_err(|e| format!("{}: {e}", path.display()))?;
    guard.active = false;
    Ok(total)
}

fn write_zip_into(
    r: &Report,
    folder: &Path,
    path: &Path,
    file: std::fs::File,
) -> Result<u64, String> {
    let mut zip = Zip::new(r.now, std::io::BufWriter::new(file));
    let mut notes = Vec::new();
    let mut skipped = Vec::new();
    let mut skipped_overflow: usize = 0;
    const MAX_SKIPPED_NAMES: usize = 32;
    let push_skipped = |skipped: &mut Vec<String>, skipped_overflow: &mut usize, msg: String| {
        if skipped.len() < MAX_SKIPPED_NAMES {
            skipped.push(msg);
        } else {
            *skipped_overflow += 1;
        }
    };
    let at_entry_cap = |zip: &Zip<std::io::BufWriter<std::fs::File>>| {
        zip.entries as usize >= MAX_ENTRIES.saturating_sub(1) || zip.written >= MAX_TOTAL_BYTES
    };
    let add_capped = |zip: &mut Zip<std::io::BufWriter<std::fs::File>>,
                      skipped: &mut Vec<String>,
                      skipped_overflow: &mut usize,
                      entry_name: &str,
                      data: &[u8]| {
        if zip.entries as usize >= MAX_ENTRIES.saturating_sub(1)
            || zip.written.saturating_add(data.len() as u64) > MAX_TOTAL_BYTES
        {
            push_skipped(
                skipped,
                skipped_overflow,
                format!("{entry_name} (archive limit)"),
            );
            return Ok(());
        }
        zip.add(entry_name, data)
    };

    // The sessions: the one named, and the newest others (skipping symlinks/reparse points).
    let sessions = sessions(&crate::session_rec::dir(), r.session);
    for p in &sessions {
        for f in [p.clone(), p.with_extension("card")] {
            if !f.exists() {
                continue;
            }
            if at_entry_cap(&zip) {
                skipped_overflow += 1;
                continue;
            }
            let entry_name = format!("sessions/{}", file_name(&f));
            match read_regular_capped(&f, MAX_FILE_BYTES) {
                Ok(bytes) => {
                    add_capped(
                        &mut zip,
                        &mut skipped,
                        &mut skipped_overflow,
                        &entry_name,
                        &bytes,
                    )
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                }
                Err(why) => push_skipped(
                    &mut skipped,
                    &mut skipped_overflow,
                    format!("{entry_name} ({why})"),
                ),
            }
        }
    }
    match r.session {
        Some(p) => notes.push(format!(
            "session: {} (the session playing, or last played, with the card it started from)",
            file_name(p)
        )),
        None => notes.push(
            "session: none playing is recorded (Record sessions is off, or Melee stopped as it powered on): the newest recordings are here"
                .to_owned(),
        ),
    }
    let others: Vec<String> = sessions
        .iter()
        .filter(|p| Some(p.as_path()) != r.session)
        .map(|p| file_name(p))
        .collect();
    if !others.is_empty() {
        notes.push(format!("earlier sessions: {}", others.join(", ")));
    }
    // The log: this run's active log when there's no console, else an earlier run's (in `logs`,
    // or before 2026-11-14 in the settings folder itself). Fall back to an earlier log if the
    // active log path cannot be read, and label it accurately.
    enum LogChoice {
        ThisRun(Vec<u8>),
        EarlierConsole(Vec<u8>),
        EarlierFallback(Vec<u8>, String),
        Skipped(String),
        None,
    }
    let read_fallback = |exclude: Option<&Path>| -> Option<Result<Vec<u8>, String>> {
        let mut first_err = None;
        for cand in fallback_logs(folder, exclude) {
            match read_regular_capped(&cand, MAX_FILE_BYTES) {
                Ok(bytes) => return Some(Ok(bytes)),
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        first_err.map(Err)
    };
    let active_log = crate::console::log_path();
    let chosen_log = match active_log {
        Some(active_path) => match read_regular_capped(active_path, MAX_FILE_BYTES) {
            Ok(bytes) => LogChoice::ThisRun(bytes),
            Err(active_err) => match read_fallback(Some(active_path)) {
                Some(Ok(bytes)) => LogChoice::EarlierFallback(bytes, active_err),
                _ => LogChoice::Skipped(active_err),
            },
        },
        None => match read_fallback(None) {
            Some(Ok(bytes)) => LogChoice::EarlierConsole(bytes),
            Some(Err(err)) => LogChoice::Skipped(err),
            None => LogChoice::None,
        },
    };
    match chosen_log {
        LogChoice::ThisRun(bytes) => {
            let redacted = redact(&String::from_utf8_lossy(&bytes));
            add_capped(
                &mut zip,
                &mut skipped,
                &mut skipped_overflow,
                "melee-hd.log",
                redacted.as_bytes(),
            )
            .map_err(|e| format!("{}: {e}", path.display()))?;
            notes.push("log: melee-hd.log, this run's".to_owned());
        }
        LogChoice::EarlierConsole(bytes) => {
            let redacted = redact(&String::from_utf8_lossy(&bytes));
            add_capped(
                &mut zip,
                &mut skipped,
                &mut skipped_overflow,
                "melee-hd.log",
                redacted.as_bytes(),
            )
            .map_err(|e| format!("{}: {e}", path.display()))?;
            notes.push(
                "log: melee-hd.log, from an earlier run (this run printed to a console)".to_owned(),
            );
        }
        LogChoice::EarlierFallback(bytes, active_err) => {
            let redacted = redact(&String::from_utf8_lossy(&bytes));
            add_capped(
                &mut zip,
                &mut skipped,
                &mut skipped_overflow,
                "melee-hd.log",
                redacted.as_bytes(),
            )
            .map_err(|e| format!("{}: {e}", path.display()))?;
            notes.push(format!(
                "log: melee-hd.log, from an earlier run (this run's log was unreadable: {active_err})"
            ));
        }
        LogChoice::Skipped(why) => {
            push_skipped(
                &mut skipped,
                &mut skipped_overflow,
                format!("melee-hd.log ({why})"),
            );
            notes.push(format!("log: skipped ({why})"));
        }
        LogChoice::None => notes.push("log: none (this run printed to a console)".to_owned()),
    }
    let settings_path = folder.join(crate::front::FILE);
    if settings_path.exists() {
        if at_entry_cap(&zip) {
            skipped_overflow += 1;
        } else {
            match read_regular_capped(&settings_path, MAX_FILE_BYTES) {
                Ok(bytes) => {
                    let redacted = redact(&String::from_utf8_lossy(&bytes));
                    add_capped(
                        &mut zip,
                        &mut skipped,
                        &mut skipped_overflow,
                        crate::front::FILE,
                        redacted.as_bytes(),
                    )
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                }
                Err(why) => push_skipped(
                    &mut skipped,
                    &mut skipped_overflow,
                    format!("{} ({why})", crate::front::FILE),
                ),
            }
        }
    }
    // The captures this run took: stop walking and reading once the archive's entry or byte cap
    // (leaving one slot for `report.txt`) is reached, while keeping a generous traversal budget so
    // unreadable/oversized files do not starve later valid files out of unused slots.
    let captures = captures(&crate::capture::base(), r.started);
    let mut captures_truncated = false;
    for dir in &captures {
        let remaining_slots = MAX_ENTRIES
            .saturating_sub(1)
            .saturating_sub(zip.entries as usize);
        if remaining_slots == 0 || zip.written >= MAX_TOTAL_BYTES {
            captures_truncated = true;
            break;
        }
        let top = file_name(dir);
        let (files, truncated) = files_under_capped(dir, remaining_slots.saturating_mul(4));
        captures_truncated |= truncated;
        for (rel, f) in files {
            if at_entry_cap(&zip) {
                captures_truncated = true;
                break;
            }
            let entry_name = format!("captures/{top}/{rel}");
            let remaining_bytes = MAX_TOTAL_BYTES.saturating_sub(zip.written);
            match read_regular_capped(&f, MAX_FILE_BYTES.min(remaining_bytes)) {
                Ok(bytes) => {
                    add_capped(
                        &mut zip,
                        &mut skipped,
                        &mut skipped_overflow,
                        &entry_name,
                        &bytes,
                    )
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                }
                Err(why) => push_skipped(
                    &mut skipped,
                    &mut skipped_overflow,
                    format!("{entry_name} ({why})"),
                ),
            }
        }
    }
    notes.push(match captures.len() {
        0 => "captures: none this run (F12 takes one)".to_owned(),
        _ => format!(
            "captures: {}",
            captures
                .iter()
                .map(|d| file_name(d))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    });
    if skipped_overflow > 0 {
        skipped.push(format!("{skipped_overflow} more files (archive limit)"));
    }
    if captures_truncated {
        skipped.push("more capture files (archive limit)".to_owned());
    }
    if !skipped.is_empty() {
        notes.push(format!("skipped: {}", skipped.join(", ")));
    }
    zip.add("report.txt", redact(&summary(r, &notes)).as_bytes())
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let (mut writer, total) = zip
        .finish()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    writer
        .flush()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    drop(writer);
    Ok(total)
}

/// `report.txt`: the build, the system, the stop, what the zip holds and how to play the
/// session again.
fn summary(r: &Report, notes: &[String]) -> String {
    let [y, mo, d, h, mi, _] = r.now;
    let mut t = format!(
        "melee-hd bug report\n\nbuild: {} (version {})\nmade: {y:04}-{mo:02}-{d:02} {h:02}:{mi:02}, local time\nsystem: {} {}\n\n",
        crate::channel::stamp(),
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
    );
    match r.stop {
        Some(s) => {
            t += &format!("Melee stopped: {}\n", s.why);
            if let Some(at) = &s.at {
                t += &format!("at {at}\n");
            }
        }
        None => t += "Melee didn't stop this run: the report was made from the settings panel.\n",
    }
    t += "\n";
    for n in notes {
        t += n;
        t += "\n";
    }
    if let Some(p) = r.session {
        let name = file_name(p);
        let card = file_name(&p.with_extension("card"));
        t += &format!(
            "\nThe session plays again from power-on in melee-hd (melee-hd --inputs {name}, with {card} beside it) and in ssbm-rs (ssbm-run-rf --inputs {name} --card {card}).\n"
        );
    }
    t
}

/// Sort key for `Session_YYYYMMDDTHHMMSS[-N].inputs` so collision suffixes (`-1`, `-2`, ...)
/// order AFTER their base timestamp instead of before (since `'-'` < `'.'` in ASCII).
fn session_sort_key(path: &Path) -> (String, u32) {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    if let Some((base, suffix)) = stem.rsplit_once('-')
        && let Ok(n) = suffix.parse::<u32>()
    {
        return (base.to_owned(), n);
    }
    (stem.to_owned(), 0)
}

/// The sessions to send: `current` and the newest two others in `dir`, oldest first (without
/// one, the newest three).
fn sessions(dir: &Path, current: Option<&Path>) -> Vec<PathBuf> {
    if !is_safe_dir(dir) {
        return current
            .filter(|p| std::fs::symlink_metadata(p).is_ok_and(|m| !is_link(&m) && m.is_file()))
            .map(Path::to_path_buf)
            .into_iter()
            .collect();
    }
    let mut all: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|r| {
            r.flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "inputs"))
                .filter(|p| std::fs::symlink_metadata(p).is_ok_and(|m| !is_link(&m) && m.is_file()))
                .filter(|p| Some(p.as_path()) != current)
                .collect()
        })
        .unwrap_or_default();
    // Named by their start's local time (plus optional `-N` collision suffix).
    all.sort_by_key(|p| session_sort_key(p));
    let others = if current.is_some() { 2 } else { 3 };
    let mut keep: Vec<PathBuf> = all.split_off(all.len().saturating_sub(others));
    keep.extend(
        current
            .filter(|p| std::fs::symlink_metadata(p).is_ok_and(|m| !is_link(&m) && m.is_file()))
            .map(Path::to_path_buf),
    );
    keep
}

/// Whether `meta` is a symlink (or Windows reparse point such as a directory junction), skipped so
/// bug reports never follow links outside the capture folder.
fn is_link(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

/// The capture folders in `base` made since `since`, at most the newest three.
fn captures(base: &Path, since: SystemTime) -> Vec<PathBuf> {
    if !is_safe_dir(base) {
        return Vec::new();
    }
    let mut found: Vec<(SystemTime, PathBuf)> = std::fs::read_dir(base)
        .map(|r| {
            r.flatten()
                .filter_map(|e| {
                    let path = e.path();
                    let meta = std::fs::symlink_metadata(&path).ok()?;
                    if is_link(&meta) || !meta.is_dir() {
                        return None;
                    }
                    let t = meta.modified().ok()?;
                    (t >= since).then_some((t, path))
                })
                .collect()
        })
        .unwrap_or_default();
    found.sort();
    found
        .into_iter()
        .rev()
        .take(3)
        .rev()
        .map(|(_, p)| p)
        .collect()
}

/// Up to `limit` regular files under `dir`, with paths from `dir` (`/`-separated), skipping links.
/// Also bounds total directory entries visited (wide directories or trees of empty subdirectories)
/// so adversarial or huge capture trees cannot stall report generation.
/// Returns `(files, truncated)` where `truncated` is true if more entries exist past the budget.
fn files_under_capped(dir: &Path, limit: usize) -> (Vec<(String, PathBuf)>, bool) {
    let visit_budget = limit.saturating_mul(8).max(64);
    let mut visited = 0usize;
    let mut out = Vec::new();
    let mut todo = vec![(String::new(), dir.to_path_buf())];
    while let Some((rel, d)) = todo.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        let mut batch = Vec::new();
        let mut hit_budget = false;
        for entry in entries.flatten() {
            visited += 1;
            if visited > visit_budget {
                hit_budget = true;
                break;
            }
            batch.push(entry.path());
        }
        batch.sort();
        for p in batch {
            let Ok(meta) = std::fs::symlink_metadata(&p) else {
                continue;
            };
            if is_link(&meta) {
                continue;
            }
            let name = format!("{rel}{}", file_name(&p));
            if meta.is_dir() {
                todo.push((format!("{name}/"), p));
            } else if meta.is_file() {
                if out.len() >= limit {
                    return (out, true);
                }
                out.push((name, p));
            }
        }
        if hit_budget {
            return (out, true);
        }
    }
    (out, false)
}

fn file_name(p: &Path) -> String {
    p.file_name().map_or_else(
        || p.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// `text` with the home folder's path written `~`, as written with either slash.
fn redact(text: &str) -> String {
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_default();
    redact_home(text, &home)
}

fn redact_home(text: &str, home: &str) -> String {
    redact_home_os(text, home, cfg!(windows))
}

fn path_char_eq(a: char, b: char, case_insensitive: bool) -> bool {
    let slash = |c| c == '/' || c == '\\';
    if slash(a) && slash(b) {
        return true;
    }
    if !case_insensitive {
        return a == b;
    }
    if a.is_ascii() && b.is_ascii() {
        a.eq_ignore_ascii_case(&b)
    } else {
        a.to_lowercase().eq(b.to_lowercase())
    }
}

fn redact_home_os(text: &str, home: &str, case_insensitive: bool) -> String {
    let home = home.trim_end_matches(['/', '\\']);
    if home.len() < 3 {
        return text.to_owned();
    }
    let is_slash = |c: char| c == '/' || c == '\\';
    let mut pat: Vec<char> = Vec::with_capacity(home.len());
    for ch in home.chars() {
        if is_slash(ch) && pat.last().is_some_and(|&c| is_slash(c)) {
            continue;
        }
        pat.push(ch);
    }
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        let mut iter = text[i..].char_indices().peekable();
        let mut matched = true;
        let mut end_rel = 0;
        for &p in &pat {
            if is_slash(p) {
                let mut saw_slash = false;
                while let Some(&(off, ch)) = iter.peek() {
                    if is_slash(ch) {
                        saw_slash = true;
                        end_rel = off + ch.len_utf8();
                        iter.next();
                    } else {
                        break;
                    }
                }
                if !saw_slash {
                    matched = false;
                    break;
                }
            } else {
                match iter.next() {
                    Some((off, ch)) if path_char_eq(ch, p, case_insensitive) => {
                        end_rel = off + ch.len_utf8();
                    }
                    _ => {
                        matched = false;
                        break;
                    }
                }
            }
        }
        if matched {
            out.push('~');
            i += end_rel;
        } else if let Some(ch) = text[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// Shows `path` in the system's file browser, selected where it can be.
pub fn reveal(path: &Path) {
    let r = if cfg!(windows) {
        let mut c = std::process::Command::new("explorer");
        #[cfg(windows)]
        std::os::windows::process::CommandExt::raw_arg(
            &mut c,
            format!("/select,\"{}\"", path.display()),
        );
        c.spawn()
    } else if cfg!(target_os = "macos") {
        std::process::Command::new("open")
            .arg("-R")
            .arg(path)
            .spawn()
    } else {
        let mut c = std::process::Command::new("xdg-open");
        melee_gpu::needs::clean_child_env(&mut c);
        c.arg(path.parent().unwrap_or(Path::new("."))).spawn()
    };
    match r {
        // Waited for, so it doesn't linger as a zombie until the player quits (xdg-open
        // returns once the file browser has the folder).
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(e) => eprintln!("couldn't show {}: {e}", path.display()),
    }
}

/// A size as the panel says it: `84 KB`, `1.2 MB`.
pub fn size_text(bytes: u64) -> String {
    match bytes {
        b if b < 1_000_000 => format!("{} KB", b.div_ceil(1000)),
        b => format!("{:.1} MB", b as f64 / 1e6),
    }
}

/// A streaming zip archive writer: each file deflated (stored when that saves nothing, as an
/// image's PNG), names in UTF-8, with checked ZIP32 bounds.
struct Zip<W: std::io::Write> {
    out: W,
    written: u64,
    central: Vec<u8>,
    entries: u16,
    /// The files' time and date, as MS-DOS keeps them.
    time: u16,
    date: u16,
}

impl<W: std::io::Write> Zip<W> {
    fn new(now: [u32; 6], out: W) -> Zip<W> {
        let [y, mo, d, h, mi, s] = now;
        Zip {
            out,
            written: 0,
            central: Vec::new(),
            entries: 0,
            time: ((h << 11) | (mi << 5) | (s / 2)) as u16,
            date: ((y.saturating_sub(1980) << 9) | (mo << 5) | d) as u16,
        }
    }

    fn write_out(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.out.write_all(bytes)?;
        self.written = self
            .written
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| std::io::Error::other("zip size overflow"))?;
        Ok(())
    }

    fn add(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        if self.entries == u16::MAX {
            return Err(std::io::Error::other("zip entry count overflow"));
        }
        let name_len = u16::try_from(name.len())
            .map_err(|_| std::io::Error::other("zip entry name too long"))?;
        let raw_len = u32::try_from(data.len())
            .map_err(|_| std::io::Error::other("zip entry exceeds 4 GiB"))?;
        let crc = crc32fast::hash(data);
        let precompressed = data.starts_with(b"\x89PNG\r\n\x1a\n")
            || data.starts_with(b"\xff\xd8\xff")
            || data.starts_with(b"PK\x03\x04")
            || data.starts_with(b"\x1f\x8b")
            || data.starts_with(b"\x28\xb5\x2f\xfd")
            || name
                .rsplit_once('.')
                .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("slpz"));
        let deflated = if precompressed {
            None
        } else {
            let mut e =
                flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
            e.write_all(data).and_then(|()| e.finish()).ok()
        };
        let (method, body) = match &deflated {
            Some(d) if d.len() < data.len() => (8u16, d.as_slice()),
            _ => (0, data),
        };
        let body_len = u32::try_from(body.len())
            .map_err(|_| std::io::Error::other("zip packed entry exceeds 4 GiB"))?;
        let offset = u32::try_from(self.written)
            .map_err(|_| std::io::Error::other("zip archive offset exceeds 4 GiB"))?;
        let (time, date) = (self.time, self.date);
        let mut header = Vec::with_capacity(30 + name.len());
        let fields = |v: &mut Vec<u8>| {
            v.extend_from_slice(&20u16.to_le_bytes()); // version needed: 2.0
            v.extend_from_slice(&0x0800u16.to_le_bytes()); // the name is UTF-8
            v.extend_from_slice(&method.to_le_bytes());
            v.extend_from_slice(&time.to_le_bytes());
            v.extend_from_slice(&date.to_le_bytes());
            v.extend_from_slice(&crc.to_le_bytes());
            v.extend_from_slice(&body_len.to_le_bytes());
            v.extend_from_slice(&raw_len.to_le_bytes());
            v.extend_from_slice(&name_len.to_le_bytes());
            v.extend_from_slice(&0u16.to_le_bytes()); // extra field
        };
        header.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        fields(&mut header);
        header.extend_from_slice(name.as_bytes());
        self.write_out(&header)?;
        self.write_out(body)?;
        self.central
            .extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        self.central.extend_from_slice(&20u16.to_le_bytes()); // made by: 2.0
        fields(&mut self.central);
        // Comment length, disk, internal and external attributes, the local header's offset.
        self.central.extend_from_slice(&[0; 10]);
        self.central.extend_from_slice(&offset.to_le_bytes());
        self.central.extend_from_slice(name.as_bytes());
        self.entries += 1;
        Ok(())
    }

    fn finish(mut self) -> std::io::Result<(W, u64)> {
        let at = u32::try_from(self.written)
            .map_err(|_| std::io::Error::other("zip central directory offset exceeds 4 GiB"))?;
        let len = u32::try_from(self.central.len())
            .map_err(|_| std::io::Error::other("zip central directory size exceeds 4 GiB"))?;
        let central = std::mem::take(&mut self.central);
        self.write_out(&central)?;
        let mut eocd = Vec::with_capacity(22);
        eocd.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        eocd.extend_from_slice(&[0; 4]); // this disk, the directory's disk
        eocd.extend_from_slice(&self.entries.to_le_bytes());
        eocd.extend_from_slice(&self.entries.to_le_bytes());
        eocd.extend_from_slice(&len.to_le_bytes());
        eocd.extend_from_slice(&at.to_le_bytes());
        eocd.extend_from_slice(&0u16.to_le_bytes()); // comment
        self.write_out(&eocd)?;
        Ok((self.out, self.written))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read as _;

    fn u16_at(b: &[u8], at: usize) -> u16 {
        u16::from_le_bytes([b[at], b[at + 1]])
    }

    fn u32_at(b: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
    }

    /// The files a zip holds, read back through its central directory as an unzipper reads
    /// them, each checked against its CRC.
    fn unzip(zip: &[u8]) -> Vec<(String, Vec<u8>)> {
        let end = zip.len() - 22;
        assert_eq!(u32_at(zip, end), 0x0605_4b50, "the end record");
        let entries = u16_at(zip, end + 10);
        let mut at = u32_at(zip, end + 16) as usize;
        let mut files = Vec::new();
        for _ in 0..entries {
            assert_eq!(u32_at(zip, at), 0x0201_4b50, "a directory entry");
            let method = u16_at(zip, at + 10);
            let crc = u32_at(zip, at + 16);
            let packed = u32_at(zip, at + 20) as usize;
            let size = u32_at(zip, at + 24) as usize;
            let name_len = u16_at(zip, at + 28) as usize;
            let local = u32_at(zip, at + 42) as usize;
            let name = String::from_utf8(zip[at + 46..at + 46 + name_len].to_vec()).unwrap();
            assert_eq!(u32_at(zip, local), 0x0403_4b50, "{name}'s header");
            assert_eq!(u16_at(zip, local + 26) as usize, name_len);
            let body = &zip[local + 30 + name_len..local + 30 + name_len + packed];
            let data = match method {
                0 => body.to_vec(),
                8 => {
                    let mut d = Vec::new();
                    flate2::read::DeflateDecoder::new(body)
                        .read_to_end(&mut d)
                        .unwrap();
                    d
                }
                m => panic!("{name}: method {m}"),
            };
            assert_eq!(data.len(), size, "{name}'s size");
            assert_eq!(crc32fast::hash(&data), crc, "{name}'s CRC");
            files.push((name, data));
            at += 46 + name_len;
        }
        files
    }

    #[test]
    fn a_zip_reads_back() {
        let mut z = Zip::new([2026, 11, 14, 15, 2, 31], Vec::new());
        let text = "a line that repeats\n".repeat(200);
        let noise: Vec<u8> = (0..4000u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
            .collect();
        z.add("report.txt", text.as_bytes()).unwrap();
        z.add("captures/1/shown.png", &noise).unwrap();
        z.add("sessions/Session_é.inputs", &[]).unwrap();
        let (bytes, total) = z.finish().unwrap();
        assert_eq!(bytes.len() as u64, total);
        let files = unzip(&bytes);
        assert_eq!(
            files,
            vec![
                ("report.txt".to_owned(), text.as_bytes().to_vec()),
                ("captures/1/shown.png".to_owned(), noise),
                ("sessions/Session_é.inputs".to_owned(), Vec::new()),
            ]
        );
        assert!(bytes.len() < text.len(), "the text deflated");
    }

    #[test]
    fn the_home_folder_reads_as_a_tilde() {
        let text = "settings in C:\\Users\\USER\\AppData\\Roaming\\melee-hd\nreplays = C:/Users/USER/Replays\n";
        assert_eq!(
            redact_home(text, "C:\\Users\\USER"),
            "settings in ~\\AppData\\Roaming\\melee-hd\nreplays = ~/Replays\n"
        );
        assert_eq!(
            redact_home("/home/USER/.config/melee-hd", "/home/USER/"),
            "~/.config/melee-hd"
        );
        assert_eq!(redact_home("C:\\x", ""), "C:\\x");
        // Windows redaction is case-insensitive and slash-normalized (including mixed slashes).
        let home = "C:\\Users\\USER";
        let lower_home = home.to_ascii_lowercase();
        let upper_slash_home = "C:/Users/USER".to_ascii_uppercase();
        let mixed_home = format!("c:\\Users/{}", "USER".to_ascii_lowercase());
        let mixed = format!("a={lower_home}\\AppData b={upper_slash_home}/Docs c={mixed_home}\\x");
        assert_eq!(
            redact_home_os(&mixed, home, true),
            "a=~\\AppData b=~/Docs c=~\\x"
        );
        // Unix redaction stays case-sensitive.
        let unix_lower = format!("{}/.config", "/home/USER".to_ascii_lowercase());
        assert_eq!(
            redact_home_os(&unix_lower, "/home/USER/", false),
            unix_lower
        );
        // Debug-escaped (`{:?}`) Windows backslashes are redacted too.
        let escaped = r#"err: "C:\\Users\\USER\\AppData\\Local\\melee-hd""#;
        assert_eq!(
            redact_home_os(escaped, r"C:\Users\USER", true),
            r#"err: "~\\AppData\\Local\\melee-hd""#
        );
        let lower_escaped = format!("c:\\\\users\\\\{}\\\\Docs", "USER".to_ascii_lowercase());
        assert_eq!(
            redact_home_os(&lower_escaped, r"C:\Users\USER", true),
            r#"~\\Docs"#
        );
    }

    #[test]
    fn failed_report_write_cleans_up_part_file() {
        let dir = std::env::temp_dir().join(format!("melee-hd-report-part-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let target = dir.join("collision.zip");
        // Make `target` an existing non-empty directory so `rename(&part, &target)` fails on every OS.
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("keep"), b"x").unwrap();
        let r = Report {
            stop: None,
            session: None,
            started: SystemTime::now(),
            now: [2026, 12, 2, 10, 0, 0],
        };
        assert!(write(&r, &dir, &target).is_err());
        let leftover_parts: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".part"))
            .collect();
        assert!(
            leftover_parts.is_empty(),
            "all .part staging files must be cleaned up when write/rename fails: {leftover_parts:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The session named and the two newest others, oldest first; none named, the newest
    /// three.
    #[test]
    fn the_newest_sessions_go() {
        let dir = std::env::temp_dir().join(format!("melee-hd-report-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let names = [
            "Session_20261101T100000",
            "Session_20261102T100000",
            "Session_20261103T100000",
            "Session_20261104T100000",
        ];
        for n in names {
            std::fs::write(dir.join(format!("{n}.inputs")), b"x").unwrap();
            std::fs::write(dir.join(format!("{n}.card")), b"c").unwrap();
        }
        let current = dir.join(format!("{}.inputs", names[1]));
        let got: Vec<String> = sessions(&dir, Some(&current))
            .iter()
            .map(|p| file_name(p))
            .collect();
        assert_eq!(
            got,
            [names[2], names[3], names[1]].map(|n| format!("{n}.inputs"))
        );
        let got: Vec<String> = sessions(&dir, None).iter().map(|p| file_name(p)).collect();
        assert_eq!(
            got,
            [names[1], names[2], names[3]].map(|n| format!("{n}.inputs"))
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn files_under_capped_stops_walking_past_entry_limit() {
        let dir = std::env::temp_dir().join(format!("melee-hd-report-cap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..10 {
            std::fs::write(dir.join(format!("f{i:02}.bin")), b"x").unwrap();
        }
        let (files, truncated) = files_under_capped(&dir, 4);
        assert_eq!(files.len(), 4);
        assert!(truncated);
        let (all, truncated_all) = files_under_capped(&dir, 10);
        assert_eq!(all.len(), 10);
        assert!(!truncated_all);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A report from the settings folder `MELEE_HD_SETTINGS` names, its session the newest
    /// there: prints where it went and its size. Ignored: it reads and writes a real settings
    /// folder.
    #[test]
    #[ignore = "reads and writes the settings folder MELEE_HD_SETTINGS names"]
    fn gathers_a_report() {
        assert!(std::env::var_os("MELEE_HD_SETTINGS").is_some());
        let newest = sessions(&crate::session_rec::dir(), None).pop();
        let stop = Stop {
            why: "a test's stop".to_owned(),
            at: Some("crates/melee-player/src/report.rs:1:1".to_owned()),
        };
        let r = Report {
            stop: Some(&stop),
            session: newest.as_deref(),
            started: SystemTime::now(),
            now: crate::recording::local_now(),
        };
        let (path, size) = gather(&r).unwrap();
        let files = unzip(&std::fs::read(&path).unwrap());
        for (name, data) in &files {
            eprintln!("{name}: {} bytes", data.len());
        }
        eprintln!("{}: {}", path.display(), size_text(size));
    }

    #[test]
    fn sizes_read_plainly() {
        assert_eq!(size_text(83_400), "84 KB");
        assert_eq!(size_text(1_234_567), "1.2 MB");
    }

    #[test]
    fn report_paths_and_session_sorting_handle_collision_suffixes() {
        let dir =
            std::env::temp_dir().join(format!("melee-hd-report-collisions-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let now = [2026, 12, 5, 12, 0, 0];
        let part0 = dir.join("p0.part");
        std::fs::write(&part0, b"z0").unwrap();
        let p0 = commit_unique_report(&part0, &dir, now).unwrap();
        assert!(p0.ends_with("melee-hd-bug-20261205T120000.zip"));
        assert!(!part0.exists());
        let part1 = dir.join("p1.part");
        std::fs::write(&part1, b"z1").unwrap();
        let p1 = commit_unique_report(&part1, &dir, now).unwrap();
        assert!(p1.ends_with("melee-hd-bug-20261205T120000-1.zip"));
        assert_eq!(std::fs::read(&p0).unwrap(), b"z0");
        assert_eq!(std::fs::read(&p1).unwrap(), b"z1");

        // `Session_...T120000-1.inputs` must sort NEWER than `Session_...T120000.inputs`.
        let s_old = dir.join("Session_20261205T110000.inputs");
        let s_base = dir.join("Session_20261205T120000.inputs");
        let s_col1 = dir.join("Session_20261205T120000-1.inputs");
        let s_col2 = dir.join("Session_20261205T120000-2.inputs");
        for p in [&s_old, &s_base, &s_col1, &s_col2] {
            std::fs::write(p, b"in").unwrap();
        }
        let picked = sessions(&dir, None);
        assert_eq!(picked, vec![s_base, s_col1, s_col2]);

        // Atomic no-clobber rename must refuse to replace an existing target and succeed into an
        // absent target across Windows (`MoveFileExW`), Linux (`renameat2`), and macOS (`renamex_np`).
        let src = dir.join("noclobber-src.part");
        let existing = dir.join("noclobber-existing.zip");
        let fresh = dir.join("noclobber-fresh.zip");
        std::fs::write(&src, b"new-body").unwrap();
        std::fs::write(&existing, b"old-body").unwrap();
        let err = rename_no_clobber_with_retry(&src, &existing)
            .expect_err("no-clobber rename must reject existing destination");
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&existing).unwrap(), b"old-body");
        assert_eq!(std::fs::read(&src).unwrap(), b"new-body");
        rename_no_clobber_with_retry(&src, &fresh).unwrap();
        assert!(!src.exists());
        assert_eq!(std::fs::read(&fresh).unwrap(), b"new-body");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A genuine (non-device-loss) panic inside `Watch::try_or_lost` must still flush its message
    /// and location to `report::take_last()` before re-unwinding, while a succeeding `try_or_lost`
    /// clears any stashed quiet panic. Uses `Watch::default()` so this test runs without a GPU and
    /// never consumes `melee_gpu::testing::device_to_lose()`, which belongs to the lost-device
    /// painter test.
    #[test]
    fn try_or_lost_preserves_stop_reason_for_non_device_loss_panics() {
        static HOOK: std::sync::Once = std::sync::Once::new();
        HOOK.call_once(install_hook);
        let watch = melee_gpu::lost::Watch::default();
        let _ = take_last();

        // Real panic inside `try_or_lost` on a live watch: re-unwinds AND populates `take_last`.
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            watch.try_or_lost(|| panic!("unexpected egui bug"))
        }));
        assert!(res.is_err(), "non-device-loss panic must re-unwind");
        let stop = take_last().expect("flushed quiet panic must populate take_last");
        assert_eq!(stop.why, "unexpected egui bug");
        assert!(stop.at.is_some());

        // A clean `try_or_lost` call clears any stashed quiet panic and leaves `take_last` empty.
        let _ = QUIET_LAST.try_with(|l| {
            *l.borrow_mut() = Some(Stop {
                why: "stale".into(),
                at: None,
            })
        });
        assert_eq!(watch.try_or_lost(|| 42), Some(42));
        flush_quiet_panic();
        assert!(take_last().is_none());
    }
}
