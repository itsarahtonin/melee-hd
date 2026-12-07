//! The native save: the memory card in slot A as the game sees it, answering `lbcardnew`'s
//! task lists (`lb_8001BD34` and its kin) through `melee-save`, which runs the HSD card layer
//! and the SDK's CARD library on the card's image as the console does. The card itself is the
//! console's device, not game state: the frontend owns it and lends it to each step
//! ([`CardLent`]), as the allocator model is lent ([`crate::hsd::heap::Lent`]). What the game
//! keeps of a task list (its results, the work areas it allocated) is state ([`CardTasks`]).
//!
//! A task list's card and HSD calls complete at once, as on ssbm-rs's emulated card, whose
//! erases and programs finish immediately; the original runs them a step per
//! `lbCardNew_CompleteNextTask`, each step a wait point (`hsd_803AAA48`) where time passes and
//! interrupts are taken. So a list the game waits on takes time on the audio timeline: as
//! long as ssbm-rs's card takes, measured per list and outcome ([`CardTime`]).

use std::cell::RefCell;

use crate::audio::clock::{CARD_ERASE, CARD_STAMP, CardChain, CardWork, TB_HZ};

use melee_save::tasks::{Run, Task, lists};
use melee_save::{Card, Clock, Console};

use super::super::game::code::unported_call;
use super::super::game::mirror::{Export, Mem, MemMut, Mirror};
use super::super::game::state::Running;

mod types;

pub use types::{
    ChallengerRecords, FighterData, FighterRecords, GamePrefs, GmCardData, GmSaveData, GmStats,
    MessageRecords, NameTagData, NameTagDataBank, StageUnlockRecords, TrophyRecords,
};

/// `lbCardResult`s the game tests.
pub mod result {
    pub use melee_save::tasks::lb::*;
    /// `LbCardResult_Busy`: a task list still running.
    pub const BUSY: i32 = 11;
}

/// One of the console's two card slots: the card in it, if one is, and the console's flash ID
/// for the slot, which a card's serial must match (a slot of the card library's, `chan`).
#[derive(melee_derive::CloneFrom, Debug, Default, PartialEq)]
pub struct CardSlot {
    pub card: Option<Card>,
    pub console: Console,
    /// When the card is out of the slot, on the time base: from the first time to the second
    /// (or for good), an input of the session's ([`crate::game::session::Setup::card_pull`]).
    pub pull: Option<(u64, Option<u64>)>,
    /// `__EXIProbeStartTime[chan]`: the probe's tenth of a second when it first saw the card
    /// (0 none); the probe answers only from three tenths later, the card settled.
    pub probe_start: u32,
    /// The slot's channel is attached (`Ecb[chan].state`'s `EXI_STATE_ATTACHED`): from a task
    /// list's mount to its unmount.
    pub attached: bool,
    /// `Ecb[chan].idTime`: the probe's tenth of a second when the card's ID was read
    /// (`EXIGetID`), which a probe that finds it settled reads again when this isn't its
    /// start (0 once the card changed).
    pub id_time: u32,
    /// When a probe of the channel unattached last looked at its insertion interrupt
    /// (EXTINT), which pulling the card out or putting it back raises, on the time base.
    pub extint_seen: u64,
    /// The card was pulled out while a list had the channel attached: the insertion
    /// interrupt's handler (`EXTIntrruptHandler`, `__CARDExtHandler`) detached it, and the
    /// list's next call of the CARD library finds no card ([`card_ext`]).
    pub lost: bool,
}

/// The console's memory card slots (A, then B), and what the card library keeps across them:
/// the console's device, lent to a step.
#[derive(melee_derive::CloneFrom, Debug, Default, PartialEq)]
pub struct CardDevice {
    pub slots: [CardSlot; 2],
    /// Whether the card layer's step is a wait point: on ssbm-rs's console, when a card was
    /// in either slot at power-on (its runner hooks `hsd_803AAA48` then). Only then does
    /// ssbm-rs run the CARD library and its probes of the slots; without, it stands in for
    /// them, and they take no time.
    pub waits: bool,
    /// What the code's time base reads (`OSGetTime`) add to the timeline's: the console's
    /// clock at power-on, in time base ticks from 2000-01-01
    /// ([`crate::game::session::Setup::power_on`]). The probe's tenths and the library's
    /// stamps on the card's directory read it.
    pub time_offset: u64,
    /// `OSGetFontEncode` has read the video interface's register, and keeps the answer: the
    /// first mount whose ID passes its checksums reads it (`VerifyID`).
    pub font_encode_known: bool,
    /// The CARD library's work area (`CARDMount`'s, `lbCardNew_AllocWorkArea`'s block), 0 for
    /// none: where a mount reads the card's system sectors, which the heap's image takes.
    pub work_area: u32,
}

/// What a list left in the CARD library's work area (`Run::work`), into the heap's image at
/// the work area's block (docs/engine.md, a session's heap leftovers): a later scene's
/// objects over the freed block read the card's system sectors there.
fn lay_work_area(work_area: u32, run: &mut Run) {
    if let Some(w) = run.work.take()
        && work_area != 0
    {
        crate::hsd::heap::with(|h| h.image.put(work_area, &w));
    }
}

/// The CARD library's work area for the lent device's mounts ([`CardDevice::work_area`]), if a
/// device is lent.
fn set_work_area(addr: u32) {
    LENT.with(|l| {
        if let Some(d) = l.borrow_mut().as_mut() {
            d.work_area = addr;
        }
    });
}

/// Time base ticks a hardware register's read takes on ssbm-rs's console, and a read of the
/// time base (`OSGetTime`).
pub const EXI_READ: u64 = 8;
pub const TIME_READ: u64 = 16;
/// Time base ticks of `EXIGetID` reading a card's ID when it isn't known, counted from
/// ssbm-rs's ports of it and its callees: its two `__EXIProbe`s (48), the interrupts' clear
/// and the insertion interrupt's unmask (16), the select (16), a command written and one read
/// back, each waited for (`EXISync`: 16 and 24, with `__OSGetDIConfig`'s register), the
/// deselect with its probe (24), and the detach's mask (8).
pub const ID_READ: u64 = 152;

impl CardSlot {
    /// Whether the card is in the slot at time base `now`.
    pub fn present(&self, now: u64) -> bool {
        self.card.is_some()
            && !self
                .pull
                .is_some_and(|(out, back)| now >= out && back.is_none_or(|b| now < b))
    }

    /// `EXIProbe(chan)` at `now` (`time_offset` the clock at power-on): whether a card
    /// answers, and the time the probe takes on ssbm-rs's console. `__EXIProbe` reads the
    /// channel's status register; attached, that is all, and a card in answers. Unattached,
    /// an insertion interrupt a pull or an insertion raised is read again and cleared,
    /// forgetting the probe's start and the ID; no card (no EXT bit in the first read: the
    /// device line, which reads add only while a card is in) forgets them too; a card reads
    /// the time (`OSGetTime`), and answers once seen for three tenths of a second. A card that
    /// answers with its ID forgotten has it read (`EXIGetID`).
    pub fn exi_probe_timed(&mut self, now: u64, time_offset: u64) -> (bool, u64) {
        let mut time = EXI_READ;
        let present = self.present(now);
        if self.attached {
            return (present, time);
        }
        if self.extint(now) {
            time += EXI_READ;
            self.probe_start = 0;
            self.id_time = 0;
        }
        self.extint_seen = now;
        if !present {
            self.probe_start = 0;
            self.id_time = 0;
            return (false, time);
        }
        time += TIME_READ;
        let tenths = probe_tenths(now, time_offset);
        if self.probe_start == 0 {
            self.probe_start = tenths;
        }
        let answers = tenths.wrapping_sub(self.probe_start) as i32 >= 3;
        if answers && self.id_time != self.probe_start {
            time += ID_READ;
            self.id_time = self.probe_start;
        }
        (answers, time)
    }

    /// Whether the card is pulled out or put back at `now`.
    fn edge_at(&self, now: u64) -> bool {
        self.card.is_some()
            && self
                .pull
                .is_some_and(|(out, back)| out == now || back == Some(now))
    }

