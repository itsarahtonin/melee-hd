//! The aux effects HAL's driver registers (`AXDriverSetupAux`): the AXFX library's standard
//! reverb (`dolphin/axfx/reverb_std.c`) and delay (`delay.c`), which process a frame's aux
//! buses on the CPU and hand them back to the DSP. Melee sets up the reverb on aux A and the
//! delay on aux B at boot (`lbAudioAx_8002838C`): [`Effect::melee_aux`] makes them as that
//! setup does (`AXFXReverbStdInit`, `AXFXDelayInit`), or their state comes from a boot state's
//! memory.
//!
//! The reverb's float math follows the original's instructions through `gekko_fp`, in the
//! simulation's float mode, as ssbm-rs runs them.

use melee_sim::gekko_fp as fp;

/// Samples per bus in a frame.
const SAMPLES: usize = 160;

/// Main memory as the boot state holds it, and the game's symbols' addresses.
pub struct BootMemory<'a> {
    pub mem1: &'a [u8],
    pub sym: &'a dyn Fn(&str) -> u32,
}

impl BootMemory<'_> {
    pub fn u32(&self, addr: u32) -> u32 {
        self.checked_u32(addr).unwrap_or(0)
    }

    fn checked_u32(&self, addr: u32) -> Option<u32> {
        let i = (addr & 0x01FF_FFFF) as usize;
        let end = i.checked_add(4)?;
        self.mem1
            .get(i..end)
            .map(|b| u32::from_be_bytes(b.try_into().unwrap()))
    }

    fn checked_words(&self, addr: u32, n: usize) -> Option<Vec<u32>> {
        let start = (addr & 0x01FF_FFFF) as usize;
        let bytes = n.checked_mul(4)?;
        let end = start.checked_add(bytes)?;
        let slice = self.mem1.get(start..end)?;
        Some(
            slice
                .as_chunks::<4>()
                .0
                .iter()
                .map(|&b| u32::from_be_bytes(b))
                .collect(),
        )
    }

    pub fn words(&self, addr: u32, n: usize) -> Vec<u32> {
        (0..n)
            .map(|i| self.u32(addr.wrapping_add((i as u32).wrapping_mul(4))))
            .collect()
    }
}

/// `AXFX_REVSTD_DELAYLINE`: positions and length in bytes, inputs as float bits.
#[derive(Debug, Default)]
struct DelayLine {
    in_point: usize,
    out_point: usize,
    length: usize,
    inputs: Vec<u32>,
    last_output: f64,
}

impl Clone for DelayLine {
    fn clone(&self) -> Self {
        Self {
            in_point: self.in_point,
            out_point: self.out_point,
            length: self.length,
            inputs: self.inputs.clone(),
            last_output: self.last_output,
        }
    }

    fn clone_from(&mut self, source: &Self) {
        self.in_point = source.in_point;
        self.out_point = source.out_point;
        self.length = source.length;
        self.inputs.clone_from(&source.inputs);
        self.last_output = source.last_output;
    }
}

impl DelayLine {
    /// `DLcreate(max_length)` then `DLsetdelay(lag)`: an empty line of `max_length` samples
    /// whose output trails its input by `lag`.
    fn new(max_length: usize, lag: usize) -> DelayLine {
        let length = 4 * max_length;
        // `DLcreate` sets a delay of half the line, then puts both points back at 0.
        let mut out_point = -4 * lag as isize;
        while out_point < 0 {
            out_point += length as isize;
        }
        DelayLine {
            in_point: 0,
            out_point: out_point as usize,
            length,
            inputs: vec![0; max_length],
            last_output: 0.0,
        }
    }

