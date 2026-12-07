//! Three-component vectors: the SDK's paired-single routines (`dolphin/mtx/vec.c`), named
//! `sdk_*`, and the game's own helpers (`melee/lb/lbvector.c`), whose C fuses and rounds
//! differently.

use std::ops::{Add, Neg, Sub};

use gekko_fp::{self as fp, Ps};

use crate::math;
use crate::mtx::{Axis, Mtx34};
use crate::pairs::{load1, load2, moved, splat, store, store_paired};

/// `Vec3` in the original: three floats.
#[derive(Clone, Copy, Debug, Default, PartialEq, melee_derive::StateEq)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

/// Componentwise single-precision arithmetic. `put` is how the result reaches memory: `stfs`
/// keeps a subnormal result, `psq_st` flushes it to zero on hardware.
#[inline]
fn each(a: Vec3, b: Vec3, op: fn(f64, f64) -> f64, put: fn(f64) -> f32) -> Vec3 {
    let lane = |p: f32, q: f32| put(op(fp::lfs(p.to_bits()), fp::lfs(q.to_bits())));
    Vec3::new(lane(a.x, b.x), lane(a.y, b.y), lane(a.z, b.z))
}

/// Single-precision `a + b` matching `stfs(fadds(lfs(a), lfs(b)))` bit for bit: IEEE-754 double
/// addition of two `f32` values never double-rounds when narrowed back to `f32`, so only NaN
/// needs the Gekko fallback.
#[inline]
fn add_f32(a: f32, b: f32) -> f32 {
    let r = a + b;
    if r.is_nan() {
        fp::fadds_f32(fp::lfs(a.to_bits()), fp::lfs(b.to_bits()))
    } else {
        r
    }
}

/// Single-precision `a - b` matching `stfs(fsubs(lfs(a), lfs(b)))` bit for bit.
#[inline]
fn sub_f32(a: f32, b: f32) -> f32 {
    let r = a - b;
    if r.is_nan() {
        fp::fsubs_f32(fp::lfs(a.to_bits()), fp::lfs(b.to_bits()))
    } else {
        r
    }
}

/// C's component-by-component addition (`lbVector_Add` and inline code).
impl Add for Vec3 {
    type Output = Vec3;
    #[doc(alias = "lbVector_Add")]
    #[inline]
    fn add(self, b: Vec3) -> Vec3 {
        Vec3::new(
            add_f32(self.x, b.x),
            add_f32(self.y, b.y),
            add_f32(self.z, b.z),
        )
    }
}

/// C's component-by-component subtraction.
impl Sub for Vec3 {
    type Output = Vec3;
    #[doc(alias = "lbVector_Sub")]
    #[doc(alias = "lbVector_Diff")]
    #[inline]
    fn sub(self, b: Vec3) -> Vec3 {
        Vec3::new(
            sub_f32(self.x, b.x),
            sub_f32(self.y, b.y),
            sub_f32(self.z, b.z),
        )
    }
}

impl Neg for Vec3 {
    type Output = Vec3;
    #[inline]
    fn neg(self) -> Vec3 {
        Vec3::new(-self.x, -self.y, -self.z)
    }
}

