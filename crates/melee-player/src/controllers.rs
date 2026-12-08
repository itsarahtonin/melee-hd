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

/// The tab's own state.
#[derive(Default)]
pub struct Controllers {
    /// The devices, as the player last looked (`Inputs::look`).
    pub devices: Vec<DeviceInfo>,
    /// The adapter, for live GameCube stick/trigger diagnostics and Software PhobGCC.
    pub adapter: Option<Arc<Adapter>>,
    capture: Option<Capture>,
    /// Which Melee ports (P1–P4) are expanded; multiple ports may be expanded simultaneously.
    expanded_ports: [bool; 4],
    /// Whether the initial auto-expand of the first assigned port has run.
    initialized_expand: bool,
    /// Which ports currently have the bindings table expanded.
    bindings_open: [bool; 4],
    /// Which GameCube adapter ports (0..4) have their Software PhobGCC drawer expanded.
    phob_open: [bool; 4],
    /// Whether the offline Software PhobGCC profile editor is expanded when no adapter is found.
    offline_phob_open: bool,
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

    /// Whether live GameCube stick diagnostics are currently visible on an expanded port, so
    /// analog stick movement tests the stick gate cleanly without moving menu focus (D-pad, face
    /// buttons, and mouse still navigate).
    pub fn phob_stick_live(&self) -> bool {
        let adapter_ready = self
            .adapter
            .as_deref()
            .is_some_and(|a| a.report_time().is_some());
        if !adapter_ready {
            return false;
        }
        self.expanded_ports.iter().enumerate().any(|(i, &open)| {
            open && self
                .devices
                .iter()
                .any(|d| d.port == Some(i as u8) && matches!(d.id, DeviceId::Adapter(_)))
        })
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
        self.offline_phob_open = true;
    }

    #[cfg(test)]
    pub(crate) fn expand_port_for_test(
        &mut self,
        port: usize,
        bindings_open: bool,
        phob_open: bool,
    ) {
        self.initialized_expand = true;
        self.expanded_ports[port] = true;
        self.bindings_open[port] = bindings_open;
        if phob_open {
            self.phob_open[port] = true;
        }
    }

    /// Whether any expanded port currently displays `id`'s inspector.
    fn device_is_visible(&self, id: &DeviceId) -> bool {
        self.devices.iter().any(|d| {
            d.id == *id
                && d.port
                    .is_some_and(|p| self.expanded_ports.get(usize::from(p)) == Some(&true))
        })
    }

