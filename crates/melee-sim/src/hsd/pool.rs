//! Object pools, HAL's `HSD_ObjAlloc` (`sysdolphin/baselib/objalloc.c`).
//!
//! The original grows a pool one object at a time and keeps freed objects on a last-in,
//! first-out list. A slot index here plays the part of an object's address, so code that
//! compares or keys by identity behaves as the original's pointer comparisons did.
//!
//! A pool that stands for one of the original's `HSD_ObjAllocData` names it (`K`, one more
//! than its [`heap::Kind`]'s index): its allocations and frees go to the allocator model too
//! ([`heap::with`]), and each slot keeps the address the model gave its object. Other pools
//! (`K` 0) leave addresses to their owners ([`Pool::alloc_at`], [`Pool::set_addr`]).
//!
//! Slots are reused last in, first out. For the model's own pools that is the original's
//! order: within a scene its free list and the pool's go back and come out alike, so a slot
//! keeps one address (where they part, the slot at the model's address is taken). HAL's class
//! objects (joints, display objects, materials, textures, shapes, lights, cameras, world
//! objects, fog) take pieces of their size that other classes share, so the original reuses
//! their addresses in another order: their slots are reused freely, and a slot's address is
//! its present object's (docs/engine.md, "Objects and identity": no gameplay reads a class
//! object's address through its slot). Where a handle outlives its object and the slot is
//! reused, the oracle's comparer knows the address the handle named from the slots'
//! [`history`], kept outside the state.
//!
//! A pool made anew ([`Pool::retire`], a scene's heap gone) starts its slots past the last
//! scene's (`base`), so a handle a scene before kept names no new object: following it stops
//! by name, and its slot keeps only the address it last had.

use super::heap;
use crate::state_eq::{Diff, StateEq, StateHasher};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::Arc;

/// The first of the handles past every pool that stand for words the original's block held
/// and nothing has written since (unknown until written, from a captured state's stale
/// bytes): following one stops, as the original would fault on the word.
pub const UNKNOWN: u32 = 0xF000_0000;

/// A `u32` strictly less than `u32::MAX`, stored bit-inverted inside [`std::num::NonZeroU32`] so
/// `Option<Id>` gets Rust's 4-byte niche optimization while keeping exact `u32` values for
/// `StateEq` hashing and diffing.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct NonMaxU32(std::num::NonZeroU32);

impl NonMaxU32 {
    #[inline]
    pub const fn new(v: u32) -> Self {
        match std::num::NonZeroU32::new(!v) {
            Some(nz) => Self(nz),
            None => panic!("HSD pool slot overflow (u32::MAX reserved for Option niche)"),
        }
    }

    #[inline]
    pub const fn get(self) -> u32 {
        !self.0.get()
    }
}

impl std::fmt::Debug for NonMaxU32 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.get().fmt(f)
    }
}

impl StateEq for NonMaxU32 {
    fn state_diff(&self, other: &Self) -> Option<Diff> {
        self.get().state_diff(&other.get())
    }

    #[inline]
    fn state_ne(&self, other: &Self) -> bool {
        self.0 != other.0
    }

    fn state_diffs(&self, other: &Self, out: &mut Vec<Diff>) {
        self.get().state_diffs(&other.get(), out);
    }

    fn state_hash(&self, h: &mut StateHasher) {
        self.get().state_hash(h);
    }
}

/// Compact 8-byte `Option<DataRef>` storing the presence bit in the trailing padding bytes of
/// `DataRef` (`{ offset: u32, archive: u16 }`), avoiding any sentinel value so every `ArchiveId`
/// (including `hsd::id::STACK = u16::MAX` and `ADDRESS = u16::MAX - 1`) round-trips intact.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct OptDataRef {
    offset: u32,
    archive: u16,
    present: bool,
}

impl OptDataRef {
    pub const NONE: Self = Self {
        offset: 0,
        archive: 0,
        present: false,
    };

    #[inline]
    pub const fn some(d: melee_data::archive::DataRef) -> Self {
        Self {
            offset: d.offset,
            archive: d.archive.0,
            present: true,
        }
    }

    #[inline]
    pub const fn from_option(v: Option<melee_data::archive::DataRef>) -> Self {
        match v {
            Some(d) => Self::some(d),
            None => Self::NONE,
        }
    }

    #[inline]
    pub const fn get(self) -> Option<melee_data::archive::DataRef> {
        if self.present {
            Some(melee_data::archive::DataRef {
                archive: melee_data::archive::ArchiveId(self.archive),
                offset: self.offset,
            })
        } else {
            None
        }
    }

    #[inline]
    pub const fn is_some(self) -> bool {
        self.present
    }

    #[inline]
    pub const fn is_none(self) -> bool {
        !self.present
    }
}

impl Default for OptDataRef {
    #[inline]
    fn default() -> Self {
        Self::NONE
    }
}

impl From<Option<melee_data::archive::DataRef>> for OptDataRef {
    #[inline]
    fn from(v: Option<melee_data::archive::DataRef>) -> Self {
        Self::from_option(v)
    }
}

impl From<OptDataRef> for Option<melee_data::archive::DataRef> {
    #[inline]
    fn from(v: OptDataRef) -> Self {
        v.get()
    }
}

impl std::fmt::Debug for OptDataRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.get().fmt(f)
    }
}

impl StateEq for OptDataRef {
    fn state_diff(&self, other: &Self) -> Option<Diff> {
        self.get().state_diff(&other.get())
    }

    #[inline]
    fn state_ne(&self, other: &Self) -> bool {
        self.get().state_ne(&other.get())
    }

    fn state_diffs(&self, other: &Self, out: &mut Vec<Diff>) {
        self.get().state_diffs(&other.get(), out);
    }

    fn state_hash(&self, h: &mut StateHasher) {
        self.get().state_hash(h);
    }
}

/// Pops the smallest recycled `Vec` with capacity `>= needed`, falling back to the largest
/// recycled `Vec` (or an empty `Vec` if `spares` is empty), so rollback replay never reallocates
/// when buffers are harvested and replayed in different size orders.
pub(crate) fn take_spare_vec<T>(spares: &mut Vec<Vec<T>>, needed: usize) -> Vec<T> {
    let best = (0..spares.len())
        .filter(|&i| spares[i].capacity() >= needed)
        .min_by_key(|&i| spares[i].capacity())
        .or_else(|| (0..spares.len()).max_by_key(|&i| spares[i].capacity()));
    match best {
        Some(i) => {
            let mut v = spares.swap_remove(i);
            v.clear();
            v
        }
        None => Vec::new(),
    }
}

/// Ensures `buf` has capacity for at least `needed` elements by swapping in a larger recycled
/// buffer from `spares` when available, returning any replaced non-empty buffer if `spares` has
/// room (never growing `spares` itself so rollback `clone_from` stays zero-allocation).
pub(crate) fn swap_fitting_spare<T>(buf: &mut Vec<T>, spares: &mut Vec<Vec<T>>, needed: usize) {
    if buf.capacity() >= needed || spares.is_empty() {
        return;
    }
    let mut replacement = take_spare_vec(spares, needed);
    if replacement.capacity() > buf.capacity() {
        std::mem::swap(buf, &mut replacement);
    }
    if replacement.capacity() > 0 && spares.len() < spares.capacity() {
        replacement.clear();
        spares.push(replacement);
    }
}

/// Like [`swap_fitting_spare`], but only borrows a spare buffer when one actually satisfies
/// `needed` (`cap >= needed`), avoiding stealing a smaller spare that a subsequent smaller slot
/// could reuse without growing.
fn swap_only_if_fits<T>(buf: &mut Vec<T>, spares: &mut Vec<Vec<T>>, needed: usize) {
    if buf.capacity() >= needed {
        return;
    }
    let best = spares
        .iter()
        .enumerate()
        .filter(|(_, v)| v.capacity() >= needed)
        .min_by_key(|(_, v)| v.capacity())
        .map(|(i, _)| i);
    if let Some(i) = best {
        let mut replacement = spares.swap_remove(i);
        std::mem::swap(buf, &mut replacement);
        if replacement.capacity() > 0 && spares.len() < spares.capacity() {
            replacement.clear();
            spares.push(replacement);
        }
    }
}

