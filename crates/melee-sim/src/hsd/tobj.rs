//! Texture objects, HAL's TObj (`sysdolphin/baselib/tobj.c`): one texture of a material, with
//! its coordinate transform (scale, rotation, translation and the matrix made from them), its
//! image and palette, an optional TEV color stage, and the animation that swaps images and
//! palettes and moves its transform and colors.
//!
//! What the display pass does with a TObj (texture coordinate generation, TEV stages, texture
//! and palette loads, `HSD_TObjSetup`'s GX calls) isn't ported yet; [`setup`] and
//! [`setup_mtx`] port the state those functions change.

use std::ops::{Index, IndexMut};

use gekko_fp as fp;
use melee_data::archive::{Archives, DataRef};

use super::Objects;
use super::aobj::{self, AObjId};
use super::fobj::Value;
use super::jobj;
use super::pool::{OptDataRef, Pool};
use crate::fpu::{copy, mem, reg};
use crate::mtx::Mtx34;
use crate::quat::Quat;
use crate::vec::Vec3;

crate::hsd_id! {
    /// A TObj's slot.
    pub struct TObjId;
}

/// The texture-animation flag of `HSD_*ReqAnimByFlags` (`TOBJ_ANIM`).
pub const TOBJ_ANIM: u32 = 0x10;

/// `flags`: how texture coordinates are generated (`TEX_COORD_*`).
pub const COORD_MASK: u32 = 0xF;
pub const COORD_UV: u32 = 0;
pub const COORD_REFLECTION: u32 = 1;
pub const COORD_HILIGHT: u32 = 2;
pub const COORD_SHADOW: u32 = 3;
pub const COORD_TOON: u32 = 4;
/// `flags`: a bump map (`TEX_BUMP`).
pub const BUMP: u32 = 1 << 24;
/// `flags`: the matrix must be remade from the transform (`TEX_MTX_DIRTY`).
pub const MTX_DIRTY: u32 = 1 << 31;

/// GX's texture map, coordinate, matrix and generation-source numbers.
pub const GX_TEXMAP_NULL: u32 = 0xFF;
const GX_TEXMAP7: u32 = 7;
const GX_TEXMTX0: u32 = 30;
const GX_TEXMTX9: u32 = 57;
pub const GX_IDENTITY: u32 = 60;
const GX_PTTEXMTX0: u32 = 64;
const GX_TG_TEX0: u32 = 4;
const GX_TG_TEXCOORD0: u32 = 12;
const GX_TG_COLOR0: u32 = 19;
const GX_MIRROR: u32 = 2;
const GX_LINEAR: u32 = 1;

/// Animated channels (`HSD_A_T_*`).
const A_TIMG: u8 = 1;
const A_TRAU: u8 = 2;
const A_TRAV: u8 = 3;
const A_SCAU: u8 = 4;
const A_SCAV: u8 = 5;
const A_ROTX: u8 = 6;
const A_ROTY: u8 = 7;
const A_ROTZ: u8 = 8;
const A_BLEND: u8 = 9;
const A_TCLT: u8 = 10;
const A_LOD_BIAS: u8 = 11;
const A_KONST_R: u8 = 12;
const A_TEV1_A: u8 = 23;
const A_TS_BLEND: u8 = 24;

/// `FLT_EPSILON` as tobj.c defines it (1.00000001335e-10F), below which a scale counts as zero.
const FLT_EPSILON: f32 = f32::from_bits(0x2EDB_E6FF);

/// `GXColor`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, melee_derive::StateEq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    fn read(data: &Archives, at: DataRef) -> Color {
        Color {
            r: data.u8(at),
            g: data.u8(at.at(1)),
            b: data.u8(at.at(2)),
            a: data.u8(at.at(3)),
        }
    }
}

/// An image descriptor a TObj shows (`HSD_ImageDesc*`): one in loaded game data, or one in the
/// game executable's own data (`HSD_MObjSetToonTextureImage`'s callers pass a static one), by
/// address. Images the game makes at run time (EFB copies) will be further variants.
#[derive(Clone, Copy, Debug, PartialEq, Eq, melee_derive::StateEq)]
pub enum ImageRef {
    Data(DataRef),
    Static(u32),
    /// Refraction's indirect map `n`, which `lbRefract_800222A4` generates on the heap.
    Refract(u8),
    /// Refraction's copy of the screen (`imagedesc0` in lbrefract.c).
    RefractFrame,
    /// An image descriptor game code made on the heap for a render copied into it: Pokémon
    /// Stadium's screens, by index (`game::gr::pokemon_stadium::SCREEN_TEXT` and its siblings).
    Screen(u8),
    /// A shadow's texture's image (`HSD_ShadowAlloc`'s `HSD_ImageDescAlloc`), which the shadow
    /// keeps ([`super::shadow::Shadow::image`]).
    Shadow(super::shadow::ShadowId),
}

/// A texture animation's palettes (`tluttbl`), by its table of `HSD_TlutDesc` pointers.
///
/// The original copies each palette descriptor into an `HSD_Tlut`; the copies differ from the
/// descriptors only in `tlut_name`, which `HSD_TObjSetup` writes before every read, so a TObj
/// refers to the descriptors instead (as it does for `tlut`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, melee_derive::StateEq)]
pub struct TlutTable {
    pub table: DataRef,
    pub len: u16,
}

/// `HSD_TObjTev`: a TEV stage that colors the texture with constant and register colors.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, melee_derive::StateEq)]
pub struct TObjTev {
    pub color_op: u8,
    pub alpha_op: u8,
    pub color_bias: u8,
    pub alpha_bias: u8,
    pub color_scale: u8,
    pub alpha_scale: u8,
    pub color_clamp: u8,
    pub alpha_clamp: u8,
    /// `color_a` to `color_d`.
    pub color_in: [u8; 4],
    /// `alpha_a` to `alpha_d`.
    pub alpha_in: [u8; 4],
    pub konst: Color,
    pub tev0: Color,
    pub tev1: Color,
    pub active: u32,
}

impl TObjTev {
    /// A copy of a descriptor, `HSD_TObjTevLoadDesc` (into a zeroed `HSD_TObjTevAlloc`).
    #[doc(alias = "HSD_TObjTevLoadDesc")]
    #[doc(alias = "HSD_TObjTevAlloc")]
    pub fn load(data: &Archives, desc: Option<DataRef>) -> Option<TObjTev> {
        let d = desc?;
        let b = |o| data.u8(d.at(o));
        Some(TObjTev {
            color_op: b(0),
            alpha_op: b(1),
            color_bias: b(2),
            alpha_bias: b(3),
            color_scale: b(4),
            alpha_scale: b(5),
            color_clamp: b(6),
            alpha_clamp: b(7),
            color_in: [b(8), b(9), b(0xA), b(0xB)],
            alpha_in: [b(0xC), b(0xD), b(0xE), b(0xF)],
            konst: Color::read(data, d.at(0x10)),
            tev0: Color::read(data, d.at(0x14)),
            tev1: Color::read(data, d.at(0x18)),
            active: data.u32(d.at(0x1C)),
        })
    }
}

/// Compact 4-byte handle for a texture animation's palette-copy addresses (`tluttbl_tluts`).
///
/// With bit 31 clear, the value is a zero-run length `[0u32; len]` requiring zero heap storage
/// (covering all gameplay runs where the allocator model is off). With bit 31 set, the low 31 bits
/// index [`TObjs`]'s side table of real modeled addresses. Keeping this 4 bytes makes [`TObj`]
/// `Copy` so `Pool<TObj>::clone_from` reduces to a single `memcpy`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TlutAddrs(u32);

impl TlutAddrs {
    const TABLE_TAG: u32 = 1 << 31;
    const NO_FREE: u32 = u32::MAX;

    #[inline]
    fn zeros(len: usize) -> Self {
        let n = u32::try_from(len).expect("tluttbl length overflow");
        assert!(n & Self::TABLE_TAG == 0, "tluttbl length overflow");
        Self(n)
    }

    #[inline]
    fn table(idx: u32) -> Self {
        assert!(idx & Self::TABLE_TAG == 0, "tluttbl table overflow");
        Self(idx | Self::TABLE_TAG)
    }

    #[inline]
    fn table_index(self) -> Option<usize> {
        (self.0 & Self::TABLE_TAG != 0).then_some((self.0 & !Self::TABLE_TAG) as usize)
    }
}

#[derive(melee_derive::CloneFrom, Debug, Default)]
struct TlutTableEntry {
    addrs: Vec<u32>,
    next_free: u32,
}

