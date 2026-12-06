//! Creating fighters (`fighter.c`): the fighters' first setup for a match, a fighter's
//! creation from its character's data, and its spawn, which a rebirth repeats.

use crate::game::camera::CmSubjectState;
use gekko_fp as fp;
use melee_data::archive::DataRef;

use super::super::code;
use super::super::handles::{AttrsId, CodeRef, FighterId};
use super::super::state::{Game, OBJ_JOBJ, Running, UserData};
use super::super::structs::Fighter;
use super::data::{FIGHTER_ATTRS_SIZE, figatree_frames, kind_tables};
use crate::fpu::{mem, reg};
use crate::game::ft::FighterKind;
use crate::game::gr::GrKind;
use crate::hsd::gobj::GObjId;
use crate::hsd::jobj;
use crate::hsd::pobj::{self, PObjClass};
use crate::hsd::shadow;

/// The fighter GObjs' classifier and process link (`HSD_GOBJ_CLASS_FIGHTER`).
const GOBJ_CLASS_FIGHTER: u16 = 4;
const P_LINK_FIGHTER: u8 = 8;
/// The user data kind of fighters.
const USER_DATA_FIGHTER: u8 = 4;
/// `ftDrawCommon_80080E18`, the fighters' render callback, on GX link 5.
pub(super) const RENDER: u32 = 0x8008_0E18;
/// The fighter processes and their priorities, as `Fighter_Create` sets them up.
const PROCS: [(u32, u8); 15] = [
    (0x8006_A1BC, 0),  // Fighter_procHitlag
    (0x8006_A360, 1),  // Fighter_procAnim
    (0x8006_ABA0, 2),  // Fighter_procCpu
    (0x8006_AD10, 3),  // Fighter_procInput
    (0x8006_B82C, 4),  // Fighter_procUpdate
    (0x8006_C27C, 6),  // Fighter_procMap
    (0x8006_C5F4, 7),  // Fighter_procIK
    (0x8006_C624, 8),  // Fighter_procAccessory
    (0x8006_C80C, 9),  // Fighter_procCollPos
    (0x8006_CA5C, 12), // Fighter_procGrabColl
    (0x8006_CB94, 13), // Fighter_procAttackColl
    (0x8006_D1EC, 14), // Fighter_procCollResolve
    (0x8006_D9AC, 16), // Fighter_procDynamics
    (0x8006_D9EC, 18), // Fighter_procCamera
    (0x8006_DA4C, 22), // Fighter_procPlayer
];

/// What `Fighter_Create` is asked to make (`plAllocInfo`): the fighter kind, its player slot,
/// its slot word, and whether it is the slot's second fighter and a transformation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, melee_derive::StateEq)]
pub struct AllocInfo {
    pub kind: i32,
    pub slot: u8,
    /// +0x5: which of `ft_8045993C`'s words the fighter shares (its `x61C`), -1 for none.
    #[doc(alias("x5"))]
    pub slot_word: i8,
    pub sub: bool,
    pub transformation: bool,
}

/// Functions of other subsystems fighter creation calls, by address.
pub mod addr {
    /// `efAsync_LoadSync`: the character's effects.
    pub const EFASYNC_LOAD_SYNC: u32 = 0x8006_737C;
    /// `Fighter_Create` itself, for checks that stand it in.
    pub const FIGHTER_CREATE: u32 = 0x8006_8E98;
    /// `Fighter_FirstInitialize_80067A84`, likewise.
    pub const FIRST_INITIALIZE: u32 = 0x8006_7A84;
}

