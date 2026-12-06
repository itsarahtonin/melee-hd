//! What main memory holds where the scene heaps are, as melee-sim knows it: a session's match
//! takes blocks the menus' scenes used, and every field its creation doesn't write holds those
//! scenes' bytes (`docs/engine.md`, "A session's heap leftovers"). melee-sim's objects are
//! typed, so the image holds runs of where the bytes come from rather than the bytes: a file's
//! (an archive as `HSD_ArchiveParse` relocated it where it was loaded, a movie's frames as
//! they were read), an object's as the game lays it out ([`super::export`]), the allocators'
//! own words (cells' headers, free lists' links), or unknown.
//!
//! An allocation writes nothing but the allocator's words; its owner then writes its part of
//! the block, which the image takes as unknown (a claim) until the owner says what it wrote:
//! a file loaded into it, or the object as it goes (`HSD_ObjFree`, `hsdFreeMemPiece`,
//! `OSFreeToHeap`) or as the scene's heap is made anew with the object still in it. A byte no
//! owner claimed keeps what it held. A new object takes the bytes the image has at its
//! address for the fields its creation doesn't write ([`crate::game::leftovers`]), an unknown
//! byte reading zero; `melee-oracle session --image` checks the image against memory.
//!
//! It's state, built from the state alone: the boot clears the arena, so memory nobody wrote
//! is zero. It's kept only in a session from power-on (`on`): a replay's heap is fresh and
//! Slippi's playback zeroes the fighters' and stage objects' blocks anyway, and an image that
//! isn't kept costs nothing and adds nothing to a state's hash. Its runs are kept by page of
//! main memory, each page shared between snapshots until something writes it, so a snapshot
//! copies lists of pages; what the scenes before left is one layer, the scene's own changes
//! two beside it, which the scene's end folds in.

use std::sync::Arc;

use melee_data::archive::{ArchiveId, Archives};

use crate::state_eq::{Diff, StateEq, StateHasher};

/// The owner of a free cell's header, which the heap's lists write ([`Image::unknown`]).
pub const CELL_HEADER: &str = "a heap cell's header";
/// The owner of an `HSD_MemAlloc` block that names no type of its own.
pub const HEAP_BLOCK: &str = "a main-heap block";
/// The owner of a memory piece that names no class or pool.
pub const PIECE: &str = "a memory piece";
/// The owner of the main heap's memory past a live match's handback (`game::live`): the
/// console's match held it, in a layout and with bytes melee-hd doesn't model (the live match's
/// heap is playback's), so a new object's leftovers there are unknown.
pub const LIVE_MATCH: &str = "live match's heap block";

/// An object made in a block where the image didn't know some of the bytes its creation
/// leaves as they were: which, by their owners. A new object reads those as zero; where the
/// original's differ, the oracle stops there, naming the owner whose layout it lacks, rather
/// than report a difference (docs/engine.md, a session's heap leftovers).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unlaid {
    /// The object's address.
    pub at: u32,
    /// Its type.
    pub ty: &'static str,
    /// The unknown runs, as offsets into the object, each with its owner.
    pub runs: Vec<(u32, u32, &'static str)>,
}

/// Where a run of the image's bytes comes from, its first byte's place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Src {
    /// Bytes an owner wrote that melee-sim doesn't lay out: the owner's type (an object
    /// pool's, a class's, a named block's), which says whose layout a new object over them
    /// needs ([`Image::unlaid`]).
    Unknown(&'static str),
    /// A file read into memory, from byte `offset` of `archive`'s file as read (header first,
    /// `Archive::file_byte`); with a `base`, the words its relocation table names hold the
    /// data block's address `base` added, as `HSD_ArchiveParse` leaves them.
    File {
        archive: ArchiveId,
        offset: u32,
        base: u32,
    },
    /// A file that isn't an archive (the movies'), from byte `offset` of its data.
    Raw { archive: ArchiveId, offset: u32 },
    /// Bytes an object laid out as the game keeps it, from `offset` of `bytes`.
    Bytes { bytes: Arc<[u8]>, offset: u32 },
    /// A word an allocator wrote into a block (a free list's link, [`Image::word`]), from byte
    /// `offset` of it: [`Src::Bytes`] of four bytes, held in place rather than in a buffer of
    /// its own, and hashed as those.
    Word { word: [u8; 4], offset: u32 },
    /// Bytes code wrote into `archive`'s file where it was loaded ([`Image::file_bytes`]),
    /// from `offset` of `bytes`: still the file's place, so a later edit writes over them.
    Edit {
        archive: ArchiveId,
        bytes: Arc<[u8]>,
        offset: u32,
    },
    /// Pixels the GPU copied into a buffer (`GXCopyTex`: the magnifier's bubbles): the
    /// renderer's output, which isn't simulation state and never reaches it. Unknown as bytes;
    /// a new object over them takes the image's fill there ([`Image::render_fill`]), and
    /// the comparer leaves such a byte out while it still holds the fill (docs/engine.md,
    /// "Uninitialized values").
    RenderTarget,
    /// A copy whose bytes are known well enough to say which are nonzero ([`Pixels`]): a
    /// render target in every way [`Src::RenderTarget`] is (docs/engine.md, "The GPU's
    /// pixels").
    Copied(Pixels),
}

/// What is known of a copy's bytes ([`Src::Copied`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pixels {
    /// A fighter's shadow's copy into its texture (`HSD_ShadowEndRender`): every byte nonzero.
    Shadow,
    /// A shadow's copy under the debug display's shadow volumes: every byte zero.
    ShadowVolume,
    /// An RGB5A3 copy of the EFB, which has no alpha: every texel opaque, its first byte (each
    /// even address's) with bit 7 set; the second byte unknown.
    OpaqueRgb5a3,
}

impl Pixels {
    /// The byte at `addr`, as far as known: nonzero (`Some(true)`), zero, or unknown.
    pub fn nonzero(self, addr: u32) -> Option<bool> {
        match self {
            Pixels::Shadow => Some(true),
            Pixels::ShadowVolume => Some(false),
            Pixels::OpaqueRgb5a3 => addr.is_multiple_of(2).then_some(true),
        }
    }
}

impl Src {
    /// Whether the bytes are the GPU's pixels ([`Src::RenderTarget`], [`Src::Copied`]).
    pub fn is_render_target(&self) -> bool {
        matches!(self, Src::RenderTarget | Src::Copied(_))
    }

    fn advance(&self, n: u32) -> Src {
        match self {
            &Src::Unknown(o) => Src::Unknown(o),
            Src::RenderTarget => Src::RenderTarget,
            &Src::Copied(p) => Src::Copied(p),
            &Src::File {
                archive,
                offset,
                base,
            } => Src::File {
                archive,
                offset: offset + n,
                base,
            },
            &Src::Raw { archive, offset } => Src::Raw {
                archive,
                offset: offset + n,
            },
            Src::Bytes { bytes, offset } => Src::Bytes {
                bytes: bytes.clone(),
                offset: offset + n,
            },
            &Src::Word { word, offset } => Src::Word {
                word,
                offset: offset + n,
            },
            Src::Edit {
                archive,
                bytes,
                offset,
            } => Src::Edit {
                archive: *archive,
                bytes: bytes.clone(),
                offset: offset + n,
            },
        }
    }

    /// Whether the bytes are unknown.
    pub fn is_unknown(&self) -> bool {
        matches!(self, Src::Unknown(_))
    }

    /// The `i`th byte from the source's place, if known.
    fn byte(&self, data: &Archives, i: u32) -> Option<u8> {
        match self {
            Src::Unknown(_) | Src::RenderTarget | Src::Copied(_) => None,
            &Src::File {
                archive,
                offset,
                base,
            } => file_byte(data, archive, offset + i, base),
            &Src::Raw { archive, offset } => {
                data.get(archive).data().get((offset + i) as usize).copied()
            }
            Src::Bytes { bytes, offset } | Src::Edit { bytes, offset, .. } => {
                bytes.get((offset + i) as usize).copied()
            }
            Src::Word { word, offset } => word.get((offset + i) as usize).copied(),
        }
    }
}

/// The slots `lbArchive_InitializeDAT` writes null into after the parse, as it locates each
/// extern symbol (`HSD_ArchiveLocateExtern` with no address): each chain the symbol's name
/// first names, so a name listed twice leaves its second chain as read.
fn extern_slots(data: &Archives, archive: ArchiveId) -> Vec<u32> {
    let a = data.get(archive);
    let mut slots = Vec::new();
    let mut i = 0;
    while let Some(name) = a.extern_name(i) {
        slots.extend(a.extern_slots(name));
        i += 1;
    }
    slots
}

/// A null word code wrote into `archive`'s file.
fn null_edit(archive: ArchiveId) -> Src {
    Src::Edit {
        archive,
        bytes: Arc::from(&[0u8; 4][..]),
        offset: 0,
    }
}

/// Byte `at` of an archive's file in memory: as read, or with its relocated words holding the
/// data block's address (`base`) added.
fn file_byte(data: &Archives, archive: ArchiveId, at: u32, base: u32) -> Option<u8> {
    let a = data.get(archive);
    let raw = a.file_byte(at)?;
    if base == 0 || at < 0x20 {
        return Some(raw);
    }
    let d = at - 0x20;
    if d as usize >= a.data().len() {
        return Some(raw);
    }
    // A relocated word covering the byte: the four bytes there hold the word plus `base`.
    let relocs = a.relocs();
    let from = relocs.partition_point(|&r| r + 3 < d);
    match relocs.get(from) {
        Some(&r) if r <= d => {
            let w = (0..4).try_fold(0u32, |w, k| {
                a.file_byte(0x20 + r + k).map(|b| w << 8 | u32::from(b))
            })?;
            Some(w.wrapping_add(base).to_be_bytes()[(d - r) as usize])
        }
        _ => Some(raw),
    }
}

/// A run of the image: its end and where its bytes come from.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Span {
    end: u32,
    src: Src,
}

/// A page's size, as a shift: no run crosses a page's end, so a snapshot shares every page
/// nothing has written since.
const PAGE_SHIFT: u32 = 16;

/// A chunk's size, as a shift: a page keeps its runs by the chunk their start is in, each
/// chunk shared between snapshots apart, so a write copies only its chunk's runs, not the
/// page's (a run still ends at most at its page's end, and may reach over chunks).
const CHUNK_SHIFT: u32 = 10;

/// A page's chunks.
const CHUNKS: usize = 1 << (PAGE_SHIFT - CHUNK_SHIFT);

/// A chunk's runs by start, sorted: a few dozen at most, so a copy (a write to a chunk a snapshot
/// shares) is one allocation and a copy of its entries, and a lookup a binary search.
#[derive(Clone, Debug, Default)]
struct Chunk {
    runs: Vec<(u32, Span)>,
    /// What it holds, as a number no other chunk's holding has had ([`next_version`]), so a
    /// restore takes only the chunks that changed ([`Spans::clone_from`]). Not state.
    ver: u64,
}

impl PartialEq for Chunk {
    fn eq(&self, other: &Self) -> bool {
        self.runs == other.runs
    }
}

/// A number for what a chunk or a page holds after a write, unique to it: two holding the
/// same number hold the same runs (a copy of one, or one shared).
fn next_version() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

impl Chunk {
    /// Where the first run starting at or after `k` is.
    fn at(&self, k: u32) -> usize {
        self.runs.partition_point(|e| e.0 < k)
    }

