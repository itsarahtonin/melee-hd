//! The pipeline cache, after Aurora's design: every pipeline the renderer has needed is kept
//! by what it's made for (its blending, color and alpha writes and depth test), and made again
//! before the next run's first frame; the driver's own pipeline cache is kept beside it where
//! the device has one. Those pipelines run the TEV in one uber shader; the pipelines with
//! shaders specialized to a TEV configuration are kept too, each with its configuration. All are
//! made again on the renderer's shader threads from the start: until a draw's specialized
//! pipeline is made the uber shader draws it, and until its uber pipeline is made too its
//! specialized one is made on the spot (melee-gpu's `Specializer::make_now`).
//!
//! Beside the player's own lists, the shipped list (`data/pipelines`, built into the player):
//! the pipelines the fast renderer asked for over a corpus of matches and menus
//! (`tools/bench/collect-pipelines.sh`), made after the player's own, so a match of a kind the player
//! hasn't played seldom waits for one.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use melee_sim::game::state::Ruleset;

use crate::channel::Channel;
use crate::present::{Aspect, Gpu};

/// `(byte_len, fnv1a_64)` of the last `driver-pipelines.bin` loaded or saved so idle releases
/// skip rewriting disk when no new pipelines changed the driver cache blob.
static LAST_DRIVER_CACHE_SIG: std::sync::Mutex<Option<(usize, u64)>> = std::sync::Mutex::new(None);

/// The longest a replay or a match started from the command line waits for the saved specialized
/// pipelines before its first frame: the 1080 Ti makes the 700 of a few matches' list in about a
/// second with its driver's cache warm.
pub const SAVED_LIST_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// Where the player keeps its caches: `%LOCALAPPDATA%\melee-hd` on Windows,
/// `~/Library/Caches/melee-hd` on macOS, `$XDG_CACHE_HOME/melee-hd` or `~/.cache/melee-hd`
/// elsewhere (`melee-hd-dev` for a dev build, [`crate::channel`]), or the folder
/// `MELEE_HD_CACHE` names (the shipped list's collection).
pub fn dir() -> Option<PathBuf> {
    dir_of(crate::channel::channel(), crate::settings::MAC, |name| {
        std::env::var_os(name)
    })
}

/// Where the built-in presets' files are unpacked for librashader to load (the Screen filter's
/// CRT (royale), `melee_gpu::royale`): `presets` in the cache folder, else in the system's
/// temporary folder.
pub fn presets_dir() -> PathBuf {
    dir().unwrap_or_else(std::env::temp_dir).join("presets")
}

/// The cache folder of a build of `channel`, on macOS if `mac`, with `var` the environment.
fn dir_of(channel: Channel, mac: bool, var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    if let Some(d) = var("MELEE_HD_CACHE") {
        return Some(PathBuf::from(d));
    }
    if mac {
        let home = PathBuf::from(var("HOME")?);
        return Some(home.join("Library").join("Caches").join(channel.folder()));
    }
    let base = var("LOCALAPPDATA")
        .or_else(|| var("XDG_CACHE_HOME"))
        .map(PathBuf::from)
        .or_else(|| var("HOME").map(|h| PathBuf::from(h).join(".cache")))?;
    Some(base.join(channel.folder()))
}

/// The saved lists' and the driver's cache's folder: none in the player's tests, whose renderers
/// make only the pipelines their draws ask for and leave the developer's own lists and cache as
/// they were.
fn lists_dir() -> Option<PathBuf> {
    dir().filter(|_| !cfg!(test))
}

fn keys_path() -> Option<PathBuf> {
    lists_dir().map(|d| d.join("pipelines.bin"))
}

fn driver_path() -> Option<PathBuf> {
    lists_dir().map(|d| d.join("driver-pipelines.bin"))
}

fn specialized_path() -> Option<PathBuf> {
    lists_dir().map(|d| d.join("specialized-pipelines.bin"))
}

/// Cap for reading `driver-pipelines.bin` (driver binary cache; typical caches are 20–100+ MiB).
const MAX_DRIVER_CACHE_BYTES: u64 = 512 * 1024 * 1024;
/// Cap for reading `pipelines.bin` and `specialized-pipelines.bin` key lists.
const MAX_PIPELINE_LIST_BYTES: u64 = 16 * 1024 * 1024;

/// Compact 64-bit FNV-1a signature `(len, hash)` used to skip redundant `driver-pipelines.bin`
/// writes when a warm session compiled no new pipelines.
fn bytes_sig(bytes: &[u8]) -> (usize, u64) {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    (bytes.len(), h)
}

/// The saved driver pipeline cache's bytes (`driver-pipelines.bin`), read lazily by
/// [`shared_driver_cache`] (none in tests). Uses a nonblocking regular-file capped read so a
/// Unix FIFO or oversized cache file never stalls startup or renderer switches.
pub(crate) fn driver_data() -> Option<Vec<u8>> {
    let data = driver_path()
        .and_then(|p| crate::recordings::read_regular_capped(&p, MAX_DRIVER_CACHE_BYTES).ok())?;
    *LAST_DRIVER_CACHE_SIG
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(bytes_sig(&data));
    Some(data)
}

/// Writes `bytes` to `path` only when its signature differs from `last_sig` or `path` is missing.
/// Returns `true` when the file was written.
fn save_driver_bytes_to(
    path: &Path,
    bytes: &[u8],
    last_sig: &std::sync::Mutex<Option<(usize, u64)>>,
) -> bool {
    let sig = bytes_sig(bytes);
    {
        let guard = last_sig.lock().unwrap_or_else(|e| e.into_inner());
        if *guard == Some(sig) && path.exists() {
            return false;
        }
    }
    if write_cache_atomic(path, bytes).is_ok() {
        *last_sig.lock().unwrap_or_else(|e| e.into_inner()) = Some(sig);
        true
    } else {
        false
    }
}

fn save_driver_bytes(bytes: &[u8]) {
    let Some(p) = driver_path() else { return };
    if save_driver_bytes_to(&p, bytes, &LAST_DRIVER_CACHE_SIG) {
        trim_heap();
    }
}

/// Creates the device's lazily loaded, idle-releasing driver pipeline cache: loads
/// `driver-pipelines.bin` on first pipeline compile, persists updated bytes when compilation
/// drains to idle, and drops the in-memory `VkPipelineCache` so idle sessions do not pin tens of
/// megabytes of driver cache RAM.
pub(crate) fn shared_driver_cache(device: &wgpu::Device) -> melee_gpu::SharedPipelineCache {
    melee_gpu::SharedPipelineCache::managed(device.clone(), driver_data, save_driver_bytes)
}

/// Returns freed glibc heap pages to the OS after large transient allocations drop (saving
/// `driver-pipelines.bin`, finishing drawing ahead, etc.).
pub(crate) fn trim_heap() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        let _ = libc::malloc_trim(0);
    }
}

/// The words of a saved list.
fn words(b: &[u8]) -> Vec<u32> {
    b.as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c))
        .collect()
}

/// A list of specialized pipelines: a mark, then entries of a fixed number of words. A list
/// whose mark isn't this build's (another build's, whose entries could mean otherwise) gives
/// none; the renderer leaves out any entry it doesn't read.
fn specialized_list(b: &[u8]) -> Vec<Vec<u32>> {
    let (n, mark) = melee_gpu::Renderer::specialized_key_format();
    let w = words(b);
    match w.split_first() {
        Some((&m, rest)) if m == mark => rest.chunks_exact(n).map(<[u32]>::to_vec).collect(),
        _ => Vec::new(),
    }
}

/// A list of uber pipelines: what each is made for, eight words each. Every entry carries its own
/// format mark (`melee_gpu::Renderer::reads_pipeline_key`); a list containing any unreadable entry
/// (corrupt or from another build's format) is discarded whole.
fn pipeline_list(b: &[u8]) -> Vec<[u32; 8]> {
    let w = words(b);
    let keys = w.as_chunks::<8>().0;
    if keys.iter().all(melee_gpu::Renderer::reads_pipeline_key) {
        keys.to_vec()
    } else {
        Vec::new()
    }
}

/// The saved specialized pipelines.
fn specialized_keys() -> Vec<Vec<u32>> {
    specialized_path()
        .and_then(|p| crate::recordings::read_regular_capped(&p, MAX_PIPELINE_LIST_BYTES).ok())
        .map_or_else(Vec::new, |b| specialized_list(&b))
}

/// How many entries from the front of the shipped specialized pipeline list are warmed eagerly on
/// launch: covers boot, menus, and common VS stages after `tev::Uid` collapse without triggering a
/// full-corpus background compile storm. Unseen TEV configurations encountered later draw with the
/// warmed uber pipelines and compile asynchronously on demand, then persist in the player's own
/// saved list for future launches.
const SHIPPED_WARM_HEAD: usize = 160;

