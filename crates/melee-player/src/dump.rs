//! Frame and audio dumps for Slippi Dolphin's command line (docs/milestone-7.md, task 13, design
//! call 8): written where the playback Dolphin writes its own, under its names, so tools that
//! read Slippi Dolphin's dumps (slp2mp4 and its kind) find them.
//!
//! **What turns them on** is the user folder's `Config/Dolphin.ini`, as for Dolphin (`-u DIR`,
//! else the settings folder): `[Movie] DumpFrames` and `[DSP] DumpAudio`. `Config/GFX.ini`'s
//! `[Settings]` give the video's `DumpFormat` (`avi`), `DumpCodec`, `UseFFV1`, `BitrateKbps`
//! (2500), `DumpPath` (a whole path that wins over the rest) and `EFBScale` (the internal
//! resolution, when `--scale` doesn't give one).
//!
//! **Where:** the video in `--output-directory`, else the user folder's `Dump/Frames/`, as
//! `framedump0.avi` (`--output-filename-base NAME`: `NAME.avi`); the audio in
//! `--output-directory`, else `Dump/Audio/`, as `dspdump.wav` (`NAME.wav`). A file already there
//! is replaced.
//!
//! **What:** the frames shown, one a tick, each the frame the renderer made at the internal
//! resolution (as Dolphin dumps with `InternalResolutionFrameDumps`, which slp2mp4 turns on),
//! a frame a tick at the ticks' 60 a second (a tick that doesn't render, about one in 1001
//! where Melee's 59.94 Hz video skips its display pass, shows the frame before again, as the
//! player shows it); and the mix of the same ticks, 32 kHz stereo, 16-bit, a 60th of a second
//! of Melee's time each, so both last as long. The frames a replay fast-forwards (before its start frame) are
//! neither, as Dolphin dumps no sound for them and draws no frame.
//!
//! **The video's encoder** is an `ffmpeg` found on the path, which those tools need anyway,
//! given the frames raw on its standard input: the format's default codec as Dolphin's libav
//! picks it (MPEG-4 Part 2 tagged XVID for AVI), at the bitrate, a keyframe every 12 frames, in
//! YUV 4:2:0, or FFV1 or the named codec. With no `ffmpeg`, an AVI is written uncompressed
//! (24-bit RGB, OpenDML's RIFF chunks past the first gigabyte). melee-hd links no video encoder.
//!
//! Both files are readable at every moment: the WAV's and the AVI's sizes are written again as
//! they grow, and `ffmpeg` finishes its file when its input closes, so a tool that stops the
//! program once the last frame's line is printed (as slp2mp4 stops the playback Dolphin) keeps
//! everything.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Frames a second, as a fraction: a frame a tick, 60 a second (`TICK_RATE`, the rate Melee's
/// clock and its mix run at).
pub const FPS: (u32, u32) = (60, 1);
/// The mix's sample rate.
pub const SAMPLE_RATE: u32 = melee_audio::output::RATE;

/// An INI file as Dolphin's `IniFile` reads it: sections and keys in any case.
#[derive(Default)]
pub struct Ini {
    entries: Vec<(String, String, String)>,
}

impl Ini {
    pub fn parse(text: &str) -> Ini {
        let mut ini = Ini::default();
        let mut section = String::new();
        for line in text.lines() {
            let line = line.trim();
            if let Some(name) = line.strip_prefix('[').and_then(|l| l.split(']').next()) {
                section = name.trim().to_ascii_lowercase();
            } else if let Some((k, v)) = line.split_once('=') {
                ini.entries.push((
                    section.clone(),
                    k.trim().to_ascii_lowercase(),
                    v.trim().trim_matches('"').to_owned(),
                ));
            }
        }
        ini
    }

    pub fn read(path: &Path) -> Ini {
        std::fs::read_to_string(path).map_or_else(|_| Ini::default(), |t| Ini::parse(&t))
    }

    pub fn get(&self, section: &str, key: &str) -> Option<&str> {
        let (s, k) = (section.to_ascii_lowercase(), key.to_ascii_lowercase());
        (self.entries.iter().rev())
            .find(|(es, ek, _)| *es == s && *ek == k)
            .map(|(_, _, v)| v.as_str())
    }

    /// A boolean as Dolphin's `TryParse` reads one: `true` or `1`, in any case.
    pub fn flag(&self, section: &str, key: &str) -> bool {
        self.get(section, key)
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    }
}

/// What the dumps are and where they go.
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub frames: Option<PathBuf>,
    pub audio: Option<PathBuf>,
    pub format: String,
    pub codec: String,
    pub ffv1: bool,
    pub bitrate_kbps: u32,
    /// The internal resolution GFX.ini's `EFBScale` asks for (none: automatic).
    pub scale: Option<u32>,
}

impl Config {
    /// The dumps the user folder `user` turns on, with the command line's
    /// `--output-directory` and `--output-filename-base`.
    pub fn read(user: &Path, output_dir: Option<&str>, base: Option<&str>) -> Config {
        let dolphin = Ini::read(&user.join("Config").join("Dolphin.ini"));
        let gfx = Ini::read(&user.join("Config").join("GFX.ini"));
        Config::from(&dolphin, &gfx, user, output_dir, base)
    }

    pub fn from(
        dolphin: &Ini,
        gfx: &Ini,
        user: &Path,
        output_dir: Option<&str>,
        base: Option<&str>,
    ) -> Config {
        let format = gfx
            .get("Settings", "DumpFormat")
            .filter(|f| !f.is_empty())
            .unwrap_or("avi")
            .to_owned();
        let base = base.filter(|b| !b.is_empty());
        let dir = |sub: &str| {
            output_dir
                .filter(|d| !d.is_empty())
                .map_or_else(|| user.join("Dump").join(sub), PathBuf::from)
        };
        let dump_path = gfx.get("Settings", "DumpPath").filter(|p| !p.is_empty());
        let frames = dolphin
            .flag("Movie", "DumpFrames")
            .then(|| match dump_path {
                Some(p) => PathBuf::from(p),
                None => dir("Frames").join(match base {
                    Some(b) => format!("{b}.{format}"),
                    None => format!("framedump0.{format}"),
                }),
            });
        let audio = dolphin.flag("DSP", "DumpAudio").then(|| {
            dir("Audio").join(match base {
                Some(b) => format!("{b}.wav"),
                None => "dspdump.wav".to_owned(),
            })
        });
        Config {
            frames,
            audio,
            format,
            codec: gfx.get("Settings", "DumpCodec").unwrap_or("").to_owned(),
            ffv1: gfx.flag("Settings", "UseFFV1"),
            bitrate_kbps: gfx
                .get("Settings", "BitrateKbps")
                .and_then(|b| b.parse().ok())
                .unwrap_or(2500),
            scale: gfx
                .get("Settings", "EFBScale")
                .and_then(|s| s.parse().ok())
                .and_then(efb_scale),
        }
    }

    pub fn any(&self) -> bool {
        self.frames.is_some() || self.audio.is_some()
    }
}

/// melee-hd's internal resolution for Dolphin's `EFBScale`: 2 is 1x, 3 1.5x, 4 2x, 5 2.5x, 6
/// 3x, then 4x to 8x; the half steps go up to the next whole one. The automatic ones (0, 1) give
/// none.
pub fn efb_scale(v: i32) -> Option<u32> {
    match v {
        2 => Some(1),
        3 | 4 => Some(2),
        5 | 6 => Some(3),
        7..=11 => Some(v as u32 - 3),
        _ => None,
    }
}

/// A 16-bit stereo WAV whose sizes are written again as it grows.
pub struct Wav {
    file: File,
    bytes: u32,
    since: u32,
    scratch: Vec<u8>,
}

