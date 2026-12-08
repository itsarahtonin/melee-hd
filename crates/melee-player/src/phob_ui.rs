//! The PhobGCC workspace for GameCube adapter ports in the Controllers tab: Pass-through vs
//! Software PhobGCC mode (`melee_phob`, running on the adapter's thread), named profiles with
//! atomic persistence, interactive calibration, grouped parameter controls, and live diagnostic
//! views (Stick map with Melee zones, auto-triggered Snapback capture, and Triggers).
//!
//! Profiles are kept in the settings folder's `phob` folder as `NAME.txt`, and each adapter
//! port's mode/profile assignment is kept in `phob/ports.txt`; neither is in `settings.txt`.
//! This file is melee-hd's own (GPL-3.0-or-later): it only calls `melee_phob`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use melee_input::Adapter;
use melee_phob::diag::Sample;
use melee_phob::settings::{
    ANALOG_SCALER, CARDINAL_SNAPPING, SMOOTHING, SNAPBACK, TRIGGER_MODE, TRIGGER_OFFSET,
    WAVESHAPING,
};
use melee_phob::{Profile, Settings, WhichStick};

use crate::front::with_help;
use crate::text::Text;

/// The notches' names, counterclockwise from the right.
const NOTCH_NAMES: [Text; 16] = [
    Text::NotchRight,
    Text::NotchRightUpRight,
    Text::NotchUpRight,
    Text::NotchUpUpRight,
    Text::NotchUp,
    Text::NotchUpUpLeft,
    Text::NotchUpLeft,
    Text::NotchLeftUpLeft,
    Text::NotchLeft,
    Text::NotchLeftDownLeft,
    Text::NotchDownLeft,
    Text::NotchDownDownLeft,
    Text::NotchDown,
    Text::NotchDownDownRight,
    Text::NotchDownRight,
    Text::NotchRightDownRight,
];

/// The trigger modes' names, by 0-based mode (`melee_phob::settings::TRIGGER_MODES`' words).
const TRIGGER_MODE_NAMES: [Text; 9] = [
    Text::PhobTriggerMode1,
    Text::PhobTriggerMode2,
    Text::PhobTriggerMode3,
    Text::PhobTriggerMode4,
    Text::PhobTriggerMode5,
    Text::PhobTriggerMode6,
    Text::PhobTriggerMode7,
    Text::PhobTriggerMode8,
    Text::PhobTriggerMode9,
];

/// First 0-based trigger mode that uses the trigger offset (displayed modes 4–9).
const FIRST_OFFSET_MODE: i32 = 3;

/// The prompt for a calibration step.
pub fn prompt(cal: &melee_phob::Calibration) -> String {
    match cal.notch() {
        None => Text::PhobCentrePrompt.get().to_owned(),
        Some(n) if cal.measuring() && n % 2 == 1 => {
            Text::PhobNotchMaybe.with(&[("notch", &NOTCH_NAMES[n])])
        }
        Some(n) if cal.measuring() => Text::PhobNotch.with(&[("notch", &NOTCH_NAMES[n])]),
        Some(n) => Text::PhobAdjust.with(&[("notch", &NOTCH_NAMES[n])]),
    }
}

/// Which diagnostic view a port shows in the right pane.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum View {
    #[default]
    StickMap,
    Snapback,
    Triggers,
}

/// Which stick the Stick diagnostic view displays.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum DiagStick {
    #[default]
    Control,
    CStick,
}

/// Which axis the Snapback diagnostic view tracks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SnapbackAxis {
    #[default]
    StickX,
    StickY,
    CStickX,
    CStickY,
}

impl SnapbackAxis {
    const ALL: [(SnapbackAxis, Text); 4] = [
        (SnapbackAxis::StickX, Text::PhobAxisStickX),
        (SnapbackAxis::StickY, Text::PhobAxisStickY),
        (SnapbackAxis::CStickX, Text::PhobAxisCStickX),
        (SnapbackAxis::CStickY, Text::PhobAxisCStickY),
    ];

    fn extract(self, s: &Sample) -> (f32, f32) {
        match self {
            SnapbackAxis::StickX => (s.a_unfiltered[0], s.a[0] as f32),
            SnapbackAxis::StickY => (s.a_unfiltered[1], s.a[1] as f32),
            SnapbackAxis::CStickX => (s.c_unfiltered[0], s.c[0] as f32),
            SnapbackAxis::CStickY => (s.c_unfiltered[1], s.c[1] as f32),
        }
    }
}

/// Snapback graph display mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SnapbackMode {
    #[default]
    Capture,
    Live,
}

/// A captured 200 ms rim-to-neutral release trace for snapback analysis.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SnapbackCapture {
    /// Samples in chronological order: `(time_ms_from_window_start, raw, filtered)`.
    pub points: Vec<(f32, f32, f32)>,
    /// Sign of the rim deflection before release (`+1.0` or `-1.0`).
    pub release_dir: f32,
    /// Time offset (ms) in the window where the stick crossed into the neutral zone (`<= 23`).
    pub cross_ms: f32,
    /// Peak opposite-direction overshoot of the unfiltered stick after crossing into neutral.
    pub raw_overshoot: f32,
    /// Peak opposite-direction overshoot of the filtered output after crossing into neutral.
    pub out_overshoot: f32,
    /// Monotonic diagnostic sequence number of the trigger sample (neutral crossing).
    pub trigger_seq: u64,
    /// Whether the capture had full [`SNAPBACK_PRE_MS`] pre-trigger context when extracted.
    pub has_full_pre: bool,
}

impl SnapbackCapture {
    /// Total duration covered by `points` from the start of the capture window (ms).
    fn span_ms(&self) -> f32 {
        self.points.last().map_or(0.0, |p| p.0)
    }
}

/// Per-port diagnostic view UI state.
#[derive(Clone, Debug, Default)]
struct DiagViewState {
    view: View,
    stick: DiagStick,
    melee_zones: bool,
    snapback_axis: SnapbackAxis,
    snapback_mode: SnapbackMode,
    freeze: bool,
    last_capture: Option<SnapbackCapture>,
    frozen_live: Vec<Sample>,
    /// Reusable sample buffer + last observed ring sequence number so redraws with no new report
    /// skip copying the 1,000-sample ring completely.
    sample_buf: Vec<Sample>,
    sample_seq: u64,
    /// Last `(sample_seq, snapback_axis)` scanned by `update_snapback_capture`, plus reusable
    /// timestamp scratch so idle redraws neither allocate nor rescan the ring.
    last_snapback_scan: Option<(u64, SnapbackAxis)>,
    snapback_times: Vec<f32>,
}

/// A port's choice: Software PhobGCC on or Pass-through, and its assigned profile.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Port {
    on: bool,
    profile: String,
}

/// Snapshot of an active calibration step for rendering the left and right panes.
struct CalView {
    prompt: String,
    step: i32,
    stick: WhichStick,
    measuring: bool,
    undo_ok: bool,
}

/// Active rename session in the UI.
struct RenameState {
    /// `Some(port)` for an adapter port, `None` for the offline profile editor.
    target: Option<usize>,
    original: String,
    draft: String,
    error: Option<Text>,
}

/// Pending delete confirmation in the UI.
struct DeleteConfirm {
    target: Option<usize>,
    profile: String,
}

/// Pending profile persistence state for one profile, tracking which orthogonal sections
/// (`a` calibration, `c` calibration, `settings`) have unsaved local edits so retries merge
/// without clobbering orthogonal updates made by another player instance.
#[derive(Clone, Copy, Debug)]
struct PendingSave {
    retry_at: std::time::Instant,
    a: bool,
    c: bool,
    settings: bool,
    /// True while queued by an active slider drag so background flushes debounce until pointer
    /// release (or quiet pause).
    dragging: bool,
}

/// The PhobGCC workspace state: profiles, per-port assignments, and live diagnostic state.
pub struct PhobPanel {
    folder: PathBuf,
    ports: [Port; 4],
    profiles: BTreeMap<String, Profile>,
    /// Actual disk filename for each profile (normally `file_name(name)`, but preserves hand-named
    /// stems like `My.Profile.txt` so edits and deletions never split or resurrect files).
    disk_files: BTreeMap<String, String>,
    /// The processor's revision each port's profile was last absorbed into memory.
    saved: [u64; 4],
    /// Per-stick `(a_rev, c_rev)` counters last absorbed from each port so two ports sharing one
    /// profile merge their calibrated sticks independently without overwriting each other.
    saved_sticks: [(u64, u64); 4],
    /// Profiles with unsaved in-memory edits waiting for retry (keyed by profile name so
    /// switching/disabling a port never drops pending persistence), with next retry deadline and
    /// dirty-section mask.
    pending_saves: BTreeMap<String, PendingSave>,
    save_error: Option<Text>,
    renaming: Option<RenameState>,
    deleting: Option<DeleteConfirm>,
    diag: [DiagViewState; 4],
    /// Selected profile in the offline editor (when no adapter is connected).
    offline_profile: String,
}

impl Default for PhobPanel {
    fn default() -> PhobPanel {
        PhobPanel::load(crate::settings::folder().join("phob"))
    }
}

/// Canonicalizes a profile name into a filesystem-safe stem: letters, digits, spaces, `-`, and `_`
/// are kept, other characters become `_`, and leading/trailing spaces are trimmed.
pub(crate) fn canonical_name(raw: &str) -> String {
    let n: String = raw
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    n.trim().to_owned()
}

/// A profile's name as a file name: [`canonical_name`] followed by `.txt`.
fn file_name(name: &str) -> String {
    format!("{}.txt", canonical_name(name))
}

/// Whether `stem` is reserved (`"ports"`, or a Windows reserved device name `CON`, `PRN`, `AUX`,
/// `NUL`, `COM1`–`COM9`, `LPT1`–`LPT9`, case-insensitive).
fn is_reserved_stem(stem: &str) -> bool {
    if stem.eq_ignore_ascii_case("ports")
        || stem.eq_ignore_ascii_case("con")
        || stem.eq_ignore_ascii_case("prn")
        || stem.eq_ignore_ascii_case("aux")
        || stem.eq_ignore_ascii_case("nul")
    {
        return true;
    }
    let b = stem.as_bytes();
    b.len() == 4
        && matches!(b[3], b'1'..=b'9')
        && (b[..3].eq_ignore_ascii_case(b"com") || b[..3].eq_ignore_ascii_case(b"lpt"))
}

/// Sequence counter for unique temporary paths during two-step case-only profile renames.
static RENAME_SEQ: AtomicU64 = AtomicU64::new(0);

/// Refreshes `dst` with live diagnostic samples for `port` only when the ring sequence advances.
fn refresh_diag_samples(adapter: &Adapter, port: usize, seq: &mut u64, dst: &mut Vec<Sample>) {
    adapter.diag_samples_into(port, seq, dst);
}

/// Exclusive lockfile guarding two-step profile renames against concurrent player instances.
fn open_rename_lock(folder: &std::path::Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(folder.join(".rename.lock"))
}

fn parse_staged_rename(fname: &str, prefix: &str) -> Option<(String, String)> {
    let rest = fname.strip_prefix(prefix)?.strip_suffix(".tmp")?;
    let (tag, target) = rest.split_once("--")?;
    let has_txt_ext = std::path::Path::new(target)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("txt"));
    if tag.is_empty() || target.is_empty() || target.contains(['/', '\\']) || !has_txt_ext {
        return None;
    }
    Some((tag.to_owned(), target.to_owned()))
}

/// Recovers any profile stranded by a crash during [`PhobPanel::write_rename`]'s two-step
/// case-only fallback (between moving the original aside to `.rename-old-*` and installing
/// `.rename-new-*`), and cleans up stale rename backups whose destination is already present.
fn recover_interrupted_renames(folder: &std::path::Path) {
    let has_staged = std::fs::read_dir(folder).ok().is_some_and(|dir| {
        dir.flatten().any(|e| {
            e.file_name().to_str().is_some_and(|name| {
                parse_staged_rename(name, ".rename-old-").is_some()
                    || parse_staged_rename(name, ".rename-new-").is_some()
            })
        })
    });
    if !has_staged {
        return;
    }
    // Serialize with any live `write_rename` in another player instance: if the lock is held, a
    // rename is actively in flight so leave its staged files untouched. Proceed without a lock
    // only if the filesystem reports advisory locking is unsupported.
    let lock_file = match open_rename_lock(folder) {
        Ok(f) => match f.try_lock() {
            Ok(()) => Some(f),
            Err(std::fs::TryLockError::Error(e)) if e.kind() == std::io::ErrorKind::Unsupported => {
                None
            }
            Err(_) => return,
        },
        Err(_) => return,
    };
    let Ok(dir) = std::fs::read_dir(folder) else {
        return;
    };
    let mut old_baks: Vec<(String, PathBuf, String)> = Vec::new();
    let mut new_tmps: BTreeMap<String, (PathBuf, String)> = BTreeMap::new();
    for e in dir.flatten() {
        let path = e.path();
        let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if let Some((tag, target)) = parse_staged_rename(fname, ".rename-old-") {
            old_baks.push((tag, path, target));
        } else if let Some((tag, target)) = parse_staged_rename(fname, ".rename-new-") {
            new_tmps.insert(tag, (path, target));
        }
    }
    for (tag, old_bak, old_file) in old_baks {
        let old_path = folder.join(&old_file);
        if let Some((new_tmp, new_file)) = new_tmps.remove(&tag) {
            let new_path = folder.join(&new_file);
            if !new_path.exists() && !old_path.exists() {
                if std::fs::rename(&new_tmp, &new_path).is_ok() {
                    let _ = std::fs::remove_file(&old_bak);
                } else {
                    let _ = std::fs::rename(&old_bak, &old_path);
                    let _ = std::fs::remove_file(&new_tmp);
                }
            } else {
                // Destination (or original) is already intact on disk; remove stale temp files.
                let _ = std::fs::remove_file(&old_bak);
                let _ = std::fs::remove_file(&new_tmp);
            }
        } else if !old_path.exists() {
            let _ = std::fs::rename(&old_bak, &old_path);
        } else {
            let _ = std::fs::remove_file(&old_bak);
        }
    }
    // Remove orphaned `.rename-new-*` temp files left behind by a crash before `old_path` moved.
    for (_, (new_tmp, _)) in new_tmps {
        let _ = std::fs::remove_file(&new_tmp);
    }
    drop(lock_file);
}

/// Cap for reading Phob profile and `ports.txt` files so a FIFO or oversized file cannot hang
/// or exhaust memory during startup or profile operations.
const MAX_PHOB_FILE_BYTES: u64 = 1024 * 1024;

/// Reads a regular UTF-8 Phob text file nonblockingly up to [`MAX_PHOB_FILE_BYTES`], preserving
/// `ErrorKind::NotFound` for callers that distinguish missing files from read failures.
fn read_phob_text(path: &std::path::Path) -> std::io::Result<String> {
    let bytes = match crate::recordings::read_regular_capped(path, MAX_PHOB_FILE_BYTES) {
        Ok(b) => b,
        Err(crate::recordings::ReadCappedError::Io(e)) => return Err(e),
        Err(e) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                e.to_string(),
            ));
        }
    };
    String::from_utf8(bytes).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

/// Parses raw `ports.txt` entries without resolving against in-memory profile names so locked
/// read-modify-write merges preserve port assignments made by another player instance.
fn parse_ports_file(path: &std::path::Path) -> Option<[Port; 4]> {
    let text = read_phob_text(path).ok()?;
    let mut ports: [Port; 4] = Default::default();
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let Some(n) = key
            .trim()
            .strip_prefix("adapter-port-")
            .and_then(|n| n.parse::<usize>().ok())
            .filter(|n| (1..=4).contains(n))
        else {
            continue;
        };
        let value = value.trim();
        let (on, profile) = match value.split_once(' ') {
            Some(("on", p)) => (true, p),
            Some(("off", p)) => (false, p),
            _ => (false, ""),
        };
        ports[n - 1] = Port {
            on,
            profile: profile.to_owned(),
        };
    }
    Some(ports)
}

impl PhobPanel {
    /// The profiles and ports kept in `folder`.
    pub fn load(folder: PathBuf) -> PhobPanel {
        recover_interrupted_renames(&folder);
        let mut profiles = BTreeMap::new();
        let mut disk_files = BTreeMap::new();
        if let Ok(dir) = std::fs::read_dir(&folder) {
            for e in dir.flatten() {
                let path = e.path();
                let Some(name) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                if name.eq_ignore_ascii_case("ports")
                    || path
                        .extension()
                        .is_none_or(|x| !x.eq_ignore_ascii_case("txt"))
                {
                    continue;
                }
                if let Ok(text) = read_phob_text(&path) {
                    if let Some(fname) = path.file_name().and_then(|s| s.to_str()) {
                        disk_files.insert(name.to_owned(), fname.to_owned());
                    }
                    profiles.insert(name.to_owned(), Profile::from_text(&text));
                }
            }
        }
        let mut ports: [Port; 4] = Default::default();
        if let Ok(text) = read_phob_text(&folder.join("ports.txt")) {
            for line in text.lines() {
                let Some((key, value)) = line.split_once('=') else {
                    continue;
                };
                let Some(n) = key
                    .trim()
                    .strip_prefix("adapter-port-")
                    .and_then(|n| n.parse::<usize>().ok())
                    .filter(|n| (1..=4).contains(n))
                else {
                    continue;
                };
                let value = value.trim();
                let (on, profile) = match value.split_once(' ') {
                    Some(("on", p)) => (true, p),
                    Some(("off", p)) => (false, p),
                    _ => (false, ""),
                };
                // Resolve case-only mismatches (for example if a case-only rename updated the
                // profile file on disk right before `ports.txt` persisted) so an enabled port is
                // not stranded off on load.
                let resolved = if profiles.contains_key(profile) {
                    Some(profile.to_owned())
                } else if !profile.is_empty() {
                    let lower = profile.to_lowercase();
                    profiles.keys().find(|k| k.to_lowercase() == lower).cloned()
                } else {
                    None
                };
                ports[n - 1] = match resolved {
                    Some(name) => Port { on, profile: name },
                    None => Port {
                        on: false,
                        profile: profile.to_owned(),
                    },
                };
            }
        }
        let offline_profile = profiles.keys().next().cloned().unwrap_or_default();
        PhobPanel {
            folder,
            ports,
            profiles,
            disk_files,
            saved: [0; 4],
            saved_sticks: [(0, 0); 4],
            pending_saves: BTreeMap::new(),
            save_error: None,
            renaming: None,
            deleting: None,
            diag: Default::default(),
            offline_profile,
        }
    }