    fn from_memory(m: &BootMemory, at: u32) -> Option<DelayLine> {
        let in_point = m.checked_u32(at)? as usize;
        let out_point = m.checked_u32(at.checked_add(4)?)? as usize;
        let length = m.checked_u32(at.checked_add(8)?)? as usize;
        let ptr = m.checked_u32(at.checked_add(0xC)?)?;
        let last_output = fp::lfs(m.checked_u32(at.checked_add(0x10)?)?);
        if length == 0
            || !length.is_multiple_of(4)
            || in_point >= length
            || !in_point.is_multiple_of(4)
            || out_point >= length
            || !out_point.is_multiple_of(4)
        {
            return None;
        }
        let inputs = m.checked_words(ptr, length / 4)?;
        Some(DelayLine {
            in_point,
            out_point,
            length,
            inputs,
            last_output,
        })
    }

    fn store(&mut self, v: f64) {
        self.inputs[self.in_point / 4] = fp::stfs(v);
        self.in_point += 4;
        if self.in_point == self.length {
            self.in_point = 0;
        }
    }

    fn load(&mut self) -> f64 {
        let v = fp::lfs(self.inputs[self.out_point / 4]);
        self.out_point += 4;
        if self.out_point == self.length {
            self.out_point = 0;
        }
        v
    }
}

/// `AXFX_REVERBSTD`.
#[derive(Debug)]
pub struct ReverbStd {
    ap: [DelayLine; 6],
    c: [DelayLine; 6],
    all_pass_coeff: f64,
    comb_coef: [f64; 6],
    lp_lastout: [f64; 3],
    level: f64,
    damping: f64,
    pre_delay_time: usize,
    pre_delay_line: [Vec<u32>; 3],
    pre_delay_ptr: [usize; 3],
    temp_disable_fx: bool,
}

impl Clone for ReverbStd {
    fn clone(&self) -> Self {
        Self {
            ap: self.ap.clone(),
            c: self.c.clone(),
            all_pass_coeff: self.all_pass_coeff,
            comb_coef: self.comb_coef,
            lp_lastout: self.lp_lastout,
            level: self.level,
            damping: self.damping,
            pre_delay_time: self.pre_delay_time,
            pre_delay_line: self.pre_delay_line.clone(),
            pre_delay_ptr: self.pre_delay_ptr,
            temp_disable_fx: self.temp_disable_fx,
        }
    }

    fn clone_from(&mut self, source: &Self) {
        for (dst, src) in self.ap.iter_mut().zip(&source.ap) {
            dst.clone_from(src);
        }
        for (dst, src) in self.c.iter_mut().zip(&source.c) {
            dst.clone_from(src);
        }
        self.all_pass_coeff = source.all_pass_coeff;
        self.comb_coef = source.comb_coef;
        self.lp_lastout = source.lp_lastout;
        self.level = source.level;
        self.damping = source.damping;
        self.pre_delay_time = source.pre_delay_time;
        for (dst, src) in self.pre_delay_line.iter_mut().zip(&source.pre_delay_line) {
            dst.clone_from(src);
        }
        self.pre_delay_ptr = source.pre_delay_ptr;
        self.temp_disable_fx = source.temp_disable_fx;
    }
}

/// `AXFX_REVERBSTD`'s parameters.
#[derive(Clone, Copy, Debug)]
pub struct ReverbStdParams {
    pub coloration: f32,
    pub time: f32,
    pub mix: f32,
    pub damping: f32,
    pub pre_delay: f32,
}

impl ReverbStdParams {
    /// `HSD_AudioSFXGetDefaultAuxParam`'s, with the 1.88 s time `lbAudioAx_8002838C` sets.
    pub const MELEE: ReverbStdParams = ReverbStdParams {
        coloration: 0.5,
        time: 1.88,
        mix: 1.0,
        damping: 0.64,
        pre_delay: 0.002,
    };
}

