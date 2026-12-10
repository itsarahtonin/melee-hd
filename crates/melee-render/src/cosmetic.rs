//! Slippi's two optional cosmetic codes, done in the presentation (docs/milestone-7.md, task 23
//! and design call 9): the simulation runs as ever and only what's drawn changes, so neither
//! can reach gameplay, and neither goes into a `.slp`'s code list.
//!
//! **No screen shake.** Slippi's "Disable Screen Shake" makes `Camera_RequestQuake` return at
//! once: no quake starts, so the camera's translation (`Camera_ApplyQuake`) stays zero. Here the
//! quake runs in the simulation (its model, counters, log and translation are state) and the
//! drawn camera leaves its displacement out: `Camera_8002AF68` shook the game camera's CObj by
//! adding the translation to its eye and interest (the eye then kept above the stage's floor),
//! and [`Unshake`] takes that back out of the views the display pass recorded. The views the
//! pass derived from the camera's (an instance joint's, an app-SRT's, the lights') follow.
//!
//! The players' tags (P1 to P4 over the fighters and the names above them) are placed in
//! logic, not drawn through the game camera: a tag's process (`fn_802FCC44`) puts its marker
//! and name at the fighter's screen position through the game camera's CObj as the last
//! display pass left it, shaken by that pass's quake translation. So their shake is the pass
//! before's: [`PassCameras`] keeps the game camera of the passes the frame builder drew, and
//! [`tag_shift`] is how far the still camera of the pass before would have put a tag.
//!
//! **PAL stock icons.** `External/PAL/Core/PAL Stock Icons.asm` (slippi-ssbm-asm), injected at
//! 0x802F9A3C in `ifStock_802F98E8` just after `HSD_JObjSetTranslate` placed a player's row of
//! stock icons at its HUD position, sets the row's root joint's x and y scale to 0.85 and its
//! translate's y to -21, as the PAL version's HUD has them. Nothing animates the root's scale or
//! translate afterwards, so the row keeps them: [`pal_stock_row`] draws the row's joints as the
//! moved and scaled root would place them. A stolen stock's flight (`ifStock_802F7EFC`) is
//! placed relative to the root's translate at both ends, so its icons follow the root too.

use melee_data::archive::Archives;
use melee_sim::game::camera;
use melee_sim::game::state::{Game, Obj, UserData};
use melee_sim::hsd::cobj::{self, CObjId};
use melee_sim::hsd::display::CameraView;
use melee_sim::hsd::gobj::GObjId;
use melee_sim::mtx::{Mtx34, Mtx44};
use melee_sim::vec::Vec3;

/// The PAL row's scale and height (`PAL Stock Icons.asm`'s floats).
pub const PAL_STOCK_SCALE: f32 = 0.85;
pub const PAL_STOCK_Y: f32 = -21.0;

/// What leaving the quake's displacement out changes of one camera's views: the view the pass
/// recorded (`V`) becomes `V · world`, and a matrix derived from it (`V · M`) becomes
/// `view · V · M`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Unshake {
    /// In world space: the shaken camera's points moved to where the still camera sees them.
    pub world: Mtx34,
    /// The same in the shaken camera's view space (`V · world · V⁻¹`).
    pub view: Mtx34,
}

/// Computes the unshaken game camera `(eye, interest, floor_raised)` from its shaken CObj eye
/// and interest (`Camera_8002AF68` adds the quake translation in x/y and then clamps the eye
/// above the stage floor).
fn still_pose(game: &Game, eye_s: Vec3, int_s: Vec3) -> (Vec3, Vec3, Vec3, bool) {
    let (pos, int) = (game.camera.position(), game.camera.interest());
    let d = Vec3::new(int_s.x - int.x, int_s.y - int.y, 0.0);
    let unshaken_y = pos.y + d.y;
    let raised = eye_s.y - unshaken_y > 1e-3 * unshaken_y.abs().max(1.0);
    let eye_u = if raised {
        // The floor held the shaken eye up (`eye_floor`): the still eye is the transform's,
        // held up as far.
        Vec3::new(pos.x, pos.y.max(eye_s.y), pos.z)
    } else {
        Vec3::new(eye_s.x - d.x, eye_s.y - d.y, eye_s.z)
    };
    (eye_u, int, d, raised)
}

impl Unshake {
    /// What camera `c`'s view `v` (as the display pass recorded it) loses without the quake:
    /// none for a camera other than the game camera, in a mode `Camera_8002A4AC` doesn't aim
    /// (the pause camera's view is unshaken), or while the camera isn't shaking.
    ///
    /// The shake is read off the CObj: its interest is the transform's shaken (`aimed` adds
    /// the translation in x and y), its eye too unless the stage's floor raised it. A raised
    /// eye's view is built again from the still eye and interest, its up taken from the shaken
    /// view's (the game camera has no roll).
    pub fn of(game: &Game, c: CObjId, v: &Mtx34) -> Option<Unshake> {
        if crate::blend::game_camera(game) != Some(c) {
            return None;
        }
        let mode = game.camera.mode();
        if mode != camera::STANDARD && mode != camera::FIXED && mode != camera::FREE {
            return None;
        }
        let o = game.objs.cobjs.pool.get(c.0)?;
        let wobj = |w: Option<melee_sim::hsd::wobj::WObjId>| {
            let w = w?;
            game.objs.wobjs.get(w.0).map(|w| w.pos)
        };
        let (eye_s, int_s) = (wobj(o.eyepos)?, wobj(o.interest)?);
        let (eye_u, int, d, raised) = still_pose(game, eye_s, int_s);
        if d.x == 0.0 && d.y == 0.0 {
            return None;
        }
        if !raised {
            let world = Mtx34::translation(d.x, d.y, 0.0);
            let r = v.rotate(d);
            return Some(Unshake {
                world,
                view: Mtx34::translation(r.x, r.y, r.z),
            });
        }
        let up = Vec3::new(v.m[1][0], v.m[1][1], v.m[1][2]);
        let still = Mtx34::look_at(eye_u, up, int);
        let inv = v.inverse()?;
        Some(Unshake {
            world: inv.concat(&still),
            view: still.concat(&inv),
        })
    }

    /// The shift taking `recorded` to `drawn`: `recorded · world = drawn`, and
    /// `view · (recorded · M) = drawn · M`.
    pub fn between(recorded: &Mtx34, drawn: &Mtx34) -> Option<Unshake> {
        let inv = recorded.inverse()?;
        Some(Unshake {
            world: inv.concat(drawn),
            view: drawn.concat(&inv),
        })
    }

    /// Camera view `v` without the shake.
    pub fn camera(&self, v: &Mtx34) -> Mtx34 {
        v.concat(&self.world)
    }

    /// A matrix the pass derived from the shaken view (`V · M`), without the shake.
    pub fn derived(&self, m: &Mtx34) -> Mtx34 {
        self.view.concat(m)
    }
}

/// Melee's own per-tick camera easing rates (`cm_803BCCA0` in `melee-sim::game::camera`):
/// `Camera_80029C88` eye follow (`PARAMS[15]`), `Camera_80029AAC` fast interest follow
/// (`PARAMS[12]`), and `Camera_Update` FOV follow (`PARAMS[17]`).
pub const ROLLBACK_EYE_FOLLOW: f32 = 0.15;
pub const ROLLBACK_INTEREST_FOLLOW: f32 = 0.10;
pub const ROLLBACK_FOV_FOLLOW: f32 = 0.10;

/// Thresholds below which a rollback camera delta settles cleanly to exact zero (sub-pixel at
/// Melee's ~300-unit camera depth).
const ROLLBACK_SETTLE_POS: f32 = 0.05;
const ROLLBACK_SETTLE_FOV: f32 = 0.02;

/// Hard-cut guards: jumps larger than this (such as a scene cut or teleport) snap immediately
/// instead of panning across the stage.
const ROLLBACK_MAX_JUMP_DIST: f32 = 250.0;
const ROLLBACK_MAX_JUMP_FOV: f32 = 30.0;

