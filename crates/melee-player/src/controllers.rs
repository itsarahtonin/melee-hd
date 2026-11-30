//! The settings panel's Controllers tab (milestone 7's task 1): which controller plays each
//! port, and each controller's bindings, from `melee_input`'s device model. The player reads
//! the devices into [`Controllers::devices`] before each frame of the tab
//! (`melee_input::Inputs::look`), and while Rebind… runs, hands it what the device holds
//! ([`Controllers::offer`]) or the keys pressed ([`Controllers::key`]). What the tab changes is
//! the panel's settings (`front::Settings::controllers`), which the inputs take when the panel
//! closes, and `settings.txt` keeps.
//!
//! **Extension point:** each GameCube adapter port listed gets a call to the closure
//! [`Controllers::show`] takes, under its bindings, with the port (0 to 3) and the adapter:
//! task 2 (PhobGCC) draws its section there (`front::Panel::show_panel` passes it).
//!
//! Box controllers (task 3): a gamepad's section has "No deadzone, exact"; the keyboard's has
//! its layout, and its bindings or the box layout's keys (`melee_input::boxes`), which Rebind…
//! and Reset to default then work on. Under the box layout, its Melee options (HayBox's
//! `MeleeOptions` and SOCD resolution, `melee_input::boxes::BoxOptions`); a recognized box's
//! section has "Read as a box controller", which off reads it as an ordinary gamepad.
//!
//! The adapter's polling rate (task 21): while the adapter reports, the Devices section opens
//! with its reports a second over the last second (`melee_input::Adapter::rate`) and, below
//! [`OVERCLOCKED`], a line with what the stock rate is.

use std::sync::Arc;
use std::time::{Duration, Instant};

use melee_input::boxes::{self, BoxKeys};
use melee_input::{Adapter, Config, DeviceId, DeviceInfo, Source, Target, bindings};
use melee_phob::haybox;

use crate::text::Text;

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

/// A device's name, saying so while it's away.
pub fn shown_name(d: &DeviceInfo) -> String {
    if d.connected {
        device_name(d)
    } else {
        Text::NotConnected.with(&[("name", &device_name(d))])
    }
}

/// The tab's own state.
#[derive(Default)]
pub struct Controllers {
    /// The devices, as the player last looked (`Inputs::look`).
    pub devices: Vec<DeviceInfo>,
    /// The adapter, for the adapter ports' sections.
    pub adapter: Option<Arc<Adapter>>,
    capture: Option<Capture>,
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

