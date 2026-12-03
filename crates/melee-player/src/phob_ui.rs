//! The PhobGCC workspace for GameCube adapter ports in the Controllers tab: Pass-through vs
//! Software PhobGCC mode (`melee_phob`, running on the adapter's thread), named profiles with
//! atomic persistence, interactive calibration, grouped parameter controls, and live diagnostic
//! views (Stick map with Melee zones, auto-triggered Snapback capture, and Triggers).
//!
//! Profiles are kept in the settings folder's `phob` folder as `NAME.txt`, and each adapter
//! port's mode/profile assignment is kept in `phob/ports.txt`; neither is in `settings.txt`.
//! This file is melee-hd's own (GPL-3.0-or-later): it only calls `melee_phob`.

use std::collections::BTreeMap;
use std::path::PathBuf;

use melee_input::Adapter;
use melee_phob::diag::Sample;
use melee_phob::settings::{
    ANALOG_SCALER, CARDINAL_SNAPPING, SMOOTHING, SNAPBACK, TRIGGER_MODE, TRIGGER_OFFSET,
    WAVESHAPING,
};
use melee_phob::{Profile, Settings, WhichStick};

use crate::front::with_help;
use crate::text::Text;

/// The notches' names, counterclockwise from the right.
const NOTCH_NAMES: [Text; 16] = [
    Text::NotchRight,
    Text::NotchRightUpRight,
    Text::NotchUpRight,
    Text::NotchUpUpRight,
    Text::NotchUp,
    Text::NotchUpUpLeft,
    Text::NotchUpLeft,
    Text::NotchLeftUpLeft,
    Text::NotchLeft,
    Text::NotchLeftDownLeft,
    Text::NotchDownLeft,
    Text::NotchDownDownLeft,
    Text::NotchDown,
    Text::NotchDownDownRight,
    Text::NotchDownRight,
    Text::NotchRightDownRight,
];

/// The trigger modes' names, by 0-based mode (`melee_phob::settings::TRIGGER_MODES`' words).
const TRIGGER_MODE_NAMES: [Text; 9] = [
    Text::PhobTriggerMode1,
    Text::PhobTriggerMode2,
    Text::PhobTriggerMode3,
    Text::PhobTriggerMode4,
    Text::PhobTriggerMode5,
    Text::PhobTriggerMode6,
    Text::PhobTriggerMode7,
    Text::PhobTriggerMode8,
    Text::PhobTriggerMode9,
];

/// First 0-based trigger mode that uses the trigger offset (displayed modes 4–9).
const FIRST_OFFSET_MODE: i32 = 3;

/// The prompt for a calibration step.
pub fn prompt(cal: &melee_phob::Calibration) -> String {
    match cal.notch() {
        None => Text::PhobCentrePrompt.get().to_owned(),
        Some(n) if cal.measuring() && n % 2 == 1 => {
            Text::PhobNotchMaybe.with(&[("notch", &NOTCH_NAMES[n])])
        }
        Some(n) if cal.measuring() => Text::PhobNotch.with(&[("notch", &NOTCH_NAMES[n])]),
        Some(n) => Text::PhobAdjust.with(&[("notch", &NOTCH_NAMES[n])]),
    }
}

/// Which diagnostic view a port shows in the right pane.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum View {
    #[default]
    StickMap,
    Snapback,
    Triggers,
}

/// Which stick the Stick diagnostic view displays.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum DiagStick {
    #[default]
    Control,
    CStick,
}

/// Which axis the Snapback diagnostic view tracks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SnapbackAxis {
    #[default]
    StickX,
    StickY,
    CStickX,
    CStickY,
}

impl SnapbackAxis {
    const ALL: [(SnapbackAxis, Text); 4] = [
        (SnapbackAxis::StickX, Text::PhobAxisStickX),
        (SnapbackAxis::StickY, Text::PhobAxisStickY),
        (SnapbackAxis::CStickX, Text::PhobAxisCStickX),
        (SnapbackAxis::CStickY, Text::PhobAxisCStickY),
    ];

    fn extract(self, s: &Sample) -> (f32, f32) {
        match self {
            SnapbackAxis::StickX => (s.a_unfiltered[0], s.a[0] as f32),
            SnapbackAxis::StickY => (s.a_unfiltered[1], s.a[1] as f32),
            SnapbackAxis::CStickX => (s.c_unfiltered[0], s.c[0] as f32),
            SnapbackAxis::CStickY => (s.c_unfiltered[1], s.c[1] as f32),
        }
    }
}

/// Snapback graph display mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SnapbackMode {
    #[default]
    Capture,
    Live,
}

/// A captured 200 ms rim-to-neutral release trace for snapback analysis.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SnapbackCapture {
    /// Samples in chronological order: `(time_ms_from_window_start, raw, filtered)`.
    pub points: Vec<(f32, f32, f32)>,
    /// Sign of the rim deflection before release (`+1.0` or `-1.0`).
    pub release_dir: f32,
    /// Time offset (ms) in the window where the stick crossed into the neutral zone (`<= 23`).
    pub cross_ms: f32,
    /// Peak opposite-direction overshoot of the unfiltered stick after crossing into neutral.
    pub raw_overshoot: f32,
    /// Peak opposite-direction overshoot of the filtered output after crossing into neutral.
    pub out_overshoot: f32,
}

/// Per-port diagnostic view UI state.
#[derive(Clone, Debug, Default)]
struct DiagViewState {
    view: View,
    stick: DiagStick,
    melee_zones: bool,
    snapback_axis: SnapbackAxis,
    snapback_mode: SnapbackMode,
    freeze: bool,
    last_capture: Option<SnapbackCapture>,
    frozen_live: Vec<Sample>,
}

/// A port's choice: Software PhobGCC on or Pass-through, and its assigned profile.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Port {
    on: bool,
    profile: String,
}

/// Snapshot of an active calibration step for rendering the left and right panes.
struct CalView {
    prompt: String,
    step: i32,
    stick: WhichStick,
    measuring: bool,
    undo_ok: bool,
    notch: Option<usize>,
}

/// Active rename session in the UI.
struct RenameState {
    /// `Some(port)` for an adapter port, `None` for the offline profile editor.
    target: Option<usize>,
    original: String,
    draft: String,
    error: Option<Text>,
}

/// Pending delete confirmation in the UI.
struct DeleteConfirm {
    target: Option<usize>,
    profile: String,
}

/// The PhobGCC workspace state: profiles, per-port assignments, and live diagnostic state.
pub struct PhobPanel {
    folder: PathBuf,
    ports: [Port; 4],
    profiles: BTreeMap<String, Profile>,
    /// The processor's revision each port's profile was last saved at.
    saved: [u64; 4],
    renaming: Option<RenameState>,
    deleting: Option<DeleteConfirm>,
    diag: [DiagViewState; 4],
    /// Selected profile in the offline editor (when no adapter is connected).
    offline_profile: String,
}

impl Default for PhobPanel {
    fn default() -> PhobPanel {
        PhobPanel::load(crate::settings::folder().join("phob"))
    }
}

/// Canonicalizes a profile name into a filesystem-safe stem: letters, digits, spaces, `-`, and `_`
/// are kept, other characters become `_`, and leading/trailing spaces are trimmed.
pub(crate) fn canonical_name(raw: &str) -> String {
    let n: String = raw
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    n.trim().to_owned()
}

/// A profile's name as a file name: [`canonical_name`] followed by `.txt`.
fn file_name(name: &str) -> String {
    format!("{}.txt", canonical_name(name))
}

/// Reads diagnostic samples for `port`.
fn read_diag_samples(adapter: &Adapter, port: usize, phob_on: bool) -> Vec<Sample> {
    if phob_on {
        adapter
            .phob(port, |p| p.diag().samples().copied().collect())
            .unwrap_or_default()
    } else {
        Vec::new()
    }
}

impl PhobPanel {
    /// The profiles and ports kept in `folder`.
    pub fn load(folder: PathBuf) -> PhobPanel {
        let mut profiles = BTreeMap::new();
        if let Ok(dir) = std::fs::read_dir(&folder) {
            for e in dir.flatten() {
                let path = e.path();
                let Some(name) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                if name.eq_ignore_ascii_case("ports")
                    || path
                        .extension()
                        .is_none_or(|x| !x.eq_ignore_ascii_case("txt"))
                {
                    continue;
                }
                if let Ok(text) = std::fs::read_to_string(&path) {
                    profiles.insert(name.to_owned(), Profile::from_text(&text));
                }
            }
        }
        let mut ports: [Port; 4] = Default::default();
        if let Ok(text) = std::fs::read_to_string(folder.join("ports.txt")) {
            for line in text.lines() {
                let Some((key, value)) = line.split_once('=') else {
                    continue;
                };
                let Some(n) = key
                    .trim()
                    .strip_prefix("adapter-port-")
                    .and_then(|n| n.parse::<usize>().ok())
                    .filter(|n| (1..=4).contains(n))
                else {
                    continue;
                };
                let value = value.trim();
                let (on, profile) = match value.split_once(' ') {
                    Some(("on", p)) => (true, p),
                    Some(("off", p)) => (false, p),
                    _ => (false, ""),
                };
                ports[n - 1] = Port {
                    on: on && profiles.contains_key(profile),
                    profile: profile.to_owned(),
                };
            }
        }
        let offline_profile = profiles.keys().next().cloned().unwrap_or_default();
        PhobPanel {
            folder,
            ports,
            profiles,
            saved: [0; 4],
            renaming: None,
            deleting: None,
            diag: Default::default(),
            offline_profile,
        }
    }

