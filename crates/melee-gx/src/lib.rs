// SPDX-License-Identifier: GPL-3.0-or-later
// Command formats follow Dolphin's OpcodeDecoding and BPStructs (GPL-2.0-or-later).
// Ported from ssbm-rs's ssbm-gx at the melee-hd-base tag.

//! The GameCube GPU's command stream and register state: the command processor's registers
//! (vertex formats and arrays), the transform unit's memory (XF: matrices, lights and its
//! registers), the BP registers (rasterization, TEV, textures, pixel engine), and the palettes
//! loaded into texture memory. Running commands yields events: draws, EFB copies, and what
//! signals the CPU.
//!
//! Each draw and copy can be digested: a hash of what decides its output, from the state it
//! actually uses (vertex bytes, indexed attributes from memory, the textures it samples and the
//! TEV register components its stages read), so two runs' streams compare on what they draw.

pub mod dff;
pub mod records;
pub mod tev;
pub mod texture;
pub mod vertex;
pub mod xform;

use texture::Image;

/// The GPU's host: memory the GPU reads (display lists, vertex arrays, textures and palettes,
/// by physical address), and what sees the stream run. `command` sees each command the FIFO
/// brings (not those of display lists), whole, once it has run; a host that `draws` gets each
/// draw with its vertices fetched, and each EFB copy, with the state as it stands for it.
pub trait Memory {
    fn read(&self, phys: u32, out: &mut [u8]);
    /// The `len` bytes at `phys` as they are, without copying, where the host holds them in
    /// one piece and guarantees they are immutable across frames; `None` sends the read through
    /// [`Memory::read`].
    fn view(&self, _phys: u32, _len: usize) -> Option<&[u8]> {
        None
    }
    /// Borrows `len` already-buffered bytes at `phys` for the current read without promising
    /// stability across frames (so callers may decode directly from the slice without caching its
    /// hash as permanent).
    fn borrowed(&self, _phys: u32, _len: usize) -> Option<&[u8]> {
        None
    }
    /// Monotonic counter bumped whenever bytes visible through [`Memory::read`] or
    /// [`Memory::view`] may have changed (writes back from copies, overlay mutations, or
    /// reclaimed ranges). `None` when the host does not track writes.
    fn write_generation(&self) -> Option<u64> {
        None
    }
    fn command(&self, _bytes: &[u8]) {}
    fn draws(&self) -> bool {
        false
    }
    /// Whether a host that draws gets each draw's vertices fetched; one that doesn't gets the
    /// stream's bytes and fetches them itself.
    fn fetches(&self) -> bool {
        true
    }
    fn draw(&self, _state: &State, _draw: &Draw<'_>) {}
    fn copy(&self, _state: &State, _value: u32) {}
    /// A display list the stream calls, `size` bytes at `phys`, with the state as it stands:
    /// a host that draws it itself (the fast renderer's meshes) returns true, and the list
    /// doesn't run. Only for a list of draws, which leaves the state as it was.
    fn call(&self, _state: &State, _phys: u32, _size: u32) -> bool {
        false
    }
    /// A display list run from records ([`records::Op::Call`]) with the host's name for it:
    /// as [`Memory::call`], a host that draws it itself returns true.
    fn call_named(&self, state: &State, phys: u32, size: u32, _name: records::Hint) -> bool {
        self.call(state, phys, size)
    }
    /// Each op records run ([`State::run_records`]) has run: what [`Memory::command`] is to the
    /// stream.
    fn op(&self) {}
}

/// A draw: its primitive (the opcode's top five bits), vertex format, and vertices, each its
/// attributes' bytes in `layout` order, an indexed attribute's fetched from its array, or, for
/// a host that fetches them itself ([`Memory::fetches`]), as the stream has them.
pub struct Draw<'a> {
    pub primitive: u8,
    pub vat: u8,
    pub count: u16,
    pub layout: &'a [vertex::Attr],
    pub data: &'a [u8],
    /// Whether `data` is fetched (`vertex::fetch`), or the stream's.
    pub fetched: bool,
}

/// What draws the stream: a renderer, given each draw and EFB copy with the state as it stands
/// for it and the memory the GPU reads.
pub trait Sink {
    fn draw(&mut self, state: &State, draw: &Draw<'_>, mem: &dyn Memory);
    fn copy(&mut self, state: &State, value: u32, mem: &dyn Memory);
    /// Whether it follows the state by its changes (`State::take_delta`), which the state then
    /// tracks.
    fn tracks_changes(&self) -> bool {
        false
    }
    /// Finishes what was sent, at the end of a run.
    fn finish(&mut self) {}
    /// What copies from the EFB to textures wrote to memory since the last call, for the host
    /// to write to its own: the game's code may read a copy, as it does a camera snapshot's to
    /// save it. Copies kept on the GPU are left out.
    fn take_written(&mut self) -> Vec<Written> {
        Vec::new()
    }
    /// Memory from `start` to `end` may hold other bytes from now on than the host's
    /// `Memory::view` held there (its address space gave the range to other data): what was
    /// kept of it by address (hashes, arrays, copies) goes.
    fn forget_memory(&mut self, _start: u32, _end: u32) {}
}

/// Whether `len` bytes at `at` reach into `start..end`.
pub fn overlaps(at: u32, len: u32, start: u32, end: u32) -> bool {
    u64::from(at) < u64::from(end) && u64::from(at) + u64::from(len) > u64::from(start)
}

/// A row a copy from the EFB wrote to memory.
pub struct Written {
    /// Its physical address.
    pub address: u32,
    pub bytes: Vec<u8>,
    /// Memory there as the copy found it, when the game has run on since: on the console the
    /// copy lands at once, so each byte the game has changed since keeps the game's value.
    pub before: Option<Vec<u8>>,
}

/// Registers and texture memory changed since the last `State::take_delta`: what a copy of the
/// state needs (`State::apply`) to stay the same.
#[derive(Default)]
pub struct Delta {
    pub bp: Vec<(u8, u32)>,
    /// The pending one-shot BP mask (`BP_MASK`), if it changed since the last delta.
    pub bp_mask: Option<u32>,
    pub cp: Vec<(u8, u32)>,
    pub xf: Vec<(u16, u32)>,
    /// The TEV color and konst registers (color RA, color BG, konst RA, konst BG), if any changed.
    pub tev: Option<[[u32; 4]; 4]>,
    /// `(tmem_offset, range_in_tmem_bytes)` entries for palette uploads, backed by one retained
    /// `tmem_bytes` buffer so repeated `LOADTLUT` commands do not allocate per upload.
    pub tmem: Vec<(u32, std::ops::Range<usize>)>,
    pub tmem_bytes: Vec<u8>,
}

impl Delta {
    pub fn is_empty(&self) -> bool {
        self.bp.is_empty()
            && self.bp_mask.is_none()
            && self.cp.is_empty()
            && self.xf.is_empty()
            && self.tev.is_none()
            && self.tmem.is_empty()
    }
}

/// What changed since the last delta, each register listed once.
#[derive(Default)]
struct Tracking {
    on: bool,
    bp: [u64; 4],
    bp_list: Vec<u8>,
    bp_mask: bool,
    cp: [u64; 4],
    cp_list: Vec<u8>,
    xf: Vec<u64>,
    xf_list: Vec<u16>,
    tev: bool,
    tmem: Vec<(u32, u32)>,
}

impl Tracking {
    fn bp(&mut self, reg: usize) {
        if self.on && self.bp[reg / 64] & 1 << (reg % 64) == 0 {
            self.bp[reg / 64] |= 1 << (reg % 64);
            self.bp_list.push(reg as u8);
        }
    }

