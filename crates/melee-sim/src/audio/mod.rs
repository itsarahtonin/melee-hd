//! The audio driver's bookkeeping, which is simulation (`docs/architecture.md`): playing a
//! sound returns a handle game code keeps, and which voices are free, and so the handles new
//! sounds get, depends on the driver's frames ending voices. So melee-sim runs HAL's driver
//! ([`driver`]), the synth under it ([`synth`]) and the AX library's voice allocation
//! ([`ax`]) as the original does, on the schedule ssbm-rs's audio interrupts keep relative to
//! engine ticks ([`clock`]). Mixing and output are the presentation layer's: it reads the
//! voices' parameter blocks, which describe exactly what the DSP would play.

pub mod ax;
pub mod bank;
pub mod boot;
pub mod clock;
pub mod devcom;
pub mod driver;
pub mod dsp;
pub mod fst;
pub mod heap;
pub mod mix;
pub mod stream;
pub mod synth;

use melee_data::archive::Archives;

pub use clock::HwLog;

use crate::game::handles::CodeRef;

/// `HSD_SynthCallback`, the AX user callback the synth registers.
pub const SYNTH_CALLBACK: CodeRef = CodeRef(0x8038_ABD4);

/// Everything the audio driver keeps.
#[derive(melee_derive::CloneFrom, Debug, Default, melee_derive::StateEq)]
pub struct Audio {
    pub ax: ax::Ax,
    pub synth: synth::Synth,
    pub driver: driver::Driver,
    /// The device command queue the music stream and sound bank loads read through.
    pub devcom: devcom::DevCom,
    /// The audio heap the queue's nodes and the banks' effect groups live in.
    pub heap: heap::Heap,
    /// Time the audio code's hardware accesses take, for the timeline (empty between its
    /// steps).
    pub hw: HwLog,
    /// Which of ssbm-rs's DSP models the voices follow.
    pub dsp: dsp::DspModel,
    /// How fast the disc reads (a match setting, `vs_match::Settings::disc`).
    pub disc: clock::DiscSpeed,
    /// The game's audio library's state (`melee/lb/lbaudio_ax.c`).
    pub lb: crate::lb::audio::LbAudio,
    /// The two languages' sound banks (`smash2.sem` in `/audio/` and `/audio/us/`), by
    /// `LANG_JP` and `LANG_US`: disc files the session read, which a language change loads.
    pub lang_banks: [Option<crate::lb::audio::SoundBank>; 2],
    /// When audio frames run; none where the state came without a timeline (a single
    /// captured call), and no frame runs then.
    pub clock: Option<clock::Clock>,
    /// The preload cache, its heaps and their blocks, whose reads and callbacks run on the
    /// timeline (`lb::dvd`); none outside a session from power-on, where the boot's first
    /// scene's preloads are the fixed list in [`devcom::DevCom::preloads`].
    pub dvd: Option<crate::lb::dvd::Dvd>,
    /// How much later than Slippi's playback boot in ssbm-rs the boot reached the audio
    /// setup ([`boot::BootTimes`]): 0 for a replay's boot or a console's with no card,
    /// [`boot::CONSOLE_BOOT_DELAY`] for a console's with one.
    pub boot_delay: u64,
    /// Whether the boot is a console's own (a session's), not Slippi's playback: the arena
    /// has no bootloader's heap below the audio's.
    pub console: bool,
    /// The movie player (`lb::mthp`), whose reads and alarm run on the timeline.
    pub movie: crate::lb::mthp::MoviePlayer,
    /// The save's writer, whose steps the game's own waits run (`lb_8001CC84`).
    pub card_writer: crate::lb::save::Writer,
    /// When the interrupt handler running now started, while one runs: its log's times
    /// count from there (none in the game's own code, whose times count from the timeline's).
    pub hw_base: Option<u64>,
    /// The console's clock at power-on, in time base ticks from 2000-01-01, which the
    /// timeline the boot's audio setup starts takes ([`clock::Clock::tb_power_on`]): a
    /// session's (`session::Setup::power_on`), 0 for a replay's console.
    pub power_on: u64,
    /// Whether the console's SRAM sets mono sound (`OSGetSoundMode` 0, its flags without
    /// the stereo bit: `session::Setup::sram_flags`); ssbm-rs's console, a replay's
    /// included, is in stereo.
    pub mono: bool,
    /// Presentation output, not state: when the presentation turns it on, each frame's mix
    /// and each ARAM write is recorded here for it to mix (`mix::MixLog`). A clone starts
    /// without it and a restore leaves it alone.
    #[clone_from(keep)]
    pub mix: Option<mix::MixLog>,
}

