//! Ports checked against ssbm-rs from real game states: every saved call of a function in a
//! capture directory (`NAME-call*.call`, from ssbm-rs's `CAPTURE=DIR CAPTURE_FUNCS=NAME`) is
//! imported into melee-sim, run on both sides from the same state, and the whole state compared
//! afterwards. A call our port can't finish because it reaches a function no port covers yet
//! (`game::code` panics naming it) is counted as skipped, never as compared.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::fp::{FpMode, set_fp_mode};
use melee_capture::compare::Comparer;
use melee_capture::import::{Importer, Maps};
use melee_capture::{Capture, DataMap, DiscIndex, find_archives_after, find_archives_in};
use melee_data::archive::Archives;
use melee_sim::game::state::Running;
use ssbm_rt::capture::Call;

use crate::{MODES, disc_index, reference, run_capture};

/// What ran on our side: the imported game, the maps from ssbm-rs's addresses to our handles,
/// and the call (its registers hold the arguments). Returns what the function returns, which
/// is compared with the reference's r3 or f1.
pub type Ours<'a> = dyn Fn(&mut Running, &Maps, &Call) -> Ret + Sync + 'a;

/// How a call's run says it can't compare: a panic starting with this skips the call, as an
/// unported function does.
pub const SKIP: &str = "skip: ";

/// A function's result.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ret {
    Nothing,
    /// In r3.
    Int(u32),
    /// In f1, as the register holds it.
    Float(f64),
    /// An effect, a generator or null in r3 (`efSync_Spawn`'s `void*`), paired by the
    /// comparison.
    Spawned(melee_sim::game::ef::Spawned),
}

/// How a set of saved calls went.
#[derive(Clone, Debug, Default)]
pub struct Report {
    pub compared: usize,
    /// The calls that compared clean, with the function they ran (a prepare may change it).
    pub clean: Vec<(PathBuf, u32)>,
    /// Calls that reached an unported function, with what it was.
    pub skipped: Vec<(String, String)>,
    pub failed: Vec<String>,
}

/// The saved calls of `func` in `dir` (files or its pack's), sorted, or none when the
/// directory isn't there.
pub fn saved_calls(dir: &str, func: &str) -> Vec<PathBuf> {
    let prefix = format!("{func}-call");
    let mut v = melee_capture::pack::call_files(dir);
    v.retain(|p| {
        p.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with(&prefix))
    });
    v
}

/// Checks `ours` against the reference on every saved call of `func` in `dir`, in both float
/// modes. Fails on any difference, any panic other than reaching an unported function, and
/// when fewer than `min_compared` calls (per mode) were compared. Skips without `SSBM_DISC` or
/// without the directory.
pub fn check_calls(dir: &str, func: &str, min_compared: usize, ours: &Ours) {
    check_calls_with(dir, func, min_compared, &|_, _| {}, ours);
}

/// Changes a saved call before both sides run it: its function (`call.addr`, to run a callee
/// from its caller's state), registers or memory, so branches real calls rarely take run
/// from real states. Gets the call's index among the directory's calls, to vary inputs.
pub type Prepare<'a> = dyn Fn(&mut Call, usize) + Sync + 'a;

/// [`check_calls`], with each call changed by `prepare` first.
pub fn check_calls_with(
    dir: &str,
    func: &str,
    min_compared: usize,
    prepare: &Prepare,
    ours: &Ours,
) {
    check_calls_in(dir, func, min_compared, prepare, &Setup::default(), ours);
}

/// What a check's reference needs besides ssbm-rs's ports: functions both sides stand
/// something in for (each address with what it returns in r3), and a Slippi replay whose
/// device answers what the calls ask (`ssbm_slippi::install`).
#[derive(Default)]
pub struct Setup<'a> {
    pub stubs: &'a [(u32, Option<u32>)],
    pub replay: Option<&'a ssbm_slippi::Replay>,
    /// The reference's hardware registers take writes and read 0, for code that draws: the
    /// GX commands it writes to the write-gather pipe are the presentation's.
    pub gx: bool,
    /// Functions the reference runs as their machine code in the call's memory, by address:
    /// those a player's Gecko code ([`apply_code`]) patches, which no port of ssbm-rs's has.
    pub original: &'a [u32],
}

/// Where [`apply_code`] puts `C2` codes' instructions: the code handler's area, which the game
/// leaves alone.
pub const CODE_AREA: u32 = 0x8000_1800;

/// Applies a Gecko code (its lines) to a saved call's memory, as Slippi's playback applies a
/// replay's: an `04` code's word at its address, a `C2` code's instructions at `at` with their
/// last word a branch back past its address, and a branch to them there. Returns the address
/// after the instructions, for the next code.
pub fn apply_code(call: &mut Call, lines: &[(u32, u32)], at: u32) -> u32 {
    let branch = |from: u32, to: u32| 0x4800_0000 | (to.wrapping_sub(from) & 0x03FF_FFFC);
    let (a, d) = lines[0];
    let site = 0x8000_0000 | (a & 0x01FF_FFFF);
    match a >> 24 & 0xFE {
        0x04 => {
            poke_u32(call, site, d);
            at
        }
        0xC2 => {
            assert_eq!(lines.len() as u32, d + 1, "a C2 code's line count");
            for (i, &(x, y)) in lines[1..].iter().enumerate() {
                poke_u32(call, at + 8 * i as u32, x);
                poke_u32(call, at + 8 * i as u32 + 4, y);
            }
            let last = at + 8 * d - 4;
            poke_u32(call, last, branch(last, site + 4));
            poke_u32(call, site, branch(site, at));
            at + 8 * d
        }
        t => panic!("a Gecko code of type {t:02X}"),
    }
}

/// Hardware registers that take writes and read 0.
struct NullHardware;

impl ssbm_rt::Mmio for NullHardware {
    fn read(&self, _: &ssbm_rt::Ctx, _: u32, _: u32) -> u32 {
        0
    }
    fn write(&self, _: &ssbm_rt::Ctx, _: u32, _: u32, _: u32) {}
}