#[derive(Clone, Copy, Debug, PartialEq)]
struct CameraPose {
    cobj: CObjId,
    eye: Vec3,
    interest: Vec3,
    fov: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ActiveRollbackEase {
    cobj: CObjId,
    last_pass: u32,
    delta_eye: Vec3,
    delta_interest: Vec3,
    delta_fov: f32,
}

/// Presentation-only camera smoothing after a rollback: keeps the rendered game camera moving
/// toward the corrected authoritative pose using Melee's own per-tick easing rates instead of
/// snapping in a single frame. Strictly read-only on `Game`: simulation state is untouched.
#[derive(Clone, Copy, Debug, Default)]
pub struct RollbackCamera {
    last_drawn: Option<CameraPose>,
    pending: bool,
    active: Option<ActiveRollbackEase>,
}

fn vec3_len(v: Vec3) -> f32 {
    (v.x * v.x + v.y * v.y + v.z * v.z).sqrt()
}

fn vec3_sub(a: Vec3, b: Vec3) -> Vec3 {
    Vec3::new(a.x - b.x, a.y - b.y, a.z - b.z)
}

fn vec3_add(a: Vec3, b: Vec3) -> Vec3 {
    Vec3::new(a.x + b.x, a.y + b.y, a.z + b.z)
}

fn vec3_scale(v: Vec3, s: f32) -> Vec3 {
    Vec3::new(v.x * s, v.y * s, v.z * s)
}

fn settled(de: Vec3, di: Vec3, df: f32) -> bool {
    vec3_len(de) <= ROLLBACK_SETTLE_POS
        && vec3_len(di) <= ROLLBACK_SETTLE_POS
        && df.abs() <= ROLLBACK_SETTLE_FOV
}

impl RollbackCamera {
    /// Arms smoothing for the next game camera draw after a rollback restored and re-simulated
    /// ticks. If the corrected camera matches the pre-rollback displayed pose, the next draw
    /// settles immediately as a zero-overhead no-op.
    pub fn on_rollback(&mut self) {
        if self.last_drawn.is_some() {
            self.pending = true;
        }
    }

    /// Clears all remembered camera poses and active easing (e.g. on session reset).
    pub fn reset(&mut self) {
        self.last_drawn = None;
        self.pending = false;
        self.active = None;
    }

    /// Whether a rollback camera transition is armed or currently easing.
    pub fn is_active(&self) -> bool {
        self.pending || self.active.is_some()
    }

    /// The last presented game camera `(eye, interest, fov)`, if any.
    pub fn last_drawn(&self) -> Option<(Vec3, Vec3, f32)> {
        self.last_drawn.map(|p| (p.eye, p.interest, p.fov))
    }

    /// Updates rollback smoothing for camera `c` and returns `(shift_from_recorded, drawn_fov)`
    /// while easing is active; returns `None` on non-game cameras or when settled so the
    /// normal path stays bit-exact.
    pub fn apply(
        &mut self,
        game: &Game,
        c: CObjId,
        recorded: &CameraView,
        unshake: Option<Unshake>,
    ) -> Option<(Unshake, Option<f32>)> {
        if crate::blend::game_camera(game) != Some(c) {
            return None;
        }
        let mode = game.camera.mode();
        if (mode != camera::STANDARD && mode != camera::FIXED && mode != camera::FREE)
            || recorded.projection_type != cobj::PERSPECTIVE
        {
            self.reset();
            return None;
        }
        let o = game.objs.cobjs.pool.get(c.0)?;
        let wobj = |w: Option<melee_sim::hsd::wobj::WObjId>| {
            let w = w?;
            game.objs.wobjs.get(w.0).map(|w| w.pos)
        };
        let (eye_s, int_s) = (wobj(o.eyepos)?, wobj(o.interest)?);
        let (target_eye, target_interest) = if unshake.is_some() {
            let (eye_u, int, _, _) = still_pose(game, eye_s, int_s);
            (eye_u, int)
        } else {
            (eye_s, int_s)
        };
        // The game camera in Standard/Fixed/Free modes has no roll (`Camera_8002AF68` uses
        // world +Y), so rebuilding the view with `NO_UP_VECTOR` keeps the horizon level.
        let target_up = cobj::NO_UP_VECTOR;
        let target_fov = recorded.projection[0];
        let pass = game.scene.frames_drawn;

        if self.pending {
            self.pending = false;
            self.active = self.last_drawn.and_then(|prev| {
                if prev.cobj != c {
                    return None;
                }
                let de = vec3_sub(prev.eye, target_eye);
                let di = vec3_sub(prev.interest, target_interest);
                let df = prev.fov - target_fov;
                if vec3_len(de) > ROLLBACK_MAX_JUMP_DIST
                    || vec3_len(di) > ROLLBACK_MAX_JUMP_DIST
                    || df.abs() > ROLLBACK_MAX_JUMP_FOV
                    || settled(de, di, df)
                {
                    return None;
                }
                // Advance one Melee easing tick immediately so the first post-rollback frame
                // begins gliding smoothly toward the corrected pose rather than stalling.
                let de = vec3_scale(de, 1.0 - ROLLBACK_EYE_FOLLOW);
                let di = vec3_scale(di, 1.0 - ROLLBACK_INTEREST_FOLLOW);
                let df = df * (1.0 - ROLLBACK_FOV_FOLLOW);
                if settled(de, di, df) {
                    return None;
                }
                Some(ActiveRollbackEase {
                    cobj: c,
                    last_pass: pass,
                    delta_eye: de,
                    delta_interest: di,
                    delta_fov: df,
                })
            });
        } else if let Some(ease) = &mut self.active {
            if ease.cobj != c || pass < ease.last_pass {
                self.active = None;
            } else if pass > ease.last_pass {
                let dt = (pass - ease.last_pass).min(16) as i32;
                ease.delta_eye = vec3_scale(ease.delta_eye, (1.0 - ROLLBACK_EYE_FOLLOW).powi(dt));
                ease.delta_interest = vec3_scale(
                    ease.delta_interest,
                    (1.0 - ROLLBACK_INTEREST_FOLLOW).powi(dt),
                );
                ease.delta_fov *= (1.0 - ROLLBACK_FOV_FOLLOW).powi(dt);
                ease.last_pass = pass;
                if settled(ease.delta_eye, ease.delta_interest, ease.delta_fov) {
                    self.active = None;
                }
            }
        }

        if let Some(ease) = self.active {
            let drawn_eye = vec3_add(target_eye, ease.delta_eye);
            let drawn_interest = vec3_add(target_interest, ease.delta_interest);
            let drawn_fov = (target_fov + ease.delta_fov).clamp(5.0, 120.0);
            if vec3_len(vec3_sub(drawn_eye, drawn_interest)) >= 1.0 {
                let drawn_view = Mtx34::look_at(drawn_eye, target_up, drawn_interest);
                if let Some(shift) = Unshake::between(&recorded.view_mtx, &drawn_view) {
                    self.last_drawn = Some(CameraPose {
                        cobj: c,
                        eye: drawn_eye,
                        interest: drawn_interest,
                        fov: drawn_fov,
                    });
                    let fov = (ease.delta_fov.abs() > 1e-4).then_some(drawn_fov);
                    return Some((shift, fov));
                }
            }
            self.active = None;
        }

        self.last_drawn = Some(CameraPose {
            cobj: c,
            eye: target_eye,
            interest: target_interest,
            fov: target_fov,
        });
        None
    }

