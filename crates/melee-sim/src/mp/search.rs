//! Segment searches: the nearest floor, ceiling or wall a moving point crosses, over every
//! joint near enough, and the line intersections they're built on.

use gekko_fp as fp;

use super::{
    CEILING, FLOOR, GROUP_CEILING, GROUP_DYNAMIC, GROUP_FLOOR, GROUP_LEFT_WALL, GROUP_RIGHT_WALL,
    Geometry, JOINT_MOVING, JOINT_TOO_FAR, Kinds, LEFT_WALL, LINE_EMPTY, LINE_ENABLED, LINE_LEDGE,
    RIGHT_WALL, probe::remap,
};
use crate::fpu::{copy, mem, reg};
use crate::math;
use crate::vec::Vec3;

/// A surface a segment crosses: where, which line, its surface flags and unit normal.
#[derive(Clone, Copy, Debug, PartialEq, melee_derive::StateEq)]
pub struct Hit {
    pub pos: Vec3,
    pub line: i32,
    pub flags: u32,
    pub normal: Vec3,
}

/// C's `ABS`: `x < 0 ? -x : x`.
#[inline(always)]
fn abs(x: f64) -> f64 {
    if x < 0.0 { fp::fneg(x) } else { x }
}

/// True iff all four single-precision floats are finite with `|x| < 2^20` (1_048_576.0).
#[inline(always)]
fn all4_in_box_range_f32(a: f32, b: f32, c: f32, d: f32) -> bool {
    const ABS_MASK: u32 = 0x7FFF_FFFF;
    const LIMIT: u32 = 0x4980_0000; // 1_048_576.0_f32.to_bits()
    let m = (a.to_bits() & ABS_MASK)
        .max(b.to_bits() & ABS_MASK)
        .max((c.to_bits() & ABS_MASK).max(d.to_bits() & ABS_MASK));
    m < LIMIT
}

/// Where segment b crosses line a, a's direction deciding which side is solid,
/// `mpLineIntersection`: b must start on or above a (within 0.1) and end on or below it.
/// The point clamps to a's ends.
#[allow(clippy::too_many_arguments)]
fn intersect(
    a0x: f64,
    a0y: f64,
    a1x: f64,
    a1y: f64,
    b0x: f64,
    b0y: f64,
    b1x: f64,
    b1y: f64,
) -> Option<(f32, f32)> {
    intersect_r5(a0x, a0y, a1x, a1y, b0x, b0y, b1x, b1y, &mut false)
}

/// [`intersect`], also setting `r5` to what the original leaves in that register: its flag
/// for b ending just above a (within 0.1), cleared on entry and set only where b's end is
/// measured, so a return before that leaves it clear.
#[allow(clippy::too_many_arguments)]
fn intersect_r5(
    a0x: f64,
    a0y: f64,
    a1x: f64,
    a1y: f64,
    b0x: f64,
    b0y: f64,
    b1x: f64,
    b1y: f64,
    r5: &mut bool,
) -> Option<(f32, f32)> {
    #[cfg(target_arch = "x86_64")]
    if fp::hw_fma_fast() {
        // SAFETY: `hw_fma_fast()` verifies AVX2 + FMA3 and `FpMode::Hardware`.
        return unsafe { intersect_r5_hw(a0x, a0y, a1x, a1y, b0x, b0y, b1x, b1y, r5) };
    }
    *r5 = false;
    if a0x <= a1x {
        if (b0x < a0x && b1x < a0x) || (a1x < b0x && a1x < b1x) {
            return None;
        }
    } else if (b0x < a1x && b1x < a1x) || (a0x < b0x && a0x < b1x) {
        return None;
    }
    if a0y <= a1y {
        if (b0y < a0y && b1y < a0y) || (a1y < b0y && a1y < b1y) {
            return None;
        }
    } else if (b0y < a1y && b1y < a1y) || (a0y < b0y && a0y < b1y) {
        return None;
    }
    let mut b1_below_a = false;
    let mut b2_above_a = false;
    let ah = fp::fsubs(a1y, a0y);
    let d0x = fp::fsubs(b0x, a0x);
    let aw = fp::fsubs(a1x, a0x);
    let d0y = fp::fsubs(b0y, a0y);
    let hs_b0_a = fp::fmsub(aw, d0y, fp::fmul(ah, d0x));
    if hs_b0_a < 0.0 {
        if hs_b0_a < -0.1 {
            return None;
        }
        b1_below_a = true;
    }
    let d1x = fp::fsubs(b1x, a1x);
    let d1y = fp::fsubs(b1y, a1y);
    let hs_b1_a = fp::fmsub(aw, d1y, fp::fmul(ah, d1x));
    if hs_b1_a > 0.0 {
        if hs_b1_a > 0.1 {
            return None;
        }
        b2_above_a = true;
        *r5 = true;
    }
    if hs_b0_a == 0.0 && hs_b1_a == 0.0 {
        return None;
    }
    let det = fp::fmsub(d0x, d1y, fp::fmul(d0y, d1x));
    if det < hs_b0_a {
        if det < hs_b1_a {
            return None;
        }
    } else if det > hs_b0_a && det > hs_b1_a {
        return None;
    }
    let bw = fp::fsubs(b1x, b0x);
    let bh = fp::fsubs(b1y, b0y);
    if (bw == 0.0 && bh == 0.0) || (b1_below_a && b2_above_a) || (hs_b0_a >= 0.0 && b2_above_a) {
        return None;
    }
    let area = fp::fmsub(bw, ah, fp::fmul(bh, aw));
    if !(abs(area) > f64::from(0.0001_f32)) {
        return None;
    }
    let t = fp::fdiv(fp::fmsub(bw, d0y, fp::fmul(bh, d0x)), area);
    Some(if t > 0.0 {
        if t < 1.0 {
            (
                mem(fp::frsp(fp::fmadd(aw, t, a0x))),
                mem(fp::frsp(fp::fmadd(ah, t, a0y))),
            )
        } else {
            (mem(a1x), mem(a1y))
        }
    } else {
        (mem(a0x), mem(a0y))
    })
}

/// [`intersect`] for floats from memory, `mpLineIntersection`.
#[doc(alias = "mpLineIntersection")]
#[allow(clippy::too_many_arguments)]
pub fn line_intersection(
    a0x: f32,
    a0y: f32,
    a1x: f32,
    a1y: f32,
    b0x: f32,
    b0y: f32,
    b1x: f32,
    b1y: f32,
) -> Option<(f32, f32)> {
    intersect(
        reg(a0x),
        reg(a0y),
        reg(a1x),
        reg(a1y),
        reg(b0x),
        reg(b0y),
        reg(b1x),
        reg(b1y),
    )
}

/// Where segment b crosses horizontal line a (at height a0y): b must head down through it
/// (within 0.0001), crossing within 0.1 of its ends, which it clamps to.
#[allow(clippy::too_many_arguments)]
fn intersect_h(
    a0x: f64,
    a0y: f64,
    a1x: f64,
    b0x: f64,
    b0y: f64,
    b1x: f64,
    b1y: f64,
) -> Option<(f32, f32)> {
    #[cfg(target_arch = "x86_64")]
    if fp::hw_fma_fast() {
        // SAFETY: `hw_fma_fast()` verifies AVX2 + FMA3 and `FpMode::Hardware`.
        return unsafe { intersect_h_hw(a0x, a0y, a1x, b0x, b0y, b1x, b1y) };
    }
    let (min_ax, max_ax);
    if a0x < a1x {
        if (b0x < a0x && b1x < a0x) || (a1x < b0x && a1x < b1x) {
            return None;
        }
        if fp::fsubs(b0y, a0y) < -0.0001 || fp::fsubs(b1y, a0y) > 0.0001 {
            return None;
        }
        min_ax = a0x;
        max_ax = a1x;
    } else {
        if (b0x < a1x && b1x < a1x) || (a0x < b0x && a0x < b1x) {
            return None;
        }
        if fp::fsubs(b1y, a0y) < -0.0001 || fp::fsubs(b0y, a0y) > 0.0001 {
            return None;
        }
        min_ax = a1x;
        max_ax = a0x;
    }
    let dby = fp::fsubs(b1y, b0y);
    let dbx = fp::fsubs(b1x, b0x);
    if abs(dby) < 0.0001 {
        return None;
    }
    let mut new_x = fp::fmadd(fp::fdiv(dbx, dby), fp::fsubs(a0y, b0y), b0x);
    let dx = fp::fsub(new_x, min_ax);
    if dx < 0.0 {
        if dx < -0.1 {
            return None;
        }
        new_x = min_ax;
    }
    if fp::fsub(new_x, max_ax) > 0.0 {
        if fp::fsub(new_x, max_ax) > 0.1 {
            return None;
        }
        new_x = max_ax;
    }
    Some((mem(fp::frsp(new_x)), mem(a0y)))
}

/// [`intersect_h`] for floats from memory, `mpLineIntersectionH`.
#[doc(alias = "mpLineIntersectionH")]
pub fn line_intersection_h(
    a0x: f32,
    a0y: f32,
    a1x: f32,
    b0x: f32,
    b0y: f32,
    b1x: f32,
    b1y: f32,
) -> Option<(f32, f32)> {
    intersect_h(
        reg(a0x),
        reg(a0y),
        reg(a1x),
        reg(b0x),
        reg(b0y),
        reg(b1x),
        reg(b1y),
    )
}

/// Where segment b crosses vertical line a (at a0x), likewise.
#[allow(clippy::too_many_arguments)]
fn intersect_v(
    a0x: f64,
    a0y: f64,
    a1y: f64,
    b0x: f64,
    b0y: f64,
    b1x: f64,
    b1y: f64,
) -> Option<(f32, f32)> {
    #[cfg(target_arch = "x86_64")]
    if fp::hw_fma_fast() {
        // SAFETY: `hw_fma_fast()` verifies AVX2 + FMA3 and `FpMode::Hardware`.
        return unsafe { intersect_v_hw(a0x, a0y, a1y, b0x, b0y, b1x, b1y) };
    }
    let (min_ay, max_ay);
    if a0y < a1y {
        if (b0y < a0y && b1y < a0y) || (a1y < b0y && a1y < b1y) {
            return None;
        }
        if fp::fsubs(b1x, a0x) < -0.0001 || fp::fsubs(b0x, a0x) > 0.0001 {
            return None;
        }
        min_ay = a0y;
        max_ay = a1y;
    } else {
        if (b0y < a1y && b1y < a1y) || (a0y < b0y && a0y < b1y) {
            return None;
        }
        if fp::fsubs(b0x, a0x) < -0.0001 || fp::fsubs(b1x, a0x) > 0.0001 {
            return None;
        }
        min_ay = a1y;
        max_ay = a0y;
    }
    let dby = fp::fsubs(b1y, b0y);
    let dbx = fp::fsubs(b1x, b0x);
    if abs(dbx) < 0.0001 {
        return None;
    }
    let mut new_y = fp::fmadd(fp::fdiv(dby, dbx), fp::fsubs(a0x, b0x), b0y);
    let dy = fp::fsub(new_y, min_ay);
    if dy < 0.0 {
        if dy < -0.1 {
            return None;
        }
        new_y = min_ay;
    }
    let dy = fp::fsub(new_y, max_ay);
    if dy > 0.0 {
        if dy > 0.1 {
            return None;
        }
        new_y = max_ay;
    }
    Some((mem(a0x), mem(fp::frsp(new_y))))
}