/// `HSD_TObj`. Its `HSD_Obj` reference counts are never used for TObjs, so they aren't kept.
#[derive(Clone, Copy, Debug, Default)]
pub struct TObj {
    pub next: Option<TObjId>,
    /// `GXTexMapID`, reassigned by [`assign_resources`].
    pub id: u32,
    /// `GXTexGenSrc`.
    pub src: u32,
    /// `GXTexMtx` or `GXPTTexMtx`.
    pub mtxid: u32,
    /// Euler angles in x, y and z; `w` is never set.
    pub rotate: Quat,
    pub scale: Vec3,
    pub translate: Vec3,
    pub wrap_s: u32,
    pub wrap_t: u32,
    pub repeat_s: u8,
    pub repeat_t: u8,
    pub flags: u32,
    pub blending: f32,
    pub mag_filt: u32,
    pub imagedesc: Option<ImageRef>,
    /// The palette's `HSD_TlutDesc` (see [`TlutTable`]).
    pub tlut: OptDataRef,
    /// `HSD_TexLODDesc`, in loaded data.
    pub lod: OptDataRef,
    pub aobj: Option<AObjId>,
    /// The texture animation's image table (`HSD_ImageDesc*[]`).
    pub imagetbl: OptDataRef,
    /// The texture animation's palette table (`TlutTable`), packed as an 8-byte `OptDataRef`
    /// plus a `u16` length that fits beside `repeat_s`/`repeat_t`/`tlut_no`. Prefer
    /// [`TObj::tluttbl`] and [`TObj::set_tluttbl`].
    pub tluttbl_table: OptDataRef,
    pub tluttbl_len: u16,
    /// The palette animation's choice from `tluttbl`, 0xFF for `tlut`.
    pub tlut_no: u8,
    pub mtx: Mtx34,
    /// `GXTexCoordID`.
    pub coord: u32,
    pub tev: Option<TObjTev>,
    /// Where the original's allocators put its palette and TEV stage, and its animation's
    /// table of palettes and the palettes' copies (`docs/engine.md`).
    pub tlut_addr: u32,
    pub tev_addr: u32,
    pub tluttbl_addr: u32,
    pub tluttbl_tluts: TlutAddrs,
}

impl TObj {
    /// The texture animation's palette table (`tluttbl`), if set.
    #[inline]
    pub fn tluttbl(&self) -> Option<TlutTable> {
        self.tluttbl_table.get().map(|table| TlutTable {
            table,
            len: self.tluttbl_len,
        })
    }

    /// Sets or clears the texture animation's palette table (`tluttbl`).
    #[inline]
    pub fn set_tluttbl(&mut self, table: Option<TlutTable>) {
        match table {
            Some(t) => {
                self.tluttbl_table = OptDataRef::some(t.table);
                self.tluttbl_len = t.len;
            }
            None => {
                self.tluttbl_table = OptDataRef::NONE;
                self.tluttbl_len = 0;
            }
        }
    }
    fn state_diff_with(
        &self,
        self_tluts: TlutSlice<'_>,
        other: &Self,
        other_tluts: TlutSlice<'_>,
    ) -> Option<crate::state_eq::Diff> {
        use crate::state_eq::StateEq;
        None.or_else(|| self.next.state_diff(&other.next).map(|d| d.field("next")))
            .or_else(|| self.id.state_diff(&other.id).map(|d| d.field("id")))
            .or_else(|| self.src.state_diff(&other.src).map(|d| d.field("src")))
            .or_else(|| {
                self.mtxid
                    .state_diff(&other.mtxid)
                    .map(|d| d.field("mtxid"))
            })
            .or_else(|| {
                self.rotate
                    .state_diff(&other.rotate)
                    .map(|d| d.field("rotate"))
            })
            .or_else(|| {
                self.scale
                    .state_diff(&other.scale)
                    .map(|d| d.field("scale"))
            })
            .or_else(|| {
                self.translate
                    .state_diff(&other.translate)
                    .map(|d| d.field("translate"))
            })
            .or_else(|| {
                self.wrap_s
                    .state_diff(&other.wrap_s)
                    .map(|d| d.field("wrap_s"))
            })
            .or_else(|| {
                self.wrap_t
                    .state_diff(&other.wrap_t)
                    .map(|d| d.field("wrap_t"))
            })
            .or_else(|| {
                self.repeat_s
                    .state_diff(&other.repeat_s)
                    .map(|d| d.field("repeat_s"))
            })
            .or_else(|| {
                self.repeat_t
                    .state_diff(&other.repeat_t)
                    .map(|d| d.field("repeat_t"))
            })
            .or_else(|| {
                self.flags
                    .state_diff(&other.flags)
                    .map(|d| d.field("flags"))
            })
            .or_else(|| {
                self.blending
                    .state_diff(&other.blending)
                    .map(|d| d.field("blending"))
            })
            .or_else(|| {
                self.mag_filt
                    .state_diff(&other.mag_filt)
                    .map(|d| d.field("mag_filt"))
            })
            .or_else(|| {
                self.imagedesc
                    .state_diff(&other.imagedesc)
                    .map(|d| d.field("imagedesc"))
            })
            .or_else(|| self.tlut.state_diff(&other.tlut).map(|d| d.field("tlut")))
            .or_else(|| self.lod.state_diff(&other.lod).map(|d| d.field("lod")))
            .or_else(|| self.aobj.state_diff(&other.aobj).map(|d| d.field("aobj")))
            .or_else(|| {
                self.imagetbl
                    .state_diff(&other.imagetbl)
                    .map(|d| d.field("imagetbl"))
            })
            .or_else(|| {
                self.tluttbl()
                    .state_diff(&other.tluttbl())
                    .map(|d| d.field("tluttbl"))
            })
            .or_else(|| {
                self.tlut_no
                    .state_diff(&other.tlut_no)
                    .map(|d| d.field("tlut_no"))
            })
            .or_else(|| self.mtx.state_diff(&other.mtx).map(|d| d.field("mtx")))
            .or_else(|| {
                self.coord
                    .state_diff(&other.coord)
                    .map(|d| d.field("coord"))
            })
            .or_else(|| self.tev.state_diff(&other.tev).map(|d| d.field("tev")))
            .or_else(|| {
                self.tlut_addr
                    .state_diff(&other.tlut_addr)
                    .map(|d| d.field("tlut_addr"))
            })
            .or_else(|| {
                self.tev_addr
                    .state_diff(&other.tev_addr)
                    .map(|d| d.field("tev_addr"))
            })
            .or_else(|| {
                self.tluttbl_addr
                    .state_diff(&other.tluttbl_addr)
                    .map(|d| d.field("tluttbl_addr"))
            })
            .or_else(|| {
                self_tluts
                    .state_diff(&other_tluts)
                    .map(|d| d.field("tluttbl_tluts"))
            })
    }

    fn state_diffs_with(
        &self,
        self_tluts: TlutSlice<'_>,
        other: &Self,
        other_tluts: TlutSlice<'_>,
        out: &mut Vec<crate::state_eq::Diff>,
    ) {
        use crate::state_eq::{Diff, StateEq};
        macro_rules! field {
            ($name:literal, $a:expr, $b:expr) => {{
                let s = out.len();
                $a.state_diffs(&$b, out);
                for d in &mut out[s..] {
                    *d = std::mem::replace(d, Diff::new(String::new())).field($name);
                }
            }};
        }
        field!("next", self.next, other.next);
        field!("id", self.id, other.id);
        field!("src", self.src, other.src);
        field!("mtxid", self.mtxid, other.mtxid);
        field!("rotate", self.rotate, other.rotate);
        field!("scale", self.scale, other.scale);
        field!("translate", self.translate, other.translate);
        field!("wrap_s", self.wrap_s, other.wrap_s);
        field!("wrap_t", self.wrap_t, other.wrap_t);
        field!("repeat_s", self.repeat_s, other.repeat_s);
        field!("repeat_t", self.repeat_t, other.repeat_t);
        field!("flags", self.flags, other.flags);
        field!("blending", self.blending, other.blending);
        field!("mag_filt", self.mag_filt, other.mag_filt);
        field!("imagedesc", self.imagedesc, other.imagedesc);
        field!("tlut", self.tlut, other.tlut);
        field!("lod", self.lod, other.lod);
        field!("aobj", self.aobj, other.aobj);
        field!("imagetbl", self.imagetbl, other.imagetbl);
        field!("tluttbl", self.tluttbl(), other.tluttbl());
        field!("tlut_no", self.tlut_no, other.tlut_no);
        field!("mtx", self.mtx, other.mtx);
        field!("coord", self.coord, other.coord);
        field!("tev", self.tev, other.tev);
        field!("tlut_addr", self.tlut_addr, other.tlut_addr);
        field!("tev_addr", self.tev_addr, other.tev_addr);
        field!("tluttbl_addr", self.tluttbl_addr, other.tluttbl_addr);
        field!("tluttbl_tluts", self_tluts, other_tluts);
    }