/// Rearranges backing `Vec<E>` buffers across `dst[..shared]` (and `spares`) before `clone_from`
/// so arbitrary k-way capacity permutations (e.g. `[16, 8, 4]` -> `[8, 4, 16]`) reuse existing
/// allocations with zero heap allocations. Fast-paths in O(shared) when every slot already fits.
pub(crate) fn match_slot_capacities<T, E>(
    dst: &mut [T],
    src: &[T],
    spares: &mut Vec<Vec<E>>,
    mut vec_mut: impl FnMut(&mut T) -> &mut Vec<E>,
    mut src_len: impl FnMut(&T) -> usize,
) {
    let shared = dst.len().min(src.len());
    // Fast path: check for deficient slots and satisfy them directly from spares when possible
    // (the common case when a pool grows by one or a few slots), avoiding the quadratic global
    // matching loop over already-fitting slots.
    let mut still_short = false;
    let mut max_cap = 0usize;
    let mut min_short_need = usize::MAX;
    let mut min_short_cap = usize::MAX;
    let mut max_short_cap = 0usize;
    for i in 0..shared {
        let need = src_len(&src[i]);
        let buf = vec_mut(&mut dst[i]);
        if buf.capacity() < need {
            swap_only_if_fits(buf, spares, need);
        }
        let cap = buf.capacity();
        max_cap = max_cap.max(cap);
        if cap < need {
            still_short = true;
            min_short_need = min_short_need.min(need);
            min_short_cap = min_short_cap.min(cap);
            max_short_cap = max_short_cap.max(cap);
        }
    }
    if !still_short || max_cap < min_short_need {
        return;
    }
    // Check in O(shared) whether any swap (among slots or via spares) can satisfy at least one
    // still-short slot without un-satisfying an already-fitting slot. If no short slot's buffer
    // fits another short slot and no fitting slot can accept a buffer <= max(short, spare) while
    // donating a strictly larger buffer, the global O(shared^2) matching loop cannot help.
    if max_short_cap < min_short_need {
        let max_spare_cap = spares.iter().map(Vec::capacity).max().unwrap_or(0);
        let donor_cap = max_short_cap.max(max_spare_cap);
        let mut any_donor = false;
        for i in 0..shared {
            let need = src_len(&src[i]);
            let cap = vec_mut(&mut dst[i]).capacity();
            if cap >= need && need <= donor_cap && cap > min_short_cap {
                any_donor = true;
                break;
            }
        }
        if !any_donor {
            return;
        }
    }
    // Greedy largest-need-first matching with largest available capacity (Hall's optimal 1D
    // matching) across all `shared` slots with zero heap allocations: `(src_len(&src[j]), j)`
    // strictly orders every slot so `last` partitions fixed (`>= last`) from unfixed (`< last`)
    // without a fixed-size bitset. Stops as soon as `max_need == 0`.
    let mut last: Option<(usize, usize)> = None;
    loop {
        let mut target: Option<(usize, usize)> = None;
        for (i, s) in src.iter().enumerate().take(shared) {
            let key = (src_len(s), i);
            if last.is_some_and(|l| key >= l) {
                continue;
            }
            if target.is_none_or(|t| key > t) {
                target = Some(key);
            }
        }
        let Some((max_need, i)) = target else { break };
        if max_need == 0 {
            break;
        }
        let cur_key = (max_need, i);
        let cur_cap = vec_mut(&mut dst[i]).capacity();
        // Find the largest and smallest available capacities among `i` and remaining unfixed slots.
        let mut best_idx = i;
        let mut best_cap = cur_cap;
        let mut min_idx = i;
        let mut min_cap = cur_cap;
        for (j, slot) in dst.iter_mut().enumerate().take(shared) {
            if j == i || (src_len(&src[j]), j) >= cur_key {
                continue;
            }
            let cap = vec_mut(slot).capacity();
            if cap > best_cap {
                best_cap = cap;
                best_idx = j;
            }
            if cap < min_cap {
                min_cap = cap;
                min_idx = j;
            }
        }
        if best_cap >= max_need {
            if best_idx != i {
                let (lo, hi) = if i < best_idx {
                    (i, best_idx)
                } else {
                    (best_idx, i)
                };
                let (left, right) = dst.split_at_mut(hi);
                std::mem::swap(vec_mut(&mut left[lo]), vec_mut(&mut right[0]));
            }
        } else {
            // No unfixed buffer fits `max_need`: move the smallest unfixed buffer into `i` first
            // so larger unfixed buffers stay available for later smaller needs, then check spares.
            if min_idx != i {
                let (lo, hi) = if i < min_idx {
                    (i, min_idx)
                } else {
                    (min_idx, i)
                };
                let (left, right) = dst.split_at_mut(hi);
                std::mem::swap(vec_mut(&mut left[lo]), vec_mut(&mut right[0]));
            }
            swap_only_if_fits(vec_mut(&mut dst[i]), spares, max_need);
        }
        last = Some(cur_key);
    }
}

/// Defines a 4-byte HSD pool handle backed by [`NonMaxU32`] so `Option<Id>` occupies 4 bytes via
/// Rust's niche optimization while preserving identical `Debug` output and `StateEq` hashes/diffs.
#[macro_export]
macro_rules! hsd_id {
    ($(#[$meta:meta])* $vis:vis struct $name:ident;) => {
        $(#[$meta])*
        #[derive(Clone, Copy, PartialEq, Eq, Hash, melee_derive::StateEq)]
        #[repr(transparent)]
        $vis struct $name($crate::hsd::pool::NonMaxU32);

        impl $name {
            #[inline]
            pub const fn new(slot: u32) -> Self {
                Self($crate::hsd::pool::NonMaxU32::new(slot))
            }

            #[inline]
            pub const fn raw(self) -> u32 {
                self.0.get()
            }
        }

        impl std::fmt::Debug for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.debug_tuple(stringify!($name)).field(&self.raw()).finish()
            }
        }
    };
}

/// A pool's slots. A slot stays in place when freed and holds its last contents until reused.
#[derive(Debug)]
pub struct Pool<T, const K: u8 = 0> {
    /// The first slot of the pool as last made anew: handles below it are the scenes gone's.
    base: u32,
    /// The address each of the scenes gone's slots last had, by handle (`base` of them): what
    /// a pointer a scene before kept still holds, which the heap's image lays out (a freed
    /// GObj's object word naming a camera of a heap made anew since). `None` when every retired
    /// slot had address 0 (allocator model off), shared across snapshots via `Arc` otherwise.
    gone: Option<Arc<Vec<u32>>>,
    /// Each slot's contents, from `base` on.
    store: Vec<T>,
    /// What each slot keeps beside its contents, from `base` on.
    meta: Vec<Meta>,
    free: Vec<u32>,
    /// Slots standing for the blocks the original's pool takes from the heap once its free
    /// list runs out (`HSD_ObjAllocAddFree`), holding what the heap holds there, the next one
    /// last: a captured state's ([`Pool::free_fresh`]). They aren't on the free list, so
    /// [`Pool::free_head`] doesn't name them, as the original's `freehead` doesn't.
    fresh: Vec<u32>,
    used: u32,
    peak: u32,
    limit: NumLimit,
}

/// A slot's address in the original (0 where the model doesn't know it), its place on the
/// free list ([`NOT_FREE`] off it), a monotonic per-slot allocation generation (fitting in the
/// struct's padding so presentation blending never mistakes a reallocated slot for its previous
/// occupant), and whether it has been freed since it was made, for checks where a handle's
/// pairing with an address no longer holds.
#[derive(Clone, Copy, Debug)]
struct Meta {
    addr: u32,
    free_at: u32,
    alloc_gen: u16,
    ever_freed: bool,
    /// True while this slot sits in `Pool::fresh` (fits in `Meta`'s existing 1-byte padding so
    /// `Pool::is_free` is O(1) without scanning `fresh`).
    is_fresh: bool,
}

/// [`Meta`]'s `free_at` for a slot off the free list.
const NOT_FREE: u32 = u32::MAX;

/// `HSD_ObjAllocData`'s number limit: `num_limit`, which allocations stop at while
/// `num_limit_flag` is set. Only the develop level's limiter sets one
/// (`fn_UpdateObjAllocLimiter`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NumLimit {
    pub num_limit: u32,
    pub num_limit_flag: bool,
}

impl Default for NumLimit {
    /// As `HSD_ObjAllocInit` leaves it.
    fn default() -> Self {
        NumLimit {
            num_limit: u32::MAX,
            num_limit_flag: false,
        }
    }
}

impl crate::state_eq::StateEq for NumLimit {
    fn state_diff(&self, other: &Self) -> Option<crate::state_eq::Diff> {
        (self.num_limit, self.num_limit_flag).state_diff(&(other.num_limit, other.num_limit_flag))
    }

    #[inline]
    fn state_ne(&self, other: &Self) -> bool {
        self != other
    }

    /// Nothing for a pool as its init leaves it, which every pool is but at the develop level,
    /// so a state's hash is the one it had before the limits were modelled.
    fn state_hash(&self, h: &mut crate::state_eq::StateHasher) {
        if *self != NumLimit::default() {
            (self.num_limit, self.num_limit_flag).state_hash(h);
        }
    }
}

impl<T, const K: u8> Default for Pool<T, K> {
    fn default() -> Self {
        Pool {
            base: 0,
            gone: None,
            store: Vec::new(),
            meta: Vec::new(),
            free: Vec::new(),
            fresh: Vec::new(),
            used: 0,
            peak: 0,
            limit: NumLimit::default(),
        }
    }
}

impl<T: Clone, const K: u8> Clone for Pool<T, K> {
    #[inline]
    fn clone(&self) -> Self {
        Pool {
            base: self.base,
            gone: self.gone.clone(),
            store: self.store.clone(),
            meta: self.meta.clone(),
            free: self.free.clone(),
            fresh: self.fresh.clone(),
            used: self.used,
            peak: self.peak,
            limit: self.limit,
        }
    }

