//! HAL's DAT archives (`sysdolphin/baselib/archive.c`): a data block of big-endian structures,
//! a relocation table naming the words that are pointers, and public and extern symbols.
//!
//! The original adds the block's address to every relocated word (`HSD_ArchiveParse`).
//! Here the data stays as it was on disc and a pointer stays an offset into the block; the
//! relocation table tells a pointer to offset 0 from a null. An archive is immutable game
//! data, shared rather than snapshotted.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

/// An archive among those loaded, numbered in load order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ArchiveId(pub u16);

/// A place in a loaded archive's data: what a pointer into game data becomes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DataRef {
    pub archive: ArchiveId,
    pub offset: u32,
}

impl DataRef {
    #[inline]
    pub fn at(self, offset: u32) -> DataRef {
        DataRef {
            archive: self.archive,
            offset: self.offset + offset,
        }
    }
}

/// The archives loaded so far. Load order decides their ids, so a game's loads number them
/// the same every time; archives are shared, never part of a snapshot.
#[derive(Debug, Default)]
pub struct Archives {
    list: Vec<Arc<Archive>>,
}

impl Clone for Archives {
    fn clone(&self) -> Self {
        Self {
            list: self.list.clone(),
        }
    }

    fn clone_from(&mut self, source: &Self) {
        self.list.truncate(source.list.len());
        for (dst, src) in self.list.iter_mut().zip(&source.list) {
            if !Arc::ptr_eq(dst, src) {
                *dst = Arc::clone(src);
            }
        }
        if source.list.len() > self.list.len() {
            self.list
                .extend(source.list[self.list.len()..].iter().cloned());
        }
    }
}

/// Whether archives holding the same data share one block of it ([`share_data`]).
static SHARE_DATA: AtomicBool = AtomicBool::new(false);
/// Per-fingerprint bucket with a monotonic generation counter so re-locking on a dedup miss can
/// insert in O(1) whenever no concurrent writer modified the bucket while unlocked.
#[derive(Default)]
struct SharedBucket {
    generation: u64,
    entries: Vec<Weak<Vec<u8>>>,
}

/// Shared data blocks bucketed by `(len, fingerprint)` as long as an archive holds them.
struct SharedBlocks {
    map: HashMap<(usize, u64), SharedBucket>,
    sweep_at: usize,
    next_gen: u64,
}

impl SharedBlocks {
    const INITIAL_SWEEP_AT: usize = 256;

    fn new() -> Self {
        Self {
            map: HashMap::new(),
            sweep_at: Self::INITIAL_SWEEP_AT,
            next_gen: 0,
        }
    }

    fn bump_gen(&mut self) -> u64 {
        self.next_gen = self.next_gen.wrapping_add(1);
        if self.next_gen == 0 {
            self.next_gen = 1;
        }
        self.next_gen
    }

    fn maybe_sweep(&mut self) {
        if self.map.len() > self.sweep_at {
            self.map.retain(|_, bucket| {
                bucket.entries.retain(|w| w.strong_count() > 0);
                !bucket.entries.is_empty()
            });
            self.sweep_at = (self.map.len().saturating_mul(2)).max(Self::INITIAL_SWEEP_AT);
        }
    }
}

fn shared_blocks() -> &'static Mutex<SharedBlocks> {
    static SHARED: OnceLock<Mutex<SharedBlocks>> = OnceLock::new();
    SHARED.get_or_init(|| Mutex::new(SharedBlocks::new()))
}

