//! Cosmetic toggles change no gameplay (docs/architecture.md): a replay played with
//! `Cosmetic::draw_offscreen_fighters` off and on (the player's `Session::tick`; the player
//! turns it on in widescreen) runs the same, every tick's sounds, rumble, events and mixed sound
//! the same, and every tick's state the same bit for bit (`StateEq`, as the sync test compares)
//! but for [`DISPLAY_ONLY`]: state the display pass writes that only the pass reads. Drawing a
//! fighter the game camera marked off screen brings its joints' matrices up to date and sets
//! its models' flags; the mark itself, the bubble damage it counts, positions, hitboxes, the
//! random seed and everything else gameplay reads stay the same. The toggle must draw a fighter
//! the game leaves out. Skips without `SSBM_DISC`.
//!
//! `COSMETIC_TEST_REPLAYS=A.slp;B.slp` (the platform's path list) plays those replays instead,
//! with `COSMETIC_TEST_FP=slippi` for Slippi replays, and `COSMETIC_TEST_REPORT=1` lists every
//! field that differs (indices left out), from which tick and on how many, without failing.
//!
//! Slippi's two other cosmetic codes, no screen shake and PAL stock icons, are done in the
//! presentation (`melee_render::cosmetic`, milestone 7's design call 9), which reads the state
//! and never writes it: [`presentation_toggles_change_no_gameplay`] plays a replay and a session
//! twice, one drawn with both toggles on, and finds every tick the same, state included, while
//! each toggle changes exactly the frames it should.

use std::collections::{BTreeMap, HashSet};

use melee_data::disc::Disc;
use melee_sim::game::state::Game;
use melee_sim::hsd::display::Draw;
use melee_sim::hsd::jobj::JObjId;
use melee_sim::input::pad::PadStatus;
use melee_sim::state_eq::{Diff, StateEq};
use melee_slippi::Replay;

use crate::Session;
use crate::predict_tests::disc;

/// Captain Falcon vs Ganondorf's benchmark match: Captain Falcon flies past the game camera's
/// right edge at ticks 4,836 to 4,879 and 10,150 or so.
const REPLAY: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../data/bench/ganon-captain-fd.slp"
);

/// The state drawing a fighter writes that only the display pass reads (docs/engine.md,
/// "State the render pass writes", cosmetic), as paths with their indices left out
/// ([`unindexed`]), and the toggle itself. What the eleven replays of docs/player.md's
/// experiment differed in, and nothing more.
const DISPLAY_ONLY: &[&str] = &[
    ".cosmetic.draw_offscreen_fighters",
    // Which of its models the render callback drew last (`ftDrawCommon_80080E18`), read only by
    // its material setup.
    ".fighters.slots[].drew_low_models",
    ".fighters.slots[].low_models",
    // The joint traversal brings world matrices up to date and clears their dirty flag (logic
    // that reads a dirty matrix computes the same one itself, `HSD_JObjGetMtxPtr`), and sets up
    // texture matrices.
    ".objs.jobjs.pool.slots[].flags",
    ".objs.jobjs.pool.slots[].mtx.m[][]",
    ".objs.tobjs.pool.slots[].flags",
    ".objs.tobjs.pool.slots[].mtx.m[][]",
];

/// What a hat's dynamics may differ in: Kirby's and Jigglypuff's hats take their bone's matrix
/// in the display pass (`ftKb_UnkMtxFunc0`, `ftPr_Init_UnkMtxFunc0`), and their dynamic bones
/// swing from it in logic (`Fighter_procDynamics`), so once a drawn hat's matrix differs the
/// swing does too, from then on (docs/engine.md, state that follows the phase but not
/// gameplay). Only the joints in a hat's tree and their dynamics links.
const HAT_DYNAMICS: &[&str] = &[
    ".objs.jobjs.pool.slots[].rotate.x",
    ".objs.jobjs.pool.slots[].rotate.y",
    ".objs.jobjs.pool.slots[].rotate.z",
    ".fighter_dynamics.slots[].desc.joint_pos.x",
    ".fighter_dynamics.slots[].desc.joint_pos.y",
    ".fighter_dynamics.slots[].desc.joint_pos.z",
    ".fighter_dynamics.slots[].desc.spin_axis.x",
    ".fighter_dynamics.slots[].desc.spin_axis.y",
    ".fighter_dynamics.slots[].desc.spin_axis.z",
    ".fighter_dynamics.slots[].desc.spin",
];