    /// Rebind… stops (the panel closed).
    pub fn stop(&mut self) {
        self.capture = None;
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

    /// Lays the tab out over the player's `config`; `adapter_port` draws what an adapter
    /// port's controller shows under its bindings (task 2's PhobGCC section).
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        config: &mut Config,
        adapter_port: &mut dyn FnMut(&mut egui::Ui, u8, Option<&Adapter>),
    ) {
        self.take(config);
        // The devices come and go while the tab shows; Rebind… waits on presses.
        let every = if self.capture.is_some() { 30 } else { 250 };
        ui.ctx().request_repaint_after(Duration::from_millis(every));
        section(ui, Text::Ports.get());
        egui::Grid::new("ports")
            .num_columns(2)
            .spacing([16.0, 8.0])
            .show(ui, |ui| {
                for p in 0..4u8 {
                    ui.label(port_name(p));
                    let on: Vec<String> = (self.devices.iter())
                        .filter(|d| d.port == Some(p))
                        .map(shown_name)
                        .collect();
                    let shown = if on.is_empty() {
                        Text::ControllersNone.get().to_owned()
                    } else {
                        on.join(" + ")
                    };
                    let mut pick: Option<Option<DeviceId>> = None;
                    egui::ComboBox::from_id_salt(("port", p))
                        .selected_text(shown)
                        .width(300.0)
                        .show_ui(ui, |ui| {
                            if ui
                                .selectable_label(on.is_empty(), Text::ControllersNone.get())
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
                    if let Some(pick) = pick {
                        config.choose(&self.devices, p, pick.as_ref());
                    }
                    ui.end_row();
                }
            });
        section(ui, Text::Devices.get());
        // The adapter's polling rate (task 21), while it's reporting.
        if let Some(rate) = self.adapter.as_ref().and_then(|a| a.rate()) {
            let (line, stock) = rate_lines(rate);
            ui.label(line);
            if let Some(stock) = stock {
                ui.weak(stock);
            }
            ui.add_space(8.0);
        }
        for d in self.devices.clone() {
            self.show_device(ui, config, &d, adapter_port);
            ui.add_space(8.0);
        }
    }

    fn show_device(
        &mut self,
        ui: &mut egui::Ui,
        config: &mut Config,
        d: &DeviceInfo,
        adapter_port: &mut dyn FnMut(&mut egui::Ui, u8, Option<&Adapter>),
    ) {
        let keys = config.box_layout(&d.id).cloned();
        let rebound = match &keys {
            Some(k) => *k != BoxKeys::default(),
            None => config.bindings.iter().any(|b| b.0 == d.id),
        };
        ui.horizontal(|ui| {
            ui.strong(shown_name(d));
            if let Some(p) = d.port {
                ui.weak(port_name(p));
            }
        });
        ui.horizontal(|ui| {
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
        if d.id.is_box() {
            let mut on = config.reads_box(&d.id);
            if ui
                .add_enabled(
                    self.capture.is_none(),
                    egui::Checkbox::new(&mut on, Text::BoxReading.get()),
                )
                .on_hover_text(Text::BoxReadingLine.get())
                .changed()
            {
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
            if ui
                .checkbox(&mut exact, Text::Exact.get())
                .on_hover_text(Text::ExactLine.get())
                .changed()
            {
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
        if let DeviceId::Adapter(n) = d.id {
            adapter_port(ui, n, self.adapter.as_deref());
        }
    }
}

/// The box layout's Melee options for device `d` (HayBox's Melee mode's): the crouch-walk option
/// select, the ledgedash override, a custom air dodge angle and the SOCD resolution.
fn melee_options(ui: &mut egui::Ui, config: &mut Config, d: &DeviceId) {
    let mut o = config.box_options(d);
    ui.label(Text::MeleeOptions.get());
    ui.indent(("melee-options", d.key()), |ui| {
        ui.checkbox(&mut o.melee.crouch_walk_os, Text::CrouchWalk.get())
            .on_hover_text(Text::CrouchWalkLine.get());
        let mut ledgedash = !o.melee.disable_ledgedash_socd_override;
        if ui
            .checkbox(&mut ledgedash, Text::Ledgedash.get())
            .on_hover_text(Text::LedgedashLine.get())
            .changed()
        {
            o.melee.disable_ledgedash_socd_override = !ledgedash;
        }
        let mut custom = o.melee.custom_airdodge.is_some();
        if ui
            .checkbox(&mut custom, Text::Airdodge.get())
            .on_hover_text(Text::AirdodgeLine.get())
            .changed()
        {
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
                            .custom_parser(|s| {
                                let v: f64 = s.trim().parse().ok()?;
                                Some((v / 0.0125).round())
                            }),
                    );
                }
                ui.weak(angle(*x, *y));
            });
        }
        ui.horizontal(|ui| {
            ui.label(Text::Socd.get());
            egui::ComboBox::from_id_salt(("socd", d.key()))
                .selected_text(socd_name(o.socd))
                .width(260.0)
                .show_ui(ui, |ui| {
                    for (s, _) in boxes::SOCD_TYPES {
                        ui.selectable_value(&mut o.socd, s, socd_name(s));
                    }
                })
                .response
                .on_hover_text(Text::SocdLine.get());
        });
    });
    if o != config.box_options(d) {
        config.set_box_options(d, o);
    }
}

/// A section's heading, as the Settings tab's.
fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(12.0);
    ui.strong(title);
    ui.separator();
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
        let south = Source::Button(melee_input::gilrs::Button::South);
        c.offer(vec![south.clone()]);
        c.take(&mut config);
        assert_eq!(c.capture.as_ref().unwrap().at, 0);
        c.offer(vec![]);
        c.offer(vec![Source::Button(melee_input::gilrs::Button::North)]);
        c.take(&mut config);
        assert_eq!(
            config.bindings(&pad.id).get(Target::A),
            Some(&Source::Button(melee_input::gilrs::Button::North))
        );
        // Still held: the next target waits.
        c.offer(vec![Source::Button(melee_input::gilrs::Button::North)]);
        c.take(&mut config);
        assert_eq!(c.capture.as_ref().unwrap().at, 1);
        // The device unplugged: Rebind… stops.
        c.devices[0].connected = false;
        c.take(&mut config);
        assert!(c.capturing().is_none());
    }
}