impl ReverbStd {
    /// `AXFXReverbStdInit` (`ReverbSTDCreate`): two comb filters and two all-pass filters per
    /// bus, each line two samples longer than its delay, the combs' feedback for `time`
    /// (`powf`, the game's own), and a pre-delay line per bus when there is one.
    #[doc(alias = "AXFXReverbStdInit")]
    #[doc(alias = "ReverbSTDCreate")]
    pub fn new(p: &ReverbStdParams) -> ReverbStd {
        const LENS: [usize; 4] = [0x6FD, 0x7CF, 0x1B1, 0x95];
        let line = |len: usize| DelayLine::new(len + 2, len);
        let comb = |len: usize| {
            let x = (len as i32 * -3) as f32 / (32000.0f32 * p.time);
            f64::from(melee_sim::math::pow(10.0, x))
        };
        let damping = p.damping.max(0.05);
        let damping = 1.0f32 - (0.05f32 + 0.8f32 * damping);
        const MAX_PRE_DELAY_SAMPLES: usize = 32_000 * 10;
        let pre_delay_time = if p.pre_delay.is_finite() && p.pre_delay > 0.0 {
            let samples = (32000.0f32 * p.pre_delay).min(MAX_PRE_DELAY_SAMPLES as f32) as usize;
            if samples == 1 { 2 } else { samples }
        } else {
            0
        };
        ReverbStd {
            ap: std::array::from_fn(|i| line(LENS[2 + i % 2])),
            c: std::array::from_fn(|i| line(LENS[i % 2])),
            all_pass_coeff: f64::from(p.coloration),
            comb_coef: std::array::from_fn(|i| comb(LENS[i % 2])),
            lp_lastout: [0.0; 3],
            level: f64::from(p.mix),
            damping: f64::from(damping),
            pre_delay_time,
            pre_delay_line: std::array::from_fn(|_| vec![0; pre_delay_time]),
            pre_delay_ptr: [0; 3],
            temp_disable_fx: false,
        }
    }

    /// The reverb at `at` (an `AXFX_REVERBSTD`) in the boot state's memory, or `None` if malformed.
    pub fn from_memory(m: &BootMemory, at: u32) -> Option<ReverbStd> {
        let mut ap = Vec::with_capacity(6);
        for i in 0..6u32 {
            ap.push(DelayLine::from_memory(m, at.checked_add(0x14 * i)?)?);
        }
        let mut c = Vec::with_capacity(6);
        for i in 0..6u32 {
            c.push(DelayLine::from_memory(m, at.checked_add(0x14 * (6 + i))?)?);
        }
        let f = |o: u32| -> Option<f64> { Some(fp::lfs(m.checked_u32(at.checked_add(o)?)?)) };
        let all_pass_coeff = f(0xF0)?;
        let mut comb_coef = [0.0; 6];
        for (i, slot) in comb_coef.iter_mut().enumerate() {
            *slot = f(0xF4 + 4 * i as u32)?;
        }
        let mut lp_lastout = [0.0; 3];
        for (i, slot) in lp_lastout.iter_mut().enumerate() {
            *slot = f(0x10C + 4 * i as u32)?;
        }
        let level = f(0x118)?;
        let damping = f(0x11C)?;
        let pre_delay_time = m.checked_u32(at.checked_add(0x120)?)? as usize;
        let mut pre_delay_line: [Vec<u32>; 3] = Default::default();
        let mut pre_delay_ptr = [0usize; 3];
        if pre_delay_time != 0 {
            if pre_delay_time < 2 {
                return None;
            }
            for k in 0..3 {
                let base = m.checked_u32(at.checked_add(0x124 + 4 * k as u32)?)?;
                let ptr = m.checked_u32(at.checked_add(0x130 + 4 * k as u32)?)?;
                pre_delay_line[k] = m.checked_words(base, pre_delay_time)?;
                let off = ptr.checked_sub(base)? as usize;
                if !off.is_multiple_of(4) || off / 4 >= pre_delay_time - 1 {
                    return None;
                }
                pre_delay_ptr[k] = off / 4;
            }
        }
        let disable_addr = (at.checked_add(0x13C)? & 0x01FF_FFFF) as usize;
        let temp_disable_fx = *m.mem1.get(disable_addr)? != 0;
        Some(ReverbStd {
            ap: ap.try_into().ok()?,
            c: c.try_into().ok()?,
            all_pass_coeff,
            comb_coef,
            lp_lastout,
            level,
            damping,
            pre_delay_time,
            pre_delay_line,
            pre_delay_ptr,
            temp_disable_fx,
        })
    }