/// How many bytes of samples go between rewrites of the sizes: about a second.
const WAV_RESIZE: u32 = SAMPLE_RATE * 4;

impl Wav {
    pub fn create(path: &Path) -> std::io::Result<Wav> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let mut file = File::create(path)?;
        file.write_all(&wav_header(0))?;
        file.flush()?;
        Ok(Wav {
            file,
            bytes: 0,
            since: 0,
            scratch: Vec::new(),
        })
    }

    fn file_id(&self) -> Option<melee_slippi::replay::FileId> {
        melee_slippi::replay::file_id(&self.file)
    }

    pub fn write(&mut self, samples: &[[i16; 2]]) -> std::io::Result<()> {
        let n = u32::try_from(samples.len().saturating_mul(4)).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "the audio dump passed WAV's 4 GB limit",
            )
        })?;
        let next = self
            .bytes
            .checked_add(n)
            .filter(|&b| b <= u32::MAX - 36)
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "the audio dump passed WAV's 4 GB limit",
                )
            })?;
        self.scratch.clear();
        self.scratch.reserve(n as usize);
        for s in samples {
            self.scratch.extend_from_slice(&s[0].to_le_bytes());
            self.scratch.extend_from_slice(&s[1].to_le_bytes());
        }
        if let Err(e) = self.file.write_all(&self.scratch) {
            self.truncate_to_committed();
            return Err(e);
        }
        self.bytes = next;
        self.since = self.since.saturating_add(n);
        if self.since >= WAV_RESIZE {
            self.since = 0;
            self.resize()?;
        }
        Ok(())
    }

    /// Trims any uncommitted partial bytes written by a failed `write_all` so the file length
    /// always matches `44 + self.bytes` (complete stereo frames) before a subsequent `resize()`.
    fn truncate_to_committed(&mut self) {
        let valid_len = 44 + u64::from(self.bytes);
        let _ = self.file.set_len(valid_len);
        let _ = self.file.seek(SeekFrom::Start(valid_len));
    }

    fn resize(&mut self) -> std::io::Result<()> {
        let res = (|| -> std::io::Result<()> {
            self.file.flush()?;
            self.file.seek(SeekFrom::Start(0))?;
            self.file.write_all(&wav_header(self.bytes))?;
            self.file.seek(SeekFrom::End(0))?;
            Ok(())
        })();
        if res.is_err() {
            // Never leave the file cursor inside the 44-byte header if a resize write or seek
            // fails; restore the cursor to the committed end of sample data.
            self.truncate_to_committed();
        }
        res
    }

    pub fn finish(mut self) -> std::io::Result<u32> {
        self.resize()?;
        self.file.flush()?;
        Ok(self.bytes / 4)
    }
}

fn wav_header(data: u32) -> [u8; 44] {
    let mut h = [0u8; 44];
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&(36 + data).to_le_bytes());
    h[8..16].copy_from_slice(b"WAVEfmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes());
    h[22..24].copy_from_slice(&2u16.to_le_bytes());
    h[24..28].copy_from_slice(&SAMPLE_RATE.to_le_bytes());
    h[28..32].copy_from_slice(&(SAMPLE_RATE * 4).to_le_bytes());
    h[32..34].copy_from_slice(&4u16.to_le_bytes());
    h[34..36].copy_from_slice(&16u16.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&data.to_le_bytes());
    h
}

/// Bounded message queue feeding `ffmpeg`'s standard input on a dedicated writer thread so a
/// wedged encoder that stops draining stdin times out and gets killed instead of blocking
/// `Video::frame`, `Dump::flush`, or `Video::finish` indefinitely.
pub struct FfmpegPipe {
    state: Arc<(Mutex<PipeShared>, Condvar)>,
    thread: Option<std::thread::JoinHandle<()>>,
}

const FFMPEG_PIPE_CAPACITY: usize = 2;
const FFMPEG_DEFAULT_TIMEOUT: Duration = Duration::from_secs(15);

enum PipeMsg {
    Frame(Vec<u8>),
    Flush(u64),
}

struct PipeShared {
    queue: VecDeque<PipeMsg>,
    spare: Vec<Vec<u8>>,
    flushed_seq: u64,
    next_seq: u64,
    close: bool,
    done: bool,
    err: Option<String>,
}

impl FfmpegPipe {
    fn new(stdin: ChildStdin) -> Self {
        let state = Arc::new((
            Mutex::new(PipeShared {
                queue: VecDeque::with_capacity(FFMPEG_PIPE_CAPACITY),
                spare: Vec::with_capacity(FFMPEG_PIPE_CAPACITY),
                flushed_seq: 0,
                next_seq: 0,
                close: false,
                done: false,
                err: None,
            }),
            Condvar::new(),
        ));
        let worker = Arc::clone(&state);
        let thread = match std::thread::Builder::new()
            .name("ffmpeg-stdin".into())
            .spawn(move || {
                let mut writer = BufWriter::new(stdin);
                let (lock, cvar) = &*worker;
                loop {
                    let msg = {
                        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                        while st.queue.is_empty() && !st.close {
                            st = cvar.wait(st).unwrap_or_else(|e| e.into_inner());
                        }
                        if let Some(m) = st.queue.pop_front() {
                            cvar.notify_all();
                            Some(m)
                        } else {
                            None
                        }
                    };
                    match msg {
                        Some(PipeMsg::Frame(buf)) => {
                            let res = writer.write_all(&buf);
                            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                            if let Err(e) = res
                                && st.err.is_none()
                            {
                                st.err = Some(e.to_string());
                            }
                            if st.spare.len() + st.queue.len() <= FFMPEG_PIPE_CAPACITY {
                                st.spare.push(buf);
                            }
                            cvar.notify_all();
                        }
                        Some(PipeMsg::Flush(seq)) => {
                            let res = writer.flush();
                            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                            if let Err(e) = res
                                && st.err.is_none()
                            {
                                st.err = Some(e.to_string());
                            }
                            st.flushed_seq = seq;
                            cvar.notify_all();
                        }
                        None => {
                            let res = writer.flush();
                            drop(writer);
                            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                            if let Err(e) = res
                                && st.err.is_none()
                            {
                                st.err = Some(e.to_string());
                            }
                            st.done = true;
                            cvar.notify_all();
                            break;
                        }
                    }
                }
            }) {
            Ok(t) => Some(t),
            Err(e) => {
                let (lock, cvar) = &*state;
                let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                st.err = Some(format!("failed to spawn ffmpeg stdin writer: {e}"));
                st.done = true;
                cvar.notify_all();
                None
            }
        };
        Self { state, thread }
    }

