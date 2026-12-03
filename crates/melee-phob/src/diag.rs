// SPDX-License-Identifier: GPL-3.0-only
//
// Part of melee-hd's PhobGCC module (see lib.rs for PhobGCC-SW's authors), distributed under the
// GNU General Public License version 3 only.

//! The recent samples the diagnostic views draw (PhobVision's stick map, snapback graph and
//! trigger view).

use std::collections::VecDeque;

/// One report's processing, as the diagnostic views show it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sample {
    /// The time step it ran with, in milliseconds.
    pub step_ms: f32,
    /// The control stick and the C-stick as sent, from the origin (x, y).
    pub a: [i32; 2],
    pub c: [i32; 2],
    /// The control stick and the C-stick remapped without the filters (the snapback graph's
    /// other line), in the same units.
    pub a_unfiltered: [f32; 2],
    pub c_unfiltered: [f32; 2],
    /// The sliders as read and the analog values sent, and the digital buttons sent.
    pub sliders: [u8; 2],
    pub triggers: [u8; 2],
    pub l: bool,
    pub r: bool,
}

impl Sample {
    /// A pass-through sample for a controller without software PhobGCC processing: the
    /// origin-centred sticks and triggers copied into both the unfiltered and sent fields.
    pub fn passthrough(
        step_ms: f32,
        a: [i32; 2],
        c: [i32; 2],
        triggers: [u8; 2],
        l: bool,
        r: bool,
    ) -> Sample {
        Sample {
            step_ms,
            a,
            c,
            a_unfiltered: [a[0] as f32, a[1] as f32],
            c_unfiltered: [c[0] as f32, c[1] as f32],
            sliders: triggers,
            triggers,
            l,
            r,
        }
    }
}

/// The last [`Diag::CAPACITY`] samples, oldest first.
#[derive(Clone, Debug, Default)]
pub struct Diag {
    samples: VecDeque<Sample>,
    seq: u64,
}

impl Diag {
    /// Eight seconds at the stock adapter's 125 reports a second, one at 1000.
    pub const CAPACITY: usize = 1000;

    pub fn push(&mut self, s: Sample) {
        if self.samples.len() == Self::CAPACITY {
            self.samples.pop_front();
        }
        self.samples.push_back(s);
        self.seq = self.seq.wrapping_add(1);
    }

    /// Monotonic count of samples recorded into this buffer, across ring evictions and clears.
    pub fn seq(&self) -> u64 {
        self.seq
    }

    pub fn samples(&self) -> impl ExactSizeIterator<Item = &Sample> + DoubleEndedIterator {
        self.samples.iter()
    }

    pub fn clear(&mut self) {
        self.samples.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passthrough_sample_copies_raw_into_filtered_and_bounded_ring() {
        let s = Sample::passthrough(8.0, [40, -60], [20, 15], [140, 49], true, false);
        assert_eq!(s.step_ms, 8.0);
        assert_eq!(s.a, [40, -60]);
        assert_eq!(s.a_unfiltered, [40.0, -60.0]);
        assert_eq!(s.c, [20, 15]);
        assert_eq!(s.c_unfiltered, [20.0, 15.0]);
        assert_eq!(s.sliders, [140, 49]);
        assert_eq!(s.triggers, [140, 49]);
        assert!((s.l, s.r) == (true, false));

        let mut d = Diag::default();
        for i in 0..(Diag::CAPACITY + 25) {
            d.push(Sample::passthrough(
                1.0,
                [i as i32, 0],
                [0, 0],
                [0, 0],
                false,
                false,
            ));
        }
        assert_eq!(d.samples().len(), Diag::CAPACITY);
        assert_eq!(d.seq(), (Diag::CAPACITY + 25) as u64);
        assert_eq!(d.samples().next().unwrap().a[0], 25);
        assert_eq!(
            d.samples().next_back().unwrap().a[0],
            (Diag::CAPACITY + 24) as i32
        );

        // `seq` stays monotonic across clears and subsequent pushes.
        let before_clear = d.seq();
        d.clear();
        assert_eq!(d.samples().len(), 0);
        assert_eq!(d.seq(), before_clear);
        d.push(Sample::passthrough(
            1.0,
            [1, 2],
            [0, 0],
            [0, 0],
            false,
            false,
        ));
        assert_eq!(d.seq(), before_clear + 1);
    }
}