    #[inline]
    fn clone_from(&mut self, other: &Self) {
        self.base = other.base;
        let same_gone = match (&self.gone, &other.gone) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if !same_gone {
            self.gone.clone_from(&other.gone);
        }
        self.store.clone_from(&other.store);
        self.meta.clone_from(&other.meta);
        self.free.clone_from(&other.free);
        self.fresh.clone_from(&other.fresh);
        self.used = other.used;
        self.peak = other.peak;
        self.limit = other.limit;
    }
}

/// `K` for a pool standing for `kind`'s allocation data.
pub const fn kind(kind: heap::Kind) -> u8 {
    kind as u8 + 1
}

// Every address each slot has held, by its pool's type, for the oracle's comparer: kept only
// where a tool asks ([`keep_history`]), outside the state.
thread_local! {
    static HISTORY_ON: Cell<bool> = const { Cell::new(false) };
    static HISTORY: RefCell<HashMap<(&'static str, u32), Vec<u32>>> =
        RefCell::new(HashMap::new());
}

/// Starts keeping every address each pool slot is given on this thread, forgetting what was
/// kept before: for the oracle's comparer, which compares a handle that outlived its object
/// by the address its slot had then ([`Pool::had_addr`]). The simulation never reads it.
pub fn keep_history() {
    HISTORY.with(|h| h.borrow_mut().clear());
    HISTORY_ON.with(|on| on.set(true));
}

/// Every address the pool of `T`'s slot `slot` has been given, oldest first, where
/// [`keep_history`] is on.
pub fn history<T>(slot: u32) -> Vec<u32> {
    HISTORY.with(|h| {
        h.borrow()
            .get(&(std::any::type_name::<T>(), slot))
            .cloned()
            .unwrap_or_default()
    })
}

impl<T, const K: u8> Pool<T, K> {
    /// A slot for `value`, `HSD_ObjAlloc`: the free list's last (the model's own pools: the
    /// one at the address the model gives), else a new one. Only [`Pool::try_alloc`]'s callers
    /// may meet a limit.
    pub fn alloc(&mut self, value: T) -> u32 {
        self.check_limit();
        let addr = Self::model_alloc();
        let slot = match self.take(addr) {
            Some(slot) => {
                self.store[(slot - self.base) as usize] = value;
                slot
            }
            None => self.push(value),
        };
        self.count_alloc(slot, addr);
        slot
    }

    /// Like [`Pool::alloc`], reusing an existing free slot's storage in place via `reuse` (avoiding
    /// fresh heap allocations for heap-backed elements like `Vec<u8>`) and invoking `make` only
    /// when the pool must grow.
    pub fn alloc_reuse(&mut self, reuse: impl FnOnce(&mut T), make: impl FnOnce() -> T) -> u32 {
        self.check_limit();
        let addr = Self::model_alloc();
        let slot = match self.take(addr) {
            Some(slot) => {
                reuse(&mut self.store[(slot - self.base) as usize]);
                slot
            }
            None => self.push(make()),
        };
        self.count_alloc(slot, addr);
        slot
    }

    /// A new slot for `value`, on no list.
    fn push(&mut self, value: T) -> u32 {
        let slot = self.len();
        assert!(slot < UNKNOWN, "pool slot overflow into reserved range");
        self.meta.push(Meta {
            addr: 0,
            free_at: NOT_FREE,
            alloc_gen: 0,
            ever_freed: false,
            is_fresh: false,
        });
        self.store.push(value);
        slot
    }

    /// The address the allocator model gives the pool's next object, 0 where it gives none (a
    /// pool it doesn't follow, or the model is off).
    fn model_alloc() -> u32 {
        if K == 0 {
            return 0;
        }
        heap::mirror(|h| h.obj_alloc(heap::Kind::ALL[K as usize - 1])).unwrap_or(0)
    }

    /// Counts a new object in `slot`, at `addr`.
    fn count_alloc(&mut self, slot: u32, addr: u32) {
        self.used += 1;
        self.peak = self.peak.max(self.used);
        let m = self.meta_mut(slot);
        m.alloc_gen = m.alloc_gen.wrapping_add(1);
        Self::note(slot);
        self.set_addr(slot, addr);
    }

    /// Monotonic allocation generation for `slot` (0 if retired or out of range).
    #[inline]
    pub fn alloc_gen(&self, slot: u32) -> u16 {
        slot.checked_sub(self.base)
            .and_then(|i| self.meta.get(i as usize))
            .map_or(0, |m| m.alloc_gen)
    }

    #[inline]
    fn meta(&self, slot: u32) -> &Meta {
        &self.meta[(slot - self.base) as usize]
    }

    #[inline]
    fn meta_mut(&mut self, slot: u32) -> &mut Meta {
        &mut self.meta[(slot - self.base) as usize]
    }

    /// The slot an object at `addr` reuses, taken off its list ([`Pool::reused_at`]).
    fn take(&mut self, addr: u32) -> Option<u32> {
        let slot = self.reused_at(addr)?;
        if self.free.last() == Some(&slot) {
            self.free.pop();
            self.meta_mut(slot).free_at = NOT_FREE;
        } else if self.meta(slot).free_at != NOT_FREE {
            self.take_free(slot);
        } else {
            let at = self.fresh.iter().rposition(|&s| s == slot).unwrap();
            self.fresh.remove(at);
            self.meta_mut(slot).is_fresh = false;
        }
        Some(slot)
    }

    /// Takes `slot` off the free list, keeping the others' order (the list's last is the
    /// original's `freehead`, which a freed block links to).
    fn take_free(&mut self, slot: u32) {
        let at = std::mem::replace(&mut self.meta_mut(slot).free_at, NOT_FREE);
        self.free.remove(at as usize);
        for i in at as usize..self.free.len() {
            let s = self.free[i];
            self.meta_mut(s).free_at -= 1;
        }
    }

    /// The slot an object at `addr` reuses, none where it takes a new one: the free list's
    /// last, else the next fresh one. A pool the model follows (`K` not 0) takes the slot at
    /// the model's address: the free list's last but where the two lists have parted (a slot
    /// of another address last, or none at this one: a new slot), and a class object (`K` 0,
    /// [`Pool::alloc_at`]) any.
    pub fn reused_at(&self, addr: u32) -> Option<u32> {
        let follows = K != 0 && addr != 0;
        let fits = |s: u32| {
            let a = self.meta(s).addr;
            !follows || a == 0 || a == addr
        };
        match self.free.last() {
            Some(&s) if fits(s) => Some(s),
            Some(_) => self
                .free
                .iter()
                .rev()
                .copied()
                .find(|&s| self.meta(s).addr == addr),
            None => self.fresh.last().copied().filter(|&s| fits(s)),
        }
    }

    /// The pool made anew (`HSD_ObjAllocInit`), or its objects gone with the scene's heap
    /// that held them (`HSD_CreateMainHeap`): the counts and the limit start again, and the
    /// slots start past the last ones, so a handle a scene before kept (the original's pointer
    /// into its heap) names no new object: following it stops by name, and it keeps only the
    /// address its slot last had. Their contents go: nothing in memory is those objects any
    /// more, and a block the heap gives again holds what the image says (a session's
    /// leftovers).
    pub fn retire(&mut self) {
        if let Some(gone) = &mut self.gone {
            if !self.meta.is_empty() {
                Arc::make_mut(gone).extend(self.meta.iter().map(|m| m.addr));
            }
        } else if self.meta.iter().any(|m| m.addr != 0) {
            let mut gone = Vec::with_capacity(self.len() as usize);
            gone.resize(self.base as usize, 0);
            gone.extend(self.meta.iter().map(|m| m.addr));
            self.gone = Some(Arc::new(gone));
        }
        self.base = self.len();
        self.store.clear();
        self.meta.clear();
        self.free.clear();
        self.fresh.clear();
        self.used = 0;
        self.peak = 0;
        self.limit = NumLimit::default();
    }

    /// A slot for a class object the allocator model put at `addr` (`_hsdClassAlloc`): the
    /// free list's last whatever its address, else a new one.
    pub fn alloc_at(&mut self, addr: u32, value: T) -> u32 {
        self.alloc_at_replacing(addr, value).0
    }

    /// Like [`Pool::alloc_at`], also returning the previous value when a freed slot was reused so
    /// callers can reclaim side-table storage once the old slot's contents are overwritten.
    pub fn alloc_at_replacing(&mut self, addr: u32, value: T) -> (u32, Option<T>) {
        const { assert!(K == 0, "a pool the allocator model follows asks it itself") };
        self.check_limit();
        let (slot, replaced) = match self.take(addr) {
            Some(slot) => {
                let old = std::mem::replace(&mut self.store[(slot - self.base) as usize], value);
                (slot, Some(old))
            }
            None => (self.push(value), None),
        };
        self.count_alloc(slot, addr);
        (slot, replaced)
    }

    /// A session's heap image notes the scene's objects (`hsd::image`).
    fn note(slot: u32) {
        if heap::image_on() {
            heap::image(|i| i.note_slot(std::any::type_name::<T>(), slot));
        }
    }

    /// A slot as `HSD_ObjAlloc` hands it out uncleared: a reused slot keeps its last contents
    /// (the object last at its address) and a fresh slot the heap's, else a new one holds
    /// `fresh`, which the caller fills from the heap's image where it knows the block.
    pub fn alloc_stale(&mut self, fresh: T) -> u32 {
        self.check_limit();
        let addr = Self::model_alloc();
        let slot = match self.take(addr) {
            Some(slot) => slot,
            None => self.push(fresh),
        };
        self.count_alloc(slot, addr);
        slot
    }

    /// [`Pool::alloc`], or none at the number limit, as `HSD_ObjAlloc` returns null there.
    pub fn try_alloc(&mut self, value: T) -> Option<u32> {
        (!self.at_limit()).then(|| self.alloc(value))
    }

    /// [`Pool::alloc_stale`], or none at the number limit.
    pub fn try_alloc_stale(&mut self, fresh: T) -> Option<u32> {
        (!self.at_limit()).then(|| self.alloc_stale(fresh))
    }

    /// Whether `HSD_ObjAlloc` refuses the next object: the number limit is on and reached.
    pub fn at_limit(&self) -> bool {
        self.limit.num_limit_flag && self.used >= self.limit.num_limit
    }

    /// An allocation whose caller doesn't take `HSD_ObjAlloc`'s null.
    #[track_caller]
    fn check_limit(&self) {
        assert!(
            !self.at_limit(),
            "HSD_ObjAlloc returned null at {}'s number limit, which this caller doesn't take",
            std::any::type_name::<T>()
        );
    }

    /// Sets the number limit (`HSD_ObjAllocSetNumLimit`).
    pub fn set_num_limit(&mut self, limit: u32) {
        self.limit.num_limit = limit;
        self.mirror_limit();
    }

    /// Turns the number limit on or off (`HSD_ObjAllocEnableNumLimit`,
    /// `HSD_ObjAllocDisableNumLimit`).
    pub fn set_num_limit_flag(&mut self, on: bool) {
        self.limit.num_limit_flag = on;
        self.mirror_limit();
    }

    /// The allocator model's copy of the pool's allocation data takes the limit too.
    fn mirror_limit(&self) {
        if K != 0 {
            let NumLimit {
                num_limit: limit,
                num_limit_flag: on,
            } = self.limit;
            heap::mirror(|h| h.set_num_limit(heap::Kind::ALL[K as usize - 1], limit, on));
        }
    }

    /// The address the original gives the slot's object (its last one's, for a freed slot or
    /// a scene before's), 0 where the model doesn't know it. A class object's slot reused
    /// since names its new object's: the address a handle to the old one names is the
    /// comparer's ([`Pool::had_addr`]).
    pub fn addr(&self, slot: u32) -> u32 {
        if slot < self.base {
            self.gone.as_deref().map_or(0, |g| g[slot as usize])
        } else {
            self.meta
                .get((slot - self.base) as usize)
                .map_or(0, |m| m.addr)
        }
    }

    /// Whether `slot` has been given `addr` at some time, by [`history`] (none kept without
    /// [`keep_history`]): for the comparer, which compares a handle that outlived its object
    /// by the address its slot had then.
    pub fn had_addr(&self, slot: u32, addr: u32) -> bool {
        addr != 0
            && HISTORY.with(|h| {
                h.borrow()
                    .get(&(std::any::type_name::<T>(), slot))
                    .is_some_and(|v| v.contains(&addr))
            })
    }

    /// Records the address of the slot's object, for pools the model doesn't follow itself.
    pub fn set_addr(&mut self, slot: u32, addr: u32) {
        self.meta_mut(slot).addr = addr;
        if addr != 0 && HISTORY_ON.with(Cell::get) {
            HISTORY.with(|h| {
                let mut h = h.borrow_mut();
                let v = h.entry((std::any::type_name::<T>(), slot)).or_default();
                if !v.contains(&addr) {
                    v.push(addr);
                }
            });
        }
    }

    /// The free list's head (`HSD_ObjAllocData::freehead`), the slot the next allocation
    /// reuses, if any: none once the next comes from the heap, a fresh slot included.
    pub fn free_head(&self) -> Option<u32> {
        self.free.last().copied()
    }

    /// The free list, the slot freed last at its end.
    pub fn free_slots(&self) -> &[u32] {
        &self.free
    }

    /// Returns `slot` to the pool, `HSD_ObjFree`.
    #[track_caller]
    pub fn free(&mut self, slot: u32) {
        if slot < self.base {
            self.missing(slot);
        }
        let addr = self.meta(slot).addr;
        if K != 0 {
            heap::mirror(|h| h.obj_free(heap::Kind::ALL[K as usize - 1], addr));
        }
        let at = self.free.len() as u32;
        let m = self.meta_mut(slot);
        m.free_at = at;
        m.ever_freed = true;
        self.free.push(slot);
        self.used -= 1;
    }

    /// Returns `slot` to the pool as the heap's next block rather than a freed object: a
    /// captured state's block past the original's free list, which its pool takes once that
    /// list runs out. The last one returned is taken first.
    pub fn free_fresh(&mut self, slot: u32) {
        self.fresh.push(slot);
        let m = self.meta_mut(slot);
        m.ever_freed = true;
        m.is_fresh = true;
        self.used -= 1;
    }

    /// Whether `slot` holds no live object: on the free list (a freed object a handle can
    /// outlive), a scene before's, or fresh.
    pub fn is_free(&self, slot: u32) -> bool {
        slot < self.base
            || (slot < self.len() && {
                let m = self.meta(slot);
                m.free_at != NOT_FREE || m.is_fresh
            })
    }

    /// Whether `slot` is a scene before's, from before the pool was last made anew
    /// ([`Pool::retire`]).
    pub fn is_retired(&self, slot: u32) -> bool {
        slot < self.base
    }

    /// Whether `slot` has been freed since it was made, reused or not.
    pub fn was_freed(&self, slot: u32) -> bool {
        slot < self.base || (slot < self.len() && self.meta(slot).ever_freed)
    }

    pub fn used(&self) -> u32 {
        self.used
    }

    /// The most objects out at once since the pool was made (`HSD_ObjAllocGetPeak`).
    pub fn peak(&self) -> u32 {
        self.peak
    }

    /// One past the last handle: the scenes gone's slots and this one's.
    pub fn len(&self) -> u32 {
        self.base + self.store.len() as u32
    }

    /// The first handle of the pool as last made anew: the ones below are the scenes gone's.
    pub fn base(&self) -> u32 {
        self.base
    }

    /// The handles of the pool as last made anew, live and free.
    pub fn handles(&self) -> std::ops::Range<u32> {
        self.base..self.len()
    }

    /// Whether the pool has no slot.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Every slot by its handle, freed ones with their last contents (following a scene
    /// before's stops, as [`Pool`]'s indexing does).
    pub fn slots(&self) -> Slots<'_, T, K> {
        Slots(self)
    }

    /// Every slot's contents, freed ones' last contents included, in handle order from
    /// [`Pool::base`]: for owners that keep the storage those hold.
    pub fn stored(&self) -> &[T] {
        &self.store
    }

    pub fn stored_mut(&mut self) -> &mut [T] {
        &mut self.store
    }

    /// `slot`'s contents, none for a scene before's slot or past the pool's end.
    pub fn get(&self, slot: u32) -> Option<&T> {
        self.store.get(slot.wrapping_sub(self.base) as usize)
    }

    pub fn get_mut(&mut self, slot: u32) -> Option<&mut T> {
        self.store.get_mut(slot.wrapping_sub(self.base) as usize)
    }

    /// Two slots' contents at once, none where they're the same slot or either has none.
    pub fn get_disjoint_mut(&mut self, [a, b]: [u32; 2]) -> Option<[&mut T; 2]> {
        let (a, b) = (a.wrapping_sub(self.base), b.wrapping_sub(self.base));
        self.store.get_disjoint_mut([a as usize, b as usize]).ok()
    }

    /// The live slots and their objects, in slot order, for readers outside the simulation
    /// (the presentation).
    pub fn iter(&self) -> impl Iterator<Item = (u32, &T)> + '_ {
        self.handles()
            .filter(|&i| !self.is_free(i))
            .map(|i| (i, &self[i]))
    }

    /// Copies `other` into `self`, reusing `self`'s storage: a rollback restore that doesn't
    /// allocate once capacities have grown.
    pub fn restore_from(&mut self, other: &Pool<T, K>)
    where
        T: Clone,
    {
        self.clone_from(other);
    }
}

