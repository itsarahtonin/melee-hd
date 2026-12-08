//! Deterministic negative and fuzz-style tests for `melee-slippi`: `.slp` replay parsing,
//! `.slpz` compression/decompression, UBJSON metadata parsing, and playback `Device`.

use std::path::Path;

use melee_sim::game::playback::{Frame as PlaybackFrame, Source};
use melee_slippi::metadata;
use melee_slippi::playback::{self, Device};
use melee_slippi::replay::{self, Frame, PlayerFrame, PostFrame, Replay, event};
use melee_slippi::slpz;
use melee_slippi::stats::MatchStats;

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

fn minimal_valid_slp() -> Vec<u8> {
    let gs_len: u16 = (4 + replay::GAME_INFO_HEADER_WORDS * 4) as u16;
    let mut raw = vec![
        event::PAYLOAD_SIZES,
        10,
        event::GAME_START,
        (gs_len >> 8) as u8,
        (gs_len & 0xFF) as u8,
        event::PRE_FRAME,
        0,
        48,
        event::GAME_END,
        0,
        2,
    ];
    raw.push(event::GAME_START);
    let mut gs = vec![0u8; usize::from(gs_len)];
    gs[0] = 3;
    gs[1] = 16;
    raw.extend_from_slice(&gs);
    raw.push(event::PRE_FRAME);
    raw.extend_from_slice(&[0u8; 48]);
    raw.extend_from_slice(&[event::GAME_END, 2, 0]);
    let mut slp = Vec::new();
    slp.extend_from_slice(b"{U\x03raw[$U#l");
    slp.extend_from_slice(&(raw.len() as u32).to_be_bytes());
    slp.extend_from_slice(&raw);
    slp.extend_from_slice(b"U\x08metadata{U\x08playedOnSU\x08melee-hd}}");
    slp
}

#[test]
fn fuzz_replay_parse_and_events() {
    let min = minimal_valid_slp();
    let parsed_min = Replay::parse(&min).expect("minimal valid slp");
    let _ = MatchStats::from_replay(&parsed_min);

    // Load a real benchmark replay prefix to mutate realistic streams.
    let bench_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/bench/fox-fox-fd.slp");
    let bench_prefix = {
        let full = std::fs::read(&bench_path).expect("benchmark replay present");
        let take = full.len().min(8192);
        full[..take].to_vec()
    };

    // Every truncation prefix of minimal replay.
    for cut in 0..min.len() {
        if let Ok(r) = Replay::parse(&min[..cut]) {
            let _ = MatchStats::from_replay(&r);
        }
        let _ = replay::raw_events(&min[..cut]);
        let _ = replay::parse_events(&min[..cut]);
    }

    // Malformed PAYLOAD_SIZES and SPLIT_MESSAGE edge cases.
    let crafted_raws: &[&[u8]] = &[
        &[],
        &[event::PAYLOAD_SIZES],
        &[event::PAYLOAD_SIZES, 0],
        &[event::PAYLOAD_SIZES, 1],
        &[event::PAYLOAD_SIZES, 2, 0x36],
        &[event::PAYLOAD_SIZES, 255],
        // Overwrite PAYLOAD_SIZES size to 0 and repeat 0x35 (must not infinite-loop).
        &[
            event::PAYLOAD_SIZES,
            4,
            event::PAYLOAD_SIZES,
            0,
            0,
            event::PAYLOAD_SIZES,
        ],
        // Claim 65535-byte payload for GAME_START.
        &[
            event::PAYLOAD_SIZES,
            4,
            event::GAME_START,
            0xFF,
            0xFF,
            event::GAME_START,
            1,
            2,
        ],
        // SPLIT_MESSAGE with exact 516 bytes, block = 512, last = 0 (unclosed).
        &[
            event::PAYLOAD_SIZES,
            4,
            event::SPLIT_MESSAGE,
            2,
            4,
            event::SPLIT_MESSAGE,
        ],
    ];
    for raw in crafted_raws {
        let _ = replay::parse_events(raw);
    }

    // Mutated benchmark prefix and random blobs.
    let mut rng = Rng::new(0x511B_0001);
    for _ in 0..400 {
        let mut buf = bench_prefix.clone();
        let flips = 1 + rng.usize(16);
        for _ in 0..flips {
            let idx = rng.usize(buf.len());
            buf[idx] ^= 1 << rng.usize(8);
        }
        if rng.next_u64() & 3 == 0 {
            let cut = rng.usize(buf.len());
            buf.truncate(cut);
        }
        if let Ok(r) = Replay::parse(&buf) {
            let _ = MatchStats::from_replay(&r);
        }
    }
    for _ in 0..600 {
        let len = rng.usize(1024);
        let blob = rng.bytes(len);
        if let Ok(r) = Replay::parse(&blob) {
            let _ = MatchStats::from_replay(&r);
        }
        let _ = replay::parse_events(&blob);
    }
}