    fn state_hash_with(&self, tluts: TlutSlice<'_>, h: &mut crate::state_eq::StateHasher) {
        use crate::state_eq::StateEq;
        self.next.state_hash(h);
        self.id.state_hash(h);
        self.src.state_hash(h);
        self.mtxid.state_hash(h);
        self.rotate.state_hash(h);
        self.scale.state_hash(h);
        self.translate.state_hash(h);
        self.wrap_s.state_hash(h);
        self.wrap_t.state_hash(h);
        self.repeat_s.state_hash(h);
        self.repeat_t.state_hash(h);
        self.flags.state_hash(h);
        self.blending.state_hash(h);
        self.mag_filt.state_hash(h);
        self.imagedesc.state_hash(h);
        self.tlut.state_hash(h);
        self.lod.state_hash(h);
        self.aobj.state_hash(h);
        self.imagetbl.state_hash(h);
        self.tluttbl().state_hash(h);
        self.tlut_no.state_hash(h);
        self.mtx.state_hash(h);
        self.coord.state_hash(h);
        self.tev.state_hash(h);
        self.tlut_addr.state_hash(h);
        self.tev_addr.state_hash(h);
        self.tluttbl_addr.state_hash(h);
        tluts.state_hash(h);
    }
}

#[derive(Clone, Copy)]
enum TlutSlice<'a> {
    Zeros(usize),
    Addrs(&'a [u32]),
}

impl TlutSlice<'_> {
    #[inline]
    fn len(self) -> usize {
        match self {
            TlutSlice::Zeros(n) => n,
            TlutSlice::Addrs(s) => s.len(),
        }
    }

    #[inline]
    fn get(self, i: usize) -> Option<u32> {
        match self {
            TlutSlice::Zeros(n) => (i < n).then_some(0),
            TlutSlice::Addrs(s) => s.get(i).copied(),
        }
    }
}

impl crate::state_eq::StateEq for TlutSlice<'_> {
    fn state_diff(&self, other: &Self) -> Option<crate::state_eq::Diff> {
        let (a_len, b_len) = (self.len(), other.len());
        let n = a_len.min(b_len);
        for i in 0..n {
            let (a, b) = (self.get(i).unwrap(), other.get(i).unwrap());
            if let Some(d) = a.state_diff(&b) {
                return Some(d.index(i));
            }
        }
        (a_len != b_len).then(|| crate::state_eq::Diff::new(format!("length {a_len} != {b_len}")))
    }

    fn state_diffs(&self, other: &Self, out: &mut Vec<crate::state_eq::Diff>) {
        let (a_len, b_len) = (self.len(), other.len());
        let n = a_len.min(b_len);
        for i in 0..n {
            let (a, b) = (self.get(i).unwrap(), other.get(i).unwrap());
            if let Some(d) = a.state_diff(&b) {
                out.push(d.index(i));
            }
        }
        if a_len != b_len {
            out.push(crate::state_eq::Diff::new(format!(
                "length {a_len} != {b_len}"
            )));
        }
    }

    fn state_hash(&self, h: &mut crate::state_eq::StateHasher) {
        match *self {
            TlutSlice::Zeros(n) => {
                h.word(n as u64);
                for _ in 0..n {
                    0u32.state_hash(h);
                }
            }
            TlutSlice::Addrs(s) => s.state_hash(h),
        }
    }
}

/// Maximum recycled modelled-TLUT buffers retained across rollback truncations.
const TLUT_SPARES: usize = 64;

/// The TObj pool and `tobj_head`.
#[derive(Debug)]
pub struct TObjs {
    pub pool: Pool<TObj>,
    tlut_tables: Vec<TlutTableEntry>,
    tlut_free_head: u32,
    /// Recycled `Vec<u32>` buffers harvested from truncated `tlut_tables` entries on rollback
    /// restore so replaying a modelled palette allocation does not allocate again.
    spare_tluts: Vec<Vec<u32>>,
    /// The chain the display pass last set up (`tobj_head`).
    pub head: Option<TObjId>,
}

impl Default for TObjs {
    fn default() -> Self {
        Self {
            pool: Pool::default(),
            tlut_tables: Vec::new(),
            tlut_free_head: TlutAddrs::NO_FREE,
            spare_tluts: Vec::new(),
            head: None,
        }
    }
}

impl Clone for TObjs {
    fn clone(&self) -> Self {
        Self {
            pool: self.pool.clone(),
            tlut_tables: self.tlut_tables.clone(),
            tlut_free_head: self.tlut_free_head,
            spare_tluts: Vec::new(),
            head: self.head,
        }
    }

    fn clone_from(&mut self, source: &Self) {
        self.pool.clone_from(&source.pool);
        let src_len = source.tlut_tables.len();
        if self.tlut_tables.len() > src_len {
            for mut dropped in self.tlut_tables.drain(src_len..) {
                if dropped.addrs.capacity() > 0
                    && self.spare_tluts.len() < self.spare_tluts.capacity()
                {
                    dropped.addrs.clear();
                    self.spare_tluts.push(dropped.addrs);
                }
            }
        }
        // Append empty placeholders before capacity matching so newly grown slots participate in
        // global buffer matching alongside the existing prefix and `spare_tluts`.
        for src in &source.tlut_tables[self.tlut_tables.len()..src_len] {
            self.tlut_tables.push(TlutTableEntry {
                addrs: Vec::new(),
                next_free: src.next_free,
            });
        }
        super::pool::match_slot_capacities(
            &mut self.tlut_tables,
            &source.tlut_tables,
            &mut self.spare_tluts,
            |entry| &mut entry.addrs,
            |entry| entry.addrs.len(),
        );
        for i in 0..src_len {
            self.tlut_tables[i]
                .addrs
                .clone_from(&source.tlut_tables[i].addrs);
            self.tlut_tables[i].next_free = source.tlut_tables[i].next_free;
        }
        self.tlut_free_head = source.tlut_free_head;
        self.head = source.head;
    }
}

impl Index<TObjId> for TObjs {
    type Output = TObj;
    #[inline]
    fn index(&self, t: TObjId) -> &TObj {
        &self.pool[t.raw()]
    }
}

impl IndexMut<TObjId> for TObjs {
    #[inline]
    fn index_mut(&mut self, t: TObjId) -> &mut TObj {
        &mut self.pool[t.raw()]
    }
}

impl TObjs {
    /// A chain's TObjs, first to last.
    pub fn chain(&self, first: Option<TObjId>) -> impl Iterator<Item = TObjId> + '_ {
        std::iter::successors(first, |&t| self[t].next)
    }

    /// Allocates a texture slot at `addr`, reclaiming any side-table palette address list owned
    /// by the overwritten freed slot onto the intrusive free list.
    pub fn alloc_at(&mut self, addr: u32, value: TObj) -> TObjId {
        let (slot, replaced) = self.pool.alloc_at_replacing(addr, value);
        if let Some(old) = replaced
            && let Some(idx) = old.tluttbl_tluts.table_index()
        {
            self.reclaim_tlut_table(idx);
        }
        TObjId::new(slot)
    }

    /// Retires the pool and harvests side-table palette address buffers for reuse before clearing.
    pub fn retire(&mut self) {
        self.pool.retire();
        for mut entry in self.tlut_tables.drain(..) {
            if entry.addrs.capacity() > 0 && self.spare_tluts.len() < TLUT_SPARES {
                if self.spare_tluts.capacity() == 0 {
                    self.spare_tluts.reserve_exact(TLUT_SPARES);
                }
                entry.addrs.clear();
                self.spare_tluts.push(entry.addrs);
            }
        }
        self.tlut_free_head = TlutAddrs::NO_FREE;
    }

    fn reclaim_tlut_table(&mut self, idx: usize) {
        self.tlut_tables[idx].addrs.clear();
        self.tlut_tables[idx].next_free = self.tlut_free_head;
        self.tlut_free_head = idx as u32;
    }

    #[inline]
    fn tlut_slice(&self, o: &TObj) -> TlutSlice<'_> {
        match o.tluttbl_tluts.table_index() {
            Some(idx) => TlutSlice::Addrs(&self.tlut_tables[idx].addrs),
            None => TlutSlice::Zeros(o.tluttbl_tluts.0 as usize),
        }
    }

    /// The `k`th palette copy's allocator address for `t`, if in range.
    #[inline]
    pub fn tluttbl_tlut(&self, t: TObjId, k: usize) -> Option<u32> {
        self.tlut_slice(&self.pool[t.raw()]).get(k)
    }

    /// Length of `t`'s palette-copy address list.
    #[inline]
    pub fn tluttbl_tluts_len(&self, t: TObjId) -> usize {
        self.tlut_slice(&self.pool[t.raw()]).len()
    }

    /// Mutable access to `t`'s side-table palette-copy address list (reusing an existing,
    /// reclaimed, or best-fit spare `Vec<u32>` holding at least `needed` entries so rollback
    /// replay allocates zero buffers regardless of size order).
    pub fn tluttbl_buf_mut(&mut self, t: TObjId, needed: usize) -> &mut Vec<u32> {
        let idx = if let Some(existing) = self.pool[t.raw()].tluttbl_tluts.table_index() {
            super::pool::swap_fitting_spare(
                &mut self.tlut_tables[existing].addrs,
                &mut self.spare_tluts,
                needed,
            );
            existing
        } else if self.tlut_free_head != TlutAddrs::NO_FREE {
            let free = self.tlut_free_head as usize;
            self.tlut_free_head = self.tlut_tables[free].next_free;
            super::pool::swap_fitting_spare(
                &mut self.tlut_tables[free].addrs,
                &mut self.spare_tluts,
                needed,
            );
            free
        } else {
            if self.spare_tluts.capacity() == 0 {
                self.spare_tluts.reserve_exact(TLUT_SPARES);
            }
            let idx = self.tlut_tables.len();
            let addrs = super::pool::take_spare_vec(&mut self.spare_tluts, needed);
            self.tlut_tables.push(TlutTableEntry {
                addrs,
                next_free: TlutAddrs::NO_FREE,
            });
            idx
        };
        self.pool[t.raw()].tluttbl_tluts = TlutAddrs::table(idx as u32);
        &mut self.tlut_tables[idx].addrs
    }

    /// Replaces `t`'s palette-copy address list, keeping zero runs inline with zero allocation.
    pub fn set_tluttbl_tluts(&mut self, t: TObjId, addrs: &[u32]) {
        if addrs.iter().all(|&p| p == 0) {
            self.set_tluttbl_zeros(t, addrs.len());
            return;
        }
        let dst = self.tluttbl_buf_mut(t, addrs.len());
        dst.clear();
        dst.extend_from_slice(addrs);
    }

    /// Sets `t`'s palette-copy address list to `len` zero addresses without touching the heap.
    pub fn set_tluttbl_zeros(&mut self, t: TObjId, len: usize) {
        if let Some(idx) = self.pool[t.raw()].tluttbl_tluts.table_index() {
            self.reclaim_tlut_table(idx);
        }
        self.pool[t.raw()].tluttbl_tluts = TlutAddrs::zeros(len);
    }
}