    /// Whether the card was pulled out or put back since the channel's insertion interrupt
    /// was last looked at.
    fn extint(&self, now: u64) -> bool {
        let Some((out, back)) = self.pull else {
            return false;
        };
        self.card.is_some()
            && [Some(out), back]
                .into_iter()
                .flatten()
                .any(|b| self.extint_seen < b && b <= now)
    }
}

impl CardDevice {
    /// Slot A's card.
    pub fn card(&self) -> Option<&Card> {
        self.slots[0].card.as_ref()
    }

    /// `EXIProbe(chan)` at `now` ([`CardSlot::exi_probe_timed`]).
    pub fn exi_probe_timed(&mut self, chan: usize, now: u64) -> (bool, u64) {
        let offset = self.time_offset;
        self.slots[chan].exi_probe_timed(now, offset)
    }

    /// A list's mount attaching slot `chan`'s channel: the time its check's read of the font
    /// encoding takes, the first time a card's ID gets that far (`VerifyID`'s
    /// `OSGetFontEncode`, which keeps the answer).
    fn attach(&mut self, chan: usize) -> u64 {
        let slot = &mut self.slots[chan];
        slot.attached = true;
        let read = !self.font_encode_known && slot.card.as_ref().is_some_and(id_valid);
        self.font_encode_known |= read;
        if read { EXI_READ } else { 0 }
    }

    /// `CARDProbeEx(chan)` at `now`, interrupts off: the slot's probe and, for a card that
    /// answers, its ID's (`EXIGetID`, a second probe, reading the ID when it isn't known).
    /// Whether the card answered, and the time.
    fn probe_ex(&mut self, chan: usize, now: u64) -> (bool, u64) {
        let (card, probe) = self.exi_probe_timed(chan, now);
        let id = if card {
            self.exi_probe_timed(chan, now + probe).1
        } else {
            0
        };
        (card, probe + id)
    }
}

/// `__EXIProbe`'s count of tenths of a second at timeline time `now`, on the code's time base
/// (`time_offset` the clock at power-on): `OSGetTime` in milliseconds over 100, plus one, in
/// the word it keeps (`__EXIProbeStartTime`).
pub fn probe_tenths(now: u64, time_offset: u64) -> u32 {
    (((now + time_offset) / (TB_HZ / 1000) / 100) as u32).wrapping_add(1)
}

/// The insertion interrupt's handler (`EXTIntrruptHandler` with `__CARDExtHandler`) on slot
/// A's channel (OS interrupt 11) and slot B's (14): the channel's three interrupts masked (a
/// register read), its status register written, and the card library's callback cleared
/// (`EXISetExiCallback`), which on slot A masks the third channel's interrupt too (a second
/// register read), as ssbm-rs's probe of slot B's pull logs it
/// (`local/research/card-chain/slotb-pull-saveb.log`: 8 ticks).
pub const EXT_HANDLER: [u64; 2] = [2 * EXI_READ, EXI_READ];

/// A video field's start at `now`, where a card is pulled out or put back (ssbm-rs's
/// `CARD_REMOVE`, at a field's start): a channel a list has attached raises its insertion
/// interrupt (`EXIAttach` unmasks it), whose handler detaches the channel and the card
/// ([`CardSlot::lost`]). Its handler's time, delivered after the transfers' interrupts and
/// before the disc's and the retrace's; none when no attached slot's card comes or goes.
/// `transfer`: a card transfer's chain is running, which the handler would end with no card
/// (`__CARDExtHandler`'s callback): not ported, as no session pulls a card mid-transfer.
pub fn card_ext(now: u64, transfer: bool) -> u64 {
    LENT.with(|l| {
        let mut l = l.borrow_mut();
        let Some(dev) = l.as_mut() else {
            return 0;
        };
        let mut time = 0;
        for (chan, slot) in dev.slots.iter_mut().enumerate() {
            if !(slot.attached && slot.edge_at(now)) {
                continue;
            }
            if transfer {
                unported_call(&format!(
                    "slot {chan}'s card pulled out or put back in the middle of a transfer"
                ));
            }
            slot.attached = false;
            slot.lost = true;
            time += EXT_HANDLER[chan];
        }
        time
    })
}

/// A list the game waits on whole, or the save's writer, whose card went in the middle:
/// not ported (no session pulls the card there).
pub(crate) fn refuse_lost(chan: usize, what: &str) {
    if with_device(|dev| dev.slots[chan].lost) {
        unported_call(&format!(
            "slot {chan}'s card pulled out in the middle of {what}"
        ));
    }
}

/// The pad alarm's handler's card probes at `now` (`fn_800195FC`'s `lb_8001C600` and
/// `lbSnap_8001D2BC`: `CARDProbe` of slot A twice, then of slot B): their time, and whether
/// each slot's card answered. On ssbm-rs's console without a card at power-on they take none,
/// as without a session's card device (a replay's).
pub fn alarm_card_probes(now: u64) -> (u64, [bool; 2]) {
    LENT.with(|l| {
        let mut l = l.borrow_mut();
        let Some(dev) = l.as_mut().filter(|d| d.waits) else {
            return (0, [false; 2]);
        };
        let (card, first) = dev.exi_probe_timed(0, now);
        let (again, second) = dev.exi_probe_timed(0, now + first);
        debug_assert_eq!(card, again, "slot A's two probes in one alarm differ");
        let (card_b, third) = dev.exi_probe_timed(1, now + first + second);
        (first + second + third, [card, card_b])
    })
}