    /// `AXFXReverbStdCallback`: the three buses, in place.
    #[doc(alias = "AXFXReverbStdCallback")]
    pub fn process(&mut self, bufs: &mut [i32; 3 * SAMPLES]) {
        if !self.temp_disable_fx {
            self.handle_reverb(bufs);
        }
    }

    /// `HandleReverb`: each bus through the pre-delay, two comb filters, two all-pass
    /// filters and a low-pass, mixed with the dry signal.
    #[doc(alias = "HandleReverb@8035C910")]
    #[doc(alias = "HandleReverb@8035BD3C")]
    fn handle_reverb(&mut self, bufs: &mut [i32; 3 * SAMPLES]) {
        // The int-to-float conversion's magic, 2^52 + 2^31.
        const MAGIC: f64 = 4_503_601_774_854_144.0;
        let to_float = |x: i32| {
            let bits = 0x4330_0000_0000_0000 | u64::from(x as u32 ^ 0x8000_0000);
            fp::fsubs(f64::from_bits(bits), MAGIC)
        };
        let c03 = fp::lfs(0.3f32.to_bits());
        let c06 = fp::lfs(0.6f32.to_bits());
        let f2 = self.all_pass_coeff;
        let f11 = self.damping;
        let f3 = fp::fmuls(self.level, c06);
        let f4 = fp::fsubs(c06, f3);
        for k in 0..3 {
            let (f19, f20) = (self.comb_coef[2 * k], self.comb_coef[2 * k + 1]);
            let mut f7 = self.lp_lastout[k];
            let mut ptr = self.pre_delay_ptr[k];
            let pre_end = self.pre_delay_time.wrapping_sub(1);
            let [c0, c1] = &mut self.c[2 * k..2 * k + 2] else {
                unreachable!()
            };
            let [ap0, ap1] = &mut self.ap[2 * k..2 * k + 2] else {
                unreachable!()
            };
            let (mut f15, mut f16) = (c0.last_output, c1.last_output);
            let (mut f17, mut f18) = (ap0.last_output, ap1.last_output);
            let bus = &mut bufs[k * SAMPLES..(k + 1) * SAMPLES];
            let mut f12 = to_float(bus[0]);
            for i in 0..SAMPLES {
                let mut f13 = f12;
                if self.pre_delay_time != 0 {
                    let line = &mut self.pre_delay_line[k];
                    f13 = fp::lfs(line[ptr]);
                    line[ptr] = fp::stfs(f12);
                    ptr += 1;
                    if ptr == pre_end {
                        ptr = 0;
                    }
                }
                let f8 = fp::fmadds(f19, f15, f13);
                let f9 = fp::fmadds(f20, f16, f13);
                c0.store(f8);
                c1.store(f9);
                let mut f14 = c0.load();
                f16 = c1.load();
                f15 = f14;
                f14 = fp::fadds(f14, f16);
                let f9 = fp::fmadds(f2, f17, f14);
                ap0.store(f9);
                f14 = fp::fnmsubs(f2, f9, f17);
                f17 = ap0.load();
                f14 = fp::fmuls(f14, c03);
                f14 = fp::fmadds(f11, f7, f14);
                let f9 = fp::fmadds(f2, f18, f14);
                f7 = f14;
                ap1.store(f9);
                f14 = fp::fnmsubs(f2, f9, f18);
                let f8 = fp::fmuls(f4, f12);
                f18 = ap1.load();
                f14 = fp::fmadds(f3, f14, f8);
                bus[i] = fp::fctiwz(f14);
                if i + 1 < SAMPLES {
                    f12 = to_float(bus[i + 1]);
                }
            }
            c0.last_output = f15;
            c1.last_output = f16;
            ap0.last_output = f17;
            ap1.last_output = f18;
            self.lp_lastout[k] = f7;
            self.pre_delay_ptr[k] = ptr;
        }
    }
}

