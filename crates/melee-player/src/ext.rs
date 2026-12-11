//! Extension points and app branding for downstream players built on `melee-player`.
//!
//! `melee-hd` itself runs with [`Brand::melee_hd`] and [`NoopExtension`], adding zero overhead to
//! its default offline path. Downstream clients supply their own [`Brand`] (app name, version,
//! settings folder, repository URL, log stem, update-check policy, default deflicker override)
//! and an [`Extension`] (main-thread interactive HUD/settings tabs + an optional `Send`
//! [`TickExtension`] for menu interception and netplay rollback driving).

use std::fmt;
use std::path::PathBuf;
use std::sync::OnceLock;

use melee_audio::Mixer;
pub use melee_render::cosmetic::{FriendlyIndicator, FriendlyKind};
use melee_sim::game::gm::machine::Phase;
use melee_sim::game::record::{OnlineGameInfo, online_start};
use melee_sim::game::state::Game;
use melee_sim::game::vs_match::{Frame, Player as VsPlayer, Settings as VsSettings};
use melee_sim::input::pad::PadStatus;

use crate::power::Run;
use crate::session::Session;

/// App identity and defaults for a player built on `melee-player`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Brand {
    /// Display name shown in titles, dialogs, logs, and user-facing strings.
    pub name: String,
    /// Running semantic version of the branded binary (used for update comparison and User-Agent).
    pub version: String,
    /// Settings/cache directory name for stable and local builds (e.g. `"melee-hd"`).
    pub settings_dir: String,
    /// Settings/cache directory name for dev builds (e.g. `"melee-hd-dev"`).
    pub dev_settings_dir: String,
    /// Environment variable overriding the settings folder path (e.g. `"MELEE_HD_SETTINGS"`).
    pub settings_env_var: String,
    /// Repository URL used for update checks (e.g. `"https://github.com/owner/repo"`).
    pub repository_url: String,
    /// Prefix for per-process log files (`<log_stem>-<pid>.log`).
    pub log_stem: String,
    /// Whether update checks are permitted for this binary. `None` keeps `melee-hd`'s built-in
    /// release-channel policy (`Channel::Stable` only); `Some(true)` enables update checks on
    /// branded release builds not stamped by `melee-hd`'s dist tool; `Some(false)` disables them.
    pub allow_update_check: Option<bool>,
    /// Whether Melee's 480i GX vertical deflicker copy filter is enabled (`true` follows the game's
    /// retail video mode; `false` applies a presentation-only `VFILTER_NONE` override in
    /// `melee-render` without altering simulation or memory-card save state).
    pub default_deflicker: bool,
}

impl Brand {
    /// `melee-hd`'s own defaults.
    pub fn melee_hd() -> Self {
        Self {
            name: "melee-hd".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            settings_dir: "melee-hd".to_owned(),
            dev_settings_dir: "melee-hd-dev".to_owned(),
            settings_env_var: "MELEE_HD_SETTINGS".to_owned(),
            repository_url: env!("CARGO_PKG_REPOSITORY").to_owned(),
            log_stem: "melee-hd".to_owned(),
            allow_update_check: None,
            default_deflicker: true,
        }
    }
}

/// Explicitly installed process-wide brand (never populated by read-only [`brand`] fallback calls).
static BRAND: OnceLock<Brand> = OnceLock::new();
/// Fallback default returned when [`brand`] is called before [`init_brand`] (e.g. in unit tests).
static DEFAULT_BRAND: OnceLock<Brand> = OnceLock::new();

/// Sets the process-wide [`Brand`]; called once by [`crate::run`]. Panics if a different brand
/// was already installed in this process.
pub(crate) fn init_brand(brand: Brand) {
    if let Err(attempted) = BRAND.set(brand)
        && BRAND.get() != Some(&attempted)
    {
        panic!(
            "melee_player::run called with conflicting Brand `{}` after `{}` was already initialized",
            attempted.name,
            BRAND.get().map_or("<unset>", |b| b.name.as_str())
        );
    }
}

/// Returns the active [`Brand`], falling back to [`Brand::melee_hd`] if [`crate::run`] has not
/// installed one yet. Calling this before [`crate::run`] does not block a later custom brand.
pub fn brand() -> &'static Brand {
    BRAND
        .get()
        .unwrap_or_else(|| DEFAULT_BRAND.get_or_init(Brand::melee_hd))
}

/// High-level menu location inside Melee's main menu scene.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuPlace {
    /// Top-level Main Menu list (`1-P Mode`, `VS. Mode`, `Trophies`, `Options`, `Data`, ...).
    Main,
    /// The Options list (`Rumble`, `Sound`, `Deflicker`, `Language`, `Erase Data`).
    Options,
    /// Any other list in Melee's main menu scene (1-P, VS, Trophies, Data, Records, ...).
    OtherList,
    /// Outside the main menu lists (title, CSS, SSS, match, sub-screens, replay).
    Elsewhere,
}

/// A fresh menu button edge seen while Melee is inside a main-menu list and ready for input
/// (`game.menu.cooldown == 0`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MenuAction {
    /// Controller port (`0..4`) that pressed the button.
    pub port: usize,
    /// Fresh confirm edge (`A` or `Start`, tracked independently per button).
    pub confirm: bool,
    /// Fresh back edge (`B`).
    pub back: bool,
    /// Fresh `Z` press edge.
    pub z: bool,
    /// Currently hovered list index in `game.menu.flow.hovered_selection`.
    pub hovered_selection: u16,
}

/// How [`TickExtension::on_menu_action`] responds to a menu button press.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum MenuIntercept {
    /// Pass inputs through to Melee untouched.
    #[default]
    Pass,
    /// Swallow the triggering button(s) until release and open the player's Settings overlay.
    OpenSettings,
    /// Swallow the triggering button(s) until release; the extension handles the transition itself.
    Consume,
}

/// Descriptor for an extra top-level tab added to the Settings overlay by an [`Extension`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TabSpec {
    /// Stable identifier passed back to [`Extension::show_tab`].
    pub id: &'static str,
    /// Heading label shown in the top tab bar.
    pub title: &'static str,
}

/// Presentation-only and online-safe cosmetic toggles supplied by an [`Extension`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CosmeticOverrides {
    /// Skips Fountain of Dreams' EFB reflection pass and water reflection texture stage.
    pub lagless_fod: bool,
    /// Suppresses Final Destination's cycling background pieces (`map_id 4..=9`) and cycling fog
    /// in presentation only, keeping simulation and RNG bit-identical with Slippi Dolphin.
    pub freeze_fd_background: bool,
    /// Shifts 2-player HUD displays to `IfAll.dat`'s centered 2P layout positions.
    pub center_align_2p_hud: bool,
    /// 4-bit port mask enabling Flash Red on Failed L-Cancel (bit `p` = port `p`, `0..4`).
    /// Online sessions must set at most the single local player port bit.
    pub flash_red_lcancel_ports: u8,
    /// Local player port (`0..4`) for Show Friendly Player Indicators (`YOU` over local player,
    /// heart over teammates in Teams mode), projected onto [`HudContext::friendly_indicators`].
    pub friendly_indicator_port: Option<u8>,
}

/// Per-player slot configuration for [`OnlineMatchConfig`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OnlinePlayer {
    /// Port index (`0..4`).
    pub port: u8,
    /// External VS character ID (`melee_sim::game::roster::Character::vs_kind`).
    pub character: u8,
    /// Costume index (`0..`).
    pub costume: u8,
    /// Player kind (`0` = human, `1` = CPU).
    pub kind: u8,
    /// CPU level (`1..=9`, ignored for humans).
    pub cpu_level: u8,
    /// Team index (`0` = Red, `1` = Blue, `2` = Green; ignored when `teams == false`).
    pub team: u8,
    /// Optional Shift-JIS nametag characters (zero-padded).
    pub nametag: [u16; 8],
    /// Optional online display name written to Slippi `GAME_START` (UTF-8/ASCII, truncated to 30 bytes).
    pub display_name: String,
    /// Optional Slippi connect code written to `GAME_START` (truncated to 9 bytes).
    pub connect_code: String,
    /// Optional Slippi UID written to `GAME_START` (truncated to 28 bytes).
    pub slippi_uid: String,
}

/// Negotiated Slippi online match configuration passed to [`TickContext::start_online_match`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OnlineMatchConfig {
    /// External VS stage ID (`melee_sim::game::roster::Stage::vs_kind`).
    pub stage: u16,
    /// Active players in the match (2 to 4 entries).
    pub players: Vec<OnlinePlayer>,
    /// Stock count (default 4).
    pub stocks: u8,
    /// Time limit in minutes (default 8).
    pub minutes: u8,
    /// Whether Teams mode (2v2) is enabled.
    pub teams: bool,
    /// Whether in-game pausing is permitted (`false` for Ranked/Unranked, `true` for Direct).
    pub pause_allowed: bool,
    /// Synchronized initial RNG seed agreed over Slippi netplay.
    pub rng_seed: u32,
    /// Whether Slippi's Frozen Pokémon Stadium toggle is enabled.
    pub frozen_ps: bool,
    /// Optional Slippi match ID string written to `GAME_START`.
    pub match_id: String,
    /// 1-based game number within the set.
    pub game_number: u32,
    /// Tiebreak number within the game.
    pub tiebreak_number: u32,
    /// Whether to attach a rollback-aware `Recorder` to the launched match.
    pub record_slp: bool,
}