impl Audio {
    /// `__AXOutNewFrame`, an AX frame as far as it decides voices: the parameter blocks'
    /// sync (which drops voices past the DSP's budget), the dropped voices' callbacks, the
    /// user callback (the synth's frame, and the driver's in it) and the next command list's
    /// cost. The aux effects' processing and the DSP's mix are presentation.
    #[doc(alias = "__AXGetNumVoices")]
    #[doc(alias = "__AXGetCommandListAddress")]
    #[doc(alias = "__AXOutNewFrame")]
    pub fn ax_frame(&mut self, data: &Archives) {
        let pre = self.mix.is_some().then(|| mix::PreSync::of(&self.ax));
        self.ax.sync_pbs(0);
        // `__AXGetCommandListAddress`: the list the DSP is handed, and the next one.
        self.ax.list_position ^= 1;
        if let (Some(log), Some(pre)) = (&mut self.mix, &pre) {
            log.push_frame(&self.ax, pre);
        }
        // The DSP runs the command list as the mail hands it over.
        if self.dsp == dsp::DspModel::Samples {
            self.ax.dsp_frame();
        }
        self.service_callback_stack();
        match self.ax.user_callback {
            None => {}
            Some(SYNTH_CALLBACK) => self.synth_frame(data),
            Some(o) => panic!("AX user callback {:#010x} isn't ported", o.0),
        }
        self.ax.next_frame();
        if let Some(log) = &mut self.mix {
            log.next_list(&self.ax);
        }
        self.ax.out_frame = (self.ax.out_frame + 1) & 1;
        if self.mix.is_some() {
            mix::notify_frame(self, data);
        }
    }

    /// `__AXServiceCallbackStack`, with the dropped voices' callbacks reaching the synth.
    pub fn service_callback_stack(&mut self) {
        let mut dropped = Dropped::default();
        self.ax
            .service_callback_stack(&mut |_, cb, v| dropped.push(cb, v));
        // Each callback ran before its voice was freed; dropcallback doesn't touch the AX
        // library's stacks, so running them after in the same order is the same.
        for &(cb, v) in dropped.list() {
            match cb {
                ax::DROP_CALLBACK => self.synth_drop(v),
                other => panic!("AX voice callback {:#010x} isn't ported", other.0),
            }
        }
    }

    /// The archives this audio names, numbered in `theirs`, numbered in `ours` instead (each
    /// found or shared there, [`Archives::share`]): the disc files the device command queue
    /// reads, the sound banks and the movie's file. Audio handed between two games with their
    /// own archives (`game::live`) keeps them so.
    pub fn rehome(&mut self, theirs: &Archives, ours: &mut Archives) {
        let mut id = |a: &mut melee_data::archive::ArchiveId| *a = ours.share(theirs, *a);
        for f in &mut self.devcom.files {
            id(&mut f.1);
        }
        if let Some(b) = &mut self.driver.bank {
            id(b);
        }
        for (b, _) in self.driver.freed_banks.iter_mut().flatten() {
            id(b);
        }
        for b in self.lang_banks.iter_mut().flatten() {
            id(&mut b.archive);
        }
        if let Some(f) = &mut self.movie.file {
            id(f);
        }
    }

    /// Goes on as the audio `console` stands, its archives this game's already
    /// ([`Audio::rehome`]): the console's driver, synth, AX library, sound banks, audio heap,
    /// device command queue and music stream, game audio library, movie player and save writer,
    /// and its timeline ([`clock::Clock::take_up`]), with the presentation's mix log it carries.
    /// The preload cache stays this game's (`lb::dvd`, whose presence the game's code reads as
    /// a session's: a live match has none, as playback's match doesn't), with its copy alarms
    /// on the timeline; so no read of the console's may be queued for it (`game::live`).
    pub fn take_up(&mut self, console: Audio) {
        let mut a = console;
        if let Some(cb) = a
            .devcom
            .queued_callbacks()
            .find(|&c| c == devcom::cb::PRELOADED || c == devcom::cb::COMPACT_STEP)
        {
            panic!(
                "the console's preload cache has a read queued ({:#010x}), which the audio handed over can't take with it",
                cb.0
            );
        }
        match (self.clock.as_mut(), a.clock.as_mut()) {
            (Some(mine), Some(theirs)) => {
                mine.take_up(theirs);
                std::mem::swap(mine, theirs);
            }
            (None, Some(theirs)) => theirs
                .events
                .retain(|e| e.kind != clock::EventKind::CopyAlarm),
            _ => {}
        }
        a.dvd = self.dvd.take();
        // The disc files this game named for the queue to read that the console's didn't (a
        // match's songs, Mushroom Kingdom's fast one among them): the frontend's bytes, not
        // the console's state.
        for f in &self.devcom.files {
            if !a.devcom.files.iter().any(|g| g.0 == f.0) {
                a.devcom.files.push(*f);
            }
        }
        *self = a;
    }

