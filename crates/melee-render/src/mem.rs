//! The address space the GPU reads from. In the original, display lists, vertex arrays,
//! textures and palettes live in main memory and GX names them by address. Here they live in
//! loaded archives (named by [`DataRef`]) and in images the presentation makes (EFB copies),
//! so each archive gets a range of addresses the first time something of it is drawn, and the
//! GPU's reads find their bytes through those ranges.
//!
//! The archives' ranges are 32 MB in all, less than a long session draws (Adventure's, by its
//! Corneria intro), so once the space is full, the ranges of the archives the frame being
//! built hasn't drawn go back: such an archive gets a new range when it's drawn again, and
//! what the renderers kept of the old range by address goes ([`Space::reclaimed_since`],
//! `Gpu::run`). Until the space first fills, every archive keeps the range it was given.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, RwLock};

use melee_data::archive::{ArchiveId, Archives, DataRef};

/// Where archives' ranges start: above main memory's 24 MB, below the 26-bit physical limit
/// the GPU's address registers keep.
const ARCHIVE_BASE: u32 = 0x0180_0000;
/// The end of the archives' ranges, where images the presentation makes start.
const DYNAMIC_BASE: u32 = 0x0380_0000;
/// The end of the address space the presentation manages (archives and dynamic images).
pub const DYNAMIC_END: u32 = 0x0400_0000;

/// An image the presentation makes, by what it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Dynamic {
    /// A shadow's texture, by the shadow's slot.
    Shadow(u32),
    /// Refraction's indirect map `n`.
    Refract(u8),
    /// Refraction's copy of the screen.
    RefractFrame,
    /// A magnifier bubble's copy of its fighter, by player.
    Magnifier(u8),
    /// Fountain of Dreams' reflection, the render its water shows.
    Reflection,
    /// One of Pokémon Stadium's screens' images, by its index (`ImageRef::Screen`).
    Screen(u8),
    /// One of the results screen's images, by its index
    /// (`melee_sim::game::gm::results_fighters::image_addr`).
    Results(u8),
    /// Camera Mode's snapshot's copy of the frame (`cmsnap_data`'s image).
    Snapshot,
    /// The single-player clear screen's copy of the frame (`lbl_80472D28.x30`), which its
    /// blur draws back.
    ClearCopy,
    /// `HSD_EraseRect`'s depth image: 4 by 4 texels of 0xFF.
    EraseDepth,
    /// Data of the executable the GPU reads, by its address there (the particles' texture
    /// coordinates).
    Dol(u32),
    /// One of the album's images, by its place in the state's list
    /// (`melee_sim::lb::snap_read::SnapRead::images`).
    Album(u8),
    /// One of the trophy fall's images, by `melee_sim::game::gm::endings::toy_fall::IMAGES`'
    /// index.
    ToyFall(u8),
    /// Classic's horde intro's copies of the frame.
    IntroHorde(u8),
    /// The movie player's planes (`MoviePlayer.unk_50`, `unk_54`, `unk_58`): luma, then the
    /// two chroma planes, as the last frame decoded them.
    Movie(u8),
}

/// The archives' addresses.
pub const ARCHIVES: std::ops::Range<u32> = ARCHIVE_BASE..DYNAMIC_BASE;

/// How many of the latest ranges given back [`Space::reclaimed_since`] can name.
const RECLAIM_LOG: usize = 1024;

/// An archive's range, by the archive.
struct Slot {
    start: u32,
    /// The last frame that drew something of it ([`Space::begin_frame`]).
    used: AtomicU32,
    /// Whether a copy from the EFB wrote into it: the copy lives at its addresses (in the
    /// renderers' memory, as in the console's), so the range stays.
    pinned: AtomicBool,
}

#[derive(Default)]
struct Ranges {
    /// Archives with a range: (start, end, archive), by start.
    archives: Vec<(u32, u32, ArchiveId)>,
    /// Each archive's range, by its id.
    slots: Vec<Option<Slot>>,
    next: u32,
    /// The frame being built.
    frame: u32,
    /// The latest ranges given back, (start, end), and how many went back in all.
    reclaimed: std::collections::VecDeque<(u32, u32)>,
    reclaims: u64,
    /// Images the presentation makes, by start.
    dynamic: Vec<DynImage>,
    next_dynamic: u32,
    /// Monotonic token assigned to each fresh [`DynImage`] allocation so caches notice
    /// reclamation even if the same address is reused.
    next_residency: u64,
    /// Images whose bytes start as what their block held (the results screen's): the
    /// leftovers last written into each, and whether a copy has written it since.
    seeds: Vec<(Dynamic, Seed, bool)>,
}

/// An image the presentation makes: where, its size, what it is, its bytes, its residency
/// token, the last copied `(width, height, format)` (when tracked so live aspect switches keep
/// sampling the retained EFB copy until the next copy arrives), and the last frame that drew or
/// wrote it.
struct DynImage {
    start: u32,
    size: u32,
    what: Dynamic,
    residency: u64,
    copied_dims: Option<(u16, u16, u32)>,
    bytes: Vec<u8>,
    used: AtomicU32,
}

impl Ranges {
    /// Notes `start..end` given back, for the renderers to forget ([`Space::reclaimed_since`]).
    fn log_reclaimed(&mut self, start: u32, end: u32) {
        if self.reclaimed.len() == RECLAIM_LOG {
            self.reclaimed.pop_front();
        }
        self.reclaimed.push_back((start, end));
        self.reclaims += 1;
    }

    /// Gives back the images the frame being built hasn't used, but those that start as their
    /// block's leftovers (`seeds`, the results screen's).
    fn reclaim_dynamic(&mut self) {
        let frame = self.frame;
        let mut gone = Vec::new();
        let seeds = &self.seeds;
        self.dynamic.retain(|d| {
            let keep =
                d.used.load(Ordering::Relaxed) == frame || seeds.iter().any(|s| s.0 == d.what);
            if !keep {
                gone.push((d.start, d.start + d.size));
            }
            keep
        });
        for (start, end) in gone {
            self.log_reclaimed(start, end);
        }
    }

    /// The lowest start of a gap between the images that holds `len` bytes, spaced from the
    /// image below as a new one is.
    fn first_fit_dynamic(&self, len: u32) -> Option<u32> {
        let mut at = DYNAMIC_BASE;
        for d in &self.dynamic {
            if u64::from(at) + u64::from(len) <= u64::from(d.start) {
                return Some(at);
            }
            at = at.max((d.start + d.size + 0x3F) & !0x1F);
        }
        (u64::from(at) + u64::from(len) <= u64::from(DYNAMIC_END)).then_some(at)
    }

