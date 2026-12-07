//! `melee-audio-check TRACE REPLAY.slp AUDIO.wav [--fp hardware|slippi] [--ticks N]
//! [--window SECONDS] [--disc-speed fast|fast-flat|drive] [--out MIX.wav] [--early] [--music PERCENT]`: plays a replay natively from
//! the boot state in ssbm-rs's state trace (version 5, with memory over the boot tick), mixes
//! its audio with melee-audio, and compares the samples with ssbm-rs's recording of the same
//! run's audio interface (`AUDIO_OUT=AUDIO.wav ssbm-run ...`), which starts at power-on: the
//! two streams are aligned first (an exact match of a stretch of samples, else
//! cross-correlation), then compared window by window: SNR, the largest difference and the
//! share of stereo samples that are equal.
//!
//! With `--port` the trace isn't read (pass `-` for it): the match starts as the player
//! starts one, from melee-sim's port of the boot's audio setup (`game::boot`), and the mix
//! covers the boot's frames too.
//!
//! The disc reads at Slippi Dolphin's fast disc speed, as ssbm-rs's runs do since its `05d550a`,
//! unless `--disc-speed fast-flat` reads it at the flat model its earlier runs read at, or
//! `--disc-speed drive` at a drive's pace, the player's, as ssbm-rs's window and its runs with
//! `DISC_RATE=3000000` do.
//!
//! With `--session INPUTS` (and no trace or replay) a recorded session plays from power-on
//! instead (`session.rs`).
//!
//! The disc comes from `SSBM_DISC`. `--out` writes the native mix as a WAV file. `--early` mixes
//! with the player's early sound effects (`Mixer::set_early`) and counts the starts moved; the
//! mix is then not the recording's. `--music` mixes the music stream's voices at that volume,
//! on the player's curve, as the session mode's does (0 leaves the effects alone to compare).

use std::process::ExitCode;
use std::time::{Duration, Instant};

use melee_audio::Mixer;
use melee_data::disc::Disc;
use melee_sim::audio::clock::DiscSpeed;
use melee_sim::game::vs_match::{DiscFile, Match, Settings};
use melee_sim::gekko_fp::{FpMode, set_fp_mode};
use melee_slippi::Replay;

mod boot;
mod session;

/// The mixer's rate.
const RATE: usize = 32_000;

type Sample = [i16; 2];

/// A 16-bit stereo WAV file's samples.
fn read_wav(path: &str) -> Result<Vec<Sample>, String> {
    let b = melee_data::disc::read_regular_file(path).map_err(|e| format!("{path}: {e}"))?;
    parse_wav(&b, path)
}

fn parse_wav(b: &[u8], label: &str) -> Result<Vec<Sample>, String> {
    if b.len() < 12 || &b[..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        return Err(format!("{label}: not a WAV file"));
    }
    let mut at = 12;
    let mut format = None;
    while at + 8 <= b.len() {
        let id = &b[at..at + 4];
        let len = u32::from_le_bytes(b[at + 4..at + 8].try_into().unwrap()) as usize;
        let body_start = at + 8;
        let Some(body_end) = body_start.checked_add(len) else {
            return Err(format!("{label}: WAV chunk length overflow"));
        };
        if body_end > b.len() {
            return Err(format!("{label}: truncated WAV chunk"));
        }
        let body = &b[body_start..body_end];
        match id {
            b"fmt " => {
                if body.len() < 16 {
                    return Err(format!(
                        "{label}: short WAV fmt chunk ({} bytes)",
                        body.len()
                    ));
                }
                let h = |o: usize| u16::from_le_bytes([body[o], body[o + 1]]);
                let rate = u32::from_le_bytes(body[4..8].try_into().unwrap());
                format = Some((h(0), h(2), rate, h(14)));
            }
            b"data" => {
                if format != Some((1, 2, RATE as u32, 16)) {
                    return Err(format!(
                        "{label}: expected 16-bit stereo PCM at 32 kHz, found {format:?}"
                    ));
                }
                if !body.len().is_multiple_of(4) {
                    return Err(format!(
                        "{label}: truncated stereo sample in WAV data chunk ({} bytes)",
                        body.len()
                    ));
                }
                return Ok(body
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|c| {
                        [
                            i16::from_le_bytes([c[0], c[1]]),
                            i16::from_le_bytes([c[2], c[3]]),
                        ]
                    })
                    .collect());
            }
            _ => {}
        }
        at = body_end.saturating_add(len & 1);
    }
    Err(format!("{label}: no samples"))
}

