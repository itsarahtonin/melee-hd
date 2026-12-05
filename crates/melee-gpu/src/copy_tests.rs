// SPDX-License-Identifier: GPL-3.0-or-later

//! Checks that a copy kept on the GPU, read back and re-encoded (copy::encode_texels), writes
//! the bytes the CPU encoder (encode.rs) writes for the same copy, and that the memory a copy
//! is recorded as covering (copy::footprint) is the memory the encoder writes.
//!
//! The GPU copy's texture is modelled as the texture decoder's reading of the encoder's bytes,
//! which is what copy.wgsl claims to compute; the shader itself is not run here.
//!
//! Partial blocks: when the copied rectangle isn't a whole number of blocks, the encoder still
//! writes its last blocks whole, with the EFB pixels past the rectangle in them (or zero past
//! the EFB's end). The GPU copy keeps only the rectangle, so encode_texels writes zero for those
//! texels. The test requires texels inside the rectangle to match exactly, requires those past
//! it to be zero from encode_texels, and counts (and prints) how many of them differ from what
//! the encoder writes, rather than hiding the difference.

use melee_gx::State;
use melee_gx::texture::decode;

use crate::copy::{self, Copied};
use crate::encode;
use crate::{EFB_HEIGHT, EFB_WIDTH};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: u32) -> u32 {
        (self.next() >> 32) as u32 % n.max(1)
    }

    fn bytes(&mut self, out: &mut [u8]) {
        for chunk in out.chunks_mut(8) {
            let v = self.next().to_le_bytes();
            chunk.copy_from_slice(&v[..chunk.len()]);
        }
    }
}

/// BP 0x52's value for a copy to a texture of `format`, halved or not, with the intensity
/// (YUV) flags or not.
fn copy_value(format: u32, half: u32, yuv: bool) -> u32 {
    let tp = if format < 8 {
        format * 2
    } else {
        (format - 8) * 2 + 1
    };
    tp << 3 | half << 9 | if yuv { 1 << 15 | 1 << 16 } else { 0 } | 0x52 << 24
}

#[allow(clippy::too_many_arguments)]
fn state(
    pixel_format: u32,
    left: u32,
    top: u32,
    wm1: u32,
    hm1: u32,
    addr: u32,
    stride: u32,
) -> State {
    let mut s = State::new();
    s.bp[0x43] = pixel_format;
    s.bp[0x49] = left | top << 10;
    s.bp[0x4A] = wm1 | hm1 << 10;
    s.bp[0x4B] = addr >> 5;
    s.bp[0x4D] = stride >> 5;
    s
}

/// Texel `i` of a block (in the encoder's order) of `format`: its nibble (I4) or halfword
/// (RGB565, RGB5A3).
fn texel_bits(format: u32, block: &[u8], i: usize) -> u32 {
    if format == 0 {
        let b = u32::from(block[i / 2]);
        if i.is_multiple_of(2) { b >> 4 } else { b & 0xF }
    } else {
        u32::from(u16::from_be_bytes([block[2 * i], block[2 * i + 1]]))
    }
}

#[derive(Default, Debug)]
struct Stats {
    cases: u32,
    texels_inside: u64,
    mismatches_inside: u64,
    texels_past: u64,
    past_differing: u64,
    past_nonzero_from_texels: u64,
    whole_rows_equal: u64,
    rows: u64,
    opaque: u64,
    translucent: u64,
}

