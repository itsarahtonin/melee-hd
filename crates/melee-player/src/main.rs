//! melee-hd's player: Melee from power-on in a window, or a VS match.
//!
//! ```text
//! melee-hd [--saves DIR] [--no-session-record]     boots Melee from power-on with the native save
//! melee-hd [--p1 fox] [--p2 marth] [--stage fd] [--stocks 4] [--minutes 8] [--disc ISO]
//!          [--replay FILE.slp] [--widescreen | --aspect W:H] [--no-screen-shake] [--pal-stock-icons] [--scale N] [--msaa 4] [--renderer fast|exact] [--one-thread]
//!          [--texture-filtering off|2|4|8|16] [--supersampling off|2|4] [--sharpening off|STRENGTH]
//!          [--screen-filter none|crt|crt-royale|PRESET.slangp]
//!          [--no-adapter] [--mute] [--size WxH] [--fullscreen] [--disc-speed fast|fast-flat|drive] [--ticks N]
//! melee-hd --bench TICKS [--size WxH] [--resize-at TICK:WxH] [...]
//!                                               plays headless, timing each frame
//! melee-hd --settings-shot FILE.png [--size WxH] draws the settings panel to a PNG
//! latency: [--latency-log FILE.csv] [--latency-overlay] [--present mailbox|fifo|immediate]
//!          [--added-delay FRAMES] [--audio-exclusive] [--tick-timing timer|auto|refresh|vrr]
//!          [--jit-margin MS] [--probe-flash]
//! frames: [--high-refresh on|off|interpolate|extrapolate] [--frames-per-tick N (with --bench)]
//! debug:   [--flicker-scan]
//! perf:    [--perf-report FILE] [--refresh HZ] [--seed N]
//! ```
//!
//! The disc comes from `--disc`, else `SSBM_DISC`, else the settings folder, where the disc
//! picker keeps the one it asks for the first time ([`settings`]). Characters and stages are melee-sim's
//! `game::roster`, what it has ported (`--help` lists them); a match the command line names is a
//! developer's. With no `--p1` to `--p4`, `--stage`, `--replay` or `--inputs`, Melee boots from
//! power-on with the native save ([`saves`]), its menus gated where they lead into unported
//! code ([`gates`]), each session recorded ([`session_rec`]); Esc opens the settings ([`front`]),
//! and so do Z on Melee's Options list and Z held in its main menu ([`hooks`]), the panel then
//! worked from a controller too ([`pad_nav`]).
//! Controllers: GameCube controllers on a Wii U adapter play their own ports;
//! gamepads and the keyboard play the first ports left (arrows: stick, IJKL: C-stick, X/Z/C/S:
//! A/B/X/Y, D: Z, Q/W: L/R, Enter: start, left shift: half stick). F11 or Alt+Enter toggles
//! borderless fullscreen; F12 saves a bug capture ([`capture`]), and `--flicker-scan` saves one by
//! itself when a presented frame drops out for one frame ([`flicker`]). Escape opens the settings
//! over Melee, or quits a match the command line named.
//!
//! The disc reads at a drive's pace, as ssbm-rs's window reads it, which the music needs
//! (`melee_sim::audio::clock::DiscSpeed`), but in a replay's match, which reads at Slippi's
//! fast disc speed as Slippi Dolphin's playback and the replay checks do; `--disc-speed`
//! sets either for any match (or `fast-flat`, the flat model ssbm-rs's older sessions ran at).
//!
//! Frames are shown at the game's 73:60, pillarboxed; `--widescreen` (16:9) or `--aspect W:H`
//! widens the drawn cameras to a wider aspect, and `--aspect 4:3` stretches the picture to 4:3
//! ([`present::Aspect`]). `--no-screen-shake` and `--pal-stock-icons` turn on Slippi's two
//! cosmetic codes, which the frames do (`melee_render::cosmetic`).
//!
//! The loop keeps latency as short as it can: each tick reads the controllers just before it
//! runs, and the frame it renders is drawn and presented at once, on a swap chain one frame deep
//! (mailbox by default, `--present` picks; [`present::Present`]). Ticks run just in time for the
//! refresh that shows their frame, the settings' default ([`jit`], `--tick-timing`), waited for
//! precisely ([`timing`]), or on a fixed 60 Hz timer, the command line's default. `--added-delay N` adds input
//! latency back on purpose, `--latency-log FILE` measures it all ([`latency`]), and F3 shows
//! the measures over the frame, with each frame's GPU time by stage.
//!
//! `--perf-report FILE` measures a run in the window as it plays ([`perf`]): with a replay, or a
//! match with a fixed `--seed` and no one at the controllers, and `--ticks`, a repeatable
//! benchmark. `--refresh HZ` draws Interpolate's and Extrapolate's frames at that
//! rate instead of the display's.
//!
//! `--high-refresh on` (or `extrapolate`) draws frames at the display's rate between the latest
//! tick and a prediction of the next (`melee_render::predict`), each placed by when it reaches
//! the screen ([`pacing`]): the settings panel's High refresh, on by default. `interpolate`, for
//! developers, draws them between the last two ticks; off, the command line's default, draws a
//! frame a tick.
//!
//! The release build on Windows opens no console window; started from a terminal it prints to
//! the terminal, and double-clicked it logs to the settings folder ([`console`]).

// No console window for the release build on Windows (`console` attaches to a terminal's).
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod ahead;
#[cfg(test)]
mod ahead_tests;
mod bench_frames;
mod capture;
mod channel;
mod comm;
#[cfg(test)]
mod comm_tests;
mod console;
mod controllers;
#[cfg(test)]
mod cosmetic_tests;
mod cursor;
mod dialogs;
mod display;
#[cfg(test)]
mod display_tests;
mod dolphin;
mod dump;
#[cfg(windows)]
mod early;
mod feedback;
mod flicker;
mod fonts;
mod front;
mod gates;
mod handoff;
mod holds;
mod hooks;
mod jit;
mod latency;
#[cfg(test)]
mod live_tests;
mod load;
#[cfg(test)]
mod load_tests;
mod monitor;
mod paced;
#[cfg(test)]
mod paced_tests;
mod pacing;
mod pad_nav;
mod perf;
mod phob_ui;
mod pipelines;
mod power;
#[cfg(test)]
mod power_tests;
#[cfg(test)]
mod predict_tests;
#[cfg(test)]
mod prepare_tests;
mod present;
mod probe;
mod progress;
mod quick;
#[cfg(test)]
mod rebind_tests;
#[cfg(test)]
mod record_tests;
mod recording;
mod recordings;
mod report;
mod restore;
#[cfg(test)]
mod roster_tests;
mod saves;
#[cfg(test)]
mod seek_tests;
mod session_rec;
mod settings;
mod sound;
#[cfg(test)]
mod state_only_tests;
mod text;
mod timing;
mod ui;
mod update;
mod viewer;

use std::collections::VecDeque;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use melee_data::disc::Disc;
use melee_input::Inputs;
use melee_render::blend::{Blend, Capture};
use melee_render::frame::Frames;
use melee_render::gpu::Gpu;
use melee_render::predict::{Beside, Cost, Predictor};
use melee_sim::audio::clock::{DiscSpeed, TB_HZ};
use melee_sim::game::gm::GameMode;
use melee_sim::game::gm::vs_mode::{GamePrefs, GameRules, Special};
use melee_sim::game::roster;
use melee_sim::game::special_audit;
use melee_sim::game::state::Ruleset;
use melee_sim::game::vs_match::{DiscFile, Settings};
use melee_sim::gekko_fp::FpMode;
use melee_slippi::Replay;
use winit::application::ApplicationHandler;
use winit::event::{ElementState, KeyEvent, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::WindowId;

/// Ticks a second: the engine's pad-polling rate.
const TICK_RATE: f64 = 60.0;

/// The stack the game runs on: the simulation recurses as the original does (joint trees).
const GAME_STACK: usize = 512 << 20;

/// Read by NVIDIA's Optimus driver from the executable's exports: 1 puts the program on the
/// discrete GPU of a laptop with two. A binary exports nothing by default, so build.rs has the
/// linker export it (`/EXPORT:NvOptimusEnablement,DATA`).
#[cfg(windows)]
#[used]
#[unsafe(no_mangle)]
#[allow(non_upper_case_globals)]
pub static NvOptimusEnablement: u32 = 1;

/// AMD's PowerXpress (switchable graphics) counterpart of [`NvOptimusEnablement`], exported
/// the same way.
#[cfg(windows)]
#[used]
#[unsafe(no_mangle)]
#[allow(non_upper_case_globals)]
pub static AmdPowerXpressRequestHighPerformance: u32 = 1;

/// Runs a test's body on the game's stack ([`GAME_STACK`]), as every test that starts a
/// [`Session`] does: a test thread's is the standard library's 2 MiB. The tests' sessions share
/// the bytes of the disc's files (`melee_data::archive::share_data`): a console's are about
/// 1 GB, and tests run several at once.
#[cfg(test)]
fn on_game_stack(body: impl FnOnce() + Send + 'static) {
    melee_data::archive::share_data();
    std::thread::Builder::new()
        .stack_size(GAME_STACK)
        .spawn(body)
        .expect("the test's thread")
        .join()
        .unwrap_or_else(|p| std::panic::resume_unwind(p));
}

/// The engine tick's length: a 60th of a second, or shorter in a game sped up (Lightning
/// Melee's, whose tick the game's clock sets at its speed, `lb_80019628`).
fn engine_tick(game: &melee_sim::game::state::Game) -> Duration {
    game.pacing.short_tick_nanos().map_or(
        Duration::from_secs_f64(1.0 / TICK_RATE),
        Duration::from_nanos,
    )
}

/// The command line.
#[derive(Clone)]
struct Args {
    disc: String,
    players: Vec<(u8, u8)>,
    stage: u16,
    stocks: u8,
    minutes: u8,
    replay: Option<String>,
    adapter: bool,
    /// Writes each tick's latency measures to this CSV, with a summary at exit.
    latency_log: Option<String>,
    /// How frames reach the display.
    present: present::Present,
    /// Ticks each controller read is held back before the simulation sees it (0: none).
    added_delay: u32,
    /// Takes the audio device in exclusive mode (Windows).
    audio_exclusive: bool,
    /// Mixes the sound but opens no audio device: nothing is heard.
    mute: bool,
    /// Starts with the latency overlay shown (F3 toggles it).
    latency_overlay: bool,
    /// Draws the latency probe's square, white while F9 is held as the ticks read it
    /// ([`probe`]); F9 then never reaches the game.
    probe_flash: bool,
    /// How frames are drawn between ticks.
    high_refresh: pacing::Mode,
    /// How ticks are timed, and the just-in-time tick's margin over its costs.
    tick_timing: jit::Timing,
    jit_margin: Duration,
    /// With `--bench` and Interpolate or Extrapolate, frames drawn a tick (4 for a 240 Hz
    /// display).
    frames_per_tick: u32,
    bench: Option<u32>,
    size: (u32, u32),
    /// Quit after this many ticks.
    ticks: Option<u64>,
    /// The internal resolution, in multiples of the console's 640 by 480 (0: from the
    /// window's size).
    scale: u32,
    /// Saves the last frame the bench draws.
    shot: Option<String>,
    /// The bench's display changes size before these ticks, as a window resized or made
    /// fullscreen does.
    resize_at: Vec<(u32, (u32, u32))>,
    /// The aspect ratio frames are shown at: the game's 73:60, wider (seeing more at the
    /// sides), or 4:3 stretched.
    aspect: present::Aspect,
    /// Slippi's cosmetic codes: the camera drawn without the quakes' shake, and the PAL
    /// version's stock icons (`melee_render::cosmetic`).
    no_screen_shake: bool,
    pal_stock_icons: bool,
    /// Target share of the 640 by 480 EFB width for Fountain of Dreams' reflection and Pokémon
    /// Stadium's text screen, or None for native console sizes.
    fod_reflection_ratio: Option<f32>,
    stadium_screen_ratio: Option<f32>,
    /// Keeps the renderer on the game's thread instead of threads of its own.
    one_thread: bool,
    /// Samples a pixel: 4 for MSAA, 1 as the console draws.
    msaa: u32,
    /// Texture filtering, Supersampling and Sharpening (all off as the console draws).
    anisotropy: melee_gpu::Anisotropy,
    filters: melee_gpu::post::Filters,
    /// Draws with the fast renderer (docs/fast-renderer.md) rather than the exact one.
    fast: bool,
    /// The console from power-on with the settings panel (no match on the command line).
    front: bool,
    /// Draws the settings panel to this PNG and quits, on this tab (`--settings-tab`).
    settings_shot: Option<String>,
    /// The panel's screenshot shows an NKit image's restore this far over it (`--shot-wait`).
    shot_wait: Option<f32>,
    settings_tab: front::Tab,
    /// Borderless fullscreen on the window's monitor.
    fullscreen: bool,
    /// How fast the disc reads, when `--disc-speed` says: else a replay's match reads at
    /// Slippi's fast disc speed and any other match at a drive's pace (each match's settings'
    /// own, `Settings::disc`).
    disc_speed: Option<DiscSpeed>,
    /// The settings the command line gave, which win over the kept ones.
    given: front::Given,
    /// Scans presented frames for one-frame dropouts and captures them.
    flicker_scan: bool,
    /// Writes the run's frame, GPU and CPU times here when the player quits.
    perf_report: Option<String>,
    /// Frames are drawn for a display of this rate, not the window's monitor's.
    refresh: Option<f64>,
    /// The match's random seed, instead of one from the clock.
    seed: Option<u32>,
    /// Plays a stage or character the command line doesn't offer (`--unfinished-stages`, for
    /// developers): one whose audit isn't done or found code a match can reach unported.
    unfinished_stages: bool,
    /// Saves each match of the player's own under the Slippi ruleset as a Slippi replay
    /// (`--no-record` turns it off); under Vanilla none is saved ([`saves_replays`]).
    record: bool,
    /// Where the replays go: the settings folder's replays folder unless given.
    replays: Option<String>,
    /// Saves the replays compressed, as `.slpz` (`--compress-replays`; off by default).
    compress_replays: bool,
    /// The item frequency and switch a command line's match starts with: items off.
    items: GamePrefs,
    /// The Special Melee mode whose rules the match plays by, if any.
    special: Option<Special>,
    /// Boots the console from power-on into Melee's own menus.
    power_on: bool,
    /// Plays a recorded session (`SSBMINP1`) from power-on, its reads instead of the
    /// controllers.
    inputs: Option<String>,
    /// Where the console's session is recorded: `--record-session FILE`, else a new file in the
    /// sessions folder; none with `--no-session-record`.
    record_session: Option<String>,
    session_record: bool,
    /// The developer setting's debug level for the console's next power-on (0 off, 3 Debug
    /// ROM, 4 Develop): the settings panel's, never a recorded session's or a replay's.
    debug_level: i32,
    /// The saves folder the console's card comes from (`--saves DIR`), else the settings
    /// folder's.
    saves: Option<String>,
    /// Scripted controllers by tick (`--holds`), for play-testing without anyone at them.
    holds: Option<holds::Holds>,
    /// `--viewer-script`: the replay viewer's controls by the seconds from the replay's start.
    viewer_script: Vec<(Duration, viewer::Control)>,
    /// Imports this save or card image into the saves folder and quits (`--import-save`).
    import_save: Option<String>,
    /// Exports the saves folder's save as a `.gci`, or its card as a raw image (`.raw`,
    /// `.card`), and quits (`--export-save`).
    export_save: Option<String>,
    /// Unlocks everything in the saves folder's save and quits (`--unlock-all`).
    unlock_all: bool,
    /// Writes the console's memory card as the session leaves it here (`--card-after`).
    card_after: Option<String>,
    /// The ruleset the console's next power-on runs (`--ruleset`, the panel's Ruleset): never
    /// a recorded session's (its own) or a replay's.
    ruleset: Ruleset,
    /// Slippi Dolphin's playback command line ([`comm`]): the comm file (`-i`), `--cout`,
    /// `--hide-seekbar`, `-b` (accepted: the playback Dolphin doesn't quit at a replay's end
    /// either), the user folder (`-u`) and the dumps' folder and name.
    comm: Option<String>,
    cout: bool,
    hide_seekbar: bool,
    batch: bool,
    user: Option<String>,
    output_dir: Option<String>,
    output_base: Option<String>,
    /// Plays the comm file's replays in no window, as fast as they run, and quits when they
    /// end (`--hidden`, and whenever the user folder turns a dump on: [`dolphin`]).
    hidden: bool,
}

/// The command line's usage, with the characters and stages melee-sim has ported.
fn usage() -> String {
    let names = |keys: Vec<&str>| keys.join("|");
    format!(
        "usage: melee-hd [--p1 NAME] [--p2 NAME] [--p3 NAME] [--p4 NAME] [--stage NAME] [--stocks N] [--minutes N] [--disc ISO] [--replay FILE] [--widescreen | --aspect W:H] [--no-screen-shake] [--pal-stock-icons] [--scale N] [--msaa 4] [--renderer fast|exact] [--one-thread] [--no-adapter] [--mute] [--size WxH] [--fullscreen] [--disc-speed fast|fast-flat|drive] [--bench TICKS [--resize-at TICK:WxH]] [--settings-shot FILE.png [--settings-tab settings|controllers|quick-match|recordings] [--shot-wait FRACTION]]\n\
         characters: {}\n\
         stages: {}\n\
         latency: [--latency-log FILE.csv] [--latency-overlay] [--present mailbox|fifo|immediate] [--added-delay FRAMES] [--audio-exclusive] [--tick-timing timer|auto|refresh|vrr] [--jit-margin MS] [--probe-flash] (tools/latency-probe's square, white while F9 is held)\n\
         frames: [--high-refresh on|off|interpolate|extrapolate] [--frames-per-tick N (with --bench)]\n\
         filters: [--texture-filtering off|2|4|8|16] [--supersampling off|2|4] [--sharpening off|STRENGTH (0 to 100)] [--screen-filter none|crt|crt-royale|PRESET.slangp]\n\
         debug: [--flicker-scan] captures a presented frame that drops out for one frame\n\
         perf: [--perf-report FILE] [--refresh HZ] [--seed N]\n\
         replays: [--no-record] [--replays DIR] [--compress-replays] each match under the Slippi ruleset is saved to DIR, else to replays in the settings folder, as .slp or compressed as .slpz; Vanilla saves none; --replay plays a .slp or a .slpz; [--viewer-script SCRIPT] the replay viewer's controls by the seconds from its start, for testing, as 2:pause,3:step,4:seek=900,6:fast,8:rewind,9:rewind-end\n\
         special melee: [--special MODE] plays by a mode's rules: {}\n\
         developers: [--unfinished-stages] plays a stage or character not offered yet, which can stop mid-match; [--debug-level off|debug-rom|develop] the developer setting's debug level from power-on\n\
         console: [--power-on] boots Melee from power-on into its menus; [--ruleset vanilla|slippi] the ruleset it runs (Slippi's: no memory card, no debug level); [--inputs FILE.inputs] plays a recorded session from power-on (with --bench, headless); [--record-session FILE] [--no-session-record] [--saves DIR] [--holds SCRIPT] (scripted controllers by tick, MONKEY_HOLD's form) [--card-after FILE] (the card as the session leaves it)\n\
         saves: [--import-save FILE.gci|.raw] [--export-save FILE.gci|.raw] [--unlock-all], each with [--saves DIR], then quit\n\
         slippi dolphin's playback: [-i|--slippi-input COMM.json] plays the replays a Slippi comm file names, as Slippi Dolphin's playback does (modes normal, mirror and queue), following the file as it changes; [-e|--exec ISO] the disc; [-b|--batch]; [--hide-seekbar] hides the replay viewer's bar; [--cout] prints the playback's lines ([FILE_PATH], [PLAYBACK_START_FRAME], [GAME_END_FRAME], [CURRENT_FRAME] N, ...); [-u|--user DIR] the user folder, whose Config/Dolphin.ini's DumpFrames and DumpAudio dump the frames (through ffmpeg if it's on the path, else uncompressed) and the sound to its Dump folder as framedump0.avi and dspdump.wav; [--output-directory DIR] [-o|--output-filename-base NAME] where the dumps go and their name; [--hidden] plays in no window, as dumping does, and quits when the comm file's replays end; Dolphin's -v|--video_backend, -a|--audio_emulation, -c|--confirm and --slippi-spectator-port (with their values), -d and -l are accepted and ignored\n\
         with no --p1..--p4, --stage, --replay or --inputs, Melee boots from power-on with the native save; Esc opens the settings\n\
         the disc is --disc's, else SSBM_DISC's, else the one the disc picker asked for and remembered",
        names(roster::offered_characters().map(|c| c.keys[0]).collect()),
        names(roster::offered_stages().map(|s| s.keys[0]).collect()),
        names(
            Special::ALL
                .into_iter()
                .filter(|&m| special_audit::offered(m))
                .map(Special::key)
                .collect()
        ),
    )
}

fn parse_args() -> Result<Args, String> {
    parse_args_from(std::env::args().skip(1).collect())
}

/// [`parse_args`] for these arguments.
fn parse_args_from(args: Vec<String>) -> Result<Args, String> {
    let mut a = Args {
        disc: std::env::var("SSBM_DISC").unwrap_or_default(),
        players: vec![(2, 0), (2, 1)],
        stage: 32,
        stocks: 4,
        minutes: 8,
        replay: None,
        adapter: true,
        latency_log: None,
        present: present::Present::Mailbox,
        added_delay: 0,
        audio_exclusive: false,
        mute: false,
        latency_overlay: false,
        probe_flash: false,
        high_refresh: pacing::Mode::Off,
        tick_timing: jit::Timing::Timer,
        jit_margin: jit::DEFAULT_MARGIN,
        frames_per_tick: 4,
        bench: None,
        size: (1280, 960),
        ticks: None,
        scale: 0,
        shot: None,
        resize_at: Vec::new(),
        aspect: present::Aspect::GAME,
        no_screen_shake: false,
        pal_stock_icons: false,
        fod_reflection_ratio: None,
        stadium_screen_ratio: None,
        one_thread: false,
        msaa: 1,
        anisotropy: melee_gpu::Anisotropy::OFF,
        filters: melee_gpu::post::Filters::OFF,
        // The fast renderer by default (Sarah, 2026-11-20); `--renderer exact` for the other.
        fast: true,
        front: false,
        settings_shot: None,
        shot_wait: None,
        settings_tab: front::Tab::Settings,
        fullscreen: false,
        disc_speed: None,
        given: front::Given::default(),
        flicker_scan: false,
        perf_report: None,
        refresh: None,
        seed: None,
        unfinished_stages: false,
        record: true,
        replays: None,
        compress_replays: false,
        items: GamePrefs::items_off(),
        special: None,
        power_on: false,
        inputs: None,
        record_session: None,
        session_record: true,
        debug_level: 0,
        saves: None,
        holds: None,
        viewer_script: Vec::new(),
        import_save: None,
        export_save: None,
        unlock_all: false,
        card_after: None,
        ruleset: front::DEFAULT_RULESET,
        comm: None,
        cout: false,
        hide_seekbar: false,
        batch: false,
        user: None,
        output_dir: None,
        output_base: None,
        hidden: false,
    };
    // Whether the command line names a match.
    let mut chosen = false;
    let mut it = comm::split_long_values(args).into_iter();
    let size = |s: &str| -> Result<(u32, u32), String> {
        let (w, h) = s.split_once('x').ok_or("a size is WxH")?;
        Ok((
            w.parse().map_err(|_| "a width")?,
            h.parse().map_err(|_| "a height")?,
        ))
    };
    while let Some(arg) = it.next() {
        let mut value = || it.next().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--disc" | "-e" | "--exec" => a.disc = value()?,
            // Slippi Dolphin's playback arguments ([`comm`]).
            "-i" | "--slippi-input" => {
                a.comm = Some(value()?);
                chosen = true;
            }
            "-b" | "--batch" => a.batch = true,
            "--hide-seekbar" => a.hide_seekbar = true,
            "--cout" => a.cout = true,
            "-u" | "--user" => a.user = Some(value()?),
            "--output-directory" => a.output_dir = Some(value()?),
            "-o" | "--output-filename-base" => a.output_base = Some(value()?),
            "--hidden" => a.hidden = true,
            // Dolphin's other options a tool may pass, taken and ignored: its video backend and
            // audio emulation, confirm on stop, the spectator port, its debugger and logger.
            "-v"
            | "--video_backend"
            | "-a"
            | "--audio_emulation"
            | "-c"
            | "--confirm"
            | "--slippi-spectator-port" => {
                value()?;
            }
            "-d" | "--debugger" | "-l" | "--logger" => {}
            "--p1" | "--p2" | "--p3" | "--p4" => {
                let port = usize::from(arg.as_bytes()[3] - b'1');
                let name = value()?;
                let c = roster::character(&name)
                    .ok_or(format!("unknown character {name}"))?
                    .vs_kind();
                chosen = true;
                if a.players.len() <= port {
                    a.players.resize(port + 1, (0xFF, 0));
                }
                a.players[port] = (c, 0);
            }
            "--stage" => {
                let name = value()?;
                a.stage = roster::stage(&name)
                    .ok_or(format!("unknown stage {name}"))?
                    .vs_kind();
                chosen = true;
            }
            "--stocks" => {
                a.stocks = value()?.parse().map_err(|_| "--stocks N")?;
            }
            "--minutes" => {
                a.minutes = value()?.parse().map_err(|_| "--minutes N")?;
            }
            "--replay" => {
                a.replay = Some(value()?);
                chosen = true;
            }
            "--no-adapter" => a.adapter = false,
            "--latency-log" => a.latency_log = Some(value()?),
            "--present" => {
                a.present = present::Present::parse(&value()?)?;
                a.given.present = true;
            }
            "--added-delay" => {
                a.added_delay = value()?.parse().map_err(|_| "--added-delay FRAMES")?;
                a.given.added_delay = true;
            }
            "--audio-exclusive" => {
                a.audio_exclusive = true;
                a.given.audio_exclusive = true;
            }
            "--mute" => a.mute = true,
            "--latency-overlay" => a.latency_overlay = true,
            "--probe-flash" => a.probe_flash = true,
            "--high-refresh" => {
                a.high_refresh = pacing::Mode::parse(&value()?)?;
                a.given.high_refresh = true;
            }
            "--tick-timing" => {
                a.tick_timing = jit::Timing::parse(&value()?)?;
                a.given.tick_timing = true;
            }
            "--jit-margin" => {
                let ms = front::parse_margin(&value()?)
                    .ok_or(format!("--jit-margin MS (0 to {})", front::MAX_MARGIN_MS))?;
                a.jit_margin = Duration::from_secs_f64(f64::from(ms) / 1000.0);
                a.given.jit_margin = true;
            }
            "--frames-per-tick" => {
                a.frames_per_tick = value()?
                    .parse()
                    .ok()
                    .filter(|&n| n >= 1)
                    .ok_or("--frames-per-tick N")?
            }
            "--one-thread" => a.one_thread = true,
            "--msaa" => {
                a.msaa = match value()?.as_str() {
                    "1" | "off" => 1,
                    "4" => 4,
                    _ => return Err("--msaa 4 (or 1, off)".into()),
                };
                a.given.msaa = true;
            }
            "--texture-filtering" => {
                a.anisotropy = match value()?.as_str() {
                    "off" | "1" => melee_gpu::Anisotropy::OFF,
                    v @ ("2" | "4" | "8" | "16") => {
                        melee_gpu::Anisotropy::new(v.parse().expect("a number"))
                    }
                    _ => return Err("--texture-filtering off|2|4|8|16".into()),
                };
                a.given.anisotropy = true;
            }
            "--supersampling" => {
                a.filters.supersampling = match value()?.as_str() {
                    "off" | "1" => 1,
                    "2" => 2,
                    "4" => 4,
                    _ => return Err("--supersampling off|2|4".into()),
                };
                a.given.supersampling = true;
            }
            "--screen-filter" => {
                a.filters.screen = match value()?.as_str() {
                    "none" => melee_gpu::post::Screen::None,
                    "crt" => melee_gpu::post::Screen::Crt,
                    "crt-royale" => melee_gpu::post::Screen::Royale(pipelines::presets_dir()),
                    v if v.to_ascii_lowercase().ends_with(".slangp") => {
                        melee_gpu::post::Screen::Preset(std::path::PathBuf::from(v))
                    }
                    _ => return Err("--screen-filter none|crt|crt-royale|PRESET.slangp".into()),
                };
                a.given.screen_filter = true;
            }
            "--sharpening" => {
                a.filters.sharpening = match value()?.as_str() {
                    "off" => None,
                    v => Some(
                        v.parse()
                            .ok()
                            .filter(|n| *n <= 100)
                            .ok_or("--sharpening off|STRENGTH (0 to 100)")?,
                    ),
                };
                a.given.sharpening = true;
            }
            "--renderer" => {
                a.fast = match value()?.as_str() {
                    "fast" => true,
                    "exact" => false,
                    _ => return Err("--renderer fast|exact".into()),
                };
                a.given.renderer = true;
            }
            "--bench" => a.bench = Some(value()?.parse().map_err(|_| "--bench TICKS")?),
            "--size" | "--windowed" => a.size = size(&value()?)?,
            "--ticks" => a.ticks = Some(value()?.parse().map_err(|_| "--ticks N")?),
            "--scale" => {
                a.scale = value()?.parse().map_err(|_| "--scale N")?;
                a.given.scale = true;
            }
            "--shot" => a.shot = Some(value()?),
            "--resize-at" => {
                let v = value()?;
                let (tick, s) = v.split_once(':').ok_or("--resize-at TICK:WxH")?;
                let tick = tick.parse().map_err(|_| "--resize-at TICK:WxH")?;
                a.resize_at.push((tick, size(s)?));
            }
            "--settings-shot" => a.settings_shot = Some(value()?),
            "--shot-wait" => {
                a.shot_wait = Some(
                    (value()?.parse::<f32>().ok())
                        .filter(|f| (0.0..=1.0).contains(f))
                        .ok_or("--shot-wait FRACTION (0 to 1)")?,
                );
            }
            "--settings-tab" => a.settings_tab = front::Tab::parse(&value()?)?,
            "--fullscreen" => {
                a.fullscreen = true;
                a.given.fullscreen = true;
            }
            "--disc-speed" => {
                a.disc_speed =
                    Some(DiscSpeed::parse(&value()?).ok_or("--disc-speed fast|fast-flat|drive")?)
            }
            "--widescreen" => {
                a.aspect = present::Aspect::wide(16.0 / 9.0);
                a.given.aspect = true;
            }
            "--aspect" => {
                a.aspect = present::Aspect::parse(&value()?)?;
                a.given.aspect = true;
            }
            "--no-screen-shake" => {
                a.no_screen_shake = true;
                a.given.no_screen_shake = true;
            }
            "--pal-stock-icons" => {
                a.pal_stock_icons = true;
                a.given.pal_stock_icons = true;
            }
            "--flicker-scan" => a.flicker_scan = true,
            "--perf-report" => a.perf_report = Some(value()?),
            "--refresh" => {
                a.refresh = Some(
                    value()?
                        .parse()
                        .ok()
                        .filter(|&hz: &f64| hz >= 1.0)
                        .ok_or("--refresh HZ")?,
                )
            }
            "--seed" => a.seed = Some(value()?.parse().map_err(|_| "--seed N")?),
            "--no-record" => {
                a.record = false;
                a.given.record = true;
            }
            "--replays" => {
                a.replays = Some(value()?);
                a.given.replays = true;
            }
            "--compress-replays" => {
                a.compress_replays = true;
                a.given.compress_replays = true;
            }
            "--unfinished-stages" => a.unfinished_stages = true,
            "--power-on" => {
                a.power_on = true;
                chosen = true;
            }
            "--inputs" => {
                a.inputs = Some(value()?);
                chosen = true;
            }
            "--record-session" => a.record_session = Some(value()?),
            "--debug-level" => {
                a.debug_level = match value()?.as_str() {
                    "off" => 0,
                    "debug-rom" => 3,
                    "develop" => 4,
                    _ => return Err("--debug-level off|debug-rom|develop".into()),
                };
                a.given.debug_level = true;
            }
            "--ruleset" => {
                a.ruleset = front::parse_ruleset(&value()?).ok_or("--ruleset vanilla|slippi")?;
                a.given.ruleset = true;
            }
            "--no-session-record" => {
                a.session_record = false;
                a.given.record_sessions = true;
            }
            "--saves" => a.saves = Some(value()?),
            "--holds" => a.holds = Some(holds::Holds::parse(&value()?)?),
            "--viewer-script" => a.viewer_script = viewer::parse_script(&value()?)?,
            "--import-save" => {
                a.import_save = Some(value()?);
                chosen = true;
            }
            "--export-save" => {
                a.export_save = Some(value()?);
                chosen = true;
            }
            "--card-after" => a.card_after = Some(value()?),
            "--unlock-all" => {
                a.unlock_all = true;
                chosen = true;
            }
            "--special" => {
                let v = value()?;
                a.special = Some(Special::from_key(&v).ok_or("--special MODE")?);
            }
            "-h" | "--help" => return Err(String::new()),
            other => return Err(format!("unknown argument {other}")),
        }
    }
    a.front = !chosen && a.bench.is_none();
    a.power_on |= a.front;
    let console = a.power_on || a.inputs.is_some();
    if a.replay.is_none() && a.comm.is_none() && !a.front && !a.unfinished_stages && !console {
        let characters: Vec<u8> = a.players.iter().map(|p| p.0).collect();
        if let Some(why) = roster::characters_refusal(&characters) {
            return Err(format!("{why} (--unfinished-stages plays it anyway)"));
        }
        let why = roster::stage_by_kind(a.stage).and_then(|s| s.refusal(&characters));
        if let Some(why) = why {
            return Err(format!("{why} (--unfinished-stages plays it anyway)"));
        }
        if let Some(why) = a.special.and_then(special_refusal) {
            return Err(format!("{why} (--unfinished-stages plays it anyway)"));
        }
    }
    Ok(a)
}