impl<T, const K: u8> std::ops::Index<u32> for Pool<T, K> {
    type Output = T;
    #[inline]
    fn index(&self, slot: u32) -> &T {
        match self.store.get(slot.wrapping_sub(self.base) as usize) {
            Some(t) => t,
            None => self.missing(slot),
        }
    }
}

impl<T, const K: u8> std::ops::IndexMut<u32> for Pool<T, K> {
    #[inline]
    fn index_mut(&mut self, slot: u32) -> &mut T {
        let i = slot.wrapping_sub(self.base) as usize;
        if i < self.store.len() {
            &mut self.store[i]
        } else {
            self.missing(slot)
        }
    }
}

/// A pool's slots by handle ([`Pool::slots`]).
pub struct Slots<'a, T, const K: u8>(&'a Pool<T, K>);

impl<T, const K: u8> Slots<'_, T, K> {
    /// One past the last handle, the scenes gone's included.
    pub fn len(&self) -> usize {
        self.0.len() as usize
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl<T, const K: u8> std::ops::Index<usize> for Slots<'_, T, K> {
    type Output = T;
    #[track_caller]
    fn index(&self, slot: usize) -> &T {
        &self.0[slot as u32]
    }
}

impl<T, const K: u8> Pool<T, K> {
    /// A handle with no contents to follow: a stale read when it's an unknown handle
    /// ([`UNKNOWN`]), a stop by name when its object went with its scene's heap.
    #[cold]
    #[inline(never)]
    #[track_caller]
    fn missing(&self, slot: u32) -> ! {
        if slot >= UNKNOWN {
            panic!("stale read: followed a word unknown until written (handle {slot:#x})");
        }
        if slot < self.base {
            panic!(
                "followed a handle to {} {slot}, whose object went with its scene's heap",
                std::any::type_name::<T>()
            );
        }
        panic!(
            "index out of bounds: the len is {} but the index is {slot}",
            self.len()
        );
    }

