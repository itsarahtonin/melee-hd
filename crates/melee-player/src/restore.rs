//! An NKit image chosen as the disc ([`melee_data::nkit`]): restored once, with the player's yes,
//! to an RVZ in the cache folder (`discs/`, [`crate::pipelines::dir`]), which is then the disc
//! melee-hd plays (milestone 7's design call 16: restoring takes seconds and a check of the whole
//! disc, too long for every start). Nothing is written beside the player's file. The settings keep
//! the NKit file's path, and each start finds its RVZ by the retail disc's CRC32, which the NKit
//! header records and the RVZ was checked against.
//!
//! The question comes first ([`prepare`]); the restoring itself ([`Pending::run`]) runs on a
//! thread of its own while melee-hd's window shows how far it has come, with Cancel
//! ([`crate::progress`]), or, for a match or replay the command line asks for, prints it.

use std::collections::HashSet;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use melee_data::disc::{GAME_ID, REVISION};
use melee_data::nkit::{Header, NKitError, Stage, Step};

/// What the meter says while the restored disc is written.
pub const RESTORING: crate::text::Text = crate::text::Text::NkitRestoring;
/// What the meter says while the RVZ written is read back and checked.
pub const CHECKING: crate::text::Text = crate::text::Text::NkitChecking;

/// The share of a restore's time its writing takes, the rest its check, which the meter's bar
/// gives each so it moves at about one pace: on the PC it was measured on (indicative) the
/// writing of Melee's image took 5.8 to 6.8 s and its check 1.6 to 2.5 s.
pub const WRITING_SHARE: f32 = 0.75;

/// The meter's words and how far a restore has come at `step`, as a fraction of the whole.
pub fn meter(step: Step) -> (crate::text::Text, f32) {
    let part = if step.of == 0 {
        0.0
    } else {
        (step.done as f64 / step.of as f64).clamp(0.0, 1.0) as f32
    };
    match step.stage {
        Stage::Writing => (RESTORING, part * WRITING_SHARE),
        Stage::Checking => (CHECKING, WRITING_SHARE + part * (1.0 - WRITING_SHARE)),
    }
}

/// The question before restoring `file`.
pub fn question(file: &str) -> String {
    crate::text::Text::NkitQuestion.with(&[("file", &file)])
}

/// The words for an NKit image that doesn't restore, `e` being why.
pub fn refusal(e: &dyn std::fmt::Display) -> String {
    format!("it's an NKit image that doesn't restore to Melee NTSC 1.02 ({e}).")
}

/// What the panel says when a restore was cancelled.
pub const CANCELLED: crate::text::Text = crate::text::Text::NkitCancelled;

/// The RVZ an NKit image of the retail disc with CRC32 `crc32` restores to, in `cache`: named by
/// that CRC32, so any NKit image of the same disc finds it.
fn rvz_in(cache: &Path, crc32: u32) -> PathBuf {
    cache
        .join("discs")
        .join(format!("{GAME_ID}-{REVISION}-{crc32:08X}.rvz"))
}

/// Sidecar stamp written next to a verified cached RVZ recording its `(len, mtime, file_id, crc32)`.
fn stamp_for(rvz: &Path) -> PathBuf {
    let mut s = rvz.as_os_str().to_os_string();
    s.push(".ok");
    PathBuf::from(s)
}

type FileIdentity = (u64, u64, u32, melee_slippi::replay::FileId);

/// Derives `(len, mtime_secs, mtime_nanos, file_id)` from a single opened regular file handle so
/// metadata and OS file identity cannot disagree across separate path lookups. Returns `None` if
/// the path is not a regular file or the OS exposes no stable file ID (forcing CRC verification).
fn file_identity(rvz: &Path) -> Option<FileIdentity> {
    let file = crate::recordings::open_regular(rvz).ok()?;
    let meta = file.metadata().ok()?;
    let mtime = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    let fid = melee_slippi::replay::file_id(&file)?;
    Some((meta.len(), mtime.as_secs(), mtime.subsec_nanos(), fid))
}

fn stamp_text((len, secs, nanos, fid): FileIdentity, crc32: u32) -> String {
    format!(
        "v2 {len} {secs} {nanos} {} {crc32:08X}\n",
        fid.encode_token()
    )
}