    fn cp(&mut self, reg: usize) {
        if self.on && self.cp[reg / 64] & 1 << (reg % 64) == 0 {
            self.cp[reg / 64] |= 1 << (reg % 64);
            self.cp_list.push(reg as u8);
        }
    }

    fn xf(&mut self, addr: usize) {
        if self.on && self.xf[addr / 64] & 1 << (addr % 64) == 0 {
            self.xf[addr / 64] |= 1 << (addr % 64);
            self.xf_list.push(addr as u16);
        }
    }
}

/// Whether the BP write `value` (register and value) triggers an EFB copy to the XFB, the
/// frame's picture.
pub fn is_xfb_copy(value: u32) -> bool {
    (value >> 24) as usize == TRIGGER_EFB_COPY && value & (1 << 14) != 0
}

pub(crate) fn bits(v: u32, at: u32, width: u32) -> u32 {
    (v >> at) & ((1 << width) - 1)
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

/// BP registers.
pub const GENMODE: usize = 0x00;
pub const TREF: usize = 0x28;
pub const SETDRAWDONE: usize = 0x45;
pub const PE_TOKEN: usize = 0x47;
pub const PE_TOKEN_INT: usize = 0x48;
pub const TRIGGER_EFB_COPY: usize = 0x52;
pub const LOADTLUT0: usize = 0x64;
pub const LOADTLUT1: usize = 0x65;
pub const TEV_COLOR: usize = 0xE0;
pub const BP_MASK: usize = 0xFE;

/// XF memory: matrices and lights below 0x1000, registers from 0x1000.
pub const XF_SIZE: usize = 0x1058;
/// Texture memory.
pub const TMEM_SIZE: usize = 1 << 20;

/// BP registers that trigger something rather than hold state a draw uses: they stay out of
/// the state hash (the copy's registers go into the copy's own digest).
fn trigger(reg: usize) -> bool {
    matches!(reg, 0x23 | 0x24 | 0x45..=0x48 | 0x52 | 0x55..=0x57 | 0x63..=0x67 | 0xFE)
        || (TEV_COLOR..TEV_COLOR + 8).contains(&reg)
}

/// What a command does outside the GPU's own state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A primitive: its kind (the opcode's top five bits), vertex format and vertex count.
    Draw { primitive: u8, vat: u8, count: u16 },
    /// An EFB copy, with the trigger's value.
    Copy(u32),
    /// `PE_DONE`: the frame is drawn.
    Finish,
    /// `PE_TOKEN` or `PE_TOKEN_INT`.
    Token { token: u16, interrupt: bool },
}

/// Hashes of 64 bits for the state hashes: splitmix64.
fn mix(x: u64) -> u64 {
    let mut z = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

const FNV_OFFSET: u64 = 0xCBF2_9CE4_8422_2325;

/// FNV-1a over bytes, from `h`.
pub fn fnv(mut h: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01B3);
    }
    h
}

/// A set of registers' hash that one write updates in constant time: the XOR of each
/// register's hash with its value.
#[derive(Clone, Copy, Default)]
struct SetHash(u64);

impl SetHash {
    fn entry(space: u64, reg: usize, value: u32) -> u64 {
        mix((space << 48) ^ ((reg as u64) << 32) ^ u64::from(value))
    }

    fn update(&mut self, space: u64, reg: usize, old: u32, new: u32) {
        self.0 ^= Self::entry(space, reg, old) ^ Self::entry(space, reg, new);
    }
}

/// Maximum display-list nesting depth (`0x40` CALL_DL). GameCube hardware forbids nesting
/// altogether; 16 is generous for synthetic streams while preventing stack overflow on cycles.
const MAX_DISPLAY_LIST_DEPTH: u32 = 16;
/// Maximum size of a single display list (`16 MiB`), preventing OOM on corrupt lengths.
const MAX_DISPLAY_LIST_SIZE: u32 = 16 << 20;
/// Maximum cumulative display-list bytes executed within a single top-level `State::run`.
const MAX_DISPLAY_LIST_BYTES_PER_RUN: usize = 64 << 20;

/// The GPU's state.
pub struct State {
    pub bp: [u32; 256],
    bp_mask: u32,
    /// TEV color registers (PREV, C0, C1, C2) and konst registers, as RA and BG halves: BP
    /// E0-E7 writes one or the other by the value's type bit.
    pub color_ra: [u32; 4],
    pub color_bg: [u32; 4],
    pub konst_ra: [u32; 4],
    pub konst_bg: [u32; 4],
    pub cp: [u32; 256],
    pub xf: Vec<u32>,
    pub tmem: Vec<u8>,
    /// The registers' hashes, kept once a run asks for digests (`hashing`): each write updates
    /// them, which a run without digests never reads.
    bp_hash: SetHash,
    cp_hash: SetHash,
    xf_hash: SetHash,
    hashing: bool,
    /// Bytes of a command the stream hasn't finished.
    buf: Vec<u8>,
    /// Display lists being run.
    depth: u32,
    /// Cumulative display-list bytes executed in the current top-level `run` or `run_records`.
    list_bytes: usize,
    /// True while executing inside `run_records`, so embedded `Op::Stream` blocks do not reset
    /// the batch's cumulative display-list byte budget.
    in_records: bool,
    tracking: std::cell::RefCell<Tracking>,
    fetched: Vec<u8>,
    /// Reusable scratch buffer for `textures_digest` when `Memory::view` returns `None`.
    tex_scratch: Vec<u8>,
    /// Reusable scratch buffer for `run_list_charged` when `Memory::view` returns `None`.
    list_scratch: Vec<u8>,
    layouts: vertex::LayoutCache,
}

