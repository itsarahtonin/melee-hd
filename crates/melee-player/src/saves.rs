//! The native save (docs/saves.md, "The player's saves"): the memory card in slot A is the
//! settings folder's `saves/`, each of the card's files a `.gci` under Dolphin's name
//! (`01-GALE-SuperSmashBros0110290334.gci` for the save, a Camera Mode snapshot's beside it),
//! byte for byte what the console's card layers write.
//!
//! At power-on the card is made from those files: a 59-block card formatted in ssbm-rs's
//! slot A (the console `lb::save` runs the card on), each file brought in as `CARDCreate`
//! allocates it (`Mounted::insert`), the save first. When a tick has changed the card, every
//! file it changed is written whole beside the old and renamed over it, the old kept in
//! `saves/backups/`; a file the card no longer holds (a deleted snapshot) moves there.
//!
//! Importing, exporting and unlocking everything work on the files; the game holds the save in
//! memory and writes it whole when it saves, so a changed save reaches the game at the next
//! power-on.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use melee_save::card::DirEntry;
use melee_save::melee::{self, FILENAME, Verdict};
use melee_save::{Card, Clock, Console, Gci};

/// Minimum interval between retries after a failed save write or backup move.
const RETRY_BACKOFF: Duration = Duration::from_secs(1);

/// The save's file name in the folder, Dolphin's.
pub const SAVE_FILE: &str = "01-GALE-SuperSmashBros0110290334.gci";

/// The saves folder.
pub fn dir() -> PathBuf {
    crate::settings::folder().join("saves")
}

/// Where replaced and removed files go.
pub fn backups(dir: &Path) -> PathBuf {
    dir.join("backups")
}

/// The card's console: ssbm-rs's slot A, as the native save runs the card (`lb::save`).
fn console() -> Console {
    Console::ssbm_rs()
}

/// A formatted card holding `files` (`.gci`s by name), the save first, then the rest in name
/// order. A file the card refuses (another of the same name, no room) is left out and named.
pub fn card_of(files: &BTreeMap<String, Vec<u8>>) -> (Card, Vec<String>) {
    let console = console();
    let mut card = Card::blank();
    card.format(&console, 0);
    let mut notes = Vec::new();
    let mut order: Vec<&String> = files.keys().collect();
    order.sort_by_key(|n| (n.as_str() != SAVE_FILE, n.as_str()));
    let mut clock = Clock::at(0);
    let (mut m, _) = card.mount(&console, &mut clock);
    for name in order {
        let r = Gci::parse(&files[name])
            .map_err(|e| e.to_string())
            .and_then(|g| m.insert(&g.entry, &g.data).map_err(|e| format!("{e:?}")));
        if let Err(e) = r {
            notes.push(format!("{name}: {e}"));
        }
    }
    drop(m);
    (card, notes)
}

/// The card's files as `.gci`s, by Dolphin's name.
pub fn files_of(image: &[u8]) -> BTreeMap<String, Vec<u8>> {
    let Ok(mut card) = Card::from_image(image.to_vec()) else {
        return BTreeMap::new();
    };
    let console = console();
    let mut clock = Clock::at(0);
    let (m, _) = card.mount(&console, &mut clock);
    m.files()
        .into_iter()
        .filter_map(|(n, _)| Gci::from_card(&m, n).ok())
        .map(|g| (g.folder_name(), g.to_bytes()))
        .collect()
}

/// The card's files as `.gci`s, by Dolphin's name, from an external raw card image: derives the
/// card's formatting flash ID, mounts it, repairs a single damaged directory/FAT copy in memory
/// via `check()`, and reports card errors directly.
fn files_of_import_card(image: &[u8]) -> Result<BTreeMap<String, Vec<u8>>, String> {
    let mut card = Card::from_image(image.to_vec())
        .map_err(|e| format!("it isn't a valid card image ({e})"))?;
    let console = Console {
        flash_id: card
            .formatting_flash_id()
            .unwrap_or_else(|| Console::ssbm_rs().flash_id),
        ..Console::ssbm_rs()
    };
    let mut clock = Clock::at(0);
    let (mut m, mount_res) = card.mount(&console, &mut clock);
    if mount_res != 0 && mount_res != melee_save::card::CardError::Broken.code() {
        return Err(format!("the card can't be mounted ({mount_res})"));
    }
    if let Err(e) = m.check() {
        return Err(format!("the card is damaged ({e:?})"));
    }
    let mut files = BTreeMap::new();
    let mut seen_lower: BTreeMap<String, String> = BTreeMap::new();
    for (n, _) in m.files() {
        let Ok(g) = Gci::from_card(&m, n) else {
            continue;
        };
        let bytes = g.to_bytes();
        // Skip non-Melee files before collision checking so colliding files from other games on
        // the same card never block importing a valid Melee save.
        if !melee_file(&bytes) {
            continue;
        }
        let folder = g.folder_name();
        let lower = folder.to_ascii_lowercase();
        let raw_name = String::from_utf8_lossy(g.entry.file_name()).into_owned();
        if let Some(prev) = seen_lower.insert(lower, raw_name.clone()) {
            return Err(format!(
                "two files on the card ({prev} and {raw_name}) map to the same file name ({folder})"
            ));
        }
        files.insert(folder, bytes);
    }
    Ok(files)
}

/// Maximum size accepted for a single `.gci` file in the saves folder (16 MiB covers the largest
/// 2043-block GameCube memory card geometry, matching `dialogs::import`).
const MAX_GCI_FILE_BYTES: u64 = 16 << 20;

/// Melee's `.gci`s in a folder, by name; unreadable, non-regular, oversized, and other games'
/// files are skipped, so the card holds Melee's files alone (the boot's search for a Pikmin save,
/// which gives a trophy, never finds one: `bootOnLeave`'s stop, melee-sim's menus audit).
pub fn read_dir(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("gci"))
            && let Some(name) = p.file_name()
            && let Ok(bytes) = crate::recordings::read_regular_capped(&p, MAX_GCI_FILE_BYTES)
            && melee_file(&bytes)
        {
            out.insert(name.to_string_lossy().into_owned(), bytes);
        }
    }
    out
}

/// The card's files kept in a folder, as last persisted to disk.
pub struct Kept {
    dir: PathBuf,
    image: Vec<u8>,
    last_write_gen: Option<u64>,
    retry_after: Option<Instant>,
    /// Files whose damaged on-disk copy failed to quarantine at boot; skip rotating them into
    /// the last-known-good `.bak` on the first overwrite.
    skip_backup_once: BTreeSet<String>,
    /// Whether we already logged a non-contention failure acquiring `backups/.import.lock`.
    warned_lock: bool,
    /// FNV-1a hash of the last externally-modified on-disk bytes already archived per filename,
    /// preventing repeated `.external-*.bak` creation on every retry when writes keep failing.
    preserved_external: BTreeMap<String, u64>,
    /// FNV-1a hash of the last pending update bytes written to a sibling `.unsaved-*` recovery
    /// file when an external on-disk change could not be archived into `backups/` or boot was
    /// contended.
    saved_recovery: BTreeMap<String, u64>,
    /// Stable per-session sibling `.unsaved-*` path per filename so repeated saves in a contended
    /// read-only session atomically update one recovery file instead of creating unbounded files.
    recovery_paths: BTreeMap<String, PathBuf>,
    /// Bounded retry counter for unlinking stale `.unsaved-*` files in writable mode so transient
    /// sharing violations are retried (including after canonical delete) without spinning forever
    /// on permanently undeletable files.
    recovery_cleanup_attempts: BTreeMap<String, u8>,
    /// Next time to retry pending stale `.unsaved-*` recovery unlinks even when the card's
    /// `write_gen` has not changed.
    cleanup_retry_after: Option<Instant>,
    /// Files whose deletion in `writes_disabled` mode was already logged so it is not spammed.
    warned_disabled_delete: BTreeSet<String>,
    /// True when [`Kept::open`] hit `WouldBlock` lock contention on `.import.lock` (another save
    /// import stayed locked past the boot wait budget). While set, this session never overwrites
    /// active files on disk, preserving any pending edits in per-session `.unsaved-*` files.
    writes_disabled: bool,
    #[cfg(test)]
    image_compares: u64,
    files: BTreeMap<String, Vec<u8>>,
}