/// Why a Special Melee mode isn't offered: what its audit finds a match with its rules reaches
/// unported (`special_audit::missing`).
fn special_refusal(mode: Special) -> Option<String> {
    let gaps = special_audit::missing(mode);
    if gaps.is_empty() {
        return None;
    }
    let whats: Vec<&str> = gaps.iter().map(|g| g.what).collect();
    Some(format!(
        "{} isn't ported yet: {}.",
        mode.name(),
        whats.join("; ")
    ))
}

/// What the player runs and what drives it: the console from power-on with the controllers
/// ([`power`]), or a match (a replay's recorded inputs, or the command line's for developers).
struct Session {
    run: power::Run,
    /// The game's executable, whose static data the renderer reads (the default font): shared
    /// with the paced frames, which draw beside a tick ([`SceneRest`]).
    dol: std::sync::Arc<[u8]>,
    replay: Option<Replay>,
    ended: bool,
    sound: Option<sound::Sound>,
    /// How much of Melee's time the last tick ran (its timeline's, when it has one): a tick
    /// that loads a scene runs the load's whole length ([`jit::Scheduler::took`]).
    length: Option<Duration>,
    /// The console's platform from power-on: the disc, the saves, the session's recording and
    /// the menus' gates.
    console: Option<Box<Platform>>,
    /// The floating point it runs in (`gekko_fp`'s mode is the thread's): the session's
    /// ruleset's (design call 10), a Slippi replay's Slippi Dolphin's, else the console's. Set
    /// before every tick and prediction, on whichever thread runs them: the power-on and a
    /// replay's start run on threads of their own.
    fp: FpMode,
    /// A replay a Slippi comm file named: the playback Dolphin's part of its play ([`comm`]),
    /// and the frame the last tick read with whether it's fast-forwarded (not shown).
    cli: Option<Box<comm::Player>>,
    cli_read: Option<(i32, bool)>,
}

impl Platform {
    /// The reads `live` handed the game, recorded, and the feed moved on.
    fn after(&mut self, next: usize) {
        if let Some((_, n)) = &mut self.feed {
            *n = next;
        }
    }

    /// Whether `r` has already started recording a match (so it is no longer an idle waiting
    /// recorder).
    fn recorder_dirty(r: &melee_sim::game::record::Recorder) -> bool {
        !r.raw().is_empty() || r.last_frame().is_some()
    }

    /// Discards any unended non-live recording and installs a fresh waiting recorder when
    /// replay saving is enabled.
    fn reset_waiting_recorder(&mut self, s: &mut melee_sim::game::session::Session) {
        use melee_sim::game::record::{Recorder, Setup};
        self.slp = None;
        self.live_replay.clear();
        s.game.recorder = (self.replays.is_some() && saves_replays(s.setup.ruleset))
            .then(|| Box::new(Recorder::new(Setup::slippi())));
    }

    /// The VS matches' Slippi replays, under the Slippi ruleset only ([`saves_replays`]): a
    /// recorder waits in the menus' game for the next match's start (it records nothing before
    /// it), which tells the handoff to record a live match (`Session::hand_off`), and the
    /// match's replay is saved at its end. A match the session runs in the menus' session
    /// instead (Sudden Death and the others design call 6 of `docs/slippi-ruleset.md` names)
    /// saves none. Under Vanilla no recorder waits: the session's recording is its exact record.
    fn replay(&mut self, s: &mut melee_sim::game::session::Session) {
        use melee_sim::game::gm::machine::Phase;
        use melee_sim::game::record::{Recorder, Setup};
        let unrebuilt = !s.in_live_match();
        let saves = saves_replays(s.setup.ruleset);
        let g = &mut s.game;
        let Some(dir) = self.replays.as_ref().filter(|_| saves) else {
            if let Some(r) = g.recorder.take() {
                self.save_replay(&r);
            } else {
                self.slp = None;
                self.live_replay.clear();
            }
            return;
        };
        match &g.recorder {
            None => {
                self.slp = None;
                self.live_replay.clear();
                g.recorder = Some(Box::new(Recorder::new(Setup::slippi())));
            }
            Some(r) => {
                if self.slp.is_none() && r.last_frame().is_some() && g.vs.start.match_kind == 3 {
                    // A Bonus match's placements at its end take its bonuses' tally
                    // (`fn_8016588C`), which the recorder, only reading, can't run: it isn't
                    // recorded (a fresh recorder waits for the next match's start).
                    eprintln!("a Bonus match isn't saved as a replay");
                    g.recorder = Some(Box::new(Recorder::new(Setup::slippi())));
                    return;
                }
                if self.slp.is_none() && r.last_frame().is_some() {
                    // The title's attract match plays itself: not the player's. A
                    // single-player mode's match isn't kept either (design call 8): Slippi
                    // Dolphin plays every replay back as a debug VS match, which can't set up
                    // the mode; the session's recording has it.
                    let attract = matches!(g.machine.phase, Phase::Scene { mode, .. }
                        if mode == GameMode::Title || mode == GameMode::Opening);
                    let single_player = melee_sim::game::gm::is_1p_mode(g);
                    if single_player {
                        eprintln!("a single-player mode's match isn't saved as a replay");
                    }
                    let unrebuilt = unrebuilt && !attract && !single_player;
                    if unrebuilt {
                        eprintln!(
                            "this match isn't saved as a replay: under the Slippi ruleset it runs as the console runs it, and Slippi Dolphin couldn't play it back"
                        );
                    }
                    self.slp = Some((
                        recording::Recording::new(dir.as_deref(), self.compress_replays),
                        !attract && !single_player && !unrebuilt,
                    ));
                }
                if r.ended() {
                    let r = g.recorder.take().expect("the recorder");
                    self.save_replay(&r);
                    g.recorder = Some(Box::new(Recorder::new(Setup::slippi())));
                } else if let Some((to, true)) = &self.slp {
                    self.live_replay.sync(to, r);
                }
            }
        }
    }

    /// Saves the match's replay, if one started and is kept.
    fn save_replay(&mut self, r: &melee_sim::game::record::Recorder) {
        self.live_replay.clear();
        if let Some(note) = r.playback_note() {
            eprintln!("the match's replay {note}");
        }
        if let Some((to, true)) = self.slp.take() {
            match to.save(r) {
                Ok(Some(path)) => eprintln!("saved the replay {}", path.display()),
                Ok(None) => {}
                Err(e) => eprintln!("the replay couldn't be saved: {e}"),
            }
        }
    }

    /// Power-on: the boot to the first scene.
    fn boot(&mut self, s: &mut melee_sim::game::session::Session) {
        let pads =
            [melee_sim::input::pad::PadStatus::error(melee_sim::input::pad::ERR_NO_CONTROLLER); 4];
        let feed = self.feed.take();
        let next = {
            let source = match &feed {
                Some((reads, next)) => power::Source::Reads { reads, next: *next },
                None => power::Source::Now(pads),
            };
            let mut live = power::Live::new(&self.disc, source);
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.boot(&mut live)));
            let next = live.record(self.rec.as_mut());
            if let Err(p) = r {
                std::panic::resume_unwind(p);
            }
            next
        };
        self.feed = feed;
        self.after(next);
    }

    /// Saves a live match's replay or discards an unended non-live recording (Training Mode,
    /// title attract, etc.) right before a scene ends, so a dirty non-live recorder never
    /// poisons `aside.game` or subsequent VS matches.
    fn prepare_replay_step(&mut self, s: &mut melee_sim::game::session::Session) -> bool {
        let was_live = s.in_live_match();
        if s.game.scene.ending != 0 {
            if was_live {
                if let Some(r) = s.game.recorder.take() {
                    self.save_replay(&r);
                }
            } else if s.game.recorder.as_deref().is_some_and(Self::recorder_dirty) {
                self.reset_waiting_recorder(s);
            } else if self.slp.is_some() {
                self.slp = None;
                self.live_replay.clear();
            }
        }
        was_live
    }

    /// Reconciles replay state after a console step, clearing any stale slot across live-match
    /// handoff/handback transitions before updating the recorder.
    fn finish_replay_step(&mut self, s: &mut melee_sim::game::session::Session, was_live: bool) {
        let is_live = s.in_live_match();
        if was_live != is_live {
            self.slp = None;
            self.live_replay.clear();
            if !is_live && s.game.recorder.as_deref().is_some_and(Self::recorder_dirty) {
                self.reset_waiting_recorder(s);
            }
        }
        self.replay(s);
    }

    /// One tick with the controllers `pads`; the card's changes written to the saves folder.
    fn step(
        &mut self,
        s: &mut melee_sim::game::session::Session,
        pads: melee_sim::input::controller::PadData,
    ) -> melee_sim::game::vs_match::Frame {
        // A live match whose scene ended hands back in this tick, its game let go: its replay
        // is saved first, however it ended. A non-live scene that started recording without
        // firing `game_end` (Training Mode, attract mode) is discarded and replaced with a
        // fresh waiting recorder before the scene changes.
        let was_live = self.prepare_replay_step(s);
        let feed = self.feed.take();
        let gated = match &feed {
            Some(_) => pads,
            None => {
                let pads = self.gates.apply(&s.game, pads);
                self.hooks.apply(&s.game, pads)
            }
        };
        let (f, next) = {
            let source = match &feed {
                Some((reads, next)) => power::Source::Reads { reads, next: *next },
                None => power::Source::Now(gated),
            };
            let mut live = power::Live::new(&self.disc, source);
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                power::step(s, &mut live)
            }));
            let next = live.record(self.rec.as_mut());
            match r {
                Ok(f) => (f, next),
                Err(p) => {
                    self.feed = feed;
                    self.after(next);
                    std::panic::resume_unwind(p);
                }
            }
        };
        self.feed = feed;
        self.after(next);
        self.finish_replay_step(s, was_live);
        if let (Some(k), Some(card)) = (&mut self.kept, s.card.as_ref().and_then(|c| c.card())) {
            for name in k.update(card.image()) {
                eprintln!("saved {name}");
            }
        }
        f
    }
}

/// What the console from power-on reads from and writes to besides the game's state.
struct Platform {
    disc: Disc,
    /// The disc's directory, read at the first prediction, which names files by it on its own
    /// thread.
    directory: std::sync::OnceLock<power::Directory>,
    /// The reads played back (`--inputs`), and the next; none: the controllers.
    feed: Option<(Vec<melee_sim::input::controller::PadData>, usize)>,
    /// The session's recording, and where it goes.
    rec: Option<session_rec::Writer>,
    rec_path: Option<std::path::PathBuf>,
    /// The saves folder, kept as the card changes.
    kept: Option<saves::Kept>,
    /// Where the card goes as the session ends (`--card-after`).
    card_after: Option<std::path::PathBuf>,
    /// Each VS match saved as a Slippi replay: to this folder (none: the settings folder's
    /// replays folder), when on.
    replays: Option<Option<String>>,
    /// The replays saved compressed, as `.slpz`.
    compress_replays: bool,
    /// The replay of the match playing, once it started, and whether it's kept (the title's
    /// attract match isn't).
    slp: Option<(recording::Recording, bool)>,
    /// Mirror of the in-progress Slippi replay so the GPU hang watchdog can save it if the main
    /// thread wedges inside a driver call.
    live_replay: recording::LiveSlot,
    gates: gates::Gates,
    /// The controllers' routes into the settings.
    hooks: hooks::Hooks,
}

impl Drop for Session {
    /// Saves the match's recording, however it ended, and with `--card-after` the console's
    /// card.
    fn drop(&mut self) {
        if let (Some(p), power::Run::Console(s)) = (&mut self.console, &mut self.run)
            && let Some(r) = s.game.recorder.take()
        {
            p.save_replay(&r);
        }
        if let (Some(p), power::Run::Console(s)) = (&self.console, &self.run)
            && let Some(path) = &p.card_after
            && let Some(card) = s.card.as_ref().and_then(|c| c.card())
        {
            match std::fs::write(path, card.image()) {
                Ok(()) => eprintln!("the card after the session: {}", path.display()),
                Err(e) => eprintln!("{}: {e}", path.display()),
            }
        }
    }
}

impl Session {
    fn game(&self) -> &melee_sim::game::state::Game {
        self.run.game()
    }

    fn game_mut(&mut self) -> &mut melee_sim::game::state::Game {
        self.run.game_mut()
    }

    fn data(&self) -> &melee_data::archive::Archives {
        self.run.data()
    }

    fn recycle(&mut self, f: melee_sim::game::vs_match::Frame) {
        self.run.recycle(f);
    }

    /// A local [`present::EmergencySaver`] wired only to this session's recording and in-progress
    /// replay, so parallel tests never flush or save another test's session.
    #[cfg(test)]
    fn emergency_saver(&self) -> present::EmergencySaver {
        let saver = present::EmergencySaver::default();
        if let Some(p) = &self.console {
            if let Some(f) = p.rec.as_ref().and_then(session_rec::Writer::flusher) {
                saver.register_session(f);
            }
            saver.register_replay(p.live_replay.saver());
        }
        saver
    }

    /// The console from power-on, on `args`' disc: the card from the saves folder (none with
    /// `saves` none: a blank card's), the session recorded into `rec` when given, the reads
    /// played from `feed` when given.
    fn power_on(
        args: &Args,
        saves: Option<&std::path::Path>,
        feed: Option<melee_sim::game::inputs::Recording>,
        rec: Option<&std::path::Path>,
    ) -> Result<Session, String> {
        melee_data::archive::share_data();
        let step = Instant::now();
        let disc = Disc::open(restore::playable(&args.disc))
            .map_err(|e| format!("{}: {}", args.disc, settings::why(&e)))?;
        progress::took("power-on: the disc opened", step);
        let (setup, kept, feed) = match feed {
            Some(r) => {
                let card = match &r.card {
                    Some(p) => Some(std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?),
                    None => None,
                };
                let setup = melee_sim::game::session::Setup {
                    disc: r.disc()?,
                    dsp: r.dsp(),
                    card,
                    power_on: r.power_on,
                    dtv: r.dtv,
                    sram_flags: r.sram_flags,
                    card_pull: None,
                    card_b: None,
                    card_b_pull: None,
                    develop: r.developer(),
                    ruleset: r.ruleset,
                };
                (setup, None, Some((r.reads, 0)))
            }
            None => {
                // The Slippi ruleset runs with no card: the saves folder stays as it is.
                let saves = saves.filter(|_| args.ruleset == Ruleset::Vanilla);
                let (card, kept) = match saves {
                    Some(dir) => {
                        let (card, kept) = saves::Kept::open(dir);
                        (card, Some(kept))
                    }
                    None => (saves::card_of(&Default::default()).0.into_image(), None),
                };
                if args.ruleset == Ruleset::Slippi && args.debug_level != 0 {
                    eprintln!(
                        "the debug level is Vanilla's only: under the Slippi ruleset Melee runs as sold"
                    );
                }
                (
                    power::setup(
                        card,
                        power::power_on_clock(),
                        args.debug_level,
                        args.ruleset,
                    ),
                    kept,
                    None,
                )
            }
        };
        let rec_path = rec;
        let rec = match rec {
            Some(p) => match session_rec::Writer::create(p, &setup) {
                Ok(w) => {
                    eprintln!("recording the session in {}", p.display());
                    if let Some(f) = w.flusher() {
                        present::saver().register_session(f);
                    }
                    Some(w)
                }
                Err(e) => {
                    eprintln!("the session isn't recorded ({}): {e}", p.display());
                    None
                }
            },
            None => None,
        };
        let live_replay = recording::LiveSlot::default();
        present::saver().register_replay(live_replay.saver());
        let play = args.bench.is_none() && !args.mute;
        let step = Instant::now();
        let (s, sound) = sound::power_on(setup, play)?;
        progress::took("power-on: the sound started", step);
        if feed.as_ref().is_some_and(|f| f.0.is_empty()) {
            return Err("the recording has no reads".into());
        }
        let mut platform = Box::new(Platform {
            disc,
            directory: std::sync::OnceLock::new(),
            feed,
            rec_path: rec
                .is_some()
                .then(|| rec_path.map(std::path::Path::to_path_buf))
                .flatten(),
            rec,
            kept,
            card_after: args.card_after.as_ref().map(std::path::PathBuf::from),
            // A benchmark's or a played-back session's matches are saved only to a folder the
            // command line names.
            replays: (args.record
                && (args.given.replays || (args.bench.is_none() && args.inputs.is_none())))
            .then(|| args.replays.clone()),
            compress_replays: args.compress_replays,
            slp: None,
            live_replay,
            gates: gates::Gates::default(),
            hooks: hooks::Hooks::default(),
        });
        let mut s = s;
        let step = Instant::now();
        let dol = platform
            .disc
            .dol()
            .map_err(|e| format!("main.dol: {e}"))?
            .into();
        let booted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            platform.boot(&mut s);
        }));
        progress::took("power-on: Melee booted", step);
        if let Err(p) = booted {
            return Err(format!("Melee stopped at power-on: {}", panic_text(&p)));
        }
        let fp = s.setup.ruleset.fp_mode();
        let mut session = Session {
            run: power::Run::Console(Box::new(s)),
            dol,
            replay: None,
            ended: false,
            sound,
            length: None,
            console: Some(platform),
            fp,
            cli: None,
            cli_read: None,
        };
        if let Some(snd) = &mut session.sound {
            let power::Run::Console(s) = &mut session.run else {
                unreachable!()
            };
            snd.mix(&mut s.game.audio, &s.data, false);
        }
        Ok(session)
    }

    /// What the command line asks for: the console from power-on, a replay's match or the
    /// command line's.
    fn open(a: &Args) -> Result<Session, String> {
        if !(a.power_on || a.inputs.is_some()) {
            return Session::start(a);
        }
        let feed = match &a.inputs {
            Some(p) => Some(melee_sim::game::inputs::Recording::read(
                std::path::Path::new(p),
            )?),
            None => None,
        };
        let rec = match (&a.record_session, a.session_record) {
            (Some(p), _) => Some(std::path::PathBuf::from(p)),
            // A benchmark or a played-back session isn't recorded unless asked.
            (None, true) if a.bench.is_none() && feed.is_none() => {
                let dir = session_rec::dir();
                Some(session_rec::new_path(&dir, recording::local_now()))
            }
            (None, _) => None,
        };
        let saves = a
            .saves
            .as_ref()
            .map_or_else(saves::dir, std::path::PathBuf::from);
        let mut s = Session::power_on(a, Some(&saves), feed, rec.as_deref())?;
        s.set_aspect(a.aspect);
        Ok(s)
    }

    fn start(a: &Args) -> Result<Session, String> {
        melee_data::archive::share_data();
        let replay = match &a.replay {
            Some(path) => {
                let bytes = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
                Some((
                    Replay::parse(&bytes).map_err(|e| format!("{path}: {e}"))?,
                    path.clone(),
                ))
            }
            None => None,
        };
        Session::start_with(a, replay)
    }

    /// [`Session::start`] with the replay read already (and its file's name, for errors).
    fn start_with(a: &Args, replay: Option<(Replay, String)>) -> Result<Session, String> {
        let disc = Disc::open(restore::playable(&a.disc))
            .map_err(|e| format!("{}: {}", a.disc, settings::why(&e)))?;
        let (settings, replay) = match replay {
            Some((replay, path)) => {
                melee_sim::gekko_fp::set_fp_mode(replay_fp(&replay));
                let s = Settings::from_replay(&melee_slippi::start(&replay))
                    .map_err(|e| format!("{path}: {e}"))?;
                (s, Some(replay))
            }
            None => {
                // A developer's match plays Vanilla's rules, in the console's floating point.
                melee_sim::gekko_fp::set_fp_mode(FpMode::Hardware);
                let players: Vec<melee_sim::game::vs_match::Player> = (a.players.iter())
                    .enumerate()
                    .filter(|(_, p)| p.0 != 0xFF)
                    .map(
                        |(i, &(character, costume))| melee_sim::game::vs_match::Player {
                            character,
                            costume,
                            port: i as u8,
                            kind: 0,
                            cpu_level: 0,
                            team: i as u8,
                        },
                    )
                    .collect();
                let rules = GameRules::vs(a.stocks, a.minutes);
                let mut s = Settings::vs_special(a.stage, &players, &rules, &a.items, a.special);
                // A seed from the clock unless given: presentation-side, set once before the
                // match.
                s.seed = a.seed.unwrap_or_else(|| {
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.subsec_nanos())
                });
                (s, None)
            }
        };
        // A developer's match plays Vanilla's rules, so it saves no replay ([`saves_replays`]).
        // Each match reads at its settings' pace unless `--disc-speed` says: a developer's at a
        // drive's, which its music needs, and a replay's at Slippi's fast disc speed, as Slippi
        // Dolphin's playback reads (its `GALE01r2.ini`'s `FastDiscSpeed`), since the pace
        // reaches a replay's play (docs/player.md, "the player reads the disc at a drive's pace").
        let settings = Settings {
            disc: a.disc_speed.unwrap_or(settings.disc),
            ..settings
        };
        let mut s = Session::begin(&disc, &settings, replay, a.bench.is_none() && !a.mute)?;
        s.set_aspect(a.aspect);
        Ok(s)
    }

    /// Draws for frames shown at `aspect`: in widescreen, whose added sides show what the
    /// game camera doesn't reach, every fighter it marks off screen draws, as Slippi's
    /// widescreen code draws them (a cosmetic toggle, `Cosmetic::draw_offscreen_fighters`).
    fn set_aspect(&mut self, aspect: present::Aspect) {
        self.game_mut().cosmetic.draw_offscreen_fighters = aspect.widescreen().is_some();
    }

    /// Starts the match `settings` set from `disc`, with its sound mixed (and played when
    /// `play`), driven by `replay` if there is one.
    fn begin(
        disc: &Disc,
        settings: &Settings,
        replay: Option<Replay>,
        play: bool,
    ) -> Result<Session, String> {
        let mut load = |name: &str| DiscFile {
            entrynum: disc
                .entrynum(name)
                .unwrap_or_else(|e| panic!("{name}: {e}")),
            bytes: disc
                .read_file(name)
                .unwrap_or_else(|e| panic!("{name}: {e}")),
        };
        let (m, sound) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            sound::start(settings, play, &mut load)
        }))
        .map_err(|p| format!("the match couldn't start: {}", panic_text(&p)))??;
        Ok(Session {
            run: power::Run::Match(Box::new(m)),
            dol: disc.dol().map_err(|e| format!("main.dol: {e}"))?.into(),
            replay,
            ended: false,
            sound,
            length: None,
            console: None,
            // The mode the match started in.
            fp: melee_sim::gekko_fp::fp_mode(),
            cli: None,
            cli_read: None,
        })
    }

    /// Whether a live match of the Slippi ruleset runs (`game::live`): its own game and
    /// archives, drawn by a frame builder and renderer of its own ([`handoff`]).
    fn in_live_match(&self) -> bool {
        matches!(&self.run, power::Run::Console(s) if s.in_live_match())
    }

    /// Whether it's a match's own session (a replay, or a match from the command line), whose
    /// first tick starts the match.
    fn is_match(&self) -> bool {
        matches!(&self.run, power::Run::Match(_))
    }

    /// The ruleset the console runs (none for a match's session).
    fn ruleset(&self) -> Option<Ruleset> {
        match &self.run {
            power::Run::Console(s) => Some(s.setup.ruleset),
            power::Run::Match(_) => None,
        }
    }

    /// Where Melee's timeline is, when the game has one.
    fn timeline(&self) -> Option<u64> {
        self.game().audio.clock.as_ref().map(|c| c.now)
    }

    /// One engine tick with these controllers; the frame's draws if it renders. Its length on
    /// Melee's timeline is kept, and a long tick's samples stream live as audio frames arrive so
    /// the output ring never runs dry during long scene loads.
    fn tick(
        &mut self,
        pads: [melee_sim::input::pad::PadStatus; 4],
    ) -> melee_sim::game::vs_match::Frame {
        self.tick_with_sink(pads, None)
    }

    /// [`Session::tick`], optionally forwarding each streamed mid-tick audio chunk to `sink`
    /// (used by real-time audio-hitch tests driving `melee_audio::Simulated`).
    fn tick_with_sink(
        &mut self,
        pads: [melee_sim::input::pad::PadStatus; 4],
        mut sink: Option<sound::ChunkSink<'_>>,
    ) -> melee_sim::game::vs_match::Frame {
        melee_sim::gekko_fp::set_fp_mode(self.fp);
        let before = self.timeline();
        let tick = engine_tick(self.game());
        let scene_ending = self.game().scene.ending != 0;
        if let Some(snd) = &mut self.sound {
            snd.begin_tick();
        }
        let f = match (&mut self.run, &mut self.console) {
            (power::Run::Console(s), Some(p)) => {
                let f = if let Some(snd) = &mut self.sound {
                    let has_sink = sink.is_some();
                    let mut hook =
                        |audio: &mut melee_sim::audio::Audio,
                         data: &melee_data::archive::Archives| {
                            let mut forward = |chunk: &[[i16; 2]]| {
                                if let Some(cb) = sink.as_deref_mut() {
                                    cb(chunk);
                                }
                            };
                            snd.stream_ready(
                                audio,
                                data,
                                scene_ending,
                                has_sink.then_some(&mut forward as &mut dyn FnMut(&[[i16; 2]])),
                            );
                        };
                    melee_sim::audio::mix::with_frame_hook(&mut hook, || p.step(s, pads))
                } else {
                    p.step(s, pads)
                };
                // A scene's end isn't the session's; a played-back session's is its last read.
                if p.feed.as_ref().is_some_and(|(r, n)| *n >= r.len()) {
                    self.ended = true;
                }
                f
            }
            (power::Run::Match(m), _) => match (&mut self.replay, &mut self.cli) {
                (Some(r), Some(p)) => {
                    let (f, read) = comm::step(m, r, p);
                    self.cli_read = read;
                    f
                }
                (Some(r), None) => m.step_replay(&mut melee_slippi::Device(r)),
                (None, _) => m.step(pads),
            },
            (power::Run::Console(_), None) => unreachable!("a console without its platform"),
        };
        self.length = before.zip(self.timeline()).map(|(b, a)| melee_time(b, a));
        let long = self.length.is_some_and(|l| jit::is_long(l, tick));
        if let Some(snd) = &mut self.sound {
            let (game, data) = match &mut self.run {
                power::Run::Console(s) => (&mut s.game, &s.data),
                power::Run::Match(m) => (&mut *m.game, &m.data),
            };
            snd.finish_tick(&mut game.audio, data, long);
        }
        if matches!(self.run, power::Run::Match(_)) {
            self.ended |= f.ended;
        }
        f
    }

    /// Extrapolate's prediction of the next tick, on the predictor's copy of the match: with
    /// `pads` held (a replay's next frame for a replay). The session itself, its sound
    /// included, is only read.
    fn predict(
        &self,
        predictor: &mut Predictor<power::Run>,
        pads: [melee_sim::input::pad::PadStatus; 4],
    ) -> Result<Cost, String> {
        predictor.predict(&self.run, self.predicted_step(pads))
    }

    /// [`Session::predict`] on the prediction's own thread while `here` (the real tick's first
    /// frame, which doesn't need it) runs on this one ([`Predictor::predict_beside`]).
    fn predict_beside<R>(
        &self,
        predictor: &mut Predictor<power::Run>,
        pads: [melee_sim::input::pad::PadStatus; 4],
        here: impl FnOnce() -> R,
    ) -> (Result<Cost, String>, R, Beside) {
        predictor.predict_beside(&self.run, self.predicted_step(pads), here)
    }

    /// The predicted tick, on the predictor's copy, in the session's floating point (set on the
    /// thread it runs on): what it reads of the session (a replay's inputs, the disc's files)
    /// it only reads.
    fn predicted_step(
        &self,
        pads: [melee_sim::input::pad::PadStatus; 4],
    ) -> impl FnOnce(&mut power::Run) -> melee_sim::game::vs_match::Frame + Send + '_ {
        let fp = self.fp;
        let replay = self.replay.as_ref();
        let disc = (self.console.as_ref())
            .map(|p| p.directory.get_or_init(|| power::Directory::of(&p.disc)));
        move |c| {
            melee_sim::gekko_fp::set_fp_mode(fp);
            match c {
                power::Run::Match(m) => match replay {
                    Some(r) => m.step_replay(&mut melee_slippi::Device(r)),
                    None => m.step(pads),
                },
                power::Run::Console(s) => power::step_predicted(s, pads, disc),
            }
        }
    }
}

/// The floating point a replay plays in: Slippi Dolphin's JIT's for a Slippi replay, the console's
/// otherwise. A Slippi replay records its code list (Slippi Dolphin's, or the Slippi ruleset's in
/// melee-hd's recordings, `record::ruleset_codes`); a Vanilla recording of melee-hd's (the
/// oracle's, or one the player saved before 2026-11-19) records none and played in the
/// console's, and ssbm-rs's (`playedOn: ssbm-rs`, the benchmark matches in `data/bench`) were
/// played in the console's though they record Slippi's codes.
fn replay_fp(replay: &Replay) -> FpMode {
    if replay.gecko_codes.is_empty() || replay.played_on.as_deref() == Some("ssbm-rs") {
        FpMode::Hardware
    } else {
        FpMode::Slippi
    }
}

/// Whether a session under `ruleset` saves its matches as Slippi replays (Sarah, 2026-11-19:
/// "Slippi only"): under the Slippi ruleset they play back exactly in melee-hd and Slippi
/// Dolphin; under Vanilla none is saved, and the session's recording (`session_rec`) is its
/// exact record. The panel's Save replays box follows it ([`front::Panel`]).
pub(crate) fn saves_replays(ruleset: Ruleset) -> bool {
    ruleset == Ruleset::Slippi
}

/// Melee's time from `before` to `after` on its timeline.
fn melee_time(before: u64, after: u64) -> Duration {
    Duration::from_nanos(
        (after.saturating_sub(before) as u128 * 1_000_000_000 / u128::from(TB_HZ)) as u64,
    )
}

/// Restores `gekko_fp`'s thread-local mode to `FpMode::Hardware` on scope exit or panic,
/// preventing background threads from leaking `SLIPPI_THREADS` counts.
pub(crate) struct ResetFpMode;

impl Drop for ResetFpMode {
    fn drop(&mut self) {
        melee_sim::gekko_fp::set_fp_mode(FpMode::Hardware);
    }
}

fn panic_text(p: &Box<dyn std::any::Any + Send>) -> String {
    p.downcast_ref::<String>()
        .cloned()
        .or_else(|| p.downcast_ref::<&str>().map(|s| (*s).to_owned()))
        .unwrap_or_else(|| "a panic".into())
}

/// A key's name as the keyboard controller's bindings name it: winit's for its key code (`KeyX`,
/// `ArrowLeft`), which the default bindings use (`melee_input::Bindings::keyboard`).
fn key_name(code: KeyCode) -> String {
    format!("{code:?}")
}

/// The frame time statistics the loop logs.
#[derive(Default)]
struct Stats {
    ticks: u64,
    frames: u64,
    work: Duration,
    worst: Duration,
    /// Extrapolate's predictions and their time, and how many ticks ran beside a frame
    /// ([`App::tick_beside`]).
    predictions: u64,
    predicting: Duration,
    beside: u64,
    since: Option<Instant>,
    /// What melee-gpu had made at the last frame, with `MELEE_TEV_STATS`: a long frame logs
    /// what it made.
    made: Option<melee_gpu::made::Made>,
    /// When the last frame ended, with `MELEE_TEV_STATS`: a wait between frames is no frame's
    /// work, so the worst frame doesn't count it.
    ended: Option<Instant>,
}

/// Cached `MELEE_TEV_STATS` env check so `Stats::frame` avoids per-frame OS env lookups.
static TEV_STATS: std::sync::LazyLock<bool> =
    std::sync::LazyLock::new(|| std::env::var_os("MELEE_TEV_STATS").is_some());

impl Stats {
    fn frame(&mut self, work: Duration) {
        if *TEV_STATS {
            let now = melee_gpu::made::Made::now();
            let gap = self.ended.map_or(Duration::ZERO, |e| e.elapsed());
            if gap > Duration::from_millis(100) {
                eprintln!(
                    "frame gap: {:.1} ms since the last frame ended, {:.1} ms of it this frame's work, at frame {}",
                    gap.as_secs_f64() * 1000.0,
                    work.as_secs_f64() * 1000.0,
                    self.frames
                );
            }
            self.ended = Some(Instant::now());
            if work > Duration::from_millis(100) {
                let since = self.made.map_or(now, |m| m.since());
                eprintln!(
                    "long frame: {:.1} ms at frame {} ({})",
                    work.as_secs_f64() * 1000.0,
                    self.frames,
                    since.summary()
                );
            }
            self.made = Some(now);
        }
        self.frames += 1;
        self.work += work;
        self.worst = self.worst.max(work);
        let since = *self.since.get_or_insert_with(Instant::now);
        let t = since.elapsed();
        if t >= Duration::from_secs(5) {
            let s = t.as_secs_f64();
            let predicting = if self.predictions > 0 {
                format!(
                    ", predicting a tick {:.2} ms average",
                    self.predicting.as_secs_f64() * 1000.0 / self.predictions as f64,
                )
            } else {
                String::new()
            };
            let beside = if self.beside > 0 {
                format!(", {} of {} ticks beside a frame", self.beside, self.ticks)
            } else {
                String::new()
            };
            eprintln!(
                "{:.2} ticks/s, {:.2} frames/s, tick+frame {:.2} ms average, {:.2} ms worst{predicting}{beside}",
                self.ticks as f64 / s,
                self.frames as f64 / s,
                self.work.as_secs_f64() * 1000.0 / self.frames.max(1) as f64,
                self.worst.as_secs_f64() * 1000.0
            );
            *self = Stats {
                since: Some(Instant::now()),
                made: self.made,
                ended: self.ended,
                ..Stats::default()
            };
        }
    }
}

