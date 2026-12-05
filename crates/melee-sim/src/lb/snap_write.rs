//! Camera Mode's snapshots as `lbsnap.c` writes them: the frame's copy compressed into the
//! snapshot's buffer with its header (`lbSnap_8001DC0C`), the card's banner made from it
//! (`lbSnap_8001DA5C`), the blocks it takes (`lbSnap_8001DF20`), its name from the clock
//! (`lbSnap_8001D4A4`) and its save to a card (`lbSnap_8001DF6C`, `lb_8001BB48`).
//!
//! The frame's copy (`cmsnap.c`'s `lb_800122C8`) is the console's: its pixels are the
//! renderer's, an input the frontend hands the simulation ([`SnapWrite::give_frame`]) after each
//! copy, having said from the start that it will ([`SnapWrite::will_give_frames`]). A console
//! without a renderer (ssbm-rs, whose traces the oracle compares with) copies nothing, so the
//! buffer keeps what it held; that is what a session without a frame takes
//! ([`Running::cm_snap_copy`]).

use std::sync::Arc;

use melee_data::archive::DataRef;

use super::save::{CardList, result};
use crate::game::ft::FighterKind;
use crate::game::state::Running;
use crate::hsd::heap;
use crate::hsd::image::Src;
use crate::state_eq::{Diff, StateEq, StateHasher};

/// The snapshot's image: 640 by 480 RGB565 (GX's 4 by 4 tiles).
pub const WIDTH: u16 = 640;
pub const HEIGHT: u16 = 480;
pub const IMAGE_SIZE: u32 = 640 * 480 * 2;
/// `Unk80433380_0`'s header before the compressed image (`x38`), and the image's room.
pub const HEADER: u32 = 0x38;
pub const ROOM: u32 = 256_000;
/// The card banner's bytes (96 by 32 RGB5A3) and the icon's with its palette.
const BANNER: usize = 0x1800;
const ICONS: usize = 0x600;
/// `lbSnap_803BACC8`'s file: kept once (flags 3).
const SNAP_FLAGS: i32 = 3;

/// The snapshot's header (`Unk80433380_0` up to its data): its kind (4), size, the quality
/// it was compressed at, the compressed image's bytes, the stage, which item kinds were out
/// (`it_8026C47C`) and which fighter kinds (`ft_GetFtKindMask`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, melee_derive::StateEq)]
pub struct SnapHeader {
    /// `x0`: the header's kind (4).
    #[doc(alias("x0"))]
    pub kind: i32,
    pub width: u16,
    pub height: u16,
    /// `x8`: the quality the image was compressed at.
    #[doc(alias("x8"))]
    pub quality: u8,
    /// `xC`: the compressed image's bytes.
    #[doc(alias("xc"))]
    pub data_size: i32,
    pub stkind: u16,
    pub items: [i32; 8],
    pub fighters: i32,
}

impl SnapHeader {
    /// The bytes as memory holds them (the padding the struct leaves as the buffer held it
    /// is the caller's).
    fn fields(&self) -> Vec<(u32, Vec<u8>)> {
        let mut items = Vec::new();
        for w in self.items {
            items.extend_from_slice(&w.to_be_bytes());
        }
        vec![
            (0, self.kind.to_be_bytes().to_vec()),
            (4, self.width.to_be_bytes().to_vec()),
            (6, self.height.to_be_bytes().to_vec()),
            (8, vec![self.quality]),
            (0xC, self.data_size.to_be_bytes().to_vec()),
            (0x10, self.stkind.to_be_bytes().to_vec()),
            (0x14, items),
            (0x34, self.fighters.to_be_bytes().to_vec()),
        ]
    }
}

/// The snapshot's save to a card under way: the list's steps, each a call of
/// `lbCardNew_CompleteNextTask` from Camera Mode's menu, and the next. The card takes the
/// list's writes at its last step, its directory stamped with the times the steps that stamp
/// it (`stamps`) came to (`times`); the list is made of `request`.
#[derive(Clone, Debug, Default, PartialEq, Eq, melee_derive::StateEq)]
pub struct SnapSave {
    /// The slot it saves to.
    pub chan: usize,
    pub list: CardList,
    pub next: usize,
    pub request: SnapRequest,
    pub stamps: Vec<usize>,
    pub times: Vec<u32>,
    pub seconds: u32,
}