fn write_wav(path: &str, s: &[Sample]) -> std::io::Result<()> {
    let data = (s.len() * 4) as u32;
    let mut b = Vec::with_capacity(44 + s.len() * 4);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&(RATE as u32).to_le_bytes());
    b.extend_from_slice(&(RATE as u32 * 4).to_le_bytes());
    b.extend_from_slice(&4u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data.to_le_bytes());
    for x in s {
        b.extend_from_slice(&x[0].to_le_bytes());
        b.extend_from_slice(&x[1].to_le_bytes());
    }
    write_atomic(std::path::Path::new(path), &b)
}

fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => std::path::Path::new("."),
    };
    let name = path
        .file_name()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "no file name"))?;
    let pid = std::process::id();
    for seq in 0u32..1024 {
        let mut tmp_name = std::ffi::OsString::from(".");
        tmp_name.push(name);
        tmp_name.push(format!(".{pid}.{seq}.tmp"));
        let tmp = parent.join(tmp_name);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
        {
            Ok(mut f) => {
                let res = f.write_all(bytes).and_then(|()| f.sync_all());
                drop(f);
                if let Err(e) = res {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(e);
                }
                if let Err(e) = std::fs::rename(&tmp, path) {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(e);
                }
                return Ok(());
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not allocate temp file",
    ))
}

/// Where `ours[0]` falls in `theirs`: the first stretch of ours that isn't silent, found
/// exactly if it can be, else by the best normalized stereo cross-correlation.
/// Finds the best zero-mismatch overlap of `ours` inside `theirs` with overlap `>= min_overlap`
/// in strictly `O(|ours| + |theirs|)` time via KMP: prefers the earliest full-length match, else
/// the longest zero-mismatch suffix/prefix tail overlap.
fn find_exact_overlap(ours: &[Sample], theirs: &[Sample], min_overlap: usize) -> Option<usize> {
    if ours.is_empty() || theirs.len() < min_overlap || ours.len() > u32::MAX as usize {
        return None;
    }
    let mut pi = vec![0u32; ours.len()];
    let mut k = 0usize;
    for i in 1..ours.len() {
        while k > 0 && ours[k] != ours[i] {
            k = pi[k - 1] as usize;
        }
        if ours[k] == ours[i] {
            k += 1;
        }
        pi[i] = k as u32;
    }
    let mut q = 0usize;
    for (i, &s) in theirs.iter().enumerate() {
        while q > 0 && ours[q] != s {
            q = pi[q - 1] as usize;
        }
        if ours[q] == s {
            q += 1;
            if q == ours.len() {
                return Some(i + 1 - ours.len());
            }
        }
    }
    (q >= min_overlap).then(|| theirs.len() - q)
}

