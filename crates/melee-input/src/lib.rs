//! Reads the player's controllers into the simulation's controller input: the keyboard,
//! standard gamepads (gilrs), and the GameCube controller adapter (raw over USB, `adapter`).
//! The player reads them right before each tick ([`Inputs::read`]) and hands the four ports to
//! the match; nothing here reads the simulation. [`Delay`] holds the reads back a set number of
//! ticks, for players who want latency added back.
//!
//! **The device model** (milestone 7's task 1). Every controller has a stable identity
//! ([`DeviceId`]: the adapter's port n, a gamepad by gilrs's UUID and which of its kind it is,
//! the keyboard), plays one port ([`ports`]: the ports the player chose in the Controllers tab,
//! else the one it took on its own, kept across unplugging), and has bindings ([`bindings`]:
//! which of its inputs plays each GameCube input, the player's or its kind's default). Each
//! read, every device present is read through its bindings and the devices on a port are
//! combined: buttons pressed on any, each stick axis from the last device that moves it (the
//! keyboard after a gamepad), each trigger the further pressed. The game sees only the four
//! ports' `PADStatus`, so whatever this layer does is what the session recording and a `.slp`
//! record, and plays back the same.
//!
//! For a new kind of device: give it a [`DeviceId`] variant, a default in
//! [`DeviceId::default_bindings`], a [`bindings::Reader`] for its state (with [`Source`]
//! variants for its inputs if gilrs's names don't fit), and list it in [`Inputs::read`]'s
//! present devices; [`Ports`] and the Controllers tab take it from there. Task 3's box
//! controllers ([`boxes`]) did so: a box recognized by its USB ids is a [`DeviceId::Box`],
//! read without gilrs's filters and decoded to its GameCube report, which a GameCube
//! controller's bindings read; a gamepad can be set to "No deadzone, exact"; and the keyboard
//! can play through a box layout (HayBox's Melee mode, with its Melee options) in place of its
//! bindings. A recognized box can have its box reading turned off, to read as an ordinary
//! gamepad through a gamepad's bindings ([`Config::set_box_reading`]).

pub mod adapter;
pub mod bindings;
pub mod boxes;
mod delay;
pub mod ports;
pub mod raw_hid;

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use bindings::GamepadState as _;
use melee_sim::input::pad::{ERR_NO_CONTROLLER, PadStatus};

pub use adapter::Adapter;
pub use bindings::{Bindings, Kind, Reader, Reading, Source, Target};
pub use delay::Delay;
/// gilrs, whose names gamepad bindings use.
pub use gilrs;
pub use ports::{Chosen, Config, DeviceId, DeviceInfo, Ports};

/// The keyboard as a controller: which keys are held, and which were pressed since the last
/// read (a tap shorter than a tick still counts as held for one read). Keys are named as the
/// window names their key codes (winit's `KeyCode`, as `KeyX`).
#[derive(Default)]
pub struct Keyboard {
    held: Vec<String>,
    tapped: Vec<String>,
    /// When the newest press or release since the last read arrived, for its age.
    changed: Option<Instant>,
}

impl Keyboard {
    pub fn set(&mut self, key: &str, pressed: bool) {
        if pressed {
            if !self.held.iter().any(|k| k == key) {
                self.held.push(key.to_owned());
                self.tapped.push(key.to_owned());
                self.changed = Some(Instant::now());
            }
        } else if self.held.iter().any(|k| k == key) {
            self.held.retain(|k| k != key);
            self.changed = Some(Instant::now());
        }
    }

    fn down(&self, k: &str) -> bool {
        self.held.iter().any(|h| h == k) || self.tapped.iter().any(|t| t == k)
    }

    /// Whether any key has been used, so the keyboard counts as plugged in.
    pub fn used(&self) -> bool {
        !self.held.is_empty() || !self.tapped.is_empty()
    }
}

impl Reader for Keyboard {
    fn read(&self, source: &Source, _click: bool, reach: f32) -> Reading {
        match source {
            Source::Key(k) => bindings::digital(self.down(k), reach),
            _ => Reading::default(),
        }
    }
}

/// How old each source's newest input was when [`Inputs::read`] last read it: the time from
/// its arrival in the player (the adapter's report coming off USB, the window's key event, the
/// gamepad library's event) to the read. The keyboard and gamepads have an age only for a read
/// that took in a new event; the adapter's report is always the latest one.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct InputAges {
    pub adapter: Option<Duration>,
    pub keyboard: Option<Duration>,
    pub gamepad: Option<Duration>,
}

/// Which backend owns a connected gamepad.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PadBackend<G = gilrs::GamepadId> {
    Gilrs(G),
    RawHid(u64),
}

/// Session-scoped backend key used to reclaim a disconnected controller's ordinal across replugs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PadKey {
    Gilrs(usize),
    RawHid(u64),
}

/// A connected gamepad: its backend handle this run, its identity, and the box it is, if
/// melee-hd recognizes one.
struct Pad<G = gilrs::GamepadId> {
    backend: PadBackend<G>,
    device: DeviceId,
    model: Option<&'static boxes::Model>,
    /// Its name in the Controllers tab read as a gamepad, and as the box it is.
    names: (String, Option<String>),
    /// When `backend` is [`PadBackend::RawHid`], the specific `gilrs` gamepad instance whose
    /// `DeviceId` was handed off to this Raw HID pad so handback restores it only to that exact
    /// instance rather than whichever same-UUID pad appears first.
    handed_from_gilrs: Option<G>,
}

/// Lightweight `Copy` view of a connected `gilrs` gamepad used by [`reconcile_pads`].
#[derive(Clone, Copy)]
struct GilrsDescriptor<G> {
    id: G,
    raw_id: usize,
    vendor_id: Option<u16>,
    product_id: Option<u16>,
    uuid: [u8; 16],
}

/// How a connected gamepad is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum How {
    /// As the box it is: its report decoded exactly, through a GameCube controller's bindings.
    Box(boxes::Report),
    /// Through a gamepad's bindings, gilrs's filters skipped if it's set to "No deadzone,
    /// exact".
    Pad { exact: bool },
}

/// How gamepad `device`, the box `model` if melee-hd recognizes one, is read under `config` on
/// `platform`: a recognized box as itself unless the player turned its box reading off, or the
/// platform can't decode its DInput HID codes (falling back to standard gamepad reading).
fn how_on(
    config: &Config,
    device: &DeviceId,
    model: Option<&boxes::Model>,
    platform: boxes::Platform,
) -> How {
    match model {
        Some(m)
            if config.reads_box(device)
                && (m.report != boxes::Report::HayBoxDInput || platform.supports_dinput()) =>
        {
            How::Box(m.report)
        }
        _ => How::Pad {
            exact: config.is_exact(device),
        },
    }
}

/// How gamepad `device`, the box `model` if melee-hd recognizes one, is read under `config`.
fn how(config: &Config, device: &DeviceId, model: Option<&boxes::Model>) -> How {
    how_on(config, device, model, boxes::PLATFORM)
}

/// Every controller the player reads, each playing its port ([`ports`]).
pub struct Inputs {
    pub keyboard: Keyboard,
    gilrs: Option<gilrs::Gilrs>,
    raw_hid: Option<raw_hid::RawHid>,
    pub adapter: Option<Arc<Adapter>>,
    /// The inputs' ages at the last read.
    pub ages: InputAges,
    /// What the player set: ports and bindings.
    config: Config,
    /// The ports devices took on their own.
    ports: Ports,
    /// The gamepads connected (Raw HID devices first, then gilrs's unclaimed devices).
    pads: Vec<Pad>,
    /// Session-scoped `(backend key -> DeviceId)` history so unplugging two identical controllers
    /// and reconnecting the second one first reclaims its previous ordinal on a stable backend id
    /// instead of silently transferring the first controller's bindings and port.
    seen_pads: Vec<(PadKey, DeviceId)>,
    /// Gamepad buttons pressed since the last game read.
    taps: Vec<(usize, gilrs::Button)>,
    /// Gamepad buttons pressed during the current Controllers tab frame (for [`Inputs::active`],
    /// never leaked to gameplay [`Inputs::read`]).
    ui_taps: Vec<(usize, gilrs::Button)>,
    /// The devices present at the last read and the ports they played.
    playing: Vec<(DeviceId, Option<u8>)>,
    /// The name of every device seen, for while it's away.
    names: Vec<(DeviceId, String)>,
    /// Each kind's default bindings, for devices the player didn't rebind.
    defaults: [Bindings; 3],
    /// The box layouts' Melee mode for each device played through one, with the SOCD
    /// resolution's memory from one read to the next.
    box_modes: Vec<(DeviceId, melee_phob::haybox::Melee20Button)>,
    /// Scratch buffers reused across `read` ticks to avoid per-tick heap allocations.
    connected_scratch: Vec<gilrs::GamepadId>,
    connected_raw_scratch: Vec<u64>,
    raw_snapshot_scratch: Vec<raw_hid::DeviceSnapshot>,
    raw_claimed_scratch: Vec<(u16, u16)>,
    gilrs_vid_pids_scratch: Vec<(Option<u16>, Option<u16>)>,
    gilrs_entries_scratch: Vec<GilrsDescriptor<gilrs::GamepadId>>,
    suppressed_gilrs_scratch: Vec<gilrs::GamepadId>,
    present_scratch: Vec<DeviceId>,
    ports_scratch: Vec<Option<u8>>,
    decided_scratch: Vec<bool>,
    pad_taps_scratch: Vec<gilrs::Button>,
    started: Instant,
}

impl Inputs {
    /// The controllers; `adapter` starts reading a GameCube adapter.
    pub fn new(adapter: bool) -> Inputs {
        // gilrs's filters (its deadzone and jitter filter) and its state's updates are applied
        // per device in `pump`: every gamepad gets them as gilrs's default does, except boxes
        // and those set to "No deadzone, exact".
        let gilrs = match gilrs::GilrsBuilder::new()
            .with_default_filters(false)
            .set_update_state(false)
            .build()
        {
            Ok(g) => Some(g),
            Err(e) => {
                eprintln!("input: no gamepads ({e})");
                None
            }
        };
        Inputs {
            keyboard: Keyboard::default(),
            gilrs,
            raw_hid: raw_hid::RawHid::start(),
            adapter: adapter.then(Adapter::start),
            ages: InputAges::default(),
            config: Config::default(),
            ports: Ports::default(),
            pads: Vec::new(),
            seen_pads: Vec::new(),
            taps: Vec::new(),
            ui_taps: Vec::new(),
            playing: Vec::new(),
            names: Vec::new(),
            defaults: [
                Bindings::gamecube(),
                Bindings::gamepad(),
                Bindings::keyboard(),
            ],
            box_modes: Vec::new(),
            connected_scratch: Vec::new(),
            connected_raw_scratch: Vec::new(),
            raw_snapshot_scratch: Vec::new(),
            raw_claimed_scratch: Vec::new(),
            gilrs_vid_pids_scratch: Vec::new(),
            gilrs_entries_scratch: Vec::new(),
            suppressed_gilrs_scratch: Vec::new(),
            present_scratch: Vec::new(),
            ports_scratch: Vec::new(),
            decided_scratch: Vec::new(),
            pad_taps_scratch: Vec::new(),
            started: Instant::now(),
        }
    }

    /// The player's current controller config (ports and bindings).
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// The player's ports and bindings, from the next read.
    pub fn set_config(&mut self, config: Config) {
        // A box layout or its options changed starts its Melee mode afresh.
        self.box_modes.retain(|m| {
            config.box_layout(&m.0) == self.config.box_layout(&m.0)
                && config.box_options(&m.0) == self.config.box_options(&m.0)
        });
        self.config = config;
    }

    /// A key of the window's pressed or released (by winit's name for its key code): the
    /// keyboard controller takes the presses of the keys its bindings use, and every release,
    /// so no key stays held.
    pub fn key(&mut self, name: &str, pressed: bool) {
        let uses = match self.config.box_layout(&DeviceId::Keyboard) {
            Some(k) => k.uses_key(name),
            None => self.bindings(&DeviceId::Keyboard).uses_key(name),
        };
        if !pressed || uses {
            self.keyboard.set(name, pressed);
        }
    }