impl Kept {
    /// The card made from `dir`'s files, for the session to start with, and what keeps it. A
    /// save the game wouldn't load whole (damaged, or not one it can read) moves to a unique
    /// quarantine file in the backups first (never overwriting the last good `.bak`), so the
    /// game finds no save and offers to make one: the card a session starts with is always one
    /// the game reads as it is, never one it would offer to repair, erase or format
    /// (docs/player.md, "The menus the player offers").
    pub fn open(dir: &Path) -> (Vec<u8>, Kept) {
        // Take a consistent snapshot under `.import.lock` whenever `backups/` already exists (or
        // appears during our initial directory scan) so a concurrent save import that has removed
        // the old save or not yet published the new one cannot cause this session to boot blank
        // and later replace the newly imported active save.
        let mut boot_lock: Option<ImportLock> = None;
        let mut writes_disabled = false;
        if backups(dir).is_dir() {
            match acquire_import_lock(dir) {
                Ok(lock) => boot_lock = Some(lock),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    eprintln!(
                        "another save import is in progress at boot: starting read-only so the active save won't be overwritten"
                    );
                    writes_disabled = true;
                }
                Err(_) => {}
            }
        }
        let mut files = read_dir(dir);
        if boot_lock.is_none() && !writes_disabled && backups(dir).join(".import.lock").exists() {
            match acquire_import_lock(dir) {
                Ok(lock) => {
                    boot_lock = Some(lock);
                    files = read_dir(dir);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    eprintln!(
                        "another save import is in progress at boot: starting read-only so the active save won't be overwritten"
                    );
                    writes_disabled = true;
                }
                Err(_) => {}
            }
        }
        let mut skip_backup_once = BTreeSet::new();
        let (card, notes) = if files.contains_key(SAVE_FILE) {
            let (mut card, notes) = card_of(&files);
            if let Err(why) = judge_card(&mut card) {
                if boot_lock.is_none() && !writes_disabled {
                    match acquire_import_lock(dir) {
                        Ok(lock) => {
                            boot_lock = Some(lock);
                            files = read_dir(dir);
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            eprintln!(
                                "the save {why}, and another save operation is in progress: leaving the file on disk untouched and starting read-only"
                            );
                            writes_disabled = true;
                        }
                        Err(e) => {
                            eprintln!(
                                "the save {why}, and couldn't lock the backups folder ({e}): leaving the file on disk untouched"
                            );
                        }
                    }
                }
                if boot_lock.is_some() {
                    if files.contains_key(SAVE_FILE) {
                        let (mut fresh_card, fresh_notes) = card_of(&files);
                        if let Err(fresh_why) = judge_card(&mut fresh_card) {
                            eprintln!(
                                "the save {fresh_why}: it's moved to the backups, and Melee offers a new one"
                            );
                            if let Err(e) = quarantine_damaged(dir, SAVE_FILE) {
                                eprintln!("couldn't move the save to the backups: {e}");
                                skip_backup_once.insert(SAVE_FILE.to_owned());
                            }
                            files.remove(SAVE_FILE);
                            card_of(&files)
                        } else {
                            (fresh_card, fresh_notes)
                        }
                    } else {
                        card_of(&files)
                    }
                } else {
                    skip_backup_once.insert(SAVE_FILE.to_owned());
                    files.remove(SAVE_FILE);
                    card_of(&files)
                }
            } else {
                (card, notes)
            }
        } else {
            card_of(&files)
        };
        drop(boot_lock);
        for n in notes {
            eprintln!("the save folder's {n}: left off the card");
        }
        let image = card.into_image();
        let kept = Kept {
            dir: dir.to_owned(),
            files: files_of(&image),
            image: image.clone(),
            last_write_gen: None,
            retry_after: None,
            skip_backup_once,
            warned_lock: false,
            preserved_external: BTreeMap::new(),
            saved_recovery: BTreeMap::new(),
            recovery_paths: BTreeMap::new(),
            recovery_cleanup_attempts: BTreeMap::new(),
            cleanup_retry_after: None,
            warned_disabled_delete: BTreeSet::new(),
            writes_disabled,
            #[cfg(test)]
            image_compares: 0,
        };
        (image, kept)
    }

    /// O(1) per-tick wrapper around [`Kept::update`] that short-circuits on `card.write_gen()`
    /// whenever the card has not been written since the last fully-persisted check (and throttles
    /// retries after a transient disk error).
    pub fn update_card(&mut self, card: &Card) -> Vec<String> {
        if !self.recovery_cleanup_attempts.is_empty()
            && self
                .cleanup_retry_after
                .is_none_or(|until| Instant::now() >= until)
        {
            self.retry_pending_recovery_cleanups();
        }
        let write_gen = card.write_gen();
        if self.last_write_gen == Some(write_gen) {
            return Vec::new();
        }
        if let Some(until) = self.retry_after
            && Instant::now() < until
        {
            return Vec::new();
        }
        let (written, all_ok) = self.update_inner(card.image());
        if all_ok {
            self.last_write_gen = Some(write_gen);
            self.retry_after = None;
        } else {
            self.last_write_gen = None;
            self.retry_after = Some(Instant::now() + RETRY_BACKOFF);
        }
        written
    }

    /// Bounded final flush called on clean session shutdown: bypasses per-tick retry backoff,
    /// retries briefly if an external import holds the folder lock (`WouldBlock`), and writes
    /// sibling `.unsaved-*` recovery files if the canonical save still cannot be updated.
    pub fn flush_on_exit(&mut self, card: &Card) -> Vec<String> {
        self.flush_on_exit_with_budget(card, Duration::from_millis(500))
    }

    /// Flushes pending changes to disk and returns whether the canonical save folder now matches
    /// every file on `card` (false if `writes_disabled` holds unpersisted edits or canonical flush
    /// failed, so destructive actions like Unlock All will not discard unsaved in-session changes).
    pub fn flush_canonical_clean(&mut self, card: &Card) -> (Vec<String>, bool) {
        let written = self.flush_on_exit(card);
        let clean = if self.writes_disabled {
            files_of(card.image()) == self.files
        } else {
            self.last_write_gen == Some(card.write_gen()) && self.retry_after.is_none()
        };
        (written, clean)
    }

    fn flush_on_exit_with_budget(&mut self, card: &Card, budget: Duration) -> Vec<String> {
        if !self.recovery_cleanup_attempts.is_empty() {
            self.retry_pending_recovery_cleanups();
        }
        let write_gen = card.write_gen();
        if self.last_write_gen == Some(write_gen) && self.retry_after.is_none() {
            return Vec::new();
        }
        self.retry_after = None;
        let deadline = Instant::now() + budget;
        let mut all_written = Vec::new();
        loop {
            let (written, all_ok) = self.update_inner(card.image());
            all_written.extend(written);
            if all_ok {
                self.last_write_gen = Some(write_gen);
                return all_written;
            }
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(25).min(deadline - now));
        }
        // Canonical save still could not be written (e.g. lock stayed held or I/O error): write a
        // sibling recovery copy for each unpersisted changed file so clean shutdown never drops it.
        let now = files_of(card.image());
        for (name, bytes) in &now {
            if self.files.get(name) == Some(bytes) {
                if let Err(e) = self.remove_stale_recovery(name) {
                    eprintln!("couldn't remove stale recovery copy for {name}: {e}");
                }
                continue;
            }
            let pending_hash = fnv1a_64(bytes);
            if self.saved_recovery.get(name) != Some(&pending_hash) {
                match self.write_recovery_for(name, bytes) {
                    Ok(()) => {
                        self.saved_recovery.insert(name.clone(), pending_hash);
                        eprintln!(
                            "couldn't update save {name} on exit; wrote recovery copy in {}",
                            self.dir.display()
                        );
                    }
                    Err(e) => {
                        eprintln!("couldn't write exit recovery copy for {name}: {e}");
                    }
                }
            }
        }
        for name in self.files.keys().filter(|n| !now.contains_key(*n)) {
            eprintln!(
                "couldn't remove deleted save {name} on exit; canonical file remains in {}",
                self.dir.display()
            );
        }
        all_written
    }

    /// Writes what the card changed since the last call: each changed file whole, the old one
    /// kept in the backups, and a file the card no longer holds moved there. Returns the names
    /// written. Any file that fails to write or move stays unacknowledged so a subsequent call
    /// retries it.
    #[cfg(test)]
    pub fn update(&mut self, image: &[u8]) -> Vec<String> {
        let (written, all_ok) = self.update_inner(image);
        self.last_write_gen = None;
        self.retry_after = (!all_ok).then(|| Instant::now() + RETRY_BACKOFF);
        written
    }

    /// Whether this save keeper opened read-only because another import held `.import.lock` at boot.
    pub fn is_writes_disabled(&self) -> bool {
        self.writes_disabled
    }

    /// Writes `bytes` to this session's stable per-filename `.unsaved-*` recovery path, clearing
    /// any previously queued stale-cleanup retry for `name` so the new recovery copy is not unlinked.
    fn write_recovery_for(&mut self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
        self.recovery_cleanup_attempts.remove(name);
        if self.recovery_cleanup_attempts.is_empty() {
            self.cleanup_retry_after = None;
        }
        let path = self
            .recovery_paths
            .entry(name.to_owned())
            .or_insert_with(|| next_recovery_path(&self.dir, name))
            .clone();
        write_pending_recovery_to(&path, name, bytes)
    }

    /// Removes any stale per-session `.unsaved-*` recovery file for `name` (e.g. after reverting
    /// to boot bytes or deleting a session-created file in read-only mode).
    fn remove_stale_recovery(&mut self, name: &str) -> std::io::Result<()> {
        if let Some(path) = self.recovery_paths.get(name) {
            match std::fs::remove_file(path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        self.recovery_paths.remove(name);
        self.saved_recovery.remove(name);
        self.recovery_cleanup_attempts.remove(name);
        Ok(())
    }

    /// Best-effort bounded cleanup of a stale `.unsaved-*` recovery file after the canonical save
    /// is already clean: retries up to 3 times without marking canonical save state dirty, then
    /// forgets the entry so permanently undeletable files do not stall ticks or exit flushes.
    fn cleanup_stale_recovery_bounded(&mut self, name: &str) {
        if !self.recovery_paths.contains_key(name) {
            return;
        }
        if let Err(e) = self.remove_stale_recovery(name) {
            let attempts = self
                .recovery_cleanup_attempts
                .entry(name.to_owned())
                .or_insert(0);
            *attempts = attempts.saturating_add(1);
            if *attempts == 1 {
                eprintln!("couldn't remove stale recovery copy for {name}: {e}");
            }
            if *attempts >= 3 {
                self.recovery_paths.remove(name);
                self.saved_recovery.remove(name);
                self.recovery_cleanup_attempts.remove(name);
            } else {
                self.cleanup_retry_after = Some(Instant::now() + RETRY_BACKOFF);
            }
        }
        if self.recovery_cleanup_attempts.is_empty() {
            self.cleanup_retry_after = None;
        }
    }

    /// Retries pending stale recovery unlinks scheduled by [`Self::cleanup_stale_recovery_bounded`]
    /// without re-checking the full card image or affecting canonical save cleanliness.
    fn retry_pending_recovery_cleanups(&mut self) {
        let pending: Vec<String> = self.recovery_cleanup_attempts.keys().cloned().collect();
        for name in pending {
            self.cleanup_stale_recovery_bounded(&name);
        }
    }

    fn update_inner(&mut self, image: &[u8]) -> (Vec<String>, bool) {
        #[cfg(test)]
        {
            self.image_compares += 1;
        }
        if image == self.image.as_slice() {
            return (Vec::new(), true);
        }
        // When boot hit `.import.lock` contention (another import was still running), never replace
        // active files on disk; preserve pending edits in one per-session `.unsaved-*` file per
        // filename and propagate failures so `update_card` / `flush_on_exit` retry cleanly.
        if self.writes_disabled {
            let now = files_of(image);
            let mut all_ok = true;
            for (name, bytes) in &now {
                if self.files.get(name) == Some(bytes) {
                    if let Err(e) = self.remove_stale_recovery(name) {
                        all_ok = false;
                        eprintln!("couldn't remove stale recovery copy for {name}: {e}");
                    }
                    continue;
                }
                let pending_hash = fnv1a_64(bytes);
                if self.saved_recovery.get(name) != Some(&pending_hash) {
                    match self.write_recovery_for(name, bytes) {
                        Ok(()) => {
                            self.saved_recovery.insert(name.clone(), pending_hash);
                        }
                        Err(e) => {
                            all_ok = false;
                            eprintln!("couldn't write recovery copy for {name}: {e}");
                        }
                    }
                }
            }
            let stale_deleted: Vec<String> = self
                .recovery_paths
                .keys()
                .filter(|n| !now.contains_key(*n))
                .cloned()
                .collect();
            for name in stale_deleted {
                if let Err(e) = self.remove_stale_recovery(&name) {
                    all_ok = false;
                    eprintln!("couldn't remove deleted recovery copy for {name}: {e}");
                }
            }
            for name in self.files.keys().filter(|n| !now.contains_key(*n)) {
                if self.warned_disabled_delete.insert(name.clone()) {
                    eprintln!(
                        "read-only save session: leaving canonical {name} on disk despite in-game deletion"
                    );
                }
            }
            if all_ok {
                self.image.clear();
                self.image.extend_from_slice(image);
            }
            return (Vec::new(), all_ok);
        }
        // Serialize against concurrent save imports or unlocks without blocking gameplay ticks:
        // defer via `RETRY_BACKOFF` only when another process holds the lock (`WouldBlock`). Any
        // other I/O error (e.g. unwritable or non-directory `backups/`) logs once and saves
        // unlocked, matching `write_keeping`'s contract so saves are never silently lost.
        let _lock = match try_acquire_import_lock(&self.dir) {
            Ok(lock) => Some(lock),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return (Vec::new(), false),
            Err(e) => {
                if !self.warned_lock {
                    self.warned_lock = true;
                    eprintln!("couldn't lock save folder backups: {e}; saving without import lock");
                }
                None
            }
        };
        let now = files_of(image);
        let mut written = Vec::new();
        let mut all_ok = true;
        for (name, bytes) in &now {
            if self.files.get(name) == Some(bytes) {
                self.cleanup_stale_recovery_bounded(name);
                continue;
            }
            // If another process modified or imported `dir/name` since this session last observed
            // it, require archiving the external copy under a unique `.external-*` backup before
            // overwriting so a newer external save can never be lost if `backups/` is unwritable.
            let dest = self.dir.join(name);
            let on_disk = match crate::recordings::read_regular_capped(&dest, MAX_GCI_FILE_BYTES) {
                Ok(b) => Some(b),
                Err(crate::recordings::ReadCappedError::Io(ref e))
                    if e.kind() == std::io::ErrorKind::NotFound =>
                {
                    None
                }
                Err(e) => {
                    all_ok = false;
                    eprintln!("couldn't read existing save {name} before update: {e}");
                    continue;
                }
            };
            if let Some(ref on_disk) = on_disk
                && self.files.get(name).map(Vec::as_slice) != Some(on_disk.as_slice())
                && on_disk.as_slice() != bytes.as_slice()
            {
                let disk_hash = fnv1a_64(on_disk);
                if self.preserved_external.get(name) != Some(&disk_hash) {
                    match preserve_external_copy(&self.dir, name, on_disk) {
                        Ok(()) => {
                            self.preserved_external.insert(name.clone(), disk_hash);
                        }
                        Err(e) => {
                            all_ok = false;
                            eprintln!(
                                "couldn't archive externally modified {name} ({e}); keeping canonical file"
                            );
                            let pending_hash = fnv1a_64(bytes);
                            if self.saved_recovery.get(name) != Some(&pending_hash)
                                && self.write_recovery_for(name, bytes).is_ok()
                            {
                                self.saved_recovery.insert(name.clone(), pending_hash);
                            }
                            continue;
                        }
                    }
                }
            }
            let keep_bak = !self.skip_backup_once.contains(name);
            let res = if keep_bak {
                write_keeping_prior(&self.dir, name, bytes, on_disk.as_deref())
            } else {
                write_without_backup(&self.dir, name, bytes)
            };
            match res {
                Ok(()) => {
                    self.skip_backup_once.remove(name);
                    self.preserved_external.remove(name);
                    self.cleanup_stale_recovery_bounded(name);
                    self.files.insert(name.clone(), bytes.clone());
                    written.push(name.clone());
                }
                Err(e) => {
                    all_ok = false;
                    eprintln!("couldn't write the save's {name}: {e}");
                }
            }
        }
        let removed: Vec<String> = self
            .files
            .keys()
            .filter(|n| !now.contains_key(*n))
            .cloned()
            .collect();
        for name in removed {
            let dest = self.dir.join(&name);
            let on_disk = match crate::recordings::read_regular_capped(&dest, MAX_GCI_FILE_BYTES) {
                Ok(b) => Some(b),
                Err(crate::recordings::ReadCappedError::Io(ref e))
                    if e.kind() == std::io::ErrorKind::NotFound =>
                {
                    None
                }
                Err(e) => {
                    all_ok = false;
                    eprintln!("couldn't read existing save {name} before removal: {e}");
                    continue;
                }
            };
            if let Some(ref on_disk) = on_disk
                && self.files.get(&name).map(Vec::as_slice) != Some(on_disk.as_slice())
            {
                let disk_hash = fnv1a_64(on_disk);
                if self.preserved_external.get(&name) != Some(&disk_hash) {
                    match preserve_external_copy(&self.dir, &name, on_disk) {
                        Ok(()) => {
                            self.preserved_external.insert(name.clone(), disk_hash);
                        }
                        Err(e) => {
                            all_ok = false;
                            eprintln!(
                                "couldn't archive externally modified {name} before removal ({e}); keeping canonical file"
                            );
                            continue;
                        }
                    }
                }
            }
            match back_up(&self.dir, &name) {
                Ok(()) => {
                    self.preserved_external.remove(&name);
                    self.cleanup_stale_recovery_bounded(&name);
                    self.files.remove(&name);
                }
                Err(e) => {
                    all_ok = false;
                    eprintln!("couldn't move {name} to the backups: {e}");
                }
            }
        }
        // Retry any orphaned recovery paths whose canonical entry was already deleted in an
        // earlier tick where unlinking the `.unsaved-*` copy transiently failed.
        let orphaned_recovery: Vec<String> = self
            .recovery_paths
            .keys()
            .filter(|n| !now.contains_key(*n) && !self.files.contains_key(*n))
            .cloned()
            .collect();
        for name in orphaned_recovery {
            self.cleanup_stale_recovery_bounded(&name);
        }
        if all_ok {
            self.image.clear();
            self.image.extend_from_slice(image);
        } else {
            // Invalidate the image fast path after a partial write so a later retry with the
            // baseline image still reconciles any files that diverged on disk.
            self.image.clear();
        }
        (written, all_ok)
    }
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Archives an externally modified save file under a unique `.external-*` backup name before a
/// stale session overwrites or removes it, so neither version is rotated out of the single `.bak`.
fn preserve_external_copy(dir: &Path, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    static EXT_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let pid = std::process::id();
    let seq = EXT_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let backup_dir = backups(dir);
    std::fs::create_dir_all(&backup_dir)?;
    let dest = backup_dir.join(format!("{name}.external-{stamp}-{pid}-{seq}.bak"));
    melee_save::card::write_atomic(&dest, bytes)?;
    eprintln!(
        "save {name} changed on disk externally; archived prior copy to {}",
        dest.display()
    );
    Ok(())
}

/// Allocates a unique sibling `.unsaved-*` recovery filename under `dir`.
fn next_recovery_path(dir: &Path, name: &str) -> PathBuf {
    static REC_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let pid = std::process::id();
    let seq = REC_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    dir.join(format!("{name}.unsaved-{stamp}-{pid}-{seq}.bak"))
}

fn write_pending_recovery_to(dest: &Path, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    melee_save::card::write_atomic(dest, bytes)?;
    eprintln!(
        "wrote pending save update for {name} to recovery file {}",
        dest.display()
    );
    Ok(())
}

/// Moves `dir/name` into the backups as `name.bak`, replacing an older one.
fn back_up(dir: &Path, name: &str) -> std::io::Result<()> {
    let from = dir.join(name);
    if !from.exists() {
        return Ok(());
    }
    let b = backups(dir);
    std::fs::create_dir_all(&b)?;
    std::fs::rename(from, b.join(format!("{name}.bak")))
}

/// Moves a rejected/damaged `dir/name` into `backups/` under a unique `.damaged-<ts>` name so
/// the previous good `backups/{name}.bak` is never overwritten.
fn quarantine_damaged(dir: &Path, name: &str) -> std::io::Result<()> {
    let from = dir.join(name);
    if !from.exists() {
        return Ok(());
    }
    let b = backups(dir);
    std::fs::create_dir_all(&b)?;
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    for n in 0u32..1000 {
        let target = if n == 0 {
            b.join(format!("{name}.damaged-{secs}"))
        } else {
            b.join(format!("{name}.damaged-{secs}-{n}"))
        };
        if !target.exists() {
            return std::fs::rename(&from, target);
        }
    }
    std::fs::rename(from, b.join(format!("{name}.damaged-{secs}-overflow")))
}

/// Atomically writes `dir/name` without touching `backups/{name}.bak`.
fn write_without_backup(dir: &Path, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    melee_save::card::write_atomic(dir.join(name), bytes)
}

/// Atomically writes `dir/name` (synced temp file + rename), keeping any previous version in
/// `backups/{name}.bak` without leaving `dir/name` missing mid-save. A transient failure updating
/// the backup copy is logged but does not block saving `dir/name`.
pub fn write_keeping(dir: &Path, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    let dest = dir.join(name);
    let prior = match crate::recordings::read_regular_capped(&dest, MAX_GCI_FILE_BYTES) {
        Ok(b) => Some(b),
        Err(crate::recordings::ReadCappedError::Io(ref e))
            if e.kind() == std::io::ErrorKind::NotFound =>
        {
            None
        }
        Err(e) => {
            eprintln!("couldn't read existing {name} for backup: {e}");
            None
        }
    };
    write_keeping_prior(dir, name, bytes, prior.as_deref())
}

fn write_keeping_prior(
    dir: &Path,
    name: &str,
    bytes: &[u8],
    prior: Option<&[u8]>,
) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    if let Some(old) = prior {
        let bak_res = (|| -> std::io::Result<()> {
            let b = backups(dir);
            std::fs::create_dir_all(&b)?;
            melee_save::card::write_atomic(b.join(format!("{name}.bak")), old)
        })();
        if let Err(e) = bak_res {
            eprintln!("couldn't update the backup for {name}: {e}");
        }
    }
    melee_save::card::write_atomic(dir.join(name), bytes)
}

/// What an import found: the card files to bring in, by name.
#[derive(Debug)]
pub struct Import {
    pub files: BTreeMap<String, Vec<u8>>,
}

impl Import {
    /// The Camera Mode snapshots among the files.
    pub fn snapshots(&self) -> usize {
        self.files.keys().filter(|n| *n != SAVE_FILE).count()
    }
}

/// Melee's files in a `.gci` or a raw card image, its save judged as the game would load it.
pub fn import(bytes: &[u8]) -> Result<Import, String> {
    let files: BTreeMap<String, Vec<u8>> = if bytes.len() == melee_save::card::CARD_SIZE {
        files_of_import_card(bytes)?
    } else {
        let g = Gci::parse(bytes).map_err(|e| format!("it isn't a .gci or a card image ({e})"))?;
        [(g.folder_name(), g.to_bytes())].into()
    };
    let files: BTreeMap<_, _> = files.into_iter().filter(|(_, b)| melee_file(b)).collect();
    if !files.contains_key(SAVE_FILE) {
        return Err("it has no Melee save".into());
    }
    judge(&files).map_err(|why| format!("its save {why}"))?;
    Ok(Import { files })
}

/// Whether the save among `files` loads whole, judged on a card of its own as the game's load
/// judges it; else why not.
fn judge(files: &BTreeMap<String, Vec<u8>>) -> Result<(), &'static str> {
    let (mut card, _) = card_of(files);
    judge_card(&mut card)
}

