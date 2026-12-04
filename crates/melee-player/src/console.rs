//! Where the player's output goes. The release build on Windows is a windowed program without
//! a console of its own, so a double-click opens no console window. Started from a terminal,
//! it attaches to the terminal's console and prints there as a console program does; with its
//! output piped or redirected (a test reading it), it writes there. Started with neither (a
//! double-click), its output goes to `logs/melee-hd.log` in the settings folder and fatal errors
//! show in a message box. On macOS the same holds for a start from the Finder or the Dock, which
//! give a program the null device for its output: that output goes to the log instead.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// No console and no redirected output: a double-click on the release build on Windows, or a
/// start from the Finder on macOS.
static QUIET: AtomicBool = AtomicBool::new(false);

/// The active log file opened by this process, if output was redirected to a log.
static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();

/// Points the output at the parent's console, or at the log, as the start calls for.
pub fn attach() {
    #[cfg(all(windows, not(debug_assertions)))]
    windows::attach();
    #[cfg(target_os = "macos")]
    mac::attach();
}

/// Number of per-process log files retained in `logs/`.
#[cfg(any(test, target_os = "macos", all(windows, not(debug_assertions))))]
const KEEP_LOGS: usize = 5;

/// Recent logs modified within this window may belong to another running instance and are skipped
/// during pruning.
#[cfg(any(test, target_os = "macos", all(windows, not(debug_assertions))))]
const LOG_ACTIVE_GRACE: std::time::Duration = std::time::Duration::from_secs(60);

/// Prunes older `melee-hd-<pid>.log` files past [`KEEP_LOGS`], skipping `keep` and recently
/// modified files belonging to sibling instances.
#[cfg(any(test, target_os = "macos", all(windows, not(debug_assertions))))]
fn prune_old_logs(folder: &Path, keep: Option<&Path>, now: std::time::SystemTime) {
    let mut logs: Vec<(std::time::SystemTime, String, PathBuf)> = std::fs::read_dir(folder)
        .map(|r| {
            r.flatten()
                .filter_map(|e| {
                    let path = e.path();
                    if keep.is_some_and(|k| k == path) {
                        return None;
                    }
                    let name = e.file_name().into_string().ok()?;
                    let pid = name
                        .strip_prefix("melee-hd-")
                        .and_then(|s| s.strip_suffix(".log"))?;
                    if pid.is_empty() || !pid.bytes().all(|b| b.is_ascii_digit()) {
                        return None;
                    }
                    let modified = e
                        .metadata()
                        .and_then(|m| m.modified())
                        .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                    Some((modified, name, path))
                })
                .collect()
        })
        .unwrap_or_default();
    logs.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    let max_others = if keep.is_some() {
        KEEP_LOGS.saturating_sub(1)
    } else {
        KEEP_LOGS
    };
    let mut remaining = logs.len();
    for (modified, _, p) in logs {
        if remaining <= max_others {
            break;
        }
        if now
            .duration_since(modified)
            .map_or(true, |age| age < LOG_ACTIVE_GRACE)
        {
            continue;
        }
        if std::fs::remove_file(&p).is_ok() {
            remaining -= 1;
        }
    }
}

/// The log's file, its folder made: a per-process `logs/melee-hd-<pid>.log` in the settings folder
/// so a second running copy never truncates the first copy's log.
#[cfg(any(target_os = "macos", all(windows, not(debug_assertions))))]
fn log_file() -> std::io::Result<std::fs::File> {
    let folder = crate::settings::folder().join("logs");
    std::fs::create_dir_all(&folder)?;
    let pid = std::process::id();
    let path = folder.join(format!("melee-hd-{pid}.log"));
    let file = std::fs::File::create(&path)?;
    let _ = LOG_PATH.set(path.clone());
    prune_old_logs(&folder, Some(&path), std::time::SystemTime::now());
    Ok(file)
}

/// The active log file opened by this process, if any.
pub fn log_path() -> Option<&'static Path> {
    LOG_PATH.get().map(PathBuf::as_path)
}

/// Whether this run's output goes to `melee-hd.log` (no console and nothing redirected).
pub fn logged() -> bool {
    QUIET.load(Relaxed)
}

/// Reports an error that stops the player: printed, and in a message box when no one would
/// see it printed.
pub fn fatal(text: &str) {
    eprintln!("{text}");
    if QUIET.load(Relaxed) {
        crate::settings::error_box(text);
    }
}

/// Flushes standard output and error before an immediate process exit.
pub fn flush_std() {
    use std::io::Write as _;
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
}

