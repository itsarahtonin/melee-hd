//! Material objects, HAL's MObj (`sysdolphin/baselib/mobj.c`): a display object's material,
//! with its render mode, colors, pixel-engine settings, chain of textures and the animation
//! of its colors.
//!
//! What the display pass does with an MObj (material colors and render modes in GX) is the
//! presentation's; [`compile_tev`] and [`setup`] port the state those functions change, the
//! material's compiled TEV among it.

use std::ops::{Index, IndexMut};

use gekko_fp as fp;
use melee_data::archive::{Archives, DataRef};

use super::Objects;
use super::aobj::{self, AObjId};
use super::fobj::Value;
use super::jobj;
use super::pool::Pool;
use super::texp::{CNSTS_INLINE, CnstReg, InlineVec, STAGES_INLINE, TevDesc, TevStage};
use super::tobj::{self, Color, ImageRef, TOBJ_ANIM, TObjId, TObjs};
use crate::fpu::{copy, mem, reg};

crate::hsd_id! {
    /// An MObj's slot.
    pub struct MObjId;
}

/// The material-animation flag of `HSD_*ReqAnimByFlags` (`MOBJ_ANIM`).
pub const MOBJ_ANIM: u32 = 0x4;
/// Every animation flag (`ALL_ANIM`).
pub const ALL_ANIM: u32 = 0x7FF;

/// `rendermode` bits (`RENDER_*`) melee-sim reads.
pub const RENDER_TOON: u32 = 1 << 12;
pub const RENDER_SHADOW: u32 = 1 << 26;

/// Animated channels (`HSD_A_M_*`).
const A_AMBIENT_R: u8 = 1;
const A_AMBIENT_G: u8 = 2;
const A_AMBIENT_B: u8 = 3;
const A_DIFFUSE_R: u8 = 4;
const A_DIFFUSE_G: u8 = 5;
const A_DIFFUSE_B: u8 = 6;
const A_SPECULAR_R: u8 = 7;
const A_SPECULAR_G: u8 = 8;
const A_SPECULAR_B: u8 = 9;
const A_ALPHA: u8 = 10;
const A_PE_REF0: u8 = 11;
const A_PE_REF1: u8 = 12;
const A_PE_DSTALPHA: u8 = 13;

/// Which class an MObj belongs to: `hsdMObj` or one the game derives from it, whose methods
/// replace HAL's (fighters' `ftMObj`, stages' `gr_mobj`, items' `it_mobj`).
#[doc(alias = "ftMaterial_800BF260")]
#[doc(alias = "grMaterial_801C8E74")]
#[doc(alias = "it_80277D08")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, melee_derive::StateEq)]
pub enum MObjClass {
    #[default]
    Hsd,
    /// Stages' `gr_mobj` (`grMaterial_803E0A20`): HAL's but for its display setup, which adds
    /// the stage object's color overlay and alpha.
    Ground,
    /// Items' `it_mobj` (`itmaterial.c`): HAL's but for its display setup.
    Item,
    /// Fighters' `ftMObj` (`ftMaterial_800BF260`): HAL's but for its display setup
    /// (`ftMaterial_800BF2B8`).
    Fighter,
}

/// `HSD_Material`.
#[derive(Clone, Copy, Debug, Default, PartialEq, melee_derive::StateEq)]
pub struct Material {
    pub ambient: Color,
    pub diffuse: Color,
    pub specular: Color,
    pub alpha: f32,
    pub shininess: f32,
}

impl Material {
    /// A black, opaque material, `HSD_MaterialAlloc`.
    #[doc(alias = "HSD_MaterialAlloc")]
    pub fn new() -> Material {
        Material {
            alpha: 1.0,
            ..Material::default()
        }
    }

    /// A copy of a descriptor, as `memcpy` makes it.
    fn read(data: &Archives, d: DataRef) -> Material {
        let color = |o| {
            let at = d.at(o);
            Color {
                r: data.u8(at),
                g: data.u8(at.at(1)),
                b: data.u8(at.at(2)),
                a: data.u8(at.at(3)),
            }
        };
        Material {
            ambient: color(0),
            diffuse: color(4),
            specular: color(8),
            alpha: f32::from_bits(data.u32(d.at(0xC))),
            shininess: f32::from_bits(data.u32(d.at(0x10))),
        }
    }
}

/// `HSD_PEDesc`: pixel-engine settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, melee_derive::StateEq)]
pub struct PeDesc {
    pub flags: u8,
    pub ref0: u8,
    pub ref1: u8,
    pub dst_alpha: u8,
    pub ty: u8,
    pub src_factor: u8,
    pub dst_factor: u8,
    pub logic_op: u8,
    pub z_comp: u8,
    pub alpha_comp0: u8,
    pub alpha_op: u8,
    pub alpha_comp1: u8,
}

impl PeDesc {
    fn read(data: &Archives, d: DataRef) -> PeDesc {
        let b = |o| data.u8(d.at(o));
        PeDesc {
            flags: b(0),
            ref0: b(1),
            ref1: b(2),
            dst_alpha: b(3),
            ty: b(4),
            src_factor: b(5),
            dst_factor: b(6),
            logic_op: b(7),
            z_comp: b(8),
            alpha_comp0: b(9),
            alpha_op: b(10),
            alpha_comp1: b(11),
        }
    }
}

/// Opaque handle into [`MObjs`]'s side table for a material's allocator-model addresses
/// (`MObjHeap`). Its inner index is private so callers can construct [`MObj`] with
/// `..MObj::default()` without forging out-of-bounds indices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MObjHeapSlot(u32);