/// How much of the shipped specialized pipeline list to warm on launch (`MELEE_SHIPPED_PIPELINES`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShippedMode {
    /// Warm no shipped pipelines (`0` / `off`, or default in unit tests).
    Off,
    /// Warm the ruleset's startup indices plus at most the first `n` shipped specialized entries.
    Head(usize),
    /// Warm the entire shipped specialized corpus (`all` / `full`).
    All,
}

fn shipped_mode_from(val: Option<&str>, is_test: bool) -> ShippedMode {
    match val {
        None => {
            if is_test {
                ShippedMode::Off
            } else {
                ShippedMode::Head(SHIPPED_WARM_HEAD)
            }
        }
        Some(v) => {
            let trimmed = v.trim();
            if trimmed.eq_ignore_ascii_case("0")
                || trimmed.eq_ignore_ascii_case("off")
                || trimmed.eq_ignore_ascii_case("false")
            {
                ShippedMode::Off
            } else if trimmed.eq_ignore_ascii_case("all") || trimmed.eq_ignore_ascii_case("full") {
                ShippedMode::All
            } else if trimmed.eq_ignore_ascii_case("1")
                || trimmed.eq_ignore_ascii_case("on")
                || trimmed.eq_ignore_ascii_case("true")
            {
                ShippedMode::Head(SHIPPED_WARM_HEAD)
            } else if let Ok(n) = trimmed.parse::<usize>() {
                if n == 0 {
                    ShippedMode::Off
                } else {
                    ShippedMode::Head(n)
                }
            } else {
                ShippedMode::Head(SHIPPED_WARM_HEAD)
            }
        }
    }
}

fn shipped_mode() -> ShippedMode {
    let val = std::env::var("MELEE_SHIPPED_PIPELINES").ok();
    shipped_mode_from(val.as_deref(), cfg!(test))
}

/// Whether the shipped list is made: `MELEE_SHIPPED_PIPELINES=0` leaves it out (its collection,
/// and measuring without it); the player's tests leave it out unless `MELEE_SHIPPED_PIPELINES`
/// opts in (`1` for the compact head, `<N>` for a custom head, `all` for the full corpus).
fn use_shipped() -> bool {
    shipped_mode() != ShippedMode::Off
}

/// The shipped list's uber pipelines (`data/pipelines/pipelines.bin`), as the saved
/// `pipelines.bin` holds them.
const SHIPPED_PIPELINES: &[u8] = include_bytes!("../../../data/pipelines/pipelines.bin");

/// The shipped list's specialized pipelines (`data/pipelines/specialized-pipelines.bin`), as the
/// saved `specialized-pipelines.bin` holds them.
const SHIPPED_SPECIALIZED: &[u8] =
    include_bytes!("../../../data/pipelines/specialized-pipelines.bin");

/// Shipped list indices for each ruleset's idle power-on (`data/pipelines/first-run.txt`).
const SHIPPED_FIRST_RUN: &str = include_str!("../../../data/pipelines/first-run.txt");

/// At most how many of a ruleset's startup specialized pipelines a power-on's renderer makes
/// during the boot ([`booting`]): Slippi needs 4 in its first 6.7 s and 6 in its first 15 s (8
/// covers those without slowing the boot), and Vanilla needs all 7 of its first 60 s.
const BOOT_HEAD: usize = 8;

/// Shipped list indices for `ruleset`'s idle power-on (`data/pipelines/first-run.txt`):
/// specialized indices first, then uber indices.
fn first_run_indices(text: &str, ruleset: Ruleset) -> (Vec<usize>, Vec<usize>) {
    let (spec_key, uber_key) = match ruleset {
        Ruleset::Slippi => ("slippi", "slippi_uber"),
        Ruleset::Vanilla => ("vanilla", "vanilla_uber"),
    };
    let parse = |label: &str| -> Vec<usize> {
        text.lines()
            .find_map(|line| {
                let mut parts = line.split_whitespace();
                (parts.next() == Some(label))
                    .then(|| parts.filter_map(|p| p.parse().ok()).collect())
            })
            .unwrap_or_default()
    };
    (parse(spec_key), parse(uber_key))
}

/// Entries of `shipped` at `indices`, in order (skipping out-of-range indices).
fn pick_indices<T: Clone>(shipped: &[T], indices: &[usize]) -> Vec<T> {
    indices
        .iter()
        .filter_map(|&i| shipped.get(i).cloned())
        .collect()
}

/// How many of the lists' first specialized pipelines a power-on's renderer makes during the
/// boot ([`booting`]): at most [`BOOT_HEAD`], and no more than `ruleset`'s own startup head when
/// the shipped list is on.
fn boot_head(ruleset: Ruleset) -> usize {
    boot_head_with(ruleset, use_shipped())
}

fn boot_head_with(ruleset: Ruleset, shipped: bool) -> usize {
    boot_head_from(SHIPPED_FIRST_RUN, ruleset, shipped)
}

fn boot_head_from(first_run: &str, ruleset: Ruleset, shipped: bool) -> usize {
    if !shipped {
        return BOOT_HEAD;
    }
    let (spec, _) = first_run_indices(first_run, ruleset);
    if spec.is_empty() {
        BOOT_HEAD
    } else {
        BOOT_HEAD.min(spec.len())
    }
}

/// A renderer at `scale`, `samples` samples a pixel and an EFB as wide as `aspect` shows it,
/// with the cached pipelines made.
pub fn renderer(gpu: &Gpu, scale: u32, samples: u32, aspect: Aspect) -> melee_gpu::Renderer {
    warmed(gpu.renderer(scale, samples, aspect))
}

/// [`renderer`] for a console powering on under `ruleset`, its lists held until what it returns
/// goes (when the console is taken up) but for `ruleset`'s first [`boot_head`] specialized
/// pipelines: the boot shares the processor with the shader threads, and making the full lists
/// beside a warm boot slowed it 0.7 to 1.0 s on the worker. Nothing is held on GL, where the
/// threads make none.
pub fn booting(
    gpu: &Gpu,
    scale: u32,
    samples: u32,
    aspect: Aspect,
    ruleset: Ruleset,
) -> (melee_gpu::Renderer, Option<melee_gpu::ListsHeld>) {
    let mut r = prepared(gpu.renderer(scale, samples, aspect));
    let held = (melee_gpu::TevMode::for_device(r.device()) == melee_gpu::TevMode::Async)
        .then(|| r.hold_lists_after(boot_head(ruleset)));
    warm_for(&mut r, Some(ruleset));
    (r, held)
}

/// `r` with the cached pipelines made ([`renderer`], whose renderer can be made on a thread of
/// its own, `crate::present::Maker`).
pub fn warmed(r: melee_gpu::Renderer) -> melee_gpu::Renderer {
    let mut r = prepared(r);
    warm(&mut r);
    r
}

/// [`renderer`] with the driver's pipeline cache, its transforms being made, and no list asked
/// for yet ([`warm`]): a replay's, whose first frames are drawn ahead first ([`crate::ahead`]).
pub fn bare(gpu: &Gpu, scale: u32, samples: u32, aspect: Aspect) -> melee_gpu::Renderer {
    prepared(gpu.renderer(scale, samples, aspect))
}

/// `r` with its transforms being made ([`bare`], [`warmed`]; the GPU's shared driver pipeline
/// cache is already installed by [`crate::present::Maker::renderer`]).
fn prepared(mut r: melee_gpu::Renderer) -> melee_gpu::Renderer {
    // The fast renderer's transforms, made beside the lists from here.
    r.make_ahead();
    r
}

/// Saved uber and specialized pipeline lists read once from disk.
pub struct SavedLists {
    pub keys: Vec<[u32; 8]>,
    pub specialized: Vec<Vec<u32>>,
}

/// Reads the player's saved pipeline lists from disk once.
pub fn load_saved() -> SavedLists {
    let keys = keys_path()
        .and_then(|p| crate::recordings::read_regular_capped(&p, MAX_PIPELINE_LIST_BYTES).ok())
        .map(|b| pipeline_list(&b))
        .unwrap_or_default();
    let specialized = specialized_keys();
    SavedLists { keys, specialized }
}

/// Asks `r` for the saved lists' pipelines and the compact shipped startup head, made on its
/// threads from now, using already-loaded `saved` lists without re-reading disk.
pub fn warm_with(r: &mut melee_gpu::Renderer, ruleset: Option<Ruleset>, saved: &SavedLists) {
    warm_with_lists(r, ruleset, &saved.keys, &saved.specialized, shipped_mode());
}

