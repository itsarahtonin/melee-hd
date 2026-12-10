//! Drawing joints' display objects (`displayfunc.c`, `dobj.c`, `mobj.c`, `tobj.c`,
//! `pobj.c`, and the fighters' material class, `ftmaterial.c`): the material set up in GX,
//! then each shape's matrices loaded and its display list called.

use melee_data::archive::{Archives, DataRef};
use melee_sim::game::state::Game;
use melee_sim::hsd::Objects;
use melee_sim::hsd::display::{Draw, TRSP_OPA, TRSP_TEXEDGE, TRSP_XLU};
use melee_sim::hsd::dobj::DObjId;
use melee_sim::hsd::jobj::{self, JObjId};
use melee_sim::hsd::mobj::{self, MObjClass, MObjId};
use melee_sim::hsd::pobj::{self, Binding, PObjId};
use melee_sim::hsd::tobj::{self, ImageRef, TObjId};
use melee_sim::mtx::Mtx34;

use super::lobj::ChannelLights;
use super::state::States;
use super::{Hsd, MTX_ENVELOPE, MTX_RIGID, MtxMark};
use crate::gx::enums::*;
use crate::gx::{Color, Gx, TexObj, TlutObj};
use crate::mem::{Dynamic, Space};

/// What drawing reads: the game as the display pass left it, its data, and the address map.
pub struct Ctx<'a> {
    pub gx: &'a mut Gx,
    pub hsd: &'a mut Hsd,
    pub game: &'a Game,
    pub data: &'a Archives,
    pub space: &'a Space,
    /// A frame between two ticks: the earlier tick's transforms and how far toward the state
    /// drawn the frame shows (`crate::blend`).
    pub blend: Option<crate::blend::Blend<'a>>,
}

const RENDER_SHADOW: u32 = 1 << 26;
const RENDER_TOON: u32 = 1 << 12;
const RENDER_SPECULAR: u32 = 1 << 3;
const TEX_BUMP: u32 = 1 << 24;
const JOBJ_BILLBOARD_FIELD: u32 = 0xE00;
const JOBJ_BILLBOARD: u32 = 0x200;
const JOBJ_VBILLBOARD: u32 = 0x400;
const JOBJ_HBILLBOARD: u32 = 0x600;
const JOBJ_RBILLBOARD: u32 = 0x800;
const JOBJ_PBILLBOARD: u32 = 1 << 13;
/// `FLT_EPSILON` as pobj.c compares envelope weights with.
const FLT_EPSILON: f32 = 1.192_092_9e-7;

/// The matrix normals take from position matrix `src`, `HSD_MtxInverseTranspose`; with the
/// fighters' depth scale `z` first (`ftPartsSetupZScaleMtx`).
fn normal_mtx(src: &Mtx34, z: Option<&Mtx34>) -> Mtx34 {
    match z {
        Some(z) => z.concat(src).hsd_inverse_transpose(),
        None => src.hsd_inverse_transpose(),
    }
}

fn mtx(m: &Mtx34) -> [[f32; 4]; 3] {
    m.m
}

fn color(c: melee_sim::hsd::tobj::Color) -> Color {
    Color::new(c.r, c.g, c.b, c.a)
}

/// The column `c` of a matrix (`HSD_MtxColVec`).
fn col(m: &Mtx34, c: usize) -> melee_sim::vec::Vec3 {
    melee_sim::vec::Vec3::new(m.m[0][c], m.m[1][c], m.m[2][c])
}

fn set_col(m: &mut Mtx34, c: usize, v: melee_sim::vec::Vec3) {
    m.m[0][c] = v.x;
    m.m[1][c] = v.y;
    m.m[2][c] = v.z;
}

/// `HSD_MtxColMag`: `sqrtf` of the squares' single-precision sum, `x² + y²` first (not
/// `PSVECMag`'s paired-single estimate, which can differ in the last bits).
fn col_mag(m: &Mtx34, c: usize) -> f32 {
    use crate::gx::{mem, reg};
    use gekko_fp as fp;
    let sq = |r: usize| fp::fmuls(reg(m.m[r][c]), reg(m.m[r][c]));
    melee_sim::math::sqrt(mem(fp::fadds(fp::fadds(sq(1), sq(0)), sq(2))))
}

/// `HSD_JObjMakePositionMtx`: the joint's matrix in view space, turned toward the camera for
/// a billboard.
pub fn position_mtx(objs: &Objects, j: JObjId, vmtx: &Mtx34) -> Mtx34 {
    let o = &objs.jobjs[j];
    position_mtx_of(o.flags, &o.mtx, o.rotate.z, vmtx)
}

/// [`position_mtx`] for a joint with `flags`, world matrix `mtx` and rotation about z
/// `rotate_z` (blended ones, `crate::blend`), a billboard turned as `mkBillBoardMtx`,
/// `mkVBillBoardMtx`, `mkHBillBoardMtx` or `mkRBillBoardMtx` turns it.
#[doc(alias = "HSD_JObjMakePositionMtx")]
#[doc(alias = "mkBillBoardMtx")]
#[doc(alias = "mkVBillBoardMtx")]
#[doc(alias = "mkHBillBoardMtx")]
pub fn position_mtx_of(flags: u32, mtx: &Mtx34, rotate_z: f32, vmtx: &Mtx34) -> Mtx34 {
    use melee_sim::vec::Vec3;
    let mut src = vmtx.concat(mtx);
    if crate::mutation::on("HSD_JObjMakePositionMtx") {
        src.m[0][3] += 1.0;
    }
    let field = flags & JOBJ_BILLBOARD_FIELD;
    if field == 0 {
        return src;
    }
    let pb = flags & JOBJ_PBILLBOARD != 0;
    let mut dst = Mtx34::default();
    match field {
        JOBJ_BILLBOARD => {
            let sx = col_mag(&src, 0);
            let mut sz = col_mag(&src, 2);
            let mut ay = col(&src, 1);
            let mut sy = ay.sdk_length();
            let pos = col(&src, 3);
            let (ax, az) = if pb {
                let ax = pos.sdk_cross(ay);
                ay = ax.sdk_cross(pos);
                sz /= -pos.sdk_length();
                (ax, pos)
            } else {
                let z = Vec3::new(0.0, 0.0, 1.0);
                let ax = ay.sdk_cross(z);
                ay = z.sdk_cross(ax);
                sz /= z.sdk_length();
                (ax, z)
            };
            let sx = sx / ax.sdk_length();
            sy /= ay.sdk_length();
            set_col(&mut dst, 0, Vec3::new(sx * ax.x, sx * ax.y, sx * ax.z));
            set_col(&mut dst, 1, Vec3::new(sy * ay.x, sy * ay.y, sy * ay.z));
            set_col(&mut dst, 2, Vec3::new(sz * az.x, sz * az.y, sz * az.z));
            set_col(&mut dst, 3, pos);
            if crate::mutation::on("mkBillBoardMtx") {
                dst.m[0][3] += 1.0;
            }
        }
        JOBJ_VBILLBOARD => {
            let pos = col(&src, 3);
            let ay = col(&src, 1);
            let mut sx = col_mag(&src, 0);
            let mut sz = col_mag(&src, 2);
            let ax = if pb {
                pos.sdk_cross(ay)
            } else {
                ay.sdk_cross(Vec3::new(0.0, 0.0, 1.0))
            };
            let az = ax.sdk_cross(ay);
            sx /= ax.sdk_length();
            sz /= az.sdk_length();
            set_col(&mut dst, 0, Vec3::new(sx * ax.x, sx * ax.y, sx * ax.z));
            set_col(&mut dst, 1, ay);
            set_col(&mut dst, 2, Vec3::new(sz * az.x, sz * az.y, sz * az.z));
            set_col(&mut dst, 3, pos);
            if crate::mutation::on("mkVBillBoardMtx") {
                dst.m[0][3] += 1.0;
            }
        }
        JOBJ_HBILLBOARD => {
            let pos = col(&src, 3);
            let ax = col(&src, 0);
            let mut sy = col_mag(&src, 1);
            let mut sz = col_mag(&src, 2);
            let az = if pb {
                let y = melee_sim::math::sqrt(pos.x * pos.x + pos.z * pos.z);
                let uy = Vec3::new(-pos.y / y * pos.x, y, -pos.y / y * pos.z);
                ax.sdk_cross(uy)
            } else {
                ax.sdk_cross(Vec3::new(0.0, 1.0, 0.0))
            };
            let ay = az.sdk_cross(ax);
            sy /= ay.sdk_length();
            sz /= az.sdk_length();
            set_col(&mut dst, 0, ax);
            set_col(&mut dst, 1, Vec3::new(sy * ay.x, sy * ay.y, sy * ay.z));
            set_col(&mut dst, 2, Vec3::new(sz * az.x, sz * az.y, sz * az.z));
            set_col(&mut dst, 3, pos);
            if crate::mutation::on("mkHBillBoardMtx") {
                dst.m[0][3] += 1.0;
            }
        }
        JOBJ_RBILLBOARD => {
            let scl = Mtx34::scale(col_mag(&src, 0), col_mag(&src, 1), col_mag(&src, 2));
            let mut rot = Mtx34::rotation(melee_sim::mtx::Axis::Z, rotate_z);
            for r in 0..3 {
                rot.m[r][3] = src.m[r][3];
            }
            dst = rot.concat(&scl);
        }
        _ => panic!("unkown type of billboard."),
    }
    dst
}