/// A frame the GPU is drawing, until the GPU's timing thread says it finished.
struct InFlight {
    id: u64,
    /// When its tick started (Off), or the frame (Interpolate, Extrapolate).
    start: Instant,
    /// The refresh it's meant for.
    target: Option<Instant>,
    /// Drawn on the frames' own schedule (Interpolate, Extrapolate).
    paced: bool,
    /// The window's number for its present, which the presentation feedback names it by.
    number: u64,
}

/// A latency log row, waiting for its frame's GPU time and, where the system says, the time it
/// reached the screen.
struct Row {
    id: Option<u64>,
    number: Option<u64>,
    tick: latency::Tick,
    done: bool,
    queued: Instant,
}

/// How long a row waits for its frame's GPU time before it's written without it.
const ROW_WAIT: Duration = Duration::from_millis(500);
/// How long a row whose GPU time is in waits for the time its frame reached the screen: a frame
/// replaced before it showed, or one the feedback missed, keeps its estimate.
const SHOWN_WAIT: Duration = Duration::from_millis(100);

/// Melee set aside while a replay from the Recordings tab plays: the console's session and
/// what draws it (its frame builder and renderer, whose state carries from frame to frame),
/// untouched until the replay ends, as the settings panel leaves Melee paused. Nothing of the
/// replay reaches it: a session is its own state, and between ticks the simulation keeps
/// nothing outside it but caches (`power_tests`' `a_replay_leaves_melee_as_it_was`).
struct Aside {
    session: Session,
    frames: Frames,
    renderer: Option<Gpu>,
    scale: u32,
    efb_width: u32,
    msaa: u32,
    fast: bool,
    console_view: Option<ConsoleView>,
    last_image: Option<melee_gpu::Frame>,
    still: Option<melee_sim::game::vs_match::Frame>,
    hold: jit::Hold<melee_sim::game::vs_match::Frame>,
    ticks: u64,
    motors: [bool; 4],
    /// The menus' frame builder and renderer, while Melee was in a live match.
    handoff: handoff::Handoff<Option<Gpu>>,
}

/// The settings panel, when the player boots the console: its settings, and its egui state
/// once the window exists.
struct Front {
    panel: front::Panel,
    window: Option<ui::Window>,
}

/// A power-on's session, or why there's none: what to say, and the stop when the boot stopped.
type Booted = Result<Session, (String, Option<report::Stop>)>;

/// An NKit image restoring while the window shows how far it has come ([`restore`]): its file's
/// name, and what follows.
struct Restoring {
    wait: progress::Wait<Result<(), Option<String>>>,
    file: String,
    then: Restored,
}

/// What follows an NKit image's restore.
enum Restored {
    /// Melee powers on: the image was the disc to play at launch.
    PowerOn,
    /// The disc changes to the image at this path, confirmed first: Change disc… chose it.
    ChangeDisc(String),
}

/// A replay's or a command-line match's session, held while its renderer waits for the saved
/// lists and its first frames are drawn ahead ([`ahead`]), the window showing the meter.
struct First {
    ahead: ahead::Ahead,
    session: Session,
}

/// A power-on's renderer made as it starts, with its scale, samples and aspect and the hold on
/// its lists ([`App::make_next_renderer`]).
type NextRenderer = (
    melee_gpu::Renderer,
    (u32, u32, present::Aspect),
    Option<melee_gpu::ListsHeld>,
);

struct App {
    /// The console (or a command line's match) playing; none while it powers on.
    session: Option<Session>,
    /// The window opened before the GPU was up, which the player draws in once it is.
    early_window: Option<std::sync::Arc<winit::window::Window>>,
    /// The power-on running in the background, which makes the next session (a replay's
    /// match while `replay` is set), or says why it couldn't (with the stop, when it stopped).
    booting: Option<std::thread::JoinHandle<Booted>>,
    /// When that power-on started, for its meter.
    boot_started: Instant,
    /// The renderer for the console that power-on makes, made as it starts so its pipelines are
    /// made during the boot rather than at the first frames, with its scale, samples and aspect,
    /// and its lists held until it's taken up but for the ruleset's first few
    /// ([`pipelines::booting`]).
    next_renderer: Option<NextRenderer>,
    /// A command line's match waiting for its first frames' pipelines ([`First`]).
    first: Option<First>,
    /// A replay drawn ahead while it plays, for its pipelines ([`ahead`]).
    ahead: Option<ahead::Ahead>,
    /// The meter's egui in the window where there's no settings panel (a command line's match).
    meter: Option<ui::Window>,
    /// An NKit image restoring, nothing else starting meanwhile.
    restoring: Option<Restoring>,
    /// When a wait's meter was last drawn.
    meter_drawn: Instant,
    /// The replay from the Recordings tab playing or loading, by its file's name.
    replay: Option<String>,
    /// Melee, set aside while that replay plays.
    aside: Option<Box<Aside>>,
    /// The settings panel, when the player boots the console.
    front: Option<Front>,
    /// The command line, with the settings applied.
    args: Args,
    /// The last frame shown, which the panel draws over.
    last_image: Option<melee_gpu::Frame>,
    /// The menus' gate note's painter, once it's shown.
    note_painter: Option<ui::Painter>,
    frames: Frames,
    /// The host's times for the debug performance monitor.
    host_times: monitor::HostTimes,
    gpu: present::Gpu,
    renderer: Option<Gpu>,
    shown: Option<present::Shown>,
    /// Lent to the tick's thread while a tick runs beside the frames ([`App::tick_beside`]).
    inputs: Lent<Inputs>,
    /// The controllers' moves in the settings panel while it shows.
    pad_nav: pad_nav::PadNav,
    /// Each port's rumble motor as the match last set it (`PADControlMotor`'s commands):
    /// the controllers' rumble output, which the save's rumble options decide.
    motors: [bool; 4],
    /// Places the ticks on Melee's clock, just in time for their refreshes.
    jit: jit::Scheduler,
    /// How ticks are timed and its margin, how they're placed now, and whether frames wait for
    /// refreshes.
    timing: jit::Timing,
    margin: Duration,
    policy: Option<jit::Policy>,
    waits: bool,
    /// The refreshes when known, as last read.
    grid: Option<jit::Grid>,
    /// The window's monitor's refresh rate, which the refresh times must match.
    monitor_hz: Option<u32>,
    /// How early the event loop's wait ends for the precise wait.
    guard: timing::Guard,
    /// Whether the display is variable-refresh, from when frames reached the screen, and the
    /// answer last said in the log.
    vrr: feedback::Vrr,
    vrr_said: Option<bool>,
    /// When the GPU finishes frames, and the frames it hasn't yet.
    gpu_done: Option<present::GpuDone>,
    inflight: VecDeque<InFlight>,
    /// With Interpolate or Extrapolate: a frame's lead before its refresh.
    frame_lead: jit::Lead,
    /// The frames meant for refreshes, matched to when they reached the screen where the
    /// presentation feedback says: the measured misses.
    on_screen: jit::OnScreen,
    /// Latency log rows waiting for their frames' GPU times.
    rows: VecDeque<Row>,
    stats: Stats,
    quit: bool,
    ticks: u64,
    max_ticks: Option<u64>,
    scale: u32,
    /// How frames are shown, and the renderer's EFB width for it at `scale`.
    aspect: present::Aspect,
    efb_width: u32,
    one_thread: bool,
    msaa: u32,
    /// Draws with the fast renderer.
    fast: bool,
    /// The window's size, which the internal resolution follows.
    window_size: (u32, u32),
    /// Alt is held (Alt+Enter toggles fullscreen).
    alt: bool,
    /// Why the match stopped, for the panel to show.
    stopped: Option<report::Stop>,
    /// The last stop this run, the session's recording (playing or last played) and when the
    /// run started, for Report a bug.
    last_stop: Option<report::Stop>,
    session_rec: Option<std::path::PathBuf>,
    started: std::time::SystemTime,
    /// The latency log, with `--latency-log`.
    latency: Option<latency::Log>,
    /// The input latency added back on purpose.
    delay: melee_input::Delay,
    /// The last second's latency, and the overlay showing it (F3), while it's on.
    live: latency::Live,
    overlay: Option<ui::Painter>,
    /// `--probe-flash`'s square and the probe key's events.
    probe: Option<probe::Flash>,
    /// F12 was pressed, or the flicker scan hit: the next frame drawn is captured into this
    /// folder ([`capture`]).
    capture_next: Option<std::path::PathBuf>,
    /// Transient on-screen note after an F12 capture completes or fails.
    capture_note: Option<(String, Instant)>,
    /// `--flicker-scan`'s scan of the presented frames.
    scan: Option<flicker::Scan>,
    /// How frames are drawn between ticks (the user/CLI choice), the effective mode for the
    /// current scene (`Mode::Extrapolate` becomes `Mode::Interpolate` outside playable matches),
    /// and when paced frames are due.
    mode: pacing::Mode,
    effective_mode: pacing::Mode,
    pacer: Option<pacing::Pacer>,
    /// With Interpolate or Extrapolate: the ticks the frames draw from.
    paced: paced::Paced,
    /// A scene's load: the screen keeps the frame shown before it until the load's length has
    /// passed, and Off's frame from after it waits until then.
    hold: jit::Hold<melee_sim::game::vs_match::Frame>,
    /// Persistent worker and in-flight state for asynchronous scene-transition loads ([`load`]).
    loader: Option<load::Worker>,
    loading: Option<load::Pending<LoadState, Ran>>,
    /// With Extrapolate: a prediction stopped, which is said once.
    prediction_failed: bool,
    /// With Interpolate or Extrapolate: a tick's latency measures, waiting for the first frame
    /// after it.
    pending: Option<latency::Tick>,
    /// The run's measures, with `--perf-report`.
    perf: Option<perf::Perf>,
    /// What the specialized shaders did, when the renderer last went.
    specialized: Option<String>,
    /// Camera Mode's frames drawn as the console draws them, for its snapshots
    /// ([`App::give_snapshot`]).
    console_view: Option<ConsoleView>,
    /// While a live match of the Slippi ruleset runs, which draws with a frame builder and
    /// renderer of its own: the menus' ([`handoff`]).
    handoff: handoff::Handoff<Option<Gpu>>,
    /// The replay viewer's controls, while a replay's match plays ([`viewer`]), the controllers'
    /// presses for them and when they were last read, and the bar's painter once it's shown.
    viewer: Option<viewer::Viewer>,
    viewer_pads: viewer::Pads,
    pads_read: Option<Instant>,
    bar_painter: Option<ui::Painter>,
    /// `--viewer-script`'s controls still to come, and when the replay started.
    script: VecDeque<(Duration, viewer::Control)>,
    script_from: Option<Instant>,
    /// `--viewer-script`'s `leave`: the replay is left as Esc and Back to Melee leave it.
    leave_asked: bool,
    /// The frames drawn now aren't shown: a seek's warm-up, or under the panel.
    unshown: bool,
    /// With Interpolate or Extrapolate: the thread the ticks run on beside the frames, made at
    /// the first ([`App::tick_beside`]); a paced frame's time on this thread; and what the
    /// frames read of the session besides the copy of its state, as the latest tick left it.
    ticker: Option<paced::Ticker>,
    frame_cpu: jit::Lead,
    scene_rest: SceneRest,
    /// Camera Mode's frames for the game, handed over before its next tick.
    snap: Snap,
    /// The display settings the frames, the renderer and the window show, as last applied
    /// ([`App::apply_display`]); none: everything is applied next.
    displayed: Option<display::Display>,
    /// A renderer being made anew while the settings panel shows, for a change of Antialiasing
    /// or the renderer: what it was made at (its scale and EFB width).
    rebuild: display::Rebuild<(melee_gpu::Renderer, u32, u32)>,
    /// With Off, the latest tick's frame, if it drew: its draws on the state it left are drawn
    /// again while the settings panel shows ([`App::draw_still`]).
    still: Option<melee_sim::game::vs_match::Frame>,
    /// A display setting changed while the panel shows: the paused frame is drawn again.
    redraw: bool,
    /// `MELEE_LOSE_GPU_AT=TICK` (tests): the GPU device is lost on purpose once the match has
    /// run this many ticks ([`melee_gpu::lost::Watch::lose`]).
    lose_at: Option<u64>,
    /// `MELEE_HANG_GPU_AT=OP:TICK` (tests): parks the next thread entering `OP` once the match
    /// has run `TICK` ticks ([`melee_gpu::lost::hang_next`]).
    hang_at: Option<(melee_gpu::lost::Op, u64)>,
    /// The GPU device was lost: the player stopped ([`App::gpu_lost`]).
    gpu_lost: bool,
    /// A command-line power-on failed: exit unsuccessfully once the event loop ends.
    failed: bool,
    /// Hides the OS mouse cursor over the game window during live play (and after 2 s idle in
    /// the replay viewer).
    hide_cursor: bool,
    cursor: cursor::CursorVisibility,
}

/// [`App::give_snapshot`], with the console's view in `view` and the GPU `gpu`: the snapshot's
/// frame, when the tick's draws copied one, for the game ([`Snap::give`]).
fn give_snapshot(
    view: &mut Option<ConsoleView>,
    gpu: &present::Gpu,
    s: &Session,
    draws: &[melee_sim::hsd::display::Draw],
) -> Option<Vec<u8>> {
    use melee_sim::game::gm::machine::Phase;
    use melee_sim::hsd::display::Draw;
    use melee_sim::lb::snap_write::IMAGE_SIZE;
    let camera =
        matches!(s.game().machine.phase, Phase::Scene { mode, .. } if mode == GameMode::CameraMode);
    if !camera {
        *view = None;
        return None;
    }
    if draws.is_empty() {
        return None;
    }
    let view = view.get_or_insert_with(|| {
        let mut frames = Frames::new();
        frames.space.load_dol(&s.dol);
        ConsoleView {
            frames,
            gpu: Gpu::new(pipelines::renderer(gpu, 1, 1, present::Aspect::STRETCHED)),
        }
    });
    let snapshot =
        s.game().camera_mode.snap.image != 0 && draws.iter().any(|d| matches!(d, Draw::SnapCopy));
    let fifo = view.frames.frame(s.game(), s.data(), draws);
    if snapshot {
        // RGB565, the snapshot copy's format (`snap_copy`).
        view.gpu.set_copies_to_memory(vec![4]);
    }
    let _ = view.gpu.run(&view.frames.space, s.data(), &fifo, None);
    if snapshot {
        view.gpu.set_copies_to_memory(Vec::new());
        let space = &view.frames.space;
        let at = space.dynamic(melee_render::mem::Dynamic::Snapshot, IMAGE_SIZE);
        let mut pixels = vec![0; IMAGE_SIZE as usize];
        space.read(s.data(), at, &mut pixels);
        return Some(pixels);
    }
    None
}

/// Camera Mode's frames for the game ([`give_snapshot`]), handed to it on the thread its next
/// tick runs on, right before the tick: the simulation keeps what it's given per thread
/// (`snap_write::give_frame`), and the paced ticks run on a thread of their own
/// ([`paced::Ticker`]).
#[derive(Default)]
struct Snap {
    /// The player renders every snapshot's frame (from the first tick after which it looked).
    gives: bool,
    /// The last tick's snapshot's frame, to hand over.
    frame: Option<Vec<u8>>,
}

impl Snap {
    /// Hands the game what it's owed, on the thread its next tick runs on: every snapshot's
    /// frame is the player's, the first too (no copy takes the buffer's bytes), and the last
    /// tick's.
    fn give(&mut self) {
        use melee_sim::lb::snap_write::{give_frame, will_give_frames};
        if self.gives {
            will_give_frames();
        }
        if let Some(pixels) = self.frame.take() {
            give_frame(pixels);
            eprintln!("Camera Mode: the snapshot's frame handed to the game");
        }
    }
}

/// What a frame reads besides its draws: the state a tick left and its archives (the session's,
/// or with Interpolate and Extrapolate the copy the frames draw, [`paced::Shown`]), the
/// executable, and what the console's platform said after the tick.
#[derive(Clone, Copy)]
struct Scene<'a> {
    game: &'a melee_sim::game::state::Game,
    data: &'a melee_data::archive::Archives,
    dol: &'a [u8],
    /// A console from power-on's (not a match's session), and the menus' gate it last refused.
    console: bool,
    refused: Option<(&'static melee_sim::game::menus_audit::Gate, Instant)>,
}

impl<'a> Scene<'a> {
    fn of(s: &'a Session) -> Scene<'a> {
        Scene {
            game: s.game(),
            data: s.data(),
            dol: &s.dol,
            console: s.console.is_some(),
            refused: s.console.as_ref().and_then(|p| p.gates.refused),
        }
    }
}

/// [`Scene`]'s parts besides the state, as the latest tick left them, for the paced frames
/// drawn from its copy while the session is the next tick's.
#[derive(Clone, Default)]
struct SceneRest {
    dol: Option<std::sync::Arc<[u8]>>,
    console: bool,
    refused: Option<(&'static melee_sim::game::menus_audit::Gate, Instant)>,
}

impl SceneRest {
    fn of(s: &Session) -> SceneRest {
        SceneRest {
            dol: Some(s.dol.clone()),
            console: s.console.is_some(),
            refused: s.console.as_ref().and_then(|p| p.gates.refused),
        }
    }

    fn with<'a>(&'a self, shown: &'a paced::Shown) -> Scene<'a> {
        Scene {
            game: shown.game(),
            data: shown.data(),
            dol: self.dol.as_deref().unwrap_or_default(),
            console: self.console,
            refused: self.refused,
        }
    }
}

/// A value lent out for a while (the controllers, to the tick's thread while a tick runs beside
/// the frames, [`App::tick_beside`]): it's used as the value, which must be back by then.
struct Lent<T>(Option<T>);

impl<T> Lent<T> {
    fn new(v: T) -> Lent<T> {
        Lent(Some(v))
    }

    fn lend(&mut self) -> T {
        self.0.take().expect("lent out already")
    }

    fn give_back(&mut self, v: T) {
        self.0 = Some(v);
    }
}

impl<T> std::ops::Deref for Lent<T> {
    type Target = T;

    fn deref(&self) -> &T {
        self.0.as_ref().expect("lent out")
    }
}

impl<T> std::ops::DerefMut for Lent<T> {
    fn deref_mut(&mut self) -> &mut T {
        self.0.as_mut().expect("lent out")
    }
}

/// A tick that ran ([`App::run_tick`] on this thread, [`App::tick_beside`] on the tick's own):
/// when it started, how long it simulated, its frame or why it stopped (and the stop's place,
/// taken on its thread), Extrapolate's prediction made after it, and when that was done.
struct Ran {
    start: Instant,
    simulated: Duration,
    f: Result<melee_sim::game::vs_match::Frame, (String, Option<report::Stop>)>,
    made: Option<Result<Cost, String>>,
    done: Instant,
}

/// After a paced tick, on the thread it ran on: with `copy` (a tick beside the frames), the copy
/// of what it left for the frames and, with Extrapolate after a tick that drew, the next tick
/// predicted with `next` beside the copy ([`paced::Back::fill`]).
fn fill_back(
    back: &mut paced::Back,
    s: &Session,
    mode: pacing::Mode,
    f: &melee_sim::game::vs_match::Frame,
    next: paced::Pads,
    copy: bool,
) -> Option<Result<Cost, String>> {
    let step =
        (mode == pacing::Mode::Extrapolate && !f.draws.is_empty()).then(|| s.predicted_step(next));
    back.fill(&s.run, step, copy)
}

/// State lent to [`load::Worker`] while a scene-transition tick runs off the event-loop thread.
struct LoadState {
    session: Session,
    snap: Snap,
    back: paced::Back,
}

/// A renderer drawing the frames as the console does (640 by 480, unwidened), never shown.
struct ConsoleView {
    frames: Frames,
    gpu: Gpu,
}

impl App {
    fn has_session(&self) -> bool {
        self.session.is_some() || self.loading.is_some()
    }

    fn ended(&self) -> bool {
        if self.loading.is_some() {
            return false;
        }
        self.session.as_ref().is_none_or(|s| s.ended)
    }

    fn cursor_context(&self) -> cursor::Context {
        let paneled = self.front.as_ref().is_some_and(|f| f.panel.open);
        let active_session = self.has_session()
            && self.booting.is_none()
            && self.restoring.is_none()
            && self.first.is_none();
        cursor::Context {
            hide_cursor: self.hide_cursor,
            active_session,
            paneled,
            viewer: self.viewer.is_some(),
        }
    }

    fn sync_cursor(&mut self, now: Instant) {
        let ctx = self.cursor_context();
        if let Some(visible) = self.cursor.sync(ctx, now)
            && let Some(s) = &self.shown
        {
            s.window.set_cursor_visible(visible);
        }
    }

    fn clamp_cursor_wait(&self, flow: ControlFlow, now: Instant) -> ControlFlow {
        let Some(deadline) = self.cursor.hide_deadline(self.cursor_context(), now) else {
            return flow;
        };
        match flow {
            ControlFlow::Wait => ControlFlow::WaitUntil(deadline),
            ControlFlow::WaitUntil(t) => ControlFlow::WaitUntil(t.min(deadline)),
            ControlFlow::Poll => ControlFlow::Poll,
        }
    }

    /// How ticks are placed now, with the display's refreshes where they're known; says so when
    /// it changes.
    fn sync(&mut self) -> (jit::Policy, Option<jit::Grid>) {
        let expected = self.monitor_hz.map(|m| pacing::refresh_period(Some(m)));
        let window = self.shown.as_ref().and_then(|s| s.feedback().grid());
        let grid = timing::refresh_grid(expected, window);
        let immediate = self
            .shown
            .as_ref()
            .is_some_and(|s| s.present_mode() == wgpu::PresentMode::Immediate);
        let tick = self.jit.tick();
        // Whether the display is variable-refresh, measured from when frames reached the
        // screen against its refreshes' period (its nominal one where the times aren't known).
        self.vrr.set_period(grid.map(|g| g.period).or(expected));
        let vrr = self.vrr.answer();
        if let Some(s) = &mut self.shown {
            s.set_fixed_period(grid.filter(|_| vrr == Some(false)).map(|g| g.period));
        }
        if let Some(p) = &mut self.pacer {
            p.set_display(vrr);
        }
        let mut policy = self.timing.policy(grid, immediate, tick, vrr);
        // The automatic choice aligns only where it pays: when the lead is shorter than the
        // median cost and the half refresh a frame waits on average.
        let lead = if self.mode.paced() {
            &self.frame_lead
        } else {
            &self.jit.lead
        };
        if let (jit::Timing::Auto, jit::Policy::Aligned, Some(g)) = (self.timing, policy, grid)
            && !lead.pays(g.period, self.policy == Some(jit::Policy::Aligned))
        {
            policy = jit::Policy::Cadence;
        }
        // Frames wait for a refresh unless they're presented at once or the display waits for
        // them (variable refresh: measured so, or, unmeasured, what the automatic choice takes a
        // display to be when its rate isn't a multiple of the ticks').
        self.waits = self.timing.waits(grid, immediate, tick, vrr);
        self.grid = grid;
        if self.policy != Some(policy) {
            let at = grid.map_or(String::new(), |g| {
                format!(
                    ", refreshes every {:.3} ms",
                    g.period.as_secs_f64() * 1000.0
                )
            });
            let costs = lead.median().map_or(String::new(), |m| {
                format!(
                    " (lead {:.2} ms, median cost {:.2} ms)",
                    lead.get().as_secs_f64() * 1000.0,
                    m.as_secs_f64() * 1000.0
                )
            });
            eprintln!("tick timing: {}{at}{costs}", policy.name());
            self.policy = Some(policy);
        }
        (policy, grid)
    }

    /// Plans the next tick: just in time for its refresh, or with Interpolate and Extrapolate
    /// for the first frame that will show it.
    fn plan_tick(&mut self, now: Instant) -> jit::Plan {
        let (policy, grid) = self.sync();
        match &self.pacer {
            Some(p) if self.mode.paced() => {
                let period = match (policy, grid) {
                    (jit::Policy::Aligned, Some(g)) => g.period,
                    _ => p.refresh(),
                };
                self.jit.plan_before_frames(now, policy, p.due(), period)
            }
            _ => self.jit.plan(now, policy, grid),
        }
    }

    /// Whether the next console tick is a known scene transition (`scene.ending != 0`) that can
    /// start immediately on the load worker thread, giving the audio ring ~16 ms of extra cushion
    /// while keeping the window event loop responsive.
    fn can_start_early_load(&self, now: Instant) -> bool {
        if self.loading.is_some()
            || self.ended()
            || self.hold.holds(now)
            || self.viewer.is_some()
            || self.max_ticks.is_some_and(|n| self.ticks >= n)
        {
            return false;
        }
        self.session
            .as_ref()
            .is_some_and(|s| !s.is_match() && s.game().scene.ending != 0)
    }

    /// Launches a scene-transition tick asynchronously on [`load::Worker`].
    fn start_async_load(&mut self, plan: jit::Plan) {
        let held = self.hold.take();
        self.show_held(held);
        let session = self.session.take().expect("a console session");
        if self.mode.paced() {
            self.paced.make_current(&session.run);
        }
        let mut pads = self.delay.apply(self.inputs.read());
        if let Some(h) = &self.args.holds {
            pads = h.at(self.ticks);
        }
        let next = self.delay.next().unwrap_or(pads);
        let mode = self.mode;
        let state = LoadState {
            session,
            snap: std::mem::take(&mut self.snap),
            back: std::mem::take(&mut self.paced.back),
        };
        let worker = self.loader.get_or_insert_with(load::Worker::default);
        let pending = worker.spawn(plan, state, move |st| {
            let start = Instant::now();
            st.snap.give();
            let f =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| st.session.tick(pads)))
                    .map_err(|p| (panic_text(&p), report::take_last()));
            let simulated = start.elapsed();
            let effective = mode.for_scene(st.session.run.is_match_scene());
            let made = match &f {
                Ok(f) if effective.paced() => {
                    fill_back(&mut st.back, &st.session, effective, f, next, true)
                }
                _ => None,
            };
            Ran {
                start,
                simulated,
                f,
                made,
                done: Instant::now(),
            }
        });
        self.loading = Some(pending);
    }

    /// Lands an in-flight scene load once the worker finishes and `now >= plan.start`.
    fn poll_loading(&mut self, now: Instant) -> bool {
        let Some(pending) = self.loading.take() else {
            return false;
        };
        match pending.take_ready(now) {
            Ok((plan, state, ran)) => {
                self.session = Some(state.session);
                self.snap = state.snap;
                self.paced.back = state.back;
                self.after_tick(plan, ran);
                true
            }
            Err(pending) => {
                self.loading = Some(pending);
                false
            }
        }
    }

    /// Blocks until any in-flight scene load finishes and restores `self.session`.
    fn finish_loading(&mut self) {
        let Some(pending) = self.loading.take() else {
            return;
        };
        let (plan, state, ran) = pending.wait();
        self.session = Some(state.session);
        self.snap = state.snap;
        self.paced.back = state.back;
        self.after_tick(plan, ran);
    }

    /// Runs the ticks that are due: controllers read, tick, and with Off its frame drawn and
    /// presented. Returns when the next tick starts.
    fn run_due(&mut self) -> Instant {
        loop {
            self.collect_done();
            let now = Instant::now();
            self.poll_loading(now);
            if let Some(pending) = &self.loading {
                let poll = now + load::POLL;
                return if pending.start() > now {
                    poll.min(pending.start())
                } else {
                    poll
                };
            }
            let held = self.hold.end(now);
            self.show_held(held);
            if self.can_start_early_load(now) {
                let plan = self.plan_tick(now);
                self.start_async_load(plan);
                return now + load::POLL;
            }
            let plan = self.plan_tick(now);
            if self.ended() || now < plan.start {
                return plan.start;
            }
            let ran = if self.ticks_beside() {
                self.tick_beside(plan, None)
            } else {
                self.run_tick(plan)
            };
            if !ran {
                return plan.start;
            }
        }
    }

    /// Presents Off's frame from after a scene's load, which waited for the load's length
    /// ([`jit::Hold`]), drawn now as the tick left the state: no tick has run since.
    fn show_held(&mut self, held: Option<melee_sim::game::vs_match::Frame>) {
        let Some(f) = held else { return };
        let start = Instant::now();
        self.draw_frame(&f.draws, start, None);
        self.stats.frame(start.elapsed());
        self.keep_still(f);
    }

    /// Shows the last frame shown again: the window resized, or the settings panel closed,
    /// while the screen holds it through a scene's load.
    fn show_again(&mut self) {
        if let (Some(shown), Some(image)) = (&mut self.shown, &self.last_image) {
            let _ = shown.present(&self.gpu, image, None, |_, _, _| {});
        }
    }