/// [`check_calls_with`] with `setup`'s stand-ins and device.
pub fn check_calls_in(
    dir: &str,
    func: &str,
    min_compared: usize,
    prepare: &Prepare,
    setup: &Setup,
    ours: &Ours,
) {
    run_checks(dir, func, min_compared, &[], prepare, setup, ours);
}

/// [`check_calls_in`] across a set of capture folders: checks `SSBM_DISC` and missing-folder
/// availability first (honoring `MELEE_CHECKS_REQUIRE_DATA`), skips existing folders that do not
/// hold `func`'s calls (enumerating each directory only once), and fails when `min_compared > 0`
/// yet none of the existing folders contain `func`.
pub fn check_calls_in_dirs(
    dirs: &[String],
    func: &str,
    min_compared: usize,
    prepare: &Prepare,
    setup: &Setup,
    ours: &Ours,
) {
    let Some(index) = disc_index() else {
        melee_local_data::skip!("SSBM_DISC is unset: skipping {func}'s saved calls");
        return;
    };
    let existing: Vec<&String> = dirs
        .iter()
        .filter(|d| std::path::Path::new(d.as_str()).is_dir())
        .collect();
    if existing.is_empty() {
        melee_local_data::skip!("no capture folders exist for {func}: skipping");
        return;
    }
    quiet_unported_panics();
    let mut matched = 0usize;
    for d in &existing {
        let paths = saved_calls(d, func);
        if paths.is_empty() {
            continue;
        }
        matched += 1;
        run_checks_with_paths(index, func, &paths, min_compared, &[], prepare, setup, ours);
    }
    assert!(
        min_compared == 0 || matched > 0,
        "{func}: no saved calls across {} existing capture folders",
        existing.len()
    );
}

/// A stand-in for an unported function, on both sides: its address and what it returns. The
/// calls each side makes to stand-ins are compared, in order, with their arguments.
pub type Stub = (u32, StubRet);

/// What a stand-in returns.
#[derive(Clone, Copy, Debug)]
pub enum StubRet {
    Nothing,
    Int(i32),
    Float(f32),
}

/// [`check_calls_with`], with `stubs` standing in for unported code on both sides and their
/// calls compared with their arguments; returns each float mode's report.
pub fn check_calls_stubbed(
    dir: &str,
    func: &str,
    min_compared: usize,
    stubs: &[Stub],
    prepare: &Prepare,
    ours: &Ours,
) -> Vec<Report> {
    run_checks(
        dir,
        func,
        min_compared,
        stubs,
        prepare,
        &Setup::default(),
        ours,
    )
}

fn handle_empty_calls(dir: &str, func: &str, min_compared: usize) -> Result<(), String> {
    if !std::path::Path::new(dir).is_dir() {
        melee_local_data::skip!(
            "capture folder {dir:?} is missing for {func} ({})",
            melee_capture::pack::holdings(dir)
        );
        return Ok(());
    }
    if min_compared > 0 {
        return Err(format!(
            "{func}: no saved calls in {dir:?}, needed at least {min_compared} ({})",
            melee_capture::pack::holdings(dir)
        ));
    }
    // An optional check (`min_compared == 0`) or a multi-set run without this function's calls.
    eprintln!(
        "no saved calls of {func}: skipping ({})",
        melee_capture::pack::holdings(dir)
    );
    Ok(())
}