/// The joints of Kirby's and Jigglypuff's hats: each hat's model (`u`'s joint at 0x10 for
/// both, `ftKb_FighterVars::hat.jobj` and `ftPurin_FighterVars`'), with every joint under it.
fn hat_joints(game: &Game) -> HashSet<u32> {
    use melee_sim::game::ft::FighterKind;
    let roots: Vec<JObjId> = game
        .fighters
        .iter()
        .filter(|(_, f)| f.kind == FighterKind::Kirby || f.kind == FighterKind::Purin)
        .filter_map(|(_, f)| f.u.jobj_at(0x10))
        .collect();
    let jobjs = &game.objs.jobjs.pool;
    jobjs
        .iter()
        .map(|(i, _)| i)
        .filter(|&i| {
            let mut j = Some(JObjId::new(i));
            while let Some(at) = j {
                if roots.contains(&at) {
                    return true;
                }
                j = jobjs[at.raw()].parent;
            }
            false
        })
        .collect()
}

/// The first index in a diff's path (`.objs.jobjs.pool.slots[187].rotate.x`: 187).
fn first_index(d: &Diff) -> Option<u32> {
    let path = d.path();
    let start = path.find('[')? + 1;
    let end = start + path[start..].find(']')?;
    path[start..end].parse().ok()
}

