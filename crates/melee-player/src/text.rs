//! The words melee-hd shows the player (milestone 7's task 25): the settings panel, its tabs and
//! dialogs, the meters and the notices over the game, each by its id ([`Text`]) in one table per
//! language. English is the default and the table here; the others, machine-drafted, are in
//! `text/` (one file a language). The Language setting (`language` in `settings.txt`) picks one,
//! or the system's language when it's Automatic ([`choose`]). Melee's own text (the disc's menus,
//! its characters' and stages' names) is the game's and isn't here, nor the log and the command
//! line's messages, which stay English for bug reports.
//!
//! **Adding a language** is adding a table: a file in `text/` whose `table!` gives every id its
//! words, each with the same `{name}` placeholders as English's (the test
//! `every_language_has_every_text` checks both), and its [`Language`] in [`LANGUAGES`]. A text
//! that names something with an argument takes it as a placeholder, so a translation can put it
//! where its grammar wants it. A script the default fonts don't draw (Japanese, Korean, Chinese)
//! takes the system's font for it ([`crate::fonts`]); without one, English shows instead.
//!
//! `MELEE_HD_PSEUDO_LANGUAGE=1` shows every text in a made-up language ([`pseudo`]): accented,
//! bracketed and a third longer, so `--settings-shot` shows any words that don't come from the
//! table, and whether the layout takes a longer language.

use std::fmt::Display;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::fonts::Script;

/// A language's table, from `Text = "words";` lines.
macro_rules! table {
    ($($id:ident = $w:expr;)*) => {
        &[$((Text::$id, $w),)*]
    };
}

mod de;
mod es;
mod fr;
mod it;
mod ja;
mod ko;
mod pt_br;
mod zh_hans;