impl crate::state_eq::StateEq for TObjs {
    fn state_diff(&self, other: &Self) -> Option<crate::state_eq::Diff> {
        self.pool
            .state_diff_with(&other.pool, |a, b| {
                a.state_diff_with(self.tlut_slice(a), b, other.tlut_slice(b))
            })
            .map(|d| d.field("pool"))
            .or_else(|| self.head.state_diff(&other.head).map(|d| d.field("head")))
    }

    fn state_diffs(&self, other: &Self, out: &mut Vec<crate::state_eq::Diff>) {
        use crate::state_eq::{Diff, diffs_in};
        let s = out.len();
        self.pool.state_diffs_with(&other.pool, out, |a, b, out| {
            a.state_diffs_with(self.tlut_slice(a), b, other.tlut_slice(b), out);
        });
        for d in &mut out[s..] {
            *d = std::mem::replace(d, Diff::new(String::new())).field("pool");
        }
        diffs_in(&self.head, &other.head, out, ".head");
    }

    fn state_hash(&self, h: &mut crate::state_eq::StateHasher) {
        self.pool.state_hash_with(h, |t, h| {
            t.state_hash_with(self.tlut_slice(t), h);
        });
        self.head.state_hash(h);
    }
}

/// A new, zeroed TObj, `HSD_TObjAlloc`.
///
/// The original allocates HAL class objects from `hsdAllocMemPiece`, whose free lists are
/// shared by every object of a size class, so the pool takes the slot by the address
/// ([`super::pool::Pool::alloc_at`]).
#[doc(alias = "HSD_TObjAlloc")]
pub fn alloc(tobjs: &mut TObjs) -> TObjId {
    let addr = super::heap::class_alloc(super::heap::Class::TObj);
    tobjs.alloc_at(addr, TObj::default())
}

/// Returns a TObj to the pool without releasing what it holds (its AObj stays allocated),
/// `HSD_TObjFree`.
#[doc(alias = "HSD_TObjFree")]
pub fn free(tobjs: &mut TObjs, t: Option<TObjId>) {
    if let Some(t) = t {
        super::heap::class_free(super::heap::Class::TObj, tobjs.pool.addr(t.raw()));
        tobjs.pool.free(t.raw());
    }
}

/// Frees a TObj's animation, `TObjRelease` (its palettes and TEV stage are values).
#[doc(alias = "TObjRelease")]
fn release(objs: &mut Objects, t: TObjId) {
    jobj::remove_aobj(objs, objs.tobjs[t].aobj);
    let o = &objs.tobjs[t];
    if o.tlut.is_some() {
        super::heap::piece_free(o.tlut_addr, TLUT_SIZE);
    }
    if o.tev.is_some() {
        super::heap::piece_free(o.tev_addr, TEV_SIZE);
    }
    free_tluttbl(&objs.tobjs, t);
}

/// Frees a TObj's animation's palette copies, then their table.
fn free_tluttbl(tobjs: &TObjs, t: TObjId) {
    let o = &tobjs[t];
    if let Some(table) = o.tluttbl() {
        let len = tobjs.tluttbl_tluts_len(t);
        assert_eq!(len, usize::from(table.len));
        for k in 0..len {
            super::heap::piece_free(tobjs.tluttbl_tlut(t, k).unwrap(), TLUT_SIZE);
        }
        super::heap::mem_free(o.tluttbl_addr);
    }
}

/// `sizeof(HSD_Tlut)` and `sizeof(HSD_TObjTev)`, the pieces a TObj's palette and TEV stage
/// take.
const TLUT_SIZE: u32 = 0x10;
const TEV_SIZE: u32 = 0x20;

/// Frees a chain of TObjs, first first, `HSD_TObjRemoveAll`.
#[doc(alias = "HSD_TObjRemoveAll")]
pub fn remove_all(objs: &mut Objects, t: Option<TObjId>) {
    let mut cur = t;
    while let Some(t) = cur {
        cur = objs.tobjs[t].next;
        super::export::with_image(|img| {
            super::export::tobj_tev(objs, img, t);
            super::export::tobj_tlut(objs, img, t);
        });
        release(objs, t);
        super::export::with_image(|img| super::export::tobj(objs, img, t));
        super::heap::class_free(super::heap::Class::TObj, objs.tobjs.pool.addr(t.raw()));
        objs.tobjs.pool.free(t.raw());
    }
}

/// `HSD_TObjGetNext`.
#[doc(alias = "HSD_TObjGetNext")]
pub fn next(tobjs: &TObjs, t: Option<TObjId>) -> Option<TObjId> {
    t.and_then(|t| tobjs[t].next)
}

/// Builds a chain of TObjs from a chain of descriptors, `HSD_TObjLoadDesc`. Each TObj is
/// allocated before those after it.
///
/// A descriptor naming a class (`class_name`) would be built by that class, found with
/// `hsdSearchClassInfo`; none on the disc does, so such a descriptor panics here.
#[doc(alias = "HSD_TObjLoadDesc")]
#[doc(alias = "TObjLoad")]
pub fn load_desc(tobjs: &mut TObjs, data: &Archives, desc: Option<DataRef>) -> Option<TObjId> {
    let td = desc?;
    assert!(
        data.ptr(td).is_none(),
        "TObjDesc {td:?} names a class, which melee-sim doesn't look up"
    );
    let t = alloc(tobjs);
    let next = load_desc(tobjs, data, data.ptr(td.at(4)));
    let f = |o| data.f32(td.at(o));
    let raw = |o| f32::from_bits(data.u32(td.at(o)));
    let o = &mut tobjs[t];
    o.next = next;
    o.id = data.u32(td.at(8));
    o.src = data.u32(td.at(0xC));
    o.mtxid = GX_IDENTITY;
    o.rotate.x = copy(f(0x10));
    o.rotate.y = copy(f(0x14));
    o.rotate.z = copy(f(0x18));
    // Struct assignments: copied as words.
    o.scale = Vec3::new(raw(0x1C), raw(0x20), raw(0x24));
    o.translate = Vec3::new(raw(0x28), raw(0x2C), raw(0x30));
    o.wrap_s = data.u32(td.at(0x34));
    o.wrap_t = data.u32(td.at(0x38));
    o.repeat_s = data.u8(td.at(0x3C));
    o.repeat_t = data.u8(td.at(0x3D));
    o.flags = data.u32(td.at(0x40));
    o.blending = copy(f(0x44));
    o.mag_filt = data.u32(td.at(0x48));
    o.imagedesc = data.ptr(td.at(0x4C)).map(ImageRef::Data);
    o.tlut = data.ptr(td.at(0x50)).into();
    o.lod = data.ptr(td.at(0x54)).into();
    if let Some(d) = o.tlut.get() {
        o.tlut_addr = super::heap::piece_alloc(TLUT_SIZE);
        super::export::hold_tlut(o.tlut_addr, d);
    }
    o.aobj = None;
    o.flags |= MTX_DIRTY;
    o.tlut_no = 0xFF;
    o.tev = TObjTev::load(data, data.ptr(td.at(0x58)));
    if o.tev.is_some() {
        o.tev_addr = super::heap::piece_alloc(TEV_SIZE);
    }
    Some(t)
}

