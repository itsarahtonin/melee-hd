//! melee-hd's own speed on the benchmark matches, against Dolphin's (`dolphin.rs`), and rollback
//! snapshots of a real match's states.
//!
//! `melee-bench native [--dir DIR] [--runs N] [MATCH...]` plays each match (`DIR/MATCH.slp`,
//! by default the repository's `data/bench`) natively and headless on one core: from the replay's start through `vs_match`'s replay path
//! (Slippi's playback codes, `Match::step_replay`), with the display pass, in the console's
//! floating point (`FpMode::Hardware`, as the matches were made; `MELEE_BENCH_FP=slippi` plays
//! a Slippi replay in Slippi Dolphin's). The match's files are read
//! from the disc `SSBM_DISC` before the clock starts; the allocator model (`hsd::heap`) gives
//! the fighters their addresses, as Slippi's playback lays the heap out (`MELEE_BENCH_HEAP=off`
//! leaves the model off, to time what it costs). Nothing looks at the frames, so the display
//! pass is the state-only one (`Display::state_only`: every state write, no draws built);
//! `MELEE_BENCH_DRAWS=on` builds the draws, as the runs did before 2026-11-18 and as the
//! player does. Each run is timed
//! from the match's first tick to its last replay frame, and every frame's fighters (action
//! state, position, facing, percent and stocks), sampled before its display pass, are checked
//! against the replay's post-frame updates afterwards. It reports the median frames per second
//! over `N` runs (default 5) in `melee-bench dolphin`'s table. A run that stops before the match's last frame (code no port
//! covers yet) is no result: the table says how far it got.
//!
//! `melee-bench snapshot-match [--dir DIR] [--every TICKS] [MATCH]` plays the match (default
//! `fox-fox-fd`) as far as it runs, keeping its state every `TICKS` ticks (default 1000), and
//! measures each as `melee-bench snapshot` measures a captured state, plus a restore followed
//! by 8 ticks, and the allocations those 8 ticks make.

use std::collections::{BTreeMap, HashMap};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::time::Instant;

use melee_data::disc::Disc;
use melee_sim::game::state::Game;
use melee_sim::game::vs_match::{DiscFile, Match, Settings};
use melee_sim::gekko_fp::{self, FpMode, set_fp_mode};
use melee_slippi::Device;
use ssbm_slippi::replay::Replay;

use crate::sync::{FIRST_FRAME, Fighter, post_frames, replay_last_frame, same};
use crate::{counted, matches, median_us};

/// The simulation recurses as the original does (joint trees): it runs on a deep stack.
const STACK: usize = 512 << 20;

/// The disc's files, read once, so a run's setup and timing never wait on it.
struct Files {
    disc: Disc,
    cache: HashMap<String, DiscFile>,
}

impl Files {
    fn load(&mut self, name: &str) -> DiscFile {
        let disc = &self.disc;
        let _ = self
            .cache
            .entry(name.to_owned())
            .or_insert_with(|| DiscFile {
                entrynum: disc
                    .entrynum(name)
                    .unwrap_or_else(|e| panic!("{name}: {e}")),
                bytes: disc
                    .read_file(name)
                    .unwrap_or_else(|e| panic!("{name}: {e}")),
            });
        let f = &self.cache[name];
        DiscFile {
            entrynum: f.entrynum,
            bytes: f.bytes.clone(),
        }
    }
}

/// A benchmark match: its replay, the settings it starts from and its frames' fighters.
struct Bench {
    name: String,
    /// The replay as melee-sim plays it.
    replay: melee_slippi::Replay,
    settings: Settings,
    want: BTreeMap<i32, [Option<Fighter>; 8]>,
    last: i32,
}