#[allow(clippy::too_many_arguments)]
fn check_case(
    stats: &mut Stats,
    efb: &[u8],
    format: u32,
    yuv: bool,
    pixel_format: u32,
    half: u32,
    left: u32,
    top: u32,
    wm1: u32,
    hm1: u32,
    addr: u32,
    stride_pad: u32,
) {
    let value = copy_value(format, half, yuv);
    let (lw, lh, block) = if format == 0 { (3, 3, 32) } else { (2, 2, 32) };
    let row_bytes = (((wm1 >> half) >> lw) + 1) * block;
    let stride = row_bytes + stride_pad;
    let st = state(pixel_format, left, top, wm1, hm1, addr, stride);
    let label = format!(
        "format {format} yuv {yuv} pixel format {pixel_format} half {half} at ({left}, {top}) \
         size field {}x{} addr {addr:#x} stride {stride}",
        wm1 + 1,
        hm1 + 1
    );
    let e = encode::encode(&st, value, efb).unwrap_or_else(|| panic!("encoded: {label}"));
    let r = copy::request(&st, value).unwrap_or_else(|| panic!("requested: {label}"));
    let f = r.footprint;
    assert_eq!(f.address, e.address, "{label}");
    assert_eq!(f.stride, e.stride, "{label}");
    assert_eq!(f.rows as usize, e.rows.len(), "{label}");
    assert!(
        e.rows.iter().all(|row| row.len() == f.row_bytes as usize),
        "{label}"
    );
    assert_eq!(
        (r.width, r.height),
        ((wm1 >> half) + 1, (hm1 >> half) + 1),
        "{label}"
    );
    let c = Copied {
        copy: 0,
        id: Some(0),
        format: r.format,
        width: r.width,
        height: r.height,
        footprint: f,
        scaled: None,
    };
    // The texture the GPU copy holds: the decoder's reading of the encoder's bytes, its rows
    // of blocks laid end to end as the decoder expects.
    let src: Vec<u8> = e.rows.concat();
    let texels = decode(&src, c.width, c.height, 1, c.format, &[], 0).remove(0);
    assert_eq!(texels.len(), (c.width * c.height * 4) as usize, "{label}");
    if format == 5 {
        for p in texels.chunks(4) {
            if p[3] == 255 {
                stats.opaque += 1;
            } else {
                stats.translucent += 1;
            }
        }
    }
    let got = copy::encode_texels(&c, &texels);
    assert_eq!(got.len(), e.rows.len(), "{label}");
    let (bw, bh) = (1u32 << lw, 1u32 << lh);
    let texels_per_block = (bw * bh) as usize;
    for (tb, ((at, row), want)) in got.iter().zip(&e.rows).enumerate() {
        let tb = tb as u32;
        assert_eq!(
            *at,
            (e.address + tb * e.stride) & crate::PHYS_MASK,
            "{label} row {tb}"
        );
        assert_eq!(row.len(), want.len(), "{label} row {tb}");
        stats.rows += 1;
        if row == want {
            stats.whole_rows_equal += 1;
        }
        for (sb, (gb, wb)) in row
            .chunks(block as usize)
            .zip(want.chunks(block as usize))
            .enumerate()
        {
            for i in 0..texels_per_block {
                let (s, t) = (sb as u32 * bw + i as u32 % bw, tb * bh + i as u32 / bw);
                let (g, w) = (texel_bits(format, gb, i), texel_bits(format, wb, i));
                if s < c.width && t < c.height {
                    stats.texels_inside += 1;
                    if g != w {
                        stats.mismatches_inside += 1;
                        if stats.mismatches_inside <= 10 {
                            eprintln!(
                                "MISMATCH {label}: texel ({s}, {t}) re-encoded {g:#x}, \
                                 encoder {w:#x}"
                            );
                        }
                    }
                } else {
                    stats.texels_past += 1;
                    if g != 0 {
                        stats.past_nonzero_from_texels += 1;
                    }
                    if g != w {
                        stats.past_differing += 1;
                    }
                }
            }
        }
    }
    stats.cases += 1;
}

fn random_efb(rng: &mut Rng) -> Vec<u8> {
    let mut efb = vec![0u8; (EFB_WIDTH * EFB_HEIGHT * 4) as usize];
    rng.bytes(&mut efb);
    efb
}

