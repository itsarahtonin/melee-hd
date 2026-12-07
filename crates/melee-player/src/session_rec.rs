//! The player's session recordings: every `PADRead` the game takes from power-on, as ssbm-rs's
//! runner records a session (`SSBMINP1` version 2, melee-sim's `game::inputs`), with the card the
//! session started with beside it (`FILE.card`), so a session played here plays again in
//! ssbm-rs (`--inputs FILE`) and in the oracle.
//!
//! The file is `SSBMINP1`, the version (2), the disc rate in bytes a second (0 for Slippi's
//! fast disc speed), flags (1 sound mixed, 2 a card beside it, 4 the Slippi ruleset, 8 and
//! 0x70 the debug level), the clock at power-on (time
//! base ticks from 2000-01-01), the DTV status, the SRAM's language and flags; then a byte per
//! read: 0 for the controllers of the read before, else 1 and the four controllers, 11 bytes
//! each. Written as the session runs, flushed every couple of seconds.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, TryLockError, Weak};
use std::time::{Duration, Instant};

use melee_sim::audio::clock::{DRIVE_RATE, DiscSpeed};
use melee_sim::audio::dsp::DspModel;
use melee_sim::game::inputs::{CARD, DOLPHIN_DISC, MAGIC, SLIPPI_RULESET, SOUND};
use melee_sim::game::session::Setup;
use melee_sim::game::state::Ruleset;
use melee_sim::input::controller::PadData;
use melee_sim::input::pad::{ERR_NONE, PadStatus};

const PAD_BYTES: usize = 11;

/// A read's controllers as ssbm-rs writes them: connected, the buttons big-endian, the
/// sticks, the triggers and the analog buttons; a controller not connected all zeros.
fn encode(pads: &PadData) -> [u8; 4 * PAD_BYTES] {
    let mut out = [0; 4 * PAD_BYTES];
    for (p, b) in pads.iter().zip(out.chunks_mut(PAD_BYTES)) {
        if p.err != ERR_NONE {
            continue;
        }
        let PadStatus {
            button,
            stick_x,
            stick_y,
            substick_x,
            substick_y,
            trigger_left,
            trigger_right,
            analog_a,
            analog_b,
            ..
        } = *p;
        let [b0, b1] = button.to_be_bytes();
        b.copy_from_slice(&[
            1,
            b0,
            b1,
            stick_x as u8,
            stick_y as u8,
            substick_x as u8,
            substick_y as u8,
            trigger_left,
            trigger_right,
            analog_a,
            analog_b,
        ]);
    }
    out
}

/// The header for a session with `setup`'s console, sound mixed or not, with a card beside it
/// or not.
pub fn header(setup: &Setup, card: bool) -> Vec<u8> {
    let mut h = MAGIC.to_vec();
    h.extend_from_slice(&2u32.to_le_bytes());
    // ssbm-rs's marks (its `05d550a`): a rate for a drive's pace, none and the flag for
    // Dolphin's fast speed, none alone for the flat model.
    let (rate, disc) = match setup.disc {
        DiscSpeed::Drive => (u64::from(DRIVE_RATE), 0),
        DiscSpeed::Fast => (0, DOLPHIN_DISC),
        DiscSpeed::FastFlat => (0, 0),
    };
    h.extend_from_slice(&rate.to_le_bytes());
    let sound = if setup.dsp == DspModel::Samples {
        SOUND
    } else {
        0
    };
    // A raised debug level, as ssbm-rs marks the file (level + 1, 0 for none), raised alone
    // (`DBLEVEL=N`) when no `/develop.ini` counts as found.
    let develop = setup.develop.map_or(0, |d| {
        use melee_sim::game::inputs::{DEVELOP_MASK, DEVELOP_SHIFT, LEVEL_ALONE};
        (((d.level + 1) as u8) << DEVELOP_SHIFT & DEVELOP_MASK)
            | if d.ini { 0 } else { LEVEL_ALONE }
    });
    let ruleset = match setup.ruleset {
        Ruleset::Vanilla => 0,
        Ruleset::Slippi => SLIPPI_RULESET,
    };
    h.push(sound | if card { CARD } else { 0 } | ruleset | develop | disc);
    h.extend_from_slice(&setup.power_on.to_le_bytes());
    // The SRAM's language: Melee never reads it (its language is the save's).
    h.extend_from_slice(&[u8::from(setup.dtv), 0, setup.sram_flags]);
    h
}

