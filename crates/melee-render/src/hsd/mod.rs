//! HSD's display side: what HAL's library sends GX as it draws the objects the simulation's
//! display pass names (cameras, lights, fog, materials, textures, shapes, particles).

pub mod afterimage;
pub mod album;
pub mod blur;
pub mod camera;
pub mod colldraw;
pub mod devtext;
pub mod draw;
pub mod lobj;
pub mod magnify;
pub mod material;
pub mod psdisp;
pub mod quad;
pub mod refract;
pub mod sis;
pub mod sobj;
pub mod state;
pub mod tev;
pub mod texp;
pub mod texp_make;
#[cfg(test)]
mod texp_tests;
pub mod toy_fall;

use std::collections::BTreeMap;

use melee_data::archive::DataRef;
use melee_sim::game::handles::FighterId;
use melee_sim::hsd::Objects;
use melee_sim::hsd::display::CameraView;
use melee_sim::hsd::gobj::GObjId;
use melee_sim::hsd::tobj::{self, TObjId};
use melee_sim::mtx::Mtx34;

/// A shape setup's matrix mark (`pobj.c`'s `mtx_mark`): the joint whose matrices it loaded
/// and how (`HSD_MTX_RIGID`, `HSD_MTX_ENVELOPE`, or 0 for none).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MtxMark {
    pub obj: Option<melee_sim::hsd::jobj::JObjId>,
    pub mark: u32,
}

/// `HSD_MTX_RIGID`.
pub const MTX_RIGID: u32 = 1;
/// `HSD_MTX_ENVELOPE`.
pub const MTX_ENVELOPE: u32 = 2;