fn run_checks(
    dir: &str,
    func: &str,
    min_compared: usize,
    stubs: &[Stub],
    prepare: &Prepare,
    setup: &Setup,
    ours: &Ours,
) -> Vec<Report> {
    quiet_unported_panics();
    let paths = saved_calls(dir, func);
    let Some(index) = disc_index() else {
        melee_local_data::skip!("SSBM_DISC is unset: skipping {func}'s saved calls");
        return Vec::new();
    };
    if paths.is_empty() {
        if let Err(e) = handle_empty_calls(dir, func, min_compared) {
            panic!("{e}");
        }
        return Vec::new();
    }
    run_checks_with_paths(
        index,
        func,
        &paths,
        min_compared,
        stubs,
        prepare,
        setup,
        ours,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_checks_with_paths(
    index: &DiscIndex,
    func: &str,
    paths: &[PathBuf],
    min_compared: usize,
    stubs: &[Stub],
    prepare: &Prepare,
    setup: &Setup,
    ours: &Ours,
) -> Vec<Report> {
    let mut reports = Vec::new();
    for mode in MODES {
        let report = run_calls(paths, index, mode, stubs, prepare, setup, ours);
        if let Err(e) = summarize(func, mode, paths.len(), &report, min_compared) {
            panic!("{e}");
        }
        reports.push(report);
    }
    reports
}

/// Prints how a float mode's run of `calls` saved calls of `func` went, and says why the check
/// fails, if it does: any call differed, or fewer than `min_compared` compared.
pub fn summarize(
    func: &str,
    mode: FpMode,
    calls: usize,
    report: &Report,
    min_compared: usize,
) -> Result<(), String> {
    let mut skipped: std::collections::BTreeMap<&str, usize> = Default::default();
    for (_, why) in &report.skipped {
        *skipped.entry(why.as_str()).or_default() += 1;
    }
    // Written at once, so lines other checks running at the same time print stay whole.
    use std::fmt::Write;
    let mut out = format!(
        "{func} ({mode:?}): {} of {calls} calls compared clean, {} skipped\n",
        report.compared,
        report.skipped.len()
    );
    for (why, n) in &skipped {
        let _ = writeln!(out, "  skipped x{n}: {why}");
    }
    for f in &report.failed {
        let _ = writeln!(out, "{f}");
    }
    eprint!("{out}");
    // CALLS_CLEAN=DIR lists the clean calls per function, to see what they reach
    // (`reach`).
    if let Ok(out) = std::env::var("CALLS_CLEAN") {
        let mut clean = report.clean.clone();
        clean.sort();
        let list: Vec<String> = clean
            .iter()
            .map(|(p, addr)| format!("{}@{addr:x}", p.display()))
            .collect();
        let _ = std::fs::write(format!("{out}/{func}-{mode:?}.txt"), list.join("\n"));
    }
    if !report.failed.is_empty() {
        return Err(format!(
            "{func} ({mode:?}): {} saved calls differ",
            report.failed.len()
        ));
    }
    if report.compared < min_compared {
        return Err(format!(
            "{func} ({mode:?}): only {} saved calls compared, expected at least {min_compared}",
            report.compared
        ));
    }
    Ok(())
}

/// A worker's reference, with `setup`'s device and stand-ins and the logged stand-ins
/// `stubs` (on our side too, for this thread).
fn worker_reference(setup: &Setup, stubs: &[Stub]) -> ssbm_rt::Ctx {
    let ctx = reference().expect("SSBM_DISC");
    if setup.gx {
        ctx.set_mmio(Box::new(NullHardware));
    }
    if !setup.original.is_empty() {
        ctx.set_backend(Box::new(ssbm_ppc::Interpreter::default()));
    }
    crate::ORIGINAL.with(|o| *o.borrow_mut() = setup.original.to_vec());
    if let Some(r) = setup.replay {
        let _ = ssbm_slippi::install(&ctx, r.clone());
    }
    STUBS.with(|s| *s.borrow_mut() = setup.stubs.to_vec());
    melee_sim::game::code::stubs::clear();
    for &(addr, ret) in setup.stubs {
        ctx.register(addr, their_stub);
        let v = ret.map_or(melee_sim::game::code::Val::None, |v| {
            melee_sim::game::code::Val::Int(v as i32)
        });
        melee_sim::game::code::stubs::set(addr, v);
    }
    install_logged_stubs(&ctx, stubs);
    ctx
}

/// Runs the calls at `paths` on worker threads (each with its own reference) in `mode`.
pub fn run_calls(
    paths: &[PathBuf],
    index: &DiscIndex,
    mode: FpMode,
    stubs: &[Stub],
    prepare: &Prepare,
    setup: &Setup,
    ours: &Ours,
) -> Report {
    let next = AtomicUsize::new(0);
    let report = Mutex::new(Report::default());
    let workers = crate::workers().min(paths.len());
    std::thread::scope(|s| {
        for _ in 0..workers {
            std::thread::Builder::new()
                .stack_size(256 << 20)
                .spawn_scoped(s, || {
                    set_fp_mode(mode);
                    let ctx = worker_reference(setup, stubs);
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(path) = paths.get(i) else { break };
                        let outcome =
                            run_one(&ctx, path, i, index, prepare, ours, !stubs.is_empty());
                        let name = path.file_name().unwrap().to_string_lossy().into_owned();
                        let mut r = report.lock().unwrap();
                        match outcome {
                            Outcome::Clean(addr) => {
                                r.compared += 1;
                                r.clean.push((path.clone(), addr));
                            }
                            Outcome::Skipped(why) => r.skipped.push((name, why)),
                            Outcome::Failed(why) => r.failed.push(format!("{name}: {why}")),
                        }
                    }
                })
                .unwrap();
        }
    });
    report.into_inner().unwrap()
}

/// One check of a set of saved calls: how each call is changed first, what our side runs, and
/// the stand-ins logged on both sides ([`check_calls_stubbed`]'s `stubs`). The variants run
/// together must stand in for the same functions; what the stand-ins return may differ.
pub struct Variant<'a> {
    pub prepare: &'a Prepare<'a>,
    pub ours: &'a Ours<'a>,
    pub stubs: &'a [Stub],
}

/// How many distinct prepared states of a call a worker keeps imported, for the variants
/// that come after.
const IMPORTS_KEPT: usize = 2;

/// The checks `variants` on every saved call at `paths`, in both float modes, as
/// [`run_calls`] would run each variant in each mode: each variant's reports, a mode at a
/// time. Each call is read once for all of them, and
/// imported (with the import's round trip checked) once for every variant that prepares it
/// into the same state: all its memory and registers the same, whatever function it calls.
pub fn run_variants(
    paths: &[PathBuf],
    index: &DiscIndex,
    setup: &Setup,
    variants: &[Variant],
) -> Vec<Vec<Report>> {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    quiet_unported_panics();
    let Some(first) = variants.first() else {
        return Vec::new();
    };
    for v in variants {
        assert!(
            v.stubs
                .iter()
                .map(|s| s.0)
                .eq(first.stubs.iter().map(|s| s.0)),
            "variants run together stand in for the same functions"
        );
    }
    let next = AtomicUsize::new(0);
    let reports: Mutex<Vec<Vec<Report>>> = Mutex::new(
        variants
            .iter()
            .map(|_| MODES.iter().map(|_| Report::default()).collect())
            .collect(),
    );
    let workers = crate::workers().min(paths.len());
    std::thread::scope(|s| {
        for _ in 0..workers {
            std::thread::Builder::new()
                .stack_size(256 << 20)
                .spawn_scoped(s, || {
                    let ctx = worker_reference(setup, first.stubs);
                    let mut installed = first.stubs;
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(path) = paths.get(i) else { break };
                        let name = path.file_name().unwrap().to_string_lossy().into_owned();
                        let record = |v: usize, m: usize, outcome: Outcome| {
                            let mut r = reports.lock().unwrap();
                            let r = &mut r[v][m];
                            match outcome {
                                Outcome::Clean(addr) => {
                                    r.compared += 1;
                                    r.clean.push((path.clone(), addr));
                                }
                                Outcome::Skipped(why) => r.skipped.push((name.clone(), why)),
                                Outcome::Failed(why) => r.failed.push(format!("{name}: {why}")),
                            }
                        };
                        // A panic outside the runs (reading, preparing or importing the call)
                        // fails the check, as it fails [`run_calls`].
                        let panicked = |p: Box<dyn std::any::Any + Send>| {
                            Outcome::Failed(format!("panicked: {}", panic_text(&*p)))
                        };
                        let cap = match catch_unwind(|| Capture::read(path)) {
                            Ok(cap) => cap,
                            Err(p) => {
                                let why = panic_text(&*p);
                                for v in 0..variants.len() {
                                    for m in 0..MODES.len() {
                                        record(v, m, panicked(Box::new(why.clone())));
                                    }
                                }
                                continue;
                            }
                        };
                        let mut kept: Vec<(Capture, Result<Imported, String>)> = Vec::new();
                        for (v, variant) in variants.iter().enumerate() {
                            let mut call = Capture {
                                call: Call {
                                    mem1: cap.call.mem1.clone(),
                                    locked: cap.call.locked.clone(),
                                    regs: cap.call.regs.clone(),
                                    ..cap.call
                                },
                            };
                            let prepared = catch_unwind(AssertUnwindSafe(|| {
                                (variant.prepare)(&mut call.call, i)
                            }));
                            if let Err(p) = prepared {
                                let why = panic_text(&*p);
                                for m in 0..MODES.len() {
                                    record(v, m, panicked(Box::new(why.clone())));
                                }
                                continue;
                            }
                            let at = kept
                                .iter()
                                .position(|(k, _)| same_state(&k.call, &call.call));
                            let at = match at {
                                Some(at) => at,
                                None => {
                                    let _watched = Watched::start(format!(
                                        "importing {} ({:#x})",
                                        path.display(),
                                        call.call.addr
                                    ));
                                    let imported = catch_unwind(AssertUnwindSafe(|| {
                                        import(&call, index, None)
                                    }))
                                    .unwrap_or_else(|p| {
                                        Err(format!("panicked: {}", panic_text(&*p)))
                                    });
                                    if kept.len() == IMPORTS_KEPT {
                                        drop(kept.remove(0));
                                    }
                                    kept.push((
                                        Capture {
                                            call: Call {
                                                mem1: call.call.mem1.clone(),
                                                locked: call.call.locked.clone(),
                                                regs: call.call.regs.clone(),
                                                ..call.call
                                            },
                                        },
                                        imported,
                                    ));
                                    kept.len() - 1
                                }
                            };
                            // The same functions stand in, so changing what they return is
                            // setting the worker up as it would be for this variant alone.
                            if !std::ptr::eq(installed, variant.stubs) {
                                install_logged_stubs(&ctx, variant.stubs);
                                installed = variant.stubs;
                            }
                            for (m, &mode) in MODES.iter().enumerate() {
                                set_fp_mode(mode);
                                let outcome = match &kept[at].1 {
                                    Ok(imported) => {
                                        let imported = imported.clone();
                                        catch_unwind(AssertUnwindSafe(|| {
                                            run_imported(
                                                &ctx,
                                                &call,
                                                imported,
                                                index,
                                                variant.ours,
                                                !variant.stubs.is_empty(),
                                            )
                                        }))
                                        .unwrap_or_else(panicked)
                                    }
                                    Err(why) => Outcome::Failed(why.clone()),
                                };
                                record(v, m, outcome);
                            }
                        }
                    }
                })
                .unwrap();
        }
    });
    reports.into_inner().unwrap()
}

