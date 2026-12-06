//! Packs of saved calls: one file per capture directory (`calls.pack` in it) holding every
//! distinct page of the calls' memory once, compressed in small blocks, and each call's name,
//! registers and the pages its memory is made of. The calls of one run share nearly all their
//! memory, so a pack is tens of times smaller than the `.call` files it replaces, and reading a
//! call from it is copying pages: each block is decompressed once per process and shared.
//!
//! [`Capture::read`](crate::Capture::read) and [`call_files`] read packs and directories
//! alike, the pack first: a call's path stays `DIR/NAME.call` whether the file or the pack
//! holds it. `pack-calls DIR...` makes a pack from a directory's `.call` files and checks that
//! every call reads back byte for byte.
//!
//! The file, in little-endian words: `MHDCALLS`, the version, the page size (0x1000), the pages
//! per block and the index's length; the index, compressed: the blocks' lengths, the number of
//! calls and each call's name, head (`Call::to_bytes` without its memory), memory and locked
//! cache lengths and page ids (0 for a page of zeros, else 1 + the page's place in the blocks),
//! each id xor the previous call's at the same place; then the blocks, each its pages
//! compressed together.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use ssbm_rt::capture::Call;

/// A pack's name in the directory whose calls it holds.
pub const FILE_NAME: &str = "calls.pack";

const MAGIC: &[u8; 8] = b"MHDCALLS";
const VERSION: u32 = 1;
const PAGE: usize = 0x1000;
/// Cap on the decompressed pack index (must accommodate large real capture packs such as
/// `calls/items/debug1/calls.pack`, whose uncompressed index is ~84.2 MiB, while still rejecting
/// multi-gigabyte decompression bombs).
const MAX_INDEX_BYTES: usize = 512 * 1024 * 1024;
const MAX_MEM1_LEN: usize = 32 * 1024 * 1024;
const MAX_LOCKED_LEN: usize = 1024 * 1024;

/// The page id of a page of zeros, which isn't stored.
const ZERO: u32 = 0;

/// A pack read back: its calls without their memory, and its pages, decompressed a block at a
/// time when first read.
pub struct Pack {
    path: PathBuf,
    calls: Vec<Packed>,
    by_name: HashMap<String, usize>,
    pages_per_block: usize,
    /// Each block's compressed bytes, as ranges of `data`.
    blocks: Vec<std::ops::Range<usize>>,
    data: Vec<u8>,
    decoded: Vec<OnceLock<Result<Box<[u8]>, String>>>,
}

/// A call in a pack: its file name, the call without its memory, and its memory's pages.
struct Packed {
    name: String,
    head: Call,
    mem1_len: usize,
    locked_len: usize,
    pages: Vec<u32>,
}

fn u32_at(b: &[u8], at: &mut usize) -> io::Result<u32> {
    let v = b
        .get(*at..*at + 4)
        .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "a pack cut short"))?;
    *at += 4;
    Ok(u32::from_le_bytes(v.try_into().unwrap()))
}

fn bytes_at<'b>(b: &'b [u8], at: &mut usize, n: usize) -> io::Result<&'b [u8]> {
    let v = b
        .get(*at..*at + n)
        .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "a pack cut short"))?;
    *at += n;
    Ok(v)
}

fn bad(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_owned())
}

