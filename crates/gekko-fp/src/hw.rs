// SPDX-License-Identifier: GPL-3.0-or-later

//! Hardware-mode (`FpMode::Hardware`) operations intended to be inlined into
//! `#[target_feature(enable = "avx2,fma")]` kernels guarded by [`crate::hw_fma_fast`].
//!
//! Each op uses `f64::mul_add` directly (which lowers to native `vfmadd*` instructions inside an
//! `fma`-enabled caller without per-op `FMA_STATE` checks or inline-assembly scheduling barriers)
//! and omits `slippi()` branches. The `*_c32` variants additionally omit `round_c(c)` for callers
//! whose `frC` operand is already a widened single (low 29 bits zero).

/// `frA * frC ± frB` for single-precision fused ops in `FpMode::Hardware`, with `c` already a
/// single-precision value (`c.to_bits() & 0x0FFF_FFFF == 0`).
#[inline(always)]
fn madd_single_c32(a: f64, c: f64, b: f64, negate_b: bool, negate_res: bool) -> f64 {
    debug_assert!(!crate::slippi());
    debug_assert!(c.to_bits() & 0x0FFF_FFFF == 0);
    let b_signed = if negate_b { -b } else { b };
    let r = a.mul_add(c, b_signed);
    let bits = r.to_bits();
    if ((bits & 0x1FFF_FFFF) == 0x1000_0000) | ((bits << 1) > 0xFFE0_0000_0000_0000) {
        return crate::madd_single_rare_frsp(a, c, b, c, b_signed, r, negate_res);
    }
    let s = f64::from(r as f32);
    if negate_res { -s } else { s }
}

#[inline(always)]
fn madd_single_c32_f32(a: f64, c: f64, b: f64, negate_b: bool, negate_res: bool) -> f32 {
    debug_assert!(!crate::slippi());
    debug_assert!(c.to_bits() & 0x0FFF_FFFF == 0);
    let b_signed = if negate_b { -b } else { b };
    let r = a.mul_add(c, b_signed);
    let bits = r.to_bits();
    if ((bits & 0x1FFF_FFFF) == 0x1000_0000) | ((bits << 1) > 0xFFE0_0000_0000_0000) {
        return f32::from_bits(crate::stfs(crate::madd_single_rare_frsp(
            a, c, b, c, b_signed, r, negate_res,
        )));
    }
    let s = r as f32;
    if negate_res { -s } else { s }
}

#[inline(always)]
pub fn fadd(a: f64, b: f64) -> f64 {
    let r = a + b;
    if r.is_nan() {
        crate::nan_result(a, b)
    } else {
        r
    }
}

#[inline(always)]
pub fn fsub(a: f64, b: f64) -> f64 {
    let r = a - b;
    if r.is_nan() {
        crate::nan_result(a, b)
    } else {
        r
    }
}

#[inline(always)]
pub fn fmul(a: f64, c: f64) -> f64 {
    let r = a * c;
    if r.is_nan() {
        crate::nan_result(a, c)
    } else {
        r
    }
}

#[inline(always)]
pub fn fdiv(a: f64, b: f64) -> f64 {
    let r = a / b;
    if r.is_nan() {
        crate::nan_result(a, b)
    } else {
        r
    }
}

#[inline(always)]
pub fn fmadd(a: f64, c: f64, b: f64) -> f64 {
    debug_assert!(!crate::slippi());
    let r = a.mul_add(c, b);
    if r.is_nan() {
        crate::fused_nan_result(a, c, b)
    } else {
        r
    }
}

#[inline(always)]
pub fn fmsub(a: f64, c: f64, b: f64) -> f64 {
    debug_assert!(!crate::slippi());
    let r = a.mul_add(c, -b);
    if r.is_nan() {
        crate::fused_nan_result(a, c, b)
    } else {
        r
    }
}

#[inline(always)]
pub fn fnmadd(a: f64, c: f64, b: f64) -> f64 {
    debug_assert!(!crate::slippi());
    let r = a.mul_add(c, b);
    if r.is_nan() {
        crate::fused_nan_result(a, c, b)
    } else {
        -r
    }
}

#[inline(always)]
pub fn fnmsub(a: f64, c: f64, b: f64) -> f64 {
    debug_assert!(!crate::slippi());
    let r = a.mul_add(c, -b);
    if r.is_nan() {
        crate::fused_nan_result(a, c, b)
    } else {
        -r
    }
}

#[inline(always)]
pub fn fadds(a: f64, b: f64) -> f64 {
    let r = a + b;
    if r.is_nan() {
        crate::frsp_nan_binop(a, b)
    } else {
        f64::from(r as f32)
    }
}

