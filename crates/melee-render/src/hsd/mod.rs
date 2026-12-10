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
    /// Bounded cache of decoded immutable `HSD_VtxDescList` records keyed by
    /// `(archive.serial(), offset)`.
    pub(crate) vtx_descs: VtxDescCache,
    /// Per-frame lock-free cache of mapped archive base addresses from [`crate::mem::Space::addr`],
    /// auto-invalidated on every `Space::begin_frame`, archive reclaim, or `Space` change.
    pub(crate) archive_bases: ArchiveBaseCache,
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
    /// Presentation-only Lagless FoD toggle: skips Fountain of Dreams' EFB reflection pass and
    /// removes the reflection texture stage from its water shader without touching simulation.
    pub lagless_fod: bool,
    /// Presentation-only Freeze Final Destination Background toggle: suppresses FD's cycling
    /// background pieces (`map_id 4..=9`) and cycling fog in presentation so simulation and RNG
    /// stay bit-identical with Slippi Dolphin (avoiding the RNG divergence in `FreezeFDSlippi.asm`).
    pub freeze_fd_background: bool,
    /// True while the current `Draw::Rendering` GObj is one of Final Destination's cycling
    /// background pieces and [`Self::freeze_fd_background`] is enabled.
    pub suppress_fd_bg: bool,
    /// Presentation-only Center Align 2P HUD toggle: shifts a 2-player match's HUD elements to
    /// `IfAll.dat`'s centered 2P layout coordinates without touching simulation.
    pub center_align_2p_hud: bool,
    /// Presentation-only Flash Red on Failed L-Cancel port mask (bit `p` enables port `p`,
    /// `0..4`); online sessions restrict this to the local player's port bit only.
    pub flash_red_lcancel_ports: u8,
    /// Per-fighter red flash fade state driven purely by presentation observation.
    pub lcancel_flash: crate::cosmetic::LCancelFlash,
    /// Presentation-only override disabling Melee's 480i GX vertical deflicker copy filter
    /// without altering game/save state (`false` by default = follow `game.main_lib.video`).
    pub no_deflicker: bool,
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
    /// The movie/still frame the planes' images hold (its archive id, archive serial, record
    /// offset or `u32::MAX` for stills, and the three planes' dynamic residency tokens), decoded
    /// once while resident.
    pub movie: Option<(melee_data::archive::ArchiveId, u64, u32, [u64; 3])>,
    /// Recent movie/still frames `(archive_id, serial, record_offset_or_u32_max)` that failed to
    /// decode, cached in a small fixed ring so corrupt/truncated files are not re-decoded every
    /// frame (even when multiple broken assets are drawn in one frame) while archive reload or
    /// `Archives::clone_from` ID reuse invalidates automatically.
    pub still_failed: [Option<(melee_data::archive::ArchiveId, u64, u32)>; 4],
    pub still_failed_next: u8,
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

/// Decoded attribute entry from an immutable DAT `HSD_VtxDescList`.
#[derive(Clone, Copy)]
pub(crate) struct VtxAttr {
    pub attr: u32,
    pub desc_type: u32,
    pub comp_cnt: u32,
    pub comp_type: u32,
    pub frac: u8,
    pub stride: u8,
    /// Offset within the descriptor's archive of `data.ptr(d.at(0x14))` when
    /// `desc_type != GX_DIRECT`.
    pub array_offset: Option<u32>,
}

/// Maximum cached `HSD_VtxDescList` descriptors retained in [`VtxDescCache`].
const MAX_VTX_DESCS: usize = 4096;
/// Maximum cached `ArchiveId` slot cached inline in [`ArchiveBaseCache`].
const MAX_CACHED_ARCHIVE_ID: usize = 4096;

/// Per-frame archive base-address cache avoiding repeated `Space::ranges` `RwLock` reads and
/// `slot.used` stores for the same archive within a single frame.
#[derive(Default)]
pub(crate) struct ArchiveBaseCache {
    epoch: (u64, u32, u64),
    bases: Vec<u32>,
}

