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

/// How long a single click-to-rebind waits for an input before cancelling automatically.
pub const WAIT: Duration = Duration::from_secs(3);

/// Standard GameCube binding groups shown in the 2-column interactive bindings panel.
const STANDARD_BUTTONS: [Target; 6] = [
    Target::A,
    Target::B,
    Target::X,
    Target::Y,
    Target::Z,
    Target::Start,
];
const STANDARD_TRIGGERS: [Target; 4] = [
    Target::LAnalog,
    Target::LClick,
    Target::RAnalog,
    Target::RClick,
];
const STANDARD_MODIFIER: [Target; 1] = [Target::Modifier];
const STANDARD_STICK: [Target; 4] = [
    Target::StickUp,
    Target::StickDown,
    Target::StickLeft,
    Target::StickRight,
];
const STANDARD_CSTICK: [Target; 4] = [Target::CUp, Target::CDown, Target::CLeft, Target::CRight];
const STANDARD_DPAD_LEFT: [Target; 2] = [Target::DUp, Target::DDown];
const STANDARD_DPAD_RIGHT: [Target; 2] = [Target::DLeft, Target::DRight];

/// Box-layout button groups shown in the 2-column interactive bindings panel.
const BOX_LEFT_HAND: [haybox::Button; 9] = [
    haybox::Button::Lf3, // Left
    haybox::Button::Lf2, // Down
    haybox::Button::Lf1, // Right
    haybox::Button::Lf4, // L
    haybox::Button::Lt1, // Mod X
    haybox::Button::Lt2, // Mod Y
    haybox::Button::Mb1, // Start
    haybox::Button::Mb3, // D-pad left
    haybox::Button::Mb2, // D-pad right
];
const BOX_RIGHT_HAND: [haybox::Button; 9] = [
    haybox::Button::Rt1, // A
    haybox::Button::Rf1, // B
    haybox::Button::Rf2, // X
    haybox::Button::Rf6, // Y
    haybox::Button::Rf3, // Z
    haybox::Button::Rf5, // R
    haybox::Button::Rf4, // Up
    haybox::Button::Rf7, // Light shield
    haybox::Button::Rf8, // Mid shield
];
const BOX_CSTICK_LEFT: [haybox::Button; 2] = [
    haybox::Button::Rt4, // C-up
    haybox::Button::Rt2, // C-down
];
const BOX_CSTICK_RIGHT: [haybox::Button; 2] = [
    haybox::Button::Rt3, // C-left
    haybox::Button::Rt5, // C-right
];

/// Compact row label for a standard target inside its named section (e.g. `Up` under `Control
/// stick`, `Half stick` under `Modifier`).
fn grouped_target_label(t: Target) -> &'static str {
    match t {
        Target::StickUp | Target::CUp | Target::DUp => Text::BoxUp.get(),
        Target::StickDown | Target::CDown | Target::DDown => Text::BoxDown.get(),
        Target::StickLeft | Target::CLeft | Target::DLeft => Text::BoxLeft.get(),
        Target::StickRight | Target::CRight | Target::DRight => Text::BoxRight.get(),
        Target::Modifier => Text::BindingsHalfStick.get(),
        _ => target_name(t),
    }
}

/// Compact row label for a box button inside its named section (`Up`/`Down`/`Left`/`Right` under
/// `C-stick`).
fn grouped_box_label(b: haybox::Button) -> &'static str {
    match b {
        haybox::Button::Rt4 => Text::BoxUp.get(),
        haybox::Button::Rt2 => Text::BoxDown.get(),
        haybox::Button::Rt3 => Text::BoxLeft.get(),
        haybox::Button::Rt5 => Text::BoxRight.get(),
        _ => box_function(b),
    }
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
    /// Which single Melee port (P1–P4) is currently expanded (accordion: at most one at a time).
    expanded_port: Option<usize>,
    /// Whether the initial auto-expand of the first assigned port has run.
    initialized_expand: bool,
    /// Which ports currently have the bindings table expanded.
    bindings_open: [bool; 4],
    /// Which GameCube adapter ports (0..4) have their Software PhobGCC drawer expanded.
    phob_open: [bool; 4],
    /// Whether the offline Software PhobGCC profile editor is expanded when no adapter is found.
    offline_phob_open: bool,
}

/// Which single target is currently awaiting a click-to-rebind press.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CaptureTarget {
    Standard(Target),
    Box(haybox::Button),
}

/// Single-target click-to-rebind capture running (times out after [`WAIT`] or cancels on Esc).
struct Capture {
    device: DeviceId,
    target: CaptureTarget,
    since: Instant,
    /// What the device held at the last offer (none before the first): only a new press binds.
    held: Option<Vec<Source>>,
    /// The input pressed for `target`, committed on the next frame.
    pressed: Option<Source>,
}

impl Capture {
    fn new(device: DeviceId, target: CaptureTarget) -> Capture {
        Capture {
            device,
            target,
            since: Instant::now(),
            held: None,
            pressed: None,
        }
    }

    fn expired(&self) -> bool {
        self.since.elapsed() >= WAIT
    }

    fn remaining_secs(&self) -> u32 {
        WAIT.saturating_sub(self.since.elapsed())
            .as_secs_f32()
            .ceil()
            .clamp(1.0, WAIT.as_secs() as f32) as u32
    }
}

impl Controllers {
    /// The device currently awaiting a rebind press, if any.
    pub fn capturing(&self) -> Option<&DeviceId> {
        self.capture.as_ref().map(|c| &c.device)
    }

    /// Returns the device currently capturing if it has not yet recorded its initial held-input
    /// baseline, so the caller can snapshot held inputs immediately on the click frame.
    pub fn needs_baseline(&self) -> Option<DeviceId> {
        self.capture
            .as_ref()
            .filter(|c| c.held.is_none())
            .map(|c| c.device.clone())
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
        self.expanded_port.is_some_and(|i| {
            self.devices
                .iter()
                .any(|d| d.port == Some(i as u8) && matches!(d.id, DeviceId::Adapter(_)))
        })
    }