/// Defines [`Text`], one id a text, with its English words.
macro_rules! texts {
    ($($(#[$doc:meta])* $id:ident = $en:expr;)*) => {
        /// A text's id: its words in the language chosen are [`Text::get`] (or [`Text::with`]
        /// for one with placeholders).
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Text {
            $($(#[$doc])* $id,)*
        }

        #[cfg(test)]
        impl Text {
            /// Every text, in the table's order.
            pub const ALL: [Text; COUNT] = [$(Text::$id,)*];

            /// Its id's name, for the tests' messages.
            pub fn key(self) -> &'static str {
                KEYS[self as usize]
            }
        }

        #[cfg(test)]
        const KEYS: [&str; COUNT] = [$(stringify!($id),)*];

        /// How many texts there are.
        pub const COUNT: usize = [$(stringify!($id),)*].len();

        /// English's words, in [`Text::ALL`]'s order.
        static ENGLISH: [&str; COUNT] = [$($en,)*];
    };
}

texts! {
    // The panel's tabs, buttons and footer.
    TabDisplay = "Display";
    TabAudioGame = "Audio & Game";
    TabControllers = "Controllers";
    TabRecordings = "Replays";
    TabAdvanced = "Advanced";
    Resume = "Resume";
    RestartMelee = "Restart Melee\u{2026}";
    QuitMeleeHd = "Quit melee-hd";
    Keys = "Esc: settings. F11 or Alt+Enter: fullscreen. F3: latency overlay. F12: bug capture.";
    /// The panel's footer line for a controller ([`crate::pad_nav`]).
    PadKeys = "Controller: the D-pad or stick moves, A: choose, B: back, Start: close.";
    ContextHelpHint = "Hover or focus a setting to see its description.";
    /// What the panel says when Melee stops (proposed 2026-11-14, awaiting Sarah's word): where
    /// the simulation stops by name, at a place the original would crash or melee-hd can't follow.
    StopTitle = "Melee stopped";
    StopBody = "Melee reached something melee-hd can't play yet, or a place where the original game would crash. It isn't anything you did. Report a bug saves what's needed to see it happen again; Restart Melee\u{2026} starts over from power-on.";
    /// Report a bug's button and help line (proposed 2026-11-14, awaiting Sarah's word).
    ReportButton = "Report a bug";
    ReportHelp = "Saves a zip in the settings folder with this session's recording, the log, your latest captures and your settings, and opens the folder. Nothing is sent anywhere: attach the zip to your report yourself.";

    // The panel's sections.
    SectionDisplay = "Display";
    SectionVisuals = "Visuals";
    SectionCosmeticsWindow = "Cosmetics & Window";
    SectionEnhancements = "Enhancements";
    SectionAudio = "Audio";
    SectionAudioAdvanced = "Audio advanced";
    SectionGame = "Game";
    SectionSave = "Save";
    SectionReplays = "Replays";
    SectionDisc = "Disc";
    SectionUpdates = "Updates";
    SectionLanguage = "Language";
    SectionRenderingTiming = "Rendering & Timing";
    SectionDiagnosticsDeveloper = "Diagnostics & Developer";

    // Display.
    /// The panel's Display section's warning when the player draws with the software rasterizer
    /// `adapter` (`melee_gpu::needs::software`).
    SoftwareWarning = "Drawing in software ({adapter}): no graphics card melee-hd can use was found. Expect a low frame rate and flaws in the picture. Updating the graphics driver may help.";
    /// The notice over the picture at start when the player draws with a software rasterizer, not a
    /// GPU (`crate::present::StartNotice`).
    SoftwareNotice = "No usable graphics card: drawing in software, slowly and with flaws in the picture";
    QualityPreset = "Quality preset";
    QualityDefault = "Default";
    QualityLowSpec = "Low-spec";
    QualityCustom = "Custom";
    /// The Low-spec mode switch's help line (the plan's, its list from `front::LOW_SPEC`; proposed
    /// 2026-11-28, awaiting Sarah's word).
    LowSpecHelp = "Turns off what costs the most to draw: {list}. Turning it off puts your settings back.";
    /// What low-spec mode turns off, in its help line's list.
    LowSpecScale = "resolutions above the console's";
    LowSpecMsaa = "antialiasing";
    LowSpecTextureFiltering = "texture filtering";
    LowSpecSupersampling = "supersampling";
    LowSpecSharpening = "sharpening";
    LowSpecScreenFilter = "the screen filter";
    LowSpecFodReflection = "high-res Fountain of Dreams reflection";
    LowSpecStadiumScreen = "high-res Pokémon Stadium screen";
    LowSpecRenderer = "the exact renderer";
    LowSpecHighRefresh = "high refresh";
    /// A list's separator, and its last two items joined.
    ListComma = ", ";
    ListLast = "{rest} and {last}";
    Resolution = "Resolution";
    ResolutionAuto = "Auto (the window's)";
    /// A resolution: its factor and its size in pixels.
    ResolutionScaled = "{n}x ({width}x{height})";
    ResolutionHelp = "Internal rendering resolution. Auto matches the window size.";
    Antialiasing = "Antialiasing (MSAA 4x)";
    AntialiasingHelp = "Smooths jagged edges using 4x multisample antialiasing.";
    /// Antialiasing's line when the player draws with OpenGL, which draws one sample a pixel
    /// (`melee_gpu::Renderer::with_device_efb`).
    MsaaOpenglHelp = "Off with OpenGL, which can't read an antialiased picture's depth back.";
    TextureFiltering = "Texture filtering";
    /// Texture filtering's, Supersampling's and Sharpening's lines (task 17's, proposed for
    /// Sarah's sign-off).
    AnisotropyHelp = "Sharper textures on surfaces seen at an angle.";
    Supersampling = "Supersampling";
    SupersamplingHelp = "Draws at a higher resolution and scales down: smoother edges, at a large cost.";
    Sharpening = "Sharpening";
    SharpeningHelp = "Restores detail softened by antialiasing or scaling.";
    /// A factor's name: off, or "Nx".
    FactorOff = "Off";
    Factor = "{n}x";
    ScreenFilter = "Screen filter";
    ScreenFilterNone = "None";
    ScreenFilterCrt = "CRT";
    /// The built-in crt-royale preset and its help line.
    ScreenFilterRoyale = "CRT (royale)";
    ScreenFilterRoyaleHelp = "Heavier than the built-in CRT filter; may drop frames at high refresh rates or 4K.";
    ScreenFilterPreset = "Preset folder\u{2026}";
    /// The Screen filter's words (task 18's, proposed for Sarah's sign-off): its help line, which
    /// says it's apart from Added delay, the preset's rows and what the present found of the preset.
    ScreenFilterHelp = "The filter only changes the picture. For a CRT's feel, Added delay (Advanced) adds its latency.";
    PresetFolder = "Preset folder";
    PresetNoFolder = "None chosen";
    PresetChooseFolder = "Choose folder\u{2026}";
    Preset = "Preset";
    PresetNonePicked = "None picked";
    PresetNoneFound = "No presets (.slangp) in this folder";
    PresetLoading = "Loading the preset\u{2026}";
    /// What the panel says of a preset that couldn't be loaded, or failed drawing.
    PresetFailed = "The preset couldn't be loaded: {why}";
    /// The notice over the picture when a preset fails (`crate::present::PresetNotice`): its
    /// file's name and why, on one line.
    PresetNotice = "The preset {name} couldn't be loaded: {why}";
    /// Fountain of Dreams reflection and Pokémon Stadium text screen corner-copy settings.
    FodReflection = "Fountain of Dreams reflection";
    FodReflectionNative = "Native: 12.5% (80x60 at 1x)";
    FodReflectionHelp = "Draws Fountain of Dreams' water reflection at this share of the frame. Console native is 12.5% (80x60 at 1x).";
    StadiumScreen = "Pokémon Stadium screen";
    StadiumScreenNative = "Native: 39% (250x160 at 1x)";
    StadiumScreenHelp = "Draws Pokémon Stadium's scoreboard screen at this share of the frame width. Console native is 39% (250x160 at 1x).";
    Renderer = "Renderer";
    /// The Renderer setting's choices and help lines (Sarah, 2026-11-20: signed off, Fast's line
    /// with "giving high performance" for "for low-end PCs").
    RendererFast = "Fast";
    RendererExact = "Exact";
    RendererFastHelp = "Draws the same picture with far less of the processor's time, giving high performance and the lowest latency.";
    RendererExactHelp = "Draws every frame step by step as the console's graphics chip does: the reference the fast renderer is checked against.";
    AspectRatio = "Aspect ratio";
    /// The aspect ratios (`crate::present::Aspect::CHOICES`).
    AspectGame = "73:60 (the game's)";
    Aspect16By9 = "16:9 (widescreen)";
    Aspect16By10 = "16:10 (widescreen)";
    Aspect21By9 = "21:9 (widescreen)";
    AspectStretched = "4:3 (stretched)";
    AspectHelp = "Wider ratios show more of the stage at the sides; gameplay is unchanged.";
    /// The Display section's cosmetic toggles and their help lines (milestone 7's task 23,
    /// proposed 2026-11-28, awaiting Sarah's word).
    NoScreenShake = "No screen shake";
    NoScreenShakeHelp = "Keeps the camera still when hits and KOs shake the screen. Gameplay is unchanged.";
    PalStockIcons = "PAL stock icons";
    PalStockIconsHelp = "The stock icons as the PAL version draws them.";
    Fullscreen = "Fullscreen";
    FullscreenHelp = "Switches between fullscreen and windowed mode (F11 or Alt+Enter).";
    /// The Display section's cursor hiding toggle (on by default).
    HideCursor = "Hide cursor";
    HideCursorHelp = "Hides the mouse pointer over the window during play. In the replay viewer, it reappears when you move the mouse and hides after two seconds idle.";
    /// Pauses Melee while the settings overlay is open (off by default).
    PauseOnSettings = "Pause game in Settings";
    PauseOnSettingsHelp = "Pauses Melee while the settings panel is open. When off, the game keeps running behind the panel with neutral inputs so you can watch live latency and pacing changes.";
    HighRefresh = "High refresh";
    HighRefreshHelp = "Draws frames between the game's 60 a second at your display's own rate by predicting the next one. Adds no latency.";

    // Latency & Timing (Advanced).
    Present = "Present";
    PresentHelp = "How finished frames reach the display. Mailbox avoids tearing without vsync's frame queue.";
    /// The present modes (`crate::present::Present::CHOICES`).
    PresentMailbox = "Mailbox (no tearing)";
    PresentFifo = "FIFO (vsync)";
    PresentImmediate = "Immediate (tears, lowest latency)";
    Reflex = "NVIDIA Reflex";
    ReflexOff = "Off";
    ReflexOn = "On";
    ReflexBoost = "On + Boost";
    ReflexHelp = "Paces GPU submissions on NVIDIA GPUs to keep render queues from building up. On + Boost also keeps GPU clocks high. Has no effect on other GPUs.";
    ReflexActive = "Active ({backend}).";
    ReflexUnavailable = "Not available on this GPU.";
    AddedDelay = "Added delay";
    /// Added delay's unit, after its number.
    AddedDelayFrames = " frames";
    AddedDelayHelp = "Holds the controllers back on purpose, for a CRT's feel.";
    SimDelay = "Simulation delay";
    SimDelayHelp = "Adds a sub-frame offset (0.00 to 0.95 frames) between controller poll and simulation for fine CRT latency matching without disrupting frame pacing.";
    CrtGuideHeading = "CRT latency guide";
    CrtPacingHeading = "Frame pacing";
    CrtPacingLive = "Live";
    CrtPacingPaused = "Last 2.5 s (paused)";
    CrtPacingWaiting = "Waiting for frames\u{2026}";
    CrtDetectedLine = "Detected: {display} \u{00b7} {poll} \u{00b7} {pipeline} pipeline";
    CrtBarReference = "GameCube + CRT";
    CrtBarYours = "Your setup";
    CrtLegendPoll = "Poll";
    CrtLegendInputDelay = "Input delay";
    CrtLegendSimDelay = "Sim delay";
    CrtLegendPipeline = "Sim + GPU";
    CrtLegendScanout = "Scanout";
    CrtLegendPanel = "Est. panel lag";
    CrtMatches = "Your setup: {ms} ms ({frames}f) \u{2014} matches GameCube + CRT";
    CrtFaster = "Your setup: {ms} ms ({frames}f) \u{2014} {delta} ms faster than CRT";
    CrtSlower = "Your setup: {ms} ms ({frames}f) \u{2014} {delta} ms slower than CRT";
    CrtPanelLag = "Est. monitor lag";
    CrtAutoTag = "(Auto)";
    CrtCustomTag = "(Custom)";
    CrtAutoButton = "Auto";
    CrtAutoHelp = "Resets the monitor lag estimate to the automatic value derived from your detected display refresh rate.";
    CrtPanelLagHelp = "Your display's internal processing and pixel response time (not reported by the OS; Auto estimates from refresh rate, or adjust manually).";
    CrtMatchButton = "Match CRT";
    CrtMatchHelp = "Sets Added delay and Simulation delay to match a GameCube + NTSC CRT (~25.0 ms poll-to-mid-screen).";
    CrtLowestButton = "Lowest latency";
    CrtLowestHelp = "Resets Added delay and Simulation delay to 0 for minimum latency.";
    TickTiming = "Tick timing";
    TickTimingHelp = "Schedules each game tick just before display scanout to minimize input latency.";
    /// The tick timings (`crate::jit::Timing::CHOICES`).
    TimingAuto = "Just in time, auto (recommended)";
    TimingRefresh = "Just in time, fixed refresh";
    TimingVrr = "Just in time, variable refresh";
    TimingTimer = "Fixed timer";
    TimingMargin = "Timing margin";
    TimingMarginHelp = "Safety buffer before scanout for just-in-time ticks. Higher is steadier; lower reduces latency.";

    // Audio.
    Volume = "Volume";
    VolumeHelp = "Master output volume.";
    Music = "Music";
    /// The Music line's help (proposed 2026-11-27, awaiting Sarah's word).
    MusicHelp = "The music's volume within Volume. Melee's own sound balance (Options) sets the announcer against the effects.";
    OutputDevice = "Output device";
    SystemDefault = "System default";
    /// A kept device that isn't plugged in, in the Audio section and the Controllers tab.
    NotConnected = "{name} (not connected)";
    /// The Audio section's other help lines (proposed 2026-11-14, awaiting Sarah's word).
    AudioDeviceHelp = "The default follows the system's. An unplugged device falls back to it until it's back.";
    AsioDeviceHelp = "The ASIO driver to open. First available uses the first installed driver; falls back to Windows audio if unavailable.";
    AsioFirstAvailable = "First available";
    AsioNoDrivers = "No ASIO drivers found";
    AudioMode = "Audio mode";
    AudioModeShared = "Shared (WASAPI)";
    AudioModeSharedHelp = "Shares the audio device with other programs using Windows' lowest-latency engine period.";
    AudioModeExclusive = "Exclusive (WASAPI)";
    ExclusiveHelp = "The lowest WASAPI latency, but no other program's sound plays while melee-hd runs.";
    AudioModeAsio = "ASIO";
    AudioModeAsioHelp = "Talks directly to a pro audio interface's ASIO driver for sub-5 ms latency. Falls back to shared audio if no ASIO driver opens.";
    EarlySfx = "Early sound effects";
    /// The Early sound effects line's help (proposed 2026-11-27, awaiting Sarah's word).
    EarlySfxHelp = "Starts each sound effect 5 ms sooner where it can. The music is unchanged.";

    // Game.
    Ruleset = "Ruleset";
    /// The Game section's rulesets (proposed 2026-11-17, awaiting Sarah's word): each, its name
    /// and what it is.
    RulesetVanilla = "Vanilla";
    RulesetVanillaHelp = "Melee as sold, with your save.";
    RulesetSlippi = "Slippi";
    RulesetSlippiHelp = "Slippi Dolphin's gameplay rules (UCF and its fixes), with everything unlocked and no memory card by default (or your save when Memory card is enabled).";
    /// The Ruleset setting's help line (proposed 2026-11-17, awaiting Sarah's word).
    RulesetHelp = "Applies from Melee's next start (Restart Melee\u{2026}), and never to a replay.";
    /// Optional memory card save under the Slippi ruleset.
    SlippiSave = "Memory card";
    SlippiSaveHelp = "Uses your memory card save (tracking unlocks, records, trophies, and name tags) under Slippi's gameplay rules. Off matches Slippi Dolphin (everything unlocked, no card). Replays whose save unlocks differ from Slippi's are flagged. Applies from Melee's next start (Restart Melee\u{2026}).";
    /// Disc read pace for console sessions (Fast matches Slippi Dolphin's FastDiscSpeed).
    DiscSpeed = "Disc speed";
    DiscSpeedFast = "Fast";
    DiscSpeedFastHelp = "Loads menus and scenes ~10x faster (matching Slippi Dolphin's fast disc speed) without skipping music. Under Vanilla rules, Pok\u{00e9}mon Stadium transformations load slightly earlier.";
    DiscSpeedConsole = "Console";
    DiscSpeedConsoleHelp = "Loads at the retail GameCube DVD drive's pace (exact console load times).";

    // Save.
    /// The save's line: its file and when it was last written.
    SaveLine = "Your save: {file}, last written {when}";
    SaveNone = "Your save: none yet";
    /// The Save section while Melee runs under the Slippi ruleset without a memory card.
    SaveSlippi = "The Slippi ruleset runs with no memory card by default: this save stays as it is until Melee runs under Vanilla or with Memory card enabled under Slippi.";
    ImportSave = "Import a save\u{2026}";
    ExportSave = "Export the save\u{2026}";
    UnlockEverything = "Unlock everything\u{2026}";
    EverythingUnlocked = "Everything is unlocked.";

    // Recording.
    SaveReplays = "Save replays";
    /// The "Save replays" help line while Melee runs under the Slippi ruleset (approved
    /// 2026-11-18; Slo-Mo Melee dropped from it as it became a live match, proposed the same day,
    /// awaiting Sarah's word): the matches design call 6 of `docs/slippi-ruleset.md` leaves
    /// unrecorded, named.
    ReplaysSlippiHelp = "VS matches' replays play back exactly in Slippi Dolphin. Sudden Death, Super Sudden Death, Stamina and Fixed-Camera Mode, a challenger's match, Camera Mode, Training and the single-player modes save none: Slippi Dolphin couldn't play them back.";
    /// The "Save replays" help line while the chosen ruleset is Vanilla, whose box is off and
    /// greyed: only the Slippi ruleset saves replays (Sarah, 2026-11-19: "Slippi only"; this line
    /// signed off 2026-11-20).
    ReplaysVanilla = "Slippi ruleset only: Slippi Dolphin can't play Vanilla's matches back exactly. Record sessions (Advanced) keeps every session exactly.";
    /// The note under Save replays while the chosen ruleset isn't the one Melee runs (proposed
    /// 2026-11-20, awaiting Sarah's word).
    ReplaysNextStart = "Applies from Melee's next start (Restart Melee\u{2026}).";
    ReplaysFolder = "Replays folder";
    ReplaysFolderHint = "replays in the settings folder";
    ReplaysFolderTitle = "Choose the folder where replays are saved";
    /// The replays' compression's box and its line (milestone 7's task 14, proposed 2026-11-27).
    CompressReplays = "Compress replays (.slpz)";
    CompressHelp = "Saves each replay compressed (.slpz). Slippi Launcher and Slippi Dolphin open only .slp files.";
    /// Click-to-pause setting in the Replays section (off by default).
    ClickVideoToPause = "Click video to pause";
    ClickVideoToPauseHelp = "Left-clicking the video outside the replay bar pauses or resumes playback. Ignored on the click that focuses the window.";
    ShowPlayerNames = "Show player names";
    ShowPlayerNamesHelp = "Shows Slippi online player names beneath each fighter's percent HUD during replay playback. Fades out while the replay bar is visible.";
    RecordSessions = "Record sessions";
    RecordSessionsHelp = "Keeps a recording of each session from power-on, to report a bug.";

    // Developer.
    DebugLevel = "Debug level";
    /// The developer setting's levels (Sarah, 2026-10-29: Off, Debug ROM and Develop): each
    /// `DbLKind`, its name and what it turns on.
    DebugOff = "Off";
    DebugOffHelp = "Melee as sold.";
    DebugRom = "Debug ROM";
    DebugRomHelp = "HAL's debug menu (Y at the title), debug VS (A) and the sound test's debug mode (X); in matches, the develop tools, the debug pause and the frame step.";
    DebugDevelop = "Develop";
    DebugDevelopHelp = "Debug ROM's tools and the develop level's extras: the effect-pool limits and the item counts' reset.";
    /// The developer setting's help line.
    DebugHelp = "Raises Melee's debug level, as an Action Replay code does. Applies from Melee's next start (Restart Melee\u{2026}), and never to a replay.";
    /// The warning while the debug level isn't Off.
    DebugWarning = "The debug menu switches your save's language to Japanese as it opens (Melee's own bug), and its entries can change unlocks and records, which Melee saves to your card. Its Yoshiki Test page can erase your save and your Camera Mode snapshots; melee-hd keeps a copy of each in the backups folder. Some debug tools aren't in melee-hd yet and stop the game.";
    /// The developer setting under the Slippi ruleset (proposed 2026-11-17, awaiting Sarah's
    /// word).
    DebugSlippi = "Vanilla only: under the Slippi ruleset Melee runs as sold, since Slippi Dolphin can't play back a raised debug level.";

    // Disc and Language.
    ChangeDisc = "Change disc\u{2026}";
    /// The Language setting (task 25; its help line Sarah's of 2026-11-29): Automatic, the system's language
    /// when there's a table for it (English otherwise), and each language by its own name.
    Language = "Language";
    LanguageAutomatic = "Automatic ({language})";
    LanguageHelp = "Automatic uses your system's language. Melee's own menus stay in your disc's language.";
    /// Updates (milestone 7's task 15 and design call 11): the setting, its line, a newer
    /// release's notice and its link.
    UpdateCheck = "Check for updates";
    UpdateCheckHelp = "Once a day, asks GitHub whether a newer release exists. Nothing is downloaded.";
    UpdateNotice = "melee-hd {version} is out.";
    OpenRelease = "Open the release page";

    // The Controllers tab (milestone 7's tasks 1, 3 and 21).
    /// A port nothing plays, and a target nothing is bound to.
    ControllersNone = "None";
    Rebind = "Rebind\u{2026}";
    ResetToDefault = "Reset to default";
    Bindings = "Bindings";
    /// A port's name: "Port 1" to "Port 4".
    Port = "Port {n}";
    PortCardHelp = "Click or press A to expand or collapse Port {n}'s settings and diagnostics.";
    PortAssignHelp = "Choose which connected device plays Port {n}.";
    PortEmpty = "No controller assigned to Port {n}. Choose a device above.";
    AdapterLabel = "GameCube Adapter";
    AdapterAndPhob = "GameCube Adapter & PhobGCC";
    AdapterAndPhobHelp = "Configure GameCube USB adapter polling, Software PhobGCC profiles, calibration, and live stick and trigger diagnostics.";
    AdapterNotDetected = "No GameCube USB adapter detected";
    AdapterSetupWindows = "Plug in a Wii U or Mayflash (Wii U mode) GameCube adapter using the WinUSB driver (Zadig). You can still edit PhobGCC profiles offline below.";
    AdapterSetupLinux = "Plug in a Wii U or Mayflash (Wii U mode) GameCube adapter with a udev rule granting access. You can still edit PhobGCC profiles offline below.";
    AdapterSetupMacos = "Plug in a Wii U or Mayflash (Wii U mode) GameCube adapter. You can still edit PhobGCC profiles offline below.";
    AdapterRateHz = "{n} Hz";
    AdapterPortShort = "GC Port {n}";
    HideBindings = "Hide bindings";
    ConfigurePhob = "Configure\u{2026}";
    ClosePhob = "Close";
    OfflinePhobProfiles = "Offline PhobGCC profiles\u{2026}";
    HideOfflinePhob = "Hide profiles";
    PhobSummaryOn = "PhobGCC: {profile}";
    PhobSummaryOff = "PhobGCC: Pass-through";
    /// Interactive click-to-rebind countdown, tooltip, and hint.
    RebindWait = "Press input\u{2026} ({s}s)";
    RebindWaitKey = "Press key\u{2026} ({s}s)";
    RebindClickHelp = "Click to rebind {target} (3 s, Esc cancels). Right-click to clear.";
    RebindCancelHint = "Click any binding to rebind (Esc cancels, right-click clears). Collisions swap.";
    BindingsButtons = "Buttons";
    BindingsModifier = "Modifier";
    BindingsHalfStick = "Half stick";
    BindingsDPad = "D-Pad";
    BindingsLeftHand = "Left hand";
    BindingsRightHand = "Right hand";
    Exact = "No deadzone, exact";
    ExactLine = "For box controllers and other devices whose values must reach Melee exactly.";
    Layout = "Layout";
    /// The keyboard's layout through its bindings, and the box layout.
    LayoutStandard = "Standard";
    LayoutBox = "Box layout (B0XX)";
    BoxKeys = "Box layout keys";
    /// A recognized box's switch (on by default): off, it reads as an ordinary gamepad.
    BoxReading = "Read as a box controller";
    BoxReadingLine = "On, melee-hd reads the coordinates the box sends exactly. Turn it off for a gamepad that only shares a box's USB ids: it then reads as an ordinary gamepad, through its bindings.";
    /// Under a box read as one: where its Melee options are set.
    BoxFirmware = "This box applies its own Melee options (set in its HayBox configuration).";
    /// The keyboard's box layout's options (HayBox's Melee mode's).
    MeleeOptions = "Melee options";
    CrouchWalk = "Crouch-walk option select";
    CrouchWalkLine = "Down and a side give 0.7000, -0.6875, so you walk out of a crouch-cancel. Off, they give 0.7000, -0.7000, which jab-cancels on its own.";
    Ledgedash = "Ledgedash override";
    LedgedashLine = "Left and right held together, with no up or down, give a full 1.0 sideways over the modifiers, for the ledgedash's longest jump.";
    Airdodge = "Custom air dodge angle";
    AirdodgeLine = "Mod X with a shield button and a diagonal gives this coordinate instead of 0.6375, 0.3750.";
    Socd = "SOCD resolution";
    SocdLine = "How opposite directions held together resolve. HayBox's Melee mode uses second input priority without reactivation.";
    /// Each SOCD resolution's name, in `boxes::SOCD_TYPES`' order.
    SocdSecondNoReactivation = "Second input priority, no reactivation";
    SocdSecond = "Second input priority";
    SocdNeutral = "Neutral";
    SocdLeftDown = "Left and down win";
    SocdRightUp = "Right and up win";
    /// The adapter's polling rate, and under it, below `controllers::OVERCLOCKED`, what the stock rate is.
    AdapterRate = "Adapter: {n} reports a second";
    StockRate = "The adapter's stock rate is 125 a second. Overclocking it lowers input latency.";
    /// The devices melee-hd names itself (a gamepad's name is its own).
    Keyboard = "Keyboard";
    AdapterPort = "GameCube adapter, port {n}";
    /// What Rebind… binds (`melee_input::Target`), in the bindings' list and its prompts.
    TargetA = "A";
    TargetB = "B";
    TargetX = "X";
    TargetY = "Y";
    TargetZ = "Z";
    TargetLAnalog = "L (analog)";
    TargetLClick = "L (click)";
    TargetRAnalog = "R (analog)";
    TargetRClick = "R (click)";
    TargetStart = "Start";
    TargetStickUp = "Stick up";
    TargetStickDown = "Stick down";
    TargetStickLeft = "Stick left";
    TargetStickRight = "Stick right";
    TargetCUp = "C-stick up";
    TargetCDown = "C-stick down";
    TargetCLeft = "C-stick left";
    TargetCRight = "C-stick right";
    TargetDUp = "D-pad up";
    TargetDDown = "D-pad down";
    TargetDLeft = "D-pad left";
    TargetDRight = "D-pad right";
    TargetModifier = "Half stick (modifier)";
    /// A key's name from winit's (`KeyX` is X, `Digit1` is 1, the rest by its own name): the
    /// arrows, the numpad's keys and the left and right modifiers.
    KeyArrowLeft = "Left arrow";
    KeyArrowRight = "Right arrow";
    KeyArrowUp = "Up arrow";
    KeyArrowDown = "Down arrow";
    KeyNumpad = "Numpad {key}";
    KeyLeft = "Left {key}";
    KeyRight = "Right {key}";
    /// A gamepad's buttons (gilrs's), as bound.
    PadSouth = "Bottom face button";
    PadEast = "Right face button";
    PadNorth = "Top face button";
    PadWest = "Left face button";
    PadC = "C button";
    PadZ = "Z button";
    PadLeftBumper = "Left bumper";
    PadLeftTrigger = "Left trigger";
    PadRightBumper = "Right bumper";
    PadRightTrigger = "Right trigger";
    PadSelect = "Back";
    PadStart = "Start";
    PadMode = "Guide";
    PadLeftThumb = "Left stick press";
    PadRightThumb = "Right stick press";
    PadDUp = "D-pad up";
    PadDDown = "D-pad down";
    PadDLeft = "D-pad left";
    PadDRight = "D-pad right";
    PadUnknown = "Unknown button";
    /// A gamepad's axes, each way.
    AxisLeftRight = "Left stick right";
    AxisLeftLeft = "Left stick left";
    AxisLeftUp = "Left stick up";
    AxisLeftDown = "Left stick down";
    AxisRightRight = "Right stick right";
    AxisRightLeft = "Right stick left";
    AxisRightUp = "Right stick up";
    AxisRightDown = "Right stick down";
    AxisLeftZ = "Left trigger axis";
    AxisLeftZReversed = "Left trigger axis (reversed)";
    AxisRightZ = "Right trigger axis";
    AxisRightZReversed = "Right trigger axis (reversed)";
    AxisDPadRight = "D-pad axis right";
    AxisDPadLeft = "D-pad axis left";
    AxisDPadUp = "D-pad axis up";
    AxisDPadDown = "D-pad axis down";
    AxisUnknown = "Unknown axis";
    /// What a box layout's buttons do in HayBox's Melee mode (`melee_phob::haybox::Button`).
    BoxRight = "Right";
    BoxDown = "Down";
    BoxLeft = "Left";
    BoxL = "L";
    BoxModX = "Mod X";
    BoxModY = "Mod Y";
    BoxStart = "Start";
    BoxDRight = "D-pad right";
    BoxDLeft = "D-pad left";
    BoxA = "A";
    BoxCDown = "C-down";
    BoxCLeft = "C-left";
    BoxCUp = "C-up";
    BoxCRight = "C-right";
    BoxB = "B";
    BoxX = "X";
    BoxZ = "Z";
    BoxUp = "Up";
    BoxR = "R";
    BoxY = "Y";
    BoxLightShield = "Light shield";
    BoxMidShield = "Mid shield";

    // The PhobGCC workspace (milestone 7's task 2).
    PhobModePassthrough = "Pass-through (Raw)";
    PhobModePassthroughHelp = "Passes controller inputs straight through untouched. Use for hardware PhobGCCs, box controllers, or raw stock sticks; diagnostics remain live on the right.";
    PhobModeSoftware = "Software PhobGCC";
    PhobOnHelp = "PhobGCC's calibration, snapback filter and trigger modes for a stock controller, done in melee-hd. Off for a box or a controller that has its own.";
    PhobProfile = "Profile";
    PhobNewProfile = "New";
    /// A new profile's name: the first N free.
    PhobProfileName = "Controller {n}";
    PhobRename = "Rename";
    PhobDelete = "Delete";
    PhobDeleteConfirm = "Delete profile \"{name}\"?";
    PhobNameEmpty = "Profile name cannot be empty.";
    PhobNameReserved = "That name is reserved and cannot be used as a profile name.";
    PhobNameExists = "Another profile already uses that file name.";
    PhobSaveFailed = "Could not save profile to disk.";
    PhobOk = "OK";
    PhobNotPlugged = "No controller in this port.";
    PhobNoAdapter = "No GameCube adapter is connected.";
    PhobCalibrateA = "Calibrate Control Stick";
    PhobCalibrateC = "Calibrate C-Stick";
    PhobCalibrated = "Calibrated";
    PhobUncalibratedBadge = "Uncalibrated";
    PhobUncalibrated = "Not calibrated: the stick sends the controller's own values.";
    PhobUndo = "Undo";
    PhobSkip = "Skip to notches";
    PhobSkipHelp = "Skip measuring and adjust the notches of the last calibration.";
    PhobCancel = "Cancel";
    /// Calibration's prompts: the centre, a notch measured (one there may be none at), a notch
    /// adjusted, and how far it has come.
    PhobCentrePrompt = "Let go of the stick and press A";
    PhobNotchMaybe = "Hold the stick at the {notch} notch and press A (no notch there: let go of the stick and press A)";
    PhobNotch = "Hold the stick at the {notch} notch and press A";
    PhobAdjust = "Adjust the {notch} notch";
    PhobAdjustHelp = "Hold X or Y to turn the notch, B to put it back, then press A.";
    PhobStep = "Step {n} of 32";
    PhobNotchStep = "Notch {n} of 12";
    PhobCalibratingNote = "The game gets nothing from this controller until calibration ends. Hold D-pad down for 1 second to cancel.";
    /// Shown prominently in the live PhobGCC workspace while analog-stick menu navigation is suppressed.
    PhobStickNavHint = "Control stick is live for testing here \u{2014} use the D-pad or mouse to navigate the menu.";
    /// The notches' names, counterclockwise from the right.
    NotchRight = "right";
    NotchRightUpRight = "right, toward up-right";
    NotchUpRight = "up-right";
    NotchUpUpRight = "up, toward up-right";
    NotchUp = "up";
    NotchUpUpLeft = "up, toward up-left";
    NotchUpLeft = "up-left";
    NotchLeftUpLeft = "left, toward up-left";
    NotchLeft = "left";
    NotchLeftDownLeft = "left, toward down-left";
    NotchDownLeft = "down-left";
    NotchDownDownLeft = "down, toward down-left";
    NotchDown = "down";
    NotchDownDownRight = "down, toward down-right";
    NotchDownRight = "down-right";
    NotchRightDownRight = "right, toward down-right";
    PhobSectionFilters = "Snapback & Filters";
    PhobSectionGeometry = "Stick Geometry";
    PhobSectionTriggers = "Triggers";
    PhobSnapbackX = "Snapback X";
    PhobSnapbackY = "Snapback Y";
    PhobSmoothingX = "Smoothing X";
    PhobSmoothingY = "Smoothing Y";
    PhobWaveshapingX = "Waveshaping X";
    PhobWaveshapingY = "Waveshaping Y";
    PhobCSmoothingX = "C-stick smoothing X";
    PhobCSmoothingY = "C-stick smoothing Y";
    PhobCWaveshapingX = "C-stick waveshaping X";
    PhobCWaveshapingY = "C-stick waveshaping Y";
    PhobControlCardinal = "Control cardinal snapping";
    PhobCCardinal = "C-stick cardinal snapping";
    PhobControlScaler = "Control analog scaler";
    PhobCScaler = "C-stick analog scaler";
    PhobLTriggerMode = "L trigger mode";
    PhobRTriggerMode = "R trigger mode";
    PhobLTriggerOffset = "L trigger offset";
    PhobRTriggerOffset = "R trigger offset";
    PhobSnapbackHelp = "Suppresses opposite-direction stick bounce when releasing from the rim. Positive uses PhobGCC's snapback filter; negative uses a low-pass filter; 0 is off.";
    PhobSmoothingHelp = "Smooths stick motion to reduce jitter or snapback at a slight responsiveness cost (0 is off).";
    PhobWaveshapingHelp = "Adjusts stick velocity curve for faster dashes or crisper tilts; negative values also react to acceleration (0 is off).";
    PhobCardinalHelp = "Width of the cardinal snapping zone around pure up, down, left, and right (-2 to 6; 6 is default).";
    PhobScalerHelp = "Scales stick analog output magnitude in percent (90% to 110%; 100% is neutral).";
    PhobTriggerModeHelp = "Selects how the analog slider and digital click map to Melee's shield and air dodge inputs.";
    PhobTriggerOffsetHelp = "Analog threshold or scaled value for trigger modes 4\u{2013}9 (disabled for modes 1\u{2013}3).";
    PhobControlStick = "Control stick";
    PhobCStick = "C-stick";
    PhobL = "L";
    PhobR = "R";
    /// A trigger mode: its number and name (`melee_phob::settings::TRIGGER_MODES`).
    PhobTriggerMode = "{n}: {mode}";
    PhobTriggerMode1 = "Analog and digital";
    PhobTriggerMode2 = "Digital only";
    PhobTriggerMode3 = "Analog only";
    PhobTriggerMode4 = "Analog up to the offset, digital at full";
    PhobTriggerMode5 = "Digital press gives the offset, no digital";
    PhobTriggerMode6 = "Digital press gives the offset and digital";
    PhobTriggerMode7 = "Analog scaled by the offset";
    PhobTriggerMode8 = "Analog up to the offset, no digital";
    PhobTriggerMode9 = "Analog up to the offset at 2.5x, digital at full";
    PhobStickView = "Stick";
    PhobSnapbackView = "Snapback";
    PhobTriggersView = "Triggers";
    PhobMeleeZones = "Melee zones";
    PhobMeleeZonesHelp = "Overlays Melee's deadzone (\u{00b1}23), walk and dash bands, shield-drop region, and angle guides.";
    PhobCaptureMode = "Capture (200 ms)";
    PhobLiveMode = "Live (1 s)";
    PhobFreeze = "Freeze";
    PhobAxisStickX = "Stick X";
    PhobAxisStickY = "Stick Y";
    PhobAxisCStickX = "C-Stick X";
    PhobAxisCStickY = "C-Stick Y";
    PhobSnapbackPrompt = "Flick the stick to the rim and release to capture snapback.";
    PhobOvershoot = "Overshoot: out {out} (raw {raw})";
    PhobOvershootClean = "Clean";
    PhobOvershootCrosses = "Crosses deadzone (>23)";
    PhobClick = "Click";
    PhobLightshield = "43 lightshield threshold";
    PhobWaitingSamples = "Waiting for live controller samples\u{2026}";
    PhobOfflineTitle = "PhobGCC Profiles";
    PhobOfflineEmpty = "No saved profiles yet. Create one to tune PhobGCC settings offline.";

    // The Quick match tab.
    /// The note under Start while it waits.
    QuickWaiting = "Quick match comes with the Slippi ruleset, which starts each match the way a replay plays back, so it plays exactly.";
    QuickNone = "None";
    QuickPort = "P{n}";
    QuickHuman = "Human";
    QuickCpu = "CPU";
    QuickLevel = "Level ";
    QuickStage = "Stage";
    QuickRules = "4 stocks, 8 minutes, items off.";
    QuickStart = "Start";

    // The Recordings tab (milestone 6's task, milestone 7's tasks 14 and 16).
    /// A replay's row when it can't be played or read, and a placeholder's (milestone 7's task
    /// 16, proposed 2026-11-27) until it's read.
    RowModified = "Can't be played: recorded on a modified Melee";
    RowUnreadable = "Can't be read";
    RowCloud = "In the cloud: not read";
    /// The list's columns, and their sort's hover text.
    ColumnDate = "Date";
    ColumnPlayers = "Players";
    ColumnStage = "Stage";
    ColumnLength = "Length";
    SortByDate = "Sort by date";
    SortByPlayers = "Sort by players";
    SortByStage = "Sort by stage";
    SortByLength = "Sort by length";
    FolderMissing = "This folder isn't there yet: melee-hd makes it when it saves its first replay.";
    FolderUnreadable = "This folder can't be read: {error}.";
    Playing = "Playing {name}.";
    BackToMelee = "Back to Melee";
    Folder = "Folder:";
    ChangeFolder = "Change folder\u{2026}";
    UseReplaysFolder = "Use the replays folder";
    Refresh = "Refresh";
    ReadAll = "Read all\u{2026}";
    ReadAllHelp = "Downloads and reads the {n} recordings kept in the cloud.";
    Search = "Search";
    SortBy = "Sort by";
    Reverse = "Reverse";
    ReadingForSearch = "Reading {done} of {total} recordings for the search\u{2026}";
    NoReplays = "No replays (.slp or .slpz files) in this folder.";
    NoMatches = "No recordings match.";
    ReplayRefused = "This replay can't be played: {why}.";
    RowUnreadableHover = "{file}: {why}";
    RowRefusedHover = "{file}: can't be played: {why} ({players})";
    Play = "Play";
    PlayHelp = "Plays the chosen replay from start to finish, then comes back to Melee where you left it.";
    /// The replay viewer's controls under the replay playing (`crate::viewer`).
    Pause = "Pause";
    FrameAdvance = "Frame advance";
    Rewind = "Rewind";
    /// The Rewind button's hover text in the panel.
    RewindHover = "Goes back a frame. Outside the settings, hold , (or the D-pad's left) to rewind.";
    Speed = "Speed";
    SpeedHalf = "Half";
    SpeedNormal = "Normal";
    SpeedDouble = "Double";
    SpeedFast = "As fast as it draws";

    // The replay viewer's bar.
    /// "M:SS (frame N)": the time since the replay's first frame, and Slippi's frame number.
    ViewerTime = "{time} (frame {frame})";
    ViewerSeeking = "Seeking to {time}\u{2026}";
    /// A seek that takes long enough for its meter, with how far it has come.
    ViewerSeekingPercent = "Seeking to {time}\u{2026} {percent}%";
    ViewerRewinding = "Rewinding";
    ViewerPaused = "Paused";
    ViewerSpeed = "Speed: {speed}";
    ViewerPlaying = "Playing";
    /// The bar's status at the replay's end, and how it's left: from the Recordings tab, or from
    /// the command line.
    ViewerEnd = "End of the replay.";
    ViewerLeavePanel = "Esc, then Back to Melee, goes back to Melee.";
    ViewerLeavePanelQuit = "Esc, then Quit, exits.";
    ViewerLeaveQuits = "Esc quits.";
    /// The quit button shown beside "Playing NAME." for a directly launched replay.
    QuitReplay = "Quit";
    /// Match stats card labels, tooltips, and ruleset/end-method badges in the Recordings tab.
    StatsEndTime = "Time";
    StatsEndGame = "Game";
    StatsEndResolved = "Resolved";
    StatsEndNoContest = "No Contest";
    StatsEndNoContestLras = "No Contest (P{port} LRAS)";
    StatsEndUnresolved = "Unresolved";
    StatsEndUnfinished = "Unfinished";
    StatsEndUnknown = "End ({code})";
    StatsTabOverall = "Overall";
    StatsTabKills = "Kills";
    StatsTabOpenings = "Openings & Conversions";
    StatsGroupOffense = "Offense";
    StatsGroupDefense = "Defense";
    StatsGroupNeutral = "Neutral";
    StatsGroupGeneral = "General";
    StatsRowKills = "Kills";
    StatsRowDamageDone = "Damage Done";
    StatsRowConversionRate = "Opening Conversion Rate";
    StatsRowOpeningsPerKill = "Openings / Kill";
    StatsRowDamagePerOpening = "Damage / Opening";
    StatsRowDefenseActions = "Rolls / Air / Spot Dodges";
    StatsRowNeutralWins = "Neutral Wins";
    StatsRowCounterHits = "Counter Hits";
    StatsRowBeneficialTrades = "Beneficial Trades";
    StatsRowNeutralActions = "Wavedash / Waveland / Dash Dance / Ledgegrab";
    StatsRowIpm = "Inputs / Minute";
    StatsRowDigitalIpm = "Digital Inputs / Minute";
    StatsRowLCancel = "L-Cancel";
    StatsColStart = "Start";
    StatsColEnd = "End";
    StatsColKillMove = "Kill Move";
    StatsColDirection = "Direction";
    StatsColPercent = "Percent";
    StatsColDamage = "Damage";
    StatsColMoves = "Moves";
    StatsColOpening = "Opening";
    StatsSelfDestruct = "Self Destruct";
    StatsNoKills = "No kills";
    StatsNoOpenings = "No openings";
    StatsOpeningNeutral = "Neutral";
    StatsOpeningCounterHit = "Counter Hit";
    StatsOpeningTrade = "Trade";
    StatsOpeningUnknown = "Unknown";
    StatsStockRemaining = "Stock taken \u{2014} {n} remaining";
    StatsSinglesOnly = "Openings and conversions are tracked for 1v1 matches.";
    StatsKillSeekHover = "Click to seek 3 s before KO (frame {frame})";
    StatsOpeningSeekHover = "Click to seek to opening (frame {frame})";
    StatsRulesVanilla = "Vanilla";
    StatsRulesSlippi = "Slippi {version}";
    StatsRulesCodes = "Codes";
    StatsRulesUcf = "UCF {ucf}";
    StatsRulesFrozenPs = "Frozen PS";
    StatsRulesPlayerCodes = "+players' codes";
    StatsRulesUnrecognizedCodes = "Codes skipped";
    StatsRulesPal = "PAL";
    StatsCpuLevel = "CPU {level}";
    /// The replay bar's `?` shortcut legend headers, keycap names, and action labels.
    ViewerShortcutController = "Controller";
    ViewerShortcutSpace = "Space";
    ViewerShortcutDpad = "D-pad";
    ViewerShortcutPlayPause = "Play / pause";
    ViewerShortcutStepFrame = "Step frame";
    ViewerShortcutHoldRewind = "Hold to rewind";
    ViewerShortcutSeek5s = "Seek 5 s";
    ViewerShortcutSettings = "Settings";
    /// Interactive replay overlay bar buttons, tooltips, and seek-track hover labels.
    ViewerBarPlayHover = "Play (Space)";
    ViewerBarPauseHover = "Pause (Space)";
    ViewerBarStepBack = "-1f";
    ViewerBarStepBackHover = "Step back 1 frame (hold , to rewind)";
    ViewerBarStepForward = "+1f";
    ViewerBarStepForwardHover = "Step forward 1 frame (.)";
    ViewerBarSpeedFast = "Fast";
    ViewerBarSpeedHover = "Playback speed (Up / Down)";
    ViewerBarStats = "Stats";
    ViewerBarStatsHover = "Match stats and settings (Esc)";
    ViewerSeekTooltip = "{time} \u{00b7} frame {frame}";
    ViewerMarkerMove = "P{port} {move_name} \u{00b7} {percent}%";
    ViewerMarkerSd = "P{port} SD \u{00b7} {percent}%";
    ViewerMarkerKo = "P{port} KO \u{00b7} {percent}%";

    // The meters (`crate::progress`).
    Cancel = "Cancel";
    /// What the window says until Melee's boot shows, and its meter's words while it powers on.
    StartingMelee = "Starting Melee\u{2026}";
    /// The meter while the renderer is made anew (`crate::display`).
    ChangingRenderer = "Changing the renderer\u{2026}";
    /// An NKit image's restore (milestone 7's design call 16): the meter while the disc is
    /// written and while it's checked, the question before, and the panel's line when it was
    /// cancelled.
    NkitRestoring = "Restoring the NKit image\u{2026}";
    NkitChecking = "Checking the restored disc\u{2026}";
    NkitQuestion = "{file} is an NKit image, which melee-hd can't play as it is. Restore it once to a disc image melee-hd keeps (about 1 GB)? It takes a few seconds, and melee-hd goes on when it's done. Your NKit file isn't changed.";
    NkitRestore = "Restore";
    NkitCancelled = "The NKit image wasn't restored.";

    // The notices over the game and the panel's messages.
    /// The line under Melee's Options list (`crate::hooks`).
    OptionsLine = "Z: melee-hd settings";
    /// The note when a gated menu entry is refused (`crate::gates`), naming it.
    GateNote = "{entry} isn't in melee-hd yet. The single-player modes come in a later version.";
    /// Report a bug's outcome.
    ReportSaved = "Saved {file} ({size}) in the settings folder. Nothing was sent.";
    ReportFailed = "The bug report couldn't be saved: {error}.";
    /// A replay from the Recordings tab that didn't start, and Melee stopping without a reason
    /// it can name.
    ReplayFailed = "The replay couldn't start: {error}";
    MeleeStopped = "Melee stopped.";
    MeleeStoppedWhy = "Melee stopped: {why}";
    /// The GPU device lost (a driver reset): melee-hd closes (`App::gpu_lost`).
    GpuLost = "The graphics device was lost, so melee-hd has to close. Start it again to play on.";
    /// Restart Melee…'s question and its button.
    RestartQuestion = "Restart Melee from power-on? Anything the game hasn't saved is lost.";
    Restart = "Restart";

    // The panel's dialogs (`crate::dialogs`), worded as Sarah approved them (2026-10-28).
    RecordingsFolderTitle = "The folder of replays to list";
    PresetFolderTitle = "The folder of shader presets (.slangp)";
    ImportTitle = "Import a save";
    ImportFilter = "Melee saves (.gci) and memory card images (.raw, .card, .gcp)";
    AllFiles = "All files";
    ImportNoSave = "{file} holds no Melee save melee-hd can load: {why}.";
    /// The import's question, naming the Camera Mode snapshots that come with the save.
    ImportQuestion = "Replace your save with the one in {file}? Your current save is kept in the backups folder. Melee restarts from power-on to load it.";
    ImportQuestionSnapshot = "Replace your save with the one in {file} (and its Camera Mode snapshot)? Your current save is kept in the backups folder. Melee restarts from power-on to load it.";
    ImportQuestionSnapshots = "Replace your save with the one in {file} (and its {n} Camera Mode snapshots)? Your current save is kept in the backups folder. Melee restarts from power-on to load it.";
    ImportAndRestart = "Import and restart";
    ImportFailed = "The save couldn't be imported: {error}.";
    ExportTitle = "Export the save";
    ExportGci = ".gci (Dolphin's GCI folder, other tools)";
    ExportRaw = ".raw (a whole memory card image, for Dolphin's memory card slot or ssbm-rs)";
    ExportNoSave = "there's no save yet";
    Exported = "Exported to {path}";
    ExportFailed = "The save couldn't be exported: {error}.";
    UnlockQuestion = "Unlock every character, stage, trophy, event and special message? Your records (matches, times, scores, coins) stay as they are. Your current save is kept in the backups folder, so you can undo this by importing it. Melee restarts from power-on.";
    UnlockAndRestart = "Unlock and restart";
    UnlockFailed = "The save couldn't be unlocked: {error}.";
    DiscTitle = "Choose your Super Smash Bros. Melee disc image (NTSC 1.02)";
    DiscImages = "Disc images";
    CantPlay = "melee-hd can't play {file}:\n{why}";
    ChangeDiscQuestion = "Change the disc to {file}? Melee restarts from power-on. Anything the game hasn't saved is lost.";
    ChangeAndRestart = "Change and restart";
    /// The disc's dialogs at start (`crate::settings`): a disc that played before and can't now,
    /// and the picker's buttons.
    CantPlayKept = "melee-hd can't play the disc image it played before:\n{path}\n\n{why}\n\n";
    CantPlayPicked = "melee-hd can't play {file}:\n{why}\n\n";
    FileGone = "the file isn't there anymore.";
    /// The first launch's word on what melee-hd needs, after a note on a disc that didn't play.
    Welcome = "{note}melee-hd plays Super Smash Bros. Melee from your own copy of the game.\n\nChoose a disc image of Melee, NTSC version 1.02 (game ID {game_id}, revision {revision}), such as an .iso or .rvz file. melee-hd remembers it, so you only do this once.";
    Browse = "Browse\u{2026}";
    Quit = "Quit";
}

/// A language's table: every [`Text`]'s words in it.
pub struct Language {
    /// Its BCP 47 tag, as `settings.txt` keeps it and the system's languages are matched to.
    pub key: &'static str,
    /// Its name in its own language, as the Language setting lists it.
    pub name: &'static str,
    /// Each text's words, in any order (English's are [`ENGLISH`]'s).
    texts: &'static [(Text, &'static str)],
    /// The script it needs a system font for, if egui's own fonts don't draw it.
    pub script: Option<Script>,
}

/// How many languages melee-hd has.
const LANGUAGE_COUNT: usize = 9;

/// The languages melee-hd has, English first (the default, and what a language without a text,
/// or without a font for its script, falls back to). The translations are machine-drafted
/// (2026-11-29), corrections welcome through GitHub issues.
pub static LANGUAGES: [Language; LANGUAGE_COUNT] = [
    Language {
        key: "en",
        name: "English",
        texts: &[],
        script: None,
    },
    Language {
        key: "es",
        name: "Español",
        texts: es::TEXTS,
        script: None,
    },
    Language {
        key: "pt-BR",
        name: "Português (Brasil)",
        texts: pt_br::TEXTS,
        script: None,
    },
    Language {
        key: "fr",
        name: "Français",
        texts: fr::TEXTS,
        script: None,
    },
    Language {
        key: "de",
        name: "Deutsch",
        texts: de::TEXTS,
        script: None,
    },
    Language {
        key: "it",
        name: "Italiano",
        texts: it::TEXTS,
        script: None,
    },
    Language {
        key: "ja",
        name: "日本語",
        texts: ja::TEXTS,
        script: Some(Script::Japanese),
    },
    Language {
        key: "ko",
        name: "한국어",
        texts: ko::TEXTS,
        script: Some(Script::Korean),
    },
    Language {
        key: "zh-Hans",
        name: "简体中文",
        texts: zh_hans::TEXTS,
        script: Some(Script::Chinese),
    },
];

/// The Language setting: the system's language, or one of [`LANGUAGES`] by its key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Choice {
    #[default]
    Automatic,
    Is(&'static str),
}

impl Choice {
    /// The choices in the panel's order.
    pub fn all() -> impl Iterator<Item = Choice> {
        std::iter::once(Choice::Automatic).chain(LANGUAGES.iter().map(|l| Choice::Is(l.key)))
    }

    /// Its value in `settings.txt`.
    pub fn key(self) -> &'static str {
        match self {
            Choice::Automatic => "auto",
            Choice::Is(k) => k,
        }
    }

    /// The choice `settings.txt` keeps as `v`: none for a language melee-hd doesn't have.
    pub fn parse(v: &str) -> Option<Choice> {
        match v {
            "auto" => Some(Choice::Automatic),
            v => LANGUAGES
                .iter()
                .find(|l| l.key == v)
                .map(|l| Choice::Is(l.key)),
        }
    }

    /// Its name in the Language setting.
    pub fn name(self) -> String {
        match self {
            Choice::Automatic => Text::LanguageAutomatic.with(&[("language", &system().name)]),
            Choice::Is(k) => language(k).name.to_owned(),
        }
    }

    /// The language it shows.
    fn language(self) -> &'static Language {
        match self {
            Choice::Automatic => system(),
            Choice::Is(k) => language(k),
        }
    }
}