#[test]
fn encode_texels_rewrites_the_encoders_bytes() {
    let mut rng = Rng(0x5EED_1234_ABCD_0001);
    // EFB rectangles (width, height) as the copy's size field gives them (less one). At half
    // scale each is also tried doubled, so the texture comes out at the size named.
    let sizes: &[(u32, u32)] = &[
        (52, 74),
        (70, 100),
        (256, 256),
        (1, 1),
        (5, 3),
        (8, 8),
        (4, 4),
        (9, 7),
        (33, 17),
        (640, 528),
        (639, 527),
    ];
    let formats: &[(u32, bool)] = &[(0, false), (0, true), (4, false), (5, false)];
    let mut by_format: Vec<((u32, bool), Stats)> = Vec::new();
    for &(format, yuv) in formats {
        let mut stats = Stats::default();
        for pixel_format in 0..2 {
            for half in 0..2 {
                for &(w, h) in sizes {
                    let mut fields = vec![(w - 1, h - 1)];
                    if half == 1 && 2 * w <= EFB_WIDTH && 2 * h <= EFB_HEIGHT {
                        fields.push((2 * w - 1, 2 * h - 1));
                    }
                    for (wm1, hm1) in fields {
                        for trial in 0..3 {
                            let efb = random_efb(&mut rng);
                            let (ew, eh) = (wm1 + 1, hm1 + 1);
                            // Anywhere it fits, and once against the EFB's bottom right.
                            let (left, top) = if trial == 2 {
                                (EFB_WIDTH - ew, EFB_HEIGHT - eh)
                            } else {
                                (
                                    rng.below(EFB_WIDTH - ew + 1),
                                    rng.below(EFB_HEIGHT - eh + 1),
                                )
                            };
                            let addr = (0x0040_0000 + rng.below(0x0100_0000)) & !31;
                            let stride_pad = if trial == 1 { 32 * rng.below(4) } else { 0 };
                            check_case(
                                &mut stats,
                                &efb,
                                format,
                                yuv,
                                pixel_format,
                                half,
                                left,
                                top,
                                wm1,
                                hm1,
                                addr,
                                stride_pad,
                            );
                        }
                    }
                }
            }
        }
        // Fully random rectangles, sizes anywhere up to the EFB's.
        for _ in 0..200 {
            let efb = random_efb(&mut rng);
            let (pixel_format, half) = (rng.below(2), rng.below(2));
            let (wm1, hm1) = (rng.below(EFB_WIDTH), rng.below(EFB_HEIGHT));
            let left = rng.below(EFB_WIDTH - wm1);
            let top = rng.below(EFB_HEIGHT - hm1);
            let addr = rng.below(0x0200_0000) & !31;
            check_case(
                &mut stats,
                &efb,
                format,
                yuv,
                pixel_format,
                half,
                left,
                top,
                wm1,
                hm1,
                addr,
                32 * rng.below(3),
            );
        }
        eprintln!("format {format} yuv {yuv}: {stats:?}");
        by_format.push(((format, yuv), stats));
    }
    for ((format, yuv), s) in &by_format {
        assert_eq!(
            s.mismatches_inside, 0,
            "format {format} yuv {yuv}: texels inside differ"
        );
        assert_eq!(
            s.past_nonzero_from_texels, 0,
            "format {format} yuv {yuv}: encode_texels wrote past the rectangle"
        );
        if *format == 5 {
            assert!(
                s.opaque > 0 && s.translucent > 0,
                "both RGB5A3 forms exercised"
            );
        }
    }
}

/// Copies that are whole blocks match the encoder byte for byte, rows and all.
#[test]
fn whole_block_copies_match_byte_for_byte() {
    let mut rng = Rng(0x0BAD_CAFE_F00D_0002);
    for &(format, yuv) in &[(0u32, false), (0, true), (4, false), (5, false)] {
        let (bw, bh) = if format == 0 { (8, 8) } else { (4, 4) };
        for pixel_format in 0..2 {
            for half in 0..2 {
                for &(w, h) in &[(64u32, 64u32), (8, 8), (4, 4), (72, 104), (256, 256)] {
                    if w % bw != 0 || h % bh != 0 {
                        continue;
                    }
                    let (wm1, hm1) = ((w << half) - 1, (h << half) - 1);
                    if wm1 >= EFB_WIDTH || hm1 >= EFB_HEIGHT {
                        continue;
                    }
                    let efb = random_efb(&mut rng);
                    let mut stats = Stats::default();
                    check_case(
                        &mut stats,
                        &efb,
                        format,
                        yuv,
                        pixel_format,
                        half,
                        rng.below(EFB_WIDTH - wm1),
                        rng.below(EFB_HEIGHT - hm1),
                        wm1,
                        hm1,
                        0x0080_0000,
                        0,
                    );
                    assert_eq!(stats.texels_past, 0);
                    assert_eq!(
                        stats.whole_rows_equal, stats.rows,
                        "format {format} {w}x{h}"
                    );
                }
            }
        }
    }
}