    /// What the device being rebound holds now: an input it didn't hold at the last offer binds
    /// the target clicked. What was already held when capture started binds nothing.
    pub fn offer(&mut self, held: Vec<Source>) {
        let Some(c) = &mut self.capture else { return };
        if c.pressed.is_some() {
            return;
        }
        if c.expired() {
            self.capture = None;
            return;
        }
        if let Some(before) = &c.held {
            let new: Vec<Source> = held
                .iter()
                .filter(|s| !before.contains(s))
                .cloned()
                .collect();
            if let CaptureTarget::Standard(target) = c.target {
                c.pressed = bindings::pick(target, &new);
            }
        }
        c.held = Some(held);
    }

    /// A key pressed in the window while the panel is open: binds the target clicked when the
    /// keyboard is being rebound. True when it was taken.
    pub fn key(&mut self, name: &str) -> bool {
        match &mut self.capture {
            Some(c) if c.pressed.is_some() => false,
            Some(c) if c.expired() => {
                self.capture = None;
                false
            }
            Some(c) if c.device == DeviceId::Keyboard => {
                c.pressed = Some(Source::Key(name.to_owned()));
                true
            }
            _ => false,
        }
    }

    /// Esc: cancels the active single-binding capture without changing the binding.
    pub fn skip(&mut self) {
        self.capture = None;
    }

    /// Stops any active rebind capture (panel closed, tab changed, or port/bindings collapsed).
    pub fn stop(&mut self) {
        self.capture = None;
    }

    #[cfg(test)]
    pub(crate) fn start_capture_for_test(&mut self, device: DeviceId) {
        self.capture = Some(Capture::new(device, CaptureTarget::Standard(Target::A)));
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
        self.set_port_expanded(port, true);
        self.bindings_open[port] = bindings_open;
        if phob_open {
            self.phob_open[port] = true;
        }
    }

    /// Whether the currently expanded port shows `id`'s interactive bindings table.
    fn device_bindings_visible(&self, id: &DeviceId) -> bool {
        self.devices.iter().any(|d| {
            d.id == *id
                && d.port.is_some_and(|p| {
                    let idx = usize::from(p);
                    self.expanded_port == Some(idx) && self.bindings_open.get(idx) == Some(&true)
                })
        })
    }

    /// Sets a port's expanded state (accordion: expanding one port collapses any other open port),
    /// cancelling any rebind capture whose device is no longer visible.
    fn set_port_expanded(&mut self, port: usize, expanded: bool) {
        if expanded {
            if let Some(prev) = self.expanded_port
                && prev != port
            {
                self.bindings_open[prev] = false;
            }
            self.expanded_port = Some(port);
        } else if self.expanded_port == Some(port) {
            self.expanded_port = None;
            self.bindings_open[port] = false;
        }
        if self
            .capture
            .as_ref()
            .is_some_and(|c| !self.device_bindings_visible(&c.device))
        {
            self.stop();
        }
    }