/// A session's recording as it's written.
pub struct Writer {
    out: Option<Arc<Mutex<Option<BufWriter<File>>>>>,
    last: Option<[u8; 4 * PAD_BYTES]>,
    reads: u64,
}

/// Shared handle that flushes a live [`Writer`] from the GPU hang watchdog thread if the main
/// thread is wedged inside a driver call.
#[derive(Clone)]
pub struct Flusher(Weak<Mutex<Option<BufWriter<File>>>>);

impl Flusher {
    /// Whether the underlying writer is still alive.
    pub fn alive(&self) -> bool {
        self.0.strong_count() > 0
    }

    /// Flushes any buffered reads to disk, waiting briefly if the game thread is mid-write so the
    /// watchdog can never deadlock here.
    pub fn flush(&self) {
        let Some(out) = self.0.upgrade() else {
            return;
        };
        let deadline = Instant::now() + Duration::from_millis(500);
        loop {
            match out.try_lock() {
                Ok(mut guard) => {
                    if let Some(writer) = guard.as_mut()
                        && let Err(e) = writer.flush()
                    {
                        eprintln!("the session's recording couldn't flush: {e}");
                    }
                    return;
                }
                Err(TryLockError::Poisoned(p)) => {
                    if let Some(writer) = p.into_inner().as_mut()
                        && let Err(e) = writer.flush()
                    {
                        eprintln!("the session's recording couldn't flush: {e}");
                    }
                    return;
                }
                Err(TryLockError::WouldBlock) => {
                    if Instant::now() >= deadline {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }
}

impl Writer {
    /// Starts the recording at `path` with the card the session starts with beside it.
    pub fn create(path: &Path, setup: &Setup) -> std::io::Result<Writer> {
        let card_path = path.with_extension("card");
        if setup.card.is_some() {
            if card_path == path
                || path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("card"))
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "session recording path must not use the .card extension reserved for its memory card sidecar",
                ));
            }
            if card_path.exists() && !path.exists() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    format!(
                        "refusing to overwrite existing sidecar card {} when {} does not exist",
                        card_path.display(),
                        path.display()
                    ),
                ));
            }
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let path_existed = path.exists();
        if setup.card.is_some() && card_path.is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("sidecar card path {} is a directory", card_path.display()),
            ));
        }
        let old_card = if path_existed && setup.card.is_some() {
            const MAX_CARD_BYTES: u64 = 16 << 20;
            match crate::recordings::read_regular_capped(&card_path, MAX_CARD_BYTES) {
                Ok(bytes) => Some(bytes),
                Err(crate::recordings::ReadCappedError::Io(e))
                    if e.kind() == std::io::ErrorKind::NotFound =>
                {
                    None
                }
                Err(crate::recordings::ReadCappedError::Io(e)) => return Err(e),
                Err(e) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("{}: {e}", card_path.display()),
                    ));
                }
            }
        } else {
            None
        };
        // Stage the header into a sibling temporary file first so a disk-full or I/O failure
        // during header write/flush never truncates an existing recording or leaves a stray card.
        let dir = path.parent().filter(|p| !p.as_os_str().is_empty());
        let stem = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("session");
        let pid = std::process::id();
        let (tmp_path, mut tmp_file) = {
            let mut n = 0u32;
            loop {
                let name = format!(".{stem}.{pid}.{n}.tmp");
                let candidate = match dir {
                    Some(d) => d.join(name),
                    None => PathBuf::from(name),
                };
                match std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&candidate)
                {
                    Ok(f) => break (candidate, f),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                        n = n.wrapping_add(1)
                    }
                    Err(e) => return Err(e),
                }
            }
        };
        if let Err(e) = tmp_file
            .write_all(&header(setup, setup.card.is_some()))
            .and_then(|()| tmp_file.flush())
        {
            drop(tmp_file);
            let _ = std::fs::remove_file(&tmp_path);
            return Err(e);
        }
        if let Some(card) = &setup.card
            && let Err(e) = melee_save::card::write_atomic(&card_path, card)
        {
            drop(tmp_file);
            let _ = std::fs::remove_file(&tmp_path);
            return Err(e);
        }
        let restore_card = || {
            if !path_existed {
                let _ = std::fs::remove_file(path);
                if setup.card.is_some() {
                    let _ = std::fs::remove_file(&card_path);
                }
            } else if setup.card.is_some() {
                match &old_card {
                    Some(prev) => {
                        let _ = melee_save::card::write_atomic(&card_path, prev);
                    }
                    None => {
                        let _ = std::fs::remove_file(&card_path);
                    }
                }
            }
        };
        if let Err(e) = std::fs::rename(&tmp_path, path) {
            drop(tmp_file);
            let _ = std::fs::remove_file(&tmp_path);
            restore_card();
            return Err(e);
        }
        // Keep the staged handle open across `rename` instead of reopening `path` so a post-rename
        // open error (e.g. FD exhaustion) can never leave an existing recording destroyed.
        let out = BufWriter::new(tmp_file);
        Ok(Writer {
            out: Some(Arc::new(Mutex::new(Some(out)))),
            last: None,
            reads: 0,
        })
    }

    /// Starts an automatic recording in `dir` without clobbering concurrent starts: reserves a
    /// unique `Session_*.inputs` file atomically via `create_new`, writes its `.card` and header,
    /// and only then prunes older automatic recordings past [`KEEP`].
    pub fn create_auto(
        dir: &Path,
        local: [u32; 6],
        setup: &Setup,
    ) -> std::io::Result<(PathBuf, Writer)> {
        std::fs::create_dir_all(dir)?;
        let [y, mo, d, h, mi, s] = local;
        let base = format!("Session_{y:04}{mo:02}{d:02}T{h:02}{mi:02}{s:02}");
        let mut n = 0u32;
        let (path, file) = loop {
            let candidate = if n == 0 {
                dir.join(format!("{base}.inputs"))
            } else {
                dir.join(format!("{base}-{n}.inputs"))
            };
            if candidate.with_extension("card").exists() {
                n += 1;
                continue;
            }
            let mut opts = std::fs::OpenOptions::new();
            opts.read(true).write(true).create_new(true);
            // On Windows, omit FILE_SHARE_DELETE (instead of a mandatory LockFileEx byte-range
            // lock) so bug reports (`report::gather`) and external readers can still read the live
            // `.inputs` file while `prune_old`'s `remove_file` fails with a sharing violation.
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                const FILE_SHARE_READ: u32 = 0x1;
                const FILE_SHARE_WRITE: u32 = 0x2;
                opts.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
            }
            match opts.open(&candidate) {
                Ok(f) => break (candidate, f),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    n += 1;
                }
                Err(e) => return Err(e),
            }
        };
        // On Unix, hold an advisory shared lock for the writer's lifetime: readers (such as
        // `report::gather`) are unaffected while `prune_old`'s exclusive `try_lock()` detects live
        // sessions even after they have been paused longer than `ACTIVE_GRACE`.
        #[cfg(unix)]
        let _ = file.try_lock_shared();
        let mut created_card = false;
        if let Some(card) = &setup.card {
            if let Err(e) = melee_save::card::write_atomic(path.with_extension("card"), card) {
                drop(file);
                let _ = std::fs::remove_file(&path);
                return Err(e);
            }
            created_card = true;
        }
        let mut out = BufWriter::new(file);
        if let Err(e) = out
            .write_all(&header(setup, setup.card.is_some()))
            .and_then(|()| out.flush())
        {
            drop(out);
            let _ = std::fs::remove_file(&path);
            if created_card {
                let _ = std::fs::remove_file(path.with_extension("card"));
            }
            return Err(e);
        }
        prune_old(dir, Some(&path), std::time::SystemTime::now());
        Ok((
            path,
            Writer {
                out: Some(Arc::new(Mutex::new(Some(out)))),
                last: None,
                reads: 0,
            },
        ))
    }

    /// Handle for the GPU hang watchdog to flush this recording if the main thread wedges.
    pub fn flusher(&self) -> Option<Flusher> {
        self.out.as_ref().map(|a| Flusher(Arc::downgrade(a)))
    }

    /// A recording kept in memory only, for tests.
    #[cfg(test)]
    pub fn memory() -> Writer {
        Writer {
            out: None,
            last: None,
            reads: 0,
        }
    }

    /// One read the game took, its bytes appended to `sink` too when given.
    pub fn read(&mut self, pads: &PadData, sink: Option<&mut Vec<u8>>) {
        let bytes = encode(pads);
        let mut buf = [0u8; 1 + 4 * PAD_BYTES];
        let rec: &[u8] = if self.last == Some(bytes) {
            buf[0] = 0;
            &buf[..1]
        } else {
            self.last = Some(bytes);
            buf[0] = 1;
            buf[1..].copy_from_slice(&bytes);
            &buf[..]
        };
        if let Some(s) = sink {
            s.extend_from_slice(rec);
        }
        self.reads += 1;
        let mut failed = false;
        if let Some(out) = &self.out {
            let mut guard = out.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(writer) = guard.as_mut() {
                if let Err(e) = writer.write_all(rec) {
                    eprintln!("the session's recording stopped: {e}");
                    *guard = None;
                    failed = true;
                } else if self.reads.is_multiple_of(120) {
                    // About two seconds' worth at a time, so a session cut short keeps nearly all
                    // of it.
                    if let Err(e) = writer.flush() {
                        eprintln!("the session's recording stopped: {e}");
                        *guard = None;
                        failed = true;
                    }
                }
            }
        }
        if failed {
            self.out = None;
        }
    }
}

