//! The stage in a captured game: `stage_info`, the stage objects (`Ground`), the stage code's
//! other globals, the collision geometry, fog and the game camera, imported into a `Game` and
//! compared with memory.

use melee_data::archive::DataRef;
use melee_sim::game::gr::{
    self, CollUser, DynamicAttr, GrKind, GroundVars, StageArchive, StartHook, vars_kind,
};
use melee_sim::game::handles::{CodeRef, GroundId, StartHookId};
use melee_sim::game::mirror::{Cx, Mem, Mirror};
use melee_sim::game::structs::{Ground, GroundParam, StageInfo};
use melee_sim::hsd::fog::{Fog, FogAdj, FogId};
use melee_sim::hsd::object::RefCount;
use melee_sim::mp::{
    Bounds, Island, IslandId, Islands, Joint, JointDesc, Line, LineRange, Vec2, Vertex,
};
use melee_sim::mtx::Mtx44;
use melee_sim::vec::Vec3;

use crate::compare::Comparer;
use crate::import::{Importer, sym};
use crate::{Capture, MEM1};

/// grlast.c's static `yakumono_param` (`ssbm_types::tu::melee__gr__grlast::yakumono_param`),
/// one of several statics of that name.
pub const GRLAST_YAKUMONO: u32 = 0x804D_6AD0;

/// The static `yakumono_param`s of grstory.c, groldpupupu.c and grizumi.c.
pub const GRSTORY_YAKUMONO: u32 = 0x804D_69B8;
pub const GROLDPUPUPU_YAKUMONO: u32 = 0x804D_6A98;
pub const GRIZUMI_YAKUMONO: u32 = 0x804D_6968;
/// groldyoshi.c's (`ssbm_types::tu::melee__gr__groldyoshi::yakumono_param`).
pub const GROLDYOSHI_YAKUMONO: u32 = 0x804D_6A88;
/// grkraid.c's, and its debugging button's animation (`grKr_804D6A0C`).
pub const GRKRAID_YAKUMONO: u32 = 0x804D_6A08;
pub const GRKRAID_ANIM: u32 = 0x804D_6A0C;
/// grfourside.c's.
pub const GRFOURSIDE_YAKUMONO: u32 = 0x804D_69D8;
/// grgreatbay.c's (`grGb_804D69E0.x0`).
pub const GRGREATBAY_YAKUMONO: u32 = 0x804D_69E0;
/// groldkongo.c's (`ssbm_types::tu::melee__gr__groldkongo::yakumono_param`).
pub const GROLDKONGO_YAKUMONO: u32 = 0x804D_6A90;
/// grkinokoroute.c's (`ssbm_types::tu::melee__gr__grkinokoroute::yakumono_param`).
pub const GRKINOKOROUTE_YAKUMONO: u32 = 0x804D_6A50;
/// grshrineroute.c's (`ssbm_types::tu::melee__gr__grshrineroute::yakumono_param`).
pub const GRSHRINEROUTE_YAKUMONO: u32 = 0x804D_6A58;
/// grbigblueroute.c's (`ssbm_types::tu::melee__gr__grbigblueroute::yakumono_param`).
pub const GRBIGBLUEROUTE_YAKUMONO: u32 = 0x804D_6A68;
/// grpushon.c's (`ssbm_types::tu::melee__gr__grpushon::yakumono_param`).
pub const GRPUSHON_YAKUMONO: u32 = 0x804D_6AB8;
/// grzebesroute.c's (`ssbm_types::tu::melee__gr__grzebesroute::yakumono_param`).
pub const GRZEBESROUTE_YAKUMONO: u32 = 0x804D_6A60;
/// grfigure1.c's to grfigure3.c's (`ssbm_types::tu::melee__gr__grfigure1::yakumono_param` and
/// the others').
pub const GRFIGURE_YAKUMONO: [u32; 3] = [0x804D_6A70, 0x804D_6A78, 0x804D_6A80];
/// `grHr_804D6AD8` to `grHr_804D6AE4` and the Home-Run Contest's stage's `yakumono_param`.
pub const GRHOMERUN_STATICS: u32 = 0x804D_6AD8;
pub const GRHOMERUN_YAKUMONO: u32 = 0x804D_6AE8;
/// grshrine.c's (`ssbm_types::tu::melee__gr__grshrine::yakumono_param`).
pub const GRSHRINE_YAKUMONO: u32 = 0x804D_6A18;
/// gryorster.c's (`grYt_804D6A20.x0`).
pub const GRYORSTER_YAKUMONO: u32 = 0x804D_6A20;
/// grgarden.c's (`ssbm_types::tu::melee__gr__grgarden::yakumono_param`).
pub const GRGARDEN_YAKUMONO: u32 = 0x804D_6A28;
/// grkongo.c's (`ssbm_types::tu::melee__gr__grkongo::yakumono_param`), its bridge's planks
/// (`grKg_803E188C`) and posts (`grKg_804D6984`).
pub const GRKONGO_YAKUMONO: u32 = 0x804D_6980;
pub const GRKONGO_PLANKS: u32 = 0x803E_188C;
pub const GRKONGO_POSTS: u32 = 0x804D_6984;
/// grgreens.c's (`ssbm_types::tu::melee__gr__grgreens::yakumono_param`), its demo and waiting
/// flags (`grGr_804D6AAC`, `grGr_804D6AAD`) and its blocks' layout (`grGr_8049F9E0`).
pub const GRGREENS_YAKUMONO: u32 = 0x804D_6AA8;
pub const GRGREENS_DEMO: u32 = 0x804D_6AAC;
pub const GRGREENS_WAITING: u32 = 0x804D_6AAD;
pub const GRGREENS_LAYOUT: u32 = 0x8049_F9E0;
/// gronett.c's (`ssbm_types::tu::melee__gr__gronett::yakumono_param`) and `grOt_804D69C4`.
pub const GRONETT_YAKUMONO: u32 = 0x804D_69C0;
pub const GRONETT_X69C4: u32 = 0x804D_69C4;
/// grzebes.c's (`ssbm_types::tu::melee__gr__grzebes::yakumono_param`), its pop wait and
/// splash count (`grZe_804D6994`, `grZe_804D6998`), and its bounds, anchors and bubbles
/// (`grZe_8049F140`, `grZe_8049F158`, `grZe_8049F170`).
pub const GRZEBES_YAKUMONO: u32 = 0x804D_6990;
pub const GRZEBES_POP_WAIT: u32 = 0x804D_6994;
pub const GRZEBES_SPLASHES: u32 = 0x804D_6998;
pub const GRZEBES_BOUNDS: u32 = 0x8049_F140;
pub const GRZEBES_BUBBLES: u32 = 0x8049_F170;
/// `stage_info.map_gobjs`.
const MAP_GOBJS: u32 = 0x8049_E6C8 + 0x180;
/// grpura.c's (`ssbm_types::tu::melee__gr__grpura::yakumono_param`), and its table of the
/// joints its collision vertices follow (`grPu_803E6C0C`, 12 bytes an entry, the joint at +8).
pub const GRPURA_YAKUMONO: u32 = 0x804D_6AA0;
pub const GRPURA_VTX: u32 = 0x803E_6C0C;
/// grrcruise.c's (`ssbm_types::tu::melee__gr__grrcruise::yakumono_param`).
pub const GRRCRUISE_YAKUMONO: u32 = 0x804D_6A10;
/// grflatzone.c's (`ssbm_types::tu::melee__gr__grflatzone::yakumono_param`).
pub const GRFLATZONE_YAKUMONO: u32 = 0x804D_6AB0;
/// grinishie1.c's (`ssbm_types::tu::melee__gr__grinishie1::yakumono_param`).
pub const GRINISHIE1_YAKUMONO: u32 = 0x804D_69F8;
/// grinishie2.c's (`ssbm_types::tu::melee__gr__grinishie2::yakumono_param`).
pub const GRINISHIE2_YAKUMONO: u32 = 0x804D_6A00;
/// gricemt.c's (`ssbm_types::tu::melee__gr__gricemt::yakumono_param`) and the adventure's
/// first three fields (`grIm_804D69E8`, `grIm_804D69EC`, `grIm_804D69F0`).
pub const GRICEMT_YAKUMONO: u32 = 0x804D_69F4;
pub const GRICEMT_FIELDS: u32 = 0x804D_69E8;
/// grcorneria.c's (`ssbm_types::tu::melee__gr__grcorneria::yakumono_param`), its Arwing slots
/// (`arwing_gobjs`, `arwing_types`, `arwing_groups`), the slot being made, the wait, the
/// Arwings' hold and the demo flag (`grCn_804D69A4` to `grCn_804D69B0`), the Great Fox's points
/// (`grCn_803E1FAC`) and the debugging talk (`grCn_804D466C`).
pub const GRCORNERIA_YAKUMONO: u32 = 0x804D_69A0;
pub const GRCORNERIA_ARWINGS: u32 = 0x803E_1D68;
pub const GRCORNERIA_TYPES: u32 = 0x803E_1D74;
pub const GRCORNERIA_GROUPS: u32 = 0x803E_1D80;
pub const GRCORNERIA_SLOT: u32 = 0x804D_69A4;
pub const GRCORNERIA_POINTS: u32 = 0x803E_1FAC;
pub const GRCORNERIA_TALK: u32 = 0x804D_466C;
/// grvenom.c's (`ssbm_types::tu::melee__gr__grvenom::yakumono_param`), its Arwing slots
/// (`grVe_803E5348.arwing`, `grVe_803E5380`) and the slot being made, the wait, the Arwings' hold
/// (never written) and the demo flag (`grVe_804D6A34` to `grVe_804D6A40`).
pub const GRVENOM_YAKUMONO: u32 = 0x804D_6A30;
pub const GRVENOM_ARWINGS: u32 = 0x803E_5368;
pub const GRVENOM_TYPES: u32 = 0x803E_5374;
pub const GRVENOM_GROUPS: u32 = 0x803E_5380;
pub const GRVENOM_SLOT: u32 = 0x804D_6A34;
/// grcastle.c's (`ssbm_types::tu::melee__gr__grcastle::yakumono_param`), its wind source
/// (`grCs_804D6974`), the wind's turn (`grCs_804D45E0`) and whether it gusts (`grCs_804D45E4`).
pub const GRCASTLE_YAKUMONO: u32 = 0x804D_6970;
pub const GRCASTLE_WIND: u32 = 0x804D_6974;
pub const GRCASTLE_STEP: u32 = 0x804D_45E0;
pub const GRCASTLE_GUSTS: u32 = 0x804D_45E4;
/// grmutecity.c's (`ssbm_types::tu::melee__gr__grmutecity::yakumono_param`), whether its
/// track hurts (`grMc_804D69D4`), its race order (`grMc_8049F440`, and the word before it,
/// Brinstar's last bubble's object, which the order's sort reaches) and its cars
/// (`grMc_8049F4B8`, 0x2C bytes each).
pub const GRMUTECITY_YAKUMONO: u32 = 0x804D_69D0;
pub const GRMUTECITY_TRACK_LIVE: u32 = 0x804D_69D4;
pub const GRMUTECITY_ORDER: u32 = 0x8049_F440;
pub const GRMUTECITY_CARS: u32 = 0x8049_F4B8;
/// `stage_info.x6B0`, the stage parameters' address, which a Mute City car's `gen` holds.
const STAGE_PARAM_PTR: u32 = 0x8049_E6C8 + 0x6B0;
/// grbigblue.c's (`ssbm_types::tu::melee__gr__grbigblue::yakumono_param`) and its road
/// pieces (`grBb_TrackEntries`, 0x14 bytes each, the measured length at +8).
pub const GRBIGBLUE_YAKUMONO: u32 = 0x804D_69C8;
pub const GRBIGBLUE_TRACK: u32 = 0x803E_2ED8;
/// grbattle.c's static `yakumono_param` (`ssbm_types::tu::melee__gr__grbattle::yakumono_param`).
pub const GRBATTLE_YAKUMONO: u32 = 0x804D_6ACC;

/// The vertex, line and joint arrays' element sizes.
const VTX_SIZE: u32 = 0x18;
const LINE_SIZE: u32 = 8;
const JOINT_SIZE: u32 = 0x34;
const MAPLINE_SIZE: u32 = 0x10;
const MAPJOINT_SIZE: u32 = 0x28;

/// Where the random stage item's state `i` keeps its script: `it_804D6D38` points to the item
/// articles, and the random item's (`It_PKind_Random - It_Kind_Kuriboh`) states are 0x10 bytes
/// each, the script at +0xC.
fn yaku_slot(mem: &Capture, i: u32) -> u32 {
    let articles = mem.u32(sym("it_804D6D38"));
    let article = mem.u32(articles + 4 * (160 - 43));
    mem.u32(article + 0xC) + 0x10 * i + 0xC
}

fn mem(bytes: &[u8]) -> Mem<'_> {
    Mem { bytes, base: MEM1 }
}