    /// Commits a captured single-target press (swapping on collision), or cancels if [`WAIT`]
    /// elapsed without input.
    fn take(&mut self, config: &mut Config) {
        let Some(c) = &mut self.capture else { return };
        if !self.devices.iter().any(|d| d.id == c.device && d.connected) {
            self.capture = None;
            return;
        }
        if let Some(s) = c.pressed.take() {
            match c.target {
                CaptureTarget::Box(btn) => {
                    if let (Source::Key(k), Some(mut keys)) =
                        (s, config.box_layout(&c.device).cloned())
                    {
                        keys.rebind_swap(btn, k);
                        config.set_box_layout(&c.device, Some(keys));
                    }
                }
                CaptureTarget::Standard(target) => {
                    let mut b = config.bindings(&c.device);
                    b.rebind_swap(target, s);
                    config.set_bindings(&c.device, b);
                }
            }
            self.capture = None;
        } else if c.expired() {
            self.capture = None;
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
                self.expanded_port = Some(usize::from(first));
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
            .is_some_and(|c| !self.device_bindings_visible(&c.device))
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
        let is_open = has_assigned && self.expanded_port == Some(i);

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
        // collapsed card outside the device dropdown) to expand/collapse, honoring clip rects,
        // disabled state, and foreground layer occlusion.
        if !toggled && has_assigned && ui.is_enabled() && !ui.ctx().any_popup_open() {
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
            let visible_band = header_band.intersect(ui.clip_rect());
            let clicked_padding = visible_band.is_positive()
                && ui.rect_contains_pointer(visible_band)
                && ui.input(|inp| {
                    inp.pointer.primary_clicked()
                        && inp.pointer.interact_pos().is_some_and(|pos| {
                            visible_band.contains(pos) && !combo_rect.contains(pos)
                        })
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

    /// Prominent framed Bindings bar: `Rebind…` opens the grouped 2-column interactive keycap
    /// table where clicking any individual binding waits 3 seconds for one input (swapping on
    /// collision), and right-clicking clears it.
    fn show_bindings_section(
        &mut self,
        ui: &mut egui::Ui,
        config: &mut Config,
        d: &DeviceInfo,
        port_idx: usize,
        keys: Option<&BoxKeys>,
        rebound: bool,
    ) {
        let title = if keys.is_some() {
            Text::BoxKeys.get()
        } else {
            Text::Bindings.get()
        };
        let open = self.bindings_open[port_idx];
        let mut toggled = false;
        let mut header_row_rect = egui::Rect::NOTHING;
        let mut reset_rect = egui::Rect::NOTHING;

        let frame_resp = egui::Frame::group(ui.style())
            .fill(egui::Color32::from_rgb(0x11, 0x13, 0x18))
            .stroke(egui::Stroke::new(
                1.0,
                egui::Color32::from_rgb(0x2D, 0x32, 0x3B),
            ))
            .inner_margin(egui::Margin::symmetric(12, 8))
            .corner_radius(6.0)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                header_row_rect = ui
                    .horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(title)
                                .strong()
                                .color(egui::Color32::from_rgb(0xEE, 0xF1, 0xF6)),
                        );
                        ui.add_space(4.0);
                        let toggle_clicked = ui
                            .scope(|ui| {
                                style_header_button(ui.visuals_mut(), !open);
                                let label = if open {
                                    Text::HideBindings.get()
                                } else {
                                    Text::Rebind.get()
                                };
                                ui.add(egui::Button::new(label).corner_radius(4.0))
                                    .clicked()
                            })
                            .inner;
                        if toggle_clicked {
                            toggled = true;
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let r = ui
                                .scope(|ui| {
                                    style_header_button(ui.visuals_mut(), false);
                                    ui.add_enabled(
                                        rebound,
                                        egui::Button::new(Text::ResetToDefault.get())
                                            .corner_radius(4.0),
                                    )
                                })
                                .inner;
                            reset_rect = r.rect;
                            if r.clicked() {
                                if self.capture.as_ref().is_some_and(|c| c.device == d.id) {
                                    self.stop();
                                }
                                if keys.is_some() {
                                    config.set_box_layout(&d.id, Some(BoxKeys::default()));
                                } else {
                                    config.set_bindings(&d.id, config.default_bindings(&d.id));
                                }
                            }
                        });
                    })
                    .response
                    .rect;

                if open {
                    ui.add_space(6.0);
                    paint_subtle_divider(ui, egui::Color32::from_rgb(0x25, 0x2A, 0x33));
                    ui.add_space(5.0);
                    ui.label(
                        egui::RichText::new(Text::RebindCancelHint.get())
                            .size(11.0)
                            .color(egui::Color32::from_rgb(0x84, 0x8D, 0x9B)),
                    );
                    ui.add_space(8.0);

                    let gutter = 20.0;
                    let col_w = ((ui.available_width() - gutter) / 2.0).max(160.0);
                    let mut row_ctx = BindingRowCtx {
                        device: &d.id,
                        connected: d.connected,
                        is_box: keys.is_some(),
                        capture: self.capture.as_ref(),
                        col_w,
                        start_capture: None,
                        cancel_capture: false,
                        clear_target: None,
                    };

                    if let Some(keys) = keys {
                        let show_box_group =
                            |ui: &mut egui::Ui,
                             heading: Option<&str>,
                             buttons: &[haybox::Button],
                             ctx: &mut BindingRowCtx<'_>| {
                                if let Some(h) = heading {
                                    show_binding_heading(ui, h);
                                }
                                for (idx, &b) in buttons.iter().enumerate() {
                                    if idx > 0 {
                                        ui.add_space(2.0);
                                    }
                                    let bound = keys.get(b);
                                    let bound_text = bound.map_or_else(
                                        || Text::ControllersNone.get().to_owned(),
                                        key_name,
                                    );
                                    ctx.show_row(
                                        ui,
                                        CaptureTarget::Box(b),
                                        grouped_box_label(b),
                                        box_function(b),
                                        &bound_text,
                                        bound.is_some(),
                                    );
                                }
                            };

                        show_two_columns(
                            ui,
                            col_w,
                            gutter,
                            &mut row_ctx,
                            |ui, ctx| {
                                show_box_group(
                                    ui,
                                    Some(Text::BindingsLeftHand.get()),
                                    &BOX_LEFT_HAND,
                                    ctx,
                                );
                            },
                            |ui, ctx| {
                                show_box_group(
                                    ui,
                                    Some(Text::BindingsRightHand.get()),
                                    &BOX_RIGHT_HAND,
                                    ctx,
                                );
                            },
                        );

                        ui.add_space(7.0);
                        paint_subtle_divider(ui, egui::Color32::from_rgb(0x1E, 0x23, 0x2C));
                        ui.add_space(7.0);

                        show_binding_heading(ui, Text::PhobCStick.get());
                        show_two_columns(
                            ui,
                            col_w,
                            gutter,
                            &mut row_ctx,
                            |ui, ctx| show_box_group(ui, None, &BOX_CSTICK_LEFT, ctx),
                            |ui, ctx| show_box_group(ui, None, &BOX_CSTICK_RIGHT, ctx),
                        );
                    } else {
                        let bindings = config.bindings(&d.id);
                        let show_std_group =
                            |ui: &mut egui::Ui,
                             heading: Option<&str>,
                             targets: &[Target],
                             ctx: &mut BindingRowCtx<'_>| {
                                if let Some(h) = heading {
                                    show_binding_heading(ui, h);
                                }
                                for (idx, &t) in targets.iter().enumerate() {
                                    if idx > 0 {
                                        ui.add_space(2.0);
                                    }
                                    let bound = bindings.get(t);
                                    let bound_text = bound.map_or_else(
                                        || Text::ControllersNone.get().to_owned(),
                                        source_name,
                                    );
                                    ctx.show_row(
                                        ui,
                                        CaptureTarget::Standard(t),
                                        grouped_target_label(t),
                                        target_name(t),
                                        &bound_text,
                                        bound.is_some(),
                                    );
                                }
                            };

                        // Top block: Buttons (left) | Triggers + Modifier (right).
                        show_two_columns(
                            ui,
                            col_w,
                            gutter,
                            &mut row_ctx,
                            |ui, ctx| {
                                show_std_group(
                                    ui,
                                    Some(Text::BindingsButtons.get()),
                                    &STANDARD_BUTTONS,
                                    ctx,
                                );
                            },
                            |ui, ctx| {
                                show_std_group(
                                    ui,
                                    Some(Text::PhobSectionTriggers.get()),
                                    &STANDARD_TRIGGERS,
                                    ctx,
                                );
                                ui.add_space(9.0);
                                show_std_group(
                                    ui,
                                    Some(Text::BindingsModifier.get()),
                                    &STANDARD_MODIFIER,
                                    ctx,
                                );
                            },
                        );

                        ui.add_space(7.0);
                        paint_subtle_divider(ui, egui::Color32::from_rgb(0x1E, 0x23, 0x2C));
                        ui.add_space(7.0);

                        // Middle block: Control stick (left) | C-stick (right).
                        show_two_columns(
                            ui,
                            col_w,
                            gutter,
                            &mut row_ctx,
                            |ui, ctx| {
                                show_std_group(
                                    ui,
                                    Some(Text::PhobControlStick.get()),
                                    &STANDARD_STICK,
                                    ctx,
                                );
                            },
                            |ui, ctx| {
                                show_std_group(
                                    ui,
                                    Some(Text::PhobCStick.get()),
                                    &STANDARD_CSTICK,
                                    ctx,
                                );
                            },
                        );

                        ui.add_space(7.0);
                        paint_subtle_divider(ui, egui::Color32::from_rgb(0x1E, 0x23, 0x2C));
                        ui.add_space(7.0);

                        // Bottom block: compact 2x2 D-Pad.
                        show_binding_heading(ui, Text::BindingsDPad.get());
                        show_two_columns(
                            ui,
                            col_w,
                            gutter,
                            &mut row_ctx,
                            |ui, ctx| show_std_group(ui, None, &STANDARD_DPAD_LEFT, ctx),
                            |ui, ctx| show_std_group(ui, None, &STANDARD_DPAD_RIGHT, ctx),
                        );
                    }

                    let BindingRowCtx {
                        start_capture,
                        cancel_capture,
                        clear_target,
                        ..
                    } = row_ctx;

                    if cancel_capture {
                        self.stop();
                    } else if let Some(target) = start_capture {
                        self.capture = Some(Capture::new(d.id.clone(), target));
                    } else if let Some(target) = clear_target {
                        if self
                            .capture
                            .as_ref()
                            .is_some_and(|c| c.device == d.id && c.target == target)
                        {
                            self.stop();
                        }
                        match target {
                            CaptureTarget::Box(btn) => {
                                if let Some(mut keys) = config.box_layout(&d.id).cloned() {
                                    keys.set(btn, None);
                                    config.set_box_layout(&d.id, Some(keys));
                                }
                            }
                            CaptureTarget::Standard(t) => {
                                let mut b = config.bindings(&d.id);
                                b.set(t, None);
                                config.set_bindings(&d.id, b);
                            }
                        }
                    }
                }
            });

        // Allow clicking anywhere on the Bindings header bar (outside Reset to default) to
        // expand/collapse the interactive binding table, honoring clip rects, disabled state, and
        // foreground layer occlusion.
        if !toggled && ui.is_enabled() && !ui.ctx().any_popup_open() {
            let header_band = if open {
                egui::Rect::from_min_max(
                    frame_resp.response.rect.min,
                    egui::pos2(
                        frame_resp.response.rect.max.x,
                        (header_row_rect.max.y + 8.0).min(frame_resp.response.rect.max.y),
                    ),
                )
            } else {
                frame_resp.response.rect
            };
            let visible_band = header_band.intersect(ui.clip_rect());
            let clicked_bar = visible_band.is_positive()
                && ui.rect_contains_pointer(visible_band)
                && ui.input(|inp| {
                    inp.pointer.primary_clicked()
                        && inp.pointer.interact_pos().is_some_and(|pos| {
                            visible_band.contains(pos) && !reset_rect.contains(pos)
                        })
                });
            if clicked_bar {
                toggled = true;
            }
        }
        if toggled {
            let next_open = !open;
            self.bindings_open[port_idx] = next_open;
            if !next_open && self.capture.as_ref().is_some_and(|c| c.device == d.id) {
                self.stop();
            }
        }
    }
}

