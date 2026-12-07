//! The DSP's side of each audio frame: the frame's parameter blocks, studio and command list
//! in a small stand-in for main memory, run through the AX microcode (`melee_ax`) over
//! an ARAM image the mixer keeps from the simulation's log, and the aux effects the CPU runs
//! on the buses the DSP hands back.

use std::sync::Arc;

use melee_data::archive::Archives;
use melee_sim::audio::Audio;
use melee_sim::audio::ax::{PB_WORDS, VOICES, sync};
use melee_sim::audio::bank::SfxGroup;
use melee_sim::audio::mix::{AramSource, AramWrite, List, MixFrame, MixLog};

use crate::fx::{BootMemory, Effect};

/// Stereo samples a frame plays (5 ms at 32 kHz).
pub const FRAME_SAMPLES: usize = 160;
/// Stereo samples over which a rollback seam smoothly decays any waveform step discontinuity
/// (3.0 ms at 32 kHz, raised cosine). Zero samples are modified when the rollback did not alter
/// the boundary sample.
pub const ROLLBACK_FADE_SAMPLES: usize = 96;
/// ARAM's size.
const ARAM_SIZE: usize = 16 << 20;
/// ARAM's pages ([`Aram`]): 64 KiB.
const PAGE_BITS: usize = 16;
const PAGE: usize = 1 << PAGE_BITS;
/// A parameter block's size in memory.
const PB_BYTES: u32 = 2 * PB_WORDS as u32;

// The stand-in's own buffers, at physical addresses past anything the game's blocks name.
const SCRATCH: u32 = 0x0170_0000;
const LIST: u32 = SCRATCH;
const STUDIO: u32 = SCRATCH + 0x300;
const SBUFFER: u32 = SCRATCH + 0x400;
const OUTPUT: u32 = SCRATCH + 0x700;
/// `__AXBufferAuxA` and `B`: three buffers each of three buses.
const AUX_A: u32 = SCRATCH + 0x1000;
const AUX_B: u32 = SCRATCH + 0x2800;
const AUX_BYTES: u32 = 3 * FRAME_SAMPLES as u32 * 4;
const SCRATCH_SIZE: usize = 0x4000;

// Parameter block words (the early microcode's layout).
const STATE: usize = 7;
const DPOP: usize = 41;
const PRED_SCALE: usize = 80;
const YN2: usize = 82;
const SRC_LAST: usize = 86;
/// The words after `AXPBADPCMLOOP`, where the microcode counts a stream's loops.
const PAD: usize = 93;
/// `AXPBVE`: the volume envelope, its current volume and its delta a sample.
const VE: usize = 50;

/// The music stream's ARAM, which the boot's audio setup gives it alone (`game::boot`, from
/// `HSD_Synth_804D7780` and `804D7784`): its ring of three boxes and the silence its last box
/// loops to, in bytes.
const STREAM_BOXES: u32 = 0x3_0000;
const STREAM_SILENCE: u32 = 0x500;

/// The music's voices in a frame and the gain they play at (`Mixer::set_music`): the voices
/// whose block reads the stream's ARAM, as sample (nibble) addresses.
#[derive(Clone, Copy, Debug)]
struct Music {
    boxes: (u32, u32),
    silence: (u32, u32),
    gain: f32,
}

impl Music {
    /// The music's place from the stream's state, read only; none at full volume (the mix
    /// then touches nothing) or before the boot gave the stream its ARAM.
    fn of(stream: &melee_sim::audio::synth::Stream, gain: f32) -> Option<Music> {
        if gain >= 1.0 {
            return None;
        }
        Music::stream(stream).map(|m| Music { gain, ..m })
    }

    /// The stream's place at full volume, which the early starts leave alone; none before the
    /// boot gave the stream its ARAM.
    fn stream(stream: &melee_sim::audio::synth::Stream) -> Option<Music> {
        if stream.base == 0 {
            return None;
        }
        let base = stream.base.wrapping_mul(2);
        Some(Music {
            boxes: (base, base.wrapping_add(2 * STREAM_BOXES)),
            silence: (
                stream.silence,
                stream.silence.wrapping_add(2 * STREAM_SILENCE),
            ),
            gain: 1.0,
        })
    }

    /// Whether the block plays the music: its samples in the stream's boxes or its silence.
    fn plays(&self, pb: &melee_sim::audio::ax::Pb) -> bool {
        let at = pb.addr.current_address;
        let within = |(from, to): (u32, u32)| (from..to).contains(&at);
        within(self.boxes) || within(self.silence)
    }

    /// Scales the block's volume envelope, which the microcode applies to the samples before
    /// they reach any bus, so the voice's main and aux sends both scale.
    fn scale(&self, w: &mut [u16; PB_WORDS]) {
        for k in [VE, VE + 1] {
            w[k] = (f32::from(w[k] as i16) * self.gain).round() as i16 as u16;
        }
    }
}

/// ARAM's image, in pages a mixer shares with its copies until one of them writes to a page
/// ([`Mixer::clone`]): a replay viewer's keyframes each keep a mixer, and of its 16 MB only the
/// pages the music streams into and the banks loaded since change between them.
struct Aram {
    pages: Vec<Arc<Vec<u8>>>,
}

impl Clone for Aram {
    fn clone(&self) -> Self {
        Self {
            pages: self.pages.clone(),
        }
    }

    fn clone_from(&mut self, source: &Self) {
        self.pages.clone_from(&source.pages);
    }
}

impl Aram {
    /// ARAM zeroed, every page the same until written.
    fn new() -> Aram {
        let zero = Arc::new(vec![0; PAGE]);
        Aram {
            pages: vec![zero; ARAM_SIZE / PAGE],
        }
    }

    /// The byte at `addr` (wrapping at ARAM's end).
    #[inline]
    fn get(&self, addr: usize) -> u8 {
        let a = addr & (ARAM_SIZE - 1);
        self.pages[a >> PAGE_BITS][a & (PAGE - 1)]
    }

    /// The `n` bytes from `at` (within ARAM), page by page, made this image's own: `fill`
    /// gets each piece's offset from `at` and its bytes.
    fn write(&mut self, at: usize, n: usize, mut fill: impl FnMut(usize, &mut [u8])) {
        let mut done = 0;
        while done < n {
            let a = at + done;
            let off = a & (PAGE - 1);
            let len = (PAGE - off).min(n - done);
            let page = Arc::make_mut(&mut self.pages[a >> PAGE_BITS]);
            fill(done, &mut page[off..off + len]);
            done += len;
        }
    }

    /// Copies `buf.len()` bytes from `src` (wrapping at ARAM's end), one page slice at a time.
    fn read_into(&self, src: usize, buf: &mut [u8]) {
        let mut done = 0;
        while done < buf.len() {
            let a = (src + done) & (ARAM_SIZE - 1);
            let off = a & (PAGE - 1);
            let len = (PAGE - off).min(buf.len() - done);
            let page = &self.pages[a >> PAGE_BITS];
            buf[done..done + len].copy_from_slice(&page[off..off + len]);
            done += len;
        }
    }

    /// `n` bytes from `src` to `dest` (both within ARAM), as `copy_within` moves them.
    fn copy_within(&mut self, src: usize, dest: usize, n: usize) {
        if n == 0 || src == dest {
            return;
        }
        const STACK_BUF: usize = 0x4000;
        let mut stack = [0u8; STACK_BUF];
        if dest < src || dest >= src + n {
            // Non-overlapping or shifting down: copy forward chunk by chunk without heap allocs.
            let mut done = 0;
            while done < n {
                let len = (n - done).min(STACK_BUF);
                let chunk = &mut stack[..len];
                self.read_into(src + done, chunk);
                self.write(dest + done, len, |i, out| {
                    out.copy_from_slice(&chunk[i..i + out.len()])
                });
                done += len;
            }
        } else {
            // Overlapping upward move: copy backward from the end chunk by chunk.
            let mut rem = n;
            while rem > 0 {
                let len = rem.min(STACK_BUF);
                rem -= len;
                let chunk = &mut stack[..len];
                self.read_into(src + rem, chunk);
                self.write(dest + rem, len, |i, out| {
                    out.copy_from_slice(&chunk[i..i + out.len()])
                });
            }
        }
    }
}

/// Main memory as the DSP sees it: the parameter blocks and the stand-in's buffers; other
/// addresses read zero.
struct Mem {
    pb_base: u32,
    pbs: Vec<u8>,
    scratch: Vec<u8>,
}

impl Clone for Mem {
    fn clone(&self) -> Self {
        Self {
            pb_base: self.pb_base,
            pbs: self.pbs.clone(),
            scratch: self.scratch.clone(),
        }
    }

    fn clone_from(&mut self, source: &Self) {
        self.pb_base = source.pb_base;
        self.pbs.clone_from(&source.pbs);
        self.scratch.clone_from(&source.scratch);
    }
}

impl Mem {
    /// Which buffer holds `addr`, and where in it.
    fn locate(&self, addr: u32) -> Option<(bool, usize)> {
        let a = addr & 0x01FF_FFFF;
        if let Some(off) = a.checked_sub(self.pb_base)
            && (off as usize) < self.pbs.len()
        {
            return Some((true, off as usize));
        }
        a.checked_sub(SCRATCH)
            .filter(|&off| (off as usize) < SCRATCH_SIZE)
            .map(|off| (false, off as usize))
    }

    /// The buffer holding all of `len` bytes at `addr`, if one does.
    fn span(&self, addr: u32, len: usize) -> Option<(bool, usize)> {
        let (pbs, off) = self.locate(addr)?;
        let size = if pbs { self.pbs.len() } else { SCRATCH_SIZE };
        off.checked_add(len)
            .is_some_and(|end| end <= size)
            .then_some((pbs, off))
    }

    fn read(&self, addr: u32, out: &mut [u8]) {
        if let Some((pbs, off)) = self.span(addr, out.len()) {
            let buf = if pbs { &self.pbs } else { &self.scratch };
            out.copy_from_slice(&buf[off..off + out.len()]);
            return;
        }
        for (i, o) in out.iter_mut().enumerate() {
            *o = match self.locate(addr.wrapping_add(i as u32)) {
                Some((true, off)) => self.pbs[off],
                Some((false, off)) => self.scratch[off],
                None => 0,
            };
        }
    }

    fn write(&mut self, addr: u32, data: &[u8]) {
        if let Some((pbs, off)) = self.span(addr, data.len()) {
            let buf = if pbs {
                &mut self.pbs
            } else {
                &mut self.scratch
            };
            buf[off..off + data.len()].copy_from_slice(data);
            return;
        }
        for (i, &d) in data.iter().enumerate() {
            match self.locate(addr.wrapping_add(i as u32)) {
                Some((true, off)) => self.pbs[off] = d,
                Some((false, off)) => self.scratch[off] = d,
                None => {}
            }
        }
    }

    fn words(&self, addr: u32, out: &mut [u16]) {
        if let Some(bytes) = out.len().checked_mul(2)
            && let Some((pbs, off)) = self.span(addr, bytes)
        {
            let buf = if pbs { &self.pbs } else { &self.scratch };
            for (dst, &chunk) in out
                .iter_mut()
                .zip(buf[off..off + bytes].as_chunks::<2>().0.iter())
            {
                *dst = u16::from_be_bytes(chunk);
            }
            return;
        }
        let mut b = [0u8; 2];
        for (i, w) in out.iter_mut().enumerate() {
            self.read(addr + 2 * i as u32, &mut b);
            *w = u16::from_be_bytes(b);
        }
    }

    fn put_words(&mut self, addr: u32, w: &[u16]) {
        if let Some(bytes) = w.len().checked_mul(2)
            && let Some((pbs, off)) = self.span(addr, bytes)
        {
            let buf = if pbs {
                &mut self.pbs
            } else {
                &mut self.scratch
            };
            for (&v, chunk) in w
                .iter()
                .zip(buf[off..off + bytes].as_chunks_mut::<2>().0.iter_mut())
            {
                *chunk = v.to_be_bytes();
            }
            return;
        }
        for (i, v) in w.iter().enumerate() {
            self.write(addr + 2 * i as u32, &v.to_be_bytes());
        }
    }

