//! The recorder (`melee_sim::game::record`) only reads, and what it records plays back: a match
//! of the player's own, with scripted controllers, plays the same with the recorder on as off
//! (every tick's state, as the sync test compares it, and output), and its recording, played
//! back as a replay (`Settings::from_replay`, as the player plays one), records the same events
//! again, frame for frame. Skips without `SSBM_DISC`.

use melee_data::disc::Disc;
use melee_sim::game::gm::Unlocks;
use melee_sim::game::gm::vs_mode::GamePrefs;
use melee_sim::game::record::{self, Setup};
use melee_sim::game::roster;
use melee_sim::game::state::Rules;
use melee_sim::game::vs_match::{Player, Settings};
use melee_sim::input::pad::PadStatus;
use melee_sim::state_eq::StateEq;
use melee_slippi::Replay;
use melee_slippi::replay::event;

use crate::Session;
use crate::predict_tests::disc;
use melee_sim::game::gm::GameScene;

/// Fox against Marth on Final Destination, a one-minute timed match: the recording ends with
/// the time's game end.
pub(crate) fn settings() -> Settings {
    settings_on("fd")
}

/// [`settings`] on the stage `key` names.
fn settings_on(key: &str) -> Settings {
    let player = |key: &str, port: u8| Player {
        character: roster::character(key).expect("ported").vs_kind(),
        costume: 0,
        port,
        kind: 0,
        cpu_level: 0,
        team: port,
    };
    let stage = roster::stage(key).expect("ported").vs_kind();
    let mut s = Settings::vs(stage, &[player("fox", 0), player("marth", 1)], 0, 1);
    s.seed = 0x1234_5678;
    s
}

/// Each port's stick and buttons change every few ticks: running, turning, jabs, jumps,
/// shields and smashes; with `pause`, port 1 pauses for a second.
pub(crate) fn pads(tick: u32, pause: bool) -> [PadStatus; 4] {
    let mut p = [PadStatus::default(); 4];
    for (port, pad) in p.iter_mut().enumerate().take(2) {
        let phase = tick / (11 + 4 * port as u32);
        pad.stick_x = [0, 90, 90, -90, 0, -60, 30][(phase % 7) as usize];
        pad.stick_y = [0, 0, -80, 0, 70, 0][(phase % 6) as usize];
        if phase % 7 == 3 && tick % 4 < 2 {
            pad.button |= 0x0100;
        }
        if phase % 5 == 2 && tick % 9 < 3 {
            pad.button |= 0x0800;
        }
        if phase % 11 == 6 {
            pad.trigger_right = 200;
            pad.button |= 0x0020;
        }
        if phase % 13 == 9 {
            pad.substick_x = if port == 0 { 100 } else { -100 };
        }
    }
    if pause && (tick == 1500 || tick == 1560) {
        p[0].button |= 0x1000;
    }
    p
}

fn start(d: &Disc, s: &Settings, replay: Option<Replay>) -> Session {
    Session::begin(d, s, replay, false).expect("the match starts")
}

/// The recorder only reads: a match under the Slippi ruleset's rules (the only ruleset the
/// player saves replays under), a pause included, plays the same with it on as off.
#[test]
fn recording_changes_nothing() {
    crate::on_game_stack(|| {
        let Some(disc) = disc() else { return };
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Slippi);
        let plain = Settings {
            rules: Rules::slippi_online(),
            ..settings()
        };
        let recording = Settings {
            rules: Rules::slippi_online(),
            record: Some(Setup::slippi()),
            ..settings()
        };
        let (mut a, mut b) = (start(&disc, &plain, None), start(&disc, &recording, None));
        for tick in 0..2400 {
            let (want, got) = (a.tick(pads(tick, true)), b.tick(pads(tick, true)));
            if let Some(d) = got.state_diff(&want) {
                panic!("tick {tick}'s output differs with the recorder on at frame{d}");
            }
            if let Some(d) = b.game().state_diff(a.game()) {
                panic!("the state after tick {tick} differs with the recorder on at game{d}");
            }
            let ended = got.ended;
            a.recycle(want);
            b.recycle(got);
            if ended {
                break;
            }
        }
        assert!(a.game().recorder.is_none());
        let r = b.game().recorder.as_ref().expect("the recorder");
        assert!(
            r.last_frame().is_some_and(|f| f > 2000),
            "{:?}",
            r.last_frame()
        );
    });
}

/// Plays `session` until its recording has its game end (or `limit` ticks), and returns the
/// `.slp` file.
fn play(session: &mut Session, limit: u32, pads: impl Fn(u32) -> [PadStatus; 4]) -> Vec<u8> {
    for tick in 0..limit {
        let f = session.tick(pads(tick));
        let ended = f.ended;
        session.recycle(f);
        let r = session.game().recorder.as_ref().expect("the recorder");
        if ended || r.ended() {
            break;
        }
    }
    let r = session.game().recorder.as_ref().expect("the recorder");
    assert!(r.ended(), "the match didn't end in {limit} ticks");
    melee_slippi::write::recording(r, std::time::UNIX_EPOCH)
}

/// Saves `s`'s match's recording as the player saves its replays (`recording::Recording`), and
/// plays it back as the player plays a replay, recording it again: the two recordings, and the
/// settings it played back with. `out` names a variable that keeps a copy of the first, for
/// Slippi's tools to read. `compress`: saved as a `.slpz`, as Compress replays saves it.
fn record_and_play_back(
    disc: &Disc,
    s: &Settings,
    out: &str,
    compress: bool,
) -> (Replay, Replay, Settings) {
    save_and_play_back(disc, s, out, compress, &|t| pads(t, false))
}

/// [`record_and_play_back`] with the controllers `pads` gives each tick, saved as a `.slp`.
pub(crate) fn record_and_play_back_with(
    disc: &Disc,
    s: &Settings,
    out: &str,
    pads: &dyn Fn(u32) -> [PadStatus; 4],
) -> (Replay, Replay, Settings) {
    save_and_play_back(disc, s, out, false, pads)
}

/// [`record_and_play_back`] with the controllers `pads` gives each tick, compressed or not.
fn save_and_play_back(
    disc: &Disc,
    s: &Settings,
    out: &str,
    compress: bool,
    pads: &dyn Fn(u32) -> [PadStatus; 4],
) -> (Replay, Replay, Settings) {
    // Without a pause: playback doesn't pause, so the frame starts' scene frame counts, which
    // count paused frames, would differ after one. The recording goes to a folder of its own.
    let dir =
        std::env::temp_dir().join(format!("melee-hd-record-test-{out}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let to = crate::recording::Recording::new(dir.to_str(), compress);
    let mut session = start(disc, s, None);
    let made = play(&mut session, 6000, pads);
    to.save(session.game().recorder.as_ref().expect("the recorder"))
        .expect("the replay saved");
    drop(session);
    let saved: Vec<_> = std::fs::read_dir(&dir)
        .expect("the replays folder")
        .map(|e| e.expect("an entry").path())
        .collect();
    assert_eq!(saved.len(), 1, "{saved:?}");
    let name = saved[0].file_name().unwrap().to_string_lossy().into_owned();
    let ext = if compress { ".slpz" } else { ".slp" };
    assert!(name.starts_with("Game_") && name.ends_with(ext), "{name}");
    let file = std::fs::read(&saved[0]).expect("the saved replay");
    assert_eq!(melee_slippi::slpz::is_slpz(&file), compress, "{name}");
    // Played back from the file as saved, compressed or not; compared uncompressed.
    let original = Replay::parse(&file).expect("the recording parses");
    let first = melee_slippi::slpz::slp(&file)
        .expect("it reads")
        .into_owned();
    if compress {
        assert_eq!(melee_slippi::slpz::compress(&first), Ok(file.clone()));
    }
    std::fs::remove_dir_all(&dir).expect("the folder goes");
    if let Some(out) = std::env::var_os(out) {
        std::fs::write(out, &file).expect("the copy written");
    }
    assert_eq!(
        melee_slippi::replay::raw_events(&first).unwrap(),
        melee_slippi::replay::raw_events(&made).unwrap()
    );
    assert_eq!(original.version, record::VERSION);
    assert!(original.game_ended);
    // Played back as the player plays a replay: at a drive's pace, and without the allocator
    // model, which the match of the player's own ran without (it gives the motion state's
    // first word, which holds a GObj in some states, its address).
    let mut again = Settings::from_replay(&melee_slippi::start(&original)).expect("its settings");
    again.disc = s.disc;
    again.heap = None;
    again.record = Some(melee_slippi::write::setup(&original));
    let second = play(
        &mut start(disc, &again, Some(original.clone())),
        6000,
        |_| [PadStatus::default(); 4],
    );
    let ours = Replay::parse(&second).expect("the second recording parses");
    // The game start differs only in the scene: the VS mode's match, against playback's.
    let start_of = |r: &Replay| {
        r.events
            .iter()
            .find(|e| e.command == event::GAME_START)
            .expect("a game start")
            .payload
            .clone()
    };
    let (a, b) = (start_of(&original), start_of(&ours));
    let differ: Vec<usize> = (0..a.len()).filter(|&i| a[i] != b[i]).collect();
    assert_eq!(differ, [0x1A2, 0x1A3], "the game starts differ");
    assert_eq!((a[0x1A2], a[0x1A3]), (2, 2));
    assert_eq!((b[0x1A2], b[0x1A3]), (1, 14));
    // Every other event, in order, but the pre-frame updates' physical buttons and triggers:
    // playback injects the processed inputs, and the controllers it polls are at rest (as
    // `ssbm_slippi::compare` leaves them out).
    let frames = |r: &Replay| {
        r.events
            .iter()
            .filter(|e| e.command != event::GAME_START)
            .map(|e| {
                let mut e = e.clone();
                if e.command == event::PRE_FRAME {
                    e.payload[0x30..0x3A].fill(0);
                }
                e
            })
            .collect::<Vec<_>>()
    };
    let (a, b) = (frames(&original), frames(&ours));
    if let Some(i) = (0..a.len().min(b.len())).find(|&i| a[i] != b[i]) {
        let (x, y) = (&a[i].payload, &b[i].payload);
        let at = (0..x.len().min(y.len())).find(|&j| x[j] != y[j]);
        panic!(
            "event {i} (command {:#04X}, frame {}) differs at payload offset {at:#x?}: {:02X?} against {:02X?}",
            a[i].command,
            i32::from_be_bytes(x[0..4].try_into().unwrap()),
            at.map(|j| &x[j..(j + 4).min(x.len())]),
            at.map(|j| &y[j..(j + 4).min(y.len())])
        );
    }
    assert_eq!(a.len(), b.len(), "the recordings have different lengths");
    let frames_seen = original.frames.len();
    assert!(frames_seen > 2000, "{frames_seen} frames");
    (original, ours, again)
}

/// A Vanilla match's recording plays back, with the unlocks it read, which its metadata
/// carries: a save with nothing unlocked, not Slippi's everything (`RECORD_TEST_OUT=FILE` keeps
/// a copy). The player saves no Vanilla replays since 2026-11-19, but the recorder still writes
/// them for the oracle (`record::Setup::vanilla`), and the player still plays the ones it saved
/// before, with their unlocks: this is the check of both.
#[test]
fn a_recording_plays_back() {
    crate::on_game_stack(|| {
        let Some(disc) = disc() else { return };
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Hardware);
        let unlocks = Unlocks {
            language: melee_sim::game::gm::LANG_US,
            ..Unlocks::default()
        };
        let s = Settings {
            record: Some(Setup::vanilla()),
            unlocks,
            ..settings()
        };
        let (original, ours, again) = record_and_play_back(&disc, &s, "RECORD_TEST_OUT", false);
        assert_eq!(original.unlocks, Some(unlocks));
        assert_eq!(again.unlocks, unlocks);
        assert_eq!(ours.unlocks, Some(unlocks));
        assert!(original.gecko_codes.is_empty());
    });
}

/// A match under the Slippi ruleset records Slippi 3.19.1's code list as melee-hd runs it, which
/// playback reads as the rules the match ran, and its recording plays back in Slippi's float
/// mode, recording the same again; its metadata has no unlocks, which playback's codes give
/// (`RECORD_TEST_SLIPPI_OUT=FILE` keeps a copy).
#[test]
fn a_slippi_recording_plays_back() {
    crate::on_game_stack(|| {
        let Some(disc) = disc() else { return };
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Slippi);
        let s = Settings {
            record: Some(Setup::slippi()),
            rules: Rules::slippi_online(),
            ..settings()
        };
        let (original, ours, again) =
            record_and_play_back(&disc, &s, "RECORD_TEST_SLIPPI_OUT", false);
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Hardware);
        assert_eq!(original.gecko_codes, record::ruleset_codes());
        assert_eq!(ours.gecko_codes, original.gecko_codes);
        assert_eq!(again.rules, Rules::slippi_online());
        assert_eq!(original.unlocks, None);
        assert_eq!(again.unlocks, Unlocks::slippi());
        assert_eq!(original.ucf_toggles, [1; 8]);
    });
}