    fn send_frame(&self, rgba: &[u8], timeout: Duration) -> Result<(), PipeWaitError> {
        let (lock, cvar) = &*self.state;
        let deadline = Instant::now() + timeout;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        while st.queue.len() >= FFMPEG_PIPE_CAPACITY && !st.done && st.err.is_none() {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                return Err(PipeWaitError::TimedOut);
            };
            let (guard, _) = cvar
                .wait_timeout(st, rem)
                .unwrap_or_else(|e| e.into_inner());
            st = guard;
        }
        if let Some(e) = st.err.clone() {
            return Err(PipeWaitError::Io(e));
        }
        if st.done || st.close {
            return Err(PipeWaitError::Closed);
        }
        let mut buf = st.spare.pop().unwrap_or_default();
        buf.clear();
        buf.extend_from_slice(rgba);
        st.queue.push_back(PipeMsg::Frame(buf));
        cvar.notify_all();
        Ok(())
    }

    fn flush(&self, timeout: Duration) -> Result<(), PipeWaitError> {
        let (lock, cvar) = &*self.state;
        let deadline = Instant::now() + timeout;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(e) = st.err.clone() {
            return Err(PipeWaitError::Io(e));
        }
        if st.done || st.close {
            return Err(PipeWaitError::Closed);
        }
        st.next_seq += 1;
        let target = st.next_seq;
        st.queue.push_back(PipeMsg::Flush(target));
        cvar.notify_all();
        while st.flushed_seq < target && !st.done && st.err.is_none() {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                return Err(PipeWaitError::TimedOut);
            };
            let (guard, _) = cvar
                .wait_timeout(st, rem)
                .unwrap_or_else(|e| e.into_inner());
            st = guard;
        }
        if let Some(e) = st.err.clone() {
            Err(PipeWaitError::Io(e))
        } else {
            Ok(())
        }
    }

    /// Signals EOF, waits up to `idle_timeout` (extending while `progress_path` grows) for the
    /// writer thread to flush and close stdin, and returns `Ok(first_io_err)` or `Err(())` on
    /// timeout.
    fn close_and_wait(
        &mut self,
        idle_timeout: Duration,
        progress_path: Option<&Path>,
    ) -> Result<Option<String>, ()> {
        let (lock, cvar) = &*self.state;
        {
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            st.close = true;
            cvar.notify_all();
        }
        let start = Instant::now();
        let max_total = Duration::from_secs(600);
        let mut deadline = start + idle_timeout;
        let mut last_size = progress_path.and_then(|p| std::fs::metadata(p).ok().map(|m| m.len()));
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        while !st.done {
            let now = Instant::now();
            if let Some(p) = progress_path
                && let Ok(meta) = std::fs::metadata(p)
            {
                let len = meta.len();
                if last_size != Some(len) {
                    last_size = Some(len);
                    deadline = (now + idle_timeout).min(start + max_total);
                }
            }
            let Some(rem) = deadline.checked_duration_since(now) else {
                return Err(());
            };
            let step = rem.min(Duration::from_millis(50));
            let (guard, _) = cvar
                .wait_timeout(st, step)
                .unwrap_or_else(|e| e.into_inner());
            st = guard;
        }
        let err = st.err.take();
        drop(st);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        Ok(err)
    }

    /// Aborts any pending frames and closes the queue; caller should kill the child first if the
    /// writer thread may be blocked on a full OS pipe, then call `join`.
    fn abort(&self) {
        let (lock, cvar) = &*self.state;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        st.queue.clear();
        st.close = true;
        cvar.notify_all();
    }

    /// Waits up to `timeout` for the writer thread to finish and joins it if it exited; detaches
    /// rather than blocking forever if a rogue descendant still holds the pipe read end open.
    fn join_bounded(&mut self, timeout: Duration) {
        let (lock, cvar) = &*self.state;
        let deadline = Instant::now() + timeout;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        while !st.done {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            let (guard, _) = cvar
                .wait_timeout(st, rem)
                .unwrap_or_else(|e| e.into_inner());
            st = guard;
        }
        let finished = st.done;
        drop(st);
        if finished && let Some(t) = self.thread.take() {
            let _ = t.join();
        } else {
            // Detach the handle so dropping FfmpegPipe doesn't block after timeout.
            self.thread.take();
        }
    }
}

enum PipeWaitError {
    TimedOut,
    Closed,
    Io(String),
}

/// The video's writer: `ffmpeg`'s standard input, or melee-hd's uncompressed AVI.
pub enum Video {
    Ffmpeg {
        child: Option<Child>,
        pipe: Option<FfmpegPipe>,
        out_path: PathBuf,
        size: (u32, u32),
        pipe_timeout: Duration,
        killed: bool,
    },
    Avi(Avi),
}

/// `ffmpeg`'s arguments for frames of `size` into `path`, as `config` asks.
pub fn ffmpeg_args(config: &Config, size: (u32, u32), path: &Path) -> Vec<String> {
    let mut a: Vec<String> = [
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-f",
        "rawvideo",
        "-pixel_format",
        "rgba",
        "-video_size",
    ]
    .map(str::to_owned)
    .into();
    a.push(format!("{}x{}", size.0, size.1));
    a.push("-framerate".into());
    a.push(format!("{}/{}", FPS.0, FPS.1));
    a.extend(["-i", "-"].map(str::to_owned));
    if !config.codec.is_empty() {
        a.extend(["-c:v".to_owned(), config.codec.clone()]);
    } else if config.ffv1 {
        a.extend(["-c:v", "ffv1"].map(str::to_owned));
    } else if config.format == "avi" {
        a.extend(["-c:v", "mpeg4", "-vtag", "XVID"].map(str::to_owned));
    }
    if config.ffv1 && config.codec.is_empty() {
        a.extend(["-pix_fmt", "bgr0"].map(str::to_owned));
    } else {
        a.extend(["-b:v".to_owned(), format!("{}k", config.bitrate_kbps)]);
        a.extend(["-g", "12", "-pix_fmt", "yuv420p"].map(str::to_owned));
    }
    a.extend(["-f".to_owned(), config.format.clone()]);
    // Prefix with `file:` so FFmpeg always opens the literal local filesystem path and never
    // interprets a leading `proto:` (e.g. `file:out.wav` or `pipe:1`) as a protocol specifier.
    a.push(format!("file:{}", path.display()));
    a
}

impl Video {
    /// Starts the video at `path` for frames of `size`: through `ffmpeg` if it's on the path,
    /// else uncompressed (an AVI only), refusing to overwrite an open audio dump (`avoid`).
    fn create_checking(
        config: &Config,
        path: &Path,
        size: (u32, u32),
        avoid: Option<melee_slippi::replay::FileId>,
    ) -> Result<Video, String> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
        if let Some(avoid_id) = avoid
            && path_file_id(path) == Some(avoid_id)
        {
            return Err(format!(
                "video dump {} resolves to the same file as the open audio dump",
                path.display()
            ));
        }
        let mut cmd = Command::new("ffmpeg");
        melee_gpu::needs::clean_child_env(&mut cmd);
        cmd.args(ffmpeg_args(config, size, path))
            .stdin(Stdio::piped())
            .stdout(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let spawned = cmd.spawn();
        match spawned {
            Ok(mut child) => {
                let pipe = child.stdin.take().map(FfmpegPipe::new);
                eprintln!("dumping frames to {} through ffmpeg", path.display());
                Ok(Video::Ffmpeg {
                    child: Some(child),
                    pipe,
                    out_path: path.to_owned(),
                    size,
                    pipe_timeout: FFMPEG_DEFAULT_TIMEOUT,
                    killed: false,
                })
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if config.format != "avi" {
                    return Err(format!(
                        "dumping frames as {} needs ffmpeg on the path",
                        config.format
                    ));
                }
                eprintln!(
                    "dumping frames to {} uncompressed (no ffmpeg on the path)",
                    path.display()
                );
                Avi::create_checking(path, size, avoid)
                    .map(Video::Avi)
                    .map_err(|e| format!("{}: {e}", path.display()))
            }
            Err(e) => Err(format!("ffmpeg: {e}")),
        }
    }

    /// The frame's size.
    pub fn size(&self) -> (u32, u32) {
        match self {
            Video::Ffmpeg { size, .. } => *size,
            Video::Avi(a) => (a.width, a.height),
        }
    }

    /// One frame, RGBA rows from the top.
    pub fn frame(&mut self, rgba: &[u8]) -> Result<(), String> {
        match self {
            Video::Ffmpeg {
                child,
                pipe,
                pipe_timeout,
                killed,
                ..
            } => {
                let res = pipe
                    .as_ref()
                    .ok_or_else(|| "ffmpeg's input closed".to_owned())?
                    .send_frame(rgba, *pipe_timeout);
                match res {
                    Ok(()) => Ok(()),
                    Err(PipeWaitError::Closed) => Err("ffmpeg's input closed".into()),
                    Err(PipeWaitError::Io(e)) => Err(format!("ffmpeg: {e}")),
                    Err(PipeWaitError::TimedOut) => {
                        *killed = true;
                        kill_and_join_ffmpeg(child, pipe);
                        Err(format!(
                            "ffmpeg timed out after {} ms accepting frames",
                            pipe_timeout.as_millis()
                        ))
                    }
                }
            }
            Video::Avi(a) => a.frame(rgba).map_err(|e| e.to_string()),
        }
    }

