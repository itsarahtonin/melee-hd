//! Checks melee-hd's simulation against its references.
//!
//! `melee-oracle compare ORIGINAL.slp OURS.slp` compares a recording's events with the
//! original replay's, field by field, as ssbm-rs checks its own runs (`ssbm_slippi::compare`).
//!
//! `melee-oracle trace-check TRACE REPLAY.slp` checks an ssbm-rs state trace against the
//! replay it ran: every frame's recorded fighter positions and percents must be in the trace,
//! a tick apart. The comparison with melee-hd's own state builds on these traces; see
//! `docs/oracle.md`.
//!
//! `melee-oracle sync-test REPLAY.slp [--rollback N]` rolls the match back and plays it again
//! after every tick, failing on any difference from the straight run (`sync.rs`).
//!
//! `melee-oracle record REPLAY.slp OUT.slp` plays a replay with melee-hd's recorder on, writes
//! the recording and compares it with the replay (`record.rs`).
//!
//! `melee-oracle rules REPLAY.slp...` prints the rules each replay's code list makes and the
//! version of Slippi's code set they come from, or why melee-hd refuses it.

mod birdo_sweep;
mod boot;
mod diff;
mod golden;
mod hooks;
mod record;
mod session;
mod session_sync;
mod sync;
mod trace;
mod vanilla;

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::HashMap;
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use ssbm_slippi::{compare, replay};
use trace::Kind;

/// Counts allocated bytes, so a session's snapshot can be measured (`session --snapshot`).
struct Counting;

static BYTES: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        BYTES.fetch_add(layout.size(), Relaxed);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        BYTES.fetch_add(new_size.saturating_sub(layout.size()), Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// The bytes `f` allocates.
fn allocated<T>(f: impl FnOnce() -> T) -> (T, usize) {
    let before = BYTES.load(Relaxed);
    let out = f();
    (out, BYTES.load(Relaxed) - before)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // The simulation recurses as the original does (joint trees): a deep stack.
    std::thread::Builder::new()
        .stack_size(512 << 20)
        .spawn(move || run(args))
        .unwrap()
        .join()
        .unwrap()
}

fn run(args: Vec<String>) -> ExitCode {
    if std::env::var_os("GEKKO_SCALAR_LANES").is_some_and(|v| v != "0") {
        melee_sim::gekko_fp::set_wide_lanes(false);
    }
    if std::env::var_os("GEKKO_PORTABLE_FMA").is_some_and(|v| v != "0") {
        melee_sim::gekko_fp::set_portable_fma(true);
    }
    // The comparer compares a handle that outlived its object by its slot's past addresses.
    melee_sim::hsd::pool::keep_history();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["compare", original, ours] => compare_files(original, ours),
        ["trace-check", trace, replay] => trace_check(trace, replay),
        ["live-check", trace, replay] => live_check(trace, replay),
        ["mirror-check", trace] => mirror_check(trace),
        ["diff", ref rest @ ..] => diff::diff(rest),
        ["sync-test", ref rest @ ..] => sync::sync_test(rest),
        ["record", ref rest @ ..] => record::record(rest),
        ["trace-info", trace] => trace_info(trace),
        ["trace-dump", trace, tick, addr, len] => trace_dump(trace, tick, addr, len),
        ["trace-watch", trace, addr, len, ref range @ ..] if range.len() <= 2 => {
            trace_watch(trace, addr, len, range)
        }
        ["trace-world", trace, tick] => trace_world(trace, tick),
        ["trace-mem", trace, out, ref ticks @ ..] if !ticks.is_empty() => {
            trace_mem(trace, out, ticks)
        }
        ["trace-heap", trace] => diff::trace_heap(trace),
        ["vs-heap", ref rest @ ..] => vanilla::vs_heap(rest),
        ["session", ref rest @ ..] => session::session(rest),
        ["session-sync", ref rest @ ..] => session_sync::session_sync(rest),
        ["birdo-sweep", ref rest @ ..] => birdo_sweep::birdo_sweep(rest),
        ["list-unlaid"] => {
            for (t, why) in melee_sim::game::export::unlaid_types() {
                println!("{t}: {why}");
            }
            ExitCode::SUCCESS
        }
        ["rules", ref replays @ ..] if !replays.is_empty() => rules(replays),
        _ => {
            eprintln!("usage: melee-oracle compare ORIGINAL.slp OURS.slp");
            eprintln!("       melee-oracle trace-check TRACE REPLAY.slp");
            eprintln!("       melee-oracle live-check SESSION_TRACE LIVE_MATCH.slp");
            eprintln!("       melee-oracle mirror-check TRACE");
            eprintln!(
                "       melee-oracle diff TRACE REPLAY.slp [--from TICK [--against TICK]] [--ticks N] [--boot-diff]"
            );
            eprintln!(
                "                         [--all] [--ignore TEXT,...] [--stand-in ADDR[=VALUE]]"
            );
            eprintln!(
                "                         [--heap] [--write-golden | --golden-check] [--golden FILE] [--times] [--check-rescan N]"
            );
            eprintln!(
                "       melee-oracle sync-test REPLAY.slp [--rollback N] [--ticks N] [--fp hardware|slippi]"
            );
            eprintln!("                              [--draw-offscreen-fighters]");
            eprintln!(
                "       melee-oracle record REPLAY.slp OUT.slp [--fp hardware|slippi] [--disc-speed fast|fast-flat|drive] [--ticks N]"
            );
            eprintln!("       melee-oracle trace-info TRACE");
            eprintln!("       melee-oracle trace-dump TRACE TICK ADDR LEN");
            eprintln!("       melee-oracle trace-watch TRACE ADDR LEN [FROM [TO]]");
            eprintln!("       melee-oracle trace-heap TRACE");
            eprintln!("       melee-oracle list-unlaid");
            eprintln!(
                "       melee-oracle birdo-sweep INPUTS [--snaps N] [--dx D] [--mirror] [--angles all|A,...]"
            );
            eprintln!("       melee-oracle trace-mem TRACE OUT_DIR TICK...");
            eprintln!(
                "       melee-oracle vs-heap TRACE --stage STKIND --player PORT:CKIND[:LEVEL]... [--item-freq F] [--ticks N]"
            );
            eprintln!(
                "       melee-oracle session TRACE INPUTS [--card FILE] [--card-pull F[,G]] [--card-b FILE] [--card-b-pull F[,G]] [--card-b-after FILE] [--dblevel N] [--from TICK] [--ticks N] [--all] [--scenes]"
            );
            eprintln!(
                "                            [--ignore TEXT,...] [--stand-in ADDR[=VALUE]] [--mutate scene-ticks|seed|read=N]"
            );
            eprintln!(
                "       melee-oracle session-sync INPUTS [--card FILE] [--card-pull F[,G]] [--card-b FILE] [--card-b-pull F[,G]] [--rollback N] [--ticks N] [--perturb TICK]"
            );
            eprintln!("       melee-oracle rules REPLAY.slp...");
            ExitCode::from(2)
        }
    }
}