/// Fills `out` with the texture chain a material draws with: the toon texture first for a
/// toon material while it has an image (`toon`, as the display pass had it at the draw), the
/// shadow textures (`shadows`, likewise) after its own for a shadowed one (`HSD_MObjSetup`).
pub fn fill_material_chain(
    out: &mut Vec<TObjId>,
    objs: &Objects,
    m: MObjId,
    rendermode: u32,
    shadows: &[TObjId],
    toon: Option<ImageRef>,
) {
    out.clear();
    if rendermode & RENDER_TOON != 0
        && toon.is_some()
        && let Some(toon) = objs.mobjs.toon
    {
        out.push(toon);
    }
    out.extend(objs.tobjs.chain(objs.mobjs[m].tobj));
    if rendermode & RENDER_SHADOW != 0 {
        out.extend_from_slice(shadows);
    }
}

/// An image a texture shows: where its texels are, its size, format, mipmapping and levels
/// (`HSD_ImageDesc`).
#[derive(Clone, Copy, Debug)]
pub struct Image {
    pub ptr: u32,
    pub width: u16,
    pub height: u16,
    pub format: u32,
    pub mipmap: bool,
    pub min_lod: f32,
    pub max_lod: f32,
}

impl<'a> Ctx<'a> {
    fn objs(&self) -> &Objects {
        &self.game.objs
    }

    /// A joint's world matrix: blended toward the state drawn while the joints being drawn
    /// blend (`hsd::Motion::joints`), memoized per blended frame, else as the display pass left it.
    fn jmtx(&mut self, j: JObjId) -> Mtx34 {
        match self.blend {
            Some(b) if self.hsd.motion.joints => self.hsd.motion.joint(b, &self.game.objs, j),
            _ => self.game.objs.jobjs[j].mtx,
        }
    }

    /// The matrix a joint's shapes draw with in the view `vmtx` (`position_mtx`), its world
    /// matrix and billboard turn blended as [`Ctx::jmtx`] blends.
    fn joint_position_mtx(&mut self, j: JObjId, vmtx: &Mtx34) -> Mtx34 {
        let flags = self.game.objs.jobjs[j].flags;
        match self.blend {
            Some(b) if self.hsd.motion.joints => {
                let (m, rz) = self.hsd.motion.joint_and_turn(b, &self.game.objs, j);
                position_mtx_of(flags, &m, rz, vmtx)
            }
            _ => {
                let o = &self.game.objs.jobjs[j];
                position_mtx_of(flags, &o.mtx, o.rotate.z, vmtx)
            }
        }
    }

    /// The image a texture shows, with its texels' address.
    fn image(&mut self, t: TObjId) -> Option<Image> {
        let objs = self.objs();
        // The toon texture shows the image the display pass named as the material set up.
        let imagedesc = if objs.mobjs.toon == Some(t) {
            self.hsd.toon
        } else {
            objs.tobjs[t].imagedesc
        };
        match imagedesc {
            Some(ImageRef::Data(d)) => {
                if let Some(img) = self.album_image(d) {
                    return Some(img);
                }
                if let Some(img) = self.reflection_image(d) {
                    return Some(img);
                }
                let data = self.data;
                let desc = super::read_image_desc(data, d)?;
                let ptr = self.hsd.archive_bases.addr(self.space, data, desc.ptr);
                Some(Image {
                    ptr,
                    width: desc.width,
                    height: desc.height,
                    format: desc.format,
                    mipmap: desc.mipmap,
                    min_lod: desc.min_lod,
                    max_lod: desc.max_lod,
                })
            }
            Some(ImageRef::Shadow(s)) => {
                // A shadow's texture keeps its image in the shadow.
                let img = objs.shadows[s.0].image;
                let size = crate::gx::get_tex_buffer_size(img.width, img.height, img.format, 0, 0);
                Some(Image {
                    ptr: self.space.dynamic(Dynamic::Shadow(s.0), size),
                    width: img.width,
                    height: img.height,
                    format: img.format,
                    mipmap: false,
                    min_lod: 0.0,
                    max_lod: 0.0,
                })
            }
            Some(ImageRef::Static(at)) => self.static_image(at),
            Some(ImageRef::Screen(n)) => self.screen_image(n),
            Some(ImageRef::Refract(i)) => self.refract_map_image(i),
            Some(ImageRef::RefractFrame) => Some(self.refract_frame_image()),
            None => None,
        }
    }

    /// `TObjSetupMtx`'s loads.
    fn tobj_setup_mtx(&mut self, t: TObjId) {
        let objs = &self.game.objs;
        let o = &objs.tobjs[t];
        let coord = o.flags & tobj::COORD_MASK;
        if coord == tobj::COORD_TOON {
            return;
        }
        let m = match self.blend {
            Some(b) if self.hsd.motion.camera_blends && coord != tobj::COORD_SHADOW => {
                b.tobj(objs, t)
            }
            _ => o.mtx,
        };
        let mtxid = self.hsd.assigned.get(objs, t).mtxid;
        match coord {
            tobj::COORD_REFLECTION => {
                let mut r = [[0f32; 4]; 3];
                for (i, row) in r.iter_mut().enumerate() {
                    let src = m.m[i];
                    row[0] = 0.5 * src[0];
                    row[1] = -0.5 * src[1];
                    row[2] = 0.0;
                    row[3] = 0.5 * src[0] + 0.5 * src[1] + src[2] + src[3];
                }
                self.gx.load_tex_mtx_imm(&r, mtxid, GX_MTX3X4);
            }
            tobj::COORD_HILIGHT => match self.hsd.hilight {
                Some(v) => {
                    let mut ldir = self.hsd.view_mtx().rotate(v);
                    ldir.z += -1.0;
                    let h = ldir.sdk_normalize();
                    let half = [h.x * -0.5, h.y * -0.5, h.z * -0.5];
                    let r = [
                        [
                            m.m[0][0] * half[0],
                            m.m[0][0] * half[1],
                            m.m[0][0] * half[2],
                            m.m[0][0] * 0.5 + m.m[0][3],
                        ],
                        [
                            m.m[1][0] * half[0],
                            m.m[1][0] * half[1],
                            m.m[1][0] * half[2],
                            m.m[1][0] * 0.5 + m.m[1][3],
                        ],
                        [0.0, 0.0, 0.0, 1.0],
                    ];
                    self.gx.load_tex_mtx_imm(&r, mtxid, GX_MTX3X4);
                }
                None => {
                    let zero = [[0.0, 0.0, 0.0, 1.0], [0.0, 0.0, 0.0, 1.0], [0.0; 4]];
                    self.gx.load_tex_mtx_imm(&zero, mtxid, GX_MTX3X4);
                }
            },
            tobj::COORD_SHADOW => {
                let is_reflection = matches!(o.imagedesc, Some(ImageRef::Data(d)) if self.reflection_image(d).is_some());
                let shadow_blended = if self.blend.is_some()
                    && let Some(ImageRef::Shadow(s)) = o.imagedesc
                {
                    self.hsd
                        .motion
                        .shadow_mtxs
                        .iter()
                        .rev()
                        .find(|(id, _)| *id == s)
                        .map(|(_, sm)| *sm)
                } else {
                    None
                };
                let shadow_camera_cut = matches!(
                    o.imagedesc,
                    Some(ImageRef::Shadow(s))
                        if objs.shadows[s.0]
                            .camera
                            .is_some_and(|c| self.hsd.motion.cut_cameras.contains(&c))
                );
                let mut m = if is_reflection && self.blend.is_some() {
                    self.hsd.motion.reflection_mtx.unwrap_or(m)
                } else if let Some(sm) = shadow_blended {
                    sm
                } else if shadow_camera_cut {
                    m
                } else {
                    match self.blend {
                        Some(b) => b.shadow_tobj(objs, t, &m),
                        None => m,
                    }
                };
                // Fountain of Dreams' reflection, its camera widened in widescreen.
                if is_reflection
                    && let Some((_, _, k)) = self.reflection_rect()
                    && k != 1.0
                {
                    m = super::magnify::widen_projection(&m, k);
                }
                let inv = self.hsd.inv_view_mtx();
                let r = m.concat(&inv);
                self.gx.load_tex_mtx_imm(&r.m, mtxid, GX_MTX3X4);
            }
            _ => {
                if o.flags & TEX_BUMP != 0 {
                    self.gx.load_tex_mtx_imm(&m.m[..2], mtxid, GX_MTX2X4);
                } else {
                    self.gx.load_tex_mtx_imm(&m.m, mtxid, GX_MTX3X4);
                }
            }
        }
    }