impl Writer {
    /// Writes out what's buffered, so the file holds every read so far.
    pub fn flush(&mut self) {
        if let Some(out) = &self.out
            && let Some(writer) = out.lock().unwrap_or_else(|p| p.into_inner()).as_mut()
            && let Err(e) = writer.flush()
        {
            eprintln!("the session's recording couldn't flush: {e}");
        }
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        if let Some(out) = self.out.take()
            && let Some(mut writer) = out.lock().unwrap_or_else(|p| p.into_inner()).take()
            && let Err(e) = writer.flush()
        {
            eprintln!("the session's recording couldn't flush on close: {e}");
        }
    }
}

/// The folder sessions are recorded in: `sessions` in the settings folder.
pub fn dir() -> PathBuf {
    crate::settings::folder().join("sessions")
}

/// How many recorded sessions the folder keeps: the oldest go as new ones start.
pub const KEEP: usize = 20;

/// Automatic recordings modified more recently than this are assumed to belong to another live
/// melee-hd instance and are skipped during retention pruning.
const ACTIVE_GRACE: std::time::Duration = std::time::Duration::from_secs(60);

/// Matches only automatic session filenames created by [`Writer::create_auto`]:
/// `Session_YYYYMMDDTHHMMSS.inputs` or `Session_YYYYMMDDTHHMMSS-N.inputs`.
fn is_auto_session_name(name: &str) -> bool {
    let Some(stem) = name
        .strip_prefix("Session_")
        .and_then(|s| s.strip_suffix(".inputs"))
    else {
        return false;
    };
    let (stamp, suffix) = match stem.split_once('-') {
        Some((s, n)) => (s, Some(n)),
        None => (stem, None),
    };
    let b = stamp.as_bytes();
    if b.len() != 15
        || b[8] != b'T'
        || !b[..8].iter().all(u8::is_ascii_digit)
        || !b[9..].iter().all(u8::is_ascii_digit)
    {
        return false;
    }
    match suffix {
        None => true,
        Some(n) => !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()),
    }
}

