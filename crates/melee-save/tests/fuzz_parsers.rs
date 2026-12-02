//! Deterministic negative and fuzz-style tests for `melee-save` parsers: raw memory card
//! images, mounted CARD operations, HSD/Melee save loading, `FileImage`, and `.gci` files.

use melee_save::card::{
    BLOCKS, CARD_SIZE, Card, CardError, Clock, Console, DIR_ENTRY, DirEntry, MAX_FILES,
    SECTOR_SIZE, checksum,
};
use melee_save::gci::Gci;
use melee_save::image::{FileImage, icon_info_of};
use melee_save::melee;
use melee_save::state::IconInfo;

const SECTOR: usize = SECTOR_SIZE as usize;

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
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

/// Recomputes checksums on directory sectors (1, 2) and FAT sectors (3, 4) of a raw card image
/// so adversarial mutations reach deep directory/FAT traversal code.
fn fix_card_checksums(img: &mut [u8]) {
    for dir_sec in [1usize, 2] {
        let base = dir_sec * SECTOR;
        let (s, i) = checksum(&img[base..base + SECTOR - 4]);
        img[base + 0x1FFC..base + 0x1FFE].copy_from_slice(&s.to_be_bytes());
        img[base + 0x1FFE..base + 0x2000].copy_from_slice(&i.to_be_bytes());
    }
    for fat_sec in [3usize, 4] {
        let base = fat_sec * SECTOR;
        // Keep free count matching actual zero entries so VerifyFAT accepts it.
        let free = (5u16..BLOCKS)
            .filter(|&b| {
                let at = base + 2 * usize::from(b);
                u16::from_be_bytes([img[at], img[at + 1]]) == 0
            })
            .count() as u16;
        img[base + 6..base + 8].copy_from_slice(&free.to_be_bytes());
        let (s, i) = checksum(&img[base + 4..base + SECTOR]);
        img[base..base + 2].copy_from_slice(&s.to_be_bytes());
        img[base + 2..base + 4].copy_from_slice(&i.to_be_bytes());
    }
}

