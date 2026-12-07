//! HAL's system library (sysdolphin): object pools, the GObj scheduler, animation, joints,
//! display objects, materials and textures, cameras, lights, fog, matrices, splines,
//! expression bytecode and particles.

pub mod aobj;
pub mod appsrt;
pub mod bytecode;
pub mod cobj;
pub mod display;
pub mod dobj;
pub mod export;
pub mod fobj;
pub mod fog;
pub mod generator;
pub mod gobj;
pub mod heap;
pub mod id;
pub mod image;
pub mod jobj;
pub mod jpeg;
pub mod jpeg_decode;
pub mod list;
pub mod lobj;
pub mod mobj;
pub mod mtx;
pub mod object;
pub mod particle;
pub mod pobj;
pub mod pool;
pub mod psdisp;
pub mod robj;
pub mod shadow;
pub mod sis;
pub mod sobj;
pub mod spline;
pub mod texp;
pub mod texp_heap;
pub mod tobj;
pub mod wobj;

use std::sync::atomic::{AtomicU64, Ordering};

use melee_data::archive::DataRef;

/// Non-state generation token bumped whenever any DObj/MObj/TObj/PObj animation or display-object
/// link changes, and refreshed on `Default`, `Clone`, and `clone_from`. Lets [`jobj::anim`] skip
/// traversing unanimated DObj/MObj/TObj/PObj chains without storing anything in simulation state.
#[derive(Debug)]
pub struct AnimEpoch(u64);

impl AnimEpoch {
    fn fresh() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }

    #[inline]
    pub fn bump(&mut self) {
        *self = Self::fresh();
    }

    #[inline]
    pub fn get(&self) -> u64 {
        self.0
    }
}

impl Default for AnimEpoch {
    fn default() -> Self {
        Self::fresh()
    }
}

impl Clone for AnimEpoch {
    fn clone(&self) -> Self {
        Self::fresh()
    }

    fn clone_from(&mut self, _source: &Self) {
        *self = Self::fresh();
    }
}

impl crate::state_eq::StateEq for AnimEpoch {
    fn state_diff(&self, _other: &Self) -> Option<crate::state_eq::Diff> {
        None
    }

    fn state_diffs(&self, _other: &Self, _out: &mut Vec<crate::state_eq::Diff>) {}

    fn state_hash(&self, _h: &mut crate::state_eq::StateHasher) {}
}

/// Every HSD object, pooled as the original's allocators pool them, and the HSD globals that
/// refer to them. Animation update functions get all of it, as the original's could reach any
/// object.
#[derive(melee_derive::CloneFrom, Debug, Default, melee_derive::StateEq)]
pub struct Objects {
    pub fobjs: fobj::FObjs,
    pub aobjs: aobj::AObjs,
    pub jobjs: jobj::JObjs,
    pub robjs: robj::RObjs,
    pub rvalues: robj::Rvalues,
    pub dobjs: dobj::DObjs,
    pub mobjs: mobj::MObjs,
    pub tobjs: tobj::TObjs,
    pub pobjs: pobj::PObjs,
    pub wobjs: wobj::WObjs,
    pub cobjs: cobj::CObjs,
    pub lobjs: lobj::LObjs,
    pub fogs: fog::Fogs,
    pub shadows: shadow::Shadows,
    /// Sprites (`HSD_SObj`).
    pub sobjs: sobj::SObjs,
    /// HSD's ID table (`HSD_IDInsertToTable` with a null table): joints by the descriptor
    /// they were loaded from.
    pub ids: id::IdTable<DataRef, jobj::JObjId>,
    pub jobj: jobj::Globals,
    /// The particle system: particles and effect banks, generators, their app-SRTs, and the
    /// display pass's sorting state.
    pub particles: particle::Particles,
    pub generators: generator::Generators,
    pub app_srts: appsrt::AppSrts,
    pub psdisp: psdisp::Globals,
    /// The display pass's output for the frame (`display::Draw`s).
    pub display: display::Display,
    /// Bits the game has ORed into loaded MObjDescs' `rendermode` (a stage marks some of its
    /// materials, `grDatFiles_801C6228`): the loader reads the descriptor as the game left it.
    /// Refilled on a restore, so a transformation's marks after one don't allocate.
    #[clone_from(refill)]
    pub rendermode_patches: std::collections::HashMap<DataRef, u32>,
    /// The random number generator's state (`HSD_Rand`'s seed).
    pub rng: crate::rng::Rng,
    /// The main heap's allocators, modelled once a state brings them in.
    pub heap: heap::Heap,
    /// Reads of values the original never set that the port couldn't resolve exactly (see
    /// `docs/engine.md`). The oracle reports any.
    pub stale_reads: u32,
    /// What the last `HSD_AObjInterpretAnim` that ran left in its float register `f1`: its
    /// AObj's end frame when it doesn't loop and hasn't reached it, unknown otherwise. A
    /// register, not state: the fighter's animation step reads it where the original reads a
    /// frame no part gave (`ftAnim_8006E9B4`, docs/engine.md).
    pub aobj_f1: Option<f32>,
    /// Non-state invalidation epoch for [`jobj::anim`]'s unanimated-DObj skip cache.
    pub dobj_anim_epoch: AnimEpoch,
}

impl Objects {
    /// The objects that went with the scene's heap as `HSD_CreateMainHeap` makes it anew: the
    /// classes' objects, forgotten with their library (`hsdForgetClassLibrary`), and those of
    /// the pools HSD inits again with it (`HSD_ObjInit`: list nodes, animations and their
    /// channels, expressions, shadows). Nothing frees them; their memory is the new heap's. A
    /// slot keeps the address its object had, for the handles the scenes before kept
    /// ([`pool::Pool::retire`]). The lights' pool its caller empties.
    pub fn forget_heap(&mut self) {
        self.dobj_anim_epoch.bump();
        self.jobjs.retire();
        self.dobjs.pool.retire();
        self.mobjs.retire();
        self.tobjs.retire();
        self.pobjs.retire();
        self.cobjs.pool.retire();
        self.wobjs.retire();
        self.fogs.fogs.retire();
        self.fogs.adjs.retire();
        self.aobjs.pool.retire();
        self.fobjs.retire();
        self.robjs.pool.retire();
        self.rvalues.pool.retire();
        self.shadows.retire();
        self.generators.nodes.retire();
    }
}