    /// Whether Software PhobGCC is enabled on `port` (0..4).
    pub fn is_on(&self, port: usize) -> bool {
        self.ports.get(port).is_some_and(|p| p.on)
    }

    /// The profile name currently assigned to `port` (0..4), if any.
    pub fn profile_name(&self, port: usize) -> &str {
        self.ports.get(port).map_or("", |p| p.profile.as_str())
    }

    /// Turns the processing on in the adapter for the ports it's on for.
    pub fn apply(&self, adapter: Option<&Adapter>) {
        let Some(adapter) = adapter else { return };
        for i in 0..self.ports.len() {
            adapter.set_phob(i, self.profile_on(i).cloned());
        }
    }

    fn profile_on(&self, port: usize) -> Option<&Profile> {
        let p = &self.ports[port];
        p.on.then(|| self.profiles.get(&p.profile)).flatten()
    }

    fn disk_file_for(&self, name: &str) -> String {
        self.disk_files
            .get(name)
            .cloned()
            .unwrap_or_else(|| file_name(name))
    }

    /// Acquires `.rename.lock` exclusively. When `nonblocking` is true (background event-loop
    /// retries), fails fast on `WouldBlock` so gameplay never stalls on another instance's lock.
    /// Interactive UI actions retry with a bounded 1 s deadline instead of blocking indefinitely.
    /// Filesystems reporting `ErrorKind::Unsupported` fall back to unlocked writes (`Ok(None)`).
    fn acquire_disk_lock(&self, nonblocking: bool) -> Result<Option<std::fs::File>, Text> {
        const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(1);
        const LOCK_STEP: std::time::Duration = std::time::Duration::from_millis(5);

        if let Err(e) = std::fs::create_dir_all(&self.folder) {
            eprintln!("phob: couldn't create {}: {e}", self.folder.display());
            return Err(Text::PhobSaveFailed);
        }
        let lock = open_rename_lock(&self.folder).map_err(|e| {
            eprintln!(
                "phob: couldn't open profile lock in {}: {e}",
                self.folder.display()
            );
            Text::PhobSaveFailed
        })?;
        let deadline = std::time::Instant::now() + LOCK_WAIT;
        loop {
            match lock.try_lock() {
                Ok(()) => return Ok(Some(lock)),
                Err(std::fs::TryLockError::Error(e))
                    if e.kind() == std::io::ErrorKind::Unsupported =>
                {
                    return Ok(None);
                }
                Err(std::fs::TryLockError::WouldBlock) => {
                    if nonblocking || std::time::Instant::now() >= deadline {
                        if !nonblocking {
                            eprintln!(
                                "phob: timed out waiting for profile lock in {}",
                                self.folder.display()
                            );
                        }
                        return Err(Text::PhobSaveFailed);
                    }
                    std::thread::sleep(LOCK_STEP);
                }
                Err(std::fs::TryLockError::Error(e)) => {
                    eprintln!(
                        "phob: couldn't lock profiles in {}: {e}",
                        self.folder.display()
                    );
                    return Err(Text::PhobSaveFailed);
                }
            }
        }
    }

    fn mark_pending(&mut self, name: &str, a: bool, c: bool, settings: bool) {
        self.mark_pending_at(name, a, c, settings, std::time::Instant::now(), false);
    }

    fn mark_pending_at(
        &mut self,
        name: &str,
        a: bool,
        c: bool,
        settings: bool,
        retry_at: std::time::Instant,
        dragging: bool,
    ) {
        let entry = self
            .pending_saves
            .entry(name.to_owned())
            .or_insert(PendingSave {
                retry_at,
                a: false,
                c: false,
                settings: false,
                dragging,
            });
        entry.retry_at = retry_at;
        entry.a |= a;
        entry.c |= c;
        entry.settings |= settings;
        entry.dragging = dragging;
    }

    /// Promotes any drag-deferred pending saves to due immediately once the pointer is released.
    fn release_drag_saves(&mut self) {
        let now = std::time::Instant::now();
        for p in self.pending_saves.values_mut() {
            if p.dragging {
                p.dragging = false;
                p.retry_at = now;
            }
        }
    }

    /// Pushes `name`'s current stick calibrations (`a`, `c`) to all active adapter ports running
    /// `name` (optionally excluding `skip_port`) whose processor revision still matches `self.saved`,
    /// so adopted or sibling calibrations reach live controllers without interrupting an active
    /// calibration.
    fn sync_calibrations_to_adapter(
        &self,
        name: &str,
        skip_port: Option<usize>,
        adapter: Option<&Adapter>,
    ) {
        let (Some(adapter), Some(stored)) = (adapter, self.profiles.get(name)) else {
            return;
        };
        let (a, c) = (stored.a, stored.c);
        for (i, p) in self.ports.iter().enumerate() {
            if skip_port != Some(i) && p.on && p.profile == name {
                let expected_rev = self.saved[i];
                adapter.phob(i, |proc| {
                    if proc.revision() == expected_rev {
                        proc.sync_sibling_calibrations(a, c);
                    }
                });
            }
        }
    }

    fn save_ports_locked(&self, _lock: &Option<std::fs::File>, ports: &[Port; 4]) -> bool {
        let mut text = String::from("# melee-hd: PhobGCC on the adapter's ports\n");
        for (i, p) in ports.iter().enumerate() {
            if !p.profile.is_empty() {
                let state = if p.on { "on" } else { "off" };
                text += &format!("adapter-port-{} = {state} {}\n", i + 1, p.profile);
            }
        }
        self.write("ports.txt", &text)
    }

    /// Persists only `port`'s entry into `ports.txt` under `.rename.lock`, preserving concurrent
    /// edits made to other ports by another player instance in the disk write without mutating
    /// other ports' in-memory assignments (so each port stays aligned with its live adapter
    /// processor). Refuses to write a stale profile name whose on-disk file was externally
    /// renamed or deleted.
    fn save_port(&mut self, port: usize) -> bool {
        let Ok(lock) = self.acquire_disk_lock(false) else {
            return false;
        };
        let target_profile = &self.ports[port].profile;
        if !target_profile.is_empty() && self.disk_files.contains_key(target_profile) {
            let disk_path = self.folder.join(self.disk_file_for(target_profile));
            if !disk_path.exists() {
                eprintln!(
                    "phob: profile {} disappeared on disk before updating port {}",
                    disk_path.display(),
                    port + 1
                );
                return false;
            }
        }
        let mut merged =
            parse_ports_file(&self.folder.join("ports.txt")).unwrap_or_else(|| self.ports.clone());
        merged[port] = self.ports[port].clone();
        self.save_ports_locked(&lock, &merged)
    }

    #[cfg(test)]
    fn save_ports(&self) -> bool {
        let Ok(lock) = self.acquire_disk_lock(false) else {
            return false;
        };
        self.save_ports_locked(&lock, &self.ports)
    }

    /// Persists `name`'s locally dirty sections (`a`, `c`, `settings`, unioned with any pending
    /// local edits for `name`) under `.rename.lock`. Merges against any fresher on-disk profile so
    /// orthogonal updates from another instance are preserved, and refuses to resurrect a profile
    /// whose on-disk file was externally renamed or deleted. Returns
    /// `(saved, cal_adopted, settings_adopted)`.
    fn save_profile_merged(
        &mut self,
        name: &str,
        dirty_a: bool,
        dirty_c: bool,
        dirty_settings: bool,
        nonblocking: bool,
    ) -> (bool, bool, bool) {
        let Some(local) = self.profiles.get(name).cloned() else {
            return (false, false, false);
        };
        let pend = self.pending_saves.get(name).copied();
        let da = dirty_a || pend.is_some_and(|p| p.a);
        let dc = dirty_c || pend.is_some_and(|p| p.c);
        let ds = dirty_settings || pend.is_some_and(|p| p.settings);
        let Ok(_lock) = self.acquire_disk_lock(nonblocking) else {
            return (false, false, false);
        };
        let disk_file = self.disk_file_for(name);
        let disk_path = self.folder.join(&disk_file);
        let merged = match read_phob_text(&disk_path) {
            Ok(disk_text) => {
                let mut p = Profile::from_text(&disk_text);
                if da {
                    p.a = local.a;
                }
                if dc {
                    p.c = local.c;
                }
                if ds {
                    p.settings = local.settings;
                }
                p
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if self.disk_files.contains_key(name) {
                    eprintln!(
                        "phob: profile {} disappeared on disk before save",
                        disk_path.display()
                    );
                    return (false, false, false);
                }
                local.clone()
            }
            Err(e) => {
                eprintln!(
                    "phob: couldn't read {} before save: {e}",
                    disk_path.display()
                );
                return (false, false, false);
            }
        };
        if !self.write(&disk_file, &merged.to_text()) {
            return (false, false, false);
        }
        let cal_adopted = merged.a != local.a || merged.c != local.c;
        let settings_adopted = merged.settings != local.settings;
        if let Some(stored) = self.profiles.get_mut(name) {
            *stored = merged;
        }
        self.pending_saves.remove(name);
        if self.pending_saves.is_empty() {
            self.save_error = None;
        }
        (true, cal_adopted, settings_adopted)
    }

    #[cfg(test)]
    fn save_profile(&mut self, name: &str) -> bool {
        self.save_profile_merged(name, true, true, true, false).0
    }

    /// Atomically writes `file` inside `self.folder` via `melee_save::card::write_atomic`.
    fn write(&self, file: &str, text: &str) -> bool {
        match std::fs::create_dir_all(&self.folder)
            .and_then(|()| melee_save::card::write_atomic(self.folder.join(file), text.as_bytes()))
        {
            Ok(()) => true,
            Err(e) => {
                eprintln!(
                    "phob: couldn't keep {file} in {}: {e}",
                    self.folder.display()
                );
                false
            }
        }
    }

    /// Validates and canonicalizes a candidate profile name. Rejects empty names, reserved stems
    /// (`"ports"` and Windows device names), and any name whose `file_name` collides
    /// case-insensitively with another profile.
    pub(crate) fn validate_profile_name(
        &self,
        raw: &str,
        excluding: Option<&str>,
    ) -> Result<String, Text> {
        let canon = canonical_name(raw);
        if canon.is_empty() {
            return Err(Text::PhobNameEmpty);
        }
        if is_reserved_stem(&canon) {
            return Err(Text::PhobNameReserved);
        }
        let target_file = file_name(&canon);
        let target_lower = target_file.to_lowercase();
        let target_upper = target_file.to_uppercase();
        let collides = self.profiles.keys().any(|existing| {
            excluding != Some(existing.as_str()) && {
                let existing_file = file_name(existing);
                existing_file.to_lowercase() == target_lower
                    || existing_file.to_uppercase() == target_upper
            }
        });
        if collides {
            return Err(Text::PhobNameExists);
        }
        Ok(canon)
    }

    /// A new profile's name: "Controller N", the first N whose canonical file name is free.
    fn new_name(&self) -> String {
        (1..)
            .map(|n| canonical_name(&Text::PhobProfileName.with(&[("n", &n)])))
            .find(|n| self.validate_profile_name(n, None).is_ok())
            .unwrap()
    }

    /// Creates a new default profile using the canonicalized name.
    pub(crate) fn create(&mut self, raw_name: String) -> Result<String, Text> {
        let name = self.validate_profile_name(&raw_name, None)?;
        let lock = self.acquire_disk_lock(false)?;
        let profile = Profile::default();
        let fname = file_name(&name);
        self.write_new_exclusive(&lock, &fname, &profile.to_text())?;
        drop(lock);
        self.profiles.insert(name.clone(), profile);
        self.disk_files.insert(name.clone(), fname);
        if self.offline_profile.is_empty() {
            self.offline_profile = name.clone();
        }
        Ok(name)
    }

    /// Crash-safe two-step rename (`old_file` -> `new_file`) under the caller's held
    /// `.rename.lock`: writes new contents to a unique temp file, moves `old_path` aside to a
    /// backup temp path (so macOS APFS and Windows NTFS update the directory entry's casing for
    /// ASCII or Unicode case-only/normalization renames without any post-write `remove_file` ever
    /// deleting `new_path`, and case-sensitive Linux never leaks the old file), renames the new
    /// temp file to `new_path` (restoring the backup on failure), and removes the backup.
    fn write_rename(
        &self,
        _lock: &Option<std::fs::File>,
        old_file: &str,
        new_file: &str,
        text: &str,
    ) -> bool {
        let seq = RENAME_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let new_tmp = self
            .folder
            .join(format!(".rename-new-{pid}-{seq}--{new_file}.tmp"));
        let old_bak = self
            .folder
            .join(format!(".rename-old-{pid}-{seq}--{old_file}.tmp"));
        let old_path = self.folder.join(old_file);
        let new_path = self.folder.join(new_file);

        if let Err(e) = melee_save::card::write_atomic(&new_tmp, text.as_bytes()) {
            eprintln!(
                "phob: couldn't stage {new_file} in {}: {e}",
                self.folder.display()
            );
            return false;
        }
        let moved_old = match std::fs::rename(&old_path, &old_bak) {
            Ok(()) => true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => {
                let _ = std::fs::remove_file(&new_tmp);
                eprintln!(
                    "phob: couldn't move {old_file} aside in {}: {e}",
                    self.folder.display()
                );
                return false;
            }
        };
        if let Err(e) = std::fs::rename(&new_tmp, &new_path) {
            if moved_old {
                let _ = std::fs::rename(&old_bak, &old_path);
            }
            let _ = std::fs::remove_file(&new_tmp);
            eprintln!(
                "phob: couldn't rename {old_file} to {new_file} in {}: {e}",
                self.folder.display()
            );
            return false;
        }
        if moved_old {
            let _ = std::fs::remove_file(&old_bak);
        }
        true
    }

