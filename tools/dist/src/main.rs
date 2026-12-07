//! Builds the player to play, the `dist` profile (release with fat LTO), and copies it to the
//! repository's `dist/` folder (`dist-dev/` for the dev channel), where a double-click starts it.
//!
//! ```text
//! cargo run -p dist [-- [-j N] [--channel stable|dev] [--out DIR] [--shortcut] [--shortcut-dir DIR]]
//! cargo run -p dist -- --pgo | --pgo-profile DIR | --pgo-use DIR [...]   a release's builds only
//! cargo run -p dist -- --app | --universal [...]                          macOS: melee-hd.app
//! ```
//!
//! The channel and the commit are stamped into the player (`MELEE_HD_CHANNEL` and
//! `MELEE_HD_COMMIT`, which it reads at compile time): stable (the default) is `dist/`, main after
//! a full verify; dev is `dist-dev/`, the staging branch after a smoke check, with settings and
//! caches of its own. The commit is the short hash, with `-dirty` when tracked files have changes.
//! A dev build goes to `dist-dev/` unless `--out` says otherwise.
//!
//! A copy already there that is still running is moved aside (`melee-hd.old-*`), as Windows
//! lets a running program be renamed but not replaced, and deleted by a later run once it has
//! closed. `--shortcut` makes a shortcut to the copy on the desktop (Windows), or in
//! `--shortcut-dir`.
//!
//! The build remaps the home folder, the repository and the target folder in the source paths
//! rustc embeds (`--remap-path-prefix`, added to the rustflags in effect), and builds the C++
//! dependencies without asserts, whose messages hold their source paths, so the copy carries no
//! user name or local path. It reads the copy's bytes for them, and on Windows fails if there is one.
//!
//! On macOS, `--app` makes the app bundle, `melee-hd.app` ([`app`]), around the build instead of
//! copying the bare executable, and `--universal` builds it for both Apple Silicon and Intel and
//! joins the two into one executable (`lipo`); the release workflow's macOS job uses that.
//!
//! A GitHub release's builds are profile-guided ([`pgo`]): `--pgo` for Windows, and for Linux
//! `--pgo-profile` on a machine with the disc, `--pgo-use` in the release workflow. Every other
//! build, this tool's plain one among them, is not.

mod app;
mod pgo;
mod train;

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

const EXE: &str = std::env::consts::EXE_SUFFIX;

struct Args {
    jobs: Option<String>,
    channel: Channel,
    out: PathBuf,
    shortcut: Option<Option<PathBuf>>,
    /// A release's profile-guided build.
    pgo: Option<pgo::Mode>,
    /// Allows `--pgo` on a dirty working tree (otherwise refused so uncommitted edits don't sneak
    /// into a release build).
    allow_dirty: bool,
    /// Plays the training set on this player, for developers changing it.
    train_with: Option<PathBuf>,
    /// macOS: the app bundle, and whether for both architectures.
    app: bool,
    universal: bool,
}

fn usage() -> &'static str {
    "usage: cargo run -p dist [-- [-j N] [--channel stable|dev] [--out DIR] [--shortcut] [--shortcut-dir DIR] [--pgo [--allow-dirty] | --pgo-profile DIR | --pgo-use DIR] [--app | --universal]]
  --app (macOS): melee-hd.app around the build, signed ad hoc; --universal: the same, for Apple Silicon and Intel in one
  --pgo: a release's build, profile-guided: it plays a training set on the disc (SSBM_DISC) and needs llvm-profdata (rustup component add llvm-tools); requires a clean checkout unless --allow-dirty is given
  --pgo-profile DIR: only the profile, into DIR; --pgo-use DIR: the build with DIR's profile, made from this commit
  --train-with EXE: plays the training set on EXE (any build), its output in target/pgo/train-with"
}

/// The build's channel, which the player names and whose settings it keeps.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Channel {
    Stable,
    Dev,
}

impl Channel {
    fn parse(s: &str) -> Result<Channel, String> {
        match s {
            "stable" => Ok(Channel::Stable),
            "dev" => Ok(Channel::Dev),
            _ => Err(format!("--channel is stable or dev, not {s}")),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Channel::Stable => "stable",
            Channel::Dev => "dev",
        }
    }

    /// The folder its build goes to without `--out`.
    fn out(self) -> &'static str {
        match self {
            Channel::Stable => "dist",
            Channel::Dev => "dist-dev",
        }
    }
}

/// The repository's root, from this tool's place in it.
fn root() -> &'static Path {
    let tool = Path::new(env!("CARGO_MANIFEST_DIR"));
    tool.parent().and_then(Path::parent).expect("tools/dist")
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args {
        jobs: None,
        channel: Channel::Stable,
        out: PathBuf::new(),
        shortcut: None,
        pgo: None,
        allow_dirty: false,
        train_with: None,
        app: false,
        universal: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut value = || it.next().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "-j" | "--jobs" => a.jobs = Some(value()?),
            "--channel" => a.channel = Channel::parse(&value()?)?,
            "--out" => a.out = value()?.into(),
            "--shortcut" => a.shortcut = Some(a.shortcut.flatten()),
            "--shortcut-dir" => a.shortcut = Some(Some(value()?.into())),
            "--pgo" | "--pgo-profile" | "--pgo-use" => {
                if a.pgo.is_some() {
                    return Err("--pgo, --pgo-profile and --pgo-use go alone".into());
                }
                a.pgo = Some(match arg.as_str() {
                    "--pgo" => pgo::Mode::Full,
                    "--pgo-profile" => pgo::Mode::Profile(absolute(value()?.into())?),
                    _ => pgo::Mode::Use(absolute(value()?.into())?),
                });
            }
            "--allow-dirty" => a.allow_dirty = true,
            "--train-with" => a.train_with = Some(absolute(value()?.into())?),
            "--app" => a.app = true,
            "--universal" => (a.app, a.universal) = (true, true),
            "-h" | "--help" => return Err(String::new()),
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if matches!(a.pgo, Some(pgo::Mode::Profile(_)))
        && (!a.out.as_os_str().is_empty() || a.shortcut.is_some())
    {
        return Err(
            "--pgo-profile makes a profile, not a player: --out and --shortcut don't apply".into(),
        );
    }
    if a.app && !cfg!(target_os = "macos") {
        return Err("--app and --universal make a macOS app bundle: run them on a Mac".into());
    }
    if a.app && a.shortcut.is_some() {
        return Err("--shortcut makes a Windows shortcut, not a macOS one".into());
    }
    if a.universal && a.pgo.is_some() {
        return Err("a profile is one architecture's: --universal doesn't go with --pgo".into());
    }
    if a.out.as_os_str().is_empty() {
        a.out = root().join(a.channel.out());
    }
    a.out = absolute(a.out)?;
    Ok(a)
}