impl Bench {
    /// The match, or why melee-hd can't start it.
    fn open(dir: &Path, name: &str) -> Result<Bench, String> {
        let path = crate::sync::replay_path(dir, name);
        let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let original = Replay::parse(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
        let replay =
            melee_slippi::Replay::parse(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut settings = Settings::from_replay(&melee_slippi::start(&replay))
            .map_err(|e| format!("the replay's codes: {e}"))?;
        if std::env::var("MELEE_BENCH_HEAP").is_ok_and(|v| v == "off") {
            settings.heap = None;
            settings.playback_heap = None;
        }
        let want = post_frames(&original);
        let last = replay_last_frame(&original);
        if last < FIRST_FRAME {
            return Err(format!("invalid last frame {last} (< {FIRST_FRAME})"));
        }
        Ok(Bench {
            name: name.to_owned(),
            replay,
            settings,
            want,
            last,
        })
    }

    fn start(&self, files: &mut Files) -> Match {
        Match::start(&self.settings, &mut |name| files.load(name))
    }
}

/// Whether a headless run's display pass is the state-only one: unless `MELEE_BENCH_DRAWS=on`.
pub(crate) fn state_only() -> bool {
    !std::env::var("MELEE_BENCH_DRAWS").is_ok_and(|v| v == "on")
}

/// The frame a match's playback last counted.
pub(crate) fn frame(m: &Match) -> i32 {
    m.game
        .playback
        .as_ref()
        .map_or(FIRST_FRAME - 1, |p| p.frame_index)
}

/// The fighters at the end of the frame, as `dolphin.rs` samples Dolphin's: leaders in 0 to 3,
/// followers in 4 to 7.
pub(crate) fn fighters(g: &Game) -> [Option<Fighter>; 8] {
    let mut out = [None; 8];
    for (i, f) in out.iter_mut().enumerate() {
        let slot = (i % 4) as i32;
        let Some(gobj) = g.player_entity_at(slot, (i / 4) as i32) else {
            continue;
        };
        let fp = g.fighter(gobj);
        *f = Some(Fighter {
            action: fp.motion_id as u16,
            x: fp.cur_pos.x.to_bits(),
            y: fp.cur_pos.y.to_bits(),
            facing: fp.facing_dir.to_bits(),
            percent: fp.dmg.percent.to_bits(),
            stocks: g.player_stocks(slot) as u8,
        });
    }
    out
}

fn panic_text(p: &Box<dyn std::any::Any + Send>) -> String {
    p.downcast_ref::<String>()
        .cloned()
        .or_else(|| p.downcast_ref::<&str>().map(|s| (*s).to_owned()))
        .unwrap_or_else(|| "a panic".into())
}

/// How a run went.
struct Run {
    /// Frames per second from the first tick to the last frame reached.
    fps: f64,
    /// The last replay frame the run reached, and the ticks it ran.
    reached: i32,
    ticks: u64,
    /// Why it stopped short of the match's last frame, if it did.
    stopped: Option<String>,
    /// The first frame whose fighters weren't the replay's, and how many frames were checked.
    desync: Option<i32>,
    checked: usize,
}

impl Run {
    fn complete(&self) -> bool {
        self.stopped.is_none()
    }
}

/// Plays the match once: timed ticks to its last frame, then the fighters checked.
fn run_once(b: &Bench, files: &mut Files) -> Run {
    let mut m = match catch_unwind(AssertUnwindSafe(|| b.start(files))) {
        Ok(m) => m,
        Err(p) => {
            return Run {
                fps: 0.0,
                reached: FIRST_FRAME - 1,
                ticks: 0,
                stopped: Some(format!("starting the match: {}", panic_text(&p))),
                desync: None,
                checked: 0,
            };
        }
    };
    m.game.objs.display.state_only = state_only();
    let mut device = Device(&b.replay);
    // A sample per frame, kept cheap inside the timed loop: compared afterwards.
    let mut samples: Vec<(i32, [Option<Fighter>; 8])> =
        Vec::with_capacity(b.replay.frames.len().saturating_add(16));
    let mut ticks = 0u64;
    let mut stopped = None;
    let t = Instant::now();
    loop {
        // Sampled before the frame's display pass, where Slippi's post-frame updates read the
        // fighters: the pass moves a fighter KO'd toward the screen (`ftDrawCommon_80080E18`).
        let step = catch_unwind(AssertUnwindSafe(|| {
            let (mut f, render) = m.step_replay_tick(&mut device);
            let now = frame(&m);
            if samples.last().is_none_or(|s| s.0 != now) {
                samples.push((now, fighters(&m.game)));
            }
            if render {
                f.draws = m.render();
            }
            (f, now)
        }));
        match step {
            Ok((f, now)) => {
                ticks += 1;
                let ended = f.ended;
                m.recycle(f);
                if now >= b.last {
                    break;
                }
                if ended {
                    stopped = Some(format!("the match ended at frame {now}"));
                    break;
                }
            }
            Err(p) => {
                stopped = Some(panic_text(&p));
                break;
            }
        }
    }
    let secs = t.elapsed().as_secs_f64();
    let reached = frame(&m);
    let mut desync = None;
    let mut checked = 0;
    for (f, got) in &samples {
        if let Some(want) = b.want.get(f) {
            checked += 1;
            if desync.is_none() && !same(got, want) {
                desync = Some(*f);
            }
        }
    }
    Run {
        fps: f64::from(reached - FIRST_FRAME + 1) / secs,
        reached,
        ticks,
        stopped,
        desync,
        checked,
    }
}

fn args_dir(args: &[String]) -> (PathBuf, usize, Vec<String>, Option<u64>) {
    let mut dir = std::env::var("BENCH_DIR").ok();
    let (mut runs, mut every) = (5usize, None);
    let mut names = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--dir" => dir = it.next().cloned(),
            "--runs" => {
                runs = it
                    .next()
                    .and_then(|n| n.parse().ok())
                    .filter(|&n| n > 0)
                    .expect("--runs N (N >= 1)");
            }
            "--every" => every = it.next().and_then(|n| n.parse().ok()),
            _ => names.push(a.clone()),
        }
    }
    let dir = dir.map_or_else(melee_local_data::bench_dir, PathBuf::from);
    (dir, runs, names, every)
}

fn files() -> Files {
    let path = std::env::var("SSBM_DISC").expect("SSBM_DISC names the disc");
    Files {
        disc: Disc::open(&path).unwrap_or_else(|e| panic!("{path}: {e}")),
        cache: HashMap::new(),
    }
}

/// The float mode the matches play in: the console's, or Slippi Dolphin's with
/// `MELEE_BENCH_FP=slippi` (a Slippi replay's).
fn bench_fp() -> FpMode {
    if std::env::var("MELEE_BENCH_FP").is_ok_and(|v| v == "slippi") {
        FpMode::Slippi
    } else {
        FpMode::Hardware
    }
}

/// The simulation's thread: a deep stack, the float mode ([`bench_fp`]), raised priority.
fn on_sim_thread<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(move || {
            set_fp_mode(bench_fp());
            // `GEKKO_PORTABLE_FMA=1`: the portable fused multiply-add, to time against.
            gekko_fp::set_portable_fma(std::env::var_os("GEKKO_PORTABLE_FMA").is_some());
            #[cfg(windows)]
            crate::win::raise_thread_priority();
            f()
        })
        .unwrap()
        .join()
        .unwrap()
}

/// What this build is: the commit compiled into this `melee-bench` executable, and its
/// display-pass mode description.
fn version_for(pass: &str) -> String {
    let rev = env!("MELEE_BENCH_GIT_REV");
    format!(
        "melee-hd {rev} ({} build, one core, {:?}, {pass})",
        build_profile(),
        bench_fp()
    )
}

fn version() -> String {
    let pass = if state_only() {
        "state-only display pass"
    } else {
        "draws built"
    };
    version_for(pass)
}

/// The profile this executable was built with, its folder's name in the target folder
/// (`release`, which the speed targets are measured on, or `bench-dist`, the player's settings).
fn build_profile() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.file_name()?.to_str()?.to_owned()))
        .unwrap_or_else(|| "unknown".into())
}