/// `AXFX_DELAY`.
#[derive(Debug)]
pub struct Delay {
    size: [u32; 3],
    pos: [u32; 3],
    feedback: [u32; 3],
    output: [u32; 3],
    lines: [Vec<i32>; 3],
}

impl Clone for Delay {
    fn clone(&self) -> Self {
        Self {
            size: self.size,
            pos: self.pos,
            feedback: self.feedback,
            output: self.output,
            lines: self.lines.clone(),
        }
    }

    fn clone_from(&mut self, source: &Self) {
        self.size = source.size;
        self.pos = source.pos;
        self.feedback = source.feedback;
        self.output = source.output;
        for (dst, src) in self.lines.iter_mut().zip(&source.lines) {
            dst.clone_from(src);
        }
    }
}

/// `AXFX_DELAY`'s parameters: each bus's delay in milliseconds and its feedback and output
/// in percent.
#[derive(Clone, Copy, Debug)]
pub struct DelayParams {
    pub delay: [u32; 3],
    pub feedback: [u32; 3],
    pub output: [u32; 3],
}

impl DelayParams {
    /// `HSD_AudioSFXGetDefaultAuxParam`'s, which `lbAudioAx_8002838C` keeps.
    pub const MELEE: DelayParams = DelayParams {
        delay: [0x104, 0x136, 6],
        feedback: [0x18, 0x18, 0],
        output: [0x23, 0x23, 0],
    };
}

impl Delay {
    /// `AXFXDelayInit` (`AXFXDelaySettings`): each bus's line in whole frames, empty.
    #[doc(alias = "AXFXDelayInit")]
    #[doc(alias = "AXFXDelaySettings")]
    pub fn new(p: &DelayParams) -> Delay {
        const MAX_DELAY_FRAMES: u32 = 4096;
        let size: [u32; 3] = std::array::from_fn(|k| {
            let ms = p.delay[k].saturating_sub(5);
            let frames = ms.saturating_mul(32).saturating_add(0x9F) / SAMPLES as u32;
            frames.clamp(1, MAX_DELAY_FRAMES)
        });
        Delay {
            size,
            pos: [0; 3],
            feedback: std::array::from_fn(|k| p.feedback[k].saturating_mul(128) / 100),
            output: std::array::from_fn(|k| p.output[k].saturating_mul(128) / 100),
            lines: std::array::from_fn(|k| vec![0; size[k] as usize * SAMPLES]),
        }
    }

    /// The delay at `at` (an `AXFX_DELAY`) in the boot state's memory, or `None` if malformed.
    pub fn from_memory(m: &BootMemory, at: u32) -> Option<Delay> {
        let w = |i: u32| m.checked_u32(at.checked_add(4 * i)?);
        let size = [w(0)?, w(1)?, w(2)?];
        let pos = [w(3)?, w(4)?, w(5)?];
        let feedback = [w(6)?, w(7)?, w(8)?];
        let output = [w(9)?, w(10)?, w(11)?];
        let mut lines: [Vec<i32>; 3] = Default::default();
        for k in 0..3 {
            if size[k] == 0 || pos[k] >= size[k] {
                return None;
            }
            let words = (size[k] as usize).checked_mul(SAMPLES)?;
            let ptr = w(12 + k as u32)?;
            lines[k] = m
                .checked_words(ptr, words)?
                .into_iter()
                .map(|v| v as i32)
                .collect();
        }
        Some(Delay {
            size,
            pos,
            feedback,
            output,
            lines,
        })
    }