thread_local! {
    static LENT: RefCell<Option<CardDevice>> = const { RefCell::new(None) };
    /// True while a card operation inside [`with_device`] may be mutating the card image bytes
    /// persisted on exit (`CardDevice::card()`). Auxiliary EXI/attach metadata (`card_ext`,
    /// `set_work_area`, `alarm_card_probes`) runs outside this flag without modifying card image
    /// bytes, so unwinding while `false` preserves a consistent card image for exit persistence.
    static IN_CARD_OP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `f` with a copy of the lent card device in its place (a probe's run), the device put
/// back as it was after.
pub fn with_card_copy<R>(f: impl FnOnce() -> R) -> R {
    struct Guard(Option<CardDevice>, bool);
    impl Drop for Guard {
        fn drop(&mut self) {
            LENT.with(|l| *l.borrow_mut() = self.0.take());
            IN_CARD_OP.with(|f| f.set(self.1));
        }
    }
    let _guard = Guard(
        LENT.with(|l| l.borrow().clone()),
        IN_CARD_OP.with(|f| f.get()),
    );
    f()
}

/// A step's loan of the card device to the thread.
#[must_use]
pub struct CardLent(bool);

impl CardLent {
    pub fn take(dev: &mut Option<CardDevice>) -> CardLent {
        let lent = LENT.with(|l| l.borrow().is_none()) && dev.is_some();
        if lent {
            IN_CARD_OP.with(|f| f.set(false));
            LENT.with(|l| *l.borrow_mut() = dev.take());
        }
        CardLent(lent)
    }

    pub fn give_back(self, dev: &mut Option<CardDevice>) {
        if self.0 {
            IN_CARD_OP.with(|f| f.set(false));
            *dev = LENT.with(|l| l.borrow_mut().take());
        }
        std::mem::forget(self);
    }

    /// Returns the lent card device to `dev` during unwind only if no card operation was
    /// interrupted mid-mutation, preserving the last consistent card image for exit persistence.
    pub fn give_back_on_unwind(self, dev: &mut Option<CardDevice>) {
        if self.0 {
            let interrupted = IN_CARD_OP.with(|f| f.replace(false));
            let taken = LENT.with(|l| l.borrow_mut().take());
            if !interrupted {
                *dev = taken;
            }
        }
        std::mem::forget(self);
    }
}

impl Drop for CardLent {
    fn drop(&mut self) {
        if self.0 {
            IN_CARD_OP.with(|f| f.set(false));
            LENT.with(|l| l.borrow_mut().take());
        }
    }
}

/// The save file as the lent card holds it now, a `.gci`: none without a lent card, or with
/// no save file on it.
pub fn lent_save_gci() -> Option<Vec<u8>> {
    LENT.with(|l| {
        let l = l.borrow();
        let dev = l.as_ref()?;
        let slot = &dev.slots[0];
        let mut card = slot.card.clone()?;
        let mut clock = melee_save::card::Clock::at(0);
        let (m, r) = card.mount(&slot.console, &mut clock);
        if r < 0 {
            return None;
        }
        let file = m.open(melee_save::melee::FILENAME).ok()?;
        melee_save::gci::Gci::from_card(&m, file)
            .ok()
            .map(|g| g.to_bytes())
    })
}

/// `OSGetFontEncode` outside a mount: the time of its read of the video interface's register
/// the first time (it keeps the answer), none after.
pub(crate) fn font_encode_read() -> u64 {
    with_device(|dev| {
        let read = !dev.font_encode_known;
        dev.font_encode_known = true;
        if read { EXI_READ } else { 0 }
    })
}

/// The lent device, if a step has it: what `f` makes of it.
fn with_device<R>(f: impl FnOnce(&mut CardDevice) -> R) -> R {
    LENT.with(|l| {
        let mut l = l.borrow_mut();
        let dev = l
            .as_mut()
            .expect("a card task without the console's card device (a session lends it)");
        let prev = IN_CARD_OP.with(|flag| flag.replace(true));
        let out = f(dev);
        IN_CARD_OP.with(|flag| flag.set(prev));
        out
    })
}

/// What `lbcardnew`'s state keeps that the game reads: the work areas' addresses
/// (`lbCardNew_AllocWorkArea`) and the last list's per-file results (`unk_38`'s
/// `lb_error`, which `lb_8001B6E0` reads). The rest of its state (the task array, the HSD
/// layer's `CardState`, the CARD library's control blocks) is the card layers', which the
/// native save replaces: no game code reads it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, melee_derive::StateEq)]
pub struct CardTasks {
    pub work_area: u32,
    pub lib_area: u32,
    /// Each logical file's last result as `lbCardResult` (`unk_38[i].lb_error`), 16 for
    /// none (`resetState`).
    pub file_errors: [i32; 9],
    /// `saved_error`: the result the last list the album or Camera Mode stepped through ended
    /// on, which `lbCardNew_CompleteNextTask` returns with no list running. (The lists the
    /// game waits on whole end on it too; nothing asks for theirs after.)
    pub saved_error: i32,
}

/// How a task list the game waits on spends time on ssbm-rs's card: the mount's probe and
/// transfers, run at once from the list's start, then each call of
/// `lbCardNew_CompleteNextTask` until the list ends (a wait point, `hsd_803AAA48`, and that
/// step's transfers), then the unmount. The transfers are the CARD library's EXI commands,
/// which on ssbm-rs's card finish at once: a read is a chain of 512-byte segments, each issued
/// by the last one's transfer-complete interrupt's handler with interrupts off
/// ([`crate::audio::clock::Clock::card_chain`]). ssbm-rs's probe of the boot's load (every
/// interrupt change, EXI transfer, event and interrupt delivery, `local/research/card-chain`)
/// gives each part's time; the steps were counted from its runs of the recorded sessions
/// (`CARD_STEPS`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardTime {
    /// `lb_8001BD34` loading the save. With the file opened (intact or damaged): the
    /// mount, then 23 steps: the check and the open (no transfer: they run from what the
    /// mount read), twenty block reads (steps 2 to 13 and 15 to 22: the file's eleven blocks,
    /// a block a step, twice over for the data kept twice and the spare), steps 14 and 23
    /// none. Without (no file, a full card, a broken one): the mount and the check.
    Load,
    /// A list that only mounts the card and looks at its directory (`lb_8001C2D8` looking
    /// for another game's file, `lb_8001C87C` probing for the save): the mount, then one
    /// step (the check, the free blocks and the open run from what the mount read). An open
    /// that finds its file reads it whole (`hsd_803B2550`'s load, a block a step), and the
    /// list ends in the step after the last.
    Mount,
}

/// A step's transfers after its wait point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// None: the step runs from what the card layers already read.
    Idle,
    /// A block's read (`CARDReadAsync` of 0x2000 bytes: sixteen segments).
    Block,
}

/// The mount (`taskMount`, `CARDMountAsync`) with interrupts off from its attach (two probes
/// of the slot) through `DoMount`'s status commands (the status cleared and read, the card's
/// interrupt enabled) to its first segment's DMA, after `CARDProbeEx`'s probes: 384 ticks.
pub const MOUNT_FIRST: u64 = 384;
/// The mount's reads: the ID, both directories and both allocation tables, 0x2000 bytes each.
pub const MOUNT_SEGMENTS: u32 = 80;
/// The last segment's handler, its deselect and the mount's callbacks (`__CARDMountCallback`'s
/// `__CARDVerify`), and with them `OSGetFontEncode`'s register read ([`EXI_READ`]) the first
/// time an ID gets that far ([`CardDevice::font_encode_known`]): ssbm-rs's probe has 72 for
/// the boot's load, 64 for the memory card scene's probe after it and for a broken card's.
pub const MOUNT_TAIL: u64 = 64;
/// A block's read from its step (`hsd_803AAA48` after `CARDFastOpen`): the select (24), three
/// commands 16 apart and the DMA 32 after them, with interrupts off.
pub const BLOCK_FIRST: u64 = 96;
pub const BLOCK_SEGMENTS: u32 = 16;
/// The block's last segment's handler: the deselect and `BlockReadCallback`'s callbacks into
/// the HSD layer.
pub const BLOCK_TAIL: u64 = 64;
/// A block's read from its step.
const BLOCK_READ: CardChain = CardChain::Read {
    first: BLOCK_FIRST,
    segments: BLOCK_SEGMENTS,
    tail: BLOCK_TAIL,
    slot_b: false,
};
/// The mount's reads on slot `chan`, `font` the font encoding's read with the tail
/// ([`MOUNT_TAIL`]).
fn mount_read(chan: usize, font: u64) -> CardChain {
    let first = if chan == 1 {
        MOUNT_FIRST - MOUNT_FIRST_SLOT_B
    } else {
        MOUNT_FIRST
    };
    CardChain::Read {
        first,
        segments: MOUNT_SEGMENTS,
        tail: MOUNT_TAIL + font,
        slot_b: false,
    }
}
/// A sector the save's list writes from its step (`CARDWriteAsync` of 0x2000 bytes, with
/// interrupts off): its erase, its 64 pages, then from `CARDWrite`'s `WriteCallback` the file's
/// directory entry stamped and the directory written (`__CARDUpdateDir`: its sector erased and
/// programmed), all in the step's call, as ssbm-rs's probe of a save's writes logs each one
/// (40,480 ticks with nothing due, `local/research/card-chain/write-*.log`). No table is
/// written: a write's blocks are already the file's (`__CARDUpdateFatBlock` runs for a create
/// or a delete).
pub const SECTOR_WRITE: CardChain = CardChain::Write {
    first: CARD_ERASE,
    sectors: 2,
    slot_b: false,
};
/// A status set from its step (`CARDSetStatusAsync`, with interrupts off): the file's
/// directory entry stamped and the directory's sector erased, then programmed. Counted from
/// ssbm-rs's ports (the call reads nothing else of the hardware), with each part's time a
/// save's writes take; no session's save sets a status yet, as each one's header is intact.
pub const STATUS_SET: CardChain = CardChain::Write {
    first: CARD_STAMP + CARD_ERASE,
    sectors: 1,
    slot_b: false,
};
/// A file created from its step (`CARDCreateAsync`, with interrupts off): the allocation
/// table's sector erased and programmed (`__CARDUpdateFatBlock`), then from its callback the
/// new entry stamped and the directory's sector (`__CARDUpdateDir`).
pub const CREATE: CardChain = CardChain::Write {
    first: CARD_ERASE,
    sectors: 2,
    slot_b: false,
};
/// `CARDUnmount` at a list's end (`DoUnmount`: the channel's callback cleared and the channel
/// detached), with interrupts off: 24 in every list ssbm-rs's probe logs (the intact, no-file
/// and broken cards' loads, and the scene's probe).
pub const UNMOUNT: u64 = 24;
/// What the mount's part before its first segment and the unmount take less on slot B, besides
/// the first segment's lock ([`CardChain::on`]): `CARDMount`'s `EXISetExiCallback` and
/// `DoUnmount`'s, each an interrupt mask update ([`crate::audio::clock::SLOT_B_MASK`]).
pub const MOUNT_FIRST_SLOT_B: u64 = crate::audio::clock::SLOT_B_MASK;
pub const UNMOUNT_SLOT_B: u64 = crate::audio::clock::SLOT_B_MASK;

