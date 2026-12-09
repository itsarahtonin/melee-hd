//! The player's front end (milestone 5's task 18, Sarah's call of 2026-10-28): melee-hd boots
//! straight into Melee, and the window's only screen of its own is the settings panel, which
//! Escape opens over the game, paused, and closes again. It holds what belongs to this
//! machine and the player rather than the game: the display, the latency, the ruleset Melee
//! starts with, the save's import, export and unlock-all, and recording; matches start from the
//! game's own menus. The panel
//! is egui on the player's own device and window ([`crate::ui`]).
//!
//! The settings are kept in the settings folder's `settings.txt` (`key = value` lines; an
//! older `last-match.txt`, the launcher's, is read when there's none yet), except those the
//! command line gives.
//!
//! The panel has five tabs: Display, Audio & Game, Controllers, Replays (`Tab::Recordings`,
//! [`crate::recordings`]), and Advanced. Quick match ([`crate::quick`]) stays hidden until
//! match start is wired.

use melee_sim::audio::clock::DiscSpeed;
use melee_sim::game::state::Ruleset;

use crate::jit::Timing;
use crate::pacing::Mode;
use crate::present::{Aspect, Present};
use crate::reflex::ReflexMode;
use crate::text::Text;

/// The ruleset a player's Melee starts with until they pick one (design call 2 of
/// `docs/slippi-ruleset.md`): Slippi since the Slippi ruleset's milestone was done (Sarah,
/// 2026-11-22, after the spot check in Slippi Dolphin), Vanilla before. The one place the default
/// is set.
pub const DEFAULT_RULESET: Ruleset = Ruleset::Slippi;

/// The disc speed a player's Melee starts with until they pick one: Slippi Dolphin's fast disc
/// speed (`DiscSpeed::Fast`), cutting console scene loads ~10x while keeping music intact.
pub const DEFAULT_DISC_SPEED: DiscSpeed = DiscSpeed::Fast;

/// The file that keeps the settings.
pub const FILE: &str = "settings.txt";
/// The launcher's file, read once for a settings file that isn't there yet.
const OLD_FILE: &str = "last-match.txt";

/// The settings file's version: none before 2026-11-14's new defaults (just-in-time ticks,
/// high refresh on), which a file without one moves to once ([`Settings::restore`]).
pub const SETTINGS_VERSION: u32 = 2;

/// The widest timing margin, in milliseconds.
pub const MAX_MARGIN_MS: f32 = 8.0;

/// Sharpening's strength until the player picks one, in percent.
pub const DEFAULT_SHARPNESS: u32 = 50;

/// Fountain of Dreams' reflection resolution (% of full 640 by 480 EFB width): native is 12.5%
/// (80 by 60 at 1x), full EFB is 100% (640 by 480 at 1x), default 50% (320 by 240 at 1x).
pub const MIN_FOD_REFLECTION_RES: f32 = 12.5;
pub const MAX_FOD_REFLECTION_RES: f32 = 100.0;
pub const DEFAULT_FOD_REFLECTION_RES: f32 = 50.0;

/// Pokémon Stadium's text screen resolution (% of full 640 by 480 EFB width): native is 39%
/// (250 by 160 at 1x), full aspect-preserving EFB is 94% (600 by 384 at 1x), default 60%.
pub const MIN_STADIUM_SCREEN_RES: u32 = 39;
pub const MAX_STADIUM_SCREEN_RES: u32 = 94;
pub const DEFAULT_STADIUM_SCREEN_RES: u32 = 60;

/// The panel's Display section's warning when the player draws with the software rasterizer
/// `adapter` (`melee_gpu::needs::software`).
pub fn software_warning(adapter: &str) -> String {
    Text::SoftwareWarning.with(&[("adapter", &adapter)])
}

/// What the panel says of a preset that couldn't be loaded, or failed drawing.
pub fn preset_failed(why: &str) -> String {
    Text::PresetFailed.with(&[("why", &why)])
}

/// The notice over the picture when the preset at `path` fails ([`crate::present::PresetNotice`]):
/// its file's name and why, on one line.
pub fn preset_notice(path: &std::path::Path, why: &str) -> String {
    let name = path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    let why = why.split_whitespace().collect::<Vec<_>>().join(" ");
    Text::PresetNotice.with(&[("name", &name), ("why", &why)])
}

/// The Screen filter (task 18 of docs/milestone-7.md; none by default, design call 15): the
/// picture as drawn, the built-in CRT filter, the built-in crt-royale (slang-shaders' preset,
/// `melee_gpu::royale`), or a RetroArch preset (`.slangp`) from the folder the player picked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ScreenFilter {
    #[default]
    None,
    Crt,
    Royale,
    Preset,
}

impl ScreenFilter {
    /// The choices in the panel's order, with their names.
    pub const CHOICES: [(ScreenFilter, Text); 4] = [
        (ScreenFilter::None, Text::ScreenFilterNone),
        (ScreenFilter::Crt, Text::ScreenFilterCrt),
        (ScreenFilter::Royale, Text::ScreenFilterRoyale),
        (ScreenFilter::Preset, Text::ScreenFilterPreset),
    ];

    /// Its key in the settings file and on the command line.
    pub fn key(self) -> &'static str {
        match self {
            ScreenFilter::None => "none",
            ScreenFilter::Crt => "crt",
            ScreenFilter::Royale => "crt-royale",
            ScreenFilter::Preset => "preset",
        }
    }

    pub fn parse(v: &str) -> Option<ScreenFilter> {
        Self::CHOICES.iter().map(|(f, _)| *f).find(|f| f.key() == v)
    }

    pub fn name(self) -> &'static str {
        Self::CHOICES
            .iter()
            .find(|(f, _)| *f == self)
            .map_or("", |(_, n)| n.get())
    }
}

/// The most presets a folder's list holds, the most entries visited during a single scan (so
/// pointing at `C:\` or a home directory cannot stall the UI thread), and the deepest it looks
/// (slang-shaders' own folders are four deep).
const MAX_PRESETS: usize = 10_000;
const MAX_PRESET_VISITS: usize = 50_000;
const MAX_PRESET_DEPTH: usize = 8;

/// The RetroArch presets (`.slangp`) in `folder` and the folders in it, by their paths from it
/// with `/` between folders, sorted.
pub fn presets_in(folder: &std::path::Path) -> Vec<String> {
    fn walk(
        dir: &std::path::Path,
        at: &str,
        depth: usize,
        visited: &mut usize,
        found: &mut Vec<String>,
    ) {
        if found.len() >= MAX_PRESETS || *visited >= MAX_PRESET_VISITS {
            return;
        }
        let Ok(read_dir) = std::fs::read_dir(dir) else {
            return;
        };
        // Charge the visit budget as entries are pulled so parent directories cannot over-collect
        // past `MAX_PRESET_VISITS` before nested scans run.
        let mut entries = Vec::new();
        for e in read_dir.flatten() {
            if *visited >= MAX_PRESET_VISITS {
                break;
            }
            *visited += 1;
            entries.push(e);
        }
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            if found.len() >= MAX_PRESETS {
                return;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            let path = if at.is_empty() {
                name.clone()
            } else {
                format!("{at}/{name}")
            };
            let Ok(kind) = e.file_type() else { continue };
            if kind.is_dir() {
                if depth < MAX_PRESET_DEPTH && !name.starts_with('.') {
                    walk(&e.path(), &path, depth + 1, visited, found);
                }
            } else if std::path::Path::new(&name)
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("slangp"))
            {
                found.push(path);
            }
        }
    }
    let mut found = Vec::new();
    let mut visited = 0;
    walk(folder, "", 0, &mut visited, &mut found);
    found.sort();
    found
}

/// A factor's key in the settings file: `off` for 1, else the number.
fn factor_key(n: u32) -> String {
    if n <= 1 {
        "off".to_owned()
    } else {
        n.to_string()
    }
}

/// [`factor_key`]'s factor, if it's one of `choices`.
fn parse_factor(v: &str, choices: &[u32]) -> Option<u32> {
    let n = if v == "off" { 1 } else { v.parse().ok()? };
    choices.contains(&n).then_some(n)
}

/// A factor's name in the panel: "Off", else "Nx".
fn factor_name(n: u32) -> String {
    if n <= 1 {
        Text::FactorOff.get().to_owned()
    } else {
        Text::Factor.with(&[("n", &n)])
    }
}

/// A just-in-time margin in milliseconds, 0 to [`MAX_MARGIN_MS`].
pub fn parse_margin(v: &str) -> Option<f32> {
    v.parse()
        .ok()
        .filter(|m: &f32| (0.0..=MAX_MARGIN_MS).contains(m))
}

/// How Windows opens the audio output device (Audio advanced -> Audio mode).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AudioMode {
    /// WASAPI shared mode (default).
    #[default]
    Shared,
    /// WASAPI exclusive mode.
    Exclusive,
    /// Native ASIO driver (Windows pro audio interfaces).
    Asio,
}

impl AudioMode {
    /// The choices in the panel's order, with their names and help lines.
    pub const CHOICES: [(AudioMode, Text, Text); 3] = [
        (
            AudioMode::Shared,
            Text::AudioModeShared,
            Text::AudioModeSharedHelp,
        ),
        (
            AudioMode::Exclusive,
            Text::AudioModeExclusive,
            Text::ExclusiveHelp,
        ),
        (
            AudioMode::Asio,
            Text::AudioModeAsio,
            Text::AudioModeAsioHelp,
        ),
    ];

    /// Its key in `settings.txt`.
    pub fn key(self) -> &'static str {
        match self {
            AudioMode::Shared => "shared",
            AudioMode::Exclusive => "exclusive",
            AudioMode::Asio => "asio",
        }
    }

    pub fn parse(v: &str) -> Option<AudioMode> {
        match v {
            "shared" => Some(AudioMode::Shared),
            "exclusive" => Some(AudioMode::Exclusive),
            "asio" => Some(AudioMode::Asio),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        Self::CHOICES
            .iter()
            .find(|(m, _, _)| *m == self)
            .map_or("", |(_, n, _)| n.get())
    }

    pub fn help(self) -> &'static str {
        Self::CHOICES
            .iter()
            .find(|(m, _, _)| *m == self)
            .map_or("", |(_, _, h)| h.get())
    }
}

/// The settings the command line gave, which win over the kept ones.
#[derive(Clone, Copy, Default)]
pub struct Given {
    pub aspect: bool,
    pub fullscreen: bool,
    pub present: bool,
    pub reflex: bool,
    pub added_delay: bool,
    pub sim_delay: bool,
    pub high_refresh: bool,
    pub tick_timing: bool,
    pub jit_margin: bool,
    pub scale: bool,
    pub msaa: bool,
    pub anisotropy: bool,
    pub supersampling: bool,
    pub sharpening: bool,
    pub screen_filter: bool,
    pub renderer: bool,
    pub record: bool,
    pub replays: bool,
    pub compress_replays: bool,
    pub record_sessions: bool,
    pub debug_level: bool,
    pub audio_exclusive: bool,
    pub audio_asio: bool,
    pub ruleset: bool,
    pub slippi_save: bool,
    pub disc_speed: bool,
    pub no_screen_shake: bool,
    pub pal_stock_icons: bool,
}

/// The player's settings.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// The aspect ratio frames are shown at.
    pub aspect: Aspect,
    /// Slippi's cosmetic codes, done in the presentation (`melee_render::cosmetic`): the
    /// camera drawn without the quakes' shake, and the PAL version's stock icons.
    pub no_screen_shake: bool,
    pub pal_stock_icons: bool,
    pub fullscreen: bool,
    /// Hides the OS mouse cursor over the game window during live play (and after 2 s idle in
    /// the replay viewer), keeping it visible when the settings panel is open or unfocused.
    pub hide_cursor: bool,
    /// Pauses Melee while the settings panel is open (off by default: game keeps running behind
    /// the panel while menu inputs stay isolated from gameplay).
    pub pause_on_settings: bool,
    /// The internal resolution's scale: 0 follows the window, else that many times the
    /// console's.
    pub scale: u32,
    /// Four samples a pixel.
    pub msaa: bool,
    /// Texture filtering: anisotropic filtering of textures seen at an angle, in both renderers
    /// (task 17 of docs/milestone-7.md; off by default, design call 15: it changes the picture
    /// from the console's).
    pub anisotropy: melee_gpu::Anisotropy,
    /// Supersampling's factor per side (1, off; 2 or 4): the EFB drawn that many times the
    /// internal resolution and filtered down at the present (off by default, design call 15).
    pub supersampling: u32,
    /// Sharpening at the present, and its strength in percent (off by default, design call 15).
    pub sharpening: bool,
    pub sharpness: u32,
    /// The Screen filter, the present's last pass (task 18; none by default, design call 15),
    /// and for a preset, the folder the player pointed the panel at and the preset's path in
    /// it (`/` between folders).
    pub screen_filter: ScreenFilter,
    pub preset_folder: String,
    pub preset: String,
    /// Fountain of Dreams' water reflection above native 80 by 60, and its target share of full
    /// EFB width in percent (`12.5..=100.0`, default on at 50%).
    pub fod_reflection: bool,
    pub fod_reflection_res: f32,
    /// Pokémon Stadium's jumbotron text screen above native 250 by 160, and its target share of
    /// full EFB width in percent (`39..=94`, default on at 60%).
    pub stadium_screen: bool,
    pub stadium_screen_res: u32,
    /// Draws with the fast renderer (docs/fast-renderer.md) rather than the exact one.
    pub fast_renderer: bool,
    /// High refresh: on is Extrapolate (the panel's toggle); the command line can give
    /// Interpolate, which the file keeps as on.
    pub high_refresh: Mode,
    pub present: Present,
    /// NVIDIA Reflex low-latency mode (`Off`, `On`, or `Boost`; default `On`).
    pub reflex: ReflexMode,
    /// Ticks each controller read is held back.
    pub added_delay: u32,
    /// Fractional sub-frame simulation delay (0.00 to 0.95 frames, step 0.05) for fine CRT
    /// latency tuning.
    pub sim_delay: f32,
    /// User-editable estimated monitor panel processing lag (ms) used by the CRT latency guide;
    /// `None` uses the automatic estimate derived from the detected display refresh rate.
    pub panel_lag_ms: Option<f32>,
    pub tick_timing: Timing,
    /// The just-in-time tick's margin, in milliseconds.
    pub jit_margin: f32,
    /// Saves each VS match as a Slippi replay, to `replays` (empty: the settings folder's).
    pub record: bool,
    pub replays: String,
    /// Saves them compressed, as `.slpz` (design call 12 of docs/milestone-7.md: off by
    /// default; reading is always on).
    pub compress_replays: bool,
    /// Left-clicking the video canvas outside the replay bar toggles pause/play (off by default).
    pub click_video_to_pause: bool,
    /// Draws Slippi-style online display name plates beneath each player's HUD during replay
    /// playback (on by default; presentation-only).
    pub show_player_names: bool,
    /// Records each session from power-on (`session_rec`).
    pub record_sessions: bool,
    /// The developer setting: the debug level Melee's next power-on raises `DbLevel` to
    /// ([`DEBUG_LEVELS`]), 0 for retail's.
    pub debug_level: i32,
    /// The sound's volume in percent, the output device by name (empty: the system's default,
    /// followed as it changes), the optional ASIO driver name, and how Windows opens audio.
    pub volume: u32,
    /// The music's volume within it, in percent (the mix scales the stream's voices).
    pub music: u32,
    pub audio_device: String,
    pub audio_asio_device: String,
    pub audio_mode: AudioMode,
    /// Whether a sound effect starts a mix frame (5 ms) sooner where it can (`Mixer::set_early`).
    pub early_sfx: bool,
    /// The folder the Recordings tab lists (empty: the replays folder).
    pub recordings: String,
    /// The ruleset Melee's next power-on runs (the Game section's Ruleset): Vanilla, or Slippi's
    /// ([`DEFAULT_RULESET`] until picked).
    pub ruleset: Ruleset,
    /// Uses the player's memory card save under the Slippi ruleset (off by default: everything
    /// unlocked and no memory card, matching Slippi Dolphin).
    pub slippi_save: bool,
    /// The disc read pace Melee's next power-on uses (the Game section's Disc speed): Fast
    /// (`DiscSpeed::Fast`, matching Slippi Dolphin's `FastDiscSpeed`, default) or Console
    /// (`DiscSpeed::Drive`, retail GameCube DVD drive pace).
    pub disc_speed: DiscSpeed,
    /// The Controllers tab's: the ports chosen and the bindings changed (`port` and `bindings`
    /// lines, [`melee_input::Config::save`]).
    pub controllers: melee_input::Config,
    /// Low-spec mode (the Display section's switch, [`LOW_SPEC`]): none while it's off; while
    /// it's on, the settings it replaced, each by its key with the value it had in the file's
    /// words (`low-spec-saved` lines), which [`Settings::low_spec_off`] puts back.
    pub low_spec: Option<Vec<(&'static str, String)>>,
    /// Asks GitHub once a day whether a newer release exists, in release builds
    /// ([`crate::update`]; design call 11 of milestone 7: on by default).
    pub update_check: bool,
    /// The panel's language (task 25): Automatic, the system's, by default ([`crate::text`]).
    pub language: crate::text::Choice,
    /// True when `settings.txt` existed at startup but could not be read or decoded as UTF-8, so
    /// [`Settings::keep`] refuses to overwrite the player's file with defaults.
    pub(crate) read_only: bool,
}

/// A setting low-spec mode sets: its key in `settings.txt`, the value it sets in the file's
/// words, what its help line calls what it turns off, and how the setting is read and written
/// in the file's words (`set` refuses a value the file wouldn't take).
pub struct LowSpec {
    pub key: &'static str,
    pub low: &'static str,
    pub what: Text,
    get: fn(&Settings) -> String,
    set: fn(&mut Settings, &str) -> bool,
}

/// What low-spec mode sets (design call 3 of `docs/milestone-7.md`, Sarah 2026-11-27): what
/// costs the most to draw on a weak machine, in the Display section's order. Resolution 1x,
/// Antialiasing off, Texture filtering, Supersampling and Sharpening off (task 17's; Sharpening's
/// strength stays), the fast renderer and High refresh off (no prediction, a frame a tick); the
/// latency settings, the audio and the game are untouched. Task 18's screen filter joins the
/// list, off: an entry here is all that's needed, the help line included.
pub const LOW_SPEC: [LowSpec; 10] = [
    LowSpec {
        key: "scale",
        low: "1",
        what: Text::LowSpecScale,
        get: |s| match s.scale {
            0 => "auto".to_owned(),
            n => n.to_string(),
        },
        set: |s, v| match v {
            "auto" => {
                s.scale = 0;
                true
            }
            v => match v.parse().ok().filter(|n| (1..=8).contains(n)) {
                Some(n) => {
                    s.scale = n;
                    true
                }
                None => false,
            },
        },
    },
    LowSpec {
        key: "msaa",
        low: "off",
        what: Text::LowSpecMsaa,
        get: |s| if s.msaa { "4" } else { "off" }.to_owned(),
        set: |s, v| match v {
            "4" => {
                s.msaa = true;
                true
            }
            "off" | "1" => {
                s.msaa = false;
                true
            }
            _ => false,
        },
    },
    LowSpec {
        key: "texture-filtering",
        low: "off",
        what: Text::LowSpecTextureFiltering,
        get: |s| factor_key(s.anisotropy.samples()),
        set: |s, v| match parse_factor(v, &[1, 2, 4, 8, 16]) {
            Some(n) => {
                s.anisotropy = melee_gpu::Anisotropy::new(n);
                true
            }
            None => false,
        },
    },
    LowSpec {
        key: "supersampling",
        low: "off",
        what: Text::LowSpecSupersampling,
        get: |s| factor_key(s.supersampling),
        set: |s, v| match parse_factor(v, &melee_gpu::post::Filters::SUPERSAMPLING) {
            Some(n) => {
                s.supersampling = n;
                true
            }
            None => false,
        },
    },
    LowSpec {
        key: "sharpening",
        low: "off",
        what: Text::LowSpecSharpening,
        get: |s| if s.sharpening { "on" } else { "off" }.to_owned(),
        set: |s, v| match v {
            "on" | "off" => {
                s.sharpening = v == "on";
                true
            }
            _ => false,
        },
    },
    LowSpec {
        // The filter alone: the preset's folder and path stay for when it's back.
        key: "screen-filter",
        low: "none",
        what: Text::LowSpecScreenFilter,
        get: |s| s.screen_filter.key().to_owned(),
        set: |s, v| match ScreenFilter::parse(v) {
            Some(f) => {
                s.screen_filter = f;
                true
            }
            None => false,
        },
    },
    LowSpec {
        key: "fod-reflection",
        low: "off",
        what: Text::LowSpecFodReflection,
        get: |s| if s.fod_reflection { "on" } else { "off" }.to_owned(),
        set: |s, v| match v {
            "on" | "off" => {
                s.fod_reflection = v == "on";
                true
            }
            _ => false,
        },
    },
    LowSpec {
        key: "stadium-screen",
        low: "off",
        what: Text::LowSpecStadiumScreen,
        get: |s| if s.stadium_screen { "on" } else { "off" }.to_owned(),
        set: |s, v| match v {
            "on" | "off" => {
                s.stadium_screen = v == "on";
                true
            }
            _ => false,
        },
    },
    LowSpec {
        key: "renderer",
        low: "fast",
        what: Text::LowSpecRenderer,
        get: |s| if s.fast_renderer { "fast" } else { "exact" }.to_owned(),
        set: |s, v| match v {
            "fast" | "exact" => {
                s.fast_renderer = v == "fast";
                true
            }
            _ => false,
        },
    },
    LowSpec {
        // The mode by its own name, so a command line's Interpolate comes back as it was.
        key: "high-refresh",
        low: "off",
        what: Text::LowSpecHighRefresh,
        get: |s| s.high_refresh.key().to_owned(),
        set: |s, v| match Mode::parse(v) {
            Ok(m) => {
                s.high_refresh = m;
                true
            }
            Err(_) => false,
        },
    },
];

/// The Low-spec mode switch's help line (the plan's, its list from [`LOW_SPEC`]; proposed
/// 2026-11-28, awaiting Sarah's word).
pub fn low_spec_help() -> String {
    let what: Vec<&str> = LOW_SPEC.iter().map(|l| l.what.get()).collect();
    let list = match what.split_last() {
        Some((last, [])) => (*last).to_owned(),
        Some((last, rest)) => {
            Text::ListLast.with(&[("rest", &rest.join(Text::ListComma.get())), ("last", last)])
        }
        None => String::new(),
    };
    Text::LowSpecHelp.with(&[("list", &list)])
}

/// The developer setting's levels (Sarah, 2026-10-29: Off, Debug ROM and Develop): each
/// `DbLKind`, its name and what it turns on. Levels 1 and 2 only add the title's build date and
/// the disc cache's assertions, which can only stop the game.
pub const DEBUG_LEVELS: [(i32, Text, Text); 3] = [
    (0, Text::DebugOff, Text::DebugOffHelp),
    (3, Text::DebugRom, Text::DebugRomHelp),
    (4, Text::DebugDevelop, Text::DebugDevelopHelp),
];

