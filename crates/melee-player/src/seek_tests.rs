//! The replay viewer's seeks change nothing a straight run computes ([`crate::viewer`]): for
//! each benchmark replay, a run that seeks to random ticks (back and on, near and far, onto and
//! just past keyframes, to the first tick and the replay's end), frame-advances and rewinds
//! and plays on to the match's end, where the replay stays on its last frame (`Viewer::finish`), then seeks back from there, finds every tick's state after each seek equal to the straight run's bit for bit
//! (`StateEq`'s hash, the state then compared field by field where it differs), every tick's
//! mix the straight run's samples from the seek's first tick on, and the frames drawn after a
//! seek (by the frame builder and renderer that drew before it, as the player's) the straight
//! run's pixel for pixel (as `live_tests` reads frames back). Rewinding's states are checked
//! too; its frames skip the warm-up and aren't. Reports the keyframes' memory and the seeks'
//! times (indicative on any one machine). Skips without `SSBM_DISC` (the frames without a
//! hardware GPU).
//!
//! The states and the mix play every replay to its end; the frames, the first [`FRAME_TICKS`]
//! ticks of each (`SEEK_TEST_FULL=1` plays them all the way). `SEEK_TEST_REPLAYS=A.slp;B.slp`
//! (the platform's path list) plays those replays instead, with `SEEK_TEST_FP=slippi` for
//! Slippi replays.

use std::time::{Duration, Instant};

use melee_data::disc::Disc;
use melee_sim::input::pad::PadStatus;
use melee_sim::state_eq::{StateEq, StateHasher};
use melee_slippi::Replay;

use crate::Session;
use crate::predict_tests::disc;
use crate::viewer::{Step, Viewer};

const BENCH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/bench/");

/// The ticks of each replay whose frames are checked.
const FRAME_TICKS: u64 = 1800;
/// The ticks played and compared after each seek.
const AFTER: u64 = 40;

/// The replays checked: the benchmark matches, or `SEEK_TEST_REPLAYS`'.
fn replays() -> Vec<String> {
    let fp = match std::env::var("SEEK_TEST_FP").as_deref() {
        Ok("slippi") => melee_sim::gekko_fp::FpMode::Slippi,
        _ => melee_sim::gekko_fp::FpMode::Hardware,
    };
    melee_sim::gekko_fp::set_fp_mode(fp);
    match std::env::var_os("SEEK_TEST_REPLAYS") {
        Some(list) => std::env::split_paths(&list)
            .map(|p| p.to_string_lossy().into_owned())
            .collect(),
        None => [
            "fox-fox-fd.slp",
            "fox-marth-bf.slp",
            "fox-marth-fd.slp",
            "fox-marth-ps.slp",
            "ganon-captain-fd.slp",
            "ics-peach-ps.slp",
        ]
        .iter()
        .map(|n| format!("{BENCH}{n}"))
        .collect(),
    }
}

/// The replay's match, before its first tick, with its sound mixed (not played).
fn start(disc: &Disc, path: &str) -> Session {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("{path}: {e}"));
    let replay = Replay::parse(&bytes).expect("a replay");
    let settings = melee_sim::game::vs_match::Settings::from_replay(&melee_slippi::start(&replay))
        .expect("its settings");
    Session::begin(disc, &settings, Some(replay), false).expect("the match")
}

fn state_hash(s: &Session) -> u64 {
    let mut h = StateHasher::new();
    s.game().state_hash(&mut h);
    h.finish()
}

fn mix_hash(s: &Session) -> u64 {
    let mut h = StateHasher::new();
    for x in s.sound.as_ref().expect("the sound").samples() {
        h.word(u64::from(x[0] as u16) | u64::from(x[1] as u16) << 16);
    }
    h.finish()
}

fn pixels_hash(rgba: &[u8]) -> u64 {
    let mut h = StateHasher::new();
    h.bytes(rgba);
    h.finish()
}

/// A frame builder and renderer drawing at the console's size, each frame read back.
struct Pair {
    frames: melee_render::frame::Frames,
    gpu: melee_render::gpu::Gpu,
}