    /// Records the camera pose actually presented on screen after high-refresh blending, so a
    /// subsequent rollback arriving mid-tick eases seamlessly from the visible pose rather than
    /// snapping to tick B's unblended pose.
    pub fn record_rendered(&mut self, c: CObjId, view: &CameraView) {
        let Some(prev) = &mut self.last_drawn else {
            return;
        };
        if prev.cobj != c || view.projection_type != cobj::PERSPECTIVE {
            return;
        }
        let m = &view.view_mtx.m;
        let eye = Vec3::new(
            -(m[0][0] * m[0][3] + m[1][0] * m[1][3] + m[2][0] * m[2][3]),
            -(m[0][1] * m[0][3] + m[1][1] * m[1][3] + m[2][1] * m[2][3]),
            -(m[0][2] * m[0][3] + m[1][2] * m[1][3] + m[2][2] * m[2][3]),
        );
        let forward = Vec3::new(-m[2][0], -m[2][1], -m[2][2]);
        let dist = vec3_len(vec3_sub(prev.eye, prev.interest)).max(1.0);
        prev.eye = eye;
        prev.interest = vec3_add(eye, vec3_scale(forward, dist));
        prev.fov = view.projection[0];
    }
}

/// The game camera as a display pass left its CObj, which the next tick's logic reads.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PassCamera {
    /// The pass: the scene's screen passes counted after it (`SceneLoop::frames_drawn`).
    pub pass: u32,
    pub cobj: CObjId,
    /// Allocation generation of `cobj` when this pass drew, so a reallocated camera slot never
    /// reuses presentation adjustments from a prior camera.
    pub alloc_gen: u16,
    /// The view the pass recorded, shaken.
    pub view: CameraView,
    /// Its view shift ([`Unshake::of`] and/or [`RollbackCamera::apply`]).
    pub unshake: Option<Unshake>,
    /// Drawn perspective FOV when rollback smoothing adjusted it.
    pub drawn_fov: Option<f32>,
}

/// The game camera of the last three display passes the frame builder drew, for the players'
/// tags, which the tick after a pass placed through it. A frame draws its own pass's camera
/// before or after the tags, so the passes before stay beside it (three cover Interpolate's A,
/// whose tags were placed through pass N-2, as well as B's pass N-1 and Extrapolate's pass N).
#[derive(Clone, Copy, Debug, Default)]
pub struct PassCameras {
    kept: [Option<PassCamera>; 3],
}

impl PassCameras {
    /// Keeps camera `c`'s `view`, as the display pass `game` was left by recorded it, and its
    /// shift (`unshake` / rollback smoothing), if it's the game camera. A pass drawn again
    /// (frames between two ticks) replaces its own.
    pub fn keep(
        &mut self,
        game: &Game,
        c: CObjId,
        view: &CameraView,
        unshake: Option<Unshake>,
        drawn_fov: Option<f32>,
    ) {
        if crate::blend::game_camera(game) != Some(c) {
            return;
        }
        let pass = game.scene.frames_drawn;
        let alloc_gen = game.objs.cobjs.pool.alloc_gen(c.0);
        let kept = Some(PassCamera {
            pass,
            cobj: c,
            alloc_gen,
            view: *view,
            unshake,
            drawn_fov,
        });
        if self.kept[2].is_some_and(|k| k.pass == pass) {
            self.kept[2] = kept;
        } else {
            self.kept = [self.kept[1], self.kept[2], kept];
        }
    }

    /// Whether any kept pass within two frames of `game`'s current pass had a shifted game
    /// camera (screen shake removed or rollback smoothing active; covering Interpolate's pass
    /// N-2, B's pass N-1, and Extrapolate's pass N).
    pub fn any_shaking(&self, game: &Game) -> bool {
        let pass = game.scene.frames_drawn;
        self.kept.iter().flatten().any(|k| {
            (k.unshake.is_some() || k.drawn_fov.is_some()) && pass.wrapping_sub(k.pass) <= 2
        })
    }

    /// The game camera as the display pass before `game`'s left it: what this tick's logic
    /// placed the tags through. None when that pass wasn't drawn (a frame skipped, the first
    /// of a scene, or no screen shake just turned on).
    pub fn before(&self, game: &Game) -> Option<&PassCamera> {
        let pass = game.scene.frames_drawn.checked_sub(1)?;
        let c = crate::blend::game_camera(game)?;
        let alloc_gen = game.objs.cobjs.pool.alloc_gen(c.0);
        self.for_pass(pass, c, alloc_gen)
    }

    /// The kept game camera record for display pass `pass`, camera `c`, and allocation generation
    /// `alloc_gen`, if present.
    pub fn for_pass(&self, pass: u32, c: CObjId, alloc_gen: u16) -> Option<&PassCamera> {
        self.kept
            .iter()
            .flatten()
            .find(|k| k.pass == pass && k.cobj == c && k.alloc_gen == alloc_gen)
    }
}

/// How far presentation camera adjustments (no screen shake or rollback camera smoothing) move
/// a player's tag, in the game's screen (640 by 480, y down): from where the tag's process
/// (`fn_802FCC44`) put it through the recorded camera of the pass before, `before`, to where
/// that pass's drawn camera would have. None if that camera wasn't shifted or the slot has no
/// fighter.
///
/// Both places are of the point the process projected ([`tag_point`]) through the pass
/// before's view, recorded and drawn ([`screen`]).
pub fn tag_shift(game: &Game, data: &Archives, before: &PassCamera, slot: u8) -> Option<[f32; 2]> {
    let u = before.unshake?;
    let p = tag_point(game, data, slot)?;
    let v = &before.view;
    let shaken = screen(v, &v.view_mtx, p)?;
    let mut drawn = *v;
    if let Some(fov) = before.drawn_fov {
        drawn.projection[0] = fov;
    }
    let still = screen(&drawn, &u.camera(&v.view_mtx), p)?;
    Some([still[0] - shaken[0], still[1] - shaken[1]])
}

/// The point a player's tag was placed over: its fighter's position raised to the name tag's
/// height (`ftLib_GetNameTagHeight`), less 2.5 (`fn_802FCC44`). The process reads the player's
/// position (`Player_LoadPlayerCoords`) before the fighter moves in the tick: where the
/// fighter's tick started (`prev_pos`). None without a fighter.
pub fn tag_point(game: &Game, data: &Archives, slot: u8) -> Option<Vec3> {
    let s = i32::from(slot);
    let f = game.fighter(game.player(s).entity(0)?);
    let h = if f.invisible {
        data.f32(data.ptr(f.ft_data?)?.at(0xFC))
    } else {
        f.co_attrs.name_tag_height
    };
    let mut p = f.prev_pos;
    p.y = p.y + h - 2.5;
    Some(p)
}

/// Where camera `v`, its view matrix `m`, puts world point `p` on the screen (x right, y
/// down), as `lbVector_WorldToScreen` does; perspective cameras only.
pub fn screen(v: &CameraView, m: &Mtx34, p: Vec3) -> Option<[f32; 2]> {
    if v.projection_type != cobj::PERSPECTIVE {
        return None;
    }
    let [fov, aspect, ..] = v.projection;
    let k = Mtx44::perspective(fov, aspect, v.near, v.far).m;
    let pm = [0.0, k[0][0], k[0][2], k[1][1], k[1][2], k[2][2], k[2][3]];
    let w = v.viewport;
    let vp = [w[0], w[2], w[1] - w[0], w[3] - w[2], 0.0, 1.0];
    // A point behind the near plane is moved onto it along the view's depth.
    let r = &m.m[2];
    let depth = r[0] * p.x + r[1] * p.y + r[2] * p.z + r[3];
    let mut p = p;
    if depth > -0.01 {
        let f = -depth - 0.01;
        p = Vec3::new(p.x + r[0] * f, p.y + r[1] * f, p.z + r[2] * f);
    }
    let at = [p.x, p.y, p.z].map(f64::from);
    let s = melee_sim::lb::screen::gx_project(at, m, &pm, &vp);
    Some([s.x, s.y])
}

/// For a player's tag (`NameTag_Create`'s GObj), the matrix no screen shake draws its joints
/// through in the tags' camera's space ([`tag_shift`]; the marker's root is at the screen
/// position's x and minus its y). None for any other GObj, or a still tag.
pub fn tag_fix(game: &Game, data: &Archives, passes: &PassCameras, g: GObjId) -> Option<Mtx34> {
    let Some(UserData::NameTagSlot(slot)) = game.world.gobjs.get(g.0)?.user_data else {
        return None;
    };
    let [dx, dy] = tag_shift(game, data, passes.before(game)?, slot)?;
    Some(Mtx34::translation(dx, -dy, 0.0))
}