    /// `HSD_TObjSetup`'s GX side: each texture's matrix and image loaded, palettes shared
    /// between textures whose entry counts match (as the original's comparison does).
    pub fn tobj_setup(&mut self, chain: &[TObjId]) {
        if chain.is_empty() {
            self.hsd.assigned.clear();
            return;
        }
        let num = self.hsd.assigned.assign(&self.game.objs, chain);
        if num > 0 {
            self.hsd
                .tev
                .register_tex_gen(tobj::index_to_texcoord(num - 1));
        }
        let mut tluts = [(0u16, 0u32); 8];
        let mut n_tluts = 0usize;
        let (mut tlut_name, mut big_tlut_name) = (GX_TLUT0, GX_BIGTLUT0);
        for &t in chain {
            let id = self.hsd.assigned.get(&self.game.objs, t).id;
            if id == tobj::GX_TEXMAP_NULL {
                continue;
            }
            self.tobj_setup_mtx(t);
            let Some(img) = self.image(t) else { continue };
            let data = self.data;
            let lod = match self.game.objs.tobjs[t].lod.get() {
                Some(l) => Some((
                    data.u32(l),
                    data.f32(l.at(4)),
                    data.u8(l.at(8)),
                    data.u8(l.at(9)),
                    data.u32(l.at(0xC)),
                )),
                // Refraction's textures take theirs from the executable.
                None => self.refract_lod(t),
            };
            let o = &self.game.objs.tobjs[t];
            let (mut min_filter, lod_bias, bias_clamp, edge_lod, aniso) =
                lod.unwrap_or((GX_LIN_MIP_LIN, 0.0, GX_FALSE, GX_FALSE, GX_ANISO_1));
            let mut texobj = TexObj::default();
            let mipmap = u8::from(img.mipmap);
            match img.format {
                GX_TF_C4 | GX_TF_C8 | GX_TF_C14X2 => {
                    let tlut = if o.tlut_no != 0xFF {
                        o.tluttbl()
                            .and_then(|tbl| data.ptr(tbl.table.at(4 * u32::from(o.tlut_no))))
                    } else {
                        o.tlut.get()
                    };
                    let Some(tlut_desc) = tlut.and_then(|t| super::read_tlut_desc(data, t)) else {
                        self.hsd
                            .note("a color-indexed texture without a valid palette".into());
                        continue;
                    };
                    let n_entries = tlut_desc.n_entries;
                    let name = if let Some(&(_, name)) =
                        tluts[..n_tluts].iter().find(|x| x.0 == n_entries)
                    {
                        name
                    } else if n_tluts < 8 {
                        let name = if n_entries >= 256 {
                            big_tlut_name += 1;
                            big_tlut_name - 1
                        } else {
                            tlut_name += 1;
                            tlut_name - 1
                        };
                        let mut tlutobj = TlutObj::default();
                        let lut = tlut_desc
                            .lut
                            .map_or(0, |p| self.hsd.archive_bases.addr(self.space, data, p));
                        self.gx
                            .init_tlut_obj(&mut tlutobj, lut, tlut_desc.format, n_entries);
                        self.gx.load_tlut(&tlutobj, name);
                        tluts[n_tluts] = (n_entries, name);
                        n_tluts += 1;
                        name
                    } else {
                        GX_TLUT0
                    };
                    self.gx.init_tex_obj_ci(
                        &mut texobj,
                        img.ptr,
                        img.width,
                        img.height,
                        img.format,
                        o.wrap_s,
                        o.wrap_t,
                        mipmap,
                        name,
                    );
                    if min_filter == GX_LIN_MIP_LIN {
                        min_filter = GX_LIN_MIP_NEAR;
                    }
                }
                _ => {
                    self.gx.init_tex_obj(
                        &mut texobj,
                        img.ptr,
                        img.width,
                        img.height,
                        img.format,
                        o.wrap_s,
                        o.wrap_t,
                        mipmap,
                    );
                }
            }
            if !img.mipmap {
                min_filter &= 1;
            }
            self.gx.init_tex_obj_lod(
                &mut texobj,
                min_filter,
                o.mag_filt,
                img.min_lod,
                img.max_lod,
                lod_bias,
                bias_clamp,
                edge_lod,
                aniso,
            );
            self.gx.load_tex_obj(&texobj, id);
        }
    }

    /// `HSD_TObjSetupTextureCoordGen`.
    #[doc(alias = "HSD_TObjSetupTextureCoordGen")]
    pub fn tobj_setup_coord_gen(&mut self, chain: &[TObjId]) {
        for &t in chain {
            let o = &self.game.objs.tobjs[t];
            let r = self.hsd.assigned.get(&self.game.objs, t);
            if r.id == tobj::GX_TEXMAP_NULL {
                continue;
            }
            let coord = o.flags & tobj::COORD_MASK;
            if o.flags & TEX_BUMP != 0 {
                self.coord_gen(t);
                // `setupTextureCoordGenBump`.
                let mask = self.hsd.lights.set.mask_diffuse;
                let i = (0..8).find(|i| mask & (1 << i) != 0).unwrap_or(0);
                self.gx.set_tex_coord_gen(
                    r.coord + 1,
                    GX_TG_BUMP0 + i,
                    tobj::texcoord_to_texgen_src(r.coord),
                    GX_IDENTITY,
                );
            } else if coord == tobj::COORD_TOON {
                self.gx
                    .set_tex_coord_gen(r.coord, GX_TG_SRTG, o.src, GX_IDENTITY);
            } else {
                self.coord_gen(t);
            }
        }
    }

    /// `setupTextureCoordGen`.
    fn coord_gen(&mut self, t: TObjId) {
        let o = &self.game.objs.tobjs[t];
        let r = self.hsd.assigned.get(&self.game.objs, t);
        match o.flags & tobj::COORD_MASK {
            tobj::COORD_SHADOW => self.gx.set_tex_coord_gen2(
                r.coord,
                GX_TG_MTX3X4,
                GX_TG_POS,
                GX_PNMTX0,
                GX_DISABLE,
                r.mtxid,
            ),
            tobj::COORD_REFLECTION | tobj::COORD_HILIGHT => self.gx.set_tex_coord_gen2(
                r.coord,
                GX_TG_MTX3X4,
                GX_TG_NRM,
                GX_TEXMTX0,
                GX_ENABLE,
                r.mtxid,
            ),
            _ if o.flags & TEX_BUMP != 0 => {
                self.gx
                    .set_tex_coord_gen(r.coord, GX_TG_MTX2X4, o.src, r.mtxid)
            }
            _ => self.gx.set_tex_coord_gen2(
                r.coord,
                GX_TG_MTX2X4,
                o.src,
                GX_IDENTITY,
                GX_DISABLE,
                r.mtxid,
            ),
        }
    }