    /// Whether Software PhobGCC is enabled on `port` (0..4).
    pub fn is_on(&self, port: usize) -> bool {
        self.ports.get(port).is_some_and(|p| p.on)
    }

    /// The profile name currently assigned to `port` (0..4), if any.
    pub fn profile_name(&self, port: usize) -> &str {
        self.ports.get(port).map_or("", |p| p.profile.as_str())
    }

    /// Turns the processing on in the adapter for the ports it's on for.
    pub fn apply(&self, adapter: Option<&Adapter>) {
        let Some(adapter) = adapter else { return };
        for i in 0..self.ports.len() {
            adapter.set_phob(i, self.profile_on(i).cloned());
        }
    }

    fn profile_on(&self, port: usize) -> Option<&Profile> {
        let p = &self.ports[port];
        p.on.then(|| self.profiles.get(&p.profile)).flatten()
    }

    fn save_ports(&self) {
        let mut text = String::from("# melee-hd: PhobGCC on the adapter's ports\n");
        for (i, p) in self.ports.iter().enumerate() {
            if !p.profile.is_empty() {
                let state = if p.on { "on" } else { "off" };
                text += &format!("adapter-port-{} = {state} {}\n", i + 1, p.profile);
            }
        }
        let _ = self.write("ports.txt", &text);
    }

    fn save_profile(&self, name: &str) -> bool {
        if let Some(p) = self.profiles.get(name) {
            self.write(&file_name(name), &p.to_text())
        } else {
            false
        }
    }

    /// Atomically writes `file` inside `self.folder` via `melee_save::card::write_atomic`.
    fn write(&self, file: &str, text: &str) -> bool {
        match std::fs::create_dir_all(&self.folder)
            .and_then(|()| melee_save::card::write_atomic(self.folder.join(file), text.as_bytes()))
        {
            Ok(()) => true,
            Err(e) => {
                eprintln!(
                    "phob: couldn't keep {file} in {}: {e}",
                    self.folder.display()
                );
                false
            }
        }
    }

    /// Validates and canonicalizes a candidate profile name. Rejects empty names, case-insensitive
    /// `"ports"`, and any name whose `file_name` collides case-insensitively with another profile.
    pub(crate) fn validate_profile_name(
        &self,
        raw: &str,
        excluding: Option<&str>,
    ) -> Result<String, Text> {
        let canon = canonical_name(raw);
        if canon.is_empty() {
            return Err(Text::PhobNameEmpty);
        }
        if canon.eq_ignore_ascii_case("ports") {
            return Err(Text::PhobNameReserved);
        }
        let target_file = file_name(&canon);
        let collides = self.profiles.keys().any(|existing| {
            excluding != Some(existing.as_str())
                && file_name(existing).eq_ignore_ascii_case(&target_file)
        });
        if collides {
            return Err(Text::PhobNameExists);
        }
        Ok(canon)
    }

    /// A new profile's name: "Controller N", the first N whose canonical file name is free.
    fn new_name(&self) -> String {
        (1..)
            .map(|n| canonical_name(&Text::PhobProfileName.with(&[("n", &n)])))
            .find(|n| self.validate_profile_name(n, None).is_ok())
            .unwrap()
    }

    /// Creates a new default profile using the canonicalized name.
    pub(crate) fn create(&mut self, raw_name: String) -> Result<String, Text> {
        let name = self.validate_profile_name(&raw_name, None)?;
        self.profiles.insert(name.clone(), Profile::default());
        self.save_profile(&name);
        if self.offline_profile.is_empty() {
            self.offline_profile = name.clone();
        }
        Ok(name)
    }

    /// Renames `old` to the canonicalized form of `raw_new`, writing the new file before deleting
    /// the old one (skipping delete when old and new filenames match case-insensitively).
    pub(crate) fn rename_profile(&mut self, old: &str, raw_new: &str) -> Result<String, Text> {
        let new = self.validate_profile_name(raw_new, Some(old))?;
        if new == old {
            return Ok(new);
        }
        let Some(profile) = self.profiles.get(old).cloned() else {
            return Err(Text::PhobNameEmpty);
        };
        let old_file = file_name(old);
        let new_file = file_name(&new);
        // Write the new file FIRST before removing the old one.
        if !self.write(&new_file, &profile.to_text()) {
            return Ok(old.to_owned());
        }
        self.profiles.remove(old);
        self.profiles.insert(new.clone(), profile);
        for p in &mut self.ports {
            if p.profile == old {
                p.profile = new.clone();
            }
        }
        if self.offline_profile == old {
            self.offline_profile = new.clone();
        }
        self.save_ports();
        // Skip delete if old and new map to the same case-insensitive filename (Windows/macOS).
        if !old_file.eq_ignore_ascii_case(&new_file) {
            let _ = std::fs::remove_file(self.folder.join(old_file));
        }
        Ok(new)
    }

    /// Deletes `name` when at least one other profile remains, reassigning any ports using it.
    pub(crate) fn delete_profile(&mut self, name: &str, adapter: Option<&Adapter>) -> bool {
        if self.profiles.len() <= 1 || !self.profiles.contains_key(name) {
            return false;
        }
        let Some(fallback) = self.profiles.keys().find(|k| k.as_str() != name).cloned() else {
            return false;
        };
        self.profiles.remove(name);
        let _ = std::fs::remove_file(self.folder.join(file_name(name)));
        for (i, p) in self.ports.iter_mut().enumerate() {
            if p.profile == name {
                p.profile = fallback.clone();
                if p.on
                    && let Some(a) = adapter
                    && let Some(prof) = self.profiles.get(&fallback)
                {
                    a.set_phob(i, Some(prof.clone()));
                }
            }
        }
        if self.offline_profile == name {
            self.offline_profile = fallback;
        }
        self.save_ports();
        true
    }

    /// After a profile changed: every port on with it gets it (the processor's own included).
    fn push(&self, name: &str, adapter: Option<&Adapter>, settings_only: bool) {
        let (Some(adapter), Some(profile)) = (adapter, self.profiles.get(name)) else {
            return;
        };
        for (i, p) in self.ports.iter().enumerate() {
            if p.on && p.profile == name {
                if settings_only {
                    adapter.phob(i, |proc| proc.set_settings(profile.settings));
                } else {
                    adapter.set_phob(i, Some(profile.clone()));
                }
            }
        }
    }

    /// Picks up a calibration the processor finished: the profile is saved and the other ports
    /// using it get it.
    fn take_calibration(&mut self, port: usize, adapter: Option<&Adapter>) {
        let Some(adapter) = adapter else { return };
        let Some((rev, profile)) = adapter.phob(port, |p| (p.revision(), p.profile().clone()))
        else {
            return;
        };
        if rev == self.saved[port] {
            return;
        }
        self.saved[port] = rev;
        let name = self.ports[port].profile.clone();
        if let Some(stored) = self.profiles.get_mut(&name) {
            stored.a = profile.a;
            stored.c = profile.c;
            let stored = stored.clone();
            self.save_profile(&name);
            for (i, p) in self.ports.iter().enumerate() {
                if i != port && p.on && p.profile == name {
                    adapter.set_phob(i, Some(stored.clone()));
                }
            }
        }
    }

    /// Ensures `port` has a valid assigned profile when turning Software PhobGCC on.
    fn ensure_port_profile(&mut self, port: usize) {
        if !self.profiles.contains_key(&self.ports[port].profile) {
            let name = self
                .profiles
                .keys()
                .next()
                .cloned()
                .unwrap_or_else(|| self.new_name());
            if !self.profiles.contains_key(&name) {
                let _ = self.create(name.clone());
            }
            self.ports[port].profile = name;
        }
    }

    /// Sets Software PhobGCC mode on or off for `port` and pushes the change to `adapter`.
    fn set_port_mode(&mut self, port: usize, on: bool, adapter: Option<&Adapter>) {
        if self.ports[port].on == on {
            return;
        }
        if on {
            self.ensure_port_profile(port);
        }
        self.ports[port].on = on;
        self.saved[port] = 0;
        self.save_ports();
        if let Some(a) = adapter {
            a.set_phob(port, self.profile_on(port).cloned());
        }
    }

