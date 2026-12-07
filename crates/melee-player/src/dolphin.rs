//! Slippi Dolphin's command line played in a hidden window (`--hidden`, and whenever the user
//! folder turns a dump on, [`crate::dump`]): no window and no sound, the replays the comm file
//! names played one after another as fast as they run, their frames drawn only when they're
//! dumped, and the program quits once they end: a replay's end with nothing new in the comm
//! file, a queue's last (after its `[NO_GAME]`). Before the first replay it waits for the comm
//! file to name one it can read, as the playback Dolphin does.
//!
//! The window's own play of a comm file (the replay viewer's, `main.rs`'s `App`) stays on a
//! replay's last frame as the playback Dolphin stays on its waiting screen, `-b` or not, and
//! plays what the comm file names next.

use std::process::ExitCode;
use std::time::Duration;

use crate::comm::{self, Loaded, Player};
use crate::dump::{self, Dump};
use crate::{Args, Session, console, gpu_for, pipelines, prepare_match, present};

/// Frames drawn, not dumped, before a replay's start frame.
const WARM_FRAMES: i32 = 10;

/// The samples a dumped tick adds: its own (the mixer's 5 ms frames, three or four a tick), but
/// of a long tick's (one that ran a load's length: the match's start) only the last, as many
/// as bring the sound to the frames' length so far.
fn tick_samples(samples: &[[i16; 2]], ticks: u64, written: u64) -> &[[i16; 2]] {
    let (rate, fps) = (u64::from(dump::SAMPLE_RATE), dump::FPS);
    let tick = (rate * u64::from(fps.1)).div_ceil(u64::from(fps.0)) as usize;
    if samples.len() <= 2 * tick {
        return samples;
    }
    let due = (ticks * rate * u64::from(fps.1)).div_ceil(u64::from(fps.0));
    let take = (due.saturating_sub(written) as usize).min(samples.len());
    &samples[samples.len() - take..]
}

/// How often the comm file is looked at while nothing plays.
const LOOK: Duration = Duration::from_millis(16);

/// The user folder: `-u`'s, else the settings folder.
pub fn user_folder(args: &Args) -> std::path::PathBuf {
    args.user
        .as_ref()
        .map_or_else(crate::settings::folder, std::path::PathBuf::from)
}

/// The dumps the command line's user folder turns on.
pub fn dump_config(args: &Args) -> dump::Config {
    dump::Config::read(
        &user_folder(args),
        args.output_dir.as_deref(),
        args.output_base.as_deref(),
    )
}

/// The comm file's next replay: looked for until one loads (said once while waiting, if
/// `say`), or none once `patient` gives up.
pub fn first_replay(
    player: &mut Player,
    say: bool,
    mut patient: impl FnMut() -> bool,
) -> Option<Loaded> {
    let mut said = !say;
    loop {
        if let Some(l) = player.poll_candidate() {
            return Some(l);
        }
        if !said {
            eprintln!(
                "waiting for the comm file {} to name a replay that can be read",
                player.comm.path().display()
            );
            said = true;
        }
        if !patient() {
            return None;
        }
        std::thread::sleep(LOOK);
    }
}

/// The session for a replay the comm file named, its player in it (given back with why, when
/// the match can't start).
pub fn session_for(
    args: &Args,
    loaded: Loaded,
    player: Player,
) -> Result<Session, (String, Box<Player>)> {
    session_for_classified(args, loaded, player).map_err(|(e, p)| (e.into_string(), p))
}

fn session_for_classified(
    args: &Args,
    loaded: Loaded,
    mut player: Player,
) -> Result<Session, (crate::session::StartError, Box<Player>)> {
    let watch = loaded.watch;
    let lras = Player::is_lras(&loaded.replay);
    let path = watch.path.clone();
    match Session::start_with_classified(args, Some((loaded.replay, path))) {
        Ok(mut s) => {
            player.commit_start(&watch, lras);
            s.cli = Some(Box::new(player));
            Ok(s)
        }
        Err(e) => Err((e, Box::new(player))),
    }
}

/// The window's first session for a comm file (none without one): its first replay, waited
/// for.
pub fn open(args: &Args) -> Option<Result<Session, String>> {
    let comm = args.comm.as_ref()?;
    let mut p = Player::new(comm, args.cout, comm::stdout());
    let loaded = first_replay(&mut p, true, || true).expect("waited for");
    Some(session_for(args, loaded, p).map_err(|(e, _)| e))
}