/// How the Recording section shows Save replays: it follows the ruleset chosen (the Game
/// section's, which Melee's next start runs), as the other next-start settings do, while what
/// saves follows the one Melee runs (`crate::saves_replays`). Whether the box can be changed,
/// its help line, and the note while the two differ.
fn replays_box(chosen: Ruleset, running: Ruleset) -> (bool, Text, Option<Text>) {
    let saves = crate::saves_replays(chosen);
    let help = if saves {
        Text::ReplaysSlippiHelp
    } else {
        Text::ReplaysVanilla
    };
    (
        saves,
        help,
        (chosen != running).then_some(Text::ReplaysNextStart),
    )
}

/// The Game section's rulesets: each, its name and what it is.
pub const RULESETS: [(Ruleset, Text, Text); 2] = [
    (
        Ruleset::Vanilla,
        Text::RulesetVanilla,
        Text::RulesetVanillaHelp,
    ),
    (
        Ruleset::Slippi,
        Text::RulesetSlippi,
        Text::RulesetSlippiHelp,
    ),
];

/// The Game section's disc speeds: each, its name and what it is.
pub const DISC_SPEEDS: [(DiscSpeed, Text, Text); 2] = [
    (
        DiscSpeed::Fast,
        Text::DiscSpeedFast,
        Text::DiscSpeedFastHelp,
    ),
    (
        DiscSpeed::Drive,
        Text::DiscSpeedConsole,
        Text::DiscSpeedConsoleHelp,
    ),
];
/// The Renderer setting's choice's name.
fn renderer_name(fast: bool) -> &'static str {
    if fast {
        Text::RendererFast.get()
    } else {
        Text::RendererExact.get()
    }
}

/// A debug level's line of [`DEBUG_LEVELS`] (Off's for one not offered).
fn debug_level(level: i32) -> (i32, Text, Text) {
    DEBUG_LEVELS
        .into_iter()
        .find(|l| l.0 == level)
        .unwrap_or(DEBUG_LEVELS[0])
}

/// A ruleset's line of [`RULESETS`].
fn ruleset(r: Ruleset) -> (Ruleset, Text, Text) {
    RULESETS
        .into_iter()
        .find(|l| l.0 == r)
        .unwrap_or(RULESETS[0])
}

/// A disc speed's line of [`DISC_SPEEDS`] (Fast's for one not offered in the UI, e.g. FastFlat).
fn disc_speed(d: DiscSpeed) -> (DiscSpeed, Text, Text) {
    DISC_SPEEDS
        .into_iter()
        .find(|l| l.0 == d)
        .unwrap_or(DISC_SPEEDS[0])
}

/// A ruleset as `settings.txt` and `--ruleset` name it.
pub fn ruleset_key(r: Ruleset) -> &'static str {
    match r {
        Ruleset::Vanilla => "vanilla",
        Ruleset::Slippi => "slippi",
    }
}

/// [`ruleset_key`]'s ruleset.
pub fn parse_ruleset(v: &str) -> Option<Ruleset> {
    match v {
        "vanilla" => Some(Ruleset::Vanilla),
        "slippi" => Some(Ruleset::Slippi),
        _ => None,
    }
}

/// A disc speed as `settings.txt` names it (canonical `fast` or `drive`).
pub fn disc_speed_key(d: DiscSpeed) -> &'static str {
    match d {
        DiscSpeed::Drive => "drive",
        DiscSpeed::Fast | DiscSpeed::FastFlat => "fast",
    }
}

/// Effective disc speed that the next Melee power-on will use: once the player explicitly selects
/// a Disc speed in Settings (`disc_speed_edited`), their Settings choice wins; until then, an
/// explicit launch-time `--disc-speed` CLI override (`cli_disc_speed`) takes precedence.
pub const fn next_boot_disc_speed(
    saved: DiscSpeed,
    cli_disc_speed: Option<DiscSpeed>,
    disc_speed_edited: bool,
) -> DiscSpeed {
    if disc_speed_edited {
        saved
    } else {
        match cli_disc_speed {
            Some(cli) => cli,
            None => saved,
        }
    }
}

/// [`disc_speed_key`]'s disc speed (accepts `console` as an alias for `drive`).
pub fn parse_disc_speed(v: &str) -> Option<DiscSpeed> {
    match v {
        "fast" => Some(DiscSpeed::Fast),
        "drive" | "console" => Some(DiscSpeed::Drive),
        _ => None,
    }
}

/// Builds the localized Settings tooltip for NVIDIA Reflex, showing `Active ({backend})` ONLY
/// when the driver actually accepted low-latency sleep mode (`ReflexStatus::Active`), and noting
/// when the driver rejected disabling Reflex after it had been enabled
/// (`ReflexStatus::DisableFailed`).
pub(crate) fn reflex_help_text(status: crate::reflex::ReflexStatus, mode: ReflexMode) -> String {
    match (status, mode) {
        (crate::reflex::ReflexStatus::Active(kind), m) if m.enabled() => match kind.label() {
            Some(backend) => format!(
                "{} {}",
                Text::ReflexHelp.get(),
                Text::ReflexActive.with(&[("backend", &backend)])
            ),
            None => format!(
                "{} {}",
                Text::ReflexHelp.get(),
                Text::ReflexUnavailable.get()
            ),
        },
        (crate::reflex::ReflexStatus::DisableFailed(kind), ReflexMode::Off) => match kind.label() {
            Some(backend) => format!(
                "{} Driver rejected disabling Reflex sleep mode ({backend}); melee-hd stopped calling sleep and markers.",
                Text::ReflexHelp.get(),
            ),
            None => format!(
                "{} Driver rejected disabling Reflex sleep mode; melee-hd stopped calling sleep and markers.",
                Text::ReflexHelp.get(),
            ),
        },
        (crate::reflex::ReflexStatus::Unavailable, _) => format!(
            "{} {}",
            Text::ReflexHelp.get(),
            Text::ReflexUnavailable.get()
        ),
        _ => Text::ReflexHelp.get().to_owned(),
    }
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            aspect: Aspect::GAME,
            no_screen_shake: false,
            pal_stock_icons: false,
            fullscreen: false,
            hide_cursor: true,
            pause_on_settings: false,
            scale: 0,
            msaa: false,
            anisotropy: melee_gpu::Anisotropy::OFF,
            supersampling: 1,
            sharpening: false,
            sharpness: DEFAULT_SHARPNESS,
            screen_filter: ScreenFilter::None,
            preset_folder: String::new(),
            preset: String::new(),
            fod_reflection: true,
            fod_reflection_res: DEFAULT_FOD_REFLECTION_RES,
            stadium_screen: true,
            stadium_screen_res: DEFAULT_STADIUM_SCREEN_RES,
            // The fast renderer by default since 2026-11-20 (Sarah).
            fast_renderer: true,
            // Both on by default since 2026-11-14 (Sarah).
            high_refresh: Mode::Extrapolate,
            present: Present::Mailbox,
            reflex: ReflexMode::Off,
            added_delay: 0,
            sim_delay: 0.0,
            panel_lag_ms: None,
            tick_timing: Timing::Auto,
            jit_margin: (crate::jit::DEFAULT_MARGIN.as_secs_f64() * 1000.0) as f32,
            record: true,
            replays: String::new(),
            compress_replays: false,
            click_video_to_pause: false,
            show_player_names: true,
            record_sessions: true,
            debug_level: 0,
            volume: 100,
            music: 100,
            audio_device: String::new(),
            audio_asio_device: String::new(),
            audio_mode: AudioMode::Shared,
            early_sfx: true,
            recordings: String::new(),
            ruleset: DEFAULT_RULESET,
            slippi_save: false,
            disc_speed: DEFAULT_DISC_SPEED,
            controllers: melee_input::Config::default(),
            low_spec: None,
            update_check: true,
            language: crate::text::Choice::Automatic,
            read_only: false,
        }
    }
}

impl Settings {
    /// The settings as the settings folder keeps them, one `key = value` a line.
    pub fn save(&self) -> String {
        let aspect = match self.aspect {
            a if a.widen => format!("{}:1", a.shown),
            Aspect::STRETCHED => "4:3".to_owned(),
            _ => "73:60".to_owned(),
        };
        let scale = match self.scale {
            0 => "auto".to_owned(),
            n => n.to_string(),
        };
        let present = match self.present {
            Present::Mailbox => "mailbox",
            Present::Fifo => "fifo",
            Present::Immediate => "immediate",
        };
        let on = |b: bool| if b { "on" } else { "off" };
        format!(
            "aspect = {aspect}\nfullscreen = {}\nscale = {scale}\nmsaa = {}\nhigh-refresh = {}\npresent = {present}\nadded-delay = {}\ntick-timing = {}\njit-margin = {}\nrecord = {}\nreplays = {}\nrecord-sessions = {}\ndebug-level = {}\nvolume = {}\nmusic = {}\naudio-device = {}\naudio-exclusive = {}\n",
            self.fullscreen,
            if self.msaa { "4" } else { "off" },
            self.high_refresh.setting(),
            self.added_delay,
            self.tick_timing.key(),
            self.jit_margin,
            on(self.record),
            self.replays,
            on(self.record_sessions),
            match self.debug_level {
                3 => "debug-rom",
                4 => "develop",
                _ => "off",
            },
            self.volume,
            self.music,
            self.audio_device,
            on(self.audio_mode == AudioMode::Exclusive),
        ) + &*format!(
            "audio-mode = {}\naudio-asio-device = {}\nearly-sfx = {}\nrecordings = {}\ncompress-replays = {}\nruleset = {}\nslippi-save = {}\ndisc-speed = {}\nrenderer = {}\nsettings-version = {SETTINGS_VERSION}\n",
            self.audio_mode.key(),
            self.audio_asio_device,
            on(self.early_sfx),
            self.recordings,
            on(self.compress_replays),
            ruleset_key(self.ruleset),
            on(self.slippi_save),
            disc_speed_key(self.disc_speed),
            if self.fast_renderer { "fast" } else { "exact" }
        ) + &*format!(
            "texture-filtering = {}\nsupersampling = {}\nsharpening = {}\nsharpening-strength = {}\n",
            factor_key(self.anisotropy.samples()),
            factor_key(self.supersampling),
            on(self.sharpening),
            self.sharpness,
        ) + &*format!(
            "screen-filter = {}\nscreen-preset-folder = {}\nscreen-preset = {}\n",
            self.screen_filter.key(),
            self.preset_folder,
            self.preset,
        ) + &*format!(
            "fod-reflection = {}\nfod-reflection-resolution = {}\nstadium-screen = {}\nstadium-screen-resolution = {}\n",
            on(self.fod_reflection),
            self.fod_reflection_res,
            on(self.stadium_screen),
            self.stadium_screen_res,
        ) + &*format!(
            "update-check = {}\nlanguage = {}\n",
            on(self.update_check),
            self.language.key()
        ) + &*format!(
            "no-screen-shake = {}\npal-stock-icons = {}\nhide-cursor = {}\npause-on-settings = {}\nclick-video-to-pause = {}\nshow-player-names = {}\nsim-delay = {:.2}\npanel-lag-ms = {}\nreflex = {}\n",
            on(self.no_screen_shake),
            on(self.pal_stock_icons),
            on(self.hide_cursor),
            on(self.pause_on_settings),
            on(self.click_video_to_pause),
            on(self.show_player_names),
            crate::crt_feel::snap_sim_delay(self.sim_delay),
            match self.panel_lag_ms {
                Some(ms) => format!("{:.1}", ms.clamp(0.0, crate::crt_feel::MAX_PANEL_LAG_MS)),
                None => "auto".to_owned(),
            },
            self.reflex.key(),
        ) + &*self.low_spec_lines()
            + &*self.controllers.save()
    }

    /// Low-spec mode's lines: whether it's on, and while it is, each setting it replaced.
    fn low_spec_lines(&self) -> String {
        let on = if self.low_spec.is_some() { "on" } else { "off" };
        let mut lines = format!("low-spec = {on}\n");
        for (key, was) in self.low_spec.iter().flatten() {
            lines += &format!("low-spec-saved = {key} = {was}\n");
        }
        lines
    }

    /// Low-spec mode on: each of [`LOW_SPEC`]'s settings to its low value, what it replaced
    /// kept (a setting already there keeps nothing). Already on, nothing changes.
    pub fn low_spec_on(&mut self) {
        if self.low_spec.is_some() {
            return;
        }
        let mut saved = Vec::new();
        for l in &LOW_SPEC {
            let was = (l.get)(self);
            if was != l.low {
                (l.set)(self, l.low);
                saved.push((l.key, was));
            }
        }
        self.low_spec = Some(saved);
    }

    /// Low-spec mode off: what it replaced back, except a setting the player changed while it
    /// was on, which keeps the player's change (design call 3). A setting still at its low
    /// value counts as unchanged, even one changed and changed back. Already off, nothing
    /// changes.
    pub fn low_spec_off(&mut self) {
        let Some(saved) = self.low_spec.take() else {
            return;
        };
        for (key, was) in saved {
            if let Some(l) = LOW_SPEC.iter().find(|l| l.key == key)
                && (l.get)(self) == l.low
            {
                (l.set)(self, &was);
            }
        }
    }

    /// Target EFB width ratio for Fountain of Dreams' reflection, or None for native 80 by 60.
    pub fn fod_reflection_ratio(&self) -> Option<f32> {
        self.fod_reflection
            .then_some(self.fod_reflection_res / 100.0)
    }

    /// Target EFB width ratio for Pokémon Stadium's text screen, or None for native 250 by 160.
    pub fn stadium_screen_ratio(&self) -> Option<f32> {
        self.stadium_screen
            .then_some(self.stadium_screen_res as f32 / 100.0)
    }

    /// The present's filters these settings ask for.
    pub fn filters(&self) -> melee_gpu::post::Filters {
        melee_gpu::post::Filters {
            supersampling: self.supersampling,
            sharpening: self.sharpening.then_some(self.sharpness),
            screen: match self.screen_filter {
                ScreenFilter::None => melee_gpu::post::Screen::None,
                ScreenFilter::Crt => melee_gpu::post::Screen::Crt,
                ScreenFilter::Royale => {
                    melee_gpu::post::Screen::Royale(crate::pipelines::presets_dir())
                }
                // A preset not yet picked leaves the picture as it is.
                ScreenFilter::Preset => self.preset_path().map_or(
                    melee_gpu::post::Screen::None,
                    melee_gpu::post::Screen::Preset,
                ),
            },
        }
    }

    /// The preset picked, in the folder picked: none until both are.
    pub fn preset_path(&self) -> Option<std::path::PathBuf> {
        (!self.preset_folder.is_empty() && !self.preset.is_empty())
            .then(|| std::path::Path::new(&self.preset_folder).join(&self.preset))
    }

    /// How the sound's output device is opened.
    pub fn output(&self) -> melee_audio::OutputOptions {
        match self.audio_mode {
            AudioMode::Shared => melee_audio::OutputOptions {
                exclusive: false,
                asio: false,
                device: Some(self.audio_device.clone()).filter(|d| !d.is_empty()),
            },
            AudioMode::Exclusive => melee_audio::OutputOptions {
                exclusive: true,
                asio: false,
                device: Some(self.audio_device.clone()).filter(|d| !d.is_empty()),
            },
            AudioMode::Asio => melee_audio::OutputOptions {
                exclusive: false,
                asio: true,
                device: Some(self.audio_asio_device.clone()).filter(|d| !d.is_empty()),
            },
        }
    }

    /// Takes back what [`Settings::save`] kept, except what the command line gave; a line
    /// missing or unreadable leaves its setting as it is.
    pub fn restore(&mut self, text: &str, given: &Given) {
        let mut versioned = false;
        let (mut old_timer, mut old_off) = (false, false);
        let mut audio_mode_seen = false;
        let audio_mode_given = given.audio_exclusive || given.audio_asio;
        // The controllers' lines replace what's set, all together.
        let mut controllers = melee_input::Config::default();
        let mut any_controllers = false;
        // Low-spec mode's lines, together: whether it's on, and what it replaced.
        let (mut low_spec, mut low_saved) = (None, Vec::new());
        let on = |v: &str| match v {
            "on" => Some(true),
            "off" => Some(false),
            _ => None,
        };
        for line in text.lines() {
            let Some((key, v)) = line.split_once('=') else {
                continue;
            };
            let v = v.trim();
            match key.trim() {
                "aspect" if !given.aspect => {
                    if let Ok(a) = Aspect::parse(v) {
                        self.aspect = a;
                    }
                }
                "no-screen-shake" if !given.no_screen_shake => {
                    if let Some(b) = on(v) {
                        self.no_screen_shake = b;
                    }
                }
                "pal-stock-icons" if !given.pal_stock_icons => {
                    if let Some(b) = on(v) {
                        self.pal_stock_icons = b;
                    }
                }
                "fullscreen" if !given.fullscreen => {
                    if let Ok(f) = v.parse() {
                        self.fullscreen = f;
                    }
                }
                "hide-cursor" => {
                    if let Some(b) = on(v) {
                        self.hide_cursor = b;
                    }
                }
                "pause-on-settings" => {
                    if let Some(b) = on(v) {
                        self.pause_on_settings = b;
                    }
                }
                "click-video-to-pause" => {
                    if let Some(b) = on(v) {
                        self.click_video_to_pause = b;
                    }
                }
                "show-player-names" => {
                    if let Some(b) = on(v) {
                        self.show_player_names = b;
                    }
                }
                "scale" if !given.scale => {
                    if v == "auto" {
                        self.scale = 0;
                    } else if let Some(n) = v.parse().ok().filter(|n| (1..=8).contains(n)) {
                        self.scale = n;
                    }
                }
                "msaa" if !given.msaa => match v {
                    "4" => self.msaa = true,
                    "off" | "1" => self.msaa = false,
                    _ => {}
                },
                "texture-filtering" if !given.anisotropy => {
                    if let Some(n) = parse_factor(v, &[1, 2, 4, 8, 16]) {
                        self.anisotropy = melee_gpu::Anisotropy::new(n);
                    }
                }
                "supersampling" if !given.supersampling => {
                    if let Some(n) = parse_factor(v, &melee_gpu::post::Filters::SUPERSAMPLING) {
                        self.supersampling = n;
                    }
                }
                "sharpening" if !given.sharpening => {
                    if let Some(b) = on(v) {
                        self.sharpening = b;
                    }
                }
                "sharpening-strength" if !given.sharpening => {
                    if let Some(n) = v.parse().ok().filter(|n| *n <= 100) {
                        self.sharpness = n;
                    }
                }
                "screen-filter" if !given.screen_filter => {
                    if let Some(f) = ScreenFilter::parse(v) {
                        self.screen_filter = f;
                    }
                }
                "screen-preset-folder" if !given.screen_filter => {
                    v.clone_into(&mut self.preset_folder)
                }
                "screen-preset" if !given.screen_filter => v.clone_into(&mut self.preset),
                "fod-reflection" => {
                    if let Some(b) = on(v) {
                        self.fod_reflection = b;
                    }
                }
                "fod-reflection-resolution" => {
                    if let Some(p) = v.parse::<f32>().ok().filter(|p| {
                        p.is_finite()
                            && (MIN_FOD_REFLECTION_RES..=MAX_FOD_REFLECTION_RES).contains(p)
                    }) {
                        self.fod_reflection_res = p;
                    }
                }
                "stadium-screen" => {
                    if let Some(b) = on(v) {
                        self.stadium_screen = b;
                    }
                }
                "stadium-screen-resolution" => {
                    if let Some(p) = v
                        .parse::<u32>()
                        .ok()
                        .filter(|p| (MIN_STADIUM_SCREEN_RES..=MAX_STADIUM_SCREEN_RES).contains(p))
                    {
                        self.stadium_screen_res = p;
                    }
                }
                "renderer" if !given.renderer => match v {
                    "fast" => self.fast_renderer = true,
                    "exact" => self.fast_renderer = false,
                    _ => {}
                },
                "high-refresh" if !given.high_refresh => {
                    if let Some(m) = Mode::from_setting(v) {
                        self.high_refresh = m;
                    }
                    old_off = v == "off";
                }
                "present" if !given.present => {
                    if let Ok(p) = Present::parse(v) {
                        self.present = p;
                    }
                }
                "reflex" if !given.reflex => {
                    if let Ok(r) = ReflexMode::parse(v) {
                        self.reflex = r;
                    }
                }
                "added-delay" if !given.added_delay => {
                    if let Some(n) = v.parse().ok().filter(|n| *n <= 15) {
                        self.added_delay = n;
                    }
                }
                "sim-delay" if !given.sim_delay => {
                    if let Ok(f) = v.parse::<f32>()
                        && f.is_finite()
                        && (0.0..=crate::crt_feel::MAX_SIM_DELAY).contains(&f)
                    {
                        self.sim_delay = crate::crt_feel::snap_sim_delay(f);
                    }
                }
                "panel-lag-ms" => {
                    if v == "auto" {
                        self.panel_lag_ms = None;
                    } else if let Ok(ms) = v.parse::<f32>()
                        && ms.is_finite()
                        && (0.0..=crate::crt_feel::MAX_PANEL_LAG_MS).contains(&ms)
                    {
                        self.panel_lag_ms = Some((ms * 2.0).round() / 2.0);
                    }
                }
                "tick-timing" if !given.tick_timing => {
                    if let Ok(t) = Timing::parse(v) {
                        self.tick_timing = t;
                    }
                    old_timer = v == "timer";
                }
                "settings-version" => versioned = true,
                "jit-margin" if !given.jit_margin => {
                    if let Some(m) = parse_margin(v) {
                        self.jit_margin = m;
                    }
                }
                "record" if !given.record => {
                    if let Some(b) = on(v) {
                        self.record = b;
                    }
                }
                "replays" if !given.replays => self.replays = v.to_owned(),
                "compress-replays" if !given.compress_replays => {
                    if let Some(b) = on(v) {
                        self.compress_replays = b;
                    }
                }
                "record-sessions" if !given.record_sessions => {
                    if let Some(b) = on(v) {
                        self.record_sessions = b;
                    }
                }
                "debug-level" if !given.debug_level => match v {
                    "off" => self.debug_level = 0,
                    "debug-rom" => self.debug_level = 3,
                    "develop" => self.debug_level = 4,
                    _ => {}
                },
                "volume" => {
                    if let Some(n) = v.parse().ok().filter(|n| *n <= 100) {
                        self.volume = n;
                    }
                }
                "music" => {
                    if let Some(n) = v.parse().ok().filter(|n| *n <= 100) {
                        self.music = n;
                    }
                }
                "audio-device" => self.audio_device = v.to_owned(),
                "audio-asio-device" => self.audio_asio_device = v.to_owned(),
                "audio-mode" if !audio_mode_given => {
                    if let Some(m) = AudioMode::parse(v) {
                        self.audio_mode = m;
                        audio_mode_seen = true;
                    }
                }
                "audio-exclusive" if !audio_mode_given && !audio_mode_seen => {
                    if let Some(b) = on(v) {
                        self.audio_mode = if b {
                            AudioMode::Exclusive
                        } else {
                            AudioMode::Shared
                        };
                    }
                }
                "early-sfx" => {
                    if let Some(b) = on(v) {
                        self.early_sfx = b;
                    }
                }
                "recordings" => self.recordings = v.to_owned(),
                "update-check" => {
                    if let Some(b) = on(v) {
                        self.update_check = b;
                    }
                }
                "language" => {
                    if let Some(l) = crate::text::Choice::parse(v) {
                        self.language = l;
                    }
                }
                "ruleset" if !given.ruleset => {
                    if let Some(r) = parse_ruleset(v) {
                        self.ruleset = r;
                    }
                }
                "slippi-save" if !given.slippi_save => {
                    if let Some(b) = on(v) {
                        self.slippi_save = b;
                    }
                }
                "disc-speed" => {
                    if let Some(d) = parse_disc_speed(v) {
                        self.disc_speed = d;
                    }
                }
                "low-spec" => low_spec = on(v).or(low_spec),
                "low-spec-saved" => {
                    // `KEY = VALUE`, kept as the setting reads it back; one it wouldn't take is
                    // dropped.
                    let (k, was) = v.split_once('=').unwrap_or((v, ""));
                    let mut read = Settings::default();
                    if let Some(l) = LOW_SPEC.iter().find(|l| l.key == k.trim())
                        && (l.set)(&mut read, was.trim())
                    {
                        low_saved.retain(|(k, _)| *k != l.key);
                        low_saved.push((l.key, (l.get)(&read)));
                    }
                }
                key => any_controllers |= controllers.restore_line(key, v),
            }
        }
        if any_controllers {
            self.controllers = controllers;
        }
        if let Some(on) = low_spec {
            self.low_spec = on.then_some(low_saved);
        }
        // Settings kept before 2026-11-14 (no version) hold the old defaults in every key, as
        // every save writes them all: the fixed timer and high refresh off move to the new
        // defaults once. The version written from now on keeps a player's later choice.
        if !versioned {
            if old_timer {
                self.tick_timing = Timing::Auto;
            }
            if old_off {
                self.high_refresh = Mode::Extrapolate;
            }
        }
    }