impl MObjHeapSlot {
    const NONE: Self = Self(u32::MAX);
}

impl Default for MObjHeapSlot {
    fn default() -> Self {
        Self::NONE
    }
}

/// `HSD_MObj`.
#[derive(melee_derive::CloneFrom, Debug, Default)]
pub struct MObj {
    pub class: MObjClass,
    pub rendermode: u32,
    pub tobj: Option<TObjId>,
    /// Null in an MObj allocated but never loaded.
    pub mat: Option<Material>,
    pub pe: Option<PeDesc>,
    pub aobj: Option<AObjId>,
    /// Its compiled TEV (`tevdesc`, `texp`), as its last [`compile_tev`] made it from its
    /// textures then; `HSD_MObjSetup` draws with it whatever its textures have become since.
    /// Only the display pass reads it. Null until compiled.
    pub tev: Option<super::texp::TevDesc>,
    /// Side-table handle for where the original's allocators put its parts (`docs/engine.md`), or
    /// [`MObjHeapSlot::NONE`] when the allocator model is off (all zeros). Kept out-of-line so
    /// gameplay snapshots don't copy 140 bytes of zeros per material.
    pub heap_slot: MObjHeapSlot,
}

/// Where an MObj's parts are in the original: its material and pixel engine settings, and the
/// pieces its compiled TEV keeps (the stages, last made first, and the constants the stages
/// read, in their list's order).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, melee_derive::StateEq)]
pub struct MObjHeap {
    pub mat: u32,
    pub pe: u32,
    pub tevdesc: [u32; 16],
    pub n_tevdesc: u8,
    pub cnsts: [u32; 16],
    pub n_cnsts: u8,
}

impl MObjClass {
    /// The allocator model's class (`docs/engine.md`).
    pub fn heap(self) -> super::heap::Class {
        match self {
            MObjClass::Hsd => super::heap::Class::MObj,
            MObjClass::Ground => super::heap::Class::GrMObj,
            MObjClass::Item => super::heap::Class::ItMObj,
            MObjClass::Fighter => super::heap::Class::FtMObj,
        }
    }
}

/// Gives a material another class, `hsdChangeClass`.
#[doc(alias = "hsdChangeClass")]
pub fn change_class(mobjs: &mut MObjs, m: MObjId, class: MObjClass) {
    super::heap::change_class(mobjs[m].class.heap(), class.heap());
    mobjs[m].class = class;
}

impl MObj {
    fn mat(&mut self) -> &mut Material {
        self.mat.as_mut().expect("an MObj without a material")
    }

    fn state_diff_with(
        &self,
        self_heap: MObjHeap,
        other: &Self,
        other_heap: MObjHeap,
    ) -> Option<crate::state_eq::Diff> {
        use crate::state_eq::StateEq;
        None.or_else(|| {
            self.class
                .state_diff(&other.class)
                .map(|d| d.field("class"))
        })
        .or_else(|| {
            self.rendermode
                .state_diff(&other.rendermode)
                .map(|d| d.field("rendermode"))
        })
        .or_else(|| self.tobj.state_diff(&other.tobj).map(|d| d.field("tobj")))
        .or_else(|| self.mat.state_diff(&other.mat).map(|d| d.field("mat")))
        .or_else(|| self.pe.state_diff(&other.pe).map(|d| d.field("pe")))
        .or_else(|| self.aobj.state_diff(&other.aobj).map(|d| d.field("aobj")))
        .or_else(|| self.tev.state_diff(&other.tev).map(|d| d.field("tev")))
        .or_else(|| self_heap.state_diff(&other_heap).map(|d| d.field("heap")))
    }

    fn state_diffs_with(
        &self,
        self_heap: MObjHeap,
        other: &Self,
        other_heap: MObjHeap,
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
        field!("class", self.class, other.class);
        field!("rendermode", self.rendermode, other.rendermode);
        field!("tobj", self.tobj, other.tobj);
        field!("mat", self.mat, other.mat);
        field!("pe", self.pe, other.pe);
        field!("aobj", self.aobj, other.aobj);
        field!("tev", self.tev, other.tev);
        field!("heap", self_heap, other_heap);
    }

    fn state_hash_with(&self, heap: MObjHeap, h: &mut crate::state_eq::StateHasher) {
        use crate::state_eq::StateEq;
        self.class.state_hash(h);
        self.rendermode.state_hash(h);
        self.tobj.state_hash(h);
        self.mat.state_hash(h);
        self.pe.state_hash(h);
        self.aobj.state_hash(h);
        self.tev.state_hash(h);
        heap.state_hash(h);
    }
}

/// The MObj pool and mobj.c's globals.
#[derive(Debug)]
pub struct MObjs {
    pub pool: Pool<MObj>,
    /// Out-of-line [`MObjHeap`] storage (empty when the allocator model is off) with an intrusive
    /// free list stored in reclaimed slots' `mat` field so slot reuse and restores never allocate
    /// a free-list buffer.
    heaps: Vec<MObjHeap>,
    heap_free_head: u32,
    /// The MObj the display pass is drawing (`current_mobj`).
    pub current: Option<MObjId>,
    /// The toon-shading texture put before toon materials' textures (`tobj_toon`).
    pub toon: Option<TObjId>,
    /// Shadow textures put after shadowed materials' textures (`tobj_shadows`).
    pub shadows: Option<TObjId>,
    /// Room the TEV compiles keep (`hsd::texp_heap`).
    pub texp_scratch: super::texp_heap::Scratch,
    /// Heap storage of compiled TEVs too long to hold inline ([`TevDesc`]) that a restore
    /// would have dropped, for the restores and compiles that need some: no state, so a
    /// restore keeps the target's and a snapshot starts without.
    pub spare_stages: Vec<Vec<TevStage>>,
    pub spare_cnsts: Vec<Vec<CnstReg>>,
}