fn absolute(p: PathBuf) -> Result<PathBuf, String> {
    std::path::absolute(&p).map_err(|e| format!("{}: {e}", p.display()))
}

/// Runs cargo with `args` in the repository, failing on its failure.
fn cargo(args: &[&str]) -> Result<std::process::Output, String> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    Command::new(&cargo)
        .args(args)
        .current_dir(root())
        .output()
        .map_err(|e| format!("{cargo}: {e}"))
        .and_then(|o| {
            if o.status.success() {
                Ok(o)
            } else {
                let stderr = String::from_utf8_lossy(&o.stderr);
                let tail = stderr.trim();
                if tail.is_empty() {
                    Err(format!("cargo {} failed ({})", args.join(" "), o.status))
                } else {
                    Err(format!(
                        "cargo {} failed ({}): {tail}",
                        args.join(" "),
                        o.status
                    ))
                }
            }
        })
}

/// The commit being built: git's short hash of HEAD, with `-dirty` when tracked files differ
/// from it; `unknown` without git.
fn commit() -> String {
    let git = |args: &[&str]| {
        Command::new("git")
            .args(args)
            .current_dir(root())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
    };
    let Some(hash) = git(&["rev-parse", "--short=8", "HEAD"]).filter(|h| !h.is_empty()) else {
        return "unknown".into();
    };
    match git(&["status", "--porcelain", "--untracked-files=no"]) {
        Some(changes) if changes.is_empty() => hash,
        _ => format!("{hash}-dirty"),
    }
}

/// The workspace's target folder, from `cargo metadata`.
fn target_dir() -> Result<PathBuf, String> {
    let out = cargo(&["metadata", "--format-version", "1", "--no-deps", "--locked"])?;
    json_string(&String::from_utf8_lossy(&out.stdout), "target_directory")
        .map(PathBuf::from)
        .ok_or_else(|| "cargo metadata names no target directory".into())
}

/// The string value of the first `"key":` in a JSON text.
fn json_string(json: &str, key: &str) -> Option<String> {
    let at = json.find(&format!("\"{key}\":\""))? + key.len() + 4;
    let mut s = String::new();
    let mut chars = json[at..].chars();
    loop {
        match chars.next()? {
            '"' => return Some(s),
            '\\' => match chars.next()? {
                'n' => s.push('\n'),
                't' => s.push('\t'),
                'u' => {
                    let hex: String = chars.by_ref().take(4).collect();
                    s.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                }
                c => s.push(c),
            },
            c => s.push(c),
        }
    }
}

/// Exclusive lock file in `out` serializing concurrent `dist` publish/recovery steps, removed on
/// drop so `out` contains only the installed binary when idle.
struct InstallLock {
    file: Option<std::fs::File>,
    path: PathBuf,
}

impl InstallLock {
    fn acquire(out: &Path) -> Result<Self, String> {
        let path = out.join(".dist.lock");
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            loop {
                let file = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(false)
                    .open(&path)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                file.lock()
                    .map_err(|e| format!("locking {}: {e}", path.display()))?;
                let fd_meta = file
                    .metadata()
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                if let Ok(pm) = std::fs::metadata(&path)
                    && pm.dev() == fd_meta.dev()
                    && pm.ino() == fd_meta.ino()
                {
                    return Ok(Self {
                        file: Some(file),
                        path,
                    });
                }
                let _ = file.unlock();
            }
        }
        #[cfg(not(unix))]
        {
            let mut opts = std::fs::OpenOptions::new();
            opts.read(true).write(true).create(true).truncate(false);
            // Omit FILE_SHARE_DELETE on Windows so `Drop`'s `remove_file` cannot POSIX-delete
            // `.dist.lock` while another installer holds an open handle to it.
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                const FILE_SHARE_READ: u32 = 0x1;
                const FILE_SHARE_WRITE: u32 = 0x2;
                opts.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
            }
            let file = opts
                .open(&path)
                .map_err(|e| format!("{}: {e}", path.display()))?;
            file.lock()
                .map_err(|e| format!("locking {}: {e}", path.display()))?;
            Ok(Self {
                file: Some(file),
                path,
            })
        }
    }
}

impl Drop for InstallLock {
    fn drop(&mut self) {
        if let Some(f) = self.file.take() {
            #[cfg(unix)]
            {
                let _ = std::fs::remove_file(&self.path);
                let _ = f.unlock();
                drop(f);
            }
            #[cfg(not(unix))]
            {
                let _ = f.unlock();
                drop(f);
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }
}

/// Copies `built` into a fresh, exclusively created staging file in `out` (preserving file
/// permissions such as Unix `+x`), returning its path.
fn stage_copy(built: &Path, out: &Path) -> Result<PathBuf, String> {
    static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let pid = std::process::id();
    let mut src =
        std::fs::File::open(built).map_err(|e| format!("opening {}: {e}", built.display()))?;
    let perms = src
        .metadata()
        .map_err(|e| format!("stat {}: {e}", built.display()))?
        .permissions();
    for _ in 0..1024 {
        let seq = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let stage = out.join(format!("melee-hd.new-{pid}-{seq}{EXE}"));
        let mut dst = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&stage)
        {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("creating {}: {e}", stage.display())),
        };
        if let Err(e) = std::io::copy(&mut src, &mut dst)
            .and_then(|_| dst.set_permissions(perms.clone()))
            .and_then(|_| dst.sync_all())
        {
            drop(dst);
            let _ = std::fs::remove_file(&stage);
            return Err(format!("copying to {}: {e}", stage.display()));
        }
        return Ok(stage);
    }
    Err(format!(
        "could not allocate a unique staging file in {}",
        out.display()
    ))
}

/// Whether `name` matches the exact staging filename `melee-hd.new-<u32>-<u64>{EXE}` created by
/// [`stage_copy`] (requiring canonical round-trip formatting so zero-padded or out-of-range names
/// are untouched).
fn is_staging_file(name: &str) -> bool {
    let Some(rest) = name
        .strip_prefix("melee-hd.new-")
        .and_then(|s| s.strip_suffix(EXE))
    else {
        return false;
    };
    let Some((pid_s, seq_s)) = rest.split_once('-') else {
        return false;
    };
    let (Ok(pid), Ok(seq)) = (pid_s.parse::<u32>(), seq_s.parse::<u64>()) else {
        return false;
    };
    format!("melee-hd.new-{pid}-{seq}{EXE}") == name
}