    /// The kept settings over `self`, but what the command line gave.
    pub fn load(&mut self, given: &Given) {
        match crate::settings::read_checked(FILE) {
            crate::settings::ReadFile::Found(text) => {
                self.read_only = false;
                self.restore(&text, given);
            }
            crate::settings::ReadFile::Missing => {
                if let Some(text) = crate::settings::read(OLD_FILE) {
                    self.restore(&text, given);
                }
            }
            crate::settings::ReadFile::Error(err) => {
                eprintln!(
                    "couldn't read {FILE} ({err}): starting with defaults and leaving the file untouched"
                );
                self.read_only = true;
            }
        }
    }

    /// The language the settings folder keeps, for what's said before the settings are read
    /// (the disc's dialogs at start). Reads silently so an unreadable `settings.txt` is logged once
    /// during [`Settings::load`].
    pub fn kept_language() -> crate::text::Choice {
        let mut s = Settings::default();
        match crate::settings::read_checked(FILE) {
            crate::settings::ReadFile::Found(text) => s.restore(&text, &Given::default()),
            crate::settings::ReadFile::Missing => {
                if let crate::settings::ReadFile::Found(text) =
                    crate::settings::read_checked(OLD_FILE)
                {
                    s.restore(&text, &Given::default());
                }
            }
            crate::settings::ReadFile::Error(_) => {}
        }
        s.language
    }

    /// Keeps the settings in the settings folder. If startup couldn't read `settings.txt`, re-checks
    /// whether the file has been removed (`Missing`) before writing; if the file is still unreadable
    /// or has since become readable again (`Found`), leaves it untouched so in-memory defaults
    /// never overwrite a user's existing settings and returns a short user-visible warning.
    pub fn keep(&mut self) -> Option<String> {
        if self.read_only {
            match crate::settings::read_checked(FILE) {
                crate::settings::ReadFile::Missing => {
                    self.read_only = false;
                }
                crate::settings::ReadFile::Found(_) => {
                    eprintln!(
                        "skipping {FILE} write because startup ran with defaults while {FILE} was temporarily unreadable"
                    );
                    return Some(format!(
                        "Settings were not saved: {FILE} was unreadable at startup and is readable again; restart melee-hd to load it."
                    ));
                }
                crate::settings::ReadFile::Error(err) => {
                    eprintln!(
                        "skipping {FILE} write because existing file still cannot be read ({err})"
                    );
                    return Some(format!(
                        "Settings were not saved: could not read existing {FILE} ({err})."
                    ));
                }
            }
        }
        crate::settings::write(FILE, &self.save());
        None
    }

    /// The folder the Recordings tab lists: the one picked, else the replays folder, where the
    /// player saves its matches.
    pub fn recordings_folder(&self) -> std::path::PathBuf {
        match (self.recordings.as_str(), self.replays.as_str()) {
            ("", "") => crate::recording::default_dir(),
            ("", r) => r.into(),
            (f, _) => f.into(),
        }
    }
}

/// What the panel asks the player to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Resume,
    Restart,
    Quit,
    ChangeDisc,
    Import,
    Export,
    UnlockAll,
    ReportBug,
    /// Plays the replay the Recordings tab chose.
    Play,
    /// Ends the replay playing and goes back to Melee.
    BackToMelee,
    /// Picks the folder the Recordings tab lists, or goes back to the replays folder.
    ChooseFolder,
    ReplaysFolder,
    /// Picks the folder the player saves matches' replays to.
    ChooseReplaysFolder,
    /// Picks the folder the Screen filter's presets are listed from.
    ChoosePresetFolder,
    /// The replay viewer's controls under the replay playing ([`crate::viewer`]).
    Viewer(crate::viewer::Control),
    /// The user confirmed the pending in-panel confirmation prompt ([`Panel::take_confirm`]).
    ConfirmAccepted,
}

/// Which restart-triggering operation a pending in-panel confirmation will execute.
pub enum ConfirmKind {
    Restart,
    UnlockAll,
    Import(crate::saves::Import),
    ChangeDisc(String),
}

/// An in-panel confirmation prompt rendered inside the settings UI so fullscreen windows never
/// obscure a native OS modal dialog behind the swapchain.
pub struct Confirm {
    pub question: String,
    pub yes: String,
    pub kind: ConfirmKind,
}

/// What the Recordings tab shows of the replay viewer, while a replay plays.
#[derive(Clone)]
pub struct ViewerView {
    pub paused: bool,
    pub speed: crate::viewer::Speed,
    /// Where the replay is (a seek's target while one runs).
    pub position: crate::viewer::Position,
    /// Tier 1 match summary and stock-loss timeline for the active replay.
    pub stats: Option<std::sync::Arc<melee_slippi::stats::MatchStats>>,
}

/// High-level display quality preset, mapping onto [`Settings::low_spec_on`] and
/// [`Settings::low_spec_off`] without changing `settings.txt`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QualityPreset {
    Default,
    LowSpec,
    Custom,
}

impl Settings {
    /// Which quality preset the current graphics settings correspond to.
    pub fn quality_preset(&self) -> QualityPreset {
        if self.low_spec.is_some() && LOW_SPEC.iter().all(|l| (l.get)(self) == l.low) {
            return QualityPreset::LowSpec;
        }
        let def = Settings::default();
        if self.low_spec.is_none() && LOW_SPEC.iter().all(|l| (l.get)(self) == (l.get)(&def)) {
            return QualityPreset::Default;
        }
        QualityPreset::Custom
    }

    /// Switches to `preset`, preserving [`Settings::low_spec_on`] and [`Settings::low_spec_off`].
    pub fn set_quality_preset(&mut self, preset: QualityPreset) {
        match preset {
            QualityPreset::LowSpec => {
                if self.low_spec.is_none() {
                    self.low_spec_on();
                } else {
                    for l in &LOW_SPEC {
                        (l.set)(self, l.low);
                    }
                }
            }
            QualityPreset::Default => {
                if self.low_spec.is_some() {
                    self.low_spec_off();
                }
                let def = Settings::default();
                for l in &LOW_SPEC {
                    let v = (l.get)(&def);
                    (l.set)(self, &v);
                }
            }
            QualityPreset::Custom => {
                if self.low_spec.is_some() {
                    self.low_spec_off();
                }
            }
        }
    }
}

/// The panel's tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Tab {
    #[default]
    Display,
    AudioGame,
    Controllers,
    Recordings,
    Advanced,
    #[allow(dead_code)]
    QuickMatch,
    /// A custom top-level tab registered by an [`crate::ext::Extension`].
    Extension(&'static str),
}

impl Tab {
    /// Legacy alias kept so callers referencing `Tab::Settings` continue to compile.
    #[allow(non_upper_case_globals)]
    pub const Settings: Tab = Tab::Display;

    /// The visible top tabs in order, with their names.
    pub const ALL: [(Tab, Text); 5] = [
        (Tab::Display, Text::TabDisplay),
        (Tab::AudioGame, Text::TabAudioGame),
        (Tab::Controllers, Text::TabControllers),
        (Tab::Recordings, Text::TabRecordings),
        (Tab::Advanced, Text::TabAdvanced),
    ];

    /// A tab by the name `--settings-tab` takes.
    pub fn parse(v: &str) -> Result<Tab, String> {
        match v {
            "display" | "settings" => Ok(Tab::Display),
            "audio-game" | "audio" => Ok(Tab::AudioGame),
            "controllers" => Ok(Tab::Controllers),
            "replays" | "recordings" => Ok(Tab::Recordings),
            "advanced" => Ok(Tab::Advanced),
            "quick-match" => Ok(Tab::QuickMatch),
            _ => Err(format!(
                "unknown tab {v} (display, audio-game, controllers, replays or advanced)"
            )),
        }
    }
}

/// Contextual help collected during a panel frame for the docked description bar.
#[derive(Clone, Default)]
struct ContextHelp {
    hover: Option<String>,
    focus: Option<String>,
}

fn context_help_id() -> egui::Id {
    egui::Id::new("melee-hd context help")
}

fn clear_context_help(ctx: &egui::Context) {
    ctx.data_mut(|d| d.insert_temp(context_help_id(), ContextHelp::default()));
}

pub(crate) fn record_context_help(ctx: &egui::Context, hovered: bool, focused: bool, help: &str) {
    if !hovered && !focused {
        return;
    }
    ctx.data_mut(|d| {
        let entry = d.get_temp_mut_or_default::<ContextHelp>(context_help_id());
        if hovered {
            entry.hover = Some(help.to_owned());
        }
        if focused {
            entry.focus = Some(help.to_owned());
        }
    });
}

/// Attaches a hover tooltip and feeds the docked contextual description bar on hover or focus.
pub(crate) fn with_help(ui: &egui::Ui, r: egui::Response, help: &str) -> egui::Response {
    let hovered = r.hovered() || (!r.enabled() && r.contains_pointer());
    let focused = r.has_focus()
        || ui
            .ctx()
            .memory(egui::Memory::focused)
            .and_then(|id| ui.ctx().read_response(id))
            .is_some_and(|fr| r.rect.contains(fr.rect.center()));
    record_context_help(ui.ctx(), hovered, focused, help);
    if r.enabled() {
        r.on_hover_text(help)
    } else {
        r.on_disabled_hover_text(help)
    }
}

fn active_context_help(ctx: &egui::Context) -> Option<String> {
    let h = ctx.data(|d| {
        d.get_temp::<ContextHelp>(context_help_id())
            .unwrap_or_default()
    });
    if crate::ui::focus_ring(ctx) {
        h.focus.or(h.hover)
    } else {
        h.hover.or(h.focus)
    }
}

fn label_help(ui: &mut egui::Ui, label: &str, help: &str) {
    let r = ui.label(label);
    let _ = with_help(ui, r, help);
}

/// In-flight background refresh receiver for `(unlocked, save_line)`.
type SaveStatusRx = (
    std::time::Instant,
    std::sync::mpsc::Receiver<(Option<bool>, String)>,
);

/// In-flight background refresh receiver for `(devices, asio_devices)`.
type DevicesRx = (
    std::time::Instant,
    std::sync::mpsc::Receiver<(Vec<String>, Vec<String>)>,
);

/// The panel: the settings and what it shows of the save and the disc.
pub struct Panel {
    /// The tab showing.
    pub tab: Tab,
    pub quick: crate::quick::QuickMatch,
    pub recordings: crate::recordings::Recordings,
    /// The replay from the Recordings tab playing, by its file's name.
    pub playing: Option<String>,
    /// Whether this window launched directly into a replay without a Melee session behind it.
    pub standalone_replay: bool,
    /// The replay viewer's state, while a replay plays.
    pub viewer: Option<ViewerView>,
    /// Melee or a replay is loading: nothing more starts meanwhile.
    pub busy: bool,
    pub settings: Settings,
    /// Whether it shows (the console paused behind it).
    pub open: bool,
    /// Why Melee couldn't start, or what the last action did.
    pub message: Option<String>,
    /// The message is news of something done (a report or an export saved), shown in the
    /// normal color rather than as a problem.
    pub message_ok: bool,
    /// Melee stopped: it can't be resumed, only restarted.
    pub halted: bool,
    /// What stopped Melee, when the simulation stopped by name ([`STOP_TEXT`]).
    pub stop: Option<String>,
    /// The output devices, as the panel last looked.
    pub devices: Vec<String>,
    /// Installed Windows ASIO drivers, as the panel last looked.
    pub asio_devices: Vec<String>,
    /// The save's line, and whether everything is unlocked in it (none: no save).
    pub save_line: String,
    pub unlocked: Option<bool>,
    /// The disc's path.
    pub disc: String,
    /// The ruleset Melee runs now (the setting's takes effect at the next start): what the Save
    /// and Recording sections say.
    pub running: Ruleset,
    /// Whether the currently running Melee session has a memory card inserted (Vanilla, or Slippi
    /// with Memory card enabled).
    pub running_card: bool,
    /// The disc speed Melee runs now (the setting's takes effect at the next start).
    pub running_disc_speed: DiscSpeed,
    /// Explicit `--disc-speed` CLI override from launch, active for restarts until the player
    /// explicitly selects a Disc speed in Settings (`disc_speed_edited`).
    pub cli_disc_speed: Option<DiscSpeed>,
    /// True once the player has explicitly edited Disc speed in this session's Settings panel,
    /// so restarting Melee applies the panel's choice instead of a launch-time `--disc-speed`.
    pub disc_speed_edited: bool,
    /// The Controllers tab's state.
    pub controllers: crate::controllers::Controllers,
    /// The adapter ports' PhobGCC sections.
    pub phob: crate::phob_ui::PhobPanel,
    /// A newer release, once the update check found one ([`crate::update::start`]).
    pub update: crate::update::Notice,
    /// The presets in the Screen filter's folder, by the folder they were listed from (listed
    /// again when the folder changes, or [`Panel::look_at_presets`] asks).
    pub presets: Option<(String, Vec<String>)>,
    /// In-flight background scans (with spawn timestamps so a hung enumeration times out cleanly)
    /// and per-kind busy flags so stuck OS/network scans never pile up duplicate worker threads.
    devices_rx: Option<DevicesRx>,
    devices_busy: std::sync::Arc<std::sync::atomic::AtomicBool>,
    devices_pending: bool,
    save_rx: Option<SaveStatusRx>,
    save_busy: std::sync::Arc<std::sync::atomic::AtomicBool>,
    save_pending: bool,
    presets_rx: Option<(
        String,
        std::time::Instant,
        std::sync::mpsc::Receiver<Vec<String>>,
    )>,
    presets_busy: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Folder whose last preset scan timed out or disconnected: prevents per-frame respawn while
    /// keeping `presets` uncached (`None`) so reopening or calling `look_at_presets` retries cleanly.
    presets_timed_out: Option<String>,
    /// Set by background scan workers after publishing their result and clearing their busy flag,
    /// so even scans that finish past the 5 s repaint polling timeout wake an idle open panel.
    scan_done: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Live display & latency telemetry for the CRT latency guide chart.
    pub latency_telemetry: crate::crt_feel::Telemetry,
    /// Active save folder (`--saves DIR` when supplied, otherwise [`crate::saves::dir`]).
    saves_dir: std::path::PathBuf,
    /// Pending in-panel confirmation prompt (Restart, Unlock All, Import Save, Change Disc).
    pub confirm: Option<Confirm>,
    /// True when an active [`crate::ext::TickExtension`] declares `drives_rollback() == true`,
    /// opting the session out of built-in non-rollback `.slp` and `.inputs` recorders.
    pub recording_disabled_by_rollback: bool,
    /// Measured `(scroll_rect, footer_rect)` from the last [`Panel::show`] call, for layout tests.
    #[cfg(test)]
    last_layout: Option<(egui::Rect, egui::Rect)>,
}

impl Panel {
    #[cfg(test)]
    pub fn new(settings: Settings, disc: String) -> Panel {
        Self::new_with_saves_dir(settings, disc, crate::saves::dir())
    }

    pub fn new_with_saves_dir(
        settings: Settings,
        disc: String,
        saves_dir: std::path::PathBuf,
    ) -> Panel {
        let running = settings.ruleset;
        let running_card = settings.ruleset == Ruleset::Vanilla || settings.slippi_save;
        let running_disc_speed = settings.disc_speed;
        let initial_message = settings.read_only.then(|| {
            format!(
                "Could not read {FILE}; starting with defaults and leaving it untouched until fixed."
            )
        });
        let mut p = Panel {
            running,
            running_card,
            running_disc_speed,
            cli_disc_speed: None,
            disc_speed_edited: false,
            tab: Tab::Display,
            quick: Default::default(),
            recordings: Default::default(),
            playing: None,
            standalone_replay: false,
            viewer: None,
            busy: false,
            settings,
            open: false,
            message: initial_message,
            message_ok: false,
            halted: false,
            stop: None,
            devices: Vec::new(),
            asio_devices: Vec::new(),
            save_line: String::new(),
            unlocked: None,
            disc,
            controllers: Default::default(),
            phob: Default::default(),
            update: Default::default(),
            presets: None,
            devices_rx: None,
            devices_busy: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            devices_pending: false,
            save_rx: None,
            save_busy: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            save_pending: false,
            presets_rx: None,
            presets_busy: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            presets_timed_out: None,
            scan_done: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            latency_telemetry: crate::crt_feel::Telemetry::default(),
            saves_dir,
            confirm: None,
            recording_disabled_by_rollback: false,
            #[cfg(test)]
            last_layout: None,
        };
        p.look_at_save();
        p
    }

    /// Cancels any open in-panel confirmation prompt, returning whether one was dismissed.
    pub fn dismiss_confirm(&mut self) -> bool {
        self.confirm.take().is_some()
    }

    /// Takes the pending in-panel confirmation after [`Action::ConfirmAccepted`].
    pub fn take_confirm(&mut self) -> Option<Confirm> {
        self.confirm.take()
    }

    /// Effective disc speed that Restart Melee will boot with next, matching `power_on_args`.
    pub const fn next_boot_disc_speed(&self) -> DiscSpeed {
        next_boot_disc_speed(
            self.settings.disc_speed,
            self.cli_disc_speed,
            self.disc_speed_edited,
        )
    }

    /// Whether any console-boot Game setting (Ruleset, Memory card, or Disc speed) differs from
    /// the currently running Melee session and requires restarting Melee to take effect.
    pub fn game_needs_restart(&self) -> bool {
        let next_card = self.settings.ruleset == Ruleset::Vanilla || self.settings.slippi_save;
        self.settings.ruleset != self.running
            || next_card != self.running_card
            || self.next_boot_disc_speed() != self.running_disc_speed
    }

    /// Reads what `dir` holds, for the panel's save line.
    fn read_save_status(dir: &std::path::Path) -> (Option<bool>, String) {
        let path = dir.join(crate::saves::SAVE_FILE);
        let unlocked = crate::saves::unlocked(dir);
        let line = match std::fs::metadata(&path).and_then(|m| m.modified()) {
            Ok(t) => {
                Text::SaveLine.with(&[("file", &crate::saves::SAVE_FILE), ("when", &written_at(t))])
            }
            Err(_) => Text::SaveNone.get().to_owned(),
        };
        (unlocked, line)
    }

    /// Reads what the saves folder holds synchronously (for startup and explicit post-action
    /// refreshes), cancelling any older background save refresh.
    pub fn look_at_save(&mut self) {
        self.save_rx = None;
        self.save_pending = false;
        let (unlocked, line) = Self::read_save_status(&self.saves_dir);
        self.unlocked = unlocked;
        self.save_line = line;
    }

    /// Refreshes the save line on a background thread so opening unpaused Settings never blocks
    /// on scanning the saves folder and reconstructing a card. Keeps at most one worker in flight
    /// so a hung filesystem call cannot accumulate stuck threads across Settings reopens, while
    /// queuing one follow-up refresh if requested mid-scan.
    pub fn look_at_save_async(&mut self) {
        if self.save_rx.is_some()
            || self
                .save_busy
                .compare_exchange(
                    false,
                    true,
                    std::sync::atomic::Ordering::AcqRel,
                    std::sync::atomic::Ordering::Acquire,
                )
                .is_err()
        {
            self.save_pending = true;
            return;
        }
        self.save_pending = false;
        let busy = std::sync::Arc::clone(&self.save_busy);
        let done = std::sync::Arc::clone(&self.scan_done);
        let saves_dir = self.saves_dir.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        if std::thread::Builder::new()
            .name("save-status".into())
            .spawn(move || {
                struct ClearOnDrop(std::sync::Arc<std::sync::atomic::AtomicBool>);
                impl Drop for ClearOnDrop {
                    fn drop(&mut self) {
                        self.0.store(false, std::sync::atomic::Ordering::Release);
                    }
                }
                let guard = ClearOnDrop(busy);
                let status = Self::read_save_status(&saves_dir);
                drop(guard);
                let _ = tx.send(status);
                done.store(true, std::sync::atomic::Ordering::Release);
            })
            .is_ok()
        {
            self.save_rx = Some((std::time::Instant::now(), rx));
        } else {
            self.save_busy
                .store(false, std::sync::atomic::Ordering::Release);
        }
    }

    /// Returns `true` once after any background scan worker completes so the event loop can
    /// request a repaint even if the scan finished after the 5 s polling window elapsed.
    pub fn take_scan_ready(&self) -> bool {
        self.scan_done
            .swap(false, std::sync::atomic::Ordering::AcqRel)
    }

    /// Lists the Screen filter's presets again when the panel shows them next.
    pub fn look_at_presets(&mut self) {
        self.presets = None;
        self.presets_rx = None;
        self.presets_timed_out = None;
    }

    /// Refreshes the output devices on a background thread so opening unpaused Settings never
    /// blocks on WASAPI/CoreAudio property-store enumeration. Keeps at most one worker in flight,
    /// queuing one follow-up refresh if requested mid-scan.
    pub fn look_at_devices(&mut self) {
        // Reopening Settings also gives any previously timed-out preset folder another try.
        self.presets_timed_out = None;
        if self.devices_rx.is_some()
            || self
                .devices_busy
                .compare_exchange(
                    false,
                    true,
                    std::sync::atomic::Ordering::AcqRel,
                    std::sync::atomic::Ordering::Acquire,
                )
                .is_err()
        {
            self.devices_pending = true;
            return;
        }
        self.devices_pending = false;
        let busy = std::sync::Arc::clone(&self.devices_busy);
        let done = std::sync::Arc::clone(&self.scan_done);
        let (tx, rx) = std::sync::mpsc::channel();
        if std::thread::Builder::new()
            .name("audio-devices".into())
            .spawn(move || {
                struct ClearOnDrop(std::sync::Arc<std::sync::atomic::AtomicBool>);
                impl Drop for ClearOnDrop {
                    fn drop(&mut self) {
                        self.0.store(false, std::sync::atomic::Ordering::Release);
                    }
                }
                let guard = ClearOnDrop(busy);
                let list = melee_audio::output::devices();
                let asio = melee_audio::output::asio_devices();
                drop(guard);
                let _ = tx.send((list, asio));
                done.store(true, std::sync::atomic::Ordering::Release);
            })
            .is_ok()
        {
            self.devices_rx = Some((std::time::Instant::now(), rx));
        } else {
            self.devices_busy
                .store(false, std::sync::atomic::Ordering::Release);
        }
    }