impl Default for MObjs {
    fn default() -> Self {
        Self {
            pool: Pool::default(),
            heaps: Vec::new(),
            heap_free_head: MObjHeapSlot::NONE.0,
            current: None,
            toon: None,
            shadows: None,
            texp_scratch: Default::default(),
            spare_stages: Vec::new(),
            spare_cnsts: Vec::new(),
        }
    }
}

impl MObjs {
    /// Allocates a material slot at `addr`, reclaiming any side-table heap entry owned by the
    /// overwritten freed slot onto the intrusive free list without allocating.
    pub fn alloc_at(&mut self, addr: u32, value: MObj) -> MObjId {
        let (slot, replaced) = self.pool.alloc_at_replacing(addr, value);
        if let Some(old) = replaced
            && old.heap_slot != MObjHeapSlot::NONE
        {
            let idx = old.heap_slot.0;
            self.heaps[idx as usize].mat = self.heap_free_head;
            self.heap_free_head = idx;
        }
        MObjId::new(slot)
    }

    /// Retires the pool and clears its side-table allocator records.
    pub fn retire(&mut self) {
        self.pool.retire();
        self.heaps.clear();
        self.heap_free_head = MObjHeapSlot::NONE.0;
    }

    #[inline]
    fn heap_of(&self, o: &MObj) -> MObjHeap {
        if o.heap_slot == MObjHeapSlot::NONE {
            MObjHeap::default()
        } else {
            self.heaps[o.heap_slot.0 as usize]
        }
    }

    /// Material `m`'s allocator-model addresses (`MObjHeap::default()` when none were recorded).
    #[inline]
    pub fn heap(&self, m: MObjId) -> MObjHeap {
        self.heap_of(&self.pool[m.raw()])
    }

    /// Mutable access to material `m`'s allocator-model addresses, allocating a side-table entry
    /// on first mutation.
    pub fn heap_mut(&mut self, m: MObjId) -> &mut MObjHeap {
        let slot = self.pool[m.raw()].heap_slot;
        let idx = if slot != MObjHeapSlot::NONE {
            slot.0
        } else {
            let idx = if self.heap_free_head != MObjHeapSlot::NONE.0 {
                let free = self.heap_free_head;
                self.heap_free_head = self.heaps[free as usize].mat;
                self.heaps[free as usize] = MObjHeap::default();
                free
            } else {
                let idx = u32::try_from(self.heaps.len()).expect("MObjHeap pool overflow");
                assert!(idx != MObjHeapSlot::NONE.0, "MObjHeap pool overflow");
                self.heaps.push(MObjHeap::default());
                idx
            };
            self.pool[m.raw()].heap_slot = MObjHeapSlot(idx);
            idx
        };
        &mut self.heaps[idx as usize]
    }

    /// Sets material `m`'s allocator-model addresses, keeping `heaps` empty if `heap` is default
    /// and `m` has no existing side-table entry.
    pub fn set_heap(&mut self, m: MObjId, heap: MObjHeap) {
        if heap == MObjHeap::default() && self.pool[m.raw()].heap_slot == MObjHeapSlot::NONE {
            return;
        }
        *self.heap_mut(m) = heap;
    }
}

impl crate::state_eq::StateEq for MObjs {
    fn state_diff(&self, other: &Self) -> Option<crate::state_eq::Diff> {
        self.pool
            .state_diff_with(&other.pool, |a, b| {
                a.state_diff_with(self.heap_of(a), b, other.heap_of(b))
            })
            .map(|d| d.field("pool"))
            .or_else(|| {
                self.current
                    .state_diff(&other.current)
                    .map(|d| d.field("current"))
            })
            .or_else(|| self.toon.state_diff(&other.toon).map(|d| d.field("toon")))
            .or_else(|| {
                self.shadows
                    .state_diff(&other.shadows)
                    .map(|d| d.field("shadows"))
            })
    }

    fn state_diffs(&self, other: &Self, out: &mut Vec<crate::state_eq::Diff>) {
        use crate::state_eq::{Diff, diffs_in};
        let s = out.len();
        self.pool.state_diffs_with(&other.pool, out, |a, b, out| {
            a.state_diffs_with(self.heap_of(a), b, other.heap_of(b), out);
        });
        for d in &mut out[s..] {
            *d = std::mem::replace(d, Diff::new(String::new())).field("pool");
        }
        diffs_in(&self.current, &other.current, out, ".current");
        diffs_in(&self.toon, &other.toon, out, ".toon");
        diffs_in(&self.shadows, &other.shadows, out, ".shadows");
    }

    fn state_hash(&self, h: &mut crate::state_eq::StateHasher) {
        self.pool.state_hash_with(h, |m, h| {
            m.state_hash_with(self.heap_of(m), h);
        });
        self.current.state_hash(h);
        self.toon.state_hash(h);
        self.shadows.state_hash(h);
    }
}

/// How many spare lists of each kind an [`MObjs`] keeps at most.
const SPARE_TEVS: usize = 256;

/// Keeps a list's heap storage in `spares`, up to [`SPARE_TEVS`].
fn keep_heap<T: Copy + Default, const N: usize>(
    list: &mut InlineVec<T, N>,
    spares: &mut Vec<Vec<T>>,
) {
    if spares.len() < SPARE_TEVS
        && let Some(v) = list.take_heap()
    {
        if spares.capacity() == 0 {
            spares.reserve_exact(SPARE_TEVS);
        }
        spares.push(v);
    }
}