#[test]
fn fuzz_slpz_compress_and_decompress() {
    let min = minimal_valid_slp();
    let valid_z = slpz::compress(&min).expect("minimal slp compresses");
    assert_eq!(slpz::decompress(&valid_z).unwrap(), min);

    // Crafted slpz headers: extreme events_size, bad version, out-of-order offsets, truncated.
    for events_size in [
        0u32,
        1,
        4,
        256 * 1024 * 1024,
        256 * 1024 * 1024 + 1,
        u32::MAX,
    ] {
        let mut h = valid_z.clone();
        h[20..24].copy_from_slice(&events_size.to_be_bytes());
        let _ = slpz::decompress(&h);
    }
    for version in [1u32, 2, u32::MAX] {
        let mut h = valid_z.clone();
        h[0..4].copy_from_slice(&version.to_be_bytes());
        assert_eq!(slpz::decompress(&h), Err(slpz::Error::InvalidSlpz));
    }

    // Valid zstd stream decoding to hostile reordered event headers.
    let valid_sec = slpz::sections(&valid_z).unwrap();
    let header_prefix = valid_z[..valid_sec.events].to_vec();
    for hostile_reordered in [
        vec![],
        vec![0, 0, 0],
        vec![0xFF, 0xFF, 0xFF, 0xFF],       // total = u32::MAX
        vec![0, 0, 0, 10, 0x39, 0x39],      // total > remaining bytes
        vec![0, 0, 0, 2, 0x39, 0x39, 0xAA], // column length mismatch
        vec![0, 0, 0, 2, 0xFF, 0xFF],       // unknown command with size 0
    ] {
        let comp = zstd::bulk::compress(&hostile_reordered, slpz::LEVEL).unwrap();
        let mut crafted = header_prefix.clone();
        crafted[20..24].copy_from_slice(&(hostile_reordered.len() as u32).to_be_bytes());
        crafted.extend_from_slice(&comp);
        let _ = slpz::decompress(&crafted);
    }

    // Tiny, empty, incompressible, and random inputs to compress and decompress.
    for len in 0..=64 {
        let _ = slpz::compress(&vec![0u8; len]);
        let _ = slpz::decompress(&vec![0u8; len]);
    }
    let mut rng = Rng::new(0x51B2_F022);
    for _ in 0..500 {
        let mut m = valid_z.clone();
        let flips = 1 + rng.usize(8);
        for _ in 0..flips {
            let idx = rng.usize(m.len());
            m[idx] ^= 1 << rng.usize(8);
        }
        if rng.next_u64() & 3 == 0 {
            let cut = rng.usize(m.len());
            m.truncate(cut);
        }
        let _ = slpz::decompress(&m);
        let _ = slpz::slp(&m);
    }
    for _ in 0..500 {
        let len = rng.usize(512);
        let blob = rng.bytes(len);
        let _ = slpz::compress(&blob);
        let _ = slpz::decompress(&blob);
        let _ = slpz::sections(&blob);
        let _ = slpz::is_slpz(&blob);
    }
}