impl Importer<'_> {
    fn f32_at(&self, a: u32) -> f32 {
        f32::from_bits(self.cap.u32(a))
    }

    fn u16_at(&self, a: u32) -> u16 {
        let i = (a - MEM1) as usize;
        u16::from_be_bytes(self.cap.call.mem1[i..i + 2].try_into().unwrap())
    }

    fn u8_at(&self, a: u32) -> u8 {
        self.cap.call.mem1[(a - MEM1) as usize]
    }

    /// A stage object, through its generated mirror, its variables typed for its stage.
    pub fn ground(&mut self, a: u32) -> GroundId {
        if let Some(&g) = self.maps.grounds.get(&a) {
            return g;
        }
        let id = GroundId(self.game.grounds.alloc(Ground::default()));
        self.maps.grounds.insert(a, id);
        let cap = self.cap;
        let m = mem(&cap.call.mem1);
        let mut g = Ground::import(&m, a, self);
        let grkind = GrKind::from_raw(self.cap.u32(sym("stage_info") + 0x88) as i32);
        g.u.vars = GroundVars::import_as(vars_kind(grkind, g.map_id), &m, a + 0xC4, self);
        self.game.grounds[id.0] = g;
        id
    }

    /// A collision joint's callback data: a stage object's GObj where the address is one
    /// (Fourside's roof), else its `Ground`.
    fn coll_user(&mut self, a: u32) -> Option<CollUser> {
        if a == 0 {
            return None;
        }
        if let Some(&g) = self.maps.gobjs.get(&a) {
            return Some(CollUser::GObj(g));
        }
        Some(CollUser::Ground(self.ground(a)))
    }

    pub fn start_hook(&mut self, a: u32) -> StartHookId {
        if let Some(&h) = self.maps.start_hooks.get(&a) {
            return h;
        }
        let id = StartHookId(self.game.gr.raw_parts_mut().start_hooks.alloc(StartHook {
            next: None,
            gobj: None,
            func: CodeRef(0),
        }));
        self.maps.start_hooks.insert(a, id);
        let next = self.cap.u32(a);
        let next = (next != 0).then(|| self.start_hook(next));
        let g = self.cap.u32(a + 4);
        let gobj = (g != 0).then(|| self.maps.gobjs[&g]);
        self.game.gr.raw_parts_mut().start_hooks[id.0] = StartHook {
            next,
            gobj,
            func: CodeRef(self.cap.u32(a + 8)),
        };
        id
    }

    pub fn fog(&mut self, a: u32) -> FogId {
        if let Some(&f) = self.maps.fogs.get(&a) {
            return f;
        }
        let id = FogId(self.game.objs.fogs.fogs.alloc(Fog::default()));
        self.maps.fogs.insert(a, id);
        let adj = match self.cap.u32(a + 0xC) {
            0 => None,
            p => {
                let mut mtx = Mtx44::default();
                for (i, v) in mtx.m.iter_mut().flatten().enumerate() {
                    *v = self.f32_at(p + 0xC + 4 * i as u32);
                }
                if self.cap.u32(p + 0x4C) != 0 {
                    self.unhandled.push("FogAdj with an animation".into());
                }
                let adj = FogAdj {
                    ref_count: RefCount(self.u16_at(p + 4)),
                    center: self.u16_at(p + 8) as i16,
                    width: self.u16_at(p + 0xA),
                    mtx,
                };
                Some(melee_sim::hsd::fog::FogAdjId(
                    self.game.objs.fogs.adjs.alloc(adj),
                ))
            }
        };
        let ao = self.cap.u32(a + 0x1C);
        let aobj = (ao != 0).then(|| self.aobj(ao));
        self.game.objs.fogs[id] = Fog {
            ref_count: RefCount(self.u16_at(a + 4)),
            ty: self.cap.u32(a + 8),
            fog_adj: adj,
            start: self.f32_at(a + 0x10),
            end: self.f32_at(a + 0x14),
            color: [
                self.u8_at(a + 0x18),
                self.u8_at(a + 0x19),
                self.u8_at(a + 0x1A),
                self.u8_at(a + 0x1B),
            ],
            stale_alpha: false,
            aobj,
        };
        id
    }

    /// The stage: `stage_info`, its parameters, the stage code's globals, the collision
    /// geometry, and the game camera. Call after [`Importer::world`].
    pub fn stage(&mut self) {
        let cap = self.cap;
        let m = mem(&cap.call.mem1);
        let info = sym("stage_info");
        self.game.stage_info = StageInfo::import(&m, info, self);
        let param = self.cap.u32(info + 0x6B0);
        *self.game.gr.raw_parts_mut().param =
            (param != 0).then(|| GroundParam::import(&m, param, self));
        let table = sym("grDatFiles_8049EE10");
        for i in 0..4 {
            let at = table + 0xC * i as u32;
            let archive = self.cap.u32(at);
            let archive_addr = archive;
            self.game.gr.raw_parts_mut().archives[i] = match archive {
                0 => None,
                _ => {
                    let map_head = self.cap.u32(at + 4);
                    let map_head = (map_head != 0).then(|| self.data.get(map_head)).flatten();
                    let id = map_head.map(|d| d.archive);
                    if id.is_none() {
                        self.unhandled
                            .push(format!("stage archive {i} without map_head"));
                    }
                    id.map(|archive| StageArchive {
                        archive,
                        map_head,
                        kind: self.cap.u32(at + 8),
                        addr: archive_addr,
                    })
                }
            };
        }
        // The stage's marked materials (`grDatFiles_801C6228`, as each archive was registered),
        // as memory has them: Pokémon Stadium's transformation file has none while it's
        // registered in every capture (its buffer is lbDvd's preload of entry 0x7D5).
        for i in 0..4 {
            let at = table + 0xC * i;
            let head = cap.u32(at + 4);
            if cap.u32(at) == 0 || head == 0 {
                continue;
            }
            let (list, n) = (cap.u32(head + 0x28), cap.u32(head + 0x2C));
            for k in 0..if list != 0 { n } else { 0 } {
                let desc = cap.u32(list + 4 * k);
                if desc != 0
                    && cap.u32(desc + 4) & 1 << 26 != 0
                    && let Some(d) = self.data_or_unhandled(desc)
                {
                    *self.game.objs.rendermode_patches.entry(d).or_default() |= 1 << 26;
                }
            }
        }
        let yaku = cap.u32(info + 0x6B4);
        if yaku != 0 {
            let mut i = 1;
            while cap.u32(yaku + 4 * i) != 0 {
                if let Some(d) = self.data_or_unhandled(cap.u32(yaku_slot(cap, i))) {
                    self.game.gr.raw_parts_mut().yaku_scripts.push((i as u8, d));
                }
                i += 1;
            }
        }
        let buf = self.cap.u32(sym("Ground_804D6950"));
        *self.game.gr.raw_parts_mut().coll_off = (buf != 0).then(|| {
            let i = (buf - MEM1) as usize;
            cap.call.mem1[i..i + 64].try_into().unwrap()
        });
        *self.game.gr.raw_parts_mut().coll_stamp = self.u16_at(sym("Ground_804D6954")) as i16;
        let areas = sym("grDynamicAttr_8049EFA0");
        let index = |p: u32| (p != 0).then(|| ((p - areas) / 0x24) as u8);
        let attrs = self.game.gr.raw_parts_mut().dynamic_attrs;
        for (k, a) in attrs.areas.iter_mut().enumerate() {
            let at = areas + 0x24 * k as u32;
            *a = DynamicAttr {
                next: index(cap.u32(at)),
                attr: cap.u32(at + 4) as i32,
                pos: Vec3::new(
                    f32::from_bits(cap.u32(at + 8)),
                    f32::from_bits(cap.u32(at + 0xC)),
                    f32::from_bits(cap.u32(at + 0x10)),
                ),
                floor: cap.u32(at + 0x14) as i32,
                radius: f32::from_bits(cap.u32(at + 0x18)),
                timer: cap.u32(at + 0x1C) as i32,
            };
        }
        attrs.active = index(cap.u32(sym("grDynamicAttr_804D6960")));
        attrs.free = index(cap.u32(sym("grDynamicAttr_804D6964")));
        *self.game.gr.raw_parts_mut().coll_generation = cap.u32(sym("mpColl_804D64AC")) as i32;
        *self.game.gr.raw_parts_mut().anime_loop = (
            self.f32_at(sym("grAnime_804D6958")),
            self.f32_at(sym("grAnime_804D695C")),
        );
        *self.game.gr.raw_parts_mut().stkind = cap.u32(sym("selected_stage")) as i32;
        let yaku = cap.u32(GRLAST_YAKUMONO);
        *self.game.gr.raw_parts_mut().last_yakumono = self.data_or_unhandled(yaku);
        let yaku = cap.u32(GRBATTLE_YAKUMONO);
        *self.game.gr.raw_parts_mut().battle_yakumono = self.data_or_unhandled(yaku);
        crate::stadium::import_statics(self);
        let yaku = cap.u32(GRSTORY_YAKUMONO);
        *self.game.gr.raw_parts_mut().story_yakumono = self.data_or_unhandled(yaku);
        let yaku = cap.u32(GROLDPUPUPU_YAKUMONO);
        *self.game.gr.raw_parts_mut().oldpupupu_yakumono = self.data_or_unhandled(yaku);
        let yaku = cap.u32(GRIZUMI_YAKUMONO);
        *self.game.gr.raw_parts_mut().izumi_yakumono = self.data_or_unhandled(yaku);
        let yaku = cap.u32(GROLDYOSHI_YAKUMONO);
        *self.game.gr.raw_parts_mut().oldyoshi_yakumono = self.data_or_unhandled(yaku);
        let yaku = cap.u32(GRKRAID_YAKUMONO);
        *self.game.gr.raw_parts_mut().kraid_yakumono = self.data_or_unhandled(yaku);
        *self.game.gr.raw_parts_mut().kraid_anim = cap.u32(GRKRAID_ANIM) as i32;
        *self.game.gr.raw_parts_mut().test_turn = f32::from_bits(cap.u32(sym("grTe_804D6A48")));
        let yaku = cap.u32(GRFOURSIDE_YAKUMONO);
        *self.game.gr.raw_parts_mut().fourside_yakumono = self.data_or_unhandled(yaku);
        let yaku = cap.u32(GRGREATBAY_YAKUMONO);
        *self.game.gr.raw_parts_mut().greatbay_yakumono = self.data_or_unhandled(yaku);
        let yaku = cap.u32(GROLDKONGO_YAKUMONO);
        *self.game.gr.raw_parts_mut().oldkongo_yakumono = self.data_or_unhandled(yaku);
        let yaku = cap.u32(GRKINOKOROUTE_YAKUMONO);
        *self.game.gr.raw_parts_mut().kinokoroute_yakumono = self.data_or_unhandled(yaku);
        let yaku = cap.u32(GRSHRINEROUTE_YAKUMONO);
        *self.game.gr.raw_parts_mut().shrineroute_yakumono = self.data_or_unhandled(yaku);
        let yaku = cap.u32(GRBIGBLUEROUTE_YAKUMONO);
        *self.game.gr.raw_parts_mut().bigblueroute_yakumono = self.data_or_unhandled(yaku);
        let yaku = cap.u32(GRPUSHON_YAKUMONO);
        *self.game.gr.raw_parts_mut().pushon_yakumono = self.data_or_unhandled(yaku);
        let yaku = cap.u32(GRZEBESROUTE_YAKUMONO);
        *self.game.gr.raw_parts_mut().zebesroute_yakumono = self.data_or_unhandled(yaku);
        for (i, at) in gr::target_test::YAKUMONO_STATICS.into_iter().enumerate() {
            let yaku = cap.u32(at);
            self.game.gr.raw_parts_mut().target_yakumono[i] = self.data_or_unhandled(yaku);
        }
        for (i, addr) in GRFIGURE_YAKUMONO.into_iter().enumerate() {
            let yaku = cap.u32(addr);
            self.game.gr.raw_parts_mut().figure_yakumono[i] = self.data_or_unhandled(yaku);
        }
        let yaku = cap.u32(GRHOMERUN_YAKUMONO);
        let h = self.game.gr.raw_parts_mut().homerun;
        h.scale = f32::from_bits(cap.u32(GRHOMERUN_STATICS));
        h.ticks = cap.u32(GRHOMERUN_STATICS + 4) as i32;
        h.max_dist = f32::from_bits(cap.u32(GRHOMERUN_STATICS + 8));
        h.ratio = f32::from_bits(cap.u32(GRHOMERUN_STATICS + 0xC));
        self.game.gr.raw_parts_mut().homerun.yakumono = self.data_or_unhandled(yaku);
        let yaku = cap.u32(GRSHRINE_YAKUMONO);
        *self.game.gr.raw_parts_mut().shrine_yakumono = self.data_or_unhandled(yaku);
        let yaku = cap.u32(GRYORSTER_YAKUMONO);
        *self.game.gr.raw_parts_mut().yorster_yakumono = self.data_or_unhandled(yaku);
        let yaku = cap.u32(GRGARDEN_YAKUMONO);
        *self.game.gr.raw_parts_mut().garden_yakumono = self.data_or_unhandled(yaku);
        let yaku = cap.u32(GRKONGO_YAKUMONO);
        *self.game.gr.raw_parts_mut().kongo_yakumono = self.data_or_unhandled(yaku);
        let yaku = cap.u32(GRGREENS_YAKUMONO);
        *self.game.gr.raw_parts_mut().greens_yakumono = self.data_or_unhandled(yaku);
        self.game.gr.raw_parts_mut().greens.demo = self.u8_at(GRGREENS_DEMO);
        self.game.gr.raw_parts_mut().greens.waiting = self.u8_at(GRGREENS_WAITING);
        for i in 0..0x20u32 {
            self.game.gr.raw_parts_mut().greens.layout[i as usize] =
                self.u8_at(GRGREENS_LAYOUT + i);
        }
        let yaku = cap.u32(GRZEBES_YAKUMONO);
        *self.game.gr.raw_parts_mut().zebes_yakumono = self.data_or_unhandled(yaku);
        let yaku = cap.u32(GRONETT_YAKUMONO);
        *self.game.gr.raw_parts_mut().onett_yakumono = self.data_or_unhandled(yaku);
        *self.game.gr.raw_parts_mut().onett_unread = cap.u32(GRONETT_X69C4) as i32;
        let yaku = cap.u32(GRCORNERIA_YAKUMONO);
        *self.game.gr.raw_parts_mut().corneria_yakumono = self.data_or_unhandled(yaku);
        self.import_corneria();
        let yaku = cap.u32(GRVENOM_YAKUMONO);
        *self.game.gr.raw_parts_mut().venom_yakumono = self.data_or_unhandled(yaku);
        self.import_venom();
        self.import_zebes();
        self.import_mutecity();
        for i in 0..15u32 {
            let at = GRKONGO_PLANKS + 0x18 * i;
            let j = cap.u32(at + 4);
            let jobj = self.import_handle_jobj(j);
            let p = &mut self.game.gr.raw_parts_mut().kongo.planks[i as usize];
            p.jobj = jobj;
            p.angle = f32::from_bits(cap.u32(at + 0xC));
            p.speed = f32::from_bits(cap.u32(at + 0x10));
            p.height = f32::from_bits(cap.u32(at + 0x14));
        }
        for i in 0..2u32 {
            let j = cap.u32(GRKONGO_POSTS + 4 * i);
            self.game.gr.raw_parts_mut().kongo.posts[i as usize] = self.import_handle_jobj(j);
        }
        let yaku = cap.u32(GRRCRUISE_YAKUMONO);
        *self.game.gr.raw_parts_mut().rcruise_yakumono = self.data_or_unhandled(yaku);
        let yaku = cap.u32(GRBIGBLUE_YAKUMONO);
        *self.game.gr.raw_parts_mut().bigblue_yakumono = self.data_or_unhandled(yaku);
        for i in 0..12u32 {
            let at = GRBIGBLUE_TRACK + 0x14 * i + 8;
            self.game.gr.raw_parts_mut().bigblue.track_deltas[i as usize] = Vec3::new(
                f32::from_bits(cap.u32(at)),
                f32::from_bits(cap.u32(at + 4)),
                f32::from_bits(cap.u32(at + 8)),
            );
        }
        let yaku = cap.u32(GRMUTECITY_YAKUMONO);
        *self.game.gr.raw_parts_mut().mutecity_yakumono = self.data_or_unhandled(yaku);
        let yaku = cap.u32(GRPURA_YAKUMONO);
        *self.game.gr.raw_parts_mut().pura_yakumono = self.data_or_unhandled(yaku);
        let yaku = cap.u32(GRFLATZONE_YAKUMONO);
        *self.game.gr.raw_parts_mut().flatzone_yakumono = self.data_or_unhandled(yaku);
        let yaku = cap.u32(GRINISHIE1_YAKUMONO);
        *self.game.gr.raw_parts_mut().inishie1_yakumono = self.data_or_unhandled(yaku);
        let yaku = cap.u32(GRINISHIE2_YAKUMONO);
        *self.game.gr.raw_parts_mut().inishie2_yakumono = self.data_or_unhandled(yaku);
        let yaku = cap.u32(GRICEMT_YAKUMONO);
        *self.game.gr.raw_parts_mut().icemt_yakumono = self.data_or_unhandled(yaku);
        for i in 0..3 {
            let g = cap.u32(GRICEMT_FIELDS + 4 * i);
            self.game.gr.raw_parts_mut().icemt_fields[i as usize] = self.import_handle_gobj(g);
        }
        let yaku = cap.u32(GRCASTLE_YAKUMONO);
        *self.game.gr.raw_parts_mut().castle_yakumono = self.data_or_unhandled(yaku);
        let (pool, w) = (cap.u32(gr::vars::WIND_POOL), cap.u32(GRCASTLE_WIND));
        *self.game.gr.raw_parts_mut().castle = gr::peachs_castle::Globals {
            wind: (w != 0).then(|| (w.wrapping_sub(pool) / gr::vars::WIND_SIZE) as u8),
            step: self.f32_at(GRCASTLE_STEP),
            gusts: self.u8_at(GRCASTLE_GUSTS),
        };
        let n = gr::poke_floats::VTX_COUNT as u32;
        let vtx: Vec<u32> = (0..n).map(|i| cap.u32(GRPURA_VTX + 0xC * i + 8)).collect();
        self.game.gr.raw_parts_mut().pura_vtx_jobjs.clear();
        if vtx.iter().any(|&p| p != 0) {
            for p in vtx {
                let j = self.import_handle_jobj(p);
                self.game.gr.raw_parts_mut().pura_vtx_jobjs.push(j);
            }
        }
        *self.game.gr.raw_parts_mut().battle_demo = self.u8_at(sym("isDemoFight")) != 0;
        *self.game.gr.raw_parts_mut().game_mode = self.u8_at(sym("state_machine"));
        let points = sym("grLib_8049EF58");
        for (i, p) in self
            .game
            .gr
            .raw_parts_mut()
            .start_points
            .iter_mut()
            .enumerate()
        {
            let at = points + 0xC * i as u32;
            *p = Vec3::new(
                f32::from_bits(cap.u32(at)),
                f32::from_bits(cap.u32(at + 4)),
                f32::from_bits(cap.u32(at + 8)),
            );
        }
        let gobj_at = |s: &mut Self, a: u32| {
            let p = s.cap.u32(a);
            s.import_handle_gobj(p)
        };
        *self.game.gr.raw_parts_mut().devices = gr::FtDevices {
            coll_count: cap.u32(sym("ft_804D6570")) as i32,
            bury_count: cap.u32(sym("ftDevice_BuryThingCount")) as i32,
            wind_count: cap.u32(sym("ft_804D6578")) as i32,
            device: gobj_at(self, sym("ft_80459A68")),
            device_type: cap.u32(sym("ft_80459A68") + 4),
            device_cb: match cap.u32(sym("ft_80459A68") + 8) {
                0 => None,
                a => Some(melee_sim::game::handles::CodeRef(a)),
            },
            bury: [
                gobj_at(self, sym("ftDevice_BuryThings")),
                gobj_at(self, sym("ftDevice_BuryThings") + 0xC),
            ],
            bury_type: [
                cap.u32(sym("ftDevice_BuryThings") + 4),
                cap.u32(sym("ftDevice_BuryThings") + 0x10),
            ],
            bury_cb: [8, 0x14].map(|o| match cap.u32(sym("ftDevice_BuryThings") + o) {
                0 => None,
                a => Some(melee_sim::game::handles::CodeRef(a)),
            }),
            device2: gobj_at(self, sym("ft_80459A8C")),
            device2_type: cap.u32(sym("ft_80459A8C") + 4),
            device2_cb: match cap.u32(sym("ft_80459A8C") + 8) {
                0 => None,
                a => Some(melee_sim::game::handles::CodeRef(a)),
            },
        };
        let articles = sym("it_804A0F60");
        for k in 0..30 {
            let a = cap.u32(articles + 4 * k as u32);
            self.game.gr.raw_parts_mut().stage_articles[k] = self.data_or_unhandled(a);
        }
        let z = sym("lbl_8049F030");
        let slots = cap.u32(z + 4);
        *self.game.gr.raw_parts_mut().zako = gr::zako::Zako {
            spawns: self.data_or_unhandled(cap.u32(z)),
            slots: (slots != 0).then(|| {
                (0..81)
                    .map(|i| {
                        let e = slots + 0xC * i;
                        let item = cap.u32(e + 4);
                        gr::zako::Slot {
                            point: self.u16_at(e) as i16,
                            timer: self.u16_at(e + 2) as i16,
                            item: self.import_handle_gobj(item),
                            trophy: Some(cap.u32(e + 8) as i32),
                        }
                    })
                    .collect()
            }),
            cursor: self.u16_at(z + 8) as i16,
            flags: self.u8_at(z + 0xA),
            addr: slots,
        };
        *self.game.gr.raw_parts_mut().winds = winds(|a| cap.u32(a));
        *self.game.gr.raw_parts_mut().wind_level = cap.u32(sym("lb_804D63B4")) as i32;
        self.game.geometry = self.geometry();
        self.globals();
        self.camera();
        self.game.objs.rng.seed = cap.u32(sym("seed"));
        // Animated particle events reach the game's effects once it has set this.
        let dptcl = cap.u32(sym("dptcl_callback")) != 0;
        melee_sim::hsd::jobj::set_dptcl_callback(&mut self.game.objs, dptcl);
        // The Slippi ruleset's codes the game runs (Final Destination's background is one).
        (self.game.rules, self.game.ucf) = crate::playback::rules(&cap.call.mem1);
    }

    /// HSD's ID table (`default_table`): joints by the descriptor they were loaded from.
    pub fn ids(&mut self) {
        let table = sym("default_table");
        for b in 0..101 {
            let mut e = self.cap.u32(table + 4 * b);
            while e != 0 {
                let (key, value) = (self.cap.u32(e + 4), self.cap.u32(e + 8));
                match (self.data.get(key), value) {
                    (Some(k), v) if v != 0 => {
                        let j = self.jobj(v);
                        self.game.objs.ids.insert(k, j);
                    }
                    _ => self
                        .unhandled
                        .push(format!("ID table entry {key:#x} -> {value:#x}")),
                }
                e = self.cap.u32(e);
            }
        }
    }

    /// A GObj by address, as the mirror's handles import one.
    fn import_handle_gobj(&mut self, a: u32) -> Option<melee_sim::hsd::gobj::GObjId> {
        use melee_sim::game::mirror::Cx;
        self.import_handle("GObjId", a)
            .map(melee_sim::hsd::gobj::GObjId)
    }

    /// A JObj by address, likewise.
    fn import_handle_jobj(&mut self, a: u32) -> Option<melee_sim::hsd::jobj::JObjId> {
        use melee_sim::game::mirror::Cx;
        self.import_handle("JObjId", a)
            .map(melee_sim::hsd::jobj::JObjId::new)
    }

    pub(crate) fn data_or_unhandled(&mut self, a: u32) -> Option<DataRef> {
        if a == 0 {
            return None;
        }
        let d = self.data.get(a);
        if d.is_none() {
            self.unhandled
                .push(format!("data pointer {a:#x} outside loaded archives"));
        }
        d
    }

    /// The collision geometry, if `mpLibLoad` has loaded the current stage's: mplib's joints
    /// describe the stage's `coll_data` (until then they belong to the previous stage).
    fn geometry(&mut self) -> Option<gr::Geometry> {
        let joints = self.cap.u32(sym("groundCollJoint"));
        let coll = coll_data(self.cap.u32(sym("stage_info") + 0x6AC));
        if joints == 0 || coll == 0 || self.cap.u32(joints + 4) != self.cap.u32(coll + 0x24) {
            return None;
        }
        let cap = self.cap;
        let r32 = |a: u32| cap.u32(a);
        let coll = coll_data(r32(sym("stage_info") + 0x6AC));
        let range = |s: &Self, at: u32| LineRange {
            start: s.u16_at(at) as i16,
            count: s.u16_at(at + 2) as i16,
        };
        let vtx = r32(sym("groundCollVtx"));
        let lines = r32(sym("groundCollLine"));
        let lines_addr = lines;
        let joints = r32(sym("groundCollJoint"));
        let n_vtx = r32(coll + 4);
        let n_lines = r32(coll + 0xC);
        let n_joints = r32(coll + 0x28);
        let vertices = (0..n_vtx)
            .map(|i| {
                let a = vtx + VTX_SIZE * i;
                let f = |o| self.f32_at(a + o);
                Vertex {
                    base: Vec2 { x: f(0), y: f(4) },
                    pos: Vec2 { x: f(8), y: f(0xC) },
                    prev: Vec2 {
                        x: f(0x10),
                        y: f(0x14),
                    },
                }
            })
            .collect();
        let lines = (0..n_lines)
            .map(|i| {
                let cl = lines + LINE_SIZE * i;
                let ml = r32(cl);
                let h = |o| self.u16_at(ml + o);
                Line {
                    v0: h(0),
                    v1: h(2),
                    prev: h(4) as i16,
                    next: h(6) as i16,
                    prev_link: h(8) as i16,
                    next_link: h(0xA) as i16,
                    hi_flags: h(0xC),
                    lo_flags: h(0xE),
                    flags: r32(cl + 4),
                }
            })
            .collect();
        let joint_index = |p: u32| (p != 0).then(|| ((p - joints) / JOINT_SIZE) as u16);
        let mut out = Vec::new();
        for i in 0..n_joints {
            let a = joints + JOINT_SIZE * i;
            let d = r32(a + 4);
            let desc = JointDesc {
                ranges: std::array::from_fn(|g| range(self, d + 4 * g as u32)),
                left: self.f32_at(d + 0x14),
                bottom: self.f32_at(d + 0x18),
                right: self.f32_at(d + 0x1C),
                top: self.f32_at(d + 0x20),
                vtx_start: self.u16_at(d + 0x24) as i16,
                vtx_count: self.u16_at(d + 0x26) as i16,
            };
            let jo = r32(a + 0x20);
            let jobj = (jo != 0).then(|| self.jobj(jo));
            let code = |p: u32| (p != 0).then_some(CodeRef(p));
            let ledge_user_data = self.coll_user(r32(a + 0x28));
            let user_data = self.coll_user(r32(a + 0x30));
            out.push(Joint {
                next: joint_index(r32(a)),
                desc,
                flags: r32(a + 8),
                stamp: self.u16_at(a + 0xC) as i16,
                dirty: self.u8_at(a + 0xE) & 0x80 != 0,
                bounding_min: Vec2 {
                    x: self.f32_at(a + 0x10),
                    y: self.f32_at(a + 0x14),
                },
                bounding_max: Vec2 {
                    x: self.f32_at(a + 0x18),
                    y: self.f32_at(a + 0x1C),
                },
                jobj,
                ledge_callback: code(r32(a + 0x24)),
                ledge_user_data,
                callback: code(r32(a + 0x2C)),
                user_data,
            });
        }
        let boxes = sym("mpLib_80458868");
        let bounds = std::array::from_fn(|k| {
            let at = boxes + 0x10 * k as u32;
            Bounds {
                top: self.f32_at(at),
                bottom: self.f32_at(at + 4),
                left: self.f32_at(at + 8),
                right: self.f32_at(at + 0xC),
            }
        });
        let islands = self.islands();
        let mut g = gr::Geometry::blank();
        let p = g.raw_parts_mut();
        // An import starts from the capture's stamps, none left over the GPU's pixels.
        *p.render_stamps = Vec::new();
        *p.debug_rom = r32(sym("DbLevel")) as i32 >= melee_sim::game::gm::DB_DEBUG_ROM;
        *p.vertices = vertices;
        *p.lines = lines;
        *p.joints = out;
        *p.ranges = std::array::from_fn(|g| range(self, coll + 0x10 + 4 * g as u32));
        *p.list_start = joint_index(r32(sym("jointListStart")));
        *p.list_end = joint_index(r32(sym("jointListEnd")));
        *p.checked_bounding = r32(sym("didCheckBounding")) != 0;
        *p.bounds = bounds;
        *p.generation = r32(sym("mpColl_804D64AC")) as i32;
        *p.islands = islands;
        *p.joints_addr = joints;
        *p.vertices_addr = vtx;
        *p.lines_addr = lines_addr;
        *p.lines_data = None;
        g.reserve_dynamic_islands();
        Some(g)
    }

    /// Every island on the lists, in list order.
    fn islands(&mut self) -> Islands {
        let heads = sym("mpIsland_80458E88");
        let mut isl = Islands::default();
        let mut ids = std::collections::HashMap::new();
        let mut heads_out = [None; 9];
        for (k, head) in heads_out.iter_mut().enumerate() {
            let a = self.cap.u32(heads + 4 * k as u32);
            *head = (a != 0).then(|| island_id(self, &mut isl, &mut ids, a));
        }
        let [
            floors,
            ceilings,
            floors_end,
            ceilings_end,
            dynamic_floors,
            dynamic_ceilings,
            dead_floors,
            dead_ceilings,
            spare,
        ] = heads_out;
        Islands {
            arena: isl.arena,
            addrs: isl.addrs,
            floors,
            ceilings,
            floors_end,
            ceilings_end,
            dynamic_floors,
            dynamic_ceilings,
            dead_floors,
            dead_ceilings,
            spare,
        }
    }
}

