//! Frames between two ticks, for displays faster than the game's 60 ticks a second
//! (docs/architecture.md, "Frame pacing and high refresh rates").
//!
//! A frame is drawn from two states and a fraction: A, what a tick's display pass left
//! ([`Capture`], kept from the tick before), B, the state the display pass of the latest tick
//! left (drawn live, as every frame is), and t, how far between them the frame shows. Only
//! transforms blend, and only for what both passes drew: joints' world matrices (keyed by the
//! joint's handle and the descriptor it was loaded from), cameras (by handle and the how-manyth
//! time this frame the camera draws), instance joints' view matrices, particles' app-SRT views,
//! particles' positions, texture objects' UV transforms (`TObj` matrices when the image or
//! animation-table identity is unchanged, unwrapping periodic `GX_REPEAT`/`GX_MIRROR` loop
//! seams), 2D sprites (`SObj` position, rotation and scale when the image identity is unchanged), and laid-out game text
//! (`Draw::SisText` 3D views and 2D glyph/background positions when the glyph content is
//! unchanged). Every camera blends except full-screen wipes and full-screen post-process copies
//! ([`camera_blends`]: `bgflash` and clear-screen `Draw::Blur`), so gameplay, the in-match HUD,
//! results screens, menus, trophies and single-player scenes all animate above 60 fps. Everything
//! else is B's as it is: colors, materials, lights, quads, afterimages, point particles, and what
//! only one pass drew (spawned, freed or shown in one), which is drawn where B has it, seen
//! through the blended camera. Discontinuities snap to B too: a joint or particle that moved more
//! than [`JUMP`] in a tick, a joint whose handedness flipped, a camera that cut ([`CUT_DISTANCE`],
//! [`CUT_ANGLE`]) or changed its projection's kind, a texture UV that swapped images or jumped
//! past [`TOBJ_UV_JUMP`], a sprite that swapped images or jumped past [`SOBJ_JUMP`] /
//! [`SOBJ_ANGLE_JUMP`], and text whose glyphs changed or jumped past [`TEXT_JUMP`].
//!
//! **Blend method.** A joint's world matrix is decomposed as `Q U + T`: `Q` a rotation, `U`
//! upper triangular (scale and shear, from Gram-Schmidt on its columns, the third column's sign
//! moved into `U` so `Q` stays a rotation), `T` its translation. `Q` is slerped (the shorter
//! way), `U` and `T` are lerped, so a limb turning 60 degrees in a tick keeps its length
//! midway, where lerping the matrix would shrink it by a seventh. Composing the world matrix
//! from blended local SRTs would need the hierarchy rerun, which is simulation; the world
//! matrix holds the same motion. A matrix too degenerate to decompose (a joint scaled to
//! nothing, which is how models hide parts) lerps component by component. A camera's view
//! decomposes the same way about its eye, so the eye moves in a straight line and the view
//! turns by slerp; its projection (field of view or bounds, aspect, near and far) lerps; its
//! viewport and scissor are B's.
//!
//! Every blend returns A exactly at t = 0 and B exactly at t = 1, so a frame at t = 1 is the
//! frame Off draws, command for command.

use crate::cosmetic::{PassCameras, Unshake};
use crate::gx::enums::{GX_MIRROR, GX_REPEAT};
#[cfg(test)]
use melee_data::archive::DataRef;
use melee_sim::game::state::{Game, Obj};
use melee_sim::hsd::Objects;
use melee_sim::hsd::appsrt::AppSrtId;
use melee_sim::hsd::cobj::CObjId;
use melee_sim::hsd::display::{CameraView, Draw};
use melee_sim::hsd::dobj::DObjId;
use melee_sim::hsd::jobj::{self, JObjId};
use melee_sim::hsd::particle::ParticleId;
use melee_sim::hsd::pobj::{Binding, PObjId};
use melee_sim::hsd::sis::{Glyph, TextDraw, TextId};
use melee_sim::hsd::sobj::{self, SObj, SObjId};
use melee_sim::hsd::tobj::{self, ImageRef, TObjId};
use melee_sim::mtx::Mtx34;
use melee_sim::vec::Vec3;
use rustc_hash::FxHashMap;

/// How far (in world units) a joint or particle may move in one tick and still blend. Melee's
/// fastest continuous motion stays under it: running and falling move 2 to 4 units a tick, a
/// strong launch about 6, a sword's tip turning 90 degrees about 20; a respawn, a teleport's
/// end or a reused handle jump further.
pub const JUMP: f32 = 40.0;

/// How far a camera's eye may move in one tick and still blend; further is a cut.
pub const CUT_DISTANCE: f32 = 60.0;

/// How far (in radians) a camera may turn in one tick and still blend; further is a cut.
pub const CUT_ANGLE: f32 = std::f32::consts::FRAC_PI_4;

/// How far (in texture UV units) a `TObj` UV offset may move in one tick and still blend.
/// Continuous menu background and stage scrolls move 0.001 to 0.05 a tick; discrete spritesheet
/// cell flips and menu resets jump 0.5 to 1.0+.
pub const TOBJ_UV_JUMP: f32 = 0.25;

/// How far (in 640x480 screen pixels) an `SObj` 2D sprite may move in one tick and still blend.
pub const SOBJ_JUMP: f32 = 80.0;

/// How far (in radians) an `SObj` 2D sprite may turn in one tick and still blend.
pub const SOBJ_ANGLE_JUMP: f32 = std::f32::consts::FRAC_PI_2;

/// How far (in 640x480 screen pixels) a `Draw::SisText` glyph or background corner may move in
/// one tick and still blend.
pub const TEXT_JUMP: f32 = 80.0;

/// A shape as the display pass names it: its joint, display object and shape.
pub type ShapeKey = (JObjId, DObjId, PObjId);

/// Identity of an active camera pass: `(camera_id, alloc_gen, per_camera_occurrence)`.
pub type CameraKey = Option<(CObjId, u16, u16)>;

/// The view a shape drew in: one the display pass named for it, or the current camera's.
#[derive(Clone, Copy)]
struct ShapeView {
    named: bool,
    view: Mtx34,
    /// The current camera's place in [`Capture::cameras`] ([`NO_CAMERA`] before the first).
    camera: u16,
    /// Identity of the camera pass that was active when A drew this shape.
    camera_key: CameraKey,
    /// Allocation generations of `(jobj, dobj, pobj)` when A was captured so a replacement model
    /// allocated into freed slots with the same descriptor never inherits stale blend history.
    gens: [u16; 3],
}

/// No camera drew yet.
const NO_CAMERA: u16 = u16::MAX;

/// A joint's world matrix as A had it.
#[derive(Clone, Copy, Default)]
struct Joint {
    /// The capture this entry belongs to (entries of older captures are stale).
    stamp: u32,
    /// Allocation generation of the joint's pool slot when A was captured.
    alloc_gen: u16,
    /// The descriptor the joint was loaded from, which a reused handle rarely shares.
    id: melee_sim::hsd::pool::OptDataRef,
    mtx: Mtx34,
    /// Its rotation about z, which a rotating billboard turns by.
    rotate_z: f32,
}

/// A particle as A had it.
#[derive(Clone, Copy, Default)]
struct Particle {
    stamp: u32,
    idnum: u16,
    bank: u8,
    spawn_gen: u32,
    motion: ParticleMotion,
}

/// What of a particle blends: where it is and its velocity (its trail's direction and length),
/// its size and its rotation.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ParticleMotion {
    pub pos: Vec3,
    pub vel: Vec3,
    pub size: f32,
    pub rotate: f32,
}

impl ParticleMotion {
    pub fn of(p: &melee_sim::hsd::particle::Particle) -> ParticleMotion {
        ParticleMotion {
            pos: p.pos,
            vel: p.vel,
            size: p.size,
            rotate: p.rotate,
        }
    }
}

/// A texture object's UV transform and identity as A had it.
#[derive(Clone, Copy, Default)]
struct TexObj {
    stamp: u32,
    alloc_gen: u16,
    imagedesc: Option<ImageRef>,
    imagetbl: melee_sim::hsd::pool::OptDataRef,
    wrap_s: u32,
    wrap_t: u32,
    mtx: Mtx34,
}

/// A 2D sprite's transform and identity as A had it.
#[derive(Clone, Copy, Default)]
struct Sprite {
    stamp: u32,
    alloc_gen: u16,
    image: sobj::Image,
    width: u16,
    height: u16,
    center_origin: bool,
    x: f32,
    y: f32,
    rotation: f32,
    scale_x: f32,
    scale_y: f32,
}

/// A laid-out `SisText`'s transform and glyph span as A had it.
#[derive(Clone, Copy)]
struct CapturedAppSrt {
    idnum: u16,
    view: Mtx34,
    scale: [f32; 2],
    camera: u16,
    camera_key: CameraKey,
}

#[derive(Clone, Copy)]
struct SisText {
    view: Option<Mtx34>,
    camera: u16,
    camera_key: CameraKey,
    background: Option<[f32; 4]>,
    z: f32,
    codes_hash: u64,
    rect_start: u32,
    rect_len: u32,
}

/// Blended transform and glyph source for a [`TextDraw`] (borrows A's glyph rects with zero
/// allocation).
pub struct BlendedSisText<'a> {
    pub view: Option<Mtx34>,
    pub background: Option<[f32; 4]>,
    pub z: f32,
    pub from_rects: Option<&'a [[f32; 4]]>,
    pub t: f32,
}

/// What a frame between two ticks takes from the earlier one (A): its transforms, keyed by the
/// display pass's handles. Filling it allocates nothing once warmed up.
#[derive(Default)]
pub struct Capture {
    stamp: u32,
    jobj_base: u32,
    tobj_base: u32,
    sobj_base: u32,
    joints: Vec<Joint>,
    particles: Vec<Particle>,
    tobjs: Vec<TexObj>,
    sobjs: Vec<Sprite>,
    /// The shapes the pass drew, by the how-manyth time this frame each was drawn (a fighter
    /// draws into its shadow's texture and then onto the screen), with the view each drew in:
    /// the one the pass named (inside an instance joint), or the current camera's.
    shapes: FxHashMap<(ShapeKey, u16), ShapeView>,
    /// How many times each shape was drawn, while filling.
    drawn: FxHashMap<ShapeKey, u16>,
    /// Each camera's views in the order the pass drew them, with the shake no screen shake
    /// leaves out of them (`crate::cosmetic`), kept whether or not it's on.
    cameras: Vec<(CObjId, u16, CameraView, Option<Unshake>)>,
    /// Per-camera draw occurrence counts while filling.
    camera_drawn: Vec<(CObjId, u16)>,
    /// Each app-SRT view named, keyed by `(AppSrtId, occurrence)`, for O(1) lookup on blended
    /// frames.
    app_srts: FxHashMap<(AppSrtId, u16), CapturedAppSrt>,
    app_srt_drawn: FxHashMap<AppSrtId, u16>,
    /// The shadow textures' matrices (each shadow camera's projection onto the stage), together
    /// with their image descriptor and pool allocation generation so reused slots never blend.
    shadow_tobjs: Vec<(TObjId, Option<ImageRef>, u16, Mtx34)>,
    /// Laid-out texts drawn in A, keyed by text handle and occurrence count, with their glyph
    /// rectangles packed into `sis_rects`.
    sis_texts: FxHashMap<(TextId, u16), SisText>,
    sis_drawn: FxHashMap<TextId, u16>,
    sis_rects: Vec<[f32; 4]>,
    /// Per-fighter `(id, snap_flags)` captured from this tick: bit 0 is `CLIFF_CATCH` and bit 1
    /// is `held_in_model` (throw-bone attachment), so entering either pose snaps cleanly instead
    /// of interpolating across short snaps (< `JUMP`).
    fighter_snap_flags: Vec<(u32, u8)>,
    /// True when this capture holds a predicted *future* tick (Extrapolate), so chronological
    /// transitions run from live `game` (older) to `self` (newer).
    future: bool,
    /// Whether it holds a tick.
    filled: bool,
    /// The display pass (`SceneLoop::frames_drawn`) this capture was filled from.
    pass: u32,
}

const SNAP_LEDGE: u8 = 1 << 0;
const SNAP_THROW: u8 = 1 << 1;

fn fighter_snap_bits(fp: &melee_sim::game::structs::Fighter) -> u8 {
    let mut bits = 0;
    if fp.motion_id == melee_sim::game::ft::co::ids::ms::CLIFF_CATCH {
        bits |= SNAP_LEDGE;
    }
    if fp.held_in_model {
        bits |= SNAP_THROW;
    }
    bits
}

impl Capture {
    /// Keeps what blending needs of a tick's display pass (an older tick for Interpolate):
    /// `draws` as `game` was left by it.
    pub fn fill(&mut self, game: &Game, draws: &[Draw]) {
        self.fill_inner(game, draws, false);
    }

    /// Keeps what blending needs of a predicted *future* tick's display pass (for Extrapolate):
    /// chronological snap transitions run from live `game` (older) to this capture (newer).
    pub fn fill_future(&mut self, game: &Game, draws: &[Draw]) {
        self.fill_inner(game, draws, true);
    }

