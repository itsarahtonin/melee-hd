//! The settings panel from a controller (docs/milestone-7.md, task 4): every port's controller
//! read while the panel shows, its presses turned into the panel's moves. The D-pad or the
//! stick moves the focus (repeating while held), A activates what has it, B goes back (a
//! drop-down closes, else the panel) and Start closes the panel. [`crate::ui::Window::pad`]
//! hands them to egui as its keys.

use std::time::{Duration, Instant};

use melee_sim::input::controller::PadData;
use melee_sim::input::pad::{
    BUTTON_A, BUTTON_B, BUTTON_DOWN, BUTTON_LEFT, BUTTON_RIGHT, BUTTON_START, BUTTON_UP, PadStatus,
};

/// How often the controllers are read while the panel shows.
pub const POLL: Duration = Duration::from_millis(8);

/// A held direction moves again after this, then every [`REPEAT`].
const FIRST_REPEAT: Duration = Duration::from_millis(400);
const REPEAT: Duration = Duration::from_millis(120);

/// How far the stick must lean to move the focus, of its 127.
const STICK: i32 = 56;

/// A move in the panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Nav {
    Up,
    Down,
    Left,
    Right,
    /// A: what has the focus is pressed.
    Activate,
    /// B: a drop-down closes, else the panel.
    Back,
    /// Start: the panel closes.
    Close,
}

/// Extra axis lead required before a held analog stick direction switches to the perpendicular
/// axis, preventing 125 Hz focus jitter when a stick rests near a diagonal notch.
const STICK_HYSTERESIS: i32 = 16;

/// The direction a controller holds: the D-pad's first (`(dir, false)`), else (when `use_stick`
/// is true) the stick's along its larger axis (`(dir, true)`), applying [`STICK_HYSTERESIS`] only
/// when continuing a prior analog stick direction.
fn direction(p: &PadStatus, use_stick: bool, stick_held: Option<Nav>) -> Option<(Nav, bool)> {
    let b = p.button;
    if b & BUTTON_UP != 0 {
        return Some((Nav::Up, false));
    }
    if b & BUTTON_DOWN != 0 {
        return Some((Nav::Down, false));
    }
    if b & BUTTON_LEFT != 0 {
        return Some((Nav::Left, false));
    }
    if b & BUTTON_RIGHT != 0 {
        return Some((Nav::Right, false));
    }
    if !use_stick {
        return None;
    }
    let (x, y) = (i32::from(p.stick_x), i32::from(p.stick_y));
    let (ax, ay) = (x.abs(), y.abs());
    if ax.max(ay) < STICK {
        return None;
    }
    let dir = match stick_held {
        Some(Nav::Up | Nav::Down) if ay >= STICK && ax < ay + STICK_HYSTERESIS => {
            if y > 0 {
                Nav::Up
            } else {
                Nav::Down
            }
        }
        Some(Nav::Left | Nav::Right) if ax >= STICK && ay < ax + STICK_HYSTERESIS => {
            if x > 0 {
                Nav::Right
            } else {
                Nav::Left
            }
        }
        _ if ay >= ax => {
            if y > 0 {
                Nav::Up
            } else {
                Nav::Down
            }
        }
        _ => {
            if x > 0 {
                Nav::Right
            } else {
                Nav::Left
            }
        }
    };
    Some((dir, true))
}

/// A port's controller as last read.
#[derive(Clone, Copy, Default)]
struct Port {
    buttons: u16,
    /// The direction held and when it moves again (none: not until it's let go, as for a
    /// direction held when the panel opened).
    held: Option<(Nav, Option<Instant>)>,
    /// Previous analog stick direction (only seeded from analog reads, never D-pad presses).
    stick_held: Option<Nav>,
    /// Stick was tilted when analog navigation re-enabled; ignore all stick directions until both
    /// axes return below [`STICK`] so rolling a held stick does not emit a spurious move.
    need_neutral: bool,
    /// True after a disconnected/error poll (`p.err != 0`): the first valid reconnect poll seeds
    /// held buttons and stick state without synthesizing a fresh press.
    disconnected: bool,
}