    /// Polls any in-flight background panel scans and requests a gentle repaint while pending.
    /// After 5 seconds repaints stop being pinned, while receivers stay attached so late worker
    /// completions still update the open panel and trigger any queued follow-up refresh.
    fn poll_background_scans(&mut self, ctx: &egui::Context) {
        const SCAN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
        let now = std::time::Instant::now();
        if let Some((started, rx)) = &self.devices_rx {
            match rx.try_recv() {
                Ok((list, asio)) => {
                    self.devices = list;
                    self.asio_devices = asio;
                    self.devices_rx = None;
                    if self.devices_pending {
                        self.look_at_devices();
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.devices_rx = None;
                    if self.devices_pending {
                        self.look_at_devices();
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    if now.saturating_duration_since(*started) < SCAN_TIMEOUT {
                        ctx.request_repaint_after(std::time::Duration::from_millis(50));
                    }
                }
            }
        } else if self.devices_pending
            && !self.devices_busy.load(std::sync::atomic::Ordering::Acquire)
        {
            self.look_at_devices();
        }
        if let Some((started, rx)) = &self.save_rx {
            match rx.try_recv() {
                Ok((unlocked, line)) => {
                    self.unlocked = unlocked;
                    self.save_line = line;
                    self.save_rx = None;
                    if self.save_pending {
                        self.look_at_save_async();
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.save_rx = None;
                    if self.save_pending {
                        self.look_at_save_async();
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    if now.saturating_duration_since(*started) < SCAN_TIMEOUT {
                        ctx.request_repaint_after(std::time::Duration::from_millis(50));
                    }
                }
            }
        } else if self.save_pending && !self.save_busy.load(std::sync::atomic::Ordering::Acquire) {
            self.look_at_save_async();
        }
        if let Some((folder, started, rx)) = &self.presets_rx {
            match rx.try_recv() {
                Ok(list) => {
                    let folder = folder.clone();
                    if folder == self.settings.preset_folder {
                        self.presets = Some((folder, list));
                        self.presets_timed_out = None;
                    }
                    self.presets_rx = None;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    let folder = folder.clone();
                    if folder == self.settings.preset_folder {
                        self.presets_timed_out = Some(folder);
                    }
                    self.presets_rx = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    if now.saturating_duration_since(*started) >= SCAN_TIMEOUT {
                        let folder = folder.clone();
                        if folder == self.settings.preset_folder {
                            self.presets_timed_out = Some(folder);
                        }
                    } else {
                        ctx.request_repaint_after(std::time::Duration::from_millis(50));
                    }
                }
            }
        }
    }

    /// The open tab's width, in egui's points: uniform 540 pt across all settings tabs.
    fn tab_width(&self) -> f32 {
        match self.tab {
            Tab::Display
            | Tab::AudioGame
            | Tab::Controllers
            | Tab::Recordings
            | Tab::Advanced
            | Tab::Extension(_) => 540.0,
            Tab::QuickMatch => 640.0,
        }
    }

    /// The width of the column the panel lays out in, its tabs' row and its buttons included,
    /// with a margin, in egui's points: over the game, only it is dimmed (`crate::ui`), and the
    /// picture shows beside it.
    pub fn column_width(&self) -> f32 {
        self.tab_width().max(540.0) + 32.0
    }

    /// Lays the panel out; what was pressed, if anything.
    #[cfg(test)]
    pub fn show(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        let mut noop = crate::ext::NoopExtension;
        self.show_with_ext(ui, &mut noop)
    }

    /// Lays the panel out, including any extra tabs provided by `ext`.
    pub fn show_with_ext(
        &mut self,
        ui: &mut egui::Ui,
        ext: &mut dyn crate::ext::Extension,
    ) -> Option<Action> {
        self.poll_background_scans(ui.ctx());
        clear_context_help(ui.ctx());
        let mut action = None;
        let avail_rect = ui.available_rect_before_wrap();
        let screen = ui.ctx().content_rect();
        let col_w = self.column_width().min(screen.width());
        let width = self.tab_width().min((avail_rect.width() - 16.0).max(240.0));
        let left_x = (screen.min.x + ((col_w - width) * 0.5).max(8.0)).max(avail_rect.min.x);
        let col_rect = egui::Rect::from_min_size(
            egui::pos2(left_x, avail_rect.min.y),
            egui::vec2(width, avail_rect.height()),
        );
        let has_confirm = self.confirm.is_some();
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(col_rect)
                .layout(egui::Layout::top_down(egui::Align::LEFT)),
            |ui| {
                if has_confirm {
                    ui.disable();
                }
                ui.set_width(width);
                ui.set_max_width(width);
                ui.add_space(12.0);
                // Top tab bar.
                let extra_tabs: Vec<crate::ext::TabSpec> = ext.extra_tabs().to_vec();
                ui.horizontal_wrapped(|ui| {
                    for (tab, name) in Tab::ALL {
                        ui.selectable_value(
                            &mut self.tab,
                            tab,
                            egui::RichText::new(name.get()).heading(),
                        );
                        ui.add_space(6.0);
                    }
                    for spec in &extra_tabs {
                        ui.selectable_value(
                            &mut self.tab,
                            Tab::Extension(spec.id),
                            egui::RichText::new(spec.title).heading(),
                        );
                        ui.add_space(6.0);
                    }
                });
                if self.tab != Tab::Controllers {
                    self.controllers.stop();
                }
                ui.add_space(4.0);
                ui.separator();

                let msg_h = if self.message.is_some() { 26.0 } else { 0.0 };
                let footer_h = 142.0 + msg_h;
                let scroll_h = (ui.available_height() - footer_h).max(120.0);

                let scroll_out = egui::ScrollArea::vertical()
                    .id_salt(("panel-scroll", self.tab))
                    .auto_shrink([false, false])
                    .min_scrolled_height(scroll_h)
                    .max_height(scroll_h)
                    .show(ui, |ui| {
                        ui.set_max_width((width - 14.0).max(200.0));
                        crate::ui::keep_focus_shown(ui);
                        self.show_update(ui);
                        // A stop shows whichever tab is open.
                        if let Some(a) = self.show_stop(ui) {
                            action = Some(a);
                        }
                        let tab = match self.tab {
                            Tab::Display => self.show_display(ui),
                            Tab::AudioGame => self.show_audio_game(ui),
                            Tab::Controllers => {
                                self.controllers.show(
                                    ui,
                                    &mut self.settings.controllers,
                                    &mut self.phob,
                                );
                                None
                            }
                            Tab::Recordings => self.recordings.show(
                                ui,
                                &self.settings.recordings_folder(),
                                !self.settings.recordings.is_empty(),
                                self.playing
                                    .as_deref()
                                    .map(|name| (name, self.standalone_replay)),
                                self.viewer.as_ref(),
                                self.busy,
                            ),
                            Tab::Advanced => self.show_advanced(ui),
                            Tab::QuickMatch => {
                                self.quick.show(ui);
                                None
                            }
                            Tab::Extension(id) => {
                                let mut pctx =
                                    crate::ext::PanelContext::new(&self.disc, ext.online_locked());
                                ext.show_tab(ui, id, &mut pctx);
                                if let Some((msg, ok)) = pctx.message {
                                    self.message = Some(msg);
                                    self.message_ok = ok;
                                }
                                if pctx.request_restart {
                                    Some(Action::Restart)
                                } else if pctx.close_panel {
                                    Some(Action::Resume)
                                } else {
                                    None
                                }
                            }
                        };
                        if tab.is_some() {
                            action = tab;
                        }
                        ui.add_space(8.0);
                    });

                ui.add_space(4.0);
                // Persistent 2-line Contextual Description Bar above the footer buttons.
                let desc = active_context_help(ui.ctx());
                egui::Frame::group(ui.style())
                    .fill(ui.visuals().faint_bg_color)
                    .inner_margin(egui::Margin::symmetric(10, 6))
                    .corner_radius(4.0)
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.set_min_height(34.0);
                        let text = match &desc {
                            Some(d) => egui::RichText::new(d).small(),
                            None => egui::RichText::new(Text::ContextHelpHint.get())
                                .small()
                                .weak(),
                        };
                        ui.add(egui::Label::new(text).wrap());
                    });

                if let Some(m) = &self.message {
                    ui.add_space(4.0);
                    if self.message_ok {
                        ui.label(m);
                    } else {
                        ui.colored_label(ui.visuals().error_fg_color, m);
                    }
                }

                ui.add_space(8.0);
                // Global footer buttons: accented Resume, Restart Melee…, Quit melee-hd.
                let footer_resp = ui.horizontal(|ui| {
                    let btn_w = 132.0;
                    let total_btn_w = btn_w * 3.0 + 16.0;
                    ui.add_space(((ui.available_width() - total_btn_w) / 2.0).max(0.0));
                    let size = egui::vec2(btn_w, 30.0);
                    let mut resume =
                        egui::Button::new(egui::RichText::new(Text::Resume.get()).strong())
                            .min_size(size);
                    if !self.halted {
                        resume = resume.fill(ui.visuals().selection.bg_fill);
                    }
                    if ui.add_enabled(!self.halted, resume).clicked() {
                        action = Some(Action::Resume);
                    }
                    if ui
                        .add_enabled(
                            !self.busy,
                            egui::Button::new(Text::RestartMelee.get()).min_size(size),
                        )
                        .clicked()
                    {
                        action = Some(Action::Restart);
                    }
                    let quit_label = if crate::ext::brand().name == "melee-hd" {
                        Text::QuitMeleeHd.get().to_owned()
                    } else {
                        format!("Quit {}", crate::ext::brand().name)
                    };
                    if ui
                        .add(egui::Button::new(quit_label).min_size(size))
                        .clicked()
                    {
                        action = Some(Action::Quit);
                    }
                });
                #[cfg(test)]
                {
                    self.last_layout = Some((scroll_out.inner_rect, footer_resp.response.rect));
                }
                let _ = (&scroll_out, &footer_resp);

                ui.add_space(6.0);
                let hint = if crate::ui::pad_active(ui.ctx()) {
                    Text::PadKeys.get()
                } else {
                    Text::Keys.get()
                };
                ui.vertical_centered(|ui| {
                    ui.weak(egui::RichText::new(hint).small());
                });
                ui.add_space(8.0);
            },
        );
        if let Some((question, yes)) = self
            .confirm
            .as_ref()
            .map(|c| (c.question.clone(), c.yes.clone()))
        {
            // Dim the panel behind the confirmation and block pointer passthrough.
            let screen = ui.ctx().content_rect();
            egui::Area::new(egui::Id::new("confirm-backdrop"))
                .order(egui::Order::Middle)
                .fixed_pos(screen.min)
                .interactable(true)
                .show(ui.ctx(), |ui| {
                    let (rect, _) = ui.allocate_exact_size(screen.size(), egui::Sense::click());
                    ui.painter()
                        .rect_filled(rect, 0.0, egui::Color32::from_black_alpha(140));
                });
            let mut cancel = false;
            let mut accept = false;
            egui::Window::new(&crate::ext::brand().name)
                .id(egui::Id::new("confirm-modal"))
                .order(egui::Order::Foreground)
                .title_bar(false)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .max_width(420.0_f32.min((screen.width() - 32.0).max(240.0)))
                .frame(
                    egui::Frame::window(ui.style())
                        .inner_margin(egui::Margin::same(18))
                        .corner_radius(egui::CornerRadius::same(8)),
                )
                .show(ui.ctx(), |ui| {
                    ui.add(egui::Label::new(question).wrap());
                    ui.add_space(16.0);
                    ui.horizontal(|ui| {
                        let btn_size = egui::vec2(120.0, 30.0);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let yes_btn = egui::Button::new(egui::RichText::new(yes).strong())
                                .min_size(btn_size)
                                .fill(ui.visuals().selection.bg_fill);
                            if ui.add(yes_btn).clicked() {
                                accept = true;
                            }
                            ui.add_space(8.0);
                            if ui
                                .add(egui::Button::new(Text::Cancel.get()).min_size(btn_size))
                                .clicked()
                            {
                                cancel = true;
                            }
                        });
                    });
                });
            if cancel {
                self.confirm = None;
            } else if accept {
                action = Some(Action::ConfirmAccepted);
            }
        }
        action
    }

    /// A newer release's line, over whichever tab is open, while the setting is on.
    fn show_update(&self, ui: &mut egui::Ui) {
        let Some(release) = self.update.get().filter(|_| self.settings.update_check) else {
            return;
        };
        ui.horizontal_wrapped(|ui| {
            ui.label(release.notice());
            if ui.link(Text::OpenRelease.get()).clicked() {
                crate::update::open(&release.page());
            }
        });
        ui.add_space(8.0);
    }

    /// When Melee stopped: what happened in plain words, what stopped it, and Report a bug.
    fn show_stop(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        let why = self.stop.as_ref()?;
        let mut action = None;
        ui.add_space(4.0);
        egui::Frame::group(ui.style())
            .stroke(egui::Stroke::new(1.0, ui.visuals().warn_fg_color))
            .inner_margin(12.0)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.strong(
                    egui::RichText::new(Text::StopTitle.get()).color(ui.visuals().warn_fg_color),
                );
                ui.add_space(4.0);
                ui.label(Text::StopBody.get());
                ui.add_space(4.0);
                ui.add(egui::Label::new(egui::RichText::new(why).weak().small()).selectable(true));
                ui.add_space(8.0);
                let r = ui.button(Text::ReportButton.get());
                if with_help(ui, r, Text::ReportHelp.get()).clicked() {
                    action = Some(Action::ReportBug);
                }
            });
        ui.add_space(8.0);
        action
    }

    /// Tab 1: Display — essentials, quality preset, visuals, cosmetics & window, enhancements.
    fn show_display(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        let mut action = None;
        let s = &mut self.settings;
        section(ui, Text::SectionDisplay.get());
        if let Some(adapter) = crate::present::software() {
            ui.colored_label(ui.visuals().warn_fg_color, software_warning(&adapter));
            ui.add_space(4.0);
        }
        egui::Grid::new("display-essentials")
            .num_columns(2)
            .spacing([16.0, 8.0])
            .min_col_width(170.0)
            .show(ui, |ui| {
                // Essentials first: Fullscreen, Aspect ratio, Resolution, High refresh, Quality preset.
                label_help(ui, Text::Fullscreen.get(), Text::FullscreenHelp.get());
                let r = ui.checkbox(&mut s.fullscreen, "");
                with_help(ui, r, Text::FullscreenHelp.get());
                ui.end_row();

                label_help(ui, Text::AspectRatio.get(), Text::AspectHelp.get());
                let aspect = &mut s.aspect;
                let r = egui::ComboBox::from_id_salt("aspect")
                    .selected_text(aspect.name())
                    .width(260.0)
                    .show_ui(ui, |ui| {
                        let mut choices: Vec<Aspect> =
                            Aspect::CHOICES.iter().map(|(a, _)| *a).collect();
                        if !choices.contains(aspect) {
                            choices.push(*aspect);
                        }
                        for a in choices {
                            ui.selectable_value(aspect, a, a.name());
                        }
                    });
                with_help(ui, r.response, Text::AspectHelp.get());
                ui.end_row();

                label_help(ui, Text::Resolution.get(), Text::ResolutionHelp.get());
                let (scale, aspect) = (&mut s.scale, s.aspect);
                let name = |n: u32| match n {
                    0 => Text::ResolutionAuto.get().to_owned(),
                    n => Text::ResolutionScaled.with(&[
                        ("n", &n),
                        ("width", &aspect.efb_width(n)),
                        ("height", &(480 * n)),
                    ]),
                };
                *scale = (*scale).min(aspect.max_scale());
                let r = egui::ComboBox::from_id_salt("scale")
                    .selected_text(name(*scale))
                    .width(260.0)
                    .show_ui(ui, |ui| {
                        for n in 0..=aspect.max_scale() {
                            ui.selectable_value(scale, n, name(n));
                        }
                    });
                with_help(ui, r.response, Text::ResolutionHelp.get());
                ui.end_row();

                label_help(ui, Text::HighRefresh.get(), Text::HighRefreshHelp.get());
                let mut on = s.high_refresh.paced();
                let r = ui.checkbox(&mut on, "");
                if with_help(ui, r, Text::HighRefreshHelp.get()).changed() {
                    s.high_refresh = if on { Mode::Extrapolate } else { Mode::Off };
                }
                ui.end_row();

                let preset_help = low_spec_help();
                label_help(ui, Text::QualityPreset.get(), &preset_help);
                let current = s.quality_preset();
                ui.horizontal(|ui| {
                    let r = ui.selectable_label(
                        current == QualityPreset::Default,
                        Text::QualityDefault.get(),
                    );
                    if with_help(ui, r, &preset_help).clicked() {
                        s.set_quality_preset(QualityPreset::Default);
                    }
                    let r = ui.selectable_label(
                        current == QualityPreset::LowSpec,
                        Text::QualityLowSpec.get(),
                    );
                    if with_help(ui, r, &preset_help).clicked() {
                        s.set_quality_preset(QualityPreset::LowSpec);
                    }
                    let can_custom = current == QualityPreset::Custom || s.low_spec.is_some();
                    let r = ui.add_enabled(
                        can_custom,
                        egui::Button::selectable(
                            current == QualityPreset::Custom,
                            Text::QualityCustom.get(),
                        ),
                    );
                    if with_help(ui, r, &preset_help).clicked() {
                        s.set_quality_preset(QualityPreset::Custom);
                    }
                });
                ui.end_row();
            });

        // Visuals section.
        section(ui, Text::SectionVisuals.get());
        egui::Grid::new("display-visuals")
            .num_columns(2)
            .spacing([16.0, 8.0])
            .min_col_width(170.0)
            .show(ui, |ui| {
                let opengl = crate::present::opengl();
                let msaa_help = if opengl {
                    Text::MsaaOpenglHelp.get()
                } else {
                    Text::AntialiasingHelp.get()
                };
                label_help(ui, Text::Antialiasing.get(), msaa_help);
                let r = ui.add_enabled(!opengl, egui::Checkbox::new(&mut s.msaa, ""));
                with_help(ui, r, msaa_help);
                ui.end_row();

                label_help(ui, Text::TextureFiltering.get(), Text::AnisotropyHelp.get());
                let a = &mut s.anisotropy;
                let r = egui::ComboBox::from_id_salt("texture-filtering")
                    .selected_text(factor_name(a.samples()))
                    .width(260.0)
                    .show_ui(ui, |ui| {
                        for c in melee_gpu::Anisotropy::CHOICES {
                            ui.selectable_value(a, c, factor_name(c.samples()));
                        }
                    });
                with_help(ui, r.response, Text::AnisotropyHelp.get());
                ui.end_row();

                let r = ui.checkbox(&mut s.sharpening, Text::Sharpening.get());
                with_help(ui, r, Text::SharpeningHelp.get());
                ui.scope(|ui| {
                    ui.spacing_mut().slider_width = 180.0;
                    let r = ui.add_enabled(
                        s.sharpening,
                        egui::Slider::new(&mut s.sharpness, 0..=100)
                            .step_by(1.0)
                            .suffix("%"),
                    );
                    with_help(ui, r, Text::SharpeningHelp.get());
                });
                ui.end_row();

                let filter_help = if s.screen_filter == ScreenFilter::Royale {
                    Text::ScreenFilterRoyaleHelp.get()
                } else {
                    Text::ScreenFilterHelp.get()
                };
                label_help(ui, Text::ScreenFilter.get(), filter_help);
                let was = s.screen_filter;
                let f = &mut s.screen_filter;
                let r = egui::ComboBox::from_id_salt("screen-filter")
                    .selected_text(f.name())
                    .width(260.0)
                    .show_ui(ui, |ui| {
                        for (c, name) in ScreenFilter::CHOICES {
                            ui.selectable_value(f, c, name.get());
                        }
                    });
                with_help(ui, r.response, filter_help);
                ui.end_row();

                if s.screen_filter == ScreenFilter::Preset {
                    if was != ScreenFilter::Preset && s.preset_folder.is_empty() {
                        action = Some(Action::ChoosePresetFolder);
                    }
                    ui.label(Text::PresetFolder.get());
                    ui.horizontal(|ui| {
                        if s.preset_folder.is_empty() {
                            ui.weak(Text::PresetNoFolder.get());
                        } else {
                            ui.add(egui::Label::new(&s.preset_folder).truncate());
                        }
                        if ui.button(Text::PresetChooseFolder.get()).clicked() {
                            action = Some(Action::ChoosePresetFolder);
                        }
                    });
                    ui.end_row();
                    if !s.preset_folder.is_empty() {
                        if self
                            .presets_timed_out
                            .as_deref()
                            .is_some_and(|f| f != s.preset_folder)
                        {
                            self.presets_timed_out = None;
                        }
                        let cached = self
                            .presets
                            .as_ref()
                            .filter(|(folder, _)| *folder == s.preset_folder);
                        let timed_out = self
                            .presets_timed_out
                            .as_deref()
                            .is_some_and(|f| f == s.preset_folder);
                        if cached.is_none()
                            && !timed_out
                            && self
                                .presets_rx
                                .as_ref()
                                .is_none_or(|(folder, _, _)| *folder != s.preset_folder)
                        {
                            if self
                                .presets_busy
                                .compare_exchange(
                                    false,
                                    true,
                                    std::sync::atomic::Ordering::AcqRel,
                                    std::sync::atomic::Ordering::Acquire,
                                )
                                .is_ok()
                            {
                                let folder = s.preset_folder.clone();
                                let scan_dir = std::path::PathBuf::from(&folder);
                                let busy = std::sync::Arc::clone(&self.presets_busy);
                                let done = std::sync::Arc::clone(&self.scan_done);
                                let (tx, rx) = std::sync::mpsc::channel();
                                if std::thread::Builder::new()
                                    .name("presets-scan".into())
                                    .spawn(move || {
                                        struct ClearOnDrop(
                                            std::sync::Arc<std::sync::atomic::AtomicBool>,
                                        );
                                        impl Drop for ClearOnDrop {
                                            fn drop(&mut self) {
                                                self.0.store(
                                                    false,
                                                    std::sync::atomic::Ordering::Release,
                                                );
                                            }
                                        }
                                        let guard = ClearOnDrop(busy);
                                        let list = presets_in(&scan_dir);
                                        drop(guard);
                                        let _ = tx.send(list);
                                        done.store(true, std::sync::atomic::Ordering::Release);
                                    })
                                    .is_ok()
                                {
                                    self.presets_rx = Some((folder, std::time::Instant::now(), rx));
                                    ui.ctx().request_repaint_after(
                                        std::time::Duration::from_millis(50),
                                    );
                                } else {
                                    self.presets_busy
                                        .store(false, std::sync::atomic::Ordering::Release);
                                }
                            } else {
                                // Previous folder's worker is still finishing: poll gently so the
                                // new folder starts as soon as the busy flag clears.
                                ui.ctx()
                                    .request_repaint_after(std::time::Duration::from_millis(250));
                            }
                        }
                        ui.label(Text::Preset.get());
                        match self
                            .presets
                            .as_ref()
                            .filter(|(folder, _)| *folder == s.preset_folder)
                            .map(|(_, list)| list)
                        {
                            None => {
                                ui.weak(Text::PresetLoading.get());
                            }
                            Some(list) if list.is_empty() => {
                                ui.weak(Text::PresetNoneFound.get());
                            }
                            Some(list) => {
                                let shown = if s.preset.is_empty() {
                                    Text::PresetNonePicked.get()
                                } else {
                                    &s.preset
                                };
                                egui::ComboBox::from_id_salt("screen-preset")
                                    .selected_text(shown)
                                    .width(260.0)
                                    .height(360.0)
                                    .show_ui(ui, |ui| {
                                        let row_h = ui.text_style_height(&egui::TextStyle::Button)
                                            + ui.spacing().button_padding.y * 2.0;
                                        egui::ScrollArea::vertical()
                                            .max_height(360.0)
                                            .auto_shrink([false, true])
                                            .show_rows(ui, row_h, list.len(), |ui, range| {
                                                for p in &list[range] {
                                                    if ui
                                                        .selectable_label(s.preset == *p, p)
                                                        .clicked()
                                                    {
                                                        s.preset = p.clone();
                                                    }
                                                }
                                            });
                                    });
                            }
                        }
                        ui.end_row();
                    }
                }
            });

        // Inline status/error banners for active screen presets.
        let screen = s.filters().screen;
        if screen.preset().is_some() {
            match crate::present::preset_state(&screen) {
                Some(melee_gpu::preset::State::Loading) => {
                    ui.add_space(4.0);
                    ui.weak(Text::PresetLoading.get());
                }
                Some(melee_gpu::preset::State::Failed(why)) => {
                    ui.add_space(4.0);
                    ui.colored_label(ui.visuals().error_fg_color, preset_failed(&why));
                }
                _ => {}
            }
        }

        // Cosmetics & Window section.
        section(ui, Text::SectionCosmeticsWindow.get());
        egui::Grid::new("display-cosmetics")
            .num_columns(2)
            .spacing([16.0, 8.0])
            .min_col_width(170.0)
            .show(ui, |ui| {
                label_help(ui, Text::NoScreenShake.get(), Text::NoScreenShakeHelp.get());
                let r = ui.checkbox(&mut s.no_screen_shake, "");
                with_help(ui, r, Text::NoScreenShakeHelp.get());
                ui.end_row();

                label_help(ui, Text::PalStockIcons.get(), Text::PalStockIconsHelp.get());
                let r = ui.checkbox(&mut s.pal_stock_icons, "");
                with_help(ui, r, Text::PalStockIconsHelp.get());
                ui.end_row();

                label_help(ui, Text::HideCursor.get(), Text::HideCursorHelp.get());
                let r = ui.checkbox(&mut s.hide_cursor, "");
                with_help(ui, r, Text::HideCursorHelp.get());
                ui.end_row();

                label_help(
                    ui,
                    Text::PauseOnSettings.get(),
                    Text::PauseOnSettingsHelp.get(),
                );
                let r = ui.checkbox(&mut s.pause_on_settings, "");
                with_help(ui, r, Text::PauseOnSettingsHelp.get());
                ui.end_row();
            });

        // Enhancements (collapsed by default).
        ui.add_space(10.0);
        egui::CollapsingHeader::new(egui::RichText::new(Text::SectionEnhancements.get()).strong())
            .id_salt("display-enhancements")
            .default_open(false)
            .show(ui, |ui| {
                egui::Grid::new("display-enhancements-grid")
                    .num_columns(2)
                    .spacing([16.0, 8.0])
                    .min_col_width(170.0)
                    .show(ui, |ui| {
                        label_help(ui, Text::Supersampling.get(), Text::SupersamplingHelp.get());
                        let ss = &mut s.supersampling;
                        let r = egui::ComboBox::from_id_salt("supersampling")
                            .selected_text(factor_name(*ss))
                            .width(240.0)
                            .show_ui(ui, |ui| {
                                for n in melee_gpu::post::Filters::SUPERSAMPLING {
                                    ui.selectable_value(ss, n, factor_name(n));
                                }
                            });
                        with_help(ui, r.response, Text::SupersamplingHelp.get());
                        ui.end_row();

                        let r = ui.checkbox(&mut s.fod_reflection, Text::FodReflection.get());
                        with_help(ui, r, Text::FodReflectionHelp.get());
                        ui.vertical(|ui| {
                            ui.spacing_mut().slider_width = 160.0;
                            let r = ui.add_enabled(
                                s.fod_reflection,
                                egui::Slider::new(
                                    &mut s.fod_reflection_res,
                                    MIN_FOD_REFLECTION_RES..=MAX_FOD_REFLECTION_RES,
                                )
                                .step_by(2.5)
                                .max_decimals(1)
                                .suffix("%"),
                            );
                            with_help(ui, r, Text::FodReflectionHelp.get());
                            ui.weak(egui::RichText::new(Text::FodReflectionNative.get()).small());
                        });
                        ui.end_row();

                        let r = ui.checkbox(&mut s.stadium_screen, Text::StadiumScreen.get());
                        with_help(ui, r, Text::StadiumScreenHelp.get());
                        ui.vertical(|ui| {
                            ui.spacing_mut().slider_width = 160.0;
                            let r = ui.add_enabled(
                                s.stadium_screen,
                                egui::Slider::new(
                                    &mut s.stadium_screen_res,
                                    MIN_STADIUM_SCREEN_RES..=MAX_STADIUM_SCREEN_RES,
                                )
                                .suffix("%"),
                            );
                            with_help(ui, r, Text::StadiumScreenHelp.get());
                            ui.weak(egui::RichText::new(Text::StadiumScreenNative.get()).small());
                        });
                        ui.end_row();
                    });
            });
        action
    }

    /// Tab 2: Audio & Game — Audio (plus collapsed Audio advanced), Game, Save, Replays, Disc,
    /// Language, Updates.
    fn show_audio_game(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        let mut action = None;
        // Audio.
        {
            let s = &mut self.settings;
            section(ui, Text::SectionAudio.get());
            egui::Grid::new("audio")
                .num_columns(2)
                .spacing([16.0, 8.0])
                .min_col_width(170.0)
                .show(ui, |ui| {
                    ui.spacing_mut().slider_width = 180.0;
                    label_help(ui, Text::Volume.get(), Text::VolumeHelp.get());
                    let r = ui.add(
                        egui::Slider::new(&mut s.volume, 0..=100)
                            .step_by(1.0)
                            .suffix("%"),
                    );
                    with_help(ui, r, Text::VolumeHelp.get());
                    ui.end_row();

                    label_help(ui, Text::Music.get(), Text::MusicHelp.get());
                    let r = ui.add(
                        egui::Slider::new(&mut s.music, 0..=100)
                            .step_by(1.0)
                            .suffix("%"),
                    );
                    with_help(ui, r, Text::MusicHelp.get());
                    ui.end_row();

                    if cfg!(windows) && s.audio_mode == AudioMode::Asio {
                        label_help(ui, Text::OutputDevice.get(), Text::AsioDeviceHelp.get());
                        let device = &mut s.audio_asio_device;
                        let name = |d: &str| match d {
                            "" if self.asio_devices.is_empty() => {
                                Text::AsioNoDrivers.get().to_owned()
                            }
                            "" => Text::AsioFirstAvailable.get().to_owned(),
                            d if self.asio_devices.iter().any(|x| x == d) => d.to_owned(),
                            d => Text::NotConnected.with(&[("name", &d)]),
                        };
                        let r = egui::ComboBox::from_id_salt("audio-asio-device")
                            .selected_text(name(device))
                            .width(260.0)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    device,
                                    String::new(),
                                    if self.asio_devices.is_empty() {
                                        Text::AsioNoDrivers.get()
                                    } else {
                                        Text::AsioFirstAvailable.get()
                                    },
                                );
                                for d in &self.asio_devices {
                                    ui.selectable_value(device, d.clone(), d);
                                }
                            });
                        with_help(ui, r.response, Text::AsioDeviceHelp.get());
                        ui.end_row();
                    } else {
                        label_help(ui, Text::OutputDevice.get(), Text::AudioDeviceHelp.get());
                        let device = &mut s.audio_device;
                        let name = |d: &str| match d {
                            "" => Text::SystemDefault.get().to_owned(),
                            d if self.devices.iter().any(|x| x == d) => d.to_owned(),
                            d => Text::NotConnected.with(&[("name", &d)]),
                        };
                        let r = egui::ComboBox::from_id_salt("audio-device")
                            .selected_text(name(device))
                            .width(260.0)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(device, String::new(), name(""));
                                for d in &self.devices {
                                    ui.selectable_value(device, d.clone(), d);
                                }
                            });
                        with_help(ui, r.response, Text::AudioDeviceHelp.get());
                        ui.end_row();
                    }
                });

            ui.add_space(6.0);
            egui::CollapsingHeader::new(Text::SectionAudioAdvanced.get())
                .id_salt("audio-advanced")
                .default_open(false)
                .show(ui, |ui| {
                    egui::Grid::new("audio-advanced-grid")
                        .num_columns(2)
                        .spacing([16.0, 8.0])
                        .min_col_width(170.0)
                        .show(ui, |ui| {
                            if cfg!(windows) {
                                let mode_help = s.audio_mode.help();
                                label_help(ui, Text::AudioMode.get(), mode_help);
                                let mode = &mut s.audio_mode;
                                let r = egui::ComboBox::from_id_salt("audio-mode")
                                    .selected_text(mode.name())
                                    .width(260.0)
                                    .show_ui(ui, |ui| {
                                        for (m, label, _) in AudioMode::CHOICES {
                                            ui.selectable_value(mode, m, label.get());
                                        }
                                    });
                                with_help(ui, r.response, mode_help);
                                ui.end_row();
                            }
                            label_help(ui, Text::EarlySfx.get(), Text::EarlySfxHelp.get());
                            let r = ui.checkbox(&mut s.early_sfx, "");
                            with_help(ui, r, Text::EarlySfxHelp.get());
                            ui.end_row();
                        });
                });
        }

        // Game.
        {
            let s = &mut self.settings;
            section(ui, Text::SectionGame.get());
            egui::Grid::new("game")
                .num_columns(2)
                .spacing([16.0, 8.0])
                .min_col_width(170.0)
                .show(ui, |ui| {
                    let chosen = &mut s.ruleset;
                    let ruleset_help =
                        format!("{} {}", ruleset(*chosen).2.get(), Text::RulesetHelp.get());
                    label_help(ui, Text::Ruleset.get(), &ruleset_help);
                    let r = egui::ComboBox::from_id_salt("ruleset")
                        .selected_text(ruleset(*chosen).1.get())
                        .width(260.0)
                        .show_ui(ui, |ui| {
                            for (r, name, _) in RULESETS {
                                ui.selectable_value(chosen, r, name.get());
                            }
                        });
                    with_help(ui, r.response, &ruleset_help);
                    ui.end_row();

                    if s.ruleset == Ruleset::Slippi {
                        label_help(ui, Text::SlippiSave.get(), Text::SlippiSaveHelp.get());
                        let r = ui.checkbox(&mut s.slippi_save, "");
                        with_help(ui, r, Text::SlippiSaveHelp.get());
                        ui.end_row();
                    }

                    let shown_disc = next_boot_disc_speed(
                        s.disc_speed,
                        self.cli_disc_speed,
                        self.disc_speed_edited,
                    );
                    let mut chosen_disc = shown_disc;
                    let mut picked_disc = false;
                    let disc_help = format!(
                        "{} {}",
                        disc_speed(shown_disc).2.get(),
                        Text::RulesetHelp.get()
                    );
                    label_help(ui, Text::DiscSpeed.get(), &disc_help);
                    let r = egui::ComboBox::from_id_salt("disc-speed")
                        .selected_text(disc_speed(shown_disc).1.get())
                        .width(260.0)
                        .show_ui(ui, |ui| {
                            for (d, name, _) in DISC_SPEEDS {
                                if ui
                                    .selectable_value(&mut chosen_disc, d, name.get())
                                    .clicked()
                                {
                                    picked_disc = true;
                                }
                            }
                        });
                    if picked_disc || chosen_disc != shown_disc {
                        s.disc_speed = chosen_disc;
                        self.disc_speed_edited = true;
                    }
                    with_help(ui, r.response, &disc_help);
                    ui.end_row();
                });
            if self.game_needs_restart() {
                ui.add_space(4.0);
                ui.weak(Text::ReplaysNextStart.get());
            }
        }

        // Save.
        section(ui, Text::SectionSave.get());
        ui.label(&self.save_line);
        if self.running == Ruleset::Slippi && !self.running_card {
            ui.weak(Text::SaveSlippi.get());
        }
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(!self.busy, egui::Button::new(Text::ImportSave.get()))
                .clicked()
            {
                action = Some(Action::Import);
            }
            if ui
                .add_enabled(
                    !self.busy && self.unlocked.is_some(),
                    egui::Button::new(Text::ExportSave.get()),
                )
                .clicked()
            {
                action = Some(Action::Export);
            }
            let b = ui.add_enabled(
                !self.busy && self.unlocked == Some(false),
                egui::Button::new(Text::UnlockEverything.get()),
            );
            let b = if self.unlocked == Some(true) {
                with_help(ui, b, Text::EverythingUnlocked.get())
            } else {
                b
            };
            if b.clicked() {
                action = Some(Action::UnlockAll);
            }
        });
        if self.unlocked == Some(true) {
            ui.weak(Text::EverythingUnlocked.get());
        }

        // Replays.
        let (ruleset_saves, replays_help, replays_note) =
            replays_box(self.settings.ruleset, self.running);
        let rollback_disables = self.recording_disabled_by_rollback;
        let saves = ruleset_saves && !rollback_disables;
        {
            let s = &mut self.settings;
            section(ui, Text::SectionReplays.get());
            egui::Grid::new("replays")
                .num_columns(2)
                .spacing([16.0, 8.0])
                .min_col_width(170.0)
                .show(ui, |ui| {
                    label_help(ui, Text::SaveReplays.get(), replays_help.get());
                    let r = if saves {
                        ui.checkbox(&mut s.record, "")
                    } else {
                        ui.add_enabled(false, egui::Checkbox::new(&mut false, ""))
                    };
                    with_help(ui, r, replays_help.get());
                    ui.end_row();

                    label_help(ui, Text::ReplaysFolder.get(), replays_help.get());
                    ui.horizontal(|ui| {
                        let r = ui.add_enabled(
                            saves && s.record,
                            egui::TextEdit::singleline(&mut s.replays)
                                .hint_text(Text::ReplaysFolderHint.get())
                                .desired_width(195.0),
                        );
                        with_help(ui, r, replays_help.get());
                        let pick = ui.add_enabled(
                            saves && s.record,
                            egui::Button::new(Text::PresetChooseFolder.get()),
                        );
                        if with_help(ui, pick, replays_help.get()).clicked() {
                            action = Some(Action::ChooseReplaysFolder);
                        }
                    });
                    ui.end_row();

                    label_help(ui, Text::CompressReplays.get(), Text::CompressHelp.get());
                    let r = ui.add_enabled(
                        saves && s.record,
                        egui::Checkbox::new(&mut s.compress_replays, ""),
                    );
                    with_help(ui, r, Text::CompressHelp.get());
                    ui.end_row();

                    label_help(
                        ui,
                        Text::ClickVideoToPause.get(),
                        Text::ClickVideoToPauseHelp.get(),
                    );
                    let r = ui.checkbox(&mut s.click_video_to_pause, "");
                    with_help(ui, r, Text::ClickVideoToPauseHelp.get());
                    ui.end_row();

                    label_help(
                        ui,
                        Text::ShowPlayerNames.get(),
                        Text::ShowPlayerNamesHelp.get(),
                    );
                    let r = ui.checkbox(&mut s.show_player_names, "");
                    with_help(ui, r, Text::ShowPlayerNamesHelp.get());
                    ui.end_row();
                });
            if rollback_disables {
                ui.add_space(4.0);
                ui.weak(
                    "Built-in replay recording is disabled while a rollback extension is active.",
                );
            } else if !ruleset_saves {
                ui.add_space(4.0);
                ui.colored_label(ui.visuals().warn_fg_color, Text::ReplaysVanilla.get());
            }
            if let Some(note) = replays_note {
                ui.weak(note.get());
            }
        }

        // Disc.
        section(ui, Text::SectionDisc.get());
        ui.horizontal_wrapped(|ui| {
            ui.label(&self.disc);
        });
        ui.add_space(4.0);
        if ui
            .add_enabled(!self.busy, egui::Button::new(Text::ChangeDisc.get()))
            .clicked()
        {
            action = Some(Action::ChangeDisc);
        }

        // Language.
        self.show_language(ui);

        // Updates.
        section(ui, Text::SectionUpdates.get());
        let r = ui.checkbox(&mut self.settings.update_check, Text::UpdateCheck.get());
        with_help(ui, r, Text::UpdateCheckHelp.get());

        action
    }

    /// Tab 5: Advanced — Rendering & Timing, Diagnostics & Developer (including Report a bug).
    fn show_advanced(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        let mut action = None;
        let s = &mut self.settings;
        section(ui, Text::SectionRenderingTiming.get());
        egui::Grid::new("advanced-rendering-timing")
            .num_columns(2)
            .spacing([16.0, 8.0])
            .min_col_width(170.0)
            .show(ui, |ui| {
                ui.spacing_mut().slider_width = 180.0;

                let renderer_help = if s.fast_renderer {
                    Text::RendererFastHelp.get()
                } else {
                    Text::RendererExactHelp.get()
                };
                label_help(ui, Text::Renderer.get(), renderer_help);
                let fast = &mut s.fast_renderer;
                let r = egui::ComboBox::from_id_salt("renderer")
                    .selected_text(renderer_name(*fast))
                    .width(260.0)
                    .show_ui(ui, |ui| {
                        for f in [true, false] {
                            ui.selectable_value(fast, f, renderer_name(f));
                        }
                    });
                with_help(ui, r.response, renderer_help);
                ui.end_row();

                label_help(ui, Text::Present.get(), Text::PresentHelp.get());
                let present = &mut s.present;
                let r = egui::ComboBox::from_id_salt("present")
                    .selected_text(present.name())
                    .width(260.0)
                    .show_ui(ui, |ui| {
                        for (p, name) in Present::CHOICES {
                            ui.selectable_value(present, p, name.get());
                        }
                    });
                with_help(ui, r.response, Text::PresentHelp.get());
                ui.end_row();

                let reflex_help = reflex_help_text(crate::present::reflex_status(), s.reflex);
                label_help(ui, Text::Reflex.get(), &reflex_help);
                let reflex = &mut s.reflex;
                let r = egui::ComboBox::from_id_salt("reflex")
                    .selected_text(reflex.name())
                    .width(260.0)
                    .show_ui(ui, |ui| {
                        for (m, name) in ReflexMode::CHOICES {
                            ui.selectable_value(reflex, m, name.get());
                        }
                    });
                with_help(ui, r.response, &reflex_help);
                ui.end_row();

                label_help(ui, Text::AddedDelay.get(), Text::AddedDelayHelp.get());
                let r = ui.add(
                    egui::Slider::new(&mut s.added_delay, 0..=15)
                        .step_by(1.0)
                        .suffix(Text::AddedDelayFrames.get()),
                );
                with_help(ui, r, Text::AddedDelayHelp.get());
                ui.end_row();

                label_help(ui, Text::SimDelay.get(), Text::SimDelayHelp.get());
                let r = ui.add(
                    egui::Slider::new(&mut s.sim_delay, 0.0..=crate::crt_feel::MAX_SIM_DELAY)
                        .step_by(0.05)
                        .fixed_decimals(2)
                        .suffix(Text::AddedDelayFrames.get()),
                );
                s.sim_delay = crate::crt_feel::snap_sim_delay(s.sim_delay);
                with_help(ui, r, Text::SimDelayHelp.get());
                ui.end_row();

                label_help(ui, Text::TickTiming.get(), Text::TickTimingHelp.get());
                let timing = &mut s.tick_timing;
                let r = egui::ComboBox::from_id_salt("tick-timing")
                    .selected_text(timing.name())
                    .width(260.0)
                    .show_ui(ui, |ui| {
                        for (t, name) in Timing::CHOICES {
                            ui.selectable_value(timing, t, name.get());
                        }
                    });
                with_help(ui, r.response, Text::TickTimingHelp.get());
                ui.end_row();

                label_help(ui, Text::TimingMargin.get(), Text::TimingMarginHelp.get());
                let r = ui.add_enabled(
                    s.tick_timing != Timing::Timer,
                    egui::Slider::new(&mut s.jit_margin, 0.0..=MAX_MARGIN_MS)
                        .step_by(0.05)
                        .fixed_decimals(2)
                        .suffix(" ms"),
                );
                with_help(ui, r, Text::TimingMarginHelp.get());
                ui.end_row();
            });

        crate::crt_feel::show(ui, s, &self.latency_telemetry);

        section(ui, Text::SectionDiagnosticsDeveloper.get());
        let vanilla = s.ruleset == Ruleset::Vanilla;
        let level_val = s.debug_level;
        egui::Grid::new("advanced-diagnostics")
            .num_columns(2)
            .spacing([16.0, 8.0])
            .min_col_width(170.0)
            .show(ui, |ui| {
                label_help(
                    ui,
                    Text::RecordSessions.get(),
                    Text::RecordSessionsHelp.get(),
                );
                let r = if !self.recording_disabled_by_rollback {
                    ui.checkbox(&mut s.record_sessions, "")
                } else {
                    ui.add_enabled(false, egui::Checkbox::new(&mut false, ""))
                };
                with_help(ui, r, Text::RecordSessionsHelp.get());
                ui.end_row();

                let debug_help = if vanilla {
                    format!(
                        "{} {}",
                        debug_level(level_val).2.get(),
                        Text::DebugHelp.get()
                    )
                } else {
                    Text::DebugSlippi.get().to_owned()
                };
                label_help(ui, Text::DebugLevel.get(), &debug_help);
                let level = &mut s.debug_level;
                let r = ui
                    .add_enabled_ui(vanilla, |ui| {
                        egui::ComboBox::from_id_salt("debug-level")
                            .selected_text(debug_level(if vanilla { *level } else { 0 }).1.get())
                            .width(260.0)
                            .show_ui(ui, |ui| {
                                for (l, name, _) in DEBUG_LEVELS {
                                    ui.selectable_value(level, l, name.get());
                                }
                            })
                            .response
                    })
                    .inner;
                with_help(ui, r, &debug_help);
                ui.end_row();
            });
        if vanilla && s.debug_level != 0 {
            ui.add_space(4.0);
            ui.colored_label(ui.visuals().warn_fg_color, Text::DebugWarning.get());
        } else if !vanilla {
            ui.add_space(4.0);
            ui.weak(Text::DebugSlippi.get());
        }
        ui.add_space(8.0);
        let r = ui.button(Text::ReportButton.get());
        if with_help(ui, r, Text::ReportHelp.get()).clicked() {
            action = Some(Action::ReportBug);
        }
        action
    }

    /// The Language setting: Automatic or a language, shown from the next frame.
    fn show_language(&mut self, ui: &mut egui::Ui) {
        section(ui, Text::SectionLanguage.get());
        let language = &mut self.settings.language;
        let was = *language;
        egui::Grid::new("language")
            .num_columns(2)
            .spacing([16.0, 8.0])
            .min_col_width(170.0)
            .show(ui, |ui| {
                label_help(ui, Text::Language.get(), Text::LanguageHelp.get());
                let r = egui::ComboBox::from_id_salt("language")
                    .selected_text(language.name())
                    .width(260.0)
                    .show_ui(ui, |ui| {
                        // Each language's name in its own script, loaded asynchronously.
                        for s in crate::fonts::Script::ALL {
                            crate::fonts::want_async(s);
                        }
                        if crate::fonts::loading() {
                            ui.ctx()
                                .request_repaint_after(std::time::Duration::from_millis(50));
                        }
                        for c in crate::text::Choice::all() {
                            ui.selectable_value(language, c, c.name());
                        }
                    });
                with_help(ui, r.response, Text::LanguageHelp.get());
                ui.end_row();
            });
        if *language != was {
            crate::text::choose(*language);
            // The lines made from the words, said again in the new language.
            self.look_at_save();
        }
    }
}