/// With Compress replays on, the Slippi ruleset's recording is saved as a `.slpz` (the slpz
/// tool's bytes for the `.slp` it holds), and plays back from it as from its `.slp`, recording
/// the same again (milestone 7's task 14).
#[test]
fn a_compressed_recording_plays_back() {
    crate::on_game_stack(|| {
        let Some(disc) = disc() else { return };
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Slippi);
        let s = Settings {
            record: Some(Setup::slippi()),
            rules: Rules::slippi_online(),
            ..settings()
        };
        let (original, ours, again) = record_and_play_back(&disc, &s, "RECORD_TEST_SLPZ_OUT", true);
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Hardware);
        assert_eq!(original.gecko_codes, record::ruleset_codes());
        assert_eq!(ours.gecko_codes, original.gecko_codes);
        assert_eq!(again.rules, Rules::slippi_online());
    });
}

/// An items-on match's recording carries its item settings where Slippi's game start has them
/// (the game info block's item frequency and item kinds, which Slippi's spec and parsers read
/// at 0x10 and 0x28 of the event: `itemSpawnBehavior` and `enabledItems`), as the VS menus set
/// them; an items-off match's says off (-1). Under the Slippi ruleset, whose matches the player
/// saves.
#[test]
fn a_recording_carries_the_item_settings() {
    crate::on_game_stack(|| {
        let Some(disc) = disc() else { return };
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Slippi);
        let base = settings();
        let stage = base.start.rules.stkind;
        let players = [base.start.players[0].ckind, base.start.players[1].ckind];
        let players: Vec<Player> = (players.iter().enumerate())
            .map(|(i, &c)| Player {
                character: c.raw() as u8,
                costume: 0,
                port: i as u8,
                kind: 0,
                cpu_level: 0,
                team: i as u8,
            })
            .collect();
        for prefs in [
            GamePrefs::items(3, |k| k == 0x06 || k == 0x22),
            GamePrefs::items_off(),
        ] {
            let s = Settings {
                seed: base.seed,
                rules: Rules::slippi_online(),
                record: Some(Setup::slippi()),
                ..Settings::vs_items(stage.raw(), &players, 0, 1, &prefs)
            };
            let mut session = start(&disc, &s, None);
            for tick in 0..30 {
                let f = session.tick(pads(tick, false));
                session.recycle(f);
            }
            let r = session.game().recorder.as_ref().expect("the recorder");
            let file = melee_slippi::write::recording(r, std::time::UNIX_EPOCH);
            let replay = Replay::parse(&file).expect("the recording parses");
            let info = melee_slippi::start(&replay).info;
            let rules = &s.start.rules;
            assert_eq!(info[0xB] as i8, rules.item_freq);
            assert_eq!(info[0x20..0x28], rules.item_switch.to_be_bytes());
            let payload = &(replay.events.iter())
                .find(|e| e.command == event::GAME_START)
                .expect("a game start")
                .payload;
            // The payload follows the command byte.
            let behavior = payload[0x10 - 1] as i8;
            let enabled =
                (payload[0x28 - 1..0x2D - 1].iter()).fold(0u64, |m, &b| m << 8 | u64::from(b));
            assert_eq!(behavior, if prefs.item_freq == 0xFF { -1 } else { 3 });
            assert_eq!(enabled, rules.item_switch & ((1 << 40) - 1));
            if prefs.item_freq != 0xFF {
                let kinds: Vec<u32> = (0..35).filter(|k| enabled >> k & 1 != 0).collect();
                assert_eq!(
                    kinds,
                    [0, 1, 2, 3, 6, 0x22],
                    "the containers and the switch's kinds"
                );
            }
        }
    });
}

/// Loads a disc file for a match's start, as the player's `Session::begin` does.
fn loader(disc: &Disc) -> impl FnMut(&str) -> melee_sim::game::vs_match::DiscFile + '_ {
    |name: &str| melee_sim::game::vs_match::DiscFile {
        entrynum: disc
            .entrynum(name)
            .unwrap_or_else(|e| panic!("{name}: {e}")),
        bytes: disc
            .read_file(name)
            .unwrap_or_else(|e| panic!("{name}: {e}")),
    }
}

/// The game as a live match's playback must hold it, `live` with what only playback's
/// replay frames or a live match's polls set taken from `play` (the named list of
/// `docs/slippi-ruleset.md`, "Each match from playback's heap"): playback's bookkeeping of
/// the replay's frames (`Game::playback`'s last frame read, the device's answers and the
/// live flag; the frame count is compared), playback's sound log (its sound codes, which a live
/// match runs none of, as Slippi Dolphin's offline live play doesn't: `Playback::sound_codes`),
/// the pad library's queue and statuses with its playback flag (a replay's controllers are at
/// rest and its inputs go straight to the fighters), the button maps evaluated from those
/// statuses, and the recorder (presentation output).
fn as_played_back(
    live: &melee_sim::game::state::Game,
    play: &melee_sim::game::state::Game,
) -> melee_sim::game::state::Game {
    let mut g = live.clone();
    if let (Some(l), Some(p)) = (g.playback.as_mut(), play.playback.as_ref()) {
        l.frame.clone_from(&p.frame);
        l.answers.clone_from(&p.answers);
        l.live = p.live;
        l.sounds = p.sounds;
    }
    g.pads.playback = play.pads.playback;
    g.pads.lib.clone_from(&play.pads.lib);
    g.pads.master = play.pads.master;
    g.pads.copy = play.pads.copy;
    g.pads.game = play.pads.game;
    g.controller_map.clone_from(&play.controller_map);
    g.recorder = None;
    g
}

/// [`pads`] with port 1's pause, in which it zooms the pause camera all the way in (Y) and
/// turns it (the stick), so the pause's view leaves port 2 off screen.
fn paused_pads(read: u32) -> [PadStatus; 4] {
    let mut p = pads(read, true);
    if (1501..1560).contains(&read) {
        p = [PadStatus::default(); 4];
        if read < 1530 {
            p[0].button = 0x0800;
        } else if read < 1550 {
            p[0].stick_x = 100;
        }
    }
    p
}

/// Plays a live match of the Slippi ruleset (`Settings::live`, built from the game start
/// `record::live_start` takes from a state as the menus leave it) with scripted controllers,
/// each poll the pad alarm takes the script's next read (with `pause`, [`paused_pads`]), going on
/// from the console's timeline and audio `at` when given, its archives numbered in the second
/// (`live::Timeline`, as a session's VS scene's entry leaves it); calls `each` after every
/// tick (and its display pass, when due) and returns the `.slp` it recorded.
fn play_live(
    disc: &Disc,
    settings: &Settings,
    pause: bool,
    at: Option<(
        &melee_sim::game::live::Timeline,
        &melee_data::archive::Archives,
    )>,
    mut each: impl FnMut(&mut melee_sim::game::vs_match::Match, bool),
) -> Vec<u8> {
    let mut m = melee_sim::game::vs_match::Match::start(settings, &mut loader(disc));
    if let Some((at, theirs)) = at {
        m.game.go_on_from(at.clone(), theirs, &mut m.data);
    }
    let mut read = 0u32;
    for _ in 0..10000 {
        let (f, render) = m.step_live_tick(&mut || {
            read += 1;
            if pause {
                paused_pads(read - 1)
            } else {
                pads(read - 1, false)
            }
        });
        if render {
            m.render();
        }
        each(&mut m, render);
        let ended = f.ended;
        m.recycle(f);
        if ended {
            break;
        }
    }
    let r = m.game.recorder.as_ref().expect("the recorder");
    assert!(r.ended(), "the live match didn't end");
    melee_slippi::write::recording(r, std::time::UNIX_EPOCH)
}

/// [`settings`]' match as a live match of the Slippi ruleset started from VS mode's menus
/// (scene 2.2), recording itself: the game start it's built from and its settings.
fn live_settings() -> (melee_sim::game::vs_match::ReplayStart, Settings) {
    live_settings_on("fd")
}

/// [`live_settings`] on the stage `key` names.
fn live_settings_on(key: &str) -> (melee_sim::game::vs_match::ReplayStart, Settings) {
    live_settings_from(&settings_on(key))
}

/// [`live_settings`] for the match `s` starts.
fn live_settings_from(s: &Settings) -> (melee_sim::game::vs_match::ReplayStart, Settings) {
    let mut g = melee_sim::game::state::Game {
        rules: Rules::slippi_online(),
        ..Default::default()
    };
    g.gm.unlocks = melee_sim::game::gm::Unlocks::slippi();
    g.objs.rng.seed = s.seed;
    g.machine.routing.curr_mode = melee_sim::game::gm::GameMode::Vs.id();
    g.machine.routing.curr_state_id = 2;
    let (start, setup) = record::live_start(&g, &s.start);
    let mut live = Settings::live(&start).expect("the ruleset's codes");
    live.disc = melee_sim::audio::clock::DiscSpeed::Drive;
    live.record = Some(setup);
    // Playback's camera followed, as the oracle runs a live match (the player doesn't:
    // [`the_players_live_match_counts_camera_reads_after_a_pause_only`]).
    live.follow_playback_camera = true;
    (start, live)
}