/// HAL's display statics the renderer keeps from draw to draw, as the original keeps them
/// from frame to frame.
#[derive(Default)]
pub struct Hsd {
    pub state: state::State,
    pub tev: tev::TevState,
    pub lights: lobj::LightState,
    /// The light set a fighter's material sets up after its render mode, as the last
    /// `Draw::LightsAfterRenderMode` named it, until that material's setup loads it.
    pub lights_after_render_mode: Option<u16>,
    /// The vertex description whose arrays and attributes were last set (`setupArrayDesc`'s
    /// `prev_vtxdesclist_array`, `setupVtxDesc`'s `prev_vtxdesc`).
    pub prev_array: Option<DataRef>,
    pub prev_vtxdesc: Option<DataRef>,
    /// The shapes' matrix marks (`mtx_mark[2]`), which `HSD_PObjSetMtxMark` never stores
    /// for the slots HAL passes, so they stay as `HSD_PObjClearMtxMark` left them: no
    /// joint's, with the mark it was given.
    pub mtx_mark: [MtxMark; 2],
    /// The texture chain of the material being drawn (`tobj_head`), and the resources its
    /// setup gave its textures.
    pub tobj_chain: Vec<TObjId>,
    pub assigned: Assigned,
    /// The shadow textures shadowed materials take after their own (`tobj_shadows`), as the
    /// last `Draw::Shadows` named them.
    pub shadows: Vec<TObjId>,
    /// Each app-SRT's view matrix and screen scales, as the last `Draw::AppSrt` named them.
    pub app_srts: rustc_hash::FxHashMap<melee_sim::hsd::appsrt::AppSrtId, (Mtx34, [f32; 2])>,
    /// The light vector highlight textures take, as the last `Draw::Hilight` named it (none
    /// without an infinite light).
    pub hilight: Option<melee_sim::vec::Vec3>,
    /// The toon texture's image (`tobj_toon->imagedesc`), as the last `Draw::Toon` named it.
    pub toon: Option<tobj::ImageRef>,
    /// The draw flags of the fighter whose materials set up, as the last
    /// `Draw::FighterFlags` named them.
    pub fighter_flags: Option<melee_sim::hsd::display::FighterFlags>,
    /// The draw flags (`xDCF`) of the item whose materials set up, as the last
    /// `Draw::ItemFlags` named them.
    pub item_flags: Option<u8>,
    /// The current camera and the matrices it gives.
    pub camera: Option<CameraView>,
    pub inv_view: Option<Mtx34>,
    /// The render pass: offscreen into a texture, or the screen.
    pub offscreen: bool,
    /// The erase color the display pass set for the next erase (`Draw::EraseColor`,
    /// `HSD_SetEraseColor`), until that erase.
    pub erase_color: Option<crate::gx::Color>,
    /// The GObj being drawn (`HSD_GObj_804D7814`) and its fighter, if it's one.
    pub rendering: Option<GObjId>,
    pub rendering_fighter: Option<FighterId>,
    /// The fighters' depth scale for their shapes' normals (`ft_jobj_scale`), as the last
    /// fighter joint drawn left it ([`Draw::FighterJoint`](melee_sim::hsd::display::Draw)).
    pub ft_jobj_scale: FtJObjScale,
    /// What wasn't drawn exactly, counted.
    pub notes: BTreeMap<String, u32>,
    /// Print each draw command and display list called (for debugging).
    pub debug_dl: bool,
    /// The aspect ratio the frame is shown at, when wider than the game's 73:60
    /// (`frame::GAME_ASPECT`; see `frame::widen`).
    pub widescreen: Option<f32>,
    /// Target share of the 640 by 480 EFB width for Fountain of Dreams' water reflection
    /// (`hsd::magnify::enlarged_reflection`, native 80 by 60 is 0.125), or None for the console's
    /// native size.
    pub fod_reflection_ratio: Option<f32>,
    /// Target share of the 640 by 480 EFB width for Pokémon Stadium's jumbotron text screen
    /// (`hsd::magnify::enlarged_corner`, native 250 by 160 is ~0.39), or None for the console's
    /// native size.
    pub stadium_screen_ratio: Option<f32>,
    /// Slippi's cosmetic codes, done in the presentation (`crate::cosmetic`): the game camera
    /// drawn without the quake's displacement, and the stock icons as the PAL version draws
    /// them.
    pub no_screen_shake: bool,
    pub pal_stock_icons: bool,
    /// The current camera's shake, which no screen shake leaves out of it and of the views
    /// the pass derived from it.
    pub unshake: Option<crate::cosmetic::Unshake>,
    /// The current camera's view as the display pass recorded it, before the presentation
    /// moved it (blended, or the shake left out): the lights set up in it take the drawn one.
    pub camera_recorded: Option<Mtx34>,
    /// The matrix the drawn GObj's joints are drawn through in its world space (PAL stock
    /// icons' row, `cosmetic::pal_stock_row`; a player's tag without the shake,
    /// `cosmetic::tag_fix`).
    pub model_fix: Option<Mtx34>,
    /// The game camera of the last display passes drawn, kept from frame to frame while no
    /// screen shake or rollback camera smoothing is active: the players' tags were placed
    /// through the pass before's.
    pub pass_cameras: crate::cosmetic::PassCameras,
    /// Presentation-only rollback camera smoothing ([`crate::cosmetic::RollbackCamera`]).
    pub rollback_camera: crate::cosmetic::RollbackCamera,
    /// The current camera is the tags' and camera adjustment is active: its text is the names'.
    pub tags_camera: bool,
    /// What a frame between two ticks keeps track of as it draws (`crate::blend`).
    pub motion: Motion,
    /// The movie frame the planes' images hold (its file, record offset, and the three planes'
    /// dynamic residency tokens), decoded once while resident.
    pub movie: Option<(melee_data::archive::ArchiveId, u32, [u64; 3])>,
    /// Reusable decoded Y/U/V plane storage for [`Self::movie`].
    pub movie_planes: melee_sim::thp::Planes,
    /// The album's images' bytes the display holds, by image: `(addr, version, residency)`.
    pub album: Vec<(u32, u32, u64)>,
    /// Refraction's indirect maps currently resident by slot: `(slot, table, residency)`.
    pub refract_maps: Vec<(u8, DataRef, u64)>,
    /// Reusable scratch buffers for `draw::shape_anim_disp` so morphing shapes do not allocate
    /// descriptor, vertex, and normal vectors on every draw.
    pub shape_descs: Vec<(u32, u32, u32)>,
    pub shape_verts: Vec<[f32; 3]>,
    pub shape_norms: Vec<[f32; 3]>,
    /// Reusable scratch buffers for sword afterimage rendering (`afterimage.rs`).
    pub afterimage_cum: Vec<f32>,
    pub afterimage_verts: Vec<(melee_sim::vec::Vec3, [u8; 4])>,
    /// `lbl_804D6070`, `lbl_804D6074`: the debug text's glyph scale, as the last screen set it.
    pub text_scale: (f64, f64),
    /// The host's times for the performance monitor, which the player sets before each frame
    /// in place of the timeline's (`PerfHost`); none in checks.
    pub perf_host: Option<PerfHost>,
}