impl Vec3 {
    pub const ZERO: Vec3 = Vec3::new(0.0, 0.0, 0.0);

    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Vec3 { x, y, z }
    }

    #[inline]
    fn xy(self) -> Ps {
        load2(self.x, self.y)
    }

    #[inline]
    fn z1(self) -> Ps {
        load1(self.z)
    }

    #[inline]
    fn from_lanes(xy: Ps, z: Ps) -> Vec3 {
        Vec3::new(
            store_paired(xy.ps0),
            store_paired(xy.ps1),
            store_paired(z.ps0),
        )
    }

    /// `PSVECAdd`: the sum, stored through `psq_st`.
    #[doc(alias = "PSVECAdd")]
    #[inline]
    pub fn sdk_add(self, b: Vec3) -> Vec3 {
        each(self, b, fp::fadds, store_paired)
    }

    /// `PSVECSubtract`: the difference, stored through `psq_st`.
    #[doc(alias = "PSVECSubtract")]
    #[inline]
    pub fn sdk_sub(self, b: Vec3) -> Vec3 {
        each(self, b, fp::fsubs, store_paired)
    }

    /// Every component times `s`, `PSVECScale`.
    #[doc(alias = "PSVECScale")]
    #[inline]
    pub fn sdk_scale(self, s: f32) -> Vec3 {
        let s = splat(s);
        Vec3::from_lanes(fp::ps_muls0(self.xy(), s), fp::ps_muls0(self.z1(), s))
    }

    /// The dot product, `PSVECDotProduct`: (x·x' + y·y') + z·z'.
    #[doc(alias = "PSVECDotProduct")]
    #[inline]
    pub fn sdk_dot(self, b: Vec3) -> f32 {
        let yz = fp::ps_mul(load2(self.y, self.z), load2(b.y, b.z));
        let sum = fp::ps_madd(self.xy(), b.xy(), yz);
        store(fp::ps_sum0(sum, yz, yz).ps0)
    }

    /// The cross product, `PSVECCrossProduct`.
    #[doc(alias = "PSVECCrossProduct")]
    #[inline]
    pub fn sdk_cross(self, b: Vec3) -> Vec3 {
        let (bxy, az, axy, bz) = (b.xy(), splat(self.z), self.xy(), splat(b.z));
        let byx = fp::ps_merge10(bxy, bxy);
        let b_az = fp::ps_mul(bxy, az);
        let b_ax = fp::ps_muls0(bxy, axy);
        let first = fp::ps_msub(axy, bz, b_az);
        let second = fp::ps_msub(axy, byx, b_ax);
        let x = fp::ps_merge11(first, first);
        let yz = fp::ps_neg(fp::ps_merge01(first, second));
        Vec3::new(
            store_paired(x.ps0),
            store_paired(yz.ps0),
            store_paired(yz.ps1),
        )
    }

    /// The squared length's reciprocal square root, by one Newton step on `frsqrte`, as
    /// `PSVECNormalize` and `PSVECMag` compute it.
    fn length_squared_and_rsqrt(self, sum: Ps) -> (Ps, f64) {
        let e = fp::frsqrte(sum.ps0);
        let ee = fp::fmuls(e, e);
        let half_e = fp::fmuls(e, 0.5);
        let r = fp::fmuls(fp::fnmsubs(ee, sum.ps0, 3.0), half_e);
        (sum, r)
    }

    /// The unit vector, `PSVECNormalize`.
    #[doc(alias = "PSVECNormalize")]
    pub fn sdk_normalize(self) -> Vec3 {
        #[cfg(target_arch = "x86_64")]
        if fp::hw_fma_fast() {
            // SAFETY: `hw_fma_fast()` checked AVX2 and FMA3 and `FpMode::Hardware`.
            return unsafe { self.sdk_normalize_hw() };
        }
        let (xy, z) = (self.xy(), self.z1());
        let sq = fp::ps_mul(xy, xy);
        let sum = fp::ps_sum0(fp::ps_madd(z, z, sq), z, sq);
        let (_, r) = self.length_squared_and_rsqrt(sum);
        let r = Ps::splat(r);
        Vec3::from_lanes(fp::ps_muls0(xy, r), fp::ps_muls0(z, r))
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2,fma")]
    unsafe fn sdk_normalize_hw(self) -> Vec3 {
        use fp::hw;
        let (x, y, z) = (r(self.x), r(self.y), r(self.z));
        let sx = hw::fmuls_c32(x, x);
        let sy = hw::fmuls_c32(y, y);
        let sum0 = hw::fmadds_c32(z, z, sx);
        let sum_ps0 = hw::fadds(sum0, sy);
        let e = fp::frsqrte(sum_ps0);
        let ee = fp::fmuls(e, e);
        let half_e = hw::fmuls_c32(e, 0.5);
        let inv = hw::fmuls_c32(hw::fnmsubs_c32(ee, sum_ps0, 3.0), half_e);
        Vec3::new(
            f32::from_bits(hw::stfs_ftz_hw(hw::fmuls_c32(x, inv))),
            f32::from_bits(hw::stfs_ftz_hw(hw::fmuls_c32(y, inv))),
            f32::from_bits(hw::stfs_ftz_hw(hw::fmuls_c32(z, inv))),
        )
    }

    /// The length, `PSVECMag`: zero for a zero vector.
    #[doc(alias = "PSVECMag")]
    pub fn sdk_length(self) -> f32 {
        let sq = fp::ps_mul(self.xy(), self.xy());
        let z = splat(self.z);
        let sum = fp::ps_sum0(fp::ps_madd(z, z, sq), sq, sq);
        let (sum, r) = self.length_squared_and_rsqrt(sum);
        let r = fp::fsel(r, r, sum.ps0);
        store(fp::fmuls(sum.ps0, r))
    }
}

