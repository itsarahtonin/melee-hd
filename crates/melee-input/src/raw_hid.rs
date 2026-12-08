//! Direct Windows Raw Input (`WM_INPUT`) and HID polling for non-GameCube controllers:
//! Sony DualShock 4, Sony DualSense / DualSense Edge, Nintendo Switch Pro Controller, and
//! generic HID gamepads / boxes (via `hid.dll` `HidP_*`).
//!
//! Runs a dedicated `THREAD_PRIORITY_HIGHEST` message-only window (`HWND_MESSAGE`) thread
//! registered with `RIDEV_INPUTSINK | RIDEV_DEVNOTIFY` for Generic Desktop Gamepad (`0x01:0x05`)
//! and Joystick (`0x01:0x04`) devices so HID reports are timestamped and decoded immediately on
//! kernel interrupt completion without waiting for `gilrs`/WGI polling.
//!
//! Devices already owned by [`crate::adapter`] (GameCube adapters), [`crate::boxes`] (recognized
//! HayBox USB devices), or Windows XInput (`IG_` HID paths, handled natively by `gilrs`) are
//! explicitly excluded so every physical controller has a single owner with zero double-input.

use std::time::Instant;

use crate::adapter;
use crate::bindings::{self, GamepadState};
use crate::boxes;

// ---- Known USB vendor / product ids ----

pub const VID_SONY: u16 = 0x054C;
pub const PID_DS4_V1: u16 = 0x05C4;
pub const PID_DS4_V2: u16 = 0x09CC;
pub const PID_DS4_ADAPTER: u16 = 0x0BA0;
pub const PID_DUALSENSE: u16 = 0x0CE6;
pub const PID_DUALSENSE_EDGE: u16 = 0x0DF2;

pub const VID_NINTENDO: u16 = 0x057E;
pub const PID_SWITCH_PRO: u16 = 0x2009;

/// HID Generic Desktop usage page (`0x01`).
pub const HID_USAGE_PAGE_GENERIC: u16 = 0x01;
/// HID Simulation Controls usage page (`0x02`).
pub const HID_USAGE_PAGE_SIMULATION: u16 = 0x02;
/// HID Button usage page (`0x09`).
pub const HID_USAGE_PAGE_BUTTON: u16 = 0x09;

/// HID Generic Desktop Joystick usage (`0x04`).
pub const HID_USAGE_GENERIC_JOYSTICK: u16 = 0x04;
/// HID Generic Desktop Gamepad usage (`0x05`).
pub const HID_USAGE_GENERIC_GAMEPAD: u16 = 0x05;

/// Stick deadzone applied when "No deadzone, exact" is off (matches gilrs's default 0.1 filter).
pub const DEFAULT_DEADZONE: f32 = 0.1;
/// Axis jitter threshold applied when "No deadzone, exact" is off (matches gilrs's default 0.01).
pub const DEFAULT_JITTER: f32 = 0.01;

/// Which report decoder owns a claimed Raw Input HID device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protocol {
    DualShock4,
    DualSense,
    SwitchPro,
    GenericHid,
}

/// Classifies a HID device by USB `(vendor_id, product_id)` into its native fast-path decoder
/// or the generic `HidP_*` fallback.
pub const fn classify_protocol(vendor_id: u16, product_id: u16) -> Protocol {
    match (vendor_id, product_id) {
        (VID_SONY, PID_DS4_V1 | PID_DS4_V2 | PID_DS4_ADAPTER) => Protocol::DualShock4,
        (VID_SONY, PID_DUALSENSE | PID_DUALSENSE_EDGE) => Protocol::DualSense,
        (VID_NINTENDO, PID_SWITCH_PRO) => Protocol::SwitchPro,
        _ => Protocol::GenericHid,
    }
}

/// Whether a Windows HID device path belongs to an XInput controller (`IG_` marker in the
/// interface path, e.g. `\\?\HID#VID_045E&PID_02FF&IG_00#...`). XInput devices are left to
/// `gilrs`/WGI so they are never double-reported.
pub fn is_xinput_device_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes
        .windows(3)
        .any(|w| (w[0] == b'I' || w[0] == b'i') && (w[1] == b'G' || w[1] == b'g') && w[2] == b'_')
}

/// Environment variable opt-out disabling Windows Raw Input HID completely (leaving all
/// controllers on `gilrs`).
pub const NO_RAW_HID_ENV: &str = "MELEE_HD_NO_RAW_HID";

/// Whether an environment variable value disables Raw Input HID (returns `true` for `"1"`,
/// `"true"`, `"yes"`, `"on"`, or any non-empty value other than `"0"`, `"false"`, `"off"`, `"no"`).
pub fn is_disabled_env_value(val: Option<&std::ffi::OsStr>) -> bool {
    let Some(v) = val else {
        return false;
    };
    let s = v.to_string_lossy();
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return false;
    }
    !matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "0" | "false" | "off" | "no"
    )
}

/// Whether `MELEE_HD_NO_RAW_HID` is set in the process environment.
pub fn raw_hid_disabled() -> bool {
    is_disabled_env_value(std::env::var_os(NO_RAW_HID_ENV).as_deref())
}

/// Whether Raw Input should claim a HID device. Excludes non-gamepad/joystick usages, GameCube
/// adapters (`057e:0337`, `2e8a:102b`), recognized HayBox USB boxes, XInput (`IG_`) paths, and
/// `GenericHid` devices (restricted to native decoders: DualShock 4, DualSense, Switch Pro).
pub fn should_claim_device(
    vendor_id: u16,
    product_id: u16,
    usage_page: u16,
    usage: u16,
    device_path: &str,
) -> bool {
    if usage_page != HID_USAGE_PAGE_GENERIC
        || (usage != HID_USAGE_GENERIC_GAMEPAD && usage != HID_USAGE_GENERIC_JOYSTICK)
    {
        return false;
    }
    if adapter::is_adapter(vendor_id, product_id) {
        return false;
    }
    if boxes::model(vendor_id, product_id).is_some() {
        return false;
    }
    if is_xinput_device_path(device_path) {
        return false;
    }
    classify_protocol(vendor_id, product_id) != Protocol::GenericHid
}

/// Builds the same 16-byte SDL USB UUID that `gilrs-core`'s Windows WGI backend produces for a
/// `(vendor_id, product_id)` pair (`SDL_HARDWARE_BUS_USB = 0x03`, little-endian VID/PID, version
/// 0) so saved `settings.txt` port assignments and bindings carry over seamlessly.
pub const fn device_uuid(vendor_id: u16, product_id: u16) -> [u8; 16] {
    let [v0, v1] = vendor_id.to_le_bytes();
    let [p0, p1] = product_id.to_le_bytes();
    [0x03, 0, 0, 0, v0, v1, 0, 0, p0, p1, 0, 0, 0, 0, 0, 0]
}

/// Deterministic 64-bit FNV-1a hash of a Windows HID device path (ASCII case-insensitive) used
/// as the stable session backend key so unplugging and replugging a controller reclaims its
/// ordinal.
pub fn device_key_from_path(path: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in path.bytes() {
        hash ^= u64::from(b.to_ascii_uppercase());
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Fallback human-readable controller name when `HidD_GetProductString` is unavailable or empty.
pub fn fallback_device_name(vendor_id: u16, product_id: u16) -> String {
    match (vendor_id, product_id) {
        (VID_SONY, PID_DS4_V1 | PID_DS4_V2 | PID_DS4_ADAPTER) => "DualShock 4".to_owned(),
        (VID_SONY, PID_DUALSENSE) => "DualSense Wireless Controller".to_owned(),
        (VID_SONY, PID_DUALSENSE_EDGE) => "DualSense Edge Wireless Controller".to_owned(),
        (VID_NINTENDO, PID_SWITCH_PRO) => "Nintendo Switch Pro Controller".to_owned(),
        _ => format!("HID Gamepad ({vendor_id:04x}:{product_id:04x})"),
    }
}

/// Computes the `(vendor_id, product_id)` pairs that Raw Input unambiguously owns into `out`
/// without heap allocations after warm-up:
/// - Only Raw Input devices that have decoded at least one valid report (`snap.has_report`) count
///   as verified active Raw Input instances.
/// - Automatic Raw HID takeover is restricted to single-pad unambiguous matches:
///   `raw_total == 1 && raw_verified == 1 && gilrs_count <= 1`. When two or more identical pads
///   share a `(vid, pid)`, physical identity cannot be matched across APIs, so all of them stay
///   on `gilrs`.
pub fn unambiguously_claimed_vid_pids(
    raw_snapshots: &[DeviceSnapshot],
    gilrs_vid_pids: &[(Option<u16>, Option<u16>)],
    out: &mut Vec<(u16, u16)>,
) {
    out.clear();
    for snap in raw_snapshots {
        if !snap.has_report {
            continue;
        }
        let vp = (snap.vendor_id, snap.product_id);
        if out.contains(&vp) {
            continue;
        }
        let raw_total = raw_snapshots
            .iter()
            .filter(|s| (s.vendor_id, s.product_id) == vp)
            .count();
        let raw_verified = raw_snapshots
            .iter()
            .filter(|s| s.has_report && (s.vendor_id, s.product_id) == vp)
            .count();
        let gilrs_count = gilrs_vid_pids
            .iter()
            .filter(|&&(v, p)| v == Some(vp.0) && p == Some(vp.1))
            .count();
        if raw_total == 1 && raw_verified == 1 && gilrs_count <= 1 {
            out.push(vp);
        }
    }
}

/// Returns `true` when `(vendor_id, product_id)` is in the unambiguously Raw Input-owned set
/// produced by [`unambiguously_claimed_vid_pids`].
#[inline]
pub fn is_claimed_vid_pid(
    claimed: &[(u16, u16)],
    vendor_id: Option<u16>,
    product_id: Option<u16>,
) -> bool {
    let (Some(v), Some(p)) = (vendor_id, product_id) else {
        return false;
    };
    claimed.contains(&(v, p))
}

/// Maps a [`gilrs::Button`] to its dense index in [`bindings::BUTTONS`] (`0..19`).
pub const fn button_index(b: gilrs::Button) -> Option<usize> {
    use gilrs::Button::*;
    Some(match b {
        South => 0,
        East => 1,
        North => 2,
        West => 3,
        C => 4,
        Z => 5,
        LeftTrigger => 6,
        LeftTrigger2 => 7,
        RightTrigger => 8,
        RightTrigger2 => 9,
        Select => 10,
        Start => 11,
        Mode => 12,
        LeftThumb => 13,
        RightThumb => 14,
        DPadUp => 15,
        DPadDown => 16,
        DPadLeft => 17,
        DPadRight => 18,
        Unknown => return None,
    })
}

/// Maps a [`gilrs::Axis`] to its dense index in [`bindings::AXES`] (`0..8`).
pub const fn axis_index(a: gilrs::Axis) -> Option<usize> {
    use gilrs::Axis::*;
    Some(match a {
        LeftStickX => 0,
        LeftStickY => 1,
        LeftZ => 2,
        RightStickX => 3,
        RightStickY => 4,
        RightZ => 5,
        DPadX => 6,
        DPadY => 7,
        Unknown => return None,
    })
}

/// Fixed-size, `Copy`, allocation-free snapshot of a Raw HID gamepad's state.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RawGamepadState {
    pub buttons: [bool; bindings::BUTTONS.len()],
    pub button_values: [f32; bindings::BUTTONS.len()],
    pub axes: [f32; bindings::AXES.len()],
}

impl Default for RawGamepadState {
    fn default() -> Self {
        Self {
            buttons: [false; bindings::BUTTONS.len()],
            button_values: [0.0; bindings::BUTTONS.len()],
            axes: [0.0; bindings::AXES.len()],
        }
    }
}

/// `gilrs` 0.11.2 `AxisToBtn` default press/release thresholds for axis-backed analog triggers.
const TRIGGER_PRESS_THRESHOLD: f32 = 0.75;
const TRIGGER_RELEASE_THRESHOLD: f32 = 0.65;

impl RawGamepadState {
    #[inline]
    pub fn set_button(&mut self, b: gilrs::Button, pressed: bool) {
        if let Some(i) = button_index(b) {
            self.buttons[i] = pressed;
            self.button_values[i] = if pressed { 1.0 } else { 0.0 };
        }
    }

    #[inline]
    pub fn set_trigger(&mut self, b: gilrs::Button, travel: f32) {
        if let Some(i) = button_index(b) {
            let v = travel.clamp(0.0, 1.0);
            self.button_values[i] = v;
            self.buttons[i] = v >= TRIGGER_PRESS_THRESHOLD;
        }
    }

    /// Applies `gilrs` 0.11.2's default `AxisToBtn` press (`>= 0.75`) / release (`<= 0.65`)
    /// hysteresis to analog triggers using `prev`'s held state before computing rising-edge taps.
    #[inline]
    pub fn apply_trigger_hysteresis(&mut self, prev: &RawGamepadState) {
        for b in [gilrs::Button::LeftTrigger2, gilrs::Button::RightTrigger2] {
            if let Some(i) = button_index(b) {
                let v = self.button_values[i];
                self.buttons[i] = if prev.buttons[i] {
                    v > TRIGGER_RELEASE_THRESHOLD
                } else {
                    v >= TRIGGER_PRESS_THRESHOLD
                };
            }
        }
    }

    #[inline]
    pub fn set_axis(&mut self, a: gilrs::Axis, value: f32) {
        if let Some(i) = axis_index(a) {
            self.axes[i] = value.clamp(-1.0, 1.0);
        }
    }

    #[inline]
    pub fn set_dpad(&mut self, up: bool, down: bool, left: bool, right: bool) {
        self.set_button(gilrs::Button::DPadUp, up);
        self.set_button(gilrs::Button::DPadDown, down);
        self.set_button(gilrs::Button::DPadLeft, left);
        self.set_button(gilrs::Button::DPadRight, right);
    }

    /// Computes a bitmask of buttons that transitioned from released (`false`) in `prev` to
    /// pressed (`true`) in `self` (bit `i` corresponds to `bindings::BUTTONS[i]`).
    #[inline]
    pub fn rising_edges(&self, prev: &RawGamepadState) -> u32 {
        let mut mask = 0u32;
        for i in 0..bindings::BUTTONS.len() {
            if self.buttons[i] && !prev.buttons[i] {
                mask |= 1u32 << i;
            }
        }
        mask
    }
}

impl GamepadState for RawGamepadState {
    #[inline]
    fn is_pressed(&self, b: gilrs::Button) -> bool {
        button_index(b).is_some_and(|i| self.buttons[i])
    }

    #[inline]
    fn button_value(&self, b: gilrs::Button) -> f32 {
        button_index(b).map_or(0.0, |i| self.button_values[i])
    }

    #[inline]
    fn axis_value(&self, a: gilrs::Axis) -> f32 {
        axis_index(a).map_or(0.0, |i| self.axes[i])
    }
}

/// Applies `gilrs`'s exact radial deadzone and rescaling to a stick `(x, y)` pair.
#[inline]
pub fn apply_radial_deadzone(x: f32, y: f32, threshold: f32) -> (f32, f32) {
    let magnitude = (x * x + y * y).sqrt().clamp(0.0, 1.0);
    if magnitude <= threshold {
        (0.0, 0.0)
    } else {
        let norm = ((magnitude - threshold) / (1.0 - threshold)) / magnitude;
        ((x * norm).clamp(-1.0, 1.0), (y * norm).clamp(-1.0, 1.0))
    }
}

/// Sequential per-axis filter reproducing `gilrs` 0.11.2's default `Jitter` (`0.01`) +
/// `deadzone` (`0.1`) state transitions: on an X update, jitter is checked against X's stored
/// filtered value and radial deadzone is computed using Y's already-filtered value, and vice
/// versa; when both axes fall inside the deadzone, the partner axis is cleared to `0.0`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GilrsAxisFilter {
    prev_raw: [f32; bindings::AXES.len()],
    filtered: [f32; bindings::AXES.len()],
    has_filtered: [bool; bindings::AXES.len()],
    have_sent_nonzero: [bool; bindings::AXES.len()],
}

impl GilrsAxisFilter {
    pub const fn new() -> Self {
        Self {
            prev_raw: [0.0; bindings::AXES.len()],
            filtered: [0.0; bindings::AXES.len()],
            has_filtered: [false; bindings::AXES.len()],
            have_sent_nonzero: [false; bindings::AXES.len()],
        }
    }

