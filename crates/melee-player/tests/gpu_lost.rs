//! The GPU device lost mid-match (a driver reset; `melee_gpu::lost`): the player plays a
//! benchmark replay in a window and loses its device on purpose partway (`MELEE_LOSE_GPU_AT`,
//! `Device::destroy`). No thread panics, the player ends on its own soon after rather than
//! hanging, fails, and says why. Skips without `SSBM_DISC`, a hardware GPU, or (on Linux) a
//! display.

use std::io::Read as _;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const REPLAY: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../data/bench/fox-fox-fd.slp"
);

/// How long the run may take: its first frames' pipelines, 120 ticks, and the stop.
const LIMIT: Duration = Duration::from_secs(180);

#[test]
fn a_lost_device_stops_the_player_without_a_panic_or_a_hang() {
    if std::env::var_os("SSBM_DISC").is_none() {
        melee_local_data::skip!("skipped: SSBM_DISC names no disc");
        return;
    }
    if melee_gpu::testing::adapter().is_none() {
        return;
    }
    if cfg!(all(unix, not(target_os = "macos")))
        && std::env::var_os("WAYLAND_DISPLAY").is_none()
        && std::env::var_os("DISPLAY").is_none()
    {
        eprintln!("skipped: no display for the window");
        return;
    }
    // Settings of its own, in English: what the player says is checked.
    let settings = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("gpu-lost-settings");
    let _ = std::fs::remove_dir_all(&settings);
    std::fs::create_dir_all(&settings).unwrap();
    std::fs::write(settings.join("settings.txt"), "language = en\n").unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_melee-hd"))
        .args([
            "--replay", REPLAY, "--ticks", "600", "--mute", "--size", "640x528",
        ])
        .env("MELEE_LOSE_GPU_AT", "120")
        .env("MELEE_HD_SETTINGS", &settings)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("melee-hd runs");
    // Read beside the wait, so a full pipe doesn't stall the player.
    let mut err = child.stderr.take().unwrap();
    let mut out = child.stdout.take().unwrap();
    let errs = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err.read_to_string(&mut s);
        s
    });
    let outs = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        s
    });
    let start = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().expect("the player's status") {
            break Some(s);
        }
        if start.elapsed() > LIMIT {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let said = format!(
        "{}{}",
        outs.join().unwrap_or_default(),
        errs.join().unwrap_or_default()
    );
    let Some(status) = status else {
        panic!("the player still ran {LIMIT:?} after it started: a hang\n{said}");
    };
    assert!(
        said.contains("the GPU lost on purpose at tick"),
        "the device wasn't lost (the match didn't reach tick 120?)\n{said}"
    );
    assert!(!said.contains("panicked"), "a thread panicked\n{said}");
    assert!(
        said.contains(
            "The graphics device was lost (the graphics driver reset), so melee-hd has to close."
        ),
        "the player didn't say the device was lost\n{said}"
    );
    assert!(!status.success(), "the player succeeded\n{said}");
}