    /// Runs a tick as planned on this thread (with Off, its frame drawn and presented after
    /// it); false when the match stopped.
    fn run_tick(&mut self, plan: jit::Plan) -> bool {
        // A frame still held (the clock put back on now since) shows before the tick moves on.
        let held = self.hold.take();
        self.show_held(held);
        let start = Instant::now();
        let mut pads = self.delay.apply(self.inputs.read());
        if let Some(h) = &self.args.holds {
            pads = h.at(self.ticks);
        }
        self.snap.give();
        let session = self.session.as_mut().expect("a match");
        let f = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| session.tick(pads)))
            .map_err(|p| (panic_text(&p), report::take_last()));
        let simulated = start.elapsed();
        // Paced frames draw the session itself until a tick runs beside them: no copy.
        let effective = self.mode.for_scene(session.run.is_match_scene());
        let made = match &f {
            Ok(f) if effective.paced() => {
                let next = self.delay.next().unwrap_or(pads);
                fill_back(&mut self.paced.back, session, effective, f, next, false)
            }
            _ => None,
        };
        let done = Instant::now();
        self.after_tick(
            plan,
            Ran {
                start,
                simulated,
                f,
                made,
                done,
            },
        )
    }

    /// With Interpolate or Extrapolate, runs the tick `plan` places on the tick's own thread
    /// ([`paced::Ticker`]) while this thread draws the latest tick's frames from the copy of
    /// what it left: with `first`, the frame due then, which would still be drawing when the
    /// tick starts; then any frame due before the frame the tick is meant for, which waits for
    /// the tick (it shows it). The tick reads the controllers when it starts, as on this thread,
    /// and after it the copy of what it left and the next tick's prediction are made beside each
    /// other ([`fill_back`]). False when the match stopped.
    fn tick_beside(&mut self, plan: jit::Plan, first: Option<Instant>) -> bool {
        let held = self.hold.take();
        self.show_held(held);
        let mut session = self.session.take().expect("a match");
        // The frames meanwhile draw a copy of what the latest tick left: made now if that tick
        // ran on this thread.
        self.paced.make_current(&session.run);
        let mut inputs = self.inputs.lend();
        let added = self.delay.frames();
        let mut delay = std::mem::replace(&mut self.delay, melee_input::Delay::new(added));
        let holds = self.args.holds.as_ref().map(|h| h.at(self.ticks));
        let mut back = std::mem::take(&mut self.paced.back);
        let mut snap = std::mem::take(&mut self.snap);
        let mode = self.mode;
        let ticker = self.ticker.take().unwrap_or_default();
        let (ran, drawn) = ticker.beside(
            || {
                timing::sleep_until(plan.start);
                let start = Instant::now();
                let mut pads = delay.apply(inputs.read());
                if let Some(h) = holds {
                    pads = h;
                }
                snap.give();
                let f =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| session.tick(pads)))
                        .map_err(|p| (panic_text(&p), report::take_last()));
                let simulated = start.elapsed();
                let effective = mode.for_scene(session.run.is_match_scene());
                let made = match &f {
                    Ok(f) => {
                        let next = delay.next().unwrap_or(pads);
                        fill_back(&mut back, &session, effective, f, next, true)
                    }
                    Err(_) => None,
                };
                Ran {
                    start,
                    simulated,
                    f,
                    made,
                    done: Instant::now(),
                }
            },
            |done| self.frames_beside(&plan, done, first),
        );
        self.ticker = Some(ticker);
        self.session = Some(session);
        self.inputs.give_back(inputs);
        self.delay = delay;
        self.paced.back = back;
        self.snap = snap;
        self.stats.beside += u64::from(drawn > 0);
        self.after_tick(plan, ran)
    }

    /// The latest tick's frames while the next runs on the tick's thread ([`App::tick_beside`]):
    /// the one due at `first`, then each that comes due before the frame the tick is meant for
    /// (`plan`'s target), until the tick is done. The frame meant for the tick, and any after
    /// it, wait for the tick: they show it. How many were drawn.
    fn frames_beside(
        &mut self,
        plan: &jit::Plan,
        done: &paced::Done,
        first: Option<Instant>,
    ) -> u32 {
        let mut drawn = 0;
        if let Some(now) = first {
            self.draw_now(now);
            drawn += 1;
        }
        let half = self
            .pacer
            .as_ref()
            .map_or(Duration::ZERO, |p| p.refresh() / 2);
        loop {
            if done.is_done() {
                break;
            }
            let before = self
                .frame_due(Instant::now())
                .filter(|&d| plan.target.is_some_and(|t| d + half < t));
            let Some(due) = before else {
                done.wait();
                break;
            };
            if done.wait_until(due) {
                break;
            }
            // The frames the GPU finished meanwhile, as [`App::run_due`] takes them in before a
            // frame drawn without a tick beside it: one that missed its refresh moves this one on
            // past the frames queued behind it ([`jit::OnScreen::ready`]).
            self.collect_done();
            if self.pacer.as_ref().is_some_and(|p| p.due() > due) {
                continue;
            }
            self.draw_now(Instant::now());
            drawn += 1;
        }
        drawn
    }

    /// What follows a tick that ran (`ran`), on this thread or beside the frames: the rumble,
    /// a live match's handoff, Melee's clock, and with Off the tick's frame drawn and presented,
    /// with Interpolate and Extrapolate the frames' new tick; false when the match stopped.
    fn after_tick(&mut self, plan: jit::Plan, ran: Ran) -> bool {
        let Ran {
            start,
            simulated,
            f,
            made,
            done,
        } = ran;
        let f = match f {
            Ok(f) => f,
            Err((why, last)) => {
                self.record_stop(why, last);
                return false;
            }
        };
        self.host_times.sim(simulated);
        // Counted, and whether it's to be forgotten, before the handoff below forgets the
        // predictor's copy.
        let forget = self.predicted(made);
        let session = self.session.as_mut().expect("a match");
        // The tick before's draws don't draw the state this one left.
        if let Some(old) = self.still.take() {
            session.recycle(old);
        }
        // The pad library's motor commands this tick, to the controllers.
        if f.pads.motors.iter().any(Option::is_some) {
            for (on, m) in self.motors.iter_mut().zip(f.pads.motors) {
                if let Some(m) = m {
                    *on = m == melee_sim::input::rumble::Motor::Rumble;
                }
            }
            self.inputs.rumble(self.motors);
        }
        let audio = session.sound.as_ref().and_then(sound::Sound::stats);
        let samples = session.sound.as_ref().map(|s| s.samples().len());
        let length = session.length;
        self.follow_live();
        let tick = self.tick_length();
        let wall = length.map(|l| self.wall(l));
        // A match's own session: its first tick starts the match.
        if self.ticks == 0
            && let (Some(r), Some(s)) = (&mut self.renderer, &self.session)
            && s.is_match()
        {
            prepare_match(r, &self.frames, s);
        }
        self.give_snapshot(&f.draws);
        let session = self.session.as_mut().expect("a match");
        self.jit.ran(&plan);
        // A long tick (a scene's load) holds the next tick back by its length on Melee's
        // timeline, as a console plays on through the load, and by the dry spell its own
        // computing caused (a longer one is a stall's, the host late before the tick).
        let dry = audio.map_or(Duration::ZERO, |a| a.dry.min(simulated));
        let later = wall.map_or(Duration::ZERO, |l| self.jit.took(l, dry));
        self.stats.ticks += 1;
        self.ticks += 1;
        if let Some(v) = &mut self.viewer {
            v.ticked(session, self.ticks, Some(&f.draws));
        }
        if self.max_ticks.is_some_and(|n| self.ticks >= n) {
            session.ended = true;
        }
        if tick != self.jit.tick() {
            // A game sped up (Lightning Melee) runs its engine ticks more often: Melee's clock
            // follows from the next tick, and the frames between ticks too.
            self.jit.set_tick(tick);
            if self.mode.paced() {
                self.start_pacing(self.mode);
            }
        }
        let mut frame = None;
        let mut id = None;
        let long = !later.is_zero();
        let effective = self
            .mode
            .for_scene(self.session.as_ref().expect("a match").run.is_match_scene());
        self.effective_mode = effective;
        if self.mode.paced() {
            // A tick that draws nothing is kept too: the frames hold the image shown until a
            // tick draws again, rather than draw the last tick's draws on the new state
            // ([`paced`]).
            let session = self.session.as_mut().expect("a match");
            // After a long tick the frames hold the image shown before the load until the
            // load's length has passed, then draw the tick as it is (Interpolate blends nothing
            // across the load; Extrapolate's frame then is the tick's own) and move on from
            // there as the tick's due time then says.
            if long {
                self.hold.tick(None, plan.due, later);
                self.paced.loading();
            }
            // The copy of what the tick left and the next tick's prediction, made after it on
            // its thread (the controllers the next tick will see if they're known, an added delay
            // having read them, else these held), become what the frames draw.
            self.scene_rest = SceneRest::of(session);
            if let Some(old) = self
                .paced
                .landed(effective, session.game(), f, plan.due + later)
            {
                session.recycle(old);
            }
            if forget {
                self.paced.forget();
            }
            if !long {
                self.jit.tick_done(start, done, plan.target);
            }
        } else if long && !f.draws.is_empty() {
            // A long tick's frame is the scene's first after the load: it waits until the load's
            // length has passed, the frame from before the load on screen meanwhile.
            self.hold.tick(Some(f), plan.due, later);
        } else {
            let drew = !f.draws.is_empty() && plan.render;
            if drew {
                if let Some((mut times, shown)) = self.draw_frame(&f.draws, start, None) {
                    times.target = plan.target.map(|t| t.saturating_duration_since(start));
                    id = Some(self.watch(&shown, start, plan.target, false));
                    frame = Some(times);
                }
                self.stats.frame(start.elapsed());
            }
            // Kept to draw again while the settings panel shows ([`App::draw_still`]).
            if drew {
                self.still = Some(f);
            } else {
                self.session.as_mut().expect("a match").recycle(f);
            }
        }
        let t = latency::Tick {
            at: Some(start),
            late: start.saturating_duration_since(plan.start),
            ages: self.inputs.ages,
            adapter_reports: self.inputs.adapter.as_ref().map(|a| a.reports()),
            sim: simulated,
            frame,
            audio,
            length,
            samples,
        };
        if self.mode.paced() && !long {
            // Logged with the first frame drawn after it.
            if let Some(p) = self.pending.replace(t) {
                self.queue_row(None, p);
            }
        } else {
            // A long tick's frame waits for its load's length on purpose: its row has none.
            if let Some(p) = self.pending.take() {
                self.queue_row(None, p);
            }
            self.queue_row(id, t);
        }
        true
    }

    /// Has the GPU's timing thread note when the frame `shown` presented is done: a frame
    /// started at `start` (its tick's start with Off) and meant for `target`.
    fn watch(
        &mut self,
        shown: &present::Presented,
        start: Instant,
        target: Option<Instant>,
        paced: bool,
    ) -> u64 {
        let device = &self.gpu.device;
        let g = self
            .gpu_done
            .get_or_insert_with(|| present::GpuDone::new(device));
        let id = g.watch(shown.submission.clone());
        if let Some(t) = target {
            self.on_screen.sent(shown.number, t, paced);
        }
        if self.inflight.len() >= 64 {
            self.inflight.pop_front();
        }
        self.inflight.push_back(InFlight {
            id,
            start,
            target,
            paced,
            number: shown.number,
        });
        id
    }

    /// Takes in the frames the GPU finished: their costs and missed refreshes, and their log
    /// rows' times; writes the rows that are complete.
    fn collect_done(&mut self) {
        let done = self
            .gpu_done
            .as_ref()
            .map_or_else(Vec::new, present::GpuDone::finished);
        for (id, at) in done {
            let Some(i) = self.inflight.iter().position(|f| f.id == id) else {
                continue;
            };
            // Frames before it that never reported won't now.
            let f = self.inflight.drain(..=i).next_back().expect("the frame");
            let shown = match (self.waits, self.grid, f.target) {
                (true, Some(g), Some(t)) => jit::shown_at(g, t, at),
                (true, Some(g), None) => g.at_or_after(at + jit::LATCH),
                _ => at,
            };
            // By how much the frame missed its refresh, if it did.
            let late = if f.paced {
                self.frame_lead.add(at.saturating_duration_since(f.start));
                let period = self.pacer.as_ref().map_or(Duration::ZERO, |p| p.refresh());
                f.target.map(|t| {
                    let late = jit::missed_by(self.grid, t, at, period);
                    self.jit.counts.targeted += 1;
                    if late.is_some() {
                        self.jit.counts.missed += 1;
                        self.frame_lead.missed();
                    } else {
                        self.frame_lead.met();
                    }
                    late
                })
            } else {
                // One frame a tick's schedule takes the late refresh itself
                // ([`jit::Scheduler::ready`]): only whether it missed matters here.
                (self.jit.ready(f.start, f.target, at, self.grid))
                    .map(|m| m.then_some(Duration::ZERO))
            };
            let missed = late.map(|l| l.is_some());
            // A paced frame that missed: the frames queued behind it are passed over now, as one
            // frame a tick's are, measured or not.
            if let Some(l) = late
                && let Some(v) = self.on_screen.ready(f.number, l)
            {
                self.measured(v);
            }
            if let Some(r) = self.rows.iter_mut().find(|r| r.id == Some(id)) {
                let from = r.tick.at.unwrap_or(f.start);
                if let Some(t) = &mut r.tick.frame {
                    t.ready = Some(at.saturating_duration_since(from));
                    if !t.measured {
                        t.shown = Some(shown.saturating_duration_since(from));
                    }
                    t.missed = missed;
                }
                r.done = true;
                r.queued = Instant::now();
            }
        }
        // When frames reached the screen, where the system says: the rows' shown times, and
        // the display's kind from the refreshes read as they came.
        let (measures, steers, displayed) = match &mut self.shown {
            Some(s) => (
                s.feedback().measures_frames(),
                s.feedback().steers(),
                s.displayed(),
            ),
            None => (false, true, Vec::new()),
        };
        for d in displayed {
            // Watched only (`MELEE_PRESENT_FEEDBACK=watch`): the rows' times alone.
            if d.exact && steers {
                self.vrr.add(d.at);
                if let Some(p) = &mut self.pacer {
                    p.displayed(d.at);
                }
                // A frame meant for a refresh: shown late, the frames queued behind it wait a
                // refresh fewer, and the lead takes the measured miss ([`jit::OnScreen`]).
                if let Some(g) = self.grid
                    && let Some(v) = self.on_screen.displayed(d.number, d.at, g.period)
                {
                    self.measured(v);
                }
            }
            if let Some(r) = self.rows.iter_mut().find(|r| r.number == Some(d.number))
                && let Some(t) = &mut r.tick.frame
            {
                let from = r.tick.at.unwrap_or(d.at);
                t.shown = Some(d.at.saturating_duration_since(from));
                t.measured = true;
            }
        }
        if self.vrr.answer() != self.vrr_said {
            self.vrr_said = self.vrr.answer();
            eprintln!("display: {}", self.vrr.describe());
        }
        let now = Instant::now();
        while let Some(r) = self.rows.front() {
            let measured = r.tick.frame.is_some_and(|f| f.measured);
            let complete = r.done && (measured || !measures || now - r.queued > SHOWN_WAIT);
            if !(r.id.is_none() || complete || now - r.queued > ROW_WAIT) {
                break;
            }
            let r = self.rows.pop_front().expect("a row");
            self.log_tick(r.tick);
        }
    }

    /// What a frame's time on screen said, measured or (a paced frame the GPU missed, by the
    /// estimate, [`jit::OnScreen::ready`]) not: to the frames' lead and pacer with Interpolate or
    /// Extrapolate, else to the ticks' schedule.
    fn measured(&mut self, v: jit::Verdict) {
        match v {
            jit::Verdict::OnTime { paced: true } => self.frame_lead.shown(false),
            jit::Verdict::OnTime { paced: false } => self.jit.lead.shown(false),
            jit::Verdict::Late {
                by,
                paced: true,
                blame,
            } => {
                if let Some(p) = &mut self.pacer {
                    p.shown_late(by);
                }
                self.jit.counts.shown_late(blame);
                if blame {
                    self.frame_lead.shown(true);
                }
            }
            jit::Verdict::Late {
                by,
                paced: false,
                blame,
            } => self.jit.shown_late(by, blame),
        }
    }

    /// Queues a tick's row, to be written once its frame's GPU time is in.
    fn queue_row(&mut self, id: Option<u64>, tick: latency::Tick) {
        let number = id
            .and_then(|i| self.inflight.iter().find(|f| f.id == i))
            .map(|f| f.number);
        self.rows.push_back(Row {
            id,
            number,
            tick,
            done: false,
            queued: Instant::now(),
        });
    }

    /// With Extrapolate, after the latest tick's prediction was made beside the copy of what it
    /// left (`made`, None when there was none to make): it's counted, and said once if it
    /// stopped. After a tick without a display pass the frames hold the image shown, and
    /// nothing is predicted. Whether it's to be forgotten: a predicted tick that loads (a
    /// trophy's model: the copy ran long; a new scene's isn't predicted at all) is, as its frame
    /// is the one after the load, which the screen shows only once the load's length has
    /// passed, so the frames until the real tick draw the latest as it is.
    fn predicted(&mut self, made: Option<Result<Cost, String>>) -> bool {
        let session = self.session.as_ref().expect("a match");
        match made {
            Some(Ok(cost)) => {
                self.stats.predictions += 1;
                self.stats.predicting += cost.total();
                let predicted = (self.paced.back.predictor.predicted())
                    .and_then(|c| c.game().audio.clock.as_ref().map(|c| c.now));
                session
                    .timeline()
                    .zip(predicted)
                    .map(|(b, a)| melee_time(b, a))
                    .is_some_and(|length| jit::is_long(self.wall(length), self.jit.tick()))
            }
            Some(Err(why)) if !self.prediction_failed => {
                eprintln!("the next tick's prediction stopped (frames draw the latest): {why}");
                self.prediction_failed = true;
                false
            }
            Some(Err(_)) | None => false,
        }
    }

    fn log_tick(&mut self, t: latency::Tick) {
        if let Some(p) = &mut self.perf {
            p.sim(t.sim);
        }
        self.live.tick(t);
        if let Some(log) = &mut self.latency {
            log.tick(t);
        }
    }

    /// With Interpolate or Extrapolate, draws the frame that's due, if one is: between the last
    /// two ticks, or the latest and the next predicted, at the fraction its display time gives
    /// ([`pacing`]). Aligned to the refreshes, each frame starts its lead before the refresh
    /// it's meant for. After a tick that drew nothing its refreshes keep the image shown.
    /// Returns when the next frame is due.
    fn draw_due(&mut self) -> Option<Instant> {
        let now = Instant::now();
        let due = self.frame_due(now)?;
        if now < due {
            return Some(due);
        }
        // The next tick would start while this frame is drawing: it runs on its own thread
        // beside the frame rather than wait for it to end ([`App::tick_beside`]).
        match self.tick_within(now) {
            Some(plan) => {
                self.tick_beside(plan, Some(now));
            }
            None => self.draw_now(now),
        }
        Some(self.pacer.as_ref()?.due())
    }

    /// When the next paced frame is due, its alignment to the refreshes brought up to date; none
    /// without a pacer or a tick to draw.
    fn frame_due(&mut self, now: Instant) -> Option<Instant> {
        let aligned = self
            .grid
            .filter(|_| self.policy == Some(jit::Policy::Aligned));
        let lead = self.frame_lead.get();
        let (Some(pacer), Some(_)) = (&mut self.pacer, self.paced.due()) else {
            return None;
        };
        if aligned.is_some() != pacer.target().is_some() {
            pacer.align(now, aligned, lead);
        }
        Some(pacer.due())
    }

    /// With Interpolate or Extrapolate, the next tick's plan when it starts within a frame
    /// started at `now` (the frames' recent cost on this thread), so it runs beside the frame.
    fn tick_within(&mut self, now: Instant) -> Option<jit::Plan> {
        if self.session.is_none() || self.ended() || self.hold.holds(now) {
            return None;
        }
        let plan = self.plan_tick(now);
        (self.ticks_beside() && plan.start < now + self.frame_cpu.get()).then_some(plan)
    }

    /// Whether ticks run on their own thread beside the frames ([`App::tick_beside`]): with
    /// Interpolate or Extrapolate, unless the ticks keep the fixed timer. Its ticks start at their
    /// due times whatever the frames do, so every frame due while one runs waits for it either
    /// way, and a tick beside a frame runs slower for the processor they share (on the worker,
    /// 2026-11-28, the tick 1.1 to 1.4 ms on Fountain of Dreams): the tick runs on this thread
    /// there, before the frames that show it, as it did before.
    fn ticks_beside(&self) -> bool {
        self.mode.paced() && self.policy != Some(jit::Policy::Timer)
    }

    /// Draws the paced frame due at `now` ([`App::draw_due`]) from the copy of what the latest
    /// tick left, and aligns the next.
    fn draw_now(&mut self, now: Instant) {
        let aligned = self
            .grid
            .filter(|_| self.policy == Some(jit::Policy::Aligned));
        let (Some(pacer), Some(due)) = (&mut self.pacer, self.paced.due()) else {
            return;
        };
        let target = pacer.target();
        let t = pacer.start(now, due);
        let paced = std::mem::take(&mut self.paced);
        let rest = std::mem::take(&mut self.scene_rest);
        // None after a tick that drew nothing, or through a scene's load: the refresh shows the
        // image shown before.
        let drawn = if self.hold.holds(now) {
            None
        } else {
            let draw_mode = paced.mode().unwrap_or(self.effective_mode);
            paced
                .draws(draw_mode, t)
                .and_then(|(draws, blend)| match paced.shown() {
                    Some(shown) => {
                        Some(self.draw_frame_of(&rest.with(shown), draws, now, Some(blend)))
                    }
                    // No tick beside the frames: the session as the latest tick left it.
                    None => {
                        let s = self.session.take()?;
                        let drawn = self.draw_frame_of(&Scene::of(&s), draws, now, Some(blend));
                        self.session = Some(s);
                        Some(drawn)
                    }
                })
        };
        self.paced = paced;
        self.scene_rest = rest;
        if drawn.is_some() {
            let cpu = now.elapsed();
            self.stats.frame(cpu);
            self.frame_cpu.add(cpu);
        }
        if let Some((mut times, shown)) = drawn.flatten() {
            if let Some(p) = &mut self.pacer {
                p.presented(now, times.acquire, shown.acquired, shown.presented);
            }
            times.target = target.map(|t| t.saturating_duration_since(now));
            let id = self.watch(&shown, now, target, true);
            if let Some(mut p) = self.pending.take() {
                // Timed from the tick's start, so the row measures from its controller read.
                let since =
                    p.at.map_or(Duration::ZERO, |at| now.saturating_duration_since(at));
                times.rendered += since;
                times.presented += since;
                times.target = times.target.map(|t| t + since);
                p.frame = Some(times);
                self.queue_row(Some(id), p);
            }
        }
        let lead = self.frame_lead.get();
        if let Some(pacer) = &mut self.pacer {
            pacer.align(Instant::now(), aligned, lead);
        }
    }

    /// The display's refresh period and whether frames wait for a refresh, for the pacer; the
    /// monitor's rate is kept for the refresh times.
    fn display_refresh(&mut self) -> (Duration, bool) {
        let Some(s) = &self.shown else {
            return (pacing::refresh_period(None), false);
        };
        self.monitor_hz = match self.args.refresh {
            Some(hz) => Some((hz * 1000.0).round() as u32),
            None => s
                .window
                .current_monitor()
                .and_then(|m| m.refresh_rate_millihertz()),
        };
        (
            pacing::refresh_period(self.monitor_hz),
            s.present_mode() == wgpu::PresentMode::Fifo,
        )
    }

    /// Starts Melee's clock at the next tick, now, with the timing and margin chosen; a long
    /// tick's wait still to run (the settings panel opened and closed during a scene's load)
    /// is kept, as its sound plays on.
    fn start_clock(&mut self) {
        self.display_refresh();
        self.jit = jit::Scheduler::new(
            self.tick_length(),
            self.margin,
            self.jit.due().max(Instant::now()),
        );
        self.frame_lead = jit::Lead::new(self.margin, self.jit.tick() / 2);
        self.on_screen = jit::OnScreen::default();
        self.policy = None;
        self.inflight.clear();
    }

    /// Starts drawing frames as `mode` says, from the next tick.
    fn start_pacing(&mut self, mode: pacing::Mode) {
        self.mode = mode;
        self.effective_mode = self
            .session
            .as_ref()
            .map_or(mode, |s| mode.for_scene(s.run.is_match_scene()));
        self.paced.clear();
        self.pending = None;
        self.prediction_failed = false;
        let (refresh, fifo) = self.display_refresh();
        self.pacer = mode.paced().then(|| {
            eprintln!(
                "high refresh: {}, display at {:.2} Hz",
                mode.key(),
                1.0 / refresh.as_secs_f64()
            );
            pacing::Pacer::new(self.jit.tick(), refresh, fifo, Instant::now())
        });
    }

    /// The display may have changed its rate (another monitor, fullscreen).
    fn update_refresh(&mut self) {
        let (refresh, fifo) = self.display_refresh();
        if let Some(p) = &mut self.pacer {
            if p.refresh() != refresh {
                eprintln!("display at {:.2} Hz", 1.0 / refresh.as_secs_f64());
            }
            p.set_refresh(refresh, fifo);
        }
    }

    /// Draws and presents a frame, between two ticks with a blend: when its stages finished,
    /// from `start` (its tick's start, or the frame's), and how it was presented.
    fn draw_frame(
        &mut self,
        draws: &[melee_sim::hsd::display::Draw],
        start: Instant,
        blend: Option<Blend<'_>>,
    ) -> Option<(latency::FrameTimes, present::Presented)> {
        let session = self.session.take().expect("a match");
        let drawn = self.draw_frame_of(&Scene::of(&session), draws, start, blend);
        self.session = Some(session);
        drawn
    }

    /// The internal resolution as the window's size asks unless the settings or `--scale` fixed
    /// it, and the EFB's width as the aspect asks: the renderer's EFB is made again at a new
    /// one, in place.
    fn follow_scale(&mut self) {
        let scale = scale_for(self.args.scale, self.window_size, self.aspect);
        let width = self.aspect.efb_width(scale);
        if (scale, width) != (self.scale, self.efb_width) {
            eprintln!("internal resolution: {scale}x ({width}x{})", 480 * scale);
            self.scale = scale;
            self.efb_width = width;
            if let Some(g) = &mut self.renderer {
                g.resize_efb(scale, width);
            }
        }
    }

    /// Draws the paused frame again with the display settings as they are now ([`display`]):
    /// the latest tick's draws on the state it left, as they are (Off's frame; with high
    /// refresh, the tick unblended), kept for the panel to show over. False when there's none
    /// to draw (no tick drew since the session started or came back, a scene's load holds the
    /// screen, Melee stopped): the frame shown stays, under the present's settings. The frame
    /// builder and the renderer draw it as they draw any frame, as high refresh draws a tick
    /// several times; the state is only read (`display_tests`).
    fn draw_still(&mut self) -> bool {
        if self.renderer.is_none() || self.ended() || self.hold.holds(Instant::now()) {
            return false;
        }
        let Some(session) = self.session.take() else {
            return false;
        };
        let paced = std::mem::take(&mut self.paced);
        let still = self.still.take();
        let draw_mode = paced.mode().unwrap_or(self.effective_mode);
        let draws = (self.mode.paced())
            .then(|| paced.draws(draw_mode, 1.0).map(|(d, _)| d))
            .flatten()
            .or_else(|| still.as_ref().map(|f| f.draws.as_slice()));
        let image = match draws.filter(|d| !d.is_empty()) {
            Some(draws) => {
                self.follow_scale();
                let m = Scene::of(&session);
                (self.renderer.as_mut())
                    .and_then(|g| g.draw(&mut self.frames, m.game, m.data, draws, None).pop())
            }
            None => None,
        };
        self.session = Some(session);
        self.paced = paced;
        self.still = still;
        let drawn = image.is_some();
        if image.is_some() {
            self.last_image = image;
        }
        drawn
    }

    /// Saves a bug capture of a freshly drawn frame into `dir` and records brief feedback.
    #[allow(clippy::too_many_arguments)]
    fn save_capture(
        &mut self,
        dir: &std::path::Path,
        tex: &wgpu::Texture,
        m: &Scene<'_>,
        draws: &[melee_sim::hsd::display::Draw],
        blend: Option<Blend<'_>>,
        before: capture::Regs,
        after: capture::Regs,
        fifo: &[u8],
    ) -> bool {
        let about = capture::About {
            mode: self.effective_mode.key(),
            tick: self.ticks,
            scale: self.scale,
            msaa: self.msaa,
            aspect: self.aspect,
            widescreen: self.frames.hsd.widescreen,
            cosmetic: (
                self.frames.hsd.no_screen_shake,
                self.frames.hsd.pal_stock_icons,
            ),
            corner_copies: (
                self.frames.hsd.fod_reflection_ratio,
                self.frames.hsd.stadium_screen_ratio,
            ),
            notes: format!("{:?}", self.frames.hsd.notes),
        };
        let live = capture::Live {
            before,
            after,
            fifo,
            space: &self.frames.space,
            hsd: format!("{:?}", self.frames.hsd.state),
        };
        match capture::save(
            dir, &self.gpu, tex, m.game, m.data, m.dol, draws, blend, &about, &live,
        ) {
            Ok(()) => {
                eprintln!("captured to {}", dir.display());
                let name = dir
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let note = if name.is_empty() {
                    "Captured frame for bug report".to_owned()
                } else {
                    format!("Captured frame ({name})")
                };
                self.capture_note = Some((note, Instant::now()));
                true
            }
            Err(e) => {
                eprintln!("the capture failed: {e}");
                self.capture_note = Some((format!("Capture failed: {e}"), Instant::now()));
                false
            }
        }
    }

    /// Captures the paused frame immediately if a capture is pending (`self.capture_next`) and
    /// paused draws are available (e.g. F12 pressed while paused/paneled, or flushing before
    /// `report_bug()`). Returns true when a capture was written.
    fn capture_still(&mut self) -> bool {
        if self.capture_next.is_none()
            || self.renderer.is_none()
            || self.ended()
            || self.hold.holds(Instant::now())
        {
            return false;
        }
        let Some(session) = self.session.take() else {
            return false;
        };
        let paced = std::mem::take(&mut self.paced);
        let still = self.still.take();
        let draw_mode = paced.mode().unwrap_or(self.effective_mode);
        let draws = (self.mode.paced())
            .then(|| paced.draws(draw_mode, 1.0).map(|(d, _)| d))
            .flatten()
            .or_else(|| still.as_ref().map(|f| f.draws.as_slice()));
        let mut saved = false;
        if let Some(draws) = draws.filter(|d| !d.is_empty()) {
            self.follow_scale();
            let m = Scene::of(&session);
            if let Some(gpu) = self.renderer.as_mut() {
                let before = capture::Regs::of(&gpu.state);
                let fifo = self.frames.frame_blended(m.game, m.data, draws, None);
                let images = gpu.run(&self.frames.space, m.data, &fifo, None);
                let after = capture::Regs::of(&gpu.state);
                if let Some(tex) = images.last().and_then(|f| f.texture.as_ref())
                    && let Some(dir) = self.capture_next.take()
                {
                    saved = self.save_capture(&dir, tex, &m, draws, None, before, after, &fifo);
                }
            }
        }
        self.session = Some(session);
        self.paced = paced;
        self.still = still;
        saved
    }

    /// [`App::draw_frame`] of `m`: the session's state, or the paced frames' copy of it while
    /// the session is the next tick's.
    fn draw_frame_of(
        &mut self,
        m: &Scene<'_>,
        draws: &[melee_sim::hsd::display::Draw],
        start: Instant,
        blend: Option<Blend<'_>>,
    ) -> Option<(latency::FrameTimes, present::Presented)> {
        let entered = Instant::now();
        self.follow_scale();
        let last = self.frames.hsd.perf_host.take();
        self.frames.hsd.perf_host = Some(self.host_times.host(last));
        let gpu = self.renderer.get_or_insert_with(|| {
            gpu_for(
                pipelines::renderer(&self.gpu, self.scale, self.msaa, self.aspect),
                self.one_thread,
                self.fast,
            )
        });
        let before = self
            .capture_next
            .is_some()
            .then(|| capture::Regs::of(&gpu.state));
        // A capture keeps the frame's stream whole; otherwise the fast renderer runs it as
        // it's built (`Gpu::draw`).
        let (images, fifo) = if before.is_some() {
            let fifo = self.frames.frame_blended(m.game, m.data, draws, blend);
            (gpu.run(&self.frames.space, m.data, &fifo, None), fifo)
        } else {
            let images = gpu.draw(&mut self.frames, m.game, m.data, draws, blend);
            (images, Vec::new())
        };
        let after = before.as_ref().map(|_| capture::Regs::of(&gpu.state));
        if let (Some(before), Some(after), Some(tex)) = (
            before,
            after,
            images.last().and_then(|f| f.texture.as_ref()),
        ) && let Some(dir) = self.capture_next.take()
        {
            self.save_capture(&dir, tex, m, draws, blend, before, after, &fifo);
        }
        let rendered = start.elapsed();
        let built = Instant::now();
        let (shown, frame) = (self.shown.as_mut()?, images.into_iter().last()?);
        let text = self.overlay.is_some().then(|| {
            self.live.text(
                &format!("{:?}", shown.present_mode()),
                self.delay.frames(),
                &display_text(self.grid, self.monitor_hz, &self.vrr),
            )
        });
        // The menus' gate note, for three seconds after a refusal, or an F12 capture's note.
        let note = (m.refused)
            .filter(|(_, at)| at.elapsed() < gates::NOTE)
            .map(|(g, _)| gates::note_text(g))
            .or_else(|| {
                self.capture_note
                    .as_ref()
                    .filter(|(_, at)| at.elapsed() < gates::NOTE)
                    .map(|(t, _)| t.clone())
            });
        // The line under Melee's Options list: Z there opens the settings ([`hooks`]).
        let options = note.is_none()
            && self.front.is_some()
            && self.replay.is_none()
            && m.console
            && hooks::place(m.game) == hooks::Place::Options;
        if (note.is_some() || options) && self.note_painter.is_none() {
            let mut p = ui::Painter::new(&self.gpu, shown.format());
            p.clear = false;
            self.note_painter = Some(p);
        }
        let (gpu, overlay, note_painter) = (&self.gpu, &mut self.overlay, &mut self.note_painter);
        let probe = self.probe.as_mut().map(|p| {
            p.frame(self.ticks);
            (p, shown.format())
        });
        let aspect = self.aspect;
        let meta = flicker::Meta {
            tick: self.ticks,
            t: blend.map(|b| b.t),
            draws: draws.len(),
        };
        let scan = self.scan.as_mut().map(|s| (s, meta));
        let paneled = self.front.as_ref().is_some_and(|f| f.panel.open);
        // The replay viewer's bar, while it shows (never with `--hide-seekbar`).
        let bar = (self.viewer.as_ref())
            .filter(|v| v.bar_shows(Instant::now()) && !self.args.hide_seekbar)
            .map(|v| v.bar_text(self.ticks));
        if bar.is_some() && self.bar_painter.is_none() {
            let mut p = ui::Painter::new(&self.gpu, shown.format());
            p.clear = false;
            self.bar_painter = Some(p);
        }
        let bar_painter = &mut self.bar_painter;
        if self.unshown || paneled {
            // Kept to draw the panel over, or drawn only for what later frames show of it.
            self.last_image = Some(frame);
            return None;
        }
        let mut drawn_bar = None;
        let presented = shown.present(gpu, &frame, scan, |view, w, h| {
            if let (Some(p), Some(text)) = (overlay, text) {
                latency::overlay(p, gpu, &text, view, w, h);
            }
            if let (Some(p), Some(b)) = (bar_painter, &bar) {
                drawn_bar = Some(viewer::bar(p, gpu, b, view, w, h));
            }
            match (note_painter, note) {
                (Some(p), Some(text)) => front::note(p, gpu, &text, view, w, h),
                (Some(p), None) if options => front::options_line(p, gpu, aspect, view, w, h),
                _ => {}
            }
            // Last, over everything.
            if let Some((p, format)) = probe {
                p.draw(&gpu.device, &gpu.queue, view, format, w, h);
            }
        });
        self.cursor.set_bar_rect(drawn_bar);
        if self.last_image.is_none()
            && !FIRST_FRAME.swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            progress::mark("the first frame shown");
        }
        // Kept to draw the settings panel over.
        self.last_image = Some(frame);
        if let Some(s) = &mut self.scan
            && let Some(dir) = s.collect(gpu, self.effective_mode.key()).pop()
        {
            self.capture_next = Some(dir.join("after"));
        }
        let presented = presented?;
        if let Some(p) = &mut self.probe {
            p.presented(presented.presented, presented.number);
        }
        self.host_times.frame(
            built - entered,
            presented.presented.saturating_duration_since(start),
            presented.presented,
        );
        self.live.frame(presented.presented);
        self.measure(
            presented.presented,
            latency::CpuTimes {
                build: built - entered,
                acquire: presented.acquire,
                present: presented.presented - presented.acquired,
            },
        );
        Some((
            latency::FrameTimes {
                rendered,
                acquire: presented.acquire,
                presented: presented.presented.saturating_duration_since(start),
                ..Default::default()
            },
            presented,
        ))
    }

    /// Follows the session into and out of a live match of the Slippi ruleset, after a tick:
    /// the match draws with a frame builder and renderer of its own, made fresh, the menus' set
    /// aside meanwhile and taken back at the handback, made again or resized for what the
    /// settings changed meanwhile ([`handoff`]). The paced frames start again from the tick, as
    /// after a load, and the session's game takes the frames' cosmetic toggles.
    fn follow_live(&mut self) {
        let Some(s) = &self.session else { return };
        let live = s.in_live_match();
        if live == self.handoff.live() {
            return;
        }
        let shape = handoff::Shape {
            scale: self.scale,
            efb_width: self.efb_width,
            msaa: self.msaa,
            fast: self.fast,
        };
        let (gpu, aspect, one_thread, dol) = (&self.gpu, self.aspect, self.one_thread, &s.dol);
        let args = &self.args;
        let moved = self
            .handoff
            .follow(live, &mut self.frames, &mut self.renderer, shape, || {
                let mut frames = Frames::new();
                frames.space.load_dol(dol);
                frames.hsd.widescreen = aspect.widescreen();
                cosmetic_frames(&mut frames, args);
                let r = pipelines::renderer(gpu, shape.scale, shape.msaa, aspect);
                (frames, Some(gpu_for(r, one_thread, shape.fast)))
            });
        if live
            && matches!(moved, handoff::Moved::Off | handoff::Moved::Stayed)
            && let (Some(r), Some(s)) = (&mut self.renderer, &self.session)
        {
            prepare_match(r, &self.frames, s);
        }
        if let handoff::Moved::Back {
            shape: was,
            renderer,
        } = moved
        {
            if let Some(g) = renderer {
                self.specialized = pipelines::save(&g.into_renderer());
            }
            // The menus' frame builder takes the aspect and the cosmetic codes changed meanwhile.
            self.frames.hsd.widescreen = self.aspect.widescreen();
            cosmetic_frames(&mut self.frames, &self.args);
            if (was.msaa, was.fast) != (self.msaa, self.fast) {
                let r = pipelines::renderer(&self.gpu, self.scale, self.msaa, self.aspect);
                self.renew(r, self.fast);
            } else if (was.scale, was.efb_width) != (self.scale, self.efb_width)
                && let Some(g) = &mut self.renderer
            {
                g.resize_efb(self.scale, self.efb_width);
            }
        }
        self.paced.clear();
        if let Some(p) = self.pending.take() {
            self.queue_row(None, p);
        }
        let aspect = self.aspect;
        if let Some(s) = &mut self.session {
            s.set_aspect(aspect);
        }
    }

    /// Camera Mode's snapshot (`snap_write::give_frame`): its pixels are what a console's
    /// renderer leaves in the buffer, so they're drawn as the console draws, whatever the
    /// player shows: while a Camera Mode match runs, each tick's frame is drawn again by a
    /// renderer of its own at the console's 640 by 480 (scale 1, no MSAA, unwidened, as the
    /// frames checks draw), never presented; a frame that copies the snapshot
    /// (`Draw::SnapCopy`) while the game waits for one has that copy read back to memory and
    /// handed to the game. Nothing of the player's settings reaches the snapshot.
    fn give_snapshot(&mut self, draws: &[melee_sim::hsd::display::Draw]) {
        if let Some(s) = &self.session {
            self.snap.gives = true;
            if let Some(pixels) = give_snapshot(&mut self.console_view, &self.gpu, s, draws) {
                self.snap.frame = Some(pixels);
            }
        }
    }

    /// A frame presented `at` with its CPU times, and the GPU times read back since the last:
    /// for the overlay and the perf report.
    fn measure(&mut self, at: Instant, cpu: latency::CpuTimes) {
        self.live.cpu(at, cpu);
        let gpu = self.gpu.gpu_times();
        for f in &gpu {
            self.live.gpu(at, *f);
        }
        if let Some(p) = &mut self.perf {
            p.ticks(self.ticks);
            p.frame(at, cpu);
            for f in gpu {
                p.gpu(f);
            }
        }
    }

    /// The run's settings, for the perf report.
    fn perf_config(&self) -> String {
        let window = self.shown.as_ref().map_or("no window".to_owned(), |s| {
            let size = s.window.inner_size();
            format!(
                "{}x{}{}, {:?}",
                size.width,
                size.height,
                if s.fullscreen() { " fullscreen" } else { "" },
                s.present_mode()
            )
        });
        let what = match &self.args.replay {
            Some(r) => format!("replay {r}"),
            None => {
                let names: Vec<&str> = self
                    .args
                    .players
                    .iter()
                    .filter_map(|&(c, _)| roster::character_by_kind(c).map(|c| c.keys[0]))
                    .collect();
                let stage = roster::stage_by_kind(self.args.stage).map_or("?", |s| s.keys[0]);
                format!(
                    "{} on {stage}, seed {}",
                    names.join(" vs "),
                    self.args
                        .seed
                        .map_or("from the clock".to_owned(), |s| s.to_string())
                )
            }
        };
        format!(
            "{what}; {} ticks; window {window}; internal {}x (EFB {}x{}), MSAA {}; high refresh {}, display {:.2} Hz; {}",
            self.ticks,
            self.scale,
            self.efb_width,
            528 * self.scale,
            self.msaa,
            self.mode.key(),
            self.monitor_hz.map_or(60.0, |m| f64::from(m) / 1000.0),
            present::describe(&self.gpu.adapter)
        )
    }

    /// Saves the renderer's pipelines and lets it go, with the match.
    fn drop_renderer(&mut self) {
        if let Some(g) = self.renderer.take() {
            self.specialized = pipelines::save(&g.into_renderer());
        }
    }

    /// Saves the pipelines of the menus' renderer set aside while a live match draws, if one
    /// is, and lets it go (its threads joined, `melee_gpu::Threaded`'s drop).
    fn drop_handoff(&mut self) {
        save_menus(std::mem::take(&mut self.handoff));
    }

    /// The window's new size: the surface follows it at once, and the internal resolution at
    /// the next frame.
    fn resized(&mut self, w: u32, h: u32) {
        if let Some(s) = &mut self.shown {
            s.resize(&self.gpu, w, h);
        }
        if w > 0 && h > 0 {
            self.window_size = (w, h);
        }
    }

    /// Shows the latency overlay, or hides it.
    fn toggle_overlay(&mut self) {
        self.overlay = match (self.overlay.take(), &self.shown) {
            (None, Some(s)) => {
                let mut p = ui::Painter::new(&self.gpu, s.format());
                p.clear = false;
                Some(p)
            }
            _ => None,
        };
    }

    fn toggle_fullscreen(&mut self) {
        if let Some(s) = &mut self.shown {
            s.set_fullscreen(!s.fullscreen());
            if let Some(f) = &mut self.front {
                f.panel.settings.fullscreen = s.fullscreen();
                f.panel.settings.keep();
                s.window.request_redraw();
            }
        }
    }

    /// Shows frames at `aspect` from the next frame on.
    fn set_aspect(&mut self, aspect: present::Aspect) {
        self.aspect = aspect;
        self.frames.hsd.widescreen = aspect.widescreen();
        if let Some(s) = &mut self.session {
            s.set_aspect(aspect);
        }
        present::set_aspect(aspect.shown);
    }

    /// Powers the console on in the background (its disc files read, the boot run), the
    /// window black meanwhile, as a console's is, with a meter when that's slow.
    fn power_on(&mut self) {
        let args = power_on_args(&self.args, self.front.as_ref().map(|f| &f.panel.settings));
        let ruleset = args.ruleset;
        // The session's recording is known once the power-on made it.
        self.session_rec = None;
        self.boot_started = Instant::now();
        self.booting = Some(boot(args));
        self.make_next_renderer(ruleset);
    }

    /// The renderer for the console powering on under `ruleset`, made now: on a first run its
    /// own pipelines take seconds to make, and the boot takes a few. Its lists, but for
    /// `ruleset`'s first frames', wait for the console.
    fn make_next_renderer(&mut self, ruleset: Ruleset) {
        let step = Instant::now();
        let made = (self.scale, self.msaa, self.aspect);
        let (r, held) = pipelines::booting(&self.gpu, made.0, made.1, made.2, ruleset);
        self.next_renderer = Some((r, made, held));
        progress::took("the renderer made", step);
    }

    /// Takes up the console the power-on made.
    fn powered_on(&mut self, session: Session) {
        // A replay's match isn't recorded: the recording stays Melee's, set aside.
        if let Some(p) = &session.console {
            self.session_rec = p.rec_path.clone();
        }
        self.frames = Frames::new();
        self.frames.space.load_dol(&session.dol);
        // Slippi's cosmetic codes, to the new frame builder.
        cosmetic_frames(&mut self.frames, &self.args);
        self.drop_handoff();
        self.still = None;
        self.meter = None;
        self.session = Some(session);
        let aspect = self.aspect;
        self.set_aspect(aspect);
        let wanted = (self.scale, self.msaa, aspect);
        // Its lists go on from here (the hold is dropped with the tuple).
        let renderer = match self.next_renderer.take() {
            Some((r, made, _)) if made == wanted => r,
            _ => {
                let step = Instant::now();
                let r = pipelines::renderer(&self.gpu, self.scale, self.msaa, aspect);
                progress::took("the renderer made", step);
                r
            }
        };
        self.renderer = Some(gpu_for(renderer, self.one_thread, self.fast));
        // What the controllers did meanwhile doesn't reach the game.
        let pads = self.inputs.read();
        self.viewer = self.session.as_ref().and_then(|s| self.viewer_of(s));
        self.viewer_pads.reset(&pads);
        self.start_script();
        self.ticks = 0;
        self.stats = Stats::default();
        self.start_clock();
        let mode = if self.front.is_some() {
            self.mode
        } else {
            self.args.high_refresh
        };
        self.start_pacing(mode);
        self.sync_cursor(Instant::now());
    }

    /// Powers the console off: the session ends (its recordings saved), its renderer goes.
    fn power_off(&mut self) {
        self.finish_loading();
        if let Some(h) = self.booting.take() {
            let _ = h.join();
        }
        self.next_renderer = None;
        self.drop_viewer();
        self.paced.clear();
        self.hold = jit::Hold::default();
        self.session = None;
        self.drop_renderer();
        self.drop_handoff();
        self.console_view = None;
        self.last_image = None;
        self.still = None;
        self.sync_cursor(Instant::now());
    }

    /// Opens the settings panel over the game, which pauses.
    fn open_panel(&mut self) {
        self.finish_loading();
        let Some(f) = &mut self.front else { return };
        f.panel.open = true;
        f.panel.look_at_save();
        f.panel.look_at_devices();
        f.panel.recordings.refresh();
        // Every key goes up: none stays held into the game when it resumes.
        self.inputs.keyboard = Default::default();
        // End any active replay rewind: its release event won't reach the viewer once paneled.
        self.cancel_rewind();
        // What the controllers hold as it opens (the Z that opened it) does nothing in it.
        self.pad_nav.reset(&self.inputs.read());
        if let Some(s) = &self.shown {
            s.window.request_redraw();
        }
        self.sync_cursor(Instant::now());
    }

    /// Closes the panel: its settings kept and applied, and the game resumes on Melee's clock
    /// from now.
    fn close_panel(&mut self) {
        let Some(f) = &mut self.front else { return };
        f.panel.open = false;
        f.panel.message = None;
        f.panel.controllers.stop();
        let s = f.panel.settings.clone();
        s.keep();
        self.apply(&s);
        // The next tick draws as the settings are.
        self.redraw = false;
        // A controller that worked the panel hands the game nothing it still holds (read on
        // the ports the settings just applied give it).
        let pads = self.inputs.read();
        if let Some(p) = self.session.as_mut().and_then(|s| s.console.as_mut()) {
            p.hooks.after_panel(&pads, self.pad_nav.drove);
        }
        self.viewer_pads.reset(&pads);
        self.start_clock();
        self.start_pacing(self.pacing_mode());
        if self.viewer.as_ref().is_some_and(|v| !v.plays()) {
            // A paused replay shows its frame again, with the bar.
            self.show_still();
        }
        if self.hold.holds(Instant::now()) {
            // Through a scene's load the frame held shows again, not the panel over it.
            self.show_again();
        }
        self.sync_cursor(Instant::now());
    }

    /// A controller asked for the settings ([`hooks`]) in Melee from power-on.
    fn panel_asked(&self) -> bool {
        self.front.as_ref().is_some_and(|f| !f.panel.open)
            && self.replay.is_none()
            && (self.session.as_ref())
                .and_then(|s| s.console.as_ref())
                .is_some_and(|p| p.hooks.asked)
    }

    /// The controllers read while the panel shows: their moves to it, and what it then does.
    fn poll_pads(&mut self, event_loop: &ActiveEventLoop) {
        // While Rebind… waits for an input, a controller's press is its binding, not a move.
        let capturing =
            (self.front.as_ref()).is_some_and(|f| f.panel.controllers.capturing().is_some());
        let inputs = &mut self.inputs;
        let navs = self
            .pad_nav
            .poll(capturing, || inputs.read(), Instant::now());
        let (Some(f), Some(shown)) = (&mut self.front, &self.shown) else {
            return;
        };
        let halted = f.panel.halted;
        let Some(w) = &mut f.window else { return };
        if let Some(a) = w.pad(shown, &navs, halted) {
            self.act(a, event_loop);
        }
    }

    /// The settings to the frames, the latency and the recordings: everything, as the panel
    /// closes (the display settings again, applied as they changed while it showed).
    fn apply(&mut self, s: &front::Settings) {
        self.inputs.set_config(s.controllers.clone());
        self.displayed = None;
        self.apply_display(display::Display::of(s, present::opengl()), true);
        self.delay = melee_input::Delay::new(s.added_delay);
        self.timing = s.tick_timing;
        self.margin = Duration::from_secs_f64(f64::from(s.jit_margin) / 1000.0);
        self.mode = s.high_refresh;
        self.effective_mode = self.session.as_ref().map_or(s.high_refresh, |sess| {
            s.high_refresh.for_scene(sess.run.is_match_scene())
        });
        self.hide_cursor = s.hide_cursor;
        self.args.record = s.record;
        self.args.replays = Some(s.replays.clone()).filter(|d| !d.is_empty());
        self.args.compress_replays = s.compress_replays;
        let replays = s.record.then(|| self.args.replays.clone());
        if let Some(p) = self.session.as_mut().and_then(|s| s.console.as_mut()) {
            p.replays = replays;
            p.compress_replays = s.compress_replays;
        }
        // The sound's device and volume, taken at once (the device opened again if need be).
        sound::set_output(s.output());
        sound::set_volume(s.volume);
        sound::set_music(s.music);
        sound::set_early(s.early_sfx);
        if let Some(snd) = self.session.as_ref().and_then(|s| s.sound.as_ref()) {
            snd.configure();
        }
    }

    /// The display settings `new` to the frames, the renderer and the window, as far as they
    /// changed since they were last applied ([`display`]); a change the paused frame shows has
    /// it drawn again ([`App::redraw`]). A change of Antialiasing or the renderer makes a
    /// renderer anew on a thread of its own while the old one draws ([`App::follow_kind`]); with
    /// `finish` (the panel closing) it's waited for.
    fn apply_display(&mut self, new: display::Display, finish: bool) {
        let change = display::Change::between(self.displayed.as_ref(), &new);
        if change.texture_filtering || change.filters {
            // Before the scale, which Supersampling multiplies.
            present::set_filters(new.anisotropy, new.filters.clone());
        }
        if change.aspect {
            self.set_aspect(new.aspect);
        }
        if change.cosmetic {
            self.args.no_screen_shake = new.no_screen_shake;
            self.args.pal_stock_icons = new.pal_stock_icons;
            self.args.fod_reflection_ratio = new.fod_reflection_ratio;
            self.args.stadium_screen_ratio = new.stadium_screen_ratio;
            cosmetic_frames(&mut self.frames, &self.args);
        }
        self.args.scale = new.scale;
        if change.efb {
            self.follow_scale();
        }
        if let Some(sh) = &mut self.shown {
            if change.present {
                sh.set_present(&self.gpu, new.present);
            }
            if sh.fullscreen() != new.fullscreen {
                sh.set_fullscreen(new.fullscreen);
            }
        }
        self.redraw |= change.redraws();
        self.displayed = Some(new);
        self.follow_kind(finish);
    }

    /// The renderer as Antialiasing and the renderer ask: one made anew on a thread of its own
    /// when they changed (the paused frame drawn again once it's in), one change at a time
    /// ([`display::Rebuild`]); with `finish` (the panel closing) the one being made is waited
    /// for, and one still to make is made here.
    fn follow_kind(&mut self, finish: bool) {
        let made = if finish {
            self.rebuild.finish()
        } else {
            self.rebuild.take_done()
        };
        if let Some((kind, (r, scale, width))) = made {
            if self.renderer.is_some() {
                self.renew(r, kind.fast);
                if (scale, width) != (self.scale, self.efb_width)
                    && let Some(g) = &mut self.renderer
                {
                    g.resize_efb(self.scale, self.efb_width);
                }
                self.redraw = true;
            } else {
                // The session went meanwhile: the next renderer is made as the settings say.
                self.specialized = pipelines::save(&r);
            }
            (self.msaa, self.fast) = (kind.msaa, kind.fast);
        }
        let Some(want) = self.displayed.as_ref().map(|d| d.kind) else {
            return;
        };
        let have = display::Kind::on(self.msaa, self.fast, present::opengl());
        if have == want || self.rebuild.busy() {
            return;
        }
        if self.renderer.is_none() {
            // Made as asked when it's next needed.
            (self.msaa, self.fast) = (want.msaa, want.fast);
            return;
        }
        let (scale, aspect) = (self.scale, self.aspect);
        if finish {
            let r = pipelines::renderer(&self.gpu, scale, want.msaa, aspect);
            self.renew(r, want.fast);
            (self.msaa, self.fast) = (want.msaa, want.fast);
            return;
        }
        let maker = self.gpu.maker();
        self.rebuild.want(have, want, move |k| {
            let step = Instant::now();
            let r = pipelines::warmed(maker.renderer(scale, k.msaa, aspect));
            progress::took("the renderer made anew", step);
            (r, scale, aspect.efb_width(scale))
        });
    }

    /// The renderer made anew as `r` (the fast one when `fast`), in place of the one drawing
    /// ([`renew`]).
    fn renew(&mut self, r: melee_gpu::Renderer, fast: bool) {
        let (g, said) = renew(self.renderer.take(), r, self.one_thread, fast);
        self.renderer = Some(g);
        if said.is_some() {
            self.specialized = said;
        }
    }

    /// Melee stopped, or couldn't start: the panel shows why, and it can be restarted. A stop
    /// (the simulation stopping by name) shows as one, with Report a bug.
    fn halted(&mut self, why: String, stop: Option<report::Stop>) {
        if let Some(f) = &mut self.front {
            match &stop {
                Some(s) => {
                    f.panel.stop = Some(s.why.clone());
                    f.panel.message = None;
                }
                None => f.panel.message = Some(why),
            }
            f.panel.message_ok = false;
            f.panel.halted = true;
        }
        if stop.is_some() {
            self.last_stop = stop;
        }
        self.open_panel();
    }

    /// The GPU device was lost (a driver reset): nothing can be drawn any more, the panel
    /// included, so the player stops as a quit does, its sessions' recordings saved, and says
    /// why once the window is gone ([`run`]). Making the device and everything on it anew
    /// would keep it going, but everything that draws holds the device.
    fn gpu_lost(&mut self, event_loop: &ActiveEventLoop) {
        self.gpu_lost = true;
        self.quit = true;
        event_loop.exit();
    }

    /// Report a bug: the zip saved in the settings folder and shown; what the panel says, and
    /// whether it went well.
    fn report_bug(&mut self) -> (String, bool) {
        // Flush any pending F12 capture (e.g. pressed while paused or right before opening the
        // panel) so it is included in the zip.
        if self.capture_next.is_some() {
            self.capture_still();
        }
        // The session's recording as it stands (Melee's, set aside while a replay plays),
        // written out first.
        let aside = self.aside.as_mut().map(|a| &mut a.session);
        for s in self.session.iter_mut().chain(aside) {
            if let Some(rec) = s.console.as_mut().and_then(|p| p.rec.as_mut()) {
                rec.flush();
            }
        }
        let r = report::Report {
            stop: self.last_stop.as_ref(),
            session: self.session_rec.as_deref(),
            started: self.started,
            now: recording::local_now(),
        };
        match report::gather(&r) {
            Ok((path, size)) => {
                eprintln!("saved the bug report {}", path.display());
                report::reveal(&path);
                let name = path.file_name().map_or_else(
                    || path.display().to_string(),
                    |n| n.to_string_lossy().into_owned(),
                );
                let said = text::Text::ReportSaved
                    .with(&[("file", &name), ("size", &report::size_text(size))]);
                (said, true)
            }
            Err(e) => (text::Text::ReportFailed.with(&[("error", &e)]), false),
        }
    }

    /// Draws the panel over the last frame, doing what it was asked.
    fn redraw_panel(&mut self, event_loop: &ActiveEventLoop) {
        let (Some(f), Some(shown)) = (&mut self.front, &mut self.shown) else {
            return;
        };
        let Some(w) = &mut f.window else { return };
        f.panel.busy = self.booting.is_some() || self.restoring.is_some();
        let now = Instant::now();
        w.set_wait(
            (self.restoring.as_ref())
                .and_then(|r| r.wait.view(now))
                .or_else(|| self.rebuild.view(now))
                .or_else(|| display::preset_meter(present::preset_loading_since(), now)),
        );
        f.panel.playing = self.replay.clone();
        f.panel.viewer = self.viewer.as_ref().map(|v| front::ViewerView {
            paused: v.paused,
            speed: v.speed,
            position: v.position(v.seek.map_or(self.ticks, |s| s.target)),
        });
        // Melee's ruleset (set aside while a replay plays); while it powers on, the setting's.
        let melee = match &self.aside {
            Some(a) => Some(&a.session),
            None => self.session.as_ref(),
        };
        f.panel.running = melee
            .and_then(Session::ruleset)
            .unwrap_or(f.panel.settings.ruleset);
        // The Controllers tab: the devices there are now, and what the one being rebound holds.
        if f.panel.tab == front::Tab::Controllers {
            let c = &mut f.panel.controllers;
            c.devices = self.inputs.look(&f.panel.settings.controllers);
            c.adapter.clone_from(&self.inputs.adapter);
            if let Some(d) = c
                .capturing()
                .filter(|d| **d != melee_input::DeviceId::Keyboard)
            {
                let held = self.inputs.active(&d.clone());
                c.offer(held);
            }
        }
        let action = w.redraw(&self.gpu, shown, &mut f.panel, self.last_image.as_ref());
        if w.take_cancel()
            && let Some(r) = &self.restoring
        {
            r.wait.cancel();
        }
        // The display settings as they are after this frame, applied at once, the paused frame
        // drawn again for the next to show ([`display`]).
        let display = display::Display::of(&f.panel.settings, present::opengl());
        self.apply_display(display, false);
        self.show_redrawn();
        if let Some(a) = action {
            self.act(a, event_loop);
        }
    }

    /// Draws the paused frame again when a display setting changed ([`App::draw_still`]),
    /// unless a renderer is being made anew (it's drawn once that's in), and has the panel show
    /// it.
    fn show_redrawn(&mut self) {
        if !self.redraw || self.rebuild.busy() {
            return;
        }
        self.redraw = false;
        if self.draw_still()
            && let Some(s) = &self.shown
        {
            s.window.request_redraw();
        }
    }

    /// What the panel asked for: resume, restart, quit, or a change to the save or the disc
    /// (each confirmed first, each restarting Melee).
    fn act(&mut self, action: front::Action, event_loop: &ActiveEventLoop) {
        use front::Action;
        // While an NKit image restores, the panel waits for it (its meter's Cancel stops it),
        // and only quitting goes ahead, stopping it.
        if self.restoring.is_some() && !matches!(action, Action::Quit) {
            return;
        }
        // While a power-on or replay load is in flight, refuse actions that would restart it.
        if self.booting.is_some()
            && matches!(
                action,
                Action::Restart | Action::ChangeDisc | Action::Import | Action::UnlockAll
            )
        {
            return;
        }
        match action {
            Action::Resume => self.close_panel(),
            Action::Quit => {
                self.quit = true;
                event_loop.exit();
            }
            Action::Restart => {
                if dialogs::confirm(text::Text::RestartQuestion.get(), text::Text::Restart.get()) {
                    self.restart(None);
                }
            }
            Action::ChangeDisc => match dialogs::change_disc() {
                Some(dialogs::Change::To(disc)) => self.change_disc(disc),
                Some(dialogs::Change::Restore(disc, r)) => {
                    self.restore(r, Restored::ChangeDisc(disc));
                }
                None => {}
            },
            Action::Import => {
                if dialogs::import() {
                    self.restart(None);
                }
            }
            Action::Export => {
                if let Some(f) = &mut self.front {
                    // Only its success says anything here (a failure is a message box).
                    f.panel.message = dialogs::export();
                    f.panel.message_ok = true;
                }
            }
            Action::UnlockAll => {
                if dialogs::unlock_all() {
                    self.restart(None);
                }
            }
            Action::ReportBug => {
                let (said, ok) = self.report_bug();
                if let Some(f) = &mut self.front {
                    f.panel.message = Some(said);
                    f.panel.message_ok = ok;
                }
            }
            Action::Play => {
                let chosen = (self.front.as_ref())
                    .and_then(|f| f.panel.recordings.chosen())
                    .map(std::path::Path::to_path_buf);
                if let Some(path) = chosen {
                    self.play_replay(path);
                }
            }
            Action::BackToMelee => self.end_replay(None),
            Action::Viewer(c) => {
                self.viewer_control(c);
                // Play goes on with the replay: the panel closes.
                if c == viewer::Control::Play {
                    self.close_panel();
                }
            }
            Action::ChooseFolder => {
                if let Some(f) = &mut self.front
                    && let Some(dir) =
                        dialogs::recordings_folder(&f.panel.settings.recordings_folder())
                {
                    f.panel.settings.recordings = dir.display().to_string();
                    f.panel.settings.keep();
                }
            }
            Action::ReplaysFolder => {
                if let Some(f) = &mut self.front {
                    f.panel.settings.recordings.clear();
                    f.panel.settings.keep();
                }
            }
            Action::ChoosePresetFolder => {
                if let Some(f) = &mut self.front
                    && let Some(dir) = dialogs::preset_folder(&f.panel.settings.preset_folder)
                {
                    let s = &mut f.panel.settings;
                    let dir = dir.display().to_string();
                    if dir != s.preset_folder {
                        s.preset_folder = dir;
                        s.preset.clear();
                    }
                    f.panel.look_at_presets();
                    f.panel.settings.keep();
                }
            }
        }
        if let Some(s) = &self.shown {
            s.window.request_redraw();
        }
    }

    /// Plays a replay from the Recordings tab: Melee is set aside as the panel left it (a
    /// replay playing already makes way), and the replay's match loads in the background, then
    /// plays from its start with the panel closed. Its end, or Back to Melee, brings Melee back
    /// ([`App::end_replay`]).
    fn play_replay(&mut self, path: std::path::PathBuf) {
        if self.booting.is_some() {
            return;
        }
        if self.replay.is_some() {
            self.drop_session();
        } else {
            self.set_aside();
        }
        let name = path.file_name().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        eprintln!("playing the replay {}", path.display());
        let mut args = self.args.clone();
        args.replay = Some(path.display().to_string());
        args.power_on = false;
        args.inputs = None;
        // Melee's output device plays the replay's sound (`sound::hand_over`) when Melee is set
        // aside with an active output; if Melee had halted (no `self.aside` or no output), the
        // replay opens its own output unless the player was launched muted.
        if self
            .aside
            .as_ref()
            .and_then(|a| a.session.sound.as_ref())
            .is_some_and(sound::Sound::has_output)
        {
            args.mute = true;
        }
        self.replay = Some(name);
        if let Some(f) = &mut self.front {
            f.panel.halted = false;
            f.panel.stop = None;
            f.panel.message = None;
        }
        self.boot_started = Instant::now();
        self.booting = Some(
            std::thread::Builder::new()
                .stack_size(GAME_STACK)
                .spawn(move || {
                    let _fp = ResetFpMode;
                    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        Session::start(&args)
                    })) {
                        Ok(r) => r.map_err(|e| (e, None)),
                        Err(p) => Err((panic_text(&p), report::take_last())),
                    }
                })
                .expect("the replay's thread"),
        );
    }

    /// The replay's match, loaded: it plays from its start, the panel closed.
    fn replay_loaded(&mut self, mut session: Session) {
        if let Some(a) = &mut self.aside {
            sound::hand_over(a.session.sound.as_mut(), session.sound.as_mut());
        }
        self.powered_on(session);
        self.close_panel();
    }

    /// Sets Melee aside, paused as the panel leaves it, with what draws it.
    fn set_aside(&mut self) {
        let Some(session) = self.session.take() else {
            return;
        };
        let still = self.still.take().or_else(|| self.paced.take_latest());
        self.paced.clear();
        self.pending = None;
        self.aside = Some(Box::new(Aside {
            session,
            frames: std::mem::replace(&mut self.frames, Frames::new()),
            renderer: self.renderer.take(),
            scale: self.scale,
            efb_width: self.efb_width,
            msaa: self.msaa,
            fast: self.fast,
            console_view: self.console_view.take(),
            last_image: self.last_image.take(),
            still,
            hold: std::mem::take(&mut self.hold),
            ticks: self.ticks,
            motors: self.motors,
            handoff: std::mem::take(&mut self.handoff),
        }));
        self.motors = [false; 4];
        self.inputs.rumble(self.motors);
    }

    /// Ends the session playing (a replay's) and lets its renderer go.
    fn drop_session(&mut self) {
        self.drop_viewer();
        self.paced.clear();
        self.pending = None;
        self.hold = jit::Hold::default();
        if let (Some(s), Some(a)) = (&mut self.session, &mut self.aside) {
            sound::hand_over(s.sound.as_mut(), a.session.sound.as_mut());
        }
        self.session = None;
        self.drop_renderer();
        self.console_view = None;
        self.last_image = None;
        self.still = None;
    }

    /// Lets Melee set aside go, its recordings saved as a session's end saves them.
    fn drop_aside(&mut self) {
        if let Some(a) = self.aside.take() {
            let Aside {
                session,
                renderer,
                handoff,
                ..
            } = *a;
            drop(session);
            if let Some(g) = renderer {
                self.specialized = pipelines::save(&g.into_renderer());
            }
            save_menus(handoff);
        }
    }

    /// The replay ended (or stopped, `why`, or Back to Melee was pressed): Melee comes back
    /// where it was, paused, with the panel open on the Recordings tab over its last frame.
    /// Settings changed meanwhile reach it as the panel closes. Without Melee set aside (it had
    /// stopped), Melee starts again from power-on.
    fn end_replay(&mut self, why: Option<String>) {
        if self.replay.take().is_none() {
            return;
        }
        if let Some(w) = &why {
            eprintln!("{w}");
        }
        // A replay still loading is let go: its thread drops the match it makes.
        self.booting = None;
        self.stopped = None;
        self.drop_session();
        let Some(a) = self.aside.take() else {
            self.power_on();
            if let Some(f) = &mut self.front {
                f.panel.open = false;
            }
            return;
        };
        let a = *a;
        self.session = Some(a.session);
        self.frames = a.frames;
        self.renderer = a.renderer;
        // The renderer as it was: the panel's closing makes it the settings' again.
        (self.scale, self.efb_width, self.msaa, self.fast) = (a.scale, a.efb_width, a.msaa, a.fast);
        self.console_view = a.console_view;
        self.last_image = a.last_image;
        self.still = a.still;
        self.hold = a.hold;
        self.ticks = a.ticks;
        self.motors = a.motors;
        self.handoff = a.handoff;
        self.inputs.rumble(self.motors);
        let aspect = self.aspect;
        self.set_aspect(aspect);
        // Melee's frame builder and renderer take the display settings as the panel shows them.
        self.displayed = None;
        if let Some(f) = &mut self.front {
            f.panel.tab = front::Tab::Recordings;
            f.panel.message = why;
            f.panel.message_ok = false;
        }
        self.open_panel();
    }

    /// A comm file's replay starting ([`comm`]): the frames before its start frame (in mirror
    /// mode, before the newest frame the file holds) fast-forwarded by a seek, which shows none.
    fn comm_start(&mut self) {
        let Some(s) = &self.session else { return };
        let Some(p) = &s.cli else { return };
        let Some(first) = (s.replay.as_ref()).and_then(|r| r.frames.keys().next().copied()) else {
            return;
        };
        let target = if p.comm.settings.mirror() {
            p.latest
        } else {
            p.comm.current.start_frame
        };
        if target > first {
            self.viewer_seek((i64::from(target) - i64::from(first) + 1) as u64);
        }
    }

    /// The comm file looked at once the comm file's replay playing ended: the next replay it
    /// names replaces it (its sound on the same output). Whether one did.
    fn comm_next(&mut self) -> bool {
        let Some(s) = &mut self.session else {
            return false;
        };
        if !s.ended || self.stopped.is_some() {
            return false;
        }
        let Some(mut p) = s.cli.take() else {
            return false;
        };
        let Some(loaded) = p.poll() else {
            s.cli = Some(p);
            return false;
        };
        let mut args = self.args.clone();
        args.mute = true;
        eprintln!("playing the replay {}", loaded.watch.path);
        match dolphin::session_for(&args, loaded, *p) {
            Ok(mut next) => {
                sound::hand_over(s.sound.as_mut(), next.sound.as_mut());
                self.drop_session();
                self.powered_on(next);
                self.comm_start();
                true
            }
            Err((e, p)) => {
                eprintln!("{e}");
                if let Some(s) = &mut self.session {
                    s.cli = Some(p);
                }
                false
            }
        }
    }

    /// `--viewer-script`'s controls from now, for a replay with the viewer.
    fn start_script(&mut self) {
        if self.viewer.is_some() {
            self.script = self.args.viewer_script.iter().copied().collect();
            self.script_from = Some(Instant::now());
        }
    }

    /// Lets the replay viewer go, saying what its keyframes came to.
    fn drop_viewer(&mut self) {
        self.cursor.set_bar_rect(None);
        if let Some(v) = self.viewer.take() {
            eprintln!("{}", v.summary());
        }
    }

    /// The replay viewer for `s`, when it's a replay's match (not a benchmark's).
    fn viewer_of(&self, s: &Session) -> Option<viewer::Viewer> {
        if self.args.bench.is_some() {
            return None;
        }
        let mut v = viewer::Viewer::new(s)?;
        // Its keyframes built ahead on a thread of their own, so any seek is short.
        v.build_ahead(s);
        if self.front.is_some() {
            v.leave = viewer::LEAVE_PANEL;
        }
        Some(v)
    }

    /// The replay viewer's speed (normal without one).
    fn speed(&self) -> viewer::Speed {
        self.viewer
            .as_ref()
            .map_or(viewer::Speed::Normal, |v| v.speed)
    }

    /// A tick's length on the player's clock: Melee's (a sped-up game's shorter), at the replay
    /// viewer's speed.
    fn tick_length(&self) -> Duration {
        let tick = self.session.as_ref().map_or_else(
            || Duration::from_secs_f64(1.0 / TICK_RATE),
            |s| engine_tick(s.game()),
        );
        self.speed().tick(tick).unwrap_or(tick)
    }

    /// Melee's time `d` on the player's clock, at the replay viewer's speed.
    fn wall(&self, d: Duration) -> Duration {
        match self.speed() {
            viewer::Speed::Half => d * 2,
            viewer::Speed::Double => d / 2,
            viewer::Speed::Normal | viewer::Speed::Fast => d,
        }
    }

    /// How frames are drawn between ticks: as the settings say (the command line's without the
    /// panel), and a frame a tick while a replay plays as fast as it draws.
    fn pacing_mode(&self) -> pacing::Mode {
        if self.speed() == viewer::Speed::Fast {
            return pacing::Mode::Off;
        }
        match &self.front {
            Some(f) => f.panel.settings.high_refresh,
            None if self.session.is_some() => self.args.high_refresh,
            None => self.mode,
        }
    }

    /// The replay's frame shown again, with the viewer's bar over it, while it doesn't play.
    fn show_still(&mut self) {
        let (Some(shown), Some(image)) = (&mut self.shown, &self.last_image) else {
            return;
        };
        let bar = (self.viewer.as_ref())
            .filter(|_| !self.args.hide_seekbar)
            .map(|v| v.bar_text(v.seek.map_or(self.ticks, |s| s.at)));
        if bar.is_some() && self.bar_painter.is_none() {
            let mut p = ui::Painter::new(&self.gpu, shown.format());
            p.clear = false;
            self.bar_painter = Some(p);
        }
        let (gpu, painter) = (&self.gpu, &mut self.bar_painter);
        let mut drawn_bar = None;
        let _ = shown.present(gpu, image, None, |view, w, h| {
            if let (Some(p), Some(b)) = (painter, &bar) {
                drawn_bar = Some(viewer::bar(p, gpu, b, view, w, h));
            }
        });
        self.cursor.set_bar_rect(drawn_bar);
    }

    /// The sound as the viewer has it: heard while it plays forward at normal speed (fading in
    /// as it starts again), mixed quietly otherwise.
    fn viewer_sound(&mut self) {
        let heard = self.viewer.as_ref().is_some_and(viewer::Viewer::heard);
        if let Some(snd) = self.session.as_mut().and_then(|s| s.sound.as_mut()) {
            if heard && snd.quiet {
                snd.fade_in();
            }
            snd.quiet = !heard;
        }
    }

    /// The replay plays on the clock again from now (after a pause, a seek, a rewind, a change
    /// of speed): Melee's clock started anew, the frames paced from the tick.
    fn viewer_resume(&mut self) {
        // The state the frames go on from is the session's as the viewer left it.
        self.paced.state_changed();
        self.hold = jit::Hold::default();
        self.start_clock();
        self.start_pacing(self.pacing_mode());
        self.viewer_sound();
    }

    /// Stops the replay on the clock: what's shown stays, the bar over it. A seek, a step and a
    /// rewind run their ticks on this thread with the session in hand: with Interpolate and
    /// Extrapolate a tick beside the frames ([`App::tick_beside`]) has always landed by the time
    /// the viewer acts (it takes the session to its thread and gives it back before the loop
    /// goes on), and the paced frames' copy of the state is marked stale here, as the state is
    /// about to change ([`paced::Paced::state_changed`]).
    fn viewer_hold(&mut self) {
        assert!(self.inputs.0.is_some(), "a tick still beside the frames");
        self.paced.state_changed();
        if let Some(p) = self.pending.take() {
            self.queue_row(None, p);
        }
        self.hold = jit::Hold::default();
        self.viewer_sound();
    }

    /// Does what the viewer was asked.
    fn viewer_control(&mut self, c: viewer::Control) {
        use viewer::Control;
        let Some(v) = &mut self.viewer else { return };
        v.show_bar();
        let was_playing = v.plays();
        let at = v.seek.map_or(self.ticks, |s| s.target);
        match c {
            Control::PlayPause | Control::Pause | Control::Play => {
                // At the replay's end there's nothing to play: it stays paused.
                v.paused = v.finished
                    || match c {
                        Control::Pause => true,
                        Control::Play => false,
                        _ => !v.paused,
                    };
            }
            Control::Step => {
                v.paused = true;
                if v.seek.is_none() && v.rewinding.is_none() {
                    self.viewer_hold();
                    self.step_frame();
                }
            }
            Control::Back => {
                v.paused = true;
                self.viewer_seek(at.saturating_sub(1));
            }
            Control::Rewind(true) => {
                if v.rewinding.is_none() {
                    v.rewinding = Some(Instant::now());
                    v.seek = None;
                }
            }
            Control::Rewind(false) => {
                if v.rewinding.take().is_some() {
                    // Where it stopped, exact again: the seek restores the mix too.
                    self.viewer_seek(self.ticks);
                }
            }
            Control::SeekBy(d) => self.viewer_seek(at.saturating_add_signed(d)),
            Control::SeekTo(t) => self.viewer_seek(t),
            Control::Speed(sp) => v.speed = sp,
            Control::Faster => v.speed = v.speed.step(1),
            Control::Slower => v.speed = v.speed.step(-1),
            Control::Settings => {
                self.open_panel();
                return;
            }
            Control::Leave => {
                self.leave_asked = true;
                return;
            }
        }
        let plays = self.viewer.as_ref().is_some_and(viewer::Viewer::plays);
        match (was_playing, plays) {
            (_, true) => self.viewer_resume(),
            (true, false) => self.viewer_hold(),
            (false, false) => self.viewer_sound(),
        }
        if !plays {
            self.show_still_if_unchanged();
        }
        if let Some(s) = &self.shown {
            s.window.request_redraw();
        }
    }

    /// Shows the still frame with the bar, outside the panel (which draws its own).
    fn show_still_if_unchanged(&mut self) {
        if !self.front.as_ref().is_some_and(|f| f.panel.open) {
            self.show_still();
        }
    }

    /// Records a simulation panic as a clean stop so the loop hands control back to the panel
    /// (or returns to Melee if a replay stopped) instead of unwinding out of the event loop.
    fn record_stop(&mut self, why: String, last: Option<report::Stop>) {
        let what = if self.replay.is_some() {
            "The replay"
        } else if self.front.is_some() {
            "Melee"
        } else {
            "the match"
        };
        eprintln!("{what} stopped: {why}");
        if let Some(s) = &mut self.session {
            s.ended = true;
        }
        if let Some(v) = &mut self.viewer {
            v.seek = None;
            v.rewinding = None;
            v.finished = false;
        }
        let at = last.and_then(|l| l.at);
        self.stopped = Some(report::Stop { why, at });
    }

    /// Keeps `f` as the paused frame's draws (`self.still`) when it drew, recycling any
    /// previous frame (or `f` itself when it drew nothing).
    fn keep_still(&mut self, f: melee_sim::game::vs_match::Frame) {
        if let Some(old) = self.still.take()
            && let Some(s) = &mut self.session
        {
            s.recycle(old);
        }
        if !f.draws.is_empty() {
            self.still = Some(f);
        } else if let Some(s) = &mut self.session {
            s.recycle(f);
        }
    }

    /// Ends an active replay-viewer rewind (for focus loss or opening the settings panel, where
    /// the key or button release will not reach the viewer).
    fn cancel_rewind(&mut self) {
        if self.viewer.as_ref().is_some_and(|v| v.rewinding.is_some()) {
            self.viewer_control(viewer::Control::Rewind(false));
        }
    }

    /// Starts a seek to `target` ticks, run a slice at a time ([`App::run_viewer`]).
    fn viewer_seek(&mut self, target: u64) {
        let (Some(v), Some(s)) = (&mut self.viewer, &mut self.session) else {
            return;
        };
        if let Some(old) = self.still.take() {
            s.recycle(old);
        }
        let now = v.seek.map_or(self.ticks, |s| s.at);
        v.begin_seek(s, now, target);
        // The ticks the session has run: a keyframe's, when one was restored.
        self.ticks = v.seek.map_or(now, |s| s.at);
        self.viewer_hold();
    }

    /// Frame advance: the next tick, drawn and shown.
    fn step_frame(&mut self) {
        let Some(s) = &mut self.session else { return };
        if s.ended {
            return;
        }
        let f = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            s.tick([melee_sim::input::pad::PadStatus::default(); 4])
        })) {
            Ok(f) => f,
            Err(p) => {
                self.record_stop(panic_text(&p), report::take_last());
                return;
            }
        };
        self.ticks += 1;
        if let (Some(v), Some(s)) = (&mut self.viewer, &self.session) {
            v.ticked(s, self.ticks, Some(&f.draws));
        }
        if !f.draws.is_empty() {
            self.draw_frame(&f.draws, Instant::now(), None);
        }
        self.keep_still(f);
    }

    /// The replay viewer's part of the loop, outside the panel and in it: the controllers read
    /// (outside it), a seek's slice ([`viewer::SEEK_SLICE`]) or a rewind's step run. What the
    /// loop does next while the replay doesn't play on the clock, none while it does (or
    /// there's no viewer).
    fn run_viewer(&mut self, paneled: bool) -> Option<ControlFlow> {
        // A replay that ended goes as one always has, unless it stays on its last frame.
        if self
            .viewer
            .as_ref()
            .is_none_or(|v| self.ended() && !v.finished)
        {
            return None;
        }
        let now = Instant::now();
        while let (Some(&(at, c)), Some(from)) = (self.script.front(), self.script_from)
            && now >= from + at
        {
            self.script.pop_front();
            eprintln!("replay viewer: {c:?} (--viewer-script)");
            self.viewer_control(c);
        }
        if !paneled && self.pads_read.is_none_or(|t| now >= t + pad_nav::POLL) {
            self.pads_read = Some(now);
            let pads = self.inputs.read();
            for c in self.viewer_pads.read(&pads, now) {
                self.viewer_control(c);
                if self.front.as_ref().is_some_and(|f| f.panel.open) {
                    return None;
                }
            }
        }
        if self.viewer.as_ref()?.seek.is_some() {
            self.seek_slice(now + viewer::SEEK_SLICE);
            return Some(ControlFlow::Poll);
        }
        if paneled {
            return None;
        }
        let v = self.viewer.as_ref()?;
        let poll = now + pad_nav::POLL;
        if let Some(due) = v.rewinding {
            if now < due {
                return Some(ControlFlow::WaitUntil(due.min(poll)));
            }
            let (Some(v), Some(s)) = (&mut self.viewer, &mut self.session) else {
                return None;
            };
            let rewound = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                v.rewind_step(s, self.ticks)
            })) {
                Ok(f) => f,
                Err(p) => {
                    self.record_stop(panic_text(&p), report::take_last());
                    return None;
                }
            };
            if let Some(f) = rewound {
                self.ticks -= 1;
                if !f.draws.is_empty() {
                    self.draw_frame(&f.draws, now, None);
                }
                self.keep_still(f);
            }
            let period = match self.speed() {
                viewer::Speed::Fast => Duration::ZERO,
                sp => sp
                    .tick(Duration::from_secs_f64(1.0 / TICK_RATE))
                    .unwrap_or_default(),
            };
            let next = (due + period).max(now);
            if let Some(v) = &mut self.viewer {
                v.rewinding = Some(next);
            }
            return Some(ControlFlow::WaitUntil(next.min(poll)));
        }
        if v.paused {
            return Some(ControlFlow::WaitUntil(poll));
        }
        None
    }

    /// Runs the seek under way until it's done or `until`: the warm-up's frames drawn and not
    /// shown, the target's shown; done, the replay plays on or stays paused.
    fn seek_slice(&mut self, until: Instant) {
        loop {
            let (Some(v), Some(s)) = (&mut self.viewer, &mut self.session) else {
                return;
            };
            if v.seek.is_none() {
                return;
            }
            let step =
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| v.seek_step(s))) {
                    Ok(step) => step,
                    Err(p) => {
                        self.record_stop(panic_text(&p), report::take_last());
                        return;
                    }
                };
            // A seek's start on Pokémon Stadium, and each stretch it draws, have the renderer
            // forget screens' copies first (`viewer::Screens`).
            let forget = v.take_forget();
            if let (false, Some(r)) = (forget.is_empty(), &mut self.renderer) {
                r.forget_images(&self.frames.space, &forget);
            }
            let Some(seek) = v.seek.or(v.sought) else {
                return;
            };
            self.ticks = seek.at;
            match step {
                viewer::Step::Quiet => {}
                viewer::Step::Warm(f) => {
                    self.unshown = true;
                    if !f.draws.is_empty() {
                        self.draw_frame(&f.draws, Instant::now(), None);
                    }
                    self.unshown = false;
                    if let Some(s) = &mut self.session {
                        s.recycle(f);
                    }
                }
                viewer::Step::Done(f) | viewer::Step::Ended(f) => {
                    if let Some(v) = &self.viewer {
                        eprintln!(
                            "replay viewer: at {} after a seek of {:.0} ms",
                            viewer::time_text(&v.position(self.ticks)),
                            seek.started.elapsed().as_secs_f64() * 1000.0
                        );
                    }
                    if !f.draws.is_empty() {
                        self.draw_frame(&f.draws, Instant::now(), None);
                    }
                    self.keep_still(f);
                    let v = self.viewer.as_ref().expect("the viewer");
                    if v.plays() {
                        self.viewer_resume();
                    } else {
                        self.viewer_sound();
                        self.show_still_if_unchanged();
                    }
                    if let Some(s) = &self.shown {
                        s.window.request_redraw();
                    }
                    return;
                }
            }
            if Instant::now() >= until {
                // A long seek shows how far it's got.
                self.show_still_if_unchanged();
                return;
            }
        }
    }

    /// The meter over the black window at `now`: a restore's, else a slow power-on's.
    fn meter(&self, now: Instant) -> Option<progress::View> {
        if let Some(r) = &self.restoring {
            return r.wait.view(now);
        }
        if let Some(f) = &self.first {
            return f.ahead.view(now);
        }
        let paneled = self.front.as_ref().is_some_and(|f| f.panel.open);
        (self.booting.is_some() && !paneled && progress::shown(self.boot_started, now)).then(|| {
            progress::View {
                what: text::Text::StartingMelee.get().to_owned(),
                fraction: None,
                cancelable: false,
            }
        })
    }

    /// Restores the NKit image `r` on a thread of its own, the window showing how far it has
    /// come, then does what `then` says ([`App::restored`]).
    fn restore(&mut self, r: restore::Pending, then: Restored) {
        let file = r.file();
        let wait = progress::Wait::start(restore::RESTORING.get(), true, move |p| {
            r.run(|what, fraction| {
                p.say(what.get());
                p.set(fraction);
                if p.cancelled() {
                    std::ops::ControlFlow::Break(())
                } else {
                    std::ops::ControlFlow::Continue(())
                }
            })
        });
        self.restoring = Some(Restoring { wait, file, then });
        if let Some(s) = &self.shown {
            s.window.request_redraw();
        }
    }

    /// An NKit image's restore is done (`done`, why not: none when cancelled): Melee powers on
    /// with it, or the disc changes to it, confirmed first; one that didn't restore is said so.
    fn restored(&mut self, done: Result<(), Option<String>>, file: String, then: Restored) {
        let why = match done {
            Ok(()) => None,
            Err(None) => Some(restore::CANCELLED.get().to_owned()),
            Err(Some(why)) => Some(
                text::Text::CantPlay
                    .with(&[("file", &file), ("why", &settings::capitalized(&why))]),
            ),
        };
        match (then, why) {
            (Restored::PowerOn, None) => self.power_on(),
            // The panel says why, offering Change disc…; Restart Melee… says the image isn't
            // restored yet.
            (Restored::PowerOn, Some(why)) => self.halted(why, None),
            (Restored::ChangeDisc(disc), None) => {
                if dialogs::confirm_change(&disc) {
                    self.change_disc(disc);
                }
            }
            (Restored::ChangeDisc(_), Some(why)) => {
                if let Some(f) = &mut self.front {
                    f.panel.message = Some(why);
                    f.panel.message_ok = false;
                }
            }
        }
        if let Some(s) = &self.shown {
            s.window.request_redraw();
        }
    }

    /// Changes the disc to the one at `disc`, kept already, and restarts Melee with it.
    fn change_disc(&mut self, disc: String) {
        self.args.disc = disc.clone();
        if let Some(f) = &mut self.front {
            f.panel.disc = disc;
        }
        self.restart(None);
    }

    /// Powers off and on again, the panel closed (a replay playing ends, and Melee set aside
    /// with it).
    fn restart(&mut self, _said: Option<String>) {
        self.power_off();
        self.replay = None;
        self.drop_aside();
        if let Some(f) = &mut self.front {
            f.panel.halted = false;
            f.panel.message = None;
            f.panel.stop = None;
            f.panel.look_at_save();
            f.panel.open = false;
            let s = f.panel.settings.clone();
            s.keep();
            self.apply(&s);
        }
        self.power_on();
    }
}