    fn samples(&self, addr: u32, out: &mut [i32]) {
        if let Some(bytes) = out.len().checked_mul(4)
            && let Some((pbs, off)) = self.span(addr, bytes)
        {
            let buf = if pbs { &self.pbs } else { &self.scratch };
            for (dst, &chunk) in out
                .iter_mut()
                .zip(buf[off..off + bytes].as_chunks::<4>().0.iter())
            {
                *dst = i32::from_be_bytes(chunk);
            }
            return;
        }
        let mut b = [0u8; 4];
        for (i, s) in out.iter_mut().enumerate() {
            self.read(addr + 4 * i as u32, &mut b);
            *s = i32::from_be_bytes(b);
        }
    }

    fn put_samples(&mut self, addr: u32, s: &[i32]) {
        if let Some(bytes) = s.len().checked_mul(4)
            && let Some((pbs, off)) = self.span(addr, bytes)
        {
            let buf = if pbs {
                &mut self.pbs
            } else {
                &mut self.scratch
            };
            for (&v, chunk) in s
                .iter()
                .zip(buf[off..off + bytes].as_chunks_mut::<4>().0.iter_mut())
            {
                *chunk = v.to_be_bytes();
            }
            return;
        }
        for (i, v) in s.iter().enumerate() {
            self.write(addr + 4 * i as u32, &v.to_be_bytes());
        }
    }
}

/// The microcode's view of memory and ARAM.
struct Bus<'a> {
    mem: &'a mut Mem,
    aram: &'a Aram,
}

impl melee_ax::Bus for Bus<'_> {
    fn read(&self, addr: u32, out: &mut [u8]) {
        self.mem.read(addr, out);
    }

    fn write(&mut self, addr: u32, data: &[u8]) {
        self.mem.write(addr, data);
    }

    fn aram(&self, addr: u32) -> u8 {
        self.aram.get(addr as usize)
    }
}

/// What the mixer has seen go differently from the simulation, or couldn't do.
#[derive(Clone, Debug, Default)]
pub struct Stats {
    pub frames: u64,
    /// Voice frames where the simulation's block and the mixer's last output disagree in a
    /// word the simulation's DSP model keeps (positions, volumes, state), with no CPU write.
    pub drift: u64,
    /// ARAM writes from main memory, which the log doesn't carry.
    pub memory_writes: u64,
    /// ARAM writes from a disc file the device command queue doesn't have, and the files'
    /// entry numbers.
    pub missing_files: u64,
    pub missing: Vec<i32>,
    /// Frames where each aux effect had something to process.
    pub aux_active: [u64; 2],
    /// Voice frames scaled as the music's (`Mixer::set_music` under 1).
    pub music: u64,
    /// Sounds keyed on (a frame's sync setting a playing state), and those whose samples the
    /// mixer started a frame sooner (`Mixer::set_early`).
    pub starts: u64,
    pub early: u64,
    /// Voice frames played a frame ahead while playing, and those of them the CPU wrote to.
    pub ahead: u64,
    pub ahead_writes: u64,
    /// Rollback restores performed via [`Mixer::rollback_restore`], and audio frames caught up
    /// silently via [`Mixer::mix_silent`].
    pub rollbacks: u64,
    pub rollback_frames: u64,
}

/// Active raised-cosine difference-decay de-click across a rollback seam.
#[derive(Clone, Copy, Debug)]
struct RollbackSeam {
    /// Last stereo sample emitted to the listener before the rollback began, and the timeline
    /// frame count (`mixed_frames`) at which it was emitted.
    from: [i16; 2],
    from_frame: u64,
    /// Last `(mixed_frames, sample)` computed by the corrected timeline during silent catch-up
    /// (`mix_silent`), so an audio-identical rollback only skips the de-click when both timeline
    /// position and sample match `from`.
    caught_up_last: Option<(u64, [i16; 2])>,
    /// Per-channel step (`from - anchor`), computed lazily on the first emitted sample
    /// after rollback so silent ticks never consume the fade.
    diff: Option<[f32; 2]>,
    /// Samples of the fade applied so far (`0..ROLLBACK_FADE_SAMPLES`).
    pos: usize,
}

impl Stats {
    fn missing(&mut self, entrynum: i32) {
        self.missing_files += 1;
        if !self.missing.contains(&entrynum) {
            self.missing.push(entrynum);
        }
    }
}

/// Mixes the simulation's audio frames into samples. A clone is the mixer's state to go on
/// from as it stands (a replay viewer's keyframe, [`Mixer::restore`]), its ARAM shared page by
/// page until either writes.
pub struct Mixer {
    ax: melee_ax::Ax,
    aram: Aram,
    mem: Mem,
    /// The DSP's blocks as the last frame's mix left them.
    prev: Box<[[u16; PB_WORDS]; VOICES]>,
    have_prev: bool,
    /// `__AXSpbAL` to `__AXSpbABS`: the depop sums, main L, R, S, then aux A's, then B's.
    spb: [i32; 9],
    /// `__AXAuxDspWritePosition`: which of the three aux buffers the DSP writes; it reads
    /// the next, and the CPU processes the one after.
    aux_write: usize,
    effects: [Option<Effect>; 2],
    /// The sound banks' groups the boot left in ARAM, placed at the first mix.
    boot_groups: Vec<SfxGroup>,
    /// The music's gain (`set_music`): 1, the default, mixes it as the console does.
    music: f32,
    /// The voices whose envelope the last frame scaled as music, which the drift check
    /// leaves out of the comparison.
    scaled: u64,
    /// Whether a sound keyed on in a tick's later frame starts a frame sooner (`set_early`).
    early: bool,
    /// The voices playing a frame ahead of the simulation's blocks since their start moved,
    /// and those whose start the last frame took from this one.
    lead: u64,
    moved: u64,
    /// The simulation's `MixLog::pending_list()` after the last mixed frame, captured in clones so
    /// [`Mixer::rollback_restore`] restores exact command-list continuity.
    next_list: Option<List>,
    /// Number of AX frames mixed along this timeline (cloned and restored with snapshots).
    mixed_frames: u64,
    /// Last stereo sample emitted to an output buffer (`mix` / `mix_ready`), preserved across
    /// [`Mixer::rollback_restore`] to bridge waveform discontinuities without clicks.
    last_out: [i16; 2],
    /// Pending de-click fade armed by [`Mixer::rollback_restore`].
    seam: Option<RollbackSeam>,
    pub stats: Stats,
}

impl Clone for Mixer {
    fn clone(&self) -> Self {
        Self {
            ax: self.ax.clone(),
            aram: self.aram.clone(),
            mem: self.mem.clone(),
            prev: self.prev.clone(),
            have_prev: self.have_prev,
            spb: self.spb,
            aux_write: self.aux_write,
            effects: self.effects.clone(),
            boot_groups: self.boot_groups.clone(),
            music: self.music,
            scaled: self.scaled,
            early: self.early,
            lead: self.lead,
            moved: self.moved,
            next_list: self.next_list,
            mixed_frames: self.mixed_frames,
            last_out: self.last_out,
            seam: self.seam,
            stats: self.stats.clone(),
        }
    }

    /// Reuses existing heap allocations (ARAM page vector, DSP memory buffers, PB snapshot box,
    /// and aux reverb/delay lines) so `Mixer::restore` and `Mixer::rollback_restore` avoid
    /// ~170 KB of churn per restore.
    fn clone_from(&mut self, source: &Self) {
        self.ax.clone_from(&source.ax);
        self.aram.clone_from(&source.aram);
        self.mem.clone_from(&source.mem);
        *self.prev = *source.prev;
        self.have_prev = source.have_prev;
        self.spb = source.spb;
        self.aux_write = source.aux_write;
        for (dst, src) in self.effects.iter_mut().zip(&source.effects) {
            match (dst, src) {
                (Some(d), Some(s)) => d.clone_from(s),
                (dst, src) => *dst = src.clone(),
            }
        }
        self.boot_groups.clone_from(&source.boot_groups);
        self.music = source.music;
        self.scaled = source.scaled;
        self.early = source.early;
        self.lead = source.lead;
        self.moved = source.moved;
        self.next_list = source.next_list;
        self.mixed_frames = source.mixed_frames;
        self.last_out = source.last_out;
        self.seam = source.seam;
        self.stats.clone_from(&source.stats);
    }
}

impl Default for Mixer {
    fn default() -> Self {
        Self::new()
    }
}

impl Mixer {
    pub fn new() -> Mixer {
        Mixer {
            ax: melee_ax::Ax::new(melee_ax::CRC_EARLY, Some(melee_ax::coefs::table())),
            aram: Aram::new(),
            mem: Mem {
                pb_base: 0,
                pbs: Vec::new(),
                scratch: vec![0; SCRATCH_SIZE],
            },
            prev: Box::new([[0; PB_WORDS]; VOICES]),
            have_prev: false,
            spb: [0; 9],
            aux_write: 0,
            effects: [None, None],
            boot_groups: Vec::new(),
            music: 1.0,
            scaled: 0,
            early: false,
            lead: 0,
            moved: 0,
            next_list: None,
            mixed_frames: 0,
            last_out: [0, 0],
            seam: None,
            stats: Stats::default(),
        }
    }

    /// Plays the music stream's voices at `gain` (0 to 1) from the next mix: their volume
    /// envelope scaled in the copy of their blocks the microcode gets, so their main and aux
    /// sends both follow and the rest of the mix doesn't. At 1 nothing is touched, and the mix
    /// is the console's.
    pub fn set_music(&mut self, gain: f32) {
        self.music = gain.clamp(0.0, 1.0);
    }

    /// Starts a sound effect one frame (5 ms) sooner where it can, from the next mix: a voice
    /// the game keys on in a tick's later frame is known while the frame before it is mixed,
    /// so its samples start in that frame, and it plays a frame ahead of the simulation's
    /// block until a new sound set whole takes the voice. What the game changes in it later
    /// applies at the frame the game changes it. Off, the default, the mix is the console's.
    pub fn set_early(&mut self, on: bool) {
        self.early = on;
    }

    /// Turns the simulation's mix log on and starts from its audio state: the sound banks it
    /// has in ARAM and, from a boot state's memory when there is one, the AX library's mix
    /// state (depop sums, surround buffer, aux buffers and effects). Started before the boot's
    /// audio setup runs (`game::boot`), the mixer sees the whole boot instead: its ARAM
    /// writes, its frames, and the effects the driver sets up.
    pub fn start(&mut self, audio: &mut Audio, boot: Option<&BootMemory>) {
        audio.mix = Some(MixLog::default());
        self.boot_groups = audio.synth.banks.groups.iter().flatten().copied().collect();
        self.have_prev = false;
        (self.lead, self.moved) = (0, 0);
        self.next_list = None;
        self.mixed_frames = 0;
        self.last_out = [0, 0];
        self.seam = None;
        let Some(m) = boot else {
            return;
        };
        let sym = m.sym;
        for (i, name) in [
            "__AXSpbAL",
            "__AXSpbAR",
            "__AXSpbAS",
            "__AXSpbAAL",
            "__AXSpbAAR",
            "__AXSpbAAS",
            "__AXSpbABL",
            "__AXSpbABR",
            "__AXSpbABS",
        ]
        .iter()
        .enumerate()
        {
            self.spb[i] = m.u32(sym(name)) as i32;
        }
        let words = |addr: u32, n: usize| -> Vec<i32> {
            m.words(addr, n).into_iter().map(|w| w as i32).collect()
        };
        self.mem
            .put_samples(SBUFFER, &words(sym("__AXOutSBuffer"), FRAME_SAMPLES));
        self.mem
            .put_samples(AUX_A, &words(sym("__AXBufferAuxA"), 3 * 3 * FRAME_SAMPLES));
        self.mem
            .put_samples(AUX_B, &words(sym("__AXBufferAuxB"), 3 * 3 * FRAME_SAMPLES));
        self.aux_write = m.u32(sym("__AXAuxDspWritePosition")) as usize % 3;
        for (i, (cb, ctx)) in [
            ("__AXCallbackAuxA", "__AXContextAuxA"),
            ("__AXCallbackAuxB", "__AXContextAuxB"),
        ]
        .into_iter()
        .enumerate()
        {
            let callback = m.u32(sym(cb));
            self.effects[i] = (callback != 0)
                .then(|| Effect::from_memory(m, callback, m.u32(sym(ctx))))
                .flatten();
        }
    }