    /// Releases all held keyboard keys and resets keyboard box-mode SOCD memory so a fresh press
    /// after focus loss or a panel transition cannot inherit a pre-blur No-Reactivation lock.
    pub fn release_keyboard(&mut self) {
        self.keyboard = Keyboard::default();
        self.box_modes.retain(|m| m.0 != DeviceId::Keyboard);
    }

    /// Snapshots Windows Raw HID devices (when active) into `raw_snapshot_scratch`, returning
    /// the newest report arrival time seen since the previous read.
    fn snapshot_raw_hid(&mut self, ui: bool, clear_both: bool) -> Option<Instant> {
        if let Some(raw) = &self.raw_hid {
            raw.snapshot_into(&mut self.raw_snapshot_scratch, ui, clear_both);
        }
        self.raw_snapshot_scratch
            .iter()
            .filter_map(|s| s.last_report)
            .max()
    }

    /// Takes in Raw HID snapshots and gilrs's events: the gamepads connected and the buttons
    /// pressed since. Each gilrs event goes through gilrs's default filters (its D-pad axes as
    /// buttons, the jitter filter, the deadzone, as `Gilrs::next_event` applies them) unless its
    /// gamepad reads exact (a box, or "No deadzone, exact"), then into gilrs's state. Suppressed
    /// gilrs pads (owned by Raw HID) still drain through filters into `g.update` so their standby
    /// state stays current on handback, without emitting duplicate taps or gamepad age. Returns
    /// `(newest_gilrs_time, newest_raw_hid_time)`.
    fn pump_with_config(
        &mut self,
        ui: bool,
        config: Option<&Config>,
        clear_raw_both: bool,
    ) -> (Option<SystemTime>, Option<Instant>) {
        use gilrs::Filter;
        use gilrs::ev::filter::{Jitter, axis_dpad_to_button, deadzone};
        let newest_raw = self.snapshot_raw_hid(ui, clear_raw_both);
        let Some(mut g) = self.gilrs.take() else {
            self.connect_with_gilrs(None);
            return (None, newest_raw);
        };
        // Reconcile Raw HID claims before draining gilrs events so events from a Raw HID-claimed
        // controller are immediately suppressed from gameplay/UI output while still updating
        // gilrs's standby state.
        self.connect_with_gilrs(Some(&g));
        let mut newest: Option<SystemTime> = None;
        while let Some(e) = g.next_event() {
            if is_adapter(&g.gamepad(e.id)) {
                continue;
            }
            // A gamepad not yet known takes its identity before its first event is filtered;
            // the adapter (macOS) and Raw HID-claimed controllers never become active gilrs pads.
            if !self
                .pads
                .iter()
                .any(|p| p.backend == PadBackend::Gilrs(e.id))
                && !self.suppressed_gilrs_scratch.contains(&e.id)
            {
                self.connect_with_gilrs(Some(&g));
            }
            let suppressed = self.suppressed_gilrs_scratch.contains(&e.id);
            let pad_how = self.how_for_with_config(e.id, &g.gamepad(e.id), config);
            let ev = match pad_how {
                How::Box(boxes::Report::HayBoxXInput) => {
                    // On Linux, `xpad` exposes Xbox 360 D-pad presses as ABS_HAT0X/Y axes while
                    // `XInput::of` reads DPad buttons; convert D-pad axes only, preserving raw sticks.
                    Some(e).filter_ev(&axis_dpad_to_button, &mut g)
                }
                How::Box(_) => Some(e),
                How::Pad { exact: true } => Some(e).filter_ev(&axis_dpad_to_button, &mut g),
                How::Pad { exact: false } => Some(e)
                    .filter_ev(&axis_dpad_to_button, &mut g)
                    .filter_ev(&Jitter::new(), &mut g)
                    .filter_ev(&deadzone, &mut g),
            };
            let Some(ev) = ev.filter(|ev| !ev.is_dropped()) else {
                continue;
            };
            let raw_id = usize::from(ev.id);
            let action = match ev.event {
                gilrs::EventType::ButtonPressed(b, _) => GilrsEventAction::ButtonPressed(b),
                gilrs::EventType::Disconnected => GilrsEventAction::Disconnected,
                _ => GilrsEventAction::Other,
            };
            let mut taps = TapState {
                taps: &mut self.taps,
                ui_taps: &mut self.ui_taps,
                newest: &mut newest,
            };
            route_gilrs_event(
                action,
                raw_id,
                ev.time,
                suppressed,
                ui,
                &mut taps,
                || g.update(&ev),
                || self.pads.retain(|p| p.backend != PadBackend::Gilrs(ev.id)),
            );
        }
        self.connect_with_gilrs(Some(&g));
        self.gilrs = Some(g);
        (newest, newest_raw)
    }

    /// How gilrs's gamepad `id` is read under `config` (or `self.config` when `None`): a box read
    /// raw, or a standard gamepad (exact mode keeps hat-to-D-pad-button conversion while bypassing
    /// jitter and deadzone filters). For a suppressed `gilrs` pad whose controller is owned by Raw
    /// HID, resolves the active Raw HID pad's `DeviceId` so standby filtering matches its `exact`
    /// setting.
    fn how_for_with_config(
        &self,
        id: gilrs::GamepadId,
        gp: &gilrs::Gamepad<'_>,
        config: Option<&Config>,
    ) -> How {
        let cfg = config.unwrap_or(&self.config);
        if let Some(p) = self
            .pads
            .iter()
            .find(|p| p.backend == PadBackend::Gilrs(id))
        {
            return how(cfg, &p.device, p.model);
        }
        if let Some((v, p)) = gp.vendor_id().zip(gp.product_id()) {
            let uuid = raw_hid::device_uuid(v, p);
            if let Some(pad) = self.pads.iter().find(|pad| {
                matches!(pad.backend, PadBackend::RawHid(_))
                    && matches!(pad.device, DeviceId::Gamepad { uuid: u, .. } if u == uuid)
            }) {
                return how(cfg, &pad.device, pad.model);
            }
        }
        How::Pad { exact: false }
    }

    /// Reconciles connected Raw HID and gilrs gamepads: restricts Raw HID takeover to single-pad
    /// unambiguous matches, preserves `DeviceId` ordinals across Raw HID <-> gilrs handoffs, and
    /// drops disconnected devices.
    fn connect_with_gilrs(&mut self, g: Option<&gilrs::Gilrs>) {
        self.gilrs_entries_scratch.clear();
        if let Some(g) = g {
            for (id, gp) in g.gamepads() {
                // The adapter, where gilrs sees it (macOS's HID driver), is the adapter's to
                // read, its controllers `DeviceId::Adapter`: never a gamepad device.
                if is_adapter(&gp) {
                    continue;
                }
                self.gilrs_entries_scratch.push(GilrsDescriptor {
                    id,
                    raw_id: usize::from(id),
                    vendor_id: gp.vendor_id(),
                    product_id: gp.product_id(),
                    uuid: gp.uuid(),
                });
            }
        }
        let raw_hid = self.raw_hid.as_ref();
        let mut state = ReconcileState {
            pads: &mut self.pads,
            seen_pads: &mut self.seen_pads,
            connected: &mut self.connected_scratch,
            connected_raw: &mut self.connected_raw_scratch,
            suppressed: &mut self.suppressed_gilrs_scratch,
            gilrs_vid_pids: &mut self.gilrs_vid_pids_scratch,
            raw_claimed: &mut self.raw_claimed_scratch,
            taps: &mut self.taps,
            ui_taps: &mut self.ui_taps,
        };
        reconcile_pads(
            &mut state,
            &self.gilrs_entries_scratch,
            &self.raw_snapshot_scratch,
            |id| {
                g.map(|g| g.gamepad(id).name().to_owned())
                    .unwrap_or_default()
            },
            |key| raw_hid.and_then(|r| r.device_name(key)),
            !cfg!(target_os = "macos"),
        );
    }

    /// Fills `self.present_scratch` with the devices present, in [`Ports::assign`]'s order:
    /// the adapter's controllers, the gamepads, the keyboard.
    fn fill_present(&mut self, gc: &[Option<PadStatus>; 4]) {
        self.present_scratch.clear();
        for (n, p) in gc.iter().enumerate() {
            if p.is_some() {
                let d = DeviceId::Adapter(n as u8);
                remember(&mut self.names, &d, ports::adapter_name_str(n as u8));
                self.present_scratch.push(d);
            }
        }
        for p in &self.pads {
            // Named as the box it is while it's read as one.
            let name = match (
                &p.names,
                matches!(how(&self.config, &p.device, p.model), How::Box(_)),
            ) {
                ((_, Some(b)), true) => b,
                ((g, _), _) => g,
            };
            remember(&mut self.names, &p.device, name);
            self.present_scratch.push(p.device.clone());
        }
        remember(&mut self.names, &DeviceId::Keyboard, ports::KEYBOARD);
        self.present_scratch.push(DeviceId::Keyboard);
    }

    /// Whether the adapter has had its chance to report its controllers, so where devices go
    /// can be remembered ([`ports::SETTLE`]).
    fn settled(&self) -> bool {
        self.adapter
            .as_ref()
            .is_none_or(|a| a.report_time().is_some())
            || self.started.elapsed() >= ports::SETTLE
    }

    /// `d`'s bindings: the player's, else its kind's default (a gamepad's for a box with its
    /// box reading off, as `Config::default_bindings`).
    fn bindings(&self, d: &DeviceId) -> &Bindings {
        match self.config.bindings.iter().find(|b| b.0 == *d) {
            Some(b) => &b.1,
            None => match d {
                DeviceId::Box {
                    vendor, product, ..
                } if !matches!(
                    how(&self.config, d, boxes::model(*vendor, *product)),
                    How::Box(_)
                ) =>
                {
                    &self.defaults[1]
                }
                DeviceId::Adapter(_) | DeviceId::Box { .. } => &self.defaults[0],
                DeviceId::Gamepad { .. } => &self.defaults[1],
                DeviceId::Keyboard => &self.defaults[2],
            },
        }
    }

    /// The connected gamepad (or box) `d` and how `config` reads it.
    fn pad_with_config(&self, d: &DeviceId, config: &Config) -> Option<(&Pad, How)> {
        let pad = self.pads.iter().find(|p| p.device == *d)?;
        Some((pad, how(config, d, pad.model)))
    }

    /// The connected gamepad (or box) `d` and how it's read now.
    fn pad(&self, d: &DeviceId) -> Option<(&Pad, How)> {
        self.pad_with_config(d, &self.config)
    }

    /// The GameCube report box `d` sends now, as a `PADStatus` ([`boxes`]), while `config` reads
    /// it as a box.
    fn box_report_with_config(&self, d: &DeviceId, config: &Config) -> Option<PadStatus> {
        let g = self.gilrs.as_ref()?;
        let (pad, How::Box(report)) = self.pad_with_config(d, config)? else {
            return None;
        };
        let PadBackend::Gilrs(pad_id) = pad.backend else {
            return None;
        };
        let gp = g.gamepad(pad_id);
        Some(match report {
            boxes::Report::HayBoxDInput => {
                boxes::hid(boxes::PLATFORM, boxes::gilrs_values(&gp)).haybox_status()
            }
            boxes::Report::HayBoxXInput => boxes::XInput::of(&gp).haybox_status(),
        })
    }

    /// The GameCube report box `d` sends now, as a `PADStatus` ([`boxes`]), while it's read as
    /// a box.
    fn box_report(&self, d: &DeviceId) -> Option<PadStatus> {
        self.box_report_with_config(d, &self.config)
    }