    /// Convenience constructor filtering a single snapshot from neutral.
    pub fn from_state(raw: &RawGamepadState) -> Self {
        let mut filter = Self::new();
        filter.update(raw);
        filter
    }

    /// Feeds every axis whose raw value changed since the previous report in `bindings::AXES`
    /// order (matching `gilrs-core`'s per-axis update order).
    pub fn update(&mut self, raw: &RawGamepadState) {
        for axis in bindings::AXES {
            self.push_axis(axis, raw.axis_value(axis));
        }
    }

    /// Feeds a single raw axis sample into the sequential `Jitter` + `deadzone` pipeline.
    pub fn push_axis(&mut self, axis: gilrs::Axis, raw: f32) {
        let Some(idx) = axis_index(axis) else {
            return;
        };
        let val = raw.clamp(-1.0, 1.0);
        if val == self.prev_raw[idx] {
            return;
        }
        self.prev_raw[idx] = val;
        self.apply_axis_event(axis, idx, val);
    }

    fn apply_axis_event(&mut self, axis: gilrs::Axis, idx: usize, val: f32) {
        // 1. gilrs 0.11.2 `Jitter { threshold: 0.01 }`
        if self.has_filtered[idx] && val != 0.0 && (val - self.filtered[idx]).abs() < DEFAULT_JITTER
        {
            return;
        }

        // 2. gilrs 0.11.2 `deadzone` (`DEFAULT_DEADZONE = 0.1`)
        if let Some(other_axis) = axis.second_axis()
            && let Some(other_idx) = axis_index(other_axis)
        {
            let other_val = self.filtered[other_idx];
            let (out_val, out_other) = apply_radial_deadzone(val, other_val, DEFAULT_DEADZONE);

            let clear_other = out_val == 0.0
                && out_other == 0.0
                && self.have_sent_nonzero[other_idx]
                && other_val != 0.0;
            if clear_other {
                self.have_sent_nonzero[other_idx] = false;
            }

            if self.filtered[idx] != out_val {
                self.have_sent_nonzero[idx] = out_val != 0.0;
                self.filtered[idx] = out_val;
                self.has_filtered[idx] = true;
            }

            if clear_other {
                // Mirrors `gilrs::insert_event(AxisChanged(other_axis, 0.0))` processed next.
                self.apply_axis_event(other_axis, other_idx, 0.0);
            }
        } else {
            let out_val = apply_radial_deadzone(val, 0.0, DEFAULT_DEADZONE).0;
            if self.filtered[idx] != out_val {
                self.have_sent_nonzero[idx] = out_val != 0.0;
                self.filtered[idx] = out_val;
                self.has_filtered[idx] = true;
            }
        }
    }

    #[inline]
    pub fn axes(&self) -> &[f32; bindings::AXES.len()] {
        &self.filtered
    }

    #[inline]
    pub fn axis_value(&self, axis: gilrs::Axis) -> f32 {
        axis_index(axis).map_or(0.0, |i| self.filtered[i])
    }

    #[inline]
    pub fn view<'a>(&'a self, state: &'a RawGamepadState, exact: bool) -> FilteredRawState<'a> {
        FilteredRawState {
            state,
            filtered_axes: &self.filtered,
            exact,
        }
    }
}

/// View over [`RawGamepadState`] and its sequentially filtered [`GilrsAxisFilter`] axes:
/// exposes exact `gilrs` `Jitter` + `deadzone` sequential state (including `gilrs`'s default
/// analog trigger deadzone/rescaling on `LeftTrigger2`/`RightTrigger2`) when `"No deadzone,
/// exact"` is off, and passes raw stick and trigger values straight through when on.
pub struct FilteredRawState<'a> {
    pub state: &'a RawGamepadState,
    pub filtered_axes: &'a [f32; bindings::AXES.len()],
    pub exact: bool,
}

impl GamepadState for FilteredRawState<'_> {
    #[inline]
    fn is_pressed(&self, b: gilrs::Button) -> bool {
        self.state.is_pressed(b)
    }

    #[inline]
    fn button_value(&self, b: gilrs::Button) -> f32 {
        let raw = self.state.button_value(b);
        if !self.exact
            && matches!(
                b,
                gilrs::Button::LeftTrigger2 | gilrs::Button::RightTrigger2
            )
        {
            apply_radial_deadzone(raw, 0.0, DEFAULT_DEADZONE)
                .0
                .clamp(0.0, 1.0)
        } else {
            raw
        }
    }

    #[inline]
    fn axis_value(&self, a: gilrs::Axis) -> f32 {
        if self.exact {
            self.state.axis_value(a)
        } else {
            axis_index(a).map_or(0.0, |i| self.filtered_axes[i])
        }
    }
}

/// `Copy` per-device snapshot exported from [`RawHid`] into [`crate::Inputs`]'s scratch buffer
/// with zero heap allocations on the game tick.
#[derive(Clone, Copy, Debug)]
pub struct DeviceSnapshot {
    pub key: u64,
    pub vendor_id: u16,
    pub product_id: u16,
    pub state: RawGamepadState,
    pub filtered_axes: [f32; bindings::AXES.len()],
    pub taps: u32,
    pub last_report: Option<Instant>,
    /// Sticky flag set once Raw Input has decoded at least one valid report for this device.
    pub has_report: bool,
}

// ---- Native protocol decoders ----

/// Normalizes an unsigned 8-bit HID stick byte (`0..=255`, center `128`) to `-1.0..=1.0`,
/// optionally inverting Y so up (`0`) becomes `+1.0` and down (`255`) becomes `-1.0`.
#[inline]
fn norm_u8_stick(raw: u8, invert: bool) -> f32 {
    let v = (f64::from(raw) / 255.0) * 2.0 - 1.0;
    let v = if invert { -v } else { v };
    v.clamp(-1.0, 1.0) as f32
}

/// Normalizes an unsigned 16-bit HID stick value (`0..=65535`, center `32768`) to `-1.0..=1.0`.
#[inline]
fn norm_u16_stick(raw: u16, invert: bool) -> f32 {
    let v = (f64::from(raw) / 65535.0) * 2.0 - 1.0;
    let v = if invert { -v } else { v };
    v.clamp(-1.0, 1.0) as f32
}

/// Decodes a standard 8-way HID hat value (`0` = Up, clockwise to `7` = Up-Left, `>= 8` =
/// neutral) into `[up, down, left, right]`.
#[inline]
fn decode_8way_hat(hat: u8) -> [bool; 4] {
    match hat {
        0 => [true, false, false, false],  // N
        1 => [true, false, false, true],   // NE
        2 => [false, false, false, true],  // E
        3 => [false, true, false, true],   // SE
        4 => [false, true, false, false],  // S
        5 => [false, true, true, false],   // SW
        6 => [false, false, true, false],  // W
        7 => [true, false, true, false],   // NW
        _ => [false, false, false, false], // Neutral
    }
}

/// Decodes the 9-byte Sony legacy/DS4 payload (`LX, LY, RX, RY, hat+face, shoulders+menu, sys,
/// L2, R2`).
fn decode_sony_legacy_payload(p: &[u8]) -> RawGamepadState {
    use gilrs::{Axis, Button};
    let mut s = RawGamepadState::default();
    s.set_axis(Axis::LeftStickX, norm_u8_stick(p[0], false));
    s.set_axis(Axis::LeftStickY, norm_u8_stick(p[1], true));
    s.set_axis(Axis::RightStickX, norm_u8_stick(p[2], false));
    s.set_axis(Axis::RightStickY, norm_u8_stick(p[3], true));

    let [up, down, left, right] = decode_8way_hat(p[4] & 0x0F);
    s.set_dpad(up, down, left, right);
    s.set_button(Button::West, p[4] & 0x10 != 0); // Square
    s.set_button(Button::South, p[4] & 0x20 != 0); // Cross
    s.set_button(Button::East, p[4] & 0x40 != 0); // Circle
    s.set_button(Button::North, p[4] & 0x80 != 0); // Triangle

    s.set_button(Button::LeftTrigger, p[5] & 0x01 != 0); // L1
    s.set_button(Button::RightTrigger, p[5] & 0x02 != 0); // R1
    s.set_button(Button::Select, p[5] & 0x10 != 0); // Share / Create
    s.set_button(Button::Start, p[5] & 0x20 != 0); // Options
    s.set_button(Button::LeftThumb, p[5] & 0x40 != 0); // L3
    s.set_button(Button::RightThumb, p[5] & 0x80 != 0); // R3

    s.set_button(Button::Mode, p[6] & 0x01 != 0); // PS
    s.set_button(Button::C, p[6] & 0x02 != 0); // Touchpad click

    s.set_trigger(Button::LeftTrigger2, f32::from(p[7]) / 255.0);
    s.set_trigger(Button::RightTrigger2, f32::from(p[8]) / 255.0);
    s
}

/// Decodes a Sony DualShock 4 HID input report:
/// - Report ID `0x01` (USB 64-byte or Bluetooth basic 10-byte, payload at offset 1),
/// - Report ID `0x11` (Bluetooth extended 78-byte, payload at offset 3).
pub fn decode_ds4(report: &[u8]) -> Option<RawGamepadState> {
    match *report.first()? {
        0x01 if report.len() >= 10 => Some(decode_sony_legacy_payload(&report[1..10])),
        0x11 if report.len() >= 12 => Some(decode_sony_legacy_payload(&report[3..12])),
        _ => None,
    }
}

/// Decodes the 10-byte DualSense extended payload (`LX, LY, RX, RY, L2, R2, seq, hat+face,
/// shoulders+menu, sys`).
fn decode_dualsense_payload(p: &[u8]) -> RawGamepadState {
    use gilrs::{Axis, Button};
    let mut s = RawGamepadState::default();
    s.set_axis(Axis::LeftStickX, norm_u8_stick(p[0], false));
    s.set_axis(Axis::LeftStickY, norm_u8_stick(p[1], true));
    s.set_axis(Axis::RightStickX, norm_u8_stick(p[2], false));
    s.set_axis(Axis::RightStickY, norm_u8_stick(p[3], true));

    s.set_trigger(Button::LeftTrigger2, f32::from(p[4]) / 255.0);
    s.set_trigger(Button::RightTrigger2, f32::from(p[5]) / 255.0);

    let [up, down, left, right] = decode_8way_hat(p[7] & 0x0F);
    s.set_dpad(up, down, left, right);
    s.set_button(Button::West, p[7] & 0x10 != 0); // Square
    s.set_button(Button::South, p[7] & 0x20 != 0); // Cross
    s.set_button(Button::East, p[7] & 0x40 != 0); // Circle
    s.set_button(Button::North, p[7] & 0x80 != 0); // Triangle

    s.set_button(Button::LeftTrigger, p[8] & 0x01 != 0); // L1
    s.set_button(Button::RightTrigger, p[8] & 0x02 != 0); // R1
    s.set_button(Button::Select, p[8] & 0x10 != 0); // Create
    s.set_button(Button::Start, p[8] & 0x20 != 0); // Options
    s.set_button(Button::LeftThumb, p[8] & 0x40 != 0); // L3
    s.set_button(Button::RightThumb, p[8] & 0x80 != 0); // R3

    s.set_button(Button::Mode, p[9] & 0x01 != 0); // PS
    s.set_button(Button::C, p[9] & 0x02 != 0); // Touchpad click
    s
}

/// Decodes a Sony DualSense / DualSense Edge HID input report:
/// - Report ID `0x01` with `len == 10` (Bluetooth basic HID compatibility mode),
/// - Report ID `0x01` with `len >= 11` (USB 64-byte full report, payload at offset 1),
/// - Report ID `0x31` with `len >= 12` (Bluetooth extended 78-byte report, payload at offset 2).
pub fn decode_dualsense(report: &[u8]) -> Option<RawGamepadState> {
    match *report.first()? {
        0x01 if report.len() == 10 => Some(decode_sony_legacy_payload(&report[1..10])),
        0x01 if report.len() >= 11 => Some(decode_dualsense_payload(&report[1..11])),
        0x31 if report.len() >= 12 => Some(decode_dualsense_payload(&report[2..12])),
        _ => None,
    }
}

/// Unpacks one Switch Pro 12-bit stick pair (`3` bytes) into `(-1.0..=1.0, -1.0..=1.0)` with up
/// positive. Standard `0x30` sticks rest near `2048` and physically span roughly `±1700` counts.
#[inline]
fn decode_switch_pro_stick(b: &[u8]) -> (f32, f32) {
    const CENTER: f32 = 2048.0;
    const SPAN: f32 = 1700.0;
    let raw_x = u16::from(b[0]) | (u16::from(b[1] & 0x0F) << 8);
    let raw_y = u16::from(b[1] >> 4) | (u16::from(b[2]) << 4);
    (
        ((f32::from(raw_x) - CENTER) / SPAN).clamp(-1.0, 1.0),
        ((f32::from(raw_y) - CENTER) / SPAN).clamp(-1.0, 1.0),
    )
}

/// Decodes a Nintendo Switch Pro Controller HID input report:
/// - Report ID `0x30` (standard full input report) and `0x21` (subcommand reply carrying the
///   same 12-byte input header),
/// - Report ID `0x3F` (simple HID report, default over Bluetooth/USB before mode switch).
pub fn decode_switch_pro(report: &[u8]) -> Option<RawGamepadState> {
    use gilrs::{Axis, Button};
    match *report.first()? {
        0x30 | 0x21 if report.len() >= 12 => {
            let mut s = RawGamepadState::default();
            let right_b = report[3];
            let shared_b = report[4];
            let left_b = report[5];

            // Position-based face buttons matching `Bindings::gamepad()`.
            s.set_button(Button::West, right_b & 0x01 != 0); // Y (left)
            s.set_button(Button::North, right_b & 0x02 != 0); // X (top)
            s.set_button(Button::South, right_b & 0x04 != 0); // B (bottom)
            s.set_button(Button::East, right_b & 0x08 != 0); // A (right)
            s.set_button(Button::RightTrigger, right_b & 0x40 != 0); // R
            s.set_button(Button::RightTrigger2, right_b & 0x80 != 0); // ZR (digital)

            s.set_button(Button::Select, shared_b & 0x01 != 0); // Minus
            s.set_button(Button::Start, shared_b & 0x02 != 0); // Plus
            s.set_button(Button::RightThumb, shared_b & 0x04 != 0); // R3
            s.set_button(Button::LeftThumb, shared_b & 0x08 != 0); // L3
            s.set_button(Button::Mode, shared_b & 0x10 != 0); // Home
            s.set_button(Button::C, shared_b & 0x20 != 0); // Capture

            s.set_dpad(
                left_b & 0x02 != 0,
                left_b & 0x01 != 0,
                left_b & 0x08 != 0,
                left_b & 0x04 != 0,
            );
            s.set_button(Button::LeftTrigger, left_b & 0x40 != 0); // L
            s.set_button(Button::LeftTrigger2, left_b & 0x80 != 0); // ZL (digital)

            let (lx, ly) = decode_switch_pro_stick(&report[6..9]);
            let (rx, ry) = decode_switch_pro_stick(&report[9..12]);
            s.set_axis(Axis::LeftStickX, lx);
            s.set_axis(Axis::LeftStickY, ly);
            s.set_axis(Axis::RightStickX, rx);
            s.set_axis(Axis::RightStickY, ry);
            Some(s)
        }
        0x3F if report.len() >= 12 => {
            let mut s = RawGamepadState::default();
            let b0 = report[1];
            let b1 = report[2];

            s.set_button(Button::South, b0 & 0x01 != 0); // B (bottom)
            s.set_button(Button::East, b0 & 0x02 != 0); // A (right)
            s.set_button(Button::West, b0 & 0x04 != 0); // Y (left)
            s.set_button(Button::North, b0 & 0x08 != 0); // X (top)
            s.set_button(Button::LeftTrigger, b0 & 0x10 != 0); // L
            s.set_button(Button::RightTrigger, b0 & 0x20 != 0); // R
            s.set_button(Button::LeftTrigger2, b0 & 0x40 != 0); // ZL
            s.set_button(Button::RightTrigger2, b0 & 0x80 != 0); // ZR

            s.set_button(Button::Select, b1 & 0x01 != 0); // Minus
            s.set_button(Button::Start, b1 & 0x02 != 0); // Plus
            s.set_button(Button::LeftThumb, b1 & 0x04 != 0); // L3
            s.set_button(Button::RightThumb, b1 & 0x08 != 0); // R3
            s.set_button(Button::Mode, b1 & 0x10 != 0); // Home
            s.set_button(Button::C, b1 & 0x20 != 0); // Capture

            let [up, down, left, right] = decode_8way_hat(report[3] & 0x0F);
            s.set_dpad(up, down, left, right);

            let lx = u16::from_le_bytes([report[4], report[5]]);
            let ly = u16::from_le_bytes([report[6], report[7]]);
            let rx = u16::from_le_bytes([report[8], report[9]]);
            let ry = u16::from_le_bytes([report[10], report[11]]);
            s.set_axis(Axis::LeftStickX, norm_u16_stick(lx, false));
            s.set_axis(Axis::LeftStickY, norm_u16_stick(ly, true));
            s.set_axis(Axis::RightStickX, norm_u16_stick(rx, false));
            s.set_axis(Axis::RightStickY, norm_u16_stick(ry, true));
            Some(s)
        }
        _ => None,
    }
}