/// [`run_variants`] on the saved calls of `func` in `dir`: no reports when there are none,
/// or no `SSBM_DISC`. Each variant's reports, a mode at a time, read as
/// [`check_calls_stubbed`]'s with [`summarize`].
pub fn run_variants_in(dir: &str, func: &str, variants: &[Variant]) -> Vec<Vec<Report>> {
    let paths = saved_calls(dir, func);
    let Some(index) = disc_index() else {
        melee_local_data::skip!("SSBM_DISC is unset: skipping {func}'s saved calls");
        return variants.iter().map(|_| Vec::new()).collect();
    };
    if paths.is_empty() {
        if !std::path::Path::new(dir).is_dir() {
            melee_local_data::skip!(
                "capture folder {dir:?} is missing for {func} ({})",
                melee_capture::pack::holdings(dir)
            );
            return variants.iter().map(|_| Vec::new()).collect();
        }
        // A set without this function's calls is one of many a check runs, not missing data.
        eprintln!(
            "no saved calls of {func}: skipping ({})",
            melee_capture::pack::holdings(dir)
        );
        return variants.iter().map(|_| Vec::new()).collect();
    }
    run_variants(&paths, index, &Setup::default(), variants)
}

/// [`check_calls_stubbed`] for each of `variants` (with no minimum compared), run together
/// ([`run_variants_in`]): fails as the first of them to fail would, and returns each one's
/// reports.
pub fn check_variants(dir: &str, func: &str, variants: &[Variant]) -> Vec<Vec<Report>> {
    let reports = run_variants_in(dir, func, variants);
    let calls = saved_calls(dir, func).len();
    for r in &reports {
        for (r, mode) in r.iter().zip(MODES) {
            if let Err(e) = summarize(func, mode, calls, r, 0) {
                panic!("{e}");
            }
        }
    }
    reports
}

/// Whether two prepared calls start from the same state: the same memory and registers (the
/// function called may differ).
fn same_state(a: &Call, b: &Call) -> bool {
    // The rest of the call as it's saved, bit for bit.
    let head = |c: &Call| {
        Call {
            addr: 0,
            mem1: Vec::new(),
            locked: Vec::new(),
            regs: c.regs.clone(),
            ..*c
        }
        .to_bytes()
    };
    a.mem1 == b.mem1 && a.locked == b.locked && head(a) == head(b)
}

enum Outcome {
    /// Compared clean, running the function at this address.
    Clean(u32),
    Skipped(String),
    Failed(String),
}

/// The text of a panic's payload.
fn panic_text(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<String>()
        .cloned()
        .or_else(|| p.downcast_ref::<&str>().map(|s| (*s).to_owned()))
        .unwrap_or_else(|| "a panic".to_owned())
}

fn run_one(
    ctx: &ssbm_rt::Ctx,
    path: &Path,
    i: usize,
    index: &DiscIndex,
    prepare: &Prepare,
    ours: &Ours,
    logged: bool,
) -> Outcome {
    let mut cap = Capture::read(path);
    prepare(&mut cap.call, i);
    let imported = {
        let _watched = Watched::start(format!(
            "importing {} ({:#x})",
            path.display(),
            cap.call.addr
        ));
        import(&cap, index, None)
    };
    match imported {
        Ok(imported) => run_imported(ctx, &cap, imported, index, ours, logged),
        Err(why) => Outcome::Failed(why),
    }
}

/// A saved call's state imported into melee-sim, checked against its memory: what every run
/// from the same state starts from.
struct Imported {
    data: DataMap,
    archives: Archives,
    game: Box<melee_sim::game::state::Game>,
    maps: Maps,
}