/// A diff's path with its indices left out (`.objs.jobjs.slots[].mtx`), so one field of every
/// object counts once.
fn unindexed(d: &Diff) -> String {
    let mut out = String::new();
    let mut depth = 0;
    for c in d.path().chars() {
        match c {
            '[' => {
                if depth == 0 {
                    out.push_str("[]");
                }
                depth += 1;
            }
            ']' => depth -= 1,
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
}

/// Whether a difference is in display-only state: a field of [`DISPLAY_ONLY`], or of
/// [`HAT_DYNAMICS`] in a hat's joint (`hats`) or its dynamics link.
fn display_only(game: &Game, hats: &HashSet<u32>, field: &str, d: &Diff) -> bool {
    if DISPLAY_ONLY.contains(&field) {
        return true;
    }
    if !HAT_DYNAMICS.contains(&field) {
        return false;
    }
    let Some(i) = first_index(d) else {
        return false;
    };
    if field.starts_with(".objs.jobjs") {
        hats.contains(&i)
    } else {
        game.fighter_dynamics.iter().any(|(slot, link)| {
            slot == i && link.desc.jobj.is_some_and(|j| hats.contains(&j.raw()))
        })
    }
}

/// The shapes drawn while a fighter's render callback runs (a fighter's own trees, not its
/// magnifier bubble's).
fn fighter_shapes(game: &Game, draws: &[Draw]) -> usize {
    let mut fighter = false;
    let mut n = 0;
    for d in draws {
        match d {
            Draw::Rendering(g) => {
                fighter = g.is_some_and(|g| game.fighters.iter().any(|(_, f)| f.gobj == Some(g)));
            }
            Draw::MagnifierErase(_) => fighter = false,
            Draw::Shape { .. } if fighter => n += 1,
            _ => {}
        }
    }
    n
}

/// A field that differed: on which tick first, on how many, and the first difference.
struct Seen {
    first: u32,
    ticks: u32,
    example: String,
}

/// What playing one replay both ways found.
struct Played {
    ticks: u32,
    /// Frames on which the toggle drew a fighter more.
    drew_more: u32,
    /// Every field that differed, by its path without indices.
    fields: BTreeMap<String, Seen>,
}

/// Plays `path` with the toggle off and on, comparing every tick; fails on a difference in a
/// tick's output or its mixed sound, and on one in the state outside [`DISPLAY_ONLY`] unless
/// `report`.
fn play(disc: &Disc, path: &str, report: bool) -> Played {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("{path}: {e}"));
    let start = |on: bool| {
        let replay = Replay::parse(&bytes).expect("a replay");
        let settings =
            melee_sim::game::vs_match::Settings::from_replay(&melee_slippi::start(&replay))
                .expect("its settings");
        let mut s = Session::begin(disc, &settings, Some(replay), false).expect("the match");
        s.game_mut().cosmetic.draw_offscreen_fighters = on;
        s
    };
    let (mut off, mut on) = (start(false), start(true));
    let none = [PadStatus::default(); 4];
    let mut played = Played {
        ticks: 0,
        drew_more: 0,
        fields: BTreeMap::new(),
    };
    let mut diffs = Vec::new();
    for tick in 0.. {
        let want = off.tick(none);
        let got = on.tick(none);
        if let Some(d) = got.events.state_diff(&want.events) {
            panic!("{path}: tick {tick}'s events differ with the toggle on at {d}");
        }
        assert!(
            got.pads.state_diff(&want.pads).is_none() && got.ended == want.ended,
            "{path}: tick {tick}'s output differs with the toggle on"
        );
        let (a, b) = (
            off.sound.as_ref().expect("sound"),
            on.sound.as_ref().expect("sound"),
        );
        assert!(
            a.samples() == b.samples(),
            "{path}: tick {tick}'s mixed sound differs with the toggle on"
        );
        if fighter_shapes(on.game(), &got.draws) > fighter_shapes(off.game(), &want.draws) {
            played.drew_more += 1;
        }
        diffs.clear();
        on.game().state_diffs(off.game(), &mut diffs);
        let hats = if diffs.is_empty() {
            HashSet::new()
        } else {
            hat_joints(on.game())
        };
        let mut counted = Vec::new();
        for d in &diffs {
            let field = unindexed(d);
            if !report && !display_only(on.game(), &hats, &field, d) {
                panic!("{path}: the state after tick {tick} differs with the toggle on at game{d}");
            }
            if !counted.contains(&field) {
                let seen = played.fields.entry(field.clone()).or_insert(Seen {
                    first: tick,
                    ticks: 0,
                    example: d.to_string(),
                });
                seen.ticks += 1;
                counted.push(field);
            }
        }
        played.ticks = tick + 1;
        let ended = got.ended;
        off.recycle(want);
        on.recycle(got);
        if ended {
            break;
        }
    }
    eprintln!(
        "{path}: {} ticks, {} frames drew a fighter more; fields that differed (first tick, \
         ticks, first difference):",
        played.ticks, played.drew_more
    );
    for (field, s) in &played.fields {
        eprintln!("  game{field}: {}, {}, game{}", s.first, s.ticks, s.example);
    }
    played
}

#[test]
fn drawing_offscreen_fighters_changes_no_gameplay() {
    crate::on_game_stack(|| {
        let Some(disc) = disc() else { return };
        let fp = match std::env::var("COSMETIC_TEST_FP").as_deref() {
            Ok("slippi") => melee_sim::gekko_fp::FpMode::Slippi,
            _ => melee_sim::gekko_fp::FpMode::Hardware,
        };
        melee_sim::gekko_fp::set_fp_mode(fp);
        let report = std::env::var_os("COSMETIC_TEST_REPORT").is_some();
        let replays: Vec<String> = match std::env::var_os("COSMETIC_TEST_REPLAYS") {
            Some(list) => std::env::split_paths(&list)
                .map(|p| p.to_string_lossy().into_owned())
                .collect(),
            None => vec![REPLAY.to_owned()],
        };
        for path in &replays {
            let played = play(&disc, path, report);
            assert!(
                played.drew_more > 0,
                "{path}: the toggle drew no fighter the game left out"
            );
        }
    });
}

/// What drawing a run with the presentation's toggles found.
#[derive(Debug, Default)]
struct Presented {
    ticks: u32,
    /// Ticks with a frame, those whose game camera shook, and those that drew a stock row.
    frames: u32,
    shaking: u32,
    rows: u32,
    /// The first runs of ticks the camera shook (first and last tick), for frames by eye.
    quakes: Vec<(u32, u32)>,
    /// Frames that drew a player's tag placed through a camera that shook (the pass
    /// before's), and the first ticks of their runs, for frames by eye.
    tags_moved: u32,
    tag_quakes: Vec<u32>,
    /// Tags drawn after a pass drawn, and how far the farthest sat from where that pass's
    /// game camera puts its point (`melee_render::cosmetic::screen`), in pixels.
    tags_checked: u32,
    tag_error: f32,
    /// Of those, the tags placed through a camera that shook, checked drawn where its still
    /// camera puts their point.
    tags_unshaken: u32,
}

/// Three frame builders over a run's draws: as the game is, without the screen shake, and with
/// PAL stock icons. Made anew as a session's match takes over from the menus or hands back, as
/// the player's are (`handoff`).
struct Builders {
    plain: melee_render::frame::Frames,
    unshaken: melee_render::frame::Frames,
    pal: melee_render::frame::Frames,
    live: Option<bool>,
    /// The last pass drawn (`SceneLoop::frames_drawn`) and whether its game camera shook,
    /// and whether its frame drew a tag no screen shake moved.
    last: Option<(u32, bool)>,
    last_moved: bool,
}

impl Builders {
    fn new() -> Builders {
        let made = |shake: bool, pal: bool| {
            let mut f = melee_render::frame::Frames::new();
            f.hsd.no_screen_shake = shake;
            f.hsd.pal_stock_icons = pal;
            f
        };
        Builders {
            plain: made(false, false),
            unshaken: made(true, false),
            pal: made(false, true),
            live: None,
            last: None,
            last_moved: false,
        }
    }

    /// Draws tick `tick`'s frame three ways; fails unless no screen shake changes exactly the
    /// frames whose game camera shook or that draw a player's tag placed through a camera
    /// that shook (the pass before's), and PAL stock icons exactly those that draw a stock row.
    /// Every tag drawn must sit where the pass before's camera puts its point.
    fn draw(&mut self, s: &Session, draws: &[Draw], tick: u32, seen: &mut Presented) {
        use melee_render::cosmetic::{Unshake, pal_stock_row, screen, tag_fix, tag_point};
        use melee_sim::game::state::UserData;
        let live = s.in_live_match();
        if self.live != Some(live) {
            *self = Builders::new();
            self.live = Some(live);
            for f in [&mut self.plain, &mut self.unshaken, &mut self.pal] {
                f.space.load_dol(&s.dol);
            }
        }
        if draws.is_empty() {
            return;
        }
        let (game, data) = (s.game(), s.data());
        let plain = self.plain.frame(game, data, draws);
        let unshaken = self.unshaken.frame(game, data, draws);
        let pal = self.pal.frame(game, data, draws);
        let cameras = &game.objs.display.cameras;
        let shook = draws.iter().any(|d| {
            matches!(d, Draw::Camera(c, i)
                if Unshake::of(game, *c, &cameras[usize::from(*i)].view_mtx).is_some())
        });
        // A shape of a stock row drawn (a row whose icons are all hidden draws none).
        let mut row = false;
        let rows = draws.iter().any(|d| {
            match d {
                Draw::Rendering(g) => row = g.is_some_and(|g| pal_stock_row(game, g).is_some()),
                Draw::Shape { .. } => return row,
                _ => {}
            }
            false
        });
        // The players' tags drawn (a tag's marker's shapes; a hidden marker draws none).
        let slot_of = |g: melee_sim::hsd::gobj::GObjId| match game.world.gobj(g).user_data {
            Some(UserData::NameTagSlot(s)) => Some((g, s)),
            _ => None,
        };
        let (mut tag, mut tags) = (None, Vec::new());
        for d in draws {
            match d {
                Draw::Rendering(g) => tag = g.and_then(slot_of),
                Draw::Shape { .. } => {
                    if let Some(t) = tag.take() {
                        tags.push(t);
                    }
                }
                _ => {}
            }
        }
        let pass = game.scene.frames_drawn;
        let shook_before = self
            .last
            .is_some_and(|(p, s)| s && p.wrapping_add(1) == pass);
        self.last = Some((pass, shook));
        let tags_moved = shook_before && !tags.is_empty();
        assert_eq!(
            unshaken != plain,
            shook || tags_moved,
            "tick {tick}: no screen shake changed the frame ({}), the camera shook ({shook}), \
             a tag drawn placed through a shaken camera ({tags_moved})",
            unshaken != plain
        );
        if let Some(before) = self.unshaken.hsd.pass_cameras.before(game) {
            for &(g, slot) in &tags {
                let Some(melee_sim::game::state::Obj::JObj(j)) = game.world.gobj(g).obj else {
                    continue;
                };
                // Where the tag is (the marker's root at the screen position's x and minus its
                // y); one off the screen (a fighter flying into the background, star KO) only
                // shows nothing.
                let t = game.objs.jobjs[j].translate;
                let (x, y) = (t.x, -t.y);
                if !(0.0..=640.0).contains(&x) || !(0.0..=480.0).contains(&y) {
                    continue;
                }
                let v = &before.view;
                let p = tag_point(game, data, slot).expect("a tagged fighter");
                // A fighter off the stage's plane (flying at the screen, star KO): its tag is
                // placed from a position a tick older than where its tick started (measured
                // over the benchmark match's star KO, ticks 9,599 to 9,648), and the shift
                // there is of a point a few units off, at the top of the screen or past it.
                if p.z.abs() > 1.0 {
                    continue;
                }
                let at = screen(v, &v.view_mtx, p).expect("a perspective camera");
                let e = (at[0] - x).hypot(at[1] - y);
                assert!(
                    e <= 0.01,
                    "tick {tick}: slot {slot}'s tag at ({x}, {y}), its point through the pass \
                     before's camera at {at:?}"
                );
                // Without the shake, it's drawn where that camera still puts the point.
                if let Some(u) = before.unshake {
                    let passes = &self.unshaken.hsd.pass_cameras;
                    let fix = tag_fix(game, data, passes, g).expect("a moved tag");
                    let drawn = fix.transform(t);
                    let still = screen(v, &u.camera(&v.view_mtx), p).expect("perspective");
                    let e = (still[0] - drawn.x).hypot(still[1] + drawn.y);
                    assert!(
                        e <= 0.01,
                        "tick {tick}: slot {slot}'s tag drawn at ({}, {}), its point through \
                         the pass before's still camera at {still:?}",
                        drawn.x,
                        -drawn.y
                    );
                    seen.tags_unshaken += 1;
                }
                seen.tags_checked += 1;
                seen.tag_error = seen.tag_error.max(e);
            }
        }
        if tags_moved {
            if !self.last_moved && seen.tag_quakes.len() < 12 {
                seen.tag_quakes.push(tick);
            }
            seen.tags_moved += 1;
        }
        self.last_moved = tags_moved;
        assert_eq!(
            pal != plain,
            rows,
            "tick {tick}: PAL stock icons changed the frame ({}), a stock row drew ({rows})",
            pal != plain
        );
        seen.frames += 1;
        seen.shaking += u32::from(shook);
        if shook {
            let runs = seen.quakes.len();
            match seen.quakes.last_mut() {
                Some((_, last)) if *last + 1 == tick => *last = tick,
                _ if runs < 12 => seen.quakes.push((tick, tick)),
                _ => {}
            }
        }
        seen.rows += u32::from(rows);
    }
}

/// Plays `off` and `on` side by side for at most `ticks` ticks, `on` drawn with no screen shake
/// and with PAL stock icons ([`Builders`]); fails on any difference between them: in a tick's
/// output, its mixed sound or the state after it.
fn presented(mut off: Session, mut on: Session, ticks: u32, what: &str) -> Presented {
    let none = [PadStatus::default(); 4];
    let mut builders = Builders::new();
    let mut seen = Presented::default();
    for tick in 0..ticks {
        let want = off.tick(none);
        let got = on.tick(none);
        if let Some(d) = got.state_diff(&want) {
            panic!("{what}: tick {tick}'s output differs with the toggles on at frame{d}");
        }
        let (a, b) = (
            off.sound.as_ref().expect("sound"),
            on.sound.as_ref().expect("sound"),
        );
        assert!(
            a.samples() == b.samples(),
            "{what}: tick {tick}'s mixed sound differs with the toggles on"
        );
        builders.draw(&on, &got.draws, tick, &mut seen);
        if let Some(d) = on.game().state_diff(off.game()) {
            panic!("{what}: the state after tick {tick} differs with the toggles on at game{d}");
        }
        seen.ticks = tick + 1;
        let ended = on.ended;
        off.recycle(want);
        on.recycle(got);
        if ended {
            break;
        }
    }
    eprintln!("{what}: {seen:?}");
    seen
}

/// No screen shake and PAL stock icons change no gameplay: a replay and a session from power-on
/// play the same drawn with both on, and each changes only the frames it should. The benchmark
/// match's big hits shake the camera, and its HUD has two rows of stocks. Skips without
/// `SSBM_DISC` (the session without `SSBM_RS_LOCAL`).
#[test]
fn presentation_toggles_change_no_gameplay() {
    crate::on_game_stack(|| {
        let Some(disc) = disc() else { return };
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Hardware);
        let bytes = std::fs::read(REPLAY).expect("the benchmark replay");
        let start = || {
            let replay = Replay::parse(&bytes).expect("a replay");
            let settings =
                melee_sim::game::vs_match::Settings::from_replay(&melee_slippi::start(&replay))
                    .expect("its settings");
            Session::begin(&disc, &settings, Some(replay), false).expect("the match")
        };
        // `COSMETIC_TEST_REPLAYS` plays those replays instead (and no session), as above.
        if let Some(list) = std::env::var_os("COSMETIC_TEST_REPLAYS") {
            if std::env::var("COSMETIC_TEST_FP").as_deref() == Ok("slippi") {
                melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Slippi);
            }
            for path in std::env::split_paths(&list) {
                let bytes = std::fs::read(&path).expect("the replay");
                let start = || {
                    let replay = Replay::parse(&bytes).expect("a replay");
                    let settings = melee_sim::game::vs_match::Settings::from_replay(
                        &melee_slippi::start(&replay),
                    )
                    .expect("its settings");
                    Session::begin(&disc, &settings, Some(replay), false).expect("the match")
                };
                presented(start(), start(), u32::MAX, &path.to_string_lossy());
            }
            return;
        }
        let seen = presented(start(), start(), u32::MAX, REPLAY);
        assert!(seen.shaking > 0, "{seen:?}: the camera never shook");
        assert!(
            seen.tags_moved > 0 && seen.tags_unshaken > 0,
            "{seen:?}: no tag drawn while the camera shook"
        );
        assert!(seen.rows > seen.frames / 2, "{seen:?}: few stock rows drew");
        let Some((disc, path)) = crate::live_tests::pause_fd() else {
            melee_local_data::skip!("the session skipped: no ruleset sessions");
            return;
        };
        let mut args = crate::parse_args_from(Vec::new()).expect("the defaults");
        args.disc = disc;
        args.mute = true;
        args.bench = Some(0);
        let seen = presented(
            crate::live_tests::powered_on(&args, &path),
            crate::live_tests::powered_on(&args, &path),
            3100,
            "pause-fd",
        );
        assert!(
            seen.rows > 0,
            "{seen:?}: the session's match drew no stock row"
        );
    });
}