impl Running<'_> {
    /// The fighters' setup at a match's start, `Fighter_FirstInitialize_80067A84` (and
    /// `Fighter_800679B0`): the fighter pools empty, the kinds' data forgotten, `PlCo.dat`'s
    /// common data, the fighters' light and metal and clear models, the spawn counter, and
    /// each kind's own setup. The pools need no setting up here.
    #[doc(alias = "Fighter_FirstInitialize_80067A84")]
    pub fn fighter_first_init(&mut self) {
        if code::stubbed(addr::FIRST_INITIALIZE, &[]).is_some() {
            return;
        }
        self.fighter_init_pools();
        crate::hsd::heap::init_pool(crate::hsd::heap::Kind::FighterX59C, 0x8000, 0x20);
        self.game.fighter_anim_bufs.retire();
    }

    /// The fighters' setup for the results screen's posing fighters, `ftDemo_ObjAllocInit`:
    /// [`Running::fighter_first_init`]'s, their animation buffers 0xB000 bytes.
    #[doc(alias = "ftDemo_ObjAllocInit")]
    pub fn fighter_demo_init(&mut self) {
        self.fighter_init_pools();
        crate::hsd::heap::init_pool(crate::hsd::heap::Kind::FighterX59C, 0xB000, 0x20);
        self.game.fighter_anim_bufs.retire();
    }

    /// `Fighter_800679B0`.
    #[doc(alias = "Fighter_800679B0")]
    #[doc(alias = "ftPr_Init_8013C2F8")]
    fn fighter_init_pools(&mut self) {
        {
            use crate::hsd::heap::Kind;
            crate::hsd::heap::init_pools(&[
                Kind::Fighter,
                Kind::FighterAttrs,
                Kind::FighterParts,
                Kind::FighterDObjList,
                Kind::FighterX2040,
            ]);
        }
        // The pools made anew: the fighters of the matches before went with their heaps.
        let g = &mut *self.game;
        g.fighters.retire();
        g.fighter_attrs.retire();
        g.fighter_parts.retire();
        g.fighter_dobj_lists.retire();
        self.game.reset_fighter_data();
        // `Fighter_LoadCommonData`'s `lbArchive_LoadSymbols`: from the disc.
        self.disc_load("PlCo.dat", super::data::MAIN_MEMORY);
        self.game.load_fighter_common(self.data);
        self.game.reset_fighter_ref_counts();
        self.create_fighter_light();
        self.load_metal_models();
        self.game.ft.spawn_counter = 1;
        // Each kind's first setup (`ftData_Table_Unk1`): Kirby's copied costumes
        // (`ftKb_Init_800EE528`) and Jigglypuff's hats (`ftPr_Init_8013C2F8`).
        for c in super::registry::ported() {
            if let Some(f) = c.first_init {
                f(self);
            }
        }
    }

    /// Creates a fighter, `Fighter_Create`: its GObj and blocks, its data and costume, its
    /// model, parts, animations and collision, its processes, its spawn, and its first state.
    #[doc(alias = "Fighter_Create")]
    pub fn fighter_create(&mut self, info: AllocInfo) -> GObjId {
        let gobj = self
            .game
            .world
            .create(GOBJ_CLASS_FIGHTER, P_LINK_FIGHTER, 0);
        self.game.world.setup_gx_link(gobj, CodeRef(RENDER), 5, 0);
        let f = self.alloc_fighter_block(true);
        self.game
            .world
            .init_user_data(gobj, USER_DATA_FIGHTER, UserData::Fighter(f));
        if let Some(file) = self.game.load_fighter_data(self.data, info.kind) {
            self.check_preloaded(file);
            self.disc_load(file, super::data::MAIN_MEMORY);
        }
        self.fighter_create_rest(gobj, f, info)
    }

    /// A fighter's block and its attributes' (`HSD_ObjAlloc` on `fighter_alloc_data` and
    /// `fighter_dat_attrs_alloc_data`): after the menus the block holds what they left.
    /// `fighter_create` is `Fighter_Create`'s allocation, where Slippi's Init Player Data
    /// hooks in; the demo fighters' (`ftDemo`'s, `800BE828`) isn't, so it keeps the heap's
    /// bytes under the Slippi ruleset too.
    pub(super) fn alloc_fighter_block(&mut self, fighter_create: bool) -> FighterId {
        // `HSD_ObjAlloc` hands the block back uncleared: one a fighter freed this scene holds
        // what it left (the slot's), a fresh heap's is zero (see `docs/engine.md`).
        let f = FighterId(self.game.fighters.alloc_stale(Fighter::default()));
        let fresh = crate::game::leftovers::pool_grew();
        let zeroed = fighter_create && self.game.rules.inits_player_data();
        if zeroed {
            // Slippi's Init Player Data (`80068EEC`) zeroes the whole block.
            let fp = &mut self.game.fighters[f.0];
            *fp = Fighter::default();
            fp.dynamic_bone_sets.1 = crate::game::held::Left::zero();
            fp.tobj_list.left = crate::game::held::Left::zero();
        }
        // The allocator model's address (`hsd::heap`), else one the frontend seeded, else 0.
        let seeded = self.game.ft.address_seed.pop_front();
        let address = match self.game.fighters.addr(f.0) {
            0 => seeded.unwrap_or(0),
            a => a,
        };
        // After the menus the block holds what they left, where Slippi's Init Player Data
        // (`80068EEC`) doesn't zero it (docs/engine.md, a session's heap leftovers).
        if !zeroed && let Some(left) = crate::game::leftovers::import(self.data, address, fresh) {
            self.game.fighters[f.0] = left;
            // Where the block held the GPU's pixels, which the comparer leaves out while they
            // hold the image's fill (docs/engine.md, "Uninitialized values").
            let rt = crate::game::leftovers::render_target_runs(
                address,
                <Fighter as crate::game::mirror::Mirror>::SIZE,
            );
            if rt.is_empty() {
                self.game.ft.render_leftovers.remove(&f.0);
            } else {
                self.game.ft.render_leftovers.insert(f.0, rt);
            }
        } else if fresh || !crate::hsd::heap::image_on() {
            self.game.ft.render_leftovers.remove(&f.0);
        }
        // A slot handed out again keeps its last fighter's record of the GPU's pixels, as
        // its block keeps them where this one doesn't write.
        self.game.ft.addresses.insert(f.0, address);
        // A new fighter's last hit's record's unnamed part is what its block held (or a reused
        // slot's last fighter's, which the block keeps) until a hit copies a record in
        // (`ft::Globals::hit_record_pad`): not the claim's unknown bytes (allstar-clear, tick
        // 19414).
        if fresh {
            self.game.ft.hit_record_pad.remove(&f.0);
        }
        if !zeroed && address != 0 && crate::hsd::heap::image_on() {
            crate::hsd::heap::with(|h| h.image.unclaim(address + 0x18E9, address + 0x18EC));
        }
        let attrs = AttrsId(self.game.fighter_attrs.alloc_reuse(
            |buf| {
                buf.resize(FIGHTER_ATTRS_SIZE, 0);
                buf.fill(0);
            },
            || vec![0; FIGHTER_ATTRS_SIZE],
        ));
        self.game.fighters[f.0].dat_attrs_backup = Some(attrs);
        f
    }

    /// `Fighter_Create` from its data's load on.
    fn fighter_create_rest(&mut self, gobj: GObjId, f: FighterId, info: AllocInfo) -> GObjId {
        self.init_load(gobj, info);
        let kind = self.game.fighters[f.0].kind;
        let effects = kind_tables(kind).effect_file;
        code::call(
            self,
            addr::EFASYNC_LOAD_SYNC,
            &[code::Val::Int(i32::from(effects))],
        );
        let costume = i32::from(self.game.fighters[f.0].costume_id);
        if let Some(file) = self.game.load_costume(self.data, kind, costume) {
            self.check_preloaded(&file);
            self.disc_load(&file, super::data::MAIN_MEMORY);
        }
        self.load_costume_joint(gobj);
        self.init_anim_buffers(f);
        self.init_parts(f);
        self.setup_parts(gobj);
        self.costume_anims(gobj);
        self.load_second_model(gobj);
        self.set_depth_scale(f);
        self.init_parts_vis(gobj);
        self.game.reset_part_anims(f);
        self.init_bone_dynamics(f);
        self.load_blend_skeleton(gobj);
        self.measure_bones(f);
        self.create_own_light(f);
        self.on_load(gobj, super::create_model::Creator::FighterCreate);
        // `Fighter_Create_Inline2`.
        let fp = &self.game.fighters[f.0];
        if !fp.no_normal_motion {
            let tree = self.second_figatree(f, 0x23);
            self.game.fighters[f.0].landing_fall_special_frames = figatree_frames(self.data, tree);
            if !self.game.fighters[f.0].is_sandbag {
                for (anim, slot) in [(7, 0), (8, 1), (9, 2), (0x25, 3)] {
                    let tree = self.second_figatree(f, anim);
                    let frames = figatree_frames(self.data, tree);
                    let fp = &mut self.game.fighters[f.0];
                    match slot {
                        0 => fp.walk_slow_frames = frames,
                        1 => fp.walk_middle_frames = frames,
                        2 => fp.walk_fast_frames = frames,
                        _ => fp.guard_on_frames = frames,
                    }
                }
            }
        }
        self.init_hurt_capsules(f);
        let cam_box = self.game.camera.alloc_box(CmSubjectState::Active);
        self.game.fighters[f.0].camera_box = Some(cam_box);
        let root = self.root_jobj(gobj);
        self.create_shadow(f, root);
        for (proc, priority) in PROCS {
            self.game.world.setup_proc(gobj, CodeRef(proc), priority);
        }
        self.fighter_spawn(gobj);
        match kind {
            // ftMh_MS_341_8014FE10, ftCh_Init_80155FCC: the hands' entrances.
            FighterKind::MasterHand => self.hand_start(gobj, &super::masterhand::HAND),
            FighterKind::CrazyHand => self.hand_start(gobj, &super::crazyhand::HAND),
            _ if info.transformation => self.sleep(gobj),
            _ if self.game.player_flags_bit3(i32::from(info.slot)) => self.enter_entry(gobj),
            _ => {
                if self.game.fighters[f.0].no_normal_motion {
                    panic!("the original's assertion failed: ellegal flag fp->no_normal_motion");
                }
                self.fall_or_wait(gobj);
            }
        }
        self.game.ft_disable_input(gobj);
        gobj
    }

    /// The fighter's identity and settings from its player slot, `Fighter_UnkInitLoad_80068914`.
    #[doc(alias = "Fighter_UnkInitLoad_80068914")]
    pub(super) fn init_load(&mut self, gobj: GObjId, info: AllocInfo) {
        let f = self.game.fighter_id(gobj);
        let slot = i32::from(info.slot);
        let g = &*self.game;
        let scale = g.player_model_scale(slot);
        let port = g.player_port(slot) as u8;
        let sub_color = g.player_sub_color(slot);
        let always_metal = g.player_is_metal(slot);
        let flags_bit6 = g.player_flags_bit6(slot);
        let flags_bit7 = g.player_flags_bit7(slot);
        let more_bit1 = g.player_more_flags_bit1(slot);
        let more_bit2 = g.player_more_flags_bit2(slot);
        let more_bit6 = g.player_more_flags_bit6(slot);
        let ae_bit0 = g.player_flags_ae_bit0(slot);
        let fp = &mut self.game.fighters[f.0];
        fp.kind = FighterKind::from_raw(info.kind);
        fp.player_idx = info.slot;
        fp.is_sub_fighter = info.sub;
        fp.scale.x = scale;
        fp.slot_word = info.slot_word;
        fp.pad_port = port;
        fp.sub_color = sub_color;
        fp.is_always_metal = always_metal;
        fp.takes_damage_cloaked = flags_bit6;
        fp.no_color_anims = flags_bit7;
        fp.rules_voice_muted = more_bit1;
        fp.is_stamina = more_bit2;
        fp.sfx_size = more_bit6;
        fp.attrs_scaled = ae_bit0;
        assert!(
            sub_color <= 4,
            "the original's assertion failed: fighter sub color num over!"
        );
        if sub_color != 0 {
            let at = self.common().at(0x6DC + 4 * u32::from(sub_color - 1));
            let c = [
                self.data.u8(at),
                self.data.u8(at.at(1)),
                self.data.u8(at.at(2)),
                self.data.u8(at.at(3)),
            ];
            let mul = |v: u8| (i32::from(v) * i32::from(c[3]) / 255) as u8;
            let rgba = &mut self.game.fighters[f.0].overlay_colors[0];
            rgba.r = mul(c[0]);
            rgba.g = mul(c[1]);
            rgba.b = mul(c[2]);
            rgba.a = c[3];
        }
        let mut costume = self.game.player_costume(slot) as i32;
        if costume >= i32::from(kind_tables(FighterKind::from_raw(info.kind)).costume_count) {
            costume = 0;
        }
        let team = self.game.player_team(slot) as u8;
        let ft_data = self.game.ft.data.data_list[info.kind as usize];
        let fp = &mut self.game.fighters[f.0];
        fp.costume_id = costume as u8;
        fp.team = team;
        fp.gobj = Some(gobj);
        fp.ft_data = ft_data;
        self.copy_attributes(f);
        let ft_data = ft_data.expect("a fighter kind without data");
        let anims = self.data.ptr(ft_data.at(0xC));
        let anim_flags = self.data.ptr(ft_data.at(0x10));
        let fp = &mut self.game.fighters[f.0];
        fp.cargo_attrs = Default::default();
        fp.multi_jump_attrs = Default::default();
        fp.own_msid_start = 0x155;
        fp.common_motion_states = super::super::handles::RawPtr(MOTION_STATE_LIST);
        fp.own_motion_states = super::super::handles::RawPtr(
            kind_tables(FighterKind::from_raw(info.kind)).state_table,
        );
        fp.anim_table = anims;
        fp.anim_flags = anim_flags;
        fp.input.lstick[2].y = 0.0;
        fp.input.lstick[2].x = 0.0;
        fp.input.cstick[2].y = 0.0;
        fp.input.cstick[2].x = 0.0;
        fp.input.triggers[2] = 0.0;
        fp.input.held_buttons[2] = 0;
        reset_inputs(fp);
        fp.anim_bits = [0; 4];
        fp.debug_draw_flags[0] = 1;
        fp.invisible = false;
        fp.dead_flag = false;
        fp.entering = false;
        fp.dead = false;
        fp.cloaked = false;
        fp.name_tag_timer = 0;
        fp.visible = false;
        fp.off_screen = false;
        fp.motion_change_cb = None;
        fp.has_prev_input = false;
        fp.input_disabled = false;
        fp.is_sleeping = false;
        fp.footstep_part = 0;
        fp.hip_offset = false;
        fp.no_normal_motion = false;
        fp.spawn_in_air = false;
        fp.no_kb = false;
        fp.ungrabbable = false;
        fp.blast_zone_off = false;
        fp.blast_immune = false;
        fp.used_tether = false;
        fp.light_changed = false;
        fp.has_cargo = false;
        fp.can_multijump = false;
        fp.pickup_limited = false;
        fp.is_popo = false;
        fp.frozen_with_holder = false;
        fp.is_flat = false;
        fp.platform_offset = 0.0;
        fp.can_walljump = false;
        fp.effect_queue = Default::default();
        fp.nana_follows = false;
        fp.is_sandbag = false;
        fp.lies_on_z = false;
        fp.heavy_down_bound = false;
        fp.jumped_from_ground = false;
        fp.low_models_own_material = false;
        fp.smash_attrs.rebirth_point = -1;
        fp.mushroom_scale_joint = None;
        fp.no_magnifier = false;
    }

    /// The fighter's attributes, item pickup offsets and `x2C4` from its character's data,
    /// `ftCo_800D0FA0`.
    #[doc(alias = "ftCo_800D0FA0")]
    pub(super) fn copy_attributes(&mut self, f: FighterId) {
        let d = self.game.fighters[f.0]
            .ft_data
            .expect("a fighter without data");
        let attrs = self.data.ptr(d).expect("ftData::x0");
        let pickup = self.data.ptr(d.at(0x40)).expect("ftData::x40");
        let push_size_desc = self.data.ptr(d.at(0x50)).expect("ftData::x50");
        let fp = &mut self.game.fighters[f.0];
        fp.co_attrs = super::data::copy_from_data(self.data, attrs);
        fp.item_pickup = super::data::copy_from_data(self.data, pickup);
        fp.push_size = super::data::copy_from_data(self.data, push_size_desc);
    }

    /// Loads the fighter's costume model as its GObj's joint tree,
    /// `Fighter_UnkUpdateCostumeJoint_800686E4`: shapes of the fighters' class, the root of
    /// the fighters' joint class (`ftParts_80073758`, whose methods melee-sim's joints don't
    /// need, but whose count the allocator model keeps).
    #[doc(alias = "Fighter_UnkUpdateCostumeJoint_800686E4")]
    #[doc(alias = "ftParts_80073758")]
    #[doc(alias = "ftPartsPObjSetDefaultClass")]
    #[doc(alias = "ftPartsPObjClearDefaultClass")]
    pub(super) fn load_costume_joint(&mut self, gobj: GObjId) {
        let f = self.game.fighter_id(gobj);
        let fp = &self.game.fighters[f.0];
        let joint =
            self.game.ft.data.costumes[fp.kind.raw() as usize][usize::from(fp.costume_id)].joint;
        self.game.fighters[f.0].costume_joint = joint;
        pobj::set_default_class(&mut self.game.objs.pobjs, PObjClass::Fighter);
        let j = jobj::load_joint(&mut self.game.objs, self.data, joint);
        pobj::set_default_class(&mut self.game.objs.pobjs, PObjClass::Hsd);
        let j = j.expect("a costume without a model");
        // `hsdChangeClass(jobj, &ftJObj)`.
        let jobjs = &mut self.game.objs.jobjs;
        crate::hsd::heap::change_class(jobjs[j].class, crate::hsd::heap::Class::FtJObj);
        jobjs[j].class = crate::hsd::heap::Class::FtJObj;
        self.game
            .world
            .set_obj(gobj, OBJ_JOBJ, super::super::state::Obj::JObj(j));
    }

    /// The fighter's depth scale: Flat Zone's for its flat fighters, else 1,
    /// `Fighter_80068E64`.
    #[doc(alias = "Fighter_80068E64")]
    pub(super) fn set_depth_scale(&mut self, f: FighterId) {
        // `Gr_Kind_Flatzone`.
        let z = if self.game.stage_info.ground_kind_id() == GrKind::Flatzone {
            self.common().f32(0x7E4)
        } else {
            1.0
        };
        self.game.fighters[f.0].scale.z = z;
    }

    /// The fighter's height ratio and its bone 2 to bone 1 offset,
    /// `Fighter_UnkUpdateVecFromBones_8006876C`.
    #[doc(alias = "Fighter_UnkUpdateVecFromBones_8006876C")]
    pub(super) fn measure_bones(&mut self, f: FighterId) {
        let b2 = self
            .bone(f, self.bone_index(&self.game.fighters[f.0], 2))
            .joint;
        let b1 = self
            .bone(f, self.bone_index(&self.game.fighters[f.0], 1))
            .joint;
        let j2 = b2.expect("a fighter without part 2");
        let t = self.game.objs.jobjs[j2].translate;
        self.game.fighters[f.0].hip_follow_rate = mem(fp::fdivs(reg(t.y), reg(8.55)));
        let v = crate::lb::joint::world_position(&mut self.game.objs, self.data, b2, None);
        let v2 = crate::lb::joint::world_position(&mut self.game.objs, self.data, b1, None);
        let fp = &mut self.game.fighters[f.0];
        fp.throw_offset.x = mem(fp::fsubs(reg(v2.x), reg(v.x)));
        fp.throw_offset.y = mem(fp::fsubs(reg(v2.y), reg(v.y)));
        fp.throw_offset.z = mem(fp::fsubs(reg(v2.z), reg(v.z)));
    }

    /// The fighter's shadow, cast from its model, `lbShadow_8000ED54`.
    #[doc(alias = "lbShadow_8000ED54")]
    pub(super) fn create_shadow(&mut self, f: FighterId, root: crate::hsd::jobj::JObjId) {
        let objs = &mut self.game.objs;
        let s = shadow::alloc(objs);
        let camera = objs.shadows[s.0].camera;
        crate::hsd::cobj::set_projection_type(&mut objs.cobjs, camera, 3);
        crate::hsd::cobj::set_near(&mut objs.cobjs, camera, mem(reg(0.001)));
        crate::hsd::cobj::set_far(&mut objs.cobjs, camera, 5000.0);
        crate::hsd::cobj::set_flags(&mut objs.cobjs, camera, 1);
        shadow::set_size(objs, s, 0x100, 0x100);
        let sh = &mut objs.shadows[s.0];
        sh.intensity = 0xC0;
        sh.scale_s = 0.45;
        sh.scale_t = -0.45;
        shadow::add_object(objs, Some(s), Some(root));
        shadow::set_active(objs, s, true);
        let ls = &mut self.game.fighters[f.0].shadow;
        ls.off_no_light = false;
        ls.off_unset = false;
        ls.off_nothing_drawn = false;
        ls.off_by_stage = false;
        ls.off_by_debug = false;
        ls.shadow = Some(s);
    }
}