/// Where each shown tag's name is anchored (its process's `HSD_SisLib_803A746C`: the tag's
/// screen position, 56 higher) and how far no screen shake moves it; empty for the slots
/// whose tags show nothing or are still.
pub fn name_shifts(
    game: &Game,
    data: &Archives,
    passes: &PassCameras,
) -> [Option<([f32; 2], [f32; 2])>; 6] {
    let mut out = [None; 6];
    let Some(before) = passes.before(game) else {
        return out;
    };
    let world = &game.world;
    let mut next = world.first_in(TAGS_P_LINK);
    while let Some(g) = next {
        let w = world.gobj(g);
        next = w.next;
        let (Some(UserData::NameTagSlot(slot)), Some(Obj::JObj(j))) = (w.user_data, w.obj) else {
            continue;
        };
        let Some(root) = game.objs.jobjs.pool.get(j.raw()) else {
            continue;
        };
        let child = root.child.and_then(|c| game.objs.jobjs.pool.get(c.raw()));
        if child.is_none_or(|c| c.flags & melee_sim::game::hud::HIDDEN != 0) {
            continue;
        }
        let at = [root.translate.x, -root.translate.y - 56.0];
        if let Some(o) = out.get_mut(usize::from(slot)) {
            *o = tag_shift(game, data, before, slot).map(|d| (at, d));
        }
    }
    out
}

/// The process link the tags' GObjs and their camera's are made on (`un_802FD4C8`,
/// `NameTag_Create`).
const TAGS_P_LINK: u8 = 15;

/// Whether camera `c` is the tags' camera (its GObj's render callback is `fn_802FCAC4`), which
/// draws the markers and the names' text.
pub fn is_tags_camera(game: &Game, c: CObjId) -> bool {
    use melee_sim::game::handles::CodeRef;
    let world = &game.world;
    let mut next = world.first_in(TAGS_P_LINK);
    while let Some(g) = next {
        let o = world.gobj(g);
        if o.obj == Some(Obj::CObj(c)) {
            return o.render == Some(CodeRef(melee_sim::game::hud::nametag::CAMERA_RENDER));
        }
        next = o.next;
    }
    false
}

/// The shift of the name nearest a glyph whose quad is `rect` (left, top, right, bottom;
/// [`name_shifts`]): the names don't say which glyph is whose, and they're centered on their anchors, so each
/// glyph goes with the anchor nearest its top edge's middle. Two names overlapping share
/// one shift as near as two fighters' depths are, a fraction of a pixel apart.
pub fn name_shift(shifts: &[Option<([f32; 2], [f32; 2])>; 6], rect: [f32; 4]) -> [f32; 2] {
    let (x, y) = ((rect[0] + rect[2]) * 0.5, rect[1]);
    shifts
        .iter()
        .flatten()
        .min_by(|a, b| {
            let d = |(at, _): &([f32; 2], [f32; 2])| (at[0] - x).abs() + (at[1] - y).abs();
            d(a).total_cmp(&d(b))
        })
        .map_or([0.0, 0.0], |(_, d)| *d)
}

/// For a player's row of stock icons (`ifStock_802F98E8`'s GObj), what PAL stock icons does to
/// it, as a matrix in the HUD's world space each of the row's joints is drawn through: the
/// root's own world matrix taken to one with its x and y scaled to [`PAL_STOCK_SCALE`] and its
/// translate's y at [`PAL_STOCK_Y`], so every joint under it moves and scales with it. None for
/// any other GObj.
pub fn pal_stock_row(game: &Game, g: GObjId) -> Option<Mtx34> {
    if game.world.gobjs.is_free(g.0) {
        return None;
    }
    let o = game.world.gobjs.get(g.0)?;
    if !matches!(o.user_data, Some(UserData::StockIcons(_))) {
        return None;
    }
    let Some(Obj::JObj(root)) = o.obj else {
        return None;
    };
    let j = game.objs.jobjs.pool.get(root.raw())?;
    if j.parent.is_some() || j.scale.x == 0.0 || j.scale.y == 0.0 {
        return None;
    }
    // A root's world matrix is T·R·S: its scale is in its columns, its translate the fourth.
    let m = j.mtx;
    let mut pal = m;
    let (kx, ky) = (PAL_STOCK_SCALE / j.scale.x, PAL_STOCK_SCALE / j.scale.y);
    for row in &mut pal.m {
        row[0] *= kx;
        row[1] *= ky;
    }
    pal.m[1][3] = PAL_STOCK_Y;
    Some(pal.concat(&m.inverse()?))
}

/// Whether the active stage uses Final Destination's cycling background (`StKind::Last`,
/// `ClassicLast`, or `Event50`).
pub fn is_final_destination_stage(game: &Game) -> bool {
    use melee_sim::game::gr::StKind;
    let k = game.gr.stage_kind();
    k == StKind::Last || k == StKind::ClassicLast || k == StKind::Event50
}

/// Whether `g` is one of Final Destination's six cycling background pieces (`map_id 4..=9`,
/// leaving the playable platform and stage base `map_id 0..=3` untouched). Used by the
/// presentation-only `freeze_fd_background` toggle so simulation and RNG stay bit-identical.
pub fn is_fd_background_gobj(game: &Game, g: GObjId) -> bool {
    if !is_final_destination_stage(game) || game.world.gobjs.is_free(g.0) {
        return false;
    }
    let Some(UserData::Ground(gr)) = game.world.gobjs.get(g.0).and_then(|o| o.user_data) else {
        return false;
    };
    game.grounds
        .get(gr.0)
        .is_some_and(|gp| (4..=9).contains(&gp.map_id))
}

/// Center-aligns a two-player match's HUD (damage digits, character mark, and stock icon row) in
/// presentation only, using `IfAll.dat`'s own 2-player layout coordinates (`player_pos_2`).
/// Returns `None` when fewer or more than 2 players are active, when the HUD is already at the
/// 2-player positions, or for non-HUD GObjs.
pub fn center_align_2p_hud(game: &Game, g: GObjId) -> Option<Mtx34> {
    use melee_sim::game::pl::player::PlayerKind;
    if game.world.gobjs.is_free(g.0) {
        return None;
    }
    let mut active = [0usize; 2];
    let mut count = 0usize;
    for slot in 0..4 {
        if game.player_pkind(slot as i32) != PlayerKind::None {
            if count >= 2 {
                return None;
            }
            active[count] = slot;
            count += 1;
        }
    }
    if count != 2 {
        return None;
    }
    let hud = game.hud.raw_parts();
    let pos2 = &hud.all.player_pos_2;
    if pos2[0].x == 0.0 && pos2[1].x == 0.0 {
        return None;
    }
    let slot = if let Some(UserData::StockIcons(u)) = game.world.gobjs.get(g.0)?.user_data {
        usize::from(hud.stock_users.get(usize::from(u))?.player)
    } else {
        (0..4).find(|&s| {
            let p = &hud.status.players[s];
            p.parent == Some(g) || p.next == Some(g)
        })?
    };
    let rank = if slot == active[0] {
        0
    } else if slot == active[1] {
        1
    } else {
        return None;
    };
    let cur = hud.all.player_pos[slot];
    let target = pos2[rank];
    let dx = target.x - cur.x;
    let dy = target.y - cur.y;
    if dx.abs() < 1e-4 && dy.abs() < 1e-4 {
        return None;
    }
    Some(Mtx34::translation(dx, dy, 0.0))
}

/// Duration in display ticks of the red flash on a missed L-cancel.
pub const LCANCEL_FLASH_FRAMES: u8 = 6;
/// NTSC 1.02 L-cancel window (`ftCommonData.xE4`, 7 frames).
const LCANCEL_WINDOW: u8 = 7;
/// Common aerial landing motion states (`LANDING_AIR_N..=LANDING_AIR_LW`).
const LANDING_AIR_FIRST: i32 = 70;
const LANDING_AIR_LAST: i32 = 74;

#[derive(Clone, Copy, Debug, Default)]
struct LCancelSlot {
    fighter: Option<melee_sim::game::handles::FighterId>,
    prev_motion: i32,
    prev_anim_frame: f32,
    remaining: u8,
}