impl Clone for Imported {
    fn clone(&self) -> Self {
        Imported {
            data: DataMap {
                loaded: self.data.loaded.clone(),
            },
            archives: self.archives.clone(),
            game: self.game.clone(),
            maps: self.maps.clone(),
        }
    }
}

/// Imports a (prepared) saved call's state, or says why its import doesn't come back as the
/// memory it came from.
fn import(cap: &Capture, index: &DiscIndex, fresh: Option<Vec<u32>>) -> Result<Imported, String> {
    let mut archives = Archives::default();
    let data = DataMap {
        loaded: find_archives_in(index, &cap.call.mem1, &mut archives),
    };
    let bank = melee_capture::audio::find_bank(&cap.call.mem1, &mut archives);
    let mut imp = Importer::new(cap, &data).with_archives(&archives);
    if let Some(blocks) = fresh {
        imp = imp.with_fresh_items(blocks);
    }
    imp.world();
    imp.stage();
    imp.ids();
    imp.audio(bank);
    // The player blocks, pads, scene and match state, and in a replay run Slippi's playback
    // with the ruleset's state: playback's codes patch functions the reference runs patched.
    imp.match_state();
    // The item code's globals: what a fighter's items count and track.
    imp.items();
    imp.display();
    let Importer { game, maps, .. } = imp;
    // The imported state must be memory before anything runs, or differences afterwards
    // wouldn't be the call's.
    let mut before = Comparer::new(&cap.call.mem1, &data, &game, maps.clone());
    before.world();
    before.stage();
    before.ids();
    before.audio();
    before.match_state();
    before.items();
    before.display();
    if !before.diffs.is_empty() {
        return Err(format!(
            "the import doesn't round-trip: {}",
            before.diffs[..before.diffs.len().min(10)].join("; ")
        ));
    }
    Ok(Imported {
        data,
        archives,
        game,
        maps,
    })
}

/// Imports each saved call at `paths` and compares it back with the memory it came from, as
/// every check's runs start, on [`crate::workers`] threads: how many words unknown until
/// written the imports held in all (`Maps::unknown`), and the calls that don't come back.
pub fn round_trips(paths: &[PathBuf], index: &DiscIndex) -> (usize, Vec<String>) {
    let next = AtomicUsize::new(0);
    let unknown = AtomicUsize::new(0);
    let failed = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..crate::workers().min(paths.len()) {
            std::thread::Builder::new()
                .stack_size(256 << 20)
                .spawn_scoped(s, || {
                    while let Some(path) = paths.get(next.fetch_add(1, Ordering::Relaxed)) {
                        let _watched = Watched::start(format!("round-trip {}", path.display()));
                        let imported = std::panic::catch_unwind(|| {
                            import(&Capture::read(path), index, None).map(|i| i.maps.unknown.len())
                        })
                        .unwrap_or_else(|p| Err(format!("panicked: {}", panic_text(&*p))));
                        match imported {
                            Ok(n) => {
                                unknown.fetch_add(n, Ordering::Relaxed);
                            }
                            Err(why) => failed
                                .lock()
                                .unwrap()
                                .push(format!("{}: {why}", path.display())),
                        }
                    }
                })
                .unwrap();
        }
    });
    (unknown.into_inner(), failed.into_inner().unwrap())
}

/// [`round_trips`] on every saved call of the debug VS sets (`debug*`) in `base`, whose
/// items' blocks and the heap their pool grows into hold an earlier scene's bytes (the opening
/// movie's frame, docs/oracle.md): fails on any that doesn't come back, or when no word in
/// them is unknown until written. Skips without `SSBM_DISC` or the sets, and the calls of
/// functions `skip` names (states the import doesn't take whole, such as mid-draw ones).
pub fn debug_round_trips(base: &Path, skip: &dyn Fn(&str) -> bool) {
    let Some(index) = disc_index() else {
        return;
    };
    let mut calls = Vec::new();
    for d in std::fs::read_dir(base).into_iter().flatten().flatten() {
        if d.file_name().to_string_lossy().starts_with("debug") {
            calls.extend(
                melee_capture::pack::call_files(d.path())
                    .into_iter()
                    .filter(|p| {
                        let name = p.file_name().unwrap().to_string_lossy();
                        !skip(name.split("-call").next().unwrap_or(&name))
                    }),
            );
        }
    }
    if calls.is_empty() {
        melee_local_data::skip!("no debug sets in {}: skipping", base.display());
        return;
    }
    let (unknown, failed) = round_trips(&calls, index);
    eprintln!(
        "{} calls round-trip, {} don't; {unknown} unknown words",
        calls.len() - failed.len(),
        failed.len()
    );
    assert!(failed.is_empty(), "{}", failed.join("\n"));
    assert!(
        unknown > 0,
        "no word unknown until written in the debug sets"
    );
}

/// How long one call may run on both sides before the check stops as hung
/// (`LEAF_CALL_TIMEOUT`, seconds; 300 by default): a port or ssbm-rs's reference looping
/// forever on a state its callers never reach (a changed neighbour's) never returns.
fn call_timeout() -> std::time::Duration {
    let secs = std::env::var("LEAF_CALL_TIMEOUT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300);
    std::time::Duration::from_secs(secs)
}

/// The calls running now, by thread: when each started and which it is.
static RUNNING: std::sync::Mutex<Vec<(std::thread::ThreadId, std::time::Instant, String)>> =
    std::sync::Mutex::new(Vec::new());

/// A call's place among [`RUNNING`] while it runs; the first starts the watchdog, which ends
/// the process, naming the call, once one runs past [`call_timeout`]: a hung thread can't be
/// stopped from outside, and the test would otherwise never end.
struct Watched;

impl Watched {
    fn start(what: String) -> Watched {
        static WATCHDOG: std::sync::Once = std::sync::Once::new();
        WATCHDOG.call_once(|| {
            let limit = call_timeout();
            std::thread::spawn(move || {
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(1));
                    let running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some((_, _, what)) = running.iter().find(|r| r.1.elapsed() > limit) {
                        eprintln!(
                            "{what} has run for over {} s: hung (LEAF_CALL_TIMEOUT)",
                            limit.as_secs()
                        );
                        std::process::exit(101);
                    }
                }
            });
        });
        let id = std::thread::current().id();
        let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
        running.retain(|r| r.0 != id);
        running.push((id, std::time::Instant::now(), what));
        Watched
    }
}