impl Default for State {
    fn default() -> Self {
        Self::new()
    }
}

/// What decides a draw's or copy's output, hashed by part, to tell two runs' apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Digest {
    pub bp: u64,
    pub cp: u64,
    pub xf: u64,
    pub tev: u64,
    pub vertices: u64,
    pub textures: u64,
}

impl Digest {
    pub fn total(&self) -> u64 {
        let parts = [
            self.bp,
            self.cp,
            self.xf,
            self.tev,
            self.vertices,
            self.textures,
        ];
        parts
            .iter()
            .fold(FNV_OFFSET, |h, p| fnv(h, &p.to_le_bytes()))
    }
}

/// Something the stream produced, with its digest when digests are asked for.
pub struct Produced {
    pub event: Event,
    pub digest: Option<Digest>,
}

impl State {
    pub fn new() -> Self {
        State {
            bp: [0; 256],
            bp_mask: 0x00FF_FFFF,
            color_ra: [0; 4],
            color_bg: [0; 4],
            konst_ra: [0; 4],
            konst_bg: [0; 4],
            cp: [0; 256],
            xf: vec![0; XF_SIZE],
            tmem: vec![0; TMEM_SIZE],
            bp_hash: SetHash::default(),
            cp_hash: SetHash::default(),
            xf_hash: SetHash::default(),
            hashing: false,
            buf: Vec::new(),
            depth: 0,
            list_bytes: 0,
            in_records: false,
            tracking: Default::default(),
            fetched: Vec::new(),
            tex_scratch: Vec::new(),
            list_scratch: Vec::new(),
            layouts: vertex::LayoutCache::default(),
        }
    }

    /// Makes the registers' hashes from their values, and keeps them from now on.
    fn start_hashing(&mut self) {
        self.hashing = true;
        self.bp_hash = SetHash::default();
        self.cp_hash = SetHash::default();
        self.xf_hash = SetHash::default();
        for reg in 0..256 {
            if !trigger(reg) {
                self.bp_hash.0 ^= SetHash::entry(1, reg, self.bp[reg]);
            }
            self.cp_hash.0 ^= SetHash::entry(2, reg, self.cp[reg]);
        }
        for addr in 0..XF_SIZE {
            self.xf_hash.0 ^= SetHash::entry(3, addr, self.xf[addr]);
        }
    }

    /// The state a FIFO log starts from: its registers and memories, as if each register had
    /// been written last (so a TEV register holds its color or its konst, by the type bit).
    pub fn load(bp: &[u32], cp: &[u32], xf: &[u32], tmem: &[u8]) -> Self {
        let mut s = State::new();
        for (reg, &v) in bp.iter().enumerate().take(256) {
            s.bp[reg] = v;
            if (TEV_COLOR..TEV_COLOR + 8).contains(&reg) {
                s.set_tev_color(reg, v);
            }
        }
        for (reg, &v) in cp.iter().enumerate().take(256) {
            s.cp[reg] = v;
        }
        for (addr, &v) in xf.iter().enumerate().take(XF_SIZE) {
            s.xf[addr] = v;
        }
        let n = tmem.len().min(TMEM_SIZE);
        s.tmem[..n].copy_from_slice(&tmem[..n]);
        s
    }

    /// Takes `from`'s registers and memories, as if the stream that set them had run here: a
    /// renderer made anew mid-run (the player's Antialiasing or renderer changed) goes on from
    /// the registers the frames before set, which a frame's stream sets only when they change.
    /// While tracking, the next delta holds all of the state.
    pub fn registers_from(&mut self, from: &State) {
        self.bp = from.bp;
        self.bp_mask = from.bp_mask;
        self.color_ra = from.color_ra;
        self.color_bg = from.color_bg;
        self.konst_ra = from.konst_ra;
        self.konst_bg = from.konst_bg;
        self.cp = from.cp;
        self.xf.clone_from(&from.xf);
        self.tmem.clone_from(&from.tmem);
        if self.hashing {
            self.start_hashing();
        }
        if self.tracking.get_mut().on {
            *self.tracking.get_mut() = Tracking::default();
            self.track_changes();
        }
    }

    /// Starts tracking changes for `take_delta`, the first delta holding all of the state.
    pub fn track_changes(&mut self) {
        let t = self.tracking.get_mut();
        t.on = true;
        t.xf = vec![0; XF_SIZE.div_ceil(64)];
        for reg in 0..256 {
            t.bp(reg);
            t.cp(reg);
        }
        for addr in 0..XF_SIZE {
            t.xf(addr);
        }
        t.bp_mask = true;
        t.tev = true;
        t.tmem.push((0, TMEM_SIZE as u32));
    }

    /// What changed since the last call, with `track_changes`.
    pub fn take_delta(&self) -> Delta {
        let mut delta = Delta::default();
        self.take_delta_into(&mut delta);
        delta
    }

    /// What changed since the last call, with `track_changes`, added to `into`: its lists
    /// appended to, and its TEV colors set if they changed.
    pub fn take_delta_into(&self, into: &mut Delta) {
        let mut t = self.tracking.borrow_mut();
        let t = &mut *t;
        for &r in &t.bp_list {
            t.bp[r as usize / 64] = 0;
        }
        for &r in &t.cp_list {
            t.cp[r as usize / 64] = 0;
        }
        for &a in &t.xf_list {
            t.xf[a as usize / 64] = 0;
        }
        into.bp
            .extend(t.bp_list.drain(..).map(|r| (r, self.bp[r as usize])));
        into.cp
            .extend(t.cp_list.drain(..).map(|r| (r, self.cp[r as usize])));
        into.xf
            .extend(t.xf_list.drain(..).map(|a| (a, self.xf[a as usize])));
        if std::mem::take(&mut t.bp_mask) {
            into.bp_mask = Some(self.bp_mask);
        }
        if std::mem::take(&mut t.tev) {
            into.tev = Some([self.color_ra, self.color_bg, self.konst_ra, self.konst_bg]);
        }
        for (at, len) in t.tmem.drain(..) {
            let start = into.tmem_bytes.len();
            into.tmem_bytes
                .extend_from_slice(&self.tmem[at as usize..(at + len) as usize]);
            into.tmem.push((at, start..into.tmem_bytes.len()));
        }
    }

