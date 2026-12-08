//! Command-line parsing, settings merging, and headless `--bench` / `--bench-paced` runners.
//! Zero `winit` coupling.

use std::process::ExitCode;
use std::time::{Duration, Instant};

use melee_render::blend::Blend;
use melee_render::predict::Cost;
use melee_sim::audio::clock::DiscSpeed;
use melee_sim::game::gm::vs_mode::{GamePrefs, Special};
use melee_sim::game::roster;
use melee_sim::game::special_audit;
use melee_sim::game::state::Ruleset;

use crate::session::{
    Session, fill_back, follow_live, give_snapshot, gpu_for, make_match_frames, prepare_match,
    scale_for,
};
use crate::{
    bench_frames, comm, front, handoff, holds, jit, paced, pacing, pipelines, present, reflex,
    viewer,
};

/// The command line.
#[derive(Clone)]
pub(crate) struct Args {
    pub(crate) disc: String,
    pub(crate) players: Vec<(u8, u8)>,
    pub(crate) stage: u16,
    pub(crate) stocks: u8,
    pub(crate) minutes: u8,
    pub(crate) replay: Option<std::path::PathBuf>,
    pub(crate) adapter: bool,
    /// Writes each tick's latency measures to this CSV, with a summary at exit.
    pub(crate) latency_log: Option<String>,
    /// How frames reach the display.
    pub(crate) present: present::Present,
    /// NVIDIA Reflex low-latency mode (`off`, `on`, or `boost`).
    pub(crate) reflex: reflex::ReflexMode,
    /// Ticks each controller read is held back before the simulation sees it (0: none).
    pub(crate) added_delay: u32,
    /// Fractional sub-frame simulation delay (0.0 to 0.95 frames) for fine CRT latency matching.
    pub(crate) sim_delay: f32,
    /// Takes the audio device in exclusive mode (Windows).
    pub(crate) audio_exclusive: bool,
    /// Uses a native ASIO audio driver (Windows).
    pub(crate) audio_asio: bool,
    /// Mixes the sound but opens no audio device: nothing is heard.
    pub(crate) mute: bool,
    /// Internal: defer opening a host audio output device until [`crate::sound::hand_over`]
    /// transfers an existing session's output (preserves `mute` as the user's preference).
    pub(crate) defer_audio: bool,
    /// Starts with the latency overlay shown (F3 toggles it).
    pub(crate) latency_overlay: bool,
    /// Draws the latency probe's square, white while F9 is held as the ticks read it
    /// ([`crate::probe`]); F9 then never reaches the game.
    pub(crate) probe_flash: bool,
    /// How frames are drawn between ticks.
    pub(crate) high_refresh: pacing::Mode,
    /// How ticks are timed, and the just-in-time tick's margin over its costs.
    pub(crate) tick_timing: jit::Timing,
    pub(crate) jit_margin: Duration,
    /// With `--bench` and Interpolate or Extrapolate, frames drawn a tick (4 for a 240 Hz
    /// display).
    pub(crate) frames_per_tick: u32,
    pub(crate) bench: Option<u32>,
    pub(crate) size: (u32, u32),
    /// Quit after this many ticks.
    pub(crate) ticks: Option<u64>,
    /// The internal resolution, in multiples of the console's 640 by 480 (0: from the
    /// window's size).
    pub(crate) scale: u32,
    /// Saves the last frame the bench draws.
    pub(crate) shot: Option<String>,
    /// The bench's display changes size before these ticks, as a window resized or made
    /// fullscreen does.
    pub(crate) resize_at: Vec<(u32, (u32, u32))>,
    /// The aspect ratio frames are shown at: the game's 73:60, wider (seeing more at the
    /// sides), or 4:3 stretched.
    pub(crate) aspect: present::Aspect,
    /// Slippi's cosmetic codes: the camera drawn without the quakes' shake, and the PAL
    /// version's stock icons (`melee_render::cosmetic`).
    pub(crate) no_screen_shake: bool,
    pub(crate) pal_stock_icons: bool,
    /// Target share of the 640 by 480 EFB width for Fountain of Dreams' reflection and Pokémon
    /// Stadium's text screen, or None for native console sizes.
    pub(crate) fod_reflection_ratio: Option<f32>,
    pub(crate) stadium_screen_ratio: Option<f32>,
    /// Keeps the renderer on the game's thread instead of threads of its own.
    pub(crate) one_thread: bool,
    /// Samples a pixel: 4 for MSAA, 1 as the console draws.
    pub(crate) msaa: u32,
    /// Texture filtering, Supersampling and Sharpening (all off as the console draws).
    pub(crate) anisotropy: melee_gpu::Anisotropy,
    pub(crate) filters: melee_gpu::post::Filters,
    /// Draws with the fast renderer (docs/fast-renderer.md) rather than the exact one.
    pub(crate) fast: bool,
    /// The console from power-on with the settings panel (no match on the command line).
    pub(crate) front: bool,
    /// Draws the settings panel to this PNG and quits, on this tab (`--settings-tab`).
    pub(crate) settings_shot: Option<String>,
    /// The panel's screenshot shows an NKit image's restore this far over it (`--shot-wait`).
    pub(crate) shot_wait: Option<f32>,
    pub(crate) settings_tab: front::Tab,
    /// Borderless fullscreen on the window's monitor.
    pub(crate) fullscreen: bool,
    /// How fast the disc reads, when `--disc-speed` or `settings.txt` says: for console
    /// sessions, [`front::DEFAULT_DISC_SPEED`] (`Fast`) by default; for replays, Slippi's fast
    /// disc speed (`Settings::from_replay`) unless `--disc-speed` was explicitly passed on the
    /// command line (`cli_disc_speed` / `given.disc_speed`); for developer CLI matches, a drive's
    /// pace unless set.
    pub(crate) disc_speed: Option<DiscSpeed>,
    /// Explicit `--disc-speed` passed on the command line, kept separate from the saved
    /// `front::Settings.disc_speed` preference so closing Settings with no edit never mutates
    /// `settings.txt` (and never degrades `FastFlat` into `fast`), and panel/dropped replays
    /// honor the exact same CLI override as direct interactive replay launches.
    pub(crate) cli_disc_speed: Option<DiscSpeed>,
    /// The settings the command line gave, which win over the kept ones.
    pub(crate) given: front::Given,
    /// Scans presented frames for one-frame dropouts and captures them.
    pub(crate) flicker_scan: bool,
    /// Writes the run's frame, GPU and CPU times here when the player quits.
    pub(crate) perf_report: Option<String>,
    /// Frames are drawn for a display of this rate, not the window's monitor's.
    pub(crate) refresh: Option<f64>,
    /// The match's random seed, instead of one from the clock.
    pub(crate) seed: Option<u32>,
    /// Plays a stage or character the command line doesn't offer (`--unfinished-stages`, for
    /// developers): one whose audit isn't done or found code a match can reach unported.
    pub(crate) unfinished_stages: bool,
    /// Saves each match of the player's own under the Slippi ruleset as a Slippi replay
    /// (`--no-record` turns it off); under Vanilla none is saved ([`crate::saves_replays`]).
    pub(crate) record: bool,
    /// Where the replays go: the settings folder's replays folder unless given.
    pub(crate) replays: Option<String>,
    /// Saves the replays compressed, as `.slpz` (`--compress-replays`; off by default).
    pub(crate) compress_replays: bool,
    /// The item frequency and switch a command line's match starts with: items off.
    pub(crate) items: GamePrefs,
    /// The Special Melee mode whose rules the match plays by, if any.
    pub(crate) special: Option<Special>,
    /// Boots the console from power-on into Melee's own menus.
    pub(crate) power_on: bool,
    /// Plays a recorded session (`SSBMINP1`) from power-on, its reads instead of the
    /// controllers.
    pub(crate) inputs: Option<String>,
    /// Where the console's session is recorded: `--record-session FILE`, else a new file in the
    /// sessions folder; none with `--no-session-record`.
    pub(crate) record_session: Option<String>,
    pub(crate) session_record: bool,
    /// The developer setting's debug level for the console's next power-on (0 off, 3 Debug
    /// ROM, 4 Develop): the settings panel's, never a recorded session's or a replay's.
    pub(crate) debug_level: i32,
    /// The saves folder the console's card comes from (`--saves DIR`), else the settings
    /// folder's.
    pub(crate) saves: Option<String>,
    /// Scripted controllers by tick (`--holds`), for play-testing without anyone at them.
    pub(crate) holds: Option<holds::Holds>,
    /// `--viewer-script`: the replay viewer's controls by the seconds from the replay's start.
    pub(crate) viewer_script: Vec<(Duration, viewer::Control)>,
    /// Imports this save or card image into the saves folder and quits (`--import-save`).
    pub(crate) import_save: Option<String>,
    /// Exports the saves folder's save as a `.gci`, or its card as a raw image (`.raw`,
    /// `.card`), and quits (`--export-save`).
    pub(crate) export_save: Option<String>,
    /// Unlocks everything in the saves folder's save and quits (`--unlock-all`).
    pub(crate) unlock_all: bool,
    /// Writes the console's memory card as the session leaves it here (`--card-after`).
    pub(crate) card_after: Option<String>,
    /// The ruleset the console's next power-on runs (`--ruleset`, the panel's Ruleset): never
    /// a recorded session's (its own) or a replay's.
    pub(crate) ruleset: Ruleset,
    /// Uses the player's memory card save under the Slippi ruleset (`--slippi-save` /
    /// `--no-slippi-save`; off by default to match Slippi Dolphin).
    pub(crate) slippi_save: bool,
    /// Slippi Dolphin's playback command line ([`comm`]): the comm file (`-i`), `--cout`,
    /// `--hide-seekbar`, `-b` (accepted: the playback Dolphin doesn't quit at a replay's end
    /// either), the user folder (`-u`) and the dumps' folder and name.
    pub(crate) comm: Option<String>,
    pub(crate) cout: bool,
    pub(crate) hide_seekbar: bool,
    pub(crate) batch: bool,
    pub(crate) user: Option<String>,
    pub(crate) output_dir: Option<String>,
    pub(crate) output_base: Option<String>,
    /// Plays the comm file's replays in no window, as fast as they run, and quits when they
    /// end (`--hidden`, and whenever the user folder turns a dump on: [`crate::dolphin`]).
    pub(crate) hidden: bool,
}