/// The language with the key `k` (English for one melee-hd doesn't have).
fn language(k: &str) -> &'static Language {
    LANGUAGES
        .iter()
        .find(|l| l.key == k)
        .unwrap_or(&LANGUAGES[0])
}

/// The language shown: an index into [`LANGUAGES`], or [`PSEUDO`].
static SHOWN: AtomicUsize = AtomicUsize::new(0);

/// [`SHOWN`]'s value for the made-up language.
const PSEUDO: usize = usize::MAX;

/// Shows `choice`'s language from now on: English instead when its script has no system font
/// (said in the log), and the made-up one when `MELEE_HD_PSEUDO_LANGUAGE` is set. Any CJK fonts
/// not needed by the chosen language are released so their memory is freed.
pub fn choose(choice: Choice) {
    let shown = if std::env::var_os("MELEE_HD_PSEUDO_LANGUAGE").is_some_and(|v| v != "0") {
        crate::fonts::retain_only(None);
        PSEUDO
    } else {
        apply_choice(choice, crate::fonts::want, crate::fonts::retain_only)
    };
    SHOWN.store(shown, Ordering::Relaxed);
}

/// Resolves `choice` against `want` and notifies `retain` of the resulting active script.
pub(crate) fn apply_choice(
    choice: Choice,
    want: impl Fn(Script) -> bool,
    retain: impl FnOnce(Option<Script>),
) -> usize {
    let shown = drawable(choice.language(), want);
    let active = LANGUAGES.get(shown).and_then(|l| l.script);
    retain(active);
    shown
}