/// The performance monitor's times as the host measures them, in 60ths of a second, and its
/// own copy of the drawn times' statics (`fn_80392934`'s), which they update each time the
/// monitor draws. They reach only the drawing, never the simulation.
#[derive(Clone, Copy, Debug, Default)]
pub struct PerfHost {
    /// The last frame's CPU, draw and total time.
    pub times: [f32; 3],
    /// Frames shown over the last second.
    pub frame_renew: i32,
    pub stats: melee_sim::game::perf::Stats,
}

/// `ft_jobj_scale`: the matrix that undoes a flat fighter's joint scale in view space, and
/// whether the last fighter joint drawn had a depth scale.
#[derive(Clone, Copy, Debug, Default)]
pub struct FtJObjScale {
    pub mtx: Mtx34,
    pub has_z_scale: bool,
}

/// A frame's blending state as it draws (`crate::blend`): unused, and left as it is, for a
/// frame of one tick.
#[derive(Default)]
pub struct Motion {
    /// The current camera as B has it, before blending: views the pass derived from it (the
    /// lights') take the blended one.
    pub camera_b: Option<CameraView>,
    /// Identity `(CObjId, alloc_gen, per_camera_occurrence)` of the active camera pass so named
    /// shape views, App-SRTs, and SisText views never blend across a camera pass change or
    /// reallocated camera slot.
    pub current_camera: crate::blend::CameraKey,
    /// The current camera's draws blend: every camera except screen wipes and blur
    /// (`blend::camera_blends`).
    pub camera_blends: bool,
    /// The joints being drawn blend: A drew the shape too.
    pub joints: bool,
    /// Cameras whose view did not blend this frame (e.g. shadow camera cut on respawn/teleport),
    /// so shadow texture projection snaps to B instead of lerping across the cut.
    pub cut_cameras: Vec<melee_sim::hsd::cobj::CObjId>,
    /// Blended Fountain of Dreams reflection projection+view matrix (pre-widescreen) when the
    /// reflection camera blended this frame.
    pub reflection_mtx: Option<Mtx34>,
    /// Blended shadow texture projection+view matrices built from the actual drawn shadow camera
    /// when `ShadowCopy` ran under a blended camera this frame.
    pub shadow_mtxs: Vec<(melee_sim::hsd::shadow::ShadowId, Mtx34)>,
    /// Presentation-only refraction texture projection matrix built directly from the drawn
    /// camera (already widened if widescreen is active) when `RefractCopy` ran under a blended
    /// camera this frame.
    pub refract_mtx: Option<Mtx34>,
    /// Per-frame memo of `Blend::joint_and_turn` keyed by base-relative `JObjId` slot and
    /// `joint_memo_gen` so enveloped shapes don't re-decompose/slerp the same joint dozens of
    /// times per blended frame.
    joint_memo_gen: u32,
    joint_memo_base: u32,
    joint_memo: Vec<(u32, Mtx34, f32)>,
    /// Cross-subframe cache of `Decomposed::of` pairs for blended joints across subframes of the
    /// same `(A, B)` tick pair.
    joint_decomp: crate::blend::JointDecompCache,
    /// Per-frame memo of `_HSD_mkEnvelopeModelNodeMtx` keyed by base-relative `JObjId` slot,
    /// `env_node_gen`, and whether `joints` blending is active, so enveloped PObjs sharing a
    /// non-root joint skip redundant ancestor walks and matrix inverses.
    env_node_gen: u32,
    env_node_base: u32,
    env_node_memo: Vec<(u32, bool, Mtx34)>,
    /// How many times each camera has drawn this frame, each app-SRT's view been named,
    /// each shape drawn, and each SisText drawn.
    cameras: Vec<(melee_sim::hsd::cobj::CObjId, u16)>,
    app_srts: rustc_hash::FxHashMap<melee_sim::hsd::appsrt::AppSrtId, u16>,
    shapes: rustc_hash::FxHashMap<crate::blend::ShapeKey, u16>,
    sis_texts: Vec<(melee_sim::hsd::sis::TextId, u16)>,
}