impl Pair {
    fn new(gpu: &crate::present::Gpu, dol: &[u8]) -> Pair {
        Pair::read_back(gpu, dol, true)
    }

    /// Its frames read back (to compare) or not (`seek_times` without `SEEK_BENCH_READBACK`).
    fn read_back(gpu: &crate::present::Gpu, dol: &[u8], readback: bool) -> Pair {
        let mut frames = melee_render::frame::Frames::new();
        frames.space.load_dol(dol);
        let mut r = crate::pipelines::renderer(gpu, 1, 1, crate::present::Aspect::GAME);
        r.xfb_readback = readback;
        Pair {
            frames,
            gpu: crate::gpu_for(r, true, false),
        }
    }

    /// Draws a frame without looking at it.
    fn draw_only(&mut self, s: &Session, draws: &[melee_sim::hsd::display::Draw]) {
        let fifo = self.frames.frame(s.game(), s.data(), draws);
        self.gpu.run(&self.frames.space, s.data(), &fifo, None);
    }

    fn draw(&mut self, s: &Session, draws: &[melee_sim::hsd::display::Draw]) -> u64 {
        let fifo = self.frames.frame(s.game(), s.data(), draws);
        let image = self
            .gpu
            .run(&self.frames.space, s.data(), &fifo, None)
            .pop();
        pixels_hash(&image.expect("the frame copied").rgba)
    }
}

/// What the straight run computed after each tick (index: the tick less one).
struct Straight {
    states: Vec<u64>,
    mixes: Vec<u64>,
    /// The frame's pixels, for a tick that drew one within the ticks drawn.
    frames: Vec<Option<u64>>,
    /// The first 700 ticks' time.
    first_ticks: Duration,
}

/// Plays the replay straight to its end (or `limit` ticks), drawing its first `drawn` ticks'
/// frames with `pair`.
fn straight(disc: &Disc, path: &str, limit: u64, mut pair: Option<&mut Pair>) -> Straight {
    let mut s = start(disc, path);
    let none = [PadStatus::default(); 4];
    let mut out = Straight {
        states: Vec::new(),
        mixes: Vec::new(),
        frames: Vec::new(),
        first_ticks: Duration::ZERO,
    };
    let t0 = Instant::now();
    for t in 0..limit {
        if t == 700 {
            out.first_ticks = t0.elapsed();
        }
        let f = s.tick(none);
        out.states.push(state_hash(&s));
        out.mixes.push(mix_hash(&s));
        out.frames.push(match &mut pair {
            Some(p) if !f.draws.is_empty() => Some(p.draw(&s, &f.draws)),
            _ => None,
        });
        let ended = s.ended;
        s.recycle(f);
        if ended {
            break;
        }
    }
    out
}

/// Where the state after `tick` ticks first differs from the straight run's, played again.
fn where_it_differs(disc: &Disc, path: &str, s: &Session, tick: u64) -> String {
    let mut want = start(disc, path);
    let none = [PadStatus::default(); 4];
    for _ in 0..tick {
        let f = want.tick(none);
        want.recycle(f);
    }
    s.game().state_diff(want.game()).map_or_else(
        || "nowhere the diff sees".to_owned(),
        |d| format!("game{d}"),
    )
}

/// A seek's target, or another thing the viewer does, as the check scripts it.
#[derive(Clone, Copy, Debug)]
enum Move {
    Seek(u64),
    /// Rewinding this many ticks, then letting go (a seek where it stopped).
    Rewind(u64),
    /// Playing on to the match's end, where the replay stays on its last frame, paused
    /// ([`Viewer::finish`], as the player does there).
    ToEnd,
}