/// The toon-shading TObj `HSD_MObjSetToonTextureImage` makes: `HSD_TObjLoadDesc` of mobj.c's
/// static `tobj_toon_desc` with `image`.
pub(crate) fn load_toon(tobjs: &mut TObjs, image: Option<ImageRef>) -> TObjId {
    let t = alloc(tobjs);
    let o = &mut tobjs[t];
    o.id = GX_TEXMAP7;
    o.src = GX_TG_COLOR0;
    o.mtxid = GX_IDENTITY;
    o.flags = COORD_TOON | MTX_DIRTY;
    o.blending = 1.0;
    o.mag_filt = GX_LINEAR;
    o.imagedesc = image;
    o.tlut_no = 0xFF;
    t
}

/// Frees a TObj's animation, the inline `HSD_TObjRemoveAnim`, for each TObj of a chain,
/// `HSD_TObjRemoveAnimAll`.
#[doc(alias = "HSD_TObjRemoveAnimAll")]
pub fn remove_anim_all(objs: &mut Objects, t: Option<TObjId>) {
    let mut cur = t;
    while let Some(t) = cur {
        jobj::remove_aobj(objs, objs.tobjs[t].aobj);
        objs.tobjs[t].aobj = None;
        cur = objs.tobjs[t].next;
    }
}

/// The first texture animation for map `id` in a chain of them, `lookupTextureAnim`.
pub fn lookup_texanim(data: &Archives, id: u32, texanim: Option<DataRef>) -> Option<DataRef> {
    let mut ta = texanim;
    while let Some(a) = ta {
        if data.u32(a.at(4)) == id {
            return Some(a);
        }
        ta = data.ptr(a);
    }
    None
}

/// Gives a TObj the animation for its texture map from a chain of `HSD_TexAnim`s, if it has
/// one, `HSD_TObjAddAnim`.
#[doc(alias = "HSD_TObjAddAnim")]
pub fn add_anim(objs: &mut Objects, data: &Archives, t: Option<TObjId>, texanim: Option<DataRef>) {
    let Some(t) = t else { return };
    let Some(ta) = lookup_texanim(data, objs.tobjs[t].id, texanim) else {
        return;
    };
    if let Some(a) = objs.tobjs[t].aobj {
        jobj::remove_aobj(objs, Some(a));
    }
    let a = jobj::load_aobj(objs, data, data.ptr(ta.at(8)));
    if a.is_some() {
        objs.dobj_anim_epoch.bump();
    }
    free_tluttbl(&objs.tobjs, t);
    let o = &mut objs.tobjs[t];
    o.aobj = a;
    o.imagetbl = data.ptr(ta.at(0xC)).into();
    let len = data.u16(ta.at(0x16));
    o.set_tluttbl((len != 0).then(|| TlutTable {
        // A count with no table would make the original read through null.
        table: data.ptr(ta.at(0x10)).expect("a TexAnim's palettes"),
        len,
    }));
    if len != 0 {
        // The table, a null-ended list of the palettes' copies, then each copy.
        let at = super::heap::mem_alloc((u32::from(len) + 1) * 4);
        o.tluttbl_addr = at;
        let table = o.tluttbl().map(|t| t.table);
        if !super::heap::modelled() {
            objs.tobjs.set_tluttbl_zeros(t, usize::from(len));
        } else {
            let tluts = objs.tobjs.tluttbl_buf_mut(t, usize::from(len));
            tluts.clear();
            for i in 0..len {
                let p = super::heap::piece_alloc(TLUT_SIZE);
                if let Some(d) = table.and_then(|t| data.ptr(t.at(4 * u32::from(i)))) {
                    super::export::hold_tlut(p, d);
                }
                tluts.push(p);
            }
            super::export::with_image(|img| {
                let mut words: Vec<u8> = tluts.iter().flat_map(|p| p.to_be_bytes()).collect();
                words.extend([0; 4]);
                img.put(at, &words);
            });
        }
    } else {
        objs.tobjs.set_tluttbl_zeros(t, 0);
    }
    objs.tobjs[t].tlut_no = 0xFF;
}

/// [`add_anim`] for each TObj of a chain, `HSD_TObjAddAnimAll`.
#[doc(alias = "HSD_TObjAddAnimAll")]
pub fn add_anim_all(
    objs: &mut Objects,
    data: &Archives,
    t: Option<TObjId>,
    texanim: Option<DataRef>,
) {
    let mut cur = t;
    while let Some(t) = cur {
        add_anim(objs, data, Some(t), texanim);
        cur = objs.tobjs[t].next;
    }
}

/// Restarts each TObj's animation of a chain at `frame` if `flags` has [`TOBJ_ANIM`],
/// `HSD_TObjReqAnimAllByFlags` (each through the inline `HSD_TObjReqAnimByFlags`).
#[doc(alias = "HSD_TObjReqAnimAllByFlags")]
pub fn req_anim_all_by_flags(objs: &mut Objects, t: Option<TObjId>, frame: f32, flags: u32) {
    let mut cur = t;
    while let Some(t) = cur {
        if flags & TOBJ_ANIM != 0 {
            aobj::req_anim(&mut objs.aobjs, &mut objs.fobjs, objs.tobjs[t].aobj, frame);
        }
        cur = objs.tobjs[t].next;
    }
}

/// Restarts a TObj's animation at `frame`, `HSD_TObjReqAnim`.
#[doc(alias = "HSD_TObjReqAnim")]
pub fn req_anim(objs: &mut Objects, t: Option<TObjId>, frame: f32) {
    if let Some(t) = t {
        aobj::req_anim(&mut objs.aobjs, &mut objs.fobjs, objs.tobjs[t].aobj, frame);
    }
}

/// Restarts each TObj's animation of a chain at `frame`, `HSD_TObjReqAnimAll`.
#[doc(alias = "HSD_TObjReqAnimAll")]
pub fn req_anim_all(objs: &mut Objects, t: Option<TObjId>, frame: f32) {
    req_anim_all_by_flags(objs, t, frame, TOBJ_ANIM);
}

/// A color channel's value as the original stores it: `(u8) (255.0 * value)`.
pub(crate) fn color_channel(v: f32) -> u8 {
    fp::fctiwz(fp::fmul(255.0, reg(v))) as u8
}

/// Hands an animated value to a TObj, `TObjUpdateFunc`.
///
/// A stale value (`Value::Stale`) is a RAM address, a tiny negative float: as an image or
/// palette index or a color it gives 0 whatever the address, and elsewhere it's stored as
/// [`Value::or_address`] and counted in [`Objects::stale_reads`].
#[doc(alias = "TObjUpdateFunc")]
pub fn update(objs: &mut Objects, data: &Archives, t: TObjId, ty: u8, value: Value) {
    let v = value.or_address();
    let stale = u32::from(value == Value::Stale);
    let o = &mut objs.tobjs.pool[t.raw()];
    match ty {
        A_TIMG => {
            let tbl = o
                .imagetbl
                .get()
                .expect("an image animation without an image table");
            let n = fp::fctiwz(reg(v));
            let slot = DataRef {
                archive: tbl.archive,
                offset: tbl.offset.wrapping_add((n as u32).wrapping_mul(4)),
            };
            if let Some(image) = data.ptr(slot) {
                o.imagedesc = Some(ImageRef::Data(image));
            }
        }
        A_TCLT => {
            if o.tluttbl().is_some() {
                o.tlut_no = fp::fctiwz(reg(v)) as u8;
            }
        }
        A_BLEND | A_TS_BLEND => {
            o.blending = copy(v);
            objs.stale_reads += stale;
        }
        A_TRAU..=A_ROTZ => {
            let field = match ty {
                A_ROTX => &mut o.rotate.x,
                A_ROTY => &mut o.rotate.y,
                A_ROTZ => &mut o.rotate.z,
                A_TRAU => &mut o.translate.x,
                A_TRAV => &mut o.translate.y,
                A_SCAU => &mut o.scale.x,
                A_SCAV => &mut o.scale.y,
                _ => unreachable!(),
            };
            *field = copy(v);
            o.flags |= MTX_DIRTY;
            objs.stale_reads += stale;
        }
        // The original writes the bias into the loaded LOD descriptor, shared by every TObj
        // loaded from it. No animation on the disc has the channel.
        A_LOD_BIAS => panic!("a TObj animates its LOD bias, which writes into loaded data"),
        A_KONST_R..=A_TEV1_A => {
            let tev = o
                .tev
                .as_mut()
                .expect("a TEV color animation without a TEV stage");
            let c = color_channel(v);
            let i = ty - A_KONST_R;
            let color = match i / 4 {
                0 => &mut tev.konst,
                1 => &mut tev.tev0,
                _ => &mut tev.tev1,
            };
            match i % 4 {
                0 => color.r = c,
                1 => color.g = c,
                2 => color.b = c,
                _ => color.a = c,
            }
        }
        _ => {}
    }
}

/// Advances a TObj's animation one frame, `HSD_TObjAnim`.
#[doc(alias = "HSD_TObjAnim")]
#[inline]
pub fn anim(objs: &mut Objects, data: &Archives, t: Option<TObjId>) {
    let Some(t) = t else { return };
    if let Some(a) = objs.tobjs[t].aobj {
        let mut up = |objs: &mut Objects, ty: u8, v: Value| update(objs, data, t, ty, v);
        aobj::interpret_fn(objs, data, a, &mut up);
    }
}