impl ApplicationHandler for App {
    fn new_events(&mut self, _event_loop: &ActiveEventLoop, cause: StartCause) {
        // How late the event loop's timed wake-ups come, for the precise wait's guard.
        if let StartCause::ResumeTimeReached {
            start,
            requested_resume,
        } = cause
        {
            self.guard.woke(requested_resume, start);
        }
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.shown.is_none() {
            let shown = match self.early_window.take() {
                Some(w) => present::Shown::with_window(&self.gpu, w, self.args.fullscreen),
                None => present::Shown::new(&self.gpu, event_loop, self.args.fullscreen),
            };
            // Sync the real window size right away (on Windows fullscreen launch, `early`
            // already consumed the initial `Resized` event before `App` took over the window).
            let inner = shown.window.inner_size();
            self.window_size = sync_window_size(self.window_size, (inner.width, inner.height));
            self.follow_scale();
            if let Some(f) = &mut self.front {
                f.window = Some(ui::Window::new(&self.gpu, &shown));
            } else if self.first.is_some() || self.booting.is_some() {
                self.meter = Some(ui::Window::new(&self.gpu, &shown));
            }
            progress::mark("the window shown");
            self.cursor.on_focus(shown.window.has_focus());
            self.shown = Some(shown);
            self.start_clock();
            if self.args.latency_overlay {
                self.toggle_overlay();
            }
            if self.session.is_some() {
                self.start_pacing(self.args.high_refresh);
            }
            self.sync_cursor(Instant::now());
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        // With `--probe-flash`, the probe's key is the flash's alone: nothing below sees it.
        if let (
            Some(p),
            WindowEvent::KeyboardInput {
                event:
                    KeyEvent {
                        physical_key: PhysicalKey::Code(code),
                        state,
                        ..
                    },
                ..
            },
        ) = (&mut self.probe, &event)
            && p.takes(
                *code,
                *state == ElementState::Pressed,
                self.ticks,
                self.delay.frames(),
            )
        {
            return;
        }
        // F11 and Alt+Enter toggle fullscreen, in Melee and with the settings open alike.
        if let WindowEvent::KeyboardInput {
            event:
                KeyEvent {
                    physical_key: PhysicalKey::Code(code),
                    state: ElementState::Pressed,
                    repeat: false,
                    ..
                },
            ..
        } = &event
            && (*code == KeyCode::F11 || (*code == KeyCode::Enter && self.alt))
        {
            self.toggle_fullscreen();
            return;
        }
        // F12 captures the next frame drawn (or the paused frame immediately), for a bug report.
        if let WindowEvent::KeyboardInput {
            event:
                KeyEvent {
                    physical_key: PhysicalKey::Code(KeyCode::F12),
                    state: ElementState::Pressed,
                    repeat: false,
                    ..
                },
            ..
        } = &event
        {
            if self.session.is_some() {
                let dir = capture::folder("");
                eprintln!("F12: queued capture to {}", dir.display());
                self.capture_next = Some(dir);
                let paused_panel = self.front.as_ref().is_some_and(|f| f.panel.open);
                let paused_viewer = self.viewer.as_ref().is_some_and(|v| !v.plays());
                if paused_panel || paused_viewer {
                    let saved = self.capture_still();
                    if paused_panel && let Some(f) = &mut self.front {
                        f.panel.message = Some(if saved {
                            self.capture_note.as_ref().map_or_else(
                                || "Captured frame for bug report".to_owned(),
                                |(t, _)| t.clone(),
                            )
                        } else {
                            "Capture queued for the next frame.".to_owned()
                        });
                        f.panel.message_ok = true;
                        if let Some(s) = &self.shown {
                            s.window.request_redraw();
                        }
                    }
                }
            }
            return;
        }
        // F3 shows or hides the latency overlay.
        if let WindowEvent::KeyboardInput {
            event:
                KeyEvent {
                    physical_key: PhysicalKey::Code(KeyCode::F3),
                    state: ElementState::Pressed,
                    repeat: false,
                    ..
                },
            ..
        } = &event
        {
            self.toggle_overlay();
            return;
        }
        let paneled = self.front.as_ref().is_some_and(|f| f.panel.open);
        // A replay's viewer keys, outside the panel (held keys repeat: a seek, a step).
        if !paneled
            && self.viewer.is_some()
            && let WindowEvent::KeyboardInput {
                event:
                    KeyEvent {
                        physical_key: PhysicalKey::Code(code),
                        state,
                        repeat,
                        ..
                    },
                ..
            } = &event
            && viewer::is_key(&key_name(*code))
        {
            let pressed = *state == ElementState::Pressed;
            if let Some(c) = viewer::key_control(&key_name(*code), pressed, *repeat) {
                self.viewer_control(c);
            }
            return;
        }
        // While Rebind… runs, the keys are its, not the panel's (Enter doesn't press a button).
        let rebinding = (self.front.as_ref())
            .is_some_and(|f| f.panel.controllers.capturing().is_some())
            && matches!(event, WindowEvent::KeyboardInput { .. });
        // The panel takes the window's events, and so does a meter over the black window (its
        // Cancel, the window's size and scale).
        if (paneled || !self.has_session())
            && !rebinding
            && let (
                Some(Front {
                    window: Some(w), ..
                }),
                Some(shown),
            ) = (&mut self.front, &self.shown)
        {
            w.event(shown, &event);
        }
        if let (Some(w), Some(shown)) = (&mut self.meter, &self.shown) {
            w.event(shown, &event);
        }
        match event {
            WindowEvent::CloseRequested => {
                self.quit = true;
                event_loop.exit();
            }
            WindowEvent::Resized(size) => {
                self.resized(size.width, size.height);
                self.update_refresh();
                if paneled && let Some(s) = &self.shown {
                    s.window.request_redraw();
                } else if !paneled && (self.hold.holds(Instant::now()) || self.loading.is_some()) {
                    // The swap chain is new: the frame held through the load, at the new size.
                    self.show_again();
                } else if !paneled && self.viewer.as_ref().is_some_and(|v| !v.plays()) {
                    self.show_still();
                }
            }
            WindowEvent::Moved(_) | WindowEvent::ScaleFactorChanged { .. } => self.update_refresh(),
            WindowEvent::ModifiersChanged(m) => self.alt = m.state().alt_key(),
            WindowEvent::Focused(focused) => {
                self.cursor.on_focus(focused);
                if !focused {
                    // Alt+Tab or clicking away drops release events: clear Alt, held keyboard
                    // inputs, and any active replay-viewer rewind so none sticks.
                    self.alt = false;
                    self.inputs.keyboard = Default::default();
                    self.cancel_rewind();
                }
                self.sync_cursor(Instant::now());
            }
            WindowEvent::CursorEntered { .. } => {
                self.cursor.on_cursor_entered();
                self.sync_cursor(Instant::now());
            }
            WindowEvent::CursorLeft { .. } => {
                self.cursor.on_cursor_left();
                self.sync_cursor(Instant::now());
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor
                    .on_cursor_moved(position.x as f32, position.y as f32, Instant::now());
                self.sync_cursor(Instant::now());
            }
            WindowEvent::MouseInput { state, .. } => {
                self.cursor
                    .on_mouse_input(state == ElementState::Pressed, Instant::now());
                self.sync_cursor(Instant::now());
            }
            WindowEvent::RedrawRequested if paneled => self.redraw_panel(event_loop),
            WindowEvent::RedrawRequested if !self.has_session() => {
                let wait = self.meter(Instant::now());
                if let (Some(w), Some(shown)) = (&mut self.meter, &mut self.shown) {
                    w.set_wait(wait.clone());
                    w.black(&self.gpu, shown);
                }
                if let (
                    Some(Front {
                        window: Some(w), ..
                    }),
                    Some(shown),
                ) = (&mut self.front, &mut self.shown)
                {
                    w.set_wait(wait);
                    w.black(&self.gpu, shown);
                    if w.take_cancel()
                        && let Some(r) = &self.restoring
                    {
                        r.wait.cancel();
                    }
                }
            }
            WindowEvent::KeyboardInput {
                event:
                    KeyEvent {
                        physical_key: PhysicalKey::Code(code),
                        state,
                        repeat: false,
                        ..
                    },
                ..
            } => {
                if code == KeyCode::Escape
                    && state == ElementState::Pressed
                    && let Some(r) = &self.restoring
                {
                    // Escape cancels a restore, as its meter's Cancel does.
                    r.wait.cancel();
                    return;
                }
                if code == KeyCode::Escape && state == ElementState::Pressed {
                    // Escape opens the settings panel over the console, and closes it again (a
                    // drop-down open in it closes first); without the panel, it quits.
                    match &mut self.front {
                        // While Rebind… runs, it skips the input asked for.
                        Some(f) if f.panel.open && f.panel.controllers.capturing().is_some() => {
                            f.panel.controllers.skip();
                        }
                        Some(f) if f.panel.open => {
                            let popup = f.window.as_ref().is_some_and(ui::Window::popup_open);
                            if !popup && !f.panel.halted {
                                self.close_panel();
                            }
                        }
                        Some(_) => self.open_panel(),
                        None => {
                            self.quit = true;
                            event_loop.exit();
                        }
                    }
                    return;
                }
                // The panel's key presses aren't the keyboard controller's (while Rebind… reads
                // the keyboard, they're its); releases always are, so no key stays held.
                let pressed = state == ElementState::Pressed;
                let name = key_name(code);
                if paneled && pressed {
                    if let Some(f) = &mut self.front {
                        f.panel.controllers.key(&name);
                    }
                } else {
                    self.inputs.key(&name, pressed);
                }
            }
            _ => {}
        }
    }

    /// The event loop is ending: the window's presentation feedback goes now, while winit's
    /// display connection (Wayland's, which its objects live on) still does; the window and the
    /// rest go after `run_app` returns.
    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        self.finish_loading();
        end_feedback(&mut self.shown);
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.quit {
            return;
        }
        if self.lose_at.is_some_and(|t| self.ticks >= t) {
            self.lose_at = None;
            eprintln!("the GPU lost on purpose at tick {}", self.ticks);
            self.gpu.lost.lose(&self.gpu.device);
        }
        if let Some((op, t)) = self.hang_at
            && self.ticks >= t
        {
            self.hang_at = None;
            eprintln!("arming GPU hang in {} at tick {}", op.name(), self.ticks);
            melee_gpu::lost::hang_next(op);
        }
        if self.gpu.lost.lost() {
            self.gpu_lost(event_loop);
            return;
        }
        if std::mem::take(&mut self.leave_asked) {
            if self.replay.is_some() {
                self.end_replay(None);
            } else if self.front.is_none() {
                self.quit = true;
                event_loop.exit();
                return;
            }
        }
        // The power-on's console, once its boot ran. Its renderer's transforms may still be
        // being made (on a cold first run they take longer than the boot): its first frames are
        // built on the CPU meanwhile rather than wait (`melee_gpu::Renderer::cpu_frame`).
        if self
            .booting
            .as_ref()
            .is_some_and(std::thread::JoinHandle::is_finished)
        {
            let r = (self.booting.take().expect("the power-on").join())
                .unwrap_or_else(|p| Err((format!("Melee stopped: {}", panic_text(&p)), None)));
            match r {
                Ok(s) if self.replay.is_some() => self.replay_loaded(s),
                Ok(s) => self.powered_on(s),
                Err((e, stop)) if self.replay.is_some() => {
                    if stop.is_some() {
                        self.last_stop = stop;
                    }
                    self.end_replay(Some(text::Text::ReplayFailed.with(&[("error", &e)])));
                }
                Err((e, stop)) if self.front.is_some() => {
                    eprintln!("{e}");
                    self.halted(e, stop);
                }
                Err((e, _)) => {
                    console::fatal(&e);
                    self.failed = true;
                    self.quit = true;
                    event_loop.exit();
                    return;
                }
            }
        }
        // A command line's match, once its first frames' wait is done.
        let ready = self
            .shown
            .as_ref()
            .and(self.first.as_ref())
            .and_then(|f| f.ahead.take());
        if let Some(renderer) = ready {
            let First { ahead, session } = self.first.take().expect("the first frames' wait");
            self.ahead = Some(ahead);
            self.renderer = Some(gpu_for(renderer, self.one_thread, self.fast));
            self.session = Some(session);
            self.meter = None;
            // What the controllers did meanwhile doesn't reach the game, nor the viewer; its
            // script's seconds count from the first frame.
            let pads = self.inputs.read();
            self.viewer_pads.reset(&pads);
            self.start_script();
            self.start_clock();
            self.start_pacing(self.args.high_refresh);
        }
        if self.restoring.as_ref().is_some_and(|r| r.wait.done()) {
            let r = self.restoring.take().expect("the restore");
            let done = r.wait.join();
            self.restored(done, r.file, r.then);
        }
        if self.panel_asked() {
            if let Some(p) = self.session.as_mut().and_then(|s| s.console.as_mut()) {
                p.hooks.asked = false;
            }
            self.open_panel();
        }
        // A comm file's replay that ended: what the file names next plays.
        if self.comm_next() {
            event_loop.set_control_flow(ControlFlow::Poll);
            return;
        }
        self.sync_cursor(Instant::now());
        let paneled = self.front.as_ref().is_some_and(|f| f.panel.open);
        // A replay's viewer: its controllers read, a seek's slice or a rewind's step run; while
        // it doesn't play on the clock, the loop waits on it.
        if let Some(flow) = self.run_viewer(paneled) {
            event_loop.set_control_flow(self.clamp_cursor_wait(flow, Instant::now()));
            return;
        }
        // A controller's Start may have opened the panel.
        let paneled = self.front.as_ref().is_some_and(|f| f.panel.open);
        let fast = self
            .viewer
            .as_ref()
            .is_some_and(|v| v.speed == viewer::Speed::Fast);
        if self.session.is_some() && !paneled && fast {
            // As fast as it draws: a tick and its frame, then the next.
            if !self.ended() {
                let now = Instant::now();
                self.run_tick(jit::Plan {
                    start: now,
                    due: now,
                    target: None,
                    render: true,
                });
            }
            if !self.ended() {
                event_loop.set_control_flow(ControlFlow::Poll);
                return;
            }
        }
        if self.has_session() && !paneled && !fast {
            // Ticks and frames that are due run; the event loop sleeps until shortly before the
            // next (it wakes for window events too), and a precise wait takes it the rest of the
            // way. The fixed timer only sleeps.
            for _ in 0..32 {
                let next_tick = self.run_due();
                if self.ended() || self.panel_asked() {
                    break;
                }
                let next = self.draw_due().map_or(next_tick, |f| f.min(next_tick));
                // A frame held through a scene's load shows when the load's length has passed.
                let next = self.hold.until().map_or(next, |h| h.min(next));
                if self.loading.is_some() {
                    event_loop.set_control_flow(ControlFlow::WaitUntil(next));
                    return;
                }
                if self.policy == Some(jit::Policy::Timer) {
                    event_loop.set_control_flow(
                        self.clamp_cursor_wait(ControlFlow::WaitUntil(next), Instant::now()),
                    );
                    return;
                }
                let guard = self.guard.get();
                if next > Instant::now() + guard {
                    event_loop.set_control_flow(
                        self.clamp_cursor_wait(
                            ControlFlow::WaitUntil(next - guard),
                            Instant::now(),
                        ),
                    );
                    return;
                }
                timing::sleep_until(next);
            }
            if !self.ended() {
                event_loop.set_control_flow(ControlFlow::Poll);
                return;
            }
        }
        // A replay that reached its own end (not a stop, nor `--ticks`) stays on its last frame,
        // paused, the viewer's controls working from there.
        if self.session.is_some()
            && self.ended()
            && self.stopped.is_none()
            && self.max_ticks.is_none_or(|n| self.ticks < n)
            && let Some(v) = &mut self.viewer
            && !v.finished
        {
            v.finish();
            v.show_bar();
            eprintln!("the replay ended: it stays on its last frame");
            self.viewer_hold();
            self.show_still_if_unchanged();
        }
        if self.viewer.as_ref().is_some_and(|v| v.finished) && !paneled {
            let now = Instant::now();
            event_loop.set_control_flow(
                self.clamp_cursor_wait(ControlFlow::WaitUntil(now + pad_nav::POLL), now),
            );
            return;
        }
        if self.session.is_some() && !paneled && self.ended() {
            if self.replay.is_some() {
                // Melee comes back, the panel over it, saying why the replay stopped; the
                // stop is kept for a bug report.
                let stop = self.stopped.take();
                let why =
                    (stop.as_ref()).map(|s| text::Text::MeleeStoppedWhy.with(&[("why", &s.why)]));
                if stop.is_some() {
                    self.last_stop = stop;
                }
                self.end_replay(why);
            } else if self.front.is_none() {
                eprintln!("the match ended");
                self.quit = true;
                event_loop.exit();
                return;
            } else {
                let stop = self.stopped.take();
                self.power_off();
                self.halted(text::Text::MeleeStopped.get().to_owned(), stop);
            }
        }
        // A wait's meter draws while it shows.
        let now = Instant::now();
        if now >= self.meter_drawn + progress::FRAME
            && (self.restoring.is_some()
                || self.meter(now).is_some()
                || self.rebuild.busy()
                || present::preset_loading_since().is_some())
            && let Some(s) = &self.shown
        {
            self.meter_drawn = now;
            s.window.request_redraw();
        }
        if self.restoring.is_some() && !paneled {
            event_loop.set_control_flow(ControlFlow::WaitUntil(now + progress::FRAME));
            return;
        }
        if self.booting.is_some() || self.first.is_some() {
            // The window stays black while the console powers on, or a command line's match
            // waits for its first frames, with a meter when that's slow.
            event_loop.set_control_flow(ControlFlow::WaitUntil(
                Instant::now() + Duration::from_millis(10),
            ));
            return;
        }
        // The panel: woken by events, when egui asked for its next frame, and to read the
        // controllers.
        let paneled = self.front.as_ref().is_some_and(|f| f.panel.open);
        if paneled && self.rebuild.busy() {
            // A renderer made anew comes in once it's made, and the paused frame is drawn with it.
            self.follow_kind(false);
            if !self.rebuild.busy() {
                self.show_redrawn();
                if let Some(s) = &self.shown {
                    s.window.request_redraw();
                }
            }
        }
        if paneled {
            self.poll_pads(event_loop);
            if !self.front.as_ref().is_some_and(|f| f.panel.open) {
                // Closed from a controller: the ticks go on at once.
                event_loop.set_control_flow(ControlFlow::Poll);
                return;
            }
        }
        let poll = Instant::now() + pad_nav::POLL;
        let flow = match self.front.as_mut().and_then(|f| f.window.as_mut()) {
            Some(w) if paneled => match w.repaint_at {
                Some(t) if t <= Instant::now() => {
                    w.repaint_at = None;
                    if let Some(s) = &self.shown {
                        s.window.request_redraw();
                    }
                    ControlFlow::WaitUntil(poll)
                }
                Some(t) => ControlFlow::WaitUntil(t.min(poll)),
                None => ControlFlow::WaitUntil(poll),
            },
            _ => ControlFlow::Wait,
        };
        event_loop.set_control_flow(flow);
    }
}