fn copy_cstr<const N: usize>(src: &str) -> [u8; N] {
    let mut out = [0u8; N];
    let max = N.saturating_sub(1);
    let mut n = src.len().min(max);
    while n > 0 && !src.is_char_boundary(n) {
        n -= 1;
    }
    out[..n].copy_from_slice(&src.as_bytes()[..n]);
    out
}

/// Context passed to [`Extension::paint_hud`] when rendering interactive 4K overlay chrome over
/// Melee.
pub struct HudContext<'a> {
    /// Live simulation state when a session is running.
    pub game: Option<&'a Game>,
    /// Current menu list location (or [`MenuPlace::Elsewhere`]).
    pub menu_place: MenuPlace,
    /// Currently hovered list entry when inside a main-menu list.
    pub hovered_selection: Option<u16>,
    /// Whether the Settings overlay is currently open.
    pub panel_open: bool,
    /// Active viewport aspect ratio (width / height).
    pub aspect: f32,
    /// Total ticks advanced in the current session.
    pub tick: u64,
    /// Projected friendly player indicators (`YOU` / teammate heart) when
    /// [`CosmeticOverrides::friendly_indicator_port`] is set.
    pub friendly_indicators: &'a [FriendlyIndicator],
    open_panel: bool,
    open_tab: Option<&'static str>,
}

impl<'a> HudContext<'a> {
    pub(crate) fn new(
        game: Option<&'a Game>,
        menu_place: MenuPlace,
        hovered_selection: Option<u16>,
        panel_open: bool,
        aspect: f32,
        tick: u64,
        friendly_indicators: &'a [FriendlyIndicator],
    ) -> Self {
        Self {
            game,
            menu_place,
            hovered_selection,
            panel_open,
            aspect,
            tick,
            friendly_indicators,
            open_panel: false,
            open_tab: None,
        }
    }

    /// Requests that the player open the Settings overlay on this frame.
    pub fn open_panel(&mut self) {
        self.open_panel = true;
    }

    /// Requests that the player open the Settings overlay directly to an extension tab `tab_id`.
    pub fn open_tab(&mut self, tab_id: &'static str) {
        self.open_panel = true;
        self.open_tab = Some(tab_id);
    }

    /// Active settings directory for the current [`Brand`] and build channel.
    pub fn settings_dir(&self) -> PathBuf {
        crate::settings::folder()
    }

    pub(crate) fn take_open_request(&mut self) -> (bool, Option<&'static str>) {
        (self.open_panel, self.open_tab.take())
    }
}

/// Context passed to [`Extension::show_tab`] when rendering an extension's Settings tab.
pub struct PanelContext<'a> {
    disc_path: &'a str,
    online_locked: bool,
    pub(crate) close_panel: bool,
    pub(crate) request_restart: bool,
    pub(crate) message: Option<(String, bool)>,
}

impl<'a> PanelContext<'a> {
    pub(crate) fn new(disc_path: &'a str, online_locked: bool) -> Self {
        Self {
            disc_path,
            online_locked,
            close_panel: false,
            request_restart: false,
            message: None,
        }
    }

    /// Closes the Settings overlay and resumes Melee.
    pub fn close_panel(&mut self) {
        self.close_panel = true;
    }

    /// Requests a clean restart of the Melee session (vetoed when [`Self::online_locked`] is
    /// true).
    pub fn request_restart(&mut self) {
        self.request_restart = true;
    }

    /// Shows a status or error banner in the Settings overlay footer.
    pub fn set_message(&mut self, msg: impl Into<String>, ok: bool) {
        self.message = Some((msg.into(), ok));
    }

    /// Active settings directory for the current [`Brand`] and build channel.
    pub fn settings_dir(&self) -> PathBuf {
        crate::settings::folder()
    }

    /// Path of the currently configured Melee disc image.
    pub fn disc_path(&self) -> &str {
        self.disc_path
    }

    /// Whether the extension currently has online-clean enforcement active.
    pub fn online_locked(&self) -> bool {
        self.online_locked
    }
}

/// Errors returned by [`TickContext::restore_snapshot`] or [`TickContext::step_replay_silent`]
/// when rollback window invariants are violated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotError {
    /// Snapshot was taken from a different session instance or kind (`Console` vs standalone
    /// `Match`).
    SessionKindMismatch,
    /// Snapshot belongs to a different scene instance (`scene_gen`), live-match state, or `Phase`,
    /// or a silent historical replay attempted to cross a pending/completed scene exit.
    SceneBoundaryCrossed,
    /// A legacy non-rollback `.inputs` or `.slp` recorder is attached to this session; rollback
    /// sessions must opt out of legacy recorders so downstream owns rollback-aware recording.
    LegacyRecorderActive,
}

impl fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SnapshotError::SessionKindMismatch => {
                write!(f, "rollback snapshot does not match active session")
            }
            SnapshotError::SceneBoundaryCrossed => {
                write!(
                    f,
                    "rollback snapshot or replay cannot cross a scene boundary"
                )
            }
            SnapshotError::LegacyRecorderActive => {
                write!(
                    f,
                    "rollback is not permitted while a legacy non-rollback recorder is active"
                )
            }
        }
    }
}

impl std::error::Error for SnapshotError {}

/// Discriminant identifying the active session and scene instance so rollback snapshots stay
/// strictly within one scene of one session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SceneKey {
    session_id: u64,
    console_kind: bool,
    in_live_match: bool,
    phase: Phase,
    scene_gen: u64,
}

impl SceneKey {
    fn of(session: &Session) -> Self {
        Self {
            session_id: session.id,
            console_kind: matches!(session.run, Run::Console(_)),
            in_live_match: session.in_live_match(),
            phase: session.game().machine.phase,
            scene_gen: session.scene_gen,
        }
    }
}

/// Reusable opaque rollback snapshot of full simulation `Run` state (`Game`, `Archives`, card,
/// joiner files, aside), `ended` flag, scene boundary key, and audio [`Mixer`] state.
///
/// Capturing into an existing [`Snapshot`] via [`TickContext::save_snapshot_into`] reuses heap
/// allocations across frames so steady-state 7-frame rollback rings do not reallocate per tick.
pub struct Snapshot {
    run: Run,
    ended: bool,
    scene: SceneKey,
    mixer: Option<Mixer>,
}

impl Snapshot {
    pub(crate) fn capture(session: &Session) -> Self {
        Self {
            run: session.run.clone(),
            ended: session.ended,
            scene: SceneKey::of(session),
            mixer: session.sound.as_ref().map(|s| s.keep()),
        }
    }

    pub(crate) fn capture_into(&mut self, session: &Session) {
        self.run.clone_from(&session.run);
        self.ended = session.ended;
        self.scene = SceneKey::of(session);
        match (&mut self.mixer, &session.sound) {
            (Some(dst), Some(snd)) => dst.clone_from(snd.mixer()),
            (slot, Some(snd)) => *slot = Some(snd.keep()),
            (slot, None) => *slot = None,
        }
    }

    pub(crate) fn restore(&self, session: &mut Session) -> Result<(), SnapshotError> {
        if session.has_legacy_recorder() {
            return Err(SnapshotError::LegacyRecorderActive);
        }
        let cur = SceneKey::of(session);
        if cur.session_id != self.scene.session_id || cur.console_kind != self.scene.console_kind {
            return Err(SnapshotError::SessionKindMismatch);
        }
        if cur != self.scene {
            return Err(SnapshotError::SceneBoundaryCrossed);
        }
        session.run.clone_from(&self.run);
        session.ended = self.ended;
        if let (Some(snd), Some(kept)) = (&mut session.sound, &self.mixer) {
            let audio = match &mut session.run {
                Run::Console(s) => &mut s.game.audio,
                Run::Match(m) => &mut m.game.audio,
            };
            snd.rollback_restore(kept, audio);
        }
        Ok(())
    }
}

/// Outcome returned by [`TickExtension::step`] for a single simulation tick slot.
pub enum TickOutcome {
    /// Advance the session normally by one tick with the supplied controller pads.
    Run([PadStatus; 4]),
    /// The extension already advanced/replayed the session and produced the tick's final [`Frame`].
    Handled(Frame),
    /// Hold the current frame without advancing the simulation tick or consuming the added-delay
    /// queue (e.g., waiting at the rollback ceiling for a remote peer).
    Stall,
}

/// Tick-thread context passed to [`TickExtension::step`].
pub struct TickContext<'a> {
    session: &'a mut Session,
    raw_pads: [PadStatus; 4],
    pads: [PadStatus; 4],
    panel_open: bool,
    tick: u64,
    pub(crate) rolled_back: bool,
    pub(crate) open_panel: bool,
    pub(crate) last_replay_pads: Option<[PadStatus; 4]>,
    pub(crate) predicted_pads: Option<[PadStatus; 4]>,
}