/// Presentation-only rollback camera smoothing eases the rendered camera toward a corrected
/// post-rollback pose across subsequent frames without modifying a single bit of simulation
/// state. Skips without `SSBM_DISC`.
#[test]
fn rollback_camera_smooths_jump_without_touching_simulation() {
    use melee_sim::game::roster;
    use melee_sim::game::vs_match::{Player, Settings};
    crate::on_game_stack(|| {
        let Some(disc) = disc() else { return };
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Hardware);
        let player = |key: &str, port: u8| Player {
            character: roster::character(key).expect("ported").vs_kind(),
            costume: 0,
            port,
            kind: 0,
            cpu_level: 0,
            team: port,
        };
        let players = [player("fox", 0), player("marth", 1)];
        let stage = roster::stage("fd").expect("ported").vs_kind();
        let settings = Settings::vs(stage, &players, 4, 8);
        let mut s_smooth = Session::begin(&disc, &settings, None, false).expect("smooth session");
        let mut s_raw = Session::begin(&disc, &settings, None, false).expect("raw session");
        let mut frames_smooth = melee_render::frame::Frames::new();
        let mut frames_raw = melee_render::frame::Frames::new();
        frames_smooth.space.load_dol(&s_smooth.dol);
        frames_raw.space.load_dol(&s_raw.dol);

        // Advance past match start countdown, then run Fox right so the camera pans noticeably.
        let mut snap = None;
        let mut pre_eye = None;
        for tick in 0..320u32 {
            let mut pads = [PadStatus::default(); 4];
            if tick >= 220 {
                pads[0].stick_x = 127;
            }
            let fs = s_smooth.tick(pads);
            let fr = s_raw.tick(pads);
            let _ = frames_smooth.frame(s_smooth.game(), s_smooth.data(), &fs.draws);
            let _ = frames_raw.frame(s_raw.game(), s_raw.data(), &fr.draws);
            if tick == 240 {
                snap = Some(s_smooth.run.clone());
            }
            if tick == 319 {
                pre_eye = frames_smooth
                    .hsd
                    .rollback_camera
                    .last_drawn()
                    .map(|(e, _, _)| e);
            }
            s_smooth.recycle(fs);
            s_raw.recycle(fr);
        }
        let pre_eye = pre_eye.expect("pre-rollback displayed eye");

        // Restore tick 240 on both sessions (simulating a rollback to an earlier camera pose),
        // arming rollback camera smoothing on `frames_smooth` only.
        let snap = snap.expect("snapshot");
        s_smooth.run = snap.clone();
        s_raw.run = snap;
        frames_smooth.notify_rollback();
        assert!(frames_smooth.rollback_camera_active());

        let dist = |a: melee_sim::vec::Vec3, b: melee_sim::vec::Vec3| {
            ((a.x - b.x).powi(2) + (a.y - b.y).powi(2) + (a.z - b.z).powi(2)).sqrt()
        };
        let mut saw_eased_frame = false;
        let mut settled = false;
        for _ in 0..90u32 {
            let pads = [PadStatus::default(); 4];
            let fs = s_smooth.tick(pads);
            let fr = s_raw.tick(pads);
            let _ = frames_smooth.frame(s_smooth.game(), s_smooth.data(), &fs.draws);
            let _ = frames_raw.frame(s_raw.game(), s_raw.data(), &fr.draws);
            if let Some(d) = s_smooth.game().state_diff(s_raw.game()) {
                panic!("rollback camera smoothing altered simulation state at game{d}");
            }
            if !saw_eased_frame && frames_smooth.rollback_camera_active() {
                let sm_eye = frames_smooth
                    .hsd
                    .rollback_camera
                    .last_drawn()
                    .expect("smooth eye")
                    .0;
                let rw_eye = frames_raw
                    .hsd
                    .rollback_camera
                    .last_drawn()
                    .expect("raw eye")
                    .0;
                let d_smooth = dist(sm_eye, pre_eye);
                let d_raw = dist(rw_eye, pre_eye);
                assert!(
                    d_raw > 1.0 && d_smooth < d_raw,
                    "smoothed camera should bridge the rollback jump ({d_smooth} vs {d_raw})"
                );
                saw_eased_frame = true;
            }
            if saw_eased_frame && !frames_smooth.rollback_camera_active() {
                settled = true;
                s_smooth.recycle(fs);
                s_raw.recycle(fr);
                break;
            }
            s_smooth.recycle(fs);
            s_raw.recycle(fr);
        }
        assert!(saw_eased_frame, "expected rollback camera easing to engage");
        assert!(settled, "expected rollback camera easing to settle cleanly");
    });
}