/// Gives a list a spare's heap storage when it is to hold `n` items, more than fit inline.
fn give_heap<T: Copy + Default, const N: usize>(
    list: &mut InlineVec<T, N>,
    n: usize,
    spares: &mut Vec<Vec<T>>,
) {
    if n > N
        && !list.spilled()
        && let Some(v) = spares.pop()
    {
        list.give_heap(v);
    }
}

/// Readies a list to be written with `n` items: a spare's heap storage when they won't fit
/// inline, else its own heap storage kept as a spare.
fn fit<T: Copy + Default, const N: usize>(
    list: &mut InlineVec<T, N>,
    n: usize,
    spares: &mut Vec<Vec<T>>,
) {
    if n > N {
        give_heap(list, n, spares);
    } else {
        keep_heap(list, spares);
    }
}

/// `melee_derive::CloneFrom`'s copy, field by field, except that a restore first keeps as
/// spares the heap storage of the compiled TEVs that won't need it (slots past the source's,
/// materials the source hasn't compiled or whose lists fit inline), and gives a spare's to the
/// lists it would otherwise allocate (the source's longer than fit inline, where the target's
/// are inline). So a list is on the heap only while it holds more than fits inline, and the
/// rest of the heap storage stays free for the compiles after the restore: storage left in a
/// slot whose list fits would be out of their reach until that slot was reused.
impl Clone for MObjs {
    fn clone(&self) -> Self {
        MObjs {
            pool: self.pool.clone(),
            heaps: self.heaps.clone(),
            heap_free_head: self.heap_free_head,
            current: self.current,
            toon: self.toon,
            shadows: self.shadows,
            texp_scratch: Default::default(),
            spare_stages: Vec::new(),
            spare_cnsts: Vec::new(),
        }
    }

    fn clone_from(&mut self, source: &Self) {
        let theirs = source.pool.stored();
        let ours = self.pool.stored_mut();
        for (i, m) in ours.iter_mut().enumerate() {
            let Some(tev) = &mut m.tev else { continue };
            let t = theirs.get(i).and_then(|m| m.tev.as_ref());
            if t.is_none_or(|t| t.stages.len() <= STAGES_INLINE) {
                keep_heap(&mut tev.stages, &mut self.spare_stages);
            }
            if t.is_none_or(|t| t.cnsts.len() <= CNSTS_INLINE) {
                keep_heap(&mut tev.cnsts, &mut self.spare_cnsts);
            }
        }
        for (ours, theirs) in ours.iter_mut().zip(theirs) {
            let Some(t) = &theirs.tev else { continue };
            if t.stages.len() > STAGES_INLINE || t.cnsts.len() > CNSTS_INLINE {
                let o = ours.tev.get_or_insert_with(TevDesc::default);
                give_heap(&mut o.stages, t.stages.len(), &mut self.spare_stages);
                give_heap(&mut o.cnsts, t.cnsts.len(), &mut self.spare_cnsts);
            }
        }
        self.pool.clone_from(&source.pool);
        self.heaps.clone_from(&source.heaps);
        self.heap_free_head = source.heap_free_head;
        self.current = source.current;
        self.toon = source.toon;
        self.shadows = source.shadows;
    }
}

impl Index<MObjId> for MObjs {
    type Output = MObj;
    #[inline]
    fn index(&self, m: MObjId) -> &MObj {
        &self.pool[m.raw()]
    }
}

impl IndexMut<MObjId> for MObjs {
    #[inline]
    fn index_mut(&mut self, m: MObjId) -> &mut MObj {
        &mut self.pool[m.raw()]
    }
}

/// `HSD_MObjSetCurrent`.
#[doc(alias = "HSD_MObjSetCurrent")]
#[inline]
pub fn set_current(mobjs: &mut MObjs, m: Option<MObjId>) {
    mobjs.current = m;
}

/// Sets render-mode bits, `HSD_MObjSetFlags`.
#[doc(alias = "HSD_MObjSetFlags")]
pub fn set_flags(mobjs: &mut MObjs, m: Option<MObjId>, flags: u32) {
    if let Some(m) = m {
        mobjs[m].rendermode |= flags;
    }
}

/// Clears render-mode bits, `HSD_MObjClearFlags`.
#[doc(alias = "HSD_MObjClearFlags")]
pub fn clear_flags(mobjs: &mut MObjs, m: Option<MObjId>, flags: u32) {
    if let Some(m) = m {
        mobjs[m].rendermode &= !flags;
    }
}

/// Frees the material's animation if `flags` has [`MOBJ_ANIM`], and its textures' if it has
/// [`TOBJ_ANIM`], `HSD_MObjRemoveAnimByFlags`.
#[doc(alias = "HSD_MObjRemoveAnimByFlags")]
pub fn remove_anim_by_flags(objs: &mut Objects, m: Option<MObjId>, flags: u32) {
    let Some(m) = m else { return };
    if flags & MOBJ_ANIM != 0 {
        jobj::remove_aobj(objs, objs.mobjs[m].aobj);
        objs.mobjs[m].aobj = None;
    }
    if flags & TOBJ_ANIM != 0 {
        tobj::remove_anim_all(objs, objs.mobjs[m].tobj);
    }
}

