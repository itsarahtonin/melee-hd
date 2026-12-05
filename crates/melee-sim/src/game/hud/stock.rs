//! The stock icons (`melee/if/ifstock.c`): beside each player's damage display, a row of
//! character icons for the stocks left (a counter past five), one icon in a timed match, or
//! a coin counter, with the losing icon's pop and a stolen stock's flight between two rows;
//! and the multi-man and single-player tallies, which a VS match only empties.

use gekko_fp as fp;
use melee_data::archive::DataRef;

use super::super::code;
use super::super::gm::vs::stock_icon_frame;
use super::super::handles::CodeRef;
use super::super::state::{Game, OBJ_JOBJ, Obj, Running, UserData};
use super::Draw;
use super::HIDDEN;
use super::types::StockUserData;
use crate::fpu::{mem, reg};
use crate::hsd::gobj::{self, GObjId};
use crate::hsd::jobj::{self, JObjId};
use crate::hsd::{Objects, aobj, tobj};
use crate::vec::Vec3;

/// The icons' process and render callback.
pub const PROC_ICONS: u32 = 0x802F_9410;
pub const RENDER_ICONS: u32 = 0x802F_94E0;
/// The tallies' processes (single-player modes').
pub const PROC_TALLY: u32 = 0x802F_A6C4;
pub const PROC_TALLY_2: u32 = 0x802F_AC34;
/// The characters-left tally's placement process and its icons' render callback.
pub const PROC_TALLY_PLACE: u32 = 0x802F_A8C0;
pub const RENDER_TALLY: u32 = 0x802F_9680;
/// The joiners' tally's placement process and its icons' render callback.
pub const PROC_JOINERS_PLACE: u32 = 0x802F_8E08;
pub const RENDER_JOINERS: u32 = 0x802F_95E8;
/// The target icons' process and render callback.
pub const PROC_TARGETS: u32 = 0x802F_916C;
pub const RENDER_TARGETS: u32 = 0x802F_9548;
/// The Multi-Man counter's render callback.
pub const RENDER_COUNTER: u32 = 0x802F_9598;
/// The crowd's counter's process.
pub const PROC_COUNTER: u32 = 0x802F_8DB0;

/// The Multi-Man counter's second joint (`ifStock_804A1378 + 0x1F0`, which the decomp's type
/// calls padding): `lb_80011E24`'s list of the counter's joints writes it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, melee_derive::StateEq)]
pub struct StockJObj(pub Option<JObjId>);

impl super::super::mirror::Mirror for StockJObj {
    const SIZE: u32 = 4;

    fn import(
        m: &super::super::mirror::Mem,
        at: u32,
        cx: &mut dyn super::super::mirror::Cx,
    ) -> Self {
        StockJObj(cx.import_handle("JObjId", m.u32(at)).map(JObjId::new))
    }

    fn compare(
        &self,
        m: &super::super::mirror::Mem,
        at: u32,
        path: &str,
        cx: &mut dyn super::super::mirror::Cx,
    ) {
        cx.compare_handle(path, "JObjId", self.0.map(|h| h.raw()), m.u32(at));
    }
}

/// The icon joint's first material's first texture.
fn icon_tobj(objs: &Objects, j: JObjId) -> Option<crate::hsd::tobj::TObjId> {
    let d = objs.jobjs[j].dobj().expect("jobj->u.dobj");
    let m = objs.dobjs[d].mobj.expect("dobj->mobj");
    objs.mobjs[m].tobj
}

/// A stock icon's texture on `frame`, held there.
fn set_icon_frame(objs: &mut Objects, j: JObjId, frame: f32) {
    let t = icon_tobj(objs, j);
    tobj::req_anim_all(objs, t, frame);
    let a = t.and_then(|t| objs.tobjs[t].aobj);
    aobj::set_rate(&mut objs.aobjs, a, 0.0);
}

impl Game {
    /// A player's stock icon frame: their character and costume, `gm_80168BF8`.
    #[doc(alias = "gm_80168BF8")]
    pub fn player_stock_icon(&self, slot: i32) -> f64 {
        stock_icon_frame(
            self.player_ckind(slot).id(),
            self.player_fighter_kind(slot),
            self.player_costume(slot) as i32,
        )
    }

    /// The icons' render callback, `fn_802F94E0`: drawn unless the player's display hides
    /// its digits.
    #[doc(alias = "ifStatus_GetHUDInfo")]
    #[doc(alias = "fn_802F94E0")]
    pub fn stock_icons_render(&self, gobj: GObjId, pass: i32) -> Option<Draw> {
        let Some(UserData::StockIcons(p)) = self.world.gobj(gobj).user_data else {
            panic!("stock icons without their player");
        };
        let p = self.hud.stock_users[usize::from(p)].player;
        let hidden = self.hud.status.players[usize::from(p)]
            .flags
            .hide_all_digits;
        (!hidden).then_some(Draw::JObjs(gobj, pass))
    }

    /// The Multi-Man counter's render callback, `fn_802F9598`: drawn unless player 1's
    /// digits are hidden.
    #[doc(alias = "fn_802F9598")]
    pub fn multi_man_counter_render(&self, gobj: GObjId, pass: i32) -> Option<Draw> {
        let hidden = self.hud.status.players[0].flags.hide_all_digits;
        (!hidden).then_some(Draw::JObjs(gobj, pass))
    }

    /// The target icons' render callback, `fn_802F9548`: drawn unless player 1's digits are
    /// hidden.
    #[doc(alias = "fn_802F9548")]
    pub fn target_icons_render(&self, gobj: GObjId, pass: i32) -> Option<Draw> {
        let hidden = self.hud.status.players[0].flags.hide_all_digits;
        (!hidden).then_some(Draw::JObjs(gobj, pass))
    }

