//! GPU device loss and driver hang recovery (`melee_gpu::lost`):
//! - `MELEE_LOSE_GPU_AT` loses the device via `Device::destroy` mid-match (wgpu reports loss).
//! - `MELEE_HANG_GPU_AT` parks a GPU worker thread (`submit`, `poll`) or the main event-loop
//!   thread (`present`, `acquire`) inside its watchdog guard, simulating a wedged driver call
//!   that never notifies wgpu. The watchdog must flush recordings, report `Text::GpuLost`, and
//!   exit with failure within `MELEE_GPU_HANG_TIMEOUT_MS`.
//! - Legitimate slow cold shader compilation and sitting paused in a replay must never
//!   false-trigger the watchdog.
//!
//! Skips without `SSBM_DISC`, a hardware GPU, or (on Linux) a display.

use std::io::Read as _;
use std::path::PathBuf;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

const REPLAY: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../data/bench/fox-fox-fd.slp"
);

/// How long a test run may take: its first frames' pipelines, ticks, and the stop.
const LIMIT: Duration = Duration::from_secs(180);

fn can_run_windowed() -> bool {
    if std::env::var_os("SSBM_DISC").is_none() {
        melee_local_data::skip!("skipped: SSBM_DISC names no disc");
        return false;
    }
    if melee_gpu::testing::adapter().is_none() {
        return false;
    }
    if cfg!(all(unix, not(target_os = "macos")))
        && std::env::var_os("WAYLAND_DISPLAY").is_none()
        && std::env::var_os("DISPLAY").is_none()
    {
        eprintln!("skipped: no display for the window");
        return false;
    }
    true
}

fn fresh_settings(name: &str) -> PathBuf {
    let settings = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&settings);
    std::fs::create_dir_all(&settings).unwrap();
    std::fs::write(settings.join("settings.txt"), "language = en\n").unwrap();
    settings
}

fn run_player(mut cmd: Command, limit: Duration) -> (Option<ExitStatus>, String, Duration) {
    let mut child = cmd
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
        if start.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let elapsed = start.elapsed();
    let said = format!(
        "{}{}",
        outs.join().unwrap_or_default(),
        errs.join().unwrap_or_default()
    );
    (status, said, elapsed)
}

#[test]
fn a_lost_device_stops_the_player_without_a_panic_or_a_hang() {
    if !can_run_windowed() {
        return;
    }
    let settings = fresh_settings("gpu-lost-settings");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_melee-hd"));
    cmd.args([
        "--replay", REPLAY, "--ticks", "600", "--mute", "--size", "640x528",
    ])
    .env("MELEE_LOSE_GPU_AT", "120")
    .env("MELEE_HD_SETTINGS", &settings);
    let (status, said, _) = run_player(cmd, LIMIT);
    let Some(status) = status else {
        panic!("the player still ran {LIMIT:?} after it started: a hang\n{said}");
    };
    assert!(
        said.contains("the GPU lost on purpose at tick"),
        "the device wasn't lost (the match didn't reach tick 120?)\n{said}"
    );
    assert!(!said.contains("panicked"), "a thread panicked\n{said}");
    assert!(
        said.contains("The graphics device was lost, so melee-hd has to close."),
        "the player didn't say the device was lost\n{said}"
    );
    assert!(!status.success(), "the player succeeded\n{said}");
}

