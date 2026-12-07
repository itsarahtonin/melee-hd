//! A memory card image as the SDK's CARD library (`dolphin/card`) sees it: a 59-block card of
//! 8 KiB sectors, the card's ID in sector 0, two copies each of the directory (sectors 1 and
//! 2) and the block allocation table (3 and 4), and the files' blocks after them.
//!
//! [`Mounted`] follows the library's own code for every step the game takes: the mount's and
//! `CARDCheck`'s checks and repairs, opening, reading, writing (each write stamps the file's
//! time and rewrites the directory, as `CARDWrite` does), creating, setting a file's status,
//! deleting and formatting. Erases and programs finish at once, as on ssbm-rs's card
//! (`crates/sdk/src/card.rs` there, after Dolphin's). Results are the library's codes
//! ([`CardError`]); nothing here panics on a card's contents.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub use crate::state::SECTOR as SECTOR_SIZE;
const SECTOR: usize = SECTOR_SIZE as usize;
/// Bytes on a 59-block card: 64 sectors, 5 for the system areas.
pub const CARD_SIZE: usize = 64 * SECTOR;
/// Sectors on the card (`cBlock`).
pub const BLOCKS: u16 = 64;
const SYSTEM_BLOCKS: u16 = 5;
/// Files the directory holds.
pub const MAX_FILES: usize = 127;
/// A directory entry's bytes.
pub const DIR_ENTRY: usize = 0x40;

/// The CARD library's error results.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CardError {
    Busy,
    WrongDevice,
    NoCard,
    NoFile,
    IoError,
    Broken,
    Exist,
    NoEnt,
    InsSpace,
    NoPerm,
    Limit,
    NameTooLong,
    Encoding,
    Canceled,
    FatalError,
}

impl CardError {
    /// The library's `CARD_RESULT_*` code.
    pub fn code(self) -> i32 {
        match self {
            CardError::Busy => -1,
            CardError::WrongDevice => -2,
            CardError::NoCard => -3,
            CardError::NoFile => -4,
            CardError::IoError => -5,
            CardError::Broken => -6,
            CardError::Exist => -7,
            CardError::NoEnt => -8,
            CardError::InsSpace => -9,
            CardError::NoPerm => -10,
            CardError::Limit => -11,
            CardError::NameTooLong => -12,
            CardError::Encoding => -13,
            CardError::Canceled => -14,
            CardError::FatalError => -128,
        }
    }
}

/// A library call's result as its code: 0 for ready.
pub fn code(r: Result<(), CardError>) -> i32 {
    r.err().map_or(0, CardError::code)
}

/// What the console the card is in brings to the library's checks and writes: the slot's
/// flash ID (the card's serial must match it), the font encoding, the disc's game and maker
/// codes (only their files open), and what a format stamps into the card's ID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Console {
    pub flash_id: [u8; 12],
    pub font_encode: u16,
    pub game_name: [u8; 4],
    pub company: [u8; 2],
    pub counter_bias: u32,
    pub language: u32,
    pub dtv_status: u16,
}

impl Console {
    /// Slot A of ssbm-rs's console with Melee's disc (NTSC 1.02): Dolphin's flash ID
    /// (`os::default_sram`), ANSI, `GALE01`, an SRAM of zeros otherwise.
    pub fn ssbm_rs() -> Self {
        Self {
            flash_id: *b"DOLPHINSLOTA",
            font_encode: 0,
            game_name: *b"GALE",
            company: *b"01",
            counter_bias: 0,
            language: 0,
            dtv_status: 0,
        }
    }
}

impl Console {
    /// Slot B of ssbm-rs's console with `card` in it: slot A's settings, with the flash ID of
    /// the slot that formatted the card, which ssbm-rs's runner puts in the SRAM for slot B
    /// as Dolphin's `SetCardFlashID` does (`os::os_init_sram`), so that a card formatted in
    /// slot A mounts in B; a card whose ID fails its checksum (a blank one) keeps Dolphin's
    /// `DOLPHINSLOTB`.
    pub fn ssbm_rs_slot_b(card: &Card) -> Self {
        Self {
            flash_id: card.formatting_flash_id().unwrap_or(*b"DOLPHINSLOTB"),
            ..Self::ssbm_rs()
        }
    }
}

impl Default for Console {
    fn default() -> Self {
        Self::ssbm_rs()
    }
}

/// The real-time clock as the library reads it, in seconds since 2000-01-01 (`OSGetTime` over
/// the bus clock's tick rate). Each read takes the next scripted time if there is one, so a
/// test can give each of an operation's writes its own second; otherwise `now`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Clock {
    pub now: u32,
    pub script: VecDeque<u32>,
}

impl Clock {
    pub fn at(now: u32) -> Self {
        Self {
            now,
            script: VecDeque::new(),
        }
    }

    /// The time a library call reads.
    pub fn read(&mut self) -> u32 {
        if let Some(t) = self.script.pop_front() {
            self.now = t;
        }
        self.now
    }
}

/// `__CARDCheckSum`: sums of the big-endian halfwords and of their complements, 0xFFFF read as
/// 0.
pub fn checksum(bytes: &[u8]) -> (u16, u16) {
    let (mut sum, mut inv) = (0u16, 0u16);
    for w in bytes.as_chunks::<2>().0 {
        let v = u16::from_be_bytes(*w);
        sum = sum.wrapping_add(v);
        inv = inv.wrapping_add(!v);
    }
    let fix = |v: u16| if v == 0xFFFF { 0 } else { v };
    (fix(sum), fix(inv))
}

fn be16(b: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([b[at], b[at + 1]])
}

fn put16(b: &mut [u8], at: usize, v: u16) {
    b[at..at + 2].copy_from_slice(&v.to_be_bytes());
}

fn be32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(b[at..at + 4].try_into().unwrap())
}

fn put32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_be_bytes());
}

/// A directory entry (`CARDDir`) as the card holds it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct DirEntry(pub [u8; DIR_ENTRY]);

impl std::fmt::Debug for DirEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirEntry")
            .field("game", &String::from_utf8_lossy(self.game_name()))
            .field("company", &String::from_utf8_lossy(self.company()))
            .field("name", &String::from_utf8_lossy(self.file_name()))
            .field("time", &self.time())
            .field("start", &self.start_block())
            .field("length", &self.length())
            .finish_non_exhaustive()
    }
}

impl DirEntry {
    /// A free entry, all 0xFF.
    pub const FREE: DirEntry = DirEntry([0xFF; DIR_ENTRY]);

    pub fn game_name(&self) -> &[u8] {
        &self.0[0..4]
    }
    pub fn company(&self) -> &[u8] {
        &self.0[4..6]
    }
    pub fn banner_format(&self) -> u8 {
        self.0[7]
    }
    /// The name up to its first zero (all 32 bytes when none ends it).
    pub fn file_name(&self) -> &[u8] {
        let n = &self.0[8..40];
        &n[..n.iter().position(|&c| c == 0).unwrap_or(32)]
    }
    pub fn time(&self) -> u32 {
        be32(&self.0, 0x28)
    }
    pub fn set_time(&mut self, t: u32) {
        put32(&mut self.0, 0x28, t);
    }
    pub fn icon_addr(&self) -> u32 {
        be32(&self.0, 0x2C)
    }
    pub fn icon_format(&self) -> u16 {
        be16(&self.0, 0x30)
    }
    pub fn icon_speed(&self) -> u16 {
        be16(&self.0, 0x32)
    }
    pub fn permission(&self) -> u8 {
        self.0[0x34]
    }
    pub fn copy_times(&self) -> u8 {
        self.0[0x35]
    }
    pub fn start_block(&self) -> u16 {
        be16(&self.0, 0x36)
    }
    pub fn set_start_block(&mut self, b: u16) {
        put16(&mut self.0, 0x36, b);
    }
    /// Length in sectors.
    pub fn length(&self) -> u16 {
        be16(&self.0, 0x38)
    }
    pub fn comment_addr(&self) -> u32 {
        be32(&self.0, 0x3C)
    }
    /// Whether the entry is free (`gameName[0]` 0xFF).
    pub fn is_free(&self) -> bool {
        self.0[0] == 0xFF
    }

