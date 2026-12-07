//! Scene loads from power-on: a tick that loads runs the load's whole length on Melee's
//! timeline, and the player plays all of it. Skips without `SSBM_DISC`.

use std::time::{Duration, Instant};

use melee_audio::Simulated;
use melee_sim::audio::clock::{DiscSpeed, TB_HZ};
use melee_sim::game::gm::machine::Phase;

use crate::Session;
use crate::holds::Holds;
use crate::jit;
use crate::pacing::Mode;
use melee_sim::game::gm::GameMode;

/// The console from power-on, muted: with a blank card and the controllers given, or playing the
/// recorded session `inputs` with its card, at `disc_speed` (or the default when `None`).
fn console_with(inputs: Option<&str>, disc_speed: Option<DiscSpeed>) -> Option<Session> {
    let disc = std::env::var("SSBM_DISC").ok()?;
    melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Hardware);
    let mut args = crate::parse_args_from(Vec::new()).expect("the defaults");
    // The scripted ways in are Vanilla's (the memory card scene, the hardware's floating point),
    // whatever the player's default ruleset.
    args.ruleset = melee_sim::game::state::Ruleset::Vanilla;
    args.disc_speed = disc_speed;
    args.disc = disc;
    args.mute = true;
    args.bench = Some(0);
    let feed = inputs.map(|p| {
        melee_sim::game::inputs::Recording::read(std::path::Path::new(p)).expect("the recording")
    });
    Some(Session::power_on(&args, None, feed, None).expect("the power-on"))
}

/// The console from power-on at retail drive pace (`DiscSpeed::Drive`), preserving full
/// console-length scene-load test coverage.
fn console(inputs: Option<&str>) -> Option<Session> {
    console_with(inputs, Some(DiscSpeed::Drive))
}

/// Where Melee's timeline is.
fn now(s: &Session) -> u64 {
    s.game().audio.clock.as_ref().map_or(0, |c| c.now)
}

/// The mode the scene loop runs, if one does.
fn mode(s: &Session) -> Option<u8> {
    match s.game().machine.phase {
        Phase::Scene { mode, .. } => Some(mode),
        _ => None,
    }
}

/// The scripted way into VS mode from power-on and back: Start every half second through the
/// opening movie and the title, then from the main menu's first tick down to VS mode, A into
/// it and A again into Melee's character select, B held back out to the main menu.
fn vs_entry(s: &Session, t: u64, menu: &mut Option<u64>) -> melee_sim::input::controller::PadData {
    const IN_AND_OUT: &str = "down@100-102,a@160-162,a@260-262,b@600-660";
    if menu.is_none() && mode(s) == Some(GameMode::Menu.id()) {
        *menu = Some(t);
    }
    match *menu {
        Some(m) => Holds::parse(IN_AND_OUT).unwrap().at(t - m),
        None if t % 30 < 3 => Holds::parse("start@0-0").unwrap().at(0),
        None => Holds::default().at(0),
    }
}

/// The player's loop against a simulated device, on a fake clock: each tick starts when the
/// scheduler plans it (the fixed timer), takes the host 1 ms (60 ms when it loads a scene, longer
/// than the sound queued holds), and pushes its samples as the player does; the device's
/// 128-sample callbacks at 48 kHz run as time passes. `rule` false plays it as the player did
/// before long ticks: every push a tick's, no wait. What came of it: the samples mixed, those
/// dropped, the long ticks, the VS mode's character select reached and what the device played.
struct Played {
    mixed: usize,
    dropped: usize,
    skips: u32,
    long: Vec<(u64, Duration, usize)>,
    reached_vs: bool,
    heard: Vec<[f32; 2]>,
}

fn play(rule: bool, ticks: u64) -> Option<Played> {
    play_with(rule, ticks, Some(DiscSpeed::Drive))
}

fn play_with(rule: bool, ticks: u64, disc_speed: Option<DiscSpeed>) -> Option<Played> {
    let mut s = console_with(None, disc_speed)?;
    let mut out = Simulated::new(48_000);
    let t0 = Instant::now();
    let tick = Duration::from_secs_f64(1.0 / crate::TICK_RATE);
    let mut jit = jit::Scheduler::new(tick, jit::DEFAULT_MARGIN, t0);
    let (mut clock, mut device) = (t0, t0);
    let callback = Duration::from_secs_f64(128.0 / 48_000.0);
    let mut menu = None;
    let mut played = Played {
        mixed: 0,
        dropped: 0,
        skips: 0,
        long: Vec::new(),
        reached_vs: false,
        heard: Vec::new(),
    };
    for t in 0..ticks {
        let plan = jit.plan(clock, jit::Policy::Timer, None);
        clock = clock.max(plan.start);
        let pads = vs_entry(&s, t, &mut menu);
        let f = s.tick(pads);
        s.recycle(f);
        played.reached_vs |= mode(&s) == Some(GameMode::Vs.id());
        let length = s.length.expect("a timeline");
        let long = jit::is_long(length, tick);
        // The host's time for the tick, the device playing meanwhile.
        clock += Duration::from_millis(if long { 60 } else { 1 });
        while device + callback <= clock {
            out.fill(128, |x| played.heard.push(x));
            device += callback;
        }
        let samples = s.sound.as_ref().expect("the sound").samples();
        played.mixed += samples.len();
        if long {
            played.long.push((t, length, samples.len()));
        }
        if rule && long {
            out.push_long(samples);
        } else {
            out.push(samples);
        }
        jit.ran(&plan);
        if rule {
            jit.took(length, out.stats().dry);
        }
    }
    let stats = out.stats();
    played.skips = stats.skips;
    played.dropped = out.dropped();
    assert_eq!(out.pushed() + out.overflowed(), played.mixed);
    Some(played)
}