#[inline(always)]
pub fn fsubs(a: f64, b: f64) -> f64 {
    let r = a - b;
    if r.is_nan() {
        crate::frsp_nan_binop(a, b)
    } else {
        f64::from(r as f32)
    }
}

#[inline(always)]
pub fn fdivs(a: f64, b: f64) -> f64 {
    let r = a / b;
    if r.is_nan() {
        crate::frsp_nan_binop(a, b)
    } else {
        f64::from(r as f32)
    }
}

#[inline(always)]
pub fn fmuls_c32(a: f64, c: f64) -> f64 {
    debug_assert!(c.to_bits() & 0x0FFF_FFFF == 0);
    let r = a * c;
    if r.is_nan() {
        crate::frsp_nan_binop(a, c)
    } else {
        f64::from(r as f32)
    }
}

#[inline(always)]
pub fn fmadds_c32(a: f64, c: f64, b: f64) -> f64 {
    madd_single_c32(a, c, b, false, false)
}

#[inline(always)]
pub fn fmsubs_c32(a: f64, c: f64, b: f64) -> f64 {
    madd_single_c32(a, c, b, true, false)
}

#[inline(always)]
pub fn fnmadds_c32(a: f64, c: f64, b: f64) -> f64 {
    madd_single_c32(a, c, b, false, true)
}

#[inline(always)]
pub fn fnmsubs_c32(a: f64, c: f64, b: f64) -> f64 {
    madd_single_c32(a, c, b, true, true)
}

#[inline(always)]
pub fn fadds_f32(a: f64, b: f64) -> f32 {
    let r = a + b;
    if r.is_nan() {
        crate::stfs_nan_binop(a, b)
    } else {
        r as f32
    }
}

#[inline(always)]
pub fn fsubs_f32(a: f64, b: f64) -> f32 {
    let r = a - b;
    if r.is_nan() {
        crate::stfs_nan_binop(a, b)
    } else {
        r as f32
    }
}

#[inline(always)]
pub fn fdivs_f32(a: f64, b: f64) -> f32 {
    let r = a / b;
    if r.is_nan() {
        crate::stfs_nan_binop(a, b)
    } else {
        r as f32
    }
}

#[inline(always)]
pub fn fmuls_c32_f32(a: f64, c: f64) -> f32 {
    debug_assert!(c.to_bits() & 0x0FFF_FFFF == 0);
    let r = a * c;
    if r.is_nan() {
        crate::stfs_nan_binop(a, c)
    } else {
        r as f32
    }
}

#[inline(always)]
pub fn fmadds_c32_f32(a: f64, c: f64, b: f64) -> f32 {
    madd_single_c32_f32(a, c, b, false, false)
}

#[inline(always)]
pub fn fmsubs_c32_f32(a: f64, c: f64, b: f64) -> f32 {
    madd_single_c32_f32(a, c, b, true, false)
}

#[inline(always)]
pub fn fnmadds_c32_f32(a: f64, c: f64, b: f64) -> f32 {
    madd_single_c32_f32(a, c, b, false, true)
}

#[inline(always)]
pub fn fnmsubs_c32_f32(a: f64, c: f64, b: f64) -> f32 {
    madd_single_c32_f32(a, c, b, true, true)
}

#[inline(always)]
pub fn frsp(x: f64) -> f64 {
    if x.is_nan() {
        crate::frsp_nan(x)
    } else {
        f64::from(x as f32)
    }
}

#[inline(always)]
pub fn stfs_hw(x: f64) -> u32 {
    debug_assert!(!crate::slippi());
    let x = x.to_bits();
    let exp = (x >> 52) & 0x7FF;
    if exp.wrapping_sub(874) <= 22 {
        return crate::stfs_subnormal(x, exp);
    }
    (((x >> 32) & 0xC000_0000) | ((x >> 29) & 0x3FFF_FFFF)) as u32
}

#[inline(always)]
pub fn stfs_ftz_hw(x: f64) -> u32 {
    debug_assert!(!crate::slippi());
    let x = x.to_bits();
    let exp = (x >> 52) & 0x7FF;
    if exp > 896 || x & !crate::SIGN == 0 {
        (((x >> 32) & 0xC000_0000) | ((x >> 29) & 0x3FFF_FFFF)) as u32
    } else {
        ((x >> 32) & 0x8000_0000) as u32
    }
}

/// Hardware-mode `stfs` returning `f32` for an `f64` already rounded to single precision (normal,
/// subnormal, zero, inf, or quiet/signaling NaN from `frsp`).
#[inline(always)]
pub fn mem_single_hw(x: f64) -> f32 {
    f32::from_bits(stfs_hw(x))
}
