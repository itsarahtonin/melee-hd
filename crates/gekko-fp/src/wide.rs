//! `PSMTXConcat`'s paired-single sequence in 128-bit lanes (two doubles), on x86-64 with AVX2
//! and FMA3.
//!
//! Each output row of `a · b` is, per column `j` (the routine's `ps_muls0`, `ps_madds1`,
//! `ps_madds0` and, for the translation column pair, `ps_madds1` with `(0, 1)`):
//!
//! ```text
//! s1 = frsp(b[0][j] · a[i][0])
//! s2 = frsp(fma(b[1][j], a[i][1], s1))
//! s3 = frsp(fma(b[2][j], a[i][2], s2))
//! s4 = frsp(fma(u[j], a[i][3], s3))     columns 2 and 3 only, u = (0, 1)
//! ```
//!
//! the same operations, in the same order, as the scalar lanes do them: fused exactly where
//! they fuse, rounded to single exactly where they round. What the scalar ops do beyond the
//! plain IEEE arithmetic is left to them: any input not a normal float or zero, any fused
//! result exactly halfway between two singles whose double rounding lost something (the
//! Gekko's fix-up, [`crate::fmadds`]), or any output not a normal single or zero (NaN,
//! infinity, a subnormal, which the store and the modes treat apart) returns `None`, and the
//! caller runs the scalar routine. Otherwise every frC operand is already a single (its
//! rounding is itself), every product of two singles is exact, and the result is the scalar
//! routine's bit for bit, in both modes.
//!
//! So there are two paths, picked at run time: these lanes (any x86-64 with AVX2 and FMA3; the
//! same instructions on every such processor, no wider variant), and the scalar lanes
//! (anything else, a thread on [`crate::set_portable_fma`], `GEKKO_SCALAR_LANES` set in the
//! environment, or [`set_wide_lanes`] off). `tests` here and melee-sim's
//! `concat_paths_agree` hold them to the same bits.
//!
//! The lanes are 128 bits wide: 256-bit fused multiply-adds can lower the clock of a
//! processor with AVX-512 (the worker's Skylake-X), and a 256-bit version wasn't faster
//! (docs/performance.md).

#[cfg(target_arch = "x86_64")]
use std::sync::atomic::{AtomicU8, Ordering};

/// Whether the wide lanes run: not yet decided, on, or off.
#[cfg(target_arch = "x86_64")]
static WIDE: AtomicU8 = AtomicU8::new(UNDECIDED);
#[cfg(target_arch = "x86_64")]
const UNDECIDED: u8 = 0;
#[cfg(target_arch = "x86_64")]
const ON: u8 = 1;
#[cfg(target_arch = "x86_64")]
const OFF: u8 = 2;

/// Turns the wide lanes on (where the processor has them) or off for every thread, so tests
/// and checks can run the scalar path on a processor that would take the wide one.
pub fn set_wide_lanes(on: bool) {
    #[cfg(target_arch = "x86_64")]
    {
        WIDE.store(if on && supported() { ON } else { OFF }, Ordering::Relaxed);
        crate::set_hw_fast_wide(on);
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = on;
}

/// Whether [`mtx_concat`] can take the wide lanes on this thread now.
pub fn wide_lanes() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        available()
    }
    #[cfg(not(target_arch = "x86_64"))]
    false
}

/// `a · b` as `PSMTXConcat` computes it, or `None` where the scalar lanes must run.
#[inline]
pub fn mtx_concat(a: &[[f32; 4]; 3], b: &[[f32; 4]; 3]) -> Option<[[f32; 4]; 3]> {
    #[cfg(target_arch = "x86_64")]
    {
        if !available() {
            return None;
        }
        // SAFETY: `available` checked AVX2 and FMA3.
        unsafe { concat_fma_unchecked(a, b) }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (a, b);
        None
    }
}

/// `m · v` (with translation) as `PSMTXMultVec` computes it, or `None` where the scalar lanes
/// must run.
#[inline]
pub fn mtx_transform(m: &[[f32; 4]; 3], v: [f32; 3]) -> Option<[f32; 3]> {
    #[cfg(target_arch = "x86_64")]
    {
        if !available() {
            return None;
        }
        // SAFETY: `available` checked AVX2 and FMA3.
        unsafe { transform_fma(m, v) }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (m, v);
        None
    }
}