    /// Runs the timeline up to the next tick's game code, with the audio frames before it.
    pub fn tick_start(&mut self, data: &Archives) {
        self.with_clock(data, |c, f| c.tick_start(f));
    }

    /// The end of a tick's game code.
    pub fn tick_end(&mut self, data: &Archives) {
        self.with_clock(data, |c, f| c.tick_end(f));
    }

    /// Game code outside the timeline's model (a scene's end and the next one's entry) ran
    /// until time `tb`: what came due by then runs.
    pub fn clock_catch_up(&mut self, data: &Archives, tb: u64) {
        self.with_clock(data, |c, f| c.catch_up(tb, f));
    }

    /// The audio frames of a stretch of code outside the timeline's model, by when their
    /// driver callbacks ran.
    pub fn clock_place_audio_frames(&mut self, data: &Archives, callbacks: &[u64]) {
        self.with_clock(data, |c, _| c.place_audio_frames(callbacks));
    }

    /// A scene's loop ends, and the next scene's preparation runs.
    pub fn end_scene_loop(&mut self, data: &Archives) {
        self.with_clock(data, |c, f| c.end_scene_loop(f));
    }

    /// A scene's loop ends, its last round having copied a frame or not
    /// ([`clock::Clock::end_scene_loop_after`]).
    pub fn end_scene_loop_after(&mut self, data: &Archives, copied: bool) {
        self.with_clock(data, |c, f| c.end_scene_loop_after(copied, f));
    }

    /// A round's display pass is about to run ([`clock::Clock::render_start`]).
    pub fn render_start(&mut self, data: &Archives) {
        self.with_clock(data, |c, f| c.render_start(f));
    }

    /// A scene's loop starts.
    pub fn start_scene_loop(&mut self, data: &Archives) {
        self.with_clock(data, |c, f| c.start_scene_loop(f));
    }

    /// Time the game's code spends at the hardware (`ticks` of register reads and waits the
    /// model doesn't follow one by one), its interrupts taken as they come due.
    pub fn clock_read(&mut self, data: &Archives, ticks: u64) {
        self.with_clock(data, |c, f| c.pass(ticks, f));
    }

    /// The save's writer's card work outside the game's waits (a scene's end finishing it).
    pub fn clock_card_work(&mut self, data: &Archives, work: clock::CardWork) {
        self.with_clock(data, |c, f| c.card_work(work, f));
    }

    /// Register reads of the game's ([`clock::Clock::reg_reads`]).
    pub fn clock_reg_reads(&mut self, data: &Archives, reads: u64) {
        self.with_clock(data, |c, f| c.reg_reads(reads, f));
    }

    /// A memory card transfer's interrupt chain ([`clock::Clock::card_chain`]).
    pub fn clock_card_chain(&mut self, data: &Archives, chain: clock::CardChain) {
        self.with_clock(data, |c, f| c.card_chain(chain, f));
    }

    /// A wait point of the game's ([`clock::Clock::wait_point`]).
    pub fn clock_wait(&mut self, data: &Archives) {
        self.with_clock(data, |c, f| c.wait_point(f));
    }

    /// An ARAM load of `len` bytes inside a tick.
    pub fn aram_load(&mut self, data: &Archives, len: u32) {
        self.with_clock(data, |c, f| c.aram_load(len, f));
    }

    pub(crate) fn with_clock(
        &mut self,
        data: &Archives,
        run: impl FnOnce(&mut clock::Clock, &mut dyn clock::Frames),
    ) {
        let Some(mut c) = self.clock.take() else {
            return;
        };
        let mut f = Running { audio: self, data };
        run(&mut c, &mut f);
        self.clock = Some(c);
    }
}

