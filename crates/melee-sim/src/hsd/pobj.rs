//! Shapes, HAL's PObj (`sysdolphin/baselib/pobj.c`): a display object's geometry. The vertex
//! data and display lists stay in the archive; the state holds what play changes or refers
//! to: the joints a skinned or enveloped shape is bound to, and a morphing shape's blend.

use std::ops::{Index, IndexMut};

use melee_data::archive::{Archives, DataRef};

use super::Objects;
use super::aobj;
use super::fobj::Value;
use super::jobj::{self, JObjId};
use super::pool::{OptDataRef, Pool};
use crate::fpu::copy;
use crate::inline_vec::InlineVec;
use crate::state_eq::{Diff, StateEq, StateHasher, nest};

crate::hsd_id! {
    /// A PObj's slot.
    pub struct PObjId;
}

/// The shape type, in the flags' bits 12 and 13 (`pobj_type`).
pub const TYPE_MASK: u16 = 0x3000;
/// Bound rigidly to one joint (or none).
pub const SKIN: u16 = 0;
/// Morphing between shapes.
pub const SHAPEANIM: u16 = 1 << 12;
/// Weighted between joints.
pub const ENVELOPE: u16 = 2 << 12;

/// A morphing shape's blend interpolates between two neighbouring shapes
/// (`SHAPESET_AVERAGE`, which `drawShapeAnim` tests).
pub const SHAPESET_AVERAGE: u16 = 1 << 0;
/// A morphing shape's blend weights adds the shapes rather than interpolating two.
pub const SHAPESET_ADDITIVE: u16 = 1 << 1;

/// `GX_VA_NBT`.
const GX_VA_NBT: u32 = 25;
/// `GX_INDEX16`, `GX_F32` and the integer component types.
const GX_INDEX16: u32 = 3;
const GX_U8: u32 = 0;
const GX_S8: u32 = 1;
const GX_U16: u32 = 2;
const GX_S16: u32 = 3;
const GX_F32: u32 = 4;

/// A morphing shape's blended vertices and normals as `drawShapeAnim` leaves them in its
/// buffers (`vertex_buffer`, `normal_buffer`): its vertices' positions, and its normals (three
/// vectors each for a normal, binormal and tangent set, `GX_VA_NBT`). An averaging set
/// interpolates between the shape its blend falls in and the next; an additive one adds each
/// shape after the first by its weight. The float steps follow the machine code (ssbm-rs
/// transliterates `drawShapeAnim`): each component's difference, then a fused multiply-add.
// Ports `get_shape_nbt_xyz` (in `get`), dead in the original (ledger/dead.txt): no shape
// set on the disc has binormal-tangent normals.
#[doc(alias = "drawShapeAnim")]
#[doc(alias = "get_shape_vertex_xyz")]
#[doc(alias = "get_shape_normal_xyz")]
pub fn blend_shape(data: &Archives, set: &ShapeSet) -> (Vec<[f32; 3]>, Vec<[f32; 3]>) {
    let mut vertices = Vec::new();
    let mut normals = Vec::new();
    blend_shape_into(data, set, &mut vertices, &mut normals);
    (vertices, normals)
}

/// Like [`blend_shape`], reusing `vertices` and `normals` scratch buffers to avoid per-draw
/// allocations when writing blended shape buffers into the heap image or drawing morphing shapes.
pub fn blend_shape_into(
    data: &Archives,
    set: &ShapeSet,
    vertices: &mut Vec<[f32; 3]>,
    normals: &mut Vec<[f32; 3]>,
) {
    use crate::fpu::{mem, reg};
    use gekko_fp as fp;
    let nbt = set
        .normal_desc
        .get()
        .is_some_and(|d| data.u32(d) == GX_VA_NBT);
    let per = if nbt { 9 } else { 3 };
    vertices.clear();
    vertices.resize(set.nb_vertex_index.max(0) as usize, [0.0f32; 3]);
    let normals_n = if set.normal_desc.is_some() {
        set.nb_normal_index.max(0) as usize
    } else {
        0
    };
    normals.clear();
    normals.resize(normals_n * per / 3, [0.0f32; 3]);
    let last = i32::from(set.nb_shape) - 1;
    // `get_shape_vertex_xyz`, `get_shape_normal_xyz` and `get_shape_nbt_xyz`: shape `shape`'s
    // `n` components of entry `i`, decoded as single floats in registers.
    let get = |desc: DataRef, list: DataRef, shape: i32, i: i32, n: usize| -> [f64; 9] {
        let index = data
            .ptr(list.at(4 * shape as u32))
            .expect("a shape's index array");
        let idx = if data.u32(desc.at(4)) == GX_INDEX16 {
            (u32::from(data.u8(index.at(2 * i as u32))) << 8)
                + u32::from(data.u8(index.at(2 * i as u32 + 1)))
        } else {
            u32::from(data.u8(index.at(i as u32)))
        };
        let base = data
            .ptr(desc.at(0x14))
            .expect("a shape's vertex array")
            .at(idx * u32::from(data.u16(desc.at(0x12))));
        let mut out = [0.0; 9];
        let ty = data.u32(desc.at(0xC));
        let scale = fp::frsp(f64::from(1i32 << data.u8(desc.at(0x10))));
        for (k, o) in out.iter_mut().take(n).enumerate() {
            let k = k as u32;
            *o = match ty {
                GX_F32 => fp::lfs(data.u32(base.at(4 * k))),
                GX_U8 => fp::fdivs(fp::frsp(f64::from(data.u8(base.at(k)))), scale),
                GX_S8 => fp::fdivs(fp::frsp(f64::from(data.u8(base.at(k)) as i8)), scale),
                GX_U16 => fp::fdivs(fp::frsp(f64::from(data.u16(base.at(2 * k)))), scale),
                GX_S16 => fp::fdivs(fp::frsp(f64::from(data.u16(base.at(2 * k)) as i16)), scale),
                t => panic!("a shape's components of type {t} (HSD_Panic: unexpected type)"),
            };
        }
        out
    };
    let flat = |v: &[[f32; 3]], at: usize, k: usize| -> f64 { reg(v[at + k / 3][k % 3]) };
    let store = |v: &mut Vec<[f32; 3]>, at: usize, k: usize, x: f64| {
        v[at + k / 3][k % 3] = mem(x);
    };
    if set.flags & SHAPESET_AVERAGE != 0 {
        assert!(
            set.flags & SHAPESET_ADDITIVE == 0,
            "an averaging shape set whose blend is additive"
        );
        let bl = reg(set.blend[0]);
        let shape = fp::fctiwz(bl).max(0).min(last);
        let d = fp::fsubs(bl, f64::from(shape));
        // `pobj_min(MAX(0.0, d), 1.0f)`, the maximum taken again when it's below 1.
        let up = if 0.0 > d { 0.0 } else { d };
        let blend = fp::frsp(if up < 1.0 { up } else { 1.0 });
        let next = (shape + 1).min(last);
        let mix =
            |out: &mut Vec<[f32; 3]>, desc: DataRef, list: DataRef, count: usize, n: usize| {
                for i in 0..count {
                    let s0 = get(desc, list, shape, i as i32, n);
                    let s1 = get(desc, list, next, i as i32, n);
                    for k in 0..n {
                        let v = fp::fmadds(blend, fp::fsubs(s1[k], s0[k]), s0[k]);
                        store(out, i * n / 3, k, v);
                    }
                }
            };
        if let (Some(desc), Some(list)) = (set.vertex_desc.get(), set.vertex_idx_list.get()) {
            mix(vertices, desc, list, set.nb_vertex_index.max(0) as usize, 3);
        }
        if let (Some(desc), Some(list)) = (set.normal_desc.get(), set.normal_idx_list.get()) {
            mix(normals, desc, list, normals_n, per);
        }
    } else {
        assert!(
            set.flags & SHAPESET_ADDITIVE != 0 && set.blend.len() == usize::from(set.nb_shape),
            "an additive blend without its weights"
        );
        let add =
            |out: &mut Vec<[f32; 3]>, desc: DataRef, list: DataRef, count: usize, n: usize| {
                for i in 0..count {
                    let at = i * n / 3;
                    let s = get(desc, list, 0, i as i32, n);
                    for (k, &x) in s.iter().enumerate().take(n) {
                        store(out, at, k, x);
                    }
                    for j in 0..i32::from(set.nb_shape) {
                        let w = reg(set.blend[j as usize]);
                        let b = fp::frsp(if 0.0 > w { 0.0 } else { w });
                        let s = get(desc, list, j + 1, i as i32, n);
                        for (k, &x) in s.iter().enumerate().take(n) {
                            let v = fp::fmadds(x, b, flat(out, at, k));
                            store(out, at, k, v);
                        }
                    }
                }
            };
        if let (Some(desc), Some(list)) = (set.vertex_desc.get(), set.vertex_idx_list.get()) {
            add(vertices, desc, list, set.nb_vertex_index.max(0) as usize, 3);
        }
        if let (Some(desc), Some(list)) = (set.normal_desc.get(), set.normal_idx_list.get()) {
            add(normals, desc, list, normals_n, per);
        }
    }
}