    /// `HSD_MObjSetup` for HAL's material class: colors, textures, TEV and render mode, with
    /// `rendermode_extra` and the pixel-engine settings `pe_override` for callers that change
    /// them.
    pub fn mobj_setup(
        &mut self,
        m: MObjId,
        rendermode_extra: u32,
        pe_override: Option<mobj::PeDesc>,
    ) {
        let (_, rendermode) = self.mobj_setup_tev_part(m);
        let pe = pe_override.or(self.game.objs.mobjs[m].pe);
        self.mobj_setup_render_mode(rendermode | rendermode_extra, pe);
    }

    /// `HSD_MObjSetup` up to the material's TEV (`setup_tev`), which every class's setup
    /// shares: the material's colors, its textures and their coordinates, then its compiled
    /// and volatile stages. Returns the compiled stages (`mobj->tevdesc`, `mobj->texp`) and
    /// the material's render mode.
    pub fn mobj_setup_tev_part(
        &mut self,
        m: MObjId,
    ) -> (std::borrow::Cow<'a, super::texp::TevDesc>, u32) {
        self.hsd.tev.init_tev();
        let o = &self.game.objs.mobjs[m];
        let rendermode = o.rendermode;
        let mat = o.mat.expect("a material without its colors");
        let c = |c: melee_sim::hsd::tobj::Color| color(c);
        self.hsd.state.set_material_color(
            c(mat.ambient),
            c(mat.diffuse),
            c(mat.specular),
            mat.alpha,
        );
        if rendermode & RENDER_SPECULAR != 0 {
            self.hsd.state.set_material_shininess(mat.shininess);
        }
        let mut chain = std::mem::take(&mut self.hsd.tobj_chain);
        fill_material_chain(
            &mut chain,
            &self.game.objs,
            m,
            rendermode,
            &self.hsd.shadows,
            self.hsd.toon,
        );
        self.tobj_setup(&chain);
        self.tobj_setup_coord_gen(&chain);
        let desc = self.setup_tev(m, &chain, rendermode);
        // The chain `HSD_TObjSetup` made current, which the shapes' matrix setup asks for its
        // reflection and highlight textures (`HSD_PObjGetSetupFlags`): the material set up,
        // which for a metal or clear fighter isn't the display object's own.
        self.hsd.tobj_chain = chain;
        (desc, rendermode)
    }

    /// The end of `HSD_MObjSetup`: `HSD_SetupRenderModeWithCustomPE`.
    pub fn mobj_setup_render_mode(&mut self, rendermode: u32, pe: Option<mobj::PeDesc>) {
        let objs = &self.game.objs;
        let mut lights = ChannelLights {
            state: &mut self.hsd.lights,
            objs,
        };
        States {
            state: &mut self.hsd.state,
            tev: &mut self.hsd.tev,
        }
        .setup_render_mode(self.gx, rendermode, pe.as_ref(), &mut lights);
    }