    fn fill_inner(&mut self, game: &Game, draws: &[Draw], future: bool) {
        self.future = future;
        self.pass = game.scene.frames_drawn;
        let objs = &game.objs;
        let jobj_base = objs.jobjs.pool.base();
        if jobj_base != self.jobj_base {
            self.joints.clear();
            self.jobj_base = jobj_base;
        }
        let tobj_base = objs.tobjs.pool.base();
        if tobj_base != self.tobj_base {
            self.tobjs.clear();
            self.tobj_base = tobj_base;
        }
        let sobj_base = objs.sobjs.base();
        if sobj_base != self.sobj_base {
            self.sobjs.clear();
            self.sobj_base = sobj_base;
        }
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 {
            // Wrapped: forget every entry rather than mistake an old one for new.
            self.joints.iter_mut().for_each(|j| j.stamp = 0);
            self.particles.iter_mut().for_each(|p| p.stamp = 0);
            self.tobjs.iter_mut().for_each(|t| t.stamp = 0);
            self.sobjs.iter_mut().for_each(|s| s.stamp = 0);
            self.stamp = 1;
        }
        self.shapes.clear();
        self.drawn.clear();
        self.cameras.clear();
        self.camera_drawn.clear();
        self.app_srts.clear();
        self.app_srt_drawn.clear();
        self.shadow_tobjs.clear();
        self.sis_texts.clear();
        self.sis_drawn.clear();
        self.sis_rects.clear();
        self.fighter_snap_flags.clear();
        self.fighter_snap_flags.extend(
            game.fighters
                .iter()
                .map(|(id, fp)| (id, fighter_snap_bits(fp))),
        );
        let mut current = Mtx34::IDENTITY;
        let mut camera = NO_CAMERA;
        let mut camera_key: CameraKey = None;
        for d in draws {
            match d {
                Draw::Camera(c, i) => {
                    let v = objs.display.cameras[usize::from(*i)];
                    current = v.view_mtx;
                    camera = u16::try_from(self.cameras.len()).unwrap_or(NO_CAMERA);
                    let alloc_gen = objs.cobjs.pool.alloc_gen(c.0);
                    let occ = match self.camera_drawn.iter_mut().find(|(x, _)| *x == *c) {
                        Some((_, n)) => {
                            let cur = *n;
                            *n += 1;
                            cur
                        }
                        None => {
                            self.camera_drawn.push((*c, 1));
                            0
                        }
                    };
                    camera_key = Some((*c, alloc_gen, occ));
                    self.cameras
                        .push((*c, alloc_gen, v, Unshake::of(game, *c, &v.view_mtx)));
                }
                Draw::Shape {
                    jobj,
                    dobj,
                    pobj,
                    vmtx,
                    ..
                } => {
                    let key = (*jobj, *dobj, *pobj);
                    let n = self.drawn.entry(key).or_default();
                    let view = ShapeView {
                        named: vmtx.is_some(),
                        view: vmtx.unwrap_or(current),
                        camera,
                        camera_key,
                        gens: [
                            objs.jobjs.pool.alloc_gen(jobj.raw()),
                            objs.dobjs.pool.alloc_gen(dobj.raw()),
                            objs.pobjs.pool.alloc_gen(pobj.raw()),
                        ],
                    };
                    self.shapes.insert((key, *n), view);
                    *n += 1;
                    if *n > 1 {
                        continue;
                    }
                    self.joint(objs, *jobj);
                    if let Some(m) = objs.dobjs.pool.get(dobj.raw()).and_then(|d| d.mobj)
                        && let Some(mo) = objs.mobjs.pool.get(m.raw())
                    {
                        for t in objs.tobjs.chain(mo.tobj) {
                            self.tobj(objs, t);
                        }
                    }
                    match &objs.pobjs[*pobj].u {
                        Binding::Envelopes(envs) => {
                            for j in envs.iter().flatten().filter_map(|e| e.jobj) {
                                self.joint(objs, j);
                            }
                            // The skeleton joint the envelopes are relative to.
                            let skeleton =
                                std::iter::successors(Some(*jobj), |&x| objs.jobjs[x].parent).find(
                                    |&x| {
                                        objs.jobjs[x].flags & (jobj::SKELETON | jobj::SKELETON_ROOT)
                                            != 0
                                    },
                                );
                            if let Some(x) = skeleton {
                                self.joint(objs, x);
                            }
                        }
                        Binding::Skin(Some(s)) => self.joint(objs, *s),
                        _ => {}
                    }
                }
                Draw::SpecularInit { jobj, .. } | Draw::FighterJoint { jobj, .. } => {
                    self.joint(objs, *jobj)
                }
                Draw::AppSrt { srt, view, scale } => {
                    let n = self.app_srt_drawn.entry(*srt).or_default();
                    let occ = *n;
                    *n += 1;
                    self.app_srts.insert(
                        (*srt, occ),
                        CapturedAppSrt {
                            idnum: objs.app_srts[*srt].idnum,
                            view: *view,
                            scale: *scale,
                            camera,
                            camera_key,
                        },
                    );
                }
                Draw::Particles { first, .. } => {
                    let mut cur = *first;
                    while let Some(id) = cur {
                        let p = &objs.particles[id];
                        cur = p.next;
                        // Too small to draw (or NaN, which draws): not drawn, not kept.
                        if p.size < f32::EPSILON {
                            continue;
                        }
                        let slot = id.0 as usize;
                        if self.particles.len() <= slot {
                            self.particles.resize(slot + 1, Particle::default());
                        }
                        self.particles[slot] = Particle {
                            stamp: self.stamp,
                            idnum: p.idnum,
                            bank: p.bank,
                            spawn_gen: objs.particles.spawn_gen(id),
                            motion: ParticleMotion::of(p),
                        };
                    }
                }
                Draw::Shadows { start, len } => {
                    let start = usize::from(*start);
                    for &t in &objs.display.shadow_tobjs[start..start + usize::from(*len)] {
                        if !self.shadow_tobjs.iter().any(|(x, _, _, _)| *x == t) {
                            let o = &objs.tobjs[t];
                            self.shadow_tobjs.push((
                                t,
                                o.imagedesc,
                                objs.tobjs.pool.alloc_gen(t.raw()),
                                o.mtx,
                            ));
                        }
                    }
                }
                Draw::SObj(s) => {
                    let o = &objs.sobjs[s.0];
                    // Hidden sprites and movie/still planes do not blend.
                    if o.flags & 1 == 0
                        && o.flags & 0x10 == 0
                        && let Some(slot) = s.0.checked_sub(self.sobj_base).map(|i| i as usize)
                    {
                        if self.sobjs.len() <= slot {
                            self.sobjs.resize(slot + 1, Sprite::default());
                        }
                        self.sobjs[slot] = Sprite {
                            stamp: self.stamp,
                            alloc_gen: objs.sobjs.alloc_gen(s.0),
                            image: o.image,
                            width: o.width,
                            height: o.height,
                            center_origin: o.flags & 2 != 0,
                            x: o.x,
                            y: o.y,
                            rotation: o.rotation,
                            scale_x: o.scale_x,
                            scale_y: o.scale_y,
                        };
                    }
                }
                Draw::SisText(td) => {
                    let n = self.sis_drawn.entry(td.text).or_default();
                    let occ = *n;
                    *n += 1;
                    let rect_start = self.sis_rects.len() as u32;
                    self.sis_rects.extend(td.glyphs.iter().map(|g| g.rect));
                    self.sis_texts.insert(
                        (td.text, occ),
                        SisText {
                            view: td.view,
                            camera,
                            camera_key,
                            background: td.background.map(|(r, _)| r),
                            z: td.z,
                            codes_hash: glyph_codes_hash(&td.glyphs),
                            rect_start,
                            rect_len: td.glyphs.len() as u32,
                        },
                    );
                }
                _ => {}
            }
        }
        self.filled = true;
    }

    /// Keeps only the cameras: a frame between two ticks then draws everything where B has it,
    /// seen through the blended cameras, as it draws what A didn't (for checks).
    pub fn keep_only_cameras(&mut self) {
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 {
            self.joints.iter_mut().for_each(|j| j.stamp = 0);
            self.particles.iter_mut().for_each(|p| p.stamp = 0);
            self.tobjs.iter_mut().for_each(|t| t.stamp = 0);
            self.sobjs.iter_mut().for_each(|s| s.stamp = 0);
            self.stamp = 1;
        }
        self.shapes.clear();
        self.app_srts.clear();
        self.shadow_tobjs.clear();
        self.sis_texts.clear();
        self.sis_rects.clear();
    }

    /// Forgets the tick it holds: the next frames draw B as it is until it's filled again.
    pub fn clear(&mut self) {
        self.filled = false;
    }

    /// Whether it holds a tick.
    pub fn is_filled(&self) -> bool {
        self.filled
    }

    /// Whether any camera captured from A had screen shake ([`Unshake`]).
    pub fn any_unshake(&self) -> bool {
        self.cameras.iter().any(|(_, _, _, u)| u.is_some())
    }

    /// Whether fighter `f` entered a single-tick pose snap (`CLIFF_CATCH` ledge catch or
    /// `held_in_model` throw-bone attachment) in chronological order between the older and newer
    /// ticks, so blending is suppressed even when the snap distance is below `JUMP`.
    pub fn fighter_snapped(&self, game: &Game, f: melee_sim::game::handles::FighterId) -> bool {
        let Some(fp) = game.fighters.get(f.0) else {
            return false;
        };
        let live_bits = fighter_snap_bits(fp);
        let Some(&(_, cap_bits)) = self.fighter_snap_flags.iter().find(|&&(id, _)| id == f.0)
        else {
            return false;
        };
        let (older, newer) = if self.future {
            (live_bits, cap_bits)
        } else {
            (cap_bits, live_bits)
        };
        (newer & !older) != 0
    }

    fn joint(&mut self, objs: &Objects, j: JObjId) {
        let Some(slot) = j.raw().checked_sub(self.jobj_base).map(|i| i as usize) else {
            return;
        };
        if self.joints.len() <= slot {
            self.joints.resize(slot + 1, Joint::default());
        }
        if self.joints[slot].stamp == self.stamp {
            return;
        }
        let o = &objs.jobjs[j];
        self.joints[slot] = Joint {
            stamp: self.stamp,
            alloc_gen: objs.jobjs.pool.alloc_gen(j.raw()),
            id: o.id,
            mtx: o.mtx,
            rotate_z: o.rotate.z,
        };
    }

    fn joint_of(&self, j: JObjId) -> Option<&Joint> {
        let slot = j.raw().checked_sub(self.jobj_base)? as usize;
        self.joints.get(slot).filter(|x| x.stamp == self.stamp)
    }

    fn tobj(&mut self, objs: &Objects, t: TObjId) {
        let o = &objs.tobjs[t];
        let coord = o.flags & tobj::COORD_MASK;
        if coord == tobj::COORD_TOON || coord == tobj::COORD_SHADOW {
            return;
        }
        let Some(slot) = t.raw().checked_sub(self.tobj_base).map(|i| i as usize) else {
            return;
        };
        if self.tobjs.len() <= slot {
            self.tobjs.resize(slot + 1, TexObj::default());
        }
        if self.tobjs[slot].stamp == self.stamp {
            return;
        }
        self.tobjs[slot] = TexObj {
            stamp: self.stamp,
            alloc_gen: objs.tobjs.pool.alloc_gen(t.raw()),
            imagedesc: o.imagedesc,
            imagetbl: o.imagetbl,
            wrap_s: o.wrap_s,
            wrap_t: o.wrap_t,
            mtx: o.mtx,
        };
    }

    fn tobj_of(&self, t: TObjId) -> Option<&TexObj> {
        let slot = t.raw().checked_sub(self.tobj_base)? as usize;
        self.tobjs.get(slot).filter(|x| x.stamp == self.stamp)
    }

    fn sobj_of(&self, s: SObjId) -> Option<&Sprite> {
        let slot = s.0.checked_sub(self.sobj_base)? as usize;
        self.sobjs.get(slot).filter(|x| x.stamp == self.stamp)
    }
}

/// A frame between two ticks: A's capture and how far toward B (the state drawn) it shows.
#[derive(Clone, Copy)]
pub struct Blend<'a> {
    pub from: &'a Capture,
    /// 0 shows A, 1 shows B; clamped.
    pub t: f32,
}

impl<'a> Blend<'a> {
    /// Whether a shape B draws for the `n`th time this frame (from 0) blends: A drew the same
    /// allocated `(jobj, dobj, pobj)` instance that many times too.
    pub fn has_shape(&self, objs: &Objects, key: ShapeKey, n: u16) -> bool {
        let gens = [
            objs.jobjs.pool.alloc_gen(key.0.raw()),
            objs.dobjs.pool.alloc_gen(key.1.raw()),
            objs.pobjs.pool.alloc_gen(key.2.raw()),
        ];
        self.from
            .shapes
            .get(&(key, n))
            .is_some_and(|v| v.gens == gens)
    }

    /// Whether a joint has A's matrix for blending: A drew something of it or through it, and
    /// it's still the same allocated joint loaded from the same descriptor.
    pub fn has_joint(&self, objs: &Objects, j: JObjId) -> bool {
        self.from.joint_of(j).is_some_and(|a| {
            a.alloc_gen == objs.jobjs.pool.alloc_gen(j.raw()) && a.id == objs.jobjs[j].id
        })
    }

    /// A joint's world matrix at t: blended with A's, or B's where A has none or it jumped.
    pub fn joint(&self, objs: &Objects, j: JObjId) -> Mtx34 {
        self.joint_and_turn(objs, j).0
    }

    /// A joint's world matrix and its rotation about z (a rotating billboard's) at t.
    pub fn joint_and_turn(&self, objs: &Objects, j: JObjId) -> (Mtx34, f32) {
        let b = &objs.jobjs[j];
        match self.from.joint_of(j) {
            Some(a)
                if a.alloc_gen == objs.jobjs.pool.alloc_gen(j.raw())
                    && a.id == b.id
                    && distance(translation(&a.mtx), translation(&b.mtx)) <= JUMP =>
            {
                (
                    blend_mtx(&a.mtx, &b.mtx, self.t),
                    lerp_angle(a.rotate_z, b.rotate.z, self.t),
                )
            }
            _ => (b.mtx, b.rotate.z),
        }
    }

    /// Like [`Blend::joint_and_turn`], reusing cached `(Decomposed::of(a), Decomposed::of(b))`
    /// across subframes (`t = 0.25, 0.5, 0.75`) of the same `(A, B)` tick pair. Bit-identical to
    /// [`Blend::joint_and_turn`].
    pub(crate) fn joint_and_turn_cached(
        &self,
        objs: &Objects,
        j: JObjId,
        cache: &mut JointDecompCache,
    ) -> (Mtx34, f32) {
        let b = &objs.jobjs[j];
        let b_gen = objs.jobjs.pool.alloc_gen(j.raw());
        match self.from.joint_of(j) {
            Some(a)
                if a.alloc_gen == b_gen
                    && a.id == b.id
                    && distance(translation(&a.mtx), translation(&b.mtx)) <= JUMP =>
            {
                let m = if self.t >= 1.0 || (!mtx_finite(&a.mtx) && mtx_finite(&b.mtx)) {
                    b.mtx
                } else if self.t <= 0.0 {
                    a.mtx
                } else {
                    let (da, db) = cache.get_or_compute(
                        objs.jobjs.pool.base(),
                        j,
                        self.from.stamp,
                        a.alloc_gen,
                        b_gen,
                        &a.mtx,
                        &b.mtx,
                    );
                    blend_mtx_with(&a.mtx, &b.mtx, da, db, self.t)
                };
                (m, lerp_angle(a.rotate_z, b.rotate.z, self.t))
            }
            _ => (b.mtx, b.rotate.z),
        }
    }

