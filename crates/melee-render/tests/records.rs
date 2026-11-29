//! The fast renderer's records (docs/fast-renderer.md, "Records from the `Draw` list"): a frame
//! built as records is the frame built as the GX stream, command for command. Each tick of a
//! stretch of the benchmark replays is built both ways, plain and between two ticks, and piped
//! piece by piece as the fast renderer's threads take it: the records encode to the stream's
//! bytes exactly, their marks name the same display draws at the
//! same places, and each shape's display list they name is the list at the address they call,
//! with the arrays the GPU's state indexes there (so its mesh is the one the address finds).
//! Skips without `SSBM_DISC`.

use std::collections::HashMap;

use melee_data::archive::Archives;
use melee_data::disc::Disc;
use melee_gx::records::{Counts, Hint, Op};
use melee_gx::{Memory, State};
use melee_render::blend::{Blend, Capture};
use melee_render::frame::Frames;
use melee_render::mem::Space;
use melee_render::meshes::Meshes;
use melee_sim::game::vs_match::{DiscFile, Match, Settings};
use melee_slippi::{Device, Replay};

/// The ticks built both ways: fighters, the HUD, particles and the stage's effects showing.
const FROM: u32 = 600;
const TO: u32 = 640;

fn disc() -> Option<Disc> {
    let Some(path) = std::env::var_os("SSBM_DISC") else {
        melee_local_data::skip!("skipped: SSBM_DISC names no disc");
        return None;
    };
    Some(Disc::open(&path).expect("the disc"))
}

/// Plays benchmark replay `name` to tick `to`, calling `each` with the match after each
/// rendered tick, its draws and the tick's number (rendered ticks from 0).
fn play(
    disc: &Disc,
    name: &str,
    to: u32,
    mut each: impl FnMut(u32, &Match, &[melee_sim::hsd::display::Draw]),
) {
    melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Hardware);
    let path = format!("{}/../../data/bench/{name}.slp", env!("CARGO_MANIFEST_DIR"));
    let replay = Replay::parse(&std::fs::read(path).expect("the replay")).expect("a replay");
    let settings = Settings::from_replay(&melee_slippi::start(&replay)).expect("its settings");
    let mut cache: HashMap<String, (i32, Vec<u8>)> = HashMap::new();
    let mut load = |name: &str| {
        let (entrynum, bytes) = cache.entry(name.to_owned()).or_insert_with(|| {
            (
                disc.entrynum(name).expect("a file"),
                disc.read_file(name).expect("a file"),
            )
        });
        DiscFile {
            entrynum: *entrynum,
            bytes: bytes.clone(),
        }
    };
    let mut m = Match::start(&settings, &mut load);
    let mut n = 0;
    while n <= to {
        let f = m.step_replay(&mut Device(&replay));
        if !f.draws.is_empty() {
            each(n, &m, &f.draws);
            n += 1;
        }
        let ended = f.ended;
        m.recycle(f);
        assert!(!ended, "the match ended before tick {to}");
    }
}

/// Runs records through a GPU state, checking each named display list against the list and
/// arrays its address finds.
struct Check<'a> {
    space: &'a Space,
    data: &'a Archives,
    named: std::cell::Cell<u32>,
}

impl Memory for Check<'_> {
    fn read(&self, phys: u32, out: &mut [u8]) {
        self.space.read(self.data, phys, out);
    }

    fn view(&self, phys: u32, len: usize) -> Option<&[u8]> {
        self.space.view(self.data, phys, len)
    }

    fn draws(&self) -> bool {
        true
    }

    fn call_named(&self, state: &State, phys: u32, size: u32, name: Hint) -> bool {
        assert!(
            Meshes::names_agree(self.space, self.data, state, name, phys, size),
            "a display list named {name:?} isn't the list and arrays at {phys:#x}"
        );
        self.named.set(self.named.get() + 1);
        false
    }
}

/// What a piped frame's pieces encode to, in order.
#[derive(Default)]
struct Pieces {
    bytes: Vec<u8>,
    records: u32,
}

impl melee_render::frame::Stream for Pieces {
    fn piece(&mut self, _space: &Space, _bytes: &[u8], _marks: &[(u32, u32)]) {
        panic!("a piece of bytes with records on");
    }

    fn records(
        &mut self,
        _space: &Space,
        records: &mut melee_gx::records::Records,
        _marks: &[(u32, u32)],
    ) {
        self.bytes.extend(records.encode());
        self.records += 1;
    }
}