/// What a power-on runs with: the command line's `args`, with the panel's `settings` (when
/// there's a panel) for what a session records and the ruleset it runs.
fn power_on_args(args: &Args, settings: Option<&front::Settings>) -> Args {
    let mut args = args.clone();
    if let Some(s) = settings {
        args.session_record = s.record_sessions;
        args.debug_level = s.debug_level;
        args.record = s.record;
        args.replays = Some(s.replays.clone()).filter(|d| !d.is_empty());
        args.compress_replays = s.compress_replays;
        args.ruleset = s.ruleset;
    }
    args
}

/// Powers the console on with `args` on a thread of its own ([`App::power_on`]).
fn boot(args: Args) -> std::thread::JoinHandle<Booted> {
    progress::mark("power on");
    std::thread::Builder::new()
        .stack_size(GAME_STACK)
        .spawn(move || {
            let _fp = ResetFpMode;
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| Session::open(&args)));
            // A boot that stopped panicked on this thread; a disc that can't be read didn't.
            let stop = report::take_last();
            match r {
                Ok(Ok(s)) => Ok(s),
                Ok(Err(e)) => Err((e, stop)),
                Err(p) => {
                    let why = panic_text(&p);
                    let at = stop.and_then(|s| s.at);
                    Err((
                        format!("Melee stopped: {why}"),
                        Some(report::Stop { why, at }),
                    ))
                }
            }
        })
        .expect("the power-on's thread")
}