/// What the snapshot's card file is made of (`lb_8001BB48`'s arguments): its name, its data's
/// size and bytes (the buffer's, past the data as far as its last block), its comment, banner
/// and icon.
#[derive(Clone, Debug, Default, PartialEq, Eq, melee_derive::StateEq)]
pub struct SnapRequest {
    pub name: Vec<u8>,
    pub size: i32,
    pub data: Vec<u8>,
    pub comment: Vec<u8>,
    pub banner: Vec<u8>,
    pub icons: Vec<u8>,
}

impl SnapRequest {
    /// The task list's run over the request's files.
    fn run(&self) -> melee_save::tasks::Run {
        let mut bufs = melee_save::exec::Bufs::default();
        bufs.files[0] = self.data.clone();
        bufs.banner = self.banner.clone();
        bufs.icons = self.icons.clone();
        let mut run =
            melee_save::tasks::Run::new(melee_save::melee::snapshot_manifest(self.size), bufs);
        run.comment.copy_from_slice(&self.comment);
        run
    }

    fn tasks(&self) -> Vec<(melee_save::tasks::Task, u32)> {
        melee_save::tasks::lists::create(&self.name)
    }
}

/// `lbsnap.c`'s writing side's state: the snapshot as `lbSnap_8001DC0C` made it (its header,
/// the compressed image, the card file's comment, `filename`), the card banner it drew into
/// `LbMcSnap`'s icon data, the encoder's quality (`hsd_3B34.c`'s `lbl_804D6398`), a save
/// under way, and the frame pixels copied for the current snapshot (kept in rollback state behind
/// an `Arc` so restores are O(1) and isolated across timelines and threads).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapWrite {
    pub header: Option<SnapHeader>,
    pub image: Vec<u8>,
    pub filename: Option<[u8; 0x40]>,
    pub banner: Option<Vec<u8>>,
    pub quality: i32,
    pub save: Option<SnapSave>,
    /// What the encoder left in its statics, once it ran.
    pub jpeg: Option<crate::hsd::jpeg::Work>,
    /// Whether the frontend renders and hands in each snapshot's frame ([`Self::will_give_frames`]).
    renders: bool,
    /// The console's last frame copied for a snapshot (from the renderer or headless heap buffer)
    /// paired with a precomputed content digest so `StateEq::state_hash` is O(1).
    frame: Option<(Arc<[u8]>, u64)>,
    /// Buffer address `frame` was captured from when running without a renderer (`renders == false`).
    frame_at: u32,
}

fn frame_digest(bytes: &[u8]) -> u64 {
    let mut h = StateHasher::new();
    h.bytes(bytes);
    h.finish()
}

impl Default for SnapWrite {
    fn default() -> SnapWrite {
        SnapWrite {
            header: None,
            image: Vec::new(),
            filename: None,
            banner: None,
            quality: 3,
            save: None,
            jpeg: None,
            renders: false,
            frame: None,
            frame_at: 0,
        }
    }
}

impl StateEq for SnapWrite {
    fn state_diff(&self, other: &Self) -> Option<Diff> {
        if let Some(d) = self.header.state_diff(&other.header) {
            return Some(d.field("header"));
        }
        if let Some(d) = self.image.state_diff(&other.image) {
            return Some(d.field("image"));
        }
        if let Some(d) = self.filename.state_diff(&other.filename) {
            return Some(d.field("filename"));
        }
        if let Some(d) = self.banner.state_diff(&other.banner) {
            return Some(d.field("banner"));
        }
        if let Some(d) = self.quality.state_diff(&other.quality) {
            return Some(d.field("quality"));
        }
        if let Some(d) = self.save.state_diff(&other.save) {
            return Some(d.field("save"));
        }
        if let Some(d) = self.jpeg.state_diff(&other.jpeg) {
            return Some(d.field("jpeg"));
        }
        if let Some(d) = self.renders.state_diff(&other.renders) {
            return Some(d.field("renders"));
        }
        if let Some(d) = self.frame_at.state_diff(&other.frame_at) {
            return Some(d.field("frame_at"));
        }
        match (&self.frame, &other.frame) {
            (None, None) => None,
            (Some((a, _)), Some((b, _))) => {
                if Arc::ptr_eq(a, b) {
                    None
                } else {
                    a.state_diff(b).map(|d| d.field("frame"))
                }
            }
            (Some(_), None) => Some(Diff::new("Some(..) != None".into()).field("frame")),
            (None, Some(_)) => Some(Diff::new("None != Some(..)".into()).field("frame")),
        }
    }