    /// The pending one-shot BP register write mask (`0x00FF_FFFF` when unmasked).
    pub fn bp_mask(&self) -> u32 {
        self.bp_mask
    }

    /// Sets the pending one-shot BP register write mask (used when applying register deltas).
    pub fn set_bp_mask(&mut self, mask: u32) {
        self.bp_mask = mask;
    }

    /// Makes the changes in `delta`, as another state took them.
    pub fn apply(&mut self, delta: &Delta) {
        for &(reg, v) in &delta.bp {
            self.bp[reg as usize] = v;
        }
        if let Some(mask) = delta.bp_mask {
            self.bp_mask = mask;
        }
        for &(reg, v) in &delta.cp {
            self.cp[reg as usize] = v;
        }
        for &(addr, v) in &delta.xf {
            self.xf[addr as usize] = v;
        }
        if let Some([cra, cbg, kra, kbg]) = delta.tev {
            (self.color_ra, self.color_bg, self.konst_ra, self.konst_bg) = (cra, cbg, kra, kbg);
        }
        for (at, range) in &delta.tmem {
            let bytes = &delta.tmem_bytes[range.clone()];
            self.tmem[*at as usize..*at as usize + bytes.len()].copy_from_slice(bytes);
        }
    }

    fn set_tev_color(&mut self, reg: usize, new: u32) {
        let i = (reg - TEV_COLOR) / 2;
        let konst = new & (1 << 23) != 0;
        let field = new & 0x7F_F7FF;
        let slot = match (reg.is_multiple_of(2), konst) {
            (true, false) => &mut self.color_ra[i],
            (false, false) => &mut self.color_bg[i],
            (true, true) => &mut self.konst_ra[i],
            (false, true) => &mut self.konst_bg[i],
        };
        if *slot != field {
            *slot = field;
            self.tracking.get_mut().tev = true;
        }
    }

    fn write_bp(&mut self, value: u32, mem: &dyn Memory, out: &mut Vec<Produced>, digests: bool) {
        let reg = (value >> 24) as usize;
        let value = value & 0x00FF_FFFF;
        let old = self.bp[reg];
        let new = if reg == BP_MASK {
            value
        } else {
            (old & !self.bp_mask) | (value & self.bp_mask)
        };
        let old_mask = self.bp_mask;
        if reg != BP_MASK {
            self.bp_mask = 0x00FF_FFFF;
        } else {
            self.bp_mask = value;
        }
        if old_mask != self.bp_mask {
            let t = self.tracking.get_mut();
            if t.on {
                t.bp_mask = true;
            }
        }
        self.bp[reg] = new;
        let trig = trigger(reg);
        if old != new || trig {
            self.tracking.get_mut().bp(reg);
            if self.hashing && !trig {
                self.bp_hash.update(1, reg, old, new);
            }
        }
        match reg {
            SETDRAWDONE if new & 0xFF == 2 => out.push(Produced {
                event: Event::Finish,
                digest: None,
            }),
            PE_TOKEN | PE_TOKEN_INT => out.push(Produced {
                event: Event::Token {
                    token: new as u16,
                    interrupt: reg == PE_TOKEN_INT,
                },
                digest: None,
            }),
            TRIGGER_EFB_COPY => {
                mem.copy(self, new);
                let digest = digests.then(|| self.copy_digest(new));
                out.push(Produced {
                    event: Event::Copy(new),
                    digest,
                });
            }
            LOADTLUT1 => self.load_tlut(mem),
            0xE0..=0xE7 => self.set_tev_color(reg, new),
            _ => {}
        }
    }

    /// A palette load: lines of 32 bytes from memory into texture memory.
    fn load_tlut(&mut self, mem: &dyn Memory) {
        let src = (self.bp[LOADTLUT0] & 0x001F_FFFF) << 5;
        let dest = ((self.bp[LOADTLUT1] & 0x3FF) << 9) as usize;
        let len = (bits(self.bp[LOADTLUT1], 10, 11) * 32) as usize;
        let end = (dest + len).min(TMEM_SIZE);
        if dest < end {
            mem.read(src, &mut self.tmem[dest..end]);
            let t = self.tracking.get_mut();
            if t.on {
                t.tmem.push((dest as u32, (end - dest) as u32));
            }
        }
    }

    fn write_cp(&mut self, reg: u8, value: u32) {
        let slot = &mut self.cp[reg as usize];
        let old = *slot;
        if old == value {
            return;
        }
        *slot = value;
        self.tracking.get_mut().cp(reg as usize);
        if self.hashing {
            self.cp_hash.update(2, reg as usize, old, value);
        }
    }

    fn write_xf(&mut self, addr: usize, value: u32) {
        if addr < XF_SIZE {
            let slot = &mut self.xf[addr];
            let old = *slot;
            if old == value {
                return;
            }
            *slot = value;
            self.tracking.get_mut().xf(addr);
            if self.hashing {
                self.xf_hash.update(3, addr, old, value);
            }
        }
    }

    /// Feeds bytes from the FIFO and runs every command they complete, appending what they
    /// produce to `out`, digested if `digests`.
    pub fn feed(&mut self, mem: &dyn Memory, data: &[u8], out: &mut Vec<Produced>, digests: bool) {
        if self.buf.is_empty() {
            let used = self.run(mem, data, out, digests);
            if used < data.len() {
                self.buf.extend_from_slice(&data[used..]);
            }
            return;
        }
        self.buf.extend_from_slice(data);
        let mut buf = std::mem::take(&mut self.buf);
        let used = self.run(mem, &buf, out, digests);
        buf.drain(..used);
        self.buf = buf;
    }