    /// Gives back the ranges of the archives the frame being built hasn't drawn, but those a
    /// copy went into, and moves the next range down to just past the highest kept.
    fn reclaim(&mut self) {
        let frame = self.frame;
        let Ranges {
            archives,
            slots,
            reclaimed,
            reclaims,
            ..
        } = self;
        archives.retain(|&(start, end, archive)| {
            let i = usize::from(archive.0);
            let Some(slot) = slots[i].as_ref() else {
                return true;
            };
            if slot.used.load(Ordering::Relaxed) == frame || slot.pinned.load(Ordering::Relaxed) {
                return true;
            }
            slots[i] = None;
            if reclaimed.len() == RECLAIM_LOG {
                reclaimed.pop_front();
            }
            reclaimed.push_back((start, end));
            *reclaims += 1;
            false
        });
        self.next = self
            .archives
            .iter()
            .map(|a| (a.1 + 0x3F) & !0x1F)
            .max()
            .unwrap_or(ARCHIVE_BASE);
    }

    /// Last-resort reclaim when the 32 MB archive space is filled with stale pinned archives from
    /// earlier stages/scenes: evicts pinned archives not used this frame (oldest first) until a
    /// gap of `len` bytes opens, returning their reclaimed `(start, end)` spans so any overlay
    /// bytes at those addresses can be purged too.
    fn reclaim_stale_pinned(&mut self, len: u32) -> Vec<(u32, u32)> {
        let frame = self.frame;
        let mut stale: Vec<(u32, ArchiveId)> = self
            .archives
            .iter()
            .filter_map(|&(_, _, archive)| {
                let slot = self.slots[usize::from(archive.0)].as_ref()?;
                let used = slot.used.load(Ordering::Relaxed);
                (slot.pinned.load(Ordering::Relaxed) && used != frame).then_some((used, archive))
            })
            .collect();
        stale.sort_by_key(|&(used, _)| used);
        let mut evicted = Vec::new();
        for (_, archive) in stale {
            if let Some(pos) = self.archives.iter().position(|a| a.2 == archive) {
                let (start, end, _) = self.archives.remove(pos);
                self.slots[usize::from(archive.0)] = None;
                self.log_reclaimed(start, end);
                evicted.push((start, end));
                if self.first_fit(len).is_some() {
                    break;
                }
            }
        }
        if !evicted.is_empty() {
            self.next = self
                .archives
                .iter()
                .map(|a| (a.1 + 0x3F) & !0x1F)
                .max()
                .unwrap_or(ARCHIVE_BASE);
        }
        evicted
    }

    /// The lowest start of a gap between the ranges that holds `len` bytes, spaced from the
    /// range below as a new range is.
    fn first_fit(&self, len: u32) -> Option<u32> {
        let mut at = ARCHIVE_BASE;
        for &(start, end, _) in &self.archives {
            if u64::from(at) + u64::from(len) <= u64::from(start) {
                return Some(at);
            }
            at = at.max((end + 0x3F) & !0x1F);
        }
        (u64::from(at) + u64::from(len) <= u64::from(DYNAMIC_BASE)).then_some(at)
    }
}

/// What an image's block held when the game took it.
type Seed = std::sync::Arc<melee_sim::game::gm::results_fighters::ImageLeftovers>;

/// A display list `lbRefract_PObjLoad` rewrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Patch {
    pub list: DataRef,
    pub len: u32,
    pub stride: u8,
    pub pos: u8,
    pub tex: u8,
}

/// The GPU's view of memory.
///
/// Shared with the thread that runs a piped frame's stream (`Frames::frame_piped`) while the
/// game thread builds it, so what changes is behind locks.
pub struct Space {
    ranges: RwLock<Ranges>,
    /// Display lists the game rewrote in place (refraction's matrix indices): each list, its
    /// length, and the vertex stride and the offsets of the two indices, as
    /// `PObjs::refract_patches` holds them, in order ([`Space::set_patches`]).
    patches: Vec<Patch>,
    /// The longest of them, and the archives they're in.
    patch_len: u32,
    patched_archives: Vec<ArchiveId>,
    /// The executable's sections at their physical addresses (`main.dol`, its static data
    /// such as the default font's glyphs).
    dol: Vec<(u32, Vec<u8>)>,
    /// Bytes copies from the EFB wrote over loaded data, by address.
    overlay: Mutex<Vec<(u32, Vec<u8>)>>,
    /// Whether `overlay` has ever held any, so reads skip its lock until it has.
    overlaid: AtomicBool,
    /// Monotonic counter bumped whenever visible memory bytes change (writes, reclaims,
    /// overlay mutations, display-list patches, or DOL loads).
    write_gen: AtomicU64,
    /// Lock-free mirror of `ranges.reclaims`, updated under `ranges` write lock before release.
    reclaims: AtomicU64,
    /// Lock-free mirror of `ranges.frame`, updated in [`Space::begin_frame`].
    frame: AtomicU32,
    /// Unique per-`Space` identity for per-frame archive-base caches.
    id: u64,
}

/// Per-`Space` generation prefix so two distinct `Space` instances never share a `write_gen` value.
static NEXT_SPACE_GEN: AtomicU64 = AtomicU64::new(1);

impl Default for Space {
    fn default() -> Self {
        let id = NEXT_SPACE_GEN.fetch_add(1, Ordering::Relaxed);
        Space {
            ranges: RwLock::new(Ranges {
                next: ARCHIVE_BASE,
                next_dynamic: DYNAMIC_BASE,
                ..Ranges::default()
            }),
            patches: Default::default(),
            patch_len: 0,
            patched_archives: Vec::new(),
            dol: Vec::new(),
            overlay: Mutex::new(Vec::new()),
            overlaid: AtomicBool::new(false),
            write_gen: AtomicU64::new(id << 36),
            reclaims: AtomicU64::new(0),
            frame: AtomicU32::new(0),
            id,
        }
    }
}

impl Space {
    /// Monotonic counter bumped whenever bytes visible through [`Space`] may have changed.
    pub fn write_gen(&self) -> u64 {
        self.write_gen.load(Ordering::Acquire)
    }

    /// The display lists the game rewrote, which reads see rewritten and views leave out.
    pub fn set_patches(&mut self, mut patches: Vec<Patch>) {
        patches.sort_by_key(|p| (p.list, p.len));
        patches.dedup();
        self.patch_len = patches.iter().map(|p| p.len).max().unwrap_or(0);
        self.patched_archives = patches.iter().map(|p| p.list.archive).collect();
        self.patched_archives.dedup();
        self.patches = patches;
        self.write_gen.fetch_add(1, Ordering::Release);
    }