/// The island at `a` and those after it, in the arena.
fn island_id(
    imp: &Importer,
    isl: &mut Islands,
    ids: &mut std::collections::HashMap<u32, IslandId>,
    a: u32,
) -> IslandId {
    let mut cur = a;
    let mut first = None;
    let mut prev: Option<IslandId> = None;
    loop {
        if let Some(&id) = ids.get(&cur) {
            if let Some(p) = prev {
                isl.arena[p.0 as usize].next = Some(id);
            }
            return first.unwrap_or(id);
        }
        let id = IslandId(isl.arena.len() as u32);
        ids.insert(cur, id);
        let f = |o| imp.f32_at(cur + o);
        isl.addrs.push(cur);
        isl.arena.push(Island {
            next: None,
            left_vtx: imp.u16_at(cur + 4),
            right_vtx: imp.u16_at(cur + 6),
            left: Vec3::new(f(8), f(0xC), f(0x10)),
            right: Vec3::new(f(0x14), f(0x18), f(0x1C)),
            flags: imp.cap.u32(cur + 0x20) as i32,
            first_line: imp.u16_at(cur + 0x24) as i16,
            last_line: imp.u16_at(cur + 0x26) as i16,
            joint: imp.u16_at(cur + 0x28) as i16,
        });
        if let Some(p) = prev {
            isl.arena[p.0 as usize].next = Some(id);
        }
        first.get_or_insert(id);
        prev = Some(id);
        cur = imp.cap.u32(cur);
        if cur == 0 {
            return first.unwrap();
        }
    }
}