/// [`UNMOUNT`] on slot `chan`.
pub fn unmount_time(chan: usize) -> u64 {
    if chan == 1 {
        UNMOUNT - UNMOUNT_SLOT_B
    } else {
        UNMOUNT
    }
}

impl CardTime {
    /// The steps after the mount's for a list that ended on `result`, whose HSD layer read
    /// `reads` blocks; `None` when no card answered the mount's probe (the list fails there,
    /// before any wait).
    fn steps(self, result: i32, card_in: bool, reads: usize) -> Option<Vec<Step>> {
        if !card_in {
            return None;
        }
        Some(match (self, result) {
            (CardTime::Load, result::READY | result::DAMAGED) => (1..=23)
                .map(|s| match s {
                    1 | 14 | 23 => Step::Idle,
                    _ => Step::Block,
                })
                .collect(),
            (CardTime::Mount, _) | (CardTime::Load, result::BAD_FILE) if reads > 0 => {
                std::iter::once(Step::Idle)
                    .chain(std::iter::repeat_n(Step::Block, reads))
                    .chain(std::iter::once(Step::Idle))
                    .collect()
            }
            (CardTime::Load, result::NO_FILE | result::MALFORMED) | (CardTime::Mount, _) => {
                vec![Step::Idle]
            }
            (CardTime::Load, r) => unported_call(&format!(
                "the card's time over a load that ends on lbCardResult {r}"
            )),
        })
    }
}

/// A step of the save's list at one of the game's waits: its wait point, then `work`.
fn step(work: CardWork) -> CardWork {
    CardWork { step: true, ..work }
}

/// The save list's steps after the mount, from what the HSD layer asked of the card
/// (`run.steps`), and when each file's result changes: at its callback (`fn_8001A0B0`, in
/// the call that sees its request's last transfer done) and at the write task's start
/// (`taskWrite` queueing each file's write). One step a wait, each a
/// `lbCardNew_CompleteNextTask`: the check's and the open's (no transfer, as a load's); each
/// sector transfer after its wait point (a request starts in the call that issues its first
/// transfer, and a later request of the same task in the call its previous one ends in; a
/// read is a chain of segments, as a load's blocks, a write [`SECTOR_WRITE`] and a status
/// set [`STATUS_SET`], each ending in its call); between two tasks, the call that sees the first's last transfer
/// done, runs its callbacks and starts the next (`executeNextTask`, whose requests the HSD
/// layer takes up at its next call); and the list's end, the call that sees its last transfer
/// done, runs the callbacks and unmounts the card ([`UNMOUNT`]).
fn save_steps(chan: usize, run: &Run) -> (Vec<CardWork>, Vec<(usize, usize, i32)>) {
    let idle = step(CardWork::default());
    let mut steps = vec![idle];
    let mut results = Vec::new();
    let mut tasks = 0;
    // Whether the task before made transfers: one that made none (a create list's open
    // finding no file) ends in the call it ran in, which goes on to the next task.
    let mut transfers = false;
    let mut callbacks = run.callbacks.iter();
    for (i, &c) in run.steps.iter().enumerate() {
        match c {
            b't' => {
                if tasks > 0 && transfers {
                    steps.push(idle);
                }
                tasks += 1;
                transfers = false;
                if run.write_queued == Some(i) {
                    let at = steps.len() - 1;
                    for &(file, h) in &run.queued {
                        results.push((at, file, melee_save::tasks::from_hsd(h)));
                    }
                }
            }
            b'k' => {
                let &(arg, h) = callbacks.next().expect("a callback for each k");
                if (0..9).contains(&arg) {
                    results.push((steps.len(), arg as usize, melee_save::tasks::from_hsd(h)));
                }
            }
            b'q' => {}
            b'r' | b'w' | b's' => {
                transfers = true;
                steps.push(step(CardWork {
                    chain: Some(
                        match c {
                            b'r' => BLOCK_READ,
                            b'w' => SECTOR_WRITE,
                            _ => STATUS_SET,
                        }
                        .on(chan),
                    ),
                    ..CardWork::default()
                }))
            }
            b'c' => {
                transfers = true;
                steps.push(step(CardWork {
                    chain: Some(CREATE.on(chan)),
                    ..CardWork::default()
                }))
            }
            other => unreachable!("the HSD layer's log entry {:?}", other as char),
        }
    }
    // The list's end task unmounts the card, detaching the channel after its wait point.
    steps.push(step(CardWork {
        ticks: unmount_time(chan),
        unmount: true,
        ..CardWork::default()
    }));
    (steps, results)
}

/// A task list the game steps through itself, started on the lent card ([`start_list_run`], [`start_list_dry`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, melee_derive::StateEq)]
pub struct CardList {
    /// The list's start, run at once: the mount's probe (`CARDProbeEx`: the slot's and its
    /// ID's) and transfers, and whatever the start's call goes on to (a create's).
    pub start: Vec<CardWork>,
    /// Each later call of `lbCardNew_CompleteNextTask`'s work, after its wait point.
    pub steps: Vec<CardWork>,
    /// Each change of a file's result: the step it comes in, the file and the result.
    pub results: Vec<(usize, usize, i32)>,
    /// The list's result, and whether its mount found the card.
    pub result: i32,
    pub card_in: bool,
}

/// Starts `tasks` on the lent card at `now` with `run`'s files, the library's clock at
/// `seconds`: the list writes what it writes at once, and its steps' time is left for the calls
/// of `lbCardNew_CompleteNextTask` after ([`save_steps`]). A list whose mount finds no card
/// fails there, with no step. The run as the list left it (what its reads wrote into its
/// buffers, each task's result, the HSD layer's log).
pub(crate) fn start_list_run(
    chan: usize,
    run: Run,
    tasks: &[(Task, u32)],
    now: u64,
    seconds: u32,
) -> (CardList, Run) {
    let (list, _, run) = start_list_on(chan, run, tasks, now, seconds, false);
    (list, run)
}

/// [`start_list_run`] on a copy of the card, which stays as it was: for a list whose writes the
/// caller makes at its end ([`finish_list`]), with each of the library's clock reads at the
/// time its step comes to. Also the steps that read the clock (a create's, each sector
/// written and a status set stamp the file's directory entry), in order.
pub(crate) fn start_list_dry(
    chan: usize,
    run: Run,
    tasks: &[(Task, u32)],
    now: u64,
    seconds: u32,
) -> (CardList, Vec<usize>) {
    let (list, stamps, _) = start_list_on(chan, run, tasks, now, seconds, true);
    (list, stamps)
}

/// [`start_list_dry`], with the run as the list left it on the copy.
pub(crate) fn start_list_dry_run(
    chan: usize,
    run: Run,
    tasks: &[(Task, u32)],
    now: u64,
    seconds: u32,
) -> (CardList, Run) {
    let (list, _, run) = start_list_on(chan, run, tasks, now, seconds, true);
    (list, run)
}

/// Runs `tasks` with `run`'s files on slot `chan`'s lent card, the library's clock reading
/// `times` in turn (`seconds` before the first): a list started with [`start_list_dry`], at its
/// end.
pub(crate) fn finish_list(
    chan: usize,
    run: Run,
    tasks: &[(Task, u32)],
    seconds: u32,
    times: &[u32],
) -> i32 {
    finish_list_run(chan, run, tasks, seconds, times).0
}