impl<'a> TickContext<'a> {
    pub(crate) fn new(
        session: &'a mut Session,
        raw_pads: [PadStatus; 4],
        pads: [PadStatus; 4],
        panel_open: bool,
        tick: u64,
    ) -> Self {
        Self {
            session,
            raw_pads,
            pads,
            panel_open,
            tick,
            rolled_back: false,
            open_panel: false,
            last_replay_pads: None,
            predicted_pads: None,
        }
    }

    /// Total ticks advanced in the current session.
    pub fn tick(&self) -> u64 {
        self.tick
    }

    /// Locally sampled controller pads before added input delay.
    pub fn raw_pads(&self) -> [PadStatus; 4] {
        self.raw_pads
    }

    /// Controller pads that would be applied on this tick after added input delay (peeked without
    /// mutating the delay queue until the tick advances).
    pub fn pads(&self) -> [PadStatus; 4] {
        self.pads
    }

    /// Whether the Settings overlay is currently open.
    pub fn panel_open(&self) -> bool {
        self.panel_open
    }

    /// Shared view of the live simulation state.
    pub fn game(&self) -> &Game {
        self.session.game()
    }

    /// Mutable access to the live simulation state.
    pub fn game_mut(&mut self) -> &mut Game {
        self.session.game_mut()
    }

    /// Replays one historical rollback catch-up tick (`T0..T_now`) silently without recording
    /// session reads, running menu gates/hooks, committing replay/card side effects, or queuing
    /// audio PCM (`Mixer::mix_silent`). Refuses to step when a legacy non-rollback recorder is
    /// attached or when a scene exit is already pending (`game.scene.ending != 0`). If the step
    /// itself crosses a scene boundary, returns `Err(SnapshotError::SceneBoundaryCrossed)` after
    /// the step so the caller must restore a snapshot or abandon rollback.
    pub fn step_replay_silent(&mut self, pads: [PadStatus; 4]) -> Result<Frame, SnapshotError> {
        if self.session.has_legacy_recorder() {
            return Err(SnapshotError::LegacyRecorderActive);
        }
        if self.session.game().scene.ending != 0 {
            return Err(SnapshotError::SceneBoundaryCrossed);
        }
        let before = SceneKey::of(self.session);
        self.last_replay_pads = Some(pads);
        let f = self.session.step_rollback_replay(pads, true);
        if SceneKey::of(self.session) != before {
            return Err(SnapshotError::SceneBoundaryCrossed);
        }
        Ok(f)
    }

    /// Runs the final present tick (`T_now`) of a rollback replay without running menu
    /// gates/hooks, committing memory-card updates, tracking scene-boundary transitions, and
    /// emitting smoothly bridged rollback audio. Refuses to step when a legacy non-rollback
    /// recorder is attached (`SnapshotError::LegacyRecorderActive`) or when a scene exit is
    /// already pending (`game.scene.ending != 0`, returning `SnapshotError::SceneBoundaryCrossed`
    /// so online matches do not step into offline `hand_back()` and keep the match/recorder intact
    /// until the caller calls [`TickContext::exit_online_match`]).
    pub fn step_replay_present(&mut self, pads: [PadStatus; 4]) -> Result<Frame, SnapshotError> {
        if self.session.has_legacy_recorder() {
            return Err(SnapshotError::LegacyRecorderActive);
        }
        if self.session.game().scene.ending != 0 {
            return Err(SnapshotError::SceneBoundaryCrossed);
        }
        self.last_replay_pads = Some(pads);
        Ok(self.session.step_rollback_replay(pads, false))
    }

    /// Overrides the 4-port pads that high-refresh `Extrapolate` (`--high-refresh on`) feeds into
    /// the next-tick lookahead prediction after this tick commits.
    ///
    /// Online/rollback extensions should call this before returning [`TickOutcome::Handled`] with
    /// the next-tick delayed local pad on `local_port` and last-confirmed/predicted remote pad on
    /// each remote port; if unset on [`TickOutcome::Handled`], `melee-player` falls back to the
    /// pads passed to [`TickContext::step_replay_present`] rather than raw physical `raw_pads`.
    pub fn set_predicted_pads(&mut self, pads: [PadStatus; 4]) {
        self.predicted_pads = Some(pads);
    }

    /// Captures a new rollback [`Snapshot`] of simulation, archive, session, and audio mixer state.
    pub fn save_snapshot(&self) -> Snapshot {
        Snapshot::capture(self.session)
    }

    /// Overwrites an existing [`Snapshot`] in place, reusing its heap allocations.
    pub fn save_snapshot_into(&self, dst: &mut Snapshot) {
        dst.capture_into(self.session);
    }

    /// Restores simulation, archive, session, and rollback-crossfaded audio mixer state from
    /// `snap`, enforcing session-kind and scene-boundary invariants, and flags the renderer for
    /// rollback camera smoothing (`Frames::notify_rollback`).
    pub fn restore_snapshot(&mut self, snap: &Snapshot) -> Result<(), SnapshotError> {
        snap.restore(self.session)?;
        self.rolled_back = true;
        Ok(())
    }

    /// Marks that a rollback occurred on this tick even if the extension restored state manually.
    pub fn notify_rollback(&mut self) {
        self.rolled_back = true;
    }

    /// Requests that the main thread open the Settings overlay after this tick lands.
    pub fn request_open_panel(&mut self) {
        self.open_panel = true;
    }

    /// Whether the active console session is currently running a live Slippi match.
    pub fn in_live_match(&self) -> bool {
        self.session.in_live_match()
    }

    /// Launches a Slippi online live match directly from a console session (setting the menus
    /// aside untouched) using the negotiated `cfg`.
    ///
    /// Forces `FpMode::Slippi` before spawning the match (even if the user's offline settings
    /// selected `Ruleset::Vanilla`) so every spawn, tick, and rollback matches Slippi Dolphin
    /// bit-for-bit; [`TickContext::exit_online_match`] restores the console ruleset's FP mode.
    pub fn start_online_match(&mut self, cfg: &OnlineMatchConfig) -> Result<(), String> {
        if !matches!(
            (&self.session.run, &self.session.console),
            (Run::Console(_), Some(_))
        ) {
            return Err("start_online_match requires a console session".to_owned());
        }
        if cfg.players.len() < 2 || cfg.players.len() > 4 {
            return Err(format!(
                "online match requires 2 to 4 players, got {}",
                cfg.players.len()
            ));
        }
        let mut seen_ports = 0u8;
        for pl in &cfg.players {
            if pl.port >= 4 {
                return Err(format!("invalid online player port {}", pl.port));
            }
            let bit = 1u8 << pl.port;
            if seen_ports & bit != 0 {
                return Err(format!("duplicate online player port {}", pl.port));
            }
            seen_ports |= bit;
        }
        let vs_players: Vec<VsPlayer> = cfg
            .players
            .iter()
            .map(|pl| VsPlayer {
                character: pl.character,
                costume: pl.costume,
                port: pl.port,
                kind: pl.kind,
                cpu_level: pl.cpu_level,
                team: pl.team,
            })
            .collect();
        let mut rules = melee_sim::game::gm::vs_mode::GameRules::vs(cfg.stocks, cfg.minutes);
        rules.pause = u8::from(cfg.pause_allowed);
        rules.friendly_fire = u8::from(cfg.teams);
        let prefs = melee_sim::game::gm::vs_mode::GamePrefs {
            item_freq: 0xFF,
            item_mask: 0,
            ..Default::default()
        };
        let mut start_data = VsSettings::vs_with(cfg.stage, &vs_players, &rules, &prefs).start;
        start_data.rules.is_teams = u8::from(cfg.teams);
        if cfg.teams {
            melee_sim::game::gm::vs_mode::setup_sub_colors(&mut start_data);
        }
        let mut nametags = [[0u16; 8]; 4];
        let mut online = OnlineGameInfo {
            match_id: copy_cstr(&cfg.match_id),
            game_number: cfg.game_number,
            tiebreak_number: cfg.tiebreak_number,
            ..OnlineGameInfo::default()
        };
        for pl in &cfg.players {
            let idx = usize::from(pl.port);
            if idx < 4 {
                nametags[idx] = pl.nametag;
                online.display_names[idx] = copy_cstr(&pl.display_name);
                online.connect_codes[idx] = copy_cstr(&pl.connect_code);
                online.slippi_uids[idx] = copy_cstr(&pl.slippi_uid);
            }
        }
        let (replay_start, setup) = online_start(
            &start_data,
            cfg.rng_seed,
            cfg.frozen_ps,
            nametags,
            Some(online),
        );
        let record = cfg.record_slp.then_some(setup);
        let prev_fp = self.session.fp;
        self.session.fp = melee_sim::gekko_fp::FpMode::Slippi;
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Slippi);
        let result = {
            let (Run::Console(s), Some(p)) = (&mut self.session.run, &mut self.session.console)
            else {
                unreachable!("checked console session above");
            };
            let mut live = crate::power::Live::with_prefetch(
                &p.disc,
                &mut p.prefetch,
                crate::power::Source::Now([PadStatus::default(); 4]),
            );
            s.start_online_match(&replay_start, cfg.frozen_ps, record, &mut live)
        };
        if let Err(e) = result {
            self.session.fp = prev_fp;
            melee_sim::gekko_fp::set_fp_mode(prev_fp);
            return Err(e);
        }
        if let Some(snd) = &mut self.session.sound {
            self.session.online_saved_mixer = Some(snd.keep());
            snd.restore(&melee_audio::Mixer::new());
            if let Run::Console(s) = &mut self.session.run {
                snd.mix_silent(&mut s.game.audio, &s.data);
            }
        }
        self.session.scene_gen = self.session.scene_gen.wrapping_add(1);
        Ok(())
    }

    /// Exits an active live match started via [`TickContext::start_online_match`] and restores
    /// the saved menus session and its ruleset FP mode cleanly. Returns `true` if a live match
    /// was exited; always resyncs `Session::fp` / `gekko_fp` to the active console FP mode even
    /// if the live match had already handed back naturally.
    pub fn exit_online_match(&mut self) -> bool {
        let (exited, active_fp, in_live) = {
            let Run::Console(s) = &mut self.session.run else {
                return false;
            };
            let exited = s.exit_online_match();
            (exited, s.active_fp_mode(), s.in_live_match())
        };
        self.session.fp = active_fp;
        melee_sim::gekko_fp::set_fp_mode(active_fp);
        if !in_live
            && let Some(kept) = self.session.online_saved_mixer.take()
            && let Some(snd) = &mut self.session.sound
        {
            snd.restore(&kept);
        }
        if exited {
            self.session.scene_gen = self.session.scene_gen.wrapping_add(1);
        }
        exited
    }
}

