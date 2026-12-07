//! `melee-bench player ...`: the real player's rendering speed. Runs `melee-hd --perf-report`
//! on a desktop of its own (nobody sees it; frames still go through the compositor at the
//! display's rate) over a matrix of matches and settings, one run at a time, and prints a table
//! of the reports: frames a second, the time between presents, the GPU's time a frame by stage
//! (timestamp queries, independent of vsync) and the CPU's (docs/performance.md).
//!
//! A match is a stage's name, Fox against Marth on it with no one at the controllers (the
//! fighters stand; the stage plays out as ever) and a fixed seed, the same match every run
//! (melee-sim hasn't ported the VS CPUs' decisions yet), or a replay (`.slp`, such as the
//! benchmark matches in `data/bench`). Every run is fixed in length (`--ticks`).

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::win::Hidden;

struct Options {
    exe: PathBuf,
    out: PathBuf,
    matches: Vec<String>,
    scales: Vec<String>,
    sizes: Vec<String>,
    modes: Vec<String>,
    present: String,
    refresh: Option<String>,
    ticks: u32,
    runs: u32,
    extra: Vec<String>,
}

const USAGE: &str = "melee-bench player [--exe melee-hd.exe] [--out DIR] [--matches fd,fod,gb,ps|FILE.slp,...] [--scales 1,3,5] [--sizes 1920x1080,fullscreen] [--modes interpolate,off] [--present mailbox|fifo|immediate] [--refresh HZ] [--ticks N] [--runs N] [-- PLAYER ARGS...]";

/// The stage matches' seed: any fixed one.
const SEED: &str = "520028161";

fn list(v: &str) -> Vec<String> {
    v.split(',')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn parse(args: &[String]) -> Result<Options, String> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_default();
    let mut o = Options {
        exe: exe_dir.join("melee-hd.exe"),
        out: std::env::temp_dir().join("melee-bench-player"),
        matches: list("fd,fod,gb,ps"),
        scales: list("1,3,5"),
        sizes: list("1920x1080,fullscreen"),
        modes: list("interpolate,off"),
        present: "mailbox".into(),
        refresh: None,
        ticks: 1980,
        runs: 1,
        extra: Vec::new(),
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = || it.next().cloned().ok_or(format!("{a} needs a value"));
        match a.as_str() {
            "--exe" => o.exe = value()?.into(),
            "--out" => o.out = value()?.into(),
            "--matches" => o.matches = list(&value()?),
            "--scales" => o.scales = list(&value()?),
            "--sizes" => o.sizes = list(&value()?),
            "--modes" => o.modes = list(&value()?),
            "--present" => o.present = value()?,
            "--refresh" => o.refresh = Some(value()?),
            "--ticks" => o.ticks = value()?.parse().map_err(|_| "--ticks N")?,
            "--runs" => o.runs = value()?.parse().map_err(|_| "--runs N")?,
            "--" => {
                o.extra = it.by_ref().cloned().collect();
            }
            _ => return Err(format!("unknown argument {a}")),
        }
    }
    Ok(o)
}

/// Resolves `path` against `cwd` when relative so child processes started in another working
/// directory still see the caller's paths.
fn resolve_from(cwd: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    }
}

/// Quotes one Windows command-line argument per `CommandLineToArgvW` rules so paths and forwarded
/// `--` arguments containing spaces, tabs, quotes, or trailing backslashes survive intact.
fn quote_win_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.bytes().any(|b| matches!(b, b' ' | b'\t' | b'"')) {
        return arg.to_owned();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..backslashes * 2 + 1 {
                    out.push('\\');
                }
                backslashes = 0;
                out.push('"');
            }
            _ => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(ch);
            }
        }
    }
    for _ in 0..backslashes * 2 {
        out.push('\\');
    }
    out.push('"');
    out
}

/// The player's arguments for a match.
fn match_args(m: &str, cwd: &Path) -> String {
    if m.ends_with(".slp") {
        let path = resolve_from(cwd, Path::new(m));
        format!("--replay {}", quote_win_arg(&path.to_string_lossy()))
    } else {
        format!(
            "--p1 fox --p2 marth --seed {SEED} --stage {}",
            quote_win_arg(m)
        )
    }
}

/// A report's lines, by name: "frames: ...", "gpu ms scene: ...".
fn lines(text: &str) -> Vec<(&str, &str)> {
    text.lines().filter_map(|l| l.split_once(": ")).collect()
}