    /// Publishes `text` at a distinct new path `new_path` without overwriting an existing file.
    /// Stages via an atomic temp file + `hard_link` (failing with `PhobNameExists` if the target
    /// already exists), falling back to `create_new` on filesystems without hard links.
    fn write_new_exclusive(
        &self,
        _lock: &Option<std::fs::File>,
        new_file: &str,
        text: &str,
    ) -> Result<(), Text> {
        let seq = RENAME_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let tmp_path = self
            .folder
            .join(format!(".rename-new-{pid}-{seq}--{new_file}.tmp"));
        let new_path = self.folder.join(new_file);
        if let Err(e) = melee_save::card::write_atomic(&tmp_path, text.as_bytes()) {
            eprintln!(
                "phob: couldn't stage {new_file} in {}: {e}",
                self.folder.display()
            );
            return Err(Text::PhobSaveFailed);
        }
        match std::fs::hard_link(&tmp_path, &new_path) {
            Ok(()) => {
                let _ = std::fs::remove_file(&tmp_path);
                Ok(())
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let _ = std::fs::remove_file(&tmp_path);
                Err(Text::PhobNameExists)
            }
            // Fall back to `create_new` on any non-collision hard-link failure (SMB, FUSE,
            // FAT/exFAT can return `Unsupported`, `PermissionDenied`, `InvalidInput`, or `Other`).
            Err(_) => {
                let _ = std::fs::remove_file(&tmp_path);
                use std::io::Write;
                let mut f = match std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&new_path)
                {
                    Ok(f) => f,
                    Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                        return Err(Text::PhobNameExists);
                    }
                    Err(err) => {
                        eprintln!(
                            "phob: couldn't create {new_file} in {}: {err}",
                            self.folder.display()
                        );
                        return Err(Text::PhobSaveFailed);
                    }
                };
                if let Err(err) = f.write_all(text.as_bytes()).and_then(|()| f.sync_all()) {
                    drop(f);
                    let _ = std::fs::remove_file(&new_path);
                    eprintln!(
                        "phob: couldn't write {new_file} in {}: {err}",
                        self.folder.display()
                    );
                    return Err(Text::PhobSaveFailed);
                }
                Ok(())
            }
        }
    }

    /// Renames `old` to the canonicalized form of `raw_new`. Serializes disk operations under
    /// `.rename.lock` from source verification through `ports.txt` merge and cleanup so concurrent
    /// instances cannot overwrite fresher calibrations or clobber each other's port assignments,
    /// and rolls back if `ports.txt` fails to persist.
    pub(crate) fn rename_profile(&mut self, old: &str, raw_new: &str) -> Result<String, Text> {
        let new = self.validate_profile_name(raw_new, Some(old))?;
        if new == old {
            return Ok(new);
        }
        let Some(mut profile) = self.profiles.get(old).cloned() else {
            return Err(Text::PhobNameEmpty);
        };
        let lock = self.acquire_disk_lock(false)?;
        let old_file = self.disk_file_for(old);
        let new_file = file_name(&new);
        let old_path = self.folder.join(&old_file);
        let new_path = self.folder.join(&new_file);
        // Under the lock, re-read the source profile so a stale instance never overwrites a
        // fresher calibration or settings edit written by another player instance (or resurrects
        // a profile that another instance already renamed or deleted). Any unsaved local edits in
        // `pending_saves` are merged field-by-field onto the on-disk profile.
        let pend = self.pending_saves.get(old).copied();
        let profile_text = match read_phob_text(&old_path) {
            Ok(disk_text) => {
                if let Some(p) = pend {
                    let mut merged = Profile::from_text(&disk_text);
                    if p.a {
                        merged.a = profile.a;
                    }
                    if p.c {
                        merged.c = profile.c;
                    }
                    if p.settings {
                        merged.settings = profile.settings;
                    }
                    profile = merged;
                    profile.to_text()
                } else {
                    profile = Profile::from_text(&disk_text);
                    disk_text
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if self.disk_files.contains_key(old) {
                    eprintln!(
                        "phob: source {} disappeared before rename",
                        old_path.display()
                    );
                    return Err(Text::PhobSaveFailed);
                }
                profile.to_text()
            }
            Err(e) => {
                eprintln!(
                    "phob: couldn't read {} before rename: {e}",
                    old_path.display()
                );
                return Err(Text::PhobSaveFailed);
            }
        };
        // For a distinct, unused destination keep the old file intact on disk until `ports.txt`
        // commits (so a crash mid-rename never strands the port pointing at a deleted file). Use
        // the two-step temp swap only when `new_path` already resolves to the same file as
        // `old_path` (e.g. case-only or Unicode-normalizing renames on NTFS/APFS); refuse to
        // overwrite an unrelated existing file that wasn't loaded as a profile.
        let dest_exists = new_path.exists();
        if old_file != new_file && dest_exists {
            let same_file = match (
                std::fs::canonicalize(&old_path),
                std::fs::canonicalize(&new_path),
            ) {
                (Ok(a), Ok(b)) => a == b,
                _ => false,
            };
            if !same_file {
                return Err(Text::PhobNameExists);
            }
        }
        let distinct_new = old_file != new_file && !dest_exists;
        if distinct_new {
            self.write_new_exclusive(&lock, &new_file, &profile_text)?;
        } else if old_file != new_file {
            // Same-file (case-only / Unicode-normalizing) rename: update contents atomically at
            // `old_path` and try an in-place OS rename first so there is no window where both
            // copies exist only as `.tmp` files; fall back to two-step swap if the OS refuses.
            let direct_ok = self.write(&old_file, &profile_text)
                && std::fs::rename(&old_path, &new_path).is_ok();
            if !direct_ok && !self.write_rename(&lock, &old_file, &new_file, &profile_text) {
                return Err(Text::PhobSaveFailed);
            }
        } else if !self.write(&new_file, &profile_text) {
            return Err(Text::PhobSaveFailed);
        }

        let prev_ports = self.ports.clone();
        let prev_offline = self.offline_profile.clone();
        let mut merged_ports =
            parse_ports_file(&self.folder.join("ports.txt")).unwrap_or_else(|| self.ports.clone());
        for (dp, mp) in merged_ports.iter_mut().zip(self.ports.iter_mut()) {
            if dp.profile == old {
                dp.profile = new.clone();
            } else if dp.profile.is_empty() && mp.profile == old {
                *dp = Port {
                    on: mp.on,
                    profile: new.clone(),
                };
            }
            if mp.profile == old {
                mp.profile = new.clone();
            }
        }
        if self.offline_profile == old {
            self.offline_profile = new.clone();
        }
        if !self.save_ports_locked(&lock, &merged_ports) {
            self.ports = prev_ports;
            self.offline_profile = prev_offline;
            if distinct_new {
                let _ = std::fs::remove_file(&new_path);
            } else if old_file != new_file {
                let _ = self.write_rename(&lock, &new_file, &old_file, &profile_text);
            }
            return Err(Text::PhobSaveFailed);
        }
        if distinct_new {
            let _ = std::fs::remove_file(&old_path);
        }
        drop(lock);
        self.profiles.remove(old);
        self.profiles.insert(new.clone(), profile);
        self.disk_files.remove(old);
        self.disk_files.insert(new.clone(), new_file);
        self.pending_saves.remove(old);
        self.pending_saves.remove(&new);
        if self.pending_saves.is_empty() {
            self.save_error = None;
        }
        Ok(new)
    }

    /// Renames `old` to `raw_new` after harvesting any completed calibrations, and pushes any
    /// on-disk settings or stick calibrations adopted during the rename to active adapter ports.
    pub(crate) fn rename_profile_with_adapter(
        &mut self,
        old: &str,
        raw_new: &str,
        adapter: Option<&Adapter>,
    ) -> Result<String, Text> {
        self.take_all_calibrations(adapter);
        let new = self.rename_profile(old, raw_new)?;
        self.push(&new, adapter, true);
        self.sync_calibrations_to_adapter(&new, None, adapter);
        Ok(new)
    }

    /// Deletes `name` when at least one other profile remains on disk, reassigning any ports
    /// using it. Persists the updated port assignments under the profile lock and deletes the old
    /// profile file before committing in-memory removal so I/O failures never leave disk and
    /// memory diverged, and concurrent deletes in sibling instances cannot leave zero profiles.
    pub(crate) fn delete_profile(&mut self, name: &str, adapter: Option<&Adapter>) -> bool {
        if self.profiles.len() <= 1 || !self.profiles.contains_key(name) {
            return false;
        }
        self.take_all_calibrations(adapter);
        let Ok(lock) = self.acquire_disk_lock(false) else {
            self.save_error = Some(Text::PhobSaveFailed);
            return false;
        };
        let old_file = self.disk_file_for(name);
        let old_path = self.folder.join(&old_file);
        let old_canon = std::fs::canonicalize(&old_path).ok();
        // Under the lock, verify that at least one other `.txt` profile still exists on disk so
        // two concurrent deletes of the last two profiles cannot leave zero profiles behind.
        let mut disk_others: Vec<(String, String, PathBuf)> = Vec::new();
        if let Ok(dir) = std::fs::read_dir(&self.folder) {
            for e in dir.flatten() {
                let path = e.path();
                let (Some(stem), Some(fname)) = (
                    path.file_stem().and_then(|s| s.to_str()),
                    path.file_name().and_then(|s| s.to_str()),
                ) else {
                    continue;
                };
                if stem.eq_ignore_ascii_case("ports")
                    || path
                        .extension()
                        .is_none_or(|x| !x.eq_ignore_ascii_case("txt"))
                {
                    continue;
                }
                let is_old = fname == old_file
                    || old_canon
                        .as_ref()
                        .is_some_and(|oc| std::fs::canonicalize(&path).ok().as_ref() == Some(oc));
                if !is_old {
                    disk_others.push((stem.to_owned(), fname.to_owned(), path));
                }
            }
        }
        disk_others.sort_by(|a, b| a.0.cmp(&b.0));
        let mut loaded_fallback: Option<(String, String, Profile)> = None;
        let fallback = if let Some(local) = self.profiles.keys().find(|k| {
            k.as_str() != name && {
                let f = self.disk_file_for(k);
                disk_others
                    .iter()
                    .any(|(_, df, _)| df.eq_ignore_ascii_case(&f))
            }
        }) {
            local.clone()
        } else {
            let mut found = None;
            for (stem, fname, path) in disk_others {
                if let Ok(text) = read_phob_text(&path) {
                    loaded_fallback = Some((stem.clone(), fname, Profile::from_text(&text)));
                    found = Some(stem);
                    break;
                }
            }
            let Some(fb) = found else {
                self.save_error = Some(Text::PhobSaveFailed);
                return false;
            };
            fb
        };

        let prev_ports = self.ports.clone();
        let prev_offline = self.offline_profile.clone();
        let prev_disk_ports = parse_ports_file(&self.folder.join("ports.txt"));
        let mut merged_ports = prev_disk_ports
            .clone()
            .unwrap_or_else(|| self.ports.clone());
        for (dp, mp) in merged_ports.iter_mut().zip(self.ports.iter_mut()) {
            if dp.profile == name {
                dp.profile = fallback.clone();
            } else if dp.profile.is_empty() && mp.profile == name {
                *dp = Port {
                    on: mp.on,
                    profile: fallback.clone(),
                };
            }
            if mp.profile == name {
                mp.profile = fallback.clone();
            }
        }
        if self.offline_profile == name {
            self.offline_profile = fallback.clone();
        }
        if !self.save_ports_locked(&lock, &merged_ports) {
            self.ports = prev_ports;
            self.offline_profile = prev_offline;
            self.save_error = Some(Text::PhobSaveFailed);
            return false;
        }
        if let Err(e) = std::fs::remove_file(&old_path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("phob: couldn't delete {}: {e}", old_path.display());
            self.ports = prev_ports;
            self.offline_profile = prev_offline;
            let restore = prev_disk_ports.as_ref().unwrap_or(&self.ports);
            let _ = self.save_ports_locked(&lock, restore);
            self.save_error = Some(Text::PhobSaveFailed);
            return false;
        }
        drop(lock);
        if let Some((stem, fname, prof)) = loaded_fallback {
            self.profiles.entry(stem.clone()).or_insert(prof);
            self.disk_files.entry(stem).or_insert(fname);
        }
        self.profiles.remove(name);
        self.disk_files.remove(name);
        self.pending_saves.remove(name);
        if self.pending_saves.is_empty() {
            self.save_error = None;
        }
        let affected: Vec<usize> = prev_ports
            .iter()
            .zip(self.ports.iter())
            .enumerate()
            .filter_map(|(i, (prev, cur))| {
                (prev.profile == name && cur.profile == fallback).then_some(i)
            })
            .collect();
        for i in affected {
            self.sync_port_profile(i, None, adapter);
        }
        true
    }

    /// Pushes `port`'s active profile to `adapter` and resets `self.saved[port]` atomically under
    /// one adapter lock. Any calibration that finished on `prev_profile` while `ports.txt` was
    /// being written is harvested under the same lock and persisted to `prev_profile`.
    fn sync_port_profile(
        &mut self,
        port: usize,
        prev_profile: Option<&str>,
        adapter: Option<&Adapter>,
    ) {
        self.diag[port].last_capture = None;
        let harvested = if let Some(a) = adapter {
            let h = a.swap_phob(
                port,
                self.profile_on(port).cloned(),
                self.saved[port],
                self.saved_sticks[port],
            );
            self.saved[port] = 0;
            self.saved_sticks[port] = (0, 0);
            h
        } else {
            self.saved[port] = 0;
            self.saved_sticks[port] = (0, 0);
            None
        };
        if let (Some((new_a, new_c)), Some(old_name)) = (harvested, prev_profile)
            && let Some(stored) = self.profiles.get_mut(old_name)
        {
            if let Some(a) = new_a {
                stored.a = a;
            }
            if let Some(c) = new_c {
                stored.c = c;
            }
            self.sync_calibrations_to_adapter(old_name, Some(port), adapter);
            self.mark_pending(old_name, new_a.is_some(), new_c.is_some(), false);
            self.flush_pending_saves(adapter);
        }
    }

    /// Retries any profile whose calibration or settings save previously failed or finished a
    /// slider drag, pushing any adopted on-disk calibrations to `adapter`.
    pub(crate) fn flush_pending_saves(&mut self, adapter: Option<&Adapter>) {
        self.flush_pending_saves_inner(false, adapter);
    }

    /// Retries all pending calibration/settings saves immediately regardless of backoff (for clean
    /// exit).
    pub(crate) fn flush_pending_saves_now(&mut self, adapter: Option<&Adapter>) {
        self.flush_pending_saves_inner(true, adapter);
        if !self.pending_saves.is_empty() {
            let names: Vec<&str> = self.pending_saves.keys().map(String::as_str).collect();
            eprintln!(
                "phob: unsaved calibration changes could not be written on exit: {}",
                names.join(", ")
            );
        }
    }

    fn flush_pending_saves_inner(&mut self, force: bool, adapter: Option<&Adapter>) {
        const RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(2);
        if self.pending_saves.is_empty() {
            return;
        }
        let now = std::time::Instant::now();
        let due: Vec<(String, PendingSave)> = self
            .pending_saves
            .iter()
            .filter(|&(_, p)| force || now >= p.retry_at)
            .map(|(name, &p)| (name.clone(), p))
            .collect();
        for (name, pend) in due {
            if !self.profiles.contains_key(&name) {
                self.pending_saves.remove(&name);
            } else {
                let (ok, cal_adopted, settings_adopted) =
                    self.save_profile_merged(&name, pend.a, pend.c, pend.settings, !force);
                if ok {
                    if cal_adopted {
                        self.sync_calibrations_to_adapter(&name, None, adapter);
                    }
                    if settings_adopted {
                        self.push(&name, adapter, true);
                    }
                } else {
                    if let Some(entry) = self.pending_saves.get_mut(&name) {
                        entry.retry_at = now + RETRY_DELAY;
                        entry.dragging = false;
                    }
                    self.save_error = Some(Text::PhobSaveFailed);
                }
            }
        }
        if self.pending_saves.is_empty() {
            self.save_error = None;
        }
    }

    /// After a profile changed: every port on with it gets it (the processor's own included).
    fn push(&self, name: &str, adapter: Option<&Adapter>, settings_only: bool) {
        let (Some(adapter), Some(profile)) = (adapter, self.profiles.get(name)) else {
            return;
        };
        for (i, p) in self.ports.iter().enumerate() {
            if p.on && p.profile == name {
                if settings_only {
                    adapter.phob(i, |proc| proc.set_settings(profile.settings));
                } else {
                    adapter.set_phob(i, Some(profile.clone()));
                }
            }
        }
    }

    /// Harvests completed calibrations across all four adapter ports so finishing calibration on a
    /// non-visible port or tab is never dropped on exit or overwritten by a sibling port update.
    /// Reads only the integer revision under the adapter lock on the common unchanged path.
    pub(crate) fn take_all_calibrations(&mut self, adapter: Option<&Adapter>) {
        if let Some(a) = adapter {
            let mut changed_profiles: BTreeMap<String, (bool, bool)> = BTreeMap::new();
            for port in 0..4 {
                if let Some((name, dirty_a, dirty_c)) = self.take_calibration(port, a) {
                    let entry = changed_profiles.entry(name).or_insert((false, false));
                    entry.0 |= dirty_a;
                    entry.1 |= dirty_c;
                }
            }
            for (name, (dirty_a, dirty_c)) in changed_profiles {
                if self.profiles.contains_key(&name) {
                    self.sync_calibrations_to_adapter(&name, None, adapter);
                    self.mark_pending(&name, dirty_a, dirty_c, false);
                }
            }
        }
        self.flush_pending_saves(adapter);
    }

    /// Picks up a calibration `port`'s processor finished, merging only the newly calibrated
    /// stick(s) into the in-memory profile. Returns `(name, dirty_a, dirty_c)` if anything changed.
    fn take_calibration(&mut self, port: usize, adapter: &Adapter) -> Option<(String, bool, bool)> {
        let prev_rev = self.saved[port];
        let (prev_a, prev_c) = self.saved_sticks[port];
        // Fast path: check revision under lock without cloning the 650-byte Profile.
        let update = adapter.phob(port, |p| {
            let rev = p.revision();
            if rev == prev_rev {
                return None;
            }
            let (a_rev, c_rev) = p.stick_revisions();
            let new_a = (a_rev != prev_a).then_some(p.profile().a);
            let new_c = (c_rev != prev_c).then_some(p.profile().c);
            Some((rev, (a_rev, c_rev), new_a, new_c))
        })??;
        let (rev, sticks, new_a, new_c) = update;
        self.saved[port] = rev;
        self.saved_sticks[port] = sticks;
        let name = self.ports[port].profile.clone();
        if let Some(stored) = self.profiles.get_mut(&name) {
            if let Some(a) = new_a {
                stored.a = a;
            }
            if let Some(c) = new_c {
                stored.c = c;
            }
            return Some((name, new_a.is_some(), new_c.is_some()));
        }
        None
    }

    /// Ensures `port` has a valid assigned profile when turning Software PhobGCC on. Returns
    /// `false` if no existing profile is available and creating a default profile fails.
    fn ensure_port_profile(&mut self, port: usize) -> bool {
        if !self.profiles.contains_key(&self.ports[port].profile) {
            let name = self
                .profiles
                .keys()
                .next()
                .cloned()
                .unwrap_or_else(|| self.new_name());
            if !self.profiles.contains_key(&name) && self.create(name.clone()).is_err() {
                return false;
            }
            self.ports[port].profile = name;
        }
        true
    }

    /// Sets Software PhobGCC mode on or off for `port` and pushes the change to `adapter`.
    fn set_port_mode(&mut self, port: usize, on: bool, adapter: Option<&Adapter>) {
        if self.ports[port].on == on {
            return;
        }
        self.take_all_calibrations(adapter);
        let prev = self.ports[port].clone();
        if on && !self.ensure_port_profile(port) {
            return;
        }
        self.ports[port].on = on;
        if !self.save_port(port) {
            self.ports[port] = prev;
            self.save_error = Some(Text::PhobSaveFailed);
            return;
        }
        let prev_name = prev.on.then_some(prev.profile.as_str());
        self.sync_port_profile(port, prev_name, adapter);
    }

    /// Offline PhobGCC Profiles editor (shown when no GameCube USB adapter is detected).
    pub fn show_offline(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.strong(Text::PhobOfflineTitle.get());
        ui.separator();

        if self.profiles.is_empty() {
            ui.weak(Text::PhobOfflineEmpty.get());
            ui.add_space(4.0);
            if ui.button(Text::PhobNewProfile.get()).clicked() {
                let name = self.new_name();
                if let Ok(created) = self.create(name) {
                    self.offline_profile = created;
                }
            }
            return;
        }

        if !self.profiles.contains_key(&self.offline_profile) {
            self.offline_profile = self.profiles.keys().next().cloned().unwrap_or_default();
        }

        let mut chosen = self.offline_profile.clone();
        ui.horizontal_wrapped(|ui| {
            ui.label(Text::PhobProfile.get());
            egui::ComboBox::from_id_salt("phob-offline-profile")
                .selected_text(chosen.as_str())
                .width(170.0)
                .show_ui(ui, |ui| {
                    for name in self.profiles.keys() {
                        ui.selectable_value(&mut chosen, name.clone(), name);
                    }
                });
            if ui.button(Text::PhobNewProfile.get()).clicked() {
                let name = self.new_name();
                if let Ok(created) = self.create(name) {
                    chosen = created;
                }
            }
            if ui.button(Text::PhobRename.get()).clicked() {
                self.renaming = Some(RenameState {
                    target: None,
                    original: chosen.clone(),
                    draft: chosen.clone(),
                    error: None,
                });
                self.deleting = None;
            }
            let can_delete = self.profiles.len() > 1;
            if ui
                .add_enabled(can_delete, egui::Button::new(Text::PhobDelete.get()))
                .clicked()
            {
                self.deleting = Some(DeleteConfirm {
                    target: None,
                    profile: chosen.clone(),
                });
                self.renaming = None;
            }
            if let Some(prof) = self.profiles.get(&chosen) {
                calibration_badge(ui, prof.a.is_some(), prof.c.is_some());
            }
        });
        if chosen != self.offline_profile {
            self.offline_profile = chosen;
            self.renaming = None;
            self.deleting = None;
        }

        if !ui.ctx().egui_is_using_pointer() {
            self.release_drag_saves();
        }
        self.flush_pending_saves(None);
        self.show_rename_or_delete_bar(ui, None, None);

        let name = self.offline_profile.clone();
        ui.add_space(6.0);
        self.show_profile_settings(ui, &name, "offline", None);
    }

    /// Draws only the live Stick / Snapback / Triggers diagnostics card for adapter `port`
    /// (`0..4`), keeping the stick view synced when calibration is active.
    pub fn show_diagnostics(&mut self, ui: &mut egui::Ui, port: usize, adapter: &Adapter) {
        self.take_all_calibrations(Some(adapter));
        let cal_notch = adapter
            .phob(port, |p| p.calibration().map(|c| (c.stick, c.notch())))
            .flatten();
        let on = self.ports[port].on;
        let plugged = adapter.plugged(port);
        if !plugged {
            self.diag[port].last_capture = None;
        }
        let diag = &mut self.diag[port];
        refresh_diag_samples(adapter, port, &mut diag.sample_seq, &mut diag.sample_buf);
        let sample_seq = diag.sample_seq;
        let samples = std::mem::take(&mut self.diag[port].sample_buf);
        if let Some((stick, _)) = cal_notch {
            self.diag[port].view = View::StickMap;
            self.diag[port].stick = match stick {
                WhichStick::A => DiagStick::Control,
                WhichStick::C => DiagStick::CStick,
            };
        }
        let target_notch = cal_notch.map(|(_, notch)| notch);
        show_right_pane(
            ui,
            port,
            &mut self.diag[port],
            &samples,
            sample_seq,
            target_notch,
            true,
            plugged,
            on,
        );
        self.diag[port].sample_buf = samples;
        ui.ctx().request_repaint();
    }

    /// Draws the Software PhobGCC configuration drawer (mode switcher, profile toolbar,
    /// calibration wizard, and filter/notch/trigger settings) for adapter `port` (`0..4`).
    pub fn show_software_phob(
        &mut self,
        ui: &mut egui::Ui,
        port: usize,
        adapter: Option<&Adapter>,
    ) {
        if !ui.ctx().egui_is_using_pointer() {
            self.release_drag_saves();
        }
        self.take_all_calibrations(adapter);

        if let Some(err) = self.save_error {
            ui.colored_label(ui.visuals().error_fg_color, err.get());
            ui.add_space(4.0);
        }

        let on = self.ports[port].on;
        let cal_info = adapter.and_then(|a| {
            a.phob(port, |p| {
                (
                    p.calibration().map(|c| CalView {
                        prompt: prompt(c),
                        step: c.step,
                        stick: c.stick,
                        measuring: c.measuring(),
                        undo_ok: c.undo_ok,
                    }),
                    p.profile().a.is_some(),
                    p.profile().c.is_some(),
                )
            })
        });
        let calibrating = cal_info.as_ref().and_then(|(c, _, _)| c.as_ref());
        let (a_cal, c_cal) = match &cal_info {
            Some((_, a, c)) => (*a, *c),
            None => self
                .profiles
                .get(&self.ports[port].profile)
                .map_or((false, false), |p| (p.a.is_some(), p.c.is_some())),
        };

        // Mode switcher (Pass-through vs Software PhobGCC).
        ui.horizontal_wrapped(|ui| {
            let r_raw = ui.selectable_label(!on, Text::PhobModePassthrough.get());
            if with_help(ui, r_raw, Text::PhobModePassthroughHelp.get()).clicked() {
                self.set_port_mode(port, false, adapter);
            }
            let r_sw = ui.selectable_label(on, Text::PhobModeSoftware.get());
            if with_help(ui, r_sw, Text::PhobOnHelp.get()).clicked() {
                self.set_port_mode(port, true, adapter);
            }
            if let Some(a) = adapter
                && !a.plugged(port)
            {
                ui.add_space(8.0);
                ui.weak(Text::PhobNotPlugged.get());
            }
        });

        let on = self.ports[port].on;
        if on {
            self.ensure_port_profile(port);
            ui.add_space(4.0);
            self.show_profile_toolbar(ui, port, adapter, calibrating.is_some(), a_cal, c_cal);
            self.show_rename_or_delete_bar(ui, Some(port), adapter);
        }

        ui.add_space(6.0);
        self.show_left_pane(ui, port, adapter, calibrating, a_cal, c_cal);
    }

    fn show_profile_toolbar(
        &mut self,
        ui: &mut egui::Ui,
        port: usize,
        adapter: Option<&Adapter>,
        is_calibrating: bool,
        a_cal: bool,
        c_cal: bool,
    ) {
        let mut chosen = self.ports[port].profile.clone();
        ui.horizontal_wrapped(|ui| {
            ui.label(Text::PhobProfile.get());
            egui::ComboBox::from_id_salt(("phob-profile", port))
                .selected_text(chosen.as_str())
                .width(148.0)
                .show_ui(ui, |ui| {
                    for name in self.profiles.keys() {
                        ui.selectable_value(&mut chosen, name.clone(), name);
                    }
                });
            if ui.button(Text::PhobNewProfile.get()).clicked() {
                let name = self.new_name();
                if let Ok(created) = self.create(name) {
                    chosen = created;
                }
            }
            if ui.button(Text::PhobRename.get()).clicked() {
                self.renaming = Some(RenameState {
                    target: Some(port),
                    original: chosen.clone(),
                    draft: chosen.clone(),
                    error: None,
                });
                self.deleting = None;
            }
            let can_delete = self.profiles.len() > 1;
            if ui
                .add_enabled(can_delete, egui::Button::new(Text::PhobDelete.get()))
                .clicked()
            {
                self.deleting = Some(DeleteConfirm {
                    target: Some(port),
                    profile: chosen.clone(),
                });
                self.renaming = None;
            }
            calibration_badge(ui, a_cal, c_cal);
        });
        if chosen != self.ports[port].profile {
            self.take_all_calibrations(adapter);
            let prev = self.ports[port].profile.clone();
            self.ports[port].profile = chosen;
            if !self.save_port(port) {
                self.ports[port].profile = prev;
                self.save_error = Some(Text::PhobSaveFailed);
            } else {
                let prev_name = self.ports[port].on.then_some(prev.as_str());
                self.sync_port_profile(port, prev_name, adapter);
                self.renaming = None;
                self.deleting = None;
            }
        }
        // Calibration trigger buttons.
        if !is_calibrating {
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                for (label, stick) in [
                    (Text::PhobCalibrateA, WhichStick::A),
                    (Text::PhobCalibrateC, WhichStick::C),
                ] {
                    let r = ui.add_enabled(adapter.is_some(), egui::Button::new(label.get()));
                    if r.clicked()
                        && let Some(a) = adapter
                    {
                        a.phob(port, |p| p.calibrate(stick));
                    }
                }
                if !a_cal || !c_cal {
                    ui.weak(egui::RichText::new(Text::PhobUncalibrated.get()).small());
                }
            });
        }
    }

    fn show_rename_or_delete_bar(
        &mut self,
        ui: &mut egui::Ui,
        target: Option<usize>,
        adapter: Option<&Adapter>,
    ) {
        // Rename bar.
        if let Some(r) = &mut self.renaming
            && r.target == target
        {
            let mut commit = false;
            let mut cancel = false;
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let resp = ui.text_edit_singleline(&mut r.draft);
                if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    commit = true;
                }
                if ui.button(Text::PhobOk.get()).clicked() {
                    commit = true;
                }
                if ui.button(Text::PhobCancel.get()).clicked() {
                    cancel = true;
                }
            });
            if let Some(err) = r.error {
                ui.colored_label(ui.visuals().error_fg_color, err.get());
            }
            if cancel {
                self.renaming = None;
            } else if commit {
                let old = r.original.clone();
                let draft = r.draft.clone();
                match self.rename_profile_with_adapter(&old, &draft, adapter) {
                    Ok(_) => self.renaming = None,
                    Err(err) => {
                        if let Some(r) = &mut self.renaming {
                            r.error = Some(err);
                        }
                    }
                }
            }
        }
        if let Some(err) = self.save_error {
            ui.colored_label(ui.visuals().error_fg_color, err.get());
        }

        // Delete confirmation bar.
        if let Some(d) = &self.deleting
            && d.target == target
        {
            let profile = d.profile.clone();
            let mut confirm = false;
            let mut cancel = false;
            ui.add_space(4.0);
            egui::Frame::group(ui.style())
                .stroke(egui::Stroke::new(1.0, ui.visuals().warn_fg_color))
                .inner_margin(egui::Margin::symmetric(8, 6))
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(Text::PhobDeleteConfirm.with(&[("name", &profile)]));
                        if ui.button(Text::PhobDelete.get()).clicked() {
                            confirm = true;
                        }
                        if ui.button(Text::PhobCancel.get()).clicked() {
                            cancel = true;
                        }
                    });
                });
            if confirm {
                self.delete_profile(&profile, adapter);
                self.deleting = None;
            } else if cancel {
                self.deleting = None;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn show_left_pane(
        &mut self,
        ui: &mut egui::Ui,
        port: usize,
        adapter: Option<&Adapter>,
        calibrating: Option<&CalView>,
        a_cal: bool,
        c_cal: bool,
    ) {
        if !self.ports[port].on {
            egui::Frame::group(ui.style())
                .fill(ui.visuals().faint_bg_color)
                .inner_margin(10.0)
                .corner_radius(6.0)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.strong(Text::PhobModePassthrough.get());
                    ui.add_space(4.0);
                    ui.weak(Text::PhobModePassthroughHelp.get());
                });
            return;
        }

        if let Some(cal) = calibrating {
            let stored = match cal.stick {
                WhichStick::A => a_cal,
                WhichStick::C => c_cal,
            };
            let (progress, step_label) = if cal.measuring {
                (
                    (cal.step + 1) as f32 / 32.0,
                    Text::PhobStep.with(&[("n", &(cal.step + 1))]),
                )
            } else {
                (
                    (cal.step - 31) as f32 / 12.0,
                    Text::PhobNotchStep.with(&[("n", &(cal.step - 31))]),
                )
            };
            egui::Frame::group(ui.style())
                .stroke(egui::Stroke::new(1.5, ui.visuals().selection.stroke.color))
                .inner_margin(12.0)
                .corner_radius(6.0)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.add(egui::ProgressBar::new(progress.clamp(0.0, 1.0)).text(step_label));
                    ui.add_space(8.0);
                    ui.label(egui::RichText::new(&cal.prompt).strong());
                    if !cal.measuring {
                        ui.add_space(4.0);
                        ui.label(Text::PhobAdjustHelp.get());
                    }
                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled(cal.undo_ok, egui::Button::new(Text::PhobUndo.get()))
                            .clicked()
                            && let Some(a) = adapter
                        {
                            a.phob(port, |p| p.undo());
                        }
                        if cal.measuring {
                            let r = ui.add_enabled(stored, egui::Button::new(Text::PhobSkip.get()));
                            if with_help(ui, r, Text::PhobSkipHelp.get()).clicked()
                                && let Some(a) = adapter
                            {
                                a.phob(port, |p| p.skip());
                            }
                        }
                        if ui.button(Text::PhobCancel.get()).clicked()
                            && let Some(a) = adapter
                        {
                            a.phob(port, |p| p.cancel_calibration());
                        }
                    });
                    ui.add_space(6.0);
                    ui.weak(egui::RichText::new(Text::PhobCalibratingNote.get()).small());
                });
            return;
        }

        if adapter.is_none() {
            ui.weak(Text::PhobNoAdapter.get());
            ui.add_space(4.0);
        }
        let name = self.ports[port].profile.clone();
        self.show_profile_settings(ui, &name, &format!("port-{port}"), adapter);
    }

    /// Grouped parameter sections with full-width ~160pt sliders and contextual tooltips.
    fn show_profile_settings(
        &mut self,
        ui: &mut egui::Ui,
        name: &str,
        salt: &str,
        adapter: Option<&Adapter>,
    ) {
        let Some(profile) = self.profiles.get_mut(name) else {
            return;
        };
        let before = profile.settings;
        let s = &mut profile.settings;

        // 1. Snapback & Filters.
        egui::CollapsingHeader::new(egui::RichText::new(Text::PhobSectionFilters.get()).strong())
            .id_salt(("phob-filters", salt))
            .default_open(true)
            .show(ui, |ui| {
                ui.spacing_mut().slider_width = 160.0;
                egui::Grid::new(("phob-filters-grid", salt))
                    .num_columns(2)
                    .spacing([12.0, 6.0])
                    .min_col_width(145.0)
                    .show(ui, |ui| {
                        slider_row(
                            ui,
                            Text::PhobSnapbackX.get(),
                            &mut s.x_snapback,
                            SNAPBACK,
                            Text::PhobSnapbackHelp.get(),
                        );
                        slider_row(
                            ui,
                            Text::PhobSnapbackY.get(),
                            &mut s.y_snapback,
                            SNAPBACK,
                            Text::PhobSnapbackHelp.get(),
                        );
                        slider_row(
                            ui,
                            Text::PhobSmoothingX.get(),
                            &mut s.ax_smoothing,
                            SMOOTHING,
                            Text::PhobSmoothingHelp.get(),
                        );
                        slider_row(
                            ui,
                            Text::PhobSmoothingY.get(),
                            &mut s.ay_smoothing,
                            SMOOTHING,
                            Text::PhobSmoothingHelp.get(),
                        );
                        slider_row(
                            ui,
                            Text::PhobWaveshapingX.get(),
                            &mut s.ax_waveshaping,
                            WAVESHAPING,
                            Text::PhobWaveshapingHelp.get(),
                        );
                        slider_row(
                            ui,
                            Text::PhobWaveshapingY.get(),
                            &mut s.ay_waveshaping,
                            WAVESHAPING,
                            Text::PhobWaveshapingHelp.get(),
                        );
                        slider_row(
                            ui,
                            Text::PhobCSmoothingX.get(),
                            &mut s.cx_smoothing,
                            SMOOTHING,
                            Text::PhobSmoothingHelp.get(),
                        );
                        slider_row(
                            ui,
                            Text::PhobCSmoothingY.get(),
                            &mut s.cy_smoothing,
                            SMOOTHING,
                            Text::PhobSmoothingHelp.get(),
                        );
                        slider_row(
                            ui,
                            Text::PhobCWaveshapingX.get(),
                            &mut s.cx_waveshaping,
                            WAVESHAPING,
                            Text::PhobWaveshapingHelp.get(),
                        );
                        slider_row(
                            ui,
                            Text::PhobCWaveshapingY.get(),
                            &mut s.cy_waveshaping,
                            WAVESHAPING,
                            Text::PhobWaveshapingHelp.get(),
                        );
                    });
            });

        // 2. Stick Geometry.
        egui::CollapsingHeader::new(egui::RichText::new(Text::PhobSectionGeometry.get()).strong())
            .id_salt(("phob-geometry", salt))
            .default_open(true)
            .show(ui, |ui| {
                ui.spacing_mut().slider_width = 160.0;
                egui::Grid::new(("phob-geometry-grid", salt))
                    .num_columns(2)
                    .spacing([12.0, 6.0])
                    .min_col_width(145.0)
                    .show(ui, |ui| {
                        slider_row(
                            ui,
                            Text::PhobControlCardinal.get(),
                            &mut s.a_cardinal_snapping,
                            CARDINAL_SNAPPING,
                            Text::PhobCardinalHelp.get(),
                        );
                        slider_row(
                            ui,
                            Text::PhobCCardinal.get(),
                            &mut s.c_cardinal_snapping,
                            CARDINAL_SNAPPING,
                            Text::PhobCardinalHelp.get(),
                        );
                        slider_row(
                            ui,
                            Text::PhobControlScaler.get(),
                            &mut s.a_analog_scaler,
                            ANALOG_SCALER,
                            Text::PhobScalerHelp.get(),
                        );
                        slider_row(
                            ui,
                            Text::PhobCScaler.get(),
                            &mut s.c_analog_scaler,
                            ANALOG_SCALER,
                            Text::PhobScalerHelp.get(),
                        );
                    });
            });

        // 3. Triggers.
        egui::CollapsingHeader::new(egui::RichText::new(Text::PhobSectionTriggers.get()).strong())
            .id_salt(("phob-triggers", salt))
            .default_open(true)
            .show(ui, |ui| {
                ui.spacing_mut().slider_width = 160.0;
                egui::Grid::new(("phob-triggers-grid", salt))
                    .num_columns(2)
                    .spacing([12.0, 6.0])
                    .min_col_width(145.0)
                    .show(ui, |ui| {
                        for (mode, offset, side, mode_label, offset_label) in [
                            (
                                &mut s.l_mode,
                                &mut s.l_offset,
                                "L",
                                Text::PhobLTriggerMode,
                                Text::PhobLTriggerOffset,
                            ),
                            (
                                &mut s.r_mode,
                                &mut s.r_offset,
                                "R",
                                Text::PhobRTriggerMode,
                                Text::PhobRTriggerOffset,
                            ),
                        ] {
                            let lr = ui.label(mode_label.get());
                            with_help(ui, lr, Text::PhobTriggerModeHelp.get());
                            let r = egui::ComboBox::from_id_salt(("phob-mode", salt, side))
                                .selected_text(mode_name(*mode))
                                .width(210.0)
                                .show_ui(ui, |ui| {
                                    for m in TRIGGER_MODE {
                                        ui.selectable_value(mode, m, mode_name(m));
                                    }
                                });
                            with_help(ui, r.response, Text::PhobTriggerModeHelp.get());
                            ui.end_row();

                            let offset_enabled = *mode >= FIRST_OFFSET_MODE;
                            let lr = ui.label(offset_label.get());
                            with_help(ui, lr, Text::PhobTriggerOffsetHelp.get());
                            let r = ui.add_enabled(
                                offset_enabled,
                                egui::Slider::new(offset, TRIGGER_OFFSET).step_by(1.0),
                            );
                            with_help(ui, r, Text::PhobTriggerOffsetHelp.get());
                            ui.end_row();
                        }
                    });
            });

        ui.add_space(6.0);
        if ui.button(Text::ResetToDefault.get()).clicked() {
            *s = Settings::default();
        }

        if profile.settings != before {
            const DRAG_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(300);
            // Debounce disk persistence while dragging a slider so dragging never does 60/s locked
            // read-merge-writes or stalls the UI; `release_drag_saves` promotes it immediately on
            // pointer release.
            if ui.ctx().egui_is_using_pointer() {
                self.mark_pending_at(
                    name,
                    false,
                    false,
                    true,
                    std::time::Instant::now() + DRAG_DEBOUNCE,
                    true,
                );
                self.push(name, adapter, true);
            } else {
                let (ok, cal_adopted, _) =
                    self.save_profile_merged(name, false, false, true, false);
                if !ok {
                    self.mark_pending(name, false, false, true);
                    self.save_error = Some(Text::PhobSaveFailed);
                }
                self.push(name, adapter, true);
                if cal_adopted {
                    self.sync_calibrations_to_adapter(name, None, adapter);
                }
            }
        }
    }
}