impl ArchiveBaseCache {
    #[inline]
    pub(crate) fn addr(
        &mut self,
        space: &crate::mem::Space,
        data: &melee_data::archive::Archives,
        r: DataRef,
    ) -> u32 {
        let epoch = space.archive_epoch();
        if epoch != self.epoch {
            self.bases.fill(0);
            self.epoch = epoch;
        }
        let idx = usize::from(r.archive.0);
        if let Some(&base) = self.bases.get(idx)
            && base != 0
        {
            return base + r.offset;
        }
        let base = space.addr(
            data,
            DataRef {
                archive: r.archive,
                offset: 0,
            },
        );
        let after = space.archive_epoch();
        if after != self.epoch {
            self.bases.fill(0);
            self.epoch = after;
        }
        if idx < MAX_CACHED_ARCHIVE_ID {
            if self.bases.len() <= idx {
                self.bases.resize(idx + 1, 0);
            }
            self.bases[idx] = base;
        }
        base + r.offset
    }
}

/// Bounded cache of decoded immutable `HSD_VtxDescList` records keyed by
/// `(archive.serial(), offset)`, with a 1-slot front cache for back-to-back
/// `setup_array_desc` / `setup_vtx_desc` calls on the same shape.
type VtxDescSpan = Option<(u32, u16)>;

#[derive(Default)]
pub(crate) struct VtxDescCache {
    map: rustc_hash::FxHashMap<(u64, u32), VtxDescSpan>,
    attrs: Vec<VtxAttr>,
    last: Option<((u64, u32), VtxDescSpan)>,
    /// Start index of a transient uncached decode (when `start`/`len` overflowed `u32`/`u16`)
    /// so the next lookup truncates it instead of leaking `attrs`.
    transient_start: Option<usize>,
}

/// Walks a bounded `HSD_VtxDescList` in `verts`'s archive, invoking `f` for each complete
/// 24-byte attribute descriptor up to `GX_VA_NULL`. Returns `None` if the list reaches the end of
/// the archive without `GX_VA_NULL` or has a truncated record.
pub(crate) fn for_each_vtx_desc(
    data: &melee_data::archive::Archives,
    verts: DataRef,
    mut f: impl FnMut(VtxAttr),
) -> Option<()> {
    let bytes = data.get(verts.archive).data();
    let mut off = verts.offset as usize;
    loop {
        let attr_bytes = bytes.get(off..off.checked_add(4)?)?;
        let attr = u32::from_be_bytes(attr_bytes.try_into().unwrap());
        if attr == crate::gx::enums::GX_VA_NULL {
            return Some(());
        }
        let rec = bytes.get(off..off.checked_add(0x18)?)?;
        let desc_type = u32::from_be_bytes(rec[4..8].try_into().unwrap());
        let array_offset = if desc_type != crate::gx::enums::GX_DIRECT {
            let ptr_off = u32::try_from(off + 0x14).ok()?;
            match data.ptr(DataRef {
                archive: verts.archive,
                offset: ptr_off,
            }) {
                Some(p) => {
                    if p.archive != verts.archive || (p.offset as usize) >= bytes.len() {
                        return None;
                    }
                    Some(p.offset)
                }
                None => None,
            }
        } else {
            None
        };
        f(VtxAttr {
            attr,
            desc_type,
            comp_cnt: u32::from_be_bytes(rec[8..12].try_into().unwrap()),
            comp_type: u32::from_be_bytes(rec[0xC..0x10].try_into().unwrap()),
            frac: rec[0x10],
            stride: u16::from_be_bytes([rec[0x12], rec[0x13]]) as u8,
            array_offset,
        });
        off += 0x18;
    }
}

/// Bounds-checked scalar fields of an `HSD_ImageDesc` (independent of its texel pointer, so
/// overrides such as `album_image` can replace the texels while reusing the checked fields).
pub(crate) struct CheckedImageDescFields {
    pub width: u16,
    pub height: u16,
    pub format: u32,
    pub mipmap: bool,
    pub min_lod: f32,
    pub max_lod: f32,
}