/// [`intersect_v`] for floats from memory, `mpLineIntersectionV`.
#[doc(alias = "mpLineIntersectionV")]
pub fn line_intersection_v(
    a0x: f32,
    a0y: f32,
    a1y: f32,
    b0x: f32,
    b0y: f32,
    b1x: f32,
    b1y: f32,
) -> Option<(f32, f32)> {
    intersect_v(
        reg(a0x),
        reg(a0y),
        reg(a1y),
        reg(b0x),
        reg(b0y),
        reg(b1x),
        reg(b1y),
    )
}

/// Which kind of surface a search looks for, with what differs between them.
#[derive(Clone, Copy, Debug, PartialEq, melee_derive::StateEq)]
enum Surface {
    Floor,
    Ceiling,
    LeftWall,
    RightWall,
}

impl Surface {
    fn kind(self) -> u32 {
        match self {
            Surface::Floor => FLOOR,
            Surface::Ceiling => CEILING,
            Surface::LeftWall => LEFT_WALL,
            Surface::RightWall => RIGHT_WALL,
        }
    }

    fn group(self) -> usize {
        match self {
            Surface::Floor => GROUP_FLOOR,
            Surface::Ceiling => GROUP_CEILING,
            Surface::LeftWall => GROUP_LEFT_WALL,
            Surface::RightWall => GROUP_RIGHT_WALL,
        }
    }

    /// The normal of an axis-aligned surface.
    fn flat_normal(self) -> Vec3 {
        match self {
            Surface::Floor => Vec3::new(0.0, 1.0, 0.0),
            Surface::Ceiling => Vec3::new(0.0, -1.0, 0.0),
            Surface::LeftWall => Vec3::new(-1.0, 0.0, 0.0),
            Surface::RightWall => Vec3::new(1.0, 0.0, 0.0),
        }
    }

    /// Whether the segment heads into an axis-aligned surface's solid side.
    fn heads_in(self, ax: f64, ay: f64, bx: f64, by: f64) -> bool {
        match self {
            Surface::Floor => ay >= by,
            Surface::Ceiling => ay <= by,
            Surface::LeftWall => ax <= bx,
            Surface::RightWall => ax >= bx,
        }
    }

    /// Where the segment crosses a line of this surface: a sloped line by the general
    /// intersection, an axis-aligned one (within 0.0001) by the horizontal or vertical one.
    #[allow(clippy::too_many_arguments)]
    fn cross(
        self,
        x0: f64,
        y0: f64,
        x1: f64,
        y1: f64,
        ax: f64,
        ay: f64,
        bx: f64,
        by: f64,
    ) -> Option<(f32, f32, bool)> {
        self.cross_r5(x0, y0, x1, y1, ax, ay, bx, by).0
    }