fn align(ours: &[Sample], theirs: &[Sample]) -> Option<(usize, &'static str)> {
    const N: usize = 1024;

    let start = ours
        .iter()
        .position(|s| s[0].unsigned_abs().max(s[1].unsigned_abs()) > 64)?;
    // `compare` requires at least 90% of `ours` to overlap `theirs[offset..]`; restrict candidate
    // offsets to that valid window so a matching snippet near the tail cannot mask a valid match.
    let min_overlap = (ours.len() * 9).div_ceil(10).max(1);
    let max_offset = theirs.len().checked_sub(min_overlap)?;
    // Size the active search window to fit within `min_overlap` whenever `start < min_overlap` so
    // valid offsets up to `max_offset` (including references slightly shorter than `ours`) are
    // never excluded by an oversized window or exact-overlap requirement.
    let avail_after_start = if start < min_overlap {
        min_overlap - start
    } else {
        ours.len()
            .saturating_sub(start)
            .min(theirs.len().saturating_sub(start))
    };
    if avail_after_start == 0 {
        return None;
    }
    let win_len = N.min(avail_after_start);
    // Linear-time exact search first (also covering short clips with < N samples after `start`):
    // any zero-mismatch overlap covering both `min_overlap` and the active window beats every
    // mismatching candidate without matching on trailing silence or risking quadratic rescans.
    let active_end = start.saturating_add(win_len);
    if let Some(offset) = find_exact_overlap(ours, theirs, min_overlap.max(active_end)) {
        return Some((offset, "exactly"));
    }
    let w = &ours[start..start + win_len];
    let last = theirs
        .len()
        .checked_sub(win_len)?
        .min(start.saturating_add(max_offset));
    if start > last {
        return None;
    }
    // No zero-mismatch match exists anywhere in `0..=max_offset`. Rank up to `MAX_MISMATCH_SCANS`
    // prefix-window hits by fewest mismatches then longest overlap, then stop so periodic signals
    // with mid-stream mismatches remain strictly linear-time.
    const MAX_MISMATCH_SCANS: usize = 64;
    type ExactRank = (std::cmp::Reverse<usize>, usize);
    let mut best_exact: Option<(ExactRank, usize)> = None;
    let mut mismatch_scans = 0usize;
    for o in start..=last {
        if theirs[o + win_len - 1] == w[win_len - 1] && theirs[o..o + win_len] == *w {
            let offset = o - start;
            let overlap = ours.len().min(theirs.len().saturating_sub(offset));
            let a = &ours[..overlap];
            let b = &theirs[offset..offset + overlap];
            let mismatches = a.iter().zip(b).filter(|(x, y)| x != y).count();
            let rank = (std::cmp::Reverse(mismatches), overlap);
            if best_exact.is_none_or(|(best_rank, _)| rank > best_rank) {
                best_exact = Some((rank, offset));
            }
            mismatch_scans += 1;
            if mismatch_scans >= MAX_MISMATCH_SCANS {
                break;
            }
        }
    }
    if let Some((_, offset)) = best_exact {
        return Some((offset, "exactly"));
    }

    let sample_sq =
        |s: Sample| i64::from(s[0]) * i64::from(s[0]) + i64::from(s[1]) * i64::from(s[1]);
    let mut w_energy = 0i64;
    for &s in w {
        w_energy += sample_sq(s);
    }

    let mut energy = 0i64;
    for &s in &theirs[start..start + win_len] {
        energy += sample_sq(s);
    }
    let mut best: Option<(f64, usize)> = None;
    for o in start..=last {
        if o > start {
            energy += sample_sq(theirs[o + win_len - 1]) - sample_sq(theirs[o - 1]);
        }
        if energy == 0 {
            continue;
        }
        let t = &theirs[o..o + win_len];
        let mut dot = 0i64;
        for (&a, &b) in w.iter().zip(t) {
            dot += i64::from(a[0]) * i64::from(b[0]) + i64::from(a[1]) * i64::from(b[1]);
        }
        if dot <= 0 {
            continue;
        }
        let score = dot as f64 / (energy as f64).sqrt();
        if best.is_none_or(|(b, _)| score > b) {
            best = Some((score, o));
            // Stop early only at the mathematical ceiling (exact positive collinearity = 1.0).
            if i128::from(dot) * i128::from(dot) == i128::from(w_energy) * i128::from(energy) {
                break;
            }
        }
    }
    best.map(|(_, o)| (o - start, "by cross-correlation"))
}

/// A stretch's comparison.
#[derive(Default)]
struct Window {
    signal: f64,
    noise: f64,
    max: u32,
    equal: usize,
    count: usize,
}

impl Window {
    fn add(&mut self, a: Sample, b: Sample) {
        for c in 0..2 {
            let d = i32::from(a[c]) - i32::from(b[c]);
            self.signal += f64::from(b[c]).powi(2);
            self.noise += f64::from(d).powi(2);
            self.max = self.max.max(d.unsigned_abs());
        }
        self.equal += usize::from(a == b);
        self.count += 1;
    }

    fn snr(&self) -> String {
        if self.noise == 0.0 {
            "exact".into()
        } else {
            format!("{:.1} dB", 10.0 * (self.signal / self.noise).log10())
        }
    }

    fn share(&self) -> f64 {
        100.0 * self.equal as f64 / self.count.max(1) as f64
    }
}