    fn range(&self, lo: u32, hi: u32) -> impl Iterator<Item = (&u32, &Span)> + '_ {
        let (a, b) = (self.at(lo), self.at(hi));
        self.runs[a..b.max(a)].iter().map(|(k, s)| (k, s))
    }

    fn last_before(&self, lo: u32) -> Option<(&u32, &Span)> {
        let i = self.at(lo).checked_sub(1)?;
        let (k, s) = &self.runs[i];
        Some((k, s))
    }

    fn find(&self, k: u32) -> Option<usize> {
        self.runs.binary_search_by_key(&k, |e| e.0).ok()
    }

    fn get(&self, k: u32) -> Option<&Span> {
        self.find(k).map(|i| &self.runs[i].1)
    }

    fn get_mut(&mut self, k: u32) -> Option<&mut Span> {
        self.find(k).map(|i| &mut self.runs[i].1)
    }

    /// A run at `k`, in place of one there.
    fn insert(&mut self, k: u32, s: Span) {
        match self.runs.binary_search_by_key(&k, |e| e.0) {
            Ok(i) => self.runs[i].1 = s,
            Err(i) => self.runs.insert(i, (k, s)),
        }
    }

    fn remove(&mut self, k: u32) -> Option<Span> {
        self.find(k).map(|i| self.runs.remove(i).1)
    }

    fn iter(&self) -> impl Iterator<Item = (&u32, &Span)> + '_ {
        self.runs.iter().map(|(k, s)| (k, s))
    }

    fn len(&self) -> usize {
        self.runs.len()
    }

    fn is_empty(&self) -> bool {
        self.runs.is_empty()
    }
}

/// Runs by start within one page of main memory, none overlapping, kept by the chunk each
/// starts in: the same runs, by the same keys, a `BTreeMap` of the page would hold, with the
/// lookups the image makes of one.
#[derive(Clone, Debug)]
struct Page {
    /// The page's first address.
    base: u32,
    chunks: [Option<Arc<Chunk>>; CHUNKS],
    /// As a chunk's ([`Chunk::ver`]): what the page holds, renewed at every write. Not state.
    ver: u64,
}

impl PartialEq for Page {
    fn eq(&self, other: &Self) -> bool {
        self.chunks
            .iter()
            .zip(&other.chunks)
            .all(|(a, b)| match (a.as_deref(), b.as_deref()) {
                (Some(a), Some(b)) => std::ptr::eq(a, b) || a == b,
                (Some(c), None) | (None, Some(c)) => c.is_empty(),
                (None, None) => true,
            })
    }
}

impl Page {
    fn new(base: u32) -> Page {
        Page {
            base,
            chunks: std::array::from_fn(|_| None),
            ver: next_version(),
        }
    }

    /// The chunk `a` is in, `a` within the page.
    fn chunk_of(&self, a: u32) -> usize {
        (a.wrapping_sub(self.base) >> CHUNK_SHIFT) as usize
    }

    /// The chunks holding the runs that start in `[lo, hi)`, which may reach past the page.
    fn chunks_in(&self, lo: u32, hi: u32) -> std::ops::Range<usize> {
        let end = u64::from(self.base) + (1 << PAGE_SHIFT);
        if hi <= lo || hi <= self.base || u64::from(lo) >= end {
            return 0..0;
        }
        let first = if lo <= self.base {
            0
        } else {
            self.chunk_of(lo)
        };
        let last = if u64::from(hi) >= end {
            CHUNKS - 1
        } else {
            self.chunk_of(hi - 1)
        };
        first..last + 1
    }

    fn chunk_mut(&mut self, i: usize) -> &mut Chunk {
        let c = Arc::make_mut(self.chunks[i].get_or_insert_with(Default::default));
        c.ver = next_version();
        c
    }

    /// A restore of the page from `o`, a page of the same place: each chunk `o` shares with
    /// it already, or that holds what `o`'s holds, is left; one this page holds alone takes
    /// `o`'s runs into its own storage, so the two stay apart and a write to either copies
    /// nothing; the rest share `o`'s.
    fn restore_from(&mut self, o: &Page) {
        if self.ver == o.ver {
            return;
        }
        for (a, b) in self.chunks.iter_mut().zip(&o.chunks) {
            match (a, b) {
                (Some(x), Some(y)) if Arc::ptr_eq(x, y) || x.ver == y.ver => {}
                (Some(x), Some(y)) if Arc::strong_count(x) == 1 => {
                    let x = Arc::get_mut(x).expect("held alone");
                    x.runs.clone_from(&y.runs);
                    x.ver = y.ver;
                }
                (a, b) => a.clone_from(b),
            }
        }
        self.ver = o.ver;
    }

    /// The runs starting in `[lo, hi)`, by start.
    fn range(&self, lo: u32, hi: u32) -> impl Iterator<Item = (&u32, &Span)> + '_ {
        self.chunks_in(lo, hi)
            .filter_map(move |i| self.chunks[i].as_deref())
            .flat_map(move |c| c.range(lo, hi))
    }

    /// The last run starting before `lo`.
    fn last_before(&self, lo: u32) -> Option<(&u32, &Span)> {
        if lo <= self.base {
            return None;
        }
        // `lo`'s own chunk (the one holding `lo - 1`) is searched; every run of an earlier
        // chunk starts before `lo`, so there the last run is the answer.
        let at = self.chunks_in(self.base, lo).end - 1;
        if let Some(found) = self.chunks[at].as_deref().and_then(|c| c.last_before(lo)) {
            return Some(found);
        }
        self.chunks[..at]
            .iter()
            .rev()
            .filter_map(|c| c.as_deref())
            .find_map(|c| c.runs.last().map(|(k, s)| (k, s)))
    }

    fn get(&self, k: u32) -> Option<&Span> {
        // A key at the page's end (a write's end there) is no run of the page.
        self.chunks.get(self.chunk_of(k))?.as_deref()?.get(k)
    }

    fn get_mut(&mut self, k: u32) -> Option<&mut Span> {
        let i = self.chunk_of(k);
        self.chunks.get(i)?.as_ref()?;
        self.chunk_mut(i).get_mut(k)
    }

    fn insert(&mut self, k: u32, s: Span) {
        let i = self.chunk_of(k);
        self.chunk_mut(i).insert(k, s);
    }

    fn remove(&mut self, k: u32) -> Option<Span> {
        let i = self.chunk_of(k);
        self.chunks[i].as_ref()?;
        self.chunk_mut(i).remove(k)
    }

    fn iter(&self) -> impl Iterator<Item = (&u32, &Span)> + '_ {
        self.chunks.iter().flatten().flat_map(|c| c.iter())
    }

    fn len(&self) -> usize {
        self.chunks.iter().flatten().map(|c| c.len()).sum()
    }

    fn is_empty(&self) -> bool {
        self.chunks.iter().flatten().all(|c| c.is_empty())
    }
}

/// Runs by start, none overlapping, kept by 64 KiB page of main memory (none crossing a
/// page's end), each page shared between snapshots until something writes it; memory no run
/// covers is zero.
#[derive(Debug, Default)]
struct Spans {
    pages: Vec<Option<Arc<Page>>>,
}

impl Clone for Spans {
    fn clone(&self) -> Self {
        Spans {
            pages: self.pages.clone(),
        }
    }

    /// A restore: each page `other` shares with this one already is left as it is (most of
    /// them, between a state and its copy); one this holds alone is restored chunk by chunk
    /// ([`Page::restore_from`]), so a state and the copy restored from it each tick (the
    /// player's prediction) keep the chunks they write apart and copy only what changed; the
    /// rest are shared.
    fn clone_from(&mut self, other: &Self) {
        self.pages.truncate(other.pages.len());
        for (a, b) in self.pages.iter_mut().zip(&other.pages) {
            match (a, b) {
                (Some(x), Some(y)) if Arc::ptr_eq(x, y) => {}
                (Some(x), Some(y)) if Arc::strong_count(x) == 1 => {
                    Arc::get_mut(x).expect("held alone").restore_from(y);
                }
                (None, None) => {}
                (a, b) => a.clone_from(b),
            }
        }
        let n = self.pages.len();
        self.pages.extend_from_slice(&other.pages[n..]);
    }
}

impl PartialEq for Spans {
    fn eq(&self, other: &Self) -> bool {
        let n = self.pages.len().max(other.pages.len());
        (0..n).all(|i| match (self.page(i), other.page(i)) {
            (Some(a), Some(b)) => std::ptr::eq(a, b) || a == b,
            (Some(p), None) | (None, Some(p)) => p.is_empty(),
            (None, None) => true,
        })
    }
}

impl Eq for Spans {}

/// The page `a` is in.
fn page_of(a: u32) -> usize {
    (a.wrapping_sub(MEM1.start) >> PAGE_SHIFT) as usize
}

/// The end of the page `a` is in.
fn page_end(a: u32) -> u32 {
    (a | ((1 << PAGE_SHIFT) - 1)).wrapping_add(1)
}

impl Spans {
    fn page(&self, i: usize) -> Option<&Page> {
        self.pages.get(i).and_then(|p| p.as_deref())
    }

    /// Page `i` to write, copied first if a snapshot shares it.
    fn page_mut(&mut self, i: usize) -> &mut Page {
        if self.pages.len() <= i {
            self.pages.resize(i + 1, None);
        }
        let base = MEM1.start + ((i as u32) << PAGE_SHIFT);
        let p = Arc::make_mut(self.pages[i].get_or_insert_with(|| Arc::new(Page::new(base))));
        p.ver = next_version();
        p
    }

    /// The runs overlapping `[lo, hi)`, by start.
    fn range(&self, lo: u32, hi: u32) -> impl Iterator<Item = (u32, &Span)> + '_ {
        let last = if hi > lo { page_of(hi - 1) } else { 0 };
        let pages = if hi > lo && MEM1.contains(&lo) {
            page_of(lo)..last + 1
        } else {
            0..0
        };
        pages
            .filter_map(move |i| self.page(i))
            .flat_map(move |p| p.range(first(p, lo), hi).map(|(&k, s)| (k, s)))
    }

    /// Every run, by start.
    fn iter(&self) -> impl Iterator<Item = (u32, &Span)> + '_ {
        self.pages
            .iter()
            .flatten()
            .flat_map(|p| p.iter().map(|(&k, s)| (k, s)))
    }

    fn len(&self) -> usize {
        self.pages.iter().flatten().map(|p| p.len()).sum()
    }

    fn is_empty(&self) -> bool {
        self.pages.iter().flatten().all(|p| p.is_empty())
    }
}

/// The start of the run `lo` falls in, else `lo`.
fn first(spans: &Page, lo: u32) -> u32 {
    spans
        .last_before(lo)
        .filter(|(_, s)| s.end > lo)
        .map(|(&k, _)| k)
        .unwrap_or(lo)
}

/// Cuts `[lo, hi)` out of `spans`, keeping what the runs it overlaps hold either side.
fn cut(spans: &mut Page, lo: u32, hi: u32) {
    // The runs hit, by start: a few at most, kept on the stack while there's room.
    let (mut few, mut n, mut more) = ([0u32; 8], 0, Vec::new());
    for (&k, _) in spans.range(first(spans, lo), hi) {
        if n < few.len() {
            few[n] = k;
            n += 1;
        } else {
            more.push(k);
        }
    }
    for k in few[..n].iter().chain(&more).copied() {
        // A run starting before the cut keeps its start and ends at it, so it stays in place.
        let (end, tail) = if k < lo {
            let s = spans.get_mut(k).expect("a run hit");
            let end = std::mem::replace(&mut s.end, lo);
            (end, (end > hi).then(|| s.src.advance(hi - k)))
        } else {
            let s = spans.remove(k).expect("a run hit");
            (s.end, (s.end > hi).then(|| s.src.advance(hi - k)))
        };
        if let Some(src) = tail {
            spans.insert(hi, Span { end, src });
        }
    }
}

/// Writes `src` over `[lo, hi)` of one page.
fn write_page(spans: &mut Page, lo: u32, hi: u32, src: Src) {
    cut(spans, lo, hi);
    // An unknown run joins an unknown neighbour of the same owner.
    let (mut lo, mut hi) = (lo, hi);
    if src.is_unknown() {
        if let Some((&k, s)) = spans.last_before(lo)
            && s.end == lo
            && s.src == src
        {
            spans.remove(k);
            lo = k;
        }
        if spans.get(hi).is_some_and(|s| s.src == src) {
            hi = spans.remove(hi).unwrap().end;
        }
    }
    spans.insert(lo, Span { end: hi, src });
}