pub fn main(args: &[String]) {
    let (dir, runs, mut names, _) = args_dir(args);
    if names.is_empty() {
        names = matches::MATCHES
            .iter()
            .map(|m| m.name.to_string())
            .collect();
    }
    println!("{}", crate::machine());
    println!("{}", version());
    println!();
    println!("| match | frames | runs (frames/s) | median frames/s | in sync |");
    println!("| --- | --- | --- | --- | --- |");
    on_sim_thread(move || {
        let mut files = files();
        for name in &names {
            let b = match Bench::open(&dir, name) {
                Ok(b) => b,
                Err(e) => {
                    println!(
                        "| {name} | — | — | — | no result: {} |",
                        e.replace('|', "/")
                    );
                    continue;
                }
            };
            let frames = i64::from(b.last) - i64::from(FIRST_FRAME) + 1;
            #[derive(Clone, Copy, Eq, PartialEq)]
            enum SyncOutcome {
                InSync,
                Desynced,
                Unchecked,
            }
            let mut speeds = Vec::new();
            let mut sync = Vec::new();
            let mut partial = None;
            for i in 0..runs {
                let r = run_once(&b, &mut files);
                eprintln!(
                    "{name} run {}: {:.1} frames/s over frames {FIRST_FRAME}..{} ({} ticks), {} frames checked, {}",
                    i + 1,
                    r.fps,
                    r.reached,
                    r.ticks,
                    r.checked,
                    match (&r.stopped, r.desync) {
                        (Some(s), _) => format!("stopped: {s}"),
                        (None, Some(f)) => format!("OUT OF SYNC from frame {f}"),
                        (None, None) if r.checked == 0 => "unchecked (0 frames)".into(),
                        (None, None) => "in sync".into(),
                    }
                );
                if !r.complete() {
                    partial = Some(r);
                    break;
                }
                speeds.push(r.fps);
                sync.push(if r.desync.is_some() {
                    SyncOutcome::Desynced
                } else if r.checked == 0 {
                    SyncOutcome::Unchecked
                } else {
                    SyncOutcome::InSync
                });
            }
            if let Some(r) = partial {
                // Not a result: how far it got.
                let why = r.stopped.clone().unwrap_or_default().replace('|', "/");
                println!(
                    "| {} | {frames} | — | — | no result: stopped at frame {} of {} ({} ticks{}): {} |",
                    b.name,
                    r.reached,
                    b.last,
                    r.ticks,
                    r.desync
                        .map_or(String::new(), |f| format!(", out of sync from frame {f}")),
                    why
                );
                continue;
            }
            let mut sorted = speeds.clone();
            sorted.sort_by(f64::total_cmp);
            let mid = sorted.len() / 2;
            let median = if sorted.len().is_multiple_of(2) {
                (sorted[mid - 1] + sorted[mid]) * 0.5
            } else {
                sorted[mid]
            };
            let all: Vec<String> = speeds.iter().map(|s| format!("{s:.0}")).collect();
            let desynced = sync.iter().filter(|&&s| s == SyncOutcome::Desynced).count();
            let unchecked = sync
                .iter()
                .filter(|&&s| s == SyncOutcome::Unchecked)
                .count();
            let in_sync = match (desynced, unchecked) {
                (0, 0) => "yes".to_owned(),
                (0, u) => format!("unchecked ({u} of {runs} runs unchecked)"),
                (d, 0) => format!("no ({d} of {runs} runs differ)"),
                (d, u) => format!("no ({d} of {runs} runs differ, {u} unchecked)"),
            };
            println!(
                "| {} | {frames} | {} | {median:.0} | {in_sync} |",
                b.name,
                all.join(", ")
            );
        }
    });
}

/// Ticks after a restore that the restore-and-ticks measurement runs (rollback's window).
const ROLLBACK_TICKS: usize = 8;

pub fn snapshots(args: &[String]) {
    let (dir, _, names, every) = args_dir(args);
    let name = names
        .first()
        .cloned()
        .unwrap_or_else(|| "fox-fox-fd".into());
    let every = every.unwrap_or(1000).max(1);
    println!("{}", crate::machine());
    println!("{}", version());
    println!();
    on_sim_thread(move || {
        let mut files = files();
        let b = match Bench::open(&dir, &name) {
            Ok(b) => b,
            Err(e) => {
                println!("{name}: {e}");
                return;
            }
        };
        let mut m = match catch_unwind(AssertUnwindSafe(|| b.start(&mut files))) {
            Ok(m) => m,
            Err(p) => {
                println!("{name}: stopped starting the match: {}", panic_text(&p));
                return;
            }
        };
        let mut device = Device(&b.replay);
        // The match's state every `every` ticks, as far as it runs.
        let mut kept: Vec<(u64, i32, Match)> = Vec::new();
        let mut ticks = 0u64;
        let stop = loop {
            if ticks > 0 && ticks.is_multiple_of(every) {
                kept.push((ticks, frame(&m), m.clone()));
            }
            match catch_unwind(AssertUnwindSafe(|| m.step_replay(&mut device))) {
                Ok(f) => {
                    ticks += 1;
                    let ended = f.ended;
                    m.recycle(f);
                    if ended || frame(&m) >= b.last {
                        break format!("the match's end at frame {}", frame(&m));
                    }
                }
                Err(p) => break format!("frame {} (tick {ticks}): {}", frame(&m), panic_text(&p)),
            }
        };
        println!("{name}: ran {ticks} ticks, to {stop}");
        println!();
        println!(
            "| tick (frame) | GObjs | joints | snapshot | snapshot allocs | clone | restore | restore allocs | restore + {ROLLBACK_TICKS} ticks | allocs per tick |"
        );
        println!("| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |");
        for (tick, f, snap) in &kept {
            let game = &snap.game;
            let (copy, allocs, bytes) = counted(|| (**game).clone());
            let size = std::mem::size_of::<Game>() + bytes;
            let clone_us = median_us(200, || {
                std::hint::black_box((**game).clone());
            });
            let mut diverged = snap.clone();
            let _ = catch_unwind(AssertUnwindSafe(|| {
                for _ in 0..ROLLBACK_TICKS {
                    let f = diverged.step_replay(&mut device);
                    diverged.recycle(f);
                }
            }));
            let mut target = copy.clone();
            let restore_us = crate::median_us_with_setup(
                50,
                &mut target,
                |t| t.clone_from(&diverged.game),
                |t| t.clone_from(std::hint::black_box(game.as_ref())),
            );
            target.clone_from(&diverged.game);
            let ((), restore_allocs, _) = counted(|| target.clone_from(game.as_ref()));
            // A restore, then the ticks after it: the rollback's work.
            let mut work = snap.clone();
            let mut tick_allocs = Vec::new();
            let rollback = catch_unwind(AssertUnwindSafe(|| {
                let us = median_us(5, || {
                    work.game.clone_from(game);
                    for _ in 0..ROLLBACK_TICKS {
                        let f = work.step_replay(&mut device);
                        work.recycle(std::hint::black_box(f));
                    }
                });
                work.game.clone_from(game);
                for _ in 0..ROLLBACK_TICKS {
                    let (f, n, _) = counted(|| work.step_replay(&mut device));
                    work.recycle(f);
                    tick_allocs.push(n);
                }
                us
            }));
            let (rollback, per_tick) = match rollback {
                Ok(us) => (
                    format!("{:.2} ms", us / 1e3),
                    format!(
                        "{} (max {})",
                        tick_allocs.iter().sum::<usize>() / ROLLBACK_TICKS,
                        tick_allocs.iter().max().unwrap_or(&0)
                    ),
                ),
                Err(p) => (format!("stopped: {}", panic_text(&p)), "—".into()),
            };
            println!(
                "| {tick} ({f}) | {} | {} | {:.2} MB | {allocs} | {clone_us:.1} µs | {restore_us:.1} µs | {restore_allocs} | {rollback} | {per_tick} |",
                game.world.gobjs.used(),
                game.objs.jobjs.pool.used(),
                size as f64 / 1e6,
            );
        }
    });
}