/// Runs Melee from power-on with a session recording, wedges `hang_op` at tick 45 (well before
/// the 120-read periodic flush), and verifies the watchdog flushes the buffered session
/// recording to disk, prints the hang + `Text::GpuLost`, and exits with code 1.
fn assert_power_on_hang_saves_and_exits(
    test_name: &str,
    hang_op: &str,
    expected_op_name: &str,
    expected_thread: Option<&str>,
) {
    if !can_run_windowed() {
        return;
    }
    let settings = fresh_settings(test_name);
    let session_path = settings.join("hung-session.inputs");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_melee-hd"));
    cmd.args([
        "--power-on",
        "--record-session",
        &session_path.display().to_string(),
        "--ticks",
        "600",
        "--mute",
        "--size",
        "640x528",
    ])
    .env("MELEE_HANG_GPU_AT", format!("{hang_op}:45"))
    .env("MELEE_GPU_HANG_TIMEOUT_MS", "1500")
    .env("MELEE_HD_SETTINGS", &settings);
    let (status, said, _) = run_player(cmd, LIMIT);
    let Some(status) = status else {
        panic!("watchdog did not exit on hung {hang_op} within {LIMIT:?}\n{said}");
    };
    assert!(
        said.contains(&format!("the GPU hung on purpose in {expected_op_name}")),
        "synthetic hang did not arm/fire in {expected_op_name}\n{said}"
    );
    if let Some(thread) = expected_thread {
        assert!(
            said.contains(&format!("on thread {thread}")),
            "hang fired on unexpected thread (wanted {thread})\n{said}"
        );
    }
    assert!(
        said.contains(&format!("stopped responding in {expected_op_name}")),
        "watchdog did not log the hung operation\n{said}"
    );
    assert!(
        said.contains("The graphics device was lost, so melee-hd has to close."),
        "watchdog did not report Text::GpuLost\n{said}"
    );
    assert!(!said.contains("panicked"), "a thread panicked\n{said}");
    assert_eq!(status.code(), Some(1), "expected exit code 1\n{said}");
    let rec = melee_sim::game::inputs::Recording::read(&session_path).unwrap_or_else(|e| {
        panic!("session recording was not flushed cleanly on {hang_op} hang: {e}\n{said}")
    });
    assert!(
        rec.reads.len() >= 45,
        "expected >= 45 flushed reads, got {}\n{said}",
        rec.reads.len()
    );
    // `session_rec::Writer` auto-flushes only every 120 reads; a non-multiple proves the
    // watchdog's emergency flusher wrote out the buffered tail after the last periodic flush.
    assert!(
        !rec.reads.len().is_multiple_of(120),
        "recording stopped on an exact 120-read auto-flush boundary ({}): emergency flush missing?\n{said}",
        rec.reads.len()
    );
}

#[test]
fn a_wedged_submit_worker_flushes_recording_and_exits() {
    assert_power_on_hang_saves_and_exits(
        "gpu-hang-submit",
        "submit",
        "queue submit",
        Some("submit"),
    );
}

#[test]
fn a_wedged_main_thread_present_flushes_recording_and_exits() {
    assert_power_on_hang_saves_and_exits("gpu-hang-present", "present", "present", None);
}

#[test]
fn a_wedged_main_thread_acquire_flushes_recording_and_exits() {
    assert_power_on_hang_saves_and_exits("gpu-hang-acquire", "acquire", "surface acquire", None);
}

#[test]
fn a_wedged_queue_write_flushes_recording_and_exits() {
    assert_power_on_hang_saves_and_exits("gpu-hang-write", "write", "queue write", None);
}

/// Targets `ui::Painter::paint`'s `Op::QueueWrite` upload guard directly via `--settings-shot`
/// (which renders only the egui panel with no game renderer / no `submit.rs` work).
#[test]
fn a_wedged_overlay_upload_triggers_watchdog_without_game_renderer() {
    if melee_gpu::testing::adapter().is_none() {
        return;
    }
    let settings = fresh_settings("gpu-hang-overlay-upload");
    let shot = settings.join("shot.png");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_melee-hd"));
    cmd.args(["--settings-shot", &shot.display().to_string(), "--mute"])
        .env("MELEE_HANG_GPU_AT", "write:0")
        .env("MELEE_GPU_HANG_TIMEOUT_MS", "1000")
        .env("MELEE_HD_SETTINGS", &settings);
    let (status, said, _) = run_player(cmd, LIMIT);
    let Some(status) = status else {
        panic!("watchdog did not exit on hung overlay QueueWrite within {LIMIT:?}\n{said}");
    };
    assert!(
        said.contains("the GPU hung on purpose in queue write"),
        "synthetic hang did not fire in overlay queue write\n{said}"
    );
    assert!(
        said.contains("stopped responding in queue write"),
        "watchdog did not log overlay queue write hang\n{said}"
    );
    assert!(
        said.contains("The graphics device was lost, so melee-hd has to close."),
        "watchdog did not report Text::GpuLost\n{said}"
    );
    assert_eq!(status.code(), Some(1), "expected exit code 1\n{said}");
}