/// The moves for a replay `end` ticks long (the tick reading past its last frame), within
/// `within` ticks: fixed ones and random ones from a seed.
fn moves(end: u64, within: u64, seed: u64) -> Vec<Move> {
    let top = end.min(within);
    let k = crate::viewer::KEYFRAME_TICKS;
    let w = crate::viewer::WARM_FRAMES;
    let mut x = seed | 1;
    let mut random = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        1 + x % (top - 1)
    };
    let mut m = vec![
        Move::Seek(1),
        Move::Seek(top * 3 / 4),
        Move::Seek(random()),
        Move::Seek(k),
        Move::Seek(k + 1),
        Move::Seek(k + w - 1),
        Move::Seek(2 * k + w),
        Move::Rewind(25),
        Move::Seek(random()),
        Move::Seek(random()),
    ];
    let r = random();
    m.push(Move::Seek(r));
    m.push(Move::Seek(r + 5));
    m.push(Move::Seek(random()));
    m.push(Move::Rewind(12));
    m.push(Move::Seek(random()));
    // Back 35 ticks from where a seek played on: on Pokémon Stadium, a seek back at 1,183 to 1,148
    // once found the big screen going back, at 1,159, to a screen last copied before the
    // seek's last 10 ticks.
    for t in [1143, 1400, 1650] {
        if t + 5 + AFTER <= top {
            m.push(Move::Seek(t));
            m.push(Move::Seek(t + 5));
        }
    }
    if end <= within {
        m.push(Move::Seek(end.saturating_sub(10)));
        m.push(Move::Seek(end));
        // From the end, back.
        m.push(Move::ToEnd);
        m.push(Move::Seek(end.saturating_sub(100)));
    }
    m
}

/// A replay's seed for its random moves: its file's name's, so it's the same whichever replays
/// run (`SEEK_TEST_SEED` gives another).
fn seed(path: &str) -> u64 {
    if let Some(n) = std::env::var("SEEK_TEST_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        return n;
    }
    let name = std::path::Path::new(path)
        .file_name()
        .map_or_else(Default::default, |n| n.to_string_lossy().into_owned());
    let mut h = StateHasher::new();
    h.bytes(name.as_bytes());
    h.finish()
}

/// What the viewing run found.
#[derive(Debug, Default)]
struct Viewed {
    seeks: u32,
    ticks_compared: u64,
    frames_compared: u64,
    rewound: u64,
    /// Where the match ended, played to it.
    ended_at: Option<u64>,
    /// The seeks' frames drawn and not shown (the warm-up's, and the screens' copies'), and the
    /// most one seek drew.
    unshown: u64,
    most_unshown: u64,
    /// The most ticks a seek ran one after another before drawing (from a keyframe or from
    /// where the replay was, to its next stretch drawn).
    longest_run: u64,
    /// The seeks whose every run of ticks before a stretch drawn was shorter than a keyframe's
    /// stretch: how many, their time and the slowest.
    near: u32,
    near_time: Duration,
    slowest: Duration,
    /// The seeks that ran further (past the keyframes kept): how many, the ticks they ran, their
    /// time.
    far: u32,
    far_ticks: u64,
    far_time: Duration,
    /// The first 700 ticks' time, played (beside the keyframes built ahead, when they are).
    first_ticks: Duration,
}

