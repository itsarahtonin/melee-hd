//! The scene loop (`melee/gm/gmscene.c`): each engine tick takes a controller poll from the
//! queue, runs the scene's frame function and the button maps when the game clock comes due,
//! sets the pause mask, and runs every GObj process.
//!
//! After each batch of ticks the original renders a frame: the display pass
//! (`HSD_GObj_80390FC0`, which changes game state as it draws; [`crate::game::render`]) and the
//! video copy. melee-sim runs the display pass there; the audio mix is left out (the audio
//! driver's frames run on their own timeline, `crate::audio::clock`). The original also takes
//! as many ticks per frame as polls queued; melee-sim takes one poll per tick ([`step`]).

use super::super::state::{Game, Running};
use crate::input::controller::{Flush, PadData, Requests};

/// The pause mask's halves (`gm_803DA8C8`), by `unk_34`: the processes the game clock and the
/// 60 Hz clock each gate.
const CLOCK_MASKS: [u64; 2] = [u64::MAX, u64::MAX];

/// Process links each debug pause bit stops (`gm_803DA888`).
const PAUSE_LINKS: [u64; 8] = [0, 0x82FFFA, 0, 0x8EFFFA, 0x800FFA, 0x808FFA, 0x800FFA, 0];

/// What a tick hands back besides the state.
#[derive(melee_derive::CloneFrom, Debug, Default, PartialEq, melee_derive::StateEq)]
pub struct Tick {
    /// What the pad library asked of the hardware (resets, rumble motors).
    pub pads: Requests,
    /// Whether the scene asked to end (`gm_801A4B60`, `gm_801A4B74`) or the console's reset
    /// button was pressed.
    pub ended: bool,
}

impl Game {
    /// Whether a debug pause bit is set, `gm_GetDbPauseFlag`.
    #[doc(alias = "gm_GetDbPauseFlag")]
    pub fn db_pause_flag(&self, bit: u32) -> bool {
        u64::from(self.scene.pause.pause_bits) & (1u64 << bit) != 0
    }

    /// The debug pause bits, `gm_801A4624`.
    #[doc(alias = "gm_801A4624")]
    pub fn db_pause_flags(&self) -> u8 {
        self.scene.pause.pause_bits
    }

    #[doc(alias = "gm_SetDbPauseFlag")]
    pub fn set_db_pause_flag(&mut self, bit: u32) {
        self.scene.pause.pause_bits = (u64::from(self.scene.pause.pause_bits) | 1u64 << bit) as u8;
    }

    #[doc(alias = "gm_ClearDbPauseFlag")]
    pub fn clear_db_pause_flag(&mut self, bit: u32) {
        self.scene.pause.pause_bits =
            (u64::from(self.scene.pause.pause_bits) & !(1u64 << bit)) as u8;
    }

    /// Whether a debug frame step is pending, `gm_801A46B8`.
    #[doc(alias = "gm_801A46B8")]
    pub fn db_frame_step(&self, bit: u32) -> bool {
        u64::from(self.scene.pause.step_bits) & (1u64 << bit) != 0
    }

    /// The process links the debug pause bits stop, `gm_801A48A4`.
    #[doc(alias = "gm_801A48A4")]
    pub fn pause_links(bits: u8) -> u64 {
        let mut bits = bits;
        let mut out = 0;
        for m in PAUSE_LINKS {
            if bits & 1 != 0 {
                out |= m;
            }
            bits >>= 1;
        }
        out
    }

    /// `gm_SetDbPauseInputHandlers`.
    #[doc(alias = "gm_SetDbPauseInputHandlers")]
    pub fn set_db_pause_handlers(&mut self, pause: u32, step: u32) {
        let h = &mut self.scene.pause.db_input;
        h.check_pause = super::super::mirror::code(pause);
        h.check_framestep = super::super::mirror::code(step);
    }