/// Voices the AX library dropped, with their callbacks, run once it's done: at most every
/// voice, kept without allocating.
pub(crate) struct Dropped {
    list: [(CodeRef, ax::VoiceId); ax::VOICES],
    len: usize,
}

impl Default for Dropped {
    fn default() -> Self {
        Dropped {
            list: [(CodeRef(0), 0); ax::VOICES],
            len: 0,
        }
    }
}

impl Dropped {
    pub(crate) fn push(&mut self, cb: CodeRef, v: ax::VoiceId) {
        self.list[self.len] = (cb, v);
        self.len += 1;
    }

    pub(crate) fn list(&self) -> &[(CodeRef, ax::VoiceId)] {
        &self.list[..self.len]
    }
}

/// The audio state and the data its frames read, as the timeline's owner.
struct Running<'a> {
    audio: &'a mut Audio,
    data: &'a Archives,
}

impl Running<'_> {
    fn dvd(&mut self) -> &mut crate::lb::dvd::Dvd {
        self.audio.dvd.as_mut().expect("the preload cache")
    }
}

impl clock::Frames for Running<'_> {
    fn audio_frame(&mut self, base: u64) -> HwLog {
        self.audio.hw = HwLog::at(base);
        self.audio.ax_frame(self.data);
        std::mem::take(&mut self.audio.hw)
    }

    fn disc_done(&mut self, base: u64) -> HwLog {
        self.audio.hw = HwLog::at(base);
        if self.audio.driver.reading_bank {
            // `fn_8038DA5C`, the sound bank read's callback.
            self.audio.driver.reading_bank = false;
        } else {
            self.audio.devcom_dvd_done(self.data);
        }
        std::mem::take(&mut self.audio.hw)
    }

    fn aram_done(&mut self, base: u64) -> HwLog {
        self.audio.hw = HwLog::at(base);
        self.audio.devcom_aram_done(self.data);
        std::mem::take(&mut self.audio.hw)
    }

    fn movie_alarm(&mut self, base: u64) -> HwLog {
        self.audio.hw = HwLog::at(base);
        self.audio.movie.alarm();
        std::mem::take(&mut self.audio.hw)
    }

    fn copy_alarm(&mut self, base: u64) -> HwLog {
        self.audio.hw = HwLog::at(base);
        self.audio.copy_alarm(self.data);
        std::mem::take(&mut self.audio.hw)
    }

    fn handler_at(&mut self, now: Option<u64>) {
        self.audio.hw_base = now;
    }

    fn take_log(&mut self) -> HwLog {
        std::mem::take(&mut self.audio.hw)
    }

    fn pad_alarm(&mut self, now: u64) -> (u64, [bool; 2]) {
        crate::lb::save::alarm_card_probes(now)
    }

    fn game_wait(&mut self, now: u64) -> Option<clock::CardWork> {
        self.audio.card_writer.wait(now)
    }

    fn game_wait_done(&mut self, now: u64) {
        self.audio.card_writer.step_done(now);
    }

    fn card_ext(&mut self, now: u64, transfer: bool) -> u64 {
        crate::lb::save::card_ext(now, transfer)
    }

    fn card_unmounted(&mut self) {
        crate::lb::save::detach();
    }

    fn done(&mut self, w: clock::Wait) -> bool {
        let b = &self.audio.synth.banks;
        match w {
            clock::Wait::FileLoaded => self.audio.devcom.file_loaded,
            clock::Wait::SfxQueueRoom => b.load_count < 6,
            clock::Wait::SfxLoadsDone => b.load_count == 0,
            clock::Wait::BankRead => !self.audio.driver.reading_bank,
            clock::Wait::StreamIdle => self.audio.synth.stream.busy == 0,
            clock::Wait::Preloaded(n) => self.audio.devcom.preloaded >= n,
            clock::Wait::PreloadFile(e) => self.dvd().file_state(e) != 1,
            clock::Wait::HeapReleased(h) => !self.dvd().release_heap(h),
            clock::Wait::StaleReleased(h) => !self.dvd().release_stale(h),
            clock::Wait::ClassLoaded(m) => self.dvd().class_pending(m) != 1,
            clock::Wait::MovieIdle => self.audio.movie.in_flight == 0,
            clock::Wait::BanksMoved => b.moving == 0,
        }
    }
}