    /// The `PADStatus` device `d` plays now. A box layout's Melee mode moves on by one report.
    fn pad_of(&mut self, d: &DeviceId, gc: &[Option<PadStatus>; 4]) -> Option<PadStatus> {
        match d {
            DeviceId::Adapter(n) => {
                let p = gc[*n as usize]?;
                let b = self.bindings(d);
                Some(if *b == self.defaults[0] {
                    p
                } else {
                    b.pad(&bindings::GcReader(&p))
                })
            }
            DeviceId::Box { .. } | DeviceId::Gamepad { .. } => {
                let (backend, how) = {
                    let (pad, how) = self.pad(d)?;
                    (pad.backend, how)
                };
                match backend {
                    PadBackend::Gilrs(pad_id) => {
                        let How::Pad { exact } = how else {
                            let p = self.box_report(d)?;
                            let b = self.bindings(d);
                            return Some(if *b == self.defaults[0] {
                                p
                            } else {
                                b.pad(&bindings::GcReader(&p))
                            });
                        };
                        let pad_idx = usize::from(pad_id);
                        self.pad_taps_scratch.clear();
                        self.pad_taps_scratch
                            .extend(self.taps.iter().filter(|t| t.0 == pad_idx).map(|t| t.1));
                        let g = self.gilrs.as_ref()?;
                        let b = self.bindings(d);
                        Some(b.pad(&bindings::GamepadReader {
                            state: &g.gamepad(pad_id),
                            taps: &self.pad_taps_scratch,
                            exact,
                        }))
                    }
                    PadBackend::RawHid(key) => {
                        let How::Pad { exact } = how else {
                            return None;
                        };
                        let snap = *self.raw_snapshot_scratch.iter().find(|s| s.key == key)?;
                        self.pad_taps_scratch.clear();
                        for (i, &btn) in bindings::BUTTONS.iter().enumerate() {
                            if (snap.taps >> i) & 1 != 0 {
                                self.pad_taps_scratch.push(btn);
                            }
                        }
                        let b = self.bindings(d);
                        let filtered = raw_hid::FilteredRawState {
                            state: &snap.state,
                            filtered_axes: &snap.filtered_axes,
                            exact,
                        };
                        Some(b.pad(&bindings::GamepadReader {
                            state: &filtered,
                            taps: &self.pad_taps_scratch,
                            exact,
                        }))
                    }
                }
            }
            DeviceId::Keyboard => match self.config.box_layout(d) {
                Some(keys) => {
                    let held = keys.inputs(|k| self.keyboard.down(k));
                    let mode = match self.box_modes.iter().position(|m| m.0 == *d) {
                        Some(i) => &mut self.box_modes[i].1,
                        None => {
                            let mode = self.config.box_options(d).mode();
                            self.box_modes.push((d.clone(), mode));
                            &mut self.box_modes.last_mut().expect("just pushed").1
                        }
                    };
                    Some(boxes::haybox_status(&mode.update(held)))
                }
                None => Some(self.bindings(d).pad(&self.keyboard)),
            },
        }
    }

    /// The four ports as the PAD library would read them now: `err` is
    /// `PAD_ERR_NO_CONTROLLER` on a port nothing plays.
    pub fn read(&mut self) -> [PadStatus; 4] {
        let none = PadStatus {
            err: ERR_NO_CONTROLLER,
            ..PadStatus::default()
        };
        let now = Instant::now();
        let (gc, adapter_at) = self
            .adapter
            .as_ref()
            .map_or(([None; 4], None), |a| a.ports_with_time());
        self.ages = InputAges {
            adapter: adapter_at.map(|t| now.saturating_duration_since(t)),
            keyboard: self
                .keyboard
                .changed
                .take()
                .map(|t| now.saturating_duration_since(t)),
            gamepad: None,
        };
        let (newest_gilrs, newest_raw) = self.pump_with_config(false, None, false);
        let after_pump = Instant::now();
        let gilrs_age =
            newest_gilrs.map(|t| SystemTime::now().duration_since(t).unwrap_or_default());
        let raw_age = newest_raw.map(|t| after_pump.saturating_duration_since(t));
        self.ages.gamepad = match (raw_age, gilrs_age) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        self.fill_present(&gc);
        if self.settled() {
            self.ports.assign_into(
                &self.present_scratch,
                &self.config,
                &mut self.ports_scratch,
                &mut self.decided_scratch,
            );
        } else {
            let mut preview = self.ports.clone();
            preview.assign_into(
                &self.present_scratch,
                &self.config,
                &mut self.ports_scratch,
                &mut self.decided_scratch,
            );
        }
        let mut out = [none; 4];
        let mut filled = [false; 4];
        for i in 0..self.present_scratch.len() {
            let Some(port) = self.ports_scratch[i].map(usize::from) else {
                continue;
            };
            let d = self.present_scratch[i].clone();
            if let Some(p) = self.pad_of(&d, &gc) {
                combine(&mut out[port], filled[port], p);
                filled[port] = true;
            }
        }
        self.keyboard.tapped.clear();
        self.taps.clear();
        self.ui_taps.clear();
        self.playing.clear();
        self.playing.extend(
            self.present_scratch
                .iter()
                .cloned()
                .zip(self.ports_scratch.iter().copied()),
        );
        out
    }

    /// The devices the Controllers tab shows, with the ports they'd play under `config`: those
    /// present, then those away that hold a port or that the player placed.
    pub fn look(&mut self, config: &Config) -> Vec<DeviceInfo> {
        let gc = self.adapter.as_ref().map_or([None; 4], |a| a.ports());
        self.taps.clear();
        self.ui_taps.clear();
        self.pump_with_config(true, Some(config), true);
        self.fill_present(&gc);
        self.preview_devices(&self.present_scratch, config)
    }

    fn preview_devices(&self, present: &[DeviceId], config: &Config) -> Vec<DeviceInfo> {
        let mut preview = self.ports.clone();
        let ports = preview.assign(present, config);
        let name = |names: &[(DeviceId, String)], d: &DeviceId| {
            names
                .iter()
                .find(|n| n.0 == *d)
                .map_or_else(|| d.key(), |n| n.1.clone())
        };
        let mut out: Vec<DeviceInfo> = present
            .iter()
            .zip(ports)
            .map(|(d, port)| DeviceInfo {
                id: d.clone(),
                name: name(&self.names, d),
                connected: true,
                port,
            })
            .collect();
        for c in &config.ports {
            if !present.contains(&c.device) {
                out.push(DeviceInfo {
                    id: c.device.clone(),
                    name: c.name.clone(),
                    connected: false,
                    port: c.port,
                });
            }
        }
        for (d, port) in preview.away(present) {
            if config.chosen(d).is_none() && !config.ports.iter().any(|c| c.port == Some(port)) {
                out.push(DeviceInfo {
                    id: d.clone(),
                    name: name(&self.names, d),
                    connected: false,
                    port: Some(port),
                });
            }
        }
        out
    }

    /// What `device` holds pressed now (and, for a gamepad, any button it pressed since the
    /// last look), for Rebind… to take the input the player presses under `config` (such as a
    /// Settings panel's draft config before Close/Apply) so toggling "Read as a box controller"
    /// and rebinding immediately filters events and captures the matching [`Source`] kind.
    /// The keyboard's come from the window's key events instead.
    pub fn active_with_config(&mut self, device: &DeviceId, config: &Config) -> Vec<Source> {
        let mut out = Vec::new();
        let gc_held = |p: PadStatus, out: &mut Vec<Source>| {
            let r = bindings::GcReader(&p);
            for t in Target::ALL {
                let s = Source::Gc(t);
                if t != Target::Modifier && r.read(&s, false, 127.0).pressed {
                    out.push(s);
                }
            }
        };
        match device {
            DeviceId::Adapter(n) => {
                let gc = self.adapter.as_ref().map_or([None; 4], |a| a.ports());
                if let Some(p) = gc[*n as usize] {
                    gc_held(p, &mut out);
                }
            }
            DeviceId::Box { .. } | DeviceId::Gamepad { .. } => {
                self.pump_with_config(true, Some(config), false);
                let Some((pad, how)) = self.pad_with_config(device, config) else {
                    return out;
                };
                match pad.backend {
                    PadBackend::Gilrs(pad_id) => {
                        let Some(g) = self.gilrs.as_ref() else {
                            return out;
                        };
                        if let How::Box(_) = how {
                            if let Some(p) = self.box_report_with_config(device, config) {
                                gc_held(p, &mut out);
                            }
                            return out;
                        }
                        let gp = g.gamepad(pad_id);
                        let id = usize::from(pad_id);
                        for b in bindings::BUTTONS {
                            if gp.is_pressed(b) || self.ui_taps.contains(&(id, b)) {
                                out.push(Source::Button(b));
                            }
                        }
                        for a in bindings::AXES {
                            let v = gp.value(a);
                            if v.abs() >= 0.6 {
                                out.push(Source::Axis(a, v > 0.0));
                            }
                        }
                        self.ui_taps.retain(|t| t.0 != id);
                    }
                    PadBackend::RawHid(key) => {
                        let Some(snap) = self.raw_snapshot_scratch.iter().find(|s| s.key == key)
                        else {
                            return out;
                        };
                        for (i, &b) in bindings::BUTTONS.iter().enumerate() {
                            if snap.state.is_pressed(b) || (snap.taps >> i) & 1 != 0 {
                                out.push(Source::Button(b));
                            }
                        }
                        for a in bindings::AXES {
                            let v = snap.state.axis_value(a);
                            if v.abs() >= 0.6 {
                                out.push(Source::Axis(a, v > 0.0));
                            }
                        }
                    }
                }
            }
            DeviceId::Keyboard => {
                out.extend(self.keyboard.held.iter().map(|k| Source::Key(k.clone())));
            }
        }
        out
    }

    /// Rumble for each port, as the match asks for it: each controller on the adapter rumbles
    /// with the port it plays.
    pub fn rumble(&self, on: [bool; 4]) {
        if let Some(a) = &self.adapter {
            a.rumble(motors(&self.playing, on));
        }
    }

    /// Lets the controllers go: the adapter's motors off, its interface released, and the Raw
    /// HID reader thread stopped.
    pub fn close(&mut self) {
        if let Some(a) = self.adapter.take() {
            a.close();
        }
        if let Some(mut r) = self.raw_hid.take() {
            r.close();
        }
    }
}

impl Drop for Inputs {
    fn drop(&mut self) {
        self.close();
    }
}

/// Whether gilrs's gamepad is the GameCube adapter (as macOS's HID driver shows it to gilrs).
fn is_adapter(gp: &gilrs::Gamepad<'_>) -> bool {
    gp.vendor_id()
        .zip(gp.product_id())
        .is_some_and(|(v, p)| adapter::is_adapter(v, p))
}

/// Keeps `d`'s name for while it's away.
fn remember(names: &mut Vec<(DeviceId, String)>, d: &DeviceId, name: &str) {
    match names.iter_mut().find(|n| n.0 == *d) {
        Some(n) if n.1 != name => n.1 = name.to_owned(),
        Some(_) => {}
        None => names.push((d.clone(), name.to_owned())),
    }
}

/// Adds device `p` to a port's `into`: the first device on it gives everything; each one after
/// adds its buttons, moves an axis it holds off centre and presses a trigger further.
fn combine(into: &mut PadStatus, filled: bool, p: PadStatus) {
    if !filled {
        *into = p;
        return;
    }
    into.button |= p.button;
    for (a, b) in [
        (&mut into.stick_x, p.stick_x),
        (&mut into.stick_y, p.stick_y),
        (&mut into.substick_x, p.substick_x),
        (&mut into.substick_y, p.substick_y),
    ] {
        if b != 0 {
            *a = b;
        }
    }
    into.trigger_left = into.trigger_left.max(p.trigger_left);
    into.trigger_right = into.trigger_right.max(p.trigger_right);
}

/// The adapter's motors: each adapter port's as the game port its controller plays asks.
fn motors(playing: &[(DeviceId, Option<u8>)], on: [bool; 4]) -> [bool; 4] {
    let mut m = [false; 4];
    for (d, port) in playing {
        if let (DeviceId::Adapter(n), Some(p)) = (d, port) {
            m[*n as usize] = on[*p as usize];
        }
    }
    m
}

#[derive(Clone, Copy)]
enum GilrsEventAction {
    ButtonPressed(gilrs::Button),
    Disconnected,
    Other,
}

struct TapState<'a> {
    taps: &'a mut Vec<(usize, gilrs::Button)>,
    ui_taps: &'a mut Vec<(usize, gilrs::Button)>,
    newest: &'a mut Option<SystemTime>,
}

