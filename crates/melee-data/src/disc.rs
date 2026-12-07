//! The player's Melee NTSC 1.02 disc, through nod (ISO, RVZ, CISO, GCZ and the rest), or restored
//! from an NKit image ([`crate::nkit`]).

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use nod::common::PartitionKind;
use nod::disc::fst::{Fst, Node};

use crate::nkit::NKitError;
use nod::read::{DiscOptions, DiscReader, PartitionMeta, PartitionOptions, PartitionReader};

/// Maximum single file size read from a disc into memory (1.5 GiB; covers retail Melee's
/// 488,622,656-byte `MvOmake15.mth` and full GameCube mini-DVD capacity with modded headroom,
/// while blocking corrupt multi-GB FST lengths).
const MAX_DISC_FILE_BYTES: u32 = 1536 * 1024 * 1024;

/// Opens `path` nonblockingly on Unix and rejects non-regular files (directories, FIFOs,
/// sockets) with [`std::io::ErrorKind::InvalidInput`] so disc and tool readers never hang on a
/// Unix FIFO with no writer.
fn open_regular_disc_file(path: &Path) -> Result<(std::fs::File, std::fs::Metadata), DiscError> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NONBLOCK);
    }
    let file = opts.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(DiscError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "disc image path is not a regular file",
        )));
    }
    Ok((file, meta))
}

/// Reads a regular file whole without blocking on a Unix FIFO.
pub fn read_regular_file(path: impl AsRef<Path>) -> std::io::Result<Vec<u8>> {
    let (mut file, meta) = open_regular_disc_file(path.as_ref()).map_err(|e| match e {
        DiscError::Io(io) => io,
        other => std::io::Error::other(other),
    })?;
    let mut out = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    file.read_to_end(&mut out)?;
    Ok(out)
}