fn calibration_badge(ui: &mut egui::Ui, a_cal: bool, c_cal: bool) {
    let (label, color) = if a_cal && c_cal {
        (
            Text::PhobCalibrated.get(),
            egui::Color32::from_rgb(0x40, 0xC8, 0x60),
        )
    } else {
        (
            Text::PhobUncalibratedBadge.get(),
            ui.visuals().warn_fg_color,
        )
    };
    egui::Frame::new()
        .stroke(egui::Stroke::new(1.0, color))
        .corner_radius(10.0)
        .inner_margin(egui::Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(label).small().color(color));
        });
}

fn mode_name(mode: i32) -> String {
    let name = TRIGGER_MODE_NAMES
        .get(mode as usize)
        .map_or("", |t| t.get());
    Text::PhobTriggerMode.with(&[("n", &(mode + 1)), ("mode", &name)])
}

/// One full-width slider row with contextual hover/focus help on both label and slider.
fn slider_row(
    ui: &mut egui::Ui,
    name: &str,
    value: &mut i32,
    range: std::ops::RangeInclusive<i32>,
    help: &str,
) {
    let lr = ui.label(name);
    with_help(ui, lr, help);
    let sr = ui.add(egui::Slider::new(value, range).step_by(1.0));
    with_help(ui, sr, help);
    ui.end_row();
}