/// Asks `r` for the saved lists' pipelines and the compact shipped startup head, made on its
/// threads from now. When `ruleset` is given (a console powering on), `ruleset`'s startup
/// pipelines from the shipped list are queued first so a held boot makes them even when another
/// ruleset wrote the saved list.
pub fn warm_for(r: &mut melee_gpu::Renderer, ruleset: Option<Ruleset>) {
    let saved = load_saved();
    warm_with(r, ruleset, &saved);
}

fn warm_with_lists(
    r: &mut melee_gpu::Renderer,
    ruleset: Option<Ruleset>,
    keys: &[[u32; 8]],
    specialized: &[Vec<u32>],
    mode: ShippedMode,
) {
    let shipped = mode != ShippedMode::Off;
    let shipped_uber = pipeline_list(if shipped { SHIPPED_PIPELINES } else { &[] });
    let (spec_idx, uber_idx) = ruleset
        .filter(|_| shipped)
        .map(|rs| first_run_indices(SHIPPED_FIRST_RUN, rs))
        .unwrap_or_default();
    let uber_head = pick_indices(&shipped_uber, &uber_idx);
    let more: Vec<[u32; 8]> = shipped_uber
        .into_iter()
        .filter(|k| !keys.contains(k) && !uber_head.contains(k))
        .collect();
    let start = std::time::Instant::now();
    r.warm_shipped_pipelines(&uber_head);
    r.warm(keys);
    r.warm_shipped_pipelines(&more);
    let extra_uber = more.len() + uber_head.iter().filter(|k| !keys.contains(k)).count();
    if !keys.is_empty() || extra_uber > 0 {
        eprintln!(
            "pipelines: {} queued ({} saved) in {:.0} ms",
            keys.len() + extra_uber,
            keys.len(),
            start.elapsed().as_secs_f64() * 1000.0
        );
    }
    let shipped_spec = specialized_list(if shipped { SHIPPED_SPECIALIZED } else { &[] });
    let spec_head = pick_indices(&shipped_spec, &spec_idx);
    let shipped_tail = match mode {
        ShippedMode::Off => &[][..],
        ShippedMode::Head(limit) => &shipped_spec[..shipped_spec.len().min(limit)],
        ShippedMode::All => &shipped_spec[..],
    };
    let start = std::time::Instant::now();
    let head = r.warm_shipped(&spec_head);
    let saved = r.warm_specialized(specialized);
    let added = r.warm_shipped(shipped_tail);
    if head + saved + added > 0 {
        eprintln!(
            "specialized pipelines: {head} startup, {saved} saved and {added} more shipped queued in {:.0} ms",
            start.elapsed().as_secs_f64() * 1000.0
        );
    }
}

/// Asks `r` for the saved lists' pipelines, then the shipped list's, made on its threads from
/// now.
pub fn warm(r: &mut melee_gpu::Renderer) {
    warm_for(r, None);
}

/// The saved list `on_disk` with `ours` added: each entry once, those on disk first in their
/// order, then ours in our order. Every renderer saves its own list, which holds the list as it
/// was when the renderer was made and what it asked for; merging keeps what the other renderers
/// of the run (the menus' and each match's) saved meanwhile.
fn merged<T: Clone + Eq + std::hash::Hash>(on_disk: Vec<T>, ours: Vec<T>) -> Vec<T> {
    let mut seen: std::collections::HashSet<T> = on_disk.iter().cloned().collect();
    let mut list = on_disk;
    list.extend(ours.into_iter().filter(|k| seen.insert(k.clone())));
    list
}

/// Like [`merged`], then removes any entries reported in `failed` so previously persisted keys
/// that fail compilation on the current device/driver are pruned rather than retried every boot.
fn merged_without_failed<T: Clone + Eq + std::hash::Hash>(
    on_disk: Vec<T>,
    ours: Vec<T>,
    failed: &[T],
) -> Vec<T> {
    let mut list = merged(on_disk, ours);
    if !failed.is_empty() {
        let drop_set: std::collections::HashSet<&T> = failed.iter().collect();
        list.retain(|k| !drop_set.contains(k));
    }
    list
}