impl Comparer<'_> {
    /// A stage object, the first time it's met.
    pub(crate) fn ground(&mut self, path: &str, o: GroundId, t: u32) {
        if !Self::pair(
            &mut self.maps.grounds,
            &mut self.seen,
            &self.stale,
            &mut self.diffs,
            "ground",
            path,
            Some(o),
            t,
        ) {
            return;
        }
        let m = mem(self.mem);
        let g = &self.game.grounds[o.0];
        let gpath = format!("{path} ground");
        self.begin_block("ground", t, &gpath);
        match ground_render_target_view(self.game, o, t, self.mem) {
            // A block that held the GPU's pixels: compared over a copy of theirs that holds
            // ours where ours still has the image's fill.
            Some(block) => {
                let view = Mem {
                    bytes: &block,
                    base: t,
                };
                g.compare(&view, t, &gpath, self);
            }
            None => g.compare(&m, t, &gpath, self),
        }
        self.block = None;
        // A stage object's dynamics chain (Rainbow Cruise's flag): each link, where both sides
        // have one (the handles compare with the variables).
        if let GroundVars::RCruiseFlag(v) = &self.game.grounds[o.0].u.vars {
            let mut ours = v.chain.data;
            let mut theirs = self.u32(t + 0xC4);
            let mut k = 0;
            while let Some(d) = ours
                && theirs != 0
            {
                let link = self.game.fighter_dynamics[d.0].clone();
                link.compare(&m, theirs, &format!("{path} ground chain@{k}"), self);
                ours = link.next;
                theirs = self.u32(theirs + 0x90);
                k += 1;
            }
        }
    }

    pub(crate) fn fog(&mut self, path: &str, o: FogId, t: u32) {
        if !Self::pair(
            &mut self.maps.fogs,
            &mut self.seen,
            &self.stale,
            &mut self.diffs,
            "fog",
            path,
            Some(o),
            t,
        ) {
            return;
        }
        let f = self.game.objs.fogs[o].clone();
        // A stale alpha (`Fog::stale_alpha`) is a stack byte nothing reads: it isn't compared.
        let alpha = |a: u8| if f.stale_alpha { 0 } else { a };
        self.check(
            path,
            "refs, type and range",
            (
                f.ref_count.0,
                f.ty,
                f.start.to_bits(),
                f.end.to_bits(),
                [f.color[0], f.color[1], f.color[2], alpha(f.color[3])],
            ),
            (
                self.u16(t + 4),
                self.u32(t + 8),
                self.u32(t + 0x10),
                self.u32(t + 0x14),
                [
                    self.u8(t + 0x18),
                    self.u8(t + 0x19),
                    self.u8(t + 0x1A),
                    alpha(self.u8(t + 0x1B)),
                ],
            ),
        );
        let adj = self.u32(t + 0xC);
        match (f.fog_adj, adj) {
            (None, 0) => {}
            (Some(a), p) if p != 0 => {
                let ours = &self.game.objs.fogs.adjs[a.0];
                let mtx: Vec<u32> = ours.mtx.m.iter().flatten().map(|v| v.to_bits()).collect();
                let theirs: Vec<u32> = (0..16).map(|k| self.u32(p + 0xC + 4 * k)).collect();
                self.check(
                    path,
                    "range adjustment",
                    (ours.ref_count.0, ours.center, ours.width, mtx),
                    (
                        self.u16(p + 4),
                        self.u16(p + 8) as i16,
                        self.u16(p + 0xA),
                        theirs,
                    ),
                );
            }
            (o, t) => self.diff(path, "range adjustment", o, format!("{t:#x}")),
        }
        self.aobj(&format!("{path} aobj"), f.aobj, self.u32(t + 0x1C));
    }

    /// The stage: `stage_info`, its parameters, the stage code's globals, the collision
    /// geometry, and the game camera.
    pub fn stage(&mut self) {
        let game = self.game;
        // The stage's statics compare in the scenes that run a stage and before any stage
        // (`Comparer::match_statics_live`): only stage code reads them, and a value that changed
        // in between shows when the next stage's scene compares them again.
        if !self.match_statics_live() {
            return;
        }
        use melee_sim::game::gm::machine::{is_match_scene, scene_kind};
        let m = mem(self.mem);
        let info = sym("stage_info");
        game.stage_info.compare(&m, info, "stage_info", self);
        let param = self.u32(info + 0x6B0);
        match (game.gr.raw_parts().param, param) {
            (None, 0) => {}
            (Some(p), a) if a != 0 => p.compare(&m, a, "stage param", self),
            (o, t) => self.diff("stage param", "presence", o.is_some(), format!("{t:#x}")),
        }
        let table = sym("grDatFiles_8049EE10");
        for (i, ours) in game.gr.raw_parts().archives.iter().enumerate() {
            let at = table + 0xC * i as u32;
            let theirs = (self.u32(at) != 0).then(|| {
                let mh = self.u32(at + 4);
                (
                    (mh != 0).then(|| self.data.get(mh)).flatten(),
                    self.u32(at + 8),
                )
            });
            self.check(
                &format!("stage archive {i}"),
                "map_head and kind",
                ours.as_ref().map(|a| (a.map_head, a.kind)),
                theirs,
            );
            if let (Some(a), Some(_)) = (ours, theirs) {
                let mh = self.u32(at + 4);
                let id = self.data.get(mh).map(|d| d.archive);
                self.check(
                    &format!("stage archive {i}"),
                    "archive",
                    Some(a.archive),
                    id,
                );
                if game.objs.heap.active {
                    self.check(
                        &format!("stage archive {i}"),
                        "HSD_Archive address",
                        a.addr,
                        self.u32(at),
                    );
                }
            }
        }
        for (&desc, &bits) in &game.objs.rendermode_patches {
            // A mark in a stage file its scene let go of went with the file (a later load of
            // it is marked again as it's registered).
            let Some(at) = self.data.try_addr(desc) else {
                continue;
            };
            let mem = self.u32(at + 4);
            self.check(
                &format!("MObjDesc {desc:?}"),
                "rendermode marks",
                bits,
                mem & bits,
            );
        }
        for &(i, script) in game.gr.raw_parts().yaku_scripts {
            let articles = self.u32(sym("it_804D6D38"));
            let article = self.u32(articles + 4 * (160 - 43));
            let slot = self.u32(article + 0xC) + 0x10 * u32::from(i) + 0xC;
            let theirs = self.u32(slot);
            // A script of an earlier stage's that this one doesn't replace names its freed file.
            use melee_sim::game::mirror::Cx;
            self.compare_data(&format!("yaku script {i}"), Some(script), theirs);
        }
        let buf = self.u32(sym("Ground_804D6950"));
        let theirs = (buf != 0).then(|| {
            let i = (buf - MEM1) as usize;
            <[u8; 64]>::try_from(&self.mem[i..i + 64]).unwrap()
        });
        self.check(
            "Ground_804D6950",
            "collision switches",
            *game.gr.raw_parts().coll_off,
            theirs,
        );
        self.check(
            "Ground_804D6954",
            "stamp",
            *game.gr.raw_parts().coll_stamp,
            self.u16(sym("Ground_804D6954")) as i16,
        );
        self.start_hooks(
            *game.stage_info.raw_parts().start_hooks,
            self.u32(info + 0x6A4),
        );
        self.dynamic_attrs();
        let generation = self.u32(sym("mpColl_804D64AC")) as i32;
        let ours = game
            .geometry
            .as_ref()
            .map_or(*game.gr.raw_parts().coll_generation, |g| g.generation());
        self.check("mpColl_804D64AC", "update counter", ours, generation);
        self.check(
            "grAnime_804D6958",
            "loop frames",
            (
                game.gr.raw_parts().anime_loop.0.to_bits(),
                game.gr.raw_parts().anime_loop.1.to_bits(),
            ),
            (
                self.u32(sym("grAnime_804D6958")),
                self.u32(sym("grAnime_804D695C")),
            ),
        );
        self.check(
            "selected_stage",
            "stkind",
            *game.gr.raw_parts().stkind,
            self.u32(sym("selected_stage")) as i32,
        );
        // Final Destination's and Battlefield's parameters stay set past their match too, into
        // its freed file where its scene's heap held it (a debug VS match's).
        {
            use melee_sim::game::mirror::Cx;
            let yaku = self.u32(GRLAST_YAKUMONO);
            self.compare_data(
                "grLast yakumono_param data",
                *game.gr.raw_parts().last_yakumono,
                yaku,
            );
            let yaku = self.u32(GRBATTLE_YAKUMONO);
            self.compare_data(
                "grBattle yakumono_param data",
                *game.gr.raw_parts().battle_yakumono,
                yaku,
            );
        }
        crate::stadium::compare_statics(self);
        for (name, at, ours) in [
            (
                "grStory yakumono_param",
                GRSTORY_YAKUMONO,
                *game.gr.raw_parts().story_yakumono,
            ),
            (
                "grOldPupupu yakumono_param",
                GROLDPUPUPU_YAKUMONO,
                *game.gr.raw_parts().oldpupupu_yakumono,
            ),
            (
                "grIzumi yakumono_param",
                GRIZUMI_YAKUMONO,
                *game.gr.raw_parts().izumi_yakumono,
            ),
            (
                "grOldYoshi yakumono_param",
                GROLDYOSHI_YAKUMONO,
                *game.gr.raw_parts().oldyoshi_yakumono,
            ),
            (
                "grKraid yakumono_param",
                GRKRAID_YAKUMONO,
                *game.gr.raw_parts().kraid_yakumono,
            ),
            (
                "grFourside yakumono_param",
                GRFOURSIDE_YAKUMONO,
                *game.gr.raw_parts().fourside_yakumono,
            ),
            (
                "grGreatBay yakumono_param",
                GRGREATBAY_YAKUMONO,
                *game.gr.raw_parts().greatbay_yakumono,
            ),
            (
                "grOldKongo yakumono_param",
                GROLDKONGO_YAKUMONO,
                *game.gr.raw_parts().oldkongo_yakumono,
            ),
            (
                "grKinokoRoute yakumono_param",
                GRKINOKOROUTE_YAKUMONO,
                *game.gr.raw_parts().kinokoroute_yakumono,
            ),
            (
                "grShrineRoute yakumono_param",
                GRSHRINEROUTE_YAKUMONO,
                *game.gr.raw_parts().shrineroute_yakumono,
            ),
            (
                "grBigBlueRoute yakumono_param",
                GRBIGBLUEROUTE_YAKUMONO,
                *game.gr.raw_parts().bigblueroute_yakumono,
            ),
            (
                "grPushOn yakumono_param",
                GRPUSHON_YAKUMONO,
                *game.gr.raw_parts().pushon_yakumono,
            ),
            (
                "grZebesRoute yakumono_param",
                GRZEBESROUTE_YAKUMONO,
                *game.gr.raw_parts().zebesroute_yakumono,
            ),
            (
                "grFigure1 yakumono_param",
                GRFIGURE_YAKUMONO[0],
                game.gr.raw_parts().figure_yakumono[0],
            ),
            (
                "grFigure2 yakumono_param",
                GRFIGURE_YAKUMONO[1],
                game.gr.raw_parts().figure_yakumono[1],
            ),
            (
                "grFigure3 yakumono_param",
                GRFIGURE_YAKUMONO[2],
                game.gr.raw_parts().figure_yakumono[2],
            ),
            (
                "grHomeRun yakumono_param",
                GRHOMERUN_YAKUMONO,
                game.gr.raw_parts().homerun.yakumono,
            ),
            (
                "grShrine yakumono_param",
                GRSHRINE_YAKUMONO,
                *game.gr.raw_parts().shrine_yakumono,
            ),
            (
                "grYorster yakumono_param",
                GRYORSTER_YAKUMONO,
                *game.gr.raw_parts().yorster_yakumono,
            ),
            (
                "grGarden yakumono_param",
                GRGARDEN_YAKUMONO,
                *game.gr.raw_parts().garden_yakumono,
            ),
            (
                "grKongo yakumono_param",
                GRKONGO_YAKUMONO,
                *game.gr.raw_parts().kongo_yakumono,
            ),
            (
                "grGreens yakumono_param",
                GRGREENS_YAKUMONO,
                *game.gr.raw_parts().greens_yakumono,
            ),
            (
                "grZebes yakumono_param",
                GRZEBES_YAKUMONO,
                *game.gr.raw_parts().zebes_yakumono,
            ),
            (
                "grOnett yakumono_param",
                GRONETT_YAKUMONO,
                *game.gr.raw_parts().onett_yakumono,
            ),
            (
                "grRCruise yakumono_param",
                GRRCRUISE_YAKUMONO,
                *game.gr.raw_parts().rcruise_yakumono,
            ),
            (
                "grPura yakumono_param",
                GRPURA_YAKUMONO,
                *game.gr.raw_parts().pura_yakumono,
            ),
            (
                "grFlatzone yakumono_param",
                GRFLATZONE_YAKUMONO,
                *game.gr.raw_parts().flatzone_yakumono,
            ),
            (
                "grInishie1 yakumono_param",
                GRINISHIE1_YAKUMONO,
                *game.gr.raw_parts().inishie1_yakumono,
            ),
            (
                "grInishie2 yakumono_param",
                GRINISHIE2_YAKUMONO,
                *game.gr.raw_parts().inishie2_yakumono,
            ),
            (
                "grIceMt yakumono_param",
                GRICEMT_YAKUMONO,
                *game.gr.raw_parts().icemt_yakumono,
            ),
            (
                "grCorneria yakumono_param",
                GRCORNERIA_YAKUMONO,
                *game.gr.raw_parts().corneria_yakumono,
            ),
            (
                "grVenom yakumono_param",
                GRVENOM_YAKUMONO,
                *game.gr.raw_parts().venom_yakumono,
            ),
            (
                "grCastle yakumono_param",
                GRCASTLE_YAKUMONO,
                *game.gr.raw_parts().castle_yakumono,
            ),
            (
                "grMuteCity yakumono_param",
                GRMUTECITY_YAKUMONO,
                *game.gr.raw_parts().mutecity_yakumono,
            ),
            (
                "grBigBlue yakumono_param",
                GRBIGBLUE_YAKUMONO,
                *game.gr.raw_parts().bigblue_yakumono,
            ),
        ] {
            // A stage's parameters stay set past its match, into its freed file.
            use melee_sim::game::mirror::Cx;
            self.compare_data(&format!("{name} data"), ours, self.u32(at));
        }
        for (i, at) in gr::target_test::YAKUMONO_STATICS.into_iter().enumerate() {
            use melee_sim::game::mirror::Cx;
            let ours = game.gr.raw_parts().target_yakumono[i];
            self.compare_data(&format!("grT yakumono_param {i} data"), ours, self.u32(at));
        }
        // A stage's own statics compare on that stage: past its match they name its freed
        // heap, ours as well, and only its code reads them.
        let on = |k: gr::GrKind| *game.stage_info.raw_parts().grkind == k;
        if on(gr::GrKind::Zebes) {
            self.compare_zebes();
        }
        for (i, g) in game.gr.raw_parts().icemt_fields.iter().enumerate() {
            if !on(gr::GrKind::Icemt) {
                break;
            }
            use melee_sim::game::mirror::Cx;
            let theirs = self.u32(GRICEMT_FIELDS + 4 * i as u32);
            self.compare_handle(
                &format!("grIm_804D69E8[{i}]"),
                "GObjId",
                g.map(|g| g.0),
                theirs,
            );
        }
        if on(gr::GrKind::Corneria) {
            self.compare_corneria();
        }
        if on(gr::GrKind::Homerun) {
            let h = game.gr.raw_parts().homerun;
            self.check(
                "grHr_804D6AD8",
                "scale, ticks, max_dist, ratio",
                (
                    h.scale.to_bits(),
                    h.ticks,
                    h.max_dist.to_bits(),
                    h.ratio.to_bits(),
                ),
                (
                    self.u32(GRHOMERUN_STATICS),
                    self.u32(GRHOMERUN_STATICS + 4) as i32,
                    self.u32(GRHOMERUN_STATICS + 8),
                    self.u32(GRHOMERUN_STATICS + 0xC),
                ),
            );
        }
        if on(gr::GrKind::Venom) {
            self.compare_venom();
        }
        let castle = game.gr.raw_parts().castle;
        let pool = self.u32(gr::vars::WIND_POOL);
        let w = castle
            .wind
            .map_or(0, |i| pool + gr::vars::WIND_SIZE * u32::from(i));
        if on(gr::GrKind::Castle) {
            self.check(
                "grCs_804D6974",
                "castle statics",
                (w, castle.step.to_bits(), castle.gusts),
                (
                    self.u32(GRCASTLE_WIND),
                    self.u32(GRCASTLE_STEP),
                    self.u8(GRCASTLE_GUSTS),
                ),
            );
        }
        if on(gr::GrKind::MuteCity) {
            self.compare_mutecity();
        }
        for (i, d) in game.gr.raw_parts().bigblue.track_deltas.iter().enumerate() {
            let at = GRBIGBLUE_TRACK + 0x14 * i as u32 + 8;
            self.check(
                &format!("grBb_TrackEntries[{i}]"),
                "delta",
                [d.x, d.y, d.z].map(f32::to_bits),
                [self.u32(at), self.u32(at + 4), self.u32(at + 8)],
            );
        }
        self.check(
            "grOt_804D69C4",
            "onett x69c4",
            *game.gr.raw_parts().onett_unread,
            self.u32(GRONETT_X69C4) as i32,
        );
        let greens = game.gr.raw_parts().greens;
        self.check(
            "grGr_804D6AAC",
            "greens flags",
            [greens.demo, greens.waiting],
            [self.u8(GRGREENS_DEMO), self.u8(GRGREENS_WAITING)],
        );
        self.check(
            "grGr_8049F9E0",
            "greens layout",
            greens.layout,
            std::array::from_fn(|i| self.u8(GRGREENS_LAYOUT + i as u32)),
        );
        self.check(
            "grKr_804D6A0C",
            "kraid anim",
            *game.gr.raw_parts().kraid_anim,
            self.u32(GRKRAID_ANIM) as i32,
        );
        self.check(
            "grTe_804D6A48",
            "test stage turn",
            game.gr.raw_parts().test_turn.to_bits(),
            self.u32(sym("grTe_804D6A48")),
        );
        self.check(
            "isDemoFight",
            "demo",
            *game.gr.raw_parts().battle_demo,
            self.u8(sym("isDemoFight")) != 0,
        );
        self.check(
            "state_machine",
            "game mode",
            *game.gr.raw_parts().game_mode,
            self.u8(sym("state_machine")),
        );
        let points = sym("grLib_8049EF58");
        for (i, p) in game.gr.raw_parts().start_points.iter().enumerate() {
            let at = points + 0xC * i as u32;
            self.check(
                &format!("grLib_8049EF58[{i}]"),
                "start point",
                [p.x, p.y, p.z].map(f32::to_bits),
                [self.u32(at), self.u32(at + 4), self.u32(at + 8)],
            );
        }
        let d = game.gr.raw_parts().devices.clone();
        let gobj_pair = |s: &Self, a: u32| {
            let p = s.u32(a);
            (p != 0).then(|| s.maps.gobjs.get(&p).copied())
        };
        self.check(
            "ftdevice",
            "counts",
            (d.coll_count, d.bury_count, d.wind_count),
            (
                self.u32(sym("ft_804D6570")) as i32,
                self.u32(sym("ftDevice_BuryThingCount")) as i32,
                self.u32(sym("ft_804D6578")) as i32,
            ),
        );
        self.check(
            "ftdevice",
            "devices",
            [d.device, d.bury[0], d.bury[1], d.device2].map(|g| g.map(Some)),
            [
                gobj_pair(self, sym("ft_80459A68")),
                gobj_pair(self, sym("ftDevice_BuryThings")),
                gobj_pair(self, sym("ftDevice_BuryThings") + 0xC),
                gobj_pair(self, sym("ft_80459A8C")),
            ],
        );
        let kongo = game.gr.raw_parts().kongo;
        let jobj_pair = |s: &Self, a: u32| {
            let p = s.u32(a);
            (p != 0).then(|| s.maps.jobjs.get(&p).copied())
        };
        for (i, pl) in kongo.planks.iter().enumerate() {
            if !on(gr::GrKind::Kongo) {
                break;
            }
            let at = GRKONGO_PLANKS + 0x18 * i as u32;
            self.check(
                &format!("grKg_803E188C[{i}]"),
                "angle, speed and height",
                [pl.angle, pl.speed, pl.height].map(f32::to_bits),
                [self.u32(at + 0xC), self.u32(at + 0x10), self.u32(at + 0x14)],
            );
            self.check(
                &format!("grKg_803E188C[{i}]"),
                "joint",
                pl.jobj.map(Some),
                jobj_pair(self, at + 4),
            );
        }
        if on(gr::GrKind::Kongo) {
            self.check(
                "grKg_804D6984",
                "posts",
                kongo.posts.map(|j| j.map(Some)),
                [
                    jobj_pair(self, GRKONGO_POSTS),
                    jobj_pair(self, GRKONGO_POSTS + 4),
                ],
            );
        }
        for i in 0..gr::poke_floats::VTX_COUNT {
            if !on(gr::GrKind::Pura) {
                break;
            }
            let ours = game.gr.raw_parts().pura_vtx_jobjs.get(i).copied().flatten();
            self.check(
                &format!("grPu_803E6C0C[{i}]"),
                "joint",
                ours.map(Some),
                jobj_pair(self, GRPURA_VTX + 0xC * i as u32 + 8),
            );
        }
        let things = sym("ftDevice_BuryThings");
        for i in 0..2u32 {
            let at = things + 0xC * i;
            let theirs = (self.u32(at + 4), self.u32(at + 8));
            let ours = (
                d.bury_type[i as usize],
                d.bury_cb[i as usize].map_or(0, |c| c.0),
            );
            // A slot never filled holds what the reset left (`x0` alone is cleared).
            if d.bury[i as usize].is_some() {
                self.check(
                    &format!("ftDevice_BuryThings[{i}]"),
                    "type and callback",
                    ours,
                    theirs,
                );
            }
        }
        let articles = sym("it_804A0F60");
        for k in 0..30 {
            // An earlier stage's article this one doesn't replace names its freed file.
            let a = self.u32(articles + 4 * k as u32);
            use melee_sim::game::mirror::Cx;
            self.compare_data(
                &format!("it_804A0F60[{k}]"),
                game.gr.raw_parts().stage_articles[k],
                a,
            );
        }
        let z = sym("lbl_8049F030");
        let zk = game.gr.raw_parts().zako;
        // Past the match scene whose heap held the slots (the results screen's, and the next
        // match's until its stage's start sets them again, `grZakoGenerator_801CAE04` from the
        // stage's `OnStart` some 84 ticks in), the pointer names freed memory, ours the last
        // match's slots, which nothing reads until then: the slots are this scene's while the
        // spawner's process (`fn_801CADBC`, made with them) lives, and a dangling pointer
        // compares by its address. The enemy table's pointer (`x0`, into the stage's file) is
        // the same: the file goes with the scene, and the pointer compares as data in a file
        // gone (by where it was), until the next stage's start writes it.
        let in_match = is_match_scene(scene_kind(game.machine.scene_info));
        let started = game
            .world
            .procs
            .iter()
            .any(|(_, p)| p.on_invoke == CodeRef(0x801C_ADBC));
        let spawns = self.u32(z);
        {
            use melee_sim::game::mirror::Cx;
            self.compare_data("zako spawns", zk.spawns, spawns);
        }
        self.check(
            "zako",
            "cursor and flags",
            (zk.cursor, zk.flags),
            (self.u16(z + 8) as i16, self.u8(z + 0xA)),
        );
        let slots = self.u32(z + 4);
        match (&zk.slots, slots) {
            // The freed slots' block by address, where the allocator model knows it.
            _ if !(in_match && started) && zk.slots.is_some() => {
                if zk.addr != 0 && zk.addr != slots {
                    self.diff(
                        "zako",
                        "slots (freed)",
                        format!("{:#x}", zk.addr),
                        format!("{slots:#x}"),
                    );
                }
            }
            (None, 0) => {}
            (Some(ours), t) if t != 0 => {
                for (i, o) in ours.iter().enumerate() {
                    let e = t + 0xC * i as u32;
                    self.check(
                        &format!("zako slot {i}"),
                        "fields",
                        (o.point, o.timer),
                        (self.u16(e) as i16, self.u16(e + 2) as i16),
                    );
                    // The trophy word is unknown until written (`Slot::trophy`).
                    if let Some(trophy) = o.trophy {
                        self.check(
                            &format!("zako slot {i}"),
                            "x8",
                            trophy,
                            self.u32(e + 8) as i32,
                        );
                    }
                    // A slot's GObj can be one freed since (a dangling pointer, compared by
                    // address).
                    use melee_sim::game::mirror::Cx;
                    let theirs = self.u32(e + 4);
                    self.compare_handle(
                        &format!("zako slot {i} item"),
                        "GObjId",
                        o.item.map(|g| g.0),
                        theirs,
                    );
                }
            }
            (o, t) => self.diff("zako", "slots", o.is_some(), format!("{t:#x}")),
        }
        let word = |a: u32| {
            let i = (a - MEM1) as usize;
            u32::from_be_bytes(self.mem[i..i + 4].try_into().unwrap())
        };
        let mut theirs = winds(word);
        // A session's heap: a free source's fields and every source's `x2` and `x3` keep
        // what the block held (`lb_800100B0` writes neither, and nothing reads them):
        // compared are the lists and the blowing sources' fields (docs/engine.md).
        if crate::leftovers::enabled() {
            let ours = game.gr.raw_parts().winds;
            let mut blowing = Vec::new();
            let mut cur = theirs.active;
            while let Some(c) = cur {
                if blowing.contains(&c) {
                    break;
                }
                blowing.push(c);
                cur = theirs.next[usize::from(c)];
            }
            for i in 0..8u8 {
                let (o, t) = (
                    &ours.entries[usize::from(i)],
                    &mut theirs.entries[usize::from(i)],
                );
                t.pad_a = o.pad_a;
                t.pad_b = o.pad_b;
                if !blowing.contains(&i) {
                    *t = *o;
                }
            }
        }
        // By bit pattern: a free source keeps what its block held, NaNs among it.
        if wind_bits(game.gr.raw_parts().winds) != wind_bits(&theirs) {
            self.diff(
                "lb_804D63A8",
                "wind sources",
                game.gr.raw_parts().winds,
                &theirs,
            );
        }
        self.check(
            "lb_804D63B4",
            "wind level",
            *game.gr.raw_parts().wind_level,
            self.u32(sym("lb_804D63B4")) as i32,
        );
        if let Some(g) = &game.geometry {
            self.geometry(g);
        }
        self.camera();
        self.check(
            "seed",
            "random seed",
            game.objs.rng.seed,
            self.u32(sym("seed")),
        );
    }

    /// HSD's ID table: each entry's joint pairs with ours for the same descriptor.
    pub fn ids(&mut self) {
        let table = sym("default_table");
        let mut theirs = 0;
        for b in 0..101 {
            let mut e = self.u32(table + 4 * b);
            while e != 0 {
                let (key, value) = (self.u32(e + 4), self.u32(e + 8));
                // A key in a file the original's scene freed while the table still holds it,
                // where ours holds the same key.
                let gone = || {
                    self.gone
                        .and_then(|p| p.gone_ref(key))
                        .filter(|&k| self.game.objs.ids.get(k).is_some())
                };
                if let Some(k) = self.data.get(key).or_else(gone) {
                    theirs += 1;
                    let ours = self.game.objs.ids.get(k);
                    // An entry another key held for a joint since freed names its address
                    // (`jobj::DANGLING`), as the original's keeps the freed pointer.
                    if let Some(o) = ours
                        && (melee_sim::hsd::jobj::DANGLING..melee_sim::hsd::pool::UNKNOWN)
                            .contains(&o.raw())
                    {
                        if o.raw() != value {
                            self.diff(&format!("ID table {k:?}"), "freed joint", o.raw(), value);
                        }
                        e = self.u32(e);
                        continue;
                    }
                    // A freed joint the table still names dangles, compared by address: one
                    // the capture held freed, or one freed since (Kirby's copy costume's
                    // parts, which the table names after they're taken down).
                    let pool = &self.game.objs.jobjs.pool;
                    let dangling = ours.and_then(|o| {
                        self.maps.dangling_jobjs.get(&o.raw()).copied().or_else(|| {
                            (pool.is_free(o.raw()) && pool.addr(o.raw()) != 0)
                                .then(|| pool.addr(o.raw()))
                        })
                    });
                    if let Some(addr) = dangling {
                        if addr != value {
                            self.diff(&format!("ID table {k:?}"), "dangling joint", addr, value);
                        }
                        e = self.u32(e);
                        continue;
                    }
                    let mut paired = self.maps.jobjs.get(&value).copied();
                    if paired.is_none() && ours.is_some() {
                        // A joint no GObj reaches (a constraint's target): pair it here.
                        self.jobj_tree(&format!("ID table {k:?}"), ours, value);
                        paired = self.maps.jobjs.get(&value).copied();
                    }
                    if ours.is_none() || ours != paired {
                        self.diff(
                            &format!("ID table {k:?}"),
                            "joint",
                            ours,
                            format!("{value:#x} (paired with {paired:?})"),
                        );
                    }
                }
                e = self.u32(e);
            }
        }
        // Stack descriptors' keys aren't data, and memory's aren't counted either.
        let ours = self
            .game
            .objs
            .ids
            .iter()
            .filter(|&(k, _)| melee_sim::hsd::id::is_data_key(k))
            .count();
        self.check("ID table", "entries", ours, theirs);
    }

    fn start_hooks(&mut self, o: Option<StartHookId>, t: u32) {
        let (mut o, mut t) = (o, t);
        let mut i = 0;
        while o.is_some() || t != 0 {
            let path = format!("start hook {i}");
            if !Self::pair(
                &mut self.maps.start_hooks,
                &mut self.seen,
                &self.stale,
                &mut self.diffs,
                "start hook",
                &path,
                o,
                t,
            ) || o.is_none()
                || t == 0
            {
                if o.is_some() != (t != 0) {
                    self.diff(&path, "presence", o.is_some(), format!("{t:#x}"));
                }
                break;
            }
            let h = self.game.gr.raw_parts().start_hooks[o.unwrap().0].clone();
            let g = self.u32(t + 4);
            let theirs = (g != 0).then(|| self.maps.gobjs.get(&g).copied());
            self.check(&path, "GObj", h.gobj.map(Some), theirs);
            self.check(&path, "function", h.func.0, self.u32(t + 8));
            o = h.next;
            t = self.u32(t);
            i += 1;
        }
    }

    fn dynamic_attrs(&mut self) {
        let areas = sym("grDynamicAttr_8049EFA0");
        let index = |p: u32| (p != 0).then(|| ((p - areas) / 0x24) as u8);
        let attrs = self.game.gr.raw_parts().dynamic_attrs.clone();
        for (k, a) in attrs.areas.iter().enumerate() {
            let at = areas + 0x24 * k as u32;
            self.check(
                &format!("dynamic attribute {k}"),
                "fields",
                (
                    a.next,
                    a.attr,
                    [a.pos.x, a.pos.y, a.pos.z, a.radius].map(f32::to_bits),
                    a.floor,
                    a.timer,
                ),
                (
                    index(self.u32(at)),
                    self.u32(at + 4) as i32,
                    [
                        self.u32(at + 8),
                        self.u32(at + 0xC),
                        self.u32(at + 0x10),
                        self.u32(at + 0x18),
                    ],
                    self.u32(at + 0x14) as i32,
                    self.u32(at + 0x1C) as i32,
                ),
            );
        }
        self.check(
            "dynamic attributes",
            "lists",
            (attrs.active, attrs.free),
            (
                index(self.u32(sym("grDynamicAttr_804D6960"))),
                index(self.u32(sym("grDynamicAttr_804D6964"))),
            ),
        );
    }

    /// The collision geometry, as `tools/leaf-check/tests/leaf/mplib/state.rs` compares it.
    fn geometry(&mut self, g: &gr::Geometry) {
        let g = g.raw_parts();
        let coll = coll_data(self.u32(sym("stage_info") + 0x6AC));
        let vtx = self.u32(sym("groundCollVtx"));
        let lines = self.u32(sym("groundCollLine"));
        let joints = self.u32(sym("groundCollJoint"));
        self.check(
            "geometry",
            "counts",
            (
                g.vertices.len() as u32,
                g.lines.len() as u32,
                g.joints.len() as u32,
            ),
            (
                self.u32(coll + 4),
                self.u32(coll + 0xC),
                self.u32(coll + 0x28),
            ),
        );
        for (i, v) in g.vertices.iter().enumerate() {
            let a = vtx + VTX_SIZE * i as u32;
            let theirs: [u32; 6] = std::array::from_fn(|k| self.u32(a + 4 * k as u32));
            let ours = [v.base.x, v.base.y, v.pos.x, v.pos.y, v.prev.x, v.prev.y].map(f32::to_bits);
            self.check(&format!("geometry vertex {i}"), "positions", ours, theirs);
        }
        let maplines = self.u32(coll + 8);
        for (i, l) in g.lines.iter().enumerate() {
            let cl = lines + LINE_SIZE * i as u32;
            let ml = self.u32(cl);
            let path = format!("geometry line {i}");
            self.check(&path, "record", ml, maplines + MAPLINE_SIZE * i as u32);
            let theirs: [u16; 8] = std::array::from_fn(|k| self.u16(ml + 2 * k as u32));
            let ours = [
                l.v0,
                l.v1,
                l.prev as u16,
                l.next as u16,
                l.prev_link as u16,
                l.next_link as u16,
                l.hi_flags,
                l.lo_flags,
            ];
            self.check(&path, "record fields", ours, theirs);
            self.check(&path, "flags", l.flags, self.u32(cl + 4));
        }
        let descs = self.u32(coll + 0x24);
        let joint_index = |p: u32| (p != 0).then(|| ((p - joints) / JOINT_SIZE) as u16);
        for (j, joint) in g.joints.iter().enumerate() {
            let a = joints + JOINT_SIZE * j as u32;
            let path = format!("geometry joint {j}");
            self.check(&path, "next", joint.next, joint_index(self.u32(a)));
            self.check(
                &path,
                "descriptor",
                self.u32(a + 4),
                descs + MAPJOINT_SIZE * j as u32,
            );
            self.check(
                &path,
                "flags and dirty",
                (joint.flags, joint.dirty),
                (self.u32(a + 8), self.u8(a + 0xE) & 0x80 != 0),
            );
            // The stamp a stage's load leaves unset: a session's heap leftover until the
            // joint's first move (docs/engine.md); one the GPU's pixels left is out until then
            // (its read stops the simulation).
            let render = g.render_stamps.contains(&(j as u16));
            // A stamp over bytes the heap's image doesn't know: its owner's layout isn't
            // ported (the comparer's unlaid-layout stop, as a fighter's or an item's).
            let unlaid = !render && joint.stamp != self.u16(a + 0xC) as i16 && {
                let ours = (joint.stamp as u16).to_be_bytes();
                let before = self.diffs.len();
                let _ = self.unlaid_view(a + 0xC, 2, None, |l, _| l.put_bytes(a + 0xC, &ours));
                self.diffs.len() > before
            };
            if !render && !unlaid && joint.stamp != self.u16(a + 0xC) as i16 {
                self.begin_block("coll joint", a, &path);
                self.mismatch(
                    &format!("{path}.stamp"),
                    format!("{}", joint.stamp),
                    format!("{}", self.u16(a + 0xC) as i16),
                );
                self.block = None;
            }
            let ours = [
                joint.bounding_min.x,
                joint.bounding_min.y,
                joint.bounding_max.x,
                joint.bounding_max.y,
            ]
            .map(f32::to_bits);
            let theirs: [u32; 4] = std::array::from_fn(|k| self.u32(a + 0x10 + 4 * k as u32));
            self.check(&path, "bounds", ours, theirs);
            // A joint freed since (Pokémon Stadium's transformation pieces) dangles, compared
            // by address.
            let jo = self.u32(a + 0x20);
            let freed =
                (self.game.gr.raw_parts().freed_coll_jobjs.iter()).find(|&&(k, _)| k == j as i32);
            if let (None, Some(&(_, addr))) = (joint.jobj, freed) {
                self.check(&path, "freed joint's address", addr, jo);
            } else {
                use melee_sim::game::mirror::Cx;
                self.compare_handle(
                    &format!("{path} joint"),
                    "JObjId",
                    joint.jobj.map(|j| j.raw()),
                    jo,
                );
            }
            self.check(
                &path,
                "callbacks",
                (
                    joint.ledge_callback.map_or(0, |c| c.0),
                    joint.callback.map_or(0, |c| c.0),
                ),
                (self.u32(a + 0x24), self.u32(a + 0x2C)),
            );
            for (name, ours, off) in [
                ("ledge user data", joint.ledge_user_data, 0x28),
                ("user data", joint.user_data, 0x30),
            ] {
                let t = self.u32(a + off);
                // A stage object destroyed since (one of the adventure's Icicle Mountain's
                // first fields, whose falling ice's joint keeps its callback) dangles, compared
                // by the address its block had.
                if let Some(CollUser::Ground(g)) = ours
                    && self.game.grounds.is_free(g.0)
                {
                    let addr = self.game.grounds.addr(g.0);
                    self.check(&path, &format!("{name} (freed)"), addr, t);
                    continue;
                }
                let theirs = (t != 0).then(|| {
                    self.maps
                        .gobjs
                        .get(&t)
                        .map(|&g| CollUser::GObj(g))
                        .or_else(|| self.maps.grounds.get(&t).map(|&g| CollUser::Ground(g)))
                });
                self.check(&path, name, ours.map(Some), theirs);
            }
        }
        self.check(
            "geometry",
            "joint list",
            (g.list_start, g.list_end),
            (
                joint_index(self.u32(sym("jointListStart"))),
                joint_index(self.u32(sym("jointListEnd"))),
            ),
        );
        self.check(
            "geometry",
            "bounding flag",
            g.checked_bounding,
            self.u32(sym("didCheckBounding")) != 0,
        );
        let boxes = sym("mpLib_80458868");
        let ours: Vec<u32> = g
            .bounds
            .iter()
            .flat_map(|b| [b.top, b.bottom, b.left, b.right])
            .map(f32::to_bits)
            .collect();
        let theirs: Vec<u32> = (0..8).map(|k| self.u32(boxes + 4 * k)).collect();
        self.check("geometry", "boxes", ours, theirs);
        let heads = sym("mpIsland_80458E88");
        let isl = &g.islands;
        let ours_heads = [
            isl.floors,
            isl.ceilings,
            isl.floors_end,
            isl.ceilings_end,
            isl.dynamic_floors,
            isl.dynamic_ceilings,
            isl.dead_floors,
            isl.dead_ceilings,
            isl.spare,
        ];
        for (k, &head) in ours_heads.iter().enumerate() {
            let (mut a, mut o) = (self.u32(heads + 4 * k as u32), head);
            let mut n = 0;
            loop {
                let path = format!("island list {k} #{n}");
                match (a, o) {
                    (0, None) => break,
                    (addr, Some(id)) if addr != 0 => {
                        if !Self::pair(
                            &mut self.maps.islands,
                            &mut self.seen,
                            &self.stale,
                            &mut self.diffs,
                            "island",
                            &path,
                            Some(id),
                            addr,
                        ) && self.maps.islands.get(&addr) != Some(&id)
                        {
                            break;
                        }
                        let i = isl.get(id);
                        let ours = (
                            (i.left_vtx, i.right_vtx),
                            [
                                i.left.x, i.left.y, i.left.z, i.right.x, i.right.y, i.right.z,
                            ]
                            .map(f32::to_bits),
                            (i.flags, i.first_line, i.last_line, i.joint),
                        );
                        let theirs = (
                            (self.u16(addr + 4), self.u16(addr + 6)),
                            std::array::from_fn(|q| self.u32(addr + 8 + 4 * q as u32)),
                            (
                                self.u32(addr + 0x20) as i32,
                                self.u16(addr + 0x24) as i16,
                                self.u16(addr + 0x26) as i16,
                                self.u16(addr + 0x28) as i16,
                            ),
                        );
                        self.check(&path, "fields", ours, theirs);
                        a = self.u32(addr);
                        o = i.next;
                        n += 1;
                    }
                    (a, o) => {
                        self.diff(&path, "island", o, format!("{a:#x}"));
                        break;
                    }
                }
            }
        }
    }
}