/// Each replay's rules as `Settings::from_replay` reads them from its code list.
fn rules(replays: &[&str]) -> ExitCode {
    let mut refused = false;
    for path in replays {
        let bytes = read(path);
        let r = melee_slippi::Replay::parse(&bytes).unwrap_or_else(|e| panic!("{path}: {e}"));
        let v = r.version;
        let start = melee_slippi::start(&r);
        match melee_sim::game::vs_match::Settings::from_replay(&start) {
            Ok(s) => println!("{path}: Slippi {}.{}.{}: {:?}", v[0], v[1], v[2], s.rules),
            Err(e) => {
                refused = true;
                println!("{path}: Slippi {}.{}.{}: refused: {e}", v[0], v[1], v[2]);
            }
        }
    }
    if refused {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn read(path: &str) -> Vec<u8> {
    std::fs::read(path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn compare_files(original: &str, ours: &str) -> ExitCode {
    let original_bytes = read(original);
    let original =
        replay::Replay::parse(&original_bytes).unwrap_or_else(|e| panic!("{original}: {e}"));
    let ours_bytes = read(ours);
    let ours = replay::raw_events(&ours_bytes).unwrap_or_else(|e| panic!("{ours}: {e}"));
    let report = compare::compare(&original.events, ours);
    for d in &report.divergences {
        println!("{d}");
    }
    println!(
        "{} events compared through frame {:?}, {} not reached, {} diverge",
        report.compared,
        report.last_frame_compared,
        report.missing,
        report.divergences.len()
    );
    if report.divergences.is_empty() && report.missing == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Fighter fields the trace check reads (`Fighter` in the decomp's ft/types.h).
const FP_PLAYER_IDX: usize = 0xC;
const FP_POS_X: usize = 0xB0;
const FP_POS_Y: usize = 0xB4;
const FP_PERCENT: usize = 0x1830;

/// A fighter's port and the bits of its position and percent.
type Seen = (u8, u32, u32, u32);

fn trace_check(trace_path: &str, replay_path: &str) -> ExitCode {
    const MIN_FIGHTER_LEN: usize = FP_PERCENT + 4;
    let ticks = trace::read(trace_path);
    let bytes = read(replay_path);
    let replay = replay::Replay::parse(&bytes).unwrap_or_else(|e| panic!("{replay_path}: {e}"));
    let mut seen: Vec<Vec<Seen>> = Vec::with_capacity(ticks.len());
    for t in &ticks {
        let mut row = Vec::new();
        for f in t.of(Kind::Fighter) {
            if f.bytes.len() < MIN_FIGHTER_LEN {
                eprintln!(
                    "{trace_path}: tick {} Fighter region too short ({} bytes, need at least {MIN_FIGHTER_LEN})",
                    t.number,
                    f.bytes.len()
                );
                return ExitCode::FAILURE;
            }
            row.push((
                f.u8(FP_PLAYER_IDX),
                f.u32(FP_POS_X),
                f.u32(FP_POS_Y),
                f.u32(FP_PERCENT),
            ));
        }
        seen.push(row);
    }
    // Post-frame events: each leader's state as its update for the frame ends. A frame
    // recorded again replaces the earlier one, as ssbm-rs's comparison follows the timeline
    // the game settled on.
    let mut by_frame: std::collections::BTreeMap<i32, Vec<Seen>> = Default::default();
    for e in replay
        .events
        .iter()
        .filter(|e| e.command == replay::event::POST_FRAME)
    {
        let p = &e.payload;
        let be = |at: usize| u32::from_be_bytes(p[at..at + 4].try_into().unwrap());
        if p[5] != 0 {
            continue;
        }
        let players = by_frame.entry(be(0) as i32).or_default();
        players.retain(|s| s.0 != p[4]);
        players.push((p[4], be(0x9), be(0xD), be(0x15)));
    }
    let wanted: Vec<(i32, Vec<Seen>)> = by_frame.into_iter().collect();
    let matches = |tick: usize, players: &[Seen]| {
        seen.get(tick)
            .is_some_and(|s| players.iter().all(|p| s.contains(p)))
    };
    let Some((first_frame, _)) = wanted.first() else {
        eprintln!("{replay_path}: no frames");
        return ExitCode::FAILURE;
    };
    // Each frame's recorded state is one tick's: the one the most frames agree with. Fighters
    // stand still at first, so the first frame alone doesn't decide it.
    let agree = |offset: i64| {
        wanted
            .iter()
            .filter(|(f, p)| {
                let t = i64::from(*f) + offset;
                t >= 0 && matches(t as usize, p)
            })
            .count()
    };
    let start = -i64::from(*first_frame);
    let offset = (start - 200..start + 200)
        .max_by_key(|&o| agree(o))
        .unwrap();
    let first_tick = i64::from(*first_frame) + offset;
    let mut checked = 0;
    let mut by_kind: HashMap<&str, usize> = HashMap::new();
    let mut bad = Vec::new();
    for (frame, players) in &wanted {
        let tick = i64::from(*frame) + offset;
        if tick < 0 || tick as usize >= seen.len() {
            *by_kind.entry("past the trace").or_default() += 1;
            continue;
        }
        checked += 1;
        if !matches(tick as usize, players) {
            *by_kind.entry("differ").or_default() += 1;
            bad.push(*frame);
        }
    }
    let first_bad = bad.first().copied();
    if !bad.is_empty() {
        println!("differing frames: {:?}", &bad[..bad.len().min(20)]);
    }
    println!(
        "{} ticks; frame {first_frame} is tick {first_tick}; {checked} frames checked, {} differ, {} past the trace",
        ticks.len(),
        by_kind.get("differ").copied().unwrap_or(0),
        by_kind.get("past the trace").copied().unwrap_or(0)
    );
    for &frame in bad.iter().take(5) {
        let tick = (i64::from(frame) + offset) as usize;
        let players = &wanted.iter().find(|w| w.0 == frame).unwrap().1;
        println!("frame {frame} (tick {tick}):");
        println!("  replay (port, x, y, percent bits): {players:08X?}");
        println!("  trace: {:08X?}", seen[tick]);
    }
    if checked == 0 {
        eprintln!("trace-check failed: zero replay frames overlapped with the trace");
        return ExitCode::FAILURE;
    }
    if first_bad.is_some() {
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

/// `Fighter`'s fifth state flag byte, which the post-frame update records at its offset 0x29:
/// 0x80 is the off-screen mark the display pass sets (`x221F_b0`), 0x08 a Nana (`x221F_b4`).
const FP_FLAGS_221F: usize = 0x221F;

/// Item fields the live check reads (`Item` in the decomp's it/types.h).
const IT_KIND: usize = 0x10;
const IT_POS_X: usize = 0x4C;
const IT_POS_Y: usize = 0x50;

/// A live match's recording (the Slippi ruleset's, `session --slp`) against ssbm-rs's trace of
/// the session that played it, the original code from power-on: each frame's post-frame
/// updates' positions, percents and off-screen marks against its fighters' in the tick it was
/// recorded in. The mark is the display pass's, so this checks what a recording takes from the
/// drawing, paused ticks' included. Each frame is placed on the trace by its fighters: among
/// the ticks whose fighters stand where the frame's do (with their percents), the one its scene
/// frame count puts it at from the frame before (the count goes on through a pause), or the
/// nearest to it (the trace and the frames part by a tick at the display's doubled rounds).
fn live_check(trace_path: &str, replay_path: &str) -> ExitCode {
    const MIN_FIGHTER_LEN: usize = FP_FLAGS_221F + 1;
    const MIN_ITEM_LEN: usize = IT_POS_Y + 4;
    // (port, Nana, x, y, percent bits, off-screen) for each fighter.
    type Fighter = (u8, bool, u32, u32, u32, bool);
    // Each tick's items: kind and position bits.
    type Item = (u32, u32, u32);
    // Stream the trace a tick at a time so decoded fighter/item regions drop immediately instead
    // of remaining resident across replay parsing and placement indexing.
    let mut reader = trace::Reader::open(trace_path);
    let mut ticks: Vec<Vec<Fighter>> = Vec::new();
    let mut items: Vec<Vec<Item>> = Vec::new();
    while let Some(t) = reader.tick() {
        let mut fv = Vec::new();
        for f in t.of(Kind::Fighter) {
            if f.bytes.len() < MIN_FIGHTER_LEN {
                eprintln!(
                    "{trace_path}: tick {} Fighter region too short ({} bytes, need at least {MIN_FIGHTER_LEN})",
                    t.number,
                    f.bytes.len()
                );
                return ExitCode::FAILURE;
            }
            let flags = f.u8(FP_FLAGS_221F);
            fv.push((
                f.u8(FP_PLAYER_IDX),
                flags & 0x08 != 0,
                f.u32(FP_POS_X),
                f.u32(FP_POS_Y),
                f.u32(FP_PERCENT),
                flags & 0x80 != 0,
            ));
        }
        fv.sort();
        ticks.push(fv);

        let mut iv = Vec::new();
        for i in t.of(Kind::Item) {
            if i.bytes.len() < MIN_ITEM_LEN {
                eprintln!(
                    "{trace_path}: tick {} Item region too short ({} bytes, need at least {MIN_ITEM_LEN})",
                    t.number,
                    i.bytes.len()
                );
                return ExitCode::FAILURE;
            }
            iv.push((i.u32(IT_KIND), i.u32(IT_POS_X), i.u32(IT_POS_Y)));
        }
        iv.sort();
        items.push(iv);
    }
    let bytes = read(replay_path);
    let replay = replay::Replay::parse(&bytes).unwrap_or_else(|e| panic!("{replay_path}: {e}"));
    // Each frame's scene frame count and post-frame updates, in order.
    let mut frames: Vec<(i32, u32, Vec<Fighter>, Vec<Item>)> = Vec::new();
    for e in &replay.events {
        let p = &e.payload;
        let be = |at: usize| u32::from_be_bytes(p[at..at + 4].try_into().unwrap());
        match e.command {
            replay::event::FRAME_START => {
                if p.len() < 12 {
                    eprintln!(
                        "{replay_path}: FRAME_START payload too short ({} bytes, need 12)",
                        p.len()
                    );
                    return ExitCode::FAILURE;
                }
                frames.push((be(0) as i32, be(8), Vec::new(), Vec::new()));
            }
            replay::event::ITEM => {
                if p.len() < 0x1B {
                    eprintln!(
                        "{replay_path}: ITEM payload too short ({} bytes, need 27)",
                        p.len()
                    );
                    return ExitCode::FAILURE;
                }
                let Some(f) = frames.last_mut() else {
                    eprintln!("{replay_path}: an item update before a frame start");
                    return ExitCode::FAILURE;
                };
                let kind = u32::from(u16::from_be_bytes([p[4], p[5]]));
                f.3.push((kind, be(0x13), be(0x17)));
            }
            replay::event::POST_FRAME => {
                if p.len() < 0x2A {
                    eprintln!(
                        "{replay_path}: POST_FRAME payload too short ({} bytes, need 42)",
                        p.len()
                    );
                    return ExitCode::FAILURE;
                }
                let Some(f) = frames.last_mut() else {
                    eprintln!("{replay_path}: a post-frame update before a frame start");
                    return ExitCode::FAILURE;
                };
                let frame_no = be(0) as i32;
                if f.0 != frame_no {
                    eprintln!(
                        "{replay_path}: a post-frame update for frame {frame_no} outside active frame {}",
                        f.0
                    );
                    return ExitCode::FAILURE;
                }
                f.2.push((
                    p[4],
                    p[5] != 0,
                    be(0x9),
                    be(0xD),
                    be(0x15),
                    p[0x29] & 0x80 != 0,
                ));
            }
            _ => {}
        }
    }
    frames.retain(|f| !f.2.is_empty());
    for f in &mut frames {
        f.2.sort();
        f.3.sort();
    }
    type PlacementKey = Vec<(u8, bool, u32, u32, u32)>;
    let placement_key =
        |fs: &[Fighter]| -> PlacementKey { fs.iter().map(|a| (a.0, a.1, a.2, a.3, a.4)).collect() };
    let mut by_placement: HashMap<PlacementKey, Vec<usize>> = HashMap::with_capacity(ticks.len());
    for (t, fv) in ticks.iter().enumerate() {
        by_placement.entry(placement_key(fv)).or_default().push(t);
    }
    let (mut checked, mut updates, mut marked, mut unplaced, mut unplaced_in_trace, mut shifted) =
        (0, 0, 0, 0, 0, 0);
    let mut differ = Vec::new();
    let mut at: Option<(usize, u32)> = None;
    let mut anchor: Option<(usize, u32)> = None;
    let mut first = None;
    let mut parted = None;
    let mut key_buf: PlacementKey = Vec::new();
    for (frame, count, fighters, its) in &frames {
        key_buf.clear();
        key_buf.extend(fighters.iter().map(|a| (a.0, a.1, a.2, a.3, a.4)));
        let candidates: &[usize] = by_placement.get(&key_buf).map_or(&[], Vec::as_slice);
        // Maximum drift from both the previous frame's prediction and the stable segment anchor
        // so per-frame drift cannot ratchet arbitrarily far across a divergent span.
        const MAX_TICK_DRIFT: i64 = 2;
        let expected = at.map(|(t, c)| (t, t as i64 + i64::from(count.wrapping_sub(c) as i32)));
        let anchored = anchor.map(|(t, c)| t as i64 + i64::from(count.wrapping_sub(c) as i32));
        let tick = match expected {
            Some((prev_t, e)) if !candidates.is_empty() => {
                // `candidates` is sorted ascending; pick the nearest admissible tick strictly
                // after `prev_t` within `MAX_TICK_DRIFT` of both `e` and the segment anchor,
                // preferring earlier on exact ties.
                let hi = candidates.partition_point(|&t| (t as i64) < e);
                let admissible = |t: usize| {
                    t > prev_t
                        && (t as i64 - e).abs() <= MAX_TICK_DRIFT
                        && anchored.is_none_or(|ae| (t as i64 - ae).abs() <= MAX_TICK_DRIFT)
                };
                let lo = hi
                    .checked_sub(1)
                    .map(|i| candidates[i])
                    .filter(|&t| admissible(t));
                let hi_t = candidates.get(hi).copied().filter(|&t| admissible(t));
                match (lo, hi_t) {
                    (Some(lo), Some(hi_t)) => {
                        if (lo as i64 - e).abs() <= (hi_t as i64 - e).abs() {
                            Some(lo)
                        } else {
                            Some(hi_t)
                        }
                    }
                    (Some(lo), None) => Some(lo),
                    (None, Some(hi_t)) => Some(hi_t),
                    (None, None) => None,
                }
            }
            // The first frame: its fighters at their spawns stand still for a while, so the
            // frame is placed from the first frame whose fighters move instead.
            _ => None,
        };
        let mut anchored_here = false;
        let tick = match tick {
            Some(t) => t,
            None => {
                if let Some((_, e)) = expected {
                    unplaced += 1;
                    if unplaced_in_trace_range(anchored, e, ticks.len()) {
                        unplaced_in_trace += 1;
                    }
                    continue;
                }
                // Place the first frame later, from one whose fighters stand in one tick only.
                if candidates.len() == 1 {
                    let t = candidates[0];
                    first = Some((*frame, t));
                    anchor = Some((t, *count));
                    anchored_here = true;
                    t
                } else {
                    continue;
                }
            }
        };
        // Past where the two runs' items part (a draw of the random sequence another way,
        // as the inputs fall on other frames after the handoff's load), the camera frames
        // other things: the check stops there.
        if items[tick] != *its {
            parted = Some((*frame, tick));
            break;
        }
        if !anchored_here && expected.map(|(_, e)| e) != Some(tick as i64) {
            shifted += 1;
        }
        at = Some((tick, *count));
        checked += 1;
        updates += fighters.len();
        marked += fighters.iter().filter(|f| f.5).count();
        if ticks[tick] != *fighters {
            differ.push((*frame, tick));
        }
    }
    let Some((first_frame, first_tick)) = first else {
        eprintln!("{replay_path}: no frame's fighters stand in one tick of the trace");
        return ExitCode::FAILURE;
    };
    let end = match parted {
        Some((f, t)) => format!("to frame {f} (tick {t}), where the items part"),
        None => "to the recording's end".to_owned(),
    };
    println!(
        "frame {first_frame} is tick {first_tick}; {checked} frames checked {end} ({updates} post-frame updates, {marked} marked off screen), {} differ, {unplaced} past the trace or unplaced, {shifted} a tick from their scene frame count",
        differ.len()
    );
    for (frame, tick) in differ.iter().take(10) {
        let f = &frames.iter().find(|f| f.0 == *frame).unwrap().2;
        println!(
            "frame {frame} (tick {tick}): recorded {f:08X?}, trace {:08X?}",
            ticks[*tick]
        );
    }
    if checked == 0 {
        eprintln!(
            "{replay_path}: aligned at frame {first_frame} (tick {first_tick}) but checked 0 frames"
        );
        return ExitCode::FAILURE;
    }
    if unplaced_in_trace > 0 {
        eprintln!(
            "{replay_path}: {unplaced_in_trace} frame(s) expected inside the trace could not be placed"
        );
        return ExitCode::FAILURE;
    }
    if differ.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Imports every fighter in a trace into melee-sim's mirror of `Fighter` and compares it back
/// with the bytes it came from: a check of the generated mirror (offsets, widths, bitfields).
fn mirror_check(trace_path: &str) -> ExitCode {
    use melee_sim::game::mirror::{Cx, Mem, Mirror};
    use melee_sim::game::structs::Fighter;

    /// Pointers round-trip through stable stand-in handles.
    #[derive(Default)]
    struct Ids {
        handles: std::collections::HashMap<(&'static str, u32), u32>,
        data: std::collections::HashMap<u32, u32>,
        mismatches: Vec<String>,
    }
    impl Ids {
        fn handle(&mut self, kind: &'static str, addr: u32) -> Option<u32> {
            let n = self.handles.len() as u32;
            (addr != 0).then(|| *self.handles.entry((kind, addr)).or_insert(n))
        }
    }
    impl Cx for Ids {
        fn import_handle(&mut self, kind: &'static str, addr: u32) -> Option<u32> {
            self.handle(kind, addr)
        }
        fn import_data(&mut self, addr: u32) -> Option<melee_data::archive::DataRef> {
            let n = self.data.len() as u32;
            (addr != 0).then(|| melee_data::archive::DataRef {
                archive: melee_data::archive::ArchiveId(0),
                offset: *self.data.entry(addr).or_insert(n),
            })
        }
        fn compare_handle(
            &mut self,
            path: &str,
            kind: &'static str,
            ours: Option<u32>,
            theirs: u32,
        ) {
            if self.handle(kind, theirs) != ours {
                self.mismatches
                    .push(format!("{path}: handle {ours:?} vs {theirs:#x}"));
            }
        }
        fn compare_data(
            &mut self,
            path: &str,
            ours: Option<melee_data::archive::DataRef>,
            theirs: u32,
        ) {
            let t = (theirs != 0).then(|| self.data[&theirs]);
            if t != ours.map(|d| d.offset) {
                self.mismatches
                    .push(format!("{path}: data {ours:?} vs {theirs:#x}"));
            }
        }
        fn mismatch(&mut self, path: &str, ours: String, theirs: String) {
            self.mismatches.push(format!("{path}: {ours} vs {theirs}"));
        }
    }

    fn round_trip<T: Mirror>(r: &trace::Region, what: &str, ids: &mut Ids) {
        assert_eq!(r.bytes.len() as u32 % T::SIZE, 0, "trace's {what} size");
        let m = Mem {
            bytes: &r.bytes,
            base: r.address,
        };
        for i in 0..r.bytes.len() as u32 / T::SIZE {
            let at = r.address + i * T::SIZE;
            T::import(&m, at, ids).compare(&m, at, &format!("{what}[{i}]"), ids);
        }
    }

    let ticks = trace::read(trace_path);
    let mut ids = Ids::default();
    let mut fighters = 0;
    let mut others = 0;
    for t in &ticks {
        for r in &t.regions {
            match r.kind {
                Kind::Item => round_trip::<melee_sim::game::structs::Item>(r, "item", &mut ids),
                Kind::Stage => {
                    round_trip::<melee_sim::game::structs::StageInfo>(r, "stage", &mut ids)
                }
                Kind::Camera => {
                    round_trip::<melee_sim::game::structs::Camera>(r, "camera", &mut ids)
                }
                Kind::Players => {
                    round_trip::<melee_sim::game::structs::StaticPlayer>(r, "player", &mut ids)
                }
                _ => continue,
            }
            others += 1;
        }
        for r in t.of(Kind::Fighter) {
            let m = Mem {
                bytes: &r.bytes,
                base: r.address,
            };
            assert_eq!(r.bytes.len() as u32, Fighter::SIZE, "trace's Fighter size");
            let f = Fighter::import(&m, r.address, &mut ids);
            f.compare(&m, r.address, "fighter", &mut ids);
            if fighters == 0 || t.number % 300 == 0 {
                println!(
                    "tick {} port {} kind {} action {} pos {:?} percent {}",
                    t.number,
                    f.player_idx,
                    f.kind.id(),
                    f.motion_id,
                    f.cur_pos,
                    f.dmg.percent
                );
            }
            fighters += 1;
        }
    }
    println!(
        "{fighters} fighters and {others} other regions round-tripped, {} mismatches",
        ids.mismatches.len()
    );
    for m in ids.mismatches.iter().take(20) {
        println!("  {m}");
    }
    if ids.mismatches.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// What a trace holds: ticks, regions, and with memory, how often each 64 KiB of main memory
/// changed and how many bytes of pages the ticks carry.
fn trace_info(trace_path: &str) -> ExitCode {
    let mut r = trace::Reader::open(trace_path);
    let (mut ticks, mut regions, mut page_bytes) = (0u64, 0u64, 0u64);
    let mut by_block = std::collections::BTreeMap::<u32, u64>::new();
    let mut first_fighter = None;
    while let Some(t) = r.tick() {
        ticks += 1;
        regions += t.regions.len() as u64;
        if first_fighter.is_none() && t.of(Kind::Fighter).next().is_some() {
            first_fighter = Some(t.number);
        }
        for p in t.of(Kind::Page) {
            page_bytes += p.bytes.len() as u64;
            *by_block.entry(p.address & !0xFFFF).or_default() += 1;
        }
    }
    println!(
        "{ticks} ticks, {regions} regions, {page_bytes} bytes of pages; first fighter at tick {first_fighter:?}"
    );
    let mut blocks: Vec<_> = by_block.into_iter().collect();
    blocks.sort_by_key(|b| std::cmp::Reverse(b.1));
    for (at, n) in blocks.iter().take(40) {
        println!("  {at:#010x}: {n} pages");
    }
    ExitCode::SUCCESS
}

/// Main memory at the end of a tick, from a trace with memory: `len` bytes at `addr`.
fn trace_dump(trace_path: &str, tick: &str, addr: &str, len: &str) -> ExitCode {
    let num = |s: &str| u32::from_str_radix(s.trim_start_matches("0x"), 16).expect("a hex number");
    let (tick, addr, len) = (tick.parse::<u32>().expect("a tick"), num(addr), num(len));
    let mut r = trace::Reader::open(trace_path);
    let mut image = trace::Image::default();
    while let Some(t) = r.tick() {
        image.apply(&t);
        if t.number == tick {
            for row in (addr..addr + len).step_by(16) {
                let words: Vec<String> = (0..4)
                    .map(|i| format!("{:08x}", image.u32(row + 4 * i)))
                    .collect();
                println!("{row:08x}: {}", words.join(" "));
            }
            return ExitCode::SUCCESS;
        }
    }
    eprintln!("{trace_path}: no tick {tick}");
    ExitCode::FAILURE
}

/// The words of `len` bytes from `addr` at the end of each tick from `from` to `to` where they
/// changed, with the tick's time base: a static's history, for a port's timeline.
fn trace_watch(trace_path: &str, addr: &str, len: &str, range: &[&str]) -> ExitCode {
    let num = |s: &str| u32::from_str_radix(s.trim_start_matches("0x"), 16).expect("a hex number");
    let (addr, len) = (num(addr), num(len));
    let from = range
        .first()
        .map_or(0, |t| t.parse::<u32>().expect("a tick"));
    let to = range
        .get(1)
        .map_or(u32::MAX, |t| t.parse::<u32>().expect("a tick"));
    let mut r = trace::Reader::open(trace_path);
    let mut image = trace::Image::default();
    let mut last: Vec<u32> = Vec::new();
    while let Some(t) = r.tick() {
        image.apply(&t);
        if t.number < from {
            continue;
        }
        if t.number > to {
            break;
        }
        let words: Vec<u32> = (addr..addr + len)
            .step_by(4)
            .map(|a| image.u32(a))
            .collect();
        if words != last {
            let shown: Vec<String> = words
                .iter()
                .enumerate()
                .map(|(i, w)| {
                    if last.get(i) == Some(w) {
                        "........".to_owned()
                    } else {
                        format!("{w:08x}")
                    }
                })
                .collect();
            println!("{} tb {:?}: {}", t.number, image.tb, shown.join(" "));
            last = words;
        }
    }
    ExitCode::SUCCESS
}

/// Main memory at the end of each of `ticks`, from a trace with memory, written whole into
/// `out_dir` as `tTICK.mem` (24 MiB), with the tick's time base printed.
fn trace_mem(trace_path: &str, out_dir: &str, ticks: &[&str]) -> ExitCode {
    let mut want: Vec<u32> = ticks
        .iter()
        .map(|t| t.parse::<u32>().expect("a tick"))
        .collect();
    want.sort_unstable();
    let mut r = trace::Reader::open(trace_path);
    let mut image = trace::Image::default();
    while let Some(t) = r.tick() {
        image.apply(&t);
        if want.first() == Some(&t.number) {
            want.remove(0);
            let out = format!("{out_dir}/t{}.mem", t.number);
            std::fs::write(&out, &image.mem1).unwrap_or_else(|e| panic!("{out}: {e}"));
            println!("tick {}: time base {:?}, {out}", t.number, image.tb);
            if want.is_empty() {
                return ExitCode::SUCCESS;
            }
        }
    }
    eprintln!("{trace_path}: no ticks {want:?}");
    ExitCode::FAILURE
}

/// The scheduler at the end of a tick, from a trace with memory: each process link's GObjs
/// with their classifier, object and user data kinds, and processes.
fn trace_world(trace_path: &str, tick: &str) -> ExitCode {
    let tick = tick.parse::<u32>().expect("a tick");
    let mut r = trace::Reader::open(trace_path);
    let mut image = trace::Image::default();
    while let Some(t) = r.tick() {
        image.apply(&t);
        if t.number != tick {
            continue;
        }
        let heads = image
            .get_u32(melee_capture::import::sym("HSD_GObjPLinkHead"))
            .unwrap_or(0);
        let mut corrupt = false;
        let mut seen_gobj = std::collections::HashSet::new();
        let mut seen_proc = std::collections::HashSet::new();
        for link in 0..64 {
            seen_gobj.clear();
            let mut g = image.get_u32(heads.wrapping_add(4 * link)).unwrap_or(0);
            while g != 0 {
                if !seen_gobj.insert(g) {
                    eprintln!("p_link {link}: GObj pointer cycle at {g:#010x}");
                    corrupt = true;
                    break;
                }
                let Some(kinds) = image.get_u32(g) else {
                    eprintln!("p_link {link}: out-of-MEM1 GObj pointer {g:#010x}");
                    corrupt = true;
                    break;
                };
                let mut procs = Vec::new();
                seen_proc.clear();
                let mut p = image.get_u32(g.wrapping_add(0x18)).unwrap_or(0);
                while p != 0 {
                    if !seen_proc.insert(p) {
                        eprintln!("p_link {link}: GObjProc pointer cycle at {p:#010x}");
                        corrupt = true;
                        break;
                    }
                    let Some(f) = image.get_u32(p.wrapping_add(0x14)) else {
                        eprintln!("p_link {link}: out-of-MEM1 GObjProc pointer {p:#010x}");
                        corrupt = true;
                        break;
                    };
                    let name = ssbm_types::symbol_at(f).map_or("?", |s| s.1);
                    let s_link = image.get_u32(p.wrapping_add(0xC)).unwrap_or(0) >> 24;
                    procs.push(format!("{f:#010x} {name} (s_link {s_link})"));
                    p = image.get_u32(p).unwrap_or(0);
                }
                let word_c = image.get_u32(g.wrapping_add(0xC)).unwrap_or(0);
                println!(
                    "p_link {link}: {g:#010x} classifier {} obj kind {} user data kind {} procs {procs:?}",
                    kinds >> 16,
                    word_c >> 24,
                    (word_c >> 16) & 0xFF,
                );
                g = image.get_u32(g.wrapping_add(8)).unwrap_or(0);
            }
        }
        // The render links, `gx_link_max + 2` of them (the last holds the cameras).
        let gx = image
            .get_u32(melee_capture::import::sym("HSD_GObjGXLinkHead"))
            .unwrap_or(0);
        let max = image
            .get_u32(melee_capture::import::sym("HSD_GObjLibInitData"))
            .unwrap_or(0)
            >> 16
            & 0xFF;
        for link in 0..=max + 1 {
            seen_gobj.clear();
            let mut g = image.get_u32(gx.wrapping_add(4 * link)).unwrap_or(0);
            while g != 0 {
                if !seen_gobj.insert(g) {
                    eprintln!("gx_link {link}: GObj pointer cycle at {g:#010x}");
                    corrupt = true;
                    break;
                }
                let Some(f) = image.get_u32(g.wrapping_add(0x1C)) else {
                    eprintln!("gx_link {link}: out-of-MEM1 GObj pointer {g:#010x}");
                    corrupt = true;
                    break;
                };
                let name = ssbm_types::symbol_at(f).map_or("?", |s| s.1);
                let w4 = image.get_u32(g.wrapping_add(4)).unwrap_or(0);
                let hi = u64::from(image.get_u32(g.wrapping_add(0x20)).unwrap_or(0));
                let lo = u64::from(image.get_u32(g.wrapping_add(0x24)).unwrap_or(0));
                println!(
                    "gx_link {link}: {g:#010x} render {f:#010x} {name} priority {} links {:#x} kinds {:#06x}",
                    w4 >> 16 & 0xFF,
                    (hi << 32) | lo,
                    w4 & 0xFFFF,
                );
                g = image.get_u32(g.wrapping_add(0x10)).unwrap_or(0);
            }
        }
        return if corrupt {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        };
    }
    eprintln!("{trace_path}: no tick {tick}");
    ExitCode::FAILURE
}

/// Whether an unplaced replay frame belongs inside a trace of `trace_len` ticks, judged against
/// both the previous-frame prediction and the stable segment anchor so neither a `+2` nor a `-2`
/// shift near the trace tail can hide an in-trace failure.
fn unplaced_in_trace_range(anchored: Option<i64>, expected: i64, trace_len: usize) -> bool {
    let range = 0..trace_len as i64;
    range.contains(&expected) || anchored.is_some_and(|ae| range.contains(&ae))
}

#[cfg(test)]
mod tests {
    use super::unplaced_in_trace_range;

    /// An accepted `+2` or `-2` shift near the end of an 11-tick trace can push one prediction
    /// past `trace_len` while the other still places the unplaced frame inside the trace; either
    /// case must still be counted as an in-trace failure.
    #[test]
    fn unplaced_in_trace_uses_both_anchor_and_prediction() {
        assert!(unplaced_in_trace_range(Some(9), 11, 11));
        assert!(unplaced_in_trace_range(Some(11), 9, 11));
        assert!(!unplaced_in_trace_range(Some(11), 11, 11));
        assert!(unplaced_in_trace_range(None, 5, 11));
        assert!(!unplaced_in_trace_range(None, 11, 11));
    }
}