    /// Offline PhobGCC Profiles editor (shown when no GameCube USB adapter is detected).
    pub fn show_offline(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.strong(Text::PhobOfflineTitle.get());
        ui.separator();

        if self.profiles.is_empty() {
            ui.weak(Text::PhobOfflineEmpty.get());
            ui.add_space(4.0);
            if ui.button(Text::PhobNewProfile.get()).clicked() {
                let name = self.new_name();
                if let Ok(created) = self.create(name) {
                    self.offline_profile = created;
                }
            }
            return;
        }

        if !self.profiles.contains_key(&self.offline_profile) {
            self.offline_profile = self.profiles.keys().next().cloned().unwrap_or_default();
        }

        let mut chosen = self.offline_profile.clone();
        ui.horizontal_wrapped(|ui| {
            ui.label(Text::PhobProfile.get());
            egui::ComboBox::from_id_salt("phob-offline-profile")
                .selected_text(chosen.as_str())
                .width(170.0)
                .show_ui(ui, |ui| {
                    for name in self.profiles.keys() {
                        ui.selectable_value(&mut chosen, name.clone(), name);
                    }
                });
            if ui.button(Text::PhobNewProfile.get()).clicked() {
                let name = self.new_name();
                if let Ok(created) = self.create(name) {
                    chosen = created;
                }
            }
            if ui.button(Text::PhobRename.get()).clicked() {
                self.renaming = Some(RenameState {
                    target: None,
                    original: chosen.clone(),
                    draft: chosen.clone(),
                    error: None,
                });
                self.deleting = None;
            }
            let can_delete = self.profiles.len() > 1;
            if ui
                .add_enabled(can_delete, egui::Button::new(Text::PhobDelete.get()))
                .clicked()
            {
                self.deleting = Some(DeleteConfirm {
                    target: None,
                    profile: chosen.clone(),
                });
                self.renaming = None;
            }
            if let Some(prof) = self.profiles.get(&chosen) {
                calibration_badge(ui, prof.a.is_some(), prof.c.is_some());
            }
        });
        if chosen != self.offline_profile {
            self.offline_profile = chosen;
            self.renaming = None;
            self.deleting = None;
        }

        self.show_rename_or_delete_bar(ui, None, None);

        let name = self.offline_profile.clone();
        ui.add_space(6.0);
        self.show_profile_settings(ui, &name, "offline", None);
    }