/// `l`'s index in [`LANGUAGES`] when `has_font` finds a font for its script (or it needs none),
/// else English's, said in the log.
fn drawable(l: &'static Language, has_font: impl Fn(Script) -> bool) -> usize {
    if l.script.is_some_and(|s| !has_font(s)) {
        eprintln!("text: no font for {}: showing English", l.key);
        return 0;
    }
    LANGUAGES
        .iter()
        .position(|x| std::ptr::eq(x, l))
        .unwrap_or(0)
}

/// The script the language shown needs a system font for, if any.
pub fn script() -> Option<Script> {
    LANGUAGES
        .get(SHOWN.load(Ordering::Relaxed))
        .and_then(|l| l.script)
}

/// Each language's words, by [`Text::ALL`]'s order, made at first use.
fn table(i: usize) -> &'static [&'static str; COUNT] {
    static TABLES: [OnceLock<Box<[&str; COUNT]>>; LANGUAGE_COUNT] =
        [const { OnceLock::new() }; LANGUAGE_COUNT];
    static PSEUDO_TABLE: OnceLock<Box<[&str; COUNT]>> = OnceLock::new();
    if i == PSEUDO {
        return PSEUDO_TABLE
            .get_or_init(|| Box::new(ENGLISH.map(|en| &*Box::leak(pseudo(en).into_boxed_str()))));
    }
    let l = &LANGUAGES[i];
    if l.texts.is_empty() {
        return &ENGLISH;
    }
    TABLES[i].get_or_init(|| {
        let mut words = Box::new(ENGLISH);
        for (t, w) in l.texts {
            words[*t as usize] = w;
        }
        words
    })
}