/// Whether the save already inserted into `card` loads whole as the game's load judges it,
/// including all expected Melee save and name-tag logical files.
fn judge_card(card: &mut Card) -> Result<(), &'static str> {
    let l = melee::load(Some(card), &console(), &mut Clock::at(0));
    match l.verdict {
        Verdict::Loaded { open: 0 } => {
            let complete = l.run.file_results[1] == 0
                && l.run.bufs.files[1].len() >= melee::SAVE_DATA
                && (2..=melee::BANKS + 1).all(|i| {
                    l.run.file_results[i] == 0 && l.run.bufs.files[i].len() >= melee::NAME_TAG_BANK
                });
            if complete {
                Ok(())
            } else {
                Err("isn't one the game can read")
            }
        }
        v => Err(verdict_words(&v)),
    }
}

/// Whether a `.gci`'s bytes are one of Melee's files (`GALE` by `01`).
fn melee_file(bytes: &[u8]) -> bool {
    bytes.len() >= 0x40 && {
        let e = DirEntry(bytes[..0x40].try_into().expect("an entry"));
        e.game_name() == b"GALE" && e.company() == b"01"
    }
}

/// A load's verdict in words.
fn verdict_words(v: &Verdict) -> &'static str {
    match v {
        Verdict::Loaded { .. } | Verdict::Damaged { .. } => "is damaged",
        Verdict::BadFile { .. } => "isn't one the game can read",
        Verdict::NoFile => "is missing",
        Verdict::Broken | Verdict::Encoding | Verdict::NoCard | Verdict::Other(_) => {
            "is on a card the game can't read"
        }
    }
}