// ---- Generic HID normalization & layout planning ----

/// Sign-extends an unsigned `bit_size`-bit two's-complement HID value into an `i32`.
#[inline]
pub fn sign_extend(raw: u32, bit_size: u16) -> i32 {
    if bit_size == 0 || bit_size >= 32 {
        raw as i32
    } else {
        let shift = 32 - u32::from(bit_size);
        ((raw << shift) as i32) >> shift
    }
}

/// Extracts a HID value into an `i64` respecting its descriptor's signedness and range, handling
/// broken descriptors where an unsigned `LogicalMax` sign-extended to a negative `i32`.
#[inline]
fn hid_value_and_bounds(
    raw: u32,
    bit_size: u16,
    logical_min: i32,
    logical_max: i32,
) -> (i64, i64, i64) {
    if logical_min < 0 {
        let val = i64::from(sign_extend(raw, bit_size));
        (val, i64::from(logical_min), i64::from(logical_max))
    } else {
        let min = i64::from(logical_min);
        let max = if logical_max >= logical_min {
            i64::from(logical_max)
        } else if bit_size > 0 && bit_size < 32 {
            (1i64 << bit_size) - 1
        } else {
            i64::from(u32::MAX)
        };
        (i64::from(raw), min, max)
    }
}

/// Normalizes a generic HID axis value (`raw` from `HidP_GetUsageValue`) over
/// `[logical_min, logical_max]` to `-1.0..=1.0`.
pub fn normalize_hid_axis(
    raw: u32,
    bit_size: u16,
    logical_min: i32,
    logical_max: i32,
    invert: bool,
) -> f32 {
    let (val, min, max) = hid_value_and_bounds(raw, bit_size, logical_min, logical_max);
    if max <= min {
        return 0.0;
    }
    let frac = ((val - min) as f64 / (max - min) as f64).clamp(0.0, 1.0);
    let v = frac * 2.0 - 1.0;
    let v = if invert { -v } else { v };
    v.clamp(-1.0, 1.0) as f32
}

/// Normalizes a generic HID unipolar trigger value over `[logical_min, logical_max]` to `0.0..=1.0`.
pub fn normalize_hid_trigger(raw: u32, bit_size: u16, logical_min: i32, logical_max: i32) -> f32 {
    let (val, min, max) = hid_value_and_bounds(raw, bit_size, logical_min, logical_max);
    if max <= min {
        return 0.0;
    }
    (((val - min) as f64) / ((max - min) as f64)).clamp(0.0, 1.0) as f32
}

/// Decodes a generic HID hat switch (`0x01:0x39`) supporting both 0-based and 1-based 4-way and
/// 8-way logical ranges into `[up, down, left, right]`.
pub fn decode_hat_switch(raw: i32, logical_min: i32, logical_max: i32) -> [bool; 4] {
    if raw < logical_min || raw > logical_max {
        return [false; 4];
    }
    let step = raw - logical_min;
    let span = logical_max - logical_min;
    match span {
        7 => decode_8way_hat(step as u8),
        3 => match step {
            0 => [true, false, false, false],
            1 => [false, false, false, true],
            2 => [false, true, false, false],
            3 => [false, false, true, false],
            _ => [false; 4],
        },
        _ => [false; 4],
    }
}

/// Maps 1-based HID Button Page (`0x09`) usage numbers to [`gilrs::Button`].
pub const fn hid_button_usage_to_gilrs(usage: u16) -> Option<gilrs::Button> {
    use gilrs::Button::*;
    Some(match usage {
        1 => South,
        2 => East,
        3 => West,
        4 => North,
        5 => LeftTrigger,
        6 => RightTrigger,
        7 => LeftTrigger2,
        8 => RightTrigger2,
        9 => Select,
        10 => Start,
        11 => LeftThumb,
        12 => RightThumb,
        13 => Mode,
        14 => C,
        15 => Z,
        16 => DPadUp,
        17 => DPadDown,
        18 => DPadLeft,
        19 => DPadRight,
        _ => return None,
    })
}

/// Descriptor metadata for one generic HID value cap extracted at device arrival.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GenericValueCap {
    pub report_id: u8,
    pub usage_page: u16,
    pub usage: u16,
    pub link_collection: u16,
    pub bit_size: u16,
    pub logical_min: i32,
    pub logical_max: i32,
}

/// Role assigned to a generic HID value cap during device arrival planning.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GenericValueRole {
    Axis { axis: gilrs::Axis, invert: bool },
    Trigger(gilrs::Button),
    Hat,
}

/// A planned generic HID value cap with its assigned gamepad role.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlannedValueCap {
    pub cap: GenericValueCap,
    pub role: GenericValueRole,
}

/// Assigns gamepad roles to a generic HID device's value caps based on which usages its
/// descriptor actually exposes.
pub fn plan_generic_value_caps(caps: &[GenericValueCap]) -> Vec<PlannedValueCap> {
    use gilrs::{Axis, Button};

    let has = |page: u16, usage: u16| {
        caps.iter()
            .any(|c| c.usage_page == page && c.usage == usage)
    };
    let has_z = has(HID_USAGE_PAGE_GENERIC, 0x32);
    let has_rx = has(HID_USAGE_PAGE_GENERIC, 0x33);
    let has_ry = has(HID_USAGE_PAGE_GENERIC, 0x34);
    let has_rz = has(HID_USAGE_PAGE_GENERIC, 0x35);
    let has_sim_triggers =
        has(HID_USAGE_PAGE_SIMULATION, 0xC4) || has(HID_USAGE_PAGE_SIMULATION, 0xC5);

    let mut out = Vec::with_capacity(caps.len());
    for &cap in caps {
        let role = match (cap.usage_page, cap.usage) {
            (HID_USAGE_PAGE_GENERIC, 0x30) => Some(GenericValueRole::Axis {
                axis: Axis::LeftStickX,
                invert: false,
            }),
            (HID_USAGE_PAGE_GENERIC, 0x31) => Some(GenericValueRole::Axis {
                axis: Axis::LeftStickY,
                invert: true,
            }),
            (HID_USAGE_PAGE_GENERIC, 0x39) => Some(GenericValueRole::Hat),
            (HID_USAGE_PAGE_SIMULATION, 0xC5) => {
                Some(GenericValueRole::Trigger(Button::LeftTrigger2))
            }
            (HID_USAGE_PAGE_SIMULATION, 0xC4) => {
                Some(GenericValueRole::Trigger(Button::RightTrigger2))
            }
            (HID_USAGE_PAGE_GENERIC, 0x32) => {
                if has_z && has_rz {
                    Some(GenericValueRole::Axis {
                        axis: Axis::RightStickX,
                        invert: false,
                    })
                } else if has_rx && has_ry && !has_sim_triggers {
                    Some(GenericValueRole::Trigger(Button::LeftTrigger2))
                } else {
                    Some(GenericValueRole::Axis {
                        axis: Axis::LeftZ,
                        invert: false,
                    })
                }
            }
            (HID_USAGE_PAGE_GENERIC, 0x35) => {
                if has_z && has_rz {
                    Some(GenericValueRole::Axis {
                        axis: Axis::RightStickY,
                        invert: true,
                    })
                } else if has_rx && has_ry && !has_sim_triggers {
                    Some(GenericValueRole::Trigger(Button::RightTrigger2))
                } else {
                    Some(GenericValueRole::Axis {
                        axis: Axis::RightZ,
                        invert: false,
                    })
                }
            }
            (HID_USAGE_PAGE_GENERIC, 0x33) => {
                if has_z && has_rz {
                    if has_sim_triggers {
                        Some(GenericValueRole::Axis {
                            axis: Axis::LeftZ,
                            invert: false,
                        })
                    } else {
                        Some(GenericValueRole::Trigger(Button::LeftTrigger2))
                    }
                } else {
                    Some(GenericValueRole::Axis {
                        axis: Axis::RightStickX,
                        invert: false,
                    })
                }
            }
            (HID_USAGE_PAGE_GENERIC, 0x34) => {
                if has_z && has_rz {
                    if has_sim_triggers {
                        Some(GenericValueRole::Axis {
                            axis: Axis::RightZ,
                            invert: false,
                        })
                    } else {
                        Some(GenericValueRole::Trigger(Button::RightTrigger2))
                    }
                } else {
                    Some(GenericValueRole::Axis {
                        axis: Axis::RightStickY,
                        invert: true,
                    })
                }
            }
            _ => None,
        };
        if let Some(role) = role {
            out.push(PlannedValueCap { cap, role });
        }
    }
    out
}

/// Applies pre-extracted generic HID value readings and active button usages into a
/// [`RawGamepadState`]. Pure helper shared by the Win32 `HidP_*` reader and unit tests.
pub fn assemble_generic_hid_state(
    values: &[(PlannedValueCap, u32)],
    pressed_button_usages: &[u16],
) -> RawGamepadState {
    let mut s = RawGamepadState::default();
    let mut has_analog_lt = false;
    let mut has_analog_rt = false;

    for &(planned, raw) in values {
        let c = planned.cap;
        match planned.role {
            GenericValueRole::Axis { axis, invert } => {
                let v = normalize_hid_axis(raw, c.bit_size, c.logical_min, c.logical_max, invert);
                s.set_axis(axis, v);
            }
            GenericValueRole::Trigger(btn) => {
                let v = normalize_hid_trigger(raw, c.bit_size, c.logical_min, c.logical_max);
                s.set_trigger(btn, v);
                if btn == gilrs::Button::LeftTrigger2 {
                    has_analog_lt = true;
                } else if btn == gilrs::Button::RightTrigger2 {
                    has_analog_rt = true;
                }
            }
            GenericValueRole::Hat => {
                let val = if c.logical_min < 0 {
                    sign_extend(raw, c.bit_size)
                } else {
                    raw as i32
                };
                let [up, down, left, right] = decode_hat_switch(val, c.logical_min, c.logical_max);
                s.set_dpad(up, down, left, right);
            }
        }
    }

    for &usage in pressed_button_usages {
        if let Some(btn) = hid_button_usage_to_gilrs(usage) {
            if (btn == gilrs::Button::LeftTrigger2 && has_analog_lt)
                || (btn == gilrs::Button::RightTrigger2 && has_analog_rt)
            {
                // Preserve analog trigger travel rather than slamming to 1.0 when a controller
                // also reports a digital trigger switch bit.
                continue;
            }
            s.set_button(btn, true);
        }
    }

    s
}

// ---- Platform backend ----

#[cfg(windows)]
#[allow(clippy::upper_case_acronyms, non_camel_case_types)]
mod win32 {
    use std::ffi::c_void;
    use std::mem::{size_of, zeroed};
    use std::ptr::{null, null_mut};
    use std::sync::{Arc, Mutex};
    use std::thread::{self, JoinHandle};
    use std::time::Instant;

    use super::{
        DeviceSnapshot, GenericValueCap, GenericValueRole, GilrsAxisFilter,
        HID_USAGE_GENERIC_GAMEPAD, HID_USAGE_GENERIC_JOYSTICK, HID_USAGE_PAGE_BUTTON,
        HID_USAGE_PAGE_GENERIC, PlannedValueCap, Protocol, RawGamepadState, classify_protocol,
        decode_ds4, decode_dualsense, decode_hat_switch, decode_switch_pro, device_key_from_path,
        fallback_device_name, hid_button_usage_to_gilrs, normalize_hid_axis, normalize_hid_trigger,
        plan_generic_value_caps, raw_hid_disabled, should_claim_device, sign_extend,
    };

    type HWND = *mut c_void;
    type HINSTANCE = *mut c_void;
    type HANDLE = *mut c_void;
    type WPARAM = usize;
    type LPARAM = isize;
    type LRESULT = isize;
    type NTSTATUS = i32;

    const THREAD_PRIORITY_HIGHEST: i32 = 2;
    const HWND_MESSAGE: HWND = (-3isize) as HWND;
    const GWLP_USERDATA: i32 = -21;
    const ERROR_CLASS_ALREADY_EXISTS: u32 = 1410;

    const WM_DESTROY: u32 = 0x0002;
    const WM_CLOSE: u32 = 0x0010;
    const WM_INPUT_DEVICE_CHANGE: u32 = 0x00FE;
    const WM_INPUT: u32 = 0x00FF;

    const GIDC_ARRIVAL: WPARAM = 1;
    const GIDC_REMOVAL: WPARAM = 2;
    const RIM_INPUT: WPARAM = 0;

    const RIDEV_INPUTSINK: u32 = 0x0000_0100;
    const RIDEV_DEVNOTIFY: u32 = 0x0000_2000;

    const RID_INPUT: u32 = 0x1000_0003;
    const RIM_TYPEHID: u32 = 2;

    const RIDI_PREPARSEDDATA: u32 = 0x2000_0005;
    const RIDI_DEVICENAME: u32 = 0x2000_0007;
    const RIDI_DEVICEINFO: u32 = 0x2000_000b;

    const HIDP_INPUT: i32 = 0;
    const HIDP_STATUS_SUCCESS: NTSTATUS = 0x0011_0000;

    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    const OPEN_EXISTING: u32 = 3;
    const INVALID_HANDLE_VALUE: HANDLE = (-1isize) as HANDLE;

    #[repr(C)]
    struct WNDCLASSEXW {
        cb_size: u32,
        style: u32,
        lpfn_wnd_proc: Option<unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT>,
        cb_cls_extra: i32,
        cb_wnd_extra: i32,
        h_instance: HINSTANCE,
        h_icon: HANDLE,
        h_cursor: HANDLE,
        hbr_background: HANDLE,
        lpsz_menu_name: *const u16,
        lpsz_class_name: *const u16,
        h_icon_sm: HANDLE,
    }

    #[repr(C)]
    struct POINT {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    struct MSG {
        hwnd: HWND,
        message: u32,
        w_param: WPARAM,
        l_param: LPARAM,
        time: u32,
        pt: POINT,
    }