/// Reports a fatal GPU hang from the watchdog thread: prints and flushes to the console or log,
/// and shows a message box where safe from a background thread (macOS AppKit dialogs require the
/// main thread, which may be wedged inside the driver).
pub fn fatal_from_watchdog(text: &str) {
    eprintln!("{text}");
    flush_std();
    #[cfg(not(target_os = "macos"))]
    if QUIET.load(Relaxed) {
        crate::settings::error_box(text);
    }
}

#[cfg(all(windows, not(debug_assertions)))]
mod windows {
    use std::os::windows::io::IntoRawHandle;

    use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_TYPE_DISK, FILE_TYPE_PIPE, FILE_TYPE_UNKNOWN, GetFileType,
    };
    use windows_sys::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_HANDLE,
        STD_OUTPUT_HANDLE, SetStdHandle,
    };

    /// A handle that writes somewhere: a console, a file or a pipe.
    fn usable(h: HANDLE) -> bool {
        !h.is_null() && h != INVALID_HANDLE_VALUE && unsafe { GetFileType(h) } != FILE_TYPE_UNKNOWN
    }

    /// A handle the parent redirected to a file or a pipe.
    fn redirected(h: HANDLE) -> bool {
        usable(h) && matches!(unsafe { GetFileType(h) }, FILE_TYPE_DISK | FILE_TYPE_PIPE)
    }

    /// Sets each of `ids` that writes nowhere to `open`'s file (std reads the handles anew at
    /// each write).
    fn fill(ids: &[STD_HANDLE], open: impl Fn() -> std::io::Result<std::fs::File>) {
        let mut file: Option<HANDLE> = None;
        for &id in ids {
            if usable(unsafe { GetStdHandle(id) }) {
                continue;
            }
            if file.is_none() {
                file = open().ok().map(|f| f.into_raw_handle() as HANDLE);
            }
            if let Some(h) = file {
                unsafe { SetStdHandle(id, h) };
            }
        }
    }

    pub fn attach() {
        let ids = [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE];
        if ids
            .iter()
            .all(|&id| redirected(unsafe { GetStdHandle(id) }))
        {
            return;
        }
        if unsafe { AttachConsole(ATTACH_PARENT_PROCESS) } != 0 {
            fill(&ids, || {
                std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open("CONOUT$")
            });
            return;
        }
        super::QUIET.store(true, super::Relaxed);
        fill(&ids, super::log_file);
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::fs::File;
    use std::mem::ManuallyDrop;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::fs::{FileTypeExt, MetadataExt};

    /// Whether descriptor `fd` is the null device, as launchd hands a program started from
    /// the Finder or the Dock for its output.
    fn null(fd: i32, device: u64) -> bool {
        // SAFETY: borrowed, never closed (ManuallyDrop); a closed descriptor's metadata fails.
        let f = ManuallyDrop::new(unsafe { File::from_raw_fd(fd) });
        f.metadata()
            .is_ok_and(|m| m.file_type().is_char_device() && m.rdev() == device)
    }

    pub fn attach() {
        let Ok(device) = std::fs::metadata("/dev/null").map(|m| m.rdev()) else {
            return;
        };
        let fds = [libc::STDOUT_FILENO, libc::STDERR_FILENO];
        if !fds.iter().all(|&fd| null(fd, device)) {
            return;
        }
        let Ok(log) = super::log_file() else { return };
        super::QUIET.store(true, super::Relaxed);
        for fd in fds {
            // SAFETY: points the descriptor at the log's file, which stays open through it.
            unsafe { libc::dup2(log.as_raw_fd(), fd) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prune_old_logs_keeps_recent_and_newest_per_pid_logs() {
        let dir = std::env::temp_dir().join(format!("melee_hd_logs_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut logs = Vec::new();
        for pid in 100..107u32 {
            let p = dir.join(format!("melee-hd-{pid}.log"));
            std::fs::write(&p, b"log").unwrap();
            logs.push(p);
        }
        let unrelated = dir.join("notes.log");
        std::fs::write(&unrelated, b"keep").unwrap();

        let now = std::time::SystemTime::now();
        // Within grace window, nothing is pruned.
        prune_old_logs(&dir, None, now);
        assert!(logs.iter().all(|p| p.is_file()));

        // Past grace window, oldest two per-PID logs are pruned, KEEP_LOGS remain, unrelated stays.
        prune_old_logs(
            &dir,
            None,
            now + LOG_ACTIVE_GRACE + std::time::Duration::from_secs(5),
        );
        assert!(!logs[0].exists() && !logs[1].exists());
        assert!(logs[2..].iter().all(|p| p.is_file()));
        assert!(unrelated.is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