/// Builds each tick's frame both ways, plain and between two ticks, and compares them.
fn records_are_the_stream(name: &str) {
    let Some(disc) = disc() else { return };
    let dol = disc.dol().expect("main.dol");
    let side = || {
        let mut f = Frames::new();
        f.space.load_dol(&dol);
        f
    };
    let (mut stream, mut records, mut piped) = (side(), side(), side());
    records.records = true;
    piped.records = true;
    let mut state = State::new();
    let mut capture = Capture::default();
    let (mut checked, mut named, mut calls) = (0, 0u32, 0u32);
    play(&disc, name, TO, |n, m, draws| {
        let blend = (n > FROM).then_some(Blend {
            from: &capture,
            t: 0.5,
        });
        let fifo = stream.frame_blended(&m.game, &m.data, draws, blend);
        let r = records.frame_records(&m.game, &m.data, draws, blend);
        // From the first frame, whose stream starts with `GXInit`'s commands.
        assert!(
            r.encode() == fifo,
            "{name} tick {n}: the records aren't the stream"
        );
        // Piped as the fast renderer's threads take it, piece by piece on the stream's thread,
        // the pieces' storage going round from frame to frame.
        let mut pieces = Pieces::default();
        piped.frame_piped(&m.game, &m.data, draws, blend, &mut pieces);
        assert!(
            pieces.bytes == fifo,
            "{name} tick {n}: the piped records aren't the stream"
        );
        assert!(pieces.records > 1, "{name} tick {n}: a frame in one piece");
        if n >= FROM {
            checked += 1;
            assert!(
                r.encode() == fifo,
                "{name} tick {n}: the records aren't the stream"
            );
            // The marks: the same display draws at the same places, in ops and in bytes.
            assert_eq!(stream.marks.len(), records.marks.len(), "tick {n}");
            let mut at = Vec::with_capacity(r.ops.len() + 1);
            let mut bytes = 0u32;
            for op in &r.ops {
                at.push(bytes);
                bytes += op.encoded_len();
            }
            at.push(bytes);
            for (s, o) in stream.marks.iter().zip(&records.marks) {
                assert_eq!((s.0, s.1), (at[o.0 as usize], o.1), "tick {n}");
            }
            calls += r
                .ops
                .iter()
                .filter(|op| matches!(op, Op::Call { .. }))
                .count() as u32;
        }
        // The named lists checked against their addresses, as the GPU's state stands at each.
        let check = Check {
            space: &records.space,
            data: &m.data,
            named: Default::default(),
        };
        state.run_records(&check, &r, &mut Vec::new(), false, &mut Counts::default());
        if n >= FROM {
            named += check.named.get();
        }
        records.give_back(r);
        capture.fill(&m.game, draws);
    });
    assert_eq!(checked, TO - FROM + 1);
    eprintln!("{name}: {checked} ticks, {named} of {calls} display lists named");
    // Nearly every list called is a shape's, named.
    assert!(
        named > 0 && named * 10 >= calls * 9,
        "{name}: {named} of {calls} display lists named"
    );
}

#[test]
fn records_are_the_stream_on_final_destination() {
    records_are_the_stream("fox-fox-fd");
}

#[test]
fn records_are_the_stream_on_pokemon_stadium() {
    records_are_the_stream("ics-peach-ps");
}

/// The build's time both ways, each tick's frame built as the stream and as records in turn
/// (`cargo test --release -p melee-render --test records -- --ignored --nocapture`): what the
/// records cost the game thread. Measures; checks nothing.
#[test]
#[ignore]
fn the_build_s_time_both_ways() {
    let Some(disc) = disc() else { return };
    let dol = disc.dol().expect("main.dol");
    let side = || {
        let mut f = Frames::new();
        f.space.load_dol(&dol);
        f
    };
    for name in ["fox-fox-fd", "ics-peach-ps"] {
        let (mut stream, mut records) = (side(), side());
        records.records = true;
        let (mut a, mut b) = (std::time::Duration::ZERO, std::time::Duration::ZERO);
        let mut capture = Capture::default();
        play(&disc, name, 900, |n, m, draws| {
            let blend = (n > 0).then_some(Blend {
                from: &capture,
                t: 0.5,
            });
            for k in 0..4 {
                let t = std::time::Instant::now();
                if k % 2 == 0 {
                    std::hint::black_box(stream.frame_blended(&m.game, &m.data, draws, blend));
                    if n >= 300 {
                        a += t.elapsed();
                    }
                } else {
                    let r = records.frame_records(&m.game, &m.data, draws, blend);
                    if n >= 300 {
                        b += t.elapsed();
                    }
                    records.give_back(r);
                }
            }
            capture.fill(&m.game, draws);
        });
        let ms = |d: std::time::Duration| d.as_secs_f64() * 1000.0 / (2.0 * 601.0);
        eprintln!(
            "{name}: a frame built as the stream {:.3} ms, as records {:.3} ms",
            ms(a),
            ms(b)
        );
    }
}