impl Drop for Watched {
    fn drop(&mut self) {
        let id = std::thread::current().id();
        RUNNING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|r| r.0 != id);
    }
}

/// Runs a (prepared) saved call on both sides, ours from its imported state, and compares.
fn run_imported(
    ctx: &ssbm_rt::Ctx,
    cap: &Capture,
    imported: Imported,
    index: &DiscIndex,
    ours: &Ours,
    logged: bool,
) -> Outcome {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    let call = &cap.call;
    let name = ssbm_types::symbols::SYMBOLS
        .iter()
        .find(|s| s.0 == call.addr)
        .map_or_else(|| format!("{:#x}", call.addr), |s| s.2.to_owned());
    let _watched = Watched::start(format!(
        "a call of {name} (from a saved state whose r3 is {:#x})",
        call.regs.gpr[3]
    ));
    CALLED.with(|c| c.borrow_mut().clear());
    THEIR_CALLS.with(|c| c.borrow_mut().clear());
    let _ = melee_sim::game::code::stubs::take();
    let after = match catch_unwind(AssertUnwindSafe(|| run_capture(ctx, call))) {
        Ok(after) => after,
        Err(p) => {
            let why = p
                .downcast_ref::<ssbm_rt::Fault>()
                .map(|f| format!("a fault at {:#x}", f.addr))
                .unwrap_or_else(|| panic_text(&*p));
            return Outcome::Skipped(format!("the reference stopped: {why}"));
        }
    };
    // The item pool's blocks from the heap are the ones the original took: where they aren't
    // the ones the import guessed (`fresh_items`, which can't see what else the call takes
    // from the heap first), import again with them, so a new item holds what its block held.
    let taken = melee_capture::items::items_from_heap(&call.mem1, &after);
    let imported = if taken.is_empty() || imported.maps.fresh_items.starts_with(&taken) {
        imported
    } else {
        match import(cap, index, Some(taken)) {
            Ok(i) => i,
            Err(why) => return Outcome::Failed(why),
        }
    };
    let _ = melee_sim::game::code::stubs::take();
    let Imported {
        data,
        mut archives,
        mut game,
        maps,
    } = imported;
    let (r3, f1) = (ctx.regs.r(3), ctx.regs.f(1));
    let run = catch_unwind(AssertUnwindSafe(|| {
        let mut running = Running {
            game: &mut game,
            data: &archives,
        };
        ours(&mut running, &maps, call)
    }));
    let ret = match run {
        Ok(ret) => ret,
        Err(p) => {
            let why = panic_text(&*p);
            return if why.contains("isn't ported") || why.starts_with(SKIP) {
                Outcome::Skipped(why)
            } else {
                Outcome::Failed(format!("our port panicked: {why}"))
            };
        }
    };
    // A fighter that changed animation loaded another archive where its last one was.
    let data = DataMap {
        loaded: find_archives_after(index, &after, &mut archives, &data.loaded),
    };
    let mut cmp = Comparer::new(&after, &data, &game, maps);
    // The stand-ins each side called, in order: with their arguments for logged stand-ins.
    let ours_log = melee_sim::game::code::stubs::take();
    let theirs_logged = THEIR_CALLS.with(|c| std::mem::take(&mut *c.borrow_mut()));
    if logged {
        cmp.diffs
            .extend(stub_call_diffs(&cmp.maps, &ours_log, &theirs_logged));
    }
    let ours_called: Vec<u32> = ours_log.iter().map(|c| c.0).collect();
    let theirs_called = CALLED.with(|c| std::mem::take(&mut *c.borrow_mut()));
    if !logged && ours_called != theirs_called {
        cmp.diffs.push(format!(
            "stand-ins called: ours {ours_called:x?}, theirs {theirs_called:x?}"
        ));
    }
    cmp.world();
    cmp.stage();
    cmp.ids();
    cmp.audio();
    cmp.match_state();
    cmp.items();
    cmp.display();
    match ret {
        Ret::Nothing => {}
        Ret::Int(v) if v != r3 => cmp
            .diffs
            .push(format!("returned r3: ours {v:#x}, theirs {r3:#x}")),
        Ret::Float(v) if v.to_bits() != f1.to_bits() => cmp
            .diffs
            .push(format!("returned f1: ours {v:?}, theirs {f1:?}")),
        Ret::Spawned(s) => {
            if let Some(d) = spawned_diff(&cmp.maps, s, r3) {
                cmp.diffs.push(d);
            }
        }
        _ => {}
    }
    if cmp.diffs.is_empty() {
        Outcome::Clean(call.addr)
    } else {
        Outcome::Failed(format!(
            "{} differences:\n    {}",
            cmp.diffs.len(),
            cmp.diffs[..cmp
                .diffs
                .len()
                .min(std::env::var("CALLS_DIFFS").map_or(20, |v| v.parse().unwrap_or(20)))]
                .join("\n    ")
        ))
    }
}