    /// `slot`'s place on the free list as the comparison takes it.
    fn free_at(&self, slot: u32) -> u32 {
        self.meta(slot).free_at
    }
}

/// Compares two sequences of `len` values each, given by index, as a vector's comparison does.
fn seq_diff<V: StateEq>(
    lens: (u32, u32),
    a: impl Fn(u32) -> V,
    b: impl Fn(u32) -> V,
) -> Option<Diff> {
    for i in 0..lens.0.min(lens.1) {
        if let Some(d) = a(i).state_diff(&b(i)) {
            return Some(d.index(i));
        }
    }
    (lens.0 != lens.1).then(|| Diff::new(format!("length {} != {}", lens.0, lens.1)))
}

/// Appends every difference between two index-addressed sequences to `out`, matching `seq_diff`'s
/// paths and order.
fn seq_diffs<V: StateEq>(
    lens: (u32, u32),
    a: impl Fn(u32) -> V,
    b: impl Fn(u32) -> V,
    out: &mut Vec<Diff>,
) {
    for i in 0..lens.0.min(lens.1) {
        let start = out.len();
        a(i).state_diffs(&b(i), out);
        for d in &mut out[start..] {
            *d = std::mem::replace(d, Diff::new(String::new())).index(i);
        }
    }
    if lens.0 != lens.1 {
        out.push(Diff::new(format!("length {} != {}", lens.0, lens.1)));
    }
}

/// Tags every diff appended to `out` since `start` with `.field(name)`.
fn tag_field(out: &mut [Diff], start: usize, name: &'static str) {
    for d in &mut out[start..] {
        *d = std::mem::replace(d, Diff::new(String::new())).field(name);
    }
}

/// Hashes a sequence of `len` values given by index, as a vector's hash does.
fn seq_hash<V: StateEq>(len: u32, h: &mut StateHasher, v: impl Fn(u32) -> V) {
    h.word(u64::from(len));
    for i in 0..len {
        v(i).state_hash(h);
    }
}

impl<T, const K: u8> Pool<T, K> {
    /// Like [`StateEq::state_diff`], comparing each slot pair with `slot_diff` so pools that
    /// keep cold per-slot data in side tables produce identical diff paths and values.
    pub fn state_diff_with(
        &self,
        other: &Self,
        mut slot_diff: impl FnMut(&T, &T) -> Option<Diff>,
    ) -> Option<Diff> {
        let n = |p: &Self| p.store.len() as u32;
        let lens = (n(self), n(other));
        let (sb, ob) = (self.base, other.base);
        let gone_diff = match (&self.gone, &other.gone) {
            (None, None) => (sb != ob).then(|| Diff::new(format!("length {sb} != {ob}"))),
            (Some(a), Some(b)) if Arc::ptr_eq(a, b) => None,
            (Some(a), Some(b)) => a.state_diff(b),
            _ => seq_diff(
                (sb, ob),
                |i| self.gone.as_deref().map_or(0, |g| g[i as usize]),
                |i| other.gone.as_deref().map_or(0, |g| g[i as usize]),
            ),
        };
        let mut store_diff = || {
            for (i, (a, b)) in self.store.iter().zip(&other.store).enumerate() {
                if let Some(d) = slot_diff(a, b) {
                    return Some(d.index(i));
                }
            }
            (self.store.len() != other.store.len()).then(|| {
                Diff::new(format!(
                    "length {} != {}",
                    self.store.len(),
                    other.store.len()
                ))
            })
        };
        gone_diff
            .map(|d| d.field("gone"))
            .or_else(|| store_diff().map(|d| d.field("slots")))
            .or_else(|| self.free.state_diff(&other.free).map(|d| d.field("free")))
            .or_else(|| {
                self.fresh
                    .state_diff(&other.fresh)
                    .map(|d| d.field("fresh"))
            })
            .or_else(|| self.used.state_diff(&other.used).map(|d| d.field("used")))
            .or_else(|| self.peak.state_diff(&other.peak).map(|d| d.field("peak")))
            .or_else(|| {
                seq_diff(
                    lens,
                    |i| self.was_freed(sb + i),
                    |i| other.was_freed(ob + i),
                )
                .map(|d| d.field("ever_freed"))
            })
            .or_else(|| {
                seq_diff(
                    lens,
                    |i| self.meta[i as usize].addr,
                    |i| other.meta[i as usize].addr,
                )
                .map(|d| d.field("addrs"))
            })
            .or_else(|| {
                seq_diff(lens, |i| self.free_at(sb + i), |i| other.free_at(ob + i))
                    .map(|d| d.field("free_at"))
            })
            .or_else(|| {
                self.limit
                    .state_diff(&other.limit)
                    .map(|d| d.field("limit"))
            })
    }

    /// Like [`StateEq::state_diffs`], comparing each slot pair with `slot_diffs`.
    pub fn state_diffs_with(
        &self,
        other: &Self,
        out: &mut Vec<Diff>,
        mut slot_diffs: impl FnMut(&T, &T, &mut Vec<Diff>),
    ) {
        let n = |p: &Self| p.store.len() as u32;
        let lens = (n(self), n(other));
        let (sb, ob) = (self.base, other.base);

        let s = out.len();
        match (&self.gone, &other.gone) {
            (None, None) => {
                if sb != ob {
                    out.push(Diff::new(format!("length {sb} != {ob}")));
                }
            }
            (Some(a), Some(b)) if Arc::ptr_eq(a, b) => {}
            (Some(a), Some(b)) => a.state_diffs(b, out),
            _ => seq_diffs(
                (sb, ob),
                |i| self.gone.as_deref().map_or(0, |g| g[i as usize]),
                |i| other.gone.as_deref().map_or(0, |g| g[i as usize]),
                out,
            ),
        }
        tag_field(out, s, "gone");

        let s = out.len();
        for (i, (a, b)) in self.store.iter().zip(&other.store).enumerate() {
            let start = out.len();
            slot_diffs(a, b, out);
            for d in &mut out[start..] {
                *d = std::mem::replace(d, Diff::new(String::new())).index(i);
            }
        }
        if self.store.len() != other.store.len() {
            out.push(Diff::new(format!(
                "length {} != {}",
                self.store.len(),
                other.store.len()
            )));
        }
        tag_field(out, s, "slots");

        let s = out.len();
        self.free.state_diffs(&other.free, out);
        tag_field(out, s, "free");

        let s = out.len();
        self.fresh.state_diffs(&other.fresh, out);
        tag_field(out, s, "fresh");

        let s = out.len();
        self.used.state_diffs(&other.used, out);
        tag_field(out, s, "used");

        let s = out.len();
        self.peak.state_diffs(&other.peak, out);
        tag_field(out, s, "peak");

        let s = out.len();
        seq_diffs(
            lens,
            |i| self.was_freed(sb + i),
            |i| other.was_freed(ob + i),
            out,
        );
        tag_field(out, s, "ever_freed");

        let s = out.len();
        seq_diffs(
            lens,
            |i| self.meta[i as usize].addr,
            |i| other.meta[i as usize].addr,
            out,
        );
        tag_field(out, s, "addrs");

        let s = out.len();
        seq_diffs(
            lens,
            |i| self.free_at(sb + i),
            |i| other.free_at(ob + i),
            out,
        );
        tag_field(out, s, "free_at");

        let s = out.len();
        self.limit.state_diffs(&other.limit, out);
        tag_field(out, s, "limit");
    }