/// The wind sources' pool (`lb_804D63A8`, 8 entries of 0x38 bytes) and its free and blowing
/// lists, read through `word`. A pool not yet allocated reads as freshly made.
fn winds(word: impl Fn(u32) -> u32) -> melee_sim::lb::wind::Winds {
    use melee_sim::lb::wind::{Wind, Winds};
    let base = word(sym("lb_804D63A8"));
    if base == 0 {
        return Winds::default();
    }
    let index = |p: u32| {
        (p != 0).then(|| {
            let off = p.wrapping_sub(base);
            assert!(
                off < 8 * 0x38 && off.is_multiple_of(0x38),
                "a wind source at {p:#x}"
            );
            (off / 0x38) as u8
        })
    };
    let f = |a: u32| f32::from_bits(word(a));
    let mut w = Winds::default();
    for i in 0..8 {
        let e = base + 0x38 * i as u32;
        let head = word(e);
        w.entries[i] = Wind {
            kind: (head >> 24) as u8,
            priority: (head >> 16) as u8,
            pad_a: (head >> 8) as i8,
            pad_b: head as i8,
            pos: melee_sim::vec::Vec3::new(f(e + 4), f(e + 8), f(e + 0xC)),
            left: f(e + 0x10),
            top: f(e + 0x14),
            right: f(e + 0x18),
            bottom: f(e + 0x1C),
            scale: f(e + 0x20),
            decay: f(e + 0x24),
            frames: word(e + 0x28) as i32,
            angle_step: f(e + 0x2C),
            age: word(e + 0x30) as i32,
        };
        w.next[i] = index(word(e + 0x34));
    }
    w.free = index(word(sym("lb_804D63AC")));
    w.active = index(word(sym("lb_804D63B0")));
    w
}