    #[repr(C)]
    struct RAWINPUTDEVICE {
        us_usage_page: u16,
        us_usage: u16,
        dw_flags: u32,
        hwnd_target: HWND,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct RAWINPUTDEVICELIST {
        h_device: HANDLE,
        dw_type: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct RAWINPUTHEADER {
        dw_type: u32,
        dw_size: u32,
        h_device: HANDLE,
        w_param: WPARAM,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct RID_DEVICE_INFO_HID {
        dw_vendor_id: u32,
        dw_product_id: u32,
        dw_version_number: u32,
        us_usage_page: u16,
        us_usage: u16,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    union RID_DEVICE_INFO_UNION {
        hid: RID_DEVICE_INFO_HID,
        _keyboard_pad: [u32; 6],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct RID_DEVICE_INFO {
        cb_size: u32,
        dw_type: u32,
        u: RID_DEVICE_INFO_UNION,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct HIDP_CAPS {
        usage: u16,
        usage_page: u16,
        input_report_byte_length: u16,
        output_report_byte_length: u16,
        feature_report_byte_length: u16,
        reserved: [u16; 17],
        number_link_collection_nodes: u16,
        number_input_button_caps: u16,
        number_input_value_caps: u16,
        number_input_data_indices: u16,
        number_output_button_caps: u16,
        number_output_value_caps: u16,
        number_output_data_indices: u16,
        number_feature_button_caps: u16,
        number_feature_value_caps: u16,
        number_feature_data_indices: u16,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct HIDP_RANGE {
        usage_min: u16,
        usage_max: u16,
        string_min: u16,
        string_max: u16,
        designator_min: u16,
        designator_max: u16,
        data_index_min: u16,
        data_index_max: u16,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct HIDP_NOT_RANGE {
        usage: u16,
        reserved1: u16,
        string_index: u16,
        reserved2: u16,
        designator_index: u16,
        reserved3: u16,
        data_index: u16,
        reserved4: u16,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    union HIDP_CAPS_UNION {
        range: HIDP_RANGE,
        not_range: HIDP_NOT_RANGE,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct HIDP_BUTTON_CAPS {
        usage_page: u16,
        report_id: u8,
        is_alias: u8,
        bit_field: u16,
        link_collection: u16,
        link_usage: u16,
        link_usage_page: u16,
        is_range: u8,
        is_string_range: u8,
        is_designator_range: u8,
        is_absolute: u8,
        report_count: u16,
        reserved2: u16,
        reserved: [u32; 9],
        u: HIDP_CAPS_UNION,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct HIDP_VALUE_CAPS {
        usage_page: u16,
        report_id: u8,
        is_alias: u8,
        bit_field: u16,
        link_collection: u16,
        link_usage: u16,
        link_usage_page: u16,
        is_range: u8,
        is_string_range: u8,
        is_designator_range: u8,
        is_absolute: u8,
        has_null: u8,
        reserved: u8,
        bit_size: u16,
        report_count: u16,
        reserved2: [u16; 5],
        units_exp: u32,
        units: u32,
        logical_min: i32,
        logical_max: i32,
        physical_min: i32,
        physical_max: i32,
        u: HIDP_CAPS_UNION,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThread() -> HANDLE;
        fn SetThreadPriority(h_thread: HANDLE, n_priority: i32) -> i32;
        fn GetModuleHandleW(lp_module_name: *const u16) -> HINSTANCE;
        fn GetLastError() -> u32;
        fn CreateFileW(
            lp_file_name: *const u16,
            dw_desired_access: u32,
            dw_share_mode: u32,
            lp_security_attributes: *mut c_void,
            dw_creation_disposition: u32,
            dw_flags_and_attributes: u32,
            h_template_file: HANDLE,
        ) -> HANDLE;
        fn CloseHandle(h_object: HANDLE) -> i32;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterClassExW(wnd_class: *const WNDCLASSEXW) -> u16;
        fn CreateWindowExW(
            dw_ex_style: u32,
            lp_class_name: *const u16,
            lp_window_name: *const u16,
            dw_style: u32,
            x: i32,
            y: i32,
            n_width: i32,
            n_height: i32,
            h_wnd_parent: HWND,
            h_menu: HANDLE,
            h_instance: HINSTANCE,
            lp_param: *mut c_void,
        ) -> HWND;
        fn DestroyWindow(h_wnd: HWND) -> i32;
        fn DefWindowProcW(h_wnd: HWND, msg: u32, w_param: WPARAM, l_param: LPARAM) -> LRESULT;
        fn GetMessageW(
            lp_msg: *mut MSG,
            h_wnd: HWND,
            w_msg_filter_min: u32,
            w_msg_filter_max: u32,
        ) -> i32;
        fn TranslateMessage(lp_msg: *const MSG) -> i32;
        fn DispatchMessageW(lp_msg: *const MSG) -> LRESULT;
        fn PostMessageW(h_wnd: HWND, msg: u32, w_param: WPARAM, l_param: LPARAM) -> i32;
        fn PostQuitMessage(n_exit_code: i32);
        fn SetWindowLongPtrW(h_wnd: HWND, n_index: i32, dw_new_long: isize) -> isize;
        fn GetWindowLongPtrW(h_wnd: HWND, n_index: i32) -> isize;
        fn RegisterRawInputDevices(
            p_raw_input_devices: *const RAWINPUTDEVICE,
            ui_num_devices: u32,
            cb_size: u32,
        ) -> i32;
        fn GetRawInputDeviceList(
            p_raw_input_device_list: *mut RAWINPUTDEVICELIST,
            pui_num_devices: *mut u32,
            cb_size: u32,
        ) -> u32;
        fn GetRawInputDeviceInfoW(
            h_device: HANDLE,
            ui_command: u32,
            p_data: *mut c_void,
            pcb_size: *mut u32,
        ) -> u32;
        fn GetRawInputData(
            h_raw_input: HANDLE,
            ui_command: u32,
            p_data: *mut c_void,
            pcb_size: *mut u32,
            cb_size_header: u32,
        ) -> u32;
    }

    #[link(name = "hid")]
    unsafe extern "system" {
        fn HidD_GetProductString(
            hid_device_object: HANDLE,
            buffer: *mut c_void,
            buffer_length: u32,
        ) -> u8;
        fn HidP_GetCaps(preparsed_data: *const c_void, capabilities: *mut HIDP_CAPS) -> NTSTATUS;
        fn HidP_GetButtonCaps(
            report_type: i32,
            button_caps: *mut HIDP_BUTTON_CAPS,
            button_caps_length: *mut u16,
            preparsed_data: *const c_void,
        ) -> NTSTATUS;
        fn HidP_GetValueCaps(
            report_type: i32,
            value_caps: *mut HIDP_VALUE_CAPS,
            value_caps_length: *mut u16,
            preparsed_data: *const c_void,
        ) -> NTSTATUS;
        fn HidP_GetUsages(
            report_type: i32,
            usage_page: u16,
            link_collection: u16,
            usage_list: *mut u16,
            usage_length: *mut u32,
            preparsed_data: *const c_void,
            report: *mut u8,
            report_length: u32,
        ) -> NTSTATUS;
        fn HidP_GetUsageValue(
            report_type: i32,
            usage_page: u16,
            link_collection: u16,
            usage: u16,
            usage_value: *mut u32,
            preparsed_data: *const c_void,
            report: *const u8,
            report_length: u32,
        ) -> NTSTATUS;
    }

    /// Pre-parsed generic HID layout cached once on device arrival so `WM_INPUT` performs zero
    /// allocations.
    struct GenericHidLayout {
        preparsed: Vec<u8>,
        input_report_len: usize,
        planned_values: Vec<PlannedValueCap>,
        button_report_ids: Vec<u8>,
        max_button_usages: usize,
        has_analog_lt: bool,
        has_analog_rt: bool,
    }

    impl GenericHidLayout {
        fn build(h_device: HANDLE) -> Option<Self> {
            let mut size: u32 = 0;
            // SAFETY: Query required buffer length for preparsed data.
            let rc = unsafe {
                GetRawInputDeviceInfoW(h_device, RIDI_PREPARSEDDATA, null_mut(), &mut size)
            };
            if rc == u32::MAX || size == 0 {
                return None;
            }
            let mut preparsed = vec![0u8; size as usize];
            let mut actual = size;
            // SAFETY: `preparsed` has `size` writable bytes.
            let rc = unsafe {
                GetRawInputDeviceInfoW(
                    h_device,
                    RIDI_PREPARSEDDATA,
                    preparsed.as_mut_ptr().cast(),
                    &mut actual,
                )
            };
            if rc == u32::MAX {
                return None;
            }

            let mut caps: HIDP_CAPS = unsafe { zeroed() };
            // SAFETY: `preparsed` holds valid HID preparsed data from Windows.
            if unsafe { HidP_GetCaps(preparsed.as_ptr().cast(), &mut caps) } != HIDP_STATUS_SUCCESS
            {
                return None;
            }

            let mut max_button_usages = 0usize;
            let mut button_report_ids = Vec::new();
            let mut btn_len = caps.number_input_button_caps;
            if btn_len > 0 {
                let mut btn_caps: Vec<HIDP_BUTTON_CAPS> =
                    vec![unsafe { zeroed() }; usize::from(btn_len)];
                // SAFETY: `btn_caps` has `btn_len` elements.
                if unsafe {
                    HidP_GetButtonCaps(
                        HIDP_INPUT,
                        btn_caps.as_mut_ptr(),
                        &mut btn_len,
                        preparsed.as_ptr().cast(),
                    )
                } == HIDP_STATUS_SUCCESS
                {
                    for bc in &btn_caps[..usize::from(btn_len)] {
                        if bc.usage_page == HID_USAGE_PAGE_BUTTON {
                            if !button_report_ids.contains(&bc.report_id) {
                                button_report_ids.push(bc.report_id);
                            }
                            let count = if bc.is_range != 0 {
                                // SAFETY: `is_range != 0` selects the `range` union arm.
                                let r = unsafe { bc.u.range };
                                usize::from(r.usage_max.saturating_sub(r.usage_min)) + 1
                            } else {
                                1
                            };
                            max_button_usages = max_button_usages.saturating_add(count);
                        }
                    }
                }
            }

            let mut raw_value_caps = Vec::new();
            let mut val_len = caps.number_input_value_caps;
            if val_len > 0 {
                let mut val_caps: Vec<HIDP_VALUE_CAPS> =
                    vec![unsafe { zeroed() }; usize::from(val_len)];
                // SAFETY: `val_caps` has `val_len` elements.
                if unsafe {
                    HidP_GetValueCaps(
                        HIDP_INPUT,
                        val_caps.as_mut_ptr(),
                        &mut val_len,
                        preparsed.as_ptr().cast(),
                    )
                } == HIDP_STATUS_SUCCESS
                {
                    for vc in &val_caps[..usize::from(val_len)] {
                        if vc.is_range != 0 {
                            // SAFETY: `is_range != 0` selects the `range` union arm.
                            let r = unsafe { vc.u.range };
                            for usage in r.usage_min..=r.usage_max {
                                raw_value_caps.push(GenericValueCap {
                                    report_id: vc.report_id,
                                    usage_page: vc.usage_page,
                                    usage,
                                    link_collection: vc.link_collection,
                                    bit_size: vc.bit_size,
                                    logical_min: vc.logical_min,
                                    logical_max: vc.logical_max,
                                });
                            }
                        } else {
                            // SAFETY: `is_range == 0` selects the `not_range` union arm.
                            let nr = unsafe { vc.u.not_range };
                            raw_value_caps.push(GenericValueCap {
                                report_id: vc.report_id,
                                usage_page: vc.usage_page,
                                usage: nr.usage,
                                link_collection: vc.link_collection,
                                bit_size: vc.bit_size,
                                logical_min: vc.logical_min,
                                logical_max: vc.logical_max,
                            });
                        }
                    }
                }
            }

            let planned_values = plan_generic_value_caps(&raw_value_caps);
            let has_analog_lt = planned_values
                .iter()
                .any(|p| p.role == GenericValueRole::Trigger(gilrs::Button::LeftTrigger2));
            let has_analog_rt = planned_values
                .iter()
                .any(|p| p.role == GenericValueRole::Trigger(gilrs::Button::RightTrigger2));

            Some(Self {
                preparsed,
                input_report_len: usize::from(caps.input_report_byte_length),
                planned_values,
                button_report_ids,
                max_button_usages: max_button_usages.max(32),
                has_analog_lt,
                has_analog_rt,
            })
        }

        /// Decodes one HID input report in-place using `usages_scratch` with zero heap
        /// allocations.
        fn decode(
            &self,
            report: &mut [u8],
            usages_scratch: &mut Vec<u16>,
        ) -> Option<RawGamepadState> {
            if report.is_empty() || report.len() < self.input_report_len {
                return None;
            }
            let report_id = report[0];
            let report_matches = self
                .planned_values
                .iter()
                .any(|p| p.cap.report_id == 0 || p.cap.report_id == report_id)
                || self
                    .button_report_ids
                    .iter()
                    .any(|&rid| rid == 0 || rid == report_id);
            if !report_matches {
                return None;
            }

            let mut state = RawGamepadState::default();
            let report_len = report.len() as u32;

            for planned in &self.planned_values {
                let c = planned.cap;
                if c.report_id != 0 && c.report_id != report_id {
                    continue;
                }
                let mut raw = 0u32;
                // SAFETY: `preparsed` is valid and `report` has `report_len` readable bytes.
                let status = unsafe {
                    HidP_GetUsageValue(
                        HIDP_INPUT,
                        c.usage_page,
                        c.link_collection,
                        c.usage,
                        &mut raw,
                        self.preparsed.as_ptr().cast(),
                        report.as_ptr(),
                        report_len,
                    )
                };
                if status != HIDP_STATUS_SUCCESS {
                    continue;
                }
                match planned.role {
                    GenericValueRole::Axis { axis, invert } => {
                        state.set_axis(
                            axis,
                            normalize_hid_axis(
                                raw,
                                c.bit_size,
                                c.logical_min,
                                c.logical_max,
                                invert,
                            ),
                        );
                    }
                    GenericValueRole::Trigger(btn) => {
                        state.set_trigger(
                            btn,
                            normalize_hid_trigger(raw, c.bit_size, c.logical_min, c.logical_max),
                        );
                    }
                    GenericValueRole::Hat => {
                        let val = if c.logical_min < 0 {
                            sign_extend(raw, c.bit_size)
                        } else {
                            raw as i32
                        };
                        let [up, down, left, right] =
                            decode_hat_switch(val, c.logical_min, c.logical_max);
                        state.set_dpad(up, down, left, right);
                    }
                }
            }

            if self.max_button_usages > 0 {
                if usages_scratch.len() < self.max_button_usages {
                    usages_scratch.resize(self.max_button_usages, 0);
                }
                let mut usage_count = usages_scratch.len() as u32;
                // SAFETY: `usages_scratch` has `usage_count` writable `u16`s and `report` has
                // `report_len` bytes.
                let status = unsafe {
                    HidP_GetUsages(
                        HIDP_INPUT,
                        HID_USAGE_PAGE_BUTTON,
                        0,
                        usages_scratch.as_mut_ptr(),
                        &mut usage_count,
                        self.preparsed.as_ptr().cast(),
                        report.as_mut_ptr(),
                        report_len,
                    )
                };
                if status == HIDP_STATUS_SUCCESS {
                    let count = (usage_count as usize).min(usages_scratch.len());
                    for &usage in &usages_scratch[..count] {
                        if let Some(btn) = hid_button_usage_to_gilrs(usage) {
                            if (btn == gilrs::Button::LeftTrigger2 && self.has_analog_lt)
                                || (btn == gilrs::Button::RightTrigger2 && self.has_analog_rt)
                            {
                                continue;
                            }
                            state.set_button(btn, true);
                        }
                    }
                }
            }

            Some(state)
        }
    }

    struct SharedDevice {
        key: u64,
        vendor_id: u16,
        product_id: u16,
        name: String,
        state: RawGamepadState,
        filtered_axes: [f32; crate::bindings::AXES.len()],
        game_taps: u32,
        ui_taps: u32,
        fresh_report: Option<Instant>,
        has_report: bool,
    }

    #[derive(Default)]
    struct SharedState {
        devices: Vec<SharedDevice>,
    }

    #[derive(Default)]
    struct ControlState {
        stop: bool,
        hwnd: isize,
    }

    struct Shared {
        state: Mutex<SharedState>,
        control: Mutex<ControlState>,
    }

    impl Shared {
        fn lock(&self) -> std::sync::MutexGuard<'_, SharedState> {
            self.state.lock().unwrap_or_else(|e| e.into_inner())
        }

        fn lock_control(&self) -> std::sync::MutexGuard<'_, ControlState> {
            self.control.lock().unwrap_or_else(|e| e.into_inner())
        }

        fn is_stopped(&self) -> bool {
            self.lock_control().stop
        }
    }

    /// Thread-local entry owned exclusively by the `WM_INPUT` message loop thread.
    struct ThreadDevice {
        handle: HANDLE,
        key: u64,
        protocol: Protocol,
        generic: Option<GenericHidLayout>,
        prev_state: RawGamepadState,
        axis_filter: GilrsAxisFilter,
    }

    struct ThreadCtx {
        shared: Arc<Shared>,
        devices: Vec<ThreadDevice>,
        ignored: Vec<HANDLE>,
        /// Reusable buffer for `GetRawInputData` — zero allocations on the hot `WM_INPUT` path.
        raw_buf: Vec<u8>,
        /// Reusable buffer for `HidP_GetUsages` — zero allocations on the hot `WM_INPUT` path.
        usages_scratch: Vec<u16>,
    }

    impl ThreadCtx {
        fn new(shared: Arc<Shared>) -> Self {
            Self {
                shared,
                devices: Vec::new(),
                ignored: Vec::new(),
                raw_buf: vec![0u8; 1024],
                usages_scratch: vec![0u16; 64],
            }
        }

        fn inspect_and_add(&mut self, handle: HANDLE) {
            if handle.is_null()
                || self.devices.iter().any(|d| d.handle == handle)
                || self.ignored.contains(&handle)
            {
                return;
            }
            let Some((vid, pid, usage_page, usage)) = query_device_info(handle) else {
                return;
            };
            let path = query_device_path(handle).unwrap_or_default();
            if !should_claim_device(vid, pid, usage_page, usage, &path) {
                self.ignored.push(handle);
                return;
            }

            let protocol = classify_protocol(vid, pid);
            let generic = if protocol == Protocol::GenericHid {
                let Some(layout) = GenericHidLayout::build(handle) else {
                    self.ignored.push(handle);
                    return;
                };
                if layout.max_button_usages > self.usages_scratch.len() {
                    self.usages_scratch.resize(layout.max_button_usages, 0);
                }
                Some(layout)
            } else {
                None
            };

            let key = if path.is_empty() {
                handle as usize as u64
            } else {
                device_key_from_path(&path)
            };
            let name = query_product_name(&path)
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| fallback_device_name(vid, pid));

            self.devices.push(ThreadDevice {
                handle,
                key,
                protocol,
                generic,
                prev_state: RawGamepadState::default(),
                axis_filter: GilrsAxisFilter::new(),
            });

            let mut shared = self.shared.lock();
            if !shared.devices.iter().any(|d| d.key == key) {
                shared.devices.push(SharedDevice {
                    key,
                    vendor_id: vid,
                    product_id: pid,
                    name,
                    state: RawGamepadState::default(),
                    filtered_axes: [0.0; crate::bindings::AXES.len()],
                    game_taps: 0,
                    ui_taps: 0,
                    fresh_report: None,
                    has_report: false,
                });
            }
        }

        fn remove_device(&mut self, handle: HANDLE) {
            self.ignored.retain(|&h| h != handle);
            if let Some(pos) = self.devices.iter().position(|d| d.handle == handle) {
                let removed = self.devices.swap_remove(pos);
                // Only drop from shared state if no other live handle shares this key.
                if !self.devices.iter().any(|d| d.key == removed.key) {
                    let mut shared = self.shared.lock();
                    shared.devices.retain(|d| d.key != removed.key);
                }
            }
        }

        fn enumerate_existing(&mut self) {
            let mut count: u32 = 0;
            let elem_size = size_of::<RAWINPUTDEVICELIST>() as u32;
            // SAFETY: Query device list count.
            if unsafe { GetRawInputDeviceList(null_mut(), &mut count, elem_size) } != 0
                || count == 0
            {
                return;
            }
            let mut list: Vec<RAWINPUTDEVICELIST> = vec![unsafe { zeroed() }; count as usize];
            let mut actual = count;
            // SAFETY: `list` has `count` writable entries.
            let n = unsafe { GetRawInputDeviceList(list.as_mut_ptr(), &mut actual, elem_size) };
            if n == u32::MAX {
                return;
            }
            for item in &list[..(n as usize).min(list.len())] {
                if item.dw_type == RIM_TYPEHID {
                    self.inspect_and_add(item.h_device);
                }
            }
        }

        /// Hot `WM_INPUT` handler: reuses `self.raw_buf` and `self.usages_scratch` for zero
        /// steady-state heap allocations.
        fn on_wm_input(&mut self, h_raw_input: HANDLE) {
            let header_size = size_of::<RAWINPUTHEADER>() as u32;
            let mut size: u32 = 0;
            // SAFETY: Query required `RAWINPUT` buffer size.
            if unsafe {
                GetRawInputData(h_raw_input, RID_INPUT, null_mut(), &mut size, header_size)
            } != 0
                || size == 0
            {
                return;
            }
            let need = size as usize;
            if self.raw_buf.len() < need {
                self.raw_buf.resize(need, 0);
            }
            let mut actual = size;
            // SAFETY: `self.raw_buf` has at least `size` writable bytes.
            let copied = unsafe {
                GetRawInputData(
                    h_raw_input,
                    RID_INPUT,
                    self.raw_buf.as_mut_ptr().cast(),
                    &mut actual,
                    header_size,
                )
            };
            let data_offset = size_of::<RAWINPUTHEADER>() + 8;
            if copied == u32::MAX || (copied as usize) < data_offset {
                return;
            }

            // SAFETY: `copied >= size_of::<RAWINPUTHEADER>() + 8`; read unaligned header and RAWHID.
            let header: RAWINPUTHEADER =
                unsafe { std::ptr::read_unaligned(self.raw_buf.as_ptr().cast()) };
            if header.dw_type != RIM_TYPEHID {
                return;
            }
            let hid_off = size_of::<RAWINPUTHEADER>();
            let size_hid = u32::from_ne_bytes([
                self.raw_buf[hid_off],
                self.raw_buf[hid_off + 1],
                self.raw_buf[hid_off + 2],
                self.raw_buf[hid_off + 3],
            ]) as usize;
            let count = u32::from_ne_bytes([
                self.raw_buf[hid_off + 4],
                self.raw_buf[hid_off + 5],
                self.raw_buf[hid_off + 6],
                self.raw_buf[hid_off + 7],
            ]) as usize;
            if size_hid == 0 || count == 0 {
                return;
            }
            let total_hid = size_hid.saturating_mul(count);
            if data_offset.saturating_add(total_hid) > copied as usize {
                return;
            }

            if self.ignored.contains(&header.h_device) {
                return;
            }
            let dev_idx = match self
                .devices
                .iter()
                .position(|d| d.handle == header.h_device)
            {
                Some(i) => i,
                None => {
                    self.inspect_and_add(header.h_device);
                    match self
                        .devices
                        .iter()
                        .position(|d| d.handle == header.h_device)
                    {
                        Some(i) => i,
                        None => return,
                    }
                }
            };

            let now = Instant::now();
            let mut updated = false;
            let mut new_taps = 0u32;
            let dev = &mut self.devices[dev_idx];

            for i in 0..count {
                let start = data_offset + i * size_hid;
                let end = start + size_hid;
                let decoded = match dev.protocol {
                    Protocol::DualShock4 => decode_ds4(&self.raw_buf[start..end]),
                    Protocol::DualSense => decode_dualsense(&self.raw_buf[start..end]),
                    Protocol::SwitchPro => decode_switch_pro(&self.raw_buf[start..end]),
                    Protocol::GenericHid => dev.generic.as_ref().and_then(|layout| {
                        layout.decode(&mut self.raw_buf[start..end], &mut self.usages_scratch)
                    }),
                };
                if let Some(mut next_state) = decoded {
                    next_state.apply_trigger_hysteresis(&dev.prev_state);
                    new_taps |= next_state.rising_edges(&dev.prev_state);
                    dev.axis_filter.update(&next_state);
                    dev.prev_state = next_state;
                    updated = true;
                }
            }

            if updated {
                let key = dev.key;
                let final_state = dev.prev_state;
                let final_filtered = *dev.axis_filter.axes();
                let mut shared = self.shared.lock();
                if let Some(slot) = shared.devices.iter_mut().find(|d| d.key == key) {
                    slot.state = final_state;
                    slot.filtered_axes = final_filtered;
                    slot.game_taps |= new_taps;
                    slot.ui_taps |= new_taps;
                    slot.fresh_report = Some(now);
                    slot.has_report = true;
                }
            }
        }
    }

    fn query_device_info(handle: HANDLE) -> Option<(u16, u16, u16, u16)> {
        let mut info: RID_DEVICE_INFO = unsafe { zeroed() };
        let mut size = size_of::<RID_DEVICE_INFO>() as u32;
        info.cb_size = size;
        // SAFETY: `info` is initialized with `cb_size = size_of::<RID_DEVICE_INFO>()`.
        let rc = unsafe {
            GetRawInputDeviceInfoW(
                handle,
                RIDI_DEVICEINFO,
                (&mut info as *mut RID_DEVICE_INFO).cast(),
                &mut size,
            )
        };
        if rc == u32::MAX || info.dw_type != RIM_TYPEHID {
            return None;
        }
        // SAFETY: `info.dw_type == RIM_TYPEHID` selects the `hid` union arm.
        let hid = unsafe { info.u.hid };
        Some((
            hid.dw_vendor_id as u16,
            hid.dw_product_id as u16,
            hid.us_usage_page,
            hid.us_usage,
        ))
    }

    fn query_device_path(handle: HANDLE) -> Option<String> {
        let mut chars: u32 = 0;
        // SAFETY: Query UTF-16 character count for device path.
        if unsafe { GetRawInputDeviceInfoW(handle, RIDI_DEVICENAME, null_mut(), &mut chars) }
            == u32::MAX
            || chars == 0
        {
            return None;
        }
        let mut buf = vec![0u16; chars as usize];
        let mut actual = chars;
        // SAFETY: `buf` has `chars` writable UTF-16 code units.
        let rc = unsafe {
            GetRawInputDeviceInfoW(
                handle,
                RIDI_DEVICENAME,
                buf.as_mut_ptr().cast(),
                &mut actual,
            )
        };
        if rc == u32::MAX {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..end]))
    }

    fn query_product_name(device_path: &str) -> Option<String> {
        if device_path.is_empty() {
            return None;
        }
        let wide: Vec<u16> = device_path.encode_utf16().chain(Some(0)).collect();
        // SAFETY: `dwDesiredAccess = 0` opens the HID device solely for metadata queries without
        // requesting read/write access.
        let file = unsafe {
            CreateFileW(
                wide.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                null_mut(),
                OPEN_EXISTING,
                0,
                null_mut(),
            )
        };
        if file.is_null() || file == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut name_buf = [0u16; 128];
        // SAFETY: `file` is a valid HID handle; `name_buf` is 256 bytes writable.
        let ok = unsafe {
            HidD_GetProductString(
                file,
                name_buf.as_mut_ptr().cast(),
                (name_buf.len() * size_of::<u16>()) as u32,
            )
        };
        // SAFETY: `file` was returned by `CreateFileW`.
        unsafe {
            let _ = CloseHandle(file);
        }
        if ok == 0 {
            return None;
        }
        let end = name_buf
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(name_buf.len());
        let s = String::from_utf16_lossy(&name_buf[..end]);
        let trimmed = s.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        w_param: WPARAM,
        l_param: LPARAM,
    ) -> LRESULT {
        // SAFETY: `GWLP_USERDATA` holds either null or a live `&mut ThreadCtx` on this thread's
        // stack while the window exists.
        let ctx_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut ThreadCtx;
        match msg {
            WM_INPUT => {
                if !ctx_ptr.is_null() {
                    // SAFETY: Single-threaded window procedure owning `ThreadCtx`.
                    unsafe { (*ctx_ptr).on_wm_input(l_param as HANDLE) };
                }
                if (w_param & 0xFF) == RIM_INPUT {
                    // SAFETY: Per Microsoft's `WM_INPUT` contract, foreground input (`RIM_INPUT`)
                    // must always invoke `DefWindowProcW` for system cleanup even when the report
                    // decoder rejects or ignores the report.
                    unsafe { DefWindowProcW(hwnd, msg, w_param, l_param) }
                } else {
                    0
                }
            }
            WM_INPUT_DEVICE_CHANGE => {
                if !ctx_ptr.is_null() {
                    // SAFETY: Single-threaded window procedure owning `ThreadCtx`.
                    let ctx = unsafe { &mut *ctx_ptr };
                    match w_param {
                        GIDC_ARRIVAL => {
                            let h = l_param as HANDLE;
                            ctx.ignored.retain(|&x| x != h);
                            ctx.inspect_and_add(h);
                        }
                        GIDC_REMOVAL => ctx.remove_device(l_param as HANDLE),
                        _ => {}
                    }
                }
                0
            }
            WM_CLOSE => {
                // SAFETY: `hwnd` is our message-only window.
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                0
            }
            WM_DESTROY => {
                // SAFETY: Clear user data before exit and break the thread's `GetMessageW` loop.
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    PostQuitMessage(0);
                }
                0
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, w_param, l_param) },
        }
    }

    fn run_thread(shared: Arc<Shared>) {
        // SAFETY: Raise this input reader thread to `THREAD_PRIORITY_HIGHEST` so HID reports are
        // processed immediately on kernel interrupt completion.
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        }

        // SAFETY: `GetModuleHandleW(null)` returns the current executable's HINSTANCE.
        let h_instance = unsafe { GetModuleHandleW(null()) };
        let class_name: Vec<u16> = "MeleeHdRawHidInputWindow\0".encode_utf16().collect();
        let wc = WNDCLASSEXW {
            cb_size: size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfn_wnd_proc: Some(wnd_proc),
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance,
            h_icon: null_mut(),
            h_cursor: null_mut(),
            hbr_background: null_mut(),
            lpsz_menu_name: null(),
            lpsz_class_name: class_name.as_ptr(),
            h_icon_sm: null_mut(),
        };

        // SAFETY: Register the message-only window class once per process; ignore
        // `ERROR_CLASS_ALREADY_EXISTS` when another `RawHid` ran earlier in the same process.
        let atom = unsafe { RegisterClassExW(&wc) };
        if atom == 0 && unsafe { GetLastError() } != ERROR_CLASS_ALREADY_EXISTS {
            return;
        }

        // SAFETY: Create a hidden message-only window (`HWND_MESSAGE`).
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class_name.as_ptr(),
                class_name.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                null_mut(),
                h_instance,
                null_mut(),
            )
        };
        if hwnd.is_null() {
            return;
        }

        let mut ctx = ThreadCtx::new(Arc::clone(&shared));
        // SAFETY: `ctx` lives on this thread's stack until after `DestroyWindow` completes.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&mut ctx as *mut ThreadCtx) as isize);
        }

