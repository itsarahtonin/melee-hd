//! Deliberate added input latency ("backfill"): the player reads the controllers as late as it
//! can, and a player who wants a CRT's or a console's feel back can ask for each read to reach
//! the simulation a set number of ticks later. Off (0) by default.

use std::collections::VecDeque;

use melee_sim::input::pad::PadStatus;

/// Maximum deliberate input delay in frames (matches Settings UI limit).
pub const MAX_FRAMES: u32 = 15;

/// Hands each tick the controllers read `frames` ticks before.
#[derive(Clone, Debug, Default)]
pub struct Delay {
    frames: u32,
    queue: VecDeque<[PadStatus; 4]>,
}

impl Delay {
    /// Maximum deliberate input delay in frames (matches Settings UI limit).
    pub const MAX_FRAMES: u32 = MAX_FRAMES;

    pub fn new(frames: u32) -> Delay {
        let frames = frames.min(MAX_FRAMES);
        let queue = if frames == 0 {
            VecDeque::new()
        } else {
            VecDeque::with_capacity(frames as usize + 1)
        };
        Delay { frames, queue }
    }

    /// Allocation-free placeholder preserving `frames()` while the live `Delay` queue is
    /// temporarily lent to another thread (e.g. during beside-frame ticking).
    pub fn placeholder(frames: u32) -> Delay {
        Delay {
            frames: frames.min(MAX_FRAMES),
            queue: VecDeque::new(),
        }
    }

    /// Overwrites any queued reads with `neutral` (preserving delay depth), so opening a UI
    /// overlay immediately stops pre-overlay gameplay inputs from draining into ticks.
    pub fn neutralize(&mut self, neutral: [PadStatus; 4]) {
        for slot in &mut self.queue {
            *slot = neutral;
        }
    }

    /// The ticks each read is held back.
    pub fn frames(&self) -> u32 {
        self.frames
    }

    /// The controllers [`Delay::apply`] would return for `pads`, without advancing the queue
    /// (used when a tick extension may stall instead of advancing).
    pub fn peek(&self, pads: [PadStatus; 4]) -> [PadStatus; 4] {
        if self.frames == 0 {
            return pads;
        }
        self.queue.front().copied().unwrap_or(pads)
    }

    /// The controllers to apply this tick, given this tick's read: the read `frames` ticks
    /// ago, or the first read until there have been that many.
    pub fn apply(&mut self, pads: [PadStatus; 4]) -> [PadStatus; 4] {
        if self.frames == 0 {
            return pads;
        }
        if self.queue.is_empty() {
            self.queue.extend((0..self.frames).map(|_| pads));
        }
        self.queue.push_back(pads);
        self.queue.pop_front().unwrap_or(pads)
    }

    /// The controllers the next tick will apply, which a delay has read already; none without
    /// one, or before the first read.
    pub fn next(&self) -> Option<[PadStatus; 4]> {
        self.queue.front().copied().filter(|_| self.frames > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pads(button: u16) -> [PadStatus; 4] {
        [PadStatus {
            button,
            ..PadStatus::default()
        }; 4]
    }

    #[test]
    fn reads_reach_the_tick_frames_later() {
        let mut d = Delay::new(0);
        assert_eq!(d.apply(pads(1)), pads(1));
        let mut d = Delay::new(2);
        // The first read stands in for the ticks before it.
        assert_eq!(d.apply(pads(1)), pads(1));
        assert_eq!(d.apply(pads(2)), pads(1));
        assert_eq!(d.apply(pads(3)), pads(1));
        assert_eq!(d.apply(pads(4)), pads(2));
        assert_eq!(d.apply(pads(5)), pads(3));
        assert_eq!(d.frames(), 2);
    }

    #[test]
    fn the_next_tick_s_controllers_are_known_with_a_delay() {
        let mut d = Delay::new(0);
        d.apply(pads(1));
        assert_eq!(d.next(), None);
        let mut d = Delay::new(2);
        assert_eq!(d.next(), None);
        for k in 1..6 {
            let next = d.next();
            let applied = d.apply(pads(k));
            if let Some(n) = next {
                assert_eq!(n, applied);
            }
        }
        assert_eq!(d.next(), Some(pads(4)));
    }

    #[test]
    fn delay_clamps_to_max_frames_and_neutralize_clears_queued_inputs() {
        let d = Delay::new(100);
        assert_eq!(d.frames(), MAX_FRAMES);

        let mut d = Delay::new(3);
        assert_eq!(d.apply(pads(0x0100)), pads(0x0100));
        assert_eq!(d.apply(pads(0x0200)), pads(0x0100));
        let neutral = pads(0);
        d.neutralize(neutral);
        // Every remaining queued slot now drains as neutral instead of pre-panel inputs.
        assert_eq!(d.apply(neutral), neutral);
        assert_eq!(d.apply(neutral), neutral);
        assert_eq!(d.apply(neutral), neutral);
    }

    #[test]
    fn peek_matches_apply_without_advancing_queue_across_stalls() {
        let mut d0 = Delay::new(0);
        assert_eq!(d0.peek(pads(7)), pads(7));
        assert_eq!(d0.apply(pads(7)), pads(7));

        let mut d = Delay::new(2);
        // Empty queue peeks the incoming sample and leaves the queue unseeded.
        assert_eq!(d.peek(pads(1)), pads(1));
        assert_eq!(d.next(), None);
        assert_eq!(d.apply(pads(1)), pads(1));
        assert_eq!(d.apply(pads(2)), pads(1));
        // Repeated stalls calling `peek` must not advance the queue or drop queued samples.
        assert_eq!(d.peek(pads(99)), pads(1));
        assert_eq!(d.peek(pads(100)), pads(1));
        assert_eq!(d.next(), Some(pads(1)));
        assert_eq!(d.apply(pads(3)), pads(1));
        assert_eq!(d.peek(pads(101)), pads(2));
        assert_eq!(d.apply(pads(4)), pads(2));
        assert_eq!(d.apply(pads(5)), pads(3));
    }
}