/// copy::footprint describes the memory encode::encode writes, for every copy format and pixel
/// format, and is None exactly where the encoder writes nothing.
#[test]
fn footprint_is_what_the_encoder_writes() {
    let mut rng = Rng(0xF007_9417_0000_0003);
    let efb = random_efb(&mut rng);
    let (mut some, mut none) = (0u32, 0u32);
    for tp in 0..16 {
        for half in 0..2 {
            for yuv in [false, true] {
                for pixel_format in 0..8 {
                    for _ in 0..40 {
                        let (wm1, hm1) = (rng.below(1024), rng.below(1024));
                        let st = state(
                            pixel_format,
                            rng.below(EFB_WIDTH),
                            rng.below(EFB_HEIGHT),
                            wm1,
                            hm1,
                            rng.below(1 << 24) << 5,
                            rng.below(1024) << 5,
                        );
                        let value =
                            tp << 3 | half << 9 | if yuv { 3 << 15 } else { 0 } | 0x52 << 24;
                        let f = copy::footprint(&st, value);
                        let e = encode::encode(&st, value, &efb);
                        match (f, e) {
                            (None, None) => none += 1,
                            (Some(f), Some(e)) => {
                                some += 1;
                                let label = format!("tp {tp} half {half} pf {pixel_format}");
                                assert_eq!(f.address, e.address, "{label}");
                                assert_eq!(f.stride, e.stride, "{label}");
                                assert_eq!(f.rows as usize, e.rows.len(), "{label}");
                                for row in &e.rows {
                                    assert_eq!(row.len(), f.row_bytes as usize, "{label}");
                                }
                                let (start, end) = f.span();
                                assert_eq!(start, e.address);
                                assert_eq!(
                                    end,
                                    e.address
                                        + (e.rows.len() as u32 - 1) * e.stride
                                        + e.rows[0].len() as u32
                                );
                            }
                            (f, e) => panic!(
                                "tp {tp} pf {pixel_format}: footprint {f:?}, encoded {}",
                                e.is_some()
                            ),
                        }
                    }
                }
            }
        }
    }
    eprintln!("footprint: {some} copies compared, {none} neither encodes");
    assert!(some > 0 && none > 0);
}

struct Ram(std::cell::RefCell<Vec<u8>>);

impl melee_gx::Memory for Ram {
    fn read(&self, phys: u32, out: &mut [u8]) {
        let at = phys as usize;
        out.copy_from_slice(&self.0.borrow()[at..at + out.len()]);
    }
}

/// When the game reuses the memory under an old copy and a newer copy goes inside it, only the
/// old copy is gone (Classic's versus splash, Team Mario's second portrait; ssbm-rs a90755e).
#[test]
fn a_newer_copy_outlives_an_older_one_written_over() {
    let ram = Ram(std::cell::RefCell::new(vec![0; 0x3000]));
    let mut footprints = copy::Footprints::default();
    let old = copy::Footprint {
        address: 0x1000,
        stride: 0x100,
        row_bytes: 0x100,
        rows: 16,
    };
    footprints.record(old, 0, &ram);
    // The game takes the old copy's memory back, then copies into part of it.
    ram.0.borrow_mut()[0x1C10] = 1;
    let new = copy::Footprint {
        address: 0x1C00,
        stride: 0x100,
        row_bytes: 0x80,
        rows: 2,
    };
    footprints.record(new, 1, &ram);
    let gone = footprints.take_overwritten(&ram);
    assert_eq!(gone.len(), 1);
    assert_eq!(gone[0].span(), (0x1000, 0x2000));
    assert_eq!(gone[0].copy, 0);
    assert!(gone[0].takes(0x1000, 0x2000, 0));
    assert!(!gone[0].takes(0x1C00, 0x1D80, 1));
    // The newer copy goes when the game writes over it in turn.
    footprints.new_frame();
    assert_eq!(footprints.take_if_overwritten(0x1C00, &ram), None);
    footprints.new_frame();
    ram.0.borrow_mut()[0x1D00] = 2;
    let gone2 = footprints
        .take_if_overwritten(0x1C00, &ram)
        .expect("second copy overwritten");
    assert_eq!(gone2.span(), (0x1C00, 0x1D80));
    assert_eq!(gone2.copy, 1);
    // Memory that holds other bytes takes every copy in it, however late.
    assert!(copy::Gone::all(0x1000, 0x2000).takes(0x1C00, 0x1D80, u64::MAX - 1));
}

/// A depth copy to Z24X8 lays depth out as RGBA8: alpha 255 and z's high byte, then its middle
/// and low bytes (Dolphin's software encoder); the footprint covers it (ssbm-rs b95cae5).
#[test]
fn a_depth_copy_writes_z24x8() {
    let mut efb = vec![0u8; (EFB_WIDTH * EFB_HEIGHT * 4) as usize];
    for (i, p) in efb.chunks_mut(4).enumerate() {
        let z = (i as u32 * 0x1_0101) & 0xFF_FFFF;
        p.copy_from_slice(&[(z >> 16) as u8, (z >> 8) as u8, z as u8, 255]);
    }
    // Z24, 8x4 texels at (4, 2): two RGBA8 blocks wide, one high.
    let st = state(3, 4, 2, 7, 3, 0x1000, 128);
    let value = copy_value(6, 0, false);
    let e = encode::encode(&st, value, &efb).expect("a Z24X8 copy encodes");
    let f = copy::footprint(&st, value).expect("and has a footprint");
    assert_eq!((f.address, f.rows, f.row_bytes), (0x1000, 1, 128));
    assert!(
        copy::request(&st, value).is_none(),
        "and isn't kept on the GPU"
    );
    assert_eq!(e.rows.len(), 1);
    let block = &e.rows[0][..64];
    for i in 0..16u32 {
        let (s, t) = (4 + i % 4, 2 + i / 4);
        let z = ((t * EFB_WIDTH + s) * 0x1_0101) & 0xFF_FFFF;
        let i = i as usize;
        let (high, low) = ([255, (z >> 16) as u8], [(z >> 8) as u8, z as u8]);
        assert_eq!(block[2 * i..2 * i + 2], high, "texel {i}");
        assert_eq!(block[32 + 2 * i..34 + 2 * i], low, "texel {i}");
    }
    // Other depth copies still encode nothing.
    assert!(encode::encode(&st, copy_value(6, 1, false), &efb).is_none());
    assert!(encode::encode(&st, copy_value(1, 0, false), &efb).is_none());
    assert!(copy::footprint(&st, copy_value(5, 0, false)).is_none());
}