/// The GPU, started on a thread of its own as the player starts: it takes about a second, which
/// the launch's dialogs and Melee's boot hide.
type GpuStart = std::thread::JoinHandle<present::Gpu>;

/// Starts the GPU ([`GpuStart`]).
fn start_gpu() -> GpuStart {
    std::thread::Builder::new()
        .name("melee-hd gpu start".into())
        .spawn(present::Gpu::new)
        .expect("the GPU's start thread")
}

/// The GPU's side of the frames: the renderer on threads of its own (each frame done before
/// it's presented), or on this one with `--one-thread`.
/// Saves the pipelines of the menus' renderer `handoff` set aside, if a live match drew, and
/// lets it go: quitting during a Slippi live match saves the menus' pipelines as the match's.
fn save_menus(handoff: handoff::Handoff<Option<Gpu>>) {
    if let Some(Some(g)) = handoff.into_menus() {
        pipelines::save(&g.into_renderer());
    }
}

fn gpu_for(renderer: melee_gpu::Renderer, one_thread: bool, fast: bool) -> Gpu {
    // On GL the renderer's thread and this one would wait on the context's one lock, which
    // wgpu gives up on after a second (`melee_gpu::needs::serial`): one thread draws, with the
    // exact renderer, since GL's transforms on the GPU put the fast renderer's Fountain of Dreams
    // out of its tolerance (docs/player.md, "The GL fallback").
    let gl = melee_gpu::needs::serial(renderer.device());
    let (one_thread, fast) = (one_thread || gl, fast && !gl);
    if fast {
        Gpu::fast(renderer, !one_thread)
    } else if one_thread {
        Gpu::new(renderer)
    } else {
        Gpu::threaded(renderer)
    }
}

/// A renderer made anew (`r`, the fast one when `fast`) in place of `old` mid-session, for a
/// change of Antialiasing or the renderer: it goes on from the GX registers the frames before
/// set, which a frame's stream sets only as they change (`melee_gx::State::registers_from`;
/// without them the frames after drew black). The old one's pipelines are kept, and what its
/// specialized shaders did is returned.
fn renew(
    old: Option<Gpu>,
    r: melee_gpu::Renderer,
    one_thread: bool,
    fast: bool,
) -> (Gpu, Option<String>) {
    let mut g = gpu_for(r, one_thread, fast);
    let said = old.and_then(|o| {
        g.state.registers_from(&o.state);
        pipelines::save(&o.into_renderer())
    });
    (g, said)
}

/// Ends the window's presentation feedback, if there's a window.
fn end_feedback(shown: &mut Option<present::Shown>) {
    if let Some(s) = shown {
        s.end_feedback();
    }
}

/// What the overlay says of the display: its rate (the refreshes' period where they're known,
/// else the monitor's) and whether it's variable-refresh as measured.
fn display_text(grid: Option<jit::Grid>, monitor_hz: Option<u32>, vrr: &feedback::Vrr) -> String {
    let hz = grid.map_or_else(
        || monitor_hz.map_or(60.0, |m| f64::from(m) / 1000.0),
        |g| 1.0 / g.period.as_secs_f64(),
    );
    format!("display {hz:.2} Hz, {}", vrr.describe())
}

/// Updates the tracked window size with `inner` when both dimensions are non-zero (minimized
/// windows report 0x0 on Windows and should keep the last non-zero size).
fn sync_window_size(current: (u32, u32), inner: (u32, u32)) -> (u32, u32) {
    if inner.0 > 0 && inner.1 > 0 {
        inner
    } else {
        current
    }
}

/// The internal resolution's scale: as asked, or the smallest whose 480 lines cover the
/// window's height, times Supersampling's factor (the present filters it down), at most what
/// the aspect's EFB width allows.
fn scale_for(asked: u32, size: (u32, u32), aspect: present::Aspect) -> u32 {
    let scale = if asked != 0 {
        asked
    } else {
        size.1.div_ceil(480)
    };
    (scale * present::supersampling()).clamp(1, aspect.max_scale())
}

/// A match's renderer makes the textures and meshes of what the game holds before the match's
/// first frame (`Gpu::prepare_textures`, `Gpu::prepare_meshes`), so its first frames don't.
fn prepare_match(renderer: &mut Gpu, frames: &Frames, session: &Session) {
    let start = Instant::now();
    let textures = renderer.prepare_textures(session.game(), session.data());
    let meshes = renderer.prepare_meshes(&frames.space, session.game(), session.data());
    eprintln!(
        "before the match: {textures} textures and {meshes} meshes made in {:.0} ms",
        start.elapsed().as_secs_f64() * 1000.0
    );
}

/// The benchmark's [`App::follow_live`]: into a live match, a frame builder and renderer of its
/// own (at the renderer's `shape` now); out of one, the menus' back, resized to `shape`.
fn bench_follow(
    handoff: &mut handoff::Handoff<Gpu>,
    session: &mut Session,
    frames: &mut Frames,
    renderer: &mut Gpu,
    shape: handoff::Shape,
    gpu: &present::Gpu,
    args: &Args,
) {
    let live = session.in_live_match();
    if live == handoff.live() {
        return;
    }
    let fresh = || {
        let mut f = Frames::new();
        f.space.load_dol(&session.dol);
        f.hsd.widescreen = args.aspect.widescreen();
        cosmetic_frames(&mut f, args);
        let mut r = pipelines::renderer(gpu, shape.scale, shape.msaa, args.aspect);
        r.xfb_readback = args.shot.is_some();
        (f, gpu_for(r, args.one_thread, shape.fast))
    };
    let moved = handoff.follow(live, frames, renderer, shape, fresh);
    // Into a live match, with a fresh renderer or the one there was (a replay has no menus).
    if live && matches!(moved, handoff::Moved::Off | handoff::Moved::Stayed) {
        prepare_match(renderer, frames, session);
    }
    if let handoff::Moved::Back {
        shape: was,
        renderer: r,
    } = moved
    {
        pipelines::save(&r.into_renderer());
        if (was.scale, was.efb_width) != (shape.scale, shape.efb_width) {
            renderer.resize_efb(shape.scale, shape.efb_width);
        }
    }
    session.set_aspect(args.aspect);
}

/// Plays `ticks` ticks headless, drawing each frame and presenting it to an offscreen target
/// of `size`, and reports the time a tick with its frame takes.
fn bench(args: &Args, ticks: u32) -> ExitCode {
    if args.high_refresh.paced() {
        return bench_paced(args, ticks);
    }
    let mut session = match Session::open(args) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let gpu = present::Gpu::new();
    let _watchdog = present::start_watchdog(&gpu, present::saver().clone());
    let mut target = present::Offscreen::new(&gpu, args.size.0, args.size.1);
    let mut size = args.size;
    let mut scale = scale_for(args.scale, size, args.aspect);
    let mut r = pipelines::renderer(&gpu, scale, args.msaa, args.aspect);
    r.xfb_readback = args.shot.is_some();
    let mut renderer = gpu_for(r, args.one_thread, args.fast);
    let mut handoff = handoff::Handoff::default();
    let mut console_view = None;
    let mut last = None;
    let mut frames = Frames::new();
    frames.space.load_dol(&session.dol);
    frames.hsd.widescreen = args.aspect.widescreen();
    cosmetic_frames(&mut frames, args);
    present::set_aspect(args.aspect.shown);
    let rest = [melee_sim::input::pad::PadStatus::default(); 4];
    let (mut sim, mut draw, mut n) = (Duration::ZERO, Duration::ZERO, 0u32);
    let mut worst = Duration::ZERO;
    let mut parts = [Duration::ZERO; 3];
    // Each drawn frame's ticks and drawing (all the ticks of its round), and with its
    // presenting.
    let mut work: Vec<Duration> = Vec::with_capacity(ticks as usize);
    let mut presented: Vec<Duration> = Vec::with_capacity(ticks as usize);
    let mut round = Duration::ZERO;
    // The last resize's tick and how long the renderer took to follow it, until the frame
    // after is drawn.
    let mut resized: Option<(u32, Duration)> = None;
    // The last frame's tick and drawing with its presenting, and the resize whose frame was
    // the frame before, to say what the frame after it took.
    let mut previous = Duration::ZERO;
    let mut after_resize: Option<u32> = None;
    for tick in 0..ticks {
        // A resize: the display's new size at once, the renderer's at the frame after, as the
        // window's.
        for &(_, to) in args.resize_at.iter().filter(|(at, _)| *at == tick) {
            size = to;
            target = present::Offscreen::new(&gpu, size.0, size.1);
            let s = scale_for(args.scale, size, args.aspect);
            if s != scale {
                scale = s;
                eprintln!(
                    "tick {tick}: {}x{}, internal resolution {scale}x",
                    size.0, size.1
                );
                let t = Instant::now();
                renderer.resize_efb(scale, args.aspect.efb_width(scale));
                resized = Some((tick, t.elapsed()));
            }
        }
        let t0 = Instant::now();
        let pads = args.holds.as_ref().map_or(rest, |h| h.at(u64::from(tick)));
        let f = session.tick(pads);
        let t1 = Instant::now();
        let shape = handoff::Shape {
            scale,
            efb_width: args.aspect.efb_width(scale),
            msaa: args.msaa,
            fast: args.fast,
        };
        bench_follow(
            &mut handoff,
            &mut session,
            &mut frames,
            &mut renderer,
            shape,
            &gpu,
            args,
        );
        if tick == 0 && session.is_match() {
            prepare_match(&mut renderer, &frames, &session);
        }
        give_snapshot(&mut console_view, &gpu, &session, &f.draws);
        round += t1 - t0;
        if !f.draws.is_empty() {
            // The fast renderer builds the frame as it runs it: all of it in the run's time.
            let (images, ta) = if renderer.is_fast() {
                let ta = Instant::now();
                let (game, data) = (session.game(), session.data());
                (renderer.draw(&mut frames, game, data, &f.draws, None), ta)
            } else {
                let fifo = frames.frame(session.game(), session.data(), &f.draws);
                let ta = Instant::now();
                (renderer.run(&frames.space, session.data(), &fifo, None), ta)
            };
            let tb = Instant::now();
            if let Some(frame) = images.into_iter().last() {
                target.present(&gpu, &frame);
                last = Some(frame);
            }
            let t2 = Instant::now();
            parts[0] += ta - t1;
            parts[1] += tb - ta;
            parts[2] += t2 - tb;
            draw += t2 - t1;
            worst = worst.max(t2 - t0);
            work.push(round + (tb - t1));
            presented.push(round + (t2 - t1));
            let ms = |d: Duration| d.as_secs_f64() * 1000.0;
            if let Some(at) = after_resize.take() {
                eprintln!(
                    "tick {at}: the frame after the resize's took {:.3} ms",
                    ms(t2 - t0)
                );
            }
            if let Some((at, took)) = resized.take() {
                eprintln!(
                    "tick {at}: the resize's frame took {:.3} ms (the frame before {:.3} ms): the renderer following it {:.3} ms, then the tick {:.3} ms, the GX stream {:.3} ms, the renderer {:.3} ms, presenting {:.3} ms",
                    ms(took + (t2 - t0)),
                    ms(previous),
                    ms(took),
                    ms(t1 - t0),
                    ms(ta - t1),
                    ms(tb - ta),
                    ms(t2 - tb)
                );
                after_resize = Some(at);
            }
            previous = t2 - t0;
            round = Duration::ZERO;
            n += 1;
        }
        sim += t1 - t0;
        session.recycle(f);
        if session.ended {
            break;
        }
    }
    println!(
        "{n} frames at {}x{} (internal {scale}x, EFB {}x{}): simulation {:.3} ms a tick, drawing {:.3} ms a frame, worst tick+frame {:.3} ms",
        size.0,
        size.1,
        args.aspect.efb_width(scale),
        480 * scale,
        sim.as_secs_f64() * 1000.0 / f64::from(ticks.max(1)),
        draw.as_secs_f64() * 1000.0 / f64::from(n.max(1)),
        worst.as_secs_f64() * 1000.0
    );
    if let (Some(path), Some(f)) = (&args.shot, &last) {
        f.save_png(std::path::Path::new(path))
            .unwrap_or_else(|e| eprintln!("{path}: {e}"));
    }
    pipelines::save(&renderer.into_renderer());
    if let Some(r) = handoff.into_menus() {
        pipelines::save(&r.into_renderer());
    }
    let ms = |d: Duration| d.as_secs_f64() * 1000.0 / f64::from(n.max(1));
    println!(
        "a frame: GX stream {:.3} ms, renderer {:.3} ms, presenting (with the GPU's wait) {:.3} ms",
        ms(parts[0]),
        ms(parts[1]),
        ms(parts[2])
    );
    let pct = |v: &mut Vec<Duration>, p: f64| {
        v.sort();
        let i = ((v.len() as f64 * p).ceil() as usize).clamp(1, v.len().max(1)) - 1;
        v.get(i).map_or(0.0, |d| d.as_secs_f64() * 1000.0)
    };
    println!(
        "a frame's ticks and drawing: p50 {:.3} ms, p99 {:.3} ms, max {:.3} ms; with presenting: p50 {:.3} ms, p99 {:.3} ms, max {:.3} ms",
        pct(&mut work, 0.5),
        pct(&mut work, 0.99),
        pct(&mut work, 1.0),
        pct(&mut presented, 0.5),
        pct(&mut presented, 0.99),
        pct(&mut presented, 1.0)
    );
    for (what, count) in &frames.hsd.notes {
        println!("not drawn exactly: {what} ({count})");
    }
    ExitCode::SUCCESS
}

/// `--bench` with Interpolate or Extrapolate: plays `ticks` ticks headless and after each draws
/// `--frames-per-tick` frames between it and the tick before (Interpolate) or the next tick
/// predicted (Extrapolate), at t = 0, 1/N ... (N-1)/N, as a display N times faster than the
/// ticks shows them, and reports what keeping a tick's transforms (and predicting the next) and
/// drawing a frame take.
fn bench_paced(args: &Args, ticks: u32) -> ExitCode {
    let mut session = match Session::open(args) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let gpu = present::Gpu::new();
    let _watchdog = present::start_watchdog(&gpu, present::saver().clone());
    let mut target = present::Offscreen::new(&gpu, args.size.0, args.size.1);
    let scale = scale_for(args.scale, args.size, args.aspect);
    let mut r = pipelines::renderer(&gpu, scale, args.msaa, args.aspect);
    r.xfb_readback = args.shot.is_some();
    // The player's menus' renderer makes the saved list's specialized pipelines during the boot
    // and the menus, and the match's takes them (`present::Gpu::specialized`): so does the
    // match's here, this renderer standing for the menus'.
    let warm = Instant::now();
    r.finish_specialized();
    println!(
        "the saved specialized pipelines: {} made in {:.0} ms before the match, as the menus would",
        gpu.specialized.len(),
        warm.elapsed().as_secs_f64() * 1000.0
    );
    let mut renderer = gpu_for(r, args.one_thread, args.fast);
    let mut handoff = handoff::Handoff::default();
    let mut frames = Frames::new();
    frames.space.load_dol(&session.dol);
    frames.hsd.widescreen = args.aspect.widescreen();
    cosmetic_frames(&mut frames, args);
    present::set_aspect(args.aspect.shown);
    let rest = [melee_sim::input::pad::PadStatus::default(); 4];
    let per_tick = args.frames_per_tick;
    let extrapolate = args.high_refresh == pacing::Mode::Extrapolate;
    let (mut before, mut after) = (Capture::default(), Capture::default());
    let mut predictor = Predictor::<power::Run>::default();
    // Each prediction's parts, and a tick with its prediction.
    let mut costs: Vec<Cost> = Vec::with_capacity(ticks as usize);
    let mut ticked: Vec<Duration> = Vec::with_capacity(ticks as usize);
    let (mut sim, mut kept) = (Duration::ZERO, Duration::ZERO);
    let mut parts = [Duration::ZERO; 3];
    let mut drawing: Vec<Duration> = Vec::with_capacity((ticks * per_tick) as usize);
    let mut presented: Vec<Duration> = Vec::with_capacity((ticks * per_tick) as usize);
    let mut rows = bench_frames::Frames::with_capacity((ticks * per_tick) as usize);
    let mut last = None;
    let mut rendered = 0u32;
    // How the fast renderer's records drew, over every frame.
    let mut recorded = melee_render::gpu::RecordCounts::default();
    // Times read back from before the first frame aren't its.
    let _ = gpu.gpu_times();
    // MELEE_BENCH_IN_FLIGHT=1: each frame's present is left in flight while the next is drawn,
    // and waited for after the next's present, as a window's swap chain with one frame of
    // latency has it; a frame's wait is then for the frame before, and its drawing, present
    // and wait are the time between frames.
    let in_flight = std::env::var("MELEE_BENCH_IN_FLIGHT").is_ok_and(|v| v == "1");
    let mut flying: Option<wgpu::SubmissionIndex> = None;
    // Extrapolate's prediction is made on a thread of its own beside the tick's first frame (at
    // t = 0, the tick's own); MELEE_BENCH_SERIAL_PREDICTION=1 makes it on this thread after the
    // tick, before the first frame, as the player did before 2026-11-27 (for before and after
    // on one build).
    let serial = std::env::var("MELEE_BENCH_SERIAL_PREDICTION").is_ok_and(|v| v == "1");
    // Each tick runs on a thread of its own beside the tick before's last frame, as the player
    // runs it beside the frames before (2026-11-28), the frames drawing a copy of what the tick
    // left; MELEE_BENCH_SERIAL_TICK=1 (and the serial prediction) runs it on this thread before
    // its first frame, the frames drawing the state as it left it, as the player did before.
    let serial_tick = serial || std::env::var("MELEE_BENCH_SERIAL_TICK").is_ok_and(|v| v == "1");
    let ticker = (!serial_tick).then(paced::Ticker::default);
    // The copy the frames draw, and the one the next tick fills beside them.
    let mut shown: Option<paced::Shown> = None;
    let mut back = paced::Back::default();
    // The next tick, run beside the last frame: its frame, whether it ended the session, its
    // time and the copy's, and how long this thread waited for it after the frame.
    let mut next: Option<(
        melee_sim::game::vs_match::Frame,
        bool,
        Duration,
        Duration,
        Duration,
    )> = None;
    // How long each tick's second frame waited for the prediction beside the first.
    let mut waits: Vec<Duration> = Vec::with_capacity(ticks as usize);
    // How long each tick's first frame waited for the tick beside the frame before.
    let mut tick_waits: Vec<Duration> = Vec::with_capacity(ticks as usize);
    let (mut beside_sim, mut copying) = (Duration::ZERO, Duration::ZERO);
    let pads_of = |tick: u32| args.holds.as_ref().map_or(rest, |h| h.at(u64::from(tick)));
    for tick in 0..ticks {
        let pads = pads_of(tick);
        // The tick: run beside the frame before, or here now.
        let (f, ended, here, beside, waited) = match next.take() {
            Some((f, ended, sim_t, copy_t, waited)) => {
                beside_sim += sim_t;
                copying += copy_t;
                tick_waits.push(waited);
                (f, ended, Duration::ZERO, (sim_t, copy_t), waited)
            }
            None => {
                let t0 = Instant::now();
                let f = session.tick(pads);
                let t = t0.elapsed();
                let none = (Duration::ZERO, Duration::ZERO);
                (f, session.ended, t, none, Duration::ZERO)
            }
        };
        let t1 = Instant::now();
        sim += here + beside.0;
        if session.in_live_match() != handoff.live() {
            let shape = handoff::Shape {
                scale,
                efb_width: args.aspect.efb_width(scale),
                msaa: args.msaa,
                fast: args.fast,
            };
            bench_follow(
                &mut handoff,
                &mut session,
                &mut frames,
                &mut renderer,
                shape,
                &gpu,
                args,
            );
            // Nothing blends or is predicted across the handoff.
            before.clear();
            after.clear();
            predictor.clear();
        }
        if tick == 0 && session.is_match() {
            prepare_match(&mut renderer, &frames, &session);
        }
        if !f.draws.is_empty() {
            if !serial_tick && beside.0.is_zero() {
                // A tick run here: the frames' copy of what it left, made here too.
                paced::Shown::copy(&mut shown, session.game(), session.data());
            }
            if extrapolate {
                if serial {
                    match session.predict(&mut predictor, pads) {
                        Ok(cost) => {
                            costs.push(cost);
                            ticked.push(here + cost.total());
                        }
                        Err(why) => eprintln!("the prediction stopped: {why}"),
                    }
                } else {
                    // Made beside the tick's first frame, below.
                    predictor.forget();
                }
            } else {
                std::mem::swap(&mut before, &mut after);
                match (&shown, serial_tick) {
                    (Some(s), false) => after.fill(s.game(), &f.draws),
                    _ => after.fill(session.game(), &f.draws),
                }
            }
            let t2 = Instant::now();
            kept += t2 - t1;
            rendered += 1;
            let tick_parts = (here, t2 - t1);
            // The wait after the tick's first frame for the prediction beside it, before the
            // next frame can start.
            let mut ahead = Duration::ZERO;
            for k in 0..per_tick {
                let t = k as f32 / per_tick as f32;
                let made = melee_gpu::made::Made::now();
                let mut draw = |game: &melee_sim::game::state::Game,
                                data: &melee_data::archive::Archives,
                                blend: Option<Blend<'_>>| {
                    let ta = Instant::now();
                    // The fast renderer builds the frame as it runs it: all of it in the run's
                    // time.
                    let (images, tb) = if renderer.is_fast() {
                        (renderer.draw(&mut frames, game, data, &f.draws, blend), ta)
                    } else {
                        let fifo = frames.frame_blended(game, data, &f.draws, blend);
                        let tb = Instant::now();
                        (renderer.run(&frames.space, data, &fifo, None), tb)
                    };
                    let tc = Instant::now();
                    let mut submitted = tc;
                    if let Some(frame) = images.into_iter().last() {
                        if in_flight {
                            let now = target.present_queued(&gpu, &frame);
                            submitted = Instant::now();
                            if let Some(before) = std::mem::replace(&mut flying, now) {
                                let _ = melee_gpu::lost::poll(
                                    &gpu.device,
                                    wgpu::PollType::Wait {
                                        submission_index: Some(before),
                                        timeout: None,
                                    },
                                );
                            }
                        } else {
                            submitted = target.present(&gpu, &frame);
                        }
                        last = Some(frame);
                    }
                    (ta, tb, tc, submitted, Instant::now())
                };
                let blend = if extrapolate {
                    predictor.blend(t)
                } else {
                    Blend { from: &before, t }
                };
                // The next tick beside the last frame, unless this tick is the last or ended.
                let beside_next =
                    (ticker.as_ref()).filter(|_| k + 1 == per_tick && tick + 1 < ticks && !ended);
                let (ta, tb, tc, submitted, td) = if let Some(ticker) = beside_next {
                    let s = shown.as_ref().expect("the frames' copy");
                    let next_pads = pads_of(tick + 1);
                    let ((nf, next_ended, sim_t, copy_t), (times, waited)) = ticker.beside(
                        || {
                            let a = Instant::now();
                            let nf = session.tick(next_pads);
                            let b = Instant::now();
                            back.fill(&session.run, None::<fn(&mut power::Run) -> _>, true);
                            (nf, session.ended, b - a, b.elapsed())
                        },
                        |done| {
                            let times = draw(s.game(), s.data(), Some(blend));
                            let w = Instant::now();
                            done.wait();
                            (times, w.elapsed())
                        },
                    );
                    back.swap_copy(&mut shown);
                    next = Some((nf, next_ended, sim_t, copy_t, waited));
                    times
                } else if extrapolate && !serial && k == 0 {
                    // At t = 0 the frame is the tick's own: the prediction runs beside it.
                    let (made, times, side) = match (&shown, serial_tick) {
                        (Some(s), false) => session.predict_beside(&mut predictor, pads, || {
                            draw(s.game(), s.data(), None)
                        }),
                        _ => session.predict_beside(&mut predictor, pads, || {
                            draw(session.game(), session.data(), None)
                        }),
                    };
                    match made {
                        Ok(cost) => {
                            costs.push(cost);
                            ticked.push(here + beside.0 + cost.total());
                        }
                        Err(why) => eprintln!("the prediction stopped: {why}"),
                    }
                    ahead = side.waited;
                    waits.push(side.waited);
                    times
                } else {
                    match (&shown, serial_tick) {
                        (Some(s), false) => draw(s.game(), s.data(), Some(blend)),
                        _ => draw(session.game(), session.data(), Some(blend)),
                    }
                };
                let before_it = match k {
                    0 => waited,
                    1 => std::mem::take(&mut ahead),
                    _ => Duration::ZERO,
                };
                parts[0] += tb - ta;
                parts[1] += tc - tb;
                parts[2] += td - tc;
                drawing.push(tc - ta);
                presented.push(before_it + (td - ta));
                let first = k == 0;
                rows.push(bench_frames::Row {
                    tick,
                    k,
                    ahead: before_it,
                    draw: tc - ta,
                    submit: submitted - tc,
                    wait: td - submitted,
                    gpu: None,
                    made: made.since(),
                    build: if renderer.is_fast() {
                        frames.handed_in
                    } else {
                        tb - ta
                    },
                    stream: if renderer.is_fast() {
                        renderer.fed()
                    } else {
                        Duration::ZERO
                    },
                    tick_sim: if first { tick_parts.0 } else { Duration::ZERO },
                    tick_keep: if first { tick_parts.1 } else { Duration::ZERO },
                    tick_beside: if first { beside.0 } else { Duration::ZERO },
                    tick_copy: if first { beside.1 } else { Duration::ZERO },
                });
                rows.gpu(&gpu.gpu_times(), usize::from(in_flight));
                recorded.add(&renderer.record_counts());
            }
        }
        session.recycle(f);
        if ended {
            break;
        }
    }
    let n = drawing.len();
    let ms = |d: Duration, k: usize| d.as_secs_f64() * 1000.0 / k.max(1) as f64;
    println!(
        "{n} frames, {per_tick} a tick, at {}x{} (internal {scale}x, EFB {}x{}): simulation {:.3} ms a tick, {} {:.3} ms a tick",
        args.size.0,
        args.size.1,
        args.aspect.efb_width(scale),
        480 * scale,
        ms(sim, ticks as usize),
        if extrapolate {
            "predicting the next"
        } else {
            "keeping its transforms"
        },
        ms(kept, rendered as usize)
    );
    println!(
        "a frame: GX stream (with the blend) {:.3} ms, renderer {:.3} ms, presenting (with the GPU's wait) {:.3} ms",
        ms(parts[0], n),
        ms(parts[1], n),
        ms(parts[2], n)
    );
    let pct = |v: &mut Vec<Duration>, p: f64| {
        v.sort();
        let i = ((v.len() as f64 * p).ceil() as usize).clamp(1, v.len().max(1)) - 1;
        v.get(i).map_or(0.0, |d| d.as_secs_f64() * 1000.0)
    };
    println!(
        "a frame's drawing: p50 {:.3} ms, p99 {:.3} ms, max {:.3} ms; with presenting: p50 {:.3} ms, p99 {:.3} ms, max {:.3} ms",
        pct(&mut drawing, 0.5),
        pct(&mut drawing, 0.99),
        pct(&mut drawing, 1.0),
        pct(&mut presented, 0.5),
        pct(&mut presented, 0.99),
        pct(&mut presented, 1.0)
    );
    if extrapolate {
        let k = costs.len();
        let sum = |f: fn(&Cost) -> Duration| costs.iter().map(f).sum::<Duration>();
        let mut total: Vec<Duration> = costs.iter().map(Cost::total).collect();
        println!(
            "predicting a tick ({k}): restoring the copy {:.3} ms, the tick {:.3} ms, keeping its transforms {:.3} ms; in all p50 {:.3} ms, p99 {:.3} ms, max {:.3} ms",
            ms(sum(|c| c.clone), k),
            ms(sum(|c| c.tick), k),
            ms(sum(|c| c.capture), k),
            pct(&mut total, 0.5),
            pct(&mut total, 0.99),
            pct(&mut total, 1.0)
        );
        println!(
            "a tick with its prediction: p50 {:.3} ms, p99 {:.3} ms, max {:.3} ms",
            pct(&mut ticked, 0.5),
            pct(&mut ticked, 0.99),
            pct(&mut ticked, 1.0)
        );
        if serial {
            println!(
                "the prediction made after the tick, before its first frame (MELEE_BENCH_SERIAL_PREDICTION=1)"
            );
        } else {
            // Waking from the wait takes some microseconds even when the prediction was done.
            let waited = (waits.iter())
                .filter(|w| **w > Duration::from_micros(100))
                .count();
            println!(
                "the prediction beside the tick's first frame: the second frame waited over 0.1 ms for it after {waited} of {} ticks; the wait p50 {:.3} ms, p99 {:.3} ms, max {:.3} ms",
                waits.len(),
                pct(&mut waits, 0.5),
                pct(&mut waits, 0.99),
                pct(&mut waits, 1.0)
            );
        }
    }
    if serial_tick {
        println!(
            "each tick on this thread before its first frame (MELEE_BENCH_SERIAL_{}=1)",
            if serial { "PREDICTION" } else { "TICK" }
        );
    } else {
        let n = tick_waits.len();
        let waited = (tick_waits.iter())
            .filter(|w| **w > Duration::from_micros(100))
            .count();
        println!(
            "each tick on a thread of its own beside the tick before's last frame ({n} of {rendered}): the tick {:.3} ms, the frames' copy of what it left {:.3} ms; the next frame waited over 0.1 ms for it after {waited}; the wait p50 {:.3} ms, p99 {:.3} ms, max {:.3} ms",
            ms(beside_sim, n),
            ms(copying, n),
            pct(&mut tick_waits, 0.5),
            pct(&mut tick_waits, 0.99),
            pct(&mut tick_waits, 1.0)
        );
    }
    if in_flight {
        println!(
            "each frame left in flight while the next is drawn (MELEE_BENCH_IN_FLIGHT=1): a frame's wait is for the frame before"
        );
    }
    if renderer.records() {
        let a = |v: u64| v as f64 / n.max(1) as f64;
        println!(
            "the frames as records (docs/fast-renderer.md, \"Records from the `Draw` list\"), a frame: {:.0} ops; display lists drawn from their meshes {:.1} by name and {:.1} by address; display lists run as GX commands (the fallback) {:.2} ({} in all); primitives sent with their vertices {:.1}",
            a(recorded.ops),
            a(recorded.named),
            a(recorded.by_address),
            a(recorded.streamed),
            recorded.streamed,
            a(recorded.draws)
        );
    } else if renderer.is_fast() {
        println!("the frames as the GX stream (MELEE_RENDER_RECORDS=1 builds them as records)");
    }
    print!("{}", rows.report(bench_frames::INTERVAL));
    if let Ok(path) = std::env::var("MELEE_BENCH_FRAMES") {
        std::fs::write(&path, rows.csv()).unwrap_or_else(|e| eprintln!("{path}: {e}"));
    }
    if let (Some(path), Some(f)) = (&args.shot, &last) {
        f.save_png(std::path::Path::new(path))
            .unwrap_or_else(|e| eprintln!("{path}: {e}"));
    }
    pipelines::save(&renderer.into_renderer());
    if let Some(r) = handoff.into_menus() {
        pipelines::save(&r.into_renderer());
    }
    ExitCode::SUCCESS
}