/// Fast O(1) bucket fingerprint over the ends and middle of `b` (exact byte equality is still
/// verified inside the bucket).
fn fingerprint(b: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64 ^ (b.len() as u64);
    let mix = |h: &mut u64, slice: &[u8]| {
        for &byte in slice {
            *h = (*h ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        }
    };
    if b.len() <= 192 {
        mix(&mut h, b);
    } else {
        let mid = b.len() / 2;
        mix(&mut h, &b[..64]);
        mix(&mut h, &b[mid - 32..mid + 32]);
        mix(&mut h, &b[b.len() - 64..]);
    }
    h
}

/// From now on, archives made in the process whose data blocks hold the same bytes share one
/// block: a process holding several sessions at once (the player's tests, cold-start drawing
/// ahead, or a replay beside a console session set aside) keeps one copy of identical disc files.
/// The bytes alone are shared: each archive stays its own, with its own [`Archive::serial`], so a
/// memo keyed by one holds nothing another session worked out. Off by default.
pub fn share_data() {
    SHARE_DATA.store(true, Ordering::Relaxed);
}

/// Deduplicates an archive data block without holding the global mutex across full payload
/// comparisons or buffer copies.
fn share_or_insert<T: AsRef<[u8]>>(
    input: T,
    into_arc: impl FnOnce(T) -> Arc<Vec<u8>>,
) -> Arc<Vec<u8>> {
    let slice = input.as_ref();
    let key = (slice.len(), fingerprint(slice));
    // Phase 1: snapshot candidate Arcs and bucket generation under the lock, then compare
    // payloads unlocked.
    let (mut seen_gen, mut checked): (u64, Vec<Arc<Vec<u8>>>) = {
        let mut shared = shared_blocks().lock().unwrap_or_else(|p| p.into_inner());
        shared.maybe_sweep();
        shared
            .map
            .get_mut(&key)
            .map(|bucket| {
                bucket.entries.retain(|w| w.strong_count() > 0);
                (
                    bucket.generation,
                    bucket.entries.iter().filter_map(Weak::upgrade).collect(),
                )
            })
            .unwrap_or((0, Vec::new()))
    };
    if let Some(found) = checked.iter().find(|a| a.as_slice() == slice) {
        return Arc::clone(found);
    }
    // Prepare the owned buffer outside the lock.
    let candidate = into_arc(input);
    let mut checked_ptrs: std::collections::HashSet<usize> = std::collections::HashSet::new();
    loop {
        let newcomers: Vec<Arc<Vec<u8>>> = {
            let mut shared = shared_blocks().lock().unwrap_or_else(|p| p.into_inner());
            let current_gen = shared.map.get(&key).map_or(0, |b| b.generation);
            if current_gen == seen_gen {
                // Common uncontended path: no other writer touched or recreated this bucket while
                // unlocked (generations come from a table-wide monotonic sequence).
                let next_gen = shared.bump_gen();
                let bucket = shared.map.entry(key).or_default();
                bucket.generation = next_gen;
                bucket.entries.push(Arc::downgrade(&candidate));
                return candidate;
            }
            let next_gen_if_empty = {
                let bucket = shared.map.entry(key).or_default();
                bucket.entries.retain(|w| w.strong_count() > 0);
                if checked_ptrs.is_empty() {
                    checked_ptrs.extend(checked.iter().map(|a| Arc::as_ptr(a) as usize));
                }
                let mut unseen = Vec::new();
                for arc in bucket.entries.iter().filter_map(Weak::upgrade) {
                    if !checked_ptrs.contains(&(Arc::as_ptr(&arc) as usize)) {
                        unseen.push(arc);
                    }
                }
                seen_gen = bucket.generation;
                unseen
            };
            if next_gen_if_empty.is_empty() {
                let next_gen = shared.bump_gen();
                let bucket = shared.map.entry(key).or_default();
                bucket.generation = next_gen;
                bucket.entries.push(Arc::downgrade(&candidate));
                return candidate;
            }
            next_gen_if_empty
        };
        if let Some(found) = newcomers
            .iter()
            .find(|a| a.as_slice() == candidate.as_slice())
        {
            return Arc::clone(found);
        }
        for arc in newcomers {
            checked_ptrs.insert(Arc::as_ptr(&arc) as usize);
            checked.push(arc);
        }
    }
}

/// `b` as an archive's data block.
fn data_block(b: &[u8]) -> Arc<Vec<u8>> {
    if !SHARE_DATA.load(Ordering::Relaxed) {
        return Arc::new(b.to_vec());
    }
    share_or_insert(b, |b| Arc::new(b.to_vec()))
}

/// Owned `b` as an archive's data block without copying its buffer.
fn data_block_owned(b: Vec<u8>) -> Arc<Vec<u8>> {
    if !SHARE_DATA.load(Ordering::Relaxed) {
        return Arc::new(b);
    }
    share_or_insert(b, Arc::new)
}

impl Archives {
    pub fn add(&mut self, archive: Archive) -> ArchiveId {
        let id = u16::try_from(self.list.len()).expect("archive table exceeds u16::MAX");
        self.list.push(Arc::new(archive));
        ArchiveId(id)
    }

    #[inline]
    pub fn get(&self, id: ArchiveId) -> &Archive {
        &self.list[id.0 as usize]
    }

    /// Archive `id` of `from` among these: the same file added here before (a raw file's
    /// bytes, [`Archives::find_raw`]), else the archive itself, shared.
    pub fn share(&mut self, from: &Archives, id: ArchiveId) -> ArchiveId {
        let a = &from.list[id.0 as usize];
        let raw = a.relocs.is_empty() && a.header == [0; HEADER];
        if let Some(found) = raw.then(|| self.find_raw_arc(&a.data)).flatten() {
            return found;
        }
        let id = u16::try_from(self.list.len()).expect("archive table exceeds u16::MAX");
        self.list.push(Arc::clone(a));
        ArchiveId(id)
    }

    /// Like [`Archives::find_raw`], short-circuiting byte comparisons when two archives already
    /// share the same `Arc<Vec<u8>>` allocation (`share_data` / prior `share`).
    fn find_raw_arc(&self, file: &Arc<Vec<u8>>) -> Option<ArchiveId> {
        self.list
            .iter()
            .position(|a| {
                a.data.len() == file.len()
                    && a.relocs.is_empty()
                    && a.header == [0; HEADER]
                    && (Arc::ptr_eq(&a.data, file) || *a.data == **file)
            })
            .map(|i| ArchiveId(i as u16))
    }

    /// The raw file ([`Archive::raw`]) holding exactly `file`, if one was added.
    pub fn find_raw(&self, file: &[u8]) -> Option<ArchiveId> {
        self.list
            .iter()
            .position(|a| {
                a.data.len() == file.len()
                    && a.relocs.is_empty()
                    && a.header == [0; HEADER]
                    && a.data.as_slice() == file
            })
            .map(|i| ArchiveId(i as u16))
    }

    /// The pointer stored at `r`, in the same archive.
    #[inline]
    pub fn ptr(&self, r: DataRef) -> Option<DataRef> {
        self.get(r.archive).ptr(r.offset).map(|offset| DataRef {
            archive: r.archive,
            offset,
        })
    }

    #[inline]
    pub fn u8(&self, r: DataRef) -> u8 {
        self.get(r.archive).u8(r.offset)
    }

    #[inline]
    pub fn u16(&self, r: DataRef) -> u16 {
        self.get(r.archive).u16(r.offset)
    }

    #[inline]
    pub fn u32(&self, r: DataRef) -> u32 {
        self.get(r.archive).u32(r.offset)
    }

    #[inline]
    pub fn f32(&self, r: DataRef) -> f32 {
        self.get(r.archive).f32(r.offset)
    }
}

/// `HSD_ArchiveHeader`'s size.
const HEADER: usize = 0x20;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ArchiveError {
    #[error("the header gives a size of {header:#x}, but the file is {file:#x}")]
    SizeMismatch { header: u32, file: usize },
    #[error("the file ends inside its tables")]
    Truncated,
}

/// A parsed archive.
#[derive(Clone, Debug)]
pub struct Archive {
    /// The file's header (`HSD_ArchiveHeader`), as on disc.
    header: [u8; HEADER],
    /// Immutable; shared by archives holding the same bytes under [`share_data`].
    data: Arc<Vec<u8>>,
    /// The file's bytes after the data block (its tables and symbol names), then the bytes
    /// that followed it where it was read from ([`Archive::parse_in`]): what a buffer the
    /// file is copied into holds past the data.
    tail: Box<[u8]>,
    /// Offsets of the words that hold pointers, sorted.
    relocs: Box<[u32]>,
    /// The aligned ones again, one bit per word of the data, for reading a pointer without a
    /// search.
    pointer_words: Box<[u64]>,
    publics: Box<[(String, u32)]>,
    /// Extern symbols: their names and the first slot of each chain that refers to them.
    externs: Box<[(String, u32)]>,
    /// A number no other archive made in this process has (its clones share it, as they
    /// share its bytes): what tells two archives' data apart where an [`ArchiveId`] can't, as
    /// in memo tables that outlive a match.
    serial: u64,
}

/// The next [`Archive::serial`].
fn next_serial() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// A bit per aligned in-bounds word of a `len`-byte data block, set for the words `relocs` names.
fn pointer_words(relocs: &[u32], len: usize) -> Box<[u64]> {
    let mut bits = vec![0u64; len.div_ceil(4 * 64)];
    for &r in relocs
        .iter()
        .filter(|&&r| r % 4 == 0 && (r as usize).checked_add(4).is_some_and(|e| e <= len))
    {
        let word = (r / 4) as usize;
        if let Some(b) = bits.get_mut(word / 64) {
            *b |= 1 << (word % 64);
        }
    }
    bits.into()
}

fn be32(b: &[u8], at: usize) -> Result<u32, ArchiveError> {
    b.get(at..at + 4)
        .map(|w| u32::from_be_bytes(w.try_into().unwrap()))
        .ok_or(ArchiveError::Truncated)
}

impl Archive {
    /// Parses a DAT file, `HSD_ArchiveParse`.
    #[doc(alias = "HSD_ArchiveParse")]
    pub fn parse(file: &[u8]) -> Result<Archive, ArchiveError> {
        Archive::parse_in(file, &[])
    }

    /// Parses a DAT file that `after` followed where it was read from (another file's next
    /// bytes), keeping those bytes as what a copy longer than the file brings along.
    pub fn parse_in(file: &[u8], after: &[u8]) -> Result<Archive, ArchiveError> {
        let header = be32(file, 0)?;
        if header as usize != file.len() {
            return Err(ArchiveError::SizeMismatch {
                header,
                file: file.len(),
            });
        }
        let (data_size, nb_reloc, nb_public, nb_extern) = (
            be32(file, 4)?,
            be32(file, 8)?,
            be32(file, 0xC)?,
            be32(file, 0x10)?,
        );
        let data_end = HEADER
            .checked_add(data_size as usize)
            .ok_or(ArchiveError::Truncated)?;
        let data = file.get(HEADER..data_end).ok_or(ArchiveError::Truncated)?;
        let mut at = data_end;
        let reloc_bytes = (nb_reloc as usize)
            .checked_mul(4)
            .ok_or(ArchiveError::Truncated)?;
        if reloc_bytes > file.len() - at {
            return Err(ArchiveError::Truncated);
        }
        let mut relocs = Vec::with_capacity(nb_reloc as usize);
        for _ in 0..nb_reloc {
            relocs.push(be32(file, at)?);
            at += 4;
        }
        let mut table = |n: u32| -> Result<Vec<(u32, u32)>, ArchiveError> {
            let bytes = (n as usize).checked_mul(8).ok_or(ArchiveError::Truncated)?;
            if bytes > file.len() - at {
                return Err(ArchiveError::Truncated);
            }
            let mut v = Vec::with_capacity(n as usize);
            for _ in 0..n {
                v.push((be32(file, at)?, be32(file, at + 4)?));
                at += 8;
            }
            Ok(v)
        };
        let publics = table(nb_public)?;
        let externs = table(nb_extern)?;
        let (publics, externs) = if publics.is_empty() && externs.is_empty() {
            (Box::default(), Box::default())
        } else {
            let symbols = file.get(at..).unwrap_or(&[]);
            // Scan only referenced symbol offsets bounded by the remaining cumulative decoded
            // symbol budget, avoiding an O(tail_len) scratch allocation on padded tails.
            const MAX_SYMBOL_BYTES: usize = 16 * 1024 * 1024;
            let mut total_sym_bytes = 0usize;
            let mut decode_symbols = |entries: &[(u32, u32)],
                                      check_data_bounds: bool|
             -> Result<Box<[(String, u32)]>, ArchiveError> {
                let mut out = Vec::with_capacity(entries.len());
                for &(off, sym) in entries {
                    if check_data_bounds && (off as usize) > data.len() {
                        return Err(ArchiveError::Truncated);
                    }
                    let remaining = MAX_SYMBOL_BYTES - total_sym_bytes;
                    let tail = symbols.get(sym as usize..).ok_or(ArchiveError::Truncated)?;
                    let limit = tail.len().min(remaining.saturating_add(1));
                    let len = tail[..limit]
                        .iter()
                        .position(|&b| b == 0)
                        .ok_or(ArchiveError::Truncated)?;
                    let s = &tail[..len];
                    total_sym_bytes = total_sym_bytes
                        .checked_add(s.len())
                        .filter(|&n| n <= MAX_SYMBOL_BYTES)
                        .ok_or(ArchiveError::Truncated)?;
                    out.push((String::from_utf8_lossy(s).into_owned(), off));
                }
                Ok(out.into_boxed_slice())
            };
            let publics = decode_symbols(&publics, true)?;
            let externs = decode_symbols(&externs, false)?;
            (publics, externs)
        };
        relocs.sort_unstable();
        Ok(Archive {
            header: file[..HEADER].try_into().unwrap(),
            tail: [&file[data_end..], after].concat().into(),
            pointer_words: pointer_words(&relocs, data.len()),
            data: data_block(data),
            relocs: relocs.into(),
            publics,
            externs,
            serial: next_serial(),
        })
    }

    /// A file that isn't a DAT archive (the sound bank's `smash2.sem`), whole, as a data
    /// block with no relocations or symbols.
    pub fn raw(file: &[u8]) -> Archive {
        Archive {
            header: [0; HEADER],
            data: data_block(file),
            tail: Box::default(),
            relocs: Box::default(),
            pointer_words: Box::default(),
            publics: Box::default(),
            externs: Box::default(),
            serial: next_serial(),
        }
    }

    /// Like [`Archive::raw`], taking ownership of `file` to avoid copying large payloads
    /// (such as `.mth` movies, `.hps` songs, and `.ssm` sound banks).
    pub fn raw_owned(file: Vec<u8>) -> Archive {
        Archive {
            header: [0; HEADER],
            data: data_block_owned(file),
            tail: Box::default(),
            relocs: Box::default(),
            pointer_words: Box::default(),
            publics: Box::default(),
            externs: Box::default(),
            serial: next_serial(),
        }
    }

    /// The data block.
    #[inline]
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// A number this archive (and its clones) alone has among those made in this process.
    #[inline]
    pub fn serial(&self) -> u64 {
        self.serial
    }

    /// The byte at `offset` of the file as it was read, header first, before relocation:
    /// none past the bytes read with it.
    pub fn file_byte(&self, offset: u32) -> Option<u8> {
        let o = offset as usize;
        match o.checked_sub(HEADER) {
            None => Some(self.header[o]),
            Some(d) if d < self.data.len() => Some(self.data[d]),
            Some(d) => self.tail.get(d - self.data.len()).copied(),
        }
    }

    /// The offset of a public symbol's data, `HSD_ArchiveGetPublicAddress`.
    #[doc(alias = "HSD_ArchiveGetPublicAddress")]
    pub fn public(&self, name: &str) -> Option<u32> {
        self.publics.iter().find(|p| p.0 == name).map(|p| p.1)
    }

    /// Public symbols and their offsets, in table order.
    pub fn publics(&self) -> impl Iterator<Item = (&str, u32)> {
        self.publics.iter().map(|p| (p.0.as_str(), p.1))
    }

    /// An extern symbol's name, `HSD_ArchiveGetExtern`.
    #[doc(alias = "HSD_ArchiveGetExtern")]
    pub fn extern_name(&self, index: usize) -> Option<&str> {
        self.externs.get(index).map(|e| e.0.as_str())
    }

    /// Relocations at offsets no pointer can have (not a multiple of 4). The original adds
    /// the archive's load address to the four bytes there all the same, so reads that overlap
    /// one depend on where the archive was loaded; code that reads near one must say how it
    /// reproduces that.
    pub fn unaligned_relocs(&self) -> impl Iterator<Item = u32> + '_ {
        self.relocs.iter().copied().filter(|r| r % 4 != 0)
    }

    /// Where its pointers are, ascending.
    pub fn relocs(&self) -> &[u32] {
        &self.relocs
    }

    /// Whether the word at `offset` is a pointer.
    #[inline]
    pub fn is_pointer(&self, offset: u32) -> bool {
        if offset & 3 == 0 {
            let word = (offset >> 2) as usize;
            if let Some(&bits) = self.pointer_words.get(word >> 6)
                && (offset as usize)
                    .checked_add(4)
                    .is_some_and(|e| e <= self.data.len())
            {
                return (bits >> (word & 63)) & 1 != 0;
            }
        }
        self.is_pointer_slow(offset)
    }

    #[cold]
    #[inline(never)]
    fn is_pointer_slow(&self, offset: u32) -> bool {
        self.relocs.binary_search(&offset).is_ok()
    }

    /// The word at `offset` as a pointer: the offset it points at, or `None` for a null or
    /// out-of-bounds relocation slot.
    #[inline]
    pub fn ptr(&self, offset: u32) -> Option<u32> {
        if !self.is_pointer(offset) {
            return None;
        }
        let o = offset as usize;
        let end = o.checked_add(4)?;
        let bytes = self.data.get(o..end)?;
        Some(u32::from_be_bytes(bytes.try_into().unwrap()))
    }

    #[inline]
    pub fn u8(&self, offset: u32) -> u8 {
        self.data[offset as usize]
    }

    #[inline]
    pub fn u16(&self, offset: u32) -> u16 {
        let o = offset as usize;
        u16::from_be_bytes([self.data[o], self.data[o + 1]])
    }

    #[inline]
    pub fn u32(&self, offset: u32) -> u32 {
        let o = offset as usize;
        u32::from_be_bytes(self.data[o..o + 4].try_into().unwrap())
    }

    #[inline]
    pub fn f32(&self, offset: u32) -> f32 {
        f32::from_bits(self.u32(offset))
    }

    /// The slots an extern symbol's references chain through, `HSD_ArchiveLocateExtern`:
    /// each slot holds the offset of the next, ending at a value past the data. The game
    /// writes the symbol's address into each; here the caller resolves them.
    #[doc(alias = "HSD_ArchiveLocateExtern")]
    pub fn extern_slots(&self, name: &str) -> Vec<u32> {
        let Some(&(_, first)) = self.externs.iter().find(|e| e.0 == name) else {
            return Vec::new();
        };
        let mut slots = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut offset = first;
        while offset != u32::MAX
            && (offset as usize)
                .checked_add(4)
                .is_some_and(|end| end <= self.data.len())
            && seen.insert(offset)
        {
            slots.push(offset);
            offset = self.u32(offset);
        }
        slots
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Under [`share_data`], archives made from the same bytes share one data block, each with a
    /// serial of its own; one byte different (even outside the fingerprint's sampled slices) isn't
    /// shared; and a block nothing holds is let go.
    #[test]
    fn the_same_data_is_shared_and_its_archives_arent() {
        share_data();
        let bytes: Vec<u8> = (0..4096u32)
            .map(|i| (i * 7 + i / 256 + 0x5A) as u8)
            .collect();
        let (mut a, mut b) = (Archives::default(), Archives::default());
        let x = a.add(Archive::raw(&bytes));
        let y = b.add(Archive::raw(&bytes));
        assert!(Arc::ptr_eq(&a.get(x).data, &b.get(y).data), "one block");
        assert_ne!(
            a.get(x).serial(),
            b.get(y).serial(),
            "archives of their own"
        );
        // Flip a byte outside the first/mid/last 64-byte fingerprint slices to verify full equality.
        let mut other = bytes.clone();
        other[100] ^= 1;
        assert_eq!(
            fingerprint(&bytes),
            fingerprint(&other),
            "same bucket fingerprint"
        );
        let z = b.add(Archive::raw(&other));
        assert!(!Arc::ptr_eq(&a.get(x).data, &b.get(z).data), "another byte");
        assert_eq!(b.get(z).data(), other);
        let block = Arc::downgrade(&a.get(x).data);
        drop(a);
        assert_eq!(block.strong_count(), 1, "held by the other archive");
        drop(b);
        assert_eq!(block.strong_count(), 0, "let go with its last archive");
    }

    /// The bitmap answers as the search does: aligned words, unaligned relocations, and
    /// relocations past the data's end.
    #[test]
    fn pointer_words_agree_with_the_relocations() {
        let relocs = vec![0, 4, 8, 252, 256, 1002, 4096, 5000, 8188, 9000, 9001];
        let mut a = Archive::raw(&[0; 8192]);
        a.pointer_words = pointer_words(&relocs, a.data.len());
        a.relocs = relocs.clone().into();
        for offset in 0..10_000 {
            assert_eq!(
                a.is_pointer(offset),
                relocs.binary_search(&offset).is_ok(),
                "{offset}"
            );
        }
    }

    #[test]
    fn malformed_header_counts_are_rejected_without_oom() {
        let mut header = [0u8; HEADER];
        header[0..4].copy_from_slice(&(HEADER as u32).to_be_bytes());
        // Huge nb_reloc claiming 4 GiB of relocs in a 32-byte file.
        header[8..12].copy_from_slice(&0x3FFF_FFFFu32.to_be_bytes());
        assert!(matches!(
            Archive::parse(&header),
            Err(ArchiveError::Truncated)
        ));

        // Huge nb_public.
        header[8..12].fill(0);
        header[0xC..0x10].copy_from_slice(&0x1FFF_FFFFu32.to_be_bytes());
        assert!(matches!(
            Archive::parse(&header),
            Err(ArchiveError::Truncated)
        ));
    }

    #[test]
    fn extern_slots_stops_on_tail_bounds_and_cycles() {
        // 6-byte data block: offset 0 -> 4 (4 + 4 > 6, must stop without panicking).
        let mut data = vec![0u8; 6];
        data[0..4].copy_from_slice(&4u32.to_be_bytes());
        let mut a = Archive::raw(&data);
        a.externs = Box::new([("tail".into(), 0), ("cycle".into(), 0)]);
        assert_eq!(a.extern_slots("tail"), vec![0]);

        // Self-cycle at offset 0 -> 0 must terminate in one step.
        let mut cyc = vec![0u8; 8];
        cyc[0..4].copy_from_slice(&4u32.to_be_bytes());
        cyc[4..8].copy_from_slice(&0u32.to_be_bytes());
        let mut b = Archive::raw(&cyc);
        b.externs = Box::new([("cycle".into(), 0)]);
        assert_eq!(b.extern_slots("cycle"), vec![0, 4]);
    }

    #[test]
    fn share_deduplicates_raw_archives_by_arc_and_by_bytes() {
        let mut src = Archives::default();
        let a = src.add(Archive::raw(&[1, 2, 3, 4]));
        let mut dst = Archives::default();
        let first = dst.share(&src, a);
        let second = dst.share(&src, a);
        assert_eq!(first, second);
        assert!(Arc::ptr_eq(&dst.get(first).data, &src.get(a).data));

        // Identical bytes in a distinct Arc still deduplicate to the existing slot.
        let mut other = Archives::default();
        let b = other.add(Archive::raw(&[1, 2, 3, 4]));
        assert_eq!(dst.share(&other, b), first);
    }

    #[test]
    fn parse_rejects_out_of_range_public_offset_and_skips_padded_tail_without_symbols() {
        // 1. Archive with 1 public symbol whose data offset exceeds the 4-byte data block.
        let mut bad = vec![0u8; HEADER + 4 + 8 + 4];
        let bad_len = bad.len() as u32;
        bad[0..4].copy_from_slice(&bad_len.to_be_bytes());
        bad[4..8].copy_from_slice(&4u32.to_be_bytes()); // data_size = 4
        bad[8..12].copy_from_slice(&0u32.to_be_bytes()); // nb_reloc = 0
        bad[12..16].copy_from_slice(&1u32.to_be_bytes()); // nb_public = 1
        bad[16..20].copy_from_slice(&0u32.to_be_bytes()); // nb_extern = 0
        // Public entry at HEADER + 4: offset = 8 (> data.len() = 4), sym = 0.
        bad[HEADER + 4..HEADER + 8].copy_from_slice(&8u32.to_be_bytes());
        bad[HEADER + 8..HEADER + 12].copy_from_slice(&0u32.to_be_bytes());
        bad[HEADER + 12..HEADER + 15].copy_from_slice(b"foo");
        assert!(matches!(Archive::parse(&bad), Err(ArchiveError::Truncated)));

        // 2. Archive with 0 publics/externs and a large zero-padded tail parses cleanly.
        let mut padded = vec![0u8; HEADER + 4 + 65_536];
        let padded_len = padded.len() as u32;
        padded[0..4].copy_from_slice(&padded_len.to_be_bytes());
        padded[4..8].copy_from_slice(&4u32.to_be_bytes());
        let parsed = Archive::parse(&padded).expect("padded archive without symbols");
        assert_eq!(parsed.data().len(), 4);
        assert_eq!(parsed.publics().count(), 0);
    }

    #[test]
    fn archives_clone_from_reuses_vec_and_matching_arcs() {
        let mut src = Archives::default();
        let a = src.add(Archive::raw(&[1, 2, 3, 4]));
        let b = src.add(Archive::raw(&[5, 6, 7, 8]));

        let mut dst = src.clone();
        let ptr_before = dst.list.as_ptr();
        let cap_before = dst.list.capacity();
        dst.clone_from(&src);
        assert_eq!(dst.list.as_ptr(), ptr_before);
        assert_eq!(dst.list.capacity(), cap_before);
        assert!(Arc::ptr_eq(
            &dst.list[a.0 as usize],
            &src.list[a.0 as usize]
        ));
        assert!(Arc::ptr_eq(
            &dst.list[b.0 as usize],
            &src.list[b.0 as usize]
        ));

        // Shrink and re-grow reusing capacity.
        let mut shorter = Archives::default();
        shorter.list.push(Arc::clone(&src.list[a.0 as usize]));
        dst.clone_from(&shorter);
        assert_eq!(dst.list.len(), 1);
        assert_eq!(dst.list.as_ptr(), ptr_before);
        dst.clone_from(&src);
        assert_eq!(dst.list.len(), 2);
        assert_eq!(dst.list.as_ptr(), ptr_before);
    }

    #[test]
    fn is_pointer_agrees_with_relocs_when_data_len_not_multiple_of_four_and_symbols_are_strict() {
        // 1. Non-4-multiple data length (8190) with a 4-aligned relocation at 8188 crossing the end.
        let data_len = 8190usize;
        let reloc = 8188u32;
        let mut dat = vec![0u8; HEADER + data_len + 4];
        let total = dat.len() as u32;
        dat[0..4].copy_from_slice(&total.to_be_bytes());
        dat[4..8].copy_from_slice(&(data_len as u32).to_be_bytes());
        dat[8..12].copy_from_slice(&1u32.to_be_bytes());
        dat[HEADER + data_len..HEADER + data_len + 4].copy_from_slice(&reloc.to_be_bytes());
        let a = Archive::parse(&dat).expect("non-multiple-of-4 archive parses");
        assert!(a.is_pointer(reloc));
        assert_eq!(a.ptr(reloc), None);

        // 2. Symbol table validation: past-end offset and unterminated string fail; empty NUL string passes.
        let make_sym_dat = |sym_off: u32, sym_bytes: &[u8]| {
            let mut buf = vec![0u8; HEADER + 4 + 8 + sym_bytes.len()];
            let len = buf.len() as u32;
            buf[0..4].copy_from_slice(&len.to_be_bytes());
            buf[4..8].copy_from_slice(&4u32.to_be_bytes());
            buf[12..16].copy_from_slice(&1u32.to_be_bytes());
            buf[HEADER + 4..HEADER + 8].copy_from_slice(&0u32.to_be_bytes());
            buf[HEADER + 8..HEADER + 12].copy_from_slice(&sym_off.to_be_bytes());
            buf[HEADER + 12..].copy_from_slice(sym_bytes);
            buf
        };
        assert!(matches!(
            Archive::parse(&make_sym_dat(99, b"ok\0")),
            Err(ArchiveError::Truncated)
        ));
        assert!(matches!(
            Archive::parse(&make_sym_dat(0, b"unterminated")),
            Err(ArchiveError::Truncated)
        ));
        let empty = Archive::parse(&make_sym_dat(0, b"\0")).expect("valid empty symbol");
        assert_eq!(empty.publics().collect::<Vec<_>>(), vec![("", 0)]);
    }
}