/// Plays the comm file's replays hidden, dumping as the user folder says.
pub fn run(args: &Args) -> ExitCode {
    let config = dump_config(args);
    let mut dump = match config.any().then(|| Dump::new(config.clone())).transpose() {
        Ok(d) => d,
        Err(e) => {
            console::fatal(&e);
            return ExitCode::FAILURE;
        }
    };
    let scale = if args.given.scale {
        crate::scale_for(
            args.scale,
            args.size,
            args.aspect,
            args.filters.supersampling,
        )
    } else {
        config
            .scale
            .map(|s| s.clamp(1, args.aspect.max_scale()))
            .unwrap_or_else(|| {
                crate::scale_for(
                    args.scale,
                    args.size,
                    args.aspect,
                    args.filters.supersampling,
                )
            })
    };
    let gpu = dump
        .as_ref()
        .is_some_and(Dump::wants_frames)
        .then(present::Gpu::new);
    let played = play(
        args,
        comm::stdout(),
        dump.as_mut(),
        gpu.as_ref().map(|g| (g, scale)),
    );
    let mut status = match played {
        Ok(_) => ExitCode::SUCCESS,
        Err(e) => {
            console::fatal(&e);
            ExitCode::FAILURE
        }
    };
    if let Some(d) = dump {
        let (frames, samples) = (d.frames, d.samples);
        match d.finish() {
            Ok(()) => eprintln!(
                "dumped {frames} frames and {samples} samples ({:.3} s of sound)",
                samples as f64 / f64::from(dump::SAMPLE_RATE)
            ),
            Err(e) => {
                console::fatal(&e);
                status = ExitCode::FAILURE;
            }
        }
    }
    status
}

