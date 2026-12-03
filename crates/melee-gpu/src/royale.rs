// SPDX-License-Identifier: GPL-3.0-or-later

//! The Screen filter's CRT (royale): slang-shaders' crt-royale preset, built into melee-hd and
//! drawn through librashader as any preset is ([`crate::preset`]).
//!
//! The files are `crt/crt-royale.slangp` and every file it pulls in (its 12 passes, their
//! includes and its 6 mask images) from [slang-shaders](https://github.com/libretro/slang-shaders)
//! at commit 02bf134555c4595bd6b69be89feaff923da83754, kept in `crates/melee-gpu/slang-shaders/`
//! at their upstream paths, byte for byte ([`FILES`] holds each one's git blob id there), with
//! crt-royale's `LICENSE.TXT`. crt-royale is by TroggleMonkey (2014), ported to slang by hunterk,
//! with changes by Hyllian, BearOso, Bennett Rennier and Stuart Carnie; its passes are
//! GPL-2.0-or-later (one function credits cgwg's GPL-2.0-or-later crt-geom), used here under
//! GPL-3.0, and the blur and `include/` headers TroggleMonkey's MIT. The one file that isn't
//! slang-shaders' is `include/compat_macros.inc`: melee-hd's own, in place of slang-shaders'
//! include of that name, which states no license (THIRD_PARTY.md).
//!
//! librashader loads a preset from files, so the files are written into a folder of the
//! caller's (the player's cache) before it loads ([`unpack`]).

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// The slang-shaders commit the files are from.
pub const COMMIT: &str = "02bf134555c4595bd6b69be89feaff923da83754";

/// The preset, by its path among [`FILES`].
pub const PRESET: &str = "crt/crt-royale.slangp";

/// The folder [`unpack`] writes the files into, in the folder it's given.
const FOLDER: &str = "crt-royale-02bf1345";

macro_rules! files {
    ($(($path:literal, $blob:expr)),* $(,)?) => {
        &[$((
            $path,
            include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/slang-shaders/", $path)),
            $blob,
        )),*]
    };
}

