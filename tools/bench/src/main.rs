//! melee-hd's performance measurements, logged in `docs/performance.md`.
//!
//! `melee-bench snapshot CALL...`: imports a real game state from each of ssbm-rs's saved
//! calls and measures a rollback snapshot of it: its size (the `Game` value plus everything
//! it owns on the heap), how long a snapshot (`clone`) and a restore (`clone_from`) take
//! (median of 5 runs of 200 each), and how many allocations each makes.
//!
//! `melee-bench codes DIR`: writes the Gecko codes that boot into each benchmark match
//! (`matches.rs`); `oracle-codes DIR` the same for the oracle's CPU matches, and
//! `oracle-sets DIR [SET|NAME...]` for milestone 4's oracle sets (items, stages, CPUs), with a
//! line per match for `make-oracle.sh`.
//!
//! `melee-bench dolphin ...`: Dolphin's speed on the benchmark matches (`dolphin.rs`).
//!
//! `melee-bench native ...`: melee-hd's speed on the same matches, natively on one core, and
//! `melee-bench snapshot-match ...`: snapshots of a match's states as it plays, and
//! `rollback-split ...`: one state's restore and 8 ticks taken apart (`native.rs`).
//!
//! `melee-bench corpus ...`: replays played to their ends under the Slippi ruleset's rules, or
//! their own, reporting every stop (`corpus.rs`).
//!
//! `melee-bench player ...`: the player's rendering speed in its window, frames a second and
//! the GPU's time by stage (`player.rs`).

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::time::Instant;

use melee_capture::import::Importer;
use melee_capture::{Capture, DataMap, find_archives};
use melee_data::archive::Archives;
use melee_data::disc::Disc;
use melee_sim::game::state::Game;

mod allocs;
mod corpus;
#[cfg(any(windows, target_os = "linux"))]
mod dolphin;
mod gecko_words;
#[cfg(target_os = "linux")]
mod linux;
mod matches;
mod native;
#[cfg(windows)]
mod player;
#[cfg(test)]
mod ruleset_tests;
mod search;
mod sync;
#[cfg(windows)]
mod win;

/// Counts allocations and allocated bytes, so a clone's heap size and a tick's allocations can
/// be measured. The counts are per thread: a test counting one thread's work isn't disturbed by
/// tests running beside it (the simulation runs on one thread, so nothing it does is missed).
struct Counting;

thread_local! {
    // `const`-initialized and without `Drop`, so they are plain thread-local storage: touching
    // them never allocates (which would recurse into the allocator) or registers a destructor,
    // and they stay usable while a thread is being torn down.
    static ALLOCS: Cell<usize> = const { Cell::new(0) };
    static BYTES: Cell<usize> = const { Cell::new(0) };
}