/// The Slippi ruleset's live match equals melee-hd's playback of its own `.slp` tick by tick,
/// the whole state but [`as_played_back`]'s named list and playback's first frame's settling
/// (`Fighter_procInput+0x3CC`): it is built from its game start as playback builds a replay's
/// (`docs/slippi-ruleset.md`, design call 3), and like Slippi Dolphin's live play it doesn't
/// settle (Sarah, 2026-11-16: "if slippi differs between live play and playback, so too should
/// we in the same way"). So it equals its playback played without the settling
/// (`Playback::no_settling`) every tick, and its playback as Slippi's runs it, the settling in,
/// differs from the first tick (the camera snapped where the live match's eases) with the same
/// gameplay every tick on this stage (`docs/slippi-bugs.md`, "Playback settles each fighter on
/// the first frame, which live play doesn't"). Nor does it run playback's sound codes, which
/// Slippi Dolphin's offline live play doesn't: its sound log stays empty while playback's logs
/// (named). With no console to hand it one, its audio here is the one its construction made,
/// playback's, so the voices and handles compare; a session's live match plays on the console's
/// audio instead ([`a_live_match_on_the_consoles_timeline_plays_back_the_same`], and
/// `melee-oracle session`). The game start it's built from is the one playback reads from its
/// recording (`melee_slippi::start`), field for field, and the recording's scene is the menus'
/// (here VS mode's match, 2.2), not playback's 14.1.
#[test]
fn a_live_match_equals_its_playback() {
    crate::on_game_stack(|| {
        let Some(disc) = disc() else { return };
        let (start, live) = live_settings();
        live_equals_playback(&disc, &start, &live, false);
    });
}

/// A live Slo-Mo Melee match equals its playback as [`a_live_match_equals_its_playback`]'s
/// does, but for what Slippi's playback codes' sound log does to a slowed game's sounds: each
/// tick whose game clock isn't due ends on the frame before, which the log takes for that frame
/// played again, and stops every sound the frame started (`playback::SoundLog`,
/// `docs/engine.md`). The live match runs none of those codes, as Slippi Dolphin's offline
/// live play doesn't (`Playback::sound_codes`), so its sounds play on; its playback's audio
/// (the driver's voices, named here with the sound log) cuts them, and only there. Nothing else
/// differs: the game's speed is in the game start (`StartMeleeData`'s `game_speed`, set by the
/// mode's entry), which playback rebuilds, so the match is a live match since 2026-11-18
/// (`live::rebuild_refusal`; Sarah: Slo-Mo Melee saves a `.slp`).
#[test]
fn a_slow_mo_live_match_equals_its_playback() {
    crate::on_game_stack(|| {
        use melee_sim::game::gm::vs_mode::{GameRules, Special};
        let Some(disc) = disc() else { return };
        let base = settings();
        let players: Vec<Player> = (base.start.players[..2].iter().enumerate())
            .map(|(i, p)| Player {
                character: p.ckind.raw() as u8,
                costume: 0,
                port: i as u8,
                kind: 0,
                cpu_level: 0,
                team: i as u8,
            })
            .collect();
        let mut slowed = Settings::vs_special(
            base.start.rules.stkind.raw(),
            &players,
            &GameRules::vs(0, 1),
            &GamePrefs::items_off(),
            Some(Special::SlowMo),
        );
        slowed.seed = base.seed;
        assert_eq!(slowed.start.rules.game_speed, 0.5, "Slo-Mo Melee's speed");
        let (start, live) = live_settings_from(&slowed);
        live_equals_playback(&disc, &start, &live, true);
    });
}

/// [`a_live_match_equals_its_playback`]'s check of the live match `live`, built from `start`;
/// `slowed` names the audio, whose sounds playback's sound log cuts in a slowed game, and holds
/// that it did cut some.
fn live_equals_playback(
    disc: &Disc,
    start: &melee_sim::game::vs_match::ReplayStart,
    live: &Settings,
    slowed: bool,
) {
    melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Slippi);
    let file = play_live(disc, live, false, None, |_, _| {});
    let replay = Replay::parse(&file).expect("the recording parses");
    let back = melee_slippi::start(&replay);
    assert_eq!(back.info, start.info);
    assert_eq!(back.seed, start.seed);
    assert_eq!(back.nametags, start.nametags);
    assert_eq!(back.codes, start.codes);
    assert_eq!(back.response, start.response);
    assert_eq!(back.unlocks, None);
    let payload = &(replay.events.iter())
        .find(|e| e.command == event::GAME_START)
        .expect("a game start")
        .payload;
    assert_eq!((payload[0x1A2], payload[0x1A3]), (2, 2), "the menus' scene");
    // Played back as the player plays its recordings: without the allocator model, which
    // the live match ran without too (design call 8).
    let mut again = Settings::from_replay(&back).expect("its settings");
    again.disc = live.disc;
    again.follow_playback_camera = live.follow_playback_camera;
    assert_eq!(live.heap, None, "the live match ran the allocator model");
    again.heap = None;
    let mut unsettled = melee_sim::game::vs_match::Match::start(&again, &mut loader(disc));
    (unsettled.game.playback.as_mut())
        .expect("a replay's match")
        .no_settling = true;
    let mut settled = melee_sim::game::vs_match::Match::start(&again, &mut loader(disc));
    let (mut ticks, mut parted, mut logged, mut cut) = (0, Vec::new(), false, 0);
    // The last frame whose camera differs from the settled playback's, and the last the live
    // match followed playback's camera.
    let (mut camera_apart, mut followed_to, mut followed_from) = (None, None, None);
    play_live(disc, live, false, None, |m, render| {
        // The live match runs no sound code: its sound log stays as it was made.
        assert_eq!(
            (m.game.playback.as_ref()).expect("a live match").sounds,
            melee_sim::game::playback::SoundLog::default(),
            "tick {ticks} of the live match logged a sound"
        );
        for (play, settles) in [(&mut unsettled, false), (&mut settled, true)] {
            let (f, played) = play.step_replay_tick(&mut melee_slippi::Device(&replay));
            assert_eq!(render, played, "tick {ticks}'s display pass");
            if played {
                play.render();
            }
            play.recycle(f);
            let mut ours = as_played_back(&m.game, &play.game);
            (ours.playback.as_mut()).expect("a live match").no_settling = !settles;
            if slowed {
                // The sounds playback's sound log cut.
                if !settles && ours.audio.state_diff(&play.game.audio).is_some() {
                    cut += 1;
                }
                ours.audio.clone_from(&play.game.audio);
                // And the handles the fighters and items keep of the sounds they play: with
                // voices freed otherwise, the driver hands out others.
                let ids: Vec<u32> = ours.fighters.iter().map(|(i, _)| i).collect();
                for i in ids {
                    let (p, f) = (&play.game.fighters[i], &mut ours.fighters[i]);
                    (
                        f.voice_handle,
                        f.sound_handle_2,
                        f.sound_handle_3,
                        f.sound_handle_4,
                    ) = (
                        p.voice_handle,
                        p.sound_handle_2,
                        p.sound_handle_3,
                        p.sound_handle_4,
                    );
                    (
                        f.sound_handle_5,
                        f.sound_handle_6,
                        f.track_handle,
                        f.sfx_handle,
                    ) = (
                        p.sound_handle_5,
                        p.sound_handle_6,
                        p.track_handle,
                        p.sfx_handle,
                    );
                }
                let ids: Vec<u32> = ours.items.iter().map(|(i, _)| i).collect();
                for i in ids {
                    let (p, it) = (&play.game.items[i], &mut ours.items[i]);
                    (it.sfx_loop_1, it.sfx_loop_2) = (p.sfx_loop_1, p.sfx_loop_2);
                }
                let c = &play.game.crowd;
                (ours.crowd.cheer_handle, ours.crowd.chant_handle) =
                    (c.cheer_handle, c.chant_handle);
            }
            if !settles {
                if let Some(d) = ours.state_diff(&play.game) {
                    panic!(
                        "tick {ticks} of the live match differs from its playback without the settling at game{d}"
                    );
                }
            } else {
                if ours.state_diff(&play.game).is_some() {
                    parted.push(ticks);
                }
                let view = |g: &melee_sim::game::state::Game| {
                    let c = g.camera.raw_parts().cam;
                    format!("{:?} {:?}", c.transform, c.transform_copy)
                };
                let frame = (m.game.playback.as_ref()).map(|p| p.frame_index);
                if view(&m.game) != view(&play.game) {
                    camera_apart = frame;
                }
                // Playback's camera as the live match follows it (its own once they've met)
                // is the settled playback's, every tick.
                assert_eq!(
                    camera_course(&m.game, true),
                    camera_course(&play.game, false),
                    "tick {ticks}: playback's camera as followed, and as it plays back"
                );
                if m.game.follows_playback_camera() {
                    assert!(
                        followed_to.is_none_or(|f| frame == Some(f + 1) || frame == Some(f)),
                        "tick {ticks}: followed again after the cameras met"
                    );
                    followed_to = frame;
                    followed_from.get_or_insert(ticks);
                }
                logged |= (play.game.playback.as_ref()).expect("a replay").sounds
                    != melee_sim::game::playback::SoundLog::default();
                assert_eq!(
                    gameplay(&m.game),
                    gameplay(&play.game),
                    "tick {ticks} of the live match plays back otherwise"
                );
            }
        }
        ticks += 1;
    });
    melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Hardware);
    assert!(ticks > 3600, "{ticks} ticks");
    // The settling parts playback from the live match at its first frame (the first tick; a
    // slowed game's second, its first tick's game clock not due).
    let first = if slowed { 1 } else { 0 };
    assert_eq!(parted.first(), Some(&first), "playback didn't settle");
    // Playback logs its sounds (the names above leave the log out).
    assert!(logged, "playback logged no sound");
    // Playback's settled camera is followed from the first tick until it meets the live
    // match's, and then dropped.
    let apart = camera_apart.expect("the settling snapped no camera");
    let followed_to = followed_to.expect("playback's camera wasn't followed");
    eprintln!("the camera apart from playback's to frame {apart}, followed to frame {followed_to}");
    assert_eq!(
        followed_from,
        Some(first),
        "playback's camera not followed from the tick it settles"
    );
    assert!(
        apart <= followed_to,
        "apart at {apart}, followed to {followed_to}"
    );
    // In a slowed game the log cuts sounds the live match plays.
    assert_eq!(
        cut > 0,
        slowed,
        "{cut} ticks whose audio playback's log changed"
    );
    eprintln!("{ticks} ticks, the audio apart in {cut}");
}

/// What a camera update moves of the game camera and its framed boxes (`camera::Course`,
/// `camera::Eased`) as `g` holds it; with `followed`, playback's followed camera's while `g`
/// follows one (`camera::CameraState::followed`).
fn camera_course(g: &melee_sim::game::state::Game, followed: bool) -> String {
    camera_course_shaken(g, followed, true)
}