/// A float as a register holds it after `lfs`.
#[inline]
fn r(x: f32) -> f64 {
    fp::lfs(x.to_bits())
}

/// The game's own vector helpers (`melee/lb/lbvector.c` and its inline functions).
impl Vec3 {
    /// The length as `lbVector_Len` computes it: sqrt(z² + (x² + y²)), nothing fused.
    #[inline]
    pub fn length(self) -> f32 {
        // Products and sums of two `f32` values never double-round through `f64`, so native `f32`
        // arithmetic is bit-identical to `fadds`/`fmuls` whenever the sum is non-NaN.
        let sq = self.z * self.z + (self.x * self.x + self.y * self.y);
        if !sq.is_nan() {
            return math::sqrt(sq);
        }
        let (x, y, z) = (r(self.x), r(self.y), r(self.z));
        let xy = fp::fadds(fp::fmuls(x, x), fp::fmuls(y, y));
        math::sqrt(fp::fadds_f32(fp::fmuls(z, z), xy))
    }

    /// The length with the squares fused, as other inline copies compute it:
    /// sqrt(z·z + (x·x + y·y)).
    #[inline]
    pub fn length_fused(self) -> f32 {
        let (x, y, z) = (r(self.x), r(self.y), r(self.z));
        let sq = fp::fmadds_f32(z, z, fp::fmadds(x, x, fp::fmuls(y, y)));
        math::sqrt(sq)
    }

    /// Scales to unit length and returns the old length, `lbVector_Normalize`; a zero vector
    /// stays as it is and returns 0.
    #[doc(alias = "lbVector_Normalize")]
    #[inline]
    pub fn normalize(&mut self) -> f32 {
        let len_f32 = self.length();
        let len = r(len_f32);
        if len == 0.0 {
            return 0.0;
        }
        let inv = fp::fdivs(1.0, len);
        self.x = fp::fmuls_f32(r(self.x), inv);
        self.y = fp::fmuls_f32(r(self.y), inv);
        self.z = fp::fmuls_f32(r(self.z), inv);
        len_f32
    }

    /// The same in the XY plane, `lbVector_NormalizeXY`; z is left alone.
    #[doc(alias = "lbVector_NormalizeXY")]
    #[inline]
    pub fn normalize_xy(&mut self) -> f32 {
        let len_f32 = self.length_xy_accurate();
        let len = r(len_f32);
        if len == 0.0 {
            return 0.0;
        }
        let inv = fp::fdivs(1.0, len);
        self.x = fp::fmuls_f32(r(self.x), inv);
        self.y = fp::fmuls_f32(r(self.y), inv);
        len_f32
    }

    /// sqrt(x² + y²) with `sqrtf_accurate`.
    #[inline]
    fn length_xy_accurate(self) -> f32 {
        let (x, y) = (r(self.x), r(self.y));
        math::sqrt_accurate(fp::fadds_f32(fp::fmuls(x, x), fp::fmuls(y, y)))
    }

    /// x and y summed, z kept, `lbVector_Add_xy`.
    #[doc(alias = "lbVector_Add_xy")]
    #[inline]
    pub fn add_xy(self, b: Vec3) -> Vec3 {
        Vec3::new(add_f32(self.x, b.x), add_f32(self.y, b.y), self.z)
    }

    /// The normalized cross product, `lbVector_CrossprodNormalized`.
    #[doc(alias = "lbVector_CrossprodNormalized")]
    pub fn cross_normalized(self, b: Vec3) -> Vec3 {
        let mut c = self.sdk_cross(b);
        c.normalize();
        c
    }

    /// Clamps a cosine to [-1, 1] and takes its arc cosine.
    fn acos_clamped(mut cosine: f64) -> f32 {
        if cosine > 1.0 {
            cosine = 1.0;
        }
        if cosine < fp::fneg(1.0) {
            cosine = fp::fneg(1.0);
        }
        math::acos(store(cosine))
    }