/// Validates CISO, GCZ, WIA, RVZ, WBFS, TGC, and NFS container headers before handing `path` to
/// `nod`, catching zero/huge block sizes, shift overflows, non-monotonic offset tables, and
/// implausible table counts before `nod` panics or allocates gigabytes.
pub(crate) fn preflight_disc_image(path: &Path) -> Result<(), DiscError> {
    const CISO_MAGIC: [u8; 4] = *b"CISO";
    const GCZ_MAGIC: [u8; 4] = [0x01, 0xC0, 0x0B, 0xB1];
    const WIA_MAGIC: [u8; 4] = *b"WIA\x01";
    const RVZ_MAGIC: [u8; 4] = *b"RVZ\x01";
    const WBFS_MAGIC: [u8; 4] = *b"WBFS";
    const TGC_MAGIC: [u8; 4] = [0xAE, 0x0F, 0x38, 0xA2];
    const NFS_MAGIC: [u8; 4] = *b"EGGS";
    const SECTOR_SIZE: u64 = 0x8000;
    const MAX_BLOCK_SIZE: u32 = 64 * 1024 * 1024;
    const MAX_GCZ_BLOCKS: u32 = 2_000_000;
    const MAX_WIA_DISC_SIZE: u32 = 4096;
    const MAX_WIA_PARTITIONS: u32 = 64;
    const MAX_WIA_RAW_DATA: u32 = 65_536;
    const MAX_WIA_GROUPS: u32 = 2_000_000;
    const MAX_WIA_TABLE_BYTES: u32 = 32 * 1024 * 1024;
    const MAX_TGC_SECTION: u32 = 64 * 1024 * 1024;

    let invalid = |msg: &'static str| {
        DiscError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, msg))
    };
    let le32 = |b: &[u8], at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
    let le64 = |b: &[u8], at: usize| u64::from_le_bytes(b[at..at + 8].try_into().unwrap());
    let be32 = |b: &[u8], at: usize| u32::from_be_bytes(b[at..at + 4].try_into().unwrap());
    let be64 = |b: &[u8], at: usize| u64::from_be_bytes(b[at..at + 8].try_into().unwrap());

    let (mut file, meta) = open_regular_disc_file(path)?;
    let file_len = meta.len();
    if file_len < 4 {
        return Ok(());
    }
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic)?;

    if magic == CISO_MAGIC {
        if file_len < SECTOR_SIZE {
            return Err(invalid("truncated CISO header"));
        }
        let mut bs = [0u8; 4];
        file.read_exact(&mut bs)?;
        let block_size = u32::from_le_bytes(bs);
        if block_size == 0
            || !u64::from(block_size).is_multiple_of(SECTOR_SIZE)
            || block_size > MAX_BLOCK_SIZE
        {
            return Err(invalid("invalid CISO block size"));
        }
    } else if magic == GCZ_MAGIC {
        if file_len < 32 {
            return Err(invalid("truncated GCZ header"));
        }
        let mut hdr = [0u8; 32];
        hdr[..4].copy_from_slice(&magic);
        file.read_exact(&mut hdr[4..])?;
        let compressed_size = le64(&hdr, 8);
        let block_size = le32(&hdr, 24);
        let block_count = le32(&hdr, 28);
        if block_size == 0 || block_size > MAX_BLOCK_SIZE || block_count > MAX_GCZ_BLOCKS {
            return Err(invalid("invalid GCZ block geometry"));
        }
        let table_bytes = u64::from(block_count)
            .checked_mul(12)
            .and_then(|n| n.checked_add(32))
            .ok_or_else(|| invalid("GCZ table overflow"))?;
        if table_bytes > file_len {
            return Err(invalid("truncated GCZ block table"));
        }
        if block_count > 0 {
            const CHUNK: usize = 4096;
            let mut buf = vec![0u8; (block_count as usize).min(CHUNK) * 8];
            let mut prev: Option<u64> = None;
            let mut remaining = block_count as usize;
            while remaining > 0 {
                let n = remaining.min(CHUNK);
                file.read_exact(&mut buf[..n * 8])?;
                for i in 0..n {
                    let off = le64(&buf, i * 8) & !(1u64 << 63);
                    if let Some(p) = prev
                        && (off < p || off - p > u64::from(block_size))
                    {
                        return Err(invalid("corrupt GCZ block offset table"));
                    }
                    prev = Some(off);
                }
                remaining -= n;
            }
            if let Some(last) = prev
                && (compressed_size < last || compressed_size - last > u64::from(block_size))
            {
                return Err(invalid("corrupt GCZ final block span"));
            }
        }
    } else if magic == WIA_MAGIC || magic == RVZ_MAGIC {
        if file_len < 0x48 {
            return Err(invalid("truncated WIA/RVZ header"));
        }
        let mut hdr = [0u8; 0x48];
        hdr[..4].copy_from_slice(&magic);
        file.read_exact(&mut hdr[4..])?;
        let disc_size = be32(&hdr, 0x0C);
        if disc_size == 0
            || disc_size > MAX_WIA_DISC_SIZE
            || 0x48u64
                .checked_add(u64::from(disc_size))
                .is_none_or(|end| end > file_len)
        {
            return Err(invalid("invalid WIA/RVZ disc header size"));
        }
        let mut disc = [0u8; 0xDC];
        let to_read = (disc_size as usize).min(disc.len());
        file.read_exact(&mut disc[..to_read])?;
        let chunk_size = be32(&disc, 0x0C);
        if chunk_size < SECTOR_SIZE as u32 || chunk_size > MAX_BLOCK_SIZE {
            return Err(invalid("invalid WIA/RVZ chunk size"));
        }
        let num_partitions = be32(&disc, 0x90);
        let partition_type_size = be32(&disc, 0x94);
        let partition_offset = be64(&disc, 0x98);
        let part_bytes = u64::from(num_partitions)
            .checked_mul(u64::from(partition_type_size))
            .ok_or_else(|| invalid("WIA/RVZ partition table overflow"))?;
        if num_partitions > MAX_WIA_PARTITIONS
            || partition_offset
                .checked_add(part_bytes)
                .is_none_or(|end| end > file_len)
        {
            return Err(invalid("corrupt WIA/RVZ partition table"));
        }
        let num_raw_data = be32(&disc, 0xB4);
        let raw_data_offset = be64(&disc, 0xB8);
        let raw_data_size = be32(&disc, 0xC0);
        if num_raw_data > MAX_WIA_RAW_DATA
            || raw_data_size > MAX_WIA_TABLE_BYTES
            || raw_data_offset
                .checked_add(u64::from(raw_data_size))
                .is_none_or(|end| end > file_len)
        {
            return Err(invalid("corrupt WIA/RVZ raw data table"));
        }
        let num_groups = be32(&disc, 0xC4);
        let group_offset = be64(&disc, 0xC8);
        let group_size = be32(&disc, 0xD0);
        if num_groups > MAX_WIA_GROUPS
            || group_size > MAX_WIA_TABLE_BYTES
            || group_offset
                .checked_add(u64::from(group_size))
                .is_none_or(|end| end > file_len)
        {
            return Err(invalid("corrupt WIA/RVZ group table"));
        }
    } else if magic == WBFS_MAGIC {
        if file_len < 12 {
            return Err(invalid("truncated WBFS header"));
        }
        let mut hdr = [0u8; 12];
        hdr[..4].copy_from_slice(&magic);
        file.read_exact(&mut hdr[4..])?;
        let num_sectors = be32(&hdr, 4);
        let sector_shift = hdr[8];
        let block_shift = hdr[9];
        // Sector size must exceed the 12-byte header and stay bounded; block_shift >= 15 prevents
        // underflow in `nod`'s `NUM_WII_SECTORS >> (block_size_shift - 15)`.
        if !(9..=26).contains(&sector_shift) || !(15..=26).contains(&block_shift) {
            return Err(invalid("invalid WBFS shift geometry"));
        }
        let sector_size = 1u64 << sector_shift;
        let expected_len = u64::from(num_sectors)
            .checked_mul(sector_size)
            .ok_or_else(|| invalid("WBFS file size overflow"))?;
        let max_blocks = (143_432u64 * 2) >> (block_shift - 15);
        let lba_end = sector_size
            .checked_add(0x100)
            .and_then(|n| n.checked_add(max_blocks * 2))
            .ok_or_else(|| invalid("WBFS LBA table overflow"))?;
        // Match `nod`'s `SplitFileReader::new`, which joins split `.wbfs` parts (`.wbfs.1`,
        // `.part1.wbfs`, or `.wbf1`, ...) before checking the total container length.
        let total_len = wbfs_split_total_len(path, file_len)?;
        if expected_len != total_len || lba_end > total_len {
            return Err(invalid("invalid WBFS file size"));
        }
    } else if magic == TGC_MAGIC {
        const GCM_HEADER_SIZE: u64 = 0x100000;
        if file_len < 0x38 {
            return Err(invalid("truncated TGC header"));
        }
        let mut hdr = [0u8; 0x38];
        hdr[..4].copy_from_slice(&magic);
        file.read_exact(&mut hdr[4..])?;
        let header_off = u64::from(be32(&hdr, 0x08));
        let fst_off = u64::from(be32(&hdr, 0x10));
        let fst_size = be32(&hdr, 0x14);
        let dol_off = u64::from(be32(&hdr, 0x1C));
        let dol_size = be32(&hdr, 0x20);
        let user_off = u64::from(be32(&hdr, 0x24));
        let user_size = be32(&hdr, 0x28);
        let gcm_files_start = be32(&hdr, 0x34);
        if gcm_files_start.checked_add(user_size).is_none()
            || header_off
                .checked_add(GCM_HEADER_SIZE)
                .is_none_or(|end| end > file_len)
            || dol_size > MAX_TGC_SECTION
            || dol_off
                .checked_add(u64::from(dol_size))
                .is_none_or(|end| end > file_len)
            || !(12..=MAX_TGC_SECTION).contains(&fst_size)
            || fst_off
                .checked_add(u64::from(fst_size))
                .is_none_or(|end| end > file_len)
            || user_off
                .checked_add(u64::from(user_size))
                .is_none_or(|end| end > file_len)
        {
            return Err(invalid("corrupt TGC header bounds"));
        }
        // Validate TGC's FST root count, directory bounds, depth, and path budget before handing
        // it to `nod::io::tgc::BlockReaderTGC`, which parses and walks the FST eagerly on open.
        file.seek(SeekFrom::Start(fst_off))?;
        let mut raw_fst = vec![0u8; fst_size as usize];
        file.read_exact(&mut raw_fst)?;
        let root_entries = u64::from(be32(&raw_fst, 8));
        if root_entries == 0
            || root_entries
                .checked_mul(12)
                .is_none_or(|bytes| bytes > u64::from(fst_size))
        {
            return Err(invalid("corrupt TGC FST root entry count"));
        }
        let fst = Fst::new(&raw_fst).map_err(DiscError::InvalidFst)?;
        let _ = walk_fst_files(&fst)?;
        // Validate every file entry's logical and physical TGC extent before `nod` translates
        // `offset - gcm_files_start + user_off` in u32.
        let user_off_u32 =
            u32::try_from(user_off).map_err(|_| invalid("TGC user_off exceeds u32"))?;
        for &node in fst.nodes.iter().skip(1) {
            if node.is_dir() {
                continue;
            }
            let len = node.length();
            if len == 0 {
                continue;
            }
            let off = u32::try_from(node.offset(false))
                .map_err(|_| invalid("corrupt TGC file offset exceeds u32"))?;
            let rel = off
                .checked_sub(gcm_files_start)
                .ok_or_else(|| invalid("corrupt TGC file offset before gcm_files_start"))?;
            let logical_end = u64::from(rel)
                .checked_add(u64::from(len))
                .ok_or_else(|| invalid("corrupt TGC file extent overflow"))?;
            if logical_end > u64::from(user_size) {
                return Err(invalid("corrupt TGC file extent past user_size"));
            }
            let phys = user_off_u32
                .checked_add(rel)
                .ok_or_else(|| invalid("corrupt TGC physical offset overflow"))?;
            let phys_end = phys
                .checked_add(len)
                .ok_or_else(|| invalid("corrupt TGC physical extent overflow"))?;
            if u64::from(phys_end) > file_len {
                return Err(invalid("corrupt TGC file extent past EOF"));
            }
        }
    } else if magic == NFS_MAGIC {
        let mut num_parts = validate_nfs_header(&mut file, file_len, Some(magic))?;
        // Also preflight NFS companion files (`../code/htk.bin`, fallback `htk.bin`, and the
        // numbered `hif_XXXXXX.nfs` members required by member zero's header) nonblockingly so a
        // Unix FIFO at any companion path `nod` will open never hangs `nod::DiscReader::new`, and
        // validate canonical `hif_000000.nfs`'s header when a different member was selected.
        let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        if let Some(dir) = canon.parent() {
            let primary_key = dir.parent().unwrap_or(dir).join("code").join("htk.bin");
            let resolved_key = std::fs::canonicalize(&primary_key)
                .ok()
                .or_else(|| std::fs::canonicalize(dir.join("htk.bin")).ok());
            if let Some(key_path) = resolved_key
                && key_path != canon
                && key_path != path
            {
                open_regular_disc_file(&key_path)?;
            }
            let member0 = dir.join("hif_000000.nfs");
            if member0 != canon && member0 != path {
                match open_regular_disc_file(&member0) {
                    Ok((mut f0, m0)) => {
                        num_parts = validate_nfs_header(&mut f0, m0.len(), None)?;
                    }
                    Err(DiscError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
            }
            for idx in 1..num_parts.min(64) {
                let p = dir.join(format!("hif_{idx:06}.nfs"));
                if p == canon || p == path {
                    continue;
                }
                match open_regular_disc_file(&p) {
                    Ok(_) => {}
                    Err(DiscError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => break,
                    Err(e) => return Err(e),
                }
            }
        }
    }
    Ok(())
}

/// Sums the physical lengths of split WBFS parts (`.wbfs.1`, `.part1.wbfs`, or `.wbf1`, ...)
/// following `nod`'s `SplitFileReader::new`, preflighting each companion nonblockingly so a FIFO
/// at a split path cannot hang `nod::DiscReader::new`.
fn wbfs_split_total_len(path: &Path, first_len: u64) -> Result<u64, DiscError> {
    let Some(path_str) = path.to_str() else {
        return Ok(first_len);
    };
    let split_path_1 = |index: u32| -> Option<std::path::PathBuf> {
        let d = char::from_digit(index, 10)?;
        Some(std::path::PathBuf::from(format!("{path_str}.{d}")))
    };
    let split_path_2 = |index: u32| -> Option<std::path::PathBuf> {
        let d = char::from_digit(index, 10)?;
        let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("iso");
        let without = path.with_extension("");
        let base = without.to_str()?;
        Some(std::path::PathBuf::from(format!("{base}.part{d}.{ext}")))
    };
    let split_path_3 = |index: u32| -> Option<std::path::PathBuf> {
        let d = char::from_digit(index, 10)?;
        let mut chars = path_str.chars();
        chars.next_back()?;
        Some(std::path::PathBuf::from(format!("{}{d}", chars.as_str())))
    };
    let mut total = first_len;
    for make in [
        &split_path_1 as &dyn Fn(u32) -> Option<std::path::PathBuf>,
        &split_path_2,
        &split_path_3,
    ] {
        let mut found_any = false;
        for index in 1..10u32 {
            let Some(p) = make(index) else {
                break;
            };
            if p == path {
                break;
            }
            match open_regular_disc_file(&p) {
                Ok((_, meta)) => {
                    found_any = true;
                    total = total.checked_add(meta.len()).ok_or_else(|| {
                        DiscError::Io(std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            "WBFS split file size overflow",
                        ))
                    })?;
                }
                Err(DiscError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => break,
                Err(e) => return Err(e),
            }
        }
        if found_any {
            break;
        }
    }
    Ok(total)
}

/// Validates an NFS (`EGGS`..`SGGE`) header, rejecting truncated headers, zero/excessive LBA
/// ranges, and range/sector count overflows before `nod` parses member zero, and returns the
/// number of `hif_XXXXXX.nfs` parts referenced by the header (matching `nod`'s
/// `NFSHeader::calculate_num_files`).
fn validate_nfs_header(
    file: &mut std::fs::File,
    file_len: u64,
    pre_read_magic: Option<[u8; 4]>,
) -> Result<u32, DiscError> {
    const NFS_MAGIC: [u8; 4] = *b"EGGS";
    const NFS_END_MAGIC: [u8; 4] = *b"SGGE";
    const NFS_SECTOR_SIZE: u64 = 0x8000;
    const NFS_PART_SIZE: u64 = 0xFA0_0000;
    let invalid = |msg: &'static str| {
        DiscError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, msg))
    };
    let be32 = |b: &[u8], at: usize| u32::from_be_bytes(b[at..at + 4].try_into().unwrap());
    if file_len < 0x200 {
        return Err(invalid("truncated NFS header"));
    }
    let mut hdr = [0u8; 0x200];
    if let Some(magic) = pre_read_magic {
        hdr[..4].copy_from_slice(&magic);
        file.read_exact(&mut hdr[4..])?;
    } else {
        file.read_exact(&mut hdr)?;
        if hdr[..4] != NFS_MAGIC {
            return Err(invalid("invalid NFS header magic"));
        }
    }
    let num_ranges = be32(&hdr, 0x10);
    if num_ranges == 0 || num_ranges > 61 || hdr[0x1FC..0x200] != NFS_END_MAGIC {
        return Err(invalid("invalid NFS header"));
    }
    let mut total_sectors = 0u32;
    for i in 0..num_ranges as usize {
        let start = be32(&hdr, 0x14 + i * 8);
        let num = be32(&hdr, 0x14 + i * 8 + 4);
        if start.checked_add(num).is_none() {
            return Err(invalid("NFS LBA range endpoint overflow"));
        }
        total_sectors = total_sectors
            .checked_add(num)
            .ok_or_else(|| invalid("NFS LBA sector count overflow"))?;
    }
    let total_bytes = u64::from(total_sectors) * NFS_SECTOR_SIZE + 0x200;
    let num_parts = total_bytes.div_ceil(NFS_PART_SIZE).max(1) as u32;
    Ok(num_parts)
}

