//! The settings panel's Controllers tab (milestone 7's task 1): four compact Port Cards (`P1`–`P4`)
//! side by side, a secondary selector strip for unassigned devices and the always-visible
//! `GameCube Adapter & PhobGCC` workspace, and one active Device Inspector below so multi-controller
//! setups never stack vertically.
//!
//! The player reads the devices into [`Controllers::devices`] before each frame of the tab
//! (`melee_input::Inputs::look`), and while Rebind… runs, hands it what the device holds
//! ([`Controllers::offer`]) or the keys pressed ([`Controllers::key`]). What the tab changes is
//! the panel's settings (`front::Settings::controllers`), which the inputs take when the panel
//! closes, and `settings.txt` keeps.

use std::sync::Arc;
use std::time::{Duration, Instant};

use melee_input::boxes::{self, BoxKeys};
use melee_input::{Adapter, Config, DeviceId, DeviceInfo, Source, Target, bindings};
use melee_phob::haybox;

use crate::front::with_help;
use crate::phob_ui::PhobPanel;
use crate::text::Text;

/// The ports' accent colors, matching Melee's character select.
const PORT_COLORS: [egui::Color32; 4] = [
    egui::Color32::from_rgb(0xE8, 0x40, 0x40),
    egui::Color32::from_rgb(0x48, 0x78, 0xF0),
    egui::Color32::from_rgb(0xF0, 0xC8, 0x30),
    egui::Color32::from_rgb(0x40, 0xB8, 0x50),
];

/// Each SOCD resolution's name in the tab, in `boxes::SOCD_TYPES`' order.
pub fn socd_name(s: haybox::SocdType) -> &'static str {
    use haybox::SocdType::*;
    match s {
        SecondInputPriorityNoReactivation => Text::SocdSecondNoReactivation,
        SecondInputPriority => Text::SocdSecond,
        Neutral => Text::SocdNeutral,
        Dir1Priority => Text::SocdLeftDown,
        Dir2Priority => Text::SocdRightUp,
    }
    .get()
}

/// A GameCube input's name in the tab.
pub fn target_name(t: Target) -> &'static str {
    match t {
        Target::A => Text::TargetA,
        Target::B => Text::TargetB,
        Target::X => Text::TargetX,
        Target::Y => Text::TargetY,
        Target::Z => Text::TargetZ,
        Target::LAnalog => Text::TargetLAnalog,
        Target::LClick => Text::TargetLClick,
        Target::RAnalog => Text::TargetRAnalog,
        Target::RClick => Text::TargetRClick,
        Target::Start => Text::TargetStart,
        Target::StickUp => Text::TargetStickUp,
        Target::StickDown => Text::TargetStickDown,
        Target::StickLeft => Text::TargetStickLeft,
        Target::StickRight => Text::TargetStickRight,
        Target::CUp => Text::TargetCUp,
        Target::CDown => Text::TargetCDown,
        Target::CLeft => Text::TargetCLeft,
        Target::CRight => Text::TargetCRight,
        Target::DUp => Text::TargetDUp,
        Target::DDown => Text::TargetDDown,
        Target::DLeft => Text::TargetDLeft,
        Target::DRight => Text::TargetDRight,
        Target::Modifier => Text::TargetModifier,
    }
    .get()
}

/// What a box layout's button does, in the tab.
pub fn box_function(b: haybox::Button) -> &'static str {
    use haybox::Button::*;
    match b {
        Lf1 => Text::BoxRight,
        Lf2 => Text::BoxDown,
        Lf3 => Text::BoxLeft,
        Lf4 => Text::BoxL,
        Lt1 => Text::BoxModX,
        Lt2 => Text::BoxModY,
        Mb1 => Text::BoxStart,
        Mb2 => Text::BoxDRight,
        Mb3 => Text::BoxDLeft,
        Rt1 => Text::BoxA,
        Rt2 => Text::BoxCDown,
        Rt3 => Text::BoxCLeft,
        Rt4 => Text::BoxCUp,
        Rt5 => Text::BoxCRight,
        Rf1 => Text::BoxB,
        Rf2 => Text::BoxX,
        Rf3 => Text::BoxZ,
        Rf4 => Text::BoxUp,
        Rf5 => Text::BoxR,
        Rf6 => Text::BoxY,
        Rf7 => Text::BoxLightShield,
        Rf8 => Text::BoxMidShield,
    }
    .get()
}

/// A key's name for the player, from winit's: `KeyX` is X, `Digit1` is 1, `ArrowLeft` is Left
/// arrow, `Numpad5` is Numpad 5, `ShiftLeft` is Left Shift, the rest winit's own.
pub fn key_name(k: &str) -> String {
    if let Some(c) = k.strip_prefix("Key").filter(|c| c.len() == 1) {
        return c.to_owned();
    }
    if let Some(d) = k.strip_prefix("Digit").filter(|d| d.len() == 1) {
        return d.to_owned();
    }
    let arrow = match k {
        "ArrowLeft" => Some(Text::KeyArrowLeft),
        "ArrowRight" => Some(Text::KeyArrowRight),
        "ArrowUp" => Some(Text::KeyArrowUp),
        "ArrowDown" => Some(Text::KeyArrowDown),
        _ => None,
    };
    if let Some(a) = arrow {
        return a.get().to_owned();
    }
    if let Some(d) = k.strip_prefix("Numpad") {
        return Text::KeyNumpad.with(&[("key", &d)]);
    }
    for (side, text) in [("Left", Text::KeyLeft), ("Right", Text::KeyRight)] {
        if let Some(m) = k.strip_suffix(side) {
            return text.with(&[("key", &m)]);
        }
    }
    k.to_owned()
}