/// AVX2 and FMA3.
#[cfg(target_arch = "x86_64")]
fn supported() -> bool {
    std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma")
}

/// Whether the wide lanes may run: on (the processor has them and nothing turned them off),
/// and the thread's fused multiply-adds on the hardware path ([`crate::portable_fma`]).
#[cfg(target_arch = "x86_64")]
#[inline]
fn available() -> bool {
    let mut w = WIDE.load(Ordering::Relaxed);
    if w == UNDECIDED {
        let detected = if supported() && !crate::env_flag_set("GEKKO_SCALAR_LANES") {
            ON
        } else {
            OFF
        };
        w = match WIDE.compare_exchange(UNDECIDED, detected, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => detected,
            Err(existing) => existing,
        };
    }
    w == ON && !crate::portable_fma()
}

/// 256-bit AVX2+FMA `PSMTXConcat`, inlinable into callers that already hold `avx2,fma` and
/// verified [`crate::hw_fma_fast`] / [`wide_lanes`].
///
/// # Safety
///
/// The processor must support AVX2 and FMA3.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[inline]
pub unsafe fn concat_fma_unchecked(a: &[[f32; 4]; 3], b: &[[f32; 4]; 3]) -> Option<[[f32; 4]; 3]> {
    use std::arch::x86_64::*;
    // SAFETY (the whole body): the intrinsics need only AVX2 and FMA3, which the caller
    // checked; the loads and stores are of four-float rows.
    unsafe {
        let load = |r: &[f32; 4]| _mm_loadu_ps(r.as_ptr());
        let abs_mask = _mm_set1_epi32(0x7FFF_FFFF);
        let max_finite = _mm_set1_epi32(0x7F7F_FFFF);
        let min_normal = _mm_set1_epi32(0x0080_0000);
        let zero = _mm_setzero_si128();
        // Batch input validation across all 6 rows: any Inf/NaN pushes `max_m > max_finite`;
        // any subnormal pulls `min_nz < min_normal` (zeros are lifted to `0xFFFF_FFFF` so
        // unsigned `_mm_min_epu32` ignores them).
        let (ar, br) = (a.map(|r| load(&r)), b.map(|r| load(&r)));
        let mut max_m = zero;
        let mut min_nz = _mm_set1_epi32(-1);
        for v in ar.iter().chain(&br) {
            let m = _mm_and_si128(_mm_castps_si128(*v), abs_mask);
            max_m = _mm_max_epi32(max_m, m);
            let nz = _mm_or_si128(m, _mm_cmpeq_epi32(m, zero));
            min_nz = _mm_min_epu32(min_nz, nz);
        }
        let in_bad = _mm_or_si128(
            _mm_cmpgt_epi32(max_m, max_finite),
            _mm_cmpgt_epi32(min_normal, _mm_min_epu32(min_nz, min_normal)),
        );
        if _mm_testz_si128(in_bad, in_bad) == 0 {
            return None;
        }
        // Each row of `b` as 4 doubles (all 4 columns at once in a 256-bit register).
        let b0 = _mm256_cvtps_pd(br[0]);
        let b1 = _mm256_cvtps_pd(br[1]);
        let b2 = _mm256_cvtps_pd(br[2]);
        let frsp = |x: __m256d| _mm256_cvtps_pd(_mm256_cvtpd_ps(x));
        let low29 = _mm256_set1_epi64x(0x1FFF_FFFF);
        let half = _mm256_set1_epi64x(0x1000_0000);
        // Column 3 adds `a[i][3]` (`u = (0, 0, 0, 1)`); summing two `f32` values in `f64` never
        // loses bits below 2^-53 at a halfway point, so `r3` needs no halfway check.
        let unit = _mm256_set_pd(1.0, 0.0, 0.0, 0.0);
        let mut half_flags = _mm256_setzero_si256();
        let mut out_max = zero;
        let mut out_min = _mm_set1_epi32(-1);
        let mut out = [[0.0f32; 4]; 3];
        for (o, ai) in out.iter_mut().zip(a) {
            let c0 = _mm256_set1_pd(f64::from(ai[0]));
            let c1 = _mm256_set1_pd(f64::from(ai[1]));
            let c2 = _mm256_set1_pd(f64::from(ai[2]));
            let c3 = _mm256_set1_pd(f64::from(ai[3]));
            let s1 = frsp(_mm256_mul_pd(b0, c0));
            let r1 = _mm256_fmadd_pd(b1, c1, s1);
            half_flags = _mm256_or_si256(
                half_flags,
                _mm256_cmpeq_epi64(_mm256_and_si256(_mm256_castpd_si256(r1), low29), half),
            );
            let s2 = frsp(r1);
            let r2 = _mm256_fmadd_pd(b2, c2, s2);
            half_flags = _mm256_or_si256(
                half_flags,
                _mm256_cmpeq_epi64(_mm256_and_si256(_mm256_castpd_si256(r2), low29), half),
            );
            let s3 = frsp(r2);
            let r3 = _mm256_fmadd_pd(unit, c3, s3);
            // Columns 0 and 1 never run the `unit` FMA (preserving `-0.0`); columns 2 and 3 do.
            let res = _mm256_blend_pd::<0b1100>(s3, r3);
            let row = _mm256_cvtpd_ps(res);
            let m = _mm_and_si128(_mm_castps_si128(row), abs_mask);
            out_max = _mm_max_epi32(out_max, m);
            out_min = _mm_min_epu32(out_min, _mm_or_si128(m, _mm_cmpeq_epi32(m, zero)));
            _mm_storeu_ps(o.as_mut_ptr(), row);
        }
        let out_bad = _mm_or_si128(
            _mm_cmpgt_epi32(out_max, max_finite),
            _mm_cmpgt_epi32(min_normal, _mm_min_epu32(out_min, min_normal)),
        );
        if _mm_testz_si128(out_bad, out_bad) == 0 {
            return None;
        }
        // Only run TwoSum double-rounding error verification on the rare hardware-mode calls where
        // a fused multiply-add actually landed halfway between two singles; Slippi never applies
        // the Gekko halfway fix-up.
        if _mm256_testz_si256(half_flags, half_flags) == 0
            && !crate::slippi()
            && !concat_fma_halfway_exact(b0, b1, b2, a)
        {
            return None;
        }
        Some(out)
    }
}