/// Writes `src` over `[lo, hi)` of `spans`, page by page (main memory only).
fn write(spans: &mut Spans, lo: u32, hi: u32, src: Src) {
    let hi = hi.min(MEM1.end);
    if lo >= hi || !MEM1.contains(&lo) {
        return;
    }
    let mut a = lo;
    while a < hi {
        let b = page_end(a).min(hi);
        write_page(spans.page_mut(page_of(a)), a, b, src.advance(a - lo));
        a = b;
    }
}

/// The runs of `spans` within `[lo, hi)`, cut to it, which `spans` then no longer holds.
fn take(spans: &mut Spans, lo: u32, hi: u32) -> Vec<(u32, u32, Src)> {
    let hi = hi.min(MEM1.end);
    let out: Vec<(u32, u32, Src)> = spans
        .range(lo, hi)
        .map(|(k, s)| {
            let from = k.max(lo);
            (from, s.end.min(hi), s.src.advance(from - k))
        })
        .collect();
    let mut a = lo;
    while a < hi && MEM1.contains(&a) {
        let b = page_end(a).min(hi);
        if spans.page(page_of(a)).is_some_and(|p| !p.is_empty()) {
            cut(spans.page_mut(page_of(a)), a, b);
        }
        a = b;
    }
    out
}

/// The bytes of `[lo, lo + out.len())` in `runs` over what `out` and `known` hold.
fn read_runs<'a>(
    runs: impl Iterator<Item = (u32, &'a Span)>,
    data: &Archives,
    lo: u32,
    out: &mut [u8],
    known: &mut [bool],
) {
    let hi = lo + out.len() as u32;
    for (k, s) in runs {
        for a in k.max(lo)..s.end.min(hi) {
            let i = (a - lo) as usize;
            match s.src.byte(data, a - k) {
                Some(b) => {
                    out[i] = b;
                    known[i] = true;
                }
                None => {
                    out[i] = 0;
                    known[i] = false;
                }
            }
        }
    }
}

/// The bytes of `[lo, lo + out.len())` in `spans` over what `out` and `known` hold.
fn read(spans: &Spans, data: &Archives, lo: u32, out: &mut [u8], known: &mut [bool]) {
    let hi = lo + out.len() as u32;
    read_runs(spans.range(lo, hi), data, lo, out, known);
}

/// The heap's memory as melee-sim knows it (see the module's notes).
#[derive(Debug, Default)]
pub struct Image {
    /// Whether it's kept: a session from power-on.
    pub on: bool,
    /// What the scenes before this one left, its pages shared between snapshots (an image not
    /// kept has none and allocates nothing, so a step's loan of the heap stays free).
    base: Spans,
    /// What the blocks this scene freed held, over the base.
    overlay: Spans,
    /// What the blocks allocated now hold, as far as the image knows: their owners' claims,
    /// the files loaded into them, the objects laid out as they went, the allocators' words.
    /// A block freed takes its runs to the overlay, and the scene's end all of them.
    live: Spans,
    /// What memory held where the GPU's copies now are ([`Src::is_render_target`]), as the
    /// copies found it: what a Dolphin that keeps its copies on the GPU leaves there
    /// ([`Image::pre_copy_bytes`]). Read only where the image holds a copy now.
    before: Spans,
    /// Where archives were relocated to (their data blocks' addresses and lengths), newest
    /// last: what a pointer the image holds into one names.
    places: Option<Arc<Vec<(u32, u32, ArchiveId)>>>,
    /// Pointer words outside main memory that a leftover handle stands for
    /// ([`Image::unknown_handle`]).
    words: Vec<u32>,
    /// The object a pool or a size class of pieces last handed out and the free list's link
    /// its first word still holds, which its owner's claim hides from the image.
    taken: Option<(u32, u32)>,
    /// HSD's ID table's entries now, oldest first: each goes on the front of its hash chain
    /// (`HSD_IDInsertToTable`), so the order gives the chains' links.
    id_order: Vec<u32>,
    /// The parts of the next piece its owner writes, if not all ([`Image::claim_next`]), as
    /// offsets. Held inline (callers pass 1 or 2 ranges) to avoid per-object allocations.
    claim_parts: Option<crate::inline_vec::InlineVec<(u32, u32), 4>>,
    /// Whether the last object an `HSD_ObjAlloc` pool handed out came new from the heap (the
    /// pool grew), where the image knows its block, or again from the pool's free list.
    pub pool_grew: bool,
    /// The pools' slots this scene allocated, by the pool's object type: the objects laid out
    /// as the scene's heap is made anew (an older scene's live objects are its heap's).
    /// Sorted, so a snapshot copies it whole.
    scene_slots: Vec<(&'static str, u32)>,
    /// The scene heap's allocated cells, oldest first: the order of `OSAllocFromHeap`'s
    /// allocated list, which the cells' headers link.
    alloc_order: Vec<u32>,
    /// What a new object takes where its block held render-target bytes ([`Src::RenderTarget`]):
    /// 0, or another value for the oracle's mutation run (`--mutate render-target=ff`), which
    /// shows any read of them before a write.
    pub render_fill: u8,
    /// The objects this scene made over bytes the image doesn't know ([`Unlaid`]), until
    /// their blocks go back.
    unlaid: Vec<Unlaid>,
    /// Copies of an archive's file a buffer holds besides its places (a fighter's animation
    /// in its animation buffer), newest last: where the objects laid out as they go point
    /// into ([`Image::lay_addr`]), which the comparison's own places don't take.
    copies: Option<Arc<Vec<(u32, u32, ArchiveId)>>>,
    /// [`Image::set_copy_hint`]'s copy, set only while a figatree binds.
    copy_hint: Option<u32>,
}

impl Clone for Image {
    fn clone(&self) -> Self {
        let mut c = Image::default();
        c.clone_from(self);
        c
    }

    /// A restore: each part copied into what the target already holds.
    fn clone_from(&mut self, o: &Self) {
        self.on = o.on;
        self.base.clone_from(&o.base);
        self.overlay.clone_from(&o.overlay);
        self.live.clone_from(&o.live);
        self.before.clone_from(&o.before);
        if !same_opt_arc(&self.places, &o.places) {
            self.places.clone_from(&o.places);
        }
        self.words.clone_from(&o.words);
        self.taken = o.taken;
        self.id_order.clone_from(&o.id_order);
        self.claim_parts.clone_from(&o.claim_parts);
        self.pool_grew = o.pool_grew;
        self.scene_slots.clone_from(&o.scene_slots);
        self.alloc_order.clone_from(&o.alloc_order);
        self.render_fill = o.render_fill;
        self.unlaid.clone_from(&o.unlaid);
        if !same_opt_arc(&self.copies, &o.copies) {
            self.copies.clone_from(&o.copies);
        }
    }
}

impl PartialEq for Image {
    fn eq(&self, other: &Self) -> bool {
        self.on == other.on
            && (!self.on
                || (self.base() == other.base()
                    && self.overlay == other.overlay
                    && self.live == other.live
                    && self.before == other.before
                    && self.places() == other.places()
                    && self.words == other.words
                    && self.taken == other.taken
                    && self.id_order == other.id_order
                    && self.claim_parts == other.claim_parts
                    && self.pool_grew == other.pool_grew
                    && self.scene_slots == other.scene_slots
                    && self.alloc_order == other.alloc_order
                    && self.render_fill == other.render_fill
                    && self.unlaid == other.unlaid
                    && self.copies() == other.copies()))
    }
}

impl Eq for Image {}

fn hash_spans(spans: &Spans, h: &mut StateHasher) {
    h.word(spans.len() as u64);
    for (k, s) in spans.iter() {
        h.word(u64::from(k) << 32 | u64::from(s.end));
        match &s.src {
            Src::Unknown(o) => {
                h.word(0);
                h.bytes(o.as_bytes());
            }
            Src::File {
                archive,
                offset,
                base,
            } => {
                h.word(1 << 48 | u64::from(archive.0) << 32 | u64::from(*offset));
                h.word(u64::from(*base));
            }
            Src::Raw { archive, offset } => {
                h.word(2 << 48 | u64::from(archive.0) << 32 | u64::from(*offset))
            }
            Src::Bytes { bytes, offset } => {
                h.word(3 << 48 | u64::from(*offset));
                h.bytes(bytes);
            }
            Src::Word { word, offset } => {
                h.word(3 << 48 | u64::from(*offset));
                h.bytes(word);
            }
            Src::RenderTarget => h.word(4 << 48),
            Src::Copied(p) => h.word(6 << 48 | *p as u64),
            Src::Edit {
                archive,
                bytes,
                offset,
            } => {
                h.word(5 << 48 | u64::from(archive.0) << 32 | u64::from(*offset));
                h.bytes(bytes);
            }
        }
    }
}

impl StateEq for Image {
    fn state_diff(&self, other: &Self) -> Option<Diff> {
        (self != other).then(|| {
            Diff::new(format!(
                "the heap's images differ (on {} and {}, {} and {} runs)",
                self.on,
                other.on,
                self.base().len() + self.overlay.len() + self.live.len(),
                other.base().len() + other.overlay.len() + other.live.len()
            ))
        })
    }

    fn state_hash(&self, h: &mut StateHasher) {
        // Not kept: nothing, so states without one hash as before it existed.
        if !self.on {
            return;
        }
        hash_spans(self.base(), h);
        hash_spans(&self.overlay, h);
        hash_spans(&self.live, h);
        hash_spans(&self.before, h);
        h.word(self.places().len() as u64);
        for &(b, len, a) in self.places() {
            h.word(u64::from(b) << 32 | u64::from(len));
            h.word(u64::from(a.0));
        }
        h.word(self.words.len() as u64);
        for &w in &self.words {
            h.word(u64::from(w));
        }
        let (a, w) = self.taken.unwrap_or((0, 0));
        h.word(u64::from(a) << 32 | u64::from(w));
        for &(a, b) in self.claim_parts.as_deref().unwrap_or(&[]) {
            h.word(u64::from(a) << 32 | u64::from(b));
        }
        h.word(self.id_order.len() as u64);
        for &e in &self.id_order {
            h.word(u64::from(e));
        }
        h.word(u64::from(self.pool_grew));
        h.word(self.scene_slots.len() as u64);
        for &(k, s) in &self.scene_slots {
            h.bytes(k.as_bytes());
            h.word(u64::from(s));
        }
        h.word(self.alloc_order.len() as u64);
        for &c in &self.alloc_order {
            h.word(u64::from(c));
        }
        h.word(u64::from(self.render_fill));
        h.word(self.copies().len() as u64);
        for &(b, len, a) in self.copies() {
            h.word(u64::from(b) << 32 | u64::from(len));
            h.word(u64::from(a.0));
        }
        h.word(self.unlaid.len() as u64);
        for u in &self.unlaid {
            h.word(u64::from(u.at));
            h.bytes(u.ty.as_bytes());
            for &(a, b, o) in &u.runs {
                h.word(u64::from(a) << 32 | u64::from(b));
                h.bytes(o.as_bytes());
            }
        }
    }
}

/// The handle a leftover pointer word into main memory stands as ([`Image::unknown_handle`]),
/// none for another word.
pub fn leftover_handle(word: u32) -> Option<u32> {
    MEM1.contains(&word)
        .then(|| super::pool::UNKNOWN | (word - MEM1.start))
}

/// The handle a leftover pointer word of any value stands as, from the heap's image while a
/// step has it lent ([`Image::unknown_handle`]): none outside a session's step, where a word
/// into main memory still has its handle.
pub fn leftover_word(word: u32) -> Option<u32> {
    super::heap::with(|h| h.image.on.then(|| h.image.unknown_handle(word)))
        .flatten()
        .or_else(|| leftover_handle(word))
}

/// Main memory's range.
const MEM1: std::ops::Range<u32> = 0x8000_0000..0x8180_0000;
/// The handles past every pool that stand for a leftover word ([`super::pool::UNKNOWN`]): one
/// in main memory carries its offset there, another indexes [`Image::words`].
const WORD_TABLE: u32 = 0x0800_0000;

/// No places: what an image starts from.
static NO_PLACES: Vec<(u32, u32, ArchiveId)> = Vec::new();

fn same_opt_arc<T>(a: &Option<Arc<T>>, b: &Option<Arc<T>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    }
}