    /// The scene loop's debug buttons at the debug ROM's level, `gm_801A4970`, after its
    /// report ([`Running::db_scene_report`](crate::game::state::Running::db_scene_report)):
    /// the scene's debug pause buttons, which pause or go on and, while paused, step a frame.
    #[doc(alias = "gm_801A4970")]
    pub fn db_scene_input(&mut self) {
        let (pause, step) = (
            self.scene.pause.db_input.check_pause,
            self.scene.pause.db_input.check_framestep,
        );
        if let Some(f) = pause
            && self.db_pause_predicate(f.0)
        {
            self.scene.pause.pause_bits ^= 1;
        }
        if self.db_pause_flag(0)
            && let Some(f) = step
            && self.db_pause_predicate(f.0)
        {
            self.scene.pause.step_bits |= 1;
        }
    }

    /// A scene's debug pause buttons (`gm_DbPauseInputHandlers`' predicates): whether a
    /// controller with no error pressed them on its master status this frame.
    #[doc(alias = "fn_801A47E4")]
    #[doc(alias = "fn_801A46F4")]
    #[doc(alias = "gm_AnyControllerPressedStart")]
    #[doc(alias = "gm_AnyControllerPressedZ")]
    fn db_pause_predicate(&self, f: u32) -> bool {
        use crate::input::pad::{BUTTON_START, BUTTON_UP, BUTTON_X, TRIGGER_Z};
        let pressed = |held: u16, trigger: u16| {
            self.pads.master.iter().any(|p| {
                p.err == 0
                    && p.trigger & u32::from(trigger) != 0
                    && p.button & u32::from(held) == u32::from(held)
            })
        };
        match f {
            // `fn_801A46F4`: D-pad up with X held; `fn_801A47E4`: Z.
            0x801A_46F4 => pressed(BUTTON_X, BUTTON_UP),
            0x801A_47E4 => pressed(0, TRIGGER_Z),
            // `gm_AnyControllerPressedStart`, `gm_AnyControllerPressedZ`.
            0x8016_BAF4 => pressed(0, BUTTON_START),
            0x8016_BBB4 => pressed(0, TRIGGER_Z),
            other => super::super::code::unported("debug pause predicate", other),
        }
    }

    /// `db_CheckScreenshot`: Y held and D-pad up on a controller asks for a screenshot.
    #[doc(alias = "db_CheckScreenshot")]
    pub fn db_check_screenshot(&mut self) {
        use crate::input::pad::{BUTTON_UP, BUTTON_Y};
        if self
            .pads
            .master
            .iter()
            .any(|p| p.button & u32::from(BUTTON_Y) != 0 && p.trigger & u32::from(BUTTON_UP) != 0)
        {
            self.db.screenshot_pending = true;
        }
    }

    /// `db_InitScreenshot`, at the boot.
    #[doc(alias = "db_InitScreenshot")]
    pub fn db_init_screenshot(&mut self) {
        self.db.screenshot_number = 0;
        self.db.screenshot_pending = false;
    }

    /// `db_TakeScreenshotIfPending`, after the frame's copy: with one asked for, the wait for
    /// the copy to show (`HSD_VIWaitXFBFlush`, on the timeline: [`crate::audio::clock::Clock::screenshot`]),
    /// the next number taken, and the frame buffer sent to the USB host
    /// (`USB:shot/screenshot%02d.frb`), which is never there ([`usb_write`]). The name is
    /// formatted on the stack, which nothing reads after.
    #[doc(alias = "db_TakeScreenshotIfPending")]
    pub fn db_take_screenshot_if_pending(&mut self) {
        if !self.db.screenshot_pending {
            return;
        }
        if let Some(c) = self.audio.clock.as_mut() {
            c.screenshot = true;
        }
        // `HSD_VIGetXFBLastDrawDone` finds the copy, shown after the wait.
        self.db.screenshot_number = self.db.screenshot_number.wrapping_add(1);
        let _ = usb_write(b"USB:shot/screenshot");
        self.db.screenshot_pending = false;
    }

    /// The debug pause buttons every scene starts with, `gm_801A4B1C`.
    #[doc(alias = "gm_801A4B1C")]
    pub fn default_db_pause_handlers(&mut self) {
        self.set_db_pause_handlers(0x801A_46F4, 0x801A_47E4);
    }