/// The scripted VS mode entry and exit, as the player plays it: every sample the ticks mix
/// plays, the loads' music included. With the rule before long ticks, each load's music past
/// two ticks was dropped (the music skipping ahead at every scene's load, as Sarah heard).
#[test]
fn vs_mode_entry_plays_every_sample_it_mixes() {
    crate::on_game_stack(|| {
        let Some(now) = play(true, 1700) else {
            melee_local_data::skip!("skipped: no disc");
            return;
        };
        for (t, length, n) in &now.long {
            eprintln!(
                "tick {t}: {:.3} ms of Melee's time, {n} samples",
                length.as_secs_f64() * 1000.0
            );
        }
        assert!(now.reached_vs, "the character select wasn't reached");
        // The title's, the main menu's, VS mode's and the main menu's again.
        assert!(now.long.len() >= 4, "{} long ticks", now.long.len());
        assert_eq!((now.skips, now.dropped), (0, 0));
        let before = play(false, 1700).unwrap();
        eprintln!(
            "before: {} of {} samples dropped in {} skips",
            before.dropped, before.mixed, before.skips
        );
        assert!(before.skips >= 4);
        // `LOAD_WAV=DIR` writes what the device played, before and after, to listen to.
        if let Ok(dir) = std::env::var("LOAD_WAV") {
            for (name, p) in [
                ("vs-entry-before.wav", &before),
                ("vs-entry-after.wav", &now),
            ] {
                let path = std::path::Path::new(&dir).join(name);
                std::fs::write(&path, wav(&p.heard)).unwrap();
                eprintln!("wrote {}", path.display());
            }
        }
    });
}

/// Default console power-on uses `DiscSpeed::Fast` (Slippi Dolphin's fast disc speed): VS CSS
/// entry and exit run with zero audio skips or dropped samples and dramatically shorter scene
/// loads than `DiscSpeed::Drive`.
#[test]
fn fast_disc_speed_loads_vs_cleanly_and_faster_than_drive() {
    crate::on_game_stack(|| {
        let Some(default_session) = console_with(None, None) else {
            melee_local_data::skip!("skipped: no disc");
            return;
        };
        assert_eq!(default_session.disc_speed(), Some(DiscSpeed::Fast));
        drop(default_session);

        let fast = play_with(true, 1700, None).expect("fast run");
        let drive = play_with(true, 1700, Some(DiscSpeed::Drive)).expect("drive run");
        for (label, run) in [("fast", &fast), ("drive", &drive)] {
            for (t, length, n) in &run.long {
                eprintln!(
                    "{label} tick {t}: {:.3} ms of Melee's time, {n} samples",
                    length.as_secs_f64() * 1000.0
                );
            }
        }
        assert!(fast.reached_vs, "VS CSS wasn't reached at Fast disc speed");
        assert!(
            fast.long.len() >= 4,
            "only {} long ticks at Fast",
            fast.long.len()
        );
        assert_eq!((fast.skips, fast.dropped), (0, 0));

        let fast_total: Duration = fast.long.iter().map(|(_, d, _)| *d).sum();
        let drive_total: Duration = drive.long.iter().map(|(_, d, _)| *d).sum();
        let fast_max = fast
            .long
            .iter()
            .map(|(_, d, _)| *d)
            .max()
            .unwrap_or_default();
        let drive_max = drive
            .long
            .iter()
            .map(|(_, d, _)| *d)
            .max()
            .unwrap_or_default();
        eprintln!(
            "total load time: fast {:.1} ms vs drive {:.1} ms ({:.1}x); max load: fast {:.1} ms vs drive {:.1} ms ({:.1}x)",
            fast_total.as_secs_f64() * 1000.0,
            drive_total.as_secs_f64() * 1000.0,
            drive_total.as_secs_f64() / fast_total.as_secs_f64().max(1e-9),
            fast_max.as_secs_f64() * 1000.0,
            drive_max.as_secs_f64() * 1000.0,
            drive_max.as_secs_f64() / fast_max.as_secs_f64().max(1e-9),
        );
        assert!(
            fast_total * 4 < drive_total,
            "expected Fast total load ({fast_total:?}) < 1/4 of Drive ({drive_total:?})"
        );
        assert!(
            fast_max * 4 < drive_max,
            "expected Fast max load ({fast_max:?}) < 1/4 of Drive ({drive_max:?})"
        );
    });
}

