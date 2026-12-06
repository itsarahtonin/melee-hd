// SPDX-License-Identifier: GPL-3.0-or-later
// Follows Dolphin's DSP HLE of the AX microcode (AX.cpp, AXVoice.h) and its DSP accelerator
// (DSPAccelerator.cpp), GPL-2.0-or-later.
// Ported from ssbm-rs's ssbm-ax at the melee-hd-base tag.

//! The AX microcode, the DSP program that mixes the game's sound: each 5 ms frame the CPU sends it
//! a command list; it reads each voice's parameter block (PB) from main memory, decodes its
//! samples from ARAM (ADPCM or PCM, through the DSP's accelerator), resamples them, applies the
//! volume envelope and mixes them into its main and auxiliary buses, which it then hands back to
//! main memory for the CPU's effects and for the audio interface.

mod accelerator;
pub mod coefs;
mod pb;

use accelerator::Accelerator;
pub use pb::Pb;

/// What the DSP reads and writes: main memory, by physical address, and ARAM.
pub trait Bus {
    fn read(&self, addr: u32, out: &mut [u8]);
    fn write(&mut self, addr: u32, data: &[u8]);
    fn aram(&self, addr: u32) -> u8;
}

/// The early AX microcode (Melee's, and many games' of its time): its PBs have no low-pass filter
/// and it reads mixer control bits its own way.
pub const CRC_EARLY: u32 = 0x4E8A_8B21;

/// Dolphin's hash of a microcode, by which it tells them apart.
pub fn ucode_crc(ucode: &[u8]) -> u32 {
    ucode
        .iter()
        .fold(0u32, |crc, &b| (crc ^ u32::from(b)).rotate_left(3))
}

const SAMPLES: usize = 5 * 32;

/// Which buses a voice mixes into, and which of those ramp their volume.
mod mix {
    pub const MAIN_L: u32 = 0x000001;
    pub const MAIN_R: u32 = 0x000004;
    pub const MAIN_S: u32 = 0x000010;
    pub const AUXA_L: u32 = 0x000040;
    pub const AUXA_R: u32 = 0x000100;
    pub const AUXA_S: u32 = 0x000400;
    pub const AUXB_L: u32 = 0x001000;
    pub const AUXB_R: u32 = 0x004000;
    pub const AUXB_S: u32 = 0x010000;
    pub const ALL_RAMPS: u32 = 0xAAAAAA;
}

/// The buses, in Dolphin's order: main, aux A and aux B, each left, right and surround.
const MAIN_L: usize = 0;
const MAIN_R: usize = 1;
const MAIN_S: usize = 2;
const AUXA_L: usize = 3;
const AUXB_L: usize = 6;
const AUXB_R: usize = 7;
const AUXB_S: usize = 8;

/// The microcode's state between command lists.
pub struct Ax {
    crc: u32,
    /// The polyphase resampler's coefficients, when there are any (else it's linear).
    coeffs: Option<std::sync::Arc<[i16]>>,
    buffers: [[i32; SAMPLES]; 9],
    compressor_pos: u32,
    /// Reusable buffer for command lists exceeding the 64-word inline stack array.
    heap_list: Vec<u16>,
}

impl Clone for Ax {
    fn clone(&self) -> Self {
        Self {
            crc: self.crc,
            coeffs: self.coeffs.clone(),
            buffers: self.buffers,
            compressor_pos: self.compressor_pos,
            // Scratch buffer is not architectural DSP state; do not allocate on clones/restores.
            heap_list: Vec::new(),
        }
    }

    fn clone_from(&mut self, source: &Self) {
        self.crc = source.crc;
        self.coeffs.clone_from(&source.coeffs);
        self.buffers = source.buffers;
        self.compressor_pos = source.compressor_pos;
        self.heap_list.clear();
    }
}

fn be16(b: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([b[at], b[at + 1]])
}