type VerifiedKey = (PathBuf, u64, u64, u32, melee_slippi::replay::FileId, u32);

fn verified_cache() -> &'static Mutex<HashSet<VerifiedKey>> {
    static CACHE: OnceLock<Mutex<HashSet<VerifiedKey>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashSet::new()))
}

fn write_stamp_for(rvz: &Path, id: FileIdentity, crc32: u32) {
    let (len, secs, nanos, fid) = id;
    let stamp = stamp_text(id, crc32);
    let stamp_path = stamp_for(rvz);
    if let Err(e) = crate::pipelines::write_cache_atomic(&stamp_path, stamp.as_bytes()) {
        eprintln!(
            "restore: couldn't write verification stamp {}: {e}",
            stamp_path.display()
        );
    }
    verified_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert((rvz.to_path_buf(), len, secs, nanos, fid, crc32));
}

fn write_stamp(rvz: &Path, crc32: u32) {
    if let Some(id) = file_identity(rvz) {
        write_stamp_for(rvz, id, crc32);
    }
}

fn stamp_matches(rvz: &Path, crc32: u32) -> bool {
    let Some(id) = file_identity(rvz) else {
        return false;
    };
    let (len, secs, nanos, fid) = id;
    if verified_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(&(rvz.to_path_buf(), len, secs, nanos, fid, crc32))
    {
        return true;
    }
    let expected = stamp_text(id, crc32);
    if crate::recordings::read_regular_capped(&stamp_for(rvz), 4096)
        .ok()
        .is_some_and(|got| got == expected.as_bytes())
    {
        verified_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert((rvz.to_path_buf(), len, secs, nanos, fid, crc32));
        return true;
    }
    false
}

/// Removes a cached restored RVZ and its verification stamp, returning `Ok(())` only if the RVZ
/// was actually removed (or was already absent).
fn try_invalidate(rvz: &Path) -> std::io::Result<()> {
    verified_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|(p, ..)| p != rvz);
    let _ = std::fs::remove_file(stamp_for(rvz));
    match std::fs::remove_file(rvz) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// The RVZ the NKit image at `path` was restored to, if it is one and has been.
fn restored(path: &Path) -> Option<PathBuf> {
    restored_in(&crate::pipelines::dir()?, path)
}

/// Outcome of verifying an existing cached RVZ image.
enum RestoredCheck {
    Valid(PathBuf),
    Cancelled,
    Busy,
    Missing,
    Invalid {
        cleared: bool,
        reason: Option<String>,
    },
}