/// One joint's weight in an envelope (`HSD_Envelope`).
#[derive(Clone, Copy, Debug, Default, PartialEq, melee_derive::StateEq)]
pub struct Envelope {
    pub jobj: Option<JObjId>,
    pub weight: f32,
    /// Where the original's allocators put it, and the list node holding its chain
    /// (`docs/engine.md`).
    pub addr: u32,
    pub node: u32,
}

/// A shape's envelopes, one per matrix the display lists index: each a weighted list of joints
/// (`HSD_SList`s of `HSD_Envelope` chains in the original). Every envelope's joints are held
/// in one list, so a snapshot copies a shape's envelopes in one allocation rather than one for
/// each matrix and one for the list of them (`docs/performance.md`, "Flat materials and
/// shapes"). It reads as a list of slices, and compares and hashes as the `Vec<Vec<Envelope>>`
/// it stands for.
#[derive(melee_derive::CloneFrom, Default, PartialEq)]
pub struct EnvelopeList {
    /// Every envelope's joints, in order. Copy-on-write shared so steady shapes incur zero
    /// allocations on `clone()` and O(1) pointer-eq checks on `clone_from()`.
    joints: crate::state_eq::Shared<Vec<Envelope>>,
    /// Where each envelope's joints end in `joints`.
    ends: InlineVec<u16, ENVELOPES_INLINE>,
}

/// How many envelopes a shape's list holds inline: the GX position matrices a shape's display
/// lists can index (the most a benchmark match's shapes have).
pub const ENVELOPES_INLINE: usize = 10;

impl EnvelopeList {
    /// How many envelopes.
    pub fn len(&self) -> usize {
        self.ends.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }

    /// Envelope `i`'s joints.
    pub fn get(&self, i: usize) -> Option<&[Envelope]> {
        let end = usize::from(*self.ends.get(i)?);
        Some(&self.joints[self.start(i)..end])
    }

    pub fn first(&self) -> Option<&[Envelope]> {
        self.get(0)
    }

    fn start(&self, i: usize) -> usize {
        if i == 0 {
            0
        } else {
            usize::from(self.ends[i - 1])
        }
    }

    /// The envelopes in order, each its joints.
    pub fn iter(&self) -> Sets<'_> {
        Sets {
            list: self,
            at: 0,
            end: self.len(),
        }
    }

    /// Every envelope's joints, one after another.
    #[inline]
    pub fn joints(&self) -> &[Envelope] {
        &self.joints
    }

    /// The ending offset of each envelope inside [`EnvelopeList::joints`].
    #[inline]
    pub fn ends_slice(&self) -> &[u16] {
        &self.ends
    }

    pub fn joints_mut(&mut self) -> &mut [Envelope] {
        &mut self.joints
    }

    /// Whether this envelope list owns its joint buffer exclusively (safe to clear and recycle
    /// into `spare_lists` without detaching a snapshot's shared buffer).
    fn is_unique(&self) -> bool {
        self.joints.is_unique()
    }

    /// Empties the list, keeping its storage.
    pub fn clear(&mut self) {
        self.joints.clear();
        self.ends.clear();
    }

    /// Room for `n` joints in all without growing.
    pub fn reserve(&mut self, n: usize) {
        let need = n.saturating_sub(self.joints.len());
        self.joints.reserve(need);
    }

    /// The storage's room for joints.
    pub fn capacity(&self) -> usize {
        self.joints.capacity()
    }

    /// Starts another envelope, empty until [`EnvelopeList::push`] gives it joints.
    pub fn push_envelope(&mut self) {
        let end = self.joints.len() as u16;
        self.ends.push(end);
    }

    /// Adds a joint to the last envelope.
    pub fn push(&mut self, e: Envelope) {
        let last = self
            .ends
            .len()
            .checked_sub(1)
            .expect("a joint before any envelope");
        self.joints.push(e);
        self.ends[last] = u16::try_from(self.joints.len())
            .expect("a shape with more than 65,535 envelope joints");
    }
}

impl Index<usize> for EnvelopeList {
    type Output = [Envelope];
    #[inline]
    fn index(&self, i: usize) -> &[Envelope] {
        let end = usize::from(self.ends[i]);
        &self.joints[self.start(i)..end]
    }
}

impl IndexMut<usize> for EnvelopeList {
    #[inline]
    fn index_mut(&mut self, i: usize) -> &mut [Envelope] {
        let (start, end) = (self.start(i), usize::from(self.ends[i]));
        &mut self.joints[start..end]
    }
}

/// [`EnvelopeList::iter`]: each envelope's joints.
#[derive(Clone)]
pub struct Sets<'a> {
    list: &'a EnvelopeList,
    at: usize,
    end: usize,
}

impl<'a> Iterator for Sets<'a> {
    type Item = &'a [Envelope];
    #[inline]
    fn next(&mut self) -> Option<&'a [Envelope]> {
        if self.at == self.end {
            return None;
        }
        self.at += 1;
        Some(&self.list[self.at - 1])
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.end - self.at, Some(self.end - self.at))
    }
}

impl DoubleEndedIterator for Sets<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.at == self.end {
            return None;
        }
        self.end -= 1;
        Some(&self.list[self.end])
    }
}

impl ExactSizeIterator for Sets<'_> {}

impl<'a> IntoIterator for &'a EnvelopeList {
    type Item = &'a [Envelope];
    type IntoIter = Sets<'a>;
    fn into_iter(self) -> Sets<'a> {
        self.iter()
    }
}

impl FromIterator<Vec<Envelope>> for EnvelopeList {
    fn from_iter<I: IntoIterator<Item = Vec<Envelope>>>(iter: I) -> Self {
        let mut list = EnvelopeList::default();
        for set in iter {
            list.push_envelope();
            for e in set {
                list.push(e);
            }
        }
        list
    }
}

/// As the list of lists: one per envelope.
impl std::fmt::Debug for EnvelopeList {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

/// As `Vec<Vec<Envelope>>`'s: the number of envelopes, then each one's length and joints.
impl StateEq for EnvelopeList {
    fn state_diff(&self, other: &Self) -> Option<Diff> {
        for (i, (a, b)) in self.iter().zip(other).enumerate() {
            if let Some(d) = a.state_diff(b) {
                return Some(d.index(i));
            }
        }
        (self.len() != other.len())
            .then(|| Diff::new(format!("length {} != {}", self.len(), other.len())))
    }

    fn state_diffs(&self, other: &Self, out: &mut Vec<Diff>) {
        for (i, (a, b)) in self.iter().zip(other).enumerate() {
            let n = out.len();
            a.state_diffs(b, out);
            nest(out, n, &format!("[{i}]"));
        }
        if self.len() != other.len() {
            out.push(Diff::new(format!(
                "length {} != {}",
                self.len(),
                other.len()
            )));
        }
    }