    /// Flushes any queued frames to `ffmpeg`'s stdin (or updates AVI headers).
    pub fn flush(&mut self) -> Result<(), String> {
        match self {
            Video::Ffmpeg {
                child,
                pipe,
                pipe_timeout,
                killed,
                ..
            } => {
                let Some(p) = pipe.as_ref() else {
                    return if *killed {
                        Err("ffmpeg was terminated after timing out".into())
                    } else {
                        Ok(())
                    };
                };
                match p.flush(*pipe_timeout) {
                    Ok(()) => Ok(()),
                    Err(PipeWaitError::Closed) => Err("ffmpeg's input closed".into()),
                    Err(PipeWaitError::Io(e)) => Err(format!("ffmpeg: {e}")),
                    Err(PipeWaitError::TimedOut) => {
                        *killed = true;
                        kill_and_join_ffmpeg(child, pipe);
                        Err(format!(
                            "ffmpeg timed out after {} ms flushing frames",
                            pipe_timeout.as_millis()
                        ))
                    }
                }
            }
            Video::Avi(a) => a.resize().map_err(|e| e.to_string()),
        }
    }

    /// Ends the file: `ffmpeg` finishes it once its input closes.
    pub fn finish(mut self) -> Result<(), String> {
        match &mut self {
            Video::Ffmpeg {
                child,
                pipe,
                out_path,
                pipe_timeout,
                killed,
                ..
            } => {
                if *killed {
                    return Err("ffmpeg was terminated after timing out".into());
                }
                // Flush and close stdin on the writer thread with a bounded timeout so a wedged
                // encoder cannot hang `finish()` before `wait_or_kill`, then wait while output
                // makes forward progress.
                let flush_err = if let Some(mut p) = pipe.take() {
                    match p.close_and_wait(*pipe_timeout, Some(out_path.as_path())) {
                        Ok(err) => err,
                        Err(()) => {
                            *killed = true;
                            if let Some(c) = child.take() {
                                kill_and_reap_bounded(c, Duration::from_millis(500));
                            }
                            p.abort();
                            p.join_bounded(Duration::from_millis(500));
                            return Err(format!(
                                "ffmpeg timed out after {} ms flushing input",
                                pipe_timeout.as_millis()
                            ));
                        }
                    }
                } else {
                    None
                };
                let status = match child.take() {
                    Some(c) => wait_or_kill(c, *pipe_timeout, Some(out_path.as_path()))?,
                    None => return Ok(()),
                };
                if !status.success() {
                    Err(format!("ffmpeg failed ({status})"))
                } else if let Some(e) = flush_err {
                    Err(format!("ffmpeg: {e}"))
                } else {
                    Ok(())
                }
            }
            Video::Avi(a) => a.finish().map_err(|e| e.to_string()),
        }
    }
}