/// A frame presented: when, the tick that drew it, the scene the game was in then (its phase),
/// the scene loop's rounds drawn since that scene started (`scene.unk_4`, 1 for its first
/// frame) and whether the tick ended the scene (`scene.unk_C`: 1 after drawing its last frame).
#[derive(Clone, Debug)]
struct Presented {
    at: Instant,
    tick: u64,
    scene: String,
    drawn: u32,
    ending: i32,
}

/// The scripted VS mode entry and exit through the player's loop with high refresh off, on a
/// fake clock (the fixed timer; each tick takes the host no time): the frames presented, and
/// the long ticks (the tick, when it was due and how much later its load made the next tick).
/// With it, Interpolate's frames: for each tick that drew, whether its frames blend from a
/// tick before.
#[allow(clippy::type_complexity)]
fn present(
    ticks: u64,
) -> Option<(
    Vec<Presented>,
    Vec<(u64, Instant, Duration)>,
    Vec<(u64, bool)>,
)> {
    let mut s = console(None)?;
    let t0 = Instant::now();
    let tick = Duration::from_secs_f64(1.0 / crate::TICK_RATE);
    let mut jit = jit::Scheduler::new(tick, jit::DEFAULT_MARGIN, t0);
    let mut hold = jit::Hold::default();
    let mut paced = crate::paced::Paced::default();
    let (mut clock, mut menu) = (t0, None);
    let (mut shown, mut long, mut blends) = (Vec::new(), Vec::new(), Vec::new());
    for t in 0..ticks {
        let plan = jit.plan(clock, jit::Policy::Timer, None);
        // The event loop wakes for a held frame's time, then for the tick.
        if let Some(u) = hold.until().filter(|u| *u <= plan.start) {
            clock = clock.max(u);
            shown.extend(
                hold.end(clock)
                    .map(|p: Presented| Presented { at: clock, ..p }),
            );
        }
        clock = clock.max(plan.start);
        assert!(hold.take().is_none(), "tick {t}: a frame still held");
        let pads = vs_entry(&s, t, &mut menu);
        let f = s.tick(pads);
        jit.ran(&plan);
        let later = jit.took(s.length.expect("a timeline"), Duration::ZERO);
        if !later.is_zero() {
            long.push((t, plan.due, later));
            paced.loading();
        }
        let drew = (!f.draws.is_empty()).then(|| Presented {
            at: clock,
            tick: t,
            scene: format!("{:?}", s.game().machine.phase),
            drawn: s.game().scene.frames_drawn,
            ending: s.game().scene.ending,
        });
        shown.extend(hold.tick(drew, plan.due, later));
        if let Some(old) = paced.ran(Mode::Interpolate, &s.run, f, plan.due) {
            s.recycle(old);
        }
        if let Some((_, _, b)) = paced.frame(Mode::Interpolate, 0.5) {
            blends.push((t, b.from.is_filled()));
        }
    }
    Some((shown, long, blends))
}