    /// Sets a port's expanded state, cancelling any `Rebind…` capture whose device is no longer
    /// visible on an expanded port.
    fn set_port_expanded(&mut self, port: usize, expanded: bool) {
        self.expanded_ports[port] = expanded;
        if !expanded {
            self.bindings_open[port] = false;
        }
        if self
            .capture
            .as_ref()
            .is_some_and(|c| !self.device_is_visible(&c.device))
        {
            self.stop();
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

    /// Lays out the uniform 540 pt Controllers tab: compact adapter status strip at top, then 4
    /// vertically stacked collapsible port cards (`P1`–`P4`) with device-adaptive settings,
    /// always-visible live GCN stick/trigger diagnostics, a prominent Bindings & Rebind bar, and
    /// a tucked-away Software PhobGCC drawer.
    pub fn show(&mut self, ui: &mut egui::Ui, config: &mut Config, phob: &mut PhobPanel) {
        self.take(config);
        // The devices come and go while the tab shows; Rebind… waits on presses.
        let every = if self.capture.is_some() { 30 } else { 250 };
        ui.ctx().request_repaint_after(Duration::from_millis(every));

        // On first visit, auto-expand the first assigned port (typically Port 1) so its live
        // diagnostics and controls are immediately visible without opening all 4 ports.
        if !self.initialized_expand && !self.devices.is_empty() {
            self.initialized_expand = true;
            if let Some(first) = (0..4u8).find(|&p| self.devices.iter().any(|d| d.port == Some(p)))
            {
                self.expanded_ports[usize::from(first)] = true;
            }
        }

        ui.add_space(6.0);
        self.show_adapter_bar(ui, phob);
        ui.add_space(8.0);

        for p in 0..4u8 {
            self.show_port_card(ui, config, phob, p);
            ui.add_space(6.0);
        }

        if self
            .capture
            .as_ref()
            .is_some_and(|c| !self.device_is_visible(&c.device))
        {
            self.stop();
        }
    }

    /// Compact top GameCube Adapter status strip, with offline Software PhobGCC access when no
    /// adapter is plugged in.
    fn show_adapter_bar(&mut self, ui: &mut egui::Ui, phob: &mut PhobPanel) {
        let stick_live = self.phob_stick_live();
        let adapter_info = self
            .adapter
            .as_deref()
            .filter(|a| a.report_time().is_some())
            .map(|a| (a.rate(), (0..4).filter(|&p| a.plugged(p)).count()));

        egui::Frame::group(ui.style())
            .fill(ui.visuals().faint_bg_color)
            .inner_margin(egui::Margin::symmetric(10, 6))
            .corner_radius(6.0)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if let Some((rate, plugged_count)) = adapter_info {
                    ui.horizontal(|ui| {
                        draw_status_dot(ui, egui::Color32::from_rgb(0x40, 0xC8, 0x60), true);
                        ui.strong(Text::AdapterLabel.get());
                        if let Some(r) = rate {
                            let hz = Text::AdapterRateHz.with(&[("n", &(r.round() as u32))]);
                            let resp = ui.weak(hz);
                            if let (_, Some(stock)) = rate_lines(r) {
                                with_help(ui, resp, stock);
                            }
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if plugged_count > 0 {
                                ui.weak(
                                    egui::RichText::new(format!("{plugged_count} / 4")).small(),
                                );
                            }
                        });
                    });
                    if let Some(r) = rate
                        && let (_, Some(stock)) = rate_lines(r)
                    {
                        ui.add_space(2.0);
                        ui.weak(egui::RichText::new(stock).small());
                    }
                    if stick_live {
                        ui.add_space(2.0);
                        ui.weak(egui::RichText::new(Text::PhobStickNavHint.get()).small());
                    }
                } else {
                    ui.horizontal(|ui| {
                        draw_status_dot(ui, ui.visuals().weak_text_color(), false);
                        ui.weak(Text::AdapterNotDetected.get());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let btn_label = if self.offline_phob_open {
                                Text::HideOfflinePhob.get()
                            } else {
                                Text::OfflinePhobProfiles.get()
                            };
                            if ui.button(btn_label).clicked() {
                                self.offline_phob_open = !self.offline_phob_open;
                            }
                        });
                    });
                    if self.offline_phob_open {
                        ui.add_space(6.0);
                        ui.separator();
                        ui.add_space(4.0);
                        let hint = if cfg!(windows) {
                            Text::AdapterSetupWindows
                        } else if cfg!(target_os = "linux") {
                            Text::AdapterSetupLinux
                        } else {
                            Text::AdapterSetupMacos
                        };
                        ui.weak(egui::RichText::new(hint.get()).small());
                        ui.add_space(6.0);
                        phob.show_offline(ui);
                    }
                }
            });
    }

    /// One vertically stacked collapsible Port Card (`P1`–`P4`) with an inline device dropdown
    /// and device-adaptive settings body.
    fn show_port_card(
        &mut self,
        ui: &mut egui::Ui,
        config: &mut Config,
        phob: &mut PhobPanel,
        p: u8,
    ) {
        let i = usize::from(p);
        let assigned: Vec<DeviceInfo> = self
            .devices
            .iter()
            .filter(|d| d.port == Some(p))
            .cloned()
            .collect();
        let has_assigned = !assigned.is_empty();
        let any_connected = assigned.iter().any(|d| d.connected);
        let is_open = has_assigned && self.expanded_ports[i];

        let dot_color = if !has_assigned {
            ui.visuals().weak_text_color()
        } else if any_connected {
            egui::Color32::from_rgb(0x40, 0xC8, 0x60)
        } else {
            ui.visuals().warn_fg_color
        };

        let dropdown_label = if !has_assigned {
            Text::ControllersNone.get().to_owned()
        } else {
            assigned
                .iter()
                .map(short_device_name)
                .collect::<Vec<_>>()
                .join(" + ")
        };

        // Compact muted subtitle shown on the collapsed header (e.g. active PhobGCC profile or
        // Box layout) so the player can tell at a glance without expanding.
        let subtitle: Option<String> = assigned.first().and_then(|d| match d.id {
            DeviceId::Adapter(n) if phob.is_on(usize::from(n)) => {
                Some(Text::PhobSummaryOn.with(&[("profile", &phob.profile_name(usize::from(n)))]))
            }
            _ if config.box_layout(&d.id).is_some() => Some(Text::LayoutBox.get().to_owned()),
            _ => None,
        });

        let stroke = if is_open {
            egui::Stroke::new(1.0, ui.visuals().selection.stroke.color.gamma_multiply(0.8))
        } else {
            ui.visuals().widgets.noninteractive.bg_stroke
        };
        let fill = if is_open {
            ui.visuals().faint_bg_color
        } else {
            ui.visuals().faint_bg_color.gamma_multiply(0.7)
        };

        let mut toggled = false;
        let mut combo_rect = egui::Rect::NOTHING;
        let frame_resp = egui::Frame::group(ui.style())
            .fill(fill)
            .stroke(stroke)
            .inner_margin(egui::Margin::symmetric(10, 7))
            .corner_radius(6.0)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let card_help = Text::PortCardHelp.with(&[("n", &(p + 1))]);
                let assign_help = Text::PortAssignHelp.with(&[("n", &(p + 1))]);

                // Single-line header: full left region up to the device dropdown toggles expand/
                // collapse on click (not just the chevron), while the right-aligned ComboBox
                // independently chooses the port's device.
                let combo_w = 184.0;
                let row_w = ui.available_width();
                let toggle_w = (row_w - combo_w - 8.0).max(80.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let badge = Text::QuickPort.with(&[("n", &(p + 1))]);
                    let sense = if has_assigned {
                        egui::Sense::click()
                    } else {
                        egui::Sense::hover()
                    };
                    let (toggle_rect, toggle_resp) =
                        ui.allocate_exact_size(egui::vec2(toggle_w, 22.0), sense);
                    if has_assigned {
                        toggle_resp.widget_info(|| {
                            egui::WidgetInfo::selected(
                                egui::WidgetType::SelectableLabel,
                                ui.is_enabled(),
                                is_open,
                                badge.as_str(),
                            )
                        });
                        if toggle_resp.hovered() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            ui.painter().rect_filled(
                                toggle_rect.expand2(egui::vec2(4.0, 2.0)),
                                4.0,
                                ui.visuals().widgets.hovered.bg_fill.gamma_multiply(0.35),
                            );
                        }
                        if with_help(ui, toggle_resp, &card_help).clicked() {
                            toggled = true;
                        }
                    }

                    // Paint chevron, status dot, colored P1..P4 badge, and optional subtitle
                    // inside the clickable header strip.
                    ui.scope_builder(
                        egui::UiBuilder::new()
                            .max_rect(toggle_rect)
                            .layout(egui::Layout::left_to_right(egui::Align::Center)),
                        |ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            if has_assigned {
                                let (tri_rect, _) = ui.allocate_exact_size(
                                    egui::vec2(14.0, 20.0),
                                    egui::Sense::hover(),
                                );
                                draw_chevron(
                                    ui,
                                    tri_rect.center(),
                                    is_open,
                                    ui.visuals().weak_text_color(),
                                );
                            } else {
                                ui.add_space(14.0);
                            }
                            draw_status_dot(ui, dot_color, has_assigned);
                            ui.label(egui::RichText::new(&badge).strong().color(PORT_COLORS[i]));
                            if let Some(sub) = &subtitle {
                                ui.add(
                                    egui::Label::new(egui::RichText::new(sub).weak().small())
                                        .truncate(),
                                );
                            }
                        },
                    );

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let mut pick: Option<Option<DeviceId>> = None;
                        let r = egui::ComboBox::from_id_salt(("port-card", p))
                            .selected_text(&dropdown_label)
                            .width(combo_w)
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
                        combo_rect = r.response.rect;
                        with_help(ui, r.response, &assign_help);
                        if let Some(pick) = pick {
                            config.choose(&self.devices, p, pick.as_ref());
                            let now_assigned = pick.is_some();
                            self.set_port_expanded(i, now_assigned);
                            toggled = false;
                        }
                    });
                });

                if is_open {
                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(6.0);
                    for (idx, d) in assigned.iter().enumerate() {
                        if idx > 0 {
                            ui.add_space(8.0);
                            ui.separator();
                            ui.add_space(6.0);
                        }
                        self.show_device_panel(ui, config, phob, d, i);
                    }
                }
            });

        // Also allow clicking the card's outer padding around the header (or anywhere on a
        // collapsed card outside the device dropdown) to expand/collapse.
        if !toggled && has_assigned && !ui.ctx().any_popup_open() {
            let header_band = if is_open {
                egui::Rect::from_min_max(
                    frame_resp.response.rect.min,
                    egui::pos2(
                        frame_resp.response.rect.max.x,
                        (combo_rect.max.y + 7.0).min(frame_resp.response.rect.max.y),
                    ),
                )
            } else {
                frame_resp.response.rect
            };
            let clicked_padding = ui.input(|inp| {
                inp.pointer.primary_clicked()
                    && inp
                        .pointer
                        .interact_pos()
                        .is_some_and(|pos| header_band.contains(pos) && !combo_rect.contains(pos))
            });
            if clicked_padding {
                toggled = true;
            }
        }
        if toggled {
            self.set_port_expanded(i, !is_open);
        }
    }

    /// Device-adaptive settings body shown inside an expanded Port Card.
    fn show_device_panel(
        &mut self,
        ui: &mut egui::Ui,
        config: &mut Config,
        phob: &mut PhobPanel,
        d: &DeviceInfo,
        port_idx: usize,
    ) {
        let keys = config.box_layout(&d.id).cloned();
        let rebound = match &keys {
            Some(k) => *k != BoxKeys::default(),
            None => config.bindings.iter().any(|b| b.0 == d.id),
        };

        // GameCube adapter port: always-visible live stick & trigger diagnostics when connected.
        if let DeviceId::Adapter(n) = d.id {
            let adapter = self
                .adapter
                .as_deref()
                .filter(|a| a.report_time().is_some());
            if let Some(a) = adapter {
                phob.show_diagnostics(ui, usize::from(n), a);
            } else {
                let hint = if cfg!(windows) {
                    Text::AdapterSetupWindows
                } else if cfg!(target_os = "linux") {
                    Text::AdapterSetupLinux
                } else {
                    Text::AdapterSetupMacos
                };
                ui.weak(egui::RichText::new(hint.get()).small());
            }
            ui.add_space(6.0);
        }

        // Device-specific options (box USB controller, keyboard layout, exact mode).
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
            ui.add_space(4.0);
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
            ui.add_space(4.0);
        }
        if keys.is_some() {
            melee_options(ui, config, &d.id);
            ui.add_space(4.0);
        }
        if config.can_be_exact(&d.id) {
            let mut exact = config.is_exact(&d.id);
            let r = ui.checkbox(&mut exact, Text::Exact.get());
            if with_help(ui, r, Text::ExactLine.get()).changed() {
                config.set_exact(&d.id, exact);
            }
            ui.add_space(4.0);
        }

        // Prominent framed Bindings & Rebind bar (shared across every device type).
        self.show_bindings_section(ui, config, d, port_idx, keys.as_ref(), rebound);

        // Tucked-away Software PhobGCC drawer for GameCube adapter ports.
        if let DeviceId::Adapter(n) = d.id {
            let adapter_idx = usize::from(n);
            let phob_open = self.phob_open[adapter_idx];
            ui.add_space(6.0);
            egui::Frame::group(ui.style())
                .fill(ui.visuals().extreme_bg_color.gamma_multiply(0.5))
                .inner_margin(egui::Margin::symmetric(10, 7))
                .corner_radius(6.0)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let summary = if phob.is_on(adapter_idx) {
                            Text::PhobSummaryOn
                                .with(&[("profile", &phob.profile_name(adapter_idx))])
                        } else {
                            Text::PhobSummaryOff.get().to_owned()
                        };
                        ui.strong(summary);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let btn_label = if phob_open {
                                Text::ClosePhob.get()
                            } else {
                                Text::ConfigurePhob.get()
                            };
                            let r = ui.button(btn_label);
                            if with_help(ui, r, Text::AdapterAndPhobHelp.get()).clicked() {
                                self.phob_open[adapter_idx] = !phob_open;
                            }
                        });
                    });
                    if self.phob_open[adapter_idx] {
                        ui.add_space(6.0);
                        ui.separator();
                        ui.add_space(6.0);
                        let adapter = self
                            .adapter
                            .as_deref()
                            .filter(|a| a.report_time().is_some());
                        phob.show_software_phob(ui, adapter_idx, adapter);
                    }
                });
        }
    }

    /// Prominent framed Bindings bar with highlighted `Rebind…`, `Reset to default`, active
    /// capture prompt, and a toggleable 2-pair full-width binding table.
    fn show_bindings_section(
        &mut self,
        ui: &mut egui::Ui,
        config: &mut Config,
        d: &DeviceInfo,
        port_idx: usize,
        keys: Option<&BoxKeys>,
        rebound: bool,
    ) {
        let idle = self.capture.is_none();
        let title = if keys.is_some() {
            Text::BoxKeys.get()
        } else {
            Text::Bindings.get()
        };
        let open = self.bindings_open[port_idx];

        egui::Frame::group(ui.style())
            .fill(ui.visuals().extreme_bg_color.gamma_multiply(0.5))
            .inner_margin(egui::Margin::symmetric(10, 7))
            .corner_radius(6.0)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.strong(title);
                    ui.add_space(4.0);
                    let rebind_enabled = idle && d.connected;
                    let mut rebind_btn = egui::Button::new(
                        egui::RichText::new(Text::Rebind.get()).color(if rebind_enabled {
                            egui::Color32::WHITE
                        } else {
                            ui.visuals().weak_text_color()
                        }),
                    );
                    if rebind_enabled {
                        rebind_btn = rebind_btn.fill(ui.visuals().selection.bg_fill);
                    }
                    if ui.add_enabled(rebind_enabled, rebind_btn).clicked() {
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
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let toggle_label = if open {
                            Text::HideBindings.get()
                        } else {
                            Text::ViewBindings.get()
                        };
                        if ui.button(toggle_label).clicked() {
                            self.bindings_open[port_idx] = !open;
                        }
                    });
                });

                if let Some(c) = &self.capture
                    && c.device == d.id
                {
                    let prompt = if c.boxed {
                        press_box(box_buttons()[c.at])
                    } else {
                        press(Target::ALL[c.at])
                    };
                    ui.add_space(6.0);
                    egui::Frame::group(ui.style())
                        .stroke(egui::Stroke::new(1.0, ui.visuals().selection.stroke.color))
                        .inner_margin(8.0)
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(prompt);
                            ui.weak(Text::RebindStep.with(&[("n", &(c.at + 1)), ("of", &c.len())]));
                        });
                }

                if self.bindings_open[port_idx] {
                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(4.0);
                    let pairs: Vec<(String, String)> = if let Some(keys) = keys {
                        box_buttons()
                            .iter()
                            .map(|&b| {
                                (
                                    box_function(b).to_owned(),
                                    keys.get(b).map_or_else(
                                        || Text::ControllersNone.get().to_owned(),
                                        key_name,
                                    ),
                                )
                            })
                            .collect()
                    } else {
                        let b = config.bindings(&d.id);
                        Target::ALL
                            .iter()
                            .map(|&t| {
                                (
                                    target_name(t).to_owned(),
                                    b.get(t).map_or_else(
                                        || Text::ControllersNone.get().to_owned(),
                                        source_name,
                                    ),
                                )
                            })
                            .collect()
                    };
                    let half = pairs.len().div_ceil(2);
                    let avail = ui.available_width();
                    let col_w = ((avail - 16.0) / 2.0).max(160.0);
                    let id_salt = if keys.is_some() {
                        ("box-key-grid", d.id.key())
                    } else {
                        ("binding-grid", d.id.key())
                    };
                    egui::Grid::new(id_salt)
                        .num_columns(2)
                        .spacing([16.0, 3.0])
                        .striped(true)
                        .show(ui, |ui| {
                            for row in 0..half {
                                for pair in [pairs.get(row), pairs.get(row + half)] {
                                    ui.allocate_ui_with_layout(
                                        egui::vec2(col_w, 0.0),
                                        egui::Layout::left_to_right(egui::Align::Center),
                                        |ui| {
                                            ui.set_width(col_w);
                                            if let Some((label, bound)) = pair {
                                                ui.weak(egui::RichText::new(label).small());
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(
                                                        egui::Align::Center,
                                                    ),
                                                    |ui| {
                                                        ui.add(
                                                            egui::Label::new(
                                                                egui::RichText::new(bound).small(),
                                                            )
                                                            .truncate(),
                                                        );
                                                    },
                                                );
                                            }
                                        },
                                    );
                                }
                                ui.end_row();
                            }
                        });
                }
            });
    }
}