/// [`finish_list`], with the run as the list left it.
pub(crate) fn finish_list_run(
    chan: usize,
    mut run: Run,
    tasks: &[(Task, u32)],
    seconds: u32,
    times: &[u32],
) -> (i32, Run) {
    let r = with_device(|dev| {
        let mut clock = Clock::at(seconds);
        clock.script = times.iter().copied().collect();
        let slot = &mut dev.slots[chan];
        let console = slot.console.clone();
        let r = run.execute(slot.card.as_mut(), &console, &mut clock, tasks);
        lay_work_area(dev.work_area, &mut run);
        r
    });
    (r, run)
}

fn start_list_on(
    chan: usize,
    mut run: Run,
    tasks: &[(Task, u32)],
    now: u64,
    seconds: u32,
    dry: bool,
) -> (CardList, Vec<usize>, Run) {
    let (card_in, probe) = with_device(|dev| {
        if !dev.waits {
            // No card at power-on: ssbm-rs stands in for the CARD library.
            return (false, 0);
        }
        dev.probe_ex(chan, now)
    });
    let r = with_device(|dev| {
        let mut clock = Clock::at(seconds);
        let slot = &mut dev.slots[chan];
        let console = slot.console.clone();
        if dry {
            let mut copy = slot.card.clone();
            let card = if card_in { copy.as_mut() } else { None };
            run.execute(card, &console, &mut clock, tasks)
        } else {
            let card = if card_in { slot.card.as_mut() } else { None };
            let r = run.execute(card, &console, &mut clock, tasks);
            lay_work_area(dev.work_area, &mut run);
            r
        }
    });
    let mut start = CardWork {
        ticks: probe,
        ..CardWork::default()
    };
    if !card_in {
        let list = CardList {
            start: vec![start],
            result: r,
            ..CardList::default()
        };
        return (list, Vec::new(), run);
    }
    // The mount attaches the slot's channel; its check reads the font encoding the first time
    // a card's ID gets that far.
    let font = with_device(|dev| dev.attach(chan));
    start.chain = Some(mount_read(chan, font).on(chan));
    let (mut steps, mut results) = save_steps(chan, &run);
    // A list that makes no transfer and runs none of the CARD library's own tasks (a create
    // whose open finds no room, a delete whose open finds no file) ends in its first call,
    // which unmounts the card there.
    let made = run.steps.iter().any(|&c| melee_save::tasks::is_transfer(c));
    let sdk = run.results.iter().any(|(t, _)| {
        matches!(
            t,
            Task::Delete(_) | Task::Rename { .. } | Task::Format { .. }
        )
    });
    if !made && !sdk && steps.len() == 2 {
        let end = steps.pop().expect("the list's end");
        steps[0].ticks += end.ticks;
        steps[0].unmount = true;
        for r in &mut results {
            r.0 = 0;
        }
    }
    // The steps that stamp the directory: those of the log's creates, writes and status sets.
    let mut stamps = Vec::new();
    {
        // Walk the log as `save_steps` does, noting each pushed step's kind.
        let mut idx = 1usize;
        let mut tasks_seen = 0;
        let mut transfers = false;
        for &c in &run.steps {
            match c {
                b't' => {
                    if tasks_seen > 0 && transfers {
                        idx += 1;
                    }
                    tasks_seen += 1;
                    transfers = false;
                }
                b'r' => {
                    transfers = true;
                    idx += 1;
                }
                b'c' | b'w' | b's' => {
                    transfers = true;
                    stamps.push(idx);
                    idx += 1;
                }
                _ => {}
            }
        }
    }
    let list = CardList {
        start: vec![start],
        steps,
        results,
        result: r,
        card_in: true,
    };
    (list, stamps, run)
}

/// The save's card data and header as the writer's list takes them (`lb_8001BE30`'s
/// manifest, banner and icons).
#[derive(Clone, Debug, Default, PartialEq, Eq, melee_derive::StateEq)]
pub struct SaveRequest {
    pub data: Vec<u8>,
    pub banner: Vec<u8>,
    pub icons: Vec<u8>,
}

/// The save's writer as it runs over the game's waits (`lb_8001CC84` from `lb_800195D0`):
/// the list the writer's first step starts, the register reads of each step left after it,
/// and what the game takes up of a list started or ended at its next look
/// ([`Running::card_writer_take`]). It lives on the audio side, where the waits are.
#[derive(Clone, Debug, Default, PartialEq, Eq, melee_derive::StateEq)]
pub struct Writer {
    /// A list to start at the next wait.
    pub start: Option<SaveRequest>,
    /// Each later step's card work, after its wait point; `next` the next one's.
    pub steps: Vec<CardWork>,
    pub next: usize,
    /// The list's result once its last step ran, and whether its mount found the card.
    pub done: Option<(i32, bool)>,
    /// The list's per-file results (`unk_38`'s `lb_error`) as of the last step run.
    pub file_errors: [i32; 9],
    /// The comment the list's start made (`lb_8001C658`).
    pub comment: Option<[u8; 0x40]>,
    /// Each change of a file's result: the step it comes in, the file and the result.
    pub results: Vec<(usize, usize, i32)>,
    /// Whether the results changed since the game last took them.
    pub errors_due: bool,
    /// The list's files and comment, which the card takes at the list's last step, its
    /// directory stamped with the times the steps that stamp it (`stamps`) came to (`times`),
    /// the library's clock at `seconds` before the first.
    pub request: Option<SaveRequest>,
    pub request_comment: Vec<u8>,
    pub seconds: u32,
    pub stamps: Vec<usize>,
    pub times: Vec<u32>,
}

impl Writer {
    /// Whether a list is started or running.
    pub fn busy(&self) -> bool {
        self.start.is_some() || self.next < self.steps.len()
    }

    /// The writer's step at one of the game's waits at `now` ([`crate::audio::clock::Frames::game_wait`]):
    /// a list started (its probe, the comment's clock read and the mount, with no wait point
    /// first), or its next step (after its wait point); none when no list runs.
    pub fn wait(&mut self, now: u64) -> Option<CardWork> {
        if let Some(req) = self.start.take() {
            return Some(self.begin(req, now));
        }
        if self.next < self.steps.len() {
            refuse_lost(0, "the save's writer's list");
            let w = self.steps[self.next];
            for &(at, file, e) in &self.results {
                if at == self.next {
                    self.file_errors[file] = e;
                    self.errors_due = true;
                }
            }
            self.next += 1;
            return Some(w);
        }
        None
    }

    /// Starts the list on the lent card at `now`: it writes what it writes at once, and the
    /// steps' time is left for the waits after. The start's work: the mount's probe
    /// (`CARDProbeEx`: the slot's and its ID's) and transfers, as a load's.
    fn begin(&mut self, req: SaveRequest, now: u64) -> CardWork {
        let offset = with_device(|dev| dev.time_offset);
        // `lb_8001C658`: the comment's date, from `OSGetTime` as the list starts.
        let seconds = ((now + offset) / TB_HZ) as u32;
        let comment = melee_save::melee::comment(seconds, false);
        self.comment = Some(comment);
        let run = save_run(&req, comment);
        // `resetState`: no file has a result yet.
        self.file_errors = [result::START; 9];
        self.errors_due = true;
        self.next = 0;
        // The card takes the list's writes at its end, each directory stamp the time of the
        // step that writes it (`__CARDUpdateDir` from the write's callback), not the list's
        // start's.
        let (list, stamps) = start_list_dry(
            0,
            run,
            &lists::save(melee_save::melee::FILENAME),
            now + TIME_READ,
            seconds,
        );
        self.request = list.card_in.then_some(req);
        self.request_comment = comment.to_vec();
        self.seconds = seconds;
        self.stamps = stamps;
        self.times = Vec::new();
        // The comment's `OSGetTime` (`lb_8001C658`), before the list starts.
        assert_eq!(
            list.start.len(),
            1,
            "the save's list starts with its mount alone"
        );
        let mut work = list.start[0];
        work.ticks += TIME_READ;
        self.steps = list.steps;
        self.results = list.results;
        self.done = Some((list.result, list.card_in));
        work
    }