/// The wind sources' pool as words, floats as their bits, with its lists.
fn wind_bits(w: &melee_sim::lb::wind::Winds) -> Vec<u32> {
    let mut out = Vec::new();
    for (e, next) in w.entries.iter().zip(&w.next) {
        out.extend([
            u32::from_be_bytes([e.kind, e.priority, e.pad_a as u8, e.pad_b as u8]),
            e.pos.x.to_bits(),
            e.pos.y.to_bits(),
            e.pos.z.to_bits(),
            e.left.to_bits(),
            e.top.to_bits(),
            e.right.to_bits(),
            e.bottom.to_bits(),
            e.scale.to_bits(),
            e.decay.to_bits(),
            e.frames as u32,
            e.angle_step.to_bits(),
            e.age as u32,
            next.map_or(u32::MAX, u32::from),
        ]);
    }
    out.extend([w.free, w.active].map(|i| i.map_or(u32::MAX, u32::from)));
    out
}

fn vec3_at(mem: &dyn Fn(u32) -> u32, a: u32) -> Vec3 {
    Vec3::new(
        f32::from_bits(mem(a)),
        f32::from_bits(mem(a + 4)),
        f32::from_bits(mem(a + 8)),
    )
}

/// The spawn configurations' addresses the stage objects' variables hold: Brinstar's stage's
/// (map 6, `xFC`) and island's (map 7, `xEC`).
fn config_addrs(grkind: GrKind, u32_at: &dyn Fn(u32) -> u32) -> Vec<u32> {
    let maps: &[(u32, u32)] = match grkind {
        GrKind::Zebes => &[(6, 0x38), (7, 0x28)],
        // The Great Fox's two (`grCorneria_GroundVars::xC8`, `xCC`).
        GrKind::Corneria => &[(3, 4), (3, 8)],
        _ => return Vec::new(),
    };
    let mut out = Vec::new();
    for &(map, off) in maps {
        let g = u32_at(MAP_GOBJS + 4 * map);
        if g != 0 {
            let a = u32_at(u32_at(g + 0x2C) + 0xC4 + off);
            if a != 0 {
                out.push(a);
            }
        }
    }
    out
}