/// A section's heading.
fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(10.0);
    ui.strong(title);
    ui.separator();
}

/// A file's time as the panel says it: the local date and time to the minute (UTC off
/// Windows).
pub fn written_at(t: std::time::SystemTime) -> String {
    let secs = t
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let offset = local_offset();
    let local = (secs as i64 + offset).max(0) as u64;
    let (y, mo, d) = civil(local / 86_400);
    let (h, mi) = (local % 86_400 / 3600, local % 3600 / 60);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}")
}

/// The local time's offset from UTC now, in seconds.
fn local_offset() -> i64 {
    let [y, mo, d, h, mi, s] = crate::recording::local_now();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let days = crate::power::days_since_2000(y, mo, d) as i64 + 10_957;
    let local = days * 86_400 + i64::from(h * 3600 + mi * 60 + s);
    // Rounded to the quarter hour, which every time zone's offset is a multiple of.
    ((local - now) as f64 / 900.0).round() as i64 * 900
}

/// A date from days since 1970-01-01.
fn civil(days: u64) -> (u64, u64, u64) {
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y as u64, m as u64, d as u64)
}

/// The note over the game when a gated menu entry is refused (`gates`): a dark box with
/// white text near the bottom of the frame.
pub fn note(
    painter: &mut crate::ui::Painter,
    gpu: &crate::present::Gpu,
    text: &str,
    view: &wgpu::TextureView,
    w: u32,
    h: u32,
    scale: f32,
) -> Option<wgpu::SubmissionIndex> {
    let (input, ppp) = crate::present::overlay_input(&painter.ctx, w, h, scale);
    let size = egui::vec2(w as f32, h as f32) / ppp;
    let out = painter.ctx.run_ui(input, |ui| {
        egui::Area::new(egui::Id::new("gate-note"))
            .anchor(egui::Align2::CENTER_BOTTOM, [0.0, -size.y * 0.08])
            .show(ui.ctx(), |ui| {
                egui::Frame::new()
                    .fill(egui::Color32::from_black_alpha(210))
                    .inner_margin(12.0)
                    .corner_radius(4.0)
                    .show(ui, |ui| {
                        ui.set_max_width(size.x * 0.8);
                        ui.label(egui::RichText::new(text).color(egui::Color32::WHITE));
                    });
            });
    });
    painter.paint(gpu, out, view, w, h)
}