/// `ftData_MotionStateList`, the common action states.
const MOTION_STATE_LIST: u32 = 0x803C_2800;

/// Clears the controls and their timers, `Fighter_UnkInitLoad_80068914_Inner1`.
fn reset_inputs(fp: &mut Fighter) {
    let i = &mut fp.input;
    i.triggers[0] = 0.0;
    i.triggers[1] = 0.0;
    i.cstick[0].x = 0.0;
    i.cstick[0].y = 0.0;
    i.cstick[1].x = 0.0;
    i.cstick[1].y = 0.0;
    i.lstick[0].x = 0.0;
    i.lstick[0].y = 0.0;
    i.lstick[1].x = 0.0;
    i.lstick[1].y = 0.0;
    i.held_buttons[1] = 0;
    i.released_buttons = 0;
    i.pressed_buttons = 0;
    i.held_buttons[0] = 0;
    for t in [
        &mut fp.activity_timer,
        &mut fp.active_duration,
        &mut fp.active_sticky,
        &mut fp.active_timer,
    ] {
        t.lstick.x = 254;
        t.lstick.y = 254;
        t.trigger = 254;
    }
    fp.frames_since_smash_x = 255;
    fp.frames_since_smash_up = 255;
    fp.frames_since_tap_up = 255;
    fp.frames_since_shoulder = 255;
    fp.frames_since_tech_shoulder = 255;
    fp.frames_since_pad_up = 255;
    fp.frames_since_pad_down = 255;
    fp.frames_since_z = 255;
    fp.frames_since_tech_window = 255;
    fp.frames_since_special_s = 255;
    fp.frames_since_special_hi = 255;
    fp.frames_since_special_lw = 255;
    fp.frames_since_special_s_dir = 255;
    fp.frames_since_special_n = 255;
    fp.frames_since_jump = 255;
    fp.frames_since_special_hi_air = 255;
}