/// Game ID and revision of the supported disc.
pub const GAME_ID: &str = "GALE01";
pub const REVISION: u8 = 2;

#[derive(Debug, thiserror::Error)]
pub enum DiscError {
    #[error(transparent)]
    Nod(#[from] nod::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("not Melee NTSC 1.02: found {game_id} revision {revision}")]
    WrongGame { game_id: String, revision: u8 },
    #[error("invalid file system table: {0}")]
    InvalidFst(&'static str),
    #[error("no file at {0} on the disc")]
    FileNotFound(String),
    /// An NKit image: its files aren't where the retail disc has them, so it's played only
    /// restored ([`crate::nkit`]).
    #[error("it's an NKit image")]
    NKit,
}

impl DiscError {
    /// Whether this error originated from a transient host I/O failure rather than a damaged,
    /// truncated, or invalid disc (`UnexpectedEof` and `InvalidData` indicate corrupt media).
    pub fn is_io(&self) -> bool {
        let transient = |e: &std::io::Error| {
            !matches!(
                e.kind(),
                std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::InvalidData
            )
        };
        match self {
            Self::Io(e) | Self::Nod(nod::Error::Io(_, e)) => transient(e),
            _ => false,
        }
    }
}

/// An opened disc.
pub struct Disc {
    reader: DiscReader,
    /// The data partition kept open across reads so nod's sector group buffer stays warm and its
    /// header/DOL/FST aren't re-read on every lookup.
    partition: Mutex<Option<Box<dyn PartitionReader>>>,
    /// The data partition's metadata (DOL and FST), read once on first use and shared with
    /// background readers.
    meta: OnceLock<Arc<PartitionMeta>>,
}

/// An independent reader of a [`Disc`]'s data partition for off-thread prefetching, holding its
/// own [`PartitionReader`] so background reads never contend with foreground [`Disc`] reads.
pub struct BackgroundReader {
    partition: Box<dyn PartitionReader>,
    meta: Arc<PartitionMeta>,
}

/// Bounded FST lookup that validates directory bounds and respects each directory's absolute
/// end index (working around `nod::Fst::find`, which hangs when `dir.end <= cursor` and adds
/// `cursor` to an already-absolute directory end).
fn find_fst_node(fst: &Fst<'_>, path: &str) -> Result<Option<(usize, Node)>, DiscError> {
    if fst.nodes.is_empty() {
        return Err(DiscError::InvalidFst("empty FST"));
    }
    let mut parts = path.split('/').filter(|s| !s.is_empty());
    let Some(mut target) = parts.next() else {
        return Ok(Some((0, fst.nodes[0])));
    };
    let mut idx = 1usize;
    let mut dir_end = fst.nodes.len();
    while idx < dir_end {
        let node = fst.nodes[idx];
        let matched = fst
            .get_name(node)
            .is_ok_and(|name| name.eq_ignore_ascii_case(target));
        if matched {
            let Some(next_target) = parts.next() else {
                return Ok(Some((idx, node)));
            };
            if !node.is_dir() {
                return Ok(None);
            }
            let end = node.length() as usize;
            if end <= idx || end > dir_end {
                return Err(DiscError::InvalidFst("corrupt directory bounds"));
            }
            target = next_target;
            idx += 1;
            dir_end = end;
        } else if node.is_dir() {
            let end = node.length() as usize;
            if end <= idx || end > dir_end {
                return Err(DiscError::InvalidFst("corrupt directory bounds"));
            }
            idx = end;
        } else {
            idx += 1;
        }
    }
    Ok(None)
}

/// Iterates all file nodes in `fst` using a validated directory-bound stack (matching
/// [`find_fst_node`]) and a single reusable path buffer, rejecting corrupt directory ends and
/// path-amplifying trees instead of cloning full prefixes per depth.
fn walk_fst_files(fst: &Fst<'_>) -> Result<Vec<(i32, String)>, DiscError> {
    const MAX_FST_DEPTH: usize = 64;
    const MAX_PATH_LEN: usize = 4096;
    const MAX_TOTAL_PATH_BYTES: usize = 16 * 1024 * 1024;

    if fst.nodes.is_empty() {
        return Err(DiscError::InvalidFst("empty FST"));
    }
    let total = fst.nodes.len();
    let mut out = Vec::new();
    let mut prefix = String::new();
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let mut total_path_bytes = 0usize;
    for (idx, &node) in fst.nodes.iter().enumerate().skip(1) {
        while let Some(&(prev_len, end)) = stack.last() {
            if idx >= end {
                prefix.truncate(prev_len);
                stack.pop();
            } else {
                break;
            }
        }
        let parent_end = stack.last().map_or(total, |&(_, end)| end);
        let name = fst
            .get_name(node)
            .map_err(|_| DiscError::InvalidFst("corrupt FST string table"))?;
        let sep = usize::from(!prefix.is_empty());
        let path_len = prefix.len().saturating_add(sep).saturating_add(name.len());
        if path_len > MAX_PATH_LEN {
            return Err(DiscError::InvalidFst("FST path exceeds maximum length"));
        }
        if node.is_dir() {
            let end = node.length() as usize;
            if end <= idx || end > parent_end {
                return Err(DiscError::InvalidFst("corrupt directory bounds"));
            }
            if stack.len() >= MAX_FST_DEPTH {
                return Err(DiscError::InvalidFst("FST directory nesting too deep"));
            }
            let prev_len = prefix.len();
            if sep != 0 {
                prefix.push('/');
            }
            prefix.push_str(&name);
            stack.push((prev_len, end));
        } else {
            total_path_bytes = total_path_bytes.saturating_add(path_len);
            if total_path_bytes > MAX_TOTAL_PATH_BYTES {
                return Err(DiscError::InvalidFst("FST paths exceed total size budget"));
            }
            let mut path = String::with_capacity(path_len);
            if !prefix.is_empty() {
                path.push_str(&prefix);
                path.push('/');
            }
            path.push_str(&name);
            out.push((idx as i32, path));
        }
    }
    Ok(out)
}

/// Validates boot/apploader/FST/DOL spans before delegating to `nod`'s `PartitionReader::meta`,
/// preventing panics on zeroed/overflowing DOL headers and gigabyte allocations on corrupt lengths.
fn preflight_meta(partition: &mut dyn PartitionReader) -> Result<(), DiscError> {
    const BOOT_SIZE: usize = 0x440;
    const APPLOADER_OFF: u64 = 0x2440;
    const APPLOADER_HDR: usize = 0x20;
    const DOL_HDR: usize = 0x100;
    const MAX_APPLOADER: u64 = 4 * 1024 * 1024;
    const MAX_FST: u64 = 64 * 1024 * 1024;
    const MAX_DOL: u64 = 64 * 1024 * 1024;

    let be32 = |buf: &[u8], at: usize| u32::from_be_bytes(buf[at..at + 4].try_into().unwrap());
    let invalid = |msg: &'static str| {
        DiscError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, msg))
    };

    let disc_len = partition.seek(SeekFrom::End(0))?;
    partition.seek(SeekFrom::Start(0))?;
    let mut boot = [0u8; BOOT_SIZE];
    partition.read_exact(&mut boot)?;
    let shift = u32::from(partition.is_wii()) * 2;
    let dol_off = u64::from(be32(&boot, 0x420)) << shift;
    let fst_off = u64::from(be32(&boot, 0x424)) << shift;
    let fst_size = u64::from(be32(&boot, 0x428)) << shift;
    if !(12..=MAX_FST).contains(&fst_size)
        || fst_off.checked_add(fst_size).is_none_or(|e| e > disc_len)
    {
        return Err(invalid("corrupt FST bounds"));
    }
    partition.seek(SeekFrom::Start(fst_off))?;
    let mut fst_root = [0u8; 12];
    partition.read_exact(&mut fst_root)?;
    let root_entries = u64::from(be32(&fst_root, 8));
    if root_entries == 0
        || root_entries
            .checked_mul(12)
            .is_none_or(|bytes| bytes > fst_size)
    {
        return Err(invalid("corrupt FST root entry count"));
    }

    if APPLOADER_OFF
        .checked_add(APPLOADER_HDR as u64)
        .is_none_or(|e| e > disc_len)
    {
        return Err(invalid("truncated apploader header"));
    }
    partition.seek(SeekFrom::Start(APPLOADER_OFF))?;
    let mut app_hdr = [0u8; APPLOADER_HDR];
    partition.read_exact(&mut app_hdr)?;
    let app_size = (APPLOADER_HDR as u64)
        .checked_add(u64::from(be32(&app_hdr, 0x14)))
        .and_then(|n| n.checked_add(u64::from(be32(&app_hdr, 0x18))))
        .ok_or_else(|| invalid("apploader size overflow"))?;
    if app_size > MAX_APPLOADER
        || APPLOADER_OFF
            .checked_add(app_size)
            .is_none_or(|e| e > disc_len)
    {
        return Err(invalid("corrupt apploader bounds"));
    }

    if dol_off
        .checked_add(DOL_HDR as u64)
        .is_none_or(|e| e > disc_len)
    {
        return Err(invalid("truncated DOL header"));
    }
    partition.seek(SeekFrom::Start(dol_off))?;
    let mut dol_hdr = [0u8; DOL_HDR];
    partition.read_exact(&mut dol_hdr)?;
    let mut dol_size = 0u32;
    for i in 0..18 {
        let off = be32(&dol_hdr, i * 4);
        let size = be32(&dol_hdr, 0x90 + i * 4);
        let end = off
            .checked_add(size)
            .ok_or_else(|| invalid("DOL section overflow"))?;
        dol_size = dol_size.max(end);
    }
    if (dol_size as usize) < DOL_HDR
        || u64::from(dol_size) > MAX_DOL
        || dol_off
            .checked_add(u64::from(dol_size))
            .is_none_or(|e| e > disc_len)
    {
        return Err(invalid("corrupt DOL bounds"));
    }

    partition.seek(SeekFrom::Start(0))?;
    Ok(())
}