fn run(args: &[String]) -> Result<bool, String> {
    if args.iter().any(|a| a == "--session") {
        return session::run(args);
    }
    let mut pos = Vec::new();
    let (mut ticks, mut window, mut out, mut port) = (2000u32, 1.0f64, None, false);
    let (mut early, mut music) = (false, 100u32);
    let mut fp_mode = FpMode::Slippi;
    let mut disc_speed = DiscSpeed::Fast;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = || it.next().ok_or(format!("{a} needs a value"));
        match a.as_str() {
            "--ticks" => ticks = value()?.parse().map_err(|_| "--ticks N")?,
            "--window" => window = value()?.parse().map_err(|_| "--window SECONDS")?,
            "--out" => out = Some(value()?.clone()),
            "--port" => port = true,
            "--early" => early = true,
            "--music" => {
                music = value()?
                    .parse()
                    .ok()
                    .filter(|p| *p <= 100)
                    .ok_or("--music PERCENT")?
            }
            "--disc-speed" => {
                disc_speed =
                    DiscSpeed::parse(value()?).ok_or("--disc-speed fast|fast-flat|drive")?
            }
            "--fp" => {
                fp_mode = match value()?.as_str() {
                    "hardware" => FpMode::Hardware,
                    "slippi" => FpMode::Slippi,
                    _ => return Err("--fp hardware|slippi".into()),
                }
            }
            _ => pos.push(a.as_str()),
        }
    }
    let [trace_path, replay_path, wav_path] = pos[..] else {
        return Err(
            "usage: melee-audio-check TRACE|- REPLAY.slp AUDIO.wav [--port] [--fp hardware|slippi] [--ticks N] [--window SECONDS] [--disc-speed fast|fast-flat|drive] [--out MIX.wav] [--early] [--music PERCENT]"
                .into(),
        );
    };
    set_fp_mode(fp_mode);
    let disc_path = std::env::var("SSBM_DISC").map_err(|_| "SSBM_DISC names the disc")?;
    let disc = Disc::open(&disc_path).map_err(|e| format!("{disc_path}: {e}"))?;
    let bytes = melee_data::disc::read_regular_file(replay_path)
        .map_err(|e| format!("{replay_path}: {e}"))?;
    let replay = Replay::parse(&bytes).map_err(|e| format!("{replay_path}: {e}"))?;
    let mut settings = Settings::from_replay(&melee_slippi::start(&replay))
        .map_err(|e| format!("{replay_path}: {e}"))?;
    settings.disc = disc_speed;
    match disc_speed {
        DiscSpeed::Fast => {}
        DiscSpeed::FastFlat => println!("the disc reads at the flat model of the fast speed"),
        DiscSpeed::Drive => println!("the disc reads at a drive's pace"),
    }
    let theirs = read_wav(wav_path)?;
    let boot = if port {
        println!("the boot's audio setup: melee-sim's");
        None
    } else {
        let boot = boot::Boot::from_trace(trace_path)?;
        boot.apply(&mut settings);
        println!(
            "boot state: trace tick {}, the match's first tick {}",
            boot.first_tick - 1,
            boot.first_tick
        );
        Some(boot)
    };
    let mut load = |name: &str| DiscFile {
        entrynum: disc
            .entrynum(name)
            .unwrap_or_else(|e| panic!("{name}: {e}")),
        bytes: disc
            .read_file(name)
            .unwrap_or_else(|e| panic!("{name}: {e}")),
    };
    let mut mixer = Mixer::new();
    mixer.set_early(early);
    mixer.set_music((music as f32 / 100.0).powi(2));
    let mut m = Match::start_from(&settings, &mut load, &mut |g, data| match &boot {
        Some(boot) => {
            boot.seed(g, data, disc_speed);
            mixer.start(&mut g.audio, Some(&boot.memory()));
        }
        None => mixer.start(&mut g.audio, None),
    });
    for (bus, e) in ["A", "B"].iter().zip(mixer.effects()) {
        let name = match e {
            None => "none".to_owned(),
            Some(melee_audio::fx::Effect::ReverbStd(_)) => "the standard reverb".to_owned(),
            Some(melee_audio::fx::Effect::Delay(_)) => "the delay".to_owned(),
            Some(melee_audio::fx::Effect::Unknown(cb)) => format!("callback {cb:#010x}, not mixed"),
        };
        println!("aux {bus}: {name}");
    }
    let mut ours = Vec::new();
    mixer.mix(&mut m.game.audio, &m.data, &mut ours);
    println!(
        "the match's start: {} samples ({} frames)",
        ours.len(),
        ours.len() / melee_audio::FRAME_SAMPLES
    );
    let (mut sim, mut mixing, mut ran) = (Duration::ZERO, Duration::ZERO, 0u32);
    // The music stream moves to its next box as its voice plays into it; a song that stopped
    // (a stale loop flag ends the voice with its first box) stops moving.
    let (mut boxes, mut last_box, mut playing) = (0u32, None, m.game.audio.synth.stream.playing);
    for _ in 0..ticks {
        let t0 = Instant::now();
        let f = m.step_replay(&mut melee_slippi::Device(&replay));
        let ended = f.ended;
        m.recycle(f);
        let t1 = Instant::now();
        mixer.mix(&mut m.game.audio, &m.data, &mut ours);
        let box_now = m.game.audio.synth.stream.playing;
        if box_now != playing {
            (boxes, last_box, playing) = (boxes + 1, Some(ran), box_now);
        }
        sim += t1 - t0;
        mixing += t1.elapsed();
        ran += 1;
        if ended {
            break;
        }
    }
    let ms = |d: Duration| d.as_secs_f64() * 1000.0 / f64::from(ran.max(1));
    println!(
        "{ran} ticks: simulation {:.3} ms a tick, mixing {:.3} ms a tick",
        ms(sim),
        ms(mixing)
    );
    match last_box {
        Some(t) => {
            println!("the music stream moved to a new box {boxes} times, the last in tick {t}")
        }
        None => println!("the music stream never moved to a new box"),
    }
    let s = &mixer.stats;
    println!(
        "mixed {} frames ({:.2} s); drifted voice frames {}, ARAM writes from memory {}, from missing files {} {:?}",
        s.frames,
        ours.len() as f64 / RATE as f64,
        s.drift,
        s.memory_writes,
        s.missing_files,
        s.missing
            .iter()
            .map(|&e| disc.path_of(e).unwrap_or_else(|_| format!("entry {e}")))
            .collect::<Vec<_>>()
    );
    if early {
        println!(
            "early sound effects: {} of {} starts moved a frame sooner",
            s.early, s.starts
        );
        println!(
            "voice frames played a frame ahead: {}, the CPU writing to {} of them",
            s.ahead, s.ahead_writes
        );
    }
    let loud = |x: &[Sample]| {
        let e: f64 = x
            .iter()
            .map(|s| f64::from(s[0]).powi(2) + f64::from(s[1]).powi(2))
            .sum();
        (e / (2 * x.len().max(1)) as f64).sqrt()
    };
    println!(
        "our mix's RMS level: {:.1}; frames the aux effects processed sound in: A {}, B {}",
        loud(&ours),
        s.aux_active[0],
        s.aux_active[1]
    );
    if let Some(path) = &out {
        write_wav(path, &ours).map_err(|e| format!("{path}: {e}"))?;
    }
    compare(&ours, &theirs, window)
}