/// Shared state while painting the interactive binding keycap rows for one device.
struct BindingRowCtx<'a> {
    device: &'a DeviceId,
    connected: bool,
    is_box: bool,
    capture: Option<&'a Capture>,
    col_w: f32,
    start_capture: Option<CaptureTarget>,
    cancel_capture: bool,
    clear_target: Option<CaptureTarget>,
}

impl BindingRowCtx<'_> {
    /// Renders one fixed-width binding row with left-aligned label and strictly right-aligned
    /// dark keycap button.
    fn show_row(
        &mut self,
        ui: &mut egui::Ui,
        target: CaptureTarget,
        label: &str,
        help_target: &str,
        bound: &str,
        is_bound: bool,
    ) {
        let active_secs = self
            .capture
            .filter(|c| c.device == *self.device && c.target == target)
            .map(Capture::remaining_secs);
        let pill_text = if let Some(s) = active_secs {
            let t = if self.is_box {
                Text::RebindWaitKey
            } else {
                Text::RebindWait
            };
            t.with(&[("s", &s)])
        } else {
            bound.to_owned()
        };

        let (row_rect, _) =
            ui.allocate_exact_size(egui::vec2(self.col_w, 23.0), egui::Sense::hover());
        let pill_w = 116.0_f32.min(self.col_w * 0.52);
        let label_rect = egui::Rect::from_min_max(
            row_rect.min,
            egui::pos2(
                (row_rect.max.x - pill_w - 8.0).max(row_rect.min.x + 24.0),
                row_rect.max.y,
            ),
        );
        let pill_rect = egui::Rect::from_min_size(
            egui::pos2(row_rect.max.x - pill_w, row_rect.center().y - 10.5),
            egui::vec2(pill_w, 21.0),
        );

        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(label_rect)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
            |ui| {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(label)
                            .size(12.0)
                            .color(egui::Color32::from_rgb(0xC2, 0xC8, 0xD2)),
                    )
                    .truncate(),
                );
            },
        );

        let resp = ui
            .scope_builder(
                egui::UiBuilder::new().max_rect(pill_rect).layout(
                    egui::Layout::centered_and_justified(egui::Direction::LeftToRight),
                ),
                |ui| {
                    style_keycap_visuals(ui.visuals_mut(), active_secs.is_some(), is_bound);
                    ui.add_enabled_ui(self.connected, |ui| {
                        let btn = egui::Button::new(egui::RichText::new(&pill_text).size(11.5))
                            .corner_radius(4.0)
                            .truncate();
                        ui.add_sized(pill_rect.size(), btn)
                    })
                    .inner
                },
            )
            .inner;

        let help = Text::RebindClickHelp.with(&[("target", &help_target)]);
        let resp = with_help(ui, resp, &help);
        if resp.clicked() {
            if active_secs.is_some() {
                self.cancel_capture = true;
            } else {
                self.start_capture = Some(target);
            }
        } else if resp.secondary_clicked() {
            self.clear_target = Some(target);
        }
    }
}