/// Slippi's four presentation-only optional codes (`lagless_fod`, `center_align_2p_hud`,
/// `flash_red_lcancel_ports`, and `friendly_indicators`) read simulation state and never write
/// it: a match played with all four active matches a plain run bit for bit (`StateEq`, tick
/// output, and mixed audio), while `center_align_2p_hud` alters the rendered frame stream and
/// `friendly_indicators` projects `YOU` over port 0. Skips without `SSBM_DISC`.
#[test]
fn slippi_optional_presentation_codes_change_no_gameplay() {
    crate::on_game_stack(|| {
        let Some(disc) = disc() else { return };
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Hardware);
        let bytes = std::fs::read(REPLAY).expect("the benchmark replay");
        let start = || {
            let replay = Replay::parse(&bytes).expect("a replay");
            let settings =
                melee_sim::game::vs_match::Settings::from_replay(&melee_slippi::start(&replay))
                    .expect("its settings");
            Session::begin(&disc, &settings, Some(replay), false).expect("the match")
        };
        let mut off = start();
        let mut on = start();
        let mut plain_frames = melee_render::frame::Frames::new();
        let mut opt_frames = melee_render::frame::Frames::new();
        plain_frames.space.load_dol(&off.dol);
        opt_frames.space.load_dol(&on.dol);
        opt_frames.hsd.lagless_fod = true;
        opt_frames.hsd.center_align_2p_hud = true;
        opt_frames.hsd.flash_red_lcancel_ports = 1 << 0;

        let none = [PadStatus::default(); 4];
        let mut center_changed = 0u32;
        let mut saw_you = 0u32;
        for tick in 0..400u32 {
            let want = off.tick(none);
            let got = on.tick(none);
            if let Some(d) = got.state_diff(&want) {
                panic!("slippi optional codes: tick {tick} output differs at frame{d}");
            }
            assert!(
                off.sound.as_ref().expect("sound").samples()
                    == on.sound.as_ref().expect("sound").samples(),
                "slippi optional codes: tick {tick} mixed sound differs"
            );
            let a = plain_frames.frame(off.game(), off.data(), &want.draws);
            let b = opt_frames.frame(on.game(), on.data(), &got.draws);
            if a != b {
                center_changed += 1;
            }
            let inds = melee_render::cosmetic::friendly_indicators(
                on.game(),
                on.data(),
                &opt_frames.hsd.pass_cameras,
                0,
                None,
            );
            if inds
                .iter()
                .any(|i| i.kind == melee_render::cosmetic::FriendlyKind::You)
            {
                saw_you += 1;
            }
            if let Some(d) = on.game().state_diff(off.game()) {
                panic!("slippi optional codes: tick {tick} state differs at game{d}");
            }
            let ended = on.ended;
            off.recycle(want);
            on.recycle(got);
            if ended {
                break;
            }
        }
        assert!(
            center_changed > 0,
            "expected center_align_2p_hud to alter rendered 2P frames"
        );
        assert!(
            saw_you > 0,
            "expected friendly_indicators to project YOU for port 0"
        );
    });
}