    /// Runs the complete commands at the start of `data`; returns the bytes they used.
    pub fn run(
        &mut self,
        mem: &dyn Memory,
        data: &[u8],
        out: &mut Vec<Produced>,
        digests: bool,
    ) -> usize {
        if self.depth == 0 && !self.in_records {
            self.list_bytes = 0;
        }
        if digests && !self.hashing {
            self.start_hashing();
        }
        let mut at = 0;
        while at < data.len() {
            let rest = &data[at..];
            let op = rest[0];
            let len = match op {
                0x00 | 0x44 | 0x48 => 1,
                0x08 => {
                    if rest.len() < 6 {
                        break;
                    }
                    self.write_cp(rest[1], be32(&rest[2..]));
                    6
                }
                0x10 => {
                    if rest.len() < 5 {
                        break;
                    }
                    let head = be32(&rest[1..]);
                    let count = bits(head, 16, 4) as usize + 1;
                    if rest.len() < 5 + 4 * count {
                        break;
                    }
                    let addr = (head & 0xFFFF) as usize;
                    for i in 0..count {
                        self.write_xf(addr + i, be32(&rest[5 + 4 * i..]));
                    }
                    5 + 4 * count
                }
                0x20 | 0x28 | 0x30 | 0x38 => {
                    if rest.len() < 5 {
                        break;
                    }
                    self.indexed_xf_load(op, be32(&rest[1..]), mem);
                    5
                }
                0x40 => {
                    if rest.len() < 9 {
                        break;
                    }
                    let (addr, size) = (be32(&rest[1..]) & 0x03FF_FFFF, be32(&rest[5..]));
                    self.charge_display_list(addr, size);
                    if !digests && mem.draws() && mem.call(self, addr, size) {
                        if self.depth == 0 {
                            mem.command(&rest[..9]);
                        }
                        at += 9;
                        continue;
                    }
                    self.run_list_charged(mem, addr, size, out, digests);
                    9
                }
                0x61 => {
                    if rest.len() < 5 {
                        break;
                    }
                    self.write_bp(be32(&rest[1..]), mem, out, digests);
                    5
                }
                0x80..=0xBF => {
                    if rest.len() < 3 {
                        break;
                    }
                    let vat = usize::from(op & 7);
                    let count = u16::from_be_bytes([rest[1], rest[2]]);
                    let layout = self.layouts.get(&self.cp, vat);
                    let len = 3 + (u32::from(count) * vertex::stream_size(layout)) as usize;
                    if rest.len() < len {
                        break;
                    }
                    self.primitive(mem, op, count, &rest[3..len], out, digests);
                    len
                }
                _ => panic!(
                    "unknown GX command {op:#04X}; next bytes {:02X?}",
                    &rest[..rest.len().min(16)]
                ),
            };
            if self.depth == 0 {
                mem.command(&rest[..len]);
            }
            at += len;
        }
        at
    }

    /// A primitive (opcode `op`, `count` vertices, `stream` their bytes as the stream has them)
    /// handed to a host that draws, with its vertices fetched where it asks.
    fn primitive(
        &mut self,
        mem: &dyn Memory,
        op: u8,
        count: u16,
        stream: &[u8],
        out: &mut Vec<Produced>,
        digests: bool,
    ) {
        let mut layouts = std::mem::take(&mut self.layouts);
        let layout = layouts.get(&self.cp, usize::from(op & 7));
        let draws = mem.draws();
        let fetched = digests || (draws && mem.fetches());
        // The vertices fetched, in a buffer kept from draw to draw.
        let mut bytes = std::mem::take(&mut self.fetched);
        bytes.clear();
        if fetched {
            vertex::fetch(&self.cp, layout, u32::from(count), stream, mem, &mut bytes);
        }
        if draws {
            let draw = Draw {
                primitive: op & 0xF8,
                vat: op & 7,
                count,
                layout,
                data: if fetched { &bytes } else { stream },
                fetched,
            };
            mem.draw(self, &draw);
        }
        let digest = digests.then(|| self.draw_digest(op, &bytes, mem));
        self.fetched = bytes;
        self.layouts = layouts;
        out.push(Produced {
            event: Event::Draw {
                primitive: op & 0xF8,
                vat: op & 7,
                count,
            },
            digest,
        });
    }

    /// Validates display-list nesting depth, single-list size, and cumulative per-batch bytes
    /// before dispatching to either a cached host call (`Memory::call*`) or `run_list_charged`.
    pub(crate) fn charge_display_list(&mut self, addr: u32, size: u32) {
        assert!(
            self.depth < MAX_DISPLAY_LIST_DEPTH,
            "display list nesting at {addr:#010X} exceeded limit ({MAX_DISPLAY_LIST_DEPTH})"
        );
        assert!(
            size <= MAX_DISPLAY_LIST_SIZE,
            "display list at {addr:#010X} size {size} exceeded limit ({MAX_DISPLAY_LIST_SIZE})"
        );
        self.list_bytes = self.list_bytes.saturating_add(size as usize);
        assert!(
            self.list_bytes <= MAX_DISPLAY_LIST_BYTES_PER_RUN,
            "cumulative display list bytes ({}) exceeded limit ({MAX_DISPLAY_LIST_BYTES_PER_RUN})",
            self.list_bytes
        );
    }