/// [`anim`] for each TObj of a chain, `HSD_TObjAnimAll`.
#[doc(alias = "HSD_TObjAnimAll")]
pub fn anim_all(objs: &mut Objects, data: &Archives, t: Option<TObjId>) {
    let _ = anim_all_tracked(objs, data, t);
}

/// [`anim_all`], returning whether any TObj in the chain has an attached `AObj`.
#[inline]
pub(crate) fn anim_all_tracked(objs: &mut Objects, data: &Archives, t: Option<TObjId>) -> bool {
    let mut cur = t;
    let mut any = false;
    while let Some(t) = cur {
        if let Some(a) = objs.tobjs[t].aobj {
            any = true;
            let mut up = |objs: &mut Objects, ty: u8, v: Value| update(objs, data, t, ty, v);
            aobj::interpret_fn(objs, data, a, &mut up);
        }
        cur = objs.tobjs[t].next;
    }
    any
}

/// The TObj after `from` (or the first of [`TObjs::head`]) whose coordinates are generated as
/// `mapping`, `_HSD_TObjGetCurrentByType`.
#[doc(alias = "_HSD_TObjGetCurrentByType")]
pub fn current_by_type(tobjs: &TObjs, from: Option<TObjId>, mapping: u32) -> Option<TObjId> {
    let first = match from {
        None => tobjs.head,
        Some(f) => tobjs[f].next,
    };
    tobjs
        .chain(first)
        .find(|&t| tobjs[t].flags & COORD_MASK == mapping)
}

/// The texture map's position-texture matrix, `HSD_TexMapID2PTTexMtx`.
#[doc(alias = "HSD_TexMapID2PTTexMtx")]
pub fn texmap_pt_texmtx(id: u32) -> u32 {
    assert!(id < 8, "unexpected texmap id {id}");
    GX_PTTEXMTX0 + 3 * id
}

/// Makes a TObj's texture matrix from its scale (with its repeats), rotation and translation,
/// `MakeTextureMtx`.
#[doc(alias = "MakeTextureMtx")]
pub fn make_mtx(tobjs: &mut TObjs, t: TObjId) {
    let o = &mut tobjs[t];
    assert!(
        o.repeat_s != 0 && o.repeat_t != 0,
        "a texture without repeats"
    );
    let eps = reg(FLT_EPSILON);
    let repeat_s = fp::frsp(f64::from(o.repeat_s));
    let repeat_t = fp::frsp(f64::from(o.repeat_t));
    let ratio = |repeat: f64, s: f32| {
        if fp::fabs(reg(s)) < eps {
            0.0
        } else {
            mem(fp::fdivs(repeat, reg(s)))
        }
    };
    let scale = Vec3::new(
        ratio(repeat_s, o.scale.x),
        ratio(repeat_t, o.scale.y),
        copy(o.scale.z),
    );
    let rot = Vec3::new(
        copy(o.rotate.x),
        copy(o.rotate.y),
        mem(fp::fneg(reg(o.rotate.z))),
    );
    let mirror = if o.wrap_t == GX_MIRROR {
        fp::fdivs(1.0, fp::fdivs(repeat_t, reg(o.scale.y)))
    } else {
        0.0
    };
    let trans = Vec3::new(
        mem(fp::fneg(reg(o.translate.x))),
        mem(fp::fneg(fp::fadds(reg(o.translate.y), mirror))),
        copy(o.translate.z),
    );
    let mtx = Mtx34::from_euler(rot).concat_translation(trans.x, trans.y, trans.z);
    o.mtx = Mtx34::scale(scale.x, scale.y, scale.z).concat(&mtx);
}

/// Remakes a TObj's matrix if its transform changed, `TObjSetupMtx`. A toon texture has none.
///
/// The original then loads the matrix GX uses, adjusted for reflection, highlight (from the
/// current light and camera) or shadow coordinates: that's the display pass's.
#[doc(alias = "TObjSetupMtx")]
pub fn setup_mtx(tobjs: &mut TObjs, t: TObjId) {
    if tobjs[t].flags & COORD_MASK == COORD_TOON {
        return;
    }
    if tobjs[t].flags & MTX_DIRTY != 0 {
        make_mtx(tobjs, t);
        tobjs[t].flags &= !MTX_DIRTY;
    }
}

/// Assigns a chain's texture maps, matrices and coordinates in order, keeping room for one
/// toon and one bump texture; the others past the hardware's eight maps get none.
/// Returns how many coordinates it used, `HSD_TObjAssignResources`.
#[doc(alias = "HSD_TObjAssignResources")]
#[inline]
pub fn assign_resources(tobjs: &mut TObjs, top: Option<TObjId>) -> u32 {
    assign_resources_inner(tobjs, top).0
}

/// [`assign_resources`], also reporting whether any mapped non-toon texture has a dirty matrix
/// and whether any mapped texture uses shadow or highlight coordinates.
fn assign_resources_inner(tobjs: &mut TObjs, top: Option<TObjId>) -> (u32, bool, bool) {
    let Some(first) = top else {
        return (0, false, false);
    };
    let o = &mut tobjs[first];
    if o.next.is_none() {
        let flags = o.flags;
        let c = flags & COORD_MASK;
        if c == COORD_TOON {
            o.id = 0;
            o.coord = 0;
            return (1, false, false);
        }
        let dirty = flags & MTX_DIRTY != 0;
        let special = matches!(c, COORD_SHADOW | COORD_HILIGHT);
        if flags & BUMP != 0 {
            o.id = 0;
            o.mtxid = GX_TEXMTX9;
            o.coord = 0;
            return (2, dirty, special);
        }
        o.id = 0;
        o.mtxid = GX_PTTEXMTX0;
        let texcoord_no = if c <= COORD_SHADOW {
            o.coord = 0;
            1
        } else {
            0
        };
        return (texcoord_no, dirty, special);
    }

    // Collect short chains (up to 16 textures, covering every real material) in one walk so we
    // don't traverse the linked list three times.
    let mut nodes = [(first, 0u32); 16];
    let mut len = 0usize;
    let (mut toon, mut bump) = (None, None);
    let mut cur = Some(first);
    while let Some(t) = cur {
        let o = &tobjs[t];
        let flags = o.flags;
        if len == nodes.len() {
            return assign_resources_slow(tobjs, first);
        }
        nodes[len] = (t, flags);
        len += 1;
        if flags & COORD_MASK == COORD_TOON {
            toon = Some(t);
        } else if flags & BUMP != 0 {
            bump = Some(t);
        }
        cur = o.next;
    }

    let mut limit = 8u32;
    if toon.is_some() {
        limit -= 1;
    }
    if bump.is_some() {
        limit -= 2;
    }
    let (mut texmap_no, mut texcoord_no) = (0u32, 0u32);
    let mut uv_ids = [first; 8];
    let mut uv_len = 0usize;
    let mut any_dirty = false;
    let mut any_special = false;

    for &(t, flags) in &nodes[..len] {
        let o = &mut tobjs[t];
        let c = flags & COORD_MASK;
        if c == COORD_TOON {
            if Some(t) != toon {
                o.id = GX_TEXMAP_NULL;
            }
        } else if flags & BUMP != 0 {
            if Some(t) != bump {
                o.id = GX_TEXMAP_NULL;
            }
        } else if texmap_no < limit {
            let id = index_to_texmap(texmap_no);
            o.id = id;
            texmap_no += 1;
            o.mtxid = texmap_pt_texmtx(id);
            any_dirty |= flags & MTX_DIRTY != 0;
            if c == COORD_UV {
                uv_ids[uv_len] = t;
                uv_len += 1;
            } else if matches!(c, COORD_REFLECTION | COORD_HILIGHT | COORD_SHADOW) {
                o.coord = index_to_texcoord(texcoord_no);
                texcoord_no += 1;
                any_special |= c != COORD_REFLECTION;
            }
        } else {
            o.id = GX_TEXMAP_NULL;
        }
    }
    for &t in &uv_ids[..uv_len] {
        tobjs[t].coord = index_to_texcoord(texcoord_no);
        texcoord_no += 1;
    }
    if let Some(b) = bump {
        let o = &mut tobjs[b];
        let flags = o.flags;
        o.id = index_to_texmap(texmap_no);
        texmap_no += 1;
        o.mtxid = GX_TEXMTX9;
        o.coord = index_to_texcoord(texcoord_no);
        texcoord_no += 2;
        any_dirty |= flags & MTX_DIRTY != 0;
        any_special |= matches!(flags & COORD_MASK, COORD_SHADOW | COORD_HILIGHT);
    }
    if let Some(t) = toon {
        let o = &mut tobjs[t];
        o.id = index_to_texmap(texmap_no);
        o.coord = index_to_texcoord(texcoord_no);
        texcoord_no += 1;
    }
    (texcoord_no, any_dirty, any_special)
}