/// [`camera_course`], without the quake's shake and offset unless `shake`
/// (`live::DisplayPhase::shake`).
fn camera_course_shaken(g: &melee_sim::game::state::Game, followed: bool, shake: bool) -> String {
    use melee_sim::game::camera::{Course, Eased};
    let c = g.camera.raw_parts();
    let theirs = c.followed.filter(|_| followed);
    let mut course = theirs.cloned().unwrap_or_else(|| Course::of(c.cam));
    if !shake {
        course.translation = Default::default();
        course.quake_offset = Default::default();
    }
    let mut boxes = Vec::new();
    let mut cur = c.boxes.last;
    while let Some(b) = cur {
        let x = &c.boxes.boxes[b.0 as usize];
        boxes.push(match theirs {
            Some(_) => c.boxes.followed[b.0 as usize].clone(),
            None => Eased::of(x),
        });
        cur = x.prev;
    }
    format!("{course:?} {boxes:?}")
}

/// Playback's camera followed beside a live match's (`camera::CameraState::followed`, design
/// call 9; Sarah, 2026-11-18: "prefer to compute if it isn't a big cost"): playback's first
/// frame snaps its camera where a live match's eases, so from the first tick playback's camera is
/// followed, and dropped once the two meet. On Corneria, whose city part under the camera the
/// Great Fox reads every tick, each read meanwhile is also made through playback's camera and
/// counted only where the part differs; after the cameras meet, nothing is counted.
#[test]
fn a_live_match_follows_playbacks_camera_until_they_meet() {
    crate::on_game_stack(|| {
        let Some(disc) = disc() else { return };
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Slippi);
        let (_, live) = live_settings_on("corneria");
        let (mut ticks, mut met, mut at_met, mut last) = (0u32, None, 0, 0);
        play_live(&disc, &live, false, None, |m, _| {
            let d = &m.game.display_phase;
            assert!(!d.paused && !d.lost, "unpaused, off course");
            let frame = m.game.playback.as_ref().expect("a live match").frame_index;
            let following = m.game.follows_playback_camera();
            if ticks == 0 {
                assert!(
                    following,
                    "playback's camera not followed from the first tick"
                );
            }
            match (following, met) {
                (false, None) => {
                    met = Some(frame);
                    at_met = d.differing;
                }
                (true, Some(f)) => panic!("frame {frame}: followed again after meeting at {f}"),
                _ => {}
            }
            last = d.differing;
            ticks += 1;
        });
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Hardware);
        let met = met.expect("the cameras never met");
        eprintln!(
            "{ticks} ticks; the cameras met at frame {met}, {at_met} reads counted by then, {last} at the end"
        );
        assert_eq!(last, at_met, "reads counted after the cameras met");
    });
}

/// A paused live match records what Slippi Dolphin's recording codes record of a paused match,
/// and its playback (which never pauses: its controllers are at rest) records it again but for
/// two things the pause leaves, as Slippi's own replays of paused matches do
/// (`docs/slippi-ruleset.md`, "A pause"): from the first frame after the pause, the frame starts'
/// scene frame count, which counted the paused ticks; and on the frames after the pause until
/// the camera's ease back brings them into view, the off-screen mark (`x221F_b0`, the post-frame
/// update's fifth flag byte's 0x80) of the fighters the pause camera's last view left off screen,
/// set in the live match by the display pass and clear in playback. Nothing else differs.
#[test]
fn a_paused_live_match_records_the_pause_as_slippi_does() {
    crate::on_game_stack(|| {
        let Some(disc) = disc() else { return };
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Slippi);
        let (_, live) = live_settings();
        let (mut paused, mut marked) = (0u32, Vec::new());
        let file = play_live(&disc, &live, true, None, |m, _| {
            if m.game.camera.mode() == melee_sim::game::camera::PAUSE {
                paused += 1;
                // The marks the pause camera's view leaves when the pause ends.
                marked = (m.game.fighters.iter())
                    .map(|(_, f)| f.off_screen)
                    .collect::<Vec<_>>();
            }
        });
        assert!(paused > 30, "{paused} paused ticks");
        assert!(
            marked.contains(&true),
            "the pause's view marked no one off screen"
        );
        let original = Replay::parse(&file).expect("the recording parses");
        let mut again = Settings::from_replay(&melee_slippi::start(&original)).expect("settings");
        again.disc = live.disc;
        again.heap = None;
        again.record = Some(melee_slippi::write::setup(&original));
        let mut play = melee_sim::game::vs_match::Match::start(&again, &mut loader(&disc));
        for _ in 0..8000 {
            let (f, render) = play.step_replay_tick(&mut melee_slippi::Device(&original));
            if render {
                play.render();
            }
            play.recycle(f);
            assert_ne!(
                play.game.camera.mode(),
                melee_sim::game::camera::PAUSE,
                "playback paused"
            );
            if play.game.recorder.as_ref().is_some_and(|r| r.ended()) {
                break;
            }
        }
        let r = play.game.recorder.as_ref().expect("the recorder");
        assert!(r.ended(), "the playback didn't end");
        let ours = Replay::parse(&melee_slippi::write::recording(r, std::time::UNIX_EPOCH))
            .expect("the second recording parses");
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Hardware);
        // As `record_and_play_back` compares: the game start but its scene, and the pre-frame
        // updates without the physical buttons and triggers.
        let events = |r: &Replay| {
            (r.events.iter())
                .filter(|e| e.command != event::GAME_START)
                .map(|e| {
                    let mut e = e.clone();
                    if e.command == event::PRE_FRAME {
                        e.payload[0x30..0x3A].fill(0);
                    }
                    e
                })
                .collect::<Vec<_>>()
        };
        let (a, b) = (events(&original), events(&ours));
        assert_eq!(a.len(), b.len(), "the recordings have different lengths");
        let frame = |p: &[u8]| i32::from_be_bytes(p[0..4].try_into().unwrap());
        let (mut counts, mut marks) = (Vec::new(), Vec::new());
        for (x, y) in a.iter().zip(&b) {
            assert_eq!(x.command, y.command);
            if x.payload == y.payload {
                continue;
            }
            let (p, q) = (&x.payload, &y.payload);
            let differ: Vec<usize> = (0..p.len()).filter(|&i| p[i] != q[i]).collect();
            match x.command {
                // The scene frame count (payload 8 to 11), the paused ticks ahead.
                event::FRAME_START if differ.iter().all(|i| (8..12).contains(i)) => {
                    let count = |p: &[u8]| u32::from_be_bytes(p[8..12].try_into().unwrap());
                    assert_eq!(count(p), count(q) + paused, "frame {}'s count", frame(p));
                    counts.push(frame(p));
                }
                // The fifth flag byte's off-screen mark: set live, clear in playback.
                event::POST_FRAME if differ == [0x29] && p[0x29] == q[0x29] | 0x80 => {
                    assert!(
                        marked[p[4] as usize],
                        "port {} wasn't marked in the pause",
                        p[4]
                    );
                    marks.push((frame(p), p[4]));
                }
                c => panic!(
                    "command {c:#04X} on frame {} differs at {differ:x?}: {p:02X?} against {q:02X?}",
                    frame(p)
                ),
            }
        }
        // The counts differ from the pause's first frame to the end, and the marks only on
        // frames after it, in one run from it.
        let first = *counts.first().expect("no frame start counts the pause");
        let last = (a.iter().rev())
            .find(|e| e.command == event::FRAME_START)
            .map(|e| frame(&e.payload))
            .expect("a frame start");
        assert_eq!(counts, (first..=last).collect::<Vec<_>>());
        assert!(!marks.is_empty(), "no mark left by the pause");
        assert_eq!(marks[0].0, first, "{marks:?}");
        let mut frames: Vec<i32> = marks.iter().map(|m| m.0).collect();
        frames.dedup();
        // The camera eases back from the pause's view over several frames (nine here).
        assert!(frames.len() > 1, "{marks:?}");
        assert_eq!(
            frames,
            (first..first + frames.len() as i32).collect::<Vec<_>>()
        );
    });
}

/// A pause on a stage whose logic reads the camera's view (Onett's cars here) takes the camera
/// off the course its playback's, which never pauses, takes (`live::DisplayPhase::paused`):
/// from the pause to the match's end the live match's camera is never again the one its
/// playback (without the first frame's settling) has, frame for frame, only a little off (the
/// pause camera's interest depth and field of view not eased back exactly). From the pause on,
/// playback's camera is followed beside the live match's (`camera::CameraState::followed`),
/// and is its playback's every frame to the end, so each read through the view after it is
/// decided through playback's camera too, a different outcome noted. Gameplay stays the same in
/// playback here.
#[test]
fn a_paused_live_match_follows_playbacks_camera() {
    crate::on_game_stack(|| {
        let Some(disc) = disc() else { return };
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Slippi);
        let (_, live) = live_settings_on("onett");
        type Snap = (String, String, (u32, Vec<(u32, u32, i32, u32)>));
        let snap = |g: &melee_sim::game::state::Game| -> Snap {
            let t = &g.camera.raw_parts().cam.transform;
            (
                format!("{:?} {:?} {}", t.position, t.interest, t.fov),
                camera_course(g, true),
                gameplay(g),
            )
        };
        let frame = |m: &melee_sim::game::vs_match::Match| {
            m.game.recorder.as_ref().and_then(|r| r.last_frame())
        };
        // Frame by frame: the camera and gameplay; the frame the pause took the camera off
        // course, and the reads noted before it and at the end.
        let mut ours = std::collections::BTreeMap::new();
        let (mut off, mut before, mut noted) = (None, 0, 0);
        let file = play_live(&disc, &live, true, None, |m, _| {
            let Some(f) = frame(m) else { return };
            ours.entry(f).or_insert_with(|| snap(&m.game));
            let d = &m.game.display_phase;
            if d.paused && off.is_none() {
                assert_eq!(m.game.camera.mode(), melee_sim::game::camera::PAUSE);
                off = Some(f);
                before = d.differing;
            }
            noted = d.differing;
        });
        let paused = Replay::parse(&file).expect("the recording parses");
        let mut unpaused = 0;
        play_live(&disc, &live, false, None, |m, _| {
            assert!(!m.game.display_phase.paused, "unpaused, off course");
            unpaused = m.game.display_phase.differing;
        });
        let off = off.expect("the pause took the camera off course");
        eprintln!(
            "off course from frame {off}: {before} reads noted before, {noted} at the end; {unpaused} unpaused"
        );
        let mut again = Settings::from_replay(&melee_slippi::start(&paused)).expect("its settings");
        again.disc = live.disc;
        let mut play = melee_sim::game::vs_match::Match::start(&again, &mut loader(&disc));
        (play.game.playback.as_mut())
            .expect("a replay's match")
            .no_settling = true;
        let mut theirs = std::collections::BTreeMap::new();
        for _ in 0..8000 {
            let (f, render) = play.step_replay_tick(&mut melee_slippi::Device(&paused));
            if render {
                play.render();
            }
            let ended = f.ended;
            play.recycle(f);
            let i = play.game.playback.as_ref().expect("playback").frame_index;
            theirs.entry(i).or_insert_with(|| snap(&play.game));
            if ended {
                break;
            }
        }
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Hardware);
        let (mut compared, mut camera) = (0, Vec::new());
        for (f, (cam, followed, play)) in &ours {
            let Some((their_cam, their_course, their_play)) = theirs.get(f) else {
                continue;
            };
            compared += 1;
            assert_eq!(play, their_play, "frame {f}'s gameplay in playback");
            if cam != their_cam {
                camera.push(*f);
            }
            // From the pause on, playback's camera as the live match follows it is its
            // playback's (this one without the first frame's settling, which has stopped
            // following its own by then and never pauses).
            if *f > off {
                assert_eq!(
                    followed, their_course,
                    "frame {f}: playback's camera as followed"
                );
            }
        }
        let last = *ours.keys().next_back().expect("a frame");
        assert!(compared > 3000, "{compared} frames compared");
        // The camera leaves playback's at the pause and never comes back.
        let first = *camera.first().expect("the camera never left playback's");
        eprintln!("the camera differs from playback's from frame {first} to {last}");
        // The frame the pause came in, and the first frame after it.
        assert_eq!(
            first,
            off + 1,
            "the camera parted at {first}, the pause at {off}"
        );
        assert_eq!(
            camera,
            (first..=last).collect::<Vec<_>>(),
            "the camera's course"
        );
    });
}