        {
            let mut ctrl = shared.lock_control();
            if ctrl.stop {
                drop(ctrl);
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    let _ = DestroyWindow(hwnd);
                }
                return;
            }
            ctrl.hwnd = hwnd as isize;
        }

        let devices = [
            RAWINPUTDEVICE {
                us_usage_page: HID_USAGE_PAGE_GENERIC,
                us_usage: HID_USAGE_GENERIC_GAMEPAD,
                dw_flags: RIDEV_INPUTSINK | RIDEV_DEVNOTIFY,
                hwnd_target: hwnd,
            },
            RAWINPUTDEVICE {
                us_usage_page: HID_USAGE_PAGE_GENERIC,
                us_usage: HID_USAGE_GENERIC_JOYSTICK,
                dw_flags: RIDEV_INPUTSINK | RIDEV_DEVNOTIFY,
                hwnd_target: hwnd,
            },
        ];
        // SAFETY: Register Raw Input for HID gamepads and joysticks targeting our message window.
        let ok = unsafe {
            RegisterRawInputDevices(
                devices.as_ptr(),
                devices.len() as u32,
                size_of::<RAWINPUTDEVICE>() as u32,
            )
        };
        if ok == 0 {
            shared.lock_control().hwnd = 0;
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(hwnd);
            }
            return;
        }

        ctx.enumerate_existing();