#[cold]
#[inline(never)]
fn assign_resources_slow(tobjs: &mut TObjs, first: TObjId) -> (u32, bool, bool) {
    let coord = |t: &TObj| t.flags & COORD_MASK;
    let (mut toon, mut bump) = (None, None);
    let mut cur = Some(first);
    while let Some(t) = cur {
        if coord(&tobjs[t]) == COORD_TOON {
            toon = Some(t);
        } else if tobjs[t].flags & BUMP != 0 {
            bump = Some(t);
        }
        cur = tobjs[t].next;
    }
    let mut limit = 8u32;
    if toon.is_some() {
        limit -= 1;
    }
    if bump.is_some() {
        limit -= 2;
    }
    let (mut texmap_no, mut texcoord_no) = (0u32, 0u32);
    let mut cur = Some(first);
    while let Some(t) = cur {
        let o = &mut tobjs[t];
        if coord(o) == COORD_TOON {
            if Some(t) != toon {
                o.id = GX_TEXMAP_NULL;
            }
        } else if o.flags & BUMP != 0 {
            if Some(t) != bump {
                o.id = GX_TEXMAP_NULL;
            }
        } else if texmap_no < limit {
            o.id = index_to_texmap(texmap_no);
            texmap_no += 1;
            o.mtxid = texmap_pt_texmtx(o.id);
            if matches!(coord(o), COORD_REFLECTION | COORD_HILIGHT | COORD_SHADOW) {
                o.coord = index_to_texcoord(texcoord_no);
                texcoord_no += 1;
            }
        } else {
            o.id = GX_TEXMAP_NULL;
        }
        cur = o.next;
    }
    let mut cur = Some(first);
    while let Some(t) = cur {
        let o = &mut tobjs[t];
        if o.id != GX_TEXMAP_NULL && o.flags & BUMP == 0 && coord(o) == COORD_UV {
            o.coord = index_to_texcoord(texcoord_no);
            texcoord_no += 1;
        }
        cur = o.next;
    }
    if let Some(b) = bump {
        let o = &mut tobjs[b];
        o.id = index_to_texmap(texmap_no);
        texmap_no += 1;
        o.mtxid = GX_TEXMTX9;
        o.coord = index_to_texcoord(texcoord_no);
        texcoord_no += 2;
    }
    if let Some(t) = toon {
        let o = &mut tobjs[t];
        o.id = index_to_texmap(texmap_no);
        o.coord = index_to_texcoord(texcoord_no);
        texcoord_no += 1;
    }
    (texcoord_no, true, true)
}

/// The state `HSD_TObjSetup` changes as the display pass sets up a chain for drawing: it
/// becomes [`TObjs::head`], its resources are assigned, and each TObj with a texture map has
/// its matrix remade if needed.
///
/// The original then loads each texture and palette into GX; the palettes' `tlut_name`s it
/// assigns are written before every read (see [`TlutTable`]). That's the display pass's.
#[doc(alias = "HSD_TObjSetup")]
#[inline]
pub fn setup(tobjs: &mut TObjs, top: Option<TObjId>) {
    let _ = setup_checking_coords(tobjs, top);
}

/// [`setup`], returning whether any mapped texture in the chain uses shadow or highlight
/// coordinates (so the caller can skip its `TObjSetupMtx` pass when none does).
#[inline]
pub(crate) fn setup_checking_coords(tobjs: &mut TObjs, top: Option<TObjId>) -> bool {
    tobjs.head = top;
    if top.is_none() {
        return false;
    }
    let (_, any_dirty, any_special) = assign_resources_inner(tobjs, top);
    if any_dirty {
        let mut cur = top;
        while let Some(t) = cur {
            if tobjs[t].id != GX_TEXMAP_NULL {
                setup_mtx(tobjs, t);
            }
            cur = tobjs[t].next;
        }
    }
    any_special
}

/// Forgets `tobj_head` as HAL's class library is forgotten, `TObjAmnesia`. The class counts
/// and memory it also forgets go with the heap (`HSD_CreateMainHeap`).
#[doc(alias = "TObjAmnesia")]
pub fn amnesia(tobjs: &mut TObjs) {
    tobjs.head = None;
}

/// `HSD_TGTex2Index`: a texture-coordinate generation source's index.
#[doc(alias = "HSD_TGTex2Index")]
pub fn tg_tex_to_index(src: u32) -> u32 {
    assert!(
        (GX_TG_TEX0..GX_TG_TEX0 + 8).contains(&src),
        "texgen source {src}"
    );
    src - GX_TG_TEX0
}

/// `HSD_TexCoordID2TexGenSrc`: the generation source that reads a coordinate. There is none
/// for the last coordinate.
#[doc(alias = "HSD_TexCoordID2TexGenSrc")]
pub fn texcoord_to_texgen_src(coord: u32) -> u32 {
    assert!(coord < 7, "texcoord {coord}");
    GX_TG_TEXCOORD0 + coord
}

/// `HSD_TexCoord2Index`.
#[doc(alias = "HSD_TexCoord2Index")]
pub fn texcoord_to_index(coord: u32) -> u32 {
    assert!(coord < 8, "texcoord {coord}");
    coord
}

/// `HSD_Index2TexCoord`.
#[doc(alias = "HSD_Index2TexCoord")]
pub fn index_to_texcoord(index: u32) -> u32 {
    assert!(index < 8, "texcoord index {index}");
    index
}

/// `HSD_TexMtx2Index`: a texture matrix's index, 10 for the identity.
#[doc(alias = "HSD_TexMtx2Index")]
pub fn texmtx_to_index(mtx: u32) -> u32 {
    match mtx {
        GX_IDENTITY => 10,
        m if (GX_TEXMTX0..=GX_TEXMTX9).contains(&m) && (m - GX_TEXMTX0).is_multiple_of(3) => {
            (m - GX_TEXMTX0) / 3
        }
        m => panic!("texmtx {m} doesn't exist"),
    }
}

/// `HSD_Index2TexMtx`.
#[doc(alias = "HSD_Index2TexMtx")]
pub fn index_to_texmtx(index: u32) -> u32 {
    match index {
        0..=9 => GX_TEXMTX0 + 3 * index,
        10 => GX_IDENTITY,
        i => panic!("texmtx index {i} exceeds the hardware's"),
    }
}

/// `HSD_Index2TexMap`.
#[doc(alias = "HSD_Index2TexMap")]
pub fn index_to_texmap(index: u32) -> u32 {
    assert!(index < 8, "texmap index {index}");
    index
}