/// Whether `name` matches an exact fallback copy filename created by [`install_with`]:
/// `melee-hd.old-<u64>-<u32>{EXE}` (current) or legacy `melee-hd.old-<u64>{EXE}`.
fn is_old_backup_file(name: &str) -> bool {
    let Some(rest) = name
        .strip_prefix("melee-hd.old-")
        .and_then(|s| s.strip_suffix(EXE))
    else {
        return false;
    };
    if let Some((stamp_s, pid_s)) = rest.split_once('-') {
        let (Ok(stamp), Ok(pid)) = (stamp_s.parse::<u64>(), pid_s.parse::<u32>()) else {
            return false;
        };
        format!("melee-hd.old-{stamp}-{pid}{EXE}") == name
    } else if let Ok(stamp) = rest.parse::<u64>() {
        format!("melee-hd.old-{stamp}{EXE}") == name
    } else {
        false
    }
}

/// Whether `a` and `b` refer to the same existing directory (resolving symlinks and relative
/// segments when possible).
fn same_dir(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => a == b,
    }
}

/// Whether `dir` resolves inside one of `base`'s disposable PGO scratch subdirectories
/// (`gen`, `raw`, `train`, `train-with`, `use`) that `pgo::fresh` or cleanup deletes.
fn is_inside_pgo_work_dir(base: &Path, dir: &Path) -> bool {
    let Ok(canon_base) = std::fs::canonicalize(base) else {
        return false;
    };
    let Ok(canon_dir) = std::fs::canonicalize(dir) else {
        return false;
    };
    ["gen", "raw", "train", "train-with", "use"]
        .into_iter()
        .any(|sub| canon_dir.starts_with(canon_base.join(sub)))
}

/// Copies the build to `out`, moving a copy that's still running aside.
fn install(built: &Path, out: &Path) -> Result<PathBuf, String> {
    install_with(built, out, |from, to| std::fs::rename(from, to))
}

fn install_with(
    built: &Path,
    out: &Path,
    mut rename: impl FnMut(&Path, &Path) -> std::io::Result<()>,
) -> Result<PathBuf, String> {
    let shown = |p: &Path| p.display().to_string();
    std::fs::create_dir_all(out).map_err(|e| format!("{}: {e}", shown(out)))?;
    let _lock = InstallLock::acquire(out)?;
    // Sweep only orphaned staging files matching `melee-hd.new-<pid>-<seq>{EXE}` before publishing;
    // retain unrelated files and any `melee-hd.old-*` fallback copies until replacement succeeds.
    if let Ok(entries) = std::fs::read_dir(out) {
        for e in entries.flatten() {
            if e.file_name().to_str().is_some_and(is_staging_file) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    let dest = out.join(format!("melee-hd{EXE}"));
    let new = stage_copy(built, out)?;
    let mut moved_aside: Option<PathBuf> = None;
    if let Err(e) = rename(&new, &dest) {
        if !dest.exists() {
            let _ = std::fs::remove_file(&new);
            return Err(format!("{}: {e}", shown(&dest)));
        }
        // Running, most likely: it can't be replaced, but it can move.
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let aside = out.join(format!("melee-hd.old-{stamp}-{}{EXE}", std::process::id()));
        if let Err(e) = rename(&dest, &aside) {
            let _ = std::fs::remove_file(&new);
            return Err(format!(
                "{} is in use and can't be replaced or moved aside ({e}): close melee-hd and run this again",
                shown(&dest)
            ));
        }
        println!(
            "the copy there was in use (melee-hd running?): moved aside to {}, deleted by the next run once it has closed",
            shown(&aside)
        );
        if let Err(e) = rename(&new, &dest) {
            // Best-effort restore of the previous working executable so a failed install never
            // leaves dist/ without a player binary.
            let _ = rename(&aside, &dest);
            let _ = std::fs::remove_file(&new);
            return Err(format!("{}: {e}", shown(&dest)));
        }
        moved_aside = Some(aside);
    }
    // Now that `dest` is published, clean up any older `melee-hd.old-<secs>-<pid>{EXE}` copies
    // that have closed.
    if let Ok(entries) = std::fs::read_dir(out) {
        for e in entries.flatten() {
            let p = e.path();
            if moved_aside.as_ref() != Some(&p)
                && e.file_name().to_str().is_some_and(is_old_backup_file)
            {
                let _ = std::fs::remove_file(p);
            }
        }
    }
    Ok(dest)
}

/// Makes `melee-hd.lnk` pointing at `exe`, in `dir` or on the desktop: its path.
#[cfg(windows)]
fn shortcut(exe: &Path, dir: Option<&Path>) -> Result<String, String> {
    const SCRIPT: &str = "$ErrorActionPreference = 'Stop'; \
        $dir = if ($env:MELEE_HD_SHORTCUT_DIR) { $env:MELEE_HD_SHORTCUT_DIR } else { [Environment]::GetFolderPath('Desktop') }; \
        $path = Join-Path $dir 'melee-hd.lnk'; \
        $link = (New-Object -ComObject WScript.Shell).CreateShortcut($path); \
        $link.TargetPath = $env:MELEE_HD_EXE; \
        $link.WorkingDirectory = Split-Path $env:MELEE_HD_EXE; \
        $link.Description = 'melee-hd'; \
        $link.Save(); \
        $path";
    let mut cmd = Command::new("powershell");
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT])
        .env("MELEE_HD_EXE", exe)
        .env_remove("MELEE_HD_SHORTCUT_DIR");
    if let Some(dir) = dir {
        cmd.env("MELEE_HD_SHORTCUT_DIR", dir);
    }
    let out = cmd.output().map_err(|e| format!("powershell: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "the shortcut couldn't be made: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

#[cfg(not(windows))]
fn shortcut(_exe: &Path, _dir: Option<&Path>) -> Result<String, String> {
    Err("--shortcut makes a Windows shortcut; on this system, start dist/melee-hd from your desktop's launcher".into())
}

/// rustc flags that keep the build machine's paths out of the program: rustc writes the source
/// path of every panic location into it, dependencies' too, so the home folder (with CARGO_HOME's
/// registry and git checkouts, and rustup's toolchains), the repository and the target folder map
/// to neutral names. The last matching prefix wins, so the narrower ones come later. Cargo's
/// `trim-paths` would do this, but it isn't stable on this toolchain.
fn remap_flags(target: &Path) -> Vec<String> {
    let var = |name: &str| {
        std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let home = var(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    let under_home = |dir: &str| home.as_ref().map(|h| h.join(dir));
    let maps = [
        (home.clone(), "~"),
        (
            var("RUSTUP_HOME").or_else(|| under_home(".rustup")),
            "/rustup",
        ),
        (var("CARGO_HOME").or_else(|| under_home(".cargo")), "/cargo"),
        (Some(root().to_owned()), "/melee-hd"),
        (Some(target.to_owned()), "/target"),
    ];
    maps.into_iter()
        .filter_map(|(from, to)| Some(format!("--remap-path-prefix={}={to}", from?.display())))
        .collect()
}

/// The rustflags in effect (CARGO_ENCODED_RUSTFLAGS, else RUSTFLAGS) with `extra` added, encoded
/// for CARGO_ENCODED_RUSTFLAGS, which takes paths with spaces.
fn encoded_rustflags(extra: &[String]) -> String {
    let mut flags: Vec<String> = match std::env::var("CARGO_ENCODED_RUSTFLAGS") {
        Ok(f) if !f.is_empty() => f.split('\x1f').map(str::to_owned).collect(),
        _ => std::env::var("RUSTFLAGS")
            .unwrap_or_default()
            .split_whitespace()
            .map(str::to_owned)
            .collect(),
    };
    flags.extend_from_slice(extra);
    flags.join("\x1f")
}

/// The C++ flags in effect (CXXFLAGS) with the asserts off. `assert` writes the source path it's
/// in into the program (glslang's headers do, in the RetroArch presets' compiler), which
/// `--remap-path-prefix` doesn't reach.
fn cxxflags() -> String {
    let mut flags = std::env::var("CXXFLAGS").unwrap_or_default();
    if !flags.is_empty() {
        flags.push(' ');
    }
    flags + "-DNDEBUG"
}

/// The folders whose names the program must not hold: the home folder, the repository and the
/// target folder.
fn local_folders(target: &Path) -> Vec<PathBuf> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    home.into_iter()
        .chain([root().to_owned(), target.to_owned()])
        .collect()
}

/// The first of `folders` a program's bytes name, if any: as ASCII or UTF-16 (Windows' wide
/// strings), with either slash, whatever the case. Names too short to be a folder of their own
/// (`/root`) are left out.
fn names_folder<'a>(exe: &[u8], folders: &'a [PathBuf]) -> Option<&'a Path> {
    let bytes = exe.to_ascii_lowercase();
    let holds = |pattern: &[u8]| {
        bytes
            .windows(pattern.len())
            .any(|w| w[0] == pattern[0] && w == pattern)
    };
    folders.iter().map(PathBuf::as_path).find(|folder| {
        let name = folder.display().to_string().to_ascii_lowercase();
        if name.len() < 6 {
            return false;
        }
        [name.replace('/', "\\"), name.replace('\\', "/")]
            .iter()
            .any(|n| {
                let wide: Vec<u8> = n.encode_utf16().flat_map(u16::to_le_bytes).collect();
                holds(n.as_bytes()) || holds(&wide)
            })
    })
}

/// Fails (on Windows) or warns (elsewhere, where a build's machine may be anyone's) if `exe` names a
/// folder of this machine.
fn check_paths(exe: &Path, target: &Path) -> Result<(), String> {
    let bytes = std::fs::read(exe).map_err(|e| format!("{}: {e}", exe.display()))?;
    let folders = local_folders(target);
    let Some(found) = names_folder(&bytes, &folders) else {
        return Ok(());
    };
    let why = format!(
        "{} names {}: a path of this machine's is in the program",
        exe.display(),
        found.display()
    );
    if cfg!(windows) {
        return Err(why);
    }
    eprintln!("warning: {why}");
    Ok(())
}

/// A PGO build's place: its target folder, its `--target` and its profile flag.
struct Pgo<'a> {
    dir: &'a Path,
    host: &'a str,
    flag: String,
}

/// Extracts the `"executable"` path from a Cargo `--message-format=json*` `compiler-artifact`
/// line for the `melee-hd` binary, decoding standard JSON string escapes so paths with backslashes
/// or Unicode work on all platforms. Returns `None` for non-artifact lines, other targets, or
/// `"executable":null`.
fn parse_cargo_executable(line: &str) -> Option<String> {
    if !line.contains("\"reason\":\"compiler-artifact\"") || !line.contains("\"name\":\"melee-hd\"")
    {
        return None;
    }
    let key = "\"executable\":";
    let start = line.find(key)? + key.len();
    let rest = line[start..].trim_start();
    let rest = rest.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return (!out.is_empty()).then_some(out),
            '\\' => match chars.next()? {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                '/' => out.push('/'),
                'b' => out.push('\u{0008}'),
                'f' => out.push('\u{000C}'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'u' => {
                    let hex: String = [chars.next()?, chars.next()?, chars.next()?, chars.next()?]
                        .into_iter()
                        .collect();
                    let code = u32::from_str_radix(&hex, 16).ok()?;
                    out.push(char::from_u32(code)?);
                }
                _ => return None,
            },
            _ => out.push(c),
        }
    }
    None
}