impl Importer<'_> {
    /// Corneria's statics.
    fn import_corneria(&mut self) {
        let cap = self.cap;
        let mut c = melee_sim::game::gr::corneria::Globals::default();
        for i in 0..3u32 {
            let g = cap.u32(GRCORNERIA_ARWINGS + 4 * i);
            c.arwings[i as usize] = self.import_handle_gobj(g);
            c.types[i as usize] = cap.u32(GRCORNERIA_TYPES + 4 * i) as i32;
            c.groups[i as usize] = cap.u32(GRCORNERIA_GROUPS + 4 * i) as i32;
        }
        c.slot = cap.u32(GRCORNERIA_SLOT);
        c.wait = cap.u32(GRCORNERIA_SLOT + 4) as i32;
        c.frozen = cap.u32(GRCORNERIA_SLOT + 8) != 0;
        c.demo = cap.u32(GRCORNERIA_SLOT + 0xC) as i32;
        for i in 0..5u32 {
            let at = GRCORNERIA_POINTS + 0xC * i;
            c.points[i as usize] =
                Vec3::new(self.f32_at(at), self.f32_at(at + 4), self.f32_at(at + 8));
        }
        c.talk = cap.u32(GRCORNERIA_TALK) as i32;
        *self.game.gr.raw_parts_mut().corneria = c;
    }

    /// Venom's statics.
    fn import_venom(&mut self) {
        let cap = self.cap;
        let mut v = melee_sim::game::gr::venom::Globals::default();
        for i in 0..3u32 {
            let g = cap.u32(GRVENOM_ARWINGS + 4 * i);
            v.arwings[i as usize] = self.import_handle_gobj(g);
            v.types[i as usize] = cap.u32(GRVENOM_TYPES + 4 * i) as i32;
            v.groups[i as usize] = cap.u32(GRVENOM_GROUPS + 4 * i) as i32;
        }
        v.slot = cap.u32(GRVENOM_SLOT);
        v.wait = cap.u32(GRVENOM_SLOT + 4) as i32;
        v.demo = cap.u32(GRVENOM_SLOT + 0xC) as i32;
        *self.game.gr.raw_parts_mut().venom = v;
    }

    /// Brinstar's statics and spawn configurations.
    fn import_zebes(&mut self) {
        let w = |s: &Self, a: u32| s.cap.u32(a);
        let z = {
            let mem = |a: u32| w(self, a);
            let mut z = melee_sim::game::gr::brinstar::Globals {
                bounds: [
                    vec3_at(&mem, GRZEBES_BOUNDS),
                    vec3_at(&mem, GRZEBES_BOUNDS + 0xC),
                ],
                anchors: [
                    vec3_at(&mem, GRZEBES_BOUNDS + 0x18),
                    vec3_at(&mem, GRZEBES_BOUNDS + 0x24),
                ],
                pop_wait: mem(GRZEBES_POP_WAIT) as i32,
                splashes: (mem(GRZEBES_SPLASHES) >> 16) as i16,
                ..Default::default()
            };
            for i in 0..20u32 {
                let b = GRZEBES_BUBBLES + 0x24 * i;
                let e = &mut z.bubbles[i as usize];
                e.state = (mem(b) >> 24) as u8;
                e.timer = mem(b) as i16;
                e.x = f32::from_bits(mem(b + 8));
                e.y = f32::from_bits(mem(b + 0xC));
                e.vel_x = f32::from_bits(mem(b + 0x10));
                e.vel_y = f32::from_bits(mem(b + 0x14));
                e.size = f32::from_bits(mem(b + 0x18));
                e.target_size = f32::from_bits(mem(b + 0x1C));
            }
            z
        };
        *self.game.gr.raw_parts_mut().zebes = z;
        for i in 0..20u32 {
            let b = GRZEBES_BUBBLES + 0x24 * i;
            // A gone bubble's pop pointer can only be one a bubble that moved up left.
            let j = self.cap.u32(b + 4);
            let left = self.game.gr.raw_parts().zebes.bubbles[i as usize].state == 0 && j != 0;
            let pop = if left {
                None
            } else {
                self.import_handle_jobj(j)
            };
            let e = &mut self.game.gr.raw_parts_mut().zebes.bubbles[i as usize];
            e.pop = pop;
            e.pop_left = left;
            let g = self.cap.u32(b + 0x20);
            if i == 19 && self.cap.u32(sym("stage_info") + 0x88) as i32 == gr::GrKind::MuteCity {
                // Mute City's race order reaches this word (`Globals::order_before`).
                continue;
            }
            self.game.gr.raw_parts_mut().zebes.bubbles[i as usize].gobj =
                self.import_handle_gobj(g);
        }
        let grkind = GrKind::from_raw(self.cap.u32(sym("stage_info") + 0x88) as i32);
        let addrs = config_addrs(grkind, &|a| self.cap.u32(a));
        self.game.gr.raw_parts_mut().spawn_configs.clear();
        for a in addrs {
            let mem = |x: u32| self.cap.u32(x);
            let spawns_addr = mem(a + 4);
            let count = mem(a + 8) as i32;
            let spawns = (0..count as u32)
                .map(|i| {
                    let at = spawns_addr + 0x18 * i;
                    [vec3_at(&mem, at), vec3_at(&mem, at + 0xC)]
                })
                .collect();
            let generator = mem(a + 0x14);
            assert_eq!(generator, 0, "a spawn configuration holding a generator");
            self.game.gr.raw_parts_mut().spawn_configs.push(
                melee_sim::game::gr::zako::SpawnConfig {
                    addr: a,
                    spawns_addr,
                    descs: mem(a),
                    count,
                    callback: melee_sim::game::handles::CodeRef(mem(a + 0xC)),
                    chance: f32::from_bits(mem(a + 0x10)),
                    generator: None,
                    spare: mem(a + 0x18) as i32,
                    spawns,
                },
            );
        }
    }
}

