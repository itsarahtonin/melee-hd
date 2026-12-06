//! Plays a Slippi replay into melee-sim's VS match and reports how far it gets.
//!
//! `melee-vs-run DISC REPLAY.slp [--from CAPTURE.call] [--frames N] [--fp hardware|slippi]`
//!
//! The match plays the replay as a replay run of the original does: Slippi's playback codes
//! set it up from the replay's game start and feed each frame's recorded inputs to the
//! fighters (`game::playback`), with the rules the replay's codes make (`game::slippi`).
//! Without `--from`, the match starts from the replay's settings through
//! `vs_match::Match::start`, loading files from the disc. With `--from`, it takes up a state
//! ssbm-rs captured while playing the same replay, at a call of
//! `gm_EvaluateAllControllerInputs` (the button maps, partway into an engine tick; see
//! `tools/leaf-check/tests/leaf/vs.rs` for how to make captures): it finishes that tick, then steps
//! on. Either way it runs engine ticks until `--frames` run out, the match ends, or the match
//! reaches code no port covers yet, which it names.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::process::ExitCode;

use melee_capture::import::Importer;
use melee_capture::{Capture, DataMap, disc_index, find_archives_in};
use melee_data::archive::Archives;
use melee_data::disc::Disc;
use melee_sim::game::gm::scene::{self, Resume};
use melee_sim::game::playback::Playback;
use melee_sim::game::state::Running;
use melee_sim::game::vs_match::{FpModeGuard, Match, Settings};
use melee_sim::gekko_fp::FpMode;
use melee_slippi::Device;
use melee_slippi::Replay;

const USAGE: &str =
    "usage: melee-vs-run DISC REPLAY.slp [--from CAPTURE.call] [--frames N] [--fp hardware|slippi]";

/// Selects the floating-point mode a replay ran in, matching `melee-player`'s `replay_fp`.
fn replay_fp(replay: &Replay) -> FpMode {
    if replay.gecko_codes.is_empty() || replay.played_on.as_deref() == Some("ssbm-rs") {
        FpMode::Hardware
    } else {
        FpMode::Slippi
    }
}

fn parse_fp_mode(s: &str) -> Option<FpMode> {
    match s {
        "hardware" => Some(FpMode::Hardware),
        "slippi" => Some(FpMode::Slippi),
        _ => None,
    }
}

fn panic_text(p: &Box<dyn std::any::Any + Send>) -> String {
    p.downcast_ref::<String>()
        .cloned()
        .or_else(|| p.downcast_ref::<&str>().map(|s| (*s).to_owned()))
        .unwrap_or_else(|| "a panic".into())
}