/// The number after `key` in a report line's value.
fn field(text: &str, line: &str, key: &str) -> Option<f64> {
    let (_, rest) = lines(text).into_iter().find(|(n, _)| *n == line)?;
    let words: Vec<&str> = rest.split_whitespace().collect();
    let i = words.iter().position(|w| *w == key)?;
    words.get(i + 1)?.trim_end_matches(',').parse().ok()
}

/// Frames a second, from "frames: N in S s, F frames/s".
fn fps(text: &str) -> Option<f64> {
    let (_, rest) = lines(text).into_iter().find(|(n, _)| *n == "frames")?;
    let words: Vec<&str> = rest.split_whitespace().collect();
    let i = words.iter().position(|w| *w == "frames/s")?;
    words.get(i.checked_sub(1)?)?.parse().ok()
}

/// The table's row for a report.
fn row(name: &str, text: &str) -> String {
    let f = |line: &str, key: &str| {
        field(text, line, key).map_or("-".to_owned(), |v| format!("{v:.2}"))
    };
    let stage = |s: &str| f(&format!("gpu ms {s}"), "mean");
    format!(
        "| {name} | {} | {} / {} / {} | {} ({}) | {} | {} | {} | {} | {} ({}) |",
        fps(text).map_or("-".to_owned(), |v| format!("{v:.1}")),
        f("frame time ms", "p50"),
        f("frame time ms", "p95"),
        f("frame time ms", "p99"),
        f("gpu ms total", "mean"),
        f("gpu ms total", "p95"),
        stage("scene"),
        stage("EFB copies"),
        stage("XFB copy"),
        stage("present"),
        f("cpu ms build", "mean"),
        f("cpu ms build", "p95"),
    )
}