/// The hidden window's play: the comm file's replays one after another, `--cout`'s lines to
/// `out`, each frame read in a replay's watched stretch (not fast-forwarded) dumped with its
/// tick's mix, its frame drawn on `gpu` at its internal resolution when the dump has frames.
/// The replays played.
pub fn play(
    args: &Args,
    out: Box<dyn std::io::Write + Send>,
    mut dump: Option<&mut Dump>,
    gpu: Option<(&present::Gpu, u32)>,
) -> Result<u32, String> {
    // Heard nowhere: the mix is made all the same, for the audio dump.
    let mut args = args.clone();
    args.mute = true;
    // Validate the disc image before polling or consuming queue entries so a missing/invalid disc
    // fails fast with a non-zero exit instead of skipping every queued replay or waiting forever.
    melee_data::disc::Disc::open(crate::restore::playable(&args.disc))
        .map_err(|e| format!("{}: {}", args.disc, crate::settings::why(&e)))?;
    let comm_path = args.comm.clone().expect("a comm file");
    let mut player = Player::new(&comm_path, args.cout, out);
    let mut played = 0u32;
    // Queued replay entries attempted (loaded or skipped): if a queue had entries and every one
    // failed to boot, exit with an error once the queue empties instead of waiting forever.
    let mut attempted = 0u32;
    // The ticks dumped, over all the replays.
    let mut dumped = 0u64;
    // Previous replay's renderer kept briefly across queued replays so transforms aren't
    // recompiled from scratch on every queue entry.
    let mut prev_renderer: Option<melee_gpu::Renderer> = None;
    loop {
        // Before the first replay, wait as long as it takes; once any replay has played or a
        // queued entry has been attempted, distinguish an idle/empty queue (popping the finished
        // entry on the first idle poll and stopping on the second) from a pending next replay
        // (IO retry backoff or mid-write file), which waits up to `PATIENCE` per candidate entry.
        let mut idle_looks = 0u32;
        let mut pending_since: Option<(comm::PendingKey, std::time::Instant)> = None;
        let mut said = played > 0 || attempted > 0;
        let loaded = loop {
            let outcome = player.poll_status();
            attempted += player.take_skipped_terminal();
            match outcome {
                comm::PollOutcome::Loaded(l) => break Some(*l),
                comm::PollOutcome::Idle => {
                    pending_since = None;
                    idle_looks += 1;
                    if (played > 0 || attempted > 0) && idle_looks >= 2 {
                        break None;
                    }
                }
                comm::PollOutcome::Pending(key) => {
                    if played > 0 || attempted > 0 || player.comm.settings.queue_mode() {
                        let start = match &mut pending_since {
                            Some((prev_key, start)) if *prev_key == key => *start,
                            slot => {
                                let now = std::time::Instant::now();
                                *slot = Some((key, now));
                                now
                            }
                        };
                        if start.elapsed() > comm::PATIENCE + std::time::Duration::from_secs(1) {
                            if player.comm.settings.queue_mode() {
                                player.skip_pending_queue_entry();
                                attempted += 1;
                                pending_since = None;
                                continue;
                            }
                            break None;
                        }
                    }
                }
            }
            if !said {
                eprintln!(
                    "waiting for the comm file {} to name a replay that can be read",
                    player.comm.path().display()
                );
                said = true;
            }
            std::thread::sleep(LOOK);
        };
        let Some(loaded) = loaded else {
            drop(prev_renderer);
            if let Some((g, _)) = gpu {
                pipelines::save_driver_cache(g);
            }
            if played == 0 && attempted > 0 {
                return Err("none of the queued replays could be played".to_owned());
            }
            return Ok(played);
        };
        attempted += 1;
        let watch = loaded.watch.clone();
        eprintln!("playing the replay {} (hidden)", watch.path);
        let mut session = match session_for_classified(&args, loaded, player) {
            Ok(s) => s,
            Err((crate::session::StartError::Replay(e), p)) if p.comm.settings.queue_mode() => {
                eprintln!("{e}");
                player = *p;
                continue;
            }
            Err((e, _)) => return Err(e.into_string()),
        };
        played += 1;
        let mut frames = crate::session::make_match_frames(&session.dol, args.aspect, &args);
        let mut renderer = gpu.map(|(g, scale)| {
            let mut r = g.renderer(scale, args.msaa, args.aspect);
            if args.fast
                && let Some(donor) = prev_renderer.as_mut()
            {
                r.share_transforms(donor);
            }
            prev_renderer = None;
            let mut r = pipelines::warmed(r);
            r.xfb_readback = true;
            gpu_for(r, args.one_thread, args.fast)
        });
        if let Some(r) = &mut renderer {
            prepare_match(r, &frames, &session);
        }
        let rest = [melee_sim::input::pad::PadStatus::default(); 4];
        // The frame shown: the last drawn (a tick that doesn't render shows the one before, as
        // the console's video does), black before the first.
        let mut shown_image: Option<melee_gpu::Frame> = None;
        let size = gpu.map(|(_, scale)| (args.aspect.efb_width(scale), 480 * scale));
        let mut at = melee_slippi::replay::GAME_FIRST_FRAME - 1;
        loop {
            let f = session.tick(rest);
            let read = session.cli_read.take();
            if let Some((i, _)) = read {
                at = i;
            }
            // Drawn from a few frames before the start frame on (the frame builder and the
            // renderer carry a little from frame to frame), the fast-forward before it not.
            if let Some(r) = &mut renderer
                && !f.draws.is_empty()
                && at >= watch.start_frame.saturating_sub(WARM_FRAMES)
            {
                let (game, data) = (session.game(), session.data());
                let images = if r.is_fast() {
                    r.draw(&mut frames, game, data, &f.draws, None)
                } else {
                    let fifo = frames.frame(game, data, &f.draws);
                    r.run(&frames.space, data, &fifo, None)
                };
                if let Some(i) = images.into_iter().last() {
                    shown_image = Some(i);
                }
            }
            let shown =
                read.filter(|&(i, ffw)| !ffw && i >= watch.start_frame && i <= watch.end_frame);
            if let (Some(d), Some(_)) = (&mut dump, shown) {
                let samples = session.sound.as_ref().map_or(&[][..], |s| s.samples());
                let black;
                let frame = match (&shown_image, size) {
                    (Some(i), _) => Some((&i.rgba[..], (i.width, i.height))),
                    (None, Some((w, h))) => {
                        black = vec![0u8; (w * h * 4) as usize];
                        Some((&black[..], (w, h)))
                    }
                    (None, None) => None,
                };
                dumped += 1;
                let samples = tick_samples(samples, dumped, d.samples);
                d.tick(frame, samples)?;
            }
            session.recycle(f);
            if session.ended {
                break;
            }
        }
        // Before the pipelines are saved, which can wait on their compiles.
        if let Some(d) = &mut dump {
            d.flush()?;
        }
        if let Some(r) = renderer {
            let raw = r.into_renderer();
            let prune_failed = gpu.is_none_or(|(g, _)| !g.lost.lost());
            pipelines::save_lists_with_prune(&raw, prune_failed);
            if args.fast {
                prev_renderer = Some(raw);
            }
        }
        player = *session.cli.take().expect("the player");
    }
}