    fn state_hash(&self, h: &mut StateHasher) {
        h.word(self.len() as u64);
        for set in self {
            set.state_hash(h);
        }
    }
}

/// `HSD_ShapeSet`: the shapes a morphing shape blends, in the archive, and its blend state.
#[derive(melee_derive::CloneFrom, Debug, Default, PartialEq, melee_derive::StateEq)]
pub struct ShapeSet {
    pub flags: u16,
    pub nb_shape: u16,
    pub nb_vertex_index: i32,
    pub vertex_desc: OptDataRef,
    pub vertex_idx_list: OptDataRef,
    pub nb_normal_index: i32,
    pub normal_desc: OptDataRef,
    pub normal_idx_list: OptDataRef,
    /// The blend: one weight per shape when additive, else one position between shapes.
    pub blend: Vec<f32>,
    pub aobj: Option<super::aobj::AObjId>,
    /// Where the original's allocators put it and its weights (`docs/engine.md`).
    pub addr: u32,
    pub blend_addr: u32,
}

/// Opaque handle into [`PObjs`]'s out-of-line morph [`ShapeSet`] table (4 bytes instead of
/// inflating every [`PObj`] with the rare ~112-byte [`ShapeSet`] payload).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShapeSetSlot(u32);

#[derive(melee_derive::CloneFrom, Debug, Default)]
struct ShapeSetEntry {
    set: ShapeSet,
    next_free: u32,
}

const NO_FREE_SHAPESET: u32 = u32::MAX;
const SHAPE_BLEND_SPARES: usize = 32;

/// What a shape is bound to, the original's union `u`, by its type.
#[derive(melee_derive::CloneFrom, Debug, PartialEq)]
pub enum Binding {
    Skin(Option<JObjId>),
    ShapeSet(ShapeSetSlot),
    /// The envelopes, one per matrix the display lists index: each a weighted list of joints
    /// (`HSD_SList`s of `HSD_Envelope` chains in the original).
    Envelopes(EnvelopeList),
}

/// `HSD_PObj`.
#[derive(melee_derive::CloneFrom, Debug, PartialEq)]
pub struct PObj {
    pub next: Option<PObjId>,
    pub verts: OptDataRef,
    pub flags: u16,
    pub n_display: u16,
    pub display: OptDataRef,
    pub u: Binding,
    /// Its class: HAL's, or the fighters' `ftPObj`.
    pub class: super::heap::Class,
}

impl PObj {
    pub fn ty(&self) -> u16 {
        self.flags & TYPE_MASK
    }
}

/// Reusable scratch storage for `display::shape_anim_buffers` when the heap image is active.
#[derive(Clone, Debug, Default)]
pub(crate) struct ShapeScratch {
    pub vertices: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub bytes: Vec<u8>,
}

/// The PObj pool.
#[derive(Debug)]
pub struct PObjs {
    pub pool: Pool<PObj>,
    /// Out-of-line morph [`ShapeSet`] entries referenced by [`Binding::ShapeSet`].
    shape_sets: Vec<ShapeSetEntry>,
    /// Head of the intrusive free list inside `shape_sets` ([`NO_FREE_SHAPESET`] when empty).
    shape_sets_free_head: u32,
    /// Recycled `ShapeSet::blend` buffers harvested on rollback truncation so replaying a morph
    /// shape allocation does not allocate again.
    spare_shape_blends: Vec<Vec<f32>>,
    /// The class new shapes load as (`HSD_PObjSetDefaultClass`).
    pub default_class: PObjClass,
    /// Display lists `lbRefract_PObjLoad` has rewritten in the loaded data: each vertex's
    /// position-matrix index copied over its last texture-matrix index. By display list: the
    /// list's byte length, vertex stride, and the two indexes' offsets in a vertex, for the
    /// display pass to apply.
    pub refract_patches: std::collections::HashMap<DataRef, (u32, u8, u8, u8)>,
    /// Process-monotonic revision token bumped whenever [`Self::refract_patches`] gains or updates
    /// a patch, so renderers detect updates even across rollback forks with equal patch counts.
    pub refract_rev: u64,
    /// Envelope lists freed shapes leave, emptied, for later shapes' to reuse: no state, so a
    /// restore keeps the target's and a snapshot starts without.
    pub spare_lists: Vec<EnvelopeList>,
    /// Scratch buffers reused by `display::shape_anim_buffers` so morphing draws do not allocate
    /// temporary vertex, normal, and serialization vectors every frame.
    pub(crate) shape_scratch: Option<Box<ShapeScratch>>,
    /// `vertex_buffer` and `normal_buffer`: the blocks of the scene's heap the first shape
    /// animation drawn in a scene takes for its blended vertices and normals (2,000 of each,
    /// `drawShapeAnim`), 0 until then; the heap's amnesia forgets them (`PObjAmnesia`).
    pub vertex_buffer: u32,
    pub normal_buffer: u32,
}

impl Default for PObjs {
    fn default() -> Self {
        Self {
            pool: Pool::default(),
            shape_sets: Vec::new(),
            shape_sets_free_head: NO_FREE_SHAPESET,
            spare_shape_blends: Vec::new(),
            default_class: PObjClass::default(),
            refract_patches: std::collections::HashMap::new(),
            refract_rev: 0,
            spare_lists: Vec::new(),
            shape_scratch: None,
            vertex_buffer: 0,
            normal_buffer: 0,
        }
    }
}

static NEXT_REFRACT_REV: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

impl Clone for PObjs {
    fn clone(&self) -> Self {
        Self {
            pool: self.pool.clone(),
            shape_sets: self.shape_sets.clone(),
            shape_sets_free_head: self.shape_sets_free_head,
            spare_shape_blends: Vec::new(),
            default_class: self.default_class,
            refract_patches: self.refract_patches.clone(),
            refract_rev: self.refract_rev,
            spare_lists: Vec::new(),
            shape_scratch: None,
            vertex_buffer: self.vertex_buffer,
            normal_buffer: self.normal_buffer,
        }
    }

    fn clone_from(&mut self, source: &Self) {
        // Harvest uniquely-owned `EnvelopeList` buffers from slots leaving `Binding::Envelopes`
        // only when `spare_lists` already has reserved capacity, so `clone_from` never allocates.
        let theirs = source.pool.stored();
        let ours = self.pool.stored_mut();
        for (i, p) in ours.iter_mut().enumerate() {
            if self.spare_lists.len() >= self.spare_lists.capacity() {
                break;
            }
            if matches!(p.u, Binding::Envelopes(_))
                && !theirs
                    .get(i)
                    .is_some_and(|t| matches!(t.u, Binding::Envelopes(_)))
                && let Binding::Envelopes(mut list) =
                    std::mem::replace(&mut p.u, Binding::Skin(None))
                && list.is_unique()
            {
                list.clear();
                self.spare_lists.push(list);
            }
        }
        self.pool.clone_from(&source.pool);
        let src_sets = source.shape_sets.len();
        if self.shape_sets.len() > src_sets {
            for mut dropped in self.shape_sets.drain(src_sets..) {
                if dropped.set.blend.capacity() > 0
                    && self.spare_shape_blends.len() < self.spare_shape_blends.capacity()
                {
                    dropped.set.blend.clear();
                    self.spare_shape_blends.push(dropped.set.blend);
                }
            }
        }
        // Append empty-blend placeholders before capacity matching so newly grown slots
        // participate in global buffer matching alongside the existing prefix and spares.
        for src in &source.shape_sets[self.shape_sets.len()..src_sets] {
            let set = ShapeSet {
                flags: src.set.flags,
                nb_shape: src.set.nb_shape,
                nb_vertex_index: src.set.nb_vertex_index,
                vertex_desc: src.set.vertex_desc,
                vertex_idx_list: src.set.vertex_idx_list,
                nb_normal_index: src.set.nb_normal_index,
                normal_desc: src.set.normal_desc,
                normal_idx_list: src.set.normal_idx_list,
                blend: Vec::new(),
                aobj: src.set.aobj,
                addr: src.set.addr,
                blend_addr: src.set.blend_addr,
            };
            self.shape_sets.push(ShapeSetEntry {
                set,
                next_free: src.next_free,
            });
        }
        super::pool::match_slot_capacities(
            &mut self.shape_sets,
            &source.shape_sets,
            &mut self.spare_shape_blends,
            |entry| &mut entry.set.blend,
            |entry| entry.set.blend.len(),
        );
        for i in 0..src_sets {
            self.shape_sets[i].clone_from(&source.shape_sets[i]);
        }
        self.shape_sets_free_head = source.shape_sets_free_head;
        self.default_class = source.default_class;
        if self.refract_rev != source.refract_rev
            || self.refract_patches.len() != source.refract_patches.len()
            || (self.refract_rev == 0 && self.refract_patches != source.refract_patches)
        {
            self.refract_patches.clear();
            self.refract_patches
                .extend(source.refract_patches.iter().map(|(&k, &v)| (k, v)));
        }
        self.refract_rev = source.refract_rev;
        self.vertex_buffer = source.vertex_buffer;
        self.normal_buffer = source.normal_buffer;
    }
}

/// How many spare envelope lists a [`PObjs`] keeps at most.
const SPARES: usize = 256;

impl PObjs {
    /// Allocates a [`PObj`] slot at `addr`, reclaiming any out-of-line [`ShapeSet`] owned by an
    /// overwritten freed slot.
    pub fn alloc_at(&mut self, addr: u32, value: PObj) -> PObjId {
        let (slot, replaced) = self.pool.alloc_at_replacing(addr, value);
        if let Some(old) = replaced
            && let Binding::ShapeSet(s) = old.u
        {
            self.reclaim_shape_set(s);
        }
        PObjId::new(slot)
    }

    /// Retires the pool and harvests out-of-line [`ShapeSet`] blend buffers before clearing.
    pub fn retire(&mut self) {
        self.pool.retire();
        for mut entry in self.shape_sets.drain(..) {
            if entry.set.blend.capacity() > 0 && self.spare_shape_blends.len() < SHAPE_BLEND_SPARES
            {
                if self.spare_shape_blends.capacity() == 0 {
                    self.spare_shape_blends.reserve_exact(SHAPE_BLEND_SPARES);
                }
                entry.set.blend.clear();
                self.spare_shape_blends.push(entry.set.blend);
            }
        }
        self.shape_sets_free_head = NO_FREE_SHAPESET;
    }

