// SPDX-License-Identifier: GPL-3.0-or-later

//! A frame's draw records: what the GX calls made for the display pass's draws write to the GPU,
//! as typed writes and draws rather than the FIFO's bytes (docs/fast-renderer.md, "Records from
//! the `Draw` list"). Each [`Op`] is one command the stream would carry, its words kept as words
//! and a display list named by the host's key for it, so running the records ([`State::run_records`])
//! changes the state and hands the host each draw and copy as running the stream does, without
//! parsing it. [`Records::encode`] writes the stream the records stand for, which is the exact
//! renderer's, byte for byte.

use crate::{Memory, Produced, State};

/// What the host calls a display list: its place, as the host names it (the fast renderer's
/// shape: its list and vertex descriptions in the archives), so it needn't find the list by
/// its address.
pub type Hint = [u32; 4];

/// One command of the stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    /// A BP write: the register in the top byte and its value.
    Bp(u32),
    /// A CP write.
    Cp(u8, u32),
    /// `len` XF words from `addr`, at `at` in [`Records::words`].
    Xf { addr: u16, len: u16, at: u32 },
    /// An XF load by index (`LOAD_INDX_A` to `D`, the opcode) and its parameter.
    XfIndexed(u8, u32),
    /// A primitive: its opcode (the kind and the vertex format), its vertex count, and its
    /// vertices as the stream has them, `len` bytes at `at` in [`Records::bytes`].
    Draw {
        op: u8,
        count: u16,
        at: u32,
        len: u32,
    },
    /// A display list called, `size` bytes at `addr`, with the host's name for it: 0 for
    /// none, else one more than its place in [`Records::names`].
    Call { addr: u32, size: u32, name: u32 },
    /// NOPs: `GXFlush`'s 32 zero bytes, which change nothing.
    Nops(u8),
    /// A one-byte command that changes no state the GPU's draws read (`GXInvalidateVtxCache`'s
    /// 0x48).
    Single(u8),
    /// Commands as the stream's bytes, `len` at `at` in [`Records::bytes`]: what was written
    /// before records were on (`GXInit`'s, at the first frame), run as the stream runs them.
    Stream { at: u32, len: u32 },
}

impl Op {
    /// The bytes it takes in the stream ([`Records::encode`]).
    pub fn encoded_len(&self) -> u32 {
        match *self {
            Op::Bp(_) | Op::XfIndexed(..) => 5,
            Op::Cp(..) => 6,
            Op::Xf { len, .. } => 5 + 4 * u32::from(len),
            Op::Draw { len, .. } => 3 + len,
            Op::Call { .. } => 9,
            Op::Nops(n) => u32::from(n),
            Op::Single(_) => 1,
            Op::Stream { len, .. } => len,
        }
    }
}

/// A frame's records, or a piece of them: the ops, and the words, vertex bytes and display
/// lists' names they hold.
#[derive(Clone, Debug, Default)]
pub struct Records {
    pub ops: Vec<Op>,
    pub words: Vec<u32>,
    pub bytes: Vec<u8>,
    pub names: Vec<Hint>,
}

/// Counts of how a run of records drew.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Ops run.
    pub ops: u64,
    /// Primitives sent with their vertices (sprites, particles, text, HSD's flush primitives).
    pub draws: u64,
    /// Display lists the host drew itself from its name for them, or from their address.
    pub named: u64,
    pub by_address: u64,
    /// Display lists run as the stream's commands: the fallback, the list read from memory and
    /// parsed as the stream would run it.
    pub streamed: u64,
    /// Bytes of commands run as the stream's ([`Op::Stream`]).
    pub stream_bytes: u64,
}

impl Counts {
    pub fn add(&mut self, o: &Counts) {
        self.ops += o.ops;
        self.draws += o.draws;
        self.named += o.named;
        self.by_address += o.by_address;
        self.streamed += o.streamed;
        self.stream_bytes += o.stream_bytes;
    }
}