    /// The joiners' tally's icons' render callback, `fn_802F95E8`: drawn in a single-player
    /// match opponents join while no player's digits are hidden.
    #[doc(alias = "fn_802F95E8")]
    pub fn joiner_icons_render(&self, gobj: GObjId, pass: i32) -> Option<Draw> {
        let hidden = self.hud.status.players[..4]
            .iter()
            .any(|p| p.flags.hide_all_digits);
        (self.vs_is_singleplayer() && self.gm.opponents.joining() && !hidden)
            .then_some(Draw::JObjs(gobj, pass))
    }

    /// The characters-left tally's icons' render callback, `fn_802F9680`: drawn unless player
    /// 1's digits are hidden.
    #[doc(alias = "fn_802F9680")]
    pub fn tally_icons_render(&self, gobj: GObjId, pass: i32) -> Option<Draw> {
        let hidden = self.hud.status.players[0].flags.hide_all_digits;
        (!hidden).then_some(Draw::JObjs(gobj, pass))
    }

    /// Colours a player's icons, `ifStock_802FB4EC`.
    #[doc(alias = "ifStock_802FB4EC")]
    pub fn color_stock_icons(&mut self, player: i32, c: [u8; 3]) {
        for i in 0..7 {
            let j = self.hud.stock.player[player as usize].joints[i + 1].expect("an icon");
            let d = self.objs.jobjs[j].dobj().expect("jobj->u.dobj");
            let m = self.objs.dobjs[d].mobj.expect("dobj->mobj");
            let mat = self.objs.mobjs[m].mat.as_mut().expect("mobj->mat");
            mat.diffuse.r = c[0];
            mat.diffuse.g = c[1];
            mat.diffuse.b = c[2];
        }
    }

    /// The icons' user data (`ifStock_804A157C[player]`).
    fn stock_user(&self, gobj: GObjId) -> usize {
        match self.world.gobj(gobj).user_data {
            Some(UserData::StockIcons(p)) => usize::from(p),
            _ => panic!("stock icons without their player"),
        }
    }
}