    /// The view the `n`th drawing of a shape draws in at t, given the view the pass named for
    /// it in B (inside an instance joint), the current camera's as blended and as B has it
    /// (as drawn: B's with any presentation shift applied, as A's then is). Where both ticks drew
    /// it in the current camera, the blended camera's.
    #[allow(clippy::too_many_arguments)]
    pub fn shape_view(
        &self,
        key: ShapeKey,
        n: u16,
        named: Option<Mtx34>,
        current: &Mtx34,
        current_b: &Mtx34,
        current_camera: CameraKey,
        unshake: bool,
        passes: Option<&PassCameras>,
    ) -> Mtx34 {
        match (self.from.shapes.get(&(key, n)), named) {
            (Some(a), _) if (a.named || named.is_some()) && a.camera_key == current_camera => {
                let from = self.unshaken(a.view, a.camera, unshake, passes);
                moving_mtx(&from, &named.unwrap_or(*current_b), self.t)
            }
            (_, Some(b)) => b,
            _ => *current,
        }
    }

    /// Presentation view shift and optional smoothed FOV applied to A's camera `c` when its
    /// display pass drew: prefers the exact recorded `PassCamera` (which includes rollback
    /// smoothing and/or no-screen-shake) and falls back to A's captured `Unshake` when
    /// `no_screen_shake` is enabled.
    fn a_camera_adjust(
        &self,
        c: CObjId,
        alloc_gen: u16,
        shake: Option<Unshake>,
        no_screen_shake: bool,
        passes: Option<&PassCameras>,
    ) -> (Option<Unshake>, Option<f32>) {
        if let Some(kept) = passes.and_then(|p| p.for_pass(self.from.pass, c, alloc_gen)) {
            return (kept.unshake, kept.drawn_fov);
        }
        (no_screen_shake.then_some(shake).flatten(), None)
    }

    /// A view A derived from its camera at `camera` (its place in the capture's cameras), or
    /// the camera's own, with that camera's presentation shift (no-screen-shake and/or rollback
    /// smoothing) applied.
    fn unshaken(
        &self,
        view: Mtx34,
        camera: u16,
        unshake: bool,
        passes: Option<&PassCameras>,
    ) -> Mtx34 {
        let shift =
            self.from
                .cameras
                .get(usize::from(camera))
                .and_then(|&(c, alloc_gen, _, shake)| {
                    self.a_camera_adjust(c, alloc_gen, shake, unshake, passes).0
                });
        match shift {
            Some(u) => u.derived(&view),
            None => view,
        }
    }

    /// The `n`th view camera `c` draws in this frame (from 0), at t, from `b` as B draws it
    /// (with its presentation shift and FOV applied, as A's then is): none on a cut, if `c`'s
    /// pool slot was reallocated between ticks, or where A drew the camera fewer times.
    pub fn camera(
        &self,
        objs: &Objects,
        c: CObjId,
        n: u16,
        b: &CameraView,
        unshake: bool,
        passes: Option<&PassCameras>,
    ) -> Option<CameraView> {
        let cur_gen = objs.cobjs.pool.alloc_gen(c.0);
        let (_, alloc_gen, a, shake) = self
            .from
            .cameras
            .iter()
            .filter(|(x, alloc_gen, ..)| *x == c && *alloc_gen == cur_gen)
            .nth(usize::from(n))?;
        let mut a = *a;
        let (shift, drawn_fov) = self.a_camera_adjust(c, *alloc_gen, *shake, unshake, passes);
        if let Some(u) = shift {
            a.view_mtx = u.camera(&a.view_mtx);
        }
        if let Some(fov) = drawn_fov {
            a.projection[0] = fov;
        }
        blend_camera(&a, b, self.t)
    }

    /// The `n`th view named for app-SRT `srt` this frame, at t (`view` as B draws it, with its
    /// camera's presentation shift applied, as A's then is).
    #[allow(clippy::too_many_arguments)]
    pub fn app_srt(
        &self,
        srt: AppSrtId,
        idnum: u16,
        n: u16,
        view: &Mtx34,
        scale: [f32; 2],
        current_camera: CameraKey,
        unshake: bool,
        passes: Option<&PassCameras>,
    ) -> (Mtx34, [f32; 2]) {
        match self.from.app_srts.get(&(srt, n)) {
            Some(&a) if a.idnum == idnum && a.camera_key == current_camera => (
                moving_mtx(
                    &self.unshaken(a.view, a.camera, unshake, passes),
                    view,
                    self.t,
                ),
                [
                    lerp(a.scale[0], scale[0], self.t),
                    lerp(a.scale[1], scale[1], self.t),
                ],
            ),
            _ => (*view, scale),
        }
    }

    /// A particle's motion at t: blended with A's, or B's where A didn't draw it, it's
    /// another particle in the slot, or it jumped.
    pub fn particle(
        &self,
        id: ParticleId,
        idnum: u16,
        bank: u8,
        spawn_gen: u32,
        b: ParticleMotion,
    ) -> ParticleMotion {
        match self.from.particles.get(id.0 as usize) {
            Some(a)
                if a.stamp == self.from.stamp
                    && a.idnum == idnum
                    && a.bank == bank
                    && a.spawn_gen == spawn_gen
                    && distance(a.motion.pos, b.pos) <= JUMP =>
            {
                let (a, t) = (a.motion, self.t);
                ParticleMotion {
                    pos: lerp_vec(a.pos, b.pos, t),
                    vel: lerp_vec(a.vel, b.vel, t),
                    size: lerp(a.size, b.size, t),
                    // Particle rotation is accumulated unwrapped in melee-sim (not normalized to
                    // +/-pi), so direct linear interpolation preserves fast >pi/tick spins.
                    rotate: lerp(a.rotate, b.rotate, t),
                }
            }
            _ => b,
        }
    }

    /// A shadow texture's matrix at t (its camera's projection onto the stage), snapping to B if
    /// the shadow's TObj slot was reallocated or its image changed.
    pub fn shadow_tobj(&self, objs: &Objects, t: TObjId, b: &Mtx34) -> Mtx34 {
        let cur_img = objs.tobjs[t].imagedesc;
        let cur_gen = objs.tobjs.pool.alloc_gen(t.raw());
        match self
            .from
            .shadow_tobjs
            .iter()
            .find(|(x, img, alloc_gen, _)| *x == t && *img == cur_img && *alloc_gen == cur_gen)
        {
            Some((_, _, _, a)) => lerp_mtx(a, b, self.t),
            None => *b,
        }
    }

    /// A texture object's UV matrix at t: blended when A drew the same `TObj` with the same image
    /// (or shared flipbook `imagetbl`) and wrap modes and its UV motion is continuous (unwrapping
    /// periodic `GX_REPEAT` and `GX_MIRROR` loop seams), else B's.
    pub fn tobj(&self, objs: &Objects, t: TObjId) -> Mtx34 {
        let b = &objs.tobjs[t];
        if self.t >= 1.0 {
            return b.mtx;
        }
        let Some(a) = self.from.tobj_of(t) else {
            return b.mtx;
        };
        if a.alloc_gen != objs.tobjs.pool.alloc_gen(t.raw()) {
            return b.mtx;
        }
        let same_tex =
            a.imagedesc == b.imagedesc || (a.imagetbl.is_some() && a.imagetbl == b.imagetbl);
        if !same_tex || a.wrap_s != b.wrap_s || a.wrap_t != b.wrap_t {
            return b.mtx;
        }
        if a.mtx == b.mtx {
            return b.mtx;
        }
        blend_tobj_mtx(&a.mtx, &b.mtx, b.wrap_s, b.wrap_t, self.t)
    }

    /// A 2D sprite's `(x, y, rotation, scale_x, scale_y)` at t: blended when A drew the same
    /// `SObj` with the same image, size, and origin mode and its motion is continuous, else B's.
    pub fn sobj(&self, objs: &Objects, s: SObjId, b: &SObj) -> (f32, f32, f32, f32, f32) {
        let own = (b.x, b.y, b.rotation, b.scale_x, b.scale_y);
        if self.t >= 1.0 || b.flags & 0x10 != 0 {
            return own;
        }
        let Some(a) = self.from.sobj_of(s) else {
            return own;
        };
        if a.alloc_gen != objs.sobjs.alloc_gen(s.0)
            || a.image != b.image
            || a.width != b.width
            || a.height != b.height
            || a.center_origin != (b.flags & 2 != 0)
        {
            return own;
        }
        if exceeds((b.x - a.x).hypot(b.y - a.y), SOBJ_JUMP) {
            return own;
        }
        let drot = shortest_angle(a.rotation, b.rotation);
        if exceeds(drot.abs(), SOBJ_ANGLE_JUMP) {
            return own;
        }
        if a.scale_x * b.scale_x < 0.0 || a.scale_y * b.scale_y < 0.0 {
            return own;
        }
        if self.t <= 0.0 {
            return (a.x, a.y, a.rotation, a.scale_x, a.scale_y);
        }
        (
            lerp(a.x, b.x, self.t),
            lerp(a.y, b.y, self.t),
            a.rotation + drot * self.t,
            lerp(a.scale_x, b.scale_x, self.t),
            lerp(a.scale_y, b.scale_y, self.t),
        )
    }

    /// A laid-out `SisText`'s blended 3D view, background, depth, and glyph source for its `n`th
    /// drawing this frame (`b_view` as B draws it, with its camera's presentation shift applied,
    /// as A's then is): none when t >= 1 or A did not draw it.
    pub fn sis_text(
        &self,
        d: &TextDraw,
        b_view: Option<Mtx34>,
        n: u16,
        current_camera: CameraKey,
        unshake: bool,
        passes: Option<&PassCameras>,
    ) -> Option<BlendedSisText<'a>> {
        if self.t >= 1.0 {
            return None;
        }
        let a = self.from.sis_texts.get(&(d.text, n))?;
        if a.camera_key != current_camera {
            return None;
        }
        let view = match (a.view, b_view) {
            (Some(av), Some(bv)) => {
                let from = self.unshaken(av, a.camera, unshake, passes);
                Some(moving_mtx(&from, &bv, self.t))
            }
            _ => b_view,
        };
        let same_content = a.rect_len as usize == d.glyphs.len()
            && a.codes_hash == glyph_codes_hash(&d.glyphs)
            && (d.z - a.z).abs() <= JUMP;
        let a_rects =
            &self.from.sis_rects[a.rect_start as usize..(a.rect_start + a.rect_len) as usize];
        let continuous_glyphs = same_content
            && a_rects
                .iter()
                .zip(&d.glyphs)
                .all(|(&ar, bg)| rect_distance(ar, bg.rect) <= TEXT_JUMP);
        let continuous_bg = match (a.background, d.background) {
            (Some(abg), Some((bbg, _))) => rect_distance(abg, bbg) <= TEXT_JUMP,
            (None, None) => true,
            _ => false,
        };
        if continuous_glyphs && continuous_bg {
            let background = match (a.background, d.background) {
                (Some(abg), Some((bbg, _))) => Some(lerp_rect(abg, bbg, self.t)),
                (_, Some((bbg, _))) => Some(bbg),
                _ => None,
            };
            Some(BlendedSisText {
                view,
                background,
                z: lerp(a.z, d.z, self.t),
                from_rects: Some(a_rects),
                t: self.t,
            })
        } else {
            Some(BlendedSisText {
                view,
                background: d.background.map(|(r, _)| r),
                z: d.z,
                from_rects: None,
                t: self.t,
            })
        }
    }
}

/// Blends a `TObj` UV matrix from `a` to `b` at `t`, unwrapping periodic `GX_REPEAT` (period 1)
/// and `GX_MIRROR` (period 2) translation loops and snapping on discrete UV jumps or flips.
pub fn blend_tobj_mtx(a: &Mtx34, b: &Mtx34, wrap_s: u32, wrap_t: u32, t: f32) -> Mtx34 {
    if t >= 1.0 {
        return *b;
    }
    let linear_same = (0..3).all(|r| (0..3).all(|c| a.m[r][c] == b.m[r][c]));
    if linear_same {
        let mut a_eff = [a.m[0][3], a.m[1][3], a.m[2][3]];
        for (axis, wrap) in [(0usize, wrap_s), (1usize, wrap_t)] {
            let raw_d = b.m[axis][3] - a.m[axis][3];
            if exceeds(raw_d.abs(), TOBJ_UV_JUMP) {
                let period = match wrap {
                    GX_REPEAT => Some(1.0_f32),
                    GX_MIRROR => Some(2.0_f32),
                    _ => None,
                };
                if let Some(p) = period {
                    let unwrapped_d = raw_d - (raw_d / p).round() * p;
                    if !exceeds(unwrapped_d.abs(), TOBJ_UV_JUMP) {
                        a_eff[axis] = b.m[axis][3] - unwrapped_d;
                    } else {
                        return *b;
                    }
                } else {
                    return *b;
                }
            }
        }
        if exceeds((b.m[2][3] - a.m[2][3]).abs(), TOBJ_UV_JUMP) {
            return *b;
        }
        if t <= 0.0 {
            return *a;
        }
        let mut m = *b;
        for (axis, a_val) in a_eff.into_iter().enumerate() {
            m.m[axis][3] = lerp(a_val, b.m[axis][3], t);
        }
        return m;
    }
    // Animated scale or rotation in the UV matrix: snap on large jumps or UV mirror flips.
    if (0..3).any(|r| exceeds((b.m[r][3] - a.m[r][3]).abs(), TOBJ_UV_JUMP)) {
        return *b;
    }
    let det2 = |m: &Mtx34| m.m[0][0] * m.m[1][1] - m.m[0][1] * m.m[1][0];
    if det2(a) * det2(b) < 0.0 {
        return *b;
    }
    for r in 0..3 {
        for c in 0..3 {
            let lim = 0.5 * a.m[r][c].abs().max(b.m[r][c].abs()).max(1.0);
            if exceeds((b.m[r][c] - a.m[r][c]).abs(), lim) {
                return *b;
            }
        }
    }
    blend_mtx(a, b, t)
}