/// Plays the replay with the viewer: 700 ticks straight (keyframes kept as it plays), then
/// `moves`, each followed by [`AFTER`] ticks played on; every tick's state and mix compared
/// with `want`'s, and with `pair` every frame drawn, warm-up's included, its shown ones compared.
fn view(
    disc: &Disc,
    path: &str,
    want: &Straight,
    moves: &[Move],
    mut pair: Option<&mut Pair>,
    ahead: bool,
) -> (Viewed, Viewer) {
    let mut s = start(disc, path);
    let mut v = Viewer::new(&s).expect("a replay's viewer");
    if ahead {
        // At the normal priority: at the player's lowest, a loaded machine's other work (a merge
        // check's builds, CI's small runners) starves the thread, and this waits for all of it.
        v.build_ahead_at(&s, false);
    }
    let none = [PadStatus::default(); 4];
    let mut tick = 0u64;
    let mut found = Viewed::default();
    let check = |s: &Session, tick: u64, frame: Option<u64>, found: &mut Viewed| {
        let i = (tick - 1) as usize;
        if state_hash(s) != want.states[i] {
            panic!(
                "{path}: the state after tick {tick} differs from the straight run's at {}",
                where_it_differs(disc, path, s, tick)
            );
        }
        assert!(
            mix_hash(s) == want.mixes[i],
            "{path}: tick {tick}'s mix differs from the straight run's"
        );
        found.ticks_compared += 1;
        if let (Some(got), Some(Some(want))) = (frame, want.frames.get(i)) {
            assert!(
                got == *want,
                "{path}: tick {tick}'s frame differs from the straight run's"
            );
            found.frames_compared += 1;
        }
    };
    // Plays on `n` ticks (or to the end), each compared.
    let play = |s: &mut Session,
                v: &mut Viewer,
                tick: &mut u64,
                n: u64,
                pair: &mut Option<&mut Pair>,
                found: &mut Viewed| {
        for _ in 0..n {
            if s.ended {
                return;
            }
            let f = s.tick(none);
            *tick += 1;
            v.ticked(s, *tick, Some(&f.draws));
            let frame = match pair {
                Some(p) if !f.draws.is_empty() => Some(p.draw(s, &f.draws)),
                _ => None,
            };
            check(s, *tick, frame, found);
            s.recycle(f);
        }
    };
    let t0 = Instant::now();
    play(&mut s, &mut v, &mut tick, 700, &mut pair, &mut found);
    found.first_ticks = t0.elapsed();
    if ahead {
        // Every keyframe built ahead, before the moves: waited for as long as the thread moves
        // on, given up only after 600 s without a tick.
        let (mut since, mut reached) = (Instant::now(), 0);
        while let Some((r, false)) = v.ahead() {
            if r > reached {
                (since, reached) = (Instant::now(), r);
            }
            assert!(
                since.elapsed() < Duration::from_secs(600),
                "{path}: the keyframes built ahead stopped at tick {reached}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(v.ahead().is_some(), "{path}: no keyframes built ahead");
        v.take_ahead();
    }
    for &m in moves {
        eprintln!("{path}: at tick {tick}, {m:?}");
        let target = match m {
            Move::Seek(t) => t,
            Move::ToEnd => {
                play(&mut s, &mut v, &mut tick, u64::MAX, &mut pair, &mut found);
                assert!(s.ended, "{path}: no end");
                v.finish();
                assert!(
                    v.finished && v.paused && !v.plays(),
                    "{path}: not stopped at its end"
                );
                let bar = v.bar_text(tick);
                assert!(
                    bar.status.starts_with(crate::viewer::END.get()),
                    "{path}: {}",
                    bar.status
                );
                found.ended_at = Some(tick);
                continue;
            }
            Move::Rewind(n) => {
                v.rewinding = Some(Instant::now());
                for _ in 0..n {
                    let Some(f) = v.rewind_step(&mut s, tick) else {
                        break;
                    };
                    tick -= 1;
                    let i = (tick - 1) as usize;
                    assert!(
                        state_hash(&s) == want.states[i],
                        "{path}: rewound to tick {tick}, the state differs from the straight run's at {}",
                        where_it_differs(disc, path, &s, tick)
                    );
                    found.rewound += 1;
                    s.recycle(f);
                }
                v.rewinding = None;
                tick
            }
        };
        let t0 = Instant::now();
        v.begin_seek(&mut s, tick, target);
        let target = v.seek.expect("the seek").target;
        // The ticks it ran, the most it ran one after another before a frame it drew, and the
        // frames it drew unshown.
        let (mut ran, mut quiet, mut longest, mut unshown) = (0, 0, 0, 0);
        let shown = loop {
            let step = v.seek_step(&mut s);
            ran += 1;
            // As the player does: the screens' copies forgotten before the next frame drawn.
            let forget = v.take_forget();
            if let Some(p) = &mut pair {
                p.gpu.forget_images(&p.frames.space, &forget);
            }
            match step {
                Step::Waiting => {}
                Step::Quiet => {
                    quiet += 1;
                    longest = longest.max(quiet);
                }
                Step::Warm(f) => {
                    quiet = 0;
                    unshown += 1;
                    if let Some(p) = &mut pair {
                        p.draw(&s, &f.draws);
                    }
                    s.recycle(f);
                }
                Step::Done(f) | Step::Ended(f) => break f,
            }
        };
        let took = t0.elapsed();
        found.seeks += 1;
        found.unshown += unshown;
        found.most_unshown = found.most_unshown.max(unshown);
        found.longest_run = found.longest_run.max(longest);
        if longest < v.keyframes.every() {
            found.near += 1;
            found.near_time += took;
            found.slowest = found.slowest.max(took);
        } else {
            found.far += 1;
            found.far_ticks += ran;
            found.far_time += took;
        }
        tick = target;
        let frame = match &mut pair {
            Some(p) if !shown.draws.is_empty() => Some(p.draw(&s, &shown.draws)),
            _ => None,
        };
        check(&s, tick, frame, &mut found);
        s.recycle(shown);
        if let Some(snd) = &mut s.sound {
            snd.quiet = false;
        }
        assert!(!v.finished, "{path}: still at its end after a seek");
        play(&mut s, &mut v, &mut tick, AFTER, &mut pair, &mut found);
    }
    (found, v)
}

/// Every tick's state and mix after random seeks and rewinds equal the straight run's, over
/// every benchmark replay to its end.
#[test]
fn seeks_reach_the_straight_runs_state_and_mix() {
    crate::on_game_stack(|| {
        let Some(disc) = disc() else { return };
        for path in &replays() {
            let want = straight(&disc, path, u64::MAX, None);
            let probe = start(&disc, path);
            let end = Viewer::new(&probe).expect("a viewer").end();
            drop(probe);
            assert!(
                want.states.len() as u64 > end,
                "{path}: ended before its last frame"
            );
            let moves = moves(end, u64::MAX, 0x9E37_79B9_7F4A_7C15 ^ seed(path));
            let (found, v) = view(&disc, path, &want, &moves, None, false);
            let bytes = v.keyframes.bytes(crate::viewer::STATE_BYTES);
            eprintln!(
                "{path}: {found:?}; {} keyframes every {} ticks, about {:.0} MB; a seek within the keyframes {:.0} ms on average, {:.0} ms the slowest; past them {:.2} ms a tick (indicative)",
                v.keyframes.len(),
                v.keyframes.every(),
                bytes as f64 / 1e6,
                found.near_time.as_secs_f64() * 1000.0 / f64::from(found.near.max(1)),
                found.slowest.as_secs_f64() * 1000.0,
                found.far_time.as_secs_f64() * 1000.0 / found.far_ticks.max(1) as f64
            );
            assert!(found.rewound >= 30, "{path}: rewound {}", found.rewound);
            assert!(found.ended_at.is_some(), "{path}: never played to its end");
        }
    });
}

/// The keyframes built ahead ([`crate::viewer::Ahead`]) are the straight run's and are used: for
/// every benchmark replay, with the keyframes built on their own thread as 700 ticks play (each
/// played tick's state and mix the straight run's: the shown run is untouched), then every
/// seek of the state and mix check's starts within a keyframe's stretch of its target and
/// reaches the straight run's state and mix, through to the end. Reports the first ticks' time
/// played beside the thread against the straight run's (indicative on any one machine).
#[test]
fn keyframes_built_ahead_are_the_straight_runs_and_used() {
    crate::on_game_stack(|| {
        let Some(disc) = disc() else { return };
        for path in &replays() {
            let want = straight(&disc, path, u64::MAX, None);
            let probe = start(&disc, path);
            let end = Viewer::new(&probe).expect("a viewer").end();
            drop(probe);
            let moves = moves(end, u64::MAX, 0xA076_1D64_78BD_642F ^ seed(path));
            let (found, v) = view(&disc, path, &want, &moves, None, true);
            let every = v.keyframes.every();
            eprintln!(
                "{path}: {found:?}; {}; the first 700 ticks {:.3} ms a tick beside the thread, {:.3} straight (indicative)",
                v.summary(),
                found.first_ticks.as_secs_f64() * 1000.0 / 700.0,
                want.first_ticks.as_secs_f64() * 1000.0 / 700.0,
            );
            assert!(
                v.keyframes.len() as u64 > end / every,
                "{path}: not every keyframe built ahead"
            );
            assert_eq!(
                found.far, 0,
                "{path}: a seek started further than a keyframe's stretch from its target"
            );
            assert!(found.ended_at.is_some(), "{path}: never played to its end");
        }
    });
}

/// The frames after a seek, drawn by the frame builder and renderer that drew before it, are the
/// straight run's pixel for pixel: within each benchmark replay's first [`FRAME_TICKS`] ticks
/// (Pokémon Stadium's screen, which shows the last frame's picture, starts within them).
#[test]
fn frames_after_a_seek_are_the_straight_runs() {
    crate::on_game_stack(|| {
        let Some(disc) = disc() else { return };
        let Some(gpu) = crate::present::Gpu::for_tests() else {
            eprintln!("skipped: no hardware GPU");
            return;
        };
        let full = std::env::var_os("SEEK_TEST_FULL").is_some();
        let within = if full { u64::MAX } else { FRAME_TICKS };
        for path in &replays() {
            let dol = start(&disc, path).dol.clone();
            let mut p = Pair::new(&gpu, &dol);
            let want = straight(&disc, path, within, Some(&mut p));
            let probe = start(&disc, path);
            let end = Viewer::new(&probe).expect("a viewer").end();
            drop(probe);
            let moves = moves(
                end,
                want.states.len() as u64 - AFTER,
                0x5851_F42D ^ seed(path),
            );
            let mut p = Pair::new(&gpu, &dol);
            let (found, _) = view(&disc, path, &want, &moves, Some(&mut p), false);
            eprintln!("{path}: {found:?}");
            assert!(found.frames_compared > 400, "{path}: {found:?}");
        }
    });
}

/// On Pokémon Stadium a seek draws only the frames the screens' copies at its target need
/// ([`crate::viewer::Screens`]), and every frame after it is still the straight run's pixel for
/// pixel: both Pokémon Stadium benchmark replays played to their ends, every frame drawn, with
/// the keyframes and the screens' ticks built ahead, the state and mix check's seeks and 24
/// random ones more. A seek draws at most 100 frames, 50 on average (indicative: the ticks
/// before them it runs with the state-only pass, a keyframe's stretch at most each).
#[test]
fn stadium_seeks_draw_only_what_the_screens_need() {
    crate::on_game_stack(|| {
        let Some(disc) = disc() else { return };
        let Some(gpu) = crate::present::Gpu::for_tests() else {
            eprintln!("skipped: no hardware GPU");
            return;
        };
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Hardware);
        for name in ["fox-marth-ps.slp", "ics-peach-ps.slp"] {
            let path = &format!("{BENCH}{name}");
            let dol = start(&disc, path).dol.clone();
            let mut p = Pair::new(&gpu, &dol);
            let want = straight(&disc, path, u64::MAX, Some(&mut p));
            let probe = start(&disc, path);
            let end = Viewer::new(&probe).expect("a viewer").end();
            drop(probe);
            let mut m = moves(end, u64::MAX, 0x2545_F491_4F6C_DD1D ^ seed(path));
            let mut x = 0x9E37_79B9 ^ seed(path) | 1;
            let at = m.len() - 4;
            for _ in 0..24 {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                m.insert(at, Move::Seek(1 + x % (end - AFTER - 1)));
            }
            m.splice(at..at, extra_seeks(name));
            let mut p = Pair::new(&gpu, &dol);
            let (found, v) = view(&disc, path, &want, &m, Some(&mut p), true);
            eprintln!("{path}: {found:?}; {}", v.summary());
            assert!(
                // Every tick that drew a frame (all but the render skips' every 1,001).
                found.frames_compared > 2000
                    && found.frames_compared * 100 >= found.ticks_compared * 99,
                "{path}: {found:?}"
            );
            assert!(
                found.most_unshown <= 100 && found.unshown <= 50 * u64::from(found.seeks),
                "{path}: the seeks drew {} frames unshown, {} the most",
                found.unshown,
                found.most_unshown
            );
            assert_eq!(found.far, 0, "{path}: a seek ran past a keyframe's stretch");
        }
    });
}

/// More seeks for a replay named `name`, from `SEEK_TEST_EXTRA`: `NAME:A-B/N+A-B/N;NAME:...`, a
/// seek to every Nth tick from A to B (each played on 40 ticks), to search a stretch closely.
fn extra_seeks(name: &str) -> Vec<Move> {
    let Ok(spec) = std::env::var("SEEK_TEST_EXTRA") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in spec.split(';') {
        let Some((n, ranges)) = item.split_once(':') else {
            continue;
        };
        if n != name {
            continue;
        }
        for r in ranges.split('+') {
            let parse = || -> Option<(u64, u64, u64)> {
                let (ab, step) = r.split_once('/')?;
                let (a, b) = ab.split_once('-')?;
                Some((a.parse().ok()?, b.parse().ok()?, step.parse().ok()?))
            };
            let (a, b, step) = parse().unwrap_or_else(|| panic!("SEEK_TEST_EXTRA: {r:?}"));
            out.extend((a..=b).step_by(step.max(1) as usize).map(Move::Seek));
        }
    }
    out
}

/// A seek while the frames are paced with Extrapolate, each tick run beside them as the player
/// runs it (`App::tick_beside`: the frames draw a copy of what the latest tick left, made after
/// the tick with its prediction, `paced::Back::fill`): the seek marks the copy stale
/// (`Paced::state_changed`, as the viewer does before it), so no frame draws the latest tick's
/// draws meanwhile, and the next tick beside the frames copies the state the seek left, not the
/// one before it.
#[test]
fn a_seek_while_paced_refreshes_the_frames_copy() {
    crate::on_game_stack(|| {
        let Some(disc) = disc() else { return };
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Hardware);
        let path = format!("{BENCH}ganon-captain-fd.slp");
        let mut s = start(&disc, &path);
        let mut v = Viewer::new(&s).expect("a replay's viewer");
        let mut paced = crate::paced::Paced::default();
        let mode = crate::pacing::Mode::Extrapolate;
        let none = [PadStatus::default(); 4];
        let due = Instant::now();
        // The copy matches the real state, the mix log aside (the copy holds none).
        let same = |paced: &crate::paced::Paced, s: &Session| {
            let mut diffs = Vec::new();
            let shown = paced.shown().expect("a current copy");
            shown.game().state_diffs(s.game(), &mut diffs);
            diffs.retain(|d| !d.path().contains("audio.mix"));
            diffs.first().map(|d| d.path())
        };
        let mut tick = 0;
        for _ in 0..400 {
            paced.make_current(&s.run);
            let f = s.tick(none);
            tick += 1;
            v.ticked(&s, tick, Some(&f.draws));
            crate::fill_back(&mut paced.back, &s, mode, &f, none, true);
            if let Some(old) = paced.landed(mode, s.game(), f, due) {
                s.recycle(old);
            }
        }
        assert_eq!(same(&paced, &s), None, "the landed copy isn't the state");
        assert!(paced.draws(mode, 0.5).is_some());
        // A seek back, as the player makes one.
        paced.state_changed();
        v.begin_seek(&mut s, tick, 120);
        loop {
            match v.seek_step(&mut s) {
                Step::Waiting | Step::Quiet => {}
                Step::Warm(f) => s.recycle(f),
                Step::Done(f) | Step::Ended(f) => {
                    s.recycle(f);
                    break;
                }
            }
        }
        assert!(
            paced.draws(mode, 0.5).is_none(),
            "a frame would draw the tick before the seek on the state after it"
        );
        // The next tick beside the frames: meanwhile they draw a copy of the state the seek left.
        paced.make_current(&s.run);
        assert_eq!(
            same(&paced, &s),
            None,
            "the frames' copy isn't the state the seek left"
        );
    });
}