/// Replaces the folder's files with an import's, preserving any existing `.bak` backups until the
/// new primaries are committed and quarantining a damaged active save (including one with a
/// corrupt `.gci` header) rather than rotating it over the last good `.bak` or discarding it.
/// If any read or write fails, aborts or restores the exact previous files and leaves `.bak`
/// untouched.
pub fn replace(dir: &Path, import: &Import) -> std::io::Result<()> {
    let _import_lock = acquire_import_lock_or_unsupported(dir)?;
    let import_lower: std::collections::BTreeSet<String> = import
        .files
        .keys()
        .map(|k| k.to_ascii_lowercase())
        .collect();
    // Read raw bytes of every existing `.gci` file in `dir` directly (aborting on I/O errors other
    // than `NotFound`) so canonical saves with damaged headers or payloads (under any filename
    // casing) and colliding destinations are never silently skipped or lost on rollback.
    let mut previous_melee: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut previous_restore: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut corrupt_canonicals: Vec<(String, Vec<u8>)> = Vec::new();
    match std::fs::read_dir(dir) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry?;
                let p = entry.path();
                if !p.extension().is_some_and(|x| x.eq_ignore_ascii_case("gci")) {
                    continue;
                }
                let Some(name_os) = p.file_name() else {
                    continue;
                };
                let name = name_os.to_string_lossy().into_owned();
                let bytes = match crate::recordings::read_regular_capped(&p, MAX_GCI_FILE_BYTES) {
                    Ok(b) => b,
                    Err(crate::recordings::ReadCappedError::Io(e))
                        if e.kind() == std::io::ErrorKind::NotFound =>
                    {
                        continue;
                    }
                    Err(crate::recordings::ReadCappedError::Io(e)) => return Err(e),
                    Err(crate::recordings::ReadCappedError::NotRegular) => {
                        let lower = name.to_ascii_lowercase();
                        if name.eq_ignore_ascii_case(SAVE_FILE) || import_lower.contains(&lower) {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::InvalidData,
                                format!("existing save {name} is not a regular file"),
                            ));
                        }
                        continue;
                    }
                    Err(crate::recordings::ReadCappedError::TooLarge(_)) => {
                        let lower = name.to_ascii_lowercase();
                        if name.eq_ignore_ascii_case(SAVE_FILE) || import_lower.contains(&lower) {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::InvalidData,
                                format!(
                                    "existing save {name} exceeds {} MiB",
                                    MAX_GCI_FILE_BYTES >> 20
                                ),
                            ));
                        }
                        continue;
                    }
                };
                if melee_file(&bytes) {
                    previous_melee.insert(name.clone(), bytes.clone());
                    previous_restore.insert(name, bytes);
                } else {
                    let lower = name.to_ascii_lowercase();
                    if name.eq_ignore_ascii_case(SAVE_FILE) {
                        corrupt_canonicals.push((name.clone(), bytes.clone()));
                        previous_restore.insert(name, bytes);
                    } else if import_lower.contains(&lower) {
                        previous_restore.insert(name, bytes);
                    }
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    // Check each case-variant of the canonical save name in `previous_melee` individually so a
    // differently cased damaged save on Windows/macOS is quarantined rather than rotated over `.bak`.
    let damaged_melee_canonicals: BTreeSet<String> = previous_melee
        .iter()
        .filter(|(name, bytes)| {
            if !name.eq_ignore_ascii_case(SAVE_FILE) {
                return false;
            }
            let mut single = BTreeMap::new();
            single.insert(SAVE_FILE.to_owned(), (*bytes).clone());
            judge(&single).is_err()
        })
        .map(|(name, _)| name.clone())
        .collect();
    static TXN_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let txn_id = TXN_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let txn_pid = std::process::id();
    let txn_nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let txn_stamp = (txn_nanos / 1_000_000_000) as u64;
    let txn_tag = format!("{txn_nanos}-{txn_pid}-{txn_id}");
    let backup_dir = backups(dir);
    let mut staged_baks: Vec<(String, PathBuf, PathBuf)> = Vec::new();
    let mut written_new = Vec::new();
    let mut removed_old = Vec::new();
    let res: std::io::Result<()> = (|| {
        // Stage backups of healthy previous files under process-and-transaction-unique `.new`
        // paths (and any damaged primary save, including corrupt-header or case-variant files,
        // under distinct `.damaged-*` paths) BEFORE replacing primaries so an unwritable
        // backup directory aborts cleanly and retries never overwrite a retained recovery copy.
        let stage_damaged = |source_name: &str,
                             old_bytes: &[u8],
                             staged_baks: &mut Vec<(String, PathBuf, PathBuf)>|
         -> std::io::Result<()> {
            std::fs::create_dir_all(&backup_dir)?;
            let final_damaged = (0u32..1000)
                .map(|seq| {
                    if seq == 0 {
                        backup_dir.join(format!("{SAVE_FILE}.damaged-{txn_stamp}"))
                    } else {
                        backup_dir.join(format!("{SAVE_FILE}.damaged-{txn_stamp}-{seq}"))
                    }
                })
                .find(|p| !p.exists() && !staged_baks.iter().any(|(_, _, dst)| dst == p))
                .unwrap_or_else(|| {
                    backup_dir.join(format!(
                        "{SAVE_FILE}.damaged-{txn_tag}-{}",
                        staged_baks.len()
                    ))
                });
            let mut tmp_os = final_damaged.as_os_str().to_os_string();
            tmp_os.push(format!(".{txn_tag}.new"));
            let tmp_damaged = PathBuf::from(tmp_os);
            melee_save::card::write_atomic(&tmp_damaged, old_bytes)?;
            staged_baks.push((source_name.to_owned(), tmp_damaged, final_damaged));
            Ok(())
        };
        for (name, old_bytes) in &corrupt_canonicals {
            stage_damaged(name, old_bytes, &mut staged_baks)?;
        }
        for (name, old_bytes) in &previous_melee {
            std::fs::create_dir_all(&backup_dir)?;
            if damaged_melee_canonicals.contains(name) {
                stage_damaged(name, old_bytes, &mut staged_baks)?;
                continue;
            }
            let tmp_bak = backup_dir.join(format!("{name}.bak.{txn_tag}.new"));
            let final_bak = backup_dir.join(format!("{name}.bak"));
            melee_save::card::write_atomic(&tmp_bak, old_bytes)?;
            staged_baks.push((name.clone(), tmp_bak, final_bak));
        }
        // Remove omitted old files (matching case-insensitively so case-only replacements on
        // Windows/macOS never delete the newly written file afterward).
        for name in previous_restore.keys() {
            let lower = name.to_ascii_lowercase();
            let case_only_rename =
                import_lower.contains(&lower) && !import.files.contains_key(name);
            let is_melee = previous_melee.contains_key(name);
            let is_corrupt_canonical = corrupt_canonicals.iter().any(|(cname, _)| cname == name);
            if ((is_melee || is_corrupt_canonical) && !import_lower.contains(&lower))
                || case_only_rename
            {
                let p = dir.join(name);
                if p.exists() {
                    std::fs::remove_file(&p)?;
                    removed_old.push(name.clone());
                }
            }
        }
        for (name, bytes) in &import.files {
            write_without_backup(dir, name, bytes)?;
            if !previous_restore.contains_key(name) {
                written_new.push(name.clone());
            }
        }
        Ok(())
    })();
    if let Err(err) = res {
        for name in written_new {
            let _ = std::fs::remove_file(dir.join(name));
        }
        // Only remove a staged recovery copy when its corresponding primary file restored cleanly.
        let mut restored_primaries = BTreeSet::new();
        for (name, bytes) in &previous_restore {
            if let Err(re) = melee_save::card::write_atomic(dir.join(name), bytes) {
                eprintln!(
                    "couldn't restore previous save {}: {re}",
                    dir.join(name).display()
                );
            } else {
                restored_primaries.insert(name.clone());
            }
        }
        for (source_name, tmp_bak, _) in staged_baks {
            if restored_primaries.contains(&source_name) {
                let _ = std::fs::remove_file(tmp_bak);
            }
        }
        return Err(err);
    }
    let _ = removed_old;
    // Commit staged backups now that the new primary files are in place. Displace any existing
    // `.bak` to a unique `.bak.<ts>-<txn>.prev` before promoting so a later promotion failure
    // restores every older `.bak` intact as well as rolling back the primary files.
    let mut promote_err: Option<std::io::Error> = None;
    let mut displaced_baks: Vec<(String, PathBuf, PathBuf)> = Vec::new();
    let mut created_baks: Vec<(String, PathBuf)> = Vec::new();
    for (source_name, tmp_bak, final_bak) in &staged_baks {
        let prev_bak = if final_bak.is_file() {
            let mut p = final_bak.as_os_str().to_os_string();
            p.push(format!(".{txn_tag}.prev"));
            let prev = PathBuf::from(p);
            if let Err(e) = std::fs::rename(final_bak, &prev) {
                eprintln!(
                    "couldn't preserve prior backup {}: {e}",
                    final_bak.display()
                );
                promote_err = Some(e);
                break;
            }
            displaced_baks.push((source_name.clone(), prev.clone(), final_bak.clone()));
            Some(prev)
        } else {
            None
        };
        match std::fs::rename(tmp_bak, final_bak) {
            Ok(()) => {
                if prev_bak.is_none() {
                    created_baks.push((source_name.clone(), final_bak.clone()));
                }
            }
            Err(e) => {
                eprintln!("couldn't promote backup {}: {e}", final_bak.display());
                promote_err = Some(e);
                break;
            }
        }
    }
    if let Some(err) = promote_err {
        for name in written_new {
            let _ = std::fs::remove_file(dir.join(name));
        }
        let mut restored_primaries = BTreeSet::new();
        for (name, bytes) in &previous_restore {
            if let Err(re) = melee_save::card::write_atomic(dir.join(name), bytes) {
                eprintln!(
                    "couldn't restore previous save {}: {re}",
                    dir.join(name).display()
                );
            } else {
                restored_primaries.insert(name.clone());
            }
        }
        // Restore any `.bak` files displaced before the failing promotion. If a promoted `.bak`
        // holds the only surviving copy of a primary whose restore failed, move that promoted
        // copy to a unique non-overwriting `.recovery-*` path BEFORE restoring `.prev` over it.
        rollback_displaced_baks(displaced_baks, &restored_primaries, &txn_tag);
        for (source_name, created) in created_baks {
            if restored_primaries.contains(&source_name) {
                let _ = std::fs::remove_file(created);
            }
        }
        for (source_name, tmp_bak, _) in &staged_baks {
            if restored_primaries.contains(source_name) && tmp_bak.exists() {
                let _ = std::fs::remove_file(tmp_bak);
            }
        }
        return Err(err);
    }
    for (_, prev_bak, _) in displaced_baks {
        let _ = std::fs::remove_file(prev_bak);
    }
    Ok(())
}