/// The command line's usage, with the characters and stages melee-sim has ported.
pub(crate) fn usage() -> String {
    let names = |keys: Vec<&str>| keys.join("|");
    format!(
        "usage: melee-hd [REPLAY.slp|.slpz] [--p1 NAME] [--p2 NAME] [--p3 NAME] [--p4 NAME] [--stage NAME] [--stocks N] [--minutes N] [--disc ISO] [--replay FILE] [--widescreen | --aspect W:H] [--no-screen-shake] [--pal-stock-icons] [--scale N] [--msaa 4] [--renderer fast|exact] [--one-thread] [--no-adapter] [--mute] [--size WxH] [--fullscreen] [--disc-speed fast|fast-flat|drive] [--bench TICKS [--resize-at TICK:WxH]] [--settings-shot FILE.png [--settings-tab settings|controllers|quick-match|recordings] [--shot-wait FRACTION]]\n\
         characters: {}\n\
         stages: {}\n\
         latency: [--latency-log FILE.csv] [--latency-overlay] [--present mailbox|fifo|immediate] [--reflex off|on|boost] [--added-delay FRAMES] [--audio-exclusive | --audio-asio] [--tick-timing timer|auto|refresh|vrr] [--jit-margin MS] [--probe-flash] (tools/latency-probe's square, white while F9 is held)\n\
         frames: [--high-refresh on|off|interpolate|extrapolate] [--frames-per-tick N (with --bench)]\n\
         filters: [--texture-filtering off|2|4|8|16] [--supersampling off|2|4] [--sharpening off|STRENGTH (0 to 100)] [--screen-filter none|crt|crt-royale|PRESET.slangp]\n\
         debug: [--flicker-scan] captures a presented frame that drops out for one frame\n\
         perf: [--perf-report FILE] [--refresh HZ] [--seed N]\n\
         replays: [--no-record] [--replays DIR] [--compress-replays] each match under the Slippi ruleset is saved to DIR, else to replays in the settings folder, as .slp or compressed as .slpz; Vanilla saves none; --replay FILE (or passing a .slp/.slpz file directly) plays a .slp or a .slpz; [--viewer-script SCRIPT] the replay viewer's controls by the seconds from its start, for testing, as 2:pause,3:step,4:seek=900,6:fast,8:rewind,9:rewind-end\n\
         special melee: [--special MODE] plays by a mode's rules: {}\n\
         developers: [--unfinished-stages] plays a stage or character not offered yet, which can stop mid-match; [--debug-level off|debug-rom|develop] the developer setting's debug level from power-on\n\
         console: [--power-on] boots Melee from power-on into its menus; [--ruleset vanilla|slippi] the ruleset it runs (Slippi's: no debug level; no memory card unless --slippi-save); [--slippi-save | --no-slippi-save] uses the saves folder's memory card under Slippi; [--inputs FILE.inputs] plays a recorded session from power-on (with --bench, headless); [--record-session FILE] [--no-session-record] [--saves DIR] [--holds SCRIPT] (scripted controllers by tick, MONKEY_HOLD's form) [--card-after FILE] (the card as the session leaves it)\n\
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

pub(crate) fn parse_args() -> Result<Args, String> {
    parse_args_os(std::env::args_os().skip(1).collect())
}

/// [`parse_args`] from raw OS arguments without panicking on non-UTF-8 paths (preserving raw
/// `--replay` paths losslessly).
pub(crate) fn parse_args_os(args: Vec<std::ffi::OsString>) -> Result<Args, String> {
    let mut replay_override: Option<std::path::PathBuf> = None;
    let mut utf8_args = Vec::with_capacity(args.len());
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        if arg == "--replay" {
            let path = it.next().ok_or("--replay expects a value")?;
            if replay_override.is_some() {
                return Err(format!(
                    "replay already given before {}",
                    path.to_string_lossy()
                ));
            }
            replay_override = Some(std::path::PathBuf::from(path));
            continue;
        }
        #[cfg(unix)]
        if let Some(rest) =
            std::os::unix::ffi::OsStrExt::as_bytes(arg.as_os_str()).strip_prefix(b"--replay=")
        {
            let rest: &std::ffi::OsStr = std::os::unix::ffi::OsStrExt::from_bytes(rest);
            if replay_override.is_some() {
                return Err(format!(
                    "replay already given before {}",
                    rest.to_string_lossy()
                ));
            }
            replay_override = Some(std::path::PathBuf::from(rest));
            continue;
        }
        match arg.into_string() {
            Ok(s) => utf8_args.push(s),
            Err(raw) => {
                if !raw.to_string_lossy().starts_with('-')
                    && crate::recordings::is_replay(std::path::Path::new(&raw))
                {
                    if replay_override.is_some() {
                        return Err(format!(
                            "replay already given before {}",
                            raw.to_string_lossy()
                        ));
                    }
                    replay_override = Some(std::path::PathBuf::from(raw));
                    continue;
                }
                return Err(format!(
                    "argument is not valid UTF-8: {}",
                    raw.to_string_lossy()
                ));
            }
        }
    }
    parse_args_from_inner(utf8_args, replay_override)
}

/// [`parse_args`] for these arguments.
#[cfg(test)]
pub(crate) fn parse_args_from(args: Vec<String>) -> Result<Args, String> {
    parse_args_from_inner(args, None)
}

fn parse_args_from_inner(
    args: Vec<String>,
    replay_override: Option<std::path::PathBuf>,
) -> Result<Args, String> {
    let mut a = Args {
        disc: std::env::var("SSBM_DISC").unwrap_or_default(),
        players: vec![(2, 0), (2, 1)],
        stage: 32,
        stocks: 4,
        minutes: 8,
        replay: replay_override.clone(),
        adapter: true,
        latency_log: None,
        present: present::Present::Mailbox,
        reflex: reflex::ReflexMode::Off,
        added_delay: 0,
        sim_delay: 0.0,
        audio_exclusive: false,
        audio_asio: false,
        mute: false,
        defer_audio: false,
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
        cli_disc_speed: None,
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
        slippi_save: false,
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
    let mut chosen = replay_override.is_some();
    let mut it = comm::split_long_values(args).into_iter();
    let size = |s: &str| -> Result<(u32, u32), String> {
        let (w, h) = s.split_once('x').ok_or("a size is WxH")?;
        let w = w.parse().map_err(|_| "a width")?;
        let h = h.parse().map_err(|_| "a height")?;
        if w == 0 || h == 0 {
            return Err("a size must be non-zero (WxH)".into());
        }
        Ok((w, h))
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
                let path = value()?;
                if a.replay.is_some() {
                    return Err(format!("replay already given before {path}"));
                }
                a.replay = Some(std::path::PathBuf::from(path));
                chosen = true;
            }
            "--no-adapter" => a.adapter = false,
            "--latency-log" => a.latency_log = Some(value()?),
            "--present" => {
                a.present = present::Present::parse(&value()?)?;
                a.given.present = true;
            }
            "--reflex" => {
                a.reflex = reflex::ReflexMode::parse(&value()?)?;
                a.given.reflex = true;
            }
            "--added-delay" => {
                let f: u32 = value()?.parse().map_err(|_| "--added-delay 0..=15")?;
                if f > melee_input::Delay::MAX_FRAMES {
                    return Err(format!(
                        "--added-delay must be 0..={}",
                        melee_input::Delay::MAX_FRAMES
                    ));
                }
                a.added_delay = f;
                a.given.added_delay = true;
            }
            "--sim-delay" => {
                let f: f32 = value()?.parse().map_err(|_| "--sim-delay 0.0..0.95")?;
                if !f.is_finite() || !(0.0..=crate::crt_feel::MAX_SIM_DELAY).contains(&f) {
                    return Err("--sim-delay 0.0..0.95".into());
                }
                a.sim_delay = crate::crt_feel::snap_sim_delay(f);
                a.given.sim_delay = true;
            }
            "--audio-exclusive" => {
                a.audio_exclusive = true;
                a.audio_asio = false;
                a.given.audio_exclusive = true;
            }
            "--audio-asio" => {
                a.audio_asio = true;
                a.audio_exclusive = false;
                a.given.audio_asio = true;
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
                let d = DiscSpeed::parse(&value()?).ok_or("--disc-speed fast|fast-flat|drive")?;
                a.disc_speed = Some(d);
                a.cli_disc_speed = Some(d);
                a.given.disc_speed = true;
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
                        .filter(|&hz: &f64| hz.is_finite() && (1.0..=1000.0).contains(&hz))
                        .ok_or("--refresh HZ (1 to 1000)")?,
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
            "--slippi-save" => {
                a.slippi_save = true;
                a.given.slippi_save = true;
            }
            "--no-slippi-save" => {
                a.slippi_save = false;
                a.given.slippi_save = true;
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
            other
                if !other.starts_with('-')
                    && crate::recordings::is_replay(std::path::Path::new(&other)) =>
            {
                if a.replay.is_some() {
                    return Err(format!("replay already given before {other}"));
                }
                a.replay = Some(std::path::PathBuf::from(other));
                chosen = true;
            }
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
    if !a.resize_at.is_empty() && a.high_refresh.paced() {
        return Err(
            "--resize-at is not supported with --high-refresh interpolate|extrapolate".into(),
        );
    }
    if let Some(ticks) = a.bench {
        const MAX_BENCH_FRAMES: u32 = 10_000_000;
        let total = ticks.checked_mul(a.frames_per_tick);
        if total.is_none_or(|n| n > MAX_BENCH_FRAMES) {
            return Err(format!(
                "--bench ({ticks}) * --frames-per-tick ({}) exceeds the {MAX_BENCH_FRAMES} frame limit",
                a.frames_per_tick
            ));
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

/// The settings: the kept ones, and over them what the command line gave.
pub(crate) fn settings_of(args: &Args) -> front::Settings {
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
    if g.reflex {
        s.reflex = args.reflex;
    }
    if g.added_delay {
        s.added_delay = args.added_delay;
    }
    if g.sim_delay {
        s.sim_delay = args.sim_delay;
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
    if g.audio_asio && args.audio_asio {
        s.audio_mode = front::AudioMode::Asio;
    } else if g.audio_exclusive {
        s.audio_mode = if args.audio_exclusive {
            front::AudioMode::Exclusive
        } else {
            front::AudioMode::Shared
        };
    }
    if g.ruleset {
        s.ruleset = args.ruleset;
    }
    if g.slippi_save {
        s.slippi_save = args.slippi_save;
    }
    // Keep CLI `--disc-speed` (`args.cli_disc_speed`) separate from saved `s.disc_speed` so
    // closing Settings with no disc-speed edit never overwrites `settings.txt` or degrades
    // `FastFlat` into `fast`.
    s
}

/// Applies the replay disc-speed resolution rule in place for interactive replay launches:
/// an explicit CLI `--disc-speed` override (`cli_disc_speed`) wins; otherwise replay playback
/// clears `disc_speed` / `given.disc_speed` so `Settings::from_replay`'s Slippi fast disc speed
/// is used regardless of the saved console Disc speed setting.
pub(crate) fn apply_replay_disc_speed(args: &mut Args) {
    args.disc_speed = args.cli_disc_speed;
    args.given.disc_speed = args.cli_disc_speed.is_some();
}

/// Builds `Args` for launching a replay via the Recordings panel or drag-and-drop using the
/// exact same CLI `--disc-speed` resolution rule as direct interactive replay launches.
pub(crate) fn replay_launch_args(base: &Args, path: std::path::PathBuf) -> Args {
    let mut args = base.clone();
    args.replay = Some(path);
    args.power_on = false;
    args.inputs = None;
    apply_replay_disc_speed(&mut args);
    args
}

/// The command line with the settings in it.
pub(crate) fn with_settings(mut a: Args, s: &front::Settings) -> Args {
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
    a.reflex = s.reflex;
    a.added_delay = s.added_delay;
    a.sim_delay = s.sim_delay;
    a.high_refresh = s.high_refresh;
    a.tick_timing = s.tick_timing;
    a.jit_margin = Duration::from_secs_f64(f64::from(s.jit_margin) / 1000.0);
    a.record = s.record;
    a.replays = Some(s.replays.clone()).filter(|d| !d.is_empty());
    a.compress_replays = s.compress_replays;
    a.session_record = s.record_sessions;
    a.debug_level = s.debug_level;
    a.audio_exclusive = s.audio_mode == front::AudioMode::Exclusive;
    a.audio_asio = s.audio_mode == front::AudioMode::Asio;
    a.ruleset = s.ruleset;
    a.slippi_save = s.slippi_save;
    a.disc_speed = a.cli_disc_speed.or(Some(s.disc_speed));
    a
}

/// Plays `ticks` ticks headless, drawing each frame and presenting it to an offscreen target
/// of `size`, and reports the time a tick with its frame takes.
pub(crate) fn bench(args: &Args, ticks: u32) -> ExitCode {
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
    let max_dim = gpu.device.limits().max_texture_dimension_2d;
    if args.size.0 > max_dim || args.size.1 > max_dim {
        eprintln!(
            "--size {}x{} exceeds GPU 2D texture limit ({max_dim}x{max_dim})",
            args.size.0, args.size.1
        );
        return ExitCode::FAILURE;
    }
    let _watchdog = present::start_watchdog(&gpu, present::saver().clone());
    let mut target = present::Offscreen::new(&gpu, args.size.0, args.size.1);
    let mut size = args.size;
    let supersampling = args.filters.supersampling;
    let mut scale = scale_for(args.scale, size, args.aspect, supersampling);
    let mut r = pipelines::renderer(&gpu, scale, args.msaa, args.aspect);
    r.xfb_readback = args.shot.is_some();
    let mut renderer = Some(gpu_for(r, args.one_thread, args.fast));
    let mut handoff = handoff::Handoff::default();
    let mut console_view = None;
    let mut last = None;
    let mut frames = make_match_frames(&session.dol, args.aspect, args);
    present::set_aspect(args.aspect.shown);
    let rest = [melee_sim::input::pad::PadStatus::default(); 4];
    let (mut sim, mut draw, mut n, mut ran_ticks) = (Duration::ZERO, Duration::ZERO, 0u32, 0u32);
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
    if session.console.is_some() {
        session.run.game_mut().will_give_snapshot_frames();
    }
    for tick in 0..ticks {
        // A resize: the display's new size at once, the renderer's at the frame after, as the
        // window's.
        for &(_, to) in args.resize_at.iter().filter(|(at, _)| *at == tick) {
            size = to;
            target = present::Offscreen::new(&gpu, size.0, size.1);
            let s = scale_for(args.scale, size, args.aspect, supersampling);
            if s != scale {
                scale = s;
                eprintln!(
                    "tick {tick}: {}x{}, internal resolution {scale}x",
                    size.0, size.1
                );
                let t = Instant::now();
                if let Some(g) = renderer.as_mut() {
                    g.resize_efb(scale, args.aspect.efb_width(scale));
                }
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
        follow_live(
            &mut handoff,
            &mut session,
            &mut frames,
            &mut renderer,
            shape,
            &gpu,
            args.aspect,
            args.one_thread,
            args.shot.is_some(),
            args,
        );
        if tick == 0
            && session.is_match()
            && let Some(g) = renderer.as_mut()
        {
            prepare_match(g, &frames, &session);
        }
        if let Some(pixels) = give_snapshot(&mut console_view, &gpu, &session, &f.draws) {
            session.run.game_mut().give_snapshot_frame(pixels);
        }
        round += t1 - t0;
        if !f.draws.is_empty()
            && let Some(g) = renderer.as_mut()
        {
            // The fast renderer builds the frame as it runs it: all of it in the run's time.
            let (images, ta) = if g.is_fast() {
                let ta = Instant::now();
                let (game, data) = (session.game(), session.data());
                (g.draw(&mut frames, game, data, &f.draws, None), ta)
            } else {
                let fifo = frames.frame(session.game(), session.data(), &f.draws);
                let ta = Instant::now();
                (g.run(&frames.space, session.data(), &fifo, None), ta)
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
        ran_ticks += 1;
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
        sim.as_secs_f64() * 1000.0 / f64::from(ran_ticks.max(1)),
        draw.as_secs_f64() * 1000.0 / f64::from(n.max(1)),
        worst.as_secs_f64() * 1000.0
    );
    if let (Some(path), Some(f)) = (&args.shot, &last) {
        f.save_png(std::path::Path::new(path))
            .unwrap_or_else(|e| eprintln!("{path}: {e}"));
    }
    if let Some(g) = renderer {
        let raw = g.into_renderer();
        pipelines::save_lists_with_prune(&raw, !gpu.lost.lost());
    }
    if let Some(Some(r)) = handoff.into_menus() {
        let raw = r.into_renderer();
        pipelines::save_lists_with_prune(&raw, !gpu.lost.lost());
    }
    if !gpu.lost.lost() {
        pipelines::save_driver_cache(&gpu);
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

/// Result of a tick run beside the previous tick's last frame in [`bench_paced`].
struct BesideTick {
    f: melee_sim::game::vs_match::Frame,
    ended: bool,
    effective: pacing::Mode,
    made: Option<Result<Cost, String>>,
    sim_t: Duration,
    back_t: Duration,
    waited: Duration,
}

/// `--bench` with Interpolate or Extrapolate: plays `ticks` ticks headless through the live
/// player's [`paced::Paced`] / [`paced::Ticker`] / [`paced::Back::fill`] concurrency model and
/// after each draws `--frames-per-tick` frames between it and the tick before (Interpolate) or
/// the next tick predicted (Extrapolate), at t = 0, 1/N ... (N-1)/N, as a display N times faster
/// than the ticks shows them.
fn bench_paced(args: &Args, ticks: u32) -> ExitCode {
    if !args.resize_at.is_empty() {
        eprintln!("--resize-at is not supported with --high-refresh interpolate|extrapolate");
        return ExitCode::FAILURE;
    }
    let mut session = match Session::open(args) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let gpu = present::Gpu::new();
    let max_dim = gpu.device.limits().max_texture_dimension_2d;
    if args.size.0 > max_dim || args.size.1 > max_dim {
        eprintln!(
            "--size {}x{} exceeds GPU 2D texture limit ({max_dim}x{max_dim})",
            args.size.0, args.size.1
        );
        return ExitCode::FAILURE;
    }
    let _watchdog = present::start_watchdog(&gpu, present::saver().clone());
    let mut target = present::Offscreen::new(&gpu, args.size.0, args.size.1);
    let scale = scale_for(
        args.scale,
        args.size,
        args.aspect,
        args.filters.supersampling,
    );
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
    let mut renderer = Some(gpu_for(r, args.one_thread, args.fast));
    let mut handoff = handoff::Handoff::default();
    let mut frames = make_match_frames(&session.dol, args.aspect, args);
    present::set_aspect(args.aspect.shown);
    let rest = [melee_sim::input::pad::PadStatus::default(); 4];
    let per_tick = args.frames_per_tick;
    let extrapolate = args.high_refresh == pacing::Mode::Extrapolate;
    let mut paced = paced::Paced::default();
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
    // By default each tick runs on `paced::Ticker` beside the previous tick's last frame and fills
    // `paced::Back` (copy + Extrapolate prediction in parallel) on that thread, matching
    // `App::tick_beside`. Setting MELEE_BENCH_SERIAL_TICK=1 or MELEE_BENCH_SERIAL_PREDICTION=1
    // runs ticks and predictions serially on this thread before frame 0.
    let serial = std::env::var("MELEE_BENCH_SERIAL_PREDICTION").is_ok_and(|v| v == "1");
    let serial_tick = serial || std::env::var("MELEE_BENCH_SERIAL_TICK").is_ok_and(|v| v == "1");
    let ticker = (!serial_tick).then(paced::Ticker::default);
    let mut next: Option<BesideTick> = None;
    // How long each tick's first frame waited for the tick (and its copy/prediction) beside the
    // previous tick's last frame.
    let mut tick_waits: Vec<Duration> = Vec::with_capacity(ticks as usize);
    let (mut beside_sim, mut copying) = (Duration::ZERO, Duration::ZERO);
    let mut ran_ticks = 0u32;
    let pads_of = |tick: u32| args.holds.as_ref().map_or(rest, |h| h.at(u64::from(tick)));
    for tick in 0..ticks {
        let pads = pads_of(tick);
        // The tick: already run beside the previous tick's last frame, or run here now.
        let (f, ended, effective, made, here, beside, waited) = match next.take() {
            Some(b) => {
                beside_sim += b.sim_t;
                copying += b.back_t;
                tick_waits.push(b.waited);
                (
                    b.f,
                    b.ended,
                    b.effective,
                    b.made,
                    Duration::ZERO,
                    (b.sim_t, b.back_t),
                    b.waited,
                )
            }
            None => {
                let t0 = Instant::now();
                let f = session.tick(pads);
                let sim_t = t0.elapsed();
                let effective = args.high_refresh.for_scene(session.run.is_match_scene());
                let t_back = Instant::now();
                let made = fill_back(&mut paced.back, &session, effective, &f, pads, !serial_tick);
                let back_t = t_back.elapsed();
                (
                    f,
                    session.ended,
                    effective,
                    made,
                    sim_t,
                    (Duration::ZERO, back_t),
                    Duration::ZERO,
                )
            }
        };
        let t1 = Instant::now();
        sim += here + beside.0;
        ran_ticks += 1;
        if let Some(res) = made {
            match res {
                Ok(cost) => {
                    costs.push(cost);
                    ticked.push(here + beside.0 + cost.total());
                }
                Err(why) => eprintln!("the prediction stopped: {why}"),
            }
        }
        let shape = handoff::Shape {
            scale,
            efb_width: args.aspect.efb_width(scale),
            msaa: args.msaa,
            fast: args.fast,
        };
        if follow_live(
            &mut handoff,
            &mut session,
            &mut frames,
            &mut renderer,
            shape,
            &gpu,
            args.aspect,
            args.one_thread,
            args.shot.is_some(),
            args,
        )
        .is_some()
        {
            // Nothing blends or is predicted across the handoff (`paced.back` stays for landing).
            paced.clear();
        }
        if tick == 0
            && session.is_match()
            && let Some(g) = renderer.as_mut()
        {
            prepare_match(g, &frames, &session);
        }
        let has_draws = !f.draws.is_empty();
        if let Some(old) = paced.landed(effective, session.game(), f, t1) {
            session.recycle(old);
        }
        let keep_t = t1.elapsed()
            + if beside.0.is_zero() {
                beside.1
            } else {
                Duration::ZERO
            };
        kept += keep_t;
        if has_draws {
            rendered += 1;
            let tick_parts = (here, keep_t);
            let draw_mode = paced.mode().unwrap_or(effective);
            for k in 0..per_tick {
                let t = k as f32 / per_tick as f32;
                let made_at = melee_gpu::made::Made::now();
                // The next tick (and its `Back::fill` copy + Extrapolate prediction) runs beside
                // the last frame on `paced::Ticker`, matching `App::tick_beside`. Take `back`
                // before borrowing `paced` for `draws`/`shown`.
                let beside_next = ticker
                    .as_ref()
                    .filter(|_| k + 1 == per_tick && tick + 1 < ticks && !ended);
                let mut back = beside_next.map(|_| std::mem::take(&mut paced.back));
                let Some((draws, blend)) = paced.draws(draw_mode, t) else {
                    if let Some(back) = back {
                        paced.back = back;
                    }
                    break;
                };
                let g = renderer.as_mut().expect("the renderer");
                let mut draw = |game: &melee_sim::game::state::Game,
                                data: &melee_data::archive::Archives,
                                blend: Option<Blend<'_>>| {
                    let ta = Instant::now();
                    // The fast renderer builds the frame as it runs it: all of it in the run's
                    // time.
                    let (images, tb) = if g.is_fast() {
                        (g.draw(&mut frames, game, data, draws, blend), ta)
                    } else {
                        let fifo = frames.frame_blended(game, data, draws, blend);
                        let tb = Instant::now();
                        (g.run(&frames.space, data, &fifo, None), tb)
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
                let (ta, tb, tc, submitted, td) = if let (Some(ticker), Some(mut back)) =
                    (beside_next, back.take())
                {
                    let s = paced.shown().expect("the frames' copy");
                    let next_pads = pads_of(tick + 1);
                    let ((nf, next_ended, next_effective, next_made, sim_t, back_t), (times, w)) =
                        ticker.beside(
                            || {
                                let a = Instant::now();
                                let nf = session.tick(next_pads);
                                let b = Instant::now();
                                let next_effective =
                                    args.high_refresh.for_scene(session.run.is_match_scene());
                                let next_made = fill_back(
                                    &mut back,
                                    &session,
                                    next_effective,
                                    &nf,
                                    next_pads,
                                    true,
                                );
                                (
                                    nf,
                                    session.ended,
                                    next_effective,
                                    next_made,
                                    b - a,
                                    b.elapsed(),
                                )
                            },
                            |done| {
                                let times = draw(s.game(), s.data(), Some(blend));
                                let w = Instant::now();
                                done.wait();
                                (times, w.elapsed())
                            },
                        );
                    paced.back = back;
                    next = Some(BesideTick {
                        f: nf,
                        ended: next_ended,
                        effective: next_effective,
                        made: next_made,
                        sim_t,
                        back_t,
                        waited: w,
                    });
                    times
                } else {
                    match paced.shown() {
                        Some(s) => draw(s.game(), s.data(), Some(blend)),
                        None => draw(session.game(), session.data(), Some(blend)),
                    }
                };
                let before_it = if k == 0 { waited } else { Duration::ZERO };
                parts[0] += tb - ta;
                parts[1] += tc - tb;
                parts[2] += td - tc;
                drawing.push(tc - ta);
                presented.push(before_it + (td - ta));
                let first = k == 0;
                let g = renderer.as_ref().expect("the renderer");
                rows.push(bench_frames::Row {
                    tick,
                    k,
                    ahead: before_it,
                    draw: tc - ta,
                    submit: submitted - tc,
                    wait: td - submitted,
                    gpu: None,
                    made: made_at.since(),
                    build: if g.is_fast() {
                        frames.handed_in
                    } else {
                        tb - ta
                    },
                    stream: if g.is_fast() { g.fed() } else { Duration::ZERO },
                    tick_sim: if first { tick_parts.0 } else { Duration::ZERO },
                    tick_keep: if first { tick_parts.1 } else { Duration::ZERO },
                    tick_beside: if first { beside.0 } else { Duration::ZERO },
                    tick_copy: if first { beside.1 } else { Duration::ZERO },
                });
                rows.gpu(&gpu.gpu_times(), usize::from(in_flight));
                recorded.add(&g.record_counts());
            }
        }
        if ended {
            break;
        }
    }
    if let Some(old) = paced.take_latest() {
        session.recycle(old);
    }
    let n = drawing.len();
    let ms = |d: Duration, k: usize| d.as_secs_f64() * 1000.0 / k.max(1) as f64;
    println!(
        "{n} frames, {per_tick} a tick, at {}x{} (internal {scale}x, EFB {}x{}): simulation {:.3} ms a tick, {} {:.3} ms a tick",
        args.size.0,
        args.size.1,
        args.aspect.efb_width(scale),
        480 * scale,
        ms(sim, ran_ticks as usize),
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
            "each tick on a thread of its own beside the tick before's last frame ({n} of {rendered}): the tick {:.3} ms, copy/prediction {:.3} ms; the next frame waited over 0.1 ms for it after {waited}; the wait p50 {:.3} ms, p99 {:.3} ms, max {:.3} ms",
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
    if let Some(g) = renderer.as_ref() {
        if g.records() {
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
        } else if g.is_fast() {
            println!("the frames as the GX stream (MELEE_RENDER_RECORDS=1 builds them as records)");
        }
    }
    print!("{}", rows.report(bench_frames::INTERVAL));
    if let Ok(path) = std::env::var("MELEE_BENCH_FRAMES") {
        std::fs::write(&path, rows.csv()).unwrap_or_else(|e| eprintln!("{path}: {e}"));
    }
    if let (Some(path), Some(f)) = (&args.shot, &last) {
        f.save_png(std::path::Path::new(path))
            .unwrap_or_else(|e| eprintln!("{path}: {e}"));
    }
    if let Some(g) = renderer {
        let raw = g.into_renderer();
        pipelines::save_lists_with_prune(&raw, !gpu.lost.lost());
    }
    if let Some(Some(r)) = handoff.into_menus() {
        let raw = r.into_renderer();
        pipelines::save_lists_with_prune(&raw, !gpu.lost.lost());
    }
    if !gpu.lost.lost() {
        pipelines::save_driver_cache(&gpu);
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Args, String> {
        parse_args_from(args.iter().map(|s| (*s).to_owned()).collect())
    }

    #[test]
    fn zero_size_and_paced_resize_at_are_rejected() {
        for bad in ["0x0", "640x0", "0x480"] {
            assert!(
                parse(&["--size", bad]).is_err(),
                "--size {bad} should be rejected"
            );
            assert!(
                parse(&["--bench", "10", "--resize-at", &format!("5:{bad}")]).is_err(),
                "--resize-at 5:{bad} should be rejected"
            );
        }
        let ok = parse(&["--size", "640x480"]).expect("non-zero size");
        assert_eq!(ok.size, (640, 480));

        for mode in ["interpolate", "extrapolate"] {
            assert!(
                parse(&[
                    "--bench",
                    "10",
                    "--high-refresh",
                    mode,
                    "--resize-at",
                    "5:1920x1080",
                ])
                .is_err(),
                "--resize-at with --high-refresh {mode} should be rejected"
            );
        }
        let ok = parse(&["--bench", "10", "--resize-at", "5:1920x1080"])
            .expect("--resize-at with high-refresh off");
        assert_eq!(ok.resize_at, vec![(5, (1920, 1080))]);
    }

    #[test]
    fn refresh_and_bench_frame_count_bounds_are_enforced() {
        for bad in ["inf", "NaN", "-60", "0", "0.5", "1001", "1e9"] {
            assert!(
                parse(&["--refresh", bad]).is_err(),
                "--refresh {bad} should be rejected"
            );
        }
        assert_eq!(parse(&["--refresh", "240"]).unwrap().refresh, Some(240.0));
        assert!(
            parse(&["--bench", "65536", "--frames-per-tick", "65536"]).is_err(),
            "overflowing bench * frames_per_tick must be rejected"
        );
        assert!(
            parse(&["--bench", "5000000", "--frames-per-tick", "3"]).is_err(),
            "excessive bench frame count must be rejected"
        );
    }

    #[test]
    fn disc_speed_cli_override_and_settings_merge() {
        let bare = parse(&[]).expect("defaults");
        assert_eq!(bare.disc_speed, None);
        assert_eq!(bare.cli_disc_speed, None);
        assert!(!bare.given.disc_speed);

        let drive = parse(&["--disc-speed", "drive"]).expect("--disc-speed drive");
        assert_eq!(drive.disc_speed, Some(DiscSpeed::Drive));
        assert_eq!(drive.cli_disc_speed, Some(DiscSpeed::Drive));
        assert!(drive.given.disc_speed);

        let fast_flat = parse(&["--disc-speed", "fast-flat"]).expect("--disc-speed fast-flat");
        assert_eq!(fast_flat.disc_speed, Some(DiscSpeed::FastFlat));
        assert_eq!(fast_flat.cli_disc_speed, Some(DiscSpeed::FastFlat));
        assert!(fast_flat.given.disc_speed);

        assert!(parse(&["--disc-speed", "bogus"]).is_err());

        // `with_settings` carries the user's saved disc speed into `Args` without setting
        // `given.disc_speed` / `cli_disc_speed`, so replay playback still uses Slippi's Fast speed.
        let saved_drive = front::Settings {
            disc_speed: DiscSpeed::Drive,
            ..front::Settings::default()
        };
        let merged = with_settings(bare, &saved_drive);
        assert_eq!(merged.disc_speed, Some(DiscSpeed::Drive));
        assert_eq!(merged.cli_disc_speed, None);
        assert!(!merged.given.disc_speed);

        // CLI `--disc-speed` stays separate from saved `Settings.disc_speed`: closing Settings
        // with no edit preserves the previously saved console preference (`Drive`) and never
        // degrades `FastFlat` into `fast` in `settings.txt`, while `Args` keeps `FastFlat`.
        let mut settings = front::Settings::default();
        settings.restore("disc-speed = drive\n", &fast_flat.given);
        assert_eq!(settings.disc_speed, DiscSpeed::Drive);
        assert!(settings.save().contains("disc-speed = drive\n"));
        let merged_override = with_settings(fast_flat.clone(), &settings);
        assert_eq!(merged_override.disc_speed, Some(DiscSpeed::FastFlat));
        assert_eq!(merged_override.cli_disc_speed, Some(DiscSpeed::FastFlat));
        assert!(merged_override.given.disc_speed);

        // Direct interactive replay launches and panel/dropped replay launches honor the exact
        // same CLI `--disc-speed` resolution rule across `fast`, `fast-flat`, `drive`, and none.
        for (cli_args, expected_disc, expected_given) in [
            (&[][..], None, false),
            (&["--disc-speed", "fast"][..], Some(DiscSpeed::Fast), true),
            (
                &["--disc-speed", "fast-flat"][..],
                Some(DiscSpeed::FastFlat),
                true,
            ),
            (&["--disc-speed", "drive"][..], Some(DiscSpeed::Drive), true),
        ] {
            let mut direct_args = cli_args.to_vec();
            direct_args.push("direct.slp");
            let mut direct = with_settings(parse(&direct_args).expect("direct"), &saved_drive);
            apply_replay_disc_speed(&mut direct);
            assert_eq!(direct.disc_speed, expected_disc, "direct {cli_args:?}");
            assert_eq!(
                direct.given.disc_speed, expected_given,
                "direct {cli_args:?}"
            );

            let base = with_settings(parse(cli_args).expect("base"), &saved_drive);
            let panel_or_drop = replay_launch_args(&base, std::path::PathBuf::from("drop.slp"));
            assert_eq!(
                panel_or_drop.disc_speed, expected_disc,
                "panel/drop {cli_args:?}"
            );
            assert_eq!(
                panel_or_drop.given.disc_speed, expected_given,
                "panel/drop {cli_args:?}"
            );
        }
    }

    #[test]
    fn reflex_flag_parses_and_merges_with_settings() {
        assert_eq!(parse(&[]).unwrap().reflex, reflex::ReflexMode::Off);
        assert!(!parse(&[]).unwrap().given.reflex);

        for (arg, expected) in [
            ("off", reflex::ReflexMode::Off),
            ("on", reflex::ReflexMode::On),
            ("boost", reflex::ReflexMode::Boost),
        ] {
            let parsed = parse(&["--reflex", arg]).expect("--reflex");
            assert_eq!(parsed.reflex, expected);
            assert!(parsed.given.reflex);

            let settings = settings_of(&parsed);
            assert_eq!(settings.reflex, expected);
            let merged = with_settings(parse(&[]).unwrap(), &settings);
            assert_eq!(merged.reflex, expected);
        }

        assert!(parse(&["--reflex", "turbo"]).is_err());
    }

    #[test]
    fn positional_replay_file_parses_like_replay_flag() {
        let slp = parse(&[r"C:\Replays\Game 2026.slp"]).expect("positional .slp");
        assert_eq!(
            slp.replay.as_deref(),
            Some(std::path::Path::new(r"C:\Replays\Game 2026.slp"))
        );
        assert!(!slp.front);
        assert!(!slp.power_on);

        let slpz = parse(&["--fullscreen", "match.SLPZ", "--scale", "3"])
            .expect("positional .SLPZ with flags");
        assert_eq!(
            slpz.replay.as_deref(),
            Some(std::path::Path::new("match.SLPZ"))
        );
        assert!(slpz.fullscreen);
        assert_eq!(slpz.scale, 3);
        assert!(!slpz.front);

        // Duplicate replays and non-replay positional arguments must still be rejected.
        assert!(parse(&["a.slp", "b.slp"]).is_err());
        assert!(parse(&["--replay", "a.slp", "b.slp"]).is_err());
        assert!(parse(&["a.slp", "--replay", "b.slp"]).is_err());
        assert!(parse(&["notes.txt"]).is_err());
        assert!(parse(&["--bogus.slp"]).is_err());

        // `parse_args_os` itself must also reject duplicate `--replay` options.
        let os = |xs: &[&str]| parse_args_os(xs.iter().map(std::ffi::OsString::from).collect());
        assert!(os(&["--replay", "a.slp", "--replay", "b.slp"]).is_err());
        assert!(os(&["--replay=a.slp", "--replay=b.slp"]).is_err());
        assert!(os(&["--replay", "a.slp", "b.slp"]).is_err());
        assert!(os(&["a.slp", "--replay", "b.slp"]).is_err());
    }
}
