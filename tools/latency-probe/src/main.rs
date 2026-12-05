// SPDX-License-Identifier: GPL-3.0-or-later

//! melee-hd's button-to-present latency, measured from outside the player (Windows): it
//! starts the player with `--probe-flash` and a latency log, presses F9 in its window through
//! `SendInput`, watches the screen through DXGI's desktop duplication for the image that
//! answers each press and release (the player's square in the window's corner turning white,
//! then black), and reports press to screen over every key event beside the player's own
//! account of the same events: its latency log's tick, present and shown times.
//!
//! ```text
//! latency-probe run --out DIR [--presses N] [--warmup SECONDS] [--presentmon EXE] -- PLAYER [ARGS...]
//! latency-probe analyze DIR [DIR2]
//! ```
//!
//! `run` writes into DIR the presses (`presses.csv`), every desktop image's square level
//! (`samples.csv`), the player's latency log and key events (`latency.csv`,
//! `latency.probe.csv`) and output (`player.log`), PresentMon's CSV with `--presentmon`, and
//! the joined measures (`measures.csv`) and report (`report.txt`). `analyze` reads a run's
//! folder again; given two, it also compares their medians (the self-test: a run with
//! `--added-delay 2` against one without comes out two ticks, 33.4 ms, later). See
//! docs/player.md, "Latency".

// Off Windows only `analyze` runs: what a run writes goes unused.
#[cfg_attr(not(windows), allow(dead_code))]
mod analysis;
#[cfg(windows)]
mod run;

use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "usage: latency-probe run --out DIR [--presses N] [--warmup SECONDS] [--presentmon EXE] -- PLAYER [ARGS...]\n       latency-probe analyze DIR [DIR2]";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let r = match args.first().map(String::as_str) {
        Some("analyze") => analyze(&args[1..]),
        Some("run") => run(&args[1..]),
        _ => Err(USAGE.to_owned()),
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn analyze(args: &[String]) -> Result<(), String> {
    let (a, b) = match args {
        [a] => (a, None),
        [a, b] => (a, Some(b)),
        _ => return Err(USAGE.to_owned()),
    };
    let (ma, ra) = analysis::analyze(&PathBuf::from(a))?;
    println!("{a}:\n{ra}");
    if let Some(b) = b {
        let (mb, rb) = analysis::analyze(&PathBuf::from(b))?;
        println!("{b}:\n{rb}");
        println!("{b} against {a}:\n{}", analysis::compare(&ma, &mb));
    }
    Ok(())
}

#[cfg(not(windows))]
fn run(_: &[String]) -> Result<(), String> {
    Err("latency-probe runs on Windows only (SendInput and DXGI's desktop duplication)".into())
}

#[cfg(windows)]
fn parse_warmup(raw: &str) -> Result<std::time::Duration, String> {
    let secs: f64 = raw.parse().map_err(|_| "--warmup SECONDS")?;
    std::time::Duration::try_from_secs_f64(secs).map_err(|_| "--warmup SECONDS".to_owned())
}

#[cfg(windows)]
fn run(args: &[String]) -> Result<(), String> {
    let split = args.iter().position(|a| a == "--").ok_or(USAGE)?;
    let (ours, player) = (&args[..split], &args[split + 1..]);
    if player.is_empty() {
        return Err(USAGE.to_owned());
    }
    let mut o = run::Options {
        out: PathBuf::new(),
        presses: 300,
        warmup: std::time::Duration::from_secs(8),
        presentmon: None,
        player: player.to_vec(),
    };
    let mut it = ours.iter();
    while let Some(a) = it.next() {
        let mut value = || it.next().cloned().ok_or(format!("{a} needs a value"));
        match a.as_str() {
            "--out" => o.out = PathBuf::from(value()?),
            "--presses" => o.presses = value()?.parse().map_err(|_| "--presses N")?,
            "--warmup" => o.warmup = parse_warmup(&value()?)?,
            "--presentmon" => o.presentmon = Some(PathBuf::from(value()?)),
            _ => return Err(format!("{a}?\n{USAGE}")),
        }
    }
    if o.out.as_os_str().is_empty() {
        return Err(USAGE.to_owned());
    }
    let report = run::run(&o)?;
    println!("{report}");
    Ok(())
}

#[cfg(all(test, windows))]
mod tests {
    use super::parse_warmup;

    #[test]
    fn parse_warmup_rejects_negative_and_non_finite_values() {
        assert_eq!(
            parse_warmup("2.5"),
            Ok(std::time::Duration::from_millis(2500))
        );
        assert!(parse_warmup("-1").is_err());
        assert!(parse_warmup("NaN").is_err());
        assert!(parse_warmup("inf").is_err());
    }
}