/// What an input is bound to, in the tab: a key, a gamepad's button or axis, or the adapter's.
pub fn source_name(s: &Source) -> String {
    use melee_input::gilrs::{Axis, Button};
    let text = match s {
        Source::Key(k) => return key_name(k),
        Source::Gc(t) => return target_name(*t).to_owned(),
        Source::Button(b) => match b {
            Button::South => Text::PadSouth,
            Button::East => Text::PadEast,
            Button::North => Text::PadNorth,
            Button::West => Text::PadWest,
            Button::C => Text::PadC,
            Button::Z => Text::PadZ,
            Button::LeftTrigger => Text::PadLeftBumper,
            Button::LeftTrigger2 => Text::PadLeftTrigger,
            Button::RightTrigger => Text::PadRightBumper,
            Button::RightTrigger2 => Text::PadRightTrigger,
            Button::Select => Text::PadSelect,
            Button::Start => Text::PadStart,
            Button::Mode => Text::PadMode,
            Button::LeftThumb => Text::PadLeftThumb,
            Button::RightThumb => Text::PadRightThumb,
            Button::DPadUp => Text::PadDUp,
            Button::DPadDown => Text::PadDDown,
            Button::DPadLeft => Text::PadDLeft,
            Button::DPadRight => Text::PadDRight,
            Button::Unknown => Text::PadUnknown,
        },
        Source::Axis(a, pos) => match (a, pos) {
            (Axis::LeftStickX, true) => Text::AxisLeftRight,
            (Axis::LeftStickX, false) => Text::AxisLeftLeft,
            (Axis::LeftStickY, true) => Text::AxisLeftUp,
            (Axis::LeftStickY, false) => Text::AxisLeftDown,
            (Axis::RightStickX, true) => Text::AxisRightRight,
            (Axis::RightStickX, false) => Text::AxisRightLeft,
            (Axis::RightStickY, true) => Text::AxisRightUp,
            (Axis::RightStickY, false) => Text::AxisRightDown,
            (Axis::LeftZ, true) => Text::AxisLeftZ,
            (Axis::LeftZ, false) => Text::AxisLeftZReversed,
            (Axis::RightZ, true) => Text::AxisRightZ,
            (Axis::RightZ, false) => Text::AxisRightZReversed,
            (Axis::DPadX, true) => Text::AxisDPadRight,
            (Axis::DPadX, false) => Text::AxisDPadLeft,
            (Axis::DPadY, true) => Text::AxisDPadUp,
            (Axis::DPadY, false) => Text::AxisDPadDown,
            (Axis::Unknown, _) => Text::AxisUnknown,
        },
    };
    text.get().to_owned()
}

/// The custom air dodge's default when it's turned on: the B0XX's, 0.6375 0.3750.
const AIRDODGE_START: (u8, u8) = (51, 30);

/// A coordinate in the report's units (0.0125 each) as Melee's stick value.
fn stick_value(units: f64) -> String {
    format!("{:.4}", units * 0.0125)
}

/// The angle above the horizontal of a coordinate, in degrees, as "23.6°".
pub fn angle(x: u8, y: u8) -> String {
    format!("{:.1}\u{b0}", f64::from(y).atan2(f64::from(x)).to_degrees())
}

/// The reports a second from which the adapter counts as overclocked (task 21).
pub const OVERCLOCKED: u32 = 500;

/// The adapter's polling rate as the tab shows it: "Adapter: N reports a second", and the stock
/// rate's line below [`OVERCLOCKED`] (the number shown decides it, so the two agree).
pub fn rate_lines(rate: f64) -> (String, Option<&'static str>) {
    let n = rate.round() as u32;
    (
        Text::AdapterRate.with(&[("n", &n)]),
        (n < OVERCLOCKED).then(|| Text::StockRate.get()),
    )
}

/// How long Rebind… waits for each input before skipping it.
pub const WAIT: Duration = Duration::from_secs(5);

/// A port's name: "Port 1" to "Port 4".
pub fn port_name(p: u8) -> String {
    Text::Port.with(&[("n", &(p + 1))])
}

/// Rebind…'s prompt for `t`.
pub fn press(t: Target) -> String {
    Text::PressKeyOrButton.with(&[("target", &target_name(t))])
}

/// Rebind…'s prompt for a box layout's button.
pub fn press_box(b: haybox::Button) -> String {
    Text::PressKey.with(&[("button", &box_function(b))])
}

/// What a box layout's Rebind… asks for, in turn.
fn box_buttons() -> &'static [haybox::Button] {
    &haybox::Button::ALL
}