    #[doc(alias = "gm_SetPreGObjProcCallback")]
    pub fn set_pre_gobj_proc(&mut self, f: u32) {
        self.scene.pause.pre_gobj_proc = super::super::mirror::code(f);
    }

    /// Which half of the pause mask the clocks gate, `gm_801A4B50`.
    #[doc(alias = "gm_801A4B50")]
    pub fn set_clock_mask(&mut self, which: i32) {
        self.scene.pause.clock_mask = which;
    }

    /// Ends the scene after this frame, `gm_801A4B60`.
    #[doc(alias = "gm_801A4B60")]
    pub fn end_scene(&mut self) {
        self.scene.ending = 1;
    }

    /// Ends the scene at once, without rendering this frame, `gm_801A4B74`.
    #[doc(alias = "gm_801A4B74")]
    pub fn end_scene_now(&mut self) {
        self.scene.ending = 2;
    }

    /// Engine ticks since the scene started, `gm_801A4BA8`.
    #[doc(alias = "gm_801A4BA8")]
    pub fn scene_ticks(&self) -> u32 {
        self.scene.ticks
    }

    /// Ticks the game clock was due since the scene started, `gm_801A4BB8`.
    #[doc(alias = "gm_801A4BB8")]
    pub fn scene_game_ticks(&self) -> u32 {
        self.scene.game_ticks
    }

    /// Clears the debug pause state, `gm_801677C0`.
    #[doc(alias = "gm_801677C0")]
    pub fn clear_db_pause(&mut self) {
        let s = &mut self.scene.pause;
        s.pause_bits = 0;
        s.applied_pause_bits = 0;
        s.step_bits = 0;
        s.applied_step_bits = 0;
        s.paused_links = 0;
        s.skip_links = 0;
    }

    /// The scene loop's setup before its first tick, `gm_801A4D34`'s prologue: the debug
    /// pause state and counters cleared and all but the newest queued poll dropped.
    pub fn start_scene_loop(&mut self) {
        self.clear_db_pause();
        self.scene.ticks = 0;
        self.scene.frames_drawn = 0;
        self.scene.game_ticks = 0;
        self.scene.ending = 0;
        self.pads.flush_queue(Flush::Leave1);
    }
}

/// One engine tick of the scene loop, the body of `gm_801A4D34`'s inner loop, taking the
/// oldest queued poll. Returns whether the scene asked to end. Not yet checked against
/// ssbm-rs as a whole: a tick runs every process, the fighters' among them (its parts are:
/// the clocks, the button maps, the frame function and the pause mask's halves).
///
/// The audio frames that fall before the tick on ssbm-rs's timeline run first, and its
/// perf timer's read at the end lets time pass (`crate::audio::clock`).
pub fn tick(r: &mut Running) -> bool {
    tick_polls(r, &mut at_rest)
}

/// [`tick`] with the pad alarm's polls read from `polls`, each the controllers' next read.
pub fn tick_polls(r: &mut Running, polls: &mut dyn FnMut() -> PadData) -> bool {
    close_sound_log(r);
    r.game.audio.tick_start(r.data);
    r.card_writer_take();
    crate::game::gr::pokemon_stadium::take_load_end(r.game);
    queue_alarm_polls(r, 1, polls);
    begin_tick(r);
    let ended = finish_tick(r, Resume::ButtonMaps);
    r.game.audio.tick_end(r.data);
    crate::game::gr::pokemon_stadium::take_load_end(r.game);
    queue_alarm_polls(r, 0, polls);
    ended
}

/// The end of the last tick that playback's codes run in a replay (`HandleFrameSoundLog`, at
/// `gm_801A4D34`'s loop end when the scene goes on): the frame's sound log closed, stopping
/// what a frame they take for played again no longer plays (`playback::SoundLog`).
fn close_sound_log(r: &mut Running) {
    let Some(frame) = r
        .game
        .playback
        .as_mut()
        .and_then(|p| p.sounds.closing.take())
    else {
        return;
    };
    let stops = r
        .game
        .playback
        .as_mut()
        .map_or_else(crate::inline_vec::InlineVec::empty, |p| {
            p.sounds.tick_end(frame)
        });
    for &h in &stops {
        r.sfx_stop(h);
    }
}