/// Whether `v` is non-finite (NaN/infinity) or strictly greater than `lim`.
fn exceeds(v: f32, lim: f32) -> bool {
    !v.is_finite() || v > lim
}

/// Component-wise lerp of a 2D quad `[left, top, right, bottom]`.
pub fn lerp_rect(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    if t <= 0.0 {
        a
    } else if t >= 1.0 {
        b
    } else {
        [
            lerp(a[0], b[0], t),
            lerp(a[1], b[1], t),
            lerp(a[2], b[2], t),
            lerp(a[3], b[3], t),
        ]
    }
}

fn rect_distance(a: [f32; 4], b: [f32; 4]) -> f32 {
    let tl = (b[0] - a[0]).hypot(b[1] - a[1]);
    let br = (b[2] - a[2]).hypot(b[3] - a[3]);
    tl.max(br)
}

fn shortest_angle(a: f32, b: f32) -> f32 {
    let tau = std::f32::consts::TAU;
    let d = (b - a) % tau;
    if d > std::f32::consts::PI {
        d - tau
    } else if d < -std::f32::consts::PI {
        d + tau
    } else {
        d
    }
}

fn lerp_angle(a: f32, b: f32, t: f32) -> f32 {
    if !a.is_finite() || !b.is_finite() || t >= 1.0 {
        return b;
    }
    if t <= 0.0 {
        return a;
    }
    a + shortest_angle(a, b) * t
}

fn mtx_finite(m: &Mtx34) -> bool {
    m.m.iter().flatten().all(|v| v.is_finite())
}

fn camera_finite(c: &CameraView) -> bool {
    mtx_finite(&c.view_mtx)
        && c.projection.iter().all(|v| v.is_finite())
        && c.near.is_finite()
        && c.far.is_finite()
}

fn glyph_codes_hash(glyphs: &[Glyph]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64 ^ (glyphs.len() as u64);
    for g in glyphs {
        h ^= u64::from(g.code);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Whether camera `c` (whose remaining draws start at `after`) draws something made to cover
/// the whole 640 by 480 screen, which widescreen stretches to the picture's edges rather than
/// widening and which blending leaves untouched: the background flash's (`lbbgflash.c`), whose
/// color and wipes are 640 by 480 quads seen by a camera framing exactly that, and the
/// single-player clear screen's blur (`lbspdisplay.c`), which draws back a 640 by 480 copy of
/// the widened frame.
pub fn fills_screen(game: &Game, c: CObjId, after: &[Draw]) -> bool {
    if game.bgflash.data.camera.is_some_and(|g| {
        !game.world.gobjs.is_free(g.0) && game.world.gobj(g).obj == Some(Obj::CObj(c))
    }) {
        return true;
    }
    for d in after {
        match d {
            Draw::Camera(..) | Draw::EndCamera => return false,
            Draw::Blur { .. } => return true,
            _ => {}
        }
    }
    false
}

/// Whether camera `c`'s draws (starting at `after`) blend: every camera across the game (the
/// game camera, the in-match HUD, results winner and portrait copy cameras, menus, CSS/SSS,
/// trophies, 1P scenes, shadows, reflection, stadium screen and magnifier bubbles), except
/// full-screen wipes and post-process copies ([`fills_screen`]).
pub fn camera_blends(game: &Game, c: CObjId, after: &[Draw]) -> bool {
    !fills_screen(game, c, after)
}

/// The game camera's CObj (`Camera_Create`'s), none when it went with its scene's heap: the
/// camera keeps naming its GObj after a scene change frees it (the original keeps the dangling
/// pointer), and the attract match's first tick after the title's movie is drawn with it so.
pub fn game_camera(game: &Game) -> Option<CObjId> {
    let g = game.camera.gobj()?;
    match game.world.gobjs.get(g.0)?.obj {
        Some(Obj::CObj(c)) => Some(c),
        _ => None,
    }
}

pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    if t <= 0.0 {
        a
    } else if t >= 1.0 {
        b
    } else {
        a + (b - a) * t
    }
}

fn lerp_vec(a: Vec3, b: Vec3, t: f32) -> Vec3 {
    Vec3::new(lerp(a.x, b.x, t), lerp(a.y, b.y, t), lerp(a.z, b.z, t))
}

fn distance(a: Vec3, b: Vec3) -> f32 {
    let (x, y, z) = (b.x - a.x, b.y - a.y, b.z - a.z);
    (x * x + y * y + z * z).sqrt()
}

fn translation(m: &Mtx34) -> Vec3 {
    Vec3::new(m.m[0][3], m.m[1][3], m.m[2][3])
}

/// Component by component.
pub fn lerp_mtx(a: &Mtx34, b: &Mtx34, t: f32) -> Mtx34 {
    if t <= 0.0 {
        return *a;
    }
    if t >= 1.0 {
        return *b;
    }
    let mut m = *b;
    for (r, row) in m.m.iter_mut().enumerate() {
        for (c, x) in row.iter_mut().enumerate() {
            *x = lerp(a.m[r][c], b.m[r][c], t);
        }
    }
    m
}

/// A moving object's matrix at t: B's if it moved more than [`JUMP`], else [`blend_mtx`].
pub fn moving_mtx(a: &Mtx34, b: &Mtx34, t: f32) -> Mtx34 {
    if exceeds(distance(translation(a), translation(b)), JUMP) {
        *b
    } else {
        blend_mtx(a, b, t)
    }
}

/// An affine matrix at t between `a` and `b`: rotation slerped, scale and shear and
/// translation lerped (see the module's notes); component by component where either is too
/// degenerate to decompose; B's where the handedness differs.
pub fn blend_mtx(a: &Mtx34, b: &Mtx34, t: f32) -> Mtx34 {
    if t >= 1.0 {
        return *b;
    }
    if !mtx_finite(a) && mtx_finite(b) {
        return *b;
    }
    if t <= 0.0 {
        return *a;
    }
    blend_mtx_with(a, b, Decomposed::of(a), Decomposed::of(b), t)
}

fn blend_mtx_with(
    a: &Mtx34,
    b: &Mtx34,
    da: Option<Decomposed>,
    db: Option<Decomposed>,
    t: f32,
) -> Mtx34 {
    let (Some(da), Some(db)) = (da, db) else {
        return lerp_mtx(a, b, t);
    };
    if da.mirrored != db.mirrored {
        return *b;
    }
    let q = slerp(da.q, db.q, t);
    let u: [f32; 6] = std::array::from_fn(|i| lerp(da.u[i], db.u[i], t));
    let tr = lerp_vec(translation(a), translation(b), t);
    compose(q, u, tr)
}

fn mtx_bits(m: &Mtx34) -> [[u32; 4]; 3] {
    std::array::from_fn(|r| std::array::from_fn(|c| m.m[r][c].to_bits()))
}

#[derive(Clone, Copy, Default)]
struct JointDecompEntry {
    capture_stamp: u32,
    a_alloc_gen: u16,
    b_alloc_gen: u16,
    a_bits: [[u32; 4]; 3],
    b_bits: [[u32; 4]; 3],
    da: Option<Decomposed>,
    db: Option<Decomposed>,
}

/// Cross-subframe cache of `Decomposed::of` pairs for blended joints so high-refresh subframes
/// (`t = 0.25, 0.5, 0.75`) between the same `(A, B)` tick pair avoid repeating Gram-Schmidt and
/// quaternion extraction.
#[derive(Default)]
pub(crate) struct JointDecompCache {
    base: u32,
    entries: Vec<JointDecompEntry>,
}

impl JointDecompCache {
    #[allow(clippy::too_many_arguments)]
    fn get_or_compute(
        &mut self,
        base: u32,
        j: JObjId,
        capture_stamp: u32,
        a_alloc_gen: u16,
        b_alloc_gen: u16,
        a: &Mtx34,
        b: &Mtx34,
    ) -> (Option<Decomposed>, Option<Decomposed>) {
        if base != self.base {
            self.entries.clear();
            self.base = base;
        }
        let Some(slot) = j.raw().checked_sub(base).map(|i| i as usize) else {
            return (Decomposed::of(a), Decomposed::of(b));
        };
        let a_bits = mtx_bits(a);
        let b_bits = mtx_bits(b);
        if let Some(e) = self.entries.get(slot)
            && e.capture_stamp == capture_stamp
            && e.a_alloc_gen == a_alloc_gen
            && e.b_alloc_gen == b_alloc_gen
            && e.a_bits == a_bits
            && e.b_bits == b_bits
        {
            return (e.da, e.db);
        }
        let da = Decomposed::of(a);
        let db = Decomposed::of(b);
        if self.entries.len() <= slot {
            self.entries.resize(slot + 1, JointDecompEntry::default());
        }
        self.entries[slot] = JointDecompEntry {
            capture_stamp,
            a_alloc_gen,
            b_alloc_gen,
            a_bits,
            b_bits,
            da,
            db,
        };
        (da, db)
    }
}

/// A camera's view at t, or none on a cut (see the module's notes).
pub fn blend_camera(a: &CameraView, b: &CameraView, t: f32) -> Option<CameraView> {
    if a.projection_type != b.projection_type {
        return None;
    }
    if t >= 1.0 {
        return Some(*b);
    }
    if !camera_finite(a) || !camera_finite(b) {
        return None;
    }
    let (da, db) = (Decomposed::of(&a.view_mtx), Decomposed::of(&b.view_mtx));
    let mut v = *b;
    match (da, db) {
        (Some(da), Some(db)) if da.mirrored != db.mirrored => return None,
        (Some(da), Some(db)) => {
            let (ea, eb) = (da.eye(&a.view_mtx)?, db.eye(&b.view_mtx)?);
            let dot = quat_dot(da.q, db.q).abs().min(1.0);
            if exceeds(distance(ea, eb), CUT_DISTANCE) || exceeds(2.0 * dot.acos(), CUT_ANGLE) {
                return None;
            }
            if t <= 0.0 {
                return Some(CameraView {
                    viewport: b.viewport,
                    scissor: b.scissor,
                    ..*a
                });
            }
            let q = slerp(da.q, db.q, t);
            let u: [f32; 6] = std::array::from_fn(|i| lerp(da.u[i], db.u[i], t));
            let eye = lerp_vec(ea, eb, t);
            // The view's translation puts the eye at the origin: -M eye.
            let m = compose(q, u, Vec3::default());
            let r = m.rotate(eye);
            v.view_mtx = m;
            v.view_mtx.m[0][3] = -r.x;
            v.view_mtx.m[1][3] = -r.y;
            v.view_mtx.m[2][3] = -r.z;
        }
        _ => {
            if exceeds(
                distance(translation(&a.view_mtx), translation(&b.view_mtx)),
                CUT_DISTANCE,
            ) {
                return None;
            }
            if t <= 0.0 {
                return Some(CameraView {
                    viewport: b.viewport,
                    scissor: b.scissor,
                    ..*a
                });
            }
            v.view_mtx = lerp_mtx(&a.view_mtx, &b.view_mtx, t);
        }
    }
    for i in 0..4 {
        v.projection[i] = lerp(a.projection[i], b.projection[i], t);
    }
    v.near = lerp(a.near, b.near, t);
    v.far = lerp(a.far, b.far, t);
    Some(v)
}

/// A 3 by 3 linear part as a rotation (quaternion `q`) times an upper triangular `u`
/// (`u00 u01 u02 u11 u12 u22`), with the third axis's sign moved into `u22` when `mirrored`.
#[derive(Clone, Copy, Debug)]
struct Decomposed {
    q: [f32; 4],
    u: [f32; 6],
    mirrored: bool,
}

/// Smaller than this (relative to the first axis, at least 1), an axis counts as collapsed.
const DEGENERATE: f32 = 1e-6;

/// Whether an axis of length `len` is long enough to decompose, `first` the first axis's.
fn kept(len: f32, first: f32) -> bool {
    len.is_finite() && len > DEGENERATE * first.max(1.0)
}

impl Decomposed {
    fn of(m: &Mtx34) -> Option<Decomposed> {
        let col = |c: usize| [m.m[0][c], m.m[1][c], m.m[2][c]];
        let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let len = |a: [f32; 3]| dot(a, a).sqrt();
        let sub =
            |a: [f32; 3], b: [f32; 3], s: f32| [a[0] - b[0] * s, a[1] - b[1] * s, a[2] - b[2] * s];
        let div = |a: [f32; 3], s: f32| [a[0] / s, a[1] / s, a[2] / s];
        let (c0, c1, c2) = (col(0), col(1), col(2));
        let u00 = len(c0);
        if !kept(u00, 1.0) {
            return None;
        }
        let q0 = div(c0, u00);
        let u01 = dot(q0, c1);
        let v1 = sub(c1, q0, u01);
        let u11 = len(v1);
        if !kept(u11, u00) {
            return None;
        }
        let q1 = div(v1, u11);
        let u02 = dot(q0, c2);
        let u12 = dot(q1, c2);
        let v2 = sub(sub(c2, q0, u02), q1, u12);
        let mut u22 = len(v2);
        if !kept(u22, u00) {
            return None;
        }
        let mut q2 = div(v2, u22);
        let cross = [
            q0[1] * q1[2] - q0[2] * q1[1],
            q0[2] * q1[0] - q0[0] * q1[2],
            q0[0] * q1[1] - q0[1] * q1[0],
        ];
        let mirrored = dot(cross, q2) < 0.0;
        if mirrored {
            q2 = [-q2[0], -q2[1], -q2[2]];
            u22 = -u22;
        }
        let q = quat_from_columns(q0, q1, q2);
        if !q.iter().all(|x| x.is_finite()) {
            return None;
        }
        Some(Decomposed {
            q,
            u: [u00, u01, u02, u11, u12, u22],
            mirrored,
        })
    }

    /// Where the camera whose view `m` is sits: `-M⁻¹ T`.
    fn eye(&self, m: &Mtx34) -> Option<Vec3> {
        let mut linear = *m;
        for r in 0..3 {
            linear.m[r][3] = 0.0;
        }
        let inv = linear.inverse()?;
        let p = inv.rotate(translation(m));
        Some(Vec3::new(-p.x, -p.y, -p.z))
    }
}

/// The rotation whose columns are `x`, `y` and `z` as a unit quaternion `[x, y, z, w]`.
fn quat_from_columns(x: [f32; 3], y: [f32; 3], z: [f32; 3]) -> [f32; 4] {
    // m[r][c]: row r of column c.
    let m = [[x[0], y[0], z[0]], [x[1], y[1], z[1]], [x[2], y[2], z[2]]];
    let trace = m[0][0] + m[1][1] + m[2][2];
    let q = if trace > 0.0 {
        let s = (trace + 1.0).sqrt() * 2.0;
        [
            (m[2][1] - m[1][2]) / s,
            (m[0][2] - m[2][0]) / s,
            (m[1][0] - m[0][1]) / s,
            0.25 * s,
        ]
    } else if m[0][0] > m[1][1] && m[0][0] > m[2][2] {
        let s = (1.0 + m[0][0] - m[1][1] - m[2][2]).sqrt() * 2.0;
        [
            0.25 * s,
            (m[0][1] + m[1][0]) / s,
            (m[0][2] + m[2][0]) / s,
            (m[2][1] - m[1][2]) / s,
        ]
    } else if m[1][1] > m[2][2] {
        let s = (1.0 + m[1][1] - m[0][0] - m[2][2]).sqrt() * 2.0;
        [
            (m[0][1] + m[1][0]) / s,
            0.25 * s,
            (m[1][2] + m[2][1]) / s,
            (m[0][2] - m[2][0]) / s,
        ]
    } else {
        let s = (1.0 + m[2][2] - m[0][0] - m[1][1]).sqrt() * 2.0;
        [
            (m[0][2] + m[2][0]) / s,
            (m[1][2] + m[2][1]) / s,
            0.25 * s,
            (m[1][0] - m[0][1]) / s,
        ]
    };
    normalize(q)
}

fn normalize(q: [f32; 4]) -> [f32; 4] {
    let n = quat_dot(q, q).sqrt();
    [q[0] / n, q[1] / n, q[2] / n, q[3] / n]
}

fn quat_dot(a: [f32; 4], b: [f32; 4]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3]
}