    /// Goes on from `kept`, a clone of this mixer made earlier (a replay's keyframe): every
    /// sample it mixes from then is the one this mixer mixed after the clone was made, given the
    /// same frames. Its statistics stay this mixer's, and the music's gain and the early starts
    /// as they're set.
    pub fn restore(&mut self, kept: &Mixer) {
        let (stats, music, early) = (std::mem::take(&mut self.stats), self.music, self.early);
        self.clone_from(kept);
        (self.stats, self.music, self.early) = (stats, music, early);
        self.last_out = [0, 0];
        self.seam = None;
    }

    /// Restores mixer state from `kept` for a rollback, resets `audio.mix` to `kept`'s saved
    /// command list (discarding any unmixed frames or ARAM writes from the abandoned timeline),
    /// and arms a click-free raised-cosine seam ([`ROLLBACK_FADE_SAMPLES`]) from the last stereo
    /// sample previously emitted to the listener.
    ///
    /// After restoring both simulation and mixer to tick `T0`, replay ticks `T0..T_now` calling
    /// [`Mixer::mix_silent`] after each replayed tick so ARAM, ADPCM predictors, depop sums, and
    /// aux effects catch up without emitting duplicate sound effects, then call [`Mixer::mix`] on
    /// the present tick `T_now` to emit smoothly bridged audio.
    pub fn rollback_restore(&mut self, kept: &Mixer, audio: &mut Audio) {
        let (from, from_frame) = match self.seam {
            Some(s) if s.pos == 0 => (s.from, s.from_frame),
            _ => (self.last_out, self.mixed_frames),
        };
        let active = self.have_prev || self.seam.is_some() || from != [0, 0];
        self.restore(kept);
        self.stats.rollbacks += 1;
        audio
            .mix
            .get_or_insert_with(MixLog::default)
            .reset_to(kept.next_list);
        let caught_up_last = (self.mixed_frames > 0).then(|| {
            let mut last = [0i32; 1];
            self.mem
                .samples(OUTPUT + ((FRAME_SAMPLES - 1) * 4) as u32, &mut last);
            (self.mixed_frames, [last[0] as i16, (last[0] >> 16) as i16])
        });
        self.last_out = from;
        self.seam = active.then_some(RollbackSeam {
            from,
            from_frame,
            caught_up_last,
            diff: None,
            pos: 0,
        });
    }

    /// Applies any armed rollback de-click seam in place across `slice`. When silent catch-up
    /// reached the exact sample previously emitted at the same timeline frame, clears the seam
    /// without altering a single sample.
    fn apply_seam(&mut self, slice: &mut [[i16; 2]]) {
        let Some(mut seam) = self.seam else {
            return;
        };
        if slice.is_empty() {
            return;
        }
        let diff = match seam.diff {
            Some(d) => d,
            None => {
                // If silent catch-up landed on the exact sample previously emitted at the same
                // timeline frame, the rollback did not change audio at the boundary — leave untouched.
                if seam.caught_up_last == Some((seam.from_frame, seam.from)) {
                    self.seam = None;
                    return;
                }
                let d = [
                    f32::from(seam.from[0]) - f32::from(slice[0][0]),
                    f32::from(seam.from[1]) - f32::from(slice[0][1]),
                ];
                if d[0] == 0.0 && d[1] == 0.0 {
                    self.seam = None;
                    return;
                }
                seam.diff = Some(d);
                d
            }
        };
        let n = ROLLBACK_FADE_SAMPLES;
        for sample in slice.iter_mut() {
            if seam.pos >= n {
                break;
            }
            let t = seam.pos as f32 / n as f32;
            let w = 0.5 * (1.0 + (std::f32::consts::PI * t).cos());
            for c in 0..2 {
                let v = (f32::from(sample[c]) + diff[c] * w)
                    .round()
                    .clamp(f32::from(i16::MIN), f32::from(i16::MAX));
                sample[c] = v as i16;
            }
            seam.pos += 1;
        }
        self.seam = (seam.pos < n).then_some(seam);
    }

    /// About the bytes a clone of this mixer holds beside ARAM's pages ([`Mixer::pages`]): the
    /// memory's stand-in, the blocks and the effects' delay lines.
    pub fn bytes_beside_aram(&self) -> usize {
        let effects: usize = self.effects.iter().flatten().map(Effect::bytes).sum();
        self.mem.pbs.len() + self.mem.scratch.len() + std::mem::size_of_val(&*self.prev) + effects
    }