/// Reads a single FST file node from `partition` after checking its size cap and disc span.
fn read_bounded_file(
    partition: &mut dyn PartitionReader,
    node: Node,
    path: &str,
) -> Result<Vec<u8>, DiscError> {
    let len = node.length();
    if len > MAX_DISC_FILE_BYTES {
        return Err(DiscError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("disc file {path} exceeds size limit ({len} bytes)"),
        )));
    }
    let offset = node.offset(partition.is_wii());
    let disc_len = partition.seek(SeekFrom::End(0))?;
    if offset
        .checked_add(u64::from(len))
        .is_none_or(|end| end > disc_len)
    {
        return Err(DiscError::Io(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            format!("truncated disc file {path}: extends past partition end"),
        )));
    }
    let mut data = Vec::with_capacity((len as usize).min(64 * 1024 * 1024));
    partition
        .open_file(node)?
        .take(u64::from(len))
        .read_to_end(&mut data)?;
    if data.len() != len as usize {
        return Err(DiscError::Io(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            format!(
                "truncated disc file {path}: read {} of {len} bytes",
                data.len()
            ),
        )));
    }
    Ok(data)
}

impl BackgroundReader {
    /// Reads `path`'s entry number, file bytes, and the 0..31-byte 32-byte-aligned disc tail past
    /// its end ([`Disc::entrynum`], [`Disc::read_file`], [`Disc::read_after`]).
    pub fn read_file_with_tail(
        &mut self,
        path: &str,
    ) -> Result<(i32, Vec<u8>, Vec<u8>), DiscError> {
        let fst = self.meta.fst().map_err(DiscError::InvalidFst)?;
        let (idx, node) = find_fst_node(&fst, path)?
            .filter(|(_, node)| node.is_file())
            .ok_or_else(|| DiscError::FileNotFound(path.to_owned()))?;
        let len = node.length();
        let data = read_bounded_file(self.partition.as_mut(), node, path)?;
        let offset = node.offset(self.partition.is_wii());
        let tail = read_tail_from(self.partition.as_mut(), offset, len)?;
        Ok((idx as i32, data, tail))
    }
}