    /// Two-pane live PhobGCC workspace for adapter port `port` (0..4).
    pub fn show(&mut self, ui: &mut egui::Ui, port: usize, adapter: Option<&Adapter>) {
        self.take_calibration(port, adapter);

        let on = self.ports[port].on;
        let cal_info = adapter.and_then(|a| {
            a.phob(port, |p| {
                (
                    p.calibration().map(|c| CalView {
                        prompt: prompt(c),
                        step: c.step,
                        stick: c.stick,
                        measuring: c.measuring(),
                        undo_ok: c.undo_ok,
                        notch: c.notch(),
                    }),
                    p.profile().a.is_some(),
                    p.profile().c.is_some(),
                )
            })
        });
        let calibrating = cal_info.as_ref().and_then(|(c, _, _)| c.as_ref());
        let (a_cal, c_cal) = match &cal_info {
            Some((_, a, c)) => (*a, *c),
            None => self
                .profiles
                .get(&self.ports[port].profile)
                .map_or((false, false), |p| (p.a.is_some(), p.c.is_some())),
        };

        // Header row 1: Mode switcher (Pass-through vs Software PhobGCC).
        ui.horizontal_wrapped(|ui| {
            let r_raw = ui.selectable_label(!on, Text::PhobModePassthrough.get());
            if with_help(ui, r_raw, Text::PhobModePassthroughHelp.get()).clicked() {
                self.set_port_mode(port, false, adapter);
            }
            let r_sw = ui.selectable_label(on, Text::PhobModeSoftware.get());
            if with_help(ui, r_sw, Text::PhobOnHelp.get()).clicked() {
                self.set_port_mode(port, true, adapter);
            }
            if let Some(a) = adapter
                && !a.plugged(port)
            {
                ui.add_space(8.0);
                ui.weak(Text::PhobNotPlugged.get());
            }
        });

        let on = self.ports[port].on;
        // Header row 2 (when Software PhobGCC is active): Profile toolbar + Calibrate + badge.
        if on {
            self.ensure_port_profile(port);
            ui.add_space(4.0);
            self.show_profile_toolbar(ui, port, adapter, calibrating.is_some(), a_cal, c_cal);
            self.show_rename_or_delete_bar(ui, Some(port), adapter);
        }

        ui.add_space(8.0);

        // Read diagnostic samples (works in Software PhobGCC now; ready for Pass-through on merge).
        let samples = match adapter {
            Some(a) => read_diag_samples(a, port, on),
            None => Vec::new(),
        };

        // Keep the diagnostic stick synced to whichever stick is actively calibrating.
        if let Some(cal) = calibrating {
            self.diag[port].view = View::StickMap;
            self.diag[port].stick = match cal.stick {
                WhichStick::A => DiagStick::Control,
                WhichStick::C => DiagStick::CStick,
            };
        }

        let target_notch = calibrating.map(|cal| cal.notch);
        let avail_w = ui.available_width();
        let plugged = adapter.is_some_and(|a| a.plugged(port));

        if avail_w >= 640.0 {
            let right_w = 310.0;
            let left_w = (avail_w - right_w - 16.0).max(300.0);
            ui.horizontal_top(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(left_w);
                    ui.set_max_width(left_w);
                    self.show_left_pane(ui, port, adapter, calibrating, a_cal, c_cal);
                });
                ui.add_space(12.0);
                ui.vertical(|ui| {
                    ui.set_width(right_w);
                    ui.set_max_width(right_w);
                    show_right_pane(
                        ui,
                        port,
                        &mut self.diag[port],
                        &samples,
                        target_notch,
                        adapter.is_some(),
                        plugged,
                        on,
                    );
                });
            });
        } else {
            self.show_left_pane(ui, port, adapter, calibrating, a_cal, c_cal);
            ui.add_space(10.0);
            show_right_pane(
                ui,
                port,
                &mut self.diag[port],
                &samples,
                target_notch,
                adapter.is_some(),
                plugged,
                on,
            );
        }

        if adapter.is_some() {
            ui.ctx().request_repaint();
        }
    }

    fn show_profile_toolbar(
        &mut self,
        ui: &mut egui::Ui,
        port: usize,
        adapter: Option<&Adapter>,
        is_calibrating: bool,
        a_cal: bool,
        c_cal: bool,
    ) {
        let mut chosen = self.ports[port].profile.clone();
        ui.horizontal_wrapped(|ui| {
            ui.label(Text::PhobProfile.get());
            egui::ComboBox::from_id_salt(("phob-profile", port))
                .selected_text(chosen.as_str())
                .width(148.0)
                .show_ui(ui, |ui| {
                    for name in self.profiles.keys() {
                        ui.selectable_value(&mut chosen, name.clone(), name);
                    }
                });
            if ui.button(Text::PhobNewProfile.get()).clicked() {
                let name = self.new_name();
                if let Ok(created) = self.create(name) {
                    chosen = created;
                }
            }
            if ui.button(Text::PhobRename.get()).clicked() {
                self.renaming = Some(RenameState {
                    target: Some(port),
                    original: chosen.clone(),
                    draft: chosen.clone(),
                    error: None,
                });
                self.deleting = None;
            }
            let can_delete = self.profiles.len() > 1;
            if ui
                .add_enabled(can_delete, egui::Button::new(Text::PhobDelete.get()))
                .clicked()
            {
                self.deleting = Some(DeleteConfirm {
                    target: Some(port),
                    profile: chosen.clone(),
                });
                self.renaming = None;
            }
            calibration_badge(ui, a_cal, c_cal);
        });
        if chosen != self.ports[port].profile {
            self.ports[port].profile = chosen;
            self.saved[port] = 0;
            self.save_ports();
            if let Some(a) = adapter {
                a.set_phob(port, self.profile_on(port).cloned());
            }
            self.renaming = None;
            self.deleting = None;
        }
        // Calibration trigger buttons.
        if !is_calibrating {
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                for (label, stick) in [
                    (Text::PhobCalibrateA, WhichStick::A),
                    (Text::PhobCalibrateC, WhichStick::C),
                ] {
                    let r = ui.add_enabled(adapter.is_some(), egui::Button::new(label.get()));
                    if r.clicked()
                        && let Some(a) = adapter
                    {
                        a.phob(port, |p| p.calibrate(stick));
                    }
                }
                if !a_cal || !c_cal {
                    ui.weak(egui::RichText::new(Text::PhobUncalibrated.get()).small());
                }
            });
        }
    }

    fn show_rename_or_delete_bar(
        &mut self,
        ui: &mut egui::Ui,
        target: Option<usize>,
        adapter: Option<&Adapter>,
    ) {
        // Rename bar.
        if let Some(r) = &mut self.renaming
            && r.target == target
        {
            let mut commit = false;
            let mut cancel = false;
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let resp = ui.text_edit_singleline(&mut r.draft);
                if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    commit = true;
                }
                if ui.button(Text::PhobOk.get()).clicked() {
                    commit = true;
                }
                if ui.button(Text::PhobCancel.get()).clicked() {
                    cancel = true;
                }
            });
            if let Some(err) = r.error {
                ui.colored_label(ui.visuals().error_fg_color, err.get());
            }
            if cancel {
                self.renaming = None;
            } else if commit {
                let old = r.original.clone();
                let draft = r.draft.clone();
                match self.rename_profile(&old, &draft) {
                    Ok(_) => self.renaming = None,
                    Err(err) => {
                        if let Some(r) = &mut self.renaming {
                            r.error = Some(err);
                        }
                    }
                }
            }
        }

        // Delete confirmation bar.
        if let Some(d) = &self.deleting
            && d.target == target
        {
            let profile = d.profile.clone();
            let mut confirm = false;
            let mut cancel = false;
            ui.add_space(4.0);
            egui::Frame::group(ui.style())
                .stroke(egui::Stroke::new(1.0, ui.visuals().warn_fg_color))
                .inner_margin(egui::Margin::symmetric(8, 6))
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(Text::PhobDeleteConfirm.with(&[("name", &profile)]));
                        if ui.button(Text::PhobDelete.get()).clicked() {
                            confirm = true;
                        }
                        if ui.button(Text::PhobCancel.get()).clicked() {
                            cancel = true;
                        }
                    });
                });
            if confirm {
                self.delete_profile(&profile, adapter);
                self.deleting = None;
            } else if cancel {
                self.deleting = None;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn show_left_pane(
        &mut self,
        ui: &mut egui::Ui,
        port: usize,
        adapter: Option<&Adapter>,
        calibrating: Option<&CalView>,
        a_cal: bool,
        c_cal: bool,
    ) {
        if !self.ports[port].on {
            egui::Frame::group(ui.style())
                .fill(ui.visuals().faint_bg_color)
                .inner_margin(10.0)
                .corner_radius(6.0)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.strong(Text::PhobModePassthrough.get());
                    ui.add_space(4.0);
                    ui.weak(Text::PhobModePassthroughHelp.get());
                });
            return;
        }

        if let Some(cal) = calibrating {
            let stored = match cal.stick {
                WhichStick::A => a_cal,
                WhichStick::C => c_cal,
            };
            let (progress, step_label) = if cal.measuring {
                (
                    (cal.step + 1) as f32 / 32.0,
                    Text::PhobStep.with(&[("n", &(cal.step + 1))]),
                )
            } else {
                (
                    (cal.step - 31) as f32 / 12.0,
                    Text::PhobNotchStep.with(&[("n", &(cal.step - 31))]),
                )
            };
            egui::Frame::group(ui.style())
                .stroke(egui::Stroke::new(1.5, ui.visuals().selection.stroke.color))
                .inner_margin(12.0)
                .corner_radius(6.0)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.add(egui::ProgressBar::new(progress.clamp(0.0, 1.0)).text(step_label));
                    ui.add_space(8.0);
                    ui.label(egui::RichText::new(&cal.prompt).strong());
                    if !cal.measuring {
                        ui.add_space(4.0);
                        ui.label(Text::PhobAdjustHelp.get());
                    }
                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled(cal.undo_ok, egui::Button::new(Text::PhobUndo.get()))
                            .clicked()
                            && let Some(a) = adapter
                        {
                            a.phob(port, |p| p.undo());
                        }
                        if cal.measuring {
                            let r = ui.add_enabled(stored, egui::Button::new(Text::PhobSkip.get()));
                            if with_help(ui, r, Text::PhobSkipHelp.get()).clicked()
                                && let Some(a) = adapter
                            {
                                a.phob(port, |p| p.skip());
                            }
                        }
                        if ui.button(Text::PhobCancel.get()).clicked()
                            && let Some(a) = adapter
                        {
                            a.phob(port, |p| p.cancel_calibration());
                        }
                    });
                    ui.add_space(6.0);
                    ui.weak(egui::RichText::new(Text::PhobCalibratingNote.get()).small());
                });
            return;
        }

        if adapter.is_none() {
            ui.weak(Text::PhobNoAdapter.get());
            ui.add_space(4.0);
        }
        let name = self.ports[port].profile.clone();
        self.show_profile_settings(ui, &name, &format!("port-{port}"), adapter);
    }

    /// Grouped parameter sections with full-width ~160pt sliders and contextual tooltips.
    fn show_profile_settings(
        &mut self,
        ui: &mut egui::Ui,
        name: &str,
        salt: &str,
        adapter: Option<&Adapter>,
    ) {
        let Some(profile) = self.profiles.get_mut(name) else {
            return;
        };
        let before = profile.settings;
        let s = &mut profile.settings;

        // 1. Snapback & Filters.
        egui::CollapsingHeader::new(egui::RichText::new(Text::PhobSectionFilters.get()).strong())
            .id_salt(("phob-filters", salt))
            .default_open(true)
            .show(ui, |ui| {
                ui.spacing_mut().slider_width = 160.0;
                egui::Grid::new(("phob-filters-grid", salt))
                    .num_columns(2)
                    .spacing([12.0, 6.0])
                    .min_col_width(145.0)
                    .show(ui, |ui| {
                        slider_row(
                            ui,
                            Text::PhobSnapbackX.get(),
                            &mut s.x_snapback,
                            SNAPBACK,
                            Text::PhobSnapbackHelp.get(),
                        );
                        slider_row(
                            ui,
                            Text::PhobSnapbackY.get(),
                            &mut s.y_snapback,
                            SNAPBACK,
                            Text::PhobSnapbackHelp.get(),
                        );
                        slider_row(
                            ui,
                            Text::PhobSmoothingX.get(),
                            &mut s.ax_smoothing,
                            SMOOTHING,
                            Text::PhobSmoothingHelp.get(),
                        );
                        slider_row(
                            ui,
                            Text::PhobSmoothingY.get(),
                            &mut s.ay_smoothing,
                            SMOOTHING,
                            Text::PhobSmoothingHelp.get(),
                        );
                        slider_row(
                            ui,
                            Text::PhobWaveshapingX.get(),
                            &mut s.ax_waveshaping,
                            WAVESHAPING,
                            Text::PhobWaveshapingHelp.get(),
                        );
                        slider_row(
                            ui,
                            Text::PhobWaveshapingY.get(),
                            &mut s.ay_waveshaping,
                            WAVESHAPING,
                            Text::PhobWaveshapingHelp.get(),
                        );
                        slider_row(
                            ui,
                            Text::PhobCSmoothingX.get(),
                            &mut s.cx_smoothing,
                            SMOOTHING,
                            Text::PhobSmoothingHelp.get(),
                        );
                        slider_row(
                            ui,
                            Text::PhobCSmoothingY.get(),
                            &mut s.cy_smoothing,
                            SMOOTHING,
                            Text::PhobSmoothingHelp.get(),
                        );
                        slider_row(
                            ui,
                            Text::PhobCWaveshapingX.get(),
                            &mut s.cx_waveshaping,
                            WAVESHAPING,
                            Text::PhobWaveshapingHelp.get(),
                        );
                        slider_row(
                            ui,
                            Text::PhobCWaveshapingY.get(),
                            &mut s.cy_waveshaping,
                            WAVESHAPING,
                            Text::PhobWaveshapingHelp.get(),
                        );
                    });
            });

        // 2. Stick Geometry.
        egui::CollapsingHeader::new(egui::RichText::new(Text::PhobSectionGeometry.get()).strong())
            .id_salt(("phob-geometry", salt))
            .default_open(true)
            .show(ui, |ui| {
                ui.spacing_mut().slider_width = 160.0;
                egui::Grid::new(("phob-geometry-grid", salt))
                    .num_columns(2)
                    .spacing([12.0, 6.0])
                    .min_col_width(145.0)
                    .show(ui, |ui| {
                        slider_row(
                            ui,
                            Text::PhobControlCardinal.get(),
                            &mut s.a_cardinal_snapping,
                            CARDINAL_SNAPPING,
                            Text::PhobCardinalHelp.get(),
                        );
                        slider_row(
                            ui,
                            Text::PhobCCardinal.get(),
                            &mut s.c_cardinal_snapping,
                            CARDINAL_SNAPPING,
                            Text::PhobCardinalHelp.get(),
                        );
                        slider_row(
                            ui,
                            Text::PhobControlScaler.get(),
                            &mut s.a_analog_scaler,
                            ANALOG_SCALER,
                            Text::PhobScalerHelp.get(),
                        );
                        slider_row(
                            ui,
                            Text::PhobCScaler.get(),
                            &mut s.c_analog_scaler,
                            ANALOG_SCALER,
                            Text::PhobScalerHelp.get(),
                        );
                    });
            });

        // 3. Triggers.
        egui::CollapsingHeader::new(egui::RichText::new(Text::PhobSectionTriggers.get()).strong())
            .id_salt(("phob-triggers", salt))
            .default_open(true)
            .show(ui, |ui| {
                ui.spacing_mut().slider_width = 160.0;
                egui::Grid::new(("phob-triggers-grid", salt))
                    .num_columns(2)
                    .spacing([12.0, 6.0])
                    .min_col_width(145.0)
                    .show(ui, |ui| {
                        for (mode, offset, side, mode_label, offset_label) in [
                            (
                                &mut s.l_mode,
                                &mut s.l_offset,
                                "L",
                                Text::PhobLTriggerMode,
                                Text::PhobLTriggerOffset,
                            ),
                            (
                                &mut s.r_mode,
                                &mut s.r_offset,
                                "R",
                                Text::PhobRTriggerMode,
                                Text::PhobRTriggerOffset,
                            ),
                        ] {
                            let lr = ui.label(mode_label.get());
                            with_help(ui, lr, Text::PhobTriggerModeHelp.get());
                            let r = egui::ComboBox::from_id_salt(("phob-mode", salt, side))
                                .selected_text(mode_name(*mode))
                                .width(210.0)
                                .show_ui(ui, |ui| {
                                    for m in TRIGGER_MODE {
                                        ui.selectable_value(mode, m, mode_name(m));
                                    }
                                });
                            with_help(ui, r.response, Text::PhobTriggerModeHelp.get());
                            ui.end_row();

                            let offset_enabled = *mode >= FIRST_OFFSET_MODE;
                            let lr = ui.label(offset_label.get());
                            with_help(ui, lr, Text::PhobTriggerOffsetHelp.get());
                            let r = ui.add_enabled(
                                offset_enabled,
                                egui::Slider::new(offset, TRIGGER_OFFSET).step_by(1.0),
                            );
                            with_help(ui, r, Text::PhobTriggerOffsetHelp.get());
                            ui.end_row();
                        }
                    });
            });

        ui.add_space(6.0);
        if ui.button(Text::ResetToDefault.get()).clicked() {
            *s = Settings::default();
        }

        if profile.settings != before {
            self.save_profile(name);
            self.push(name, adapter, true);
        }
    }
}