/// A device's name: the keyboard's and the adapter's ports' melee-hd's own, a gamepad's its
/// own.
pub fn device_name(d: &DeviceInfo) -> String {
    match d.id {
        DeviceId::Keyboard => Text::Keyboard.get().to_owned(),
        DeviceId::Adapter(n) => Text::AdapterPort.with(&[("n", &(n + 1))]),
        _ => d.name.clone(),
    }
}

/// Short name for a Port Card (`GC Port N` for adapter ports, else the device's name).
fn short_device_name(d: &DeviceInfo) -> String {
    match d.id {
        DeviceId::Keyboard => Text::Keyboard.get().to_owned(),
        DeviceId::Adapter(n) => Text::AdapterPortShort.with(&[("n", &(n + 1))]),
        _ => d.name.clone(),
    }
}

/// A device's name, saying so while it's away.
pub fn shown_name(d: &DeviceInfo) -> String {
    if d.connected {
        device_name(d)
    } else {
        Text::NotConnected.with(&[("name", &device_name(d))])
    }
}

/// Which detail view is active in the master-detail Controllers tab.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Selection {
    Port(u8),
    Device(DeviceId),
    Adapter,
}

impl Default for Selection {
    fn default() -> Self {
        Selection::Port(0)
    }
}

/// The tab's own state.
#[derive(Default)]
pub struct Controllers {
    /// The devices, as the player last looked (`Inputs::look`).
    pub devices: Vec<DeviceInfo>,
    /// The adapter, for the GameCube Adapter & PhobGCC workspace.
    pub adapter: Option<Arc<Adapter>>,
    capture: Option<Capture>,
    selection: Selection,
    /// Which adapter port (0..4) is active inside the GameCube Adapter & PhobGCC workspace.
    adapter_port: u8,
}

/// Rebind… running.
struct Capture {
    device: DeviceId,
    /// The target asked for now, of [`Target::ALL`].
    at: usize,
    since: Instant,
    /// What the device held at the last offer (none before the first): only a new press binds.
    held: Option<Vec<Source>>,
    /// The input pressed for the target, bound at the next frame.
    pressed: Option<Source>,
    /// Rebinding a box layout's keys (`at` then indexes [`box_buttons`]).
    boxed: bool,
}

impl Capture {
    fn new(device: DeviceId, boxed: bool) -> Capture {
        Capture {
            device,
            at: 0,
            since: Instant::now(),
            held: None,
            pressed: None,
            boxed,
        }
    }

    /// How many inputs it asks for.
    fn len(&self) -> usize {
        if self.boxed {
            box_buttons().len()
        } else {
            Target::ALL.len()
        }
    }
}

impl Controllers {
    /// The device Rebind… is reading, while it runs.
    pub fn capturing(&self) -> Option<&DeviceId> {
        self.capture.as_ref().map(|c| &c.device)
    }

    /// Whether the live GameCube Adapter & PhobGCC stick workspace is currently shown (matching
    /// the condition under which `PhobPanel::show` displays the stick-navigation notice).
    pub fn phob_stick_live(&self) -> bool {
        self.selection == Selection::Adapter
            && self
                .adapter
                .as_deref()
                .is_some_and(|a| a.report_time().is_some())
    }

    /// What the device being rebound holds now: an input it didn't hold at the last offer binds
    /// the target asked for. What it held when Rebind… began (the button that pressed Rebind…)
    /// binds nothing.
    pub fn offer(&mut self, held: Vec<Source>) {
        let Some(c) = &mut self.capture else { return };
        if let Some(before) = &c.held {
            let new: Vec<Source> = held
                .iter()
                .filter(|s| !before.contains(s))
                .cloned()
                .collect();
            if c.pressed.is_none() {
                c.pressed = bindings::pick(Target::ALL[c.at], &new);
            }
        }
        c.held = Some(held);
    }

    /// A key pressed in the window, while the panel is open: it binds the target asked for when
    /// the keyboard is being rebound. True when it was taken.
    pub fn key(&mut self, name: &str) -> bool {
        match &mut self.capture {
            Some(c) if c.device == DeviceId::Keyboard => {
                c.pressed
                    .get_or_insert_with(|| Source::Key(name.to_owned()));
                true
            }
            _ => false,
        }
    }

    /// Esc: skips the target asked for, leaving its binding as it was.
    pub fn skip(&mut self) {
        self.next();
    }

    /// Rebind… stops (the panel closed, tab changed, or selection left the captured device).
    pub fn stop(&mut self) {
        self.capture = None;
    }

    #[cfg(test)]
    pub(crate) fn start_capture_for_test(&mut self, device: DeviceId) {
        self.capture = Some(Capture::new(device, false));
    }

    #[cfg(test)]
    pub(crate) fn select_adapter_for_test(&mut self) {
        self.select(Selection::Adapter);
    }

    /// Whether the current selection displays `id`'s Device Inspector.
    fn selection_shows_device(&self, id: &DeviceId) -> bool {
        match &self.selection {
            Selection::Port(p) => self
                .devices
                .iter()
                .any(|d| d.id == *id && d.port == Some(*p)),
            Selection::Device(sel) => sel == id,
            Selection::Adapter => false,
        }
    }

    /// Switches the active detail selection, cancelling any Rebind… capture whose device is no
    /// longer shown.
    fn select(&mut self, selection: Selection) {
        if self.selection != selection {
            self.selection = selection;
            if self
                .capture
                .as_ref()
                .is_some_and(|c| !self.selection_shows_device(&c.device))
            {
                self.stop();
            }
        }
    }