    /// ARAM's pages, each by where it's kept: clones share a page until one writes to it, so
    /// the distinct ones across clones, at [`Mixer::PAGE_BYTES`] each, are their ARAM's memory.
    pub fn pages(&self) -> impl Iterator<Item = usize> + '_ {
        self.aram.pages.iter().map(|p| Arc::as_ptr(p) as usize)
    }

    /// An ARAM page's size.
    pub const PAGE_BYTES: usize = PAGE;

    /// The aux effects, A's and B's.
    pub fn effects(&self) -> &[Option<Effect>; 2] {
        &self.effects
    }

    /// Ensures aux effects and boot ARAM groups are initialized before mixing frames.
    fn prepare(&mut self, audio: &Audio, data: &Archives) {
        // Without a boot state's memory, the effects the driver set up start new, as its
        // setup made them.
        for (k, shift) in [8, 12].into_iter().enumerate() {
            if self.effects[k].is_none() {
                self.effects[k] = Effect::melee_aux(audio.driver.aux_flags >> shift & 0xF);
            }
        }
        for g in std::mem::take(&mut self.boot_groups) {
            self.place_group(audio, data, &g);
        }
    }

    /// Mixes the frames the simulation logged since the last call, appending their samples
    /// to `out` (left, right), and empties the log.
    pub fn mix(&mut self, audio: &mut Audio, data: &Archives, out: &mut Vec<[i16; 2]>) {
        let Some(mut log) = audio.mix.take() else {
            return;
        };
        self.prepare(audio, data);
        let music = Music::of(&audio.synth.stream, self.music);
        let stream = Music::stream(&audio.synth.stream);
        let on: &Audio = audio;
        let start = out.len();
        self.tick(
            &log.frames,
            &log.aram,
            music.as_ref(),
            stream.as_ref(),
            Some(out),
            &mut |m, w| m.aram_write(on, data, w),
        );
        self.next_list = log.pending_list();
        log.clear();
        audio.mix = Some(log);
        if out.len() > start {
            self.apply_seam(&mut out[start..]);
            self.last_out = *out.last().expect("non-empty output slice");
        }
    }

    /// Advances the mixer's ARAM image, DSP voice decoders, depop sums, and aux effects through
    /// all frames currently logged in `audio.mix` without emitting samples, then empties the log.
    ///
    /// Call once per replayed rollback tick (`T0..T_now`) after [`Mixer::rollback_restore`] so
    /// replayed ticks never emit duplicate sound effects yet leave the mixer bit-for-bit aligned
    /// with the corrected timeline when [`Mixer::mix`] runs on `T_now`. Preserves any armed
    /// rollback seam and `last_out`. Returns how many audio frames were caught up.
    pub fn mix_silent(&mut self, audio: &mut Audio, data: &Archives) -> usize {
        let Some(mut log) = audio.mix.take() else {
            return 0;
        };
        self.prepare(audio, data);
        let music = Music::of(&audio.synth.stream, self.music);
        let stream = Music::stream(&audio.synth.stream);
        let on: &Audio = audio;
        let n = log.frames.len();
        self.tick(
            &log.frames,
            &log.aram,
            music.as_ref(),
            stream.as_ref(),
            None,
            &mut |m, w| m.aram_write(on, data, w),
        );
        self.stats.rollback_frames += n as u64;
        self.next_list = log.pending_list();
        if n > 0
            && let Some(seam) = &mut self.seam
        {
            let mut last = [0i32; 1];
            self.mem
                .samples(OUTPUT + ((FRAME_SAMPLES - 1) * 4) as u32, &mut last);
            seam.caught_up_last =
                Some((self.mixed_frames, [last[0] as i16, (last[0] >> 16) as i16]));
        }
        log.clear();
        audio.mix = Some(log);
        n
    }

    /// Advances the mixer's ARAM image, DSP voice decoders, depop sums, aux effects, pending
    /// command list, and `last_out` through all frames logged in `audio.mix` without unpacking
    /// output PCM into a caller buffer (for replay keyframe build-ahead). Clears any pending
    /// rollback seam once at least one frame advances, while keeping rollback statistics untouched.
    pub fn mix_discard(&mut self, audio: &mut Audio, data: &Archives) -> usize {
        let Some(mut log) = audio.mix.take() else {
            return 0;
        };
        self.prepare(audio, data);
        let music = Music::of(&audio.synth.stream, self.music);
        let stream = Music::stream(&audio.synth.stream);
        let on: &Audio = audio;
        let n = log.frames.len();
        self.tick(
            &log.frames,
            &log.aram,
            music.as_ref(),
            stream.as_ref(),
            None,
            &mut |m, w| m.aram_write(on, data, w),
        );
        self.next_list = log.pending_list();
        if n > 0 {
            let mut last = [0i32; 1];
            self.mem
                .samples(OUTPUT + ((FRAME_SAMPLES - 1) * 4) as u32, &mut last);
            self.last_out = [last[0] as i16, (last[0] >> 16) as i16];
            self.seam = None;
        }
        log.clear();
        audio.mix = Some(log);
        n
    }

    /// Mixes all completed frames logged so far except the latest one, appending their samples to
    /// `out` and draining them from `audio.mix`. Leaving the latest frame in the log preserves
    /// exact one-frame lookahead (`set_early`) and ARAM-write boundaries; any frame at or after a
    /// disc-backed ARAM write whose file is not yet registered in `audio.devcom.files` is also
    /// deferred until [`Mixer::mix`] runs at tick end. Returns how many frames were mixed.
    pub fn mix_ready(
        &mut self,
        audio: &mut Audio,
        data: &Archives,
        out: &mut Vec<[i16; 2]>,
    ) -> usize {
        let Some(mut log) = audio.mix.take() else {
            return 0;
        };
        if log.frames.len() < 2 {
            audio.mix = Some(log);
            return 0;
        }
        self.prepare(audio, data);
        let mut limit = log.frames.len() - 1;
        for w in &log.aram {
            let wf = w.frame as usize;
            if wf >= limit {
                break;
            }
            if let AramSource::Disc { entrynum, .. } = w.from
                && file(audio, data, entrynum).is_none()
            {
                limit = wf;
                break;
            }
        }
        if limit == 0 {
            audio.mix = Some(log);
            return 0;
        }
        let music = Music::of(&audio.synth.stream, self.music);
        let stream = Music::stream(&audio.synth.stream);
        let on: &Audio = audio;
        let start = out.len();
        let write_idx = self.walk_frames(
            &log.frames,
            limit,
            &log.aram,
            music.as_ref(),
            stream.as_ref(),
            Some(out),
            &mut |m, w| m.aram_write(on, data, w),
        );
        log.frames.drain(..limit);
        log.aram.drain(..write_idx);
        for w in &mut log.aram {
            w.frame -= limit as u32;
        }
        self.next_list = log.pending_list();
        audio.mix = Some(log);
        if out.len() > start {
            self.apply_seam(&mut out[start..]);
            self.last_out = *out.last().expect("non-empty output slice");
        }
        limit
    }

    /// Walks the first `limit` frames of `frames`, applying any `writes` up to each frame before
    /// mixing it and suppressing early starts whenever an ARAM write lands between `i` and `i+1`.
    /// Returns how many entries of `writes` were consumed.
    #[allow(clippy::too_many_arguments)]
    fn walk_frames(
        &mut self,
        frames: &[MixFrame],
        limit: usize,
        writes: &[AramWrite],
        music: Option<&Music>,
        stream: Option<&Music>,
        mut out: Option<&mut Vec<[i16; 2]>>,
        write: &mut dyn FnMut(&mut Mixer, &AramWrite),
    ) -> usize {
        let mut write_idx = 0;
        for i in 0..limit {
            while write_idx < writes.len() && writes[write_idx].frame as usize <= i {
                write(self, &writes[write_idx]);
                write_idx += 1;
            }
            let between = writes
                .get(write_idx)
                .is_some_and(|w| w.frame as usize == i + 1);
            let next = frames
                .get(i + 1)
                .filter(|_| self.early && !between)
                .map(|frame| Next { frame, stream });
            self.frame(&frames[i], next, music, out.as_deref_mut());
        }
        write_idx
    }

    /// A tick's frames, each after the ARAM writes before it (`write`). With the early starts
    /// on, each frame but the last sees the next, unless an ARAM write comes between them (a
    /// sound started before it could read samples not there yet).
    fn tick(
        &mut self,
        frames: &[MixFrame],
        writes: &[AramWrite],
        music: Option<&Music>,
        stream: Option<&Music>,
        out: Option<&mut Vec<[i16; 2]>>,
        write: &mut dyn FnMut(&mut Mixer, &AramWrite),
    ) {
        let consumed = self.walk_frames(frames, frames.len(), writes, music, stream, out, write);
        for w in &writes[consumed..] {
            write(self, w);
        }
    }

    /// A group's samples where the boot left them: the bank file's samples start after its
    /// header (the file's first word, plus 0x10, rounded up to 32 bytes).
    fn place_group(&mut self, audio: &Audio, data: &Archives, g: &SfxGroup) {
        let Some(bytes) = file(audio, data, g.entrynum) else {
            self.stats.missing(g.entrynum);
            return;
        };
        let Some(head) = bytes.get(..4) else {
            return;
        };
        let header = u32::from_be_bytes(head.try_into().unwrap());
        let Some(from) = header
            .checked_add(0x10)
            .and_then(|v| v.checked_next_multiple_of(32))
        else {
            return;
        };
        copy(
            &mut self.aram,
            g.aram,
            g.size,
            bytes.get(from as usize..).unwrap_or(&[]),
        );
    }

    fn aram_write(&mut self, audio: &Audio, data: &Archives, w: &AramWrite) {
        match w.from {
            AramSource::Disc { entrynum, offset } => {
                let Some(bytes) = file(audio, data, entrynum) else {
                    self.stats.missing(entrynum);
                    return;
                };
                let src = bytes.get(offset as usize..).unwrap_or(&[]);
                copy(&mut self.aram, w.dest, w.size, src);
            }
            AramSource::Aram(src) => {
                let (src, dest) = (src as usize % ARAM_SIZE, w.dest as usize % ARAM_SIZE);
                let n = (w.size as usize).min(ARAM_SIZE - src).min(ARAM_SIZE - dest);
                self.aram.copy_within(src, dest, n);
            }
            AramSource::Zero => copy(&mut self.aram, w.dest, w.size, &[]),
            AramSource::Memory(_) => self.stats.memory_writes += 1,
        }
    }

    /// One frame: the studio's depop (`__AXSyncPBs`, `__AXPrintStudio`), the blocks, the
    /// command list (`__AXNextFrame`'s), the DSP's run, then the CPU's aux processing
    /// (`__AXProcessAux`). With `music`, its voices' envelopes are scaled in the blocks the
    /// microcode gets. With `next`, the voices keyed on in it start in this one.
    fn frame(
        &mut self,
        f: &MixFrame,
        next: Option<Next>,
        music: Option<&Music>,
        out: Option<&mut Vec<[i16; 2]>>,
    ) {
        self.stats.frames += 1;
        self.mixed_frames += 1;
        // `__AXDepopVoice`, with the DSP's blocks as the last mix left them.
        if self.have_prev {
            for i in 0..VOICES {
                let n = ((f.depop >> i) & 1) + ((f.dropped >> i) & 1);
                for _ in 0..n {
                    let d = |k: usize| i32::from(self.prev[i][DPOP + k] as i16);
                    // AXPBDPOP's order: L, aux A L, aux B L, R, aux A R, aux B R, S, ...
                    for (bus, k) in [0, 3, 6, 1, 4, 7, 2, 5, 8].into_iter().enumerate() {
                        self.spb[bus] = self.spb[bus].wrapping_add(d(k));
                    }
                }
            }
        }
        let mut studio = [0u16; 27];
        for (bus, sum) in self.spb.iter_mut().enumerate() {
            let (volume, delta) = depop_fade(sum);
            studio[3 * bus] = (volume >> 16) as u16;
            studio[3 * bus + 1] = volume as u16;
            studio[3 * bus + 2] = delta as u16;
        }
        self.mem.put_words(STUDIO, &studio);
        // The blocks, with the words only the mix computes carried over from its last output.
        let base = get_pbs(f);
        if self.mem.pb_base != base || self.mem.pbs.is_empty() {
            self.mem.pb_base = base;
            // Room past the last block, which the microcode reads beyond.
            self.mem.pbs = vec![0; VOICES * PB_BYTES as usize + 0x40];
        }
        let scaled = std::mem::take(&mut self.scaled);
        let moved = std::mem::take(&mut self.moved);
        for (i, pb) in f.pbs.iter().enumerate() {
            let bit = 1u64 << i;
            let s = f.sync[i];
            self.stats.starts += u64::from(s & sync::COPYSTATE != 0 && pb.state == 1);
            let mut w = if self.have_prev && moved & bit != 0 {
                // The start the last frame took: the DSP's block as it left it.
                self.prev[i]
            } else if self.have_prev && self.lead & bit != 0 {
                // A frame ahead: the DSP's block, with what the CPU wrote now, and stopped
                // where the simulation's AX library stopped it with no sync (a voice dropped
                // for the DSP's budget, or freed).
                let mut w = service(&self.prev[i], pb, s);
                if pb.state == 1 {
                    self.stats.ahead += 1;
                    self.stats.ahead_writes += u64::from(s != 0);
                }
                if pb.state == 0 {
                    w[STATE] = 0;
                }
                // Once what the CPU wrote leaves nothing of the voice's lead (a new sound
                // set whole), the block is the simulation's, and the voice follows it again.
                let mut followed = pb.words();
                follow(&mut followed, &self.prev[i], s);
                if w == followed {
                    self.lead &= !bit;
                }
                w
            } else if self.have_prev {
                let prev = &self.prev[i];
                let mut w = pb.words();
                if s == 0 && pb.state == 1 && drifted(&w, prev, scaled >> i & 1 != 0) {
                    self.stats.drift += 1;
                }
                follow(&mut w, prev, s);
                w
            } else {
                pb.words()
            };
            if let Some(n) = &next
                && n.starts(f, i)
            {
                // The next frame's sync over this frame's block, as `__AXSyncPBs` hands it
                // to the DSP a frame from now.
                w = service(&w, &n.frame.pbs[i], n.frame.sync[i]);
                self.lead |= bit;
                self.moved |= bit;
                self.stats.early += 1;
            }
            if let Some(m) = music.filter(|m| m.plays(pb)) {
                m.scale(&mut w);
                self.scaled |= 1 << i;
                self.stats.music += u64::from(pb.state == 1);
            }
            self.mem.put_words(pb.curr, &w);
        }
        // Broken: the list starts at the last block.
        let head = if crate::mutation::on("__AXGetPBs") {
            base + (VOICES as u32 - 1) * PB_BYTES
        } else {
            base
        };
        let (list, list_len) = command_list(&f.list, self.aux_write, head);
        self.mem.put_words(LIST, &list[..list_len]);
        let mut bus = Bus {
            mem: &mut self.mem,
            aram: &self.aram,
        };
        self.ax.run(&mut bus, LIST, list_len as u16);
        for (i, pb) in f.pbs.iter().enumerate() {
            self.mem.words(pb.curr, &mut self.prev[i]);
        }
        self.have_prev = true;
        self.process_aux(&f.now);
        if let Some(out) = out {
            let mut s = [0i32; FRAME_SAMPLES];
            self.mem.samples(OUTPUT, &mut s);
            // Each pair is right then left.
            out.extend(s.iter().map(|&p| [p as i16, (p >> 16) as i16]));
        }
    }

    /// `__AXProcessAux`: each registered effect on the buffer the DSP filled the frame
    /// before, then the buffers move on.
    #[doc(alias = "__AXProcessAux")]
    fn process_aux(&mut self, now: &List) {
        let cpu = (self.aux_write + 2) % 3;
        let run = [now.aux_a, now.aux_b && now.mode != 4];
        for (k, base) in [AUX_A, AUX_B].into_iter().enumerate() {
            let Some(effect) = self.effects[k].as_mut().filter(|_| run[k]) else {
                continue;
            };
            let at = base + cpu as u32 * AUX_BYTES;
            let mut bufs = [0i32; 3 * FRAME_SAMPLES];
            self.mem.samples(at, &mut bufs);
            if bufs.iter().any(|&x| x != 0) {
                self.stats.aux_active[k] += 1;
            }
            effect.process(&mut bufs);
            self.mem.put_samples(at, &bufs);
        }
        self.aux_write = (self.aux_write + 1) % 3;
    }
}

/// The frame after the one being mixed, in the same tick, for the early starts.
struct Next<'a> {
    frame: &'a MixFrame,
    /// The music stream's place, whose voices keep their start.
    stream: Option<&'a Music>,
}

impl Next<'_> {
    /// Whether voice `i`, idle in `now`, is keyed on in the next frame and can start in
    /// `now`: it isn't the stream's, and isn't depopped or dropped as it starts (the studio's
    /// sums would take the new sound's depop words instead of the old one's).
    fn starts(&self, now: &MixFrame, i: usize) -> bool {
        let (pb, bit) = (&self.frame.pbs[i], 1u64 << i);
        now.pbs[i].state == 0
            && pb.state == 1
            && self.frame.sync[i] & sync::COPYSTATE != 0
            && (self.frame.depop | self.frame.dropped) & bit == 0
            && !self.stream.is_some_and(|m| m.plays(pb))
    }
}

/// Patches a packed simulation voice block `w` in place with the words only the mix computes
/// (the samples' history, the depop words, the padding) carried from the mix's last output
/// `prev` unless the sync `s` says the CPU just wrote them.
fn follow(w: &mut [u16; PB_WORDS], prev: &[u16; PB_WORDS], s: u32) {
    let all = s & sync::COPYALL != 0;
    if !all && s & sync::COPYADPCM == 0 {
        w[PRED_SCALE..=YN2].copy_from_slice(&prev[PRED_SCALE..=YN2]);
    }
    let src = s & sync::COPYRATIO == 0 && s & sync::COPYSRC != 0;
    if !all && !src {
        w[SRC_LAST..SRC_LAST + 4].copy_from_slice(&prev[SRC_LAST..SRC_LAST + 4]);
    }
    if !all && s & sync::COPYDPOP == 0 {
        w[DPOP..DPOP + 9].copy_from_slice(&prev[DPOP..DPOP + 9]);
    }
    w[PAD..].copy_from_slice(&prev[PAD..]);
}

/// `__AXServiceVPB`'s copy into the DSP's block: `dsp`, the block as the DSP left it, with
/// what the CPU wrote (the sync flags `s`) taken from `user`, the simulation's block after the
/// same sync, which holds the CPU's values where `s` says it wrote them. The padding, where
/// the microcode counts a stream's loops, stays the DSP's.
fn service(dsp: &[u16; PB_WORDS], user: &melee_sim::audio::ax::Pb, s: u32) -> [u16; PB_WORDS] {
    if s == 0 {
        return *dsp;
    }
    let mut d = melee_sim::audio::ax::Pb::from_words(dsp);
    if s & sync::COPYALL != 0 {
        d = *user;
    } else {
        if s & sync::COPYSELECT != 0 {
            d.src_select = user.src_select;
            d.coef_select = user.coef_select;
        }
        if s & sync::COPYMXRCTRL != 0 {
            d.mixer_ctrl = user.mixer_ctrl;
        }
        if s & sync::COPYSTATE != 0 {
            d.state = user.state;
        }
        if s & sync::COPYTYPE != 0 {
            d.kind = user.kind;
        }
        if s & sync::COPYAXPBMIX != 0 {
            d.mix = user.mix;
        }
        if s & sync::COPYTSHIFT != 0 {
            d.itd.target_shift_l = user.itd.target_shift_l;
            d.itd.target_shift_r = user.itd.target_shift_r;
        } else if s & sync::COPYITD != 0 {
            d.itd = user.itd;
        }
        if s & sync::COPYUPDATE != 0 {
            d.update = user.update;
        }
        if s & sync::COPYDPOP != 0 {
            d.dpop = user.dpop;
        }
        if s & sync::SWAPVOL != 0 {
            d.ve.current_delta = user.ve.current_delta;
        } else if s & sync::COPYVOL != 0 {
            d.ve = user.ve;
        }
        if s & sync::COPYFIR != 0 {
            d.fir = user.fir;
        }
        let parts = sync::COPYLOOP | sync::COPYLOOPADDR | sync::COPYENDADDR | sync::COPYCURADDR;
        if s & parts != 0 {
            if s & sync::COPYLOOP != 0 {
                d.addr.loop_flag = user.addr.loop_flag;
            }
            if s & sync::COPYLOOPADDR != 0 {
                d.addr.loop_address = user.addr.loop_address;
            }
            if s & sync::COPYENDADDR != 0 {
                d.addr.end_address = user.addr.end_address;
            }
            if s & sync::COPYCURADDR != 0 {
                d.addr.current_address = user.addr.current_address;
            }
        } else if s & sync::COPYADDR != 0 {
            d.addr = user.addr;
        }
        if s & sync::COPYADPCM != 0 {
            d.adpcm = user.adpcm;
        }
        if s & sync::COPYRATIO != 0 {
            d.src.ratio = user.src.ratio;
        } else if s & sync::COPYSRC != 0 {
            d.src = user.src;
        }
        if s & sync::COPYADPCMLOOP != 0 {
            d.adpcm_loop = user.adpcm_loop;
        }
    }
    let mut w = d.words();
    w[PAD..].copy_from_slice(&dsp[PAD..]);
    w
}

