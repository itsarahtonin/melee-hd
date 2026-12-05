//! The TEV stage descriptions a compile makes (`HSD_TevDesc`, `tev.c`).

/// `HSD_TevConf`: a stage's operations and inputs.
///
/// Every field is a GX enum value in `0..=0x1F` (or clamp 0/1); storing them as `u8` shrinks
/// `TevConf` from 88 B to 23 B (saving 64 B per TEV stage / 256 B per `MObj`) while producing
/// bit-identical `StateEq::state_hash` values and `StateEq::state_diff` strings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, melee_derive::StateEq)]
pub struct TevConf {
    pub clr_op: u8,
    pub clr_a: u8,
    pub clr_b: u8,
    pub clr_c: u8,
    pub clr_d: u8,
    pub clr_scale: u8,
    pub clr_bias: u8,
    pub clr_clamp: u8,
    pub clr_out_reg: u8,
    pub alpha_op: u8,
    pub alpha_a: u8,
    pub alpha_b: u8,
    pub alpha_c: u8,
    pub alpha_d: u8,
    pub alpha_scale: u8,
    pub alpha_bias: u8,
    pub alpha_clamp: u8,
    pub alpha_out_reg: u8,
    pub mode: u8,
    pub ras_swap: u8,
    pub tex_swap: u8,
    pub kcsel: u8,
    pub kasel: u8,
}

/// `HSD_TevDesc`: one stage. With `flags` 0 the stage is a `GXSetTevOp` mode, read from
/// `conf.clr_op` (the union's `tevop.tevmode`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, melee_derive::StateEq)]
pub struct HsdTevDesc {
    pub flags: u32,
    pub stage: u32,
    pub coord: u32,
    pub map: u32,
    pub color: u32,
    pub conf: TevConf,
}

/// `HSD_Index2TevStage`.
#[doc(alias = "HSD_Index2TevStage")]
pub fn index_to_tev_stage(idx: usize) -> u32 {
    assert!(idx < 16, "TEV stage index {idx}");
    idx as u32
}