/// Through each scene's load the screen keeps the frame shown before it, the old scene's last
/// (drawn in the tick before the load), and the long tick's frame, the new scene's first,
/// shows only once the load's length has passed on Melee's clock, a tick before the next tick;
/// every other tick's frame shows when its tick runs. Interpolate never blends across a load.
#[test]
fn a_scene_s_load_holds_the_frame_from_before_it() {
    crate::on_game_stack(|| {
        let Some((shown, long, blends)) = present(1700) else {
            melee_local_data::skip!("skipped: no disc");
            return;
        };
        let tick = Duration::from_secs_f64(1.0 / crate::TICK_RATE);
        assert!(long.len() >= 4, "{} long ticks", long.len());
        for &(t, _, later) in &long {
            let i = shown
                .iter()
                .position(|p| p.tick == t)
                .expect("the load's frame");
            let (before, after) = (&shown[i - 1], &shown[i]);
            eprintln!(
                "tick {t}: {:.0} ms later; before it tick {} (ending {}) in {}, after it frame {} in {}",
                later.as_secs_f64() * 1000.0,
                before.tick,
                before.ending,
                before.scene,
                after.drawn,
                after.scene
            );
        }
        let mut loads = 0;
        for &(t, due, later) in &long {
            let i = shown
                .iter()
                .position(|p| p.tick == t)
                .expect("the load's frame");
            let (before, after) = (&shown[i - 1], &shown[i]);
            assert_eq!(
                before.tick,
                t - 1,
                "the old scene's last frame is the tick before's"
            );
            if after.drawn == 1 {
                // A scene's load: the frame before it is the old scene's last.
                assert_eq!(before.ending, 1, "tick {t}: the old scene's last frame");
                loads += 1;
            } else {
                // A tick that ran long within its scene (the boot's two-field tick).
                assert_eq!(before.scene, after.scene);
            }
            assert!(before.at <= due, "tick {t}: shown when its tick ran");
            assert_eq!(after.at, due + later, "tick {t}: shown when the load ends");
            let next = shown.get(i + 1).expect("a frame after");
            if next.tick == t + 1 {
                assert_eq!(next.at, after.at + tick, "the next tick a tick later");
            }
            let blended = blends.iter().find(|(n, _)| *n == t).expect("its frames");
            assert!(!blended.1, "tick {t}: Interpolate blends across the load");
            let then = blends.iter().find(|(n, _)| *n > t).expect("the next's");
            assert!(then.1, "tick {}: blends from the load's frame", then.0);
        }
        // The title's, the main menu's, VS mode's and the main menu's again.
        assert!(loads >= 4, "{loads} loads");
        // Every frame drawn shows, in order, the clock never going back.
        assert_eq!(shown.len(), blends.len());
        for w in shown.windows(2) {
            assert!(w[0].tick < w[1].tick && w[0].at < w[1].at, "{w:?}");
        }
    });
}

/// Real-time audio simulation over a console session: drives `Simulated` at 48 kHz using real
/// host elapsed time (`real_host == true`) or a deterministic per-frame mix cost (`false`),
/// streaming chunks as `Session::tick_with_sink` produces them (`stream == true`) or batching at
/// tick end (`false`), and optionally starting known scene transitions (`scene.ending != 0`)
/// immediately after the previous tick (`early_start`, matching `App::run_due`).
struct StreamRun {
    mixed: usize,
    dropped: usize,
    skips: u32,
    underruns: u32,
    total_dry: Duration,
    max_dry: Duration,
    streamed_ticks: u32,
    long_ticks: u32,
    reached_vs: bool,
}

fn play_realtime(
    inputs: Option<&str>,
    ticks: u64,
    stream: bool,
    early_start: bool,
    per_frame_cost: Option<Duration>,
) -> Option<StreamRun> {
    let mut s = console(inputs)?;
    let mut out = Simulated::new(48_000);
    let t0 = Instant::now();
    let tick = Duration::from_secs_f64(1.0 / crate::TICK_RATE);
    let mut jit = jit::Scheduler::new(tick, jit::DEFAULT_MARGIN, t0);
    let (mut clock, mut device) = (t0, t0);
    let callback = Duration::from_secs_f64(128.0 / 48_000.0);
    let mut menu = None;
    let mut run = StreamRun {
        mixed: 0,
        dropped: 0,
        skips: 0,
        underruns: 0,
        total_dry: Duration::ZERO,
        max_dry: Duration::ZERO,
        streamed_ticks: 0,
        long_ticks: 0,
        reached_vs: false,
    };
    for t in 0..ticks {
        let plan = jit.plan(clock, jit::Policy::Timer, None);
        let ending_before = s.game().scene.ending != 0;
        // Mirror `App::run_due`: start a known scene transition right away instead of sleeping
        // ~16 ms until `plan.start`, giving the ring an extra tick of headroom.
        if !(early_start && ending_before) {
            clock = clock.max(plan.start);
        }
        while device + callback <= clock {
            out.fill(128, |_| {});
            device += callback;
        }
        let pads = if inputs.is_some() {
            [melee_sim::input::pad::PadStatus::default(); 4]
        } else {
            vs_entry(&s, t, &mut menu)
        };
        let dry_before = out.silent_total();
        let tick_base = clock;
        let t_start = Instant::now();
        let mut streamed_samples = 0usize;
        let mut synth_elapsed = Duration::ZERO;
        let f = if stream {
            let mut sink = |chunk: &[[i16; 2]]| {
                let elapsed = match per_frame_cost {
                    Some(c) => {
                        let frames = chunk.len() / melee_audio::FRAME_SAMPLES;
                        synth_elapsed += c * frames as u32;
                        synth_elapsed
                    }
                    None => t_start.elapsed(),
                };
                let now_clock = tick_base + elapsed;
                while device + callback <= now_clock {
                    out.fill(128, |_| {});
                    device += callback;
                }
                out.push_long(chunk);
                streamed_samples += chunk.len();
            };
            s.tick_with_sink(pads, Some(&mut sink))
        } else {
            s.tick(pads)
        };
        let total_host = match per_frame_cost {
            Some(c) => {
                let total_frames =
                    s.sound.as_ref().expect("sound").samples().len() / melee_audio::FRAME_SAMPLES;
                c * total_frames as u32
            }
            None => t_start.elapsed(),
        };
        s.recycle(f);
        run.reached_vs |= mode(&s) == Some(GameMode::Vs.id());
        clock = tick_base + total_host;
        while device + callback <= clock {
            out.fill(128, |_| {});
            device += callback;
        }
        let length = s.length.expect("a timeline");
        let long = jit::is_long(length, tick);
        if long {
            run.long_ticks += 1;
        }
        let snd = s.sound.as_ref().expect("sound");
        let samples = snd.samples();
        let streamed = snd.streamed_last_tick();
        if streamed {
            run.streamed_ticks += 1;
        }
        run.mixed += samples.len();
        let tail = &samples[streamed_samples..];
        if !tail.is_empty() {
            if long || streamed {
                out.push_long(tail);
            } else {
                out.push(tail);
            }
        }
        let dry = out.silent_total().saturating_sub(dry_before);
        run.total_dry += dry;
        run.max_dry = run.max_dry.max(dry);
        jit.ran(&plan);
        jit.took(length, dry);
        if s.ended {
            break;
        }
    }
    let stats = out.stats();
    run.skips = stats.skips;
    run.underruns = stats.underruns;
    run.dropped = out.dropped();
    assert_eq!(out.pushed() + out.overflowed(), run.mixed);
    Some(run)
}