fn run(args: Vec<String>) -> ExitCode {
    let (mut from, mut frames, mut fp_override) = (None, u32::MAX, None);
    let mut pos = Vec::new();
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--from" => {
                let Some(path) = it.next() else {
                    eprintln!("{USAGE}");
                    return ExitCode::from(2);
                };
                from = Some(path);
            }
            "--frames" => {
                let Some(n) = it.next().and_then(|s| s.parse().ok()) else {
                    eprintln!("{USAGE}");
                    return ExitCode::from(2);
                };
                frames = n;
            }
            "--fp" => {
                let Some(mode) = it.next().and_then(|s| parse_fp_mode(&s)) else {
                    eprintln!("{USAGE}");
                    return ExitCode::from(2);
                };
                fp_override = Some(mode);
            }
            _ => pos.push(a),
        }
    }
    let [disc_path, replay_path] = &pos[..] else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let disc = Disc::open(disc_path).unwrap_or_else(|e| panic!("{disc_path}: {e}"));
    let bytes = std::fs::read(replay_path).unwrap_or_else(|e| panic!("{replay_path}: {e}"));
    let replay = Replay::parse(&bytes).unwrap_or_else(|e| panic!("{replay_path}: {e}"));
    let fp_mode = fp_override.unwrap_or_else(|| replay_fp(&replay));
    let settings = Settings::from_replay(&melee_slippi::start(&replay))
        .unwrap_or_else(|e| panic!("{replay_path}: {e}"));
    println!(
        "replay: stage {}, {} frames, seed {:#010x}, fp {fp_mode:?}",
        settings.start.rules.stkind.raw(),
        replay.frames.len(),
        settings.seed
    );
    let _fp = FpModeGuard::enter(fp_mode);
    let started = catch_unwind(AssertUnwindSafe(|| match &from {
        None => {
            let mut load = |name: &str| melee_sim::game::vs_match::DiscFile {
                entrynum: disc
                    .entrynum(name)
                    .unwrap_or_else(|e| panic!("{name}: {e}")),
                bytes: disc
                    .read_file(name)
                    .unwrap_or_else(|e| panic!("{name}: {e}")),
            };
            Match::start(&settings, &mut load)
        }
        Some(path) => {
            let cap = Capture::read(std::path::Path::new(path));
            let mut data = Archives::default();
            let map = DataMap {
                loaded: find_archives_in(&disc_index(&disc), &cap.call.mem1, &mut data),
            };
            let mut imp = Importer::new(&cap, &map);
            imp.world();
            imp.stage();
            imp.ids();
            imp.match_state();
            println!(
                "took up {path}: {} GObjs, {} pointers the importer doesn't model",
                imp.game.world.gobjs.used(),
                imp.unhandled.len()
            );
            assert!(
                imp.game.playback.is_some(),
                "{path}: not a capture of a replay run"
            );
            let mut m = Match::resume(imp.game, data);
            let answers = Playback::answers(&m.game, &mut Device(&replay));
            m.game.playback.as_mut().unwrap().answers = Some(answers);
            scene::finish_tick(
                &mut Running {
                    game: &mut m.game,
                    data: &m.data,
                },
                Resume::ButtonMaps,
            );
            m
        }
    }));
    let mut m = match started {
        Ok(m) => m,
        Err(p) => {
            println!("stopped before the first frame: {}", panic_text(&p));
            return ExitCode::FAILURE;
        }
    };
    println!("match running");
    let mut stepped = 0;
    let mut events = 0;
    let mut device = Device(&replay);
    while stepped < frames {
        match catch_unwind(AssertUnwindSafe(|| m.step_replay(&mut device))) {
            Ok(f) => {
                stepped += 1;
                events += f.events.len();
                let ended = f.ended;
                m.recycle(f);
                if ended {
                    println!("the match ended after {stepped} frames");
                    break;
                }
            }
            Err(p) => {
                println!("stopped after {stepped} frames: {}", panic_text(&p));
                return ExitCode::FAILURE;
            }
        }
    }
    println!("{stepped} frames run, {events} events");
    ExitCode::SUCCESS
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_fp_mode_accepts_known_names() {
        assert_eq!(parse_fp_mode("hardware"), Some(FpMode::Hardware));
        assert_eq!(parse_fp_mode("slippi"), Some(FpMode::Slippi));
        assert_eq!(parse_fp_mode("other"), None);
    }

    #[test]
    fn replay_fp_matches_player_selection_rules() {
        // Bench replays have Slippi Gecko codes and `playedOn: ssbm-rs` -> Hardware FP.
        let bench = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../data/bench/fox-fox-fd.slp");
        let bytes = std::fs::read(&bench).unwrap();
        let mut replay = Replay::parse(&bytes).unwrap();
        assert_eq!(replay_fp(&replay), FpMode::Hardware);

        // Same codes without `ssbm-rs` playedOn -> Slippi FP.
        replay.played_on = Some("dolphin".into());
        assert_eq!(replay_fp(&replay), FpMode::Slippi);

        // Vanilla replay with no Gecko codes -> Hardware FP.
        replay.gecko_codes.clear();
        assert_eq!(replay_fp(&replay), FpMode::Hardware);
    }
}