fn check_rvz_entry(rvz: &Path) -> Result<(), RestoredCheck> {
    match std::fs::metadata(rvz) {
        Ok(m) if m.is_file() => Ok(()),
        Ok(_) => Err(RestoredCheck::Invalid {
            cleared: false,
            reason: Some(format!(
                "its cached restored path at {} is not a regular file.",
                rvz.display()
            )),
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(RestoredCheck::Missing),
        Err(e) => Err(RestoredCheck::Invalid {
            cleared: false,
            reason: Some(format!(
                "couldn't access its cached restored disc image at {} ({e}).",
                rvz.display()
            )),
        }),
    }
}

/// [`restored`] with the cache folder `cache`: verifies that the cached RVZ opens as a disc and
/// matches its verified identity stamp (re-verifying the full CRC32 when the stamp is missing or
/// stale, and removing corrupt cache files only while holding the exclusive output lock and only
/// if the file identity hasn't changed meanwhile).
fn restored_in(cache: &Path, path: &Path) -> Option<PathBuf> {
    match restored_in_with(cache, path, |_| ControlFlow::Continue(())) {
        RestoredCheck::Valid(rvz) => Some(rvz),
        RestoredCheck::Cancelled
        | RestoredCheck::Busy
        | RestoredCheck::Missing
        | RestoredCheck::Invalid { .. } => None,
    }
}

/// Like [`restored_in`], forwarding CRC32 verification progress and cancellation to `progress`
/// and distinguishing cancellation, lock contention, absence, cleared corruption, and uncleared
/// I/O or permission errors.
fn restored_in_with(
    cache: &Path,
    path: &Path,
    mut progress: impl FnMut(Step) -> ControlFlow<()>,
) -> RestoredCheck {
    let header = match Header::of(path) {
        Ok(Some(h)) => h,
        Ok(None) => {
            return RestoredCheck::Invalid {
                cleared: false,
                reason: Some("it is not a recognized NKit image.".to_owned()),
            };
        }
        Err(e) => {
            return RestoredCheck::Invalid {
                cleared: false,
                reason: Some(format!("couldn't read its NKit header ({e}).")),
            };
        }
    };
    let rvz = rvz_in(cache, header.crc32);
    if let Err(status) = check_rvz_entry(&rvz) {
        return status;
    }
    if stamp_matches(&rvz, header.crc32) && melee_data::disc::Disc::open(&rvz).is_ok() {
        return RestoredCheck::Valid(rvz);
    }
    // Hold the same per-output lock as `write_rvz` before verifying, stamping, or invalidating
    // so a concurrent restore's replacement is never unlinked or mis-stamped. Only permit on-disk
    // mutation (`can_mutate = true`) when an exclusive lock handle is actually held (`Ok(Some)`).
    let (_lock, can_mutate) = match melee_data::nkit::try_lock_output(&rvz) {
        Ok(Some(lock)) => (Some(lock), true),
        Ok(None) => (None, false),
        Err(NKitError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {
            return RestoredCheck::Busy;
        }
        Err(_) => (None, false),
    };
    if let Err(status) = check_rvz_entry(&rvz) {
        return status;
    }
    let before = file_identity(&rvz);
    let fail_and_maybe_clear = |is_io: bool, err: String| -> RestoredCheck {
        if is_io {
            return RestoredCheck::Invalid {
                cleared: false,
                reason: Some(format!(
                    "couldn't verify its cached restored disc image ({err})."
                )),
            };
        }
        if !can_mutate {
            return RestoredCheck::Invalid {
                cleared: false,
                reason: Some(format!(
                    "its cached restored disc image at {} failed verification ({err}), and the cache could not be locked to remove it.",
                    rvz.display()
                )),
            };
        }
        if before.is_none() || file_identity(&rvz) != before {
            return RestoredCheck::Invalid {
                cleared: false,
                reason: Some(
                    "its cached restored disc image changed during verification; choose it again to retry."
                        .to_owned(),
                ),
            };
        }
        match try_invalidate(&rvz) {
            Ok(()) => RestoredCheck::Invalid {
                cleared: true,
                reason: None,
            },
            Err(rm_err) => RestoredCheck::Invalid {
                cleared: false,
                reason: Some(format!(
                    "its cached restored disc image at {} failed verification ({err}) and couldn't be removed ({rm_err}).",
                    rvz.display()
                )),
            },
        }
    };
    if let Err(e) = melee_data::disc::Disc::open(&rvz) {
        return fail_and_maybe_clear(e.is_io(), e.to_string());
    }
    if stamp_matches(&rvz, header.crc32) {
        return RestoredCheck::Valid(rvz);
    }
    match melee_data::nkit::verify_file_with(&rvz, header.crc32, &mut progress) {
        Ok(()) => {
            if let Some(id) = before {
                if file_identity(&rvz) != Some(id) {
                    return RestoredCheck::Invalid {
                        cleared: false,
                        reason: Some(
                            "its cached restored disc image changed during verification; choose it again to retry."
                                .to_owned(),
                        ),
                    };
                }
                if can_mutate {
                    write_stamp_for(&rvz, id, header.crc32);
                } else {
                    verified_cache()
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert((rvz.clone(), id.0, id.1, id.2, id.3, header.crc32));
                }
            }
            RestoredCheck::Valid(rvz)
        }
        Err(NKitError::Cancelled) => RestoredCheck::Cancelled,
        Err(e) => fail_and_maybe_clear(e.is_io(), e.to_string()),
    }
}

/// The file to open as the disc at `path`: the RVZ an NKit image was restored to, else `path`.
pub fn playable(path: &str) -> PathBuf {
    restored(Path::new(path)).unwrap_or_else(|| PathBuf::from(path))
}

/// An NKit image the player said yes to restoring (or an unstamped cached RVZ needing background
/// verification before opening), not finished yet.
#[derive(Clone, Debug)]
pub struct Pending {
    nkit: PathBuf,
    out: PathBuf,
    crc32: u32,
    /// When true, `out` already exists in the cache without a matching `.ok` stamp; [`Pending::run`]
    /// verifies it on the background worker under `CHECKING` before falling back to a full restore.
    verify_existing: bool,
}

/// Fast synchronous check for an already-stamped cached RVZ (never performs a full CRC32 scan on
/// the UI thread).
fn restored_stamped_in(cache: &Path, path: &Path) -> Option<PathBuf> {
    let header = Header::of(path).ok().flatten()?;
    let rvz = rvz_in(cache, header.crc32);
    if stamp_matches(&rvz, header.crc32) && melee_data::disc::Disc::open(&rvz).is_ok() {
        Some(rvz)
    } else {
        None
    }
}

/// For the NKit image of Melee at `path` ([`melee_data::disc::DiscError::NKit`]): nothing to do
/// when restored and stamped before, a background verification job when an unstamped cached RVZ
/// already exists, else the question, and on a yes the restore to run ([`Pending::run`]). Why it
/// can't be played (none when the player said no).
pub fn prepare(path: &Path, file: &str) -> Result<Option<Pending>, Option<String>> {
    prepare_for(None, path, file)
}

/// Like [`prepare`], parenting any confirmation dialog to `parent` when an application window is
/// open so fullscreen Windows launches do not lose it behind the window.
pub fn prepare_for(
    parent: Option<&winit::window::Window>,
    path: &Path,
    file: &str,
) -> Result<Option<Pending>, Option<String>> {
    let header = match Header::of(path) {
        Ok(Some(h)) => h,
        Ok(None) => return Ok(None),
        Err(e) => return Err(Some(refusal(&e))),
    };
    let Some(cache) = crate::pipelines::dir() else {
        return Err(Some(refusal(&"melee-hd has no cache folder to keep it in")));
    };
    if restored_stamped_in(&cache, path).is_some() {
        return Ok(None);
    }
    let out = rvz_in(&cache, header.crc32);
    if out.is_file() {
        return Ok(Some(Pending {
            nkit: path.to_path_buf(),
            out,
            crc32: header.crc32,
            verify_existing: true,
        }));
    }
    if !crate::dialogs::confirm_for(
        parent,
        &question(file),
        crate::text::Text::NkitRestore.get(),
    ) {
        return Err(None);
    }
    Ok(Some(Pending {
        nkit: path.to_path_buf(),
        out,
        crc32: header.crc32,
        verify_existing: false,
    }))
}

impl Pending {
    /// Whether this job only verifies an already-cached unstamped RVZ (not a confirmed full restore).
    pub fn is_verify_only(&self) -> bool {
        self.verify_existing
    }

    /// The NKit file's name, for what the dialogs say.
    pub fn file(&self) -> String {
        self.nkit.file_name().map_or_else(
            || self.nkit.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        )
    }

    /// Restores the image (or verifies an unstamped cached RVZ), telling `tell` the meter's
    /// words and how far it has come ([`meter`]), and stopping cleanly (nothing left in the cache)
    /// when `tell` breaks. Why it didn't restore: none when it was cancelled.
    pub fn run(
        &self,
        mut tell: impl FnMut(crate::text::Text, f32) -> ControlFlow<()>,
    ) -> Result<(), Option<String>> {
        if self.verify_existing {
            if tell(CHECKING, 0.0).is_break() {
                return Err(None);
            }
            let check = match self.out.parent().and_then(Path::parent) {
                Some(cache) => restored_in_with(cache, &self.nkit, |step| {
                    let frac = if step.of == 0 {
                        0.0
                    } else {
                        (step.done as f32 / step.of as f32).clamp(0.0, 1.0)
                    };
                    tell(CHECKING, frac)
                }),
                None => RestoredCheck::Invalid {
                    cleared: false,
                    reason: Some(
                        "melee-hd has no cache folder for the restored disc image.".to_owned(),
                    ),
                },
            };
            return match check {
                RestoredCheck::Valid(_) => {
                    if tell(CHECKING, 1.0).is_break() {
                        Err(None)
                    } else {
                        Ok(())
                    }
                }
                RestoredCheck::Cancelled => Err(None),
                RestoredCheck::Busy => Err(Some(
                    "another melee-hd instance is currently checking or restoring its cached disc image."
                        .to_owned(),
                )),
                RestoredCheck::Missing => Err(Some(
                    "its cached restored disc image is no longer present; choose it again to restore it."
                        .to_owned(),
                )),
                RestoredCheck::Invalid { cleared: true, .. } => Err(Some(
                    "its cached restored disc image failed verification and was cleared; choose it again to restore it."
                        .to_owned(),
                )),
                RestoredCheck::Invalid {
                    cleared: false,
                    reason,
                } => Err(Some(reason.unwrap_or_else(|| {
                    "its cached restored disc image could not be verified.".to_owned()
                }))),
            };
        }
        eprintln!("{RESTORING}");
        let start = std::time::Instant::now();
        let result = std::fs::create_dir_all(self.out.parent().expect("discs/"))
            .map_err(NKitError::Io)
            .and_then(|()| {
                melee_data::nkit::restore_expected_locked(
                    &self.nkit,
                    self.crc32,
                    &self.out,
                    |step| {
                        let (what, fraction) = meter(step);
                        tell(what, fraction)
                    },
                )
            });
        match result {
            Ok(lock) => {
                if lock.is_some() {
                    write_stamp(&self.out, self.crc32);
                } else if let Some((len, secs, nanos, fid)) = file_identity(&self.out) {
                    verified_cache()
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert((self.out.clone(), len, secs, nanos, fid, self.crc32));
                }
                drop(lock);
                eprintln!(
                    "restored {} to {} in {:.1} s",
                    self.nkit.display(),
                    self.out.display(),
                    start.elapsed().as_secs_f64()
                );
                Ok(())
            }
            Err(e) => {
                eprintln!("{}: {e}", self.nkit.display());
                Err(match e {
                    NKitError::Cancelled => None,
                    e if e.is_io() => Some(format!(
                        "couldn't restore {} to {} ({e}).",
                        self.file(),
                        self.out.display()
                    )),
                    e => Some(refusal(&e)),
                })
            }
        }
    }

    /// [`Pending::run`] with its progress printed every tenth of the way: for a match or replay
    /// the command line asks for, which has no window yet.
    pub fn run_printed(&self) -> Result<(), Option<String>> {
        let mut said = (CHECKING, -1);
        self.run(|what, fraction| {
            let tenth = (fraction * 10.0) as i32;
            if (what, tenth) != said {
                said = (what, tenth);
                eprintln!("{what} {}%", tenth * 10);
            }
            ControlFlow::Continue(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rvz_is_named_by_the_discs_crc() {
        assert_eq!(
            rvz_in(Path::new("C"), 0x0123_ABCD),
            Path::new("C").join("discs").join("GALE01-2-0123ABCD.rvz")
        );
    }

    /// An NKit image finds the RVZ restored for its disc's CRC32 once there is one; a disc
    /// image that isn't NKit, or one of another disc, finds none.
    #[test]
    fn an_nkit_image_finds_its_rvz() {
        let dir = std::env::temp_dir().join(format!("melee-hd-restore-{}", std::process::id()));
        let cache = dir.join("cache");
        std::fs::create_dir_all(cache.join("discs")).unwrap();
        // A disc header of the GameCube's, with an NKit header for the CRC32 0x0123ABCD.
        let mut image = vec![0u8; 0x8000];
        image[..6].copy_from_slice(b"GALE01");
        image[7] = 2;
        image[0x1C..0x20].copy_from_slice(&0xC233_9F3Du32.to_be_bytes());
        let plain = dir.join("plain.iso");
        std::fs::write(&plain, &image).unwrap();
        image[0x200..0x208].copy_from_slice(b"NKIT v01");
        image[0x208..0x20C].copy_from_slice(&0x0123_ABCDu32.to_be_bytes());
        let nkit = dir.join("image.nkit.iso");
        std::fs::write(&nkit, &image).unwrap();
        let other = dir.join("other.nkit.iso");
        image[0x208] = 0x99;
        std::fs::write(&other, &image).unwrap();

        let found = (
            restored_in(&cache, &nkit),
            restored_in(&cache, &plain),
            restored_in(&cache, &other),
        );
        let rvz = cache.join("discs").join("GALE01-2-0123ABCD.rvz");
        // A broken/empty cached file must not suppress NKit recovery (and gets removed).
        std::fs::write(&rvz, b"").unwrap();
        assert_eq!(restored_in(&cache, &nkit), None);
        assert!(!rvz.exists());
        // A readable header whose body does NOT match the recorded CRC32 (no valid stamp) must
        // also be rejected and removed so NKit recovery isn't blocked forever.
        std::fs::copy(&plain, &rvz).unwrap();
        assert_eq!(restored_in(&cache, &nkit), None);
        assert!(!rvz.exists());
        // Once a readable Melee NTSC 1.02 image has a matching verified stamp, it is reused.
        std::fs::copy(&plain, &rvz).unwrap();
        write_stamp(&rvz, 0x0123_ABCD);
        let then = (
            restored_in(&cache, &nkit),
            restored_in(&cache, &plain),
            restored_in(&cache, &other),
        );
        // Modifying the cached file invalidates its stamp and fails CRC re-verification.
        let mut tampered = std::fs::read(&rvz).unwrap();
        tampered[0x1000] ^= 0xFF;
        std::fs::write(&rvz, &tampered).unwrap();
        // Bump size so mtime granularity on fast filesystems cannot mask the mutation.
        std::fs::OpenOptions::new().append(true).open(&rvz).unwrap();
        let mut larger = tampered;
        larger.extend_from_slice(&[0u8; 32]);
        std::fs::write(&rvz, &larger).unwrap();
        assert_eq!(restored_in(&cache, &nkit), None);
        assert!(!rvz.exists() && !stamp_for(&rvz).exists());
        // Replacing a stamped RVZ with a different Melee-header image that preserves the exact
        // same byte length and mtime must still miss both the in-memory cache and the `.ok`
        // sidecar (different OS FileId), trigger CRC verification, and clear the replacement.
        std::fs::copy(&plain, &rvz).unwrap();
        let orig_mtime = std::fs::metadata(&rvz).unwrap().modified().unwrap();
        write_stamp(&rvz, 0x0123_ABCD);
        let replacement = dir.join("replacement.rvz");
        let mut alt = std::fs::read(&plain).unwrap();
        alt[0x1000] ^= 0x55;
        std::fs::write(&replacement, &alt).unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&replacement)
            .unwrap()
            .set_modified(orig_mtime)
            .unwrap();
        std::fs::rename(&replacement, &rvz).unwrap();
        assert_eq!(
            restored_in(&cache, &nkit),
            None,
            "same-size/same-mtime replacement must not bypass CRC verification via .ok sidecar"
        );
        assert!(!rvz.exists() && !stamp_for(&rvz).exists());

        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(found, (None, None, None));
        assert_eq!(then, (Some(rvz), None, None));
    }

    #[test]
    fn a_refusal_says_why() {
        assert_eq!(
            crate::settings::capitalized(&refusal(&"it's cut short")),
            "It's an NKit image that doesn't restore to Melee NTSC 1.02 (it's cut short)."
        );
    }

    /// The meter's bar goes from empty to full once over the writing and then the check, never
    /// back, each stage named.
    #[test]
    fn the_meter_fills_once_over_both_stages() {
        let step = |stage, done| Step {
            stage,
            done,
            of: 100,
        };
        let steps = (0..=100)
            .map(|d| step(Stage::Writing, d))
            .chain((0..=100).map(|d| step(Stage::Checking, d)));
        let mut last = 0.0;
        for s in steps {
            let (what, f) = meter(s);
            assert!(f >= last, "{s:?}: {f} after {last}");
            assert_eq!(
                what,
                match s.stage {
                    Stage::Writing => RESTORING,
                    Stage::Checking => CHECKING,
                }
            );
            last = f;
        }
        assert_eq!(meter(step(Stage::Writing, 0)).1, 0.0);
        assert_eq!(last, 1.0);
        assert!(meter(step(Stage::Writing, 100)).1 > 0.5);
        // A stage that can't tell its length counts as not begun.
        let none = Step {
            stage: Stage::Checking,
            done: 5,
            of: 0,
        };
        assert_eq!(meter(none).1, WRITING_SHARE);
    }

    /// A restore cancelled at once, or partway through its writing or its check, stops soon
    /// with nothing left in the cache, and says so as a cancel, not a refusal; an image that
    /// isn't there is refused with why. With `SSBM_NKIT`, the NKit image of Melee
    /// (`crates/melee-data/tests/nkit.rs`); without it, only the refusal is checked.
    #[test]
    fn a_cancelled_restore_is_no_refusal() {
        let dir = std::env::temp_dir().join(format!("melee-hd-cancel-{}", std::process::id()));
        let discs = dir.join("cache").join("discs");
        let missing = Pending {
            nkit: dir.join("missing.nkit.iso"),
            out: discs.join("x.rvz"),
            crc32: 0,
            verify_existing: false,
        }
        .run(|_, _| ControlFlow::Continue(()));
        assert!(matches!(missing, Err(Some(_))), "{missing:?}");

        // A `verify_existing` job cancelled at 0% returns `Err(None)` without touching disk or
        // falling through into an unconfirmed restore; when verification fails on an invalid
        // cached RVZ it returns `Err(Some(_))` instead of silently launching a restore.
        let verify_cancel = Pending {
            nkit: dir.join("missing.nkit.iso"),
            out: discs.join("x.rvz"),
            crc32: 0,
            verify_existing: true,
        }
        .run(|_, _| ControlFlow::Break(()));
        assert_eq!(verify_cancel, Err(None));
        let verify_invalid = Pending {
            nkit: dir.join("missing.nkit.iso"),
            out: discs.join("x.rvz"),
            crc32: 0,
            verify_existing: true,
        }
        .run(|_, _| ControlFlow::Continue(()));
        assert!(
            matches!(verify_invalid, Err(Some(ref msg)) if msg.contains("NKit header") && !msg.contains("was cleared")),
            "{verify_invalid:?}"
        );
        let Ok(nkit) = std::env::var("SSBM_NKIT") else {
            eprintln!("no SSBM_NKIT (an NKit image of Melee): only the refusal checked");
            return;
        };
        let pending = Pending {
            nkit: PathBuf::from(nkit),
            out: discs.join("GALE01-2-test.rvz"),
            crc32: 0,
            verify_existing: false,
        };
        let soon = std::time::Duration::from_secs(1);
        for (stage, at) in [(RESTORING, 0.0), (RESTORING, 0.3), (CHECKING, 0.9)] {
            // How soon it stops is a wall-clock claim, which a busy machine can stall: the best
            // of three tries counts, each try's cancel checked in full.
            let mut best = std::time::Duration::MAX;
            for _ in 0..3 {
                let start = std::time::Instant::now();
                let mut asked = None;
                let r = pending.run(|what, f| {
                    if what == stage && f >= at {
                        asked.get_or_insert_with(std::time::Instant::now);
                        ControlFlow::Break(())
                    } else {
                        ControlFlow::Continue(())
                    }
                });
                let stopped = asked.map(|t| t.elapsed());
                let left: Vec<_> = std::fs::read_dir(&discs)
                    .map(|d| d.flatten().map(|e| e.file_name()).collect())
                    .unwrap_or_default();
                let _ = std::fs::remove_dir_all(&dir);
                assert_eq!(r, Err(None), "{stage} at {at}");
                assert!(left.is_empty(), "{stage} at {at}: left behind: {left:?}");
                let stopped = stopped.expect("the cancel was asked");
                eprintln!(
                    "cancelled {stage} at {at}: stopped {:.0} ms after the ask, {:.1} s in",
                    stopped.as_secs_f64() * 1000.0,
                    start.elapsed().as_secs_f64()
                );
                best = best.min(stopped);
                if best < soon {
                    break;
                }
            }
            assert!(
                best < soon,
                "{stage} at {at}: stopped {best:?} after the ask at best"
            );
        }
    }
}