/// `melee-bench alloc-sites [--dir DIR] [--from TICK] [--ticks N] [--rollback] [--fp slippi]
/// [MATCH]`: plays the match (default `fox-fox-fd`; `DIR/MATCH.slp`, a Slippi replay too, which
/// `--fp slippi` plays in Slippi Dolphin's floating point) to tick `TICK` (default 4000), then
/// tallies where the next `N` ticks' allocations come from (default 20; `crate::allocs`).
pub fn alloc_sites(args: &[String]) {
    let mut from = 4000u64;
    let mut ticks = 20u64;
    let mut rollback = false;
    let mut fp = FpMode::Hardware;
    let mut rest = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--from" => from = it.next().and_then(|n| n.parse().ok()).expect("--from TICK"),
            "--ticks" => ticks = it.next().and_then(|n| n.parse().ok()).expect("--ticks N"),
            "--rollback" => rollback = true,
            "--fp" => {
                fp = match it.next().map(String::as_str) {
                    Some("slippi") => FpMode::Slippi,
                    Some("hardware") => FpMode::Hardware,
                    other => panic!("--fp slippi or hardware, not {other:?}"),
                }
            }
            _ => rest.push(a.clone()),
        }
    }
    let (dir, _, names, _) = args_dir(&rest);
    let name = names
        .first()
        .cloned()
        .unwrap_or_else(|| "fox-fox-fd".into());
    on_sim_thread(move || {
        set_fp_mode(fp);
        let mut files = files();
        let b = match Bench::open(&dir, &name) {
            Ok(b) => b,
            Err(e) => {
                println!("{name}: {e}");
                return;
            }
        };
        let mut m = b.start(&mut files);
        let mut device = Device(&b.replay);
        for _ in 0..from {
            let f = m.step_replay(&mut device);
            m.recycle(f);
        }
        // With `--rollback`, the stretch plays once, then again from its start's state
        // restored, and the second time is tallied.
        if rollback {
            let kept = m.game.clone();
            for _ in 0..ticks {
                let f = m.step_replay(&mut device);
                m.recycle(f);
            }
            m.game.clone_from(&kept);
        }
        // The engine ticks and the display passes apart.
        let mut tally: [BTreeMap<String, usize>; 2] = Default::default();
        let mut allocating = Vec::new();
        for i in 0..ticks {
            let ((mut f, render), t) = crate::allocs::sites(|| m.step_replay_tick(&mut device));
            if !t.is_empty() {
                allocating.push(from + i);
            }
            for (k, v) in t {
                *tally[0].entry(k).or_insert(0) += v;
            }
            if render {
                let (draws, t) = crate::allocs::sites(|| m.render());
                f.draws = draws;
                for (k, v) in t {
                    *tally[1].entry(k).or_insert(0) += v;
                }
            }
            m.recycle(f);
        }
        println!(
            "{name}: {} engine ticks allocate; the last {:?}",
            allocating.len(),
            &allocating[allocating.len().saturating_sub(8)..]
        );
        // A rollback's restore: the state from before 8 more ticks put back.
        let snap = m.game.clone();
        for _ in 0..ROLLBACK_TICKS {
            let f = m.step_replay(&mut device);
            m.recycle(f);
        }
        let ((), restore) = crate::allocs::sites(|| m.game.clone_from(&snap));
        let total: usize = restore.values().sum();
        println!("{name}: a restore after {ROLLBACK_TICKS} ticks: {total} allocations");
        let mut sites: Vec<(String, usize)> = restore.into_iter().collect();
        sites.sort_by_key(|a| std::cmp::Reverse(a.1));
        for (site, n) in sites.iter().take(30) {
            println!("{n:8}  {site}");
        }
        for (what, tally) in ["engine ticks", "display passes"].iter().zip(tally) {
            let total: usize = tally.values().sum();
            println!(
                "{name}: {what}, ticks {from} to {}: {total} allocations, {:.1} per tick",
                from + ticks,
                total as f64 / ticks as f64
            );
            let mut sites: Vec<(String, usize)> = tally.into_iter().collect();
            sites.sort_by_key(|a| std::cmp::Reverse(a.1));
            for (site, n) in sites.iter().take(40) {
                println!("{:8.1}  {site}", *n as f64 / ticks as f64);
            }
        }
    });
}