/// Counts an allocation of `bytes` on this thread.
fn count(bytes: usize) {
    if allocs::inside() {
        return;
    }
    // `try_with`: an allocation can't panic, even if the storage were ever gone.
    let _ = ALLOCS.try_with(|a| a.set(a.get().wrapping_add(1)));
    let _ = BYTES.try_with(|b| b.set(b.get().wrapping_add(bytes)));
    allocs::sample();
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count(new_size.saturating_sub(layout.size()));
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// Allocations and bytes `f` makes on this thread.
fn counted<T>(f: impl FnOnce() -> T) -> (T, usize, usize) {
    let (a, b) = (ALLOCS.with(Cell::get), BYTES.with(Cell::get));
    let out = f();
    (
        out,
        ALLOCS.with(Cell::get).wrapping_sub(a),
        BYTES.with(Cell::get).wrapping_sub(b),
    )
}

/// This machine, for the record: processor, cores, memory and Windows version.
fn machine() -> String {
    let ps = |cmd: &str| {
        std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", cmd])
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .unwrap_or_default()
    };
    let cpu = ps("(Get-CimInstance Win32_Processor).Name");
    let cores = ps("(Get-CimInstance Win32_Processor).NumberOfCores");
    let ram = ps("[math]::Round((Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory / 1GB)");
    let os = ps(
        "(Get-CimInstance Win32_OperatingSystem).Caption + ' ' + (Get-CimInstance Win32_OperatingSystem).Version",
    );
    format!("Machine: {cpu} ({cores} cores), {ram} GB RAM, {os}")
}

/// The median over 5 runs of the mean time of `n` calls of `f`, in microseconds.
fn median_us(n: u32, mut f: impl FnMut()) -> f64 {
    let mut runs: Vec<f64> = (0..5)
        .map(|_| {
            let t = Instant::now();
            for _ in 0..n {
                f();
            }
            t.elapsed().as_secs_f64() * 1e6 / f64::from(n)
        })
        .collect();
    runs.sort_by(f64::total_cmp);
    runs[2]
}

/// Like [`median_us`], running an untimed `setup` on `state` before each timed call of `f`.
fn median_us_with_setup<T>(
    n: u32,
    state: &mut T,
    mut setup: impl FnMut(&mut T),
    mut f: impl FnMut(&mut T),
) -> f64 {
    let mut runs: Vec<f64> = (0..5)
        .map(|_| {
            let mut total = std::time::Duration::ZERO;
            for _ in 0..n {
                setup(state);
                let t = Instant::now();
                f(state);
                total += t.elapsed();
            }
            total.as_secs_f64() * 1e6 / f64::from(n)
        })
        .collect();
    runs.sort_by(f64::total_cmp);
    runs[2]
}

fn snapshot(paths: &[String]) {
    let disc = Disc::open(std::env::var("SSBM_DISC").expect("SSBM_DISC")).unwrap();
    println!(
        "| capture | GObjs | joints | snapshot | snapshot allocs | clone | restore | restore allocs |"
    );
    println!("| --- | --- | --- | --- | --- | --- | --- | --- |");
    for path in paths {
        let cap = Capture::read(path.as_ref());
        let mut archives = Archives::default();
        let loaded = find_archives(&cap.call.mem1, &disc, &mut archives);
        let data = DataMap { loaded };
        let mut imp = Importer::new(&cap, &data);
        imp.world();
        imp.stage();
        imp.ids();
        let game: Game = *imp.game;
        let (copy, allocs, bytes) = counted(|| game.clone());
        let size = std::mem::size_of::<Game>() + bytes;
        let clone_us = median_us(200, || {
            std::hint::black_box(game.clone());
        });
        // Reset `target` to a diverged state before each timed restore so `#[clone_from(if_changed)]`
        // fields actually restore instead of short-circuiting on an already-identical target.
        let mut diverged = copy.clone();
        diverged.scene = Default::default();
        diverged.camera = Default::default();
        diverged.vs = Default::default();
        diverged.objs.jobjs.pool = Default::default();
        diverged.world.gobjs = Default::default();
        let mut target = copy.clone();
        let restore_us = median_us_with_setup(
            50,
            &mut target,
            |t| t.clone_from(&diverged),
            |t| t.clone_from(std::hint::black_box(&game)),
        );
        target.clone_from(&diverged);
        let ((), restore_allocs, _) = counted(|| target.clone_from(&game));
        let name = std::path::Path::new(path)
            .file_name()
            .unwrap()
            .to_string_lossy();
        println!(
            "| {name} | {} | {} | {:.2} MB | {allocs} | {clone_us:.1} µs | {restore_us:.1} µs | {restore_allocs} |",
            game.world.gobjs.used(),
            game.objs.jobjs.pool.used(),
            size as f64 / 1e6,
        );
    }
}

/// Writes each benchmark match's Gecko codes as `DIR/NAME.ini`.
fn codes(dir: &str) {
    write_codes(dir, matches::MATCHES);
}

/// Writes `list`'s Gecko codes as `DIR/NAME.ini`.
fn write_codes(dir: &str, list: &[matches::Match]) {
    std::fs::create_dir_all(dir).unwrap_or_else(|e| panic!("{dir}: {e}"));
    for m in list {
        let path = std::path::Path::new(dir).join(format!("{}.ini", m.name));
        std::fs::write(&path, m.ini()).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        println!("{}", path.display());
    }
}

/// Writes the Gecko codes of the oracle sets' matches `names` picks (whole sets or single
/// matches, every set if none) as `DIR/NAME.ini`, and prints a line per match for
/// `make-oracle.sh`: its name, the ports `BENCH_AI` plays (`-` for none), the video fields its
/// runs need, and whether every player is human (so `BENCH_PADS` can check it).
fn oracle_sets(dir: &str, names: &[String]) -> std::process::ExitCode {
    let list = match matches::select(names) {
        Ok(list) => list,
        Err(e) => {
            eprintln!("{e}; sets: {}", set_names());
            return std::process::ExitCode::FAILURE;
        }
    };
    if let Some(e) = list.iter().find_map(|m| m.check().err()) {
        eprintln!("{e}");
        return std::process::ExitCode::FAILURE;
    }
    std::fs::create_dir_all(dir).unwrap_or_else(|e| panic!("{dir}: {e}"));
    for m in &list {
        let path = std::path::Path::new(dir).join(format!("{}.ini", m.name));
        std::fs::write(&path, m.ini()).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let script = m.script().map(|bytes| {
            let path = std::path::Path::new(dir).join(format!("{}.script.slp", m.name));
            std::fs::write(&path, bytes).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        });
        let ai: Vec<String> = m.human_ports().iter().map(usize::to_string).collect();
        let ai = if ai.is_empty() {
            "-".into()
        } else {
            ai.join(",")
        };
        println!(
            "{}\t{ai}\t{}\t{}\t{}",
            m.name,
            m.fields(),
            if m.humans_only() { "pads" } else { "-" },
            if script.is_some() { "script" } else { "-" }
        );
    }
    std::process::ExitCode::SUCCESS
}

fn set_names() -> String {
    matches::SETS
        .iter()
        .map(|(name, set)| format!("{name} ({})", set().len()))
        .collect::<Vec<_>>()
        .join(", ")
}

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // The simulation recurses as the original does (joint trees), and the commands keep the game's
    // state on the stack: a deep stack, as the oracle's.
    std::thread::Builder::new()
        .stack_size(512 << 20)
        .spawn(move || run(args))
        .unwrap()
        .join()
        .unwrap()
}