/// Draws a crisp vector chevron (`▸` collapsed, `▾` expanded) without relying on font glyphs.
fn draw_chevron(ui: &mut egui::Ui, center: egui::Pos2, open: bool, color: egui::Color32) {
    let pts = if open {
        vec![
            center + egui::vec2(-4.0, -2.5),
            center + egui::vec2(4.0, -2.5),
            center + egui::vec2(0.0, 3.0),
        ]
    } else {
        vec![
            center + egui::vec2(-2.5, -4.0),
            center + egui::vec2(-2.5, 4.0),
            center + egui::vec2(3.0, 0.0),
        ]
    };
    ui.painter()
        .add(egui::Shape::convex_polygon(pts, color, egui::Stroke::NONE));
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

    /// Collapsing a port cancels Rebind… capture for its device, while expanding another port
    /// simultaneously keeps capture active.
    #[test]
    fn collapsing_port_cancels_rebind_capture() {
        let mut c = Controllers {
            devices: vec![keyboard()],
            ..Controllers::default()
        };
        c.set_port_expanded(0, true);
        c.capture = Some(Capture::new(DeviceId::Keyboard, false));
        assert_eq!(c.capturing(), Some(&DeviceId::Keyboard));

        // Expanding a second port keeps Port 1's capture active (multiple ports allowed).
        c.set_port_expanded(1, true);
        assert_eq!(c.capturing(), Some(&DeviceId::Keyboard));
        assert!(c.expanded_ports[0] && c.expanded_ports[1]);

        // Collapsing Port 1 cancels its capture.
        c.set_port_expanded(0, false);
        assert!(c.capturing().is_none());
    }

    /// Clicking anywhere on a port card's header outside the device dropdown expands and
    /// collapses the card (not just the small chevron).
    #[test]
    fn clicking_port_card_header_body_toggles_expansion() {
        let mut c = Controllers {
            devices: vec![keyboard()],
            initialized_expand: true,
            ..Controllers::default()
        };
        let mut config = Config::default();
        let mut phob = PhobPanel::default();
        let ctx = crate::ui::context();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(540.0, 600.0));

        let run = |c: &mut Controllers,
                   config: &mut Config,
                   phob: &mut PhobPanel,
                   events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(screen),
                events,
                ..Default::default()
            };
            ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    c.show(ui, config, phob);
                });
            })
        };

        // Initial pass: Port 1 is collapsed.
        let out = run(&mut c, &mut config, &mut phob, Vec::new());
        assert!(!c.expanded_ports[0]);

        let click_at = |pos: egui::Pos2| {
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ]
        };

        // Locate the exact Port 1 header y-center and click in the blank middle (well away from
        // the chevron on the left and the 184 pt device dropdown on the right).
        let mut header_mid = egui::pos2(200.0, 62.0);
        if let Some(p1_rect) = out.shapes.iter().find_map(|cs| match &cs.shape {
            egui::epaint::Shape::Text(t) if t.galley.text() == "P1" => {
                Some(egui::Rect::from_min_size(t.pos, t.galley.size()))
            }
            _ => None,
        }) {
            header_mid = egui::pos2(200.0, p1_rect.center().y);
        }

        // First click on empty header space expands Port 1.
        let _ = run(&mut c, &mut config, &mut phob, click_at(header_mid));
        assert!(
            c.expanded_ports[0],
            "clicking middle of Port 1 card header at {header_mid:?} must expand it"
        );

        // Second click on empty header space collapses Port 1.
        let _ = run(&mut c, &mut config, &mut phob, click_at(header_mid));
        assert!(
            !c.expanded_ports[0],
            "clicking middle of expanded Port 1 card header at {header_mid:?} must collapse it"
        );
    }
}