/// Splits an XF write starting at `addr` into valid 16-word FIFO packets within the 16-bit XF
/// address space (`0x0000..=0xFFFF`). Empty slices and addresses past `0xFFFF` yield nothing.
pub fn xf_chunks(addr: u32, words: &[u32]) -> impl Iterator<Item = (u16, &[u32])> {
    let start = usize::try_from(addr).unwrap_or(usize::MAX);
    let avail = 0x1_0000usize.saturating_sub(start);
    let clamped = &words[..words.len().min(avail)];
    clamped
        .chunks(16)
        .enumerate()
        .map(move |(i, chunk)| ((start + i * 16) as u16, chunk))
}

impl Records {
    pub fn clear(&mut self) {
        self.ops.clear();
        self.words.clear();
        self.bytes.clear();
        self.names.clear();
    }

    pub fn len(&self) -> usize {
        self.ops.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    /// Adds an XF write of `words` from `addr`, split into at most 16-word FIFO packets.
    pub fn xf(&mut self, addr: u16, words: &[u32]) {
        for (chunk_addr, chunk) in xf_chunks(u32::from(addr), words) {
            let at = self.words.len() as u32;
            self.words.extend_from_slice(chunk);
            self.ops.push(Op::Xf {
                addr: chunk_addr,
                len: chunk.len() as u16,
                at,
            });
        }
    }

    /// Starts a primitive whose vertices follow ([`Records::vertex_bytes`]).
    pub fn begin(&mut self, op: u8, count: u16) {
        let at = self.bytes.len() as u32;
        self.ops.push(Op::Draw {
            op,
            count,
            at,
            len: 0,
        });
    }

    /// Adds commands as the stream's bytes, whole ones.
    pub fn stream(&mut self, bytes: &[u8]) {
        let at = self.bytes.len() as u32;
        self.bytes.extend_from_slice(bytes);
        self.ops.push(Op::Stream {
            at,
            len: bytes.len() as u32,
        });
    }

    /// Adds a call of the display list of `size` bytes at `addr`, named `name`.
    pub fn call(&mut self, addr: u32, size: u32, name: Option<Hint>) {
        let name = match name {
            Some(h) => {
                self.names.push(h);
                self.names.len() as u32
            }
            None => 0,
        };
        self.ops.push(Op::Call { addr, size, name });
    }

    /// Adds bytes to the last primitive's vertices.
    #[inline]
    pub fn vertex_bytes(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
        match self.ops.last_mut() {
            Some(Op::Draw { len, .. }) => *len += bytes.len() as u32,
            _ => panic!("vertex bytes outside a primitive"),
        }
    }

    /// The stream these records stand for: each op as the FIFO's bytes.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for op in &self.ops {
            encode_op(self, op, &mut out);
        }
        out
    }
}

/// One op as the FIFO's bytes.
fn encode_op(r: &Records, op: &Op, out: &mut Vec<u8>) {
    match *op {
        Op::Bp(v) => {
            out.push(0x61);
            out.extend(v.to_be_bytes());
        }
        Op::Cp(reg, v) => {
            out.push(0x08);
            out.push(reg);
            out.extend(v.to_be_bytes());
        }
        Op::Xf { addr, len, at } => {
            out.push(0x10);
            out.extend(((u32::from(len) - 1) << 16 | u32::from(addr)).to_be_bytes());
            for w in &r.words[at as usize..(at + u32::from(len)) as usize] {
                out.extend(w.to_be_bytes());
            }
        }
        Op::XfIndexed(code, v) => {
            out.push(code);
            out.extend(v.to_be_bytes());
        }
        Op::Draw { op, count, at, len } => {
            out.push(op);
            out.extend(count.to_be_bytes());
            out.extend_from_slice(&r.bytes[at as usize..(at + len) as usize]);
        }
        Op::Call { addr, size, .. } => {
            out.push(0x40);
            out.extend(addr.to_be_bytes());
            out.extend(size.to_be_bytes());
        }
        Op::Nops(n) => out.extend(std::iter::repeat_n(0, usize::from(n))),
        Op::Single(code) => out.push(code),
        Op::Stream { at, len } => out.extend_from_slice(&r.bytes[at as usize..(at + len) as usize]),
    }
}