/// `HSD_TexMap2Index`.
#[doc(alias = "HSD_TexMap2Index")]
pub fn texmap_to_index(map: u32) -> u32 {
    assert!(map < 8, "texmap {map}");
    map
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state_eq::{StateEq, StateHasher};

    #[derive(melee_derive::StateEq)]
    struct InlineTObj {
        next: Option<TObjId>,
        id: u32,
        src: u32,
        mtxid: u32,
        rotate: Quat,
        scale: Vec3,
        translate: Vec3,
        wrap_s: u32,
        wrap_t: u32,
        repeat_s: u8,
        repeat_t: u8,
        flags: u32,
        blending: f32,
        mag_filt: u32,
        imagedesc: Option<ImageRef>,
        tlut: Option<DataRef>,
        lod: Option<DataRef>,
        aobj: Option<AObjId>,
        imagetbl: Option<DataRef>,
        tluttbl: Option<TlutTable>,
        tlut_no: u8,
        mtx: Mtx34,
        coord: u32,
        tev: Option<TObjTev>,
        tlut_addr: u32,
        tev_addr: u32,
        tluttbl_addr: u32,
        tluttbl_tluts: Vec<u32>,
    }

    #[derive(melee_derive::StateEq)]
    struct InlineTObjs {
        pool: Pool<InlineTObj>,
        head: Option<TObjId>,
    }

    fn hash_of<T: StateEq>(v: &T) -> u64 {
        let mut h = StateHasher::new();
        v.state_hash(&mut h);
        h.finish()
    }

    fn inline_default(tluttbl_tluts: Vec<u32>) -> InlineTObj {
        let d = TObj::default();
        InlineTObj {
            next: d.next,
            id: d.id,
            src: d.src,
            mtxid: d.mtxid,
            rotate: d.rotate,
            scale: d.scale,
            translate: d.translate,
            wrap_s: d.wrap_s,
            wrap_t: d.wrap_t,
            repeat_s: d.repeat_s,
            repeat_t: d.repeat_t,
            flags: d.flags,
            blending: d.blending,
            mag_filt: d.mag_filt,
            imagedesc: d.imagedesc,
            tlut: d.tlut.get(),
            lod: d.lod.get(),
            aobj: d.aobj,
            imagetbl: d.imagetbl.get(),
            tluttbl: d.tluttbl(),
            tlut_no: d.tlut_no,
            mtx: d.mtx,
            coord: d.coord,
            tev: d.tev,
            tlut_addr: d.tlut_addr,
            tev_addr: d.tev_addr,
            tluttbl_addr: d.tluttbl_addr,
            tluttbl_tluts,
        }
    }

    #[test]
    fn tobj_is_copy_compact_and_tluttbl_handle_preserves_state_eq() {
        fn assert_copy<T: Copy>() {}
        assert_copy::<TObj>();
        assert!(
            std::mem::size_of::<TObj>() <= 244,
            "TObj grew to {} bytes",
            std::mem::size_of::<TObj>()
        );
        let mut ours = TObjs::default();
        let mut inline = InlineTObjs {
            pool: Pool::default(),
            head: None,
        };

        // Zero-run palette table uses no side-table storage and matches Vec<u32> hash exactly.
        let t0 = ours.alloc_at(0, TObj::default());
        ours.set_tluttbl_zeros(t0, 5);
        assert!(ours.tlut_tables.is_empty());
        let it0 = inline.pool.alloc_at(0, inline_default(vec![0; 5]));
        assert_eq!(t0.raw(), it0);
        assert_eq!(hash_of(&ours), hash_of(&inline));

        // Nonzero modeled addresses go to the side table and reclaim on slot reuse.
        let t1 = ours.alloc_at(0x8000_1000, TObj::default());
        ours.set_tluttbl_tluts(t1, &[0x8001_0000, 0x8001_0010]);
        let it1 = inline
            .pool
            .alloc_at(0x8000_1000, inline_default(vec![0x8001_0000, 0x8001_0010]));
        assert_eq!(t1.raw(), it1);
        assert_eq!(hash_of(&ours), hash_of(&inline));

        ours.pool.free(t1.raw());
        inline.pool.free(it1);
        assert_eq!(hash_of(&ours), hash_of(&inline));

        let t2 = ours.alloc_at(0x8000_2000, TObj::default());
        assert_eq!(t2, t1);
        ours.set_tluttbl_tluts(t2, &[0x8002_0000]);
        assert_eq!(ours.tlut_tables.len(), 1);
        let it2 = inline
            .pool
            .alloc_at(0x8000_2000, inline_default(vec![0x8002_0000]));
        assert_eq!(t2.raw(), it2);
        assert_eq!(hash_of(&ours), hash_of(&inline));

        let mut other = ours.clone();
        other.set_tluttbl_tluts(t2, &[0x8002_0000, 0x8002_0010]);
        let diff = ours.state_diff(&other).expect("tluttbl_tluts diff");
        assert!(
            diff.path().starts_with(".pool.slots[1].tluttbl_tluts"),
            "unexpected diff path: {}",
            diff.path()
        );
    }

    #[test]
    fn tobjs_clone_from_harvests_truncated_tlut_buffers_for_zero_alloc_replay() {
        let mut live = TObjs::default();
        let t0 = live.alloc_at(0x8000_0000, TObj::default());
        live.set_tluttbl_tluts(t0, &[0x8001_0000, 0x8001_0010]);
        assert!(live.spare_tluts.capacity() > 0);
        let snap = live.clone();

        // Advance: allocate a second modelled TLUT entry.
        let t1 = live.alloc_at(0x8000_1000, TObj::default());
        live.set_tluttbl_tluts(t1, &[0x8002_0000, 0x8002_0010, 0x8002_0020]);
        let old_ptr = live.tlut_tables[1].addrs.as_ptr();
        let old_cap = live.tlut_tables[1].addrs.capacity();

        // Rollback to snap: entry 1's buffer is harvested into spare_tluts rather than dropped.
        live.clone_from(&snap);
        assert_eq!(live.tlut_tables.len(), 1);
        assert_eq!(live.spare_tluts.len(), 1);
        assert_eq!(live.spare_tluts[0].as_ptr(), old_ptr);

        // Replaying the allocation pops and reuses the exact same backing buffer without allocating.
        let t1_again = live.alloc_at(0x8000_1000, TObj::default());
        live.set_tluttbl_tluts(t1_again, &[0x8002_0000, 0x8002_0010, 0x8002_0020]);
        assert_eq!(live.tlut_tables[1].addrs.as_ptr(), old_ptr);
        assert_eq!(live.tlut_tables[1].addrs.capacity(), old_cap);
        assert!(live.spare_tluts.is_empty());

        // Two-buffer rollback in BOTH size orders (large-then-small and small-then-large) must
        // reuse existing capacity without reallocating either buffer.
        for (first, second) in [
            (vec![0x8003_0000u32; 16], vec![0x8004_0000u32; 2]),
            (vec![0x8004_0000u32; 2], vec![0x8003_0000u32; 16]),
        ] {
            let snap2 = live.clone();
            let a = live.alloc_at(0x8000_2000, TObj::default());
            live.set_tluttbl_tluts(a, &first);
            let b = live.alloc_at(0x8000_3000, TObj::default());
            live.set_tluttbl_tluts(b, &second);
            let ptr_a = live.tlut_tables[2].addrs.as_ptr();
            let ptr_b = live.tlut_tables[3].addrs.as_ptr();

            live.clone_from(&snap2);
            assert_eq!(live.tlut_tables.len(), 2);

            let a2 = live.alloc_at(0x8000_2000, TObj::default());
            live.set_tluttbl_tluts(a2, &first);
            let b2 = live.alloc_at(0x8000_3000, TObj::default());
            live.set_tluttbl_tluts(b2, &second);
            assert_eq!(live.tlut_tables[2].addrs.as_ptr(), ptr_a);
            assert_eq!(live.tlut_tables[3].addrs.as_ptr(), ptr_b);
            live.clone_from(&snap2);
            live.spare_tluts.clear();
        }

        // Crossed-capacity shared-slot rollback in BOTH directions (`[2, 16] -> [16, 2]` and
        // `[16, 2] -> [2, 16]`) exchanges backing Vecs without reallocating when spares are empty.
        for (dst_a, dst_b, src_a, src_b) in [(2usize, 16usize, 16usize, 2usize), (16, 2, 2, 16)] {
            let mut dst = TObjs::default();
            let d0 = dst.alloc_at(0x8001_0000, TObj::default());
            dst.set_tluttbl_tluts(d0, &vec![0x8005_0000; dst_a]);
            let d1 = dst.alloc_at(0x8001_1000, TObj::default());
            dst.set_tluttbl_tluts(d1, &vec![0x8006_0000; dst_b]);
            dst.spare_tluts.clear();
            let ptr0 = dst.tlut_tables[0].addrs.as_ptr();
            let ptr1 = dst.tlut_tables[1].addrs.as_ptr();

            let mut src = TObjs::default();
            let s0 = src.alloc_at(0x8001_0000, TObj::default());
            src.set_tluttbl_tluts(s0, &vec![0x8007_0000; src_a]);
            let s1 = src.alloc_at(0x8001_1000, TObj::default());
            src.set_tluttbl_tluts(s1, &vec![0x8008_0000; src_b]);

            dst.clone_from(&src);
            assert_eq!(dst.tlut_tables[0].addrs.as_ptr(), ptr1);
            assert_eq!(dst.tlut_tables[1].addrs.as_ptr(), ptr0);
            assert_eq!(
                dst.tlut_tables[0].addrs.as_slice(),
                &vec![0x8007_0000; src_a]
            );
            assert_eq!(
                dst.tlut_tables[1].addrs.as_slice(),
                &vec![0x8008_0000; src_b]
            );
        }

        // Three-way capacity rotation (`[16, 8, 4]` <-> `[8, 4, 16]`) must also reuse all three
        // backing Vecs without reallocating when spares are empty.
        for (dst_lens, src_lens) in [([16usize, 8, 4], [8usize, 4, 16]), ([8, 4, 16], [16, 8, 4])] {
            let mut dst = TObjs::default();
            for (k, &len) in dst_lens.iter().enumerate() {
                let id = dst.alloc_at(0x8002_0000 + k as u32 * 0x1000, TObj::default());
                dst.set_tluttbl_tluts(id, &vec![0x8009_0000 + k as u32; len]);
            }
            dst.spare_tluts.clear();
            let orig_ptrs: [usize; 3] =
                std::array::from_fn(|k| dst.tlut_tables[k].addrs.as_ptr() as usize);

            let mut src = TObjs::default();
            for (k, &len) in src_lens.iter().enumerate() {
                let id = src.alloc_at(0x8002_0000 + k as u32 * 0x1000, TObj::default());
                src.set_tluttbl_tluts(id, &vec![0x800A_0000 + k as u32; len]);
            }

            dst.clone_from(&src);
            let mut after_ptrs: [usize; 3] =
                std::array::from_fn(|k| dst.tlut_tables[k].addrs.as_ptr() as usize);
            let mut expected_ptrs = orig_ptrs;
            after_ptrs.sort_unstable();
            expected_ptrs.sort_unstable();
            assert_eq!(after_ptrs, expected_ptrs, "3-way rotation reallocated");
            for (k, &len) in src_lens.iter().enumerate() {
                assert_eq!(
                    dst.tlut_tables[k].addrs.as_slice(),
                    &vec![0x800A_0000 + k as u32; len]
                );
            }
        }
    }
}