    /// Whether a rewritten display list lies over any of the bytes from `at` to `end` in
    /// `archive` (by offset): found among the lists in order, from the first that could reach
    /// `at`.
    fn patched(&self, archive: ArchiveId, at: u32, end: u64) -> bool {
        if !self.patched_archives.contains(&archive) {
            return false;
        }
        let ps = &self.patches;
        let from = at.saturating_sub(self.patch_len);
        let first = ps.partition_point(|p| (p.list.archive, p.list.offset) < (archive, from));
        ps[first..]
            .iter()
            .take_while(|p| p.list.archive == archive && u64::from(p.list.offset) < end)
            .any(|p| u64::from(p.list.offset) + u64::from(p.len) > u64::from(at))
    }

    /// Starts building a frame: the archives `keep` names (those whose addresses HSD's caches
    /// hold from the frames before, `prev_array`'s) count as drawn in it.
    pub fn begin_frame(&self, keep: &[Option<ArchiveId>]) {
        let mut ranges = self.ranges.write().unwrap();
        ranges.frame = ranges.frame.wrapping_add(1);
        let frame = ranges.frame;
        self.frame.store(frame, Ordering::Release);
        for a in keep.iter().flatten() {
            if let Some(Some(slot)) = ranges.slots.get_mut(usize::from(a.0)) {
                slot.used.store(frame, Ordering::Relaxed);
            }
        }
    }

    /// Lock-free `(space_id, frame, reclaims)` stamp for per-frame archive-base caches.
    #[inline]
    pub fn archive_epoch(&self) -> (u64, u32, u64) {
        (
            self.id,
            self.frame.load(Ordering::Acquire),
            self.reclaims.load(Ordering::Acquire),
        )
    }

    /// The address of a place in an archive, giving the archive its range if it has none.
    pub fn addr(&self, data: &Archives, r: DataRef) -> u32 {
        {
            let ranges = self.ranges.read().unwrap();
            if let Some(Some(slot)) = ranges.slots.get(usize::from(r.archive.0)) {
                slot.used.store(ranges.frame, Ordering::Relaxed);
                return slot.start + r.offset;
            }
        }
        let mut ranges = self.ranges.write().unwrap();
        let frame = ranges.frame;
        if let Some(Some(slot)) = ranges.slots.get(usize::from(r.archive.0)) {
            slot.used.store(frame, Ordering::Relaxed);
            return slot.start + r.offset;
        }
        let len = data.get(r.archive).data().len() as u32;
        let reclaims_before = ranges.reclaims;
        let start = match ranges.next.checked_add(len) {
            Some(end) if end <= DYNAMIC_BASE => ranges.next,
            _ => {
                ranges.reclaim();
                if let Some(at) = ranges.first_fit(len) {
                    at
                } else {
                    let evicted = ranges.reclaim_stale_pinned(len);
                    if !evicted.is_empty() && self.overlaid.load(Ordering::Acquire) {
                        let mut o = self.overlay.lock().unwrap();
                        o.retain(|(a, b)| {
                            !evicted.iter().any(|&(s, e)| {
                                u64::from(*a) < u64::from(e)
                                    && u64::from(*a) + b.len() as u64 > u64::from(s)
                            })
                        });
                        if o.is_empty() {
                            self.overlaid.store(false, Ordering::Release);
                        }
                    }
                    ranges.first_fit(len).unwrap_or_else(|| {
                        panic!(
                            "the archives' address space is full: the frame draws more archives \
                             than its {} MB hold",
                            (DYNAMIC_BASE - ARCHIVE_BASE) >> 20
                        )
                    })
                }
            }
        };
        let end = start + len;
        ranges.next = ranges.next.max((end + 0x3F) & !0x1F);
        let at = ranges.archives.partition_point(|a| a.0 < start);
        ranges.archives.insert(at, (start, end, r.archive));
        let i = usize::from(r.archive.0);
        if ranges.slots.len() <= i {
            ranges.slots.resize_with(i + 1, || None);
        }
        ranges.slots[i] = Some(Slot {
            start,
            used: AtomicU32::new(frame),
            pinned: AtomicBool::new(false),
        });
        if ranges.reclaims != reclaims_before {
            self.reclaims.store(ranges.reclaims, Ordering::Release);
            self.write_gen.fetch_add(1, Ordering::Release);
        }
        start + r.offset
    }

    /// How many ranges have gone back so far (lock-free).
    pub fn reclaims(&self) -> u64 {
        self.reclaims.load(Ordering::Acquire)
    }

    /// The ranges (start, end) that went back since there had been `seen` ([`Space::reclaims`]),
    /// whose addresses may now hold another archive's bytes; `None` when that's more than the
    /// space remembers, so everything kept by an archive's address must go.
    pub fn reclaimed_since(&self, seen: u64) -> Option<Vec<(u32, u32)>> {
        let ranges = self.ranges.read().unwrap();
        let n = usize::try_from(ranges.reclaims.checked_sub(seen)?).ok()?;
        let log = &ranges.reclaimed;
        (n <= log.len()).then(|| log.iter().skip(log.len() - n).copied().collect())
    }

    /// Where image `what` is (start, end), if it's been made ([`Space::dynamic`]).
    pub fn dynamic_span(&self, what: Dynamic) -> Option<(u32, u32)> {
        let ranges = self.ranges.read().unwrap();
        let d = ranges.dynamic.iter().find(|d| d.what == what)?;
        Some((d.start, d.start + d.size))
    }

    /// Keeps the range of the archive holding `phys`, if one does, for good: a copy from the
    /// EFB went there.
    pub fn pin_at(&self, phys: u32) {
        let phys = phys & 0x03FF_FFFF;
        let ranges = self.ranges.read().unwrap();
        let i = ranges.archives.partition_point(|a| a.0 <= phys);
        let Some(&(_, end, archive)) = i.checked_sub(1).and_then(|i| ranges.archives.get(i)) else {
            return;
        };
        if phys < end
            && let Some(Some(slot)) = ranges.slots.get(usize::from(archive.0))
        {
            slot.pinned.store(true, Ordering::Release);
        }
    }

    /// The address of an image the presentation makes, `size` bytes, making it the first
    /// time or when its size changes. Images take addresses upward from the space's start;
    /// once it's full, those the frame being built hasn't used go back (but those seeded with
    /// their block's leftovers), as do the old addresses of images made again larger, and the
    /// new image takes the lowest gap that holds it.
    pub fn dynamic(&self, what: Dynamic, size: u32) -> u32 {
        self.dynamic_residency(what, size).0
    }