fn spans_overlap(a: (u32, u32), b: (u32, u32)) -> bool {
    a.1 > 0 && b.1 > 0 && a.0 < b.0.saturating_add(b.1) && b.0 < a.0.saturating_add(a.1)
}

fn span_covers(outer: (u32, u32), inner: (u32, u32)) -> bool {
    outer.0 <= inner.0 && inner.0.saturating_add(inner.1) <= outer.0.saturating_add(outer.1)
}

impl Image {
    fn base(&self) -> &Spans {
        &self.base
    }

    fn places(&self) -> &[(u32, u32, ArchiveId)] {
        self.places.as_deref().map_or(&NO_PLACES, |p| p)
    }

    /// Records `archive` placed at `[base, base + len)` while dropping superseded earlier
    /// entries for the same `ArchiveId` that no reader (`file_src`, `data_addr`, `data_at`) can
    /// observe, keeping `places` bounded across repeated scene transitions.
    fn record_place(&mut self, base: u32, len: u32, archive: ArchiveId) {
        let places = self.places();
        if let Some(i) = places.iter().rposition(|&(_, _, a)| a == archive)
            && places[i] == (base, len, archive)
            && !places[i + 1..]
                .iter()
                .any(|&(b, l, _)| spans_overlap((b, l), (base, len)))
        {
            return;
        }
        let p = Arc::make_mut(self.places.get_or_insert_with(Default::default));
        let mut i = 0;
        while i < p.len() {
            let (b, l, a) = p[i];
            if a == archive
                && l <= len
                && (span_covers((base, len), (b, l))
                    || p[i + 1..]
                        .iter()
                        .any(|&(nb, nl, _)| span_covers((nb, nl), (b, l)))
                    || !p[..i].iter().enumerate().any(|(j, &(eb, el, ea))| {
                        spans_overlap((eb, el), (b, l))
                            && !p[j + 1..].iter().any(|&(_, _, na)| na == ea)
                    }))
            {
                p.remove(i);
            } else {
                i += 1;
            }
        }
        p.push((base, len, archive));
    }

    fn copies(&self) -> &[(u32, u32, ArchiveId)] {
        self.copies.as_deref().map_or(&NO_PLACES, |p| p)
    }

    /// A copy of an archive's file's data (`len` bytes at `base`) a buffer holds now: where
    /// the objects laid out as they go point into it ([`Image::lay_addr`]).
    pub fn place_copy(&mut self, base: u32, len: u32, archive: ArchiveId) {
        if self.on {
            let c = Arc::make_mut(self.copies.get_or_insert_with(Default::default));
            // An object pointing into an earlier copy at the same place may still go after
            // the next is loaded there (an animation's FObjs, as the next animation starts),
            // so every copy is kept, and one copied into two places is ambiguous.
            c.retain(|&(b, _, a)| b != base || a != archive);
            c.push((base, len, archive));
        }
    }

    /// The copy the objects made now point into, where it holds their archive (a fighter's
    /// own animation buffer while its figatree binds: another fighter's buffer can hold a copy
    /// of the same archive), or none for the newest copy.
    pub fn set_copy_hint(&mut self, base: Option<u32>) {
        self.copy_hint = base;
    }

    /// Where the newest copy of an archive's file's data is ([`Image::place_copy`]).
    pub fn copy_at(&self, archive: ArchiveId) -> Option<u32> {
        if !self.on {
            return None;
        }
        if let Some(b) = self.copy_hint
            && self
                .copies()
                .iter()
                .any(|&(c, _, a)| c == b && a == archive)
        {
            return Some(b);
        }
        self.copies()
            .iter()
            .rev()
            .find(|&&(_, _, a)| a == archive)
            .map(|&(b, _, _)| b)
    }

    /// The address a layout gives a place in an archive: its copy ([`Image::place_copy`]),
    /// unknown where two places hold one, else its newest place.
    pub fn lay_addr(&self, d: melee_data::archive::DataRef) -> Option<u32> {
        // Copies in two places (a fighter's two animation buffers holding the same
        // animation) leave the object's place unknown.
        let mut bases = self
            .copies()
            .iter()
            .filter(|&&(_, len, a)| a == d.archive && d.offset < len)
            .map(|&(b, _, _)| b);
        match bases.next() {
            Some(b) => bases.all(|o| o == b).then_some(b + d.offset),
            None => self.data_addr(d),
        }
    }

    /// A session's image from power-on: the boot cleared the arena.
    pub fn power_on() -> Image {
        Image {
            on: true,
            ..Image::default()
        }
    }

    /// Writes `src` over `[lo, hi)` of memory no block holds now.
    pub fn write(&mut self, lo: u32, hi: u32, src: Src) {
        if self.on {
            write(&mut self.overlay, lo, hi, src);
        }
    }

    /// Marks `[lo, hi)` of memory no block holds now unknown (a free cell's header).
    pub fn unknown(&mut self, lo: u32, hi: u32) {
        self.write(lo, hi, Src::Unknown(CELL_HEADER));
    }

    /// Bytes `[lo, lo + len)` and which of them are known (unknown ones read zero).
    pub fn bytes(&self, data: &Archives, lo: u32, len: u32) -> (Vec<u8>, Vec<bool>) {
        let mut out = vec![0; len as usize];
        let mut known = vec![true; len as usize];
        if self.on {
            read(self.base(), data, lo, &mut out, &mut known);
            read(&self.overlay, data, lo, &mut out, &mut known);
            read(&self.live, data, lo, &mut out, &mut known);
        }
        (out, known)
    }

    /// The byte at `at` as the image has it now, if known.
    pub fn byte_at(&self, data: &Archives, at: u32) -> Option<u8> {
        let (b, k) = self.bytes(data, at, 1);
        k[0].then_some(b[0])
    }

    /// Fills caller-provided buffers with `[lo, lo + out.len())` as a new object's block held
    /// them before its owner wrote it, avoiding per-call heap allocations on hot gameplay imports.
    pub fn leftover_bytes_into(
        &self,
        data: &Archives,
        lo: u32,
        out: &mut [u8],
        known: &mut [bool],
    ) {
        debug_assert_eq!(out.len(), known.len());
        out.fill(0);
        known.fill(true);
        let len = out.len() as u32;
        if self.on {
            read(self.base(), data, lo, out, known);
            read(&self.overlay, data, lo, out, known);
            let written = self
                .live
                .range(lo, lo + len)
                .filter(|(_, s)| !s.src.is_unknown());
            read_runs(written, data, lo, out, known);
            if let Some((a, w)) = self.taken
                && a == lo
                && len >= 4
            {
                out[..4].copy_from_slice(&w.to_be_bytes());
                known[..4].fill(true);
            }
        }
    }

    /// Bytes `[lo, lo + len)` as a new object's block held them before its owner wrote it:
    /// what the scenes left, with the allocators' writes since (its free list's link), not its
    /// owner's claim on it.
    pub fn leftover_bytes(&self, data: &Archives, lo: u32, len: u32) -> (Vec<u8>, Vec<bool>) {
        let mut out = vec![0; len as usize];
        let mut known = vec![true; len as usize];
        self.leftover_bytes_into(data, lo, &mut out, &mut known);
        (out, known)
    }

    /// Whether any span overlapping `[lo, lo + len)` carries `Src::Unknown`.
    fn has_unknown(&self, lo: u32, len: u32) -> bool {
        if !self.on || len == 0 {
            return false;
        }
        let hi = lo + len;
        self.base().range(lo, hi).any(|(_, s)| s.src.is_unknown())
            || self.overlay.range(lo, hi).any(|(_, s)| s.src.is_unknown())
    }

    /// Whether any span overlapping `[lo, lo + len)` carries `Src::RenderTarget`.
    pub fn has_render_target(&self, lo: u32, len: u32) -> bool {
        if !self.on || len == 0 {
            return false;
        }
        let hi = lo + len;
        self.base()
            .range(lo, hi)
            .any(|(_, s)| s.src.is_render_target())
            || self
                .overlay
                .range(lo, hi)
                .any(|(_, s)| s.src.is_render_target())
            || self
                .live
                .range(lo, hi)
                .any(|(_, s)| s.src.is_render_target())
    }

    /// Populates a per-byte bitset covering `[lo, lo + len)` with whether each byte's effective
    /// source (respecting base -> overlay -> live precedence) is `Src::RenderTarget`, using tiered
    /// stack bitsets up to 10,240 bytes (`Fighter::SIZE` = `0x23EC`) with zero heap allocation.
    fn with_render_target_bits<R>(&self, lo: u32, len: u32, f: impl FnOnce(&[u64]) -> R) -> R {
        let mark_bits = |bits: &mut [u64]| {
            let hi = lo + len;
            let mut mark = |runs: &mut dyn Iterator<Item = (u32, &Span)>| {
                for (k, s) in runs {
                    let is_rt = s.src.is_render_target();
                    for a in k.max(lo)..s.end.min(hi) {
                        let i = (a - lo) as usize;
                        let mask = 1u64 << (i & 63);
                        if is_rt {
                            bits[i >> 6] |= mask;
                        } else {
                            bits[i >> 6] &= !mask;
                        }
                    }
                }
            };
            mark(&mut self.base().range(lo, hi));
            mark(&mut self.overlay.range(lo, hi));
            mark(&mut self.live.range(lo, hi).filter(|(_, s)| !s.src.is_unknown()));
        };
        let words = (len as usize).div_ceil(64);
        if words <= 4 {
            let mut bits = [0u64; 4];
            mark_bits(&mut bits[..words]);
            f(&bits[..words])
        } else if words <= 32 {
            let mut bits = [0u64; 32];
            mark_bits(&mut bits[..words]);
            f(&bits[..words])
        } else if words <= 160 {
            let mut bits = [0u64; 160];
            mark_bits(&mut bits[..words]);
            f(&bits[..words])
        } else {
            let mut bits = vec![0u64; words];
            mark_bits(&mut bits);
            f(&bits)
        }
    }

    /// Overwrites bytes in `out` (covering `[lo, lo + out.len())`) that originate from a render
    /// target with `fill`, without heap allocation when no render-target spans overlap or when
    /// `out.len() <= 10240`.
    pub fn apply_render_target(&self, lo: u32, out: &mut [u8], fill: u8) {
        let len = out.len() as u32;
        if !self.has_render_target(lo, len) {
            return;
        }
        self.with_render_target_bits(lo, len, |bits| {
            for (word_idx, &word) in bits.iter().enumerate() {
                let mut w = word;
                let base = word_idx * 64;
                while w != 0 {
                    let tz = w.trailing_zeros() as usize;
                    out[base + tz] = fill;
                    w &= w - 1;
                }
            }
        });
    }

    /// Populates `out` with the contiguous runs of `[lo, lo + len)` whose effective source is
    /// `Src::RenderTarget`, reusing `out`'s existing capacity without allocating a `Vec<bool>`
    /// mask. Leaves `out` empty (zero heap allocations) when no render-target bytes survive
    /// overlay precedence.
    pub fn render_target_runs_into(&self, lo: u32, len: u32, out: &mut Vec<(u32, u32)>) {
        out.clear();
        if !self.has_render_target(lo, len) {
            return;
        }
        self.with_render_target_bits(lo, len, |bits| {
            let mut run_start: Option<u32> = None;
            for i in 0..len as usize {
                let is_rt = (bits[i >> 6] >> (i & 63)) & 1 != 0;
                match (run_start, is_rt) {
                    (None, true) => run_start = Some(i as u32),
                    (Some(start), false) => {
                        out.push((start, i as u32));
                        run_start = None;
                    }
                    _ => {}
                }
            }
            if let Some(start) = run_start {
                out.push((start, len));
            }
        });
    }

