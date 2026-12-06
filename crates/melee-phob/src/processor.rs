// SPDX-License-Identifier: GPL-3.0-only
//
// Part of melee-hd's port of PhobGCC-SW (https://github.com/PhobGCC/PhobGCC-SW) at b4f175ea: the
// RP2040 main loop's order (`PhobGCC/rp2040/src/main.cpp`: the calibration's notch adjustment,
// `readSticks`, then `processButtons`' calibration controls and trigger output), run once an
// adapter report. See lib.rs for its authors. Distributed under the GNU General Public License
// version 3 only.

//! One controller's processing, report by report.

use std::collections::VecDeque;

use crate::calibrate::{Calibration, measure};
use crate::diag::{Diag, Sample};
use crate::filter::recompute_gains;
use crate::profile::{Profile, StickCal};
use crate::settings::{FilterGains, GAINS, Settings, WhichStick};
use crate::stick::{INT_ORIGIN, StickParams};
use crate::sticks::Sticks;
use crate::triggers;

// PADStatus buttons.
const D_DOWN: u16 = 0x0004;
const B: u16 = 0x0200;
const X: u16 = 0x0400;
const Y: u16 = 0x0800;
const Z: u16 = 0x0010;
const A: u16 = 0x0100;
const L: u16 = 0x0040;
const R: u16 = 0x0020;
const START: u16 = 0x1000;

/// How long D-pad Down must be held alone during calibration to cancel it from the controller.
const CAL_CANCEL_HOLD_MS: f32 = 1000.0;

/// A report from the controller, as the adapter gives it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Input {
    /// PADStatus buttons.
    pub buttons: u16,
    /// Control stick x and y, C-stick x and y: the controller's bytes.
    pub sticks: [u8; 4],
    /// L and R's sliders less their origin, where a PhobGCC board's sliders rest near 0.
    pub sliders: [u8; 2],
    /// The sticks' bytes when the controller was plugged in (its origin), for a stick that
    /// isn't calibrated.
    pub origin: [u8; 4],
}

/// What PhobGCC sends: the buttons, the sticks centred on 127 (the origin it reports), and the
/// triggers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Output {
    pub buttons: u16,
    pub sticks: [u8; 4],
    pub triggers: [u8; 2],
}

/// The origin PhobGCC reports: sticks at 127, triggers at 0.
pub const ORIGIN: [u8; 6] = [INT_ORIGIN, INT_ORIGIN, INT_ORIGIN, INT_ORIGIN, 0, 0];

/// Nothing pressed, the sticks at the origin: what the game gets while a stick is calibrated.
pub const NEUTRAL: Output = Output {
    buttons: 0,
    sticks: [INT_ORIGIN; 4],
    triggers: [0, 0],
};

/// How many recent reports a calibration measurement averages.
const MEASURE: usize = 8;

/// One controller's processing: its profile, the sticks' parameters, the filters' history, a
/// calibration in progress, and the recent samples for the diagnostic views.
pub struct Processor {
    profile: Profile,
    /// Bumped when the processor changes the profile itself (a calibration finished), so the
    /// one keeping it knows to save it.
    revision: u64,
    a_rev: u64,
    c_rev: u64,
    a: StickParams,
    c: StickParams,
    /// Latest sibling-port calibration deferred while that stick is actively calibrating here,
    /// applied if the local calibration is canceled or fails to fit.
    pending_sibling_a: Option<Option<StickCal>>,
    pending_sibling_c: Option<Option<StickCal>>,
    gains: FilterGains,
    gains_for: Option<(f32, Settings)>,
    sticks: Sticks,
    cal: Option<Calibration>,
    /// Accumulated hold time (ms) on D-pad Down alone while calibrating, to cancel from the pad.
    cal_cancel_ms: f32,
    /// Buttons held when calibration cancelled, masked out on the normal path until released so
    /// the cancel hold never leaks into gameplay.
    suppress_buttons: u16,
    recent: VecDeque<[u8; 4]>,
    held: u16,
    diag: Diag,
}

fn params(cal: &Option<StickCal>) -> StickParams {
    cal.map(|c| c.params().0).unwrap_or_default()
}

impl Processor {
    pub fn new(mut profile: Profile) -> Processor {
        profile.settings = profile.settings.legalized();
        Processor {
            a: params(&profile.a),
            c: params(&profile.c),
            profile,
            revision: 0,
            a_rev: 0,
            c_rev: 0,
            pending_sibling_a: None,
            pending_sibling_c: None,
            gains: GAINS,
            gains_for: None,
            sticks: Sticks::default(),
            cal: None,
            cal_cancel_ms: 0.0,
            suppress_buttons: 0,
            recent: VecDeque::new(),
            held: 0,
            diag: Diag::default(),
        }
    }

