//! The coverage pass: leaf-check's test binaries built with the workspace's crates instrumented
//! (`-C instrument-coverage`; the reference's crates from ssbm-rs stay as they are, so it runs
//! at full speed), each job run as the verification runs it, and its reach recorded from
//! `llvm-cov`'s line counts and the data it read. A job's run checks what its plain run
//! checks: the instrumented build counts lines and changes nothing else. Only a passing run
//! records a reach.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

use crate::fingerprint::{Tree, reach_path};
use crate::plan::{Job, test_sources};
use crate::reach::{Reach, covered_from_lcov, reach_of};

/// Set while `leaf-select` stands in for rustc ([`wrap`]): the crates (as rustc names them)
/// to leave uninstrumented, comma-separated.
pub const WRAP: &str = "LEAF_SELECT_WRAP";

/// Runs rustc (the first argument) with the rest, adding `-C instrument-coverage` for what the
/// workspace builds (cargo's `RUSTC_WORKSPACE_WRAPPER`) but the whole crates ([`WRAP`]): their
/// lines needn't be counted. Proc macros and build scripts run in the build, not in the tests,
/// and stay as they are.
pub fn wrap(args: &[String]) -> ! {
    let plain = std::env::var(WRAP).unwrap_or_default();
    let plain: Vec<&str> = plain.split(',').collect();
    let (rustc, rest) = args.split_first().expect("rustc's path");
    let crate_type = rest
        .windows(2)
        .find(|w| w[0] == "--crate-type")
        .map(|w| w[1].as_str());
    let crate_name = rest
        .windows(2)
        .find(|w| w[0] == "--crate-name")
        .map(|w| w[1].as_str());
    let instrument = crate_name.is_some_and(|n| n != "build_script_build" && !plain.contains(&n))
        && crate_type != Some("proc-macro");
    let mut cmd = Command::new(rustc);
    cmd.args(rest);
    if instrument {
        cmd.args(["-C", "instrument-coverage"]);
    }
    let status = cmd.status().unwrap_or_else(|e| panic!("{rustc}: {e}"));
    std::process::exit(status.code().unwrap_or(1));
}

/// A string field of a line of cargo's JSON messages (the first with that key after `after`).
fn json_str(line: &str, after: &str, key: &str) -> Option<String> {
    let start = line.find(after)? + after.len();
    let pat = format!("\"{key}\":\"");
    let at = line[start..].find(&pat)? + start + pat.len();
    let mut out = String::new();
    let mut chars = line[at..].chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                c => out.push(c),
            },
            c => out.push(c),
        }
    }
    None
}