/// Aligns our mix with the recording and compares them window by window; whether they're
/// sample-exact.
fn compare(ours: &[Sample], theirs: &[Sample], window: f64) -> Result<bool, String> {
    let Some((offset, how)) = align(ours, theirs) else {
        return Err("the two streams don't line up (ours is silent, or too short)".into());
    };
    println!(
        "aligned {how}: our first sample is the recording's {offset} ({:.3} s, frame {:.2})",
        offset as f64 / RATE as f64,
        offset as f64 / melee_audio::FRAME_SAMPLES as f64
    );
    let n = ours.len().min(theirs.len().saturating_sub(offset));
    if n == 0 || n * 10 < ours.len() * 9 {
        return Err(format!(
            "overlap too short: compared {n} of {} samples ({:.2} s)",
            ours.len(),
            n as f64 / RATE as f64
        ));
    }
    let per = ((window * RATE as f64) as usize).max(1);
    let mut all = Window::default();
    let mut first_diff = None;
    for start in (0..n).step_by(per) {
        let mut w = Window::default();
        for i in start..(start + per).min(n) {
            let (a, b) = (ours[i], theirs[offset + i]);
            if a != b && first_diff.is_none() {
                first_diff = Some(i);
            }
            w.add(a, b);
            all.add(a, b);
        }
        println!(
            "{:8.2} s: SNR {:>9}, max error {:5}, equal {:6.2}%",
            start as f64 / RATE as f64,
            w.snr(),
            w.max,
            w.share()
        );
    }
    println!(
        "all {:.2} s: SNR {}, max error {}, equal {:.2}%",
        n as f64 / RATE as f64,
        all.snr(),
        all.max,
        all.share()
    );
    // Only treat `n < ours.len()` as a failing truncation when `theirs` was at least as long as
    // `ours` (meaning alignment shifted past the end of `theirs` to drop trailing samples); a
    // genuinely shorter reference recording (e.g. a 40 s WAV checked against a 2500-tick run)
    // still passes when it covers >= 90% of `ours` with zero sample differences.
    let truncated = theirs.len() >= ours.len() && n < ours.len();
    match (first_diff, truncated) {
        (Some(i), _) => println!(
            "first difference at our sample {i} (frame {}, +{}): ours {:?}, theirs {:?}",
            i / melee_audio::FRAME_SAMPLES,
            i % melee_audio::FRAME_SAMPLES,
            ours[i],
            theirs[offset + i]
        ),
        (None, true) => println!(
            "FAILED: reference ended early ({n} of {} samples compared; {} trailing samples uncompared)",
            ours.len(),
            ours.len() - n
        ),
        (None, false) => println!("sample-exact"),
    }
    Ok(first_diff.is_none() && !truncated)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // The simulation recurses as the original does: a deep stack.
    let child = std::thread::Builder::new()
        .stack_size(512 << 20)
        .spawn(move || run(&args))
        .expect("a thread");
    match child.join() {
        Ok(Ok(true)) => ExitCode::SUCCESS,
        Ok(Ok(false)) => ExitCode::FAILURE,
        Ok(Err(e)) => {
            eprintln!("{e}");
            ExitCode::from(2)
        }
        Err(_) => ExitCode::FAILURE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_wav_bytes(samples: &[Sample]) -> Vec<u8> {
        let data = (samples.len() * 4) as u32;
        let mut b = Vec::with_capacity(44 + samples.len() * 4);
        b.extend_from_slice(b"RIFF");
        b.extend_from_slice(&(36 + data).to_le_bytes());
        b.extend_from_slice(b"WAVEfmt ");
        b.extend_from_slice(&16u32.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&2u16.to_le_bytes());
        b.extend_from_slice(&(RATE as u32).to_le_bytes());
        b.extend_from_slice(&(RATE as u32 * 4).to_le_bytes());
        b.extend_from_slice(&4u16.to_le_bytes());
        b.extend_from_slice(&16u16.to_le_bytes());
        b.extend_from_slice(b"data");
        b.extend_from_slice(&data.to_le_bytes());
        for s in samples {
            b.extend_from_slice(&s[0].to_le_bytes());
            b.extend_from_slice(&s[1].to_le_bytes());
        }
        b
    }

    #[test]
    fn parse_wav_rejects_short_fmt_truncated_chunks_and_partial_samples() {
        let samples = vec![[123i16, -456], [789, -1011]];
        let good = valid_wav_bytes(&samples);
        assert_eq!(parse_wav(&good, "good").unwrap(), samples);

        // Short fmt chunk (< 16 bytes) must error instead of panicking.
        let mut short_fmt = b"RIFF\x18\0\0\0WAVEfmt \x08\0\0\0\x01\0\x02\0\0}\0\0".to_vec();
        short_fmt.extend_from_slice(b"data\0\0\0\0");
        assert!(parse_wav(&short_fmt, "short").is_err());

        // Truncated data chunk body.
        let truncated = &good[..good.len() - 2];
        assert!(parse_wav(truncated, "truncated").is_err());

        // Data chunk whose declared length is not a multiple of 4 bytes (partial stereo sample).
        let mut partial = good.clone();
        partial[40..44].copy_from_slice(&6u32.to_le_bytes());
        partial.truncate(44 + 6);
        assert!(parse_wav(&partial, "partial").is_err());
    }

    #[test]
    fn align_finds_exact_and_cross_correlated_offsets() {
        let mut ours = vec![[0i16; 2]; 200];
        for i in 0..1200 {
            let v = (((i * 37) % 1000) as i16 - 500) * 20;
            ours.push([v, -v]);
        }
        let mut theirs = vec![[0i16; 2]; 350];
        theirs.extend_from_slice(&ours);
        assert_eq!(align(&ours, &theirs), Some((350, "exactly")));

        // Slightly perturbed left channel exercises the rolling-energy cross-correlation path.
        let mut noisy = theirs.clone();
        for s in &mut noisy[350..] {
            s[0] = s[0].saturating_add(1);
        }
        assert_eq!(align(&ours, &noisy), Some((350, "by cross-correlation")));

        // An exact copy of the search window occurring *before* `start` (negative offset) must be
        // skipped rather than short-circuiting to `None` when a valid copy exists at `>= start`.
        let mut with_early_decoy = vec![[0i16; 2]; 50];
        with_early_decoy.extend_from_slice(&ours[200..1224]);
        with_early_decoy.resize(1500, [0i16; 2]);
        with_early_decoy.extend_from_slice(&ours);
        assert_eq!(align(&ours, &with_early_decoy), Some((1500, "exactly")));

        // A slightly noisy decoy early in the recording (>0.99 correlation) must NOT beat a
        // later higher-correlation true match.
        let mut two_peaks = vec![[0i16; 2]; 300];
        let mut decoy_peak: Vec<Sample> = ours
            .iter()
            .enumerate()
            .map(|(i, s)| [s[0].saturating_add(((i % 7) as i16 - 3) * 150), s[1]])
            .collect();
        two_peaks.append(&mut decoy_peak);
        two_peaks.resize(2500, [0i16; 2]);
        let mut true_peak: Vec<Sample> = ours
            .iter()
            .map(|s| [s[0].saturating_add(1), s[1]])
            .collect();
        two_peaks.append(&mut true_peak);
        assert_eq!(
            align(&ours, &two_peaks),
            Some((2500, "by cross-correlation"))
        );

        // Silent or strictly anti-correlated reference recordings have no positive correlation and
        // must return `None` rather than falsely aligning at offset 0.
        let silent = vec![[0i16; 2]; ours.len() + 500];
        assert_eq!(align(&ours, &silent), None);
        let positive = vec![[1000i16, 1000]; 1400];
        let negative = vec![[-1000i16, -1000]; 1600];
        assert_eq!(align(&positive, &negative), None);

        // A tail decoy with <90% remaining overlap must not beat an earlier valid match.
        let mut with_tail_decoy = vec![[0i16; 2]; 100];
        with_tail_decoy.extend(ours.iter().map(|s| [s[0].saturating_add(1), s[1]]));
        with_tail_decoy.extend_from_slice(&ours[200..1224]);
        assert_eq!(
            align(&ours, &with_tail_decoy),
            Some((100, "by cross-correlation"))
        );

        // When two eligible offsets share an exact 1,024-sample prefix, rank by full-stream
        // exact match so an early snippet with a differing tail never beats a later full copy.
        let mut two_exact = vec![[0i16; 2]; 100];
        let mut partial = ours.clone();
        for s in &mut partial[1300..] {
            s[0] = s[0].wrapping_add(500);
        }
        two_exact.extend_from_slice(&partial);
        two_exact.resize(2000, [0i16; 2]);
        two_exact.extend_from_slice(&ours);
        assert_eq!(align(&ours, &two_exact), Some((2000, "exactly")));

        // A fully exact >=90% overlap must beat an earlier longer overlap that has a mismatch.
        let mut long_ours = Vec::with_capacity(2048);
        for i in 0..2048 {
            let v = (((i * 41) % 1000) as i16 - 500) * 20;
            long_ours.push([v, -v]);
        }
        let mut exact_vs_mismatch = long_ours.clone();
        exact_vs_mismatch[1500][0] = exact_vs_mismatch[1500][0].wrapping_add(100);
        // Append an exact 1,848-sample overlap (>= 90% of 2,048 = 1,844) at offset 2048.
        exact_vs_mismatch.extend_from_slice(&long_ours[..1848]);
        assert_eq!(
            align(&long_ours, &exact_vs_mismatch),
            Some((2048, "exactly"))
        );

        // Right-channel-only audio (silent left channel) aligns both exactly and via correlation.
        let right_only: Vec<Sample> = ours.iter().map(|s| [0, s[1]]).collect();
        let mut right_ref = vec![[0i16; 2]; 250];
        right_ref.extend_from_slice(&right_only);
        assert_eq!(align(&right_only, &right_ref), Some((250, "exactly")));
        let mut right_noisy = right_ref.clone();
        for s in &mut right_noisy[250..] {
            s[1] = s[1].saturating_add(1);
        }
        assert_eq!(
            align(&right_only, &right_noisy),
            Some((250, "by cross-correlation"))
        );

        // A trailing sample mismatch on equal-length streams must not pass by shifting to a
        // truncated overlap that drops the mismatching final frame, and long constant signals must
        // fail quickly without quadratic rescanning.
        let theirs_const = vec![[1000i16, 1000]; 4096];
        let mut ours_const = theirs_const.clone();
        *ours_const.last_mut().unwrap() = [1001, 1001];
        assert_eq!(compare(&ours_const, &theirs_const, 1.0), Ok(false));
        assert_eq!(compare(&theirs_const, &theirs_const, 1.0), Ok(true));

        let theirs_long_const = vec![[1000i16, 1000]; 32_768];
        let mut ours_long_const = vec![[1000i16, 1000]; 16_384];
        *ours_long_const.last_mut().unwrap() = [1001, 1001];
        assert_eq!(
            compare(&ours_long_const, &theirs_long_const, 1.0),
            Ok(false)
        );
        // Mid-stream mismatch on a constant signal (matching both prefix and tail) must also stay
        // strictly linear-time and fail cleanly.
        let mut ours_mid_const = vec![[1000i16, 1000]; 16_384];
        ours_mid_const[8192] = [1001, 1001];
        assert_eq!(compare(&ours_mid_const, &theirs_long_const, 1.0), Ok(false));

        // A clip that is >90% leading silence followed by audible audio must not align onto
        // trailing silence in `theirs` without covering its active window (`start + N`).
        let mut mostly_silent = vec![[0i16; 2]; 18_500];
        for i in 0..1500 {
            let v = (((i * 29) % 800) as i16 - 400) * 20;
            mostly_silent.push([v, -v]);
        }
        let mut ref_with_silent_tail = mostly_silent.clone();
        ref_with_silent_tail[19_900][0] = ref_with_silent_tail[19_900][0].wrapping_add(10);
        ref_with_silent_tail.extend(std::iter::repeat_n([0i16; 2], 18_200));
        assert_eq!(
            align(&mostly_silent, &ref_with_silent_tail),
            Some((0, "exactly"))
        );

        // Short identical clips with fewer than 1,024 samples after the first audible sample still
        // align via linear-time exact matching, and short clips with a difference still align via
        // the available active window so they can be compared.
        let mut short_ours = vec![[0i16; 2]; 200];
        short_ours.extend((0..300).map(|i| [(i * 50) as i16, -(i * 50) as i16]));
        let mut short_theirs = vec![[0i16; 2]; 40];
        short_theirs.extend_from_slice(&short_ours);
        assert_eq!(align(&short_ours, &short_theirs), Some((40, "exactly")));

        let mut short_diff = short_ours.clone();
        short_diff[250][0] = short_diff[250][0].wrapping_add(100);
        assert_eq!(
            align(&short_diff, &short_theirs),
            Some((40, "by cross-correlation"))
        );

        // Short clip where `theirs` is slightly shorter than `ours` (95% >= 90% overlap) still
        // aligns at offset 0 and at nonzero feasible offsets (e.g. 4 leading samples + 91 matching
        // samples -> 91% >= 90% overlap) both exactly and with a changed sample.
        let mut ours_100: Vec<Sample> = (1..=100).map(|i| [i * 100, -i * 100]).collect();
        let theirs_95 = ours_100[..95].to_vec();
        assert_eq!(align(&ours_100, &theirs_95), Some((0, "exactly")));
        assert_eq!(compare(&ours_100, &theirs_95, 1.0), Ok(true));

        let mut theirs_95_shifted = vec![[777, -777]; 4];
        theirs_95_shifted.extend_from_slice(&ours_100[..91]);
        assert_eq!(align(&ours_100, &theirs_95_shifted), Some((4, "exactly")));
        assert_eq!(compare(&ours_100, &theirs_95_shifted, 1.0), Ok(true));

        ours_100[40][0] = ours_100[40][0].wrapping_add(200);
        assert_eq!(
            align(&ours_100, &theirs_95),
            Some((0, "by cross-correlation"))
        );
        assert_eq!(compare(&ours_100, &theirs_95, 1.0), Ok(false));
        assert_eq!(
            align(&ours_100, &theirs_95_shifted),
            Some((4, "by cross-correlation"))
        );
        assert_eq!(compare(&ours_100, &theirs_95_shifted, 1.0), Ok(false));
    }
}