    /// The step [`Writer::wait`] last gave ran, ending at `now`: a step that stamps the
    /// directory takes the clock's second as its transfers end (a fraction of a millisecond
    /// past its stamp), and after the last the card takes the list's writes with those times.
    pub fn step_done(&mut self, now: u64) {
        if self.request.is_none() || self.next == 0 {
            return;
        }
        if self.stamps.contains(&(self.next - 1)) {
            let offset = with_device(|dev| dev.time_offset);
            self.times.push(((now + offset) / TB_HZ) as u32);
        }
        if self.next < self.steps.len() {
            return;
        }
        let req = self.request.take().expect("the save's request");
        let written = finish_list(
            0,
            save_run(
                &req,
                self.request_comment
                    .as_slice()
                    .try_into()
                    .expect("a comment"),
            ),
            &lists::save(melee_save::melee::FILENAME),
            self.seconds,
            &self.times,
        );
        assert_eq!(
            Some(written),
            self.done.map(|d| d.0),
            "the save's list ended otherwise on the card"
        );
    }

    /// The list's end, once its last step ran: its result and whether its mount found the
    /// card.
    pub fn take_done(&mut self) -> Option<(i32, bool)> {
        if self.busy() {
            return None;
        }
        self.done.take()
    }
}

/// The save's list's run over the request's files, with its comment.
fn save_run(req: &SaveRequest, comment: [u8; 0x40]) -> Run {
    let mut bufs = melee_save::exec::Bufs::default();
    for (i, f) in bufs.files.iter_mut().enumerate().skip(1) {
        *f = req.data[file_span(i).0..].to_vec();
    }
    bufs.banner = req.banner.clone();
    bufs.icons = req.icons.clone();
    let mut run = Run::new(melee_save::melee::manifest(), bufs);
    run.comment = comment;
    run
}

impl CardTasks {
    /// `lbCardNew_ForgetMemory`.
    #[doc(alias = "lbCardNew_ForgetMemory")]
    pub fn forget_memory(&mut self) {
        self.work_area = 0;
        self.lib_area = 0;
        set_work_area(0);
    }

    /// `lbCardNew_Init` at boot: no list, every file's result none (`resetState`). The HSD
    /// layer's own setup (`hsd_803B2374`) is the replaced layer's.
    #[doc(alias = "lbCardNew_Init")]
    pub fn init(&mut self) {
        *self = CardTasks {
            file_errors: [result::START; 9],
            ..CardTasks::default()
        };
    }

    /// `lb_8001B6E0`.
    #[doc(alias = "lb_8001B6E0")]
    pub fn file_error(&self, file: usize) -> i32 {
        self.file_errors[file]
    }
}

/// Whether the card's ID passes `VerifyID`'s first checks (no device ID, a 4 Mbit card, its
/// checksums), which reach the font encoding's.
fn id_valid(card: &Card) -> bool {
    let id = &card.image()[..0x200];
    let be16 = |at: usize| u16::from_be_bytes([id[at], id[at + 1]]);
    be16(0x20) == 0
        && be16(0x22) == 4
        && melee_save::card::checksum(&id[..0x1FC]) == (be16(0x1FC), be16(0x1FE))
}

/// The card data's logical files: where each lies in `GmCardData` (file 1 the save data,
/// 2 to 8 the name tag banks).
fn file_span(file: usize) -> (usize, usize) {
    use melee_save::melee::{NAME_TAG_BANK, SAVE_DATA};
    match file {
        1 => (0, SAVE_DATA),
        2..=8 => (SAVE_DATA + (file - 2) * NAME_TAG_BANK, NAME_TAG_BANK),
        _ => unreachable!("Melee's save has files 1 to 8"),
    }
}

/// A list's end step unmounts its card, detaching its slot's channel: the card task queue
/// runs one list at a time, so the one attached.
pub fn detach() {
    with_device(|dev| {
        for slot in &mut dev.slots {
            slot.attached = false;
            slot.lost = false;
        }
    });
}

/// A list's end unmounts slot `chan`'s card, detaching its channel.
pub(crate) fn detach_slot(chan: usize) {
    with_device(|dev| {
        let slot = &mut dev.slots[chan];
        slot.attached = false;
        slot.lost = false;
    });
}

/// Whether slot `chan`'s card was pulled out while the list under way had it attached
/// ([`CardSlot::lost`]).
pub(crate) fn lost(chan: usize) -> bool {
    with_device(|dev| dev.slots[chan].lost)
}

/// The create's step that writes the seventh bank's block (physical block 8): its steps are the
/// list's first, the create's ('c'), then a sector written each (the header's block 0, then
/// blocks 1 to 10 in order).
const BANK7_WRITE_STEP: usize = 2 + 8;

/// What memory holds after the card data (`GmCardData`, whose last four bytes are padding
/// the game never writes): the power-on state (`gmMainLib_8046B0F0`, its last word unused)
/// and the pad library's queue (`gmMain_8046B108`, [`pad_queue_bytes`]).
pub fn after_card_data(
    main: &crate::game::gm::main_lib::MainLib,
    lib: &crate::input::controller::PadLib,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(0x18 + 5 * 0x30);
    for w in [
        u32::from(main.skip_intro),
        u32::from(main.resetting),
        u32::from(main.progressive),
        u32::from(main.movie_skip),
        main.power_clock,
        0,
    ] {
        out.extend_from_slice(&w.to_be_bytes());
    }
    out.extend(pad_queue_bytes(lib));
    out
}

/// The pad library's queue as memory holds it (`HSD_PadData[5]`, `gmMain_8046B108`): each
/// poll's four `PADStatus`es (the buttons, the sticks, the triggers, the analog buttons and
/// the error, then a byte of padding).
pub fn pad_queue_bytes(lib: &crate::input::controller::PadLib) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 * 0x30);
    for poll in &lib.queue {
        for p in poll {
            let [b0, b1] = p.button.to_be_bytes();
            out.extend_from_slice(&[
                b0,
                b1,
                p.stick_x as u8,
                p.stick_y as u8,
                p.substick_x as u8,
                p.substick_y as u8,
                p.trigger_left,
                p.trigger_right,
                p.analog_a,
                p.analog_b,
                p.err as u8,
                0,
            ]);
        }
    }
    out
}

/// The card data as memory holds it.
pub fn card_data_bytes(d: &GmCardData) -> Vec<u8> {
    let mut bytes = vec![0u8; GmCardData::SIZE as usize];
    d.export(
        &mut MemMut {
            bytes: &mut bytes,
            base: 0,
        },
        0,
    );
    bytes
}

/// The card data from its bytes as memory holds them ([`card_data_bytes`]' inverse).
pub fn card_data_import(bytes: &[u8]) -> GmCardData {
    GmCardData::import(&Mem { bytes, base: 0 }, 0, &mut Plain)
}

/// A mirror's `Cx` for structs with no pointers.
struct Plain;

