//! Slippi Dolphin's command line plays as the copied playback Dolphin 3.7.0 played the same comm
//! files (docs/player.md, "Slippi Dolphin's command line"): `--cout`'s lines, in order, the
//! same, each mode's, with start and end frames, a queue of the six benchmark replays, and a
//! queue whose second replay prints from its first frame though it starts later (Slippi's
//! defect, kept). The expected lines are the playback Dolphin's own (`-i play.json -b -e ISO
//! --cout`, offline), folded into runs of frames. And the audio dump of a replay's stretch
//! lasts as long as its frames. Skips without `SSBM_DISC`.

use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::dolphin;
use crate::dump::{self, Dump};
use crate::predict_tests::disc;

/// A writer the test reads back.
#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<u8>>>);

impl Write for Lines {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn bench(name: &str) -> String {
    melee_local_data::bench_replay(name).display().to_string()
}

/// What the playback Dolphin printed: a replay's lines, or a run of frames.
enum Seg {
    /// The replay, its start frame, its last frame and its end frame.
    Replay(&'static str, i32, i32, i32),
    Frames(i32, i32),
    NoGame,
}
use Seg::{Frames, NoGame, Replay};

const MAX: i32 = i32::MAX;

fn expected(segs: &[Seg]) -> Vec<String> {
    let mut out = Vec::new();
    for s in segs {
        match *s {
            Replay(name, start, last, end) => {
                out.push(format!("[FILE_PATH] {}", bench(name)));
                out.push(format!("[PLAYBACK_START_FRAME] {start}"));
                out.push(format!("[GAME_END_FRAME] {last}"));
                out.push(format!("[PLAYBACK_END_FRAME] {end}"));
            }
            Frames(a, b) => out.extend((a..=b).map(|i| format!("[CURRENT_FRAME] {i}"))),
            NoGame => out.push("[NO_GAME]".into()),
        }
    }
    out
}

/// A comm file of its own for `json` (with `{name}` for each benchmark replay's path).
fn comm_file(test: &str, json: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("melee-hd-comm-tests-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut text = json.to_owned();
    for n in [
        "fox-fox-fd",
        "fox-marth-bf",
        "fox-marth-fd",
        "fox-marth-ps",
        "ganon-captain-fd",
        "ics-peach-ps",
    ] {
        text = text.replace(&format!("{{{n}}}"), &bench(n).replace('\\', "\\\\"));
    }
    let p = dir.join(format!("{test}.json"));
    std::fs::write(&p, text).unwrap();
    p
}

/// Plays the comm file hidden with `--cout`: its lines.
fn play(test: &str, json: &str, dump: Option<&mut Dump>) -> Option<Vec<String>> {
    disc()?;
    let path = comm_file(test, json);
    let args = crate::parse_args_from(
        ["-i", &path.display().to_string(), "--cout", "--hidden"]
            .map(str::to_owned)
            .into(),
    )
    .expect("the arguments");
    let lines = Lines::default();
    let out = lines.clone();
    // On the game's stack, as the player runs it.
    let played = std::thread::scope(|sc| {
        std::thread::Builder::new()
            .stack_size(crate::GAME_STACK)
            .spawn_scoped(sc, || dolphin::play(&args, Box::new(out), dump, None))
            .expect("the test's thread")
            .join()
            .unwrap_or_else(|p| std::panic::resume_unwind(p))
    });
    played.expect("the replays play");
    let b = std::mem::take(&mut *lines.0.lock().unwrap());
    Some(
        String::from_utf8(b)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect(),
    )
}

fn check(test: &str, json: &str, segs: &[Seg]) {
    let Some(got) = play(test, json, None) else {
        return;
    };
    let want = expected(segs);
    if got != want {
        let at = got.iter().zip(&want).position(|(a, b)| a != b);
        panic!(
            "{test}: {} lines, the playback Dolphin's {}; first difference at {at:?}: {:?} against {:?}",
            got.len(),
            want.len(),
            at.map(|i| &got[i]),
            at.map(|i| &want[i])
        );
    }
}

#[test]
fn a_replay_plays_as_the_playback_dolphin_plays_it() {
    check(
        "normal",
        r#"{"mode":"normal","replay":"{fox-fox-fd}","commandId":"1"}"#,
        &[Replay("fox-fox-fd", -123, 15451, MAX), Frames(-123, 15451)],
    );
}

#[test]
fn a_start_and_end_frame_print_from_one_to_the_frame_past_the_other() {
    check(
        "range",
        r#"{"mode":"normal","replay":"{fox-marth-bf}","startFrame":300,"endFrame":900,"commandId":"2"}"#,
        &[Replay("fox-marth-bf", 300, 14986, 900), Frames(300, 901)],
    );
}

#[test]
fn mirror_mode_prints_too() {
    check(
        "mirror",
        r#"{"mode":"mirror","replay":"{fox-marth-fd}","commandId":"3","isRealTimeMode":false}"#,
        &[
            Replay("fox-marth-fd", -123, 15117, MAX),
            Frames(-123, 15117),
        ],
    );
}

#[test]
fn a_queue_plays_in_order_with_each_entrys_frames() {
    check(
        "queue-range",
        r#"{"mode":"queue","commandId":"5","queue":[
            {"path":"{fox-fox-fd}","startFrame":-50,"endFrame":200},
            {"path":"{fox-fox-fd}","startFrame":1000},
            {"path":"{ics-peach-ps}","endFrame":100}]}"#,
        &[
            Replay("fox-fox-fd", -50, 15451, 200),
            Frames(-50, 201),
            Replay("fox-fox-fd", 1000, 15451, MAX),
            Frames(1000, 15451),
            Replay("ics-peach-ps", -123, 13535, 100),
            Frames(-123, 101),
            NoGame,
        ],
    );
}

#[test]
fn printing_carries_over_from_a_replay_played_to_its_end() {
    check(
        "carry",
        r#"{"mode":"queue","commandId":"6","queue":[
            {"path":"{ganon-captain-fd}"},{"path":"{ganon-captain-fd}","startFrame":11900}]}"#,
        &[
            Replay("ganon-captain-fd", -123, 11943, MAX),
            Frames(-123, 11943),
            Replay("ganon-captain-fd", 11900, 11943, MAX),
            Frames(-123, 11943),
            NoGame,
        ],
    );
}