    /// Takes a cleared blend buffer holding at least `needed` weights, preferring the head
    /// reclaimed side-table slot (when its capacity fits) or the smallest fitting spare buffer.
    fn take_shape_blend(&mut self, needed: usize) -> Vec<f32> {
        if self.shape_sets_free_head != NO_FREE_SHAPESET {
            let idx = self.shape_sets_free_head as usize;
            if self.shape_sets[idx].set.blend.capacity() >= needed {
                let mut v = std::mem::take(&mut self.shape_sets[idx].set.blend);
                v.clear();
                return v;
            }
        }
        super::pool::take_spare_vec(&mut self.spare_shape_blends, needed)
    }

    /// Inserts a [`ShapeSet`] into the out-of-line table, reusing a freed slot and returning any
    /// leftover reclaimed blend buffer to the spare pool instead of dropping it.
    pub fn insert_shape_set(&mut self, set: ShapeSet) -> ShapeSetSlot {
        if self.shape_sets_free_head != NO_FREE_SHAPESET {
            let idx = self.shape_sets_free_head as usize;
            let next = self.shape_sets[idx].next_free;
            self.shape_sets_free_head = next;
            let mut old_blend = std::mem::take(&mut self.shape_sets[idx].set.blend);
            if old_blend.capacity() > 0 && self.spare_shape_blends.len() < SHAPE_BLEND_SPARES {
                if self.spare_shape_blends.capacity() == 0 {
                    self.spare_shape_blends.reserve_exact(SHAPE_BLEND_SPARES);
                }
                old_blend.clear();
                self.spare_shape_blends.push(old_blend);
            }
            self.shape_sets[idx] = ShapeSetEntry {
                set,
                next_free: NO_FREE_SHAPESET,
            };
            ShapeSetSlot(idx as u32)
        } else {
            if self.spare_shape_blends.capacity() == 0 {
                self.spare_shape_blends.reserve_exact(SHAPE_BLEND_SPARES);
            }
            let idx = self.shape_sets.len();
            self.shape_sets.push(ShapeSetEntry {
                set,
                next_free: NO_FREE_SHAPESET,
            });
            ShapeSetSlot(idx as u32)
        }
    }

    fn reclaim_shape_set(&mut self, slot: ShapeSetSlot) {
        let idx = slot.0 as usize;
        self.shape_sets[idx].set.blend.clear();
        self.shape_sets[idx].next_free = self.shape_sets_free_head;
        self.shape_sets_free_head = slot.0;
    }

    /// Shared view of an out-of-line [`ShapeSet`].
    #[inline]
    pub fn shape_set_of(&self, slot: ShapeSetSlot) -> &ShapeSet {
        &self.shape_sets[slot.0 as usize].set
    }

    /// Mutable view of an out-of-line [`ShapeSet`].
    #[inline]
    pub fn shape_set_of_mut(&mut self, slot: ShapeSetSlot) -> &mut ShapeSet {
        &mut self.shape_sets[slot.0 as usize].set
    }

    /// Shared view of `p`'s [`ShapeSet`], if `p` is bound to one.
    #[inline]
    pub fn shape_set_ref(&self, p: PObjId) -> Option<&ShapeSet> {
        match self[p].u {
            Binding::ShapeSet(slot) => Some(self.shape_set_of(slot)),
            _ => None,
        }
    }

    /// An emptied envelope list for `n` joints in all: the smallest spare that holds them,
    /// else the largest (grown), else a new one.
    fn take_list(&mut self, n: usize) -> EnvelopeList {
        if self.spare_lists.capacity() == 0 {
            self.spare_lists.reserve_exact(SPARES);
        }
        let spares = &self.spare_lists;
        let fits = (0..spares.len())
            .filter(|&i| spares[i].capacity() >= n)
            .min_by_key(|&i| spares[i].capacity());
        let best = fits.or_else(|| (0..spares.len()).max_by_key(|&i| spares[i].capacity()));
        let mut list = match best {
            Some(i) => self.spare_lists.swap_remove(i),
            None => EnvelopeList::default(),
        };
        list.reserve(n);
        list
    }

    /// Keeps a freed shape's uniquely-owned envelope list for reuse, up to [`SPARES`].
    fn give_back(&mut self, mut list: EnvelopeList) {
        if list.is_unique() && self.spare_lists.len() < SPARES {
            list.clear();
            if self.spare_lists.capacity() == 0 {
                self.spare_lists.reserve_exact(SPARES);
            }
            self.spare_lists.push(list);
        }
    }
}

fn binding_variant_name(b: &Binding) -> &'static str {
    match b {
        Binding::Skin(_) => "Skin",
        Binding::ShapeSet(_) => "ShapeSet",
        Binding::Envelopes(_) => "Envelopes",
    }
}

fn diff_binding(a: &Binding, a_pobjs: &PObjs, b: &Binding, b_pobjs: &PObjs) -> Option<Diff> {
    match (a, b) {
        (Binding::Skin(x), Binding::Skin(y)) => {
            x.state_diff(y).map(|d| d.field("0").variant("Skin"))
        }
        (Binding::ShapeSet(x), Binding::ShapeSet(y)) => a_pobjs
            .shape_set_of(*x)
            .state_diff(b_pobjs.shape_set_of(*y))
            .map(|d| d.field("0").variant("ShapeSet")),
        (Binding::Envelopes(x), Binding::Envelopes(y)) => {
            x.state_diff(y).map(|d| d.field("0").variant("Envelopes"))
        }
        _ => Some(Diff::new(format!(
            "variant {} != {}",
            binding_variant_name(a),
            binding_variant_name(b)
        ))),
    }
}

fn diffs_binding(a: &Binding, a_pobjs: &PObjs, b: &Binding, b_pobjs: &PObjs, out: &mut Vec<Diff>) {
    match (a, b) {
        (Binding::Skin(x), Binding::Skin(y)) => {
            let start = out.len();
            x.state_diffs(y, out);
            for d in &mut out[start..] {
                let moved = std::mem::replace(d, Diff::new(String::new()));
                *d = moved.field("0").variant("Skin");
            }
        }
        (Binding::ShapeSet(x), Binding::ShapeSet(y)) => {
            let start = out.len();
            a_pobjs
                .shape_set_of(*x)
                .state_diffs(b_pobjs.shape_set_of(*y), out);
            for d in &mut out[start..] {
                let moved = std::mem::replace(d, Diff::new(String::new()));
                *d = moved.field("0").variant("ShapeSet");
            }
        }
        (Binding::Envelopes(x), Binding::Envelopes(y)) => {
            let start = out.len();
            x.state_diffs(y, out);
            for d in &mut out[start..] {
                let moved = std::mem::replace(d, Diff::new(String::new()));
                *d = moved.field("0").variant("Envelopes");
            }
        }
        _ => out.extend(diff_binding(a, a_pobjs, b, b_pobjs)),
    }
}

fn hash_binding(b: &Binding, pobjs: &PObjs, h: &mut StateHasher) {
    match b {
        Binding::Skin(x) => {
            h.word(0);
            x.state_hash(h);
        }
        Binding::ShapeSet(slot) => {
            h.word(1);
            pobjs.shape_set_of(*slot).state_hash(h);
        }
        Binding::Envelopes(x) => {
            h.word(2);
            x.state_hash(h);
        }
    }
}

fn diff_pobj(a: &PObj, a_pobjs: &PObjs, b: &PObj, b_pobjs: &PObjs) -> Option<Diff> {
    if let Some(d) = a.next.state_diff(&b.next) {
        return Some(d.field("next"));
    }
    if let Some(d) = a.verts.state_diff(&b.verts) {
        return Some(d.field("verts"));
    }
    if let Some(d) = a.flags.state_diff(&b.flags) {
        return Some(d.field("flags"));
    }
    if let Some(d) = a.n_display.state_diff(&b.n_display) {
        return Some(d.field("n_display"));
    }
    if let Some(d) = a.display.state_diff(&b.display) {
        return Some(d.field("display"));
    }
    if let Some(d) = diff_binding(&a.u, a_pobjs, &b.u, b_pobjs) {
        return Some(d.field("u"));
    }
    if let Some(d) = a.class.state_diff(&b.class) {
        return Some(d.field("class"));
    }
    None
}

fn diffs_pobj(a: &PObj, a_pobjs: &PObjs, b: &PObj, b_pobjs: &PObjs, out: &mut Vec<Diff>) {
    let push_field = |out: &mut Vec<Diff>, start: usize, name: &str| {
        for d in &mut out[start..] {
            let moved = std::mem::replace(d, Diff::new(String::new()));
            *d = moved.field(name);
        }
    };
    let s = out.len();
    a.next.state_diffs(&b.next, out);
    push_field(out, s, "next");
    let s = out.len();
    a.verts.state_diffs(&b.verts, out);
    push_field(out, s, "verts");
    let s = out.len();
    a.flags.state_diffs(&b.flags, out);
    push_field(out, s, "flags");
    let s = out.len();
    a.n_display.state_diffs(&b.n_display, out);
    push_field(out, s, "n_display");
    let s = out.len();
    a.display.state_diffs(&b.display, out);
    push_field(out, s, "display");
    let s = out.len();
    diffs_binding(&a.u, a_pobjs, &b.u, b_pobjs, out);
    push_field(out, s, "u");
    let s = out.len();
    a.class.state_diffs(&b.class, out);
    push_field(out, s, "class");
}