/// Presentation-only failed L-cancel red flash state, scoped by a 4-bit player-port mask so
/// online sessions can restrict it strictly to the local player's port without touching sim state.
#[derive(Clone, Copy, Debug, Default)]
pub struct LCancelFlash {
    last_pass: u32,
    slots: [LCancelSlot; 8],
}

impl LCancelFlash {
    /// Clears all tracked flash timers (e.g., on scene change or toggle off).
    pub fn reset(&mut self) {
        self.last_pass = 0;
        self.slots = [LCancelSlot::default(); 8];
    }

    /// Observes fighter motion transitions on display pass `game.scene.frames_drawn` for any
    /// fighter whose `player_idx` bit is set in `ports_mask`.
    pub fn update(&mut self, game: &Game, ports_mask: u8) {
        if ports_mask == 0 {
            if self.last_pass != 0 || self.slots.iter().any(|s| s.fighter.is_some()) {
                self.reset();
            }
            return;
        }
        let pass = game.scene.frames_drawn;
        if pass < self.last_pass {
            self.reset();
        } else if pass == self.last_pass && self.last_pass != 0 {
            return;
        }
        let dt = pass.saturating_sub(self.last_pass).clamp(1, 16) as u8;
        self.last_pass = pass;

        let mut seen = [false; 8];
        for (idx, fp) in game.fighters.iter() {
            let port = game.player_port(i32::from(fp.player_idx));
            if !(0..4).contains(&port) || (ports_mask & (1u8 << (port as u8))) == 0 {
                continue;
            }
            let fid = melee_sim::game::handles::FighterId(idx);
            let slot_idx = self
                .slots
                .iter()
                .position(|s| s.fighter == Some(fid))
                .or_else(|| self.slots.iter().position(|s| s.fighter.is_none()));
            let Some(si) = slot_idx else {
                continue;
            };
            seen[si] = true;
            let entry = &mut self.slots[si];
            let fresh_slot = entry.fighter != Some(fid);
            let prev_motion = if fresh_slot { -1 } else { entry.prev_motion };
            let prev_anim = if fresh_slot {
                f32::INFINITY
            } else {
                entry.prev_anim_frame
            };
            let remaining = if fresh_slot {
                0
            } else {
                entry.remaining.saturating_sub(dt)
            };
            let is_landing_air = (LANDING_AIR_FIRST..=LANDING_AIR_LAST).contains(&fp.motion_id);
            let entered =
                is_landing_air && (prev_motion != fp.motion_id || fp.cur_anim_frame < prev_anim);
            let failed = entered && fp.frames_since_shoulder >= LCANCEL_WINDOW;
            entry.fighter = Some(fid);
            entry.prev_motion = fp.motion_id;
            entry.prev_anim_frame = fp.cur_anim_frame;
            entry.remaining = if failed {
                LCANCEL_FLASH_FRAMES
            } else {
                remaining
            };
        }
        for (i, slot) in self.slots.iter_mut().enumerate() {
            if !seen[i] {
                *slot = LCancelSlot::default();
            }
        }
    }

    /// Active red flash overlay color for `fighter`, or `None` when not flashing.
    pub fn tint(&self, fighter: melee_sim::game::handles::FighterId) -> Option<crate::gx::Color> {
        let rem = self
            .slots
            .iter()
            .find(|s| s.fighter == Some(fighter))?
            .remaining;
        if rem == 0 {
            return None;
        }
        Some(crate::gx::Color {
            r: 0xFF,
            g: 0x00,
            b: 0x00,
            a: rem.saturating_mul(30).min(0xB4),
        })
    }
}

/// Which friendly overhead indicator to render (`Show Friendly Player Indicators`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FriendlyKind {
    /// Local player's own fighter (`YOU`).
    You,
    /// Teammate in a Teams match (heart indicator).
    Teammate,
}

/// Projected overhead position for a friendly player indicator in normalized game-viewport
/// coordinates (`x` and `y` in `0.0..=1.0`, origin top-left).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FriendlyIndicator {
    pub slot: u8,
    pub kind: FriendlyKind,
    pub norm_pos: [f32; 2],
    pub team: u8,
}