/// Live mid-tick audio streaming produces the exact same samples as end-of-tick batch mixing
/// across every tick and every scene transition (opening movie, title, main menu, VS CSS, back).
#[test]
fn streamed_scene_loads_match_batch_mix_bit_for_bit() {
    crate::on_game_stack(|| {
        let Some(mut streamed) = console(None) else {
            melee_local_data::skip!("skipped: no disc");
            return;
        };
        // Start both from the exact same booted state (same `power_on` clock, RNG seed, mix log
        // `next_list`, and mixer state) so the only difference is mid-tick streaming vs batching.
        let mut batched = console(None).unwrap();
        batched.run = streamed.run.clone();
        batched.game_mut().audio.mix = streamed.game().audio.mix.clone();
        let kept = streamed.sound.as_ref().unwrap().keep();
        batched.sound.as_mut().unwrap().restore(&kept);
        let (mut m1, mut m2) = (None, None);
        let mut streamed_ticks = 0u32;
        for t in 0..900 {
            let p1 = vs_entry(&streamed, t, &mut m1);
            let p2 = vs_entry(&batched, t, &mut m2);
            let mut got_chunks = Vec::new();
            let mut sink = |chunk: &[[i16; 2]]| got_chunks.extend_from_slice(chunk);
            let f1 = streamed.tick_with_sink(p1, Some(&mut sink));
            streamed.recycle(f1);
            let f2 = batched.tick(p2);
            batched.recycle(f2);
            let s1 = streamed.sound.as_ref().unwrap().samples();
            let s2 = batched.sound.as_ref().unwrap().samples();
            assert_eq!(s1, s2, "tick {t}: streamed samples differ from batch");
            if streamed.sound.as_ref().unwrap().streamed_last_tick() {
                streamed_ticks += 1;
                assert!(!got_chunks.is_empty(), "tick {t}: streamed with no chunks");
                assert_eq!(
                    &s1[..got_chunks.len()],
                    got_chunks.as_slice(),
                    "tick {t}: streamed prefix mismatch"
                );
            }
        }
        assert!(streamed_ticks >= 4, "only {streamed_ticks} streamed loads");
    });
}

/// Deterministic regression test: with a 0.15 ms simulated mix cost per 5 ms audio frame (~55 ms
/// for the 370-frame VS CSS load), batch mixing starves the audio ring on every scene transition,
/// whereas live streaming keeps dry time at 0 ms with zero underruns, zero drops, and zero skips.
#[test]
fn streaming_prevents_underrun_under_slow_mix_cost() {
    crate::on_game_stack(|| {
        let cost = Some(Duration::from_micros(150));
        let Some(streamed) = play_realtime(None, 900, true, false, cost) else {
            melee_local_data::skip!("skipped: no disc");
            return;
        };
        assert!(streamed.reached_vs, "VS CSS wasn't reached");
        assert_eq!(
            (streamed.skips, streamed.dropped, streamed.underruns),
            (0, 0, 0),
            "streamed had underruns/drops: total_dry={:?}",
            streamed.total_dry
        );
        assert_eq!(streamed.total_dry, Duration::ZERO);
        assert!(streamed.streamed_ticks >= 4);

        let batched = play_realtime(None, 900, false, false, cost).unwrap();
        assert!(
            batched.total_dry >= Duration::from_millis(60) && batched.underruns >= 3,
            "expected batching to starve under slow mix cost, got dry={:?} underruns={}",
            batched.total_dry,
            batched.underruns
        );
    });
}