/// The controllers' moves in the panel.
#[derive(Default)]
pub struct PadNav {
    ports: [Port; 4],
    /// The ports that moved anything since the panel opened.
    pub drove: [bool; 4],
    /// Rebind… waited for an input: the next read starts again from what's held.
    resync_next: bool,
    /// Analog stick navigation was suppressed on the last poll (e.g. while testing sticks in
    /// the PhobGCC workspace): re-enabling waits for any held stick tilt to return to neutral.
    stick_ignored: bool,
}

impl PadNav {
    /// The panel opened with the controllers at `pads`: what they hold already does nothing
    /// until it's let go.
    pub fn reset(&mut self, pads: &PadData) {
        self.drove = [false; 4];
        self.stick_ignored = false;
        self.resync(pads);
    }

    /// The controllers read again after Rebind… took their presses: what they hold does
    /// nothing until it's let go, and a port holding something counts as one that worked the
    /// panel (what it holds stays out of the game as the panel closes).
    pub fn resync(&mut self, pads: &PadData) {
        for (i, (port, p)) in self.ports.iter_mut().zip(pads).enumerate() {
            port.disconnected = p.err != 0;
            let p = present(p);
            port.buttons = p.button;
            let got = direction(&p, true, None);
            port.held = got.map(|(d, _)| (d, None));
            port.stick_held = got.and_then(|(d, from_stick)| from_stick.then_some(d));
            if p.button != 0 || port.held.is_some() {
                self.drove[i] = true;
            }
        }
    }

    /// The panel's moves now, the controllers read by `read`. While Rebind… waits for an input
    /// (`capturing`) a controller's press is its binding, not a move: nothing is read (a read
    /// would drop the gamepads' quick presses Rebind… looks for) and nothing moves; afterwards
    /// what the controllers hold does nothing until it's let go. While `ignore_stick` is true
    /// (for example on the live PhobGCC diagnostic workspace), analog stick tilts do not move
    /// menu focus, while D-pad, A, B, and Start continue to work normally.
    pub fn poll(
        &mut self,
        capturing: bool,
        ignore_stick: bool,
        read: impl FnOnce() -> PadData,
        now: Instant,
    ) -> Vec<Nav> {
        if capturing {
            self.resync_next = true;
            return Vec::new();
        }
        let pads = read();
        if std::mem::take(&mut self.resync_next) {
            self.stick_ignored = ignore_stick;
            self.resync(&pads);
            return Vec::new();
        }
        self.read_with(&pads, now, ignore_stick)
    }

    /// The moves since the last read, every port's in port order.
    #[cfg(test)]
    pub fn read(&mut self, pads: &PadData, now: Instant) -> Vec<Nav> {
        self.read_with(pads, now, false)
    }