    /// Like [`Self::dynamic`], also returning the allocation's residency token so content caches
    /// re-upload after a dynamic image is reclaimed and reallocated with zeroed bytes.
    pub fn dynamic_residency(&self, what: Dynamic, size: u32) -> (u32, u64) {
        {
            let ranges = self.ranges.read().unwrap();
            if let Some(d) = ranges.dynamic.iter().find(|d| d.what == what)
                && d.size >= size
            {
                d.used.store(ranges.frame, Ordering::Relaxed);
                return (d.start, d.residency);
            }
        }
        let mut ranges = self.ranges.write().unwrap();
        let frame = ranges.frame;
        let reclaims_before = ranges.reclaims;
        if let Some(d) = ranges.dynamic.iter().find(|d| d.what == what) {
            if d.size >= size {
                d.used.store(frame, Ordering::Relaxed);
                return (d.start, d.residency);
            }
            let (start, end) = (d.start, d.start + d.size);
            ranges.dynamic.retain(|d| d.what != what);
            ranges.log_reclaimed(start, end);
        }
        let start = match ranges.next_dynamic.checked_add(size) {
            Some(end) if end <= DYNAMIC_END => ranges.next_dynamic,
            _ => {
                ranges.reclaim_dynamic();
                ranges
                    .first_fit_dynamic(size)
                    .unwrap_or_else(|| panic!("the images' address space is full"))
            }
        };
        ranges.next_dynamic = ranges.next_dynamic.max((start + size + 0x3F) & !0x1F);
        ranges.next_residency = ranges.next_residency.wrapping_add(1);
        let residency = ranges.next_residency;
        let at = ranges.dynamic.partition_point(|d| d.start < start);
        ranges.dynamic.insert(
            at,
            DynImage {
                start,
                size,
                what,
                residency,
                copied_dims: None,
                bytes: vec![0; size as usize],
                used: AtomicU32::new(frame),
            },
        );
        if ranges.reclaims != reclaims_before {
            self.reclaims.store(ranges.reclaims, Ordering::Release);
            self.write_gen.fetch_add(1, Ordering::Release);
        }
        (start, residency)
    }

    /// Like [`Self::dynamic`], also returning the last copied `(width, height, format)` recorded
    /// on `what` under a single lock acquisition.
    pub fn dynamic_with_dims(&self, what: Dynamic, size: u32) -> (u32, Option<(u16, u16, u32)>) {
        {
            let ranges = self.ranges.read().unwrap();
            if let Some(d) = ranges.dynamic.iter().find(|d| d.what == what)
                && d.size >= size
            {
                d.used.store(ranges.frame, Ordering::Relaxed);
                return (d.start, d.copied_dims);
            }
        }
        let (start, _) = self.dynamic_residency(what, size);
        (start, None)
    }

    /// Last `(width, height, format)` copied into `what`, if recorded.
    #[cfg(test)]
    pub fn dynamic_dims(&self, what: Dynamic) -> Option<(u16, u16, u32)> {
        let ranges = self.ranges.read().unwrap();
        ranges
            .dynamic
            .iter()
            .find(|d| d.what == what)
            .and_then(|d| d.copied_dims)
    }

    /// Records the `(width, height, format)` most recently copied into `what`.
    pub fn set_dynamic_dims(&self, what: Dynamic, width: u16, height: u16, format: u32) {
        let mut ranges = self.ranges.write().unwrap();
        if let Some(d) = ranges.dynamic.iter_mut().find(|d| d.what == what) {
            d.copied_dims = Some((width, height, format));
        }
    }

    /// Starts image `what` (at `at`) as `seed`'s bytes, unless it already started as them: a
    /// new block the game took for it.
    pub fn seed(&self, what: Dynamic, at: u32, seed: &Seed) {
        {
            let mut ranges = self.ranges.write().unwrap();
            if ranges
                .seeds
                .iter()
                .any(|s| s.0 == what && std::sync::Arc::ptr_eq(&s.1, seed))
            {
                return;
            }
            ranges.seeds.retain(|s| s.0 != what);
            ranges.seeds.push((what, seed.clone(), false));
        }
        self.write(at, &seed.bytes);
    }

    /// Marks image `what` copied into since its seed.
    pub fn seed_copied(&self, what: Dynamic) {
        for s in &mut self.ranges.write().unwrap().seeds {
            if s.0 == what {
                s.2 = true;
            }
        }
    }

    /// Whether image `what` still shows its seed's bytes and the game didn't know them all.
    pub fn seed_unknown(&self, what: Dynamic) -> bool {
        self.ranges
            .read()
            .unwrap()
            .seeds
            .iter()
            .any(|s| s.0 == what && !s.2 && !s.1.known)
    }

    /// Writes bytes the renderer copied back: into an image the presentation made, or over
    /// loaded data, which reads then see.
    pub fn write(&self, addr: u32, bytes: &[u8]) {
        let addr = addr & 0x03FF_FFFF;
        if addr < DYNAMIC_BASE {
            self.pin_at(addr);
            let mut o = self.overlay.lock().unwrap();
            o.retain(|(a, b)| {
                !(*a >= addr && *a as usize + b.len() <= addr as usize + bytes.len())
            });
            o.push((addr, bytes.to_vec()));
            self.overlaid.store(true, Ordering::Release);
            self.write_gen.fetch_add(1, Ordering::Release);
            return;
        }
        {
            let ranges = self.ranges.read().unwrap();
            let i = ranges.dynamic.partition_point(|d| d.start <= addr);
            let Some(d) = i
                .checked_sub(1)
                .and_then(|i| ranges.dynamic.get(i))
                .filter(|d| addr < d.start + d.size)
            else {
                return;
            };
            let at = (addr - d.start) as usize;
            let n = bytes.len().min(d.bytes.len() - at);
            if d.bytes[at..at + n] == bytes[..n] {
                d.used.store(ranges.frame, Ordering::Relaxed);
                return;
            }
        }
        let mut ranges = self.ranges.write().unwrap();
        let frame = ranges.frame;
        let mut changed = false;
        let i = ranges.dynamic.partition_point(|d| d.start <= addr);
        if let Some(d) = i
            .checked_sub(1)
            .and_then(|i| ranges.dynamic.get_mut(i))
            .filter(|d| addr < d.start + d.size)
        {
            let at = (addr - d.start) as usize;
            let n = bytes.len().min(d.bytes.len() - at);
            if d.bytes[at..at + n] != bytes[..n] {
                d.bytes[at..at + n].copy_from_slice(&bytes[..n]);
                changed = true;
            }
            d.used.store(frame, Ordering::Relaxed);
        }
        if changed {
            self.write_gen.fetch_add(1, Ordering::Release);
        }
    }