struct ImportLock {
    _file: std::fs::File,
}

/// Non-blocking single attempt to acquire the save-directory lock (used by gameplay `Kept`
/// writes so an in-progress import defers to `RETRY_BACKOFF` without stalling a tick).
fn try_acquire_import_lock(dir: &Path) -> std::io::Result<ImportLock> {
    let lock_dir = backups(dir);
    std::fs::create_dir_all(&lock_dir)?;
    let path = lock_dir.join(".import.lock");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)?;
    match file.try_lock() {
        Ok(()) => Ok(ImportLock { _file: file }),
        Err(std::fs::TryLockError::WouldBlock) => Err(std::io::Error::new(
            std::io::ErrorKind::WouldBlock,
            "another save operation is already in progress",
        )),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

/// Serializes concurrent save imports targeting the same save directory (including across separate
/// player processes) via an OS-level exclusive advisory lock on a persistent `.import.lock` file
/// under `backups(dir)`. Never deletes the lock file so two processes can never race on unlink,
/// and the OS releases the lock immediately if a process exits or crashes.
fn acquire_import_lock(dir: &Path) -> std::io::Result<ImportLock> {
    let lock_dir = backups(dir);
    std::fs::create_dir_all(&lock_dir)?;
    let path = lock_dir.join(".import.lock");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(ImportLock { _file: file }),
            Err(std::fs::TryLockError::WouldBlock) => {
                if std::time::Instant::now() >= deadline {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::WouldBlock,
                        "another save import is already in progress",
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(e),
        }
    }
}

fn rollback_displaced_baks(
    displaced_baks: Vec<(String, PathBuf, PathBuf)>,
    restored_primaries: &BTreeSet<String>,
    txn_tag: &str,
) {
    for (source_name, prev_bak, final_bak) in displaced_baks {
        if !restored_primaries.contains(&source_name) && final_bak.is_file() {
            let mut preserved = false;
            for seq in 0u32..1000 {
                let mut p = final_bak.as_os_str().to_os_string();
                if seq == 0 {
                    p.push(format!(".recovery-{txn_tag}"));
                } else {
                    p.push(format!(".recovery-{txn_tag}-{seq}"));
                }
                let recovery = PathBuf::from(p);
                // Reserve the unique destination atomically before moving into it so a concurrent
                // process can never collide with or clobber an existing recovery file.
                if recovery.exists() {
                    continue;
                }
                if std::fs::hard_link(&final_bak, &recovery).is_ok() {
                    let _ = std::fs::remove_file(&final_bak);
                    preserved = true;
                    break;
                }
                if let Ok(mut dst) = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&recovery)
                {
                    let copied = std::fs::File::open(&final_bak)
                        .and_then(|mut src| std::io::copy(&mut src, &mut dst))
                        .and_then(|_| dst.sync_all());
                    drop(dst);
                    if copied.is_ok() {
                        let _ = std::fs::remove_file(&final_bak);
                        preserved = true;
                        break;
                    }
                    let _ = std::fs::remove_file(&recovery);
                }
            }
            if !preserved {
                // Could not preserve the promoted primary bytes; leave them in place rather
                // than overwriting them with `.prev`.
                eprintln!(
                    "couldn't preserve promoted backup {}; leaving it in place",
                    final_bak.display()
                );
                continue;
            }
        }
        let _ = std::fs::rename(&prev_bak, &final_bak);
    }
}

/// The folder's card as a raw image (`.raw`), for export.
pub fn export_raw(dir: &Path) -> Vec<u8> {
    card_of(&read_dir(dir)).0.into_image()
}

/// The save's `.gci`, for export; none when there is no save yet.
pub fn export_gci(dir: &Path) -> Option<Vec<u8>> {
    crate::recordings::read_regular_capped(&dir.join(SAVE_FILE), MAX_GCI_FILE_BYTES).ok()
}

/// Whether the folder's save has everything unlocked; none without a readable save.
pub fn unlocked(dir: &Path) -> Option<bool> {
    let (mut card, _) = card_of(&read_dir(dir));
    let l = melee::load(Some(&mut card), &console(), &mut Clock::at(0));
    l.data.map(|d| melee_save::unlock::is_unlocked(&d.save))
}