/// Renders a subtle uppercase section heading above a group of binding rows.
fn show_binding_heading(ui: &mut egui::Ui, heading: &str) {
    ui.label(
        egui::RichText::new(heading.to_uppercase())
            .size(10.0)
            .strong()
            .color(egui::Color32::from_rgb(0x78, 0x82, 0x94)),
    );
    ui.add_space(3.0);
}

/// Paints a crisp 1 px horizontal divider spanning the full available width.
fn paint_subtle_divider(ui: &mut egui::Ui, color: egui::Color32) {
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.0), egui::Sense::hover());
    ui.painter().line_segment(
        [
            egui::pos2(rect.left(), rect.center().y),
            egui::pos2(rect.right(), rect.center().y),
        ],
        egui::Stroke::new(1.0, color),
    );
}

/// Lays out two fixed-width vertical columns side by side with an exact gutter.
fn show_two_columns(
    ui: &mut egui::Ui,
    col_w: f32,
    gutter: f32,
    ctx: &mut BindingRowCtx<'_>,
    left: impl FnOnce(&mut egui::Ui, &mut BindingRowCtx<'_>),
    right: impl FnOnce(&mut egui::Ui, &mut BindingRowCtx<'_>),
) {
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.allocate_ui_with_layout(
            egui::vec2(col_w, 0.0),
            egui::Layout::top_down(egui::Align::LEFT),
            |ui| {
                ui.set_min_width(col_w);
                ui.set_max_width(col_w);
                ui.spacing_mut().item_spacing.y = 0.0;
                left(ui, ctx);
            },
        );
        ui.add_space(gutter);
        ui.allocate_ui_with_layout(
            egui::vec2(col_w, 0.0),
            egui::Layout::top_down(egui::Align::LEFT),
            |ui| {
                ui.set_min_width(col_w);
                ui.set_max_width(col_w);
                ui.spacing_mut().item_spacing.y = 0.0;
                right(ui, ctx);
            },
        );
    });
}

/// Applies the dark slate keycap palette (inactive, hover, active, listening, or unbound) to a
/// scoped widget visuals block.
fn style_keycap_visuals(v: &mut egui::Visuals, listening: bool, is_bound: bool) {
    v.widgets.hovered.expansion = 0.0;
    v.widgets.active.expansion = 0.0;
    if listening {
        let fill = egui::Color32::from_rgb(0x1B, 0x65, 0xA6);
        let fill_hi = egui::Color32::from_rgb(0x20, 0x74, 0xBD);
        let stroke = egui::Stroke::new(1.0, egui::Color32::from_rgb(0x59, 0xAE, 0xF7));
        let stroke_hi = egui::Stroke::new(1.0, egui::Color32::from_rgb(0x7C, 0xC0, 0xFA));
        let fg = egui::Stroke::new(1.0, egui::Color32::WHITE);
        v.widgets.inactive.bg_fill = fill;
        v.widgets.inactive.weak_bg_fill = fill;
        v.widgets.inactive.bg_stroke = stroke;
        v.widgets.inactive.fg_stroke = fg;
        v.widgets.hovered.bg_fill = fill_hi;
        v.widgets.hovered.weak_bg_fill = fill_hi;
        v.widgets.hovered.bg_stroke = stroke_hi;
        v.widgets.hovered.fg_stroke = fg;
        v.widgets.active.bg_fill = fill_hi;
        v.widgets.active.weak_bg_fill = fill_hi;
        v.widgets.active.bg_stroke = stroke_hi;
        v.widgets.active.fg_stroke = fg;
    } else if is_bound {
        let fill = egui::Color32::from_rgb(0x1B, 0x20, 0x29);
        let fill_hi = egui::Color32::from_rgb(0x25, 0x2C, 0x39);
        let fill_act = egui::Color32::from_rgb(0x2E, 0x37, 0x47);
        v.widgets.inactive.bg_fill = fill;
        v.widgets.inactive.weak_bg_fill = fill;
        v.widgets.inactive.bg_stroke =
            egui::Stroke::new(1.0, egui::Color32::from_rgb(0x3C, 0x45, 0x56));
        v.widgets.inactive.fg_stroke =
            egui::Stroke::new(1.0, egui::Color32::from_rgb(0xE6, 0xEB, 0xF2));
        v.widgets.hovered.bg_fill = fill_hi;
        v.widgets.hovered.weak_bg_fill = fill_hi;
        v.widgets.hovered.bg_stroke =
            egui::Stroke::new(1.0, egui::Color32::from_rgb(0x63, 0x73, 0x8F));
        v.widgets.hovered.fg_stroke = egui::Stroke::new(1.0, egui::Color32::WHITE);
        v.widgets.active.bg_fill = fill_act;
        v.widgets.active.weak_bg_fill = fill_act;
        v.widgets.active.bg_stroke =
            egui::Stroke::new(1.0, egui::Color32::from_rgb(0x7B, 0x8F, 0xAE));
        v.widgets.active.fg_stroke = egui::Stroke::new(1.0, egui::Color32::WHITE);
    } else {
        let fill = egui::Color32::from_rgb(0x14, 0x18, 0x20);
        let fill_hi = egui::Color32::from_rgb(0x1D, 0x23, 0x2E);
        let fill_act = egui::Color32::from_rgb(0x25, 0x2C, 0x39);
        v.widgets.inactive.bg_fill = fill;
        v.widgets.inactive.weak_bg_fill = fill;
        v.widgets.inactive.bg_stroke =
            egui::Stroke::new(1.0, egui::Color32::from_rgb(0x33, 0x3B, 0x49));
        v.widgets.inactive.fg_stroke =
            egui::Stroke::new(1.0, egui::Color32::from_rgb(0x6F, 0x78, 0x87));
        v.widgets.hovered.bg_fill = fill_hi;
        v.widgets.hovered.weak_bg_fill = fill_hi;
        v.widgets.hovered.bg_stroke =
            egui::Stroke::new(1.0, egui::Color32::from_rgb(0x54, 0x61, 0x78));
        v.widgets.hovered.fg_stroke =
            egui::Stroke::new(1.0, egui::Color32::from_rgb(0xB5, 0xBE, 0xCC));
        v.widgets.active.bg_fill = fill_act;
        v.widgets.active.weak_bg_fill = fill_act;
        v.widgets.active.bg_stroke =
            egui::Stroke::new(1.0, egui::Color32::from_rgb(0x63, 0x73, 0x8F));
        v.widgets.active.fg_stroke =
            egui::Stroke::new(1.0, egui::Color32::from_rgb(0xD6, 0xDB, 0xE3));
    }
}