pub fn main(args: &[String]) -> std::process::ExitCode {
    let o = match parse(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{e}\n{USAGE}");
            return std::process::ExitCode::FAILURE;
        }
    };
    let cwd = match std::env::current_dir() {
        Ok(dir) => dir,
        Err(e) => {
            eprintln!("current directory: {e}");
            return std::process::ExitCode::FAILURE;
        }
    };
    let disc = std::env::var("SSBM_DISC").unwrap_or_default();
    if disc.is_empty() {
        eprintln!("SSBM_DISC names the disc");
        return std::process::ExitCode::FAILURE;
    }
    let disc = resolve_from(&cwd, Path::new(&disc));
    let out_dir = resolve_from(&cwd, &o.out);
    if let Err(e) = std::fs::create_dir_all(&out_dir) {
        eprintln!("{}: {e}", out_dir.display());
        return std::process::ExitCode::FAILURE;
    }
    let exe_path = resolve_from(&cwd, &o.exe);
    let exe = exe_path.to_string_lossy().into_owned();
    let dir = exe_path
        .parent()
        .map_or(String::new(), |p| p.to_string_lossy().into_owned());
    let mut rows = Vec::new();
    let mut any_failed = false;
    for m in &o.matches {
        for size in &o.sizes {
            for scale in &o.scales {
                for mode in &o.modes {
                    for run in 0..o.runs {
                        let stem = Path::new(m)
                            .file_stem()
                            .map_or(m.clone(), |s| s.to_string_lossy().into_owned());
                        let mut path_hash = 0xcbf2_9ce4_8422_2325u64;
                        for b in m.bytes() {
                            path_hash = (path_hash ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
                        }
                        let name = format!("{stem} {size} {scale}x {mode}");
                        let report = out_dir.join(format!(
                            "{stem}-{path_hash:08x}-{size}-{scale}x-{mode}-{run}.txt"
                        ));
                        let _ = std::fs::remove_file(&report);
                        let window = if size == "fullscreen" {
                            "--fullscreen".to_owned()
                        } else {
                            format!("--size {size}")
                        };
                        let refresh = o
                            .refresh
                            .as_ref()
                            .map_or(String::new(), |hz| format!(" --refresh {hz}"));
                        let extra = o
                            .extra
                            .iter()
                            .map(|arg| quote_win_arg(arg))
                            .collect::<Vec<_>>()
                            .join(" ");
                        let cmd = format!(
                            "--disc {} {} --ticks {} --no-adapter --mute --widescreen {window} --scale {scale} --high-refresh {mode} --present {}{refresh} --perf-report {} {}",
                            quote_win_arg(&disc.to_string_lossy()),
                            match_args(m, &cwd),
                            o.ticks,
                            o.present,
                            quote_win_arg(&report.to_string_lossy()),
                            extra
                        );
                        eprintln!("{name}: {exe} {cmd}");
                        let p = match Hidden::spawn(&exe, &cmd, &dir) {
                            Ok(p) => p,
                            Err(e) => {
                                eprintln!("{exe}: {e}");
                                return std::process::ExitCode::FAILURE;
                            }
                        };
                        let limit = Duration::from_secs(u64::from(o.ticks) / 60 + 120);
                        let timed_out = !p.wait(limit.as_millis() as u32);
                        let exit_code = if timed_out {
                            eprintln!("{name}: still running after {limit:?}, stopped");
                            p.kill();
                            None
                        } else {
                            p.exit_code()
                        };
                        drop(p);
                        if timed_out {
                            eprintln!("{name}: skipping report after timeout");
                            any_failed = true;
                            continue;
                        }
                        if exit_code != Some(0) {
                            eprintln!("{name}: player exited with {exit_code:?}, skipping report");
                            any_failed = true;
                            continue;
                        }
                        match std::fs::read_to_string(&report) {
                            Ok(text) => {
                                if let Some((_, c)) =
                                    lines(&text).into_iter().find(|(n, _)| *n == "config")
                                {
                                    eprintln!("  {c}");
                                }
                                let r = row(&name, &text);
                                eprintln!("{r}");
                                rows.push(r);
                            }
                            Err(e) => {
                                eprintln!("{name}: no report ({}: {e})", report.display());
                                any_failed = true;
                            }
                        }
                    }
                }
            }
        }
    }
    println!(
        "| Run | Frames/s | Frame time p50 / p95 / p99 (ms) | GPU ms a frame, mean (p95) | Scene | EFB copies | XFB copy | Present | CPU build ms, mean (p95) |"
    );
    println!("| --- | --- | --- | --- | --- | --- | --- | --- | --- |");
    for r in rows {
        println!("{r}");
    }
    println!("reports in {}", out_dir.display());
    if any_failed {
        std::process::ExitCode::FAILURE
    } else {
        std::process::ExitCode::SUCCESS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_read_the_player_s_report() {
        let text = "melee-hd perf report\nconfig: x\nframes: 3000 in 20.83 s, 144.00 frames/s\nframe time ms: mean 6.944 p50 6.940 p95 7.100 p99 8.000 max 20.000\ngpu ms total: mean 5.500 p50 5.400 p95 6.100 p99 6.500 max 9.000 frames 2900 untimed 0\ngpu ms scene: mean 4.000 p50 4.000 p95 4.500 p99 5.000 max 7.000 passes 12.0\ngpu ms present: mean 0.300 p50 0.300 p95 0.300 p99 0.300 max 0.300 passes 1.0\ncpu ms build: mean 2.100 p50 2.000 p95 3.000 p99 3.500 max 5.000\n";
        assert_eq!(fps(text), Some(144.0));
        assert_eq!(
            row("fd", text),
            "| fd | 144.0 | 6.94 / 7.10 / 8.00 | 5.50 (6.10) | 4.00 | - | - | 0.30 | 2.10 (3.00) |"
        );
    }

    #[test]
    fn match_args_resolves_relative_replay_against_cwd() {
        let cwd = Path::new("C:\\work\\repo");
        assert_eq!(
            match_args("data/bench/fox-fox-fd.slp", cwd),
            format!(
                "--replay {}",
                quote_win_arg(&cwd.join("data/bench/fox-fox-fd.slp").to_string_lossy())
            )
        );
        assert_eq!(
            match_args("fd", cwd),
            format!("--p1 fox --p2 marth --seed {SEED} --stage fd")
        );
        // Paths/arguments with spaces, quotes, and trailing backslashes stay quoted as one arg.
        assert_eq!(
            quote_win_arg(r"C:\bench logs\run.csv"),
            r#""C:\bench logs\run.csv""#
        );
        assert_eq!(
            quote_win_arg(r"C:\bench logs\dir\"),
            r#""C:\bench logs\dir\\""#
        );
        assert_eq!(quote_win_arg(r#"a "b" c"#), r#""a \"b\" c""#);
    }
}