/// Bounds-checked fields of an `HSD_ImageDesc`, shared between GPU texture warm-up (`gpu::prep`)
/// and live `TObj` drawing (`hsd::draw`, `hsd::magnify`).
pub(crate) struct CheckedImageDesc {
    pub ptr: DataRef,
    pub width: u16,
    pub height: u16,
    pub format: u32,
    pub mipmap: bool,
    pub min_lod: f32,
    pub max_lod: f32,
}

/// Reads an `HSD_ImageDesc`'s scalar fields with archive bounds checks so neither texture warm-up
/// nor live drawing panics on truncated descriptors. Non-mipmapped descriptors with only `0x10`
/// bytes remaining default their unused LOD floats to `0.0`.
pub(crate) fn read_image_desc_fields(
    data: &melee_data::archive::Archives,
    d: DataRef,
) -> Option<CheckedImageDescFields> {
    let len = data.get(d.archive).data().len();
    let off = d.offset as usize;
    if off.checked_add(0x10)? > len {
        return None;
    }
    let width = data.u16(d.at(4));
    let height = data.u16(d.at(6));
    let format = data.u32(d.at(8));
    let mipmap = data.u32(d.at(0xC)) != 0;
    let has_lod = off.checked_add(0x18).is_some_and(|end| end <= len);
    if mipmap && !has_lod {
        return None;
    }
    let (min_lod, max_lod) = if has_lod {
        (data.f32(d.at(0x10)), data.f32(d.at(0x14)))
    } else {
        (0.0, 0.0)
    };
    Some(CheckedImageDescFields {
        width,
        height,
        format,
        mipmap,
        min_lod,
        max_lod,
    })
}

/// Reads an `HSD_ImageDesc` (including its relocated texel pointer) with archive bounds checks.
pub(crate) fn read_image_desc(
    data: &melee_data::archive::Archives,
    d: DataRef,
) -> Option<CheckedImageDesc> {
    let f = read_image_desc_fields(data, d)?;
    let ptr = data.ptr(d)?;
    Some(CheckedImageDesc {
        ptr,
        width: f.width,
        height: f.height,
        format: f.format,
        mipmap: f.mipmap,
        min_lod: f.min_lod,
        max_lod: f.max_lod,
    })
}

/// Bounds-checked fields of an `HSD_TlutDesc`, shared between GPU texture warm-up and live drawing.
pub(crate) struct CheckedTlutDesc {
    pub lut: Option<DataRef>,
    pub format: u32,
    pub tlut_name: u32,
    pub n_entries: u16,
}

/// Reads an `HSD_TlutDesc` with archive bounds checks (`0x10` bytes).
pub(crate) fn read_tlut_desc(
    data: &melee_data::archive::Archives,
    t: DataRef,
) -> Option<CheckedTlutDesc> {
    let len = data.get(t.archive).data().len();
    if (t.offset as usize).checked_add(0x10)? > len {
        return None;
    }
    Some(CheckedTlutDesc {
        lut: data.ptr(t),
        format: data.u32(t.at(4)),
        tlut_name: data.u32(t.at(8)),
        n_entries: data.u16(t.at(0xC)),
    })
}

impl VtxDescCache {
    #[inline]
    pub(crate) fn get_or_decode(
        &mut self,
        data: &melee_data::archive::Archives,
        verts: DataRef,
    ) -> Option<(usize, usize)> {
        if let Some(start) = self.transient_start.take() {
            self.attrs.truncate(start);
        }
        let key = (data.get(verts.archive).serial(), verts.offset);
        if let Some((k, cached)) = self.last
            && k == key
        {
            return cached.map(|(s, l)| (s as usize, l as usize));
        }
        if let Some(&cached) = self.map.get(&key) {
            self.last = Some((key, cached));
            return cached.map(|(s, l)| (s as usize, l as usize));
        }
        let start = self.attrs.len();
        if for_each_vtx_desc(data, verts, |a| self.attrs.push(a)).is_none() {
            self.attrs.truncate(start);
            if self.map.len() < MAX_VTX_DESCS {
                self.map.insert(key, None);
            }
            self.last = Some((key, None));
            return None;
        }
        let len = self.attrs.len() - start;
        if self.map.len() >= MAX_VTX_DESCS {
            self.map.clear();
            self.last = None;
            if start > 0 {
                self.attrs.copy_within(start.., 0);
                self.attrs.truncate(len);
            }
            if let Ok(l) = u16::try_from(len) {
                self.map.insert(key, Some((0, l)));
                self.last = Some((key, Some((0, l))));
            } else {
                self.transient_start = Some(0);
            }
            return Some((0, len));
        }
        if let (Ok(s), Ok(l)) = (u32::try_from(start), u16::try_from(len)) {
            self.map.insert(key, Some((s, l)));
            self.last = Some((key, Some((s, l))));
        } else {
            self.transient_start = Some(start);
        }
        Some((start, len))
    }

