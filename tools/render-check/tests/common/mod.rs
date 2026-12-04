//! What the frame checks share: running `melee-render-check compare` or `scaled` on a frame,
//! checking its result against what docs/player.md records, and leaving the result for the
//! dashboard.
//!
//! The references are ssbm-rs's FIFO logs and gxplay's frames of them,
//! `REFS/player/ref-GAME/fN.dff` and `fN/` (`REFS` defaults to ssbm-rs's `local/`,
//! `$SSBM_RS_LOCAL`), made as docs/player.md describes (Slippi's name plates off unless the
//! check says otherwise); the replays are the repository's benchmark matches and Slippi
//! replays in `$SLIPPI_REPLAYS` (the author's, not public). A frame whose first logged frame
//! samples a copy made before the log starts (a magnifier bubble's) takes a capture made with
//! ssbm-rs's renderer running, `ref-GAME/rendered/` ([`Capture::Rendered`]): without one, ssbm-rs's
//! copies never reach memory, and the log starts with the texture's old contents. Unlike the
//! tests that skip without
//! their data, these fail without it: they are a check to run on purpose.
//!
//! Each check writes what it measured to `RENDER_CHECK_RESULTS` (by default
//! `target/tmp/render-check-results`), which `melee-render-check dashboard DIR OUT_DIR`
//! makes a page of.

#![allow(dead_code)]

use std::path::PathBuf;
use std::process::Command;
use std::time::Instant;

use melee_local_data::{slippi_replays, ssbm_rs_local};