/// Projects overhead indicators (`YOU` for `local_port`, heart for teammates in Teams) into
/// normalized `[0..1, 0..1]` viewport coordinates using the latest drawn game camera, honoring
/// `no_screen_shake`, `rollback_camera`, and `widescreen`. Read-only on `Game`.
pub fn friendly_indicators(
    game: &Game,
    data: &Archives,
    passes: &PassCameras,
    local_port: u8,
    widescreen: Option<f32>,
) -> Vec<FriendlyIndicator> {
    use melee_sim::game::pl::player::PlayerKind;
    if local_port >= 4 || game.is_hud_hidden() {
        return Vec::new();
    }
    let Some(cam_id) = crate::blend::game_camera(game) else {
        return Vec::new();
    };
    let alloc_gen = game.objs.cobjs.pool.alloc_gen(cam_id.0);
    let (mut view, mat) = if let Some(pc) = passes
        .for_pass(game.scene.frames_drawn, cam_id, alloc_gen)
        .or_else(|| passes.before(game))
    {
        let mut v = pc.view;
        if let Some(fov) = pc.drawn_fov {
            v.projection[0] = fov;
        }
        let m = pc.unshake.map_or(v.view_mtx, |u| u.camera(&v.view_mtx));
        (v, m)
    } else {
        let Some(o) = game.objs.cobjs.pool.get(cam_id.0) else {
            return Vec::new();
        };
        let (Some(ew), Some(iw)) = (o.eyepos, o.interest) else {
            return Vec::new();
        };
        let (Some(eye), Some(int)) = (
            game.objs.wobjs.get(ew.0).map(|w| w.pos),
            game.objs.wobjs.get(iw.0).map(|w| w.pos),
        ) else {
            return Vec::new();
        };
        let v = CameraView {
            viewport: o.viewport,
            scissor: o.scissor,
            projection_type: o.projection_type,
            projection: o.projection,
            near: o.near,
            far: o.far,
            view_mtx: Mtx34::look_at(eye, cobj::NO_UP_VECTOR, int),
        };
        (v, v.view_mtx)
    };
    if let Some(aspect) = widescreen {
        view.projection[1] *= aspect / crate::frame::GAME_ASPECT;
    }
    let is_teams = game.vs_is_teams();
    let local_team = (0..4)
        .find(|&s| {
            game.player_pkind(s) != PlayerKind::None && game.player_port(s) == i32::from(local_port)
        })
        .map(|s| game.player_team(s));
    let mut out = Vec::new();
    for slot in 0..4u8 {
        let s = i32::from(slot);
        if game.player_pkind(s) == PlayerKind::None
            || game.player_state(s) == 0
            || game.player_stocks(s) == 0
        {
            continue;
        }
        let kind = if game.player_port(s) == i32::from(local_port) {
            FriendlyKind::You
        } else if is_teams && Some(game.player_team(s)) == local_team {
            FriendlyKind::Teammate
        } else {
            continue;
        };
        let Some(world_pt) = tag_point(game, data, slot) else {
            continue;
        };
        let Some([sx, sy]) = screen(&view, &mat, world_pt) else {
            continue;
        };
        let w = (view.viewport[1] - view.viewport[0]).max(1.0);
        let h = (view.viewport[3] - view.viewport[2]).max(1.0);
        out.push(FriendlyIndicator {
            slot,
            kind,
            norm_pos: [(sx - view.viewport[0]) / w, (sy - view.viewport[2]) / h],
            team: game.player_team(s) as u8,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: &Mtx34, b: &Mtx34, tol: f32) -> bool {
        (0..3).all(|r| (0..4).all(|c| (a.m[r][c] - b.m[r][c]).abs() <= tol))
    }

    /// A game whose camera is in the standard mode, its CObj aimed at `int` from `eye` (as the
    /// display pass's `Camera_8002AF68` leaves it), its transform at `pos` and `t_int`.
    fn aimed(eye: Vec3, int: Vec3, pos: Vec3, t_int: Vec3) -> (Box<Game>, CObjId, Mtx34) {
        use melee_sim::hsd::cobj;
        let mut game: Box<Game> = Box::default();
        camera::create(&mut game);
        let c = crate::blend::game_camera(&game).expect("the game camera");
        {
            let parts = game.camera.raw_parts_mut();
            parts.cam.mode = camera::STANDARD;
            parts.cam.transform.position = pos;
            parts.cam.transform.interest = t_int;
        }
        cobj::set_eye_position(&mut game.objs, c, eye);
        cobj::set_interest(&mut game.objs, c, int);
        let v = Mtx34::look_at(eye, cobj::NO_UP_VECTOR, int);
        (game, c, v)
    }

    /// A shaken view loses the translation in x and y: its eye and interest go back to the
    /// transform's, and a still camera, the pause camera and the HUD's lose nothing.
    #[test]
    fn the_shake_comes_out_of_the_game_camera_only() {
        let (pos, int) = (Vec3::new(10.0, 20.0, 150.0), Vec3::new(10.0, 15.0, 0.0));
        let tr = Vec3::new(1.5, -2.25, 0.0);
        let (game, c, v) = aimed(pos.sdk_add(tr), int.sdk_add(tr), pos, int);
        let u = Unshake::of(&game, c, &v).expect("a shaking camera");
        let still = Mtx34::look_at(pos, melee_sim::hsd::cobj::NO_UP_VECTOR, int);
        assert!(close(&u.camera(&v), &still, 1e-4), "{:?}", u.camera(&v));
        // A matrix derived from the view (an instance joint's) moves with it.
        let model = Mtx34::translation(3.0, 4.0, 5.0);
        let derived = v.concat(&model);
        assert!(close(&u.derived(&derived), &still.concat(&model), 1e-4));
        // Still: nothing.
        let (game, c, v) = aimed(pos, int, pos, int);
        assert_eq!(Unshake::of(&game, c, &v), None);
        // Paused: the pause camera's view leaves the translation out.
        let (mut game, c, v) = aimed(pos.sdk_add(tr), int.sdk_add(tr), pos, int);
        game.camera.raw_parts_mut().cam.mode = camera::PAUSE;
        assert_eq!(Unshake::of(&game, c, &v), None);
        // Another camera (the HUD's).
        let hud = CObjId(
            game.objs
                .cobjs
                .pool
                .alloc(melee_sim::hsd::cobj::CObj::default()),
        );
        game.camera.raw_parts_mut().cam.mode = camera::STANDARD;
        assert_eq!(Unshake::of(&game, hud, &v), None);
    }

    /// A perspective view of the game camera's shape (`Camera_Init`'s 73:60) through `v`.
    fn view_of(v: Mtx34) -> CameraView {
        CameraView {
            viewport: [0.0, 640.0, 0.0, 480.0],
            scissor: [0, 640, 0, 480],
            projection_type: cobj::PERSPECTIVE,
            projection: [30.0, 1.2166667, 0.0, 0.0],
            near: 0.1,
            far: 32768.0,
            view_mtx: v,
        }
    }

    /// The tags were placed through the pass before's camera: the kept camera is that pass's,
    /// a pass drawn again replaces its own, and a pass not drawn leaves none.
    #[test]
    fn the_pass_before_is_kept() {
        let (pos, int) = (Vec3::new(10.0, 20.0, 150.0), Vec3::new(10.0, 15.0, 0.0));
        let tr = Vec3::new(1.5, -2.25, 0.0);
        let (mut game, c, v) = aimed(pos.sdk_add(tr), int.sdk_add(tr), pos, int);
        let mut kept = PassCameras::default();
        let keep = |kept: &mut PassCameras, game: &Game, pass: u32| {
            let u = Unshake::of(game, c, &v);
            let mut view = view_of(v);
            view.near = pass as f32;
            kept.keep(game, c, &view, u, None);
        };
        game.scene.frames_drawn = 7;
        keep(&mut kept, &game, 7);
        game.scene.frames_drawn = 8;
        assert_eq!(kept.before(&game).map(|k| k.pass), Some(7));
        keep(&mut kept, &game, 8);
        // Pass 8 drawn again (a frame between ticks): pass 7 still beside it.
        keep(&mut kept, &game, 8);
        let before = kept.before(&game).expect("pass 7");
        assert_eq!(before.pass, 7);
        assert!(kept.any_shaking(&game));
        game.scene.frames_drawn = 9;
        assert_eq!(kept.before(&game).map(|k| k.pass), Some(8));
        assert!(kept.any_shaking(&game));
        // Pass 9 not drawn: pass 10's tags have no camera to undo, and pass 8 is still within 2.
        game.scene.frames_drawn = 10;
        assert_eq!(kept.before(&game), None);
        assert!(kept.any_shaking(&game));
        // Three passes past the last shake: no longer shaking.
        game.scene.frames_drawn = 11;
        assert!(!kept.any_shaking(&game));
        // Another camera isn't kept.
        let hud = CObjId(
            game.objs
                .cobjs
                .pool
                .alloc(melee_sim::hsd::cobj::CObj::default()),
        );
        kept.keep(&game, hud, &view_of(v), None, None);
        game.scene.frames_drawn = 12;
        assert_eq!(kept.before(&game), None);
    }

    /// A tag placed through a shaken camera moves by what the still camera would have put
    /// differently: the shaken camera sees a point moved by the translation where the still
    /// one sees the point, so a camera shaken right puts the point left of the still place.
    #[test]
    fn a_tag_shifts_to_the_still_cameras_place() {
        let (pos, int) = (Vec3::new(10.0, 20.0, 150.0), Vec3::new(10.0, 15.0, 0.0));
        let tr = Vec3::new(1.5, -2.25, 0.0);
        let (game, c, v) = aimed(pos.sdk_add(tr), int.sdk_add(tr), pos, int);
        let u = Unshake::of(&game, c, &v).expect("a shaking camera");
        let view = view_of(v);
        // The interest is the screen's middle.
        let mid = screen(&view, &v, int.sdk_add(tr)).expect("perspective");
        assert!((mid[0] - 320.0).abs() < 1e-3 && (mid[1] - 240.0).abs() < 1e-3);
        let p = Vec3::new(-20.0, 30.0, 0.0);
        let shaken = screen(&view, &v, p).expect("perspective");
        let still = screen(&view, &u.camera(&v), p).expect("perspective");
        let moved = screen(&view, &v, p.sdk_add(tr)).expect("perspective");
        assert!((still[0] - moved[0]).abs() < 1e-3 && (still[1] - moved[1]).abs() < 1e-3);
        // Right and down in the world: the still place is right of the shaken and below it
        // (y down the screen).
        assert!(still[0] > shaken[0] + 1.0, "{still:?} {shaken:?}");
        assert!(still[1] > shaken[1] + 1.0, "{still:?} {shaken:?}");
        // An orthographic camera isn't the game camera's kind.
        let mut ortho = view;
        ortho.projection_type = cobj::ORTHO;
        assert_eq!(screen(&ortho, &v, p), None);
    }

    /// Each name's glyphs go with the nearest anchor's shift; with no shifts, none.
    #[test]
    fn names_take_the_nearest_tags_shift() {
        let mut shifts = [None; 6];
        shifts[0] = Some(([100.0, 200.0], [1.0, 2.0]));
        shifts[3] = Some(([400.0, 150.0], [-3.0, 0.5]));
        assert_eq!(name_shift(&shifts, [90.0, 202.0, 98.0, 214.0]), [1.0, 2.0]);
        assert_eq!(
            name_shift(&shifts, [404.0, 149.0, 412.0, 161.0]),
            [-3.0, 0.5]
        );
        assert_eq!(name_shift(&[None; 6], [0.0, 0.0, 8.0, 12.0]), [0.0, 0.0]);
    }

    /// An eye the stage's floor held up: the still view is built from the transform's eye,
    /// held up as far, and its interest.
    #[test]
    fn a_raised_eye_is_rebuilt() {
        let (pos, int) = (Vec3::new(0.0, -52.0, 120.0), Vec3::new(0.0, -40.0, 0.0));
        let tr = Vec3::new(2.0, -3.0, 0.0);
        let floor = -51.0;
        let eye_s = Vec3::new(pos.x + tr.x, floor, pos.z);
        let (game, c, v) = aimed(eye_s, int.sdk_add(tr), pos, int);
        let u = Unshake::of(&game, c, &v).expect("a shaking camera");
        let still = Mtx34::look_at(
            Vec3::new(pos.x, pos.y.max(floor), pos.z),
            melee_sim::hsd::cobj::NO_UP_VECTOR,
            int,
        );
        assert!(close(&u.camera(&v), &still, 1e-3), "{:?}", u.camera(&v));
    }

    /// A stock row's joints are drawn as the PAL root places them: scaled by 0.85 about the
    /// root and at its height, the root's x and depth kept.
    #[test]
    fn pal_stock_icons_scale_and_lower_the_row() {
        use melee_sim::hsd::jobj::{JObj, JObjId};
        let mut game = Game::default();
        let root = JObjId::new(game.objs.jobjs.pool.alloc(JObj {
            translate: Vec3::new(-120.0, -18.5, 5.0),
            scale: Vec3::new(1.0, 1.0, 1.0),
            mtx: Mtx34::translation(-120.0, -18.5, 5.0),
            ..JObj::default()
        }));
        let g = game.world.create(14, 15, 0);
        game.world.gobj_mut(g).user_data = Some(UserData::StockIcons(1));
        game.world.gobj_mut(g).obj = Some(Obj::JObj(root));
        let fix = pal_stock_row(&game, g).expect("a stock row");
        // The root lands at the PAL height; a joint 10 units right of it lands 8.5 right.
        let at = fix.transform(Vec3::new(-120.0, -18.5, 5.0));
        assert!((at.x + 120.0).abs() < 1e-4 && (at.y + 21.0).abs() < 1e-4);
        assert!((at.z - 5.0).abs() < 1e-4);
        let icon = fix.transform(Vec3::new(-110.0, -16.5, 5.0));
        assert!((icon.x + 111.5).abs() < 1e-4, "{icon:?}");
        assert!((icon.y + 19.3).abs() < 1e-4, "{icon:?}");
        // Another GObj: nothing.
        game.world.gobj_mut(g).user_data = None;
        assert_eq!(pal_stock_row(&game, g), None);
    }

    fn set_aim(game: &mut Game, c: CObjId, eye: Vec3, int: Vec3, fov: f32) -> CameraView {
        use melee_sim::hsd::cobj;
        {
            let parts = game.camera.raw_parts_mut();
            parts.cam.mode = camera::STANDARD;
            parts.cam.transform.position = eye;
            parts.cam.transform.interest = int;
        }
        cobj::set_eye_position(&mut game.objs, c, eye);
        cobj::set_interest(&mut game.objs, c, int);
        let mut view = view_of(Mtx34::look_at(eye, cobj::NO_UP_VECTOR, int));
        view.projection[0] = fov;
        view
    }

    #[test]
    fn rollback_camera_noop_when_unchanged() {
        let eye = Vec3::new(0.0, 20.0, 150.0);
        let int = Vec3::new(0.0, 10.0, 0.0);
        let (mut game, c, _) = aimed(eye, int, eye, int);
        let mut rc = RollbackCamera::default();
        game.scene.frames_drawn = 10;
        let v = set_aim(&mut game, c, eye, int, 38.0);
        assert_eq!(rc.apply(&game, c, &v, None), None);
        rc.on_rollback();
        assert!(rc.is_active());
        game.scene.frames_drawn = 11;
        // Same pose after rollback: settles immediately with zero matrix shift.
        assert_eq!(rc.apply(&game, c, &v, None), None);
        assert!(!rc.is_active());
    }

    #[test]
    fn rollback_camera_eases_jump_with_melee_rates_and_settles() {
        let eye0 = Vec3::new(0.0, 20.0, 150.0);
        let int0 = Vec3::new(0.0, 10.0, 0.0);
        let (mut game, c, _) = aimed(eye0, int0, eye0, int0);
        let mut rc = RollbackCamera::default();
        game.scene.frames_drawn = 10;
        let v0 = set_aim(&mut game, c, eye0, int0, 38.0);
        assert_eq!(rc.apply(&game, c, &v0, None), None);

        // Rollback jumps the camera +20 units in X, +10 interest X, +4 deg FOV.
        rc.on_rollback();
        let eye1 = Vec3::new(20.0, 20.0, 150.0);
        let int1 = Vec3::new(10.0, 10.0, 0.0);
        let v1 = set_aim(&mut game, c, eye1, int1, 42.0);
        game.scene.frames_drawn = 11;
        let (shift1, fov1) = rc.apply(&game, c, &v1, None).expect("easing active");
        let expected_eye = Vec3::new(20.0 - 20.0 * (1.0 - ROLLBACK_EYE_FOLLOW), 20.0, 150.0);
        let expected_int = Vec3::new(10.0 - 10.0 * (1.0 - ROLLBACK_INTEREST_FOLLOW), 10.0, 0.0);
        let expected_v = Mtx34::look_at(
            expected_eye,
            melee_sim::hsd::cobj::NO_UP_VECTOR,
            expected_int,
        );
        assert!(
            close(&shift1.camera(&v1.view_mtx), &expected_v, 1e-3),
            "{:?} vs {:?}",
            shift1.camera(&v1.view_mtx),
            expected_v
        );
        let fov1 = fov1.expect("smoothed fov");
        assert!((fov1 - (42.0 - 4.0 * (1.0 - ROLLBACK_FOV_FOLLOW))).abs() < 1e-3);

        // Re-drawing the same simulation tick (high-refresh sub-frames) must NOT double-decay.
        let (shift1_again, fov1_again) = rc.apply(&game, c, &v1, None).expect("still active");
        assert!(close(&shift1.world, &shift1_again.world, 1e-5));
        assert_eq!(fov1_again, Some(fov1));

        // Subsequent ticks converge monotonically and settle cleanly to None.
        let mut prev_dist = f32::INFINITY;
        for step in 12..90u32 {
            game.scene.frames_drawn = step;
            match rc.apply(&game, c, &v1, None) {
                Some((s, _)) => {
                    let cur = s.camera(&v1.view_mtx);
                    let d = (cur.m[0][3] - v1.view_mtx.m[0][3]).abs();
                    assert!(d < prev_dist, "step {step}: {d} >= {prev_dist}");
                    prev_dist = d;
                }
                None => break,
            }
        }
        assert!(!rc.is_active(), "must settle within 80 ticks");
    }

    #[test]
    fn rollback_camera_chains_back_to_back_and_snaps_on_hard_cut() {
        let eye0 = Vec3::new(0.0, 20.0, 150.0);
        let int0 = Vec3::new(0.0, 10.0, 0.0);
        let (mut game, c, _) = aimed(eye0, int0, eye0, int0);
        let mut rc = RollbackCamera::default();
        game.scene.frames_drawn = 1;
        let v0 = set_aim(&mut game, c, eye0, int0, 38.0);
        rc.apply(&game, c, &v0, None);

        // First rollback jump to X = 20.
        rc.on_rollback();
        game.scene.frames_drawn = 2;
        let v1 = set_aim(&mut game, c, Vec3::new(20.0, 20.0, 150.0), int0, 38.0);
        let (s1, _) = rc.apply(&game, c, &v1, None).expect("first ease");
        let after_first_x = -s1.camera(&v1.view_mtx).m[0][3];

        // Immediate second rollback back toward X = 0 chains from displayed pose (~3.0), not 20.0.
        rc.on_rollback();
        game.scene.frames_drawn = 3;
        let (s2, _) = rc.apply(&game, c, &v0, None).expect("chained ease");
        let after_second_x = -s2.camera(&v0.view_mtx).m[0][3];
        assert!(
            (after_second_x - after_first_x).abs() < 3.0,
            "chained rollback must not snap: {after_first_x} -> {after_second_x}"
        );

        // Hard camera cut (> 250 units) snaps immediately instead of smearing.
        rc.on_rollback();
        game.scene.frames_drawn = 4;
        let v_far = set_aim(&mut game, c, Vec3::new(500.0, 20.0, 150.0), int0, 38.0);
        assert_eq!(rc.apply(&game, c, &v_far, None), None);
        assert!(!rc.is_active());
    }

    #[test]
    fn rollback_camera_composes_with_no_screen_shake() {
        let eye0 = Vec3::new(0.0, 20.0, 150.0);
        let int0 = Vec3::new(0.0, 10.0, 0.0);
        let (mut game, c, _) = aimed(eye0, int0, eye0, int0);
        let mut rc = RollbackCamera::default();
        game.scene.frames_drawn = 1;
        let v0 = set_aim(&mut game, c, eye0, int0, 38.0);
        rc.apply(&game, c, &v0, None);

        // Post-rollback frame has both a 20-unit camera jump AND a (3, -2) screen shake.
        rc.on_rollback();
        game.scene.frames_drawn = 2;
        let pos1 = Vec3::new(20.0, 20.0, 150.0);
        let int1 = Vec3::new(0.0, 10.0, 0.0);
        let shake = Vec3::new(3.0, -2.0, 0.0);
        let (mut game2, c2, v_shaken) = aimed(pos1.sdk_add(shake), int1.sdk_add(shake), pos1, int1);
        game2.scene.frames_drawn = 2;
        let mut view_shaken = view_of(v_shaken);
        view_shaken.projection[0] = 38.0;
        let unshake = Unshake::of(&game2, c2, &view_shaken.view_mtx).expect("shaken");
        let (composed, _) = rc
            .apply(&game2, c2, &view_shaken, Some(unshake))
            .expect("composed ease");
        // Composed shift takes the shaken recorded view to the unshaken eased pose.
        let expected_eye = Vec3::new(20.0 - 20.0 * (1.0 - ROLLBACK_EYE_FOLLOW), 20.0, 150.0);
        let expected = Mtx34::look_at(expected_eye, melee_sim::hsd::cobj::NO_UP_VECTOR, int1);
        assert!(
            close(&composed.camera(&view_shaken.view_mtx), &expected, 1e-3),
            "{:?} vs {:?}",
            composed.camera(&view_shaken.view_mtx),
            expected
        );
    }

    #[test]
    fn center_align_2p_hud_shifts_active_two_players_only() {
        use melee_sim::game::pl::player::PlayerKind;
        let mut game: Box<Game> = Box::default();
        for p in &mut game.players {
            p.pkind = PlayerKind::None;
        }
        game.players[0].pkind = PlayerKind::Human;
        game.players[2].pkind = PlayerKind::Human;
        let g_digits_0 = game.world.create(0xE, 0xF, 0);
        let g_mark_2 = game.world.create(0xE, 0xF, 0);
        let g_other = game.world.create(0xE, 0xF, 0);
        {
            let hud = game.hud.raw_parts_mut();
            hud.all.player_pos[0] = Vec3::new(-21.0, -18.0, 0.0);
            hud.all.player_pos[2] = Vec3::new(7.0, -18.0, 0.0);
            hud.all.player_pos_2[0] = Vec3::new(-12.0, -18.0, 0.0);
            hud.all.player_pos_2[1] = Vec3::new(12.0, -18.0, 0.0);
            hud.status.players[0].parent = Some(g_digits_0);
            hud.status.players[2].next = Some(g_mark_2);
        }

        let m0 = center_align_2p_hud(&game, g_digits_0).expect("slot 0 shifts right");
        assert!((m0.m[0][3] - 9.0).abs() < 1e-4);
        assert!(m0.m[1][3].abs() < 1e-4);

        let m2 = center_align_2p_hud(&game, g_mark_2).expect("slot 2 shifts right");
        assert!((m2.m[0][3] - 5.0).abs() < 1e-4);
        assert_eq!(center_align_2p_hud(&game, g_other), None);

        // Adding a 3rd player disables 2P centering.
        game.players[1].pkind = PlayerKind::Human;
        assert_eq!(center_align_2p_hud(&game, g_digits_0), None);
    }

    #[test]
    fn lcancel_flash_respects_port_mask_decays_and_resets_on_rollback() {
        use melee_sim::game::structs::Fighter;
        let mut game: Box<Game> = Box::default();
        game.set_player_port(0, 0);
        game.set_player_port(1, 1);
        let f0 = Fighter {
            player_idx: 0,
            motion_id: LANDING_AIR_FIRST,
            frames_since_shoulder: LCANCEL_WINDOW,
            cur_anim_frame: 0.0,
            frame_speed_mul: 1.0,
            ..Fighter::default()
        };
        let fid0 = melee_sim::game::handles::FighterId(game.fighters.alloc(f0));

        let f1 = Fighter {
            player_idx: 1,
            motion_id: LANDING_AIR_FIRST,
            frames_since_shoulder: LCANCEL_WINDOW,
            ..Fighter::default()
        };
        let fid1 = melee_sim::game::handles::FighterId(game.fighters.alloc(f1));

        let mut flash = LCancelFlash::default();
        // Port 0 only (online-safe local port mask = 1 << 0).
        game.scene.frames_drawn = 10;
        flash.update(&game, 1 << 0);
        let c0 = flash.tint(fid0).expect("port 0 flashes red");
        assert_eq!((c0.r, c0.g, c0.b), (0xFF, 0, 0));
        assert!(c0.a > 0);
        assert_eq!(flash.tint(fid1), None, "opponent port must not flash");

        // Advancing frames decays and clears the flash.
        game.fighters[fid0.0].cur_anim_frame = 5.0;
        game.scene.frames_drawn = 10 + u32::from(LCANCEL_FLASH_FRAMES);
        flash.update(&game, 1 << 0);
        assert_eq!(flash.tint(fid0), None);

        // Successful last-frame L-cancel (frames_since_shoulder == 6 on frame 0 -> 7 on frame 1)
        // must not false-positive on frame 1.
        game.fighters[fid0.0].motion_id = LANDING_AIR_FIRST + 1;
        game.fighters[fid0.0].frames_since_shoulder = LCANCEL_WINDOW - 1;
        game.fighters[fid0.0].cur_anim_frame = 0.0;
        game.fighters[fid0.0].frame_speed_mul = 2.0;
        game.scene.frames_drawn = 20;
        flash.update(&game, 1 << 0);
        assert_eq!(flash.tint(fid0), None);

        game.fighters[fid0.0].frames_since_shoulder = LCANCEL_WINDOW;
        game.fighters[fid0.0].cur_anim_frame = 2.0;
        game.scene.frames_drawn = 21;
        flash.update(&game, 1 << 0);
        assert_eq!(
            flash.tint(fid0),
            None,
            "frame 1 of a successful last-frame L-cancel must not flash red"
        );
    }

    #[test]
    fn fd_background_gobj_matches_cycling_pieces_on_fd_only() {
        use melee_sim::game::gr::StKind;
        use melee_sim::game::handles::GroundId;
        use melee_sim::game::structs::Ground;
        let mut game: Box<Game> = Box::default();
        game.gr.set_stage_kind(StKind::Last.raw());
        let mk_ground = |game: &mut Game, map_id: i32| {
            let gid = GroundId(game.grounds.alloc(Ground {
                map_id,
                ..Ground::default()
            }));
            let gobj = game.world.create(3, 5, 0);
            game.world.gobj_mut(gobj).user_data = Some(UserData::Ground(gid));
            gobj
        };
        let platform = mk_ground(&mut game, 2);
        let main_obj = mk_ground(&mut game, 3);
        let bg_piece_first = mk_ground(&mut game, 4);
        let bg_piece_last = mk_ground(&mut game, 9);

        assert!(!is_fd_background_gobj(&game, platform));
        assert!(!is_fd_background_gobj(&game, main_obj));
        assert!(is_fd_background_gobj(&game, bg_piece_first));
        assert!(is_fd_background_gobj(&game, bg_piece_last));

        game.gr.set_stage_kind(StKind::Battle.raw());
        assert!(!is_fd_background_gobj(&game, bg_piece_first));
    }
}