    /// The contiguous runs of `[lo, lo + len)` whose effective source is `Src::RenderTarget`,
    /// returned as `(start_off, end_off)` pairs without allocating a `Vec<bool>` mask. Returns an
    /// empty `Vec` (zero heap allocations) when no render-target bytes survive overlay precedence.
    pub fn render_target_runs(&self, lo: u32, len: u32) -> Vec<(u32, u32)> {
        let mut out = Vec::new();
        self.render_target_runs_into(lo, len, &mut out);
        out
    }

    /// The runs of `[lo, lo + len)` a new object's block holds unknown, as
    /// [`Image::leftover_bytes`] reads the block: offsets into it, each with its owner.
    pub fn leftover_unknown(&self, lo: u32, len: u32) -> Vec<(u32, u32, &'static str)> {
        let mut owner: Vec<Option<&'static str>> = vec![None; len as usize];
        if !self.on {
            return Vec::new();
        }
        let hi = lo + len;
        let mut mark = |runs: &mut dyn Iterator<Item = (u32, &Span)>| {
            for (k, s) in runs {
                for a in k.max(lo)..s.end.min(hi) {
                    owner[(a - lo) as usize] = match s.src {
                        Src::Unknown(o) => Some(o),
                        _ => None,
                    };
                }
            }
        };
        mark(&mut self.base().range(lo, hi));
        mark(&mut self.overlay.range(lo, hi));
        mark(&mut self.live.range(lo, hi).filter(|(_, s)| !s.src.is_unknown()));
        if let Some((a, _)) = self.taken
            && a == lo
        {
            owner.iter_mut().take(4).for_each(|o| *o = None);
        }
        let mut out: Vec<(u32, u32, &'static str)> = Vec::new();
        for (i, o) in owner.into_iter().enumerate() {
            let Some(o) = o else { continue };
            match out.last_mut() {
                Some((_, end, last)) if *end == i as u32 && *last == o => *end += 1,
                _ => out.push((i as u32, i as u32 + 1, o)),
            }
        }
        out
    }

    /// The runs of `[lo, lo + len)` the image holds unknown in the blocks allocated now, each
    /// with its owner (offsets): the claims their owners haven't laid out yet.
    pub fn live_unknown(&self, lo: u32, len: u32) -> Vec<(u32, u32, &'static str)> {
        let hi = lo + len;
        self.live
            .range(lo, hi)
            .filter_map(|(k, s)| match s.src {
                Src::Unknown(o) => Some((k.max(lo) - lo, s.end.min(hi) - lo, o)),
                _ => None,
            })
            .collect()
    }

    /// An object of type `ty` made at `at` over `len` bytes of its block: where the image
    /// doesn't know what the block held, it notes which bytes and whose they were
    /// ([`Unlaid`]).
    pub fn note_unlaid(&mut self, at: u32, len: u32, ty: &'static str) {
        if !self.on {
            return;
        }
        self.unlaid.retain(|u| u.at != at);
        if !self.has_unknown(at, len) {
            return;
        }
        let runs = self.leftover_unknown(at, len);
        if !runs.is_empty() {
            self.unlaid.push(Unlaid { at, ty, runs });
        }
    }

    /// The bytes the object at `at` was made over that the image didn't know
    /// ([`Image::note_unlaid`]).
    pub fn unlaid(&self, at: u32) -> Option<&Unlaid> {
        self.unlaid.iter().find(|u| u.at == at)
    }

    /// Which of the bytes `[lo, lo + len)` a new object's block holds from a render target
    /// ([`Src::RenderTarget`]), as [`Image::leftover_bytes`] reads the block.
    pub fn render_target(&self, lo: u32, len: u32) -> Vec<bool> {
        let mut out = vec![false; len as usize];
        if !self.on {
            return out;
        }
        let hi = lo + len;
        let mut mark = |runs: &mut dyn Iterator<Item = (u32, &Span)>| {
            for (k, s) in runs {
                for a in k.max(lo)..s.end.min(hi) {
                    out[(a - lo) as usize] = s.src.is_render_target();
                }
            }
        };
        mark(&mut self.base().range(lo, hi));
        mark(&mut self.overlay.range(lo, hi));
        mark(&mut self.live.range(lo, hi).filter(|(_, s)| !s.src.is_unknown()));
        out
    }

    /// Which of the bytes `[lo, lo + len)` hold a copy known in part ([`Src::Copied`]), read as
    /// [`Image::render_target`] reads them, and what is known of each.
    pub fn copied_pixels(&self, lo: u32, len: u32) -> Vec<Option<Pixels>> {
        let mut out = vec![None; len as usize];
        if !self.on {
            return out;
        }
        let hi = lo + len;
        let mut mark = |runs: &mut dyn Iterator<Item = (u32, &Span)>| {
            for (k, s) in runs {
                for a in k.max(lo)..s.end.min(hi) {
                    out[(a - lo) as usize] = match s.src {
                        Src::Copied(p) => Some(p),
                        _ => None,
                    };
                }
            }
        };
        mark(&mut self.base().range(lo, hi));
        mark(&mut self.overlay.range(lo, hi));
        mark(&mut self.live.range(lo, hi).filter(|(_, s)| !s.src.is_unknown()));
        out
    }

    /// A pool or a size class handed out the object at `at`, whose first word holds the free
    /// list's link `link` until its owner writes it.
    pub fn taken(&mut self, at: u32, link: u32) {
        if self.on {
            self.taken = Some((at, link));
        }
    }

    /// Memory a block now allocated holds that melee-sim knows (a file loaded into it, a
    /// movie's frame read into its ring).
    pub fn hold(&mut self, lo: u32, hi: u32, src: Src) {
        if !self.on {
            return;
        }
        if let Src::File {
            archive,
            offset: 0,
            base: b @ 1..,
        } = src
        {
            self.record_place(b, (hi - lo).saturating_sub(0x20), archive);
        }
        if src.is_render_target() {
            self.keep_before(lo, hi);
        }
        write(&mut self.live, lo, hi, src);
    }

    /// What `[lo, hi)` holds as a new object's block reads it ([`Image::leftover_bytes`]): the
    /// runs cut to it, by start, `None` where none is (zero). The layers fill it from the top
    /// (the live blocks' writes, the overlay, the base), each only where those above left a
    /// gap, so a range over many runs (the 1P clear screen's 600 KB copy) costs one pass.
    fn view(&self, lo: u32, hi: u32) -> Vec<(u32, u32, Option<Src>)> {
        let mut out: Vec<(u32, u32, Option<Src>)> = Vec::new();
        let mut gaps = vec![(lo, hi)];
        let mut fill = |runs: &mut dyn Iterator<Item = (u32, &Span)>| {
            let mut left = Vec::with_capacity(gaps.len());
            let mut i = 0;
            let mut cur = gaps.first().copied();
            for (k, s) in runs {
                // The gaps before the run stay gaps; those it covers fill, in part or whole.
                while let Some((a, b)) = cur {
                    if b <= k {
                        left.push((a, b));
                        i += 1;
                        cur = gaps.get(i).copied();
                        continue;
                    }
                    if a >= s.end {
                        break;
                    }
                    let (x, y) = (a.max(k), b.min(s.end));
                    if a < x {
                        left.push((a, x));
                    }
                    out.push((x, y, Some(s.src.advance(x - k))));
                    if y < b {
                        // The run ends inside the gap: the rest waits for the next run.
                        cur = Some((y, b));
                        break;
                    }
                    i += 1;
                    cur = gaps.get(i).copied();
                }
                if cur.is_none() {
                    break;
                }
            }
            if let Some(c) = cur {
                left.push(c);
                left.extend_from_slice(&gaps[i + 1..]);
            }
            gaps = left;
        };
        fill(&mut self.live.range(lo, hi).filter(|(_, s)| !s.src.is_unknown()));
        fill(&mut self.overlay.range(lo, hi));
        fill(&mut self.base.range(lo, hi));
        out.extend(gaps.into_iter().map(|(a, b)| (a, b, None)));
        out.sort_by_key(|p| p.0);
        out
    }

    /// Keeps what `[lo, hi)` holds, as a new object's block reads it, as the bytes from before
    /// a copy from the GPU there ([`Image::before`]); where a copy already is, what was there
    /// before it stays.
    fn keep_before(&mut self, lo: u32, hi: u32) {
        let hi = hi.min(MEM1.end);
        if lo >= hi || !MEM1.contains(&lo) {
            return;
        }
        for (a, b, src) in self.view(lo, hi) {
            match src {
                Some(src) if src.is_render_target() => {}
                Some(src) => write(&mut self.before, a, b, src),
                None => {
                    take(&mut self.before, a, b);
                }
            }
        }
    }

    /// An object giving back the GPU's pixels its block held when it was made
    /// (`Lay::keep_render_target`): each part keeps the copy's kind the image holds under it
    /// ([`Src::Copied`] stays one), a plain render target where none is.
    pub fn hold_kept_pixels(&mut self, lo: u32, hi: u32) {
        if !self.on {
            return;
        }
        let hi = hi.min(MEM1.end);
        if lo >= hi || !MEM1.contains(&lo) {
            return;
        }
        for (a, b, src) in self.view(lo, hi) {
            let src = src
                .filter(Src::is_render_target)
                .unwrap_or(Src::RenderTarget);
            self.hold(a, b, src);
        }
    }

    /// Fills caller-provided buffers with what `[lo, lo + out.len())` held before the GPU's
    /// copies there (`Image::before`), avoiding per-call heap allocations for small reads.
    pub fn pre_copy_bytes_into(
        &self,
        data: &Archives,
        lo: u32,
        out: &mut [u8],
        known: &mut [bool],
    ) {
        debug_assert_eq!(out.len(), known.len());
        out.fill(0);
        known.fill(true);
        if self.on {
            read(&self.before, data, lo, out, known);
        }
    }

    /// What `[lo, lo + len)` held before the GPU's copies there, where the image holds one
    /// ([`Image::before`]): the bytes, and whether each is known. Dolphin with its copies kept
    /// on the GPU (Slippi's) leaves memory so (docs/engine.md, "The GPU's pixels").
    pub fn pre_copy_bytes(&self, data: &Archives, lo: u32, len: u32) -> (Vec<u8>, Vec<bool>) {
        let mut out = vec![0; len as usize];
        let mut known = vec![true; len as usize];
        self.pre_copy_bytes_into(data, lo, &mut out, &mut known);
        (out, known)
    }

    /// An archive whose data block is at `base` (`len` bytes) outside the heap the image
    /// keeps (the preload cache's): where a pointer into it points, which the image doesn't
    /// hold the bytes of.
    pub fn place(&mut self, base: u32, len: u32, archive: ArchiveId) {
        if self.on {
            self.record_place(base, len, archive);
        }
    }

    /// A preload heap's block in main memory, `[lo, hi)`, that a preload's read fills (or
    /// its `HSD_Archive`, which its parse fills): unknown, until a parse says what it holds.
    pub fn preloaded(&mut self, lo: u32, hi: u32, owner: &'static str) {
        self.write(lo, hi, Src::Unknown(owner));
    }

    /// A preloaded archive taken up (`lbArchive_InitializeDAT`'s parse of a file the preload
    /// cache holds, `len` bytes at `file`): its bytes, relocated to where they are, in memory
    /// no block of the scene's heap holds (a preload heap's), and where a pointer into its
    /// data points ([`Self::place`]).
    pub fn place_held(&mut self, data: &Archives, file: u32, len: u32, archive: ArchiveId) {
        if !self.on {
            return;
        }
        let base = file + 0x20;
        // The cache's copy taken again, as its parse and the code since left it: memory there
        // still holds the archive parsed at its newest place (a read since would hold it
        // unparsed).
        let newest = self.places().iter().rev().find(|&&(_, _, a)| a == archive);
        if newest == Some(&(base, len.saturating_sub(0x20), archive))
            && self.unheld_all(file, file + len, |s| match s.src {
                Src::File {
                    archive: a,
                    base: b,
                    ..
                } => a == archive && b == base,
                Src::Edit { archive: a, .. } => a == archive,
                _ => false,
            })
        {
            return;
        }
        self.place(base, len.saturating_sub(0x20), archive);
        self.write(
            file,
            file + len,
            Src::File {
                archive,
                offset: 0,
                base,
            },
        );
        for at in extern_slots(data, archive) {
            self.write(base + at, base + at + 4, null_edit(archive));
        }
    }

    /// `lbArchive_InitializeDAT`'s part after the parse of an archive read into a block now
    /// allocated at `file` ([`Image::hold`]): every extern reference located as null.
    pub fn hold_externs(&mut self, data: &Archives, file: u32, archive: ArchiveId) {
        if !self.on {
            return;
        }
        for at in extern_slots(data, archive) {
            let at = file + 0x20 + at;
            write(&mut self.live, at, at + 4, null_edit(archive));
        }
    }

    /// The owner of `[lo, hi)` of a block now allocated, an `owner` (its type), writes it:
    /// unknown until the owner says what it wrote (its layout as it goes, [`super::export`]).
    pub fn claim(&mut self, lo: u32, hi: u32, owner: &'static str) {
        if self.on {
            write(&mut self.live, lo, hi, Src::Unknown(owner));
        }
    }

    /// The owner of `[lo, hi)` of a block now allocated doesn't write it after all: it keeps
    /// what it held.
    pub fn unclaim(&mut self, lo: u32, hi: u32) {
        if self.on {
            take(&mut self.live, lo, hi);
        }
    }

    /// The next piece's owner writes only `parts` of it (offsets).
    pub fn claim_next(&mut self, parts: &[(u32, u32)]) {
        if self.on {
            let mut v = crate::inline_vec::InlineVec::empty();
            v.extend(parts.iter().copied());
            self.claim_parts = Some(v);
        }
    }

    /// A piece of `size` bytes handed out at `p` to an `owner`: its claim on it.
    pub fn claim_piece(&mut self, p: u32, size: u32, owner: &'static str) {
        match self.claim_parts.take() {
            Some(parts) => {
                for &(a, b) in &parts {
                    self.claim(p + a, p + b.min(size), owner);
                }
            }
            None => self.claim(p, p + size, owner),
        }
    }

    /// The allocators write a word into memory no owner holds now (a free list's link).
    pub fn free_word(&mut self, at: u32, w: u32) {
        if self.on {
            let word = w.to_be_bytes();
            write(&mut self.overlay, at, at + 4, Src::Word { word, offset: 0 });
        }
    }

    /// The allocators write a word into a block (a free list's link).
    pub fn word(&mut self, at: u32, w: u32) {
        if self.on {
            let word = w.to_be_bytes();
            write(&mut self.live, at, at + 4, Src::Word { word, offset: 0 });
        }
    }

    /// An object's bytes laid out as the game keeps them, at `at` of a block now allocated.
    pub fn put(&mut self, at: u32, bytes: &[u8]) {
        if self.on {
            write(
                &mut self.live,
                at,
                at + bytes.len() as u32,
                Src::Bytes {
                    bytes: bytes.into(),
                    offset: 0,
                },
            );
        }
    }

    /// The scene's heap gave out the block whose cell is at `cell`.
    pub fn alloc_cell(&mut self, cell: u32) {
        if self.on {
            self.alloc_order.push(cell);
        }
    }

    /// The block whose cell is at `cell` went back to the scene's heap.
    pub fn free_cell(&mut self, cell: u32) {
        if let Some(i) = self.alloc_order.iter().rposition(|&c| c == cell) {
            self.alloc_order.remove(i);
        }
    }

    /// The allocated cells, oldest first.
    pub fn alloc_order(&self) -> &[u32] {
        &self.alloc_order
    }

    /// A cell's header (`Cell`'s first 0xC bytes), as the scene's heap is made anew.
    pub fn header(&mut self, cell: u32, prev: u32, next: u32, size: u32) {
        let mut b = [0; 12];
        b[..4].copy_from_slice(&prev.to_be_bytes());
        b[4..8].copy_from_slice(&next.to_be_bytes());
        b[8..].copy_from_slice(&size.to_be_bytes());
        self.put(cell, &b);
    }

    /// A free cell's header (`Cell`'s first 0xC bytes) as `OSAllocFromHeap` or
    /// `OSFreeToHeap` writes it, in memory no block holds now.
    pub fn free_header(&mut self, cell: u32, prev: u32, next: u32, size: u32) {
        self.free_word(cell, prev);
        self.free_word(cell + 4, next);
        self.free_word(cell + 8, size);
    }

    /// HSD's ID table made an entry at `addr`.
    pub fn id_insert(&mut self, addr: u32) {
        if self.on {
            self.id_order.push(addr);
        }
    }

    /// HSD's ID table let its entry at `addr` go.
    pub fn id_remove(&mut self, addr: u32) {
        if let Some(i) = self.id_order.iter().rposition(|&a| a == addr) {
            self.id_order.remove(i);
        }
    }

    /// The entries in the order they were made ([`Image::id_insert`]).
    pub fn id_order(&self) -> &[u32] {
        &self.id_order
    }

    /// A pool of objects of type `kind` gave out `slot` in this scene.
    pub fn note_slot(&mut self, kind: &'static str, slot: u32) {
        if self.on
            && let Err(i) = self.scene_slots.binary_search(&(kind, slot))
        {
            self.scene_slots.insert(i, (kind, slot));
        }
    }

    /// Whether a pool of objects of type `kind` gave out `slot` in this scene.
    pub fn in_scene(&self, kind: &str, slot: u32) -> bool {
        self.scene_slots
            .binary_search_by(|&(k, s)| (k, s).cmp(&(kind, slot)))
            .is_ok()
    }

    /// The slots the scene's pools gave out ([`Image::note_slot`]).
    pub fn scene_slots(&self) -> Vec<(&'static str, u32)> {
        self.scene_slots.clone()
    }

    /// The bytes at a place in an archive the image has placed, as a source: its file's bytes
    /// there, relocated as its newest place has them.
    pub fn file_src(&self, d: melee_data::archive::DataRef) -> Option<Src> {
        self.places()
            .iter()
            .rev()
            .find(|&&(_, len, a)| a == d.archive && d.offset < len)
            .map(|&(b, _, archive)| Src::File {
                archive,
                offset: 0x20 + d.offset,
                base: b,
            })
    }

    /// Bytes from `src` at `[lo, hi)` of a block now allocated (an object's copy of loaded
    /// data).
    pub fn put_src(&mut self, lo: u32, hi: u32, src: Src) {
        if self.on {
            write(&mut self.live, lo, hi, src);
        }
    }

    /// The address of a place in an archive the image has placed, at its newest place.
    pub fn data_addr(&self, d: melee_data::archive::DataRef) -> Option<u32> {
        self.places()
            .iter()
            .rev()
            .find(|&&(_, len, a)| a == d.archive && d.offset < len)
            .map(|&(b, _, _)| b + d.offset)
    }

    /// Code writes a word into a loaded file (`d`, a place in its data): where the image holds
    /// that file there in a block now allocated (a scene that loads its files into its own
    /// heap, preload class 2), the word replaces the file's. A file outside the image (the
    /// preload cache's) is left alone.
    pub fn file_word(&mut self, d: melee_data::archive::DataRef, w: u32) {
        self.file_bytes(d, &w.to_be_bytes());
    }

    /// [`Image::file_word`] for any run of bytes: all of them replace the file's where the
    /// image holds the file over the whole run (as read or as code edited it since), none
    /// elsewhere: in a block now allocated (a file the scene read into its heap) or in memory
    /// no block of the scene's heap holds (a file the preload cache holds).
    pub fn file_bytes(&mut self, d: melee_data::archive::DataRef, bytes: &[u8]) {
        if !self.on || bytes.is_empty() {
            return;
        }
        let Some(at) = self.data_addr(d) else {
            return;
        };
        let hi = at + bytes.len() as u32;
        let edit = Src::Edit {
            archive: d.archive,
            bytes: bytes.into(),
            offset: 0,
        };
        let file = |s: &Span| matches!(s.src, Src::File { archive, .. } | Src::Edit { archive, .. } if archive == d.archive);
        if self.live.range(at, hi).next().is_some() {
            let mut covered = at;
            for (k, s) in self.live.range(at, hi) {
                if !file(s) || k > covered {
                    return;
                }
                covered = covered.max(s.end);
            }
            if covered >= hi {
                write(&mut self.live, at, hi, edit);
            }
            return;
        }
        if self.unheld_all(at, hi, file) {
            write(&mut self.overlay, at, hi, edit);
        }
    }

    /// Whether every byte of `[lo, hi)`, in memory no block holds, has a run `ok` takes, as
    /// the overlay has it, else the base.
    fn unheld_all(&self, lo: u32, hi: u32, ok: impl Fn(&Span) -> bool) -> bool {
        let mut a = lo;
        while a < hi {
            a = match self.overlay.range(a, a + 1).next() {
                Some((_, s)) if ok(s) => s.end,
                Some(_) => return false,
                None => {
                    let next = self.overlay.range(a, hi).next().map_or(hi, |(k, _)| k);
                    match self.base().range(a, a + 1).next() {
                        Some((_, s)) if ok(s) => s.end.min(next),
                        _ => return false,
                    }
                }
            };
        }
        true
    }

    /// The block `[lo, hi)` goes back to its heap (`OSFreeToHeap`): it holds what its owner
    /// left, as far as the image knows it, and what it held before past that.
    pub fn release(&mut self, lo: u32, hi: u32) {
        if !self.on {
            return;
        }
        for (a, b, src) in take(&mut self.live, lo, hi) {
            write(&mut self.overlay, a, b, src);
        }
        self.unlaid.retain(|u| u.at < lo || u.at >= hi);
    }

    /// The scene's heap is made anew: what its allocated blocks hold stays in memory
    /// ([`super::heap::Heap::end_scene_image`]).
    pub fn flush_live(&mut self) {
        let live = std::mem::take(&mut self.live);
        for (k, s) in live.iter() {
            write(&mut self.overlay, k, s.end, s.src.clone());
        }
    }

    /// The scene's end: what this scene wrote joins what the scenes before left.
    pub fn end_scene(&mut self) {
        if !self.on {
            return;
        }
        self.flush_live();
        self.scene_slots.clear();
        self.alloc_order.clear();
        self.unlaid.clear();
        // The scene's ID table is forgotten with its heap (`_HSD_IDForgetMemory`), and
        // fighter animation buffers are scene-heap allocations discarded at scene end.
        self.id_order.clear();
        self.copies = None;
        self.copy_hint = None;
        if self.overlay.is_empty() {
            return;
        }
        let overlay = std::mem::take(&mut self.overlay);
        for (k, s) in overlay.iter() {
            write(&mut self.base, k, s.end, s.src.clone());
        }
    }

    /// The archive data a leftover pointer points into, at its newest place there: none where
    /// the archive has been placed elsewhere since (a file loaded again, the pointer naming the
    /// old copy's freed block), which a place in the data can't stand for, so the word stays a
    /// word.
    pub fn data_at(&self, addr: u32) -> Option<melee_data::archive::DataRef> {
        let places = self.places();
        let (i, &(b, _, archive)) = places
            .iter()
            .enumerate()
            .rev()
            .find(|&(_, &(b, len, _))| addr >= b && addr < b + len)?;
        if places[i + 1..].iter().any(|&(_, _, a)| a == archive) {
            return None;
        }
        Some(melee_data::archive::DataRef {
            archive,
            offset: addr - b,
        })
    }

    /// The handle a leftover pointer word stands as: past every pool, carrying the word.
    pub fn unknown_handle(&mut self, word: u32) -> u32 {
        if let Some(h) = leftover_handle(word) {
            return h;
        }
        let i = self
            .words
            .iter()
            .position(|&w| w == word)
            .unwrap_or_else(|| {
                self.words.push(word);
                self.words.len() - 1
            });
        super::pool::UNKNOWN | WORD_TABLE | i as u32
    }

    /// The word a leftover handle stands for ([`Image::unknown_handle`]), in a session that
    /// keeps the image (an imported state's unknown words are the importer's).
    pub fn unknown_word(&self, handle: u32) -> Option<u32> {
        if !self.on {
            return None;
        }
        let h = handle.checked_sub(super::pool::UNKNOWN)?;
        if h & WORD_TABLE == 0 {
            Some(MEM1.start + h)
        } else {
            self.words.get((h & !WORD_TABLE) as usize).copied()
        }
    }

    /// The files and objects melee-sim knows the allocated blocks hold now, for the oracle's
    /// check against memory.
    pub fn live_runs(&self) -> Vec<(u32, u32)> {
        self.live
            .iter()
            .filter(|(_, s)| !s.src.is_unknown())
            .map(|(k, s)| (k, s.end))
            .collect()
    }

    /// The files melee-sim knows memory no block of the scene's heap holds now (the preload
    /// cache's, as read and as code edited them), for the oracle's check against memory.
    pub fn held_file_runs(&self) -> Vec<(u32, u32)> {
        self.overlay
            .iter()
            .filter(|(_, s)| matches!(s.src, Src::File { .. } | Src::Edit { .. }))
            .map(|(k, s)| (k, s.end))
            .collect()
    }

    /// The runs the image holds, for the oracle's check against memory: each run's range and
    /// whether its bytes are known.
    pub fn runs(&self) -> Vec<(u32, u32, &'static str)> {
        let mut spans = self.base().clone();
        for (k, s) in self.overlay.iter().chain(self.live.iter()) {
            write(&mut spans, k, s.end, s.src.clone());
        }
        spans
            .iter()
            .map(|(k, s)| {
                (
                    k,
                    s.end,
                    match s.src {
                        Src::Unknown(_) => "unknown",
                        Src::File { .. } | Src::Edit { .. } => "file",
                        Src::Raw { .. } => "raw file",
                        Src::Bytes { .. } | Src::Word { .. } => "object",
                        Src::RenderTarget => "render target",
                        Src::Copied(_) => "copied pixels",
                    },
                )
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn bytes(b: &[u8]) -> Src {
        Src::Bytes {
            bytes: b.into(),
            offset: 0,
        }
    }

    /// The runs of a page kept in one map, as they were before the pages had chunks: `first`,
    /// `cut` and `write_page` over a `BTreeMap`, for [`chunked_pages_hold_what_one_map_holds`].
    mod one_map {
        use super::super::{Span, Src};
        use std::collections::BTreeMap;

        pub fn first(spans: &BTreeMap<u32, Span>, lo: u32) -> u32 {
            spans
                .range(..lo)
                .next_back()
                .filter(|(_, s)| s.end > lo)
                .map(|(&k, _)| k)
                .unwrap_or(lo)
        }

        pub fn cut(spans: &mut BTreeMap<u32, Span>, lo: u32, hi: u32) {
            let hit: Vec<u32> = spans.range(first(spans, lo)..hi).map(|(&k, _)| k).collect();
            for k in hit {
                let s = spans.remove(&k).unwrap();
                if k < lo {
                    let src = s.src.clone();
                    spans.insert(k, Span { end: lo, src });
                }
                if s.end > hi {
                    let src = s.src.advance(hi - k);
                    spans.insert(hi, Span { end: s.end, src });
                }
            }
        }

        pub fn write_page(spans: &mut BTreeMap<u32, Span>, lo: u32, hi: u32, src: Src) {
            cut(spans, lo, hi);
            let (mut lo, mut hi) = (lo, hi);
            if src.is_unknown() {
                if let Some((&k, s)) = spans.range(..lo).next_back()
                    && s.end == lo
                    && s.src == src
                {
                    spans.remove(&k);
                    lo = k;
                }
                if spans.get(&hi).is_some_and(|s| s.src == src) {
                    hi = spans.remove(&hi).unwrap().end;
                }
            }
            spans.insert(lo, Span { end: hi, src });
        }
    }

    #[test]
    fn chunked_pages_hold_what_one_map_holds() {
        // Random writes and takes over three pages, runs short and long (over chunks and
        // pages), against the same done to one map a page; the runs, every lookup's answer
        // and the bytes read agree after each step.
        let lo0 = 0x8040_0000u32;
        let span = 3 << PAGE_SHIFT;
        let mut x = 7u32;
        let mut next = |n: u32| {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (x >> 8) % n
        };
        let mut img = Spans::default();
        let mut model: Vec<BTreeMap<u32, Span>> = vec![BTreeMap::new(); 3];
        let data = Archives::default();
        for step in 0..4000 {
            let a = lo0 + next(span);
            let len = match next(4) {
                0 => 1 + next(16),
                1 => 1 + next(1 << CHUNK_SHIFT),
                2 => 1 + next(3 << CHUNK_SHIFT),
                _ => 1 + next(1 << PAGE_SHIFT),
            };
            let b = (a + len).min(lo0 + span);
            if next(3) == 0 {
                let got = take(&mut img, a, b);
                let mut want = Vec::new();
                let mut p = a;
                while p < b {
                    let e = page_end(p).min(b);
                    let m = &mut model[page_of(p) - page_of(lo0)];
                    for (&k, s) in m.range(one_map::first(m, p)..e) {
                        let from = k.max(p);
                        want.push((from, s.end.min(e), s.src.advance(from - k)));
                    }
                    one_map::cut(m, p, e);
                    p = e;
                }
                assert_eq!(got, want, "step {step}: take {a:#x}..{b:#x}");
            } else {
                let src = match next(4) {
                    0 => Src::Unknown("a"),
                    1 => Src::Unknown("b"),
                    2 => Src::RenderTarget,
                    _ => bytes(&vec![next(256) as u8; len as usize]),
                };
                write(&mut img, a, b, src.clone());
                let mut p = a;
                while p < b {
                    let e = page_end(p).min(b);
                    let m = &mut model[page_of(p) - page_of(lo0)];
                    one_map::write_page(m, p, e, src.advance(p - a));
                    p = e;
                }
            }
            let runs: Vec<(u32, Span)> = img.iter().map(|(k, s)| (k, s.clone())).collect();
            let want: Vec<(u32, Span)> = (model.iter())
                .flat_map(|m| m.iter().map(|(&k, s)| (k, s.clone())))
                .collect();
            assert_eq!(runs, want, "step {step}");
            let q = lo0 + next(span);
            let (r, w) = (q.saturating_sub(next(5000)), q + next(5000));
            let got: Vec<u32> = img.range(r, w).map(|(k, _)| k).collect();
            let m = &model[page_of(q) - page_of(lo0)];
            assert_eq!(
                img.page(page_of(q)).map_or(q, |p| first(p, q)),
                one_map::first(m, q),
                "step {step}: first {q:#x}"
            );
            let mut want = Vec::new();
            let mut p = r.max(lo0);
            while p < w.min(lo0 + span) {
                let e = page_end(p).min(w);
                let m = &model[page_of(p) - page_of(lo0)];
                want.extend(m.range(one_map::first(m, p)..e).map(|(&k, _)| k));
                p = e;
            }
            assert_eq!(got, want, "step {step}: range {r:#x}..{w:#x}");
            let (mut out, mut known) = (vec![0; 64], vec![false; 64]);
            read(&img, &data, q, &mut out, &mut known);
            assert!(out.len() == 64 && known.len() == 64);
        }
        // A write copies its chunk alone: a snapshot shares the page's other chunks.
        let snap = img.clone();
        write(&mut img, lo0 + 0x10, lo0 + 0x20, Src::Unknown("c"));
        let (p, q) = (
            img.page(page_of(lo0)).unwrap(),
            snap.page(page_of(lo0)).unwrap(),
        );
        let shared = |i: usize| match (&p.chunks[i], &q.chunks[i]) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        assert!(!shared(0) && (1..CHUNKS).all(shared));
        // A restore takes what differs and leaves what's shared: a copy written apart, one
        // with pages past the state's, and one with fewer, each restored, hold the state's runs.
        let runs = |s: &Spans| s.iter().map(|(k, s)| (k, s.clone())).collect::<Vec<_>>();
        let mut apart = snap.clone();
        write(&mut apart, lo0 + 0x800, lo0 + 0x900, Src::Unknown("d"));
        let mut longer = img.clone();
        write(&mut longer, 0x8170_0000, 0x8170_0010, Src::Unknown("e"));
        let mut shorter = Spans::default();
        write(&mut shorter, lo0, lo0 + 4, Src::RenderTarget);
        for mut c in [apart, longer, shorter] {
            c.clone_from(&img);
            assert_eq!(runs(&c), runs(&img));
            assert_eq!(c.pages.len(), img.pages.len());
        }
        // The player's prediction: a copy restored from the state every tick, each written
        // apart in between, in the same chunks and in others. Restored, the copy holds the
        // state's runs; once both have written a chunk, neither shares it, so a write copies
        // nothing; a chunk neither wrote stays shared.
        let mut state = img.clone();
        let mut copy = state.clone();
        let chunk = |s: &Spans, a: u32| {
            let p = s.page(page_of(a)).unwrap();
            p.chunks[p.chunk_of(a)].clone().unwrap()
        };
        for t in 0..6u32 {
            let at = lo0 + 0x40 * t;
            write(&mut state, at, at + 8, bytes(&[t as u8; 8]));
            write(&mut copy, at + 4, at + 12, bytes(&[0xEE; 8]));
            write(
                &mut copy,
                lo0 + 0x2000 + t,
                lo0 + 0x2001 + t,
                Src::Unknown("f"),
            );
            copy.clone_from(&state);
            assert_eq!(runs(&copy), runs(&state), "tick {t}");
        }
        assert!(!Arc::ptr_eq(&chunk(&copy, lo0), &chunk(&state, lo0)));
        assert!(Arc::ptr_eq(
            &chunk(&copy, lo0 + 0x4000),
            &chunk(&state, lo0 + 0x4000)
        ));
        let page = |s: &Spans| s.pages[page_of(lo0)].clone().unwrap();
        assert!(
            Arc::strong_count(&page(&state)) == 2 && Arc::strong_count(&chunk(&state, lo0)) == 2
        );
    }

    #[test]
    fn writes_cut_older_runs_and_unknown_runs_join() {
        let data = Archives::default();
        let mut img = Image::power_on();
        img.write(0x8040_0100, 0x8040_0108, bytes(&[1, 2, 3, 4, 5, 6, 7, 8]));
        img.write(0x8040_0102, 0x8040_0104, bytes(&[9, 9]));
        let (b, k) = img.bytes(&data, 0x8040_00FE, 12);
        assert_eq!(b, [0, 0, 1, 2, 9, 9, 5, 6, 7, 8, 0, 0]);
        assert!(k.iter().all(|&k| k));
        img.unknown(0x8040_0105, 0x8040_0106);
        img.unknown(0x8040_0106, 0x8040_010A);
        img.end_scene();
        let (b, k) = img.bytes(&data, 0x8040_0100, 10);
        assert_eq!(b, [1, 2, 9, 9, 5, 0, 0, 0, 0, 0]);
        assert_eq!(
            k,
            [
                true, true, true, true, true, false, false, false, false, false
            ]
        );
        assert_eq!(img.runs().len(), 4);
    }

    /// A copy from the GPU keeps what memory held before it (Slippi's Dolphin leaves that
    /// there), through copies again over it, and a shadow's says which bytes it is.
    #[test]
    fn a_copy_keeps_the_bytes_before_it() {
        let data = Archives::default();
        let mut img = Image::power_on();
        img.write(0x8040_0400, 0x8040_0408, bytes(&[1, 2, 3, 4, 5, 6, 7, 8]));
        img.unknown(0x8040_0408, 0x8040_040C);
        img.end_scene();
        img.hold(0x8040_0402, 0x8040_040E, Src::Copied(Pixels::Shadow));
        img.hold(0x8040_0400, 0x8040_0404, Src::RenderTarget);
        img.hold(0x8040_0402, 0x8040_040E, Src::Copied(Pixels::ShadowVolume));
        let (b, k) = img.pre_copy_bytes(&data, 0x8040_0400, 16);
        assert_eq!(b, [1, 2, 3, 4, 5, 6, 7, 8, 0, 0, 0, 0, 0, 0, 0, 0]);
        let unknown = [false; 4];
        assert_eq!(k, [&[true; 8][..], &unknown, &[true; 4]].concat());
        assert_eq!(
            img.render_target(0x8040_0400, 16),
            [&[true; 14][..], &[false; 2]].concat()
        );
        let sh = img.copied_pixels(0x8040_0400, 16);
        assert_eq!(sh[..2], [None, None]);
        assert!(sh[2..14].iter().all(|&z| z == Some(Pixels::ShadowVolume)));
        // Written over and copied into again, it keeps the new bytes.
        img.put(0x8040_0400, &[9; 4]);
        img.hold(0x8040_0400, 0x8040_0404, Src::RenderTarget);
        let (b, _) = img.pre_copy_bytes(&data, 0x8040_0400, 6);
        assert_eq!(b, [9, 9, 9, 9, 5, 6]);
    }

    /// An object made over a copy's pixels gives them back with the copy's kind; a new copy
    /// of no known kind over them takes it away.
    #[test]
    fn pixels_given_back_keep_their_copy() {
        let mut img = Image::power_on();
        img.hold(0x8040_0500, 0x8040_0520, Src::Copied(Pixels::Shadow));
        img.release(0x8040_0500, 0x8040_0520);
        img.claim(0x8040_0500, 0x8040_0520, "a test");
        img.hold_kept_pixels(0x8040_0508, 0x8040_0510);
        img.release(0x8040_0500, 0x8040_0520);
        let c = img.copied_pixels(0x8040_0500, 0x20);
        assert_eq!(c[..8], [None; 8]);
        assert_eq!(c[8..16], [Some(Pixels::Shadow); 8]);
        img.hold(0x8040_0508, 0x8040_050C, Src::RenderTarget);
        img.hold_kept_pixels(0x8040_0508, 0x8040_050C);
        let c = img.copied_pixels(0x8040_0508, 8);
        assert_eq!(c, [[None; 4], [Some(Pixels::Shadow); 4]].concat());
        assert_eq!(Pixels::OpaqueRgb5a3.nonzero(0x8040_0504), Some(true));
        assert_eq!(Pixels::OpaqueRgb5a3.nonzero(0x8040_0505), None);
    }

    #[test]
    fn an_owner_hides_what_it_claims_until_it_says_what_it_wrote() {
        let data = Archives::default();
        let mut img = Image::power_on();
        img.write(0x8040_0200, 0x8040_0210, bytes(&[0xAA; 16]));
        img.end_scene();
        img.claim(0x8040_0200, 0x8040_0208, "a test");
        // A new object reads what the block held before its owner wrote it.
        let (b, k) = img.leftover_bytes(&data, 0x8040_0200, 16);
        assert_eq!(b, [0xAA; 16]);
        assert!(k.iter().all(|&k| k));
        let (_, k) = img.bytes(&data, 0x8040_0200, 16);
        assert_eq!(k, [[false; 8], [true; 8]].concat());
        img.put(0x8040_0200, &[1, 2, 3, 4]);
        img.release(0x8040_0200, 0x8040_0220);
        img.end_scene();
        let (b, k) = img.bytes(&data, 0x8040_0200, 16);
        assert_eq!(b[..4], [1, 2, 3, 4]);
        assert_eq!(b[8..], [0xAA; 8]);
        assert_eq!(k, [&[true; 4][..], &[false; 4], &[true; 8]].concat());
    }

    #[test]
    fn a_pool_object_taken_keeps_its_link_for_its_leftovers() {
        let data = Archives::default();
        let mut img = Image::power_on();
        img.word(0x8040_0300, 0x8012_3450);
        img.claim(0x8040_0300, 0x8040_0310, "a test");
        img.taken(0x8040_0300, 0x8012_3450);
        let (b, k) = img.leftover_bytes(&data, 0x8040_0300, 8);
        assert_eq!(b, [0x80, 0x12, 0x34, 0x50, 0, 0, 0, 0]);
        assert!(k.iter().all(|&k| k));
    }

    #[test]
    fn claims_can_leave_parts_of_a_piece() {
        let data = Archives::default();
        let mut img = Image::power_on();
        img.claim_next(&[(0, 4), (8, 0x10)]);
        img.claim_piece(0x8040_0400, 0xC, "a test");
        let (_, k) = img.bytes(&data, 0x8040_0400, 0x10);
        assert_eq!(k, [[false; 4], [true; 4], [false; 4], [true; 4]].concat());
    }

    #[test]
    fn runs_split_at_pages_and_snapshots_share_the_pages_not_written() {
        let data = Archives::default();
        let mut img = Image::power_on();
        img.write(0x8040_FFFC, 0x8041_0004, bytes(&[1, 2, 3, 4, 5, 6, 7, 8]));
        img.write(0x8050_0000, 0x8050_0004, bytes(&[9; 4]));
        assert_eq!(img.overlay.len(), 3);
        let (b, _) = img.bytes(&data, 0x8040_FFFC, 8);
        assert_eq!(b, [1, 2, 3, 4, 5, 6, 7, 8]);
        let snap = img.clone();
        img.unknown(0x8041_0000, 0x8041_0002);
        let (_, k) = img.bytes(&data, 0x8040_FFFC, 8);
        assert_eq!(k, [true, true, true, true, false, false, true, true]);
        let (b, k) = snap.bytes(&data, 0x8040_FFFC, 8);
        assert_eq!(b, [1, 2, 3, 4, 5, 6, 7, 8]);
        assert!(k.iter().all(|&k| k));
        // The pages the write didn't touch are the snapshot's.
        let shared =
            |i: usize| std::ptr::eq(img.overlay.page(i).unwrap(), snap.overlay.page(i).unwrap());
        assert!(shared(page_of(0x8040_FFFC)) && shared(page_of(0x8050_0000)));
        assert!(!shared(page_of(0x8041_0000)));
        // Outside main memory nothing is kept.
        img.write(0x100, 0x108, bytes(&[1; 8]));
        assert_eq!(img.bytes(&data, 0x100, 8).0, [0; 8]);
    }

    #[test]
    fn leftover_words_round_trip_through_their_handles() {
        let mut img = Image::power_on();
        for w in [
            0x8000_0000,
            0x80C6_51B8,
            0x817F_FFFC,
            0x3F80_0000,
            0xFFFF_FFFF,
        ] {
            let h = img.unknown_handle(w);
            assert!(h >= super::super::pool::UNKNOWN);
            assert_eq!(img.unknown_word(h), Some(w));
        }
    }

    #[test]
    fn a_word_written_reads_and_hashes_as_its_four_bytes() {
        // An allocator's word, held in place, against the same four bytes put as an object:
        // the same bytes read (whole and from a cut's tail), the same hash.
        let data = Archives::default();
        let (mut a, mut b) = (Image::power_on(), Image::power_on());
        a.word(0x8040_0010, 0x8123_4567);
        b.put(0x8040_0010, &0x8123_4567u32.to_be_bytes());
        for img in [&mut a, &mut b] {
            img.release(0x8040_000E, 0x8040_0012);
        }
        assert_eq!(
            a.bytes(&data, 0x8040_000C, 8),
            b.bytes(&data, 0x8040_000C, 8)
        );
        assert_eq!(a.bytes(&data, 0x8040_0012, 2).0, [0x45, 0x67]);
        let hash = |i: &Image| {
            let mut h = StateHasher::new();
            i.state_hash(&mut h);
            h.finish()
        };
        assert_eq!(hash(&a), hash(&b));
    }

    #[test]
    fn an_image_not_kept_hashes_as_nothing() {
        let mut h = StateHasher::new();
        Image::default().state_hash(&mut h);
        assert_eq!(h.finish(), StateHasher::new().finish());
    }

    #[test]
    fn places_and_copies_stay_bounded_across_scene_transitions() {
        use melee_data::archive::DataRef;

        let mut img = Image::power_on();
        let a = ArchiveId(1);
        let b = ArchiveId(2);
        let c = ArchiveId(3);

        // Repeated scene transitions loading the same archives (at identical and moved addresses)
        // and animation buffer copies must not grow `places` or `copies` unboundedly.
        for i in 0..50u32 {
            let moved = 0x8050_0000 + (i % 4) * 0x1000;
            img.hold(
                0x8040_0000,
                0x8040_1020,
                Src::File {
                    archive: a,
                    offset: 0,
                    base: 0x8040_0020,
                },
            );
            img.place(moved, 0x800, b);
            img.place_copy(0x8060_0020 + i * 0x40, 0x400, c);
            assert_eq!(img.copy_at(c), Some(0x8060_0020 + i * 0x40));
            img.end_scene();
            assert!(img.copies().is_empty());
            assert_eq!(img.copy_at(c), None);
        }
        assert_eq!(img.places().len(), 2);

        // `file_src`, `data_addr`, and `data_at` match the newest places.
        let da = DataRef {
            archive: a,
            offset: 0x100,
        };
        let db = DataRef {
            archive: b,
            offset: 0x40,
        };
        let b_base = 0x8050_1000;
        assert_eq!(img.data_addr(da), Some(0x8040_0120));
        assert_eq!(
            img.file_src(da),
            Some(Src::File {
                archive: a,
                offset: 0x120,
                base: 0x8040_0020,
            })
        );
        assert_eq!(img.data_addr(db), Some(b_base + 0x40));
        assert_eq!(img.data_at(0x8040_0120), Some(da));
        assert_eq!(img.data_at(b_base + 0x40), Some(db));
        assert_eq!(img.data_at(0x8050_0040), None);

        // Overlapping tombstone preservation: `b` at `x`, then `a` over `x`, then `a` moved to `y`.
        // A stale pointer into `x` still points into `a`'s freed copy (returns `None`), NOT `b`!
        let mut overlap = Image::power_on();
        overlap.place(0x8070_0000, 0x1000, b);
        overlap.place(0x8070_0000, 0x1000, a);
        overlap.place(0x8080_0000, 0x1000, a);
        assert_eq!(overlap.data_at(0x8070_0100), None);
        assert_eq!(
            overlap.data_at(0x8080_0100),
            Some(DataRef {
                archive: a,
                offset: 0x100,
            })
        );
        assert_eq!(
            overlap.data_addr(DataRef {
                archive: a,
                offset: 0x100,
            }),
            Some(0x8080_0100)
        );
        assert_eq!(
            overlap.data_addr(DataRef {
                archive: b,
                offset: 0x100,
            }),
            Some(0x8070_0100)
        );
    }

    #[test]
    fn fighter_sized_render_target_apply_and_runs_preserve_overlay_precedence() {
        let mut img = Image::power_on();
        let lo = 0x8040_0000;
        let len = 0x23ECusize; // Fighter::SIZE (9,196 bytes)
        // Base has render-target bytes covering [0x100, 0x2200), then a later non-RT span
        // overwrites [0x400, 0x1000).
        img.hold(lo + 0x100, lo + 0x2200, Src::RenderTarget);
        img.hold(
            lo + 0x400,
            lo + 0x1000,
            Src::Bytes {
                bytes: Arc::from(vec![0u8; 0xC00]),
                offset: 0,
            },
        );

        let mut bytes = vec![0xAAu8; len];
        img.apply_render_target(lo, &mut bytes, 0x55);
        for (i, &b) in bytes.iter().enumerate() {
            let want = if (0x100..0x400).contains(&i) || (0x1000..0x2200).contains(&i) {
                0x55
            } else {
                0xAA
            };
            assert_eq!(b, want, "mismatch at offset 0x{i:X}");
        }
        assert_eq!(
            img.render_target_runs(lo, len as u32),
            vec![(0x100, 0x400), (0x1000, 0x2200)]
        );
    }
}