/// Real-time wall-clock regression test: scripted VS entry/exit (and, when local lockstep
/// sessions are present, full Vanilla VS CSS -> SSS -> Match -> Results -> CSS) stream every
/// mixed sample without audio dropouts.
#[test]
fn scene_transitions_stream_without_audio_dry_spells() {
    crate::on_game_stack(|| {
        let Some(vs) = play_realtime(None, 900, true, true, None) else {
            melee_local_data::skip!("skipped: no disc");
            return;
        };
        assert!(vs.reached_vs, "VS CSS wasn't reached");
        assert!(vs.long_ticks >= 4);
        assert_eq!((vs.skips, vs.dropped), (0, 0));
        assert!(
            vs.total_dry <= Duration::from_millis(10),
            "VS entry/exit had real-time audio dry spell: {:?} (max {:?}, underruns {})",
            vs.total_dry,
            vs.max_dry,
            vs.underruns
        );
        assert!(vs.streamed_ticks >= 4);

        if let Ok(local) = std::env::var("SSBM_RS_LOCAL") {
            let stock = std::path::Path::new(&local)
                .join("lockstep")
                .join("results-sessions")
                .join("stock.inputs");
            if stock.exists() {
                let run =
                    play_realtime(stock.to_str(), 4000, true, true, None).expect("stock session");
                assert!(run.long_ticks >= 6);
                assert_eq!((run.skips, run.dropped), (0, 0));
                assert!(
                    run.total_dry <= Duration::from_millis(15),
                    "VS match/results/CSS had real-time audio dry spell: {:?} (max {:?}, underruns {})",
                    run.total_dry,
                    run.max_dry,
                    run.underruns
                );
            }
        }
    });
}