    /// `__CARDCompareFileName`: the entry's 32-byte name against `name`, a C string; a name
    /// of all 32 bytes matches a `name` that ends after them.
    pub fn name_matches(&self, name: &[u8]) -> bool {
        let ent = &self.0[8..40];
        let at = |i: usize| name.get(i).copied().unwrap_or(0);
        for (i, &c1) in ent.iter().enumerate() {
            let c2 = at(i);
            if c1 != c2 {
                return false;
            }
            if c2 == 0 {
                return true;
            }
        }
        at(32) == 0
    }
}

/// `CARDStat`: a file's status as `CARDGetStatus` reports it, in its 0x6C bytes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Stat(pub [u8; 0x6C]);

impl std::fmt::Debug for Stat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Stat")
            .field("length", &self.length())
            .field("icon_addr", &self.icon_addr())
            .finish_non_exhaustive()
    }
}

impl Default for Stat {
    fn default() -> Self {
        Self([0; 0x6C])
    }
}

impl Stat {
    pub fn length(&self) -> u32 {
        be32(&self.0, 0x20)
    }
    pub fn game_name(&self) -> &[u8] {
        &self.0[0x28..0x2C]
    }
    pub fn company(&self) -> &[u8] {
        &self.0[0x2C..0x2E]
    }
    pub fn file_name(&self) -> &[u8] {
        let n = &self.0[0..32];
        &n[..n.iter().position(|&c| c == 0).unwrap_or(32)]
    }
    pub fn banner_format(&self) -> u8 {
        self.0[0x2E]
    }
    pub fn set_banner_format(&mut self, v: u8) {
        self.0[0x2E] = v;
    }
    pub fn icon_addr(&self) -> u32 {
        be32(&self.0, 0x30)
    }
    pub fn set_icon_addr(&mut self, v: u32) {
        put32(&mut self.0, 0x30, v);
    }
    pub fn icon_format(&self) -> u16 {
        be16(&self.0, 0x34)
    }
    pub fn set_icon_format(&mut self, v: u16) {
        put16(&mut self.0, 0x34, v);
    }
    pub fn icon_speed(&self) -> u16 {
        be16(&self.0, 0x36)
    }
    pub fn set_icon_speed(&mut self, v: u16) {
        put16(&mut self.0, 0x36, v);
    }
    pub fn comment_addr(&self) -> u32 {
        be32(&self.0, 0x38)
    }
    pub fn set_comment_addr(&mut self, v: u32) {
        put32(&mut self.0, 0x38, v);
    }
}

/// `UpdateIconOffsets`: where the banner, icons and data start, from the entry's formats.
fn update_icon_offsets(ent: &DirEntry, stat: &mut Stat) {
    let mut offset = ent.icon_addr();
    if offset == 0xFFFF_FFFF {
        stat.set_banner_format(0);
        stat.set_icon_format(0);
        stat.set_icon_speed(0);
        offset = 0;
    }
    let s = &mut stat.0;
    match ent.banner_format() & 3 {
        1 => {
            put32(s, 0x3C, offset);
            offset = offset.wrapping_add(96 * 32);
            put32(s, 0x40, offset);
            offset = offset.wrapping_add(2 * 256);
        }
        2 => {
            put32(s, 0x3C, offset);
            offset = offset.wrapping_add(2 * 96 * 32);
            put32(s, 0x40, 0xFFFF_FFFF);
        }
        _ => {
            put32(s, 0x3C, 0xFFFF_FFFF);
            put32(s, 0x40, 0xFFFF_FFFF);
        }
    }
    let mut tlut = false;
    for i in 0..8 {
        match (ent.icon_format() >> (2 * i)) & 3 {
            1 => {
                put32(s, 0x44 + 4 * i, offset);
                offset = offset.wrapping_add(32 * 32);
                tlut = true;
            }
            2 => {
                put32(s, 0x44 + 4 * i, offset);
                offset = offset.wrapping_add(2 * 32 * 32);
            }
            _ => put32(s, 0x44 + 4 * i, 0xFFFF_FFFF),
        }
    }
    if tlut {
        put32(s, 0x64, offset);
        offset = offset.wrapping_add(2 * 256);
    } else {
        put32(s, 0x64, 0xFFFF_FFFF);
    }
    put32(s, 0x68, offset);
}

/// Why bytes aren't a card image this crate takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageError {
    /// Not 512 KiB: only 59-block cards are read, as ssbm-rs's card is one.
    Size(usize),
}

impl std::fmt::Display for ImageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ImageError::Size(n) => write!(f, "a card image is {CARD_SIZE} bytes, not {n}"),
        }
    }
}

impl std::error::Error for ImageError {}

/// Process-wide monotonic generation for [`Card`] images: shared clones carry the same
/// generation, while any newly constructed or mutated card gets a strictly newer one.
fn next_write_gen() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// A raw card image (`.raw`, ssbm-rs's `.card`): the card's bytes, read and written as is.
///
/// The 512 KiB image is copy-on-write (`Arc<Vec<u8>>`) so cloning a card is O(1) until the
/// card is mutated, and [`Card::write_gen`] advances on every mutation.
pub struct Card {
    image: Arc<Vec<u8>>,
    write_gen: u64,
}

impl Clone for Card {
    fn clone(&self) -> Self {
        Self {
            image: Arc::clone(&self.image),
            write_gen: self.write_gen,
        }
    }

    fn clone_from(&mut self, source: &Self) {
        if !Arc::ptr_eq(&self.image, &source.image) {
            self.image = Arc::clone(&source.image);
        }
        self.write_gen = source.write_gen;
    }
}

impl PartialEq for Card {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.image, &other.image) || self.image == other.image
    }
}

impl Eq for Card {}

impl std::fmt::Debug for Card {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Card").finish_non_exhaustive()
    }
}

impl Card {
    /// A card from its image, byte for byte.
    pub fn from_image(image: Vec<u8>) -> Result<Self, ImageError> {
        if image.len() != CARD_SIZE {
            return Err(ImageError::Size(image.len()));
        }
        Ok(Self {
            image: Arc::new(image),
            write_gen: next_write_gen(),
        })
    }

    /// Blank flash, every byte 0xFF: what a card reads as before its first format (broken).
    pub fn blank() -> Self {
        Self {
            image: Arc::new(vec![0xFF; CARD_SIZE]),
            write_gen: next_write_gen(),
        }
    }

    /// Monotonic generation counter for this card's image: preserved across clones and bumped on
    /// every write or format.
    pub fn write_gen(&self) -> u64 {
        self.write_gen
    }

    /// The card's bytes.
    /// The flash ID of the console slot that formatted the card, from the serial its ID
    /// block carries (`CARDFormat`'s, keyed by the format's time, undone as Dolphin's
    /// `SetCardFlashID` does); none when the ID fails its checksum.
    pub fn formatting_flash_id(&self) -> Option<[u8; 12]> {
        let id = &self.image()[..0x200];
        let word = |at: usize| u16::from_be_bytes([id[at], id[at + 1]]);
        if checksum(&id[..0x1FC]) != (word(0x1FC), word(0x1FE)) {
            return None;
        }
        let mut flash = [0u8; 12];
        let mut rand = i64::from_be_bytes(id[12..20].try_into().unwrap());
        for (i, f) in flash.iter_mut().enumerate() {
            rand = rand.wrapping_mul(1_103_515_245).wrapping_add(12345) >> 16;
            *f = id[i].wrapping_sub(rand as u8);
            rand = (rand.wrapping_mul(1_103_515_245).wrapping_add(12345) >> 16) & 0x7FFF;
        }
        Some(flash)
    }

    pub fn image(&self) -> &[u8] {
        &self.image
    }

    pub fn into_image(self) -> Vec<u8> {
        Arc::unwrap_or_clone(self.image)
    }

    fn sector(&self, n: usize) -> &[u8] {
        &self.image[n * SECTOR..(n + 1) * SECTOR]
    }

    /// Erases and programs a whole sector, as each of the library's writes does.
    fn program(&mut self, n: usize, data: &[u8]) {
        Arc::make_mut(&mut self.image)[n * SECTOR..(n + 1) * SECTOR].copy_from_slice(data);
        self.write_gen = next_write_gen();
    }