impl Pack {
    pub fn open(path: &Path) -> io::Result<Pack> {
        let data = std::fs::read(path)?;
        let mut at = 0;
        if bytes_at(&data, &mut at, 8)? != MAGIC {
            return Err(bad("not a pack of calls"));
        }
        if u32_at(&data, &mut at)? != VERSION {
            return Err(bad("a pack of another version"));
        }
        if u32_at(&data, &mut at)? as usize != PAGE {
            return Err(bad("a pack of another page size"));
        }
        let pages_per_block = u32_at(&data, &mut at)? as usize;
        if pages_per_block == 0
            || pages_per_block
                .checked_mul(PAGE)
                .is_none_or(|b| b > 256 * 1024 * 1024)
        {
            return Err(bad("a pack's pages-per-block is invalid"));
        }
        let index_len = u32_at(&data, &mut at)? as usize;
        let index_src = bytes_at(&data, &mut at, index_len)?;
        let mut decoder = zstd::stream::Decoder::new(index_src)?;
        let mut index = Vec::new();
        decoder
            .by_ref()
            .take((MAX_INDEX_BYTES + 1) as u64)
            .read_to_end(&mut index)?;
        if index.len() > MAX_INDEX_BYTES {
            return Err(bad("a pack's index exceeds the size limit"));
        }
        let mut i = 0;
        let n_blocks = u32_at(&index, &mut i)? as usize;
        if n_blocks > (index.len() - i) / 4 {
            return Err(bad("a pack's block count exceeds its index"));
        }
        // Every compressed zstd block consumes at least one payload byte.
        if n_blocks > data.len().saturating_sub(at) {
            return Err(bad("a pack's block count exceeds its payload"));
        }
        // Cap initial table reservations so a corrupt decompressed index cannot reserve hundreds of
        // megabytes before validating the first entry; valid large packs grow cleanly as entries
        // validate.
        const INITIAL_TABLE_CAP: usize = 4096;
        let mut blocks = Vec::with_capacity(n_blocks.min(INITIAL_TABLE_CAP));
        for _ in 0..n_blocks {
            let len = u32_at(&index, &mut i)? as usize;
            if len == 0 {
                return Err(bad("a pack's block is empty"));
            }
            let end = at
                .checked_add(len)
                .ok_or_else(|| bad("a pack's block range overflows"))?;
            if end > data.len() {
                return Err(bad("a pack's block runs past the file"));
            }
            blocks.push(at..end);
            at = end;
        }
        if at != data.len() {
            return Err(bad("a pack's blocks don't end where it does"));
        }
        let n_calls = u32_at(&index, &mut i)? as usize;
        if n_calls > (index.len() - i) / 16 {
            return Err(bad("a pack's call count exceeds its index"));
        }
        let mut calls: Vec<Packed> = Vec::with_capacity(n_calls.min(INITIAL_TABLE_CAP));
        for _ in 0..n_calls {
            let n = u32_at(&index, &mut i)? as usize;
            let name = String::from_utf8(bytes_at(&index, &mut i, n)?.to_vec())
                .map_err(|_| bad("a call's name isn't UTF-8"))?;
            let n = u32_at(&index, &mut i)? as usize;
            let head = Call::from_bytes(bytes_at(&index, &mut i, n)?)
                .ok_or_else(|| bad("a call's head"))?;
            let mem1_len = u32_at(&index, &mut i)? as usize;
            let locked_len = u32_at(&index, &mut i)? as usize;
            if mem1_len > MAX_MEM1_LEN || locked_len > MAX_LOCKED_LEN {
                return Err(bad("a call's memory length exceeds bounds"));
            }
            let n = mem1_len
                .div_ceil(PAGE)
                .checked_add(locked_len.div_ceil(PAGE))
                .ok_or_else(|| bad("a call's page count overflows"))?;
            if n > (index.len() - i) / 4 {
                return Err(bad("a call's page count exceeds the index"));
            }
            // Each call's page ids are stored as their difference (xor) from the previous
            // call's at the same place, which are mostly the same.
            let prev = calls.last().map(|c| &c.pages[..]);
            let mut pages = Vec::with_capacity(n.min(INITIAL_TABLE_CAP));
            for k in 0..n {
                let d = u32_at(&index, &mut i)?;
                let p = prev.and_then(|p| p.get(k)).copied().unwrap_or(0);
                pages.push(d ^ p);
            }
            if pages
                .iter()
                .any(|&p| p != ZERO && (p as usize - 1) / pages_per_block >= n_blocks)
            {
                return Err(bad("a page outside the pack"));
            }
            calls.push(Packed {
                name,
                head,
                mem1_len,
                locked_len,
                pages,
            });
        }
        let by_name = calls
            .iter()
            .enumerate()
            .map(|(i, c)| (c.name.clone(), i))
            .collect();
        let decoded = (0..n_blocks).map(|_| OnceLock::new()).collect();
        Ok(Pack {
            path: path.to_owned(),
            calls,
            by_name,
            pages_per_block,
            blocks,
            data,
            decoded,
        })
    }