impl Text {
    /// Its words in the language shown.
    pub fn get(self) -> &'static str {
        table(SHOWN.load(Ordering::Relaxed))[self as usize]
    }

    /// Its words in the language shown, each `{name}` placeholder replaced by its argument.
    pub fn with(self, args: &[(&str, &dyn Display)]) -> String {
        fill(self.get(), args)
    }
}

impl Display for Text {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.get())
    }
}

/// `text` with each `{name}` replaced by `args`' value for it (a name without one is left as
/// it is).
fn fill(text: &str, args: &[(&str, &dyn Display)]) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let arg = after.find('}').and_then(|close| {
            let name = &after[..close];
            let (_, v) = args.iter().find(|(n, _)| *n == name)?;
            Some((v, close))
        });
        if let Some((v, close)) = arg {
            out.push_str(&v.to_string());
            rest = &after[close + 1..];
        } else {
            out.push('{');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// The `{name}` placeholders in `text`, sorted.
#[cfg(test)]
fn placeholders(text: &str) -> Vec<&str> {
    let mut names: Vec<&str> = text
        .split('{')
        .skip(1)
        .filter_map(|s| s.split_once('}').map(|(n, _)| n))
        .collect();
    names.sort_unstable();
    names
}

/// `en` in the made-up language: each vowel accented, in brackets, and a third longer (with
/// middle dots), its placeholders as they are.
pub fn pseudo(en: &str) -> String {
    let mut out = String::from("[");
    let mut in_name = false;
    let mut letters = 0;
    for c in en.chars() {
        in_name = match c {
            '{' => true,
            '}' => false,
            _ => in_name,
        };
        out.push(if in_name {
            c
        } else {
            letters += usize::from(c.is_alphabetic());
            match c {
                'a' => 'á',
                'e' => 'é',
                'i' => 'í',
                'o' => 'ö',
                'u' => 'ü',
                'c' => 'ç',
                'n' => 'ñ',
                'A' => 'Å',
                'E' => 'É',
                'I' => 'Î',
                'O' => 'Ø',
                'U' => 'Û',
                c => c,
            }
        });
    }
    out.extend(std::iter::repeat_n('\u{b7}', letters.div_ceil(3)));
    out.push(']');
    out
}

/// The system's language among [`LANGUAGES`], looked up once (English when it has none of
/// them).
fn system() -> &'static Language {
    static SYSTEM: OnceLock<usize> = OnceLock::new();
    &LANGUAGES[*SYSTEM.get_or_init(|| pick(&system_languages()))]
}