/// Gives a material its animation from an `HSD_MatAnim`, and its textures theirs from the
/// MatAnim's texture animations, `HSD_MObjAddAnim`. (A MatAnim's render animation isn't used.)
#[doc(alias = "HSD_MObjAddAnim")]
pub fn add_anim(objs: &mut Objects, data: &Archives, m: Option<MObjId>, matanim: Option<DataRef>) {
    let (Some(m), Some(ma)) = (m, matanim) else {
        return;
    };
    if let Some(a) = objs.mobjs[m].aobj {
        jobj::remove_aobj(objs, Some(a));
    }
    let a = jobj::load_aobj(objs, data, data.ptr(ma.at(4)));
    if a.is_some() {
        objs.dobj_anim_epoch.bump();
    }
    objs.mobjs[m].aobj = a;
    tobj::add_anim_all(objs, data, objs.mobjs[m].tobj, data.ptr(ma.at(8)));
}

/// Restarts the material's animation at `frame` if `flags` has [`MOBJ_ANIM`], and its
/// textures' by `flags`, `HSD_MObjReqAnimByFlags`.
#[doc(alias = "HSD_MObjReqAnimByFlags")]
pub fn req_anim_by_flags(objs: &mut Objects, m: Option<MObjId>, frame: f32, flags: u32) {
    let Some(m) = m else { return };
    if flags & MOBJ_ANIM != 0 {
        aobj::req_anim(&mut objs.aobjs, &mut objs.fobjs, objs.mobjs[m].aobj, frame);
    }
    tobj::req_anim_all_by_flags(objs, objs.mobjs[m].tobj, frame, flags);
}

/// Restarts every animation of a material at `frame`, `HSD_MObjReqAnim`.
#[doc(alias = "HSD_MObjReqAnim")]
pub fn req_anim(objs: &mut Objects, m: Option<MObjId>, frame: f32) {
    req_anim_by_flags(objs, m, frame, ALL_ANIM);
}

/// Hands an animated value to a material, `MObjUpdateFunc`.
///
/// A stale value (`Value::Stale`), a RAM address, gives every channel the same result
/// whatever the address: 0 as a color, and an alpha of 1.
#[doc(alias = "MObjUpdateFunc")]
pub fn update(mobjs: &mut MObjs, m: MObjId, ty: u8, value: Value) {
    let v = value.or_address();
    let o = &mut mobjs[m];
    let c = || tobj::color_channel(v);
    match ty {
        A_AMBIENT_R => o.mat().ambient.r = c(),
        A_AMBIENT_G => o.mat().ambient.g = c(),
        A_AMBIENT_B => o.mat().ambient.b = c(),
        A_DIFFUSE_R => o.mat().diffuse.r = c(),
        A_DIFFUSE_G => o.mat().diffuse.g = c(),
        A_DIFFUSE_B => o.mat().diffuse.b = c(),
        A_ALPHA => o.mat().alpha = mem(fp::fsubs(1.0, reg(v))),
        A_SPECULAR_R => o.mat().specular.r = c(),
        A_SPECULAR_G => o.mat().specular.g = c(),
        A_SPECULAR_B => o.mat().specular.b = c(),
        A_PE_REF0 | A_PE_REF1 | A_PE_DSTALPHA => {
            if let Some(pe) = o.pe.as_mut() {
                let field = match ty {
                    A_PE_REF0 => &mut pe.ref0,
                    A_PE_REF1 => &mut pe.ref1,
                    _ => &mut pe.dst_alpha,
                };
                *field = c();
            }
        }
        _ => {}
    }
}

/// Advances a material's animation one frame, then its textures', `HSD_MObjAnim`.
#[doc(alias = "HSD_MObjAnim")]
pub fn anim(objs: &mut Objects, data: &Archives, m: Option<MObjId>) {
    let _ = anim_tracked(objs, data, m);
}

/// [`anim`], returning whether the material or any of its textures has an attached `AObj`.
#[inline]
pub(crate) fn anim_tracked(objs: &mut Objects, data: &Archives, m: Option<MObjId>) -> bool {
    let Some(m) = m else { return false };
    let mut any = false;
    if let Some(a) = objs.mobjs[m].aobj {
        any = true;
        let mut up = |objs: &mut Objects, ty: u8, v: Value| update(&mut objs.mobjs, m, ty, v);
        aobj::interpret_fn(objs, data, a, &mut up);
    }
    if let Some(t) = objs.mobjs[m].tobj {
        any |= tobj::anim_all_tracked(objs, data, Some(t));
    }
    any
}

/// A new, empty MObj of HAL's class, `HSD_MObjAlloc`. Its addresses in the original come from
/// `hsdAllocMemPiece`, as a TObj's do (see `tobj::alloc`).
#[doc(alias = "HSD_MObjAlloc")]
pub fn alloc(mobjs: &mut MObjs) -> MObjId {
    let addr = super::heap::class_alloc(super::heap::Class::MObj);
    // The slot to be reused still holds its last material's compiled TEV, unless a scene before
    // left it: heap storage it has is kept for a later compile.
    if let Some(slot) = mobjs.pool.reused_at(addr)
        && let Some(tev) = mobjs.pool.get_mut(slot).and_then(|m| m.tev.as_mut())
    {
        keep_heap(&mut tev.stages, &mut mobjs.spare_stages);
        keep_heap(&mut tev.cnsts, &mut mobjs.spare_cnsts);
    }
    mobjs.alloc_at(addr, MObj::default())
}

/// `sizeof(HSD_Material)` and `sizeof(HSD_PEDesc)`, the pieces an MObj's material and pixel
/// engine settings take.
const MATERIAL_SIZE: u32 = 0x14;
const PE_SIZE: u32 = 0xC;