    /// Mounts the card as `CARDMount` does on ssbm-rs's card (a 4 Mbit card, 8 KiB sectors,
    /// unlocked): reads the system areas and verifies them. A broken card or one of another
    /// encoding still mounts (the result says so), as the game takes both as mounted.
    pub fn mount<'a>(
        &'a mut self,
        console: &'a Console,
        clock: &'a mut Clock,
    ) -> (Mounted<'a>, i32) {
        let mut work = vec![0u8; 5 * SECTOR];
        work.copy_from_slice(&self.image[..5 * SECTOR]);
        let mut m = Mounted {
            card: self,
            console,
            clock,
            work,
            cur_dir: None,
            cur_fat: None,
        };
        let r = m.verify();
        (m, r)
    }

    /// The directory and table the library would take on a mount: the newer of each valid
    /// pair. None when either has no valid copy.
    pub fn current_dir(&self) -> Option<&[u8]> {
        let ok = |i: usize| {
            let d = self.sector(1 + i);
            checksum(&d[..SECTOR - 4]) == (be16(d, 0x1FFC), be16(d, 0x1FFE))
        };
        match (ok(0), ok(1)) {
            (true, true) => {
                let c0 = i32::from(be16(self.sector(1), 0x1FFA) as i16);
                let c1 = i32::from(be16(self.sector(2), 0x1FFA) as i16);
                Some(self.sector(if c0 - c1 < 0 { 2 } else { 1 }))
            }
            (true, false) => Some(self.sector(1)),
            (false, true) => Some(self.sector(2)),
            (false, false) => None,
        }
    }

    /// Formats the card as `CARDFormat` does in the console's slot at `ticks` (`OSGetTime`):
    /// a new ID, empty directories and tables. The files' sectors keep what they held.
    pub fn format(&mut self, console: &Console, ticks: u64) {
        let work = system_areas(console, ticks);
        Arc::make_mut(&mut self.image)[..5 * SECTOR].copy_from_slice(&work);
        self.write_gen = next_write_gen();
    }

    /// Writes the card image to `path` crash-safely (sibling temp file, `sync_all`, atomic
    /// rename) under a best-effort exclusive advisory lock on [`lock_path`], so concurrent
    /// saves or crashes never leave a half-written card image.
    pub fn save_atomic(&self, path: impl AsRef<Path>) -> io::Result<()> {
        let path = path.as_ref();
        let lock = acquire_best_effort(path)?;
        if lock.is_some() {
            sweep_stale_temps(path);
        }
        write_atomic_with_suffix(path, &self.image, ".card.tmp")
    }
}

/// The sibling advisory lock file used by [`CardLock`] and [`Card::save_atomic`].
pub fn lock_path(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    let path = path.as_ref();
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))?;
    let mut lock_name = OsString::from(name);
    lock_name.push(".lock");
    Ok(parent_dir(path).join(lock_name))
}

/// An exclusive advisory lock on a memory card's sibling `.lock` file, released on drop.
#[derive(Debug)]
pub struct CardLock {
    file: File,
}

impl CardLock {
    /// Tries to acquire an exclusive advisory lock for `path` without blocking.
    ///
    /// Returns [`io::ErrorKind::WouldBlock`] if another writer holds the lock.
    pub fn try_acquire(path: impl AsRef<Path>) -> io::Result<Self> {
        let lock = lock_path(path)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock)?;
        match file.try_lock() {
            Ok(()) => Ok(Self { file }),
            Err(TryLockError::WouldBlock) => Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "memory card file is locked by another writer",
            )),
            Err(TryLockError::Error(e)) => Err(e),
        }
    }
}

impl Drop for CardLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Acquires [`CardLock`] with a brief retry window for transient concurrent writers, falling
/// back to unlocked writes only when the filesystem reports [`io::ErrorKind::Unsupported`].
fn acquire_best_effort(path: &Path) -> io::Result<Option<CardLock>> {
    let deadline = Instant::now() + Duration::from_millis(500);
    loop {
        match CardLock::try_acquire(path) {
            Ok(lock) => return Ok(Some(lock)),
            Err(e) if e.kind() == io::ErrorKind::Unsupported => return Ok(None),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return Err(e);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => return Err(e),
        }
    }
}

fn parent_dir(path: &Path) -> &Path {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

/// Removes orphaned `.{file_name}.{other_pid}.{seq}.card.tmp` files left behind by crashed
/// locked [`Card::save_atomic`] processes while holding the exclusive [`CardLock`] for `path`.
/// Unlocked [`write_atomic`] calls use `.tmp` and are never touched here.
fn sweep_stale_temps(path: &Path) {
    let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
        return;
    };
    let prefix = format!(".{file_name}.");
    let pid = std::process::id();
    let Ok(entries) = std::fs::read_dir(parent_dir(path)) else {
        return;
    };
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().into_string().ok() else {
            continue;
        };
        let Some(rest) = name
            .strip_prefix(&prefix)
            .and_then(|s| s.strip_suffix(".card.tmp"))
        else {
            continue;
        };
        let Some((pid_str, seq_str)) = rest.split_once('.') else {
            continue;
        };
        if let (Ok(other_pid), Ok(_)) = (pid_str.parse::<u32>(), seq_str.parse::<u64>())
            && other_pid != pid
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Renames `from` over `to`, retrying briefly on Windows `PermissionDenied` or sharing/lock
/// violations (`ERROR_SHARING_VIOLATION` = 32, `ERROR_LOCK_VIOLATION` = 33, which Rust std maps
/// to `Uncategorized`) caused by transient AV or search-indexer handle locks.
fn rename_with_retry(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        const ERROR_SHARING_VIOLATION: i32 = 32;
        const ERROR_LOCK_VIOLATION: i32 = 33;
        let retryable = |e: &io::Error| {
            e.kind() == io::ErrorKind::PermissionDenied
                || matches!(
                    e.raw_os_error(),
                    Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)
                )
        };
        let mut last_err = None;
        for delay_ms in [0u64, 20, 40, 80, 160] {
            if delay_ms > 0 {
                std::thread::sleep(Duration::from_millis(delay_ms));
            }
            match std::fs::rename(from, to) {
                Ok(()) => return Ok(()),
                Err(e) if retryable(&e) => last_err = Some(e),
                Err(e) => return Err(e),
            }
        }
        Err(last_err.expect("loop ran at least once"))
    }
    #[cfg(not(windows))]
    {
        std::fs::rename(from, to)
    }
}

/// Removes the temp file on drop unless disarmed after a successful rename.
struct TempGuard {
    path: PathBuf,
    active: bool,
}