impl Motion {
    /// Clears per-frame presentation matrices and camera-cut tracking (must run on every frame,
    /// blended or unblended, so unblended frames never inherit stale matrices from a prior frame).
    pub fn clear_frame(&mut self) {
        self.camera_b = None;
        self.current_camera = None;
        self.camera_blends = false;
        self.joints = false;
        self.cut_cameras.clear();
        self.reflection_mtx = None;
        self.shadow_mtxs.clear();
        self.refract_mtx = None;
        self.env_node_gen = self.env_node_gen.wrapping_add(1);
        if self.env_node_gen == 0 {
            self.env_node_memo.iter_mut().for_each(|e| e.0 = 0);
            self.env_node_gen = 1;
        }
    }

    /// A new blended frame: nothing drawn yet.
    pub fn start(&mut self) {
        self.clear_frame();
        self.joint_memo_gen = self.joint_memo_gen.wrapping_add(1);
        if self.joint_memo_gen == 0 {
            self.joint_memo.iter_mut().for_each(|e| e.0 = 0);
            self.joint_memo_gen = 1;
        }
        self.cameras.clear();
        self.app_srts.clear();
        self.shapes.clear();
        self.sis_texts.clear();
    }

    /// Memoized `Blend::joint_and_turn` for the current blended frame, bit-identical to calling
    /// `b.joint_and_turn(objs, j)` directly.
    pub fn joint_and_turn(
        &mut self,
        b: crate::blend::Blend<'_>,
        objs: &Objects,
        j: melee_sim::hsd::jobj::JObjId,
    ) -> (Mtx34, f32) {
        let base = objs.jobjs.pool.base();
        if base != self.joint_memo_base {
            self.joint_memo.clear();
            self.joint_memo_base = base;
        }
        let Some(slot) = j.raw().checked_sub(base).map(|i| i as usize) else {
            return b.joint_and_turn(objs, j);
        };
        if let Some(&(g, m, rz)) = self.joint_memo.get(slot)
            && g == self.joint_memo_gen
        {
            return (m, rz);
        }
        let (m, rz) = b.joint_and_turn_cached(objs, j, &mut self.joint_decomp);
        if self.joint_memo.len() <= slot {
            self.joint_memo.resize(slot + 1, (0, Mtx34::IDENTITY, 0.0));
        }
        self.joint_memo[slot] = (self.joint_memo_gen, m, rz);
        (m, rz)
    }

    /// Looks up a per-frame memoized `_HSD_mkEnvelopeModelNodeMtx` for joint `j` and pose mode
    /// `blended`.
    #[inline]
    pub fn env_node_get(
        &mut self,
        base: u32,
        j: melee_sim::hsd::jobj::JObjId,
        blended: bool,
    ) -> Option<Mtx34> {
        if base != self.env_node_base {
            self.env_node_memo.clear();
            self.env_node_base = base;
            return None;
        }
        let slot = j.raw().checked_sub(base)? as usize;
        self.env_node_memo
            .get(slot)
            .filter(|&&(g, b, _)| g == self.env_node_gen && b == blended)
            .map(|&(_, _, m)| m)
    }