/// The settings: the kept ones, and over them what the command line gave.
fn settings_of(args: &Args) -> front::Settings {
    let mut s = front::Settings::default();
    s.load(&args.given);
    let g = &args.given;
    if g.debug_level {
        s.debug_level = args.debug_level;
    }
    if g.aspect {
        s.aspect = args.aspect;
    }
    if g.no_screen_shake {
        s.no_screen_shake = args.no_screen_shake;
    }
    if g.pal_stock_icons {
        s.pal_stock_icons = args.pal_stock_icons;
    }
    if g.fullscreen {
        s.fullscreen = args.fullscreen;
    }
    if g.scale {
        s.scale = args.scale;
    }
    if g.msaa {
        s.msaa = args.msaa == 4;
    }
    if g.anisotropy {
        s.anisotropy = args.anisotropy;
    }
    if g.supersampling {
        s.supersampling = args.filters.supersampling;
    }
    if g.sharpening {
        s.sharpening = args.filters.sharpening.is_some();
        s.sharpness = args.filters.sharpening.unwrap_or(s.sharpness);
    }
    if g.screen_filter {
        (s.screen_filter, s.preset_folder, s.preset) = match &args.filters.screen {
            melee_gpu::post::Screen::None => {
                (front::ScreenFilter::None, String::new(), String::new())
            }
            melee_gpu::post::Screen::Crt => {
                (front::ScreenFilter::Crt, String::new(), String::new())
            }
            melee_gpu::post::Screen::Royale(_) => {
                (front::ScreenFilter::Royale, String::new(), String::new())
            }
            melee_gpu::post::Screen::Preset(path) => (
                front::ScreenFilter::Preset,
                // A bare name is the current folder's.
                path.parent()
                    .filter(|d| !d.as_os_str().is_empty())
                    .map_or_else(|| ".".to_owned(), |d| d.display().to_string()),
                path.file_name()
                    .map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
            ),
        };
    }
    if g.renderer {
        s.fast_renderer = args.fast;
    }
    if g.present {
        s.present = args.present;
    }
    if g.added_delay {
        s.added_delay = args.added_delay;
    }
    if g.high_refresh {
        s.high_refresh = args.high_refresh;
    }
    if g.tick_timing {
        s.tick_timing = args.tick_timing;
    }
    if g.jit_margin {
        s.jit_margin = (args.jit_margin.as_secs_f64() * 1000.0) as f32;
    }
    if g.record {
        s.record = args.record;
    }
    if g.replays {
        s.replays = args.replays.clone().unwrap_or_default();
    }
    if g.compress_replays {
        s.compress_replays = args.compress_replays;
    }
    if g.record_sessions {
        s.record_sessions = args.session_record;
    }
    if g.audio_exclusive {
        s.audio_exclusive = args.audio_exclusive;
    }
    if g.ruleset {
        s.ruleset = args.ruleset;
    }
    s
}

/// Presentation frame settings the command line or the settings turned on, to the frames, which
/// do them (`melee_render::cosmetic`, corner-copy resolutions).
fn cosmetic_frames(frames: &mut Frames, args: &Args) {
    frames.hsd.no_screen_shake = args.no_screen_shake;
    frames.hsd.pal_stock_icons = args.pal_stock_icons;
    frames.hsd.fod_reflection_ratio = args.fod_reflection_ratio;
    frames.hsd.stadium_screen_ratio = args.stadium_screen_ratio;
}

/// The command line with the settings in it.
fn with_settings(mut a: Args, s: &front::Settings) -> Args {
    a.aspect = s.aspect;
    a.no_screen_shake = s.no_screen_shake;
    a.pal_stock_icons = s.pal_stock_icons;
    a.fod_reflection_ratio = s.fod_reflection_ratio();
    a.stadium_screen_ratio = s.stadium_screen_ratio();
    a.fullscreen = s.fullscreen;
    a.scale = s.scale;
    a.msaa = if s.msaa { 4 } else { 1 };
    a.anisotropy = s.anisotropy;
    a.filters = s.filters();
    a.fast = s.fast_renderer;
    a.present = s.present;
    a.added_delay = s.added_delay;
    a.high_refresh = s.high_refresh;
    a.tick_timing = s.tick_timing;
    a.jit_margin = Duration::from_secs_f64(f64::from(s.jit_margin) / 1000.0);
    a.record = s.record;
    a.replays = Some(s.replays.clone()).filter(|d| !d.is_empty());
    a.compress_replays = s.compress_replays;
    a.session_record = s.record_sessions;
    a.debug_level = s.debug_level;
    a.audio_exclusive = s.audio_exclusive;
    a.ruleset = s.ruleset;
    a
}

/// The player, with the NKit image the player said yes to restoring, if any ([`restore`]), which
/// is restored in the window before Melee powers on, and the GPU if it was started already.
fn run(args: Args, restore: Option<restore::Pending>, gpu: Option<GpuStart>) -> ExitCode {
    if let Some(path) = &args.settings_shot {
        let gpu = present::Gpu::new();
        let mut panel = front::Panel::new(settings_of(&args), args.disc.clone());
        panel.open = true;
        panel.tab = args.settings_tab;
        // Kept open while the panel is drawn: dropped, it closes the adapter.
        let mut inputs = None;
        if panel.tab == front::Tab::Controllers {
            let inputs = inputs.insert(Inputs::new(args.adapter));
            // The adapter's controllers and its polling rate, once it has reported for a
            // second (three seconds at most, for one that doesn't open).
            if let Some(a) = &inputs.adapter {
                let until = Instant::now() + Duration::from_secs(3);
                let mut since: Option<Instant> = None;
                while Instant::now() < until
                    && since.is_none_or(|t| t.elapsed() < Duration::from_millis(1100))
                {
                    if since.is_none() && a.report_time().is_some() {
                        since = Some(Instant::now());
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
            panel.controllers.devices = inputs.look(&panel.settings.controllers);
            panel.controllers.adapter.clone_from(&inputs.adapter);
        }
        // The meter over the panel as Change disc… restores an NKit image.
        let wait = args.shot_wait.map(|f| {
            let what = if f < restore::WRITING_SHARE {
                restore::RESTORING
            } else {
                restore::CHECKING
            };
            progress::View {
                what: what.get().to_owned(),
                fraction: Some(f),
                cancelable: true,
            }
        });
        let shot = ui::shot(
            &gpu,
            &mut panel,
            wait,
            None,
            args.size,
            std::path::Path::new(path),
        );
        drop(inputs);
        return match shot {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                console::fatal(&format!("{path}: {e}"));
                ExitCode::FAILURE
            }
        };
    }
    sound::set_output(melee_audio::OutputOptions {
        exclusive: args.audio_exclusive,
        device: None,
    });
    present::set_present(args.present);
    present::set_scanned(args.flicker_scan);
    present::set_filters(args.anisotropy, args.filters.clone());
    if let Some(ticks) = args.bench {
        return bench(&args, ticks);
    }
    if args.comm.is_some() && args.hidden {
        return dolphin::run(&args);
    }
    // The console from power-on, with the settings panel: its settings in the command line,
    // and its power-on in the background once the window is up.
    let front = args.front.then(|| {
        let settings = settings_of(&args);
        let mut panel = front::Panel::new(settings, args.disc.clone());
        // Once a day, in release builds, on a thread of its own (`update`).
        panel.update = update::start(panel.settings.update_check);
        Front {
            panel,
            window: None,
        }
    });
    let args = match &front {
        Some(f) => with_settings(args, &f.panel.settings),
        None => args,
    };
    if let Some(f) = &front {
        sound::set_output(f.panel.settings.output());
        sound::set_volume(f.panel.settings.volume);
        sound::set_music(f.panel.settings.music);
        sound::set_early(f.panel.settings.early_sfx);
        present::set_filters(f.panel.settings.anisotropy, f.panel.settings.filters());
    }
    // A command-line console (`--power-on` or `--inputs`) boots on a thread of its own too,
    // using the same renderer hold and per-ruleset startup order as the player's own power-on.
    let cli_console = !args.front && (args.power_on || args.inputs.is_some());
    let cli_ruleset = if cli_console && let Some(path) = &args.inputs {
        match melee_sim::game::inputs::Recording::read(std::path::Path::new(path)) {
            Ok(r) => r.ruleset,
            Err(e) => {
                console::fatal(&e);
                return ExitCode::FAILURE;
            }
        }
    } else {
        args.ruleset
    };
    // Melee powers on from now, while the GPU starts and the window opens (an NKit image to
    // restore first powers on once it's restored).
    let early_boot = match (&front, &restore) {
        (Some(f), None) => Some((
            boot(power_on_args(&args, Some(&f.panel.settings))),
            Instant::now(),
        )),
        (None, None) if cli_console => Some((boot(args.clone()), Instant::now())),
        _ => None,
    };
    let session = if args.front || cli_console {
        None
    } else {
        match dolphin::open(&args).unwrap_or_else(|| Session::open(&args)) {
            Ok(s) => {
                progress::mark("the match loaded");
                Some(s)
            }
            Err(e) => {
                console::fatal(&e);
                return ExitCode::FAILURE;
            }
        }
    };
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut event_loop = {
        let mut b = EventLoop::builder();
        // The player runs on a thread with a deep stack (see `main`), not the process's first.
        #[cfg(windows)]
        winit::platform::windows::EventLoopBuilderExtWindows::with_any_thread(&mut b, true);
        // X11's and Wayland's are one switch; without it winit refuses any thread but the first.
        #[cfg(any(
            target_os = "linux",
            target_os = "dragonfly",
            target_os = "freebsd",
            target_os = "netbsd",
            target_os = "openbsd"
        ))]
        winit::platform::x11::EventLoopBuilderExtX11::with_any_thread(&mut b, true);
        b.build().expect("an event loop")
    };
    progress::mark("the event loop made");
    // On Windows the window opens now, saying Melee is starting, and the player takes it over
    // once the GPU is up; elsewhere it opens then.
    #[cfg(windows)]
    let (gpu, early_window) = match gpu {
        Some(g) => {
            let started = early::wait_for_gpu(&mut event_loop, g, args.fullscreen);
            if started.closed {
                // Closed before the GPU was up: the power-on ends before the player quits.
                if let Some((b, _)) = early_boot {
                    let _ = b.join();
                }
                return ExitCode::SUCCESS;
            }
            (started.gpu, started.window)
        }
        None => (present::Gpu::new(), None),
    };
    #[cfg(not(windows))]
    let (gpu, early_window) = (
        match gpu {
            Some(g) => g.join().unwrap_or_else(|p| std::panic::resume_unwind(p)),
            None => present::Gpu::new(),
        },
        None::<std::sync::Arc<winit::window::Window>>,
    );
    // GL's instance makes a window's surface on Linux and the BSDs (EGL) only on the event loop's
    // display, which didn't exist when the GPU started: there a GL GPU is made again with it.
    #[cfg(not(any(windows, target_os = "macos")))]
    let gpu = if gpu.adapter.get_info().backend == wgpu::Backend::Gl {
        drop(gpu);
        present::Gpu::for_display(Some(Box::new(event_loop.owned_display_handle())))
    } else {
        gpu
    };
    progress::mark(&format!(
        "the GPU ready ({})",
        present::describe(&gpu.adapter)
    ));
    let scan = args.flicker_scan.then(|| flicker::Scan::new(&gpu));
    let mut frames = Frames::new();
    if let Some(s) = &session {
        frames.space.load_dol(&s.dol);
    }
    frames.hsd.widescreen = args.aspect.widescreen();
    cosmetic_frames(&mut frames, &args);
    present::set_aspect(args.aspect.shown);
    // The command line with the settings in it is what the frames and the window start with.
    let displayed =
        (front.as_ref()).map(|f| display::Display::of(&f.panel.settings, present::opengl()));
    let initial_size = early_window.as_ref().map_or(args.size, |w| {
        let s = w.inner_size();
        sync_window_size(args.size, (s.width, s.height))
    });
    let initial_scale = scale_for(args.scale, initial_size, args.aspect);
    let hide_cursor = front.as_ref().is_none_or(|f| f.panel.settings.hide_cursor);
    let mut app = App {
        session,
        early_window,
        booting: None,
        boot_started: Instant::now(),
        next_renderer: None,
        first: None,
        ahead: None,
        meter: None,
        restoring: None,
        meter_drawn: Instant::now(),
        replay: None,
        aside: None,
        front,
        last_image: None,
        note_painter: None,
        frames,
        host_times: monitor::HostTimes::default(),
        gpu,
        renderer: None,
        shown: None,
        inputs: Lent::new(Inputs::new(args.adapter)),
        pad_nav: pad_nav::PadNav::default(),
        motors: [false; 4],
        jit: jit::Scheduler::new(
            Duration::from_secs_f64(1.0 / TICK_RATE),
            args.jit_margin,
            Instant::now(),
        ),
        timing: args.tick_timing,
        margin: args.jit_margin,
        policy: None,
        waits: false,
        grid: None,
        monitor_hz: None,
        guard: timing::Guard::default(),
        vrr: feedback::Vrr::default(),
        vrr_said: None,
        gpu_done: None,
        inflight: VecDeque::new(),
        frame_lead: jit::Lead::new(args.jit_margin, Duration::from_secs_f64(0.5 / TICK_RATE)),
        on_screen: jit::OnScreen::default(),
        rows: VecDeque::new(),
        stats: Stats::default(),
        quit: false,
        ticks: 0,
        max_ticks: args.ticks,
        scale: initial_scale,
        aspect: args.aspect,
        efb_width: args.aspect.efb_width(initial_scale),
        one_thread: args.one_thread,
        msaa: args.msaa,
        fast: args.fast,
        window_size: initial_size,
        alt: false,
        stopped: None,
        last_stop: None,
        session_rec: None,
        started: std::time::SystemTime::now(),
        latency: None,
        delay: melee_input::Delay::new(args.added_delay),
        live: latency::Live::default(),
        overlay: None,
        probe: args.probe_flash.then(probe::Flash::new),
        capture_next: None,
        capture_note: None,
        scan,
        mode: if args.front {
            args.high_refresh
        } else {
            pacing::Mode::Off
        },
        effective_mode: if args.front {
            args.high_refresh
        } else {
            pacing::Mode::Off
        },
        pacer: None,
        paced: paced::Paced::default(),
        hold: jit::Hold::default(),
        loader: None,
        loading: None,
        prediction_failed: false,
        pending: None,
        perf: args.perf_report.as_deref().map(perf::Perf::new),
        specialized: None,
        console_view: None,
        handoff: handoff::Handoff::default(),
        viewer: None,
        viewer_pads: viewer::Pads::default(),
        pads_read: None,
        bar_painter: None,
        script: VecDeque::new(),
        script_from: None,
        leave_asked: false,
        unshown: false,
        ticker: None,
        frame_cpu: jit::Lead::new(
            Duration::from_micros(500),
            Duration::from_secs_f64(0.25 / TICK_RATE),
        ),
        scene_rest: SceneRest::default(),
        snap: Snap::default(),
        displayed,
        rebuild: display::Rebuild::default(),
        still: None,
        redraw: false,
        lose_at: std::env::var("MELEE_LOSE_GPU_AT")
            .ok()
            .and_then(|v| v.parse().ok()),
        hang_at: std::env::var("MELEE_HANG_GPU_AT").ok().and_then(|v| {
            let (op, tick) = v.split_once(':')?;
            Some((melee_gpu::lost::Op::parse(op)?, tick.parse().ok()?))
        }),
        gpu_lost: false,
        failed: false,
        hide_cursor,
        cursor: cursor::CursorVisibility::default(),
        args,
    };
    progress::mark("the controllers opened");
    // A replay from the command line has the viewer's controls.
    app.viewer = app.session.as_ref().and_then(|s| app.viewer_of(s));
    app.start_script();
    app.comm_start();
    // The player's ports and bindings (the Controllers tab's).
    if let Some(f) = &app.front {
        app.inputs.set_config(f.panel.settings.controllers.clone());
    }
    // PhobGCC's processing on the adapter ports it's on for, whether or not the panel shows.
    match &app.front {
        Some(f) => f.panel.phob.apply(app.inputs.adapter.as_deref()),
        None => phob_ui::PhobPanel::default().apply(app.inputs.adapter.as_deref()),
    }
    if let Some(path) = &app.args.latency_log {
        match latency::Log::create(path) {
            Ok(log) => app.latency = Some(log),
            Err(e) => {
                console::fatal(&e);
                return ExitCode::FAILURE;
            }
        }
    }
    present::set_size(app.args.size);
    if app.front.is_some() {
        match (restore, early_boot) {
            (Some(r), _) => app.restore(r, Restored::PowerOn),
            (None, Some((booting, started))) => {
                (app.booting, app.boot_started) = (Some(booting), started);
                app.make_next_renderer(app.args.ruleset);
            }
            (None, None) => app.power_on(),
        }
    } else if let Some((booting, started)) = early_boot {
        (app.booting, app.boot_started) = (Some(booting), started);
        app.make_next_renderer(cli_ruleset);
    }
    // The pipelines the last runs needed, made before the first tick. A replay or a match from
    // the command line has no menus to make the saved specialized pipelines during, so it waits
    // for them before its first frame, a few seconds at most (a cold driver cache can take a
    // minute), and with none saved draws its first frames ahead for theirs ([`ahead`]); the
    // rest are made while the match draws. The window shows the meter meanwhile, the match held
    // until the wait is done ([`App::first`]). On GL nothing is drawn ahead or waited for: no
    // pipeline may be made beside the drawing thread there (`melee_gpu::needs::serial`), and
    // each is made at its draw on that thread.
    if app.session.is_some() && melee_gpu::needs::serial(&app.gpu.device) {
        let r = pipelines::renderer(&app.gpu, app.scale, app.msaa, app.aspect);
        app.renderer = Some(gpu_for(r, app.one_thread, app.fast));
    } else if let Some(session) = app.session.take() {
        let r = pipelines::bare(&app.gpu, app.scale, app.msaa, app.aspect);
        let other = app.gpu.renderer(1, app.msaa, app.aspect);
        let how = (app.one_thread, app.fast);
        // A match's first frames (a replay's, or a match's from the command line), never a
        // console's: a second power-on would record a session of its own. For windowed `-i
        // comm.json`, point `ahead` at the replay the comm file loaded rather than warming the
        // default match.
        let mut ahead_args = app.args.clone();
        if ahead_args.replay.is_none()
            && let Some(p) = &session.cli
        {
            ahead_args.replay = Some(p.comm.current.path.clone());
        }
        let n = if session.is_match() {
            ahead::ticks()
        } else {
            0
        };
        let ahead = ahead::start(r, other, &ahead_args, how, (n, ahead::LOOKAHEAD, true));
        app.first = Some(First { ahead, session });
    }
    let watchdog = present::start_watchdog(&app.gpu, present::saver().clone());
    let r = event_loop.run_app(&mut app);
    // Drop both active and set-aside sessions first so their recordings and in-progress replays
    // save cleanly (and aren't double-saved by `save_all()`) before joining any GPU threads that
    // may be wedged after a driver fault.
    app.session = None;
    let aside_gpu = app.aside.take().map(|a| {
        let Aside {
            session,
            renderer,
            console_view,
            last_image,
            handoff,
            ..
        } = *a;
        drop(session);
        (renderer, console_view, last_image, handoff)
    });
    if app.gpu_lost {
        present::saver().save_all();
    }
    {
        // Only guard teardown as `GpuDrop` when the device is already lost; on a normal quit,
        // `drop_renderer` and `ahead` legitimately wait for in-flight shader/pipeline compiles to
        // finish, while any wedged worker GPU call is still caught by its own guard.
        let _teardown = app
            .gpu_lost
            .then(|| melee_gpu::lost::guard(melee_gpu::lost::Op::GpuDrop));
        // A restore still running stops, its part deleted; so does drawing a match's first frames
        // ahead, rebuilding a renderer, or building replay keyframes.
        app.restoring = None;
        app.first = None;
        app.ahead = None;
        app.viewer = None;
        app.rebuild = display::Rebuild::default();
        app.next_renderer = None;
        // `exiting` ended the presentation feedback while winit's display connection lived; if the
        // loop returned without calling it, the connection is gone now and dropping the feedback's
        // objects would touch freed memory, so it's leaked instead (the process is ending).
        if let Some(s) = &mut app.shown {
            s.forget_feedback();
        }
        app.inputs.close();
        // A power-on still running ends, its session's recordings saved as it goes.
        if let Some(h) = app.booting.take() {
            let _ = h.join();
        }
        app.drop_renderer();
        app.drop_handoff();
        if let Some((renderer, console_view, last_image, handoff)) = aside_gpu {
            if let Some(g) = renderer {
                app.specialized = pipelines::save(&g.into_renderer());
            }
            save_menus(handoff);
            drop(console_view);
            drop(last_image);
        }
        app.console_view = None;
        app.last_image = None;
        app.scan = None;
        app.note_painter = None;
        app.bar_painter = None;
        app.overlay = None;
        // The rows still waiting for their frames' GPU times.
        app.collect_done();
        app.gpu_done = None;
    }
    for r in std::mem::take(&mut app.rows) {
        app.log_tick(r.tick);
    }
    if let Some(p) = &app.perf {
        let untimed = app.gpu.timer.as_ref().map(melee_gpu::GpuTimer::untimed);
        p.finish(&app.perf_config(), untimed, app.specialized.as_deref());
    }
    if let Some(mut log) = app.latency.take() {
        if let Some(s) = &app.shown {
            log.present_mode = format!("{:?}", s.present_mode());
            log.feedback = s
                .feedback()
                .measures_frames()
                .then(|| s.feedback().name())
                .flatten();
        }
        log.display = display_text(app.grid, app.monitor_hz, &app.vrr);
        log.added_delay = app.delay.frames();
        let lead = if app.mode.paced() {
            &app.frame_lead
        } else {
            &app.jit.lead
        };
        log.timing = format!(
            "tick timing {}: {}{}, margin {:.2} ms at the end{}",
            app.timing.key(),
            app.policy.map_or("no ticks", jit::Policy::name),
            app.grid.map_or(String::new(), |g| format!(
                ", refreshes every {:.3} ms",
                g.period.as_secs_f64() * 1000.0
            )),
            lead.margin().as_secs_f64() * 1000.0,
            // Only where frames were measured late on screen ([`jit::OnScreen`]); a GPU miss's
            // refresh left empty is no measurement.
            if lead.screen().is_zero() && app.jit.counts.late_shown == 0 {
                String::new()
            } else {
                format!(
                    ", and {:.2} ms more for frames measured late on screen",
                    lead.screen().as_secs_f64() * 1000.0
                )
            }
        );
        log.counts = app.jit.counts;
        log.finish();
    }
    if let (Some(p), Some(log)) = (&app.probe, &app.args.latency_log) {
        p.write(log);
    }
    if app.gpu_lost {
        // Said with the window gone, which a fullscreen window's message box could be under.
        // Drop every remaining GPU-owning field — including `app.gpu` itself — inside `GpuDrop`
        // before stopping the watchdog so a driver hang during device teardown cannot wedge exit.
        {
            let _teardown = melee_gpu::lost::guard(melee_gpu::lost::Op::GpuDrop);
            app.front = None;
            app.meter = None;
            app.probe = None;
            app.shown = None;
            drop(app);
        }
        drop(watchdog);
        console::fatal(text::Text::GpuLost.get());
        return ExitCode::FAILURE;
    }
    drop(watchdog);
    if app.failed {
        return ExitCode::FAILURE;
    }
    if let Err(e) = r {
        console::fatal(&format!("the window failed: {e}"));
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

/// Whether the run's first frame was shown ([`progress::mark`]).
static FIRST_FRAME: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn main() -> ExitCode {
    progress::launched();
    console::attach();
    // Each panic's place, kept for the bug report.
    report::install_hook();
    // Which build this is, and the folders it keeps (a dev build's are its own).
    eprintln!(
        "{}; settings in {}, caches in {}",
        channel::stamp(),
        settings::folder().display(),
        pipelines::dir().map_or("none".into(), |d| d.display().to_string())
    );
    text::choose(front::Settings::kept_language());
    let mut args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            let usage = usage();
            console::fatal(&if e.is_empty() {
                usage
            } else {
                format!("{e}\n{usage}")
            });
            return ExitCode::from(2);
        }
    };
    let dir = args
        .saves
        .as_ref()
        .map_or_else(saves::dir, std::path::PathBuf::from);
    if let Some(path) = &args.export_save {
        let raw = [".raw", ".card"]
            .iter()
            .any(|x| path.to_lowercase().ends_with(x));
        let bytes = if raw {
            Some(saves::export_raw(&dir))
        } else {
            saves::export_gci(&dir)
        };
        let Some(bytes) = bytes else {
            console::fatal(&format!("{} has no save to export", dir.display()));
            return ExitCode::FAILURE;
        };
        return match std::fs::write(path, bytes) {
            Ok(()) => {
                eprintln!("exported to {path}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                console::fatal(&format!("{path}: {e}"));
                ExitCode::FAILURE
            }
        };
    }
    if args.unlock_all {
        let r = match saves::unlocked(&dir) {
            Some(true) => Ok("everything is unlocked already".to_owned()),
            Some(false) => {
                let now = (power::power_on_clock() / melee_sim::audio::clock::TB_HZ) as u32;
                saves::unlock_all(&dir, now).map(|()| "unlocked everything".to_owned())
            }
            None => Err(format!("{} has no save to unlock", dir.display())),
        };
        return match r {
            Ok(m) => {
                eprintln!("{m}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                console::fatal(&e);
                ExitCode::FAILURE
            }
        };
    }
    if let Some(path) = &args.import_save {
        let r = std::fs::read(path)
            .map_err(|e| e.to_string())
            .and_then(|b| saves::import(&b))
            .and_then(|i| {
                saves::replace(&dir, &i)
                    .map(|()| i)
                    .map_err(|e| e.to_string())
            });
        return match r {
            Ok(i) => {
                eprintln!(
                    "imported {path} into {}: the save and {} snapshots",
                    dir.display(),
                    i.snapshots()
                );
                ExitCode::SUCCESS
            }
            Err(e) => {
                console::fatal(&format!("{path}: {e}"));
                ExitCode::FAILURE
            }
        };
    }
    // The GPU starts beside the launch's dialogs and checks (a benchmark and the panel's
    // screenshot start their own).
    // Slippi Dolphin's command line plays hidden when asked, and when it dumps ([`dolphin`]).
    if args.comm.is_some() {
        args.hidden |= dolphin::dump_config(&args).any();
    }
    let hidden = args.comm.is_some() && args.hidden;
    let gpu = (args.bench.is_none() && args.settings_shot.is_none() && !hidden).then(start_gpu);
    // The disc picker on the main thread, where macOS wants its dialogs. An NKit image the player
    // said yes to restoring is restored in the window, which shows how far it has come.
    let mut restore = None;
    if args.disc.is_empty() && args.settings_shot.is_none() {
        match settings::disc() {
            Some((disc, r)) => (args.disc, restore) = (disc, r),
            None => return ExitCode::SUCCESS,
        }
    } else if args.settings_shot.is_none() {
        // An NKit image named by --disc or SSBM_DISC, restored first as a picked one is.
        let path = std::path::Path::new(&args.disc);
        if matches!(Disc::open(path), Err(melee_data::disc::DiscError::NKit)) {
            let file = path
                .file_name()
                .map_or_else(|| args.disc.clone(), |n| n.to_string_lossy().into_owned());
            match restore::prepare(path, &file) {
                Ok(r) => restore = r,
                Err(None) => return ExitCode::SUCCESS,
                Err(Some(why)) => {
                    console::fatal(&format!("melee-hd can't play {}: {why}", args.disc));
                    return ExitCode::FAILURE;
                }
            }
        }
    }
    progress::mark("the disc chosen");
    // A match or replay the command line asks for opens its window once it has started: its
    // restore prints how far it has come instead.
    if !args.front
        && let Some(r) = restore.take()
        && let Err(why) = r.run_printed()
    {
        let why = why.unwrap_or_else(|| restore::CANCELLED.get().to_owned());
        console::fatal(&format!("melee-hd can't play {}: {why}", args.disc));
        return ExitCode::FAILURE;
    }
    // macOS runs winit's event loop on the process's first thread only, and its dialogs there.
    #[cfg(target_os = "macos")]
    let done = run_on_first_thread(args, restore, gpu);
    // Elsewhere the game gets its stack by running everything on a thread that is itself the
    // event loop's only user.
    #[cfg(not(target_os = "macos"))]
    let done = std::thread::Builder::new()
        .stack_size(GAME_STACK)
        .spawn(move || run(args, restore, gpu))
        .expect("the player's thread")
        .join();
    done.unwrap_or_else(|p| {
        console::fatal(&format!("melee-hd stopped: {}", panic_text(&p)));
        ExitCode::FAILURE
    })
}

/// The player on macOS's first thread, where winit's event loop must run (it refuses any other
/// there, and has no switch for it as on Windows and Linux), on the stack the linker gives that
/// thread: build.rs asks for [`GAME_STACK`] (`-stack_size`), and `tests/mac_stack.rs` reads it
/// back from the executable. A panic is caught as the other systems' thread join catches it.
#[cfg(target_os = "macos")]
fn run_on_first_thread(
    args: Args,
    restore: Option<restore::Pending>,
    gpu: Option<GpuStart>,
) -> std::thread::Result<ExitCode> {
    // SAFETY: both only read the calling thread's attributes.
    let stack = unsafe { libc::pthread_get_stacksize_np(libc::pthread_self()) };
    if stack < GAME_STACK {
        eprintln!(
            "the first thread's stack is {} MiB, less than the game's {} MiB: a deep recursion may overflow it",
            stack >> 20,
            GAME_STACK >> 20
        );
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(args, restore, gpu)))
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    /// Adopting an early fullscreen window syncs `window_size` from `inner_size()` so Auto
    /// internal resolution matches the real display instead of staying stuck at 2x (`1280x960`).
    /// Minimized `(0, 0)` sizes keep the previous non-zero size.
    #[test]
    fn fullscreen_window_size_syncs_auto_scale() {
        let default = (1280, 960);
        assert_eq!(scale_for(0, default, present::Aspect::GAME), 2);
        let qhd = sync_window_size(default, (2560, 1440));
        assert_eq!(qhd, (2560, 1440));
        assert_eq!(scale_for(0, qhd, present::Aspect::GAME), 3);
        let uhd = sync_window_size(default, (3840, 2160));
        assert_eq!(uhd, (3840, 2160));
        assert_eq!(scale_for(0, uhd, present::Aspect::GAME), 5);
        assert_eq!(sync_window_size(qhd, (0, 0)), qhd);
        assert_eq!(sync_window_size(qhd, (1920, 0)), qhd);
    }

    /// `ResetFpMode` always restores `FpMode::Hardware` on normal exit and on panic unwind so
    /// background threads cannot leak `gekko_fp::SLIPPI_THREADS`.
    #[test]
    fn reset_fp_mode_restores_hardware_on_return_and_panic() {
        std::thread::spawn(|| {
            {
                let _fp = ResetFpMode;
                melee_sim::gekko_fp::set_fp_mode(FpMode::Slippi);
                assert_eq!(melee_sim::gekko_fp::fp_mode(), FpMode::Slippi);
            }
            assert_eq!(melee_sim::gekko_fp::fp_mode(), FpMode::Hardware);
            let panicked = std::panic::catch_unwind(|| {
                let _fp = ResetFpMode;
                melee_sim::gekko_fp::set_fp_mode(FpMode::Slippi);
                panic!("simulated worker panic");
            });
            assert!(panicked.is_err());
            assert_eq!(melee_sim::gekko_fp::fp_mode(), FpMode::Hardware);
        })
        .join()
        .expect("fp guard test thread");
    }
}