    #[inline]
    pub(crate) fn slice(&self, (start, len): (usize, usize)) -> &[VtxAttr] {
        &self.attrs[start..start + len]
    }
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
    /// True while drawing a fighter that just entered `CLIFF_CATCH` on tick B, suppressing joint
    /// blending for that fighter's single-tick ledge snap.
    pub fighter_snapped: bool,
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
        self.fighter_snapped = false;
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

#[cfg(test)]
mod vtx_desc_cache_tests {
    use super::*;
    use melee_data::archive::{Archive, ArchiveId, Archives};

    fn make_vtx_archive(stride: u16, array_off: u32) -> Archive {
        // Two 0x18-byte HSD_VtxDescList entries: GX_VA_POS (9) + terminator GX_VA_NULL (0xFF).
        let mut data = vec![0u8; 0x60];
        data[0..4].copy_from_slice(&9u32.to_be_bytes()); // attr = GX_VA_POS
        data[4..8].copy_from_slice(&2u32.to_be_bytes()); // type = GX_INDEX8 (non-direct)
        data[8..12].copy_from_slice(&1u32.to_be_bytes()); // comp_cnt
        data[12..16].copy_from_slice(&4u32.to_be_bytes()); // comp_type = GX_F32
        data[16] = 0; // frac
        data[18..20].copy_from_slice(&stride.to_be_bytes());
        data[20..24].copy_from_slice(&array_off.to_be_bytes());
        data[0x18..0x1C].copy_from_slice(&crate::gx::enums::GX_VA_NULL.to_be_bytes());
        let mut file = vec![0u8; 0x20];
        file.extend_from_slice(&data);
        file.extend_from_slice(&20u32.to_be_bytes()); // reloc at offset 0x14
        let len = file.len() as u32;
        file[..4].copy_from_slice(&len.to_be_bytes());
        file[4..8].copy_from_slice(&(data.len() as u32).to_be_bytes());
        file[8..12].copy_from_slice(&1u32.to_be_bytes());
        Archive::parse(&file).expect("valid DAT")
    }

    #[test]
    fn vtx_desc_cache_distinguishes_archives_by_serial_and_stays_bounded() {
        let mut cache = VtxDescCache::default();
        let mut a1 = Archives::default();
        let id1 = a1.add(make_vtx_archive(12, 0x30));
        let mut a2 = Archives::default();
        let id2 = a2.add(make_vtx_archive(24, 0x40));
        assert_eq!(id1, ArchiveId(0));
        assert_eq!(id2, ArchiveId(0));

        let s1 = cache
            .get_or_decode(
                &a1,
                DataRef {
                    archive: id1,
                    offset: 0,
                },
            )
            .expect("valid vtx desc");
        assert_eq!(cache.slice(s1).len(), 1);
        assert_eq!(cache.slice(s1)[0].stride, 12);
        assert_eq!(cache.slice(s1)[0].array_offset, Some(0x30));

        // Same (ArchiveId(0), offset 0) in a different Archive instance must miss via serial.
        let s2 = cache
            .get_or_decode(
                &a2,
                DataRef {
                    archive: id2,
                    offset: 0,
                },
            )
            .expect("valid vtx desc");
        assert_eq!(cache.slice(s2).len(), 1);
        assert_eq!(cache.slice(s2)[0].stride, 24);
        assert_eq!(cache.slice(s2)[0].array_offset, Some(0x40));

        // Filling past MAX_VTX_DESCS clears on the next valid miss and stays bounded.
        for i in 0..MAX_VTX_DESCS {
            cache.map.insert((u64::MAX, i as u32), Some((0, 0)));
        }
        let mut a3 = Archives::default();
        let id3 = a3.add(make_vtx_archive(16, 0x38));
        let s3 = cache
            .get_or_decode(
                &a3,
                DataRef {
                    archive: id3,
                    offset: 0,
                },
            )
            .expect("valid vtx desc");
        assert_eq!(cache.slice(s3)[0].stride, 16);
        assert_eq!(cache.map.len(), 1);
    }