thread_local! {
    /// The reference's stand-ins on this thread: address and what it returns in r3.
    static STUBS: std::cell::RefCell<Vec<(u32, Option<u32>)>> = const { std::cell::RefCell::new(Vec::new()) };
    /// The stand-ins the reference called, in order.
    static CALLED: std::cell::RefCell<Vec<u32>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The reference's stand-in at every stubbed address: returns what [`STUBS`] says.
fn their_stub(ctx: &ssbm_rt::Ctx) {
    let addr = *ctx.native_stack().last().expect("a stub runs as a native");
    CALLED.with(|c| c.borrow_mut().push(addr));
    if let Some(Some(v)) = STUBS.with(|s| s.borrow().iter().find(|s| s.0 == addr).map(|s| s.1)) {
        ctx.regs.set_r(3, v);
    }
}

/// A call the reference made to a stand-in: its address, r3 to r10, f1 to f4, and the three
/// floats each of r3 to r10 points to when it holds an address in main memory (a vector passed
/// by pointer).
type TheirCall = (u32, [u32; 8], [f64; 4], [Option<[u32; 3]>; 8]);

thread_local! {
    static THEIR_LOGGED_STUBS: std::cell::RefCell<Vec<Stub>> = const { std::cell::RefCell::new(Vec::new()) };
    static THEIR_CALLS: std::cell::RefCell<Vec<TheirCall>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Registers logged stand-ins on the reference and on our side, for this thread (after
/// [`run_calls`] has cleared ours).
fn install_logged_stubs(ctx: &ssbm_rt::Ctx, stubs: &[Stub]) {
    use melee_sim::game::code::{Val, stubs as ours};
    THEIR_LOGGED_STUBS.with(|s| *s.borrow_mut() = stubs.to_vec());
    for &(addr, ret) in stubs {
        ours::set(
            addr,
            match ret {
                StubRet::Nothing => Val::None,
                StubRet::Int(v) => Val::Int(v),
                StubRet::Float(v) => Val::Float(crate::arg(v)),
            },
        );
        ctx.register(addr, their_logged_stub);
    }
}

/// The stand-in the reference runs for every stubbed address: logs the call and returns what
/// [`THEIR_LOGGED_STUBS`] says.
fn their_logged_stub(ctx: &ssbm_rt::Ctx) {
    let addr = *ctx.native_stack().last().expect("a stub runs as a native");
    let r = &ctx.regs;
    let gpr: [u32; 8] = std::array::from_fn(|i| r.r(3 + i));
    let fpr: [f64; 4] = std::array::from_fn(|i| r.f(1 + i));
    let pointed = gpr.map(|a| {
        (0x8000_0000..0x817F_FFF4)
            .contains(&a)
            .then(|| [ctx.read_u32(a), ctx.read_u32(a + 4), ctx.read_u32(a + 8)])
    });
    THEIR_CALLS.with(|c| c.borrow_mut().push((addr, gpr, fpr, pointed)));
    let ret = THEIR_LOGGED_STUBS.with(|s| s.borrow().iter().find(|s| s.0 == addr).map(|s| s.1));
    match ret {
        Some(StubRet::Int(v)) => ctx.regs.set_r(3, v as u32),
        Some(StubRet::Float(v)) => ctx.regs.set_f(1, crate::arg(v)),
        _ => {}
    }
}

/// Our calls to stand-ins against the reference's: the same functions in the same order with
/// the same arguments.
fn stub_call_diffs(
    maps: &Maps,
    ours: &[(u32, Vec<melee_sim::game::code::Val>)],
    theirs: &[TheirCall],
) -> Vec<String> {
    use melee_sim::game::code::Val;
    let gobj_addr: std::collections::HashMap<_, u32> =
        maps.gobjs.iter().map(|(&a, &g)| (g, a)).collect();
    let fighter_addr: std::collections::HashMap<_, u32> =
        maps.fighters.iter().map(|(&a, &f)| (f, a)).collect();
    let jobj_addr: std::collections::HashMap<_, u32> =
        maps.jobjs.iter().map(|(&a, &j)| (j, a)).collect();
    let mut diffs = Vec::new();
    if ours.len() != theirs.len() {
        diffs.push(format!(
            "stubbed calls: ours {:x?}, theirs {:x?}",
            ours.iter().map(|c| c.0).collect::<Vec<_>>(),
            theirs.iter().map(|c| c.0).collect::<Vec<_>>()
        ));
        return diffs;
    }
    for (k, ((oa, args), (ta, gpr, fpr, pointed))) in ours.iter().zip(theirs).enumerate() {
        if oa != ta {
            diffs.push(format!("stubbed call {k}: ours {oa:#x}, theirs {ta:#x}"));
            continue;
        }
        let (mut gi, mut fi) = (0, 0);
        for a in args {
            let mut int = |what: String, ours: Option<u32>| {
                if ours.is_some_and(|o| o != gpr[gi]) {
                    diffs.push(format!(
                        "stubbed call {k} ({oa:#x}): r{} ours {what}, theirs {:#x}",
                        3 + gi,
                        gpr[gi]
                    ));
                }
            };
            match *a {
                Val::Int(v) => int(format!("{v:#x}"), Some(v as u32)),
                Val::GObj(g) => int(
                    format!("{g:?}"),
                    g.map_or(Some(0), |g| gobj_addr.get(&g).copied()),
                ),
                Val::Fighter(f) => int(format!("{f:?}"), fighter_addr.get(&f).copied()),
                Val::JObj(j) => int(
                    format!("{j:?}"),
                    j.map_or(Some(0), |j| jobj_addr.get(&j).copied()),
                ),
                Val::F32Ref(v) => {
                    if pointed[gi].map(|p| p[0]) != Some(v.to_bits()) {
                        diffs.push(format!(
                            "stubbed call {k} ({oa:#x}): r{} ours *{v:?}, theirs {:x?}",
                            3 + gi,
                            pointed[gi]
                        ));
                    }
                }
                Val::Vec(v) => {
                    let o = [v.x.to_bits(), v.y.to_bits(), v.z.to_bits()];
                    if pointed[gi] != Some(o) {
                        diffs.push(format!(
                            "stubbed call {k} ({oa:#x}): r{} ours {v:?}, theirs {:x?}",
                            3 + gi,
                            pointed[gi]
                        ));
                    }
                }
                Val::Float(v) => {
                    if v.to_bits() != fpr[fi].to_bits() {
                        diffs.push(format!(
                            "stubbed call {k} ({oa:#x}): f{} ours {v:?}, theirs {:?}",
                            1 + fi,
                            fpr[fi]
                        ));
                    }
                    fi += 1;
                    continue;
                }
                // A spawn's result isn't an argument any stand-in takes.
                Val::Spawned(_) | Val::None => {}
            }
            gi += 1;
        }
    }
    diffs
}

/// The GObj argument in r3, as our handle.
pub fn gobj_arg(maps: &Maps, call: &Call) -> melee_sim::hsd::gobj::GObjId {
    let addr = call.regs.gpr[3];
    *maps
        .gobjs
        .get(&addr)
        .unwrap_or_else(|| panic!("r3 {addr:#x} isn't a GObj the import knows"))
}

/// Leaves panics from reaching unported functions out of the test output: they're counted
/// as skipped calls instead.
fn quiet_unported_panics() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let default = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let text = info
                .payload()
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| info.payload().downcast_ref::<&str>().copied())
                .unwrap_or("");
            if !text.contains("isn't ported") && !text.starts_with(SKIP) {
                default(info);
            }
        }));
    });
}