/// Writes `bytes` to `path` via a unique sibling temp file and atomic rename (without
/// `sync_all`, suitable for regenerable caches). Creates the parent directory if needed and
/// removes the temp file on any error.
pub(crate) fn write_cache_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::fs::OpenOptions;
    use std::io::Write;
    static NEXT: AtomicU64 = AtomicU64::new(0);

    let file_name = path.file_name().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "path has no file name")
    })?;
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => {
            std::fs::create_dir_all(d)?;
            d
        }
        _ => Path::new("."),
    };
    let pid = std::process::id();
    sweep_stale_cache_tmps(dir, file_name, pid, std::time::SystemTime::now());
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
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    };

    struct TempGuard {
        path: PathBuf,
        active: bool,
    }
    impl Drop for TempGuard {
        fn drop(&mut self) {
            if self.active {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }

    // Declare guard before the write block so the handle closes before rename or cleanup.
    let mut guard = TempGuard {
        path: tmp_path,
        active: true,
    };
    {
        let mut file = file;
        file.write_all(bytes)?;
    }
    rename_cache_with_retry(&guard.path, path)?;
    guard.active = false;
    Ok(())
}

/// Removes stale `.{file_name}.{other_pid}.{seq}.tmp` files left by killed/crashed runs so large
/// driver pipeline caches do not accumulate indefinitely.
const STALE_TMP_AGE: std::time::Duration = std::time::Duration::from_secs(5 * 60);

fn sweep_stale_cache_tmps(
    dir: &Path,
    file_name: &std::ffi::OsStr,
    current_pid: u32,
    now: std::time::SystemTime,
) {
    let Some(file_name) = file_name.to_str() else {
        return;
    };
    let prefix = format!(".{file_name}.");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Some(rest) = name
            .strip_prefix(&prefix)
            .and_then(|s| s.strip_suffix(".tmp"))
        else {
            continue;
        };
        let Some((pid_str, seq_str)) = rest.split_once('.') else {
            continue;
        };
        let Ok(other_pid) = pid_str.parse::<u32>() else {
            continue;
        };
        if other_pid == current_pid || seq_str.parse::<u64>().is_err() {
            continue;
        }
        let Ok(modified) = entry.metadata().and_then(|m| m.modified()) else {
            continue;
        };
        if now
            .duration_since(modified)
            .is_ok_and(|age| age >= STALE_TMP_AGE)
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn rename_cache_with_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        const ERROR_SHARING_VIOLATION: i32 = 32;
        const ERROR_LOCK_VIOLATION: i32 = 33;
        let retryable = |e: &std::io::Error| {
            e.kind() == std::io::ErrorKind::PermissionDenied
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

fn is_unsupported_lock_error(err: &std::io::Error) -> bool {
    if err.kind() == std::io::ErrorKind::Unsupported {
        return true;
    }
    // On macOS, `ENOTSUP` (45) and `EOPNOTSUPP` (102) are distinct errnos and SMB/exFAT `flock`
    // failures report `ENOTSUP`. Deliberately exclude `ENOLCK`, which can signal transient lock
    // table exhaustion while another writer still holds a valid lock.
    #[cfg(unix)]
    #[allow(unreachable_patterns)]
    if matches!(
        err.raw_os_error(),
        Some(libc::EOPNOTSUPP | libc::ENOTSUP | libc::ENOSYS)
    ) {
        return true;
    }
    false
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LockFail {
    Retryable,
    #[cfg(unix)]
    NoLocks,
}

fn classify_try_lock(
    file: std::fs::File,
    result: Result<(), std::fs::TryLockError>,
) -> Result<Option<std::fs::File>, LockFail> {
    match result {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Err(LockFail::Retryable),
        Err(std::fs::TryLockError::Error(e)) if is_unsupported_lock_error(&e) => Ok(None),
        #[cfg(unix)]
        Err(std::fs::TryLockError::Error(e)) if e.raw_os_error() == Some(libc::ENOLCK) => {
            Err(LockFail::NoLocks)
        }
        Err(std::fs::TryLockError::Error(_)) => Err(LockFail::Retryable),
    }
}

/// Non-blocking exclusive advisory lock over the pipeline-list directory so concurrent player
/// processes serialize read-merge-write updates to `pipelines.bin` and `specialized-pipelines.bin`
/// without ever stalling the player thread on a renderer switch. Returns `Ok(None)` only when
/// locking is explicitly unsupported on the underlying filesystem, `Err(LockFail::NoLocks)` on
/// Unix `ENOLCK`, and `Err(LockFail::Retryable)` when contended (`WouldBlock`) or on any other
/// I/O error so callers stash pending lists for retry.
fn lock_list_dir(dir: &Path) -> Result<Option<std::fs::File>, LockFail> {
    if std::fs::create_dir_all(dir).is_err() {
        return Err(LockFail::Retryable);
    }
    let Ok(file) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(".pipelines.lock"))
    else {
        return Err(LockFail::Retryable);
    };
    let res = file.try_lock();
    classify_try_lock(file, res)
}

fn lock_list_dir_for(
    dir: &Path,
    wait_budget: std::time::Duration,
) -> Result<Option<std::fs::File>, LockFail> {
    let mut last = match lock_list_dir(dir) {
        Ok(f) => return Ok(f),
        Err(e) => e,
    };
    if wait_budget.is_zero() {
        return Err(last);
    }
    #[cfg(unix)]
    let mut all_nolocks = last == LockFail::NoLocks;
    let deadline = std::time::Instant::now() + wait_budget;
    while std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(5));
        match lock_list_dir(dir) {
            Ok(f) => return Ok(f),
            Err(e) => {
                #[cfg(unix)]
                {
                    all_nolocks &= e == LockFail::NoLocks;
                }
                last = e;
            }
        }
    }
    // Persistent `ENOLCK` on every attempt across the exit retry budget (e.g. an NFS mount
    // without `lockd`) falls back to an unlocked atomic tmp+rename write so pipeline lists are not
    // lost every run, while a transient `ENOLCK` after `WouldBlock` never bypasses an active lock.
    #[cfg(unix)]
    if all_nolocks {
        return Ok(None);
    }
    Err(last)
}

struct PendingLists {
    keys: Vec<[u32; 8]>,
    specialized: Vec<Vec<u32>>,
    failed_keys: Vec<[u32; 8]>,
    failed_specialized: Vec<Vec<u32>>,
}

/// Pipeline keys stashed when a non-blocking lock attempt hits contention during a renderer
/// switch, merged and written on the next uncontended [`save_lists`] or at [`save_driver_cache`].
static PENDING_LISTS: std::sync::Mutex<PendingLists> = std::sync::Mutex::new(PendingLists {
    keys: Vec::new(),
    specialized: Vec::new(),
    failed_keys: Vec::new(),
    failed_specialized: Vec::new(),
});

fn stash_pending(
    keys: Vec<[u32; 8]>,
    specialized: Vec<Vec<u32>>,
    failed_keys: Vec<[u32; 8]>,
    failed_specialized: Vec<Vec<u32>>,
) {
    let mut pending = PENDING_LISTS.lock().unwrap_or_else(|e| e.into_inner());
    let prev_keys = std::mem::take(&mut pending.keys);
    let prev_spec = std::mem::take(&mut pending.specialized);
    let prev_failed_keys = std::mem::take(&mut pending.failed_keys);
    let prev_failed_spec = std::mem::take(&mut pending.failed_specialized);
    let next_failed_keys = merged_without_failed(prev_failed_keys, failed_keys, &keys);
    let next_failed_spec =
        merged_without_failed(prev_failed_spec, failed_specialized, &specialized);
    pending.keys = merged_without_failed(prev_keys, keys, &next_failed_keys);
    pending.specialized = merged_without_failed(prev_spec, specialized, &next_failed_spec);
    pending.failed_keys = next_failed_keys;
    pending.failed_specialized = next_failed_spec;
}

fn persist_lists(
    keys: Vec<[u32; 8]>,
    specialized: Vec<Vec<u32>>,
    failed_keys: Vec<[u32; 8]>,
    failed_specialized: Vec<Vec<u32>>,
    wait_budget: std::time::Duration,
) {
    let Some(dir) = lists_dir() else {
        return;
    };
    let Ok(_lock) = lock_list_dir_for(&dir, wait_budget) else {
        stash_pending(keys, specialized, failed_keys, failed_specialized);
        return;
    };
    let (pending_keys, pending_spec, pending_failed_keys, pending_failed_spec) = {
        let mut pending = PENDING_LISTS.lock().unwrap_or_else(|e| e.into_inner());
        (
            std::mem::take(&mut pending.keys),
            std::mem::take(&mut pending.specialized),
            std::mem::take(&mut pending.failed_keys),
            std::mem::take(&mut pending.failed_specialized),
        )
    };
    let all_failed_keys = merged_without_failed(pending_failed_keys, failed_keys, &keys);
    let all_failed_spec =
        merged_without_failed(pending_failed_spec, failed_specialized, &specialized);
    let all_keys = merged_without_failed(pending_keys, keys, &all_failed_keys);
    let all_spec = merged_without_failed(pending_spec, specialized, &all_failed_spec);
    let (retry_keys, retry_spec, retry_failed_keys, retry_failed_spec) = write_merged_lists(
        keys_path().as_deref(),
        specialized_path().as_deref(),
        all_keys,
        all_spec,
        all_failed_keys,
        all_failed_spec,
    );
    if !retry_keys.is_empty()
        || !retry_spec.is_empty()
        || !retry_failed_keys.is_empty()
        || !retry_failed_spec.is_empty()
    {
        stash_pending(retry_keys, retry_spec, retry_failed_keys, retry_failed_spec);
    }
}

#[allow(clippy::type_complexity)]
fn write_merged_lists(
    keys_file: Option<&Path>,
    spec_file: Option<&Path>,
    all_keys: Vec<[u32; 8]>,
    all_spec: Vec<Vec<u32>>,
    all_failed_keys: Vec<[u32; 8]>,
    all_failed_spec: Vec<Vec<u32>>,
) -> (Vec<[u32; 8]>, Vec<Vec<u32>>, Vec<[u32; 8]>, Vec<Vec<u32>>) {
    let mut retry_keys = Vec::new();
    let mut retry_spec = Vec::new();
    let mut retry_failed_keys = Vec::new();
    let mut retry_failed_spec = Vec::new();
    if (!all_keys.is_empty() || !all_failed_keys.is_empty())
        && let Some(p) = keys_file
    {
        match crate::recordings::read_regular_capped(p, MAX_PIPELINE_LIST_BYTES) {
            Ok(b) => {
                let on_disk = pipeline_list(&b);
                let merged_keys =
                    merged_without_failed(on_disk.clone(), all_keys, &all_failed_keys);
                if merged_keys != on_disk {
                    let bytes: Vec<u8> = merged_keys
                        .iter()
                        .flat_map(|k| k.iter().flat_map(|w| w.to_le_bytes()))
                        .collect();
                    if write_cache_atomic(p, &bytes).is_err() {
                        retry_keys = merged_keys;
                        retry_failed_keys = all_failed_keys;
                    }
                }
            }
            Err(crate::recordings::ReadCappedError::Io(e))
                if e.kind() == std::io::ErrorKind::NotFound =>
            {
                let merged_keys = merged_without_failed(Vec::new(), all_keys, &all_failed_keys);
                if !merged_keys.is_empty() {
                    let bytes: Vec<u8> = merged_keys
                        .iter()
                        .flat_map(|k| k.iter().flat_map(|w| w.to_le_bytes()))
                        .collect();
                    if write_cache_atomic(p, &bytes).is_err() {
                        retry_keys = merged_keys;
                        retry_failed_keys = all_failed_keys;
                    }
                }
            }
            Err(_) => {
                // Never treat a transient I/O error or oversized-file error as empty, which would
                // wipe existing saved pipeline keys; stash for retry instead.
                retry_keys = all_keys;
                retry_failed_keys = all_failed_keys;
            }
        }
    }
    if (!all_spec.is_empty() || !all_failed_spec.is_empty())
        && let Some(p) = spec_file
    {
        let (_, mark) = melee_gpu::Renderer::specialized_key_format();
        match crate::recordings::read_regular_capped(p, MAX_PIPELINE_LIST_BYTES) {
            Ok(b) => {
                let on_disk_spec = specialized_list(&b);
                let merged_spec =
                    merged_without_failed(on_disk_spec.clone(), all_spec, &all_failed_spec);
                if merged_spec != on_disk_spec {
                    let specialized: Vec<u8> = std::iter::once(mark)
                        .chain(merged_spec.iter().flatten().copied())
                        .flat_map(u32::to_le_bytes)
                        .collect();
                    if write_cache_atomic(p, &specialized).is_err() {
                        retry_spec = merged_spec;
                        retry_failed_spec = all_failed_spec;
                    }
                }
            }
            Err(crate::recordings::ReadCappedError::Io(e))
                if e.kind() == std::io::ErrorKind::NotFound =>
            {
                let merged_spec = merged_without_failed(Vec::new(), all_spec, &all_failed_spec);
                if !merged_spec.is_empty() {
                    let specialized: Vec<u8> = std::iter::once(mark)
                        .chain(merged_spec.iter().flatten().copied())
                        .flat_map(u32::to_le_bytes)
                        .collect();
                    if write_cache_atomic(p, &specialized).is_err() {
                        retry_spec = merged_spec;
                        retry_failed_spec = all_failed_spec;
                    }
                }
            }
            Err(_) => {
                retry_spec = all_spec;
                retry_failed_spec = all_failed_spec;
            }
        }
    }
    (retry_keys, retry_spec, retry_failed_keys, retry_failed_spec)
}

/// Keeps the tiny pipeline key lists (`pipelines.bin`, `specialized-pipelines.bin`) without
/// synchronously serializing the driver cache (`driver-pipelines.bin`), which is flushed
/// automatically when background compilation goes idle and again at [`save_driver_cache`]. If the
/// directory lock is contended, newly compiled keys are stashed in memory and persisted on the
/// next uncontended save or at process exit. Callers pass `prune_failed = false` when the GPU
/// device is lost (checked after draining the renderer) so transient device-lost compile panics
/// never prune healthy keys from disk.
pub fn save_lists_with_prune(r: &melee_gpu::Renderer, prune_failed: bool) -> Option<String> {
    let stats = r.specialized_stats();
    let summary = (stats.pipelines > 0).then(|| stats.to_string());
    if let Some(s) = &summary {
        eprintln!("specialized shaders: {s}");
    }
    let (failed_keys, failed_spec) = if prune_failed {
        (r.failed_pipeline_keys(), r.failed_specialized_keys())
    } else {
        (Vec::new(), Vec::new())
    };
    persist_lists(
        r.pipeline_keys(),
        r.specialized_keys(),
        failed_keys,
        failed_spec,
        std::time::Duration::ZERO,
    );
    summary
}

/// Flushes any remaining in-memory driver pipeline cache to `driver-pipelines.bin` at process exit
/// (an instant no-op when idle release already saved and dropped it) and flushes any stashed
/// pipeline keys with a brief bounded lock retry so transient cross-process contention at exit
/// does not drop newly compiled keys.
pub fn save_driver_cache(gpu: &Gpu) {
    let has_pending = {
        let pending = PENDING_LISTS.lock().unwrap_or_else(|e| e.into_inner());
        !pending.keys.is_empty()
            || !pending.specialized.is_empty()
            || !pending.failed_keys.is_empty()
            || !pending.failed_specialized.is_empty()
    };
    if has_pending {
        persist_lists(
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            std::time::Duration::from_millis(50),
        );
    }
    gpu.flush_and_release_pipeline_cache();
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::channel::env;

    /// The shipped list is one this build reads whole: its mark is this build's (a change to
    /// what a TEV configuration holds changes the mark, and this fails until the list is made
    /// again with `tools/bench/collect-pipelines.sh`), every entry is one the renderer takes, none
    /// twice, and it stays small.
    #[test]
    fn the_shipped_list_is_one_this_build_reads() {
        let (n, mark) = melee_gpu::Renderer::specialized_key_format();
        let w = words(SHIPPED_SPECIALIZED);
        assert_eq!(
            w.first(),
            Some(&mark),
            "the shipped list is another build's: make it again (tools/bench/collect-pipelines.sh)"
        );
        assert_eq!((w.len() - 1) % n, 0, "a whole number of entries");
        let entries = specialized_list(SHIPPED_SPECIALIZED);
        assert!(entries.len() > 500, "{} entries", entries.len());
        let unread = entries
            .iter()
            .filter(|e| !melee_gpu::Renderer::reads_specialized_entry(e))
            .count();
        assert_eq!(unread, 0, "entries this build doesn't read");
        let distinct: std::collections::HashSet<&Vec<u32>> = entries.iter().collect();
        assert_eq!(distinct.len(), entries.len(), "an entry twice");
        let keys = pipeline_list(SHIPPED_PIPELINES);
        assert_eq!(SHIPPED_PIPELINES.len() % 32, 0);
        assert!(!keys.is_empty());
        assert!(keys.iter().all(melee_gpu::Renderer::reads_pipeline_key));
        let bytes = SHIPPED_SPECIALIZED.len() + SHIPPED_PIPELINES.len();
        assert!(bytes < 2 << 20, "{bytes} bytes");
        for ruleset in [Ruleset::Slippi, Ruleset::Vanilla] {
            let (spec, uber) = first_run_indices(SHIPPED_FIRST_RUN, ruleset);
            assert!(
                !spec.is_empty(),
                "{ruleset:?} has no startup specialized indices"
            );
            assert!(!uber.is_empty(), "{ruleset:?} has no startup uber indices");
            let spec_set: std::collections::HashSet<usize> = spec.iter().copied().collect();
            assert_eq!(
                spec_set.len(),
                spec.len(),
                "{ruleset:?} duplicate startup index"
            );
            assert!(
                spec.iter().all(|&i| i < entries.len()),
                "{ruleset:?} startup index out of range"
            );
            let uber_set: std::collections::HashSet<usize> = uber.iter().copied().collect();
            assert_eq!(
                uber_set.len(),
                uber.len(),
                "{ruleset:?} duplicate uber index"
            );
            assert!(
                uber.iter().all(|&i| i < keys.len()),
                "{ruleset:?} uber index out of range"
            );
        }
    }

    /// Parsing `first-run.txt` and picking per-ruleset startup entries puts each ruleset's own
    /// pipelines first and caps `boot_head` to at most [`BOOT_HEAD`] and the ruleset's list.
    #[test]
    fn first_run_indices_parse_and_pick_per_ruleset() {
        let sample = "# comment\nslippi 0 1 2 3\nvanilla 10 11\nslippi_uber 0 2\nvanilla_uber 1\n";
        assert_eq!(
            first_run_indices(sample, Ruleset::Slippi),
            (vec![0, 1, 2, 3], vec![0, 2])
        );
        assert_eq!(
            first_run_indices(sample, Ruleset::Vanilla),
            (vec![10, 11], vec![1])
        );
        assert_eq!(pick_indices(&[10, 20, 30], &[2, 0, 99]), vec![30, 10]);
        assert_eq!(boot_head_from(sample, Ruleset::Slippi, true), 4);
        assert_eq!(boot_head_from(sample, Ruleset::Vanilla, true), 2);
        assert_eq!(boot_head_from(sample, Ruleset::Vanilla, false), BOOT_HEAD);
        assert_eq!(boot_head_with(Ruleset::Slippi, true), BOOT_HEAD);
        assert_eq!(
            boot_head_with(Ruleset::Vanilla, true),
            BOOT_HEAD.min(
                first_run_indices(SHIPPED_FIRST_RUN, Ruleset::Vanilla)
                    .0
                    .len()
            )
        );
        assert_eq!(boot_head_with(Ruleset::Vanilla, false), BOOT_HEAD);
    }

    /// A power-on's renderer (`booting`) holds its lists back while the console boots, letting
    /// only that ruleset's first `boot_head` specialized pipelines through (even while the
    /// transforms hold the lists too), and releases the rest when the hold drops. Skips without
    /// a hardware GPU or on GL.
    #[test]
    fn a_power_on_s_renderer_holds_its_lists_while_the_console_boots() {
        let Some(gpu) = crate::present::Gpu::for_tests() else {
            eprintln!("skipped: no hardware GPU");
            return;
        };
        if melee_gpu::TevMode::for_device(&gpu.device) != melee_gpu::TevMode::Async {
            eprintln!("skipped: shader threads don't run here");
            return;
        }
        for ruleset in [Ruleset::Slippi, Ruleset::Vanilla] {
            let head = boot_head_with(ruleset, true);
            let mut r = gpu.renderer(1, 1, crate::present::Aspect::GAME);
            let release_transforms = r.hold_transforms(std::time::Duration::from_secs(600));
            r.make_ahead();
            let held = r.hold_lists_after(head);
            warm_with_lists(
                &mut r,
                Some(ruleset),
                &[],
                &[],
                ShippedMode::Head(SHIPPED_WARM_HEAD),
            );
            assert!(r.lists_held(), "{ruleset:?}: lists should be held");
            let start = std::time::Instant::now();
            while (r.specialized_stats().made as usize) < head {
                r.collect_specialized();
                assert!(
                    start.elapsed().as_secs() < 120,
                    "{ruleset:?}: only {} of {head} startup pipelines made while held",
                    r.specialized_stats().made
                );
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            // Even once transforms finish, the boot hold keeps the rest back.
            drop(release_transforms);
            while !r.made_ahead() {
                assert!(start.elapsed().as_secs() < 120, "transforms never finished");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert!(
                r.lists_held(),
                "{ruleset:?}: boot hold should remain after transforms finish"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
            r.collect_specialized();
            assert_eq!(
                r.specialized_stats().made as usize,
                head,
                "{ruleset:?}: made more than boot_head ({head}) pipelines while held"
            );
            drop(held);
            assert!(
                !r.lists_held(),
                "{ruleset:?}: lists should release when boot hold drops"
            );
        }
        // Switching rulesets (saved list from Slippi, booting Vanilla) keeps the saved list
        // intact without polluting it with Vanilla's unlisted startup entries.
        let shipped = specialized_list(SHIPPED_SPECIALIZED);
        let (slippi_idx, _) = first_run_indices(SHIPPED_FIRST_RUN, Ruleset::Slippi);
        let slippi_saved = pick_indices(&shipped, &slippi_idx);
        let mut r = gpu.renderer(1, 1, crate::present::Aspect::GAME);
        let vanilla_head = boot_head_with(Ruleset::Vanilla, true);
        let held = r.hold_lists_after(vanilla_head);
        warm_with_lists(
            &mut r,
            Some(Ruleset::Vanilla),
            &[],
            &slippi_saved,
            ShippedMode::Head(SHIPPED_WARM_HEAD),
        );
        let start = std::time::Instant::now();
        while (r.specialized_stats().made as usize) < vanilla_head {
            r.collect_specialized();
            assert!(start.elapsed().as_secs() < 120);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(
            r.specialized_keys().len(),
            slippi_saved.len(),
            "Vanilla's unlisted startup head should not pollute Slippi's saved list"
        );
        drop(held);
    }

    /// The shipped list starts with what a player's first run draws first: the specialized and
    /// uber pipelines Melee asks for from power-on through its title and attract mode under both
    /// rulesets, idle, are the list's first entries, so the boot makes them before its first
    /// frame (docs/player.md, "Waits at startup"). Before, the first four were its 433rd to 436th
    /// and the first frames waited 2.1 s for them. The same whether or not the fast renderer's
    /// transforms are made by the first frames, each forced here: frames drawn while they aren't
    /// (built on the CPU, `melee_gpu::Renderer::cpu_frame`) asked for 7 pipelines the list
    /// doesn't hold, on a machine slow enough to need them most (a merge check under load).
    /// Skips without the disc or a hardware GPU.
    #[test]
    fn the_shipped_list_starts_with_a_first_run_s_pipelines() {
        crate::on_game_stack(|| {
            let Ok(disc) = std::env::var("SSBM_DISC") else {
                melee_local_data::skip!("skipped: no disc");
                return;
            };
            let Some(gpu) = crate::present::Gpu::for_tests() else {
                eprintln!("skipped: no hardware GPU");
                return;
            };
            if !(gpu.device.features()).contains(wgpu::Features::SHADER_EARLY_DEPTH_TEST) {
                // The list holds early z's pipelines (Vulkan's); elsewhere draws ask for others.
                eprintln!("skipped: draws here don't test depth early");
                return;
            }
            let shipped = specialized_list(SHIPPED_SPECIALIZED);
            let shipped_uber = pipeline_list(SHIPPED_PIPELINES);
            for transforms_made in [true, false] {
                first_run_s_pipelines(&disc, &gpu, &shipped, &shipped_uber, transforms_made);
            }
        });
    }

    /// [`the_shipped_list_starts_with_a_first_run_s_pipelines`] with the transforms made before
    /// the first frame, or held back throughout.
    fn first_run_s_pipelines(
        disc: &str,
        gpu: &crate::present::Gpu,
        shipped: &[Vec<u32>],
        shipped_uber: &[[u32; 8]],
        transforms_made: bool,
    ) {
        let case = if transforms_made {
            "the transforms made"
        } else {
            "the transforms held back"
        };
        let rest = [melee_sim::input::pad::PadStatus::default(); 4];
        let (mut asked, mut asked_uber) = (Vec::new(), Vec::new());
        for ruleset in [
            melee_sim::game::state::Ruleset::Slippi,
            melee_sim::game::state::Ruleset::Vanilla,
        ] {
            let mut args = crate::parse_args_from(Vec::new()).expect("the defaults");
            args.disc = disc.to_owned();
            args.mute = true;
            args.bench = Some(0);
            args.ruleset = ruleset;
            let mut s = crate::Session::power_on(&args, None, None, None).expect("power-on");
            // A renderer with no list: it asks for each pipeline as its draws first need it.
            let mut r = gpu.renderer(1, 1, crate::present::Aspect::GAME);
            let release = if transforms_made {
                r.make_ahead();
                let start = std::time::Instant::now();
                while !r.made_ahead() {
                    assert!(start.elapsed().as_secs() < 120, "the transforms never made");
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                None
            } else {
                Some(r.hold_transforms(std::time::Duration::from_secs(600)))
            };
            let mut r = crate::gpu_for(r, false, true);
            let mut frames = melee_render::frame::Frames::new();
            frames.space.load_dol(&s.dol);
            for _ in 0..1800 {
                let f = s.tick(rest);
                if !f.draws.is_empty() {
                    r.draw(&mut frames, s.game(), s.data(), &f.draws, None);
                }
                s.recycle(f);
            }
            let r = r.into_renderer();
            let made = r.made_ahead();
            let rs_asked = r.specialized_keys();
            let rs_uber = r.pipeline_keys();
            // Made now, before dropping the renderer (and before any asserting panic could drop
            // `r` ahead of `release` and block on the 600 s hold).
            drop(release);
            drop(r);
            assert_eq!(made, transforms_made, "{case}");
            let (rs_spec_idx, rs_uber_idx) = first_run_indices(SHIPPED_FIRST_RUN, ruleset);
            let rs_places: Vec<Option<usize>> = rs_asked
                .iter()
                .map(|e| shipped.iter().position(|s| s == e))
                .collect();
            assert!(
                rs_places
                    .iter()
                    .all(|p| p.is_some_and(|p| rs_spec_idx.contains(&p))),
                "{case} ({ruleset:?}): idle power-on pipelines aren't all in first-run.txt ({rs_spec_idx:?}): at {rs_places:?}"
            );
            if ruleset == Ruleset::Vanilla {
                let vanilla_head = boot_head_with(Ruleset::Vanilla, true);
                assert!(
                    rs_asked.len() <= vanilla_head,
                    "{case} (Vanilla): {} asked exceeds boot_head {}",
                    rs_asked.len(),
                    vanilla_head
                );
            }
            let rs_uber_places: Vec<Option<usize>> = rs_uber
                .iter()
                .map(|k| shipped_uber.iter().position(|s| s == k))
                .collect();
            assert!(
                rs_uber_places
                    .iter()
                    .all(|p| p.is_some_and(|p| rs_uber_idx.contains(&p))),
                "{case} ({ruleset:?}): idle power-on uber pipelines aren't all in first-run.txt ({rs_uber_idx:?}): at {rs_uber_places:?}"
            );
            asked.extend(rs_asked);
            asked_uber.extend(rs_uber);
        }
        {
            let at = |e: &Vec<u32>| shipped.iter().position(|s| s == e);
            let places: Vec<Option<usize>> = asked.iter().map(at).collect();
            assert!(asked.len() >= 10, "{case}: {} asked for", asked.len());
            // Each ruleset's first boot asks for a few more than these, which are listed later.
            let head = asked.len() + 8;
            assert!(
                places.iter().all(|p| p.is_some_and(|p| p < head)),
                "{case}: the first run's pipelines aren't the shipped list's first {head}: at {places:?}"
            );
            let uber: Vec<Option<usize>> = (asked_uber.iter())
                .map(|k| shipped_uber.iter().position(|s| s == k))
                .collect();
            assert!(
                uber.iter()
                    .all(|p| p.is_some_and(|p| p < asked_uber.len() + 2)),
                "{case}: the first run's uber pipelines aren't the shipped list's first: at {uber:?}"
            );
        }
    }

    /// A list from another build (its mark not this build's) is left out whole; a list cut
    /// short keeps its whole entries.
    #[test]
    fn a_list_from_another_build_is_left_out() {
        let (n, mark) = melee_gpu::Renderer::specialized_key_format();
        let entry: Vec<u32> = specialized_list(SHIPPED_SPECIALIZED)[0].clone();
        let list = |m: u32, entries: usize, cut: usize| -> Vec<u8> {
            let mut w = vec![m];
            for _ in 0..entries {
                w.extend_from_slice(&entry);
            }
            let mut b: Vec<u8> = w.iter().flat_map(|w| w.to_le_bytes()).collect();
            b.truncate(b.len() - cut);
            b
        };
        assert_eq!(specialized_list(&list(mark, 3, 0)).len(), 3);
        assert_eq!(specialized_list(&list(mark, 3, 6)).len(), 2);
        assert!(specialized_list(&list(mark ^ 1, 3, 0)).is_empty());
        assert!(specialized_list(&list(mark, 0, 0)).is_empty());
        assert!(specialized_list(&[]).is_empty());
        assert_eq!(entry.len(), n);
    }

    /// An uber pipeline list with an unreadable or wrong-mark entry (e.g. corrupt or from
    /// another build's format) is discarded whole; a truncated valid list keeps its whole entries.
    #[test]
    fn unreadable_uber_pipeline_list_is_discarded() {
        let valid = pipeline_list(SHIPPED_PIPELINES);
        assert!(!valid.is_empty());
        let first = valid[0];
        let mut raw: Vec<u8> = [first, first]
            .iter()
            .flat_map(|k| k.iter().flat_map(|w| w.to_le_bytes()))
            .collect();
        assert_eq!(pipeline_list(&raw).len(), 2);
        // Truncating a trailing partial entry keeps the whole entry before it.
        raw.truncate(raw.len() - 7);
        assert_eq!(pipeline_list(&raw).len(), 1);
        // Corrupting the per-entry format mark discards the whole list.
        let mut bad = first;
        bad[7] ^= 1;
        let bad_bytes: Vec<u8> = [first, bad]
            .iter()
            .flat_map(|k| k.iter().flat_map(|w| w.to_le_bytes()))
            .collect();
        assert!(pipeline_list(&bad_bytes).is_empty());
        // Prepending an unexpected 4-byte header shifts entries and is discarded cleanly.
        let mut shifted = vec![0xDE, 0xAD, 0xBE, 0xEF];
        shifted.extend_from_slice(&SHIPPED_PIPELINES[..64.min(SHIPPED_PIPELINES.len())]);
        assert!(pipeline_list(&shifted).is_empty());
        assert!(pipeline_list(&[]).is_empty());
    }

    /// Saving keeps what's saved and adds what the renderer asked for that isn't, in order: the
    /// menus' renderer saving after a match's keeps the match's.
    #[test]
    fn saving_adds_to_the_saved_list() {
        let saved = vec![vec![1, 2], vec![3, 4], vec![5, 6]];
        let ours = vec![vec![1, 2], vec![7, 8], vec![5, 6], vec![9, 10]];
        assert_eq!(
            merged(saved, ours),
            vec![vec![1, 2], vec![3, 4], vec![5, 6], vec![7, 8], vec![9, 10]]
        );
        assert_eq!(
            merged(Vec::new(), vec![[2; 8], [1; 8]]),
            vec![[2; 8], [1; 8]]
        );
    }

    #[test]
    fn a_dev_build_keeps_its_own_caches() {
        let windows = env(&[("LOCALAPPDATA", "LA"), ("HOME", "H")]);
        let elsewhere = env(&[("HOME", "H")]);
        let xdg = env(&[("XDG_CACHE_HOME", "X")]);
        let cache = |b: &str, f: &str| Some(Path::new(b).join(f));
        assert_eq!(
            dir_of(Channel::Stable, false, &windows),
            cache("LA", "melee-hd")
        );
        assert_eq!(
            dir_of(Channel::Local, false, &windows),
            cache("LA", "melee-hd")
        );
        assert_eq!(
            dir_of(Channel::Dev, false, &windows),
            cache("LA", "melee-hd-dev")
        );
        assert_eq!(
            dir_of(Channel::Dev, false, &xdg),
            cache("X", "melee-hd-dev")
        );
        assert_eq!(
            dir_of(Channel::Dev, false, &elsewhere),
            Some(Path::new("H").join(".cache").join("melee-hd-dev"))
        );
        // MELEE_HD_SETTINGS names the settings folder only.
        let named = env(&[("MELEE_HD_SETTINGS", "S"), ("LOCALAPPDATA", "LA")]);
        assert_eq!(
            dir_of(Channel::Dev, false, &named),
            cache("LA", "melee-hd-dev")
        );
        assert_eq!(dir_of(Channel::Dev, false, env(&[])), None);
        // MELEE_HD_CACHE names the cache folder itself.
        let cache = env(&[("MELEE_HD_CACHE", "C"), ("LOCALAPPDATA", "LA")]);
        assert_eq!(
            dir_of(Channel::Dev, false, &cache),
            Some(PathBuf::from("C"))
        );
        assert_eq!(dir_of(Channel::Dev, true, &cache), Some(PathBuf::from("C")));
    }

    /// macOS keeps them in `~/Library/Caches`, whatever XDG's variables say.
    #[test]
    fn macos_keeps_caches_in_library_caches() {
        let caches = |f: &str| Some(Path::new("H").join("Library").join("Caches").join(f));
        let xdg = env(&[("HOME", "H"), ("XDG_CACHE_HOME", "X")]);
        assert_eq!(dir_of(Channel::Stable, true, &xdg), caches("melee-hd"));
        assert_eq!(dir_of(Channel::Dev, true, &xdg), caches("melee-hd-dev"));
        assert_eq!(dir_of(Channel::Dev, true, env(&[])), None);
    }

    /// Tests never read or write the developer's saved pipeline lists or driver cache, and leave
    /// the shipped list out unless `MELEE_SHIPPED_PIPELINES` opts in.
    #[test]
    fn tests_skip_developer_lists_and_shipped_list_by_default() {
        assert!(lists_dir().is_none());
        assert!(keys_path().is_none());
        assert!(driver_path().is_none());
        assert!(specialized_path().is_none());
        if std::env::var_os("MELEE_SHIPPED_PIPELINES").is_none() {
            assert!(!use_shipped());
        }
    }

    #[test]
    fn write_cache_atomic_replaces_cleans_up_and_handles_concurrency() {
        let dir =
            std::env::temp_dir().join(format!("melee-hd-cache-atomic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("nested").join("driver-pipelines.bin");

        write_cache_atomic(&path, b"first").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"first");
        write_cache_atomic(&path, b"second-payload").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"second-payload");

        // Renaming onto an existing directory fails and leaves no temp file behind.
        let as_dir = dir.join("nested").join("occupied");
        std::fs::create_dir(&as_dir).unwrap();
        assert!(write_cache_atomic(&as_dir, b"nope").is_err());

        // Concurrent writers use distinct temp names and leave no stray temp files.
        let threads: Vec<_> = (0..4)
            .map(|i| {
                let p = path.clone();
                std::thread::spawn(move || {
                    for j in 0..8 {
                        let payload = format!("writer-{i}-{j}");
                        let _ = write_cache_atomic(&p, payload.as_bytes());
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let leftover: Vec<_> = std::fs::read_dir(dir.join("nested"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .filter(|n| n.to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftover.is_empty(), "leftover temp files: {leftover:?}");

        // Stale `.tmp` files from another PID are swept while same-PID, fresh, and unrelated files
        // remain untouched.
        let nested = dir.join("nested");
        let stale_other = nested.join(".driver-pipelines.bin.99999999.0.tmp");
        let same_pid = nested.join(format!(
            ".driver-pipelines.bin.{}.0.tmp",
            std::process::id()
        ));
        let unrelated = nested.join(".other.bin.99999999.0.tmp");
        std::fs::write(&stale_other, b"old").unwrap();
        std::fs::write(&same_pid, b"mine").unwrap();
        std::fs::write(&unrelated, b"other").unwrap();
        let now = std::time::SystemTime::now();
        // Before STALE_TMP_AGE, none are swept.
        sweep_stale_cache_tmps(
            &nested,
            std::ffi::OsStr::new("driver-pipelines.bin"),
            std::process::id(),
            now,
        );
        assert!(stale_other.is_file() && same_pid.is_file() && unrelated.is_file());
        // After STALE_TMP_AGE, only the other-PID temp for this target is swept.
        sweep_stale_cache_tmps(
            &nested,
            std::ffi::OsStr::new("driver-pipelines.bin"),
            std::process::id(),
            now + STALE_TMP_AGE + std::time::Duration::from_secs(5),
        );
        assert!(!stale_other.exists());
        assert!(same_pid.is_file() && unrelated.is_file());

        // `lock_list_dir` is non-blocking so a contended lock never stalls a renderer switch.
        let held = lock_list_dir(&dir).expect("acquire initial pipelines lock");
        assert!(
            lock_list_dir(&dir).is_err(),
            "contended lock_list_dir must return Err immediately instead of blocking"
        );
        drop(held);
        assert!(
            lock_list_dir(&dir).is_ok(),
            "lock_list_dir must succeed again once the lock is released"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_merged_lists_prunes_failed_keys_from_disk() {
        let dir = std::env::temp_dir().join(format!(
            "melee-hd-prune-failed-lists-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let keys_file = dir.join("pipelines.bin");
        let spec_file = dir.join("specialized-pipelines.bin");

        let shipped_uber = pipeline_list(SHIPPED_PIPELINES);
        let shipped_spec = specialized_list(SHIPPED_SPECIALIZED);
        assert!(shipped_uber.len() >= 2 && shipped_spec.len() >= 2);
        let (k1, k2) = (shipped_uber[0], shipped_uber[1]);
        let (s1, s2) = (shipped_spec[0].clone(), shipped_spec[1].clone());

        let retry = write_merged_lists(
            Some(&keys_file),
            Some(&spec_file),
            vec![k1, k2],
            vec![s1.clone(), s2.clone()],
            Vec::new(),
            Vec::new(),
        );
        assert!(retry.0.is_empty() && retry.1.is_empty());
        assert_eq!(
            pipeline_list(&std::fs::read(&keys_file).unwrap()),
            vec![k1, k2]
        );
        assert_eq!(
            specialized_list(&std::fs::read(&spec_file).unwrap()),
            vec![s1.clone(), s2.clone()]
        );

        // Report k1 and s1 as failed: persisted files must prune them even when no new keys are
        // added.
        let retry = write_merged_lists(
            Some(&keys_file),
            Some(&spec_file),
            Vec::new(),
            Vec::new(),
            vec![k1],
            vec![s1],
        );
        assert!(
            retry.0.is_empty() && retry.1.is_empty() && retry.2.is_empty() && retry.3.is_empty()
        );
        assert_eq!(pipeline_list(&std::fs::read(&keys_file).unwrap()), vec![k2]);
        assert_eq!(
            specialized_list(&std::fs::read(&spec_file).unwrap()),
            vec![s2]
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn classify_try_lock_only_falls_back_unlocked_on_unsupported() {
        let dir = std::env::temp_dir().join(format!("melee-hd-lock-class-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(".pipelines.lock");
        let open = || {
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)
                .unwrap()
        };

        assert!(matches!(classify_try_lock(open(), Ok(())), Ok(Some(_))));
        assert!(classify_try_lock(open(), Err(std::fs::TryLockError::WouldBlock)).is_err());
        assert!(matches!(
            classify_try_lock(
                open(),
                Err(std::fs::TryLockError::Error(std::io::Error::new(
                    std::io::ErrorKind::Unsupported,
                    "no flock",
                )))
            ),
            Ok(None)
        ));
        assert!(
            classify_try_lock(
                open(),
                Err(std::fs::TryLockError::Error(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "eacces",
                )))
            )
            .is_err()
        );
        assert!(
            classify_try_lock(
                open(),
                Err(std::fs::TryLockError::Error(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    "eintr",
                )))
            )
            .is_err()
        );
        #[cfg(unix)]
        {
            assert!(matches!(
                classify_try_lock(
                    open(),
                    Err(std::fs::TryLockError::Error(
                        std::io::Error::from_raw_os_error(libc::ENOTSUP)
                    ))
                ),
                Ok(None)
            ));
            assert_eq!(
                classify_try_lock(
                    open(),
                    Err(std::fs::TryLockError::Error(
                        std::io::Error::from_raw_os_error(libc::ENOLCK)
                    ))
                )
                .err(),
                Some(LockFail::NoLocks)
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_merged_lists_stashes_on_non_not_found_read_error() {
        let dir = std::env::temp_dir().join(format!(
            "melee-hd-pipelines-read-err-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let keys_dir = dir.join("pipelines.bin");
        // Make `pipelines.bin` a directory so `read_regular_capped` fails with `NotRegular`.
        std::fs::create_dir_all(&keys_dir).unwrap();
        let sample = pipeline_list(SHIPPED_PIPELINES);
        assert!(!sample.is_empty());
        let (retry_keys, retry_spec, _, _) = write_merged_lists(
            Some(&keys_dir),
            None,
            vec![sample[0]],
            Vec::new(),
            Vec::new(),
            Vec::new(),
        );
        assert_eq!(retry_keys, vec![sample[0]]);
        assert!(retry_spec.is_empty());
        assert!(
            keys_dir.is_dir(),
            "existing path must not be wiped on read error"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `MELEE_SHIPPED_PIPELINES` defaults to the compact startup head outside tests, off in tests,
    /// and accepts `0`/`off`, `1`/`on`, explicit integer heads, and `all`/`full`.
    #[test]
    fn shipped_mode_parses_env_and_defaults_cleanly() {
        assert_eq!(shipped_mode_from(None, true), ShippedMode::Off);
        assert_eq!(
            shipped_mode_from(None, false),
            ShippedMode::Head(SHIPPED_WARM_HEAD)
        );
        for off in ["0", "off", "OFF", "false"] {
            assert_eq!(shipped_mode_from(Some(off), false), ShippedMode::Off);
        }
        for on in ["1", "on", "ON", "true", "unexpected"] {
            assert_eq!(
                shipped_mode_from(Some(on), true),
                ShippedMode::Head(SHIPPED_WARM_HEAD)
            );
        }
        assert_eq!(shipped_mode_from(Some("200"), true), ShippedMode::Head(200));
        for all in ["all", "ALL", "full"] {
            assert_eq!(shipped_mode_from(Some(all), true), ShippedMode::All);
        }
    }

    /// Default warm-up caps shipped specialized pipelines to the compact startup head (instead of
    /// eagerly compiling the entire corpus) while still warming every user-saved pipeline.
    #[test]
    fn warm_with_lists_caps_shipped_warmup_to_compact_head() {
        let Some(gpu) = crate::present::Gpu::for_tests() else {
            eprintln!("skipped: no hardware GPU");
            return;
        };
        if melee_gpu::TevMode::for_device(&gpu.device) != melee_gpu::TevMode::Async {
            eprintln!("skipped: shader threads don't run here");
            return;
        }
        let shipped = specialized_list(SHIPPED_SPECIALIZED);
        assert!(
            shipped.len() > SHIPPED_WARM_HEAD,
            "shipped corpus ({}) should exceed SHIPPED_WARM_HEAD ({SHIPPED_WARM_HEAD})",
            shipped.len()
        );
        // Saved entry taken from the tail of the corpus (beyond SHIPPED_WARM_HEAD).
        let tail_saved = vec![shipped.last().unwrap().clone()];

        // Default compact head: warms <= SHIPPED_WARM_HEAD shipped + all saved tail entries.
        let mut r = gpu.renderer(1, 1, crate::present::Aspect::GAME);
        let held = r.hold_lists();
        warm_with_lists(
            &mut r,
            Some(Ruleset::Slippi),
            &[],
            &tail_saved,
            ShippedMode::Head(SHIPPED_WARM_HEAD),
        );
        let queued_head = r.specialized_stats().pipelines;
        assert_eq!(
            queued_head,
            SHIPPED_WARM_HEAD + tail_saved.len(),
            "default warm-up must cap shipped entries to SHIPPED_WARM_HEAD plus user-saved entries"
        );
        assert_eq!(r.specialized_keys().len(), tail_saved.len());
        drop(r);
        drop(held);

        // `Off` warms only user-saved pipelines and zero shipped entries.
        let mut r_off = gpu.renderer(1, 1, crate::present::Aspect::GAME);
        let held_off = r_off.hold_lists();
        warm_with_lists(
            &mut r_off,
            Some(Ruleset::Slippi),
            &[],
            &tail_saved,
            ShippedMode::Off,
        );
        assert_eq!(r_off.specialized_stats().pipelines, tail_saved.len());
        drop(r_off);
        drop(held_off);
    }

    /// `save_driver_bytes_to` skips redundant disk writes when the driver cache bytes match the
    /// last loaded/saved signature, and writes whenever bytes change or the file is absent.
    #[test]
    fn save_driver_bytes_deduplicates_unchanged_cache_writes() {
        let dir =
            std::env::temp_dir().join(format!("melee-hd-driver-sig-dedup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("driver-pipelines.bin");
        let sig = std::sync::Mutex::new(None);

        assert!(save_driver_bytes_to(&path, b"cache-v1", &sig));
        assert_eq!(std::fs::read(&path).unwrap(), b"cache-v1");
        assert!(
            !save_driver_bytes_to(&path, b"cache-v1", &sig),
            "identical bytes with existing file must skip rewrite"
        );
        assert!(
            save_driver_bytes_to(&path, b"cache-v2-grown", &sig),
            "changed bytes must write"
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"cache-v2-grown");
        // Removing the file externally forces a rewrite even with the same signature.
        std::fs::remove_file(&path).unwrap();
        assert!(save_driver_bytes_to(&path, b"cache-v2-grown", &sig));
        assert_eq!(std::fs::read(&path).unwrap(), b"cache-v2-grown");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