    /// Stores a per-frame memoized `_HSD_mkEnvelopeModelNodeMtx` for joint `j` and pose mode
    /// `blended`.
    #[inline]
    pub fn env_node_put(
        &mut self,
        base: u32,
        j: melee_sim::hsd::jobj::JObjId,
        blended: bool,
        m: Mtx34,
    ) {
        if base != self.env_node_base {
            self.env_node_memo.clear();
            self.env_node_base = base;
        }
        let Some(slot) = j.raw().checked_sub(base).map(|i| i as usize) else {
            return;
        };
        if self.env_node_memo.len() <= slot {
            self.env_node_memo
                .resize(slot + 1, (0, false, Mtx34::IDENTITY));
        }
        self.env_node_memo[slot] = (self.env_node_gen, blended, m);
    }

    /// Memoized `Blend::joint` for the current blended frame.
    #[inline]
    pub fn joint(
        &mut self,
        b: crate::blend::Blend<'_>,
        objs: &Objects,
        j: melee_sim::hsd::jobj::JObjId,
    ) -> Mtx34 {
        self.joint_and_turn(b, objs, j).0
    }

    /// How many times shape `key` was drawn before this time in the frame.
    pub fn next_shape(&mut self, key: crate::blend::ShapeKey) -> u16 {
        let n = self.shapes.entry(key).or_default();
        *n += 1;
        *n - 1
    }

    /// How many times camera `c` drew before this time in the frame.
    pub fn next_camera(&mut self, c: melee_sim::hsd::cobj::CObjId) -> u16 {
        next(&mut self.cameras, c)
    }

    /// How many times app-SRT `s`'s view was named before this time in the frame.
    pub fn next_app_srt(&mut self, s: melee_sim::hsd::appsrt::AppSrtId) -> u16 {
        let n = self.app_srts.entry(s).or_default();
        *n += 1;
        *n - 1
    }

    /// How many times text `t` drew before this time in the frame.
    pub fn next_sis_text(&mut self, t: melee_sim::hsd::sis::TextId) -> u16 {
        next(&mut self.sis_texts, t)
    }
}

fn next<K: PartialEq>(counts: &mut Vec<(K, u16)>, k: K) -> u16 {
    match counts.iter_mut().find(|(x, _)| *x == k) {
        Some((_, n)) => {
            *n += 1;
            *n - 1
        }
        None => {
            counts.push((k, 1));
            0
        }
    }
}

impl Hsd {
    /// A view the display pass derived from the current camera's (an instance joint's, an
    /// app-SRT's), without the camera's shake when no screen shake leaves it out.
    pub fn unshaken(&self, m: &Mtx34) -> Mtx34 {
        match self.unshake {
            Some(u) => u.derived(m),
            None => *m,
        }
    }

    /// The view a joint of the drawn GObj is drawn in: `vmtx`, through the GObj's own matrix
    /// if it has one (PAL stock icons' row).
    pub fn posed(&self, vmtx: Mtx34) -> Mtx34 {
        match self.model_fix {
            Some(m) => vmtx.concat(&m),
            None => vmtx,
        }
    }

    /// The current camera's view matrix.
    pub fn view_mtx(&self) -> Mtx34 {
        self.camera.map_or(Mtx34::IDENTITY, |c| c.view_mtx)
    }

    /// The current camera's inverse view matrix (`HSD_CObjGetInvViewingMtxPtrDirect`).
    pub fn inv_view_mtx(&mut self) -> Mtx34 {
        if self.inv_view.is_none() {
            self.inv_view = Some(self.view_mtx().inverse().unwrap_or_default());
        }
        self.inv_view.unwrap_or_default()
    }

    /// The fighter whose callback draws.
    pub fn fighter(&self) -> Option<FighterId> {
        self.rendering_fighter
    }

    pub fn note(&mut self, what: String) {
        *self.notes.entry(what).or_default() += 1;
    }

    pub fn note_once(&mut self, what: &str) {
        self.note_n(what, 1);
    }

    pub fn note_n(&mut self, what: &str, count: u32) {
        if let Some(n) = self.notes.get_mut(what) {
            *n += count;
        } else {
            self.notes.insert(what.to_owned(), count);
        }
    }
}

/// A texture's map, coordinates and matrix for the chain being drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TexRes {
    pub id: u32,
    pub coord: u32,
    pub mtxid: u32,
}