fn at(addr: u32) -> usize {
    (addr - 0x8000_0000) as usize
}

pub fn peek_u32(call: &Call, addr: u32) -> u32 {
    let i = at(addr);
    u32::from_be_bytes(call.mem1[i..i + 4].try_into().unwrap())
}

pub fn poke_u32(call: &mut Call, addr: u32, v: u32) {
    let i = at(addr);
    call.mem1[i..i + 4].copy_from_slice(&v.to_be_bytes());
}

pub fn poke_f32(call: &mut Call, addr: u32, v: f32) {
    poke_u32(call, addr, v.to_bits());
}

/// Sets bit `bit` (0 the most significant, as the compiler allocates bitfields) of the byte
/// at `addr`.
pub fn poke_bit(call: &mut Call, addr: u32, bit: u32, v: bool) {
    let i = at(addr);
    let mask = 0x80u8 >> bit;
    if v {
        call.mem1[i] |= mask;
    } else {
        call.mem1[i] &= !mask;
    }
}

/// The user data of the GObj in r3: the fighter (or item) a process runs on.
pub fn user_data_arg(call: &Call) -> u32 {
    peek_u32(call, call.regs.gpr[3] + 0x2C)
}

/// Whether a spawn's result pairs with the pointer ssbm-rs's returned, after a comparison.
pub fn spawned_diff(maps: &Maps, s: melee_sim::game::ef::Spawned, r3: u32) -> Option<String> {
    use melee_sim::game::ef::Spawned;
    let same = match s {
        Spawned::None => r3 == 0,
        Spawned::Effect(e) => maps.effects.get(&r3) == Some(&e),
        Spawned::Generator(g) => maps.generators.get(&r3) == Some(&g),
    };
    (!same).then(|| format!("returned: ours {s:?}, theirs {r3:#x}"))
}

/// The wind sources' pool (`lb_804D63A8`), given `n` sources by the call's index: boxes over
/// the stage and points near the fighters, fading, pulsing, some for ever; the rest free.
pub fn give_winds(call: &mut Call, i: usize, n: usize) {
    let base = peek_u32(call, crate::sym("lb_804D63A8"));
    let mut active = 0;
    let mut free = 0;
    for k in (0..8).rev() {
        let a = base + 0x38 * k as u32;
        if k < n {
            let point = (i + k) % 2 == 1;
            poke_u32(call, a, if point { 0x0264_0000 } else { 0x0100_0000 });
            let dir = if point {
                [(k as f32 - 3.0) * 7.0, 12.0 + k as f32, 0.0]
            } else {
                [0.6 - 0.3 * k as f32, -0.4, 0.2]
            };
            for (w, v) in dir.iter().enumerate() {
                poke_f32(call, a + 4 + 4 * w as u32, *v);
            }
            let bounds = [-200.0, 150.0 - 40.0 * (i % 3) as f32, 200.0, -50.0];
            for (w, v) in bounds.iter().enumerate() {
                poke_f32(call, a + 0x10 + 4 * w as u32, *v);
            }
            poke_f32(call, a + 0x20, 0.5 + 0.7 * k as f32);
            poke_f32(call, a + 0x24, [0.0, 0.02, 0.4][(i + k) % 3]);
            poke_u32(call, a + 0x28, [u32::MAX, 1, 30][(i + 2 * k) % 3]);
            poke_f32(call, a + 0x2C, std::f32::consts::FRAC_PI_3);
            poke_u32(call, a + 0x30, (i * 3 + k) as u32 % 50);
            poke_u32(call, a + 0x34, active);
            active = a;
        } else {
            poke_u32(call, a, 0);
            poke_u32(call, a + 0x34, free);
            free = a;
        }
    }
    poke_u32(call, crate::sym("lb_804D63B0"), active);
    poke_u32(call, crate::sym("lb_804D63AC"), free);
    // Whether a box's wind blew last frame (`lb_804D63B4`).
    poke_u32(call, crate::sym("lb_804D63B4"), [0, 1, 2, u32::MAX][i % 4]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_capture_dir_fails_nonzero_minimum_and_skips_zero_or_missing() {
        let dir =
            std::env::temp_dir().join(format!("melee-hd-leaf-empty-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let dir_str = dir.to_string_lossy().into_owned();

        // Missing directory: skips unless MELEE_CHECKS_REQUIRE_DATA is set.
        let missing = std::panic::catch_unwind(|| handle_empty_calls(&dir_str, "fn_test", 1));
        if melee_local_data::data_required() {
            assert!(missing.is_err());
        } else {
            assert!(missing.unwrap().is_ok());
        }

        // Existing empty directory: nonzero minimum must fail, zero minimum skips cleanly.
        std::fs::create_dir_all(&dir).unwrap();
        let err = handle_empty_calls(&dir_str, "fn_test", 1).unwrap_err();
        assert!(err.contains("fn_test"), "{err}");
        assert!(err.contains("needed at least 1"), "{err}");
        assert!(handle_empty_calls(&dir_str, "fn_test", 0).is_ok());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn check_calls_in_dirs_skips_when_all_dirs_missing() {
        let missing = [
            std::env::temp_dir()
                .join(format!("melee-hd-leaf-missing-a-{}", std::process::id()))
                .to_string_lossy()
                .into_owned(),
            std::env::temp_dir()
                .join(format!("melee-hd-leaf-missing-b-{}", std::process::id()))
                .to_string_lossy()
                .into_owned(),
        ];
        let res = std::panic::catch_unwind(|| {
            check_calls_in_dirs(
                &missing,
                "fn_missing_test",
                1,
                &|_, _| {},
                &Setup::default(),
                &|_, _, _| Ret::Nothing,
            );
        });
        if melee_local_data::data_required() {
            assert!(res.is_err());
        } else {
            assert!(res.is_ok(), "missing capture dirs must skip cleanly");
        }
    }
}
