//! Deterministic negative and fuzz-style tests for `melee-data` parsers: DAT archives,
//! disc/FST handling, and NKit restoration.

use std::io::Read;

use melee_data::archive::{Archive, ArchiveError};
use melee_data::disc::Disc;
use melee_data::nkit::{self, Header, NKitError, Restored};
use nod::read::{DiscOptions, DiscReader};
use nod::util::lfg::LaggedFibonacci;

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        // SplitMix64: fast, deterministic, strong avalanche.
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn usize(&mut self, bound: usize) -> usize {
        (self.next_u64() as usize) % bound
    }

    fn bytes(&mut self, len: usize) -> Vec<u8> {
        let mut out = vec![0u8; len];
        let mut i = 0;
        while i < len {
            let w = self.next_u64().to_le_bytes();
            let take = (len - i).min(8);
            out[i..i + take].copy_from_slice(&w[..take]);
            i += take;
        }
        out
    }
}

/// Builds a small valid DAT archive with data, relocs, publics, externs, and symbol strings.
fn valid_dat() -> Vec<u8> {
    let mut data = vec![0u8; 32];
    // Extern chain: offset 0 -> 8 -> 0xFFFF_FFFF.
    data[0..4].copy_from_slice(&8u32.to_be_bytes());
    data[8..12].copy_from_slice(&u32::MAX.to_be_bytes());
    // Pointer at offset 16 -> 24.
    data[16..20].copy_from_slice(&24u32.to_be_bytes());

    let relocs: &[u32] = &[16, 17]; // one aligned, one unaligned
    let publics: &[(u32, u32)] = &[(0, 0)]; // "pub0" at sym offset 0
    let externs: &[(u32, u32)] = &[(0, 5)]; // "ext0" at sym offset 5
    let syms = b"pub0\0ext0\0";

    let total =
        0x20 + data.len() + relocs.len() * 4 + (publics.len() + externs.len()) * 8 + syms.len();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&(total as u32).to_be_bytes());
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(&(relocs.len() as u32).to_be_bytes());
    out.extend_from_slice(&(publics.len() as u32).to_be_bytes());
    out.extend_from_slice(&(externs.len() as u32).to_be_bytes());
    out.resize(0x20, 0);
    out.extend_from_slice(&data);
    for &r in relocs {
        out.extend_from_slice(&r.to_be_bytes());
    }
    for &(off, sym) in publics {
        out.extend_from_slice(&off.to_be_bytes());
        out.extend_from_slice(&sym.to_be_bytes());
    }
    for &(off, sym) in externs {
        out.extend_from_slice(&off.to_be_bytes());
        out.extend_from_slice(&sym.to_be_bytes());
    }
    out.extend_from_slice(syms);
    out
}

/// Exercises safe accessor methods on any successfully parsed `Archive`.
fn exercise_archive(a: &Archive) {
    let _ = a.data().len();
    let _ = a.file_byte(0);
    let _ = a.file_byte(u32::MAX);
    let _ = a.relocs().len();
    let _ = a.unaligned_relocs().count();
    for (name, off) in a.publics() {
        let _ = a.public(name);
        let _ = a.is_pointer(off);
        if (off as usize)
            .checked_add(4)
            .is_some_and(|end| end <= a.data().len())
        {
            let _ = a.ptr(off);
        }
    }
    for i in 0..8 {
        if let Some(name) = a.extern_name(i) {
            let slots = a.extern_slots(name);
            assert!(slots.len() <= a.data().len());
        }
    }
    let _ = a.is_pointer(0);
    let _ = a.is_pointer(u32::MAX);
}