/// Acquires the import lock, falling back to `Ok(None)` only on filesystems that do not support
/// advisory locks (`ErrorKind::Unsupported`) while still rejecting contention (`WouldBlock`) and
/// real I/O errors.
fn acquire_import_lock_or_unsupported(dir: &Path) -> std::io::Result<Option<ImportLock>> {
    match acquire_import_lock(dir) {
        Ok(lock) => Ok(Some(lock)),
        Err(e) if e.kind() == std::io::ErrorKind::Unsupported => {
            eprintln!("save folder does not support advisory locks ({e}); proceeding unlocked");
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// Unlocks everything in the folder's save (`unlock::unlock_all`), written as the game's save
/// writes it, at `now` (seconds since 2000-01-01, the clock's); the old save kept in the
/// backups. Records stay.
pub fn unlock_all(dir: &Path, now: u32) -> Result<(), String> {
    let _import_lock = acquire_import_lock_or_unsupported(dir).map_err(|e| e.to_string())?;
    let existing = read_dir(dir);
    judge(&existing).map_err(|why| format!("the save {why}"))?;
    let (mut card, _) = card_of(&existing);
    let console = console();
    let mut clock = Clock::at(now);
    let l = melee::load(Some(&mut card), &console, &mut clock);
    let Some(mut data) = l.data else {
        return Err(format!("the save {}", verdict_words(&l.verdict)));
    };
    melee_save::unlock::unlock_all(&mut data.save, now);
    let header = melee::read_header(&mut card, FILENAME, &console, &mut clock)
        .ok_or("the save's header can't be read")?;
    let (r, _) = melee::save(&mut card, &data, &header, &console, &mut clock);
    if r != 0 {
        return Err(format!("the save couldn't be written ({r})"));
    }
    let files = files_of(card.image());
    let bytes = files.get(SAVE_FILE).ok_or("the save is gone")?;
    write_keeping(dir, SAVE_FILE, bytes).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A save folder's card round trips: the files a card is made from come back byte for
    /// byte, and an unchanged card writes nothing.
    #[test]
    fn a_card_keeps_its_files() {
        let Some(card) = std::env::var_os("SSBM_RS_LOCAL")
            .map(|l| PathBuf::from(l).join("lockstep/recordings/2026-10-06_17-13-21.card"))
            .filter(|p| p.exists())
        else {
            melee_local_data::skip!("skipped: no SSBM_RS_LOCAL");
            return;
        };
        let image = std::fs::read(card).unwrap();
        let files = files_of(&image);
        assert!(files.contains_key(SAVE_FILE), "{:?}", files.keys());
        assert!(files.len() >= 2, "a snapshot too");
        let (made, notes) = card_of(&files);
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(files_of(made.image()), files);
        let dir = std::env::temp_dir().join(format!("melee-hd-saves-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (n, b) in &files {
            write_keeping(&dir, n, b).unwrap();
        }
        let (image, mut kept) = Kept::open(&dir);
        assert_eq!(image, made.image(), "reused judged card matches fresh card");
        assert!(kept.update(&image).is_empty());
        assert_eq!(read_dir(&dir), files);
        // An import of the card's image brings the same files.
        let i = import(&image).expect("an importable card");
        assert_eq!(i.files, files);
        assert_eq!(unlocked(&dir), Some(false));
        unlock_all(&dir, 900_000_000).unwrap();
        assert_eq!(unlocked(&dir), Some(true));
        assert!(backups(&dir).join(format!("{SAVE_FILE}.bak")).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `Kept::update_card` short-circuits on `Card::write_gen()` without comparing the 512 KiB
    /// card image on steady-state ticks, and immediately persists changes when the card mutates.
    #[test]
    fn kept_update_card_skips_when_write_gen_matches_and_saves_on_change() {
        let dir = std::env::temp_dir().join(format!("melee-hd-saves-gen-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (image, mut kept) = Kept::open(&dir);
        let mut card = Card::from_image(image).unwrap();

        // First tick compares once and records the card's write_gen; subsequent unchanged ticks
        // skip the 512 KiB comparison completely.
        assert!(kept.update_card(&card).is_empty());
        assert_eq!(kept.image_compares, 1);
        for _ in 0..10 {
            assert!(kept.update_card(&card).is_empty());
        }
        assert_eq!(
            kept.image_compares, 1,
            "unchanged Card::write_gen must skip 512 KiB image compare"
        );

        // Mutating the card advances write_gen and triggers an update check on the next tick.
        card.format(&console(), 42);
        assert!(kept.update_card(&card).is_empty());
        assert_eq!(kept.image_compares, 2);
        assert!(kept.update_card(&card).is_empty());
        assert_eq!(kept.image_compares, 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn quarantine_damaged_preserves_existing_last_good_backup() {
        let dir =
            std::env::temp_dir().join(format!("melee-hd-saves-quarantine-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(backups(&dir)).unwrap();
        let good_bak = backups(&dir).join(format!("{SAVE_FILE}.bak"));
        std::fs::write(&good_bak, b"last-good-save").unwrap();
        // Write a damaged Melee GCI header so Kept::open rejects and quarantines it.
        let mut damaged = vec![0u8; 0x40 + 0x2000];
        damaged[0..4].copy_from_slice(b"GALE");
        damaged[4..6].copy_from_slice(b"01");
        damaged[8..8 + FILENAME.len()].copy_from_slice(FILENAME);
        std::fs::write(dir.join(SAVE_FILE), &damaged).unwrap();

        let _ = Kept::open(&dir);
        assert!(!dir.join(SAVE_FILE).exists(), "damaged save quarantined");
        assert_eq!(
            std::fs::read(&good_bak).unwrap(),
            b"last-good-save",
            "last good .bak must not be overwritten by damaged quarantine"
        );
        let quarantined: Vec<_> = std::fs::read_dir(backups(&dir))
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(&format!("{SAVE_FILE}.damaged-"))
            })
            .collect();
        assert_eq!(quarantined.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn replace_with_damaged_active_save_preserves_existing_backup() {
        let dir = std::env::temp_dir().join(format!(
            "melee-hd-saves-replace-damaged-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(backups(&dir)).unwrap();
        let good_bak = backups(&dir).join(format!("{SAVE_FILE}.bak"));
        std::fs::write(&good_bak, b"last-good-save").unwrap();
        let mut damaged = vec![0u8; 0x40 + 0x2000];
        damaged[0..4].copy_from_slice(b"GALE");
        damaged[4..6].copy_from_slice(b"01");
        damaged[8..8 + FILENAME.len()].copy_from_slice(FILENAME);
        std::fs::write(dir.join(SAVE_FILE), &damaged).unwrap();

        let mut files = BTreeMap::new();
        files.insert(SAVE_FILE.to_string(), b"replacement-save".to_vec());
        let imp = Import { files };
        replace(&dir, &imp).unwrap();
        assert_eq!(
            std::fs::read(dir.join(SAVE_FILE)).unwrap(),
            b"replacement-save"
        );
        assert_eq!(
            std::fs::read(&good_bak).unwrap(),
            b"last-good-save",
            "replace() must not overwrite last good .bak with a damaged active save"
        );
        let quarantined: Vec<_> = std::fs::read_dir(backups(&dir))
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(&format!("{SAVE_FILE}.damaged-"))
            })
            .collect();
        assert_eq!(quarantined.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn replace_failure_during_backup_promotion_rolls_back_omitted_snapshot() {
        let dir = std::env::temp_dir().join(format!(
            "melee-hd-saves-promote-fail-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(backups(&dir)).unwrap();
        let snap_name = "01-GALE-SnapShot.gci";
        let mut snap = vec![0u8; 0x40 + 0x2000];
        snap[0..4].copy_from_slice(b"GALE");
        snap[4..6].copy_from_slice(b"01");
        snap[8..16].copy_from_slice(b"SnapShot");
        snap[0x40..0x44].copy_from_slice(b"SNAP");
        std::fs::write(dir.join(snap_name), &snap).unwrap();
        // Blocking non-empty directory at the backup destination forces rename(.bak.new -> .bak)
        // to fail across Windows, macOS, and Linux.
        let blocking_dir = backups(&dir).join(format!("{snap_name}.bak"));
        std::fs::create_dir_all(&blocking_dir).unwrap();
        std::fs::write(blocking_dir.join("lock"), b"busy").unwrap();

        let mut new_save = vec![0u8; 0x40 + 0x2000];
        new_save[0..4].copy_from_slice(b"GALE");
        new_save[4..6].copy_from_slice(b"01");
        new_save[8..8 + FILENAME.len()].copy_from_slice(FILENAME);
        let mut files = BTreeMap::new();
        files.insert(SAVE_FILE.to_string(), new_save);
        let imp = Import { files };
        assert!(replace(&dir, &imp).is_err());
        assert!(
            !dir.join(SAVE_FILE).exists(),
            "newly imported save must be removed when backup promotion rolls back"
        );
        assert_eq!(
            std::fs::read(dir.join(snap_name)).unwrap(),
            snap,
            "failed backup promotion must restore omitted snapshot instead of losing it"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_card_rejects_sanitized_and_case_folded_filename_collisions() {
        let make_card = |name_a: &[u8], name_b: &[u8]| -> Vec<u8> {
            let console = console();
            let mut clock = Clock::at(0);
            let mut card = Card::blank();
            card.format(&console, 0);
            {
                let (mut m, res) = card.mount(&console, &mut clock);
                assert_eq!(res, 0);
                let _ = m.create(name_a, 0x2000).expect("create a");
                let _ = m.create(name_b, 0x2000).expect("create b");
            }
            card.into_image()
        };

        // Sanitization collision: ':' and '_' both map to '_'.
        let img1 = make_card(b"123:4", b"123_4");
        let err1 = files_of_import_card(&img1).unwrap_err();
        assert!(err1.contains("123:4") && err1.contains("123_4"), "{err1}");

        // Case-only collision on Windows/macOS filesystems.
        let img2 = make_card(b"SnapShot", b"snapshot");
        let err2 = files_of_import_card(&img2).unwrap_err();
        assert!(
            err2.contains("SnapShot") && err2.contains("snapshot"),
            "{err2}"
        );
    }

    #[test]
    fn unlock_all_rejects_one_sector_header_only_save() {
        let dir = std::env::temp_dir().join(format!(
            "melee-hd-saves-unlock-damaged-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Build a valid Melee save, then truncate it to a 1-sector GCI containing only sector 0
        // (intact header, zero logical blocks): generic HSD open succeeds with empty buffers, but
        // strict completeness check must reject it before mutating or reporting success.
        let mut card = Card::blank();
        let console = console();
        let mut clock = Clock::at(100);
        card.format(&console, 100);
        let save = melee::SaveData::default();
        let header = melee::Header {
            comment: [0; 0x40],
            banner: vec![0; melee::BANNER],
            icons: vec![0; melee::ICONS],
        };
        let (r, _) = melee::create(&mut card, &save, &header, &console, &mut clock);
        assert_eq!(r, 0);
        let full = files_of(card.image());
        let mut gci = full.get(SAVE_FILE).unwrap().clone();
        // Truncate to 0x40 GCI header + 1 sector (0x2000) and update dir-entry block count (0x38..0x3A) = 1.
        gci.truncate(0x40 + 0x2000);
        gci[0x38..0x3A].copy_from_slice(&1u16.to_be_bytes());
        std::fs::write(dir.join(SAVE_FILE), &gci).unwrap();

        let err = unlock_all(&dir, 200).unwrap_err();
        assert!(err.contains("the save"), "{err}");
        assert_eq!(
            std::fs::read(dir.join(SAVE_FILE)).unwrap(),
            gci,
            "rejected save must not be overwritten"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn replace_preserves_case_only_renamed_file_and_restores_prior_backups_on_failure() {
        let dir = std::env::temp_dir().join(format!(
            "melee-hd-saves-case-and-bak-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(backups(&dir)).unwrap();

        let make_gci = |name: &[u8], marker: &[u8; 4]| {
            let mut b = vec![0u8; 0x40 + 0x2000];
            b[0..4].copy_from_slice(b"GALE");
            b[4..6].copy_from_slice(b"01");
            b[8..8 + name.len()].copy_from_slice(name);
            b[0x40..0x44].copy_from_slice(marker);
            b
        };

        // 1. Case-only rename (`SnapShot` -> `snapshot`) must not delete the newly imported file
        // on case-insensitive volumes (Windows/macOS).
        let old_snap = make_gci(b"SnapShot", b"OLD1");
        let new_snap = make_gci(b"snapshot", b"NEW1");
        std::fs::write(dir.join("01-GALE-SnapShot.gci"), &old_snap).unwrap();
        let mut imp_files = BTreeMap::new();
        imp_files.insert("01-GALE-snapshot.gci".to_owned(), new_snap.clone());
        replace(&dir, &Import { files: imp_files }).unwrap();
        assert_eq!(
            std::fs::read(dir.join("01-GALE-snapshot.gci")).unwrap(),
            new_snap,
            "case-only replacement must remain on disk with the new contents"
        );

        // 2. Two backup promotions where the second fails must restore the first file's original
        // prior `.bak` bytes instead of leaving it overwritten.
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(backups(&dir)).unwrap();
        let a_name = "01-GALE-Alpha.gci";
        let b_name = "01-GALE-Beta.gci";
        let a_active = make_gci(b"Alpha", b"ACTA");
        let b_active = make_gci(b"Beta", b"ACTB");
        let a_older_bak = b"OLDER_ALPHA_BACKUP".to_vec();
        std::fs::write(dir.join(a_name), &a_active).unwrap();
        std::fs::write(dir.join(b_name), &b_active).unwrap();
        std::fs::write(backups(&dir).join(format!("{a_name}.bak")), &a_older_bak).unwrap();
        // Force the second promotion (`Beta.gci.bak`) to fail with a non-empty directory.
        let blocking = backups(&dir).join(format!("{b_name}.bak"));
        std::fs::create_dir_all(&blocking).unwrap();
        std::fs::write(blocking.join("lock"), b"busy").unwrap();

        let mut imp2 = BTreeMap::new();
        imp2.insert(SAVE_FILE.to_owned(), make_gci(FILENAME, b"NEW2"));
        assert!(replace(&dir, &Import { files: imp2 }).is_err());
        assert_eq!(
            std::fs::read(backups(&dir).join(format!("{a_name}.bak"))).unwrap(),
            a_older_bak,
            "failed second promotion must restore the first file's older .bak"
        );
        assert_eq!(std::fs::read(dir.join(a_name)).unwrap(), a_active);
        assert_eq!(std::fs::read(dir.join(b_name)).unwrap(), b_active);

        // 3. A canonical save with a corrupt `.gci` header (rejected by `melee_file`) must still
        // be quarantined on import without clobbering `.bak`, and restored verbatim on rollback.
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(backups(&dir)).unwrap();
        let corrupt_header = b"NOT_A_VALID_GCI_HEADER_0123456789".to_vec();
        let good_bak = b"LAST_KNOWN_GOOD_BACKUP".to_vec();
        std::fs::write(dir.join(SAVE_FILE), &corrupt_header).unwrap();
        std::fs::write(backups(&dir).join(format!("{SAVE_FILE}.bak")), &good_bak).unwrap();

        let new_save = make_gci(FILENAME, b"IMP3");
        let mut imp3 = BTreeMap::new();
        imp3.insert(SAVE_FILE.to_owned(), new_save.clone());
        replace(&dir, &Import { files: imp3 }).unwrap();
        assert_eq!(std::fs::read(dir.join(SAVE_FILE)).unwrap(), new_save);
        assert_eq!(
            std::fs::read(backups(&dir).join(format!("{SAVE_FILE}.bak"))).unwrap(),
            good_bak,
            "corrupt-header canonical save must not overwrite last good .bak"
        );
        let quarantined: Vec<_> = std::fs::read_dir(backups(&dir))
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".damaged-"))
            .collect();
        assert_eq!(quarantined.len(), 1);
        assert_eq!(
            std::fs::read(quarantined[0].path()).unwrap(),
            corrupt_header
        );

        // 4. A valid-header but damaged canonical save stored under different filename casing
        // must still be quarantined rather than rotated over the last good `.bak`.
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(backups(&dir)).unwrap();
        let damaged_lower_case = make_gci(FILENAME, b"DMG4");
        let lower_name = SAVE_FILE.to_ascii_lowercase();
        std::fs::write(dir.join(&lower_name), &damaged_lower_case).unwrap();
        std::fs::write(backups(&dir).join(format!("{SAVE_FILE}.bak")), &good_bak).unwrap();
        let mut imp4 = BTreeMap::new();
        imp4.insert(SAVE_FILE.to_owned(), new_save.clone());
        replace(&dir, &Import { files: imp4 }).unwrap();
        assert_eq!(
            std::fs::read(backups(&dir).join(format!("{SAVE_FILE}.bak"))).unwrap(),
            good_bak,
            "differently cased damaged canonical save must not overwrite last good .bak"
        );
        let quarantined2: Vec<_> = std::fs::read_dir(backups(&dir))
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".damaged-"))
            .collect();
        assert_eq!(quarantined2.len(), 1);
        assert_eq!(
            std::fs::read(quarantined2[0].path()).unwrap(),
            damaged_lower_case
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rollback_displaced_baks_preserves_promoted_primary_when_primary_restore_failed() {
        let dir = std::env::temp_dir().join(format!(
            "melee-hd-rollback-displaced-recovery-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let final_bak = dir.join("A.gci.bak");
        let prev_bak = dir.join("A.gci.bak.100-1.prev");
        let promoted_primary_bytes = b"ORIGINAL_PRIMARY_A_ONLY_SURVIVING_COPY".to_vec();
        let older_bak_bytes = b"OLDER_BAK_A".to_vec();
        std::fs::write(&final_bak, &promoted_primary_bytes).unwrap();
        std::fs::write(&prev_bak, &older_bak_bytes).unwrap();

        // Primary A failed to restore (not in `restored_primaries`): rolling back displaced `.bak`
        // must preserve the promoted primary copy in a `.recovery-*` file before restoring `.prev`.
        let restored = BTreeSet::new();
        rollback_displaced_baks(
            vec![("A.gci".to_owned(), prev_bak.clone(), final_bak.clone())],
            &restored,
            "100-1",
        );
        assert_eq!(std::fs::read(&final_bak).unwrap(), older_bak_bytes);
        let recoveries: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".recovery-"))
            .collect();
        assert_eq!(recoveries.len(), 1);
        assert_eq!(
            std::fs::read(recoveries[0].path()).unwrap(),
            promoted_primary_bytes
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_lock_serializes_concurrent_imports_and_cleans_up_on_drop() {
        let dir = std::env::temp_dir().join(format!("melee-hd-import-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let lock = acquire_import_lock(&dir).expect("first lock succeeds");
        let err = acquire_import_lock(&dir).err().expect("second lock blocks");
        assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock);
        drop(lock);
        let lock2 = acquire_import_lock(&dir).expect("reacquire after drop succeeds");
        drop(lock2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn kept_update_saves_when_backups_cannot_be_locked_and_archives_external_changes() {
        let mut gci_bytes = vec![0u8; 0x40 + 0x2000];
        gci_bytes[0..4].copy_from_slice(b"GALE");
        gci_bytes[4..6].copy_from_slice(b"01");
        gci_bytes[8..8 + FILENAME.len()].copy_from_slice(FILENAME);
        gci_bytes[0x38..0x3A].copy_from_slice(&1u16.to_be_bytes());
        gci_bytes[0x40] = 0x5A;
        let gci = Gci::parse(&gci_bytes).unwrap();
        let insert_gci = |card: &mut Card| {
            let console = console();
            let mut clock = Clock::at(0);
            let (mut mounted, _) = card.mount(&console, &mut clock);
            mounted.insert(&gci.entry, &gci.data).unwrap();
        };

        // Case 1: `backups` is a regular file so `try_acquire_import_lock` fails with a
        // non-WouldBlock I/O error; `Kept::update` must still persist the save instead of
        // deferring forever.
        let dir = std::env::temp_dir().join(format!(
            "melee-hd-kept-unlocked-fallback-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (img0, mut kept) = Kept::open(&dir);
        let mut card = Card::from_image(img0).unwrap();
        insert_gci(&mut card);
        // Block `backups` creation with a regular file.
        std::fs::write(backups(&dir), b"not a directory").unwrap();
        let written = kept.update(card.image());
        assert_eq!(written, vec![SAVE_FILE.to_owned()]);
        assert!(dir.join(SAVE_FILE).is_file());
        let _ = std::fs::remove_dir_all(&dir);

        // Case 2: Another process updates `SAVE_FILE` on disk while `Kept` is open; the next
        // `Kept::update` preserves the external copy under `backups/*.external-*.bak`.
        let dir2 = std::env::temp_dir().join(format!(
            "melee-hd-kept-external-conflict-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir2);
        std::fs::create_dir_all(&dir2).unwrap();
        let (img1, mut kept2) = Kept::open(&dir2);
        let external_bytes = b"EXTERNAL_NEWER_SAVE_COPY".to_vec();
        std::fs::write(dir2.join(SAVE_FILE), &external_bytes).unwrap();
        let mut card2 = Card::from_image(img1).unwrap();
        insert_gci(&mut card2);
        let written2 = kept2.update(card2.image());
        assert_eq!(written2, vec![SAVE_FILE.to_owned()]);
        let archived: Vec<_> = std::fs::read_dir(backups(&dir2))
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".external-"))
            .collect();
        assert_eq!(archived.len(), 1);
        assert_eq!(std::fs::read(archived[0].path()).unwrap(), external_bytes);
        let _ = std::fs::remove_dir_all(&dir2);

        // Case 3: External change on disk while `backups` is unwritable (blocked by a regular
        // file): must keep the newer external canonical file intact, write our pending bytes once
        // to a sibling `.unsaved-*` recovery file, and not duplicate recovery files across retries.
        let dir3 = std::env::temp_dir().join(format!(
            "melee-hd-kept-external-unwritable-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir3);
        std::fs::create_dir_all(&dir3).unwrap();
        let (img2, mut kept3) = Kept::open(&dir3);
        std::fs::write(dir3.join(SAVE_FILE), &external_bytes).unwrap();
        std::fs::write(backups(&dir3), b"not a directory").unwrap();
        let mut card3 = Card::from_image(img2).unwrap();
        insert_gci(&mut card3);
        assert!(kept3.update(card3.image()).is_empty());
        assert!(kept3.update(card3.image()).is_empty());
        assert_eq!(std::fs::read(dir3.join(SAVE_FILE)).unwrap(), external_bytes);
        let recoveries: Vec<_> = std::fs::read_dir(&dir3)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".unsaved-"))
            .collect();
        assert_eq!(recoveries.len(), 1);
        let _ = std::fs::remove_dir_all(&dir3);

        // Case 4: `flush_on_exit` bypasses tick retry backoff once a transient import lock clears,
        // and falls back to a `.unsaved-*` recovery file if the lock remains held past budget.
        let dir4 =
            std::env::temp_dir().join(format!("melee-hd-kept-exit-flush-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir4);
        std::fs::create_dir_all(&dir4).unwrap();
        let (img4, mut kept4) = Kept::open(&dir4);
        let mut card4 = Card::from_image(img4).unwrap();
        insert_gci(&mut card4);
        let lock = try_acquire_import_lock(&dir4).expect("acquire import lock");
        // Tick update hits `WouldBlock` and arms `RETRY_BACKOFF`.
        assert!(kept4.update_card(&card4).is_empty());
        assert!(kept4.retry_after.is_some());
        // While lock stays held past exit budget, `flush_on_exit` writes a `.unsaved-*` recovery.
        assert!(
            kept4
                .flush_on_exit_with_budget(&card4, Duration::from_millis(40))
                .is_empty()
        );
        let recoveries4: Vec<_> = std::fs::read_dir(&dir4)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".unsaved-"))
            .collect();
        assert_eq!(recoveries4.len(), 1);
        // Once the lock releases, `flush_on_exit` immediately persists the canonical file despite
        // tick backoff.
        drop(lock);
        kept4.retry_after = Some(Instant::now() + RETRY_BACKOFF);
        let flushed = kept4.flush_on_exit_with_budget(&card4, Duration::from_millis(100));
        assert_eq!(flushed, vec![SAVE_FILE.to_owned()]);
        assert!(dir4.join(SAVE_FILE).is_file());
        let _ = std::fs::remove_dir_all(&dir4);

        // Case 5: Boot while another process holds `.import.lock` before publishing `SAVE_FILE`
        // (and releases it within the boot wait budget): `Kept::open` waits for the lock and boots
        // with the newly imported active save instead of starting blank.
        let mut valid_card = Card::blank();
        let valid_console = console();
        let mut valid_clock = Clock::at(100);
        valid_card.format(&valid_console, 100);
        let valid_header = melee::Header {
            comment: [0; 0x40],
            banner: vec![0; melee::BANNER],
            icons: vec![0; melee::ICONS],
        };
        let (r, _) = melee::create(
            &mut valid_card,
            &melee::SaveData::default(),
            &valid_header,
            &valid_console,
            &mut valid_clock,
        );
        assert_eq!(r, 0);
        let valid_gci = files_of(valid_card.image()).remove(SAVE_FILE).unwrap();
        let dir5 = std::env::temp_dir().join(format!(
            "melee-hd-kept-boot-wait-import-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir5);
        std::fs::create_dir_all(&dir5).unwrap();
        let lock5 = try_acquire_import_lock(&dir5).expect("acquire import lock");
        let dir5_bg = dir5.clone();
        let gci_bg = valid_gci.clone();
        let publisher = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            std::fs::write(dir5_bg.join(SAVE_FILE), &gci_bg).unwrap();
            drop(lock5);
        });
        let (img5, kept5) = Kept::open(&dir5);
        publisher.join().unwrap();
        assert!(!kept5.writes_disabled);
        assert_eq!(
            files_of(&img5).get(SAVE_FILE),
            Some(&valid_gci),
            "Kept::open must wait on .import.lock and boot the newly published active save"
        );
        let _ = std::fs::remove_dir_all(&dir5);

        // Case 6: Boot while `.import.lock` remains held past the 500 ms wait budget: starts
        // read-only so once the concurrent import publishes the active save, creating a new save
        // in the contended session never overwrites the active GCI (writes `.unsaved-*` instead).
        let dir6 = std::env::temp_dir().join(format!(
            "melee-hd-kept-boot-timeout-readonly-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir6);
        std::fs::create_dir_all(&dir6).unwrap();
        let lock6 = try_acquire_import_lock(&dir6).expect("acquire import lock");
        let (img6, mut kept6) = Kept::open(&dir6);
        assert!(kept6.writes_disabled);
        let imported_active = b"NEWLY_IMPORTED_ACTIVE_SAVE".to_vec();
        std::fs::write(dir6.join(SAVE_FILE), &imported_active).unwrap();
        drop(lock6);
        let mut card6 = Card::from_image(img6.clone()).unwrap();
        insert_gci(&mut card6);
        assert!(kept6.update(card6.image()).is_empty());
        assert_eq!(
            std::fs::read(dir6.join(SAVE_FILE)).unwrap(),
            imported_active,
            "contended read-only session must never replace the newly imported active save"
        );
        let recoveries6: Vec<_> = std::fs::read_dir(&dir6)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".unsaved-"))
            .collect();
        assert_eq!(recoveries6.len(), 1);
        // Repeated edits in the same read-only session must update that single recovery file in
        // place rather than creating unbounded duplicate `.unsaved-*` files, and a write failure
        // must keep `all_ok = false` so `update_card` / `flush_on_exit` retry later.
        let mut gci_bytes_v2 = gci_bytes.clone();
        gci_bytes_v2[0x40] = 0xA5;
        let gci_v2 = Gci::parse(&gci_bytes_v2).unwrap();
        {
            let mut card6_v2 = Card::from_image(img6.clone()).unwrap();
            let c = console();
            let mut clk = Clock::at(0);
            let (mut mounted, _) = card6_v2.mount(&c, &mut clk);
            mounted.insert(&gci_v2.entry, &gci_v2.data).unwrap();
            assert!(kept6.update_card(&card6_v2).is_empty());
            assert!(kept6.retry_after.is_none());
            let recoveries6_after: Vec<_> = std::fs::read_dir(&dir6)
                .unwrap()
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().contains(".unsaved-"))
                .collect();
            assert_eq!(
                recoveries6_after.len(),
                1,
                "repeated edits in read-only session must reuse one recovery file"
            );
            assert_eq!(
                std::fs::read(recoveries6_after[0].path()).unwrap(),
                files_of(card6_v2.image())[SAVE_FILE]
            );
            // Reverting back to the blank boot card must remove the stale recovery file.
            assert!(kept6.update(&img6).is_empty());
            let recoveries6_reverted: Vec<_> = std::fs::read_dir(&dir6)
                .unwrap()
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().contains(".unsaved-"))
                .collect();
            assert!(
                recoveries6_reverted.is_empty(),
                "reverting to boot state in read-only mode must remove stale .unsaved-* copy"
            );
            // If a prior cleanup failed and queued a retry, writing a fresh recovery copy for
            // the same file must cancel that pending cleanup instead of deleting the new save.
            kept6.recovery_cleanup_attempts.insert(SAVE_FILE.into(), 1);
            kept6.cleanup_retry_after = Some(Instant::now() - Duration::from_secs(1));
            kept6.last_write_gen = None;
            assert!(kept6.update_card(&card6_v2).is_empty());
            assert!(
                !kept6.recovery_cleanup_attempts.contains_key(SAVE_FILE),
                "writing a fresh recovery copy must clear stale cleanup tracking"
            );
            kept6.retry_pending_recovery_cleanups();
            let recoveries6_fresh: Vec<_> = std::fs::read_dir(&dir6)
                .unwrap()
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().contains(".unsaved-"))
                .collect();
            assert_eq!(
                recoveries6_fresh.len(),
                1,
                "stale cleanup retry must not delete a newly written recovery copy"
            );
        }
        // Failed recovery write (missing directory) must report failure (`retry_after.is_some()`).
        let missing_dir = dir6.join("gone");
        kept6.dir = missing_dir.clone();
        kept6.last_write_gen = None;
        kept6.recovery_paths.clear();
        kept6.saved_recovery.clear();
        assert!(kept6.update_card(&card6).is_empty());
        assert!(
            kept6.retry_after.is_some(),
            "failed recovery write in read-only mode must schedule retry instead of dropping edits"
        );
        let _ = std::fs::remove_dir_all(&dir6);
    }
}