impl super::super::game::mirror::Cx for Plain {
    fn import_handle(&mut self, kind: &'static str, _: u32) -> Option<u32> {
        unreachable!("a pointer ({kind}) in the card's data")
    }
    fn import_data(&mut self, _: u32) -> Option<melee_data::archive::DataRef> {
        unreachable!("a pointer in the card's data")
    }
    fn compare_handle(&mut self, _: &str, _: &'static str, _: Option<u32>, _: u32) {}
    fn compare_data(&mut self, _: &str, _: Option<melee_data::archive::DataRef>, _: u32) {}
    fn mismatch(&mut self, _: &str, _: String, _: String) {}
}

impl Running<'_> {
    /// Runs a task list on slot `chan`'s lent card, with the card data's memory as the
    /// files' buffers (a read writes into it), and keeps what the game reads of it; the time
    /// it takes passes on the timeline. The list's result.
    pub(crate) fn run_card_list(
        &mut self,
        chan: usize,
        tasks: &[(Task, u32)],
        time: CardTime,
        status: bool,
    ) -> (i32, Run) {
        let start = self.clock_now();
        let card_data = &self.game.game_data.card;
        let memory = card_data_bytes(card_data);
        let mut bufs = melee_save::exec::Bufs::default();
        for (i, f) in bufs.files.iter_mut().enumerate().skip(1) {
            *f = memory[file_span(i).0..].to_vec();
        }
        let mut run = Run::new(melee_save::melee::manifest(), bufs);
        self.card_alarm_probes();
        let now = self.clock_now();
        // The mount's `CARDProbeEx`: the slot's probe and, for a card that answers, its ID's
        // (`EXIGetID`, a second probe, reading the ID when it isn't known), interrupts off.
        let (card_in, probe) = with_device(|dev| dev.probe_ex(chan, now));
        // The mount's probe found the card: the lists that take the card game's status clear
        // it (`*_p(status) = 0`); the others pass none.
        if card_in && status {
            self.game.card_game.card_swapped = false;
        }
        let r = with_device(|dev| {
            // The library's `OSTicksToSeconds(OSGetTime())`, as the list started.
            let mut clock = Clock::at(((start + dev.time_offset) / TB_HZ) as u32);
            let slot = &mut dev.slots[chan];
            let console = slot.console.clone();
            let card = if card_in { slot.card.as_mut() } else { None };
            let r = run.execute(card, &console, &mut clock, tasks);
            lay_work_area(dev.work_area, &mut run);
            r
        });
        // What the reads wrote, file by file, the bytes they changed.
        let mut after = memory.clone();
        for (i, f) in run.bufs.files.iter().enumerate().skip(1) {
            let (at, len) = file_span(i);
            assert!(
                f.len() <= memory.len() - at,
                "a card read past the card data (file {i})"
            );
            for (k, &b) in f.iter().enumerate() {
                if b != memory[at + k] {
                    after[at + k] = b;
                }
            }
            let _ = len;
        }
        if after != memory {
            self.game.game_data.card = GmCardData::import(
                &Mem {
                    bytes: &after,
                    base: 0,
                },
                0,
                &mut Plain,
            );
        }
        let t = &mut self.game.card_tasks;
        for i in 0..9 {
            t.file_errors[i] = match run.file_results[i] {
                -1 => result::START,
                h => melee_save::tasks::from_hsd(h),
            };
        }
        let reads = run.steps.iter().filter(|&&c| c == b'r').count();
        let steps = time.steps(r, card_in, reads);
        // The mount's probe, with interrupts off; a list without a card that answers fails
        // there. Where ssbm-rs stands in for the CARD library it takes no time.
        if with_device(|dev| dev.waits) {
            self.game.audio.clock_read(self.data, probe);
        }
        if let Some(steps) = steps {
            // The mount attaches slot A's channel, and the list's end unmounts it. Its check
            // reads the font encoding the first time the card's ID gets that far.
            let font = with_device(|dev| dev.attach(chan));
            let a = &mut self.game.audio;
            a.clock_card_chain(self.data, mount_read(chan, font).on(chan));
            for step in steps {
                a.clock_wait(self.data);
                if step == Step::Block {
                    a.clock_card_chain(self.data, BLOCK_READ.on(chan));
                }
            }
            a.clock_read(self.data, unmount_time(chan));
        }
        refuse_lost(chan, "a list the game waits on");
        // The list's end unmounts the card, detaching the channel.
        detach_slot(chan);
        self.card_alarm_probes();
        (r, run)
    }

    /// `lb_8001BD34` with the save's manifest (`lb_8001CBBC`'s): the save loaded into the
    /// card data, the game waiting for the list. Its result.
    #[doc(alias = "lb_8001BD34")]
    pub fn card_load(&mut self) -> i32 {
        let (r, _) = self.run_card_list(
            0,
            &lists::load(melee_save::melee::FILENAME),
            CardTime::Load,
            true,
        );
        r
    }

    /// `lb_8001C8BC`: the save created on the card (`lb_8001BC18` with the save's manifest,
    /// the card data, the comment `lb_8001C658` makes from the clock as it's called, the
    /// banner the unlocks pick, `getCurrentIcon`, and the icons), the game waiting for the
    /// list: its steps run one after another in the call, each after its wait point. The
    /// create writes each file's last block whole, so the seventh bank's takes what memory
    /// holds after the card data: the pad library's queue (`gmMain_8046B108`), from its
    /// 0x14th byte ([`pad_queue_bytes`]). Its result.
    #[doc(alias = "lb_8001C8BC")]
    pub fn card_game_create(&mut self) -> i32 {
        self.card_alarm_probes();
        // `lb_8001C658`'s `OSGetTime`, before the list starts.
        self.game.audio.clock_read(self.data, TIME_READ);
        let now = self.clock_now();
        let offset = with_device(|dev| dev.time_offset);
        let seconds = ((now + offset) / TB_HZ) as u32;
        let comment = melee_save::melee::comment(seconds, false);
        self.game.card_game.comment = comment;
        let icons = self.game.card_game.icon_data.expect("the card's icons");
        let idx = if self.holds_every_trophy() {
            2
        } else if self.game.gm.unlocks.all_characters() {
            1
        } else {
            0
        };
        let data = self.data;
        let bytes = |i: u32, n: usize| -> Vec<u8> {
            let p = data.ptr(icons.at(4 * i)).expect("an icon image");
            (0..n as u32).map(|k| data.u8(p.at(k))).collect()
        };
        let mut memory = card_data_bytes(&self.game.game_data.card);
        memory.extend_from_slice(&after_card_data(&self.game.main_lib, &self.game.pads.lib));
        let mut bufs = melee_save::exec::Bufs::default();
        for (i, f) in bufs.files.iter_mut().enumerate().skip(1) {
            *f = memory[file_span(i).0..].to_vec();
        }
        bufs.banner = bytes(idx, 0x1800);
        bufs.icons = bytes(3, 0x600);
        let mut run = Run::new(melee_save::melee::manifest(), bufs);
        run.comment = comment;
        // `resetState`: no file has a result yet.
        self.game.card_tasks.file_errors = [result::START; 9];
        let tasks = lists::create(melee_save::melee::FILENAME);
        let (list, stamps) = start_list_dry(0, run.clone(), &tasks, now, seconds);
        for &w in &list.start {
            self.game.audio.clock_card_work(self.data, w);
        }
        let r = list.result;
        if !list.card_in {
            self.card_alarm_probes();
            return r;
        }
        // The mount found the card: `*_p(status) = 0`.
        self.game.card_game.card_swapped = false;
        let mut times = Vec::new();
        for (k, &w) in list.steps.iter().enumerate() {
            for &(at, file, e) in &list.results {
                if at == k {
                    self.game.card_tasks.file_errors[file] = e;
                }
            }
            if k == BANK7_WRITE_STEP {
                // The seventh bank's block takes memory as its write starts: the pad alarm's
                // polls since the list began queued by then.
                self.take_alarm_reads(&mut crate::game::session::direct_read);
                let after = after_card_data(&self.game.main_lib, &self.game.pads.lib);
                let f = &mut run.bufs.files[8];
                f.truncate(melee_save::melee::NAME_TAG_BANK + 4);
                f.extend_from_slice(&after);
            }
            self.game.audio.clock_card_work(self.data, w);
            if stamps.contains(&k) {
                times.push(self.session_seconds());
            }
        }
        refuse_lost(0, "the save's create");
        let written = finish_list(0, run, &tasks, seconds, &times);
        assert_eq!(written, r, "the save's create ended otherwise on the card");
        detach_slot(0);
        self.card_alarm_probes();
        r
    }

    /// `lb_8001B7E0` with the save's manifest (`lb_8001C87C`'s): what the card holds of the
    /// save, the game waiting for the list: 1 or 2 when it's there (opened, damaged), else
    /// why not (`lbCardResult`).
    #[doc(alias = "lb_8001B7E0")]
    #[doc(alias = "lb_8001C87C")]
    pub fn card_probe_save(&mut self) -> i32 {
        let (r, _) = self.run_card_list(
            0,
            &lists::probe(melee_save::melee::FILENAME),
            CardTime::Mount,
            true,
        );
        r
    }

    /// `lb_8001C2D8`: whether a file of another game is on the card (`lbCardResult` 0 when
    /// it is).
    #[doc(alias = "lb_8001C2D8")]
    pub fn card_find_file(&mut self, company: [u8; 2], game: [u8; 4], name: &[u8]) -> i32 {
        let (r, _) = self.run_card_list(
            0,
            &lists::find_file(company, game, name),
            CardTime::Mount,
            false,
        );
        r
    }