fn be32(b: &[u8], at: usize) -> i32 {
    i32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn clamp_s16(v: i64) -> i16 {
    v.clamp(-0x8000, 0x7FFF) as i16
}

fn hilo(hi: u16, lo: u16) -> u32 {
    u32::from(hi) << 16 | u32::from(lo)
}

impl Ax {
    /// The microcode with hash `crc`, resampling with `coeffs` (0x800 of them) or linearly.
    pub fn new(crc: u32, coeffs: Option<Vec<i16>>) -> Self {
        Ax {
            crc,
            coeffs: coeffs.map(std::sync::Arc::from),
            buffers: [[0; SAMPLES]; 9],
            compressor_pos: 0,
            heap_list: Vec::new(),
        }
    }

    pub fn crc(&self) -> u32 {
        self.crc
    }

    fn read_words_into(bus: &dyn Bus, addr: u32, out: &mut [u16]) {
        const CHUNK: usize = SAMPLES;
        let mut buf = [0u8; CHUNK * 2];
        let mut done = 0;
        while done < out.len() {
            let n = (out.len() - done).min(CHUNK);
            let b = &mut buf[..2 * n];
            bus.read(addr.wrapping_add((2 * done) as u32), b);
            for i in 0..n {
                out[done + i] = be16(b, 2 * i);
            }
            done += n;
        }
    }

    fn read_samples_into(bus: &dyn Bus, addr: u32, out: &mut [i32]) {
        const CHUNK: usize = SAMPLES;
        let mut buf = [0u8; CHUNK * 4];
        let mut done = 0;
        while done < out.len() {
            let n = (out.len() - done).min(CHUNK);
            let b = &mut buf[..4 * n];
            bus.read(addr.wrapping_add((4 * done) as u32), b);
            for i in 0..n {
                out[done + i] = be32(b, 4 * i);
            }
            done += n;
        }
    }

    fn write_samples(bus: &mut dyn Bus, addr: u32, samples: &[i32]) {
        const CHUNK: usize = SAMPLES;
        let mut buf = [0u8; CHUNK * 4];
        let mut done = 0;
        while done < samples.len() {
            let n = (samples.len() - done).min(CHUNK);
            let b = &mut buf[..4 * n];
            for (i, &s) in samples[done..done + n].iter().enumerate() {
                b[4 * i..4 * i + 4].copy_from_slice(&s.to_be_bytes());
            }
            bus.write(addr.wrapping_add((4 * done) as u32), b);
            done += n;
        }
    }

    /// Runs the command list of `size` words at `addr`.
    pub fn run(&mut self, bus: &mut dyn Bus, addr: u32, size: u16) {
        const MAX_LIST_LINKS: usize = 64;
        const MAX_PBS: usize = 4096;
        // Upper bound on accelerator sample reads across an entire 5 ms audio frame (~50x retail
        // 64-voice max), shared across all `0x03` commands and `0x0D` list links.
        const MAX_FRAME_READS: usize = 2_000_000;
        let mut inline_list = [0u16; 64];
        let mut heap_list = std::mem::take(&mut self.heap_list);
        let mut list_len = usize::from(size);
        if list_len <= inline_list.len() {
            Self::read_words_into(bus, addr, &mut inline_list[..list_len]);
        } else {
            heap_list.resize(list_len, 0);
            Self::read_words_into(bus, addr, &mut heap_list);
        }
        let mut at = 0usize;
        let mut pb_addr = 0;
        let mut links = 0usize;
        let mut pbs_left = MAX_PBS;
        let mut reads_left = MAX_FRAME_READS;
        loop {
            let next =
                |at: &mut usize, inline: &[u16; 64], heap: &[u16], len: usize| -> Option<u16> {
                    let slice = if len <= inline.len() {
                        &inline[..len]
                    } else {
                        heap
                    };
                    let v = *slice.get(*at)?;
                    *at += 1;
                    Some(v)
                };
            let Some(cmd) = next(&mut at, &inline_list, &heap_list, list_len) else {
                break;
            };
            let next_u32 =
                |at: &mut usize, inline: &[u16; 64], heap: &[u16], len: usize| -> Option<u32> {
                    let hi = next(at, inline, heap, len)?;
                    let lo = next(at, inline, heap, len)?;
                    Some(hilo(hi, lo))
                };
            match cmd {
                0x00 => {
                    let Some(a) = next_u32(&mut at, &inline_list, &heap_list, list_len) else {
                        break;
                    };
                    self.setup(bus, a);
                }
                0x01 => {
                    let Some(a) = next_u32(&mut at, &inline_list, &heap_list, list_len) else {
                        break;
                    };
                    let (Some(v0), Some(v1), Some(v2)) = (
                        next(&mut at, &inline_list, &heap_list, list_len),
                        next(&mut at, &inline_list, &heap_list, list_len),
                        next(&mut at, &inline_list, &heap_list, list_len),
                    ) else {
                        break;
                    };
                    self.download_and_mix(bus, a, [v0, v1, v2]);
                }
                0x02 => {
                    let Some(a) = next_u32(&mut at, &inline_list, &heap_list, list_len) else {
                        break;
                    };
                    pb_addr = a;
                }
                0x03 => self.process_pbs(bus, pb_addr, &mut pbs_left, &mut reads_left),
                0x04 | 0x05 => {
                    let Some(write) = next_u32(&mut at, &inline_list, &heap_list, list_len) else {
                        break;
                    };
                    let Some(read) = next_u32(&mut at, &inline_list, &heap_list, list_len) else {
                        break;
                    };
                    self.mix_aux(bus, usize::from(cmd - 0x04), write, read);
                }
                0x06 => {
                    let Some(a) = next_u32(&mut at, &inline_list, &heap_list, list_len) else {
                        break;
                    };
                    self.upload_lrs(bus, a);
                }
                0x07 => {
                    let Some(a) = next_u32(&mut at, &inline_list, &heap_list, list_len) else {
                        break;
                    };
                    self.set_main_lr(bus, a);
                }
                0x08 => {
                    if at.checked_add(10).is_none_or(|end| end > list_len) {
                        break;
                    }
                    at += 10;
                }
                0x09 => {
                    let Some(read) = next_u32(&mut at, &inline_list, &heap_list, list_len) else {
                        break;
                    };
                    self.mix_aux(bus, 1, 0, read);
                }
                0x0A..=0x0C => {}
                0x0D => {
                    if links >= MAX_LIST_LINKS {
                        break;
                    }
                    links += 1;
                    let Some(a) = next_u32(&mut at, &inline_list, &heap_list, list_len) else {
                        break;
                    };
                    let Some(next_len) = next(&mut at, &inline_list, &heap_list, list_len) else {
                        break;
                    };
                    list_len = usize::from(next_len);
                    if list_len <= inline_list.len() {
                        Self::read_words_into(bus, a, &mut inline_list[..list_len]);
                    } else {
                        heap_list.resize(list_len, 0);
                        Self::read_words_into(bus, a, &mut heap_list);
                    }
                    at = 0;
                }
                0x0E => {
                    let Some(surround) = next_u32(&mut at, &inline_list, &heap_list, list_len)
                    else {
                        break;
                    };
                    let Some(lr) = next_u32(&mut at, &inline_list, &heap_list, list_len) else {
                        break;
                    };
                    self.output(bus, lr, surround);
                }
                0x10 => {
                    let Some(up) = next_u32(&mut at, &inline_list, &heap_list, list_len) else {
                        break;
                    };
                    let Some(down) = next_u32(&mut at, &inline_list, &heap_list, list_len) else {
                        break;
                    };
                    self.mix_auxb_lr(bus, up, down);
                }
                0x11 => {
                    let Some(a) = next_u32(&mut at, &inline_list, &heap_list, list_len) else {
                        break;
                    };
                    self.set_opposite_lr(bus, a);
                }
                0x12 => {
                    let (Some(threshold), Some(frames), Some(table)) = (
                        next(&mut at, &inline_list, &heap_list, list_len),
                        next(&mut at, &inline_list, &heap_list, list_len),
                        next_u32(&mut at, &inline_list, &heap_list, list_len),
                    ) else {
                        break;
                    };
                    self.compressor(bus, threshold, u32::from(frames), table);
                }
                0x13 => {
                    let mut a = [0u32; 6];
                    let mut ok = true;
                    for slot in &mut a {
                        let Some(v) = next_u32(&mut at, &inline_list, &heap_list, list_len) else {
                            ok = false;
                            break;
                        };
                        *slot = v;
                    }
                    if !ok {
                        break;
                    }
                    self.send_aux_and_mix(bus, &a);
                }
                // 0x0F ends the list, as does anything unknown.
                _ => break,
            }
        }
        self.heap_list = heap_list;
    }

    fn setup(&mut self, bus: &dyn Bus, addr: u32) {
        let mut init = [0u16; 27];
        Self::read_words_into(bus, addr, &mut init);
        for (i, buf) in self.buffers.iter_mut().enumerate() {
            let value = (u32::from(init[3 * i]) << 16 | u32::from(init[3 * i + 1])) as i32;
            let delta = init[3 * i + 2] as i16;
            for (j, s) in buf.iter_mut().enumerate() {
                *s = if value == 0 {
                    0
                } else {
                    value.wrapping_add(j as i32 * i32::from(delta))
                };
            }
        }
    }

    fn download_and_mix(&mut self, bus: &dyn Bus, addr: u32, vols: [u16; 3]) {
        // Three groups (main, aux A, aux B) of three buses, all from the same samples.
        let mut samples = [0i32; 3 * SAMPLES];
        Self::read_samples_into(bus, addr, &mut samples);
        for (group, &vol) in vols.iter().enumerate() {
            for ch in 0..3 {
                for k in 0..SAMPLES {
                    let s = (i64::from(samples[ch * SAMPLES + k]) * i64::from(vol)) >> 15;
                    let b = &mut self.buffers[group * 3 + ch][k];
                    *b = b.wrapping_add(s as i32);
                }
            }
        }
    }

    fn mix_control(&self, mixer_control: u16) -> u32 {
        let mc = u32::from(mixer_control);
        let mut r = 0;
        if self.crc == CRC_EARLY {
            if mc & 0x10 != 0 {
                // Dolby Pro Logic II.
                r |= mix::MAIN_L | mix::MAIN_R;
                if mc & 0x6 == 0 {
                    r |= mix::AUXB_L | mix::AUXB_R;
                }
                if mc & 0x7 == 1 {
                    r |= mix::AUXA_L | mix::AUXA_R | mix::AUXA_S;
                }
            } else {
                r |= mix::MAIN_L | mix::MAIN_R;
                if mc & 1 != 0 {
                    r |= mix::AUXA_L | mix::AUXA_R;
                }
                if mc & 2 != 0 {
                    r |= mix::AUXB_L | mix::AUXB_R;
                }
                if mc & 4 != 0 {
                    r |= mix::MAIN_S;
                    if r & mix::AUXA_L != 0 {
                        r |= mix::AUXA_S;
                    }
                    if r & mix::AUXB_L != 0 {
                        r |= mix::AUXB_S;
                    }
                }
            }
            if mc & 8 != 0 {
                r |= mix::ALL_RAMPS;
            }
        } else {
            // Later microcodes: a bit per bus and ramp.
            let bits = [
                (0x0001, mix::MAIN_L),
                (0x0002, mix::MAIN_R),
                (0x0004, mix::MAIN_S),
                (0x0008, 0x2 | 0x8 | 0x20),
                (0x0010, mix::AUXA_L),
                (0x0020, mix::AUXA_R),
                (0x0040, 0x80 | 0x200),
                (0x0080, mix::AUXA_S),
                (0x0100, 0x800),
                (0x0200, mix::AUXB_L),
                (0x0400, mix::AUXB_R),
                (0x0800, 0x2000 | 0x8000),
                (0x1000, mix::AUXB_S),
                (0x2000, 0x20000),
            ];
            for (bit, flags) in bits {
                if mc & bit != 0 {
                    r |= flags;
                }
            }
        }
        r
    }

    fn process_pbs(
        &mut self,
        bus: &mut dyn Bus,
        mut addr: u32,
        pbs_left: &mut usize,
        reads_left: &mut usize,
    ) {
        let has_lpf = self.crc != CRC_EARLY;
        let mut updates = [0u16; 64];
        // Brent's cycle detector (O(1) space, zero allocations) stops any cyclic PB list (self-loop,
        // 2-node A->B->A, or longer) promptly instead of mixing each PB thousands of times.
        let mut tortoise = addr;
        let mut power = 1usize;
        let mut lam = 0usize;
        while addr != 0 && *pbs_left > 0 && *reads_left > 0 {
            *pbs_left -= 1;
            let mut pb = Pb::read(bus, addr, has_lpf);
            let has_updates = pb.w[pb::UPDATES_NUM..pb::UPDATES_NUM + 5]
                .iter()
                .any(|&n| n != 0);
            if has_updates {
                Self::read_words_into(
                    bus,
                    hilo(pb.w[pb::UPDATES_DATA], pb.w[pb::UPDATES_DATA + 1]),
                    &mut updates,
                );
                for ms in 0..5 {
                    pb.apply_updates(ms, &updates);
                    let mctrl = self.mix_control(pb.w[pb::MIXER_CONTROL]);
                    self.voice(bus, &mut pb, ms * 32, mctrl, reads_left);
                    if *reads_left == 0 {
                        break;
                    }
                }
            } else if pb.w[pb::RUNNING] == 1 {
                let mctrl = self.mix_control(pb.w[pb::MIXER_CONTROL]);
                for ms in 0..5 {
                    self.voice(bus, &mut pb, ms * 32, mctrl, reads_left);
                    if *reads_left == 0 {
                        break;
                    }
                }
            }
            pb.write(bus, addr, has_lpf);
            let next = hilo(pb.w[pb::NEXT_PB], pb.w[pb::NEXT_PB + 1]);
            if next == addr || next == tortoise {
                break;
            }
            lam += 1;
            if lam == power {
                tortoise = addr;
                power *= 2;
                lam = 0;
            }
            addr = next;
        }
    }

    /// One millisecond (32 samples) of a voice, into the buses from sample `at`.
    fn voice(&mut self, bus: &dyn Bus, pb: &mut Pb, at: usize, mctrl: u32, reads_left: &mut usize) {
        const N: usize = 32;
        if pb.w[pb::RUNNING] != 1 {
            return;
        }
        let mut samples = [0i16; N];
        self.input_samples(bus, pb, &mut samples, reads_left);
        // The volume envelope, signed on the GameCube.
        for s in &mut samples {
            let volume = i32::from(pb.w[pb::VOL_ENV] as i16);
            *s = clamp_s16(i64::from((i32::from(*s) * volume) >> 15));
            pb.w[pb::VOL_ENV] = pb.w[pb::VOL_ENV].wrapping_add(pb.w[pb::VOL_ENV + 1]);
        }
        if pb.w[pb::LPF] != 0 {
            let (a0, b0) = (
                i32::from(pb.w[pb::LPF + 2]),
                i32::from(pb.w[pb::LPF + 3] as i16),
            );
            for s in &mut samples {
                let yn1 = i32::from(pb.w[pb::LPF + 1] as i16);
                let sum = a0
                    .wrapping_mul(i32::from(*s))
                    .wrapping_add(b0.wrapping_mul(yn1));
                let v = clamp_s16(i64::from(sum >> 15));
                *s = v;
                pb.w[pb::LPF + 1] = v as u16;
            }
        }
        // (bus flag, buffer, mixer volume word, dpop word)
        let targets = [
            (mix::MAIN_L, MAIN_L, pb::MIX_MAIN_L, pb::DPOP_MAIN_L),
            (mix::MAIN_R, MAIN_R, pb::MIX_MAIN_R, pb::DPOP_MAIN_R),
            (mix::MAIN_S, MAIN_S, pb::MIX_MAIN_S, pb::DPOP_MAIN_S),
            (mix::AUXA_L, AUXA_L, pb::MIX_AUXA_L, pb::DPOP_AUXA_L),
            (mix::AUXA_R, AUXA_L + 1, pb::MIX_AUXA_R, pb::DPOP_AUXA_R),
            (mix::AUXA_S, AUXA_L + 2, pb::MIX_AUXA_S, pb::DPOP_AUXA_S),
            (mix::AUXB_L, AUXB_L, pb::MIX_AUXB_L, pb::DPOP_AUXB_L),
            (mix::AUXB_R, AUXB_R, pb::MIX_AUXB_R, pb::DPOP_AUXB_R),
            (mix::AUXB_S, AUXB_S, pb::MIX_AUXB_S, pb::DPOP_AUXB_S),
        ];
        for (flag, buf, vol, dpop) in targets {
            if mctrl & flag == 0 {
                continue;
            }
            let ramp = mctrl & (flag << 1) != 0;
            let delta = if ramp { pb.w[vol + 1] } else { 0 };
            let out = &mut self.buffers[buf][at..at + N];
            for (o, &s) in out.iter_mut().zip(&samples) {
                let v = clamp_s16((i64::from(s) * i64::from(pb.w[vol])) >> 15);
                *o = o.wrapping_add(i32::from(v));
                pb.w[vol] = pb.w[vol].wrapping_add(delta);
                pb.w[dpop] = v as u16;
            }
        }
    }

    /// A voice's samples for one millisecond, read through the accelerator and resampled.
    fn input_samples(
        &self,
        bus: &dyn Bus,
        pb: &mut Pb,
        out: &mut [i16; 32],
        reads_left: &mut usize,
    ) {
        let mut acc = Accelerator::setup(pb);
        let coeffs = self.coeffs.as_deref().and_then(|c| {
            let off = usize::from(pb.w[pb::COEF_SELECT]).checked_mul(0x200)?;
            let end = off.checked_add(0x200)?;
            c.get(off..end)
        });
        let ratio = hilo(pb.w[pb::SRC_RATIO], pb.w[pb::SRC_RATIO + 1]);
        let mut pos = u32::from(pb.w[pb::SRC_FRAC]);
        let src_type = pb.w[pb::SRC_TYPE];
        let mut last = [0i16; 4];
        for (k, l) in last.iter_mut().enumerate() {
            *l = pb.w[pb::SRC_LAST + k] as i16;
        }
        let mut read = |pb: &mut Pb| -> Option<i16> {
            if *reads_left == 0 {
                return None;
            }
            *reads_left -= 1;
            Some(acc.read_sample(bus, pb) as i16)
        };
        if let (Some(c), 0) = (coeffs, src_type) {
            let mut temp = last;
            let mut idx = 4u32;
            for o in out.iter_mut() {
                pos = pos.wrapping_add(ratio);
                while pos >= 0x10000 {
                    let Some(sample) = read(pb) else {
                        pos &= 0xFFFF;
                        break;
                    };
                    temp[(idx & 3) as usize] = sample;
                    idx = idx.wrapping_add(1);
                    pos -= 0x10000;
                }
                let frac = usize::from((((pos & 0xFFFF) >> 9) << 2) as u16);
                let mut acc_sum = 0i64;
                for k in 0..4 {
                    acc_sum += i64::from(temp[(idx & 3) as usize]) * i64::from(c[frac + k]);
                    idx = idx.wrapping_add(1);
                }
                *o = (acc_sum >> 15).clamp(-0x8000, 0x7FFF) as i16;
            }
            for k in (0..4).rev() {
                idx = idx.wrapping_sub(1);
                last[k] = temp[(idx & 3) as usize];
            }
        } else if src_type == 0 || src_type == 1 {
            let mut temp = last;
            let mut idx = 4u32;
            for o in out.iter_mut() {
                pos = pos.wrapping_add(ratio);
                while pos >= 0x10000 {
                    let Some(sample) = read(pb) else {
                        pos &= 0xFFFF;
                        break;
                    };
                    temp[(idx & 3) as usize] = sample;
                    idx = idx.wrapping_add(1);
                    pos -= 0x10000;
                }
                let frac = (pos & 0xFFFF) as u16;
                let inv = frac.wrapping_neg();
                if frac != 0 {
                    let s0 = i32::from(temp[(idx & 3) as usize]);
                    let s1 = i32::from(temp[((idx + 1) & 3) as usize]);
                    *o = ((i64::from(s0) * i64::from(inv) + i64::from(s1) * i64::from(frac)) >> 16)
                        as i16;
                    idx = idx.wrapping_add(4);
                } else {
                    *o = temp[(idx & 3) as usize];
                    idx = idx.wrapping_add(4);
                }
            }
            for k in (0..4).rev() {
                idx = idx.wrapping_sub(1);
                last[k] = temp[(idx & 3) as usize];
            }
        } else {
            for o in out.iter_mut() {
                *o = read(pb).unwrap_or(0);
            }
            last.copy_from_slice(&out[out.len() - 4..]);
        }
        for (k, l) in last.iter().enumerate() {
            pb.w[pb::SRC_LAST + k] = *l as u16;
        }
        pb.w[pb::SRC_FRAC] = (pos & 0xFFFF) as u16;
        acc.store(pb);
    }

    fn mix_aux(&mut self, bus: &mut dyn Bus, aux: usize, write: u32, read: u32) {
        let first = if aux == 0 { AUXA_L } else { AUXB_L };
        if write != 0 {
            for i in 0..3 {
                Self::write_samples(
                    bus,
                    write.wrapping_add((i * SAMPLES * 4) as u32),
                    &self.buffers[first + i],
                );
            }
        }
        let mut back = [0i32; 3 * SAMPLES];
        Self::read_samples_into(bus, read, &mut back);
        for ch in 0..3 {
            for k in 0..SAMPLES {
                let b = &mut self.buffers[MAIN_L + ch][k];
                *b = b.wrapping_add(back[ch * SAMPLES + k]);
            }
        }
    }

    fn upload_lrs(&self, bus: &mut dyn Bus, addr: u32) {
        for i in 0..3 {
            Self::write_samples(
                bus,
                addr.wrapping_add((i * SAMPLES * 4) as u32),
                &self.buffers[MAIN_L + i],
            );
        }
    }

    fn set_main_lr(&mut self, bus: &dyn Bus, addr: u32) {
        let mut s = [0i32; SAMPLES];
        Self::read_samples_into(bus, addr, &mut s);
        self.buffers[MAIN_L].copy_from_slice(&s);
        self.buffers[MAIN_R].copy_from_slice(&s);
        self.buffers[MAIN_S] = [0; SAMPLES];
    }

    fn set_opposite_lr(&mut self, bus: &dyn Bus, addr: u32) {
        let mut s = [0i32; SAMPLES];
        Self::read_samples_into(bus, addr, &mut s);
        for (k, &v) in s.iter().enumerate() {
            self.buffers[MAIN_L][k] = v.wrapping_neg();
            self.buffers[MAIN_R][k] = v;
        }
        self.buffers[MAIN_S] = [0; SAMPLES];
    }

    fn compressor(&mut self, bus: &dyn Bus, threshold: u16, release_frames: u32, table: u32) {
        let t = u32::from(threshold);
        let triggered = (0..SAMPLES).any(|i| {
            self.buffers[MAIN_L][i].unsigned_abs() > t || self.buffers[MAIN_R][i].unsigned_abs() > t
        });
        let frame_bytes = (SAMPLES * 2) as u32;
        let offset = if triggered {
            let o = self.compressor_pos.wrapping_mul(frame_bytes);
            self.compressor_pos = release_frames;
            o
        } else if self.compressor_pos != 0 {
            self.compressor_pos -= 1;
            // The release ramps follow the 11 attack ramps.
            11u32
                .wrapping_add(self.compressor_pos)
                .wrapping_mul(frame_bytes)
        } else {
            return;
        };
        let mut ramp = [0u16; SAMPLES];
        Self::read_words_into(bus, table.wrapping_add(offset), &mut ramp);
        for (i, &c) in ramp.iter().enumerate() {
            let c = i64::from(c);
            self.buffers[MAIN_L][i] = ((i64::from(self.buffers[MAIN_L][i]) * c) >> 15) as i32;
            self.buffers[MAIN_R][i] = ((i64::from(self.buffers[MAIN_R][i]) * c) >> 15) as i32;
        }
    }

    /// The frame's output: surround as is, then left and right as 16-bit pairs, right first.
    fn output(&self, bus: &mut dyn Bus, lr: u32, surround: u32) {
        Self::write_samples(bus, surround, &self.buffers[MAIN_S]);
        let mut out = [0u8; SAMPLES * 4];
        for i in 0..SAMPLES {
            let l = clamp_s16(i64::from(self.buffers[MAIN_L][i]));
            let r = clamp_s16(i64::from(self.buffers[MAIN_R][i]));
            out[4 * i..4 * i + 2].copy_from_slice(&r.to_be_bytes());
            out[4 * i + 2..4 * i + 4].copy_from_slice(&l.to_be_bytes());
        }
        bus.write(lr, &out);
    }

    fn mix_auxb_lr(&mut self, bus: &mut dyn Bus, up: u32, down: u32) {
        Self::write_samples(bus, up, &self.buffers[AUXB_L]);
        Self::write_samples(
            bus,
            up.wrapping_add((SAMPLES * 4) as u32),
            &self.buffers[AUXB_R],
        );
        let mut s = [0i32; 2 * SAMPLES];
        Self::read_samples_into(bus, down, &mut s);
        let (left, right) = s.split_at(SAMPLES);
        for (k, &v) in left.iter().enumerate() {
            self.buffers[AUXB_L][k] = v;
            self.buffers[MAIN_L][k] = self.buffers[MAIN_L][k].wrapping_add(v);
        }
        for (k, &v) in right.iter().enumerate() {
            self.buffers[AUXB_R][k] = v;
            self.buffers[MAIN_R][k] = self.buffers[MAIN_R][k].wrapping_add(v);
        }
    }

    fn send_aux_and_mix(&mut self, bus: &mut dyn Bus, a: &[u32]) {
        for i in 0..3 {
            Self::write_samples(
                bus,
                a[0].wrapping_add((i * SAMPLES * 4) as u32),
                &self.buffers[AUXA_L + i],
            );
        }
        Self::write_samples(bus, a[1], &self.buffers[AUXB_S]);
        let mut s = [0i32; SAMPLES];
        for (buf, &addr) in [MAIN_L, MAIN_R, AUXB_L, AUXB_R].iter().zip(&a[2..6]) {
            Self::read_samples_into(bus, addr, &mut s);
            for (b, &v) in self.buffers[*buf].iter_mut().zip(&s) {
                *b = b.wrapping_add(v);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct ZeroBus;
    impl Bus for ZeroBus {
        fn read(&self, _: u32, out: &mut [u8]) {
            out.fill(0);
        }
        fn write(&mut self, _: u32, _: &[u8]) {}
        fn aram(&self, _: u32) -> u8 {
            0
        }
    }

    #[test]
    fn compressor_handles_i32_min_without_overflow() {
        let mut ax = Ax::new(CRC_EARLY, None);
        ax.buffers[MAIN_L][0] = i32::MIN;
        ax.compressor(&ZeroBus, 1000, 4, 0);
        assert_eq!(ax.compressor_pos, 4);
        assert_eq!(ax.buffers[MAIN_L][0], 0);
    }

    #[test]
    fn input_samples_handles_out_of_range_coef_select() {
        let ax = Ax::new(CRC_EARLY, Some(vec![0i16; 0x800]));
        let mut pb = Pb::read(&ZeroBus, 0, false);
        pb.w[pb::COEF_SELECT] = 999;
        pb.w[pb::SRC_TYPE] = 0;
        let mut out = [0i16; 32];
        let mut reads_left = 10_000;
        ax.input_samples(&ZeroBus, &mut pb, &mut out, &mut reads_left);
        assert_eq!(out, [0i16; 32]);
    }

    struct MemBus(Vec<u8>);
    impl Bus for MemBus {
        fn read(&self, addr: u32, out: &mut [u8]) {
            let start = addr as usize;
            for (i, slot) in out.iter_mut().enumerate() {
                *slot = self.0.get(start + i).copied().unwrap_or(0);
            }
        }
        fn write(&mut self, addr: u32, data: &[u8]) {
            let start = addr as usize;
            for (i, &b) in data.iter().enumerate() {
                if let Some(slot) = self.0.get_mut(start + i) {
                    *slot = b;
                }
            }
        }
        fn aram(&self, _: u32) -> u8 {
            0
        }
    }

    #[test]
    fn malformed_lists_and_cyclic_chains_terminate() {
        // 1. Unterminated list (missing 0x0F) and truncated opcode operands stop cleanly.
        let mut ax = Ax::new(CRC_EARLY, None);
        ax.run(&mut ZeroBus, 0, 0);
        ax.run(&mut ZeroBus, 0, 1);
        ax.run(&mut ZeroBus, 0, 4);

        // 2. Cyclic 0x0D list link terminates at MAX_LIST_LINKS.
        let mut mem = MemBus(vec![0u8; 0x200]);
        // At 0x00: opcode 0x0D, addr 0x0000_0000, len 4.
        for (i, w) in [0x000Du16, 0x0000, 0x0000, 0x0004].iter().enumerate() {
            mem.0[2 * i..2 * i + 2].copy_from_slice(&w.to_be_bytes());
        }
        ax.run(&mut mem, 0, 4);

        // 3. Self-linked PB chain terminates at MAX_PBS.
        let mut mem = MemBus(vec![0u8; 0x400]);
        // Command list at 0x00: 0x02 (set pb_addr = 0x100), 0x03 (process_pbs), 0x0F (end).
        for (i, w) in [0x0002u16, 0x0000, 0x0100, 0x0003, 0x000F]
            .iter()
            .enumerate()
        {
            mem.0[2 * i..2 * i + 2].copy_from_slice(&w.to_be_bytes());
        }
        // PB at 0x100: NEXT_PB points back to 0x100 (words 0..2).
        mem.0[0x100..0x104].copy_from_slice(&0x0000_0100u32.to_be_bytes());
        ax.run(&mut mem, 0, 5);

        // 4. Running PB with extreme SRC_RATIO + LPF + wrapping address terminates cleanly within
        // the per-frame accelerator read budget without debug arithmetic overflow panics.
        let mut ax_lpf = Ax::new(0x07F8_8145, None);
        let mut pb = Pb { w: [0; pb::WORDS] };
        pb.w[pb::RUNNING] = 1;
        pb.w[pb::SRC_RATIO] = 0xFFFF;
        pb.w[pb::SRC_RATIO + 1] = 0xFFFF;
        pb.w[pb::LPF] = 1;
        pb.w[pb::LPF + 1] = 0x8000;
        pb.w[pb::LPF + 2] = 0xFFFF;
        pb.w[pb::LPF + 3] = 0x8000;
        pb.apply_updates(5, &[]);
        pb.apply_updates(0, &[]);
        pb.write(&mut mem, 0x100, true);
        ax_lpf.run(&mut mem, 0, 5);

        // 5. 2-node PB cycle (0x100 -> 0x200 -> 0x100) and repeated 0x03 commands share the
        // per-frame budget and stop promptly without thousands of repeated mixes.
        struct CountingBus {
            mem: Vec<u8>,
            aram_reads: std::cell::Cell<usize>,
        }
        impl Bus for CountingBus {
            fn read(&self, addr: u32, out: &mut [u8]) {
                let start = addr as usize;
                for (i, slot) in out.iter_mut().enumerate() {
                    *slot = self.mem.get(start + i).copied().unwrap_or(0);
                }
            }
            fn write(&mut self, addr: u32, bytes: &[u8]) {
                let start = addr as usize;
                for (i, &b) in bytes.iter().enumerate() {
                    if let Some(slot) = self.mem.get_mut(start + i) {
                        *slot = b;
                    }
                }
            }
            fn aram(&self, _: u32) -> u8 {
                self.aram_reads.set(self.aram_reads.get() + 1);
                0
            }
        }
        let mut cbus = CountingBus {
            mem: vec![0u8; 0x400],
            aram_reads: std::cell::Cell::new(0),
        };
        // Command list with 0x02 (pb=0x100) followed by four 0x03 commands, then 0x0F.
        for (i, w) in [
            0x0002u16, 0x0000, 0x0100, 0x0003, 0x0003, 0x0003, 0x0003, 0x000F,
        ]
        .iter()
        .enumerate()
        {
            cbus.mem[2 * i..2 * i + 2].copy_from_slice(&w.to_be_bytes());
        }
        let mut pb_a = Pb { w: [0; pb::WORDS] };
        pb_a.w[pb::NEXT_PB + 1] = 0x200;
        pb_a.w[pb::RUNNING] = 1;
        pb_a.w[pb::SRC_RATIO] = 1; // 1.0 ratio
        pb_a.w[pb::SAMPLE_FORMAT] = 0x000A; // PCM16 (2 ARAM bytes/sample)
        pb_a.w[pb::END_ADDR + 1] = 0xFFFF;
        pb_a.write(&mut cbus, 0x100, false);
        let mut pb_b = pb_a.clone();
        pb_b.w[pb::NEXT_PB + 1] = 0x100;
        pb_b.write(&mut cbus, 0x200, false);
        ax.run(&mut cbus, 0, 8);
        // Each 0x03 stops at 2-node cycle detection (<= 3 PB visits), far below 4096.
        assert!(
            cbus.aram_reads.get() < 10_000,
            "2-node cycle was not stopped promptly: {} ARAM reads",
            cbus.aram_reads.get()
        );

        // 6. Opcodes 0x10 and 0x13 near u32::MAX wrap addresses cleanly without debug overflow.
        let mut wrap_bus = CountingBus {
            mem: vec![0u8; 0x100],
            aram_reads: std::cell::Cell::new(0),
        };
        let words: [u16; 20] = [
            0x0010, 0xFFFF, 0xFF00, 0xFFFF, 0xFF80, // mix_auxb_lr near u32::MAX
            0x0013, 0xFFFF, 0xFF00, 0xFFFF, 0xFF10, 0xFFFF, 0xFF20, 0xFFFF, 0xFF30, 0xFFFF, 0xFF40,
            0xFFFF, 0xFF50, // send_aux_and_mix near u32::MAX
            0x000F, 0x0000,
        ];
        for (i, w) in words.iter().enumerate() {
            wrap_bus.mem[2 * i..2 * i + 2].copy_from_slice(&w.to_be_bytes());
        }
        ax.run(&mut wrap_bus, 0, words.len() as u16);

        // 7. Cloning `Ax` after running a >64-word command list must not allocate/copy `heap_list`.
        let mut long_bus = CountingBus {
            mem: vec![0u8; 0x200],
            aram_reads: std::cell::Cell::new(0),
        };
        long_bus.mem[0..2].copy_from_slice(&0x000Fu16.to_be_bytes());
        ax.run(&mut long_bus, 0, 70);
        assert!(ax.heap_list.capacity() >= 70);
        let cloned = ax.clone();
        assert_eq!(cloned.heap_list.capacity(), 0);
    }
}