#[test]
fn fuzz_card_mounted_operations_and_corrupted_fat_chains() {
    let console = Console::ssbm_rs();

    // Short / oversized buffers must be rejected cleanly.
    for len in [0, 1, 64, SECTOR, CARD_SIZE - 1, CARD_SIZE + 1] {
        assert!(Card::from_image(vec![0u8; len]).is_err());
    }

    // Crafted card with cyclic FAT chain + u16::MAX file length + overflowing icon_addr.
    let mut base = Card::blank();
    base.format(&console, 42);
    let mut img = base.into_image();

    // Put a GALE01 file in directory slot 0 on both directory copies.
    let mut ent = DirEntry([0u8; DIR_ENTRY]);
    ent.0[0..4].copy_from_slice(b"GALE");
    ent.0[4..6].copy_from_slice(b"01");
    ent.0[7] = 1; // indexed banner -> adds 96*32 + 512 to icon_addr in update_icon_offsets!
    ent.0[8..15].copy_from_slice(b"Cyclic\0");
    ent.0[0x2C..0x30].copy_from_slice(&0xFFFF_FF00u32.to_be_bytes()); // near-MAX icon_addr!
    ent.0[0x30..0x32].copy_from_slice(&0x5555u16.to_be_bytes()); // all 8 icons indexed
    ent.0[0x34] = 4;
    ent.set_start_block(5);
    ent.0[0x38..0x3A].copy_from_slice(&u16::MAX.to_be_bytes()); // 65535 sectors on a 59-block card!
    for dir_sec in [1usize, 2] {
        let at = dir_sec * SECTOR;
        img[at..at + DIR_ENTRY].copy_from_slice(&ent.0);
    }
    // Create a 2-block FAT cycle: 5 -> 6 -> 5.
    for fat_sec in [3usize, 4] {
        let base_off = fat_sec * SECTOR;
        img[base_off + 10..base_off + 12].copy_from_slice(&6u16.to_be_bytes());
        img[base_off + 12..base_off + 14].copy_from_slice(&5u16.to_be_bytes());
    }
    fix_card_checksums(&mut img);

    let mut card = Card::from_image(img.clone()).unwrap();
    let mut clock = Clock::at(100);
    let (mut m, r) = card.mount(&console, &mut clock);
    assert_eq!(r, 0);
    assert_eq!(m.check(), Err(CardError::Broken));

    // Re-mount clean copy to exercise every method on the cyclic/huge-length entry.
    let mut card = Card::from_image(img).unwrap();
    let (mut m, _) = card.mount(&console, &mut clock);
    let fno = m.open(b"Cyclic").unwrap();
    let _ = m.get_status(fno);
    let mut buf = [0u8; 64];
    let _ = m.read(fno, 0, &mut buf);
    let _ = m.read(fno, 13, &mut buf);
    let _ = m.read(fno, u32::MAX, &mut buf);
    let _ = m.read(fno, u32::MAX - 10, &mut buf);
    // Unaligned / empty / huge-offset writes must fail cleanly.
    assert_eq!(
        m.write(fno, 1, &vec![0u8; SECTOR]),
        Err(CardError::FatalError)
    );
    assert_eq!(m.write(fno, 0, &[]), Err(CardError::FatalError));
    assert_eq!(m.write(fno, 0, &[0u8; 17]), Err(CardError::FatalError));
    assert_eq!(
        m.write(fno, u32::MAX - SECTOR as u32 + 1, &vec![0u8; SECTOR]),
        Err(CardError::Limit)
    );
    // `file_data` on a 65535-sector cyclic entry must reject as Broken without 536 MiB allocation.
    assert_eq!(m.file_data(fno), Err(CardError::Broken));
    // Also verify a smaller cyclic entry (length 4 with 2-block cycle) is rejected as Broken.
    {
        let mut c2 = Card::blank();
        c2.format(&console, 43);
        let mut img2 = c2.into_image();
        let mut e2 = DirEntry([0u8; DIR_ENTRY]);
        e2.0[0..4].copy_from_slice(b"GALE");
        e2.0[4..6].copy_from_slice(b"01");
        e2.0[8..13].copy_from_slice(b"Loop\0");
        e2.0[0x34] = 4;
        e2.set_start_block(5);
        e2.0[0x38..0x3A].copy_from_slice(&4u16.to_be_bytes());
        for dir_sec in [1usize, 2] {
            let at = dir_sec * SECTOR;
            img2[at..at + DIR_ENTRY].copy_from_slice(&e2.0);
        }
        for fat_sec in [3usize, 4] {
            let base_off = fat_sec * SECTOR;
            img2[base_off + 10..base_off + 12].copy_from_slice(&6u16.to_be_bytes());
            img2[base_off + 12..base_off + 14].copy_from_slice(&5u16.to_be_bytes());
        }
        fix_card_checksums(&mut img2);
        let mut c2 = Card::from_image(img2).unwrap();
        let mut clk2 = Clock::at(0);
        let (m2, _) = c2.mount(&console, &mut clk2);
        assert_eq!(m2.file_data(0), Err(CardError::Broken));
    }
    // `delete` on a cyclic chain must terminate with Broken instead of looping forever.
    assert_eq!(m.delete(b"Cyclic"), Err(CardError::Broken));
    drop(m);

    // Out-of-range block pointers (0, 4, 64, 0xFFFE, 0xFFFF) on dir entry.
    for bad_block in [0u16, 4, BLOCKS, 0xFFFE, 0xFFFF] {
        let mut c = Card::blank();
        c.format(&console, 7);
        let mut raw = c.into_image();
        let mut e = DirEntry([0u8; DIR_ENTRY]);
        e.0[0..4].copy_from_slice(b"GALE");
        e.0[4..6].copy_from_slice(b"01");
        e.0[8..12].copy_from_slice(b"Bad\0");
        e.set_start_block(bad_block);
        e.0[0x38..0x3A].copy_from_slice(&1u16.to_be_bytes());
        raw[SECTOR..SECTOR + DIR_ENTRY].copy_from_slice(&e.0);
        raw[2 * SECTOR..2 * SECTOR + DIR_ENTRY].copy_from_slice(&e.0);
        fix_card_checksums(&mut raw);
        let mut c = Card::from_image(raw).unwrap();
        let (mut m, _) = c.mount(&console, &mut clock);
        assert_eq!(m.open(b"Bad"), Err(CardError::Broken));
        assert_eq!(m.fast_open(0), Err(CardError::Broken));
        assert_eq!(m.file_data(0), Err(CardError::Broken));
        let _ = m.check();
    }

    // Random 512 KiB buffers and mutated valid cards.
    let mut rng = Rng::new(0xCA8D_5A7E);
    for case in 0..40 {
        let mut raw = if case < 15 {
            rng.bytes(CARD_SIZE)
        } else {
            let mut c = Card::blank();
            c.format(&console, case as u64);
            let mut r = c.into_image();
            // Mutate system areas (ID, dirs, FATs) and optionally fix dir/FAT checksums.
            let flips = 1 + rng.usize(40);
            for _ in 0..flips {
                let idx = rng.usize(5 * SECTOR);
                r[idx] = rng.next_u64() as u8;
            }
            if case % 2 == 0 {
                fix_card_checksums(&mut r);
            }
            r
        };
        let mut card = Card::from_image(raw.clone()).unwrap();
        let _ = card.formatting_flash_id();
        let _ = card.current_dir();
        let mut clk = Clock::at(case as u32);
        {
            let (mut m, _) = card.mount(&console, &mut clk);
            let _ = m.check();
            let _ = m.free_blocks();
            for i in [0usize, 1, MAX_FILES - 1, MAX_FILES, usize::MAX] {
                let _ = m.entry(i);
            }
            for (fno, _) in m.files() {
                let _ = m.get_status(fno);
                let _ = m.file_data(fno);
                let _ = Gci::from_card(&m, fno);
            }
            let _ = m.open(melee::FILENAME);
            let _ = m.delete(b"NonExistent");
            let mut fake_ent = DirEntry([0x41; DIR_ENTRY]);
            fake_ent.0[0x38..0x3A].copy_from_slice(&1u16.to_be_bytes());
            let _ = m.insert(&fake_ent, &vec![0u8; SECTOR]);
        }
        // Also run full Melee save load verdict on mutated card.
        let mut card2 = Card::from_image(std::mem::take(&mut raw)).unwrap();
        let _ = melee::load(Some(&mut card2), &console, &mut clk);
    }
}