/// Builds an MObj and its textures from a descriptor and assigns the textures' resources,
/// `HSD_MObjLoadDesc`.
///
/// A descriptor naming a class (`class_name`) would be built by that class; none on the disc
/// does, so such a descriptor panics here.
#[doc(alias = "HSD_MObjLoadDesc")]
#[doc(alias = "MObjLoad")]
pub fn load_desc(objs: &mut Objects, data: &Archives, desc: Option<DataRef>) -> Option<MObjId> {
    let d = desc?;
    assert!(
        data.ptr(d).is_none(),
        "MObjDesc {d:?} names a class, which melee-sim doesn't look up"
    );
    let patched = objs.rendermode_patches.get(&d).copied().unwrap_or(0);
    let m = alloc(&mut objs.mobjs);
    let tobj = tobj::load_desc(&mut objs.tobjs, data, data.ptr(d.at(8)));
    // A descriptor without a material would make the original copy from null.
    let mat = Material::read(data, data.ptr(d.at(0xC)).expect("an MObjDesc's material"));
    let o = &mut objs.mobjs[m];
    o.rendermode = data.u32(d.at(4)) | patched | RENDER_TOON;
    o.tobj = tobj;
    o.mat = Some(mat);
    let mat_addr = super::heap::piece_alloc(MATERIAL_SIZE);
    let pe_addr = if let Some(pe) = data.ptr(d.at(0x14)) {
        o.pe = Some(PeDesc::read(data, pe));
        super::heap::piece_alloc(PE_SIZE)
    } else {
        0
    };
    o.aobj = None;
    if mat_addr != 0 || pe_addr != 0 {
        let h = objs.mobjs.heap_mut(m);
        h.mat = mat_addr;
        h.pe = pe_addr;
    }
    compile_tev(objs, Some(m));
    Some(m)
}

/// Where a borrowed shadow chain was hung from: a local variable, or a TObj's `next`.
enum Tail {
    Local,
    Next(TObjId),
}

/// A material's textures as the display sees them: after the toon texture (left pointing at
/// them) for a toon material, and with the shadow textures hung after them for a shadowed one.
#[inline]
fn borrow_chain(
    mobjs: &MObjs,
    tobjs: &mut TObjs,
    m: MObjId,
    rendermode: u32,
) -> (Option<TObjId>, Option<Tail>) {
    let mut first = mobjs[m].tobj;
    let mut tail = None;
    if rendermode & RENDER_SHADOW != 0
        && let Some(shadows) = mobjs.shadows
    {
        match first {
            None => {
                first = Some(shadows);
                tail = Some(Tail::Local);
            }
            Some(mut last) => {
                while let Some(next) = tobjs[last].next {
                    last = next;
                }
                tobjs[last].next = Some(shadows);
                tail = Some(Tail::Next(last));
            }
        }
    }
    if rendermode & RENDER_TOON != 0
        && let Some(toon) = mobjs.toon
        && tobjs[toon].imagedesc.is_some()
    {
        tobjs[toon].next = first;
        first = Some(toon);
    }
    (first, tail)
}

/// Unhangs the shadow textures [`borrow_chain`] hung.
#[inline]
fn return_chain(tobjs: &mut TObjs, tail: Option<Tail>) {
    if let Some(Tail::Next(last)) = tail {
        tobjs[last].next = None;
    }
}

/// Assigns the textures' resources for the material's TEV, with the toon and shadow
/// textures it uses, `HSD_MObjCompileTev`.
///
/// It then builds the material's TEV expressions and compiles them into stages
/// (`MObjMakeTExp`, `HSD_TExpCompile`), kept in [`MObj::tev`], which only the display pass
/// reads.
#[doc(alias = "HSD_MObjCompileTev")]
pub fn compile_tev(objs: &mut Objects, m: Option<MObjId>) {
    let Some(m) = m else { return };
    let (mobjs, tobjs) = (&objs.mobjs, &mut objs.tobjs);
    let (first, tail) = borrow_chain(mobjs, tobjs, m, mobjs[m].rendermode);
    tobj::assign_resources(tobjs, first);
    let mut chain = [TObjId::new(0); 32];
    let mut n = 0;
    for t in objs.tobjs.chain(first) {
        chain[n] = t;
        n += 1;
    }
    // The compile runs in the room the compiles keep, and its stages go into the storage the
    // material's last compile, or a freed material's, held.
    let mut s = std::mem::take(&mut objs.mobjs.texp_scratch);
    s.list.clear();
    let root = super::texp::make::mobj_make_texp(objs, m, &chain[..n], &mut s.list);
    let heap = super::heap::modelled();
    if heap {
        super::texp_heap::alloc_exprs(objs, m, &mut s);
    }
    let (num, order) = s.list.schedule_stages(root, &mut s.dag);
    if heap {
        super::texp_heap::finish(objs, m, &s, num);
    }
    let mobjs = &mut objs.mobjs;
    let mut tev = mobjs[m].tev.take().unwrap_or_default();
    // Lists longer than fit inline go to the heap, a spare's storage where there is one; a list
    // that fits gives its heap storage up for the next long compile.
    let cnsts = s.list.num_cnsts();
    fit(&mut tev.stages, num, &mut mobjs.spare_stages);
    fit(&mut tev.cnsts, cnsts, &mut mobjs.spare_cnsts);
    s.list.describe(num, &order, &mut tev);
    debug_assert_eq!(tev.cnsts.len(), cnsts);
    // `TExp2TevDesc` writes no map or coordinates for a stage that samples a texture: its
    // piece keeps what it held there until the first setup.
    let at = mobjs.heap(m).tevdesc;
    super::export::with_image(|img| {
        for (k, st) in tev.stages.iter().take(num).enumerate() {
            if st.tobj.is_some() {
                img.unclaim(at[k] + 0xC, at[k] + 0x14);
            }
        }
    });
    mobjs[m].tev = Some(tev);
    mobjs.texp_scratch = s;
    return_chain(&mut objs.tobjs, tail);
}