        // SAFETY: Standard Win32 message loop for `hwnd`.
        let mut msg: MSG = unsafe { zeroed() };
        while !shared.is_stopped() {
            let r = unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) };
            if r <= 0 {
                break;
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                let _ = DispatchMessageW(&msg);
            }
        }

        // Clear hwnd under control lock before destroying the window so `close` cannot post to a
        // destroyed handle, and tear down the window before `ctx` drops.
        shared.lock_control().hwnd = 0;
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
        }
    }

    /// Running Windows Raw Input / HID reader thread. Dropping it closes the message-only window
    /// and joins the thread cleanly.
    pub struct RawHid {
        shared: Arc<Shared>,
        thread: Option<JoinHandle<()>>,
    }

    impl RawHid {
        pub fn start() -> Option<Self> {
            if raw_hid_disabled() {
                return None;
            }
            let shared = Arc::new(Shared {
                state: Mutex::new(SharedState::default()),
                control: Mutex::new(ControlState::default()),
            });
            let bg = Arc::clone(&shared);
            let thread = thread::Builder::new()
                .name("melee-raw-hid".to_owned())
                .spawn(move || run_thread(bg))
                .ok()?;
            Some(Self {
                shared,
                thread: Some(thread),
            })
        }

        /// Copies all connected Raw HID device snapshots into `out` without heap allocation,
        /// atomically taking and clearing either `game_taps` (`!ui`) or `ui_taps` (`ui`).
        pub fn snapshot_into(&self, out: &mut Vec<DeviceSnapshot>, ui: bool, clear_both: bool) {
            out.clear();
            let mut shared = self.shared.lock();
            for dev in &mut shared.devices {
                let taps = if clear_both {
                    dev.game_taps = 0;
                    dev.ui_taps = 0;
                    0
                } else if ui {
                    std::mem::replace(&mut dev.ui_taps, 0)
                } else {
                    std::mem::replace(&mut dev.game_taps, 0)
                };
                let last_report = if !ui && !clear_both {
                    dev.fresh_report.take()
                } else {
                    dev.fresh_report
                };
                out.push(DeviceSnapshot {
                    key: dev.key,
                    vendor_id: dev.vendor_id,
                    product_id: dev.product_id,
                    state: dev.state,
                    filtered_axes: dev.filtered_axes,
                    taps,
                    last_report,
                    has_report: dev.has_report,
                });
            }
        }

        /// Returns the cached human-readable name for a newly connected device key.
        pub fn device_name(&self, key: u64) -> Option<String> {
            let shared = self.shared.lock();
            shared
                .devices
                .iter()
                .find(|d| d.key == key)
                .map(|d| d.name.clone())
        }

        /// Stops the background message loop and joins the thread.
        pub fn close(&mut self) {
            let hwnd = {
                let mut ctrl = self.shared.lock_control();
                ctrl.stop = true;
                ctrl.hwnd as HWND
            };
            if !hwnd.is_null() {
                // SAFETY: `PostMessageW` is thread-safe; wakes `GetMessageW` so the loop exits.
                unsafe {
                    let _ = PostMessageW(hwnd, WM_CLOSE, 0, 0);
                }
            }
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
        }
    }

    impl Drop for RawHid {
        fn drop(&mut self) {
            self.close();
        }
    }

    #[cfg(test)]
    pub(super) fn assert_abi_struct_sizes() {
        assert_eq!(size_of::<RID_DEVICE_INFO>(), 32);
        assert_eq!(size_of::<HIDP_CAPS>(), 64);
        assert_eq!(size_of::<HIDP_BUTTON_CAPS>(), 72);
        assert_eq!(size_of::<HIDP_VALUE_CAPS>(), 72);
        let expected_header = if cfg!(target_pointer_width = "64") {
            24
        } else {
            16
        };
        assert_eq!(size_of::<RAWINPUTHEADER>(), expected_header);
    }
}

#[cfg(not(windows))]
mod stub {
    use super::DeviceSnapshot;

    /// No-op placeholder on non-Windows platforms where `gilrs` handles gamepads directly.
    pub struct RawHid;

    impl RawHid {
        pub fn start() -> Option<Self> {
            None
        }

        pub fn snapshot_into(&self, out: &mut Vec<DeviceSnapshot>, _ui: bool, _clear_both: bool) {
            out.clear();
        }

        pub fn device_name(&self, _key: u64) -> Option<String> {
            None
        }

        pub fn close(&mut self) {}
    }
}

#[cfg(windows)]
pub use win32::RawHid;

#[cfg(not(windows))]
pub use stub::RawHid;

#[cfg(test)]
mod tests {
    use super::*;
    use gilrs::{Axis, Button};

    #[test]
    fn dense_button_and_axis_indices_match_bindings_tables() {
        for (i, &b) in bindings::BUTTONS.iter().enumerate() {
            assert_eq!(button_index(b), Some(i), "mismatch for {b:?}");
        }
        assert_eq!(button_index(Button::Unknown), None);

        for (i, &a) in bindings::AXES.iter().enumerate() {
            assert_eq!(axis_index(a), Some(i), "mismatch for {a:?}");
        }
        assert_eq!(axis_index(Axis::Unknown), None);
    }

    #[test]
    fn protocol_classification_covers_ds4_dualsense_switch_pro_and_generic() {
        assert_eq!(
            classify_protocol(VID_SONY, PID_DS4_V1),
            Protocol::DualShock4
        );
        assert_eq!(
            classify_protocol(VID_SONY, PID_DS4_V2),
            Protocol::DualShock4
        );
        assert_eq!(
            classify_protocol(VID_SONY, PID_DS4_ADAPTER),
            Protocol::DualShock4
        );
        assert_eq!(
            classify_protocol(VID_SONY, PID_DUALSENSE),
            Protocol::DualSense
        );
        assert_eq!(
            classify_protocol(VID_SONY, PID_DUALSENSE_EDGE),
            Protocol::DualSense
        );
        assert_eq!(
            classify_protocol(VID_NINTENDO, PID_SWITCH_PRO),
            Protocol::SwitchPro
        );
        // vJoy, Frame1/B0XX custom VIDs, third-party HID gamepads fall back to GenericHid.
        assert_eq!(classify_protocol(0x1234, 0xBEAD), Protocol::GenericHid);
        assert_eq!(classify_protocol(0x046D, 0xC216), Protocol::GenericHid);
    }

    #[test]
    fn exclusion_skips_gc_adapters_haybox_xinput_and_non_gamepad_usages() {
        let generic_path =
            r"\\?\HID#VID_054C&PID_0CE6#7&123456&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";

        // GameCube adapters must never be claimed by Raw Input.
        assert!(!should_claim_device(
            0x057E,
            0x0337,
            HID_USAGE_PAGE_GENERIC,
            HID_USAGE_GENERIC_GAMEPAD,
            r"\\?\HID#VID_057E&PID_0337#...",
        ));
        assert!(!should_claim_device(
            0x2E8A,
            0x102B,
            HID_USAGE_PAGE_GENERIC,
            HID_USAGE_GENERIC_GAMEPAD,
            r"\\?\HID#VID_2E8A&PID_102B#...",
        ));

        // HayBox USB devices (all entries in boxes::MODELS) must never be claimed by Raw Input.
        for model in boxes::MODELS {
            assert!(
                !should_claim_device(
                    model.vendor,
                    model.product,
                    HID_USAGE_PAGE_GENERIC,
                    HID_USAGE_GENERIC_GAMEPAD,
                    r"\\?\HID#VID_2E8A&PID_000A#...",
                ),
                "HayBox {:04x}:{:04x} must be excluded",
                model.vendor,
                model.product
            );
        }

        // XInput (`IG_`) paths must never be claimed by Raw Input (case-insensitive).
        assert!(is_xinput_device_path(
            r"\\?\HID#VID_045E&PID_02FF&IG_00#7&1234&0&0000#{4d1e55b2}"
        ));
        assert!(is_xinput_device_path(
            r"\\?\hid#vid_045e&pid_028e&ig_01#..."
        ));
        assert!(!should_claim_device(
            0x045E,
            0x02FF,
            HID_USAGE_PAGE_GENERIC,
            HID_USAGE_GENERIC_GAMEPAD,
            r"\\?\HID#VID_045E&PID_02FF&IG_00#...",
        ));

        // Non-gamepad/joystick usages (keyboard, mouse, vendor audio) must be excluded.
        assert!(!should_claim_device(
            VID_SONY,
            PID_DUALSENSE,
            HID_USAGE_PAGE_GENERIC,
            0x06, // Keyboard
            generic_path,
        ));
        assert!(!should_claim_device(
            VID_SONY,
            PID_DUALSENSE,
            0xFF00,
            0x01,
            generic_path,
        ));

        // DualSense, DS4, and Switch Pro native decoders ARE claimed; generic HID devices
        // (Raphnet, Mayflash, 8BitDo, split-report pads) stay on `gilrs`.
        assert!(should_claim_device(
            VID_SONY,
            PID_DUALSENSE,
            HID_USAGE_PAGE_GENERIC,
            HID_USAGE_GENERIC_GAMEPAD,
            generic_path,
        ));
        assert!(should_claim_device(
            VID_SONY,
            PID_DS4_V2,
            HID_USAGE_PAGE_GENERIC,
            HID_USAGE_GENERIC_GAMEPAD,
            generic_path,
        ));
        assert!(should_claim_device(
            VID_NINTENDO,
            PID_SWITCH_PRO,
            HID_USAGE_PAGE_GENERIC,
            HID_USAGE_GENERIC_GAMEPAD,
            generic_path,
        ));
        assert!(!should_claim_device(
            0x1234,
            0xBEAD,
            HID_USAGE_PAGE_GENERIC,
            HID_USAGE_GENERIC_JOYSTICK,
            r"\\?\HID#VID_1234&PID_BEAD#...",
        ));
        assert!(!should_claim_device(
            0x289B, // Raphnet
            0x002B,
            HID_USAGE_PAGE_GENERIC,
            HID_USAGE_GENERIC_GAMEPAD,
            r"\\?\HID#VID_289B&PID_002B#...",
        ));
    }

    #[test]
    fn env_opt_out_disables_raw_hid() {
        use std::ffi::OsStr;
        assert!(!is_disabled_env_value(None));
        assert!(!is_disabled_env_value(Some(OsStr::new(""))));
        assert!(!is_disabled_env_value(Some(OsStr::new("0"))));
        assert!(!is_disabled_env_value(Some(OsStr::new("false"))));
        assert!(!is_disabled_env_value(Some(OsStr::new("OFF"))));
        assert!(is_disabled_env_value(Some(OsStr::new("1"))));
        assert!(is_disabled_env_value(Some(OsStr::new("true"))));
        assert!(is_disabled_env_value(Some(OsStr::new("yes"))));
    }

    #[test]
    fn ds4_usb_and_bluetooth_reports_decode_identically() {
        // Construct a DS4 USB (0x01, 64 bytes) report with known sticks, hat, face buttons,
        // shoulders, menu buttons, and analog triggers.
        let mut usb = [0u8; 64];
        usb[0] = 0x01;
        usb[1] = 255; // LX = +1.0
        usb[2] = 0; // LY = +1.0 (HID 0 is up)
        usb[3] = 0; // RX = -1.0
        usb[4] = 255; // RY = -1.0 (HID 255 is down)
        usb[5] = 0x01 | 0x20 | 0x80; // Hat NE (Up+Right) + Cross (South) + Triangle (North)
        usb[6] = 0x02 | 0x20 | 0x40; // R1 (RightTrigger) + Options (Start) + L3 (LeftThumb)
        usb[7] = 0x01; // PS (Mode)
        usb[8] = 128; // L2 analog ~0.502
        usb[9] = 255; // R2 analog 1.0

        let s_usb = decode_ds4(&usb).expect("DS4 USB report");
        assert!((s_usb.axis_value(Axis::LeftStickX) - 1.0).abs() < 1e-5);
        assert!((s_usb.axis_value(Axis::LeftStickY) - 1.0).abs() < 1e-5);
        assert!((s_usb.axis_value(Axis::RightStickX) + 1.0).abs() < 1e-5);
        assert!((s_usb.axis_value(Axis::RightStickY) + 1.0).abs() < 1e-5);
        assert!(s_usb.is_pressed(Button::DPadUp));
        assert!(s_usb.is_pressed(Button::DPadRight));
        assert!(!s_usb.is_pressed(Button::DPadDown));
        assert!(!s_usb.is_pressed(Button::DPadLeft));
        assert!(s_usb.is_pressed(Button::South));
        assert!(s_usb.is_pressed(Button::North));
        assert!(!s_usb.is_pressed(Button::West));
        assert!(!s_usb.is_pressed(Button::East));
        assert!(s_usb.is_pressed(Button::RightTrigger));
        assert!(s_usb.is_pressed(Button::Start));
        assert!(s_usb.is_pressed(Button::LeftThumb));
        assert!(s_usb.is_pressed(Button::Mode));
        assert!((s_usb.button_value(Button::LeftTrigger2) - (128.0 / 255.0)).abs() < 1e-5);
        assert!((s_usb.button_value(Button::RightTrigger2) - 1.0).abs() < 1e-5);

        // Same payload in DS4 Bluetooth extended report (0x11, 78 bytes, payload at offset 3).
        let mut bt = [0u8; 78];
        bt[0] = 0x11;
        bt[1] = 0xC0;
        bt[2] = 0x00;
        bt[3..12].copy_from_slice(&usb[1..10]);
        let s_bt = decode_ds4(&bt).expect("DS4 BT 0x11 report");
        assert_eq!(s_usb, s_bt);

        // Truncated or unrelated report IDs return None without panicking.
        assert!(decode_ds4(&[]).is_none());
        assert!(decode_ds4(&[0x01; 9]).is_none());
        assert!(decode_ds4(&[0x11; 11]).is_none());
        assert!(decode_ds4(&[0x99; 64]).is_none());
    }

    #[test]
    fn dualsense_usb_bt_extended_and_bt_basic_reports_decode() {
        // DualSense USB (0x01, 64 bytes): triggers at [5],[6], buttons at [8],[9],[10].
        let mut usb = [0u8; 64];
        usb[0] = 0x01;
        usb[1] = 0; // LX = -1.0
        usb[2] = 255; // LY = -1.0
        usb[3] = 255; // RX = +1.0
        usb[4] = 0; // RY = +1.0
        usb[5] = 64; // L2 analog ~0.251 (light shield, below 0.5 digital threshold)
        usb[6] = 250; // R2 analog ~0.980 (above 0.95 click threshold)
        usb[7] = 42; // sequence
        usb[8] = 0x05 | 0x10 | 0x40; // Hat SW (Down+Left) + Square (West) + Circle (East)
        usb[9] = 0x01 | 0x04 | 0x10 | 0x80; // L1 + L2 digital bit (must not slam analog!) + Create + R3
        usb[10] = 0x01 | 0x02; // PS + Touchpad click

        let s_usb = decode_dualsense(&usb).expect("DualSense USB 0x01");
        assert!((s_usb.axis_value(Axis::LeftStickX) + 1.0).abs() < 1e-5);
        assert!((s_usb.axis_value(Axis::LeftStickY) + 1.0).abs() < 1e-5);
        assert!((s_usb.axis_value(Axis::RightStickX) - 1.0).abs() < 1e-5);
        assert!((s_usb.axis_value(Axis::RightStickY) - 1.0).abs() < 1e-5);
        assert!((s_usb.button_value(Button::LeftTrigger2) - (64.0 / 255.0)).abs() < 1e-5);
        assert!(!s_usb.is_pressed(Button::LeftTrigger2));
        assert!((s_usb.button_value(Button::RightTrigger2) - (250.0 / 255.0)).abs() < 1e-5);
        assert!(s_usb.is_pressed(Button::RightTrigger2));
        assert!(s_usb.is_pressed(Button::DPadDown));
        assert!(s_usb.is_pressed(Button::DPadLeft));
        assert!(s_usb.is_pressed(Button::West));
        assert!(s_usb.is_pressed(Button::East));
        assert!(s_usb.is_pressed(Button::LeftTrigger));
        assert!(s_usb.is_pressed(Button::Select));
        assert!(s_usb.is_pressed(Button::RightThumb));
        assert!(s_usb.is_pressed(Button::Mode));
        assert!(s_usb.is_pressed(Button::C));

        // DualSense BT extended (0x31, 78 bytes, payload shifted by +1 at offset 2).
        let mut bt31 = [0u8; 78];
        bt31[0] = 0x31;
        bt31[1] = 0x02;
        bt31[2..12].copy_from_slice(&usb[1..11]);
        let s_bt31 = decode_dualsense(&bt31).expect("DualSense BT 0x31");
        assert_eq!(s_usb, s_bt31);

        // DualSense BT basic compatibility report (0x01, exactly 10 bytes, DS4 layout).
        let bt01 = [
            0x01,
            0,
            255,
            255,
            0,
            0x05 | 0x10 | 0x40,
            0x01 | 0x10 | 0x80,
            0x01 | 0x02,
            64,
            250,
        ];
        let s_bt01 = decode_dualsense(&bt01).expect("DualSense BT basic 0x01");
        assert_eq!(s_usb, s_bt01);

        assert!(decode_dualsense(&[0x31; 11]).is_none());
        assert!(decode_dualsense(&[0x01; 9]).is_none());
    }