    /// `MObjSetupTev`: the material's compiled stages (`mobj->tevdesc`, as its last compile
    /// made them from its textures then), then the volatile ones from its textures now.
    fn setup_tev(
        &mut self,
        m: MObjId,
        chain: &[TObjId],
        rendermode: u32,
    ) -> std::borrow::Cow<'a, super::texp::TevDesc> {
        let objs = &self.game.objs;
        let desc = match &objs.mobjs[m].tev {
            Some(d) => std::borrow::Cow::Borrowed(d),
            None => {
                self.hsd.note_once("a material never compiled");
                std::borrow::Cow::Owned(super::texp_make::compile_material(objs, m, chain))
            }
        };
        super::texp_make::mobj_setup_tev(
            self.gx,
            &mut self.hsd.tev,
            objs,
            &self.hsd.assigned,
            &desc,
            chain,
            rendermode,
        );
        desc
    }

    /// `HSD_PObjDisp`: culling, the shape's matrices (a fighter's shape's by the fighters'
    /// class, `ftParts_PObjSetupMtx`), then its display list.
    #[doc(alias = "ftParts_PObjSetupMtx")]
    fn pobj_disp(&mut self, j: JObjId, p: PObjId, vmtx: &Mtx34, pmtx: &Mtx34, rendermode: u32) {
        let objs = &self.game.objs;
        let po = &objs.pobjs[p];
        let cull = match po.flags & (3 << 14) {
            0 => GX_CULL_NONE,
            0x4000 => GX_CULL_FRONT,
            0x8000 => GX_CULL_BACK,
            _ => return,
        };
        self.hsd.state.set_cull_mode(self.gx, cull);
        // A fighter's shape (`ftParts_PObjSetupMtx`) takes the fighters' setups while the last
        // fighter joint drawn left a depth scale (Flat Zone's flat fighters), HAL's otherwise.
        let z = (po.class == melee_sim::hsd::heap::Class::FtPObj
            && self.hsd.ft_jobj_scale.has_z_scale)
            .then_some(self.hsd.ft_jobj_scale.mtx);
        match po.ty() {
            pobj::SKIN => match po.u {
                Binding::Skin(Some(s)) => {
                    self.setup_shared_vtx_mtx(j, s, vmtx, pmtx, rendermode, z.as_ref())
                }
                _ => self.setup_rigid_mtx(j, pmtx, rendermode, z.as_ref()),
            },
            pobj::SHAPEANIM => self.setup_rigid_mtx(j, pmtx, rendermode, z.as_ref()),
            pobj::ENVELOPE => self.setup_envelope_mtx(j, p, vmtx, rendermode, z.as_ref()),
            _ => {}
        }
        let objs = &self.game.objs;
        let po = &objs.pobjs[p];
        let (Some(verts), Some(display)) = (po.verts.get(), po.display.get()) else {
            return;
        };
        let n_display = po.n_display;
        if po.ty() == pobj::SHAPEANIM {
            self.shape_anim_disp(p, verts, display, n_display);
            return;
        }
        if !self.setup_array_desc(verts) || !self.setup_vtx_desc(verts) {
            return;
        }
        let addr = self.hsd.archive_bases.addr(self.space, self.data, display);
        if self.hsd.debug_dl {
            let mut b = vec![0u8; (usize::from(n_display) << 5).min(4096)];
            self.space.read(self.data, addr, &mut b);
            let a = self.data.get(display.archive);
            let relocs: Vec<u32> = a
                .relocs()
                .iter()
                .copied()
                .filter(|&r| r >= display.offset && r < display.offset + b.len() as u32)
                .collect();
            let names: Vec<&str> = a.publics().map(|p| p.0).take(3).collect();
            eprintln!(
                "DL {display:?} {names:?} n {n_display} relocs {relocs:x?} {:02x?}",
                b
            );
        }
        // Records name the list and its arrays' descriptions, so the fast renderer finds its
        // mesh without looking either up by address.
        self.gx.list_name = (self.gx.arrays_of == Some(verts)).then(|| {
            let id = |r: DataRef| u32::from(r.archive.0);
            [id(display), display.offset, id(verts), verts.offset]
        });
        self.gx.call_display_list(addr, u32::from(n_display) << 5);
    }

    /// `PObjDispShapeAnim`: the shape's arrays and vertex descriptions as a morph draws them
    /// (`setupShapeAnimArrayDesc`, `setupShapeAnimVtxDesc`: positions and normals sent
    /// directly as floats), the shapes blended (`drawShapeAnim`, `pobj::blend_shape`, as the
    /// simulation's display pass blends them into its buffers), and the display list sent
    /// again with the blended vertices (`interpretShapeAnimDisplayList`).
    #[doc(alias = "setupShapeAnimArrayDesc")]
    #[doc(alias = "setupShapeAnimVtxDesc")]
    #[doc(alias = "interpretShapeAnimDisplayList")]
    fn shape_anim_disp(&mut self, p: PObjId, verts: DataRef, display: DataRef, n_display: u16) {
        let data = self.data;
        let Some(span) = self.hsd.vtx_descs.get_or_decode(data, verts) else {
            return;
        };
        let mut archive_base = None;
        for &a in self.hsd.vtx_descs.slice(span) {
            if a.desc_type != GX_DIRECT && !matches!(a.attr, GX_VA_POS | GX_VA_NRM | GX_VA_NBT) {
                let base = match a.array_offset {
                    Some(off) => {
                        let ab = *archive_base.get_or_insert_with(|| {
                            self.hsd.archive_bases.addr(
                                self.space,
                                data,
                                DataRef {
                                    archive: verts.archive,
                                    offset: 0,
                                },
                            )
                        });
                        let Some(addr) = ab.checked_add(off) else {
                            return;
                        };
                        addr
                    }
                    None => 0,
                };
                self.gx.set_array(a.attr, base, a.stride);
            }
        }
        self.hsd.prev_array = None;
        self.gx.clear_vtx_desc();
        self.hsd.shape_descs.clear();
        for &a in self.hsd.vtx_descs.slice(span) {
            match a.attr {
                GX_VA_NRM | GX_VA_POS | GX_VA_NBT => {
                    self.gx.set_vtx_desc(a.attr, GX_DIRECT);
                    self.gx
                        .set_vtx_attr_fmt(GX_VTXFMT0, a.attr, a.comp_cnt, GX_F32, 0);
                }
                GX_VA_PNMTXIDX..=GX_VA_TEX7MTXIDX => self.gx.set_vtx_desc(a.attr, a.desc_type),
                _ => {
                    self.gx.set_vtx_desc(a.attr, a.desc_type);
                    self.gx
                        .set_vtx_attr_fmt(GX_VTXFMT0, a.attr, a.comp_cnt, a.comp_type, a.frac);
                }
            }
            self.hsd
                .shape_descs
                .push((a.attr, a.desc_type, a.comp_type));
        }
        self.hsd.prev_vtxdesc = None;
        let Some(set) = self.game.objs.pobjs.shape_set_ref(p) else {
            panic!("a shape animation without its shape set");
        };
        pobj::blend_shape_into(
            data,
            set,
            &mut self.hsd.shape_verts,
            &mut self.hsd.shape_norms,
        );
        let descs = &self.hsd.shape_descs;
        let vertex = &self.hsd.shape_verts;
        let normal = &self.hsd.shape_norms;
        let length = (u32::from(n_display) << 5) as usize;
        let Some(list) = data
            .get(display.archive)
            .data()
            .get(display.offset as usize..)
            .map(|s| &s[..length.min(s.len())])
        else {
            return;
        };
        let mut at = 0usize;
        let mut skipped_attr = false;
        while at + 3 < list.len() {
            let op = list[at];
            let n = u16::from_be_bytes([list[at + 1], list[at + 2]]);
            if u32::from(op) & 0xF8 == 0 {
                break;
            }
            let Some(m) =
                validate_morph_primitive(&list[at..], descs, n, vertex.len(), normal.len())
            else {
                break;
            };
            self.gx.begin(u32::from(op) & 0xF8, u32::from(op) & 7, n);
            let mut pos = at + 3;
            let next = |pos: &mut usize| -> u8 {
                let b = list[*pos];
                *pos += 1;
                b
            };
            for _ in 0..n {
                for &(attr, ty, comp) in descs {
                    let mut idx = u16::from(next(&mut pos));
                    let wide = ty == GX_INDEX16;
                    match attr {
                        GX_VA_PNMTXIDX..=GX_VA_TEX7MTXIDX => self.gx.tex_coord1u8(idx as u8),
                        GX_VA_POS => {
                            if wide {
                                idx = (idx << 8) | u16::from(next(&mut pos));
                            }
                            let v = vertex[usize::from(idx)];
                            self.gx.position3f32(v[0], v[1], v[2]);
                        }
                        GX_VA_NRM => {
                            if wide {
                                idx = (idx << 8) | u16::from(next(&mut pos));
                            }
                            let v = normal[usize::from(idx)];
                            self.gx.normal3f32(v[0], v[1], v[2]);
                        }
                        GX_VA_NBT => {
                            if wide {
                                idx = (idx << 8) | u16::from(next(&mut pos));
                            }
                            let i = usize::from(idx) * 3;
                            for v in &normal[i..i + 3] {
                                self.gx.normal3f32(v[0], v[1], v[2]);
                            }
                        }
                        GX_VA_TEX0..=GX_VA_TEX7 => {
                            if wide {
                                idx = (idx << 8) | u16::from(next(&mut pos));
                                self.gx.tex_coord1x16(idx);
                            } else {
                                self.gx.tex_coord1x8(idx as u8);
                            }
                        }
                        GX_VA_CLR0 | GX_VA_CLR1 => {
                            if wide {
                                idx = (idx << 8) | u16::from(next(&mut pos));
                                self.gx.color1x16(idx);
                            } else if ty == GX_INDEX8 {
                                self.gx.color1x8(idx as u8);
                            } else {
                                match comp {
                                    GX_RGB565 | GX_RGBA4 => {
                                        let lo = u16::from(next(&mut pos));
                                        self.gx.color1u16((idx << 8) | lo);
                                    }
                                    GX_RGB8 | GX_RGBA6 => {
                                        let (g, b) = (list[pos], list[pos + 1]);
                                        pos += 2;
                                        self.gx.color3u8(idx as u8, g, b);
                                    }
                                    GX_RGBA8 | GX_RGBX8 => {
                                        let (g, b, a) = (list[pos], list[pos + 1], list[pos + 2]);
                                        pos += 3;
                                        self.gx.color4u8(idx as u8, g, b, a);
                                    }
                                    _ => {}
                                }
                            }
                        }
                        _ => {
                            if wide {
                                next(&mut pos);
                            }
                            skipped_attr = true;
                        }
                    }
                }
            }
            self.gx.end();
            at += m;
        }
        if skipped_attr {
            self.hsd
                .note_once("a shape animation's attribute sysdolphin skips");
        }
    }

    /// `GetSetupFlags`: (normals, normal projection).
    fn setup_flags(&self, j: JObjId, rendermode: u32) -> (bool, bool) {
        if rendermode & RENDER_SHADOW != 0 {
            return (false, false);
        }
        let objs = self.objs();
        let mut normal = objs.jobjs[j].flags & jobj::LIGHTING != 0;
        let chain = &self.hsd.tobj_chain;
        let by = |ty: u32| {
            chain
                .iter()
                .any(|&t| objs.tobjs[t].flags & tobj::COORD_MASK == ty)
        };
        let proj = by(tobj::COORD_REFLECTION) || by(tobj::COORD_HILIGHT);
        normal |= proj;
        (normal, proj)
    }

    /// `SetupRigidModelMtx` (its matrix mark never matches: `HSD_PObjSetMtxMark` stores
    /// nothing), or with the fighters' depth scale `z`, `ftPartsSetupRigidMtx`, which reads
    /// the mark through `HSD_PObjGetMtxMark`.
    #[doc(alias = "ftPartsSetupRigidMtx")]
    #[doc(alias = "SetupRigidModelMtx")]
    #[doc(alias = "HSD_PObjGetMtxMark")]
    fn setup_rigid_mtx(&mut self, j: JObjId, pmtx: &Mtx34, rendermode: u32, z: Option<&Mtx34>) {
        let mark = if z.is_some() && crate::mutation::on("HSD_PObjGetMtxMark") {
            MtxMark {
                obj: Some(j),
                mark: MTX_RIGID,
            }
        } else {
            self.hsd.mtx_mark[0]
        };
        if mark.obj == Some(j) && mark.mark == MTX_RIGID {
            return;
        }
        self.set_mtx_mark(0, j);
        self.gx.set_current_mtx(GX_PNMTX0);
        self.gx.load_pos_mtx_imm(&mtx(pmtx), GX_PNMTX0);
        let (normal, proj) = self.setup_flags(j, rendermode);
        if normal {
            let n = normal_mtx(pmtx, z);
            if self.objs().jobjs[j].flags & jobj::LIGHTING != 0 {
                self.gx.load_nrm_mtx_imm(&mtx(&n), GX_PNMTX0);
            }
            if proj {
                self.gx.load_tex_mtx_imm(&n.m, GX_TEXMTX0, GX_MTX3X4);
            }
        }
    }

    /// `HSD_PObjSetMtxMark(idx, jobj, HSD_MTX_RIGID)`: stores nothing, since the original's
    /// test keeps slots 0 and 1 from being written.
    #[doc(alias = "HSD_PObjSetMtxMark")]
    fn set_mtx_mark(&mut self, idx: usize, j: JObjId) {
        if crate::mutation::on("HSD_PObjSetMtxMark") {
            self.hsd.mtx_mark[idx] = MtxMark {
                obj: Some(j),
                mark: MTX_RIGID,
            };
        }
    }

    /// `HSD_PObjClearMtxMark(NULL, mark)`: both marks no joint's, with `mark`.
    #[doc(alias = "HSD_PObjClearMtxMark")]
    fn clear_mtx_mark(&mut self, mark: u32) {
        let mark = if crate::mutation::on("HSD_PObjClearMtxMark") {
            MTX_RIGID
        } else {
            mark
        };
        self.hsd.mtx_mark = [MtxMark { obj: None, mark }; 2];
    }

    /// `SetupSharedVtxModelMtx`: each joint whose mark doesn't match (neither the joint's
    /// nor `HSD_MTX_RIGID`, which `HSD_PObjClearMtxMark` never leaves) adds its flag
    /// (`SETUP_JOINT0`, `SETUP_JOINT1`), and none returns; those flags share their values
    /// with `SETUP_NORMAL` and `SETUP_REFLECTION`, so with both, as always, the setup makes
    /// the normal matrices and loads them as texture matrices too, whatever `GetSetupFlags`
    /// adds. Both joints' position matrices load whatever the flags (the original's tests
    /// are `flags | SETUP_JOINT0`). Only Dream Land's (`GrOp.dat`) shapes on the disc share
    /// vertices (`melee-disc-scan pobjs`), no fighter's, so the fighters'
    /// `ftPartsSetupSharedVtxMtx` (their depth scale `z`) is dead (`ledger/dead.txt`).
    #[doc(alias = "SetupSharedVtxModelMtx")]
    fn setup_shared_vtx_mtx(
        &mut self,
        j: JObjId,
        s: JObjId,
        vmtx: &Mtx34,
        pmtx: &Mtx34,
        rendermode: u32,
        z: Option<&Mtx34>,
    ) {
        let [m0, m1] = self.hsd.mtx_mark;
        let joint0 = m0.obj != Some(j) && m0.mark != MTX_RIGID;
        let joint1 = m1.obj != Some(s) && m1.mark != MTX_RIGID;
        if !joint0 && !joint1 {
            return;
        }
        let (normal, proj) = self.setup_flags(j, rendermode);
        // `SETUP_NORMAL` (= `SETUP_JOINT0`) and `SETUP_NORMAL_PROJECTION` (6, which
        // `SETUP_JOINT1` = `SETUP_REFLECTION` meets).
        let normal = normal || joint0;
        let proj = proj || joint1;
        let lighting = self.objs().jobjs[j].flags & jobj::LIGHTING != 0;
        self.gx.set_current_mtx(GX_PNMTX0);
        self.gx.load_pos_mtx_imm(&mtx(pmtx), GX_PNMTX0);
        if normal {
            let n0 = normal_mtx(pmtx, z);
            if lighting {
                self.gx.load_nrm_mtx_imm(&mtx(&n0), GX_PNMTX0);
            }
            if proj {
                self.gx.load_tex_mtx_imm(&n0.m, GX_TEXMTX0, GX_MTX3X4);
            }
        }
        let mut m = vmtx.concat(&self.jmtx(s));
        if crate::mutation::on("SetupSharedVtxModelMtx") {
            m.m[0][3] += 1.0;
        }
        self.gx.load_pos_mtx_imm(&mtx(&m), GX_PNMTX1);
        if normal {
            let n1 = normal_mtx(&m, z);
            if lighting {
                self.gx.load_nrm_mtx_imm(&mtx(&n1), GX_PNMTX1);
            }
            if proj {
                self.gx.load_tex_mtx_imm(&n1.m, GX_TEXMTX1, GX_MTX3X4);
            }
        }
    }

    /// `_HSD_mkEnvelopeModelNodeMtx`: for joint `j` under a skeleton, the matrix from its
    /// skeleton's space to its own.
    #[doc(alias = "_HSD_mkEnvelopeModelNodeMtx")]
    fn envelope_model_node_mtx(&mut self, j: JObjId) -> Mtx34 {
        let blended = self.blend.is_some() && self.hsd.motion.joints;
        let base = self.game.objs.jobjs.pool.base();
        let mut m = if let Some(cached) = self.hsd.motion.env_node_get(base, j, blended) {
            cached
        } else {
            let objs = &self.game.objs;
            let x = std::iter::successors(Some(j), |&x| objs.jobjs[x].parent)
                .find(|&x| objs.jobjs[x].flags & (jobj::SKELETON | jobj::SKELETON_ROOT) != 0)
                .expect("an enveloped shape's joint without a skeleton");
            let x_flags = objs.jobjs[x].flags;
            let x_env = objs.jobjs.envelopemtx(x);
            let computed = if x == j {
                x_env
                    .expect("a skeleton without an envelope matrix")
                    .inverse()
                    .unwrap_or_default()
            } else if x_flags & jobj::SKELETON_ROOT != 0 {
                let mx = self.jmtx(x);
                let mj = self.jmtx(j);
                mx.hsd_inverse_concat(&mj)
            } else {
                let n = self.jmtx(x).concat(&x_env.expect("no envelope matrix"));
                let mj = self.jmtx(j);
                n.hsd_inverse_concat(&mj)
            };
            self.hsd.motion.env_node_put(base, j, blended, computed);
            computed
        };
        if crate::mutation::on("_HSD_mkEnvelopeModelNodeMtx") {
            m.m[0][3] += 1.0;
        }
        m
    }

    /// `SetupEnvelopeModelMtx`, or with the fighters' depth scale `z`,
    /// `ftPartsSetupEnvelopeMtx`, which takes a weight of 1 for whole (HAL's, 1 less
    /// `FLT_EPSILON`).
    #[doc(alias = "ftPartsSetupEnvelopeMtx")]
    #[doc(alias = "SetupEnvelopeModelMtx")]
    #[doc(alias = "HSD_Index2PosNrmMtx")]
    fn setup_envelope_mtx(
        &mut self,
        j: JObjId,
        p: PObjId,
        vmtx: &Mtx34,
        rendermode: u32,
        z: Option<&Mtx34>,
    ) {
        let whole = if z.is_some() { 1.0 } else { 1.0 - FLT_EPSILON };
        self.clear_mtx_mark(MTX_ENVELOPE);
        let (normal, proj) = self.setup_flags(j, rendermode);
        let jo_flags = self.game.objs.jobjs[j].flags;
        let lighting = jo_flags & jobj::LIGHTING != 0;
        let right = (jo_flags & jobj::SKELETON_ROOT == 0).then(|| self.envelope_model_node_mtx(j));
        let objs = &self.game.objs;
        let Binding::Envelopes(envs) = &objs.pobjs[p].u else {
            return;
        };
        let mut loads = [(0u32, Mtx34::default()); 10];
        let mut count = 0usize;
        let blend = self.blend;
        let motion = &mut self.hsd.motion;
        let mut jmtx_of = |ej: JObjId| -> Mtx34 {
            match blend {
                Some(b) if motion.joints => motion.joint(b, objs, ej),
                _ => objs.jobjs[ej].mtx,
            }
        };
        for (i, env) in envs.iter().take(10).enumerate() {
            let first = env.first().expect("an empty envelope");
            let m = if first.weight >= whole {
                let ej = first.jobj.expect("an envelope without its joint");
                match right {
                    Some(_) => {
                        jmtx_of(ej).concat(&objs.jobjs.envelopemtx(ej).unwrap_or(Mtx34::IDENTITY))
                    }
                    None => jmtx_of(ej),
                }
            } else {
                let mut acc = Mtx34::default();
                for e in env {
                    let ej = e.jobj.expect("an envelope without its joint");
                    let t =
                        jmtx_of(ej).concat(&objs.jobjs.envelopemtx(ej).unwrap_or(Mtx34::IDENTITY));
                    acc = t.scaled_add(&acc, e.weight);
                }
                acc
            };
            let m = match &right {
                Some(r) => m.concat(r),
                None => m,
            };
            loads[count] = (i as u32, vmtx.concat(&m));
            count += 1;
        }
        for &(i, tmp) in &loads[..count] {
            // `HSD_Index2PosNrmMtx`.
            let id = if crate::mutation::on("HSD_Index2PosNrmMtx") {
                (i + 1) % 10 * 3
            } else {
                i * 3
            };
            self.gx.load_pos_mtx_imm(&mtx(&tmp), id);
            if normal {
                let n = normal_mtx(&tmp, z);
                if lighting {
                    self.gx.load_nrm_mtx_imm(&mtx(&n), id);
                }
                if proj {
                    self.gx
                        .load_tex_mtx_imm(&n.m, tobj::index_to_texmtx(i), GX_MTX3X4);
                }
            }
        }
    }

    /// `setupArrayDesc`: the arrays of a vertex description, unless it was the last one set.
    #[doc(alias = "setupArrayDesc")]
    fn setup_array_desc(&mut self, verts: DataRef) -> bool {
        if self.hsd.prev_array == Some(verts) {
            return true;
        }
        let data = self.data;
        let Some(span) = self.hsd.vtx_descs.get_or_decode(data, verts) else {
            self.hsd.prev_array = None;
            self.gx.arrays_of = None;
            return false;
        };
        let mut archive_base = None;
        for &a in self.hsd.vtx_descs.slice(span) {
            if a.desc_type != GX_DIRECT {
                let base = match a.array_offset {
                    Some(off) => {
                        let ab = *archive_base.get_or_insert_with(|| {
                            self.hsd.archive_bases.addr(
                                self.space,
                                data,
                                DataRef {
                                    archive: verts.archive,
                                    offset: 0,
                                },
                            )
                        });
                        let Some(addr) = ab.checked_add(off) else {
                            self.hsd.prev_array = None;
                            self.gx.arrays_of = None;
                            return false;
                        };
                        addr
                    }
                    None => 0,
                };
                self.gx.set_array(a.attr, base, a.stride);
            }
        }
        self.gx.arrays_of = Some(verts);
        self.hsd.prev_array = Some(verts);
        true
    }

    /// `setupVtxDesc`.
    #[doc(alias = "setupVtxDesc")]
    fn setup_vtx_desc(&mut self, verts: DataRef) -> bool {
        if self.hsd.prev_vtxdesc == Some(verts) {
            return true;
        }
        let data = self.data;
        self.gx.clear_vtx_desc();
        let Some(span) = self.hsd.vtx_descs.get_or_decode(data, verts) else {
            self.hsd.prev_vtxdesc = None;
            return false;
        };
        for &a in self.hsd.vtx_descs.slice(span) {
            self.gx.set_vtx_desc(a.attr, a.desc_type);
            if !(GX_VA_PNMTXIDX..=GX_VA_TEX7MTXIDX).contains(&a.attr) {
                self.gx
                    .set_vtx_attr_fmt(GX_VTXFMT0, a.attr, a.comp_cnt, a.comp_type, a.frac);
            }
        }
        self.hsd.prev_vtxdesc = Some(verts);
        true
    }

    /// `HSD_ClearVtxDesc`.
    #[doc(alias = "HSD_ClearVtxDesc")]
    pub fn clear_vtx_desc(&mut self) {
        self.gx.clear_vtx_desc();
        if crate::mutation::on("HSD_ClearVtxDesc") {
            return;
        }
        self.hsd.prev_array = None;
        self.hsd.prev_vtxdesc = None;
    }

    /// A fighter's model's root joint drawing ([`Draw::FighterJoint`]): its position matrix
    /// in the view `vmtx` (the current camera's by default) as the fighters' joint class
    /// makes it, `ftParts_JObjMakePositionMtx`. A fighter drawn with a depth scale (Flat
    /// Zone's flat fighters) leaves the matrix that undoes the joint's own scale in view
    /// space, which the fighters' shapes then put before their normals' matrices
    /// (`ft_jobj_scale`); any other fighter clears it.
    #[doc(alias = "ftParts_JObjMakePositionMtx")]
    pub fn fighter_joint(&mut self, j: JObjId, vmtx: Option<&Mtx34>) {
        use gekko_fp as fp;
        let Some(f) = self.hsd.fighter() else {
            self.hsd
                .note_once("a fighter joint drawn by something not a fighter");
            return;
        };
        let vmtx = vmtx.map_or_else(|| self.hsd.view_mtx(), |m| self.hsd.unshaken(m));
        let vmtx = self.hsd.posed(vmtx);
        self.hsd.motion.joints = self.blend.is_some_and(|b| {
            self.hsd.motion.camera_blends
                && !self.hsd.motion.fighter_snapped
                && b.has_joint(self.objs(), j)
        });
        let pmtx = self.joint_position_mtx(j, &vmtx);
        self.hsd.motion.joints = false;
        if self.game.fighters[f.0].scale.z != 1.0 {
            let s = self.game.objs.jobjs[j].scale;
            let inv = |v: f32| crate::gx::mem(fp::fdivs(1.0, crate::gx::reg(v)));
            let unscale = Mtx34::scale(inv(s.x), inv(s.y), inv(s.z));
            let m = pmtx.concat(&unscale).concat(&pmtx.hsd_inverse());
            self.hsd.ft_jobj_scale = super::FtJObjScale {
                mtx: m,
                has_z_scale: true,
            };
        } else {
            self.hsd.ft_jobj_scale.has_z_scale = false;
        }
    }

    /// `HSD_JObjDispSub`'s `HSD_LObjSetupSpecularInit` for a specular joint
    /// ([`Draw::SpecularInit`]), with the joint's position matrix in the view `vmtx` (the
    /// current camera's by default).
    pub fn specular_init(&mut self, j: JObjId, vmtx: Option<&Mtx34>) {
        let vmtx = vmtx.map_or_else(|| self.hsd.view_mtx(), |m| self.hsd.unshaken(m));
        let vmtx = self.hsd.posed(vmtx);
        self.hsd.motion.joints = self.blend.is_some_and(|b| {
            self.hsd.motion.camera_blends
                && !self.hsd.motion.fighter_snapped
                && b.has_joint(self.objs(), j)
        });
        let pmtx = self.joint_position_mtx(j, &vmtx);
        self.hsd.motion.joints = false;
        let objs = &self.game.objs;
        self.hsd.lights.setup_specular_init(self.gx, objs, &pmtx);
    }

    /// Draws a run of [`Draw::Shape`]s of one joint and pass, `HSD_JObjDispSub` for the
    /// display objects the pass drew, each through `HSD_DObjDisp`.
    pub fn joint_shapes(&mut self, run: &[Draw]) {
        let Some(&Draw::Shape {
            jobj: j,
            trsp: _,
            rendermode,
            vmtx,
            ..
        }) = run.first()
        else {
            return;
        };
        // A view the pass named (inside an instance joint) was derived from the camera's.
        let named_unshaken = vmtx.map(|m| self.hsd.unshaken(&m));
        let default_vmtx = named_unshaken.unwrap_or_else(|| self.hsd.view_mtx());
        let Some(b) = self.blend else {
            self.hsd.motion.joints = false;
            let vmtx = self.hsd.posed(default_vmtx);
            let pmtx = self.joint_position_mtx(j, &vmtx);
            self.clear_mtx_mark(0);
            self.dispatch_dobj_run(j, run, &vmtx, &pmtx, rendermode);
            return;
        };

        let current_view = self.hsd.view_mtx();
        let current_b = self
            .hsd
            .motion
            .camera_b
            .map_or(Mtx34::IDENTITY, |c| c.view_mtx);
        let unshake = self.hsd.no_screen_shake;
        let camera_blends = self.hsd.motion.camera_blends;

        let joint_blends =
            camera_blends && !self.hsd.motion.fighter_snapped && b.has_joint(&self.game.objs, j);
        self.hsd.motion.joints = joint_blends;

        let shape_vmtx = |ctx: &mut Ctx<'_>, s: &Draw| -> Mtx34 {
            let &Draw::Shape {
                jobj, dobj, pobj, ..
            } = s
            else {
                return default_vmtx;
            };
            let key = (jobj, dobj, pobj);
            let occ = ctx.hsd.motion.next_shape(key);
            if camera_blends && b.has_shape(&ctx.game.objs, key, occ) {
                b.shape_view(
                    key,
                    occ,
                    named_unshaken,
                    &current_view,
                    &current_b,
                    ctx.hsd.motion.current_camera,
                    unshake,
                    Some(&ctx.hsd.pass_cameras),
                )
            } else {
                default_vmtx
            }
        };

        let mut seg_start = 0;
        let mut cur = shape_vmtx(self, &run[0]);
        while seg_start < run.len() {
            let mut seg_end = seg_start + 1;
            let mut next = None;
            while seg_end < run.len() {
                let v = shape_vmtx(self, &run[seg_end]);
                if v == cur {
                    seg_end += 1;
                } else {
                    next = Some(v);
                    break;
                }
            }
            let posed_vmtx = self.hsd.posed(cur);
            let pmtx = self.joint_position_mtx(j, &posed_vmtx);
            self.clear_mtx_mark(0);
            self.dispatch_dobj_run(j, &run[seg_start..seg_end], &posed_vmtx, &pmtx, rendermode);
            seg_start = seg_end;
            if let Some(v) = next {
                cur = v;
            }
        }
        self.hsd.motion.joints = false;
    }

    fn dispatch_dobj_run(
        &mut self,
        j: JObjId,
        run: &[Draw],
        vmtx: &Mtx34,
        pmtx: &Mtx34,
        rendermode: u32,
    ) {
        let mut i = 0;
        while i < run.len() {
            let Draw::Shape { dobj: d, .. } = run[i] else {
                unreachable!()
            };
            let end = run[i..]
                .iter()
                .position(|x| !matches!(x, Draw::Shape { dobj, .. } if *dobj == d))
                .map_or(run.len(), |n| i + n);
            self.dobj_disp(j, d, &run[i..end], vmtx, pmtx, rendermode);
            i = end;
        }
    }

    /// `HSD_DObjDisp` for the shapes the pass drew of a display object.
    fn dobj_disp(
        &mut self,
        j: JObjId,
        d: DObjId,
        shapes: &[Draw],
        vmtx: &Mtx34,
        pmtx: &Mtx34,
        rendermode: u32,
    ) {
        let m = self.objs().dobjs[d].mobj;
        if rendermode & RENDER_SHADOW == 0
            && let Some(m) = m
        {
            fill_material_chain(
                &mut self.hsd.tobj_chain,
                &self.game.objs,
                m,
                self.game.objs.mobjs[m].rendermode,
                &self.hsd.shadows,
                self.hsd.toon,
            );
            if self.hsd.lagless_fod {
                let mut kept = std::mem::take(&mut self.hsd.tobj_chain);
                kept.retain(|&t| {
                    !matches!(
                        self.game.objs.tobjs[t].imagedesc,
                        Some(ImageRef::Data(d)) if self.is_fod_reflection_image(d)
                    )
                });
                self.hsd.tobj_chain = kept;
            }
            match self.objs().mobjs[m].class {
                MObjClass::Fighter => self.fighter_mobj_setup(m),
                MObjClass::Ground => self.ground_mobj_setup(m),
                MObjClass::Item => self.item_mobj_setup(m),
                MObjClass::Hsd => self.mobj_setup(m, 0, None),
            }
        } else {
            self.hsd.tobj_chain.clear();
        }
        for s in shapes {
            if let Draw::Shape { pobj, .. } = s {
                self.pobj_disp(j, *pobj, vmtx, pmtx, rendermode);
            }
        }
        self.hsd.tobj_chain.clear();
    }

    /// The transparency passes a joint's flags give a pass, for checks.
    pub fn trsp_name(trsp: u32) -> &'static str {
        match trsp {
            TRSP_OPA => "opa",
            TRSP_TEXEDGE => "texedge",
            TRSP_XLU => "xlu",
            _ => "?",
        }
    }
}