/// A disc file the device command queue reads, by entry number.
fn file<'a>(audio: &Audio, data: &'a Archives, entrynum: i32) -> Option<&'a [u8]> {
    let id = audio.devcom.files.iter().find(|f| f.0 == entrynum)?.1;
    Some(data.get(id).data())
}

/// `size` bytes of `src` (zeros past its end) into ARAM at `dest`.
fn copy(aram: &mut Aram, dest: u32, size: u32, src: &[u8]) {
    let dest = dest as usize % ARAM_SIZE;
    let n = (size as usize).min(ARAM_SIZE - dest);
    aram.write(dest, n, |from, out| {
        let have = src.len().saturating_sub(from).min(out.len());
        if have > 0 {
            out[..have].copy_from_slice(&src[from..from + have]);
        }
        out[have..].fill(0);
    });
}

/// `__AXDepopFade`: the studio's volume and delta for a bus's depop sum, which it fades.
fn depop_fade(sum: &mut i32) -> (i32, i16) {
    let frames = *sum / 160;
    if frames == 0 {
        *sum = 0;
        return (0, 0);
    }
    let delta = frames.clamp(-0x14, 0x14);
    let volume = *sum;
    *sum -= delta * 0xA0;
    (volume, (-delta) as i16)
}

/// Whether the simulation's block and the mix's differ in a word both compute: everything
/// but the words only the mix knows, and the envelope when the mix scaled it as music.
fn drifted(sim: &[u16; PB_WORDS], mix: &[u16; PB_WORDS], scaled: bool) -> bool {
    (0..PB_WORDS).any(|k| {
        let mix_only = (DPOP..DPOP + 9).contains(&k)
            || (PRED_SCALE..=YN2).contains(&k)
            || (SRC_LAST..SRC_LAST + 4).contains(&k)
            || k >= PAD
            || (scaled && (VE..=VE + 1).contains(&k));
        !mix_only && sim[k] != mix[k]
    })
}

/// `__AXGetPBs`: the parameter blocks' address, the first block's, as the DSP sees it.
#[doc(alias = "__AXGetPBs")]
fn get_pbs(f: &MixFrame) -> u32 {
    f.pbs[0].curr & 0x01FF_FFFF
}

/// `__AXNextFrame`'s command list: the studio, the mode's main buses from the surround
/// buffer, the blocks, the aux mixes, the output.
#[doc(alias = "__AXNextFrame")]
fn command_list(l: &List, aux_write: usize, pbs: u32) -> ([u16; 32], usize) {
    let mut c = [0u16; 32];
    let mut len = 0;
    let push = |c: &mut [u16; 32], len: &mut usize, w: u16| {
        c[*len] = w;
        *len += 1;
    };
    let pair = |c: &mut [u16; 32], len: &mut usize, a: u32| {
        c[*len] = (a >> 16) as u16;
        c[*len + 1] = a as u16;
        *len += 2;
    };
    push(&mut c, &mut len, 0);
    pair(&mut c, &mut len, STUDIO);
    match l.mode {
        0 => push(&mut c, &mut len, 7),
        1 | 4 => push(&mut c, &mut len, 0x11),
        _ => {}
    }
    if matches!(l.mode, 0 | 1 | 4) {
        pair(&mut c, &mut len, SBUFFER);
    }
    push(&mut c, &mut len, 2);
    pair(&mut c, &mut len, pbs);
    push(&mut c, &mut len, 3);
    let (write, read) = (aux_write as u32, (aux_write as u32 + 1) % 3);
    if l.aux_a {
        push(&mut c, &mut len, 4);
        pair(&mut c, &mut len, AUX_A + write * AUX_BYTES);
        pair(&mut c, &mut len, AUX_A + read * AUX_BYTES);
        // `__AXGetAuxBInput` checks aux A's callback.
        push(&mut c, &mut len, if l.mode == 4 { 0x10 } else { 5 });
        pair(&mut c, &mut len, AUX_B + write * AUX_BYTES);
        pair(&mut c, &mut len, AUX_B + read * AUX_BYTES);
    }
    push(&mut c, &mut len, 0xE);
    pair(&mut c, &mut len, SBUFFER);
    pair(&mut c, &mut len, OUTPUT);
    push(&mut c, &mut len, 0xF);
    (c, len)
}

#[cfg(test)]
mod tests {
    use super::*;
    use melee_sim::audio::ax::{Addr, Adpcm, Mix, Pb, Ve};
    use melee_sim::audio::synth::Stream;

    /// The blocks' address in memory, and the ARAM the test's voices read, in bytes.
    const BLOCKS: u32 = 0x0040_0000;
    const BOXES: u32 = 0x0004_0000;
    const SILENCE: u32 = 0x0000_2000;
    const EFFECT: u32 = 0x0010_0000;

    fn stream() -> Stream {
        Stream {
            base: BOXES,
            silence: 2 * SILENCE,
            ..Stream::default()
        }
    }

    /// ADPCM frames at `at` whose every sample is `nibble << 11` (scale 11, no prediction).
    fn fill(m: &mut Mixer, at: u32, nibble: u8) {
        for f in 0..0x200 {
            let a = (at + 8 * f) as usize;
            m.aram.write(a, 8, |_, b| {
                b[0] = 0x0B;
                b[1..].fill(nibble << 4 | nibble);
            });
        }
    }

    /// Voice `i`'s block, playing from `at` (bytes) at the envelope `ve` and `delta`, into the
    /// main buses and aux A.
    fn voice(i: usize, at: u32, ve: u16, delta: i16) -> Pb {
        Pb {
            src_select: 2,
            mixer_ctrl: 1,
            state: 1,
            mix: Mix {
                l: 0x5000,
                r: 0x3000,
                aux_a_l: 0x2000,
                aux_a_r: 0x2000,
                ..Mix::default()
            },
            ve: Ve {
                current_volume: ve,
                current_delta: delta,
            },
            addr: Addr {
                loop_flag: 0,
                format: 0,
                loop_address: 2 * at + 2,
                end_address: 2 * at + 0x1FFF,
                current_address: 2 * at + 2,
            },
            adpcm: Adpcm {
                pred_scale: 0x0B,
                ..Adpcm::default()
            },
            ..idle(i)
        }
    }

    /// Voice `i`'s block, not playing, in the chain of blocks.
    fn idle(i: usize) -> Pb {
        let at = |i: usize| BLOCKS + i as u32 * PB_BYTES;
        Pb {
            curr: at(i),
            next: if i + 1 < VOICES { at(i + 1) } else { 0 },
            ..Pb::default()
        }
    }

    /// A frame where these voices play (the first two of the stream, the third an effect's).
    fn frame(music: bool, effect: bool) -> MixFrame {
        let mut pbs: [Pb; VOICES] = std::array::from_fn(idle);
        if music {
            pbs[3] = voice(3, BOXES + 0x1_0000, 0x6000, 0);
            pbs[4] = voice(4, BOXES + 0x1_8000, 0x7000, -8);
        }
        if effect {
            pbs[9] = voice(9, EFFECT, 0x7FFF, 0);
        }
        let list = List {
            mode: 0,
            aux_a: true,
            aux_b: false,
        };
        MixFrame {
            pbs,
            sync: [0; VOICES],
            depop: 0,
            dropped: 0,
            list,
            now: list,
        }
    }

    /// `frames` frames of `f`'s voices (each frame's blocks as given, as a simulation that
    /// keys them on anew would) at the music's `gain`.
    fn mix(f: &MixFrame, gain: f32, frames: usize) -> Vec<[i16; 2]> {
        let mut m = Mixer::new();
        fill(&mut m, BOXES + 0x1_0000, 7);
        fill(&mut m, BOXES + 0x1_8000, 5);
        fill(&mut m, EFFECT, 3);
        m.set_music(gain);
        let music = Music::of(&stream(), m.music);
        let mut out = Vec::new();
        for _ in 0..frames {
            m.frame(f, None, music.as_ref(), Some(&mut out));
        }
        out
    }

    #[test]
    fn full_music_volume_is_the_console_mix() {
        let f = frame(true, true);
        let exact = {
            let mut m = Mixer::new();
            fill(&mut m, BOXES + 0x1_0000, 7);
            fill(&mut m, BOXES + 0x1_8000, 5);
            fill(&mut m, EFFECT, 3);
            let mut out = Vec::new();
            for _ in 0..6 {
                m.frame(&f, None, None, Some(&mut out));
            }
            out
        };
        assert!(exact.iter().any(|s| s[0] != 0 && s[1] != 0));
        assert_eq!(mix(&f, 1.0, 6), exact);
        // Just under full volume scales the music.
        assert_ne!(mix(&f, 0.999, 6), exact);
    }

    #[test]
    fn silent_music_mixes_the_rest_as_it_is() {
        let music = mix(&frame(true, false), 0.0, 6);
        assert!(music.iter().all(|s| *s == [0, 0]));
        let effect = mix(&frame(false, true), 1.0, 6);
        assert!(effect.iter().any(|s| *s != [0, 0]));
        assert_eq!(mix(&frame(false, true), 0.0, 6), effect);
        assert_eq!(mix(&frame(true, true), 0.0, 6), effect);
    }

    #[test]
    fn half_music_volume_is_a_quarter() {
        let full = mix(&frame(true, false), 1.0, 6);
        let quarter = mix(&frame(true, false), 0.25, 6);
        for (a, b) in full.iter().zip(&quarter) {
            for c in 0..2 {
                let want = f32::from(a[c]) * 0.25;
                assert!(
                    (f32::from(b[c]) - want).abs() <= 4.0,
                    "{b:?} against a quarter of {a:?}"
                );
            }
        }
        assert!(full.iter().any(|s| s[0].abs() > 1000));
    }

    #[test]
    fn music_is_what_plays_from_the_streams_aram() {
        let m = Music::of(&stream(), 0.5).unwrap();
        // Sample (nibble) addresses.
        let at = |nibble: u32| {
            let mut pb = voice(0, 0, 0, 0);
            pb.addr.current_address = nibble;
            m.plays(&pb)
        };
        let (boxes, silence) = (2 * BOXES, 2 * SILENCE);
        assert!(!at(boxes - 1));
        assert!(at(boxes));
        assert!(at(boxes + 2 * STREAM_BOXES - 1));
        assert!(!at(boxes + 2 * STREAM_BOXES));
        assert!(!at(silence - 1));
        assert!(at(silence));
        assert!(at(silence + 2 * STREAM_SILENCE - 1));
        assert!(!at(silence + 2 * STREAM_SILENCE));
        assert!(!at(2 * EFFECT + 2));
        assert!(Music::of(&stream(), 1.0).is_none());
        assert!(Music::of(&Stream::default(), 0.5).is_none());
    }

    /// The early starts' sounds: their ARAM, 0x1000 bytes each, and the voices that play them.
    const SOUNDS: u32 = 0x0020_0000;
    const A: usize = 2;
    const B: usize = 9;
    const C: usize = 12;
    const D: usize = 20;

    /// The sync a sound's key-on gives its voice: the synth's setup and the playing state.
    const KEY_ON: u32 = sync::COPYSTATE
        | sync::COPYADDR
        | sync::COPYADPCM
        | sync::COPYSRC
        | sync::COPYAXPBMIX
        | sync::COPYMXRCTRL
        | sync::COPYVOL
        | sync::COPYSELECT;