fn calibration_badge(ui: &mut egui::Ui, a_cal: bool, c_cal: bool) {
    let (label, color) = if a_cal && c_cal {
        (
            Text::PhobCalibrated.get(),
            egui::Color32::from_rgb(0x40, 0xC8, 0x60),
        )
    } else {
        (
            Text::PhobUncalibratedBadge.get(),
            ui.visuals().warn_fg_color,
        )
    };
    egui::Frame::new()
        .stroke(egui::Stroke::new(1.0, color))
        .corner_radius(10.0)
        .inner_margin(egui::Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(label).small().color(color));
        });
}

fn mode_name(mode: i32) -> String {
    let name = TRIGGER_MODE_NAMES
        .get(mode as usize)
        .map_or("", |t| t.get());
    Text::PhobTriggerMode.with(&[("n", &(mode + 1)), ("mode", &name)])
}

/// One full-width slider row with contextual hover/focus help on both label and slider.
fn slider_row(
    ui: &mut egui::Ui,
    name: &str,
    value: &mut i32,
    range: std::ops::RangeInclusive<i32>,
    help: &str,
) {
    let lr = ui.label(name);
    with_help(ui, lr, help);
    let sr = ui.add(egui::Slider::new(value, range).step_by(1.0));
    with_help(ui, sr, help);
    ui.end_row();
}

/// Right diagnostic pane: segmented Stick / Snapback / Triggers views.
#[allow(clippy::too_many_arguments)]
fn show_right_pane(
    ui: &mut egui::Ui,
    port: usize,
    state: &mut DiagViewState,
    samples: &[Sample],
    target_notch: Option<Option<usize>>,
    has_adapter: bool,
    plugged: bool,
    phob_on: bool,
) {
    egui::Frame::group(ui.style())
        .inner_margin(10.0)
        .corner_radius(6.0)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.selectable_value(&mut state.view, View::StickMap, Text::PhobStickView.get());
                ui.selectable_value(
                    &mut state.view,
                    View::Snapback,
                    Text::PhobSnapbackView.get(),
                );
                ui.selectable_value(
                    &mut state.view,
                    View::Triggers,
                    Text::PhobTriggersView.get(),
                );
            });
            ui.separator();
            match state.view {
                View::StickMap => show_stick_view(
                    ui,
                    state,
                    samples,
                    target_notch,
                    has_adapter,
                    plugged,
                    phob_on,
                ),
                View::Snapback => {
                    show_snapback_view(ui, port, state, samples, has_adapter, plugged, phob_on)
                }
                View::Triggers => {
                    show_triggers_view(ui, samples, has_adapter, plugged, phob_on);
                }
            }
        });
}

/// Melee's stick units: 80 is the rim (1.0).
const RIM: f32 = 80.0;
/// Melee's diagonal gate coordinate (`0.7000 * 80 = 56`).
const DIAG_GATE: f32 = 56.0;
/// Melee's deadzone on each axis, below 0.2875 (23 units).
const DEADZONE: f32 = 23.0;
/// Melee's dash threshold on X (`0.8000 * 80 = 64`).
const DASH_THRESHOLD: f32 = 64.0;
/// Melee's lightshield analog trigger threshold.
const LIGHTSHIELD_THRESHOLD: u8 = 43;
/// Minimum rim deflection to arm snapback release capture (75% of rim).
const SNAPBACK_ARM_THRESHOLD: f32 = 60.0;
/// Pre-trigger context included before neutral crossing (ms).
const SNAPBACK_PRE_MS: f32 = 20.0;
/// Total snapback capture window duration (ms).
const SNAPBACK_WINDOW_MS: f32 = 200.0;
/// One Melee frame duration (ms) for snapback grid lines.
const FRAME_MS: f32 = 1000.0 / 60.0;

/// Extracts the most recent 200 ms rim-to-neutral release capture from `samples` on `axis`.
pub(crate) fn extract_snapback_capture(
    samples: &[Sample],
    axis: SnapbackAxis,
) -> Option<SnapbackCapture> {
    if samples.is_empty() {
        return None;
    }
    let mut times = Vec::with_capacity(samples.len());
    let mut t = 0.0f32;
    for s in samples {
        t += s.step_ms.max(0.0);
        times.push(t);
    }

    let mut armed_dir: Option<f32> = None;
    let mut last_trigger: Option<(usize, f32, f32)> = None;
    for (i, s) in samples.iter().enumerate() {
        let (raw, _) = axis.extract(s);
        if raw.abs() >= SNAPBACK_ARM_THRESHOLD {
            armed_dir = Some(raw.signum());
        } else if let Some(dir) = armed_dir
            && raw * dir <= DEADZONE
        {
            last_trigger = Some((i, times[i], dir));
            armed_dir = None;
        }
    }

    let (trigger_idx, trigger_t, dir) = last_trigger?;
    let win_start = (trigger_t - SNAPBACK_PRE_MS).max(0.0);
    let win_end = win_start + SNAPBACK_WINDOW_MS;

    let mut points = Vec::new();
    let mut raw_overshoot = 0.0f32;
    let mut out_overshoot = 0.0f32;
    for (i, s) in samples.iter().enumerate() {
        let ts = times[i];
        if ts < win_start {
            continue;
        }
        if ts > win_end {
            break;
        }
        let (raw, out) = axis.extract(s);
        points.push((ts - win_start, raw, out));
        if i >= trigger_idx {
            raw_overshoot = raw_overshoot.max((-raw * dir).max(0.0));
            out_overshoot = out_overshoot.max((-out * dir).max(0.0));
        }
    }

    if points.is_empty() {
        return None;
    }

    Some(SnapbackCapture {
        points,
        release_dir: dir,
        cross_ms: trigger_t - win_start,
        raw_overshoot,
        out_overshoot,
    })
}

/// Target stick coordinates (in Melee units) for a calibration notch (`None` = centre).
fn calibration_target(notch: Option<usize>) -> (f32, f32) {
    match notch {
        None => (0.0, 0.0),
        Some(n) => {
            let a = (n % 16) as f32 * std::f32::consts::FRAC_PI_8;
            if n % 4 == 2 {
                (DIAG_GATE * a.cos().signum(), DIAG_GATE * a.sin().signum())
            } else {
                (RIM * a.cos(), RIM * a.sin())
            }
        }
    }
}

/// Draws a dashed circle centered at `c` with radius `radius`.
fn draw_dashed_circle(
    painter: &egui::Painter,
    c: egui::Pos2,
    radius: f32,
    segments: usize,
    stroke: egui::Stroke,
) {
    let step = std::f32::consts::TAU / segments as f32;
    for i in (0..segments).step_by(2) {
        let a0 = i as f32 * step;
        let a1 = (i as f32 + 0.85) * step;
        painter.line_segment(
            [
                egui::pos2(c.x + radius * a0.cos(), c.y - radius * a0.sin()),
                egui::pos2(c.x + radius * a1.cos(), c.y - radius * a1.sin()),
            ],
            stroke,
        );
    }
}