    /// [`PadNav::read`] with optional analog-stick suppression (`ignore_stick`).
    pub fn read_with(&mut self, pads: &PadData, now: Instant, ignore_stick: bool) -> Vec<Nav> {
        let reenabled_stick = self.stick_ignored && !ignore_stick;
        self.stick_ignored = ignore_stick;
        let mut out = Vec::new();
        for (i, (port, raw)) in self.ports.iter_mut().zip(pads).enumerate() {
            if raw.err != 0 {
                port.disconnected = true;
                port.buttons = 0;
                port.held = None;
                port.stick_held = None;
                port.need_neutral = false;
                continue;
            }
            let p = *raw;
            if port.disconnected {
                port.disconnected = false;
                port.buttons = p.button;
                let stick_tilted =
                    i32::from(p.stick_x).abs().max(i32::from(p.stick_y).abs()) >= STICK;
                port.need_neutral = stick_tilted;
                let got = direction(&p, !ignore_stick && !port.need_neutral, None);
                port.held = got.map(|(d, _)| (d, None));
                port.stick_held = got.and_then(|(d, from_stick)| from_stick.then_some(d));
                continue;
            }
            let before = out.len();
            let pressed = p.button & !port.buttons;
            port.buttons = p.button;
            // If analog stick navigation just turned back on while a stick is still tilted,
            // suppress stick navigation on this port until both axes return below threshold.
            let stick_tilted = i32::from(p.stick_x).abs().max(i32::from(p.stick_y).abs()) >= STICK;
            if reenabled_stick && stick_tilted {
                port.need_neutral = true;
            }
            if !stick_tilted {
                port.need_neutral = false;
            }
            let got = direction(&p, !ignore_stick && !port.need_neutral, port.stick_held);
            let dir = got.map(|(d, _)| d);
            port.stick_held = got.and_then(|(d, from_stick)| from_stick.then_some(d));
            match (dir, port.held) {
                (None, _) => port.held = None,
                (Some(d), Some((h, next))) if d == h => {
                    if let Some(t) = next
                        && now >= t
                    {
                        out.push(d);
                        port.held = Some((d, Some(now + REPEAT)));
                    }
                }
                (Some(d), _) => {
                    out.push(d);
                    port.held = Some((d, Some(now + FIRST_REPEAT)));
                }
            }
            for (bit, nav) in [
                (BUTTON_A, Nav::Activate),
                (BUTTON_B, Nav::Back),
                (BUTTON_START, Nav::Close),
            ] {
                if pressed & bit != 0 {
                    out.push(nav);
                }
            }
            if out.len() > before {
                self.drove[i] = true;
            }
        }
        out
    }
}