    fn state_diffs(&self, other: &Self, out: &mut Vec<Diff>) {
        let mut sub = Vec::new();
        self.header.state_diffs(&other.header, &mut sub);
        out.extend(sub.drain(..).map(|d| d.field("header")));
        self.image.state_diffs(&other.image, &mut sub);
        out.extend(sub.drain(..).map(|d| d.field("image")));
        self.filename.state_diffs(&other.filename, &mut sub);
        out.extend(sub.drain(..).map(|d| d.field("filename")));
        self.banner.state_diffs(&other.banner, &mut sub);
        out.extend(sub.drain(..).map(|d| d.field("banner")));
        self.quality.state_diffs(&other.quality, &mut sub);
        out.extend(sub.drain(..).map(|d| d.field("quality")));
        self.save.state_diffs(&other.save, &mut sub);
        out.extend(sub.drain(..).map(|d| d.field("save")));
        self.jpeg.state_diffs(&other.jpeg, &mut sub);
        out.extend(sub.drain(..).map(|d| d.field("jpeg")));
        self.renders.state_diffs(&other.renders, &mut sub);
        out.extend(sub.drain(..).map(|d| d.field("renders")));
        self.frame_at.state_diffs(&other.frame_at, &mut sub);
        out.extend(sub.drain(..).map(|d| d.field("frame_at")));
        match (&self.frame, &other.frame) {
            (None, None) => {}
            (Some((a, _)), Some((b, _))) => {
                if !Arc::ptr_eq(a, b) {
                    a.state_diffs(b, &mut sub);
                    out.extend(sub.drain(..).map(|d| d.field("frame")));
                }
            }
            (Some(_), None) => out.push(Diff::new("Some(..) != None".into()).field("frame")),
            (None, Some(_)) => out.push(Diff::new("None != Some(..)".into()).field("frame")),
        }
    }

    fn state_hash(&self, h: &mut StateHasher) {
        self.header.state_hash(h);
        self.image.state_hash(h);
        self.filename.state_hash(h);
        self.banner.state_hash(h);
        self.quality.state_hash(h);
        self.save.state_hash(h);
        self.jpeg.state_hash(h);
        // Only mix in snapshot-frame state when non-default so non-Camera-Mode match hashes
        // remain unchanged while any state carrying snapshot frame data hashes distinctly in O(1).
        if self.renders || self.frame.is_some() || self.frame_at != 0 {
            h.word(0x534E_4150_4652_414D);
            self.renders.state_hash(h);
            self.frame_at.state_hash(h);
            match &self.frame {
                None => h.word(0),
                Some((_, digest)) => {
                    h.word(1);
                    h.word(*digest);
                }
            }
        }
    }
}

impl SnapWrite {
    /// Whether the frontend has declared it supplies rendered snapshot frames.
    pub fn is_giving_frames(&self) -> bool {
        self.renders
    }

    /// The frontend renders and gives each snapshot's frame: `pixels`, 640 by 480 RGB565 in GX's
    /// tiles as the EFB copy writes them, for the copy the display pass asked for.
    pub fn give_frame(&mut self, pixels: Vec<u8>) {
        assert_eq!(
            pixels.len(),
            IMAGE_SIZE as usize,
            "a snapshot's frame's size"
        );
        let digest = frame_digest(&pixels);
        self.renders = true;
        self.frame = Some((Arc::from(pixels), digest));
        self.frame_at = 0;
    }

    /// The frontend renders and gives each snapshot's frame ([`Self::give_frame`]) from now on,
    /// so a copy never takes what the buffer held, not even the first, which comes before any
    /// frame given.
    pub fn will_give_frames(&mut self) {
        self.renders = true;
    }

    /// The copy into the snapshot's image at `at`: with a renderer, the frame is the one the
    /// frontend gives after this copy (none until then, so an earlier copy's is never taken);
    /// without, what the buffer held (`held`, read only before the buffer's first copy, whose
    /// bytes are the GPU's after it). The first byte `held` doesn't know, if any.
    fn frame_copied(
        &mut self,
        at: u32,
        held: impl FnOnce() -> (Vec<u8>, Vec<bool>),
    ) -> Option<usize> {
        let kept = self.frame.is_some() && self.frame_at == at;
        if self.renders {
            self.frame = None;
        } else if !kept {
            // Without a renderer, a buffer copied into before still holds what it held then.
            let (bytes, known) = held();
            let digest = frame_digest(&bytes);
            self.frame = Some((Arc::from(bytes), digest));
            self.frame_at = at;
            return known.iter().position(|k| !k);
        }
        None
    }