/// `melee-bench rollback-split [--dir DIR] [--at TICK | --every TICKS] [--runs N] [MATCH]`: the
/// rollback window taken apart. Plays the match (default `fox-marth-ps`) to tick `TICK` (default
/// 12,500), keeps its state, then `N` times (default 200) restores it and plays 8 ticks as
/// `snapshot-match` does, timing the restore and each tick's engine part and display pass
/// apart, and prints their medians. With `--every`, the states every `TICKS` ticks as far as
/// the match runs, a line each. With `PERF_CTL_FIFO` and `PERF_ACK_FIFO` set (Linux: `perf
/// record --control fifo:CTL,ACK -D -1`), a profile covers only the timed windows.
/// `MELEE_BENCH_ROLLBACK_DRAWS=last` or `none` makes the passes before the last, or all of them,
/// state-only ([`RollbackDraws`]).
pub fn rollback_split(args: &[String]) {
    let mut at = 12_500u64;
    let mut rest = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--at" => at = it.next().and_then(|n| n.parse().ok()).expect("--at TICK"),
            _ => rest.push(a.clone()),
        }
    }
    let runs = if rest.iter().any(|a| a == "--runs") {
        args_dir(&rest).1
    } else {
        200
    };
    let (dir, _, names, every) = args_dir(&rest);
    let every = every.map(|e| e.max(1));
    let name = names
        .first()
        .cloned()
        .unwrap_or_else(|| "fox-marth-ps".into());
    let draws = RollbackDraws::from_env();
    println!("{}", crate::machine());
    println!("{}", version_for(draws.banner()));
    on_sim_thread(move || {
        let mut files = files();
        let b = Bench::open(&dir, &name).unwrap_or_else(|e| panic!("{name}: {e}"));
        let mut m = b.start(&mut files);
        let mut device = Device(&b.replay);
        // The states measured: the one at `at`, or every `every` ticks while the match runs.
        let mut kept = Vec::new();
        let mut tick = 0u64;
        loop {
            if every.map_or(tick == at, |e| tick > 0 && tick.is_multiple_of(e)) {
                kept.push((tick, frame(&m), m.game.clone()));
            }
            if every.is_none() && tick >= at {
                break;
            }
            let f = m.step_replay(&mut device);
            tick += 1;
            let ended = f.ended;
            m.recycle(f);
            if ended || frame(&m) >= b.last {
                break;
            }
        }
        println!(
            "{name}: {runs} restores and {ROLLBACK_TICKS} ticks a state, {}",
            draws.describe()
        );
        if every.is_some() {
            println!(
                "| tick (frame) | restore | engine ticks | display passes | restore and {ROLLBACK_TICKS} ticks |"
            );
            println!("| --- | --- | --- | --- | --- |");
        }
        let mut ctl = PerfCtl::open();
        for (tick, f, state) in &kept {
            let w = measure_windows(&mut m, state, &mut device, runs, &mut ctl, draws);
            if every.is_some() {
                println!(
                    "| {tick} ({f}) | {:.1} µs | {:.1} µs | {:.1} µs | {:.2} ms |",
                    w.restore,
                    w.ticks.iter().sum::<f64>(),
                    w.passes.iter().sum::<f64>(),
                    w.total / 1e3
                );
                continue;
            }
            println!("{name}: tick {tick} (frame {f})");
            println!("| part | median µs |");
            println!("| --- | --- |");
            println!("| restore | {:.1} |", w.restore);
            for i in 0..ROLLBACK_TICKS {
                println!(
                    "| tick {} (frame {}): engine, display | {:.1}, {:.1} |",
                    tick + i as u64 + 1,
                    w.frames[i],
                    w.ticks[i],
                    w.passes[i]
                );
            }
            println!(
                "| engine ticks, display passes (medians summed) | {:.1}, {:.1} |",
                w.ticks.iter().sum::<f64>(),
                w.passes.iter().sum::<f64>()
            );
            println!("| restore and {ROLLBACK_TICKS} ticks | {:.1} |", w.total);
        }
    });
}

/// One state's rollback windows' medians, in microseconds: the restore, each tick's engine
/// part and display pass, and the whole window; and the frames the ticks played.
struct Windows {
    restore: f64,
    ticks: [f64; ROLLBACK_TICKS],
    passes: [f64; ROLLBACK_TICKS],
    total: f64,
    frames: [i32; ROLLBACK_TICKS],
}

/// `runs` rollback windows from `state` (after two to warm up), the profile enabled over each.
fn measure_windows(
    m: &mut Match,
    state: &Game,
    device: &mut Device<'_>,
    runs: usize,
    ctl: &mut Option<PerfCtl>,
    draws: RollbackDraws,
) -> Windows {
    let mut restore = Vec::with_capacity(runs);
    let mut ticks: Vec<Vec<f64>> = (0..ROLLBACK_TICKS)
        .map(|_| Vec::with_capacity(runs))
        .collect();
    let mut passes: Vec<Vec<f64>> = (0..ROLLBACK_TICKS)
        .map(|_| Vec::with_capacity(runs))
        .collect();
    let mut total = Vec::with_capacity(runs);
    let mut frames = [0i32; ROLLBACK_TICKS];
    for run in 0..runs + 2 {
        if let Some(c) = ctl.as_mut() {
            c.send("enable");
        }
        let (r, split, all) = rollback_window(m, state, device, &mut frames, draws);
        if let Some(c) = ctl.as_mut() {
            c.send("disable");
        }
        if run < 2 {
            continue;
        }
        restore.push(r);
        for (i, (t, p)) in split.into_iter().enumerate() {
            ticks[i].push(t);
            passes[i].push(p);
        }
        total.push(all);
    }
    let med = |v: &mut Vec<f64>| {
        v.sort_by(f64::total_cmp);
        v[v.len() / 2] * 1e6
    };
    Windows {
        restore: med(&mut restore),
        ticks: std::array::from_fn(|i| med(&mut ticks[i])),
        passes: std::array::from_fn(|i| med(&mut passes[i])),
        total: med(&mut total),
        frames,
    }
}

/// Which of a rollback window's display passes build their draws (`MELEE_BENCH_ROLLBACK_DRAWS`):
/// every one (`all`, the default, as `snapshot-match`'s do), only the last (`last`: a rollback
/// shows only the frame it ends on, the passes before it [`Display::state_only`]), or none
/// (`none`). For comparing what the draws cost; the targets are measured with `all`.
///
/// [`Display::state_only`]: melee_sim::hsd::display::Display::state_only
#[derive(Clone, Copy, PartialEq)]
enum RollbackDraws {
    All,
    Last,
    None,
}