/// Validates that a morph display-list primitive at the start of `slice` fits inside `slice` and
/// that every position/normal index it references is within `vertex_len`/`normal_len`, returning
/// the exact number of bytes consumed by the primitive (including its 3-byte header).
fn validate_morph_primitive(
    slice: &[u8],
    descs: &[(u32, u32, u32)],
    n: u16,
    vertex_len: usize,
    normal_len: usize,
) -> Option<usize> {
    let mut m = 3usize;
    for _ in 0..n {
        for &(attr, ty, comp) in descs {
            let b0 = *slice.get(m)?;
            m += 1;
            let mut idx = u16::from(b0);
            let wide = ty == GX_INDEX16;
            match attr {
                GX_VA_PNMTXIDX..=GX_VA_TEX7MTXIDX => {}
                GX_VA_POS => {
                    if wide {
                        idx = (idx << 8) | u16::from(*slice.get(m)?);
                        m += 1;
                    }
                    if usize::from(idx) >= vertex_len {
                        return None;
                    }
                }
                GX_VA_NRM => {
                    if wide {
                        idx = (idx << 8) | u16::from(*slice.get(m)?);
                        m += 1;
                    }
                    if usize::from(idx) >= normal_len {
                        return None;
                    }
                }
                GX_VA_NBT => {
                    if wide {
                        idx = (idx << 8) | u16::from(*slice.get(m)?);
                        m += 1;
                    }
                    let end = usize::from(idx).checked_mul(3)?.checked_add(3)?;
                    if end > normal_len {
                        return None;
                    }
                }
                GX_VA_TEX0..=GX_VA_TEX7 => {
                    if wide {
                        slice.get(m)?;
                        m += 1;
                    }
                }
                GX_VA_CLR0 | GX_VA_CLR1 => {
                    if wide {
                        slice.get(m)?;
                        m += 1;
                    } else if ty != GX_INDEX8 {
                        let extra = match comp {
                            GX_RGB565 | GX_RGBA4 => 1,
                            GX_RGB8 | GX_RGBA6 => 2,
                            GX_RGBA8 | GX_RGBX8 => 3,
                            _ => 0,
                        };
                        if m.checked_add(extra)? > slice.len() {
                            return None;
                        }
                        m += extra;
                    }
                }
                _ => {
                    if wide {
                        slice.get(m)?;
                        m += 1;
                    }
                }
            }
        }
    }
    Some(m)
}