/// Builds the player (`dist` profile) with the channel and `commit` stamped and the paths
/// remapped, into `target` (for `triple` if one is named, in its folder there); for an app
/// bundle, for its oldest macOS ([`app::MACOS_MIN`]); or for a PGO build into its own folder, for its `--target`, with its
/// profile flag and `-v`: then the player crate's `-C metadata` is read from cargo's output, and
/// LLVM's warning for a function whose code differs from the profile's (a hash mismatch) fails
/// the build.
fn build(
    a: &Args,
    commit: &str,
    target: &Path,
    pgo: Option<&Pgo>,
    triple: Option<&str>,
) -> Result<Option<String>, String> {
    let mut build = vec![
        "build",
        "--locked",
        "--profile",
        "dist",
        "-p",
        "melee-player",
    ];
    if let Some(j) = &a.jobs {
        build.extend(["-j", j]);
    }
    let dir;
    if let Some(p) = pgo {
        dir = p.dir.display().to_string();
        build.extend(["--target", p.host, "--target-dir", &dir, "-v"]);
    } else if let Some(t) = triple {
        build.extend(["--target", t]);
    }
    println!(
        "cargo {} (channel {}, commit {commit}{})",
        build.join(" "),
        a.channel.name(),
        pgo.map_or(String::new(), |p| format!(", {}", p.flag))
    );
    let mut flags = remap_flags(target);
    flags.extend(pgo.map(|p| p.flag.clone()));
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let mut cmd = Command::new(&cargo);
    cmd.args(&build)
        .current_dir(root())
        .env("MELEE_HD_CHANNEL", a.channel.name())
        .env("MELEE_HD_COMMIT", commit)
        .env("CARGO_ENCODED_RUSTFLAGS", encoded_rustflags(&flags))
        .env("CXXFLAGS", cxxflags())
        .env_remove("RUSTFLAGS");
    if a.app {
        cmd.env("MACOSX_DEPLOYMENT_TARGET", app::MACOS_MIN);
    }
    if pgo.is_none() {
        cmd.arg("--message-format=json-render-diagnostics")
            .stdout(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| format!("{cargo}: {e}"))?;
        let stdout = child.stdout.take().expect("piped");
        let mut executable = None;
        for line in std::io::BufReader::new(stdout).lines() {
            let line = line.map_err(|e| format!("{cargo}: {e}"))?;
            if let Some(exe) = parse_cargo_executable(&line) {
                executable = Some(exe);
            }
        }
        let status = child.wait().map_err(|e| format!("{cargo}: {e}"))?;
        if !status.success() {
            return Err("the build failed".into());
        }
        return executable
            .map(Some)
            .ok_or_else(|| "cargo didn't report the built melee-hd executable".into());
    }
    // cargo -v prints every rustc command line: kept for the metadata, not shown.
    let mut child = cmd
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{cargo}: {e}"))?;
    let mut kept = String::new();
    let mut mismatches = 0;
    let stderr = child.stderr.take().expect("piped");
    for line in std::io::BufReader::new(stderr).lines() {
        let line = pgo::plain(&line.map_err(|e| format!("{cargo}: {e}"))?);
        if pgo::is_mismatch(&line) {
            mismatches += 1;
        }
        let shown = line.trim_start();
        if shown.starts_with("Running `") {
            kept.push_str(&line);
            kept.push('\n');
        } else if !shown.starts_with("Fresh ") {
            eprintln!("{line}");
        }
    }
    let status = child.wait().map_err(|e| format!("{cargo}: {e}"))?;
    if !status.success() {
        return Err("the build failed".into());
    }
    if mismatches > 0 {
        return Err(format!(
            "{mismatches} of LLVM's warnings say a function differs from the profile's (hash mismatch): the profile isn't this build's"
        ));
    }
    pgo::player_metadata(&kept)
        .map(Some)
        .ok_or_else(|| "cargo -v didn't name the player crate's metadata".into())
}