/// A port as the panel takes it: nothing from a port with no controller.
fn present(p: &PadStatus) -> PadStatus {
    if p.err == 0 { *p } else { PadStatus::default() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use melee_sim::input::pad::{ERR_NO_CONTROLLER, TRIGGER_Z};

    fn pads(port: usize, b: u16, stick: (i8, i8)) -> PadData {
        let mut p = [PadStatus::default(); 4];
        p[port].button = b;
        (p[port].stick_x, p[port].stick_y) = stick;
        p
    }

    /// Each press moves once; a held direction repeats after its first wait, then faster.
    #[test]
    fn presses_move_and_held_directions_repeat() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let mut n = PadNav::default();
        n.reset(&pads(0, 0, (0, 0)));
        assert_eq!(n.read(&pads(0, BUTTON_DOWN, (0, 0)), ms(0)), [Nav::Down]);
        assert_eq!(n.read(&pads(0, BUTTON_DOWN, (0, 0)), ms(300)), []);
        assert_eq!(n.read(&pads(0, BUTTON_DOWN, (0, 0)), ms(400)), [Nav::Down]);
        assert_eq!(n.read(&pads(0, BUTTON_DOWN, (0, 0)), ms(500)), []);
        assert_eq!(n.read(&pads(0, BUTTON_DOWN, (0, 0)), ms(520)), [Nav::Down]);
        assert_eq!(n.read(&pads(0, 0, (0, 0)), ms(530)), []);
        // The stick, along its larger axis, past its threshold.
        assert_eq!(n.read(&pads(0, 0, (-70, 30)), ms(540)), [Nav::Left]);
        assert_eq!(n.read(&pads(0, 0, (20, 80)), ms(550)), [Nav::Up]);
        assert_eq!(n.read(&pads(0, 0, (40, -40)), ms(560)), []);
        assert_eq!(n.read(&pads(0, 0, (0, -127)), ms(570)), [Nav::Down]);
        assert_eq!(n.read(&pads(0, 0, (127, 0)), ms(580)), [Nav::Right]);
        assert_eq!(n.drove, [true, false, false, false]);
    }

    /// A, B and Start act on their press only; Z and the rest do nothing.
    #[test]
    fn a_b_and_start_act_once_a_press() {
        let t = Instant::now();
        let mut n = PadNav::default();
        n.reset(&pads(1, 0, (0, 0)));
        assert_eq!(n.read(&pads(1, BUTTON_A, (0, 0)), t), [Nav::Activate]);
        assert_eq!(n.read(&pads(1, BUTTON_A, (0, 0)), t), []);
        assert_eq!(
            n.read(&pads(1, BUTTON_A | BUTTON_B | BUTTON_START, (0, 0)), t),
            [Nav::Back, Nav::Close]
        );
        assert_eq!(n.read(&pads(1, TRIGGER_Z, (0, 0)), t), []);
        assert_eq!(n.drove, [false, true, false, false]);
    }

    /// While Rebind… waits, the controllers aren't read and nothing moves (B binds, it doesn't
    /// close the panel); after it, the press it took, still held, moves nothing, and that port
    /// counts as one that worked the panel; a new press moves again.
    #[test]
    fn rebind_takes_the_presses_not_the_panel() {
        let t = Instant::now();
        let mut n = PadNav::default();
        n.reset(&pads(3, 0, (0, 0)));
        let unread = || -> PadData { panic!("read while Rebind… waits") };
        assert_eq!(n.poll(true, false, unread, t), []);
        assert_eq!(n.poll(true, false, unread, t), []);
        assert_eq!(n.poll(false, false, || pads(3, BUTTON_B, (0, 90)), t), []);
        assert_eq!(n.poll(false, false, || pads(3, BUTTON_B, (0, 90)), t), []);
        assert_eq!(n.drove, [false, false, false, true]);
        n.poll(false, false, || pads(3, 0, (0, 0)), t);
        assert_eq!(
            n.poll(false, false, || pads(3, BUTTON_B, (0, 0)), t),
            [Nav::Back]
        );
    }

    /// While `ignore_stick` is active (such as on the live PhobGCC workspace), analog stick
    /// tilts do not navigate the menu, while D-pad, A, B, and Start still work normally; when
    /// `ignore_stick` ends, an already-held stick must return to neutral before moving focus.
    #[test]
    fn ignore_stick_blocks_analog_nav_but_keeps_dpad_and_buttons() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let mut n = PadNav::default();
        n.reset(&pads(0, 0, (0, 0)));

        // Stick tilts produce no Nav events while suppressed.
        assert_eq!(n.poll(false, true, || pads(0, 0, (0, 127)), ms(0)), []);
        assert_eq!(n.poll(false, true, || pads(0, 0, (-127, 0)), ms(500)), []);
        assert_eq!(n.drove, [false; 4]);

        // D-pad and face buttons still work even while the stick is tilted.
        assert_eq!(
            n.poll(false, true, || pads(0, BUTTON_DOWN, (0, 127)), ms(510)),
            [Nav::Down]
        );
        assert_eq!(
            n.poll(false, true, || pads(0, BUTTON_A, (0, 127)), ms(520)),
            [Nav::Activate]
        );
        assert_eq!(
            n.poll(false, true, || pads(0, BUTTON_B, (0, 127)), ms(530)),
            [Nav::Back]
        );
        assert_eq!(
            n.poll(false, true, || pads(0, BUTTON_START, (0, 127)), ms(540)),
            [Nav::Close]
        );

        // Leaving `ignore_stick` while still holding the stick does not fire a spurious move,
        // even when rolling the stick to another direction before returning to neutral.
        assert_eq!(n.poll(false, true, || pads(0, 0, (0, 127)), ms(550)), []);
        assert_eq!(n.poll(false, false, || pads(0, 0, (0, 127)), ms(560)), []);
        assert_eq!(n.poll(false, false, || pads(0, 0, (127, 0)), ms(600)), []);
        assert_eq!(n.poll(false, false, || pads(0, 0, (0, 127)), ms(1200)), []);

        // Returning to neutral and tilting again restores stick navigation.
        assert_eq!(n.poll(false, false, || pads(0, 0, (0, 0)), ms(1210)), []);
        assert_eq!(
            n.poll(false, false, || pads(0, 0, (0, 127)), ms(1220)),
            [Nav::Up]
        );
    }

    /// What's held as the panel opens (the Z that opened it, a direction) does nothing until
    /// it's let go; a port with no controller does nothing.
    #[test]
    fn what_was_held_at_the_opening_waits_for_its_release() {
        let t0 = Instant::now();
        let mut n = PadNav::default();
        n.reset(&pads(0, TRIGGER_Z | BUTTON_A | BUTTON_LEFT, (0, 0)));
        for s in 0..5 {
            let at = t0 + Duration::from_secs(s);
            assert_eq!(n.read(&pads(0, BUTTON_A | BUTTON_LEFT, (0, 0)), at), []);
        }
        n.read(&pads(0, 0, (0, 0)), t0);
        assert_eq!(n.read(&pads(0, BUTTON_LEFT, (0, 0)), t0), [Nav::Left]);
        let mut gone = pads(2, BUTTON_A, (0, 0));
        gone[2].err = ERR_NO_CONTROLLER;
        assert_eq!(n.read(&gone, t0), []);
        assert_eq!(n.drove, [true, false, false, false]);
    }

    #[test]
    fn diagonal_stick_noise_does_not_jitter_focus() {
        let t0 = Instant::now();
        let ms = |m| t0 + Duration::from_millis(m);
        let mut n = PadNav::default();
        // Diagonal (60, 60) picks Up; +-2 count noise around the diagonal must stay on Up
        // rather than oscillating Up/Right on every 8 ms poll.
        assert_eq!(n.read(&pads(0, 0, (60, 60)), ms(0)), [Nav::Up]);
        assert_eq!(n.read(&pads(0, 0, (62, 59)), ms(8)), []);
        assert_eq!(n.read(&pads(0, 0, (59, 62)), ms(16)), []);
        assert_eq!(n.read(&pads(0, 0, (70, 58)), ms(24)), []);
        // Deliberately rolling past the hysteresis margin switches cleanly to Right.
        assert_eq!(n.read(&pads(0, 0, (80, 60)), ms(32)), [Nav::Right]);

        // Releasing D-pad Up while holding analog stick at (70, 60) must NOT bias analog
        // hysteresis toward Up: Right is the larger stick axis and must fire immediately.
        let mut n2 = PadNav::default();
        assert_eq!(n2.read(&pads(0, BUTTON_UP, (70, 60)), ms(0)), [Nav::Up]);
        assert_eq!(n2.read(&pads(0, 0, (70, 60)), ms(8)), [Nav::Right]);
    }

    #[test]
    fn reconnect_with_held_buttons_does_not_synthesize_press() {
        let t0 = Instant::now();
        let ms = |m| t0 + Duration::from_millis(m);
        let mut n = PadNav::default();
        // Port 0 presses A (fires once), then drops out while A/Start remain held.
        assert_eq!(n.read(&pads(0, BUTTON_A, (0, 0)), ms(0)), [Nav::Activate]);
        let mut dropped = pads(0, BUTTON_A | BUTTON_START, (0, 80));
        dropped[0].err = ERR_NO_CONTROLLER;
        assert_eq!(n.read(&dropped, ms(8)), []);
        // Reconnecting with A/Start and tilted stick still held must seed without emitting.
        assert_eq!(
            n.read(&pads(0, BUTTON_A | BUTTON_START, (0, 80)), ms(16)),
            []
        );
        // Continuing to hold A/Start still emits nothing.
        assert_eq!(
            n.read(&pads(0, BUTTON_A | BUTTON_START, (0, 80)), ms(24)),
            []
        );
        // After releasing and pressing A again, Activate fires normally.
        assert_eq!(n.read(&pads(0, 0, (0, 0)), ms(32)), []);
        assert_eq!(n.read(&pads(0, BUTTON_A, (0, 0)), ms(40)), [Nav::Activate]);
    }
}