/// Checks whether every halfway fused step in `a · b` had zero double-rounding error (so rounding
/// to even matches the Gekko's fix-up and the wide result stands without falling back to scalar).
#[cfg(target_arch = "x86_64")]
#[cold]
#[inline(never)]
#[target_feature(enable = "avx2,fma")]
unsafe fn concat_fma_halfway_exact(
    b0: std::arch::x86_64::__m256d,
    b1: std::arch::x86_64::__m256d,
    b2: std::arch::x86_64::__m256d,
    a: &[[f32; 4]; 3],
) -> bool {
    use std::arch::x86_64::*;
    let frsp = |x: __m256d| _mm256_cvtps_pd(_mm256_cvtpd_ps(x));
    let low29 = _mm256_set1_epi64x(0x1FFF_FFFF);
    let half = _mm256_set1_epi64x(0x1000_0000);
    let zero_d = _mm256_setzero_pd();
    let mut off_flags = _mm256_setzero_si256();
    let check = |x: __m256d, c: __m256d, s: __m256d, r: __m256d| {
        let halfway = _mm256_cmpeq_epi64(_mm256_and_si256(_mm256_castpd_si256(r), low29), half);
        let a_prime = _mm256_sub_pd(s, r);
        let b_prime = _mm256_add_pd(r, a_prime);
        let error = _mm256_add_pd(_mm256_fmadd_pd(x, c, a_prime), _mm256_sub_pd(s, b_prime));
        let off = _mm256_castpd_si256(_mm256_cmp_pd::<_CMP_NEQ_UQ>(error, zero_d));
        _mm256_and_si256(halfway, off)
    };
    for ai in a {
        let c0 = _mm256_set1_pd(f64::from(ai[0]));
        let c1 = _mm256_set1_pd(f64::from(ai[1]));
        let c2 = _mm256_set1_pd(f64::from(ai[2]));
        let s1 = frsp(_mm256_mul_pd(b0, c0));
        let r1 = _mm256_fmadd_pd(b1, c1, s1);
        off_flags = _mm256_or_si256(off_flags, check(b1, c1, s1, r1));
        let s2 = frsp(r1);
        let r2 = _mm256_fmadd_pd(b2, c2, s2);
        off_flags = _mm256_or_si256(off_flags, check(b2, c2, s2, r2));
    }
    _mm256_testz_si256(off_flags, off_flags) != 0
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn transform_fma(m: &[[f32; 4]; 3], v: [f32; 3]) -> Option<[f32; 3]> {
    use std::arch::x86_64::*;
    unsafe {
        let r0 = _mm_loadu_ps(m[0].as_ptr());
        let r1 = _mm_loadu_ps(m[1].as_ptr());
        let r2 = _mm_loadu_ps(m[2].as_ptr());
        let vv = _mm_set_ps(1.0, v[2], v[1], v[0]);
        let abs_mask = _mm_set1_epi32(0x7FFF_FFFF);
        let max_finite = _mm_set1_epi32(0x7F7F_FFFF);
        let min_normal = _mm_set1_epi32(0x0080_0000);
        let zero = _mm_setzero_si128();
        let mut max_m = zero;
        let mut min_nz = _mm_set1_epi32(-1);
        for x in [r0, r1, r2, vv] {
            let a = _mm_and_si128(_mm_castps_si128(x), abs_mask);
            max_m = _mm_max_epi32(max_m, a);
            let nz = _mm_or_si128(a, _mm_cmpeq_epi32(a, zero));
            min_nz = _mm_min_epu32(min_nz, nz);
        }
        let in_bad = _mm_or_si128(
            _mm_cmpgt_epi32(max_m, max_finite),
            _mm_cmpgt_epi32(min_normal, _mm_min_epu32(min_nz, min_normal)),
        );
        if _mm_testz_si128(in_bad, in_bad) == 0 {
            return None;
        }
        let vxy = _mm_cvtps_pd(vv);
        let vz1 = _mm_cvtps_pd(_mm_movehl_ps(vv, vv));
        let frsp = |x: __m128d| _mm_cvtps_pd(_mm_cvtpd_ps(x));
        let low29 = _mm_set1_epi64x(0x1FFF_FFFF);
        let half = _mm_set1_epi64x(0x1000_0000);
        // Only lane 0 (`m[r][2] * vz + p0`) can suffer halfway double rounding; lane 1 is
        // `m[r][3] * 1.0 + p1` (sum of two singles, exact in double).
        let lane0_mask = _mm_set_epi64x(0, -1);
        let mut half_flags = zero;
        let mut out = [0.0f32; 3];
        for (o, row) in out.iter_mut().zip([r0, r1, r2]) {
            let lo = _mm_cvtps_pd(row);
            let hi = _mm_cvtps_pd(_mm_movehl_ps(row, row));
            let p = frsp(_mm_mul_pd(lo, vxy));
            let s_raw = _mm_fmadd_pd(hi, vz1, p);
            let h = _mm_and_si128(
                _mm_cmpeq_epi64(_mm_and_si128(_mm_castpd_si128(s_raw), low29), half),
                lane0_mask,
            );
            half_flags = _mm_or_si128(half_flags, h);
            let s = frsp(s_raw);
            let sum = _mm_add_sd(s, _mm_unpackhi_pd(s, s));
            *o = _mm_cvtss_f32(_mm_cvtsd_ss(_mm_setzero_ps(), sum));
        }
        let ov = _mm_set_ps(1.0, out[2], out[1], out[0]);
        let oa = _mm_and_si128(_mm_castps_si128(ov), abs_mask);
        let onz = _mm_or_si128(oa, _mm_cmpeq_epi32(oa, zero));
        let out_bad = _mm_or_si128(
            _mm_cmpgt_epi32(oa, max_finite),
            _mm_cmpgt_epi32(min_normal, _mm_min_epu32(onz, min_normal)),
        );
        if _mm_testz_si128(out_bad, out_bad) == 0 {
            return None;
        }
        if _mm_testz_si128(half_flags, half_flags) == 0 && !crate::slippi() {
            return None;
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FpMode, Ps, ps_madds0, ps_madds1, ps_muls0, set_fp_mode, stfs_ftz};

    /// The scalar sequence, as melee-sim's `Mtx34::concat` runs it.
    fn scalar(a: &[[f32; 4]; 3], b: &[[f32; 4]; 3]) -> [[f32; 4]; 3] {
        let l = |x: f32| crate::lfs(x.to_bits());
        let pair = |m: &[[f32; 4]; 3], i: usize| {
            let f = m.as_flattened();
            Ps::new(l(f[i]), l(f[i + 1]))
        };
        let unit01 = Ps::new(0.0, 1.0);
        let mut out = [[0.0f32; 4]; 3];
        for (i, row) in out.iter_mut().enumerate() {
            let (a0, a2) = (pair(a, 4 * i), pair(a, 4 * i + 2));
            let r0 = ps_madds0(
                pair(b, 8),
                a2,
                ps_madds1(pair(b, 4), a0, ps_muls0(pair(b, 0), a0)),
            );
            let r2 = ps_madds1(
                unit01,
                a2,
                ps_madds0(
                    pair(b, 10),
                    a2,
                    ps_madds1(pair(b, 6), a0, ps_muls0(pair(b, 2), a0)),
                ),
            );
            for (o, v) in row.iter_mut().zip([r0.ps0, r0.ps1, r2.ps0, r2.ps1]) {
                *o = f32::from_bits(stfs_ftz(v));
            }
        }
        out
    }

    struct Bits(u64);

    impl Bits {
        fn next(&mut self) -> u32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 32) as u32
        }

        /// Matrix-like floats mostly; zeros of both signs, ones, any bits, huge and tiny
        /// values, and short mantissas over a wide range of exponents (whose sums land
        /// exactly halfway between two singles) some of the time.
        fn float(&mut self) -> f32 {
            let b = self.next();
            match b % 16 {
                0 => f32::from_bits(b & 0x8000_0000),
                1 => f32::from_bits(self.next()),
                2 => f32::from_bits((b & 0x8000_0000) | 0x3F80_0000),
                3 => f32::from_bits((self.next() & 0x807F_FFFF) | (250 << 23)),
                4 => f32::from_bits((self.next() & 0x807F_FFFF) | (3 << 23)),
                5..=7 => f32::from_bits((self.next() & 0x807F_F000) | ((100 + b % 40) << 23)),
                _ => f32::from_bits((self.next() & 0x807F_FFFF) | ((118 + b % 16) << 23)),
            }
        }
    }

    fn check(a: &[[f32; 4]; 3], b: &[[f32; 4]; 3]) -> bool {
        let fast = mtx_concat(a, b);
        if let Some(f) = fast {
            let s = scalar(a, b);
            for (x, y) in f.iter().flatten().zip(s.iter().flatten()) {
                assert_eq!(
                    x.to_bits(),
                    y.to_bits(),
                    "{a:?} · {b:?}: {f:?} against {s:?}"
                );
            }
        }
        fast.is_some()
    }

    #[test]
    fn matches_the_scalar_lanes() {
        for mode in [FpMode::Hardware, FpMode::Slippi] {
            set_fp_mode(mode);
            let mut r = Bits(0x9E37_79B9_7F4A_7C15);
            let mut taken = 0;
            for _ in 0..200_000 {
                let mut m = [[[0.0f32; 4]; 3]; 2];
                for v in m.iter_mut().flatten().flatten() {
                    *v = r.float();
                }
                taken += usize::from(check(&m[0], &m[1]));
            }
            #[cfg(target_arch = "x86_64")]
            if std::arch::is_x86_feature_detected!("avx2")
                && std::arch::is_x86_feature_detected!("fma")
            {
                assert!(taken > 50_000, "the wide lanes ran {taken} times");
            }
            // Elsewhere the wide lanes never run; the count is only read above.
            #[cfg(not(target_arch = "x86_64"))]
            let _ = taken;
            set_fp_mode(FpMode::Hardware);
        }
    }

    /// A fused result exactly halfway after its double rounding, which the Gekko rounds the
    /// other way (`fmadds`'s fix-up): the wide lanes hand it back.
    #[test]
    fn hands_back_a_halfway_sum() {
        let odd = f32::from_bits(0x3F80_0001); // 1 + 2^-23
        let a = [
            [1.0, f32::from_bits(0x39800001), 0.0, 0.0],
            [0.0; 4],
            [0.0; 4],
        ];
        let b = [
            [odd, 0.0, 0.0, 0.0],
            [f32::from_bits(0x397F_FFFE), 0.0, 0.0, 0.0],
            [0.0; 4],
        ];
        // 2^-12 (1 + 2^-23) · 2^-12 (1 - 2^-23) = 2^-24 - 2^-70: (1 + 2^-23) plus it rounds
        // in double to 1 + 3 · 2^-24, exactly halfway; the exact sum is below, so the Gekko
        // keeps 1 + 2^-23 where rounding the double to even would give 1 + 2^-22.
        let s = scalar(&a, &b);
        assert_eq!(s[0][0].to_bits(), 0x3F80_0001, "the Gekko's fix-up");
        assert_eq!(mtx_concat(&a, &b), None);
        // 2^-12 · 2^-12 = 2^-24 exactly: halfway with nothing lost, which both the Gekko and
        // the wide lanes round to even (1 + 2^-22).
        let a = [
            [1.0, f32::from_bits(0x3980_0000), 0.0, 0.0],
            [0.0; 4],
            [0.0; 4],
        ];
        let b = [
            [odd, 0.0, 0.0, 0.0],
            [f32::from_bits(0x3980_0000), 0.0, 0.0, 0.0],
            [0.0; 4],
        ];
        let s = scalar(&a, &b);
        assert_eq!(s[0][0].to_bits(), 0x3F80_0002, "rounded to even");
        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma")
        {
            assert_eq!(mtx_concat(&a, &b), Some(s));
        }
    }

    #[test]
    fn transform_matches_scalar_lanes() {
        use crate::{ps_madd, ps_mul, ps_sum0};
        let scalar_tf = |m: &[[f32; 4]; 3], v: [f32; 3]| -> [f32; 3] {
            let l = |x: f32| crate::lfs(x.to_bits());
            let vxy = Ps::new(l(v[0]), l(v[1]));
            let vz1 = Ps::new(l(v[2]), 1.0);
            std::array::from_fn(|r| {
                let lo = Ps::new(l(m[r][0]), l(m[r][1]));
                let hi = Ps::new(l(m[r][2]), l(m[r][3]));
                let s = ps_madd(hi, vz1, ps_mul(lo, vxy));
                f32::from_bits(stfs_ftz(ps_sum0(s, s, s).ps0))
            })
        };
        for mode in [FpMode::Hardware, FpMode::Slippi] {
            set_fp_mode(mode);
            let mut r = Bits(0xD1B5_4A32_D192_ED03);
            let mut taken = 0usize;
            for _ in 0..200_000 {
                let mut m = [[0.0f32; 4]; 3];
                for x in m.iter_mut().flatten() {
                    *x = r.float();
                }
                let v = [r.float(), r.float(), r.float()];
                if let Some(fast) = mtx_transform(&m, v) {
                    let s = scalar_tf(&m, v);
                    for (x, y) in fast.iter().zip(&s) {
                        assert_eq!(x.to_bits(), y.to_bits(), "{m:?} · {v:?}: {fast:?} vs {s:?}");
                    }
                    taken += 1;
                }
            }
            #[cfg(target_arch = "x86_64")]
            if std::arch::is_x86_feature_detected!("avx2")
                && std::arch::is_x86_feature_detected!("fma")
            {
                assert!(taken > 80_000, "mtx_transform wide ran {taken} times");
            }
            #[cfg(not(target_arch = "x86_64"))]
            let _ = taken;
            set_fp_mode(FpMode::Hardware);
        }
    }
}