impl RollbackDraws {
    fn from_env() -> RollbackDraws {
        match std::env::var("MELEE_BENCH_ROLLBACK_DRAWS").as_deref() {
            Ok("last") => RollbackDraws::Last,
            Ok("none") => RollbackDraws::None,
            Ok("all") | Err(_) => RollbackDraws::All,
            Ok(v) => panic!("MELEE_BENCH_ROLLBACK_DRAWS={v}: all, last or none"),
        }
    }

    fn banner(self) -> &'static str {
        match self {
            RollbackDraws::All => "draws built",
            RollbackDraws::Last => "last pass draws built",
            RollbackDraws::None => "state-only display pass",
        }
    }

    fn describe(self) -> &'static str {
        match self {
            RollbackDraws::All => "the display passes building their draws as snapshot-match's do",
            RollbackDraws::Last => {
                "the last display pass building its draws, the others state-only"
            }
            RollbackDraws::None => "every display pass state-only",
        }
    }

    /// Whether pass `i` of a window builds its draws.
    fn builds(self, i: usize) -> bool {
        match self {
            RollbackDraws::All => true,
            RollbackDraws::Last => i + 1 == ROLLBACK_TICKS,
            RollbackDraws::None => false,
        }
    }
}

/// One rollback window: `kept` restored into `m`, then [`ROLLBACK_TICKS`] ticks with their display
/// passes; the restore's time, each tick's engine part's and display pass's, and the whole's, in
/// seconds. A function of its own, so a sampled profile can keep the windows' samples alone.
#[inline(never)]
fn rollback_window(
    m: &mut Match,
    kept: &Game,
    device: &mut Device<'_>,
    frames: &mut [i32; ROLLBACK_TICKS],
    draws: RollbackDraws,
) -> (f64, [(f64, f64); ROLLBACK_TICKS], f64) {
    let t0 = Instant::now();
    (*m.game).clone_from(kept);
    let r = t0.elapsed().as_secs_f64();
    let mut split = [(0.0, 0.0); ROLLBACK_TICKS];
    for (i, (s, fr)) in split.iter_mut().zip(frames).enumerate() {
        let a = Instant::now();
        let (mut f, render) = m.step_replay_tick(device);
        let b = Instant::now();
        if render {
            m.game.objs.display.state_only = !draws.builds(i);
            f.draws = m.render();
        }
        let c = Instant::now();
        m.recycle(std::hint::black_box(f));
        *s = ((b - a).as_secs_f64(), (c - b).as_secs_f64());
        *fr = frame(m);
    }
    (r, split, t0.elapsed().as_secs_f64())
}

/// `perf record --control`'s FIFOs, from `PERF_CTL_FIFO` and `PERF_ACK_FIFO`.
struct PerfCtl {
    ctl: std::fs::File,
    ack: std::io::BufReader<std::fs::File>,
}

impl PerfCtl {
    fn open() -> Option<PerfCtl> {
        let c = std::env::var("PERF_CTL_FIFO").ok()?;
        let a = std::env::var("PERF_ACK_FIFO").ok()?;
        Some(PerfCtl {
            ctl: std::fs::OpenOptions::new()
                .write(true)
                .open(c)
                .expect("PERF_CTL_FIFO"),
            ack: std::io::BufReader::new(std::fs::File::open(a).expect("PERF_ACK_FIFO")),
        })
    }

    fn send(&mut self, cmd: &str) {
        use std::io::{BufRead, Write};
        writeln!(self.ctl, "{cmd}").expect("perf's control FIFO");
        self.ctl.flush().expect("perf's control FIFO");
        let mut l = String::new();
        self.ack.read_line(&mut l).expect("perf's ack FIFO");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The launcher's Special Melee matches (`Settings::vs_special`, each mode's VS entry)
    /// start with the fields the oracle generator's special set gives the modes
    /// (`matches::Special`), so the oracle's matches play the launcher's modes.
    #[test]
    fn special_modes_start_as_the_generators() {
        use crate::matches::{self, Size, Speed};
        use melee_sim::game::gm::vs_mode::{GamePrefs, GameRules, Special};
        use melee_sim::game::vs_match::Player;
        for m in matches::special_set() {
            let s = m.special;
            let mode = match (s.size, s.speed) {
                _ if m.name.contains("mix") || s.stamina_short => continue,
                (Size::Tiny, _) => Special::Tiny,
                (Size::Giant, _) => Special::Giant,
                (_, Speed::SlowMo) => Special::SlowMo,
                (_, Speed::Lightning) => Special::Lightning,
                _ if s.stamina => Special::Stamina,
                _ if s.sudden_death => Special::SuperSuddenDeath,
                _ if s.invisible => Special::Invisible,
                _ if s.single_button => Special::SingleButton,
                _ if s.fixed_camera => Special::FixedCamera,
                _ => panic!("{}: no mode", m.name),
            };
            let theirs = Settings::from_game_info(&m.start_data(), m.seed).start;
            let players: Vec<Player> = (m.players.iter().enumerate())
                .map(|(i, p)| Player {
                    character: p.character,
                    costume: p.costume,
                    port: i as u8,
                    kind: 0,
                    cpu_level: 0,
                    team: i as u8,
                })
                .collect();
            let (stocks, minutes) = match m.rules {
                matches::Rules::Stock { stocks, time_limit } => (stocks, (time_limit / 60) as u8),
                matches::Rules::Time { time_limit } => (0, (time_limit / 60) as u8),
                matches::Rules::Coin { .. } => unreachable!(),
            };
            let rules = GameRules::vs(stocks, minutes);
            let ours = Settings::vs_special(
                m.stage,
                &players,
                &rules,
                &GamePrefs::items_off(),
                Some(mode),
            );
            assert_eq!(ours.game_mode, mode.game_mode());
            let (a, b) = (&ours.start.rules, &theirs.rules);
            let rules_of = |r: &melee_sim::game::structs::StartMeleeRules| {
                (
                    r.game_speed.to_bits(),
                    r.single_button,
                    r.on_unpause_override,
                    r.on_match_start,
                    r.match_kind,
                    r.timer_enabled,
                    r.is_stock,
                    r.damage_display_kos,
                    r.shows_score,
                    r.is_vs,
                )
            };
            assert_eq!(rules_of(a), rules_of(b), "{}: the rules", m.name);
            for (i, (a, b)) in ours.start.players.iter().zip(&theirs.players).enumerate() {
                let of = |p: &melee_sim::game::structs::PlayerInitData| {
                    (
                        p.model_scale.to_bits(),
                        p.attack_ratio.to_bits(),
                        p.defense_ratio.to_bits(),
                        p.sfx_size,
                        p.damage1,
                        p.vs_invisible,
                        p.stamina,
                        p.hp,
                        if s.stamina && i < 4 { p.stocks } else { 0 },
                    )
                };
                assert_eq!(of(a), of(b), "{}: player {i}", m.name);
            }
        }
    }