/// Presentation-only `Hsd::freeze_fd_background` suppresses Final Destination's cycling
/// background pieces and fog in `melee-render` without altering a single bit of simulation state
/// (`StateEq`), tick output, RNG, rumble, or mixed audio (avoiding the RNG divergence in Slippi's
/// `FreezeFDSlippi.asm`). Skips without `SSBM_DISC`.
#[test]
fn freeze_fd_background_changes_no_gameplay() {
    crate::on_game_stack(|| {
        let Some(disc) = disc() else { return };
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Hardware);
        let bytes = std::fs::read(REPLAY).expect("the benchmark replay");
        let start = || {
            let replay = Replay::parse(&bytes).expect("a replay");
            let mut settings =
                melee_sim::game::vs_match::Settings::from_replay(&melee_slippi::start(&replay))
                    .expect("its settings");
            settings.rules = melee_sim::game::ruleset::Rules::slippi_online();
            Session::begin(&disc, &settings, Some(replay), false).expect("the match")
        };
        let mut off = start();
        let mut on = start();
        let mut plain_frames = melee_render::frame::Frames::new();
        let mut frozen_frames = melee_render::frame::Frames::new();
        plain_frames.space.load_dol(&off.dol);
        frozen_frames.space.load_dol(&on.dol);
        frozen_frames.hsd.freeze_fd_background = true;

        let none = [PadStatus::default(); 4];
        let mut rendered_diffs = 0u32;
        for tick in 0..400u32 {
            let want = off.tick(none);
            let got = on.tick(none);
            if let Some(d) = got.state_diff(&want) {
                panic!("freeze_fd_background: tick {tick} output differs at frame{d}");
            }
            assert!(
                off.sound.as_ref().expect("sound").samples()
                    == on.sound.as_ref().expect("sound").samples(),
                "freeze_fd_background: tick {tick} mixed sound differs"
            );
            let a = plain_frames.frame(off.game(), off.data(), &want.draws);
            let b = frozen_frames.frame(on.game(), on.data(), &got.draws);
            if a != b {
                rendered_diffs += 1;
            }
            if let Some(d) = on.game().state_diff(off.game()) {
                panic!("freeze_fd_background: tick {tick} state differs at game{d}");
            }
            let ended = on.ended;
            off.recycle(want);
            on.recycle(got);
            if ended {
                break;
            }
        }
        assert!(
            rendered_diffs > 0,
            "expected freeze_fd_background to change rendered FD frames"
        );
    });
}