    /// Whether `stick` currently has a stored calibration with a usable linearization fit.
    pub fn stick_calibrated(&self, stick: WhichStick) -> bool {
        match stick {
            WhichStick::A => self.profile.a.is_some() && usable_fit(&self.a),
            WhichStick::C => self.profile.c.is_some() && usable_fit(&self.c),
        }
    }

    pub fn profile(&self) -> &Profile {
        &self.profile
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Per-stick calibration revision counters `(a_rev, c_rev)` so callers sharing a profile
    /// across ports merge only sticks newly calibrated on this port.
    pub fn stick_revisions(&self) -> (u64, u64) {
        (self.a_rev, self.c_rev)
    }

    /// Updates saved stick calibrations from a sibling port sharing the same profile without
    /// cancelling an active calibration on this port. Any update for a stick currently being
    /// calibrated here is deferred and applied if that calibration is canceled or fails to fit.
    pub fn sync_sibling_calibrations(&mut self, a: Option<StickCal>, c: Option<StickCal>) {
        let active = self.cal.as_ref().map(|cal| cal.stick);
        if active == Some(WhichStick::A) {
            self.pending_sibling_a = Some(a);
        } else {
            self.pending_sibling_a = None;
            if self.profile.a != a {
                self.profile.a = a;
                self.a = params(&self.profile.a);
            }
        }
        if active == Some(WhichStick::C) {
            self.pending_sibling_c = Some(c);
        } else {
            self.pending_sibling_c = None;
            if self.profile.c != c {
                self.profile.c = c;
                self.c = params(&self.profile.c);
            }
        }
    }

    /// Takes another profile (or the same one changed): the filters keep their history; a
    /// calibration in progress is cancelled (restoring saved stick parameters before comparing)
    /// and the calibration revision resets to 0.
    pub fn set_profile(&mut self, mut profile: Profile) {
        profile.settings = profile.settings.legalized();
        self.pending_sibling_a = None;
        self.pending_sibling_c = None;
        self.cancel_calibration();
        self.revision = 0;
        self.a_rev = 0;
        self.c_rev = 0;
        if profile.a != self.profile.a {
            self.a = params(&profile.a);
        }
        if profile.c != self.profile.c {
            self.c = params(&profile.c);
        }
        self.profile = profile;
    }

    pub fn set_settings(&mut self, settings: Settings) {
        self.profile.settings = settings.legalized();
    }

    /// Starts calibrating a stick; the game gets nothing from the controller until it's done.
    pub fn calibrate(&mut self, stick: WhichStick) {
        let stored = match stick {
            WhichStick::A => self.profile.a,
            WhichStick::C => self.profile.c,
        };
        self.cal = Some(Calibration::start(stick, stored.unwrap_or_default()));
        self.cal_cancel_ms = 0.0;
    }

    pub fn calibration(&self) -> Option<&Calibration> {
        self.cal.as_ref()
    }

    /// Whether a stick has a calibration to skip measuring with.
    fn stored(&self, stick: WhichStick) -> bool {
        match stick {
            WhichStick::A => self.profile.a.is_some(),
            WhichStick::C => self.profile.c.is_some(),
        }
    }

    /// Stops calibrating, keeping the calibration the stick had (or applying any sibling-port
    /// calibration that arrived while this stick was calibrating).
    pub fn cancel_calibration(&mut self) {
        self.cal_cancel_ms = 0.0;
        if let Some(cal) = self.cal.take() {
            match cal.stick {
                WhichStick::A => {
                    if let Some(pending) = self.pending_sibling_a.take() {
                        self.profile.a = pending;
                    }
                    self.a = params(&self.profile.a);
                }
                WhichStick::C => {
                    if let Some(pending) = self.pending_sibling_c.take() {
                        self.profile.c = pending;
                    }
                    self.c = params(&self.profile.c);
                }
            }
        }
    }

    /// Resets transient connection, filter, and in-progress calibration state after a controller
    /// disconnect while preserving the completed-calibration [`Self::revision`] so the UI still
    /// persists a calibration that finished right before unplugging.
    pub fn reset_connection(&mut self) {
        self.cancel_calibration();
        self.gains = GAINS;
        self.gains_for = None;
        self.sticks = Sticks::default();
        self.recent.clear();
        self.held = 0;
        self.suppress_buttons = 0;
        self.diag = Diag::default();
    }

    /// Undo, as Z does.
    pub fn undo(&mut self) {
        if let Some(cal) = &mut self.cal
            && cal.undo_ok
        {
            cal.undo();
        }
    }

    /// Skip measuring, as Start does: only for a stick that has a calibration to take the
    /// points from (upstream's would take a hard reset's zeros).
    pub fn skip(&mut self) {
        let Some(stick) = self.cal.as_ref().map(|c| c.stick) else {
            return;
        };
        if !self.stored(stick) {
            return;
        }
        let s = self.profile.settings;
        let (cal, p) = self.cal_and_params();
        if let Some(cal) = cal
            && cal.measuring()
        {
            cal.skip(&s, p);
        }
    }

    /// Advance, as A does: measures the recent reports while measuring.
    pub fn advance(&mut self) {
        let Some(stick) = self.cal.as_ref().map(|c| c.stick) else {
            return;
        };
        let k = match stick {
            WhichStick::A => 0,
            WhichStick::C => 2,
        };
        let xs: Vec<u8> = self.recent.iter().map(|r| r[k]).collect();
        let ys: Vec<u8> = self.recent.iter().map(|r| r[k + 1]).collect();
        let point = (measure(&xs), measure(&ys));
        let s = self.profile.settings;
        let (cal, p) = self.cal_and_params();
        let Some(cal) = cal else { return };
        if let Some(done) = cal.advance(point, &s, p) {
            let fit_ok = !p.fit_coeffs_x.iter().all(|&v| v == 0.0)
                && !p.fit_coeffs_y.iter().all(|&v| v == 0.0);
            self.cal = None;
            self.cal_cancel_ms = 0.0;
            if fit_ok {
                match stick {
                    WhichStick::A => {
                        self.pending_sibling_a = None;
                        self.profile.a = Some(done);
                        self.a_rev += 1;
                    }
                    WhichStick::C => {
                        self.pending_sibling_c = None;
                        self.profile.c = Some(done);
                        self.c_rev += 1;
                    }
                }
                self.revision += 1;
            } else {
                // Reject a singular/failed fit instead of saving a calibration with a dead axis;
                // restore the previous calibration (or any newer sibling calibration deferred
                // during this attempt).
                match stick {
                    WhichStick::A => {
                        if let Some(pending) = self.pending_sibling_a.take() {
                            self.profile.a = pending;
                        }
                        self.a = params(&self.profile.a);
                    }
                    WhichStick::C => {
                        if let Some(pending) = self.pending_sibling_c.take() {
                            self.profile.c = pending;
                        }
                        self.c = params(&self.profile.c);
                    }
                }
            }
        }
    }

    fn cal_and_params(&mut self) -> (Option<&mut Calibration>, &mut StickParams) {
        let p = match self.cal.as_ref().map(|c| c.stick) {
            Some(WhichStick::C) => &mut self.c,
            _ => &mut self.a,
        };
        (self.cal.as_mut(), p)
    }

    pub fn diag(&self) -> &Diag {
        &self.diag
    }

    /// The filters' gains for a step, recomputed only when the step or the settings change.
    fn gains(&mut self, step_ms: f32) -> FilterGains {
        let s = self.profile.settings;
        if self.gains_for.map(|(_, g)| g) != Some(s)
            || self.gains_for.map(|(t, _)| t) != Some(step_ms)
        {
            let mut base = GAINS;
            self.gains = recompute_gains(&s, &mut base, step_ms as f64);
            self.gains_for = Some((step_ms, s));
        }
        self.gains
    }

    /// Processes one report, `step_ms` milliseconds after the one before.
    pub fn process(&mut self, input: &Input, step_ms: f32) -> Output {
        self.process_with_dt(input, step_ms, step_ms)
    }

    /// Processes one report using `step_ms` for the Phob digital filter clock and `elapsed_ms`
    /// for wall-clock holds such as the 1-second D-pad Down calibration cancel.
    pub fn process_with_dt(&mut self, input: &Input, step_ms: f32, elapsed_ms: f32) -> Output {
        let n = self.gains(step_ms);
        let s = self.profile.settings;
        if self.recent.len() == MEASURE {
            self.recent.pop_front();
        }
        self.recent.push_back(input.sticks);
        let raw = input.sticks.map(|v| v as f32 / 256.0);
        let hw = input.buttons;
        let prev_held = self.held;
        let pressed = hw & !prev_held;
        self.held = hw;

        let passthrough_s8 = |k: usize| -> i8 {
            let centered = |v: u8| v.wrapping_sub(128) as i8;
            let mut org = centered(input.origin[k]);
            // Match GameCube PAD `UpdateOrigin` bad-X-origin patch (`org[0] > 0x40 => 0`).
            if k == 0 && org > 0x40 {
                org = 0;
            }
            let v = centered(input.sticks[k]);
            let clamped = if org > 0 {
                v.max(i8::MIN + org)
            } else if org < 0 {
                v.min(i8::MAX + org)
            } else {
                v
            };
            clamped.wrapping_sub(org)
        };
        let passthrough =
            |k: usize| (i32::from(passthrough_s8(k)) + INT_ORIGIN as i32).clamp(0, 255) as u8;

        if let Some(stick) = self.cal.as_ref().map(|c| c.stick) {
            let (cal, p) = self.cal_and_params();
            let step = cal.as_ref().map_or(-1, |c| c.step);
            let measuring = cal.as_deref().is_some_and(Calibration::measuring);
            if let Some(cal) = cal {
                cal.adjust(step_ms, hw & X != 0, hw & Y != 0, hw & B != 0, p);
            }
            let raw_out = self
                .sticks
                .read(raw, true, true, &s, &n, &self.a, &self.c, step, false);
            let a_ready = self.profile.a.is_some() && usable_fit(&self.a);
            let c_ready = self.profile.c.is_some() && usable_fit(&self.c);
            let a_cal = if stick == WhichStick::A {
                (!measuring && usable_fit(&self.a)) || a_ready
            } else {
                a_ready
            };
            let c_cal = if stick == WhichStick::C {
                (!measuring && usable_fit(&self.c)) || c_ready
            } else {
                c_ready
            };
            let mut sticks = self.sticks.out;
            for (cal, k) in [(a_cal, 0), (c_cal, 2)] {
                if !cal {
                    sticks[k] = passthrough(k);
                    sticks[k + 1] = passthrough(k + 1);
                }
            }
            let a = if a_cal {
                [sticks[0] as i32 - 127, sticks[1] as i32 - 127]
            } else {
                [i32::from(passthrough_s8(0)), i32::from(passthrough_s8(1))]
            };
            let c = if c_cal {
                [sticks[2] as i32 - 127, sticks[3] as i32 - 127]
            } else {
                [i32::from(passthrough_s8(2)), i32::from(passthrough_s8(3))]
            };
            let u = raw_out.unfiltered;
            let a_unfiltered = if a_cal {
                [u[0], u[1]]
            } else {
                [a[0] as f32, a[1] as f32]
            };
            let c_unfiltered = if c_cal {
                [u[2], u[3]]
            } else {
                [c[0] as f32, c[1] as f32]
            };
            self.diag.push(Sample {
                step_ms,
                a,
                c,
                a_unfiltered,
                c_unfiltered,
                sliders: input.sliders,
                triggers: input.sliders,
                l: hw & L != 0,
                r: hw & R != 0,
            });
            if hw == D_DOWN {
                // Start timing on the first Down-only report and accumulate only across
                // consecutive Down-only reports so a fresh press after an idle gap cannot cancel
                // calibration immediately.
                if prev_held == D_DOWN {
                    let dt = if elapsed_ms.is_finite() {
                        elapsed_ms.clamp(0.0, CAL_CANCEL_HOLD_MS)
                    } else {
                        0.0
                    };
                    self.cal_cancel_ms += dt;
                    if self.cal_cancel_ms >= CAL_CANCEL_HOLD_MS {
                        self.cancel_calibration();
                        self.suppress_buttons = hw;
                        return NEUTRAL;
                    }
                } else {
                    self.cal_cancel_ms = 0.0;
                }
            } else {
                self.cal_cancel_ms = 0.0;
            }
            if hw & START != 0 {
                self.skip();
            }
            if pressed & Z != 0 {
                self.undo();
            }
            if pressed & (A | L | R) != 0 {
                self.advance();
            }
            NEUTRAL
        } else {
            let raw_out = self
                .sticks
                .read(raw, true, true, &s, &n, &self.a, &self.c, -1, false);
            let mut sticks = self.sticks.out;
            let a_ready = self.profile.a.is_some() && usable_fit(&self.a);
            let c_ready = self.profile.c.is_some() && usable_fit(&self.c);
            // An uncalibrated stick (or one whose polynomial fit failed) sends the controller's
            // own values about its origin rather than a zero-fit output offset to +50/+50.
            for (cal, k) in [(a_ready, 0), (c_ready, 2)] {
                if !cal {
                    sticks[k] = passthrough(k);
                    sticks[k + 1] = passthrough(k + 1);
                }
            }
            self.suppress_buttons &= hw;
            let eff_hw = hw & !self.suppress_buttons;
            let (buttons, triggers) = triggers::buttons(
                &s,
                eff_hw,
                [input.sliders[0] as f32, input.sliders[1] as f32],
            );
            let a = if a_ready {
                [sticks[0] as i32 - 127, sticks[1] as i32 - 127]
            } else {
                [i32::from(passthrough_s8(0)), i32::from(passthrough_s8(1))]
            };
            let c = if c_ready {
                [sticks[2] as i32 - 127, sticks[3] as i32 - 127]
            } else {
                [i32::from(passthrough_s8(2)), i32::from(passthrough_s8(3))]
            };
            let u = raw_out.unfiltered;
            let a_unfiltered = if a_ready {
                [u[0], u[1]]
            } else {
                [a[0] as f32, a[1] as f32]
            };
            let c_unfiltered = if c_ready {
                [u[2], u[3]]
            } else {
                [c[0] as f32, c[1] as f32]
            };
            self.diag.push(Sample {
                step_ms,
                a,
                c,
                a_unfiltered,
                c_unfiltered,
                sliders: input.sliders,
                triggers,
                l: buttons & L != 0,
                r: buttons & R != 0,
            });
            Output {
                buttons,
                sticks,
                triggers,
            }
        }
    }
}

/// Whether `p` holds a usable non-zero polynomial linearization fit on both axes.
/// A failed or uninitialized calibration leaves `fit_coeffs_*` all zero, which would map any
/// raw coordinate to `0.0` before the `linearize` shift and produce a stuck `+50/+50` output.
fn usable_fit(p: &StickParams) -> bool {
    !p.fit_coeffs_x.iter().all(|&v| v == 0.0) && !p.fit_coeffs_y.iter().all(|&v| v == 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stick::CAL_ORDER;
    use crate::stick::tests::ideal_points;

    #[test]
    fn uncalibrated_sticks_pass_through_and_buttons_too() {
        let mut p = Processor::new(Profile::default());
        let input = Input {
            buttons: A | X,
            sticks: [200, 60, 130, 128],
            sliders: [40, 0],
            origin: [128, 127, 128, 130],
        };
        let out = p.process(&input, 8.0);
        assert_eq!(out.sticks, [199, 60, 129, 125]);
        assert_eq!(out.buttons, A | X);
        assert_eq!(out.triggers, [40, 0]);
    }

    /// The byte PhobGCC's raw reading `v` of full scale is.
    fn byte(v: f32) -> u8 {
        (v * 256.0).round() as u8
    }

    #[test]
    fn calibrating_with_the_controller() {
        let mut p = Processor::new(Profile::default());
        p.calibrate(WhichStick::A);
        let (px, py) = ideal_points(0.3);
        let report = |x: f32, y: f32, buttons: u16| Input {
            buttons,
            sticks: [byte(x), byte(y), 128, 128],
            ..Input::default()
        };
        let mut presses = 0;
        while p.calibration().is_some() {
            let cal = p.calibration().unwrap();
            let (x, y) = if cal.measuring() {
                let i = CAL_ORDER[cal.step as usize];
                (px[i], py[i])
            } else {
                (0.5, 0.5)
            };
            for _ in 0..MEASURE {
                assert_eq!(p.process(&report(x, y, 0), 8.0), NEUTRAL);
            }
            p.process(&report(x, y, A), 8.0);
            presses += 1;
            assert!(presses < 100);
        }
        assert_eq!(p.revision(), 1);
        assert!(p.profile().a.is_some());
        // Now calibrated: full right sends 100 from the origin, the centre the origin.
        let mut last = NEUTRAL;
        for _ in 0..50 {
            last = p.process(&report(0.8, 0.5, 0), 8.0);
        }
        assert_eq!((last.sticks[0], last.sticks[1]), (227, 127));
        for _ in 0..50 {
            last = p.process(&report(0.5, 0.5, 0), 8.0);
        }
        assert_eq!((last.sticks[0], last.sticks[1]), (127, 127));
        assert!(p.diag().samples().len() >= 100);
    }

    #[test]
    fn cancelling_keeps_the_old_calibration() {
        let mut p = Processor::new(Profile::default());
        p.calibrate(WhichStick::C);
        p.process(&Input::default(), 1.0);
        p.cancel_calibration();
        assert!(p.calibration().is_none());
        assert_eq!(p.profile().c, None);
        // Skip does nothing without a stored calibration.
        p.calibrate(WhichStick::C);
        p.skip();
        assert_eq!(p.calibration().unwrap().step, 0);
    }

    #[test]
    fn uncalibrated_diagnostics_mirror_passthrough_and_advance_seq() {
        let mut p = Processor::new(Profile::default());
        assert_eq!(p.diag().seq(), 0);

        let input = Input {
            buttons: 0,
            sticks: [200, 60, 180, 90],
            sliders: [0, 0],
            origin: [128, 127, 128, 127],
        };
        let _ = p.process(&input, 8.0);
        assert_eq!(p.diag().seq(), 1);
        let s = p.diag().samples().next_back().unwrap();
        assert_eq!(s.a, [72, -67]);
        assert_eq!(s.c, [52, -37]);
        assert_eq!(s.a_unfiltered, [72.0, -67.0]);
        assert_eq!(s.c_unfiltered, [52.0, -37.0]);

        // When A is calibrated and C is still uncalibrated, A uses remapped unfiltered values
        // while C continues mirroring passthrough.
        p.calibrate(WhichStick::A);
        let (px, py) = ideal_points(0.3);
        let report = |x: f32, y: f32, buttons: u16| Input {
            buttons,
            sticks: [byte(x), byte(y), 180, 90],
            origin: [128, 127, 128, 127],
            ..Input::default()
        };
        while p.calibration().is_some() {
            let cal = p.calibration().unwrap();
            let (x, y) = if cal.measuring() {
                let i = CAL_ORDER[cal.step as usize];
                (px[i], py[i])
            } else {
                (0.5, 0.5)
            };
            for _ in 0..MEASURE {
                let _ = p.process(&report(x, y, 0), 8.0);
            }
            let _ = p.process(&report(x, y, A), 8.0);
        }
        assert_eq!(p.revision(), 1);
        let seq_after_cal = p.diag().seq();
        assert!(seq_after_cal > 1);
        let _ = p.process(&report(0.8, 0.5, 0), 8.0);
        assert_eq!(p.diag().seq(), seq_after_cal + 1);
        let s2 = p.diag().samples().next_back().unwrap();
        assert!(s2.a_unfiltered[0] > 90.0);
        assert_eq!(s2.c, [52, -37]);
        assert_eq!(s2.c_unfiltered, [52.0, -37.0]);

        // `set_profile` resets revision to 0 and cancels any calibration in progress.
        p.calibrate(WhichStick::C);
        assert!(p.calibration().is_some());
        p.set_profile(Profile::default());
        assert_eq!(p.revision(), 0);
        assert!(p.calibration().is_none());
    }

    #[test]
    fn calibration_streams_live_diagnostics_for_measuring_and_notch_adjustment() {
        let mut p = Processor::new(Profile::default());
        let (px, py) = ideal_points(0.3);
        let origin = [128, 127, 128, 127];
        let report = |ax: u8, ay: u8, buttons: u16, sliders: [u8; 2]| Input {
            buttons,
            sticks: [ax, ay, 180, 90],
            sliders,
            origin,
        };

        p.calibrate(WhichStick::A);
        let seq0 = p.diag().seq();

        // During measurement of an uncalibrated stick, diagnostics mirror origin-centred
        // passthrough (not offset to +50) while the output stays NEUTRAL.
        assert_eq!(p.process(&report(128, 127, 0, [45, 10]), 8.0), NEUTRAL);
        assert_eq!(p.diag().seq(), seq0 + 1);
        let s_center = *p.diag().samples().next_back().unwrap();
        assert_eq!(s_center.a, [0, 0]);
        assert_eq!(s_center.a_unfiltered, [0.0, 0.0]);
        assert_eq!(s_center.c, [52, -37]);
        assert_eq!(s_center.c_unfiltered, [52.0, -37.0]);
        assert_eq!(s_center.sliders, [45, 10]);
        assert_eq!(s_center.triggers, [45, 10]);
        assert_eq!(s_center.step_ms, 8.0);

        assert_eq!(p.process(&report(200, 127, L, [120, 0]), 8.0), NEUTRAL);
        assert_eq!(p.diag().seq(), seq0 + 2);
        let s_tilt = *p.diag().samples().next_back().unwrap();
        assert_eq!(s_tilt.a, [72, 0]);
        assert_eq!(s_tilt.a_unfiltered, [72.0, 0.0]);
        assert!(s_tilt.l && !s_tilt.r);

        // Complete all 32 measurement steps; output stays NEUTRAL and seq advances every report.
        p.cancel_calibration();
        p.calibrate(WhichStick::A);
        let mut expected_seq = p.diag().seq();
        while p.calibration().is_some_and(Calibration::measuring) {
            let step = p.calibration().unwrap().step as usize;
            let i = CAL_ORDER[step];
            let (ax, ay) = (byte(px[i]), byte(py[i]));
            for _ in 0..MEASURE {
                assert_eq!(p.process(&report(ax, ay, 0, [0, 0]), 8.0), NEUTRAL);
                expected_seq += 1;
                assert_eq!(p.diag().seq(), expected_seq);
            }
            assert_eq!(p.process(&report(ax, ay, A, [0, 0]), 8.0), NEUTRAL);
            expected_seq += 1;
            assert_eq!(p.diag().seq(), expected_seq);
        }

        // Now in notch adjustment (step 32 adjusts notch 2, the NE diagonal at CAL_POINTS index 5).
        assert_eq!(p.calibration().unwrap().step, 32);
        let (ne_x, ne_y) = (byte(px[5]), byte(py[5]));
        for _ in 0..20 {
            assert_eq!(p.process(&report(ne_x, ne_y, 0, [0, 0]), 8.0), NEUTRAL);
            expected_seq += 1;
        }
        assert_eq!(p.diag().seq(), expected_seq);
        let base = *p.diag().samples().next_back().unwrap();
        let base_angle = base.a_unfiltered[1].atan2(base.a_unfiltered[0]);
        assert!(base.a[0] > 50 && base.a[1] > 50);

        // Holding X adjusts the notch clockwise (angle decreases) live in diagnostics.
        for _ in 0..40 {
            assert_eq!(p.process(&report(ne_x, ne_y, X, [0, 0]), 8.0), NEUTRAL);
            expected_seq += 1;
        }
        assert_eq!(p.diag().seq(), expected_seq);
        let cw = *p.diag().samples().next_back().unwrap();
        let cw_angle = cw.a_unfiltered[1].atan2(cw.a_unfiltered[0]);
        assert!(
            cw_angle < base_angle - 0.01,
            "X should shift notch clockwise live: base={base_angle}, cw={cw_angle}"
        );

        // Holding Y adjusts counterclockwise (angle increases) live in diagnostics.
        for _ in 0..80 {
            assert_eq!(p.process(&report(ne_x, ne_y, Y, [0, 0]), 8.0), NEUTRAL);
            expected_seq += 1;
        }
        assert_eq!(p.diag().seq(), expected_seq);
        let ccw = *p.diag().samples().next_back().unwrap();
        let ccw_angle = ccw.a_unfiltered[1].atan2(ccw.a_unfiltered[0]);
        assert!(
            ccw_angle > base_angle + 0.01,
            "Y should shift notch counterclockwise live: base={base_angle}, ccw={ccw_angle}"
        );

        // Pressing B resets the notch back to baseline live in diagnostics.
        assert_eq!(p.process(&report(ne_x, ne_y, B, [0, 0]), 8.0), NEUTRAL);
        expected_seq += 1;
        assert_eq!(p.diag().seq(), expected_seq);
        let reset = *p.diag().samples().next_back().unwrap();
        let reset_angle = reset.a_unfiltered[1].atan2(reset.a_unfiltered[0]);
        assert!(
            (reset_angle - base_angle).abs() < 1e-4,
            "B should reset notch to baseline live: base={base_angle}, reset={reset_angle}"
        );
    }

    #[test]
    fn set_profile_cancels_in_progress_calibration() {
        let mut p = Processor::new(Profile::default());
        p.calibrate(WhichStick::A);
        assert!(p.calibration().is_some());
        let other = Profile {
            a: Some(StickCal::default()),
            ..Profile::default()
        };
        p.set_profile(other.clone());
        assert!(p.calibration().is_none());
        assert_eq!(p.profile(), &other);
    }

    #[test]
    fn reset_connection_preserves_calibration_revision() {
        let mut p = Processor::new(Profile::default());
        p.revision = 3;
        p.calibrate(WhichStick::A);
        assert!(p.calibration().is_some());
        p.reset_connection();
        assert!(p.calibration().is_none());
        assert_eq!(
            p.revision(),
            3,
            "disconnect reset must preserve completed calibration revision so UI still persists it"
        );
    }

    #[test]
    fn failed_or_zero_fit_calibration_falls_back_to_passthrough() {
        let profile = Profile {
            a: Some(StickCal::default()),
            ..Profile::default()
        };
        let mut p = Processor::new(profile);
        let input = Input {
            buttons: 0,
            sticks: [128, 128, 128, 128],
            sliders: [0, 0],
            origin: [128, 128, 128, 128],
        };
        let out = p.process(&input, 8.0);
        assert_eq!(
            (out.sticks[0], out.sticks[1]),
            (127, 127),
            "degenerate all-zero calibration must pass through centered origin instead of +50/+50"
        );
    }

    #[test]
    fn sync_sibling_calibrations_preserves_active_calibration() {
        let mut p = Processor::new(Profile::default());
        let mut cal_a = StickCal::default();
        cal_a.points_x[0] = 0.25;
        let mut cal_c_local = StickCal::default();
        cal_c_local.points_y[0] = 0.75;
        let mut cal_c_sibling = StickCal::default();
        cal_c_sibling.points_y[0] = 0.5;

        // Active C calibration on this port: syncing sibling A + C must update A without
        // cancelling C's calibration or overwriting C's stored calibration.
        p.profile.c = Some(cal_c_local);
        p.calibrate(WhichStick::C);
        assert!(p.calibration().is_some());

        p.sync_sibling_calibrations(Some(cal_a), Some(cal_c_sibling));
        assert_eq!(
            p.profile().a,
            Some(cal_a),
            "sibling A update must apply when A is not actively calibrating"
        );
        assert!(
            p.calibration().is_some(),
            "syncing sibling calibrations must not cancel an active C calibration"
        );
        assert_eq!(
            p.profile().c,
            Some(cal_c_local),
            "sibling C update must be skipped while C is actively calibrating"
        );

        // Cancelling C's active calibration applies the deferred sibling C calibration rather than
        // reverting to the stale pre-sibling value.
        p.cancel_calibration();
        assert_eq!(
            p.profile().c,
            Some(cal_c_sibling),
            "cancelling active calibration must apply deferred sibling calibration"
        );
    }

    #[test]
    fn out_of_range_smoothing_is_legalized_and_never_poisons_stick_output() {
        let mut profile = Profile::default();
        profile.settings.ax_smoothing = 100;
        let mut p = Processor::new(profile);
        assert_eq!(
            p.profile().settings.ax_smoothing,
            Settings::default().ax_smoothing
        );
        let bad = Settings {
            ax_smoothing: 100,
            ..Default::default()
        };
        p.set_settings(bad);
        assert_eq!(
            p.profile().settings.ax_smoothing,
            Settings::default().ax_smoothing
        );
        let input = Input {
            buttons: 0,
            sticks: [160, 128, 128, 128],
            sliders: [0, 0],
            origin: [128, 128, 128, 128],
        };
        let out = p.process(&input, 1.0);
        assert!(
            out.sticks[0] > 128,
            "legalized smoothing must not poison stick to 0: {}",
            out.sticks[0]
        );
    }

    #[test]
    fn uncalibrated_passthrough_applies_bad_x_origin_patch() {
        let mut p = Processor::new(Profile::default());
        assert!(!p.stick_calibrated(WhichStick::A));
        // Plugged in with raw X = 200 (> 128 + 0x40), then released to 128: GameCube PAD patches
        // the bad X origin to 0 so resting at 128 reports centered (0 / INT_ORIGIN).
        let input = Input {
            buttons: 0,
            sticks: [128, 128, 128, 128],
            sliders: [0, 0],
            origin: [200, 128, 128, 128],
        };
        let out = p.process(&input, 8.0);
        assert_eq!(out.sticks[0], INT_ORIGIN);
        let sample = p.diag().samples().next_back().expect("diagnostic sample");
        assert_eq!(sample.a, [0, 0]);
    }

    #[test]
    fn holding_d_down_alone_for_one_second_cancels_calibration() {
        let mut p = Processor::new(Profile::default());
        p.calibrate(WhichStick::A);
        let held_down = Input {
            buttons: D_DOWN,
            sticks: [128, 128, 128, 128],
            sliders: [0, 0],
            origin: [128, 128, 128, 128],
        };
        // Short hold and release resets timer and keeps calibration active.
        for _ in 0..50 {
            assert_eq!(p.process(&held_down, 10.0), NEUTRAL);
        }
        assert!(p.calibration().is_some());
        let released = Input {
            buttons: 0,
            ..held_down
        };
        assert_eq!(p.process(&released, 10.0), NEUTRAL);
        assert!(p.calibration().is_some());
        // Holding D-down with another button does not cancel.
        let combo = Input {
            buttons: D_DOWN | B,
            ..held_down
        };
        for _ in 0..150 {
            assert_eq!(p.process(&combo, 10.0), NEUTRAL);
        }
        assert!(p.calibration().is_some());
        // Continuous 1000 ms hold on D-down alone cancels calibration while returning NEUTRAL:
        // first D-down report arms the timer, then 100 consecutive 10 ms reports hit 1000 ms.
        assert_eq!(p.process(&held_down, 1000.0), NEUTRAL);
        assert!(
            p.calibration().is_some(),
            "a fresh D-down press after a 1000 ms gap must not immediately cancel calibration"
        );
        for _ in 0..99 {
            assert_eq!(p.process(&held_down, 10.0), NEUTRAL);
            assert!(p.calibration().is_some());
        }
        assert_eq!(p.process(&held_down, 10.0), NEUTRAL);
        assert!(p.calibration().is_none());
        // Continuing to hold D-down after cancel must NOT leak D-down to the game until released.
        assert_eq!(p.process(&held_down, 10.0).buttons & D_DOWN, 0);
        // Once released and pressed anew, D-down passes through normally.
        assert_eq!(p.process(&released, 10.0).buttons & D_DOWN, 0);
        assert_eq!(p.process(&held_down, 10.0).buttons & D_DOWN, D_DOWN);

        // `process_with_dt` uses the wall-clock `elapsed_ms` rather than the rounded filter clock.
        assert_eq!(p.process(&released, 10.0).buttons & D_DOWN, 0);
        p.calibrate(WhichStick::A);
        // First D-down report arms timer; next 600 * 1.5 ms = 900 ms (< 1000 ms).
        assert_eq!(p.process_with_dt(&held_down, 2.0, 1.5), NEUTRAL);
        for _ in 0..600 {
            assert_eq!(p.process_with_dt(&held_down, 2.0, 1.5), NEUTRAL);
        }
        assert!(
            p.calibration().is_some(),
            "900 ms wall time should not cancel yet even though rounded 2 ms filter clock hit 1200 ms"
        );
        for _ in 0..67 {
            assert_eq!(p.process_with_dt(&held_down, 2.0, 1.5), NEUTRAL);
        }
        assert!(p.calibration().is_none());
    }
}