/// Applies primary (accent blue `Rebind…`) or secondary (dark bordered `Hide bindings` / `Reset`)
/// button styling inside the Bindings header bar.
fn style_header_button(v: &mut egui::Visuals, primary: bool) {
    v.widgets.hovered.expansion = 0.0;
    v.widgets.active.expansion = 0.0;
    if primary {
        let fill = egui::Color32::from_rgb(0x1B, 0x65, 0xA6);
        let fill_hi = egui::Color32::from_rgb(0x21, 0x74, 0xBD);
        let stroke = egui::Stroke::new(1.0, egui::Color32::from_rgb(0x3D, 0x8E, 0xD0));
        let fg = egui::Stroke::new(1.0, egui::Color32::WHITE);
        v.widgets.inactive.bg_fill = fill;
        v.widgets.inactive.weak_bg_fill = fill;
        v.widgets.inactive.bg_stroke = stroke;
        v.widgets.inactive.fg_stroke = fg;
        v.widgets.hovered.bg_fill = fill_hi;
        v.widgets.hovered.weak_bg_fill = fill_hi;
        v.widgets.hovered.bg_stroke = stroke;
        v.widgets.hovered.fg_stroke = fg;
        v.widgets.active.bg_fill = fill_hi;
        v.widgets.active.weak_bg_fill = fill_hi;
        v.widgets.active.bg_stroke = stroke;
        v.widgets.active.fg_stroke = fg;
    } else {
        let fill = egui::Color32::from_rgb(0x1F, 0x24, 0x2E);
        let fill_hi = egui::Color32::from_rgb(0x2A, 0x31, 0x40);
        let stroke = egui::Stroke::new(1.0, egui::Color32::from_rgb(0x3A, 0x41, 0x4F));
        v.widgets.inactive.bg_fill = fill;
        v.widgets.inactive.weak_bg_fill = fill;
        v.widgets.inactive.bg_stroke = stroke;
        v.widgets.inactive.fg_stroke =
            egui::Stroke::new(1.0, egui::Color32::from_rgb(0xCF, 0xD5, 0xDF));
        v.widgets.hovered.bg_fill = fill_hi;
        v.widgets.hovered.weak_bg_fill = fill_hi;
        v.widgets.hovered.bg_stroke =
            egui::Stroke::new(1.0, egui::Color32::from_rgb(0x52, 0x5E, 0x73));
        v.widgets.hovered.fg_stroke = egui::Stroke::new(1.0, egui::Color32::WHITE);
        v.widgets.active.bg_fill = fill_hi;
        v.widgets.active.weak_bg_fill = fill_hi;
        v.widgets.active.bg_stroke = stroke;
        v.widgets.active.fg_stroke = egui::Stroke::new(1.0, egui::Color32::WHITE);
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

    /// Single-target click-to-rebind binds only the clicked target, stops immediately, swaps on
    /// collision, and cancels cleanly on Esc or 3-second timeout.
    #[test]
    fn rebind_single_target_swaps_collisions_and_cancels_on_esc() {
        let mut c = Controllers {
            devices: vec![keyboard()],
            ..Controllers::default()
        };
        let mut config = Config::default();
        // Rebind A (default KeyX) onto B's key (KeyZ) -> swaps A <-> B and stops capturing.
        c.capture = Some(Capture::new(
            DeviceId::Keyboard,
            CaptureTarget::Standard(Target::A),
        ));
        assert!(c.key("KeyZ"));
        c.take(&mut config);
        assert!(
            c.capturing().is_none(),
            "single-target capture stops immediately after one press"
        );
        assert!(!c.key("KeyN"), "nothing takes a key once capture ends");
        let b = config.bindings(&DeviceId::Keyboard);
        assert_eq!(b.get(Target::A), Some(&Source::Key("KeyZ".into())));
        assert_eq!(b.get(Target::B), Some(&Source::Key("KeyX".into())));

        // Esc cancels without modifying the binding.
        c.capture = Some(Capture::new(
            DeviceId::Keyboard,
            CaptureTarget::Standard(Target::X),
        ));
        c.skip();
        assert!(c.capturing().is_none());
        assert_eq!(
            config.bindings(&DeviceId::Keyboard).get(Target::X),
            Some(&Source::Key("KeyC".into()))
        );
    }

    /// Rebinding a single Box layout key updates only that button (swapping collisions) and
    /// leaves standard bindings untouched.
    #[test]
    fn rebind_sets_a_single_box_key_and_swaps_collisions() {
        let mut c = Controllers {
            devices: vec![keyboard()],
            ..Controllers::default()
        };
        let mut config = Config::default();
        config.set_box_layout(&DeviceId::Keyboard, Some(BoxKeys::default()));
        let old_lf4 = BoxKeys::default()
            .get(haybox::Button::Lf4)
            .unwrap()
            .to_owned();
        let old_lf3 = BoxKeys::default()
            .get(haybox::Button::Lf3)
            .unwrap()
            .to_owned();

        c.capture = Some(Capture::new(
            DeviceId::Keyboard,
            CaptureTarget::Box(haybox::Button::Lf4),
        ));
        assert!(c.key(&old_lf3));
        c.take(&mut config);
        assert!(c.capturing().is_none());
        let keys = config.box_layout(&DeviceId::Keyboard).unwrap();
        assert_eq!(keys.get(haybox::Button::Lf4), Some(old_lf3.as_str()));
        assert_eq!(keys.get(haybox::Button::Lf3), Some(old_lf4.as_str()));
        assert!(config.bindings.is_empty());
    }

    /// What a gamepad held when capture began binds nothing; its next press binds and swaps.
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
        c.capture = Some(Capture::new(
            pad.id.clone(),
            CaptureTarget::Standard(Target::A),
        ));
        let a = Source::Button(melee_input::gilrs::Button::South);
        let b = Source::Button(melee_input::gilrs::Button::East);
        c.offer(vec![a.clone()]);
        c.take(&mut config);
        assert!(config.bindings.is_empty());
        c.offer(vec![a.clone(), b.clone()]);
        c.take(&mut config);
        assert!(c.capturing().is_none());
        assert_eq!(config.bindings(&pad.id).get(Target::A), Some(&b));
        // East was default X, so A <-> X swapped cleanly.
        assert_eq!(config.bindings(&pad.id).get(Target::X), Some(&a));
    }

    /// Expanding another port collapses the previous port (accordion) and cancels any active
    /// rebind capture on the closed port.
    #[test]
    fn accordion_port_expansion_closes_other_port_and_cancels_capture() {
        let mut c = Controllers {
            devices: vec![keyboard()],
            ..Controllers::default()
        };
        c.set_port_expanded(0, true);
        c.bindings_open[0] = true;
        c.capture = Some(Capture::new(
            DeviceId::Keyboard,
            CaptureTarget::Standard(Target::A),
        ));
        assert_eq!(c.expanded_port, Some(0));
        assert_eq!(c.capturing(), Some(&DeviceId::Keyboard));

        // Expanding Port 2 automatically collapses Port 1 and cancels Port 1's capture.
        c.set_port_expanded(1, true);
        assert_eq!(c.expanded_port, Some(1));
        assert!(!c.bindings_open[0]);
        assert!(c.capturing().is_none());

        // Collapsing Port 2 leaves all ports collapsed.
        c.set_port_expanded(1, false);
        assert_eq!(c.expanded_port, None);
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
        assert_eq!(c.expanded_port, None);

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
        assert_eq!(
            c.expanded_port,
            Some(0),
            "clicking middle of Port 1 card header at {header_mid:?} must expand it"
        );

        // Second click on empty header space collapses Port 1.
        let _ = run(&mut c, &mut config, &mut phob, click_at(header_mid));
        assert_eq!(
            c.expanded_port, None,
            "clicking middle of expanded Port 1 card header at {header_mid:?} must collapse it"
        );
    }

    /// Every standard target and box button appears exactly once across the grouped bindings
    /// sections.
    #[test]
    fn grouped_binding_tables_cover_all_targets_and_box_buttons() {
        let std_grouped: Vec<Target> = STANDARD_BUTTONS
            .iter()
            .chain(STANDARD_TRIGGERS.iter())
            .chain(STANDARD_MODIFIER.iter())
            .chain(STANDARD_STICK.iter())
            .chain(STANDARD_CSTICK.iter())
            .chain(STANDARD_DPAD_LEFT.iter())
            .chain(STANDARD_DPAD_RIGHT.iter())
            .copied()
            .collect();
        assert_eq!(std_grouped.len(), Target::ALL.len());
        for t in Target::ALL {
            assert_eq!(
                std_grouped.iter().filter(|&&x| x == t).count(),
                1,
                "standard target {t:?} must appear exactly once"
            );
        }

        let box_grouped: Vec<haybox::Button> = BOX_LEFT_HAND
            .iter()
            .chain(BOX_RIGHT_HAND.iter())
            .chain(BOX_CSTICK_LEFT.iter())
            .chain(BOX_CSTICK_RIGHT.iter())
            .copied()
            .collect();
        assert_eq!(box_grouped.len(), haybox::Button::ALL.len());
        for b in haybox::Button::ALL {
            assert_eq!(
                box_grouped.iter().filter(|&&x| x == b).count(),
                1,
                "box button {b:?} must appear exactly once"
            );
        }
    }

    /// All binding keycap pills line up on two crisp vertical column edges (no sawtooth stagger)
    /// and stay inside the 540 pt column width.
    #[test]
    fn bindings_keycaps_align_vertically_in_both_columns() {
        let mut c = Controllers {
            devices: vec![keyboard()],
            initialized_expand: true,
            ..Controllers::default()
        };
        c.expanded_port = Some(0);
        c.bindings_open[0] = true;
        let mut config = Config::default();
        let mut phob = PhobPanel::default();
        let ctx = crate::ui::context();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(540.0, 800.0));
        let out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    c.show(ui, &mut config, &mut phob);
                });
            },
        );

        let keycap_fill = egui::Color32::from_rgb(0x1B, 0x20, 0x29);
        let empty_fill = egui::Color32::from_rgb(0x14, 0x18, 0x20);
        let mut left_xs: Vec<f32> = Vec::new();
        let mut right_xs: Vec<f32> = Vec::new();
        for cs in &out.shapes {
            if let egui::epaint::Shape::Rect(r) = &cs.shape
                && (r.fill == keycap_fill || r.fill == empty_fill)
                && (r.rect.height() - 21.0).abs() <= 1.5
            {
                assert!(
                    r.rect.right() <= 540.5,
                    "keycap {:?} overflowed 540 pt panel",
                    r.rect
                );
                if r.rect.center().x < 270.0 {
                    left_xs.push(r.rect.left());
                } else {
                    right_xs.push(r.rect.left());
                }
            }
        }
        assert!(
            left_xs.len() >= 10 && right_xs.len() >= 10,
            "expected keycaps in both columns, got left={} right={}",
            left_xs.len(),
            right_xs.len()
        );
        for x in &left_xs {
            assert!(
                (x - left_xs[0]).abs() < 0.5,
                "left-column keycaps must share an exact x edge: {left_xs:?}"
            );
        }
        for x in &right_xs {
            assert!(
                (x - right_xs[0]).abs() < 0.5,
                "right-column keycaps must share an exact x edge: {right_xs:?}"
            );
        }
    }

    /// Rebind inputs arriving after the 3-second deadline are rejected instead of binding.
    #[test]
    fn rebind_rejects_input_after_three_second_deadline() {
        let mut config = Config::default();
        let mut c = Controllers {
            devices: vec![keyboard()],
            ..Controllers::default()
        };
        let mut cap = Capture::new(DeviceId::Keyboard, CaptureTarget::Standard(Target::A));
        cap.since = Instant::now() - WAIT - Duration::from_millis(10);
        c.capture = Some(cap);

        assert!(!c.key("KeyQ"), "expired capture must not take a key press");
        assert!(c.capturing().is_none());
        c.take(&mut config);
        assert!(config.bindings.is_empty());

        // Same check for gamepad offer after deadline.
        let pad = DeviceInfo {
            id: DeviceId::Gamepad {
                uuid: [1; 16],
                nth: 0,
            },
            name: "Pad".into(),
            connected: true,
            port: Some(0),
        };
        c.devices = vec![pad.clone()];
        let mut cap = Capture::new(pad.id.clone(), CaptureTarget::Standard(Target::A));
        cap.held = Some(Vec::new());
        cap.since = Instant::now() - WAIT - Duration::from_millis(10);
        c.capture = Some(cap);
        c.offer(vec![Source::Button(melee_input::gilrs::Button::East)]);
        assert!(c.capturing().is_none());
        c.take(&mut config);
        assert!(config.bindings.is_empty());

        // Conversely, a press accepted BEFORE the deadline must still commit even if `offer()` /
        // `key()` and `take()` run after `WAIT` elapsed.
        c.devices = vec![keyboard()];
        c.capture = Some(Capture::new(
            DeviceId::Keyboard,
            CaptureTarget::Standard(Target::A),
        ));
        assert!(c.key("KeyP"));
        c.capture.as_mut().unwrap().since = Instant::now() - WAIT - Duration::from_millis(10);
        // Post-deadline `key()` and `offer()` must not drop the already-accepted press.
        assert!(!c.key("KeyX"));
        c.offer(Vec::new());
        c.take(&mut config);
        assert!(c.capturing().is_none());
        assert_eq!(
            config.bindings(&DeviceId::Keyboard).get(Target::A),
            Some(&Source::Key("KeyP".into()))
        );

        // Same for a gamepad press accepted before the deadline followed by a post-deadline poll.
        c.devices = vec![pad.clone()];
        let mut cap = Capture::new(pad.id.clone(), CaptureTarget::Standard(Target::A));
        cap.held = Some(Vec::new());
        c.capture = Some(cap);
        c.offer(vec![Source::Button(melee_input::gilrs::Button::West)]);
        c.capture.as_mut().unwrap().since = Instant::now() - WAIT - Duration::from_millis(10);
        c.offer(Vec::new());
        c.take(&mut config);
        assert!(c.capturing().is_none());
        assert_eq!(
            config.bindings(&pad.id).get(Target::A),
            Some(&Source::Button(melee_input::gilrs::Button::West))
        );

        // Seeding the held baseline immediately on activation lets the very first new gamepad
        // press bind without waiting a full extra poll cycle.
        c.devices = vec![pad.clone()];
        c.capture = Some(Capture::new(
            pad.id.clone(),
            CaptureTarget::Standard(Target::B),
        ));
        assert_eq!(c.needs_baseline(), Some(pad.id.clone()));
        c.offer(Vec::new());
        assert_eq!(c.needs_baseline(), None);
        c.offer(vec![Source::Button(melee_input::gilrs::Button::North)]);
        c.take(&mut config);
        assert_eq!(
            config.bindings(&pad.id).get(Target::B),
            Some(&Source::Button(melee_input::gilrs::Button::North))
        );
    }

    /// A disabled or clipped Controllers port card header must ignore clicks so a docked footer
    /// or modal dialog never toggles a hidden card behind it.
    #[test]
    fn disabled_or_clipped_port_header_ignores_clicks() {
        let mut c = Controllers {
            devices: vec![keyboard()],
            initialized_expand: true,
            ..Controllers::default()
        };
        let mut config = Config::default();
        let mut phob = PhobPanel::default();
        let ctx = crate::ui::context();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(540.0, 600.0));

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

        // Measure Port 1 header y-center when enabled.
        let out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    c.show(ui, &mut config, &mut phob);
                });
            },
        );
        let p1_rect = out
            .shapes
            .iter()
            .find_map(|cs| match &cs.shape {
                egui::epaint::Shape::Text(t) if t.galley.text() == "P1" => {
                    Some(egui::Rect::from_min_size(t.pos, t.galley.size()))
                }
                _ => None,
            })
            .expect("P1 label painted");
        let header_mid = egui::pos2(200.0, p1_rect.center().y);

        // Disabled UI must ignore the click on the header padding.
        let _ = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                events: click_at(header_mid),
                ..Default::default()
            },
            |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    ui.add_enabled_ui(false, |ui| {
                        c.show(ui, &mut config, &mut phob);
                    });
                });
            },
        );
        assert_eq!(
            c.expanded_port, None,
            "disabled port header must not expand on click"
        );

        // Clipped UI (clip rect ends above the header) must ignore the click too.
        let _ = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                events: click_at(header_mid),
                ..Default::default()
            },
            |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    ui.set_clip_rect(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(540.0, (p1_rect.top() - 4.0).max(1.0)),
                    ));
                    c.show(ui, &mut config, &mut phob);
                });
            },
        );
        assert_eq!(
            c.expanded_port, None,
            "clipped port header must not expand on click"
        );
    }
}