    /// ADPCM frames at `at` whose samples change every nibble (a seeded xorshift), each frame's
    /// header taking the predictor's first or second coefficient pair in turn, so a sample out
    /// of place, or a decoder's history or a resampler's last samples not carried, shows.
    fn fill_varied(m: &mut Mixer, at: u32, seed: u32) {
        let mut x = seed.wrapping_mul(0x9E37_79B9) | 1;
        for f in 0..0x200u32 {
            let a = (at + 8 * f) as usize;
            m.aram.write(a, 8, |_, frame| {
                frame[0] = ((f & 1) << 4) as u8 | 0x09;
                for b in &mut frame[1..] {
                    x ^= x << 13;
                    x ^= x >> 17;
                    x ^= x << 5;
                    *b = x as u8;
                }
            });
        }
    }

    /// Sound `n`'s block on voice `i`, at the resampler's `ratio` (16.16; 1 plays without it).
    fn sound(i: usize, n: u32, ratio: u32) -> Pb {
        let mut pb = voice(i, SOUNDS + 0x1000 * n, 0x7FFF, 0);
        pb.mix = Mix {
            l: 0x2000,
            r: 0x1800,
            aux_a_l: 0x1000,
            aux_a_r: 0x0800,
            ..Mix::default()
        };
        pb.adpcm.a[..4].copy_from_slice(&[0x0400, 0, 0x0200, 0x0100]);
        pb.adpcm.pred_scale = 0x09;
        if ratio != 0x1_0000 {
            pb.src_select = 0;
            pb.src.ratio = ratio;
        }
        pb
    }

    /// What the game does to a voice in a frame.
    #[derive(Clone, Copy)]
    enum Cpu {
        /// Keys on a sound.
        On(Pb),
        /// Keys it off, with the depop `AXSetVoiceState` asks for.
        Off,
        /// Sets its volume envelope.
        Volume(u16),
        /// Keys on a sound with a new ratio (`AXSetVoiceSrcRatio`), the resampler's position
        /// and last samples left as the DSP has them.
        Rekey(Pb),
        /// Asks for a depop alone (`AXFreeVoice` of a voice that played).
        Depop,
        /// Drops it for the DSP's budget (`__AXDumpVPB`: stopped with no sync).
        Drop,
    }

    /// What the game does (`Cpu`) in a frame, to a voice.
    type Event = (usize, usize, Cpu);

    /// The simulation's frames: each event's voice changed in its frame as the AX library's
    /// sync hands it to the DSP, and melee-sim's DSP model (`Ax::dsp_frame`) walking the blocks
    /// between frames, as the mix log holds them.
    fn game(events: &[Event], frames: usize) -> Vec<MixFrame> {
        let mut ax = melee_sim::audio::ax::Ax {
            dsp: std::array::from_fn(idle),
            ..Default::default()
        };
        let list = List {
            mode: 0,
            aux_a: true,
            aux_b: false,
        };
        (0..frames)
            .map(|j| {
                let (mut sync, mut depop, mut dropped) = ([0; VOICES], 0u64, 0u64);
                for &(_, i, cpu) in events.iter().filter(|e| e.0 == j) {
                    let d = &mut ax.dsp[i];
                    match cpu {
                        Cpu::On(pb) => {
                            *d = pb;
                            sync[i] |= KEY_ON;
                        }
                        Cpu::Off => {
                            d.state = 0;
                            sync[i] |= sync::COPYSTATE;
                            depop |= 1 << i;
                        }
                        Cpu::Volume(v) => {
                            d.ve.current_volume = v;
                            sync[i] |= sync::COPYVOL;
                        }
                        Cpu::Rekey(pb) => {
                            let src = d.src;
                            *d = pb;
                            d.src.current_address_frac = src.current_address_frac;
                            d.src.last_samples = src.last_samples;
                            sync[i] |= KEY_ON & !sync::COPYSRC | sync::COPYRATIO;
                        }
                        Cpu::Depop => depop |= 1 << i,
                        Cpu::Drop => {
                            d.state = 0;
                            dropped |= 1 << i;
                        }
                    }
                }
                let f = MixFrame {
                    pbs: ax.dsp,
                    sync,
                    depop,
                    dropped,
                    list,
                    now: list,
                };
                ax.dsp_frame();
                f
            })
            .collect()
    }

    /// The ticks' lengths in frames, in turn: their first frames are 0, 4, 7, 10, 14, 18, ...
    const TICKS: [usize; 4] = [4, 3, 3, 4];

    /// Mixes `frames` tick by tick (`TICKS`), with the early starts `early` and ARAM writes
    /// before the frames `writes` names; the samples and the mixer.
    fn play(frames: &[MixFrame], early: bool, writes: &[u32]) -> (Vec<[i16; 2]>, Mixer) {
        let mut m = Mixer::new();
        for n in 0..4 {
            fill_varied(&mut m, SOUNDS + 0x1000 * n, n + 1);
        }
        m.set_early(early);
        let stream = Music::stream(&stream());
        let mut out = Vec::new();
        let (mut at, mut t) = (0, 0);
        while at < frames.len() {
            let n = TICKS[t % TICKS.len()].min(frames.len() - at);
            let w: Vec<AramWrite> = writes
                .iter()
                .filter(|&&f| (at..at + n).contains(&(f as usize)))
                .map(|&f| AramWrite {
                    frame: f - at as u32,
                    dest: 0,
                    size: 0,
                    from: AramSource::Zero,
                })
                .collect();
            let frames = &frames[at..at + n];
            m.tick(
                frames,
                &w,
                None,
                stream.as_ref(),
                Some(&mut out),
                &mut |_, _| {},
            );
            (at, t) = (at + n, t + 1);
        }
        (out, m)
    }

    /// The samples' sum, as the buses add voices.
    fn sum(a: &[[i16; 2]], b: &[[i16; 2]]) -> Vec<[i16; 2]> {
        a.iter()
            .zip(b)
            .map(|(x, y)| [x[0] + y[0], x[1] + y[1]])
            .collect()
    }

    /// With the early starts on, a sound keyed on in a tick's later frame plays its samples one
    /// frame sooner, every one of them the same; one keyed on in a tick's first frame plays as
    /// before; and the mix is their sum.
    #[test]
    fn early_starts_keep_each_sounds_samples() {
        const FRAMES: usize = 40;
        let a = (0, A, Cpu::On(sound(A, 0, 0x1_0000)));
        // In a tick's second frame, and in its last (resampled, playing on into later ticks).
        let b = (5, B, Cpu::On(sound(B, 1, 0x1_0000)));
        let c = (9, C, Cpu::On(sound(C, 2, 0xC123)));
        let d = (14, D, Cpu::On(sound(D, 3, 0x1_0000)));
        let alone = |e, early| play(&game(&[e], FRAMES + 1), early, &[]).0;
        let (on, m) = play(&game(&[a, b, c, d], FRAMES), true, &[]);
        let stats = m.stats;
        assert_eq!((stats.starts, stats.early), (4, 2));
        let n = FRAMES * FRAME_SAMPLES;
        let sooner = |e| alone(e, false)[FRAME_SAMPLES..][..n].to_vec();
        let exact = |e| alone(e, false)[..n].to_vec();
        for e in [a, b, c, d] {
            assert!(exact(e).iter().any(|s| s[0].abs() > 500), "a sound plays");
        }
        let want = sum(&sum(&exact(a), &sooner(b)), &sum(&sooner(c), &exact(d)));
        assert!(
            on == want,
            "the early mix isn't the sounds' sum, two a frame sooner"
        );
        // The sum is how the voices mix: without the early starts, the four mix as their sum.
        let (off, m) = play(&game(&[a, b, c, d], FRAMES), false, &[]);
        let stats = m.stats;
        assert_eq!((stats.starts, stats.early), (4, 0));
        assert!(off == sum(&sum(&exact(a), &exact(b)), &sum(&exact(c), &exact(d))));
        assert!(on != off);
    }

    /// An early start's mix is the exact mix of the same game with the sound keyed on a frame
    /// sooner: what the game changes later (its volume, its key-off with the depop, a drop for
    /// the DSP's budget, a new sound on its voice) applies at the frame it does, to the voice's
    /// samples a frame on, the decoder's history, the resampler's state and the depop words
    /// carried as the microcode carries them.
    #[test]
    fn an_early_start_mixes_as_the_sound_keyed_a_frame_sooner() {
        let events = |b_on: usize, c_on: usize, d_on: usize| {
            vec![
                (0, A, Cpu::On(sound(A, 0, 0x1_0000))),
                (b_on, B, Cpu::On(sound(B, 1, 0x1_0000))),
                (c_on, C, Cpu::On(sound(C, 2, 0xC123))),
                (12, B, Cpu::Volume(0x3000)),
                (16, B, Cpu::Off),
                (20, C, Cpu::Rekey(sound(C, 3, 0x1_8000))),
                // In a tick's first frame, set whole.
                (28, B, Cpu::On(sound(B, 0, 0x1_0000))),
                (34, C, Cpu::Off),
                (d_on, D, Cpu::On(sound(D, 3, 0xE000))),
                (30, D, Cpu::Drop),
            ]
        };
        let (on, m) = play(&game(&events(5, 9, 23), 40), true, &[]);
        assert_eq!((m.stats.starts, m.stats.early), (6, 3));
        let (sooner, _) = play(&game(&events(4, 8, 22), 40), false, &[]);
        assert!(
            on == sooner,
            "not the mix of the sounds keyed a frame sooner"
        );
        let (exact, _) = play(&game(&events(5, 9, 23), 40), false, &[]);
        assert!(on != exact);
        // B's new sound set whole puts it back in step with the simulation; C's, which kept the
        // resampler's position a frame on from the simulation's, and D, dropped where its
        // resampler stood, stay ahead.
        assert_eq!(m.lead, 1 << C | 1 << D);
    }

    /// What can't start a frame sooner starts as before, and the mix is the exact one: a sound
    /// keyed on in a tick's first frame, on a voice still playing the frame before, the music
    /// stream's, one depopped as it starts, or one after an ARAM write in the same tick.
    #[test]
    fn what_cant_start_early_starts_as_before() {
        let b = |at| (at, B, Cpu::On(sound(B, 1, 0x1_0000)));
        let music = (5, B, Cpu::On(voice(B, BOXES + 0x1_0000, 0x7FFF, 0)));
        let cases: [(&str, Vec<Event>, &[u32]); 5] = [
            ("in a tick's first frame", vec![b(4), b(10)], &[]),
            ("on a playing voice", vec![b(0), b(5)], &[]),
            ("the music's", vec![music], &[]),
            ("depopped", vec![b(5), (5, B, Cpu::Depop)], &[]),
            ("after an ARAM write", vec![b(5)], &[5]),
        ];
        for (what, events, writes) in cases {
            let frames = game(&events, 20);
            let (on, m) = play(&frames, true, writes);
            let stats = m.stats;
            assert_eq!(stats.early, 0, "{what}: moved");
            assert!(
                on == play(&frames, false, writes).0,
                "{what}: not the exact mix"
            );
        }
        // An ARAM write elsewhere in the tick leaves the start early.
        let stats = play(&game(&[b(5)], 20), true, &[4, 6]).1.stats;
        assert_eq!(stats.early, 1);
    }

    /// A mixer restored from its clone goes on mixing exactly what it mixed after the clone
    /// was made (a replay viewer's keyframe), and the two share ARAM's pages until one writes:
    /// a write to one leaves the other's ARAM as it was.
    #[test]
    fn a_restored_mixer_mixes_on_as_it_did() {
        let b = |at, n| (at, B, Cpu::On(sound(B, n, 0x1_0000)));
        let frames = game(&[b(2, 1), b(9, 2), b(17, 3)], 30);
        let mut m = Mixer::new();
        for n in 0..4 {
            fill_varied(&mut m, SOUNDS + 0x1000 * n, n + 1);
        }
        let mut out = Vec::new();
        let none = &mut |_: &mut Mixer, _: &AramWrite| {};
        m.tick(&frames[..12], &[], None, None, Some(&mut out), none);
        let kept = m.clone();
        let mut after = Vec::new();
        m.tick(&frames[12..], &[], None, None, Some(&mut after), none);
        // Mixed on, then restored: the same samples again.
        let mut again = Vec::new();
        m.restore(&kept);
        m.tick(&frames[12..], &[], None, None, Some(&mut again), none);
        assert!(after == again, "the restored mixer mixed otherwise");
        assert!(after.iter().any(|s| *s != [0, 0]), "nothing played");
        // Restored, it shares every page.
        assert!(m.pages().eq(kept.pages()));
        copy(&mut m.aram, SOUNDS, 4, &[1, 2, 3, 4]);
        assert_eq!(kept.aram.get(SOUNDS as usize + 2), {
            let mut fresh = Mixer::new();
            fill_varied(&mut fresh, SOUNDS, 1);
            fresh.aram.get(SOUNDS as usize + 2)
        });
        assert_eq!(m.aram.get(SOUNDS as usize + 2), 3);
        assert_eq!(
            m.pages().zip(kept.pages()).filter(|(a, b)| a != b).count(),
            1
        );
    }