fn kill_and_reap_bounded(mut child: Child, timeout: Duration) {
    let _ = child.kill();
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return,
            Ok(None) => {
                if Instant::now() >= deadline {
                    // On Unix, hand an unreaped child (e.g. stuck in uninterruptible I/O) to a
                    // detached reaper thread so it cannot remain a zombie until process exit.
                    let _ = std::thread::Builder::new()
                        .name("ffmpeg-reap".into())
                        .spawn(move || {
                            let _ = child.wait();
                        });
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

fn kill_and_join_ffmpeg(child: &mut Option<Child>, pipe: &mut Option<FfmpegPipe>) {
    if let Some(c) = child.take() {
        kill_and_reap_bounded(c, Duration::from_millis(500));
    }
    if let Some(mut p) = pipe.take() {
        p.abort();
        p.join_bounded(Duration::from_millis(500));
    }
}

fn wait_or_kill(
    mut child: Child,
    idle_timeout: std::time::Duration,
    progress_path: Option<&Path>,
) -> Result<std::process::ExitStatus, String> {
    let start = std::time::Instant::now();
    let max_total = std::time::Duration::from_secs(600);
    let mut deadline = start + idle_timeout;
    let mut last_size = progress_path.and_then(|p| std::fs::metadata(p).ok().map(|m| m.len()));
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => {
                let now = std::time::Instant::now();
                if let Some(p) = progress_path
                    && let Ok(meta) = std::fs::metadata(p)
                {
                    let len = meta.len();
                    if last_size != Some(len) {
                        last_size = Some(len);
                        deadline = (now + idle_timeout).min(start + max_total);
                    }
                }
                if now >= deadline {
                    kill_and_reap_bounded(child, Duration::from_millis(500));
                    return Err(format!(
                        "ffmpeg timed out after {} s without output progress while finalizing",
                        idle_timeout.as_secs()
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(e) => return Err(format!("ffmpeg: {e}")),
        }
    }
}

impl Drop for Video {
    fn drop(&mut self) {
        if let Video::Ffmpeg { child, pipe, .. } = self {
            // Abort unsent queued frames and close stdin so a healthy encoder sees EOF cleanly;
            // if the writer thread is wedged on a full pipe, kill the child to break the pipe and
            // join the thread without hanging.
            if let Some(mut p) = pipe.take() {
                p.abort();
                if p.close_and_wait(Duration::from_millis(500), None).is_err() {
                    if let Some(c) = child.take() {
                        kill_and_reap_bounded(c, Duration::from_millis(500));
                    }
                    p.join_bounded(Duration::from_millis(500));
                }
            }
            if let Some(c) = child.take() {
                let _ = wait_or_kill(c, Duration::from_secs(3), None);
            }
        }
    }
}

/// The most bytes a RIFF chunk of the AVI holds before the next (OpenDML's `AVIX`) starts.
const RIFF_LIMIT: u64 = 1 << 30;

/// An uncompressed AVI (24-bit bottom-up RGB), its sizes and counts written again as it grows.
pub struct Avi {
    file: BufWriter<File>,
    width: u32,
    height: u32,
    stride: u32,
    /// Frames in all and in the first RIFF.
    frames: u32,
    first_frames: u32,
    /// Where the RIFF chunk now written starts, and its `movi` list.
    riff: u64,
    movi: u64,
    at: u64,
    row: Vec<u8>,
}

// The header's places (the first RIFF's), for the rewrites.
const AVIH_TOTAL: u64 = 0x30;
const STRH_LENGTH: u64 = 0x8C;
const DMLH_TOTAL: u64 = 0xE8;
const HEADER_LEN: u64 = 0x1EC;

impl Avi {
    #[cfg(test)]
    pub fn create(path: &Path, size: (u32, u32)) -> std::io::Result<Avi> {
        Avi::create_checking(path, size, None)
    }

    fn create_checking(
        path: &Path,
        (width, height): (u32, u32),
        avoid: Option<melee_slippi::replay::FileId>,
    ) -> std::io::Result<Avi> {
        let stride = width
            .checked_mul(3)
            .and_then(|w| w.checked_next_multiple_of(4))
            .ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "frame too wide")
            })?;
        let frame = stride.checked_mul(height).ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "frame too large")
        })?;
        let max_bytes_per_sec = u64::from(frame).saturating_mul(60).min(u64::from(u32::MAX)) as u32;
        let mut h = Vec::with_capacity(HEADER_LEN as usize);
        let u32s = |h: &mut Vec<u8>, v: &[u32]| {
            for x in v {
                h.extend_from_slice(&x.to_le_bytes());
            }
        };
        h.extend_from_slice(b"RIFF\0\0\0\0AVI LIST");
        u32s(&mut h, &[460]);
        h.extend_from_slice(b"hdrlavih");
        u32s(
            &mut h,
            &[
                56,
                (1_000_000u64 * u64::from(FPS.1) / u64::from(FPS.0)) as u32,
                max_bytes_per_sec,
                0,
                0x10, // AVIF_TRUSTCKTYPE
                0,
                0,
                1,
                frame,
                width,
                height,
                0,
                0,
                0,
                0,
            ],
        );
        h.extend_from_slice(b"LIST");
        u32s(&mut h, &[4 + 8 + 56 + 8 + 40]);
        h.extend_from_slice(b"strlstrh");
        u32s(&mut h, &[56]);
        h.extend_from_slice(b"vidsDIB ");
        u32s(&mut h, &[0, 0, 0, FPS.1, FPS.0, 0, 0, frame, u32::MAX, 0]);
        for v in [0u16, 0, width as u16, height as u16] {
            h.extend_from_slice(&v.to_le_bytes());
        }
        h.extend_from_slice(b"strf");
        u32s(&mut h, &[40, 40, width, height]);
        h.extend_from_slice(&1u16.to_le_bytes());
        h.extend_from_slice(&24u16.to_le_bytes());
        u32s(&mut h, &[0, frame, 0, 0, 0, 0]);
        h.extend_from_slice(b"LIST");
        u32s(&mut h, &[4 + 8 + 248]);
        h.extend_from_slice(b"odmldmlh");
        u32s(&mut h, &[248]);
        h.resize(h.len() + 248, 0);
        debug_assert_eq!(h.len(), 0x1E0);
        // The `movi` list.
        let movi = h.len() as u64;
        h.extend_from_slice(b"LIST\0\0\0\0movi");
        debug_assert_eq!(&h[AVIH_TOTAL as usize - 24..][..4], b"avih");
        let raw = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        if let Some(avoid_id) = avoid
            && melee_slippi::replay::file_id(&raw) == Some(avoid_id)
        {
            return Err(std::io::Error::other(
                "resolves to the same file as the open audio dump",
            ));
        }
        raw.set_len(0)?;
        let mut file = BufWriter::new(raw);
        file.write_all(&h)?;
        let at = h.len() as u64;
        let mut a = Avi {
            file,
            width,
            height,
            stride,
            frames: 0,
            first_frames: 0,
            riff: 0,
            movi,
            at,
            row: Vec::with_capacity(stride as usize),
        };
        a.resize()?;
        Ok(a)
    }

    pub fn frame(&mut self, rgba: &[u8]) -> std::io::Result<()> {
        let size = self.stride * self.height;
        if self.at + 8 + u64::from(size) - self.riff > RIFF_LIMIT {
            // The next RIFF chunk, `AVIX`, with a `movi` list of its own.
            self.resize()?;
            self.riff = self.at;
            self.file.write_all(b"RIFF\0\0\0\0AVIXLIST\0\0\0\0movi")?;
            self.movi = self.at + 12;
            self.at += 24;
        }
        self.file.write_all(b"00db")?;
        self.file.write_all(&size.to_le_bytes())?;
        let w = self.width as usize;
        for y in (0..self.height as usize).rev() {
            self.row.clear();
            for p in rgba[y * w * 4..(y + 1) * w * 4].as_chunks::<4>().0 {
                self.row.extend_from_slice(&[p[2], p[1], p[0]]);
            }
            self.row.resize(self.stride as usize, 0);
            self.file.write_all(&self.row)?;
        }
        self.at += 8 + u64::from(size);
        self.frames += 1;
        if self.riff == 0 {
            self.first_frames += 1;
        }
        if self.frames.is_multiple_of(60) {
            self.resize()?;
        }
        Ok(())
    }

    /// Writes the sizes and counts as they stand.
    fn resize(&mut self) -> std::io::Result<()> {
        self.file.flush()?;
        let f = self.file.get_mut();
        let mut put = |at: u64, v: u32| -> std::io::Result<()> {
            f.seek(SeekFrom::Start(at))?;
            f.write_all(&v.to_le_bytes())
        };
        put(self.riff + 4, (self.at - self.riff - 8) as u32)?;
        put(self.movi + 4, (self.at - self.movi - 8) as u32)?;
        put(AVIH_TOTAL, self.first_frames)?;
        put(STRH_LENGTH, self.frames)?;
        put(DMLH_TOTAL, self.frames)?;
        f.seek(SeekFrom::Start(self.at))?;
        Ok(())
    }

    pub fn finish(&mut self) -> std::io::Result<()> {
        self.resize()?;
        self.file.flush()
    }
}

/// The dumps of a run: the video opened at its first frame (whose size it takes), the audio
/// at once, both kept across the replays a queue plays, as Dolphin keeps one dump for its run.
pub struct Dump {
    config: Config,
    video: Option<Video>,
    wav: Option<Wav>,
    pub frames: u64,
    pub samples: u64,
    failed: bool,
}

/// Canonicalizes the deepest existing ancestor of `path` and reattaches any non-existent tail
/// components so relative and absolute spellings of a non-existent destination share the same
/// canonical prefix (e.g. Windows `\\?\` verbatim prefixes and resolved parent symlinks/junctions).
fn canonicalize_existing_prefix(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    let mut tail = Vec::new();
    let mut cur = path;
    while let Some(parent) = cur.parent() {
        if let Some(name) = cur.file_name() {
            tail.push(name.to_os_string());
        }
        if let Ok(mut canon) = std::fs::canonicalize(parent) {
            for part in tail.into_iter().rev() {
                canon.push(part);
            }
            return canon;
        }
        if parent == cur {
            break;
        }
        cur = parent;
    }
    path.to_path_buf()
}

/// Multi-file/pattern-expanding FFmpeg muxers (e.g. `image2`, `segment`, `hls`, `dash`,
/// `webm_chunk`, `hds`, `smoothstreaming`, `tee`, `fifo`) that cannot safely target a single
/// verified video output path even under `file:`.
fn is_pattern_muxer(format: &str) -> bool {
    matches!(
        format.to_ascii_lowercase().as_str(),
        "image2"
            | "segment"
            | "stream_segment"
            | "ssegment"
            | "hls"
            | "dash"
            | "webm_chunk"
            | "hds"
            | "smoothstreaming"
            | "tee"
            | "fifo"
    )
}

#[cfg(windows)]
fn normalize_windows_lexical(path: &Path) -> PathBuf {
    let is_verbatim = matches!(
        path.components().next(),
        Some(std::path::Component::Prefix(p)) if p.kind().is_verbatim()
    );
    if is_verbatim {
        return path.to_path_buf();
    }
    let mut cur = if path.is_absolute() {
        PathBuf::new()
    } else {
        std::env::current_dir().unwrap_or_default()
    };
    for comp in path.components() {
        match comp {
            std::path::Component::Prefix(p) => cur.push(p.as_os_str()),
            std::path::Component::RootDir => cur.push(comp.as_os_str()),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                cur.pop();
            }
            std::path::Component::Normal(name) => cur.push(name),
        }
    }
    cur
}