/// Right diagnostic pane: segmented Stick / Snapback / Triggers views.
#[allow(clippy::too_many_arguments)]
fn show_right_pane(
    ui: &mut egui::Ui,
    port: usize,
    state: &mut DiagViewState,
    samples: &[Sample],
    sample_seq: u64,
    target_notch: Option<Option<usize>>,
    has_adapter: bool,
    plugged: bool,
    phob_on: bool,
) {
    egui::Frame::group(ui.style())
        .inner_margin(10.0)
        .corner_radius(6.0)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.selectable_value(&mut state.view, View::StickMap, Text::PhobStickView.get());
                ui.selectable_value(
                    &mut state.view,
                    View::Snapback,
                    Text::PhobSnapbackView.get(),
                );
                ui.selectable_value(
                    &mut state.view,
                    View::Triggers,
                    Text::PhobTriggersView.get(),
                );
            });
            ui.separator();
            match state.view {
                View::StickMap => show_stick_view(
                    ui,
                    state,
                    samples,
                    target_notch,
                    has_adapter,
                    plugged,
                    phob_on,
                ),
                View::Snapback => show_snapback_view(
                    ui,
                    port,
                    state,
                    samples,
                    sample_seq,
                    has_adapter,
                    plugged,
                    phob_on,
                ),
                View::Triggers => {
                    show_triggers_view(ui, samples, has_adapter, plugged, phob_on);
                }
            }
        });
}

/// Melee's stick units: 80 is the rim (1.0).
const RIM: f32 = 80.0;
/// Melee's diagonal gate coordinate (`0.7000 * 80 = 56`).
const DIAG_GATE: f32 = 56.0;
/// Melee's deadzone on each axis, below 0.2875 (23 units).
const DEADZONE: f32 = 23.0;
/// Melee's dash threshold on X (`0.8000 * 80 = 64`).
const DASH_THRESHOLD: f32 = 64.0;
/// Melee's lightshield analog trigger threshold.
const LIGHTSHIELD_THRESHOLD: u8 = 43;
/// Minimum rim deflection to arm snapback release capture (75% of rim).
const SNAPBACK_ARM_THRESHOLD: f32 = 60.0;
/// Pre-trigger context included before neutral crossing (ms).
const SNAPBACK_PRE_MS: f32 = 20.0;
/// Total snapback capture window duration (ms).
const SNAPBACK_WINDOW_MS: f32 = 200.0;
/// One Melee frame duration (ms) for snapback grid lines.
const FRAME_MS: f32 = 1000.0 / 60.0;

/// Melee's exact `HSD_PadClampCheck3` radius-80 radial clamp: pulls vectors outside radius 80
/// back onto the circle, truncating each coordinate toward zero.
pub(crate) fn melee_clamp(x: i32, y: i32) -> (i32, i32) {
    let xf = f64::from(x);
    let yf = f64::from(y);
    let r = xf.hypot(yf);
    if r > f64::from(RIM) {
        (
            (xf * f64::from(RIM) / r).trunc() as i32,
            (yf * f64::from(RIM) / r).trunc() as i32,
        )
    } else {
        (x, y)
    }
}

/// Extracts the most recent 200 ms rim-to-neutral release capture from `samples` on `axis`,
/// tagging the trigger sample with its exact monotonic sequence number derived from `seq`.
#[cfg(test)]
pub(crate) fn extract_snapback_capture(
    samples: &[Sample],
    axis: SnapbackAxis,
    seq: u64,
) -> Option<SnapbackCapture> {
    let mut times = Vec::new();
    extract_snapback_capture_into(samples, axis, seq, &mut times)
}

fn extract_snapback_capture_into(
    samples: &[Sample],
    axis: SnapbackAxis,
    seq: u64,
    times: &mut Vec<f32>,
) -> Option<SnapbackCapture> {
    if samples.is_empty() {
        return None;
    }
    times.clear();
    times.reserve(samples.len());
    let mut t = 0.0f32;
    for s in samples {
        t += s.step_ms.max(0.0);
        times.push(t);
    }

    let mut armed_dir: Option<f32> = None;
    let mut last_trigger: Option<(usize, f32, f32)> = None;
    for (i, s) in samples.iter().enumerate() {
        let (raw, _) = axis.extract(s);
        if raw.abs() >= SNAPBACK_ARM_THRESHOLD {
            armed_dir = Some(raw.signum());
        } else if let Some(dir) = armed_dir
            && raw * dir <= DEADZONE
        {
            last_trigger = Some((i, times[i], dir));
            armed_dir = None;
        }
    }

    let (trigger_idx, trigger_t, dir) = last_trigger?;
    let trigger_seq = seq.saturating_sub(samples.len() as u64) + trigger_idx as u64;
    let has_full_pre = trigger_t >= SNAPBACK_PRE_MS;
    let win_start = (trigger_t - SNAPBACK_PRE_MS).max(0.0);
    let win_end = win_start + SNAPBACK_WINDOW_MS;

    let mut points = Vec::new();
    let mut raw_overshoot = 0.0f32;
    let mut out_overshoot = 0.0f32;
    for (i, s) in samples.iter().enumerate() {
        let ts = times[i];
        if ts < win_start {
            continue;
        }
        if ts > win_end {
            break;
        }
        let (raw, out) = axis.extract(s);
        points.push((ts - win_start, raw, out));
        if i >= trigger_idx {
            raw_overshoot = raw_overshoot.max((-raw * dir).max(0.0));
            out_overshoot = out_overshoot.max((-out * dir).max(0.0));
        }
    }

    if points.is_empty() {
        return None;
    }

    Some(SnapbackCapture {
        points,
        release_dir: dir,
        cross_ms: trigger_t - win_start,
        raw_overshoot,
        out_overshoot,
        trigger_seq,
        has_full_pre,
    })
}

/// Updates `state.last_capture` from `samples` and their monotonic sequence count `seq` without
/// overwriting an intact capture with a pre-trigger-clipped trace as samples age out of the ring.
fn update_snapback_capture(state: &mut DiagViewState, samples: &[Sample], seq: u64) {
    if state.freeze {
        return;
    }
    let key = (seq, state.snapback_axis);
    if state.last_snapback_scan == Some(key) {
        return;
    }
    state.last_snapback_scan = Some(key);
    if let Some(prev) = &state.last_capture
        && seq <= prev.trigger_seq
    {
        state.last_capture = None;
    }
    let Some(cap) =
        extract_snapback_capture_into(samples, state.snapback_axis, seq, &mut state.snapback_times)
    else {
        return;
    };
    if !cap.has_full_pre {
        return;
    }
    let replace = match &state.last_capture {
        None => true,
        Some(prev) => {
            cap.trigger_seq > prev.trigger_seq
                || (cap.trigger_seq == prev.trigger_seq
                    && (cap.span_ms() > prev.span_ms() + 0.01
                        || cap.points.len() > prev.points.len()))
        }
    };
    if replace {
        state.last_capture = Some(cap);
    }
}

/// Target stick coordinates (in Melee units) for a calibration notch (`None` = centre).
fn calibration_target(notch: Option<usize>) -> (f32, f32) {
    match notch {
        None => (0.0, 0.0),
        Some(n) => {
            let a = (n % 16) as f32 * std::f32::consts::FRAC_PI_8;
            if n % 4 == 2 {
                (DIAG_GATE * a.cos().signum(), DIAG_GATE * a.sin().signum())
            } else {
                (RIM * a.cos(), RIM * a.sin())
            }
        }
    }
}

/// Draws a dashed circle centered at `c` with radius `radius`.
fn draw_dashed_circle(
    painter: &egui::Painter,
    c: egui::Pos2,
    radius: f32,
    segments: usize,
    stroke: egui::Stroke,
) {
    let step = std::f32::consts::TAU / segments as f32;
    for i in (0..segments).step_by(2) {
        let a0 = i as f32 * step;
        let a1 = (i as f32 + 0.85) * step;
        painter.line_segment(
            [
                egui::pos2(c.x + radius * a0.cos(), c.y - radius * a0.sin()),
                egui::pos2(c.x + radius * a1.cos(), c.y - radius * a1.sin()),
            ],
            stroke,
        );
    }
}

/// The Stick diagnostic view: Control/C toggle, optional Melee zones overlay, octagonal gate,
/// dashed 80 rim, ±23 deadzone, 8 guides, faint raw + bright output dot + fade trail, optional
/// calibration target notch ring, and monospace numeric readout.
fn show_stick_view(
    ui: &mut egui::Ui,
    state: &mut DiagViewState,
    samples: &[Sample],
    target_notch: Option<Option<usize>>,
    has_adapter: bool,
    plugged: bool,
    phob_on: bool,
) {
    ui.horizontal_wrapped(|ui| {
        ui.selectable_value(
            &mut state.stick,
            DiagStick::Control,
            Text::PhobControlStick.get(),
        );
        ui.selectable_value(&mut state.stick, DiagStick::CStick, Text::PhobCStick.get());
        let r = ui.checkbox(&mut state.melee_zones, Text::PhobMeleeZones.get());
        with_help(ui, r, Text::PhobMeleeZonesHelp.get());
    });
    ui.add_space(4.0);

    let avail_w = ui.available_width();
    let side_by_side = avail_w >= 380.0;
    let size = if side_by_side {
        184.0
    } else {
        avail_w.clamp(180.0, 240.0)
    };

    let paint_gate = |ui: &mut egui::Ui| -> (i32, i32, i32, i32) {
        let (r, painter) = ui.allocate_painter(egui::vec2(size, size), egui::Sense::hover());
        let rect = r.rect;
        let v = ui.visuals();
        let (bg, line, weak, strong) = (
            v.extreme_bg_color,
            v.widgets.noninteractive.bg_stroke.color,
            v.weak_text_color(),
            v.strong_text_color(),
        );
        painter.rect_filled(rect, 6.0, bg);

        let c = rect.center();
        let scale = size / 2.0 / 105.0;
        let at = |x: f32, y: f32| egui::pos2(c.x + x * scale, c.y - y * scale);

        // Optional Melee gameplay zones overlay.
        if state.melee_zones {
            // Deadzone fill (±23).
            let dz = egui::Rect::from_two_pos(at(-DEADZONE, DEADZONE), at(DEADZONE, -DEADZONE));
            painter.rect_filled(
                dz,
                0.0,
                egui::Color32::from_rgba_unmultiplied(150, 150, 160, 24),
            );
            // Walk bands (23..64) and dash bands (64..80) along X.
            let walk_fill = egui::Color32::from_rgba_unmultiplied(72, 130, 240, 22);
            let dash_fill = egui::Color32::from_rgba_unmultiplied(64, 210, 200, 32);
            for sign in [-1.0f32, 1.0] {
                let w_rect = egui::Rect::from_two_pos(
                    at(sign * DEADZONE, 20.0),
                    at(sign * DASH_THRESHOLD, -20.0),
                );
                painter.rect_filled(w_rect, 0.0, walk_fill);
                let d_rect = egui::Rect::from_two_pos(
                    at(sign * DASH_THRESHOLD, 20.0),
                    at(sign * RIM, -20.0),
                );
                painter.rect_filled(d_rect, 0.0, dash_fill);
            }
            // Shield-drop diagonal bands (around y = -53..-56 near lower diagonals).
            let sd_fill = egui::Color32::from_rgba_unmultiplied(245, 185, 55, 55);
            for sign in [-1.0f32, 1.0] {
                let sd_rect =
                    egui::Rect::from_two_pos(at(sign * 46.0, -51.0), at(sign * 63.0, -61.0));
                painter.rect_filled(sd_rect, 2.0, sd_fill);
            }
            // Up-B / wavedash cardinal-offset angle guides (±17° around cardinals).
            let angle_stroke = egui::Stroke::new(
                0.8,
                egui::Color32::from_rgba_unmultiplied(180, 140, 240, 80),
            );
            for base_deg in [0.0f32, 90.0, 180.0, 270.0] {
                for delta in [-17.0f32, 17.0] {
                    let rad = (base_deg + delta).to_radians();
                    painter.line_segment(
                        [
                            at(DEADZONE * rad.cos(), DEADZONE * rad.sin()),
                            at(RIM * rad.cos(), RIM * rad.sin()),
                        ],
                        angle_stroke,
                    );
                }
            }
        }

        // Dashed 80 Melee rim circle.
        draw_dashed_circle(
            &painter,
            c,
            RIM * scale,
            48,
            egui::Stroke::new(1.0, weak.gamma_multiply(0.75)),
        );

        // Octagonal gate outline.
        let gate_pts = [
            at(RIM, 0.0),
            at(DIAG_GATE, DIAG_GATE),
            at(0.0, RIM),
            at(-DIAG_GATE, DIAG_GATE),
            at(-RIM, 0.0),
            at(-DIAG_GATE, -DIAG_GATE),
            at(0.0, -RIM),
            at(DIAG_GATE, -DIAG_GATE),
        ];
        painter.add(egui::Shape::closed_line(
            gate_pts.to_vec(),
            egui::Stroke::new(1.2, line),
        ));

        // ±23 deadzone square.
        let dz_rect = egui::Rect::from_two_pos(at(-DEADZONE, DEADZONE), at(DEADZONE, -DEADZONE));
        painter.rect_stroke(
            dz_rect,
            0.0,
            egui::Stroke::new(1.0, line),
            egui::StrokeKind::Middle,
        );

        // 8 cardinal and diagonal guides.
        for i in 0..8 {
            let a = i as f32 * std::f32::consts::FRAC_PI_4;
            let outer = if i % 2 == 1 {
                (DIAG_GATE * a.cos().signum(), DIAG_GATE * a.sin().signum())
            } else {
                (RIM * a.cos(), RIM * a.sin())
            };
            painter.line_segment(
                [
                    at(DEADZONE * a.cos(), DEADZONE * a.sin()),
                    at(outer.0, outer.1),
                ],
                egui::Stroke::new(0.6, weak.gamma_multiply(0.65)),
            );
        }

        // Highlighted green calibration target circle.
        if let Some(notch) = target_notch {
            let (tx, ty) = calibration_target(notch);
            let pos = at(tx, ty);
            let green = egui::Color32::from_rgb(0x40, 0xE0, 0x70);
            painter.circle_filled(pos, 8.5, green.gamma_multiply(0.25));
            painter.circle_stroke(pos, 8.5, egui::Stroke::new(2.2, green));
        }

        // Sample trail (fade from faint to bright), plotted at Melee's clamped stick coordinates.
        let trail_len = 120usize;
        let start = samples.len().saturating_sub(trail_len);
        let slice = &samples[start..];
        let n = slice.len().max(1);
        for (idx, s) in slice.iter().enumerate() {
            let (ox, oy) = match state.stick {
                DiagStick::Control => (s.a[0], s.a[1]),
                DiagStick::CStick => (s.c[0], s.c[1]),
            };
            let (cx, cy) = melee_clamp(ox, oy);
            let frac = (idx + 1) as f32 / n as f32;
            let alpha = (frac * frac * 170.0) as u8;
            let dot_col = egui::Color32::from_rgba_unmultiplied(
                strong.r(),
                strong.g(),
                strong.b(),
                alpha.max(20),
            );
            painter.circle_filled(at(cx as f32, cy as f32), 1.6, dot_col);
        }

        // Current raw (faint, clamped visually to canvas rim) and Melee-clamped output (bright) dots.
        if let Some(s) = samples.last() {
            let ((rx, ry), (ox, oy)) = match state.stick {
                DiagStick::Control => ((s.a_unfiltered[0], s.a_unfiltered[1]), (s.a[0], s.a[1])),
                DiagStick::CStick => ((s.c_unfiltered[0], s.c_unfiltered[1]), (s.c[0], s.c[1])),
            };
            let (cx, cy) = melee_clamp(ox, oy);
            let raw_pos = at(rx.clamp(-100.0, 100.0), ry.clamp(-100.0, 100.0));
            // Faint raw dot.
            painter.circle_filled(raw_pos, 3.5, weak.gamma_multiply(0.65));
            painter.circle_stroke(raw_pos, 3.5, egui::Stroke::new(1.0, weak));
            // Bright Melee-clamped output dot.
            painter.circle_filled(at(cx as f32, cy as f32), 4.5, strong);
            (ox, oy, cx, cy)
        } else {
            (0, 0, 0, 0)
        }
    };

    let paint_readouts = |ui: &mut egui::Ui, ox_i: i32, oy_i: i32, cx_i: i32, cy_i: i32| {
        let mx = cx_i as f32 / RIM;
        let my = cy_i as f32 / RIM;
        let mag = (mx * mx + my * my).sqrt();
        let deg = if cx_i == 0 && cy_i == 0 {
            0.0
        } else {
            let d = (cy_i as f32).atan2(cx_i as f32).to_degrees();
            if d < 0.0 { d + 360.0 } else { d }
        };
        ui.label(
            egui::RichText::new(format!("Melee  ({mx:+.4}, {my:+.4})"))
                .monospace()
                .small(),
        );
        ui.label(
            egui::RichText::new(format!("Output ({ox_i:+3}, {oy_i:+3})"))
                .monospace()
                .small()
                .weak(),
        );
        ui.label(
            egui::RichText::new(format!("Angle  {deg:5.1}\u{b0}   Mag {mag:.2}"))
                .monospace()
                .small()
                .weak(),
        );

        // Compact live L / R analog trigger meters right alongside the stick readout.
        let s = samples.last().copied().unwrap_or_default();
        ui.add_space(8.0);
        for (side, out, digital) in [
            (Text::PhobL.get(), s.triggers[0], s.l),
            (Text::PhobR.get(), s.triggers[1], s.r),
        ] {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(egui::RichText::new(side).monospace().small().strong());
                let bar_w = (ui.available_width() - 62.0).max(60.0);
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(bar_w, 9.0), egui::Sense::hover());
                let p = ui.painter();
                let v = ui.visuals();
                p.rect_filled(rect, 3.0, v.extreme_bg_color);
                let frac = f32::from(out) / 255.0;
                if frac > 0.0 {
                    let mut fill = rect;
                    fill.set_width((rect.width() * frac).max(2.0));
                    let col = if digital {
                        v.selection.bg_fill
                    } else {
                        v.strong_text_color()
                    };
                    p.rect_filled(fill, 3.0, col);
                }
                // Lightshield 43 tick mark.
                let ls_x = rect.left() + rect.width() * (f32::from(LIGHTSHIELD_THRESHOLD) / 255.0);
                p.line_segment(
                    [
                        egui::pos2(ls_x, rect.top()),
                        egui::pos2(ls_x, rect.bottom()),
                    ],
                    egui::Stroke::new(1.0, egui::Color32::from_rgb(0xF0, 0xB8, 0x38)),
                );
                let val_txt = if digital {
                    format!("{out:3} *")
                } else {
                    format!("{out:3}")
                };
                ui.label(egui::RichText::new(val_txt).monospace().small().weak());
            });
        }
        if samples.is_empty() {
            ui.add_space(6.0);
            empty_diag_status(ui, has_adapter, plugged, phob_on);
        }
    };

    if side_by_side {
        ui.horizontal_top(|ui| {
            let (ox_i, oy_i, cx_i, cy_i) = paint_gate(ui);
            ui.add_space(10.0);
            ui.vertical(|ui| {
                let right_w = (avail_w - size - 18.0).max(150.0);
                ui.set_width(right_w);
                ui.set_max_width(right_w);
                paint_readouts(ui, ox_i, oy_i, cx_i, cy_i);
            });
        });
    } else {
        let (ox_i, oy_i, cx_i, cy_i) = paint_gate(ui);
        ui.add_space(6.0);
        paint_readouts(ui, ox_i, oy_i, cx_i, cy_i);
    }
}