/// Controllers at rest, as a replay run's report.
fn at_rest() -> PadData {
    [crate::input::pad::PadStatus::default(); 4]
}

/// The pad alarm's polls on the timeline that the pad library hasn't queued yet
/// (`HSD_PadRenewRawStatus` from the alarm), each taking the controllers' next read from
/// `polls`: the alarm runs a little faster than video fields, so now and then a round finds
/// two queued and ticks twice. `taking` counts the tick about to read its poll. Only runs
/// with a timeline queue them: a replay's, whose controllers are at rest, and a session's,
/// which reads its recording's.
///
/// A stretch that holds the scene's code past several alarms (a movie opened mid-tick,
/// waiting for its first reads) can fire more than the queue holds: each alarm still reads
/// the controllers and renews the queue, which takes the overflow as its type says
/// (`HSD_PadRenewRawStatus`), and the scene loop then counts only what the queue holds.
fn queue_alarm_polls(r: &mut Running, taking: u32, polls: &mut dyn FnMut() -> PadData) {
    let Some(c) = r.game.audio.clock.as_ref() else {
        return;
    };
    if c.online_1to1 {
        return;
    }
    let want = c.pads + taking;
    let fired = want.saturating_sub(u32::from(r.game.pads.lib.qcount));
    for _ in 0..fired {
        let now = polls();
        r.game.pads.renew_raw(r.data, now, false, false);
    }
    let held = u32::from(r.game.pads.lib.qcount);
    if let Some(c) = r.game.audio.clock.as_mut()
        && held < want
    {
        c.pads = held - taking;
    }
}

/// The pad alarm's firings the timeline has taken and the pad library hasn't queued yet run
/// their frames of rumble now ([`Controllers::rumble_frame_ahead`](crate::input::controller::Controllers::rumble_frame_ahead)),
/// ahead of their polls: the original's alarm handler ran each frame when the alarm fired,
/// so a rumble the game's code starts or stops after an alarm that fired inside its tick (at
/// an interrupt check: a perf timer read, an ARAM load's chunk) takes its first frame from
/// the next alarm, not from that one. A scene's entry (`Session::alarm_rumble_catch_up`) and
/// the rumble's starts and stops in a tick (`Running::rumble_start`, `Running::rumble_mut`)
/// run it.
pub fn alarm_rumble_catch_up(game: &mut Game, data: &melee_data::archive::Archives) {
    let Some(c) = game.audio.clock.as_ref() else {
        return;
    };
    if c.online_1to1 {
        return;
    }
    let p = &mut game.pads;
    let due = c.pads.saturating_sub(u32::from(p.lib.qcount));
    for _ in p.rumble_ahead..due {
        p.rumble_frame_ahead(data);
    }
}

/// The tick's first part: the oldest poll into the master statuses and, when the game
/// clock comes due, the game and copy statuses.
pub fn begin_tick(r: &mut Running) {
    r.game.pads.renew_master();
    if r.game.gm.db_level >= super::DB_DEBUG_ROM {
        r.db_scene_report();
        r.game.db_scene_input();
    }
    let g = &mut *r.game;
    let run = g.db_frame_step(0) || !g.db_pause_flag(0);
    g.scene.pause.runs = run;
    if run {
        g.pacing.advance();
        if g.pacing.due(0) {
            g.pads.renew_game();
            g.pads.renew_copy();
        }
    }
}

/// Where [`finish_tick`] takes a tick up.
#[derive(Clone, Copy, Debug, PartialEq, Eq, melee_derive::StateEq)]
pub enum Resume {
    /// Before the button maps (`gm_EvaluateAllControllerInputs`).
    ButtonMaps,
    /// Before the scene's frame function.
    FrameFunction,
}