    /// Like [`StateEq::state_hash`], hashing each slot with `slot_hash` in the exact slice order.
    pub fn state_hash_with(
        &self,
        h: &mut StateHasher,
        mut slot_hash: impl FnMut(&T, &mut StateHasher),
    ) {
        let n = self.store.len() as u32;
        match &self.gone {
            Some(g) => g.state_hash(h),
            None => seq_hash(self.base, h, |_| 0u32),
        }
        h.word(self.store.len() as u64);
        for item in &self.store {
            slot_hash(item, h);
        }
        self.free.state_hash(h);
        self.fresh.state_hash(h);
        self.used.state_hash(h);
        self.peak.state_hash(h);
        seq_hash(n, h, |i| self.meta[i as usize].ever_freed);
        seq_hash(n, h, |i| self.meta[i as usize].addr);
        seq_hash(n, h, |i| self.meta[i as usize].free_at);
        self.limit.state_hash(h);
    }
}

/// The sync test's comparison and the golden hashes' (`crate::state_eq`) of a pool: where its
/// slots start, the slots in order, the lists and counts, then each slot's freed mark,
/// address and place on the free list.
impl<T: StateEq, const K: u8> StateEq for Pool<T, K> {
    fn state_diff(&self, other: &Self) -> Option<Diff> {
        self.state_diff_with(other, StateEq::state_diff)
    }

    fn state_diffs(&self, other: &Self, out: &mut Vec<Diff>) {
        self.state_diffs_with(other, out, StateEq::state_diffs);
    }

    fn state_hash(&self, h: &mut StateHasher) {
        self.state_hash_with(h, StateEq::state_hash);
    }
}

/// Maximum number of rollback-truncated buffers retained inline per [`RecyclingPool`].
const RECYCLING_POOL_SPARES: usize = 32;

/// A [`Pool`] whose inner elements own heap buffers (such as `Vec<u8>`), retaining elements
/// truncated by rollback [`Clone::clone_from`] in inline non-state `spares` so replaying pool
/// growth after a rollback (including the very first shrinking restore on a freshly cloned
/// state) reuses existing heap allocations with zero allocator calls and without changing
/// modeled slot order or [`StateEq`] hashes/diffs.
#[derive(Debug)]
pub struct RecyclingPool<T, const K: u8 = 0> {
    pool: Pool<T, K>,
    spares: [Option<T>; RECYCLING_POOL_SPARES],
    spare_len: usize,
}

impl<T, const K: u8> Default for RecyclingPool<T, K> {
    fn default() -> Self {
        Self {
            pool: Pool::default(),
            spares: [const { None }; RECYCLING_POOL_SPARES],
            spare_len: 0,
        }
    }
}

impl<T: Clone, const K: u8> Clone for RecyclingPool<T, K> {
    #[inline]
    fn clone(&self) -> Self {
        Self {
            pool: self.pool.clone(),
            spares: [const { None }; RECYCLING_POOL_SPARES],
            spare_len: 0,
        }
    }

    #[inline]
    fn clone_from(&mut self, other: &Self) {
        let keep = other.pool.store.len();
        if self.pool.store.len() > keep {
            for item in self.pool.store.drain(keep..) {
                if self.spare_len < RECYCLING_POOL_SPARES {
                    self.spares[self.spare_len] = Some(item);
                    self.spare_len += 1;
                }
            }
        } else if self.pool.store.len() < keep {
            while self.pool.store.len() < keep && self.spare_len > 0 {
                self.spare_len -= 1;
                if let Some(spare) = self.spares[self.spare_len].take() {
                    self.pool.store.push(spare);
                }
            }
        }
        self.pool.clone_from(&other.pool);
    }
}

impl<T, const K: u8> std::ops::Deref for RecyclingPool<T, K> {
    type Target = Pool<T, K>;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.pool
    }
}

impl<T, const K: u8> std::ops::Index<u32> for RecyclingPool<T, K> {
    type Output = T;

    #[inline]
    fn index(&self, slot: u32) -> &T {
        &self.pool[slot]
    }
}

impl<T, const K: u8> std::ops::IndexMut<u32> for RecyclingPool<T, K> {
    #[inline]
    fn index_mut(&mut self, slot: u32) -> &mut T {
        &mut self.pool[slot]
    }
}

impl<T, const K: u8> RecyclingPool<T, K> {
    pub fn alloc(&mut self, value: T) -> u32 {
        self.pool.alloc(value)
    }

    /// Reuses either a free pool slot's storage or a rollback-harvested spare via `reuse`,
    /// calling `make` only when neither is available.
    pub fn alloc_reuse(&mut self, mut reuse: impl FnMut(&mut T), make: impl FnOnce() -> T) -> u32 {
        self.pool.check_limit();
        let addr = Pool::<T, K>::model_alloc();
        let slot = match self.pool.take(addr) {
            Some(slot) => {
                let idx = (slot - self.pool.base) as usize;
                reuse(&mut self.pool.store[idx]);
                slot
            }
            None => {
                let value = if self.spare_len > 0 {
                    self.spare_len -= 1;
                    let mut spare = self.spares[self.spare_len].take().unwrap();
                    reuse(&mut spare);
                    spare
                } else {
                    make()
                };
                self.pool.push(value)
            }
        };
        self.pool.count_alloc(slot, addr);
        slot
    }

    pub fn free(&mut self, slot: u32) {
        self.pool.free(slot);
    }

    pub fn retire(&mut self) {
        self.pool.retire();
    }
}

impl<T: StateEq, const K: u8> StateEq for RecyclingPool<T, K> {
    fn state_diff(&self, other: &Self) -> Option<Diff> {
        self.pool.state_diff(&other.pool)
    }

    fn state_diffs(&self, other: &Self, out: &mut Vec<Diff>) {
        self.pool.state_diffs(&other.pool, out);
    }

    fn state_hash(&self, h: &mut StateHasher) {
        self.pool.state_hash(h);
    }
}

#[cfg(test)]
mod tests {
    use super::Pool;
    use crate::state_eq::StateEq;

    #[test]
    fn fresh_slots_come_after_the_free_list_and_off_it() {
        let mut p: Pool<u32> = Pool::default();
        let (a, b, f0, f1) = (p.alloc(1), p.alloc(2), p.alloc(10), p.alloc(11));
        // A captured state: `a` and `b` freed (`a` the head), `f0` then `f1` the heap's next.
        p.free_fresh(f1);
        p.free_fresh(f0);
        p.free(b);
        p.free(a);
        assert!(p.is_free(f0) && p.is_free(f1));
        assert_eq!(p.iter().count(), 0);
        assert_eq!(p.free_head(), Some(a));
        assert_eq!(p.alloc_stale(0), a);
        assert_eq!(p.alloc_stale(0), b);
        // The free list is empty, as the original's `freehead` is null: the fresh slots aren't
        // its head, but the next allocations take them, contents kept, in order.
        assert_eq!(p.free_head(), None);
        assert_eq!(p.alloc_stale(0), f0);
        assert_eq!(p[f0], 10);
        p.free(a);
        assert_eq!(p.free_head(), Some(a));
        assert_eq!(p.alloc(5), a);
        assert_eq!(p.alloc(6), f1);
        assert_eq!(p[f1], 6);
        assert_eq!(p.alloc(7), 4);
        assert_eq!(p.used(), 5);
    }

    #[test]
    fn a_class_objects_slot_is_reused_whatever_its_address() {
        let mut p: Pool<u32> = Pool::default();
        let a = p.alloc_at(0x8000_1000, 1);
        let b = p.alloc_at(0x8000_2000, 2);
        p.free(a);
        p.free(b);
        // The pieces hand out 0x1000 again, then one neither slot had: the slots last in,
        // first out, each taking its new object's address.
        assert_eq!(p.reused_at(0x8000_1000), Some(b));
        assert_eq!(p.alloc_at(0x8000_1000, 3), b);
        assert_eq!(p.alloc_at(0x8000_3000, 4), a);
        assert_eq!((p.addr(a), p.addr(b)), (0x8000_3000, 0x8000_1000));
        assert_eq!((p.len(), p.used()), (2, 2));
        let mut q: Pool<u32> = Pool::default();
        p.free(a);
        q.restore_from(&p);
        assert_eq!(q.alloc_at(0x8000_5000, 7), a);
    }

    #[test]
    fn a_pool_the_model_follows_takes_the_slot_at_its_address() {
        // Where the free list and the model's part, the slot freed at the address.
        let mut p: Pool<u32, { super::kind(super::heap::Kind::Item) }> = Pool::default();
        let (a, b) = (p.alloc(1), p.alloc(2));
        p.set_addr(a, 0x8000_1000);
        p.set_addr(b, 0x8000_2000);
        p.free(a);
        p.free(b);
        assert_eq!(p.reused_at(0x8000_2000), Some(b));
        assert_eq!(p.reused_at(0x8000_1000), Some(a));
        assert_eq!(p.reused_at(0x8000_3000), None);
        // Without an address (the model off), last in, first out.
        assert_eq!(p.reused_at(0), Some(b));
    }