/// Result of one [`HeadlessConsoleSession::step_with`] call, reporting whether a simulation
/// frame ran (vs stalled) alongside the [`TickContext`] flags set by the [`TickExtension`].
pub struct HeadlessStep {
    /// Produced simulation frame, or `None` when [`TickExtension::step`] returned
    /// [`TickOutcome::Stall`].
    pub frame: Option<Frame>,
    /// Whether the extension rolled back during this tick.
    pub rolled_back: bool,
    /// Whether the extension requested opening the Settings overlay.
    pub open_panel: bool,
    /// Next-tick lookahead pads that high-refresh `Extrapolate` would feed into `predicted_step`.
    pub predicted_pads: [PadStatus; 4],
}

/// Minimal headless console session wrapper for downstream integration tests that drive a real
/// [`TickExtension`] through [`TickContext`] (`start_online_match`, rollback snapshots, silent/
/// present replays, `TickOutcome::Stall`, and `exit_online_match`) without opening a window.
///
/// Must be booted and stepped on a thread with at least [`crate::GAME_STACK`] bytes of stack on
/// Windows and Linux (Melee's simulation recursion depth).
pub struct HeadlessConsoleSession {
    session: Session,
    delay: melee_input::Delay,
    tick: u64,
}

impl HeadlessConsoleSession {
    /// Boots a headless console session from `disc_path` with `ruleset` (mute audio, no legacy
    /// session or `.slp` recording).
    pub fn boot(
        disc_path: &std::path::Path,
        ruleset: melee_sim::game::ruleset::Ruleset,
    ) -> Result<Self, String> {
        let disc = melee_data::disc::Disc::open(disc_path).map_err(|e| format!("disc: {e}"))?;
        let ruleset_arg = match ruleset {
            melee_sim::game::ruleset::Ruleset::Vanilla => "vanilla",
            melee_sim::game::ruleset::Ruleset::Slippi => "slippi",
        };
        let args = crate::cli::parse_args_os(
            [
                "--power-on",
                "--mute",
                "--no-session-record",
                "--no-record",
                "--ruleset",
                ruleset_arg,
            ]
            .into_iter()
            .map(std::ffi::OsString::from)
            .collect(),
        )?;
        let session = Session::open_with_disc(&args, Some(disc))?;
        Ok(Self {
            session,
            delay: melee_input::Delay::new(0),
            tick: 0,
        })
    }

    /// Drives one simulation tick through `ext` using the same [`TickContext`] and [`TickOutcome`]
    /// dispatch as the live player loop (`Run` advances `delay` and calls `tick_with_menu_hook`;
    /// `Handled` advances `delay` with the extension's frame; `Stall` leaves `delay` and `tick`
    /// unadvanced).
    pub fn step_with(
        &mut self,
        ext: &mut dyn TickExtension,
        raw_pads: [PadStatus; 4],
        panel_open: bool,
    ) -> HeadlessStep {
        let peeked = self.delay.peek(raw_pads);
        let mut ctx = TickContext::new(&mut self.session, raw_pads, peeked, panel_open, self.tick);
        let outcome = ext.step(&mut ctx);
        let rolled_back = ctx.rolled_back;
        let open_panel = ctx.open_panel;
        let last_replay_pads = ctx.last_replay_pads;
        let predicted_override = ctx.predicted_pads;
        match outcome {
            TickOutcome::Run(p) => {
                let _ = self.delay.apply(raw_pads);
                let frame = self.session.tick_with_menu_hook(p, Some(ext));
                self.tick += 1;
                let predicted_pads = predicted_override
                    .or_else(|| self.delay.next())
                    .unwrap_or(p);
                HeadlessStep {
                    frame: Some(frame),
                    rolled_back,
                    open_panel,
                    predicted_pads,
                }
            }
            TickOutcome::Handled(frame) => {
                let _ = self.delay.apply(raw_pads);
                self.tick += 1;
                let predicted_pads = predicted_override.or(last_replay_pads).unwrap_or(peeked);
                HeadlessStep {
                    frame: Some(frame),
                    rolled_back,
                    open_panel,
                    predicted_pads,
                }
            }
            TickOutcome::Stall => HeadlessStep {
                frame: None,
                rolled_back,
                open_panel,
                predicted_pads: predicted_override.unwrap_or(peeked),
            },
        }
    }

    /// Invokes [`TickExtension::on_shutdown`] against the still-live session, mirroring the live
    /// player's shutdown hook immediately before `Session` is dropped.
    pub fn shutdown(&mut self, ext: &mut dyn TickExtension) {
        let neutral = [PadStatus::default(); 4];
        let mut ctx = TickContext::new(&mut self.session, neutral, neutral, false, self.tick);
        ext.on_shutdown(&mut ctx);
    }

    /// Recycles a [`Frame`]'s buffers back into the underlying session.
    pub fn recycle(&mut self, frame: Frame) {
        self.session.recycle(frame);
    }

    /// Shared view of the live simulation state.
    pub fn game(&self) -> &Game {
        self.session.game()
    }

    /// Mutable access to the live simulation state.
    pub fn game_mut(&mut self) -> &mut Game {
        self.session.game_mut()
    }

    /// Whether a live match (such as an online match) is currently active.
    pub fn in_live_match(&self) -> bool {
        self.session.in_live_match()
    }

    /// Active `gekko_fp` rounding mode tracked by the session.
    pub fn fp_mode(&self) -> melee_sim::gekko_fp::FpMode {
        self.session.fp
    }

    /// Total non-stalled ticks advanced so far.
    pub fn tick_count(&self) -> u64 {
        self.tick
    }

    /// Monotonic scene generation counter tracked for rollback invariants.
    pub fn scene_gen(&self) -> u64 {
        self.session.scene_gen
    }
}

/// Tick-thread extension hook (`Send` so it can move into `paced::Ticker::beside` with `Session`).
pub trait TickExtension: Send {
    /// Whether this extension uses [`TickContext::restore_snapshot`] / rollback replay.
    ///
    /// Queried once at startup and treated as constant for the lifetime of the process. Defaults
    /// to `false` so menu-only extensions preserve built-in `.slp` replay and `.inputs` session
    /// recording. When `true`, `melee-player` opts the session out of legacy non-rollback
    /// recorders before boot and disables their Settings toggles so downstream can own
    /// rollback-aware recording without timeline corruption.
    fn drives_rollback(&self) -> bool {
        false
    }

    /// Inspects or intercepts a fresh menu button edge while Melee is inside a main-menu list and
    /// ready for input (`game.menu.cooldown == 0`).
    fn on_menu_action(&mut self, _place: MenuPlace, _action: MenuAction) -> MenuIntercept {
        MenuIntercept::Pass
    }

    /// Drives one simulation tick slot: return [`TickOutcome::Run`] for normal stepping,
    /// [`TickOutcome::Handled`] after manual rollback/replay stepping, or [`TickOutcome::Stall`]
    /// to hold the current frame while waiting for a remote peer.
    fn step(&mut self, ctx: &mut TickContext<'_>) -> TickOutcome {
        TickOutcome::Run(ctx.pads())
    }

    /// Called once on player shutdown while a session is still live, immediately before `Session`
    /// is dropped. Extensions owning rollback-aware recording can flush an in-progress `.slp`
    /// replay here.
    fn on_shutdown(&mut self, _ctx: &mut TickContext<'_>) {}
}

/// Main-thread UI and lifecycle extension hook implemented by downstream players.
///
/// `Send` is required so [`crate::run`] can spawn the 512 MiB simulation stack thread on Windows
/// and Linux before entering the event loop.
pub trait Extension: Send {
    /// Called once on startup with the resolved settings directory for the active [`Brand`] and
    /// build channel, before [`Extension::take_tick_extension`], `--settings-shot`, or the first
    /// rendered frame.
    fn init(&mut self, _settings_dir: PathBuf) {}

