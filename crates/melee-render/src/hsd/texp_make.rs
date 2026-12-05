//! The TEV a material sets up as it's drawn (`MObjSetupTev`, `HSD_TObjSetupVolatileTev`); the
//! expressions a material makes and their compile are melee-sim's (`melee_sim::hsd::texp::make`,
//! re-exported here).

use melee_sim::hsd::Objects;
pub use melee_sim::hsd::texp::make::*;
use melee_sim::hsd::tobj::{COORD_MASK, COORD_SHADOW, GX_TEXMAP_NULL, TObjId};

use super::Assigned;
use super::tev::{HsdTevDesc, TevConf, TevState, setup_tev_stage};
use super::texp::{TevDesc, setup_tev};
use crate::gx::Gx;
use crate::gx::enums::*;

/// `TObjSetupTevModulateShadow`: a stage multiplying the color by each shadow texture from
/// the first of `chain`.
fn setup_tev_modulate_shadow(
    gx: &mut Gx,
    state: &mut TevState,
    objs: &Objects,
    res: &Assigned,
    chain: &[TObjId],
) {
    let mut desc = HsdTevDesc {
        flags: 1,
        stage: u32::MAX,
        coord: GX_TEXCOORD_NULL,
        map: GX_TEXMAP_NULL,
        color: GX_COLOR_NULL,
        conf: TevConf {
            clr_op: GX_TEV_ADD as u8,
            clr_a: GX_CC_ZERO as u8,
            clr_b: GX_CC_CPREV as u8,
            clr_c: GX_CC_TEXC as u8,
            clr_d: GX_CC_ZERO as u8,
            clr_scale: GX_CS_SCALE_1 as u8,
            clr_bias: GX_TB_ZERO as u8,
            clr_clamp: GX_ENABLE,
            clr_out_reg: GX_TEVPREV as u8,
            alpha_op: GX_TEV_ADD as u8,
            alpha_a: GX_CA_ZERO as u8,
            alpha_b: GX_CA_ZERO as u8,
            alpha_c: GX_CA_ZERO as u8,
            alpha_d: GX_CA_APREV as u8,
            alpha_scale: GX_CS_SCALE_1 as u8,
            alpha_bias: GX_TB_ZERO as u8,
            alpha_clamp: GX_ENABLE,
            alpha_out_reg: GX_TEVPREV as u8,
            mode: GX_TC_LINEAR as u8,
            ..TevConf::default()
        },
    };
    for &t in chain {
        let shadow = &objs.tobjs[t];
        if shadow.flags & COORD_MASK != COORD_SHADOW {
            break;
        }
        let r = res.get(objs, t);
        desc.stage = state.assign_tev();
        desc.coord = r.coord;
        desc.map = r.id;
        setup_tev_stage(gx, &desc);
    }
}

/// `SetupEmbossBumpTev`: two stages adding the bump map's offset texture and subtracting it
/// at the shifted coordinates.
fn setup_emboss_bump_tev(
    gx: &mut Gx,
    state: &mut TevState,
    objs: &Objects,
    res: &Assigned,
    t: TObjId,
) {
    let bump = res.get(objs, t);
    let mut desc = HsdTevDesc {
        flags: 1,
        stage: state.assign_tev(),
        coord: bump.coord,
        map: bump.id,
        color: GX_COLOR0A0,
        conf: TevConf {
            clr_op: GX_TEV_ADD as u8,
            clr_a: GX_CC_ZERO as u8,
            clr_b: GX_CC_TEXC as u8,
            clr_c: GX_CC_RASC as u8,
            clr_d: GX_CC_CPREV as u8,
            clr_scale: GX_CS_SCALE_1 as u8,
            clr_bias: GX_TB_ZERO as u8,
            clr_clamp: GX_DISABLE,
            clr_out_reg: GX_TEVPREV as u8,
            alpha_op: GX_TEV_ADD as u8,
            alpha_a: GX_CA_ZERO as u8,
            alpha_b: GX_CA_ZERO as u8,
            alpha_c: GX_CA_ZERO as u8,
            alpha_d: GX_CA_APREV as u8,
            alpha_scale: GX_CS_SCALE_1 as u8,
            alpha_bias: GX_TB_ZERO as u8,
            alpha_clamp: GX_ENABLE,
            alpha_out_reg: GX_TEVPREV as u8,
            mode: GX_TC_LINEAR as u8,
            ..TevConf::default()
        },
    };
    setup_tev_stage(gx, &desc);
    desc.stage = state.assign_tev();
    desc.coord = bump.coord + 1;
    desc.conf.clr_op = GX_TEV_SUB as u8;
    desc.conf.alpha_op = GX_TEV_SUB as u8;
    desc.conf.clr_clamp = GX_ENABLE;
    setup_tev_stage(gx, &desc);
}

/// The stages a chain adds after the material's own each time it's drawn: emboss bump
/// stages, and the shadow textures' from the first with a shadow light map,
/// `HSD_TObjSetupVolatileTev`. (`rendermode` is unused, as in the original.)
#[doc(alias = "HSD_TObjSetupVolatileTev")]
pub fn setup_volatile_tev(
    gx: &mut Gx,
    state: &mut TevState,
    objs: &Objects,
    res: &Assigned,
    chain: &[TObjId],
    _rendermode: u32,
) {
    for (i, &t) in chain.iter().enumerate() {
        let tobj = &objs.tobjs[t];
        if res.get(objs, t).id == GX_TEXMAP_NULL {
            continue;
        }
        if tobj.flags & BUMP != 0 {
            setup_emboss_bump_tev(gx, state, objs, res, t);
        }
        if tobj.flags & LIGHTMAP_SHADOW != 0 {
            setup_tev_modulate_shadow(gx, state, objs, res, &chain[i..]);
            break;
        }
    }
}

/// A material's TEV as it's drawn: its compiled stages, then its chain's volatile ones,
/// `MObjSetupTev` (the `setup_tev` method of every class on the disc). `res` holds the
/// chain's resources as its setup assigned them.
#[doc(alias = "MObjSetupTev")]
pub fn mobj_setup_tev(
    gx: &mut Gx,
    state: &mut TevState,
    objs: &Objects,
    res: &Assigned,
    desc: &TevDesc,
    chain: &[TObjId],
    rendermode: u32,
) {
    setup_tev(gx, state, objs, res, desc);
    setup_volatile_tev(gx, state, objs, res, chain, rendermode);
}