/// The Stick diagnostic view: Control/C toggle, optional Melee zones overlay, octagonal gate,
/// dashed 80 rim, ±23 deadzone, 8 guides, faint raw + bright output dot + fade trail, optional
/// calibration target notch ring, and monospace numeric readout.
fn show_stick_view(
    ui: &mut egui::Ui,
    state: &mut DiagViewState,
    samples: &[Sample],
    target_notch: Option<Option<usize>>,
    has_adapter: bool,
    plugged: bool,
    phob_on: bool,
) {
    ui.horizontal_wrapped(|ui| {
        ui.selectable_value(
            &mut state.stick,
            DiagStick::Control,
            Text::PhobControlStick.get(),
        );
        ui.selectable_value(&mut state.stick, DiagStick::CStick, Text::PhobCStick.get());
        let r = ui.checkbox(&mut state.melee_zones, Text::PhobMeleeZones.get());
        with_help(ui, r, Text::PhobMeleeZonesHelp.get());
    });
    ui.add_space(4.0);

    let size = ui.available_width().clamp(200.0, 276.0);
    let (r, painter) = ui.allocate_painter(egui::vec2(size, size), egui::Sense::hover());
    let rect = r.rect;
    let v = ui.visuals();
    let (bg, line, weak, strong) = (
        v.extreme_bg_color,
        v.widgets.noninteractive.bg_stroke.color,
        v.weak_text_color(),
        v.strong_text_color(),
    );
    painter.rect_filled(rect, 6.0, bg);

    let c = rect.center();
    let scale = size / 2.0 / 105.0;
    let at = |x: f32, y: f32| egui::pos2(c.x + x * scale, c.y - y * scale);

    // Optional Melee gameplay zones overlay.
    if state.melee_zones {
        // Deadzone fill (±23).
        let dz = egui::Rect::from_two_pos(at(-DEADZONE, DEADZONE), at(DEADZONE, -DEADZONE));
        painter.rect_filled(
            dz,
            0.0,
            egui::Color32::from_rgba_unmultiplied(150, 150, 160, 24),
        );
        // Walk bands (23..64) and dash bands (64..80) along X.
        let walk_fill = egui::Color32::from_rgba_unmultiplied(72, 130, 240, 22);
        let dash_fill = egui::Color32::from_rgba_unmultiplied(64, 210, 200, 32);
        for sign in [-1.0f32, 1.0] {
            let w_rect = egui::Rect::from_two_pos(
                at(sign * DEADZONE, 20.0),
                at(sign * DASH_THRESHOLD, -20.0),
            );
            painter.rect_filled(w_rect, 0.0, walk_fill);
            let d_rect =
                egui::Rect::from_two_pos(at(sign * DASH_THRESHOLD, 20.0), at(sign * RIM, -20.0));
            painter.rect_filled(d_rect, 0.0, dash_fill);
        }
        // Shield-drop diagonal bands (around y = -53..-56 near lower diagonals).
        let sd_fill = egui::Color32::from_rgba_unmultiplied(245, 185, 55, 55);
        for sign in [-1.0f32, 1.0] {
            let sd_rect = egui::Rect::from_two_pos(at(sign * 46.0, -51.0), at(sign * 63.0, -61.0));
            painter.rect_filled(sd_rect, 2.0, sd_fill);
        }
        // Up-B / wavedash cardinal-offset angle guides (±17° around cardinals).
        let angle_stroke = egui::Stroke::new(
            0.8,
            egui::Color32::from_rgba_unmultiplied(180, 140, 240, 80),
        );
        for base_deg in [0.0f32, 90.0, 180.0, 270.0] {
            for delta in [-17.0f32, 17.0] {
                let rad = (base_deg + delta).to_radians();
                painter.line_segment(
                    [
                        at(DEADZONE * rad.cos(), DEADZONE * rad.sin()),
                        at(RIM * rad.cos(), RIM * rad.sin()),
                    ],
                    angle_stroke,
                );
            }
        }
    }

    // Dashed 80 Melee rim circle.
    draw_dashed_circle(
        &painter,
        c,
        RIM * scale,
        48,
        egui::Stroke::new(1.0, weak.gamma_multiply(0.75)),
    );

    // Octagonal gate outline.
    let gate_pts = [
        at(RIM, 0.0),
        at(DIAG_GATE, DIAG_GATE),
        at(0.0, RIM),
        at(-DIAG_GATE, DIAG_GATE),
        at(-RIM, 0.0),
        at(-DIAG_GATE, -DIAG_GATE),
        at(0.0, -RIM),
        at(DIAG_GATE, -DIAG_GATE),
    ];
    painter.add(egui::Shape::closed_line(
        gate_pts.to_vec(),
        egui::Stroke::new(1.2, line),
    ));

    // ±23 deadzone square.
    let dz_rect = egui::Rect::from_two_pos(at(-DEADZONE, DEADZONE), at(DEADZONE, -DEADZONE));
    painter.rect_stroke(
        dz_rect,
        0.0,
        egui::Stroke::new(1.0, line),
        egui::StrokeKind::Middle,
    );

    // 8 cardinal and diagonal guides.
    for i in 0..8 {
        let a = i as f32 * std::f32::consts::FRAC_PI_4;
        let outer = if i % 2 == 1 {
            (DIAG_GATE * a.cos().signum(), DIAG_GATE * a.sin().signum())
        } else {
            (RIM * a.cos(), RIM * a.sin())
        };
        painter.line_segment(
            [
                at(DEADZONE * a.cos(), DEADZONE * a.sin()),
                at(outer.0, outer.1),
            ],
            egui::Stroke::new(0.6, weak.gamma_multiply(0.65)),
        );
    }

    // Highlighted green calibration target circle.
    if let Some(notch) = target_notch {
        let (tx, ty) = calibration_target(notch);
        let pos = at(tx, ty);
        let green = egui::Color32::from_rgb(0x40, 0xE0, 0x70);
        painter.circle_filled(pos, 8.5, green.gamma_multiply(0.25));
        painter.circle_stroke(pos, 8.5, egui::Stroke::new(2.2, green));
    }

    // Sample trail (fade from faint to bright).
    let trail_len = 120usize;
    let start = samples.len().saturating_sub(trail_len);
    let slice = &samples[start..];
    let n = slice.len().max(1);
    for (idx, s) in slice.iter().enumerate() {
        let (ox, oy) = match state.stick {
            DiagStick::Control => (s.a[0] as f32, s.a[1] as f32),
            DiagStick::CStick => (s.c[0] as f32, s.c[1] as f32),
        };
        let frac = (idx + 1) as f32 / n as f32;
        let alpha = (frac * frac * 170.0) as u8;
        let dot_col = egui::Color32::from_rgba_unmultiplied(
            strong.r(),
            strong.g(),
            strong.b(),
            alpha.max(20),
        );
        painter.circle_filled(at(ox, oy), 1.6, dot_col);
    }

    // Current raw (faint) and output (bright) dots + monospace readout.
    let (ox_i, oy_i) = if let Some(s) = samples.last() {
        let ((rx, ry), (ox, oy)) = match state.stick {
            DiagStick::Control => ((s.a_unfiltered[0], s.a_unfiltered[1]), (s.a[0], s.a[1])),
            DiagStick::CStick => ((s.c_unfiltered[0], s.c_unfiltered[1]), (s.c[0], s.c[1])),
        };
        // Faint raw dot.
        painter.circle_filled(at(rx, ry), 3.5, weak.gamma_multiply(0.65));
        painter.circle_stroke(at(rx, ry), 3.5, egui::Stroke::new(1.0, weak));
        // Bright output dot.
        painter.circle_filled(at(ox as f32, oy as f32), 4.5, strong);
        (ox, oy)
    } else {
        (0, 0)
    };

    ui.add_space(6.0);
    let mx = ox_i as f32 / RIM;
    let my = oy_i as f32 / RIM;
    let mag = (mx * mx + my * my).sqrt();
    let deg = if ox_i == 0 && oy_i == 0 {
        0.0
    } else {
        let d = (oy_i as f32).atan2(ox_i as f32).to_degrees();
        if d < 0.0 { d + 360.0 } else { d }
    };
    ui.label(
        egui::RichText::new(format!(
            "Output ({ox_i:+3}, {oy_i:+3})   Melee ({mx:+.4}, {my:+.4})"
        ))
        .monospace()
        .small(),
    );
    ui.label(
        egui::RichText::new(format!("Angle {deg:5.1}\u{b0}   Mag {mag:.2}"))
            .monospace()
            .small()
            .weak(),
    );
    if samples.is_empty() {
        empty_diag_status(ui, has_adapter, plugged, phob_on);
    }
}