    #[test]
    fn vtx_desc_cache_rejects_truncated_and_unterminated_lists() {
        let make_raw_dat = |data: &[u8]| {
            let mut file = vec![0u8; 0x20];
            file.extend_from_slice(data);
            let len = file.len() as u32;
            file[..4].copy_from_slice(&len.to_be_bytes());
            file[4..8].copy_from_slice(&(data.len() as u32).to_be_bytes());
            Archive::parse(&file).expect("valid DAT container")
        };

        // 1. Unterminated list reaching end of archive without GX_VA_NULL.
        let mut unterminated = vec![0u8; 0x18];
        unterminated[0..4].copy_from_slice(&9u32.to_be_bytes());
        unterminated[4..8].copy_from_slice(&crate::gx::enums::GX_DIRECT.to_be_bytes());

        // 2. Partial trailing descriptor (< 0x18 bytes).
        let mut partial = vec![0u8; 0x10];
        partial[0..4].copy_from_slice(&9u32.to_be_bytes());
        partial[4..8].copy_from_slice(&crate::gx::enums::GX_DIRECT.to_be_bytes());

        let mut archives = Archives::default();
        let id_unterm = archives.add(make_raw_dat(&unterminated));
        let id_partial = archives.add(make_raw_dat(&partial));
        let mut cache = VtxDescCache::default();
        assert!(
            cache
                .get_or_decode(
                    &archives,
                    DataRef {
                        archive: id_unterm,
                        offset: 0
                    }
                )
                .is_none()
        );
        assert!(
            cache
                .get_or_decode(
                    &archives,
                    DataRef {
                        archive: id_partial,
                        offset: 0
                    }
                )
                .is_none()
        );
        // 3. Indexed descriptor whose array relocation target lies outside the archive data block.
        let id_oob_target = archives.add(make_vtx_archive(12, 0xFFFF_F000));
        assert!(
            cache
                .get_or_decode(
                    &archives,
                    DataRef {
                        archive: id_oob_target,
                        offset: 0
                    }
                )
                .is_none()
        );
        // All malformed keys are negative-cached without retaining partial attrs.
        assert!(cache.attrs.is_empty());
        assert_eq!(cache.map.len(), 3);
        assert!(cache.map.values().all(Option::is_none));
        // Repeated lookup hits the negative cache cleanly.
        assert!(
            cache
                .get_or_decode(
                    &archives,
                    DataRef {
                        archive: id_unterm,
                        offset: 0
                    }
                )
                .is_none()
        );
        // A failing decode against a full cache must not evict valid entries.
        for i in 0..MAX_VTX_DESCS {
            cache.map.insert((u64::MAX, i as u32), Some((0, 0)));
        }
        let id_partial2 = archives.add(make_raw_dat(&partial));
        assert!(
            cache
                .get_or_decode(
                    &archives,
                    DataRef {
                        archive: id_partial2,
                        offset: 0
                    }
                )
                .is_none()
        );
        assert!(cache.map.len() >= MAX_VTX_DESCS);
    }

