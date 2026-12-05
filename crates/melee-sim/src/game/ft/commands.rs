//! The fighter's own action-script commands (`ftAction_803C06E8`, opcodes 10 on): hitboxes,
//! flags the action's callbacks read, color and texture animations, rumble and sounds; the
//! effect commands are `effect.rs`'s. Commands that reach items, and a few others, aren't
//! ported.

use crate::game::ft::types::SmashState;
use crate::lb::hitcapsule::HitCapsuleState;
use crate::lb::hitcapsule::HurtCapsuleState;
use crate::mp::coll::GroundOrAir;
use gekko_fp as fp;

use super::super::code::unported_call;
use super::super::handles::FighterId;
use super::super::leftovers::{RenderOf, carry_victims};
use super::super::state::Running;
use super::colanim::Overlay;
use super::common::FIGHTER_P_LINK;
use super::sound::Track;
use crate::fpu::{mem, reg};
use crate::game::ft::FighterKind;
use crate::game::it::ItKind;
use crate::hsd::gobj::GObjId;
use crate::hsd::{aobj, tobj};
use crate::lb::command::Script;
use crate::lb::hitcapsule;

/// The commands by name (`ftAction_803C06E8`), from opcode 10.
const COMMANDS: [&str; 49] = [
    "ftAction_80071028",
    "ftAction_8007121C",
    "ftAction_8007162C",
    "ftAction_8007169C",
    "ftAction_80071708",
    "ftAction_80071784",
    "ftAction_800717D8",
    "ftAction_80071B50",
    "ftAction_80071CCC",
    "ftAction_80071820",
    "ftAction_800718A4",
    "ftAction_80071908",
    "ftAction_8007192C",
    "ftAction_80071950",
    "ftAction_80071974",
    "ftAction_80071998",
    "ftAction_80071A14",
    "ftAction_80071A58",
    "ftAction_80071A9C",
    "ftAction_80071AE8",
    "ftAction_80071B28",
    "ftAction_80071D40",
    "ftAction_80071D94",
    "ftAction_80071DCC",
    "ftAction_80071E04",
    "ftAction_80071F34",
    "ftAction_80071F78",
    "ftAction_80071FA0",
    "ftAction_80071FC8",
    "ftAction_80072320",
    "ftAction_800726F4",
    "ftAction_800727C8",
    "ftAction_80072894",
    "ftAction_800728F8",
    "ftAction_8007297C",
    "ftAction_800729D4",
    "ftAction_80072A5C",
    "ftAction_80072ABC",
    "ftAction_80072B14",
    "ftAction_80072B3C",
    "ftAction_80072B94",
    "ftAction_80072BF4",
    "ftAction_80072C6C",
    "ftAction_80072CB0",
    "ftAction_80072CD8",
    "ftAction_80072E4C",
    "ftAction_80073008",
    "ftAction_800730B8",
    "ftAction_80073118",
];

/// `n` bits of a command word from bit `at` (0 the most significant).
fn bits(w: u32, at: u32, n: u32) -> u32 {
    (w >> (32 - at - n)) & (u32::MAX >> (32 - n))
}

/// [`bits`], sign-extended.
fn sbits(w: u32, at: u32, n: u32) -> i32 {
    ((w << at) as i32) >> (32 - n)
}

/// An unsigned command field as a float: `(f32)` of the integer.
fn ufloat(v: u32) -> f64 {
    fp::frsp(f64::from(v))
}

/// A signed command field as a float.
fn sfloat(v: i32) -> f64 {
    fp::frsp(f64::from(v))
}

/// `0.003906f`, the scale fixed-point command fields take.
const FIXED: f32 = 0.003906;

