// SPDX-License-Identifier: GPL-3.0-or-later
// Paired-single semantics ported from Dolphin's Interpreter_Paired.cpp (GPL-2.0-or-later).

use crate::{
    fabs, fadds, fdivs, fnabs, fneg, frsp, fsubs, madd_single_frsp, madd_single_rounded_frsp,
    nmadd_x86_frsp, round_c, slippi,
};

/// A paired-single register: two lanes of register values.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Ps {
    pub ps0: f64,
    pub ps1: f64,
}

impl Ps {
    pub const fn new(ps0: f64, ps1: f64) -> Self {
        Self { ps0, ps1 }
    }

    /// Both lanes set to one value, as scalar single-precision ops leave a register.
    pub const fn splat(x: f64) -> Self {
        Self { ps0: x, ps1: x }
    }

    /// The raw bits of both lanes, for exact comparisons.
    pub fn to_bits(self) -> (u64, u64) {
        (self.ps0.to_bits(), self.ps1.to_bits())
    }
}

/// `ps_add`
#[inline]
pub fn ps_add(a: Ps, b: Ps) -> Ps {
    Ps::new(fadds(a.ps0, b.ps0), fadds(a.ps1, b.ps1))
}

/// `ps_sub`
#[inline]
pub fn ps_sub(a: Ps, b: Ps) -> Ps {
    Ps::new(fsubs(a.ps0, b.ps0), fsubs(a.ps1, b.ps1))
}

/// `ps_mul`
#[inline]
pub fn ps_mul(a: Ps, c: Ps) -> Ps {
    Ps::new(crate::fmuls(a.ps0, c.ps0), crate::fmuls(a.ps1, c.ps1))
}

/// `ps_div`
#[inline]
pub fn ps_div(a: Ps, b: Ps) -> Ps {
    Ps::new(fdivs(a.ps0, b.ps0), fdivs(a.ps1, b.ps1))
}

/// `ps_madd`: `a * c + b` per lane.
#[inline]
pub fn ps_madd(a: Ps, c: Ps, b: Ps) -> Ps {
    Ps::new(
        madd_single_frsp(a.ps0, c.ps0, b.ps0, false, false),
        madd_single_frsp(a.ps1, c.ps1, b.ps1, false, false),
    )
}

/// `ps_msub`: `a * c - b` per lane.
#[inline]
pub fn ps_msub(a: Ps, c: Ps, b: Ps) -> Ps {
    Ps::new(
        madd_single_frsp(a.ps0, c.ps0, b.ps0, true, false),
        madd_single_frsp(a.ps1, c.ps1, b.ps1, true, false),
    )
}

/// `ps_nmadd`: `-(a * c + b)` per lane.
#[inline]
pub fn ps_nmadd(a: Ps, c: Ps, b: Ps) -> Ps {
    if slippi() {
        return Ps::new(
            nmadd_x86_frsp(a.ps0, round_c(c.ps0), b.ps0, false),
            nmadd_x86_frsp(a.ps1, round_c(c.ps1), b.ps1, false),
        );
    }
    Ps::new(
        madd_single_frsp(a.ps0, c.ps0, b.ps0, false, true),
        madd_single_frsp(a.ps1, c.ps1, b.ps1, false, true),
    )
}

/// `ps_nmsub`: `-(a * c - b)` per lane.
#[inline]
pub fn ps_nmsub(a: Ps, c: Ps, b: Ps) -> Ps {
    if slippi() {
        return Ps::new(
            nmadd_x86_frsp(a.ps0, round_c(c.ps0), b.ps0, true),
            nmadd_x86_frsp(a.ps1, round_c(c.ps1), b.ps1, true),
        );
    }
    Ps::new(
        madd_single_frsp(a.ps0, c.ps0, b.ps0, true, true),
        madd_single_frsp(a.ps1, c.ps1, b.ps1, true, true),
    )
}

/// `ps_sum0`: `(a.ps0 + b.ps1, c.ps1)`.
#[inline]
pub fn ps_sum0(a: Ps, c: Ps, b: Ps) -> Ps {
    Ps::new(fadds(a.ps0, b.ps1), frsp(c.ps1))
}