/// A string-array field of a line of cargo's JSON messages (e.g. `"filenames":[...]`).
fn json_str_array(line: &str, key: &str) -> Vec<String> {
    let pat = format!("\"{key}\":[");
    let Some(at) = line.find(&pat) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut chars = line[at + pat.len()..].chars();
    while let Some(c) = chars.next() {
        match c {
            ']' => break,
            '"' => {
                let mut s = String::new();
                while let Some(ch) = chars.next() {
                    match ch {
                        '"' => {
                            out.push(s);
                            break;
                        }
                        '\\' => match chars.next() {
                            Some('n') => s.push('\n'),
                            Some('t') => s.push('\t'),
                            Some(esc) => s.push(esc),
                            None => return out,
                        },
                        ch => s.push(ch),
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// Maps a Cargo artifact path (e.g. `deps/libmelee_sim-<hash>.rlib` or `deps/leaf-<hash>[.exe]`)
/// to rustc's sibling `.d` dep-info file path.
fn dep_info_for_artifact(path: &Path) -> Option<PathBuf> {
    let ext = path.extension().and_then(|e| e.to_str());
    let is_lib = matches!(ext, Some("rlib" | "so" | "dylib" | "dll"));
    if is_lib {
        let stem = path.file_stem()?.to_str()?;
        let stem = stem.strip_prefix("lib").unwrap_or(stem);
        Some(path.with_file_name(format!("{stem}.d")))
    } else if matches!(ext, None | Some("exe")) {
        Some(path.with_extension("d"))
    } else {
        None
    }
}

/// Builds leaf-check's test binary instrumented into `target_dir` (`tests` names families, all
/// of them in the one binary; none builds every test target), with those an earlier build made
/// kept.
pub fn build(
    root: &Path,
    target_dir: &Path,
    jobs: usize,
    tests: &[String],
) -> BTreeMap<String, PathBuf> {
    let me = std::env::current_exe().expect("leaf-select's path");
    let plain: Vec<String> = crate::crates::layout(root)
        .crates
        .iter()
        .filter(|c| c.whole)
        .map(|c| c.lib.clone())
        .collect();
    // Cargo doesn't see what the wrapper adds: a build with other crates instrumented starts
    // over.
    let stamp = target_dir.join("leaf-select-plain.txt");
    if std::fs::read_to_string(&stamp).ok().as_deref() != Some(&plain.join(",")) {
        let _ = std::fs::remove_dir_all(target_dir.join("release"));
        std::fs::create_dir_all(target_dir).expect("the target directory");
        std::fs::write(&stamp, plain.join(",")).expect("the target directory's stamp");
    }
    let mut child = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
        .current_dir(root)
        .args([
            "test",
            "--release",
            "--locked",
            "--no-run",
            "-p",
            "leaf-check",
        ])
        .args(if tests.is_empty() {
            vec!["--tests".to_owned()]
        } else {
            vec!["--test".to_owned(), crate::crates::BINARY.to_owned()]
        })
        .args([
            "-j",
            &jobs.to_string(),
            "--message-format=json-render-diagnostics",
        ])
        .env("CARGO_TARGET_DIR", target_dir)
        .env("RUSTC_WORKSPACE_WRAPPER", &me)
        .env(WRAP, plain.join(","))
        .stdout(Stdio::piped())
        .spawn()
        .expect("cargo");
    let out = std::io::read_to_string(child.stdout.take().unwrap()).expect("cargo's messages");
    let status = child.wait().expect("cargo");
    assert!(status.success(), "the coverage build failed");
    let mut exes = if tests.is_empty() {
        BTreeMap::new()
    } else {
        std::fs::read_to_string(target_dir.join("leaf-select-exes.tsv"))
            .map(|_| built(target_dir))
            .unwrap_or_default()
    };
    let mut dep_files: BTreeSet<PathBuf> = if tests.is_empty() {
        BTreeSet::new()
    } else {
        std::fs::read_to_string(target_dir.join("leaf-select-deps.txt"))
            .map(|t| {
                t.lines()
                    .filter(|l| !l.is_empty() && !l.starts_with("# "))
                    .map(PathBuf::from)
                    .collect()
            })
            .unwrap_or_default()
    };
    for line in out.lines() {
        if !line.contains("\"reason\":\"compiler-artifact\"") {
            continue;
        }
        for file in json_str_array(line, "filenames") {
            if let Some(dep) = dep_info_for_artifact(Path::new(&file))
                && dep.is_file()
            {
                dep_files.insert(dep);
            }
        }
        if !line.contains("\"kind\":[\"test\"]") {
            continue;
        }
        if let (Some(name), Some(exe)) = (
            json_str(line, "\"target\":{", "name"),
            json_str(line, "", "executable"),
        ) {
            let exe_path = PathBuf::from(exe);
            let dep = exe_path.with_extension("d");
            if dep.is_file() {
                dep_files.insert(dep);
            }
            exes.insert(name, exe_path);
        }
    }
    let list: String = exes
        .iter()
        .map(|(n, e)| format!("{n}\t{}\n", e.display()))
        .collect();
    std::fs::write(target_dir.join("leaf-select-exes.tsv"), list).expect("the binaries' list");
    let mut deps_list = String::new();
    if let Some(bin) = exes.get(crate::crates::BINARY) {
        deps_list.push_str(&format!("# exe={}\n", bin.display()));
    }
    for d in &dep_files {
        deps_list.push_str(&format!("{}\n", d.display()));
    }
    std::fs::write(target_dir.join("leaf-select-deps.txt"), deps_list).expect("the dep-info list");
    exes
}

/// The binaries the last [`build`] into `target_dir` made.
pub fn built(target_dir: &Path) -> BTreeMap<String, PathBuf> {
    let text = std::fs::read_to_string(target_dir.join("leaf-select-exes.tsv"))
        .expect("no coverage build in the target directory: run `leaf-select build` first");
    text.lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(n, e)| (n.to_owned(), PathBuf::from(e)))
        .collect()
}

/// rustc's LLVM tools (`llvm-tools`).
fn llvm_tool(name: &str) -> PathBuf {
    let out = Command::new(std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into()))
        .args(["--print", "sysroot"])
        .output()
        .expect("rustc --print sysroot");
    assert!(
        out.status.success(),
        "rustc --print sysroot failed ({}): {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let sysroot = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let host = crate::fingerprint::rustc_version()
        .lines()
        .find_map(|l| l.strip_prefix("host: "))
        .expect("rustc's host")
        .to_owned();
    let exe = if cfg!(windows) { ".exe" } else { "" };
    let p = Path::new(&sysroot)
        .join("lib/rustlib")
        .join(host)
        .join("bin")
        .join(format!("{name}{exe}"));
    assert!(
        p.exists(),
        "{}: install it with `rustup component add llvm-tools`",
        p.display()
    );
    p
}

/// How a run went.
pub struct Ran {
    pub job: String,
    pub passed: bool,
    pub secs: u64,
    pub note: String,
}

/// How jobs run.
pub struct RunOpts {
    /// libtest's `--test-threads`.
    pub threads: usize,
    /// Keep each run's line counts (`work/JOB/lcov.info`) and data log.
    pub keep: bool,
    /// The tests' output on ours instead of `logs/JOB.log`.
    pub stdout: bool,
    /// Check rustc `.d` dep-info inputs against the prebuilt executable's mtime (`run` mode).
    /// Disabled in `cover` mode because `cover::build` just ensured the binary is up to date.
    pub check_fresh: bool,
    /// Coverage target directory holding `leaf-select-deps.txt`.
    pub target_dir: PathBuf,
}

/// Runs `job` from the instrumented binary `exe` as the verification runs it (its family's
/// tests, `NAME::`, from leaf-check's directory, `--test-threads=threads`), its log in `reach_dir/logs`, and records
/// its reach if it passed.
pub fn run(tree: &Tree, job: &Job, exe: &Path, reach_dir: &Path, o: &RunOpts) -> Ran {
    let root = &tree.root;
    let work = reach_dir.join("work").join(&job.name);
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).expect("the work directory");
    std::fs::create_dir_all(reach_dir.join("logs")).expect("the logs directory");
    let log = std::fs::File::create(reach_dir.join("logs").join(format!("{}.log", job.name)))
        .expect("the log");
    let leaf = root.join(crate::crates::HARNESS);
    let deps = exe.parent().unwrap();
    let path = std::env::join_paths(
        [deps.to_owned(), deps.parent().unwrap().to_owned()]
            .into_iter()
            .chain(std::env::split_paths(
                &std::env::var_os("PATH").unwrap_or_default(),
            )),
    )
    .unwrap();
    let data_log = work.join("data.log");
    let t0 = std::time::Instant::now();
    let mut cmd = Command::new(exe);
    if !o.stdout {
        cmd.stdout(log.try_clone().unwrap()).stderr(log);
    }
    let status = cmd
        .args(job.filter())
        .arg(format!("--test-threads={}", o.threads))
        .current_dir(&leaf)
        .envs(job.env())
        .env("LLVM_PROFILE_FILE", work.join("%p-%m.profraw"))
        .env("MELEE_LOCAL_DATA_LOG", &data_log)
        .env("CARGO_MANIFEST_DIR", &leaf)
        .env("CARGO_PKG_NAME", "leaf-check")
        .env("PATH", path)
        .status()
        .unwrap_or_else(|e| panic!("{}: {e}", exe.display()));
    let secs = t0.elapsed().as_secs();
    let ran = |passed, note: String| Ran {
        job: job.name.clone(),
        passed,
        secs,
        note,
    };
    if !status.success() {
        return ran(
            false,
            format!("failed ({status}); its reach is left as it was"),
        );
    }
    let profraws: Vec<PathBuf> = std::fs::read_dir(&work)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "profraw"))
        .collect();
    if profraws.is_empty() {
        return ran(
            true,
            "passed, but wrote no profile: no reach recorded".into(),
        );
    }
    let merged = work.join("merged.profdata");
    let ok = Command::new(llvm_tool("llvm-profdata"))
        .args(["merge", "-sparse", "-o"])
        .arg(&merged)
        .args(&profraws)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        return ran(
            true,
            "passed, but llvm-profdata failed: no reach recorded".into(),
        );
    }
    let out = Command::new(llvm_tool("llvm-cov"))
        .args(["export", "-format=lcov", "-skip-functions"])
        .arg(format!("-instr-profile={}", merged.display()))
        .arg(exe)
        .output()
        .expect("llvm-cov");
    if !out.status.success() {
        return ran(
            true,
            "passed, but llvm-cov failed: no reach recorded".into(),
        );
    }
    let lcov = String::from_utf8_lossy(&out.stdout);
    let reach = record(
        tree,
        job,
        exe,
        &lcov,
        &std::fs::read_to_string(&data_log).unwrap_or_default(),
    );
    let note = format!(
        "passed: {} units ran, {} named, {} signatures, {} data paths{}",
        reach.cover.len(),
        reach.closure.len(),
        reach.sig.len(),
        reach.data.len(),
        reach
            .unsound
            .first()
            .map(|u| format!("; UNSOUND, never holds: {u}"))
            .unwrap_or_default()
    );
    let path = reach_path(reach_dir, job);
    static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("reach.{}.{seq}.tmp", std::process::id()));
    std::fs::write(&tmp, reach.to_text()).expect("the reach");
    std::fs::rename(&tmp, &path).expect("the reach");
    if o.keep {
        std::fs::write(work.join("lcov.info"), lcov.as_bytes()).expect("lcov");
    } else {
        let _ = std::fs::remove_dir_all(&work);
    }
    ran(true, note)
}