    /// Streaming completed frames mid-tick (`Mixer::mix_ready`) and flushing the tail at tick end
    /// (`Mixer::mix`) produces bit-for-bit identical samples and stats to batch `Mixer::mix`, with
    /// early starts both off and on, across ARAM writes between frames and a deferred disc write
    /// whose file is registered only before tick end.
    #[test]
    fn streaming_mix_ready_matches_batch_mix_bit_for_bit() {
        let events = [
            (0, A, Cpu::On(sound(A, 0, 0x1_0000))),
            (2, B, Cpu::On(sound(B, 1, 0x1_0000))),
            (5, C, Cpu::On(sound(C, 2, 0xC123))),
            (8, B, Cpu::Off),
            (11, D, Cpu::On(sound(D, 3, 0x1_0000))),
        ];
        let frames = game(&events, 16);
        let mut data = Archives::default();
        let raw_id = data.add(melee_data::archive::Archive::raw(&[0x55; 64]));
        for early in [false, true] {
            let mut batch_mixer = Mixer::new();
            let mut stream_mixer = Mixer::new();
            batch_mixer.set_early(early);
            stream_mixer.set_early(early);
            for n in 0..4 {
                fill_varied(&mut batch_mixer, SOUNDS + 0x1000 * n, n + 1);
                fill_varied(&mut stream_mixer, SOUNDS + 0x1000 * n, n + 1);
            }
            // Batch reference: all 16 frames + ARAM writes mixed at once after file 42 is present.
            let mut batch_audio = Audio::default();
            batch_audio.devcom.files.push((42, raw_id));
            let mut batch_log = MixLog::default();
            batch_log.frames.extend_from_slice(&frames);
            batch_log.aram.push(AramWrite {
                frame: 5,
                dest: SOUNDS + 0x5000,
                size: 32,
                from: AramSource::Zero,
            });
            batch_log.aram.push(AramWrite {
                frame: 10,
                dest: SOUNDS + 0x6000,
                size: 64,
                from: AramSource::Disc {
                    entrynum: 42,
                    offset: 0,
                },
            });
            batch_audio.mix = Some(batch_log);
            let mut batch_out = Vec::new();
            batch_mixer.mix(&mut batch_audio, &data, &mut batch_out);

            // Streamed: feed frames one by one, calling `mix_ready` after each. File 42 is NOT
            // registered until after frame 15 (simulating `Session::read_song` running after
            // `next_scene`), so frames 10..15 must defer until tick end.
            let mut stream_audio = Audio {
                mix: Some(MixLog::default()),
                ..Audio::default()
            };
            let mut stream_out = Vec::new();
            let mut streamed_frames = 0usize;
            for (i, &f) in frames.iter().enumerate() {
                let log = stream_audio.mix.as_mut().unwrap();
                if i == 5 {
                    log.aram(SOUNDS + 0x5000, 32, AramSource::Zero);
                }
                if i == 10 {
                    log.aram(
                        SOUNDS + 0x6000,
                        64,
                        AramSource::Disc {
                            entrynum: 42,
                            offset: 0,
                        },
                    );
                }
                log.frames.push(f);
                let n = stream_mixer.mix_ready(&mut stream_audio, &data, &mut stream_out);
                streamed_frames += n;
                // Frame 9 finishes as frame 10 arrives (the missing write is at frame 10);
                // frames 10..15 must defer until file 42 is registered at tick end.
                if i > 10 {
                    assert_eq!(n, 0, "frames at/after missing disc write must defer");
                }
            }
            assert_eq!(
                streamed_frames, 10,
                "frames before missing write streamed live"
            );
            stream_audio.devcom.files.push((42, raw_id));
            stream_mixer.mix(&mut stream_audio, &data, &mut stream_out);

            assert_eq!(
                stream_out, batch_out,
                "early={early}: streamed mix differs from batch mix"
            );
            assert_eq!(stream_mixer.stats.frames, batch_mixer.stats.frames);
            assert_eq!(stream_mixer.stats.early, batch_mixer.stats.early);
            assert_eq!(stream_mixer.stats.missing_files, 0);
            assert_eq!(stream_mixer.stats.drift, 0);
        }
    }

    /// Graceful rollback audio: rolling back over divergent timelines with `rollback_restore` +
    /// `mix_silent` emits zero duplicate samples for replayed ticks, bridges the seam smoothly
    /// without clicks, and converges bit-for-bit with a straight corrected run after
    /// `ROLLBACK_FADE_SAMPLES` (both with `early` off and on).
    #[test]
    fn rollback_restore_and_mix_silent_bridge_seam_and_converge_bit_for_bit() {
        let data = Archives::default();
        // Common prefix (ticks 0..2, 3 frames each = 6 frames): voice A plays continuously.
        // Divergent middle (ticks 2..5, 9 frames):
        //   - mispredicted timeline plays loud voice B (nibble 7)
        //   - corrected timeline plays voice C (nibble 3) instead
        // Tail (ticks 5..8, 9 frames): corrected timeline continues voice A + C.
        let mispredicted = game(
            &[
                (0, A, Cpu::On(sound(A, 0, 0x1_0000))),
                (6, B, Cpu::On(sound(B, 1, 0x1_0000))),
            ],
            15,
        );
        let corrected = game(
            &[
                (0, A, Cpu::On(sound(A, 0, 0x1_0000))),
                (7, C, Cpu::On(sound(C, 2, 0x1_0000))),
                (18, D, Cpu::On(sound(D, 3, 0x1_0000))),
            ],
            24,
        );
        let push_tick = |audio: &mut Audio, chunk: &[MixFrame]| {
            let log = audio.mix.as_mut().unwrap();
            log.frames.extend_from_slice(chunk);
        };

        for early in [false, true] {
            // Straight reference on the corrected timeline (ticks 0..8, 3 frames/tick).
            let mut straight_audio = Audio {
                mix: Some(MixLog::default()),
                ..Audio::default()
            };
            let mut straight_mixer = Mixer::new();
            straight_mixer.set_early(early);
            for n in 0..4 {
                fill_varied(&mut straight_mixer, SOUNDS + 0x1000 * n, n + 1);
            }
            let mut straight_ticks = Vec::new();
            for chunk in corrected.chunks(3) {
                push_tick(&mut straight_audio, chunk);
                let mut tick_out = Vec::new();
                straight_mixer.mix(&mut straight_audio, &data, &mut tick_out);
                straight_ticks.push(tick_out);
            }

            // Rollback run: runs ticks 0..2 (snapshot at tick 2), mispredicts ticks 2..5,
            // rolls back to tick 2, silently catches up ticks 2..5, then emits ticks 5..8.
            let mut rb_audio = Audio {
                mix: Some(MixLog::default()),
                ..Audio::default()
            };
            let mut rb_mixer = Mixer::new();
            rb_mixer.set_early(early);
            for n in 0..4 {
                fill_varied(&mut rb_mixer, SOUNDS + 0x1000 * n, n + 1);
            }
            for chunk in mispredicted[..6].chunks(3) {
                push_tick(&mut rb_audio, chunk);
                let mut out = Vec::new();
                rb_mixer.mix(&mut rb_audio, &data, &mut out);
            }
            let snap_mixer = rb_mixer.clone();
            let mut last_before_rb = [0i16; 2];
            for chunk in mispredicted[6..15].chunks(3) {
                push_tick(&mut rb_audio, chunk);
                let mut out = Vec::new();
                rb_mixer.mix(&mut rb_audio, &data, &mut out);
                last_before_rb = *out.last().unwrap();
            }

            // Roll back to tick 2 and silently catch up ticks 2..5 (9 frames).
            rb_mixer.rollback_restore(&snap_mixer, &mut rb_audio);
            let mut caught_up = 0usize;
            for chunk in corrected[6..15].chunks(3) {
                push_tick(&mut rb_audio, chunk);
                caught_up += rb_mixer.mix_silent(&mut rb_audio, &data);
            }
            assert_eq!(caught_up, 9);
            assert_eq!(rb_mixer.stats.rollbacks, 1);
            assert_eq!(rb_mixer.stats.rollback_frames, 9);

            // Tick 5 (first emitted tick after rollback):
            push_tick(&mut rb_audio, &corrected[15..18]);
            let mut tick5 = Vec::new();
            rb_mixer.mix(&mut rb_audio, &data, &mut tick5);
            assert_eq!(tick5.len(), straight_ticks[5].len());
            // Raw boundary would have jumped; smoothed seam starts continuously at `last_before_rb`.
            let raw_jump = (i32::from(last_before_rb[0]) - i32::from(straight_ticks[5][0][0]))
                .abs()
                .max((i32::from(last_before_rb[1]) - i32::from(straight_ticks[5][0][1])).abs());
            assert!(
                raw_jump > 500,
                "test setup should produce a real waveform jump at seam, got {raw_jump}"
            );
            assert_eq!(
                tick5[0], last_before_rb,
                "first post-rollback sample must start continuously from last heard sample"
            );
            // Past the 3 ms fade (`ROLLBACK_FADE_SAMPLES`), output is bit-exact with straight run.
            assert_eq!(
                &tick5[ROLLBACK_FADE_SAMPLES..],
                &straight_ticks[5][ROLLBACK_FADE_SAMPLES..],
                "early={early}: samples after rollback fade must match straight run bit-for-bit"
            );

            // Subsequent ticks 6 and 7 are 100% bit-exact with the straight run.
            for t in 6..8 {
                push_tick(&mut rb_audio, &corrected[t * 3..(t + 1) * 3]);
                let mut out = Vec::new();
                rb_mixer.mix(&mut rb_audio, &data, &mut out);
                assert_eq!(
                    out, straight_ticks[t],
                    "early={early}: tick {t} diverged from straight run after rollback"
                );
            }
            assert_eq!(rb_mixer.stats.drift, 0);
        }
    }

    /// When a rollback does not change the boundary sample (e.g. visual-only rollback), the seam
    /// clears immediately with zero modification to any sample.
    #[test]
    fn rollback_seam_is_noop_when_audio_unchanged() {
        let data = Archives::default();
        let frames = game(&[(0, A, Cpu::On(sound(A, 0, 0x1_0000)))], 12);
        let mut straight_audio = Audio {
            mix: Some(MixLog::default()),
            ..Audio::default()
        };
        let mut straight = Mixer::new();
        fill_varied(&mut straight, SOUNDS, 1);
        let mut straight_tick3 = Vec::new();
        for (i, chunk) in frames.chunks(3).enumerate() {
            straight_audio
                .mix
                .as_mut()
                .unwrap()
                .frames
                .extend_from_slice(chunk);
            let mut out = Vec::new();
            straight.mix(&mut straight_audio, &data, &mut out);
            if i == 3 {
                straight_tick3 = out;
            }
        }

        let mut rb_audio = Audio {
            mix: Some(MixLog::default()),
            ..Audio::default()
        };
        let mut rb = Mixer::new();
        fill_varied(&mut rb, SOUNDS, 1);
        // Tick 0
        rb_audio
            .mix
            .as_mut()
            .unwrap()
            .frames
            .extend_from_slice(&frames[0..3]);
        rb.mix(&mut rb_audio, &data, &mut Vec::new());
        let snap = rb.clone();
        // Ticks 1..3 (identical inputs)
        for chunk in frames[3..9].chunks(3) {
            rb_audio
                .mix
                .as_mut()
                .unwrap()
                .frames
                .extend_from_slice(chunk);
            rb.mix(&mut rb_audio, &data, &mut Vec::new());
        }
        // Roll back to tick 1, replay ticks 1..3 silently, emit tick 3.
        rb.rollback_restore(&snap, &mut rb_audio);
        for chunk in frames[3..9].chunks(3) {
            rb_audio
                .mix
                .as_mut()
                .unwrap()
                .frames
                .extend_from_slice(chunk);
            rb.mix_silent(&mut rb_audio, &data);
        }
        // Without any injected seam state, silent catch-up must recognize the identical boundary
        // sample on a non-constant waveform and emit tick 3 bit-for-bit identically.
        rb_audio
            .mix
            .as_mut()
            .unwrap()
            .frames
            .extend_from_slice(&frames[9..12]);
        let mut rb_tick3 = Vec::new();
        rb.mix(&mut rb_audio, &data, &mut rb_tick3);
        assert_eq!(rb_tick3, straight_tick3);
        assert!(rb.seam.is_none());
    }