/// The Snapback diagnostic view: axis selector, Capture (200 ms) vs Live (1 s), Freeze toggle,
/// 1-frame (16.67 ms) grid lines, ±23 / ±64 / ±80 lines, raw vs filtered trace, and peak overshoot.
#[allow(clippy::too_many_arguments)]
fn show_snapback_view(
    ui: &mut egui::Ui,
    port: usize,
    state: &mut DiagViewState,
    samples: &[Sample],
    sample_seq: u64,
    has_adapter: bool,
    plugged: bool,
    phob_on: bool,
) {
    ui.horizontal_wrapped(|ui| {
        let axis_label = SnapbackAxis::ALL
            .iter()
            .find(|(a, _)| *a == state.snapback_axis)
            .map_or("", |(_, t)| t.get());
        let prev_axis = state.snapback_axis;
        egui::ComboBox::from_id_salt(("phob-snap-axis", port))
            .selected_text(axis_label)
            .width(96.0)
            .show_ui(ui, |ui| {
                for (a, t) in SnapbackAxis::ALL {
                    ui.selectable_value(&mut state.snapback_axis, a, t.get());
                }
            });
        if state.snapback_axis != prev_axis {
            state.last_capture = None;
            state.last_snapback_scan = None;
        }
        ui.selectable_value(
            &mut state.snapback_mode,
            SnapbackMode::Capture,
            Text::PhobCaptureMode.get(),
        );
        ui.selectable_value(
            &mut state.snapback_mode,
            SnapbackMode::Live,
            Text::PhobLiveMode.get(),
        );
        let was_frozen = state.freeze;
        ui.toggle_value(&mut state.freeze, Text::PhobFreeze.get());
        if !was_frozen && state.freeze {
            state.frozen_live = samples.to_vec();
        }
    });

    update_snapback_capture(state, samples, sample_seq);

    ui.add_space(4.0);
    let w = ui.available_width().max(200.0);
    let h = 190.0;
    let (r, painter) = ui.allocate_painter(egui::vec2(w, h), egui::Sense::hover());
    let rect = r.rect;
    let v = ui.visuals();
    painter.rect_filled(rect, 6.0, v.extreme_bg_color);

    let mid = rect.center().y;
    let y = |u: f32| mid - u.clamp(-105.0, 105.0) / 105.0 * (h / 2.0 - 6.0);
    let grid = egui::Stroke::new(0.8, v.widgets.noninteractive.bg_stroke.color);
    let dash_col = egui::Stroke::new(0.8, egui::Color32::from_rgba_unmultiplied(64, 200, 190, 90));
    let dz_col = egui::Stroke::new(
        0.9,
        egui::Color32::from_rgba_unmultiplied(240, 190, 60, 110),
    );

    // Horizontal threshold lines: ±80 rim, ±64 dash, ±23 deadzone, 0 neutral.
    for (val, stroke) in [
        (-RIM, grid),
        (RIM, grid),
        (-DASH_THRESHOLD, dash_col),
        (DASH_THRESHOLD, dash_col),
        (-DEADZONE, dz_col),
        (DEADZONE, dz_col),
        (0.0, grid),
    ] {
        painter.line_segment(
            [
                egui::pos2(rect.left(), y(val)),
                egui::pos2(rect.right(), y(val)),
            ],
            stroke,
        );
    }

    match state.snapback_mode {
        SnapbackMode::Capture => {
            // Vertical 1-frame (16.67 ms) grid lines across 200 ms.
            let mut f = FRAME_MS;
            while f < SNAPBACK_WINDOW_MS {
                let x = rect.left() + (f / SNAPBACK_WINDOW_MS) * w;
                painter.line_segment(
                    [egui::pos2(x, rect.top()), egui::pos2(x, rect.bottom())],
                    egui::Stroke::new(
                        0.6,
                        v.widgets.noninteractive.bg_stroke.color.gamma_multiply(0.6),
                    ),
                );
                f += FRAME_MS;
            }

            if let Some(cap) = &state.last_capture {
                let mut raw_pts = Vec::with_capacity(cap.points.len());
                let mut out_pts = Vec::with_capacity(cap.points.len());
                for &(t_ms, raw, out) in &cap.points {
                    let x = rect.left() + (t_ms / SNAPBACK_WINDOW_MS).clamp(0.0, 1.0) * w;
                    raw_pts.push(egui::pos2(x, y(raw)));
                    out_pts.push(egui::pos2(x, y(out)));
                }
                painter.add(egui::Shape::line(
                    raw_pts,
                    egui::Stroke::new(1.1, v.weak_text_color()),
                ));
                painter.add(egui::Shape::line(
                    out_pts,
                    egui::Stroke::new(1.8, v.strong_text_color()),
                ));
            } else {
                painter.text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    Text::PhobSnapbackPrompt.get(),
                    egui::FontId::proportional(11.0),
                    v.weak_text_color(),
                );
            }
        }
        SnapbackMode::Live => {
            let active = if state.freeze {
                &state.frozen_live[..]
            } else {
                samples
            };
            let total: f32 = active.iter().map(|s| s.step_ms).sum::<f32>().max(1.0);
            let span = total.min(1000.0);
            let mut t = total;
            let mut sent = Vec::new();
            let mut raw = Vec::new();
            for s in active.iter().rev() {
                if total - t > span {
                    break;
                }
                let x = rect.right() - (total - t) / span * w;
                let (rv, ov) = state.snapback_axis.extract(s);
                sent.push(egui::pos2(x, y(ov)));
                raw.push(egui::pos2(x, y(rv)));
                t -= s.step_ms;
            }
            painter.add(egui::Shape::line(
                raw,
                egui::Stroke::new(1.1, v.weak_text_color()),
            ));
            painter.add(egui::Shape::line(
                sent,
                egui::Stroke::new(1.8, v.strong_text_color()),
            ));
        }
    }

    // Small axis labels on the right edge (±64, ±23).
    for (val, txt) in [(DASH_THRESHOLD, "64"), (DEADZONE, "23")] {
        painter.text(
            egui::pos2(rect.left() + 4.0, y(val) - 2.0),
            egui::Align2::LEFT_BOTTOM,
            txt,
            egui::FontId::monospace(9.0),
            v.weak_text_color(),
        );
    }

    ui.add_space(6.0);
    if let Some(cap) = &state.last_capture {
        let out_i = cap.out_overshoot.round() as i32;
        let raw_i = cap.raw_overshoot.round() as i32;
        let crosses = cap.out_overshoot >= DEADZONE;
        let (status, color) = if crosses {
            (Text::PhobOvershootCrosses.get(), ui.visuals().warn_fg_color)
        } else {
            (
                Text::PhobOvershootClean.get(),
                egui::Color32::from_rgb(0x40, 0xC8, 0x60),
            )
        };
        ui.horizontal_wrapped(|ui| {
            ui.strong(Text::PhobOvershoot.with(&[("out", &out_i), ("raw", &raw_i)]));
            ui.colored_label(color, status);
        });
    } else if samples.is_empty() {
        empty_diag_status(ui, has_adapter, plugged, phob_on);
    }
}

/// Side-by-side L and R vertical trigger bars: faint raw vs bright output analog, `43` lightshield
/// threshold line, numeric `raw → out` values, and an explicit `Click` badge.
fn show_triggers_view(
    ui: &mut egui::Ui,
    samples: &[Sample],
    has_adapter: bool,
    plugged: bool,
    phob_on: bool,
) {
    let s = samples.last().copied().unwrap_or_default();
    let total_w = ui.available_width().max(200.0);
    let col_w = ((total_w - 16.0) / 2.0).max(90.0);
    let bar_h = 170.0;

    ui.horizontal_top(|ui| {
        for (idx, (side, raw, out, digital)) in [
            (Text::PhobL.get(), s.sliders[0], s.triggers[0], s.l),
            (Text::PhobR.get(), s.sliders[1], s.triggers[1], s.r),
        ]
        .into_iter()
        .enumerate()
        {
            if idx == 1 {
                ui.add_space(16.0);
            }
            ui.vertical(|ui| {
                ui.set_width(col_w);
                ui.vertical_centered(|ui| {
                    ui.strong(side);
                    ui.add_space(4.0);
                    let (r, painter) = ui.allocate_painter(
                        egui::vec2(col_w.min(110.0), bar_h),
                        egui::Sense::hover(),
                    );
                    let rect = r.rect;
                    let v = ui.visuals();
                    painter.rect_filled(rect, 4.0, v.extreme_bg_color);

                    let pad = 6.0;
                    let inner = rect.shrink(pad);
                    let ih = inner.height();
                    // Faint raw bar (full inner width).
                    let raw_h = ih * (raw as f32 / 255.0);
                    let raw_rect = egui::Rect::from_min_max(
                        egui::pos2(inner.left(), inner.bottom() - raw_h),
                        inner.right_bottom(),
                    );
                    painter.rect_filled(raw_rect, 2.0, v.widgets.inactive.bg_fill);

                    // Bright output bar (centered narrower bar).
                    let out_h = ih * (out as f32 / 255.0);
                    let out_inset = inner.width() * 0.22;
                    let out_rect = egui::Rect::from_min_max(
                        egui::pos2(inner.left() + out_inset, inner.bottom() - out_h),
                        egui::pos2(inner.right() - out_inset, inner.bottom()),
                    );
                    painter.rect_filled(out_rect, 2.0, v.strong_text_color());

                    // 43 lightshield threshold line.
                    let ls_y = inner.bottom() - ih * (LIGHTSHIELD_THRESHOLD as f32 / 255.0);
                    let ls_color = egui::Color32::from_rgb(0xF0, 0xB8, 0x38);
                    painter.line_segment(
                        [
                            egui::pos2(rect.left() + 2.0, ls_y),
                            egui::pos2(rect.right() - 2.0, ls_y),
                        ],
                        egui::Stroke::new(1.2, ls_color),
                    );
                    painter.text(
                        egui::pos2(rect.right() - 4.0, ls_y - 2.0),
                        egui::Align2::RIGHT_BOTTOM,
                        "43",
                        egui::FontId::monospace(9.5),
                        ls_color,
                    );

                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new(format!("{raw:3} \u{2192} {out:3}"))
                            .monospace()
                            .small(),
                    );
                    ui.add_space(4.0);
                    // Explicit Click badge.
                    let (fill, stroke, text_col) = {
                        let v = ui.visuals();
                        if digital {
                            (
                                v.selection.bg_fill,
                                v.selection.stroke,
                                egui::Color32::WHITE,
                            )
                        } else {
                            (
                                egui::Color32::TRANSPARENT,
                                v.widgets.noninteractive.bg_stroke,
                                v.weak_text_color(),
                            )
                        }
                    };
                    egui::Frame::new()
                        .fill(fill)
                        .stroke(stroke)
                        .corner_radius(10.0)
                        .inner_margin(egui::Margin::symmetric(10, 2))
                        .show(ui, |ui| {
                            ui.label(
                                egui::RichText::new(Text::PhobClick.get())
                                    .small()
                                    .strong()
                                    .color(text_col),
                            );
                        });
                });
            });
        }
    });
    ui.add_space(6.0);
    ui.weak(egui::RichText::new(Text::PhobLightshield.get()).small());
    if samples.is_empty() {
        empty_diag_status(ui, has_adapter, plugged, phob_on);
    }
}