    /// The frame the copy left in the snapshot's image.
    fn take_frame(&self) -> Option<Arc<[u8]>> {
        self.frame.as_ref().map(|(bytes, _)| Arc::clone(bytes))
    }
}

impl Running<'_> {
    /// `lb_800122C8` for the frame's copy (`cmSnap_80031640`): a draw that copies the frame
    /// into the snapshot's image, whose bytes are then the GPU's (`Src::RenderTarget`). A
    /// console without a renderer copies nothing: the frame is what the buffer held.
    #[doc(alias = "lb_800122C8")]
    pub fn cm_snap_copy(&mut self) {
        let at = self.game.camera_mode.snap.image;
        self.game
            .objs
            .display
            .push(crate::hsd::display::Draw::SnapCopy);
        let data = self.data;
        let unknown = self.game.snap_write.frame_copied(at, || {
            heap::with(|h| h.image.bytes(data, at, IMAGE_SIZE)).expect("the heap's image")
        });
        if let Some(i) = unknown {
            crate::game::code::unported_call(&format!(
                "the snapshot's frame at {:#010x}: the heap's image doesn't know its byte {i:#x}",
                at
            ));
        }
        heap::with(|h| h.image.hold(at, at + IMAGE_SIZE, Src::RenderTarget));
    }

    /// `lbSnap_8001DC0C`: the snapshot made from the frame's copy at `image`: its header (the
    /// stage, the items and fighters out), the image compressed at quality 3 into its buffer
    /// (`hsd_803B51C8`), the card banner drawn from it and the card file's comment dated from
    /// the clock. Whether the compressed image fit.
    #[doc(alias = "lbSnap_8001DC0C")]
    #[doc(alias = "hsd_803B5C2C")]
    #[doc(alias = "ft_GetFtKindMask")]
    pub fn snap_make(&mut self, image: u32) -> i32 {
        let _ = image;
        let snap = self.game.snap.snap.expect("the snapshot's buffer");
        let stkind = self.game.vs_stkind();
        let items = crate::game::it::spawn::kinds_out(self.game);
        let fighters = self.fighter_kinds();
        let w = &mut self.game.snap_write;
        w.quality = crate::hsd::jpeg::quality(3);
        let frame = w
            .take_frame()
            .expect("the snapshot's frame (the copy made none)");
        let (size, bytes, work) = crate::hsd::jpeg::encode_work(
            &frame,
            i32::from(WIDTH),
            i32::from(HEIGHT),
            ROOM as usize,
            w.quality,
        );
        w.jpeg = Some(work);
        let header = SnapHeader {
            kind: 4,
            width: WIDTH,
            height: HEIGHT,
            quality: 3,
            data_size: size as i32,
            stkind,
            items,
            fighters,
        };
        w.header = Some(header);
        heap::with(|h| {
            for (off, b) in header.fields() {
                h.image.put(snap + off, &b);
            }
            h.image.put(snap + HEADER, &bytes);
        });
        self.game.snap_write.image = bytes;
        self.snap_banner(&frame);
        // `OSGetTime`, then the calendar (`OSTicksToCalendarTime`).
        self.game
            .audio
            .clock_read(self.data, crate::game::session::TB_READ);
        let seconds = self.session_seconds();
        self.game.snap_write.filename = Some(snapshot_comment(
            seconds,
            crate::game::gm::language_setting_is_jp(),
        ));
        i32::from(size != 0)
    }

    /// `ft_GetFtKindMask`: a bit for each fighter kind out, Master Hand's and past left out.
    fn fighter_kinds(&self) -> i32 {
        let mut mask = 0u32;
        let mut cur = self.game.world.first_in(8);
        while let Some(g) = cur {
            let k = self.game.fighter(g).kind;
            if k < FighterKind::MasterHand {
                mask |= 1 << k.id();
            }
            cur = self.game.world.gobjs[g.0].next;
        }
        mask as i32
    }

    /// `LbMcSnap`'s icon data: the banner's and the icon's places in the file
    /// (`MemSnapIconData`'s two pointers).
    fn snap_icons(&self) -> (DataRef, DataRef) {
        let d = self.game.snap.icon_data.expect("LbMcSnap's icon data");
        let banner = self.data.ptr(d).expect("the snapshot's banner");
        let icon = self.data.ptr(d.at(4)).expect("the snapshot's icon");
        (banner, icon)
    }

    /// `lbSnap_8001DA5C`: the card banner's middle 64 columns (of its 96 by 32, RGB5A3 in 4 by
    /// 4 tiles) drawn from the frame's 448 by 204 pixels at (96, 138), every seventh column
    /// and every 204/32nd row, into `LbMcSnap`'s banner.
    #[doc(alias = "lbSnap_8001DA5C")]
    fn snap_banner(&mut self, src: &[u8]) {
        let (at, _) = self.snap_icons();
        let mut banner = match self.game.snap_write.banner.take() {
            Some(b) => b,
            None => (0..BANNER as u32).map(|i| self.data.u8(at.at(i))).collect(),
        };
        let px = |offset: usize| u16::from_be_bytes([src[offset], src[offset + 1]]);
        let to5a3 = |p: u16| (p & 0x1F) | ((p >> 1) & 0x7FE0) | 0x8000;
        for row in 0..32usize {
            let src_row = row * 204 / 32 + 138;
            let dst_row = (row % 4) * 8;
            let dst_tile_row = (row / 4) * 24;
            let mut col_accum = 0usize;
            for pair in 0..32usize {
                for half in 0..2 {
                    let pixel_column = col_accum / 64 + 96;
                    let tile = pixel_column / 4 + (src_row / 4) * 160;
                    let offset = (tile << 5) + ((src_row % 4) << 3) + ((pixel_column % 4) << 1);
                    let column = pair * 2 + half + 16;
                    let d = dst_row + ((column / 4 + dst_tile_row) << 5) + ((column % 4) << 1);
                    banner[d..d + 2].copy_from_slice(&to5a3(px(offset)).to_be_bytes());
                    col_accum += 448;
                }
            }
        }
        let data = self.data;
        crate::hsd::export::with_image(|img| {
            if let Some(a) = img.data_addr(at) {
                img.put(a, &banner);
            }
        });
        let _ = data;
        self.game.snap_write.banner = Some(banner);
    }

    /// `lbSnap_8001DF20` (`lb_8001C4A8` with the snapshot's file): the blocks the snapshot's
    /// card file takes, its header (comment, banner and icon) and its compressed image kept
    /// once.
    #[doc(alias = "lbSnap_8001DF20")]
    #[doc(alias = "lb_8001C4A8")]
    pub fn snap_blocks(&mut self) -> i32 {
        let size = self.snap_file_size();
        let mut state = melee_save::state::CardState::new(0, 0x2000, 0);
        state.set_icon_info(&melee_save::melee::icon_info());
        state.set_file(0, size, SNAP_FLAGS, 1);
        state.sectors_needed()
    }

    /// The snapshot's card file's size: its header and compressed image
    /// (`lbSnap_GetSaveDataOffset`).
    fn snap_file_size(&self) -> i32 {
        let h = self.game.snap_write.header.expect("the snapshot's header");
        h.data_size + HEADER as i32
    }

    /// `lbSnap_8001D4A4`: slot `chan`'s new snapshot's name: the clock's seconds, one more for
    /// each listed snapshot of that name met, until none is.
    #[doc(alias = "lbSnap_8001D4A4")]
    pub fn snap_name(&mut self, chan: usize) -> String {
        self.game
            .audio
            .clock_read(self.data, crate::game::session::TB_READ);
        let mut time = self.session_seconds();
        let slot = &self.game.snap.slots[chan];
        let num = slot.num.expect("a listed slot") as usize;
        loop {
            let hit = slot.entries[..num]
                .iter()
                .position(|e| e.time == Some(time));
            match hit {
                Some(_) => time = time.wrapping_add(1),
                None => break,
            }
        }
        time.to_string()
    }

    /// `lbSnap_8001DF6C`: the snapshot saved to slot `chan` (`lb_8001BB48`), its file named
    /// by [`Running::snap_name`] and holding its header and image; unless the slot's last
    /// listing failed or a card came or went since (then 8). The list's first result.
    #[doc(alias = "lbSnap_8001DF6C")]
    #[doc(alias = "lb_8001BB48")]
    pub fn snap_save(&mut self, chan: usize) -> i32 {
        let s = &mut self.game.snap;
        if s.slots[chan].card_result == 0 && s.state_changed[chan] != 0 {
            s.slots[chan].card_result = 8;
        }
        let r = s.slots[chan].card_result;
        if r != 0 {
            return r;
        }
        s.slots[chan].card_result = 8;
        let name = self.snap_name(chan);
        let size = self.snap_file_size();
        let snap = self.game.snap.snap.expect("the snapshot's buffer");
        // The file's data as the create writes it: its last block whole, so past the image
        // what the buffer holds after it.
        let data = self.data;
        let (bytes, known) = heap::with(|h| h.image.bytes(data, snap, crate::lb::snap::SNAP_SIZE))
            .expect("the heap's image");
        // The last block may start up to a block's data before the file's end.
        let need = (size as usize + 0x2000).min(bytes.len());
        if let Some(i) = known[..need].iter().position(|k| !k) {
            crate::game::code::unported_call(&format!(
                "the snapshot's buffer's byte {i:#x} past its image, which the heap's image doesn't know"
            ));
        }
        let (banner_at, icon_at) = self.snap_icons();
        let banner = self.game.snap_write.banner.clone().unwrap_or_else(|| {
            (0..BANNER as u32)
                .map(|i| self.data.u8(banner_at.at(i)))
                .collect()
        });
        let icons: Vec<u8> = (0..ICONS as u32)
            .map(|i| self.data.u8(icon_at.at(i)))
            .collect();
        let comment = self
            .game
            .snap_write
            .filename
            .expect("the snapshot's comment");
        let request = SnapRequest {
            name: name.into_bytes(),
            size,
            data: bytes[..need].to_vec(),
            comment: comment.to_vec(),
            banner,
            icons,
        };
        // `resetState`: no file has a result yet.
        self.game.card_tasks.file_errors = [result::START; 9];
        let now = self.game.audio.clock.as_ref().map_or(0, |c| c.now);
        let seconds = self.session_seconds();
        let (list, stamps) =
            super::save::start_list_dry(chan, request.run(), &request.tasks(), now, seconds);
        let done = !list.card_in;
        let r = list.result;
        for &w in &list.start {
            self.game.audio.clock_card_work(self.data, w);
        }
        assert!(
            done || !list.steps.is_empty(),
            "a snapshot's save that ends in its first call"
        );
        if done {
            // Nothing written: the list failed at its mount.
            self.game.card_tasks.saved_error = r;
            return r;
        }
        self.game.snap_write.save = Some(SnapSave {
            chan,
            list,
            next: 0,
            request,
            stamps,
            times: Vec::new(),
            seconds,
        });
        result::BUSY
    }

    /// The snapshot's save's next step (`lbCardNew_CompleteNextTask`): its wait point and
    /// transfers; busy until its last, which returns the list's result.
    pub(crate) fn snap_save_step(&mut self) -> i32 {
        let Some(save) = self.game.snap_write.save.as_mut() else {
            crate::game::code::unported_call("lbCardNew_CompleteNextTask with no list")
        };
        let work = save.list.steps[save.next];
        save.next += 1;
        let last = save.next == save.list.steps.len();
        let r = save.list.result;
        let results: Vec<(usize, i32)> = save
            .list
            .results
            .iter()
            .filter(|(at, _, _)| *at + 1 == save.next)
            .map(|&(_, f, e)| (f, e))
            .collect();
        for (f, e) in results {
            self.game.card_tasks.file_errors[f] = e;
        }
        let chan = save.chan;
        // The step's wait point, where a card pulled out meanwhile is taken from the list
        // (its insertion interrupt, [`super::save::card_ext`]).
        self.game.audio.clock_card_work(
            self.data,
            crate::audio::clock::CardWork {
                step: work.step,
                ..Default::default()
            },
        );
        if super::save::lost(chan) {
            return self.snap_save_lost(work);
        }
        self.game.audio.clock_card_work(
            self.data,
            crate::audio::clock::CardWork {
                step: false,
                ..work
            },
        );
        // A step that stamps the directory reads the clock in its transfers' chain, which
        // its end is a fraction of a millisecond past.
        let k = self.game.snap_write.save.as_ref().map_or(0, |s| s.next - 1);
        if self
            .game
            .snap_write
            .save
            .as_ref()
            .is_some_and(|s| s.stamps.contains(&k))
        {
            let now = self.session_seconds();
            if let Some(s) = self.game.snap_write.save.as_mut() {
                s.times.push(now);
            }
        }
        if last {
            let save = self
                .game
                .snap_write
                .save
                .take()
                .expect("the snapshot's save");
            let written = super::save::finish_list(
                save.chan,
                save.request.run(),
                &save.request.tasks(),
                save.seconds,
                &save.times,
            );
            assert_eq!(
                written, r,
                "the snapshot's save's list ended otherwise on the card"
            );
            self.game.card_tasks.saved_error = r;
            return r;
        }
        result::BUSY
    }

    /// The snapshot's save's step after its card was pulled out (`work` the step's work but
    /// its wait point): the step's `CARDFastOpen` for its sector's write finds no card, and
    /// its callback (`fn_8001A0B0`) gives file 0 and the list the result (15); the list's end
    /// task's `CARDUnmount` finds no card either, so nothing more takes time. The card keeps
    /// the transfers of the steps before, as ssbm-rs's probe of a pull between two of a
    /// save's writes logs it (`local/research/card-chain/slotb-pull-saveb.log`). A pull
    /// before another step (the open's, the create's or the unmount's) isn't ported, as no
    /// session reaches one.
    fn snap_save_lost(&mut self, work: crate::audio::clock::CardWork) -> i32 {
        let save = self
            .game
            .snap_write
            .save
            .take()
            .expect("the snapshot's save");
        let k = save.next - 1;
        if !matches!(
            work.chain,
            Some(crate::audio::clock::CardChain::Write { sectors: 2, .. })
        ) {
            crate::game::code::unported_call(&format!(
                "the snapshot's save with its card pulled out before its step {k}, not a sector's write"
            ));
        }
        // The transfers made: one a step before this one.
        let made = save.list.steps[..k]
            .iter()
            .filter(|w| w.chain.is_some())
            .count();
        let mut run = save.request.run();
        run.pull_after = Some(made);
        let (r, run) = super::save::finish_list_run(
            save.chan,
            run,
            &save.request.tasks(),
            save.seconds,
            &save.times,
        );
        let &(file, h) = run.callbacks.last().expect("the failed write's callback");
        assert_eq!(
            (file, melee_save::tasks::from_hsd(h), r),
            (0, result::DEVICE_ERROR, result::DEVICE_ERROR),
            "the snapshot's save ended otherwise with its card pulled out"
        );
        self.game.card_tasks.file_errors[0] = r;
        super::save::detach_slot(save.chan);
        self.game.card_tasks.saved_error = r;
        r
    }
}