impl TempGuard {
    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Writes `bytes` to `path` crash-safely: creates a unique sibling temp file in the target's
/// directory, writes all bytes, calls `sync_all`, closes the handle, and atomically replaces
/// `path`. On any error the temp file is removed and any existing `path` is left untouched.
pub fn write_atomic(path: impl AsRef<Path>, bytes: &[u8]) -> io::Result<()> {
    write_atomic_with_suffix(path.as_ref(), bytes, ".tmp")
}

fn write_atomic_with_suffix(path: &Path, bytes: &[u8], suffix: &str) -> io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let file_name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))?;
    let dir = parent_dir(path);
    let pid = std::process::id();

    let (tmp_path, file) = loop {
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut name = OsString::from(".");
        name.push(file_name);
        name.push(format!(".{pid}.{seq}{suffix}"));
        let candidate = dir.join(name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(f) => break (candidate, f),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    };

    // Guard declared before the inner write block so `file` is always closed before cleanup.
    let mut guard = TempGuard {
        path: tmp_path,
        active: true,
    };
    {
        let mut file = file;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    rename_with_retry(&guard.path, path)?;
    guard.disarm();
    #[cfg(unix)]
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

/// The five system sectors `__CARDFormatRegionAsync` writes: the ID (its serial from the
/// slot's flash ID and the time), two empty directories and two empty tables.
fn system_areas(console: &Console, ticks: u64) -> Vec<u8> {
    let mut work = vec![0u8; 5 * SECTOR];
    let id = &mut work[..SECTOR];
    id.fill(0xFF);
    put16(id, 0x24, console.font_encode);
    put32(id, 20, console.counter_bias);
    put32(id, 24, console.language);
    let mut rand = ticks as i64;
    for (b, &flash) in id[..12].iter_mut().zip(&console.flash_id) {
        rand = rand.wrapping_mul(1_103_515_245).wrapping_add(12345) >> 16;
        *b = flash.wrapping_add(rand as u8);
        rand = (rand.wrapping_mul(1_103_515_245).wrapping_add(12345) >> 16) & 0x7FFF;
    }
    put32(id, 28, u32::from(console.dtv_status));
    id[12..20].copy_from_slice(&ticks.to_be_bytes());
    put16(id, 0x20, 0);
    put16(id, 0x22, 4);
    let (s, i) = checksum(&id[..0x1FC]);
    put16(id, 0x1FC, s);
    put16(id, 0x1FE, i);
    for k in 0..2 {
        let dir = &mut work[(1 + k) * SECTOR..(2 + k) * SECTOR];
        dir.fill(0xFF);
        put16(dir, 0x1FFA, k as u16);
        let (s, i) = checksum(&dir[..SECTOR - 4]);
        put16(dir, 0x1FFC, s);
        put16(dir, 0x1FFE, i);
    }
    for k in 0..2 {
        let fat = &mut work[(3 + k) * SECTOR..(4 + k) * SECTOR];
        fat.fill(0);
        put16(fat, 4, k as u16);
        put16(fat, 6, BLOCKS - SYSTEM_BLOCKS);
        put16(fat, 8, SYSTEM_BLOCKS - 1);
        let (s, i) = checksum(&fat[4..]);
        put16(fat, 0, s);
        put16(fat, 2, i);
    }
    work
}

/// A mounted card: the library's work area (its copy of the system areas) and which
/// directory and table copies are current.
pub struct Mounted<'a> {
    card: &'a mut Card,
    console: &'a Console,
    pub clock: &'a mut Clock,
    work: Vec<u8>,
    cur_dir: Option<usize>,
    cur_fat: Option<usize>,
}

impl Mounted<'_> {
    /// The library's work area: its copy of the card's five system sectors, as `CARDMount`
    /// read them and the library has changed them since.
    pub fn work(&self) -> &[u8] {
        &self.work
    }

    fn dir_buf(&self, i: usize) -> &[u8] {
        &self.work[(1 + i) * SECTOR..(2 + i) * SECTOR]
    }

    fn fat_buf(&self, i: usize) -> &[u8] {
        &self.work[(3 + i) * SECTOR..(4 + i) * SECTOR]
    }

    fn fat(&self, i: usize, block: u16) -> u16 {
        be16(self.fat_buf(i), 2 * usize::from(block))
    }

    fn valid_block(block: u16) -> bool {
        (SYSTEM_BLOCKS..BLOCKS).contains(&block)
    }

    /// `VerifyID`.
    fn verify_id(&self) -> Result<(), CardError> {
        let id = &self.work[..SECTOR];
        if be16(id, 0x20) != 0 || be16(id, 0x22) != 4 {
            return Err(CardError::Broken);
        }
        if checksum(&id[..0x1FC]) != (be16(id, 0x1FC), be16(id, 0x1FE)) {
            return Err(CardError::Broken);
        }
        if be16(id, 0x24) != self.console.font_encode {
            return Err(CardError::Encoding);
        }
        let mut rand = i64::from_be_bytes(id[12..20].try_into().unwrap());
        for (&b, &flash) in id[..12].iter().zip(&self.console.flash_id) {
            rand = rand.wrapping_mul(1_103_515_245).wrapping_add(12345) >> 16;
            if b != flash.wrapping_add(rand as u8) {
                return Err(CardError::Broken);
            }
            rand = (rand.wrapping_mul(1_103_515_245).wrapping_add(12345) >> 16) & 0x7FFF;
        }
        Ok(())
    }

    /// `VerifyDir`: the copies with bad checksums, and which copy is current (with no
    /// errors, the older copy's buffer takes the newer's contents and becomes current). The
    /// check codes are `s16`s compared as ints, so from 32,767 to -32,768 the newer reads as
    /// the older.
    fn verify_dir(&mut self) -> (u32, usize) {
        let mut errors = 0;
        let mut current = 0;
        for i in 0..2 {
            let d = self.dir_buf(i);
            if checksum(&d[..SECTOR - 4]) != (be16(d, 0x1FFC), be16(d, 0x1FFE)) {
                errors += 1;
                current = i;
                self.cur_dir = None;
            }
        }
        if errors == 0 {
            match self.cur_dir {
                None => {
                    let c0 = i32::from(be16(self.dir_buf(0), 0x1FFA) as i16);
                    let c1 = i32::from(be16(self.dir_buf(1), 0x1FFA) as i16);
                    current = if c0 - c1 < 0 { 0 } else { 1 };
                    self.cur_dir = Some(current);
                    self.copy_system(1 + (current ^ 1), 1 + current);
                }
                Some(c) => current = c,
            }
        }
        (errors, current)
    }

    /// `VerifyFAT`.
    fn verify_fat(&mut self) -> (u32, usize) {
        let mut errors = 0;
        let mut current = 0;
        for i in 0..2 {
            let f = self.fat_buf(i);
            if checksum(&f[4..]) != (be16(f, 0), be16(f, 2)) {
                errors += 1;
                current = i;
                self.cur_fat = None;
                continue;
            }
            let free = (SYSTEM_BLOCKS..BLOCKS)
                .filter(|&b| be16(f, 2 * usize::from(b)) == 0)
                .count() as u16;
            if free != be16(f, 6) {
                errors += 1;
                current = i;
                self.cur_fat = None;
            }
        }
        if errors == 0 {
            match self.cur_fat {
                None => {
                    let c0 = be16(self.fat_buf(0), 4) as i16;
                    let c1 = be16(self.fat_buf(1), 4) as i16;
                    current = if i32::from(c0) - i32::from(c1) < 0 {
                        0
                    } else {
                        1
                    };
                    self.cur_fat = Some(current);
                    self.copy_system(3 + (current ^ 1), 3 + current);
                }
                Some(c) => current = c,
            }
        }
        (errors, current)
    }

    fn copy_system(&mut self, from: usize, to: usize) {
        self.work
            .copy_within(from * SECTOR..(from + 1) * SECTOR, to * SECTOR);
    }

    /// `__CARDVerify`, the mount's check: 0, or Broken or Encoding.
    fn verify(&mut self) -> i32 {
        if let Err(e) = self.verify_id() {
            return e.code();
        }
        let errors = self.verify_dir().0 + self.verify_fat().0;
        if errors == 0 {
            0
        } else {
            CardError::Broken.code()
        }
    }

    /// `CARDCheckEx`: verifies the card again and repairs what one bad copy or orphaned
    /// blocks leave, writing the repaired copy. Broken when both copies of either are bad or
    /// a file's chain is.
    pub fn check(&mut self) -> Result<(), CardError> {
        self.verify_id()?;
        let (e1, current_dir) = self.verify_dir();
        let (e2, current_fat) = self.verify_fat();
        let errors = e1 + e2;
        if errors > 1 {
            return Err(CardError::Broken);
        }
        let (mut update_dir, mut update_fat, mut update_orphan) = (false, false, false);
        if errors == 1 {
            if self.cur_dir.is_none() {
                self.cur_dir = Some(current_dir);
                self.copy_system(1 + (current_dir ^ 1), 1 + current_dir);
                update_dir = true;
            } else {
                self.cur_fat = Some(current_fat);
                self.copy_system(3 + (current_fat ^ 1), 3 + current_fat);
                update_fat = true;
            }
        }
        let (cd, cf) = (self.cur_dir.unwrap(), self.cur_fat.unwrap());
        // The other table's buffer counts each block's uses.
        let map_at = (3 + (current_fat ^ 1)) * SECTOR;
        self.work[map_at..map_at + SECTOR].fill(0);
        for file in 0..MAX_FILES {
            let ent = self.entry_in(cd, file);
            if ent.is_free() {
                continue;
            }
            let mut block = ent.start_block();
            let mut count = 0u16;
            while block != 0xFFFF && count < ent.length() {
                let at = map_at + 2 * usize::from(block);
                if !Self::valid_block(block) {
                    return Err(CardError::Broken);
                }
                let uses = be16(&self.work, at) + 1;
                put16(&mut self.work, at, uses);
                if uses > 1 {
                    return Err(CardError::Broken);
                }
                block = self.fat(cf, block);
                count += 1;
            }
            if count != ent.length() || block != 0xFFFF {
                return Err(CardError::Broken);
            }
        }
        let mut free = 0u16;
        let fat_at = (3 + cf) * SECTOR;
        for block in SYSTEM_BLOCKS..BLOCKS {
            let next = self.fat(cf, block);
            if be16(&self.work, map_at + 2 * usize::from(block)) == 0 {
                if next != 0 {
                    put16(&mut self.work, fat_at + 2 * usize::from(block), 0);
                    update_orphan = true;
                }
                free += 1;
            } else if !Self::valid_block(next) && next != 0xFFFF {
                return Err(CardError::Broken);
            }
        }
        if free != self.fat(cf, 3) {
            put16(&mut self.work, fat_at + 6, free);
            update_orphan = true;
        }
        if update_orphan {
            let (s, i) = checksum(&self.work[fat_at + 4..fat_at + SECTOR]);
            put16(&mut self.work, fat_at, s);
            put16(&mut self.work, fat_at + 2, i);
        }
        self.copy_system(3 + cf, 3 + (current_fat ^ 1));
        if update_dir {
            self.update_dir();
        } else if update_fat || update_orphan {
            self.update_fat();
        }
        Ok(())
    }

    fn entry_in(&self, dir: usize, file: usize) -> DirEntry {
        let d = self.dir_buf(dir);
        DirEntry(
            d[file * DIR_ENTRY..(file + 1) * DIR_ENTRY]
                .try_into()
                .unwrap(),
        )
    }

    fn set_entry(&mut self, file: usize, ent: &DirEntry) {
        let at = (1 + self.cur_dir.unwrap()) * SECTOR + file * DIR_ENTRY;
        self.work[at..at + DIR_ENTRY].copy_from_slice(&ent.0);
    }

    /// The current directory's entry `file`. None while the card is broken or `file >= MAX_FILES`.
    pub fn entry(&self, file: usize) -> Option<DirEntry> {
        if file >= MAX_FILES {
            return None;
        }
        Some(self.entry_in(self.cur_dir?, file))
    }

    /// `__CARDUpdateDir`: stamps the current directory with the next check code and its
    /// checksums, writes it to its own sector, then makes the other copy current with its
    /// contents.
    fn update_dir(&mut self) {
        let cur = self.cur_dir.unwrap();
        let at = (1 + cur) * SECTOR;
        let code = be16(&self.work, at + 0x1FFA).wrapping_add(1);
        put16(&mut self.work, at + 0x1FFA, code);
        let (s, i) = checksum(&self.work[at..at + SECTOR - 4]);
        put16(&mut self.work, at + 0x1FFC, s);
        put16(&mut self.work, at + 0x1FFE, i);
        self.card.program(1 + cur, &self.work[at..at + SECTOR]);
        self.copy_system(1 + cur, 1 + (cur ^ 1));
        self.cur_dir = Some(cur ^ 1);
    }

    /// `__CARDUpdateFatBlock` on the current table.
    fn update_fat(&mut self) {
        let cur = self.cur_fat.unwrap();
        let at = (3 + cur) * SECTOR;
        let code = be16(&self.work, at + 4).wrapping_add(1);
        put16(&mut self.work, at + 4, code);
        let (s, i) = checksum(&self.work[at + 4..at + SECTOR]);
        put16(&mut self.work, at, s);
        put16(&mut self.work, at + 2, i);
        self.card.program(3 + cur, &self.work[at..at + SECTOR]);
        self.copy_system(3 + cur, 3 + (cur ^ 1));
        self.cur_fat = Some(cur ^ 1);
    }

    fn ready(&self) -> Result<(usize, usize), CardError> {
        match (self.cur_dir, self.cur_fat) {
            (Some(d), Some(f)) => Ok((d, f)),
            _ => Err(CardError::Broken),
        }
    }

    /// `CARDFreeBlocks`: free bytes, and free directory entries (counted by their names'
    /// first byte).
    pub fn free_blocks(&self) -> Result<(i32, i32), CardError> {
        let (d, f) = self.ready()?;
        let bytes = SECTOR as i32 * i32::from(self.fat(f, 3));
        let files = (0..MAX_FILES)
            .filter(|&n| self.entry_in(d, n).0[8] == 0xFF)
            .count() as i32;
        Ok((bytes, files))
    }

    /// `__CARDAccess`: the entry is this game's file.
    fn access(&self, ent: &DirEntry) -> Result<(), CardError> {
        if ent.is_free() {
            return Err(CardError::NoFile);
        }
        if ent.game_name() == self.console.game_name && ent.company() == self.console.company {
            Ok(())
        } else {
            Err(CardError::NoPerm)
        }
    }

    /// `__CARDAccess`, then `__CARDIsPublic` for another game's file.
    fn access_or_public(&self, ent: &DirEntry) -> Result<(), CardError> {
        match self.access(ent) {
            Err(CardError::NoPerm) if ent.permission() & 4 != 0 => Ok(()),
            r => r,
        }
    }

    /// `CARDOpen`: this game's file named `name`, by its number.
    pub fn open(&self, name: &[u8]) -> Result<i32, CardError> {
        let (d, _) = self.ready()?;
        for n in 0..MAX_FILES {
            let ent = self.entry_in(d, n);
            if self.access(&ent).is_err() || !ent.name_matches(name) {
                continue;
            }
            if !Self::valid_block(ent.start_block()) {
                return Err(CardError::Broken);
            }
            return Ok(n as i32);
        }
        Err(CardError::NoFile)
    }

    /// `CARDFastOpen`.
    pub fn fast_open(&self, file_no: i32) -> Result<(), CardError> {
        if !(0..MAX_FILES as i32).contains(&file_no) {
            return Err(CardError::FatalError);
        }
        let (d, _) = self.ready()?;
        let ent = self.entry_in(d, file_no as usize);
        self.access_or_public(&ent)?;
        if !Self::valid_block(ent.start_block()) {
            return Err(CardError::Broken);
        }
        Ok(())
    }

    /// `CARDGetStatus`.
    pub fn get_status(&self, file_no: i32) -> Result<Stat, CardError> {
        if !(0..MAX_FILES as i32).contains(&file_no) {
            return Err(CardError::FatalError);
        }
        let (d, _) = self.ready()?;
        let ent = self.entry_in(d, file_no as usize);
        self.access_or_public(&ent)?;
        let mut stat = Stat::default();
        stat.0[0x28..0x2C].copy_from_slice(ent.game_name());
        stat.0[0x2C..0x2E].copy_from_slice(ent.company());
        put32(&mut stat.0, 0x20, u32::from(ent.length()) * SECTOR as u32);
        stat.0[0..32].copy_from_slice(&ent.0[8..40]);
        put32(&mut stat.0, 0x24, ent.time());
        stat.0[0x2E] = ent.banner_format();
        put32(&mut stat.0, 0x30, ent.icon_addr());
        put16(&mut stat.0, 0x34, ent.icon_format());
        put16(&mut stat.0, 0x36, ent.icon_speed());
        put32(&mut stat.0, 0x38, ent.comment_addr());
        update_icon_offsets(&ent, &mut stat);
        Ok(stat)
    }

    /// `CARDSetStatus`: the entry takes the status's formats and addresses and the clock's
    /// time, and the directory is written.
    pub fn set_status(&mut self, file_no: i32, stat: &mut Stat) -> Result<(), CardError> {
        if !(0..MAX_FILES as i32).contains(&file_no)
            || (stat.icon_addr() != 0xFFFF_FFFF && stat.icon_addr() >= 512)
            || (stat.comment_addr() != 0xFFFF_FFFF
                && (SECTOR as u32 - 64) < stat.comment_addr() % SECTOR as u32)
        {
            return Err(CardError::FatalError);
        }
        let (d, _) = self.ready()?;
        let mut ent = self.entry_in(d, file_no as usize);
        self.access(&ent)?;
        ent.0[7] = stat.banner_format();
        put32(&mut ent.0, 0x2C, stat.icon_addr());
        put16(&mut ent.0, 0x30, stat.icon_format());
        put16(&mut ent.0, 0x32, stat.icon_speed());
        put32(&mut ent.0, 0x3C, stat.comment_addr());
        update_icon_offsets(&ent, stat);
        if ent.icon_addr() == 0xFFFF_FFFF {
            let speed = (ent.icon_speed() & !3) | 1;
            put16(&mut ent.0, 0x32, speed);
        }
        ent.set_time(self.clock.read());
        self.set_entry(file_no as usize, &ent);
        self.update_dir();
        Ok(())
    }

    /// The card sector of the file's sector at byte `offset` (`__CARDSeek`).
    fn seek(&self, file_no: i32, offset: u32, length: u32) -> Result<u16, CardError> {
        let (d, f) = self.ready()?;
        let ent = self.entry_in(d, file_no as usize);
        let size = u32::from(ent.length()) * SECTOR as u32;
        let end = offset.checked_add(length).ok_or(CardError::Limit)?;
        if size <= offset || size < end {
            return Err(CardError::Limit);
        }
        let mut block = ent.start_block();
        if !Self::valid_block(block) {
            return Err(CardError::Broken);
        }
        for _ in 0..offset / SECTOR as u32 {
            block = self.fat(f, block);
            if !Self::valid_block(block) {
                return Err(CardError::Broken);
            }
        }
        Ok(block)
    }

    /// `CARDRead` from an open file starting at `offset` (honoring intra-sector offsets).
    pub fn read(&self, file_no: i32, offset: u32, buf: &mut [u8]) -> Result<(), CardError> {
        self.fast_open(file_no)?;
        let (_, f) = self.ready()?;
        let len = u32::try_from(buf.len()).map_err(|_| CardError::Limit)?;
        let mut block = self.seek(file_no, offset, len)?;
        let mut in_sector = (offset as usize) % SECTOR;
        let mut done = 0;
        while done < buf.len() {
            if done > 0 {
                block = self.fat(f, block);
                if !Self::valid_block(block) {
                    return Err(CardError::Broken);
                }
            }
            let take = (SECTOR - in_sector).min(buf.len() - done);
            buf[done..done + take].copy_from_slice(
                &self.card.sector(usize::from(block))[in_sector..in_sector + take],
            );
            done += take;
            in_sector = 0;
        }
        Ok(())
    }

    /// `CARDWrite` of whole sectors to an open file: each sector erased and programmed, then
    /// the entry's time from the clock and the directory written.
    pub fn write(&mut self, file_no: i32, offset: u32, buf: &[u8]) -> Result<(), CardError> {
        if !offset.is_multiple_of(SECTOR as u32)
            || buf.is_empty()
            || !buf.len().is_multiple_of(SECTOR)
        {
            return Err(CardError::FatalError);
        }
        self.fast_open(file_no)?;
        let (d, f) = self.ready()?;
        self.access(&self.entry_in(d, file_no as usize))?;
        let len = u32::try_from(buf.len()).map_err(|_| CardError::Limit)?;
        let mut block = self.seek(file_no, offset, len)?;
        for (i, chunk) in buf.chunks(SECTOR).enumerate() {
            if i > 0 {
                block = self.fat(f, block);
                if !Self::valid_block(block) {
                    return Err(CardError::Broken);
                }
            }
            self.card.program(usize::from(block), chunk);
        }
        let (d, _) = self.ready()?;
        let mut ent = self.entry_in(d, file_no as usize);
        ent.set_time(self.clock.read());
        self.set_entry(file_no as usize, &ent);
        self.update_dir();
        Ok(())
    }

    /// `CARDCreate`: a free entry for `name`, `size` bytes of blocks allocated after the last
    /// allocated one (`__CARDAllocBlock`), the table written, then the entry and the directory.
    pub fn create(&mut self, name: &[u8], size: u32) -> Result<i32, CardError> {
        if name.len() > 32 {
            return Err(CardError::NameTooLong);
        }
        let (d, _) = self.ready()?;
        if size == 0 || !size.is_multiple_of(SECTOR as u32) {
            return Err(CardError::FatalError);
        }
        let mut free_no = None;
        for n in 0..MAX_FILES {
            let ent = self.entry_in(d, n);
            if ent.is_free() {
                free_no.get_or_insert(n);
            } else if ent.game_name() == self.console.game_name
                && ent.company() == self.console.company
                && ent.name_matches(name)
            {
                return Err(CardError::Exist);
            }
        }
        let free_no = free_no.ok_or(CardError::NoEnt)?;
        let (_, f) = self.ready()?;
        if SECTOR as u32 * u32::from(self.fat(f, 3)) < size {
            return Err(CardError::InsSpace);
        }
        let count = (size / SECTOR as u32) as u16;
        let mut ent = self.entry_in(d, free_no);
        put16(&mut ent.0, 0x38, count);
        let mut padded = [0u8; 32];
        padded[..name.len()].copy_from_slice(name);
        ent.0[8..40].copy_from_slice(&padded);
        self.set_entry(free_no, &ent);
        let start = self.alloc(count)?;
        let mut ent = self.entry_in(self.cur_dir.unwrap(), free_no);
        ent.0[0..4].copy_from_slice(&self.console.game_name);
        ent.0[4..6].copy_from_slice(&self.console.company);
        ent.0[0x34] = 4;
        ent.0[0x35] = 0;
        ent.set_start_block(start);
        ent.0[7] = 0;
        put32(&mut ent.0, 0x2C, 0xFFFF_FFFF);
        put16(&mut ent.0, 0x30, 0);
        put16(&mut ent.0, 0x32, 1);
        put32(&mut ent.0, 0x3C, 0xFFFF_FFFF);
        ent.set_time(self.clock.read());
        self.set_entry(free_no, &ent);
        self.update_dir();
        Ok(free_no as i32)
    }

    /// `__CARDAllocBlock`: `count` free blocks from the one after the last allocated, chained,
    /// and the table written.
    fn alloc(&mut self, mut count: u16) -> Result<u16, CardError> {
        let f = self.cur_fat.unwrap();
        let at = (3 + f) * SECTOR;
        let free = self.fat(f, 3);
        if free < count {
            return Err(CardError::InsSpace);
        }
        put16(&mut self.work, at + 6, free - count);
        let mut start = 0xFFFF;
        let mut prev = 0u16;
        let mut block = self.fat(f, 4);
        let mut seen = 0u16;
        while count > 0 {
            seen += 1;
            if BLOCKS - SYSTEM_BLOCKS < seen {
                return Err(CardError::Broken);
            }
            block = block.wrapping_add(1);
            if !Self::valid_block(block) {
                block = SYSTEM_BLOCKS;
            }
            if self.fat(f, block) == 0 {
                if start == 0xFFFF {
                    start = block;
                } else {
                    put16(&mut self.work, at + 2 * usize::from(prev), block);
                }
                prev = block;
                put16(&mut self.work, at + 2 * usize::from(block), 0xFFFF);
                count -= 1;
            }
        }
        put16(&mut self.work, at + 8, block);
        self.update_fat();
        Ok(start)
    }

    /// `CARDDelete`: the entry freed (all 0xFF) and written, then its blocks
    /// (`__CARDFreeBlock`) and the table.
    pub fn delete(&mut self, name: &[u8]) -> Result<(), CardError> {
        let file_no = self.file_no(name)?;
        let ent = self.entry_in(self.cur_dir.unwrap(), file_no);
        let start = ent.start_block();
        self.set_entry(file_no, &DirEntry::FREE);
        self.update_dir();
        let f = self.cur_fat.unwrap();
        let at = (3 + f) * SECTOR;
        let mut block = start;
        while block != 0xFFFF {
            if !Self::valid_block(block) {
                return Err(CardError::Broken);
            }
            let next = self.fat(f, block);
            put16(&mut self.work, at + 2 * usize::from(block), 0);
            let free = self.fat(f, 3).wrapping_add(1);
            put16(&mut self.work, at + 6, free);
            block = next;
        }
        self.update_fat();
        Ok(())
    }

    /// `CARDRename`: this game's file `old` named `new` (`strncpy`'s zeros after it) and
    /// stamped with the clock's time, then the directory written; refused when there's no
    /// `old` or there's already a `new`.
    pub fn rename(&mut self, old: &[u8], new: &[u8]) -> Result<(), CardError> {
        let first = |n: &[u8]| n.first().copied().unwrap_or(0);
        if [first(old), first(new)]
            .iter()
            .any(|&c| c == 0xFF || c == 0)
        {
            return Err(CardError::FatalError);
        }
        let len = |n: &[u8]| n.iter().take_while(|&&c| c != 0).count();
        if len(old) > 32 || len(new) > 32 {
            return Err(CardError::NameTooLong);
        }
        let (d, _) = self.ready()?;
        let (mut old_no, mut new_no) = (None, None);
        for n in 0..MAX_FILES {
            let ent = self.entry_in(d, n);
            if ent.0[0] == 0xFF
                || ent.game_name() != self.console.game_name
                || ent.company() != self.console.company
            {
                continue;
            }
            if ent.name_matches(old) {
                old_no = Some(n);
            }
            if ent.name_matches(new) {
                new_no = Some(n);
            }
        }
        let Some(old_no) = old_no else {
            return Err(CardError::NoFile);
        };
        if new_no.is_some() {
            return Err(CardError::Exist);
        }
        let mut ent = self.entry_in(d, old_no);
        self.access(&ent)?;
        for (i, b) in ent.0[8..40].iter_mut().enumerate() {
            *b = if i < len(new) { new[i] } else { 0 };
        }
        ent.set_time(self.clock.read());
        self.set_entry(old_no, &ent);
        self.update_dir();
        Ok(())
    }

    /// `__CARDGetFileNo`.
    fn file_no(&self, name: &[u8]) -> Result<usize, CardError> {
        let (d, _) = self.ready()?;
        (0..MAX_FILES)
            .find(|&n| {
                let ent = self.entry_in(d, n);
                self.access(&ent).is_ok() && ent.name_matches(name)
            })
            .ok_or(CardError::NoFile)
    }

    /// The file's blocks as the card holds them, in its chain's order.
    pub fn file_data(&self, file_no: i32) -> Result<Vec<u8>, CardError> {
        if !(0..MAX_FILES as i32).contains(&file_no) {
            return Err(CardError::FatalError);
        }
        let (d, _) = self.ready()?;
        let ent = self.entry_in(d, file_no as usize);
        let blocks = ent.length();
        if blocks > BLOCKS - SYSTEM_BLOCKS {
            return Err(CardError::Broken);
        }
        let mut buf = vec![0; usize::from(blocks) * SECTOR];
        if !buf.is_empty() {
            let (_, f) = self.ready()?;
            let mut seen = [false; BLOCKS as usize];
            let mut block = ent.start_block();
            for (i, chunk) in buf.chunks_mut(SECTOR).enumerate() {
                if i > 0 {
                    block = self.fat(f, block);
                }
                if !Self::valid_block(block) || seen[usize::from(block)] {
                    return Err(CardError::Broken);
                }
                seen[usize::from(block)] = true;
                chunk.copy_from_slice(self.card.sector(usize::from(block)));
            }
        }
        Ok(buf)
    }

    /// Brings in a file from elsewhere (a `.gci`): melee-hd's import, not a library call. The
    /// first free entry takes the entry as given but for its start block, the blocks are
    /// allocated as `CARDCreate` allocates them (the table written) and programmed, and the
    /// directory is written once. Refused as the library would refuse a create: a file of the
    /// same game, maker and name already there, no free entry or not enough free blocks.
    pub fn insert(&mut self, ent: &DirEntry, data: &[u8]) -> Result<i32, CardError> {
        let (d, f) = self.ready()?;
        if ent.is_free() || data.len() != usize::from(ent.length()) * SECTOR || data.is_empty() {
            return Err(CardError::FatalError);
        }
        let mut free_no = None;
        for n in 0..MAX_FILES {
            let e = self.entry_in(d, n);
            if e.is_free() {
                free_no.get_or_insert(n);
            } else if e.game_name() == ent.game_name()
                && e.company() == ent.company()
                && e.name_matches(ent.file_name())
            {
                return Err(CardError::Exist);
            }
        }
        let free_no = free_no.ok_or(CardError::NoEnt)?;
        if self.fat(f, 3) < ent.length() {
            return Err(CardError::InsSpace);
        }
        let start = self.alloc(ent.length())?;
        let f = self.cur_fat.unwrap();
        let mut block = start;
        for (i, chunk) in data.chunks(SECTOR).enumerate() {
            if i > 0 {
                block = self.fat(f, block);
            }
            self.card.program(usize::from(block), chunk);
        }
        let mut copy = *ent;
        copy.set_start_block(start);
        self.set_entry(free_no, &copy);
        self.update_dir();
        Ok(free_no as i32)
    }

    /// The card's file entries: number, entry.
    pub fn files(&self) -> Vec<(i32, DirEntry)> {
        let Some(d) = self.cur_dir else {
            return Vec::new();
        };
        (0..MAX_FILES)
            .map(|n| (n as i32, self.entry_in(d, n)))
            .filter(|(_, e)| !e.is_free())
            .collect()
    }

    /// `CARDFormat` on the mounted card: the system areas written, then the first copies made
    /// current with the second's contents, as `FormatCallback` leaves them.
    pub fn format(&mut self, ticks: u64) {
        self.work = system_areas(self.console, ticks);
        for n in 0..5 {
            let sector = self.work[n * SECTOR..(n + 1) * SECTOR].to_vec();
            self.card.program(n, &sector);
        }
        self.copy_system(2, 1);
        self.cur_dir = Some(0);
        self.copy_system(4, 3);
        self.cur_fat = Some(0);
    }

    /// The console the card is in.
    pub fn console(&self) -> &Console {
        self.console
    }

    /// Writes the mounted card's image to `path` crash-safely under [`CardLock`].
    pub fn save_atomic(&self, path: impl AsRef<Path>) -> io::Result<()> {
        self.card.save_atomic(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A formatted card gives back the flash ID of the slot that formatted it, whatever the
    /// format's time; a blank one, none.
    #[test]
    fn a_formatted_card_gives_back_its_slots_flash_id() {
        let console = Console::ssbm_rs();
        for ticks in [0, 1, 40_500_000 * 3600 * 24 * 365 + 12_345] {
            let mut card = Card::blank();
            card.format(&console, ticks);
            assert_eq!(card.formatting_flash_id(), Some(*b"DOLPHINSLOTA"));
            assert_eq!(&Console::ssbm_rs_slot_b(&card).flash_id, b"DOLPHINSLOTA");
        }
        assert_eq!(Card::blank().formatting_flash_id(), None);
        assert_eq!(
            &Console::ssbm_rs_slot_b(&Card::blank()).flash_id,
            b"DOLPHINSLOTB"
        );
    }

    #[test]
    fn read_applies_intra_sector_offset_and_bounds_checks() {
        let console = Console::ssbm_rs();
        let mut card = Card::blank();
        card.format(&console, 0);
        let mut clock = Clock::at(0);
        let (mut m, r) = card.mount(&console, &mut clock);
        assert_eq!(r, 0);
        let file_no = m.create(b"TestFile", (SECTOR * 2) as u32).unwrap();
        let mut payload = vec![0u8; SECTOR * 2];
        for (i, b) in payload.iter_mut().enumerate() {
            *b = (i.wrapping_mul(37) ^ (i >> 8)) as u8;
        }
        m.write(file_no, 0, &payload).unwrap();

        // Read starting mid-sector and spanning across the sector boundary.
        let mut got = vec![0u8; 1024];
        m.read(file_no, (SECTOR - 512) as u32, &mut got).unwrap();
        assert_eq!(got, &payload[SECTOR - 512..SECTOR + 512]);

        // Overflowing offset + length returns Limit instead of wrapping.
        assert_eq!(
            m.read(file_no, u32::MAX - 4, &mut got[..8]),
            Err(CardError::Limit)
        );

        // Out-of-bounds entry index returns None instead of panicking.
        assert!(m.entry(MAX_FILES).is_none());

        // Inserting a free DirEntry is refused without consuming FAT blocks.
        let (free_before, _) = m.free_blocks().unwrap();
        let mut free_ent = DirEntry([0xFF; DIR_ENTRY]);
        free_ent.0[0x38..0x3A].copy_from_slice(&1u16.to_be_bytes());
        assert_eq!(
            m.insert(&free_ent, &vec![0u8; SECTOR]),
            Err(CardError::FatalError)
        );
        assert_eq!(m.free_blocks().unwrap().0, free_before);
    }

    fn test_dir(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "melee-save-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn tmp_entries(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".tmp"))
            .collect()
    }

    #[test]
    fn write_atomic_replaces_existing_and_cleans_up_on_error() {
        let dir = test_dir("atomic");
        let path = dir.join("slot-a.card");

        // Fresh write and atomic overwrite of an existing file.
        write_atomic(&path, b"first version").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"first version");
        write_atomic(&path, b"second version!").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"second version!");
        assert!(tmp_entries(&dir).is_empty());

        // Missing parent directory fails without touching existing files or leaving temps.
        let missing = dir.join("no-such-parent").join("slot-a.card");
        let err = write_atomic(&missing, b"data").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert_eq!(std::fs::read(&path).unwrap(), b"second version!");
        assert!(tmp_entries(&dir).is_empty());

        // Empty path fails with InvalidInput.
        let err = write_atomic(Path::new(""), b"data").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

        // Rename onto an existing directory fails and removes the sibling temp file.
        let target_dir = dir.join("existing-dir");
        std::fs::create_dir(&target_dir).unwrap();
        assert!(write_atomic(&target_dir, b"cannot replace dir").is_err());
        assert!(target_dir.is_dir());
        assert!(tmp_entries(&dir).is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn card_and_mounted_save_atomic_round_trip_and_advisory_lock() {
        let dir = test_dir("card-save");
        let path = dir.join("slot-a.card");

        let console = Console::ssbm_rs();
        let mut card = Card::blank();
        card.format(&console, 12345);
        card.save_atomic(&path).unwrap();
        let loaded = Card::from_image(std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(loaded, card);

        // Mutate through Mounted and save atomically over the existing file.
        let mut clock = Clock::at(99);
        let (mut m, r) = card.mount(&console, &mut clock);
        assert_eq!(r, 0);
        let fno = m.create(b"SaveSlot", SECTOR as u32).unwrap();
        let payload = vec![0x5Au8; SECTOR];
        m.write(fno, 0, &payload).unwrap();
        m.save_atomic(&path).unwrap();
        drop(m);

        let mut reloaded = Card::from_image(std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(reloaded, card);
        let mut c2 = Clock::at(0);
        let (m2, r2) = reloaded.mount(&console, &mut c2);
        assert_eq!(r2, 0);
        assert_eq!(
            m2.file_data(m2.open(b"SaveSlot").unwrap()).unwrap(),
            payload
        );
        drop(m2);
        assert!(tmp_entries(&dir).is_empty());

        // Holding CardLock blocks another CardLock and save_atomic while keeping the file intact.
        let before = std::fs::read(&path).unwrap();
        let guard = CardLock::try_acquire(&path).unwrap();
        assert_eq!(
            CardLock::try_acquire(&path).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        let mut other = Card::blank();
        other.format(&console, 999);
        assert_eq!(
            other.save_atomic(&path).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
        drop(guard);

        // Once released, save_atomic succeeds.
        other.save_atomic(&path).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), other.image());
        assert!(tmp_entries(&dir).is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_card_saves_never_corrupt_image() {
        let dir = test_dir("card-race");
        let path = dir.join("shared.card");
        let console = Console::ssbm_rs();
        let mut card_a = Card::blank();
        card_a.format(&console, 111);
        let mut card_b = Card::blank();
        card_b.format(&console, 222);

        let (ok_a, ok_b) = std::thread::scope(|s| {
            let pa = path.clone();
            let pb = path.clone();
            let ca = card_a.clone();
            let cb = card_b.clone();
            let t1 = s.spawn(move || {
                let mut ok = 0usize;
                for _ in 0..8 {
                    match ca.save_atomic(&pa) {
                        Ok(()) => ok += 1,
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                        Err(e) => panic!("unexpected concurrent save error: {e}"),
                    }
                    std::thread::yield_now();
                }
                ok
            });
            let t2 = s.spawn(move || {
                let mut ok = 0usize;
                for _ in 0..8 {
                    match cb.save_atomic(&pb) {
                        Ok(()) => ok += 1,
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                        Err(e) => panic!("unexpected concurrent save error: {e}"),
                    }
                    std::thread::yield_now();
                }
                ok
            });
            (t1.join().unwrap(), t2.join().unwrap())
        });

        assert!(ok_a + ok_b >= 8, "expected >= 8 saves, got {ok_a} + {ok_b}");
        let final_bytes = std::fs::read(&path).unwrap();
        assert!(final_bytes == card_a.image() || final_bytes == card_b.image());
        assert!(tmp_entries(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `Card` clones share the underlying 512 KiB buffer until mutated, and `write_gen` stays
    /// stable on reads/clones while strictly advancing on every write or format.
    #[test]
    fn card_clone_is_cow_and_write_gen_tracks_mutations() {
        let console = Console::ssbm_rs();
        let mut card = Card::blank();
        let g0 = card.write_gen();

        // Clone and clone_from share the same Arc and write_gen.
        let snap0 = card.clone();
        assert!(Arc::ptr_eq(&card.image, &snap0.image));
        assert_eq!(snap0.write_gen(), g0);
        let mut target = Card::blank();
        target.clone_from(&card);
        assert!(Arc::ptr_eq(&card.image, &target.image));
        assert_eq!(target.write_gen(), g0);

        // Formatting detaches CoW and bumps write_gen while leaving the earlier clone intact.
        card.format(&console, 42);
        let g1 = card.write_gen();
        assert!(g1 > g0);
        assert!(!Arc::ptr_eq(&card.image, &snap0.image));
        assert_ne!(card, snap0);

        // Read-only mount + check keep CoW sharing and write_gen unchanged.
        let snap1 = card.clone();
        assert!(Arc::ptr_eq(&card.image, &snap1.image));
        let mut clock = Clock::at(100);
        {
            let (mut m, r) = card.mount(&console, &mut clock);
            assert_eq!(r, 0);
            m.check().unwrap();
        }
        assert!(Arc::ptr_eq(&card.image, &snap1.image));
        assert_eq!(card.write_gen(), g1);

        // Creating and writing a file detaches CoW and bumps write_gen.
        {
            let (mut m, r) = card.mount(&console, &mut clock);
            assert_eq!(r, 0);
            let fno = m.create(b"CowTest", SECTOR as u32).unwrap();
            m.write(fno, 0, &vec![0x77; SECTOR]).unwrap();
        }
        let g2 = card.write_gen();
        assert!(g2 > g1);
        assert!(!Arc::ptr_eq(&card.image, &snap1.image));
        assert_ne!(card, snap1);

        // Two cards with identical bytes compare equal even with distinct write_gen values.
        let reloaded = Card::from_image(card.image().to_vec()).unwrap();
        assert_ne!(reloaded.write_gen(), card.write_gen());
        assert_eq!(reloaded, card);
    }

    #[test]
    fn save_atomic_sweeps_stale_other_pid_temps_only() {
        let dir = std::env::temp_dir().join(format!("melee-save-sweep-tmp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("card.raw");
        let own_pid = std::process::id();
        let other_pid = own_pid.wrapping_add(1).max(1);
        let stale = dir.join(format!(".card.raw.{other_pid}.0.card.tmp"));
        let own = dir.join(format!(".card.raw.{own_pid}.999.card.tmp"));
        let unlocked = dir.join(format!(".card.raw.{other_pid}.1.tmp"));
        std::fs::write(&stale, b"orphaned").unwrap();
        std::fs::write(&own, b"in-flight").unwrap();
        std::fs::write(&unlocked, b"unlocked-export").unwrap();

        let card = Card::blank();
        card.save_atomic(&path).unwrap();

        assert!(
            !stale.exists(),
            "stale locked card temp from dead/other PID should be swept"
        );
        assert!(own.exists(), "current-PID temp must not be swept");
        assert!(
            unlocked.exists(),
            "unlocked write_atomic .tmp from another PID must not be swept by CardLock"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