fn hash_pobj(p: &PObj, pobjs: &PObjs, h: &mut StateHasher) {
    p.next.state_hash(h);
    p.verts.state_hash(h);
    p.flags.state_hash(h);
    p.n_display.state_hash(h);
    p.display.state_hash(h);
    hash_binding(&p.u, pobjs, h);
    p.class.state_hash(h);
}

impl StateEq for PObjs {
    fn state_diff(&self, other: &Self) -> Option<Diff> {
        if let Some(d) = self
            .pool
            .state_diff_with(&other.pool, |a, b| diff_pobj(a, self, b, other))
        {
            return Some(d.field("pool"));
        }
        if let Some(d) = self.default_class.state_diff(&other.default_class) {
            return Some(d.field("default_class"));
        }
        if let Some(d) = self.refract_patches.state_diff(&other.refract_patches) {
            return Some(d.field("refract_patches"));
        }
        if let Some(d) = self.vertex_buffer.state_diff(&other.vertex_buffer) {
            return Some(d.field("vertex_buffer"));
        }
        if let Some(d) = self.normal_buffer.state_diff(&other.normal_buffer) {
            return Some(d.field("normal_buffer"));
        }
        None
    }

    fn state_diffs(&self, other: &Self, out: &mut Vec<Diff>) {
        let push_field = |out: &mut Vec<Diff>, start: usize, name: &str| {
            for d in &mut out[start..] {
                let moved = std::mem::replace(d, Diff::new(String::new()));
                *d = moved.field(name);
            }
        };
        let s = out.len();
        self.pool.state_diffs_with(&other.pool, out, |a, b, out| {
            diffs_pobj(a, self, b, other, out)
        });
        push_field(out, s, "pool");
        let s = out.len();
        self.default_class.state_diffs(&other.default_class, out);
        push_field(out, s, "default_class");
        let s = out.len();
        self.refract_patches
            .state_diffs(&other.refract_patches, out);
        push_field(out, s, "refract_patches");
        let s = out.len();
        self.vertex_buffer.state_diffs(&other.vertex_buffer, out);
        push_field(out, s, "vertex_buffer");
        let s = out.len();
        self.normal_buffer.state_diffs(&other.normal_buffer, out);
        push_field(out, s, "normal_buffer");
    }

    fn state_hash(&self, h: &mut StateHasher) {
        self.pool.state_hash_with(h, |p, h| hash_pobj(p, self, h));
        self.default_class.state_hash(h);
        self.refract_patches.state_hash(h);
        self.vertex_buffer.state_hash(h);
        self.normal_buffer.state_hash(h);
    }
}

/// A PObj class: HAL's, or one the game derives from it whose loader differs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, melee_derive::StateEq)]
pub enum PObjClass {
    #[default]
    Hsd,
    /// Fighters' `ftPObj` (`ftParts_PObjInfoInit`), loaded by `lbRefract_PObjLoad`.
    Fighter,
}

/// Sets the class new shapes load as, `HSD_PObjSetDefaultClass` (`None`, HAL's).
#[doc(alias = "HSD_PObjSetDefaultClass")]
pub fn set_default_class(pobjs: &mut PObjs, class: PObjClass) {
    pobjs.default_class = class;
}

impl Index<PObjId> for PObjs {
    type Output = PObj;
    #[inline]
    fn index(&self, p: PObjId) -> &PObj {
        &self.pool[p.raw()]
    }
}

impl IndexMut<PObjId> for PObjs {
    #[inline]
    fn index_mut(&mut self, p: PObjId) -> &mut PObj {
        &mut self.pool[p.raw()]
    }
}

/// The shape-animation flag of `HSD_*ByFlags` (`POBJ_ANIM`).
pub const POBJ_ANIM: u32 = 1 << 3;
/// The first blend-weight channel (`HSD_A_S_W0`).
const A_W0: u8 = 2;

/// `HSD_PObjGetFlags`.
#[doc(alias = "HSD_PObjGetFlags")]
pub fn get_flags(pobjs: &PObjs, p: Option<PObjId>) -> u32 {
    p.map_or(0, |p| u32::from(pobjs[p].flags))
}