/// The resources `HSD_TObjSetup` gave the textures of the chain being drawn. The original
/// assigns them each time it sets a chain up, so textures several chains share (the shadows')
/// have the drawn chain's, which the simulation's state, left by the pass's last setup, needn't
/// hold.
#[derive(Default)]
pub struct Assigned(Vec<(TObjId, TexRes)>);

impl Assigned {
    /// Empties the current texture-assignment list while keeping its backing allocation.
    pub fn clear(&mut self) {
        self.0.clear();
    }
    /// A texture's resources: as assigned for the chain, or as the simulation left them.
    pub fn get(&self, objs: &Objects, t: TObjId) -> TexRes {
        self.0
            .iter()
            .find(|(x, _)| *x == t)
            .map_or_else(|| Self::left(objs, t), |&(_, r)| r)
    }

    /// A texture's resources as the simulation left them.
    fn left(objs: &Objects, t: TObjId) -> TexRes {
        let o = &objs.tobjs[t];
        TexRes {
            id: o.id,
            coord: o.coord,
            mtxid: o.mtxid,
        }
    }

    /// Assigns a chain's texture maps, matrices and coordinates in order, keeping room for one
    /// toon and one bump texture, as melee-sim's `tobj::assign_resources` does to the TObjs.
    /// Returns how many coordinates it used, `HSD_TObjAssignResources`.
    #[doc(alias = "HSD_TObjAssignResources")]
    pub fn assign(&mut self, objs: &Objects, chain: &[TObjId]) -> u32 {
        let flags = |t: TObjId| objs.tobjs[t].flags;
        let coord = |t: TObjId| flags(t) & tobj::COORD_MASK;
        let bump = |t: TObjId| flags(t) & tobj::BUMP != 0;
        let (mut toon, mut bumped) = (None, None);
        for &t in chain {
            if coord(t) == tobj::COORD_TOON {
                toon = Some(t);
            } else if bump(t) {
                bumped = Some(t);
            }
        }
        let mut limit = 8u32;
        if toon.is_some() {
            limit -= 1;
        }
        if bumped.is_some() {
            limit -= 2;
        }
        let mut res = std::mem::take(&mut self.0);
        res.clear();
        res.extend(chain.iter().map(|&t| (t, Self::left(objs, t))));
        let (mut texmap_no, mut texcoord_no) = (0u32, 0u32);
        for (t, r) in &mut res {
            let t = *t;
            if coord(t) == tobj::COORD_TOON {
                if Some(t) != toon {
                    r.id = tobj::GX_TEXMAP_NULL;
                }
            } else if bump(t) {
                if Some(t) != bumped {
                    r.id = tobj::GX_TEXMAP_NULL;
                }
            } else if texmap_no < limit {
                r.id = tobj::index_to_texmap(texmap_no);
                texmap_no += 1;
                r.mtxid = tobj::texmap_pt_texmtx(r.id);
                if matches!(
                    coord(t),
                    tobj::COORD_REFLECTION | tobj::COORD_HILIGHT | tobj::COORD_SHADOW
                ) {
                    r.coord = tobj::index_to_texcoord(texcoord_no);
                    texcoord_no += 1;
                }
            } else {
                r.id = tobj::GX_TEXMAP_NULL;
            }
        }
        for (t, r) in &mut res {
            if r.id != tobj::GX_TEXMAP_NULL && !bump(*t) && coord(*t) == tobj::COORD_UV {
                r.coord = tobj::index_to_texcoord(texcoord_no);
                texcoord_no += 1;
            }
        }
        for b in [bumped, toon].into_iter().flatten() {
            let r = &mut res
                .iter_mut()
                .find(|(x, _)| *x == b)
                .expect("the chain's texture")
                .1;
            r.id = tobj::index_to_texmap(texmap_no);
            if Some(b) == bumped {
                texmap_no += 1;
                r.mtxid = crate::gx::enums::GX_TEXMTX9;
                r.coord = tobj::index_to_texcoord(texcoord_no);
                texcoord_no += 2;
            } else {
                r.coord = tobj::index_to_texcoord(texcoord_no);
                texcoord_no += 1;
            }
        }
        self.0 = res;
        texcoord_no
    }
}