#[cfg(test)]
mod morph_tests {
    use super::*;

    #[test]
    fn validate_morph_primitive_rejects_truncated_lists_and_oob_indices() {
        let descs = [(GX_VA_POS, GX_INDEX16, 0), (GX_VA_NRM, GX_INDEX8, 0)];
        // 2 vertices need 3 + 2*(2+1) = 9 bytes; a 7-byte slice must fail instead of reading past.
        let truncated = [0x90, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00];
        assert_eq!(validate_morph_primitive(&truncated, &descs, 2, 4, 4), None);

        // Position index 5 >= vertex_len 4 must fail.
        let oob_pos = [0x90, 0x00, 0x01, 0x00, 0x05, 0x00];
        assert_eq!(validate_morph_primitive(&oob_pos, &descs, 1, 4, 4), None);

        // Normal index 4 >= normal_len 4 must fail.
        let oob_nrm = [0x90, 0x00, 0x01, 0x00, 0x01, 0x04];
        assert_eq!(validate_morph_primitive(&oob_nrm, &descs, 1, 4, 4), None);

        // Valid primitive returns exact consumed byte count.
        let valid = [0x90, 0x00, 0x01, 0x00, 0x03, 0x02];
        assert_eq!(validate_morph_primitive(&valid, &descs, 1, 4, 4), Some(6));
    }
}