    /// `lbCardNew_ProbeEx`: whether a memory card is in the slot (`lbCardResult` 0), else
    /// the device error. `CARDProbeEx` probes the slot (`EXIProbeEx`) and asks a card that
    /// answers for its ID (`EXIGetID`, which probes again and finds it known), with
    /// interrupts off; on ssbm-rs's console without a card at power-on it's stood in for and
    /// takes no time.
    #[doc(alias = "lbCardNew_ProbeEx")]
    pub fn card_probe(&mut self) -> i32 {
        self.card_alarm_probes();
        let now = self.clock_now();
        let (ready, time) = with_device(|dev| {
            if !dev.waits {
                return (false, 0);
            }
            dev.probe_ex(0, now)
        });
        self.game.audio.clock_read(self.data, time);
        if ready {
            result::READY
        } else {
            result::DEVICE_ERROR
        }
    }

    fn clock_now(&self) -> u64 {
        self.game.audio.clock.as_ref().map_or(0, |c| c.now)
    }

    /// `lbSnap_8001E290`'s probe of slot B on a console's boot with a card in slot A
    /// (`CARDProbe(1)`, interrupts off), at its place before the save data's reset
    /// ([`crate::audio::boot::console_probe_slot_b`]): whether the card answers, the
    /// timeline past the probe (its status read included). ssbm-rs's traces of
    /// `bootb-sessions/boot-clock` and `boot-clock-fast` (clocks that put the boot's slack
    /// within reach) have it read the time base and the card's ID: 168 ticks more.
    pub(crate) fn boot_probe_slot_b(&mut self) -> bool {
        let at = crate::audio::boot::console_probe_slot_b(self.game.audio.boot_delay);
        self.game.audio.clock_catch_up(self.data, at);
        let now = self.clock_now();
        let (card, time) = with_device(|dev| dev.exi_probe_timed(1, now));
        self.game.audio.clock_read(self.data, time);
        card
    }

    /// The pad alarm's card probes since the last look, at the times each alarm fired:
    /// `lb_8001C600`'s (`CARDProbe(0)`, the swap noted when it changes) and
    /// `lbSnap_8001D2BC`'s (`CARDProbe` of slots A and B).
    #[doc(alias = "lb_8001C600")]
    #[doc(alias = "lbSnap_8001D2BC")]
    pub fn card_alarm_probes(&mut self) {
        let game = &mut *self.game;
        let Some(times) = game
            .audio
            .clock
            .as_mut()
            .and_then(|c| c.alarm_times.as_mut())
        else {
            return;
        };
        for p in times.drain(..) {
            let g = &mut game.card_game;
            if p.card != g.probe_status {
                g.card_swapped = true;
            }
            g.probe_status = p.card;
            for (chan, card) in [p.card, p.card_b].into_iter().enumerate() {
                let s = &mut game.snap;
                if i32::from(card) != s.card_state[chan] {
                    s.state_changed[chan] = 1;
                }
                s.card_state[chan] = i32::from(card);
            }
        }
    }

    /// `lbCardNew_CompleteAllTasks(11)` after a scene: no list is ever left running (the
    /// game waits on each but the save's writer, which `lb_8001CDB4` finishes first), so one
    /// call of `lbCardNew_CompleteNextTask` ends it: a wait point on ssbm-rs's console with a
    /// card in (`hsd_803AAA48`).
    #[doc(alias = "lbCardNew_CompleteAllTasks")]
    #[doc(alias = "lbCardNew_CompleteNextTask")]
    pub fn card_complete_all_tasks(&mut self) {
        if with_device(|dev| dev.waits) {
            self.game.audio.clock_wait(self.data);
        }
    }

    /// `lbCardNew_AllocWorkArea`: the CARD library's work area and the HSD layer's, from the
    /// scene's heap, once a scene.
    #[doc(alias = "lbCardNew_AllocWorkArea")]
    pub fn card_alloc_work_area(&mut self) {
        let t = &mut self.game.card_tasks;
        if t.work_area == 0 {
            // The CARD library writes the work area only as a mount reads the card into it
            // (`lay_work_area`): until then the heap's image keeps what the block held.
            t.work_area = crate::hsd::heap::mem_alloc_unclaimed(0xA000);
            t.lib_area = crate::hsd::heap::mem_alloc(0x2000);
        }
        set_work_area(t.work_area);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tenth of a second on the time base.
    const TENTH: u64 = TB_HZ / 10;

    #[test]
    fn a_probe_takes_what_the_exi_library_reads() {
        // In since power-on, its ID read at boot, pulled at 10 s and put back at 20 s.
        let mut dev = CardSlot {
            card: Some(Card::blank()),
            probe_start: 1,
            id_time: 1,
            pull: Some((100 * TENTH, Some(200 * TENTH))),
            ..CardSlot::default()
        };
        // Settled: the status register and the time.
        assert_eq!(dev.exi_probe_timed(10 * TENTH, 0), (true, 24));
        // Attached, the register alone.
        dev.attached = true;
        assert_eq!(dev.exi_probe_timed(11 * TENTH, 0), (true, 8));
        dev.attached = false;
        // Pulled: the insertion interrupt read and cleared, and no card (no EXT bit, so no
        // time read), then no card.
        assert_eq!(dev.exi_probe_timed(101 * TENTH, 0), (false, 16));
        assert_eq!(dev.probe_start, 0);
        assert_eq!(dev.exi_probe_timed(102 * TENTH, 0), (false, 8));
        // Put back: the interrupt and the time, settling, then its ID read once it answers.
        assert_eq!(dev.exi_probe_timed(201 * TENTH, 0), (false, 32));
        assert_eq!(dev.exi_probe_timed(202 * TENTH, 0), (false, 24));
        assert_eq!(dev.exi_probe_timed(205 * TENTH, 0), (true, 24 + ID_READ));
        assert_eq!(dev.exi_probe_timed(206 * TENTH, 0), (true, 24));
    }

    #[test]
    fn with_card_copy_restores_lent_device_after_panic() {
        let mut dev = Some(CardDevice {
            work_area: 0x8010_0000,
            ..CardDevice::default()
        });
        let lent = CardLent::take(&mut dev);

        let panicked = std::panic::catch_unwind(|| {
            with_card_copy(|| {
                set_work_area(0x8020_0000);
                panic!("simulated probe panic");
            });
        });
        assert!(panicked.is_err());

        let seen = with_card_copy(|| LENT.with(|l| l.borrow().as_ref().unwrap().work_area));
        assert_eq!(seen, 0x8010_0000);

        lent.give_back(&mut dev);
        assert_eq!(dev.unwrap().work_area, 0x8010_0000);
    }

    #[test]
    fn give_back_on_unwind_preserves_consistent_card_and_discards_interrupted_op() {
        // Normal simulation panic outside `with_device`: last consistent card image is preserved.
        let mut dev = Some(CardDevice {
            work_area: 0x8012_3400,
            ..CardDevice::default()
        });
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let lent = CardLent::take(&mut dev);
            with_device(|d| d.work_area = 0x8012_5600);
            let payload = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                panic!("simulated gameplay panic");
            }))
            .unwrap_err();
            lent.give_back_on_unwind(&mut dev);
            std::panic::resume_unwind(payload);
        }));
        assert!(panicked.is_err());
        assert_eq!(dev.as_ref().map(|d| d.work_area), Some(0x8012_5600));
        assert!(LENT.with(|l| l.borrow().is_none()));
        assert!(!IN_CARD_OP.with(|f| f.get()));

        // Panic inside `with_device`: card op was interrupted mid-mutation, so card is discarded.
        let panicked_in_op = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let lent = CardLent::take(&mut dev);
            let payload = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                with_device(|d| {
                    d.work_area = 0x8099_9900;
                    panic!("interrupted card mutation");
                });
            }))
            .unwrap_err();
            lent.give_back_on_unwind(&mut dev);
            std::panic::resume_unwind(payload);
        }));
        assert!(panicked_in_op.is_err());
        assert!(dev.is_none());
        assert!(LENT.with(|l| l.borrow().is_none()));
        assert!(!IN_CARD_OP.with(|f| f.get()));
    }
}