/// Where the Options list's line goes, as fractions of the game's 73:60 picture (its left edge
/// and its top): under the list's last entry, aligned with its entries.
pub const OPTIONS_LINE_AT: [f32; 2] = [0.075, 0.782];

/// The line under Melee's Options list ([`Text::OptionsLine`]) over a frame `w` by
/// `h` shown at `aspect`: placed in the game's own picture, which a widened frame keeps in its
/// middle and a stretched one stretches.
pub fn options_line(
    painter: &mut crate::ui::Painter,
    gpu: &crate::present::Gpu,
    aspect: Aspect,
    view: &wgpu::TextureView,
    w: u32,
    h: u32,
    scale: f32,
) -> Option<wgpu::SubmissionIndex> {
    let [left, top, pw, ph] = crate::present::picture(w, h);
    let game_w = if aspect.widen {
        ph * melee_render::frame::GAME_ASPECT
    } else {
        pw
    };
    let x = left + (pw - game_w) / 2.0 + OPTIONS_LINE_AT[0] * game_w;
    let y = top + OPTIONS_LINE_AT[1] * ph;
    let (input, ppp) = crate::present::overlay_input(&painter.ctx, w, h, scale);
    // The text's size follows the picture's, as the menu's own text does.
    let text = (ph / ppp * 0.026).max(9.0);
    let out = painter.ctx.run_ui(input, |ui| {
        egui::Area::new(egui::Id::new("options-line"))
            .fixed_pos(egui::pos2(x, y) / ppp)
            .show(ui.ctx(), |ui| {
                egui::Frame::new()
                    .fill(egui::Color32::from_black_alpha(170))
                    .inner_margin(egui::Margin::symmetric(8, 4))
                    .corner_radius(4.0)
                    .show(ui, |ui| {
                        ui.label(
                            egui::RichText::new(Text::OptionsLine.get())
                                .size(text)
                                .color(egui::Color32::WHITE),
                        );
                    });
            });
    });
    painter.paint(gpu, out, view, w, h)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picked() -> Settings {
        Settings {
            aspect: Aspect::wide(16.0 / 9.0),
            no_screen_shake: true,
            pal_stock_icons: true,
            fullscreen: true,
            hide_cursor: false,
            pause_on_settings: true,
            scale: 3,
            msaa: true,
            anisotropy: melee_gpu::Anisotropy::new(8),
            supersampling: 4,
            sharpening: true,
            sharpness: 70,
            screen_filter: ScreenFilter::Preset,
            preset_folder: "D:/slang-shaders".to_owned(),
            preset: "crt/crt-geom.slangp".to_owned(),
            fod_reflection: false,
            fod_reflection_res: 75.0,
            stadium_screen: false,
            stadium_screen_res: 85,
            fast_renderer: false,
            high_refresh: Mode::Off,
            present: Present::Immediate,
            reflex: ReflexMode::Boost,
            added_delay: 2,
            sim_delay: 0.35,
            panel_lag_ms: Some(4.5),
            tick_timing: Timing::Vrr,
            jit_margin: 2.5,
            record: false,
            replays: "D:/Slippi/melee-hd".to_owned(),
            compress_replays: true,
            click_video_to_pause: true,
            show_player_names: false,
            record_sessions: false,
            debug_level: 4,
            volume: 35,
            music: 60,
            audio_device: "Speakers (USB Audio)".to_owned(),
            audio_asio_device: "Focusrite USB ASIO".to_owned(),
            audio_mode: AudioMode::Exclusive,
            early_sfx: false,
            recordings: "D:/Slippi".to_owned(),
            ruleset: Ruleset::Slippi,
            slippi_save: true,
            disc_speed: DiscSpeed::Drive,
            controllers: picked_controllers(),
            low_spec: None,
            update_check: false,
            language: crate::text::Choice::Is("en"),
            read_only: false,
        }
    }

    /// A small xorshift, for random settings.
    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % n
        }
        fn pick<T: Copy>(&mut self, of: &[T]) -> T {
            of[self.below(of.len() as u64) as usize]
        }
        fn yes(&mut self) -> bool {
            self.below(2) == 1
        }
    }

    /// Random settings: every setting the panel shows, low-spec's and the rest (the
    /// controllers' and the folders' as [`picked`]'s), low-spec mode off.
    fn random(rng: &mut Rng) -> Settings {
        Settings {
            aspect: rng.pick(&Aspect::CHOICES.map(|(a, _)| a)),
            fullscreen: rng.yes(),
            hide_cursor: rng.yes(),
            pause_on_settings: rng.yes(),
            scale: rng.below(9) as u32,
            msaa: rng.yes(),
            anisotropy: rng.pick(&melee_gpu::Anisotropy::CHOICES),
            supersampling: rng.pick(&melee_gpu::post::Filters::SUPERSAMPLING),
            sharpening: rng.yes(),
            sharpness: rng.below(101) as u32,
            screen_filter: rng.pick(&ScreenFilter::CHOICES.map(|(f, _)| f)),
            fod_reflection: rng.yes(),
            fod_reflection_res: (5 + rng.below(36)) as f32 * 2.5,
            stadium_screen: rng.yes(),
            stadium_screen_res: MIN_STADIUM_SCREEN_RES
                + rng.below((MAX_STADIUM_SCREEN_RES - MIN_STADIUM_SCREEN_RES + 1) as u64) as u32,
            fast_renderer: rng.yes(),
            high_refresh: rng.pick(&[Mode::Off, Mode::Interpolate, Mode::Extrapolate]),
            present: rng.pick(&Present::CHOICES.map(|(p, _)| p)),
            added_delay: rng.below(16) as u32,
            sim_delay: rng.below(20) as f32 / 20.0,
            panel_lag_ms: if rng.yes() {
                Some(rng.below(51) as f32 * 0.5)
            } else {
                None
            },
            tick_timing: rng.pick(&Timing::CHOICES.map(|(t, _)| t)),
            jit_margin: rng.below(33) as f32 / 4.0,
            record: rng.yes(),
            click_video_to_pause: rng.yes(),
            show_player_names: rng.yes(),
            record_sessions: rng.yes(),
            debug_level: rng.pick(&[0, 3, 4]),
            volume: rng.below(101) as u32,
            music: rng.below(101) as u32,
            audio_mode: rng.pick(&[AudioMode::Shared, AudioMode::Exclusive, AudioMode::Asio]),
            early_sfx: rng.yes(),
            ruleset: rng.pick(&[Ruleset::Vanilla, Ruleset::Slippi]),
            slippi_save: rng.yes(),
            disc_speed: rng.pick(&[DiscSpeed::Fast, DiscSpeed::Drive]),
            ..picked()
        }
    }

    /// Through the settings file and back, as quitting and starting again does.
    fn kept(s: &Settings) -> Settings {
        let mut back = Settings::default();
        back.restore(&s.save(), &Given::default());
        back
    }

    /// Low-spec mode sets what design call 3 lists and nothing else; switched off, every
    /// setting is as it was, for random settings, and the same across a quit while it's on.
    #[test]
    fn low_spec_gives_every_setting_back() {
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        for _ in 0..2000 {
            let was = random(&mut rng);
            let mut s = was.clone();
            s.low_spec_on();
            let low = Settings {
                scale: 1,
                msaa: false,
                anisotropy: melee_gpu::Anisotropy::OFF,
                supersampling: 1,
                sharpening: false,
                screen_filter: ScreenFilter::None,
                fod_reflection: false,
                stadium_screen: false,
                fast_renderer: true,
                high_refresh: Mode::Off,
                low_spec: s.low_spec.clone(),
                ..was.clone()
            };
            assert_eq!(s, low);
            assert_eq!(kept(&s), s, "{}", s.save());
            // On again changes nothing.
            s.low_spec_on();
            assert_eq!(s, low);
            let mut quit = kept(&s);
            s.low_spec_off();
            assert_eq!(s, was);
            quit.low_spec_off();
            assert_eq!(quit, was);
            // Off again changes nothing.
            s.low_spec_off();
            assert_eq!(s, was);
        }
    }

    /// A setting the player changed while low-spec mode was on keeps the change when it goes
    /// off (design call 3), on its own list's and anything else; the rest come back.
    #[test]
    fn a_change_while_low_spec_survives() {
        let mut rng = Rng(0x2545_f491_4f6c_dd1d);
        let mut kept_changes = 0;
        for _ in 0..2000 {
            let was = random(&mut rng);
            // The panel sets High refresh on or off; Interpolate is the command line's.
            let other = random(&mut rng);
            let other = Settings {
                high_refresh: Mode::from_setting(other.high_refresh.setting()).unwrap(),
                ..other
            };
            let mut s = was.clone();
            s.low_spec_on();
            let mut want = was.clone();
            for l in &LOW_SPEC {
                let v = (l.get)(&other);
                if rng.yes() && v != l.low {
                    (l.set)(&mut s, &v);
                    (l.set)(&mut want, &v);
                    kept_changes += 1;
                }
            }
            s.volume = other.volume;
            want.volume = other.volume;
            if rng.yes() {
                s = kept(&s);
            }
            s.low_spec_off();
            assert_eq!(s, want);
        }
        assert!(kept_changes > 1000);
        // Changed and changed back to the low value counts as unchanged.
        let was = Settings {
            scale: 3,
            ..Settings::default()
        };
        let mut s = was.clone();
        s.low_spec_on();
        s.scale = 5;
        s.scale = 1;
        s.low_spec_off();
        assert_eq!(s, was);
    }

    /// Each of [`LOW_SPEC`]'s settings is the file's own: its key and low value read as the
    /// settings file reads them.
    #[test]
    fn low_spec_names_the_files_settings() {
        let mut rng = Rng(0xd1b5_4a32_d192_ed03);
        for _ in 0..200 {
            let mut s = random(&mut rng);
            for l in &LOW_SPEC {
                // Versioned: an older file's `high-refresh = off` moves to on.
                s.restore(
                    &format!(
                        "{} = {}\nsettings-version = {SETTINGS_VERSION}\n",
                        l.key, l.low
                    ),
                    &Given::default(),
                );
                assert_eq!((l.get)(&s), l.low, "{}", l.key);
                let mut set = random(&mut rng);
                assert!((l.set)(&mut set, l.low));
                assert_eq!((l.get)(&set), l.low);
                assert!(!(l.set)(&mut set, "sometimes"));
            }
        }
    }

    /// The file keeps low-spec mode's lines; ones it can't read change nothing, and a file
    /// without them leaves the mode as it is.
    #[test]
    fn low_spec_is_kept() {
        let mut s = Settings {
            scale: 0,
            msaa: true,
            high_refresh: Mode::Interpolate,
            ..Settings::default()
        };
        s.low_spec_on();
        let file = s.save();
        assert!(
            file.contains(
                "low-spec = on\nlow-spec-saved = scale = auto\nlow-spec-saved = msaa = 4\nlow-spec-saved = fod-reflection = on\nlow-spec-saved = stadium-screen = on\nlow-spec-saved = high-refresh = interpolate\n"
            ),
            "{file}"
        );
        assert!(Settings::default().save().contains("low-spec = off\n"));
        let mut back = Settings::default();
        back.restore(
            "low-spec = on\nlow-spec-saved = scale = 9\nlow-spec-saved = volume = 3\nlow-spec-saved = msaa\nlow-spec-saved = renderer = exact\n",
            &Given::default(),
        );
        assert_eq!(back.low_spec, Some(vec![("renderer", "exact".to_owned())]));
        back.restore("volume = 20\n", &Given::default());
        assert!(back.low_spec.is_some());
        back.restore("low-spec = sometimes\n", &Given::default());
        assert!(back.low_spec.is_some());
        back.restore("low-spec = off\n", &Given::default());
        assert_eq!(back.low_spec, None);
    }

    /// `hide-cursor` defaults to on, round-trips `on` and `off`, and stays on when absent from
    /// an older `settings.txt` file.
    #[test]
    fn hide_cursor_defaults_on_and_round_trips() {
        let mut s = Settings::default();
        assert!(s.hide_cursor);
        assert!(s.save().contains("hide-cursor = on\n"));

        s.hide_cursor = false;
        let saved_off = s.save();
        assert!(saved_off.contains("hide-cursor = off\n"));
        let mut back = Settings::default();
        back.restore(&saved_off, &Given::default());
        assert!(!back.hide_cursor);

        // Switching back to on round-trips cleanly.
        back.hide_cursor = true;
        let saved_on = back.save();
        let mut back2 = Settings {
            hide_cursor: false,
            ..Settings::default()
        };
        back2.restore(&saved_on, &Given::default());
        assert!(back2.hide_cursor);

        // Older settings file without `hide-cursor` keeps default true.
        let mut legacy = Settings::default();
        legacy.restore(
            "fullscreen = true\nsettings-version = 2\n",
            &Given::default(),
        );
        assert!(legacy.hide_cursor);

        // Unrecognized value leaves the setting untouched.
        legacy.restore("hide-cursor = sometimes\n", &Given::default());
        assert!(legacy.hide_cursor);
    }

    /// `click-video-to-pause` defaults to off, round-trips `on` and `off`, and stays off when
    /// absent from an older `settings.txt` file or given an unrecognized value.
    #[test]
    fn click_video_to_pause_defaults_off_and_round_trips() {
        let mut s = Settings::default();
        assert!(!s.click_video_to_pause);
        assert!(s.save().contains("click-video-to-pause = off\n"));

        s.click_video_to_pause = true;
        let saved_on = s.save();
        assert!(saved_on.contains("click-video-to-pause = on\n"));
        let mut back = Settings::default();
        back.restore(&saved_on, &Given::default());
        assert!(back.click_video_to_pause);

        back.click_video_to_pause = false;
        let saved_off = back.save();
        let mut back2 = Settings {
            click_video_to_pause: true,
            ..Settings::default()
        };
        back2.restore(&saved_off, &Given::default());
        assert!(!back2.click_video_to_pause);

        // Older settings file without `click-video-to-pause` keeps default false.
        let mut legacy = Settings::default();
        legacy.restore(
            "fullscreen = true\nsettings-version = 2\n",
            &Given::default(),
        );
        assert!(!legacy.click_video_to_pause);

        // Unrecognized value leaves the setting untouched.
        legacy.restore("click-video-to-pause = maybe\n", &Given::default());
        assert!(!legacy.click_video_to_pause);
    }

    /// `show-player-names` defaults to on, round-trips `on` and `off`, and stays on when absent
    /// from an older `settings.txt` file or given an unrecognized value.
    #[test]
    fn show_player_names_defaults_on_and_round_trips() {
        let mut s = Settings::default();
        assert!(s.show_player_names);
        assert!(s.save().contains("show-player-names = on\n"));

        s.show_player_names = false;
        let saved_off = s.save();
        assert!(saved_off.contains("show-player-names = off\n"));
        let mut back = Settings::default();
        back.restore(&saved_off, &Given::default());
        assert!(!back.show_player_names);

        back.show_player_names = true;
        let saved_on = back.save();
        let mut back2 = Settings {
            show_player_names: false,
            ..Settings::default()
        };
        back2.restore(&saved_on, &Given::default());
        assert!(back2.show_player_names);

        // Older settings file without `show-player-names` keeps default true.
        let mut legacy = Settings::default();
        legacy.restore(
            "fullscreen = true\nsettings-version = 2\n",
            &Given::default(),
        );
        assert!(legacy.show_player_names);

        // Unrecognized value leaves the setting untouched.
        legacy.restore("show-player-names = maybe\n", &Given::default());
        assert!(legacy.show_player_names);
    }

    /// Fountain of Dreams reflection and Pokémon Stadium screen default on at 50% / 60%,
    /// round-trip through `settings.txt` (including fractional 12.5% and boundary percentages),
    /// keep defaults when absent from legacy files, reject out-of-range values, and toggle off
    /// and back cleanly under Low-spec mode while keeping the chosen slider percentages.
    #[test]
    fn corner_copy_settings_default_round_trip_and_low_spec() {
        let s = Settings::default();
        assert!(s.fod_reflection);
        assert_eq!(s.fod_reflection_res, DEFAULT_FOD_REFLECTION_RES);
        assert_eq!(s.fod_reflection_ratio(), Some(0.50));
        assert!(s.stadium_screen);
        assert_eq!(s.stadium_screen_res, DEFAULT_STADIUM_SCREEN_RES);
        assert_eq!(s.stadium_screen_ratio(), Some(0.60));
        let saved = s.save();
        assert!(saved.contains("fod-reflection = on\n"));
        assert!(saved.contains("fod-reflection-resolution = 50\n"));
        assert!(saved.contains("stadium-screen = on\n"));
        assert!(saved.contains("stadium-screen-resolution = 60\n"));

        for (fod_on, fod_res, ps_on, ps_res) in [
            (true, 12.5_f32, true, 39u32),
            (true, 25.0, true, 60),
            (true, 75.0, true, 80),
            (true, 100.0, true, 94),
            (false, 50.0, false, 60),
            (false, 12.5, true, 94),
        ] {
            let was = Settings {
                fod_reflection: fod_on,
                fod_reflection_res: fod_res,
                stadium_screen: ps_on,
                stadium_screen_res: ps_res,
                ..Settings::default()
            };
            let back = kept(&was);
            assert_eq!(back, was, "{}", was.save());
            assert_eq!(
                back.fod_reflection_ratio(),
                fod_on.then_some(fod_res / 100.0)
            );
            assert_eq!(
                back.stadium_screen_ratio(),
                ps_on.then_some(ps_res as f32 / 100.0)
            );
        }

        // Absent keys in an older settings.txt preserve defaults (On at 50% / 60%).
        let mut legacy = Settings::default();
        legacy.restore(
            "fullscreen = true\nsettings-version = 2\n",
            &Given::default(),
        );
        assert!(legacy.fod_reflection && legacy.fod_reflection_res == 50.0);
        assert!(legacy.stadium_screen && legacy.stadium_screen_res == 60);

        // Out-of-range or malformed values leave the settings untouched.
        legacy.restore(
            "fod-reflection = maybe\nfod-reflection-resolution = 10\nfod-reflection-resolution = 101\nfod-reflection-resolution = NaN\nstadium-screen = maybe\nstadium-screen-resolution = 38\nstadium-screen-resolution = 95\n",
            &Given::default(),
        );
        assert!(legacy.fod_reflection && legacy.fod_reflection_res == 50.0);
        assert!(legacy.stadium_screen && legacy.stadium_screen_res == 60);

        // Low-spec turns both off while keeping slider percentages, and restores both cleanly.
        let mut ls = Settings {
            fod_reflection: true,
            fod_reflection_res: 75.0,
            stadium_screen: true,
            stadium_screen_res: 85,
            ..Settings::default()
        };
        ls.low_spec_on();
        assert!(!ls.fod_reflection && ls.fod_reflection_ratio().is_none());
        assert!(!ls.stadium_screen && ls.stadium_screen_ratio().is_none());
        assert_eq!(ls.fod_reflection_res, 75.0);
        assert_eq!(ls.stadium_screen_res, 85);
        ls.low_spec_off();
        assert!(ls.fod_reflection && ls.fod_reflection_res == 75.0);
        assert!(ls.stadium_screen && ls.stadium_screen_res == 85);
    }

    /// The switch's help line, its list from [`LOW_SPEC`].
    #[test]
    fn low_spec_help_lists_what_it_turns_off() {
        assert_eq!(
            low_spec_help(),
            "Turns off what costs the most to draw: resolutions above the console's, antialiasing, texture filtering, supersampling, sharpening, the screen filter, high-res Fountain of Dreams reflection, high-res Pokémon Stadium screen, the exact renderer and high refresh. Turning it off puts your settings back."
        );
    }

    /// Ports placed (one gamepad away, one device on no port) and two devices rebound.
    fn picked_controllers() -> melee_input::Config {
        use melee_input::{Bindings, Chosen, DeviceId, Source, Target};
        let pad = DeviceId::Gamepad {
            uuid: [0x5e; 16],
            nth: 1,
        };
        let mut c = melee_input::Config {
            ports: vec![
                Chosen {
                    device: DeviceId::Adapter(1),
                    port: Some(0),
                    name: melee_input::ports::adapter_name(1),
                },
                Chosen {
                    device: pad.clone(),
                    port: Some(3),
                    name: "Xbox Wireless Controller (2)".into(),
                },
                Chosen {
                    device: DeviceId::Keyboard,
                    port: None,
                    name: "Keyboard".into(),
                },
            ],
            ..Default::default()
        };
        // A gamepad set to read exact, the keyboard on the box layout with a key moved.
        c.set_exact(&pad, true);
        let mut keys = melee_input::boxes::BoxKeys::default();
        keys.set(melee_phob::haybox::Button::Mb2, Some("Digit6".into()));
        c.set_box_layout(&DeviceId::Keyboard, Some(keys));
        let mut b = Bindings::keyboard();
        b.set(Target::A, Some(Source::Key("Space".into())));
        b.set(Target::Modifier, None);
        c.set_bindings(&DeviceId::Keyboard, b);
        let mut b = Bindings::gamepad();
        b.set(
            Target::Z,
            Some(Source::Button(melee_input::gilrs::Button::LeftTrigger)),
        );
        b.set(
            Target::CUp,
            Some(Source::Axis(melee_input::gilrs::Axis::RightStickY, false)),
        );
        c.set_bindings(&pad, b);
        c
    }

    /// The controllers' settings replace what was set, all together; a file without them
    /// leaves them as they were.
    #[test]
    fn the_controllers_come_back() {
        let mut s = Settings::default();
        s.restore(&picked().save(), &Given::default());
        assert_eq!(s.controllers, picked_controllers());
        // Over other ports set, the file's replace them.
        let mut other = Settings::default();
        other.controllers.ports.push(melee_input::Chosen {
            device: melee_input::DeviceId::Adapter(3),
            port: Some(2),
            name: String::new(),
        });
        other.restore(&picked().save(), &Given::default());
        assert_eq!(other.controllers, picked_controllers());
        let mut s = Settings {
            controllers: picked_controllers(),
            ..Settings::default()
        };
        s.restore("volume = 20\n", &Given::default());
        assert_eq!(s.controllers, picked_controllers());
        // Nothing set saves no controllers' lines.
        assert!(!Settings::default().save().contains("port ="));
    }

    #[test]
    fn the_settings_come_back() {
        for aspect in Aspect::CHOICES.map(|(a, _)| a) {
            for mode in [Mode::Off, Mode::Extrapolate] {
                let was = Settings {
                    aspect,
                    high_refresh: mode,
                    ..picked()
                };
                let mut s = Settings::default();
                s.restore(&was.save(), &Given::default());
                assert_eq!(s, was, "{}", was.save());
            }
        }
    }

    #[test]
    fn the_command_line_wins() {
        let mut s = Settings {
            scale: 2,
            aspect: Aspect::STRETCHED,
            ..Settings::default()
        };
        let given = Given {
            scale: true,
            aspect: true,
            ..Given::default()
        };
        s.restore(&picked().save(), &given);
        assert_eq!((s.scale, s.aspect), (2, Aspect::STRETCHED));
        assert!(s.msaa && !s.record_sessions);
    }

    /// Texture filtering, Supersampling and Sharpening are off by default (design call 15: they
    /// change the picture from the console's), so the present is the plain blit; each comes back
    /// from the file, and a value that isn't a choice leaves it as it was.
    #[test]
    fn the_filters_are_off_by_default_and_come_back() {
        let s = Settings::default();
        assert!(s.anisotropy.is_off() && s.supersampling == 1 && !s.sharpening);
        assert!(s.filters().is_off());
        for a in melee_gpu::Anisotropy::CHOICES {
            for ss in melee_gpu::post::Filters::SUPERSAMPLING {
                for sharp in [None, Some(0), Some(35), Some(100)] {
                    let was = Settings {
                        anisotropy: a,
                        supersampling: ss,
                        sharpening: sharp.is_some(),
                        sharpness: sharp.unwrap_or(DEFAULT_SHARPNESS),
                        ..Settings::default()
                    };
                    let mut s = Settings::default();
                    s.restore(&was.save(), &Given::default());
                    assert_eq!(s, was, "{}", was.save());
                    assert_eq!(
                        s.filters(),
                        melee_gpu::post::Filters {
                            supersampling: ss,
                            sharpening: sharp,
                            screen: melee_gpu::post::Screen::None,
                        }
                    );
                }
            }
        }
        let mut s = Settings::default();
        s.restore(
            "texture-filtering = 3\nsupersampling = 8\nsharpening = maybe\nsharpening-strength = 101\n",
            &Given::default(),
        );
        assert_eq!(s, Settings::default());
        let given = Given {
            anisotropy: true,
            supersampling: true,
            sharpening: true,
            screen_filter: true,
            ..Given::default()
        };
        let mut s = Settings::default();
        s.restore(&picked().save(), &given);
        assert_eq!(s.filters(), melee_gpu::post::Filters::OFF);
        assert!(s.anisotropy.is_off());
    }

    /// The Screen filter is none by default (design call 15), and comes back from the file with
    /// its preset's folder and path; a preset not yet picked draws nothing, a value that isn't
    /// a choice leaves it as it was, and the command line's wins.
    #[test]
    fn the_screen_filter_is_none_by_default_and_comes_back() {
        use melee_gpu::post::Screen;
        let s = Settings::default();
        assert_eq!(
            (s.screen_filter, s.filters().screen),
            (ScreenFilter::None, Screen::None)
        );
        for (f, _) in ScreenFilter::CHOICES {
            for (folder, preset) in [
                ("", ""),
                ("D:/shaders", ""),
                ("D:/shaders", "crt/a b.slangp"),
            ] {
                let was = Settings {
                    screen_filter: f,
                    preset_folder: folder.to_owned(),
                    preset: preset.to_owned(),
                    ..Settings::default()
                };
                assert_eq!(kept(&was), was, "{}", was.save());
                let screen = match f {
                    ScreenFilter::None => Screen::None,
                    ScreenFilter::Crt => Screen::Crt,
                    ScreenFilter::Royale => Screen::Royale(crate::pipelines::presets_dir()),
                    ScreenFilter::Preset if preset.is_empty() => Screen::None,
                    ScreenFilter::Preset => {
                        Screen::Preset(std::path::Path::new(folder).join(preset))
                    }
                };
                assert_eq!(was.filters().screen, screen);
                assert_eq!(was.filters().is_off(), screen == Screen::None);
            }
        }
        let mut s = Settings::default();
        s.restore("screen-filter = sepia\n", &Given::default());
        assert_eq!(s, Settings::default());
        // CRT (royale) is kept as `crt-royale`, drawn by the built-in preset.
        s.restore("screen-filter = crt-royale\n", &Given::default());
        assert_eq!(s.screen_filter, ScreenFilter::Royale);
        assert!(s.save().contains("screen-filter = crt-royale\n"));
        assert!(matches!(s.filters().screen, Screen::Royale(_)));
        let given = Given {
            screen_filter: true,
            ..Given::default()
        };
        let mut s = Settings::default();
        s.restore(&picked().save(), &given);
        assert_eq!(s.filters().screen, Screen::None);
        assert!(s.preset_folder.is_empty() && s.preset.is_empty());
    }

    /// The presets in a folder are listed from it and the folders in it, by their paths from
    /// it, `.slangp` files alone (in any case), sorted.
    #[test]
    fn presets_are_listed_from_the_folder_down() {
        let dir = std::env::temp_dir().join(format!("melee-hd-presets-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for f in [
            "b/z.slangp",
            "b/c/y.SLANGP",
            "a.slangp",
            "a.slang",
            "b/readme.txt",
            ".git/x.slangp",
        ] {
            let path = dir.join(f);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        }
        assert_eq!(presets_in(&dir), ["a.slangp", "b/c/y.SLANGP", "b/z.slangp"]);
        assert!(presets_in(&dir.join("none")).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The fast renderer is the default (Sarah, 2026-11-20); a file that names the exact one
    /// keeps it, and one that names neither takes the default.
    #[test]
    fn the_fast_renderer_is_the_default() {
        assert!(Settings::default().fast_renderer);
        let mut s = Settings::default();
        s.restore("renderer = exact\n", &Given::default());
        assert!(!s.fast_renderer);
        let mut s = Settings::default();
        s.restore("msaa = 4\n", &Given::default());
        assert!(s.fast_renderer);
    }

    /// The update check is on by default (design call 11), and a file kept before it existed
    /// leaves it on; the file keeps it off.
    #[test]
    fn the_update_check_is_on_by_default() {
        assert!(Settings::default().update_check);
        let mut s = Settings::default();
        s.restore(
            "renderer = exact\nsettings-version = 2\n",
            &Given::default(),
        );
        assert!(s.update_check);
        s.restore("update-check = off\n", &Given::default());
        assert!(!s.update_check);
        assert!(s.save().contains("update-check = off\n"));
        s.restore("update-check = on\n", &Given::default());
        assert!(s.update_check);
    }

    /// High refresh and just-in-time ticks are on by default; an older file's Interpolate reads
    /// as on, and the file keeps on or off.
    #[test]
    fn high_refresh_and_timing_defaults() {
        let s = Settings::default();
        assert_eq!(
            (s.high_refresh, s.tick_timing),
            (Mode::Extrapolate, Timing::Auto)
        );
        let mut s = Settings::default();
        s.restore("high-refresh = interpolate\n", &Given::default());
        assert_eq!(s.high_refresh, Mode::Extrapolate);
        s.restore(
            "high-refresh = off\nsettings-version = 2\n",
            &Given::default(),
        );
        assert_eq!(s.high_refresh, Mode::Off);
        let given = Settings {
            high_refresh: Mode::Interpolate,
            ..Settings::default()
        };
        assert!(given.save().contains("high-refresh = on\n"));
    }

    /// A settings file from before the new defaults (no version) that holds the old ones moves
    /// to the new once, keeping anything else it chose; one with the version keeps the old
    /// defaults as the player's choice, and the move writes the version.
    #[test]
    fn old_settings_move_to_the_new_defaults_once() {
        let restored = |text: &str, given: &Given| {
            let mut s = Settings::default();
            s.restore(text, given);
            (s.tick_timing, s.high_refresh)
        };
        let old = "tick-timing = timer\nhigh-refresh = off\nvolume = 50\n";
        assert_eq!(
            restored(old, &Given::default()),
            (Timing::Auto, Mode::Extrapolate)
        );
        // The old code's other values are kept (`interpolate` reads as on).
        assert_eq!(
            restored(
                "tick-timing = vrr\nhigh-refresh = interpolate\n",
                &Given::default()
            ),
            (Timing::Vrr, Mode::Extrapolate)
        );
        // Turned off after the move: kept.
        let mut s = Settings::default();
        s.restore(old, &Given::default());
        s.tick_timing = Timing::Timer;
        s.high_refresh = Mode::Off;
        let saved = s.save();
        assert!(saved.contains("settings-version = 2\n"));
        assert_eq!(
            restored(&saved, &Given::default()),
            (Timing::Timer, Mode::Off)
        );
        // The command line still wins over both.
        let given = Given {
            tick_timing: true,
            high_refresh: true,
            ..Given::default()
        };
        let mut s = Settings {
            tick_timing: Timing::Timer,
            high_refresh: Mode::Off,
            ..Settings::default()
        };
        s.restore(old, &given);
        assert_eq!((s.tick_timing, s.high_refresh), (Timing::Timer, Mode::Off));
    }

    #[test]
    fn an_unreadable_file_changes_nothing() {
        let mut s = Settings::default();
        s.restore(
            "aspect = 1:2\nfullscreen = maybe\nscale = 9\nmsaa = 2\nadded-delay = -1\nhigh-refresh = sometimes\ntick-timing = soon\njit-margin = 99\nrecord = perhaps\nvolume = 101\nmusic = 101\naudio-exclusive = sometimes\nearly-sfx = soon\nlow-spec = maybe\nlow-spec-saved = scale = 99\n\u{0}garbage\n",
            &Given::default(),
        );
        assert_eq!(s, Settings::default());
    }

    /// The launcher's last match file still gives its display and latency settings.
    #[test]
    fn the_launchers_file_is_read() {
        let mut s = Settings::default();
        s.restore(
            "p1 = fox\nstage = fd\nscale = 4\nmsaa = 4\npresent = fifo\nrecord = off\n",
            &Given::default(),
        );
        assert_eq!(
            (s.scale, s.msaa, s.present, s.record),
            (4, true, Present::Fifo, false)
        );
    }

    /// The developer setting keeps its level, off by default, and nothing else reads as one.
    #[test]
    fn the_debug_level_is_kept() {
        assert_eq!(Settings::default().debug_level, 0);
        for level in [0, 3, 4] {
            let s = Settings {
                debug_level: level,
                ..Settings::default()
            };
            let mut back = Settings::default();
            back.restore(&s.save(), &Given::default());
            assert_eq!(back, s);
        }
        let mut s = Settings::default();
        s.restore("debug-level = 2\n", &Given::default());
        assert_eq!(s.debug_level, 0);
    }

    /// The Ruleset setting is kept, the default ([`DEFAULT_RULESET`]) until one is picked, and the
    /// command line's wins; nothing else reads as one.
    #[test]
    fn the_ruleset_is_kept() {
        assert_eq!(Settings::default().ruleset, DEFAULT_RULESET);
        for r in [Ruleset::Vanilla, Ruleset::Slippi] {
            let s = Settings {
                ruleset: r,
                ..Settings::default()
            };
            let mut back = Settings::default();
            back.restore(&s.save(), &Given::default());
            assert_eq!(back, s);
            assert_eq!(parse_ruleset(ruleset_key(r)), Some(r));
        }
        let mut s = Settings::default();
        s.restore("ruleset = dolphin\n", &Given::default());
        assert_eq!(s.ruleset, DEFAULT_RULESET);
        let given = Given {
            ruleset: true,
            ..Given::default()
        };
        let mut s = Settings {
            ruleset: Ruleset::Vanilla,
            ..Settings::default()
        };
        s.restore("ruleset = slippi\n", &given);
        assert_eq!(s.ruleset, Ruleset::Vanilla);
    }

    /// Disc speed defaults to Fast, round-trips `fast` and `drive`, accepts `console` as an
    /// alias for `drive`, ignores unrecognized values, and lets `--disc-speed` win over
    /// `settings.txt`.
    #[test]
    fn the_disc_speed_is_kept() {
        assert_eq!(Settings::default().disc_speed, DEFAULT_DISC_SPEED);
        assert_eq!(DEFAULT_DISC_SPEED, DiscSpeed::Fast);
        assert!(Settings::default().save().contains("disc-speed = fast\n"));
        for d in [DiscSpeed::Fast, DiscSpeed::Drive] {
            let s = Settings {
                disc_speed: d,
                ..Settings::default()
            };
            let saved = s.save();
            assert!(
                saved.contains(&format!("disc-speed = {}\n", disc_speed_key(d))),
                "{saved}"
            );
            let mut back = Settings::default();
            back.restore(&saved, &Given::default());
            assert_eq!(back, s);
            assert_eq!(parse_disc_speed(disc_speed_key(d)), Some(d));
        }
        // `console` is accepted as an alias and written canonically as `drive`.
        let mut s = Settings::default();
        s.restore("disc-speed = console\n", &Given::default());
        assert_eq!(s.disc_speed, DiscSpeed::Drive);
        assert!(s.save().contains("disc-speed = drive\n"));

        // Unrecognized value leaves the setting untouched.
        s.restore("disc-speed = warp\n", &Given::default());
        assert_eq!(s.disc_speed, DiscSpeed::Drive);

        // Legacy settings file without `disc-speed` keeps default Fast.
        let mut legacy = Settings::default();
        legacy.restore(
            "fullscreen = true\nsettings-version = 2\n",
            &Given::default(),
        );
        assert_eq!(legacy.disc_speed, DiscSpeed::Fast);

        // CLI `--disc-speed` (`given.disc_speed == true`) stays separate in `Args` so restoring
        // `settings.txt` preserves the user's saved console preference on a no-edit Settings close.
        let given = Given {
            disc_speed: true,
            ..Given::default()
        };
        let mut s = Settings::default();
        s.restore("disc-speed = drive\n", &given);
        assert_eq!(s.disc_speed, DiscSpeed::Drive);
        assert!(s.save().contains("disc-speed = drive\n"));
    }

    /// Changing Disc speed (or Ruleset / Memory card) from the running console's value triggers
    /// `game_needs_restart()` until the running session matches again.
    #[test]
    fn disc_speed_change_requires_restart() {
        let mut panel = Panel::new(Settings::default(), String::new());
        assert_eq!(panel.running_disc_speed, DiscSpeed::Fast);
        assert!(!panel.game_needs_restart());

        panel.settings.disc_speed = DiscSpeed::Drive;
        assert!(panel.game_needs_restart());

        panel.running_disc_speed = DiscSpeed::Drive;
        assert!(!panel.game_needs_restart());

        panel.settings.disc_speed = DiscSpeed::Fast;
        assert!(panel.game_needs_restart());

        panel.settings.disc_speed = DiscSpeed::Drive;
        assert!(!panel.game_needs_restart());

        // Ruleset and Memory card mismatches also report restart-required.
        panel.settings.slippi_save = true;
        assert!(panel.game_needs_restart());
        panel.running_card = true;
        assert!(!panel.game_needs_restart());

        panel.settings.ruleset = Ruleset::Vanilla;
        assert!(panel.game_needs_restart());
    }

    #[test]
    fn disc_speed_restart_notice_tracks_effective_next_boot_speed_with_cli_override() {
        let mut panel = Panel::new(
            Settings {
                disc_speed: DiscSpeed::Drive,
                ..Settings::default()
            },
            String::new(),
        );
        panel.cli_disc_speed = Some(DiscSpeed::FastFlat);
        panel.running_disc_speed = DiscSpeed::FastFlat;

        // Before editing in Settings, Restart Melee still boots `FastFlat` (CLI override),
        // so saved `Drive` must NOT trigger a misleading restart notice.
        assert_eq!(panel.next_boot_disc_speed(), DiscSpeed::FastFlat);
        assert!(!panel.game_needs_restart());

        // Explicitly picking `Drive` (even though it was already saved) sets `disc_speed_edited`,
        // flips effective next-boot speed to `Drive`, and shows the restart notice.
        panel.disc_speed_edited = true;
        assert_eq!(panel.next_boot_disc_speed(), DiscSpeed::Drive);
        assert!(panel.game_needs_restart());
    }

    /// Only the Slippi ruleset saves replays, and a `settings.txt` with `record = on` under
    /// Vanilla stays as it was: Save replays stays on, kept for the Slippi ruleset, and is
    /// written back unchanged.
    #[test]
    fn save_replays_is_kept_under_vanilla() {
        assert!(!crate::saves_replays(Ruleset::Vanilla));
        assert!(crate::saves_replays(Ruleset::Slippi));
        let file = "ruleset = vanilla\nrecord = on\nreplays = D:/replays\n";
        let mut s = Settings::default();
        s.restore(file, &Given::default());
        assert_eq!((s.ruleset, s.record), (Ruleset::Vanilla, true));
        assert_eq!(s.replays, "D:/replays");
        let mut back = Settings::default();
        back.restore(&s.save(), &Given::default());
        assert_eq!(back, s);
        assert!(s.save().contains("\nrecord = on\n"), "{}", s.save());
    }

    /// Save replays follows the ruleset chosen, not the one Melee runs: chosen Slippi, it can be
    /// changed while Vanilla still runs; chosen Vanilla, it's off and greyed while Slippi still
    /// runs; either way with the note that it applies from the next start.
    #[test]
    fn save_replays_follows_the_chosen_ruleset() {
        let (v, s) = (Ruleset::Vanilla, Ruleset::Slippi);
        assert_eq!(
            replays_box(s, v),
            (true, Text::ReplaysSlippiHelp, Some(Text::ReplaysNextStart))
        );
        assert_eq!(
            replays_box(v, s),
            (false, Text::ReplaysVanilla, Some(Text::ReplaysNextStart))
        );
        assert_eq!(replays_box(s, s), (true, Text::ReplaysSlippiHelp, None));
        assert_eq!(replays_box(v, v), (false, Text::ReplaysVanilla, None));
    }

    /// The audio settings come back, legacy `audio-exclusive` files remain compatible, ASIO mode
    /// round-trips with its own driver name, and the command line wins; no device is the default.
    #[test]
    fn the_audio_settings_are_kept() {
        let mut s = Settings::default();
        assert_eq!(
            (s.volume, s.music, s.early_sfx, s.output()),
            (100, 100, true, melee_audio::OutputOptions::default())
        );
        s.restore(&picked().save(), &Given::default());
        assert_eq!(
            (s.volume, s.music, s.audio_mode, s.early_sfx),
            (35, 60, AudioMode::Exclusive, false)
        );
        assert_eq!(s.output().device.as_deref(), Some("Speakers (USB Audio)"));
        assert!(s.output().exclusive);
        assert!(!s.output().asio);

        // Legacy settings.txt with only `audio-exclusive = on` (no `audio-mode` line).
        let mut legacy = Settings::default();
        legacy.restore("audio-exclusive = on\n", &Given::default());
        assert_eq!(legacy.audio_mode, AudioMode::Exclusive);

        // ASIO mode round-trips and uses `audio_asio_device` without clobbering `audio_device`.
        let mut asio = picked();
        asio.audio_mode = AudioMode::Asio;
        let saved = asio.save();
        let mut back = Settings::default();
        back.restore(&saved, &Given::default());
        assert_eq!(back.audio_mode, AudioMode::Asio);
        assert_eq!(back.audio_device, "Speakers (USB Audio)");
        assert_eq!(back.audio_asio_device, "Focusrite USB ASIO");
        assert_eq!(
            back.output(),
            melee_audio::OutputOptions {
                exclusive: false,
                asio: true,
                device: Some("Focusrite USB ASIO".to_owned()),
            }
        );

        // `audio-mode` overrides legacy `audio-exclusive` regardless of line order.
        let mut ordered = Settings::default();
        ordered.restore(
            "audio-mode = asio\naudio-exclusive = on\n",
            &Given::default(),
        );
        assert_eq!(ordered.audio_mode, AudioMode::Asio);

        // Command-line override wins over settings.txt.
        let mut s = Settings::default();
        let given = Given {
            audio_exclusive: true,
            ..Given::default()
        };
        s.restore(
            "audio-exclusive = on\naudio-mode = asio\naudio-device = \n",
            &given,
        );
        assert_eq!(s.audio_mode, AudioMode::Shared);
        assert_eq!(s.output().device, None);
    }

    #[test]
    fn dates_are_civil() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(20_754), (2026, 10, 28));
    }

    #[test]
    fn five_tabs_and_aliases() {
        assert_eq!(
            Tab::ALL.map(|(t, _)| t),
            [
                Tab::Display,
                Tab::AudioGame,
                Tab::Controllers,
                Tab::Recordings,
                Tab::Advanced,
            ]
        );
        assert_eq!(Tab::Settings, Tab::Display);
        assert_eq!(Tab::parse("display"), Ok(Tab::Display));
        assert_eq!(Tab::parse("settings"), Ok(Tab::Display));
        assert_eq!(Tab::parse("audio-game"), Ok(Tab::AudioGame));
        assert_eq!(Tab::parse("controllers"), Ok(Tab::Controllers));
        assert_eq!(Tab::parse("replays"), Ok(Tab::Recordings));
        assert_eq!(Tab::parse("recordings"), Ok(Tab::Recordings));
        assert_eq!(Tab::parse("advanced"), Ok(Tab::Advanced));
        assert!(Tab::parse("bogus").is_err());
        assert_eq!(Text::TabRecordings.get(), "Replays");
        assert!(!Text::ScreenFilterRoyaleHelp.get().contains("1080"));
    }

    #[test]
    fn quality_preset_transitions_preserve_low_spec() {
        let mut s = Settings::default();
        assert_eq!(s.quality_preset(), QualityPreset::Default);

        s.set_quality_preset(QualityPreset::LowSpec);
        assert_eq!(s.quality_preset(), QualityPreset::LowSpec);
        assert!(s.low_spec.is_some());
        assert_eq!(s.scale, 1);

        s.set_quality_preset(QualityPreset::Default);
        assert_eq!(s.quality_preset(), QualityPreset::Default);
        assert!(s.low_spec.is_none());
        assert_eq!(s.scale, 0);

        // Custom -> LowSpec -> Custom restores the customized settings.
        s.scale = 3;
        s.msaa = true;
        assert_eq!(s.quality_preset(), QualityPreset::Custom);
        s.set_quality_preset(QualityPreset::LowSpec);
        assert_eq!(s.quality_preset(), QualityPreset::LowSpec);
        assert_eq!((s.scale, s.msaa), (1, false));
        s.set_quality_preset(QualityPreset::Custom);
        assert_eq!(s.quality_preset(), QualityPreset::Custom);
        assert_eq!((s.scale, s.msaa), (3, true));

        // Custom -> LowSpec -> Default resets LOW_SPEC settings back to defaults.
        s.set_quality_preset(QualityPreset::LowSpec);
        s.set_quality_preset(QualityPreset::Default);
        assert_eq!(s.quality_preset(), QualityPreset::Default);
        assert_eq!((s.scale, s.msaa), (0, false));
    }

    #[test]
    fn switching_tab_away_from_controllers_cancels_rebind_capture() {
        let mut panel = Panel::new(Settings::default(), String::new());
        panel.tab = Tab::Controllers;
        panel.controllers.devices = vec![melee_input::DeviceInfo {
            id: melee_input::DeviceId::Keyboard,
            name: melee_input::ports::KEYBOARD.into(),
            connected: true,
            port: Some(0),
        }];
        panel
            .controllers
            .start_capture_for_test(melee_input::DeviceId::Keyboard);
        assert!(panel.controllers.capturing().is_some());

        panel.tab = Tab::Display;
        let ctx = crate::ui::context();
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            let _ = panel.show(ui);
        });
        assert!(panel.controllers.capturing().is_none());
    }

    /// Headless egui layout-geometry check: every settings tab must give the scrollable content
    /// area the real vertical space between the top tab bar and the docked footer (never collapsing
    /// under `ui.horizontal`), keep the footer within the bottom band of the viewport, and stay
    /// docked inside the left `column_width()` band at both 720p and 1080p.
    #[test]
    fn panel_layout_fills_viewport_across_all_tabs() {
        for (px_w, px_h) in [(1280.0f32, 720.0f32), (1920.0f32, 1080.0f32)] {
            let cases = [
                (Tab::Display, false),
                (Tab::AudioGame, false),
                (Tab::Controllers, false),
                (Tab::Controllers, true),
                (Tab::Recordings, false),
                (Tab::Advanced, false),
            ];
            for (tab, adapter_workspace) in cases {
                let mut panel = Panel::new(Settings::default(), String::new());
                panel.tab = tab;
                if adapter_workspace {
                    panel.controllers.select_adapter_for_test();
                }
                let ctx = crate::ui::context();
                let logical = egui::vec2(px_w / crate::ui::ZOOM, px_h / crate::ui::ZOOM);
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, logical)),
                    ..Default::default()
                };
                // Run two passes so egui settles scroll/layout memory cleanly.
                for _ in 0..2 {
                    let _ = ctx.run_ui(input.clone(), |ui| {
                        egui::CentralPanel::default().show(ui, |ui| {
                            let _ = panel.show(ui);
                        });
                    });
                }
                let (scroll_rect, footer_rect) = panel
                    .last_layout
                    .expect("Panel::show records layout metrics");
                let min_scroll_h = logical.y * 0.55;
                assert!(
                    scroll_rect.height() >= min_scroll_h,
                    "tab {tab:?} at {px_w}x{px_h}: scroll_rect height {:.1} collapsed below {:.1} (logical height {:.1})",
                    scroll_rect.height(),
                    min_scroll_h,
                    logical.y
                );
                assert!(
                    footer_rect.min.y >= logical.y - 110.0,
                    "tab {tab:?} at {px_w}x{px_h}: footer_rect.min.y {:.1} floated above bottom band of {:.1}",
                    footer_rect.min.y,
                    logical.y
                );
                assert!(
                    footer_rect.max.y <= logical.y + 1.0,
                    "tab {tab:?} at {px_w}x{px_h}: footer_rect.max.y {:.1} clipped past viewport height {:.1}",
                    footer_rect.max.y,
                    logical.y
                );
                let col_w = panel.column_width().min(logical.x) + 1.0;
                assert!(
                    scroll_rect.min.x >= 0.0 && scroll_rect.max.x <= col_w,
                    "tab {tab:?} at {px_w}x{px_h}: scroll_rect x={:.1}..{:.1} exceeded left column 0.0..{:.1}",
                    scroll_rect.min.x,
                    scroll_rect.max.x,
                    col_w
                );
            }
        }
    }

    /// 4-player replay stats (both CPU slots and long online tags) must stay inside the
    /// left-docked Replays column without pushing the stats card or replay list past `column_width`.
    #[test]
    fn four_player_replay_stats_stay_inside_left_panel_column() {
        use melee_slippi::stats::{
            ActionCounts, CountRatio, EndMethod, InputCounts, MatchRules, MatchStats, PlayerStats,
        };
        let make_player =
            |port: u8, character_kind: u8, cpu_level: Option<u8>, name: &str| PlayerStats {
                port,
                character_kind,
                cpu_level,
                team_id: 0,
                display_name: name.to_owned(),
                start_stocks: 4,
                end_stocks: 1,
                end_percent: 65.0,
                kills: 2,
                deaths: 3,
                self_destructs: 0,
                damage_done: 338.8,
                damage_taken: 310.4,
                avg_death_percent: Some(103.5),
                conversion_count: 0,
                opening_conversion_rate: CountRatio::default(),
                openings_per_kill: None,
                damage_per_opening: None,
                neutral_wins: CountRatio::default(),
                counter_hits: CountRatio::default(),
                beneficial_trades: CountRatio::default(),
                input_counts: InputCounts::default(),
                inputs_per_minute: 150.9,
                digital_inputs_per_minute: 90.5,
                actions: ActionCounts {
                    l_cancel_success: 9,
                    l_cancel_fail: 5,
                    ..ActionCounts::default()
                },
            };
        let cases = [
            vec![
                make_player(1, 25, None, ""),   // Ganondorf (2P)
                make_player(2, 8, Some(1), ""), // Mario (CPU 1)
            ],
            vec![
                make_player(0, 9, Some(9), ""),  // Marth (CPU 9)
                make_player(1, 25, None, ""),    // Ganondorf
                make_player(2, 21, Some(9), ""), // Young Link (CPU 9)
                make_player(3, 20, Some(9), ""), // Falco (CPU 9)
            ],
            vec![
                make_player(0, 0, None, "VeryLongOnlinePlayerTagOne"),
                make_player(1, 14, None, "AnotherLongNetplayDisplayName"),
                make_player(2, 21, None, "ThirdLongPlayerNameHere"),
                make_player(3, 24, None, "FourthLongPlayerNameHere"),
            ],
        ];
        let mut display_panel = Panel::new(Settings::default(), String::new());
        display_panel.tab = Tab::Display;
        for players in cases {
            let mut panel = Panel::new(Settings::default(), String::new());
            panel.tab = Tab::Recordings;
            assert_eq!(
                panel.column_width(),
                display_panel.column_width(),
                "Replays pane must match the slim Display pane width"
            );
            panel.playing = Some("Game_20261207T153444.slp".to_owned());
            panel.viewer = Some(ViewerView {
                paused: false,
                speed: crate::viewer::Speed::Normal,
                position: crate::viewer::Position {
                    tick: 581,
                    frame: 458,
                    offset: 123,
                    end: 9423,
                    first: -123,
                    last: 9300,
                },
                stats: Some(std::sync::Arc::new(MatchStats {
                    stage_kind: 2,
                    version: [3, 19, 0, 0],
                    rules: MatchRules::Recognized {
                        slippi_version: Some("3.19"),
                        ucf: Some("0.84"),
                        frozen_ps: false,
                        player_codes: false,
                        unrecognized_codes: false,
                        pal: false,
                    },
                    first_frame: -123,
                    last_frame: 9300,
                    playable_frames: 9339,
                    end_method: EndMethod::Game,
                    lras_initiator: None,
                    game_complete: true,
                    players: players.clone(),
                    stocks: vec![
                        melee_slippi::stats::Stock {
                            victim_port: 0,
                            killer_port: Some(1),
                            start_frame: -123,
                            end_frame: Some(1800),
                            start_percent: 0.0,
                            end_percent: Some(124.5),
                            current_percent: 124.5,
                            count: 4,
                            stocks_left: 3,
                            death_animation: Some(3),
                            kill_direction: Some(melee_slippi::stats::KillDirection::Up),
                            kill_move_id: Some(15),
                            self_destruct: false,
                        },
                        melee_slippi::stats::Stock {
                            victim_port: 2,
                            killer_port: Some(3),
                            start_frame: -123,
                            end_frame: Some(3600),
                            start_percent: 0.0,
                            end_percent: Some(98.0),
                            current_percent: 98.0,
                            count: 4,
                            stocks_left: 3,
                            death_animation: Some(1),
                            kill_direction: Some(melee_slippi::stats::KillDirection::Left),
                            kill_move_id: Some(14),
                            self_destruct: false,
                        },
                    ],
                    stock_losses: Vec::new(),
                    conversions: Vec::new(),
                    combos: Vec::new(),
                })),
            });
            let ctx = crate::ui::context();
            let logical = egui::vec2(1920.0 / crate::ui::ZOOM, 1080.0 / crate::ui::ZOOM);
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, logical)),
                ..Default::default()
            };
            let col_w = panel.column_width().min(logical.x);
            for stats_tab in [
                crate::recordings::StatsTab::Overall,
                crate::recordings::StatsTab::Kills,
                crate::recordings::StatsTab::Openings,
            ] {
                panel.recordings.stats_tab = stats_tab;
                let mut out = egui::FullOutput::default();
                for _ in 0..3 {
                    out = ctx.run_ui(input.clone(), |ui| {
                        egui::CentralPanel::default().show(ui, |ui| {
                            let _ = panel.show(ui);
                        });
                    });
                }
                let (scroll_rect, _) = panel.last_layout.expect("layout recorded");
                assert!(
                    scroll_rect.max.x <= col_w + 1.0,
                    "4p Replays ({stats_tab:?}) scroll_rect max.x {:.1} exceeded panel column {:.1}",
                    scroll_rect.max.x,
                    col_w
                );
                // Check unclipped painted bounds (not just clip-intersected bounds) so columns
                // cannot silently clip past the 540 pt panel edge.
                let max_unclipped_x = out
                    .shapes
                    .iter()
                    .filter_map(|cs| {
                        let b = cs.shape.visual_bounding_rect();
                        if !b.is_positive() {
                            return None;
                        }
                        // Ignore the full-screen CentralPanel fill background rect.
                        if (b.width() - logical.x).abs() < 2.0
                            && (b.height() - logical.y).abs() < 2.0
                        {
                            return None;
                        }
                        Some(b.max.x)
                    })
                    .fold(0.0f32, f32::max);
                assert!(
                    max_unclipped_x <= col_w + 1.0,
                    "Replays ({stats_tab:?}) unclipped painted max_x {:.1} spilled past left panel column {:.1}",
                    max_unclipped_x,
                    col_w
                );
                if stats_tab == crate::recordings::StatsTab::Overall {
                    // Striped stats rows should fill the stats card width cleanly without leaving
                    // a wide dead gap on the right side (in both 2P and 4P).
                    let widest_stripe = out
                        .shapes
                        .iter()
                        .filter_map(|cs| match &cs.shape {
                            egui::epaint::Shape::Rect(r)
                                if r.rect.height() >= 14.0
                                    && r.rect.height() <= 40.0
                                    && r.fill != egui::Color32::TRANSPARENT
                                    && r.stroke == egui::Stroke::NONE =>
                            {
                                Some(r.rect.width())
                            }
                            _ => None,
                        })
                        .fold(0.0f32, f32::max);
                    let expected_inner = (panel.tab_width() - 14.0 - 22.0) - 8.0;
                    assert!(
                        widest_stripe >= expected_inner,
                        "stats grid stripes ({:.1} pt) left dead space inside card (expected >= {:.1} pt)",
                        widest_stripe,
                        expected_inner
                    );
                }
            }
        }
    }

    /// The Controllers tab shares the uniform 540 pt width with Display/Audio/Replays/Advanced
    /// and keeps every painted shape inside `column_width()` with multiple ports expanded (GC
    /// port + PhobGCC drawer + Bindings, plus Keyboard Box layout).
    #[test]
    fn controllers_540pt_stacked_ports_stay_inside_left_panel_column() {
        let mut display_panel = Panel::new(Settings::default(), String::new());
        display_panel.tab = Tab::Display;

        let mut panel = Panel::new(Settings::default(), String::new());
        panel.tab = Tab::Controllers;
        assert_eq!(
            panel.column_width(),
            display_panel.column_width(),
            "Controllers tab must match the uniform 540 pt panel width"
        );
        panel.controllers.devices = vec![
            melee_input::DeviceInfo {
                id: melee_input::DeviceId::Adapter(0),
                name: "GameCube Adapter Port 1".into(),
                connected: true,
                port: Some(0),
            },
            melee_input::DeviceInfo {
                id: melee_input::DeviceId::Keyboard,
                name: melee_input::ports::KEYBOARD.into(),
                connected: true,
                port: Some(2),
            },
        ];
        panel.settings.controllers.set_box_layout(
            &melee_input::DeviceId::Keyboard,
            Some(melee_input::boxes::BoxKeys::default()),
        );
        let ctx = crate::ui::context();
        let logical = egui::vec2(1920.0 / crate::ui::ZOOM, 1080.0 / crate::ui::ZOOM);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, logical)),
            ..Default::default()
        };
        // Check both Port 1 (GC Port + Bindings + PhobGCC drawer) and Port 3 (Keyboard Box +
        // Bindings) under accordion expansion to prove each stays inside 572 pt without overflow.
        for (port, bindings_open, phob_open) in [(0, true, true), (2, true, false)] {
            panel
                .controllers
                .expand_port_for_test(port, bindings_open, phob_open);
            let mut out = egui::FullOutput::default();
            for _ in 0..3 {
                out = ctx.run_ui(input.clone(), |ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        let _ = panel.show(ui);
                    });
                });
            }
            let col_w = panel.column_width().min(logical.x);
            let (scroll_rect, _) = panel.last_layout.expect("layout recorded");
            assert!(
                scroll_rect.max.x <= col_w + 1.0,
                "Controllers port {} scroll_rect max.x {:.1} exceeded panel column {:.1}",
                port + 1,
                scroll_rect.max.x,
                col_w
            );
            let max_visible_x = out
                .shapes
                .iter()
                .filter_map(|cs| {
                    let b = cs.shape.visual_bounding_rect();
                    if !b.is_positive() {
                        return None;
                    }
                    if (b.width() - logical.x).abs() < 2.0 && (b.height() - logical.y).abs() < 2.0 {
                        return None;
                    }
                    let visible = b.intersect(cs.clip_rect);
                    visible.is_positive().then_some(visible.max.x)
                })
                .fold(0.0f32, f32::max);
            assert!(
                max_visible_x <= col_w + 1.0,
                "Controllers port {} painted element max_x {:.1} spilled past left panel column {:.1}",
                port + 1,
                max_visible_x,
                col_w
            );
        }
    }

    #[test]
    fn background_preset_scan_discards_stale_folder_and_accepts_current() {
        let mut panel = Panel::new(Settings::default(), String::new());
        panel.settings.preset_folder = "folder-b".to_owned();
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(vec!["stale.slangp".to_owned()]).unwrap();
        panel.presets_rx = Some(("folder-a".to_owned(), std::time::Instant::now(), rx));
        let ctx = crate::ui::context();
        panel.poll_background_scans(&ctx);
        assert!(
            panel.presets.is_none(),
            "stale scan result for an older preset folder must be discarded"
        );

        let (tx2, rx2) = std::sync::mpsc::channel();
        tx2.send(vec!["crt/royale.slangp".to_owned()]).unwrap();
        panel.presets_rx = Some(("folder-b".to_owned(), std::time::Instant::now(), rx2));
        panel.poll_background_scans(&ctx);
        assert_eq!(
            panel.presets,
            Some(("folder-b".to_owned(), vec!["crt/royale.slangp".to_owned()]))
        );
    }

    #[test]
    fn background_scans_do_not_pile_up_when_busy_and_preset_timeout_stays_uncached() {
        let mut panel = Panel::new(Settings::default(), String::new());
        panel.settings.preset_folder = "slow-share".to_owned();
        // Busy flag held by a stuck worker blocks spawning additional device/save workers.
        panel
            .devices_busy
            .store(true, std::sync::atomic::Ordering::Release);
        panel.look_at_devices();
        assert!(panel.devices_rx.is_none());
        panel
            .save_busy
            .store(true, std::sync::atomic::Ordering::Release);
        panel.look_at_save_async();
        assert!(panel.save_rx.is_none());

        // A timed-out preset scan leaves `presets` uncached (`None`) while keeping `presets_rx`
        // attached so a late completion still populates the open panel.
        let (tx, rx) = std::sync::mpsc::channel();
        let expired = std::time::Instant::now()
            .checked_sub(std::time::Duration::from_secs(10))
            .unwrap();
        panel.presets_rx = Some(("slow-share".to_owned(), expired, rx));
        let ctx = crate::ui::context();
        panel.poll_background_scans(&ctx);
        assert!(panel.presets.is_none());
        assert_eq!(panel.presets_timed_out.as_deref(), Some("slow-share"));
        assert!(panel.presets_rx.is_some());
        // Late completion arrives: panel accepts it and clears timed-out marker.
        tx.send(vec!["crt/late.slangp".to_owned()]).unwrap();
        panel.poll_background_scans(&ctx);
        assert_eq!(
            panel.presets,
            Some(("slow-share".to_owned(), vec!["crt/late.slangp".to_owned()]))
        );
        assert!(panel.presets_timed_out.is_none());
        panel.look_at_presets();
        assert!(panel.presets.is_none());
    }

    #[test]
    fn reflex_setting_round_trips_and_respects_cli_override() {
        assert_eq!(Settings::default().reflex, ReflexMode::Off);
        for mode in [ReflexMode::Off, ReflexMode::On, ReflexMode::Boost] {
            let s = Settings {
                reflex: mode,
                ..Settings::default()
            };
            let saved = s.save();
            assert!(
                saved.contains(&format!("reflex = {}\n", mode.key())),
                "saved settings missing reflex = {}",
                mode.key()
            );
            let mut loaded = Settings::default();
            loaded.restore(&saved, &Given::default());
            assert_eq!(loaded.reflex, mode);
        }

        // CLI `--reflex` (`given.reflex == true`) wins over `settings.txt`.
        let mut overridden = Settings {
            reflex: ReflexMode::Boost,
            ..Settings::default()
        };
        let given = Given {
            reflex: true,
            ..Given::default()
        };
        overridden.restore("reflex = off\n", &given);
        assert_eq!(overridden.reflex, ReflexMode::Boost);
    }

    #[test]
    fn confirm_modal_dismiss_and_take_lifecycle() {
        let mut panel = Panel::new(Settings::default(), String::new());
        panel.open = true;
        assert!(!panel.dismiss_confirm());
        assert!(panel.take_confirm().is_none());

        panel.confirm = Some(Confirm {
            question: "Restart Melee?".to_owned(),
            yes: "Restart".to_owned(),
            kind: ConfirmKind::Restart,
        });
        // Render one frame with the modal open to verify the egui layout doesn't panic.
        let ctx = crate::ui::context();
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(1280.0, 720.0),
            )),
            ..Default::default()
        };
        let mut action = None;
        let _ = ctx.run_ui(raw, |ui| {
            action = panel.show(ui);
        });
        assert!(action.is_none());
        assert!(panel.confirm.is_some());

        // Escape / Cancel dismisses the modal without closing the panel.
        assert!(panel.dismiss_confirm());
        assert!(panel.confirm.is_none());
        assert!(panel.open);

        // `take_confirm` extracts the pending confirmation once for execution.
        panel.confirm = Some(Confirm {
            question: "Change disc?".to_owned(),
            yes: "Change and restart".to_owned(),
            kind: ConfirmKind::ChangeDisc("melee.iso".to_owned()),
        });
        let taken = panel.take_confirm().expect("confirm payload");
        assert!(matches!(taken.kind, ConfirmKind::ChangeDisc(ref p) if p == "melee.iso"));
        assert!(panel.take_confirm().is_none());
    }

    #[test]
    fn extension_tab_renders_at_uniform_width_and_propagates_panel_context() {
        struct TestExt {
            tabs: [crate::ext::TabSpec; 1],
            shown: bool,
            close: bool,
        }
        impl crate::ext::Extension for TestExt {
            fn extra_tabs(&self) -> &[crate::ext::TabSpec] {
                &self.tabs
            }
            fn show_tab(
                &mut self,
                ui: &mut egui::Ui,
                tab_id: &str,
                ctx: &mut crate::ext::PanelContext<'_>,
            ) {
                assert_eq!(tab_id, "online");
                assert!(ctx.online_locked());
                assert_eq!(ctx.disc_path(), "test.iso");
                ui.label("Online tab body");
                ctx.set_message("Slippi ready", true);
                if self.close {
                    ctx.close_panel();
                }
                self.shown = true;
            }
            fn online_locked(&self) -> bool {
                true
            }
        }

        let mut panel = Panel::new(Settings::default(), "test.iso".to_owned());
        panel.open = true;
        panel.tab = Tab::Extension("online");
        assert_eq!(panel.tab_width(), 540.0);

        let mut ext = TestExt {
            tabs: [crate::ext::TabSpec {
                id: "online",
                title: "Online",
            }],
            shown: false,
            close: true,
        };
        let ctx = crate::ui::context();
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(1280.0, 720.0),
            )),
            ..Default::default()
        };
        let mut action = None;
        let mut out = ctx.run_ui(raw, |ui| {
            action = panel.show_with_ext(ui, &mut ext);
        });
        out.textures_delta.clear();
        assert!(ext.shown);
        assert_eq!(panel.message.as_deref(), Some("Slippi ready"));
        assert!(panel.message_ok);
        assert!(matches!(action, Some(Action::Resume)));
    }
}