impl Running<'_> {
    /// `efSync_Spawn(kind, gobj, pos)`: effects are another port's.
    fn spawn_stock_effect(&mut self, kind: i32, gobj: GObjId, pos: Vec3) {
        crate::game::ef::spawn(self, kind, Some(gobj), &[crate::game::ef::Arg::Vec(pos)]);
    }

    /// A stock flies from `donor`'s row to `taker`'s (a team match's shared stock); 0, or
    /// 1 if the donor has none, 2 if both of its flights are taken, `ifStock_802F7EFC`.
    #[doc(alias = "ifStock_802F7EFC")]
    pub fn steal_stock(&mut self, taker: i32, donor: i32) -> i32 {
        let data = self.data;
        let g = &mut *self.game;
        if g.player_stocks(donor) == 0 {
            return 1;
        }
        let (t, d) = (taker as usize, donor as usize);
        let mut stocks = g.player_stocks(donor);
        if stocks < 0 {
            stocks = 1;
        }
        g.hud.stock.player[d].stocks = stocks;
        let u = &mut g.hud.stock_users[d];
        let slot = if u.anim[5] == 0 {
            5
        } else if u.anim[6] == 0 {
            6
        } else {
            return 2;
        };
        u.anim[slot] = 1;
        g.hud.stock_users[t].flag = 0;
        let u = &mut g.hud.stock_users[d];
        u.steal_takers[slot - 5] = taker as u8;
        if stocks <= 5 && stocks > 0 {
            u.anim[(stocks - 1) as usize] = 10;
        }
        let j = if stocks <= 5 && stocks > 0 { stocks } else { 1 };
        let row = g.hud.stock.player[d].joints;
        let pos = g.objs.jobjs[row[0].expect("the icon row")].translate;
        let icon = row[j as usize];
        jobj::req_anim_all(&mut g.objs, icon, 0.0);
        jobj::anim_all(
            &mut g.objs,
            data,
            &mut crate::game::code::ParticleHooks,
            icon,
        );
        let s = g.objs.jobjs[icon.expect("an icon")].translate;
        let start = Vec3::new(
            mem(fp::fadds(reg(s.x), reg(pos.x))),
            mem(fp::fadds(reg(s.y), reg(pos.y))),
            mem(fp::fadds(reg(s.z), reg(pos.z))),
        );
        let ts = g.player_stocks(taker);
        let k = if ts < 5 && ts > 0 { ts } else { 0 };
        let trow = g.hud.stock.player[t].joints;
        let pos = g.objs.jobjs[trow[0].expect("the icon row")].translate;
        let icon = trow[k as usize];
        jobj::req_anim_all(&mut g.objs, icon, 0.0);
        jobj::anim_all(
            &mut g.objs,
            data,
            &mut crate::game::code::ParticleHooks,
            icon,
        );
        let e = g.objs.jobjs[trow[1].expect("an icon")].translate;
        let end = Vec3::new(
            mem(fp::fadds(
                reg(e.x),
                fp::fmadds(2.400_000_095_367_431_6, fp::frsp(f64::from(k)), reg(pos.x)),
            )),
            start.y,
            mem(fp::fadds(reg(e.z), reg(pos.z))),
        );
        let mid = Vec3::new(
            mem(fp::fmuls(0.5, fp::fadds(reg(end.x), reg(start.x)))),
            mem(fp::fadds(10.0, reg(start.y))),
            mem(fp::fmuls(0.5, fp::fadds(reg(end.z), reg(start.z)))),
        );
        let f = &mut g.hud.stock_users[d].steal[slot - 5];
        f.start = start;
        f.end = end;
        f.mid = mid;
        0
    }

    /// The icons for a stock match, `ifStock_802F8298`: up to five icons, a counter past
    /// five, a lost stock's icon popping (with its effect), and the flights of stolen stocks.
    #[doc(alias = "ifStock_802F8298")]
    pub fn stock_icons_proc(&mut self, gobj: GObjId) {
        let data = self.data;
        let Some(Obj::JObj(root)) = self.game.world.gobj(gobj).obj else {
            panic!("stock icons without their model");
        };
        let ui = self.game.stock_user(gobj);
        let p = usize::from(self.game.hud.stock_users[ui].player);
        let mut stocks = self.game.player_stocks(p as i32);
        if stocks > 99 {
            stocks = 99;
        }
        if stocks < 0 {
            stocks = 1;
        }
        self.game.hud.stock.player[p].stocks = stocks;
        let frame = mem(self.game.player_stock_icon(p as i32));
        let row = self.game.hud.stock.player[p].clone();
        if stocks <= 5 {
            jobj::set_flags_all(&mut self.game.objs.jobjs, row.joint_14, HIDDEN);
            for i in 0..5 {
                let icon = row.joints[i + 1].expect("an icon");
                if (i as i32) < stocks {
                    jobj::clear_flags_all(&mut self.game.objs.jobjs, Some(icon), HIDDEN);
                    let u = &mut self.game.hud.stock_users[p];
                    u.anim[i] = if u.flag != 0 { 0 } else { 10 };
                } else {
                    let u = &mut self.game.hud.stock_users[p];
                    if u.flag == 0 {
                        u.anim[i] = 10;
                    }
                    if u.anim[i] == 0 {
                        let objs = &self.game.objs;
                        let a = objs.jobjs[root].translate;
                        let b = objs.jobjs[icon].translate;
                        let at = Vec3::new(
                            mem(fp::fadds(reg(b.x), reg(a.x))),
                            mem(fp::fadds(reg(b.y), reg(a.y))),
                            mem(fp::fadds(reg(b.z), reg(a.z))),
                        );
                        self.spawn_stock_effect(0x474, gobj, at);
                    }
                    let u = &mut self.game.hud.stock_users[p];
                    if u.anim[i] < 10 {
                        u.anim[i] += 1;
                    }
                }
                let a = self.game.hud.stock_users[p].anim[i];
                let objs = &mut self.game.objs;
                jobj::req_anim_all(objs, Some(icon), mem(fp::frsp(f64::from(a))));
                set_icon_frame(objs, icon, frame);
            }
        } else {
            let g = &mut *self.game;
            let objs = &mut g.objs;
            jobj::clear_flags_all(&mut objs.jobjs, row.joint_14, HIDDEN);
            if stocks >= 10 {
                jobj::req_anim_all(objs, row.joint_16, mem(fp::frsp(f64::from(stocks / 10))));
                jobj::req_anim_all(objs, row.joint_15, mem(fp::frsp(f64::from(stocks % 10))));
            } else {
                jobj::req_anim_all(objs, row.joint_16, mem(fp::frsp(f64::from(stocks))));
                jobj::set_flags_all(&mut objs.jobjs, row.joint_15, HIDDEN);
            }
            for i in 0..5 {
                let icon = row.joints[i + 1].expect("an icon");
                let a = if i == 0 { 0 } else { 10 };
                g.hud.stock_users[p].anim[i] = a;
                jobj::req_anim_all(&mut g.objs, Some(icon), mem(fp::frsp(f64::from(a))));
                set_icon_frame(&mut g.objs, icon, frame);
            }
        }
        for i in 5..=6 {
            let icon = row.joints[i + 1].expect("a flying icon");
            let a = self.game.hud.stock_users[p].anim[i];
            if a == 0 {
                jobj::set_flags_all(&mut self.game.objs.jobjs, Some(icon), HIDDEN);
            } else {
                jobj::clear_flags_all(&mut self.game.objs.jobjs, Some(icon), HIDDEN);
                if a <= 10 {
                    let f = self.game.hud.stock_users[p].steal[i - 5].clone();
                    let t = fp::fmuls(0.100_000_001_490_116_12, fp::frsp(f64::from(a)));
                    let mut c = Vec3::quadratic([f.start, f.mid, f.end], mem(t));
                    let r0 = self.game.objs.jobjs[row.joints[0].expect("the icon row")].translate;
                    c.x = mem(fp::fsubs(reg(c.x), reg(r0.x)));
                    c.y = mem(fp::fsubs(reg(c.y), reg(r0.y)));
                    c.z = mem(fp::fsubs(reg(c.z), reg(r0.z)));
                    jobj::set_translate(&mut self.game.objs.jobjs, icon, c);
                    if a == 1 {
                        c.x = f.start.x;
                        c.y = f.start.y;
                        self.spawn_stock_effect(0x475, gobj, c);
                    } else if a == 10 {
                        c.x = f.end.x;
                        c.y = f.end.y;
                        self.spawn_stock_effect(0x476, gobj, c);
                    }
                    self.game.hud.stock_users[p].anim[i] += 1;
                } else {
                    let u = &mut self.game.hud.stock_users[p];
                    u.anim[i] = 0;
                    let other = usize::from(u.steal_takers[i - 5]);
                    self.game.hud.stock_users[other].flag = 1;
                }
            }
            set_icon_frame(&mut self.game.objs, icon, frame);
        }
        jobj::anim_all(
            &mut self.game.objs,
            data,
            &mut crate::game::code::ParticleHooks,
            Some(root),
        );
    }

    /// The coin counter, `ifStock_802F89F8`: up to five digits of the player's coins.
    #[doc(alias = "ifStock_802F89F8")]
    pub fn stock_coins_proc(&mut self, gobj: GObjId) {
        let data = self.data;
        let Some(Obj::JObj(root)) = self.game.world.gobj(gobj).obj else {
            panic!("stock icons without their model");
        };
        let ui = self.game.stock_user(gobj);
        let p = usize::from(self.game.hud.stock_users[ui].player);
        let g = &mut *self.game;
        let first = g.hud.stock.player[p].joints[1].expect("an icon");
        let coins = g.player_coins(p as i32);
        g.hud.stock.player[p].coins = coins;
        let coins = if coins as u32 > 99_999 { 99_999 } else { coins };
        let mut count = 0;
        let mut c = coins;
        for i in 0..32 {
            if c == 0 {
                count = i;
                break;
            }
            c /= 10;
        }
        let count = count.min(5);
        jobj::req_anim_all(&mut g.objs, Some(first), 0.0);
        let frame = mem(g.player_stock_icon(p as i32));
        set_icon_frame(&mut g.objs, first, frame);
        let row = g.hud.stock.player[p].clone();
        let at = |k: usize| -> Option<JObjId> {
            if k < 8 {
                row.joints[k]
            } else {
                [
                    row.joint_8,
                    row.joint_9,
                    row.joint_10,
                    row.joint_11,
                    row.joint_12,
                    row.joint_13,
                    row.joint_14,
                    row.joint_15,
                    row.joint_16,
                ][k - 8]
            }
        };
        for i in 0..5 {
            let j = at(13 - i);
            if (i as i32) < count {
                jobj::clear_flags_all(&mut g.objs.jobjs, j, HIDDEN);
                let pos = count - i as i32;
                let digit = if pos - 1 == 0 {
                    coins % 10
                } else {
                    let mut div = 1;
                    for _ in 0..pos - 1 {
                        div *= 10;
                    }
                    coins / div % 10
                };
                jobj::req_anim_all(&mut g.objs, j, mem(fp::frsp(f64::from(digit))));
            } else {
                jobj::set_flags_all(&mut g.objs.jobjs, j, HIDDEN);
                if count == 0 && i == 0 {
                    jobj::req_anim_all(&mut g.objs, row.joint_13, 0.0);
                    jobj::clear_flags_all(&mut g.objs.jobjs, row.joint_13, HIDDEN);
                }
            }
        }
        jobj::anim_all(
            &mut g.objs,
            data,
            &mut crate::game::code::ParticleHooks,
            Some(root),
        );
    }

    /// The icons' process by the row's mode (stocks, one icon, coins), `fn_802F9410`.
    #[doc(alias = "fn_802F9410")]
    pub fn stock_proc(&mut self, gobj: GObjId) {
        let ui = self.game.stock_user(gobj);
        match self.game.hud.stock_users[ui].mode {
            0 => self.stock_icons_proc(gobj),
            1 => {
                let data = self.data;
                let Some(Obj::JObj(root)) = self.game.world.gobj(gobj).obj else {
                    panic!("stock icons without their model");
                };
                let p = usize::from(self.game.hud.stock_users[ui].player);
                let g = &mut *self.game;
                let first = g.hud.stock.player[p].joints[1].expect("an icon");
                jobj::req_anim_all(&mut g.objs, Some(first), 0.0);
                let frame = mem(g.player_stock_icon(p as i32));
                set_icon_frame(&mut g.objs, first, frame);
                jobj::anim_all(
                    &mut g.objs,
                    data,
                    &mut crate::game::code::ParticleHooks,
                    Some(root),
                );
            }
            2 => self.stock_coins_proc(gobj),
            _ => {}
        }
    }

    /// A player's row of icons in mode `mode` (0 stocks, 1 one icon, 2 coins), replacing
    /// any, darkened for a metal or invisible player, `ifStock_802F98E8`.
    #[doc(alias = "ifStock_802F98E8")]
    pub fn create_stock_icons(&mut self, player: u8, mode: u8) {
        let data = self.data;
        let Some(models) = self.game.hud.stock.models else {
            return;
        };
        let p = usize::from(player);
        let u = &mut self.game.hud.stock_users[p];
        u.player = player;
        u.mode = mode;
        u.flag = 1;
        if let Some(old) = self.game.hud.stock.player[p].gobj {
            gobj::free(self, old);
        }
        let g = &mut *self.game;
        let o = g.world.create(14, 15, 0);
        g.world.gobj_mut(o).user_data = Some(UserData::StockIcons(player));
        let model = data.ptr(models).expect("the icons' model");
        let root = jobj::load_joint(&mut g.objs, data, data.ptr(model)).expect("a model");
        g.world.set_obj(o, OBJ_JOBJ, Obj::JObj(root));
        g.world.setup_gx_link(o, CodeRef(RENDER_ICONS), 11, 0);
        super::super::gm::vs::add_model_anim(&mut g.objs, data, Some(root), model, 0);
        jobj::req_anim_all(&mut g.objs, Some(root), 0.0);
        g.world.setup_proc(o, CodeRef(PROC_ICONS), 17);
        let pos = g.player_hud_position(i32::from(player));
        jobj::set_translate(&mut g.objs.jobjs, root, pos);
        let indices: [i32; 17] = std::array::from_fn(|k| k as i32);
        let found = super::super::gm::pause::tree_nodes(&g.objs.jobjs, Some(root), &indices);
        let r = &mut g.hud.stock.player[p];
        for (k, j) in found.into_iter().enumerate() {
            match k {
                0..=7 => r.joints[k] = j,
                8 => r.joint_8 = j,
                9 => r.joint_9 = j,
                10 => r.joint_10 = j,
                11 => r.joint_11 = j,
                12 => r.joint_12 = j,
                13 => r.joint_13 = j,
                14 => r.joint_14 = j,
                15 => r.joint_15 = j,
                _ => r.joint_16 = j,
            }
        }
        r.gobj = Some(o);
        let coins = g.player_coins(i32::from(player));
        g.hud.stock.player[p].coins = coins;
        let mut stocks = g.player_stocks(i32::from(player));
        if stocks < 0 {
            stocks = 1;
        }
        g.hud.stock.player[p].stocks = stocks;
        let frame = mem(g.player_stock_icon(i32::from(player)));
        let row = g.hud.stock.player[p].clone();
        let hide =
            |g: &mut Game, j: Option<JObjId>| jobj::set_flags_all(&mut g.objs.jobjs, j, HIDDEN);
        match mode {
            0 => {
                hide(g, row.joint_8);
                if stocks <= 5 {
                    hide(g, row.joint_14);
                    for i in 0..7 {
                        let icon = row.joints[i + 1];
                        let a = if (i as i32) < stocks || i >= 5 {
                            if i >= 5 {
                                hide(g, icon);
                            }
                            0
                        } else {
                            hide(g, icon);
                            10
                        };
                        g.hud.stock_users[p].anim[i] = a;
                        let icon = icon.expect("an icon");
                        jobj::req_anim_all(&mut g.objs, Some(icon), mem(fp::frsp(f64::from(a))));
                        set_icon_frame(&mut g.objs, icon, frame);
                    }
                }
            }
            1 | 2 => {
                if mode == 1 {
                    hide(g, row.joint_8);
                    hide(g, row.joint_14);
                } else {
                    for j in [
                        row.joint_9,
                        row.joint_10,
                        row.joint_11,
                        row.joint_12,
                        row.joint_14,
                    ] {
                        hide(g, j);
                    }
                }
                for i in 0..7 {
                    let icon = row.joints[i + 1];
                    let a = if i == 0 { 0 } else { 10 };
                    g.hud.stock_users[p].anim[i] = a;
                    if i < 5 {
                        let ic = icon.expect("an icon");
                        jobj::req_anim_all(&mut g.objs, Some(ic), mem(fp::frsp(f64::from(a))));
                        set_icon_frame(&mut g.objs, ic, frame);
                        if i != 0 {
                            hide(g, icon);
                        }
                    } else {
                        hide(g, icon);
                    }
                }
            }
            _ => {}
        }
        jobj::anim_all(
            &mut g.objs,
            data,
            &mut crate::game::code::ParticleHooks,
            Some(root),
        );
        let flags = g.vs.state.fighters[p].flags[0];
        if flags & 0x40 != 0 {
            g.color_stock_icons(i32::from(player), [0x08, 0x08, 0x08]);
        } else if flags & 0x80 != 0 {
            g.color_stock_icons(i32::from(player), [0x3C, 0x3C, 0x46]);
        }
        self.stock_proc(o);
    }

    /// The joiners' tally's process, `fn_802FA6C4`: in a single-player match opponents join,
    /// its first frame copies the joiners' costumes and characters (`gm_80169520`,
    /// `gm_80169530`) and makes an icon per joiner up to the costumes' end (-2); otherwise it
    /// frees its icons once.
    #[doc(alias = "fn_802FA6C4")]
    #[doc(alias = "gm_80169520")]
    #[doc(alias = "gm_80169530")]
    pub fn stock_tally_proc(&mut self, _gobj: GObjId) {
        let g = &mut *self.game;
        if g.vs_is_singleplayer() && g.gm.opponents.joining() {
            if g.hud.stock_1774.state != 0 {
                return;
            }
            g.hud.stock_1774.state = 1;
            let (costumes, characters) = (g.gm.opponents.costumes, g.gm.opponents.characters);
            let t = &mut g.hud.stock_1774;
            for k in 0..130 {
                t.icons[k + 1] = None;
                t.costumes[k] = costumes[k];
                t.chars[k] = characters[k];
            }
            for i in 0..130 {
                if let Some(o) = self.game.hud.stock_1774.icons[1 + i].take() {
                    gobj::free(self, o);
                }
                if self.game.hud.stock_1774.costumes[i] == -2 {
                    return;
                }
                let o = self.create_joiner_icon(i);
                self.game.hud.stock_1774.icons[1 + i] = Some(o);
            }
            return;
        }
        if g.hud.stock_1774.state == 1 {
            for j in (0..130).rev() {
                if let Some(o) = self.game.hud.stock_1774.icons[1 + j].take() {
                    gobj::free(self, o);
                }
            }
        }
        self.game.hud.stock_1774.state = 0;
    }

    /// A joiner's icon in the joiners' tally, `ifStock_802F9F48`: the scene's first model off
    /// screen, hidden but its icon joint, on the joiner's character's frame for its costume;
    /// the first runs the tally's placement.
    #[doc(alias = "ifStock_802F9F48")]
    fn create_joiner_icon(&mut self, i: usize) -> GObjId {
        let data = self.data;
        let g = &mut *self.game;
        let o = g.world.create(14, 15, 0);
        let models = g.hud.stock.models.expect("the icons' models");
        let model = data.ptr(models).expect("the tally's model");
        let root = jobj::load_joint(&mut g.objs, data, data.ptr(model)).expect("a model");
        g.world.set_obj(o, OBJ_JOBJ, Obj::JObj(root));
        g.world.setup_gx_link(o, CodeRef(RENDER_JOINERS), 11, 0);
        super::super::gm::vs::add_model_anim(&mut g.objs, data, Some(root), model, 0);
        let icon = super::super::gm::pause::tree_nodes(&g.objs.jobjs, Some(root), &[1])[0]
            .expect("the tally icon's joint");
        if i == 0 {
            g.world.setup_proc(o, CodeRef(PROC_JOINERS_PLACE), 17);
        }
        jobj::set_srt(&mut g.objs.jobjs, root, |j| j.translate.z = 10000.0);
        jobj::set_flags_all(&mut g.objs.jobjs, Some(root), HIDDEN);
        jobj::clear_flags(&mut g.objs.jobjs, Some(icon), HIDDEN);
        jobj::req_anim_all(&mut g.objs, Some(root), 0.0);
        let t = &g.hud.stock_1774;
        let frame = stock_icon_frame(i32::from(t.chars[i]), 0, i32::from(t.costumes[i]));
        set_icon_frame(&mut g.objs, icon, mem(frame));
        jobj::anim_all(&mut g.objs, data, &mut code::ParticleHooks, Some(root));
        o
    }

    /// The joiners' tally's placement, `fn_802F8E08`, the first icon's process: each icon's
    /// costume copied from the list again, a beaten joiner's (-1) off screen, the rest in rows
    /// of five from the top left; at the list's end (-2), the rest off screen (the original's
    /// loop indexes the end's own slot, as `fn_802FA8C0`'s: docs/melee-bugs.md).
    #[doc(alias = "fn_802F8E08")]
    pub fn joiners_place_proc(&mut self, _gobj: GObjId) {
        let g = &mut *self.game;
        let costumes = g.gm.opponents.costumes;
        let mut counter = 0;
        let (mut x, mut y) = (reg(-21.0), reg(11.0));
        for (i, &costume) in costumes.iter().enumerate().take(130) {
            let Some(o) = g.hud.stock_1774.icons[i + 1] else {
                break;
            };
            let Some(Obj::JObj(j)) = g.world.gobj(o).obj else {
                panic!("a tally icon without its model");
            };
            g.hud.stock_1774.costumes[i] = costume;
            match g.hud.stock_1774.costumes[i] {
                -1 => jobj::set_srt(&mut g.objs.jobjs, j, |o| o.translate.z = 10000.0),
                -2 => {
                    for _ in i..130 {
                        if let Some(o) = g.hud.stock_1774.icons[i + 1]
                            && let Some(Obj::JObj(j)) = g.world.gobj(o).obj
                        {
                            jobj::set_srt(&mut g.objs.jobjs, j, |o| o.translate.z = 10000.0);
                        }
                    }
                    return;
                }
                _ => {
                    jobj::set_srt(&mut g.objs.jobjs, j, |o| o.translate.z = 0.0);
                    jobj::set_srt(&mut g.objs.jobjs, j, |o| o.translate.x = mem(x));
                    jobj::set_srt(&mut g.objs.jobjs, j, |o| o.translate.y = mem(y));
                    counter += 1;
                    x = fp::fadds(x, reg(2.45));
                    if counter % 5 == 0 {
                        x = reg(-21.0);
                        y = fp::fsubs(y, reg(2.45));
                    }
                }
            }
        }
    }

    /// The characters-left tally's process, `fn_802FAC34`: with the rules' list (`x58`, All-Star's
    /// rest area), its first frame copies the list and makes an icon per character, in rows of
    /// five from the screen's top left, up to the list's end (-2); without it, it frees its
    /// icons once. The copies take 130 bytes from each 28-byte array, past the list into the
    /// VS scene's state, as the console does (docs/melee-bugs.md).
    #[doc(alias = "fn_802FAC34")]
    pub fn stock_tally_proc_2(&mut self, _gobj: GObjId) {
        if self.game.vs_has_challenger_record() {
            if self.game.hud.stock_1acc.state != 0 {
                return;
            }
            self.game.hud.stock_1acc.state = 1;
            let mem = self.game.left_list_memory();
            let t = &mut self.game.hud.stock_1acc;
            for i in 0..130 {
                t.icons[i] = None;
                t.costumes[i] = mem[0x1C + i];
                t.chars[i] = mem[i];
            }
            for n in 0..130 {
                if let Some(o) = self.game.hud.stock_1acc.icons[n].take() {
                    gobj::free(self, o);
                }
                let t = &self.game.hud.stock_1acc;
                let (ch, b) = (t.chars[n], t.costumes[n]);
                if b == -2 || ch == -2 {
                    return;
                }
                let x = fp::fmadds(reg(2.45), fp::frsp(f64::from(n as i32 % 5)), fp::fneg(21.0));
                let y = fp::fnmsubs(reg(2.45), fp::frsp(f64::from(n as i32 / 5)), 11.0);
                let o = self.create_tally_icon(i32::from(ch), i32::from(b), x, y);
                self.game.hud.stock_1acc.icons[n] = Some(o);
                if n == 0 {
                    self.game.world.setup_proc(o, CodeRef(PROC_TALLY_PLACE), 17);
                }
            }
            return;
        }
        if self.game.hud.stock_1acc.state == 1 {
            for i in (0..130).rev() {
                if let Some(o) = self.game.hud.stock_1acc.icons[i].take() {
                    gobj::free(self, o);
                }
            }
        }
        self.game.hud.stock_1acc.state = 0;
    }

    /// A character's icon in the characters-left tally, `ifStock_802F96D0`: the scene's first
    /// model at (`x`, `y`), hidden but its icon joint, on character `ch`'s frame for `costume`.
    #[doc(alias = "ifStock_802F96D0")]
    fn create_tally_icon(&mut self, ch: i32, costume: i32, x: f64, y: f64) -> GObjId {
        let data = self.data;
        let g = &mut *self.game;
        let o = g.world.create(14, 15, 0);
        let models = g.hud.stock.models.expect("the icons' models");
        let model = data.ptr(models).expect("the tally's model");
        let root = jobj::load_joint(&mut g.objs, data, data.ptr(model)).expect("a model");
        g.world.set_obj(o, OBJ_JOBJ, Obj::JObj(root));
        g.world.setup_gx_link(o, CodeRef(RENDER_TALLY), 11, 0);
        super::super::gm::vs::add_model_anim(&mut g.objs, data, Some(root), model, 0);
        let icon = super::super::gm::pause::tree_nodes(&g.objs.jobjs, Some(root), &[1])[0]
            .expect("the tally icon's joint");
        jobj::set_srt(&mut g.objs.jobjs, root, |j| j.translate.x = mem(x));
        jobj::set_srt(&mut g.objs.jobjs, root, |j| j.translate.y = mem(y));
        jobj::set_flags_all(&mut g.objs.jobjs, Some(root), HIDDEN);
        jobj::clear_flags(&mut g.objs.jobjs, Some(icon), HIDDEN);
        jobj::req_anim_all(&mut g.objs, Some(root), 0.0);
        set_icon_frame(&mut g.objs, icon, mem(stock_icon_frame(ch, 0, costume)));
        jobj::anim_all(&mut g.objs, data, &mut code::ParticleHooks, Some(root));
        o
    }

    /// The characters-left tally's placement, `fn_802FA8C0`, the first icon's process: each
    /// icon's character and byte copied from the list again, a -1's icon off screen, the rest
    /// in rows of five from the top left; at the list's end (-2), the rest off screen (the
    /// original's loop indexes the end's own slot, which has no icon: docs/melee-bugs.md).
    #[doc(alias = "gm_8016A98C")]
    #[doc(alias = "gm_8016A97C")]
    #[doc(alias = "fn_802FA8C0")]
    pub fn tally_place_proc(&mut self, _gobj: GObjId) {
        let mem_ = self.game.left_list_memory();
        let g = &mut *self.game;
        let mut k = 0;
        let (mut x, mut y) = (fp::fneg(21.0), reg(11.0));
        for i in 0..130 {
            let Some(o) = g.hud.stock_1acc.icons[i] else {
                return;
            };
            let Some(Obj::JObj(j)) = g.world.gobj(o).obj else {
                panic!("a tally icon without its model");
            };
            let t = &mut g.hud.stock_1acc;
            t.costumes[i] = mem_[0x1C + i];
            t.chars[i] = mem_[i];
            match t.costumes[i] {
                -1 => jobj::set_srt(&mut g.objs.jobjs, j, |o| o.translate.z = 10000.0),
                -2 => {
                    for _ in i..130 {
                        if let Some(o) = g.hud.stock_1acc.icons[i]
                            && let Some(Obj::JObj(j)) = g.world.gobj(o).obj
                        {
                            jobj::set_srt(&mut g.objs.jobjs, j, |o| o.translate.z = 10000.0);
                        }
                    }
                    return;
                }
                _ => {
                    jobj::set_srt(&mut g.objs.jobjs, j, |o| o.translate.z = 0.0);
                    jobj::set_srt(&mut g.objs.jobjs, j, |o| o.translate.x = mem(x));
                    jobj::set_srt(&mut g.objs.jobjs, j, |o| o.translate.y = mem(y));
                    k += 1;
                    x = fp::fadds(x, reg(2.45));
                    if k % 5 == 0 {
                        x = fp::fneg(21.0);
                        y = fp::fsubs(y, reg(2.45));
                    }
                }
            }
        }
    }

    /// One of the sixteen target icons a rule (`gm_8016B1A8`) shows, `ifStock_802FA118`: the
    /// scene's first model, hidden off screen, its icon joint shown on its texture's frame 57;
    /// the first runs the icons' process.
    #[doc(alias = "ifStock_802FA118")]
    pub fn create_target_icon(&mut self, i: i32) -> GObjId {
        let data = self.data;
        let g = &mut *self.game;
        let o = g.world.create(14, 15, 0);
        let models = g.hud.stock.models.expect("the icons' models");
        let model = data.ptr(models).expect("the targets' model");
        let root = jobj::load_joint(&mut g.objs, data, data.ptr(model)).expect("a model");
        g.world.set_obj(o, OBJ_JOBJ, Obj::JObj(root));
        g.world.setup_gx_link(o, CodeRef(RENDER_TARGETS), 11, 0);
        super::super::gm::vs::add_model_anim(&mut g.objs, data, Some(root), model, 0);
        let icon = super::super::gm::pause::tree_nodes(&g.objs.jobjs, Some(root), &[1])[0]
            .expect("the target icon's joint");
        if i == 0 {
            g.world.setup_proc(o, CodeRef(PROC_TARGETS), 17);
        }
        jobj::set_srt(&mut g.objs.jobjs, root, |j| j.translate.z = 10000.0);
        jobj::set_flags_all(&mut g.objs.jobjs, Some(root), HIDDEN);
        jobj::clear_flags(&mut g.objs.jobjs, Some(icon), HIDDEN);
        jobj::req_anim_all(&mut g.objs, Some(root), 0.0);
        set_icon_frame(&mut g.objs, icon, 57.0);
        jobj::anim_all(&mut g.objs, data, &mut code::ParticleHooks, Some(root));
        o
    }

    /// The target icons' process, `fn_802F916C`: of the stage's targets (`Ground_801C1DE4`),
    /// those left in rows of five from the screen's top left, the rest off screen.
    #[doc(alias = "fn_802F916C")]
    #[doc(alias = "Ground_801C1DE4")]
    pub fn target_icons_proc(&mut self, _gobj: GObjId) {
        let g = &mut *self.game;
        let (left, total) = (
            i32::from(g.stage_info.targets_left()),
            i32::from(g.stage_info.target_count()),
        );
        let mut counter = 0;
        let (mut x, mut y) = (reg(-21.0), reg(11.0));
        for i in 0..16 {
            if i >= total {
                break;
            }
            let o = g.hud.stock_1a8c[i as usize].expect("a target icon");
            let Some(Obj::JObj(j)) = g.world.gobj(o).obj else {
                panic!("a target icon without its model");
            };
            if i >= left {
                jobj::set_srt(&mut g.objs.jobjs, j, |o| o.translate.z = 10000.0);
            } else {
                jobj::set_srt(&mut g.objs.jobjs, j, |o| o.translate.z = 0.0);
                jobj::set_srt(&mut g.objs.jobjs, j, |o| o.translate.x = mem(x));
                jobj::set_srt(&mut g.objs.jobjs, j, |o| o.translate.y = mem(y));
                counter += 1;
                x = fp::fadds(x, reg(2.45));
                if counter % 5 == 0 {
                    x = reg(-21.0);
                    y = fp::fsubs(y, reg(2.45));
                }
            }
        }
    }

    /// The icons' models from `IfAll.dat`'s `Stc_scemdls`, the tallies' processes, and the
    /// single-player icons none of a VS match needs, `ifStock_802FAEC4`.
    #[doc(alias = "ifStock_802FAEC4")]
    pub fn load_stock_icons(&mut self) {
        let data = self.data;
        let a = self.game.hud.archive.expect("IfAll.dat");
        let g = &mut *self.game;
        g.hud.stock = Default::default();
        g.hud.stock_1acc = Default::default();
        g.hud.stock_1a8c = [None; 16];
        g.hud.stock_1774 = Default::default();
        let at = data
            .get(a)
            .public("Stc_scemdls")
            .expect("IfAll.dat's Stc_scemdls");
        let models = DataRef {
            archive: a,
            offset: at,
        };
        g.hud.stock.models = Some(models);
        g.hud.stock.counter_model = data.ptr(models.at(4));
        g.hud.stock_1acc.unread_108 = None;
        g.hud.stock_1acc.state = 0;
        let o = g.world.create(14, 15, 0);
        g.world.setup_proc(o, CodeRef(PROC_TALLY_2), 17);
        g.hud.stock_1acc.unread_108 = Some(o);
        if !g.gm.opponents.counted() {
            g.hud.stock_1774.icons[0] = None;
            g.hud.stock_1774.state = 0;
            let o = g.world.create(14, 15, 0);
            g.world.setup_proc(o, CodeRef(PROC_TALLY), 17);
            g.hud.stock_1774.icons[0] = Some(o);
        } else if g.gm.opponents.joining() {
            g.hud.stock_1774.crowd_count = -1;
            self.create_counter(true);
        }
        for i in 0..16 {
            self.game.hud.stock_1a8c[i] = None;
            if self.game.vs_target_test() {
                let o = self.create_target_icon(i as i32);
                self.game.hud.stock_1a8c[i] = Some(o);
            }
        }
        if super::super::gm::multi_man::is_multi_man(self.game.game_mode) {
            self.create_counter(false);
        }
    }

    /// The counter, the Multi-Man one (the inline `ifStock_CreateStockGObjs`'s last part) or
    /// a crowd's (`ifStock_802FA5BC`, with its process when `proc`): the scene's second model
    /// on render link 11, at its frame 10, its six joints kept.
    #[doc(alias = "ifStock_802FA5BC")]
    fn create_counter(&mut self, proc: bool) {
        let data = self.data;
        let g = &mut *self.game;
        let o = g.world.create(14, 15, 0);
        let model = g.hud.stock.counter_model.expect("the counter's model");
        let root = jobj::load_joint(&mut g.objs, data, data.ptr(model)).expect("a model");
        g.world.set_obj(o, OBJ_JOBJ, Obj::JObj(root));
        g.world.setup_gx_link(o, CodeRef(RENDER_COUNTER), 11, 0);
        if proc {
            g.world.setup_proc(o, CodeRef(PROC_COUNTER), 17);
        }
        super::super::gm::vs::add_model_anim(&mut g.objs, data, Some(root), model, 0);
        jobj::req_anim_all(&mut g.objs, Some(root), 10.0);
        jobj::anim_all(&mut g.objs, data, &mut code::ParticleHooks, Some(root));
        g.hud.stock.gobj = Some(o);
        let [j0, j1, ja, jb, jc, jd] =
            super::super::gm::pause::tree_nodes(&g.objs.jobjs, Some(root), &[0, 1, 2, 3, 4, 5]);
        let s = &mut g.hud.stock;
        s.jobj = j0;
        s.jobj_1 = StockJObj(j1);
        s.jobj_a = ja;
        s.jobj_b = jb;
        s.jobj_c = jc;
        s.jobj_d = jd;
    }

    /// The Multi-Man counter at `n` (at most 9999), `ifStock_802FA2D0`: the counter's
    /// model at frame 10 and each digit's joint on its digit's frame, the leading ones left.
    #[doc(alias = "ifStock_802FA2D0")]
    pub fn set_multi_man_counter(&mut self, n: i32) {
        let n = n.clamp(0, 9999);
        let data = self.data;
        let g = &mut *self.game;
        let s = &g.hud.stock;
        let (root, a, b, c, d) = (s.jobj, s.jobj_a, s.jobj_b, s.jobj_c, s.jobj_d);
        jobj::req_anim_all(&mut g.objs, root, 10.0);
        let mut req = |j: Option<JObjId>, v: i32| jobj::req_anim_all(&mut g.objs, j, v as f32);
        if n >= 1000 {
            req(a, n % 10);
            req(b, (n / 10) % 10);
            req(c, (n / 100) % 10);
            req(d, n / 1000);
        } else if n >= 100 {
            req(b, n % 10);
            req(c, (n / 10) % 10);
            req(d, n / 100);
        } else if n >= 10 {
            req(c, n % 10);
            req(d, n / 10);
        } else {
            req(d, n);
        }
        jobj::anim_all(&mut g.objs, data, &mut code::ParticleHooks, root);
    }

    /// The crowd's counter's process, `fn_802F8DB0`: the counter set again when the crowd's
    /// count (`gm_801694A0`) changes.
    #[doc(alias = "fn_802F8DB0")]
    pub fn crowd_counter_proc(&mut self, _gobj: GObjId) {
        let x = self.game.opponents_count();
        if x != self.game.hud.stock_1774.crowd_count {
            self.set_multi_man_counter(x);
        }
        self.game.hud.stock_1774.crowd_count = x;
    }

    /// Frees the single-player tally's icons, `ifStock_802FB390`.
    #[doc(alias = "ifStock_802FB390")]
    pub fn free_stock_tally(&mut self) {
        if let Some(o) = self.game.hud.stock_1774.icons[0].take() {
            gobj::free(self, o);
        }
        for i in (0..130).rev() {
            if let Some(o) = self.game.hud.stock_1774.icons[i + 1].take() {
                gobj::free(self, o);
            }
        }
    }

    /// `ifStock_802FB41C`.
    #[doc(alias = "ifStock_802FB41C")]
    pub fn free_stock_bonus_icons(&mut self) {
        for i in 0..16 {
            if let Some(o) = self.game.hud.stock_1a8c[i].take() {
                gobj::free(self, o);
            }
        }
    }

    /// `ifStock_802FB484`.
    #[doc(alias = "ifStock_802FB484")]
    pub fn free_stock_tally_2(&mut self) {
        for i in 0..16 {
            if let Some(o) = self.game.hud.stock_1acc.icons[i].take() {
                gobj::free(self, o);
            }
        }
    }

    /// Frees a player's icons, `ifStock_802FB650`.
    #[doc(alias = "ifStock_802FB650")]
    pub fn free_stock_icons(&mut self, player: i32) {
        if let Some(o) = self.game.hud.stock.player[player as usize].gobj {
            gobj::free(self, o);
        }
        self.game.hud.stock.player[player as usize] = Default::default();
    }

    /// Clears the second flag of a player's icons' processes, `ifStock_802FB6AC`.
    #[doc(alias = "ifStock_802FB6AC")]
    pub fn stock_icons_flags(&mut self, player: i32) {
        if let Some(o) = self.game.hud.stock.player[player as usize].gobj {
            self.game.world.clear_flags_2(o);
        }
    }
}

/// The type of the icons' user data, for checks.
pub type StockUser = StockUserData;