    /// The matches the check replays: the benchmark matches that play to their ends.
    /// Pokémon Stadium's stretch has a transformation load (tick 3810) and its screen's text.
    const MATCHES: [&str; 5] = [
        "fox-fox-fd",
        "fox-marth-fd",
        "fox-marth-bf",
        "fox-marth-ps",
        "ganon-captain-fd",
    ];

    /// The stretch each match replays: from a state kept at the first tick to the last.
    const FROM: u64 = 1000;
    const TO: u64 = 4600;

    /// A restore of the materials gives the compiled TEVs too long to hold inline the heap
    /// storage of those it drops or that fit inline (`MObjs::clone_from`), so it allocates none
    /// for them; and a snapshot copies the inline ones without allocating.
    #[test]
    fn materials_restore_long_tevs_into_spares() {
        use melee_sim::hsd::mobj::{MObj, MObjs};
        use melee_sim::hsd::texp::{STAGES_INLINE, TevDesc, TevStage};
        let tev = |n: u32| {
            let mut t = TevDesc::default();
            t.stages.extend((0..n).map(|stage| TevStage {
                desc: melee_sim::hsd::texp::tev::HsdTevDesc {
                    stage,
                    ..Default::default()
                },
                tobj: None,
            }));
            Some(t)
        };
        let long = STAGES_INLINE as u32 + 2;
        let state = |a: Option<TevDesc>, b: Option<TevDesc>| {
            let mut m = MObjs::default();
            m.pool.alloc(MObj {
                tev: a,
                ..MObj::default()
            });
            m.pool.alloc(MObj {
                tev: b,
                ..MObj::default()
            });
            m
        };
        // A short TEV where the source has a long one, and a long one the source hasn't.
        let ours = state(tev(2), tev(long));
        let theirs = state(tev(long), None);
        // The pool's own storage, which every copy of two slots allocates.
        let empty = state(None, None);
        let (_, slots, _) = counted(|| empty.clone());
        let (copy, n, _) = counted(|| ours.clone());
        assert_eq!(n, slots + 1, "the long TEV's storage");
        let mut target = copy;
        target.spare_stages.reserve_exact(256);
        let ((), n, _) = counted(|| target.clone_from(&theirs));
        assert_eq!(n, 0, "a restore's allocations");
        assert_eq!(target.pool[0].tev, theirs.pool[0].tev);
        assert_eq!(target.pool[1].tev, None);
        // A long TEV where the source's fits inline gives its storage up to the spares, where
        // a later long list (here another slot's, restored) finds it.
        let mut target = state(tev(long), None);
        target.spare_stages.reserve_exact(256);
        let short_both = state(tev(2), tev(2));
        let long_second = state(tev(2), tev(long));
        let ((), n, _) = counted(|| target.clone_from(&short_both));
        assert_eq!(n, 0, "a restore's allocations");
        assert!(!target.pool[0].tev.as_ref().unwrap().stages.spilled());
        assert_eq!(target.spare_stages.len(), 1);
        let ((), n, _) = counted(|| target.clone_from(&long_second));
        assert_eq!(n, 0, "the next restore's allocations");
        assert_eq!(target.pool[1].tev, long_second.pool[1].tev);
        // A snapshot of short TEVs only allocates the slots' storage.
        let short = state(tev(2), tev(STAGES_INLINE as u32));
        let (_, n, _) = counted(|| short.clone());
        assert_eq!(n, slots);
    }

    /// A match whose codes lay the heap out as playback does (`matches::PLAYBACK_LAYOUT`, the
    /// layout code) names the address the allocator model gives its first fighter when its
    /// replay plays back, and ssbm-rs's recording run gave every fighter the model's address
    /// (its state trace of the match's start, where there is one), so the recording, Dolphin
    /// and playback give the fighters the same addresses.
    #[test]
    fn playback_layouts_are_the_models() {
        if std::env::var("SSBM_DISC").is_err() {
            melee_local_data::skip!("no SSBM_DISC: skipping");
            return;
        }
        let dir =
            std::env::var_os("BENCH_DIR").map_or_else(melee_local_data::bench_dir, PathBuf::from);
        for &(name, first) in crate::matches::PLAYBACK_LAYOUT {
            let d = dir.clone();
            let modelled: Vec<u32> = on_sim_thread(move || {
                let mut files = files();
                let b = Bench::open(&d, name).expect("a benchmark match");
                let m = b.start(&mut files);
                m.game.ft.addresses.values().copied().collect()
            });
            assert_eq!(
                modelled.first(),
                Some(&first),
                "{name}: the allocator model's first fighter against its codes' layout"
            );
            let trace = crate::sync::start_trace_path(&dir, name);
            match crate::sync::traced_fighters(&trace) {
                Some(traced) => {
                    assert_eq!(
                        traced,
                        modelled,
                        "{name}: the recording run's fighters ({}) against the allocator model's",
                        trace.display()
                    );
                }
                None => eprintln!(
                    "no start trace of {name} ({}): not compared",
                    trace.display()
                ),
            }
        }
    }