    #[test]
    fn switch_pro_0x30_and_0x3f_reports_decode() {
        // Pack 12-bit stick helper (lx, ly) into 3 bytes.
        let pack_stick = |x: u16, y: u16| -> [u8; 3] {
            [
                (x & 0xFF) as u8,
                ((x >> 8) as u8 & 0x0F) | (((y & 0x0F) as u8) << 4),
                (y >> 4) as u8,
            ]
        };

        // 0x30 standard report: B (South), R (RightTrigger), Plus (Start), ZL (LeftTrigger2),
        // D-pad Up, Left stick full right+up (3748, 3748), Right stick centered (2048, 2048).
        let mut r30 = [0u8; 49];
        r30[0] = 0x30;
        r30[3] = 0x04 | 0x40; // B (South) + R
        r30[4] = 0x02 | 0x10; // Plus (Start) + Home (Mode)
        r30[5] = 0x02 | 0x80; // D-pad Up + ZL
        r30[6..9].copy_from_slice(&pack_stick(3748, 3748));
        r30[9..12].copy_from_slice(&pack_stick(2048, 2048));

        let s30 = decode_switch_pro(&r30).expect("Switch Pro 0x30");
        assert!(s30.is_pressed(Button::South));
        assert!(s30.is_pressed(Button::RightTrigger));
        assert!(s30.is_pressed(Button::Start));
        assert!(s30.is_pressed(Button::Mode));
        assert!(s30.is_pressed(Button::DPadUp));
        assert!(s30.is_pressed(Button::LeftTrigger2));
        assert!((s30.button_value(Button::LeftTrigger2) - 1.0).abs() < 1e-5);
        assert!((s30.axis_value(Axis::LeftStickX) - 1.0).abs() < 1e-5);
        assert!((s30.axis_value(Axis::LeftStickY) - 1.0).abs() < 1e-5);
        assert!(s30.axis_value(Axis::RightStickX).abs() < 1e-5);
        assert!(s30.axis_value(Axis::RightStickY).abs() < 1e-5);

        // 0x3F simple HID report: A (East), X (North), ZR (RightTrigger2), Minus (Select),
        // Hat Down (4), LX = 0 (-1.0), LY = 0 (+1.0 up), RX = 65535 (+1.0), RY = 65535 (-1.0 down).
        let mut r3f = [0u8; 12];
        r3f[0] = 0x3F;
        r3f[1] = 0x02 | 0x08 | 0x80; // A (East) + X (North) + ZR
        r3f[2] = 0x01; // Minus (Select)
        r3f[3] = 4; // Down
        r3f[4..6].copy_from_slice(&0u16.to_le_bytes());
        r3f[6..8].copy_from_slice(&0u16.to_le_bytes());
        r3f[8..10].copy_from_slice(&65535u16.to_le_bytes());
        r3f[10..12].copy_from_slice(&65535u16.to_le_bytes());

        let s3f = decode_switch_pro(&r3f).expect("Switch Pro 0x3F");
        assert!(s3f.is_pressed(Button::East));
        assert!(s3f.is_pressed(Button::North));
        assert!(s3f.is_pressed(Button::RightTrigger2));
        assert!((s3f.button_value(Button::RightTrigger2) - 1.0).abs() < 1e-5);
        assert!(s3f.is_pressed(Button::Select));
        assert!(s3f.is_pressed(Button::DPadDown));
        assert!((s3f.axis_value(Axis::LeftStickX) + 1.0).abs() < 1e-5);
        assert!((s3f.axis_value(Axis::LeftStickY) - 1.0).abs() < 1e-5);
        assert!((s3f.axis_value(Axis::RightStickX) - 1.0).abs() < 1e-5);
        assert!((s3f.axis_value(Axis::RightStickY) + 1.0).abs() < 1e-5);

        assert!(decode_switch_pro(&[0x30; 11]).is_none());
        assert!(decode_switch_pro(&[0x3F; 11]).is_none());
    }

    #[test]
    fn generic_hid_normalization_hats_and_buttons() {
        // Unsigned 16-bit axis (e.g. vJoy / Frame1 / B0XX 0..=65535).
        assert!((normalize_hid_axis(0, 16, 0, 65535, false) + 1.0).abs() < 1e-5);
        assert!((normalize_hid_axis(65535, 16, 0, 65535, false) - 1.0).abs() < 1e-5);
        assert!(normalize_hid_axis(32768, 16, 0, 65535, false).abs() < 1e-4);
        // Inverted Y: 0 is +1.0 (up), 65535 is -1.0 (down).
        assert!((normalize_hid_axis(0, 16, 0, 65535, true) - 1.0).abs() < 1e-5);
        assert!((normalize_hid_axis(65535, 16, 0, 65535, true) + 1.0).abs() < 1e-5);

        // Signed 8-bit axis (-128..=127) sign-extended from HidP_GetUsageValue raw u32 bits.
        assert_eq!(sign_extend(0x80, 8), -128);
        assert_eq!(sign_extend(0x7F, 8), 127);
        assert_eq!(sign_extend(0xFF, 8), -1);
        assert!((normalize_hid_axis(0x80, 8, -128, 127, false) + 1.0).abs() < 1e-5);
        assert!((normalize_hid_axis(0x7F, 8, -128, 127, false) - 1.0).abs() < 1e-5);

        // Broken descriptor with negative logical_max for unsigned 16-bit range (0..=-1 -> 0..=65535).
        assert!((normalize_hid_axis(65535, 16, 0, -1, false) - 1.0).abs() < 1e-5);

        // Trigger normalization 0..=255.
        assert!((normalize_hid_trigger(0, 8, 0, 255) - 0.0).abs() < 1e-5);
        assert!((normalize_hid_trigger(255, 8, 0, 255) - 1.0).abs() < 1e-5);

        // 0-based 8-way hat and 1-based 8-way hat (TinyUSB / DirectInput) and 4-way hat.
        assert_eq!(decode_hat_switch(0, 0, 7), [true, false, false, false]);
        assert_eq!(decode_hat_switch(8, 0, 7), [false, false, false, false]);
        assert_eq!(decode_hat_switch(1, 1, 8), [true, false, false, false]);
        assert_eq!(decode_hat_switch(4, 1, 8), [false, true, false, true]);
        assert_eq!(decode_hat_switch(0, 1, 8), [false, false, false, false]);
        assert_eq!(decode_hat_switch(3, 0, 3), [false, false, true, false]);

        // Full generic HID planning + assembly (6-axis gamepad + 1-based hat + buttons).
        let mk = |usage: u16, min: i32, max: i32| GenericValueCap {
            report_id: 1,
            usage_page: HID_USAGE_PAGE_GENERIC,
            usage,
            link_collection: 0,
            bit_size: 8,
            logical_min: min,
            logical_max: max,
        };
        let planned = plan_generic_value_caps(&[
            mk(0x30, 0, 255), // X -> LeftStickX
            mk(0x31, 0, 255), // Y -> LeftStickY (invert)
            mk(0x32, 0, 255), // Z -> RightStickX
            mk(0x35, 0, 255), // Rz -> RightStickY (invert)
            mk(0x33, 0, 255), // Rx -> LeftTrigger2
            mk(0x34, 0, 255), // Ry -> RightTrigger2
            mk(0x39, 1, 8),   // Hat (1-based)
        ]);
        let vals: Vec<_> = planned
            .iter()
            .copied()
            .zip([255u32, 0, 0, 255, 80, 255, 7]) // Hat 7 (1-based) = Left
            .collect();
        // Button 7 (LeftTrigger2 digital) must NOT overwrite analog trigger 80/255.
        let s = assemble_generic_hid_state(&vals, &[1, 6, 7, 10]);
        assert!((s.axis_value(Axis::LeftStickX) - 1.0).abs() < 1e-5);
        assert!((s.axis_value(Axis::LeftStickY) - 1.0).abs() < 1e-5);
        assert!((s.axis_value(Axis::RightStickX) + 1.0).abs() < 1e-5);
        assert!((s.axis_value(Axis::RightStickY) + 1.0).abs() < 1e-5);
        assert!((s.button_value(Button::LeftTrigger2) - (80.0 / 255.0)).abs() < 1e-5);
        assert!((s.button_value(Button::RightTrigger2) - 1.0).abs() < 1e-5);
        assert!(s.is_pressed(Button::South));
        assert!(s.is_pressed(Button::RightTrigger));
        assert!(s.is_pressed(Button::Start));
        assert!(s.is_pressed(Button::DPadLeft));
    }

    #[test]
    fn filtered_raw_state_matches_gilrs_sequential_jitter_deadzone_and_pad_status() {
        use std::collections::VecDeque;

        let bindings = bindings::Bindings::gamepad();

        // Direct mirror of `gilrs 0.11.2`'s `ev::filter::{Jitter, deadzone}` + `GamepadState`
        // event queue so every axis event transitions through `Jitter(0.01)` -> `deadzone(0.1)` ->
        // `state.update_axis` in the exact same order.
        struct GilrsRef {
            prev_raw: [f32; bindings::AXES.len()],
            axis_data: [Option<f32>; bindings::AXES.len()],
            have_sent_nonzero: [bool; bindings::AXES.len()],
            queue: VecDeque<(Axis, f32)>,
        }
        impl GilrsRef {
            fn new() -> Self {
                Self {
                    prev_raw: [0.0; bindings::AXES.len()],
                    axis_data: [None; bindings::AXES.len()],
                    have_sent_nonzero: [false; bindings::AXES.len()],
                    queue: VecDeque::new(),
                }
            }
            fn feed(&mut self, raw: &RawGamepadState) {
                for a in bindings::AXES {
                    let i = axis_index(a).unwrap();
                    let v = raw.axis_value(a);
                    if v != self.prev_raw[i] {
                        self.prev_raw[i] = v;
                        self.queue.push_back((a, v));
                    }
                }
                while let Some((axis, val)) = self.queue.pop_front() {
                    let i = axis_index(axis).unwrap();
                    // gilrs `Jitter::new()` (threshold 0.01)
                    if let Some(prev) = self.axis_data[i]
                        && val != 0.0
                        && (val - prev).abs() < 0.01
                    {
                        continue;
                    }
                    // gilrs `deadzone` (DEFAULT_DEADZONE = 0.1)
                    let apply_dz = |x: f32, y: f32| -> (f32, f32) {
                        let mag = (x * x + y * y).sqrt().clamp(0.0, 1.0);
                        if mag <= 0.1 {
                            (0.0, 0.0)
                        } else {
                            let norm = ((mag - 0.1) / 0.9) / mag;
                            (x * norm, y * norm)
                        }
                    };
                    if let Some(other) = axis.second_axis() {
                        let oi = axis_index(other).unwrap();
                        let other_val = self.axis_data[oi].unwrap_or(0.0);
                        let (vx, vy) = apply_dz(val, other_val);
                        if vx == 0.0 && vy == 0.0 && self.have_sent_nonzero[oi] && other_val != 0.0
                        {
                            self.queue.push_back((other, 0.0));
                            self.have_sent_nonzero[oi] = false;
                        }
                        if self.axis_data[i].unwrap_or(0.0) != vx {
                            self.have_sent_nonzero[i] = vx != 0.0;
                            self.axis_data[i] = Some(vx);
                        }
                    } else {
                        let vx = apply_dz(val, 0.0).0;
                        if self.axis_data[i].unwrap_or(0.0) != vx {
                            self.have_sent_nonzero[i] = vx != 0.0;
                            self.axis_data[i] = Some(vx);
                        }
                    }
                }
            }
            fn as_state(&self, template: &RawGamepadState) -> RawGamepadState {
                let mut out = *template;
                for a in bindings::AXES {
                    let i = axis_index(a).unwrap();
                    out.axes[i] = self.axis_data[i].unwrap_or(0.0);
                }
                for trigger in [Button::LeftTrigger2, Button::RightTrigger2] {
                    let i = button_index(trigger).unwrap();
                    out.button_values[i] =
                        apply_radial_deadzone(template.button_values[i], 0.0, DEFAULT_DEADZONE)
                            .0
                            .clamp(0.0, 1.0);
                }
                out
            }
        }

        // 1. Exact sequential regression sequence: (0.0, 0.0) -> (0.5, 0.0) -> (0.5, 0.5)
        // Must produce gilrs's exact (0.44444445, 0.472510...) — NOT simultaneous (0.477, 0.477).
        let mut filter = GilrsAxisFilter::new();
        let mut gilrs_ref = GilrsRef::new();
        for (step_idx, &(lx, ly)) in [(0.0f32, 0.0f32), (0.5, 0.0), (0.5, 0.5)]
            .iter()
            .enumerate()
        {
            let mut raw = RawGamepadState::default();
            raw.set_axis(Axis::LeftStickX, lx);
            raw.set_axis(Axis::LeftStickY, ly);
            filter.update(&raw);
            gilrs_ref.feed(&raw);

            let view = filter.view(&raw, false);
            let ref_state = gilrs_ref.as_state(&raw);
            assert_eq!(
                view.axis_value(Axis::LeftStickX).to_bits(),
                ref_state.axis_value(Axis::LeftStickX).to_bits(),
                "step {step_idx} ({lx}, {ly}) LX bit mismatch"
            );
            assert_eq!(
                view.axis_value(Axis::LeftStickY).to_bits(),
                ref_state.axis_value(Axis::LeftStickY).to_bits(),
                "step {step_idx} ({lx}, {ly}) LY bit mismatch"
            );
            let got_pad = bindings.pad(&bindings::GamepadReader {
                state: &view,
                taps: &[],
                exact: false,
            });
            let want_pad = bindings.pad(&bindings::GamepadReader {
                state: &ref_state,
                taps: &[],
                exact: false,
            });
            assert_eq!(
                got_pad, want_pad,
                "step {step_idx} ({lx}, {ly}) PadStatus mismatch"
            );
        }
        assert!(
            (filter.axis_value(Axis::LeftStickX) - (0.4 / 0.9)).abs() < 1e-6,
            "expected gilrs sequential LX ≈ 0.4444, got {}",
            filter.axis_value(Axis::LeftStickX)
        );
        let expected_y = {
            let x = 0.4f32 / 0.9;
            let mag = (0.5f32 * 0.5 + x * x).sqrt();
            0.5 * ((mag - 0.1) / 0.9) / mag
        };
        assert!(
            (filter.axis_value(Axis::LeftStickY) - expected_y).abs() < 1e-6,
            "expected gilrs sequential LY ≈ 0.4725, got {}",
            filter.axis_value(Axis::LeftStickY)
        );

        // 2. Full sequential stream exercising neutral/sub-deadzone, jitter suppression,
        // return-to-zero bypassing jitter, partner-axis clear ((0.5, 0.05) -> (0.0, 0.05)),
        // diagonals, negative quadrants, right stick, and exact-mode bypass.
        let sequence = [
            (0.0, 0.0, 0.0, 0.0),
            (0.05, 0.0, 0.0, 0.0),
            (0.06, 0.06, -0.05, 0.05),
            (0.1, 0.0, 0.0, 0.1),
            (0.5, 0.0, 0.0, -0.5),
            // Raw 0.45 is within 0.01 of filtered 0.4444 -> dropped by Jitter!
            (0.45, 0.0, 0.0, -0.45),
            // Return to exact 0.0 bypasses Jitter.
            (0.0, 0.0, 0.0, 0.0),
            // Partner-axis clear: (0.5, 0.05) produces nonzero Y, then X->0.0 clears Y to 0.0.
            (0.5, 0.05, -0.5, 0.05),
            (0.0, 0.05, 0.0, 0.05),
            (0.5, 0.5, -0.7, -0.4),
            (1.0, 1.0, -1.0, 0.0),
            (0.0, 0.0, 0.0, 0.0),
        ];

        let mut seq_filter = GilrsAxisFilter::new();
        let mut seq_ref = GilrsRef::new();
        for (idx, &(lx, ly, rx, ry)) in sequence.iter().enumerate() {
            let mut raw = RawGamepadState::default();
            raw.set_axis(Axis::LeftStickX, lx);
            raw.set_axis(Axis::LeftStickY, ly);
            raw.set_axis(Axis::RightStickX, rx);
            raw.set_axis(Axis::RightStickY, ry);
            raw.set_trigger(Button::LeftTrigger2, 0.05);

            seq_filter.update(&raw);
            seq_ref.feed(&raw);

            let filtered = seq_filter.view(&raw, false);
            let ref_state = seq_ref.as_state(&raw);
            assert_eq!(filtered.button_value(Button::LeftTrigger2), 0.0);

            let got_default = bindings.pad(&bindings::GamepadReader {
                state: &filtered,
                taps: &[],
                exact: false,
            });
            let want_default = bindings.pad(&bindings::GamepadReader {
                state: &ref_state,
                taps: &[],
                exact: false,
            });
            assert_eq!(
                got_default, want_default,
                "default sequential PadStatus mismatch at step {idx}: ({lx}, {ly}, {rx}, {ry})"
            );

            // Exact mode: raw values pass straight through without jitter or deadzone.
            let exact = seq_filter.view(&raw, true);
            assert_eq!(exact.axis_value(Axis::LeftStickX), lx);
            assert_eq!(exact.axis_value(Axis::LeftStickY), ly);
            assert!((exact.button_value(Button::LeftTrigger2) - 0.05).abs() < 1e-5);
            let got_exact = bindings.pad(&bindings::GamepadReader {
                state: &exact,
                taps: &[],
                exact: true,
            });
            let want_exact = bindings.pad(&bindings::GamepadReader {
                state: &raw,
                taps: &[],
                exact: true,
            });
            assert_eq!(
                got_exact, want_exact,
                "exact PadStatus mismatch at step {idx}: ({lx}, {ly}, {rx}, {ry})"
            );
        }
    }