    fn next(&mut self) {
        let Some(c) = &mut self.capture else { return };
        c.at += 1;
        c.since = Instant::now();
        c.pressed = None;
        if c.at == c.len() {
            self.capture = None;
        }
    }

    /// Binds what Rebind… took, or skips a target it waited on too long.
    fn take(&mut self, config: &mut Config) {
        let Some(c) = &mut self.capture else { return };
        if !self.devices.iter().any(|d| d.id == c.device && d.connected) {
            self.capture = None;
            return;
        }
        if let Some(s) = c.pressed.take() {
            if c.boxed {
                if let (Source::Key(k), Some(mut keys)) = (s, config.box_layout(&c.device).cloned())
                {
                    keys.set(box_buttons()[c.at], Some(k));
                    config.set_box_layout(&c.device, Some(keys));
                }
            } else {
                let mut b = config.bindings(&c.device);
                b.set(Target::ALL[c.at], Some(s));
                config.set_bindings(&c.device, b);
            }
            self.next();
        } else if c.since.elapsed() >= WAIT {
            self.next();
        }
    }

    /// Lays out the master-detail Controllers tab: 4 Port Cards, unassigned device pills +
    /// always-visible `GameCube Adapter & PhobGCC` selector, and one active inspector below.
    pub fn show(&mut self, ui: &mut egui::Ui, config: &mut Config, phob: &mut PhobPanel) {
        self.take(config);
        // The devices come and go while the tab shows; Rebind… waits on presses.
        let every = if self.capture.is_some() { 30 } else { 250 };
        ui.ctx().request_repaint_after(Duration::from_millis(every));

        // If an unassigned selected device disappeared or got assigned, fall back cleanly.
        if let Selection::Device(id) = &self.selection
            && !self
                .devices
                .iter()
                .any(|d| &d.id == id && d.connected && d.port.is_none())
        {
            self.select(Selection::Port(0));
        }

        ui.add_space(6.0);
        self.show_port_cards(ui, config);
        ui.add_space(8.0);
        self.show_selector_strip(ui);
        if self
            .capture
            .as_ref()
            .is_some_and(|c| !self.selection_shows_device(&c.device))
        {
            self.stop();
        }
        ui.add_space(8.0);
        ui.separator();
        ui.add_space(6.0);

        match self.selection.clone() {
            Selection::Port(p) => self.show_port_inspector(ui, config, phob, p),
            Selection::Device(id) => {
                if let Some(d) = self.devices.iter().find(|d| d.id == id).cloned() {
                    self.show_device_inspector(ui, config, phob, &d);
                }
            }
            Selection::Adapter => self.show_adapter_workspace(ui, phob),
        }
    }