fn prune_old(dir: &Path, keep: Option<&Path>, now: std::time::SystemTime) {
    // Serialize concurrent pruners on the sessions directory so two simultaneous starts cannot
    // take overlapping snapshots and delete below `KEEP`.
    let prune_lock_path = dir.join(".prune.lock");
    let _prune_lock = {
        let mut opts = std::fs::OpenOptions::new();
        opts.read(true).write(true).create(true).truncate(false);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            opts.share_mode(0x1 | 0x2);
        }
        match opts.open(&prune_lock_path) {
            Ok(f) => match f.try_lock() {
                Ok(()) => Some(f),
                Err(std::fs::TryLockError::WouldBlock) => return,
                Err(std::fs::TryLockError::Error(e))
                    if e.kind() == std::io::ErrorKind::Unsupported =>
                {
                    None
                }
                Err(std::fs::TryLockError::Error(_)) => return,
            },
            Err(_) => return,
        }
    };
    let mut old: Vec<(std::time::SystemTime, String, PathBuf)> = std::fs::read_dir(dir)
        .map(|r| {
            r.flatten()
                .filter_map(|e| {
                    let path = e.path();
                    if keep.is_some_and(|k| k == path) {
                        return None;
                    }
                    let name = e.file_name().into_string().ok()?;
                    if !is_auto_session_name(&name) {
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
    old.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    let max_others = if keep.is_some() {
        KEEP.saturating_sub(1)
    } else {
        KEEP
    };
    let mut remaining = old.len();
    for (modified, _, p) in old {
        if remaining <= max_others {
            break;
        }
        // Skip files modified recently (or with future mtimes) so another live instance's active
        // recording is not unlinked out from under it.
        if now
            .duration_since(modified)
            .map_or(true, |age| age < ACTIVE_GRACE)
        {
            continue;
        }
        // On Unix, acquire an exclusive advisory lock before unlinking so a live recording paused
        // longer than `ACTIVE_GRACE` in another instance is never pruned out from under it. On
        // Windows, live writers omit `FILE_SHARE_DELETE`, so `remove_file` fails directly.
        #[cfg(unix)]
        let lock_file = {
            use std::os::unix::fs::OpenOptionsExt;
            match std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&p)
            {
                Ok(f) if f.metadata().is_ok_and(|m| m.is_file()) => match f.try_lock() {
                    Ok(()) => Some(f),
                    Err(std::fs::TryLockError::WouldBlock) => continue,
                    Err(std::fs::TryLockError::Error(e))
                        if e.kind() == std::io::ErrorKind::Unsupported =>
                    {
                        None
                    }
                    Err(std::fs::TryLockError::Error(_)) => continue,
                },
                _ => continue,
            }
        };
        if std::fs::remove_file(&p).is_ok() {
            let _ = std::fs::remove_file(p.with_extension("card"));
            remaining -= 1;
        }
        #[cfg(unix)]
        drop(lock_file);
    }
    // Leave the zero-byte `.prune.lock` in place and release by dropping the file handle:
    // unlinking a lockfile while held on Unix allows concurrent pruners to lock different inodes.
    if let Some(f) = _prune_lock {
        let _ = f.unlock();
        drop(f);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use melee_sim::game::inputs::Recording;
    use melee_sim::input::pad::ERR_NO_CONTROLLER;

    /// What the writer writes, melee-sim's reader (ssbm-rs's format) reads back: the console's
    /// settings and every read, a repeated read as one byte.
    #[test]
    fn a_recording_reads_back() {
        let setup = Setup {
            disc: DiscSpeed::Drive,
            dsp: DspModel::Samples,
            card: None,
            power_on: 0x0123_4567_89AB,
            dtv: false,
            sram_flags: 0x2C,
            card_pull: None,
            card_b: None,
            card_b_pull: None,
            develop: None,
            ruleset: Ruleset::Vanilla,
        };
        let mut bytes = header(&setup, true);
        let mut w = Writer::memory();
        let none = PadStatus::error(ERR_NO_CONTROLLER);
        let a = PadStatus {
            button: 0x0100,
            stick_x: -5,
            trigger_left: 30,
            ..PadStatus::default()
        };
        let reads = [[a, none, none, none], [a, none, none, none], [none; 4]];
        for r in &reads {
            w.read(r, Some(&mut bytes));
        }
        assert_eq!(bytes.len(), 32 + 45 + 1 + 45);
        let rec = Recording::parse(&bytes, Path::new("s.inputs")).unwrap();
        assert_eq!(rec.version, 2);
        assert_eq!(rec.disc_rate, Some(u64::from(DRIVE_RATE)));
        assert!(rec.sound);
        assert_eq!(rec.card.as_deref(), Some(Path::new("s.card")));
        assert_eq!(
            (rec.power_on, rec.dtv, rec.sram_flags),
            (0x0123_4567_89AB, false, 0x2C)
        );
        assert_eq!(rec.reads, reads);
    }

    /// The developer setting's level is marked as raised alone (`DBLEVEL`, no
    /// `/develop.ini`), as ssbm-rs's main from 1158d12 reads and writes it: level 3 with sound is 0x49.
    #[test]
    fn a_debug_level_is_marked_alone() {
        use melee_sim::game::session::Develop;
        let mut setup =
            crate::power::setup(Vec::new(), 0, 3, Ruleset::Vanilla, false, DiscSpeed::Drive);
        setup.card = None;
        let bytes = header(&setup, false);
        assert_eq!(bytes[20], 0x49);
        let rec = Recording::parse(&bytes, Path::new("d.inputs")).unwrap();
        assert_eq!(
            rec.developer(),
            Some(Develop {
                level: 3,
                ini: false
            })
        );
        assert_eq!(
            crate::power::setup(Vec::new(), 0, 0, Ruleset::Vanilla, false, DiscSpeed::Drive)
                .develop,
            None
        );
    }

    /// A session under the Slippi ruleset is marked 0x04 (ssbm-rs's `--ruleset slippi`),
    /// with no card by default, and reads back as the ruleset's. With `slippi_save` on it keeps
    /// its card while still refusing the developer setting.
    #[test]
    fn the_slippi_ruleset_is_marked() {
        let mut setup =
            crate::power::setup(vec![0; 16], 0, 4, Ruleset::Slippi, false, DiscSpeed::Drive);
        assert_eq!((setup.card.as_ref(), setup.develop), (None, None));
        let bytes = header(&setup, false);
        assert_eq!(bytes[20], 0x05);
        let rec = Recording::parse(&bytes, Path::new("s.inputs")).unwrap();
        assert_eq!(rec.ruleset, Ruleset::Slippi);
        let with_card =
            crate::power::setup(vec![0; 16], 0, 4, Ruleset::Slippi, true, DiscSpeed::Drive);
        assert!(with_card.card.is_some() && with_card.develop.is_none());
        let bytes_card = header(&with_card, true);
        assert_eq!(bytes_card[20], 0x07);
        let rec_card = Recording::parse(&bytes_card, Path::new("sc.inputs")).unwrap();
        assert_eq!(rec_card.ruleset, Ruleset::Slippi);
        assert!(rec_card.card.is_some());
        setup.ruleset = Ruleset::Vanilla;
        assert_eq!(header(&setup, false)[20], 0x01);
        let vanilla =
            crate::power::setup(vec![0; 16], 0, 4, Ruleset::Vanilla, false, DiscSpeed::Drive);
        assert!(vanilla.card.is_some() && vanilla.develop.is_some());
    }

    /// A session at Dolphin's fast disc speed is marked as ssbm-rs's `05d550a` marks it, no
    /// rate and flag 0x80, and plays back at it; the flat model's sessions (no rate, no flag:
    /// every recording before it) play back at the flat model; a drive's pace keeps its rate.
    #[test]
    fn the_disc_speed_is_marked() {
        for (disc, rate, flag) in [
            (DiscSpeed::Fast, 0, DOLPHIN_DISC),
            (DiscSpeed::FastFlat, 0, 0),
            (DiscSpeed::Drive, u64::from(DRIVE_RATE), 0),
        ] {
            let setup = crate::power::setup(Vec::new(), 0, 0, Ruleset::Vanilla, false, disc);
            assert_eq!(setup.disc, disc);
            let bytes = header(&setup, false);
            assert_eq!(
                u64::from_le_bytes(bytes[12..20].try_into().unwrap()),
                rate,
                "{disc:?}"
            );
            assert_eq!(bytes[20] & DOLPHIN_DISC, flag, "{disc:?}");
            let rec = Recording::parse(&bytes, Path::new("s.inputs")).unwrap();
            assert_eq!(rec.disc(), Ok(disc));
        }
    }

    #[test]
    fn create_auto_reserves_unique_files_and_cards_without_clobbering() {
        let dir =
            std::env::temp_dir().join(format!("melee_session_rec_auto_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let local = [2026, 12, 4, 8, 30, 0];
        let setup_a = crate::power::setup(
            vec![0xAA; 16],
            1,
            0,
            Ruleset::Vanilla,
            false,
            DiscSpeed::Fast,
        );
        let setup_b = crate::power::setup(
            vec![0xBB; 16],
            2,
            0,
            Ruleset::Vanilla,
            false,
            DiscSpeed::Fast,
        );
        let (path_a, _writer_a) = Writer::create_auto(&dir, local, &setup_a).unwrap();
        let (path_b, _writer_b) = Writer::create_auto(&dir, local, &setup_b).unwrap();
        assert_ne!(path_a, path_b);
        assert_eq!(
            std::fs::read(path_a.with_extension("card")).unwrap(),
            vec![0xAA; 16]
        );
        assert_eq!(
            std::fs::read(path_b.with_extension("card")).unwrap(),
            vec![0xBB; 16]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_old_only_touches_old_auto_sessions_and_respects_manual_and_active_files() {
        assert!(is_auto_session_name("Session_20261204T083000.inputs"));
        assert!(is_auto_session_name("Session_20261204T083000-2.inputs"));
        assert!(!is_auto_session_name("Finals.inputs"));
        assert!(!is_auto_session_name("Session_custom.inputs"));
        assert!(!is_auto_session_name("Session_20261204T083000.card"));

        let dir =
            std::env::temp_dir().join(format!("melee_session_rec_prune_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Manually named session + card must never be touched even when sorting before `Session_*`.
        let manual = dir.join("Finals.inputs");
        let manual_card = dir.join("Finals.card");
        std::fs::write(&manual, b"manual").unwrap();
        std::fs::write(&manual_card, b"manual-card").unwrap();

        // Create KEEP + 2 auto sessions with identical recent mtimes.
        let mut auto_files = Vec::new();
        for i in 0..(KEEP + 2) {
            let p = dir.join(format!("Session_20261204T0800{i:02}.inputs"));
            std::fs::write(&p, b"auto").unwrap();
            std::fs::write(p.with_extension("card"), b"card").unwrap();
            auto_files.push(p);
        }

        // Within the active grace window, nothing is deleted even though count > KEEP.
        let now = std::time::SystemTime::now();
        prune_old(&dir, None, now);
        assert!(manual.is_file() && manual_card.is_file());
        assert!(auto_files.iter().all(|p| p.is_file()));

        // Create a real live `Writer::create_auto` sorting oldest (`20261204T070000`), verify that
        // readers (like bug reports) can read it while open, AND that `prune_old` past
        // `ACTIVE_GRACE` leaves it intact while pruning the two oldest unlocked sessions instead.
        let live_setup = crate::power::setup(
            vec![0xCC; 16],
            1,
            0,
            Ruleset::Vanilla,
            false,
            DiscSpeed::Fast,
        );
        let (live_path, mut live_writer) =
            Writer::create_auto(&dir, [2026, 12, 4, 7, 0, 0], &live_setup).unwrap();
        live_writer.flush();
        assert!(
            !std::fs::read(&live_path).unwrap().is_empty(),
            "readers (e.g. bug reports) must be able to read a live session recording"
        );

        let later = now + ACTIVE_GRACE + std::time::Duration::from_secs(5);
        prune_old(&dir, None, later);
        assert!(manual.is_file() && manual_card.is_file());
        assert!(
            live_path.is_file() && live_path.with_extension("card").is_file(),
            "live session must not be pruned past ACTIVE_GRACE"
        );
        assert!(!auto_files[0].exists() && !auto_files[0].with_extension("card").exists());
        assert!(!auto_files[1].exists() && !auto_files[1].with_extension("card").exists());
        assert!(!auto_files[2].exists() && !auto_files[2].with_extension("card").exists());
        assert!(auto_files[3..].iter().all(|p| p.is_file()));
        drop(live_writer);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn create_rejects_card_extension_and_foreign_sidecar_clobber() {
        let dir = std::env::temp_dir().join(format!(
            "melee-hd-session-rec-create-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let setup_a = crate::power::setup(
            vec![0xAA; 16],
            1,
            0,
            Ruleset::Vanilla,
            false,
            DiscSpeed::Fast,
        );
        let setup_b = crate::power::setup(
            vec![0xBB; 16],
            2,
            0,
            Ruleset::Vanilla,
            false,
            DiscSpeed::Fast,
        );

        // Naming the recording `*.card` must fail rather than truncating its own `.card` sidecar.
        let bad_card_path = dir.join("match.card");
        let err = Writer::create(&bad_card_path, &setup_a)
            .err()
            .expect("must reject .card output path");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        assert!(!bad_card_path.exists());

        // Creating `match.inputs` writes `match.card`; recording to a different extension
        // (`match.capture`) must refuse to overwrite `match.card`.
        let inputs_path = dir.join("match.inputs");
        let card_path = dir.join("match.card");
        {
            let _w = Writer::create(&inputs_path, &setup_a).unwrap();
        }
        assert_eq!(std::fs::read(&card_path).unwrap(), vec![0xAA; 16]);

        let capture_path = dir.join("match.capture");
        let err = Writer::create(&capture_path, &setup_b)
            .err()
            .expect("must refuse to clobber foreign sidecar .card");
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert!(!capture_path.exists());
        assert_eq!(std::fs::read(&card_path).unwrap(), vec![0xAA; 16]);

        // Re-recording to the existing `match.inputs` path intentionally updates both files.
        {
            let _w = Writer::create(&inputs_path, &setup_b).unwrap();
        }
        assert_eq!(std::fs::read(&card_path).unwrap(), vec![0xBB; 16]);

        // If the sidecar `.card` cannot be replaced (e.g. a directory occupies it), re-recording
        // to an existing `.inputs` must fail WITHOUT truncating the old `.inputs` recording.
        let orig_inputs = std::fs::read(&inputs_path).unwrap();
        assert!(!orig_inputs.is_empty());
        std::fs::remove_file(&card_path).unwrap();
        std::fs::create_dir(&card_path).unwrap();
        assert!(Writer::create(&inputs_path, &setup_a).is_err());
        assert_eq!(std::fs::read(&inputs_path).unwrap(), orig_inputs);
        std::fs::remove_dir(&card_path).unwrap();

        // `create_auto` must treat an orphaned `.card` at the same timestamp as a collision, both
        // for carded and cardless sessions, so later pruning cannot delete the unowned `.card`.
        let orphan_card = dir.join("Session_20261205T120000.card");
        std::fs::write(&orphan_card, b"orphan-card").unwrap();
        let (auto_path, _auto_w) =
            Writer::create_auto(&dir, [2026, 12, 5, 12, 0, 0], &setup_a).unwrap();
        assert_eq!(
            auto_path.file_name().and_then(|n| n.to_str()),
            Some("Session_20261205T120000-1.inputs")
        );
        assert_eq!(std::fs::read(&orphan_card).unwrap(), b"orphan-card");

        let mut setup_cardless = setup_a.clone();
        setup_cardless.card = None;
        let orphan_card2 = dir.join("Session_20261205T130000.card");
        std::fs::write(&orphan_card2, b"orphan-card-2").unwrap();
        let (cardless_path, _cardless_w) =
            Writer::create_auto(&dir, [2026, 12, 5, 13, 0, 0], &setup_cardless).unwrap();
        assert_eq!(
            cardless_path.file_name().and_then(|n| n.to_str()),
            Some("Session_20261205T130000-1.inputs")
        );
        assert_eq!(std::fs::read(&orphan_card2).unwrap(), b"orphan-card-2");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
