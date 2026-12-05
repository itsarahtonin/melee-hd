//! Pokémon Stadium's big screen as a straight run of the replay draws it, tick by tick, so a
//! replay viewer's seek knows which frames to draw, unshown, for the renderer to hold the
//! straight run's screens at its target (docs/player.md, "Replay viewer controls").
//!
//! **What carries.** The stage copies frames into three images (`game::gr::pokemon_stadium`:
//! the text, the feed, the zoomed view) and its big screen shows one of them (but in the
//! transformations' modes and two others, which hide it for their icons). The renderer
//! keeps each copy on the GPU by its image's address, the screen sampling it until the next
//! copy; a copy neither copied again nor sampled for [`melee_gpu::COPY_KEPT_FOR`] frames is
//! dropped, and the screen then samples the image's memory, which no copy writes (zeros). So
//! at any tick the straight run holds, for each screen, nothing (never copied, or dropped) or
//! the picture its last copy made, the frame of that tick, whose big screen showed the screen
//! it showed then. Nothing else in the frame builder or the renderer shows in a later frame:
//! elsewhere a fresh frame builder and renderer draw the straight run's frames at once.
//!
//! **What a seek draws** ([`Screens::plan`]): the last [`WARM_FRAMES`] ticks before its target,
//! and for each feed (the feed and the zoomed view) whose copy those frames need (shown in
//! them, or held after the target) and that the straight run still holds there, the frame of
//! its last copy with the [`WARM_FRAMES`] - 1 before it, and so on for what those need. A
//! feed copied in every one of its last few drawn frames ([`HEAL`]: 10 for the feed, 15 for
//! the zoomed view) needs nothing from before them: its copy shows the screen with the copy
//! before, and the picture a frame back shrinks to nothing within them. The text
//! is copied every frame and shows no other screen. Before drawing, the seek has the renderer
//! forget the screens' copies (those the frames before the seek made, perhaps past the target),
//! and at each stretch's start those the straight run no longer holds ([`Screens::dead`]).
//!
//! The ticks are known as the replay plays, as its keyframes are built ahead, and as a seek runs
//! a stretch not known yet (with the full display pass, whose draws say what it copied).

use melee_sim::game::state::Game;
use melee_sim::hsd::display::Draw;

use super::WARM_FRAMES;

/// A tick's byte: known, whether it drew a frame, the screens it copied (a bit each), and the
/// screen the big screen showed (its index plus one, none 0).
const KNOWN: u8 = 0x80;
const DREW: u8 = 0x40;
const COPIES: u8 = 0x07;
const SHOWN_SHIFT: u32 = 3;
/// The feeds: the feed and the zoomed view (`pokemon_stadium::SCREEN_FEED`, `SCREEN_ZOOM`).
const FEEDS: [u8; 2] = [1, 2];
/// Every screen, as a mask.
pub const ALL: u8 = 0x07;
/// The display's part that shows the screen's image (`pokemon_stadium`'s `SHOWN_JOINTS`).
const SURFACE: i16 = 0x40;
/// The frames copying a feed one after another that make its copy the straight run's whatever
/// it held before, by screen: its copy shows the big screen showing the copy before, so a
/// wrong picture lives on smaller in each later copy. The feed's (a quarter as many pixels each
/// frame) is gone within [`WARM_FRAMES`]; the zoomed view's, close on a player in front of the
/// big screen, can shrink far less a frame: over both Pokémon Stadium benchmark replays one seek
/// still differed after 10 (916 on `fox-marth-ps`), and none of 507 (about 250 into the zoomed
/// view's stretches, every 7th or 11th tick) after 15.
const HEAL: [u64; 3] = [WARM_FRAMES, WARM_FRAMES, 15];

/// What the tick that left `game` and drew `draws` (its full display pass's) did with the
/// screens.
pub fn tick_of(game: &Game, draws: &[Draw]) -> u8 {
    let mut b = KNOWN;
    if !draws.is_empty() {
        b |= DREW;
    }
    for d in draws {
        if let Draw::ScreenCopy { screen, .. } = d {
            b |= (1 << screen) & COPIES;
        }
    }
    if let Some(n) = shown(game) {
        b |= (n + 1) << SHOWN_SHIFT;
    }
    b
}

/// The screen the big screen shows: its texture's image, as `apply_display` set it, while its
/// surface shows (the display's part 0x40, `SHOWN_JOINTS`): the transformations' modes (2 to 6)
/// and 15 and 16 hide it and show their icons, so the image is neither drawn nor sampled then,
/// and a copy left there ages out ([`melee_gpu::COPY_KEPT_FOR`]).
fn shown(game: &Game) -> Option<u8> {
    use melee_sim::game::gr::{ground, pokemon_stadium, vars::GroundVars};
    let g = ground::map_gobj(game, pokemon_stadium::MAP_DISPLAY)?;
    let gp = ground::ground_of(game, g);
    let GroundVars::StadiumDisplay(v) = &*game.grounds[gp.0].u else {
        return None;
    };
    if v.applied & SURFACE == 0 {
        return None;
    }
    match game.objs.tobjs[v.tobj?].imagedesc {
        Some(melee_sim::hsd::tobj::ImageRef::Screen(n)) if n < 3 => Some(n),
        _ => None,
    }
}