/// The state `HSD_MObjSetup` changes as the display pass sets a material up: its textures,
/// with the toon and shadow textures it uses, go through `HSD_TObjSetup` ([`tobj::setup`]).
///
/// The original also sets the material's colors, texture coordinates, TEV stages and render
/// mode in GX: that's the display pass's.
#[doc(alias = "HSD_MObjSetup")]
#[inline]
pub fn setup(objs: &mut Objects, m: MObjId) {
    let _ = setup_checking_coords(objs, m);
}

/// [`setup`], returning whether any mapped texture uses shadow or highlight coordinates.
#[inline]
pub(crate) fn setup_checking_coords(objs: &mut Objects, m: MObjId) -> bool {
    let (mobjs, tobjs) = (&mut objs.mobjs, &mut objs.tobjs);
    let (first, tail) = borrow_chain(mobjs, tobjs, m, mobjs[m].rendermode);
    let has_special = tobj::setup_checking_coords(tobjs, first);
    // `HSD_TExpSetupTev` writes each texture's stage the texture's map and coordinates, which
    // only a session's heap image reads (the display pass takes them from the textures).
    if super::heap::image_on() {
        let n = usize::from(mobjs.heap(m).n_tevdesc);
        if let Some(tev) = &mut mobjs[m].tev {
            for s in tev.stages.iter_mut().take(n) {
                if let Some(t) = s.tobj {
                    s.desc.coord = tobjs[t].coord;
                    s.desc.map = tobjs[t].id;
                }
            }
        }
    }
    return_chain(tobjs, tail);
    has_special
}

/// `HSD_MObjUnset`: clears [`TObjs::head`], as `HSD_TObjSetup(NULL)` does.
#[doc(alias = "HSD_MObjUnset")]
#[inline]
pub fn unset(tobjs: &mut TObjs) {
    tobjs.head = None;
}

/// Sets the toon-shading texture's image, making the texture the first time,
/// `HSD_MObjSetToonTextureImage`.
#[doc(alias = "HSD_MObjSetToonTextureImage")]
pub fn set_toon_texture_image(objs: &mut Objects, image: Option<ImageRef>) {
    let (mobjs, tobjs) = (&mut objs.mobjs, &mut objs.tobjs);
    let toon = *mobjs
        .toon
        .get_or_insert_with(|| tobj::load_toon(tobjs, image));
    tobjs[toon].imagedesc = image;
}

/// `HSD_MObjSetDiffuseColor`.
#[doc(alias = "HSD_MObjSetDiffuseColor")]
pub fn set_diffuse_color(mobjs: &mut MObjs, m: MObjId, r: u8, g: u8, b: u8) {
    let mat = mobjs[m].mat();
    mat.diffuse.r = r;
    mat.diffuse.g = g;
    mat.diffuse.b = b;
}

/// The material's whole diffuse color word written (the staff roll's titles, which write it
/// through the display object's material).
pub fn set_diffuse(mobjs: &mut MObjs, m: MObjId, c: [u8; 4]) {
    let d = &mut mobjs[m].mat().diffuse;
    (d.r, d.g, d.b, d.a) = (c[0], c[1], c[2], c[3]);
}

/// `HSD_MObjSetAlpha`.
#[doc(alias = "HSD_MObjSetAlpha")]
pub fn set_alpha(mobjs: &mut MObjs, m: MObjId, alpha: f32) {
    mobjs[m].mat().alpha = copy(alpha);
}

/// `HSD_MObjGetTObj`.
#[doc(alias = "HSD_MObjGetTObj")]
pub fn tobj(mobjs: &MObjs, m: Option<MObjId>) -> Option<TObjId> {
    m.and_then(|m| mobjs[m].tobj)
}

/// Frees an MObj with its animation and textures, `HSD_MObjRemove` (releasing through
/// `MObjRelease`).
#[doc(alias = "HSD_MObjRemove")]
#[doc(alias = "HSD_TExpFreeTevDesc")]
#[doc(alias = "MObjRelease")]
pub fn remove(objs: &mut Objects, m: Option<MObjId>) {
    let Some(m) = m else { return };
    super::export::with_image(|img| super::export::mobj(objs, img, m));
    jobj::remove_aobj(objs, objs.mobjs[m].aobj);
    let h = objs.mobjs.heap(m);
    if objs.mobjs[m].mat.is_some() {
        super::heap::piece_free(h.mat, MATERIAL_SIZE);
    }
    tobj::remove_all(objs, objs.mobjs[m].tobj);
    // `HSD_TExpFreeTevDesc` and `HSD_TExpFreeList`: the stages from the last made, then the
    // constants in their list's order.
    super::texp_heap::free_kept(objs, m);
    if objs.mobjs[m].pe.is_some() {
        super::heap::piece_free(h.pe, PE_SIZE);
    }
    let class = objs.mobjs[m].class.heap();
    super::heap::class_free(class, objs.mobjs.pool.addr(m.raw()));
    objs.mobjs.pool.free(m.raw());
}

/// Puts a texture at the front of the shadow textures unless it's there already,
/// `HSD_MObjAddShadowTexture`.
#[doc(alias = "HSD_MObjAddShadowTexture")]
pub fn add_shadow_texture(objs: &mut Objects, t: TObjId) {
    let (mobjs, tobjs) = (&mut objs.mobjs, &mut objs.tobjs);
    if tobjs.chain(mobjs.shadows).any(|s| s == t) {
        return;
    }
    tobjs[t].next = mobjs.shadows;
    mobjs.shadows = Some(t);
}