/// The rest of a tick after [`begin_tick`], from `from`: the button maps and the scene's
/// frame function when the game clock comes due, the pause mask, the audio library's tick
/// (`lbAudioAx_80027DF8`), the hook before the processes, every process, and the tick
/// counts. Returns whether the scene asked to end.
pub fn finish_tick(r: &mut Running, from: Resume) -> bool {
    let g = &mut *r.game;
    if g.scene.pause.runs {
        if from == Resume::ButtonMaps && g.pacing.due(0) {
            g.evaluate_controller_inputs();
        }
        if g.pacing.due(0)
            && let Some(f) = g.gm.on_frame
        {
            super::super::code::run_event(r, f.0);
        }
    }
    let g = &mut *r.game;
    let s = &mut g.scene.pause;
    if s.pause_bits != s.applied_pause_bits || s.step_bits != s.applied_step_bits {
        s.paused_links = if s.runs {
            Game::pause_links(s.pause_bits)
        } else {
            u64::MAX
        };
        s.applied_pause_bits = s.pause_bits;
        s.applied_step_bits = s.step_bits;
        s.step_bits = 0;
    }
    s.skip_links = s.paused_links;
    let mask = CLOCK_MASKS[s.clock_mask as usize];
    if !g.pacing.due(0) {
        s.skip_links |= mask;
    }
    if !g.pacing.due(1) {
        s.skip_links |= !mask;
    }
    if r.game.gm.db_level >= super::DB_DEBUG_ROM {
        r.game.db_check_screenshot();
    }
    r.lb_audio_tick();
    if let Some(f) = r.game.scene.pause.pre_gobj_proc {
        super::super::code::run_event(r, f.0);
    }
    let g = &mut *r.game;
    // The scheduler reads the mask through `HSD_GObjLibInitData.unk_2`.
    g.world.skip_links = g.scene.pause.skip_links;
    crate::hsd::gobj::run_procs(r);
    crate::game::record::end_of_procs(r.game);
    let g = &mut *r.game;
    let sc = &mut g.scene;
    if sc.ticks != u32::MAX - 1 {
        sc.ticks = sc.ticks.wrapping_add(1);
    }
    if sc.pause.runs && g.pacing.due(0) && sc.game_ticks != u32::MAX - 1 {
        sc.game_ticks = sc.game_ticks.wrapping_add(1);
    }
    // What a display pass would give the camera now (`live::DisplayPhase`, design call 9).
    g.display_phase_tick_end();
    if g.gm.db_level >= super::DB_DEBUG_ROM {
        check_active_threads();
    }
    let sc = &mut g.scene;
    if sc.ending != 0 {
        return true;
    }
    // In a replay, playback's codes close the tick's sound log next (`HandleFrameSoundLog`),
    // after the point ssbm-rs's traces sample: the next tick's start takes it up. A live match
    // runs no sound code (`Playback::sound_codes`).
    let frame = (sc.game_ticks as i32).wrapping_sub(1);
    if let Some(p) = g.playback.as_mut().filter(|p| !p.live) {
        p.sounds.closing = Some(frame);
    }
    false
}

/// Runs a frame of the scene loop with one controller poll: the pad library queues the poll
/// (`HSD_PadRenewRawStatus`, which the original's polling alarm runs), the clocks take up a
/// new game speed (`lb_80019894`), one engine tick runs, and unless the scene ended at once
/// the display pass runs on the screen and the frame counts as rendered.
pub fn step(r: &mut Running, poll: PadData, reset_pressed: bool) -> Tick {
    let (t, render) = step_tick(r, poll, reset_pressed);
    if render {
        render_screen(r);
    }
    t
}

/// [`step`] up to the frame's display pass, where ssbm-rs's state traces sample the
/// original: whether the pass is due ([`render_screen`]).
pub fn step_tick(r: &mut Running, poll: PadData, reset_pressed: bool) -> (Tick, bool) {
    let mut poll = poll;
    if r.game.rules.swaps_xz() {
        poll.iter_mut().for_each(|p| p.swap_xz());
    }
    step_tick_polls(r, &mut || poll, &mut at_rest, reset_pressed)
}

/// [`step_tick`] for a console session, where every poll is one of the controllers' reads,
/// in order (`reads`): the one the loop queues when it finds none, and the pad alarm's.
pub fn step_session_tick(
    r: &mut Running,
    reads: &mut dyn FnMut() -> PadData,
    reset_pressed: bool,
) -> (Tick, bool) {
    let reads = std::cell::RefCell::new(reads);
    step_tick_polls(
        r,
        &mut || (reads.borrow_mut())(),
        &mut || (reads.borrow_mut())(),
        reset_pressed,
    )
}