/// The ticks' bytes, tick `t` at `t - 1`.
#[derive(Clone, Debug, Default)]
pub struct Screens {
    ticks: Vec<u8>,
    /// The ticks known from the first: every tick up to it.
    known: u64,
}

impl Screens {
    /// Tick `tick`'s byte ([`tick_of`]).
    pub fn record(&mut self, tick: u64, b: u8) {
        let Some(i) = tick.checked_sub(1).map(|i| i as usize) else {
            return;
        };
        if self.ticks.len() <= i {
            self.ticks.resize(i + 1, 0);
        }
        self.ticks[i] = b | KNOWN;
        while self
            .ticks
            .get(self.known as usize)
            .is_some_and(|b| b & KNOWN != 0)
        {
            self.known += 1;
        }
    }

    /// The ticks known from the first.
    pub fn known(&self) -> u64 {
        self.known
    }

    fn at(&self, t: u64) -> u8 {
        self.ticks[(t - 1) as usize]
    }

    /// The last tick before `before` that copied screen `x`.
    fn last_copy(&self, x: u8, before: u64) -> Option<u64> {
        (1..before).rev().find(|&t| self.at(t) & (1 << x) != 0)
    }

    /// Whether the straight run still holds screen `x`'s copy as tick `a` draws: copied before,
    /// with no gap longer than [`melee_gpu::COPY_KEPT_FOR`] drawn frames between consecutive
    /// copies/showings from that copy through tick `a`.
    fn alive(&self, x: u8, a: u64) -> bool {
        // Count the previous copy/sample's own drawn frame as 1 even if tick `a` itself is
        // undrawn: after COPY_KEPT_FOR drawn frames following that copy/sample, `Renderer::evict`
        // has already dropped it before tick `a` begins.
        let mut frames = 1u64;
        for t in (1..a).rev() {
            if frames > melee_gpu::COPY_KEPT_FOR {
                return false;
            }
            let b = self.at(t);
            if b & (1 << x) != 0 {
                return true;
            }
            if b & DREW != 0 {
                if b >> SHOWN_SHIFT & 3 == x + 1 {
                    frames = 1;
                } else {
                    frames += 1;
                }
            }
        }
        false
    }

    /// The screens the straight run no longer holds as tick `a` draws, as a mask.
    pub fn dead(&self, a: u64) -> u8 {
        (0..3)
            .filter(|&x| !self.alive(x, a))
            .fold(0, |m, x| m | 1 << x)
    }

    /// The stretches of ticks a seek to `target` draws (every tick up to `target` known), in
    /// order and apart, the last ending at `target`.
    pub fn plan(&self, target: u64) -> Vec<(u64, u64)> {
        let mut drawn = std::collections::BTreeSet::new();
        let mut seen = std::collections::BTreeSet::new();
        let lo = target.saturating_sub(WARM_FRAMES - 1).max(1);
        self.stretch(lo, target, &FEEDS, &mut drawn, &mut seen);
        let mut out: Vec<(u64, u64)> = Vec::new();
        for t in drawn {
            match out.last_mut() {
                Some(last) if last.1 + 1 == t => last.1 = t,
                _ => out.push((t, t)),
            }
        }
        out
    }

    /// The drawn frames copying screen `x` one after another back from tick `hi`, no further
    /// than `floor`: how many, and the tick the run reaches.
    fn run(&self, x: u8, hi: u64, floor: u64) -> (u64, u64) {
        let (mut n, mut start) = (0, hi + 1);
        for t in (floor.max(1)..=hi).rev() {
            let b = self.at(t);
            if b & DREW != 0 {
                if b & (1 << x) == 0 {
                    break;
                }
                n += 1;
            }
            start = t;
        }
        (n, start)
    }

    /// Ticks `lo` to `hi` drawn, and what their frames need: each feed shown in them or held
    /// after them (`after`), unless it's copied in every frame of the last [`HEAL`] (the
    /// stretch reaches back that far for a feed copied in all of its frames).
    fn stretch(
        &self,
        lo: u64,
        hi: u64,
        after: &[u8],
        drawn: &mut std::collections::BTreeSet<u64>,
        seen: &mut std::collections::BTreeSet<(u8, u64)>,
    ) {
        let mut lo = lo;
        for x in FEEDS {
            let (n, start) = self.run(x, hi, lo);
            if n > 0 && start <= lo {
                let heal = HEAL[usize::from(x)];
                lo = lo.min(self.run(x, hi, hi.saturating_sub(heal - 1)).1);
            }
        }
        drawn.extend(lo..=hi);
        for x in FEEDS {
            let healed = self.run(x, hi, lo).0 >= HEAL[usize::from(x)];
            let shown = (lo..=hi)
                .map(|t| self.at(t))
                .any(|b| b & DREW != 0 && b >> SHOWN_SHIFT & 3 == x + 1);
            if !healed && (shown || after.contains(&x)) {
                self.need(x, lo, drawn, seen);
            }
        }
    }