/// Resolves `path` using OS path semantics so symlinked directories, junctions, and dangling
/// symlinks map to the same physical target the OS opens.
fn resolve_dest(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        // Ordinary Win32 paths fold `.` and `..` lexically BEFORE consulting directory junctions
        // or symlinks (`C:\a\link\..\out.wav` -> `C:\a\out.wav`). After lexical normalization,
        // follow any dangling leaf symlink via `read_link` (bounded to 16 hops) before
        // canonicalizing the deepest existing ancestor.
        let mut cur = normalize_windows_lexical(path);
        for _ in 0..16 {
            if std::fs::canonicalize(&cur).is_ok() {
                break;
            }
            if std::fs::symlink_metadata(&cur).is_ok_and(|m| m.file_type().is_symlink())
                && let Ok(target) = std::fs::read_link(&cur)
            {
                let next = if target.is_absolute() {
                    target
                } else {
                    cur.parent()
                        .map(Path::to_path_buf)
                        .unwrap_or_default()
                        .join(target)
                };
                cur = normalize_windows_lexical(&next);
                continue;
            }
            break;
        }
        canonicalize_existing_prefix(&cur)
    }
    #[cfg(not(windows))]
    resolve_dest_depth(path, 0)
}

#[cfg(not(windows))]
fn resolve_dest_depth(path: &Path, depth: u8) -> PathBuf {
    let mut cur = if path.is_absolute() {
        PathBuf::new()
    } else {
        std::env::current_dir().unwrap_or_default()
    };
    for comp in path.components() {
        match comp {
            std::path::Component::Prefix(p) => cur.push(p.as_os_str()),
            std::path::Component::RootDir => cur.push(comp.as_os_str()),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                // On Unix, `..` traverses through symlink targets physically.
                if let Ok(canon) = std::fs::canonicalize(&cur) {
                    cur = canon;
                }
                cur.pop();
            }
            std::path::Component::Normal(name) => {
                cur.push(name);
                if depth < 16
                    && std::fs::symlink_metadata(&cur).is_ok_and(|m| m.file_type().is_symlink())
                {
                    if let Ok(canon) = std::fs::canonicalize(&cur) {
                        cur = canon;
                    } else if let Ok(target) = std::fs::read_link(&cur) {
                        let base = cur.parent().map(Path::to_path_buf).unwrap_or_default();
                        let next = if target.is_absolute() {
                            target
                        } else {
                            base.join(target)
                        };
                        cur = resolve_dest_depth(&next, depth + 1);
                    }
                }
            }
        }
    }
    canonicalize_existing_prefix(&cur)
}

/// Cross-platform file identity (`(dev, ino)` on Unix; `(volume_serial, file_index)` on Windows
/// via non-truncating read open) for an existing path.
fn path_file_id(path: &Path) -> Option<melee_slippi::replay::FileId> {
    let meta = std::fs::metadata(path).ok()?;
    if let Some(id) = melee_slippi::replay::metadata_file_id(&meta) {
        return Some(id);
    }
    let file = File::open(path).ok()?;
    melee_slippi::replay::file_id(&file)
}

/// Whether two dump destinations already coincide before either file is opened (resolved target
/// equality, or matching on-disk file identity across hard links / mount / case-insensitive dirs).
fn paths_coincide(a: &Path, b: &Path) -> bool {
    if let (Some(ia), Some(ib)) = (path_file_id(a), path_file_id(b))
        && ia == ib
    {
        return true;
    }
    resolve_dest(a) == resolve_dest(b)
}

impl Dump {
    pub fn new(config: Config) -> Result<Dump, String> {
        if config.frames.is_some() && is_pattern_muxer(&config.format) {
            return Err(format!(
                "video dump format `{}` is a multi-file sequence muxer and is not supported for single-file frame dumps",
                config.format
            ));
        }
        if let (Some(video), Some(audio)) = (&config.frames, &config.audio)
            && paths_coincide(video, audio)
        {
            return Err(format!(
                "video dump {} and audio dump {} resolve to the same file",
                video.display(),
                audio.display()
            ));
        }
        let audio_link_existed = config
            .audio
            .as_ref()
            .is_some_and(|p| std::fs::symlink_metadata(p).is_ok());
        let audio_target_existed = config
            .audio
            .as_ref()
            .is_some_and(|p| std::fs::metadata(p).is_ok());
        let wav = match &config.audio {
            Some(p) => Some(Wav::create(p).map_err(|e| format!("{}: {e}", p.display()))?),
            None => None,
        };
        // Re-check file identity once the WAV exists on disk: catches dangling symlinks and
        // case-insensitive destination directories without rejecting distinct names on
        // case-sensitive volumes.
        if let (Some(video), Some(audio), Some(w)) = (&config.frames, &config.audio, &wav)
            && let (Some(wid), Some(vid)) = (w.file_id(), path_file_id(video))
            && wid == vid
        {
            // If `audio` was a pre-existing dangling symlink, `Wav::create` created its target
            // file, not the symlink itself: resolve that target before dropping `wav` so we
            // unlink only the newly created target and leave the user's symlink intact.
            let created_path = if audio_target_existed {
                None
            } else if audio_link_existed {
                std::fs::canonicalize(audio).ok()
            } else {
                Some(audio.clone())
            };
            drop(wav);
            if let Some(p) = created_path {
                let _ = std::fs::remove_file(p);
            }
            return Err(format!(
                "video dump {} and audio dump {} resolve to the same file",
                video.display(),
                audio.display()
            ));
        }
        if let Some(p) = &config.audio {
            eprintln!("dumping audio to {}", p.display());
        }
        Ok(Dump {
            config,
            video: None,
            wav,
            frames: 0,
            samples: 0,
            failed: false,
        })
    }

    pub fn wants_frames(&self) -> bool {
        self.config.frames.is_some() && !self.failed
    }

    /// One tick's frame (RGBA rows from the top, `size`) and mix.
    pub fn tick(
        &mut self,
        frame: Option<(&[u8], (u32, u32))>,
        samples: &[[i16; 2]],
    ) -> Result<(), String> {
        if let Some(w) = &mut self.wav {
            w.write(samples)
                .map_err(|e| format!("the audio dump: {e}"))?;
            self.samples += samples.len() as u64;
        }
        if let (Some(path), Some((rgba, size))) = (&self.config.frames, frame)
            && !self.failed
        {
            if self.video.is_none() {
                let avoid = self.wav.as_ref().and_then(Wav::file_id);
                self.video = Some(
                    Video::create_checking(&self.config, path, size, avoid).inspect_err(|_| {
                        self.failed = true;
                    })?,
                );
            }
            let v = self.video.as_mut().expect("the video");
            if v.size() != size {
                return Err(format!(
                    "the frames changed size from {:?} to {size:?}: the video keeps the first",
                    v.size()
                ));
            }
            v.frame(rgba)?;
            self.frames += 1;
        }
        Ok(())
    }

    /// Everything written so far handed on (the WAV's sizes rewritten, `ffmpeg` given every
    /// frame): a replay's end does it, so a tool that stops the program then keeps it all.
    pub fn flush(&mut self) -> Result<(), String> {
        let wav_res = self.wav.as_mut().map_or(Ok(()), |w| {
            w.resize().map_err(|e| format!("the audio dump: {e}"))
        });
        let vid_res = self.video.as_mut().map_or(Ok(()), Video::flush);
        wav_res?;
        vid_res
    }

