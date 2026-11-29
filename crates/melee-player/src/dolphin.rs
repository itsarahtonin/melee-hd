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

use melee_render::frame::Frames;

use crate::comm::{self, Loaded, Player};
use crate::dump::{self, Dump};
use crate::{Args, Session, console, cosmetic_frames, gpu_for, pipelines, prepare_match, present};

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

/// The comm file's next replay: looked for until one loads (said once while waiting), or none
/// once `patient` gives up.
pub fn first_replay(player: &mut Player, mut patient: impl FnMut() -> bool) -> Option<Loaded> {
    let mut said = false;
    loop {
        if let Some(l) = player.poll() {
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
    let path = loaded.watch.path.clone();
    match Session::start_with(args, Some((loaded.replay, path))) {
        Ok(mut s) => {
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
    let loaded = first_replay(&mut p, || true).expect("waited for");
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
        args.scale
    } else {
        config
            .scale
            .unwrap_or_else(|| crate::scale_for(args.scale, args.size, args.aspect))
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
    let comm_path = args.comm.clone().expect("a comm file");
    let mut player = Player::new(&comm_path, args.cout, out);
    let mut played = 0u32;
    loop {
        // Before the first replay, wait as long as it takes; after one, a replay's end with
        // nothing new (two looks: a queue moves on at the first) ends the run.
        let mut looks = 0;
        let loaded = first_replay(&mut player, || {
            looks += 1;
            played == 0 || looks < 2
        });
        let Some(loaded) = loaded else {
            return Ok(played);
        };
        let watch = loaded.watch.clone();
        eprintln!("playing the replay {} (hidden)", watch.path);
        let mut session = session_for(&args, loaded, player).map_err(|(e, _)| e)?;
        played += 1;
        let mut frames = Frames::new();
        frames.space.load_dol(&session.dol);
        frames.hsd.widescreen = args.aspect.widescreen();
        cosmetic_frames(&mut frames, &args);
        let mut renderer = gpu.map(|(g, scale)| {
            let mut r = pipelines::renderer(g, scale, args.msaa, args.aspect);
            r.xfb_readback = true;
            gpu_for(r, args.one_thread, args.fast)
        });
        if let Some(r) = &mut renderer {
            prepare_match(r, &frames, &session);
        }
        let rest = [melee_sim::input::pad::PadStatus::default(); 4];
        loop {
            let f = session.tick(rest);
            let shown = (session.cli_read.take())
                .filter(|&(i, ffw)| !ffw && i >= watch.start_frame && i <= watch.end_frame);
            if let (Some(d), Some(_)) = (&mut dump, shown) {
                let image = match &mut renderer {
                    Some(r) if !f.draws.is_empty() => {
                        let (game, data) = (session.game(), session.data());
                        let images = if r.is_fast() {
                            r.draw(&mut frames, game, data, &f.draws, None)
                        } else {
                            let fifo = frames.frame(game, data, &f.draws);
                            r.run(&frames.space, data, &fifo, None)
                        };
                        images.into_iter().last()
                    }
                    _ => None,
                };
                let samples = session.sound.as_ref().map_or(&[][..], |s| s.samples());
                let frame = image.as_ref().map(|i| (&i.rgba[..], (i.width, i.height)));
                d.tick(frame, samples)?;
            }
            session.recycle(f);
            if session.ended {
                break;
            }
        }
        if let Some(r) = renderer {
            pipelines::save(&r.into_renderer());
        }
        player = *session.cli.take().expect("the player");
    }
}