#[test]
fn fuzz_ubjson_metadata_parser() {
    // Deeply nested `{` and `[` beyond MAX_UBJSON_DEPTH.
    for depth in [63usize, 64, 65, 128, 2048] {
        let mut arrays = vec![b'['; depth];
        arrays.extend(std::iter::repeat_n(b']', depth));
        let _ = metadata::unlocks(&arrays);
        let _ = metadata::played_on(&arrays);

        let mut objs = Vec::new();
        for _ in 0..depth {
            objs.extend_from_slice(b"{U\x01a");
        }
        objs.push(b'Z');
        objs.extend(std::iter::repeat_n(b'}', depth));
        let _ = metadata::unlocks(&objs);
        let _ = metadata::played_on(&objs);
    }

    // Typed arrays with every element type and extreme counts (i64::MAX, i64::MIN, negative, overflow).
    for ty in *b"ZTFNUiIlLdDC[{SH?" {
        for count in [i64::MAX, i64::MIN, -1, 0, 1, 0x1000_0000_0000_0000] {
            let mut buf = vec![b'{', b'U', 1, b'x', b'[', b'$', ty, b'#', b'L'];
            buf.extend_from_slice(&count.to_be_bytes());
            buf.push(b'}');
            let _ = metadata::unlocks(&buf);
            let _ = metadata::played_on(&buf);
        }
    }

    // Invalid UTF-8 in keys and strings, negative integer lengths.
    let hostile_ubjson: &[&[u8]] = &[
        b"{U\x08metadata{U\x08playedOnSU\x04\xFF\xFE\x80\xC0}}",
        b"{U\x08metadata{U\x07unlocks{U\x0AcharactersL\xFF\xFF\xFF\xFF\xFF\xFF\xFF\xFF}}}",
        b"{i\xFFaZ}",
        b"{I\xFF\xFFaZ}",
        b"{l\xFF\xFF\xFF\xFFaZ}",
        b"[${#U\xFF",
        b"[$[#U\xFF",
        b"{U\x01a[$l#L\x40\x00\x00\x00\x00\x00\x00\x00}", // n * 4 overflow
    ];
    for blob in hostile_ubjson {
        let _ = metadata::unlocks(blob);
        let _ = metadata::played_on(blob);
    }

    // Mutated valid UBJSON and random bytes.
    let valid = minimal_valid_slp();
    let mut rng = Rng::new(0x0B15_0400);
    for _ in 0..800 {
        let mut m = valid.clone();
        let flips = 1 + rng.usize(10);
        for _ in 0..flips {
            let idx = rng.usize(m.len());
            m[idx] ^= 1 << rng.usize(8);
        }
        let _ = metadata::unlocks(&m);
        let _ = metadata::played_on(&m);
    }
    for _ in 0..800 {
        let len = rng.usize(256);
        let blob = rng.bytes(len);
        let _ = metadata::unlocks(&blob);
        let _ = metadata::played_on(&blob);
    }
}

#[test]
fn fuzz_playback_device_and_gecko_codes() {
    // Default / empty replay must not panic in `player_exists` or `playback::start`.
    let empty = Replay::default();
    for p in 0..8 {
        let _ = empty.player_exists(p);
    }
    let _ = playback::start(&empty);

    // Incomplete, out-of-order, extreme frame numbers (i32::MIN, -123, 0, i32::MAX).
    let mut replay = Replay::parse(&minimal_valid_slp()).unwrap();
    replay.frames.insert(
        i32::MIN,
        Frame {
            random_seed: Some(1),
            players: [Some(PlayerFrame::default()), None, None, None],
            followers: [None; 4],
            post: [None; 4],
            complete: false,
        },
    );
    replay.frames.insert(
        i32::MAX,
        Frame {
            random_seed: Some(2),
            players: [
                Some(PlayerFrame {
                    joystick_x: f32::NAN,
                    joystick_y: f32::INFINITY,
                    percent: f32::NEG_INFINITY,
                    ..Default::default()
                }),
                None,
                None,
                None,
            ],
            followers: [None; 4],
            post: [
                Some(PostFrame::default()),
                Some(PostFrame::default()),
                None,
                None,
            ],
            complete: true,
        },
    );
    let _ = MatchStats::from_replay(&replay);
    let mut dev = Device(&replay);
    assert_eq!(dev.frame(i32::MIN), PlaybackFrame::terminate());
    assert_eq!(dev.frame(-123), PlaybackFrame::terminate());
    assert_ne!(dev.frame(i32::MAX), PlaybackFrame::terminate());
    for port in [0u8, 1, 2, 3, 4, 255] {
        let _ = dev.has_player(i32::MIN, port);
        let _ = dev.has_player(i32::MAX, port);
        let _ = dev.has_player(42, port);
    }

    // Hostile Gecko code lists (huge line/byte counts, truncated codes, random bytes).
    let hostile_codes: &[&[u8]] = &[
        &[],
        &[0xC2, 0, 0, 0],
        &[0xC2, 0x16, 0xE9, 0xAC, 0xFF, 0xFF, 0xFF, 0xFF],
        &[0xC0, 0x00, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0xFF],
        &[0x06, 0x00, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0xFF],
        &[0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
    ];
    for codes in hostile_codes {
        let out = playback::playback_codes(codes);
        assert!(out.ends_with(&[0xFF, 0, 0, 0, 0, 0, 0, 0]));
    }

    let mut rng = Rng::new(0x6EC0_C0DE);
    for _ in 0..500 {
        let len = rng.usize(256);
        let blob = rng.bytes(len);
        let out = playback::playback_codes(&blob);
        assert!(out.ends_with(&[0xFF, 0, 0, 0, 0, 0, 0, 0]));
    }
}