/// The first of the `preferred` languages (BCP 47 tags, or POSIX locales such as `pt_BR.UTF-8`)
/// melee-hd has: by the whole tag, else by its language alone (`pt-PT` finds `pt-BR`, `es-MX`
/// finds `es`), but Chinese only in its simplified script (`zh-CN`, `zh-Hans-SG` or `zh`; not
/// `zh-TW` or `zh-Hant`). English when it has none.
fn pick(preferred: &[String]) -> usize {
    let tag = |s: &str| {
        let s = s.split(['.', '@']).next().unwrap_or("");
        s.replace('_', "-").to_ascii_lowercase()
    };
    let serves = |key: &str, p: &str| {
        let key = key.to_ascii_lowercase();
        let mut parts = p.split('-');
        let primary = parts.next().unwrap_or("");
        if key == p {
            return true;
        }
        if key.split('-').next() != Some(primary) {
            return false;
        }
        // Traditional Chinese isn't the simplified table's.
        primary != "zh" || parts.all(|s| !matches!(s, "hant" | "tw" | "hk" | "mo"))
    };
    for p in preferred.iter().map(|p| tag(p)) {
        if let Some(i) = LANGUAGES.iter().position(|l| serves(l.key, &p)) {
            return i;
        }
    }
    0
}

/// The system's display languages, the preferred first: Windows' user interface languages.
#[cfg(windows)]
fn system_languages() -> Vec<String> {
    use windows_sys::Win32::Globalization::{GetUserPreferredUILanguages, MUI_LANGUAGE_NAME};
    let (mut n, mut len) = (0u32, 0u32);
    // SAFETY: a null buffer asks for the length the list takes, in UTF-16 units.
    if unsafe {
        GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut n, std::ptr::null_mut(), &mut len)
    } == 0
    {
        return Vec::new();
    }
    let mut buf = vec![0u16; len as usize];
    // SAFETY: `buf` holds the `len` units the call asked for.
    if unsafe { GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut n, buf.as_mut_ptr(), &mut len) }
        == 0
    {
        return Vec::new();
    }
    // Each name ends with a null, and the list with another.
    buf.split(|&c| c == 0)
        .filter(|s| !s.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}