    /// `AXFXDelayCallback`: each bus delayed by its line, with feedback.
    #[doc(alias = "AXFXDelayCallback")]
    pub fn process(&mut self, bufs: &mut [i32; 3 * SAMPLES]) {
        for k in 0..3 {
            let at = self.pos[k] as usize * SAMPLES;
            let line = &mut self.lines[k][at..at + SAMPLES];
            let bus = &mut bufs[k * SAMPLES..(k + 1) * SAMPLES];
            for (d, b) in line.iter_mut().zip(bus.iter_mut()) {
                let v = *d as u32;
                *d = b.wrapping_add((v.wrapping_mul(self.feedback[k]) as i32) >> 7);
                *b = (v.wrapping_mul(self.output[k]) as i32) >> 7;
            }
            self.pos[k] = (self.pos[k] + 1) % self.size[k];
        }
    }
}

/// An aux bus's effect.
#[derive(Debug)]
pub enum Effect {
    ReverbStd(Box<ReverbStd>),
    Delay(Box<Delay>),
    /// A callback the mixer doesn't have (`AXFXReverbHiCallback`, `AXFXChorusCallback`), by
    /// address: its bus comes back unprocessed.
    Unknown(u32),
}

impl Clone for Effect {
    fn clone(&self) -> Self {
        match self {
            Effect::ReverbStd(r) => Effect::ReverbStd(r.clone()),
            Effect::Delay(d) => Effect::Delay(d.clone()),
            Effect::Unknown(a) => Effect::Unknown(*a),
        }
    }

    fn clone_from(&mut self, source: &Self) {
        match (self, source) {
            (Effect::ReverbStd(dst), Effect::ReverbStd(src)) => dst.clone_from(src),
            (Effect::Delay(dst), Effect::Delay(src)) => dst.clone_from(src),
            (Effect::Unknown(dst), Effect::Unknown(src)) => *dst = *src,
            (dst, src) => *dst = src.clone(),
        }
    }
}

impl Effect {
    /// The effect `lbAudioAx_8002838C` sets up on a bus, by the type `AXDriverSetupAux`
    /// recorded for it (`AXDRIVER_AUX_REVERB_STD`, `AXDRIVER_AUX_DELAY`), new.
    pub fn melee_aux(kind: u32) -> Option<Effect> {
        match kind {
            2 => Some(Effect::ReverbStd(Box::new(ReverbStd::new(
                &ReverbStdParams::MELEE,
            )))),
            4 => Some(Effect::Delay(Box::new(Delay::new(&DelayParams::MELEE)))),
            0 => None,
            other => Some(Effect::Unknown(other)),
        }
    }

    /// The effect `callback` (with `context`) is, from the boot state's memory, or `None` if
    /// the captured effect state is malformed.
    pub fn from_memory(m: &BootMemory, callback: u32, context: u32) -> Option<Effect> {
        if callback == (m.sym)("AXFXReverbStdCallback") {
            ReverbStd::from_memory(m, context).map(|r| Effect::ReverbStd(Box::new(r)))
        } else if callback == (m.sym)("AXFXDelayCallback") {
            Delay::from_memory(m, context).map(|d| Effect::Delay(Box::new(d)))
        } else {
            Some(Effect::Unknown(callback))
        }
    }

    /// About the bytes it holds: its delay lines.
    pub fn bytes(&self) -> usize {
        let line = |l: &DelayLine| 4 * l.inputs.len();
        match self {
            Effect::ReverbStd(r) => {
                r.ap.iter().chain(&r.c).map(line).sum::<usize>()
                    + r.pre_delay_line.iter().map(|l| 4 * l.len()).sum::<usize>()
            }
            Effect::Delay(d) => d.lines.iter().map(|l| 4 * l.len()).sum(),
            Effect::Unknown(_) => 0,
        }
    }