    /// Runs the already-validated display list of `size` bytes at `addr` as the stream's commands.
    pub(crate) fn run_list_charged(
        &mut self,
        mem: &dyn Memory,
        addr: u32,
        size: u32,
        out: &mut Vec<Produced>,
        digests: bool,
    ) {
        // The list where the host holds it, else read out into a reusable scratch buffer.
        let mut owned_scratch = None;
        let list = match mem.view(addr, size as usize) {
            Some(list) => list,
            None => {
                let mut list = std::mem::take(&mut self.list_scratch);
                list.resize(size as usize, 0);
                mem.read(addr, &mut list);
                owned_scratch = Some(list);
                owned_scratch.as_deref().unwrap()
            }
        };
        // A display list holds whole commands; the FIFO's parse state is untouched.
        // Restore depth, FIFO buffer, and list scratch via a drop guard so a caught panic never
        // wedges `depth` or drops the reusable buffer.
        struct ListGuard<'a> {
            state: &'a mut State,
            saved: Vec<u8>,
        }
        impl Drop for ListGuard<'_> {
            fn drop(&mut self) {
                self.state.depth -= 1;
                self.state.buf = std::mem::take(&mut self.saved);
            }
        }
        let saved = std::mem::take(&mut self.buf);
        self.depth += 1;
        let guard = ListGuard { state: self, saved };
        let used = guard.state.run(mem, list, out, digests);
        drop(guard);
        assert!(
            list[used..].iter().all(|&b| b == 0),
            "display list at {addr:#010X} ends in the middle of a command"
        );
        if let Some(scratch) = owned_scratch
            && scratch.capacity() >= self.list_scratch.capacity()
        {
            self.list_scratch = scratch;
        }
    }

    /// `LOAD_INDX_A`-`D`: XF words from arrays 12-15, as a matrix load by index.
    fn indexed_xf_load(&mut self, op: u8, value: u32, mem: &dyn Memory) {
        let array = vertex::ARRAY_XF_A + usize::from((op - 0x20) / 8);
        let addr = (value & 0xFFF) as usize;
        let count = bits(value, 12, 4) as usize + 1;
        let index = value >> 16;
        let base = self.cp[vertex::ARRAY_BASE as usize + array] & 0x03FF_FFFF;
        let stride = self.cp[vertex::ARRAY_STRIDE as usize + array] & 0xFF;
        let mut words = [0u8; 4 * 16];
        let words = &mut words[..4 * count];
        mem.read(base + index * stride, words);
        for i in 0..count {
            self.write_xf(addr + i, be32(&words[4 * i..]));
        }
    }

    /// The texture maps the active direct and indirect stages sample.
    pub fn textures_used(&self) -> Vec<usize> {
        let stages = bits(self.bp[GENMODE], 10, 4) as usize + 1;
        let mut maps = Vec::new();
        for s in 0..stages {
            let order = self.bp[TREF + s / 2] >> (12 * (s % 2) as u32);
            if bits(order, 6, 1) != 0 {
                let map = bits(order, 0, 3) as usize;
                if !maps.contains(&map) {
                    maps.push(map);
                }
            }
        }
        let ind_stages = (bits(self.bp[GENMODE], 16, 3) as usize).min(4);
        let iref = self.bp[0x27];
        for s in 0..ind_stages {
            let map = bits(iref, (6 * s) as u32, 3) as usize;
            if !maps.contains(&map) {
                maps.push(map);
            }
        }
        maps
    }

    fn tev_digest(&self) -> u64 {
        let usage = tev::usage(&self.bp);
        let mut h = FNV_OFFSET;
        for i in 0..4 {
            let (ra, bg) = tev::masked(self.color_ra[i], self.color_bg[i], usage.color[i]);
            let (kra, kbg) = tev::masked(self.konst_ra[i], self.konst_bg[i], usage.konst[i]);
            for v in [ra, bg, kra, kbg] {
                h = fnv(h, &v.to_le_bytes());
            }
        }
        h
    }

    fn textures_digest(&mut self, mem: &dyn Memory) -> u64 {
        let mut h = FNV_OFFSET;
        for map in self.textures_used() {
            let image = Image::of(&self.bp, map);
            let len = image.size() as usize;
            if let Some(view) = mem.view(image.address, len) {
                h = fnv(h, view);
            } else {
                self.tex_scratch.resize(len, 0);
                mem.read(image.address, &mut self.tex_scratch);
                h = fnv(h, &self.tex_scratch);
            }
            if let Some(entries) = texture::palette_entries(image.format) {
                let tlut = self.bp[texture::reg(texture::SETTLUT, map)];
                let at = ((tlut & 0x3FF) << 9) as usize;
                let end = (at + 2 * entries as usize).min(TMEM_SIZE);
                h = fnv(h, &self.tmem[at..end]);
                // The palette's format: IA8, RGB565 or RGB5A3.
                h = fnv(h, &[bits(tlut, 10, 2) as u8]);
            }
        }
        h
    }

    fn draw_digest(&mut self, op: u8, vertices: &[u8], mem: &dyn Memory) -> Digest {
        Digest {
            bp: self.bp_hash.0,
            cp: self.cp_hash.0,
            xf: self.xf_hash.0,
            tev: self.tev_digest(),
            vertices: fnv(fnv(FNV_OFFSET, &[op]), vertices),
            textures: self.textures_digest(mem),
        }
    }

    fn copy_digest(&self, value: u32) -> Digest {
        // The copy's own registers: source rectangle, destination, stride, scale, clear
        // values, filters, and the trigger.
        let regs = [
            0x01, 0x02, 0x03, 0x04, 0x49, 0x4A, 0x4B, 0x4D, 0x4E, 0x4F, 0x50, 0x51, 0x53, 0x54,
        ];
        let mut h = FNV_OFFSET;
        for r in regs {
            h = fnv(h, &self.bp[r].to_le_bytes());
        }
        Digest {
            bp: self.bp_hash.0,
            cp: 0,
            xf: 0,
            tev: 0,
            vertices: fnv(h, &value.to_le_bytes()),
            textures: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoMemory;

    impl Memory for NoMemory {
        fn read(&self, _phys: u32, out: &mut [u8]) {
            out.fill(0);
        }
    }

    /// CP, XF and BP writes (BP masks and triggers among them), as FIFO commands.
    fn writes(seed: u64) -> Vec<u8> {
        let mut x = seed;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 16) as u32
        };
        let mut fifo = Vec::new();
        for _ in 0..3000 {
            match next() % 3 {
                0 => {
                    fifo.push(0x08);
                    fifo.push(next() as u8);
                    fifo.extend(next().to_be_bytes());
                }
                1 => {
                    let count = next() % 16;
                    fifo.push(0x10);
                    fifo.extend(((count << 16) | (next() % XF_SIZE as u32)).to_be_bytes());
                    for _ in 0..=count {
                        fifo.extend(next().to_be_bytes());
                    }
                }
                _ => {
                    // Not the copy trigger or a palette load, which reach memory.
                    let reg = match next() as u8 {
                        0x52 | 0x64 | 0x65 => 0xFE,
                        r => r,
                    };
                    fifo.push(0x61);
                    fifo.extend((u32::from(reg) << 24 | next() & 0xFF_FFFF).to_be_bytes());
                }
            }
        }
        fifo
    }

    /// A palette load takes its source from LOADTLUT0's low 21 bits alone. `GXInitTlutObj`
    /// leaves bits 21 to 23 as its caller's stack held them, and the console sends all eight
    /// values there; melee-render sends 0, which is right only while nothing reads them
    /// (docs/melee-bugs.md, "A palette load's address goes out with bits from the stack").
    #[test]
    fn palette_loads_ignore_the_bits_above_the_address() {
        struct Palettes(std::cell::RefCell<Vec<u32>>);
        impl Memory for Palettes {
            fn read(&self, phys: u32, out: &mut [u8]) {
                self.0.borrow_mut().push(phys);
                for (i, b) in out.iter_mut().enumerate() {
                    *b = (phys as usize + i) as u8 ^ (phys >> 8) as u8;
                }
            }
        }
        let load = |high: u32| {
            let mem = Palettes(Default::default());
            let mut state = State::new();
            let mut fifo = Vec::new();
            // A 256-entry palette (16 lines) at 0x00D46A60 into the first palette region.
            for reg in [
                (LOADTLUT0 as u32) << 24 | high << 21 | 0x00D4_6A60 >> 5,
                (LOADTLUT1 as u32) << 24 | 16 << 10 | 0x200,
            ] {
                fifo.push(0x61);
                fifo.extend(reg.to_be_bytes());
            }
            state.feed(&mem, &fifo, &mut Vec::new(), false);
            (mem.0.into_inner(), state.tmem[0x4_0000..0x4_0200].to_vec())
        };
        let clear = load(0);
        assert_eq!(clear.0, [0x00D4_6A60]);
        assert!(clear.1.iter().any(|&b| b != 0));
        for high in 1..8 {
            assert_eq!(load(high), clear, "bits 21 to 23 = {high}");
        }
    }

    /// The registers' hashes a state starts keeping when a run first asks for digests are those
    /// it would have kept from the start.
    #[test]
    fn hashes_kept_late_are_those_kept_from_the_start() {
        for seed in 1..20 {
            let fifo = writes(0x9E37_79B9_7F4A_7C15 ^ seed);
            let (mut early, mut late) = (State::new(), State::new());
            let mut out = Vec::new();
            early.feed(&NoMemory, &[], &mut out, true);
            early.feed(&NoMemory, &fifo, &mut out, true);
            late.feed(&NoMemory, &fifo, &mut out, false);
            assert!(!late.hashing);
            late.feed(&NoMemory, &[], &mut out, true);
            let hashes = |s: &State| (s.bp_hash.0, s.cp_hash.0, s.xf_hash.0);
            assert_eq!(hashes(&early), hashes(&late), "seed {seed}");
        }
    }

    /// No-op BP, CP, XF, and TEV-color writes leave `Tracking` clean while real value changes,
    /// trigger registers, and `BP_MASK` resets still fire identically.
    #[test]
    fn noop_register_writes_leave_tracking_clean() {
        let mut s = State::new();
        s.track_changes();
        let _ = s.take_delta(); // drain initial full-state delta

        let mut fifo = Vec::new();
        let push_bp = |fifo: &mut Vec<u8>, reg: u8, val: u32| {
            fifo.push(0x61);
            fifo.extend(((u32::from(reg) << 24) | (val & 0xFF_FFFF)).to_be_bytes());
        };
        let push_cp = |fifo: &mut Vec<u8>, reg: u8, val: u32| {
            fifo.push(0x08);
            fifo.push(reg);
            fifo.extend(val.to_be_bytes());
        };
        let push_xf = |fifo: &mut Vec<u8>, addr: u16, val: u32| {
            fifo.push(0x10);
            fifo.extend(0u16.to_be_bytes()); // 1 word (count - 1 = 0)
            fifo.extend(addr.to_be_bytes());
            fifo.extend(val.to_be_bytes());
        };

        // Initial real writes mark BP, CP, XF, and TEV dirty.
        push_bp(&mut fifo, 0x40, 0x0000_0017);
        push_cp(&mut fifo, 0x50, 0x0000_1234);
        push_xf(&mut fifo, 0x1005, 0xDEAD_BEEF);
        push_bp(&mut fifo, TEV_COLOR as u8, 0x0000_0123);
        let mut out = Vec::new();
        s.feed(&NoMemory, &fifo, &mut out, false);
        let d1 = s.take_delta();
        assert_eq!(d1.bp, [(0x40, 0x17), (TEV_COLOR as u8, 0x123)]);
        assert_eq!(d1.cp, [(0x50, 0x1234)]);
        assert_eq!(d1.xf, [(0x1005, 0xDEAD_BEEF)]);
        assert!(d1.tev.is_some());

        // Identical writes to BP, CP, XF leave delta completely empty.
        fifo.clear();
        push_bp(&mut fifo, 0x40, 0x0000_0017);
        push_cp(&mut fifo, 0x50, 0x0000_1234);
        push_xf(&mut fifo, 0x1005, 0xDEAD_BEEF);
        s.feed(&NoMemory, &fifo, &mut out, false);
        let d2 = s.take_delta();
        assert!(
            d2.bp.is_empty(),
            "no-op BP write dirtied delta: {:?}",
            d2.bp
        );
        assert!(
            d2.cp.is_empty(),
            "no-op CP write dirtied delta: {:?}",
            d2.cp
        );
        assert!(
            d2.xf.is_empty(),
            "no-op XF write dirtied delta: {:?}",
            d2.xf
        );
        assert!(d2.tev.is_none());

        // Identical TEV color write leaves `tev` clean.
        fifo.clear();
        push_bp(&mut fifo, TEV_COLOR as u8, 0x0000_0123);
        s.feed(&NoMemory, &fifo, &mut out, false);
        let d3 = s.take_delta();
        assert!(
            d3.tev.is_none(),
            "no-op TEV color write should not dirty tev"
        );

        // Trigger register with identical value still fires events and marks BP dirty, and
        // BP_MASK resets even on a no-op write to the masked register.
        fifo.clear();
        push_bp(&mut fifo, BP_MASK as u8, 0x0000_00FF);
        push_bp(&mut fifo, 0x40, 0x00FF_0017); // masked to low byte 0x17 == old -> no-op, must still reset bp_mask!
        push_bp(&mut fifo, 0x40, 0x0001_0017); // must apply full 24 bits now that bp_mask reset
        push_bp(&mut fifo, PE_TOKEN as u8, 0x0000_0000); // trigger with old == new == 0
        out.clear();
        s.feed(&NoMemory, &fifo, &mut out, false);
        assert_eq!(s.bp[0x40], 0x0001_0017, "BP_MASK failed to reset on no-op");
        assert!(
            out.iter()
                .any(|p| matches!(p.event, Event::Token { token: 0, .. })),
            "trigger register failed to fire when old == new"
        );
        let d4 = s.take_delta();
        assert!(d4.bp.contains(&(0x40, 0x0001_0017)));
        assert!(d4.bp.contains(&(PE_TOKEN as u8, 0)));
    }

    #[test]
    fn textures_used_includes_active_indirect_stages_and_feed_matches_split_chunks() {
        let mut s = State::new();
        // 1 direct TEV stage sampling map 1; 2 indirect stages sampling maps 0 and 1 (deduped).
        s.bp[GENMODE] = 2 << 16; // nind = 2, ntev = 0 (1 direct stage)
        s.bp[TREF] = (1 << 6) | 1; // stage 0 enabled, map 1
        s.bp[0x27] = 1 << 6; // ind0 -> map 0, ind1 -> map 1
        assert_eq!(s.textures_used(), vec![1, 0]);

        // Zero-copy direct `feed` produces the exact same state as byte-by-byte split chunks.
        let mut fifo = Vec::new();
        let push_bp = |dst: &mut Vec<u8>, reg: u8, val: u32| {
            dst.push(0x61);
            dst.extend_from_slice(&((u32::from(reg) << 24) | (val & 0x00FF_FFFF)).to_be_bytes());
        };
        push_bp(&mut fifo, 0x00, 0x0001_0400);
        push_bp(&mut fifo, 0x27, 0x0000_0040);
        push_bp(&mut fifo, 0x40, 0x0012_3456);
        let mut whole = State::new();
        let mut split = State::new();
        let (mut out_w, mut out_s) = (Vec::new(), Vec::new());
        whole.feed(&NoMemory, &fifo, &mut out_w, false);
        for chunk in fifo.chunks(2) {
            split.feed(&NoMemory, chunk, &mut out_s, false);
        }
        assert_eq!(whole.bp[0x00], split.bp[0x00]);
        assert_eq!(whole.bp[0x27], split.bp[0x27]);
        assert_eq!(whole.bp[0x40], split.bp[0x40]);
    }

    #[test]
    #[should_panic(expected = "display list nesting")]
    fn cyclic_display_list_hits_depth_limit() {
        struct SelfLoop([u8; 9]);
        impl Memory for SelfLoop {
            fn read(&self, _addr: u32, dst: &mut [u8]) {
                dst.copy_from_slice(&self.0[..dst.len()]);
            }
            fn view(&self, _addr: u32, len: usize) -> Option<&[u8]> {
                (len <= self.0.len()).then(|| &self.0[..len])
            }
        }
        // CALL_DL at 0x0000_0100, size 9 -> calls itself recursively.
        let mut call = [0u8; 9];
        call[0] = 0x40;
        call[1..5].copy_from_slice(&0x0000_0100u32.to_be_bytes());
        call[5..9].copy_from_slice(&9u32.to_be_bytes());
        let mem = SelfLoop(call);
        let mut s = State::new();
        let mut out = Vec::new();
        s.feed(&mem, &call, &mut out, false);
    }

    #[test]
    #[should_panic(expected = "exceeded limit")]
    fn oversized_display_list_is_rejected_before_allocation() {
        let mut call = [0u8; 9];
        call[0] = 0x40;
        call[1..5].copy_from_slice(&0x0000_0100u32.to_be_bytes());
        call[5..9].copy_from_slice(&(MAX_DISPLAY_LIST_SIZE + 32).to_be_bytes());
        let mut s = State::new();
        let mut out = Vec::new();
        s.feed(&NoMemory, &call, &mut out, false);
    }

    #[test]
    fn textures_digest_matches_between_view_and_read_fallback() {
        struct Mem {
            data: Vec<u8>,
            allow_view: bool,
        }
        impl Memory for Mem {
            fn read(&self, addr: u32, dst: &mut [u8]) {
                let start = addr as usize;
                dst.copy_from_slice(&self.data[start..start + dst.len()]);
            }
            fn view(&self, addr: u32, len: usize) -> Option<&[u8]> {
                self.allow_view
                    .then(|| &self.data[addr as usize..addr as usize + len])
            }
        }
        let mut data = vec![0u8; 4096];
        for (i, b) in data.iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(31).wrapping_add(7);
        }
        let make_state = || {
            let mut s = State::new();
            s.bp[GENMODE] = 0; // 1 TEV stage
            s.bp[TREF] = 1 << 6; // stage 0 enabled, map 0
            // 8x8 RGBA8 (format 6 -> 256 bytes) at address 0x20 (>>5 = 1).
            s.bp[texture::reg(texture::SETIMAGE0, 0)] = (6 << 20) | (7 << 10) | 7;
            s.bp[texture::reg(texture::SETIMAGE3, 0)] = 1;
            s
        };
        let mut s_view = make_state();
        let mut s_read = make_state();
        let d_view = s_view.textures_digest(&Mem {
            data: data.clone(),
            allow_view: true,
        });
        let d_read = s_read.textures_digest(&Mem {
            data,
            allow_view: false,
        });
        assert_eq!(d_view, d_read);
        assert!(
            s_view.tex_scratch.is_empty(),
            "view path must avoid scratch allocation"
        );
        assert!(!s_read.tex_scratch.is_empty());
    }

    #[test]
    fn delta_preserves_pending_one_shot_bp_mask() {
        let bp_cmd = |reg: u8, val: u32| -> [u8; 5] {
            let word = (u32::from(reg) << 24) | (val & 0x00FF_FFFF);
            let b = word.to_be_bytes();
            [0x61, b[0], b[1], b[2], b[3]]
        };
        let mut src = State::new();
        src.track_changes();
        let mut dst = State::new();
        let mut out = Vec::new();

        // Set initial register 0x41 to 0xAA_BBCC and transfer.
        src.feed(&NoMemory, &bp_cmd(0x41, 0x00AA_BBCC), &mut out, false);
        dst.apply(&src.take_delta());

        // Write BP_MASK = 0x0000_00FF and transfer delta BEFORE the masked write.
        src.feed(
            &NoMemory,
            &bp_cmd(BP_MASK as u8, 0x0000_00FF),
            &mut out,
            false,
        );
        let d_mask = src.take_delta();
        assert_eq!(d_mask.bp_mask, Some(0x0000_00FF));
        dst.apply(&d_mask);

        // Now feed identical masked BP write to both states; both must update only low 8 bits
        // and reset the one-shot mask afterward.
        let masked = bp_cmd(0x41, 0x0011_2233);
        src.feed(&NoMemory, &masked, &mut out, false);
        dst.feed(&NoMemory, &masked, &mut out, false);
        assert_eq!(src.bp[0x41], 0x00AA_BB33);
        assert_eq!(dst.bp[0x41], src.bp[0x41]);

        // Subsequent unmasked write must replace all 24 bits on both.
        let follow = bp_cmd(0x41, 0x0044_5566);
        src.feed(&NoMemory, &follow, &mut out, false);
        dst.feed(&NoMemory, &follow, &mut out, false);
        assert_eq!(src.bp[0x41], 0x0044_5566);
        assert_eq!(dst.bp[0x41], src.bp[0x41]);
    }
}
