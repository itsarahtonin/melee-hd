//! Reads ssbm-rs's `STATE_TRACE` files: the game's raw state at the end of every engine tick
//! (ssbm-rs `tools/run/src/trace.rs` documents the format). Version 3 adds main memory
//! (`STATE_TRACE_MEMORY=1`): each tick's changed pages, XORed with what they held the tick
//! before, which [`Image`] keeps whole. Version 4 adds the time base to those ticks. Version 5
//! records the pages the main thread's stack and the GX FIFO share with the rest of memory,
//! their own bytes held at zero, where earlier versions left those pages out (the OS heap
//! descriptors after the FIFO among them).

use std::io::Read;

const MAGIC: &[u8; 8] = b"SSBMTRC\0";
const VERSIONS: std::ops::RangeInclusive<u32> = 2..=5;

/// Main memory's address and size.
pub const MEM1: u32 = 0x8000_0000;
pub const MEM1_SIZE: usize = 24 << 20;

/// What a region holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Seed,
    Players,
    Stage,
    Camera,
    Fighter,
    Item,
    /// A fighter's model joint, in its tree's pre-order.
    JObj,
    /// A page of main memory XORed with what it held at the previous tick.
    Page,
    /// The time base at the tick's end, with memory (version 4).
    Time,
}

impl Kind {
    fn from_byte(b: u8) -> Option<Self> {
        Some(match b {
            0 => Kind::Seed,
            1 => Kind::Players,
            2 => Kind::Stage,
            3 => Kind::Camera,
            4 => Kind::Fighter,
            5 => Kind::Item,
            6 => Kind::JObj,
            7 => Kind::Page,
            8 => Kind::Time,
            _ => return None,
        })
    }
}

/// A run of the game's memory, big-endian as the game keeps it.
pub struct Region {
    pub kind: Kind,
    /// Where it was, and the GObj owning a fighter or item (0 for globals): what ties a
    /// fighter or item to itself from tick to tick.
    pub address: u32,
    #[allow(dead_code)]
    pub gobj: u32,
    pub bytes: Vec<u8>,
}

impl Region {
    pub fn u8(&self, at: usize) -> u8 {
        self.bytes[at]
    }
    pub fn u32(&self, at: usize) -> u32 {
        u32::from_be_bytes(self.bytes[at..at + 4].try_into().unwrap())
    }
    #[allow(dead_code)]
    pub fn get_u8(&self, at: usize) -> Option<u8> {
        self.bytes.get(at).copied()
    }
    #[allow(dead_code)]
    pub fn get_u32(&self, at: usize) -> Option<u32> {
        let slice = self.bytes.get(at..at.checked_add(4)?)?;
        Some(u32::from_be_bytes(slice.try_into().unwrap()))
    }
}

pub struct Tick {
    pub number: u32,
    pub regions: Vec<Region>,
}

impl Tick {
    pub fn of(&self, kind: Kind) -> impl Iterator<Item = &Region> {
        self.regions.iter().filter(move |r| r.kind == kind)
    }
}