    pub fn finish(self) -> Result<(), String> {
        // Finish audio and video sinks independently so a WAV finalization error never drops
        // queued video frames into `Video::drop`.
        let wav_res = self.wav.map_or(Ok(()), |w| {
            w.finish()
                .map(|_| ())
                .map_err(|e| format!("the audio dump: {e}"))
        });
        let vid_res = self.video.map_or(Ok(()), Video::finish);
        wav_res?;
        vid_res
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("melee-hd-dump-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn the_dumps_go_where_dolphin_writes_them() {
        let user = Path::new("U");
        let on = Ini::parse("[Movie]\nDumpFrames = True\n[DSP]\ndumpaudio=1\n");
        let c = Config::from(&on, &Ini::default(), user, None, None);
        assert_eq!(
            c.frames,
            Some(user.join("Dump").join("Frames").join("framedump0.avi"))
        );
        assert_eq!(
            c.audio,
            Some(user.join("Dump").join("Audio").join("dspdump.wav"))
        );
        assert_eq!((c.bitrate_kbps, c.scale), (2500, None));
        let c = Config::from(&on, &Ini::default(), user, Some("out"), Some("game"));
        assert_eq!(c.frames, Some(Path::new("out").join("game.avi")));
        assert_eq!(c.audio, Some(Path::new("out").join("game.wav")));
        let gfx = Ini::parse(
            "[Settings]\nDumpFormat = mkv\nBitrateKbps = 16000\nEFBScale = 5\nDumpPath = x/y.mkv\n",
        );
        let c = Config::from(&on, &gfx, user, Some("out"), None);
        assert_eq!(c.frames, Some(PathBuf::from("x/y.mkv")));
        assert_eq!((c.format.as_str(), c.bitrate_kbps), ("mkv", 16000));
        assert_eq!(c.scale, Some(3));
        let off = Ini::parse("[Movie]\nDumpFrames = False\n[DSP]\nDumpAudio = 0\n");
        assert!(!Config::from(&off, &gfx, user, None, None).any());
        // slp2mp4 writes DumpFramesSlient (sic): only DumpFrames counts.
        assert!(Config::from(&on, &gfx, user, None, None).any());
    }

    #[test]
    fn efb_scales_round_up_to_whole_ones() {
        let got: Vec<_> = (-1..=12).map(efb_scale).collect();
        let none = None;
        assert_eq!(
            got,
            [
                none,
                none,
                none,
                Some(1),
                Some(2),
                Some(2),
                Some(3),
                Some(3),
                Some(4),
                Some(5),
                Some(6),
                Some(7),
                Some(8),
                none
            ]
        );
    }

    #[test]
    fn ffmpeg_gets_dolphins_codec() {
        let c = Config {
            frames: None,
            audio: None,
            format: "avi".into(),
            codec: String::new(),
            ffv1: false,
            bitrate_kbps: 2500,
            scale: None,
        };
        let a = ffmpeg_args(&c, (640, 480), Path::new("f.avi")).join(" ");
        assert_eq!(
            a,
            "-hide_banner -loglevel error -y -f rawvideo -pixel_format rgba -video_size 640x480 -framerate 60/1 -i - -c:v mpeg4 -vtag XVID -b:v 2500k -g 12 -pix_fmt yuv420p -f avi file:f.avi"
        );
        // A filename containing a protocol-like prefix (`file:out.wav`) must still be wrapped
        // with `file:` so FFmpeg opens the literal filename instead of stripping the prefix.
        assert_eq!(
            ffmpeg_args(&c, (640, 480), Path::new("file:out.wav"))
                .last()
                .map(String::as_str),
            Some("file:file:out.wav")
        );
        let ffv1 = Config {
            ffv1: true,
            ..c.clone()
        };
        assert!(
            ffmpeg_args(&ffv1, (2, 2), Path::new("f"))
                .join(" ")
                .contains("-c:v ffv1 -pix_fmt bgr0 -f avi")
        );
        let named = Config {
            codec: "libx264".into(),
            format: "mp4".into(),
            ..c
        };
        assert!(
            ffmpeg_args(&named, (2, 2), Path::new("f"))
                .join(" ")
                .contains("-c:v libx264 -b:v 2500k")
        );
    }

    #[test]
    fn a_wav_is_readable_as_it_grows() {
        let d = scratch("wav");
        let p = d.join("a.wav");
        let mut w = Wav::create(&p).unwrap();
        let samples: Vec<[i16; 2]> = (0..40_000).map(|i| [i as i16, -(i as i16)]).collect();
        w.write(&samples[..33_000]).unwrap();
        // A second's worth rewrote the sizes: what's there reads as a whole WAV.
        let b = std::fs::read(&p).unwrap();
        assert_eq!(&b[..4], b"RIFF");
        let data = u32::from_le_bytes(b[40..44].try_into().unwrap());
        assert_eq!(data, 33_000 * 4);
        assert_eq!(u32::from_le_bytes(b[4..8].try_into().unwrap()), 36 + data);
        w.write(&samples[33_000..]).unwrap();
        assert_eq!(w.finish().unwrap(), 40_000);
        let b = std::fs::read(&p).unwrap();
        assert_eq!(b.len(), 44 + 160_000);
        assert_eq!(&b[..44], &wav_header(160_000));
        assert_eq!(u32::from_le_bytes(b[24..28].try_into().unwrap()), 32_000);
        assert_eq!(&b[44 + 4..44 + 8], &[1, 0, 0xFF, 0xFF]);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The AVI's chunks, walked: (fourcc, size, offset of the data) for every chunk at the
    /// top level and in the lists named.
    fn walk(b: &[u8], from: usize, to: usize, out: &mut Vec<(String, u32, usize)>) {
        let mut at = from;
        while at + 8 <= to {
            let id = String::from_utf8_lossy(&b[at..at + 4]).into_owned();
            let size = u32::from_le_bytes(b[at + 4..at + 8].try_into().unwrap());
            out.push((id.clone(), size, at + 8));
            if id == "RIFF" || id == "LIST" {
                walk(b, at + 12, at + 8 + size as usize, out);
            }
            at += 8 + size as usize + (size as usize & 1);
        }
    }

    #[test]
    fn an_uncompressed_avi_holds_every_frame() {
        let d = scratch("avi");
        let p = d.join("f.avi");
        let (w, h) = (6u32, 2u32);
        let mut a = Avi::create(&p, (w, h)).unwrap();
        for i in 0..3u8 {
            let rgba: Vec<u8> = (0..w * h).flat_map(|px| [i, px as u8, 200, 255]).collect();
            a.frame(&rgba).unwrap();
        }
        a.finish().unwrap();
        let b = std::fs::read(&p).unwrap();
        let mut chunks = Vec::new();
        walk(&b, 0, b.len(), &mut chunks);
        let ids: Vec<&str> = chunks.iter().map(|c| c.0.as_str()).collect();
        assert_eq!(
            ids,
            [
                "RIFF", "LIST", "avih", "LIST", "strh", "strf", "LIST", "dmlh", "LIST", "00db",
                "00db", "00db"
            ]
        );
        assert_eq!(chunks[0].1 as usize, b.len() - 8);
        let total =
            |at: u64| u32::from_le_bytes(b[at as usize..at as usize + 4].try_into().unwrap());
        assert_eq!(
            (total(AVIH_TOTAL), total(STRH_LENGTH), total(DMLH_TOTAL)),
            (3, 3, 3)
        );
        // Bottom-up BGR rows padded to four bytes: the last frame's first stored row is its
        // bottom one.
        let (_, size, at) = chunks[11];
        assert_eq!(size, 20 * 2);
        assert_eq!(&b[at..at + 6], &[200, 6, 2, 200, 7, 2]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn ffmpeg_finish_reports_exit_status_ahead_of_broken_pipe_and_drop_reaps_child() {
        use std::io::Read;

        // Child exits immediately with a non-zero code; waiting for its stdout EOF ensures the
        // pipe is already closed before `finish()` flushes buffered stdin.
        let mut cmd = if cfg!(windows) {
            let mut c = Command::new("cmd");
            c.args(["/C", "exit", "7"]);
            c
        } else {
            let mut c = Command::new("sh");
            c.args(["-c", "exit 7"]);
            c
        };
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn failing child");
        let mut stdout = child.stdout.take().expect("stdout");
        let pipe = child.stdin.take().map(FfmpegPipe::new);
        let mut sink = Vec::new();
        let _ = stdout.read_to_end(&mut sink);
        let mut video = Video::Ffmpeg {
            child: Some(child),
            pipe,
            out_path: PathBuf::new(),
            size: (2, 2),
            pipe_timeout: Duration::from_secs(5),
            killed: false,
        };
        // Queue a small chunk so `finish()` flushes into the broken pipe.
        let _ = video.frame(&[0u8; 64]);
        let err = video.finish().expect_err("non-zero child status");
        assert!(
            err.starts_with("ffmpeg failed ("),
            "expected exit status ahead of broken-pipe flush error, got: {err}"
        );

        // Dropping `Video::Ffmpeg` without calling `finish()` closes stdin first and reaps the
        // child without hanging.
        let mut wait_cmd = if cfg!(windows) {
            let mut c = Command::new("cmd");
            c.args(["/C", "findstr", "^"]);
            c
        } else {
            Command::new("cat")
        };
        let mut wait_child = wait_cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn stdin-reading child");
        let wait_pipe = wait_child.stdin.take().map(FfmpegPipe::new);
        let dropped = Video::Ffmpeg {
            child: Some(wait_child),
            pipe: wait_pipe,
            out_path: PathBuf::new(),
            size: (2, 2),
            pipe_timeout: Duration::from_secs(5),
            killed: false,
        };
        drop(dropped);
    }

    #[test]
    fn ffmpeg_wedged_stdin_times_out_and_kills_child() {
        // Spawn a child that keeps stdin open without ever reading from it, then push enough data
        // to fill the OS pipe buffer + FfmpegPipe queue so `frame()` / `finish()` must time out
        // and kill the child cleanly instead of deadlocking.
        let mut cmd = if cfg!(windows) {
            let mut c = Command::new("powershell");
            c.args(["-NoProfile", "-Command", "Start-Sleep -Seconds 30"]);
            c
        } else {
            let mut c = Command::new("sleep");
            c.arg("30");
            c
        };
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sleeping child");
        let pipe = child.stdin.take().map(FfmpegPipe::new);
        let mut video = Video::Ffmpeg {
            child: Some(child),
            pipe,
            out_path: PathBuf::new(),
            size: (256, 256),
            pipe_timeout: Duration::from_millis(200),
            killed: false,
        };
        let big_frame = vec![0x5Au8; 256 * 256 * 4];
        let start = Instant::now();
        let mut timed_out = false;
        for _ in 0..16 {
            if let Err(e) = video.frame(&big_frame) {
                assert!(e.contains("timed out"), "unexpected error: {e}");
                timed_out = true;
                break;
            }
        }
        if timed_out {
            let err = video
                .finish()
                .expect_err("finish after timeout-kill must report error");
            assert!(err.contains("terminated"), "unexpected error: {err}");
        } else {
            let err = video.finish().expect_err("wedged child must time out");
            assert!(err.contains("timed out"), "unexpected error: {err}");
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "wedged pipe did not abort promptly"
        );
    }

    #[test]
    fn wav_truncate_to_committed_restores_header_file_length_parity() {
        let d = scratch("wav-partial");
        let p = d.join("audio.wav");
        let mut w = Wav::create(&p).unwrap();
        w.write(&[[100, -100], [200, -200]]).unwrap();
        // Simulate a partial write that appended 3 trailing bytes before failing.
        w.file.write_all(&[1, 2, 3]).unwrap();
        w.truncate_to_committed();
        let frames = w.finish().unwrap();
        assert_eq!(frames, 2);
        let raw = std::fs::read(&p).unwrap();
        assert_eq!(raw.len(), 44 + 8);
        assert_eq!(u32::from_le_bytes(raw[4..8].try_into().unwrap()), 36 + 8);
        assert_eq!(u32::from_le_bytes(raw[40..44].try_into().unwrap()), 8);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn dump_rejects_coincident_video_and_audio_destinations_without_truncating() {
        let d = scratch("coincident-dest");
        let audio = d.join("same.wav");
        std::fs::write(&audio, b"keep-me").unwrap();
        let aliased = d.join(".").join("sub").join("..").join("same.wav");
        let cfg = Config {
            frames: Some(aliased),
            audio: Some(audio.clone()),
            format: "avi".to_owned(),
            codec: String::new(),
            ffv1: false,
            bitrate_kbps: 2500,
            scale: None,
        };
        let err = Dump::new(cfg)
            .err()
            .expect("coincident destinations must be rejected");
        assert!(err.contains("same file"), "unexpected error: {err}");
        assert_eq!(
            std::fs::read(&audio).unwrap(),
            b"keep-me",
            "rejected coincident dump must not truncate existing file"
        );

        // Hard-linked aliases must be rejected on both Windows and Unix without truncating.
        let hard = d.join("hardlink.avi");
        std::fs::hard_link(&audio, &hard).unwrap();
        let cfg_hard = Config {
            frames: Some(hard),
            audio: Some(audio.clone()),
            format: "avi".to_owned(),
            codec: String::new(),
            ffv1: false,
            bitrate_kbps: 2500,
            scale: None,
        };
        assert!(Dump::new(cfg_hard).is_err());
        assert_eq!(std::fs::read(&audio).unwrap(), b"keep-me");

        // Unix symlink + `..` traversal (`link -> other/sub`, `link/../out.wav` == `other/out.wav`)
        // and dangling symlink (`dangling.wav -> fresh.avi`) must both be caught.
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let other_sub = d.join("other").join("sub");
            std::fs::create_dir_all(&other_sub).unwrap();
            let link = d.join("link");
            symlink(&other_sub, &link).unwrap();
            let via_link = link.join("..").join("out.wav");
            let direct = d.join("other").join("out.wav");
            assert!(
                paths_coincide(&via_link, &direct),
                "symlink + `..` must resolve physically before folding"
            );

            let target = d.join("fresh.avi");
            let dangling = d.join("dangling.wav");
            symlink(&target, &dangling).unwrap();
            let cfg_dangling = Config {
                frames: Some(target.clone()),
                audio: Some(dangling.clone()),
                format: "avi".to_owned(),
                codec: String::new(),
                ffv1: false,
                bitrate_kbps: 2500,
                scale: None,
            };
            assert!(
                Dump::new(cfg_dangling).is_err(),
                "dangling symlink pointing at video destination must be rejected"
            );
            assert!(
                !target.exists(),
                "rejected dangling symlink must not leave target behind"
            );
            assert!(
                std::fs::symlink_metadata(&dangling).is_ok(),
                "rejected dangling symlink must not delete the user's symlink"
            );
        }

        // `Avi::create_checking` must inspect the opened handle's FileId before truncating so an
        // alias created right before video open never truncates the open WAV.
        let wav_path = d.join("keep.wav");
        let wav = Wav::create(&wav_path).unwrap();
        let wid = wav.file_id().expect("wav file_id");
        let err = Avi::create_checking(&wav_path, (4, 4), Some(wid))
            .err()
            .expect("Avi::create_checking must reject matching FileId");
        assert!(err.to_string().contains("same file"), "unexpected: {err}");
        drop(wav);
        assert_eq!(
            std::fs::metadata(&wav_path).unwrap().len(),
            44,
            "rejected Avi::create_checking must not truncate existing WAV"
        );

        // Multi-file sequence muxers (e.g. `image2` expanding `%d` even under `file:`) must be
        // rejected upfront before creating or touching any files.
        let img_cfg = Config {
            frames: Some(d.join("dspdump%d.wav")),
            audio: Some(d.join("dspdump1.wav")),
            format: "image2".to_owned(),
            codec: "mjpeg".to_owned(),
            ffv1: false,
            bitrate_kbps: 2500,
            scale: None,
        };
        let err = Dump::new(img_cfg)
            .err()
            .expect("multi-file sequence muxer must be rejected");
        assert!(err.contains("multi-file"), "unexpected: {err}");
        assert!(!d.join("dspdump1.wav").exists());

        let _ = std::fs::remove_dir_all(&d);
    }
}