/// The reach of `job`'s run of `exe`, from its line counts and its data log.
pub fn record(tree: &Tree, job: &Job, exe: &Path, lcov: &str, data_log: &str) -> Reach {
    let (covered, whole, mut unsound) =
        covered_from_lcov(&tree.index, &tree.root, lcov, &|rel| tree.known(rel));
    let (cover, closure, sig) = reach_of(&tree.index, &covered, &whole);
    // The source the reach was read from must be the binary's.
    let built = std::fs::metadata(exe).and_then(|m| m.modified()).ok();
    let mut files: BTreeSet<String> = tree.index.files.iter().map(|f| f.rel.clone()).collect();
    files.extend(tree.whole.iter().cloned());
    files.extend(test_sources(&tree.root, &job.test));
    for f in &files {
        let t = std::fs::metadata(tree.root.join(f))
            .and_then(|m| m.modified())
            .ok();
        if let (Some(t), Some(b)) = (t, built)
            && t > b
        {
            unsound.push(format!("{f} changed after the binary was built"));
            break;
        }
    }
    let data = data_log
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(v, p)| (v.to_owned(), p.to_owned()))
        .collect();
    let head = Command::new("git")
        .current_dir(&tree.root)
        .args(["rev-parse", "--short=10", "HEAD"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_default();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    Reach {
        job: job.name.clone(),
        harness: tree.harness(job),
        made: format!("unix {now}, at {head}"),
        data,
        unsound,
        cover,
        closure,
        sig,
    }
}

/// Parses Cargo's Makefile-style `.d` dep-info file for a built executable, returning the input
/// paths listed on the first dependency rule.
fn parse_dep_info(text: &str) -> Vec<PathBuf> {
    let Some((_, rhs)) = text.split_once(": ") else {
        return Vec::new();
    };
    let mut deps = Vec::new();
    let mut cur = String::new();
    let mut chars = rhs.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.peek().copied() {
                Some(' ') => {
                    chars.next();
                    cur.push(' ');
                }
                Some('\n') => {
                    chars.next();
                }
                Some('\r') => {
                    chars.next();
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                }
                _ => cur.push('\\'),
            },
            '\n' | '\r' => break,
            c if c.is_whitespace() => {
                if !cur.is_empty() {
                    deps.push(PathBuf::from(std::mem::take(&mut cur)));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        deps.push(PathBuf::from(cur));
    }
    deps
}

/// Checks Cargo's workspace config (`Cargo.lock`, manifests, `rust-toolchain.toml`,
/// `.cargo/config.toml`) and rustc's actual `.d` dep-info files for `exe` and its compiled
/// dependency crates (bound to `exe` in `target_dir/leaf-select-deps.txt`) against the later of
/// `exe`'s and `leaf-select-deps.txt`'s mtime (so running `leaf-select build` when Cargo confirms
/// freshness advances the watermark without requiring a relink). Fails closed if the dep
/// inventory, `Cargo.lock`, a listed `.d` file, or a compiled input is missing or empty.
fn stale_input(root: &Path, manifests: &[String], target_dir: &Path, exe: &Path) -> Option<String> {
    let built = match std::fs::metadata(exe).and_then(|m| m.modified()) {
        Ok(t) => t,
        Err(_) => return Some(format!("missing executable {}", exe.display())),
    };
    let deps_index = target_dir.join("leaf-select-deps.txt");
    let deps_mtime = match std::fs::metadata(&deps_index).and_then(|m| m.modified()) {
        Ok(t) => t,
        Err(_) => return Some("missing leaf-select-deps.txt".into()),
    };
    let watermark = built.max(deps_mtime);
    let check_existing = |full: &Path| -> Option<String> {
        std::fs::metadata(full)
            .and_then(|m| m.modified())
            .ok()
            .is_some_and(|t| t > watermark)
            .then(|| {
                let shown = full.strip_prefix(root).unwrap_or(full);
                shown.display().to_string()
            })
    };
    let check_required = |full: &Path| -> Option<String> {
        let shown = || {
            full.strip_prefix(root)
                .unwrap_or(full)
                .display()
                .to_string()
        };
        match std::fs::metadata(full).and_then(|m| m.modified()) {
            Ok(t) if t > watermark => Some(shown()),
            Ok(_) => None,
            Err(_) => Some(format!("missing {}", shown())),
        }
    };
    if let Some(changed) = check_required(&root.join("Cargo.lock")) {
        return Some(changed);
    }
    for cfg in [
        root.join("rust-toolchain.toml"),
        root.join(".cargo/config.toml"),
        root.join(".cargo/config"),
    ] {
        if let Some(changed) = check_existing(&cfg) {
            return Some(changed);
        }
    }
    for rel in manifests {
        if let Some(changed) = check_required(&root.join(rel)) {
            return Some(changed);
        }
    }
    let Ok(list) = std::fs::read_to_string(&deps_index) else {
        return Some("missing leaf-select-deps.txt".into());
    };
    let mut lines = list.lines().filter(|l| !l.is_empty());
    let expected_header = format!("# exe={}", exe.display());
    if lines.next() != Some(expected_header.as_str()) {
        return Some("leaf-select-deps.txt does not match coverage binary".into());
    }
    let mut dep_files = BTreeSet::new();
    dep_files.insert(exe.with_extension("d"));
    for line in lines {
        dep_files.insert(PathBuf::from(line));
    }
    let mut seen_inputs = BTreeSet::new();
    for dep_file in dep_files {
        let Ok(dep_text) = std::fs::read_to_string(&dep_file) else {
            let shown = dep_file.strip_prefix(root).unwrap_or(&dep_file);
            return Some(format!("missing dep-info {}", shown.display()));
        };
        let parsed = parse_dep_info(&dep_text);
        if parsed.is_empty() {
            let shown = dep_file.strip_prefix(root).unwrap_or(&dep_file);
            return Some(format!("empty dep-info {}", shown.display()));
        }
        for path in parsed {
            let full = if path.is_absolute() {
                path
            } else {
                root.join(path)
            };
            if seen_inputs.insert(full.clone())
                && let Some(changed) = check_required(&full)
            {
                return Some(changed);
            }
        }
    }
    None
}

/// Runs `jobs`, up to `parallel` at a time, reporting each as it finishes and printing its
/// fingerprint when it passes. False when any failed.
pub fn run_all(
    tree: &Tree,
    jobs: &[Job],
    exes: &BTreeMap<String, PathBuf>,
    reach_dir: &Path,
    parallel: usize,
    o: &RunOpts,
) -> bool {
    let stale_binary = o
        .check_fresh
        .then(|| {
            exes.get(crate::crates::BINARY)
                .and_then(|exe| stale_input(&tree.root, &tree.layout.manifests, &o.target_dir, exe))
        })
        .flatten();
    let queue = Mutex::new(jobs.iter().rev().collect::<Vec<_>>());
    let ok = Mutex::new(true);
    std::thread::scope(|s| {
        for _ in 0..parallel.max(1) {
            s.spawn(|| {
                loop {
                    let Some(job) = queue.lock().unwrap().pop() else {
                        break;
                    };
                    let r = match exes.get(crate::crates::BINARY) {
                        Some(exe) => {
                            if let Some(changed) = &stale_binary {
                                Ran {
                                    job: job.name.clone(),
                                    passed: false,
                                    secs: 0,
                                    note: format!(
                                        "stale coverage binary ({changed} changed after build; rebuild first)"
                                    ),
                                }
                            } else {
                                run(tree, job, exe, reach_dir, o)
                            }
                        }
                        None => Ran {
                            job: job.name.clone(),
                            passed: false,
                            secs: 0,
                            note: "no leaf-check binary in the coverage build".into(),
                        },
                    };
                    if !r.passed {
                        *ok.lock().unwrap() = false;
                    }
                    let fp = r.passed.then(|| {
                        let reach = crate::fingerprint::read_reach(reach_dir, job);
                        crate::fingerprint::fingerprint(tree, job, reach.as_ref()).0
                    });
                    let mut out = std::io::stdout().lock();
                    let _ = writeln!(out, "{}\t{}s\t{}", r.job, r.secs, r.note);
                    if let Some(fp) = fp {
                        let _ = writeln!(out, "fingerprint\t{}\t{fp}", r.job);
                    }
                }
            });
        }
    });
    ok.into_inner().unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_cargos_messages() {
        let line = r#"{"reason":"compiler-artifact","package_id":"x","target":{"kind":["test"],"crate_types":["bin"],"name":"cpu_vs","src_path":"C:\\a\\cpu_vs.rs"},"executable":"C:\\t\\cpu_vs-1.exe","fresh":true}"#;
        assert_eq!(
            json_str(line, "\"target\":{", "name").as_deref(),
            Some("cpu_vs")
        );
        assert_eq!(
            json_str(line, "", "executable").as_deref(),
            Some("C:\\t\\cpu_vs-1.exe")
        );
    }

    #[test]
    fn parses_cargo_dep_info_with_drive_letters_and_escaped_spaces() {
        let text = "C:\\t\\leaf-1.exe: C:\\repo\\a.rs C:\\my\\ repo\\b.rs\nC:\\repo\\a.rs:\n";
        let deps = parse_dep_info(text);
        assert_eq!(
            deps,
            vec![
                PathBuf::from(r"C:\repo\a.rs"),
                PathBuf::from(r"C:\my repo\b.rs"),
            ]
        );
    }

    #[test]
    fn maps_cargo_artifacts_to_dep_info_and_ignores_uncompiled_files() {
        let line = r#"{"reason":"compiler-artifact","filenames":["/t/deps/libmelee_sim-abc.rlib","/t/deps/libmelee_sim-abc.rmeta"]}"#;
        assert_eq!(
            json_str_array(line, "filenames"),
            vec![
                "/t/deps/libmelee_sim-abc.rlib",
                "/t/deps/libmelee_sim-abc.rmeta",
            ]
        );
        assert_eq!(
            dep_info_for_artifact(Path::new("/t/deps/libmelee_sim-abc.rlib")),
            Some(PathBuf::from("/t/deps/melee_sim-abc.d"))
        );
        assert_eq!(
            dep_info_for_artifact(Path::new("/t/deps/libmelee_sim-abc.rmeta")),
            None
        );
        assert_eq!(
            dep_info_for_artifact(Path::new("/t/deps/leaf-123.exe")),
            Some(PathBuf::from("/t/deps/leaf-123.d"))
        );

        let dir = std::env::temp_dir().join(format!("melee-hd-leaf-stale-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let target = dir.join("target");
        std::fs::create_dir_all(&target).unwrap();
        let compiled = dir.join("compiled.rs");
        let uncompiled = dir.join("boundary_tests.rs");
        let manifest = dir.join("Cargo.toml");
        let lockfile = dir.join("Cargo.lock");
        std::fs::write(&compiled, "fn a() {}").unwrap();
        std::fs::write(&manifest, "[package]\nname = \"x\"\n").unwrap();
        std::fs::write(&lockfile, "version = 4\n").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let exe = target.join("leaf-1.exe");
        let exe_dep = target.join("leaf-1.d");
        std::fs::write(&exe, b"bin").unwrap();
        std::fs::write(
            &exe_dep,
            format!("{}: {}\n", exe_dep.display(), compiled.display()),
        )
        .unwrap();
        let dep = target.join("melee_sim-abc.d");
        std::fs::write(&dep, format!("{}: {}\n", dep.display(), compiled.display())).unwrap();
        let manifests = vec!["Cargo.toml".to_owned()];

        // Missing or mismatched leaf-select-deps.txt fails closed.
        assert!(stale_input(&dir, &manifests, &target, &exe).is_some());
        std::fs::write(
            target.join("leaf-select-deps.txt"),
            format!("# exe=other\n{}\n", dep.display()),
        )
        .unwrap();
        assert!(stale_input(&dir, &manifests, &target, &exe).is_some());

        std::fs::write(
            target.join("leaf-select-deps.txt"),
            format!("# exe={}\n{}\n", exe.display(), dep.display()),
        )
        .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        // Editing an uncompiled file (e.g. #[cfg(test)]-only module) must not mark exe stale.
        std::fs::write(&uncompiled, "fn test_only() {}").unwrap();
        assert_eq!(stale_input(&dir, &manifests, &target, &exe), None);
        // Editing a manifest or compiled input marks exe stale.
        std::fs::write(&compiled, "fn a() { 1 }").unwrap();
        assert_eq!(
            stale_input(&dir, &manifests, &target, &exe).as_deref(),
            Some("compiled.rs")
        );
        // Deleting a compiled input also fails closed.
        std::fs::remove_file(&compiled).unwrap();
        assert!(
            stale_input(&dir, &manifests, &target, &exe)
                .as_deref()
                .is_some_and(|s| s.contains("missing"))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