    /// Top row: 4 compact Port Cards (`P1`–`P4`) side by side.
    fn show_port_cards(&mut self, ui: &mut egui::Ui, config: &mut Config) {
        ui.columns(4, |cols| {
            for (i, ui) in cols.iter_mut().enumerate() {
                let p = i as u8;
                let selected = self.selection == Selection::Port(p);
                let assigned: Vec<&DeviceInfo> =
                    self.devices.iter().filter(|d| d.port == Some(p)).collect();
                let has_assigned = !assigned.is_empty();
                let any_connected = assigned.iter().any(|d| d.connected);
                let dot_color = if !has_assigned {
                    ui.visuals().weak_text_color()
                } else if any_connected {
                    egui::Color32::from_rgb(0x40, 0xC8, 0x60)
                } else {
                    ui.visuals().warn_fg_color
                };
                let short = if !has_assigned {
                    Text::ControllersNone.get().to_owned()
                } else {
                    assigned
                        .iter()
                        .map(|d| short_device_name(d))
                        .collect::<Vec<_>>()
                        .join(" + ")
                };

                let stroke = if selected {
                    egui::Stroke::new(1.5, ui.visuals().selection.stroke.color)
                } else {
                    ui.visuals().widgets.noninteractive.bg_stroke
                };
                let fill = if selected {
                    ui.visuals().selection.bg_fill.gamma_multiply(0.25)
                } else {
                    ui.visuals().faint_bg_color
                };
                egui::Frame::group(ui.style())
                    .fill(fill)
                    .stroke(stroke)
                    .inner_margin(8.0)
                    .corner_radius(6.0)
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let card_help = Text::PortCardHelp.with(&[("n", &(p + 1))]);
                        ui.horizontal(|ui| {
                            draw_status_dot(ui, dot_color, has_assigned);
                            let badge = Text::QuickPort.with(&[("n", &(p + 1))]);
                            let r = ui.selectable_label(
                                selected,
                                egui::RichText::new(badge).strong().color(PORT_COLORS[i]),
                            );
                            if with_help(ui, r, &card_help).clicked() {
                                self.select(Selection::Port(p));
                            }
                        });
                        ui.add_space(4.0);
                        ui.add(egui::Label::new(egui::RichText::new(&short).small()).truncate());
                        ui.add_space(4.0);

                        // Compact Change device dropdown right on the card.
                        let assign_help = Text::PortAssignHelp.with(&[("n", &(p + 1))]);
                        let mut pick: Option<Option<DeviceId>> = None;
                        let r = egui::ComboBox::from_id_salt(("port-card", p))
                            .selected_text(Text::PortChange.get())
                            .width(ui.available_width().max(80.0))
                            .show_ui(ui, |ui| {
                                if ui
                                    .selectable_label(!has_assigned, Text::ControllersNone.get())
                                    .clicked()
                                {
                                    pick = Some(None);
                                }
                                for d in self.devices.iter().filter(|d| d.connected) {
                                    if ui
                                        .selectable_label(d.port == Some(p), device_name(d))
                                        .clicked()
                                    {
                                        pick = Some(Some(d.id.clone()));
                                    }
                                }
                            });
                        with_help(ui, r.response, &assign_help);
                        if let Some(pick) = pick {
                            config.choose(&self.devices, p, pick.as_ref());
                            if self
                                .capture
                                .as_ref()
                                .is_some_and(|c| pick.as_ref() != Some(&c.device))
                            {
                                self.stop();
                            }
                            self.select(Selection::Port(p));
                        }
                    });
            }
        });
    }

    /// Secondary selector strip: unassigned connected device pills + always-visible
    /// `GameCube Adapter & PhobGCC` button.
    fn show_selector_strip(&mut self, ui: &mut egui::Ui) {
        let adapter_detected = self
            .adapter
            .as_ref()
            .is_some_and(|a| a.report_time().is_some());
        let rate = self.adapter.as_ref().and_then(|a| a.rate());
        let adapter_selected = self.selection == Selection::Adapter;

        ui.horizontal_wrapped(|ui| {
            // Always-visible GameCube Adapter & PhobGCC selector.
            let dot_col = if adapter_detected {
                egui::Color32::from_rgb(0x40, 0xC8, 0x60)
            } else {
                ui.visuals().weak_text_color()
            };
            draw_status_dot(ui, dot_col, adapter_detected);
            let label = match rate {
                Some(r) => format!(
                    "{} ({})",
                    Text::AdapterAndPhob.get(),
                    Text::AdapterRateHz.with(&[("n", &(r.round() as u32))])
                ),
                None => Text::AdapterAndPhob.get().to_owned(),
            };
            let r = ui.selectable_label(adapter_selected, label);
            if with_help(ui, r, Text::AdapterAndPhobHelp.get()).clicked() {
                self.select(Selection::Adapter);
            }

            // Quick-select pills for any unassigned connected devices.
            let unassigned: Vec<DeviceInfo> = self
                .devices
                .iter()
                .filter(|d| d.connected && d.port.is_none())
                .cloned()
                .collect();
            if !unassigned.is_empty() {
                ui.separator();
                ui.weak(egui::RichText::new(Text::UnassignedDevices.get()).small());
                for d in unassigned {
                    let is_sel = self.selection == Selection::Device(d.id.clone());
                    if ui.selectable_label(is_sel, short_device_name(&d)).clicked() {
                        self.select(Selection::Device(d.id));
                    }
                }
            }
        });
    }

    fn show_port_inspector(
        &mut self,
        ui: &mut egui::Ui,
        config: &mut Config,
        phob: &mut PhobPanel,
        p: u8,
    ) {
        let assigned: Vec<DeviceInfo> = self
            .devices
            .iter()
            .filter(|d| d.port == Some(p))
            .cloned()
            .collect();
        if assigned.is_empty() {
            egui::Frame::group(ui.style())
                .fill(ui.visuals().faint_bg_color)
                .inner_margin(12.0)
                .corner_radius(6.0)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.weak(Text::PortEmpty.with(&[("n", &(p + 1))]));
                });
            return;
        }
        for d in assigned {
            self.show_device_inspector(ui, config, phob, &d);
            ui.add_space(6.0);
        }
    }

    /// Single active Device Inspector card for `d`.
    fn show_device_inspector(
        &mut self,
        ui: &mut egui::Ui,
        config: &mut Config,
        phob: &PhobPanel,
        d: &DeviceInfo,
    ) {
        let keys = config.box_layout(&d.id).cloned();
        let rebound = match &keys {
            Some(k) => *k != BoxKeys::default(),
            None => config.bindings.iter().any(|b| b.0 == d.id),
        };
        ui.horizontal_wrapped(|ui| {
            ui.strong(shown_name(d));
            if let Some(p) = d.port {
                ui.weak(port_name(p));
            }
            ui.add_space(8.0);
            let idle = self.capture.is_none();
            if ui
                .add_enabled(idle && d.connected, egui::Button::new(Text::Rebind.get()))
                .clicked()
            {
                self.capture = Some(Capture::new(d.id.clone(), keys.is_some()));
            }
            if ui
                .add_enabled(
                    idle && rebound,
                    egui::Button::new(Text::ResetToDefault.get()),
                )
                .clicked()
            {
                if keys.is_some() {
                    config.set_box_layout(&d.id, Some(BoxKeys::default()));
                } else {
                    config.set_bindings(&d.id, config.default_bindings(&d.id));
                }
            }
        });

        // Quick jump to the GameCube Adapter & PhobGCC workspace for adapter ports.
        if let DeviceId::Adapter(n) = d.id {
            ui.add_space(6.0);
            egui::Frame::group(ui.style())
                .fill(ui.visuals().faint_bg_color)
                .inner_margin(egui::Margin::symmetric(10, 6))
                .corner_radius(6.0)
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let summary = if phob.is_on(usize::from(n)) {
                            Text::PhobSummaryOn
                                .with(&[("profile", &phob.profile_name(usize::from(n)))])
                        } else {
                            Text::PhobSummaryOff.get().to_owned()
                        };
                        ui.label(summary);
                        if ui.button(Text::OpenPhobWorkspace.get()).clicked() {
                            self.adapter_port = n;
                            self.select(Selection::Adapter);
                        }
                    });
                });
        }

        ui.add_space(6.0);
        if d.id.is_box() {
            let mut on = config.reads_box(&d.id);
            let r = ui.add_enabled(
                self.capture.is_none(),
                egui::Checkbox::new(&mut on, Text::BoxReading.get()),
            );
            if with_help(ui, r, Text::BoxReadingLine.get()).changed() {
                config.set_box_reading(&d.id, on);
            }
            if on {
                ui.weak(Text::BoxFirmware.get());
            }
        }
        if d.id.can_have_box_layout() {
            let idle = self.capture.is_none();
            ui.horizontal(|ui| {
                ui.label(Text::Layout.get());
                let shown = if keys.is_some() {
                    Text::LayoutBox.get()
                } else {
                    Text::LayoutStandard.get()
                };
                ui.add_enabled_ui(idle, |ui| {
                    egui::ComboBox::from_id_salt(("layout", d.id.key()))
                        .selected_text(shown)
                        .show_ui(ui, |ui| {
                            if ui
                                .selectable_label(keys.is_none(), Text::LayoutStandard.get())
                                .clicked()
                            {
                                config.set_box_layout(&d.id, None);
                            }
                            if ui
                                .selectable_label(keys.is_some(), Text::LayoutBox.get())
                                .clicked()
                                && keys.is_none()
                            {
                                config.set_box_layout(&d.id, Some(BoxKeys::default()));
                            }
                        });
                });
            });
        }
        if keys.is_some() {
            melee_options(ui, config, &d.id);
        }
        if config.can_be_exact(&d.id) {
            let mut exact = config.is_exact(&d.id);
            let r = ui.checkbox(&mut exact, Text::Exact.get());
            if with_help(ui, r, Text::ExactLine.get()).changed() {
                config.set_exact(&d.id, exact);
            }
        }
        if let Some(c) = &self.capture
            && c.device == d.id
        {
            let prompt = if c.boxed {
                press_box(box_buttons()[c.at])
            } else {
                press(Target::ALL[c.at])
            };
            egui::Frame::group(ui.style())
                .stroke(egui::Stroke::new(1.0, ui.visuals().selection.stroke.color))
                .inner_margin(8.0)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(prompt);
                    ui.weak(Text::RebindStep.with(&[("n", &(c.at + 1)), ("of", &c.len())]));
                });
        }
        if let Some(keys) = &keys {
            egui::CollapsingHeader::new(Text::BoxKeys.get())
                .id_salt(("box-keys", d.id.key()))
                .show(ui, |ui| {
                    egui::Grid::new(("box-key-grid", d.id.key()))
                        .num_columns(2)
                        .spacing([16.0, 4.0])
                        .show(ui, |ui| {
                            for b in box_buttons() {
                                ui.label(box_function(*b));
                                ui.label(keys.get(*b).map_or_else(
                                    || Text::ControllersNone.get().to_owned(),
                                    key_name,
                                ));
                                ui.end_row();
                            }
                        });
                });
        } else {
            let b = config.bindings(&d.id);
            egui::CollapsingHeader::new(Text::Bindings.get())
                .id_salt(("bindings", d.id.key()))
                .show(ui, |ui| {
                    egui::Grid::new(("binding-grid", d.id.key()))
                        .num_columns(2)
                        .spacing([16.0, 4.0])
                        .show(ui, |ui| {
                            for t in Target::ALL {
                                ui.label(target_name(t));
                                ui.label(b.get(t).map_or_else(
                                    || Text::ControllersNone.get().to_owned(),
                                    source_name,
                                ));
                                ui.end_row();
                            }
                        });
                });
        }
    }

    /// The GameCube Adapter & PhobGCC workspace (always reachable, with or without an adapter).
    fn show_adapter_workspace(&mut self, ui: &mut egui::Ui, phob: &mut PhobPanel) {
        let adapter = self
            .adapter
            .as_deref()
            .filter(|a| a.report_time().is_some());

        let Some(adapter) = adapter else {
            egui::Frame::group(ui.style())
                .fill(ui.visuals().faint_bg_color)
                .inner_margin(12.0)
                .corner_radius(6.0)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.strong(Text::AdapterNotDetected.get());
                    ui.add_space(4.0);
                    let hint = if cfg!(windows) {
                        Text::AdapterSetupWindows
                    } else if cfg!(target_os = "linux") {
                        Text::AdapterSetupLinux
                    } else {
                        Text::AdapterSetupMacos
                    };
                    ui.weak(hint.get());
                });
            ui.add_space(8.0);
            phob.show_offline(ui);
            return;
        };

        // Connected adapter header: polling rate + Port 1–4 selector pills.
        ui.horizontal_wrapped(|ui| {
            for p in 0..4u8 {
                let plugged = adapter.plugged(usize::from(p));
                let dot_col = if plugged {
                    egui::Color32::from_rgb(0x40, 0xC8, 0x60)
                } else {
                    ui.visuals().weak_text_color()
                };
                draw_status_dot(ui, dot_col, plugged);
                ui.selectable_value(&mut self.adapter_port, p, port_name(p));
                ui.add_space(4.0);
            }
            if let Some(rate) = adapter.rate() {
                ui.separator();
                let (line, stock) = rate_lines(rate);
                let r = ui.label(line);
                if let Some(stock) = stock {
                    with_help(ui, r, stock);
                }
            }
        });
        if let Some(rate) = adapter.rate()
            && let (_, Some(stock)) = rate_lines(rate)
        {
            ui.weak(egui::RichText::new(stock).small());
        }
        ui.add_space(6.0);
        phob.show(ui, usize::from(self.adapter_port), Some(adapter));
    }
}

