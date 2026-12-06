//! The fast renderer's mesh cache (docs/fast-renderer.md, F2): each shape's display list and
//! vertices decoded once (`melee_gpu::mesh::Mesh`) and kept from frame to frame, rather than
//! fetched and decoded from the GX stream every frame.
//!
//! A mesh is keyed by what the GPU reads to draw the list, named by where it is in the loaded
//! archives rather than by address: the display list (`PObj::display`) and its length, how the
//! game rewrote it if it did (refraction's matrix indices, `PObjs::refract_patches`), and the
//! vertex descriptor, format and arrays the shape's vertex descriptions (`PObj::verts`) set.
//! So a rewritten list's key changes with its patch; a freed shape's place reused by another
//! shape, or an archive's range of addresses given to another archive (`mem::Space`), finds
//! another key; and nothing is kept by a shape's handle or an address. Archives are immutable,
//! so a key's bytes never change while the key stands, unless a copy from the EFB lands on
//! them, which no mesh is drawn over ([`Meshes::get`]).

use std::sync::Arc;

use melee_data::archive::{Archives, DataRef};
use melee_gpu::mesh::Mesh;
use melee_gx::{Memory, State, vertex};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::mem::Space;

/// A mesh in parts, drawn one after another ([`Mesh::split`]).
pub type Parts = Arc<[Arc<Mesh>]>;

/// The vertices a part of a mesh holds, at most about, where the CPU transforms them (F2): a
/// large list (Fountain of Dreams' stars, thousands of points) is shared out among the
/// renderer's threads.
const PART: usize = 1024;

/// Bytes of meshes kept while nobody draws them: past this, the least recently drawn go first
/// ([`Meshes::begin_frame`]). A match's meshes take a few MB, so a match keeps every mesh it has
/// drawn, and one that comes back (a joint shown again, an effect used again) isn't decoded
/// again.
const BUDGET: usize = 64 << 20;

/// Frames between checks of the budget.
const CHECK_EVERY: u32 = 60;

/// What the GPU reads to draw a display list, by place in the archives.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Key {
    list: DataRef,
    size: u32,
    /// The rewrite of the list: the vertex stride and the two indices' offsets.
    patch: Option<(u8, u8, u8)>,
    /// The vertex descriptor (`VCD_LO`, `VCD_HI`) and format 0 (`VAT_A`, `B`, `C`), as far as
    /// the descriptor reads it ([`format_key`]).
    format: [u32; 5],
    /// Each indexed attribute's array and stride, by `vertex::ARRAY_POS` on.
    arrays: [Option<(DataRef, u8)>; 12],
}

struct Entry {
    /// None for a list a mesh can't stand for, which draws as the stream has it.
    mesh: Option<Parts>,
    used: u32,
    /// Its parts' bytes.
    bytes: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Clear {
    Ok,
    OutOfBounds,
    Overlay,
}

/// Counts of what the cache did.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    /// Lists drawn from a mesh kept, and from one decoded.
    pub hits: u64,
    pub decoded: u64,
    /// Lists drawn as the stream has them: outside the archives, a copy over them, or not a
    /// mesh's (state changes among the draws, another vertex format).
    pub streamed: u64,
    /// Lists records named whose name didn't hold their arrays, found by address instead.
    pub unnamed: u64,
}

/// Maximum entries kept in [`Meshes::verts_cache`] before clearing.
const MAX_VERTS_CACHE: usize = 4096;

/// Decoded `setupArrayDesc` vertex-array slots for a `verts` descriptor table.
type NamedArrays = [Option<(DataRef, u8)>; 12];

/// The meshes kept, by key.
#[derive(Default)]
pub struct Meshes {
    entries: FxHashMap<Key, Entry>,
    /// Cached decoded vertex-array descriptors keyed by `(archive.serial(), verts.offset)` so
    /// warm named mesh hits avoid re-walking DAT vertex descriptors every frame.
    verts_cache: FxHashMap<(u64, u32), NamedArrays>,
    /// The entries' bytes.
    bytes: usize,
    /// The budget they're kept to ([`BUDGET`]).
    budget: usize,
    frame: u32,
    /// Whether a large list is drawn in parts ([`PART`]).
    split: bool,
    pub stats: Stats,
}

/// A prepared shape's arrays as the GPU reads them ([`Meshes::prepare`]): each array at an
/// address of its own, `SPAN` bytes apart, read from its archive.
struct Arrays<'a> {
    data: &'a Archives,
    arrays: &'a [Option<(DataRef, u8)>; 12],
}

impl Arrays<'_> {
    const SPAN: u32 = 4 << 20;

    fn base(a: usize) -> u32 {
        (a as u32 + 1) * Self::SPAN
    }
}

impl Memory for Arrays<'_> {
    fn read(&self, phys: u32, out: &mut [u8]) {
        out.fill(0);
        let a = (phys / Self::SPAN) as usize;
        let Some(Some((at, _))) = a.checked_sub(1).and_then(|a| self.arrays.get(a)) else {
            return;
        };
        let bytes = self.data.get(at.archive).data();
        let from = at.offset as usize + (phys % Self::SPAN) as usize;
        if let Some(src) = bytes.get(from..) {
            let n = src.len().min(out.len());
            out[..n].copy_from_slice(&src[..n]);
        }
    }
}