/// The Snapback diagnostic view: axis selector, Capture (200 ms) vs Live (1 s), Freeze toggle,
/// 1-frame (16.67 ms) grid lines, ±23 / ±64 / ±80 lines, raw vs filtered trace, and peak overshoot.
fn show_snapback_view(
    ui: &mut egui::Ui,
    port: usize,
    state: &mut DiagViewState,
    samples: &[Sample],
    has_adapter: bool,
    plugged: bool,
    phob_on: bool,
) {
    ui.horizontal_wrapped(|ui| {
        let axis_label = SnapbackAxis::ALL
            .iter()
            .find(|(a, _)| *a == state.snapback_axis)
            .map_or("", |(_, t)| t.get());
        let prev_axis = state.snapback_axis;
        egui::ComboBox::from_id_salt(("phob-snap-axis", port))
            .selected_text(axis_label)
            .width(96.0)
            .show_ui(ui, |ui| {
                for (a, t) in SnapbackAxis::ALL {
                    ui.selectable_value(&mut state.snapback_axis, a, t.get());
                }
            });
        if state.snapback_axis != prev_axis {
            state.last_capture = None;
        }
        ui.selectable_value(
            &mut state.snapback_mode,
            SnapbackMode::Capture,
            Text::PhobCaptureMode.get(),
        );
        ui.selectable_value(
            &mut state.snapback_mode,
            SnapbackMode::Live,
            Text::PhobLiveMode.get(),
        );
        let was_frozen = state.freeze;
        ui.toggle_value(&mut state.freeze, Text::PhobFreeze.get());
        if !was_frozen && state.freeze {
            state.frozen_live = samples.to_vec();
        }
    });

    if !state.freeze
        && let Some(cap) = extract_snapback_capture(samples, state.snapback_axis)
    {
        state.last_capture = Some(cap);
    }

    ui.add_space(4.0);
    let w = ui.available_width().max(200.0);
    let h = 190.0;
    let (r, painter) = ui.allocate_painter(egui::vec2(w, h), egui::Sense::hover());
    let rect = r.rect;
    let v = ui.visuals();
    painter.rect_filled(rect, 6.0, v.extreme_bg_color);

    let mid = rect.center().y;
    let y = |u: f32| mid - u.clamp(-105.0, 105.0) / 105.0 * (h / 2.0 - 6.0);
    let grid = egui::Stroke::new(0.8, v.widgets.noninteractive.bg_stroke.color);
    let dash_col = egui::Stroke::new(0.8, egui::Color32::from_rgba_unmultiplied(64, 200, 190, 90));
    let dz_col = egui::Stroke::new(
        0.9,
        egui::Color32::from_rgba_unmultiplied(240, 190, 60, 110),
    );

    // Horizontal threshold lines: ±80 rim, ±64 dash, ±23 deadzone, 0 neutral.
    for (val, stroke) in [
        (-RIM, grid),
        (RIM, grid),
        (-DASH_THRESHOLD, dash_col),
        (DASH_THRESHOLD, dash_col),
        (-DEADZONE, dz_col),
        (DEADZONE, dz_col),
        (0.0, grid),
    ] {
        painter.line_segment(
            [
                egui::pos2(rect.left(), y(val)),
                egui::pos2(rect.right(), y(val)),
            ],
            stroke,
        );
    }

    match state.snapback_mode {
        SnapbackMode::Capture => {
            // Vertical 1-frame (16.67 ms) grid lines across 200 ms.
            let mut f = FRAME_MS;
            while f < SNAPBACK_WINDOW_MS {
                let x = rect.left() + (f / SNAPBACK_WINDOW_MS) * w;
                painter.line_segment(
                    [egui::pos2(x, rect.top()), egui::pos2(x, rect.bottom())],
                    egui::Stroke::new(
                        0.6,
                        v.widgets.noninteractive.bg_stroke.color.gamma_multiply(0.6),
                    ),
                );
                f += FRAME_MS;
            }

            if let Some(cap) = &state.last_capture {
                let mut raw_pts = Vec::with_capacity(cap.points.len());
                let mut out_pts = Vec::with_capacity(cap.points.len());
                for &(t_ms, raw, out) in &cap.points {
                    let x = rect.left() + (t_ms / SNAPBACK_WINDOW_MS).clamp(0.0, 1.0) * w;
                    raw_pts.push(egui::pos2(x, y(raw)));
                    out_pts.push(egui::pos2(x, y(out)));
                }
                painter.add(egui::Shape::line(
                    raw_pts,
                    egui::Stroke::new(1.1, v.weak_text_color()),
                ));
                painter.add(egui::Shape::line(
                    out_pts,
                    egui::Stroke::new(1.8, v.strong_text_color()),
                ));
            } else {
                painter.text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    Text::PhobSnapbackPrompt.get(),
                    egui::FontId::proportional(11.0),
                    v.weak_text_color(),
                );
            }
        }
        SnapbackMode::Live => {
            let active = if state.freeze {
                &state.frozen_live[..]
            } else {
                samples
            };
            let total: f32 = active.iter().map(|s| s.step_ms).sum::<f32>().max(1.0);
            let span = total.min(1000.0);
            let mut t = total;
            let mut sent = Vec::new();
            let mut raw = Vec::new();
            for s in active.iter().rev() {
                if total - t > span {
                    break;
                }
                let x = rect.right() - (total - t) / span * w;
                let (rv, ov) = state.snapback_axis.extract(s);
                sent.push(egui::pos2(x, y(ov)));
                raw.push(egui::pos2(x, y(rv)));
                t -= s.step_ms;
            }
            painter.add(egui::Shape::line(
                raw,
                egui::Stroke::new(1.1, v.weak_text_color()),
            ));
            painter.add(egui::Shape::line(
                sent,
                egui::Stroke::new(1.8, v.strong_text_color()),
            ));
        }
    }

    // Small axis labels on the right edge (±64, ±23).
    for (val, txt) in [(DASH_THRESHOLD, "64"), (DEADZONE, "23")] {
        painter.text(
            egui::pos2(rect.left() + 4.0, y(val) - 2.0),
            egui::Align2::LEFT_BOTTOM,
            txt,
            egui::FontId::monospace(9.0),
            v.weak_text_color(),
        );
    }

    ui.add_space(6.0);
    if let Some(cap) = &state.last_capture {
        let out_i = cap.out_overshoot.round() as i32;
        let raw_i = cap.raw_overshoot.round() as i32;
        let crosses = cap.out_overshoot >= DEADZONE;
        let (status, color) = if crosses {
            (Text::PhobOvershootCrosses.get(), ui.visuals().warn_fg_color)
        } else {
            (
                Text::PhobOvershootClean.get(),
                egui::Color32::from_rgb(0x40, 0xC8, 0x60),
            )
        };
        ui.horizontal_wrapped(|ui| {
            ui.strong(Text::PhobOvershoot.with(&[("out", &out_i), ("raw", &raw_i)]));
            ui.colored_label(color, status);
        });
    } else if samples.is_empty() {
        empty_diag_status(ui, has_adapter, plugged, phob_on);
    }
}

/// Side-by-side L and R vertical trigger bars: faint raw vs bright output analog, `43` lightshield
/// threshold line, numeric `raw → out` values, and an explicit `Click` badge.
fn show_triggers_view(
    ui: &mut egui::Ui,
    samples: &[Sample],
    has_adapter: bool,
    plugged: bool,
    phob_on: bool,
) {
    let s = samples.last().copied().unwrap_or_default();
    let total_w = ui.available_width().max(200.0);
    let col_w = ((total_w - 16.0) / 2.0).max(90.0);
    let bar_h = 170.0;

    ui.horizontal_top(|ui| {
        for (idx, (side, raw, out, digital)) in [
            (Text::PhobL.get(), s.sliders[0], s.triggers[0], s.l),
            (Text::PhobR.get(), s.sliders[1], s.triggers[1], s.r),
        ]
        .into_iter()
        .enumerate()
        {
            if idx == 1 {
                ui.add_space(16.0);
            }
            ui.vertical(|ui| {
                ui.set_width(col_w);
                ui.vertical_centered(|ui| {
                    ui.strong(side);
                    ui.add_space(4.0);
                    let (r, painter) = ui.allocate_painter(
                        egui::vec2(col_w.min(110.0), bar_h),
                        egui::Sense::hover(),
                    );
                    let rect = r.rect;
                    let v = ui.visuals();
                    painter.rect_filled(rect, 4.0, v.extreme_bg_color);

                    let pad = 6.0;
                    let inner = rect.shrink(pad);
                    let ih = inner.height();
                    // Faint raw bar (full inner width).
                    let raw_h = ih * (raw as f32 / 255.0);
                    let raw_rect = egui::Rect::from_min_max(
                        egui::pos2(inner.left(), inner.bottom() - raw_h),
                        inner.right_bottom(),
                    );
                    painter.rect_filled(raw_rect, 2.0, v.widgets.inactive.bg_fill);

                    // Bright output bar (centered narrower bar).
                    let out_h = ih * (out as f32 / 255.0);
                    let out_inset = inner.width() * 0.22;
                    let out_rect = egui::Rect::from_min_max(
                        egui::pos2(inner.left() + out_inset, inner.bottom() - out_h),
                        egui::pos2(inner.right() - out_inset, inner.bottom()),
                    );
                    painter.rect_filled(out_rect, 2.0, v.strong_text_color());

                    // 43 lightshield threshold line.
                    let ls_y = inner.bottom() - ih * (LIGHTSHIELD_THRESHOLD as f32 / 255.0);
                    let ls_color = egui::Color32::from_rgb(0xF0, 0xB8, 0x38);
                    painter.line_segment(
                        [
                            egui::pos2(rect.left() + 2.0, ls_y),
                            egui::pos2(rect.right() - 2.0, ls_y),
                        ],
                        egui::Stroke::new(1.2, ls_color),
                    );
                    painter.text(
                        egui::pos2(rect.right() - 4.0, ls_y - 2.0),
                        egui::Align2::RIGHT_BOTTOM,
                        "43",
                        egui::FontId::monospace(9.5),
                        ls_color,
                    );

                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new(format!("{raw:3} \u{2192} {out:3}"))
                            .monospace()
                            .small(),
                    );
                    ui.add_space(4.0);
                    // Explicit Click badge.
                    let (fill, stroke, text_col) = {
                        let v = ui.visuals();
                        if digital {
                            (
                                v.selection.bg_fill,
                                v.selection.stroke,
                                egui::Color32::WHITE,
                            )
                        } else {
                            (
                                egui::Color32::TRANSPARENT,
                                v.widgets.noninteractive.bg_stroke,
                                v.weak_text_color(),
                            )
                        }
                    };
                    egui::Frame::new()
                        .fill(fill)
                        .stroke(stroke)
                        .corner_radius(10.0)
                        .inner_margin(egui::Margin::symmetric(10, 2))
                        .show(ui, |ui| {
                            ui.label(
                                egui::RichText::new(Text::PhobClick.get())
                                    .small()
                                    .strong()
                                    .color(text_col),
                            );
                        });
                });
            });
        }
    });
    ui.add_space(6.0);
    ui.weak(egui::RichText::new(Text::PhobLightshield.get()).small());
    if samples.is_empty() {
        empty_diag_status(ui, has_adapter, plugged, phob_on);
    }
}