impl Game {
    /// Clears the fighter's controls and stops it reading its controller,
    /// `ftLib_DisableInput` (with `Fighter_ResetInputData_80068854`).
    #[doc(alias = "ftLib_DisableInput")]
    #[doc(alias = "Fighter_ResetInputData_80068854")]
    pub fn ft_disable_input(&mut self, gobj: GObjId) {
        self.ft_reset_input(gobj);
        self.fighter_mut(gobj).input_disabled = true;
    }

    /// Clears the fighter's controls and their timers (`Fighter_ResetInputData_80068854`).
    pub fn ft_reset_input(&mut self, gobj: GObjId) {
        reset_inputs(self.fighter_mut(gobj));
    }

    /// The next spawn number, `Fighter_NewSpawn_80068E40`: the counter skips 0 when it wraps.
    #[doc(alias = "Fighter_NewSpawn_80068E40")]
    pub fn new_spawn_number(&mut self) -> u32 {
        let n = self.ft.spawn_counter;
        self.ft.spawn_counter = n.wrapping_add(1);
        if self.ft.spawn_counter == 0 {
            self.ft.spawn_counter = 1;
        }
        n
    }

    /// Finds `PlCo.dat`'s common data, `Fighter_LoadCommonData`.
    #[doc(alias = "Fighter_LoadCommonData")]
    pub fn load_fighter_common(&mut self, data: &melee_data::archive::Archives) {
        let archive = self.ft.data.files.archive("PlCo.dat");
        let offset = data
            .get(archive)
            .public("ftLoadCommonData")
            .expect("the original's assertion failed: Cannot find symbol ftLoadCommonData.");
        self.ft.load_common = Some(DataRef { archive, offset });
    }
}

impl Running<'_> {
    /// Puts the fighter to sleep, out of the match until it's woken (a transformation's
    /// other half, Zelda while Sheik plays), `ftCo_800BFD04`: the sleeping state, invisible,
    /// out of the camera's framing.
    #[doc(alias = "ftCo_800BFD04")]
    pub fn sleep(&mut self, gobj: GObjId) {
        self.change_motion_state(gobj, super::co::ids::ms::SLEEP, 0, 0.0, 1.0, 0.0, None);
        let fp = self.game.fighter_mut(gobj);
        fp.invisible = true;
        fp.dead_flag = true;
        fp.entering = true;
        fp.out_of_play = true;
        let b = fp.camera_box.expect("a fighter without a camera box");
        fp.is_sleeping = true;
        fp.dead = true;
        self.game.camera.subject_mut(b).state = CmSubjectState::Inactive;
    }
}