    /// [`Surface::cross`], with the general intersection's r5 flag when it ran
    /// ([`intersect_r5`]).
    #[allow(clippy::too_many_arguments)]
    fn cross_r5(
        self,
        x0: f64,
        y0: f64,
        x1: f64,
        y1: f64,
        ax: f64,
        ay: f64,
        bx: f64,
        by: f64,
    ) -> (Option<(f32, f32, bool)>, Option<bool>) {
        #[cfg(target_arch = "x86_64")]
        if fp::hw_fma_fast() {
            // SAFETY: `hw_fma_fast()` verifies AVX2 + FMA3 and `FpMode::Hardware`.
            return unsafe { self.cross_r5_hw(x0, y0, x1, y1, ax, ay, bx, by) };
        }
        let sloped = match self {
            Surface::Floor | Surface::Ceiling => abs(fp::fsubs(y0, y1)) > 0.0001,
            Surface::LeftWall | Surface::RightWall => abs(fp::fsubs(x0, x1)) > 0.0001,
        };
        if sloped {
            let mut r5 = false;
            let hit = intersect_r5(x0, y0, x1, y1, ax, ay, bx, by, &mut r5);
            return (hit.map(|(x, y)| (x, y, true)), Some(r5));
        }
        let hit = if self.heads_in(ax, ay, bx, by) {
            match self {
                Surface::Floor | Surface::Ceiling => intersect_h(x0, y0, x1, ax, ay, bx, by),
                Surface::LeftWall | Surface::RightWall => intersect_v(x0, y0, y1, ax, ay, bx, by),
            }
            .map(|(x, y)| (x, y, false))
        } else {
            None
        };
        (hit, None)
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2,fma")]
    #[allow(clippy::too_many_arguments)]
    unsafe fn cross_r5_hw(
        self,
        x0: f64,
        y0: f64,
        x1: f64,
        y1: f64,
        ax: f64,
        ay: f64,
        bx: f64,
        by: f64,
    ) -> (Option<(f32, f32, bool)>, Option<bool>) {
        let sloped = match self {
            Surface::Floor | Surface::Ceiling => {
                let d = fp::hw::fsubs(y0, y1);
                (if d < 0.0 { -d } else { d }) > 0.0001
            }
            Surface::LeftWall | Surface::RightWall => {
                let d = fp::hw::fsubs(x0, x1);
                (if d < 0.0 { -d } else { d }) > 0.0001
            }
        };
        if sloped {
            let mut r5 = false;
            // SAFETY: caller ensures AVX2 + FMA3 and `FpMode::Hardware`.
            let hit = unsafe { intersect_r5_hw(x0, y0, x1, y1, ax, ay, bx, by, &mut r5) };
            return (hit.map(|(x, y)| (x, y, true)), Some(r5));
        }
        let hit = if self.heads_in(ax, ay, bx, by) {
            // SAFETY: caller ensures AVX2 + FMA3 and `FpMode::Hardware`.
            unsafe {
                match self {
                    Surface::Floor | Surface::Ceiling => intersect_h_hw(x0, y0, x1, ax, ay, bx, by),
                    Surface::LeftWall | Surface::RightWall => {
                        intersect_v_hw(x0, y0, y1, ax, ay, bx, by)
                    }
                }
            }
            .map(|(x, y)| (x, y, false))
        } else {
            None
        };
        (hit, None)
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[allow(clippy::too_many_arguments)]
unsafe fn intersect_r5_hw(
    a0x: f64,
    a0y: f64,
    a1x: f64,
    a1y: f64,
    b0x: f64,
    b0y: f64,
    b1x: f64,
    b1y: f64,
    r5: &mut bool,
) -> Option<(f32, f32)> {
    *r5 = false;
    if a0x <= a1x {
        if (b0x < a0x && b1x < a0x) || (a1x < b0x && a1x < b1x) {
            return None;
        }
    } else if (b0x < a1x && b1x < a1x) || (a0x < b0x && a0x < b1x) {
        return None;
    }
    if a0y <= a1y {
        if (b0y < a0y && b1y < a0y) || (a1y < b0y && a1y < b1y) {
            return None;
        }
    } else if (b0y < a1y && b1y < a1y) || (a0y < b0y && a0y < b1y) {
        return None;
    }
    let mut b1_below_a = false;
    let mut b2_above_a = false;
    let ah = fp::hw::fsubs(a1y, a0y);
    let d0x = fp::hw::fsubs(b0x, a0x);
    let aw = fp::hw::fsubs(a1x, a0x);
    let d0y = fp::hw::fsubs(b0y, a0y);
    let hs_b0_a = fp::hw::fmsub(aw, d0y, fp::hw::fmul(ah, d0x));
    if hs_b0_a < 0.0 {
        if hs_b0_a < -0.1 {
            return None;
        }
        b1_below_a = true;
    }
    let d1x = fp::hw::fsubs(b1x, a1x);
    let d1y = fp::hw::fsubs(b1y, a1y);
    let hs_b1_a = fp::hw::fmsub(aw, d1y, fp::hw::fmul(ah, d1x));
    if hs_b1_a > 0.0 {
        if hs_b1_a > 0.1 {
            return None;
        }
        b2_above_a = true;
        *r5 = true;
    }
    if hs_b0_a == 0.0 && hs_b1_a == 0.0 {
        return None;
    }
    let det = fp::hw::fmsub(d0x, d1y, fp::hw::fmul(d0y, d1x));
    if det < hs_b0_a {
        if det < hs_b1_a {
            return None;
        }
    } else if det > hs_b0_a && det > hs_b1_a {
        return None;
    }
    let bw = fp::hw::fsubs(b1x, b0x);
    let bh = fp::hw::fsubs(b1y, b0y);
    if (bw == 0.0 && bh == 0.0) || (b1_below_a && b2_above_a) || (hs_b0_a >= 0.0 && b2_above_a) {
        return None;
    }
    let area = fp::hw::fmsub(bw, ah, fp::hw::fmul(bh, aw));
    let abs_area = if area < 0.0 { -area } else { area };
    if !(abs_area > f64::from(0.0001_f32)) {
        return None;
    }
    let t = fp::hw::fdiv(fp::hw::fmsub(bw, d0y, fp::hw::fmul(bh, d0x)), area);
    Some(if t > 0.0 {
        if t < 1.0 {
            (
                fp::hw::mem_single_hw(fp::hw::frsp(fp::hw::fmadd(aw, t, a0x))),
                fp::hw::mem_single_hw(fp::hw::frsp(fp::hw::fmadd(ah, t, a0y))),
            )
        } else {
            (fp::hw::mem_single_hw(a1x), fp::hw::mem_single_hw(a1y))
        }
    } else {
        (fp::hw::mem_single_hw(a0x), fp::hw::mem_single_hw(a0y))
    })
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[allow(clippy::too_many_arguments)]
unsafe fn intersect_h_hw(
    a0x: f64,
    a0y: f64,
    a1x: f64,
    b0x: f64,
    b0y: f64,
    b1x: f64,
    b1y: f64,
) -> Option<(f32, f32)> {
    let (min_ax, max_ax);
    if a0x < a1x {
        if (b0x < a0x && b1x < a0x) || (a1x < b0x && a1x < b1x) {
            return None;
        }
        if fp::hw::fsubs(b0y, a0y) < -0.0001 || fp::hw::fsubs(b1y, a0y) > 0.0001 {
            return None;
        }
        min_ax = a0x;
        max_ax = a1x;
    } else {
        if (b0x < a1x && b1x < a1x) || (a0x < b0x && a0x < b1x) {
            return None;
        }
        if fp::hw::fsubs(b1y, a0y) < -0.0001 || fp::hw::fsubs(b0y, a0y) > 0.0001 {
            return None;
        }
        min_ax = a1x;
        max_ax = a0x;
    }
    let dby = fp::hw::fsubs(b1y, b0y);
    let dbx = fp::hw::fsubs(b1x, b0x);
    if (if dby < 0.0 { -dby } else { dby }) < 0.0001 {
        return None;
    }
    let mut new_x = fp::hw::fmadd(fp::hw::fdiv(dbx, dby), fp::hw::fsubs(a0y, b0y), b0x);
    let dx = fp::hw::fsub(new_x, min_ax);
    if dx < 0.0 {
        if dx < -0.1 {
            return None;
        }
        new_x = min_ax;
    }
    let dx_hi = fp::hw::fsub(new_x, max_ax);
    if dx_hi > 0.0 {
        if dx_hi > 0.1 {
            return None;
        }
        new_x = max_ax;
    }
    Some((
        fp::hw::mem_single_hw(fp::hw::frsp(new_x)),
        fp::hw::mem_single_hw(a0y),
    ))
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[allow(clippy::too_many_arguments)]
unsafe fn intersect_v_hw(
    a0x: f64,
    a0y: f64,
    a1y: f64,
    b0x: f64,
    b0y: f64,
    b1x: f64,
    b1y: f64,
) -> Option<(f32, f32)> {
    let (min_ay, max_ay);
    if a0y < a1y {
        if (b0y < a0y && b1y < a0y) || (a1y < b0y && a1y < b1y) {
            return None;
        }
        if fp::hw::fsubs(b1x, a0x) < -0.0001 || fp::hw::fsubs(b0x, a0x) > 0.0001 {
            return None;
        }
        min_ay = a0y;
        max_ay = a1y;
    } else {
        if (b0y < a1y && b1y < a1y) || (a0y < b0y && a0y < b1y) {
            return None;
        }
        if fp::hw::fsubs(b0x, a0x) < -0.0001 || fp::hw::fsubs(b1x, a0x) > 0.0001 {
            return None;
        }
        min_ay = a1y;
        max_ay = a0y;
    }
    let dby = fp::hw::fsubs(b1y, b0y);
    let dbx = fp::hw::fsubs(b1x, b0x);
    if (if dbx < 0.0 { -dbx } else { dbx }) < 0.0001 {
        return None;
    }
    let mut new_y = fp::hw::fmadd(fp::hw::fdiv(dby, dbx), fp::hw::fsubs(a0x, b0x), b0y);
    let dy = fp::hw::fsub(new_y, min_ay);
    if dy < 0.0 {
        if dy < -0.1 {
            return None;
        }
        new_y = min_ay;
    }
    let dy = fp::hw::fsub(new_y, max_ay);
    if dy > 0.0 {
        if dy > 0.1 {
            return None;
        }
        new_y = max_ay;
    }
    Some((
        fp::hw::mem_single_hw(a0x),
        fp::hw::mem_single_hw(fp::hw::frsp(new_y)),
    ))
}

/// [`Geometry::extended_ends`] of a line from `a` to `b`, extended where it has a line before
/// (`has_prev`) or after (`has_next`).
fn extend_ends(
    a: (f32, f32),
    b: (f32, f32),
    has_prev: bool,
    has_next: bool,
) -> (f32, f32, f32, f32) {
    let (mut x0, mut y0, mut x1, mut y1) = (reg(a.0), reg(a.1), reg(b.0), reg(b.1));
    let length = |x0: f64, y0: f64, x1: f64, y1: f64| {
        let dx = fp::fsubs(x0, x1);
        let dy = fp::fsubs(y0, y1);
        reg(math::sqrt(mem(fp::fadds(
            fp::fmuls(dx, dx),
            fp::fmuls(dy, dy),
        ))))
    };
    let mut distance = None;
    if has_prev {
        let d = length(x0, y0, x1, y1);
        let (dx, dy) = (fp::fsubs(x0, x1), fp::fsubs(y0, y1));
        if d > f64::from(0.001_f32) {
            x0 = fp::fadds(x0, fp::fdivs(dx, d));
            y0 = fp::fadds(y0, fp::fdivs(dy, d));
        }
        distance = Some(d);
    }
    if has_next {
        let d = distance.unwrap_or_else(|| length(x0, y0, x1, y1));
        if d > f64::from(0.001_f32) {
            x1 = fp::fadds(x1, fp::fdivs(fp::fsubs(x1, x0), d));
            y1 = fp::fadds(y1, fp::fdivs(fp::fsubs(y1, y0), d));
        }
    }
    (mem(x0), mem(y0), mem(x1), mem(y1))
}

/// Prevalidated query box for [`Geometry::search_impl`] so floors and ceilings too far from the
/// segment to cross skip [`extend_ends`] without re-validating the query bounds per candidate.
/// Both of [`Surface::cross_r5`]'s tests reject a line wholly beside the segment on either axis
/// (by more than 0.0001 for a level line's height). The extension moves the first end by a unit
/// and the second by `(length + 1) / length` units (its direction measured from the first end
/// already moved: up to a thousand units for the shortest lines), so only lines at least a unit
/// long are passed over, by a box four units wider each way, safe whatever the rounding. Never
/// constructed or true for coordinates that aren't finite.
#[derive(Clone, Copy)]
struct QueryBox {
    seg: [f64; 4],
    old_x: f64,
    old_y: f64,
    bx: f64,
    by: f64,
    yo: f64,
}

impl QueryBox {
    const MARGIN: f64 = 4.0;
    const UNEXTENDED_MARGIN: f64 = 0.5;
    #[cfg(test)]
    const MAX_COORD: f64 = 1_048_576.0; // 2^20: keeps f32/fadds rounding well inside MARGIN

    #[inline]
    fn new(ax: f32, ay: f32, bx: f32, by: f32, y_offset: f32) -> Option<Self> {
        if !all4_in_box_range_f32(ax, ay, bx, by)
            || (y_offset.to_bits() & 0x7FFF_FFFF) >= 0x4980_0000
        {
            return None;
        }
        let [ax, ay, bx, by, yo] = [ax, ay, bx, by, y_offset].map(f64::from);
        let (seg_x0, seg_x1) = if ax < bx { (ax, bx) } else { (bx, ax) };
        let (seg_y0, seg_y1) = if ay < by { (ay, by) } else { (by, ay) };
        Some(Self {
            seg: [seg_x0, seg_x1, seg_y0, seg_y1],
            old_x: ax,
            old_y: ay,
            bx,
            by,
            yo,
        })
    }

    #[inline]
    fn misses(&self, x0: f32, y0: f32, x1: f32, y1: f32) -> bool {
        if !all4_in_box_range_f32(x0, y0, x1, y1) {
            return false;
        }
        let (x0, y0, x1, y1) = (f64::from(x0), f64::from(y0), f64::from(x1), f64::from(y1));
        let (dx, dy) = (x1 - x0, y1 - y0);
        if dx * dx + dy * dy < 1.0 {
            return false;
        }
        let (lo_x, hi_x) = if x0 < x1 { (x0, x1) } else { (x1, x0) };
        let (lo_y, hi_y) = if y0 < y1 { (y0, y1) } else { (y1, y0) };
        hi_x + Self::MARGIN < self.seg[0]
            || lo_x - Self::MARGIN > self.seg[1]
            || hi_y + self.yo + Self::MARGIN < self.seg[2]
            || lo_y + self.yo - Self::MARGIN > self.seg[3]
    }

    /// Bounding-box reject for unextended lines (walls in [`Geometry::search_impl`] and non-moving
    /// floors/walls in [`Geometry::search_remap`]).
    #[inline]
    fn misses_unextended(&self, x0: f32, y0: f32, x1: f32, y1: f32) -> bool {
        if !all4_in_box_range_f32(x0, y0, x1, y1) {
            return false;
        }
        let (x0, y0, x1, y1) = (f64::from(x0), f64::from(y0), f64::from(x1), f64::from(y1));
        let (lo_x, hi_x) = if x0 < x1 { (x0, x1) } else { (x1, x0) };
        let (lo_y, hi_y) = if y0 < y1 { (y0, y1) } else { (y1, y0) };
        hi_x + Self::UNEXTENDED_MARGIN < self.seg[0]
            || lo_x - Self::UNEXTENDED_MARGIN > self.seg[1]
            || hi_y + self.yo + Self::UNEXTENDED_MARGIN < self.seg[2]
            || lo_y + self.yo - Self::UNEXTENDED_MARGIN > self.seg[3]
    }

    /// Conservative bounding-box reject for lines on moving joints in [`Geometry::search_remap`].
    ///
    /// When the line's previous segment length squared is at least `0.01`, [`remap`] always takes
    /// its normal `t in [0, 1]` branch, so the remapped start `(ax, ay)` lies in the convex hull
    /// of `(old_x + (x0 - p0.x), old_y + (y0 - p0.y))` and `(old_x + (x1 - p1.x), old_y + (y1 - p1.y))`
    /// plus rounding and (for ceilings) `extend_ends` shift (`<= 2.0` when `cur_len^2 >= 1.0`).
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn misses_moving(
        &self,
        ax0: f32,
        ay0: f32,
        ax1: f32,
        ay1: f32,
        p0x: f32,
        p0y: f32,
        p1x: f32,
        p1y: f32,
        extended: bool,
    ) -> bool {
        if !all4_in_box_range_f32(ax0, ay0, ax1, ay1) || !all4_in_box_range_f32(p0x, p0y, p1x, p1y)
        {
            return false;
        }
        let (bx0, by0, bx1, by1) = (
            f64::from(ax0),
            f64::from(ay0),
            f64::from(ax1),
            f64::from(ay1),
        );
        let (p0x, p0y, p1x, p1y) = (
            f64::from(p0x),
            f64::from(p0y),
            f64::from(p1x),
            f64::from(p1y),
        );
        let (pdx, pdy) = (p1x - p0x, p1y - p0y);
        if pdx * pdx + pdy * pdy < 0.01 {
            return false;
        }
        if extended {
            let (cdx, cdy) = (bx1 - bx0, by1 - by0);
            if cdx * cdx + cdy * cdy < 1.0 {
                return false;
            }
        }
        let e_pad = if extended { 2.5 } else { 0.5 };
        let rem_pad = e_pad + 2.0;
        let (lx_lo, lx_hi) = if bx0 < bx1 {
            (bx0 - e_pad, bx1 + e_pad)
        } else {
            (bx1 - e_pad, bx0 + e_pad)
        };
        let (ly_lo, ly_hi) = if by0 < by1 {
            (by0 + self.yo - e_pad, by1 + self.yo + e_pad)
        } else {
            (by1 + self.yo - e_pad, by0 + self.yo + e_pad)
        };
        let (dx0, dx1) = (bx0 - p0x, bx1 - p1x);
        let (dy0, dy1) = (by0 + self.yo - p0y, by1 + self.yo - p1y);
        let rx_lo = self.old_x + dx0.min(dx1) - rem_pad;
        let rx_hi = self.old_x + dx0.max(dx1) + rem_pad;
        let ry_lo = self.old_y + dy0.min(dy1) - rem_pad;
        let ry_hi = self.old_y + dy0.max(dy1) + rem_pad;
        let sx_lo = rx_lo.min(self.bx);
        let sx_hi = rx_hi.max(self.bx);
        let sy_lo = ry_lo.min(self.by);
        let sy_hi = ry_hi.max(self.by);
        sx_hi < lx_lo || sx_lo > lx_hi || sy_hi < ly_lo || sy_lo > ly_hi
    }
}

#[cfg(test)]
fn misses_box(x0: f32, y0: f32, x1: f32, y1: f32, y_offset: f32, seg: [f64; 4]) -> bool {
    let yo = f64::from(y_offset);
    if !seg
        .iter()
        .chain(&[yo])
        .all(|x| x.is_finite() && x.abs() < QueryBox::MAX_COORD)
    {
        return false;
    }
    QueryBox {
        seg,
        old_x: seg[0],
        old_y: seg[2],
        bx: seg[1],
        by: seg[3],
        yo,
    }
    .misses(x0, y0, x1, y1)
}

/// Precomputed bounds for [`Geometry::sweep`] so wall vertices whose remapped-to-current
/// segment cannot overlap `c–d` skip [`remap`].
struct SweepBox {
    cd: [f64; 4],
    disp: [f64; 4],
}

impl SweepBox {
    const MAX_COORD: f64 = 1_048_576.0;
    const MARGIN: f64 = 4.0;

    #[allow(clippy::too_many_arguments)]
    fn new(ax: f64, ay: f64, bx: f64, by: f64, cx: f64, cy: f64, dx: f64, dy: f64) -> Option<Self> {
        if ![ax, ay, bx, by, cx, cy, dx, dy]
            .iter()
            .all(|v| v.is_finite() && v.abs() < Self::MAX_COORD)
        {
            return None;
        }
        let d0x = cx - ax;
        let d0y = cy - ay;
        let d1x = dx - bx;
        let d1y = dy - by;
        // Covers `remap`'s degenerate (`abs <= 0.0001`) branch: `px + (cx - ax) + (dx - ax)`.
        let d2x = d0x + (dx - ax);
        let d2y = d0y + (dy - ay);
        Some(Self {
            cd: [cx.min(dx), cx.max(dx), cy.min(dy), cy.max(dy)],
            disp: [
                d0x.min(d1x).min(d2x),
                d0x.max(d1x).max(d2x),
                d0y.min(d1y).min(d2y),
                d0y.max(d1y).max(d2y),
            ],
        })
    }

    #[inline]
    fn misses(&self, x0: f32, y0: f32, x1: f32, y1: f32) -> bool {
        if !all4_in_box_range_f32(x0, y0, x1, y1) {
            return false;
        }
        let (x0, y0, x1, y1) = (f64::from(x0), f64::from(y0), f64::from(x1), f64::from(y1));
        let rx_lo = x1 + self.disp[0] - Self::MARGIN;
        let rx_hi = x1 + self.disp[1] + Self::MARGIN;
        let ry_lo = y1 + self.disp[2] - Self::MARGIN;
        let ry_hi = y1 + self.disp[3] + Self::MARGIN;
        let seg_x_lo = x0.min(rx_lo);
        let seg_x_hi = x0.max(rx_hi);
        let seg_y_lo = y0.min(ry_lo);
        let seg_y_hi = y0.max(ry_hi);
        seg_x_hi < self.cd[0]
            || seg_x_lo > self.cd[1]
            || seg_y_hi < self.cd[2]
            || seg_y_lo > self.cd[3]
    }
}

/// What `mpCheckFloor` leaves in r5, which a computer player's DI with no knockback reads
/// (the stale-register rule, docs/engine.md). The last line it tests (one its joint, skip,
/// filter and flag checks let through) decides it: the pointer it passed `mpLib_8004ED5C`
/// for that line's ends, which nothing after changes for a level line, or the flag
/// `mpLineIntersection` leaves for a sloped one. With no line tested it is its caller's r5,
/// the flags pointer the caller passed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FloorR5 {
    /// No line tested: the caller's flags pointer.
    Entry,
    /// A level line last: the slot in its own frame, `r1 + 0x44` under its 0xF0-byte frame.
    OwnSlot,
    /// A sloped line last: [`intersect_r5`]'s flag.
    Flag(bool),
}

/// The live, non-empty lines of a kind a search visits.
fn searchable(flags: u32, kind: u32) -> bool {
    flags & kind != 0 && flags & LINE_ENABLED != 0 && flags & LINE_EMPTY == 0
}

impl<K: Kinds> Geometry<K> {
    /// The joints a search visits, in list order: near enough, not skipped, and the only one
    /// asked for if any.
    fn searched_joints(
        &self,
        joint_skip: i32,
        joint_only: i32,
    ) -> impl Iterator<Item = usize> + '_ {
        self.joint_list().filter(move |&j| {
            self.joints[j].flags & JOINT_TOO_FAR == 0
                && joint_skip != j as i32
                && (joint_only == -1 || joint_only == j as i32)
        })
    }

    /// A joint's lines of one group, then its dynamic lines.
    fn group_then_dynamic(&self, joint: usize, group: usize) -> impl Iterator<Item = usize> {
        self.group(joint, group)
            .chain(self.group(joint, GROUP_DYNAMIC))
    }

    /// A line's ends pushed one unit outward where it continues, `mpLib_8004ED5C`, so
    /// searches don't slip through the seams between floors.
    #[doc(alias = "mpLib_8004ED5C")]
    pub fn extended_ends(&self, line_id: i32) -> (f32, f32, f32, f32) {
        let line = &self.lines[line_id as usize];
        let (a, b) = (
            self.vertices[line.v0 as usize].pos,
            self.vertices[line.v1 as usize].pos,
        );
        extend_ends(
            (a.x, a.y),
            (b.x, b.y),
            self.prev_of(line) != -1,
            self.next_of(line) != -1,
        )
    }

    /// A floor's or ceiling's ends as [`Self::search_r5`] tests them: extended, a floor's
    /// raised by `y_offset`, reusing already-loaded vertices and continuation flags.
    #[inline]
    fn tested_ends_from(
        surface: Surface,
        a: (f32, f32),
        b: (f32, f32),
        has_prev: bool,
        has_next: bool,
        y_offset: f32,
    ) -> (f64, f64, f64, f64) {
        let (x0, y0, x1, y1) = extend_ends(a, b, has_prev, has_next);
        match surface {
            Surface::Floor => {
                let y0 = mem(fp::fadds(reg(y0), reg(y_offset)));
                let y1 = mem(fp::fadds(reg(y1), reg(y_offset)));
                (reg(x0), reg(y0), reg(x1), reg(y1))
            }
            _ => (reg(x0), reg(y0), reg(x1), reg(y1)),
        }
    }

    /// A floor's or ceiling's ends as [`Self::search_r5`] tests them: extended, a floor's
    /// raised by `y_offset`.
    fn tested_ends(&self, surface: Surface, id: i32, y_offset: f32) -> (f64, f64, f64, f64) {
        let line = &self.lines[id as usize];
        let (a, b) = (
            self.vertices[line.v0 as usize].pos,
            self.vertices[line.v1 as usize].pos,
        );
        Self::tested_ends_from(
            surface,
            (a.x, a.y),
            (b.x, b.y),
            self.prev_of(line) != -1,
            self.next_of(line) != -1,
            y_offset,
        )
    }

    /// The search all four static surface checks share: the hit nearest the segment's start
    /// (a, b) among the lines of `surface`. Floors and ceilings use their extended ends
    /// (floors raised by `y_offset`); walls their vertices.
    #[allow(clippy::too_many_arguments)]
    fn search(
        &mut self,
        surface: Surface,
        segment: (f32, f32, f32, f32),
        y_offset: f32,
        line_skip: i32,
        joint_skip: i32,
        joint_only: i32,
        filter: Option<&mut dyn FnMut(i32) -> bool>,
    ) -> Option<Hit> {
        self.search_impl::<false>(
            surface, segment, y_offset, line_skip, joint_skip, joint_only, filter,
        )
        .0
    }

    /// [`Self::search`], with the r5 its last tested line leaves, as `mpCheckFloor`'s machine
    /// code leaves it ([`FloorR5`]).
    #[allow(clippy::too_many_arguments)]
    fn search_r5(
        &mut self,
        surface: Surface,
        segment: (f32, f32, f32, f32),
        y_offset: f32,
        line_skip: i32,
        joint_skip: i32,
        joint_only: i32,
        filter: Option<&mut dyn FnMut(i32) -> bool>,
    ) -> (Option<Hit>, FloorR5) {
        self.search_impl::<true>(
            surface, segment, y_offset, line_skip, joint_skip, joint_only, filter,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn search_impl<const NEED_R5: bool>(
        &mut self,
        surface: Surface,
        (ax, ay, bx, by): (f32, f32, f32, f32),
        y_offset: f32,
        line_skip: i32,
        joint_skip: i32,
        joint_only: i32,
        mut filter: Option<&mut dyn FnMut(i32) -> bool>,
    ) -> (Option<Hit>, FloorR5) {
        let mut r5 = FloorR5::Entry;
        let already_checked = self.checked_bounding;
        if !already_checked {
            self.check_bounding_segment(ax, ay, bx, by);
        }
        // Pre-validate the segment's box once so lines too far to cross skip extending their ends
        // (floors/ceilings) or crossing (walls when `NEED_R5` is false).
        let query_box = match surface {
            Surface::Floor => QueryBox::new(ax, ay, bx, by, y_offset),
            Surface::Ceiling => QueryBox::new(ax, ay, bx, by, 0.0),
            Surface::LeftWall | Surface::RightWall => {
                if !NEED_R5 {
                    QueryBox::new(ax, ay, bx, by, 0.0)
                } else {
                    None
                }
            }
        };
        let (ax, ay, bx, by) = (reg(ax), reg(ay), reg(bx), reg(by));
        let mut min_dist2 = f64::from(f32::MAX);
        let mut best = None;
        // The last line tested, when it was passed over: r5 is its test's, worked out after.
        let mut passed = None;
        for joint in self.searched_joints(joint_skip, joint_only) {
            for l in self.group_then_dynamic(joint, surface.group()) {
                let id = l as i32;
                if let Some(f) = filter.as_mut()
                    && !f(id)
                {
                    continue;
                }
                let line = &self.lines[l];
                if line_skip == id || !searchable(line.flags, surface.kind()) {
                    continue;
                }
                let (a, b) = (
                    self.vertices[line.v0 as usize].pos,
                    self.vertices[line.v1 as usize].pos,
                );
                let (x0, y0, x1, y1) = match surface {
                    Surface::Floor | Surface::Ceiling => {
                        if query_box.is_some_and(|q| q.misses(a.x, a.y, b.x, b.y)) {
                            if NEED_R5 {
                                passed = Some(id);
                            }
                            continue;
                        }
                        Self::tested_ends_from(
                            surface,
                            (a.x, a.y),
                            (b.x, b.y),
                            self.prev_of(line) != -1,
                            self.next_of(line) != -1,
                            y_offset,
                        )
                    }
                    Surface::LeftWall | Surface::RightWall => {
                        if !NEED_R5
                            && query_box.is_some_and(|q| q.misses_unextended(a.x, a.y, b.x, b.y))
                        {
                            continue;
                        }
                        (reg(a.x), reg(a.y), reg(b.x), reg(b.y))
                    }
                };
                if NEED_R5 {
                    passed = None;
                }
                let (crossed, flag) = surface.cross_r5(x0, y0, x1, y1, ax, ay, bx, by);
                if NEED_R5 {
                    r5 = flag.map_or(FloorR5::OwnSlot, FloorR5::Flag);
                }
                let Some((ix, iy, sloped)) = crossed else {
                    continue;
                };
                let dx = fp::fsubs(reg(ix), ax);
                let dy = fp::fsubs(reg(iy), ay);
                let dist2 = fp::fadds(fp::fmuls(dx, dx), fp::fmuls(dy, dy));
                if min_dist2 > dist2 {
                    min_dist2 = dist2;
                    best = Some(Hit {
                        pos: Vec3::new(copy(ix), copy(iy), 0.0),
                        line: id,
                        flags: u32::from(line.lo_flags),
                        normal: if sloped {
                            Self::normal(x0, y0, x1, y1)
                        } else {
                            surface.flat_normal()
                        },
                    });
                }
            }
        }
        if NEED_R5 && let Some(id) = passed {
            let (x0, y0, x1, y1) = self.tested_ends(surface, id, y_offset);
            let flag = surface.cross_r5(x0, y0, x1, y1, ax, ay, bx, by).1;
            r5 = flag.map_or(FloorR5::OwnSlot, FloorR5::Flag);
        }
        if !already_checked {
            self.uncheck_bounding();
        }
        (best, r5)
    }

    /// The search all four remapping checks share: like [`Self::search`], but on moving
    /// joints the segment's start first moves with each line (from where its ends were last
    /// frame to where they are), and distances are measured from the original start, signed
    /// negative for hits behind it.
    #[allow(clippy::too_many_arguments)]
    fn search_remap(
        &mut self,
        surface: Surface,
        (ax, ay, bx, by): (f32, f32, f32, f32),
        y_offset: f32,
        line_skip: i32,
        joint_skip: i32,
        joint_only: i32,
        mut filter: Option<&mut dyn FnMut(i32) -> bool>,
    ) -> Option<Hit> {
        let already_checked = self.checked_bounding;
        if !already_checked {
            self.check_bounding_segment(ax, ay, bx, by);
        }
        let yo_cull = if matches!(surface, Surface::Floor) {
            y_offset
        } else {
            0.0
        };
        let query_box = QueryBox::new(ax, ay, bx, by, yo_cull);
        let (old_x, old_y) = (reg(ax), reg(ay));
        let (bx, by) = (reg(bx), reg(by));
        let mut min_dist2 = f64::from(f32::MAX);
        let mut best = None;
        for joint in self.searched_joints(joint_skip, joint_only) {
            let moving = self.joints[joint].flags & JOINT_MOVING != 0;
            for l in self.group_then_dynamic(joint, surface.group()) {
                let id = l as i32;
                if let Some(f) = filter.as_mut()
                    && !f(id)
                {
                    continue;
                }
                let line = &self.lines[l];
                if line_skip == id || !searchable(line.flags, surface.kind()) {
                    continue;
                }
                let v0 = &self.vertices[line.v0 as usize];
                let v1 = &self.vertices[line.v1 as usize];
                let (a, b) = (v0.pos, v1.pos);
                let extended = matches!(surface, Surface::Ceiling);
                if let Some(q) = query_box {
                    if moving {
                        let (p0, p1) = (v0.prev, v1.prev);
                        if q.misses_moving(a.x, a.y, b.x, b.y, p0.x, p0.y, p1.x, p1.y, extended) {
                            continue;
                        }
                    } else if extended {
                        if q.misses(a.x, a.y, b.x, b.y) {
                            continue;
                        }
                    } else if q.misses_unextended(a.x, a.y, b.x, b.y) {
                        continue;
                    }
                }
                let (x0, y0, x1, y1) = match surface {
                    Surface::Floor => {
                        let (x0, y0, x1, y1) = (reg(a.x), reg(a.y), reg(b.x), reg(b.y));
                        let yo = reg(y_offset);
                        (x0, fp::fadds(yo, y0), x1, fp::fadds(yo, y1))
                    }
                    Surface::Ceiling => {
                        let (x0, y0, x1, y1) = extend_ends(
                            (a.x, a.y),
                            (b.x, b.y),
                            self.prev_of(line) != -1,
                            self.next_of(line) != -1,
                        );
                        (reg(x0), reg(y0), reg(x1), reg(y1))
                    }
                    Surface::LeftWall | Surface::RightWall => {
                        (reg(a.x), reg(a.y), reg(b.x), reg(b.y))
                    }
                };
                let (ax, ay) = if moving {
                    let (p0, p1) = (v0.prev, v1.prev);
                    let (x, y) = remap(
                        reg(p0.x),
                        reg(p0.y),
                        reg(p1.x),
                        reg(p1.y),
                        x0,
                        y0,
                        x1,
                        y1,
                        old_x,
                        old_y,
                    );
                    (reg(x), reg(y))
                } else {
                    (old_x, old_y)
                };
                let dx = fp::fsubs(bx, ax);
                let dy = fp::fsubs(by, ay);
                let Some((ix, iy, sloped)) = surface.cross(x0, y0, x1, y1, ax, ay, bx, by) else {
                    continue;
                };
                let ex = fp::fsubs(reg(ix), old_x);
                let ey = fp::fsubs(reg(iy), old_y);
                let mut dist2 = fp::fadds(fp::fmuls(ex, ex), fp::fmuls(ey, ey));
                if fp::fmadds(dx, ex, fp::fmuls(dy, ey)) < 0.0 {
                    dist2 = fp::fneg(dist2);
                }
                if min_dist2 > dist2 {
                    min_dist2 = dist2;
                    best = Some(Hit {
                        pos: Vec3::new(copy(ix), copy(iy), 0.0),
                        line: id,
                        flags: u32::from(self.lines[l].lo_flags),
                        normal: if sloped {
                            Self::normal(x0, y0, x1, y1)
                        } else {
                            surface.flat_normal()
                        },
                    });
                }
            }
        }
        if !already_checked {
            self.uncheck_bounding();
        }
        best
    }

    /// A line's vertex positions as registers hold them.
    fn line_ends(&self, line_id: i32) -> (f64, f64, f64, f64) {
        let line = &self.lines[line_id as usize];
        let (a, b) = (
            self.vertices[line.v0 as usize].pos,
            self.vertices[line.v1 as usize].pos,
        );
        (reg(a.x), reg(a.y), reg(b.x), reg(b.y))
    }

    /// The nearest floor (raised by `y_offset`) the segment from (ax, ay) to (bx, by) crosses
    /// heading down, `mpCheckFloor`. `filter`, when given, decides which lines count (the
    /// original's callback and its fighter).
    #[doc(alias = "mpCheckFloor")]
    #[allow(clippy::too_many_arguments)]
    pub fn check_floor(
        &mut self,
        ax: f32,
        ay: f32,
        bx: f32,
        by: f32,
        y_offset: f32,
        line_skip: i32,
        joint_skip: i32,
        joint_only: i32,
        filter: Option<&mut dyn FnMut(i32) -> bool>,
    ) -> Option<Hit> {
        self.search(
            Surface::Floor,
            (ax, ay, bx, by),
            y_offset,
            line_skip,
            joint_skip,
            joint_only,
            filter,
        )
    }

    /// [`Self::check_floor`] with no filter, and what it leaves in r5 ([`FloorR5`]). (A
    /// filter is a call, which leaves its own r5 for each line it turns away.)
    #[allow(clippy::too_many_arguments)]
    pub fn check_floor_r5(
        &mut self,
        ax: f32,
        ay: f32,
        bx: f32,
        by: f32,
        y_offset: f32,
        line_skip: i32,
        joint_skip: i32,
        joint_only: i32,
    ) -> (Option<Hit>, FloorR5) {
        self.search_r5(
            Surface::Floor,
            (ax, ay, bx, by),
            y_offset,
            line_skip,
            joint_skip,
            joint_only,
            None,
        )
    }

    /// The same, carrying the segment's start along with moving floors, `mpCheckFloorRemap`.
    #[doc(alias = "mpCheckFloorRemap")]
    #[allow(clippy::too_many_arguments)]
    pub fn check_floor_remap(
        &mut self,
        ax: f32,
        ay: f32,
        bx: f32,
        by: f32,
        y_offset: f32,
        line_skip: i32,
        joint_skip: i32,
        joint_only: i32,
        filter: Option<&mut dyn FnMut(i32) -> bool>,
    ) -> Option<Hit> {
        self.search_remap(
            Surface::Floor,
            (ax, ay, bx, by),
            y_offset,
            line_skip,
            joint_skip,
            joint_only,
            filter,
        )
    }

    /// The nearest ceiling the segment crosses heading up, `mpCheckCeiling`.
    #[doc(alias = "mpCheckCeiling")]
    pub fn check_ceiling(
        &mut self,
        ax: f32,
        ay: f32,
        bx: f32,
        by: f32,
        joint_skip: i32,
        joint_only: i32,
    ) -> Option<Hit> {
        self.search(
            Surface::Ceiling,
            (ax, ay, bx, by),
            0.0,
            -1,
            joint_skip,
            joint_only,
            None,
        )
    }

    /// The same, remapping, `mpCheckCeilingRemap`.
    #[doc(alias = "mpCheckCeilingRemap")]
    pub fn check_ceiling_remap(
        &mut self,
        ax: f32,
        ay: f32,
        bx: f32,
        by: f32,
        joint_skip: i32,
        joint_only: i32,
    ) -> Option<Hit> {
        self.search_remap(
            Surface::Ceiling,
            (ax, ay, bx, by),
            0.0,
            -1,
            joint_skip,
            joint_only,
            None,
        )
    }

    /// The nearest left wall the segment crosses heading right, `mpCheckLeftWall`.
    #[doc(alias = "mpCheckLeftWall")]
    pub fn check_left_wall(
        &mut self,
        ax: f32,
        ay: f32,
        bx: f32,
        by: f32,
        joint_skip: i32,
        joint_only: i32,
    ) -> Option<Hit> {
        self.search(
            Surface::LeftWall,
            (ax, ay, bx, by),
            0.0,
            -1,
            joint_skip,
            joint_only,
            None,
        )
    }

    /// The same, remapping, `mpCheckLeftWallRemap`.
    #[doc(alias = "mpCheckLeftWallRemap")]
    pub fn check_left_wall_remap(
        &mut self,
        ax: f32,
        ay: f32,
        bx: f32,
        by: f32,
        joint_skip: i32,
        joint_only: i32,
    ) -> Option<Hit> {
        self.search_remap(
            Surface::LeftWall,
            (ax, ay, bx, by),
            0.0,
            -1,
            joint_skip,
            joint_only,
            None,
        )
    }

    /// The nearest right wall the segment crosses heading left, `mpCheckRightWall`.
    #[doc(alias = "mpCheckRightWall")]
    pub fn check_right_wall(
        &mut self,
        ax: f32,
        ay: f32,
        bx: f32,
        by: f32,
        joint_skip: i32,
        joint_only: i32,
    ) -> Option<Hit> {
        self.search(
            Surface::RightWall,
            (ax, ay, bx, by),
            0.0,
            -1,
            joint_skip,
            joint_only,
            None,
        )
    }

    /// The same, remapping, `mpCheckRightWallRemap`.
    #[doc(alias = "mpCheckRightWallRemap")]
    pub fn check_right_wall_remap(
        &mut self,
        ax: f32,
        ay: f32,
        bx: f32,
        by: f32,
        joint_skip: i32,
        joint_only: i32,
    ) -> Option<Hit> {
        self.search_remap(
            Surface::RightWall,
            (ax, ay, bx, by),
            0.0,
            -1,
            joint_skip,
            joint_only,
            None,
        )
    }

    /// The search both sweeps share: each vertex of each wall line of `surface` is carried
    /// from its position last frame by the motion of segment a–b to c–d, and the path from
    /// there to where the vertex is now is intersected with c–d. The line whose crossing is
    /// nearest the vertex's old position (signed, as the remapping searches do) wins.
    #[allow(clippy::too_many_arguments)]
    fn sweep(
        &mut self,
        surface: Surface,
        (ax, ay, bx, by, cx, cy, dx, dy): (f32, f32, f32, f32, f32, f32, f32, f32),
        joint_skip: i32,
        joint_only: i32,
    ) -> Option<i32> {
        let already_checked = self.checked_bounding;
        if !already_checked {
            self.check_bounding_quad(ax, ay, bx, by, cx, cy, dx, dy);
        }
        let r = |v: f32| reg(v);
        let (ax, ay, bx, by, cx, cy, dx, dy) =
            (r(ax), r(ay), r(bx), r(by), r(cx), r(cy), r(dx), r(dy));
        let sweep_box = SweepBox::new(ax, ay, bx, by, cx, cy, dx, dy);
        let mut min_dist2 = f64::from(f32::MAX);
        let mut found = None;
        for joint in self.searched_joints(joint_skip, joint_only) {
            for l in self.group_then_dynamic(joint, surface.group()) {
                if !searchable(self.lines[l].flags, surface.kind()) {
                    continue;
                }
                let line = self.lines[l];
                for v in [line.v0, line.v1] {
                    let vtx = self.vertices[v as usize];
                    if sweep_box
                        .as_ref()
                        .is_some_and(|sb| sb.misses(vtx.pos.x, vtx.pos.y, vtx.prev.x, vtx.prev.y))
                    {
                        continue;
                    }
                    let (x0, y0) = (reg(vtx.pos.x), reg(vtx.pos.y));
                    let (x1, y1) = (reg(vtx.prev.x), reg(vtx.prev.y));
                    let (x, y) = remap(ax, ay, bx, by, cx, cy, dx, dy, x1, y1);
                    let (x, y) = (reg(x), reg(y));
                    let vdx = fp::fsubs(x0, x);
                    let vdy = fp::fsubs(y0, y);
                    if !(fp::fmadds(vdx, vdx, fp::fmuls(vdy, vdy)) > f64::from(0.001_f32)) {
                        continue;
                    }
                    let Some((ix, iy)) = intersect(cx, cy, dx, dy, x, y, x0, y0) else {
                        continue;
                    };
                    let ex = fp::fsubs(reg(ix), x1);
                    let ey = fp::fsubs(reg(iy), y1);
                    let mut dist2 = fp::fadds(fp::fmuls(ex, ex), fp::fmuls(ey, ey));
                    if fp::fmadds(vdx, ex, fp::fmuls(vdy, ey)) < 0.0 {
                        dist2 = fp::fneg(dist2);
                    }
                    if min_dist2 > dist2 {
                        min_dist2 = dist2;
                        found = Some(l as i32);
                    }
                }
            }
        }
        if !already_checked {
            self.uncheck_bounding();
        }
        found
    }

    /// Whether a moving right wall's vertices sweep across segment c–d as a point moves from
    /// a to b, `mpLib_800511A4_RightWall`: the nearest such wall line.
    #[doc(alias = "mpLib_800511A4_RightWall")]
    #[allow(clippy::too_many_arguments)]
    pub fn sweep_right_wall(
        &mut self,
        ax: f32,
        ay: f32,
        bx: f32,
        by: f32,
        cx: f32,
        cy: f32,
        dx: f32,
        dy: f32,
        joint_skip: i32,
        joint_only: i32,
    ) -> Option<i32> {
        self.sweep(
            Surface::RightWall,
            (ax, ay, bx, by, cx, cy, dx, dy),
            joint_skip,
            joint_only,
        )
    }

    /// The same for left walls, `mpLib_800515A0_LeftWall`.
    #[doc(alias = "mpLib_800515A0_LeftWall")]
    #[allow(clippy::too_many_arguments)]
    pub fn sweep_left_wall(
        &mut self,
        ax: f32,
        ay: f32,
        bx: f32,
        by: f32,
        cx: f32,
        cy: f32,
        dx: f32,
        dy: f32,
        joint_skip: i32,
        joint_only: i32,
    ) -> Option<i32> {
        self.sweep(
            Surface::LeftWall,
            (ax, ay, bx, by, cx, cy, dx, dy),
            joint_skip,
            joint_only,
        )
    }

    /// The first floor (in search order) at or below `pos`, `mpLib_8005199C_Floor`, or -1:
    /// one whose span holds pos's x and that pos is at or above.
    #[doc(alias = "mpLib_8005199C_Floor")]
    pub fn floor_below(&mut self, pos: Vec3, joint_skip: i32, joint_only: i32) -> i32 {
        let (x, y) = (reg(pos.x), reg(pos.y));
        let already_checked = self.checked_bounding;
        if !already_checked {
            self.check_bounding_segment(pos.x, pos.y, pos.x, mem(fp::fsubs(y, 30000.0)));
        }
        let mut found = -1;
        'joints: for joint in self.searched_joints(joint_skip, joint_only) {
            for l in self.group_then_dynamic(joint, GROUP_FLOOR) {
                if !searchable(self.lines[l].flags, FLOOR) {
                    continue;
                }
                let (x0, y0, x1, y1) = self.line_ends(l as i32);
                if x >= x0 && x <= x1 {
                    if y >= y0 && y >= y1 {
                        found = l as i32;
                        break 'joints;
                    }
                    if abs(fp::fsubs(x1, x0)) > 0.0001 {
                        let dx = fp::fsubs(x1, x0);
                        let dy = fp::fsubs(y1, y0);
                        if y >= fp::fmadds(fp::fdivs(dy, dx), fp::fsubs(x, x0), y0) {
                            found = l as i32;
                            break 'joints;
                        }
                    }
                }
            }
        }
        if !already_checked {
            self.uncheck_bounding();
        }
        found
    }

    /// The ledge nearest one side whose floor overlaps a box, `mpLib_80051BA8_Floor`: for
    /// `dir` > 0 the leftmost left end, for `dir` < 0 the rightmost right end. Returns the
    /// line, or -1, and the ledge's end with x clamped into the box.
    #[doc(alias = "mpLib_80051BA8_Floor")]
    #[allow(clippy::too_many_arguments)]
    pub fn ledge_in_box(
        &mut self,
        line_skip: i32,
        joint_skip: i32,
        joint_only: i32,
        dir: i32,
        left: f32,
        bottom: f32,
        right: f32,
        top: f32,
    ) -> (i32, Option<Vec3>) {
        assert!(dir != 0, "mplib.c: mpLib_80051BA8_Floor needs a direction");
        let mut min = if dir > 0 {
            f64::from(f32::MAX)
        } else {
            -f64::from(f32::MAX)
        };
        let already_checked = self.checked_bounding;
        if !already_checked {
            self.check_bounding(left, bottom, right, top);
        }
        let (l, b, r, t) = (reg(left), reg(bottom), reg(right), reg(top));
        let box_h = fp::fadds(r, l);
        let box_w = fp::fsubs(r, l);
        let box_v = fp::fadds(t, b);
        let box_hh = fp::fsubs(t, b);
        let mut ledge = -1;
        let mut out = (0.0, 0.0);
        for joint in self.searched_joints(joint_skip, joint_only) {
            for id in self.group_then_dynamic(joint, GROUP_FLOOR) {
                if line_skip == id as i32
                    || !searchable(self.lines[id].flags, FLOOR)
                    || u32::from(self.lines[id].lo_flags) & LINE_LEDGE == 0
                {
                    continue;
                }
                let (x0, y0, x1, y1) = self.line_ends(id as i32);
                let (line_right, line_left) = if x0 > x1 { (x0, x1) } else { (x1, x0) };
                let (line_top, line_bottom) = if y0 > y1 { (y0, y1) } else { (y1, y0) };
                let dist_h = abs(fp::fsubs(fp::fadds(line_right, line_left), box_h));
                if !(dist_h < fp::fadds(fp::fsubs(line_right, line_left), box_w)) {
                    continue;
                }
                let dist_v = abs(fp::fsubs(fp::fadds(line_top, line_bottom), box_v));
                if !(dist_v < fp::fadds(fp::fsubs(line_top, line_bottom), box_hh)) {
                    continue;
                }
                if dir > 0 {
                    if min > x0 {
                        min = x0;
                        ledge = id as i32;
                        out = (x0, y0);
                    }
                } else if min < x1 {
                    min = x1;
                    ledge = id as i32;
                    out = (x1, y1);
                }
            }
        }
        if !already_checked {
            self.uncheck_bounding();
        }
        if ledge == -1 {
            return (-1, None);
        }
        let (mut out_x, out_y) = out;
        if out_x > r {
            out_x = r;
        } else if out_x < l {
            out_x = l;
        }
        (ledge, Some(Vec3::new(mem(out_x), mem(out_y), 0.0)))
    }

    /// The nearest of the surfaces `checks` selects (1 floors, 2 ceilings, 4 left walls,
    /// 8 right walls; 0x10 remaps on moving joints), `mpCheckMultiple`.
    #[doc(alias = "mpCheckMultiple")]
    #[allow(clippy::too_many_arguments)]
    pub fn check_multiple(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        checks: u32,
        joint_skip: i32,
        joint_only: i32,
    ) -> Option<Hit> {
        let already_checked = self.checked_bounding;
        if !already_checked {
            self.check_bounding_segment(x0, y0, x1, y1);
        }
        let remap = checks & 0x10 != 0;
        let mut min_dist2 = f64::from(f32::MAX);
        let mut best: Option<Hit> = None;
        let dist2 = |h: &Hit| {
            let dx = fp::fsubs(reg(h.pos.x), reg(x0));
            let dy = fp::fsubs(reg(h.pos.y), reg(y0));
            fp::fadds(fp::fmuls(dx, dx), fp::fmuls(dy, dy))
        };
        if checks & 1 != 0 {
            let hit = if remap {
                self.check_floor_remap(x0, y0, x1, y1, 0.0, -1, joint_skip, joint_only, None)
            } else {
                self.check_floor(x0, y0, x1, y1, 0.0, -1, joint_skip, joint_only, None)
            };
            // The floor's distance is taken without comparing.
            if let Some(h) = hit {
                min_dist2 = dist2(&h);
                best = Some(h);
            }
        }
        for bit in [2, 4, 8] {
            if checks & bit == 0 {
                continue;
            }
            let hit = match (bit, remap) {
                (2, false) => self.check_ceiling(x0, y0, x1, y1, joint_skip, joint_only),
                (2, true) => self.check_ceiling_remap(x0, y0, x1, y1, joint_skip, joint_only),
                (4, false) => self.check_left_wall(x0, y0, x1, y1, joint_skip, joint_only),
                (4, true) => self.check_left_wall_remap(x0, y0, x1, y1, joint_skip, joint_only),
                (_, false) => self.check_right_wall(x0, y0, x1, y1, joint_skip, joint_only),
                (_, true) => self.check_right_wall_remap(x0, y0, x1, y1, joint_skip, joint_only),
            };
            if let Some(h) = hit {
                let d = dist2(&h);
                if min_dist2 > d {
                    min_dist2 = d;
                    best = Some(h);
                }
            }
        }
        if !already_checked {
            self.uncheck_bounding();
        }
        if min_dist2 < f64::from(f32::MAX) {
            best
        } else {
            None
        }
    }

    /// Every surface, remapping, `mpCheckAllRemap`.
    #[doc(alias = "mpCheckAllRemap")]
    pub fn check_all_remap(
        &mut self,
        joint_skip: i32,
        joint_only: i32,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
    ) -> Option<Hit> {
        self.check_multiple(x0, y0, x1, y1, 0x1F, joint_skip, joint_only)
    }

    /// Every surface, `mpCheckAll`.
    #[doc(alias = "mpCheckAll")]
    pub fn check_all(
        &mut self,
        joint_skip: i32,
        joint_only: i32,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
    ) -> Option<Hit> {
        self.check_multiple(x0, y0, x1, y1, 0xF, joint_skip, joint_only)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A test line's two vertices.
    type TestLine = ((f32, f32), (f32, f32));

    #[derive(Clone, Debug)]
    struct Plain;

    impl Kinds for Plain {
        type JObj = u32;
        type Callback = u32;
        type UserData = u32;
    }

    /// One joint holding `lines` (vertex pairs) as floors and ceilings, each continuing into
    /// the one before or after it as `links` says (`prev`, `next`), its bounds wide open.
    fn geometry(lines: &[TestLine], links: &[(i16, i16)]) -> Geometry<Plain> {
        use super::super::{JOINT_ENABLED, Joint, JointDesc, Line, LineRange, Vec2, Vertex};
        let v = |x: f32, y: f32| Vertex {
            base: Vec2 { x, y },
            pos: Vec2 { x, y },
            prev: Vec2 { x, y },
        };
        let n = lines.len();
        let vertices = lines
            .iter()
            .flat_map(|&(a, b)| [v(a.0, a.1), v(b.0, b.1)])
            .collect();
        let lines = (0..n)
            .map(|i| Line {
                v0: 2 * i as u16,
                v1: 2 * i as u16 + 1,
                prev: links[i].0,
                next: links[i].1,
                prev_link: -1,
                next_link: -1,
                hi_flags: 0,
                lo_flags: i as u16,
                flags: FLOOR | CEILING | LINE_ENABLED,
            })
            .collect();
        let mut ranges = [LineRange::default(); 5];
        ranges[GROUP_FLOOR] = LineRange {
            start: 0,
            count: n as i16,
        };
        ranges[GROUP_CEILING] = ranges[GROUP_FLOOR];
        let joint = Joint {
            next: None,
            desc: JointDesc {
                ranges,
                ..JointDesc::default()
            },
            flags: JOINT_ENABLED,
            stamp: 0,
            dirty: false,
            bounding_min: Vec2 { x: -1e6, y: -1e6 },
            bounding_max: Vec2 { x: 1e6, y: 1e6 },
            jobj: None,
            ledge_callback: None,
            ledge_user_data: None,
            callback: None,
            user_data: None,
        };
        Geometry {
            vertices,
            lines,
            joints: vec![joint],
            ranges,
            list_start: Some(0),
            list_end: Some(0),
            checked_bounding: false,
            bounds: Default::default(),
            generation: 0,
            islands: Default::default(),
            joints_addr: 0,
            vertices_addr: 0,
            lines_addr: 0,
            lines_data: None,
            render_stamps: Vec::new(),
            debug_rom: false,
        }
    }

    /// The search as the original runs it, every line's ends extended and tested.
    fn search_every_line(
        g: &Geometry<Plain>,
        surface: Surface,
        (ax, ay, bx, by): (f32, f32, f32, f32),
        y_offset: f32,
    ) -> (Option<Hit>, FloorR5) {
        let (ax, ay, bx, by) = (reg(ax), reg(ay), reg(bx), reg(by));
        let (mut r5, mut best, mut min_dist2) = (FloorR5::Entry, None, f64::from(f32::MAX));
        for l in 0..g.lines.len() {
            let (x0, y0, x1, y1) = g.tested_ends(surface, l as i32, y_offset);
            let (crossed, flag) = surface.cross_r5(x0, y0, x1, y1, ax, ay, bx, by);
            r5 = flag.map_or(FloorR5::OwnSlot, FloorR5::Flag);
            let Some((ix, iy, sloped)) = crossed else {
                continue;
            };
            let (dx, dy) = (fp::fsubs(reg(ix), ax), fp::fsubs(reg(iy), ay));
            let dist2 = fp::fadds(fp::fmuls(dx, dx), fp::fmuls(dy, dy));
            if min_dist2 > dist2 {
                min_dist2 = dist2;
                best = Some(Hit {
                    pos: Vec3::new(copy(ix), copy(iy), 0.0),
                    line: l as i32,
                    flags: u32::from(g.lines[l].lo_flags),
                    normal: if sloped {
                        Geometry::<Plain>::normal(x0, y0, x1, y1)
                    } else {
                        surface.flat_normal()
                    },
                });
            }
        }
        (best, r5)
    }

    /// The floor and ceiling searches, passing over the lines whose box misses the segment's,
    /// find what testing every line finds, and leave the same r5 (the last line's, passed over
    /// or not): random chains of lines, long and short, level and sloped, near the segment and
    /// far from it.
    #[test]
    fn passing_over_lines_finds_what_testing_every_line_does() {
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let (mut hits, mut passed_sloped, mut passed_level) = (0, 0, 0);
        for i in 0..40_000 {
            let mut coord = |scale: f32| (next() % 2_000_001) as f32 / 1_000_000.0 * scale - scale;
            let scale = [6.0, 20.0, 80.0][i % 3];
            let n = 1 + i % 9;
            let lines: Vec<_> = (0..n)
                .map(|k| {
                    let a = (coord(scale), coord(scale));
                    let b = match k % 4 {
                        0 => (coord(scale), a.1),
                        1 => (a.0 + coord(0.5), a.1 + coord(0.5)),
                        _ => (coord(scale), coord(scale)),
                    };
                    (a, b)
                })
                .collect();
            let links: Vec<(i16, i16)> = (0..n)
                .map(|k| {
                    let (k, n) = (k as i16, n as i16);
                    let r = (coord(2.0) + 2.0) as u64;
                    (
                        if r & 1 != 0 && k > 0 { k - 1 } else { -1 },
                        if r & 2 != 0 && k + 1 < n { k + 1 } else { -1 },
                    )
                })
                .collect();
            let mut g = geometry(&lines, &links);
            let seg = (coord(scale), coord(scale), coord(scale), coord(scale));
            let y_offset = [0.0, 1.5, -3.0][i % 7 % 3];
            for surface in [Surface::Floor, Surface::Ceiling] {
                let want = search_every_line(&g, surface, seg, y_offset);
                let got = g.search_r5(surface, seg, y_offset, -1, -1, -1, None);
                assert_eq!(
                    got, want,
                    "{surface:?} {lines:?} {links:?} {seg:?} {y_offset}"
                );
                let (sx0, sy0, sx1, sy1) = seg;
                let bx = [sx0.min(sx1), sx0.max(sx1), sy0.min(sy1), sy0.max(sy1)].map(f64::from);
                let ((a, b), yo) = (
                    lines[n - 1],
                    if surface == Surface::Floor {
                        y_offset
                    } else {
                        0.0
                    },
                );
                hits += usize::from(want.0.is_some());
                if misses_box(a.0, a.1, b.0, b.1, yo, bx) {
                    match want.1 {
                        FloorR5::Flag(_) => passed_sloped += 1,
                        _ => passed_level += 1,
                    }
                }
            }
        }
        // Hits are common, and so is a last line passed over, sloped (r5 its cleared flag)
        // and level (r5 its own slot), the r5 worked out after the loop.
        assert!(
            hits > 5_000 && passed_sloped > 5_000 && passed_level > 2_000,
            "{hits} {passed_sloped} {passed_level}"
        );
    }

    /// [`misses_box`] is safe: a floor or ceiling it passes over is one the full test, its
    /// ends extended (and a floor's raised), finds no crossing on. Random lines and segments
    /// near each other (within a few units, where the margin matters) and far apart, every
    /// extension and both surfaces.
    #[test]
    fn a_line_passed_over_is_never_crossed() {
        let mut x = 0x2545_F491_4F6C_DD1Du64;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let mut coord = |scale: f32| (next() % 2_000_001) as f32 / 1_000_000.0 * scale - scale;
        let (mut passed, mut crossed_near) = (0, 0);
        for i in 0..400_000 {
            let scale = [3.0, 8.0, 40.0][i % 3];
            let a = Vec3::new(coord(scale), coord(scale), 0.0);
            let b = if i % 5 == 0 {
                Vec3::new(coord(scale), a.y, 0.0)
            } else {
                Vec3::new(coord(scale), coord(scale), 0.0)
            };
            let (has_prev, has_next) = (i % 2 == 0, i % 4 < 2);
            let y_offset = [0.0, 1.5, -2.5][i % 7 % 3];
            let (sx0, sy0, sx1, sy1) = (coord(scale), coord(scale), coord(scale), coord(scale));
            let seg = [sx0.min(sx1), sx0.max(sx1), sy0.min(sy1), sy0.max(sy1)].map(f64::from);
            for surface in [Surface::Floor, Surface::Ceiling] {
                let yo = if surface == Surface::Floor {
                    y_offset
                } else {
                    0.0
                };
                let (x0, y0, x1, y1) = extend_ends((a.x, a.y), (b.x, b.y), has_prev, has_next);
                let (y0, y1) = (
                    mem(fp::fadds(reg(y0), reg(yo))),
                    mem(fp::fadds(reg(y1), reg(yo))),
                );
                let (hit, _) = surface.cross_r5(
                    reg(x0),
                    reg(y0),
                    reg(x1),
                    reg(y1),
                    reg(sx0),
                    reg(sy0),
                    reg(sx1),
                    reg(sy1),
                );
                if misses_box(a.x, a.y, b.x, b.y, yo, seg) {
                    passed += 1;
                    assert!(
                        hit.is_none(),
                        "{surface:?} {a:?} {b:?} {yo} {seg:?}: {hit:?}"
                    );
                } else if hit.is_some() {
                    crossed_near += 1;
                }
            }
        }
        // Both outcomes are common, so the test exercises the margin.
        assert!(
            passed > 100_000 && crossed_near > 10_000,
            "{passed} {crossed_near}"
        );
    }

    /// `intersect_r5` leaves r5 set only when b ends just above a (within 0.1) and its end
    /// was measured: a crossing ending below the line, an end too far above (rejected after
    /// measuring) and a segment rejected by the bounds before it all leave it clear.
    #[test]
    fn intersect_r5_flag() {
        let run = |b0y: f64, b1y: f64, b1x: f64| {
            let mut r5 = true;
            let hit = intersect_r5(0.0, 0.0, 10.0, 5.0, 4.0, b0y, b1x, b1y, &mut r5);
            (hit.is_some(), r5)
        };
        // From above to below the sloped line y = x / 2 at x = 4 (y = 2): crosses, clear.
        assert_eq!(run(10.0, -10.0, 4.0), (true, false));
        // Ending 0.005 above the line at x = 8 (y = 4): set, and no crossing.
        assert_eq!(run(10.0, 4.005, 8.0), (false, true));
        // Ending 1 above it: rejected once measured, clear.
        assert_eq!(run(10.0, 5.0, 8.0), (false, false));
        // Wholly beside the line: rejected by the bounds, clear.
        assert!(!run(10.0, 9.0, 30.0).1);
        let mut r5 = true;
        intersect_r5(0.0, 0.0, 10.0, 5.0, 20.0, 10.0, 30.0, 9.0, &mut r5);
        assert!(!r5);
    }

    /// Extreme magnitudes (`>= 2^20`) never trigger `misses_box` (preventing f32 rounding from
    /// discarding a valid hit at `y = 2^27, offset = 7`), and [`SweepBox::misses`] never skips
    /// a vertex whose remapped-to-current segment intersects `c–d`.
    #[test]
    fn extreme_magnitudes_and_sweep_box_preserve_exact_hits() {
        let big = (1u32 << 27) as f32;
        let seg = [0.0f64, 10.0, f64::from(big) - 10.0, f64::from(big)];
        assert!(!misses_box(0.0, big, 10.0, big, 7.0, seg));

        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let mut coord = |scale: f32| (next() % 2_000_001) as f32 / 1_000_000.0 * scale - scale;
        let (mut skipped, mut hits) = (0usize, 0usize);
        for i in 0..200_000 {
            let scale = [3.0, 12.0, 80.0][i % 3];
            let (ax, ay) = (coord(scale), coord(scale));
            // Exercise both normal and degenerate (`a ≈ b`, `abs <= 0.0001`) remap branches.
            let (bx, by) = if i % 5 == 0 {
                (ax + coord(0.005), ay + coord(0.005))
            } else {
                (coord(scale), coord(scale))
            };
            let (cx, cy, dx, dy) = (coord(scale), coord(scale), coord(scale), coord(scale));
            let (x0_f, y0_f, x1_f, y1_f) = (coord(scale), coord(scale), coord(scale), coord(scale));
            let (ax, ay, bx, by, cx, cy, dx, dy) = (
                reg(ax),
                reg(ay),
                reg(bx),
                reg(by),
                reg(cx),
                reg(cy),
                reg(dx),
                reg(dy),
            );
            let (x0, y0, x1, y1) = (reg(x0_f), reg(y0_f), reg(x1_f), reg(y1_f));
            let sb = SweepBox::new(ax, ay, bx, by, cx, cy, dx, dy).expect("in range");
            let (rx, ry) = remap(ax, ay, bx, by, cx, cy, dx, dy, x1, y1);
            let hit = intersect(cx, cy, dx, dy, reg(rx), reg(ry), x0, y0);
            if sb.misses(x0_f, y0_f, x1_f, y1_f) {
                skipped += 1;
                assert!(
                    hit.is_none(),
                    "SweepBox skipped an intersecting vertex on case {i}: {hit:?}"
                );
            } else if hit.is_some() {
                hits += 1;
            }
        }
        assert!(skipped > 20_000 && hits > 5_000, "{skipped} {hits}");
    }

    /// [`QueryBox::misses_moving`] and [`QueryBox::misses_unextended`] never skip a line that
    /// `search_remap` would cross (across all four surfaces, normal and degenerate prev lines,
    /// ceiling extensions, and floor y-offsets).
    #[test]
    fn moving_query_box_never_skips_remap_hits() {
        let mut x = 0x517C_C1B7_2722_0A95u64;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let mut coord = |scale: f32| (next() % 2_000_001) as f32 / 1_000_000.0 * scale - scale;
        let (mut skipped_moving, mut hits_moving) = (0usize, 0usize);
        for i in 0..200_000 {
            let scale = [3.0, 12.0, 60.0][i % 3];
            let (ax, ay) = (coord(scale), coord(scale));
            let (bx, by) = (coord(scale), coord(scale));
            let (a0x, a0y) = (coord(scale), coord(scale));
            let (a1x, a1y) = if i % 6 == 0 {
                (coord(scale), a0y)
            } else if i % 6 == 1 {
                (a0x, coord(scale))
            } else {
                (coord(scale), coord(scale))
            };
            let (p0x, p0y, p1x, p1y) = if i % 7 == 0 {
                // Degenerate prev segment (abs <= 0.0001).
                (a0x, a0y, a0x + coord(0.005), a0y + coord(0.005))
            } else {
                // Line moved by up to a few units.
                (
                    a0x + coord(4.0),
                    a0y + coord(4.0),
                    a1x + coord(4.0),
                    a1y + coord(4.0),
                )
            };
            let surface = [
                Surface::Floor,
                Surface::Ceiling,
                Surface::LeftWall,
                Surface::RightWall,
            ][i % 4];
            let yo = if matches!(surface, Surface::Floor) {
                [0.0, 1.5, -2.5][i / 4 % 3]
            } else {
                0.0
            };
            let q = QueryBox::new(ax, ay, bx, by, yo).expect("in range");
            let extended = matches!(surface, Surface::Ceiling);
            let (x0, y0, x1, y1) = match surface {
                Surface::Floor => (
                    reg(a0x),
                    fp::fadds(reg(yo), reg(a0y)),
                    reg(a1x),
                    fp::fadds(reg(yo), reg(a1y)),
                ),
                Surface::Ceiling => {
                    let (x0, y0, x1, y1) = extend_ends((a0x, a0y), (a1x, a1y), true, true);
                    (reg(x0), reg(y0), reg(x1), reg(y1))
                }
                Surface::LeftWall | Surface::RightWall => (reg(a0x), reg(a0y), reg(a1x), reg(a1y)),
            };
            let (rx, ry) = remap(
                reg(p0x),
                reg(p0y),
                reg(p1x),
                reg(p1y),
                x0,
                y0,
                x1,
                y1,
                reg(ax),
                reg(ay),
            );
            let hit = surface.cross(x0, y0, x1, y1, reg(rx), reg(ry), reg(bx), reg(by));
            if q.misses_moving(a0x, a0y, a1x, a1y, p0x, p0y, p1x, p1y, extended) {
                skipped_moving += 1;
                assert!(
                    hit.is_none(),
                    "misses_moving skipped hit on case {i} ({surface:?}): {hit:?}"
                );
            } else if hit.is_some() {
                hits_moving += 1;
            }
        }
        assert!(
            skipped_moving > 40_000 && hits_moving > 5_000,
            "{skipped_moving} {hits_moving}"
        );
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn hw_collision_kernels_match_scalar_bit_for_bit() {
        if !(std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("fma"))
        {
            return;
        }
        struct ResetFp;
        impl Drop for ResetFp {
            fn drop(&mut self) {
                fp::set_portable_fma(false);
                fp::set_fp_mode(fp::FpMode::Hardware);
            }
        }
        let _reset = ResetFp;
        fp::set_fp_mode(fp::FpMode::Hardware);

        let mut seed = 0xC011_1510_ABCD_EF01u64;
        let mut next_u32 = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 32) as u32
        };
        let specials: &[f32] = &[
            0.0,
            -0.0,
            0.00005,
            0.0001,
            -0.0001,
            0.05,
            -0.05,
            1.0,
            -1.0,
            50.0,
            -50.0,
            f32::MIN_POSITIVE,
            f32::INFINITY,
            f32::NAN,
        ];
        let mut coord = |i: usize| -> f64 {
            let b = next_u32();
            let v = if i.is_multiple_of(11) {
                specials[(b as usize) % specials.len()]
            } else {
                // Stage-like coordinates in roughly [-100, 100] so intersections actually hit.
                ((b as i32) as f32) * (100.0 / i32::MAX as f32)
            };
            reg(v)
        };
        let opt_xy_bits = |o: Option<(f32, f32)>| o.map(|(x, y)| (x.to_bits(), y.to_bits()));
        let opt_xyb_bits =
            |o: Option<(f32, f32, bool)>| o.map(|(x, y, s)| (x.to_bits(), y.to_bits(), s));

        let mut hits_r5 = 0usize;
        let mut hits_h = 0usize;
        let mut hits_v = 0usize;
        let mut hits_cross = 0usize;
        for i in 0..10_000 {
            let (a0x, a0y) = (coord(i), coord(i + 1));
            let (mut a1x, mut a1y) = (coord(i + 2), coord(i + 3));
            // Exercise both axis-aligned (within 0.0001) and sloped lines.
            match i % 4 {
                0 => a1y = a0y,
                1 => a1x = a0x,
                _ => {}
            }
            let (b0x, b0y) = (coord(i + 4), coord(i + 5));
            let (b1x, b1y) = (coord(i + 6), coord(i + 7));

            // 1. `intersect_r5` vs `intersect_r5_hw`
            let mut s_r5 = true;
            let mut h_r5 = true;
            fp::set_portable_fma(true);
            let s_hit = intersect_r5(a0x, a0y, a1x, a1y, b0x, b0y, b1x, b1y, &mut s_r5);
            fp::set_portable_fma(false);
            // SAFETY: AVX2+FMA checked above and `FpMode::Hardware` is active.
            let h_hit =
                unsafe { intersect_r5_hw(a0x, a0y, a1x, a1y, b0x, b0y, b1x, b1y, &mut h_r5) };
            assert_eq!(
                (opt_xy_bits(h_hit), h_r5),
                (opt_xy_bits(s_hit), s_r5),
                "intersect_r5_hw mismatch at {i}"
            );
            hits_r5 += usize::from(h_hit.is_some());

            // 2. `intersect_h` vs `intersect_h_hw`
            fp::set_portable_fma(true);
            let s_h = intersect_h(a0x, a0y, a1x, b0x, b0y, b1x, b1y);
            fp::set_portable_fma(false);
            let h_h = unsafe { intersect_h_hw(a0x, a0y, a1x, b0x, b0y, b1x, b1y) };
            assert_eq!(
                opt_xy_bits(h_h),
                opt_xy_bits(s_h),
                "intersect_h_hw mismatch at {i}"
            );
            hits_h += usize::from(h_h.is_some());

            // 3. `intersect_v` vs `intersect_v_hw`
            fp::set_portable_fma(true);
            let s_v = intersect_v(a0x, a0y, a1y, b0x, b0y, b1x, b1y);
            fp::set_portable_fma(false);
            let h_v = unsafe { intersect_v_hw(a0x, a0y, a1y, b0x, b0y, b1x, b1y) };
            assert_eq!(
                opt_xy_bits(h_v),
                opt_xy_bits(s_v),
                "intersect_v_hw mismatch at {i}"
            );
            hits_v += usize::from(h_v.is_some());

            // 4. `Surface::cross_r5` vs `Surface::cross_r5_hw`
            let surface = [
                Surface::Floor,
                Surface::Ceiling,
                Surface::LeftWall,
                Surface::RightWall,
            ][i % 4];
            fp::set_portable_fma(true);
            let (s_c, s_cr5) = surface.cross_r5(a0x, a0y, a1x, a1y, b0x, b0y, b1x, b1y);
            fp::set_portable_fma(false);
            let (h_c, h_cr5) =
                unsafe { surface.cross_r5_hw(a0x, a0y, a1x, a1y, b0x, b0y, b1x, b1y) };
            assert_eq!(
                (opt_xyb_bits(h_c), h_cr5),
                (opt_xyb_bits(s_c), s_cr5),
                "cross_r5_hw mismatch at {i} ({surface:?})"
            );
            hits_cross += usize::from(h_c.is_some());
        }
        assert!(
            hits_r5 > 50 && hits_h > 50 && hits_v > 50 && hits_cross > 50,
            "expected substantive hit coverage: r5={hits_r5} h={hits_h} v={hits_v} cross={hits_cross}"
        );
    }
}