impl State {
    /// Runs records as the stream they stand for runs ([`State::run`]): each write made, each
    /// draw, copy and display list handed to the host, what they produce appended to `out`,
    /// digested if `digests`. The host sees [`Memory::op`] for each op (not
    /// [`Memory::command`]), and a display list's name ([`Memory::call_named`]).
    pub fn run_records(
        &mut self,
        mem: &dyn Memory,
        r: &Records,
        out: &mut Vec<Produced>,
        digests: bool,
        counts: &mut Counts,
    ) {
        struct RecordsGuard<'a> {
            state: &'a mut State,
            prev: bool,
        }
        impl Drop for RecordsGuard<'_> {
            fn drop(&mut self) {
                self.state.in_records = self.prev;
            }
        }
        if self.depth == 0 && !self.in_records {
            self.list_bytes = 0;
        }
        let prev = self.in_records;
        self.in_records = true;
        let guard = RecordsGuard { state: self, prev };
        let s = &mut *guard.state;
        if digests && !s.hashing {
            s.start_hashing();
        }
        for op in &r.ops {
            match *op {
                Op::Bp(v) => s.write_bp(v, mem, out, digests),
                Op::Cp(reg, v) => s.write_cp(reg, v),
                Op::Xf { addr, len, at } => {
                    let words = &r.words[at as usize..(at + u32::from(len)) as usize];
                    for (i, &w) in words.iter().enumerate() {
                        s.write_xf(usize::from(addr) + i, w);
                    }
                }
                Op::XfIndexed(code, v) => s.indexed_xf_load(code, v, mem),
                Op::Draw { op, count, at, len } => {
                    let bytes = &r.bytes[at as usize..(at + len) as usize];
                    s.primitive(mem, op, count, bytes, out, digests);
                    counts.draws += 1;
                }
                Op::Call { addr, size, name } => {
                    let addr = addr & 0x03FF_FFFF;
                    s.charge_display_list(addr, size);
                    if !digests && mem.draws() {
                        match name.checked_sub(1) {
                            Some(i) if mem.call_named(s, addr, size, r.names[i as usize]) => {
                                counts.named += 1;
                                mem.op();
                                continue;
                            }
                            None if mem.call(s, addr, size) => {
                                counts.by_address += 1;
                                mem.op();
                                continue;
                            }
                            _ => {}
                        }
                    }
                    counts.streamed += 1;
                    s.run_list_charged(mem, addr, size, out, digests);
                }
                Op::Nops(_) | Op::Single(_) => {}
                Op::Stream { at, len } => {
                    let bytes = &r.bytes[at as usize..(at + len) as usize];
                    let used = s.run(mem, bytes, out, digests);
                    assert_eq!(used, bytes.len(), "records' stream ends inside a command");
                    counts.stream_bytes += u64::from(len);
                }
            }
            mem.op();
        }
        counts.ops += r.ops.len() as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Draw;
    use std::cell::RefCell;

    /// Memory that holds one display list at 0x1000 and an array at 0x2000, and logs each draw
    /// with the registers it saw.
    /// A draw as the host saw it: its opcode, vertex count, vertices and registers' hash.
    type Drawn = (u8, u16, Vec<u8>, u64);

    struct Log {
        draws: RefCell<Vec<Drawn>>,
        list: Vec<u8>,
    }

    impl Memory for Log {
        fn read(&self, phys: u32, out: &mut [u8]) {
            for (i, b) in out.iter_mut().enumerate() {
                let at = phys as usize + i;
                *b = match at.checked_sub(0x1000) {
                    Some(k) if k < self.list.len() => self.list[k],
                    _ => (at as u8) ^ 0x5A,
                };
            }
        }
        fn draws(&self) -> bool {
            true
        }
        fn draw(&self, state: &State, draw: &Draw<'_>) {
            let regs = (state.bp.iter().chain(&state.xf[..0x100]))
                .fold(0u64, |h, &v| crate::fnv(h, &v.to_le_bytes()));
            self.draws.borrow_mut().push((
                draw.primitive | draw.vat,
                draw.count,
                draw.data.to_vec(),
                regs,
            ));
        }
    }

    /// Random records: writes of every kind, primitives with direct positions, and calls of a
    /// display list holding a primitive.
    fn records(seed: u64) -> Records {
        let mut x = seed;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 16) as u32
        };
        let mut r = Records::default();
        // One direct position of three floats (XYZ, F32) per vertex in format 0.
        r.ops.push(Op::Cp(0x50, 1 << 9));
        r.ops.push(Op::Cp(0x70, 1 | 4 << 1));
        for _ in 0..2000 {
            match next() % 8 {
                0 => {
                    let reg = match next() as u8 {
                        0x52 | 0x64 | 0x65 | 0x45..=0x48 => 0xFE,
                        r => r,
                    };
                    r.ops
                        .push(Op::Bp(u32::from(reg) << 24 | next() & 0xFF_FFFF));
                }
                1 => {
                    let n = (next() % 16 + 1) as usize;
                    let words: Vec<u32> = (0..n).map(|_| next()).collect();
                    r.xf((next() % 0x400) as u16, &words);
                }
                2 => r.ops.push(Op::XfIndexed(
                    0x20 + 8 * (next() % 4) as u8,
                    next() & 0xFFFF_0FFF | 0xB000,
                )),
                3 => {
                    let count = (next() % 5) as u16;
                    r.begin(0x90, count);
                    for _ in 0..3 * count {
                        r.vertex_bytes(&(next() as f32).to_be_bytes());
                    }
                }
                4 => r.ops.push(Op::Call {
                    addr: 0x1000,
                    size: 64,
                    name: 0,
                }),
                5 => r.ops.push(Op::Single(0x48)),
                6 => {
                    let mut b = vec![0x61];
                    b.extend((next() & 0x0FFF_FFFF).to_be_bytes());
                    r.stream(&b);
                }
                _ => r.ops.push(Op::Nops(32)),
            }
        }
        r
    }

    /// Running records changes the state, and hands the host the draws, that running the
    /// stream they encode does.
    #[test]
    fn records_run_as_the_stream_they_encode() {
        let mut list = vec![0x90, 0, 1];
        list.extend(1.5f32.to_be_bytes());
        list.extend(2.5f32.to_be_bytes());
        list.extend((-3.0f32).to_be_bytes());
        list.resize(64, 0);
        for seed in 1..10 {
            let r = records(0x9E37_79B9_7F4A_7C15 ^ seed);
            let (a, b) = (
                Log {
                    draws: Default::default(),
                    list: list.clone(),
                },
                Log {
                    draws: Default::default(),
                    list: list.clone(),
                },
            );
            let (mut sa, mut sb) = (State::new(), State::new());
            sa.feed(&a, &r.encode(), &mut Vec::new(), false);
            let mut counts = Counts::default();
            sb.run_records(&b, &r, &mut Vec::new(), false, &mut counts);
            assert_eq!(sa.bp, sb.bp, "seed {seed}");
            assert_eq!(sa.cp, sb.cp, "seed {seed}");
            assert_eq!(sa.xf, sb.xf, "seed {seed}");
            assert_eq!(
                (sa.color_ra, sa.color_bg, sa.konst_ra, sa.konst_bg),
                (sb.color_ra, sb.color_bg, sb.konst_ra, sb.konst_bg)
            );
            assert!(!a.draws.borrow().is_empty());
            assert_eq!(*a.draws.borrow(), *b.draws.borrow(), "seed {seed}");
            assert_eq!(counts.ops, r.ops.len() as u64);
            let lens: u32 = r.ops.iter().map(Op::encoded_len).sum();
            assert_eq!(lens as usize, r.encode().len());
        }
    }

    #[test]
    fn run_records_resets_display_list_budget_per_batch() {
        struct ZeroMem;
        impl Memory for ZeroMem {
            fn read(&self, _addr: u32, out: &mut [u8]) {
                out.fill(0);
            }
            fn view(&self, _addr: u32, _len: usize) -> Option<&[u8]> {
                None
            }
        }
        // Each batch streams 8 MiB of NOPs; 10 batches = 80 MiB (> 64 MiB per-run cap) must succeed.
        let mut r = Records::default();
        r.ops.push(Op::Call {
            addr: 0x1000,
            size: 8 << 20,
            name: 0,
        });
        let mut s = State::new();
        let mut out = Vec::new();
        let mut counts = Counts::default();
        for _ in 0..10 {
            s.run_records(&ZeroMem, &r, &mut out, false, &mut counts);
        }
        assert_eq!(counts.streamed, 10);
    }

    #[test]
    #[should_panic(expected = "exceeded limit")]
    fn run_records_validates_call_size_before_host_dispatch() {
        struct PanicIfCalled;
        impl Memory for PanicIfCalled {
            fn read(&self, _addr: u32, out: &mut [u8]) {
                out.fill(0);
            }
            fn draws(&self) -> bool {
                true
            }
            fn call(&self, _state: &State, _addr: u32, _size: u32) -> bool {
                panic!("host Memory::call must not run for an oversized display list");
            }
        }
        let mut r = Records::default();
        r.ops.push(Op::Call {
            addr: 0x1000,
            size: (16 << 20) + 32,
            name: 0,
        });
        let mut s = State::new();
        let mut out = Vec::new();
        let mut counts = Counts::default();
        s.run_records(&PanicIfCalled, &r, &mut out, false, &mut counts);
    }

    #[test]
    fn xf_chunks_long_writes_and_ignores_empty() {
        struct ZeroMem;
        impl Memory for ZeroMem {
            fn read(&self, _addr: u32, out: &mut [u8]) {
                out.fill(0);
            }
        }
        let mut r = Records::default();
        r.xf(0x0000, &[]);
        assert!(r.is_empty());

        let words: Vec<u32> = (1..=35).map(|i| 0x1000_0000 + i).collect();
        r.xf(0x0010, &words);
        assert_eq!(r.len(), 3); // 16 + 16 + 3

        let (mut sa, mut sb) = (State::new(), State::new());
        sa.feed(&ZeroMem, &r.encode(), &mut Vec::new(), false);
        let mut counts = Counts::default();
        sb.run_records(&ZeroMem, &r, &mut Vec::new(), false, &mut counts);
        assert_eq!(sa.xf, sb.xf);
        for (i, &w) in words.iter().enumerate() {
            assert_eq!(sa.xf[0x0010 + i], w);
        }

        // Writes crossing 0xFFFF stop at the end of XF address space instead of wrapping to 0.
        let mut wrap_r = Records::default();
        let tail = [0xDEAD_BEEF; 20];
        wrap_r.xf(0xFFF8, &tail);
        assert_eq!(wrap_r.len(), 1);
        assert!(matches!(
            wrap_r.ops[0],
            Op::Xf {
                addr: 0xFFF8,
                len: 8,
                ..
            }
        ));
        let (mut wa, mut wb) = (State::new(), State::new());
        wa.feed(&ZeroMem, &wrap_r.encode(), &mut Vec::new(), false);
        wb.run_records(&ZeroMem, &wrap_r, &mut Vec::new(), false, &mut counts);
        assert_eq!(wa.xf, wb.xf);
        assert_eq!(wa.xf[0], 0);
    }
}