    /// Maps the executable's text and data sections (`main.dol`'s header: 18 file offsets,
    /// load addresses and sizes) where the console loads them.
    pub fn load_dol(&mut self, dol: &[u8]) {
        let word = |at: usize| u32::from_be_bytes(dol[at..at + 4].try_into().unwrap());
        self.dol.clear();
        for i in 0..18 {
            let (off, addr, size) = (word(4 * i) as usize, word(0x48 + 4 * i), word(0x90 + 4 * i));
            if size == 0 || off + size as usize > dol.len() {
                continue;
            }
            self.dol
                .push((addr & 0x01FF_FFFF, dol[off..off + size as usize].to_vec()));
        }
        self.write_gen.fetch_add(1, Ordering::Release);
    }

    /// The `len` bytes at an address in the executable's loaded sections, if they lie in one.
    pub fn dol_bytes(&self, addr: u32, len: usize) -> Option<&[u8]> {
        let phys = addr & 0x01FF_FFFF;
        self.dol.iter().find_map(|(start, bytes)| {
            let at = usize::try_from(phys.checked_sub(*start)?).ok()?;
            bytes.get(at..at.checked_add(len)?)
        })
    }

    /// The `len` bytes at a physical address in a loaded archive, where nothing lies over
    /// them (no copy from the EFB, no rewritten display list): what [`Space::read`] would
    /// copy out, without copying.
    pub fn view<'a>(&self, data: &'a Archives, phys: u32, len: usize) -> Option<&'a [u8]> {
        let phys = phys & 0x03FF_FFFF;
        if !(ARCHIVE_BASE..DYNAMIC_BASE).contains(&phys) {
            return None;
        }
        let (start, end, archive) = {
            let ranges = self.ranges.read().unwrap();
            let i = ranges.archives.partition_point(|a| a.0 <= phys);
            *ranges.archives.get(i.checked_sub(1)?)?
        };
        let hi = phys as u64 + len as u64;
        if hi > u64::from(end) {
            return None;
        }
        let bytes = data.get(archive).data();
        let at = (phys - start) as usize;
        let out = bytes.get(at..at + len)?;
        let over =
            |a: u32, n: usize| u64::from(a) < hi && u64::from(a) + n as u64 > u64::from(phys);
        if self.overlaid.load(Ordering::Acquire)
            && self
                .overlay
                .lock()
                .unwrap()
                .iter()
                .any(|(a, b)| over(*a, b.len()))
        {
            return None;
        }
        if self.patched(archive, at as u32, hi - u64::from(start)) {
            return None;
        }
        Some(out)
    }

    /// Where `len` bytes at a physical address are in a loaded archive, if they lie in one
    /// archive's range, and whether a copy from the EFB lies over any of them.
    pub fn locate(&self, phys: u32, len: u32) -> Option<(DataRef, bool)> {
        self.locate_with_remaining(phys, len)
            .map(|(at, over, _)| (at, over))
    }

    /// [`Space::locate`], also returning how many bytes remain in the archive from `phys` to
    /// the archive's end (`end - phys`).
    pub fn locate_with_remaining(&self, phys: u32, len: u32) -> Option<(DataRef, bool, u32)> {
        let phys = phys & 0x03FF_FFFF;
        if !(ARCHIVE_BASE..DYNAMIC_BASE).contains(&phys) {
            return None;
        }
        let (start, end, archive) = {
            let ranges = self.ranges.read().unwrap();
            let i = ranges.archives.partition_point(|a| a.0 <= phys);
            *ranges.archives.get(i.checked_sub(1)?)?
        };
        let hi = u64::from(phys) + u64::from(len);
        if hi > u64::from(end) {
            return None;
        }
        let over = self.overlaps_overlay(phys, len);
        let at = DataRef {
            archive,
            offset: phys - start,
        };
        Some((at, over, end - phys))
    }

    /// Whether a copy from the EFB overlay overlaps `[phys, phys + len)`.
    pub fn overlaps_overlay(&self, phys: u32, len: u32) -> bool {
        if !self.overlaid.load(Ordering::Acquire) {
            return false;
        }
        let phys = phys & 0x03FF_FFFF;
        let hi = u64::from(phys) + u64::from(len);
        self.overlay
            .lock()
            .unwrap()
            .iter()
            .any(|(a, b)| u64::from(*a) < hi && u64::from(*a) + b.len() as u64 > u64::from(phys))
    }

    /// Whether a copy from the EFB has ever written over loaded data, so that a view or a
    /// place may have something over it.
    pub fn overlaid(&self) -> bool {
        self.overlaid.load(Ordering::Acquire)
    }

    /// How the game rewrote display list `list`, if it did.
    pub fn patch(&self, list: DataRef) -> Option<Patch> {
        if !self.patched_archives.contains(&list.archive) {
            return None;
        }
        let i = self.patches.partition_point(|p| p.list < list);
        self.patches.get(i).filter(|p| p.list == list).copied()
    }

    fn apply_overlay(&self, phys: u32, out: &mut [u8]) {
        if self.overlaid.load(Ordering::Acquire) {
            let end = phys.saturating_add(out.len() as u32);
            for (a, b) in self.overlay.lock().unwrap().iter() {
                let b_end = a.saturating_add(b.len() as u32);
                let (lo, hi) = ((*a).max(phys), b_end.min(end));
                if lo < hi {
                    out[(lo - phys) as usize..(hi - phys) as usize]
                        .copy_from_slice(&b[(lo - a) as usize..(hi - a) as usize]);
                }
            }
        }
    }

    /// Reads what the GPU reads at a physical address: an archive's bytes (with the game's
    /// rewrites applied) or an image the presentation made; zeros elsewhere.
    pub fn read(&self, data: &Archives, phys: u32, out: &mut [u8]) {
        out.fill(0);
        let mut phys = phys & 0x03FF_FFFF;
        let mut rest = out;
        if phys < ARCHIVE_BASE && !rest.is_empty() {
            let n = rest.len().min((ARCHIVE_BASE - phys) as usize);
            let seg = &mut rest[..n];
            for (start, bytes) in &self.dol {
                let d_end = start.saturating_add(bytes.len() as u32);
                let seg_end = phys.saturating_add(n as u32);
                let (lo, hi) = ((*start).max(phys), d_end.min(seg_end));
                if lo < hi {
                    seg[(lo - phys) as usize..(hi - phys) as usize]
                        .copy_from_slice(&bytes[(lo - start) as usize..(hi - start) as usize]);
                }
            }
            self.apply_overlay(phys, seg);
            phys = phys.saturating_add(n as u32);
            rest = &mut rest[n..];
        }
        if phys < DYNAMIC_BASE && !rest.is_empty() {
            let n = rest.len().min((DYNAMIC_BASE - phys) as usize);
            let mut seg = &mut rest[..n];
            let mut cur = phys;
            while !seg.is_empty() {
                let next_entry = {
                    let ranges = self.ranges.read().unwrap();
                    let i = ranges.archives.partition_point(|a| a.0 <= cur);
                    if let Some(&entry) = i.checked_sub(1).and_then(|j| ranges.archives.get(j))
                        && cur < entry.1
                    {
                        Some(entry)
                    } else {
                        ranges.archives.get(i).copied()
                    }
                };
                let Some((start, end, archive)) = next_entry else {
                    break;
                };
                if cur < start {
                    let skip = seg.len().min((start - cur) as usize);
                    self.apply_overlay(cur, &mut seg[..skip]);
                    cur = cur.saturating_add(skip as u32);
                    seg = &mut seg[skip..];
                    continue;
                }
                let bytes = data.get(archive).data();
                let at = (cur - start) as usize;
                let avail = bytes.len().saturating_sub(at);
                let step = seg.len().min((end - cur) as usize);
                let copied = step.min(avail);
                seg[..copied].copy_from_slice(&bytes[at..at + copied]);
                self.apply_overlay(cur, &mut seg[..step]);
                // The game's rewrites of refracting shapes' display lists.
                if copied > 0 && self.patched_archives.contains(&archive) {
                    for p in &self.patches {
                        if p.list.archive != archive {
                            continue;
                        }
                        patch_display_list(bytes, p, at, &mut seg[..copied]);
                    }
                }
                cur = cur.saturating_add(step as u32);
                seg = &mut seg[step..];
            }
            if !seg.is_empty() {
                self.apply_overlay(cur, seg);
            }
            phys = phys.saturating_add(n as u32);
            rest = &mut rest[n..];
        }
        if phys >= DYNAMIC_BASE && !rest.is_empty() {
            let ranges = self.ranges.read().unwrap();
            let seg_end = phys.saturating_add(rest.len() as u32);
            for d in &ranges.dynamic {
                let d_end = d.start.saturating_add(d.size.min(d.bytes.len() as u32));
                let (lo, hi) = (d.start.max(phys), d_end.min(seg_end));
                if lo < hi {
                    rest[(lo - phys) as usize..(hi - phys) as usize].copy_from_slice(
                        &d.bytes[(lo - d.start) as usize..(hi - d.start) as usize],
                    );
                }
            }
        }
    }
}