#[test]
fn fuzz_archive_parse_and_extern_chains() {
    let base = valid_dat();
    let ok = Archive::parse(&base).expect("valid synthetic DAT parses");
    assert_eq!(ok.public("pub0"), Some(0));
    assert_eq!(ok.extern_slots("ext0"), vec![0, 8]);
    exercise_archive(&ok);

    // Every truncation prefix of a valid DAT.
    for cut in 0..base.len() {
        let _ = Archive::parse(&base[..cut]);
    }

    // Extreme header counts with matching file length (must never OOM or panic).
    for field_off in [4usize, 8, 0xC, 0x10] {
        for extreme in [u32::MAX, 0x8000_0000, 0x4000_0000, 0x2000_0001, 0x1000_0000] {
            let mut buf = vec![0u8; 0x20];
            let len = buf.len() as u32;
            buf[0..4].copy_from_slice(&len.to_be_bytes());
            buf[field_off..field_off + 4].copy_from_slice(&extreme.to_be_bytes());
            assert!(matches!(Archive::parse(&buf), Err(ArchiveError::Truncated)));
        }
    }

    // Cyclic extern chain (0 -> 4 -> 8 -> 0) and tail-overflow extern offset (u32::MAX - 2).
    let mut cyc = valid_dat();
    cyc[0x20..0x24].copy_from_slice(&4u32.to_be_bytes());
    cyc[0x24..0x28].copy_from_slice(&8u32.to_be_bytes());
    cyc[0x28..0x2C].copy_from_slice(&0u32.to_be_bytes());
    let parsed = Archive::parse(&cyc).unwrap();
    assert_eq!(parsed.extern_slots("ext0"), vec![0, 4, 8]);

    let mut tail = valid_dat();
    tail[0x20..0x24].copy_from_slice(&(u32::MAX - 2).to_be_bytes());
    let parsed = Archive::parse(&tail).unwrap();
    assert_eq!(parsed.extern_slots("ext0"), vec![0]);

    // Deterministic bit-flips and random blobs with matching file_size header to reach deep parsing.
    let mut rng = Rng::new(0xDA7A_1001);
    for _ in 0..600 {
        let mut mutated = base.clone();
        let flips = 1 + rng.usize(6);
        for _ in 0..flips {
            let idx = rng.usize(mutated.len());
            mutated[idx] ^= 1 << rng.usize(8);
        }
        // Half the time fix up the file-size field so table/symbol parsing is exercised deeply.
        if rng.next_u64() & 1 == 0 {
            let len = mutated.len() as u32;
            mutated[0..4].copy_from_slice(&len.to_be_bytes());
        }
        if let Ok(a) = Archive::parse_in(&mutated, &[0xAA; 16]) {
            exercise_archive(&a);
        }
    }

    for _ in 0..800 {
        let len = rng.usize(512);
        let mut blob = rng.bytes(len);
        if blob.len() >= 4 && (rng.next_u64() & 1 == 0) {
            let l = blob.len() as u32;
            blob[0..4].copy_from_slice(&l.to_be_bytes());
        }
        if let Ok(a) = Archive::parse(&blob) {
            exercise_archive(&a);
        }
    }
}

/// Minimal valid synthetic NKit image (mirrors `nkit.rs`'s unit test).
fn valid_nkit() -> Vec<u8> {
    let size = 0x8000usize;
    let fst_at = 0x2440u32;
    let mut retail_fst = Vec::new();
    retail_fst.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2]);
    retail_fst.extend_from_slice(&[0, 0, 0, 0]);
    retail_fst.extend_from_slice(&0x7000u32.to_be_bytes());
    retail_fst.extend_from_slice(&0x1000u32.to_be_bytes());
    retail_fst.extend_from_slice(b"a\0\0\0");

    let head_len = fst_at as usize + retail_fst.len();
    let data: Vec<u8> = (0..0x1000).map(|i| (i * 13) as u8).collect();
    let mut retail = vec![0u8; size];
    retail[..6].copy_from_slice(b"GALE01");
    retail[7] = 2;
    retail[0x1C..0x20].copy_from_slice(&0xC233_9F3Du32.to_be_bytes());
    retail[0x420..0x424].copy_from_slice(&0x440u32.to_be_bytes());
    retail[0x424..0x428].copy_from_slice(&fst_at.to_be_bytes());
    retail[0x428..0x42C].copy_from_slice(&(retail_fst.len() as u32).to_be_bytes());
    retail[fst_at as usize..head_len].copy_from_slice(&retail_fst);
    let j = head_len + 0x1C;
    LaggedFibonacci::default().fill_sector_chunked(&mut retail[j..0x7000], *b"GALE", 0, j as u64);
    retail[0x7000..].copy_from_slice(&data);
    let crc = crc32fast::hash(&retail);

    let mut nkit = vec![0u8; fst_at as usize];
    nkit[..6].copy_from_slice(b"GALE01");
    nkit[7] = 2;
    nkit[0x1C..0x20].copy_from_slice(&0xC233_9F3Du32.to_be_bytes());
    nkit[0x200..0x208].copy_from_slice(nkit::MAGIC);
    nkit[0x208..0x20C].copy_from_slice(&crc.to_be_bytes());
    nkit[0x210..0x214].copy_from_slice(&(size as u32).to_be_bytes());
    nkit[0x420..0x424].copy_from_slice(&0x440u32.to_be_bytes());
    nkit[0x424..0x428].copy_from_slice(&fst_at.to_be_bytes());
    nkit[0x428..0x42C].copy_from_slice(&(retail_fst.len() as u32).to_be_bytes());
    let mut nkit_fst = retail_fst;
    nkit_fst[16..20].copy_from_slice(&(head_len as u32 + 4).to_be_bytes());
    nkit.extend_from_slice(&nkit_fst);
    nkit.extend_from_slice(&(0x7000 - head_len as u32).to_be_bytes());
    nkit.extend_from_slice(&data);
    nkit
}

fn open_restored(bytes: Vec<u8>) -> Result<Restored, NKitError> {
    let reader = DiscReader::new_stream(Box::new(bytes), &DiscOptions::default())?;
    Restored::new(reader)
}