/// Each file by its path, its bytes, and its git blob id at [`COMMIT`] (none for melee-hd's own).
pub const FILES: &[(&str, &[u8], Option<&str>)] = files![
    (
        "blurs/shaders/royale/blur9fast-horizontal.slang",
        Some("80b6c02f28dc6b8e1607834ae014e12e606a9661")
    ),
    (
        "blurs/shaders/royale/blur9fast-vertical.slang",
        Some("9adb738bf0d602f3765770520d0933c8c060c289")
    ),
    (
        "blurs/shaders/royale/vertex-shader-blur-fast-horizontal.h",
        Some("26bb927e363fb24005cf61c3a11bf77aaabca4f6")
    ),
    (
        "blurs/shaders/royale/vertex-shader-blur-fast-vertical.h",
        Some("297d2a806ac3b4b213429be871819f2f812043a8")
    ),
    (
        "crt/crt-royale.slangp",
        Some("15a30dfc11037e091922466e52136f7867cde821")
    ),
    (
        "crt/shaders/crt-royale/LICENSE.TXT",
        Some("d8cf7d463e2a4f064a157fa994bb394d3623b9cc")
    ),
    (
        "crt/shaders/crt-royale/TileableLinearApertureGrille15Wide8And5d5Spacing.png",
        Some("8e2d58ef5eb6d8781e7fe3f90e194290446f9d51")
    ),
    (
        "crt/shaders/crt-royale/TileableLinearApertureGrille15Wide8And5d5SpacingResizeTo64.png",
        Some("a92bc54aff6b1b0d8bf1f06b16afa9c2363b6c14")
    ),
    (
        "crt/shaders/crt-royale/TileableLinearShadowMaskEDP.png",
        Some("0c938e740bdffa13c4db0db30e5925e5ee982fde")
    ),
    (
        "crt/shaders/crt-royale/TileableLinearShadowMaskEDPResizeTo64.png",
        Some("8ac37b6367a98b081fd3ca27fdd54d0fa08155dc")
    ),
    (
        "crt/shaders/crt-royale/TileableLinearSlotMaskTall15Wide9And4d5Horizontal9d14VerticalSpacing.png",
        Some("c04c8b8cdaa6b4bf673952439a9fc088d21b6d56")
    ),
    (
        "crt/shaders/crt-royale/TileableLinearSlotMaskTall15Wide9And4d5Horizontal9d14VerticalSpacingResizeTo64.png",
        Some("40c8112e7748c8e3919a0004202e260e3e89350f")
    ),
    (
        "crt/shaders/crt-royale/src/bind-shader-params.h",
        Some("58230634a0ecc05f78994de788e3aa03a2cac982")
    ),
    (
        "crt/shaders/crt-royale/src/bloom-functions.h",
        Some("8ce2d0e77feb7f5af8c323f62b30e5af316c91d9")
    ),
    (
        "crt/shaders/crt-royale/src/crt-royale-bloom-approx.h",
        Some("92af7e73d22763f21c4a3b0e96cb2903c22a8306")
    ),
    (
        "crt/shaders/crt-royale/src/crt-royale-bloom-approx.slang",
        Some("ce42e65cae0468305741ac53cd0f6ed5a04403d4")
    ),
    (
        "crt/shaders/crt-royale/src/crt-royale-bloom-horizontal-reconstitute.slang",
        Some("245a66622dd7f2b658a5faf2935083950f08d9c8")
    ),
    (
        "crt/shaders/crt-royale/src/crt-royale-bloom-vertical.slang",
        Some("e8ac8fe8496487fb9b1a8598d2551f97583b0c62")
    ),
    (
        "crt/shaders/crt-royale/src/crt-royale-brightpass.slang",
        Some("49e1a334c8463e017a9ddefc2f3203724942aff6")
    ),
    (
        "crt/shaders/crt-royale/src/crt-royale-first-pass-linearize-crt-gamma-bob-fields.slang",
        Some("957e6a17d4030a918751ef7c406a0057b52a5d9c")
    ),
    (
        "crt/shaders/crt-royale/src/crt-royale-geometry-aa-last-pass.h",
        Some("9487b66830c54d52c989c53a0c246b17a0767eb5")
    ),
    (
        "crt/shaders/crt-royale/src/crt-royale-geometry-aa-last-pass.slang",
        Some("88015a10358a65e291ab1504e8a6e956c9f2efc3")
    ),
    (
        "crt/shaders/crt-royale/src/crt-royale-mask-resize-horizontal.slang",
        Some("201f528ac2f73d46f710021012eddc525e0a1d50")
    ),
    (
        "crt/shaders/crt-royale/src/crt-royale-mask-resize-vertical.slang",
        Some("5b7d25aefc7451eabeb76d67ebeeb81fab6849cb")
    ),
    (
        "crt/shaders/crt-royale/src/crt-royale-scanlines-horizontal-apply-mask.h",
        Some("7101d323c1adfd72516a5329643eda995a184561")
    ),
    (
        "crt/shaders/crt-royale/src/crt-royale-scanlines-horizontal-apply-mask.slang",
        Some("0c2a0b8e7d064cfeddae59e84d9f33de7a4f0e74")
    ),
    (
        "crt/shaders/crt-royale/src/crt-royale-scanlines-vertical-interlacing.slang",
        Some("e7d58d93f2c2faa938df65d2635e024e4a837fef")
    ),
    (
        "crt/shaders/crt-royale/src/derived-settings-and-constants.h",
        Some("1c39a9736b39dd3f0d0220eaef8d7ceae8ec9ca1")
    ),
    (
        "crt/shaders/crt-royale/src/geometry-functions.h",
        Some("9e7bfa0aa2d89d2df9f71aca48767648ee65ead4")
    ),
    (
        "crt/shaders/crt-royale/src/phosphor-mask-resizing.h",
        Some("dc825620ada567c4cb3e812e0d13ea89a7044b2a")
    ),
    (
        "crt/shaders/crt-royale/src/scanline-functions.h",
        Some("a03028cdff52d2dbc54533983b3115f81ea41e43")
    ),
    (
        "crt/shaders/crt-royale/src/tex2Dantialias.h",
        Some("f9b7f0de6b8cec558f65fee7a574b0296d9c2a10")
    ),
    (
        "crt/shaders/crt-royale/src/user-cgp-constants.h",
        Some("25578cbd5ffa56f74d70edc26ff91464a31728fa")
    ),
    (
        "crt/shaders/crt-royale/user-settings.h",
        Some("154a0c3740a269225b85f28dfae31e7c84571785")
    ),
    (
        "include/blur-functions.h",
        Some("517a8ccf7bd5df954351ca55572364b38c333d1e")
    ),
    ("include/compat_macros.inc", None),
    (
        "include/gamma-management.h",
        Some("3d7cb19cb2443fd8dddda0b7aea5834ca6eab76e")
    ),
    (
        "include/quad-pixel-communication.h",
        Some("c8ffca44a083682cdddcd36ed1019bed8ff5f777")
    ),
    (
        "include/special-functions.h",
        Some("6fb38090dc18a3ea0c73b7be162dfa2bc092a905")
    ),
];