fn run(args: Vec<String>) -> std::process::ExitCode {
    match args.first().map(String::as_str) {
        Some("oracle-sets") if args.len() >= 2 => return oracle_sets(&args[1], &args[2..]),
        Some("snapshot") => snapshot(&args[1..]),
        Some("codes") if args.len() == 2 => codes(&args[1]),
        Some("oracle-codes") if args.len() == 2 => write_codes(&args[1], matches::ORACLE_MATCHES),
        #[cfg(any(windows, target_os = "linux"))]
        Some("dolphin") => dolphin::main(&args[1..]),
        Some("native") => native::main(&args[1..]),
        Some("corpus") => corpus::main(&args[1..]),
        Some("seed-search") => return search::main(&args[1..]),
        Some("record-match") => return search::record(&args[1..]),
        #[cfg(windows)]
        Some("player") => return player::main(&args[1..]),
        Some("snapshot-match") => native::snapshots(&args[1..]),
        Some("alloc-sites") => native::alloc_sites(&args[1..]),
        Some("rollback-split") => native::rollback_split(&args[1..]),
        #[cfg(windows)]
        Some("symbolize") => {
            let rvas: Vec<u64> = args[1..]
                .iter()
                .map(|a| {
                    u64::from_str_radix(a.trim_start_matches("0x"), 16).expect("an RVA in hex")
                })
                .collect();
            for (rva, name) in rvas.iter().zip(win::symbolize(&rvas)) {
                println!("{rva:#x}	{}", name.unwrap_or_else(|| "?".into()));
            }
        }
        _ => {
            eprintln!(
                "melee-bench snapshot CALL... | codes DIR | oracle-codes DIR | oracle-sets DIR [SET|NAME...] | dolphin [--dir DIR] [--runs N] [--calibrate] [MATCH...]              | native [--dir DIR] [--runs N] [MATCH...] | snapshot-match [--dir DIR] [--every TICKS] [MATCH] | corpus [--rules slippi|own] [--heap rules|off|on] [--fp slippi|hardware|own] [--jobs N] [--ticks N] [--list FILE]... [PATH...] \
                 | alloc-sites [--dir DIR] [--from TICK] [--ticks N] [--rollback] [--fp slippi] [MATCH] | rollback-split [--dir DIR] [--at TICK | --every TICKS] [--runs N] [MATCH] | player [--matches fd,fod,gb,ps] [--scales 1,3,5] [...]              | seed-search MATCH FROM COUNT [--jobs N] [--codes REPLAY.slp] [--record DIR] [--watch KIND[:STATE]|caught]... | record-match MATCH OUT.slp [--codes REPLAY.slp]"
            );
            return std::process::ExitCode::from(2);
        }
    }
    std::process::ExitCode::SUCCESS
}