/// Draws a small filled or hollow status indicator dot.
fn draw_status_dot(ui: &mut egui::Ui, color: egui::Color32, filled: bool) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
    if filled {
        ui.painter().circle_filled(rect.center(), 3.5, color);
    } else {
        ui.painter()
            .circle_stroke(rect.center(), 3.2, egui::Stroke::new(1.2, color));
    }
}

/// The box layout's Melee options for device `d` (HayBox's Melee mode's): the crouch-walk option
/// select, the ledgedash override, a custom air dodge angle and the SOCD resolution.
fn melee_options(ui: &mut egui::Ui, config: &mut Config, d: &DeviceId) {
    let mut o = config.box_options(d);
    ui.label(Text::MeleeOptions.get());
    ui.indent(("melee-options", d.key()), |ui| {
        let r = ui.checkbox(&mut o.melee.crouch_walk_os, Text::CrouchWalk.get());
        with_help(ui, r, Text::CrouchWalkLine.get());
        let mut ledgedash = !o.melee.disable_ledgedash_socd_override;
        let r = ui.checkbox(&mut ledgedash, Text::Ledgedash.get());
        if with_help(ui, r, Text::LedgedashLine.get()).changed() {
            o.melee.disable_ledgedash_socd_override = !ledgedash;
        }
        let mut custom = o.melee.custom_airdodge.is_some();
        let r = ui.checkbox(&mut custom, Text::Airdodge.get());
        if with_help(ui, r, Text::AirdodgeLine.get()).changed() {
            o.melee.custom_airdodge = custom.then_some(AIRDODGE_START);
        }
        if let Some((x, y)) = &mut o.melee.custom_airdodge {
            ui.horizontal(|ui| {
                for v in [&mut *x, &mut *y] {
                    ui.add(
                        egui::DragValue::new(v)
                            .range(0..=boxes::AIRDODGE_MAX)
                            // A unit a step, so a controller's left and right step it.
                            .speed(1.0)
                            .custom_formatter(|n, _| stick_value(n))
                            .custom_parser(parse_stick_value),
                    );
                }
                ui.weak(angle(*x, *y));
            });
        }
        ui.horizontal(|ui| {
            ui.label(Text::Socd.get());
            let r = egui::ComboBox::from_id_salt(("socd", d.key()))
                .selected_text(socd_name(o.socd))
                .width(260.0)
                .show_ui(ui, |ui| {
                    for (s, _) in boxes::SOCD_TYPES {
                        ui.selectable_value(&mut o.socd, s, socd_name(s));
                    }
                });
            with_help(ui, r.response, Text::SocdLine.get());
        });
    });
    if o != config.box_options(d) {
        config.set_box_options(d, o);
    }
}