/// Whether an attribute's VCD kind is an index into its array.
fn indexed(kind: u32) -> bool {
    kind >= 2
}

/// The VCD kind of each attribute with an array, by `vertex::ARRAY_POS` on.
fn kinds(cp: &[u32; 256]) -> [u32; 12] {
    let lo = cp[vertex::VCD_LO as usize];
    let hi = cp[vertex::VCD_HI as usize];
    std::array::from_fn(|a| match a {
        0..4 => (lo >> (9 + 2 * a)) & 3,
        _ => (hi >> (2 * (a - 4))) & 3,
    })
}

/// The vertex descriptor and format 0 as a key holds them: the format's fields for the
/// attributes the descriptor sends (`NORMALINDEX3` with the normals), with every other field
/// cleared (`BYTEDEQUANT` and `VCACHE_ENHANCE` too, which decoding doesn't read). The game leaves an attribute's format as the last shape that sent it set
/// it, and the GPU reads only those it sends ([`Mesh::decode`] likewise), so a list drawn after
/// shapes that left different formats for attributes it doesn't send is the same mesh.
fn format_key(cp: &[u32; 256]) -> [u32; 5] {
    let lo = cp[vertex::VCD_LO as usize];
    let hi = cp[vertex::VCD_HI as usize];
    let sent = |on: bool, mask: u32| if on { mask } else { 0 };
    let tex = |n: u32| hi >> (2 * n) & 3 != 0;
    let a = sent(lo >> 9 & 3 != 0, 0x0000_01FF)
        | sent(lo >> 11 & 3 != 0, 0x8000_1E00)
        | sent(lo >> 13 & 3 != 0, 0x0001_E000)
        | sent(lo >> 15 & 3 != 0, 0x001E_0000)
        | sent(tex(0), 0x3FE0_0000);
    let b = sent(tex(1), 0x0000_01FF)
        | sent(tex(2), 0x0003_FE00)
        | sent(tex(3), 0x07FC_0000)
        | sent(tex(4), 0x7800_0000);
    let c = sent(tex(4), 0x0000_001F)
        | sent(tex(5), 0x0000_3FE0)
        | sent(tex(6), 0x007F_C000)
        | sent(tex(7), 0xFF80_0000);
    [
        lo,
        hi,
        cp[vertex::VAT_A as usize] & a,
        cp[vertex::VAT_B as usize] & b,
        cp[vertex::VAT_C as usize] & c,
    ]
}

impl Meshes {
    /// A cache whose large lists are drawn in parts, with `split`.
    pub fn new(split: bool) -> Meshes {
        Meshes {
            split,
            budget: BUDGET,
            ..Meshes::default()
        }
    }

    /// Starts a frame: while the meshes kept hold more than the budget, those drawn longest
    /// ago go.
    pub fn begin_frame(&mut self) {
        self.frame = self.frame.wrapping_add(1);
        if !self.frame.is_multiple_of(CHECK_EVERY) || self.bytes <= self.budget {
            return;
        }
        let frame = self.frame;
        let mut by_age: Vec<(u32, usize)> = self
            .entries
            .values()
            .map(|e| (frame.wrapping_sub(e.used), e.bytes))
            .collect();
        by_age.sort_unstable_by_key(|e| std::cmp::Reverse(e.0));
        // Drop the oldest until what's left fits: those at least `age` frames old.
        let mut held = self.bytes;
        let mut age = u32::MAX;
        for &(a, b) in &by_age {
            if held <= self.budget || a == 0 {
                break;
            }
            held -= b;
            age = a;
        }
        self.entries.retain(|_, e| frame.wrapping_sub(e.used) < age);
        self.bytes = self.entries.values().map(|e| e.bytes).sum();
    }