/// A replay a check plays.
#[derive(Clone, Copy)]
pub enum Replay {
    /// A benchmark match, `data/bench/NAME.slp`, played in the console's float mode.
    Bench(&'static str),
    /// A Slippi replay in `$SLIPPI_REPLAYS`, played in Slippi Dolphin's float mode; the
    /// variable named overrides the path.
    Slippi(&'static str, Option<&'static str>),
    /// A Slippi replay in ssbm-rs's `local/replays/hf/` (`$SSBM_RS_LOCAL`), played in Slippi
    /// Dolphin's float mode.
    Hf(&'static str),
    /// One of milestone 4's oracle matches, `$SSBM_RS_LOCAL/bench/oracle-m4/NAME.slp`, played
    /// in the console's float mode.
    Oracle(&'static str),
    /// A recorded console session from power-on, `$SSBM_RS_LOCAL/lockstep/idle-sessions/
    /// NAME.inputs`, `lockstep/rules-sessions/NAME.inputs` or `lockstep/menu-sessions/
    /// NAME.inputs`, or for `options-NAME` `lockstep/options-sessions/NAME.inputs`, for
    /// `select-NAME` `lockstep/select-sessions/NAME.inputs`, for `special-NAME`
    /// `lockstep/special-sessions/NAME.inputs`, for `trophy-NAME`
    /// `lockstep/trophy-sessions/NAME.inputs`, for `sound-NAME` `lockstep/sound-sessions/`,
    /// for `unlock-NAME` `lockstep/unlock-sessions/`, for `m6u-NAME` `lockstep/m6-unlocks/`,
    /// for `results-NAME`
    /// `lockstep/results-sessions/NAME.inputs`, for `tou-NAME`
    /// `lockstep/tournament-sessions/NAME.inputs` and for `celebiN`
    /// `lockstep/celebi-sessions/celebiN.inputs`, for `mk-NAME` `lockstep/m6-mk-route/` and for
    /// `ze-NAME` `lockstep/m6-brinstar-escape/` and for `mz-NAME` `lockstep/m6-underground-maze/`
    /// (ssbm-rs's `SSBMINP1`), played in the console's float mode.
    Session(&'static str),
    /// Another replay in ssbm-rs's `local/` (`$SSBM_RS_LOCAL/PATH`): one of another set's
    /// oracle matches, or a match recorded with the player, played in the console's float
    /// mode.
    Local(&'static str),
}

impl Replay {
    pub fn path(self) -> PathBuf {
        match self {
            Replay::Bench(name) => melee_local_data::bench_replay(name),
            Replay::Oracle(name) => ssbm_rs_local(&format!("bench/oracle-m4/{name}.slp")).into(),
            Replay::Hf(rel) => ssbm_rs_local(&format!("replays/hf/{rel}")).into(),
            Replay::Session(name) => {
                if let Some(o) = name.strip_prefix("debug-") {
                    return ssbm_rs_local(&format!("lockstep/debug-sessions/{o}.inputs")).into();
                }
                if let Some(o) = name.strip_prefix("data-") {
                    return ssbm_rs_local(&format!("lockstep/data-sessions/{o}.inputs")).into();
                }
                if let Some(o) = name.strip_prefix("options-") {
                    return ssbm_rs_local(&format!("lockstep/options-sessions/{o}.inputs")).into();
                }
                if let Some(o) = name.strip_prefix("select-") {
                    return ssbm_rs_local(&format!("lockstep/select-sessions/{o}.inputs")).into();
                }
                if let Some(o) = name.strip_prefix("results-") {
                    return ssbm_rs_local(&format!("lockstep/results-sessions/{o}.inputs")).into();
                }
                if let Some(o) = name.strip_prefix("m6db-") {
                    return ssbm_rs_local(&format!("lockstep/m6-debug/{o}.inputs")).into();
                }
                if let Some(o) = name.strip_prefix("m6p-") {
                    return ssbm_rs_local(&format!("lockstep/m6-1p-setups/{o}.inputs")).into();
                }
                if let Some(o) = name.strip_prefix("m6u-") {
                    return ssbm_rs_local(&format!("lockstep/m6-unlocks/{o}.inputs")).into();
                }
                if let Some(o) = name.strip_prefix("m6ie-") {
                    return ssbm_rs_local(&format!("lockstep/m6-itemsw-exit/{o}.inputs")).into();
                }
                if let Some(o) = name.strip_prefix("m6e3-") {
                    return ssbm_rs_local(&format!("lockstep/m6-endings-3/{o}.inputs")).into();
                }
                if let Some(o) = name.strip_prefix("m6e2-") {
                    return ssbm_rs_local(&format!("lockstep/m6-endings-2/{o}.inputs")).into();
                }
                if let Some(o) = name.strip_prefix("rec-") {
                    return ssbm_rs_local(&format!("lockstep/recordings/{o}.inputs")).into();
                }
                if let Some(o) = name.strip_prefix("m6r2-") {
                    return ssbm_rs_local(&format!("lockstep/m6-reach-2/{o}.inputs")).into();
                }
                if let Some(o) = name.strip_prefix("m6ad4-") {
                    return ssbm_rs_local(&format!("lockstep/m6-adv-likelike/{o}.inputs")).into();
                }
                if let Some(o) = name.strip_prefix("m6ac-") {
                    return ssbm_rs_local(&format!("lockstep/m6-adv-close/{o}.inputs")).into();
                }
                if let Some(o) = name.strip_prefix("m6pb-") {
                    return ssbm_rs_local(&format!("lockstep/m6-adv-polarbear/{o}.inputs")).into();
                }
                if let Some(o) = name.strip_prefix("m6ad3-") {
                    return ssbm_rs_local(&format!("lockstep/m6-adventure-dbg-3/{o}.inputs"))
                        .into();
                }
                if let Some(o) = name.strip_prefix("m6ad2-") {
                    return ssbm_rs_local(&format!("lockstep/m6-adventure-dbg-2/{o}.inputs"))
                        .into();
                }
                if let Some(o) = name.strip_prefix("m6ad-") {
                    return ssbm_rs_local(&format!("lockstep/m6-adventure-dbg/{o}.inputs")).into();
                }
                if let Some(o) = name.strip_prefix("m6cd-") {
                    return ssbm_rs_local(&format!("lockstep/m6-classic-dbg/{o}.inputs")).into();
                }
                if let Some(o) = name.strip_prefix("m6a3-") {
                    return ssbm_rs_local(&format!("lockstep/m6-allstar-3/{o}.inputs")).into();
                }
                if let Some(o) = name.strip_prefix("m6a-") {
                    return ssbm_rs_local(&format!("lockstep/m6-allstar/{o}.inputs")).into();
                }
                if let Some(o) = name.strip_prefix("m6i-") {
                    return ssbm_rs_local(&format!("lockstep/m6-intros/{o}.inputs")).into();
                }
                if let Some(o) = name.strip_prefix("m6e-") {
                    return ssbm_rs_local(&format!("lockstep/m6-endings/{o}.inputs")).into();
                }
                if let Some(o) = name.strip_prefix("m6-") {
                    return ssbm_rs_local(&format!("lockstep/m6-select/{o}.inputs")).into();
                }
                if let Some(o) = name.strip_prefix("special-") {
                    return ssbm_rs_local(&format!("lockstep/special-sessions/{o}.inputs")).into();
                }
                if let Some(o) = name.strip_prefix("trophy-") {
                    return ssbm_rs_local(&format!("lockstep/trophy-sessions/{o}.inputs")).into();
                }
                if let Some(o) = name.strip_prefix("sound-") {
                    return ssbm_rs_local(&format!("lockstep/sound-sessions/{o}.inputs")).into();
                }
                if let Some(o) = name.strip_prefix("unlock-") {
                    return ssbm_rs_local(&format!("lockstep/unlock-sessions/{o}.inputs")).into();
                }
                if name.starts_with("tie") {
                    return ssbm_rs_local(&format!("lockstep/tie-sessions/{name}.inputs")).into();
                }
                if let Some(o) = name.strip_prefix("tou-") {
                    return ssbm_rs_local(&format!("lockstep/tournament-sessions/{o}.inputs"))
                        .into();
                }
                if let Some(o) = name.strip_prefix("o6-") {
                    return ssbm_rs_local(&format!("lockstep/m6-oracle/{o}.inputs")).into();
                }
                if name.starts_with("tt-") {
                    return ssbm_rs_local(&format!("lockstep/m6-target-test/{name}.inputs")).into();
                }
                if let Some(o) = name.strip_prefix("e3-") {
                    return ssbm_rs_local(&format!("lockstep/m6-event-3/{o}.inputs")).into();
                }
                if name.starts_with("ev") {
                    return ssbm_rs_local(&format!("lockstep/m6-event/{name}.inputs")).into();
                }
                if name.starts_with("race-") {
                    return ssbm_rs_local(&format!("lockstep/m6-race/{name}.inputs")).into();
                }

                if let Some(o) = name.strip_prefix("gb-") {
                    return ssbm_rs_local(&format!("lockstep/m6-giga-bowser/{o}.inputs")).into();
                }

                if name.starts_with("mm-") {
                    return ssbm_rs_local(&format!("lockstep/m6-multiman/{name}.inputs")).into();
                }

                // Master Hand by the name entry glitch; the boss's own sessions (`mh-1p` and the
                // rest) are `m6-master-hand`'s, below.
                if name == "mh-attacks" || name.starts_with("mh-15min") {
                    return ssbm_rs_local(&format!("lockstep/m6-multiman/{name}.inputs")).into();
                }

                if name.starts_with("hr-") {
                    return ssbm_rs_local(&format!("lockstep/m6-homerun/{name}.inputs")).into();
                }

                if name.starts_with("tr-") {
                    return ssbm_rs_local(&format!("lockstep/m6-training/{name}.inputs")).into();
                }
                if name.starts_with("un-") {
                    return ssbm_rs_local(&format!("lockstep/m6-fighter-unload/{name}.inputs"))
                        .into();
                }
                if name.starts_with("mk-") {
                    return ssbm_rs_local(&format!("lockstep/m6-mk-route/{name}.inputs")).into();
                }
                if let Some(o) = name.strip_prefix("m6c-") {
                    return ssbm_rs_local(&format!("lockstep/m6-cutscenes-2/{o}.inputs")).into();
                }
                if name.starts_with("fz-") {
                    return ssbm_rs_local(&format!("lockstep/m6-fzero-race/{name}.inputs")).into();
                }

                if name.starts_with("im-") {
                    return ssbm_rs_local(&format!("lockstep/m6-icicle-climb/{name}.inputs"))
                        .into();
                }
                if name.starts_with("ze-") {
                    return ssbm_rs_local(&format!("lockstep/m6-brinstar-escape/{name}.inputs"))
                        .into();
                }
                if name.starts_with("mz-") {
                    return ssbm_rs_local(&format!("lockstep/m6-underground-maze/{name}.inputs"))
                        .into();
                }

                if name.starts_with("ch-") {
                    return ssbm_rs_local(&format!("lockstep/m6-crazy-hand/{name}.inputs")).into();
                }
                if name.starts_with("mh-") {
                    return ssbm_rs_local(&format!("lockstep/m6-master-hand/{name}.inputs")).into();
                }
                if name.starts_with("celebi") {
                    return ssbm_rs_local(&format!("lockstep/celebi-sessions/{name}.inputs"))
                        .into();
                }
                // Event Match's fifth and eighth rounds (task 21).
                if let Some(o) = name.strip_prefix("e5-") {
                    return ssbm_rs_local(&format!("lockstep/m6-event-5/{o}.inputs")).into();
                }
                if let Some(o) = name.strip_prefix("e8-") {
                    return ssbm_rs_local(&format!("lockstep/m6-event-8/{o}.inputs")).into();
                }
                let idle = ssbm_rs_local(&format!("lockstep/idle-sessions/{name}.inputs"));
                let rules = ssbm_rs_local(&format!("lockstep/rules-sessions/{name}.inputs"));
                if std::path::Path::new(&idle).exists() {
                    idle.into()
                } else if std::path::Path::new(&rules).exists() {
                    rules.into()
                } else {
                    ssbm_rs_local(&format!("lockstep/menu-sessions/{name}.inputs")).into()
                }
            }
            Replay::Local(path) => ssbm_rs_local(path).into(),
            Replay::Slippi(rel, var) => var
                .and_then(std::env::var_os)
                .map_or_else(|| slippi_replays(rel).into(), PathBuf::from),
        }
    }

    pub fn slippi(self) -> bool {
        matches!(self, Replay::Slippi(..) | Replay::Hf(_))
    }

    /// How many frames ssbm-rs's log frame N comes after the native frame it draws: a
    /// replay's match starts its frames 3 before ssbm-rs's log does; a session's native frames
    /// count from its first render, the log's from power-on's first copy.
    pub fn log_offset(self) -> u32 {
        match self {
            Replay::Session(_) => SESSION_LOG_OFFSET,
            _ => 3,
        }
    }
}

/// A match the checks take frames of.
#[derive(Clone, Copy)]
pub struct Game {
    /// The stage, as the dashboard groups checks.
    pub stage: &'static str,
    /// The references' folder, `ref-NAME`.
    pub name: &'static str,
    /// The players, for the dashboard.
    pub players: &'static str,
    pub replay: Replay,
}

/// The standard set (the pre-push frames+audio step) or the opt-in sweep.
#[derive(Clone, Copy, PartialEq)]
pub enum Group {
    Standard,
    Sweep,
}

impl Group {
    fn name(self) -> &'static str {
        match self {
            Group::Standard => "standard",
            Group::Sweep => "sweep",
        }
    }
}

/// What a frame's two images against ssbm-rs's must be.
pub enum Expect {
    /// Identical to ssbm-rs's: every draw and copy the same, PSNR infinite, nothing noted as
    /// not drawn exactly.
    Identical,
    /// Identical images and nothing noted as not drawn exactly, but `same` events of each
    /// frame comparing the same, as recorded: a difference only the comparison sees (docs/
    /// player.md's open issues).
    SameImages { same: [usize; 2], why: &'static str },
    /// A known difference, docs/player.md's open issues: the images' lines exactly as
    /// recorded, and what melee-render notes it didn't draw exactly.
    Known {
        images: [&'static str; 2],
        notes: &'static [&'static str],
        why: &'static str,
    },
}

fn refs() -> PathBuf {
    std::env::var_os("REFS").map_or_else(|| ssbm_rs_local("").into(), PathBuf::from)
}

fn results_dir() -> PathBuf {
    std::env::var_os("RENDER_CHECK_RESULTS").map_or_else(
        || PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("render-check-results"),
        PathBuf::from,
    )
}

fn disc() -> String {
    std::env::var("SSBM_DISC").expect("SSBM_DISC names the disc")
}

/// The check's command, with only the variables the check means set.
fn command(game: &Game, id: &str) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_melee-render-check"));
    if game.replay.slippi() {
        cmd.env("CHECK_FP", "slippi");
    } else {
        cmd.env_remove("CHECK_FP");
    }
    for v in [
        "CHECK_DRAW_LIMIT",
        "CHECK_THREADED",
        "CHECK_EVENT",
        "CHECK_ALL_BP",
    ] {
        cmd.env_remove(v);
    }
    cmd.env("CHECK_RESULTS", results_dir()).env("CHECK_ID", id);
    cmd
}

/// The check's result, for the dashboard: its status file beside what the command recorded.
#[allow(clippy::too_many_arguments)]
fn status(
    id: &str,
    game: &Game,
    frame: u32,
    group: Group,
    kind: &str,
    expect: &str,
    why: &str,
    failure: Option<&str>,
    seconds: f64,
) {
    let (result, detail) = match failure {
        None if why.is_empty() => ("pass", String::new()),
        None => ("known", String::new()),
        Some(f) => ("fail", f.lines().next().unwrap_or("").to_owned()),
    };
    let text = format!(
        "stage\t{}\nmatch\t{}\nframe\t{frame}\ngroup\t{}\nkind\t{kind}\nexpect\t{expect}\nwhy\t{why}\nresult\t{result}\ndetail\t{detail}\nseconds\t{seconds:.1}\n",
        game.stage,
        game.players,
        group.name()
    );
    let dir = results_dir();
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join(format!("{id}.status")), text);
}

/// How a reference log was captured.
#[derive(Clone, Copy, PartialEq)]
pub enum Capture {
    /// ssbm-rs run without its renderer (`ref-GAME/`): its EFB copies leave memory as it
    /// was, so a copy made before the log starts isn't in the log's memory.
    Headless,
    /// As [`Capture::Headless`], every BP register compared but those holding addresses or
    /// triggers (`CHECK_ALL_BP`): with the texture cache's layout, where each texture loads
    /// (`TX_SETIMAGE1` and `TX_SETIMAGE2`, which the default region callback
    /// `__GXDefaultTexRegionCallback` picks in turn). Only for a session from power-on, whose
    /// texture loads since `GXInit` are the original's: a replay's native side starts at its
    /// match, so its round robin is at another turn.
    HeadlessAllBp,
    /// ssbm-rs run with its renderer (`GX_RENDER=-`, `ref-GAME/rendered/`), whose copies
    /// write memory as the console's GPU does.
    Rendered,
    /// As [`Capture::Rendered`], its log started at log frame `first`, before every copy the
    /// frame samples was made (`ref-GAME/rendered/fN-since-FIRST.dff`, and gxplay's last two
    /// frames of it in `fN-since-FIRST/`), and only its last two frames compared. ssbm-rs's
    /// renderer keeps its RGB5A3 and I4 copies on the GPU, never in memory, so a two-frame log
    /// shows what memory held before them where a frame samples one made before the log (the
    /// trophy fall's copies of the frame, each holding the tinted copy before it); drawn from
    /// before the first, gxplay's frames are ssbm-rs's renderer's own, and the native side
    /// draws the same frames before it compares.
    RenderedSince(u32),
}

/// Runs `compare` on the log of the game's frame `frame` (log frame N is native frame N - 3)
/// and checks the result.
pub fn compare(game: &Game, frame: u32, group: Group, expect: Expect) {
    compare_in(game, frame, group, expect, Capture::Headless);
}

/// [`compare`] against a log captured as `capture` says.
pub fn compare_in(game: &Game, frame: u32, group: Group, expect: Expect, capture: Capture) {
    let mut dir = refs().join("player").join(format!("ref-{}", game.name));
    let headless = matches!(capture, Capture::Headless | Capture::HeadlessAllBp);
    if !headless {
        dir = dir.join("rendered");
    }
    // The log's id, the frame it starts at and the log frames before the two compared.
    let (log_id, start, skip) = match capture {
        Capture::RenderedSince(first) => (format!("f{frame}-since-{first}"), first, frame - first),
        _ => (format!("f{frame}"), frame, 0),
    };
    let log = dir.join(format!("{log_id}.dff"));
    let images = dir.join(&log_id);
    let replay = game.replay.path();
    for p in [&replay, &log, &images] {
        assert!(
            p.exists(),
            "{} is missing (set SSBM_RS_LOCAL or REFS, and SLIPPI_REPLAYS)",
            p.display()
        );
    }
    let id = if capture == Capture::HeadlessAllBp {
        format!("{}-f{frame:05}-all-bp", game.name)
    } else {
        format!("{}-f{frame:05}", game.name)
    };
    let native = start - game.replay.log_offset();
    let started = Instant::now();
    // The log's first frame is native frame N - 3 for a replay (asserted below), so a search of
    // two frames either way finds it. A session's frames can't be told apart by where their
    // draws sit (the movie's one sprite), so it takes the frame as it stands.
    let search = if matches!(game.replay, Replay::Session(_)) {
        "0"
    } else {
        "2"
    };
    let mut cmd = command(game, &id);
    if capture == Capture::HeadlessAllBp {
        cmd.env("CHECK_ALL_BP", "1");
    }
    let out = cmd
        .env("CHECK_SEARCH", search)
        // The rendered capture's copies wrote memory, so the native side's are written there too.
        .env("CHECK_COPIES", if headless { "" } else { "memory" })
        .env("CHECK_FROM", skip.to_string())
        .arg("compare")
        .arg(disc())
        .arg(&replay)
        .arg(&log)
        .arg(&images)
        .arg(native.to_string())
        .output()
        .expect("melee-render-check runs");
    let seconds = started.elapsed().as_secs_f64();
    let text = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = text.lines().collect();
    let aligned = format!("the log's first frame is native frame {native} (");
    let notes: Vec<&str> = lines
        .iter()
        .filter(|l| l.trim_start().starts_with("not drawn exactly"))
        .map(|l| l.trim())
        .collect();
    let found: Vec<&str> = lines
        .iter()
        .filter(|l| l.starts_with("  image:") || l.starts_with("  no "))
        .map(|l| l.trim())
        .collect();
    // Each frame's events against the log's, and how many compared the same: identical
    // draws pair every event and find no difference in any.
    let counts: Vec<(usize, usize)> = lines
        .iter()
        .filter_map(|l| {
            let (ours, rest) = l.trim().split_once(" events, the log's ")?;
            Some((ours.parse().ok()?, rest.parse().ok()?))
        })
        .collect();
    let same: Vec<usize> = lines
        .iter()
        .filter_map(|l| l.trim().strip_suffix(" events the same")?.parse().ok())
        .collect();
    let draws_identical = counts.len() == 2
        && same.len() == 2
        && counts
            .iter()
            .zip(&same)
            .all(|(&(ours, theirs), &same)| ours == theirs && same == ours);
    let name = format!("{} f{frame}", game.name);
    let failure = if !lines.iter().any(|l| l.starts_with(&aligned)) {
        Some(format!(
            "{name}: the log doesn't start at native frame {native}\n{text}{}",
            String::from_utf8_lossy(&out.stderr)
        ))
    } else {
        match &expect {
            Expect::Identical if !notes.is_empty() => Some(format!(
                "{name}: melee-render left things undrawn: {notes:#?}\n{text}"
            )),
            Expect::Identical if !draws_identical => Some(format!(
                "{name}: draws differ from the log's (events {counts:?}, the same {same:?})
{text}"
            )),
            Expect::Identical
                if !(found.len() == 2
                    && found.iter().all(|l| {
                        l.starts_with("image: PSNR inf dB,") && l.ends_with("within tolerance")
                    })
                    && out.status.success()) =>
            {
                Some(format!("{name}: not identical: {found:#?}\n{text}"))
            }
            Expect::SameImages { same: want, .. }
                if !(notes.is_empty()
                    && found.len() == 2
                    && found.iter().all(|l| {
                        l.starts_with("image: PSNR inf dB,") && l.ends_with("within tolerance")
                    })
                    && same == want
                    && out.status.success()) =>
            {
                Some(format!(
                    "{name}: not as recorded: images {found:#?}, notes {notes:#?}, events the same {same:?} (recorded {want:?})\n{text}"
                ))
            }
            Expect::Known {
                images,
                notes: want,
                ..
            } if found != images || notes != *want || out.status.code() == Some(101) => {
                Some(format!(
                    "{name}: not as recorded: images {found:#?} (recorded {images:#?}), notes {notes:#?} (recorded {want:#?})\n{text}"
                ))
            }
            _ => None,
        }
    };
    let (expect_text, why) = match &expect {
        Expect::Identical => ("identical to ssbm-rs's frames", ""),
        Expect::SameImages { why, .. } => ("identical images, known draw difference", *why),
        Expect::Known { why, .. } => ("known difference, as recorded", *why),
    };
    status(
        &id,
        game,
        frame,
        group,
        "compare",
        expect_text,
        why,
        failure.as_deref(),
        seconds,
    );
    if let Some(f) = failure {
        panic!("{f}");
    }
}

/// Runs `scaled` on the game's native frame `frame - 3` (the frame `compare` checks as log
/// frame `frame`): drawn at 2x and 3x and box-downsampled, and widened to 16:9, against
/// melee-render's own frame at 1x, within the scaled tolerance.
pub fn scaled(game: &Game, frame: u32, group: Group) {
    scaled_as(game, frame, group, None);
}

/// [`scaled`] on a frame with a known difference between the scales: its four lines exactly as
/// recorded, within the tolerance or not.
pub fn scaled_known(
    game: &Game,
    frame: u32,
    group: Group,
    lines: [&'static str; 4],
    why: &'static str,
) {
    scaled_as(game, frame, group, Some((lines, why)));
}

fn scaled_as(
    game: &Game,
    frame: u32,
    group: Group,
    known: Option<([&'static str; 4], &'static str)>,
) {
    let replay = game.replay.path();
    assert!(
        replay.exists(),
        "{} is missing (set SLIPPI_REPLAYS)",
        replay.display()
    );
    let id = format!("{}-f{frame:05}-scaled", game.name);
    let started = Instant::now();
    let out = command(game, &id)
        .arg("scaled")
        .arg(disc())
        .arg(&replay)
        .arg((frame - game.replay.log_offset()).to_string())
        .output()
        .expect("melee-render-check runs");
    let seconds = started.elapsed().as_secs_f64();
    let text = String::from_utf8_lossy(&out.stdout);
    let measured: Vec<&str> = text
        .lines()
        .filter(|l| l.starts_with("  scaled "))
        .map(str::trim)
        .collect();
    let bad = match known {
        None => !out.status.success() || measured.len() != 4,
        Some((lines, _)) => measured != lines,
    };
    let failure = bad.then(|| {
        format!(
            "{} f{frame}: scaled frames not as expected: {measured:#?}\n{text}{}",
            game.name,
            String::from_utf8_lossy(&out.stderr)
        )
    });
    let (expect, why) = match known {
        None => (
            "2x, 3x and 16:9 against 1x, within the scaled tolerance",
            "",
        ),
        Some((_, why)) => ("known difference between the scales, as recorded", why),
    };
    status(
        &id,
        game,
        frame,
        group,
        "scaled",
        expect,
        why,
        failure.as_deref(),
        seconds,
    );
    if let Some(f) = failure {
        panic!("{f}");
    }
}

/// Runs `reflection` on the game's native frame `frame - 3` widened to 16:9: every vertex of
/// Fountain of Dreams' water on screen, the added sides' too, takes coordinates inside the
/// reflection's image (docs/player.md, **Copies in widescreen**).
pub fn reflection(game: &Game, frame: u32, group: Group) {
    let replay = game.replay.path();
    assert!(
        replay.exists(),
        "{} is missing (set SLIPPI_REPLAYS)",
        replay.display()
    );
    let id = format!("{}-f{frame:05}-reflection", game.name);
    let started = Instant::now();
    let out = command(game, &id)
        .arg("reflection")
        .arg(disc())
        .arg(&replay)
        .arg((frame - game.replay.log_offset()).to_string())
        .output()
        .expect("melee-render-check runs");
    let seconds = started.elapsed().as_secs_f64();
    let text = String::from_utf8_lossy(&out.stdout);
    let failure = (!out.status.success()).then(|| {
        format!(
            "{} f{frame}: the reflection leaves its image in widescreen\n{text}{}",
            game.name,
            String::from_utf8_lossy(&out.stderr)
        )
    });
    status(
        &id,
        game,
        frame,
        group,
        "reflection",
        "16:9: the water's coordinates inside the reflection's image",
        "",
        failure.as_deref(),
        seconds,
    );
    if let Some(f) = failure {
        panic!("{f}");
    }
}

/// How far a session's log frames run ahead of its native frames ([`Replay::log_offset`]):
/// ssbm-rs's log frame 300 of `idle-movie` is its native frame 299 (the movie's frames,
/// each shown two ticks, match there and at 300 against 301 only).
const SESSION_LOG_OFFSET: u32 = 1;

/// The opening movie played whole, nothing pressed (`idle-movie`): the movie's frames, the
/// title's mark and logo flash over it.
pub const IDLE_MOVIE: Game = Game {
    stage: "Opening movie",
    name: "idle-movie",
    players: "the opening movie (session idle-movie)",
    replay: Replay::Session("idle-movie"),
};

/// The title screen left idle to its attract match (`idle-title`).
pub const IDLE_TITLE: Game = Game {
    stage: "Title",
    name: "idle-title",
    players: "the title screen (session idle-title)",
    replay: Replay::Session("idle-title"),
};

/// The main menu's lists toured from the title (`menu-tour`): the main list's cursor, the C
/// stick turning the camera, the records' and Special Melee's lists.
pub const MENU_TOUR: Game = Game {
    stage: "Main menu",
    name: "menu-tour",
    players: "the main menu (session menu-tour)",
    replay: Replay::Session("menu-tour"),
};

/// The Data menu's movies (`gallery`): the Special Movie and How to Play played in the menu.
pub const GALLERY: Game = Game {
    stage: "Main menu",
    name: "gallery",
    players: "the Data menu's movies (session gallery)",
    replay: Replay::Session("gallery"),
};

/// The VS rules changed (`rules`): the mode, the stock count, the extra rules hovered.
pub const RULES: Game = Game {
    stage: "Main menu",
    name: "rules",
    players: "the VS rules (session rules)",
    replay: Replay::Session("rules"),
};

/// The item switch (`rules-items`): items toggled, the frequency hovered.
pub const RULES_ITEMS: Game = Game {
    stage: "Main menu",
    name: "rules-items",
    players: "the item switch (session rules-items)",
    replay: Replay::Session("rules-items"),
};

/// The extra rules and the random stage switch (`rules-plus`).
pub const RULES_PLUS: Game = Game {
    stage: "Main menu",
    name: "rules-plus",
    players: "the extra rules and the stage switch (session rules-plus)",
    replay: Replay::Session("rules-plus"),
};

/// Name entry (`names`): the keyboard, a random name, the erase prompt.
pub const NAMES: Game = Game {
    stage: "Main menu",
    name: "names",
    players: "name entry (session names)",
    replay: Replay::Session("names"),
};

/// Name entry's kana (`names-kana`): a glyph's pop-up, the katakana keys.
pub const NAMES_KANA: Game = Game {
    stage: "Main menu",
    name: "names-kana",
    players: "name entry's kana (session names-kana)",
    replay: Replay::Session("names-kana"),
};

/// The Options menus toured (`options-sessions/tour`): the rumble screen's ports and names,
/// the sound screen's balance, the screen options with the deflicker filter off, the language
/// screen and erasing data.
/// The Data menu's sessions (`data-sessions/NAME`): the special messages, the bonuses, the
/// other records, the VS records' three pages, and two special messages announced.
pub const DATA_INFO: Game = Game {
    stage: "Main menu",
    name: "data-info",
    players: "the special messages (session data-sessions/info)",
    replay: Replay::Session("data-info"),
};
pub const DATA_BONUS: Game = Game {
    stage: "Main menu",
    name: "data-bonus",
    players: "the bonuses (session data-sessions/bonus)",
    replay: Replay::Session("data-bonus"),
};
pub const DATA_COUNT: Game = Game {
    stage: "Main menu",
    name: "data-count",
    players: "the other records (session data-sessions/count)",
    replay: Replay::Session("data-count"),
};
pub const DATA_DIAGRAM: Game = Game {
    stage: "Main menu",
    name: "data-diagram",
    players: "the VS records (session data-sessions/diagram)",
    replay: Replay::Session("data-diagram"),
};
pub const DATA_PRIZE: Game = Game {
    stage: "Special messages",
    name: "data-prize",
    players: "two special messages announced (session data-sessions/prize)",
    replay: Replay::Session("data-prize"),
};
/// The album on a card of seven snapshots (`data-sessions/album-browse`): the slots, its pages
/// of thumbnails, the snapshot's menu and its view.
pub const DATA_ALBUM: Game = Game {
    stage: "Main menu",
    name: "data-album-browse",
    players: "the album's pages and a snapshot's view (session data-sessions/album-browse)",
    replay: Replay::Session("data-album-browse"),
};
/// The album's delete (`data-sessions/album-delete`): its question.
pub const DATA_ALBUM_DELETE: Game = Game {
    stage: "Main menu",
    name: "data-album-delete",
    players: "the album's delete question (session data-sessions/album-delete)",
    replay: Replay::Session("data-album-delete"),
};

pub const OPTIONS_TOUR: Game = Game {
    stage: "Main menu",
    name: "options-tour",
    players: "the Options menus (session options-sessions/tour)",
    replay: Replay::Session("options-tour"),
};

/// The debug menu (`debug-sessions/menu-enter`, at debug level 3): its first page.
pub const DEBUG_MENU_ENTER: Game = Game {
    stage: "Debug menu",
    name: "debug-menu-enter",
    players: "the debug menu's first page (session debug-sessions/menu-enter)",
    replay: Replay::Session("debug-menu-enter"),
};

/// The debug menu's submenus (`debug-sessions/menu-sub`): Global Data Edit over the first
/// page.
pub const DEBUG_MENU_SUB: Game = Game {
    stage: "Debug menu",
    name: "debug-menu-sub",
    players: "the debug menu's Global Data Edit (session debug-sessions/menu-sub)",
    replay: Replay::Session("debug-menu-sub"),
};

/// The sound test's debug mode (`debug-sessions/sound-debug`): its menu.
pub const DEBUG_SOUND: Game = Game {
    stage: "Debug menu",
    name: "debug-sound-debug",
    players: "the sound test's debug mode (session debug-sessions/sound-debug)",
    replay: Replay::Session("debug-sound-debug"),
};

/// The debug VS match's develop tools (`debug-sessions/vs-tools`): Link and Mario on Final
/// Destination with the computer players', the animations', the bonuses' and the sound's
/// readouts.
pub const DEBUG_VS_TOOLS: Game = Game {
    stage: "Final Destination",
    name: "debug-vs-tools",
    players: "Link vs Mario, the debug VS match's readouts (session debug-sessions/vs-tools)",
    replay: Replay::Session("debug-vs-tools"),
};

/// The develop tools' collision bubbles (`debug-sessions/vs-bubbles`): Link and Mario on Final
/// Destination, their hurt capsules and hits, a shield's bubble, alone and over the models.
pub const DEBUG_VS_BUBBLES: Game = Game {
    stage: "Final Destination",
    name: "debug-vs-bubbles",
    players: "Link vs Mario, the debug VS match's collision bubbles (session debug-sessions/vs-bubbles)",
    replay: Replay::Session("debug-vs-bubbles"),
};

/// The develop tools' fighter displays (`debug-sessions/vs-displays`): Fox, Ness and a
/// computer's Link on Final Destination, their bubbles alone and each display R and D-pad left
/// steps to.
pub const DEBUG_VS_DISPLAYS: Game = Game {
    stage: "Final Destination",
    name: "debug-vs-displays",
    players: "Fox vs Ness vs a computer's Link, the debug VS match's fighter displays (session debug-sessions/vs-displays)",
    replay: Replay::Session("debug-vs-displays"),
};

/// Mushroom Kingdom's adventure route (`m6-mk-route/mk-enemies`, debug VS at debug level 3,
/// Fox alone): the debug item menu's Koopas, Paratroopa and shells at the route's start.
pub const MK_ENEMIES: Game = Game {
    stage: "Mushroom Kingdom (adventure route)",
    name: "mk-enemies",
    players: "Fox alone, the debug item menu's Koopas and shells (session m6-mk-route/mk-enemies)",
    replay: Replay::Session("mk-enemies"),
};

/// The route walked (`m6-mk-route/mk-route`): brick blocks broken, a Paratroopa knocked out of
/// its Koopa.
pub const MK_ROUTE: Game = Game {
    stage: "Mushroom Kingdom (adventure route)",
    name: "mk-route",
    players: "Fox alone along the route (session m6-mk-route/mk-route)",
    replay: Replay::Session("mk-route"),
};

/// A fall into the route's water (`m6-mk-route/mk-fall2`): the splash.
pub const MK_FALL: Game = Game {
    stage: "Mushroom Kingdom (adventure route)",
    name: "mk-fall2",
    players: "Fox alone, into a pit's water (session m6-mk-route/mk-fall2)",
    replay: Replay::Session("mk-fall2"),
};

/// The F-Zero race (`m6-fzero-race/fz-run`, debug VS at debug level 3): Link running along the
/// track, the hazard sign, the cars driving past and hitting him.
pub const FZ_RUN: Game = Game {
    stage: "F-Zero race",
    name: "fz-run",
    players: "Link running along the track, Mario left at the start (session m6-fzero-race/fz-run)",
    replay: Replay::Session("fz-run"),
};

/// The F-Zero cutscene (`m6-fzero-race/fz-cutscene`, the debug cutscene mode at debug level 3):
/// the race's cars on the cutscene's racers.
pub const FZ_CUTSCENE: Game = Game {
    stage: "F-Zero race",
    name: "fz-cutscene",
    players: "the F-Zero cutscene's racers (session m6-fzero-race/fz-cutscene)",
    replay: Replay::Session("fz-cutscene"),
};

/// The debug cutscene mode whole (`m6-cutscenes-2/cutscenes`, debug level 3): every cutscene
/// in turn.
pub const M6C_CUTSCENES: Game = Game {
    stage: "the cutscenes",
    name: "m6c-cutscenes",
    players: "the debug cutscene mode's eleven cutscenes (session m6-cutscenes-2/cutscenes)",
    replay: Replay::Session("m6c-cutscenes"),
};

/// The 26 target stages at debug level 3 (`m6-oracle/targets`): Mario's and the Ice Climbers'.
pub const TT_TARGETS: Game = Game {
    stage: "the target stages",
    name: "o6-targets",
    players: "Link and Mario on each target stage in turn (session m6-oracle/targets)",
    replay: Replay::Session("o6-targets"),
};

/// Target Test cleared from the main menu (`m6-target-test/tt-clear`): Samus's stage.
pub const TT_CLEAR: Game = Game {
    stage: "Samus's target stage",
    name: "tt-clear",
    players: "Samus alone, breaking every target (session m6-target-test/tt-clear)",
    replay: Replay::Session("tt-clear"),
};

/// The Event list on its second page (`m6-event/ev12`, task 21), the cursor coming down to
/// Event 12.
pub const EV12: Game = Game {
    stage: "the Event list",
    name: "ev12",
    players: "the Event list, the cursor to Event 12 (session m6-event/ev12)",
    replay: Replay::Session("ev12"),
};

/// Event 43 (`m6-event/ev43`): the list's last page, then Fox against Captain Falcon and
/// Falco on Big Blue.
pub const EV43: Game = Game {
    stage: "Big Blue",
    name: "ev43",
    players: "Event 43: Fox vs Captain Falcon and Falco (session m6-event/ev43)",
    replay: Replay::Session("ev43"),
};

/// Event 47, Trophy Tussle 3 (`m6-event/ev47`): Fox against three on the third trophy stage.
pub const EV47: Game = Game {
    stage: "the third trophy stage",
    name: "ev47",
    players: "Event 47: Fox and three computer players (session m6-event/ev47)",
    replay: Replay::Session("ev47"),
};

/// Event 14, Trophy Tussle 1 (`m6-event-3/ev14`, task 21's third round): Fox against three
/// on the first trophy stage.
pub const EV14: Game = Game {
    stage: "the first trophy stage",
    name: "e3-ev14",
    players: "Event 14: Fox and three computer players (session m6-event-3/ev14)",
    replay: Replay::Session("e3-ev14"),
};

/// Event 22's crowd (`m6-event-3/ev22`): Fox against the joining Marios, their counter in
/// the 1P HUD.
pub const EV22: Game = Game {
    stage: "Event 22's stage",
    name: "e3-ev22",
    players: "Event 22: Fox against the joining Marios (session m6-event-3/ev22)",
    replay: Replay::Session("e3-ev22"),
};

/// Event 26, Trophy Tussle 2 (`m6-event-3/ev26`): Fox against three on the second trophy
/// stage.
pub const EV26: Game = Game {
    stage: "the second trophy stage",
    name: "e3-ev26",
    players: "Event 26: Fox and three computer players (session m6-event-3/ev26)",
    replay: Replay::Session("e3-ev26"),
};

/// Event 50 won (Sarah's recording `ev50`, task 21's sixth round): Fox against both hands on
/// Final Destination, Crazy Hand beaten last.
pub const REC_EV50: Game = Game {
    stage: "Final Destination",
    name: "rec-ev50",
    players: "Event 50: Fox beating Master Hand and Crazy Hand (recording ev50)",
    replay: Replay::Session("rec-ev50"),
};

/// Target Test from the main menu (`m6-target-test/tt-dk-quit`): Donkey Kong's stage.
pub const TT_DK_QUIT: Game = Game {
    stage: "Donkey Kong's target stage",
    name: "tt-dk-quit",
    players: "Donkey Kong alone, jabbing at the targets by the start (session m6-target-test/tt-dk-quit)",
    replay: Replay::Session("tt-dk-quit"),
};

/// 10-Man Melee won from the main menu (`m6-multiman/mm-10-win`): the list, the select, the
/// Multi-Man stage with the Wire Frames and the counter, the clear.
pub const MM_10_WIN: Game = Game {
    stage: "the Multi-Man stage",
    name: "mm-10-win",
    players: "Fox against 10-Man Melee's Wire Frames (session m6-multiman/mm-10-win)",
    replay: Replay::Session("mm-10-win"),
};

/// 15-Minute Melee from the main menu (`m6-multiman/mm-15min`): the timer counting down and
/// the counter's KOs.
pub const MM_15MIN: Game = Game {
    stage: "the Multi-Man stage",
    name: "mm-15min",
    players: "Fox against 15-Minute Melee's Wire Frames (session m6-multiman/mm-15min)",
    replay: Replay::Session("mm-15min"),
};

/// Master Hand by the name entry glitch in 15-Minute Melee (`m6-multiman/mh-attacks`): his
/// entrance with the camera behind the stage, the Wire Frames joining, his attacks from port 3.
pub const MH_ATTACKS: Game = Game {
    stage: "the Multi-Man stage",
    name: "mh-attacks",
    players: "Master Hand against 15-Minute Melee's Wire Frames (session m6-multiman/mh-attacks)",
    replay: Replay::Session("mh-attacks"),
};

pub const RACE_LOOK: Game = Game {
    stage: "the race",
    name: "race-look",
    players: "Link vs Mario, Link running to the second door (session m6-race/race-look)",
    replay: Replay::Session("race-look"),
};

pub const RACE_SPIKES: Game = Game {
    stage: "the race",
    name: "race-spikes",
    players: "Fox alone, down the course into the spikes (session m6-race/race-spikes)",
    replay: Replay::Session("race-spikes"),
};

pub const RACE_PILLAR: Game = Game {
    stage: "the race",
    name: "race-pillar",
    players: "Fox alone, into the pillars and to door 0xA3 (session m6-race/race-pillar)",
    replay: Replay::Session("race-pillar"),
};

/// Brinstar's escape at rest (`m6-brinstar-escape/ze-look`): Link and Mario at the shaft's foot.
pub const ZE_LOOK: Game = Game {
    stage: "Brinstar escape",
    name: "ze-look",
    players: "Link and Mario standing (session m6-brinstar-escape/ze-look)",
    replay: Replay::Session("ze-look"),
};

/// Brinstar's escape climbed (`m6-brinstar-escape/ze-climb`): Fox up the shaft to the way out.
pub const ZE_CLIMB: Game = Game {
    stage: "Brinstar escape",
    name: "ze-climb",
    players: "Fox up the shaft, Mario standing (session m6-brinstar-escape/ze-climb)",
    replay: Replay::Session("ze-climb"),
};

/// The Underground Maze walked (`m6-underground-maze/mz-exit`): Fox from the start to the way out.
pub const MZ_EXIT: Game = Game {
    stage: "Underground Maze",
    name: "mz-exit",
    players: "Fox to the way out, Mario standing (session m6-underground-maze/mz-exit)",
    replay: Replay::Session("mz-exit"),
};

/// The Underground Maze's arena opened (`m6-underground-maze/mz-arena`): its portal.
pub const MZ_ARENA: Game = Game {
    stage: "Underground Maze",
    name: "mz-arena",
    players: "Fox to an arena's symbol, Mario standing (session m6-underground-maze/mz-arena)",
    replay: Replay::Session("mz-arena"),
};

/// A Like Like's capture (`m6-underground-maze/mz-capture`): Fox swallowed and chewed.
pub const MZ_CAPTURE: Game = Game {
    stage: "Underground Maze",
    name: "mz-capture",
    players: "Fox swallowed by a Like Like, Mario standing (session m6-underground-maze/mz-capture)",
    replay: Replay::Session("mz-capture"),
};

/// Like Likes beaten (`m6-underground-maze/mz-kill`): one flung toward the screen.
pub const MZ_KILL: Game = Game {
    stage: "Underground Maze",
    name: "mz-kill",
    players: "Fox's down tilts at Like Likes, Mario standing (session m6-underground-maze/mz-kill)",
    replay: Replay::Session("mz-kill"),
};

/// Giga Bowser (`m6-giga-bowser/gk`, debug VS at debug level 3): a human's Giga Bowser
/// through his moveset against Mario on Final Destination, his fire breath and Koopa Klaw.
pub const GB_GK: Game = Game {
    stage: "Final Destination",
    name: "gb-gk",
    players: "Giga Bowser vs Mario, his specials (session m6-giga-bowser/gk)",
    replay: Replay::Session("gb-gk"),
};

/// The male Wire Frame (`m6-giga-bowser/boy`): a forward smash against Mario.
pub const GB_BOY: Game = Game {
    stage: "Final Destination",
    name: "gb-boy",
    players: "the male Wire Frame vs Mario (session m6-giga-bowser/boy)",
    replay: Replay::Session("gb-boy"),
};

/// The female Wire Frame (`m6-giga-bowser/girl`): a forward smash against Mario.
pub const GB_GIRL: Game = Game {
    stage: "Final Destination",
    name: "gb-girl",
    players: "the female Wire Frame vs Mario (session m6-giga-bowser/girl)",
    replay: Replay::Session("gb-girl"),
};

/// Master Hand (`m6-master-hand/mh-1p`, debug VS at debug level 3, Link against him on Final
/// Destination).
pub const MH_1P: Game = Game {
    stage: "Final Destination",
    name: "mh-1p",
    players: "Link vs Master Hand (session m6-master-hand/mh-1p)",
    replay: Replay::Session("mh-1p"),
};

/// Master Hand against a reckless Link (`m6-master-hand/mh-1p-wild`): his drill.
pub const MH_1P_WILD: Game = Game {
    stage: "Final Destination",
    name: "mh-1p-wild",
    players: "Link vs Master Hand (session m6-master-hand/mh-1p-wild)",
    replay: Replay::Session("mh-1p-wild"),
};

/// Master Hand's probe (`m6-master-hand/mh-probe`): his punch, and his grab's squeeze and
/// slam.
pub const MH_PROBE: Game = Game {
    stage: "Final Destination",
    name: "mh-probe",
    players: "Link vs Master Hand (session m6-master-hand/mh-probe)",
    replay: Replay::Session("mh-probe"),
};

/// Master Hand against three Links (`m6-master-hand/mh-3p`): his throw.
pub const MH_3P: Game = Game {
    stage: "Final Destination",
    name: "mh-3p",
    players: "three Links vs Master Hand (session m6-master-hand/mh-3p)",
    replay: Replay::Session("mh-3p"),
};

/// Crazy Hand alone (`m6-crazy-hand/ch-probe`, debug VS at debug level 3, Link against him on
/// Final Destination).
pub const CH_PROBE: Game = Game {
    stage: "Final Destination",
    name: "ch-probe",
    players: "Link vs Crazy Hand (session m6-crazy-hand/ch-probe)",
    replay: Replay::Session("ch-probe"),
};

/// Both hands (`m6-crazy-hand/ch-mh-1p`): Crazy Hand's entrance, his grab, the tag attacks.
pub const CH_MH_1P: Game = Game {
    stage: "Final Destination",
    name: "ch-mh-1p",
    players: "Link vs Master Hand and Crazy Hand (session m6-crazy-hand/ch-mh-1p)",
    replay: Replay::Session("ch-mh-1p"),
};

/// The adventure's Icicle Mountain at rest (`m6-icicle-climb/im-look`): Link and Mario standing
/// as the fields climb.
pub const IM_LOOK: Game = Game {
    stage: "the adventure's Icicle Mountain",
    name: "im-look",
    players: "Link and Mario standing (session m6-icicle-climb/im-look)",
    replay: Replay::Session("im-look"),
};

/// The adventure's Icicle Mountain's Polar Bears jumping (`m6-icicle-climb/im-jump`): the debug
/// item menu's bears above Fox.
pub const IM_JUMP: Game = Game {
    stage: "the adventure's Icicle Mountain",
    name: "im-jump",
    players: "Fox and two Polar Bears, Mario standing (session m6-icicle-climb/im-jump)",
    replay: Replay::Session("im-jump"),
};

/// The adventure's Icicle Mountain's Polar Bears beaten (`m6-icicle-climb/im-bears`).
pub const IM_BEARS: Game = Game {
    stage: "the adventure's Icicle Mountain",
    name: "im-bears",
    players: "Fox smashing two Polar Bears, Mario standing (session m6-icicle-climb/im-bears)",
    replay: Replay::Session("im-bears"),
};

/// The stage's displays (`debug-sessions/vs-stage`): Link and Mario on Battlefield, the zones,
/// camera boxes and special points, the collisions by kind, by terrain and by ledge.
pub const DEBUG_VS_STAGE: Game = Game {
    stage: "Battlefield",
    name: "debug-vs-stage",
    players: "Link vs Mario, the debug VS match's stage displays (session debug-sessions/vs-stage)",
    replay: Replay::Session("debug-vs-stage"),
};

/// The scene loop's performance monitor (`debug-sessions/perf-monitor`): in the opening movie
/// with its lines, then in a debug VS match on Battlefield, Link and Mario.
pub const DEBUG_PERF_MONITOR: Game = Game {
    stage: "Battlefield",
    name: "debug-perf-monitor",
    players: "the performance monitor in the opening movie and a debug VS match (session debug-sessions/perf-monitor)",
    replay: Replay::Session("debug-perf-monitor"),
};

/// The trophy collection's debug view (`debug-sessions/coll-debug`): one trophy at a time with
/// its place in a debug text and the gallery's model beside it.
pub const DEBUG_COLL: Game = Game {
    stage: "Trophies",
    name: "debug-coll-debug",
    players: "the trophy collection's debug view (session debug-sessions/coll-debug)",
    replay: Replay::Session("debug-coll-debug"),
};

/// The debug menu's Yoshiki Test page (`debug-sessions/yoshiki-basic`): the save's card's
/// snapshot (a headless Camera Mode run's, so the memory its copy found) shown as a sprite over
/// the menus, left by Init, and a second one.
pub const DEBUG_YOSHIKI_BASIC: Game = Game {
    stage: "Debug menu",
    name: "debug-yoshiki-basic",
    players: "the Yoshiki Test's snapshot sprites (session debug-sessions/yoshiki-basic)",
    replay: Replay::Session("debug-yoshiki-basic"),
};

/// The Yoshiki Test's snapshots (`debug-sessions/yoshiki-snaps`): seven pictures read, swapped
/// and deleted, each shown as a sprite.
pub const DEBUG_YOSHIKI_SNAPS: Game = Game {
    stage: "Debug menu",
    name: "debug-yoshiki-snaps",
    players: "the Yoshiki Test's snapshots read, swapped and deleted (session debug-sessions/yoshiki-snaps)",
    replay: Replay::Session("debug-yoshiki-snaps"),
};

/// The trophy gallery's Z view (`debug-sessions/gal-z`): the trophy its buttons move, turn
/// and scale, with its six parameters in a debug text.
pub const DEBUG_GAL_Z: Game = Game {
    stage: "Trophies",
    name: "debug-gal-z",
    players: "the trophy gallery's Z view (session debug-sessions/gal-z)",
    replay: Replay::Session("debug-gal-z"),
};

/// The trophy gallery's L view (`debug-sessions/gal-l`): the trophy without its stands, its
/// light, no erase, and the white fog Y turns on.
pub const DEBUG_GAL_L: Game = Game {
    stage: "Trophies",
    name: "debug-gal-l",
    players: "the trophy gallery's L view (session debug-sessions/gal-l)",
    replay: Replay::Session("debug-gal-l"),
};

/// The coins' displays (`debug-sessions/vs-coins`): a Coin Mode debug VS match, Link and Mario
/// on Final Destination, the fighters' coin capsules and the coins' ranges.
pub const DEBUG_VS_COINS: Game = Game {
    stage: "Final Destination",
    name: "debug-vs-coins",
    players: "Link vs Mario in Coin Mode, the coins' displays (session debug-sessions/vs-coins)",
    replay: Replay::Session("debug-vs-coins"),
};

/// The sound test's songs (`sound-sessions/songs`): a song playing, its name and number.
pub const SOUND_SONGS: Game = Game {
    stage: "Main menu",
    name: "sound-songs",
    players: "the sound test's songs (session sound-sessions/songs)",
    replay: Replay::Session("sound-songs"),
};

/// The sound test's categories (`sound-sessions/sounds`): a category's icon, and a category's
/// sounds with the sound's number.
pub const SOUND_SOUNDS: Game = Game {
    stage: "Main menu",
    name: "sound-sounds",
    players: "the sound test's categories (session sound-sessions/sounds)",
    replay: Replay::Session("sound-sounds"),
};

/// The sound test in Japanese (`sound-sessions/jp`): a song's name in Japanese.
pub const SOUND_JP: Game = Game {
    stage: "Main menu",
    name: "sound-jp",
    players: "the sound test in Japanese (session sound-sessions/jp)",
    replay: Replay::Session("sound-jp"),
};

/// Tournament mode's sessions (`tournament-sessions/NAME`): the setup's options and its
/// bracket preview, the bracket, the entrants' list and the match-up screen.
pub const TOU_BRACKET64: Game = Game {
    stage: "Tournament",
    name: "tou-bracket64",
    players: "a bracket of 64, four a match (session tournament-sessions/bracket64)",
    replay: Replay::Session("tou-bracket64"),
};
pub const TOU_LIST: Game = Game {
    stage: "Tournament",
    name: "tou-list",
    players: "the entrants' list of eight (session tournament-sessions/list)",
    replay: Replay::Session("tou-list"),
};
pub const TOU_WINNER: Game = Game {
    stage: "Tournament",
    name: "tou-winner",
    players: "winner-out's match-up screen (session tournament-sessions/winner)",
    replay: Replay::Session("tou-winner"),
};
/// Celebi out of a Poké Ball on Fountain of Dreams (`celebi-sessions/celebi1`): sparkling
/// above the left platform, before it flies off.
pub const CELEBI1: Game = Game {
    stage: "Fountain of Dreams",
    name: "celebi1",
    players: "Fox and three computer players, Celebi out of a Poké Ball (session celebi-sessions/celebi1)",
    replay: Replay::Session("celebi1"),
};

/// The character select with a random computer player and the random stage
/// (`select-sessions/random`): a door opening under a hand holding its coin, Mario's
/// costumes, the computer player's door, the stage select's random icon and its pick.
pub const SELECT_RANDOM: Game = Game {
    stage: "Main menu",
    name: "select-random",
    players: "the character and stage selects (session select-sessions/random)",
    replay: Replay::Session("select-random"),
};

/// Classic's one-door select (`m6-select/classic`): the records of the character picked
/// (1200) and the CPU level's names scrolling (1470).
pub const M6_CLASSIC: Game = Game {
    stage: "Main menu",
    name: "m6-classic",
    players: "Classic's select (session m6-select/classic)",
    replay: Replay::Session("m6-classic"),
};

/// The debug mode's game over (`m6-endings/gameover2`): the trophy on its stand and the
/// question, the continue's coins paid and the score counting down, and "no"'s end.
pub const M6E_GAMEOVER: Game = Game {
    stage: "Debug menu",
    name: "m6e-gameover2",
    players: "the debug mode's game over (session m6-endings/gameover2)",
    replay: Replay::Session("m6e-gameover2"),
};

/// Zelda's Adventure ending (`m6-endings-2/regend-adv`): the trophy fall's cuts and
/// congratulations.
pub const M6E2_REGEND_ADV: Game = Game {
    stage: "Debug menu",
    name: "m6e2-regend-adv",
    players: "the debug game over mode's trophy fall and congratulations (session m6-endings-2/regend-adv)",
    replay: Replay::Session("m6e2-regend-adv"),
};

/// Captain Falcon's Classic ending in RegularEnding Real (`m6-endings-2/regend-real`): the
/// trophy fall, whose fighter copies (RGB5A3 color and Z24X8 depth) run to log frame 2029, then
/// the staff roll.
pub const M6E2_REGEND_REAL: Game = Game {
    stage: "Debug menu",
    name: "m6e2-regend-real",
    players: "RegularEnding Real's trophy fall and staff roll (session m6-endings-2/regend-real)",
    replay: Replay::Session("m6e2-regend-real"),
};

/// Mr. Game & Watch's All-Star ending (`m6-endings-2/regend-gw`): the trophy fall's first cut.
pub const M6E2_REGEND_GW: Game = Game {
    stage: "Debug menu",
    name: "m6e2-regend-gw",
    players: "the debug game over mode's trophy fall (session m6-endings-2/regend-gw)",
    replay: Replay::Session("m6e2-regend-gw"),
};

/// The staff roll's shooting game (`m6-endings-3/staffroll-play`): the names flying past, the
/// cursor, the details, the pause, Start's speed and the hits' result.
pub const M6E3_STAFFROLL_PLAY: Game = Game {
    stage: "Debug menu",
    name: "m6e3-staffroll-play",
    players: "the debug mode's staff roll with shots (session m6-endings-3/staffroll-play)",
    replay: Replay::Session("m6e3-staffroll-play"),
};

/// Captain Falcon's Classic game over mode (`m6-endings-3/regend-movie`): the staff roll at
/// Start's speed and the ending movie.
pub const M6E3_REGEND_MOVIE: Game = Game {
    stage: "Debug menu",
    name: "m6e3-regend-movie",
    players: "Classic's game over mode's staff roll and ending movie (session m6-endings-3/regend-movie)",
    replay: Replay::Session("m6e3-regend-movie"),
};

/// All-Star's first match won (`m6-1p-setups/as-win`): the stage clear screen over the
/// frozen match's blurred copy.
pub const M6P_AS_WIN: Game = Game {
    stage: "Peach's Castle",
    name: "m6p-as-win",
    players: "All-Star's first match won, its clear screen (session m6-1p-setups/as-win)",
    replay: Replay::Session("m6p-as-win"),
};

/// Classic's first stage won (`m6-intros/classic-win`): its intro, Fox against the stage's
/// opponent.
pub const M6I_CLASSIC_WIN: Game = Game {
    stage: "Classic's intro",
    name: "m6i-classic-win",
    players: "Classic's first stage's intro and match (session m6-intros/classic-win)",
    replay: Replay::Session("m6i-classic-win"),
};

/// Adventure's first stage's intro (`m6-oracle/adventure2`, a copy in `m6-intros`): the
/// camera flying over Mushroom Kingdom's route under the map and the title.
pub const M6I_ADVENTURE2: Game = Game {
    stage: "Adventure's intro",
    name: "m6i-adventure2",
    players: "Adventure's first stage's intro (session m6-oracle/adventure2)",
    replay: Replay::Session("m6i-adventure2"),
};

/// Sarah's Classic clear (`recordings/classic-clear`): the bonus stages' intros, Snag the
/// Trophies, and the versus splash before the Team Mario stage, its portraits copies of the
/// frame in color and depth.
pub const REC_CLASSIC_CLEAR: Game = Game {
    stage: "Classic",
    name: "rec-classic-clear",
    players: "Classic's stages and splashes (recording classic-clear)",
    replay: Replay::Session("rec-classic-clear"),
};

/// A human's Adventure run (`recordings/2026-10-06_12-04-48`): Mushroom Kingdom's route with
/// its joiners' tally, Peach's Castle, Kongo Jungle's intro.
pub const REC_ADVENTURE: Game = Game {
    stage: "Mushroom Kingdom's route",
    name: "rec-2026-10-06_12-04-48",
    players: "Adventure's first stages (recording 2026-10-06_12-04-48)",
    replay: Replay::Session("rec-2026-10-06_12-04-48"),
};

/// Sarah's All-Star clear (`recordings/allstar-clear`): its rest areas, the last round's Mr.
/// Game & Watches and All-Star's ending.
pub const REC_ALLSTAR_CLEAR: Game = Game {
    stage: "All-Star",
    name: "rec-allstar-clear",
    players: "All-Star cleared as Fox on Very Easy (recording allstar-clear)",
    replay: Replay::Session("rec-allstar-clear"),
};

/// All-Star's Very Hard clear from the debug menu (`m6-allstar-3/as-vh-clear`, debug level 3):
/// the last round quit from the pause, its clear screen, the staff roll and the approach.
pub const M6A3_AS_VH_CLEAR: Game = Game {
    stage: "All-Star",
    name: "m6a3-as-vh-clear",
    players: "All-Star's last round as Fox on Very Hard (session m6-allstar-3/as-vh-clear)",
    replay: Replay::Session("m6a3-as-vh-clear"),
};

/// Adventure's Giga Bowser path from the debug menu (`m6-adventure-dbg/adv-giga-vh`).
pub const M6AD_ADV_GIGA_VH: Game = Game {
    stage: "Adventure",
    name: "m6ad-adv-giga-vh",
    players: "Adventure from Final Destination as Fox on Very Hard (session m6-adventure-dbg/adv-giga-vh)",
    replay: Replay::Session("m6ad-adv-giga-vh"),
};

/// Adventure's shells on Mushroom Kingdom's route (`m6-adventure-dbg-2/mk-shells`, debug
/// level 3): the red Koopa and its red shell, shells dropped, knocked while waking and on the
/// slope.
pub const M6AD2_MK_SHELLS: Game = Game {
    stage: "Adventure",
    name: "m6ad2-mk-shells",
    players: "Go to Kinoko, Fox and the item menu's shells (session m6-adventure-dbg-2/mk-shells)",
    replay: Replay::Session("m6ad2-mk-shells"),
};

/// Event 32 at debug level 3 with the develop tools' stage displays stepped
/// (`m6-debug/ev32-ecbs`): the fighters' shadows' cameras' volumes (`lbShadow_8000F214`, the
/// second step) and the collision view (the fourth) with the far Arwings' lasers.
pub const M6DB_EV32_ECBS: Game = Game {
    stage: "Corneria",
    name: "m6db-ev32-ecbs",
    players: "Event 32 at debug level 3, the stage displays' shadow volumes and collisions (session m6-debug/ev32-ecbs)",
    replay: Replay::Session("m6db-ev32-ecbs"),
};

/// Adventure's shells met on Mushroom Kingdom's route (`m6-adventure-dbg-3/mk-meet`, debug
/// level 3, Fox and Mario): shells off a powershield, clanking with each other and reflected.
pub const M6AD3_MK_MEET: Game = Game {
    stage: "Adventure",
    name: "m6ad3-mk-meet",
    players: "Debug VS on Mushroom Kingdom's route, Fox and Mario and the item menu's shells (session m6-adventure-dbg-3/mk-meet)",
    replay: Replay::Session("m6ad3-mk-meet"),
};

/// Mr. Game & Watch charging his forward smash (`m6-reach-2/gw-charge`, debug level 3, Mr. Game &
/// Watch and Mario): the torch, his own item, drawn in his color overlay as he flashes.
pub const M6R2_GW_CHARGE: Game = Game {
    stage: "Final Destination",
    name: "m6r2-gw-charge",
    players: "Debug VS on Final Destination, Mr. Game & Watch charging his smashes against Mario (session m6-reach-2/gw-charge)",
    replay: Replay::Session("m6r2-gw-charge"),
};

/// Adventure's Like Like on the Underground Maze (`m6-adv-likelike/ll-edge`, debug level 3, Fox
/// and Mario): Mario KO'd inside one, another turning at a platform's edge.
pub const M6AD4_LL_EDGE: Game = Game {
    stage: "Adventure",
    name: "m6ad4-ll-edge",
    players: "Debug VS on the Underground Maze, Fox and Mario and the item menu's Like Likes (session m6-adv-likelike/ll-edge)",
    replay: Replay::Session("m6ad4-ll-edge"),
};

/// Adventure's red shell stopped on Mushroom Kingdom's route's slope (`m6-adv-close/mk-slope9`,
/// debug level 3, Fox and Mario): the shell lasered up the slope, off the wall and still.
pub const M6AC_MK_SLOPE9: Game = Game {
    stage: "Adventure",
    name: "m6ac-mk-slope9",
    players: "Debug VS on Mushroom Kingdom's route, Fox and Mario and the item menu's red shell (session m6-adv-close/mk-slope9)",
    replay: Replay::Session("m6ac-mk-slope9"),
};

/// Adventure's Polar Bear flung toward the screen (`m6-adv-polarbear/im-polar`, the debug level
/// set alone: Adventure's Icicle Mountain from the Taniguti Test's Reg:Normal, Fox and the item
/// menu's Polar Bears).
pub const M6PB_IM_POLAR: Game = Game {
    stage: "Adventure",
    name: "m6pb-im-polar",
    players: "Adventure's Icicle Mountain, Fox and the item menu's Polar Bears (session m6-adv-polarbear/im-polar)",
    replay: Replay::Session("m6pb-im-polar"),
};

/// Classic's Very Hard clear with Crazy Hand from the debug menu (`m6-classic-dbg/cl-vh-ch`,
/// debug level 3): Crazy Hand's arrival, both hands on the boss stage and the clear screen.
pub const M6CD_CL_VH_CH: Game = Game {
    stage: "Classic",
    name: "m6cd-cl-vh-ch",
    players: "Classic's boss stage as Fox on Very Hard, Crazy Hand arriving (session m6-classic-dbg/cl-vh-ch)",
    replay: Replay::Session("m6cd-cl-vh-ch"),
};

/// Classic's boss stage on Easy from the debug menu (`m6-classic-dbg/cl-easy-bullet`): Master
/// Hand past 150% with his fast bullets.
pub const M6CD_CL_EASY_BULLET: Game = Game {
    stage: "Classic",
    name: "m6cd-cl-easy-bullet",
    players: "Classic's boss stage as Fox on Easy, Master Hand's fast bullets (session m6-classic-dbg/cl-easy-bullet)",
    replay: Replay::Session("m6cd-cl-easy-bullet"),
};

/// All-Star's intro from the debug mode (`m6-oracle/intro-allstar`): Captain Falcon asleep.
pub const O6_INTRO_ALLSTAR: Game = Game {
    stage: "All-Star's intro",
    name: "o6-intro-allstar",
    players: "All-Star's intro, Captain Falcon (session m6-oracle/intro-allstar)",
    replay: Replay::Session("o6-intro-allstar"),
};

/// All-Star's intro from the debug mode (`m6-allstar/intro-as-ic`): the Ice Climbers asleep,
/// Nana beside Popo.
pub const M6A_INTRO_AS_IC: Game = Game {
    stage: "All-Star's intro",
    name: "m6a-intro-as-ic",
    players: "All-Star's intro, the Ice Climbers (session m6-allstar/intro-as-ic)",
    replay: Replay::Session("m6a-intro-as-ic"),
};

/// Target Test's select (`m6-select/target`): the Stadium modes' records panel.
pub const M6_TARGET: Game = Game {
    stage: "Main menu",
    name: "m6-target",
    players: "Target Test's select (session m6-select/target)",
    replay: Replay::Session("m6-target"),
};

/// Training's select (`m6-select/training`): the CPU's door.
pub const M6_TRAINING: Game = Game {
    stage: "Main menu",
    name: "m6-training",
    players: "Training's select (session m6-select/training)",
    replay: Replay::Session("m6-training"),
};

/// Training's menu over its match (`m6-training/tr-items`): the item option on the Poké
/// Ball, its name, the counters.
pub const TR_ITEMS: Game = Game {
    stage: "Fountain of Dreams",
    name: "tr-items",
    players: "Training's menu, the item option (session m6-training/tr-items)",
    replay: Replay::Session("tr-items"),
};

/// Training's menu over its match (`m6-training/tr-cpu`): the computer player's behavior set
/// to walk.
pub const TR_CPU: Game = Game {
    stage: "Fountain of Dreams",
    name: "tr-cpu",
    players: "Training's menu, the behavior option (session m6-training/tr-cpu)",
    replay: Replay::Session("tr-cpu"),
};

/// Training's match after its third computer player left and joined again twenty times
/// (`m6-fighter-unload/un-held`): three computer players among dropped items, the last made
/// over the block the last one freed.
pub const UN_HELD: Game = Game {
    stage: "Fountain of Dreams",
    name: "un-held",
    players: "Training's computer players joined again (session m6-fighter-unload/un-held)",
    replay: Replay::Session("un-held"),
};

/// The Home-Run Contest's select (`m6-select/homerun`): its distances in feet.
pub const M6_HOMERUN: Game = Game {
    stage: "Main menu",
    name: "m6-homerun",
    players: "the Home-Run Contest's select (session m6-select/homerun)",
    replay: Replay::Session("m6-homerun"),
};

/// The Home-Run Contest with the bat (`m6-homerun/hr-long`): the platform and the bat, Sandbag
/// in flight over the field's stretches, the labels' texts, the counter and its new record.
pub const HR_LONG: Game = Game {
    stage: "Home-Run Contest",
    name: "hr-long",
    players: "Fox and Sandbag, the bat (session m6-homerun/hr-long)",
    replay: Replay::Session("hr-long"),
};

/// The Home-Run Contest with no hit (`m6-homerun/hr-miss`): the "no distance" sign.
pub const HR_MISS: Game = Game {
    stage: "Home-Run Contest",
    name: "hr-miss",
    players: "Fox and Sandbag, no hit (session m6-homerun/hr-miss)",
    replay: Replay::Session("hr-miss"),
};

/// Classic's select on a card every character has cleared everything on
/// (`m6-select/tour-cleared`): the clear marks.
pub const M6_TOUR_CLEARED: Game = Game {
    stage: "Main menu",
    name: "m6-tour-cleared",
    players: "Classic's select with every 1P mode cleared (session m6-select/tour-cleared)",
    replay: Replay::Session("m6-tour-cleared"),
};

/// Three computer players' levels set on their sliders (`select-sessions/cpus`).
pub const SELECT_CPUS: Game = Game {
    stage: "Main menu",
    name: "select-cpus",
    players: "computer players' levels (session select-sessions/cpus)",
    replay: Replay::Session("select-cpus"),
};

/// A team battle with handicaps (`select-sessions/teams`): the teams' doors, a computer
/// player's door with both sliders, a handicap moved.
pub const SELECT_TEAMS: Game = Game {
    stage: "Main menu",
    name: "select-teams",
    players: "a team battle with handicaps (session select-sessions/teams)",
    replay: Replay::Session("select-teams"),
};

/// The stage select with Kongo Jungle hovered: its name and emblem (`select-sessions/
/// stage-kongo`).
pub const SELECT_KONGO: Game = Game {
    stage: "Main menu",
    name: "select-stage-kongo",
    players: "the stage select's preview (session select-sessions/stage-kongo)",
    replay: Replay::Session("select-stage-kongo"),
};

/// A one-stock match's results (`results-sessions/stock`): the panel coming in, Mario's
/// second pose, the rows and portraits, the statistics' pages turned and scrolled.
pub const RESULTS_STOCK: Game = Game {
    stage: "Results",
    name: "results-stock",
    players: "a stock match's results (session results-sessions/stock)",
    replay: Replay::Session("results-stock"),
};

/// A team battle's results (`results-sessions/teams`): three teams' rows, Ness's bat pose,
/// the KOs page.
pub const RESULTS_TEAMS: Game = Game {
    stage: "Results",
    name: "results-teams",
    players: "a team battle's results (session results-sessions/teams)",
    replay: Replay::Session("results-teams"),
};

/// A one-stock match's results won by Dr. Mario (`results-sessions/pills`): his second pose
/// with his two pills in hand.
pub const RESULTS_PILLS: Game = Game {
    stage: "Results",
    name: "results-pills",
    players: "Dr. Mario's results pose with his pills (session results-sessions/pills)",
    replay: Replay::Session("results-pills"),
};

/// The character select after a three-way tie for second under the automatic handicap
/// (`tie-sessions/tie3-time`): the winner's handicap moved by a stack byte the retrace count
/// indexes.
pub const TIE3_TIME: Game = Game {
    stage: "Character select",
    name: "tie-tie3-time",
    players: "the handicaps after a tie for second (session tie-sessions/tie3-time)",
    replay: Replay::Session("tie3-time"),
};

/// The character select after a tie for second of three under the automatic handicap
/// (`tie-sessions/tie4-stock`): the winner's and port 3's handicaps moved.
pub const TIE4_STOCK: Game = Game {
    stage: "Character select",
    name: "tie-tie4-stock",
    players: "the handicaps after a three-way tie for second (session tie-sessions/tie4-stock)",
    replay: Replay::Session("tie4-stock"),
};

/// The challenger approach's screen (`unlock-sessions/time`): "A new foe has appeared!" with
/// Mewtwo's name, as it comes in and as it waits for A.
pub const UNLOCK_TIME: Game = Game {
    stage: "Challenger approach",
    name: "unlock-time",
    players: "the challenger approach's screen (session unlock-sessions/time)",
    replay: Replay::Session("unlock-time"),
};

/// The challenger approach's screen for the last challenger (`unlock-sessions/gw`): "A new
/// foe has appeared!" with Mr. Game & Watch's name, waiting for A.
pub const UNLOCK_GW: Game = Game {
    stage: "Challenger approach",
    name: "unlock-gw",
    players: "the challenger approach's screen (session unlock-sessions/gw)",
    replay: Replay::Session("unlock-gw"),
};

/// The notice approach after Training (`m6-unlocks/tr-combo`): the combos' trophy's notice.
pub const M6U_TR_COMBO: Game = Game {
    stage: "Challenger approach",
    name: "m6u-tr-combo",
    players: "the notice approach after Training (session m6-unlocks/tr-combo)",
    replay: Replay::Session("m6u-tr-combo"),
};

/// The notice approach after the Home-Run Contest (`m6-unlocks/hr-total`): the best distances'
/// total's trophy's notice.
pub const M6U_HR_TOTAL: Game = Game {
    stage: "Challenger approach",
    name: "m6u-hr-total",
    players: "the notice approach after the Home-Run Contest (session m6-unlocks/hr-total)",
    replay: Replay::Session("m6u-hr-total"),
};

/// The item switch left as it came in, a second time in the same block (`m6-itemsw-exit/
/// itemsw-b`): its block's words free the rules' description, the box below the list empty.
pub const M6IE_ITEMSW_B: Game = Game {
    stage: "Main menu",
    name: "m6ie-itemsw-b",
    players: "the item switch left as it came in (session m6-itemsw-exit/itemsw-b)",
    replay: Replay::Session("m6ie-itemsw-b"),
};

/// The random stage switch left as it came in, a second time in the same block
/// (`m6-itemsw-exit/stagesw-b`): the extra rules' description freed.
pub const M6IE_STAGESW_B: Game = Game {
    stage: "Main menu",
    name: "m6ie-stagesw-b",
    players: "the random stage switch left as it came in (session m6-itemsw-exit/stagesw-b)",
    replay: Replay::Session("m6ie-stagesw-b"),
};

/// The notice approach after Event 1 cleared last (`m6-unlocks/ev01-fd`): Final
/// Destination's notice.
pub const M6U_EV01_FD: Game = Game {
    stage: "Challenger approach",
    name: "m6u-ev01-fd",
    players: "the notice approach after Event Match (session m6-unlocks/ev01-fd)",
    replay: Replay::Session("m6u-ev01-fd"),
};

/// The notice approach after Event 3 cleared (`m6-unlocks/ev03-trophy`): its trophy's notice.
pub const M6U_EV03_TROPHY: Game = Game {
    stage: "Challenger approach",
    name: "m6u-ev03-trophy",
    players: "the notice approach after Event 3 (session m6-unlocks/ev03-trophy)",
    replay: Replay::Session("m6u-ev03-trophy"),
};

/// Pichu's challenger approach after Event 37 (`m6-unlocks/ev37-pichu`).
pub const M6U_EV37_PICHU: Game = Game {
    stage: "Challenger approach",
    name: "m6u-ev37-pichu",
    players: "Pichu's approach after Event Match (session m6-unlocks/ev37-pichu)",
    replay: Replay::Session("m6u-ev37-pichu"),
};

/// The notice approach after Training's combo of 23 (Sarah's `recordings/tr-combo20`): the
/// combos' trophies' notices.
pub const REC_TR_COMBO20: Game = Game {
    stage: "Challenger approach",
    name: "rec-tr-combo20",
    players: "the notice approach after Training (recording tr-combo20)",
    replay: Replay::Session("rec-tr-combo20"),
};

/// Ganondorf's challenge after Event 29 (Sarah's `recordings/ev29`): the approach's screen
/// and, his match won, the unlock's notice.
pub const REC_EV29: Game = Game {
    stage: "Challenger approach",
    name: "rec-ev29",
    players: "Ganondorf's approach and unlock after Event Match (recording ev29)",
    replay: Replay::Session("rec-ev29"),
};

/// Camera Mode (`special-sessions/camera-snaps`): the card check, the match with the
/// camera's info, the snapshot's offer and its question, the save.
pub const CAMERA_SNAPS: Game = Game {
    stage: "Main menu",
    name: "special-camera-snaps",
    players: "Camera Mode (session special-sessions/camera-snaps)",
    replay: Replay::Session("special-camera-snaps"),
};

/// Camera Mode with no card (`special-sessions/camera-nocard`).
pub const CAMERA_NOCARD: Game = Game {
    stage: "Main menu",
    name: "special-camera-nocard",
    players: "Camera Mode, no card (session special-sessions/camera-nocard)",
    replay: Replay::Session("special-camera-nocard"),
};

/// The trophy gallery round its six lights (`trophy-sessions/gallery-lights`): the view, the
/// lights' backs and the background's sprites, the close-up with its axes, the list.
pub const TROPHY_GALLERY: Game = Game {
    stage: "Trophies",
    name: "trophy-gallery-lights",
    players: "the trophy gallery (session trophy-sessions/gallery-lights)",
    replay: Replay::Session("trophy-gallery-lights"),
};

/// The trophy lottery's draws (`trophy-sessions/lottery-few`): the machine, the coins, the
/// draw's capsule and the trophy on its stand with its name.
pub const TROPHY_LOTTERY: Game = Game {
    stage: "Trophies",
    name: "trophy-lottery-few",
    players: "the trophy lottery (session trophy-sessions/lottery-few)",
    replay: Replay::Session("trophy-lottery-few"),
};

/// The trophy collection with 196 trophies (`trophy-sessions/coll-many`, the rings, and
/// `coll-l`, the rows).
pub const TROPHY_COLLECTION: Game = Game {
    stage: "Trophies",
    name: "trophy-coll-many",
    players: "the trophy collection (session trophy-sessions/coll-many)",
    replay: Replay::Session("trophy-coll-many"),
};

pub const TROPHY_COLLECTION_ROWS: Game = Game {
    stage: "Trophies",
    name: "trophy-coll-l",
    players: "the trophy collection in rows (session trophy-sessions/coll-l)",
    replay: Replay::Session("trophy-coll-l"),
};

pub const FOX_FOX_FD: Game = Game {
    stage: "Final Destination",
    name: "fox-fox-fd",
    players: "Fox vs Fox (benchmark)",
    replay: Replay::Bench("fox-fox-fd"),
};

pub const FOX_MARTH_BF: Game = Game {
    stage: "Battlefield",
    name: "fox-marth-bf",
    players: "Fox vs Marth (benchmark)",
    replay: Replay::Bench("fox-marth-bf"),
};

pub const FOX_MARTH_FD: Game = Game {
    stage: "Final Destination",
    name: "fox-marth-fd",
    players: "Fox vs Marth (benchmark)",
    replay: Replay::Bench("fox-marth-fd"),
};

/// Fox vs Sheik and Zelda on Final Destination, a Slippi replay whose references keep
/// Slippi's name plates on.
pub const FOX_SHEIK_FD: Game = Game {
    stage: "Final Destination",
    name: "fox-sheik-fd",
    players: "Fox vs Sheik (Slippi, name plates on)",
    replay: Replay::Slippi("2026-01/Game_20260129T133652.slp", Some("SLIPPI_FOX_SHEIK")),
};

pub const FOX_MARTH_PS: Game = Game {
    stage: "Pokémon Stadium",
    name: "fox-marth-ps",
    players: "Fox vs Marth (benchmark)",
    replay: Replay::Bench("fox-marth-ps"),
};

/// Flat Zone's oracle match: its flat fighters' normals take the fighters' joint class's
/// depth scale (`ftParts_JObjMakePositionMtx`).
pub const FLAT_ZONE: Game = Game {
    stage: "Flat Zone",
    name: "stage-flat-zone",
    players: "Young Link vs Jigglypuff (oracle match)",
    replay: Replay::Oracle("stage-flat-zone"),
};

/// Poké Floats' oracle match: the floats draw with the toon texture their render callback
/// sets around their draw (`fn_802130D0`), an image in the executable (`grPu_803E7620`).
pub const POKE_FLOATS: Game = Game {
    stage: "Poké Floats",
    name: "stage-poke-floats",
    players: "Ness vs Yoshi (oracle match)",
    replay: Replay::Oracle("stage-poke-floats"),
};

/// One of the stages set's oracle matches, `stage-KEY`: its references are in
/// `ref-stage-KEY`.
const fn stage(stage: &'static str, name: &'static str, players: &'static str) -> Game {
    Game {
        stage,
        name,
        players,
        replay: Replay::Oracle(name),
    }
}

pub const BIG_BLUE: Game = stage("Big Blue", "stage-big-blue", "Roy vs Zelda (oracle match)");
pub const BRINSTAR: Game = stage(
    "Brinstar",
    "stage-brinstar",
    "Donkey Kong vs Young Link (oracle match)",
);
pub const BRINSTAR_DEPTHS: Game = stage(
    "Brinstar Depths",
    "stage-brinstar-depths",
    "Dr. Mario vs Ganondorf (oracle match)",
);
pub const CORNERIA: Game = stage(
    "Corneria",
    "stage-corneria",
    "Falco vs Sheik (oracle match)",
);
pub const FOURSIDE: Game = stage("Fourside", "stage-fourside", "Fox vs Marth (oracle match)");
pub const GREAT_BAY: Game = stage(
    "Great Bay",
    "stage-great-bay",
    "Roy vs Zelda (oracle match)",
);
pub const GREEN_GREENS: Game = stage(
    "Green Greens",
    "stage-green-greens",
    "Bowser vs Pichu (oracle match)",
);
pub const HYRULE_TEMPLE: Game = stage(
    "Hyrule Temple",
    "stage-hyrule-temple",
    "Samus vs Luigi (oracle match)",
);
pub const ICICLE_MOUNTAIN: Game = stage(
    "Icicle Mountain",
    "stage-icicle-mountain",
    "Dr. Mario vs Ganondorf (oracle match)",
);
pub const JUNGLE_JAPES: Game = stage(
    "Jungle Japes",
    "stage-jungle-japes",
    "Mario vs Pikachu (oracle match)",
);
pub const KONGO_JUNGLE: Game = stage(
    "Kongo Jungle",
    "stage-kongo-jungle",
    "Ness vs Yoshi (oracle match)",
);
pub const KONGO_JUNGLE_64: Game = stage(
    "Kongo Jungle N64",
    "stage-kongo-jungle-64",
    "Falco vs Sheik (oracle match)",
);
pub const MUSHROOM_KINGDOM: Game = stage(
    "Mushroom Kingdom",
    "stage-mushroom-kingdom",
    "Samus vs Luigi (oracle match)",
);
pub const MUSHROOM_KINGDOM_2: Game = stage(
    "Mushroom Kingdom II",
    "stage-mushroom-kingdom-2",
    "Mario vs Pikachu (oracle match)",
);
pub const MUTE_CITY: Game = stage(
    "Mute City",
    "stage-mute-city",
    "Bowser vs Pichu (oracle match)",
);
/// Mewtwo against Mr. Game & Watch, whose render callback draws an outline, him and a
/// silhouette in one pass.
pub const ONETT: Game = stage(
    "Onett",
    "stage-onett",
    "Mewtwo vs Mr. Game & Watch (oracle match)",
);
pub const PEACHS_CASTLE: Game = stage(
    "Princess Peach's Castle",
    "stage-peachs-castle",
    "Link vs Jigglypuff (oracle match)",
);
pub const RAINBOW_CRUISE: Game = stage(
    "Rainbow Cruise",
    "stage-rainbow-cruise",
    "Donkey Kong vs Young Link (oracle match)",
);
pub const VENOM: Game = stage(
    "Venom",
    "stage-venom",
    "Captain Falcon vs Peach (oracle match)",
);
pub const YOSHIS_ISLAND: Game = stage(
    "Yoshi's Island",
    "stage-yoshis-island",
    "Captain Falcon vs Peach (oracle match)",
);
pub const YOSHIS_ISLAND_64: Game = stage(
    "Yoshi's Island N64",
    "stage-yoshis-island-64",
    "Fox vs Marth (oracle match)",
);

/// Milestone 4's power-ups oracle matches, `items-powerups-*`: metal fighters (the Metal Box,
/// `ft_804D6580`) and cloaked ones (the Cloaking Device, refraction).
pub const ITEMS_POWERUPS_PS: Game = Game {
    stage: "Pokémon Stadium",
    name: "items-powerups-ps",
    players: "Mewtwo vs Mr. Game & Watch, power-ups (oracle match)",
    replay: Replay::Oracle("items-powerups-ps"),
};
pub const ITEMS_POWERUPS_BF: Game = Game {
    stage: "Battlefield",
    name: "items-powerups-bf",
    players: "Bowser vs Pichu, power-ups (oracle match)",
    replay: Replay::Oracle("items-powerups-bf"),
};
pub const ITEMS_POWERUPS_FD: Game = Game {
    stage: "Final Destination",
    name: "items-powerups-fd",
    players: "Roy vs Zelda, power-ups (oracle match)",
    replay: Replay::Oracle("items-powerups-fd"),
};

/// A four-player match recorded with the player (2026-10-24, `player/replays/
/// metal-cloak-rc.slp` in ssbm-rs's `local/`), where Mr. Game & Watch goes metal at frame 555
/// and takes a Cloaking Device at 659 while still metal: the match that showed him white.
pub const METAL_CLOAK_RC: Game = Game {
    stage: "Rainbow Cruise",
    name: "metal-cloak-rc",
    players: "Donkey Kong, Fox, Dr. Mario and Mr. Game & Watch (a player match)",
    replay: Replay::Local("player/replays/metal-cloak-rc.slp"),
};

/// Invisible Melee (milestone 5's Special Melee oracle set): both fighters refract the whole
/// match.
pub const SPECIAL_INVISIBLE_YS: Game = Game {
    stage: "Yoshi's Story",
    name: "special-invisible-ys",
    players: "Mario vs Luigi, Invisible Melee (oracle match)",
    replay: Replay::Local("bench/oracle-m5-special/special-invisible-ys.slp"),
};

pub const SHEIK_FOX_FOD: Game = Game {
    stage: "Fountain of Dreams",
    name: "sheik-fox-fod",
    players: "Sheik vs Fox (Slippi)",
    replay: Replay::Slippi("2026-01/Game_20260129T214216.slp", None),
};

/// Bowser vs Fox on Fountain of Dreams with a player's reflection size code (`04 801CCE4C`):
/// the reflection renders 640 by 480, its camera's viewport the whole screen.
pub const PC_IZUMI_SIZE: Game = Game {
    stage: "Fountain of Dreams",
    name: "pc-izumi-size",
    players: "Bowser vs Fox (Slippi, the reflection size code)",
    replay: Replay::Hf("bowser-dd-a6/slp/diamond-diamond-7eb9584915b81291725ce78a.slp"),
};

pub const FOX_SHEIK_YS: Game = Game {
    stage: "Yoshi's Story",
    name: "fox-sheik-ys",
    players: "Fox vs Sheik (Slippi)",
    replay: Replay::Slippi("2026-01/Game_20260129T133446.slp", None),
};

pub const FOX_SHEIK_DL: Game = Game {
    stage: "Dream Land",
    name: "fox-sheik-dl",
    players: "Fox vs Sheik (Slippi)",
    replay: Replay::Slippi("2026-01/Game_20260129T130802.slp", None),
};

/// Four players in teams on Final Destination: two Foxes, Jigglypuff and Sheik.
pub const FOUR_FD: Game = Game {
    stage: "Final Destination",
    name: "4p-fd",
    players: "Fox, Fox, Jigglypuff, Sheik (Slippi, teams)",
    replay: Replay::Slippi("2026-05/Game_20260531T174953.slp", None),
};

/// Event 13's egg broken by Yoshi's down smashes (`m6-event-5/ev13-egg3`, task 21's fifth
/// round).
pub const E5_EV13_EGG3: Game = Game {
    stage: "Yoshi's Island",
    name: "e5-ev13-egg3",
    players: "Event 13: Yoshi breaking the event's egg (session m6-event-5/ev13-egg3)",
    replay: Replay::Session("e5-ev13-egg3"),
};

/// Master Hand's grab mashed free of (Sarah's recording `mh-mash`, task 21's sixth round).
pub const REC_MH_MASH: Game = Game {
    stage: "Final Destination",
    name: "rec-mh-mash",
    players: "Event 50: Fox mashing free of Master Hand's grab (recording mh-mash)",
    replay: Replay::Session("rec-mh-mash"),
};

/// Event 24's crowd cleared, its last joiner the giant Yoshi (`m6-event-8/e24-crowd`, task
/// 21's eighth round).
pub const E8_E24_CROWD: Game = Game {
    stage: "Event 24's stage",
    name: "e8-e24-crowd",
    players: "Event 24: Ganondorf against the joining Yoshis (session m6-event-8/e24-crowd)",
    replay: Replay::Session("e8-e24-crowd"),
};

/// The debug menu's Versus page with both hands played by humans (`m6-event-8/hh-grabs`,
/// task 21's eighth round): Crazy Hand's grab mashed free of, and his throw.
pub const E8_HH_GRABS: Game = Game {
    stage: "Final Destination",
    name: "e8-hh-grabs",
    players: "Fox against the human-played hands (session m6-event-8/hh-grabs)",
    replay: Replay::Session("e8-hh-grabs"),
};

/// The known differences docs/player.md's open issues list, as the dashboard names them.
pub mod why {
    /// Classic's Team Mario splash: its portraits sample RGB5A3 copies both renderers keep on
    /// the GPU (compared by memory they never write), and melee-sim draws the portraits' sprites
    /// through their camera in three passes where `HSD_SObjLib_803A54EC` draws one (18 more
    /// draws, off the screen).
    pub const SPLASH: &str = "Classic's splash: its portraits' color copies kept on the GPU, and the sprites' camera's extra passes (melee-sim)";
    /// Fountain of Dreams' reflection, an 80 by 60 copy drawn at the scale and averaged back,
    /// magnified over the water: its blocks legitimately differ between scales.
    /// Pokémon Stadium's screen samples an RGB565 copy melee-gpu keeps on the GPU, which the
    /// comparison hashes from memory the copy never writes.
    pub const SCREEN_COPY: &str =
        "Pokémon Stadium's screen: a copy kept on the GPU, compared by memory it never writes";
    /// The fighters' shadows are copies melee-gpu keeps on the GPU, which the comparison
    /// hashes from memory the copy never writes; ssbm-rs's renderer writes them.
    pub const SHADOW_COPY: &str =
        "the fighters' shadows: copies kept on the GPU, compared by memory they never write";
    /// Adventure's matches from the debug route (`m6-adventure-dbg/adv-giga-vh`): the
    /// screen's RGB5A3 copy, drawn back over it in strips, and the fighters' shadows, all
    /// copies melee-gpu keeps on the GPU, which the comparison hashes from memory the copies
    /// never write; the images are identical.
    pub const MATCH_COPY: &str = "the screen's copy drawn back in strips and the fighters' shadows: copies kept on the GPU, compared by memory they never write";
    /// The results screen's images: copies kept on the GPU (RGB5A3, as ssbm-rs keeps them),
    /// which the comparison hashes from memory holding what their blocks held before, a
    /// few of whose bytes the heap's image doesn't know (fields of freed fighters, lights and
    /// an archive's header no layout covers): the draws sample the copies, and the images
    /// are identical.
    pub const RESULTS_COPY: &str = "the results' images: copies kept on the GPU, compared by         memory holding their blocks' leftovers, a few bytes of which the heap's image doesn't know";
    /// Star Fox's cutscene erases the screen to the background color, whose alpha
    /// `Camera_GetBackgroundColor` leaves a stack byte; the erase writes color and depth only,
    /// so the alpha reaches no pixel (docs/engine.md, uninitialized values).
    /// The trophy fall's first cut: its sprites sample its copies of the fighter and the
    /// frame (RGB5A3), which both renderers keep on the GPU, so the comparison hashes memory
    /// neither copy writes: the scene's heap block's old bytes in ssbm-rs's, the image's
    /// zeros in melee-render's. The images are identical.
    pub const TOY_FALL_COPY: &str =
        "the trophy fall's copies: kept on the GPU, compared by memory they never write";
    pub const ERASE_ALPHA: &str = "Star Fox's cutscene's erase: the background color's unset alpha, which the erase never writes";
    pub const REFLECTION_SCALE: &str = "Fountain of Dreams' reflection: an 80 by 60 copy drawn at each scale, magnified over the water";
}