    pub fn process(&mut self, bufs: &mut [i32; 3 * SAMPLES]) {
        match self {
            Effect::ReverbStd(r) => r.process(bufs),
            Effect::Delay(d) => d.process(bufs),
            Effect::Unknown(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reverb `lbAudioAx_8002838C` makes, against ssbm-rs's boot state (its memory at the
    /// end of the boot's first tick, `AXDriver_804C5E00`).
    #[test]
    fn melee_reverb_as_the_boot_makes_it() {
        let r = ReverbStd::new(&ReverbStdParams::MELEE);
        let bits = |v: f64| fp::stfs(v);
        assert_eq!(
            r.comb_coef.map(bits),
            [
                0x3F50_7664,
                0x3F4B_7EF7,
                0x3F50_7664,
                0x3F4B_7EF7,
                0x3F50_7664,
                0x3F4B_7EF7
            ]
        );
        assert_eq!(bits(r.damping), 0x3EE0_4188);
        assert_eq!(r.pre_delay_time, 64);
        let lines: Vec<(usize, usize)> =
            r.ap.iter()
                .chain(&r.c)
                .map(|l| (l.out_point, l.length))
                .collect();
        assert_eq!(lines[0], (8, 1740));
        assert_eq!(lines[1], (8, 604));
        assert_eq!(lines[6], (8, 7164));
        assert_eq!(lines[7], (8, 8004));
    }

    #[test]
    fn melee_delay_as_the_boot_makes_it() {
        let d = Delay::new(&DelayParams::MELEE);
        assert_eq!(d.size, [51, 61, 1]);
        assert_eq!(d.feedback, [30, 30, 0]);
        assert_eq!(d.output, [44, 44, 0]);
    }

    #[test]
    fn malformed_boot_effects_are_rejected_without_allocating_or_panicking() {
        // Huge reverb pre_delay_time (0x2000_0000 -> 2 GiB per bus) must return None.
        let mut mem1 = vec![0u8; 0x2000];
        let write = |buf: &mut [u8], at: usize, v: u32| {
            buf[at..at + 4].copy_from_slice(&v.to_be_bytes());
        };
        // Valid-looking 12 DelayLines pointing at 0x1000..0x1010.
        for i in 0..12 {
            let base = 0x100 + i * 0x14;
            write(&mut mem1, base, 0);
            write(&mut mem1, base + 4, 0);
            write(&mut mem1, base + 8, 16);
            write(&mut mem1, base + 0xC, 0x8000_1000);
        }
        write(&mut mem1, 0x100 + 0x120, 0x2000_0000);
        let sym = |name: &str| match name {
            "AXFXReverbStdCallback" => 0x8000_0001,
            "AXFXDelayCallback" => 0x8000_0002,
            _ => 0,
        };
        let boot = BootMemory {
            mem1: &mem1,
            sym: &sym,
        };
        assert!(Effect::from_memory(&boot, 0x8000_0001, 0x8000_0100).is_none());

        // Zero-sized Delay line must return None instead of panicking on process().
        assert!(Effect::from_memory(&boot, 0x8000_0002, 0x8000_0400).is_none());
    }

    #[test]
    fn public_fx_constructors_handle_extreme_and_small_parameters_without_panicking() {
        let mut bufs = [1234i32; 3 * SAMPLES];
        for pre_delay in [0.0, 1.0 / 32000.0, -1.0, f32::NAN, f32::INFINITY, 1e9] {
            let mut r = ReverbStd::new(&ReverbStdParams {
                pre_delay,
                ..ReverbStdParams::MELEE
            });
            r.process(&mut bufs);
        }
        let mut d = Delay::new(&DelayParams {
            delay: [0, 5, u32::MAX],
            feedback: [0, 100, u32::MAX],
            output: [0, 100, u32::MAX],
        });
        d.process(&mut bufs);
    }
}