fn empty_diag_status(ui: &mut egui::Ui, has_adapter: bool, plugged: bool, _phob_on: bool) {
    let msg = if !has_adapter {
        Text::PhobNoAdapter.get()
    } else if !plugged {
        Text::PhobNotPlugged.get()
    } else {
        Text::PhobWaitingSamples.get()
    };
    ui.add_space(2.0);
    ui.weak(egui::RichText::new(msg).small());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let f = std::env::temp_dir().join(format!("melee-hd-phob-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&f);
        f
    }

    #[test]
    fn profiles_and_ports_are_kept() {
        let f = folder("keep");
        let mut p = PhobPanel::load(f.clone());
        let name = p.new_name();
        assert_eq!(name, "Controller 1");
        let name = p.create(name).unwrap();
        p.profiles.get_mut(&name).unwrap().settings.l_mode = 3;
        assert!(p.save_profile(&name));
        p.ports[2] = Port {
            on: true,
            profile: name.clone(),
        };
        p.ports[0] = Port {
            on: false,
            profile: name.clone(),
        };
        p.save_ports();
        let back = PhobPanel::load(f.clone());
        assert_eq!(back.ports, p.ports);
        assert_eq!(back.profiles, p.profiles);
        assert_eq!(back.profile_on(2).unwrap().settings.l_mode, 3);
        assert!(back.profile_on(0).is_none());
        let _ = std::fs::remove_dir_all(&f);
    }

    #[test]
    fn a_port_naming_a_missing_profile_is_off() {
        let f = folder("missing");
        std::fs::create_dir_all(&f).unwrap();
        std::fs::write(
            f.join("ports.txt"),
            "adapter-port-1 = on Gone\nadapter-port-9 = on X\n",
        )
        .unwrap();
        let p = PhobPanel::load(f.clone());
        assert!(!p.ports[0].on);
        assert_eq!(p.ports[0].profile, "Gone");
        let _ = std::fs::remove_dir_all(&f);
    }

    #[test]
    fn ports_name_is_rejected_case_insensitively() {
        let f = folder("ports-reject");
        let mut p = PhobPanel::load(f.clone());
        let first = p.create("Main".into()).unwrap();
        for bad in ["ports", "PORTS", "Ports", "  ports  "] {
            assert_eq!(
                p.validate_profile_name(bad, None),
                Err(Text::PhobNameReserved)
            );
            assert_eq!(p.create(bad.into()), Err(Text::PhobNameReserved));
            assert_eq!(p.rename_profile(&first, bad), Err(Text::PhobNameReserved));
        }
        assert_eq!(
            p.validate_profile_name("   ", None),
            Err(Text::PhobNameEmpty)
        );
        let _ = std::fs::remove_dir_all(&f);
    }

    #[test]
    fn punctuated_name_round_trips_and_stays_enabled_after_reload() {
        let f = folder("punctuated");
        let mut p = PhobPanel::load(f.clone());
        let orig = p.create("Controller 1".into()).unwrap();
        p.ports[0] = Port {
            on: true,
            profile: orig.clone(),
        };
        p.profiles.get_mut(&orig).unwrap().settings.x_snapback = 7;
        p.save_profile(&orig);
        p.save_ports();

        let renamed = p.rename_profile(&orig, "Fox's Phob!").unwrap();
        assert_eq!(renamed, "Fox_s Phob_");
        assert_eq!(p.ports[0].profile, "Fox_s Phob_");
        assert!(f.join("Fox_s Phob_.txt").exists());
        assert!(!f.join("Controller 1.txt").exists());

        let reloaded = PhobPanel::load(f.clone());
        assert!(reloaded.ports[0].on, "port stays enabled after reload");
        assert_eq!(reloaded.ports[0].profile, "Fox_s Phob_");
        assert_eq!(reloaded.profile_on(0).unwrap().settings.x_snapback, 7);
        let _ = std::fs::remove_dir_all(&f);
    }

    #[test]
    fn case_insensitive_collision_is_rejected_and_case_only_rename_preserves_file() {
        let f = folder("collision");
        let mut p = PhobPanel::load(f.clone());
        let a = p.create("Alpha".into()).unwrap();
        let b = p.create("Beta".into()).unwrap();
        assert_eq!(p.create("alpha".into()), Err(Text::PhobNameExists));
        assert_eq!(p.rename_profile(&b, "ALPHA"), Err(Text::PhobNameExists));
        // Punctuation collapsing to an existing canonical stem also collides.
        let c = p.create("My_Pad".into()).unwrap();
        assert_eq!(p.rename_profile(&b, "My!Pad"), Err(Text::PhobNameExists));
        assert!(p.profiles.contains_key(&c));

        // Case-only self-rename keeps the file intact on case-insensitive filesystems.
        p.profiles.get_mut(&a).unwrap().settings.y_snapback = 9;
        p.save_profile(&a);
        let renamed = p.rename_profile(&a, "ALPHA").unwrap();
        assert_eq!(renamed, "ALPHA");
        assert!(f.join("ALPHA.txt").exists());
        let back = PhobPanel::load(f.clone());
        assert_eq!(back.profiles.get("ALPHA").unwrap().settings.y_snapback, 9);
        let _ = std::fs::remove_dir_all(&f);
    }

    #[test]
    fn delete_profile_reassigns_ports_and_keeps_last_profile() {
        let f = folder("delete");
        let mut p = PhobPanel::load(f.clone());
        let a = p.create("Alpha".into()).unwrap();
        // Cannot delete the sole remaining profile.
        assert!(!p.delete_profile(&a, None));
        let b = p.create("Beta".into()).unwrap();
        p.ports[1] = Port {
            on: true,
            profile: b.clone(),
        };
        p.save_ports();

        assert!(p.delete_profile(&b, None));
        assert!(!p.profiles.contains_key(&b));
        assert!(!f.join("Beta.txt").exists());
        assert_eq!(p.ports[1].profile, a);
        assert!(p.ports[1].on);

        let back = PhobPanel::load(f.clone());
        assert_eq!(back.ports[1].profile, a);
        assert!(back.ports[1].on);
        let _ = std::fs::remove_dir_all(&f);
    }

    #[test]
    fn snapback_capture_detects_release_and_measures_overshoot() {
        // Hold right at +80 for 30 ms, release across neutral, raw bounces to -35 while filtered
        // stays at -12, then settle back to 0.
        let mut samples = Vec::new();
        for _ in 0..30 {
            samples.push(Sample {
                step_ms: 1.0,
                a: [80, 0],
                a_unfiltered: [82.0, 0.0],
                ..Default::default()
            });
        }
        let curve = [
            (70.0, 68.0),
            (50.0, 48.0),
            (20.0, 18.0),
            (0.0, 2.0),
            (-24.0, -8.0),
            (-35.0, -12.0),
            (-18.0, -6.0),
            (4.0, 1.0),
            (0.0, 0.0),
        ];
        for (raw, out) in curve {
            samples.push(Sample {
                step_ms: 4.0,
                a: [out as i32, 0],
                a_unfiltered: [raw, 0.0],
                ..Default::default()
            });
        }
        let cap = extract_snapback_capture(&samples, SnapbackAxis::StickX)
            .expect("release from +82 across +23 should trigger capture");
        assert_eq!(cap.release_dir, 1.0);
        assert!((cap.raw_overshoot - 35.0).abs() < 0.01);
        assert!((cap.out_overshoot - 12.0).abs() < 0.01);
        assert!(cap.cross_ms >= 15.0 && cap.cross_ms <= 24.0);

        // No rim deflection -> no capture.
        let gentle: Vec<Sample> = (0..40)
            .map(|_| Sample {
                step_ms: 2.0,
                a: [20, 0],
                a_unfiltered: [20.0, 0.0],
                ..Default::default()
            })
            .collect();
        assert!(extract_snapback_capture(&gentle, SnapbackAxis::StickX).is_none());
    }

    #[test]
    fn the_views_draw() {
        let samples: Vec<Sample> = (0..1500)
            .map(|i| {
                let t = i as f32 / 40.0;
                Sample {
                    step_ms: 8.0,
                    a: [(t.cos() * 80.0) as i32, (t.sin() * 80.0) as i32],
                    c: [0, (t.sin() * 60.0) as i32],
                    a_unfiltered: [t.cos() * 95.0, t.sin() * 95.0],
                    c_unfiltered: [0.0, 0.0],
                    sliders: [(i % 256) as u8, 30],
                    triggers: [(i % 200) as u8, 0],
                    l: i % 3 == 0,
                    r: false,
                }
            })
            .collect();
        let ctx = egui::Context::default();
        let mut state = DiagViewState {
            melee_zones: true,
            ..Default::default()
        };
        for empty in [false, true] {
            let s: &[Sample] = if empty { &[] } else { &samples };
            let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
                show_stick_view(ui, &mut state, s, Some(Some(2)), true, true, true);
                show_snapback_view(ui, 0, &mut state, s, true, true, true);
                show_triggers_view(ui, s, true, true, true);
            });
        }
    }

    #[test]
    fn file_names_are_safe() {
        assert_eq!(file_name("Sarah's pad 2"), "Sarah_s pad 2.txt");
        assert_eq!(file_name("../x"), "___x.txt");
    }

    #[test]
    fn prompts() {
        let mut cal = melee_phob::Calibration::start(WhichStick::A, Default::default());
        assert_eq!(prompt(&cal), Text::PhobCentrePrompt.get());
        cal.step = 1;
        assert_eq!(
            prompt(&cal),
            "Hold the stick at the right notch and press A"
        );
        cal.step = 17;
        assert!(prompt(&cal).contains("right, toward up-right"));
        cal.step = 32;
        assert_eq!(prompt(&cal), "Adjust the up-right notch");
    }
}