fn u32(r: &mut impl Read) -> std::io::Result<u32> {
    let mut b = [0; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

type Decoder = zstd::Decoder<'static, std::io::BufReader<std::io::BufReader<std::fs::File>>>;

/// A trace read a tick at a time.
pub struct Reader {
    path: String,
    /// The format's version.
    pub version: u32,
    z: Decoder,
    next: u32,
}

impl Reader {
    pub fn open(path: &str) -> Reader {
        let file = std::fs::File::open(path).unwrap_or_else(|e| panic!("{path}: {e}"));
        let mut r = std::io::BufReader::new(file);
        let mut magic = [0; 8];
        r.read_exact(&mut magic)
            .unwrap_or_else(|e| panic!("{path}: {e}"));
        assert!(&magic == MAGIC, "{path}: not a state trace");
        let version = u32(&mut r).unwrap();
        assert!(
            VERSIONS.contains(&version),
            "{path}: trace version {version}, expected {VERSIONS:?}"
        );
        Reader {
            path: path.to_owned(),
            version,
            z: zstd::Decoder::new(r).unwrap(),
            next: 0,
        }
    }

    /// The next tick, or none at the end. A run cut short ends at its last complete tick;
    /// non-EOF decoder errors, unknown region kinds, and invalid lengths fail loudly instead of
    /// silently masquerading as a clean prefix.
    pub fn tick(&mut self) -> Option<Tick> {
        let tick = match read_tick(&mut self.z) {
            Ok(Some(t)) => t,
            Ok(None) => return None,
            Err(ReadError::TruncatedMidTick) => {
                eprintln!(
                    "{}: trace cut short mid-tick after tick {}",
                    self.path, self.next
                );
                return None;
            }
            Err(ReadError::Corrupt(msg)) => {
                panic!("{}: corrupt trace at tick {}: {msg}", self.path, self.next);
            }
        };
        assert!(
            tick.number == self.next,
            "{}: tick {} where {} was due",
            self.path,
            tick.number,
            self.next
        );
        self.next += 1;
        Some(tick)
    }
}

#[derive(Debug)]
enum ReadError {
    TruncatedMidTick,
    Corrupt(String),
}

/// Reads `buf.len()` bytes; `Ok(true)` on success, `Ok(false)` on clean EOF at byte 0,
/// `Err(TruncatedMidTick)` on EOF partway through, `Err(Corrupt)` on any non-EOF I/O or decoder
/// error.
fn read_exact_or_eof(r: &mut impl Read, buf: &mut [u8]) -> Result<bool, ReadError> {
    let mut got = 0;
    while got < buf.len() {
        match r.read(&mut buf[got..]) {
            Ok(0) => {
                return if got == 0 {
                    Ok(false)
                } else {
                    Err(ReadError::TruncatedMidTick)
                };
            }
            Ok(n) => got += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                return Err(ReadError::TruncatedMidTick);
            }
            Err(e) => return Err(ReadError::Corrupt(e.to_string())),
        }
    }
    Ok(true)
}

fn read_u32_mid(r: &mut impl Read) -> Result<u32, ReadError> {
    let mut b = [0u8; 4];
    if !read_exact_or_eof(r, &mut b)? {
        return Err(ReadError::TruncatedMidTick);
    }
    Ok(u32::from_le_bytes(b))
}

/// Every tick in the file, without main memory's pages.
pub fn read(path: &str) -> Vec<Tick> {
    let mut r = Reader::open(path);
    let mut ticks = Vec::new();
    while let Some(mut tick) = r.tick() {
        tick.regions
            .retain(|r| !matches!(r.kind, Kind::Page | Kind::Time));
        ticks.push(tick);
    }
    ticks
}

fn read_tick(r: &mut impl Read) -> Result<Option<Tick>, ReadError> {
    const MAX_REGIONS: u32 = 100_000;
    let mut first = [0u8; 4];
    if !read_exact_or_eof(r, &mut first)? {
        return Ok(None);
    }
    let number = u32::from_le_bytes(first);
    let count = read_u32_mid(r)?;
    if count > MAX_REGIONS {
        return Err(ReadError::Corrupt(format!(
            "region count {count} exceeds limit"
        )));
    }
    let mut regions = Vec::with_capacity((count as usize).min(4096));
    for _ in 0..count {
        let mut kind_byte = [0; 1];
        if !read_exact_or_eof(r, &mut kind_byte)? {
            return Err(ReadError::TruncatedMidTick);
        }
        let kind = Kind::from_byte(kind_byte[0]).ok_or_else(|| {
            ReadError::Corrupt(format!("unknown region kind {:#x}", kind_byte[0]))
        })?;
        let address = read_u32_mid(r)?;
        let gobj = read_u32_mid(r)?;
        let len = read_u32_mid(r)?;
        if (len as usize) > MEM1_SIZE {
            return Err(ReadError::Corrupt(format!(
                "region length {len} exceeds MEM1"
            )));
        }
        match kind {
            Kind::Page => {
                let Some(off) = address.checked_sub(MEM1) else {
                    return Err(ReadError::Corrupt(format!(
                        "page address {address:#x} is below MEM1 ({MEM1:#x})"
                    )));
                };
                if (off as usize)
                    .checked_add(len as usize)
                    .is_none_or(|end| end > MEM1_SIZE)
                {
                    return Err(ReadError::Corrupt(format!(
                        "page region {address:#x}..+{len} exceeds MEM1"
                    )));
                }
            }
            Kind::Time if len < 8 => {
                return Err(ReadError::Corrupt(format!(
                    "time region length {len} is shorter than 8 bytes"
                )));
            }
            Kind::Seed if len < 4 => {
                return Err(ReadError::Corrupt(format!(
                    "seed region length {len} is shorter than 4 bytes"
                )));
            }
            _ => {}
        }
        let mut bytes = vec![0; len as usize];
        if !bytes.is_empty() && !read_exact_or_eof(r, &mut bytes)? {
            return Err(ReadError::TruncatedMidTick);
        }
        regions.push(Region {
            kind,
            address,
            gobj,
            bytes,
        });
    }
    Ok(Some(Tick { number, regions }))
}

/// Main memory as a trace with pages last held it.
pub struct Image {
    pub mem1: Vec<u8>,
    /// Whether any tick so far held pages.
    pub seen: bool,
    /// The time base at the last tick that held it.
    pub tb: Option<u64>,
    /// A bit for each page ([`melee_capture::PAGE`]) a tick changed since the last
    /// [`Image::take_changed`].
    changed: Vec<u64>,
}

impl Default for Image {
    fn default() -> Self {
        Image {
            mem1: vec![0; MEM1_SIZE],
            seen: false,
            tb: None,
            changed: vec![0; (MEM1_SIZE / melee_capture::PAGE).div_ceil(64)],
        }
    }
}

impl Image {
    /// Applies a tick's pages: memory as it stood at the end of that tick.
    pub fn apply(&mut self, tick: &Tick) {
        for p in tick.of(Kind::Page) {
            let at = (p.address - MEM1) as usize;
            for (m, x) in self.mem1[at..at + p.bytes.len()].iter_mut().zip(&p.bytes) {
                *m ^= x;
            }
            let pages =
                at / melee_capture::PAGE..(at + p.bytes.len()).div_ceil(melee_capture::PAGE);
            for page in pages {
                self.changed[page / 64] |= 1 << (page % 64);
            }
            self.seen = true;
        }
        if let Some(t) = tick.of(Kind::Time).next() {
            self.tb = Some(u64::from_be_bytes(t.bytes[..8].try_into().unwrap()));
        }
    }

    /// Reverts the `Kind::Page` XOR deltas from `tick`, restoring `mem1` to its pre-tick bytes.
    #[allow(dead_code)]
    pub fn undo_pages(&mut self, tick: &Tick) {
        for p in tick.of(Kind::Page) {
            let at = (p.address - MEM1) as usize;
            for (m, x) in self.mem1[at..at + p.bytes.len()].iter_mut().zip(&p.bytes) {
                *m ^= x;
            }
        }
    }

    pub fn u32(&self, addr: u32) -> u32 {
        let i = (addr - MEM1) as usize;
        u32::from_be_bytes(self.mem1[i..i + 4].try_into().unwrap())
    }

    #[allow(dead_code)]
    pub fn get_u32(&self, addr: u32) -> Option<u32> {
        let off = addr.checked_sub(MEM1)? as usize;
        let slice = self.mem1.get(off..off.checked_add(4)?)?;
        Some(u32::from_be_bytes(slice.try_into().unwrap()))
    }

    /// The pages the ticks applied since the last call changed (or may have: a page a tick
    /// holds is one that changed), in increasing order.
    pub fn take_changed(&mut self) -> Vec<usize> {
        let mut out = Vec::new();
        for (w, bits) in self.changed.iter_mut().enumerate() {
            while *bits != 0 {
                out.push(64 * w + bits.trailing_zeros() as usize);
                *bits &= *bits - 1;
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_tick(number: u32, regions: &[(u8, u32, u32, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&number.to_le_bytes());
        out.extend_from_slice(&(regions.len() as u32).to_le_bytes());
        for &(kind, addr, gobj, bytes) in regions {
            out.push(kind);
            out.extend_from_slice(&addr.to_le_bytes());
            out.extend_from_slice(&gobj.to_le_bytes());
            out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            out.extend_from_slice(bytes);
        }
        out
    }

    #[test]
    fn read_tick_rejects_out_of_bounds_pages_and_short_time_regions() {
        // Page address below MEM1 must return Corrupt instead of underflowing in Image::apply.
        let low = encode_tick(1, &[(Kind::Page as u8, MEM1 - 4, 0, &[1, 2, 3, 4])]);
        assert!(matches!(
            read_tick(&mut low.as_slice()),
            Err(ReadError::Corrupt(_))
        ));

        // Page region running past MEM1 + MEM1_SIZE must return Corrupt.
        let high = encode_tick(
            2,
            &[(
                Kind::Page as u8,
                MEM1 + MEM1_SIZE as u32 - 2,
                0,
                &[1, 2, 3, 4],
            )],
        );
        assert!(matches!(
            read_tick(&mut high.as_slice()),
            Err(ReadError::Corrupt(_))
        ));

        // Time region shorter than 8 bytes must return Corrupt.
        let short_time = encode_tick(3, &[(Kind::Time as u8, 0, 0, &[1, 2, 3, 4])]);
        assert!(matches!(
            read_tick(&mut short_time.as_slice()),
            Err(ReadError::Corrupt(_))
        ));

        // Seed region shorter than 4 bytes must return Corrupt.
        let short_seed = encode_tick(3, &[(Kind::Seed as u8, 0, 0, &[1, 2, 3])]);
        assert!(matches!(
            read_tick(&mut short_seed.as_slice()),
            Err(ReadError::Corrupt(_))
        ));

        // Valid page + time regions parse and apply cleanly.
        let tb = 0x0102_0304_0506_0708u64.to_be_bytes();
        let valid = encode_tick(
            4,
            &[
                (Kind::Page as u8, MEM1 + 0x100, 0, &[0xAA, 0xBB, 0xCC, 0xDD]),
                (Kind::Time as u8, 0, 0, &tb),
            ],
        );
        let tick = read_tick(&mut valid.as_slice()).unwrap().unwrap();
        let mut img = Image::default();
        img.apply(&tick);
        assert_eq!(img.u32(MEM1 + 0x100), 0xAABB_CCDD);
        assert_eq!(img.tb, Some(0x0102_0304_0506_0708));
        img.undo_pages(&tick);
        assert_eq!(img.u32(MEM1 + 0x100), 0);
    }
}