/// [`step_tick`] with the poll the loop queues when it finds none taken from `poll` (only
/// then), and the pad alarm's from `alarm`.
fn step_tick_polls(
    r: &mut Running,
    poll: &mut dyn FnMut() -> PadData,
    alarm: &mut dyn FnMut() -> PadData,
    reset_pressed: bool,
) -> (Tick, bool) {
    // The loop waits for a poll only when none is queued (`lb_80019894`): the scene's first
    // round runs on the one its setup left.
    let pads = if r.game.pads.lib.qcount == 0 {
        let now = poll();
        r.game.pads.renew_raw(r.data, now, false, reset_pressed)
    } else {
        Requests::default()
    };
    // The round's pad check (`lb_80019894`) takes up a new game speed: once a round, before
    // its first tick.
    let round_start = r
        .game
        .audio
        .clock
        .as_ref()
        .is_none_or(|c| c.ticks_left == 0);
    if round_start
        && let Some(tick) = r.game.pacing.update()
        && let Some(c) = r.game.audio.clock.as_mut()
    {
        c.new_alarm_period = Some(tick as u64);
    }
    if r.game.pads.reset_switch() {
        return (Tick { pads, ended: true }, false);
    }
    let ended = tick_polls(r, alarm);
    // A round ticks once per poll it found queued (on the timeline, which counts the
    // round's ticks), or until the scene asks to end, then renders once.
    let round_over = r.game.scene.ending != 0
        || r.game
            .audio
            .clock
            .as_ref()
            .is_none_or(|c| c.ticks_left == 0);
    (Tick { pads, ended }, r.game.scene.ending != 2 && round_over)
}

/// The scene loop's thread check at the debug ROM's level, `OSCheckActiveThreads`, after
/// each tick's procs: it walks the OS's active threads and their queues, checking each link,
/// stack end, priority and state, and stops the console (`OSPanic`) on a broken one; its count
/// is dropped. melee-hd has no OS threads to check (`ledger/replaced.txt`, `__OSThreadInit`:
/// the simulation runs on one thread), and the check writes nothing but its own stack and
/// reads no hardware register or the time base, so the timeline doesn't move: it does
/// nothing here. In the original only the main thread is ever active at the check (Melee
/// makes another only in its crash handler, `hsd_80397DA4`), running, with no mutex: its
/// mutex queue's check (`__OSCheckMutexes`) finds it empty, as nothing in the executable
/// locks a mutex (`OSLockMutex` isn't linked).
#[doc(alias = "OSCheckActiveThreads")]
#[doc(alias = "CheckThreadQueue")]
#[doc(alias = "__OSCheckMutexes")]
fn check_active_threads() {}

/// `fn_802289F8`: a file write to the USB host for a name starting `USB:`
/// (`hsd_80393A5C`), else -1. The host is never there: `hsd_804D78A0`, its flag, is set only
/// by the boot's setup for one (`hsd_80393A04`), which `main` runs only below a debug level
/// other than retail's with R held at power-on, and melee-hd's developer setting raises the
/// level after that point, as ssbm-rs's runner does. So the write returns -5 at once.
#[doc(alias = "fn_802289F8")]
#[doc(alias = "hsd_80393A5C")]
pub fn usb_write(name: &[u8]) -> i32 {
    if name.starts_with(b"USB:") { -5 } else { -1 }
}

/// The frame's display pass on the screen (`HSD_StartRender(HSD_RP_SCREEN)`), which counts
/// the frame as rendered.
pub fn render_screen(r: &mut Running) {
    crate::hsd::display::start_frame(&mut r.game.objs);
    crate::hsd::display::set_offscreen(&mut r.game.objs, false);
    r.render_frame();
    let sc = &mut r.game.scene;
    if sc.frames_drawn != u32::MAX - 1 {
        sc.frames_drawn = sc.frames_drawn.wrapping_add(1);
    }
    r.game.db_take_screenshot_if_pending();
}