/// Routes a filtered `gilrs` event: ALWAYS invokes `on_update` (`g.update(&ev)`) so `gilrs`'s
/// standby state stays current even while Raw HID owns the controller, and only records gameplay/UI
/// taps, disconnect pad removal, and event age when not suppressed.
#[allow(clippy::too_many_arguments)]
fn route_gilrs_event(
    action: GilrsEventAction,
    raw_id: usize,
    time: SystemTime,
    suppressed: bool,
    ui: bool,
    taps: &mut TapState<'_>,
    on_update: impl FnOnce(),
    on_disconnect: impl FnOnce(),
) {
    on_update();
    if suppressed {
        return;
    }
    match action {
        GilrsEventAction::ButtonPressed(b) => {
            if ui {
                taps.ui_taps.push((raw_id, b));
            } else {
                taps.taps.push((raw_id, b));
            }
        }
        GilrsEventAction::Disconnected => {
            taps.taps.retain(|t| t.0 != raw_id);
            taps.ui_taps.retain(|t| t.0 != raw_id);
            on_disconnect();
        }
        GilrsEventAction::Other => {}
    }
    *taps.newest = (*taps.newest).max(Some(time));
}

struct ReconcileState<'a, G> {
    pads: &'a mut Vec<Pad<G>>,
    seen_pads: &'a mut Vec<(PadKey, DeviceId)>,
    connected: &'a mut Vec<G>,
    connected_raw: &'a mut Vec<u64>,
    suppressed: &'a mut Vec<G>,
    gilrs_vid_pids: &'a mut Vec<(Option<u16>, Option<u16>)>,
    raw_claimed: &'a mut Vec<(u16, u16)>,
    taps: &'a mut Vec<(usize, gilrs::Button)>,
    ui_taps: &'a mut Vec<(usize, gilrs::Button)>,
}

/// Reconciles active `gilrs` and Raw HID gamepads:
/// 1. Computes single-pad unambiguous Raw HID claims (`raw_total == 1 && raw_verified == 1 && gilrs_count <= 1`).
/// 2. Removes outgoing Raw HID pads (capturing their `DeviceId`s and clearing their `seen_pads`
///    entries) BEFORE rebuilding `gilrs` pads so a Raw HID -> `gilrs` handoff reuses `nth == 0`
///    instead of bumping to `nth == 1`.
/// 3. Suppresses claimed `gilrs` pads (capturing their `DeviceId`s for the incoming Raw HID pad)
///    and transfers `DeviceId` ordinals cleanly in both directions.
fn reconcile_pads<G: Copy + PartialEq>(
    state: &mut ReconcileState<'_, G>,
    gilrs_entries: &[GilrsDescriptor<G>],
    raw_snapshots: &[raw_hid::DeviceSnapshot],
    gilrs_name: impl Fn(G) -> String,
    device_name: impl Fn(u64) -> Option<String>,
    stable_backend_ids: bool,
) {
    state.gilrs_vid_pids.clear();
    for gp in gilrs_entries {
        state.gilrs_vid_pids.push((gp.vendor_id, gp.product_id));
    }
    raw_hid::unambiguously_claimed_vid_pids(raw_snapshots, state.gilrs_vid_pids, state.raw_claimed);

    state.connected.clear();
    state.connected_raw.clear();
    state.suppressed.clear();

    for snap in raw_snapshots {
        if snap.has_report
            && state
                .raw_claimed
                .contains(&(snap.vendor_id, snap.product_id))
        {
            state.connected_raw.push(snap.key);
        }
    }

    // Remove outgoing Raw HID pads BEFORE processing `gilrs` so a pad handing back from Raw HID
    // to `gilrs` reclaims its exact `DeviceId` / ordinal (`nth`) on its original `gilrs` instance
    // instead of bumping to a new ordinal or stealing another identical pad's identity.
    let mut handoff_from_raw: Vec<(Option<G>, DeviceId)> = Vec::new();
    let connected_raw = &state.connected_raw;
    state.pads.retain(|p| {
        if let PadBackend::RawHid(key) = p.backend
            && !connected_raw.contains(&key)
        {
            if matches!(p.device, DeviceId::Gamepad { .. }) {
                handoff_from_raw.push((p.handed_from_gilrs, p.device.clone()));
            }
            state.seen_pads.retain(|(k, _)| *k != PadKey::RawHid(key));
            return false;
        }
        true
    });

    let mut handoff_from_gilrs: Vec<(G, [u8; 16], Option<DeviceId>)> = Vec::new();
    for gp in gilrs_entries {
        let claimed_uuid = gp
            .vendor_id
            .zip(gp.product_id)
            .map(|(v, p)| raw_hid::device_uuid(v, p));
        let instance_mismatch = claimed_uuid.is_some_and(|uuid| {
            state.pads.iter().any(|p| {
                matches!(p.backend, PadBackend::RawHid(_))
                    && matches!(p.device, DeviceId::Gamepad { uuid: u, .. } if u == uuid)
                    && p.handed_from_gilrs.is_some_and(|prev| prev != gp.id)
            })
        });
        if raw_hid::is_claimed_vid_pid(state.raw_claimed, gp.vendor_id, gp.product_id)
            && !instance_mismatch
        {
            state.suppressed.push(gp.id);
            if let Some(uuid) = claimed_uuid
                && let Some(raw_pad) = state.pads.iter_mut().find(|p| {
                    matches!(p.backend, PadBackend::RawHid(_))
                        && matches!(p.device, DeviceId::Gamepad { uuid: u, .. } if u == uuid)
                })
                && raw_pad.handed_from_gilrs.is_none()
            {
                raw_pad.handed_from_gilrs = Some(gp.id);
            }
            let existing_dev = state
                .pads
                .iter()
                .find(|p| p.backend == PadBackend::Gilrs(gp.id))
                .map(|p| p.device.clone())
                .or_else(|| {
                    state
                        .seen_pads
                        .iter()
                        .find(|(k, _)| *k == PadKey::Gilrs(gp.raw_id))
                        .map(|(_, d)| d.clone())
                })
                .filter(|d| matches!(d, DeviceId::Gamepad { .. }));
            if let Some(uuid) = claimed_uuid {
                handoff_from_gilrs.push((gp.id, uuid, existing_dev));
            }
            state
                .seen_pads
                .retain(|(k, _)| *k != PadKey::Gilrs(gp.raw_id));
            state.pads.retain(|p| p.backend != PadBackend::Gilrs(gp.id));
            state.taps.retain(|t| t.0 != gp.raw_id);
            state.ui_taps.retain(|t| t.0 != gp.raw_id);
            continue;
        }
        state.connected.push(gp.id);
        if !state
            .pads
            .iter()
            .any(|p| p.backend == PadBackend::Gilrs(gp.id))
        {
            let model = gp
                .vendor_id
                .zip(gp.product_id)
                .and_then(|(v, p)| boxes::model(v, p));
            let uuid = gp.uuid;
            let device = |nth| match model {
                Some(m) => DeviceId::Box {
                    vendor: m.vendor,
                    product: m.product,
                    nth,
                },
                None => DeviceId::Gamepad { uuid, nth },
            };
            let key = PadKey::Gilrs(gp.raw_id);
            let transferred_nth = if model.is_none() {
                let exact_idx = handoff_from_raw.iter().position(|(from_id, d)| {
                    *from_id == Some(gp.id)
                        && matches!(d, DeviceId::Gamepad { uuid: u, .. } if *u == uuid)
                        && !state.pads.iter().any(|p| p.device == *d)
                });
                let unowned_idx =
                    if exact_idx.is_none() && !state.seen_pads.iter().any(|(k, _)| *k == key) {
                        handoff_from_raw.iter().position(|(from_id, d)| {
                            from_id.is_none()
                                && matches!(d, DeviceId::Gamepad { uuid: u, .. } if *u == uuid)
                                && !state.pads.iter().any(|p| p.device == *d)
                        })
                    } else {
                        None
                    };
                exact_idx
                    .or(unowned_idx)
                    .and_then(|idx| match handoff_from_raw.remove(idx).1 {
                        DeviceId::Gamepad { nth, .. } => Some(nth),
                        _ => None,
                    })
            } else {
                None
            };
            let nth = transferred_nth.unwrap_or_else(|| {
                assign_pad_ordinal_in_use(
                    key,
                    &device,
                    |n| {
                        let cand = device(n);
                        state.pads.iter().any(|p| p.device == cand)
                            || handoff_from_raw.iter().any(|(from_id, d)| {
                                from_id.is_some_and(|id| {
                                    id != gp.id && gilrs_entries.iter().any(|e| e.id == id)
                                }) && *d == cand
                            })
                    },
                    state.seen_pads,
                    stable_backend_ids,
                )
            });
            let assigned = device(nth);
            if !stable_backend_ids {
                // On macOS, gilrs assigns a fresh GamepadId on every reconnect, so drop any stale
                // disconnected entry that previously held this ordinal to keep `seen_pads`
                // bounded and unambiguous.
                state.seen_pads.retain(|(k, d)| *k != key && *d != assigned);
                state.seen_pads.push((key, assigned.clone()));
            } else if let Some(slot) = state.seen_pads.iter_mut().find(|(k, _)| *k == key) {
                slot.1 = assigned.clone();
            } else {
                state.seen_pads.push((key, assigned.clone()));
            }
            let name = |base: &str| match nth {
                0 => base.to_owned(),
                n => format!("{base} ({})", n + 1),
            };
            let base_name = gilrs_name(gp.id);
            let names = (name(&base_name), model.map(|m| name(m.name)));
            state.pads.push(Pad {
                backend: PadBackend::Gilrs(gp.id),
                device: assigned,
                model,
                names,
                handed_from_gilrs: None,
            });
        }
    }

    for snap in raw_snapshots {
        if !snap.has_report
            || !state
                .raw_claimed
                .contains(&(snap.vendor_id, snap.product_id))
        {
            continue;
        }
        if !state
            .pads
            .iter()
            .any(|p| p.backend == PadBackend::RawHid(snap.key))
        {
            let uuid = raw_hid::device_uuid(snap.vendor_id, snap.product_id);
            let device = |nth| DeviceId::Gamepad { uuid, nth };
            let key = PadKey::RawHid(snap.key);
            let (handed_from_gilrs, transferred_nth) = handoff_from_gilrs
                .iter()
                .position(|(_, u, _)| *u == uuid)
                .map(|idx| {
                    let (from_id, _, dev) = handoff_from_gilrs.remove(idx);
                    let nth = dev.and_then(|d| match d {
                        DeviceId::Gamepad { uuid: du, nth }
                            if du == uuid && !state.pads.iter().any(|p| p.device == d) =>
                        {
                            Some(nth)
                        }
                        _ => None,
                    });
                    (Some(from_id), nth)
                })
                .unwrap_or((None, None));
            let nth = transferred_nth.unwrap_or_else(|| {
                assign_pad_ordinal_in_use(
                    key,
                    &device,
                    |n| state.pads.iter().any(|p| p.device == device(n)),
                    state.seen_pads,
                    true,
                )
            });
            let assigned = device(nth);
            if let Some(slot) = state.seen_pads.iter_mut().find(|(k, _)| *k == key) {
                slot.1 = assigned.clone();
            } else {
                state.seen_pads.push((key, assigned.clone()));
            }
            let base_name = device_name(snap.key)
                .unwrap_or_else(|| raw_hid::fallback_device_name(snap.vendor_id, snap.product_id));
            let display_name = match nth {
                0 => base_name,
                n => format!("{base_name} ({})", n + 1),
            };
            state.pads.push(Pad {
                backend: PadBackend::RawHid(snap.key),
                device: assigned,
                model: None,
                names: (display_name, None),
                handed_from_gilrs,
            });
        }
    }

    let connected = &state.connected;
    let connected_raw = &state.connected_raw;
    state.pads.retain(|p| match p.backend {
        PadBackend::Gilrs(id) => connected.contains(&id),
        PadBackend::RawHid(key) => connected_raw.contains(&key),
    });
    state.pads.sort_by_key(|p| match p.backend {
        PadBackend::RawHid(key) => (0u8, connected_raw.iter().position(|&c| c == key)),
        PadBackend::Gilrs(id) => (1u8, connected.iter().position(|&c| c == id)),
    });
    state.taps.retain(|t| {
        gilrs_entries
            .iter()
            .any(|gp| connected.contains(&gp.id) && gp.raw_id == t.0)
    });
    state.ui_taps.retain(|t| {
        gilrs_entries
            .iter()
            .any(|gp| connected.contains(&gp.id) && gp.raw_id == t.0)
    });
}