#[test]
fn fuzz_nkit_and_disc_parsers() {
    let base = valid_nkit();
    let mut r = open_restored(base.clone()).expect("synthetic NKit parses");
    r.verify().expect("synthetic NKit verifies");

    // Overflowing read_at offset must return Err, never panic or wrap (including when the last
    // piece is Zero/Junk, where wrapping `offset + len` would otherwise read without an I/O error).
    let mut small = [0u8; 16];
    assert!(r.read_at(&mut small, u64::MAX).is_err());
    assert!(r.read_at(&mut small, u64::MAX - 4).is_err());
    assert!(r.read_at(&mut small, r.size()).is_err());
    let mut padded_tail = base.clone();
    // Claim retail size larger than the file's end so Layout appends a trailing `Kind::Zero` piece.
    padded_tail[0x210..0x214].copy_from_slice(&0x10000u32.to_be_bytes());
    let mut r_zero = open_restored(padded_tail).expect("padded NKit parses");
    assert!(r_zero.read_at(&mut small, u64::MAX).is_err());
    assert!(r_zero.read_at(&mut small, u64::MAX - 4).is_err());

    // Malformed boot header FST sizes / offsets / DOL offsets.
    for (off, val) in [
        (0x420usize, 0xFFFF_FFFFu32), // dol >= fst_at
        (0x424, 0x0000_0100),         // fst_at < BOOT
        (0x424, 0xFFFF_FFF0),         // fst_at + fst_size overflow
        (0x428, 0),                   // fst_size == 0
        (0x428, 0xFFFF_FFFF),         // fst_size huge
        (0x210, 0),                   // retail size 0
        (0x210, u32::MAX),            // retail size 4 GiB
    ] {
        let mut bad = base.clone();
        bad[off..off + 4].copy_from_slice(&val.to_be_bytes());
        if let Ok(mut restored) = open_restored(bad) {
            let mut probe = [0u8; 64];
            let _ = restored.read_at(&mut probe, 0);
        }
    }

    // Mutated FST entries (bad directory bounds, count = 0 / u32::MAX, zero file offset).
    let fst_at = 0x2440usize;
    for bad_fst in [
        vec![1, 0, 0, 0, 0, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF], // count = u32::MAX
        vec![1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],             // count = 0
        vec![
            1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, // root count = 2
            1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, // subdir next <= i
        ],
        vec![
            1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, // root count = 2
            1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 9, // subdir next > end
        ],
        vec![
            1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, // root count = 2
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 8, // file offset == 0
        ],
    ] {
        let mut bad = base.clone();
        bad[fst_at..fst_at + bad_fst.len()].copy_from_slice(&bad_fst);
        assert!(open_restored(bad).is_err());
    }

    // Mutated NKit images and random streams.
    let mut rng = Rng::new(0x0F00_D15C);
    for _ in 0..300 {
        let mut mutated = base.clone();
        let flips = 1 + rng.usize(12);
        for _ in 0..flips {
            let idx = rng.usize(mutated.len());
            mutated[idx] ^= 1 << rng.usize(8);
        }
        // Keep GameCube magic and NKIT magic intact most of the time so we fuzz deeper paths.
        if rng.next_u64() & 3 != 0 {
            mutated[0x1C..0x20].copy_from_slice(&0xC233_9F3Du32.to_be_bytes());
            mutated[0x200..0x208].copy_from_slice(nkit::MAGIC);
        }
        if rng.next_u64() & 7 == 0 {
            let cut = rng.usize(mutated.len());
            mutated.truncate(cut);
        }
        if let Ok(mut restored) = open_restored(mutated) {
            let mut buf = [0u8; 256];
            let _ = restored.read_at(&mut buf, 0);
            if let Ok(disc) = Disc::restored(restored) {
                let _ = disc.files();
                let _ = disc.entries();
                let _ = disc.read_file("a");
                let _ = disc.read_after("a");
            }
        }
    }

    // Random arbitrary byte blobs through DiscReader + Header::read + Restored::new.
    for _ in 0..200 {
        let len = rng.usize(2048);
        let blob = rng.bytes(len);
        if let Ok(reader) = DiscReader::new_stream(Box::new(blob), &DiscOptions::default()) {
            let _ = Header::read(&reader);
            if let Ok(mut restored) = Restored::new(reader) {
                let mut probe = [0u8; 32];
                let _ = restored.read_at(&mut probe, 0);
            }
        }
    }

    // Malformed disc files on disk rejected cleanly by `Disc::open`.
    let dir = std::env::temp_dir().join(format!("melee-data-fuzz-disc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (i, payload) in [
        Vec::new(),
        vec![0u8; 64],
        rng.bytes(1024),
        base, // NKit image must be refused as DiscError::NKit
    ]
    .into_iter()
    .enumerate()
    {
        let p = dir.join(format!("bad-{i}.iso"));
        std::fs::write(&p, payload).unwrap();
        assert!(Disc::open(&p).is_err());
    }
    let _ = std::fs::remove_dir_all(&dir);

    // Ensure `Read` import stays used by reading a restored disc stream chunk.
    let mut stream = open_restored(valid_nkit()).unwrap().into_disc().unwrap();
    let mut head = [0u8; 32];
    stream.read_exact(&mut head).unwrap();
}