    #[test]
    fn vtx_desc_cache_reclaims_transient_oversized_decode() {
        // Build an archive with u16::MAX + 1 attributes so it cannot be stored in `map`.
        let count = usize::from(u16::MAX) + 1;
        let mut data = vec![0u8; (count + 1) * 0x18];
        for i in 0..count {
            let off = i * 0x18;
            data[off..off + 4].copy_from_slice(&9u32.to_be_bytes());
            data[off + 4..off + 8].copy_from_slice(&crate::gx::enums::GX_DIRECT.to_be_bytes());
        }
        let term = count * 0x18;
        data[term..term + 4].copy_from_slice(&crate::gx::enums::GX_VA_NULL.to_be_bytes());
        let mut file = vec![0u8; 0x20];
        file.extend_from_slice(&data);
        let len = file.len() as u32;
        file[..4].copy_from_slice(&len.to_be_bytes());
        file[4..8].copy_from_slice(&(data.len() as u32).to_be_bytes());
        let big = Archive::parse(&file).expect("valid oversized DAT");

        let mut archives = Archives::default();
        let small_id = archives.add(make_vtx_archive(12, 0x30));
        let big_id = archives.add(big);

        let mut cache = VtxDescCache::default();
        let _ = cache
            .get_or_decode(
                &archives,
                DataRef {
                    archive: small_id,
                    offset: 0,
                },
            )
            .expect("small valid");
        let before = cache.attrs.len();
        let span_big = cache
            .get_or_decode(
                &archives,
                DataRef {
                    archive: big_id,
                    offset: 0,
                },
            )
            .expect("big valid");
        assert_eq!(cache.slice(span_big).len(), count);
        assert!(cache.transient_start.is_some());
        // The next lookup truncates the transient oversized decode without losing cached entries.
        let s_small = cache
            .get_or_decode(
                &archives,
                DataRef {
                    archive: small_id,
                    offset: 0,
                },
            )
            .expect("small cached");
        assert_eq!(cache.slice(s_small)[0].stride, 12);
        assert_eq!(cache.attrs.len(), before);
        assert!(cache.transient_start.is_none());
    }

    #[test]
    fn archive_base_cache_tracks_space_identity_frames_and_reclaims() {
        let mut archives = Archives::default();
        let id0 = archives.add(make_vtx_archive(12, 0x30));
        let id1 = archives.add(make_vtx_archive(24, 0x40));
        let space_a = crate::mem::Space::default();
        let space_b = crate::mem::Space::default();
        let mut cache = ArchiveBaseCache::default();

        // Populate space_a with id0 then id1; space_b in reverse order so id0 gets distinct bases.
        space_a.begin_frame(&[]);
        let a0 = cache.addr(
            &space_a,
            &archives,
            DataRef {
                archive: id0,
                offset: 0x10,
            },
        );
        assert_eq!(
            a0,
            space_a.addr(
                &archives,
                DataRef {
                    archive: id0,
                    offset: 0x10
                }
            )
        );
        // Hit in same frame for a different offset of the same archive.
        assert_eq!(
            cache.addr(
                &space_a,
                &archives,
                DataRef {
                    archive: id0,
                    offset: 0x20
                }
            ),
            a0 + 0x10
        );

        // Switching to a different Space invalidates the cache immediately even at the same frame.
        space_b.begin_frame(&[]);
        let _ = space_b.addr(
            &archives,
            DataRef {
                archive: id1,
                offset: 0,
            },
        );
        let b0 = cache.addr(
            &space_b,
            &archives,
            DataRef {
                archive: id0,
                offset: 0x10,
            },
        );
        assert_ne!(b0, a0);
        assert_eq!(
            b0,
            space_b.addr(
                &archives,
                DataRef {
                    archive: id0,
                    offset: 0x10
                }
            )
        );

        // Advancing frame invalidates the cache so Space::addr stamps the new frame on first use.
        space_b.begin_frame(&[]);
        assert_eq!(
            cache.addr(
                &space_b,
                &archives,
                DataRef {
                    archive: id0,
                    offset: 0x10
                }
            ),
            b0
        );
        assert_eq!(cache.epoch, space_b.archive_epoch());
    }
}