fn empty_diag_status(ui: &mut egui::Ui, has_adapter: bool, plugged: bool, _phob_on: bool) {
    let msg = if !has_adapter {
        Text::PhobNoAdapter.get()
    } else if !plugged {
        Text::PhobNotPlugged.get()
    } else {
        Text::PhobWaitingSamples.get()
    };
    ui.add_space(2.0);
    ui.weak(egui::RichText::new(msg).small());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let f = std::env::temp_dir().join(format!("melee-hd-phob-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&f);
        f
    }

    #[test]
    fn profiles_and_ports_are_kept() {
        let f = folder("keep");
        let mut p = PhobPanel::load(f.clone());
        let name = p.new_name();
        assert_eq!(name, "Controller 1");
        let name = p.create(name).unwrap();
        p.profiles.get_mut(&name).unwrap().settings.l_mode = 3;
        assert!(p.save_profile(&name));
        p.ports[2] = Port {
            on: true,
            profile: name.clone(),
        };
        p.ports[0] = Port {
            on: false,
            profile: name.clone(),
        };
        p.save_ports();
        let back = PhobPanel::load(f.clone());
        assert_eq!(back.ports, p.ports);
        assert_eq!(back.profiles, p.profiles);
        assert_eq!(back.profile_on(2).unwrap().settings.l_mode, 3);
        assert!(back.profile_on(0).is_none());
        let _ = std::fs::remove_dir_all(&f);
    }

    #[test]
    fn a_port_naming_a_missing_profile_is_off() {
        let f = folder("missing");
        std::fs::create_dir_all(&f).unwrap();
        std::fs::write(
            f.join("ports.txt"),
            "adapter-port-1 = on Gone\nadapter-port-9 = on X\n",
        )
        .unwrap();
        let p = PhobPanel::load(f.clone());
        assert!(!p.ports[0].on);
        assert_eq!(p.ports[0].profile, "Gone");
        let _ = std::fs::remove_dir_all(&f);
    }

    #[test]
    fn ports_name_is_rejected_case_insensitively() {
        let f = folder("ports-reject");
        let mut p = PhobPanel::load(f.clone());
        let first = p.create("Main".into()).unwrap();
        for bad in ["ports", "PORTS", "Ports", "  ports  "] {
            assert_eq!(
                p.validate_profile_name(bad, None),
                Err(Text::PhobNameReserved)
            );
            assert_eq!(p.create(bad.into()), Err(Text::PhobNameReserved));
            assert_eq!(p.rename_profile(&first, bad), Err(Text::PhobNameReserved));
        }
        assert_eq!(
            p.validate_profile_name("   ", None),
            Err(Text::PhobNameEmpty)
        );
        let _ = std::fs::remove_dir_all(&f);
    }

    #[test]
    fn punctuated_name_round_trips_and_stays_enabled_after_reload() {
        let f = folder("punctuated");
        let mut p = PhobPanel::load(f.clone());
        let orig = p.create("Controller 1".into()).unwrap();
        p.ports[0] = Port {
            on: true,
            profile: orig.clone(),
        };
        p.profiles.get_mut(&orig).unwrap().settings.x_snapback = 7;
        p.save_profile(&orig);
        p.save_ports();

        let renamed = p.rename_profile(&orig, "Fox's Phob!").unwrap();
        assert_eq!(renamed, "Fox_s Phob_");
        assert_eq!(p.ports[0].profile, "Fox_s Phob_");
        assert!(f.join("Fox_s Phob_.txt").exists());
        assert!(!f.join("Controller 1.txt").exists());

        let reloaded = PhobPanel::load(f.clone());
        assert!(reloaded.ports[0].on, "port stays enabled after reload");
        assert_eq!(reloaded.ports[0].profile, "Fox_s Phob_");
        assert_eq!(reloaded.profile_on(0).unwrap().settings.x_snapback, 7);
        let _ = std::fs::remove_dir_all(&f);
    }

    #[test]
    fn case_insensitive_collision_is_rejected_and_case_only_rename_preserves_file() {
        let f = folder("collision");
        let mut p = PhobPanel::load(f.clone());
        let a = p.create("Alpha".into()).unwrap();
        let b = p.create("Beta".into()).unwrap();
        assert_eq!(p.create("alpha".into()), Err(Text::PhobNameExists));
        assert_eq!(p.rename_profile(&b, "ALPHA"), Err(Text::PhobNameExists));
        // Punctuation collapsing to an existing canonical stem also collides.
        let c = p.create("My_Pad".into()).unwrap();
        assert_eq!(p.rename_profile(&b, "My!Pad"), Err(Text::PhobNameExists));
        assert!(p.profiles.contains_key(&c));

        // Case-only self-rename updates the directory entry's casing on macOS/Windows and leaves no
        // duplicate old file or temp file behind on Linux.
        p.profiles.get_mut(&a).unwrap().settings.y_snapback = 9;
        p.save_profile(&a);
        let renamed = p.rename_profile(&a, "ALPHA").unwrap();
        assert_eq!(renamed, "ALPHA");
        assert!(f.join("ALPHA.txt").exists());
        let names: Vec<String> = std::fs::read_dir(&f)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(names.iter().any(|n| n == "ALPHA.txt"), "got {names:?}");
        assert!(!names.iter().any(|n| n == "Alpha.txt"), "got {names:?}");
        assert!(
            !names.iter().any(|n| n.ends_with(".tmp")),
            "temp files must be cleaned up: {names:?}"
        );
        let back = PhobPanel::load(f.clone());
        assert_eq!(back.profiles.get("ALPHA").unwrap().settings.y_snapback, 9);
        let _ = std::fs::remove_dir_all(&f);
    }

    #[test]
    fn unicode_case_collision_and_case_only_rename_preserve_file() {
        let f = folder("unicode-collision");
        let mut p = PhobPanel::load(f.clone());
        let a = p.create("über".into()).unwrap();
        let b = p.create("Beta".into()).unwrap();
        assert_eq!(p.create("Über".into()), Err(Text::PhobNameExists));
        assert_eq!(p.rename_profile(&b, "Über"), Err(Text::PhobNameExists));

        p.profiles.get_mut(&a).unwrap().settings.y_snapback = 7;
        p.save_profile(&a);
        let renamed = p.rename_profile(&a, "Über").unwrap();
        assert_eq!(renamed, "Über");
        assert!(
            f.join("Über.txt").exists(),
            "Unicode case-only rename must not delete the saved profile on NTFS/APFS"
        );
        let names: Vec<String> = std::fs::read_dir(&f)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(names.iter().any(|n| n == "Über.txt"), "got {names:?}");
        assert!(!names.iter().any(|n| n == "über.txt"), "got {names:?}");
        assert!(
            !names.iter().any(|n| n.ends_with(".tmp")),
            "temp files must be cleaned up: {names:?}"
        );
        let back = PhobPanel::load(f.clone());
        assert_eq!(back.profiles.get("Über").unwrap().settings.y_snapback, 7);

        // Distinct-name rename also moves cleanly without leaking old or temp files.
        let renamed2 = p.rename_profile(&renamed, "Élan").unwrap();
        assert_eq!(renamed2, "Élan");
        assert!(f.join("Élan.txt").exists());
        assert!(!f.join("Über.txt").exists());
        let back2 = PhobPanel::load(f.clone());
        assert_eq!(back2.profiles.get("Élan").unwrap().settings.y_snapback, 7);
        let _ = std::fs::remove_dir_all(&f);
    }

    #[test]
    fn delete_profile_reassigns_ports_and_keeps_last_profile() {
        let f = folder("delete");
        let mut p = PhobPanel::load(f.clone());
        let a = p.create("Alpha".into()).unwrap();
        // Cannot delete the sole remaining profile.
        assert!(!p.delete_profile(&a, None));
        let b = p.create("Beta".into()).unwrap();
        p.ports[1] = Port {
            on: true,
            profile: b.clone(),
        };
        p.save_ports();

        assert!(p.delete_profile(&b, None));
        assert!(!p.profiles.contains_key(&b));
        assert!(!f.join("Beta.txt").exists());
        assert_eq!(p.ports[1].profile, a);
        assert!(p.ports[1].on);

        let back = PhobPanel::load(f.clone());
        assert_eq!(back.ports[1].profile, a);
        assert!(back.ports[1].on);
        let _ = std::fs::remove_dir_all(&f);
    }

    #[test]
    fn snapback_capture_detects_release_and_measures_overshoot() {
        // Hold right at +80 for 30 ms, release across neutral, raw bounces to -35 while filtered
        // stays at -12, then settle back to 0.
        let mut samples = Vec::new();
        for _ in 0..30 {
            samples.push(Sample {
                step_ms: 1.0,
                a: [80, 0],
                a_unfiltered: [82.0, 0.0],
                ..Default::default()
            });
        }
        let curve = [
            (70.0, 68.0),
            (50.0, 48.0),
            (20.0, 18.0),
            (0.0, 2.0),
            (-24.0, -8.0),
            (-35.0, -12.0),
            (-18.0, -6.0),
            (4.0, 1.0),
            (0.0, 0.0),
        ];
        for (raw, out) in curve {
            samples.push(Sample {
                step_ms: 4.0,
                a: [out as i32, 0],
                a_unfiltered: [raw, 0.0],
                ..Default::default()
            });
        }
        let seq = samples.len() as u64;
        let cap = extract_snapback_capture(&samples, SnapbackAxis::StickX, seq)
            .expect("release from +82 across +23 should trigger capture");
        assert_eq!(cap.release_dir, 1.0);
        assert_eq!(cap.trigger_seq, 32);
        assert!((cap.raw_overshoot - 35.0).abs() < 0.01);
        assert!((cap.out_overshoot - 12.0).abs() < 0.01);
        assert!(cap.cross_ms >= 15.0 && cap.cross_ms <= 24.0);
        assert!(cap.has_full_pre);

        // No rim deflection -> no capture.
        let gentle: Vec<Sample> = (0..40)
            .map(|_| Sample {
                step_ms: 2.0,
                a: [20, 0],
                a_unfiltered: [20.0, 0.0],
                ..Default::default()
            })
            .collect();
        assert!(
            extract_snapback_capture(&gentle, SnapbackAxis::StickX, gentle.len() as u64).is_none()
        );
    }

    #[test]
    fn melee_clamp_matches_hsd_pad_clamp_check3() {
        let (x, y) = melee_clamp(100, 0);
        assert_eq!((x, y), (80, 0));
        assert_eq!(
            format!("Melee ({:+.4}, {:+.4})", x as f32 / RIM, y as f32 / RIM),
            "Melee (+1.0000, +0.0000)"
        );

        let (x, y) = melee_clamp(-73, -68);
        assert_eq!((x, y), (-58, -54));
        assert_eq!(
            format!("Melee ({:+.4}, {:+.4})", x as f32 / RIM, y as f32 / RIM),
            "Melee (-0.7250, -0.6750)"
        );

        // Vectors at or within radius 80 stay unchanged.
        assert_eq!(melee_clamp(56, 56), (56, 56));
        assert_eq!(melee_clamp(-23, 0), (-23, 0));
        assert_eq!(melee_clamp(0, 0), (0, 0));
    }

    #[test]
    fn snapback_capture_preserves_aging_trace_against_clipped_overwrite() {
        let make_sample = |raw: f32, out: i32| Sample {
            step_ms: 1.0,
            a: [out, 0],
            a_unfiltered: [raw, 0.0],
            ..Default::default()
        };
        // Simulate a 1000-sample (1000 ms @ 1000 Hz) ring buffer timeline with monotonic `seq`.
        let mut diag = melee_phob::diag::Diag::default();
        // 40 ms held at rim (+80).
        for _ in 0..40 {
            diag.push(make_sample(80.0, 80));
        }
        // Release crosses neutral on sample index 40 (`trigger_seq == 40`), overshoots to -32,
        // settles over 60 ms.
        diag.push(make_sample(15.0, 10));
        diag.push(make_sample(-32.0, -10));
        for _ in 0..58 {
            diag.push(make_sample(0.0, 0));
        }

        let mut state = DiagViewState::default();
        // Partial post-trigger window (60 ms after trigger).
        let buf: Vec<Sample> = diag.samples().copied().collect();
        update_snapback_capture(&mut state, &buf, diag.seq());
        let partial = state.last_capture.clone().expect("initial capture");
        assert!(partial.has_full_pre);
        assert_eq!(partial.trigger_seq, 40);
        assert!((partial.cross_ms - SNAPBACK_PRE_MS).abs() < 1.5);
        assert!((partial.raw_overshoot - 32.0).abs() < 0.01);

        // Fill the rest of the 180 ms post-trigger window: same trigger updates cleanly.
        for _ in 0..140 {
            diag.push(make_sample(0.0, 0));
        }
        let buf: Vec<Sample> = diag.samples().copied().collect();
        update_snapback_capture(&mut state, &buf, diag.seq());
        let full = state.last_capture.clone().expect("full capture");
        assert_eq!(full.trigger_seq, 40);
        assert!(full.points.len() > partial.points.len());
        assert!((full.span_ms() - SNAPBACK_WINDOW_MS).abs() < 2.0);
        assert!((full.cross_ms - SNAPBACK_PRE_MS).abs() < 1.5);

        // Age the ring buffer past ~985 ms so the trigger has only ~10 ms of pre-trigger left.
        for _ in 0..790 {
            diag.push(make_sample(0.0, 0));
        }
        let buf: Vec<Sample> = diag.samples().copied().collect();
        let clipped = extract_snapback_capture(&buf, SnapbackAxis::StickX, diag.seq())
            .expect("aging trigger still inside ring");
        assert_eq!(clipped.trigger_seq, 40);
        assert!(!clipped.has_full_pre, "trigger should now be pre-clipped");
        assert!(clipped.cross_ms < SNAPBACK_PRE_MS);

        // Updating state must preserve the complete capture instead of overwriting it.
        update_snapback_capture(&mut state, &buf, diag.seq());
        assert_eq!(state.last_capture.as_ref(), Some(&full));

        // A genuinely new release with full pre-trigger context replaces the old capture.
        for _ in 0..30 {
            diag.push(make_sample(-80.0, -80));
        }
        let expected_new_seq = diag.seq();
        diag.push(make_sample(-10.0, -5));
        diag.push(make_sample(45.0, 15));
        let buf: Vec<Sample> = diag.samples().copied().collect();
        update_snapback_capture(&mut state, &buf, diag.seq());
        let newer = state.last_capture.as_ref().expect("newer capture");
        assert_eq!(newer.trigger_seq, expected_new_seq);
        assert_eq!(newer.release_dir, -1.0);
        assert!((newer.raw_overshoot - 45.0).abs() < 0.01);
    }

    #[test]
    fn snapback_capture_grows_across_rounded_step_ms_and_resets_after_seq_restart() {
        // Simulate 600 Hz polling where `Phob::step()` rounds 1.667 ms up to `step_ms = 2.0`:
        // wall-clock reconstruction would drift by >30 ms across the 180 ms post-trigger window,
        // whereas exact `trigger_seq` tracking keeps growing the waveform cleanly to 200 ms.
        let mut diag = melee_phob::diag::Diag::default();
        let push = |d: &mut melee_phob::diag::Diag, raw: f32, out: i32| {
            d.push(Sample {
                step_ms: 2.0,
                a: [out, 0],
                a_unfiltered: [raw, 0.0],
                ..Default::default()
            });
        };
        // Pre-fill past ring capacity so `seq > samples.len()` exercises eviction offset math.
        for _ in 0..(melee_phob::diag::Diag::CAPACITY + 50) {
            push(&mut diag, 0.0, 0);
        }
        // Hold at rim (+80) for 20 samples (40 ms of step_ms).
        for _ in 0..20 {
            push(&mut diag, 80.0, 80);
        }
        let expected_trigger_seq = diag.seq();
        // Trigger sample + overshoot.
        push(&mut diag, 18.0, 14);
        push(&mut diag, -28.0, -9);

        let mut state = DiagViewState::default();
        let samples: Vec<Sample> = diag.samples().copied().collect();
        update_snapback_capture(&mut state, &samples, diag.seq());
        let first = state.last_capture.clone().expect("initial capture");
        assert_eq!(first.trigger_seq, expected_trigger_seq);
        assert!(first.span_ms() < 30.0);

        // Feed the remaining ~180 ms post-trigger samples incrementally (each with `step_ms = 2.0`),
        // verifying the waveform never freezes mid-capture and reaches the full 200 ms window.
        let mut prev_len = first.points.len();
        for batch in 0..9 {
            for _ in 0..10 {
                push(&mut diag, 0.0, 0);
            }
            let samples: Vec<Sample> = diag.samples().copied().collect();
            update_snapback_capture(&mut state, &samples, diag.seq());
            let cur = state.last_capture.as_ref().expect("growing capture");
            assert_eq!(cur.trigger_seq, expected_trigger_seq);
            assert!(
                cur.points.len() > prev_len || cur.span_ms() >= SNAPBACK_WINDOW_MS - 2.0,
                "capture froze at batch {batch}: len={} span={}",
                cur.points.len(),
                cur.span_ms()
            );
            prev_len = cur.points.len();
        }
        let complete = state.last_capture.as_ref().expect("complete capture");
        assert!(
            (complete.span_ms() - SNAPBACK_WINDOW_MS).abs() <= 2.0,
            "expected full 200 ms capture, got {} ms",
            complete.span_ms()
        );

        // If a fresh Processor restarts at seq == 0 (e.g. unobserved quick replug), the stale
        // high `trigger_seq` never blocks capturing a new release.
        let mut fresh = melee_phob::diag::Diag::default();
        for _ in 0..20 {
            push(&mut fresh, -80.0, -80);
        }
        let fresh_trigger_seq = fresh.seq();
        assert!(fresh_trigger_seq < expected_trigger_seq);
        push(&mut fresh, -10.0, -6);
        push(&mut fresh, 36.0, 12);
        let samples: Vec<Sample> = fresh.samples().copied().collect();
        update_snapback_capture(&mut state, &samples, fresh.seq());
        let replaced = state.last_capture.as_ref().expect("post-reset capture");
        assert_eq!(replaced.trigger_seq, fresh_trigger_seq);
        assert_eq!(replaced.release_dir, -1.0);
    }

    #[test]
    fn set_port_mode_stays_off_when_default_profile_creation_fails() {
        // Place a regular file at the folder path so creating the default profile fails.
        let blocker = folder("mode-fail-file");
        let _ = std::fs::remove_file(&blocker);
        std::fs::write(&blocker, b"not a directory").unwrap();

        let mut p = PhobPanel::load(blocker.clone());
        assert!(!p.is_on(0));
        assert!(p.profile_name(0).is_empty());

        p.set_port_mode(0, true, None);
        assert!(
            !p.is_on(0),
            "port mode must remain off when creating the default profile fails"
        );
        assert!(
            p.profile_name(0).is_empty(),
            "port profile must remain empty when default profile creation fails"
        );

        let _ = std::fs::remove_file(&blocker);
    }

    #[test]
    fn windows_reserved_device_names_are_rejected() {
        let f = folder("win-reserved");
        let mut p = PhobPanel::load(f.clone());
        let first = p.create("Main".into()).unwrap();
        for bad in [
            "CON", "con", "Prn", "AUX", "nul", "NUL", "COM1", "com9", "LPT1", "lpt9", "  CON  ",
        ] {
            assert_eq!(
                p.validate_profile_name(bad, None),
                Err(Text::PhobNameReserved),
                "{bad}"
            );
            assert_eq!(p.create(bad.into()), Err(Text::PhobNameReserved), "{bad}");
            assert_eq!(
                p.rename_profile(&first, bad),
                Err(Text::PhobNameReserved),
                "{bad}"
            );
        }
        // Non-reserved neighbors remain valid.
        assert!(p.validate_profile_name("COM0", None).is_ok());
        assert!(p.validate_profile_name("COM10", None).is_ok());
        assert!(p.validate_profile_name("CONSOLE", None).is_ok());
        let _ = std::fs::remove_dir_all(&f);
    }

    #[test]
    fn write_failure_surfaces_error_without_ghost_profile() {
        // Place a regular file at the folder path so writes into it fail on every OS.
        let blocker = folder("write-fail-file");
        let _ = std::fs::remove_file(&blocker);
        std::fs::write(&blocker, b"not a directory").unwrap();

        let mut p = PhobPanel::load(blocker.clone());
        assert_eq!(p.create("Ghost".into()), Err(Text::PhobSaveFailed));
        assert!(
            !p.profiles.contains_key("Ghost"),
            "failed create must not insert an unsavable ghost profile"
        );

        // Seed an in-memory profile and attempt a rename against the unwritable folder.
        p.profiles.insert("Existing".into(), Profile::default());
        assert_eq!(
            p.rename_profile("Existing", "Renamed"),
            Err(Text::PhobSaveFailed)
        );
        assert!(p.profiles.contains_key("Existing"));
        assert!(!p.profiles.contains_key("Renamed"));

        let _ = std::fs::remove_file(&blocker);
    }

    #[test]
    fn the_views_draw() {
        let samples: Vec<Sample> = (0..1500)
            .map(|i| {
                let t = i as f32 / 40.0;
                Sample {
                    step_ms: 8.0,
                    a: [(t.cos() * 80.0) as i32, (t.sin() * 80.0) as i32],
                    c: [0, (t.sin() * 60.0) as i32],
                    a_unfiltered: [t.cos() * 95.0, t.sin() * 95.0],
                    c_unfiltered: [0.0, 0.0],
                    sliders: [(i % 256) as u8, 30],
                    triggers: [(i % 200) as u8, 0],
                    l: i % 3 == 0,
                    r: false,
                }
            })
            .collect();
        let ctx = egui::Context::default();
        let mut state = DiagViewState {
            melee_zones: true,
            ..Default::default()
        };
        let seq = samples.len() as u64;
        for empty in [false, true] {
            let (s, q): (&[Sample], u64) = if empty { (&[], 0) } else { (&samples, seq) };
            let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
                show_stick_view(ui, &mut state, s, Some(Some(2)), true, true, true);
                show_snapback_view(ui, 0, &mut state, s, q, true, true, true);
                show_triggers_view(ui, s, true, true, true);
            });
        }
    }

    #[test]
    fn file_names_are_safe() {
        assert_eq!(file_name("Sarah's pad 2"), "Sarah_s pad 2.txt");
        assert_eq!(file_name("../x"), "___x.txt");
    }

    #[test]
    fn prompts() {
        let mut cal = melee_phob::Calibration::start(WhichStick::A, Default::default());
        assert_eq!(prompt(&cal), Text::PhobCentrePrompt.get());
        cal.step = 1;
        assert_eq!(
            prompt(&cal),
            "Hold the stick at the right notch and press A"
        );
        cal.step = 17;
        assert!(prompt(&cal).contains("right, toward up-right"));
        cal.step = 32;
        assert_eq!(prompt(&cal), "Adjust the up-right notch");
    }

    #[test]
    fn hand_named_profile_edits_and_deletes_original_file_without_splitting() {
        let dir =
            std::env::temp_dir().join(format!("melee_phob_hand_named_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let hand = dir.join("My.Profile.txt");
        let other = dir.join("Backup.txt");
        std::fs::write(&hand, Profile::default().to_text()).unwrap();
        std::fs::write(&other, Profile::default().to_text()).unwrap();

        let mut panel = PhobPanel::load(dir.clone());
        assert!(panel.profiles.contains_key("My.Profile"));
        assert!(panel.save_profile("My.Profile"));
        assert!(hand.is_file());
        assert!(
            !dir.join("My_Profile.txt").exists(),
            "saving a hand-named profile must not create a duplicate canonicalized file"
        );
        assert!(panel.delete_profile("My.Profile", None));
        assert!(!hand.exists(), "deleting must remove the original file");

        let reloaded = PhobPanel::load(dir.clone());
        assert!(!reloaded.profiles.contains_key("My.Profile"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_refuses_to_overwrite_unrelated_existing_file() {
        let dir =
            std::env::temp_dir().join(format!("melee_phob_rename_collide_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("Alpha.txt");
        let unrelated = dir.join("Occupied.txt");
        std::fs::write(&src, Profile::default().to_text()).unwrap();
        // Non-UTF-8 bytes so `PhobPanel::load` skips it rather than loading it as a profile.
        std::fs::write(&unrelated, [0xFFu8, 0xFE, 0x00, 0x42]).unwrap();

        let mut panel = PhobPanel::load(dir.clone());
        assert!(panel.profiles.contains_key("Alpha"));
        assert!(!panel.profiles.contains_key("Occupied"));
        assert_eq!(
            panel.rename_profile("Alpha", "Occupied"),
            Err(Text::PhobNameExists)
        );
        assert_eq!(std::fs::read(&unrelated).unwrap(), [0xFF, 0xFE, 0x00, 0x42]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_recovers_case_only_profile_rename_and_snapback_caches_unchanged_ring() {
        let dir =
            std::env::temp_dir().join(format!("melee_phob_case_recover_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Simulate an interrupted case-only rename: `fox.txt` is on disk while `ports.txt` still
        // names `Fox`.
        std::fs::write(dir.join("fox.txt"), Profile::default().to_text()).unwrap();
        std::fs::write(dir.join("ports.txt"), "adapter-port-1 = on Fox\n").unwrap();

        let panel = PhobPanel::load(dir.clone());
        assert!(
            panel.is_on(0),
            "port 1 must stay enabled after case-only rename"
        );
        assert_eq!(panel.profile_name(0), "fox");
        let _ = std::fs::remove_dir_all(&dir);

        // Snapback update caches by (seq, axis) and reuses its timestamp buffer without realloc.
        let mut state = DiagViewState::default();
        let samples = vec![Sample::passthrough(1.0, [0, 0], [0, 0], [0, 0], false, false); 64];
        update_snapback_capture(&mut state, &samples, 64);
        assert_eq!(
            state.last_snapback_scan,
            Some((64, SnapbackAxis::default()))
        );
        let cap_ptr = state.snapback_times.as_ptr();
        let cap_len = state.snapback_times.capacity();
        assert!(cap_len >= 64);
        // Same (seq, axis): skips rescan completely.
        update_snapback_capture(&mut state, &samples, 64);
        assert_eq!(state.snapback_times.as_ptr(), cap_ptr);
        // New seq: reuses existing scratch buffer without reallocating.
        update_snapback_capture(&mut state, &samples, 65);
        assert_eq!(
            state.last_snapback_scan,
            Some((65, SnapbackAxis::default()))
        );
        assert_eq!(state.snapback_times.as_ptr(), cap_ptr);
        assert_eq!(state.snapback_times.capacity(), cap_len);

        // Clearing `last_capture` on axis switch while frozen must also invalidate
        // `last_snapback_scan` so switching X -> Y -> X and unfreezing rebuilds the capture.
        let mut release_samples = Vec::new();
        for _ in 0..30 {
            release_samples.push(Sample::passthrough(
                1.0,
                [90, 0],
                [0, 0],
                [0, 0],
                false,
                false,
            ));
        }
        release_samples.push(Sample::passthrough(
            1.0,
            [0, 0],
            [0, 0],
            [0, 0],
            false,
            false,
        ));
        for _ in 0..20 {
            release_samples.push(Sample::passthrough(
                1.0,
                [-30, 0],
                [0, 0],
                [0, 0],
                false,
                false,
            ));
        }
        let mut s = DiagViewState::default();
        let seq = release_samples.len() as u64;
        update_snapback_capture(&mut s, &release_samples, seq);
        assert!(s.last_capture.is_some());
        s.freeze = true;
        // Simulate switching axis away and back while frozen (clearing both capture & scan key).
        s.last_capture = None;
        s.last_snapback_scan = None;
        s.freeze = false;
        update_snapback_capture(&mut s, &release_samples, seq);
        assert!(
            s.last_capture.is_some(),
            "unfreezing after frozen axis round-trip must rebuild capture on unchanged samples"
        );
    }

    #[test]
    fn load_recovers_interrupted_case_only_rename_without_losing_port_assignment() {
        let dir = std::env::temp_dir().join(format!(
            "melee-hd-phob-recover-rename-{}-{}",
            std::process::id(),
            RENAME_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let profile_text = Profile::default().to_text();
        std::fs::write(dir.join(".rename-old-42-0--Fox.TXT.tmp"), &profile_text).unwrap();
        std::fs::write(dir.join(".rename-new-42-0--fox.txt.tmp"), &profile_text).unwrap();
        std::fs::write(dir.join(".rename-new-42-1--orphan.txt.tmp"), &profile_text).unwrap();
        std::fs::write(dir.join("ports.txt"), "adapter-port-1 = on Fox\n").unwrap();

        let panel = PhobPanel::load(dir.clone());
        assert!(panel.profiles.contains_key("fox"));
        assert!(dir.join("fox.txt").exists());
        assert!(!dir.join(".rename-old-42-0--Fox.TXT.tmp").exists());
        assert!(!dir.join(".rename-new-42-0--fox.txt.tmp").exists());
        assert!(!dir.join(".rename-new-42-1--orphan.txt.tmp").exists());
        assert!(panel.ports[0].on);
        assert_eq!(panel.ports[0].profile, "fox");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_renames_to_same_destination_never_lose_a_calibration() {
        let dir = std::env::temp_dir().join(format!(
            "melee-hd-phob-concurrent-rename-{}-{}",
            std::process::id(),
            RENAME_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut p1 = Profile::default();
        p1.settings.x_snapback = 3;
        let mut p2 = Profile::default();
        p2.settings.x_snapback = 7;
        std::fs::write(dir.join("Alpha.txt"), p1.to_text()).unwrap();
        std::fs::write(dir.join("Beta.txt"), p2.to_text()).unwrap();

        let dir_a = dir.clone();
        let dir_b = dir.clone();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let b1 = barrier.clone();
        let b2 = barrier.clone();

        let t1 = std::thread::spawn(move || {
            let mut panel = PhobPanel::load(dir_a);
            b1.wait();
            panel.rename_profile("Alpha", "Target")
        });
        let t2 = std::thread::spawn(move || {
            let mut panel = PhobPanel::load(dir_b);
            b2.wait();
            panel.rename_profile("Beta", "Target")
        });
        let r1 = t1.join().unwrap();
        let r2 = t2.join().unwrap();

        assert_eq!(
            usize::from(r1.is_ok()) + usize::from(r2.is_ok()),
            1,
            "exactly one concurrent rename must win: r1={r1:?} r2={r2:?}"
        );
        let loser_err = r1.as_ref().err().or(r2.as_ref().err()).unwrap();
        assert!(matches!(loser_err, Text::PhobNameExists));

        // Both calibrations must still exist on disk (one at Target.txt, the other at its original).
        let reloaded = PhobPanel::load(dir.clone());
        let mut vals: Vec<i32> = reloaded
            .profiles
            .values()
            .map(|p| p.settings.x_snapback)
            .collect();
        vals.sort_unstable();
        assert_eq!(vals, vec![3, 7]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// When another instance saves a newer calibration or renames another port's profile in the
    /// same folder, a stale instance renaming a profile must preserve the newer on-disk
    /// calibration and merge `ports.txt` rather than clobbering either.
    #[test]
    fn rename_preserves_fresher_on_disk_calibration_and_merges_ports() {
        let dir = folder("rename-stale-merge");
        let mut a = PhobPanel::load(dir.clone());
        a.create("Alpha".into()).unwrap();
        a.create("Beta".into()).unwrap();
        a.ports[0] = Port {
            on: true,
            profile: "Alpha".into(),
        };
        a.ports[1] = Port {
            on: true,
            profile: "Beta".into(),
        };
        assert!(a.save_ports());

        // Second instance loads the same folder with the older Alpha calibration (x_snapback = 0).
        let mut b = PhobPanel::load(dir.clone());

        // Instance A saves a fresher calibration on Alpha and renames Beta -> Gamma.
        a.profiles.get_mut("Alpha").unwrap().settings.x_snapback = 9;
        assert!(a.save_profile("Alpha"));
        assert_eq!(a.rename_profile("Beta", "Gamma").unwrap(), "Gamma");

        // Instance B (still holding stale Alpha and stale Beta port) renames Alpha -> Alpha2.
        assert_eq!(b.rename_profile("Alpha", "Alpha2").unwrap(), "Alpha2");
        assert_eq!(
            b.profiles.get("Alpha2").unwrap().settings.x_snapback,
            9,
            "in-memory renamed profile must adopt the fresher on-disk calibration"
        );

        let reloaded = PhobPanel::load(dir.clone());
        assert_eq!(
            reloaded.profiles.get("Alpha2").unwrap().settings.x_snapback,
            9,
            "rename from stale instance must not erase another instance's calibration"
        );
        assert_eq!(reloaded.ports[0].profile, "Alpha2");
        assert!(reloaded.ports[0].on);
        assert_eq!(
            reloaded.ports[1].profile, "Gamma",
            "rename must preserve concurrent port updates made by another instance"
        );
        assert!(reloaded.ports[1].on);

        // Renaming a profile that another instance already renamed away must fail instead of
        // resurrecting a stale deleted copy.
        assert_eq!(b.rename_profile("Beta", "Beta2"), Err(Text::PhobSaveFailed));
        assert!(!dir.join("Beta2.txt").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_save_preserves_fresher_on_disk_calibration_and_refuses_resurrection() {
        let dir = folder("settings-merge-and-no-resurrect");
        let mut a = PhobPanel::load(dir.clone());
        a.create("Alpha".into()).unwrap();
        let mut b = PhobPanel::load(dir.clone());

        // Instance A saves a fresher stick-A calibration on Alpha.
        let mut cal = melee_phob::StickCal::default();
        cal.points_x[0] = 0.125;
        a.profiles.get_mut("Alpha").unwrap().a = Some(cal);
        assert_eq!(
            a.save_profile_merged("Alpha", true, false, false, false),
            (true, false, false)
        );

        // Instance B edits only settings (still holding stale stick-A = None).
        b.profiles.get_mut("Alpha").unwrap().settings.x_snapback = 6;
        assert_eq!(
            b.save_profile_merged("Alpha", false, false, true, false),
            (true, true, false)
        );
        assert_eq!(
            b.profiles.get("Alpha").unwrap().a,
            Some(cal),
            "settings save must adopt fresher on-disk calibration into memory"
        );
        let reloaded = PhobPanel::load(dir.clone());
        let alpha = reloaded.profiles.get("Alpha").unwrap();
        assert_eq!(alpha.settings.x_snapback, 6);
        assert_eq!(alpha.a, Some(cal));

        // Instance A now saves a settings-only edit, then instance B flushes a deferred
        // calibration-only edit with a live adapter: B must adopt A's settings and push them
        // to the live processor in place.
        a.profiles.get_mut("Alpha").unwrap().settings.y_snapback = 7;
        assert_eq!(
            a.save_profile_merged("Alpha", false, false, true, false),
            (true, false, false)
        );
        let adapter = Adapter::disconnected();
        b.ports[0] = Port {
            on: true,
            profile: "Alpha".into(),
        };
        adapter.set_phob(0, Some(b.profiles.get("Alpha").unwrap().clone()));
        let mut cal_c = melee_phob::StickCal::default();
        cal_c.points_y[0] = 0.25;
        b.profiles.get_mut("Alpha").unwrap().c = Some(cal_c);
        b.mark_pending("Alpha", false, true, false);
        b.flush_pending_saves_now(Some(&adapter));
        assert_eq!(b.profiles.get("Alpha").unwrap().settings.y_snapback, 7);
        assert_eq!(
            adapter.phob(0, |p| p.profile().settings.y_snapback),
            Some(7),
            "deferred calibration merge must push adopted settings to live processor"
        );

        // If instance A renames Alpha away, instance B's save must refuse to resurrect Alpha.txt.
        assert_eq!(
            a.rename_profile("Alpha", "AlphaRenamed").unwrap(),
            "AlphaRenamed"
        );
        b.profiles.get_mut("Alpha").unwrap().settings.x_snapback = 2;
        assert_eq!(
            b.save_profile_merged("Alpha", false, false, true, false),
            (false, false, false)
        );
        assert!(!dir.join("Alpha.txt").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_port_preserves_other_ports_and_concurrent_delete_keeps_last_profile() {
        let dir = folder("save-port-and-concurrent-delete");
        let mut a = PhobPanel::load(dir.clone());
        a.create("Alpha".into()).unwrap();
        a.create("Beta".into()).unwrap();
        a.ports[0] = Port {
            on: true,
            profile: "Alpha".into(),
        };
        a.ports[1] = Port {
            on: true,
            profile: "Beta".into(),
        };
        assert!(a.save_ports());

        let mut b = PhobPanel::load(dir.clone());

        // Instance A renames Beta -> Gamma (updating ports.txt port 1 to Gamma).
        assert_eq!(a.rename_profile("Beta", "Gamma").unwrap(), "Gamma");

        // Instance B toggles port 0 off via `set_port_mode` (`save_port(0)`): port 1 must stay Gamma
        // on disk while B's own port 1 assignment stays aligned with B's live adapter processor.
        b.set_port_mode(0, false, None);
        assert_eq!(b.ports[1].profile, "Beta");
        let after_toggle = PhobPanel::load(dir.clone());
        assert!(!after_toggle.ports[0].on);
        assert_eq!(after_toggle.ports[0].profile, "Alpha");
        assert!(after_toggle.ports[1].on);
        assert_eq!(
            after_toggle.ports[1].profile, "Gamma",
            "saving port 0 must not overwrite port 1's rename by another instance"
        );

        // Toggling B's stale port 1 (which still references removed Beta) must refuse to write
        // a dangling profile assignment into ports.txt.
        b.set_port_mode(1, false, None);
        assert!(b.ports[1].on, "stale port toggle must roll back on failure");
        let after_stale = PhobPanel::load(dir.clone());
        assert_eq!(after_stale.ports[1].profile, "Gamma");
        assert!(after_stale.ports[1].on);

        // Concurrent delete race: reload two instances seeing both Alpha and Gamma, delete Gamma
        // in A, then B tries to delete Alpha (the last remaining profile on disk) and must fail.
        let mut c = PhobPanel::load(dir.clone());
        let mut d = PhobPanel::load(dir.clone());
        assert!(c.delete_profile("Gamma", None));
        assert!(
            !d.delete_profile("Alpha", None),
            "deleting the last on-disk profile must fail even when another instance deleted the peer"
        );
        assert!(dir.join("Alpha.txt").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nonblocking_flush_skips_when_disk_lock_is_held() {
        let dir = folder("nonblocking-flush-lock");
        let mut panel = PhobPanel::load(dir.clone());
        panel.create("Alpha".into()).unwrap();
        panel.profiles.get_mut("Alpha").unwrap().settings.x_snapback = 5;
        panel.mark_pending("Alpha", false, false, true);

        let held_lock = open_rename_lock(&dir).unwrap();
        held_lock.lock().unwrap();
        let t0 = std::time::Instant::now();
        panel.flush_pending_saves(None);
        assert!(
            t0.elapsed() < std::time::Duration::from_millis(250),
            "nonblocking flush must fail fast on WouldBlock without blocking gameplay"
        );
        assert!(
            panel.pending_saves.contains_key("Alpha"),
            "pending save must stay queued for later retry when lock is contended"
        );
        drop(held_lock);

        panel.flush_pending_saves_now(None);
        assert!(panel.pending_saves.is_empty());
        let reloaded = PhobPanel::load(dir.clone());
        assert_eq!(
            reloaded.profiles.get("Alpha").unwrap().settings.x_snapback,
            5
        );

        // Drag-deferred saves must NOT flush while `dragging` is active before debounce expires,
        // and MUST flush immediately once `release_drag_saves()` promotes them.
        panel.profiles.get_mut("Alpha").unwrap().settings.x_snapback = 8;
        panel.mark_pending_at(
            "Alpha",
            false,
            false,
            true,
            std::time::Instant::now() + std::time::Duration::from_secs(60),
            true,
        );
        panel.flush_pending_saves(None);
        assert!(
            panel.pending_saves.contains_key("Alpha"),
            "drag-deferred save must remain pending while pointer is still held"
        );
        assert_eq!(
            PhobPanel::load(dir.clone())
                .profiles
                .get("Alpha")
                .unwrap()
                .settings
                .x_snapback,
            5
        );
        panel.release_drag_saves();
        panel.flush_pending_saves(None);
        assert!(panel.pending_saves.is_empty());
        assert_eq!(
            PhobPanel::load(dir.clone())
                .profiles
                .get("Alpha")
                .unwrap()
                .settings
                .x_snapback,
            8
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_profile_with_adapter_syncs_adopted_settings_and_calibration() {
        let dir = folder("rename-syncs-adapter");
        let mut a = PhobPanel::load(dir.clone());
        a.create("Alpha".into()).unwrap();
        a.ports[0] = Port {
            on: true,
            profile: "Alpha".into(),
        };
        assert!(a.save_ports());

        let mut b = PhobPanel::load(dir.clone());
        let adapter = Adapter::disconnected();
        adapter.set_phob(0, Some(b.profiles.get("Alpha").unwrap().clone()));

        // Instance A updates Alpha's settings and A-stick calibration on disk.
        let mut cal_a = melee_phob::StickCal::default();
        cal_a.points_x[0] = 0.5;
        let prof_a = a.profiles.get_mut("Alpha").unwrap();
        prof_a.settings.y_snapback = 9;
        prof_a.a = Some(cal_a);
        assert_eq!(
            a.save_profile_merged("Alpha", true, false, true, false),
            (true, false, false)
        );

        // Instance B renames Alpha -> Alpha2 with a live adapter: adopted settings and calibration
        // must reach port 0's active processor without requiring a manual reload.
        assert_eq!(
            b.rename_profile_with_adapter("Alpha", "Alpha2", Some(&adapter))
                .unwrap(),
            "Alpha2"
        );
        assert_eq!(
            adapter.phob(0, |p| p.profile().settings.y_snapback),
            Some(9),
            "rename must push adopted settings to active ports"
        );
        assert_eq!(
            adapter.phob(0, |p| p.profile().a.map(|c| c.points_x[0])),
            Some(Some(0.5)),
            "rename must push adopted calibrations to active ports"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