    /// The angle between two vectors, `lbVector_Angle`: 0 when either is about zero.
    // A NaN length returns 0, as the original's branch does.
    #[allow(clippy::neg_cmp_op_on_partial_ord)]
    #[doc(alias = "lbVector_Angle")]
    pub fn angle(self, b: Vec3) -> f32 {
        let lb = r(b.length());
        let la = r(self.length());
        self.angle_with_lengths(la, b, lb)
    }

    /// [`Vec3::angle`] when the callers already hold `r(self.length())` and `r(b.length())`.
    #[allow(clippy::neg_cmp_op_on_partial_ord)]
    #[inline]
    pub(crate) fn angle_with_lengths(self, la: f64, b: Vec3, lb: f64) -> f32 {
        let lengths = fp::fmuls(la, lb);
        if !(lengths > f64::from(1.0e-10_f32)) {
            return 0.0;
        }
        let a = self;
        let dot = fp::fmadds(
            r(a.z),
            r(b.z),
            fp::fmadds(r(a.x), r(b.x), fp::fmuls(r(a.y), r(b.y))),
        );
        Vec3::acos_clamped(fp::fdivs(dot, lengths))
    }

    /// The angle between two vectors in the XY plane, `lbVector_AngleXY`.
    #[doc(alias = "lbVector_AngleXY")]
    pub fn angle_xy(self, b: Vec3) -> f32 {
        let lb = r(b.length_xy_accurate());
        let lengths = fp::fmuls(r(self.length_xy_accurate()), lb);
        if lengths == 0.0 {
            return 0.0;
        }
        let dot = fp::fmadds(r(self.x), r(b.x), fp::fmuls(r(self.y), r(b.y)));
        Vec3::acos_clamped(fp::fdivs(dot, lengths))
    }

    /// The cosine of the angle in the XY plane, unclamped, `lbVector_CosAngle`.
    #[doc(alias = "lbVector_CosAngle")]
    pub fn cos_angle_xy(self, b: Vec3) -> f32 {
        let len_xy = |v: Vec3| {
            let (x, y) = (r(v.x), r(v.y));
            r(math::sqrt(store(fp::fadds(
                fp::fmuls(x, x),
                fp::fmuls(y, y),
            ))))
        };
        let lb = len_xy(b);
        let lengths = fp::fmuls(len_xy(self), lb);
        let dot = fp::fmadds(r(self.x), r(b.x), fp::fmuls(r(self.y), r(b.y)));
        store(fp::fdivs(dot, lengths))
    }

    /// Reflects x and y across the line through the origin normal to `unit_axis`,
    /// `lbVector_Mirror`.
    #[doc(alias = "lbVector_Mirror")]
    pub fn mirror_xy(&mut self, unit_axis: Vec3) {
        let (ux, uy) = (r(unit_axis.x), r(unit_axis.y));
        let dot = fp::fmadds(ux, r(self.x), fp::fmuls(uy, r(self.y)));
        let f = fp::fmuls(fp::fneg(2.0), dot);
        self.x = store(fp::fmadds(ux, f, r(self.x)));
        self.y = store(fp::fmadds(uy, f, r(self.y)));
    }

    /// `self + (b - self)·t`, `lbVector_Lerp`.
    #[doc(alias = "lbVector_Lerp")]
    pub fn lerp(self, b: Vec3, t: f32) -> Vec3 {
        let d = b - self;
        let t = r(t);
        let scaled = Vec3::new(
            store(fp::fmuls(r(d.x), t)),
            store(fp::fmuls(r(d.y), t)),
            store(fp::fmuls(r(d.z), t)),
        );
        scaled + self
    }