/// 48 kHz stereo 16-bit WAV bytes.
fn wav(samples: &[[f32; 2]]) -> Vec<u8> {
    let data = samples.len() as u32 * 4;
    let mut b = Vec::with_capacity(44 + data as usize);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    for v in [16u32, 0x0002_0001, 48_000, 48_000 * 4, 0x0010_0004] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data.to_le_bytes());
    for s in samples {
        for c in s {
            b.extend_from_slice(&((c.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
        }
    }
    b
}

/// Exploration: `LOAD_HOLDS` (or the recorded session `LOAD_INPUTS`) played for `LOAD_TICKS`
/// ticks, each tick that isn't a field long or changes the scene printed with its length, the
/// samples it mixed, the host's time for it, whether it drew a frame, and whether the tick
/// before drew one and ended its scene (`scene.unk_C`: 1 draws the scene's last frame, 2 not).
#[test]
#[ignore]
fn explore() {
    crate::on_game_stack(|| {
        let inputs = std::env::var("LOAD_INPUTS").ok();
        let Some(mut s) = console(inputs.as_deref()) else {
            melee_local_data::skip!("skipped: no disc");
            return;
        };
        let holds = Holds::parse(&std::env::var("LOAD_HOLDS").unwrap_or_default()).unwrap();
        // Without a length it would play forever, so `--include-ignored` runs skip it.
        let Some(ticks) = std::env::var("LOAD_TICKS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
        else {
            eprintln!("skipped: LOAD_TICKS isn't set");
            return;
        };
        let mut last = now(&s);
        let mut phase = format!("{:?}", s.game().machine.phase);
        let mut before = (false, 0);
        for t in 0..ticks {
            let host = Instant::now();
            let f = s.tick(holds.at(t));
            let host = host.elapsed();
            let drew = !f.draws.is_empty();
            s.recycle(f);
            let n = now(&s);
            let len = n - last;
            last = n;
            let samples = s.sound.as_ref().map_or(0, |x| x.samples().len());
            let p = format!("{:?}", s.game().machine.phase);
            if len.abs_diff(melee_sim::audio::clock::FIELD) > TB_HZ / 2000 || p != phase {
                println!(
                    "tick {t}: {:.3} ms, {samples} samples ({:.3} ms), host {:.1} ms, drew {drew}                      (before: drew {}, ending {}), {p}",
                    len as f64 * 1000.0 / TB_HZ as f64,
                    samples as f64 / 32.0,
                    host.as_secs_f64() * 1000.0,
                    before.0,
                    before.1
                );
                phase = p;
            }
            before = (drew, s.game().scene.ending);
            if s.ended {
                break;
            }
        }
    });
}

/// Measures per-transition host time, streaming timing (`first_push`, `max_gap`), and real-time
/// `Simulated` audio dry time on `LOAD_INPUTS` (or scripted VS entry if unset) for `LOAD_TICKS`.
#[test]
#[ignore]
fn profile_loads() {
    crate::on_game_stack(|| {
        let inputs = std::env::var("LOAD_INPUTS").ok();
        let Some(mut s) = console(inputs.as_deref()) else {
            melee_local_data::skip!("skipped: no disc");
            return;
        };
        let Some(ticks) = std::env::var("LOAD_TICKS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
        else {
            eprintln!("skipped: LOAD_TICKS isn't set");
            return;
        };
        let mut out = Simulated::new(48_000);
        let t0 = Instant::now();
        let tick = Duration::from_secs_f64(1.0 / crate::TICK_RATE);
        let mut jit = jit::Scheduler::new(tick, jit::DEFAULT_MARGIN, t0);
        let (mut clock, mut device) = (t0, t0);
        let callback = Duration::from_secs_f64(128.0 / 48_000.0);
        let mut menu = None;
        let mut phase = format!("{:?}", s.game().machine.phase);
        let mut total_dry = Duration::ZERO;
        let mut last_push = clock;
        let early_start = std::env::var("LOAD_EARLY").is_ok_and(|v| v != "0");
        for t in 0..ticks {
            let plan = jit.plan(clock, jit::Policy::Timer, None);
            let ending_before = s.game().scene.ending;
            if !(early_start && ending_before != 0) {
                clock = clock.max(plan.start);
            }
            while device + callback <= clock {
                out.fill(128, |_| {});
                device += callback;
            }
            let pads = if inputs.is_some() {
                [melee_sim::input::pad::PadStatus::default(); 4]
            } else {
                vs_entry(&s, t, &mut menu)
            };
            let live_before = s.in_live_match();
            let dry_before = out.silent_total();
            let underruns_before = out.stats().underruns;
            let tick_base = clock;
            let t_start = Instant::now();
            let mut streamed_samples = 0usize;
            let mut first_push: Option<Duration> = None;
            let mut max_gap = Duration::ZERO;
            let mut sink = |chunk: &[[i16; 2]]| {
                let elapsed = t_start.elapsed();
                if first_push.is_none() {
                    first_push = Some(elapsed);
                }
                let now_clock = tick_base + elapsed;
                let gap = now_clock.saturating_duration_since(last_push);
                max_gap = max_gap.max(gap);
                while device + callback <= now_clock {
                    out.fill(128, |_| {});
                    device += callback;
                }
                out.push_long(chunk);
                last_push = now_clock;
                streamed_samples += chunk.len();
            };
            let f = s.tick_with_sink(pads, Some(&mut sink));
            let total_host = t_start.elapsed();
            s.recycle(f);
            clock = tick_base + total_host;
            while device + callback <= clock {
                out.fill(128, |_| {});
                device += callback;
            }
            let length = s.length.expect("a timeline");
            let long = jit::is_long(length, tick);
            let samples = s.sound.as_ref().expect("sound").samples();
            let streamed = s.sound.as_ref().expect("sound").streamed_last_tick();
            let tail = &samples[streamed_samples..];
            if !tail.is_empty() {
                let gap = clock.saturating_duration_since(last_push);
                max_gap = max_gap.max(gap);
                if long || streamed {
                    out.push_long(tail);
                } else {
                    out.push(tail);
                }
                last_push = clock;
            }
            let dry = out.silent_total().saturating_sub(dry_before);
            let new_underruns = out.stats().underruns - underruns_before;
            total_dry += dry;
            jit.ran(&plan);
            jit.took(length, dry);
            let p_str = format!("{:?}", s.game().machine.phase);
            let live_after = s.in_live_match();
            if long || p_str != phase || live_after != live_before || !dry.is_zero() {
                println!(
                    "tick {t:5}: melee {:7.1}ms | host {:6.1}ms | 1st {:5.1}ms | gap {:5.1}ms | {:6} smp | dry {:5.1}ms (u+{new_underruns}) | end={ending_before} live={live_before}->{live_after} {p_str}",
                    length.as_secs_f64() * 1000.0,
                    total_host.as_secs_f64() * 1000.0,
                    first_push.unwrap_or(total_host).as_secs_f64() * 1000.0,
                    max_gap.as_secs_f64() * 1000.0,
                    samples.len(),
                    dry.as_secs_f64() * 1000.0,
                );
                phase = p_str;
            }
            if s.ended {
                break;
            }
        }
        println!(
            "SUMMARY: total_dry={:.1}ms, total_underruns={}, skips={}, dropped={}",
            total_dry.as_secs_f64() * 1000.0,
            out.stats().underruns,
            out.stats().skips,
            out.dropped()
        );
    });
}

/// First-entry audio dry-gap regression test for Language Options and Trophy Lottery: verifies
/// that async background prefetch eliminates the synchronous bulk-load stalls that previously
/// starved the audio ring on first entry into either screen.
#[test]
fn language_options_and_trophy_lottery_first_entry_have_no_audio_dry_gap() {
    crate::on_game_stack(|| {
        let Some(mut s) = console(None) else {
            melee_local_data::skip!("skipped: no disc");
            return;
        };
        let mut out = Simulated::new(48_000);
        let t0 = Instant::now();
        let tick = Duration::from_secs_f64(1.0 / crate::TICK_RATE);
        let mut jit = jit::Scheduler::new(tick, jit::DEFAULT_MARGIN, t0);
        let (mut clock, mut device) = (t0, t0);
        let callback = Duration::from_secs_f64(128.0 / 48_000.0);
        let mut menu_tick: Option<u64> = None;
        let mut reached_language = false;
        let mut reached_lottery = false;
        let mut dry_after_menu = Duration::ZERO;
        let mut underruns_after_menu = 0u32;

        // From main menu first tick:
        // - Down x3 -> Options (index 3), A -> Options list (cur_menu 4)
        // - Down x3 -> Language (index 4; Deflicker at index 3 is skipped without progressive scan),
        //   A -> Language Options (cur_menu 0x17)
        // - Wait 90 ticks, B -> Options, B -> Main Menu (hovered Options = 3)
        // - Up x1 -> Trophies (index 2), A -> Trophies list (cur_menu 3),
        //   Down x1 -> Lottery (index 1), A -> GameScene::TrophyLottery
        const SCRIPT: &str = concat!(
            "down@100-102,down@120-122,down@140-142,a@170-172,",
            "down@240-242,down@260-262,down@280-282,a@310-312,",
            "b@400-402,b@470-472,",
            "up@540-542,a@570-572,down@640-642,a@670-672"
        );
        let holds = Holds::parse(SCRIPT).unwrap();

        for t in 0..1800u64 {
            let plan = jit.plan(clock, jit::Policy::Timer, None);
            clock = clock.max(plan.start);
            while device + callback <= clock {
                out.fill(128, |_| {});
                device += callback;
            }
            if menu_tick.is_none() && mode(&s) == Some(GameMode::Menu.id()) {
                menu_tick = Some(t);
            }
            let pads = match menu_tick {
                Some(m) => holds.at(t - m),
                None if t % 30 < 3 => Holds::parse("start@0-0").unwrap().at(0),
                None => Holds::default().at(0),
            };
            let dry_before = out.silent_total();
            let underruns_before = out.stats().underruns;
            let tick_base = clock;
            let t_start = Instant::now();
            let mut streamed_samples = 0usize;
            let mut sink = |chunk: &[[i16; 2]]| {
                let now_clock = tick_base + t_start.elapsed();
                while device + callback <= now_clock {
                    out.fill(128, |_| {});
                    device += callback;
                }
                out.push_long(chunk);
                streamed_samples += chunk.len();
            };
            let f = s.tick_with_sink(pads, Some(&mut sink));
            let total_host = t_start.elapsed();
            s.recycle(f);
            clock = tick_base + total_host;
            while device + callback <= clock {
                out.fill(128, |_| {});
                device += callback;
            }
            let length = s.length.expect("a timeline");
            let long = jit::is_long(length, tick);
            let samples = s.sound.as_ref().expect("sound").samples();
            let streamed = s.sound.as_ref().expect("sound").streamed_last_tick();
            let tail = &samples[streamed_samples..];
            if !tail.is_empty() {
                if long || streamed {
                    out.push_long(tail);
                } else {
                    out.push(tail);
                }
            }
            let dry = out.silent_total().saturating_sub(dry_before);
            let new_underruns = out.stats().underruns - underruns_before;
            jit.ran(&plan);
            jit.took(length, dry);

            if menu_tick.is_some_and(|m| t > m + 30) {
                dry_after_menu += dry;
                underruns_after_menu += new_underruns;
                if !dry.is_zero() {
                    eprintln!(
                        "dry gap at tick {t} (menu+{}): {:.1}ms host={:.1}ms mode={:?} cur_menu={}",
                        t - menu_tick.unwrap(),
                        dry.as_secs_f64() * 1000.0,
                        total_host.as_secs_f64() * 1000.0,
                        mode(&s),
                        s.game().menu.flow.cur_menu,
                    );
                }
            }
            if mode(&s) == Some(GameMode::Menu.id())
                && s.game().menu.flow.cur_menu == melee_sim::game::mn::options::LANGUAGE
            {
                reached_language = true;
            }
            if mode(&s) == Some(GameMode::TrophyLottery.id()) {
                reached_lottery = true;
                if menu_tick.is_some_and(|m| t > m + 820) {
                    break;
                }
            }
        }
        assert!(reached_language, "script did not reach Language Options");
        assert!(reached_lottery, "script did not reach Trophy Lottery");
        assert!(
            s.game().audio.lang_banks[0].is_some(),
            "background prefetch should have ingested the opposite language bank while on Language Options"
        );
        assert_eq!(
            (dry_after_menu, underruns_after_menu),
            (Duration::ZERO, 0),
            "first entry into Language Options or Trophy Lottery caused an audio dry gap"
        );
    });
}