/// Takes a texture out of the shadow textures, or with `None` empties them,
/// `HSD_MObjDeleteShadowTexture`.
#[doc(alias = "HSD_MObjDeleteShadowTexture")]
pub fn delete_shadow_texture(objs: &mut Objects, t: Option<TObjId>) {
    let (mobjs, tobjs) = (&mut objs.mobjs, &mut objs.tobjs);
    match t {
        Some(t) => {
            let mut prev: Option<TObjId> = None;
            let mut cur = mobjs.shadows;
            while let Some(c) = cur {
                if c == t {
                    let next = tobjs[t].next;
                    match prev {
                        None => mobjs.shadows = next,
                        Some(p) => tobjs[p].next = next,
                    }
                    tobjs[t].next = None;
                    return;
                }
                prev = Some(c);
                cur = tobjs[c].next;
            }
        }
        None => {
            while let Some(s) = mobjs.shadows {
                mobjs.shadows = tobjs[s].next;
                tobjs[s].next = None;
            }
        }
    }
}

/// Forgets the toon and shadow textures as HAL's class library is forgotten, `MObjAmnesia`.
/// The class counts and memory it also forgets go with the heap (`HSD_CreateMainHeap`).
#[doc(alias = "MObjAmnesia")]
pub fn amnesia(mobjs: &mut MObjs) {
    mobjs.toon = None;
    mobjs.shadows = None;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state_eq::{StateEq, StateHasher};

    #[derive(melee_derive::StateEq)]
    struct InlineMObj {
        class: MObjClass,
        rendermode: u32,
        tobj: Option<TObjId>,
        mat: Option<Material>,
        pe: Option<PeDesc>,
        aobj: Option<AObjId>,
        tev: Option<super::super::texp::TevDesc>,
        heap: MObjHeap,
    }

    #[derive(melee_derive::StateEq)]
    struct InlineMObjs {
        pool: Pool<InlineMObj>,
        current: Option<MObjId>,
        toon: Option<TObjId>,
        shadows: Option<TObjId>,
    }

    fn hash_of<T: StateEq>(v: &T) -> u64 {
        let mut h = StateHasher::new();
        v.state_hash(&mut h);
        h.finish()
    }

    #[test]
    fn mobj_size_is_halved_and_heap_side_table_preserves_state_eq() {
        assert!(
            std::mem::size_of::<MObj>() <= 400,
            "MObj grew to {} bytes",
            std::mem::size_of::<MObj>()
        );
        let h1 = MObjHeap {
            mat: 0x8001_0000,
            pe: 0x8001_0020,
            n_tevdesc: 2,
            ..Default::default()
        };
        let h2 = MObjHeap {
            mat: 0x8002_0000,
            pe: 0,
            n_cnsts: 1,
            ..Default::default()
        };
        let mut ours = MObjs::default();
        let mut inline = InlineMObjs {
            pool: Pool::default(),
            current: None,
            toon: None,
            shadows: None,
        };

        // Unmodelled material leaves side table completely empty while hashing identically.
        let m0 = ours.alloc_at(0, MObj::default());
        ours.set_heap(m0, MObjHeap::default());
        assert!(ours.heaps.is_empty());
        let im0 = inline.pool.alloc_at(
            0,
            InlineMObj {
                class: MObjClass::Hsd,
                rendermode: 0,
                tobj: None,
                mat: None,
                pe: None,
                aobj: None,
                tev: None,
                heap: MObjHeap::default(),
            },
        );
        assert_eq!(m0.raw(), im0);
        assert_eq!(hash_of(&ours), hash_of(&inline));

        // Modelled material stores heap out-of-line, retains it on free, and reclaims on reuse.
        let m1 = ours.alloc_at(0x8000_1000, MObj::default());
        ours.set_heap(m1, h1);
        let im1 = inline.pool.alloc_at(
            0x8000_1000,
            InlineMObj {
                class: MObjClass::Hsd,
                rendermode: 0,
                tobj: None,
                mat: None,
                pe: None,
                aobj: None,
                tev: None,
                heap: h1,
            },
        );
        assert_eq!(m1.raw(), im1);
        assert_eq!(hash_of(&ours), hash_of(&inline));

        ours.pool.free(m1.raw());
        inline.pool.free(im1);
        assert_eq!(ours.heap(m1), h1);
        assert_eq!(hash_of(&ours), hash_of(&inline));

        let m2 = ours.alloc_at(0x8000_2000, MObj::default());
        assert_eq!(m2, m1);
        assert_eq!(ours.heap(m2), MObjHeap::default());
        ours.set_heap(m2, h2);
        assert_eq!(ours.heaps.len(), 1);
        let im2 = inline.pool.alloc_at(
            0x8000_2000,
            InlineMObj {
                class: MObjClass::Hsd,
                rendermode: 0,
                tobj: None,
                mat: None,
                pe: None,
                aobj: None,
                tev: None,
                heap: h2,
            },
        );
        assert_eq!(m2.raw(), im2);
        assert_eq!(hash_of(&ours), hash_of(&inline));

        let mut other = ours.clone();
        other.set_heap(m2, h1);
        let diff = ours.state_diff(&other).expect("heap diff");
        assert!(
            diff.path().starts_with(".pool.slots[1].heap"),
            "unexpected diff path: {}",
            diff.path()
        );
    }
}