/// `ps_sum1`: `(c.ps0, a.ps0 + b.ps1)`.
#[inline]
pub fn ps_sum1(a: Ps, c: Ps, b: Ps) -> Ps {
    Ps::new(frsp(c.ps0), fadds(a.ps0, b.ps1))
}

/// `ps_muls0`: both lanes of `a` times `c.ps0`.
#[inline]
pub fn ps_muls0(a: Ps, c: Ps) -> Ps {
    let c0 = round_c(c.ps0);
    Ps::new(
        crate::fmuls_rounded(a.ps0, c0),
        crate::fmuls_rounded(a.ps1, c0),
    )
}

/// `ps_muls1`: both lanes of `a` times `c.ps1`.
#[inline]
pub fn ps_muls1(a: Ps, c: Ps) -> Ps {
    let c1 = round_c(c.ps1);
    Ps::new(
        crate::fmuls_rounded(a.ps0, c1),
        crate::fmuls_rounded(a.ps1, c1),
    )
}

/// `ps_madds0`: `a * c.ps0 + b` per lane.
#[inline]
pub fn ps_madds0(a: Ps, c: Ps, b: Ps) -> Ps {
    let c0 = round_c(c.ps0);
    Ps::new(
        madd_single_rounded_frsp(a.ps0, c.ps0, c0, b.ps0, false, false),
        madd_single_rounded_frsp(a.ps1, c.ps0, c0, b.ps1, false, false),
    )
}

/// `ps_madds1`: `a * c.ps1 + b` per lane.
#[inline]
pub fn ps_madds1(a: Ps, c: Ps, b: Ps) -> Ps {
    let c1 = round_c(c.ps1);
    Ps::new(
        madd_single_rounded_frsp(a.ps0, c.ps1, c1, b.ps0, false, false),
        madd_single_rounded_frsp(a.ps1, c.ps1, c1, b.ps1, false, false),
    )
}

/// `ps_res`: reciprocal estimate per lane.
#[inline]
pub fn ps_res(b: Ps) -> Ps {
    Ps::new(crate::fres(b.ps0), crate::fres(b.ps1))
}

/// `ps_rsqrte`: reciprocal square root estimate per lane, rounded to single.
#[inline]
pub fn ps_rsqrte(b: Ps) -> Ps {
    Ps::new(frsp(crate::frsqrte(b.ps0)), frsp(crate::frsqrte(b.ps1)))
}

/// `ps_sel`: per lane, `c` if `a >= -0.0`, else `b`.
#[inline]
pub fn ps_sel(a: Ps, c: Ps, b: Ps) -> Ps {
    Ps::new(
        crate::fsel(a.ps0, c.ps0, b.ps0),
        crate::fsel(a.ps1, c.ps1, b.ps1),
    )
}

/// `ps_neg`
#[inline]
pub fn ps_neg(b: Ps) -> Ps {
    Ps::new(fneg(b.ps0), fneg(b.ps1))
}

/// `ps_abs`
#[inline]
pub fn ps_abs(b: Ps) -> Ps {
    Ps::new(fabs(b.ps0), fabs(b.ps1))
}

/// `ps_nabs`
#[inline]
pub fn ps_nabs(b: Ps) -> Ps {
    Ps::new(fnabs(b.ps0), fnabs(b.ps1))
}

/// `ps_merge00`
#[inline]
pub fn ps_merge00(a: Ps, b: Ps) -> Ps {
    Ps::new(a.ps0, b.ps0)
}

/// `ps_merge01`
#[inline]
pub fn ps_merge01(a: Ps, b: Ps) -> Ps {
    Ps::new(a.ps0, b.ps1)
}

/// `ps_merge10`
#[inline]
pub fn ps_merge10(a: Ps, b: Ps) -> Ps {
    Ps::new(a.ps1, b.ps0)
}

/// `ps_merge11`
#[inline]
pub fn ps_merge11(a: Ps, b: Ps) -> Ps {
    Ps::new(a.ps1, b.ps1)
}