    /// Optional tick-thread hook taken when the player starts. Return `None` for zero tick-path
    /// overhead (the default).
    fn take_tick_extension(&mut self) -> Option<Box<dyn TickExtension>> {
        None
    }

    /// Whether [`Extension::paint_hud`] should be invoked during frame presentation. Returning
    /// `false` skips allocating or running the extension HUD window and menu-place queries.
    fn wants_hud(&self) -> bool {
        false
    }

    /// Whether the active HUD currently owns GameCube controller navigation (e.g., an overlay
    /// Online Play entry or Online CSS header). When `true` and the Settings panel is closed,
    /// controller navigation drives the HUD egui context and Melee receives neutral pads.
    fn hud_takes_pad(&self) -> bool {
        false
    }

    /// Renders interactive 4K overlay chrome directly over Melee (e.g., Online Play entry, Online
    /// CSS header, connect-code input with typing/paste, ping/rollback readout, quick-chat toasts,
    /// background-queue status pill).
    fn paint_hud(&mut self, _ctx: &egui::Context, _hud: &mut HudContext<'_>) {}

    /// Extra top-level tabs appended to the Settings overlay tab bar.
    fn extra_tabs(&self) -> &[TabSpec] {
        &[]
    }

    /// Renders the body of an extension tab declared in [`Extension::extra_tabs`].
    fn show_tab(&mut self, _ui: &mut egui::Ui, _tab_id: &str, _ctx: &mut PanelContext<'_>) {}

    /// Structural online-clean guardrail: returns `true` while an online match is active so
    /// opening Settings never pauses simulation and session-interrupting actions (restart, change
    /// disc, import/unlock save, launch replay) are vetoed.
    fn online_locked(&self) -> bool {
        false
    }

    /// Online-safe presentation and cosmetic overrides applied to each rendered frame without
    /// altering gameplay or simulation state.
    fn cosmetics(&self) -> CosmeticOverrides {
        CosmeticOverrides::default()
    }
}

/// Default no-op extension used by `melee-hd` itself.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopExtension;

impl Extension for NoopExtension {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reading_brand_before_init_returns_default_without_poisoning_install() {
        // Test the separation logic directly using fresh local OnceLocks matching BRAND/DEFAULT_BRAND.
        let installed: OnceLock<Brand> = OnceLock::new();
        let fallback: OnceLock<Brand> = OnceLock::new();

        let first = installed
            .get()
            .unwrap_or_else(|| fallback.get_or_init(Brand::melee_hd));
        assert_eq!(first.name, "melee-hd");

        let custom = Brand {
            name: "custom-client".to_owned(),
            version: "1.2.3".to_owned(),
            allow_update_check: Some(true),
            default_deflicker: false,
            ..Brand::melee_hd()
        };
        assert!(installed.set(custom.clone()).is_ok());
        let after = installed
            .get()
            .unwrap_or_else(|| fallback.get_or_init(Brand::melee_hd));
        assert_eq!(after, &custom);
    }

    #[test]
    fn brand_defaults_match_melee_hd() {
        let b = Brand::melee_hd();
        assert_eq!(b.name, "melee-hd");
        assert_eq!(b.version, env!("CARGO_PKG_VERSION"));
        assert_eq!(b.allow_update_check, None);
        assert!(b.default_deflicker);
    }

    /// End-to-end runtime proof of the rollback and tick-extension seam (`Snapshot`,
    /// `restore_snapshot`, `step_replay_silent`, `step_replay_present`, `TickOutcome::Run/Handled/
    /// Stall`, `--holds` delay advancement, `StateEq`, zero historical PCM, cross-session /
    /// cross-scene-gen / pending-exit / legacy-recorder refusal). Skips when `SSBM_DISC` is unset.
    #[test]
    fn rollback_seam_round_trip_matches_straight_run_and_enforces_invariants() {
        crate::on_game_stack(|| {
            use melee_sim::game::record::{Recorder, Setup};
            use melee_sim::game::roster;
            use melee_sim::game::vs_match::{Player, Settings};
            use melee_sim::state_eq::StateEq;

            let Some(disc) = crate::predict_tests::disc() else {
                return;
            };
            melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Hardware);
            let mk_player = |key: &str, port: u8| Player {
                character: roster::character(key).expect("ported").vs_kind(),
                costume: 0,
                port,
                kind: 0,
                cpu_level: 0,
                team: port,
            };
            let players = [mk_player("fox", 0), mk_player("marth", 1)];
            let stage = roster::stage("fd").expect("ported").vs_kind();
            let settings = Settings::vs(stage, &players, 4, 8);
            let mut straight =
                Session::begin(&disc, &settings, None, false).expect("straight match");
            let mut rolled = Session::begin(&disc, &settings, None, false).expect("rolled match");

            let neutral = [PadStatus::default(); 4];
            let mut true_seq = Vec::new();
            let mut wrong_seq = Vec::new();
            for i in 0..5u16 {
                let mut t = neutral;
                t[0].stick_x = 80;
                t[1].stick_x = -80;
                if i == 2 {
                    t[0].button = 0x0100;
                }
                true_seq.push(t);
                let mut w = neutral;
                w[0].stick_x = -80;
                w[0].button = 0x0400;
                w[1].button = 0x0200;
                wrong_seq.push(w);
            }

            // Warm up past countdown so both fighters are active on FD.
            for _ in 0..120 {
                let _ = straight.tick(neutral);
                let _ = rolled.tick(neutral);
            }
            assert!(
                rolled.game().state_diff(straight.game()).is_none(),
                "warmup diverged before rollback test"
            );

            // Verify `--holds` still advances `Delay` on advancing ticks and `Stall` leaves it untouched.
            let mut delay = melee_input::Delay::new(2);
            let p_a = [PadStatus {
                button: 1,
                ..PadStatus::default()
            }; 4];
            let p_b = [PadStatus {
                button: 2,
                ..PadStatus::default()
            }; 4];
            let p_c = [PadStatus {
                button: 3,
                ..PadStatus::default()
            }; 4];
            let mut no_ext: Option<Box<dyn TickExtension>> = None;
            let _ = crate::step_with_ext(
                &mut straight,
                &mut no_ext,
                &mut delay,
                p_a,
                Some(neutral),
                false,
                0,
            );
            let _ = crate::step_with_ext(
                &mut straight,
                &mut no_ext,
                &mut delay,
                p_b,
                Some(neutral),
                false,
                1,
            );
            assert_eq!(delay.next(), Some(p_a));
            let _ = rolled.tick(neutral);
            let _ = rolled.tick(neutral);

            struct StallingExt;
            impl TickExtension for StallingExt {
                fn step(&mut self, _ctx: &mut TickContext<'_>) -> TickOutcome {
                    TickOutcome::Stall
                }
            }
            let mut stall_ext: Option<Box<dyn TickExtension>> = Some(Box::new(StallingExt));
            let (stalled_frame, _, _, _) =
                crate::step_with_ext(&mut rolled, &mut stall_ext, &mut delay, p_c, None, false, 2);
            assert!(stalled_frame.is_none());
            assert_eq!(delay.next(), Some(p_a), "Stall must not advance Delay");

            // Capture snapshot (and exercise in-place reuse via `save_snapshot_into`).
            let mut snap = Snapshot::capture(&rolled);
            snap.capture_into(&rolled);

            // Mispredict 4 ticks on `rolled`, then roll back on tick 5 via `TickOutcome::Handled`.
            for &wrong in &wrong_seq[..4] {
                let _ = rolled.tick(wrong);
            }
            assert!(
                rolled.game().state_diff(straight.game()).is_some(),
                "mispredicted ticks must diverge from straight baseline"
            );

            let silent_ok = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
            struct RollbackExt {
                snap: Snapshot,
                true_seq: Vec<[PadStatus; 4]>,
                silent_ok: std::sync::Arc<std::sync::atomic::AtomicBool>,
            }
            impl TickExtension for RollbackExt {
                fn step(&mut self, ctx: &mut TickContext<'_>) -> TickOutcome {
                    ctx.restore_snapshot(&self.snap)
                        .expect("same-session same-scene restore");
                    let before_samples = ctx
                        .session
                        .sound
                        .as_ref()
                        .map(|s| s.samples().to_vec())
                        .unwrap_or_default();
                    for &pads in &self.true_seq[..4] {
                        ctx.step_replay_silent(pads)
                            .expect("silent catch-up tick within scene");
                        let after_samples = ctx
                            .session
                            .sound
                            .as_ref()
                            .map(|s| s.samples().to_vec())
                            .unwrap_or_default();
                        if after_samples != before_samples {
                            self.silent_ok
                                .store(false, std::sync::atomic::Ordering::Relaxed);
                        }
                    }
                    let frame = ctx
                        .step_replay_present(self.true_seq[4])
                        .expect("present rollback tick without legacy recorder");
                    TickOutcome::Handled(frame)
                }
            }

            let mut rb_ext: Option<Box<dyn TickExtension>> = Some(Box::new(RollbackExt {
                snap,
                true_seq: true_seq.clone(),
                silent_ok: std::sync::Arc::clone(&silent_ok),
            }));

            let (handled_frame, _, rolled_back, _) = crate::step_with_ext(
                &mut rolled,
                &mut rb_ext,
                &mut delay,
                neutral,
                None,
                false,
                125,
            );
            assert!(handled_frame.is_some());
            assert!(rolled_back);
            assert!(
                silent_ok.load(std::sync::atomic::Ordering::Relaxed),
                "step_replay_silent must not emit PCM samples"
            );

            // Play the exact same 5 true ticks on `straight`.
            for &pads in &true_seq {
                let _ = straight.tick(pads);
            }
            if let Some(diff) = rolled.game().state_diff(straight.game()) {
                panic!("rolled-back match diverged from straight run at game{diff}");
            }

            // Invariant 1: snapshot from `rolled` cannot restore into another session (`straight`).
            let rolled_snap = Snapshot::capture(&rolled);
            assert_eq!(
                rolled_snap.restore(&mut straight),
                Err(SnapshotError::SessionKindMismatch)
            );

            // Invariant 2: pending scene exit (`scene.ending != 0`) refuses both
            // `step_replay_silent` and `step_replay_present`, and committing a tick that consumes
            // a pending scene exit advances `scene_gen` even when `Phase` stays identical,
            // refusing stale snapshots taken before the exit.
            let before_exit_phase = rolled.game().machine.phase;
            let before_exit_gen = rolled.scene_gen;
            rolled.game_mut().scene.ending = 1;
            {
                let mut ctx = TickContext::new(&mut rolled, neutral, neutral, false, 126);
                assert!(matches!(
                    ctx.step_replay_silent(neutral),
                    Err(SnapshotError::SceneBoundaryCrossed)
                ));
                assert!(matches!(
                    ctx.step_replay_present(neutral),
                    Err(SnapshotError::SceneBoundaryCrossed)
                ));
            }
            // Committing a tick while `scene.ending != 0` bumps `scene_gen` automatically even
            // though `Phase` did not change (matching same-phase scene restarts like L+R+Start).
            let _ = rolled.tick(neutral);
            assert_eq!(rolled.game().machine.phase, before_exit_phase);
            assert_eq!(rolled.scene_gen, before_exit_gen + 1);
            assert_eq!(
                rolled_snap.restore(&mut rolled),
                Err(SnapshotError::SceneBoundaryCrossed)
            );

            // Invariant 3: attaching a legacy non-rollback recorder refuses restore, silent
            // replay, and present replay alike.
            rolled.game_mut().recorder = Some(Box::new(Recorder::new(Setup::slippi())));
            assert_eq!(
                rolled_snap.restore(&mut rolled),
                Err(SnapshotError::LegacyRecorderActive)
            );
            {
                let mut ctx = TickContext::new(&mut rolled, neutral, neutral, false, 127);
                assert!(matches!(
                    ctx.step_replay_silent(neutral),
                    Err(SnapshotError::LegacyRecorderActive)
                ));
                assert!(matches!(
                    ctx.step_replay_present(neutral),
                    Err(SnapshotError::LegacyRecorderActive)
                ));
            }
            rolled.game_mut().recorder = None;
        });
    }

    /// Verifies `TickContext::start_online_match`, rollback-aware `.slp` recording
    /// (`Recorder::new_rollback`, `rollback_to`, `set_latest_finalized`),
    /// and `exit_online_match` round-trip cleanly on a real console
    /// session. Skips when `SSBM_DISC` is unset.
    #[test]
    fn online_match_launch_rollback_recorder_and_exit_round_trip() {
        crate::on_game_stack(|| {
            use melee_sim::game::roster;

            let Some(disc) = crate::predict_tests::disc() else {
                return;
            };
            let args = crate::parse_args_from(
                [
                    "--power-on",
                    "--mute",
                    "--no-session-record",
                    "--no-record",
                    "--ruleset",
                    "slippi",
                ]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            )
            .expect("args");
            let mut session = Session::open_with_disc(&args, Some(disc)).expect("console boot");
            let neutral = [PadStatus::default(); 4];
            let _ = session.tick(neutral);
            assert!(!session.in_live_match());

            let cfg = OnlineMatchConfig {
                stage: roster::stage("fd").expect("fd").vs_kind(),
                players: vec![
                    OnlinePlayer {
                        port: 0,
                        character: roster::character("fox").expect("fox").vs_kind(),
                        costume: 0,
                        kind: 0,
                        cpu_level: 0,
                        team: 0,
                        nametag: [0; 8],
                        display_name: "Fox".to_owned(),
                        connect_code: "FOX#001".to_owned(),
                        slippi_uid: String::new(),
                    },
                    OnlinePlayer {
                        port: 1,
                        character: roster::character("marth").expect("marth").vs_kind(),
                        costume: 0,
                        kind: 0,
                        cpu_level: 0,
                        team: 1,
                        nametag: [0; 8],
                        display_name: "Marth".to_owned(),
                        connect_code: "MRT#002".to_owned(),
                        slippi_uid: String::new(),
                    },
                ],
                stocks: 4,
                minutes: 8,
                teams: false,
                pause_allowed: false,
                rng_seed: 0xCAFE_BABE,
                frozen_ps: true,
                match_id: "mode.direct-test-1".to_owned(),
                game_number: 1,
                tiebreak_number: 0,
                record_slp: true,
            };

            {
                let mut ctx = TickContext::new(&mut session, neutral, neutral, false, 1);
                ctx.start_online_match(&cfg).expect("start online match");
                assert!(ctx.in_live_match());
                assert!(
                    ctx.game()
                        .recorder
                        .as_deref()
                        .is_some_and(|r| r.is_rollback_aware())
                );
            }

            // Step two ticks into the match, capture a snapshot, mispredict 2 ticks, then roll
            // back and replay with the rollback-aware recorder still attached.
            let _ = session.tick(neutral);
            let _ = session.tick(neutral);
            let snap_frame = session
                .game()
                .recorder
                .as_deref()
                .expect("recorder")
                .frame();
            let snap = Snapshot::capture(&session);

            let mut wrong = neutral;
            wrong[0].stick_x = 80;
            let _ = session.tick(wrong);
            let _ = session.tick(wrong);

            {
                let mut ctx = TickContext::new(&mut session, neutral, neutral, false, 6);
                ctx.restore_snapshot(&snap)
                    .expect("rollback-aware recorder allows restore");
                let rec = ctx
                    .game_mut()
                    .recorder
                    .as_deref_mut()
                    .expect("rollback-aware recorder preserved across restore_snapshot");
                assert!(
                    rec.rollback_to(snap_frame + 1, false),
                    "checkpoint for snap_frame + 1 must exist"
                );
                assert!(
                    !rec.rollback_to(snap_frame + 99, false),
                    "missing checkpoint must return false"
                );
                rec.set_latest_finalized(Some(snap_frame + 2));
                let _ = ctx
                    .step_replay_silent(neutral)
                    .expect("silent replay with rollback-aware recorder");
                let _ = ctx
                    .step_replay_present(neutral)
                    .expect("present replay with rollback-aware recorder");
                // Pending natural match end (`scene.ending != 0`, e.g. 4-stock KO / GAME!) must
                // fail safe with `SceneBoundaryCrossed` instead of stepping into offline
                // `hand_back()`, leaving the live match and rollback recorder intact for exit.
                ctx.game_mut().scene.ending = 1;
                assert!(matches!(
                    ctx.step_replay_present(neutral),
                    Err(SnapshotError::SceneBoundaryCrossed)
                ));
                assert!(ctx.in_live_match());
                assert!(ctx.game().recorder.is_some());
                assert!(ctx.exit_online_match());
                assert!(!ctx.in_live_match());
            }
        });
    }

    #[test]
    fn online_match_forces_slippi_fp_and_restores_on_exit() {
        crate::on_game_stack(|| {
            use melee_sim::game::roster;
            use melee_sim::game::ruleset::Ruleset;
            use melee_sim::gekko_fp::FpMode;

            let Some(disc_path) = std::env::var_os("SSBM_DISC").map(PathBuf::from) else {
                return;
            };
            let mut headless =
                HeadlessConsoleSession::boot(&disc_path, Ruleset::Vanilla).expect("vanilla boot");
            let neutral = [PadStatus::default(); 4];

            struct OnlineHarnessExt {
                cfg: OnlineMatchConfig,
                step_idx: u32,
                saw_stall: bool,
                checked_pause: bool,
            }
            impl TickExtension for OnlineHarnessExt {
                fn drives_rollback(&self) -> bool {
                    true
                }
                fn step(&mut self, ctx: &mut TickContext<'_>) -> TickOutcome {
                    self.step_idx += 1;
                    match self.step_idx {
                        1 => TickOutcome::Run(ctx.pads()),
                        2 => {
                            ctx.start_online_match(&self.cfg)
                                .expect("start online match from vanilla");
                            assert_eq!(melee_sim::gekko_fp::fp_mode(), FpMode::Slippi);
                            assert!(!ctx.game().vs.start.disable_pausing);
                            self.checked_pause = true;
                            TickOutcome::Run(ctx.pads())
                        }
                        3 => {
                            self.saw_stall = true;
                            TickOutcome::Stall
                        }
                        4 => {
                            let frame = ctx.step_replay_present(ctx.pads()).expect("present step");
                            TickOutcome::Handled(frame)
                        }
                        5 => {
                            assert!(ctx.exit_online_match());
                            assert_eq!(melee_sim::gekko_fp::fp_mode(), FpMode::Hardware);
                            // A second call after the match has already ended still keeps FP synced.
                            assert!(!ctx.exit_online_match());
                            assert_eq!(melee_sim::gekko_fp::fp_mode(), FpMode::Hardware);
                            TickOutcome::Run(ctx.pads())
                        }
                        _ => TickOutcome::Run(ctx.pads()),
                    }
                }
            }

            let cfg = OnlineMatchConfig {
                stage: roster::stage("fd").expect("fd").vs_kind(),
                players: vec![
                    OnlinePlayer {
                        port: 0,
                        character: roster::character("fox").expect("fox").vs_kind(),
                        costume: 0,
                        kind: 0,
                        cpu_level: 0,
                        team: 0,
                        nametag: [0; 8],
                        display_name: "Fox".to_owned(),
                        connect_code: "FOX#001".to_owned(),
                        slippi_uid: String::new(),
                    },
                    OnlinePlayer {
                        port: 1,
                        character: roster::character("marth").expect("marth").vs_kind(),
                        costume: 0,
                        kind: 0,
                        cpu_level: 0,
                        team: 1,
                        nametag: [0; 8],
                        display_name: "Marth".to_owned(),
                        connect_code: "MRT#002".to_owned(),
                        slippi_uid: String::new(),
                    },
                ],
                stocks: 4,
                minutes: 8,
                teams: false,
                pause_allowed: true,
                rng_seed: 0xDEAD_BEEF,
                frozen_ps: true,
                match_id: "mode.direct-fp-test".to_owned(),
                game_number: 1,
                tiebreak_number: 0,
                record_slp: false,
            };

            let mut ext = OnlineHarnessExt {
                cfg,
                step_idx: 0,
                saw_stall: false,
                checked_pause: false,
            };

            // Step 1: offline vanilla tick runs in Hardware FP.
            let s1 = headless.step_with(&mut ext, neutral, false);
            assert!(s1.frame.is_some());
            headless.recycle(s1.frame.unwrap());
            assert_eq!(headless.fp_mode(), FpMode::Hardware);
            assert_eq!(headless.tick_count(), 1);

            // Step 2: start_online_match + live tick inside melee-sim must enforce Slippi FP
            // even though the console's offline ruleset is Vanilla.
            let s2 = headless.step_with(&mut ext, neutral, false);
            assert!(s2.frame.is_some());
            headless.recycle(s2.frame.unwrap());
            assert!(headless.in_live_match());
            assert_eq!(headless.fp_mode(), FpMode::Slippi);
            assert_eq!(headless.tick_count(), 2);
            if let Run::Console(s) = &headless.session.run {
                assert_eq!(s.active_fp_mode(), FpMode::Slippi);
                let _g = s.fp_guard();
                assert_eq!(melee_sim::gekko_fp::fp_mode(), FpMode::Slippi);
            } else {
                panic!("expected console session");
            }

            // Step 3: Stall does not advance tick_count.
            let s3 = headless.step_with(&mut ext, neutral, false);
            assert!(s3.frame.is_none());
            assert!(ext.saw_stall);
            assert_eq!(headless.tick_count(), 2);

            // Step 4: Handled rollback-present step runs in Slippi FP.
            let s4 = headless.step_with(&mut ext, neutral, false);
            assert!(s4.frame.is_some());
            headless.recycle(s4.frame.unwrap());
            assert_eq!(headless.fp_mode(), FpMode::Slippi);
            assert_eq!(headless.tick_count(), 3);

            // Step 5: exit_online_match restores Hardware FP.
            let s5 = headless.step_with(&mut ext, neutral, false);
            assert!(s5.frame.is_some());
            headless.recycle(s5.frame.unwrap());
            assert!(ext.checked_pause);
            assert!(!headless.in_live_match());
            assert_eq!(headless.fp_mode(), FpMode::Hardware);
            assert_eq!(melee_sim::gekko_fp::fp_mode(), FpMode::Hardware);
            assert_eq!(headless.tick_count(), 4);
        });
    }

    #[test]
    fn online_match_produces_audio_pcm_and_respects_predicted_pads() {
        crate::on_game_stack(|| {
            use melee_sim::game::roster;
            use melee_sim::game::ruleset::Ruleset;
            use melee_sim::gekko_fp::FpMode;

            let Some(disc_path) = std::env::var_os("SSBM_DISC").map(PathBuf::from) else {
                return;
            };
            let mut headless =
                HeadlessConsoleSession::boot(&disc_path, Ruleset::Vanilla).expect("vanilla boot");
            assert!(headless.session.sound.is_some());
            assert!(headless.game().audio.mix.is_some());

            let cfg = OnlineMatchConfig {
                stage: roster::stage("fd").expect("fd").vs_kind(),
                players: vec![
                    OnlinePlayer {
                        port: 0,
                        character: roster::character("fox").expect("fox").vs_kind(),
                        costume: 0,
                        kind: 0,
                        cpu_level: 0,
                        team: 0,
                        nametag: [0; 8],
                        display_name: "Fox".to_owned(),
                        connect_code: "FOX#001".to_owned(),
                        slippi_uid: String::new(),
                    },
                    OnlinePlayer {
                        port: 1,
                        character: roster::character("marth").expect("marth").vs_kind(),
                        costume: 0,
                        kind: 0,
                        cpu_level: 0,
                        team: 1,
                        nametag: [0; 8],
                        display_name: "Marth".to_owned(),
                        connect_code: "MRT#002".to_owned(),
                        slippi_uid: String::new(),
                    },
                ],
                stocks: 4,
                minutes: 8,
                teams: false,
                pause_allowed: false,
                rng_seed: 0x1357_2468,
                frozen_ps: true,
                match_id: "mode.unranked-audio-test".to_owned(),
                game_number: 1,
                tiebreak_number: 0,
                record_slp: false,
            };

            struct AudioAndPadsExt {
                cfg: OnlineMatchConfig,
                started: bool,
                explicit_predict: bool,
                exit_now: bool,
                shutdown_saw_live_match: bool,
            }
            impl TickExtension for AudioAndPadsExt {
                fn drives_rollback(&self) -> bool {
                    true
                }
                fn step(&mut self, ctx: &mut TickContext<'_>) -> TickOutcome {
                    if self.exit_now {
                        assert!(ctx.exit_online_match());
                        return TickOutcome::Run([PadStatus::default(); 4]);
                    }
                    if !self.started {
                        ctx.start_online_match(&self.cfg)
                            .expect("start online match");
                        self.started = true;
                    }
                    // Simulate physical controller on port 1 mapped to online port 0.
                    let mut online_pads = [PadStatus::default(); 4];
                    online_pads[0].stick_x = -60;
                    if self.explicit_predict {
                        let mut pred = [PadStatus::default(); 4];
                        pred[0].stick_x = 40;
                        ctx.set_predicted_pads(pred);
                    }
                    let frame = ctx
                        .step_replay_present(online_pads)
                        .expect("present online tick");
                    TickOutcome::Handled(frame)
                }
                fn on_shutdown(&mut self, ctx: &mut TickContext<'_>) {
                    self.shutdown_saw_live_match = ctx.in_live_match();
                }
            }

            let mut ext = AudioAndPadsExt {
                cfg,
                started: false,
                explicit_predict: true,
                exit_now: false,
                shutdown_saw_live_match: false,
            };

            // Physical raw input on adapter port 2 (index 1) must never leak into predicted_pads.
            let mut raw = [PadStatus::default(); 4];
            raw[1].stick_x = 80;

            let s0 = headless.step_with(&mut ext, raw, false);
            assert!(s0.frame.is_some());
            assert_eq!(s0.predicted_pads[0].stick_x, 40);
            assert_eq!(s0.predicted_pads[1].stick_x, 0);
            headless.recycle(s0.frame.unwrap());
            assert!(headless.game().audio.mix.is_some());
            assert!(headless.session.online_saved_mixer.is_some());

            // Without set_predicted_pads, Handled falls back to step_replay_present's mapped pads.
            ext.explicit_predict = false;
            let s1 = headless.step_with(&mut ext, raw, false);
            assert!(s1.frame.is_some());
            assert_eq!(s1.predicted_pads[0].stick_x, -60);
            assert_eq!(s1.predicted_pads[1].stick_x, 0);
            headless.recycle(s1.frame.unwrap());

            // Step through match intro ("Ready... GO!" + spawn SFX) and verify non-zero PCM audio.
            let mut nonzero_samples = 0usize;
            for _ in 0..100 {
                let s = headless.step_with(&mut ext, raw, false);
                headless.recycle(s.frame.expect("online frame"));
                let samples = headless.session.sound.as_ref().expect("sound").samples();
                nonzero_samples += samples.iter().filter(|&&[l, r]| l != 0 || r != 0).count();
            }
            assert!(
                nonzero_samples > 0,
                "online match produced zero non-silent PCM samples across 100 ticks"
            );

            // Verify on_shutdown fires with the live match still active (for mid-match .slp flush).
            headless.shutdown(&mut ext);
            assert!(ext.shutdown_saw_live_match);

            // Exit online match and verify menus audio mixer & Hardware FP restore cleanly.
            ext.exit_now = true;
            let s_end = headless.step_with(&mut ext, [PadStatus::default(); 4], false);
            headless.recycle(s_end.frame.expect("menus frame"));
            assert!(!headless.in_live_match());
            assert_eq!(headless.fp_mode(), FpMode::Hardware);
            assert!(headless.session.online_saved_mixer.is_none());
            assert!(headless.game().audio.mix.is_some());
        });
    }

    #[test]
    fn online_match_keeps_1to1_pads_renders_and_rollback_across_2100_ticks() {
        crate::on_game_stack(|| {
            use melee_sim::game::roster;
            use melee_sim::game::ruleset::Ruleset;
            use melee_sim::state_eq::StateEq as _;

            let Some(disc_path) = std::env::var_os("SSBM_DISC").map(PathBuf::from) else {
                return;
            };
            let mut headless =
                HeadlessConsoleSession::boot(&disc_path, Ruleset::Vanilla).expect("vanilla boot");

            let cfg = OnlineMatchConfig {
                stage: roster::stage("fd").expect("fd").vs_kind(),
                players: vec![
                    OnlinePlayer {
                        port: 0,
                        character: roster::character("fox").expect("fox").vs_kind(),
                        costume: 0,
                        kind: 0,
                        cpu_level: 0,
                        team: 0,
                        nametag: [0; 8],
                        display_name: "Fox".to_owned(),
                        connect_code: "FOX#001".to_owned(),
                        slippi_uid: String::new(),
                    },
                    OnlinePlayer {
                        port: 1,
                        character: roster::character("marth").expect("marth").vs_kind(),
                        costume: 0,
                        kind: 0,
                        cpu_level: 0,
                        team: 1,
                        nametag: [0; 8],
                        display_name: "Marth".to_owned(),
                        connect_code: "MRT#002".to_owned(),
                        slippi_uid: String::new(),
                    },
                ],
                stocks: 4,
                minutes: 8,
                teams: false,
                pause_allowed: false,
                rng_seed: 0x2468_ACE0,
                frozen_ps: true,
                match_id: "mode.direct-1to1-test".to_owned(),
                game_number: 1,
                tiebreak_number: 0,
                record_slp: true,
            };

            fn pads_for_tick(t: u32) -> [PadStatus; 4] {
                let mut pads = [PadStatus::default(); 4];
                // Bounded inside Melee's radius-80 circle clamp (`clamp_stick_min = 0`) so
                // `master[p].stick_x`/`stick_y` equal the exact raw inputs on every tick, while
                // oscillating around 0 so neither fighter walks off FD over 2,100 ticks.
                let x = ((t % 61) as i8) - 30;
                let y = (((t / 61) % 31) as i8) - 15;
                pads[0].stick_x = x;
                pads[0].stick_y = y;
                pads[1].stick_x = -x;
                pads[1].stick_y = -y;
                pads
            }

            enum Action {
                Present([PadStatus; 4]),
                RollbackAcrossLap {
                    snap: Box<Snapshot>,
                    snap_frame: i32,
                    true_seq: Vec<[PadStatus; 4]>,
                },
            }

            struct Online1to1Ext {
                cfg: OnlineMatchConfig,
                started: bool,
                action: Option<Action>,
            }
            impl TickExtension for Online1to1Ext {
                fn drives_rollback(&self) -> bool {
                    true
                }
                fn step(&mut self, ctx: &mut TickContext<'_>) -> TickOutcome {
                    if !self.started {
                        ctx.start_online_match(&self.cfg)
                            .expect("start online match");
                        self.started = true;
                    }
                    match self.action.take().expect("action queued") {
                        Action::Present(pads) => {
                            let frame = ctx.step_replay_present(pads).expect("present online tick");
                            TickOutcome::Handled(frame)
                        }
                        Action::RollbackAcrossLap {
                            snap,
                            snap_frame,
                            true_seq,
                        } => {
                            ctx.restore_snapshot(&snap)
                                .expect("restore before mispredict");
                            assert!(
                                ctx.game_mut()
                                    .recorder
                                    .as_deref_mut()
                                    .expect("rollback recorder")
                                    .rollback_to(snap_frame + 1, false)
                            );
                            let mut wrong = [PadStatus::default(); 4];
                            wrong[0].stick_x = 70;
                            wrong[1].stick_x = -70;
                            for _ in 0..6 {
                                ctx.step_replay_silent(wrong).expect("mispredict tick");
                            }

                            ctx.restore_snapshot(&snap)
                                .expect("restore for true replay");
                            assert!(
                                ctx.game_mut()
                                    .recorder
                                    .as_deref_mut()
                                    .expect("rollback recorder")
                                    .rollback_to(snap_frame + 1, false)
                            );
                            for &pads in &true_seq[..true_seq.len() - 1] {
                                ctx.step_replay_silent(pads).expect("silent replay tick");
                            }
                            let frame = ctx
                                .step_replay_present(*true_seq.last().expect("last true pad"))
                                .expect("present replay tick");
                            TickOutcome::Handled(frame)
                        }
                    }
                }
            }

            let mut ext = Online1to1Ext {
                cfg,
                started: false,
                action: None,
            };

            let neutral = [PadStatus::default(); 4];
            let mut nonzero_pcm_around_1941 = 0usize;
            let mut snap_1938: Option<(Snapshot, i32)> = None;

            for t in 0..2100u32 {
                if t == 1938 {
                    let rec_frame = headless
                        .game()
                        .recorder
                        .as_deref()
                        .expect("recorder")
                        .frame();
                    snap_1938 = Some((Snapshot::capture(&headless.session), rec_frame));
                }

                let expected = pads_for_tick(t);
                ext.action = Some(Action::Present(expected));
                let step = headless.step_with(&mut ext, neutral, false);
                let frame = step.frame.expect("online frame");
                assert!(
                    !frame.draws.is_empty(),
                    "online tick {t} skipped render (empty draws)"
                );
                headless.recycle(frame);

                assert!(
                    headless.in_live_match(),
                    "online match ended unexpectedly at tick {t}"
                );
                let game = headless.game();
                assert_eq!(
                    game.pads.lib.qcount, 0,
                    "tick {t} left stale queued polls in pad queue"
                );
                assert_eq!(
                    game.pads.rumble_ahead, 0,
                    "tick {t} advanced rumble_ahead out of 1:1 sync"
                );
                for (port, exp) in expected.iter().enumerate().take(2) {
                    assert_eq!(
                        game.pads.master[port].stick_x, exp.stick_x,
                        "tick {t} port {port} stick_x mismatch (stale/duplicate pad?)"
                    );
                    assert_eq!(
                        game.pads.master[port].stick_y, exp.stick_y,
                        "tick {t} port {port} stick_y mismatch (stale/duplicate pad?)"
                    );
                }
                let clock = game.audio.clock.as_ref().expect("online audio clock");
                assert!(clock.online_1to1);
                assert_eq!(clock.ticks_left, 0, "tick {t} left ticks_left != 0");
                assert_eq!(clock.pads, 0, "tick {t} left clock.pads != 0");

                if (1920..1970).contains(&t) {
                    let samples = headless.session.sound.as_ref().expect("sound").samples();
                    nonzero_pcm_around_1941 +=
                        samples.iter().filter(|&&[l, r]| l != 0 || r != 0).count();
                }

                if t == 1945 {
                    let ref_snap_1946 = Snapshot::capture(&headless.session);
                    let (snap, snap_frame) = snap_1938.take().expect("snap_1938");
                    let true_seq: Vec<_> = (1938..=1945).map(pads_for_tick).collect();
                    ext.action = Some(Action::RollbackAcrossLap {
                        snap: Box::new(snap),
                        snap_frame,
                        true_seq,
                    });
                    let rb_step = headless.step_with(&mut ext, neutral, false);
                    let rb_frame = rb_step.frame.expect("rollback present frame");
                    assert!(
                        !rb_frame.draws.is_empty(),
                        "rollback present tick at 1945 skipped render"
                    );
                    headless.recycle(rb_frame);

                    let after_rb_snap = Snapshot::capture(&headless.session);
                    let (Run::Console(ref_s), Run::Console(rb_s)) =
                        (&ref_snap_1946.run, &after_rb_snap.run)
                    else {
                        panic!("expected console sessions");
                    };
                    if let Some(diff) = rb_s.game.state_diff(&ref_s.game) {
                        panic!("rollback across frame ~1941 boundary diverged at game{diff}");
                    }
                }
            }

            assert!(
                nonzero_pcm_around_1941 > 0,
                "online match produced zero non-silent PCM across ticks 1920..1970"
            );
        });
    }

    #[test]
    fn copy_cstr_truncates_on_utf8_char_boundary() {
        let s = "あいうえお"; // 5 * 3 = 15 bytes
        let out: [u8; 8] = copy_cstr(s);
        assert_eq!(out[7], 0);
        let nul = out.iter().position(|&b| b == 0).unwrap_or(out.len());
        assert_eq!(std::str::from_utf8(&out[..nul]).unwrap(), "あい");
    }
}