/// `lbSnap_8001DC0C`'s comment: the title (Japanese when the console's language setting is)
/// and the date and time `seconds` after 2000-01-01, `"%s %02d/%02d %02d:%02d:%02d"`.
pub fn snapshot_comment(seconds: u32, japanese: bool) -> [u8; 0x40] {
    const EN: &[u8] = b"Super Smash Bros. Melee         Snapshot";
    // "大乱闘スマッシュブラザーズＤＸ  写真データ" in Shift-JIS.
    const JP: &[u8] = b"\x91\xe5\x97\x90\x93\xac\x83X\x83}\x83b\x83V\x83\x85\x83u\x83\x89\x83U\x81[\x83Y\x82c\x82w  \x8e\xca\x90^\x83f\x81[\x83^";
    let (_, m, d) = melee_save::melee::civil(seconds);
    let t = seconds % 86_400;
    let (hh, mm, ss) = (t / 3600, t / 60 % 60, t % 60);
    let text = [
        if japanese { JP } else { EN },
        format!(" {m:02}/{d:02} {hh:02}:{mm:02}:{ss:02}").as_bytes(),
    ]
    .concat();
    let mut out = [0u8; 0x40];
    let n = text.len().min(0x3F);
    out[..n].copy_from_slice(&text[..n]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(b: u8) -> Vec<u8> {
        vec![b; IMAGE_SIZE as usize]
    }

    #[test]
    fn a_rendering_frontend_s_copies_never_take_the_buffer() {
        let mut w = SnapWrite::default();
        w.will_give_frames();
        // Not even the first copy, before any frame given, reads what the buffer held.
        let unknown = w.frame_copied(0x8100_0000, || panic!("the buffer read"));
        assert_eq!(unknown, None);
        assert_eq!(w.take_frame().as_deref(), None);
        w.give_frame(frame(1));
        assert_eq!(w.take_frame().as_deref(), Some(frame(1).as_slice()));
        // The next copy waits for its own frame: the last one given isn't taken again.
        assert_eq!(
            w.frame_copied(0x8100_0000, || panic!("the buffer read")),
            None
        );
        assert_eq!(w.take_frame().as_deref(), None);
        w.give_frame(frame(2));
        assert_eq!(w.take_frame().as_deref(), Some(frame(2).as_slice()));
    }

    #[test]
    fn a_console_without_a_renderer_compresses_what_the_buffer_held() {
        let mut w = SnapWrite::default();
        let mut known = vec![true; IMAGE_SIZE as usize];
        known[5] = false;
        let unknown = w.frame_copied(0x8100_0000, || (frame(3), known.clone()));
        assert_eq!(unknown, Some(5));
        assert_eq!(w.take_frame().as_deref(), Some(frame(3).as_slice()));
        // Copied into again, the buffer still holds what it did (its image then the GPU's).
        assert_eq!(
            w.frame_copied(0x8100_0000, || panic!("the buffer read")),
            None
        );
        assert_eq!(w.take_frame().as_deref(), Some(frame(3).as_slice()));
        // Another buffer's bytes are its own.
        assert_eq!(
            w.frame_copied(0x8200_0000, || (frame(4), vec![true; IMAGE_SIZE as usize])),
            None
        );
        assert_eq!(w.take_frame().as_deref(), Some(frame(4).as_slice()));
    }

    #[test]
    fn snapshot_frames_stay_isolated_across_rollbacks_and_threads() {
        let mut a = SnapWrite::default();
        a.will_give_frames();
        a.give_frame(frame(11));

        // Snapshot before a speculative branch overwrites the pending frame.
        let saved = a.clone();
        assert_eq!(a.state_diff(&saved), None);

        a.frame_copied(0x8100_0000, || {
            panic!("renderer frame should not read heap")
        });
        a.give_frame(frame(22));
        assert!(a.state_diff(&saved).is_some());

        // A worker thread holding its own clone must never clobber or observe `saved`.
        let other_thread = std::thread::spawn(move || {
            assert_eq!(a.take_frame().as_deref(), Some(frame(22).as_slice()));
            a.give_frame(frame(33));
            a.take_frame().unwrap()[0]
        })
        .join()
        .unwrap();
        assert_eq!(other_thread, 33);

        // Restoring `saved` yields the exact original frame bytes.
        assert_eq!(saved.take_frame().as_deref(), Some(frame(11).as_slice()));
    }

    /// The snapshot's buffer: the first block of Camera Mode's game cache, at the same place in
    /// every session (docs/saves.md, "A snapshot that doesn't fit").
    const BUFFER: u32 = 0x811A_D6C0;

    /// A headless console's snapshot never overflows (docs/saves.md): its buffer holds the
    /// main menu's archive's bytes (`MnMaAll`, relocated where it was loaded), which lies at
    /// most as high as each language puts it and lower only when blocks before it are carried
    /// or already taken (the card's work areas and the pools' chunks, `0xC7C0` bytes); every
    /// such place, 32 bytes apart, compresses into the room. Reads `SSBM_DISC`; about a minute.
    #[test]
    #[ignore]
    fn the_headless_snapshot_fits_wherever_the_main_menu_lies() {
        let Ok(path) = std::env::var("SSBM_DISC") else {
            melee_local_data::skip!("no SSBM_DISC: skipping");
            return;
        };
        let disc = melee_data::disc::Disc::open(&path).expect("the disc");
        // The file's highest place (header first) in each language, and what it compresses to.
        for (name, top, at_top) in [
            ("MnMaAll.usd", 0x810F_8BA0u32, 248_093),
            ("MnMaAll.dat", 0x810F_8C60, 244_176),
        ] {
            let file = disc.read_file(name).expect("the main menu's archive");
            let archive = melee_data::archive::Archive::parse(&file).expect("an archive");
            let mut max = 0;
            for down in (0..=0xC7C0u32).step_by(0x20) {
                let at = top - down;
                // The file as `HSD_ArchiveParse` leaves it at `at`: each pointer word with the
                // data block's address added.
                let mut mem = file.clone();
                for &r in archive.relocs() {
                    let o = 0x20 + r as usize;
                    let w = u32::from_be_bytes(mem[o..o + 4].try_into().unwrap());
                    mem[o..o + 4].copy_from_slice(&w.wrapping_add(at + 0x20).to_be_bytes());
                }
                let from = (BUFFER - at) as usize;
                let window = &mem[from..from + IMAGE_SIZE as usize];
                let (size, _) = crate::hsd::jpeg::encode(
                    window,
                    i32::from(WIDTH),
                    i32::from(HEIGHT),
                    ROOM as usize,
                    crate::hsd::jpeg::quality(3),
                );
                assert_ne!(size, 0, "{name} {down:#x} lower: the snapshot doesn't fit");
                if down == 0 {
                    assert_eq!(size, at_top, "{name} where it lies");
                }
                max = max.max(size);
            }
            eprintln!("{name}: at most {max} bytes");
        }
    }
}