/// A pause reaches the camera's other readers in the logic (`docs/engine.md`, "The camera's
/// readers after a pause"): playback's camera, which never pauses, is followed beside the live
/// match's from the pause on (and from the first frame's settling until the two meet), and is
/// its playback's (with the settling, as Slippi's playback runs it) every frame, so each read of
/// the camera (Corneria's city part under it, every tick) is also made through it. On Corneria
/// and on Mute City (whose passing cars run the looping quake), the pause camera here frames
/// as the standard camera (looking at no one, as `gm_EnablePlayerPauseCamera`'s -1 sets it
/// up), so each paused tick
/// also adds to the width average and counts the quakes down; the average, the counters and
/// the looping quake's model followed as playback's camera holds them (`live::PlaybackCamera`)
/// equal its playback's (with the first frame's settling, as Slippi's playback runs it) every
/// frame, and the match's own average doesn't from the pause on. Gameplay stays the same in
/// playback.
#[test]
fn a_paused_live_match_follows_playbacks_camera_readers() {
    crate::on_game_stack(|| {
        let Some(disc) = disc() else { return };
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Slippi);
        type Camera = (u32, u32, i16, [i32; 5], bool);
        let followed = |g: &melee_sim::game::state::Game| -> Camera {
            let p = &g.display_phase.playback;
            let model = p.quake_model;
            (
                p.width.to_bits(),
                p.width_sum.to_bits(),
                p.width_count,
                p.quake_frames,
                model,
            )
        };
        let held = |g: &melee_sim::game::state::Game| -> Camera {
            let c = g.camera.raw_parts().cam;
            let model = c.quake_gobj.is_some();
            (
                c.average_width.to_bits(),
                c.width_sum.to_bits(),
                c.width_samples,
                c.quake_frames_left,
                model,
            )
        };
        let frame = |m: &melee_sim::game::vs_match::Match| {
            m.game.recorder.as_ref().and_then(|r| r.last_frame())
        };
        for key in ["corneria", "mute-city"] {
            let (_, live) = live_settings_on(key);
            let mut unpaused = 0;
            play_live(&disc, &live, false, None, |m, _| {
                unpaused = m.game.display_phase.differing;
            });
            // Frame by frame: what's followed, the match's own, and gameplay.
            let mut ours = std::collections::BTreeMap::new();
            let (mut off, mut before, mut noted) = (None, 0, 0);
            let file = play_live(&disc, &live, true, None, |m, _| {
                let g = &mut m.game;
                if g.camera.mode() == melee_sim::game::camera::PAUSE {
                    // The pause camera looking at no one: the standard camera's update.
                    g.camera.raw_parts_mut().cam.pauser_slot = 11;
                }
                let Some(f) = frame(m) else { return };
                let g = &m.game;
                ours.entry(f).or_insert_with(|| {
                    let shake = g.display_phase.shake.is_none();
                    let course = camera_course_shaken(g, true, shake);
                    (followed(g), held(g), gameplay(g), (course, shake))
                });
                let d = &g.display_phase;
                if d.paused && off.is_none() {
                    off = Some(f);
                    before = d.differing;
                }
                noted = d.differing;
            });
            let off = off.expect("the pause took the camera off course");
            eprintln!(
                "{key}: off course from frame {off}: {before} reads noted before, {noted} at the end; {unpaused} unpaused"
            );
            let paused = Replay::parse(&file).expect("the recording parses");
            let mut again =
                Settings::from_replay(&melee_slippi::start(&paused)).expect("its settings");
            again.disc = live.disc;
            let mut play = melee_sim::game::vs_match::Match::start(&again, &mut loader(&disc));
            let mut theirs = std::collections::BTreeMap::new();
            for _ in 0..8000 {
                let (f, render) = play.step_replay_tick(&mut melee_slippi::Device(&paused));
                if render {
                    play.render();
                }
                let ended = f.ended;
                play.recycle(f);
                let i = play.game.playback.as_ref().expect("playback").frame_index;
                theirs.entry(i).or_insert_with(|| {
                    let g = &play.game;
                    let course = |shake| camera_course_shaken(g, false, shake);
                    (held(g), gameplay(g), [course(false), course(true)])
                });
                if ended {
                    break;
                }
            }
            let (mut compared, mut apart) = (0, Vec::new());
            let mut unshaken = 0;
            for (f, (follow, own, play, (course, shake))) in &ours {
                let Some((their_cam, their_play, their_course)) = theirs.get(f) else {
                    continue;
                };
                compared += 1;
                assert_eq!(play, their_play, "{key}: frame {f}'s gameplay in playback");
                // The camera playback's runs, as the live match follows it (its own where it
                // follows none): from the first frame's settling and from the pause; its shake
                // where a quake's model shook through the pause isn't known.
                unshaken += usize::from(!shake);
                assert_eq!(
                    course,
                    &their_course[usize::from(*shake)],
                    "{key}: frame {f}: playback's camera as followed, and as it plays back"
                );
                assert_eq!(
                    follow, their_cam,
                    "{key}: frame {f}: playback's camera as followed, and as it plays back"
                );
                if own.2 != their_cam.2 {
                    apart.push(*f);
                }
            }
            assert!(compared > 3000, "{key}: {compared} frames compared");
            eprintln!("{key}: playback's shake not known in {unshaken} frames");
            // The match's own count is never playback's: the settling's updates put
            // playback's ahead from the first frame, and the pause's put the match's ahead
            // from the pause.
            assert_eq!(
                apart.len(),
                compared,
                "{key}: the match's own width average"
            );
            let gap = |f: i32| {
                let (follow, own, _, _) = &ours[&f];
                i32::from(own.2) - i32::from(follow.2)
            };
            eprintln!(
                "{key}: the match's count {} from playback's before the pause, {} after",
                gap(off - 1),
                gap(off + 1)
            );
            assert!(gap(off + 1) > gap(off - 1), "{key}: the pause's updates");
        }
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Hardware);
    });
}

/// The player's live match runs no second camera (`Game::follow_playback_camera` off; Sarah,
/// 2026-11-18: the detector only at a negligible cost): on Corneria, whose city part under the
/// camera the Great Fox reads every tick, an unpaused live match follows nothing and counts
/// nothing, its first frames included; a paused one counts every read after the pause
/// (`live::DisplayPhase::lost`, the broad rule) and none before it.
#[test]
fn the_players_live_match_counts_camera_reads_after_a_pause_only() {
    crate::on_game_stack(|| {
        let Some(disc) = disc() else { return };
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Slippi);
        let (_, mut live) = live_settings_on("corneria");
        live.follow_playback_camera = false;
        let mut unpaused = 0;
        play_live(&disc, &live, false, None, |m, _| {
            let d = &m.game.display_phase;
            assert!(!m.game.follows_playback_camera() && !d.lost && !d.paused);
            unpaused = d.differing;
        });
        let (mut ticks, mut off, mut before, mut after, mut first) = (0, None, 0, 0, None);
        play_live(&disc, &live, true, None, |m, _| {
            assert!(!m.game.follows_playback_camera(), "a second camera");
            let d = &m.game.display_phase;
            if d.lost && off.is_none() {
                off = Some(m.game.scene.game_ticks);
                before = d.differing;
            }
            (after, first) = (d.differing, d.first);
            ticks += 1;
        });
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Hardware);
        let off = off.expect("the pause left the camera unfollowed");
        eprintln!(
            "unpaused: {unpaused} reads counted; paused at tick {off}: {before} counted before, {after} at the end of {ticks} ticks, first at {first:?}"
        );
        assert_eq!(unpaused, 0, "reads counted unpaused");
        assert_eq!(before, 0, "reads counted before the pause");
        assert!(after > 1000, "{after} reads counted after the pause");
        assert!(
            first >= Some(off),
            "counted from {first:?}, the pause at {off}"
        );
    });
}

/// A live match goes on from the console's timeline as the VS scene's loop starts
/// (`live::Timeline`, `docs/slippi-ruleset.md`, "The scene entry's stall"): its ticks take the
/// console's reads and render on the console's rounds, and its recording plays back with the
/// same gameplay every tick, though playback's timeline renders on its own rounds. Its sounds
/// play on the console's audio, handed over with the timeline (their handles counted on from the
/// console's driver's), where playback's play on its own: the handles never reach gameplay. The
/// console's timeline and audio here are another match's, 500 ticks on, so the doubled rounds
/// fall elsewhere.
#[test]
fn a_live_match_on_the_consoles_timeline_plays_back_the_same() {
    crate::on_game_stack(|| {
        let Some(disc) = disc() else { return };
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Slippi);
        let (_, live) = live_settings();
        let mut console = melee_sim::game::vs_match::Match::start(
            &Settings {
                record: None,
                ..live.clone()
            },
            &mut loader(&disc),
        );
        for _ in 0..500 {
            let (f, render) = console.step_live_tick(&mut || [PadStatus::default(); 4]);
            if render {
                console.render();
            }
            console.recycle(f);
        }
        let at = console.game.timeline();
        let theirs = console.data.clone();
        drop(console);
        let mut renders = Vec::new();
        let file = play_live(&disc, &live, false, Some((&at, &theirs)), |_, render| {
            renders.push(render)
        });
        let replay = Replay::parse(&file).expect("the recording parses");
        let mut again = Settings::from_replay(&melee_slippi::start(&replay)).expect("its settings");
        again.disc = live.disc;
        again.heap = None;
        let mut play = melee_sim::game::vs_match::Match::start(&again, &mut loader(&disc));
        // The console's driver counts its sounds' handles on (`(vidhigh << 7) | voice`), playback's from
        // its own boot.
        let counted = at.audio.driver.vidhigh;
        let (mut ticks, mut other_rounds, mut started) = (0, 0, 0);
        play_live(&disc, &live, false, Some((&at, &theirs)), |m, _| {
            let ours = m.game.audio.driver.vidhigh;
            assert!(
                ours >= counted,
                "tick {ticks}: the console's audio didn't go on"
            );
            assert_ne!(
                ours, play.game.audio.driver.vidhigh,
                "tick {ticks}: playback's audio"
            );
            started = ours - counted;
            let (f, played) = play.step_replay_tick(&mut melee_slippi::Device(&replay));
            if played {
                play.render();
            }
            play.recycle(f);
            other_rounds += usize::from(played != renders[ticks]);
            assert_eq!(
                gameplay(&m.game),
                gameplay(&play.game),
                "tick {ticks} of the live match plays back otherwise"
            );
            ticks += 1;
        });
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Hardware);
        assert!(ticks > 3600, "{ticks} ticks");
        assert!(
            other_rounds > 0,
            "the doubled rounds fall where playback's do"
        );
        assert!(
            started > 100,
            "{started} sounds started on the console's audio"
        );
    });
}