fn read_tail_from(
    partition: &mut dyn PartitionReader,
    file_offset: u64,
    len: u32,
) -> Result<Vec<u8>, DiscError> {
    let rem = (len % 32) as usize;
    let n = if rem == 0 { 0 } else { 32 - rem };
    if n == 0 {
        return Ok(Vec::new());
    }
    let mut out = vec![0; n];
    partition.seek(SeekFrom::Start(file_offset + u64::from(len)))?;
    let mut got = 0;
    while got < n {
        let k = partition.read(&mut out[got..])?;
        if k == 0 {
            break;
        }
        got += k;
    }
    out.truncate(got);
    Ok(out)
}

impl Disc {
    /// Opens a disc image and checks that it is Melee NTSC 1.02, refusing an NKit image of it
    /// ([`DiscError::NKit`]), which nod would open as a disc of another layout.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, DiscError> {
        let path = path.as_ref();
        preflight_disc_image(path)?;
        let disc = Disc::from_reader(DiscReader::new(path, &DiscOptions::default())?)?;
        match crate::nkit::Header::read(&disc.reader) {
            Ok(None) => Ok(disc),
            Ok(Some(_)) | Err(NKitError::Version(_)) => Err(DiscError::NKit),
            Err(NKitError::Io(e)) => Err(e.into()),
            Err(e) => Err(DiscError::Io(std::io::Error::other(e))),
        }
    }

    /// The retail disc restored from an NKit image ([`crate::nkit::Restored`]), checked as
    /// [`Disc::open`] checks a disc. It isn't checked against the CRC32 NKit recorded:
    /// [`crate::nkit::Restored::verify`] does that.
    pub fn restored(nkit: crate::nkit::Restored) -> Result<Self, DiscError> {
        let reader = nkit.into_disc().map_err(|e| match e {
            NKitError::Nod(e) => DiscError::Nod(e),
            e => DiscError::Io(std::io::Error::other(e)),
        })?;
        Disc::from_reader(reader)
    }

    fn from_reader(reader: DiscReader) -> Result<Self, DiscError> {
        let header = reader.header();
        if header.game_id_str() != GAME_ID || header.disc_version != REVISION {
            return Err(DiscError::WrongGame {
                game_id: header.game_id_str().to_owned(),
                revision: header.disc_version,
            });
        }
        Ok(Disc {
            reader,
            partition: Mutex::new(None),
            meta: OnceLock::new(),
        })
    }

    /// Runs `f` on the cached data partition, opening it once on first use.
    fn with_partition<T>(
        &self,
        f: impl FnOnce(&mut dyn PartitionReader) -> Result<T, DiscError>,
    ) -> Result<T, DiscError> {
        let mut slot = self.partition.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            *slot = Some(
                self.reader
                    .open_partition_kind(PartitionKind::Data, &PartitionOptions::default())?,
            );
        }
        f(slot.as_mut().expect("opened").as_mut())
    }

    /// The data partition's metadata (DOL and FST), cached after the first read.
    fn meta(&self) -> Result<&PartitionMeta, DiscError> {
        Ok(self.meta_arc()?.as_ref())
    }

    fn meta_arc(&self) -> Result<&Arc<PartitionMeta>, DiscError> {
        if let Some(meta) = self.meta.get() {
            return Ok(meta);
        }
        let meta = Arc::new(self.with_partition(|p| {
            preflight_meta(p)?;
            Ok(p.meta()?)
        })?);
        Ok(self.meta.get_or_init(|| meta))
    }

    /// Opens an independent reader of the data partition for off-thread prefetching.
    pub fn background_reader(&self) -> Result<BackgroundReader, DiscError> {
        let meta = Arc::clone(self.meta_arc()?);
        let partition = self
            .reader
            .open_partition_kind(PartitionKind::Data, &PartitionOptions::default())?;
        Ok(BackgroundReader { partition, meta })
    }

    /// A file from the disc's file system, such as `PlFxNr.dat`.
    pub fn read_file(&self, path: &str) -> Result<Vec<u8>, DiscError> {
        let meta = self.meta()?;
        let fst = meta.fst().map_err(DiscError::InvalidFst)?;
        let (_, node) = find_fst_node(&fst, path)?
            .filter(|(_, node)| node.is_file())
            .ok_or_else(|| DiscError::FileNotFound(path.to_owned()))?;
        self.with_partition(|partition| read_bounded_file(partition, node, path))
    }

    /// The bytes a disc read of the file brings past its end (`DVDRead`'s lengths are 32-byte
    /// multiples): the disc's next bytes, up to the file's length rounded up to 32.
    pub fn read_after(&self, path: &str) -> Result<Vec<u8>, DiscError> {
        let meta = self.meta()?;
        let fst = meta.fst().map_err(DiscError::InvalidFst)?;
        let (_, node) = find_fst_node(&fst, path)?
            .filter(|(_, node)| node.is_file())
            .ok_or_else(|| DiscError::FileNotFound(path.to_owned()))?;
        let len = node.length();
        self.with_partition(|partition| {
            let offset = node.offset(partition.is_wii());
            read_tail_from(partition, offset, len)
        })
    }

    /// The game's executable (`main.dol`), as the disc holds it.
    pub fn dol(&self) -> Result<Vec<u8>, DiscError> {
        Ok(self.meta()?.raw_dol.to_vec())
    }

    /// Whether this disc's `main.dol` and file system table match retail NTSC 1.02 (`GALE01`
    /// rev 2). A modified ISO (texture packs, training mods) returns `Ok(false)` rather than
    /// failing to open so the player can warn non-blockingly.
    pub fn is_retail(&self) -> Result<bool, DiscError> {
        const RETAIL_DOL_CRC32: u32 = 0xC378_4C3E;
        const RETAIL_FST_CRC32: u32 = 0x4418_2B8C;
        let meta = self.meta()?;
        Ok(crc32fast::hash(&meta.raw_dol) == RETAIL_DOL_CRC32
            && crc32fast::hash(&meta.raw_fst) == RETAIL_FST_CRC32)
    }

    /// A file's entry number (`DVDConvertPathToEntrynum`): its index in the file system table.
    pub fn entrynum(&self, path: &str) -> Result<i32, DiscError> {
        let meta = self.meta()?;
        let fst = meta.fst().map_err(DiscError::InvalidFst)?;
        find_fst_node(&fst, path)?
            .map(|(i, _)| i as i32)
            .ok_or_else(|| DiscError::FileNotFound(path.to_owned()))
    }

    /// A file's entry number and size, from the file system table alone.
    pub fn file_info(&self, path: &str) -> Result<(i32, u32), DiscError> {
        let meta = self.meta()?;
        let fst = meta.fst().map_err(DiscError::InvalidFst)?;
        find_fst_node(&fst, path)?
            .filter(|(_, node)| node.is_file())
            .map(|(i, node)| (i as i32, node.length()))
            .ok_or_else(|| DiscError::FileNotFound(path.to_owned()))
    }

    /// Where a file starts on the disc, from the file system table: the offset its reads
    /// send the drive.
    pub fn file_offset(&self, path: &str) -> Result<u32, DiscError> {
        let meta = self.meta()?;
        let fst = meta.fst().map_err(DiscError::InvalidFst)?;
        find_fst_node(&fst, path)?
            .filter(|(_, node)| node.is_file())
            .map(|(_, node)| node.offset(false) as u32)
            .ok_or_else(|| DiscError::FileNotFound(path.to_owned()))
    }

    /// The path of the file with entry number `entrynum`.
    pub fn path_of(&self, entrynum: i32) -> Result<String, DiscError> {
        let meta = self.meta()?;
        let fst = meta.fst().map_err(DiscError::InvalidFst)?;
        walk_fst_files(&fst)?
            .into_iter()
            .find(|(i, _)| *i == entrynum)
            .map(|(_, path)| path)
            .ok_or_else(|| DiscError::FileNotFound(format!("entry {entrynum}")))
    }

    /// Every file's entry number and path, in file-system order: [`Disc::entrynum`]'s table read
    /// once.
    pub fn entries(&self) -> Result<Vec<(i32, String)>, DiscError> {
        let meta = self.meta()?;
        let fst = meta.fst().map_err(DiscError::InvalidFst)?;
        walk_fst_files(&fst)
    }

    /// The paths of every file on the disc, in file-system order.
    pub fn files(&self) -> Result<Vec<String>, DiscError> {
        let meta = self.meta()?;
        let fst = meta.fst().map_err(DiscError::InvalidFst)?;
        Ok(walk_fst_files(&fst)?
            .into_iter()
            .map(|(_, path)| path)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_reader_matches_foreground_disc() {
        let Ok(path) = std::env::var("SSBM_DISC") else {
            melee_local_data::skip!("no SSBM_DISC: skipping");
            return;
        };
        let disc = Disc::open(&path).expect("disc");
        let mut bg = disc.background_reader().expect("background reader");
        // Verify BackgroundReader can move across threads and matches foreground reads bit-for-bit,
        // including files with non-empty 32-byte disc tails (`SdRst.usd` has a 21-byte tail).
        let results = std::thread::spawn(move || {
            let files = ["SdRst.usd", "TyDataf.dat", "audio/us/smash2.sem"];
            let out: Vec<_> = files
                .into_iter()
                .map(|p| (p, bg.read_file_with_tail(p).expect("read")))
                .collect();
            assert!(matches!(
                bg.read_file_with_tail("NoSuchFile.dat"),
                Err(DiscError::FileNotFound(_))
            ));
            out
        })
        .join()
        .expect("worker thread");
        for (p, (entrynum, bytes, tail)) in results {
            assert_eq!(entrynum, disc.entrynum(p).expect("entrynum"), "{p}");
            assert_eq!(bytes, disc.read_file(p).expect("read_file"), "{p}");
            assert_eq!(tail, disc.read_after(p).expect("read_after"), "{p}");
        }
        assert!(disc.is_retail().expect("is_retail"));
    }

    fn fst_entry(is_dir: bool, name_off: u32, offset: u32, length: u32) -> [u8; 12] {
        let mut e = [0u8; 12];
        let kind_and_name = (u32::from(is_dir) << 24) | (name_off & 0x00FF_FFFF);
        e[0..4].copy_from_slice(&kind_and_name.to_be_bytes());
        e[4..8].copy_from_slice(&offset.to_be_bytes());
        e[8..12].copy_from_slice(&length.to_be_bytes());
        e
    }

    #[test]
    fn find_fst_node_rejects_corrupt_dir_bounds_and_does_not_leak_siblings() {
        // 1. Damaged FST: dir 1 has end == 1 (would hang nod::Fst::find forever).
        let mut bad = Vec::new();
        bad.extend_from_slice(&fst_entry(true, 0, 0, 2)); // root: 2 nodes
        bad.extend_from_slice(&fst_entry(true, 0, 0, 1)); // dir "a" with end=1 <= idx=1
        bad.extend_from_slice(b"a\0");
        let fst = Fst::new(&bad).unwrap();
        assert!(matches!(
            find_fst_node(&fst, "other"),
            Err(DiscError::InvalidFst(_))
        ));
        assert!(matches!(
            find_fst_node(&fst, "a/child"),
            Err(DiscError::InvalidFst(_))
        ));
        assert!(matches!(
            walk_fst_files(&fst),
            Err(DiscError::InvalidFst(_))
        ));

        // 2. Valid FST: dir "audio" (nodes 1..3, containing "hit.ssm") and root sibling "root.dat".
        let mut good = Vec::new();
        good.extend_from_slice(&fst_entry(true, 0, 0, 4)); // root: 4 nodes
        good.extend_from_slice(&fst_entry(true, 0, 0, 3)); // 1: dir "audio" (ends at 3)
        good.extend_from_slice(&fst_entry(false, 6, 0x3000, 16)); // 2: file "hit.ssm"
        good.extend_from_slice(&fst_entry(false, 14, 0x3100, 16)); // 3: root file "root.dat"
        good.extend_from_slice(b"audio\0hit.ssm\0root.dat\0");
        let fst = Fst::new(&good).unwrap();
        assert_eq!(
            walk_fst_files(&fst).unwrap(),
            vec![(2, "audio/hit.ssm".to_owned()), (3, "root.dat".to_owned())]
        );
        assert_eq!(
            find_fst_node(&fst, "audio/hit.ssm")
                .unwrap()
                .map(|(i, _)| i),
            Some(2)
        );
        assert_eq!(
            find_fst_node(&fst, "root.dat").unwrap().map(|(i, _)| i),
            Some(3)
        );
        // Missing child inside "audio" must NOT match root sibling "root.dat".
        assert_eq!(find_fst_node(&fst, "audio/root.dat").unwrap(), None);
        // Descending through a file must return None.
        assert_eq!(find_fst_node(&fst, "root.dat/sub").unwrap(), None);
    }

    #[test]
    fn preflight_meta_and_truncated_file_reads_return_errors_without_panicking() {
        let dir = std::env::temp_dir().join(format!("melee-data-disc-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let make_iso = |fst_bytes: &[u8], dol_size: u32, total_len: usize| -> Vec<u8> {
            let mut img = vec![0u8; total_len];
            img[0..6].copy_from_slice(b"GALE01");
            img[7] = 2; // rev 2
            img[0x1C..0x20].copy_from_slice(&0xC233_9F3Du32.to_be_bytes()); // GCN magic
            let dol_off = 0x2500u32;
            let fst_off = 0x2800u32;
            img[0x420..0x424].copy_from_slice(&dol_off.to_be_bytes());
            img[0x424..0x428].copy_from_slice(&fst_off.to_be_bytes());
            img[0x428..0x42C].copy_from_slice(&(fst_bytes.len() as u32).to_be_bytes());
            // Apploader at 0x2440: size=0x20, trailer=0.
            img[0x2454..0x2458].copy_from_slice(&0x20u32.to_be_bytes());
            // DOL at 0x2500: text0 offset=0x100, size=dol_size.saturating_sub(0x100).
            if dol_size >= 0x100 {
                img[dol_off as usize..dol_off as usize + 4]
                    .copy_from_slice(&0x100u32.to_be_bytes());
                img[dol_off as usize + 0x90..dol_off as usize + 0x94]
                    .copy_from_slice(&(dol_size - 0x100).to_be_bytes());
            }
            img[fst_off as usize..fst_off as usize + fst_bytes.len()].copy_from_slice(fst_bytes);
            img
        };

        // 1. Zeroed DOL header (dol_size = 0) would panic inside nod::read_dol without preflight.
        let mut fst = Vec::new();
        fst.extend_from_slice(&fst_entry(true, 0, 0, 2));
        fst.extend_from_slice(&fst_entry(false, 0, 0x3000, 64));
        fst.extend_from_slice(b"test.bin\0");
        let bad_dol_path = dir.join("zero-dol.iso");
        std::fs::write(&bad_dol_path, make_iso(&fst, 0, 0x3040)).unwrap();
        let disc = Disc::open(&bad_dol_path).unwrap();
        assert!(disc.dol().is_err(), "zeroed DOL header must fail cleanly");

        // 2. Valid metadata, but file data at 0x3000..0x3040 is truncated to 16 bytes on disc.
        let trunc_path = dir.join("trunc.iso");
        std::fs::write(&trunc_path, make_iso(&fst, 0x120, 0x3010)).unwrap();
        let disc = Disc::open(&trunc_path).unwrap();
        let err = disc.read_file("test.bin").unwrap_err();
        assert!(
            matches!(err, DiscError::Io(ref e) if e.kind() == std::io::ErrorKind::UnexpectedEof),
            "expected UnexpectedEof, got {err:?}"
        );
        let mut bg = disc.background_reader().unwrap();
        let bg_err = bg.read_file_with_tail("test.bin").unwrap_err();
        assert!(
            matches!(bg_err, DiscError::Io(ref e) if e.kind() == std::io::ErrorKind::UnexpectedEof),
            "expected UnexpectedEof from BackgroundReader, got {bg_err:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preflight_rejects_malformed_compressed_containers_and_deep_fst() {
        let dir =
            std::env::temp_dir().join(format!("melee-data-preflight-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // 1. CISO with block_size = 0 (would divide by zero inside nod).
        let mut ciso = vec![0u8; 0x8000];
        ciso[0..4].copy_from_slice(b"CISO");
        let ciso_path = dir.join("bad.ciso");
        std::fs::write(&ciso_path, &ciso).unwrap();
        assert!(Disc::open(&ciso_path).is_err());

        // 2. GCZ with non-monotonic block offset table (would underflow inside nod).
        let mut gcz = vec![0u8; 32 + 2 * 12];
        gcz[0..4].copy_from_slice(&[0x01, 0xC0, 0x0B, 0xB1]);
        gcz[8..16].copy_from_slice(&64u64.to_le_bytes()); // compressed_size
        gcz[24..28].copy_from_slice(&0x4000u32.to_le_bytes()); // block_size
        gcz[28..32].copy_from_slice(&2u32.to_le_bytes()); // block_count
        gcz[32..40].copy_from_slice(&100u64.to_le_bytes()); // block 0 off = 100
        gcz[40..48].copy_from_slice(&50u64.to_le_bytes()); // block 1 off = 50 (< 100!)
        let gcz_path = dir.join("bad.gcz");
        std::fs::write(&gcz_path, &gcz).unwrap();
        assert!(Disc::open(&gcz_path).is_err());

        // 3. RVZ with huge num_groups (would OOM inside nod).
        let mut rvz = vec![0u8; 0x48 + 0xDC];
        rvz[0..4].copy_from_slice(b"RVZ\x01");
        rvz[0x0C..0x10].copy_from_slice(&(0xDCu32).to_be_bytes());
        rvz[0x48 + 0x0C..0x48 + 0x10].copy_from_slice(&0x8000u32.to_be_bytes()); // chunk_size
        rvz[0x48 + 0xC4..0x48 + 0xC8].copy_from_slice(&0x1000_0000u32.to_be_bytes()); // num_groups
        let rvz_path = dir.join("bad.rvz");
        std::fs::write(&rvz_path, &rvz).unwrap();
        assert!(Disc::open(&rvz_path).is_err());

        // 4. WBFS with shift overflow/underflow, TGC with huge DOL size, and NFS with sector overflow.
        let mut wbfs = vec![0u8; 64];
        wbfs[0..4].copy_from_slice(b"WBFS");
        wbfs[8] = 63; // sector_size_shift overflow
        wbfs[9] = 0; // block_size_shift < 15 underflow
        let wbfs_path = dir.join("bad.wbfs");
        std::fs::write(&wbfs_path, &wbfs).unwrap();
        assert!(Disc::open(&wbfs_path).is_err());

        let mut tgc = vec![0u8; 0x40];
        tgc[0..4].copy_from_slice(&[0xAE, 0x0F, 0x38, 0xA2]);
        tgc[0x20..0x24].copy_from_slice(&0x8000_0000u32.to_be_bytes()); // huge dol_size
        let tgc_path = dir.join("bad.tgc");
        std::fs::write(&tgc_path, &tgc).unwrap();
        assert!(Disc::open(&tgc_path).is_err());

        // TGC with valid outer spans but corrupt FST root count (would panic in nod::Fst::new).
        let mut tgc_bad_fst = vec![0u8; 0x10_0100];
        tgc_bad_fst[0..4].copy_from_slice(&[0xAE, 0x0F, 0x38, 0xA2]);
        tgc_bad_fst[0x08..0x0C].copy_from_slice(&0x40u32.to_be_bytes()); // header_offset
        tgc_bad_fst[0x10..0x14].copy_from_slice(&0x10_0040u32.to_be_bytes()); // fst_offset
        tgc_bad_fst[0x14..0x18].copy_from_slice(&0x40u32.to_be_bytes()); // fst_size
        tgc_bad_fst[0x10_0048..0x10_004C].copy_from_slice(&0xFFFF_FFFFu32.to_be_bytes()); // root_entries
        let tgc_bad_fst_path = dir.join("bad-fst.tgc");
        std::fs::write(&tgc_bad_fst_path, &tgc_bad_fst).unwrap();
        assert!(Disc::open(&tgc_bad_fst_path).is_err());

        // TGC with valid FST tree shape but a file entry whose offset falls before gcm_files_start.
        let mut tgc_bad_file = vec![0u8; 0x10_0200];
        tgc_bad_file[0..4].copy_from_slice(&[0xAE, 0x0F, 0x38, 0xA2]);
        tgc_bad_file[0x08..0x0C].copy_from_slice(&0x40u32.to_be_bytes()); // header_offset
        tgc_bad_file[0x10..0x14].copy_from_slice(&0x10_0040u32.to_be_bytes()); // fst_offset
        tgc_bad_file[0x14..0x18].copy_from_slice(&0x40u32.to_be_bytes()); // fst_size
        tgc_bad_file[0x24..0x28].copy_from_slice(&0x10_0100u32.to_be_bytes()); // user_off
        tgc_bad_file[0x28..0x2C].copy_from_slice(&0x100u32.to_be_bytes()); // user_size
        tgc_bad_file[0x34..0x38].copy_from_slice(&0x2000u32.to_be_bytes()); // gcm_files_start
        let mut valid_shape_fst = Vec::new();
        valid_shape_fst.extend_from_slice(&fst_entry(true, 0, 0, 2));
        valid_shape_fst.extend_from_slice(&fst_entry(false, 0, 0x100, 16)); // < gcm_files_start
        valid_shape_fst.extend_from_slice(b"a.dat\0");
        tgc_bad_file[0x10_0040..0x10_0040 + valid_shape_fst.len()]
            .copy_from_slice(&valid_shape_fst);
        let tgc_bad_file_path = dir.join("bad-file-offset.tgc");
        std::fs::write(&tgc_bad_file_path, &tgc_bad_file).unwrap();
        assert!(preflight_disc_image(&tgc_bad_file_path).is_err());

        // Zero-length FST file entry at offset 0 must be accepted by TGC preflight.
        let mut tgc_zero_len = tgc_bad_file.clone();
        let mut zero_len_fst = Vec::new();
        zero_len_fst.extend_from_slice(&fst_entry(true, 0, 0, 2));
        zero_len_fst.extend_from_slice(&fst_entry(false, 0, 0, 0));
        zero_len_fst.extend_from_slice(b"empty.dat\0");
        tgc_zero_len[0x10_0040..0x10_0040 + zero_len_fst.len()].copy_from_slice(&zero_len_fst);
        let tgc_zero_len_path = dir.join("zero-len.tgc");
        std::fs::write(&tgc_zero_len_path, &tgc_zero_len).unwrap();
        assert!(preflight_disc_image(&tgc_zero_len_path).is_ok());

        let mut nfs = vec![0u8; 0x200];
        nfs[0..4].copy_from_slice(b"EGGS");
        nfs[0x10..0x14].copy_from_slice(&2u32.to_be_bytes());
        nfs[0x18..0x1C].copy_from_slice(&0xFFFF_FFFFu32.to_be_bytes());
        nfs[0x20..0x24].copy_from_slice(&2u32.to_be_bytes());
        nfs[0x1FC..0x200].copy_from_slice(b"SGGE");
        let nfs_path = dir.join("bad.nfs");
        std::fs::write(&nfs_path, &nfs).unwrap();
        assert!(Disc::open(&nfs_path).is_err());

        // NFS with empty range table and with single-range endpoint overflow.
        let mut nfs_empty = vec![0u8; 0x200];
        nfs_empty[0..4].copy_from_slice(b"EGGS");
        nfs_empty[0x1FC..0x200].copy_from_slice(b"SGGE");
        let nfs_empty_path = dir.join("empty.nfs");
        std::fs::write(&nfs_empty_path, &nfs_empty).unwrap();
        assert!(preflight_disc_image(&nfs_empty_path).is_err());

        let mut nfs_end = vec![0u8; 0x200];
        nfs_end[0..4].copy_from_slice(b"EGGS");
        nfs_end[0x10..0x14].copy_from_slice(&1u32.to_be_bytes());
        nfs_end[0x14..0x18].copy_from_slice(&0xFFFF_FF00u32.to_be_bytes()); // start
        nfs_end[0x18..0x1C].copy_from_slice(&0x200u32.to_be_bytes()); // start + num overflows u32
        nfs_end[0x1FC..0x200].copy_from_slice(b"SGGE");
        let nfs_end_path = dir.join("overflow.nfs");
        std::fs::write(&nfs_end_path, &nfs_end).unwrap();
        assert!(preflight_disc_image(&nfs_end_path).is_err());

        // 5. Path-amplifying deeply nested FST (> 64 levels) rejected cleanly.
        let depth = 80usize;
        let total = depth + 2;
        let mut raw = Vec::new();
        raw.extend_from_slice(&fst_entry(true, 0, 0, total as u32));
        for d in 0..depth {
            raw.extend_from_slice(&fst_entry(true, 0, d as u32, total as u32));
        }
        raw.extend_from_slice(&fst_entry(false, 0, 0x3000, 16));
        raw.extend_from_slice(b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\0");
        let fst = Fst::new(&raw).unwrap();
        assert!(matches!(
            walk_fst_files(&fst),
            Err(DiscError::InvalidFst(_))
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn disc_and_nkit_preflight_reject_unix_fifo_without_blocking() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        let dir = std::env::temp_dir().join(format!("melee-hd-disc-fifo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let fifo = dir.join("pipe.iso");
        let c_fifo = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: `c_fifo` is a valid NUL-terminated path and `0o600` is a valid mode.
        assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);

        let Err(err) = Disc::open(&fifo) else {
            panic!("FIFO must fail Disc::open without blocking");
        };
        assert!(
            matches!(err, DiscError::Io(ref e) if e.kind() == std::io::ErrorKind::InvalidInput),
            "unexpected Disc::open error: {err}"
        );
        let Err(nkit_err) = crate::nkit::Header::of(&fifo) else {
            panic!("FIFO must fail Header::of without blocking");
        };
        assert!(
            matches!(nkit_err, NKitError::Io(ref e) if e.kind() == std::io::ErrorKind::InvalidInput),
            "unexpected Header::of error: {nkit_err}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