    #[test]
    fn a_pool_made_anew_starts_past_its_last_slots() {
        let mut p: Pool<Vec<u32>> = Pool::default();
        let a = p.alloc_at(0x8000_1000, vec![1]);
        let b = p.alloc_at(0x8000_2000, vec![2]);
        p.free(a);
        p.retire();
        // A handle to either names a scene before's slot: free, retired, nothing stored.
        assert!(p.is_retired(a) && p.is_retired(b) && p.is_free(b) && p.was_freed(b));
        assert_eq!((p.used(), p.free_head(), p.stored().len()), (0, None, 0));
        assert_eq!((p.get(a), p.get(b)), (None, None));
        assert_eq!((p.addr(a), p.addr(b)), (0x8000_1000, 0x8000_2000));
        assert_eq!(p.iter().count(), 0);
        // New objects take new slots, even at an old address.
        let c = p.alloc_at(0x8000_2000, vec![3]);
        assert_eq!((c, p.base(), p.len()), (2, 2, 3));
        assert_eq!(p[c], vec![3]);
        // A copy compares and hashes alike.
        let mut q: Pool<Vec<u32>> = Pool::default();
        q.clone_from(&p);
        assert!(q.state_diff(&p).is_none());
        let hash = |p: &Pool<Vec<u32>>| {
            let mut h = crate::state_eq::StateHasher::new();
            p.state_hash(&mut h);
            h.finish()
        };
        assert_eq!(hash(&q), hash(&p));
        q.retire();
        assert!(q.state_diff(&p).is_some() && hash(&q) != hash(&p));
    }

    #[test]
    #[should_panic(expected = "went with its scene's heap")]
    fn following_a_retired_handle_stops() {
        let mut p: Pool<u32> = Pool::default();
        let a = p.alloc_at(0x8000_1000, 1);
        p.retire();
        let _ = p[a];
    }

    #[test]
    fn the_history_keeps_every_address_a_slot_had() {
        super::keep_history();
        let mut p: Pool<u64> = Pool::default();
        let a = p.alloc_at(0x8000_1000, 1);
        p.free(a);
        assert_eq!(p.alloc_at(0x8000_2000, 2), a);
        assert!(p.had_addr(a, 0x8000_1000) && p.had_addr(a, 0x8000_2000));
        assert!(!p.had_addr(a, 0x8000_3000) && !p.had_addr(a, 0));
        assert_eq!(super::history::<u64>(a), [0x8000_1000, 0x8000_2000]);
    }

    #[test]
    fn the_number_limit_refuses_from_its_count_until_lifted() {
        let mut p: Pool<u32> = Pool::default();
        let (a, _) = (p.alloc(1), p.alloc(2));
        p.free(a);
        p.set_num_limit(p.peak());
        assert!(!p.at_limit());
        p.set_num_limit_flag(true);
        assert_eq!(p.try_alloc(3), Some(a));
        assert!(p.at_limit());
        assert_eq!(p.try_alloc(4), None);
        assert_eq!(p.try_alloc_stale(4), None);
        assert_eq!(p.used(), 2);
        p.set_num_limit_flag(false);
        assert_eq!(p.try_alloc(5), Some(2));
        // Back on with the old limit, now under the count.
        p.set_num_limit_flag(true);
        assert!(p.at_limit());
        let mut q: Pool<u32> = Pool::default();
        q.restore_from(&p);
        assert!(q.at_limit());
    }

    #[test]
    #[should_panic(expected = "number limit")]
    fn an_allocation_that_cant_take_the_null_stops_at_the_limit() {
        let mut p: Pool<u32> = Pool::default();
        p.set_num_limit(0);
        p.set_num_limit_flag(true);
        p.alloc(1);
    }

    #[test]
    fn retired_addresses_share_arc_and_elide_zero_history() {
        let hash = |p: &Pool<u32>| {
            let mut h = crate::state_eq::StateHasher::new();
            p.state_hash(&mut h);
            h.finish()
        };

        // Allocator model off (all addrs 0): `gone` stays `None` across retires while `base`
        // advances, `addr` returns 0, and `StateEq` compares and hashes identically to zeros.
        let mut p: Pool<u32> = Pool::default();
        let a = p.alloc(10);
        let b = p.alloc(20);
        p.retire();
        let c = p.alloc(30);
        p.retire();
        assert!(p.gone.is_none());
        assert_eq!(p.base(), 3);
        assert_eq!((p.addr(a), p.addr(b), p.addr(c)), (0, 0, 0));

        // Compare `None` representation against an explicit zero-filled `Some(Arc)` of same base.
        let mut explicit_zero = p.clone();
        assert!(explicit_zero.gone.is_none());
        explicit_zero.gone = Some(std::sync::Arc::new(vec![0, 0, 0]));
        assert!(p.state_diff(&explicit_zero).is_none());
        assert_eq!(hash(&p), hash(&explicit_zero));

        // Different zero-only retired bases still report a `.gone` length diff.
        let mut shorter = p.clone();
        let _ = shorter.alloc(40);
        shorter.retire();
        let diff = p.state_diff(&shorter).expect("different retired base");
        assert_eq!(diff.path(), ".gone");
        assert_ne!(hash(&p), hash(&shorter));

        // Transitioning from allocator-off (`None`) to allocator-on backfills the prior zeros.
        let d = p.alloc_at(0x8000_1234, 40);
        let e = p.alloc_at(0x8000_5678, 50);
        p.retire();
        assert_eq!(
            p.gone.as_deref().map(Vec::as_slice),
            Some(&[0, 0, 0, 0x8000_1234, 0x8000_5678][..])
        );
        assert_eq!(
            (p.addr(a), p.addr(b), p.addr(c), p.addr(d), p.addr(e)),
            (0, 0, 0, 0x8000_1234, 0x8000_5678)
        );

        // `clone` and `restore_from` share the `Arc` without deep-copying.
        let snap = p.clone();
        assert!(std::sync::Arc::ptr_eq(
            p.gone.as_ref().unwrap(),
            snap.gone.as_ref().unwrap()
        ));
        assert!(p.state_diff(&snap).is_none());
        assert_eq!(hash(&p), hash(&snap));

        // Retiring again triggers copy-on-write on `p` without mutating `snap`.
        let f = p.alloc_at(0x8000_9ABC, 60);
        p.retire();
        assert!(!std::sync::Arc::ptr_eq(
            p.gone.as_ref().unwrap(),
            snap.gone.as_ref().unwrap()
        ));
        assert_eq!(snap.base(), 5);
        assert_eq!(p.base(), 6);
        assert_eq!(p.addr(f), 0x8000_9ABC);

        // Restoring from `snap` re-shares `snap`'s `Arc` and restores bit-exact state.
        p.restore_from(&snap);
        assert!(std::sync::Arc::ptr_eq(
            p.gone.as_ref().unwrap(),
            snap.gone.as_ref().unwrap()
        ));
        assert!(p.state_diff(&snap).is_none());
        assert_eq!(hash(&p), hash(&snap));
    }

    #[test]
    fn state_diffs_reports_all_differences_without_masking_later_fields_or_slots() {
        #[derive(Clone, Default, melee_derive::StateEq)]
        struct Entry {
            flags: u32,
            pos_x: f32,
        }
        let mut a: Pool<Entry> = Pool::default();
        let s0 = a.alloc(Entry {
            flags: 1,
            pos_x: 10.0,
        });
        let s1 = a.alloc(Entry {
            flags: 2,
            pos_x: 20.0,
        });
        let mut b = a.clone();
        // Mutate an earlier "cosmetic-like" field AND a later "gameplay-like" field in both slots.
        b[s0].flags = 9;
        b[s0].pos_x = 11.0;
        b[s1].pos_x = 25.0;

        let mut diffs = Vec::new();
        a.state_diffs(&b, &mut diffs);
        let paths: Vec<String> = diffs.iter().map(|d| d.path()).collect();
        assert_eq!(
            paths,
            vec![".slots[0].flags", ".slots[0].pos_x", ".slots[1].pos_x"],
            "{paths:?}"
        );
    }