/// The preset's path once unpacked into `dir`.
pub fn path_in(dir: &Path) -> PathBuf {
    dir.join(FOLDER).join(PRESET)
}

/// Per-call sequence number so concurrent threads in one process never share a `.part` path.
static PART_SEQ: AtomicU64 = AtomicU64::new(0);

/// Removes an uncommitted temporary `.part` file when dropped unless disarmed after rename.
struct PartGuard(Option<PathBuf>);

impl PartGuard {
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for PartGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Writes the files into a folder of their own in `dir`, where one isn't there with these bytes
/// already (each written whole under a unique temporary name and then renamed, so concurrent
/// callers never race on the same temp file or read one half written), and gives the preset's
/// path.
pub fn unpack(dir: &Path) -> std::io::Result<PathBuf> {
    let root = dir.join(FOLDER);
    let pid = std::process::id();
    for (path, bytes, _) in FILES {
        let to = root.join(path);
        if std::fs::read(&to).is_ok_and(|b| b == *bytes) {
            continue;
        }
        std::fs::create_dir_all(to.parent().expect("a file in a folder"))?;
        let (mut file, part) = loop {
            let seq = PART_SEQ.fetch_add(1, Ordering::Relaxed);
            let mut os = to.clone().into_os_string();
            os.push(format!(".{pid}.{seq}.part"));
            let candidate = PathBuf::from(os);
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)
            {
                Ok(file) => break (file, candidate),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        };
        let mut guard = PartGuard(Some(part.clone()));
        file.write_all(bytes)?;
        file.flush()?;
        drop(file);
        let mut renamed = false;
        let mut last_err = None;
        for attempt in 0..5 {
            match std::fs::rename(&part, &to) {
                Ok(()) => {
                    guard.disarm();
                    renamed = true;
                    break;
                }
                Err(e) => {
                    if std::fs::read(&to).is_ok_and(|b| b == *bytes) {
                        renamed = true;
                        break;
                    }
                    last_err = Some(e);
                    if attempt < 4 {
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                }
            }
        }
        if !renamed && !std::fs::read(&to).is_ok_and(|b| b == *bytes) {
            return Err(last_err.expect("rename failed"));
        }
    }
    Ok(path_in(dir))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The files' folder in the repository.
    fn tree() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("slang-shaders")
    }

    fn walk(dir: &Path, from: &Path, found: &mut Vec<String>) {
        for e in std::fs::read_dir(dir).expect("the folder") {
            let p = e.expect("an entry").path();
            if p.is_dir() {
                walk(&p, from, found);
            } else {
                let rel = p.strip_prefix(from).expect("under it");
                found.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }

    /// Every file in the folder is built in, and nothing else is.
    #[test]
    fn every_file_in_the_folder_is_built_in() {
        let mut found = Vec::new();
        walk(&tree(), &tree(), &mut found);
        found.sort();
        let mut listed: Vec<String> = FILES.iter().map(|(p, ..)| p.to_string()).collect();
        listed.sort();
        assert_eq!(found, listed);
    }

    /// slang-shaders' files are byte for byte theirs at [`COMMIT`]: each one's git blob id is
    /// the one upstream's tree has; only melee-hd's own file has none.
    #[test]
    fn upstream_files_are_unchanged() {
        use sha1::{Digest, Sha1};
        for (path, bytes, blob) in FILES {
            let Some(blob) = blob else {
                assert_eq!(
                    *path, "include/compat_macros.inc",
                    "only melee-hd's own file"
                );
                continue;
            };
            let mut h = Sha1::new();
            h.update(format!("blob {}\0", bytes.len()));
            h.update(bytes);
            let id: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
            assert_eq!(id, *blob, "{path} differs from slang-shaders' at {COMMIT}");
        }
    }

    /// The files the preset names (its passes and images) and those their `#include`s name,
    /// followed from the preset, are all built in.
    #[test]
    fn everything_the_preset_pulls_in_is_built_in() {
        let has = |p: &str| FILES.iter().any(|(f, ..)| *f == p);
        let bytes = |p: &str| FILES.iter().find(|(f, ..)| *f == p).expect("built in").1;
        // `a/b/../c` as `a/c`.
        let join = |from: &str, rel: &str| {
            let mut parts: Vec<&str> = from.split('/').collect();
            parts.pop();
            for part in rel.split('/') {
                match part {
                    ".." => {
                        parts.pop();
                    }
                    "." => {}
                    p => parts.push(p),
                }
            }
            parts.join("/")
        };
        let preset = std::str::from_utf8(bytes(PRESET)).expect("text");
        let mut todo = Vec::new();
        let mut images = 0;
        for line in preset.lines() {
            let line = line.split('#').next().expect("a line");
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let (key, value) = (key.trim(), value.trim().trim_matches('"'));
            let pass = key
                .strip_prefix("shader")
                .is_some_and(|n| n.parse::<u32>().is_ok());
            if pass || value.ends_with(".png") {
                let path = join(PRESET, value);
                assert!(has(&path), "the preset's {path} isn't built in");
                images += usize::from(!pass);
                if pass {
                    todo.push(path);
                }
            }
        }
        assert_eq!((todo.len(), images), (12, 6), "its passes and images");
        let mut seen = std::collections::HashSet::new();
        while let Some(file) = todo.pop() {
            if !seen.insert(file.clone()) {
                continue;
            }
            let text = String::from_utf8_lossy(bytes(&file)).into_owned();
            for line in text.lines() {
                let line = line.trim_start();
                if let Some(rest) = line.strip_prefix("#include") {
                    let name = rest.trim().trim_matches('"');
                    let path = join(&file, name);
                    assert!(has(&path), "{file}'s include {path} isn't built in");
                    todo.push(path);
                }
            }
        }
        // Everything but the preset, its images and crt-royale's license is pulled in.
        assert_eq!(seen.len(), FILES.len() - 1 - images - 1, "{seen:?}");
    }

    /// Unpacking writes every file as built in, again over a changed or missing one, and gives
    /// the preset's path.
    #[test]
    fn unpacking_writes_the_files() {
        let dir = std::env::temp_dir().join(format!("melee-gpu-royale-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = unpack(&dir).expect("unpacked");
        assert_eq!(path, path_in(&dir));
        assert!(path.ends_with("crt/crt-royale.slangp"));
        let check = || {
            for (p, bytes, _) in FILES {
                let got = std::fs::read(dir.join(FOLDER).join(p)).expect("written");
                assert!(got == *bytes, "{p}");
            }
        };
        check();
        let changed = dir.join(FOLDER).join("include/compat_macros.inc");
        std::fs::write(&changed, b"changed").expect("written");
        std::fs::remove_file(dir.join(FOLDER).join(PRESET)).expect("removed");
        unpack(&dir).expect("unpacked again");
        check();
        std::fs::remove_dir_all(&dir).expect("cleaned up");
    }

    /// Concurrent same-process `unpack` calls into the same folder succeed with zero errors,
    /// intact files, and no leftover `.part` files.
    #[test]
    fn concurrent_unpack_succeeds_without_leftover_parts() {
        let dir = std::env::temp_dir().join(format!(
            "melee-gpu-royale-concurrent-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let threads = 8;
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(threads));
        let handles: Vec<_> = (0..threads)
            .map(|_| {
                let dir = dir.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    unpack(&dir)
                })
            })
            .collect();
        for h in handles {
            let path = h.join().expect("unpack thread").expect("concurrent unpack");
            assert_eq!(path, path_in(&dir));
        }
        let mut found = Vec::new();
        walk(&dir.join(FOLDER), &dir.join(FOLDER), &mut found);
        assert!(
            !found.iter().any(|p| p.ends_with(".part")),
            "leftover .part files after concurrent unpack: {found:?}"
        );
        for (p, bytes, _) in FILES {
            let got = std::fs::read(dir.join(FOLDER).join(p)).expect("written");
            assert!(got == *bytes, "{p}");
        }
        std::fs::remove_dir_all(&dir).expect("cleaned up");
    }
}