fn run(a: &Args) -> Result<(), String> {
    let target = target_dir()?;
    if let Some(exe) = &a.train_with {
        let disc = pgo::disc(std::env::var_os("SSBM_DISC"))?;
        let work = target.join("pgo").join("train-with");
        pgo::fresh(&work)?;
        let runs = train::runs(root(), &work);
        return train::train(exe, &runs, &work, &work, &disc, false);
    }
    if let Some(mode) = &a.pgo {
        return run_pgo(a, mode, &target);
    }
    let commit = commit();
    if a.universal {
        let mut parts = Vec::new();
        for t in app::UNIVERSAL {
            let built = build(a, &commit, &target, None, Some(t))?
                .ok_or_else(|| "cargo didn't report the built melee-hd executable".to_owned())?;
            parts.push(PathBuf::from(built));
        }
        let joined = target.join("dist").join("melee-hd-universal");
        app::lipo(&parts, &joined)?;
        return finish(a, &joined, &target);
    }
    let built = build(a, &commit, &target, None, None)?
        .ok_or_else(|| "cargo didn't report the built melee-hd executable".to_owned())?;
    finish(a, Path::new(&built), &target)
}

/// Copies the build to `--out`, with the shortcut if asked; or puts the app bundle there.
fn finish(a: &Args, built: &Path, target: &Path) -> Result<(), String> {
    check_paths(built, target)?;
    if a.app {
        let bundle = app::bundle(built, &a.out, env!("CARGO_PKG_VERSION"))?;
        app::seal(&bundle)?;
        println!("{}", bundle.display());
        return Ok(());
    }
    let exe = install(built, &a.out)?;
    println!("{}", exe.display());
    if let Some(dir) = &a.shortcut {
        println!("shortcut: {}", shortcut(&exe, dir.as_deref())?);
    }
    Ok(())
}

/// Temporary writable staged copy of a PGO profile, removed automatically on drop.
struct StagedProfdata {
    path: PathBuf,
}

impl Drop for StagedProfdata {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Streams `src` into a fresh normally-writable file inside `dest_dir` so read-only input
/// permissions/attributes (which `std::fs::copy` preserves) never break subsequent runs.
fn stage_profdata(
    src: &Path,
    dest_dir: &Path,
    profile_name: &str,
) -> Result<StagedProfdata, String> {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    stage_profdata_with_seq(src, dest_dir, profile_name, &SEQ)
}

fn stage_profdata_with_seq(
    src: &Path,
    dest_dir: &Path,
    profile_name: &str,
    seq_counter: &std::sync::atomic::AtomicU64,
) -> Result<StagedProfdata, String> {
    const MAX_ATTEMPTS: usize = 64;
    std::fs::create_dir_all(dest_dir).map_err(|e| format!("{}: {e}", dest_dir.display()))?;
    let pid = std::process::id();
    let mut input =
        std::fs::File::open(src).map_err(|e| format!("staging {}: {e}", src.display()))?;
    let mut output = None;
    let mut staged_path = PathBuf::new();
    let mut last_err = None;
    for _ in 0..MAX_ATTEMPTS {
        let seq = seq_counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let candidate = dest_dir.join(format!("use-{pid}-{seq}-{profile_name}"));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => {
                staged_path = candidate;
                output = Some(file);
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                last_err = Some((candidate, e));
            }
            Err(e) => return Err(format!("staging {}: {e}", candidate.display())),
        }
    }
    let mut output = match output {
        Some(file) => file,
        None => {
            let (candidate, e) = last_err.expect("MAX_ATTEMPTS > 0");
            return Err(format!("staging {}: {e}", candidate.display()));
        }
    };
    let staged = StagedProfdata { path: staged_path };
    std::io::copy(&mut input, &mut output)
        .and_then(|_| output.sync_all())
        .map_err(|e| {
            format!(
                "staging {} -> {}: {e}",
                src.display(),
                staged.path.display()
            )
        })?;
    Ok(staged)
}