    /// Screen `x`'s copy as tick `a` draws, the straight run's.
    fn need(
        &self,
        x: u8,
        a: u64,
        drawn: &mut std::collections::BTreeSet<u64>,
        seen: &mut std::collections::BTreeSet<(u8, u64)>,
    ) {
        if !self.alive(x, a) {
            return;
        }
        let Some(c) = self.last_copy(x, a) else {
            return;
        };
        if seen.insert((x, c)) {
            let lo = c.saturating_sub(WARM_FRAMES - 1).max(1);
            self.stretch(lo, c, &[x], drawn, seen);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tick's byte: drew, the screens copied, the screen shown.
    fn b(copies: u8, shown: Option<u8>) -> u8 {
        KNOWN | DREW | copies | shown.map_or(0, |n| (n + 1) << SHOWN_SHIFT)
    }

    fn screens(ticks: &[u8]) -> Screens {
        let mut s = Screens::default();
        for (i, &t) in ticks.iter().enumerate() {
            s.record(i as u64 + 1, t);
        }
        s
    }

    #[test]
    fn the_ticks_known_run_from_the_first() {
        let mut s = Screens::default();
        s.record(2, b(1, None));
        assert_eq!(s.known(), 0);
        s.record(1, b(1, None));
        assert_eq!(s.known(), 2);
        s.record(4, b(1, None));
        assert_eq!(s.known(), 2);
    }

    #[test]
    fn a_seek_draws_the_last_frames_and_the_copies_they_show() {
        // The text copied and shown throughout: the last 10 frames alone.
        let s = screens(&vec![b(1, Some(0)); 400]);
        assert_eq!(s.plan(300), vec![(291, 300)]);
        // The feed copied every frame from 100 to 200 and shown, then frozen (shown, not copied)
        // to 400: its last copy's frame with the 9 before.
        let mut t = vec![b(1, Some(0)); 400];
        for (i, x) in t.iter_mut().enumerate() {
            let tick = i + 1;
            if (100..=200).contains(&tick) {
                *x = b(0b011, Some(1));
            } else if tick > 200 {
                *x = b(1, Some(1));
            }
        }
        let s = screens(&t);
        assert_eq!(s.plan(300), vec![(191, 200), (291, 300)]);
        // Copied in the last 10 frames: healed.
        assert_eq!(s.plan(150), vec![(141, 150)]);
        // Its first frame shows the feed before its first copy (none: nothing needed).
        assert_eq!(s.plan(105), vec![(96, 105)]);
        // The feed unused past COPY_KEPT_FOR frames is gone: nothing needed, and it's dead.
        let mut t = vec![b(1, Some(0)); 600];
        for x in &mut t[99..200] {
            *x = b(0b011, Some(1));
        }
        let s = screens(&t);
        assert_eq!(s.plan(500), vec![(491, 500)]);
        assert_eq!(s.dead(500) & 0b010, 0b010);
        assert_eq!(s.dead(250) & 0b010, 0);
        assert_eq!(s.dead(500) & 0b100, 0b100, "never copied");
        assert_eq!(s.dead(500) & 1, 0);
        // The zoomed view copied every frame: its last 15 drawn.
        let mut t = vec![b(1, Some(0)); 400];
        for x in &mut t[99..300] {
            *x = b(0b101, Some(2));
        }
        let s = screens(&t);
        assert_eq!(s.plan(250), vec![(236, 250)]);
        // Its run starting 11 frames back: from its start, with nothing before (never copied).
        assert_eq!(s.plan(110), vec![(100, 110)]);
    }

    #[test]
    fn evicted_copy_is_not_resurrected_by_later_showing() {
        // Screen 1 is copied at tick 10, then untouched for COPY_KEPT_FOR + 10 drawn frames so it
        // is evicted, then shown again at tick 150. At tick 155 it must still be reported dead.
        let mut t = vec![b(1, Some(0)); 200];
        t[9] = b(0b011, Some(1));
        t[149] = b(1, Some(1));
        let s = screens(&t);
        assert_eq!(
            s.dead(155) & 0b010,
            0b010,
            "showing an evicted screen must not resurrect it"
        );

        // Undrawn stretch boundary: copied at tick 10, drawn ticks 11..=130 (120 frames), undrawn
        // tick 131 -> copy is already dead at tick 131 even though 131 itself did not draw.
        let mut u = vec![b(1, Some(0)); 150];
        u[9] = b(0b011, Some(1));
        u[130] = KNOWN; // tick 131 undrawn
        let s2 = screens(&u);
        assert_eq!(s2.dead(130) & 0b010, 0, "still alive at drawn tick 130");
        assert_eq!(
            s2.dead(131) & 0b010,
            0b010,
            "must be dead at undrawn tick 131 after COPY_KEPT_FOR drawn frames"
        );
    }
}