/// Applies `lbRefract_PObjLoad`'s rewrite of the display list at `list` in `bytes` to `out`,
/// which holds `bytes[at..]`: in each primitive's vertices, the position-matrix index copied
/// over the texture-matrix index.
fn patch_display_list(bytes: &[u8], p: &Patch, at: usize, out: &mut [u8]) {
    let (stride, pos, tex) = (
        usize::from(p.stride),
        usize::from(p.pos),
        usize::from(p.tex),
    );
    let list = p.list.offset as usize;
    let end = (list + p.len as usize).min(bytes.len());
    if stride == 0 || at + out.len() <= list || end <= at {
        return;
    }
    // The original rewrites the list as it walks it, reading each vertex's position index
    // after the earlier vertices' rewrites; a vertex's two indices don't overlap another's.
    let mut q = list;
    while q < end {
        let op = bytes[q];
        q += 1;
        if op & 0xF8 == 0 || q + 2 > bytes.len() {
            break;
        }
        let count = usize::from(u16::from_be_bytes([bytes[q], bytes[q + 1]]));
        q += 2;
        for _ in 0..count {
            let (src, dst) = (q + pos, q + tex);
            if dst >= at && dst < at + out.len() && src < bytes.len() {
                out[dst - at] = bytes[src];
            }
            q += stride;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use melee_data::archive::Archive;

    /// Finding a rewritten list over a range finds what testing every list does.
    #[test]
    fn patched_finds_what_testing_every_list_does() {
        let mut x = 0x2545_F491_4F6C_DD1Du64;
        let mut next = |n: u32| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 16) as u32 % n
        };
        for _ in 0..200 {
            let patches: Vec<Patch> = (0..next(40))
                .map(|_| Patch {
                    list: DataRef {
                        archive: ArchiveId(next(4) as u16),
                        offset: next(4000),
                    },
                    len: next(300),
                    stride: 1,
                    pos: 0,
                    tex: 0,
                })
                .collect();
            let mut space = Space::default();
            space.set_patches(patches.clone());
            for _ in 0..500 {
                let archive = ArchiveId(next(5) as u16);
                let at = next(4500);
                let end = u64::from(at) + 1 + u64::from(next(400));
                let want = patches.iter().any(|p| {
                    p.list.archive == archive
                        && u64::from(p.list.offset) < end
                        && u64::from(p.list.offset) + u64::from(p.len) > u64::from(at)
                });
                assert_eq!(space.patched(archive, at, end), want);
            }
        }
    }

    /// Archives of `n` MB each, every byte of the `i`th `i`.
    fn archives(count: usize, mb: usize) -> Archives {
        let mut data = Archives::default();
        for i in 0..count {
            data.add(Archive::raw(&vec![i as u8; mb << 20]));
        }
        data
    }

    fn at(archive: usize, offset: u32) -> DataRef {
        DataRef {
            archive: ArchiveId(archive as u16),
            offset,
        }
    }

    /// A session drawing 100 archives of 1 MB, two or three a frame, three times the 32 MB the
    /// archives' ranges hold: ranges go back once the space is full, every address stays in
    /// the space, each frame's archives keep theirs through the frame and read as their own
    /// bytes, and until the space first fills, ranges are the ones it always gave.
    #[test]
    fn ranges_go_back_once_the_space_is_full() {
        let data = archives(100, 1);
        let space = Space::default();
        let mut first = Vec::new();
        for frame in 0..400usize {
            space.begin_frame(&[]);
            let drawn: Vec<usize> = [frame % 100, (frame * 7 + 3) % 100, (frame / 3) % 100]
                .into_iter()
                .take(2 + frame % 2)
                .collect();
            let mut starts = Vec::new();
            for &a in &drawn {
                let start = space.addr(&data, at(a, 0));
                if space.reclaims() == 0 && !first.iter().any(|f: &(usize, u32)| f.0 == a) {
                    first.push((a, start));
                }
                starts.push(start);
            }
            for (&a, &start) in drawn.iter().zip(&starts) {
                assert!(ARCHIVES.contains(&start) && start + (1 << 20) <= ARCHIVES.end);
                // The same range all frame long, and the archive's bytes there.
                assert_eq!(space.addr(&data, at(a, 0x1234)), start + 0x1234);
                let mut b = [0xEE; 8];
                space.read(&data, start + 0x8_0000, &mut b);
                assert_eq!(b, [a as u8; 8]);
                assert_eq!(space.view(&data, start, 16), Some(&[a as u8; 16][..]));
            }
            for (i, &x) in starts.iter().enumerate() {
                for (j, &y) in starts.iter().enumerate() {
                    assert!(
                        drawn[i] == drawn[j] || x.abs_diff(y) >= 1 << 20,
                        "frame {frame}: archives {} and {} overlap",
                        drawn[i],
                        drawn[j]
                    );
                }
            }
        }
        assert!(
            space.reclaims() > 100,
            "{} ranges went back",
            space.reclaims()
        );
        // The ranges given before the space filled: one after another, 32 bytes apart.
        first.sort_by_key(|f| f.1);
        for (i, f) in first.iter().enumerate() {
            assert_eq!(f.1, ARCHIVE_BASE + i as u32 * ((1 << 20) + 0x20));
        }
        assert_eq!(first.len(), 31);
    }

    /// Ranges given back are named by [`Space::reclaimed_since`] in order, and a range a copy
    /// wrote into, or one HSD's caches hold (`begin_frame`'s), stays.
    #[test]
    fn copied_and_kept_ranges_stay() {
        let data = archives(40, 1);
        let space = Space::default();
        space.begin_frame(&[]);
        let copied = space.addr(&data, at(0, 0));
        space.write(copied + 0x100, &[0xAB; 4]);
        let kept = space.addr(&data, at(1, 0));
        let mut gone = Vec::new();
        for a in 2..40 {
            space.begin_frame(&[Some(ArchiveId(1))]);
            let seen = space.reclaims();
            let start = space.addr(&data, at(a, 0));
            for (s, e) in space.reclaimed_since(seen).expect("the latest ranges") {
                assert!(s >= ARCHIVE_BASE && e <= DYNAMIC_BASE && e - s == 1 << 20);
                assert!(s != copied && s != kept);
                gone.push(s);
            }
            assert!(start != copied && start != kept);
        }
        assert!(!gone.is_empty());
        assert_eq!(space.reclaimed_since(0).map(|r| r.len()), Some(gone.len()));
        assert_eq!(space.addr(&data, at(0, 0)), copied);
        assert_eq!(space.addr(&data, at(1, 0)), kept);
        let mut b = [0; 4];
        space.read(&data, copied + 0x100, &mut b);
        assert_eq!(b, [0xAB; 4]);
    }

    /// A frame that draws more than the space holds stops by name.
    #[test]
    #[should_panic(expected = "the archives' address space is full")]
    fn a_frame_drawing_more_than_the_space_stops() {
        let data = archives(40, 1);
        let space = Space::default();
        space.begin_frame(&[]);
        for a in 0..40 {
            space.addr(&data, at(a, 0));
        }
    }

    /// Images the presentation makes go back once their space is full, but those the frame
    /// being built used: Sarah's Classic clear filled it by its trophy fall with its earlier
    /// stages' shadows, splash copies and clear screen copies, which no later frame draws.
    #[test]
    fn images_go_back_once_the_space_is_full() {
        let space = Space::default();
        let mb = 1 << 20;
        space.begin_frame(&[]);
        let old: Vec<u32> = (0..7)
            .map(|i| space.dynamic(Dynamic::Shadow(i), mb))
            .collect();
        space.write(old[6], &[7]);
        // A later frame keeps drawing one of them and wants two more.
        space.begin_frame(&[]);
        let seen = space.reclaims();
        let kept = space.dynamic(Dynamic::Shadow(6), mb);
        let a = space.dynamic(Dynamic::ToyFall(0), mb);
        let b = space.dynamic(Dynamic::ToyFall(1), mb);
        assert_eq!(kept, old[6]);
        // Neither fits above them: the six this frame didn't draw go back, and the two take
        // the lowest places.
        assert_eq!((a, b), (old[0], old[1]));
        let mut byte = [0];
        space.read(&archives(0, 1), kept, &mut byte);
        assert_eq!(byte, [7], "a kept image keeps its bytes");
        let gone = space.reclaimed_since(seen).expect("the ranges given back");
        assert_eq!(gone.len(), 6);
        assert!(gone.contains(&(old[0], old[0] + mb)));
        assert!(!gone.iter().any(|g| g.0 == kept));
    }

    /// When stale pinned archives from earlier scenes fill the 32 MB archive space, `Space::addr`
    /// reclaims the oldest pinned archives unused in the current frame and purges their overlay
    /// bytes instead of panicking.
    #[test]
    fn stale_pinned_archives_reclaim_when_space_fills() {
        let data = archives(35, 1);
        let space = Space::default();
        let mut addrs = Vec::new();
        for a in 0..31 {
            space.begin_frame(&[]);
            let start = space.addr(&data, at(a, 0));
            space.write(start + 0x100, &[a as u8; 4]);
            addrs.push(start);
        }
        assert!(space.overlaid());
        // A new frame draws a 32nd archive that cannot fit without reclaiming a stale pinned one.
        space.begin_frame(&[]);
        let seen = space.reclaims();
        let fresh = space.addr(&data, at(31, 0));
        assert!(ARCHIVES.contains(&fresh));
        let gone = space.reclaimed_since(seen).expect("reclaimed pinned range");
        assert!(
            gone.contains(&(addrs[0], addrs[0] + (1 << 20))),
            "oldest stale pinned archive should be reclaimed first"
        );
        // The reclaimed archive's overlay bytes must be purged so the new archive reads cleanly.
        let mut b = [0; 4];
        space.read(&data, fresh + 0x100, &mut b);
        assert_eq!(b, [31; 4]);
    }

    /// `write_gen` increments on archive overlay writes, dynamic image writes, and range
    /// reclaims (both archive and dynamic), while staying stable across reads, views, locates,
    /// and mapped `addr`/`dynamic` fast-path hits.
    #[test]
    fn write_gen_tracks_mutations_and_stays_stable_on_reads() {
        let data = archives(35, 1);
        let space = Space::default();
        space.begin_frame(&[]);
        let a0 = space.addr(&data, at(0, 0));
        let dyn_addr = space.dynamic(Dynamic::Shadow(0), 64);

        let g0 = space.write_gen();
        // Read-only operations and fast-path hits must not bump write_gen.
        let mut buf = [0u8; 16];
        space.read(&data, a0 + 0x10, &mut buf);
        assert_eq!(space.view(&data, a0 + 0x10, 16), Some(&[0u8; 16][..]));
        assert_eq!(
            space.locate_with_remaining(a0 + 0x10, 16),
            Some((at(0, 0x10), false, (1 << 20) - 0x10))
        );
        assert_eq!(space.addr(&data, at(0, 0x20)), a0 + 0x20);
        assert_eq!(space.dynamic(Dynamic::Shadow(0), 64), dyn_addr);
        assert_eq!(space.write_gen(), g0);

        // Dynamic image write bumps write_gen.
        space.write(dyn_addr, &[1, 2, 3, 4]);
        let g1 = space.write_gen();
        assert!(g1 > g0);

        // Archive overlay write bumps write_gen.
        space.write(a0 + 0x100, &[0xAB; 4]);
        let g2 = space.write_gen();
        assert!(g2 > g1);

        // Dynamic growth (which reclaims the old span) bumps write_gen.
        let _ = space.dynamic(Dynamic::Shadow(0), 128);
        let g3 = space.write_gen();
        assert!(g3 > g2);

        // Archive reclaim bumps write_gen.
        for a in 1..31 {
            space.begin_frame(&[]);
            space.addr(&data, at(a, 0));
        }
        let g_before_reclaim = space.write_gen();
        space.begin_frame(&[]);
        space.addr(&data, at(31, 0));
        assert!(space.reclaims() > 0);
        assert!(space.write_gen() > g_before_reclaim);
    }

    /// Rewriting identical bytes to a dynamic image takes the read-lock fast path without bumping
    /// `write_gen`, while writing different bytes updates memory and bumps `write_gen`.
    #[test]
    fn dynamic_write_identical_bytes_keeps_write_gen_unchanged() {
        let data = archives(0, 1);
        let space = Space::default();
        space.begin_frame(&[]);
        let addr = space.dynamic(Dynamic::EraseDepth, 64);

        let initial = [0xFFu8; 32];
        let g0 = space.write_gen();
        space.write(addr, &initial);
        let g1 = space.write_gen();
        assert!(g1 > g0, "first write of distinct bytes must bump write_gen");

        // Rewriting the exact same slice across frames must not bump `write_gen`, while still
        // updating `used` so the image is kept alive.
        space.begin_frame(&[]);
        space.write(addr, &initial);
        assert_eq!(
            space.write_gen(),
            g1,
            "identical dynamic write must not bump write_gen"
        );
        let mut readback = [0u8; 32];
        space.read(&data, addr, &mut readback);
        assert_eq!(readback, initial);

        // Writing changed bytes must update memory and bump `write_gen`.
        let updated = [0x5Au8; 32];
        space.write(addr, &updated);
        let g2 = space.write_gen();
        assert!(g2 > g1, "changed dynamic write must bump write_gen");
        space.read(&data, addr, &mut readback);
        assert_eq!(readback, updated);
    }

    #[test]
    fn dynamic_residency_changes_after_reclaim_even_at_same_address() {
        let space = Space::default();
        space.begin_frame(&[]);
        let (addr1, res1) = space.dynamic_residency(Dynamic::Movie(0), 64);
        assert_eq!(
            space.dynamic_residency(Dynamic::Movie(0), 64),
            (addr1, res1)
        );

        // Grow the dynamic allocation so the old one is reclaimed and replaced.
        space.begin_frame(&[]);
        let (_, res2) = space.dynamic_residency(Dynamic::Movie(0), 128);
        assert_ne!(
            res1, res2,
            "reallocated dynamic image must get a new residency token"
        );
    }

    #[test]
    fn dynamic_dims_persists_until_updated_or_reallocated() {
        let space = Space::default();
        space.begin_frame(&[]);
        let ptr = space.dynamic(Dynamic::Screen(1), 4096);
        assert_eq!(space.dynamic_dims(Dynamic::Screen(1)), None);
        space.set_dynamic_dims(Dynamic::Screen(1), 240, 208, 4);
        assert_eq!(space.dynamic_dims(Dynamic::Screen(1)), Some((240, 208, 4)));
        // Same or smaller allocation reuses address and retains recorded copy dimensions.
        assert_eq!(space.dynamic(Dynamic::Screen(1), 4096), ptr);
        assert_eq!(space.dynamic_dims(Dynamic::Screen(1)), Some((240, 208, 4)));
        // Growing past reserved size reallocates and clears stale dimensions.
        let _ = space.dynamic(Dynamic::Screen(1), 8192);
        assert_eq!(space.dynamic_dims(Dynamic::Screen(1)), None);
    }

    #[test]
    fn dol_reads_reflect_overlay_writes() {
        let mut space = Space::default();
        space.dol.push((0x0000_1000, vec![0xAA; 64]));
        let data = Archives::default();
        let mut out = [0u8; 16];
        space.read(&data, 0x0000_1000, &mut out);
        assert_eq!(out, [0xAA; 16]);

        space.write(0x0000_1004, &[0x11, 0x22, 0x33, 0x44]);
        space.read(&data, 0x0000_1000, &mut out);
        assert_eq!(&out[..4], &[0xAA; 4]);
        assert_eq!(&out[4..8], &[0x11, 0x22, 0x33, 0x44]);
        assert_eq!(&out[8..], &[0xAA; 8]);
    }

    #[test]
    fn cross_archive_boundary_read_includes_archive_bytes() {
        let mut data = Archives::default();
        let mut body = vec![0u8; 0x20];
        body[0] = 0x5A;
        body[1] = 0xA5;
        let mut file = vec![0u8; 0x20];
        file.extend_from_slice(&body);
        let len = file.len() as u32;
        file[..4].copy_from_slice(&len.to_be_bytes());
        file[4..8].copy_from_slice(&(body.len() as u32).to_be_bytes());
        let id = data.add(melee_data::archive::Archive::parse(&file).expect("valid DAT"));

        let space = Space::default();
        let base = space.addr(
            &data,
            DataRef {
                archive: id,
                offset: 0,
            },
        );
        assert_eq!(base, ARCHIVE_BASE);
        let mut out = [0u8; 3];
        space.read(&data, ARCHIVE_BASE - 1, &mut out);
        assert_eq!(out, [0x00, 0x5A, 0xA5]);
    }
}