/// Contiguous footprints read memory in a single call, and `take_overwritten` skips entries
/// already verified unchanged by `take_if_overwritten` in the same frame while still checking
/// unchecked ones.
#[test]
fn footprints_contiguous_read_and_skip_already_checked_in_same_frame() {
    use std::cell::{Cell, RefCell};
    struct CountingRam {
        bytes: RefCell<Vec<u8>>,
        reads: Cell<usize>,
    }
    impl melee_gx::Memory for CountingRam {
        fn read(&self, phys: u32, out: &mut [u8]) {
            self.reads.set(self.reads.get() + 1);
            let at = phys as usize;
            out.copy_from_slice(&self.bytes.borrow()[at..at + out.len()]);
        }
    }
    let ram = CountingRam {
        bytes: RefCell::new(vec![0x11; 0x8000]),
        reads: Cell::new(0),
    };
    let mut fp = copy::Footprints::default();
    let f1 = copy::Footprint {
        address: 0x1000,
        stride: 128,
        row_bytes: 128,
        rows: 16,
    };
    let f2 = copy::Footprint {
        address: 0x3000,
        stride: 128,
        row_bytes: 128,
        rows: 8,
    };
    fp.record(f1, 0, &ram);
    assert_eq!(ram.reads.get(), 1, "contiguous footprint should do 1 read");
    fp.record(f2, 1, &ram);
    assert_eq!(
        ram.reads.get(),
        2,
        "second contiguous footprint should do 1 read"
    );

    // Check f1 mid-frame: 1 read, marks f1 checked.
    assert_eq!(fp.take_if_overwritten(0x1000, &ram), None);
    assert_eq!(ram.reads.get(), 3);
    // Repeated mid-frame check of f1: 0 reads.
    assert_eq!(fp.take_if_overwritten(0x1000, &ram), None);
    assert_eq!(ram.reads.get(), 3);

    // Mutate f2 (unchecked) before frame end; `take_overwritten` must skip f1 (0 reads) and
    // hash f2 (1 read), catching f2's overwrite.
    ram.bytes.borrow_mut()[0x3080] = 0x99;
    let gone = fp.take_overwritten(&ram);
    assert_eq!(
        ram.reads.get(),
        4,
        "take_overwritten must skip already-checked f1"
    );
    assert_eq!(gone.len(), 1);
    assert!(gone[0].takes(0x3000, 0x3400, 1));

    // After new_frame, f1 is checked again and detects writes.
    fp.new_frame();
    ram.bytes.borrow_mut()[0x1040] = 0x77;
    let gone2 = fp.take_overwritten(&ram);
    assert_eq!(gone2.len(), 1);
    assert!(gone2[0].takes(0x1000, 0x1400, 0));
}