#[test]
fn a_wedged_gpu_done_thread_exits_cleanly() {
    if !can_run_windowed() {
        return;
    }
    let settings = fresh_settings("gpu-hang-poll");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_melee-hd"));
    cmd.args([
        "--replay", REPLAY, "--ticks", "600", "--mute", "--size", "640x528",
    ])
    .env("MELEE_HANG_GPU_AT", "poll:45")
    .env("MELEE_GPU_HANG_TIMEOUT_MS", "1500")
    .env("MELEE_HD_SETTINGS", &settings);
    let (status, said, _) = run_player(cmd, LIMIT);
    let Some(status) = status else {
        panic!("watchdog did not exit on hung gpu-done within {LIMIT:?}\n{said}");
    };
    assert!(
        said.contains("the GPU hung on purpose in device poll on thread gpu-done"),
        "synthetic hang did not fire on gpu-done thread\n{said}"
    );
    assert!(
        said.contains("stopped responding in device poll"),
        "watchdog did not log device poll hang\n{said}"
    );
    assert!(
        said.contains("The graphics device was lost, so melee-hd has to close."),
        "watchdog did not report Text::GpuLost\n{said}"
    );
    assert!(!said.contains("panicked"), "a thread panicked\n{said}");
    assert_eq!(status.code(), Some(1), "expected exit code 1\n{said}");
}

#[test]
fn paused_replay_and_cold_compile_never_false_trigger_watchdog() {
    if !can_run_windowed() {
        return;
    }
    let settings = fresh_settings("gpu-hang-no-fp");
    let cache = settings.join("cold-cache");
    std::fs::create_dir_all(&cache).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_melee-hd"));
    cmd.args([
        "--replay",
        REPLAY,
        "--ticks",
        "120",
        "--mute",
        "--size",
        "640x528",
        // Pause for 2.5 s (> 1.5 s watchdog timeout), then resume and finish cleanly.
        "--viewer-script",
        "0.3:pause,2.8:play",
    ])
    .env("MELEE_GPU_HANG_TIMEOUT_MS", "1500")
    .env("MELEE_HD_SETTINGS", &settings)
    .env("MELEE_HD_CACHE", &cache);
    let (status, said, _) = run_player(cmd, LIMIT);
    let Some(status) = status else {
        panic!("paused replay test hung for {LIMIT:?}\n{said}");
    };
    assert!(
        status.success(),
        "watchdog false-triggered during cold compile or paused replay\n{said}"
    );
    assert!(
        !said.contains("stopped responding"),
        "unexpected watchdog log\n{said}"
    );
    assert!(!said.contains("panicked"), "a thread panicked\n{said}");
}

#[test]
fn boot_and_idle_menu_never_false_trigger_watchdog() {
    if !can_run_windowed() {
        return;
    }
    let settings = fresh_settings("gpu-hang-boot-idle");
    let cache = settings.join("cold-cache");
    std::fs::create_dir_all(&cache).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_melee-hd"));
    cmd.args([
        "--power-on",
        "--ticks",
        "180",
        "--mute",
        "--size",
        "640x528",
    ])
    .env("MELEE_GPU_HANG_TIMEOUT_MS", "1500")
    .env("MELEE_HD_SETTINGS", &settings)
    .env("MELEE_HD_CACHE", &cache);
    let (status, said, _) = run_player(cmd, LIMIT);
    let Some(status) = status else {
        panic!("boot/idle menu test hung for {LIMIT:?}\n{said}");
    };
    assert!(
        status.success(),
        "watchdog false-triggered during boot, cold compile, or idle menu\n{said}"
    );
    assert!(
        !said.contains("stopped responding"),
        "unexpected watchdog log\n{said}"
    );
    assert!(!said.contains("panicked"), "a thread panicked\n{said}");
}