/// A shape list from its descriptors, `HSD_PObjLoadDesc` (and `PObjLoad`).
#[doc(alias = "HSD_PObjLoadDesc")]
#[doc(alias = "PObjLoad")]
pub fn load_desc(pobjs: &mut PObjs, data: &Archives, desc: Option<DataRef>) -> Option<PObjId> {
    let desc = desc?;
    assert!(
        data.ptr(desc).is_none(),
        "PObjDesc {desc:?} names a class, which isn't supported"
    );
    let class = match pobjs.default_class {
        PObjClass::Hsd => super::heap::Class::PObj,
        PObjClass::Fighter => super::heap::Class::FtPObj,
    };
    let blank = || PObj {
        next: None,
        verts: OptDataRef::NONE,
        flags: 0,
        n_display: 0,
        display: OptDataRef::NONE,
        u: Binding::Skin(None),
        class,
    };
    let addr = super::heap::class_alloc(class);
    let p = pobjs.alloc_at(addr, blank());
    let next = load_desc(pobjs, data, data.ptr(desc.at(4)));
    let flags = data.u16(desc.at(0xC));
    let at = desc.at(0x14);
    let u = match flags & TYPE_MASK {
        SHAPEANIM => {
            let set = load_shape_set(pobjs, data, data.ptr(at).expect("shape set"));
            Binding::ShapeSet(pobjs.insert_shape_set(set))
        }
        ENVELOPE => Binding::Envelopes(load_envelopes(pobjs, data, data.ptr(at))),
        SKIN => Binding::Skin(None),
        _ => panic!("pobj: unexected type."),
    };
    pobjs[p] = PObj {
        next,
        verts: data.ptr(desc.at(8)).into(),
        flags,
        n_display: data.u16(desc.at(0xE)),
        display: data.ptr(desc.at(0x10)).into(),
        u,
        class,
    };
    if pobjs.default_class == PObjClass::Fighter
        && let Some(patch) = refract_load(&pobjs[p], data)
    {
        let display = pobjs[p]
            .display
            .get()
            .expect("a shape without a display list");
        let len = u32::from(pobjs[p].n_display) << 5;
        let entry = (len, patch.0, patch.1, patch.2);
        if pobjs.refract_patches.insert(display, entry) != Some(entry) {
            pobjs.refract_rev = NEXT_REFRACT_REV.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        if super::heap::image_on() {
            let list = refract_list(data, display, pobjs[p].n_display, patch);
            super::heap::with(|h| h.image.file_bytes(display, &list));
        }
    }
    Some(p)
}

/// The display list `lbRefract_PObjLoad` leaves in the loaded file, for the heap's image where
/// the scene loaded the file into its heap (a debug VS match's fighters): each vertex's last
/// texture-matrix index a copy of its position-matrix index, through every primitive until
/// the list's end or a command without one (`(cmd & 0xF8) == 0`).
fn refract_list(data: &Archives, display: DataRef, n_display: u16, patch: (u8, u8, u8)) -> Vec<u8> {
    let (stride, pnmtx, last) = (patch.0 as usize, patch.1 as usize, patch.2 as usize);
    let total = usize::from(n_display) << 5;
    let a = data.get(display.archive).data();
    let mut list = a[display.offset as usize..][..total].to_vec();
    let mut at = 0;
    while at < total {
        let cmd = list[at];
        at += 1;
        if cmd & 0xF8 == 0 {
            break;
        }
        let count = usize::from(u16::from_be_bytes([list[at], list[at + 1]]));
        at += 2;
        for _ in 0..count {
            list[at + last] = list[at + pnmtx];
            at += stride;
        }
    }
    list
}

/// `lbRefract_PObjLoad`'s part after HAL's loader: for a shape flagged 0x2000 with a
/// position-matrix index and a texture-matrix index past the first two attributes, it copies
/// each vertex's position-matrix index over its last texture-matrix index in the loaded
/// display list. That rewrites game data only the display pass reads; the rewrite comes back
/// as the vertex stride and the two offsets, for [`PObjs::refract_patches`].
#[doc(alias = "lbRefract_PObjLoad")]
fn refract_load(p: &PObj, data: &Archives) -> Option<(u8, u8, u8)> {
    if p.flags & 0x2000 == 0 {
        return None;
    }
    let (mut stride, mut pnmtx, mut last) = (0i32, -1i32, -1i32);
    let mut v = p.verts.get();
    while let Some(at) = v {
        let attr = data.u32(at);
        // GX_VA_NULL.
        if attr == 0xFF {
            break;
        }
        let ty = data.u32(at.at(4));
        match attr {
            1..=8 => {
                last = stride;
                stride += 1;
            }
            0 => {
                pnmtx = stride;
                stride += 1;
            }
            9 | 10 | 13..=20 => stride += if ty == 3 { 2 } else { 1 },
            11 | 12 => match ty {
                3 => stride += 2,
                2 => stride += 1,
                _ => match data.u32(at.at(0xC)) {
                    0 | 3 => stride += 2,
                    1 | 4 => stride += 3,
                    2 => stride += 4,
                    _ => {}
                },
            },
            _ => {}
        }
        v = Some(at.at(0x18));
    }
    if pnmtx == -1 || last < 2 {
        return None;
    }
    Some((stride as u8, pnmtx as u8, last as u8))
}

/// The static `loadShapeSetDesc`.
#[doc(alias = "loadShapeSetDesc")]
fn load_shape_set(pobjs: &mut PObjs, data: &Archives, d: DataRef) -> ShapeSet {
    let flags = data.u16(d);
    let nb_shape = data.u16(d.at(2));
    let addr = super::heap::piece_alloc(0x24);
    let blend_addr = if flags & SHAPESET_ADDITIVE != 0 {
        super::heap::mem_alloc(u32::from(nb_shape) * 4)
    } else {
        0
    };
    let blend_len = if flags & SHAPESET_ADDITIVE != 0 {
        nb_shape as usize
    } else {
        1
    };
    let mut blend = pobjs.take_shape_blend(blend_len);
    blend.resize(blend_len, 0.0);
    ShapeSet {
        flags,
        nb_shape,
        nb_vertex_index: data.u32(d.at(4)) as i32,
        vertex_desc: data.ptr(d.at(8)).into(),
        vertex_idx_list: data.ptr(d.at(0xC)).into(),
        nb_normal_index: data.u32(d.at(0x10)) as i32,
        normal_desc: data.ptr(d.at(0x14)).into(),
        normal_idx_list: data.ptr(d.at(0x18)).into(),
        blend,
        aobj: None,
        addr,
        blend_addr,
    }
}

/// The envelopes' weights, joints unresolved, the static `loadEnvelopeDesc`, in a freed
/// shape's list where there are spares.
#[doc(alias = "loadEnvelopeDesc")]
fn load_envelopes(pobjs: &mut PObjs, data: &Archives, list: Option<DataRef>) -> EnvelopeList {
    let Some(mut slot) = list else {
        return pobjs.take_list(0);
    };
    let mut joints = 0;
    let mut s = slot;
    while let Some(edesc) = data.ptr(s) {
        let mut e = edesc;
        while data.ptr(e).is_some() {
            joints += 1;
            e = e.at(8);
        }
        s = s.at(4);
    }
    let mut out = pobjs.take_list(joints);
    while let Some(edesc) = data.ptr(slot) {
        assert!(data.ptr(edesc).is_some(), "an envelope with no joints");
        out.push_envelope();
        let mut e = edesc;
        while data.ptr(e).is_some() {
            out.push(Envelope {
                jobj: None,
                weight: copy(data.f32(e.at(4))),
                addr: super::heap::piece_alloc(0xC),
                node: 0,
            });
            e = e.at(8);
        }
        // `HSD_SListAlloc`: the node that holds the chain, after its envelopes.
        let node = super::heap::obj_alloc(super::heap::Kind::SList);
        let last = out.len() - 1;
        for e in &mut out[last] {
            e.node = node;
        }
        slot = slot.at(4);
    }
    out
}

/// Frees a shape, dropping its references to joints, `HSD_PObjRemove` (`PObjRelease`).
#[doc(alias = "PObjRelease")]
pub fn remove(objs: &mut Objects, p: Option<PObjId>) {
    let Some(p) = p else { return };
    super::export::with_image(|img| super::export::pobj(objs, img, p));
    let u = std::mem::replace(&mut objs.pobjs[p].u, Binding::Skin(None));
    match u {
        Binding::ShapeSet(slot) => {
            let (flags, blend_addr, aobj, addr) = {
                let set = objs.pobjs.shape_set_of(slot);
                (set.flags, set.blend_addr, set.aobj, set.addr)
            };
            objs.pobjs.reclaim_shape_set(slot);
            if flags & SHAPESET_ADDITIVE != 0 {
                super::heap::mem_free(blend_addr);
            }
            super::jobj::remove_aobj(objs, aobj);
            super::heap::piece_free(addr, 0x24);
        }
        Binding::Envelopes(envs) => {
            // `HSD_EnvelopeListFree`: each chain's envelopes, then its node.
            for set in &envs {
                for e in set {
                    jobj::unref_this(objs, e.jobj);
                    super::heap::piece_free(e.addr, 0xC);
                }
                if let Some(e) = set.first() {
                    super::heap::obj_free(super::heap::Kind::SList, e.node);
                }
            }
            objs.pobjs.give_back(envs);
        }
        Binding::Skin(j) => jobj::unref_this(objs, j),
    }
    let class = objs.pobjs[p].class;
    super::heap::class_free(class, objs.pobjs.pool.addr(p.raw()));
    objs.pobjs.pool.free(p.raw());
}

/// `HSD_PObjRemoveAll`.
#[doc(alias = "HSD_PObjRemoveAll")]
pub fn remove_all(objs: &mut Objects, p: Option<PObjId>) {
    let mut cur = p;
    while let Some(p) = cur {
        cur = objs.pobjs[p].next;
        remove(objs, Some(p));
    }
}

/// Binds the shape's envelopes or skin to the joints its descriptor names, now loaded,
/// `HSD_PObjResolveRefs`.
#[doc(alias = "resolveEnvelope")]
pub fn resolve_refs(objs: &mut Objects, data: &Archives, p: Option<PObjId>, desc: Option<DataRef>) {
    let (Some(p), Some(desc)) = (p, desc) else {
        return;
    };
    match objs.pobjs[p].ty() {
        ENVELOPE => {
            // resolveEnvelope
            let Some(mut slot) = data.ptr(desc.at(0x14)) else {
                return;
            };
            let count = match &objs.pobjs[p].u {
                Binding::Envelopes(e) => e.len(),
                _ => 0,
            };
            for i in 0..count {
                let Some(mut edesc) = data.ptr(slot) else {
                    break;
                };
                let mut k = 0;
                loop {
                    let len = match &objs.pobjs[p].u {
                        Binding::Envelopes(e) => e[i].len(),
                        _ => 0,
                    };
                    let Some(joint) = data.ptr(edesc) else { break };
                    if k >= len {
                        break;
                    }
                    let old = env_at(objs, p, i, k).jobj;
                    jobj::unref_this(objs, old);
                    let target = objs.ids.get(joint);
                    assert!(target.is_some(), "env->jobj");
                    env_at(objs, p, i, k).jobj = target;
                    jobj::ref_this(&mut objs.jobjs, target);
                    edesc = edesc.at(8);
                    k += 1;
                }
                slot = slot.at(4);
            }
        }
        SKIN => {
            if let Binding::Skin(old) = objs.pobjs[p].u {
                jobj::unref_this(objs, old);
            }
            objs.pobjs[p].u = Binding::Skin(None);
            if let Some(joint) = data.ptr(desc.at(0x14)) {
                let target = objs.ids.get(joint);
                assert!(target.is_some(), "pobj->u.jobj");
                objs.pobjs[p].u = Binding::Skin(target);
                jobj::ref_this(&mut objs.jobjs, target);
            }
        }
        _ => {}
    }
}

fn env_at(objs: &mut Objects, p: PObjId, i: usize, k: usize) -> &mut Envelope {
    match &mut objs.pobjs[p].u {
        Binding::Envelopes(e) => &mut e[i][k],
        _ => unreachable!(),
    }
}

/// `HSD_PObjResolveRefsAll`.
#[doc(alias = "HSD_PObjResolveRefsAll")]
pub fn resolve_refs_all(
    objs: &mut Objects,
    data: &Archives,
    p: Option<PObjId>,
    desc: Option<DataRef>,
) {
    let (mut p, mut d) = (p, desc);
    while let (Some(po), Some(de)) = (p, d) {
        resolve_refs(objs, data, Some(po), Some(de));
        p = objs.pobjs[po].next;
        d = data.ptr(de.at(4));
    }
}

/// A morphing shape's blend state, if the shape morphs.
pub fn shape_set(pobjs: &mut PObjs, p: PObjId) -> Option<&mut ShapeSet> {
    let ty = pobjs[p].ty();
    match pobjs[p].u {
        Binding::ShapeSet(slot) if ty == SHAPEANIM => Some(pobjs.shape_set_of_mut(slot)),
        _ => None,
    }
}

/// Frees each morphing shape's animation of a list if `flags` has [`POBJ_ANIM`],
/// `HSD_PObjRemoveAnimAllByFlags` (each through the inline `HSD_PObjRemoveAnimByFlags`).
#[doc(alias = "HSD_PObjRemoveAnimAllByFlags")]
pub fn remove_anim_all_by_flags(objs: &mut Objects, p: Option<PObjId>, flags: u32) {
    let mut cur = p;
    while let Some(p) = cur {
        if flags & POBJ_ANIM != 0
            && let Some(set) = shape_set(&mut objs.pobjs, p)
        {
            let a = set.aobj.take();
            jobj::remove_aobj(objs, a);
        }
        cur = objs.pobjs[p].next;
    }
}

/// Gives each shape of a list its morph animation from a chain of `HSD_ShapeAnim`s, in step,
/// `HSD_PObjAddAnimAll` (each through the inline `HSD_PObjAddAnim`). Every shape of the list
/// must morph (the original asserts), even past the chain's end.
#[doc(alias = "HSD_PObjAddAnimAll")]
pub fn add_anim_all(
    objs: &mut Objects,
    data: &Archives,
    p: Option<PObjId>,
    shapeanim: Option<DataRef>,
) {
    if shapeanim.is_none() {
        return;
    }
    let (mut cur, mut sa) = (p, shapeanim);
    while let Some(p) = cur {
        assert!(
            shape_set(&mut objs.pobjs, p).is_some(),
            "pobj_type(pobj) == POBJ_SHAPEANIM && pobj->u.shape_set"
        );
        if let Some(anim) = sa {
            if let Some(old) = shape_set(&mut objs.pobjs, p).and_then(|s| s.aobj) {
                jobj::remove_aobj(objs, Some(old));
            }
            let a = jobj::load_aobj(objs, data, data.ptr(anim.at(4)));
            if a.is_some() {
                objs.dobj_anim_epoch.bump();
            }
            if let Some(set) = shape_set(&mut objs.pobjs, p) {
                set.aobj = a;
            }
        }
        cur = objs.pobjs[p].next;
        sa = sa.and_then(|s| data.ptr(s));
    }
}

/// Restarts each morphing shape's animation of a list at `frame` if `flags` has
/// [`POBJ_ANIM`], `HSD_PObjReqAnimAllByFlags` (each through the inline
/// `HSD_PObjReqAnimByFlags`).
#[doc(alias = "HSD_PObjReqAnimAllByFlags")]
pub fn req_anim_all_by_flags(objs: &mut Objects, p: Option<PObjId>, frame: f32, flags: u32) {
    let mut cur = p;
    while let Some(p) = cur {
        if flags & POBJ_ANIM != 0
            && let Some(a) = shape_set(&mut objs.pobjs, p).map(|s| s.aobj)
        {
            aobj::req_anim(&mut objs.aobjs, &mut objs.fobjs, a, frame);
        }
        cur = objs.pobjs[p].next;
    }
}

/// Hands an animated blend value to a morphing shape, `PObjUpdateFunc` (through the inline
/// `ShapeSetSetAnimResult`): an additive set's weight for the channel's shape, or the morph's
/// position. A stale value (`Value::Stale`) is stored as [`Value::or_address`] and counted in
/// [`Objects::stale_reads`].
#[doc(alias = "PObjUpdateFunc")]
pub fn update(objs: &mut Objects, p: PObjId, ty: u8, value: Value) {
    let Some(set) = shape_set(&mut objs.pobjs, p) else {
        return;
    };
    let v = copy(value.or_address());
    if set.flags & SHAPESET_ADDITIVE != 0 {
        // The original writes past the weights for a channel out of their range.
        let i = usize::from(ty.wrapping_sub(A_W0));
        assert!(
            i < set.blend.len(),
            "shape weight {i} of {}",
            set.blend.len()
        );
        set.blend[i] = v;
    } else {
        set.blend[0] = v;
    }
    objs.stale_reads += u32::from(value == Value::Stale);
}

/// Advances each morphing shape's animation of a list one frame, `HSD_PObjAnimAll` (each
/// through the inline `HSD_PObjAnim`).
#[doc(alias = "HSD_PObjAnimAll")]
pub fn anim_all(objs: &mut Objects, data: &Archives, p: Option<PObjId>) {
    let _ = anim_all_tracked(objs, data, p);
}

/// [`anim_all`], returning whether any PObj in the list has a morph `ShapeSet` with an `AObj`.
#[inline]
pub(crate) fn anim_all_tracked(objs: &mut Objects, data: &Archives, p: Option<PObjId>) -> bool {
    if objs.pobjs.shape_sets.is_empty() {
        return false;
    }
    let mut cur = p;
    let mut any = false;
    while let Some(p) = cur {
        if let Some(a) = objs.pobjs.shape_set_ref(p).and_then(|s| s.aobj) {
            any = true;
            let mut up = |objs: &mut Objects, ty: u8, v: Value| update(objs, p, ty, v);
            aobj::interpret_fn(objs, data, a, &mut up);
        }
        cur = objs.pobjs[p].next;
    }
    any
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hsd::heap;

    fn hash<S: StateEq + ?Sized>(s: &S) -> u64 {
        let mut h = StateHasher::new();
        s.state_hash(&mut h);
        h.finish()
    }

    fn env(j: u32, w: f32) -> Envelope {
        Envelope {
            jobj: (j != 0).then_some(JObjId::new(j)),
            weight: w,
            addr: 0x8040_0000 + j,
            node: 0x8050_0000 + j,
        }
    }

    /// An envelope list reads, compares and hashes as the list of lists it stands for.
    #[test]
    fn envelope_lists_hash_as_lists_of_lists() {
        let lists: Vec<Vec<Vec<Envelope>>> = vec![
            vec![],
            vec![vec![env(1, 1.0)]],
            vec![vec![env(1, 0.5), env(2, 0.5)], vec![], vec![env(3, 1.0)]],
            (0..12)
                .map(|i| (0..3).map(|k| env(i * 3 + k, 0.25)).collect())
                .collect(),
        ];
        for l in &lists {
            let flat: EnvelopeList = l.iter().cloned().collect();
            assert_eq!(flat.len(), l.len());
            for (i, set) in flat.iter().enumerate() {
                assert_eq!(set, &l[i][..]);
                assert_eq!(&flat[i], &l[i][..]);
            }
            assert_eq!(hash(&flat), hash(l));
            assert_eq!(format!("{flat:?}"), format!("{l:?}"));
            assert!(flat.state_diff(&flat.clone()).is_none());
            let mut pobjs = PObjs::default();
            pobjs.alloc_at(
                0,
                PObj {
                    next: None,
                    verts: OptDataRef::NONE,
                    flags: 0,
                    n_display: 0,
                    display: OptDataRef::NONE,
                    u: Binding::Envelopes(flat.clone()),
                    class: heap::Class::PObj,
                },
            );
            assert!(pobjs.state_diff(&pobjs.clone()).is_none());
        }
        let a: EnvelopeList = lists[2].iter().cloned().collect();
        let mut b = a.clone();
        b[2][0].weight = 0.75;
        assert_eq!(
            a.state_diff(&b).map(|d| d.path()),
            Some("[2][0].weight".to_owned())
        );
        // The same joints split into other envelopes differ.
        let c: EnvelopeList = vec![
            vec![env(1, 0.5)],
            vec![env(2, 0.5)],
            vec![],
            vec![env(3, 1.0)],
        ]
        .into_iter()
        .collect();
        let d: EnvelopeList = vec![
            vec![env(1, 0.5), env(2, 0.5)],
            vec![],
            vec![],
            vec![env(3, 1.0)],
        ]
        .into_iter()
        .collect();
        assert!(c.state_diff(&d).is_some());
        assert_ne!(hash(&c), hash(&d));
    }

    #[test]
    fn pobj_out_of_line_shape_set_shrinks_layout_and_preserves_state_eq() {
        assert!(
            std::mem::size_of::<PObj>() <= 80,
            "PObj grew past 80 bytes: {}",
            std::mem::size_of::<PObj>()
        );

        #[derive(melee_derive::StateEq)]
        enum RefBinding {
            Skin(Option<JObjId>),
            ShapeSet(ShapeSet),
            Envelopes(EnvelopeList),
        }

        #[derive(melee_derive::StateEq)]
        struct RefPObj {
            next: Option<PObjId>,
            verts: Option<DataRef>,
            flags: u16,
            n_display: u16,
            display: Option<DataRef>,
            u: RefBinding,
            class: heap::Class,
        }

        #[derive(melee_derive::StateEq)]
        struct RefPObjs {
            pool: Pool<RefPObj>,
            default_class: PObjClass,
            refract_patches: std::collections::HashMap<DataRef, (u32, u8, u8, u8)>,
            vertex_buffer: u32,
            normal_buffer: u32,
        }

        let set = ShapeSet {
            flags: SHAPESET_ADDITIVE,
            nb_shape: 2,
            nb_vertex_index: 10,
            blend: vec![0.25, 0.75],
            addr: 0x8040_1000,
            blend_addr: 0x8040_2000,
            ..Default::default()
        };
        let mut ours = PObjs::default();
        let slot = ours.insert_shape_set(set.clone());
        let p_id = ours.alloc_at(
            0x8040_0000,
            PObj {
                next: None,
                verts: OptDataRef::NONE,
                flags: SHAPEANIM,
                n_display: 3,
                display: OptDataRef::NONE,
                u: Binding::ShapeSet(slot),
                class: heap::Class::PObj,
            },
        );
        let envs: EnvelopeList = vec![vec![env(1, 1.0)]].into_iter().collect();
        ours.alloc_at(
            0x8040_0020,
            PObj {
                next: Some(p_id),
                verts: OptDataRef::NONE,
                flags: ENVELOPE,
                n_display: 1,
                display: OptDataRef::NONE,
                u: Binding::Envelopes(envs.clone()),
                class: heap::Class::FtPObj,
            },
        );
        ours.alloc_at(
            0x8040_0040,
            PObj {
                next: None,
                verts: OptDataRef::NONE,
                flags: SKIN,
                n_display: 1,
                display: OptDataRef::NONE,
                u: Binding::Skin(Some(JObjId::new(5))),
                class: heap::Class::PObj,
            },
        );

        let mut ref_pobjs = RefPObjs {
            pool: Pool::default(),
            default_class: PObjClass::Hsd,
            refract_patches: std::collections::HashMap::new(),
            vertex_buffer: 0,
            normal_buffer: 0,
        };
        ref_pobjs.pool.alloc_at(
            0x8040_0000,
            RefPObj {
                next: None,
                verts: None,
                flags: SHAPEANIM,
                n_display: 3,
                display: None,
                u: RefBinding::ShapeSet(set.clone()),
                class: heap::Class::PObj,
            },
        );
        ref_pobjs.pool.alloc_at(
            0x8040_0020,
            RefPObj {
                next: Some(p_id),
                verts: None,
                flags: ENVELOPE,
                n_display: 1,
                display: None,
                u: RefBinding::Envelopes(envs),
                class: heap::Class::FtPObj,
            },
        );
        ref_pobjs.pool.alloc_at(
            0x8040_0040,
            RefPObj {
                next: None,
                verts: None,
                flags: SKIN,
                n_display: 1,
                display: None,
                u: RefBinding::Skin(Some(JObjId::new(5))),
                class: heap::Class::PObj,
            },
        );
        assert_eq!(hash(&ours), hash(&ref_pobjs));

        let mut modified = ours.clone();
        modified.shape_set_of_mut(slot).blend[1] = 0.5;
        let diff = ours.state_diff(&modified).expect("blend diff");
        assert_eq!(diff.path(), ".pool.slots[0].u::ShapeSet.0.blend[1]");

        // Rollback clone_from on a freshly cloned PObjs (empty spare_lists) must not grow
        // spare_lists capacity.
        let mut fresh = ours.clone();
        assert_eq!(fresh.spare_lists.capacity(), 0);
        let empty = PObjs::default();
        fresh.clone_from(&empty);
        assert_eq!(fresh.spare_lists.capacity(), 0);

        // Two-buffer ShapeSet blend rollback in BOTH size orders (large-then-small and
        // small-then-large) must pick fitting spares so neither buffer reallocates on replay.
        let mut live = PObjs::default();
        let warm = live.insert_shape_set(ShapeSet {
            blend: vec![0.0; 2],
            ..Default::default()
        });
        let _ = live.alloc_at(
            0x8050_0000,
            PObj {
                next: None,
                verts: OptDataRef::NONE,
                flags: SHAPEANIM,
                n_display: 0,
                display: OptDataRef::NONE,
                u: Binding::ShapeSet(warm),
                class: heap::Class::PObj,
            },
        );
        for (len_a, len_b) in [(16usize, 2usize), (2usize, 16usize)] {
            let snap = live.clone();
            let mut ba = live.take_shape_blend(len_a);
            ba.resize(len_a, 1.0);
            let sa = live.insert_shape_set(ShapeSet {
                blend: ba,
                ..Default::default()
            });
            let mut bb = live.take_shape_blend(len_b);
            bb.resize(len_b, 2.0);
            let sb = live.insert_shape_set(ShapeSet {
                blend: bb,
                ..Default::default()
            });
            let ptr_a = live.shape_set_of(sa).blend.as_ptr();
            let ptr_b = live.shape_set_of(sb).blend.as_ptr();

            live.clone_from(&snap);
            assert_eq!(live.shape_sets.len(), 1);

            let mut ba2 = live.take_shape_blend(len_a);
            ba2.resize(len_a, 1.0);
            let sa2 = live.insert_shape_set(ShapeSet {
                blend: ba2,
                ..Default::default()
            });
            let mut bb2 = live.take_shape_blend(len_b);
            bb2.resize(len_b, 2.0);
            let sb2 = live.insert_shape_set(ShapeSet {
                blend: bb2,
                ..Default::default()
            });
            assert_eq!(live.shape_set_of(sa2).blend.as_ptr(), ptr_a);
            assert_eq!(live.shape_set_of(sb2).blend.as_ptr(), ptr_b);
            live.clone_from(&snap);
            live.spare_shape_blends.clear();
        }

        // Crossed-capacity shared-slot rollback in BOTH directions (`[2, 16] -> [16, 2]` and
        // `[16, 2] -> [2, 16]`) exchanges backing blend Vecs without reallocating when spares are empty.
        for (dst_a, dst_b, src_a, src_b) in [(2usize, 16usize, 16usize, 2usize), (16, 2, 2, 16)] {
            let mut dst = PObjs::default();
            let _ = dst.insert_shape_set(ShapeSet {
                blend: vec![1.0; dst_a],
                ..Default::default()
            });
            let _ = dst.insert_shape_set(ShapeSet {
                blend: vec![2.0; dst_b],
                ..Default::default()
            });
            dst.spare_shape_blends.clear();
            let ptr0 = dst.shape_sets[0].set.blend.as_ptr();
            let ptr1 = dst.shape_sets[1].set.blend.as_ptr();

            let mut src = PObjs::default();
            let _ = src.insert_shape_set(ShapeSet {
                blend: vec![3.0; src_a],
                ..Default::default()
            });
            let _ = src.insert_shape_set(ShapeSet {
                blend: vec![4.0; src_b],
                ..Default::default()
            });

            dst.clone_from(&src);
            assert_eq!(dst.shape_sets[0].set.blend.as_ptr(), ptr1);
            assert_eq!(dst.shape_sets[1].set.blend.as_ptr(), ptr0);
            assert_eq!(dst.shape_sets[0].set.blend.as_slice(), &vec![3.0; src_a]);
            assert_eq!(dst.shape_sets[1].set.blend.as_slice(), &vec![4.0; src_b]);
        }

        // Three-way capacity rotation (`[16, 8, 4]` <-> `[8, 4, 16]`) must also reuse all three
        // backing blend Vecs without reallocating when spares are empty.
        for (dst_lens, src_lens) in [([16usize, 8, 4], [8usize, 4, 16]), ([8, 4, 16], [16, 8, 4])] {
            let mut dst = PObjs::default();
            for (k, &len) in dst_lens.iter().enumerate() {
                let _ = dst.insert_shape_set(ShapeSet {
                    blend: vec![(k + 1) as f32; len],
                    ..Default::default()
                });
            }
            dst.spare_shape_blends.clear();
            let orig_ptrs: [usize; 3] =
                std::array::from_fn(|k| dst.shape_sets[k].set.blend.as_ptr() as usize);

            let mut src = PObjs::default();
            for (k, &len) in src_lens.iter().enumerate() {
                let _ = src.insert_shape_set(ShapeSet {
                    blend: vec![(k + 10) as f32; len],
                    ..Default::default()
                });
            }

            dst.clone_from(&src);
            let mut after_ptrs: [usize; 3] =
                std::array::from_fn(|k| dst.shape_sets[k].set.blend.as_ptr() as usize);
            let mut expected_ptrs = orig_ptrs;
            after_ptrs.sort_unstable();
            expected_ptrs.sort_unstable();
            assert_eq!(after_ptrs, expected_ptrs, "3-way rotation reallocated");
            for (k, &len) in src_lens.iter().enumerate() {
                assert_eq!(
                    dst.shape_sets[k].set.blend.as_slice(),
                    &vec![(k + 10) as f32; len]
                );
            }
        }
    }
}