    /// The calls' file names (`NAME-callN.call`), in the order they were packed.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.calls.iter().map(|c| c.name.as_str())
    }

    pub fn len(&self) -> usize {
        self.calls.len()
    }

    pub fn is_empty(&self) -> bool {
        self.calls.is_empty()
    }

    fn try_page(&self, id: u32) -> io::Result<&[u8]> {
        let k = id as usize - 1;
        let (b, within) = (k / self.pages_per_block, k % self.pages_per_block);
        let decoded = self.decoded[b].get_or_init(|| {
            zstd::bulk::decompress(
                &self.data[self.blocks[b].clone()],
                self.pages_per_block * PAGE,
            )
            .map(Vec::into_boxed_slice)
            .map_err(|e| format!("{}: block {b}: {e}", self.path.display()))
        });
        let block = decoded
            .as_ref()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.clone()))?;
        let start = within.saturating_mul(PAGE);
        let end = start.saturating_add(PAGE);
        block.get(start..end).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{}: page {id} (offset {start}..{end}) exceeds decoded block {b} length {}",
                    self.path.display(),
                    block.len()
                ),
            )
        })
    }

    /// The call saved as `name`, with its memory, returning an error on corrupt or truncated blocks.
    pub fn try_call(&self, name: &str) -> io::Result<Option<Call>> {
        let Some(&idx) = self.by_name.get(name) else {
            return Ok(None);
        };
        let c = &self.calls[idx];
        let mut mem = vec![0u8; c.pages.len() * PAGE];
        for (dst, &id) in mem.as_chunks_mut::<PAGE>().0.iter_mut().zip(&c.pages) {
            if id != ZERO {
                dst.copy_from_slice(self.try_page(id)?);
            }
        }
        let mem1_pages = c.mem1_len.div_ceil(PAGE) * PAGE;
        let mut locked = mem.split_off(mem1_pages);
        locked.truncate(c.locked_len);
        mem.truncate(c.mem1_len);
        Ok(Some(Call {
            mem1: mem,
            locked,
            regs: c.head.regs.clone(),
            ..c.head
        }))
    }

    /// The call saved as `name`, with its memory.
    pub fn call(&self, name: &str) -> Option<Call> {
        match self.try_call(name) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("pack read error: {e}");
                None
            }
        }
    }
}

/// The pack in `dir`, opened once per process and shared, or `None` when there's none.
pub fn in_dir(dir: &Path) -> Option<Arc<Pack>> {
    type Open = Mutex<HashMap<PathBuf, Option<Arc<Pack>>>>;
    static OPEN: OnceLock<Open> = OnceLock::new();
    // One pack however the directory is named.
    let path = dir.canonicalize().ok()?.join(FILE_NAME);
    let cache = OPEN.get_or_init(Default::default);
    if let Some(found) = cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&path)
        .cloned()
    {
        return found;
    }
    // Open outside the cache lock so I/O and decompression neither block other callers nor
    // poison `OPEN` if a pack is corrupt.
    let loaded = path
        .is_file()
        .then(|| Arc::new(Pack::open(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))));
    let mut open = cache.lock().unwrap_or_else(|e| e.into_inner());
    open.entry(path).or_insert(loaded).clone()
}

/// The call saved at `path` (`DIR/NAME.call`) when `DIR`'s pack holds it, returning an error if
/// the pack entry exists but fails to decode.
pub fn try_read(path: &Path) -> io::Result<Option<Call>> {
    let Some(pack) = path.parent().and_then(in_dir) else {
        return Ok(None);
    };
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return Ok(None);
    };
    pack.try_call(name)
}

/// The call saved at `path` (`DIR/NAME.call`) when `DIR`'s pack holds it.
pub fn read(path: &Path) -> Option<Call> {
    let pack = in_dir(path.parent()?)?;
    pack.call(path.file_name()?.to_str()?)
}