/// Chooses the ordinal (`nth`) for a newly connected gamepad with backend id `raw_id`: if this
/// backend id previously belonged to the same device kind in this session and that ordinal is not
/// currently held by another connected pad, reclaim it. When `stable_backend_ids` is true
/// (Windows/Linux), avoid ordinals reserved by other session-seen backend ids so plugging in a
/// new same-kind controller while an earlier one is unplugged never steals its bindings or port.
/// When `stable_backend_ids` is false (macOS, where gilrs assigns a fresh id on every reconnect),
/// reuse the lowest currently-unconnected ordinal so reconnecting a pad keeps its bindings and
/// port.
#[cfg(test)]
fn assign_pad_ordinal<K: Copy + PartialEq>(
    raw_id: K,
    device: &impl Fn(u8) -> DeviceId,
    connected: &[Pad],
    seen: &[(K, DeviceId)],
    stable_backend_ids: bool,
) -> u8 {
    assign_pad_ordinal_in_use(
        raw_id,
        device,
        |n| connected.iter().any(|p| p.device == device(n)),
        seen,
        stable_backend_ids,
    )
}

fn assign_pad_ordinal_in_use<K: Copy + PartialEq>(
    raw_id: K,
    device: &impl Fn(u8) -> DeviceId,
    in_use: impl Fn(u8) -> bool,
    seen: &[(K, DeviceId)],
    stable_backend_ids: bool,
) -> u8 {
    if let Some((_, prev)) = seen.iter().find(|(k, _)| *k == raw_id) {
        let prev_nth = match prev {
            DeviceId::Gamepad { nth, .. } | DeviceId::Box { nth, .. } => Some(*nth),
            _ => None,
        };
        if let Some(n) = prev_nth
            && *prev == device(n)
            && !in_use(n)
        {
            return n;
        }
    }
    if stable_backend_ids {
        let reserved_by_other =
            |n: u8| in_use(n) || seen.iter().any(|(k, d)| *k != raw_id && *d == device(n));
        if let Some(n) = (0..=u8::MAX).find(|&n| !reserved_by_other(n)) {
            return n;
        }
    }
    (0..=u8::MAX).find(|&n| !in_use(n)).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bindings::{A, L};

    /// The keyboard's default bindings, as `Keyboard::add` read it before bindings (3846341f).
    #[test]
    fn keyboard_directions_and_taps() {
        let b = Bindings::keyboard();
        let mut k = Keyboard::default();
        k.set("ArrowLeft", true);
        k.set("KeyX", true);
        k.set("KeyX", false);
        let pad = b.pad(&k);
        k.tapped.clear();
        assert_eq!(pad.stick_x, -127);
        // A tap released before the read still counts once.
        assert_eq!(pad.button & A, A);
        let pad = b.pad(&k);
        assert_eq!(pad.button & A, 0);
        k.set("ShiftLeft", true);
        let pad = b.pad(&k);
        assert_eq!(pad.stick_x, -64);
        k.set("KeyQ", true);
        let pad = b.pad(&k);
        assert_eq!((pad.button & L, pad.trigger_left), (L, 255));
    }

    /// The keyboard read every way the old code could, against the old code.
    #[test]
    fn the_keyboards_default_is_the_old_mapping() {
        // The old `Keyboard::add` over an empty pad: buttons, directions with half reach on
        // the modifier, both directions giving neither, L and R's travel full with their button.
        fn old(held: &[&str]) -> PadStatus {
            let down = |k: &str| held.contains(&k);
            let mut pad = PadStatus::default();
            for (k, bit) in [
                ("KeyX", A),
                ("KeyZ", bindings::B),
                ("KeyC", bindings::X),
                ("KeyS", bindings::Y),
                ("KeyD", bindings::Z),
                ("KeyQ", L),
                ("KeyW", bindings::R),
                ("Enter", bindings::START),
                ("KeyF", bindings::LEFT),
                ("KeyH", bindings::RIGHT),
                ("KeyG", bindings::DOWN),
                ("KeyT", bindings::UP),
            ] {
                if down(k) {
                    pad.button |= bit;
                }
            }
            let reach: i8 = if down("ShiftLeft") { 64 } else { 127 };
            let dir = |n: &str, p: &str| match (down(n), down(p)) {
                (true, false) => -reach,
                (false, true) => reach,
                _ => 0,
            };
            pad.stick_x = dir("ArrowLeft", "ArrowRight");
            pad.stick_y = dir("ArrowDown", "ArrowUp");
            pad.substick_x = dir("KeyJ", "KeyL");
            pad.substick_y = dir("KeyK", "KeyI");
            if pad.button & L != 0 {
                pad.trigger_left = 255;
            }
            if pad.button & bindings::R != 0 {
                pad.trigger_right = 255;
            }
            pad
        }
        let keys = [
            "ArrowLeft",
            "ArrowRight",
            "ArrowUp",
            "ArrowDown",
            "KeyJ",
            "KeyL",
            "KeyI",
            "KeyK",
            "KeyX",
            "KeyZ",
            "KeyC",
            "KeyS",
            "KeyD",
            "KeyQ",
            "KeyW",
            "Enter",
            "KeyT",
            "KeyG",
            "KeyF",
            "KeyH",
            "ShiftLeft",
            "Space",
        ];
        let b = Bindings::keyboard();
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        for _ in 0..20000 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let held: Vec<&str> = (keys.iter())
                .enumerate()
                .filter(|(i, _)| seed >> i & 1 == 1 && (seed >> (i + 30)) & 1 == 1)
                .map(|(_, k)| *k)
                .collect();
            let mut k = Keyboard::default();
            for h in &held {
                k.set(h, true);
            }
            assert_eq!(b.pad(&k), old(&held), "{held:?}");
        }
    }

    /// Devices on one port: the keyboard joins a gamepad as it did, its directions over the
    /// gamepad's stick and its buttons added.
    #[test]
    fn devices_on_one_port_combine() {
        let pad = PadStatus {
            button: A,
            stick_x: 40,
            stick_y: -20,
            trigger_left: 100,
            ..PadStatus::default()
        };
        let keys = PadStatus {
            button: bindings::B,
            stick_x: -127,
            trigger_left: 0,
            ..PadStatus::default()
        };
        let mut into = PadStatus::default();
        combine(&mut into, false, pad);
        assert_eq!(into, pad);
        combine(&mut into, true, keys);
        assert_eq!(
            (into.button, into.stick_x, into.stick_y, into.trigger_left),
            (A | bindings::B, -127, -20, 100)
        );
    }

    /// The keyboard through the box layout: its default keys press the box's buttons, Mod X's
    /// coordinates come out as HayBox's, a tap counts for one read, and left then right held
    /// resolve as the Melee mode's SOCD does (and the ledgedash override gives a full right).
    #[test]
    fn the_keyboards_box_layout() {
        use melee_phob::haybox::Melee20Button;
        let keys = boxes::BoxKeys::default();
        let mut mode = Melee20Button::default();
        let mut k = Keyboard::default();
        let mut read = |k: &mut Keyboard| {
            let p = boxes::haybox_status(&mode.update(keys.inputs(|key| k.down(key))));
            k.tapped.clear();
            p
        };
        // F (right) and V (Mod X): 6625, 53 units.
        k.set("KeyF", true);
        k.set("KeyV", true);
        assert_eq!((read(&mut k).stick_x, read(&mut k).stick_y), (53, 0));
        // D (down) too: Mod X's up B angle down-right, 7375 3125.
        k.set("KeyD", true);
        let p = read(&mut k);
        assert_eq!((p.stick_x, p.stick_y), (59, -25));
        for key in ["KeyF", "KeyV", "KeyD"] {
            k.set(key, false);
        }
        // Space tapped and released before the read: A for one read.
        k.set("Space", true);
        k.set("Space", false);
        assert_eq!(read(&mut k).button & A, A);
        assert_eq!(read(&mut k).button & A, 0);
        // S (left), then F (right) with it: right, at 1.0 by the ledgedash override.
        k.set("KeyS", true);
        assert_eq!(read(&mut k).stick_x, -80);
        k.set("KeyF", true);
        assert_eq!(read(&mut k).stick_x, 80);
        // Right released: neutral, left not reactivated.
        k.set("KeyF", false);
        assert_eq!(read(&mut k).stick_x, 0);
        // A (L) and O (light shield): L's click with 140, and 49 on R.
        k.set("KeyA", true);
        k.set("KeyO", true);
        let p = read(&mut k);
        assert_eq!(
            (p.button & L, p.trigger_left, p.trigger_right),
            (L, 140, 49)
        );
    }

    /// Inputs with no gamepad library and no adapter: the keyboard alone.
    fn keyboard_only() -> Inputs {
        Inputs {
            keyboard: Keyboard::default(),
            gilrs: None,
            raw_hid: None,
            adapter: None,
            ages: InputAges::default(),
            config: Config::default(),
            ports: Ports::default(),
            pads: Vec::new(),
            seen_pads: Vec::new(),
            taps: Vec::new(),
            ui_taps: Vec::new(),
            playing: Vec::new(),
            names: Vec::new(),
            defaults: [
                Bindings::gamecube(),
                Bindings::gamepad(),
                Bindings::keyboard(),
            ],
            box_modes: Vec::new(),
            connected_scratch: Vec::new(),
            connected_raw_scratch: Vec::new(),
            raw_snapshot_scratch: Vec::new(),
            raw_claimed_scratch: Vec::new(),
            gilrs_vid_pids_scratch: Vec::new(),
            gilrs_entries_scratch: Vec::new(),
            suppressed_gilrs_scratch: Vec::new(),
            present_scratch: Vec::new(),
            ports_scratch: Vec::new(),
            decided_scratch: Vec::new(),
            pad_taps_scratch: Vec::new(),
            started: Instant::now(),
        }
    }

    /// The keyboard on the box layout through `Inputs::read`: the layout's keys reach it (one
    /// the standard bindings don't use too), its SOCD memory carries from one read to the
    /// next, and a changed layout starts afresh while the same one keeps its memory.
    #[test]
    fn inputs_read_the_box_layout() {
        let mut inputs = keyboard_only();
        let mut config = Config::default();
        config.set_box_layout(&DeviceId::Keyboard, Some(boxes::BoxKeys::default()));
        inputs.set_config(config.clone());
        // Semicolon is up only in the box layout.
        inputs.key("Semicolon", true);
        assert_eq!(inputs.read()[0].stick_y, 80);
        inputs.key("Semicolon", false);
        // Left, then right with it: right; right released: neutral, a read at a time.
        inputs.key("KeyS", true);
        assert_eq!(inputs.read()[0].stick_x, -80);
        inputs.key("KeyF", true);
        assert_eq!(inputs.read()[0].stick_x, 80);
        inputs.key("KeyF", false);
        assert_eq!(inputs.read()[0].stick_x, 0);
        // The same layout again keeps the memory: still neutral.
        inputs.set_config(config.clone());
        assert_eq!(inputs.read()[0].stick_x, 0);
        // A changed layout starts afresh: left held reads as left.
        let mut keys = boxes::BoxKeys::default();
        keys.set(melee_phob::haybox::Button::Mb2, Some("Digit6".into()));
        config.set_box_layout(&DeviceId::Keyboard, Some(keys));
        inputs.set_config(config.clone());
        assert_eq!(inputs.read()[0].stick_x, -80);
        // Back to the standard layout: the arrows, and Semicolon no longer taken.
        inputs.key("KeyS", false);
        config.set_box_layout(&DeviceId::Keyboard, None);
        inputs.set_config(config);
        inputs.key("Semicolon", true);
        inputs.key("ArrowLeft", true);
        let p = inputs.read()[0];
        assert_eq!((p.stick_x, p.stick_y), (-127, 0));
    }

    /// The box layout's Melee options reach the keyboard's reads: the crouch-walk option
    /// select's down-forward, the ledgedash override off, a custom air dodge, the SOCD
    /// resolution; and changed options start the Melee mode afresh.
    #[test]
    fn inputs_read_the_box_layouts_options() {
        use melee_phob::haybox::SocdType;
        let mut inputs = keyboard_only();
        let mut config = Config::default();
        config.set_box_layout(&DeviceId::Keyboard, Some(boxes::BoxKeys::default()));
        inputs.set_config(config.clone());
        // F (right) and D (down): 7000 7000 by default.
        inputs.key("KeyF", true);
        inputs.key("KeyD", true);
        let p = inputs.read()[0];
        assert_eq!((p.stick_x, p.stick_y), (56, -56));
        let mut o = boxes::BoxOptions::default();
        o.melee.crouch_walk_os = true;
        config.set_box_options(&DeviceId::Keyboard, o);
        inputs.set_config(config.clone());
        let p = inputs.read()[0];
        assert_eq!((p.stick_x, p.stick_y), (56, -55), "7000 6875");
        // V (Mod X) and A (L): the air dodge, B0XX's 6375 3750, then the custom one.
        inputs.key("KeyV", true);
        inputs.key("KeyA", true);
        let p = inputs.read()[0];
        assert_eq!((p.stick_x, p.stick_y), (51, -30));
        o.melee.custom_airdodge = Some((60, 20));
        config.set_box_options(&DeviceId::Keyboard, o);
        inputs.set_config(config.clone());
        let p = inputs.read()[0];
        assert_eq!((p.stick_x, p.stick_y), (60, -20));
        for k in ["KeyF", "KeyD", "KeyV", "KeyA"] {
            inputs.key(k, false);
        }
        inputs.read();
        // S (left), then F (right) with V (Mod X): the override gives 1.0; off, Mod X's 53.
        let ledgedash = |inputs: &mut Inputs| {
            inputs.key("KeyV", true);
            inputs.key("KeyS", true);
            inputs.read();
            inputs.key("KeyF", true);
            let x = inputs.read()[0].stick_x;
            for k in ["KeyV", "KeyS", "KeyF"] {
                inputs.key(k, false);
            }
            inputs.read();
            x
        };
        assert_eq!(ledgedash(&mut inputs), 80);
        o.melee.disable_ledgedash_socd_override = true;
        config.set_box_options(&DeviceId::Keyboard, o);
        inputs.set_config(config.clone());
        assert_eq!(ledgedash(&mut inputs), 53);
        // Neutral: left and right give neither.
        o.socd = SocdType::Neutral;
        config.set_box_options(&DeviceId::Keyboard, o);
        inputs.set_config(config.clone());
        assert_eq!(ledgedash(&mut inputs), 0);
        // The mode's SOCD memory starts afresh with changed options: right held over left
        // reads as right (second input priority), the same options again keep the memory.
        o.socd = SocdType::SecondInputPriorityNoReactivation;
        config.set_box_options(&DeviceId::Keyboard, o);
        inputs.set_config(config.clone());
        inputs.key("KeyS", true);
        inputs.read();
        inputs.key("KeyF", true);
        assert_eq!(inputs.read()[0].stick_x, 80);
        inputs.key("KeyF", false);
        assert_eq!(inputs.read()[0].stick_x, 0, "no reactivation");
        inputs.set_config(config.clone());
        assert_eq!(
            inputs.read()[0].stick_x,
            0,
            "the same options keep the memory"
        );
        o.melee.crouch_walk_os = false;
        config.set_box_options(&DeviceId::Keyboard, o);
        inputs.set_config(config);
        assert_eq!(
            inputs.read()[0].stick_x,
            -80,
            "changed options start afresh"
        );
    }

    /// A recognized box is read as one until its box reading is turned off: then as a gamepad,
    /// through a gamepad's bindings, with gilrs's filters unless it's set to "No deadzone,
    /// exact"; any other gamepad is never read as a box.
    #[test]
    fn the_box_reading_switch_decides_how_a_box_reads() {
        let model = boxes::model(0x0738, 0x4726).unwrap();
        let d = DeviceId::Box {
            vendor: 0x0738,
            product: 0x4726,
            nth: 0,
        };
        let pad = DeviceId::Gamepad {
            uuid: [7; 16],
            nth: 0,
        };
        let mut config = Config::default();
        assert_eq!(
            how(&config, &d, Some(model)),
            How::Box(boxes::Report::HayBoxXInput)
        );
        assert_eq!(how(&config, &pad, None), How::Pad { exact: false });
        config.set_box_reading(&d, false);
        assert_eq!(how(&config, &d, Some(model)), How::Pad { exact: false });
        config.set_exact(&d, true);
        assert_eq!(how(&config, &d, Some(model)), How::Pad { exact: true });
        config.set_box_reading(&d, true);
        assert_eq!(
            how(&config, &d, Some(model)),
            How::Box(boxes::Report::HayBoxXInput)
        );
        // The bindings it reads through, by `Inputs::bindings`.
        let mut inputs = keyboard_only();
        assert_eq!(*inputs.bindings(&d), Bindings::gamecube());
        config.set_box_reading(&d, false);
        inputs.set_config(config.clone());
        assert_eq!(*inputs.bindings(&d), Bindings::gamepad());
        assert_eq!(config.bindings(&d), Bindings::gamepad());
    }

    #[test]
    fn unknown_platform_falls_back_from_haybox_dinput_to_gamepad() {
        let dinput_model = boxes::model(0x2e8a, 0x000a).unwrap();
        let dinput_box = DeviceId::Box {
            vendor: 0x2e8a,
            product: 0x000a,
            nth: 0,
        };
        let xinput_model = boxes::model(0x0738, 0x4726).unwrap();
        let xinput_box = DeviceId::Box {
            vendor: 0x0738,
            product: 0x4726,
            nth: 0,
        };
        let config = Config::default();
        for p in [
            boxes::Platform::Wgi,
            boxes::Platform::Evdev,
            boxes::Platform::MacOs,
        ] {
            assert_eq!(
                how_on(&config, &dinput_box, Some(dinput_model), p),
                How::Box(boxes::Report::HayBoxDInput)
            );
        }
        assert_eq!(
            how_on(
                &config,
                &dinput_box,
                Some(dinput_model),
                boxes::Platform::Other
            ),
            How::Pad { exact: false }
        );
        // XInput uses gilrs's named axes and buttons, so it still reads as a box on Other.
        assert_eq!(
            how_on(
                &config,
                &xinput_box,
                Some(xinput_model),
                boxes::Platform::Other
            ),
            How::Box(boxes::Report::HayBoxXInput)
        );
    }

    /// Rumble follows the port: a controller in the adapter's second port playing port 4
    /// rumbles when port 4 does.
    #[test]
    fn rumble_follows_the_port() {
        let playing = [
            (DeviceId::Adapter(1), Some(3)),
            (DeviceId::Adapter(0), Some(0)),
            (DeviceId::Adapter(2), None),
            (DeviceId::Keyboard, Some(1)),
        ];
        assert_eq!(
            motors(&playing, [true, true, false, true]),
            [true, true, false, false]
        );
        assert_eq!(
            motors(&playing, [false, false, true, false]),
            [false, false, false, false]
        );
        // With every controller on its own port, the motors are the ports'.
        let own: Vec<_> = (0..4).map(|n| (DeviceId::Adapter(n), Some(n))).collect();
        assert_eq!(
            motors(&own, [true, false, true, false]),
            [true, false, true, false]
        );
    }

    #[test]
    fn look_clears_and_does_not_accumulate_game_taps() {
        let mut inputs = keyboard_only();
        // Simulate stale gameplay taps buffered before entering the Controllers tab.
        inputs.taps.push((0, gilrs::Button::South));
        inputs.ui_taps.push((0, gilrs::Button::East));
        let _ = inputs.look(&Config::default());
        assert!(inputs.taps.is_empty(), "look() must clear gameplay taps");
        assert!(
            inputs.ui_taps.is_empty(),
            "look() must clear prior frame ui_taps instead of accumulating"
        );
    }

    /// Releasing the keyboard on focus loss must reset keyboard box-mode SOCD memory so a
    /// direction repressed before the next read does not stay suppressed under No-Reactivation.
    #[test]
    fn release_keyboard_resets_box_mode_socd_lock() {
        let mut inputs = keyboard_only();
        let mut cfg = Config::default();
        let layout = boxes::BoxKeys::default();
        let left = layout
            .get(melee_phob::haybox::Button::Lf3)
            .expect("left key")
            .to_owned();
        let right = layout
            .get(melee_phob::haybox::Button::Lf1)
            .expect("right key")
            .to_owned();
        cfg.set_box_layout(&DeviceId::Keyboard, Some(layout));
        cfg.set_box_options(&DeviceId::Keyboard, boxes::BoxOptions::default());
        inputs.set_config(cfg);

        // Hold Left, then Right over Left (locks Left under No-Reactivation), then release Right.
        inputs.key(&left, true);
        let p1 = inputs.read()[0];
        assert!(p1.stick_x < 0, "expected left stick, got {}", p1.stick_x);

        inputs.key(&right, true);
        let p2 = inputs.read()[0];
        assert!(p2.stick_x > 0, "expected right stick, got {}", p2.stick_x);

        inputs.key(&right, false);
        let p3 = inputs.read()[0];
        assert_eq!(p3.stick_x, 0, "left should remain suppressed while locked");

        // Focus loss followed by a fresh Left press before the next input read must report Left.
        inputs.release_keyboard();
        inputs.key(&left, true);
        let p4 = inputs.read()[0];
        assert!(
            p4.stick_x < 0,
            "fresh left press after release_keyboard must not inherit pre-blur SOCD lock (got {})",
            p4.stick_x
        );
    }

    /// When four pads are auto-assigned and one is unplugged while a new pad takes its port in
    /// `Inputs::look`, the preview must enumerate `away()` from the same mutated preview map so
    /// the unplugged pad is not also listed as owning that port.
    #[test]
    fn look_preview_does_not_duplicate_lent_port_for_absent_pad() {
        let mut inputs = keyboard_only();
        let d0 = DeviceId::Adapter(0);
        let d1 = DeviceId::Adapter(1);
        let d2 = DeviceId::Adapter(2);
        let d3 = DeviceId::Adapter(3);
        let cfg = Config::default();
        // Auto-assign all four physical ports: Adapter(0..=3) -> P1..=P4.
        let initial = inputs
            .ports
            .assign(&[d0.clone(), d1.clone(), d2.clone(), d3.clone()], &cfg);
        assert_eq!(initial, vec![Some(0), Some(1), Some(2), Some(3)]);

        // Unplug Adapter(0) and connect a new Gamepad as a 5th device (takes P1 in preview).
        let pad5 = DeviceId::Gamepad {
            uuid: [5; 16],
            nth: 0,
        };
        let present = vec![d1, d2, d3, pad5.clone()];
        let info = inputs.preview_devices(&present, &cfg);
        let p1_holders: Vec<_> = info.iter().filter(|d| d.port == Some(0)).collect();
        assert_eq!(
            p1_holders.len(),
            1,
            "preview_devices reported duplicate P1 holders: {p1_holders:?}"
        );
        assert_eq!(p1_holders[0].id, pad5);
        assert!(p1_holders[0].connected);
    }

    #[test]
    fn identical_controllers_reclaim_session_ordinal_on_stable_backend_id() {
        let uuid = [0x42; 16];
        let device = |nth| DeviceId::Gamepad { uuid, nth };
        let mut seen: Vec<(usize, DeviceId)> = Vec::new();

        // Both identical controllers connect (backend ids 10 and 20 -> ordinals 0 and 1).
        let n0 = assign_pad_ordinal(10, &device, &[], &seen, true);
        assert_eq!(n0, 0);
        seen.push((10, device(n0)));

        // Disconnect both (`connected` is empty), then reconnect the second pad (id 20) first:
        // it must reclaim ordinal 1 instead of taking ordinal 0.
        seen.push((20, device(1)));
        let reclaimed = assign_pad_ordinal(20, &device, &[], &seen, true);
        assert_eq!(reclaimed, 1);

        // Reconnecting pad 10 still gets ordinal 0.
        assert_eq!(assign_pad_ordinal(10, &device, &[], &seen, true), 0);
    }

    #[test]
    fn newly_seen_controller_does_not_steal_unplugged_controllers_ordinal_or_port() {
        let uuid = [0x99; 16];
        let device = |nth| DeviceId::Gamepad { uuid, nth };
        let mut seen: Vec<(usize, DeviceId)> = Vec::new();
        let mut cfg = Config::default();
        let mut ports = Ports::default();

        // Connect pad A (backend id 1 -> ordinal 0) and give it an explicit port assignment (P2).
        let n_a = assign_pad_ordinal(1, &device, &[], &seen, true);
        assert_eq!(n_a, 0);
        let dev_a = device(n_a);
        seen.push((1, dev_a.clone()));
        cfg.ports.push(ports::Chosen {
            device: dev_a.clone(),
            port: Some(1),
            name: "Pad A".to_owned(),
        });
        assert_eq!(
            ports.assign(std::slice::from_ref(&dev_a), &cfg),
            vec![Some(1)]
        );

        // Unplug A and connect a newly seen same-kind pad B (backend id 2). With stable backend
        // ids, B receives ordinal 1 (not stealing A's ordinal 0 or A's explicit P2 binding),
        // while `Ports::assign` auto-assigns B a free port (P1).
        let n_b = assign_pad_ordinal(2, &device, &[], &seen, true);
        assert_eq!(n_b, 1);
        let dev_b = device(n_b);
        seen.push((2, dev_b.clone()));
        assert_eq!(
            ports.assign(std::slice::from_ref(&dev_b), &cfg),
            vec![Some(0)]
        );

        // Reconnect A while B is still active: A reclaims ordinal 0 and its explicit P2 binding,
        // and B keeps ordinal 1 on P1.
        let n_a_again = assign_pad_ordinal(1, &device, &[], &seen, true);
        assert_eq!(n_a_again, 0);
        assert_eq!(
            ports.assign(&[dev_b.clone(), dev_a.clone()], &cfg),
            vec![Some(0), Some(1)]
        );
    }

    #[test]
    fn unstable_backend_id_reconnect_reclaims_unconnected_ordinal_and_port() {
        let uuid = [0xAB; 16];
        let device = |nth| DeviceId::Gamepad { uuid, nth };
        let mut seen: Vec<(usize, DeviceId)> = Vec::new();
        let mut cfg = Config::default();
        let mut ports = Ports::default();

        // Connect pad (macOS backend id 1 -> ordinal 0) and assign it to P2.
        let n0 = assign_pad_ordinal(1, &device, &[], &seen, false);
        assert_eq!(n0, 0);
        let dev0 = device(n0);
        seen.push((1, dev0.clone()));
        cfg.ports.push(ports::Chosen {
            device: dev0.clone(),
            port: Some(1),
            name: "Pad".to_owned(),
        });
        assert_eq!(
            ports.assign(std::slice::from_ref(&dev0), &cfg),
            vec![Some(1)]
        );

        // Unplug and reconnect on a backend that assigns a fresh GamepadId (id 2): must reclaim
        // ordinal 0 and keep its explicit P2 assignment rather than shifting to ordinal 1.
        let n_reconnected = assign_pad_ordinal(2, &device, &[], &seen, false);
        assert_eq!(n_reconnected, 0);
        assert_eq!(
            ports.assign(std::slice::from_ref(&device(n_reconnected)), &cfg),
            vec![Some(1)]
        );
    }

    #[test]
    fn raw_hid_dualsense_reads_rebinds_exact_mode_and_hotplug_recovery() {
        let mut inputs = keyboard_only();
        let key_ds = raw_hid::device_key_from_path(r"\\?\HID#VID_054C&PID_0CE6#portA");
        let key_ds4 = raw_hid::device_key_from_path(r"\\?\HID#VID_054C&PID_09CC#portB");
        let dev_ds = DeviceId::Gamepad {
            uuid: raw_hid::device_uuid(raw_hid::VID_SONY, raw_hid::PID_DUALSENSE),
            nth: 0,
        };
        let dev_ds4 = DeviceId::Gamepad {
            uuid: raw_hid::device_uuid(raw_hid::VID_SONY, raw_hid::PID_DS4_V2),
            nth: 0,
        };

        // Inject a DualSense USB report with slight stick deflection (0.05 -> inside default 0.1
        // deadzone), Cross pressed (A), and a latched Start tap.
        let mut state = raw_hid::RawGamepadState::default();
        state.set_axis(gilrs::Axis::LeftStickX, 0.05);
        state.set_button(gilrs::Button::South, true);
        state.set_trigger(gilrs::Button::LeftTrigger2, 1.0);
        let filtered_axes = *raw_hid::GilrsAxisFilter::from_state(&state).axes();
        let start_tap = 1u32 << raw_hid::button_index(gilrs::Button::Start).unwrap();

        // An unverified Raw HID device (`has_report == false`) must not be exposed yet.
        inputs.raw_snapshot_scratch.push(raw_hid::DeviceSnapshot {
            key: key_ds,
            vendor_id: raw_hid::VID_SONY,
            product_id: raw_hid::PID_DUALSENSE,
            state,
            filtered_axes,
            taps: start_tap,
            last_report: None,
            has_report: false,
        });
        let unverified = inputs.read();
        assert_eq!(unverified[0].button, 0);
        inputs.raw_snapshot_scratch.clear();

        // Once Raw HID decodes a valid report (`has_report == true`), it is claimed and read.
        inputs.raw_snapshot_scratch.push(raw_hid::DeviceSnapshot {
            key: key_ds,
            vendor_id: raw_hid::VID_SONY,
            product_id: raw_hid::PID_DUALSENSE,
            state,
            filtered_axes,
            taps: start_tap,
            last_report: Some(Instant::now()),
            has_report: true,
        });

        let pads = inputs.read();
        assert_eq!(pads[0].button & A, A);
        assert_eq!(pads[0].button & bindings::START, bindings::START);
        assert_eq!(pads[0].button & L, L);
        assert_eq!(pads[0].trigger_left, 255);
        assert_eq!(
            pads[0].stick_x, 0,
            "0.05 stick must be zeroed by default deadzone"
        );
        assert!(inputs.ages.gamepad.is_some());

        // Enable "No deadzone, exact" and rebind East -> A: exact mode passes 0.05 through.
        let mut cfg = Config::default();
        cfg.set_exact(&dev_ds, true);
        let mut rebind = Bindings::gamepad();
        rebind.set(Target::A, Some(Source::Button(gilrs::Button::East)));
        cfg.set_bindings(&dev_ds, rebind);
        inputs.set_config(cfg.clone());

        let pads_exact = inputs.read();
        assert_eq!(pads_exact[0].button & A, 0, "South no longer bound to A");
        assert!(
            pads_exact[0].stick_x > 0,
            "exact mode must bypass 0.1 deadzone (got {})",
            pads_exact[0].stick_x
        );

        // `active_with_config` reports pressed buttons, latched taps, and deflected axes >= 0.6.
        inputs.raw_snapshot_scratch[0]
            .state
            .set_axis(gilrs::Axis::RightStickY, -0.8);
        let active = inputs.active_with_config(&dev_ds, &cfg);
        assert!(active.contains(&Source::Button(gilrs::Button::South)));
        assert!(active.contains(&Source::Button(gilrs::Button::Start)));
        assert!(active.contains(&Source::Axis(gilrs::Axis::RightStickY, false)));

        // Plug in a second distinct controller (DS4 -> P2) alongside the DualSense (P1).
        inputs.raw_snapshot_scratch.push(raw_hid::DeviceSnapshot {
            key: key_ds4,
            vendor_id: raw_hid::VID_SONY,
            product_id: raw_hid::PID_DS4_V2,
            state: raw_hid::RawGamepadState::default(),
            filtered_axes: [0.0; bindings::AXES.len()],
            taps: 0,
            last_report: None,
            has_report: true,
        });
        let info = inputs.look(&cfg);
        assert!(info.iter().any(|d| d.id == dev_ds && d.port == Some(0)));
        assert!(info.iter().any(|d| d.id == dev_ds4 && d.port == Some(1)));

        // Unplug both, then replug only the DS4: it keeps P2 while DualSense stays away on P1.
        inputs.raw_snapshot_scratch.clear();
        inputs.read();
        inputs.raw_snapshot_scratch.push(raw_hid::DeviceSnapshot {
            key: key_ds4,
            vendor_id: raw_hid::VID_SONY,
            product_id: raw_hid::PID_DS4_V2,
            state: raw_hid::RawGamepadState::default(),
            filtered_axes: [0.0; bindings::AXES.len()],
            taps: 0,
            last_report: None,
            has_report: true,
        });
        let info_after = inputs.look(&cfg);
        assert!(
            info_after
                .iter()
                .any(|d| d.id == dev_ds4 && d.connected && d.port == Some(1))
        );
        assert!(
            info_after
                .iter()
                .any(|d| d.id == dev_ds && !d.connected && d.port == Some(0))
        );
    }

    #[test]
    fn two_identical_pads_stay_on_gilrs_instead_of_raw_hid() {
        let uuid = raw_hid::device_uuid(raw_hid::VID_SONY, raw_hid::PID_DUALSENSE);
        let dev0 = DeviceId::Gamepad { uuid, nth: 0 };
        let dev1 = DeviceId::Gamepad { uuid, nth: 1 };
        let key_a = raw_hid::device_key_from_path(r"\\?\HID#VID_054C&PID_0CE6#portA");
        let key_b = raw_hid::device_key_from_path(r"\\?\HID#VID_054C&PID_0CE6#portB");

        let mut pads: Vec<Pad<usize>> = Vec::new();
        let mut seen_pads = Vec::new();
        let mut connected = Vec::new();
        let mut connected_raw = Vec::new();
        let mut suppressed = Vec::new();
        let mut gilrs_vid_pids = Vec::new();
        let mut raw_claimed = Vec::new();
        let mut taps = Vec::new();
        let mut ui_taps = Vec::new();

        let gilrs_two = [
            GilrsDescriptor {
                id: 10,
                raw_id: 10,
                vendor_id: Some(raw_hid::VID_SONY),
                product_id: Some(raw_hid::PID_DUALSENSE),
                uuid,
            },
            GilrsDescriptor {
                id: 20,
                raw_id: 20,
                vendor_id: Some(raw_hid::VID_SONY),
                product_id: Some(raw_hid::PID_DUALSENSE),
                uuid,
            },
        ];
        let mk_snap = |key| raw_hid::DeviceSnapshot {
            key,
            vendor_id: raw_hid::VID_SONY,
            product_id: raw_hid::PID_DUALSENSE,
            state: raw_hid::RawGamepadState::default(),
            filtered_axes: [0.0; bindings::AXES.len()],
            taps: 0,
            last_report: Some(Instant::now()),
            has_report: true,
        };
        let raw_two = [mk_snap(key_a), mk_snap(key_b)];

        let mut state = ReconcileState {
            pads: &mut pads,
            seen_pads: &mut seen_pads,
            connected: &mut connected,
            connected_raw: &mut connected_raw,
            suppressed: &mut suppressed,
            gilrs_vid_pids: &mut gilrs_vid_pids,
            raw_claimed: &mut raw_claimed,
            taps: &mut taps,
            ui_taps: &mut ui_taps,
        };
        reconcile_pads(
            &mut state,
            &gilrs_two,
            &raw_two,
            |_| "DualSense Wireless Controller".to_owned(),
            |_| None,
            true,
        );

        assert!(raw_claimed.is_empty());
        assert!(suppressed.is_empty());
        assert!(connected_raw.is_empty());
        assert_eq!(pads.len(), 2);
        assert_eq!(pads[0].backend, PadBackend::Gilrs(10));
        assert_eq!(pads[0].device, dev0);
        assert_eq!(pads[1].backend, PadBackend::Gilrs(20));
        assert_eq!(pads[1].device, dev1);
    }

    #[test]
    fn raw_hid_single_pad_handoff_preserves_device_id_and_gilrs_standby_state() {
        let uuid = raw_hid::device_uuid(raw_hid::VID_SONY, raw_hid::PID_DUALSENSE);
        let dev0 = DeviceId::Gamepad { uuid, nth: 0 };
        let dev1 = DeviceId::Gamepad { uuid, nth: 1 };
        let key_a = raw_hid::device_key_from_path(r"\\?\HID#VID_054C&PID_0CE6#portA");

        let mut pads: Vec<Pad<usize>> = Vec::new();
        let mut seen_pads = Vec::new();
        let mut connected = Vec::new();
        let mut connected_raw = Vec::new();
        let mut suppressed = Vec::new();
        let mut gilrs_vid_pids = Vec::new();
        let mut raw_claimed = Vec::new();
        let mut taps = Vec::new();
        let mut ui_taps = Vec::new();

        let gilrs_one = [GilrsDescriptor {
            id: 10,
            raw_id: 10,
            vendor_id: Some(raw_hid::VID_SONY),
            product_id: Some(raw_hid::PID_DUALSENSE),
            uuid,
        }];
        let raw_unverified = [raw_hid::DeviceSnapshot {
            key: key_a,
            vendor_id: raw_hid::VID_SONY,
            product_id: raw_hid::PID_DUALSENSE,
            state: raw_hid::RawGamepadState::default(),
            filtered_axes: [0.0; bindings::AXES.len()],
            taps: 0,
            last_report: None,
            has_report: false,
        }];
        let raw_verified = [raw_hid::DeviceSnapshot {
            has_report: true,
            last_report: Some(Instant::now()),
            ..raw_unverified[0]
        }];
        let ds_name = |_| "DualSense Wireless Controller".to_owned();

        // 1. Starts on gilrs (`nth == 0`).
        {
            let mut state = ReconcileState {
                pads: &mut pads,
                seen_pads: &mut seen_pads,
                connected: &mut connected,
                connected_raw: &mut connected_raw,
                suppressed: &mut suppressed,
                gilrs_vid_pids: &mut gilrs_vid_pids,
                raw_claimed: &mut raw_claimed,
                taps: &mut taps,
                ui_taps: &mut ui_taps,
            };
            reconcile_pads(
                &mut state,
                &gilrs_one,
                &raw_unverified,
                ds_name,
                |_| None,
                true,
            );
        }
        assert_eq!(pads.len(), 1);
        assert_eq!(pads[0].backend, PadBackend::Gilrs(10));
        assert_eq!(pads[0].device, dev0);
        assert!(suppressed.is_empty());

        // 2. Transitions gilrs -> Raw HID: preserves `dev0` (`nth == 0`) and marks gilrs(10) suppressed.
        {
            let mut state = ReconcileState {
                pads: &mut pads,
                seen_pads: &mut seen_pads,
                connected: &mut connected,
                connected_raw: &mut connected_raw,
                suppressed: &mut suppressed,
                gilrs_vid_pids: &mut gilrs_vid_pids,
                raw_claimed: &mut raw_claimed,
                taps: &mut taps,
                ui_taps: &mut ui_taps,
            };
            reconcile_pads(
                &mut state,
                &gilrs_one,
                &raw_verified,
                ds_name,
                |_| None,
                true,
            );
        }
        assert_eq!(pads.len(), 1);
        assert_eq!(pads[0].backend, PadBackend::RawHid(key_a));
        assert_eq!(pads[0].device, dev0);
        assert_eq!(suppressed, vec![10]);

        // 3. While Raw HID owns the pad, gilrs events STILL update standby state via `route_gilrs_event`
        // without emitting duplicate taps or gamepad age.
        let mut standby_south_pressed = false;
        let mut newest: Option<SystemTime> = None;
        let mut tap_state = TapState {
            taps: &mut taps,
            ui_taps: &mut ui_taps,
            newest: &mut newest,
        };
        route_gilrs_event(
            GilrsEventAction::ButtonPressed(gilrs::Button::South),
            10,
            SystemTime::now(),
            suppressed.contains(&10),
            false,
            &mut tap_state,
            || standby_south_pressed = true,
            || panic!("ButtonPressed must not trigger disconnect"),
        );
        assert!(
            standby_south_pressed,
            "suppressed gilrs pad must still update its standby state via g.update"
        );
        assert!(taps.is_empty(), "suppressed gilrs pad must not emit taps");
        assert!(newest.is_none(), "suppressed gilrs pad must not update age");

        // 4. Transitions Raw HID -> gilrs (Raw HID drops out): must preserve `dev0` (`nth == 0`),
        // NOT bump to `nth == 1`, and standby state remains current (`standby_south_pressed == true`).
        {
            let mut state = ReconcileState {
                pads: &mut pads,
                seen_pads: &mut seen_pads,
                connected: &mut connected,
                connected_raw: &mut connected_raw,
                suppressed: &mut suppressed,
                gilrs_vid_pids: &mut gilrs_vid_pids,
                raw_claimed: &mut raw_claimed,
                taps: &mut taps,
                ui_taps: &mut ui_taps,
            };
            reconcile_pads(&mut state, &gilrs_one, &[], ds_name, |_| None, true);
        }
        assert_eq!(pads.len(), 1);
        assert_eq!(pads[0].backend, PadBackend::Gilrs(10));
        assert_eq!(
            pads[0].device, dev0,
            "Raw HID -> gilrs handoff must preserve nth == 0 instead of bumping to 1"
        );
        assert!(suppressed.is_empty());
        assert!(standby_south_pressed);

        // 5. Re-claim on Raw HID, then plug in a 2nd identical DualSense: Raw HID hands back
        // pad 10 with `dev0` (`nth == 0`) while new pad 20 gets `dev1` (`nth == 1`).
        {
            let mut state = ReconcileState {
                pads: &mut pads,
                seen_pads: &mut seen_pads,
                connected: &mut connected,
                connected_raw: &mut connected_raw,
                suppressed: &mut suppressed,
                gilrs_vid_pids: &mut gilrs_vid_pids,
                raw_claimed: &mut raw_claimed,
                taps: &mut taps,
                ui_taps: &mut ui_taps,
            };
            reconcile_pads(
                &mut state,
                &gilrs_one,
                &raw_verified,
                ds_name,
                |_| None,
                true,
            );
            assert_eq!(state.pads[0].backend, PadBackend::RawHid(key_a));
            assert_eq!(state.pads[0].device, dev0);

            let gilrs_two = [
                gilrs_one[0],
                GilrsDescriptor {
                    id: 20,
                    raw_id: 20,
                    vendor_id: Some(raw_hid::VID_SONY),
                    product_id: Some(raw_hid::PID_DUALSENSE),
                    uuid,
                },
            ];
            reconcile_pads(
                &mut state,
                &gilrs_two,
                &raw_verified,
                ds_name,
                |_| None,
                true,
            );
        }
        assert_eq!(pads.len(), 2);
        assert_eq!(pads[0].backend, PadBackend::Gilrs(10));
        assert_eq!(pads[0].device, dev0);
        assert_eq!(pads[1].backend, PadBackend::Gilrs(20));
        assert_eq!(pads[1].device, dev1);
    }

    /// Reproduces A-F6: when pad A (id 10, P1) and pad B (id 20, P2) share a UUID, A disconnects,
    /// B takes Raw HID, and A reconnects ahead of B in `gilrs_entries`, handback must preserve
    /// each `gilrs::GamepadId` instance's own `DeviceId` so A stays P1 (`nth == 0`) and B stays P2
    /// (`nth == 1`).
    #[test]
    fn reconnecting_lower_id_identical_pad_preserves_each_players_device_id() {
        let uuid = raw_hid::device_uuid(raw_hid::VID_SONY, raw_hid::PID_DUALSENSE);
        let dev0 = DeviceId::Gamepad { uuid, nth: 0 };
        let dev1 = DeviceId::Gamepad { uuid, nth: 1 };
        let key_a = raw_hid::device_key_from_path(r"\\?\HID#VID_054C&PID_0CE6#portA");
        let key_b = raw_hid::device_key_from_path(r"\\?\HID#VID_054C&PID_0CE6#portB");

        let mut pads: Vec<Pad<usize>> = Vec::new();
        let mut seen_pads = Vec::new();
        let mut connected = Vec::new();
        let mut connected_raw = Vec::new();
        let mut suppressed = Vec::new();
        let mut gilrs_vid_pids = Vec::new();
        let mut raw_claimed = Vec::new();
        let mut taps = Vec::new();
        let mut ui_taps = Vec::new();

        let pad_a = GilrsDescriptor {
            id: 10,
            raw_id: 10,
            vendor_id: Some(raw_hid::VID_SONY),
            product_id: Some(raw_hid::PID_DUALSENSE),
            uuid,
        };
        let pad_b = GilrsDescriptor {
            id: 20,
            raw_id: 20,
            vendor_id: Some(raw_hid::VID_SONY),
            product_id: Some(raw_hid::PID_DUALSENSE),
            uuid,
        };
        let mk_snap = |key| raw_hid::DeviceSnapshot {
            key,
            vendor_id: raw_hid::VID_SONY,
            product_id: raw_hid::PID_DUALSENSE,
            state: raw_hid::RawGamepadState::default(),
            filtered_axes: [0.0; bindings::AXES.len()],
            taps: 0,
            last_report: Some(Instant::now()),
            has_report: true,
        };
        let ds_name = |_| "DualSense Wireless Controller".to_owned();
        let cfg = Config::default();
        let mut ports = Ports::default();

        // 1. Both A (id 10 -> P1 / nth 0) and B (id 20 -> P2 / nth 1) start on gilrs.
        {
            let mut state = ReconcileState {
                pads: &mut pads,
                seen_pads: &mut seen_pads,
                connected: &mut connected,
                connected_raw: &mut connected_raw,
                suppressed: &mut suppressed,
                gilrs_vid_pids: &mut gilrs_vid_pids,
                raw_claimed: &mut raw_claimed,
                taps: &mut taps,
                ui_taps: &mut ui_taps,
            };
            reconcile_pads(
                &mut state,
                &[pad_a, pad_b],
                &[mk_snap(key_a), mk_snap(key_b)],
                ds_name,
                |_| None,
                true,
            );
        }
        assert_eq!(pads.len(), 2);
        assert_eq!(pads[0].backend, PadBackend::Gilrs(10));
        assert_eq!(pads[0].device, dev0);
        assert_eq!(pads[1].backend, PadBackend::Gilrs(20));
        assert_eq!(pads[1].device, dev1);
        let present: Vec<DeviceId> = pads.iter().map(|p| p.device.clone()).collect();
        assert_eq!(ports.assign(&present, &cfg), vec![Some(0), Some(1)]);

        // 2. Pad A disconnects; Pad B (id 20) is now the sole DualSense and takes Raw HID while
        // keeping its P2 identity (`dev1`, `nth == 1`).
        {
            let mut state = ReconcileState {
                pads: &mut pads,
                seen_pads: &mut seen_pads,
                connected: &mut connected,
                connected_raw: &mut connected_raw,
                suppressed: &mut suppressed,
                gilrs_vid_pids: &mut gilrs_vid_pids,
                raw_claimed: &mut raw_claimed,
                taps: &mut taps,
                ui_taps: &mut ui_taps,
            };
            reconcile_pads(
                &mut state,
                &[pad_b],
                &[mk_snap(key_b)],
                ds_name,
                |_| None,
                true,
            );
        }
        assert_eq!(pads.len(), 1);
        assert_eq!(pads[0].backend, PadBackend::RawHid(key_b));
        assert_eq!(pads[0].device, dev1);
        assert_eq!(suppressed, vec![20]);
        assert_eq!(
            ports.assign(std::slice::from_ref(&pads[0].device), &cfg),
            vec![Some(1)]
        );

        // 3. Pad A (id 10) reconnects ahead of B (id 20) in `gilrs_entries`, triggering Raw HID
        // handback. A MUST keep P1 (`dev0`, `nth == 0`) and B MUST keep P2 (`dev1`, `nth == 1`).
        {
            let mut state = ReconcileState {
                pads: &mut pads,
                seen_pads: &mut seen_pads,
                connected: &mut connected,
                connected_raw: &mut connected_raw,
                suppressed: &mut suppressed,
                gilrs_vid_pids: &mut gilrs_vid_pids,
                raw_claimed: &mut raw_claimed,
                taps: &mut taps,
                ui_taps: &mut ui_taps,
            };
            reconcile_pads(
                &mut state,
                &[pad_a, pad_b],
                &[mk_snap(key_a), mk_snap(key_b)],
                ds_name,
                |_| None,
                true,
            );
        }
        assert_eq!(pads.len(), 2);
        assert_eq!(pads[0].backend, PadBackend::Gilrs(10));
        assert_eq!(
            pads[0].device, dev0,
            "reconnecting pad A (id 10) must keep P1 (nth == 0), not steal B's handed-back dev1"
        );
        assert_eq!(pads[1].backend, PadBackend::Gilrs(20));
        assert_eq!(
            pads[1].device, dev1,
            "pad B (id 20) must receive its own handed-back P2 (nth == 1)"
        );
        let present_after: Vec<DeviceId> = pads.iter().map(|p| p.device.clone()).collect();
        assert_eq!(ports.assign(&present_after, &cfg), vec![Some(0), Some(1)]);
    }
}