/// Spherical interpolation the shorter way round.
fn slerp(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    let mut d = quat_dot(a, b);
    let b = if d < 0.0 {
        d = -d;
        [-b[0], -b[1], -b[2], -b[3]]
    } else {
        b
    };
    if d > 0.9995 {
        return normalize(std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t));
    }
    let theta = d.min(1.0).acos();
    let s = theta.sin();
    let (wa, wb) = (((1.0 - t) * theta).sin() / s, (t * theta).sin() / s);
    normalize(std::array::from_fn(|i| a[i] * wa + b[i] * wb))
}

/// `R(q) U` with translation `tr`.
fn compose(q: [f32; 4], u: [f32; 6], tr: Vec3) -> Mtx34 {
    let [x, y, z, w] = q;
    let r = [
        [
            1.0 - 2.0 * (y * y + z * z),
            2.0 * (x * y - z * w),
            2.0 * (x * z + y * w),
        ],
        [
            2.0 * (x * y + z * w),
            1.0 - 2.0 * (x * x + z * z),
            2.0 * (y * z - x * w),
        ],
        [
            2.0 * (x * z - y * w),
            2.0 * (y * z + x * w),
            1.0 - 2.0 * (x * x + y * y),
        ],
    ];
    let [u00, u01, u02, u11, u12, u22] = u;
    let mut m = Mtx34::default();
    for (i, row) in r.iter().enumerate() {
        m.m[i][0] = row[0] * u00;
        m.m[i][1] = row[0] * u01 + row[1] * u11;
        m.m[i][2] = row[0] * u02 + row[1] * u12 + row[2] * u22;
        m.m[i][3] = [tr.x, tr.y, tr.z][i];
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;
    use melee_sim::hsd::cobj;
    use melee_sim::mtx::Axis;

    fn close(a: &Mtx34, b: &Mtx34, eps: f32) -> bool {
        (0..3).all(|r| (0..4).all(|c| (a.m[r][c] - b.m[r][c]).abs() <= eps))
    }

    fn trs(x: f32, angle: f32, s: [f32; 3]) -> Mtx34 {
        let mut m = Mtx34::rotation(Axis::Y, angle).concat(&Mtx34::scale(s[0], s[1], s[2]));
        m.m[0][3] = x;
        m.m[1][3] = 2.0;
        m.m[2][3] = -3.0;
        m
    }

    #[test]
    fn decomposing_and_composing_gives_the_matrix_back() {
        let mut sheared = trs(1.0, 0.7, [1.5, 0.5, 2.0]);
        sheared.m[0][1] += 0.3;
        let mut mirrored = trs(-4.0, 2.5, [1.0, 1.0, 1.0]);
        for r in 0..3 {
            mirrored.m[r][0] = -mirrored.m[r][0];
        }
        for m in [
            trs(1.0, 0.0, [1.0; 3]),
            trs(5.0, 3.0, [0.2, 3.0, 1.0]),
            sheared,
            mirrored,
        ] {
            let d = Decomposed::of(&m).expect("a decomposition");
            assert!(
                close(&compose(d.q, d.u, translation(&m)), &m, 1e-5),
                "{m:?}"
            );
        }
    }

    #[test]
    fn the_ends_are_exact_and_a_turn_keeps_its_length() {
        let a = trs(0.0, 0.0, [2.0; 3]);
        let b = trs(4.0, std::f32::consts::FRAC_PI_2, [2.0; 3]);
        assert_eq!(blend_mtx(&a, &b, 0.0), a);
        assert_eq!(blend_mtx(&a, &b, 1.0), b);
        let mid = blend_mtx(&a, &b, 0.5);
        assert!(close(
            &mid,
            &trs(2.0, std::f32::consts::FRAC_PI_4, [2.0; 3]),
            1e-5
        ));
        // Lerping the components would have shrunk it to cos 45 degrees.
        let lerped = lerp_mtx(&a, &b, 0.5);
        let col0 = |m: &Mtx34| (m.m[0][0].powi(2) + m.m[1][0].powi(2) + m.m[2][0].powi(2)).sqrt();
        assert!((col0(&mid) - 2.0).abs() < 1e-5);
        assert!((col0(&lerped) - 2.0 * std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-5);
    }

    #[test]
    fn collapsed_matrices_lerp_and_flips_snap() {
        let a = trs(0.0, 0.0, [0.0; 3]);
        let b = trs(2.0, 0.0, [1.0; 3]);
        assert!(close(&blend_mtx(&a, &b, 0.5), &lerp_mtx(&a, &b, 0.5), 0.0));
        let mut flipped = b;
        for r in 0..3 {
            flipped.m[r][2] = -flipped.m[r][2];
        }
        assert_eq!(blend_mtx(&b, &flipped, 0.5), flipped);
    }

    #[test]
    fn jumps_snap() {
        let a = trs(0.0, 0.0, [1.0; 3]);
        let near = trs(JUMP * 0.9, 0.0, [1.0; 3]);
        let far = trs(JUMP * 1.1, 0.0, [1.0; 3]);
        assert!((moving_mtx(&a, &near, 0.5).m[0][3] - JUMP * 0.45).abs() < 1e-4);
        assert_eq!(moving_mtx(&a, &far, 0.5), far);
    }

    fn camera(eye: Vec3, yaw: f32, fov: f32) -> CameraView {
        // A view looking along -z turned by `yaw`, from `eye`.
        let r = Mtx34::rotation(Axis::Y, -yaw);
        let p = r.rotate(eye);
        let mut view = r;
        view.m[0][3] = -p.x;
        view.m[1][3] = -p.y;
        view.m[2][3] = -p.z;
        CameraView {
            viewport: [0.0, 640.0, 0.0, 480.0],
            scissor: [0, 640, 0, 480],
            projection_type: cobj::PERSPECTIVE,
            projection: [fov, 1.2, 0.0, 0.0],
            near: 1.0,
            far: 1000.0,
            view_mtx: view,
        }
    }

    #[test]
    fn cameras_move_their_eye_in_a_line_and_cuts_snap() {
        let a = camera(Vec3::new(0.0, 10.0, 100.0), 0.0, 30.0);
        let b = camera(Vec3::new(10.0, 10.0, 90.0), 0.2, 40.0);
        assert_eq!(blend_camera(&a, &b, 0.0), Some(a));
        let narrow = CameraView {
            viewport: [0.0, 320.0, 0.0, 480.0],
            ..b
        };
        let from_a = blend_camera(&a, &narrow, 0.0).expect("no cut");
        assert_eq!(
            (from_a.view_mtx, from_a.viewport),
            (a.view_mtx, narrow.viewport)
        );
        assert_eq!(blend_camera(&a, &b, 1.0), Some(b));
        let mid = blend_camera(&a, &b, 0.5).expect("no cut");
        let want = camera(Vec3::new(5.0, 10.0, 95.0), 0.1, 35.0);
        assert!(close(&mid.view_mtx, &want.view_mtx, 1e-4), "{mid:?}");
        assert_eq!(mid.projection[0], 35.0);
        let moved = camera(Vec3::new(0.0, 10.0, 100.0 - CUT_DISTANCE - 1.0), 0.0, 30.0);
        assert_eq!(blend_camera(&a, &moved, 0.5), None);
        let turned = camera(Vec3::new(0.0, 10.0, 100.0), CUT_ANGLE + 0.05, 30.0);
        assert_eq!(blend_camera(&a, &turned, 0.5), None);
        let ortho = CameraView {
            projection_type: cobj::ORTHO,
            ..b
        };
        assert_eq!(blend_camera(&a, &ortho, 0.5), None);
    }

    /// The snap rules for joints: what A drew blends; a shape A didn't draw (spawned or shown
    /// this tick), a joint that jumped and a handle reused by another joint take B's.
    #[test]
    fn spawned_reused_and_jumping_joints_snap() {
        use melee_data::archive::ArchiveId;
        use melee_sim::hsd::jobj::JObj;
        use melee_sim::hsd::pobj::PObj;
        let mut game = Game::default();
        let objs = &mut game.objs;
        let desc = |offset| {
            melee_sim::hsd::pool::OptDataRef::some(DataRef {
                archive: ArchiveId(0),
                offset,
            })
        };
        let joint = |objs: &mut Objects, x: f32, id| {
            JObjId::new(objs.jobjs.pool.alloc(JObj {
                mtx: trs(x, 0.0, [1.0; 3]),
                id: desc(id),
                ..JObj::default()
            }))
        };
        let pobj = PObjId::new(objs.pobjs.pool.alloc(PObj {
            next: None,
            verts: melee_sim::hsd::pool::OptDataRef::NONE,
            flags: 0,
            n_display: 0,
            display: melee_sim::hsd::pool::OptDataRef::NONE,
            u: Binding::Skin(None),
            class: Default::default(),
        }));
        let (moving, jumping, reused) = (
            joint(objs, 0.0, 0x10),
            joint(objs, 0.0, 0x20),
            joint(objs, 0.0, 0x30),
        );
        let shape = |jobj| Draw::Shape {
            jobj,
            dobj: DObjId::new(0),
            pobj,
            trsp: 1,
            rendermode: 0,
            vmtx: None,
        };
        let a_draws = [shape(moving), shape(jumping), shape(reused)];
        let mut capture = Capture::default();
        capture.fill(&game, &a_draws);
        // The next tick: one joint moves 2 units, one jumps (a respawn), one handle now holds
        // another joint, and a new joint's shape draws.
        let objs = &mut game.objs;
        objs.jobjs[moving].mtx = trs(2.0, 0.0, [1.0; 3]);
        objs.jobjs[jumping].mtx = trs(JUMP + 10.0, 0.0, [1.0; 3]);
        objs.jobjs[reused].id = desc(0x40);
        objs.jobjs[reused].mtx = trs(1.0, 0.0, [1.0; 3]);
        let spawned = joint(objs, 3.0, 0x50);
        let blend = Blend {
            from: &capture,
            t: 0.5,
        };
        let objs = &game.objs;
        let key = |j| (j, DObjId::new(0), pobj);
        assert!(blend.has_shape(objs, key(moving), 0));
        assert!(blend.has_shape(objs, key(jumping), 0));
        assert!(!blend.has_shape(objs, key(moving), 1));
        assert!(!blend.has_shape(objs, key(spawned), 0));
        assert!(blend.has_joint(objs, moving));
        assert!(!blend.has_joint(objs, reused));
        assert!(!blend.has_joint(objs, spawned));
        assert!(close(
            &blend.joint(objs, moving),
            &trs(1.0, 0.0, [1.0; 3]),
            1e-6
        ));
        assert_eq!(blend.joint(objs, jumping), objs.jobjs[jumping].mtx);
        assert_eq!(blend.joint(objs, reused), objs.jobjs[reused].mtx);
        assert_eq!(blend.joint(objs, spawned), objs.jobjs[spawned].mtx);
        // At the ends, A's and B's own.
        let at = |t| Blend { from: &capture, t };
        assert_eq!(at(0.0).joint(objs, moving), trs(0.0, 0.0, [1.0; 3]));
        assert_eq!(at(1.0).joint(objs, moving), objs.jobjs[moving].mtx);
    }

    /// The same for particles: another particle in A's slot, or a jump, takes B's position.
    #[test]
    fn particles_blend_unless_replaced_or_jumping() {
        use melee_sim::hsd::particle::Particle as P;
        let mut game = Game::default();
        let id = ParticleId(game.objs.particles.pool.alloc(P {
            idnum: 7,
            bank: 1,
            pos: Vec3::new(0.0, 0.0, 0.0),
            size: 1.0,
            ..P::default()
        }));
        game.objs.particles.spawn_gens.resize(id.0 as usize + 1, 0);
        game.objs.particles.spawn_gens[id.0 as usize] = 1;
        let draws = [Draw::Particles {
            link: 0,
            first: Some(id),
        }];
        let mut capture = Capture::default();
        capture.fill(&game, &draws);
        let blend = Blend {
            from: &capture,
            t: 0.25,
        };
        let at = |x: f32, size: f32| ParticleMotion {
            pos: Vec3::new(x, 0.0, 0.0),
            vel: Vec3::default(),
            size,
            rotate: 0.0,
        };
        let b = at(4.0, 3.0);
        assert_eq!(blend.particle(id, 7, 1, 1, b), at(1.0, 1.5));
        assert_eq!(blend.particle(id, 8, 1, 1, b), b);
        assert_eq!(blend.particle(id, 7, 2, 1, b), b);
        // Same slot, generator idnum, bank, and nearby position, but a newly spawned sibling:
        // must snap to B instead of interpolating from the expired particle.
        assert_eq!(blend.particle(id, 7, 1, 2, b), b);
        let far = at(JUMP + 1.0, 3.0);
        assert_eq!(blend.particle(id, 7, 1, 1, far), far);
        assert_eq!(blend.particle(ParticleId(id.0 + 1), 7, 1, 1, b), b);
    }

    #[test]
    fn every_camera_blends_except_screen_wipes_and_blur() {
        use melee_sim::hsd::cobj::CObj;
        let mut game = Game::default();
        let hud = CObjId(game.objs.cobjs.pool.alloc(CObj::default()));
        // Regular full-screen cameras (HUD, menus, results, trophies) blend.
        assert!(camera_blends(&game, hud, &[Draw::EndCamera]));
        // The game camera blends too.
        melee_sim::game::camera::create(&mut game);
        let main = game_camera(&game).expect("the game camera");
        assert!(camera_blends(&game, main, &[Draw::EndCamera]));
        // Results portrait copy camera blends.
        assert!(camera_blends(
            &game,
            hud,
            &[
                Draw::ResultsCopy {
                    image: 5,
                    x: 294,
                    y: 132,
                    clear: true,
                },
                Draw::EndCamera,
            ],
        ));
        // Clear-screen blur camera does not blend.
        assert!(!camera_blends(
            &game,
            hud,
            &[
                Draw::Blur {
                    pos: [0.0, 0.0],
                    scale: [1.0, 1.0],
                    alpha: 0x32,
                    size: Some(1),
                    tint: 0.5,
                },
                Draw::EndCamera,
            ],
        ));
        // A blur in a later camera does not stop an earlier camera from blending.
        assert!(camera_blends(
            &game,
            hud,
            &[
                Draw::EndCamera,
                Draw::Blur {
                    pos: [0.0, 0.0],
                    scale: [1.0, 1.0],
                    alpha: 0x32,
                    size: Some(1),
                    tint: 0.5,
                },
            ],
        ));
        // The bgflash wipe/fade camera does not blend.
        let bg = CObjId(game.objs.cobjs.pool.alloc(CObj::default()));
        let g = game.world.create(1, 0, 0);
        game.world.gobj_mut(g).obj = Some(Obj::CObj(bg));
        game.bgflash.data.camera = Some(g);
        assert!(!camera_blends(&game, bg, &[Draw::EndCamera]));
        assert!(camera_blends(&game, hud, &[Draw::EndCamera]));
    }

    /// No screen shake leaves A's shake out as it leaves B's: a game camera A kept shaking
    /// blends from its still view, and so does a view A derived from it; with the toggle off,
    /// from A as kept.
    #[test]
    fn a_kept_shake_is_left_out_too() {
        std::thread::Builder::new()
            .stack_size(64 << 20)
            .spawn(|| {
                let mut game: Box<Game> = Box::default();
                melee_sim::game::camera::create(&mut game);
                let c = game_camera(&game).expect("the game camera");
                let (pos, int) = (Vec3::new(0.0, 20.0, 150.0), Vec3::new(0.0, 15.0, 0.0));
                let tr = Vec3::new(2.0, -1.5, 0.0);
                {
                    let parts = game.camera.raw_parts_mut();
                    parts.cam.mode = melee_sim::game::camera::STANDARD;
                    parts.cam.transform.position = pos;
                    parts.cam.transform.interest = int;
                }
                let (eye_s, int_s) = (pos.sdk_add(tr), int.sdk_add(tr));
                cobj::set_eye_position(&mut game.objs, c, eye_s);
                cobj::set_interest(&mut game.objs, c, int_s);
                let mut shaken = camera(Vec3::default(), 0.0, 30.0);
                shaken.view_mtx = Mtx34::look_at(eye_s, cobj::NO_UP_VECTOR, int_s);
                game.objs.display.cameras.clear();
                game.objs.display.cameras.push(shaken);
                let mut capture = Capture::default();
                capture.fill(&game, &[Draw::Camera(c, 0)]);
                let at_a = Blend {
                    from: &capture,
                    t: 0.0,
                };
                let still = Mtx34::look_at(pos, cobj::NO_UP_VECTOR, int);
                let b = CameraView {
                    view_mtx: still,
                    ..shaken
                };
                let v = at_a
                    .camera(&game.objs, c, 0, &b, true, None)
                    .expect("no cut");
                assert!(close(&v.view_mtx, &still, 1e-4), "{v:?}");
                let kept = at_a
                    .camera(&game.objs, c, 0, &b, false, None)
                    .expect("no cut");
                assert_eq!(kept.view_mtx, shaken.view_mtx);
                let model = Mtx34::translation(1.0, 2.0, 3.0);
                let derived = at_a.unshaken(shaken.view_mtx.concat(&model), 0, true, None);
                assert!(close(&derived, &still.concat(&model), 1e-4));
            })
            .expect("the test's thread")
            .join()
            .unwrap();
    }

    #[test]
    fn tobj_uv_blends_scrolls_unwraps_loops_and_snaps_jumps_or_swaps() {
        use crate::gx::enums::GX_CLAMP;
        use melee_data::archive::ArchiveId;
        use melee_sim::hsd::dobj::DObj;
        use melee_sim::hsd::jobj::JObj;
        use melee_sim::hsd::mobj::MObj;
        use melee_sim::hsd::pobj::PObj;
        use melee_sim::hsd::tobj::TObj;

        let uv_mtx = |u: f32, v: f32| Mtx34::translation(u, v, 0.0);
        // 1. Continuous scroll: exact ends and exact midpoint.
        let a = uv_mtx(0.10, 0.20);
        let b = uv_mtx(0.14, 0.24);
        assert_eq!(blend_tobj_mtx(&a, &b, GX_REPEAT, GX_REPEAT, 0.0), a);
        assert_eq!(blend_tobj_mtx(&a, &b, GX_REPEAT, GX_REPEAT, 1.0), b);
        let mid = blend_tobj_mtx(&a, &b, GX_REPEAT, GX_REPEAT, 0.5);
        assert!(close(&mid, &uv_mtx(0.12, 0.22), 1e-6));

        // 2. Periodic loop wrap on GX_REPEAT (Main Menu scroll: 5.985 -> 0.000, unwrapped +0.015).
        let loop_a = uv_mtx(0.0, 5.985);
        let loop_b = uv_mtx(0.0, 0.0);
        assert_eq!(
            blend_tobj_mtx(&loop_a, &loop_b, GX_REPEAT, GX_REPEAT, 0.0),
            loop_a
        );
        assert_eq!(
            blend_tobj_mtx(&loop_a, &loop_b, GX_REPEAT, GX_REPEAT, 1.0),
            loop_b
        );
        let mid_rep = blend_tobj_mtx(&loop_a, &loop_b, GX_REPEAT, GX_REPEAT, 0.5);
        assert!((mid_rep.m[1][3] - (-0.0075)).abs() < 1e-5, "{mid_rep:?}");

        // 3. Periodic loop wrap on GX_MIRROR (FD background: 8.983 -> -1.000, period 2 -> +0.017).
        let mir_a = uv_mtx(0.0, 8.983);
        let mir_b = uv_mtx(0.0, -1.0);
        let mid_mir = blend_tobj_mtx(&mir_a, &mir_b, GX_MIRROR, GX_MIRROR, 0.5);
        assert!((mid_mir.m[1][3] - (-1.0085)).abs() < 1e-4, "{mid_mir:?}");

        // 4. Clamped spritesheet cell jump (-1.0) or half-texture repeat jump (0.5) snaps to B.
        let sheet_a = uv_mtx(0.0, -8.0);
        let sheet_b = uv_mtx(0.0, -9.0);
        assert_eq!(
            blend_tobj_mtx(&sheet_a, &sheet_b, GX_CLAMP, GX_CLAMP, 0.5),
            sheet_b
        );
        let half_b = uv_mtx(0.0, 0.5);
        assert_eq!(
            blend_tobj_mtx(&uv_mtx(0.0, 0.0), &half_b, GX_REPEAT, GX_REPEAT, 0.5),
            half_b
        );

        // 5. Capture + Blend::tobj: blends when imagedesc unchanged, snaps on imagedesc swap.
        let mut game = Game::default();
        let img1 = Some(ImageRef::Data(DataRef {
            archive: ArchiveId(0),
            offset: 0x100,
        }));
        let img2 = Some(ImageRef::Data(DataRef {
            archive: ArchiveId(0),
            offset: 0x200,
        }));
        let tobj = TObjId::new(game.objs.tobjs.pool.alloc(TObj {
            imagedesc: img1,
            wrap_s: GX_REPEAT,
            wrap_t: GX_REPEAT,
            mtx: uv_mtx(0.0, 0.10),
            ..TObj::default()
        }));
        let mobj = melee_sim::hsd::mobj::MObjId::new(game.objs.mobjs.pool.alloc(MObj {
            tobj: Some(tobj),
            ..MObj::default()
        }));
        let dobj = DObjId::new(game.objs.dobjs.pool.alloc(DObj {
            mobj: Some(mobj),
            ..DObj::default()
        }));
        let jobj = JObjId::new(game.objs.jobjs.pool.alloc(JObj::default()));
        let pobj = PObjId::new(game.objs.pobjs.pool.alloc(PObj {
            next: None,
            verts: melee_sim::hsd::pool::OptDataRef::NONE,
            flags: 0,
            n_display: 0,
            display: melee_sim::hsd::pool::OptDataRef::NONE,
            u: Binding::Skin(None),
            class: Default::default(),
        }));
        let draw = Draw::Shape {
            jobj,
            dobj,
            pobj,
            trsp: 1,
            rendermode: 0,
            vmtx: None,
        };
        let draws = [draw];
        let mut capture = Capture::default();
        capture.fill(&game, &draws);

        // Same image, continuous scroll -> blends midway.
        game.objs.tobjs[tobj].mtx = uv_mtx(0.0, 0.14);
        let blend = Blend {
            from: &capture,
            t: 0.5,
        };
        assert!(close(
            &blend.tobj(&game.objs, tobj),
            &uv_mtx(0.0, 0.12),
            1e-6
        ));

        // Swapped image without a shared imagetbl -> snaps to B.
        game.objs.tobjs[tobj].imagedesc = img2;
        assert_eq!(blend.tobj(&game.objs, tobj), uv_mtx(0.0, 0.14));

        // Animated flipbook texture (shared imagetbl) advancing image while scrolling -> blends.
        let tbl1 = melee_sim::hsd::pool::OptDataRef::some(DataRef {
            archive: ArchiveId(0),
            offset: 0x100,
        });
        let tbl2 = melee_sim::hsd::pool::OptDataRef::some(DataRef {
            archive: ArchiveId(0),
            offset: 0x200,
        });
        game.objs.tobjs[tobj].imagedesc = img1;
        game.objs.tobjs[tobj].imagetbl = tbl1;
        game.objs.tobjs[tobj].mtx = uv_mtx(0.0, 0.10);
        capture.fill(&game, &draws);
        game.objs.tobjs[tobj].imagedesc = img2;
        game.objs.tobjs[tobj].mtx = uv_mtx(0.0, 0.14);
        let blend = Blend {
            from: &capture,
            t: 0.5,
        };
        assert!(close(
            &blend.tobj(&game.objs, tobj),
            &uv_mtx(0.0, 0.12),
            1e-6
        ));
        // Different imagetbl (slot reuse) -> snaps to B.
        game.objs.tobjs[tobj].imagetbl = tbl2;
        assert_eq!(blend.tobj(&game.objs, tobj), uv_mtx(0.0, 0.14));
    }

    #[test]
    fn sobj_blends_motion_wraps_angles_and_snaps_on_swap_jump_or_movie() {
        use melee_data::archive::ArchiveId;
        let img1 = sobj::Image::Data(DataRef {
            archive: ArchiveId(0),
            offset: 0x10,
        });
        let img2 = sobj::Image::Data(DataRef {
            archive: ArchiveId(0),
            offset: 0x20,
        });
        let mut game = Game::default();
        let s = SObjId(game.objs.sobjs.alloc(SObj {
            x: 100.0,
            y: 200.0,
            rotation: 3.10,
            scale_x: 1.0,
            scale_y: 1.0,
            width: 64,
            height: 64,
            image: img1,
            ..SObj::default()
        }));
        let mut capture = Capture::default();
        capture.fill(&game, &[Draw::SObj(s)]);

        // Continuous motion + angle wrapping across +PI/-PI.
        let mut b = game.objs.sobjs[s.0].clone();
        b.x = 120.0;
        b.y = 210.0;
        b.rotation = -3.10;
        b.scale_x = 1.5;
        b.scale_y = 0.5;
        let at = |t| Blend { from: &capture, t }.sobj(&game.objs, s, &b);
        assert_eq!(at(0.0), (100.0, 200.0, 3.10, 1.0, 1.0));
        assert_eq!(at(1.0), (120.0, 210.0, -3.10, 1.5, 0.5));
        let (mx, my, mrot, msx, msy) = at(0.5);
        assert!((mx - 110.0).abs() < 1e-5);
        assert!((my - 205.0).abs() < 1e-5);
        // Halfway across the +PI/-PI seam is ~PI.
        assert!((mrot - std::f32::consts::PI).abs() < 1e-3, "mrot={mrot}");
        assert!((msx - 1.25).abs() < 1e-5 && (msy - 0.75).abs() < 1e-5);

        // Image swap -> snaps to B.
        let mut swapped = b.clone();
        swapped.image = img2;
        assert_eq!(
            Blend {
                from: &capture,
                t: 0.5
            }
            .sobj(&game.objs, s, &swapped),
            (120.0, 210.0, -3.10, 1.5, 0.5)
        );

        // Large jump (> SOBJ_JUMP) -> snaps to B.
        let mut jumped = b.clone();
        jumped.x = 100.0 + SOBJ_JUMP + 10.0;
        assert_eq!(
            Blend {
                from: &capture,
                t: 0.5
            }
            .sobj(&game.objs, s, &jumped),
            (
                jumped.x,
                jumped.y,
                jumped.rotation,
                jumped.scale_x,
                jumped.scale_y
            )
        );

        // Movie sprite flag (0x10) -> snaps to B.
        let mut movie = b.clone();
        movie.flags |= 0x10;
        assert_eq!(
            Blend {
                from: &capture,
                t: 0.5
            }
            .sobj(&game.objs, s, &movie),
            (
                movie.x,
                movie.y,
                movie.rotation,
                movie.scale_x,
                movie.scale_y
            )
        );
    }

    #[test]
    fn sis_text_blends_3d_view_and_2d_glyphs_and_snaps_on_change_or_jump() {
        let glyph = |code: u16, x: f32, y: f32| Glyph {
            code,
            rect: [x, y, x + 16.0, y + 16.0],
            uv: [0.0, 0.0, 1.0, 1.0],
            color: [0xFF; 4],
        };
        let a_td = TextDraw {
            text: TextId(0x100),
            background: Some(([10.0, 20.0, 110.0, 50.0], [0, 0, 0, 128])),
            glyphs: vec![glyph(0x2010, 12.0, 24.0), glyph(0x2011, 28.0, 24.0)],
            z: -1.0,
            view: Some(Mtx34::translation(0.0, 0.0, -10.0)),
        };
        let game = Game::default();
        let mut capture = Capture::default();
        capture.fill(&game, &[Draw::SisText(Box::new(a_td.clone()))]);

        // Continuous 3D view + 2D glyph scroll + background scroll.
        let b_td = TextDraw {
            text: TextId(0x100),
            background: Some(([10.0, 16.0, 110.0, 46.0], [0, 0, 0, 128])),
            glyphs: vec![glyph(0x2010, 12.0, 20.0), glyph(0x2011, 28.0, 20.0)],
            z: -3.0,
            view: Some(Mtx34::translation(0.0, 4.0, -10.0)),
        };
        // At t = 1.0: returns None (fast exact B path).
        assert!(
            Blend {
                from: &capture,
                t: 1.0
            }
            .sis_text(&b_td, b_td.view, 0, None, false, None)
            .is_none()
        );
        // At t = 0.0: exact A.
        let at0 = Blend {
            from: &capture,
            t: 0.0,
        }
        .sis_text(&b_td, b_td.view, 0, None, false, None)
        .expect("blended");
        assert_eq!(at0.view, a_td.view);
        assert_eq!(at0.background, Some([10.0, 20.0, 110.0, 50.0]));
        assert_eq!(at0.z, -1.0);
        assert_eq!(
            lerp_rect(at0.from_rects.unwrap()[0], b_td.glyphs[0].rect, at0.t),
            a_td.glyphs[0].rect
        );
        // At t = 0.5: midway for view, bg, z, and glyphs.
        let at5 = Blend {
            from: &capture,
            t: 0.5,
        }
        .sis_text(&b_td, b_td.view, 0, None, false, None)
        .expect("blended");
        assert!(close(
            &at5.view.unwrap(),
            &Mtx34::translation(0.0, 2.0, -10.0),
            1e-5
        ));
        assert_eq!(at5.background, Some([10.0, 18.0, 110.0, 48.0]));
        assert_eq!(at5.z, -2.0);
        assert_eq!(
            lerp_rect(at5.from_rects.unwrap()[0], b_td.glyphs[0].rect, at5.t),
            [12.0, 22.0, 28.0, 38.0]
        );

        // Glyph code change -> glyphs snap to B (from_rects = None), 3D view still blends.
        let mut changed = b_td.clone();
        changed.glyphs[1].code = 0x2012;
        let ch5 = Blend {
            from: &capture,
            t: 0.5,
        }
        .sis_text(&changed, changed.view, 0, None, false, None)
        .expect("blended");
        assert!(ch5.from_rects.is_none());
        assert_eq!(ch5.background, Some([10.0, 16.0, 110.0, 46.0]));

        // Large 2D jump (> TEXT_JUMP) -> glyphs snap to B.
        let mut jumped = b_td.clone();
        jumped.glyphs[0].rect = [12.0, 24.0 + TEXT_JUMP + 20.0, 28.0, 40.0 + TEXT_JUMP + 20.0];
        let jp5 = Blend {
            from: &capture,
            t: 0.5,
        }
        .sis_text(&jumped, jumped.view, 0, None, false, None)
        .expect("blended");
        assert!(jp5.from_rects.is_none());
    }

    /// Non-finite camera or moving-object inputs snap cleanly to B instead of propagating NaN
    /// through `distance(...) > limit`.
    #[test]
    fn nan_camera_and_moving_mtx_snap_to_b() {
        let mut a_mtx = Mtx34::IDENTITY;
        a_mtx.m[0][3] = f32::NAN;
        let b_mtx = Mtx34::translation(4.0, 5.0, 6.0);

        let moved = moving_mtx(&a_mtx, &b_mtx, 0.5);
        assert_eq!(
            moved, b_mtx,
            "moving_mtx with NaN translation must snap to B"
        );

        // Decomposable camera (identity 3x3 + NaN translation -> NaN eye distance).
        let cam_b = CameraView {
            viewport: [0.0, 640.0, 0.0, 480.0],
            scissor: [0, 640, 0, 480],
            projection_type: cobj::PERSPECTIVE,
            projection: [45.0, 4.0 / 3.0, 0.0, 0.0],
            near: 1.0,
            far: 1000.0,
            view_mtx: b_mtx,
        };
        let cam_a = CameraView {
            view_mtx: a_mtx,
            ..cam_b
        };
        assert!(
            blend_camera(&cam_a, &cam_b, 0.5).is_none(),
            "blend_camera with NaN eye must cut (snap to B)"
        );

        // Degenerate camera (zero 3x3 fallback branch + NaN translation).
        let mut deg_a = Mtx34::default();
        deg_a.m[1][3] = f32::NAN;
        let cam_deg = CameraView {
            view_mtx: deg_a,
            ..cam_b
        };
        assert!(
            blend_camera(&cam_deg, &cam_b, 0.5).is_none(),
            "blend_camera fallback branch with NaN translation must cut (snap to B)"
        );
    }

    /// High-refresh camera blending during rollback smoothing must apply pass A's rollback view
    /// shift and FOV from `PassCameras` even when `no_screen_shake` is off, so sub-frames advance
    /// monotonically without a per-tick sawtooth snap-back, and `record_rendered` keeps chained
    /// mid-tick rollbacks anchored to the visible blended pose.
    #[test]
    fn rollback_camera_blends_smoothly_across_ticks_and_mid_tick_rollbacks() {
        std::thread::Builder::new()
            .stack_size(64 << 20)
            .spawn(|| {
                use crate::cosmetic::RollbackCamera;
                use melee_sim::game::camera;

                let mut game: Box<Game> = Box::default();
                melee_sim::game::camera::create(&mut game);
                let c = game_camera(&game).expect("the game camera");
                let set_cam = |game: &mut Game, eye: Vec3, int: Vec3, fov: f32, pass: u32| {
                    game.scene.frames_drawn = pass;
                    {
                        let parts = game.camera.raw_parts_mut();
                        parts.cam.mode = camera::STANDARD;
                        parts.cam.transform.position = eye;
                        parts.cam.transform.interest = int;
                    }
                    cobj::set_eye_position(&mut game.objs, c, eye);
                    cobj::set_interest(&mut game.objs, c, int);
                    let view = CameraView {
                        viewport: [0.0, 640.0, 0.0, 480.0],
                        scissor: [0, 640, 0, 480],
                        projection_type: cobj::PERSPECTIVE,
                        projection: [fov, 4.0 / 3.0, 0.0, 0.0],
                        near: 1.0,
                        far: 1000.0,
                        view_mtx: Mtx34::look_at(eye, cobj::NO_UP_VECTOR, int),
                    };
                    game.objs.display.cameras.clear();
                    game.objs.display.cameras.push(view);
                    view
                };

                let int = Vec3::new(0.0, 10.0, 0.0);
                let mut rc = RollbackCamera::default();
                let mut passes = PassCameras::default();

                // Pass 10: steady pre-rollback camera at X = 0, FOV = 38.
                let v10 = set_cam(&mut game, Vec3::new(0.0, 20.0, 150.0), int, 38.0, 10);
                assert!(rc.apply(&game, c, &v10, None).is_none());

                // Rollback jumps raw camera to X = 20, FOV = 44 on pass 11.
                rc.on_rollback();
                let v11 = set_cam(&mut game, Vec3::new(20.0, 20.0, 150.0), int, 44.0, 11);
                let (s11, fov11) = rc.apply(&game, c, &v11, None).expect("pass 11 easing");
                passes.keep(&game, c, &v11, Some(s11), fov11);
                let mut drawn11 = v11;
                drawn11.view_mtx = s11.camera(&v11.view_mtx);
                drawn11.projection[0] = fov11.expect("pass 11 fov");
                let mut cap11 = Capture::default();
                cap11.fill(&game, &[Draw::Camera(c, 0)]);

                // Pass 12: raw camera stays at X = 20, FOV = 44; rollback continues easing.
                let v12 = set_cam(&mut game, Vec3::new(20.0, 20.0, 150.0), int, 44.0, 12);
                let (s12, fov12) = rc.apply(&game, c, &v12, None).expect("pass 12 easing");
                passes.keep(&game, c, &v12, Some(s12), fov12);
                let mut drawn12 = v12;
                drawn12.view_mtx = s12.camera(&v12.view_mtx);
                drawn12.projection[0] = fov12.expect("pass 12 fov");

                // Blending pass 11 -> pass 12 at t = 0.25 with `no_screen_shake = false` must
                // lie strictly between pass 11's eased pose (~3.0) and pass 12's (~5.55), never
                // snapping back toward raw X = 20 or raw FOV = 44.
                let blended = Blend {
                    from: &cap11,
                    t: 0.25,
                }
                .camera(&game.objs, c, 0, &drawn12, false, Some(&passes))
                .expect("continuous blend");
                let eye_x = |m: &Mtx34| {
                    -(m.m[0][0] * m.m[0][3] + m.m[1][0] * m.m[1][3] + m.m[2][0] * m.m[2][3])
                };
                let x11 = eye_x(&drawn11.view_mtx);
                let x12 = eye_x(&drawn12.view_mtx);
                let xb = eye_x(&blended.view_mtx);
                assert!(
                    xb > x11 && xb < x12,
                    "sawtooth blend: x11={x11}, xb={xb}, x12={x12}"
                );
                assert!(
                    blended.projection[0] > drawn11.projection[0]
                        && blended.projection[0] < drawn12.projection[0],
                    "sawtooth FOV: f11={}, fb={}, f12={}",
                    drawn11.projection[0],
                    blended.projection[0],
                    drawn12.projection[0]
                );

                // Derived view (shape/app-SRT/SIS) also gets pass 11's rollback shift.
                let model = Mtx34::translation(1.0, 2.0, 3.0);
                let derived = Blend {
                    from: &cap11,
                    t: 0.0,
                }
                .unshaken(v11.view_mtx.concat(&model), 0, false, Some(&passes));
                assert!(close(&derived, &drawn11.view_mtx.concat(&model), 1e-4));

                // Recording the rendered blended frame anchors a mid-tick chained rollback to `xb`.
                rc.record_rendered(c, &blended);
                let (last_eye, _, last_fov) = rc.last_drawn().expect("recorded");
                assert!((last_eye.x - xb).abs() < 1e-3);
                assert!((last_fov - blended.projection[0]).abs() < 1e-3);
            })
            .expect("the test's thread")
            .join()
            .unwrap();
    }

    #[test]
    fn capture_stays_bounded_across_scene_retirements_and_rejects_reallocated_slots() {
        use melee_data::archive::ArchiveId;
        use melee_sim::hsd::jobj::JObj;
        use melee_sim::hsd::pobj::PObj;
        std::thread::Builder::new()
            .stack_size(16 << 20)
            .spawn(|| {
                let mut game = Game::default();
                let mut capture = Capture::default();
                let desc = |offset| {
                    Some(DataRef {
                        archive: ArchiveId(0),
                        offset,
                    })
                };
                let joint = |objs: &mut Objects, x: f32, id| {
                    JObjId::new(objs.jobjs.pool.alloc(JObj {
                        mtx: trs(x, 0.0, [1.0; 3]),
                        id: desc(id).into(),
                        ..JObj::default()
                    }))
                };
                let new_pobj = |objs: &mut Objects| {
                    PObjId::new(objs.pobjs.pool.alloc(PObj {
                        next: None,
                        verts: melee_sim::hsd::pool::OptDataRef::NONE,
                        flags: 0,
                        n_display: 0,
                        display: melee_sim::hsd::pool::OptDataRef::NONE,
                        u: Binding::Skin(None),
                        class: Default::default(),
                    }))
                };
                let d0 = desc(0x10);
                // Allocate and capture across several retired scenes: Capture's vectors must stay
                // indexed relative to pool.base(), never growing proportionally to retired slots.
                for _ in 0..5 {
                    let objs = &mut game.objs;
                    let j = joint(objs, 0.0, 0x10);
                    let dobj = DObjId::new(objs.dobjs.pool.alloc(Default::default()));
                    let pobj = new_pobj(objs);
                    let draws = [Draw::Shape {
                        jobj: j,
                        dobj,
                        pobj,
                        trsp: 0,
                        rendermode: 0,
                        vmtx: None,
                    }];
                    capture.fill(&game, &draws);
                    assert!(
                        capture.joints.len() <= 2,
                        "joints grew across scenes: {}",
                        capture.joints.len()
                    );
                    game.objs.jobjs.pool.retire();
                    game.objs.dobjs.pool.retire();
                    game.objs.pobjs.pool.retire();
                    game.objs.tobjs.pool.retire();
                    game.objs.sobjs.retire();
                }

                // Free and reallocate the same joint/dobj/pobj slots with the SAME descriptor:
                // alloc_gen bumped, so has_shape / has_joint must reject blending from the old
                // model's pose.
                let objs = &mut game.objs;
                let j = joint(objs, 0.0, 0x10);
                let dobj = DObjId::new(objs.dobjs.pool.alloc(Default::default()));
                let pobj = new_pobj(objs);
                let draws = [Draw::Shape {
                    jobj: j,
                    dobj,
                    pobj,
                    trsp: 0,
                    rendermode: 0,
                    vmtx: None,
                }];
                capture.fill(&game, &draws);
                let blend = Blend {
                    from: &capture,
                    t: 0.5,
                };
                assert!(blend.has_joint(&game.objs, j));
                assert!(blend.has_shape(&game.objs, (j, dobj, pobj), 0));

                // Free and reallocate the exact same JObj slot with the same descriptor `d0`.
                game.objs.jobjs.pool.free(j.raw());
                let j2 = JObjId::new(game.objs.jobjs.pool.alloc(JObj {
                    id: d0.into(),
                    mtx: trs(1.0, 0.0, [1.0; 3]),
                    ..Default::default()
                }));
                assert_eq!(j2, j, "pool reuses freed slot");
                let blend = Blend {
                    from: &capture,
                    t: 0.5,
                };
                assert!(!blend.has_joint(&game.objs, j2));
                assert!(!blend.has_shape(&game.objs, (j2, dobj, pobj), 0));
                assert_eq!(blend.joint(&game.objs, j2), trs(1.0, 0.0, [1.0; 3]));
            })
            .expect("the test's thread")
            .join()
            .unwrap();
    }

    #[test]
    fn blend_camera_cuts_on_handedness_flip() {
        let mut a = CameraView {
            view_mtx: trs(0.0, 0.0, [1.0, 1.0, 1.0]),
            projection: [1.0, 0.0, 1.0, 0.0],
            projection_type: 0,
            near: 1.0,
            far: 100.0,
            viewport: [0.0, 0.0, 640.0, 480.0],
            scissor: [0, 0, 640, 480],
        };
        let mut b = a;
        b.view_mtx = trs(0.0, 0.0, [-1.0, 1.0, 1.0]);
        assert!(
            blend_camera(&a, &b, 0.5).is_none(),
            "handedness flip must cut instead of blending determinant through zero"
        );
        a.view_mtx = trs(0.0, 0.0, [-1.0, 1.0, 1.0]);
        assert!(
            blend_camera(&a, &b, 0.5).is_some(),
            "same handedness should still blend cleanly"
        );
    }

    #[test]
    fn non_finite_a_falls_back_to_b_without_poisoning() {
        let mut a_mtx = trs(0.0, 0.0, [1.0, 1.0, 1.0]);
        a_mtx.m[0][0] = f32::NAN;
        let b_mtx = trs(2.0, 0.25, [1.0, 1.0, 1.0]);
        assert_eq!(blend_mtx(&a_mtx, &b_mtx, 0.5), b_mtx);
        assert_eq!(blend_mtx(&a_mtx, &b_mtx, 0.0), b_mtx);

        let b_cam = CameraView {
            view_mtx: trs(1.0, 0.0, [1.0, 1.0, 1.0]),
            projection: [45.0, 1.33, 1.0, 100.0],
            projection_type: 0,
            near: 1.0,
            far: 100.0,
            viewport: [0.0, 0.0, 640.0, 480.0],
            scissor: [0, 0, 640, 480],
        };
        let mut a_cam = b_cam;
        a_cam.view_mtx.m[1][2] = f32::NAN;
        assert!(blend_camera(&a_cam, &b_cam, 0.5).is_none());

        let mut a_proj = b_cam;
        a_proj.projection[0] = f32::INFINITY;
        assert!(blend_camera(&a_proj, &b_cam, 0.5).is_none());
    }

    #[test]
    fn reallocated_cobj_slot_is_not_blended_with_prior_camera() {
        std::thread::Builder::new()
            .stack_size(16 << 20)
            .spawn(|| {
                let mut game = Game::default();
                let c = CObjId(game.objs.cobjs.pool.alloc(cobj::CObj::default()));
                let view_a = CameraView {
                    view_mtx: trs(0.0, 0.0, [1.0, 1.0, 1.0]),
                    projection: [45.0, 1.33, 1.0, 100.0],
                    projection_type: 0,
                    near: 1.0,
                    far: 100.0,
                    viewport: [0.0, 0.0, 640.0, 480.0],
                    scissor: [0, 0, 640, 480],
                };
                game.objs.display.cameras.push(view_a);
                let mut cap = Capture::default();
                cap.fill(&game, &[Draw::Camera(c, 0)]);

                let view_b = CameraView {
                    view_mtx: trs(1.0, 0.0, [1.0, 1.0, 1.0]),
                    ..view_a
                };
                assert!(
                    Blend { from: &cap, t: 0.5 }
                        .camera(&game.objs, c, 0, &view_b, false, None)
                        .is_some()
                );

                // Free and reallocate the same CObj slot (bumping alloc_gen).
                game.objs.cobjs.pool.free(c.0);
                let c2 = CObjId(game.objs.cobjs.pool.alloc(cobj::CObj::default()));
                assert_eq!(c2, c, "pool reuses freed CObj slot");
                assert!(
                    Blend { from: &cap, t: 0.5 }
                        .camera(&game.objs, c2, 0, &view_b, false, None)
                        .is_none(),
                    "reallocated CObj slot must not blend with prior camera"
                );
            })
            .expect("the test's thread")
            .join()
            .unwrap();
    }

    #[test]
    fn billboard_and_particle_rotations_unwrap_across_pi_seam() {
        let a = std::f32::consts::PI - 0.1;
        let b = -std::f32::consts::PI + 0.1;
        let mid = lerp_angle(a, b, 0.5);
        // Midpoint across +pi / -pi is pi (distance 0.1 from each), not 0.0.
        assert!(
            shortest_angle(mid, std::f32::consts::PI).abs() < 1e-4,
            "expected wrap across pi seam, got mid={mid}"
        );
    }

    #[test]
    fn shape_view_and_app_srt_snap_when_camera_identity_changes() {
        std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                let mut game = Game::default();
                let c = CObjId(game.objs.cobjs.pool.alloc(cobj::CObj::default()));
                let gen0 = game.objs.cobjs.pool.alloc_gen(c.0);
                let j = JObjId::new(game.objs.jobjs.pool.alloc(jobj::JObj::default()));
                let d = DObjId::new(game.objs.dobjs.pool.alloc(Default::default()));
                let p = PObjId::new(game.objs.pobjs.pool.alloc(melee_sim::hsd::pobj::PObj {
                    next: None,
                    verts: melee_sim::hsd::pool::OptDataRef::NONE,
                    flags: 0,
                    n_display: 0,
                    display: melee_sim::hsd::pool::OptDataRef::NONE,
                    u: Binding::Skin(None),
                    class: Default::default(),
                }));
                let srt = AppSrtId(game.objs.app_srts.pool.alloc(Default::default()));
                game.objs.app_srts[srt].idnum = 7;

                let cam_view = CameraView {
                    view_mtx: Mtx34::IDENTITY,
                    projection_type: cobj::GX_PERSPECTIVE as u8,
                    projection: [45.0, 4.0 / 3.0, 0.0, 0.0],
                    near: 0.1,
                    far: 1000.0,
                    viewport: [0.0, 0.0, 640.0, 480.0],
                    scissor: [0, 0, 640, 480],
                };
                game.objs.display.cameras.push(cam_view);
                let view_a = trs(0.0, 0.0, [1.0, 1.0, 1.0]);
                let view_b = trs(10.0, 0.0, [1.0, 1.0, 1.0]);
                let mut cap = Capture::default();
                cap.fill(
                    &game,
                    &[
                        Draw::Camera(c, 0),
                        Draw::Shape {
                            jobj: j,
                            dobj: d,
                            pobj: p,
                            trsp: 1,
                            vmtx: Some(view_a),
                            rendermode: 0,
                        },
                        Draw::AppSrt {
                            srt,
                            view: view_a,
                            scale: [1.0, 1.0],
                        },
                    ],
                );
                let blend = Blend { from: &cap, t: 0.5 };
                let same_cam = Some((c, gen0, 0));
                let replaced_cam = Some((c, gen0.wrapping_add(1), 0));
                let other_pass = Some((c, gen0, 1));

                // Matching camera pass blends midway.
                let sv_same = blend.shape_view(
                    (j, d, p),
                    0,
                    Some(view_b),
                    &Mtx34::IDENTITY,
                    &Mtx34::IDENTITY,
                    same_cam,
                    false,
                    None,
                );
                assert!(close(&sv_same, &trs(5.0, 0.0, [1.0, 1.0, 1.0]), 1e-4));
                let (as_same, sc_same) =
                    blend.app_srt(srt, 7, 0, &view_b, [3.0, 3.0], same_cam, false, None);
                assert!(close(&as_same, &trs(5.0, 0.0, [1.0, 1.0, 1.0]), 1e-4));
                assert_eq!(sc_same, [2.0, 2.0]);

                // Replaced camera or different camera pass snaps cleanly to B.
                for mismatched in [replaced_cam, other_pass] {
                    assert_eq!(
                        blend.shape_view(
                            (j, d, p),
                            0,
                            Some(view_b),
                            &Mtx34::IDENTITY,
                            &Mtx34::IDENTITY,
                            mismatched,
                            false,
                            None,
                        ),
                        view_b
                    );
                    assert_eq!(
                        blend.app_srt(srt, 7, 0, &view_b, [3.0, 3.0], mismatched, false, None),
                        (view_b, [3.0, 3.0])
                    );
                }
            })
            .expect("the test's thread")
            .join()
            .unwrap();
    }

    #[test]
    fn joint_and_turn_cached_is_bit_identical_across_subframes_and_pose_changes() {
        std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                let mut game = Game::default();
                let j = JObjId::new(game.objs.jobjs.pool.alloc(jobj::JObj::default()));
                game.objs.jobjs[j].mtx = trs(1.0, 0.25, [1.0, 1.2, 0.9]);
                game.objs.jobjs[j].rotate.z = 0.2;
                let mut cap = Capture::default();
                cap.fill(
                    &game,
                    &[Draw::FighterJoint {
                        jobj: j,
                        vmtx: None,
                    }],
                );

                // Move B to a second pose and verify all subframes match uncached bit-for-bit.
                game.objs.jobjs[j].mtx = trs(6.0, 0.9, [1.1, 1.0, 1.05]);
                game.objs.jobjs[j].rotate.z = 0.7;
                let mut cache = JointDecompCache::default();
                for t in [0.0f32, 0.25, 0.5, 0.75, 1.0] {
                    let b = Blend { from: &cap, t };
                    let expected = b.joint_and_turn(&game.objs, j);
                    let got = b.joint_and_turn_cached(&game.objs, j, &mut cache);
                    assert_eq!(mtx_bits(&got.0), mtx_bits(&expected.0));
                    assert_eq!(got.1.to_bits(), expected.1.to_bits());
                }

                // Mutate B's matrix without changing capture stamp: cache key checks b_bits.
                game.objs.jobjs[j].mtx = trs(8.0, 1.4, [0.9, 1.3, 1.0]);
                let b = Blend { from: &cap, t: 0.5 };
                let expected = b.joint_and_turn(&game.objs, j);
                let got = b.joint_and_turn_cached(&game.objs, j, &mut cache);
                assert_eq!(mtx_bits(&got.0), mtx_bits(&expected.0));
                assert_eq!(got.1.to_bits(), expected.1.to_bits());
            })
            .expect("the test's thread")
            .join()
            .unwrap();
    }

    #[test]
    fn fighter_snapped_respects_chronological_direction_for_ledge_and_throw() {
        std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                use melee_sim::game::ft::co::ids::ms;
                use melee_sim::game::handles::FighterId;
                use melee_sim::game::structs::Fighter;

                let mut game = Game::default();
                let id = game.fighters.alloc(Fighter::default());
                let fid = FighterId(id);

                // Interpolate (`fill`): older tick A (normal) -> newer live tick B (CLIFF_CATCH) snaps;
                // exiting CLIFF_CATCH -> normal does NOT snap.
                let mut cap = Capture::default();
                cap.fill(&game, &[]);
                game.fighters[id].motion_id = ms::CLIFF_CATCH;
                assert!(cap.fighter_snapped(&game, fid));

                cap.fill(&game, &[]);
                game.fighters[id].motion_id = ms::FALL;
                assert!(!cap.fighter_snapped(&game, fid));

                // Extrapolate (`fill_future`): older live tick B (normal) -> newer predicted capture B+1
                // (CLIFF_CATCH) snaps; exiting CLIFF_CATCH -> normal does NOT snap.
                let mut pred = Game::default();
                let pid = pred.fighters.alloc(Fighter::default());
                assert_eq!(pid, id);
                pred.fighters[id].motion_id = ms::CLIFF_CATCH;
                cap.fill_future(&pred, &[]);
                assert!(cap.fighter_snapped(&game, fid));

                // Reverse: live is already CLIFF_CATCH, predicted exits -> must NOT snap.
                game.fighters[id].motion_id = ms::CLIFF_CATCH;
                pred.fighters[id].motion_id = ms::FALL;
                cap.fill_future(&pred, &[]);
                assert!(!cap.fighter_snapped(&game, fid));

                // Throw attachment (`held_in_model`): false -> true snaps in both Interpolate and Extrapolate.
                game.fighters[id].motion_id = ms::FALL;
                game.fighters[id].held_in_model = false;
                cap.fill(&game, &[]);
                game.fighters[id].held_in_model = true;
                assert!(cap.fighter_snapped(&game, fid));

                game.fighters[id].held_in_model = false;
                pred.fighters[id].held_in_model = true;
                cap.fill_future(&pred, &[]);
                assert!(cap.fighter_snapped(&game, fid));
            })
            .expect("the test's thread")
            .join()
            .unwrap();
    }
}