    /// Zero-fill (`AramSource::Zero`) or short-source ARAM writes crossing a page boundary must
    /// zero-fill cleanly instead of panicking on out-of-range slice indexing.
    #[test]
    fn zero_fill_aram_write_crossing_page_boundary_does_not_panic() {
        let mut aram = Aram::new();
        let addr = (PAGE - 16) as u32;
        copy(&mut aram, addr, 64, &[0xAA; 64]);
        assert_eq!(aram.get(PAGE - 16), 0xAA);
        assert_eq!(aram.get(PAGE + 16), 0xAA);

        // Empty source (as `AramSource::Zero` passes) spanning across `PAGE`.
        copy(&mut aram, addr, 64, &[]);
        for off in 0..64 {
            assert_eq!(aram.get(addr as usize + off), 0);
        }

        // Short source exhausting before the page boundary.
        copy(&mut aram, addr, 64, &[0x55; 8]);
        for off in 0..8 {
            assert_eq!(aram.get(addr as usize + off), 0x55);
        }
        for off in 8..64 {
            assert_eq!(aram.get(addr as usize + off), 0);
        }
    }

    /// `Mixer::restore` reuses existing heap allocations (ARAM page vec, DSP scratch/PB buffers,
    /// `prev` box) in place instead of reallocating them on every restore.
    #[test]
    fn mixer_restore_reuses_buffers_in_place() {
        let mut m = Mixer::new();
        m.mem.pbs = vec![1; VOICES * PB_BYTES as usize + 0x40];
        let snap = m.clone();
        let pbs_ptr = m.mem.pbs.as_ptr();
        let scratch_ptr = m.mem.scratch.as_ptr();
        let prev_ptr: *const _ = &*m.prev;
        let pages_ptr = m.aram.pages.as_ptr();
        m.mem.pbs[0] = 99;
        m.restore(&snap);
        assert_eq!(m.mem.pbs[0], 1);
        assert_eq!(m.mem.pbs.as_ptr(), pbs_ptr);
        assert_eq!(m.mem.scratch.as_ptr(), scratch_ptr);
        assert_eq!(&*m.prev as *const _, prev_ptr);
        assert_eq!(m.aram.pages.as_ptr(), pages_ptr);
    }

    /// Empty ticks and back-to-back rollbacks before audio is emitted preserve the true last
    /// emitted sample and restore `MixLog::pending_list()` cleanly.
    #[test]
    fn rollback_preserves_seam_across_empty_ticks_and_restores_pending_list() {
        let data = Archives::default();
        let mut frames = game(&[(0, A, Cpu::On(sound(A, 0, 0x1_0000)))], 6);
        let mut audio = Audio {
            mix: Some(MixLog::default()),
            ..Audio::default()
        };
        let mut m = Mixer::new();
        fill_varied(&mut m, SOUNDS, 1);

        let list_a = List {
            mode: 0,
            aux_a: true,
            aux_b: false,
        };
        let list_b = List {
            mode: 1,
            aux_a: false,
            aux_b: false,
        };
        audio.mix.as_mut().unwrap().reset_to(Some(list_a));
        audio
            .mix
            .as_mut()
            .unwrap()
            .frames
            .extend_from_slice(&frames[0..3]);
        let mut first_out = Vec::new();
        m.mix(&mut audio, &data, &mut first_out);
        let snap = m.clone();
        assert_eq!(snap.next_list, Some(list_a));

        // Mispredicted timeline changes pending list and emits a loud sample.
        audio.mix.as_mut().unwrap().reset_to(Some(list_b));
        audio
            .mix
            .as_mut()
            .unwrap()
            .frames
            .extend_from_slice(&frames[3..6]);
        let mut mis_out = Vec::new();
        m.mix(&mut audio, &data, &mut mis_out);
        let heard = *mis_out.last().unwrap();
        assert_ne!(heard, [0, 0]);

        // Rollback #1, then an empty tick (0 frames), then rollback #2 with stale frames in log.
        m.rollback_restore(&snap, &mut audio);
        assert_eq!(audio.mix.as_ref().unwrap().pending_list(), Some(list_a));
        let mut empty = Vec::new();
        m.mix(&mut audio, &data, &mut empty);
        assert!(empty.is_empty());

        // Stale unmixed frame in abandoned timeline is discarded by rollback #2.
        audio.mix.as_mut().unwrap().frames.push(frames[3]);
        m.rollback_restore(&snap, &mut audio);
        assert!(audio.mix.as_ref().unwrap().frames.is_empty());
        assert_eq!(audio.mix.as_ref().unwrap().pending_list(), Some(list_a));

        // Next emitted silent frames must start from `heard` and converge bit-for-bit with a fresh
        // restore from `snap` after `ROLLBACK_FADE_SAMPLES`.
        for f in &mut frames[3..6] {
            f.pbs[A].state = 0;
        }
        let mut expected_m = snap.clone();
        let mut expected_audio = Audio {
            mix: Some(MixLog::default()),
            ..Audio::default()
        };
        expected_audio.mix.as_mut().unwrap().reset_to(Some(list_a));
        expected_audio
            .mix
            .as_mut()
            .unwrap()
            .frames
            .extend_from_slice(&frames[3..6]);
        let mut expected = Vec::new();
        expected_m.mix(&mut expected_audio, &data, &mut expected);

        audio
            .mix
            .as_mut()
            .unwrap()
            .frames
            .extend_from_slice(&frames[3..6]);
        let mut out = Vec::new();
        m.mix(&mut audio, &data, &mut out);
        assert_eq!(out[0], heard);
        assert_eq!(
            &out[ROLLBACK_FADE_SAMPLES..],
            &expected[ROLLBACK_FADE_SAMPLES..]
        );
        // The added seam offset (`out - expected`) starts at `heard - expected[0]`, decays
        // smoothly over `ROLLBACK_FADE_SAMPLES`, and is zero thereafter.
        let offsets: Vec<i32> = out[..=ROLLBACK_FADE_SAMPLES]
            .iter()
            .zip(&expected[..=ROLLBACK_FADE_SAMPLES])
            .map(|(a, b)| i32::from(a[0]) - i32::from(b[0]))
            .collect();
        let raw_step = (i32::from(heard[0]) - i32::from(expected[0][0])).abs();
        let max_offset_step = offsets
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .max()
            .unwrap();
        assert!(
            max_offset_step <= raw_step / 16 + 2,
            "seam offset step too steep: max_offset_step={max_offset_step} for raw_step={raw_step}"
        );
    }

    #[test]
    fn rollback_restore_initializes_missing_log_and_preserves_zero_frame_boundary() {
        let data = Archives::default();
        let frames = game(&[(0, A, Cpu::On(sound(A, 0, 0x1_0000)))], 6);
        let mut m = Mixer::new();
        fill_varied(&mut m, SOUNDS, 1);
        let list_a = List {
            mode: 0,
            aux_a: false,
            aux_b: false,
        };
        let mut audio = Audio {
            mix: Some(MixLog::default()),
            ..Audio::default()
        };
        audio.mix.as_mut().unwrap().reset_to(Some(list_a));
        audio
            .mix
            .as_mut()
            .unwrap()
            .frames
            .extend_from_slice(&frames[0..3]);
        let mut init_out = Vec::new();
        m.mix(&mut audio, &data, &mut init_out);
        let snap = m.clone();

        // Straight reference for frames 3..6 without any rollback.
        let mut ref_m = snap.clone();
        let mut ref_audio = Audio {
            mix: Some(MixLog::default()),
            ..Audio::default()
        };
        ref_audio.mix.as_mut().unwrap().reset_to(Some(list_a));
        ref_audio
            .mix
            .as_mut()
            .unwrap()
            .frames
            .extend_from_slice(&frames[3..6]);
        let mut expected = Vec::new();
        ref_m.mix(&mut ref_audio, &data, &mut expected);
        assert_ne!(expected[0], *init_out.last().unwrap());

        // Rollback onto a fresh `Audio` clone (`mix == None`) with zero intervening AX frames:
        // must recreate `audio.mix`, keep `next_list`, and emit bit-for-bit identical PCM.
        let mut cloned_audio = Audio::default();
        assert!(cloned_audio.mix.is_none());
        m.rollback_restore(&snap, &mut cloned_audio);
        assert_eq!(
            cloned_audio
                .mix
                .as_ref()
                .expect("rollback_restore must initialize audio.mix")
                .pending_list(),
            Some(list_a)
        );
        cloned_audio
            .mix
            .as_mut()
            .unwrap()
            .frames
            .extend_from_slice(&frames[3..6]);
        let mut actual = Vec::new();
        m.mix(&mut cloned_audio, &data, &mut actual);
        assert_eq!(
            actual, expected,
            "zero-AX-frame audio-identical rollback must not modify PCM"
        );

        // Verify page-spanning overlapping `Aram::copy_within` in both directions and >16 KiB,
        // using a non-periodic pattern across 256-byte blocks so reversed copy direction fails.
        let mut aram = Aram::new();
        let pat: Vec<u8> = (0..0x9500usize)
            .map(|i| (((i ^ (i >> 8) ^ (i >> 16)).wrapping_mul(13) + 7) & 0xFF) as u8)
            .collect();
        let src = PAGE - 0x1000;
        let dest_up = PAGE - 0x800;
        aram.write(src, pat.len(), |i, out| {
            out.copy_from_slice(&pat[i..i + out.len()]);
        });
        aram.copy_within(src, dest_up, pat.len());
        let mut got = vec![0u8; pat.len()];
        aram.read_into(dest_up, &mut got);
        assert_eq!(got, pat);
        // Overlapping downward move back to `src`.
        aram.copy_within(dest_up, src, pat.len());
        aram.read_into(src, &mut got);
        assert_eq!(got, pat);
    }

    #[test]
    fn mix_discard_matches_mix_on_next_audible_block() {
        let data = Archives::default();
        let frames = game(&[(0, A, Cpu::On(sound(A, 0, 0x1_0000)))], 6);
        let list_a = List {
            mode: 0,
            aux_a: false,
            aux_b: false,
        };
        let mut ref_m = Mixer::new();
        fill_varied(&mut ref_m, SOUNDS, 1);
        let mut disc_m = ref_m.clone();

        let mut ref_audio = Audio {
            mix: Some(MixLog::default()),
            ..Audio::default()
        };
        ref_audio.mix.as_mut().unwrap().reset_to(Some(list_a));
        ref_audio
            .mix
            .as_mut()
            .unwrap()
            .frames
            .extend_from_slice(&frames[0..3]);
        let mut disc_audio = Audio {
            mix: Some(MixLog::default()),
            ..Audio::default()
        };
        disc_audio.mix.as_mut().unwrap().reset_to(Some(list_a));
        disc_audio
            .mix
            .as_mut()
            .unwrap()
            .frames
            .extend_from_slice(&frames[0..3]);

        let mut discarded = Vec::new();
        ref_m.mix(&mut ref_audio, &data, &mut discarded);
        assert_eq!(disc_m.mix_discard(&mut disc_audio, &data), 3);
        assert_eq!(disc_m.stats.rollback_frames, 0);
        assert_eq!(disc_m.last_out, ref_m.last_out);

        ref_audio
            .mix
            .as_mut()
            .unwrap()
            .frames
            .extend_from_slice(&frames[3..6]);
        disc_audio
            .mix
            .as_mut()
            .unwrap()
            .frames
            .extend_from_slice(&frames[3..6]);
        let mut ref_out = Vec::new();
        let mut disc_out = Vec::new();
        ref_m.mix(&mut ref_audio, &data, &mut ref_out);
        disc_m.mix(&mut disc_audio, &data, &mut disc_out);
        assert!(!ref_out.is_empty());
        assert_eq!(disc_out, ref_out);
    }
}