#[test]
fn a_queue_of_the_six_benchmark_replays_plays_without_restarting() {
    let mut segs = Vec::new();
    for (name, last) in [
        ("fox-fox-fd", 15451),
        ("fox-marth-bf", 14986),
        ("fox-marth-fd", 15117),
        ("fox-marth-ps", 13461),
        ("ganon-captain-fd", 11943),
        ("ics-peach-ps", 13535),
    ] {
        segs.push(Replay(name, -123, last, MAX));
        segs.push(Frames(-123, last));
    }
    segs.push(NoGame);
    check(
        "queue",
        r#"{"mode":"queue","commandId":"4","queue":[{"path":"{fox-fox-fd}"},{"path":"{fox-marth-bf}"},
            {"path":"{fox-marth-fd}"},{"path":"{fox-marth-ps}"},{"path":"{ganon-captain-fd}"},
            {"path":"{ics-peach-ps}"}]}"#,
        &segs,
    );
}

#[test]
fn the_audio_dump_lasts_as_long_as_the_frames_played() {
    let dir = std::env::temp_dir().join(format!("melee-hd-comm-dump-{}", std::process::id()));
    let wav = dir.join("dspdump.wav");
    let config = dump::Config {
        frames: None,
        audio: Some(wav.clone()),
        format: "avi".into(),
        codec: String::new(),
        ffv1: false,
        bitrate_kbps: 2500,
        scale: None,
    };
    let mut d = Dump::new(config).expect("the dump");
    let json = r#"{"replay":"{fox-marth-bf}","startFrame":300,"endFrame":900,"commandId":"d"}"#;
    if play("dump", json, Some(&mut d)).is_none() {
        return;
    }
    let samples = d.samples;
    d.finish().unwrap();
    // Frames 300 to 900 (not 901, which ends the replay), a 60th of a second each.
    let frames = 601.0;
    let want =
        frames * f64::from(dump::SAMPLE_RATE) * f64::from(dump::FPS.1) / f64::from(dump::FPS.0);
    let tick = f64::from(dump::SAMPLE_RATE) / 60.0;
    assert!(
        (samples as f64 - want).abs() <= tick / 2.0,
        "{samples} samples, {want:.0} wanted"
    );
    let b = std::fs::read(&wav).unwrap();
    assert_eq!(b.len() as u64, 44 + samples * 4);
    // The dump isn't silence.
    assert!(b[44..].iter().any(|&x| x != 0));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn slippi_dolphins_arguments_are_taken() {
    let args = |a: &[&str]| crate::parse_args_from(a.iter().map(|s| (*s).to_owned()).collect());
    // slp2mp4's list, long options and all.
    let a = args(&[
        "--exec",
        "M.iso",
        "--batch",
        "--video_backend",
        "OGL",
        "--slippi-input",
        "c.json",
        "--hide-seekbar",
        "--output-directory",
        "out",
        "--user",
        "u",
        "--cout",
    ])
    .expect("slp2mp4's arguments");
    assert_eq!(a.disc, "M.iso");
    assert_eq!(a.comm.as_deref(), Some("c.json"));
    assert!(a.batch && a.hide_seekbar && a.cout && !a.hidden && !a.front);
    assert_eq!(
        (a.user.as_deref(), a.output_dir.as_deref()),
        (Some("u"), Some("out"))
    );
    // The launcher's short ones, and `--name=value`.
    let a = args(&[
        "-i",
        "p.json",
        "-b",
        "-e",
        "D.iso",
        "-u",
        "U",
        "-o",
        "game",
        "-v",
        "D3D",
        "-a",
        "HLE",
        "-d",
        "-l",
        "-c",
        "False",
        "--slippi-spectator-port=51442",
    ])
    .expect("the short arguments");
    assert_eq!(
        (a.comm.as_deref(), a.disc.as_str()),
        (Some("p.json"), "D.iso")
    );
    assert_eq!(
        (a.user.as_deref(), a.output_base.as_deref()),
        (Some("U"), Some("game"))
    );
    let a = args(&[
        "--slippi-input=x=y.json",
        "--exec=E.iso",
        "--output-filename-base=n",
        "--hidden",
    ])
    .expect("--name=value");
    assert_eq!(
        (a.comm.as_deref(), a.disc.as_str()),
        (Some("x=y.json"), "E.iso")
    );
    assert_eq!(a.output_base.as_deref(), Some("n"));
    assert!(a.hidden);
    assert!(args(&["-i"]).is_err());
}

#[test]
fn poll_resets_hard_ffw_between_replays_and_poll_wait_is_nonblocking() {
    let dir = std::env::temp_dir().join(format!("melee_comm_live_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let bench =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/bench/fox-fox-fd.slp");
    let full = std::fs::read(&bench).unwrap();
    let raw_len = u32::from_be_bytes(full[11..15].try_into().unwrap()) as usize;
    let mut partial_mid_gecko = full[..4096.min(15 + raw_len)].to_vec();
    partial_mid_gecko[11..15].copy_from_slice(&0u32.to_be_bytes());
    let mut partial = full[..65536.min(15 + raw_len)].to_vec();
    partial[11..15].copy_from_slice(&0u32.to_be_bytes());
    // `fox-fox-fd.slp` carries `playedOn: "ssbm-rs"` metadata (which switches `replay_fp` from
    // `Slippi` to `Hardware`), whereas a live Slippi mirror stream boots without metadata under
    // `FpMode::Slippi` and finalizes with Dolphin metadata (`playedOn: "dolphin"`).
    let mut full_live = full[..15 + raw_len].to_vec();
    full_live.extend_from_slice(b"U\x08metadata{U\x08playedOnSU\x07dolphin}}");
    let slp_a = dir.join("live.slp");
    let slp_b = dir.join("next.slp");
    std::fs::write(&slp_a, &partial_mid_gecko).unwrap();
    std::fs::write(&slp_b, &full).unwrap();

    let comm_path = dir.join("comm.json");
    let json_path = |p: &std::path::Path| p.to_string_lossy().replace('\\', "\\\\");
    std::fs::write(
        &comm_path,
        format!(
            r#"{{"mode":"mirror","replay":"{}","commandId":"1"}}"#,
            json_path(&slp_a)
        ),
    )
    .unwrap();
    let mut player = crate::comm::Player::new(&comm_path, false, Box::new(Vec::<u8>::new()));
    assert!(
        player.poll().is_none(),
        "mirror replay must defer loading while split GECKO_LIST is incomplete"
    );
    std::fs::write(&slp_a, &partial).unwrap();
    let loaded_a = player.poll().expect("load mirror replay A");
    assert!(
        !loaded_a.replay.gecko_codes.is_empty(),
        "loaded mirror replay must carry its complete Gecko list"
    );
    // Mirror mode starts fast-forwarding; read an earlier frame so hard_ffw stays true.
    assert!(player.read(-123, 50));

    // Poll for a future frame not yet written: must return false immediately without blocking.
    let mut arc_a = std::sync::Arc::new(loaded_a.replay);
    let target = player.latest + 50;
    let t0 = std::time::Instant::now();
    assert!(!player.poll_wait(&mut arc_a, target, t0));
    // Once PATIENCE passes with no growth, poll_wait gives up and returns true.
    assert!(player.poll_wait(
        &mut arc_a,
        target,
        t0 + crate::comm::PATIENCE + std::time::Duration::from_millis(1)
    ));
    // Now append full live stream bytes (with compatible Dolphin EOF metadata) and verify
    // incremental refresh picks up target frame and metadata.
    std::fs::write(&slp_a, &full_live).unwrap();
    assert!(player.poll_wait(&mut arc_a, target, t0));
    assert!(arc_a.frames.get(&target).is_some_and(|f| f.complete));
    assert_eq!(arc_a.played_on.as_deref(), Some("dolphin"));

    // Switch to normal replay B while mirror replay A still had hard_ffw == true: hard_ffw must
    // reset to false for replay B!
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(
        &comm_path,
        format!(
            r#"{{"mode":"normal","replay":"{}","commandId":"2"}}"#,
            json_path(&slp_b)
        ),
    )
    .unwrap();
    let _loaded_b = player.poll().expect("load normal replay B");
    assert!(
        !player.read(-123, 50),
        "hard_ffw must not carry over from mirror replay A into normal replay B"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