/// The player's console under the Slippi ruleset saves each live match's replay and no other
/// (`Platform::replay`, `docs/slippi-ruleset.md`'s design call 6): ssbm-rs's `matches-a`, played
/// through the player with Save replays on, runs five live matches and then, after a tie, a
/// Sudden Death in the menus' session, and leaves five replays, each a VS match from the menus
/// (scene 2.2) ended, recording the ruleset's code list, which playback reads as the rules the
/// match ran. Skips without `SSBM_DISC` and `SSBM_RS_LOCAL`.
#[test]
fn a_ruleset_session_saves_its_live_matches() {
    crate::on_game_stack(|| {
        let Some((disc, path)) = crate::live_tests::ruleset_session("m6s-match/matches-a.inputs")
        else {
            melee_local_data::skip!("skipped: no disc or no ruleset sessions");
            return;
        };
        let dir = std::env::temp_dir().join(format!("melee-hd-ruleset-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut args = crate::parse_args_from(Vec::new()).expect("the defaults");
        args.disc = disc;
        args.mute = true;
        args.bench = Some(0);
        args.replays = Some(dir.display().to_string());
        args.given.replays = true;
        let rec = melee_sim::game::inputs::Recording::read(&path).unwrap();
        let mut s = Session::power_on(&args, None, Some(rec), None).expect("the power-on");
        let none = [PadStatus::default(); 4];
        let (mut live, mut sudden_death) = (0, false);
        let mut was_live = false;
        while !s.ended {
            let f = s.tick(none);
            s.recycle(f);
            live += usize::from(s.in_live_match() && !was_live);
            was_live = s.in_live_match();
            sudden_death |= matches!(s.game().machine.phase,
                melee_sim::game::gm::machine::Phase::Scene { scene_mode, state, .. }
                    if melee_sim::game::gm::machine::scene_kind(Some((scene_mode, state)))
                        == Some(GameScene::SuddenDeath));
        }
        drop(s);
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Hardware);
        assert_eq!(live, 5, "live matches");
        assert!(sudden_death, "no Sudden Death");
        let mut saved: Vec<_> = std::fs::read_dir(&dir)
            .expect("the replays folder")
            .map(|e| e.expect("an entry").path())
            .collect();
        saved.sort();
        assert_eq!(saved.len(), 5, "{saved:?}");
        for p in &saved {
            let r = Replay::parse(&std::fs::read(p).unwrap()).expect("a replay");
            assert!(r.game_ended, "{}", p.display());
            let payload = &(r.events.iter())
                .find(|e| e.command == event::GAME_START)
                .expect("a game start")
                .payload;
            assert_eq!((payload[0x1A2], payload[0x1A3]), (2, 2), "{}", p.display());
            let s = Settings::from_replay(&melee_slippi::start(&r)).expect("its settings");
            assert_eq!(s.rules, Rules::slippi_online(), "{}", p.display());
            assert_eq!(r.unlocks, None);
        }
        std::fs::remove_dir_all(&dir).expect("the folder goes");
    });
}

/// Plays the recorded session `name` (in ssbm-rs's `lockstep`) through the player's console with
/// Save replays on and the replays folder given, to its last read: the replays it saved, the
/// ticks a match's fighters were on stage, and the ticks a recorder was in the game (one
/// waiting in the menus, or a match's). Melee runs the session's own ruleset.
fn session_replays(disc: String, path: &std::path::Path, out: &str) -> (Vec<Replay>, u32, u32) {
    let dir = std::env::temp_dir().join(format!("melee-hd-{out}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut args = crate::parse_args_from(Vec::new()).expect("the defaults");
    args.disc = disc;
    args.mute = true;
    args.bench = Some(0);
    args.record = true;
    args.replays = Some(dir.display().to_string());
    args.given.replays = true;
    let rec = melee_sim::game::inputs::Recording::read(path).unwrap();
    let mut s = Session::power_on(&args, None, Some(rec), None).expect("the power-on");
    let none = [PadStatus::default(); 4];
    let (mut in_match, mut recorded) = (0, 0);
    while !s.ended {
        let f = s.tick(none);
        s.recycle(f);
        in_match += u32::from(s.game().scene_fighters() > 0);
        recorded += u32::from(s.game().recorder.is_some());
    }
    drop(s);
    melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Hardware);
    let saved = match std::fs::read_dir(&dir) {
        Ok(d) => d
            .map(|e| Replay::parse(&std::fs::read(e.unwrap().path()).unwrap()).expect("a replay"))
            .collect(),
        Err(_) => Vec::new(),
    };
    let _ = std::fs::remove_dir_all(&dir);
    (saved, in_match, recorded)
}

/// The player saves replays under the Slippi ruleset only (Sarah, 2026-11-19: "Slippi only";
/// `saves_replays`): with Save replays on and a replays folder given, `menus-ics-fox-fod`, a
/// Vanilla session from power-on through the menus into a VS match on Fountain of Dreams (from
/// tick 831), saves none and runs no recorder at all, and `player-fd`, a session the player
/// recorded under the Slippi ruleset, saves its live match's. Skips without `SSBM_DISC` and
/// `SSBM_RS_LOCAL`.
#[test]
fn only_a_slippi_session_saves_replays() {
    crate::on_game_stack(|| {
        let (Some((disc, vanilla)), Some((_, slippi))) = (
            crate::live_tests::ruleset_session("vanilla-sessions/menus-ics-fox-fod.inputs"),
            crate::live_tests::ruleset_session("m6s-player/player-fd.inputs"),
        ) else {
            melee_local_data::skip!("skipped: no disc or no sessions");
            return;
        };
        let (saved, in_match, recorded) =
            session_replays(disc.clone(), &vanilla, "vanilla-replays");
        assert!(in_match > 300, "the Vanilla match ran {in_match} ticks");
        assert_eq!(saved.len(), 0, "a Vanilla session saved replays");
        assert_eq!(recorded, 0, "a recorder ran under Vanilla");
        let (saved, in_match, recorded) = session_replays(disc, &slippi, "slippi-replays");
        assert!(in_match > 300, "the Slippi match ran {in_match} ticks");
        assert_eq!(saved.len(), 1, "the Slippi session's replays");
        assert!(recorded > in_match, "a recorder ran {recorded} ticks");
        let s = Settings::from_replay(&melee_slippi::start(&saved[0])).expect("its settings");
        assert_eq!(s.rules, Rules::slippi_online());
    });
}

/// What of a match's state gameplay is made of, for comparing two runs that may differ in
/// their timelines: the random seed, and each fighter's position, motion and damage.
fn gameplay(g: &melee_sim::game::state::Game) -> (u32, Vec<(u32, u32, i32, u32)>) {
    let fighters = g
        .fighters
        .iter()
        .map(|(_, f)| {
            (
                f.cur_pos.x.to_bits(),
                f.cur_pos.y.to_bits(),
                f.motion_id,
                f.dmg.percent.to_bits(),
            )
        })
        .collect();
    (g.objs.rng.seed, fighters)
}

/// Nothing in a match under Slippi 3.19's rules waits on the disc (`docs/slippi-ruleset.md`,
/// task 4): the Pokémon Stadium benchmark replay's inputs, played under the ruleset's rules at
/// Slippi's fast disc speed and at a drive's pace, give the same seed and fighters every tick
/// through the stage's transformations, which 3.19 loads synchronously. Under Vanilla's rules
/// the transformations load in the background and the two paces part.
#[test]
fn a_ruleset_match_ignores_the_disc_pace() {
    crate::on_game_stack(|| {
        let Some(disc) = disc() else { return };
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Slippi);
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../data/bench/fox-marth-ps.slp"
        );
        let replay =
            Replay::parse(&std::fs::read(path).expect("the benchmark replay")).expect("it parses");
        let parted = |rules: Rules| {
            let mut runs = [
                melee_sim::audio::clock::DiscSpeed::Fast,
                melee_sim::audio::clock::DiscSpeed::Drive,
            ]
            .map(|pace| {
                let s = Settings {
                    rules: rules.clone(),
                    disc: pace,
                    ..Settings::from_replay(&melee_slippi::start(&replay)).unwrap()
                };
                melee_sim::game::vs_match::Match::start(&s, &mut loader(&disc))
            });
            let mut transformed = false;
            for tick in 0..5000 {
                let mut out = Vec::new();
                for m in &mut runs {
                    let f = m.step_replay(&mut melee_slippi::Device(&replay));
                    out.push(f.ended);
                    m.recycle(f);
                }
                // A transformation file registered from its buffer (`kind` 1).
                transformed |= (runs[0].game.gr.raw_parts().archives.iter())
                    .any(|a| a.as_ref().is_some_and(|a| a.kind == 1));
                if gameplay(&runs[0].game) != gameplay(&runs[1].game) {
                    return Some(tick);
                }
                if out.contains(&true) {
                    break;
                }
            }
            assert!(transformed);
            None
        };
        assert_eq!(
            parted(Rules::slippi_online()),
            None,
            "the ruleset's paces part"
        );
        assert!(
            parted(Rules::default()).is_some(),
            "Vanilla's paces don't part: the check can't fail"
        );
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Hardware);
    });
}