/// Parses a Melee stick coordinate string (in `0.0125` steps) into raw box units, rejecting
/// non-finite values so invalid text like `"NaN"` or `"inf"` never commits a range endpoint.
fn parse_stick_value(s: &str) -> Option<f64> {
    let v: f64 = s.trim().parse().ok()?;
    v.is_finite().then(|| (v / 0.0125).round())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keyboard() -> DeviceInfo {
        DeviceInfo {
            id: DeviceId::Keyboard,
            name: melee_input::ports::KEYBOARD.into(),
            connected: true,
            port: Some(0),
        }
    }

    /// The polling rate's lines: the stock line below 500 reports a second, by the number shown.
    #[test]
    fn the_stock_rate_line_shows_below_500() {
        assert_eq!(
            rate_lines(125.04),
            (
                "Adapter: 125 reports a second".to_owned(),
                Some(Text::StockRate.get())
            )
        );
        assert_eq!(rate_lines(499.4).1, Some(Text::StockRate.get()));
        // 499.6 shows as 500: no stock line beside it.
        assert_eq!(
            rate_lines(499.6),
            ("Adapter: 500 reports a second".to_owned(), None)
        );
        assert_eq!(rate_lines(1000.0).1, None);
    }

    /// The custom air dodge as the tab shows it: Melee's values and the angle; each SOCD
    /// resolution named once.
    #[test]
    fn the_air_dodge_and_socd_as_shown() {
        assert_eq!(stick_value(51.0), "0.6375");
        assert_eq!(stick_value(80.0), "1.0000");
        assert_eq!(parse_stick_value("0.6375"), Some(51.0));
        assert_eq!(parse_stick_value("NaN"), None);
        assert_eq!(parse_stick_value("inf"), None);
        assert_eq!(parse_stick_value("-inf"), None);
        assert_eq!(angle(51, 30), "30.5\u{b0}");
        assert_eq!(angle(80, 0), "0.0\u{b0}");
        assert_eq!(angle(0, 80), "90.0\u{b0}");
        let names: Vec<_> = boxes::SOCD_TYPES.map(|s| socd_name(s.0)).to_vec();
        for (n, name) in names.iter().enumerate() {
            assert!(!names[..n].contains(name), "{name}");
        }
    }

    /// Rebind… takes one input after another: a new press binds the target asked for, what
    /// was held already binds nothing, Esc skips, and the end stops it.
    #[test]
    fn rebind_takes_each_input_in_turn() {
        let mut c = Controllers {
            devices: vec![keyboard()],
            ..Controllers::default()
        };
        let mut config = Config::default();
        c.capture = Some(Capture::new(DeviceId::Keyboard, false));
        assert!(c.key("Space"));
        c.take(&mut config);
        c.skip();
        assert!(c.key("KeyM"));
        c.take(&mut config);
        let b = config.bindings(&DeviceId::Keyboard);
        assert_eq!(b.get(Target::A), Some(&Source::Key("Space".into())));
        // B skipped: its default stays.
        assert_eq!(b.get(Target::B), Some(&Source::Key("KeyZ".into())));
        assert_eq!(b.get(Target::X), Some(&Source::Key("KeyM".into())));
        for _ in 3..Target::ALL.len() {
            c.skip();
        }
        assert!(c.capturing().is_none());
        assert!(!c.key("KeyN"), "nothing takes a key once it's done");
    }

    /// The keyboard in the box layout: Rebind… asks for each of the box's buttons and sets
    /// the layout's keys, leaving its bindings alone.
    #[test]
    fn rebind_sets_a_box_layouts_keys() {
        let mut c = Controllers {
            devices: vec![keyboard()],
            ..Controllers::default()
        };
        let mut config = Config::default();
        config.set_box_layout(&DeviceId::Keyboard, Some(BoxKeys::default()));
        c.capture = Some(Capture::new(DeviceId::Keyboard, true));
        assert!(c.key("KeyQ"));
        c.take(&mut config);
        c.skip();
        assert!(c.key("Digit1"));
        c.take(&mut config);
        let keys = config.box_layout(&DeviceId::Keyboard).unwrap();
        assert_eq!(keys.get(box_buttons()[0]), Some("KeyQ"));
        assert_eq!(box_buttons()[0], haybox::Button::Lf4);
        assert_eq!(
            keys.get(box_buttons()[1]),
            BoxKeys::default().get(box_buttons()[1])
        );
        assert_eq!(keys.get(box_buttons()[2]), Some("Digit1"));
        assert!(config.bindings.is_empty());
        for _ in 3..box_buttons().len() {
            c.skip();
        }
        assert!(c.capturing().is_none());
    }

    /// What a gamepad held as Rebind… began binds nothing; its next press does.
    #[test]
    fn rebind_waits_for_a_new_press() {
        let pad = DeviceInfo {
            id: DeviceId::Gamepad {
                uuid: [1; 16],
                nth: 0,
            },
            name: "Pad".into(),
            connected: true,
            port: Some(0),
        };
        let mut c = Controllers {
            devices: vec![pad.clone()],
            ..Controllers::default()
        };
        let mut config = Config::default();
        c.capture = Some(Capture::new(pad.id.clone(), false));
        let a = Source::Button(melee_input::gilrs::Button::South);
        let b = Source::Button(melee_input::gilrs::Button::East);
        c.offer(vec![a.clone()]);
        c.take(&mut config);
        assert!(config.bindings.is_empty());
        c.offer(vec![a, b.clone()]);
        c.take(&mut config);
        assert_eq!(config.bindings(&pad.id).get(Target::A), Some(&b));
    }

    /// Changing selection away from the captured device cancels Rebind… capture.
    #[test]
    fn switching_selection_cancels_rebind_capture() {
        let mut c = Controllers {
            devices: vec![keyboard()],
            ..Controllers::default()
        };
        c.selection = Selection::Port(0);
        c.capture = Some(Capture::new(DeviceId::Keyboard, false));
        assert_eq!(c.capturing(), Some(&DeviceId::Keyboard));

        // Staying on Port 0 keeps capture active.
        c.select(Selection::Port(0));
        assert_eq!(c.capturing(), Some(&DeviceId::Keyboard));

        // Switching to another port cancels capture.
        c.select(Selection::Port(1));
        assert!(c.capturing().is_none());

        // Switching to Adapter workspace also cancels capture.
        c.select(Selection::Port(0));
        c.capture = Some(Capture::new(DeviceId::Keyboard, false));
        c.select(Selection::Adapter);
        assert!(c.capturing().is_none());
    }
}