    /// The point on the line through `a` and `b` closest to `c`, and its distance from `c`,
    /// `lbVector_8000E838`. When `a` and `b` nearly coincide, the point is `a`.
    #[doc(alias = "lbVector_8000E838")]
    pub fn closest_on_line(a: Vec3, b: Vec3, c: Vec3) -> (Vec3, f32) {
        let ba = b - a;
        let (bx, by, bz) = (r(ba.x), r(ba.y), r(ba.z));
        let sq = fp::fmadds(bz, bz, fp::fmadds(bx, bx, fp::fmuls(by, by)));
        let ca = c - a;
        let tiny = f64::from(1.0e-5_f32);
        if sq < tiny && sq > fp::fneg(tiny) {
            return (a, ca.length_fused());
        }
        let dot = fp::fmadds(bz, r(ca.z), fp::fmadds(bx, r(ca.x), fp::fmuls(by, r(ca.y))));
        let f = fp::fdivs(dot, sq);
        let d = Vec3::new(
            store(fp::fmadds(bx, f, r(a.x))),
            store(fp::fmadds(by, f, r(a.y))),
            store(fp::fmadds(bz, f, r(a.z))),
        );
        (d, (c - d).length_fused())
    }

    /// Rotates by `angle` radians about a coordinate axis with lbvector's approximate sine
    /// and cosine, `lbVector_Rotate`.
    #[doc(alias = "lbVector_Rotate")]
    pub fn rotate(&mut self, axis: Axis, angle: f32) {
        let a = r(angle);
        let (s, c) = (approx_sin(a), approx_cos(a));
        let (x, y, z) = (r(self.x), r(self.y), r(self.z));
        *self = match axis {
            Axis::X => Vec3::new(
                moved(self.x),
                store(fp::fmsubs(y, c, fp::fmuls(z, s))),
                store(fp::fmadds(y, s, fp::fmuls(z, c))),
            ),
            Axis::Y => Vec3::new(
                store(fp::fmadds(x, c, fp::fmuls(z, s))),
                moved(self.y),
                store(fp::fmsubs(z, c, fp::fmuls(x, s))),
            ),
            Axis::Z => Vec3::new(
                store(fp::fmsubs(x, c, fp::fmuls(y, s))),
                store(fp::fmadds(x, s, fp::fmuls(y, c))),
                moved(self.z),
            ),
        };
    }