/// What `dir` holds, as paths: its entries, and its pack's calls as the `DIR/NAME.call` files
/// they were, sorted; none when the directory isn't there.
pub fn entries(dir: impl AsRef<Path>) -> Vec<PathBuf> {
    let dir = dir.as_ref();
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    if let Some(pack) = in_dir(dir) {
        v.extend(pack.names().map(|n| dir.join(n)));
    }
    v.sort();
    v.dedup();
    v
}

/// The saved calls in `dir` ([`entries`] that are `.call` files).
pub fn call_files(dir: impl AsRef<Path>) -> Vec<PathBuf> {
    let mut v = entries(dir);
    v.retain(|p| p.extension().is_some_and(|x| x == "call"));
    v
}

/// What `dir` holds for the checks, to say why one found no saved calls: whether it's there,
/// and its pack's and `.call` files' calls.
pub fn holdings(dir: impl AsRef<Path>) -> String {
    let dir = dir.as_ref();
    if !dir.is_dir() {
        return format!("{} isn't there", dir.display());
    }
    let files = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().is_some_and(|x| x == "call"))
        .count();
    match in_dir(dir) {
        Some(pack) => format!(
            "{} holds a {FILE_NAME} of {} calls and {files} .call files",
            dir.display(),
            pack.len()
        ),
        None => format!(
            "{} holds no {FILE_NAME} and {files} .call files",
            dir.display()
        ),
    }
}

/// Whether the call saved at `path` is there, as a file or in its directory's pack.
pub fn exists(path: &Path) -> bool {
    path.is_file()
        || path.parent().and_then(in_dir).is_some_and(|pack| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| pack.by_name.contains_key(n))
        })
}

/// Writes a pack of calls added one at a time; [`Writer::finish`] writes the file.
pub struct Writer {
    pages_per_block: usize,
    level: i32,
    /// Distinct pages so far, by a hash of their bytes.
    by_hash: HashMap<u64, Vec<u32>>,
    raw: Vec<u8>,
    /// Compressed blocks so far, and the pages not yet in one.
    blocks: Vec<Vec<u8>>,
    index: Vec<u8>,
    prev: Vec<u32>,
    calls: u32,
}

fn hash_page(p: &[u8]) -> u64 {
    // FNV-style over words: only to find candidates, which are compared byte for byte.
    let mut h: u64 = 0xCBF2_9CE4_8422_2325;
    for w in p.as_chunks::<8>().0 {
        h = (h ^ u64::from_le_bytes(*w)).wrapping_mul(0x0000_0100_0000_01B3);
        h ^= h >> 29;
    }
    h
}

impl Writer {
    /// A writer compressing `pages_per_block` pages together at zstd level `level`.
    pub fn new(pages_per_block: usize, level: i32) -> Writer {
        Writer {
            pages_per_block,
            level,
            by_hash: HashMap::new(),
            raw: Vec::new(),
            blocks: Vec::new(),
            index: Vec::new(),
            prev: Vec::new(),
            calls: 0,
        }
    }

    fn page_id(&mut self, page: &[u8]) -> u32 {
        let mut full = [0u8; PAGE];
        full[..page.len()].copy_from_slice(page);
        if full.iter().all(|&b| b == 0) {
            return ZERO;
        }
        let h = hash_page(&full);
        let ids = self.by_hash.entry(h).or_default();
        for &id in ids.iter() {
            let k = (id - 1) as usize;
            if self.raw[k * PAGE..(k + 1) * PAGE] == full {
                return id;
            }
        }
        let id = (self.raw.len() / PAGE) as u32 + 1;
        ids.push(id);
        self.raw.extend_from_slice(&full);
        let done = self.blocks.len() * self.pages_per_block;
        if self.raw.len() / PAGE - done == self.pages_per_block {
            self.seal();
        }
        id
    }

    /// Compresses the pages not yet in a block.
    fn seal(&mut self) {
        let start = self.blocks.len() * self.pages_per_block * PAGE;
        if start < self.raw.len() {
            let block = zstd::bulk::compress(&self.raw[start..], self.level).expect("zstd");
            self.blocks.push(block);
        }
    }