/// A replay plays as Slippi Dolphin's playback reads the disc, at its fast speed: the Pokémon
/// Stadium benchmark replay, opened as the player opens one (`--replay` at the default
/// settings, which the Recordings tab's Play takes too), plays to its last frame. At a drive's
/// pace its first transformation's file lands six ticks late, the seed parts at tick 4114 and
/// the match ends at tick 8,924 of 13,699 (docs/player.md, "the player reads the disc at a
/// drive's pace"). Its `.slpz` plays the same (milestone 7's task 14). A developer's match keeps
/// a drive's pace, which its music needs.
#[test]
fn a_stadium_replay_plays_to_its_end_at_the_default_settings() {
    crate::on_game_stack(|| {
        let Ok(disc) = std::env::var("SSBM_DISC") else {
            melee_local_data::skip!("skipped: SSBM_DISC names no disc");
            return;
        };
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../data/bench/fox-marth-ps.slp"
        );
        let replay =
            Replay::parse(&std::fs::read(path).expect("the benchmark replay")).expect("it parses");
        let opened = |line: &[&str]| {
            let mut args = crate::parse_args_from(line.iter().map(|&a| a.to_owned()).collect())
                .expect("the command line");
            args.disc = disc.clone();
            args.mute = true;
            args.bench = Some(0);
            Session::open(&args).expect("the match")
        };
        let slpz = std::env::temp_dir().join(format!(
            "melee-hd-record-test-{}-fox-marth-ps.slpz",
            std::process::id()
        ));
        let bytes = std::fs::read(path).expect("the benchmark replay");
        std::fs::write(
            &slpz,
            melee_slippi::slpz::compress(&bytes).expect("it compresses"),
        )
        .expect("the .slpz written");
        for path in [path, slpz.to_str().expect("a UTF-8 path")] {
            let mut s = opened(&["--replay", path]);
            let pace = s.game().audio.disc;
            let none = [PadStatus::default(); 4];
            let mut ticks = 0u32;
            loop {
                let f = s.tick(none);
                ticks += 1;
                let ended = f.ended;
                s.recycle(f);
                if ended || ticks > 20_000 {
                    break;
                }
            }
            // The replay's frames run from -123 to the game's end, its last; the scene goes on
            // 115 ticks more (the end's announcement and fade) before the match ends.
            const AFTER_THE_GAMES_END: i32 = 115;
            let last = *replay.frames.keys().last().expect("frames");
            assert_eq!(
                ticks,
                u32::try_from(last + 123 + AFTER_THE_GAMES_END).unwrap(),
                "{path} at {pace:?} ended at tick {ticks}, its last frame is {last}"
            );
        }
        let _ = std::fs::remove_file(&slpz);
        // Even when the user's settings.txt sets Disc speed = Console (Drive) and `with_settings`
        // carries it into `Args`, replay playback keeps Slippi's Fast disc speed unless
        // `--disc-speed` was explicitly passed on the command line (`given.disc_speed`).
        let mut replay_args =
            crate::parse_args_from(vec!["--replay".into(), path.into()]).expect("replay args");
        replay_args = crate::with_settings(
            replay_args,
            &crate::front::Settings {
                disc_speed: melee_sim::audio::clock::DiscSpeed::Drive,
                ..crate::front::Settings::default()
            },
        );
        replay_args.disc = disc.clone();
        replay_args.mute = true;
        replay_args.bench = Some(0);
        let replay_session = Session::open(&replay_args).expect("replay with Console setting");
        assert_eq!(
            replay_session.game().audio.disc,
            melee_sim::audio::clock::DiscSpeed::Fast,
            "user's Console disc speed setting must not override replay playback"
        );
        let s = opened(&["--p1", "fox", "--p2", "marth", "--stage", "fd"]);
        assert_eq!(
            s.game().audio.disc,
            melee_sim::audio::clock::DiscSpeed::Drive,
            "a developer's match's pace"
        );
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Hardware);
    });
}

/// The music stream's box moves in a replay's first `ticks` as the player plays it (`--replay`,
/// `--disc-speed SPEED`, `Session::open`, its mix each tick): how many, and the last's tick.
fn song_moves(disc: &str, path: &str, speed: &str, ticks: u32) -> (u32, Option<u32>) {
    let mut args = crate::parse_args_from(
        ["--replay", path, "--disc-speed", speed]
            .iter()
            .map(|&a| a.to_owned())
            .collect(),
    )
    .expect("the command line");
    args.disc = disc.to_owned();
    args.mute = true;
    args.bench = Some(0);
    let mut s = Session::open(&args).expect("the match");
    let none = [PadStatus::default(); 4];
    let (mut moves, mut last) = (0, None);
    let mut box_playing = s.game().audio.synth.stream.playing;
    for tick in 0..ticks {
        let f = s.tick(none);
        s.recycle(f);
        let now = s.game().audio.synth.stream.playing;
        if now != box_playing {
            (moves, last, box_playing) = (moves + 1, Some(tick), now);
        }
    }
    melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Hardware);
    (moves, last)
}

/// At the fast disc speed (`DiscSpeed::Fast`, Slippi Dolphin's), which a replay reads at by
/// default, the two benchmark replays whose songs ssbm-rs's flat model of it cut 1.8 s in keep
/// them, as Slippi Dolphin plays them: the stream's start (`stream_header`'s `AXSetVoiceAddr`,
/// its loop flag) and its first box's addresses five reads later reach the DSP in separate
/// audio frames. At the flat model (`fast-flat`) the last box moves at tick 109
/// (docs/player.md, "The music the fast speed cuts").
#[test]
fn replays_keep_their_songs_at_dolphins_fast_disc_speed() {
    crate::on_game_stack(|| {
        let Ok(disc) = std::env::var("SSBM_DISC") else {
            melee_local_data::skip!("skipped: SSBM_DISC names no disc");
            return;
        };
        for name in ["fox-marth-fd", "fox-marth-ps"] {
            let path = format!("{}/../../data/bench/{name}.slp", env!("CARGO_MANIFEST_DIR"));
            let (moves, last) = song_moves(&disc, &path, "fast", 400);
            assert!(
                last.is_some_and(|t| t > 300),
                "{name} at Dolphin's fast disc speed: {moves} box moves, the last at {last:?}"
            );
            let (moves, last) = song_moves(&disc, &path, "fast-flat", 400);
            assert!(
                last.is_some_and(|t| t < 200),
                "{name} at the flat model no longer cuts its song ({moves} box moves, the last at {last:?})"
            );
        }
    });
}

/// A live match takes the console's counters no scene resets at the handoff (`live::Counters`:
/// the collision joints' stamp, the collision update counter, the particles' family ids, display
/// frame and links' sort frames), as Slippi Dolphin's live play carries them on, where melee-hd's
/// playback of its `.slp`, as Slippi's, starts them from its boot (Sarah, 2026-11-18: "standing
/// rule is match slippi behavior even when it is a defect"; `docs/slippi-bugs.md`, "Playback
/// starts the counters no scene resets fresh"). Here the console's are another match's, 500
/// ticks on. The live match then equals its playback (without the settling) every tick but in
/// playback's own counters and what they decide alone: the copies each fighter's, item's and
/// link's collision keeps of the update counter (`coll_data.x38`), the joints' stamps, and each
/// generator's, particle's and app-SRT's family id and each app-SRT's frame. Gameplay is the same
/// every tick.
#[test]
fn a_live_match_on_the_consoles_counters_plays_back_the_same() {
    crate::on_game_stack(|| {
        let Some(disc) = disc() else { return };
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Slippi);
        let (_, live) = live_settings();
        let mut console = melee_sim::game::vs_match::Match::start(
            &Settings {
                record: None,
                ..live.clone()
            },
            &mut loader(&disc),
        );
        let mut read = 0u32;
        for _ in 0..500 {
            let (f, render) = console.step_live_tick(&mut || {
                read += 1;
                pads(read - 1, false)
            });
            if render {
                console.render();
            }
            console.recycle(f);
        }
        let counters = melee_sim::game::live::Counters::of(&console.game);
        drop(console);
        let fresh = melee_sim::game::live::Counters::of(
            &melee_sim::game::vs_match::Match::start(&live, &mut loader(&disc)).game,
        );
        assert_ne!(
            fresh.coll_generation, counters.coll_generation,
            "the same counters"
        );
        let file = play_live_on(&disc, &live, &counters, |_| {});
        let replay = Replay::parse(&file).expect("the recording parses");
        let mut again = Settings::from_replay(&melee_slippi::start(&replay)).expect("its settings");
        again.disc = live.disc;
        again.follow_playback_camera = live.follow_playback_camera;
        again.heap = None;
        let mut p = melee_sim::game::vs_match::Match::start(&again, &mut loader(&disc));
        (p.game.playback.as_mut()).expect("a replay").no_settling = true;
        let (mut ticks, mut apart) = (0, 0);
        play_live_on(&disc, &live, &counters, |m| {
            let (f, played) = p.step_replay_tick(&mut melee_slippi::Device(&replay));
            if played {
                p.render();
            }
            p.recycle(f);
            assert_eq!(
                gameplay(&m.game),
                gameplay(&p.game),
                "tick {ticks} of the live match plays back otherwise"
            );
            let mut ours = as_played_back(&m.game, &p.game);
            (ours.playback.as_mut()).expect("a live match").no_settling = true;
            if ours.state_diff(&p.game).is_some() {
                apart += 1;
            }
            playback_counters(&mut ours, &p.game);
            if let Some(d) = ours.state_diff(&p.game) {
                panic!(
                    "tick {ticks} of the live match differs from its playback but in the counters at game{d}"
                );
            }
            ticks += 1;
        });
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Hardware);
        assert!(ticks > 3600, "{ticks} ticks");
        assert_eq!(apart, ticks, "the counters met playback's");
    });
}

/// `g` with playback's counters (`live::Counters`) and what they decide, as `play` holds them:
/// the update counter and the copies of it each fighter's, item's and link's collision keeps,
/// the joints' stamp and each joint's, the family ids, the particles' display frames and the
/// frame each app-SRT last set its matrix up in.
fn playback_counters(g: &mut melee_sim::game::state::Game, play: &melee_sim::game::state::Game) {
    g.gr.set_coll_stamp(play.gr.coll_stamp());
    *g.gr.raw_parts_mut().coll_generation = *play.gr.raw_parts().coll_generation;
    if let (Some(a), Some(b)) = (g.geometry.as_mut(), play.geometry.as_ref()) {
        let (a, b) = (a.raw_parts_mut(), b.raw_parts());
        *a.generation = b.generation;
        for (j, k) in a.joints.iter_mut().zip(b.joints) {
            j.stamp = k.stamp;
        }
    }
    // Every slot, a freed one's too (its object's last values).
    macro_rules! each_slot {
        ($ours:expr, $theirs:expr, |$a:ident, $b:ident| $body:expr) => {
            for i in 0..$ours.len() {
                if let (Some($a), Some($b)) = ($ours.get_mut(i), $theirs.get(i)) {
                    $body;
                }
            }
        };
    }
    each_slot!(g.fighters, play.fighters, |a, b| a
        .coll_data
        .map_generation =
        b.coll_data.map_generation);
    each_slot!(g.items, play.items, |a, b| a.coll.map_generation =
        b.coll.map_generation);
    each_slot!(g.it.links, play.it.links, |a, b| a
        .coll_data
        .map_generation =
        b.coll_data.map_generation);
    let o = &mut g.objs;
    o.generators.idnum = play.objs.generators.idnum;
    o.psdisp.clone_from(&play.objs.psdisp);
    each_slot!(o.generators.pool, play.objs.generators.pool, |a, b| a
        .idnum =
        b.idnum);
    each_slot!(o.particles.pool, play.objs.particles.pool, |a, b| a.idnum =
        b.idnum);
    each_slot!(o.app_srts.pool, play.objs.app_srts.pool, |a, b| (
        a.idnum,
        a.frame_num
    ) =
        (b.idnum, b.frame_num));
}