#[test]
fn fuzz_gci_and_file_image_parsers() {
    let mut rng = Rng::new(0x6C10_F022);

    // Path traversal, NULs, control chars, and Windows reserved names in `folder_name`.
    let reserved_and_evil: &[(&[u8], &[u8], &[u8])] = &[
        (b"..", b"../.", b"../../etc/passwd"),
        (b"C:", b"\\win", b"CON"),
        (b"", b"", b"PRN"),
        (b"..", b"..", b"AUX"),
        (b"\0\0", b"\0\0\0\0", b"NUL\0extra"),
        (b"01", b"GALE", b"COM1"),
        (b"01", b"GALE", b"LPT9"),
        (b"..", b"....", b"a:b*c?d\"e<f>g|h\r\n\t"),
        (b"\xFF\xFE", b"\x80\x81\x82\x83", b"   ...   "),
    ];
    for &(company, game, name) in reserved_and_evil {
        let mut ent = DirEntry([0u8; DIR_ENTRY]);
        let cl = company.len().min(2);
        ent.0[4..4 + cl].copy_from_slice(&company[..cl]);
        let gl = game.len().min(4);
        ent.0[0..gl].copy_from_slice(&game[..gl]);
        let nl = name.len().min(32);
        ent.0[8..8 + nl].copy_from_slice(&name[..nl]);
        let gci = Gci {
            entry: ent,
            data: Vec::new(),
        };
        let fname = gci.folder_name();
        assert!(!fname.contains('/'), "{fname}");
        assert!(!fname.contains('\\'), "{fname}");
        assert!(!fname.contains(".."), "{fname}");
        assert!(!fname.contains(':'), "{fname}");
        assert!(!fname.contains('*'), "{fname}");
        assert!(!fname.contains('?'), "{fname}");
        assert!(!fname.contains('"'), "{fname}");
        assert!(!fname.contains('<'), "{fname}");
        assert!(!fname.contains('>'), "{fname}");
        assert!(!fname.contains('|'), "{fname}");
        assert!(!fname.chars().any(char::is_control), "{fname}");
        assert!(fname.ends_with(".gci"), "{fname}");
    }

    // Short, mismatched, and random GCI inputs.
    for len in 0..=80 {
        let blob = rng.bytes(len);
        let _ = Gci::parse(&blob);
    }
    for _ in 0..400 {
        let sectors = rng.usize(4);
        let extra = if rng.next_u64() & 1 == 0 {
            0
        } else {
            rng.usize(32)
        };
        let mut blob = rng.bytes(DIR_ENTRY + sectors * SECTOR + extra);
        if rng.next_u64() & 1 == 0 {
            blob[0x38..0x3A].copy_from_slice(&(sectors as u16).to_be_bytes());
        }
        if let Ok(gci) = Gci::parse(&blob) {
            assert_eq!(gci.to_bytes(), blob);
            let _ = gci.folder_name();
            let icon = icon_info_of(&gci.entry);
            if let Some(fi) = FileImage::parse(&icon, &gci.data) {
                let _ = fi.header_ok(&icon);
                assert_eq!(fi.to_bytes().len(), gci.data.len());
            }
        }
    }

    // FileImage with extreme IconInfo values.
    let extreme_icon = IconInfo {
        banner_format: 2,
        unused: 0xFF,
        icon_format: [2; 8],
        icon_speed: [3; 8],
    };
    assert!(FileImage::parse(&extreme_icon, &[]).is_none());
    assert!(FileImage::parse(&extreme_icon, &vec![0u8; SECTOR]).is_none());
    assert!(FileImage::parse(&extreme_icon, &vec![0u8; SECTOR * 4]).is_some());
}
