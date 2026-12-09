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
use melee_sim::game::gm::machine::Phase;
use melee_sim::game::state::Game;
use melee_sim::game::vs_match::Frame;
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
    ) -> Self {
        Self {
            game,
            menu_place,
            hovered_selection,
            panel_open,
            aspect,
            tick,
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
        let f = self.session.step_rollback_replay(pads, true);
        if SceneKey::of(self.session) != before {
            return Err(SnapshotError::SceneBoundaryCrossed);
        }
        Ok(f)
    }

    /// Runs the final present tick (`T_now`) of a rollback replay without running menu
    /// gates/hooks, committing memory-card updates, tracking scene-boundary transitions, and
    /// emitting smoothly bridged rollback audio. Refuses to step when a legacy non-rollback
    /// recorder is attached (`SnapshotError::LegacyRecorderActive`).
    pub fn step_replay_present(&mut self, pads: [PadStatus; 4]) -> Result<Frame, SnapshotError> {
        if self.session.has_legacy_recorder() {
            return Err(SnapshotError::LegacyRecorderActive);
        }
        Ok(self.session.step_rollback_replay(pads, false))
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
}

/// Main-thread UI and lifecycle extension hook implemented by downstream players.
///
/// `Send` is required so [`crate::run`] can spawn the 512 MiB simulation stack thread on Windows
/// and Linux before entering the event loop.
pub trait Extension: Send {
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

            // Invariant 2: pending scene exit (`scene.ending != 0`) refuses `step_replay_silent`,
            // and committing a tick that consumes a pending scene exit advances `scene_gen` even
            // when `Phase` stays identical, refusing stale snapshots taken before the exit.
            let before_exit_phase = rolled.game().machine.phase;
            let before_exit_gen = rolled.scene_gen;
            rolled.game_mut().scene.ending = 1;
            {
                let mut ctx = TickContext::new(&mut rolled, neutral, neutral, false, 126);
                assert!(matches!(
                    ctx.step_replay_silent(neutral),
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
}