impl Running<'_> {
    /// The script a command runs in: the action's (`x3E4_fighterCmdScript`) or a color
    /// overlay's.
    pub(super) fn cmd_script(&mut self, f: FighterId, which: Option<Overlay>) -> &mut Script {
        let fp = &mut self.game.fighters[f.0];
        match which {
            None => &mut fp.cmd_script.script,
            Some(Overlay::Main) => &mut fp.main_overlay.script,
            Some(Overlay::Secondary) => &mut fp.secondary_overlay.script,
            Some(Overlay::Spycloak) => &mut fp.spycloak_overlay.script,
        }
    }

    fn cmd_word(&self, f: FighterId, n: u32) -> u32 {
        self.cmd_word_in(f, None, n)
    }

    pub(super) fn cmd_word_in(&self, f: FighterId, which: Option<Overlay>, n: u32) -> u32 {
        let fp = &self.game.fighters[f.0];
        let s = match which {
            None => &fp.cmd_script.script,
            Some(Overlay::Main) => &fp.main_overlay.script,
            Some(Overlay::Secondary) => &fp.secondary_overlay.script,
            Some(Overlay::Spycloak) => &fp.spycloak_overlay.script,
        };
        s.word_at(self.data, n)
    }

    /// Steps the script past `n` words (`NEXT_CMD`, `SKIP_CMD`).
    fn cmd_skip(&mut self, f: FighterId, n: u32) {
        self.cmd_script(f, None).skip(n);
    }

    /// The hitbox a command names; the original indexes past the four with no check.
    fn cmd_hitbox(&mut self, f: FighterId, i: u32) -> &mut super::super::structs::HitCapsule {
        assert!(i < 4, "hitbox {i} of a command");
        &mut self.game.fighters[f.0].hitboxes[i as usize]
    }

    /// Runs fighter command `index` (opcode `index + 10`, `ftAction_803C06E8`).
    #[doc(alias = "ftAction_80072B94")]
    pub(super) fn fighter_command(&mut self, gobj: GObjId, index: u32) {
        let f = self.game.fighter_id(gobj);
        let w = self.cmd_word(f, 0);
        match index {
            2 => self.cmd_hitbox_damage(gobj, f, w),
            3 => self.cmd_hitbox_scale(gobj, f, w),
            4 => self.cmd_hitbox_flags(gobj, f, w),
            5 => self.cmd_clear_hitbox(gobj, f, w),
            6 => self.cmd_clear_hitboxes(gobj, f, w),
            8 => self.cmd_smash_sound(gobj, f, w),
            9 => self.cmd_set_var(gobj, f, w),
            10 => self.cmd_throw_flag_3_4(gobj, f, w),
            11 => self.cmd_throw_flag_1(gobj, f, w),
            12 => self.cmd_throw_flag_2(gobj, f, w),
            13 => self.cmd_allow_interrupt(gobj, f, w),
            14 => self.cmd_throw_flag_0(gobj, f, w),
            15 => self.cmd_airborne(gobj, f, w),
            16 => self.cmd_hit_status(gobj, f, w),
            17 => self.cmd_hurtbox_state(gobj, f, w),
            18 => self.cmd_bone_hurtbox_state(gobj, f, w),
            19 => self.cmd_jab_combo(gobj, f, w),
            20 => self.cmd_jab_rapid(gobj, f, w),
            21 => self.cmd_model_variant(gobj, f, w),
            22 => self.cmd_restore_models(gobj, f, w),
            23 => self.cmd_hide_models(gobj, f, w),
            25 => self.cmd_item_visible(gobj, f, w),
            26 => self.cmd_article_visible(gobj, f, w),
            27 => self.cmd_fighter_visible(gobj, f, w),
            30 => self.cmd_texture_anim(gobj, f, w),
            31 => self.cmd_part_anim(gobj, w, true),
            32 => self.cmd_parasol(gobj, w),
            33 => self.cmd_rumble(gobj, f, w),
            34 => self.cmd_stop_rumble(gobj, f, w),
            35 => self.cmd_sword(gobj, f, w),
            36 => self.cmd_color_anim(gobj, f, w),
            37 => self.cmd_end_color_anim(gobj, f, w),
            38 => self.cmd_dead_flag(gobj, f, w),
            39 => self.cmd_sword_trail(gobj, f, w),
            42 => self.cmd_leg_reach(gobj, f, w),
            43 => self.cmd_hat_hidden(gobj, f, w),
            46 => self.cmd_smash_charge(gobj, f, w),
            47 => self.cmd_vibrate(gobj, f, w),
            41 => self.cmd_self_damage(gobj, f, w),
            40 => {
                // `ftAction_80072B94`: a part's dynamics toggled.
                let frame = self.game.fighters[f.0].cur_anim_frame;
                self.toggle_part_dynamics(gobj, sbits(w, 6, 26), frame);
            }
            // Commands of more than one word step over them themselves.
            0 => return self.cmd_effect(gobj, f, None),
            1 => return self.cmd_create_hitbox(gobj, f),
            7 => return self.sound_command(f, None),
            28 => return self.cmd_random_sfx(gobj, f),
            29 => return self.cmd_positional_sound(gobj, f),
            24 => return self.cmd_throw_hitbox(gobj, f),
            44 => return self.cmd_floor_sound(gobj, f),
            45 => return self.cmd_footstep(gobj, f),
            48 => return self.cmd_wind(gobj, f),
            _ => match COMMANDS.get(index as usize) {
                Some(name) => unported_call(name),
                None => panic!("fighter command {} doesn't exist", index + 10),
            },
        }
        self.cmd_skip(f, 1);
    }

    /// The held parasol's step, `ftAction_80072894`: the step (13 bits from bit 6) and its
    /// animation's length (the next 13 bits).
    #[doc(alias = "ftAction_80072894")]
    fn cmd_parasol(&mut self, gobj: GObjId, w: u32) {
        let step = bits(w, 6, 13) as i32;
        let div = mem(fp::frsp(f64::from(bits(w, 19, 13))));
        self.parasol_step(gobj, step, div);
    }

    /// The hitbox command, `ftAction_8007121C`: hitbox `id` of a group, on a bone, with its
    /// damage, size, offset, angle, knockback, element, shield damage, sounds and whom it
    /// hits; an unused group's box starts fresh. A box that skips thrown fighters isn't made
    /// while the fighter throws none (`ftAction_800715EC` steps over it). Five words.
    #[doc(alias = "ftAction_8007121C")]
    fn cmd_create_hitbox(&mut self, gobj: GObjId, f: FighterId) {
        let w: [u32; 6] = std::array::from_fn(|i| self.cmd_word(f, i as u32));
        let thrown = self.game.fighters[f.0].thrown_hitbox.owner.is_set();
        if bits(w[3], 28, 1) != 0 && !thrown {
            self.cmd_skip(f, 5);
            self.smash_since_hitbox(f);
            return;
        }
        self.fighter_hitbox_from(gobj, f, w);
        let id = bits(w[0], 6, 3) as usize;
        self.cmd_skip(f, 5);
        let late = self
            .game
            .world
            .current_proc()
            .is_some_and(|p| self.game.world.procs[p.0].s_link > 9);
        if late {
            self.hitbox_follow(gobj, id);
        }
        self.smash_since_hitbox(f);
    }

    /// A fighter hitbox from a hitbox command's words (`ftAction_8007121C`'s body, and the
    /// grapple beam's swing, `it_802B7160`): its group's victims, bone, damage, size, offset,
    /// angle, knockback, element, shield damage, sounds and whom it hits, the grabbed-victim-only
    /// bit from the sixth word.
    #[doc(alias = "ftColl_800768A0")]
    pub(crate) fn fighter_hitbox_from(&mut self, gobj: GObjId, f: FighterId, w: [u32; 6]) {
        let id = bits(w[0], 6, 3) as usize;
        let group = bits(w[0], 9, 3);
        let fp = &mut self.game.fighters[f.0];
        let h = &fp.hitboxes[id];
        if h.state == HitCapsuleState::Disabled || h.group != group {
            fp.hitboxes[id].group = group;
            fp.hitboxes[id].state = HitCapsuleState::Enabled;
            fp.hitboxes_set = true;
            // `ftColl_800768A0`: a box of a group already out shares its victims.
            let src = (0..4).find(|&i| {
                i != id
                    && fp.hitboxes[i].state != HitCapsuleState::Disabled
                    && fp.hitboxes[i].group == group
            });
            match src {
                Some(i) => {
                    let s = fp.hitboxes[i].clone();
                    hitcapsule::copy_victims(&s, &mut fp.hitboxes[id]);
                    // What the source's block held there comes along (the GPU's pixels).
                    let hit = |k: usize| 0x914 + 0x138 * k as u32;
                    let me = RenderOf::Fighter(f);
                    carry_victims(self.game, me, hit(i), me, hit(id));
                }
                None => hitcapsule::clear_victims(&mut fp.hitboxes[id]),
            }
        }
        let bone = bits(w[0], 13, 8) as i32;
        let bone = if bits(w[0], 21, 1) != 0 {
            self.bone_index(&self.game.fighters[f.0], bone)
        } else {
            bone
        };
        let j = self.bone_joint(gobj, bone);
        // A part whose joint was freed: Samus's beam tip entry (part 139, which her grabs'
        // and the swing's boxes name) keeps a beam's tip after the beam goes, and the
        // original's block may hold another object by now (docs/engine.md).
        if j.is_some_and(|j| self.game.objs.jobjs.pool.is_free(j.raw())) {
            self.game.objs.stale_reads += 1;
        }
        self.game.fighters[f.0].hitboxes[id].jobj.set(j);
        self.hitbox_damage(f, id, false, bits(w[0], 22, 10));
        let fixed = |v: f64| mem(fp::fmuls(reg(FIXED), v));
        let h = &mut self.game.fighters[f.0].hitboxes[id];
        h.scale = fixed(ufloat(bits(w[1], 0, 16)));
        h.b_offset.x = fixed(sfloat(sbits(w[1], 16, 16)));
        h.b_offset.y = fixed(sfloat(sbits(w[2], 0, 16)));
        h.b_offset.z = fixed(sfloat(sbits(w[2], 16, 16)));
        self.hitbox_angle(gobj, f, id, false, bits(w[3], 0, 9) as i32);
        let h = &mut self.game.fighters[f.0].hitboxes[id];
        h.kb_growth = bits(w[3], 9, 9);
        h.set_kb = bits(w[3], 18, 9);
        h.item_hit_interaction = bits(w[3], 27, 1) != 0;
        h.unscaled_offset = bits(w[3], 29, 1) != 0;
        h.clanks = bits(w[3], 30, 1) != 0;
        h.rebounds = bits(w[3], 31, 1) != 0;
        h.base_kb = bits(w[4], 0, 9);
        h.element = bits(w[4], 9, 5);
        h.shield_damage = sbits(w[4], 14, 8);
        h.sfx_severity = bits(w[4], 22, 3) as i32;
        h.sfx_kind = bits(w[4], 25, 5) as i32;
        h.hits_air = bits(w[4], 31, 1) != 0;
        h.hits_ground = bits(w[4], 30, 1) != 0;
        h.hits_fighters = true;
        h.hits_items = true;
        h.item_hit_alt = false;
        h.shield_hit_alt = false;
        h.fighter_hit_alt = false;
        h.absorbable = false;
        h.meets_reflector = false;
        h.reflectable = false;
        // `x134.hit_grabbed_victim_only`, from the word after the command's five.
        if bits(w[5], 12, 1) != 0 {
            h.owner.set_grabbed_victim_only(true);
        } else {
            h.owner.set_grabbed_victim_only(false);
        }
        h.meets_bubble = true;
        h.misses_same_facing = false;
        h.phantom = false;
    }

    /// A hitbox's damage, `ftColl_8007ABD0`: scaled by the fighter's height and a released
    /// smash's charge, its hit count from that, then weakened by how stale the move is.
    #[doc(alias = "ftColl_8007ABD0")]
    pub(crate) fn hitbox_damage(&mut self, f: FighterId, id: usize, throw: bool, damage: u32) {
        let fp = &self.game.fighters[f.0];
        let mut dmg = fp::frsp(f64::from(damage));
        if fp.scale.y != 1.0 {
            let p = super::common_ptr(self.game, self.data, super::SCALE_PARAMS)
                .expect("no fighter scale parameters");
            dmg =
                crate::game::it::owner::y_scaled(dmg, reg(fp.scale.y), reg(self.data.f32(p.at(4))));
        }
        let dmg = Self::smash_damage(&self.game.fighters[f.0], dmg);
        let fp = &self.game.fighters[f.0];
        let attack = fp.attack_id;
        let stale = crate::game::it::owner::stale_damage(self.game, self.data, f, attack, dmg);
        let fp = &mut self.game.fighters[f.0];
        let h = if throw {
            &mut fp.throw_hitboxes[id]
        } else {
            &mut fp.hitboxes[id]
        };
        h.whole_damage = fp::fctiwz(dmg) as u32;
        h.damage = mem(stale);
    }

    /// A throw's hitbox, `ftAction_80071E04`: one of the throw's two (`xDF4`), its damage
    /// (`ftColl_8007ABD0`), angle (`ftColl_8007AC9C`), knockback growth, fixed and base
    /// knockback, element and sound. Three words.
    #[doc(alias = "ftAction_80071E04")]
    fn cmd_throw_hitbox(&mut self, gobj: GObjId, f: FighterId) {
        let w: [u32; 3] = std::array::from_fn(|i| self.cmd_word(f, i as u32));
        let id = bits(w[0], 6, 3) as usize;
        assert!(id < 2, "throw hitbox {id} of a command");
        self.hitbox_damage(f, id, true, bits(w[0], 9, 23));
        self.hitbox_angle(gobj, f, id, true, bits(w[1], 0, 9) as i32);
        let h = &mut self.game.fighters[f.0].throw_hitboxes[id];
        h.kb_growth = bits(w[1], 9, 9);
        h.set_kb = bits(w[1], 18, 9);
        h.base_kb = bits(w[2], 0, 9);
        h.element = bits(w[2], 9, 4);
        h.sfx_severity = bits(w[2], 13, 3) as i32;
        h.sfx_kind = bits(w[2], 16, 4) as i32;
        self.cmd_skip(f, 3);
    }

    /// A released smash attack's damage, `ftCo_800DEEB8`: more the longer it charged.
    #[doc(alias = "ftCo_800DEEB8")]
    pub fn smash_damage(fp: &super::super::structs::Fighter, damage: f64) -> f64 {
        let a = &fp.smash_attrs;
        if a.state != SmashState::Release {
            return damage;
        }
        fp::fmuls(
            damage,
            fp::fmadds(
                fp::fsubs(reg(a.damage_mul), 1.0),
                fp::fdivs(reg(a.frames), reg(a.hold_frame)),
                1.0,
            ),
        )
    }

    /// A hitbox's angle, `ftColl_8007AC9C`: a meteor smash's angle (`ftColl_8007AC68`) counts once
    /// in the player's statistics (`pl_80037ECC`).
    #[doc(alias = "ftColl_8007AC9C")]
    #[doc(alias = "ftColl_8007AC68")]
    #[doc(alias = "pl_80037ECC")]
    fn hitbox_angle(&mut self, _gobj: GObjId, f: FighterId, id: usize, throw: bool, angle: i32) {
        let fp = &mut self.game.fighters[f.0];
        if throw {
            fp.throw_hitboxes[id].kb_angle = angle;
        } else {
            fp.hitboxes[id].kb_angle = angle;
        }
        let a = angle as u32;
        let c = self.common();
        let (lo, hi) = (c.u32(0x7E8), c.u32(0x7EC));
        if a != 361 && lo <= a && a <= hi {
            let fp = &mut self.game.fighters[f.0];
            if fp.attack_record.flags[0] & 0x80 == 0 {
                fp.attack_record.flags[0] |= 0x80;
                let slot = i32::from(fp.player_idx);
                let stats = self.game.player_action_stats(slot);
                stats.attacks.spikes_count = stats.attacks.spikes_count.wrapping_add(1);
            }
        }
    }

    /// `ftCommon_80080484`: a smash attack's charge counts from its first hitbox.
    #[doc(alias = "ftCommon_80080484")]
    fn smash_since_hitbox(&mut self, f: FighterId) {
        let a = &mut self.game.fighters[f.0].smash_attrs;
        if a.smash_since_hitbox == -1.0 {
            a.smash_since_hitbox = 0.0;
        }
    }

    /// A hitbox's damage, `ftAction_8007162C` (`ftColl_8007ABD0`).
    #[doc(alias = "ftAction_8007162C")]
    fn cmd_hitbox_damage(&mut self, _gobj: GObjId, f: FighterId, w: u32) {
        let id = bits(w, 6, 3);
        assert!(id < 4, "hitbox {id} of a command");
        self.hitbox_damage(f, id as usize, false, bits(w, 9, 23));
    }

    /// A hitbox's size.
    #[doc(alias = "ftAction_8007169C")]
    fn cmd_hitbox_scale(&mut self, _gobj: GObjId, f: FighterId, w: u32) {
        let v = mem(fp::fmuls(reg(FIXED), ufloat(bits(w, 9, 23))));
        self.cmd_hitbox(f, bits(w, 6, 3)).scale = v;
    }

    /// A hitbox's flags (`x42_b5`, `x42_b7`).
    #[doc(alias = "ftAction_80071708")]
    fn cmd_hitbox_flags(&mut self, _gobj: GObjId, f: FighterId, w: u32) {
        let (ty, v) = (bits(w, 30, 1), bits(w, 31, 1) != 0);
        let h = self.cmd_hitbox(f, bits(w, 6, 24));
        match ty {
            0 => h.hits_fighters = v,
            _ => h.hits_items = v,
        }
    }

    /// Clears one hitbox (`ftColl_8007AFC8`).
    #[doc(alias = "ftAction_80071784")]
    #[doc(alias = "ftColl_8007AFC8")]
    fn cmd_clear_hitbox(&mut self, _gobj: GObjId, f: FighterId, w: u32) {
        self.cmd_hitbox(f, bits(w, 6, 26)).state = HitCapsuleState::Disabled;
    }

    /// Clears every hitbox.
    #[doc(alias = "ftAction_800717D8")]
    fn cmd_clear_hitboxes(&mut self, _gobj: GObjId, f: FighterId, _w: u32) {
        self.clear_hitboxes(f);
    }

    /// One of the character's smash sounds, at random (`ft_800889F4`).
    #[doc(alias = "ftAction_80071CCC")]
    fn cmd_smash_sound(&mut self, _gobj: GObjId, f: FighterId, _w: u32) {
        let fp = &self.game.fighters[f.0];
        let sfx = self
            .data
            .ptr(fp.ft_data.expect("a fighter without data").at(0x4C))
            .expect("ftData's sounds");
        if let Some(smash) = self.data.ptr(sfx) {
            let n = self.data.u32(smash) as i32;
            let ids = self.data.ptr(smash.at(4)).expect("the smash sounds' ids");
            self.fighter_random_voice_in(f, ids, n);
        }
    }

    /// Sets one of `cmd_vars`.
    #[doc(alias = "ftAction_80071820")]
    fn cmd_set_var(&mut self, _gobj: GObjId, f: FighterId, w: u32) {
        self.game.fighters[f.0].cmd_vars[bits(w, 6, 2) as usize] = bits(w, 8, 24);
    }

    /// Throw flag 3 (noting the timer) or 4.
    #[doc(alias = "ftAction_800718A4")]
    fn cmd_throw_flag_3_4(&mut self, _gobj: GObjId, f: FighterId, w: u32) {
        let fp = &mut self.game.fighters[f.0];
        match bits(w, 6, 26) {
            0 => {
                fp.throw_flags[0] |= 0x10;
                fp.cmd_timer = fp.cmd_script.script.timer_f32();
            }
            1 => fp.throw_flags[0] |= 0x08,
            _ => {}
        }
    }

    /// Throw flag 1.
    #[doc(alias = "ftAction_80071908")]
    fn cmd_throw_flag_1(&mut self, _gobj: GObjId, f: FighterId, _w: u32) {
        self.game.fighters[f.0].throw_flags[0] |= 0x40;
    }

    /// Throw flag 2.
    /// `ftAction_8007192C`: dead, no fighter script on the disc holds its opcode
    /// (ledger/dead.txt).
    fn cmd_throw_flag_2(&mut self, _gobj: GObjId, f: FighterId, _w: u32) {
        self.game.fighters[f.0].throw_flags[0] |= 0x20;
    }

    /// The action may be interrupted.
    #[doc(alias = "ftAction_80071950")]
    fn cmd_allow_interrupt(&mut self, _gobj: GObjId, f: FighterId, _w: u32) {
        self.game.fighters[f.0].allow_interrupt = true;
    }

    /// Throw flag 0.
    #[doc(alias = "ftAction_80071974")]
    fn cmd_throw_flag_0(&mut self, _gobj: GObjId, f: FighterId, _w: u32) {
        self.game.fighters[f.0].throw_flags[0] |= 0x80;
    }

    /// Lands, or leaves the ground as falling or as jumped.
    #[doc(alias = "ftAction_80071998")]
    fn cmd_airborne(&mut self, gobj: GObjId, f: FighterId, w: u32) {
        match bits(w, 6, 26) {
            0 => self.land(gobj),
            1 => self.go_airborne(f),
            2 => self.go_airborne_jumped(f),
            _ => {}
        }
    }

    /// The fighter's hit status.
    #[doc(alias = "ftAction_80071A14")]
    fn cmd_hit_status(&mut self, gobj: GObjId, _f: FighterId, w: u32) {
        self.set_hit_status(gobj, bits(w, 6, 26) as i32);
    }

    /// Every hurtbox's state.
    #[doc(alias = "ftAction_80071A58")]
    fn cmd_hurtbox_state(&mut self, _gobj: GObjId, f: FighterId, w: u32) {
        self.set_hurtbox_state(f, HurtCapsuleState::from_raw(bits(w, 6, 26) as i32));
    }

    /// One bone's hurtbox state.
    #[doc(alias = "ftAction_80071A9C")]
    fn cmd_bone_hurtbox_state(&mut self, _gobj: GObjId, f: FighterId, w: u32) {
        self.set_bone_hurtbox_state(
            f,
            bits(w, 6, 8) as i32,
            HurtCapsuleState::from_raw(bits(w, 14, 18) as i32),
        );
    }

    /// The jab may continue into the next.
    #[doc(alias = "ftAction_80071AE8")]
    fn cmd_jab_combo(&mut self, _gobj: GObjId, f: FighterId, w: u32) {
        let fp = &mut self.game.fighters[f.0];
        if bits(w, 6, 26) == 0 || fp.bunny_hood.is_some() {
            fp.jab_continue = true;
        }
    }

    /// The jab may turn rapid.
    #[doc(alias = "ftAction_80071B28")]
    fn cmd_jab_rapid(&mut self, _gobj: GObjId, f: FighterId, w: u32) {
        self.game.fighters[f.0].jab_rapid = bits(w, 6, 26) & 1 != 0;
    }

    /// Shows one of a model's variants.
    #[doc(alias = "ftAction_80071D40")]
    fn cmd_model_variant(&mut self, _gobj: GObjId, f: FighterId, w: u32) {
        let (i, v) = (sbits(w, 6, 7), sbits(w, 13, 19));
        self.set_model_variant(f, i as usize, v);
    }

    /// A model's variant chosen, `ftParts_80074B0C`: a new one marks the models changed and
    /// hides the first visibility group's parts until they are shown again.
    #[doc(alias = "ftParts_80074B0C")]
    pub(crate) fn set_model_variant(&mut self, f: FighterId, i: usize, v: i32) {
        let fp = &mut self.game.fighters[f.0];
        if v != i32::from(fp.model_variants[i].idx) {
            fp.model_variants[i].idx = v as i8;
            fp.variants_hidden = true;
            let list = fp.dobj_list.data;
            self.hide_parts_vis(f, 0, list);
        }
    }

    /// Wind from a bone, `ftAction_80073118`: the bone, then the offset from it, the blast's
    /// strength and decay, its frames (120 when negative) and angle step, as 1/256ths
    /// (`ftCo_8009E714`). Four words.
    #[doc(alias = "ftAction_80073118")]
    fn cmd_wind(&mut self, gobj: GObjId, f: FighterId) {
        let w: [u32; 4] = core::array::from_fn(|i| self.cmd_word(f, i as u32));
        let unit = |v: i32| mem(fp::fmuls(reg(0.003_906_f32), fp::frsp(f64::from(v))));
        let bone = bits(w[0], 24, 8) as usize;
        let (x, y) = (unit(sbits(w[1], 0, 16)), unit(sbits(w[1], 16, 16)));
        let (scale, decay) = (unit(sbits(w[2], 0, 16)), unit(sbits(w[2], 16, 16)));
        let (frames, angle) = (sbits(w[3], 0, 16), unit(sbits(w[3], 16, 16)));
        self.cmd_skip(f, 4);
        self.bone_wind(gobj, bone, frames, x, y, scale, decay, angle);
    }

    /// Shows each model's previous variant.
    /// `ftAction_80071D94`: dead, no fighter script on the disc holds its opcode
    /// (ledger/dead.txt).
    fn cmd_restore_models(&mut self, _gobj: GObjId, f: FighterId, _w: u32) {
        self.restore_models(f);
    }

    /// Hides every model variant.
    /// `ftAction_80071DCC`: dead, no fighter script on the disc holds its opcode
    /// (ledger/dead.txt).
    fn cmd_hide_models(&mut self, _gobj: GObjId, f: FighterId, _w: u32) {
        self.hide_models(f);
    }

    /// Shows or hides the held item.
    #[doc(alias = "ftAction_80071F34")]
    fn cmd_item_visible(&mut self, gobj: GObjId, _f: FighterId, w: u32) {
        let v = bits(w, 6, 26) & 1 != 0;
        self.set_item_visible(gobj, v);
    }

    /// Shows or hides the held item, `ftCommon_8007F5CC`: a change runs the character's item
    /// hook ([`Self::item_invisible_hook`], or `ftData_OnItemVisible`).
    #[doc(alias = "ftCommon_8007F5CC")]
    pub fn set_item_visible(&mut self, gobj: GObjId, v: bool) {
        let fp = self.game.fighter(gobj);
        if fp.item_gobj.is_some() && fp.item_visible != v {
            if v {
                let cb = crate::game::ft::registry::character(fp.kind)
                    .callbacks
                    .on_item_visible;
                if cb != 0 {
                    super::super::code::run_fighter_cb(
                        self,
                        gobj,
                        crate::game::handles::CodeRef(cb),
                    );
                }
            } else {
                self.item_invisible_hook(gobj);
            }
        }
        self.game.fighter_mut(gobj).item_visible = v;
    }

    /// The character's hook for hiding a held item (`ftData_OnItemInvisible`), if it holds one,
    /// `ftCommon_8007F578`.
    #[doc(alias = "ftCommon_8007F578")]
    pub fn item_invisible_hook(&mut self, gobj: GObjId) {
        let fp = self.game.fighter(gobj);
        if fp.item_gobj.is_none() {
            return;
        }
        let cb = crate::game::ft::registry::character(fp.kind)
            .callbacks
            .on_item_invisible;
        if cb != 0 {
            super::super::code::run_fighter_cb(self, gobj, crate::game::handles::CodeRef(cb));
        }
    }

    /// The character's articles' visibility (`x221E_b4`).
    #[doc(alias = "ftAction_80071F78")]
    fn cmd_article_visible(&mut self, _gobj: GObjId, f: FighterId, w: u32) {
        self.game.fighters[f.0].articles_visible = bits(w, 6, 26) & 1 != 0;
    }

    /// The fighter's visibility (`x221E_b5`).
    #[doc(alias = "ftAction_80071FA0")]
    fn cmd_fighter_visible(&mut self, _gobj: GObjId, f: FighterId, w: u32) {
        self.game.fighters[f.0].visible = bits(w, 6, 26) & 1 != 0;
    }

    /// One or two costume textures' animation frame.
    #[doc(alias = "ftAction_800726F4")]
    fn cmd_texture_anim(&mut self, gobj: GObjId, _f: FighterId, w: u32) {
        let frame = mem(sfloat(sbits(w, 21, 11)));
        self.texture_anim(gobj, sbits(w, 7, 7), frame);
        if bits(w, 6, 1) != 0 {
            self.texture_anim(gobj, sbits(w, 14, 7), frame);
        }
    }

    /// Plays a part animation (`ftAction_800727C8`), over the command's frames unless a
    /// state started partway in catches up on it (`ftAction_8007283C`, at once).
    #[doc(alias = "ftAction_800727C8")]
    #[doc(alias = "ftAction_8007283C")]
    fn cmd_part_anim(&mut self, gobj: GObjId, w: u32, blend: bool) {
        let frames = if blend {
            mem(fp::frsp(f64::from(bits(w, 20, 12))))
        } else {
            0.0
        };
        self.apply_part_anim(gobj, sbits(w, 6, 7), sbits(w, 13, 7), frames);
    }

    /// Rumbles the fighter's controller, or every fighter's (`ftCommon_8007EC30`).
    #[doc(alias = "ftAction_800728F8")]
    #[doc(alias = "ftCommon_8007EC30")]
    fn cmd_rumble(&mut self, _gobj: GObjId, f: FighterId, w: u32) {
        let (kind, frames) = (bits(w, 7, 12), bits(w, 19, 13));
        if bits(w, 6, 1) != 0 {
            let mut cur = self.game.world.first_in(FIGHTER_P_LINK);
            while let Some(g) = cur {
                cur = self.game.world.gobjs[g.0].next;
                let other = self.game.fighter_id(g);
                self.start_rumble(other, kind, frames);
            }
        } else {
            self.start_rumble(f, kind, frames);
        }
    }

    /// Stops one kind of the controller's rumble.
    /// `ftAction_8007297C`: dead, no fighter script on the disc holds its opcode
    /// (ledger/dead.txt).
    fn cmd_stop_rumble(&mut self, _gobj: GObjId, f: FighterId, w: u32) {
        self.stop_rumble(f, bits(w, 6, 26) as i32);
    }

    /// The fighter hurts itself (Pichu's electric moves), `ftAction_80072BF4`
    /// (`Fighter_TakeDamage_8006CC7C`).
    #[doc(alias = "ftAction_80072BF4")]
    fn cmd_self_damage(&mut self, _gobj: GObjId, f: FighterId, w: u32) {
        self.take_damage(f, sfloat(sbits(w, 6, 26)));
    }

    /// A held Beam Sword's blade grown to a length over some frames, or eased back,
    /// `ftAction_800729D4`.
    #[doc(alias = "ftAction_800729D4")]
    fn cmd_sword(&mut self, _gobj: GObjId, f: FighterId, w: u32) {
        let (frames, length) = (bits(w, 8, 10) as i32, bits(w, 18, 14) as i32);
        match bits(w, 6, 2) {
            0 => self.sword_grow(f, frames, length),
            1 => self.sword_shrink(f, frames),
            _ => {}
        }
    }

    /// The held Beam Sword's blade grows to `length` / 256 over `frames`,
    /// `ftCommon_8007EEC8`.
    #[doc(alias = "ftCommon_8007EEC8")]
    pub fn sword_grow(&mut self, f: FighterId, frames: i32, length: i32) {
        if let Some(item) = self.held_sword(f) {
            let mul = fp::frsp(fp::fdiv(1.0, 256.0));
            let to = fp::fmuls(fp::frsp(f64::from(length)), mul);
            crate::game::it::kinds::sword::grow(self.game, item, frames, mem(to));
        }
    }

    /// The held Beam Sword's blade eases back over `frames`, `ftCommon_8007EF5C`.
    #[doc(alias = "ftCommon_8007EF5C")]
    pub fn sword_shrink(&mut self, f: FighterId, frames: i32) {
        if let Some(item) = self.held_sword(f) {
            crate::game::it::kinds::sword::shrink(self.game, item, frames);
        }
    }

    /// The fighter's held item, if it's a Beam Sword.
    fn held_sword(&self, f: FighterId) -> Option<GObjId> {
        let item = self.game.fighters[f.0].item_gobj?;
        let is_item = matches!(
            self.game.world.gobj(item).user_data,
            Some(crate::game::state::UserData::Item(_))
        );
        (is_item && crate::game::it::lib26b1::kind(self.game, item) == ItKind::BeamSword)
            .then_some(item)
    }

    /// Starts a color animation.
    #[doc(alias = "ftAction_80072A5C")]
    fn cmd_color_anim(&mut self, gobj: GObjId, _f: FighterId, w: u32) {
        self.start_color_anim(gobj, bits(w, 6, 8) as i32, bits(w, 14, 18) as i32);
    }

    /// Ends a color animation.
    /// `ftAction_80072ABC`: dead, no fighter script on the disc holds its opcode
    /// (ledger/dead.txt).
    fn cmd_end_color_anim(&mut self, gobj: GObjId, _f: FighterId, w: u32) {
        self.end_color_anim(gobj, bits(w, 6, 8) as i32);
    }

    /// Flag `x221E_b1`.
    /// `ftAction_80072B14`: dead, no fighter script on the disc holds its opcode
    /// (ledger/dead.txt).
    #[doc(alias("cmd_x221e_b1"))]
    fn cmd_dead_flag(&mut self, _gobj: GObjId, f: FighterId, w: u32) {
        self.game.fighters[f.0].dead_flag = bits(w, 6, 26) & 1 != 0;
    }

    /// The sword trail's setting (`x2100`, `x2101_bits_8`).
    #[doc(alias = "ftAction_80072B3C")]
    fn cmd_sword_trail(&mut self, _gobj: GObjId, f: FighterId, w: u32) {
        let fp = &mut self.game.fighters[f.0];
        fp.afterimage_mode = sbits(w, 7, 25) as i8;
        fp.item_afterimage = sbits(w, 6, 1) & 1 != 0;
    }

    /// Flags `x221C_u16_y`, the root's lean kept unless bit 2 (`ft_8008A1B8`).
    #[doc(alias = "ft_8008A1B8")]
    #[doc(alias = "ftAction_80072C6C")]
    #[doc(alias("cmd_x221c_flags"))]
    fn cmd_leg_reach(&mut self, _gobj: GObjId, f: FighterId, w: u32) {
        let flags = bits(w, 6, 26);
        self.game.fighters[f.0].leg_reach = (flags & 7) as u8;
        if flags & 4 == 0 {
            self.game.part_set_rot_x(f, 0, 0.0);
        }
    }

    /// Flag `x2225_b2`.
    #[doc(alias = "ftAction_80072CB0")]
    #[doc(alias("cmd_x2225_b2"))]
    fn cmd_hat_hidden(&mut self, _gobj: GObjId, f: FighterId, w: u32) {
        self.game.fighters[f.0].hat_hidden = bits(w, 6, 26) & 1 != 0;
    }

    /// A smash attack's charge window (`ftCo_800DEE84`): its frames, damage scale and color.
    #[doc(alias = "ftAction_80073008")]
    #[doc(alias = "ftCo_800DEE84")]
    fn cmd_smash_charge(&mut self, _gobj: GObjId, f: FighterId, w: u32) {
        let frames = mem(ufloat(bits(w, 6, 10)));
        let rate = mem(ufloat(bits(w, 16, 16)));
        let mul = mem(fp::fmuls(reg(FIXED), reg(rate)));
        self.cmd_skip(f, 1);
        let color = mem(ufloat(bits(self.cmd_word(f, 0), 0, 8)));
        let a = &mut self.game.fighters[f.0].smash_attrs;
        a.state = SmashState::PreCharge;
        a.frames = 0.0;
        a.hold_frame = frames;
        a.damage_mul = mul;
        a.color_anim = fp::fctiwz(reg(color));
    }

    /// The fighter's vibration (`ftCo_800C8B60`).
    #[doc(alias = "ftAction_800730B8")]
    #[doc(alias = "ftCo_800C8B60")]
    fn cmd_vibrate(&mut self, _gobj: GObjId, f: FighterId, w: u32) {
        let fp = &mut self.game.fighters[f.0];
        fp.refracted = bits(w, 6, 1) != 0;
        fp.smash_attrs.vibrate_frame = bits(w, 7, 8) as u8;
    }

    /// Runs fighter command `index` as a state started partway in does (`ftAction_803C07AC`):
    /// the commands that matter beyond their frame run; the rest are stepped over.
    pub(super) fn catch_up_command(&mut self, gobj: GObjId, index: u32) {
        let f = self.game.fighter_id(gobj);
        match index {
            0 => self.skip_effect(f),
            1 => self.skip_create_hitbox(f),
            2 => self.skip_hitbox_damage(f),
            3 => self.skip_hitbox_scale(f),
            4 => self.skip_hitbox_flags(f),
            5 => self.skip_clear_hitbox(f),
            6 => self.skip_clear_hitboxes(f),
            7 => self.skip_sound(f),
            8 => self.skip_smash_sound(f),
            24 => self.skip_throw_hitbox(f),
            28 => self.skip_random_sfx(f),
            29 => self.skip_positional_sound(f),
            33 => self.skip_rumble(f),
            34 => self.skip_stop_rumble(f),
            35 => self.skip_sword(f),
            36 => self.skip_color_anim(f),
            37 => self.skip_end_color_anim(f),
            39 => self.skip_sword_trail(f),
            40 => self.skip_part_dynamics(f),
            41 => self.skip_self_damage(f),
            44 => self.skip_floor_sound(f),
            45 => self.skip_footstep(f),
            46 => self.skip_smash_charge(f),
            47 => self.skip_vibrate(f),
            48 => self.skip_wind(f),
            31 => {
                let w = self.cmd_word(f, 0);
                self.cmd_part_anim(gobj, w, false);
                self.cmd_skip(f, 1);
            }
            _ if index < 49 => self.fighter_command(gobj, index),
            _ => panic!("fighter command {} doesn't exist", index + 10),
        }
    }

    #[doc(alias("skip_800711dc"))]
    fn skip_effect(&mut self, f: FighterId) {
        self.cmd_skip(f, 5);
    }

    #[doc(alias = "ftAction_800715EC")]
    #[doc(alias("skip_800715ec"))]
    fn skip_create_hitbox(&mut self, f: FighterId) {
        self.cmd_skip(f, 5);
    }

    /// Command 12 stepped over in a state entered partway (Link's down air restarted at frame
    /// 60 by its hit, past the command's frame 16).
    #[doc(alias = "ftAction_8007168C")]
    #[doc(alias("skip_8007168c"))]
    fn skip_hitbox_damage(&mut self, f: FighterId) {
        self.cmd_skip(f, 1);
    }

    // `ftAction_800716F8`: dead, no state a fighter enters partway holds its opcode (ledger/dead.txt).
    #[doc(alias("skip_800716f8"))]
    fn skip_hitbox_scale(&mut self, f: FighterId) {
        self.cmd_skip(f, 1);
    }

    // `ftAction_80071774`: dead, the states whose scripts hold command 14 are entered partway
    // only at a frozen frame 0 (ledger/dead.txt).
    #[doc(alias("skip_80071774"))]
    fn skip_hitbox_flags(&mut self, f: FighterId) {
        self.cmd_skip(f, 1);
    }

    // `ftAction_800717C8`: dead, no state a fighter enters partway holds its opcode (ledger/dead.txt).
    #[doc(alias("skip_800717c8"))]
    fn skip_clear_hitbox(&mut self, f: FighterId) {
        self.cmd_skip(f, 1);
    }

    #[doc(alias = "ftAction_80071810")]
    #[doc(alias("skip_80071810"))]
    fn skip_clear_hitboxes(&mut self, f: FighterId) {
        self.cmd_skip(f, 1);
    }

    #[doc(alias = "ftAction_80071CA4")]
    #[doc(alias("skip_80071ca4"))]
    fn skip_sound(&mut self, f: FighterId) {
        self.cmd_skip(f, 3);
    }

    // `ftAction_80071D30`: dead, no state a fighter enters partway holds its opcode (ledger/dead.txt).
    #[doc(alias("skip_80071d30"))]
    fn skip_smash_sound(&mut self, f: FighterId) {
        self.cmd_skip(f, 1);
    }

    #[doc(alias = "ftAction_80071F0C")]
    #[doc(alias("skip_80071f0c"))]
    fn skip_throw_hitbox(&mut self, f: FighterId) {
        self.cmd_skip(f, 3);
    }

    // `ftAction_800722C8`: dead, no state a fighter enters partway holds its opcode (ledger/dead.txt).
    #[doc(alias("skip_800722c8"))]
    fn skip_random_sfx(&mut self, f: FighterId) {
        self.cmd_skip(f, 7);
    }

    // `ftAction_800726C0`: dead, no state a fighter enters partway holds its opcode (ledger/dead.txt).
    #[doc(alias("skip_800726c0"))]
    fn skip_positional_sound(&mut self, f: FighterId) {
        self.cmd_skip(f, 4);
    }

    #[doc(alias = "ftAction_8007296C")]
    #[doc(alias("skip_8007296c"))]
    fn skip_rumble(&mut self, f: FighterId) {
        self.cmd_skip(f, 1);
    }

    // `ftAction_800729C4`: dead, no fighter script on the disc holds its opcode (ledger/dead.txt).
    #[doc(alias("skip_800729c4"))]
    fn skip_stop_rumble(&mut self, f: FighterId) {
        self.cmd_skip(f, 1);
    }

    // `ftAction_80072A4C`: dead, no state a fighter enters partway holds its opcode (ledger/dead.txt).
    #[doc(alias("skip_80072a4c"))]
    fn skip_sword(&mut self, f: FighterId) {
        self.cmd_skip(f, 1);
    }

    #[doc(alias = "ftAction_80072AAC")]
    #[doc(alias("skip_80072aac"))]
    fn skip_color_anim(&mut self, f: FighterId) {
        self.cmd_skip(f, 1);
    }

    // `ftAction_80072B04`: dead, no fighter script on the disc holds its opcode (ledger/dead.txt).
    #[doc(alias("skip_80072b04"))]
    fn skip_end_color_anim(&mut self, f: FighterId) {
        self.cmd_skip(f, 1);
    }

    // `ftAction_80072B84`: dead, no state a fighter enters partway holds its opcode (ledger/dead.txt).
    #[doc(alias("skip_80072b84"))]
    fn skip_sword_trail(&mut self, f: FighterId) {
        self.cmd_skip(f, 1);
    }

    // `ftAction_80072BE4`: dead, no state a fighter enters partway holds its opcode (ledger/dead.txt).
    #[doc(alias("skip_80072be4"))]
    fn skip_part_dynamics(&mut self, f: FighterId) {
        self.cmd_skip(f, 1);
    }

    #[doc(alias = "ftAction_80072C5C")]
    #[doc(alias("skip_80072c5c"))]
    fn skip_self_damage(&mut self, f: FighterId) {
        self.cmd_skip(f, 1);
    }

    #[doc(alias = "ftAction_80072E24")]
    #[doc(alias("skip_80072e24"))]
    fn skip_floor_sound(&mut self, f: FighterId) {
        self.cmd_skip(f, 3);
    }

    // `ftAction_80072FE0`: dead, no state a fighter enters partway holds its opcode (ledger/dead.txt).
    #[doc(alias("skip_80072fe0"))]
    fn skip_footstep(&mut self, f: FighterId) {
        self.cmd_skip(f, 3);
    }

    // `ftAction_8007309C`: dead, no state a fighter enters partway holds its opcode (ledger/dead.txt).
    #[doc(alias("skip_8007309c"))]
    fn skip_smash_charge(&mut self, f: FighterId) {
        self.cmd_skip(f, 2);
    }

    // `ftAction_80073108`: dead, no fighter script on the disc holds its opcode (ledger/dead.txt).
    #[doc(alias("skip_80073108"))]
    fn skip_vibrate(&mut self, f: FighterId) {
        self.cmd_skip(f, 1);
    }

    // `ftAction_8007320C`: dead, no state a fighter enters partway holds its opcode (ledger/dead.txt).
    #[doc(alias("skip_8007320c"))]
    fn skip_wind(&mut self, f: FighterId) {
        self.cmd_skip(f, 4);
    }

    /// The sound command, `ftAction_80071B50`: a behavior, then (for a sound) its id and
    /// volume and panning.
    #[doc(alias = "ftAction_80071B50")]
    fn sound_command(&mut self, f: FighterId, which: Option<Overlay>) {
        // Three words, or two for a behavior that does nothing; a sound's id and volume in
        // the second and third.
        let w0 = self.cmd_word_in(f, which, 0);
        let behavior = bits(w0, 6, 8);
        let words = if matches!(behavior, 0..=6) {
            [
                w0,
                self.cmd_word_in(f, which, 1),
                self.cmd_word_in(f, which, 2),
            ]
        } else {
            [w0, 0, 0]
        };
        let len = if matches!(behavior, 0..=6 | 10..=15) {
            3
        } else {
            2
        };
        self.cmd_script(f, which).skip(len);
        self.play_sound_words(f, words);
    }

    /// The positional sound command, `ftAction_80072320`: a sound object
    /// ([`crate::lb::sound_obj`]) for the fighter, its behavior, pan direction, pans and frame
    /// count from the command, on the track its kind names (none for kind 0), keeping its voice
    /// where that track's sounds go. A fighter whose voice is muted (`x2225_b6`) makes the
    /// voice tracks' only as Mr. Game & Watch or Samus. Four words.
    #[doc(alias = "ftAction_80072320")]
    fn cmd_positional_sound(&mut self, gobj: GObjId, f: FighterId) {
        let w: [u32; 4] = std::array::from_fn(|i| self.cmd_word(f, i as u32));
        let behavior = bits(w[0], 6, 10) as i32;
        let kind = bits(w[0], 16, 8);
        let direction = match bits(w[0], 24, 8) {
            0 => 0.0,
            1 => 1.0,
            2 => -1.0,
            3 => self.game.fighters[f.0].facing_dir,
            // The original passes what f31 holds.
            other => panic!("ftAction_80072320: pan direction {other}"),
        };
        let sfx = self.fighter_sfx(f, w[1] as i32);
        let end_frame = bits(w[2], 16, 16) as i32;
        let (pan_left, pan_right) = (bits(w[3], 16, 8) as i32, bits(w[3], 24, 8) as i32);
        self.cmd_skip(f, 4);
        let fp = &self.game.fighters[f.0];
        let slot = i32::from(fp.player_idx) + i32::from(fp.is_sub_fighter);
        let voice_ok =
            !fp.voice_muted || fp.kind == FighterKind::GameWatch || fp.kind == FighterKind::Samus;
        let base = match kind {
            0 => 0,
            1 => 0x36,
            2 if voice_ok => 0x1E,
            3 => 0x42,
            4 => 0x4E,
            5 => 0x5A,
            6 if voice_ok => 0x2A,
            _ => return,
        };
        let params = crate::lb::sound_obj::SoundParams {
            owner: gobj,
            behavior,
            sfx_id: sfx,
            start_vol: 0x7F,
            end_vol: 0x7F,
            pan_left,
            pan_right,
            end_frame,
            direction,
            track: if kind == 0 { 0 } else { base + slot },
            voice: -1,
        };
        let o = self.lb_create_sound_object(&params);
        let voice = crate::lb::sound_obj::voice_of(self.game, o);
        let fp = &mut self.game.fighters[f.0];
        match kind {
            0 => fp.sfx_handle = voice,
            1 => fp.sound_handle_3 = voice,
            2 => fp.voice_handle = voice,
            3 => fp.sound_handle_4 = voice,
            4 => fp.sound_handle_5 = voice,
            5 => fp.sound_handle_6 = voice,
            _ => fp.sound_handle_2 = voice,
        }
    }

    /// The sound command of the action's script (`ftAction_80071B50`).
    pub(super) fn sound_command_main(&mut self, f: FighterId) {
        self.sound_command(f, None);
    }

    /// What a sound command's three words ask: a sound on the track the first names, or
    /// a track stopped.
    pub(super) fn play_sound_words(&mut self, f: FighterId, words: [u32; 3]) {
        let behavior = bits(words[0], 6, 8);
        match behavior {
            0..=6 => {
                let sfx = words[1] as i32;
                let w = words[2];
                let (vol, pan) = (bits(w, 16, 8) as u8, bits(w, 24, 8) as u8);
                const TRACKS: [Track; 6] = [
                    Track::Effect,
                    Track::Voice,
                    Track::Effect2,
                    Track::Effect3,
                    Track::Effect4,
                    Track::Voice2,
                ];
                match behavior {
                    0 => self.fighter_play_sfx(f, sfx, vol, pan),
                    b => self.fighter_play_track(f, TRACKS[b as usize - 1], sfx, vol, pan),
                }
            }
            10..=15 => {
                let fp = &mut self.game.fighters[f.0];
                let (base, slot) = match behavior {
                    10 => (0x36, &mut fp.sound_handle_3),
                    11 => (0x1E, &mut fp.voice_handle),
                    12 => (0x42, &mut fp.sound_handle_4),
                    13 => (0x4E, &mut fp.sound_handle_5),
                    14 => (0x5A, &mut fp.sound_handle_6),
                    _ => (0x2A, &mut fp.sound_handle_2),
                };
                *slot = -1;
                self.key_off(f, base);
            }
            _ => {}
        }
    }

    /// The action's script (for the commands ported elsewhere).
    pub(super) fn cmd_script_main(&mut self, f: FighterId) -> &mut Script {
        self.cmd_script(f, None)
    }

    /// Word `n` of the action script's current command.
    pub(super) fn cmd_word_main(&self, f: FighterId, n: u32) -> u32 {
        self.cmd_word(f, n)
    }

    /// Runs a fighter command from a color overlay's script (opcodes 21 to 23): `ft_800BFF34`'s
    /// effect, sound and vibration commands (`ftCo_803C6AD0`), or with `alt` `ft_800BFF70`'s,
    /// which step over them (`ftCo_803C6ADC`).
    #[doc(alias = "ftCo_800BFE74")]
    #[doc(alias = "ftCo_800BFEB4")]
    #[doc(alias = "ftCo_800BFE94")]
    #[doc(alias = "ftCo_800BFEF4")]
    pub(super) fn overlay_command(&mut self, gobj: GObjId, which: Overlay, i: u32, alt: bool) {
        let f = self.game.fighter_id(gobj);
        match (alt, i) {
            (false, 0) => self.cmd_effect(gobj, f, Some(which)),
            (false, 1) => self.sound_command(f, Some(which)),
            (false, 2) => {
                // `ftAction_800730B8`.
                let w = self.cmd_word_in(f, Some(which), 0);
                let fp = &mut self.game.fighters[f.0];
                fp.refracted = bits(w, 6, 1) != 0;
                fp.smash_attrs.vibrate_frame = bits(w, 7, 8) as u8;
                self.cmd_script(f, Some(which)).skip(1);
            }
            (true, 0) => self.cmd_script(f, Some(which)).skip(5),
            // `ftCo_800BFED4` and `ftCo_800BFF14`: dead, no overlay that runs this way holds
            // command 22 or 23 (ledger/dead.txt).
            (true, 1) => self.cmd_script(f, Some(which)).skip(3),
            (true, 2) => self.cmd_script(f, Some(which)).skip(1),
            _ => panic!("color overlay command {} doesn't exist", i + 21),
        }
    }

    /// Starts the fighter's rumble of kind `kind` for `frames` (0: the pattern's own) if its
    /// controller rumbles and the fighter is awake and alive, `ftCommon_8007EBAC`.
    #[doc(alias = "ftCommon_8007EBAC")]
    pub(super) fn start_rumble(&mut self, f: FighterId, kind: u32, frames: u32) {
        let fp = &self.game.fighters[f.0];
        if self
            .game
            .rumble_enabled(i32::from(fp.player_idx), i32::from(fp.is_sub_fighter))
            && !fp.is_sleeping
            && !fp.stamina_dead
        {
            let port = fp.pad_port;
            self.rumble_start(port, kind as i32 + 2, kind as i32, frames as i32);
        }
    }

    /// Starts rumble pattern `kind` on `port` with `id`, for `frames` (0: the pattern's own),
    /// with the priority `LbRb.dat`'s table gives it, `lb_80014574`. The pad library's rumble
    /// is simulation state; its motors reach the frontend through the poll's requests.
    #[doc(alias = "lb_80014574")]
    pub fn rumble_start(&mut self, port: u8, id: i32, kind: i32, frames: i32) {
        use crate::input::rumble::Script;
        let table = self.game.rumble_data.expect("LbRb.dat's lbRumbleData");
        let entry = table.at(8 * kind as u32);
        let script = self.data.ptr(entry).expect("a rumble pattern's script");
        let pri = self.data.u8(entry.at(4));
        let frame = if frames != 0 { frames } else { -2 };
        self.rumble_mut()
            .add(port, id as u32, frame, pri, Script::Data(script));
    }

    /// The pad library's rumble, for the game's code to change: the pad alarm's firings
    /// the timeline took before it run their frames first
    /// ([`alarm_rumble_catch_up`](crate::game::gm::scene::alarm_rumble_catch_up)).
    pub fn rumble_mut(&mut self) -> &mut crate::input::rumble::Rumble {
        crate::game::gm::scene::alarm_rumble_catch_up(self.game, self.data);
        &mut self.game.pads.rumble
    }

    /// Takes the fighter into the air as falling off something, `ftCommon_8007D5D4`.
    #[doc(alias = "ftCommon_8007D5D4")]
    pub(crate) fn go_airborne(&mut self, f: FighterId) {
        let fp = &mut self.game.fighters[f.0];
        fp.ground_or_air = GroundOrAir::Air;
        fp.gr_vel = 0.0;
        fp.atk_shield_kb_vel.z = 0.0;
        fp.cur_pos.z = 0.0;
        fp.anim_vel.y = 0.0;
        fp.jumps_used = 1;
        fp.ecb_lock = 10;
        fp.coll_data.ecb_lock |= COLL_LOCKED;
    }

    /// Takes the fighter into the air with its jumps used, `ftCommon_8007D60C`.
    #[doc(alias = "ftCommon_8007D60C")]
    pub(super) fn go_airborne_jumped(&mut self, f: FighterId) {
        let fp = &self.game.fighters[f.0];
        if fp.jumped_from_ground && fp.jumps_used <= 1 {
            let (slot, sub) = (i32::from(fp.player_idx), i32::from(fp.is_sub_fighter));
            self.game.record_jump_left(slot, sub);
        }
        let fp = &mut self.game.fighters[f.0];
        fp.ground_or_air = GroundOrAir::Air;
        fp.gr_vel = 0.0;
        fp.anim_vel.y = 0.0;
        fp.jumps_used = fp.co_attrs.max_jumps as u8;
        fp.ecb_lock = 5;
        fp.coll_data.ecb_lock |= COLL_LOCKED;
    }

    /// Sets the state of the hurtbox on bone `bone`, `ftColl_8007B128`.
    #[doc(alias = "ftColl_8007B128")]
    pub(crate) fn set_bone_hurtbox_state(
        &mut self,
        f: FighterId,
        bone: i32,
        state: HurtCapsuleState,
    ) {
        let fp = &mut self.game.fighters[f.0];
        for i in 0..fp.hurt_capsules_len as usize {
            if fp.hurt_capsules[i].capsule.bone_idx == bone {
                fp.hurt_capsules[i].capsule.state = state;
                if state != HurtCapsuleState::Enabled {
                    fp.hurtboxes_set = true;
                }
                return;
            }
        }
        panic!("fighter hurtbox on bone {bone} doesn't exist");
    }

    /// Hides every model variant, `ftParts_80074ACC`.
    fn hide_models(&mut self, f: FighterId) {
        let fp = &mut self.game.fighters[f.0];
        for i in 0..fp.parts_vis.model_num as usize {
            fp.model_variants[i].idx = -1;
        }
        fp.variants_hidden = false;
    }

    /// Sets a costume texture's animation to `frame` and steps it, `ftAnim_800704F0`
    /// (`ftAnim_80070458`); Kirby's copy's costume follows.
    #[doc(alias = "ftAnim_800704F0")]
    #[doc(alias = "ftAnim_80070458")]
    pub(crate) fn texture_anim(&mut self, gobj: GObjId, i: i32, frame: f32) {
        let f = self.game.fighter_id(gobj);
        let list = &self.game.fighters[f.0].tobj_list;
        assert!(
            (i as u32) < list.n_costume_tobjs,
            "texture no exist! {} {i}",
            self.game.fighters[f.0].player_idx
        );
        let t = list.costume_tobjs[i as usize].expect("a costume without its texture");
        let a = self.game.objs.tobjs[t].aobj;
        let objs = &mut self.game.objs;
        aobj::req_anim(&mut objs.aobjs, &mut objs.fobjs, a, frame);
        tobj::anim(objs, self.data, Some(t));
        if self.game.fighters[f.0].kind == FighterKind::Kirby {
            self.kb_hat_texture_anim(gobj, i, frame);
        }
        self.game.fighters[f.0].costume_anim_set = true;
    }
}

/// `CollData_X130_Locked`: the ECB keeps its shape.
const COLL_LOCKED: u32 = 1 << 4;