/// When `Memory::write_generation` reports `Some(gen)`, `Footprints` skips hashing entries already
/// verified at `gen` across frames, and re-hashes immediately once `gen` advances.
#[test]
fn footprints_skip_hashing_when_write_generation_is_unchanged() {
    use std::cell::{Cell, RefCell};
    struct GenRam {
        bytes: RefCell<Vec<u8>>,
        write_gen: Cell<u64>,
        reads: Cell<usize>,
    }
    impl melee_gx::Memory for GenRam {
        fn read(&self, phys: u32, out: &mut [u8]) {
            self.reads.set(self.reads.get() + 1);
            let at = phys as usize;
            out.copy_from_slice(&self.bytes.borrow()[at..at + out.len()]);
        }
        fn write_generation(&self) -> Option<u64> {
            Some(self.write_gen.get())
        }
    }
    let ram = GenRam {
        bytes: RefCell::new(vec![0x22; 0x6000]),
        write_gen: Cell::new(10),
        reads: Cell::new(0),
    };
    let mut fp = copy::Footprints::default();
    let f = copy::Footprint {
        address: 0x1000,
        stride: 128,
        row_bytes: 128,
        rows: 8,
    };
    fp.record(f, 0, &ram);
    assert_eq!(ram.reads.get(), 1);

    // Next frame with unchanged write_generation: both check paths do zero reads.
    fp.new_frame();
    assert_eq!(fp.take_if_overwritten(0x1000, &ram), None);
    assert!(fp.take_overwritten(&ram).is_empty());
    assert_eq!(
        ram.reads.get(),
        1,
        "unchanged write_generation must skip re-hashing"
    );

    // Unrelated write bumps generation without touching f: hashes once, records new gen, then skips.
    fp.new_frame();
    ram.write_gen.set(11);
    assert!(fp.take_overwritten(&ram).is_empty());
    assert_eq!(ram.reads.get(), 2);
    fp.new_frame();
    assert!(fp.take_overwritten(&ram).is_empty());
    assert_eq!(ram.reads.get(), 2);

    // Write touching f bumps generation: overwrite is detected on the very next check.
    fp.new_frame();
    ram.bytes.borrow_mut()[0x1080] = 0xAA;
    ram.write_gen.set(12);
    let gone = fp.take_overwritten(&ram);
    assert_eq!(ram.reads.get(), 3);
    assert_eq!(gone.len(), 1);
    assert!(gone[0].takes(0x1000, 0x1400, 0));
}

/// A `copy::Gone` range that overlaps the middle or tail of an earlier GPU copy (without
/// containing its start address) still invalidates that GPU copy and any `on_cpu` span entry.
#[test]
fn mid_copy_span_overlap_invalidates_gpu_copy_and_on_cpu() {
    // Pure `Gone::takes` span overlap check: copy spans 0x1000..0x2000, gone is 0x1800..0x2400.
    let gone = copy::Gone {
        region: copy::GoneRegion::Span(0x1800, 0x2400),
        copy: 5,
    };
    assert!(
        gone.takes(0x1000, 0x2000, 4),
        "mid-copy overlap must invalidate earlier copy"
    );
    assert!(
        !gone.takes(0x1000, 0x2000, 6),
        "newer copy number must survive"
    );
    assert!(
        !gone.takes(0x0800, 0x1800, 4),
        "adjacent non-overlapping span must survive"
    );
    assert!(
        !gone.takes(0x2400, 0x3000, 4),
        "disjoint later span must survive"
    );

    // End-to-end Renderer::forget check on both gpu_copies and on_cpu.
    let Some(mut r) = crate::testing::renderer() else {
        return;
    };
    let addr = 0x0002_0000;
    let fp = copy::Footprint {
        address: addr,
        stride: 0x100,
        row_bytes: 0x100,
        rows: 8, // spans 0x20000..0x20800
    };
    r.gpu_copies.insert(
        addr,
        copy::Copied {
            id: None,
            copy: 2,
            format: 4,
            width: 32,
            height: 32,
            footprint: fp,
            scaled: None,
        },
    );
    let cpu_addr = 0x0003_0000;
    let cpu_fp = copy::Footprint {
        address: cpu_addr,
        stride: 0x800,
        row_bytes: 0x800,
        rows: 1,
    };
    r.on_cpu.insert(cpu_addr, (cpu_fp, 1));
    // Also verify a newer overlapping `on_cpu` marker survives an older wraparound `Gone`.
    r.on_cpu.insert(
        0x0000_0000,
        (
            copy::Footprint {
                address: 0x0000_0000,
                stride: 0x20,
                row_bytes: 0x20,
                rows: 1,
            },
            2,
        ),
    );
    r.forget(copy::Gone {
        region: copy::GoneRegion::Span(0x03FF_FFE0, 0x0400_0020),
        copy: 1,
    });
    assert!(
        r.on_cpu.contains_key(&0x0000_0000),
        "newer overlapping on_cpu entry must survive older copy's Gone"
    );

    // Mid-span invalidation at +0x400..+0x600 does not contain the start address of either entry.
    r.forget(copy::Gone {
        region: copy::GoneRegion::Span(addr + 0x400, addr + 0x600),
        copy: 2,
    });
    assert!(
        !r.gpu_copies.contains_key(&addr),
        "mid-copy span overlap must evict gpu_copies entry"
    );

    r.forget(copy::Gone::all(cpu_addr + 0x400, cpu_addr + 0x600));
    assert!(
        !r.on_cpu.contains_key(&cpu_addr),
        "mid-copy span overlap must evict on_cpu entry"
    );
}

