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
        let (pos, int) = (game.camera.position(), game.camera.interest());
        let d = Vec3::new(int_s.x - int.x, int_s.y - int.y, 0.0);
        if d.x == 0.0 && d.y == 0.0 {
            return None;
        }
        let unshaken_y = pos.y + d.y;
        let raised = eye_s.y - unshaken_y > 1e-3 * unshaken_y.abs().max(1.0);
        if !raised {
            let world = Mtx34::translation(d.x, d.y, 0.0);
            let r = v.rotate(d);
            return Some(Unshake {
                world,
                view: Mtx34::translation(r.x, r.y, r.z),
            });
        }
        // The floor held the shaken eye up (`eye_floor`): the still eye is the transform's,
        // held up as far.
        let eye_u = Vec3::new(pos.x, pos.y.max(eye_s.y), pos.z);
        let up = Vec3::new(v.m[1][0], v.m[1][1], v.m[1][2]);
        let still = Mtx34::look_at(eye_u, up, int);
        let inv = v.inverse()?;
        Some(Unshake {
            world: inv.concat(&still),
            view: still.concat(&inv),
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

/// The game camera as a display pass left its CObj, which the next tick's logic reads.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PassCamera {
    /// The pass: the scene's screen passes counted after it (`SceneLoop::frames_drawn`).
    pub pass: u32,
    pub cobj: CObjId,
    /// The view the pass recorded, shaken.
    pub view: CameraView,
    /// Its shake ([`Unshake::of`]).
    pub unshake: Option<Unshake>,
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
    /// shake ([`Unshake::of`]), if it's the game camera. A pass drawn again (frames between
    /// two ticks) replaces its own.
    pub fn keep(&mut self, game: &Game, c: CObjId, view: &CameraView, unshake: Option<Unshake>) {
        if crate::blend::game_camera(game) != Some(c) {
            return;
        }
        let pass = game.scene.frames_drawn;
        let kept = Some(PassCamera {
            pass,
            cobj: c,
            view: *view,
            unshake,
        });
        if self.kept[2].is_some_and(|k| k.pass == pass) {
            self.kept[2] = kept;
        } else {
            self.kept = [self.kept[1], self.kept[2], kept];
        }
    }

    /// Whether any kept pass within two frames of `game`'s current pass had a shaking game
    /// camera (covering Interpolate's pass N-2, B's pass N-1, and Extrapolate's pass N).
    pub fn any_shaking(&self, game: &Game) -> bool {
        let pass = game.scene.frames_drawn;
        self.kept
            .iter()
            .flatten()
            .any(|k| k.unshake.is_some() && pass.wrapping_sub(k.pass) <= 2)
    }

    /// The game camera as the display pass before `game`'s left it: what this tick's logic
    /// placed the tags through. None when that pass wasn't drawn (a frame skipped, the first
    /// of a scene, or no screen shake just turned on).
    pub fn before(&self, game: &Game) -> Option<&PassCamera> {
        let pass = game.scene.frames_drawn.checked_sub(1)?;
        let c = crate::blend::game_camera(game)?;
        self.kept
            .iter()
            .flatten()
            .find(|k| k.pass == pass && k.cobj == c)
    }
}

/// How far no screen shake moves a player's tag, in the game's screen (640 by 480, y down):
/// from where the tag's process (`fn_802FCC44`) put it through the shaken camera of the pass
/// before, `before`, to where that pass's still camera would have. None if that camera didn't
/// shake or the slot has no fighter.
///
/// Both places are of the point the process projected ([`tag_point`]) through the pass
/// before's view, shaken and not ([`screen`]).
pub fn tag_shift(game: &Game, data: &Archives, before: &PassCamera, slot: u8) -> Option<[f32; 2]> {
    let u = before.unshake?;
    let p = tag_point(game, data, slot)?;
    let v = &before.view;
    let shaken = screen(v, &v.view_mtx, p)?;
    let still = screen(v, &u.camera(&v.view_mtx), p)?;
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
        let Some(root) = game.objs.jobjs.pool.get(j.0) else {
            continue;
        };
        let child = root.child.and_then(|c| game.objs.jobjs.pool.get(c.0));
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
    let j = game.objs.jobjs.pool.get(root.0)?;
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
            kept.keep(game, c, &view, u);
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
        kept.keep(&game, hud, &view_of(v), None);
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
        let root = JObjId(game.objs.jobjs.pool.alloc(JObj {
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
}