    /// Reproduces A-F7: in default mode, analog triggers (`LeftTrigger2`/`RightTrigger2`) must
    /// match `gilrs` 0.11.2's default `0.1` deadzone + rescaling (`0.05 -> 0`, `0.55 -> 0.5`),
    /// while exact mode preserves raw unscaled trigger travel.
    #[test]
    fn default_mode_analog_triggers_apply_gilrs_deadzone_and_rescaling() {
        let bindings = bindings::Bindings::gamepad();
        let gilrs_trigger_dz = |v: f32| -> f32 {
            let mag = (v * v).sqrt().clamp(0.0, 1.0);
            if mag <= DEFAULT_DEADZONE {
                0.0
            } else {
                let norm = ((mag - DEFAULT_DEADZONE) / (1.0 - DEFAULT_DEADZONE)) / mag;
                (v * norm).clamp(0.0, 1.0)
            }
        };

        // 1. Sub-deadzone travel (`0.05`) produces 0 in default mode and unscaled travel in exact mode.
        let mut raw = RawGamepadState::default();
        raw.set_trigger(Button::LeftTrigger2, 0.05);
        raw.set_trigger(Button::RightTrigger2, 0.55);
        raw.set_button(Button::South, true);
        let filter = GilrsAxisFilter::from_state(&raw);

        let default_view = filter.view(&raw, false);
        assert_eq!(default_view.button_value(Button::LeftTrigger2), 0.0);
        assert_eq!(
            default_view.button_value(Button::RightTrigger2).to_bits(),
            gilrs_trigger_dz(0.55).to_bits()
        );
        assert!(
            (default_view.button_value(Button::RightTrigger2) - 0.5).abs() < 1e-6,
            "0.55 raw trigger should rescale to 0.5, got {}",
            default_view.button_value(Button::RightTrigger2)
        );
        assert_eq!(default_view.button_value(Button::South), 1.0);

        let default_pad = bindings.pad(&bindings::GamepadReader {
            state: &default_view,
            taps: &[],
            exact: false,
        });
        assert_eq!(
            default_pad.trigger_left, 0,
            "0.05 normalized trigger travel must produce 0 in default mode (matching gilrs)"
        );
        assert_eq!(
            default_pad.trigger_right,
            (gilrs_trigger_dz(0.55) * 255.0) as u8,
            "0.55 normalized trigger travel must rescale identically to gilrs"
        );
        assert_eq!(default_pad.trigger_right, 127);

        // 2. Exact mode preserves unscaled travel for both triggers.
        let exact_view = filter.view(&raw, true);
        assert!((exact_view.button_value(Button::LeftTrigger2) - 0.05).abs() < 1e-6);
        assert!((exact_view.button_value(Button::RightTrigger2) - 0.55).abs() < 1e-6);
        let exact_pad = bindings.pad(&bindings::GamepadReader {
            state: &exact_view,
            taps: &[],
            exact: true,
        });
        assert_eq!(
            exact_pad.trigger_left,
            crate::boxes::byte_of_fraction(f64::from(0.05f32))
        );
        assert_eq!(
            exact_pad.trigger_right,
            crate::boxes::byte_of_fraction(f64::from(0.55f32))
        );
        assert!(exact_pad.trigger_left > 0);
        assert!(exact_pad.trigger_right > default_pad.trigger_right);

        // 3. Full travel (`1.0`) still reaches 255 and trigger click in both modes.
        let mut full = RawGamepadState::default();
        full.set_trigger(Button::LeftTrigger2, 1.0);
        full.set_trigger(Button::RightTrigger2, 1.0);
        let full_filter = GilrsAxisFilter::from_state(&full);
        for exact in [false, true] {
            let view = full_filter.view(&full, exact);
            assert_eq!(view.button_value(Button::LeftTrigger2), 1.0);
            assert_eq!(view.button_value(Button::RightTrigger2), 1.0);
            let pad = bindings.pad(&bindings::GamepadReader {
                state: &view,
                taps: &[],
                exact,
            });
            assert_eq!(pad.trigger_left, 255);
            assert_eq!(pad.trigger_right, 255);
            assert_eq!(pad.button & bindings::L, bindings::L);
            assert_eq!(pad.button & bindings::R, bindings::R);
        }
    }

    #[test]
    fn unambiguous_vid_pid_claiming_requires_decoded_report_and_matching_counts() {
        let mk_snap = |key: u64, vid: u16, pid: u16, has_report: bool| DeviceSnapshot {
            key,
            vendor_id: vid,
            product_id: pid,
            state: RawGamepadState::default(),
            filtered_axes: [0.0; bindings::AXES.len()],
            taps: 0,
            last_report: has_report.then(Instant::now),
            has_report,
        };

        let mut claimed = Vec::new();

        // 1. Enumerated Raw HID device that has NOT decoded any report yet must NOT suppress gilrs.
        let snaps = [mk_snap(1, VID_SONY, PID_DUALSENSE, false)];
        let gilrs = [(Some(VID_SONY), Some(PID_DUALSENSE))];
        unambiguously_claimed_vid_pids(&snaps, &gilrs, &mut claimed);
        assert!(claimed.is_empty());
        assert!(!is_claimed_vid_pid(
            &claimed,
            Some(VID_SONY),
            Some(PID_DUALSENSE)
        ));

        // 2. Single-pad unambiguous match (`raw_total == 1 && raw_verified == 1 && gilrs == 1`).
        let snaps = [mk_snap(1, VID_SONY, PID_DUALSENSE, true)];
        unambiguously_claimed_vid_pids(&snaps, &gilrs, &mut claimed);
        assert_eq!(claimed, vec![(VID_SONY, PID_DUALSENSE)]);
        assert!(is_claimed_vid_pid(
            &claimed,
            Some(VID_SONY),
            Some(PID_DUALSENSE)
        ));

        // 3. Ambiguous count: 2 gilrs DualSenses with 1 verified Raw HID DualSense -> keep on gilrs.
        let snaps = [
            mk_snap(1, VID_SONY, PID_DUALSENSE, true),
            mk_snap(2, VID_SONY, PID_DUALSENSE, false),
        ];
        let two_gilrs = [
            (Some(VID_SONY), Some(PID_DUALSENSE)),
            (Some(VID_SONY), Some(PID_DUALSENSE)),
        ];
        unambiguously_claimed_vid_pids(&snaps, &two_gilrs, &mut claimed);
        assert!(
            claimed.is_empty(),
            "ambiguous multi-pad count must not suppress gilrs"
        );

        // 4. Two identical DualSenses (even when both are verified!) MUST stay on gilrs because
        // physical identity cannot be matched across APIs; meanwhile a single verified Switch Pro
        // alongside them IS claimed, and an Xbox pad stays on gilrs.
        let snaps = [
            mk_snap(1, VID_SONY, PID_DUALSENSE, true),
            mk_snap(2, VID_SONY, PID_DUALSENSE, true),
            mk_snap(3, VID_NINTENDO, PID_SWITCH_PRO, true),
        ];
        let mixed_gilrs = [
            (Some(VID_SONY), Some(PID_DUALSENSE)),
            (Some(VID_SONY), Some(PID_DUALSENSE)),
            (Some(VID_NINTENDO), Some(PID_SWITCH_PRO)),
            (Some(0x045E), Some(0x02FF)),
            (None, None),
        ];
        unambiguously_claimed_vid_pids(&snaps, &mixed_gilrs, &mut claimed);
        assert_eq!(claimed, vec![(VID_NINTENDO, PID_SWITCH_PRO)]);
        assert!(!is_claimed_vid_pid(
            &claimed,
            Some(VID_SONY),
            Some(PID_DUALSENSE)
        ));
        assert!(is_claimed_vid_pid(
            &claimed,
            Some(VID_NINTENDO),
            Some(PID_SWITCH_PRO)
        ));
        assert!(!is_claimed_vid_pid(&claimed, Some(0x045E), Some(0x02FF)));
        assert!(!is_claimed_vid_pid(&claimed, None, None));

        // 5. Single verified Raw HID device when gilrs sees 0 instances is claimed.
        let snaps = [mk_snap(3, VID_NINTENDO, PID_SWITCH_PRO, true)];
        unambiguously_claimed_vid_pids(&snaps, &[], &mut claimed);
        assert_eq!(claimed, vec![(VID_NINTENDO, PID_SWITCH_PRO)]);
    }

    #[test]
    fn device_uuid_matches_gilrs_wgi_sdl_usb_layout() {
        // DualSense 054C:0CE6 -> [0x03,0,0,0, 0x4c,0x05,0,0, 0xe6,0x0c,0,0, 0,0,0,0].
        assert_eq!(
            device_uuid(0x054C, 0x0CE6),
            [
                0x03, 0, 0, 0, 0x4C, 0x05, 0, 0, 0xE6, 0x0C, 0, 0, 0, 0, 0, 0
            ]
        );
        // Case-insensitive path hash gives identical keys across Windows path casing.
        assert_eq!(
            device_key_from_path(r"\\?\HID#VID_054C&PID_0CE6#abc"),
            device_key_from_path(r"\\?\hid#vid_054c&pid_0ce6#ABC")
        );
    }

    #[test]
    fn rising_edges_detect_only_new_button_presses() {
        let mut prev = RawGamepadState::default();
        prev.set_button(Button::South, true);
        let mut next = prev;
        next.set_button(Button::East, true);
        next.set_button(Button::Start, true);

        let edges = next.rising_edges(&prev);
        assert_eq!(edges & (1 << button_index(Button::South).unwrap()), 0);
        assert_ne!(edges & (1 << button_index(Button::East).unwrap()), 0);
        assert_ne!(edges & (1 << button_index(Button::Start).unwrap()), 0);
    }

    #[test]
    fn generic_hid_axis_planning_handles_4axis_and_simulation_trigger_variants() {
        let mk = |page: u16, usage: u16| GenericValueCap {
            report_id: 0,
            usage_page: page,
            usage,
            link_collection: 0,
            bit_size: 16,
            logical_min: 0,
            logical_max: 65535,
        };

        // 4-axis DirectInput pad (X, Y, Z, Rz): Z/Rz become RightStickX/Y.
        let p4 = plan_generic_value_caps(&[
            mk(HID_USAGE_PAGE_GENERIC, 0x30),
            mk(HID_USAGE_PAGE_GENERIC, 0x31),
            mk(HID_USAGE_PAGE_GENERIC, 0x32),
            mk(HID_USAGE_PAGE_GENERIC, 0x35),
        ]);
        assert_eq!(
            p4.iter().map(|p| p.role).collect::<Vec<_>>(),
            vec![
                GenericValueRole::Axis {
                    axis: Axis::LeftStickX,
                    invert: false
                },
                GenericValueRole::Axis {
                    axis: Axis::LeftStickY,
                    invert: true
                },
                GenericValueRole::Axis {
                    axis: Axis::RightStickX,
                    invert: false
                },
                GenericValueRole::Axis {
                    axis: Axis::RightStickY,
                    invert: true
                },
            ]
        );

        // 4-axis (X, Y, Rx, Ry) + Simulation Brake/Accelerator triggers.
        let p_sim = plan_generic_value_caps(&[
            mk(HID_USAGE_PAGE_GENERIC, 0x30),
            mk(HID_USAGE_PAGE_GENERIC, 0x31),
            mk(HID_USAGE_PAGE_GENERIC, 0x33),
            mk(HID_USAGE_PAGE_GENERIC, 0x34),
            mk(HID_USAGE_PAGE_SIMULATION, 0xC5),
            mk(HID_USAGE_PAGE_SIMULATION, 0xC4),
        ]);
        assert_eq!(
            p_sim.iter().map(|p| p.role).collect::<Vec<_>>(),
            vec![
                GenericValueRole::Axis {
                    axis: Axis::LeftStickX,
                    invert: false
                },
                GenericValueRole::Axis {
                    axis: Axis::LeftStickY,
                    invert: true
                },
                GenericValueRole::Axis {
                    axis: Axis::RightStickX,
                    invert: false
                },
                GenericValueRole::Axis {
                    axis: Axis::RightStickY,
                    invert: true
                },
                GenericValueRole::Trigger(Button::LeftTrigger2),
                GenericValueRole::Trigger(Button::RightTrigger2),
            ]
        );

        // Switch Pro 0x21 subcommand reply carries the same 12-byte input payload as 0x30.
        let mut r21 = [0u8; 16];
        r21[0] = 0x21;
        r21[3] = 0x08; // A (East)
        r21[6..9].copy_from_slice(&[0x00, 0x08, 0x80]); // LX=2048, LY=2048
        r21[9..12].copy_from_slice(&[0x00, 0x08, 0x80]);
        let s21 = decode_switch_pro(&r21).expect("Switch Pro 0x21");
        assert!(s21.is_pressed(Button::East));
        assert!(s21.axis_value(Axis::LeftStickX).abs() < 1e-5);
    }

    #[test]
    fn trigger_hysteresis_matches_gilrs_press_release_thresholds() {
        let lt_bit =
            1u32 << button_index(Button::LeftTrigger2).expect("LeftTrigger2 in bindings::BUTTONS");
        let step = |prev: &RawGamepadState, travel: f32| -> (RawGamepadState, u32) {
            let mut next = RawGamepadState::default();
            next.set_trigger(Button::LeftTrigger2, travel);
            next.apply_trigger_hysteresis(prev);
            let taps = next.rising_edges(prev);
            (next, taps)
        };

        let s0 = RawGamepadState::default();
        let (s1, t1) = step(&s0, 0.55);
        assert!(!s1.is_pressed(Button::LeftTrigger2));
        assert_eq!(t1 & lt_bit, 0, "0.55 must not press or tap (< 0.75)");

        let (s2, t2) = step(&s1, 0.75);
        assert!(s2.is_pressed(Button::LeftTrigger2));
        assert_ne!(t2 & lt_bit, 0, "0.75 must press and emit a rising tap");

        let (s3, t3) = step(&s2, 0.70);
        assert!(
            s3.is_pressed(Button::LeftTrigger2),
            "0.70 must remain held (> 0.65 release threshold)"
        );
        assert_eq!(t3 & lt_bit, 0);

        let (s4, t4) = step(&s3, 0.65);
        assert!(
            !s4.is_pressed(Button::LeftTrigger2),
            "0.65 must release (<= 0.65 release threshold)"
        );
        assert_eq!(t4 & lt_bit, 0);
    }

    #[cfg(windows)]
    #[test]
    fn win32_abi_struct_sizes_and_thread_lifecycle() {
        // Verify ABI struct sizes match Windows SDK headers.
        win32::assert_abi_struct_sizes();

        // Start, snapshot, and close cleanly twice in the same process (exercising
        // `ERROR_CLASS_ALREADY_EXISTS` reuse of the window class and clean `WM_CLOSE` teardown).
        for _ in 0..2 {
            let mut raw = RawHid::start().expect("RawHid thread starts on Windows");
            let mut snaps = Vec::new();
            raw.snapshot_into(&mut snaps, false, false);
            raw.close();
        }
    }
}