/// Times seeks as the player makes them (`--ignored`; indicative on any one machine, the
/// worker's exclusive runner gives the deciding numbers): for each replay, its keyframes and
/// Pokémon Stadium's screens built ahead first ([`crate::viewer::Ahead`]), then a seek from the
/// start to the end, from the end back to the start, five seconds on and back from the middle,
/// and `SEEK_BENCH_RANDOM` (default 20) random seeks, each frame a seek draws drawn at the
/// console's size, not read back (as the player draws them unshown; `SEEK_BENCH_READBACK=1`
/// reads each back, as the frames check does, which waits for the GPU each frame). Prints each
/// replay's times and the slowest seek of all.
#[test]
#[ignore]
fn seek_times() {
    crate::on_game_stack(|| {
        let Some(disc) = disc() else { return };
        let Some(gpu) = crate::present::Gpu::for_tests() else {
            eprintln!("skipped: no hardware GPU");
            return;
        };
        let random: u64 = std::env::var("SEEK_BENCH_RANDOM")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(20);
        let mut slowest = (Duration::ZERO, String::new());
        for path in &replays() {
            let mut s = start(&disc, path);
            let dol = s.dol.clone();
            let readback = std::env::var_os("SEEK_BENCH_READBACK").is_some();
            let mut p = Pair::read_back(&gpu, &dol, readback);
            let mut v = Viewer::new(&s).expect("a replay's viewer");
            let built = Instant::now();
            v.build_ahead(&s);
            let none = [PadStatus::default(); 4];
            let mut tick = 0;
            // The first tick played, as the player does, while the keyframes are built.
            let f = s.tick(none);
            tick += 1;
            v.ticked(&s, tick, Some(&f.draws));
            p.draw_only(&s, &f.draws);
            s.recycle(f);
            while !v.ahead().is_some_and(|(_, done)| done) {
                std::thread::sleep(Duration::from_millis(20));
            }
            v.take_ahead();
            let built = built.elapsed();
            let end = v.end();
            let mut seek = |v: &mut Viewer, s: &mut Session, tick: &mut u64, to: u64| {
                let t0 = Instant::now();
                v.begin_seek(s, *tick, to);
                let mut drawn = 0;
                loop {
                    let step = v.seek_step(s);
                    let forget = v.take_forget();
                    p.gpu.forget_images(&p.frames.space, &forget);
                    match step {
                        Step::Waiting | Step::Quiet => {}
                        Step::Warm(f) => {
                            drawn += 1;
                            p.draw_only(s, &f.draws);
                            s.recycle(f);
                        }
                        Step::Done(f) | Step::Ended(f) => {
                            p.draw_only(s, &f.draws);
                            s.recycle(f);
                            break;
                        }
                    }
                }
                *tick = v.sought.expect("the seek").at;
                if let Some(snd) = &mut s.sound {
                    snd.quiet = false;
                }
                (t0.elapsed(), drawn)
            };
            let ms = |d: Duration| d.as_secs_f64() * 1000.0;
            let mut line = format!(
                "{path}: {end} ticks, built ahead in {:.1} s;",
                built.as_secs_f64()
            );
            let mut times = Vec::new();
            for (what, to) in [
                ("start to end", end),
                ("end to start", 1),
                ("to the middle", end / 2),
                ("5 s on", end / 2 + 300),
                ("5 s back", end / 2),
            ] {
                let (t, n) = seek(&mut v, &mut s, &mut tick, to);
                line += &format!(" {what} {:.0} ms ({n} drawn),", ms(t));
                times.push(t);
            }
            let mut x = 0x2545_F491 ^ seed(path) | 1;
            let mut rand = Vec::new();
            for _ in 0..random {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let (t, _) = seek(&mut v, &mut s, &mut tick, 1 + x % (end - 1));
                rand.push(t);
            }
            rand.sort();
            if let (Some(max), false) = (rand.last(), rand.is_empty()) {
                let mean = rand.iter().sum::<Duration>() / rand.len() as u32;
                line += &format!(
                    " {random} random: mean {:.0} ms, median {:.0}, slowest {:.0}",
                    ms(mean),
                    ms(rand[rand.len() / 2]),
                    ms(*max)
                );
                times.push(*max);
            }
            eprintln!("{line}");
            if let Some(&t) = times.iter().max()
                && t > slowest.0
            {
                slowest = (t, path.clone());
            }
        }
        eprintln!(
            "the slowest seek: {:.0} ms, {}",
            slowest.0.as_secs_f64() * 1000.0,
            slowest.1
        );
    });
}
