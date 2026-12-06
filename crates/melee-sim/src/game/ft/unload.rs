//! A fighter freed while its scene runs (`Fighter_Unload_8006DABC`, the fighter GObj's user
//! data remover): what other fighters and items keep of it let go, its effects, camera box,
//! dynamic bones, sounds, shadow, models and lights released, its player slot's entity
//! cleared, and its blocks back to their pools. A player leaving a match in progress
//! (Training's computer players, a single-player mode's) frees its fighters so
//! (`Player_80031EBC`); Training's reset puts a slot's fighters back where they started
//! (`Player_800328D4`).
//!
//! Each block goes back holding what the fighter left in it (docs/engine.md, a session's heap
//! leftovers): a fighter made over it later in the scene takes its pool's slot as it was, and
//! a later scene's objects take the heap image's layout.

use super::super::handles::FighterId;
use super::super::state::Running;
use crate::hsd::gobj::GObjId;
use crate::lb::hitcapsule::HitOwner;
use crate::vec::Vec3;

const P_LINK_FIGHTER: u8 = 8;
/// `FighterKind::Purin`, the one kind with a user data remover (`ftData_OnUserDataRemove`).
const PURIN: i32 = 15;

impl Running<'_> {
    /// Walks the fighters' process link (`P_LINK_FIGHTER`) in place without allocating a `Vec`,
    /// reading each node's `next` link before invoking `visit(g, id)` (`gobj` resolves to `f`
    /// since its user data is being removed).
    fn for_each_fighter_with(
        &mut self,
        gobj: GObjId,
        f: FighterId,
        mut visit: impl FnMut(
            &mut crate::game::state::Game,
            GObjId,
            FighterId,
        ) -> std::ops::ControlFlow<()>,
    ) {
        let mut cur = self.game.world.first_in(P_LINK_FIGHTER);
        while let Some(g) = cur {
            let next = self.game.world.gobj(g).next;
            let id = if g == gobj {
                f
            } else {
                self.game.fighter_id(g)
            };
            if visit(self.game, g, id).is_break() {
                break;
            }
            cur = next;
        }
    }

    /// Frees a fighter's user data, `Fighter_Unload_8006DABC`, while its GObj still holds it
    /// (`GObj_RemoveUserData`): its kind's remover (Jigglypuff's hat), the other fighters'
    /// thrown hitboxes and grabs forgetting it, its deferred spawns, every item's `forget`
    /// (`it_8026B7F8`), its camera box, dynamic bones, sounds and shadow, its accessory's,
    /// skeleton's, second joints' and lights' models, its kind's shared flag, its player
    /// slot's entity, and its seven blocks.
    #[doc(alias = "Fighter_Unload_8006DABC")]
    pub fn fighter_unload(&mut self, gobj: GObjId, f: FighterId) {
        if self.game.fighters[f.0].kind == PURIN {
            self.purin_on_user_data_remove(f);
        }
        self.forget_thrower(gobj, f);
        let mut head = self.game.fighters[f.0].effect_queue.take();
        super::super::ef::queue_clear(self.game, &mut head);
        self.game.fighters[f.0].effect_queue = head;
        super::super::it::forget::fighter_unloaded(self, gobj);
        if let Some(b) = self.game.fighters[f.0].camera_box {
            self.game.camera.free_box(b);
        }
        self.unload_dynamic_bones(f);
        self.forget_grabber(gobj, f);
        self.stop_fighter_sounds(gobj);
        // `lbShadow_8000EE8C`: `HSD_ShadowRemove` when it has one.
        let shadow = self.game.fighters[f.0].shadow.shadow;
        crate::hsd::shadow::remove(&mut self.game.objs, shadow);
        let fp = &self.game.fighters[f.0];
        let (accessory, skeleton, mushroom_joint, lights) = (
            fp.accessory,
            fp.anim_skeleton,
            fp.mushroom_scale_joint,
            fp.light,
        );
        if accessory.is_some() {
            crate::hsd::jobj::remove_all(&mut self.game.objs, accessory);
        }
        crate::hsd::jobj::remove_all(&mut self.game.objs, skeleton);
        crate::hsd::jobj::unref(&mut self.game.objs, mushroom_joint);
        self.forget_kind_flag(gobj, f);
        crate::hsd::lobj::remove_all(&mut self.game.objs, lights);
        let fp = &self.game.fighters[f.0];
        let (slot, sub) = (i32::from(fp.player_idx), i32::from(fp.is_sub_fighter));
        self.game.player_fighter_gone(slot, sub);
        self.free_fighter_blocks(f);
    }

    /// Jigglypuff's user data remover, `ftPr_Init_OnUserDataRemove` (`ftPr_Init_8013C494`):
    /// her hat's model and its DObj list freed, if she wears one (`ftPr_Init_8013C494`, which
    /// the remover only calls).
    #[doc(alias = "ftPr_Init_OnUserDataRemove")]
    #[doc(alias = "ftPr_Init_8013C494")]
    fn purin_on_user_data_remove(&mut self, f: FighterId) {
        use super::purin::u;
        /// `x2240.data`'s offset in `u`.
        const LIST: usize = 0x18;
        let Some(hat) = self.game.fighters[f.0].u.jobj_at(u::HAT) else {
            return;
        };
        crate::hsd::jobj::remove_all(&mut self.game.objs, Some(hat));
        self.game.fighters[f.0].u.set_jobj_at(u::HAT, None);
        if let Some(list) = self.game.fighters[f.0].u.dobj_list_at(LIST) {
            self.free_dobj_list(list);
        }
        self.game.fighters[f.0].u.set_dobj_list_at(LIST, None);
    }

    /// A DObj list back to `fighter_x2040_alloc_data` (`HSD_ObjFree`), holding its entries.
    #[doc(alias("free_x2040_list"))]
    fn free_dobj_list(&mut self, list: super::super::handles::DObjListId) {
        let g = &*self.game;
        let data = self.data;
        crate::hsd::export::with_image(|img| {
            super::super::export::export_dobj_list(g, data, img, list)
        });
        let at = self.game.fighter_dobj_lists.addr(list.0);
        crate::hsd::heap::obj_free(crate::hsd::heap::Kind::FighterX2040, at);
        self.game.fighter_dobj_lists.free(list.0);
    }

    /// Every other fighter thrown by this one forgets its thrower, `ftColl_8007B8E8`.
    #[doc(alias = "ftColl_8007B8E8")]
    fn forget_thrower(&mut self, gobj: GObjId, f: FighterId) {
        self.for_each_fighter_with(gobj, f, |game, g, id| {
            if g != gobj {
                let hit = &mut game.fighters[id.0].thrown_hitbox;
                if hit.owner == HitOwner::Thrower(gobj) {
                    hit.owner = HitOwner::default();
                }
            }
            std::ops::ControlFlow::Continue(())
        });
    }

    /// Every fighter grabbing this one (`x2094`) lets go of it, `ftColl_800765AC`: itself
    /// included.
    #[doc(alias = "ftColl_800765AC")]
    fn forget_grabber(&mut self, gobj: GObjId, f: FighterId) {
        self.for_each_fighter_with(gobj, f, |game, _, id| {
            let fp = &mut game.fighters[id.0];
            if fp.combo_victim == Some(gobj) {
                fp.combo_victim = None;
            }
            std::ops::ControlFlow::Continue(())
        });
    }

    /// The fighter's shared flag (`ft_8045993C[x61C].x6_b0`) cleared unless another fighter
    /// shares its `x61C`, `ftData_800859A8`.
    #[doc(alias = "ftData_800859A8")]
    fn forget_kind_flag(&mut self, gobj: GObjId, f: FighterId) {
        let slot_word = self.game.fighters[f.0].slot_word;
        if slot_word == -1 {
            return;
        }
        let mut shared = false;
        self.for_each_fighter_with(gobj, f, |game, _, id| {
            if id != f && game.fighters[id.0].slot_word == slot_word {
                shared = true;
                std::ops::ControlFlow::Break(())
            } else {
                std::ops::ControlFlow::Continue(())
            }
        });
        if !shared {
            self.game.ft.data.slot_words[slot_word as usize].flags &= !0x80;
        }
    }

    /// The unload's `HSD_ObjFree`s: the two animation buffers, the parts table, the DObj
    /// lists, the attributes' copy and the fighter, each laid out first as it goes back.
    fn free_fighter_blocks(&mut self, f: FighterId) {
        use crate::hsd::heap::Kind;
        let (g, data) = (&*self.game, self.data);
        crate::hsd::export::with_image(|img| {
            super::super::export::fighter_parts(g, data, img, f);
            super::super::export::fighter(g, data, img, f);
        });
        // And the slot keeps its counted arrays' bytes for the next fighter made there.
        super::super::export::keep_fighter_arrays(self.game, f);
        let fp = &self.game.fighters[f.0];
        let (b1, b2, parts, list, second, attrs) = (
            fp.main_anim_buf,
            fp.second_anim_buf,
            fp.parts,
            fp.dobj_list.data,
            fp.second_dobjs.data,
            fp.dat_attrs_backup,
        );
        for b in [b1, b2].into_iter().flatten() {
            let g = &*self.game;
            crate::hsd::export::with_image(|img| super::super::export::anim_buf(g, img, b.0));
            // `HSD_ObjFree` links the buffer in by its first word: `x59C` goes first, so
            // `x5A0`'s holds `x59C`'s address and `x59C`'s the head before it.
            let head = crate::hsd::heap::with(|h| {
                h.allocs[Kind::FighterX59C as usize]
                    .free
                    .last()
                    .copied()
                    .unwrap_or(0)
            });
            if let Some(head) = head {
                self.game.fighter_anim_bufs[b.0].freed(head);
            }
            self.game.fighter_anim_bufs.free(b.0);
        }
        if let Some(p) = parts {
            self.game.fighter_parts.free(p.0);
        }
        if let Some(l) = list {
            let at = self.game.fighter_dobj_lists.addr(l.0);
            crate::hsd::heap::obj_free(Kind::FighterDObjList, at);
            self.game.fighter_dobj_lists.free(l.0);
        }
        if let Some(l) = second {
            self.free_dobj_list(l);
        }
        if let Some(a) = attrs {
            self.game.fighter_attrs.free(a.0);
        }
        self.game.fighters.free(f.0);
    }

    /// Frees a slot's fighters, `Player_80031EBC`: each taken out of play first unless it
    /// sleeps (`ftCo_800D4F24` with its puff), then its GObj.
    #[doc(alias = "Player_80031EBC")]
    pub fn player_free_fighters(&mut self, slot: i32) {
        for i in 0..2 {
            if let Some(g) = self.game.player_entity_at(slot, i) {
                if !self.game.ft_is_sleeping(g) {
                    self.remove_with_partner(g, true);
                }
                crate::hsd::gobj::free(self, g);
            }
        }
    }

    /// A slot's fighters moved to `pos` and back into play there, `Player_800328D4`.
    #[doc(alias = "Player_800328D4")]
    pub fn player_move_to(&mut self, slot: i32, pos: Vec3) {
        self.game.set_player_pos(slot, pos);
        for i in 0..2 {
            if let Some(g) = self.game.player_entity_at(slot, i) {
                self.fighter_respawn_here(g);
            }
        }
    }

    /// A fighter back into play where its slot says, unless it sleeps, `ftLib_80087140`: out
    /// of play with its puff (`ftCo_800D4F24`), its rumble stopped (`ftCommon_8007ED2C`),
    /// spawned anew (`Fighter_Spawn`), then falling or waiting (`ftCommon_8007D92C`).
    #[doc(alias = "ftLib_80087140")]
    fn fighter_respawn_here(&mut self, gobj: GObjId) {
        if self.game.ft_is_sleeping(gobj) {
            return;
        }
        self.remove_with_partner(gobj, true);
        self.stop_port_rumble(gobj);
        self.fighter_spawn(gobj);
        self.fall_or_wait(gobj);
    }

    /// The fighter's port's rumble stopped, `ftCommon_8007ED2C` (`lb_800145C0`).
    #[doc(alias = "ftCommon_8007ED2C")]
    fn stop_port_rumble(&mut self, gobj: GObjId) {
        let port = self.game.fighter(gobj).pad_port;
        let rumble = self.rumble_mut();
        rumble.remove(port);
        rumble.on(port);
    }
}