    /// The "no allocations" target (`docs/performance.md`): each match played to `TO`, its
    /// state at `FROM` restored (a rollback), and every engine tick from there to `TO` played
    /// again with its display pass, its draws built and the frame given back as the player
    /// does, counting allocations: the restore, each tick and each pass make none.
    #[test]
    fn ticks_and_restores_dont_allocate() {
        // The matches are the repository's (`BENCH_DIR` overrides); their start traces are
        // ssbm-rs's.
        let dir =
            std::env::var_os("BENCH_DIR").map_or_else(melee_local_data::bench_dir, PathBuf::from);
        if std::env::var("SSBM_DISC").is_err() {
            melee_local_data::skip!("no SSBM_DISC: skipping");
            return;
        }
        let mut failures = Vec::new();
        let mut checked = 0usize;
        for name in MATCHES {
            let trace = crate::sync::start_trace_path(&dir, name);
            if !trace.exists() {
                melee_local_data::skip!(
                    "no start trace of {name} ({}): skipping it",
                    trace.display()
                );
                continue;
            }
            checked += 1;
            let dir = dir.clone();
            failures.extend(on_sim_thread(move || rollback_allocations(&dir, name)));
        }
        eprintln!("checked zero-allocation rollback across {checked} match(es)");
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// The match played to `TO`, its state at `FROM` restored and the ticks from there played
    /// again: the restore and each tick or display pass that allocated.
    fn rollback_allocations(dir: &Path, name: &str) -> Vec<String> {
        let mut files = files();
        let b = Bench::open(dir, name).expect("a benchmark match");
        let mut m = b.start(&mut files);
        let mut device = Device(&b.replay);
        let mut kept = None;
        for t in 0..TO {
            if t == FROM {
                kept = Some(m.game.clone());
            }
            let f = m.step_replay(&mut device);
            m.recycle(f);
        }
        let kept = kept.expect("the match ran to the kept state");
        let ((), restore, _) = counted(|| m.game.clone_from(&kept));
        let mut failures = Vec::new();
        if restore != 0 {
            failures.push(format!("{name}: the restore made {restore} allocations"));
        }
        for t in FROM..TO {
            let ((mut f, render), n, _) = counted(|| m.step_replay_tick(&mut device));
            if n != 0 {
                failures.push(format!("{name}: tick {t} made {n} allocations"));
            }
            if render {
                let (draws, n, _) = counted(|| m.render());
                if n != 0 {
                    failures.push(format!(
                        "{name}: tick {t}'s display pass made {n} allocations"
                    ));
                }
                f.draws = draws;
            }
            m.recycle(f);
        }
        failures
    }

    /// The player's launcher starts an items-on match as the VS menus do (`Settings::vs_items`
    /// with `GamePrefs::items`, the item switch's entries), and the oracle's generator writes
    /// an items match's start data with `Items::only`. The generator's equivalent match, the
    /// switch's kinds with the capsule, box, barrel and egg the menus can't turn off, starts with
    /// the same item state: frequency, kinds, the spawner's tables and its first countdown.
    #[test]
    fn player_items_start_as_the_generators() {
        use crate::matches::{self, Control, Items, Rules};
        use melee_sim::game::gm::vs_mode::{GamePrefs, ITEM_SWITCH_KINDS, NO_ITEM_KIND};
        use melee_sim::game::vs_match::Player;
        if std::env::var("SSBM_DISC").is_err() {
            melee_local_data::skip!("no SSBM_DISC: skipping");
            return;
        }
        on_sim_thread(|| {
            let mut files = files();
            let every: Vec<u8> = (ITEM_SWITCH_KINDS.iter().copied())
                .filter(|&k| k != NO_ITEM_KIND)
                .collect();
            let cases: [(i8, Vec<u8>); 4] = [
                (matches::FREQ_HIGH, vec![0x06, 0x22]),
                (0, every),
                (matches::FREQ_VERY_HIGH, vec![0x15]),
                (2, vec![0x08, 0x09, 0x12]),
            ];
            for (n, (freq, kinds)) in cases.into_iter().enumerate() {
                let seed = 0x1234_0000 + n as u32;
                let stage = [matches::FINAL_DESTINATION, matches::POKEMON_STADIUM][n % 2];
                let mut with_containers = vec![0, 1, 2, 3];
                with_containers.extend(&kinds);
                let generated = matches::Match {
                    name: "items-equivalent".into(),
                    stage,
                    players: vec![
                        matches::Player {
                            character: matches::FOX,
                            costume: 0,
                            team: None,
                            control: Control::Human,
                        },
                        matches::Player {
                            character: matches::MARTH,
                            costume: 0,
                            team: None,
                            control: Control::Human,
                        },
                    ]
                    .into(),
                    seed,
                    rules: Rules::Stock {
                        stocks: 4,
                        time_limit: 480,
                    },
                    items: Items::only(freq, &with_containers),
                    special: matches::Special::NONE,
                };
                let theirs = Settings::from_game_info(&generated.start_data(), seed);
                let players: Vec<Player> = [matches::FOX, matches::MARTH]
                    .iter()
                    .enumerate()
                    .map(|(i, &c)| Player {
                        character: c,
                        costume: 0,
                        port: i as u8,
                        kind: 0,
                        cpu_level: 0,
                        team: i as u8,
                    })
                    .collect();
                let prefs = GamePrefs::items(freq as u8, |k| kinds.contains(&k));
                let mut ours = Settings::vs_items(stage, &players, 4, 8, &prefs);
                ours.seed = seed;
                let (a, b) = (&ours.start.rules, &theirs.start.rules);
                assert_eq!(a.item_freq, b.item_freq, "case {n}: the frequency");
                assert_eq!(a.item_switch, b.item_switch, "case {n}: the kinds");
                let ours = Match::start(&ours, &mut |name| files.load(name));
                let theirs = Match::start(&theirs, &mut |name| files.load(name));
                let (a, b) = (&ours.game.it.spawn, &theirs.game.it.spawn);
                assert_eq!(a, b, "case {n}: the spawner");
                assert!(a.spawner.timer > 0 && a.spawner.table.total > 0, "case {n}");
            }
        });
    }
}