/// A release's profile-guided build ([`pgo`]), its builds in `target/pgo`.
fn run_pgo(a: &Args, mode: &pgo::Mode, target: &Path) -> Result<(), String> {
    let pgo::Ready {
        toolchain: tc,
        disc,
        profdata,
    } = pgo::ready(mode, pgo::toolchain, std::env::var_os("SSBM_DISC"))?;
    let (head, dirty) = pgo::head()?;
    if dirty && (*mode != pgo::Mode::Full || !a.allow_dirty) {
        return Err(if *mode == pgo::Mode::Full {
            "a release's --pgo build requires a clean checkout: tracked files have changes (pass --allow-dirty to override)".into()
        } else {
            "a release's profile is made and used from a clean checkout of the release's commit: tracked files have changes".into()
        });
    }
    let commit = commit();
    let base = target.join("pgo");
    std::fs::create_dir_all(&base).map_err(|e| format!("{}: {e}", base.display()))?;
    let lock_path = base.join(".pgo.lock");
    let pgo_lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|e| format!("{}: {e}", lock_path.display()))?;
    pgo_lock.try_lock().map_err(|_| {
        format!(
            "another dist --pgo build is already running in {}",
            base.display()
        )
    })?;
    let exe_in = |dir: &Path| {
        dir.join(&tc.host)
            .join("dist")
            .join(format!("melee-hd{EXE}"))
    };
    let (profile_name, record_name) = pgo::files(&tc.host);
    // Also lock any external `--pgo-profile` / `--pgo-use` directory across publication and use so
    // concurrent builds with different Cargo target directories cannot race on the profile/record
    // pair (exclusive lock for writers, shared lock for readers).
    let (shared_pgo_lock, pgo_dir_locked) = match mode {
        pgo::Mode::Profile(dir) => {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            if is_inside_pgo_work_dir(&base, dir) {
                return Err(format!(
                    "--pgo-profile directory {} is inside dist's disposable work folder under {}",
                    dir.display(),
                    base.display()
                ));
            }
            if same_dir(&base, dir) {
                (None, true)
            } else {
                let path = dir.join(".pgo.lock");
                let f = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(false)
                    .open(&path)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                f.try_lock().map_err(|_| {
                    format!(
                        "another dist --pgo-profile/--pgo-use is active in {}",
                        dir.display()
                    )
                })?;
                (Some(f), true)
            }
        }
        pgo::Mode::Use(dir) => {
            let record_path = dir.join(&record_name);
            let profile_path = dir.join(&profile_name);
            if !record_path.is_file() {
                return Err(format!("no PGO record at {}", record_path.display()));
            }
            if !profile_path.is_file() {
                return Err(format!("no profile at {}", profile_path.display()));
            }
            if is_inside_pgo_work_dir(&base, dir) {
                return Err(format!(
                    "--pgo-use directory {} is inside dist's disposable work folder under {}",
                    dir.display(),
                    base.display()
                ));
            }
            if same_dir(&base, dir) {
                (None, true)
            } else {
                let path = dir.join(".pgo.lock");
                // Open an existing lock read-only first so read-only CI caches or shared mounts still
                // take a shared lock without needing write permission; fall back to creating it when
                // missing, or warn and continue unlocked if the directory itself is read-only.
                let opened = match std::fs::File::open(&path) {
                    Ok(f) => Some(f),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        match std::fs::OpenOptions::new()
                            .read(true)
                            .write(true)
                            .create(true)
                            .truncate(false)
                            .open(&path)
                        {
                            Ok(f) => Some(f),
                            Err(err)
                                if matches!(
                                    err.kind(),
                                    std::io::ErrorKind::PermissionDenied
                                        | std::io::ErrorKind::ReadOnlyFilesystem
                                ) =>
                            {
                                eprintln!(
                                    "dist: warning: {}: {err}; continuing --pgo-use without a shared lock",
                                    path.display()
                                );
                                None
                            }
                            Err(err) => return Err(format!("{}: {err}", path.display())),
                        }
                    }
                    Err(e) => return Err(format!("{}: {e}", path.display())),
                };
                if let Some(f) = opened {
                    f.try_lock_shared().map_err(|_| {
                        format!(
                            "another dist --pgo-profile build is updating {}",
                            dir.display()
                        )
                    })?;
                    (Some(f), true)
                } else {
                    (None, false)
                }
            }
        }
        pgo::Mode::Full => (None, true),
    };
    let (profile, record, _staged_guard) = match mode {
        pgo::Mode::Full | pgo::Mode::Profile(_) => {
            let gen_dir = base.join("gen");
            let raw = base.join("raw");
            let work = base.join("train");
            for d in [&gen_dir, &raw, &work] {
                pgo::fresh(d)?;
            }
            let generate = Pgo {
                dir: &gen_dir,
                host: &tc.host,
                flag: format!("-Cprofile-generate={}", raw.display()),
            };
            let metadata = build(a, &commit, target, Some(&generate), None)?.unwrap_or_default();
            let disc = disc.as_deref().expect("a mode that trains has the disc");
            let runs = train::runs(root(), &work);
            train::train(&exe_in(&gen_dir), &runs, &raw, &work, disc, true)?;
            let out = match mode {
                pgo::Mode::Profile(dir) => dir.clone(),
                _ => base.clone(),
            };
            std::fs::create_dir_all(&out).map_err(|e| format!("{}: {e}", out.display()))?;
            let profile = out.join(&profile_name);
            let profdata = profdata
                .as_deref()
                .expect("a mode that trains has llvm-profdata");
            let profile_tmp = out.join(format!(".{profile_name}.{}.tmp", std::process::id()));
            pgo::merge(profdata, &raw, &profile_tmp)?;
            let sha256 = pgo::sha256_file(&profile_tmp).inspect_err(|_| {
                let _ = std::fs::remove_file(&profile_tmp);
            })?;
            let record = pgo::Record {
                commit: head.clone(),
                rustc: tc.rustc.clone(),
                target: tc.host.clone(),
                metadata,
                sha256: Some(sha256),
            };
            let record_path = out.join(&record_name);
            let record_tmp = out.join(format!(".{record_name}.{}.tmp", std::process::id()));
            std::fs::write(&record_tmp, record.text()).map_err(|e| {
                let _ = std::fs::remove_file(&profile_tmp);
                let _ = std::fs::remove_file(&record_tmp);
                format!("{}: {e}", record_tmp.display())
            })?;
            std::fs::rename(&profile_tmp, &profile).map_err(|e| {
                let _ = std::fs::remove_file(&profile_tmp);
                let _ = std::fs::remove_file(&record_tmp);
                format!("{}: {e}", profile.display())
            })?;
            std::fs::rename(&record_tmp, &record_path).map_err(|e| {
                let _ = std::fs::remove_file(&record_tmp);
                format!("{}: {e}", record_path.display())
            })?;
            // The instrumented build is done with (the training's logs stay in target/pgo/train).
            let _ = std::fs::remove_dir_all(&gen_dir);
            if let pgo::Mode::Profile(_) = mode {
                drop(shared_pgo_lock);
                println!("{}\n{}", profile.display(), record_path.display());
                return Ok(());
            }
            (profile, record, None)
        }
        pgo::Mode::Use(dir) => {
            let record_path = dir.join(&record_name);
            let text = std::fs::read_to_string(&record_path)
                .map_err(|e| format!("{}: {e}", record_path.display()))?;
            let record = pgo::Record::parse(&text)?;
            let src_profile = dir.join(&profile_name);
            if !src_profile.is_file() {
                return Err(format!("no profile at {}", src_profile.display()));
            }
            // In unlocked fallback mode (read-only directory where `.pgo.lock` could not be
            // created), stream a private writable copy under `target/pgo/` before verifying its
            // digest so a concurrent producer cannot replace the profile underneath rustc
            // invocations and read-only source attributes never break subsequent runs.
            let (profile, staged_guard) = if !pgo_dir_locked {
                let staged = stage_profdata(&src_profile, &base, &profile_name)?;
                (staged.path.clone(), Some(staged))
            } else {
                (src_profile, None)
            };
            let sha256 = record
                .sha256
                .as_ref()
                .map(|_| pgo::sha256_file(&profile))
                .transpose()?;
            // All but the crate's metadata can be checked before building.
            let early = pgo::Record {
                commit: head.clone(),
                rustc: tc.rustc.clone(),
                target: tc.host.clone(),
                metadata: record.metadata.clone(),
                sha256,
            };
            if let Some(why) = record.mismatch(&early) {
                return Err(why);
            }
            (profile, record, staged_guard)
        }
    };
    let use_dir = base.join("use");
    pgo::fresh(&use_dir)?;
    let with = Pgo {
        dir: &use_dir,
        host: &tc.host,
        flag: format!("-Cprofile-use={}", profile.display()),
    };
    let metadata = build(a, &commit, target, Some(&with), None)?.unwrap_or_default();
    let this = pgo::Record {
        commit: head,
        rustc: tc.rustc,
        target: tc.host.clone(),
        metadata,
        sha256: record.sha256.clone(),
    };
    if let Some(why) = record.mismatch(&this) {
        return Err(why);
    }
    println!("profile-guided by {}", profile.display());
    finish(a, &exe_in(&use_dir), target)
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            if !e.is_empty() {
                eprintln!("{e}");
            }
            eprintln!("{}", usage());
            return ExitCode::from(2);
        }
    };
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_json_string() {
        let json =
            r#"{"packages":[],"target_directory":"C:\\melee-hd\\target \"x\" \u00e9","version":1}"#;
        assert_eq!(
            json_string(json, "target_directory").as_deref(),
            Some("C:\\melee-hd\\target \"x\" \u{e9}")
        );
        assert_eq!(json_string(json, "workspace_root"), None);
    }

    #[test]
    fn takes_the_channel() {
        assert_eq!(Channel::parse("stable"), Ok(Channel::Stable));
        assert_eq!(Channel::parse("dev"), Ok(Channel::Dev));
        assert!(Channel::parse("local").is_err());
        assert_eq!(Channel::Dev.out(), "dist-dev");
        assert_eq!(Channel::Stable.out(), "dist");
    }

    #[test]
    fn stamps_a_commit() {
        let c = commit();
        let hash = c.strip_suffix("-dirty").unwrap_or(&c);
        assert!(
            c == "unknown" || hash.len() >= 8 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
            "{c}"
        );
    }

    #[test]
    fn remaps_the_target_folder_last() {
        let flags = remap_flags(Path::new("T"));
        assert_eq!(flags.last().unwrap(), "--remap-path-prefix=T=/target");
        let repo = format!("--remap-path-prefix={}=/melee-hd", root().display());
        assert!(flags.contains(&repo));
    }

    #[test]
    fn finds_a_folder_in_the_programs_bytes() {
        let folders = [PathBuf::from("D:\\homes\\player"), PathBuf::from("/x")];
        let wide = |s: &str| -> Vec<u8> { s.encode_utf16().flat_map(u16::to_le_bytes).collect() };
        let mut exe = b"..C:/melee-hd/src.rs..".to_vec();
        exe.extend(wide("/x"));
        assert_eq!(names_folder(&exe, &folders), None);
        for named in [
            b"..d:\\Homes\\Player\\.cargo".to_vec(),
            b"..D:/homes/player/.cargo".to_vec(),
            wide("D:\\homes\\player\\.cargo\\glslang"),
            wide("D:/homes/player"),
        ] {
            let mut e = exe.clone();
            e.extend(&named);
            assert_eq!(names_folder(&e, &folders), Some(folders[0].as_path()));
        }
    }

    #[test]
    fn the_asserts_are_off() {
        assert!(cxxflags().ends_with("-DNDEBUG"));
    }

    #[test]
    fn replaces_the_copy_and_clears_old_ones() {
        let dir = std::env::temp_dir().join(format!("melee-hd-dist-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let out = dir.join("dist");
        let built = dir.join("built");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(&built, "new").unwrap();
        let dest = out.join(format!("melee-hd{EXE}"));
        std::fs::write(&dest, "old").unwrap();
        std::fs::write(out.join(format!("melee-hd.old-1{EXE}")), "older").unwrap();
        assert_eq!(install(&built, &out).unwrap(), dest);
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "new");
        let names: Vec<String> = std::fs::read_dir(&out)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec![format!("melee-hd{EXE}")]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn install_propagates_rename_failures_and_cleans_up_temp() {
        let dir = std::env::temp_dir().join(format!("melee-hd-dist-fail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let out = dir.join("dist");
        let built = dir.join("built");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(&built, "new").unwrap();
        let dest = out.join(format!("melee-hd{EXE}"));
        let has_staging = |dir: &Path| {
            std::fs::read_dir(dir).unwrap().any(|e| {
                e.unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("melee-hd.new")
            })
        };

        // Initial rename fails when no destination exists: error is returned and temp file removed.
        let err = install_with(&built, &out, |_, _| {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "blocked",
            ))
        })
        .unwrap_err();
        assert!(err.contains(&dest.display().to_string()), "{err}");
        assert!(err.contains("blocked"), "{err}");
        assert!(!dest.exists());
        assert!(!has_staging(&out));

        // Replacement retry rename fails after moving the existing copy aside: error is returned,
        // temp file is removed, and the previous working executable is restored.
        std::fs::write(&dest, "old").unwrap();
        let mut calls = 0;
        let err = install_with(&built, &out, |from, to| {
            calls += 1;
            match calls {
                1 => Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "in use",
                )),
                2 => std::fs::rename(from, to),
                3 => Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "retry blocked",
                )),
                _ => std::fs::rename(from, to),
            }
        })
        .unwrap_err();
        assert_eq!(calls, 4);
        assert!(err.contains(&dest.display().to_string()), "{err}");
        assert!(err.contains("retry blocked"), "{err}");
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "old");
        assert!(!has_staging(&out));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_cargo_executable_extracts_target_binary_path() {
        let win = r#"{"reason":"compiler-artifact","target":{"name":"melee-hd"},"executable":"C:\\Projects\\melee-hd\\target\\x86_64-pc-windows-msvc\\dist\\melee-hd.exe","fresh":true}"#;
        assert_eq!(
            parse_cargo_executable(win).as_deref(),
            Some(r"C:\Projects\melee-hd\target\x86_64-pc-windows-msvc\dist\melee-hd.exe")
        );
        let lib =
            r#"{"reason":"compiler-artifact","target":{"name":"melee-sim"},"executable":null}"#;
        assert_eq!(parse_cargo_executable(lib), None);
        let other_bin = r#"{"reason":"compiler-artifact","target":{"name":"other-bin"},"executable":"/tmp/other-bin"}"#;
        assert_eq!(parse_cargo_executable(other_bin), None);
        let msg = r#"{"reason":"build-finished","success":true}"#;
        assert_eq!(parse_cargo_executable(msg), None);
    }

    #[test]
    fn stage_profdata_handles_consecutive_readonly_inputs_and_cleans_up() {
        let dir = std::env::temp_dir().join(format!("melee-hd-stage-pgo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let src_dir = dir.join("ro");
        let dst_dir = dir.join("stage");
        std::fs::create_dir_all(&src_dir).unwrap();
        let src = src_dir.join("pgo.profdata");
        std::fs::write(&src, b"profile-bytes-v1").unwrap();
        let mut perms = std::fs::metadata(&src).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&src, perms).unwrap();

        let s1 = stage_profdata(&src, &dst_dir, "pgo.profdata").unwrap();
        assert_eq!(std::fs::read(&s1.path).unwrap(), b"profile-bytes-v1");
        assert!(
            !std::fs::metadata(&s1.path)
                .unwrap()
                .permissions()
                .readonly()
        );
        let p1 = s1.path.clone();
        drop(s1);
        assert!(!p1.exists(), "staged file must be cleaned up on drop");

        let s2 = stage_profdata(&src, &dst_dir, "pgo.profdata").unwrap();
        assert_eq!(std::fs::read(&s2.path).unwrap(), b"profile-bytes-v1");
        let p2 = s2.path.clone();
        drop(s2);
        assert!(!p2.exists());

        // Restore writability before cleaning up temp directory on Windows.
        let mut wperms = std::fs::metadata(&src).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        wperms.set_readonly(false);
        let _ = std::fs::set_permissions(&src, wperms);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stage_profdata_skips_preexisting_collision_and_keeps_it_intact() {
        let dir = std::env::temp_dir().join(format!(
            "melee-hd-stage-pgo-collision-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let src = dir.join("pgo.profdata");
        let dst_dir = dir.join("stage");
        std::fs::create_dir_all(&dst_dir).unwrap();
        std::fs::write(&src, b"fresh-profile").unwrap();

        let pid = std::process::id();
        let colliding = dst_dir.join(format!("use-{pid}-0-pgo.profdata"));
        std::fs::write(&colliding, b"crash-left-profile").unwrap();

        let seq = std::sync::atomic::AtomicU64::new(0);
        let staged = stage_profdata_with_seq(&src, &dst_dir, "pgo.profdata", &seq).unwrap();
        assert_ne!(staged.path, colliding);
        assert_eq!(std::fs::read(&staged.path).unwrap(), b"fresh-profile");
        let staged_path = staged.path.clone();
        drop(staged);

        assert!(!staged_path.exists());
        assert_eq!(std::fs::read(&colliding).unwrap(), b"crash-left-profile");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sweep_only_removes_exact_staging_files_and_same_dir_detects_aliases() {
        assert!(is_staging_file(&format!("melee-hd.new-1234-0{EXE}")));
        assert!(!is_staging_file("melee-hd.new-notes.txt"));
        assert!(!is_staging_file("melee-hd.new-1234"));
        assert!(!is_staging_file(&format!("melee-hd.new-0001-0{EXE}")));
        assert!(!is_staging_file(&format!("melee-hd.new-abc-0{EXE}")));
        assert!(!is_staging_file(&format!("melee-hd.new-1234-0-extra{EXE}")));
        assert!(is_old_backup_file(&format!(
            "melee-hd.old-1700000000-42{EXE}"
        )));
        assert!(!is_old_backup_file("melee-hd.old-notes.txt"));
        assert!(!is_old_backup_file(&format!("melee-hd.old-01-42{EXE}")));

        let dir = std::env::temp_dir().join(format!("melee-hd-sweep-exact-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let out = dir.join("out");
        std::fs::create_dir_all(&out).unwrap();
        let built = dir.join(format!("built{EXE}"));
        std::fs::write(&built, b"binary").unwrap();
        let unrelated = out.join("melee-hd.new-notes.txt");
        let padded_new = out.join(format!("melee-hd.new-0001-0{EXE}"));
        let unrelated_old = out.join("melee-hd.old-notes.txt");
        let orphan = out.join(format!("melee-hd.new-99999-0{EXE}"));
        let orphan_old = out.join(format!("melee-hd.old-1700000000-99999{EXE}"));
        std::fs::write(&unrelated, b"keep me").unwrap();
        std::fs::write(&padded_new, b"keep padded").unwrap();
        std::fs::write(&unrelated_old, b"keep old note").unwrap();
        std::fs::write(&orphan, b"stale").unwrap();
        std::fs::write(&orphan_old, b"stale old").unwrap();

        install(&built, &out).unwrap();
        assert!(
            unrelated.exists(),
            "unrelated melee-hd.new-* file must stay"
        );
        assert!(
            padded_new.exists(),
            "zero-padded melee-hd.new-* file must stay"
        );
        assert!(
            unrelated_old.exists(),
            "unrelated melee-hd.old-* file must stay"
        );
        assert!(!orphan.exists(), "orphaned staging file must be swept");
        assert!(!orphan_old.exists(), "orphaned fallback copy must be swept");
        assert!(same_dir(&out, &dir.join("out").join(".")));
        assert!(!same_dir(&out, &dir));
        let pgo_base = dir.join("pgo");
        let pgo_gen = pgo_base.join("gen").join("nested");
        let pgo_use = pgo_base.join("use");
        std::fs::create_dir_all(&pgo_gen).unwrap();
        std::fs::create_dir_all(&pgo_use).unwrap();
        assert!(is_inside_pgo_work_dir(&pgo_base, &pgo_gen));
        assert!(is_inside_pgo_work_dir(&pgo_base, &pgo_use));
        assert!(!is_inside_pgo_work_dir(&pgo_base, &pgo_base));
        assert!(!is_inside_pgo_work_dir(&pgo_base, &out));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