    /// Decodes the mesh of every shape the game holds (`game.objs.pobjs`: the stage's, the
    /// fighters', the interface's, shown or not yet) before anything draws it, keyed as its
    /// draw will key it: its list and arrays, and the formats its vertex descriptions set
    /// (`setupVtxDesc`'s), on several threads. A shape whose draw keys it otherwise (a
    /// rewritten list, a shape animation's vertices) is decoded as before when drawn. Returns
    /// how many were decoded.
    pub fn prepare(
        &mut self,
        space: &Space,
        data: &Archives,
        pobjs: &melee_sim::hsd::pobj::PObjs,
    ) -> usize {
        use crate::gx::enums::{
            GX_DIRECT, GX_VA_NBT, GX_VA_NRM, GX_VA_PNMTXIDX, GX_VA_POS, GX_VA_TEX7MTXIDX,
            GX_VTXFMT0,
        };
        type Todo = (Key, Box<[u32; 256]>, Vec<u8>, [Option<(DataRef, u8)>; 12]);
        let pool = &pobjs.pool;
        let mut todo: Vec<Todo> = Vec::new();
        let mut queued: FxHashSet<Key> = FxHashSet::default();
        for h in pool.handles() {
            let Some(p) = pool.get(h).filter(|_| !pool.is_free(h)) else {
                continue;
            };
            let (Some(verts), Some(display)) = (p.verts.get(), p.display.get()) else {
                continue;
            };
            if p.ty() == melee_sim::hsd::pobj::SHAPEANIM || space.patch(display).is_some() {
                continue;
            }
            let mut gx = crate::gx::Gx::new();
            gx.clear_vtx_desc();
            let mut arrays = [None; 12];
            if crate::hsd::for_each_vtx_desc(data, verts, |v| {
                gx.set_vtx_desc(v.attr, v.desc_type);
                if !(GX_VA_PNMTXIDX..=GX_VA_TEX7MTXIDX).contains(&v.attr) {
                    gx.set_vtx_attr_fmt(GX_VTXFMT0, v.attr, v.comp_cnt, v.comp_type, v.frac);
                }
                if v.desc_type != GX_DIRECT {
                    let a = if v.attr == GX_VA_NBT {
                        GX_VA_NRM
                    } else {
                        v.attr
                    };
                    let slot = a.wrapping_sub(GX_VA_POS) as usize;
                    if let (Some(s), Some(off)) = (arrays.get_mut(slot), v.array_offset) {
                        *s = Some((
                            DataRef {
                                archive: verts.archive,
                                offset: off,
                            },
                            v.stride,
                        ));
                    }
                }
            })
            .is_none()
            {
                continue;
            }
            let mut cp = Box::new([0u32; 256]);
            let g = &gx.data;
            cp[vertex::VCD_LO as usize] = g.vcd_lo;
            cp[vertex::VCD_HI as usize] = g.vcd_hi;
            cp[vertex::VAT_A as usize] = g.vat_a[0];
            cp[vertex::VAT_B as usize] = g.vat_b[0];
            cp[vertex::VAT_C as usize] = g.vat_c[0];
            let kinds = kinds(&cp);
            if (0..12).any(|a| indexed(kinds[a]) && arrays[a].is_none()) {
                continue;
            }
            // The arrays the descriptor indexes, each at an address of its own (`Arrays`).
            for (a, slot) in arrays.iter().enumerate() {
                if let Some((_, stride)) = slot {
                    cp[vertex::ARRAY_BASE as usize + a] = Arrays::base(a);
                    cp[vertex::ARRAY_STRIDE as usize + a] = u32::from(*stride);
                }
            }
            let size = u32::from(p.n_display) * 32;
            let key = Key {
                list: display,
                size,
                patch: None,
                format: format_key(&cp),
                arrays: std::array::from_fn(|a| arrays[a].filter(|_| indexed(kinds[a]))),
            };
            if self.entries.contains_key(&key) || !queued.insert(key.clone()) {
                continue;
            }
            let at = display.offset as usize;
            let Some(list) = data.get(display.archive).data().get(at..at + size as usize) else {
                continue;
            };
            todo.push((key, cp, list.to_vec(), arrays));
        }
        let part = if self.split { PART } else { usize::MAX };
        let threads = std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .min(8);
        let chunk = todo.len().div_ceil(threads).max(1);
        let decoded: Vec<Option<Option<Parts>>> = std::thread::scope(|scope| {
            let jobs: Vec<_> = todo
                .chunks(chunk)
                .map(|some| {
                    scope.spawn(move || {
                        some.iter()
                            .map(|(_, cp, list, arrays)| {
                                let mem = Arrays { data, arrays };
                                match Mesh::decode(cp, list, &mem) {
                                    // A 16-bit index * 8-bit stride can exceed Arrays::SPAN (4 MiB)
                                    // and alias into an adjacent synthetic bank. Skip prewarming
                                    // so live drawing decodes it against real Space addresses.
                                    Some(m) if m.reach.iter().any(|&r| r > Arrays::SPAN) => None,
                                    Some(m) => Some(Some(
                                        m.split(part).into_iter().map(Arc::new).collect::<Parts>(),
                                    )),
                                    None => Some(None),
                                }
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            jobs.into_iter()
                .flat_map(|j| j.join().expect("a mesh decoded"))
                .collect()
        });
        let mut n = 0;
        for ((key, _, list, _), mesh) in todo.into_iter().zip(decoded) {
            let Some(mesh) = mesh else {
                continue;
            };
            n += 1;
            let bytes = mesh
                .as_ref()
                .map_or(0, |p| p.iter().map(|m| m.bytes()).sum())
                + list.len();
            self.bytes += bytes;
            self.entries.insert(
                key,
                Entry {
                    mesh,
                    used: self.frame,
                    bytes,
                },
            );
        }
        n
    }

    /// Meshes kept, and their bytes.
    pub fn size(&self) -> (usize, usize) {
        let parts = self.entries.values().filter_map(|e| e.mesh.as_ref());
        let bytes = parts.flat_map(|p| p.iter()).map(|m| m.bytes()).sum();
        (self.entries.len(), bytes)
    }

    /// The mesh for the display list of `size` bytes at `phys`, drawn with `state`'s vertex
    /// descriptor, formats and arrays: kept, or decoded through `mem` (the GPU's memory) and
    /// kept. None when it draws as the stream has it: a list or an array outside the loaded
    /// archives, a copy from the EFB over any of them, or a list a mesh can't stand for.
    pub fn get(
        &mut self,
        space: &Space,
        data: &Archives,
        state: &State,
        phys: u32,
        size: u32,
        mem: &dyn Memory,
    ) -> Option<Parts> {
        let Some((key, remaining)) = Self::key(space, state, phys, size) else {
            self.stats.streamed += 1;
            return None;
        };
        self.get_keyed(key, Some(&remaining), space, data, state, phys, size, mem)
    }

    /// [`Meshes::get`] for a shape's display list `list` drawn with the arrays of its vertex
    /// descriptions `verts` (`setupArrayDesc`'s, as records name them,
    /// [`crate::hsd::draw`]'s `pobj_disp`): keyed from those places in the archives, not by
    /// finding the list and arrays by their addresses. None as for [`Meshes::get`], and when a
    /// name doesn't hold every array the descriptor indexes, where the list is found by its
    /// address after all (counted, [`Stats::unnamed`]).
    #[allow(clippy::too_many_arguments)]
    pub fn get_named(
        &mut self,
        space: &Space,
        data: &Archives,
        state: &State,
        (list, verts): (DataRef, DataRef),
        phys: u32,
        size: u32,
        mem: &dyn Memory,
    ) -> Option<Parts> {
        let Some(key) = self.key_named_cached(space, data, state, list, verts, size) else {
            self.stats.unnamed += 1;
            return self.get(space, data, state, phys, size, mem);
        };
        self.get_keyed(key, None, space, data, state, phys, size, mem)
    }

    /// Whether display list name `name` (as records carry it: the list's place and its vertex
    /// descriptions') keys the list called at `phys` as its address does (a check's).
    pub fn names_agree(
        space: &Space,
        data: &Archives,
        state: &State,
        name: melee_gx::records::Hint,
        phys: u32,
        size: u32,
    ) -> bool {
        let at = |archive: u32, offset: u32| DataRef {
            archive: melee_data::archive::ArchiveId(archive as u16),
            offset,
        };
        let named = Self::key_named(
            space,
            data,
            state,
            at(name[0], name[1]),
            at(name[2], name[3]),
            size,
        );
        named.is_some() && named == Self::key(space, state, phys, size).map(|(k, _)| k)
    }

    /// The mesh for `key`, named (`remaining` is `None`) or found by address (`remaining` holds
    /// each indexed array's remaining bytes in its archive from [`Self::key`]).
    #[allow(clippy::too_many_arguments)]
    fn get_keyed(
        &mut self,
        key: Key,
        remaining: Option<&[u32; 12]>,
        space: &Space,
        data: &Archives,
        state: &State,
        phys: u32,
        size: u32,
        mem: &dyn Memory,
    ) -> Option<Parts> {
        let frame = self.frame;
        let arrays = key.arrays;
        let (mesh, decoded) = match self.entries.get_mut(&key) {
            Some(e) => {
                e.used = frame;
                (e.mesh.clone(), false)
            }
            None => {
                let made = std::time::Instant::now();
                let mut list = vec![0; size as usize];
                match space.view(data, phys, size as usize) {
                    Some(bytes) => list.copy_from_slice(bytes),
                    // Rewritten: read with the game's rewrite.
                    None => space.read(data, phys, &mut list),
                }
                let part = if self.split { PART } else { usize::MAX };
                let mesh = Mesh::decode(&state.cp, &list, mem)
                    .map(|m| m.split(part).into_iter().map(Arc::new).collect::<Parts>());
                melee_gpu::made::add(melee_gpu::made::What::Mesh, made);
                // Check array bounds/overlays BEFORE caching under the archive-only key so a
                // transient EFB-copy overlay never poisons the cache with overlay-derived vertices.
                // If an array reach permanently exceeds its immutable archive, cache `None` so
                // future frames skip re-decoding the same uncacheable display list.
                let clear = match &mesh {
                    Some(m) => match remaining {
                        Some(rem) => Self::clear_located_status(space, &state.cp, rem, &m[0]),
                        None => Self::clear_named_status(space, data, &state.cp, &arrays, &m[0]),
                    },
                    None => Clear::Ok,
                };
                match clear {
                    Clear::Overlay => {
                        self.stats.streamed += 1;
                        return None;
                    }
                    Clear::OutOfBounds => {
                        let bytes = size as usize;
                        self.bytes += bytes;
                        self.entries.insert(
                            key,
                            Entry {
                                mesh: None,
                                used: frame,
                                bytes,
                            },
                        );
                        self.stats.streamed += 1;
                        return None;
                    }
                    Clear::Ok => {}
                }
                let bytes = mesh
                    .as_ref()
                    .map_or(0, |p| p.iter().map(|m| m.bytes()).sum())
                    + size as usize;
                self.bytes += bytes;
                self.entries.insert(
                    key,
                    Entry {
                        mesh: mesh.clone(),
                        used: frame,
                        bytes,
                    },
                );
                (mesh, true)
            }
        };
        match mesh {
            Some(m)
                if decoded
                    || match remaining {
                        Some(rem) => Self::clear_located(space, &state.cp, rem, &m[0]),
                        None => Self::clear_named(space, data, &state.cp, &arrays, &m[0]),
                    } =>
            {
                if decoded {
                    self.stats.decoded += 1;
                } else {
                    self.stats.hits += 1;
                }
                Some(m)
            }
            _ => {
                self.stats.streamed += 1;
                None
            }
        }
    }

    /// The key of the list at `phys`, if it and its arrays are in the archives with no copy
    /// from the EFB over the list, plus each indexed array's remaining bytes in its archive.
    fn key(space: &Space, state: &State, phys: u32, size: u32) -> Option<(Key, [u32; 12])> {
        let (list, over, _) = space.locate_with_remaining(phys, size)?;
        if over {
            return None;
        }
        let cp = &state.cp;
        let kinds = kinds(cp);
        let mut arrays = [None; 12];
        let mut remaining = [0u32; 12];
        for (a, slot) in arrays.iter_mut().enumerate() {
            if indexed(kinds[a]) {
                let base = cp[vertex::ARRAY_BASE as usize + a] & 0x03FF_FFFF;
                let stride = (cp[vertex::ARRAY_STRIDE as usize + a] & 0xFF) as u8;
                let (at, _, rem) = space.locate_with_remaining(base, 0)?;
                *slot = Some((at, stride));
                remaining[a] = rem;
            }
        }
        Some((
            Key {
                list,
                size,
                patch: space.patch(list).map(|p| (p.stride, p.pos, p.tex)),
                format: format_key(cp),
                arrays,
            },
            remaining,
        ))
    }

    /// Decodes `setupArrayDesc`'s vertex-array table (`verts`) into indexed slots.
    fn decode_named_arrays(data: &Archives, verts: DataRef) -> Option<NamedArrays> {
        use crate::gx::enums::{GX_DIRECT, GX_VA_NBT, GX_VA_NRM, GX_VA_POS};
        let mut named = [None; 12];
        let mut ok = true;
        crate::hsd::for_each_vtx_desc(data, verts, |v| {
            if v.desc_type != GX_DIRECT {
                let a = if v.attr == GX_VA_NBT {
                    GX_VA_NRM
                } else {
                    v.attr
                };
                if let Some(s) = named.get_mut(a.wrapping_sub(GX_VA_POS) as usize) {
                    if let Some(off) = v.array_offset {
                        *s = Some((
                            DataRef {
                                archive: verts.archive,
                                offset: off,
                            },
                            v.stride,
                        ));
                    } else {
                        ok = false;
                    }
                }
            }
        })?;
        ok.then_some(named)
    }

    fn key_from_named_arrays(
        space: &Space,
        state: &State,
        list: DataRef,
        size: u32,
        named: &NamedArrays,
    ) -> Option<Key> {
        let cp = &state.cp;
        let kinds = kinds(cp);
        let mut arrays = [None; 12];
        for (a, slot) in arrays.iter_mut().enumerate() {
            if indexed(kinds[a]) {
                *slot = Some(named[a]?);
            }
        }
        Some(Key {
            list,
            size,
            patch: space.patch(list).map(|p| (p.stride, p.pos, p.tex)),
            format: format_key(cp),
            arrays,
        })
    }

    /// Cached [`Self::key_named`] reusing decoded DAT vertex descriptors across frames.
    fn key_named_cached(
        &mut self,
        space: &Space,
        data: &Archives,
        state: &State,
        list: DataRef,
        verts: DataRef,
        size: u32,
    ) -> Option<Key> {
        if space.overlaid() && space.locate(space.addr(data, list), size)?.1 {
            return None;
        }
        let vkey = (data.get(verts.archive).serial(), verts.offset);
        let named = if let Some(&cached) = self.verts_cache.get(&vkey) {
            cached
        } else {
            let decoded = Self::decode_named_arrays(data, verts)?;
            if self.verts_cache.len() >= MAX_VERTS_CACHE {
                self.verts_cache.clear();
            }
            self.verts_cache.insert(vkey, decoded);
            decoded
        };
        Self::key_from_named_arrays(space, state, list, size, &named)
    }

    /// The key of shape list `list` with the arrays of vertex descriptions `verts`, if each
    /// array the descriptor indexes is one of theirs, and no copy from the EFB lies over the
    /// list.
    fn key_named(
        space: &Space,
        data: &Archives,
        state: &State,
        list: DataRef,
        verts: DataRef,
        size: u32,
    ) -> Option<Key> {
        if space.overlaid() && space.locate(space.addr(data, list), size)?.1 {
            return None;
        }
        let named = Self::decode_named_arrays(data, verts)?;
        Self::key_from_named_arrays(space, state, list, size, &named)
    }

    fn clear_named_status(
        space: &Space,
        data: &Archives,
        cp: &[u32; 256],
        arrays: &[Option<(DataRef, u8)>; 12],
        mesh: &Mesh,
    ) -> Clear {
        let in_bounds = arrays.iter().zip(&mesh.reach).all(|(a, &reach)| match a {
            Some((at, _)) => {
                u64::from(at.offset) + u64::from(reach) <= data.get(at.archive).data().len() as u64
            }
            None => true,
        });
        if !in_bounds {
            return Clear::OutOfBounds;
        }
        if space.overlaid() && !Self::clear(space, cp, mesh) {
            return Clear::Overlay;
        }
        Clear::Ok
    }

    fn clear_located_status(
        space: &Space,
        cp: &[u32; 256],
        remaining: &[u32; 12],
        mesh: &Mesh,
    ) -> Clear {
        let kinds = kinds(cp);
        let overlaid = space.overlaid();
        for a in 0..12 {
            if !indexed(kinds[a]) {
                continue;
            }
            if mesh.reach[a] > remaining[a] {
                return Clear::OutOfBounds;
            }
            if overlaid
                && space.overlaps_overlay(
                    cp[vertex::ARRAY_BASE as usize + a] & 0x03FF_FFFF,
                    mesh.reach[a],
                )
            {
                return Clear::Overlay;
            }
        }
        Clear::Ok
    }

    /// [`Meshes::clear`] for named arrays: what the mesh's indices reach of each lies in its
    /// archive, as an address's range is its archive's, and no copy from the EFB lies over it.
    fn clear_named(
        space: &Space,
        data: &Archives,
        cp: &[u32; 256],
        arrays: &[Option<(DataRef, u8)>; 12],
        mesh: &Mesh,
    ) -> bool {
        Self::clear_named_status(space, data, cp, arrays, mesh) == Clear::Ok
    }

    /// [`Meshes::clear`] using each indexed array's remaining archive bytes already returned by
    /// [`Meshes::key`], avoiding a second `Space::ranges` lock per array.
    fn clear_located(space: &Space, cp: &[u32; 256], remaining: &[u32; 12], mesh: &Mesh) -> bool {
        Self::clear_located_status(space, cp, remaining, mesh) == Clear::Ok
    }

    /// Whether no copy from the EFB lies over what the mesh's indices reach of its arrays.
    fn clear(space: &Space, cp: &[u32; 256], mesh: &Mesh) -> bool {
        let kinds = kinds(cp);
        (0..12).all(|a| {
            !indexed(kinds[a]) || {
                let base = cp[vertex::ARRAY_BASE as usize + a] & 0x03FF_FFFF;
                matches!(space.locate(base, mesh.reach[a]), Some((_, false)))
            }
        })
    }
}

/// The cache's invalidation: a list's key changes with everything that changes what it draws.
/// Each check fails with that part of the key left out.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::mem::{ARCHIVES, Patch};
    use melee_data::archive::{Archive, ArchiveId};

    /// The GPU's memory as the renderer reads it.
    struct Host<'a> {
        space: &'a Space,
        data: &'a Archives,
    }

    impl Memory for Host<'_> {
        fn read(&self, phys: u32, out: &mut [u8]) {
            self.space.read(self.data, phys, out);
        }

        fn view(&self, phys: u32, len: usize) -> Option<&[u8]> {
            self.space.view(self.data, phys, len)
        }
    }

    /// An archive holding a display list of one triangle at 0 and an array of positions at
    /// 0x20, `scale` times (1, 0, 0), (0, 1, 0), (0, 0, 1). Each vertex sends a position matrix
    /// index (its number times 3), a texture matrix index (0) and its position's index.
    fn shape(scale: f32) -> Archive {
        let mut bytes = vec![0u8; 0x20 + 36];
        bytes[..3].copy_from_slice(&[0x90, 0, 3]);
        for v in 0..3u8 {
            let at = 3 + 3 * usize::from(v);
            bytes[at..at + 3].copy_from_slice(&[3 * v, 0, v]);
            let p = 0x20 + 12 * usize::from(v) + 4 * usize::from(v);
            bytes[p..p + 4].copy_from_slice(&scale.to_be_bytes());
        }
        Archive::raw(&bytes)
    }

    fn at(archive: ArchiveId, offset: u32) -> DataRef {
        DataRef { archive, offset }
    }

    /// The state drawing the shape in `archive`: matrix indices direct, positions indexed by
    /// a byte, three floats each.
    fn state(space: &Space, data: &Archives, archive: ArchiveId) -> State {
        let mut s = State::new();
        s.cp[vertex::VCD_LO as usize] = 1 | 1 << 1 | 2 << 9;
        s.cp[vertex::VAT_A as usize] = 1 | 4 << 1;
        s.cp[vertex::ARRAY_BASE as usize] = space.addr(data, at(archive, 0x20));
        s.cp[vertex::ARRAY_STRIDE as usize] = 12;
        s
    }

    fn mesh(meshes: &mut Meshes, space: &Space, data: &Archives, archive: ArchiveId) -> Arc<Mesh> {
        let s = state(space, data, archive);
        let list = space.addr(data, at(archive, 0));
        let mem = Host { space, data };
        meshes.get(space, data, &s, list, 32, &mem).expect("a mesh")[0].clone()
    }

    /// A list the game rewrites is a new mesh once rewritten: refraction copies each vertex's
    /// position matrix index over its texture matrix index (`lbRefract_PObjLoad`).
    #[test]
    fn a_rewritten_list_is_a_new_mesh() {
        let mut data = Archives::default();
        let a = data.add(shape(1.0));
        let mut space = Space::default();
        let mut meshes = Meshes::default();
        let before = mesh(&mut meshes, &space, &data, a);
        assert_eq!(before.matrices[2][..2], [6, 0]);
        space.set_patches(vec![Patch {
            list: at(a, 0),
            len: 32,
            stride: 3,
            pos: 0,
            tex: 1,
        }]);
        let after = mesh(&mut meshes, &space, &data, a);
        assert_eq!(after.matrices[2][..2], [6, 6], "the rewritten list's mesh");
        assert_eq!(meshes.stats.decoded, 2);
    }

    /// An archive's range given back and taken by another archive (`mem::Space`), as a freed
    /// shape's list is replaced by another's at the same addresses, draws the new archive's
    /// shape.
    #[test]
    fn a_range_taken_by_another_archive_is_a_new_mesh() {
        let mut data = Archives::default();
        let a = data.add(shape(1.0));
        let filler = data.add(Archive::raw(&vec![
            0;
            (ARCHIVES.end - ARCHIVES.start) as usize
                - 0x80
        ]));
        let b = data.add(shape(2.0));
        let space = Space::default();
        let mut meshes = Meshes::default();
        space.begin_frame(&[]);
        let first = mesh(&mut meshes, &space, &data, a);
        space.addr(&data, at(filler, 0));
        space.begin_frame(&[]);
        let second = mesh(&mut meshes, &space, &data, b);
        assert_eq!(
            space.addr(&data, at(b, 0)),
            ARCHIVES.start,
            "B took A's range"
        );
        assert_eq!(first.positions[0], [1.0, 0.0, 0.0]);
        assert_eq!(second.positions[0], [2.0, 0.0, 0.0], "B's shape");
    }

    /// The same list drawn with other arrays (another shape's vertex descriptions, as a shape
    /// sharing the list or a freed shape's place reused) is a new mesh.
    #[test]
    fn the_same_list_with_other_arrays_is_a_new_mesh() {
        let mut data = Archives::default();
        let a = data.add(shape(1.0));
        let b = data.add(shape(3.0));
        let space = Space::default();
        let mut meshes = Meshes::default();
        let first = mesh(&mut meshes, &space, &data, a);
        let mut s = state(&space, &data, b);
        let list = space.addr(&data, at(a, 0));
        let mem = Host {
            space: &space,
            data: &data,
        };
        let second = meshes
            .get(&space, &data, &s, list, 32, &mem)
            .expect("a mesh")[0]
            .clone();
        assert_eq!(first.positions[1], [0.0, 1.0, 0.0]);
        assert_eq!(second.positions[1], [0.0, 3.0, 0.0], "B's positions");
        // And with the same arrays, the mesh kept.
        s.cp[vertex::ARRAY_BASE as usize] = space.addr(&data, at(a, 0x20));
        let third = meshes
            .get(&space, &data, &s, list, 32, &mem)
            .expect("a mesh")[0]
            .clone();
        assert!(Arc::ptr_eq(&first, &third));
    }

    /// A mesh nobody draws for a long while is kept while the cache is within its budget, so a
    /// shape shown again isn't decoded again; past the budget, the least recently drawn goes.
    #[test]
    fn meshes_are_kept_within_the_budget_and_the_oldest_go_past_it() {
        let mut data = Archives::default();
        let a = data.add(shape(1.0));
        let b = data.add(shape(2.0));
        let space = Space::default();
        let mut meshes = Meshes::new(false);
        let first = mesh(&mut meshes, &space, &data, a);
        for _ in 0..10_000 {
            meshes.begin_frame();
        }
        assert!(Arc::ptr_eq(&first, &mesh(&mut meshes, &space, &data, a)));
        assert_eq!(meshes.stats.decoded, 1, "kept, not decoded again");
        // Room for one: B drawn every frame and A not, A goes and B stays.
        let second = mesh(&mut meshes, &space, &data, b);
        meshes.budget = meshes.bytes - 1;
        for _ in 0..CHECK_EVERY {
            meshes.begin_frame();
            mesh(&mut meshes, &space, &data, b);
        }
        assert_eq!(meshes.entries.len(), 1);
        assert!(Arc::ptr_eq(&second, &mesh(&mut meshes, &space, &data, b)));
        assert!(
            !Arc::ptr_eq(&first, &mesh(&mut meshes, &space, &data, a)),
            "A decoded again"
        );
    }

    /// A list drawn after shapes that left other formats for attributes it doesn't send is the
    /// same mesh; another format for one it sends is a new one.
    #[test]
    fn formats_of_attributes_not_sent_leave_the_mesh_as_it_is() {
        let mut data = Archives::default();
        let a = data.add(shape(1.0));
        let space = Space::default();
        let mut meshes = Meshes::default();
        let first = mesh(&mut meshes, &space, &data, a);
        let list = space.addr(&data, at(a, 0));
        let mem = Host {
            space: &space,
            data: &data,
        };
        let mut s = state(&space, &data, a);
        // Color 0's format, texture coordinate 1's and 5's: none of them sent.
        s.cp[vertex::VAT_A as usize] |= 5 << 14;
        s.cp[vertex::VAT_B as usize] |= 0x1F0;
        s.cp[vertex::VAT_C as usize] |= 0x3E0;
        let again = meshes
            .get(&space, &data, &s, list, 32, &mem)
            .expect("a mesh");
        assert!(Arc::ptr_eq(&first, &again[0]), "the same mesh");
        // The positions' fraction: sent.
        s.cp[vertex::VAT_A as usize] |= 1 << 4;
        let other = meshes
            .get(&space, &data, &s, list, 32, &mem)
            .expect("a mesh");
        assert!(!Arc::ptr_eq(&first, &other[0]), "a new mesh");
    }

    /// A copy from the EFB written over a mesh's array: the list draws as the stream has it, and
    /// a first-time decode while overlaid must not poison the archive cache once the overlay clears.
    #[test]
    fn a_copy_over_an_array_draws_from_the_stream() {
        let mut data = Archives::default();
        let a = data.add(shape(1.0));
        let space = Space::default();
        let mut meshes = Meshes::default();
        let clean = mesh(&mut meshes, &space, &data, a);
        let s = state(&space, &data, a);
        space.write(space.addr(&data, at(a, 0x24)), &[0; 4]);
        let list = space.addr(&data, at(a, 0));
        let mem = Host {
            space: &space,
            data: &data,
        };
        assert!(meshes.get(&space, &data, &s, list, 32, &mem).is_none());

        // Cold cache decode while overlaid: must stream AND leave no poisoned entry behind.
        let mut cold = Meshes::default();
        assert!(cold.get(&space, &data, &s, list, 32, &mem).is_none());
        assert!(
            cold.entries.is_empty(),
            "overlaid decode must not insert into the archive mesh cache"
        );
        // Once the overlay is cleared, decoding returns the uncorrupted archive vertices.
        let clear_space = Space::default();
        let clear_s = state(&clear_space, &data, a);
        let clear_list = clear_space.addr(&data, at(a, 0));
        let clear_mem = Host {
            space: &clear_space,
            data: &data,
        };
        let after = cold
            .get(&clear_space, &data, &clear_s, clear_list, 32, &clear_mem)
            .expect("mesh after overlay cleared");
        assert_eq!(after[0].positions, clean.positions);
    }

    /// `clear_located` matches `clear` across in-bounds, out-of-bounds, and overlaid arrays.
    #[test]
    fn clear_located_matches_clear() {
        let mut data = Archives::default();
        let a = data.add(shape(1.0));
        let space = Space::default();
        let mut meshes = Meshes::default();
        let m = mesh(&mut meshes, &space, &data, a);
        let list = space.addr(&data, at(a, 0));

        // In-bounds, no overlay.
        let s = state(&space, &data, a);
        let (_, rem) = Meshes::key(&space, &s, list, 32).expect("key");
        assert!(Meshes::clear(&space, &s.cp, &m));
        assert_eq!(
            Meshes::clear_located(&space, &s.cp, &rem, &m),
            Meshes::clear(&space, &s.cp, &m)
        );

        // Array pushed near the archive's end so `mesh.reach[0] > remaining[0]`.
        let mut s_oob = state(&space, &data, a);
        s_oob.cp[vertex::ARRAY_BASE as usize] = space.addr(&data, at(a, 0x20 + 24));
        let (_, rem_oob) = Meshes::key(&space, &s_oob, list, 32).expect("key oob");
        assert!(!Meshes::clear(&space, &s_oob.cp, &m));
        assert_eq!(
            Meshes::clear_located(&space, &s_oob.cp, &rem_oob, &m),
            Meshes::clear(&space, &s_oob.cp, &m)
        );

        // Overlay at the very start of the array (where `locate(base, 0)` would report false).
        let base = s.cp[vertex::ARRAY_BASE as usize];
        space.write(base, &[0xAA; 4]);
        let (_, rem_ov) = Meshes::key(&space, &s, list, 32).expect("key overlaid");
        assert!(!Meshes::clear(&space, &s.cp, &m));
        assert_eq!(
            Meshes::clear_located(&space, &s.cp, &rem_ov, &m),
            Meshes::clear(&space, &s.cp, &m)
        );
    }
}