/// A multi-row EFB copy with a padded stride (`stride > row_bytes`) is not tightly packed and
/// must materialize to CPU rows rather than being sampled directly via the packed GPU shortcut.
#[test]
fn padded_stride_gpu_copy_materializes_on_sample() {
    use melee_gx::{
        Memory, Sink,
        texture::{SETIMAGE0, SETIMAGE3, reg},
    };
    struct ZeroMem;
    impl Memory for ZeroMem {
        fn read(&self, _phys: u32, out: &mut [u8]) {
            out.fill(0);
        }
    }
    let Some(mut r) = crate::testing::renderer() else {
        return;
    };
    let addr = 0x0004_0000;
    // 16x16 RGB565: 4 blocks/row * 32 bytes = 128 bytes/row, 4 block rows. Use padded stride 256.
    let mut s = State::new();
    s.bp[0x43] = 0; // RGB8_Z24
    s.bp[0x4A] = 15 | (15 << 10);
    s.bp[0x4B] = addr >> 5;
    s.bp[0x4D] = 256 >> 5;
    let copy_val = (4 * 2) << 3 | 0x52 << 24;
    let req = copy::request(&s, copy_val).expect("RGB565 copy request");
    assert!(!req.footprint.is_packed(), "stride 256 != row_bytes 128");
    r.copy(&s, copy_val, &ZeroMem);
    assert!(r.gpu_copies.contains_key(&addr));

    // Sampling at matching format/size must NOT take the direct packed GPU shortcut.
    let mut sample = State::new();
    sample.bp[reg(SETIMAGE0, 0)] = 15 | (15 << 10) | (4 << 20);
    sample.bp[reg(SETIMAGE3, 0)] = addr >> 5;
    let _ = r.texture_resolved(&sample, 0, &ZeroMem);
    assert!(
        !r.gpu_copies.contains_key(&addr),
        "padded-stride copy should have materialized off gpu_copies"
    );
    assert!(r.on_cpu.contains_key(&addr));
}

/// Overwriting a padded-stride copy only invalidates its written rows, leaving unrelated older
/// copies that sit inside its unwritten stride gap intact across `Gone`, `gpu_copies`, `on_cpu`,
/// and `copies`.
#[test]
fn padded_gone_preserves_older_copy_in_stride_gap() {
    let padded = copy::Footprint {
        address: 0x1000,
        stride: 0x100,
        row_bytes: 0x20,
        rows: 2, // writes 0x1000..0x1020 and 0x1100..0x1120; gap is 0x1020..0x1100
    };
    let in_gap = copy::Footprint {
        address: 0x1080,
        stride: 0x20,
        row_bytes: 0x20,
        rows: 1,
    };
    let gone = copy::Gone::of(&padded, 5);
    assert!(!gone.takes_footprint(&in_gap, 1));
    assert!(!gone.takes(0x1080, 0x10A0, 1));
    assert!(gone.takes(0x1100, 0x1120, 1));

    let Some(mut r) = crate::testing::renderer() else {
        return;
    };
    r.gpu_copies.insert(
        in_gap.address,
        copy::Copied {
            id: None,
            copy: 1,
            format: 4,
            width: 4,
            height: 4,
            footprint: in_gap,
            scaled: None,
        },
    );
    r.on_cpu.insert(
        0x1040,
        (
            copy::Footprint {
                address: 0x1040,
                stride: 0x20,
                row_bytes: 0x20,
                rows: 1,
            },
            1,
        ),
    );
    r.forget(gone);
    assert!(
        r.gpu_copies.contains_key(&in_gap.address),
        "older GPU copy sitting entirely in padded stride gap must survive"
    );
    assert!(
        r.on_cpu.contains_key(&0x1040),
        "older on_cpu marker sitting entirely in padded stride gap must survive"
    );
}