impl Comparer<'_> {
    /// Venom's statics against memory; the Arwings' hold, which nothing writes, stays 0.
    fn compare_venom(&mut self) {
        let game = self.game;
        let v = game.gr.raw_parts().venom;
        let gobj_pair = |s: &Self, a: u32| {
            let p = s.u32(a);
            (p != 0).then(|| s.maps.gobjs.get(&p).copied())
        };
        self.check(
            "grVe_803E5348.arwing",
            "venom arwings",
            v.arwings.map(|g| g.map(Some)),
            std::array::from_fn(|i| gobj_pair(self, GRVENOM_ARWINGS + 4 * i as u32)),
        );
        self.check(
            "grVe_803E5380",
            "venom types and groups",
            (v.types, v.groups),
            (
                std::array::from_fn(|i| self.u32(GRVENOM_TYPES + 4 * i as u32) as i32),
                std::array::from_fn(|i| self.u32(GRVENOM_GROUPS + 4 * i as u32) as i32),
            ),
        );
        self.check(
            "grVe_804D6A34",
            "venom statics",
            (v.slot, v.wait, 0u32, v.demo),
            (
                self.u32(GRVENOM_SLOT),
                self.u32(GRVENOM_SLOT + 4) as i32,
                self.u32(GRVENOM_SLOT + 8),
                self.u32(GRVENOM_SLOT + 0xC) as i32,
            ),
        );
    }

    /// Corneria's statics against memory.
    fn compare_corneria(&mut self) {
        let game = self.game;
        let c = game.gr.raw_parts().corneria;
        let gobj_pair = |s: &Self, a: u32| {
            let p = s.u32(a);
            (p != 0).then(|| s.maps.gobjs.get(&p).copied())
        };
        self.check(
            "arwing_gobjs",
            "corneria arwings",
            c.arwings.map(|g| g.map(Some)),
            std::array::from_fn(|i| gobj_pair(self, GRCORNERIA_ARWINGS + 4 * i as u32)),
        );
        self.check(
            "arwing_types",
            "corneria types and groups",
            (c.types, c.groups),
            (
                std::array::from_fn(|i| self.u32(GRCORNERIA_TYPES + 4 * i as u32) as i32),
                std::array::from_fn(|i| self.u32(GRCORNERIA_GROUPS + 4 * i as u32) as i32),
            ),
        );
        self.check(
            "grCn_804D69A4",
            "corneria statics",
            (c.slot, c.wait, u32::from(c.frozen), c.demo, c.talk),
            (
                self.u32(GRCORNERIA_SLOT),
                self.u32(GRCORNERIA_SLOT + 4) as i32,
                self.u32(GRCORNERIA_SLOT + 8),
                self.u32(GRCORNERIA_SLOT + 0xC) as i32,
                self.u32(GRCORNERIA_TALK) as i32,
            ),
        );
        for (i, p) in c.points.iter().enumerate() {
            let at = GRCORNERIA_POINTS + 0xC * i as u32;
            self.check(
                &format!("grCn_803E1FAC[{i}]"),
                "corneria point",
                [p.x, p.y, p.z].map(f32::to_bits),
                [self.u32(at), self.u32(at + 4), self.u32(at + 8)],
            );
        }
    }

    /// Brinstar's statics and spawn configurations against memory.
    fn compare_zebes(&mut self) {
        let game = self.game;
        let z = game.gr.raw_parts().zebes;
        let mem = |a: u32| self.u32(a);
        let bits = |v: Vec3| [v.x, v.y, v.z].map(f32::to_bits);
        let theirs: [[u32; 3]; 4] =
            std::array::from_fn(|k| bits(vec3_at(&mem, GRZEBES_BOUNDS + 0xC * k as u32)));
        let ours = [z.bounds[0], z.bounds[1], z.anchors[0], z.anchors[1]].map(bits);
        self.check("grZe_8049F140", "bounds and anchors", ours, theirs);
        self.check(
            "grZe_804D6994",
            "pop wait and splashes",
            (z.pop_wait, z.splashes),
            (
                self.u32(GRZEBES_POP_WAIT) as i32,
                (self.u32(GRZEBES_SPLASHES) >> 16) as i16,
            ),
        );
        for (i, e) in z.bubbles.iter().enumerate() {
            let b = GRZEBES_BUBBLES + 0x24 * i as u32;
            let ours = (
                e.state,
                e.timer,
                [e.x, e.y, e.vel_x, e.vel_y, e.size, e.target_size].map(f32::to_bits),
            );
            let theirs = (
                (self.u32(b) >> 24) as u8,
                self.u32(b) as i16,
                std::array::from_fn(|k| self.u32(b + 8 + 4 * k as u32)),
            );
            self.check(&format!("grZe_8049F170[{i}]"), "bubble", ours, theirs);
            let jo = self.u32(b + 4);
            let jp = (jo != 0).then(|| self.maps.jobjs.get(&jo).copied());
            if !e.pop_left {
                self.check(&format!("grZe_8049F170[{i}]"), "pop", e.pop.map(Some), jp);
            } else if e.pop.is_some() {
                // The pointer a bubble that moved up left, dangling once its pop goes:
                // compared as a dangling pointer, by the joint's address.
                use melee_sim::game::mirror::Cx;
                self.compare_handle(
                    &format!("grZe_8049F170[{i}] pop (left)"),
                    "JObjId",
                    e.pop.map(|j| j.raw()),
                    jo,
                );
            }
            if i == 19 && *game.stage_info.raw_parts().grkind == gr::GrKind::MuteCity {
                // Mute City's race order reaches this word, compared with its statics.
                continue;
            }
            let go = self.u32(b + 0x20);
            let gp = (go != 0).then(|| self.maps.gobjs.get(&go).copied());
            self.check(
                &format!("grZe_8049F170[{i}]"),
                "object",
                e.gobj.map(Some),
                gp,
            );
        }
        let addrs = config_addrs(*game.stage_info.raw_parts().grkind, &|a| self.u32(a));
        for a in addrs {
            let Some(c) = game
                .gr
                .raw_parts()
                .spawn_configs
                .iter()
                .find(|c| c.addr == a || (c.addr == 0 && c.descs == self.u32(a)))
            else {
                self.diff("spawn configuration", "address", "none", format!("{a:#x}"));
                continue;
            };
            let spawns_addr = self.u32(a + 4);
            let ours = (c.descs, c.count, c.callback.0, c.chance.to_bits(), c.spare);
            let theirs = (
                self.u32(a),
                self.u32(a + 8) as i32,
                self.u32(a + 0xC),
                self.u32(a + 0x10),
                self.u32(a + 0x18) as i32,
            );
            self.check(
                &format!("spawn configuration {a:#x}"),
                "fields",
                ours,
                theirs,
            );
            for (i, sp) in c.spawns.iter().enumerate() {
                let at = spawns_addr + 0x18 * i as u32;
                let theirs = [
                    bits(vec3_at(&|x| self.u32(x), at)),
                    bits(vec3_at(&|x| self.u32(x), at + 0xC)),
                ];
                self.check(
                    &format!("spawn configuration {a:#x}"),
                    &format!("spawn {i}"),
                    [bits(sp[0]), bits(sp[1])],
                    theirs,
                );
            }
        }
    }
}

impl Importer<'_> {
    /// Mute City's race: the cars, the order with the word before it, and the track's state.
    fn import_mutecity(&mut self) {
        let mem = |a: u32| self.cap.u32(a);
        let m = self.game.gr.raw_parts_mut().mutecity;
        m.track_live = mem(GRMUTECITY_TRACK_LIVE) as i32;
        m.order_before = mem(GRMUTECITY_ORDER - 4) as i32;
        for i in 0..gr::mute_city::CARS as u32 {
            m.order[i as usize] = mem(GRMUTECITY_ORDER + 4 * i) as i32;
        }
        for i in 0..gr::mute_city::CARS as u32 {
            let b = GRMUTECITY_CARS + 0x2C * i;
            let f = |o: u32| f32::from_bits(self.cap.u32(b + o));
            let c = gr::mute_city::Car {
                distance: f(0),
                spline_pos: f(4),
                speed: f(8),
                lane: f(0xC),
                damage: f(0x10),
                pos: Vec3::new(f(0x14), f(0x18), f(0x1C)),
                race_flags: (self.cap.u32(b + 0x20) >> 16) as u16,
                flags: (self.cap.u32(b + 0x20) >> 8) as u8,
                item: None,
                generator: self.cap.u32(b + 0x28) != 0,
            };
            let item = self.cap.u32(b + 0x24);
            let item = self.import_handle_gobj(item);
            self.game.gr.raw_parts_mut().mutecity.cars[i as usize] =
                gr::mute_city::Car { item, ..c };
        }
    }
}

impl Comparer<'_> {
    /// Mute City's race against memory.
    fn compare_mutecity(&mut self) {
        let game = self.game;
        let m = game.gr.raw_parts().mutecity;
        self.check(
            "grMc_804D69D4",
            "track live",
            m.track_live,
            self.u32(GRMUTECITY_TRACK_LIVE) as i32,
        );
        let theirs: [i32; 30] =
            std::array::from_fn(|i| self.u32(GRMUTECITY_ORDER + 4 * i as u32) as i32);
        self.check("grMc_8049F440", "order", m.order, theirs);
        if *game.stage_info.raw_parts().grkind == gr::GrKind::MuteCity {
            self.check(
                "grMc_8049F440[-1]",
                "the word before the order",
                m.order_before,
                self.u32(GRMUTECITY_ORDER - 4) as i32,
            );
        }
        let param = self.u32(STAGE_PARAM_PTR);
        for (i, c) in m.cars.iter().enumerate() {
            let b = GRMUTECITY_CARS + 0x2C * i as u32;
            let ours = (
                [
                    c.distance,
                    c.spline_pos,
                    c.speed,
                    c.lane,
                    c.damage,
                    c.pos.x,
                    c.pos.y,
                    c.pos.z,
                ]
                .map(f32::to_bits),
                c.race_flags,
                c.flags & 0xC0,
                if c.generator { param } else { 0 },
            );
            let theirs = (
                std::array::from_fn(|k| self.u32(b + 4 * k as u32)),
                (self.u32(b + 0x20) >> 16) as u16,
                (self.u32(b + 0x20) >> 8) as u8 & 0xC0,
                self.u32(b + 0x28),
            );
            self.check(&format!("grMc_8049F4B8[{i}]"), "car", ours, theirs);
            let io = self.u32(b + 0x24);
            let ip = (io != 0).then(|| self.maps.gobjs.get(&io).copied());
            self.check(&format!("grMc_8049F4B8[{i}]"), "item", c.item.map(Some), ip);
        }
    }
}

/// The collision data `mpLibLoad` loads: the stage's `coll_data`, or for a stage without one
/// (the dummy stage) the executable's default floor, `mpLib_803BF760`.
fn coll_data(coll: u32) -> u32 {
    if coll == 0 { 0x803B_F760 } else { coll }
}

/// A stage part's block as `compare`'s `item_render_target_view` makes an item's: where it held
/// the GPU's pixels when made, each bit ours still holds as the fill's takes ours. None for a
/// stage part made over none.
fn ground_render_target_view(
    game: &melee_sim::game::state::Game,
    g: GroundId,
    at: u32,
    mem: &[u8],
) -> Option<Vec<u8>> {
    let runs = game.gr.raw_parts().render_leftovers.get(&g.0)?;
    let size = melee_sim::game::gr::setup::GROUND_SIZE;
    let img = &game.objs.heap.image;
    let fill = img.render_fill;
    let mut l = melee_sim::hsd::export::Lay::new(at, size);
    melee_sim::game::export::lay_ground(game, img, &mut l, g);
    let lo = (at - MEM1) as usize;
    let mut block = mem[lo..lo + size as usize].to_vec();
    for &(a, b) in runs {
        for off in a..b {
            if let Some((ours, known)) = l.bits_at(at + off) {
                let same = !(ours ^ fill) & known;
                let t = &mut block[off as usize];
                *t = (*t & !same) | (ours & same);
            }
        }
    }
    Some(block)
}