/// [`play_live`] with the console's counters taken before the match's scene's entry
/// (`Settings::counters`).
fn play_live_on(
    disc: &Disc,
    settings: &Settings,
    counters: &melee_sim::game::live::Counters,
    mut each: impl FnMut(&mut melee_sim::game::vs_match::Match),
) -> Vec<u8> {
    let settings = Settings {
        counters: Some(counters.clone()),
        ..settings.clone()
    };
    let mut m = melee_sim::game::vs_match::Match::start(&settings, &mut loader(disc));
    let mut read = 0u32;
    for _ in 0..10000 {
        let (f, render) = m.step_live_tick(&mut || {
            read += 1;
            pads(read - 1, false)
        });
        if render {
            m.render();
        }
        each(&mut m);
        let ended = f.ended;
        m.recycle(f);
        if ended {
            break;
        }
    }
    let r = m.game.recorder.as_ref().expect("the recorder");
    assert!(r.ended(), "the live match didn't end");
    melee_slippi::write::recording(r, std::time::UNIX_EPOCH)
}

/// While a live Slippi match is mid-game (session not dropped, as when the main thread wedges in
/// a GPU driver call), the emergency saver writes a valid `.slp` containing the frames played so
/// far. Skips without `SSBM_DISC` and `SSBM_RS_LOCAL`.
#[test]
fn emergency_saver_saves_in_progress_live_match_replay() {
    crate::on_game_stack(|| {
        let Some((disc, path)) = crate::live_tests::ruleset_session("m6s-match/matches-a.inputs")
        else {
            melee_local_data::skip!("skipped: no disc or no ruleset sessions");
            return;
        };
        let dir =
            std::env::temp_dir().join(format!("melee-hd-emergency-live-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut args = crate::parse_args_from(Vec::new()).expect("the defaults");
        args.disc = disc;
        args.mute = true;
        args.bench = Some(0);
        args.replays = Some(dir.display().to_string());
        args.given.replays = true;
        let rec = melee_sim::game::inputs::Recording::read(&path).unwrap();
        let mut s = Session::power_on(&args, None, Some(rec), None).expect("the power-on");
        let none = [PadStatus::default(); 4];
        let mut live_ticks = 0u32;
        while !s.ended && live_ticks < 60 {
            let f = s.tick(none);
            s.recycle(f);
            if s.in_live_match() {
                live_ticks += 1;
            }
        }
        assert_eq!(live_ticks, 60, "did not reach 60 ticks of a live match");
        // No replay on disk yet: the match is still running.
        assert!(!dir.exists() || std::fs::read_dir(&dir).unwrap().next().is_none());
        // Watchdog triggers while `s` is still live (main thread wedged), using a session-local
        // saver so parallel tests never save each other's in-progress matches.
        s.emergency_saver().save_all();
        let saved: Vec<_> = std::fs::read_dir(&dir)
            .expect("the replays folder")
            .map(|e| e.expect("an entry").path())
            .collect();
        assert_eq!(saved.len(), 1, "expected 1 emergency replay, got {saved:?}");
        let parsed =
            Replay::parse(&std::fs::read(&saved[0]).unwrap()).expect("emergency .slp parses");
        assert!(!parsed.events.is_empty(), "empty emergency replay");
        assert!(!parsed.game_ended, "match should still be in progress");
        drop(s);
        melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Hardware);
        let _ = std::fs::remove_dir_all(&dir);
    });
}

/// Letting the title's attract match (or Training Mode) start recording and exit without
/// `record::game_end` must not leave a dirty non-live recorder or `slp = Some((_, false))`
/// that poisons subsequent live VS matches' `.slp` replay saving or GPU-hang emergency saves.
/// Skips without `SSBM_DISC` and `SSBM_RS_LOCAL`.
#[test]
fn attract_mode_does_not_poison_subsequent_live_match_replay() {
    crate::on_game_stack(|| {
        let (Some((disc, menu_tour)), Some((_, player_fd))) = (
            crate::live_tests::ruleset_session("m6s-ruleset/menu-tour.inputs"),
            crate::live_tests::ruleset_session("m6s-player/player-fd.inputs"),
        ) else {
            melee_local_data::skip!("skipped: no disc or no ruleset sessions");
            return;
        };
        let _fp = crate::ResetFpMode;

        // Part 1: Run `m6s-ruleset/menu-tour.inputs`, a real Slippi session that enters and
        // exits the title's attract match. Verify attract starts a non-live recording
        // (`slp = Some((_, false))`) and that exiting attract cleanly resets both `slp` and
        // `game.recorder` without writing any `.slp` file.
        let attract_dir =
            std::env::temp_dir().join(format!("melee-hd-attract-poison-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&attract_dir);
        let mut attract_args = crate::parse_args_from(Vec::new()).expect("the defaults");
        attract_args.disc = disc.clone();
        attract_args.mute = true;
        attract_args.bench = Some(0);
        attract_args.record = true;
        attract_args.replays = Some(attract_dir.display().to_string());
        attract_args.given.replays = true;

        let tour_rec = melee_sim::game::inputs::Recording::read(&menu_tour).unwrap();
        let mut attract_session =
            Session::power_on(&attract_args, None, Some(tour_rec), None).expect("tour power-on");
        let rest = [PadStatus::default(); 4];
        let mut start_pad = [PadStatus::default(); 4];
        start_pad[0].button = 0x1000;
        let mut saw_attract = false;
        while !attract_session.ended {
            let f = attract_session.tick(rest);
            attract_session.recycle(f);
            let recording_non_live = !attract_session.in_live_match()
                && attract_session
                    .game()
                    .recorder
                    .as_ref()
                    .is_some_and(|r| r.last_frame().is_some());
            if recording_non_live {
                assert!(
                    matches!(
                        attract_session
                            .console
                            .as_ref()
                            .and_then(|p| p.slp.as_ref()),
                        Some((_, false))
                    ),
                    "attract mode should mark slp as unkept"
                );
                saw_attract = true;
                break;
            }
        }
        assert!(saw_attract, "menu-tour did not enter attract match");
        // Switch from the recorded feed to live pads and press Start to exit attract mode back
        // to the title screen without `record::game_end`.
        attract_session.console.as_mut().expect("console").feed = None;
        let mut saw_clean_after_attract = false;
        for t in 0..240 {
            let pads = if t < 4 { start_pad } else { rest };
            let f = attract_session.tick(pads);
            attract_session.recycle(f);
            if attract_session.game().scene_fighters() == 0 && t > 10 {
                assert!(
                    attract_session
                        .console
                        .as_ref()
                        .expect("console")
                        .slp
                        .is_none(),
                    "slp slot stayed poisoned after exiting title attract"
                );
                assert!(
                    attract_session
                        .game()
                        .recorder
                        .as_ref()
                        .is_some_and(|r| r.last_frame().is_none() && r.raw().is_empty()),
                    "menus recorder stayed dirty after exiting title attract"
                );
                saw_clean_after_attract = true;
                break;
            }
        }
        assert!(
            saw_clean_after_attract,
            "did not exit attract match back to menus after Start"
        );
        drop(attract_session);
        assert!(
            !attract_dir.exists() || std::fs::read_dir(&attract_dir).unwrap().next().is_none(),
            "attract mode should not write any .slp file"
        );
        let _ = std::fs::remove_dir_all(&attract_dir);

        // Part 2: Take a genuine unended `Recorder` (a few ticks recorded without `game_end`,
        // matching Training Mode / title attract) and inject it into a Slippi session right
        // before it enters a real live VS match (`m6s-player/player-fd.inputs`), proving that
        // exiting the non-live scene and handing off into a live VS match still populates
        // `live_replay`, saves the VS match's `.slp`, and returns to a clean menu recorder.
        let opened_disc = Disc::open(&disc).expect("open disc");
        let mut dirty_session = start(
            &opened_disc,
            &Settings {
                rules: Rules::slippi_online(),
                record: Some(Setup::slippi()),
                ..settings()
            },
            None,
        );
        for _ in 0..5 {
            let f = dirty_session.tick(rest);
            dirty_session.recycle(f);
        }
        let mut dirty_recorder = dirty_session.game_mut().recorder.take();
        assert!(
            dirty_recorder
                .as_deref()
                .is_some_and(|r| r.last_frame().is_some() && !r.ended()),
            "dirty non-live recorder should have recorded frames without ending"
        );
        drop(dirty_session);

        let vs_dir =
            std::env::temp_dir().join(format!("melee-hd-vs-after-attract-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&vs_dir);
        let mut vs_args = crate::parse_args_from(Vec::new()).expect("the defaults");
        vs_args.disc = disc;
        vs_args.mute = true;
        vs_args.bench = Some(0);
        vs_args.record = true;
        vs_args.replays = Some(vs_dir.display().to_string());
        vs_args.given.replays = true;
        let rec = melee_sim::game::inputs::Recording::read(&player_fd).unwrap();
        let mut s = Session::power_on(&vs_args, None, Some(rec), None).expect("vs power-on");
        let mut injected = false;
        let mut checked_live = false;
        let mut saw_handback = false;
        let mut was_live = false;
        let mut tick = 0u32;
        while !s.ended {
            // On an early menu tick before CSS->VS, simulate a non-live match that recorded
            // frames without `game_end` so `Platform::replay` sets `slp = Some((_, false))`.
            if !injected && tick == 30 && !s.in_live_match() {
                s.game_mut().recorder = dirty_recorder.take();
                injected = true;
            }
            let f = s.tick(rest);
            s.recycle(f);
            let live = s.in_live_match();
            if live
                && !checked_live
                && s.game()
                    .recorder
                    .as_ref()
                    .is_some_and(|r| r.last_frame().is_some())
            {
                assert!(
                    matches!(
                        s.console.as_ref().and_then(|p| p.slp.as_ref()),
                        Some((_, true))
                    ),
                    "live VS match after non-live recording was poisoned into kept=false"
                );
                checked_live = true;
            }
            if was_live && !live {
                saw_handback = true;
                assert!(
                    s.console.as_ref().expect("console").slp.is_none(),
                    "slp was re-poisoned on handback from live VS match"
                );
                assert!(
                    s.game()
                        .recorder
                        .as_ref()
                        .is_some_and(|r| r.last_frame().is_none() && r.raw().is_empty()),
                    "aside.game.recorder carried dirty state back to menus"
                );
            }
            was_live = live;
            tick += 1;
        }
        drop(s);
        assert!(injected && checked_live && saw_handback);
        let saved: Vec<_> = std::fs::read_dir(&vs_dir)
            .expect("the replays folder")
            .map(|e| e.expect("entry").path())
            .collect();
        assert_eq!(saved.len(), 1, "expected 1 saved VS replay, got {saved:?}");
        let parsed = Replay::parse(&std::fs::read(&saved[0]).unwrap()).expect("replay parses");
        assert!(parsed.game_ended, "saved VS replay should be complete");
        let _ = std::fs::remove_dir_all(&vs_dir);
    });
}