    #[test]
    fn hsd_niche_ids_and_opt_data_ref_sizes_and_state_eq_parity() {
        use super::{OptDataRef, UNKNOWN};
        use crate::hsd::{
            aobj::AObjId,
            dobj::DObjId,
            fobj::FObjId,
            id,
            jobj::JObjId,
            mobj::MObjId,
            pobj::PObjId,
            robj::{RObjId, RvalueId},
            tobj::TObjId,
        };
        use crate::state_eq::{StateEq, StateHasher};
        use melee_data::archive::{ArchiveId, DataRef};

        fn hash<S: StateEq>(s: &S) -> u64 {
            let mut h = StateHasher::new();
            s.state_hash(&mut h);
            h.finish()
        }

        assert_eq!(std::mem::size_of::<Option<JObjId>>(), 4);
        assert_eq!(std::mem::size_of::<Option<DObjId>>(), 4);
        assert_eq!(std::mem::size_of::<Option<AObjId>>(), 4);
        assert_eq!(std::mem::size_of::<Option<FObjId>>(), 4);
        assert_eq!(std::mem::size_of::<Option<PObjId>>(), 4);
        assert_eq!(std::mem::size_of::<Option<MObjId>>(), 4);
        assert_eq!(std::mem::size_of::<Option<TObjId>>(), 4);
        assert_eq!(std::mem::size_of::<Option<RObjId>>(), 4);
        assert_eq!(std::mem::size_of::<Option<RvalueId>>(), 4);
        assert_eq!(std::mem::size_of::<OptDataRef>(), 8);

        // Live, retired, DANGLING address, and UNKNOWN synthetic IDs all round-trip cleanly.
        for v in [0u32, 42, 0x8000_1234, UNKNOWN, UNKNOWN + 999] {
            let id = JObjId::new(v);
            assert_eq!(id.raw(), v);
            assert_eq!(format!("{id:?}"), format!("JObjId({v})"));
            #[derive(melee_derive::StateEq)]
            struct PlainJObjId(u32);
            assert_eq!(hash(&id), hash(&PlainJObjId(v)));
            assert_eq!(hash(&Some(id)), hash(&Some(PlainJObjId(v))));
        }

        // OptDataRef round-trips STACK (u16::MAX), ADDRESS (u16::MAX - 1), regular refs, and None
        // with identical StateEq hashes and diff paths as Option<DataRef>.
        let cases = [
            None,
            Some(DataRef {
                archive: ArchiveId(0),
                offset: 0,
            }),
            Some(id::stack_key(0x8001_2340)),
            Some(id::address_key(0x8040_0000)),
        ];
        for c in cases {
            let compact = OptDataRef::from_option(c);
            assert_eq!(compact.get(), c);
            assert_eq!(hash(&compact), hash(&c));
        }
        let d_compact = OptDataRef::from_option(cases[2])
            .state_diff(&OptDataRef::from_option(cases[3]))
            .unwrap();
        let d_plain = cases[2].state_diff(&cases[3]).unwrap();
        assert_eq!(d_compact.path(), d_plain.path());
    }

    #[test]
    fn match_slot_capacities_preserves_larger_buffer_when_largest_need_must_grow() {
        for (dst_caps, src_lens) in [([16usize, 4], [32usize, 8]), ([4, 0], [8, 4])] {
            let mut dst: Vec<Vec<u32>> = dst_caps.into_iter().map(Vec::with_capacity).collect();
            let src: Vec<Vec<u32>> = src_lens.into_iter().map(|n| vec![7u32; n]).collect();
            let big_ptr = dst[0].as_ptr();
            let mut spares: Vec<Vec<u32>> = Vec::new();
            super::match_slot_capacities(&mut dst, &src, &mut spares, |v| v, Vec::len);
            // Slot 0 must grow anyway, so it must swap with the smaller buffer first and leave
            // the larger existing buffer (`big_ptr`) untouched in slot 1.
            assert_eq!(dst[1].as_ptr(), big_ptr);
            assert!(dst[1].capacity() >= src[1].len());
        }
    }

    #[test]
    fn match_slot_capacities_does_not_steal_non_fitting_spare_from_smaller_slot() {
        let mut dst: Vec<Vec<u32>> = vec![Vec::with_capacity(16), Vec::with_capacity(4)];
        let src: Vec<Vec<u32>> = vec![vec![1u32; 32], vec![2u32; 17]];
        let spare: Vec<u32> = Vec::with_capacity(18);
        let spare_ptr = spare.as_ptr();
        let mut spares = vec![spare];
        super::match_slot_capacities(&mut dst, &src, &mut spares, |v| v, Vec::len);
        // Slot 0 (need 32) cannot fit in spare (cap 18) and will grow anyway, so it must leave
        // the cap-18 spare intact for slot 1 (need 17), saving one heap allocation.
        assert_eq!(dst[1].as_ptr(), spare_ptr);
        assert!(dst[1].capacity() >= src[1].len());
    }

    #[test]
    fn match_slot_capacities_reuses_buffers_past_64_slots() {
        let mut dst: Vec<Vec<u32>> = (0..65).map(|_| Vec::new()).collect();
        dst[0] = Vec::with_capacity(1);
        dst[64] = Vec::with_capacity(2);
        let ptr_1 = dst[0].as_ptr();
        let ptr_2 = dst[64].as_ptr();
        let mut src: Vec<Vec<u32>> = (0..65).map(|_| Vec::new()).collect();
        src[0] = vec![10, 20];
        src[64] = vec![30];
        let mut spares: Vec<Vec<u32>> = Vec::new();
        super::match_slot_capacities(&mut dst, &src, &mut spares, |v| v, Vec::len);
        assert_eq!(dst[0].as_ptr(), ptr_2);
        assert_eq!(dst[64].as_ptr(), ptr_1);
        assert!(dst[0].capacity() >= src[0].len());
        assert!(dst[64].capacity() >= src[64].len());
    }

    #[test]
    fn match_slot_capacities_reuses_buffers_when_destination_grows_with_spares() {
        // Destination starts with 1 slot of cap 8, 1 spare of cap 4, and grows to match
        // source lengths [4, 8] via an empty placeholder slot before matching: must swap
        // cap 8 to slot 1 and cap 4 to slot 0 with zero reallocations.
        let mut dst: Vec<Vec<u32>> = Vec::with_capacity(2);
        dst.push(Vec::with_capacity(8));
        dst.push(Vec::new());
        let ptr_8 = dst[0].as_ptr();
        let spare_4: Vec<u32> = Vec::with_capacity(4);
        let ptr_4 = spare_4.as_ptr();
        let mut spares = vec![spare_4];
        let src = vec![vec![1u32; 4], vec![2u32; 8]];
        super::match_slot_capacities(&mut dst, &src, &mut spares, |v| v, Vec::len);
        assert_eq!(dst[0].as_ptr(), ptr_4);
        assert_eq!(dst[1].as_ptr(), ptr_8);
        assert!(dst[0].capacity() >= src[0].len());
        assert!(dst[1].capacity() >= src[1].len());
    }

    #[test]
    fn recycling_pool_reuses_truncated_buffers_across_rollback_growth() {
        let mut live: super::RecyclingPool<Vec<u8>> = super::RecyclingPool::default();
        let s0 = live.alloc(vec![1u8; 64]);
        let snap = live.clone();
        // Grow live with a new slot, capture its buffer pointer, then roll back via `clone_from`.
        let s1 = live.alloc_reuse(
            |b| {
                b.resize(128, 0);
                b.fill(0);
            },
            || vec![0u8; 128],
        );
        assert_eq!(s1, s0 + 1);
        let ptr_before = live[s1].as_ptr();
        live.clone_from(&snap);
        assert_eq!(live.len(), 1);
        // Replaying the growth must pop the harvested spare buffer with zero reallocation.
        let s1_replayed = live.alloc_reuse(
            |b| {
                b.resize(128, 0);
                b.fill(0);
            },
            || panic!("expected rollback spare reuse without allocating"),
        );
        assert_eq!(s1_replayed, s1);
        assert_eq!(live[s1_replayed].as_ptr(), ptr_before);
        assert!(live[s1_replayed].iter().all(|&b| b == 0));

        // Repeatedly alternating `clone_from` between 1-slot and 2-slot snapshots must reuse the
        // harvested spare buffer in place without allocating or growing `spares` unboundedly.
        // Also test starting from a freshly cloned 2-slot pool (where `spare_len == 0`) so the
        // very first shrinking restore harvests inline with zero spare-container allocation.
        let snap2 = live.clone();
        let mut fresh_two = snap2.clone();
        let fresh_ptr1 = fresh_two[s1].as_ptr();
        fresh_two.clone_from(&snap);
        assert_eq!(fresh_two.len(), 1);
        assert_eq!(fresh_two.spare_len, 1);
        fresh_two.clone_from(&snap2);
        assert_eq!(fresh_two.len(), 2);
        assert_eq!(fresh_two.spare_len, 0);
        assert_eq!(fresh_two[s1].as_ptr(), fresh_ptr1);

        for _ in 0..20 {
            live.clone_from(&snap);
            assert_eq!(live.len(), 1);
            assert!(live.spare_len <= 1);
            live.clone_from(&snap2);
            assert_eq!(live.len(), 2);
            assert_eq!(live.spare_len, 0);
            assert_eq!(live[s1].as_ptr(), ptr_before);
        }
    }

    #[test]
    fn match_slot_capacities_handles_no_donor_growth_without_disturbing_fitting_slots() {
        let mut dst: Vec<Vec<u32>> = (0..32).map(|_| Vec::with_capacity(4)).collect();
        dst.push(Vec::new()); // newly appended zero-capacity placeholder
        let ptrs: Vec<*const u32> = dst[..32].iter().map(Vec::as_ptr).collect();
        let mut src: Vec<Vec<u32>> = (0..32).map(|_| vec![1u32; 4]).collect();
        src.push(vec![2u32; 4]);
        let mut spares: Vec<Vec<u32>> = Vec::new();
        super::match_slot_capacities(&mut dst, &src, &mut spares, |v| v, Vec::len);
        // No fitting slot can accept a 0-cap buffer, so existing buffers must stay untouched.
        for (i, &p) in ptrs.iter().enumerate() {
            assert_eq!(dst[i].as_ptr(), p);
        }
        assert_eq!(dst[32].capacity(), 0);
    }
}