    /// Adds the call saved as `name`.
    pub fn add(&mut self, name: &str, call: &Call) {
        let ids: Vec<u32> = call
            .mem1
            .chunks(PAGE)
            .chain(call.locked.chunks(PAGE))
            .collect::<Vec<_>>()
            .into_iter()
            .map(|p| self.page_id(p))
            .collect();
        let head = Call {
            mem1: Vec::new(),
            locked: Vec::new(),
            regs: call.regs.clone(),
            ..*call
        }
        .to_bytes();
        let ix = &mut self.index;
        ix.extend((name.len() as u32).to_le_bytes());
        ix.extend(name.as_bytes());
        ix.extend((head.len() as u32).to_le_bytes());
        ix.extend(&head);
        ix.extend((call.mem1.len() as u32).to_le_bytes());
        ix.extend((call.locked.len() as u32).to_le_bytes());
        for (k, &id) in ids.iter().enumerate() {
            let p = self.prev.get(k).copied().unwrap_or(0);
            ix.extend((id ^ p).to_le_bytes());
        }
        self.prev = ids;
        self.calls += 1;
    }

    /// Distinct pages so far.
    pub fn pages(&self) -> usize {
        self.raw.len() / PAGE
    }

    /// Writes the pack to `out`.
    pub fn finish(mut self, out: &mut impl Write) -> io::Result<()> {
        self.seal();
        let mut index = Vec::new();
        index.extend((self.blocks.len() as u32).to_le_bytes());
        for b in &self.blocks {
            index.extend((b.len() as u32).to_le_bytes());
        }
        index.extend(self.calls.to_le_bytes());
        index.extend(&self.index);
        let index = zstd::bulk::compress(&index, 19)?;
        out.write_all(MAGIC)?;
        for w in [
            VERSION,
            PAGE as u32,
            self.pages_per_block as u32,
            index.len() as u32,
        ] {
            out.write_all(&w.to_le_bytes())?;
        }
        out.write_all(&index)?;
        for b in &self.blocks {
            out.write_all(b)?;
        }
        out.flush()
    }
}