/// The system's display languages, the preferred first: macOS's preferred languages.
#[cfg(target_os = "macos")]
fn system_languages() -> Vec<String> {
    objc2_foundation::NSLocale::preferredLanguages()
        .iter()
        .map(|s| s.to_string())
        .collect()
}

/// The system's display languages, the preferred first: the locale's variables (`LANGUAGE`'s
/// list, then the first of `LC_ALL`, `LC_MESSAGES` and `LANG` that's set), C and POSIX left
/// out.
#[cfg(not(any(windows, target_os = "macos")))]
fn system_languages() -> Vec<String> {
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let mut out: Vec<String> = var("LANGUAGE")
        .map(|v| v.split(':').map(str::to_owned).collect())
        .unwrap_or_default();
    out.extend(["LC_ALL", "LC_MESSAGES", "LANG"].into_iter().find_map(var));
    out.retain(|l| !matches!(l.as_str(), "" | "C" | "POSIX") && !l.starts_with("C."));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What's wrong with a language's table: a text it doesn't have or has twice, or whose
    /// placeholders aren't English's.
    fn problems(l: &Language) -> Vec<String> {
        let mut out = Vec::new();
        for t in Text::ALL {
            let words: Vec<&str> = (l.texts.iter())
                .filter(|(id, _)| *id == t)
                .map(|(_, w)| *w)
                .collect();
            match words[..] {
                [] if std::ptr::eq(l, &LANGUAGES[0]) => {}
                [] => out.push(format!("{}: no {}", l.key, t.key())),
                [w] => {
                    if placeholders(w) != placeholders(ENGLISH[t as usize]) {
                        out.push(format!(
                            "{}: {}'s placeholders aren't English's",
                            l.key,
                            t.key()
                        ));
                    }
                }
                _ => out.push(format!("{}: {} twice", l.key, t.key())),
            }
        }
        out
    }

    /// Every language has every text, once, with English's placeholders (English's own table is
    /// [`ENGLISH`], which has every text by construction).
    #[test]
    fn every_language_has_every_text() {
        assert_eq!(LANGUAGES[0].key, "en");
        let all: Vec<String> = LANGUAGES.iter().flat_map(problems).collect();
        assert_eq!(all, Vec::<String>::new());
        assert_eq!(LANGUAGES.len(), 9);
        // The check finds what's missing or wrong: a table with a text dropped, one twice, and
        // one with a placeholder renamed.
        let mut texts: Vec<(Text, &'static str)> = Text::ALL
            .iter()
            .map(|t| (*t, ENGLISH[*t as usize]))
            .collect();
        let full = Language {
            key: "xx",
            name: "Test",
            texts: Vec::leak(texts.clone()),
            script: None,
        };
        assert_eq!(problems(&full), Vec::<String>::new());
        texts.retain(|(t, _)| *t != Text::Volume);
        texts.push((Text::Resume, "Resume"));
        let at = texts
            .iter()
            .position(|(t, _)| *t == Text::SaveLine)
            .unwrap();
        texts[at].1 = "Your save: {file}, last written {time}";
        let broken = Language {
            key: "xx",
            name: "Test",
            texts: Vec::leak(texts),
            script: None,
        };
        assert_eq!(
            problems(&broken),
            [
                "xx: Resume twice",
                "xx: no Volume",
                "xx: SaveLine's placeholders aren't English's"
            ]
        );
    }

    /// Placeholders are lowercase names in braces, and braces are only placeholders' (so
    /// [`fill`] and a translator can't mistake one).
    #[test]
    fn placeholders_are_names() {
        for t in Text::ALL {
            let en = ENGLISH[t as usize];
            let opens = en.matches('{').count();
            assert_eq!(opens, en.matches('}').count(), "{}", t.key());
            assert_eq!(opens, placeholders(en).len(), "{}", t.key());
            for n in placeholders(en) {
                assert!(
                    !n.is_empty() && n.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'),
                    "{}: {{{n}}}",
                    t.key()
                );
            }
        }
    }

    #[test]
    fn placeholders_are_filled() {
        assert_eq!(
            fill(
                "Your save: {file}, last written {when}",
                &[("when", &"today"), ("file", &"a.gci")]
            ),
            "Your save: a.gci, last written today"
        );
        assert_eq!(fill("{n}x ({n})", &[("n", &3)]), "3x (3)");
        // A placeholder without its argument stays, and a lone brace is kept.
        assert_eq!(fill("{a} {b} {", &[("a", &1)]), "1 {b} {");
        assert_eq!(Text::Factor.with(&[("n", &4)]), "4x");
    }

    /// The system's languages find the table by the whole tag or the language alone, the first
    /// melee-hd has winning; with none, English.
    #[test]
    fn the_system_language_finds_its_table() {
        let s = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let key = |v: &[&str]| LANGUAGES[pick(&s(v))].key;
        assert_eq!(key(&["en-US"]), "en");
        assert_eq!(key(&["en_GB.UTF-8"]), "en");
        assert_eq!(key(&["ja-JP", "fr"]), "ja");
        assert_eq!(key(&["fr_CA.UTF-8@euro"]), "fr");
        assert_eq!(key(&["es-MX"]), "es");
        assert_eq!(key(&["pt-PT"]), "pt-BR");
        assert_eq!(key(&["de-AT", "en"]), "de");
        assert_eq!(key(&["ko-KR"]), "ko");
        for zh in ["zh-CN", "zh-Hans-SG", "zh_CN.UTF-8", "zh"] {
            assert_eq!(key(&[zh]), "zh-Hans", "{zh}");
        }
        // Traditional Chinese has no table: the next language, else English.
        assert_eq!(key(&["zh-TW", "ja"]), "ja");
        assert_eq!(key(&["zh-Hant-HK"]), "en");
        assert_eq!(key(&["nl-NL", "sv"]), "en");
        assert_eq!(key(&[]), "en");
        // Every OS's lookup answers (whatever the machine's languages are).
        let _ = system_languages();
        assert!(std::ptr::eq(
            system(),
            &LANGUAGES[pick(&system_languages())]
        ));
    }

    /// The made-up language keeps placeholders, and is longer than English.
    #[test]
    fn the_pseudo_language_keeps_placeholders() {
        let p = pseudo("Drawing in software ({adapter}): no card");
        assert_eq!(
            p,
            "[Dráwíñg íñ söftwáré ({adapter}): ñö çárd\u{b7}\u{b7}\u{b7}\u{b7}\u{b7}\u{b7}\u{b7}\u{b7}]"
        );
        for t in Text::ALL {
            let en = ENGLISH[t as usize];
            assert_eq!(placeholders(&pseudo(en)), placeholders(en), "{}", t.key());
        }
    }

    /// A language whose script has no font shows English; one that needs none shows itself
    /// whatever the fonts.
    #[test]
    fn a_language_without_a_font_shows_english() {
        let none = |_: Script| false;
        let all = |_: Script| true;
        for (i, l) in LANGUAGES.iter().enumerate() {
            assert_eq!(drawable(l, all), i, "{}", l.key);
            let want = if l.script.is_some() { 0 } else { i };
            assert_eq!(drawable(l, none), want, "{}", l.key);
        }
        assert!(LANGUAGES.iter().filter(|l| l.script.is_some()).count() == 3);
    }

    /// The Language setting's choices, as `settings.txt` keeps them.
    #[test]
    fn the_language_choice_is_kept_by_its_key() {
        for c in Choice::all() {
            assert_eq!(Choice::parse(c.key()), Some(c));
        }
        assert_eq!(Choice::parse("auto"), Some(Choice::Automatic));
        assert_eq!(Choice::parse("en"), Some(Choice::Is("en")));
        assert_eq!(Choice::parse("pt-BR"), Some(Choice::Is("pt-BR")));
        assert_eq!(Choice::parse("tlh"), None);
        assert_eq!(Choice::Is("en").name(), "English");
        assert_eq!(Choice::Is("ja").name(), "日本語");
        assert_eq!(Choice::all().count(), LANGUAGE_COUNT + 1);
    }
}