/// Sampling a texture from inside an overwritten EFB copy (at a non-base address like `A + 32`)
/// must invalidate the overwritten copy before materializing or reading its stale GPU pixels.
#[test]
fn non_base_sample_invalidates_overwritten_efb_copy() {
    use melee_gx::{
        Memory, Sink,
        texture::{SETIMAGE0, SETIMAGE3, reg},
    };
    struct Ram(std::cell::RefCell<Vec<u8>>);
    impl Memory for Ram {
        fn read(&self, phys: u32, out: &mut [u8]) {
            let b = self.0.borrow();
            let at = (phys & crate::PHYS_MASK) as usize;
            out.copy_from_slice(&b[at..at + out.len()]);
        }
    }
    let Some(mut r) = crate::testing::renderer() else {
        return;
    };
    let ram = Ram(std::cell::RefCell::new(vec![0u8; 0x10_0000]));
    let base = 0x0004_0000;
    // 16x16 RGB565 copy at `base`: spans `base..base + 512`.
    let mut s = State::new();
    s.bp[0x43] = 0; // RGB8_Z24
    s.bp[0x4A] = 15 | (15 << 10);
    s.bp[0x4B] = base >> 5;
    s.bp[0x4D] = (4 * 32) >> 5;
    let copy_val = (4 * 2) << 3 | 0x52 << 24;
    r.copy(&s, copy_val, &ram);
    assert!(r.gpu_copies.contains_key(&base));

    // Host writes into `base + 32` without touching `base` itself, then the next draw samples at
    // `base + 32` before frame end.
    ram.0.borrow_mut()[(base + 32) as usize] = 0xAB;
    let mut sample = State::new();
    sample.bp[reg(SETIMAGE0, 0)] = 3 | (3 << 10) | (4 << 20); // 4x4 RGB565 = 32 bytes
    sample.bp[reg(SETIMAGE3, 0)] = (base + 32) >> 5;
    let _ = r.texture_resolved(&sample, 0, &ram);
    assert!(
        !r.gpu_copies.contains_key(&base),
        "overwritten EFB copy must be forgotten on non-base sample"
    );
    assert!(
        !r.on_cpu.contains_key(&base),
        "overwritten EFB copy must be forgotten rather than materialized as stale pixels"
    );
}

/// For generation-tracked memory (`write_generation().is_some()`), a same-frame host write that
/// advances the generation must invalidate an already-verified footprint on the very next sample
/// instead of being bypassed by a frame-scoped `checked` set.
#[test]
fn same_frame_write_generation_change_invalidates_verified_footprint() {
    use std::cell::{Cell, RefCell};
    struct GenRam {
        bytes: RefCell<Vec<u8>>,
        gen_counter: Cell<u64>,
    }
    impl melee_gx::Memory for GenRam {
        fn read(&self, phys: u32, out: &mut [u8]) {
            let at = phys as usize;
            out.copy_from_slice(&self.bytes.borrow()[at..at + out.len()]);
        }
        fn write_generation(&self) -> Option<u64> {
            Some(self.gen_counter.get())
        }
    }
    let ram = GenRam {
        bytes: RefCell::new(vec![0x22; 0x4000]),
        gen_counter: Cell::new(1),
    };
    let mut fp = copy::Footprints::default();
    let f = copy::Footprint {
        address: 0x1000,
        stride: 128,
        row_bytes: 128,
        rows: 4,
    };
    fp.record(f, 0, &ram);
    // Mid-frame check at generation 1: unchanged.
    assert!(
        fp.take_overwritten_in_range(0x1000, 0x1200, &ram)
            .is_empty()
    );
    // Same-frame host write bumps generation to 2; must be caught before new_frame().
    ram.bytes.borrow_mut()[0x1080] = 0x77;
    ram.gen_counter.set(2);
    let gone = fp.take_overwritten_in_range(0x1000, 0x1200, &ram);
    assert_eq!(gone.len(), 1);
    assert!(fp.is_empty());
}

/// Expiring an unmaterialized GPU copy in `Renderer::evict` also retires its footprint entry so
/// dead historical destinations do not accumulate.
#[test]
fn evicting_expired_gpu_copy_retires_its_footprint() {
    use melee_gx::{Memory, Sink};
    struct ZeroMem;
    impl Memory for ZeroMem {
        fn read(&self, _phys: u32, out: &mut [u8]) {
            out.fill(0);
        }
    }
    let Some(mut r) = crate::testing::renderer() else {
        return;
    };
    let addr = 0x0004_0000;
    let mut s = State::new();
    s.bp[0x43] = 0;
    s.bp[0x4A] = 15 | (15 << 10);
    s.bp[0x4B] = addr >> 5;
    s.bp[0x4D] = (4 * 32) >> 5;
    let copy_val = (4 * 2) << 3 | 0x52 << 24;
    r.copy(&s, copy_val, &ZeroMem);
    assert!(r.gpu_copies.contains_key(&addr));
    assert!(!r.footprints.is_empty());

    // Advance past COPY_KEPT_FOR and evict: both the GPU copy and its footprint must retire.
    r.frame += crate::textures::COPY_KEPT_FOR + 1;
    r.evict();
    assert!(!r.gpu_copies.contains_key(&addr));
    assert!(
        r.footprints.is_empty(),
        "expired GPU copy footprint should be retired on eviction"
    );
}