/// A `.call` file's bytes: the call as `Call::to_bytes` makes it.
pub fn call_file_bytes(path: &Path) -> io::Result<Vec<u8>> {
    let mut packed = Vec::new();
    std::fs::File::open(path)?.read_to_end(&mut packed)?;
    zstd::decode_all(&packed[..])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A saved call with `mem1` and `locked` and registers made from `seed`, as its file holds
    /// it (`Call::to_bytes`' layout).
    fn call(seed: u32, mem1: &[u8], locked: &[u8]) -> Call {
        let mut b = Vec::new();
        let words = |b: &mut Vec<u8>, v: &[u32]| v.iter().for_each(|w| b.extend(w.to_le_bytes()));
        b.extend(b"SSBMCALL");
        words(&mut b, &[1, 0x8000_6000 + seed, 0, 1, 0x8000_7000, seed]);
        b.extend(1.5f64.to_bits().to_le_bytes());
        words(&mut b, &(0..32).map(|i| i * seed).collect::<Vec<_>>());
        for i in 0..64u64 {
            b.extend((i as f64 * 0.25).to_bits().to_le_bytes());
        }
        words(&mut b, &[seed, 2, 3, 4, 5, 6]);
        words(&mut b, &[7; 8]);
        b.extend(u64::from(seed).to_le_bytes());
        words(&mut b, &[1, 912, seed]);
        words(&mut b, &[mem1.len() as u32, locked.len() as u32]);
        b.extend(mem1);
        b.extend(locked);
        Call::from_bytes(&b).expect("a saved call")
    }

    /// Calls that share pages, have pages of zeros and a short last page come back from a pack
    /// byte for byte, under their names.
    #[test]
    fn calls_read_back() {
        let page = |k: u8| -> Vec<u8> { (0..PAGE).map(|i| (i as u8).wrapping_mul(k)).collect() };
        let mut a = [page(3), page(5), vec![0; PAGE], page(3)].concat();
        a.extend(&page(9)[..100]);
        let mut b = a.clone();
        b[PAGE + 7] ^= 0x40;
        let calls = [
            ("f-call1.call", call(1, &a, &page(7)[..0x40])),
            ("f-call2.call", call(2, &b, &page(7)[..0x40])),
            ("g-call1.call", call(3, &vec![0; 3 * PAGE], &[])),
        ];
        let mut w = Writer::new(2, 3);
        for (name, c) in &calls {
            w.add(name, c);
        }
        assert_eq!(w.pages(), 5, "each distinct page once, no page of zeros");
        let mut file = Vec::new();
        w.finish(&mut file).unwrap();
        let dir = std::env::temp_dir().join(format!("melee-capture-pack-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(FILE_NAME);
        std::fs::write(&path, &file).unwrap();
        let pack = Pack::open(&path).unwrap();
        assert_eq!(
            pack.names().collect::<Vec<_>>(),
            calls.iter().map(|c| c.0).collect::<Vec<_>>()
        );
        for (name, c) in &calls {
            assert_eq!(pack.call(name).unwrap().to_bytes(), c.to_bytes(), "{name}");
        }
        assert!(pack.call("h-call1.call").is_none());
        drop(pack);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn corrupt_pack_zero_pages_per_block_and_short_final_block_error_cleanly() {
        let dir =
            std::env::temp_dir().join(format!("melee-capture-pack-corrupt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // 1. pages_per_block == 0 must error in Pack::open instead of dividing by zero.
        let mut zero_ppb = Vec::new();
        zero_ppb.extend_from_slice(MAGIC);
        zero_ppb.extend_from_slice(&VERSION.to_le_bytes());
        zero_ppb.extend_from_slice(&(PAGE as u32).to_le_bytes());
        zero_ppb.extend_from_slice(&0u32.to_le_bytes());
        zero_ppb.extend_from_slice(&0u32.to_le_bytes());
        let p_zero = dir.join("zero.pack");
        std::fs::write(&p_zero, &zero_ppb).unwrap();
        assert!(Pack::open(&p_zero).is_err());

        // 2. Page ID referencing a slot past the decoded length of a short final block must
        // return an error from `try_call` (and `None` from `call`) instead of panicking.
        let head_bytes = call(1, &[], &[]).to_bytes();
        let block0 = zstd::bulk::compress(&vec![0xABu8; PAGE], 1).unwrap();
        let mut index = Vec::new();
        index.extend_from_slice(&1u32.to_le_bytes()); // n_blocks = 1
        index.extend_from_slice(&(block0.len() as u32).to_le_bytes());
        index.extend_from_slice(&1u32.to_le_bytes()); // n_calls = 1
        let name = b"short.call";
        index.extend_from_slice(&(name.len() as u32).to_le_bytes());
        index.extend_from_slice(name);
        index.extend_from_slice(&(head_bytes.len() as u32).to_le_bytes());
        index.extend_from_slice(&head_bytes);
        index.extend_from_slice(&(PAGE as u32).to_le_bytes()); // mem1_len = 1 page
        index.extend_from_slice(&0u32.to_le_bytes()); // locked_len = 0
        index.extend_from_slice(&2u32.to_le_bytes()); // page id 2 -> within = 1 >= 1 page in block0!
        let c_index = zstd::bulk::compress(&index, 1).unwrap();
        let mut short_pack = Vec::new();
        short_pack.extend_from_slice(MAGIC);
        short_pack.extend_from_slice(&VERSION.to_le_bytes());
        short_pack.extend_from_slice(&(PAGE as u32).to_le_bytes());
        short_pack.extend_from_slice(&4u32.to_le_bytes()); // pages_per_block = 4
        short_pack.extend_from_slice(&(c_index.len() as u32).to_le_bytes());
        short_pack.extend_from_slice(&c_index);
        short_pack.extend_from_slice(&block0);
        let p_short = dir.join("short.pack");
        std::fs::write(&p_short, &short_pack).unwrap();
        let pack = Pack::open(&p_short).unwrap();
        assert!(pack.try_call("short.call").is_err());
        assert!(pack.call("short.call").is_none());

        // 3. Implausibly large mem1_len in index must be rejected in Pack::open.
        let mut big_index = Vec::new();
        big_index.extend_from_slice(&0u32.to_le_bytes()); // n_blocks = 0
        big_index.extend_from_slice(&1u32.to_le_bytes()); // n_calls = 1
        big_index.extend_from_slice(&(name.len() as u32).to_le_bytes());
        big_index.extend_from_slice(name);
        big_index.extend_from_slice(&(head_bytes.len() as u32).to_le_bytes());
        big_index.extend_from_slice(&head_bytes);
        big_index.extend_from_slice(&((MAX_MEM1_LEN + PAGE) as u32).to_le_bytes());
        big_index.extend_from_slice(&0u32.to_le_bytes());
        let c_big = zstd::bulk::compress(&big_index, 1).unwrap();
        let mut big_pack = Vec::new();
        big_pack.extend_from_slice(MAGIC);
        big_pack.extend_from_slice(&VERSION.to_le_bytes());
        big_pack.extend_from_slice(&(PAGE as u32).to_le_bytes());
        big_pack.extend_from_slice(&4u32.to_le_bytes());
        big_pack.extend_from_slice(&(c_big.len() as u32).to_le_bytes());
        big_pack.extend_from_slice(&c_big);
        let p_big = dir.join("big.pack");
        std::fs::write(&p_big, &big_pack).unwrap();
        assert!(Pack::open(&p_big).is_err());

        // 4. Corrupt index claiming many blocks whose very first block runs past EOF must fail
        // cleanly without eagerly reserving full count-scale tables.
        let fake_blocks: u32 = 250_000;
        let mut fake_index = Vec::with_capacity(4 + fake_blocks as usize * 4);
        fake_index.extend_from_slice(&fake_blocks.to_le_bytes());
        fake_index.extend_from_slice(&1_000_000u32.to_le_bytes()); // block 0 runs past EOF
        fake_index.resize(4 + fake_blocks as usize * 4, 0);
        let c_fake = zstd::bulk::compress(&fake_index, 1).unwrap();
        let mut fake_pack = Vec::new();
        fake_pack.extend_from_slice(MAGIC);
        fake_pack.extend_from_slice(&VERSION.to_le_bytes());
        fake_pack.extend_from_slice(&(PAGE as u32).to_le_bytes());
        fake_pack.extend_from_slice(&4u32.to_le_bytes());
        fake_pack.extend_from_slice(&(c_fake.len() as u32).to_le_bytes());
        fake_pack.extend_from_slice(&c_fake);
        let p_fake = dir.join("fake-blocks.pack");
        std::fs::write(&p_fake, &fake_pack).unwrap();
        assert!(Pack::open(&p_fake).is_err());

        // 5. Zero-length block entries must be rejected so a corrupt index cannot grow `blocks`
        // and `decoded` without consuming payload bytes.
        let mut zero_index = Vec::new();
        zero_index.extend_from_slice(&2u32.to_le_bytes()); // n_blocks = 2
        zero_index.extend_from_slice(&0u32.to_le_bytes()); // block 0 len = 0
        zero_index.extend_from_slice(&4u32.to_le_bytes()); // block 1 len = 4
        zero_index.extend_from_slice(&0u32.to_le_bytes()); // n_calls = 0
        let c_zero = zstd::bulk::compress(&zero_index, 1).unwrap();
        let mut zero_pack = Vec::new();
        zero_pack.extend_from_slice(MAGIC);
        zero_pack.extend_from_slice(&VERSION.to_le_bytes());
        zero_pack.extend_from_slice(&(PAGE as u32).to_le_bytes());
        zero_pack.extend_from_slice(&4u32.to_le_bytes());
        zero_pack.extend_from_slice(&(c_zero.len() as u32).to_le_bytes());
        zero_pack.extend_from_slice(&c_zero);
        zero_pack.extend_from_slice(&[0u8; 4]);
        let p_zero = dir.join("zero-block.pack");
        std::fs::write(&p_zero, &zero_pack).unwrap();
        assert!(Pack::open(&p_zero).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