    /// Rotates by `angle` radians about `unit_axis`, `lbVector_RotateAboutUnitAxis`: two
    /// rotations bring the axis onto z, the third turns by `angle`, and the first two are
    /// undone.
    #[doc(alias = "lbVector_RotateAboutUnitAxis")]
    pub fn rotate_about(&mut self, unit_axis: Vec3, angle: f32) {
        #[cfg(target_arch = "x86_64")]
        if fp::hw_fma_fast() {
            // SAFETY: `hw_fma_fast()` checked AVX2 and FMA3 and `FpMode::Hardware`.
            unsafe { self.rotate_about_hw(unit_axis, angle) };
            return;
        }
        let (ay, az) = (r(unit_axis.y), r(unit_axis.z));
        let len_yz = r(math::sqrt(store(fp::fadds(
            fp::fmuls(ay, ay),
            fp::fmuls(az, az),
        ))));
        let a = r(angle);
        let (s, c) = (approx_sin(a), approx_cos(a));
        let tilted = len_yz > f64::from(1.0e-10_f32);
        // The axis's direction in the yz plane, when it has one.
        let (uy, uz) = if tilted {
            (fp::fdivs(az, len_yz), fp::fdivs(ay, len_yz))
        } else {
            (0.0, 0.0)
        };
        let (x, mut y, mut z) = (r(self.x), r(self.y), r(self.z));
        if tilted {
            (y, z) = (
                fp::fmsubs(y, uy, fp::fmuls(z, uz)),
                fp::fmadds(y, uz, fp::fmuls(z, uy)),
            );
        }
        let ax = r(unit_axis.x);
        let z2 = fp::fmadds(x, ax, fp::fmuls(z, len_yz));
        let x2 = fp::fmsubs(x, len_yz, fp::fmuls(z, ax));
        let x3 = fp::fmsubs(x2, c, fp::fmuls(y, s));
        let y3 = fp::fmadds(x2, s, fp::fmuls(y, c));
        let x4 = fp::fmadds(x3, len_yz, fp::fmuls(z2, ax));
        let z4 = fp::fmadds(fp::fneg(x3), ax, fp::fmuls(z2, len_yz));
        *self = if tilted {
            Vec3::new(
                store(x4),
                store(fp::fmadds(y3, uy, fp::fmuls(z4, uz))),
                store(fp::fmadds(fp::fneg(y3), uz, fp::fmuls(z4, uy))),
            )
        } else {
            Vec3::new(store(x4), store(y3), store(z4))
        };
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2,fma")]
    unsafe fn rotate_about_hw(&mut self, unit_axis: Vec3, angle: f32) {
        use fp::hw;
        let sq_yz = unit_axis.y * unit_axis.y + unit_axis.z * unit_axis.z;
        let len_yz_f32 = if !sq_yz.is_nan() {
            let xr = f64::from(sq_yz);
            if xr > 0.0 && xr <= 1e100 {
                unsafe { math::sqrt_newton_fast_hw::<3>(xr) as f32 }
            } else {
                math::sqrt(sq_yz)
            }
        } else {
            let (ay, az) = (r(unit_axis.y), r(unit_axis.z));
            math::sqrt(hw::fadds_f32(hw::fmuls_c32(ay, ay), hw::fmuls_c32(az, az)))
        };
        let len_yz = r(len_yz_f32);
        let a = r(angle);
        let (s, c) = unsafe { (approx_sin_hw(a), approx_cos_hw(a)) };
        let tilted = len_yz > f64::from(1.0e-10_f32);
        let (uy, uz) = if tilted {
            (
                hw::fdivs(r(unit_axis.z), len_yz),
                hw::fdivs(r(unit_axis.y), len_yz),
            )
        } else {
            (0.0, 0.0)
        };
        let (x, mut y, mut z) = (r(self.x), r(self.y), r(self.z));
        if tilted {
            (y, z) = (
                hw::fmsubs_c32(y, uy, hw::fmuls_c32(z, uz)),
                hw::fmadds_c32(y, uz, hw::fmuls_c32(z, uy)),
            );
        }
        let ax = r(unit_axis.x);
        let z2 = hw::fmadds_c32(x, ax, hw::fmuls_c32(z, len_yz));
        let x2 = hw::fmsubs_c32(x, len_yz, hw::fmuls_c32(z, ax));
        let x3 = hw::fmsubs_c32(x2, c, hw::fmuls_c32(y, s));
        let y3 = hw::fmadds_c32(x2, s, hw::fmuls_c32(y, c));
        let x4 = hw::fmadds_c32(x3, len_yz, hw::fmuls_c32(z2, ax));
        let z4 = hw::fmadds_c32(fp::fneg(x3), ax, hw::fmuls_c32(z2, len_yz));
        *self = if tilted {
            Vec3::new(
                hw::mem_single_hw(x4),
                hw::fmadds_c32_f32(y3, uy, hw::fmuls_c32(z4, uz)),
                hw::fmadds_c32_f32(fp::fneg(y3), uz, hw::fmuls_c32(z4, uy)),
            )
        } else {
            Vec3::new(
                hw::mem_single_hw(x4),
                hw::mem_single_hw(y3),
                hw::mem_single_hw(z4),
            )
        };
    }

    /// Rotates about x, then y, then z by `angles`, `lbVector_ApplyEulerRotation`.
    #[doc(alias = "lbVector_ApplyEulerRotation")]
    pub fn rotate_euler(&mut self, angles: Vec3) {
        self.rotate(Axis::X, angles.x);
        self.rotate(Axis::Y, angles.y);
        self.rotate(Axis::Z, angles.z);
    }

    /// The point at `t` (clamped to [0, 1]) on the parabola through `p[0]`, `p[1]` and `p[2]`
    /// at 0, ½ and 1, `lbVector_8000DE38`.
    // The original's two comparisons, which pass a NaN through.
    #[allow(clippy::manual_clamp)]
    #[doc(alias = "lbVector_8000DE38")]
    pub fn quadratic(p: [Vec3; 3], t: f32) -> Vec3 {
        let mut t = r(t);
        if t > 1.0 {
            t = 1.0;
        } else if t < 0.0 {
            t = 0.0;
        }
        let lane = |p0: f32, p1: f32, p2: f32| {
            let (p0, p1, p2) = (r(p0), r(p1), r(p2));
            let a = fp::fmadds(2.0, p2, fp::fmsubs(2.0, p0, fp::fmuls(4.0, p1)));
            let b = fp::fsubs(fp::fmadds(fp::fneg(3.0), p0, fp::fmuls(4.0, p1)), p2);
            store(fp::fadds(
                p0,
                fp::fmadds(t, fp::fmuls(a, t), fp::fmuls(b, t)),
            ))
        };
        Vec3::new(
            lane(p[0].x, p[1].x, p[2].x),
            lane(p[0].y, p[1].y, p[2].y),
            lane(p[0].z, p[1].z, p[2].z),
        )
    }

    /// Euler angles (x, then y, then z) that rotate the standard basis onto the orthonormal
    /// basis (`b`, `c`, `a`), `lbVector_EulerAnglesFromONB`.
    #[doc(alias = "lbVector_EulerAnglesFromONB")]
    pub fn euler_angles_from_basis(a: Vec3, b: Vec3, c: Vec3) -> Vec3 {
        let bz = r(b.z);
        if bz == fp::fneg(1.0) || bz == 1.0 {
            let half_pi = std::f32::consts::FRAC_PI_2;
            if bz == fp::fneg(1.0) {
                Vec3::new(math::atan2(c.x, c.y), half_pi, 0.0)
            } else {
                Vec3::new(math::atan2(negated(c.x), c.y), negated(half_pi), 0.0)
            }
        } else {
            Vec3::new(
                math::atan2(c.z, a.z),
                math::asin(negated(b.z)),
                math::atan2(b.y, b.x),
            )
        }
    }

    /// The same for the basis (`c × a` normalized, `c`, `a`),
    /// `lbVector_EulerAnglesFromPartialONB`.
    #[doc(alias = "lbVector_EulerAnglesFromPartialONB")]
    pub fn euler_angles_from_partial_basis(a: Vec3, c: Vec3) -> Vec3 {
        let mut b = c.sdk_cross(a);
        b.normalize();
        Vec3::euler_angles_from_basis(a, b, c)
    }
}

/// A float's negation as `fneg` makes it in a register, for a function that takes it as a
/// `float` argument.
fn negated(x: f32) -> f32 {
    f32::from_bits(x.to_bits() ^ 0x8000_0000)
}

/// lbvector's inline polynomial sine (`lbvector_sin`): the angle wrapped once into [-π, π].
fn approx_sin(angle: f64) -> f64 {
    approx_sin_wrapped(wrap_once(angle))
}

/// lbvector's inline cosine (`lbvector_cos`): the sine of the angle plus π/2.
fn approx_cos(angle: f64) -> f64 {
    let shifted = fp::frsp(fp::fadd(angle, std::f64::consts::FRAC_PI_2));
    approx_sin_wrapped(wrap_once(shifted))
}

fn wrap_once(angle: f64) -> f64 {
    use std::f64::consts::{PI, TAU};
    if angle > PI {
        fp::frsp(fp::fsub(angle, TAU))
    } else if angle < fp::fneg(PI) {
        fp::frsp(fp::fadd(angle, TAU))
    } else {
        angle
    }
}

/// a·0.987862 − a³·0.155271 + a⁵·0.005643, as MWCC fused it.
fn approx_sin_wrapped(a: f64) -> f64 {
    let (c1, c3, c5) = (
        f64::from(0.987_862_f32),
        f64::from(0.155_271_f32),
        f64::from(0.005_643_f32),
    );
    let a5 = fp::fmuls(a, fp::fmuls(a, fp::fmuls(fp::fmuls(c5, a), a)));
    let a3 = fp::fmuls(a, fp::fmuls(fp::fmuls(c3, a), a));
    fp::fmadds(a, a5, fp::fmsubs(c1, a, a3))
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[inline]
unsafe fn wrap_once_hw(angle: f64) -> f64 {
    use fp::hw;
    use std::f64::consts::{PI, TAU};
    if angle > PI {
        hw::frsp(hw::fsub(angle, TAU))
    } else if angle < fp::fneg(PI) {
        hw::frsp(hw::fadd(angle, TAU))
    } else {
        angle
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[inline]
unsafe fn approx_sin_wrapped_hw(a: f64) -> f64 {
    use fp::hw;
    let (c1, c3, c5) = (
        f64::from(0.987_862_f32),
        f64::from(0.155_271_f32),
        f64::from(0.005_643_f32),
    );
    let a5 = hw::fmuls_c32(a, hw::fmuls_c32(a, hw::fmuls_c32(hw::fmuls_c32(c5, a), a)));
    let a3 = hw::fmuls_c32(a, hw::fmuls_c32(hw::fmuls_c32(c3, a), a));
    hw::fmadds_c32(a, a5, hw::fmsubs_c32(c1, a, a3))
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[inline]
unsafe fn approx_sin_hw(angle: f64) -> f64 {
    unsafe { approx_sin_wrapped_hw(wrap_once_hw(angle)) }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[inline]
unsafe fn approx_cos_hw(angle: f64) -> f64 {
    use fp::hw;
    let shifted = hw::frsp(hw::fadd(angle, std::f64::consts::FRAC_PI_2));
    unsafe { approx_sin_wrapped_hw(wrap_once_hw(shifted)) }
}

impl Mtx34 {
    /// The rotation by Euler angles about x, then y, then z with lbvector's approximate sine
    /// and cosine, translation zero, `lbVector_CreateEulerMatrix`. The original reads the
    /// angles from a `Quaternion`'s x, y and z.
    #[doc(alias = "lbVector_CreateEulerMatrix")]
    pub fn from_euler_approx(angles: Vec3) -> Mtx34 {
        #[cfg(target_arch = "x86_64")]
        if fp::hw_fma_fast() {
            // SAFETY: `hw_fma_fast()` checked AVX2 and FMA3 and `FpMode::Hardware`.
            return unsafe { Self::from_euler_approx_hw(angles) };
        }
        let (sx, cx) = (approx_sin(r(angles.x)), approx_cos(r(angles.x)));
        let (sy, cy) = (approx_sin(r(angles.y)), approx_cos(r(angles.y)));
        let (sz, cz) = (approx_sin(r(angles.z)), approx_cos(r(angles.z)));
        let sxsy = fp::fmuls(sx, sy);
        let cxsy = fp::fmuls(cx, sy);
        Mtx34 {
            m: [
                [
                    store(fp::fmuls(cy, cz)),
                    store(fp::fmsubs(cz, sxsy, fp::fmuls(cx, sz))),
                    store(fp::fmadds(cz, cxsy, fp::fmuls(sx, sz))),
                    0.0,
                ],
                [
                    store(fp::fmuls(cy, sz)),
                    store(fp::fmadds(sz, sxsy, fp::fmuls(cx, cz))),
                    store(fp::fmsubs(sz, cxsy, fp::fmuls(sx, cz))),
                    0.0,
                ],
                [
                    store(fp::fneg(sy)),
                    store(fp::fmuls(sx, cy)),
                    store(fp::fmuls(cx, cy)),
                    0.0,
                ],
            ],
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2,fma")]
    unsafe fn from_euler_approx_hw(angles: Vec3) -> Mtx34 {
        use fp::hw;
        let (ax, ay, az) = (r(angles.x), r(angles.y), r(angles.z));
        let (sx, cx) = unsafe { (approx_sin_hw(ax), approx_cos_hw(ax)) };
        let (sy, cy) = unsafe { (approx_sin_hw(ay), approx_cos_hw(ay)) };
        let (sz, cz) = unsafe { (approx_sin_hw(az), approx_cos_hw(az)) };
        let sxsy = hw::fmuls_c32(sx, sy);
        let cxsy = hw::fmuls_c32(cx, sy);
        Mtx34 {
            m: [
                [
                    hw::fmuls_c32_f32(cy, cz),
                    hw::fmsubs_c32_f32(cz, sxsy, hw::fmuls_c32(cx, sz)),
                    hw::fmadds_c32_f32(cz, cxsy, hw::fmuls_c32(sx, sz)),
                    0.0,
                ],
                [
                    hw::fmuls_c32_f32(cy, sz),
                    hw::fmadds_c32_f32(sz, sxsy, hw::fmuls_c32(cx, cz)),
                    hw::fmsubs_c32_f32(sz, cxsy, hw::fmuls_c32(sx, cz)),
                    0.0,
                ],
                [
                    hw::mem_single_hw(fp::fneg(sy)),
                    hw::fmuls_c32_f32(sx, cy),
                    hw::fmuls_c32_f32(cx, cy),
                    0.0,
                ],
            ],
        }
    }
}
