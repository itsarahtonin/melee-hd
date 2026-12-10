//! The magnifier's bubbles: each player off screen is drawn into its bubble's texture with
//! an EFB copy (`lb_800122C8`, `HSD_ImageDescCopyFromEFB`). The first bubble copies into its
//! model's own image; the others into the copies' buffers (`Magnifier::image_descs`), which
//! only the presentation reads.

use gekko_fp as fp;
use melee_data::archive::DataRef;
use melee_sim::game::gr::{fountain_of_dreams, stage};
use melee_sim::game::state::UserData;
use melee_sim::game::structs::_GXColor;
use melee_sim::hsd::tobj::ImageRef;

use super::draw::{Ctx, Image};
use crate::gx::enums::*;
use crate::gx::{Color, mem, reg};
use crate::mem::Dynamic;

/// Pokémon Stadium's text camera render callback (`fn_801D2ED0`).
const STADIUM_TEXT_RENDER: u32 = 0x801D_2ED0;

/// `ifMagnify`'s address and its image descriptors' place in it (`image_descs`).
const MAGNIFY: u32 = 0x804A_1DE0;
const IMAGE_DESCS: u32 = 0x74;
const IMAGE_DESC_SIZE: u32 = 0x18;

/// Which of the stage's nine colors are a bubble's four corners, by the fighter's row (above
/// the camera limits, their top half, their bottom half, below) and column (left of them,
/// their left half, their right half, right), `ifMagnify_803F984C`.
const CORNERS: [[u8; 4]; 16] = [
    [0, 0, 0, 0],
    [0, 1, 0, 1],
    [1, 2, 1, 2],
    [2, 2, 2, 2],
    [0, 0, 3, 3],
    [0, 1, 3, 4],
    [1, 2, 4, 5],
    [2, 2, 5, 5],
    [3, 3, 6, 6],
    [3, 4, 6, 7],
    [4, 5, 7, 8],
    [5, 5, 8, 8],
    [6, 6, 6, 6],
    [6, 7, 6, 7],
    [7, 8, 7, 8],
    [8, 8, 8, 8],
];

impl Ctx<'_> {
    /// Player `slot`'s bubble's background, as `ifMagnify_802FBBDC` sets it: four of the
    /// stage's nine colors (`GroundParam::xB8` through `xD8`, a three by three grid around the
    /// camera limits), picked by which half of the limits the fighter's camera bone is in or
    /// which side it's past (`ifMagnify_GetCornerColors`), blended by how far into that half
    /// it is. The bone's place is the player's (`Player_80036978`).
    #[doc(alias = "Player_80036978")]
    pub fn magnifier_erase_color(&self, slot: u8) -> Option<Color> {
        let game = self.game;
        let param = game.gr.ground_param()?;
        let player = game.players.get(usize::from(slot))?;
        let fg = player.player_entity[usize::from(player.transformed[0])]?;
        let Some(UserData::Fighter(f)) = game.world.gobj(fg).user_data else {
            return None;
        };
        let mut pos = game.camera.subject(game.fighters[f.0].camera_box?).bone_pos;
        if crate::mutation::on("Player_80036978") {
            pos.x = -pos.x;
            pos.y = -pos.y;
        }
        let [l, r, t, b] = stage::cam_bounds_of(&game.stage_info);
        let (x, y) = (pos.x, pos.y);
        let (lr, tb) = (fp::fadds(reg(l), reg(r)), fp::fadds(reg(t), reg(b)));
        let x_mid = mem(fp::fmuls(0.5, lr));
        let y_mid = mem(fp::fmuls(0.5, tb));
        let x_blend = if x < l || x > r {
            0.0
        } else if x < x_mid {
            let d = fp::fdivs(fp::fsubs(reg(x), reg(l)), fp::fmsubs(0.5, lr, reg(l)));
            fp::fsubs(1.0, d)
        } else {
            let d = fp::fdivs(fp::fnmsubs(0.5, lr, reg(x)), fp::fnmsubs(0.5, lr, reg(r)));
            fp::fsubs(1.0, d)
        };
        let x_inv = fp::fsubs(1.0, x_blend);
        let y_blend = if y > t || y < b {
            0.0
        } else if y > y_mid {
            let d = fp::fdivs(fp::fsubs(reg(t), reg(y)), fp::fnmsubs(0.5, tb, reg(t)));
            fp::fsubs(1.0, d)
        } else {
            let d = fp::fdivs(fp::fmsubs(0.5, tb, reg(y)), fp::fmsubs(0.5, tb, reg(b)));
            fp::fsubs(1.0, d)
        };
        let y_inv = fp::fsubs(1.0, y_blend);

        let row = if y > t {
            0
        } else if y < b {
            3
        } else if y > y_mid {
            1
        } else {
            2
        };
        let col = if x < l {
            0
        } else if x > r {
            3
        } else if x < x_mid {
            1
        } else {
            2
        };
        let grid = [
            &param.bubble_color_0,
            &param.bubble_color_1,
            &param.bubble_color_2,
            &param.bubble_color_3,
            &param.bubble_color_4,
            &param.bubble_color_5,
            &param.bubble_color_6,
            &param.bubble_color_7,
            &param.bubble_color_8,
        ];
        let c = CORNERS[row * 4 + col].map(|k| grid[usize::from(k)]);

        // The original takes the blends back from their inverses before mixing.
        let y_blend = fp::fsubs(1.0, y_inv);
        let x_blend = fp::fsubs(1.0, x_inv);
        let mix0 = fp::fmuls(x_inv, y_blend);
        let mix1 = fp::fmuls(x_blend, y_blend);
        let mix2 = fp::fmuls(x_blend, y_inv);
        let mix3 = fp::fmuls(x_inv, y_inv);
        let blend = |ch: fn(&_GXColor) -> u8| {
            let v = |i: usize| f64::from(ch(c[i]));
            let s = fp::fmadds(v(0), mix1, fp::fmuls(v(1), mix0));
            let s = fp::fmadds(v(3), mix3, fp::fmadds(v(2), mix2, s));
            fp::fctiwz(s) as u8
        };
        Some(Color::new(
            blend(|c| c.r),
            blend(|c| c.g),
            blend(|c| c.b),
            blend(|c| c.a),
        ))
    }

    /// An image in the executable's data or statics: a magnifier bubble's copy, or an image
    /// the executable's data holds (Poké Floats' toon texture, `grPu_803E7620`).
    pub fn static_image(&mut self, at: u32) -> Option<Image> {
        use melee_sim::game::gm::results_fighters::ResultsFighters;
        if let Some(n) = ResultsFighters::image_at(at) {
            // Sampled: until a copy writes it, it shows what its block held.
            if self.space.seed_unknown(Dynamic::Results(n)) {
                self.hsd
                    .note_once("a results image showing bytes the heap's image doesn't know");
            }
            return self.results_image(n);
        }
        if let Some(i) = at.checked_sub(MAGNIFY + IMAGE_DESCS)
            && let i = i / IMAGE_DESC_SIZE
            && let Some(d) = self.game.magnify.image_descs.get(i as usize)
        {
            let size = crate::gx::get_tex_buffer_size(d.width, d.height, d.format as u32, 0, 0);
            return Some(Image {
                ptr: self.space.dynamic(Dynamic::Magnifier(i as u8 + 1), size),
                width: d.width,
                height: d.height,
                format: d.format as u32,
                mipmap: d.mipmap != 0,
                min_lod: d.minLOD,
                max_lod: d.maxLOD,
            });
        }
        self.executable_image(at)
    }

    /// An image descriptor (`HSD_ImageDesc`) in the executable's data, and its texels there,
    /// which the game never writes.
    fn executable_image(&mut self, at: u32) -> Option<Image> {
        let Some(d) = self.space.dol_bytes(at, 0x18) else {
            self.hsd.note(format!(
                "image descriptor {at:08X} outside the executable's data"
            ));
            return None;
        };
        let u32_at = |o: usize| u32::from_be_bytes(d[o..o + 4].try_into().unwrap());
        let u16_at = |o: usize| u16::from_be_bytes(d[o..o + 2].try_into().unwrap());
        Some(Image {
            ptr: u32_at(0) & 0x01FF_FFFF,
            width: u16_at(4),
            height: u16_at(6),
            format: u32_at(8),
            mipmap: u32_at(0xC) != 0,
            min_lod: f32::from_bits(u32_at(0x10)),
            max_lod: f32::from_bits(u32_at(0x14)),
        })
    }

    /// `lb_800122C8(idesc, 0, 0, true)` for player `i`'s bubble.
    pub fn magnifier_copy(&mut self, i: u8) {
        let Some(p) = self.game.magnify.player.get(usize::from(i)) else {
            return;
        };
        let img = match p.idesc.0 {
            Some(ImageRef::Data(d)) => {
                let data = self.data;
                super::read_image_desc(data, d).map(|desc| Image {
                    ptr: self.hsd.archive_bases.addr(self.space, data, desc.ptr),
                    width: desc.width,
                    height: desc.height,
                    format: desc.format,
                    mipmap: desc.mipmap,
                    min_lod: 0.0,
                    max_lod: 0.0,
                })
            }
            Some(ImageRef::Static(at)) => self.static_image(at),
            Some(
                ImageRef::Refract(_)
                | ImageRef::RefractFrame
                | ImageRef::Screen(_)
                | ImageRef::Shadow(_),
            )
            | None => None,
        };
        let Some(img) = img else {
            self.hsd.note_once("a magnifier bubble without an image");
            return;
        };
        self.copy_from_efb(&img, 0, 0, true);
    }

    /// Whether `d` is Fountain of Dreams' dynamic reflection image descriptor.
    pub fn is_fod_reflection_image(&self, d: DataRef) -> bool {
        self.game
            .gr
            .izumi_reflection()
            .is_some_and(|r| r.image == Some(d))
    }

    /// Fountain of Dreams' reflection image, when `d` is the stage archive's descriptor its
    /// water shows: the stage rewrites that descriptor for an 80x60 image the reflection
    /// camera's render is copied into (`grIzumi_801CCD98`), which the presentation keeps. When
    /// `fod_reflection_ratio` or `widescreen` is set, it enlarges and widens
    /// ([`Ctx::reflection_rect`]).
    pub fn reflection_image(&self, d: DataRef) -> Option<Image> {
        if self.hsd.lagless_fod {
            return None;
        }
        let r = self.game.gr.izumi_reflection()?;
        if r.image != Some(d) {
            return None;
        }
        let desc = &r.desc;
        let (width, height, _) = self
            .reflection_rect()
            .unwrap_or((desc.width, desc.height, 1.0));
        let format = desc.format as u32;
        let size = crate::gx::get_tex_buffer_size(width, height, format, 0, 0);
        Some(Image {
            ptr: self.space.dynamic(Dynamic::Reflection, size),
            width,
            height,
            format,
            mipmap: desc.mipmap != 0,
            min_lod: desc.minLOD,
            max_lod: desc.maxLOD,
        })
    }

    /// How Fountain of Dreams' reflection is drawn: its image's `(width, height)` in console
    /// EFB pixels and how many times as wide its camera sees (`k`, 1.0 at 73:60); None off the
    /// stage.
    ///
    /// With `fod_reflection_ratio: None` and 73:60 this is the stage's own
    /// `(desc.width, desc.height, 1.0)` so native frames stay bit-for-bit identical. With
    /// `Some(ratio)`, the corner enlarges inside the 640 by 480 EFB targeting `ratio` of full
    /// EFB width, snapped to the nearest aspect-preserving even step.
    ///
    /// In widescreen, the water shows the reflection through a texture matrix the stage makes
    /// from the reflection camera's projection (`grIzumi_801CCEA0`), which takes the game
    /// camera's aspect, so an unwidened image covers only the game's 73:60 view and streaks
    /// clamped edge texels across the added sides. Widening both the reflection camera and the
    /// water's projective texture matrix ([`widen_projection`]) by `k` keeps the reflection
    /// aligned across the widened water.
    pub fn reflection_rect(&self) -> Option<(u16, u16, f32)> {
        let r = self.game.gr.izumi_reflection()?;
        Some(enlarged_reflection(
            r.desc.width,
            r.desc.height,
            self.hsd.fod_reflection_ratio,
            self.hsd.widescreen,
        ))
    }

    /// Whether camera `c` is Fountain of Dreams' reflection camera (its GObj's render
    /// callback is `grIzumi_801CCEA0`).
    pub fn is_reflection_camera(&self, c: melee_sim::hsd::cobj::CObjId) -> bool {
        use melee_sim::game::handles::CodeRef;
        use melee_sim::game::state::Obj;
        let world = &self.game.world;
        let mut g = world.first_in(0x12);
        while let Some(id) = g {
            let o = world.gobj(id);
            if o.obj == Some(Obj::CObj(c)) {
                return o.render == Some(CodeRef(fountain_of_dreams::RENDER_REFLECTION));
            }
            g = o.next;
        }
        false
    }

    /// Whether camera `c` is Pokémon Stadium's text screen camera (its GObj's render
    /// callback is `fn_801D2ED0`).
    pub fn is_stadium_text_camera(&self, c: melee_sim::hsd::cobj::CObjId) -> bool {
        use melee_sim::game::handles::CodeRef;
        use melee_sim::game::state::Obj;
        let world = &self.game.world;
        let mut g = world.first_in(0x13);
        while let Some(id) = g {
            let o = world.gobj(id);
            if o.obj == Some(Obj::CObj(c)) {
                return o.render == Some(CodeRef(STADIUM_TEXT_RENDER));
            }
            g = o.next;
        }
        false
    }

    /// Enlarged `(width, height)` in console EFB pixels for Pokémon Stadium's text screen
    /// (`SCREEN_TEXT`, natively 250 by 160), or None when inactive. With `stadium_screen_ratio:
    /// None` returns the game's own size unchanged.
    pub fn stadium_text_size(&self) -> Option<(u16, u16)> {
        use melee_sim::game::gr::pokemon_stadium;
        let s = self
            .game
            .gr
            .stadium_screen(usize::from(pokemon_stadium::SCREEN_TEXT))?;
        Some(enlarged_corner(
            s.desc.width,
            s.desc.height,
            self.hsd.stadium_screen_ratio,
        ))
    }

    /// `grIzumi_801CCEA0`'s `lb_800122C8(refl->image, 0, 0, true)`: the reflection camera's
    /// render, in the EFB's top left corner, copied into the reflection image, and that corner
    /// cleared for the screen's pass.
    pub fn reflection_copy(&mut self) {
        let image = self.game.gr.izumi_reflection().and_then(|r| r.image);
        let Some(img) = image.and_then(|d| self.reflection_image(d)) else {
            self.hsd.note_once("a reflection copy without an image");
            return;
        };
        self.copy_from_efb(&img, 0, 0, true);
    }

    /// Pokémon Stadium's screen `n`'s image (`lb_800121FC`'s descriptor in the screen's user
    /// data), which the presentation keeps; in widescreen, a screen copied from the frame is
    /// narrower ([`Ctx::screen_widening`]), and with `stadium_screen_ratio` set the text screen
    /// enlarges inside the EFB ([`Ctx::stadium_text_size`]).
    pub fn screen_image(&self, n: u8) -> Option<Image> {
        self.screen_image_for(n, false)
    }

    fn screen_image_for(&self, n: u8, for_copy: bool) -> Option<Image> {
        use melee_sim::game::gr::pokemon_stadium;
        let s = self.game.gr.stadium_screen(usize::from(n))?;
        let desc = &s.desc;
        let format = desc.format as u32;
        let (target_w, target_h) = if n == pokemon_stadium::SCREEN_TEXT {
            enlarged_corner(desc.width, desc.height, self.hsd.stadium_screen_ratio)
        } else {
            let w = match self.screen_widening(n) {
                Some(k) => narrowed(desc.width, k),
                None => desc.width,
            };
            (w, desc.height)
        };
        let target_size = crate::gx::get_tex_buffer_size(target_w, target_h, format, 0, 0);
        // Reserve at least the native feed size for aspect-narrowed screens so switching from
        // widescreen back to native 4:3 never evicts the dynamic allocation to zeroed memory
        // before the next feed copy arrives.
        let alloc_size = if n == pokemon_stadium::SCREEN_TEXT {
            target_size
        } else {
            target_size.max(crate::gx::get_tex_buffer_size(
                desc.width,
                desc.height,
                format,
                0,
                0,
            ))
        };
        let (ptr, copied_dims) = self.space.dynamic_with_dims(Dynamic::Screen(n), alloc_size);
        let (width, height) = if !for_copy
            && n != pokemon_stadium::SCREEN_TEXT
            && let Some((cw, ch, cf)) = copied_dims
            && cf == format
        {
            (cw, ch)
        } else {
            (target_w, target_h)
        };
        Some(Image {
            ptr,
            width,
            height,
            format,
            mipmap: desc.mipmap != 0,
            min_lod: desc.minLOD,
            max_lod: desc.maxLOD,
        })
    }

    /// `lb_800122C8(desc, x, y, clear)` for Pokémon Stadium's screen `n`: the text camera's
    /// render (from the top left corner, which it clears for the screen's pass) or the screen's
    /// own frame, for the big screen's feeds.
    pub fn screen_copy(&mut self, n: u8, x: u16, y: u16, clear: bool) {
        let Some(img) = self.screen_image_for(n, true) else {
            self.hsd.note_once("a screen copy without an image");
            return;
        };
        self.space
            .set_dynamic_dims(Dynamic::Screen(n), img.width, img.height, img.format);
        let x = match self.screen_widening(n) {
            Some(k) => widened_x(x, k),
            None => x,
        };
        self.copy_from_efb(&img, x, y, clear);
    }

    /// One of the results screen's images, once its descriptor is made.
    pub fn results_image(&self, n: u8) -> Option<Image> {
        let d = self.game.results.fighters.image(n);
        if d.width == 0 {
            return None;
        }
        let format = d.format as u32;
        let size = crate::gx::get_tex_buffer_size(d.width, d.height, format, 0, 0);
        let ptr = self.space.dynamic(Dynamic::Results(n), size);
        if let Some(seed) = &self.game.results.fighters.leftovers[usize::from(n)] {
            self.space.seed(Dynamic::Results(n), ptr, seed);
        }
        Some(Image {
            ptr,
            width: d.width,
            height: d.height,
            format,
            mipmap: d.mipmap != 0,
            min_lod: d.minLOD,
            max_lod: d.maxLOD,
        })
    }

    /// `HSD_ImageDescCopyFromEFB(desc, x, y, clear, false)` for one of the results screen's
    /// images (`fn_80179990`).
    pub fn results_copy(&mut self, n: u8, x: u16, y: u16, clear: bool) {
        let Some(img) = self.results_image(n) else {
            self.hsd.note_once("a results copy without an image");
            return;
        };
        self.copy_from_efb(&img, x, y, clear);
        self.space.seed_copied(Dynamic::Results(n));
    }

    /// `lb_800122C8(&cmsnap_data.image, 0, 0, false)` (`cmSnap_80031640`): the whole frame
    /// copied into Camera Mode's snapshot's image, 640 by 480 RGB565, the frame kept.
    pub fn snap_copy(&mut self) {
        use melee_sim::lb::snap_write::{HEIGHT, IMAGE_SIZE, WIDTH};
        let img = Image {
            ptr: self.space.dynamic(Dynamic::Snapshot, IMAGE_SIZE),
            width: WIDTH,
            height: HEIGHT,
            format: 4,
            mipmap: false,
            min_lod: 0.0,
            max_lod: 0.0,
        };
        self.copy_from_efb(&img, 0, 0, false);
    }

    /// In widescreen, how many times as wide the game camera sees, for Pokémon Stadium's
    /// screens copied from the frame (the stage feed and the zoomed view; not the text
    /// screen, which its own camera renders into the EFB's corner); None otherwise.
    ///
    /// The feed copies 640 by 406 of the frame and the zoomed view 124 by 80 around the
    /// player as the game camera places them, in the game's 73:60 frame. Widescreen's frame
    /// holds the widened view in the same 640 columns, the 73:60 view squeezed into its
    /// middle, so a copy of the same columns showed the wider view squeezed onto the screen,
    /// and the zoomed view a place beside the player. In widescreen they copy the columns the
    /// 73:60 picture takes in the widened frame ([`widened_x`]), into an image as much
    /// narrower ([`narrowed`]), which the screen's texture stretches back over its quad.
    pub fn screen_widening(&self, n: u8) -> Option<f32> {
        use melee_sim::game::gr::pokemon_stadium;
        let aspect = self.hsd.widescreen?;
        (n != pokemon_stadium::SCREEN_TEXT).then_some(aspect / crate::frame::GAME_ASPECT)
    }

    /// `HSD_ImageDescCopyFromEFB(idesc, x, y, clear, true)`: the EFB from (`x`, `y`) copied
    /// into `img`, cleared after it when `clear`.
    pub(crate) fn copy_from_efb(&mut self, img: &Image, x: u16, y: u16, clear: bool) {
        self.gx.set_tex_copy_src(x, y, img.width, img.height);
        self.gx
            .set_tex_copy_dst(img.width, img.height, img.format, u8::from(img.mipmap));
        if clear {
            self.hsd.state.set_z_mode(self.gx, true, GX_LEQUAL, true);
        }
        self.gx.copy_tex(img.ptr, u8::from(clear));
        self.gx.pix_mode_sync();
        self.gx.invalidate_tex_all();
    }
}

fn gcd(mut a: u16, mut b: u16) -> u16 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// Aspect-preserving even step `(sw, sh)` for enlarging a `w` by `h` corner rectangle.
fn corner_step(w: u16, h: u16) -> (u16, u16) {
    let g = gcd(w, h).max(1);
    let (mut sw, mut sh) = (w / g, h / g);
    if !sw.is_multiple_of(2) || !sh.is_multiple_of(2) {
        sw = sw.saturating_mul(2);
        sh = sh.saturating_mul(2);
    }
    (sw, sh)
}

/// `(width, height)` inside the 640 by 480 EFB targeting `ratio` of full EFB width (`640 * ratio`),
/// snapped to the nearest aspect-preserving even step ([`corner_step`]) and clamped to
/// `[native, max_fitting_in_640x480]`. Returns `(w, h)` unchanged when `ratio` is `None`.
pub fn enlarged_corner(w: u16, h: u16, ratio: Option<f32>) -> (u16, u16) {
    let Some(ratio) = ratio else {
        return (w, h);
    };
    if !ratio.is_finite() || w == 0 || h == 0 {
        return (w, h);
    }
    let (sw, sh) = corner_step(w, h);
    let n_max = (640 / sw).min(480 / sh);
    if sw.saturating_mul(n_max) <= w || sh.saturating_mul(n_max) <= h {
        return (w, h);
    }
    let target_w = 640.0 * ratio.clamp(0.0, 1.0);
    let n = ((target_w / f32::from(sw)).round() as u16).min(n_max);
    let (ew, eh) = (sw.saturating_mul(n), sh.saturating_mul(n));
    if ew > w && eh > h { (ew, eh) } else { (w, h) }
}

/// Enlarged `(width, height, k)` for Fountain of Dreams' reflection copy and camera.
///
/// With `ratio: None`, keeps the game's height `h` and widens `w` with [`widened_copy`] when
/// `widescreen` is set (bit-identical to native). With `Some(ratio)`, enlarges inside the 640 by
/// 480 EFB targeting `ratio` of full EFB width, and in widescreen widens the copy via
/// [`widened_copy`] (or fills all 640 columns at height `eh` when widening would exceed 640).
pub fn enlarged_reflection(
    w: u16,
    h: u16,
    ratio: Option<f32>,
    widescreen: Option<f32>,
) -> (u16, u16, f32) {
    let Some(aspect) = widescreen else {
        let (ew, eh) = enlarged_corner(w, h, ratio);
        return (ew, eh, 1.0);
    };
    let k_want = (aspect / crate::frame::GAME_ASPECT).max(1.0);
    let (base_w, base_k) = widened_copy(w, k_want);
    let (ew, eh) = enlarged_corner(w, h, ratio);
    if ew <= w && eh <= h {
        return (base_w, h, base_k);
    }
    let side = (f32::from(ew) * (k_want - 1.0) / 2.0).ceil().max(0.0) as u32;
    let wide = u32::from(ew).saturating_add(side.saturating_mul(2));
    if wide <= 640 {
        let wide = wide as u16;
        (wide, eh, f32::from(wide) / f32::from(ew))
    } else {
        (640, eh, k_want)
    }
}

/// A copy `w` console pixels wide of a camera's render, for that camera seeing `k` times as
/// wide: its width, with the same whole number of texels added each side (so the middle `w`
/// are the unwidened copy's), and how many times as wide the camera sees for it, at least `k`.
/// A copy that would outgrow the 640 columns keeps its width, its camera widened by `k`.
pub fn widened_copy(w: u16, k: f32) -> (u16, f32) {
    let side = (f32::from(w) * (k - 1.0) / 2.0).ceil().max(0.0) as u32;
    let wide = u32::from(w).saturating_add(side.saturating_mul(2));
    if wide <= 640 {
        let wide = wide as u16;
        (wide, f32::from(wide) / f32::from(w))
    } else {
        (w, k)
    }
}

/// A projective texture matrix made with `Mtx34::light_perspective` (`trans_s` 0.5, as
/// `grIzumi_801CCEA0` makes the reflection's), then a view, for its camera seeing `k` times as
/// wide: its s row scaled about the middle, as a perspective camera's aspect times `k` scales
/// its x (`s/q = scale_s·cot/aspect·x/q + trans_s`).
pub fn widen_projection(m: &melee_sim::mtx::Mtx34, k: f32) -> melee_sim::mtx::Mtx34 {
    const TRANS_S: f32 = 0.5;
    let mut out = *m;
    for i in 0..4 {
        let q = m.m[2][i];
        out.m[0][i] = (m.m[0][i] - TRANS_S * q) / k + TRANS_S * q;
    }
    out
}

/// A copy `w` console pixels wide of the 73:60 frame, taken from a frame `k` times as wide.
pub fn narrowed(w: u16, k: f32) -> u16 {
    ((f32::from(w) / k).round() as u16).max(1)
}

/// Where column `x` of the 73:60 frame is in a frame `k` times as wide (widened about its
/// middle).
pub fn widened_x(x: u16, k: f32) -> u16 {
    (320.0 + (f32::from(x) - 320.0) / k).round() as u16
}

#[cfg(test)]
mod tests {
    use super::*;
    use melee_sim::mtx::Mtx34;
    use melee_sim::vec::Vec3;

    /// Widening the reflection's texture matrix is the matrix its camera's wider aspect makes:
    /// `light_perspective` at the aspect times `k`, then the view.
    #[test]
    fn widened_projection_is_the_wider_cameras() {
        let view = Mtx34::look_at(
            Vec3::new(10.0, -40.0, 120.0),
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(-5.0, 3.0, 0.0),
        );
        let (fov, aspect) = (30.0, 1.217_333_3);
        for k in [1.0, 1.35, 1.475, 1.95] {
            let narrow = Mtx34::light_perspective(fov, aspect, 0.49, -0.49, 0.5, 0.5);
            let wide = Mtx34::light_perspective(fov, aspect * k, 0.49, -0.49, 0.5, 0.5);
            let ours = widen_projection(&narrow.concat(&view), k);
            let want = wide.concat(&view);
            for (a, b) in ours.m.iter().flatten().zip(want.m.iter().flatten()) {
                assert!(
                    (a - b).abs() <= 1e-5 * b.abs().max(1.0),
                    "k {k}: {ours:?} != {want:?}"
                );
            }
        }
    }

    /// The reflection's 80 columns grow by whole texels each side, at least as much as the
    /// view; the size code's 640 by 480 can't grow, and keeps the view's widening.
    #[test]
    fn widened_copies() {
        let k = (16.0 / 9.0) / crate::frame::GAME_ASPECT;
        assert_eq!(widened_copy(80, k), (118, 1.475));
        assert_eq!(widened_copy(80, 1.0), (80, 1.0));
        let (w, wide) = widened_copy(80, (21.0 / 9.0) / crate::frame::GAME_ASPECT);
        assert!(w == 154 && wide >= (21.0 / 9.0) / crate::frame::GAME_ASPECT);
        assert_eq!(widened_copy(640, k), (640, k));
    }

    /// At 16:9 the 73:60 picture is the widened frame's columns 101 to 539 (73/60 × 320/219 is
    /// 16/9), so the feed's 640 columns from 0 are 438 from 101.
    #[test]
    fn copies_of_the_frame() {
        let k = (16.0 / 9.0) / crate::frame::GAME_ASPECT;
        assert_eq!((widened_x(0, k), narrowed(640, k)), (101, 438));
        assert_eq!(widened_x(640, k), 539);
        assert_eq!(widened_x(320, k), 320);
        assert_eq!(narrowed(124, k), 85);
    }

    /// Corner-copy enlargement leaves `None` untouched, preserves exact aspect ratio, snaps to
    /// even steps inside the 640 by 480 EFB, and never shrinks below native.
    #[test]
    fn enlarged_corner_follows_ratio_and_clamps() {
        // None and non-finite/low ratios stay exact native.
        assert_eq!(enlarged_corner(80, 60, None), (80, 60));
        assert_eq!(enlarged_corner(80, 60, Some(f32::NAN)), (80, 60));
        assert_eq!(enlarged_corner(80, 60, Some(0.0)), (80, 60));
        assert_eq!(enlarged_corner(80, 60, Some(0.125)), (80, 60));
        assert_eq!(enlarged_corner(250, 160, None), (250, 160));
        assert_eq!(enlarged_corner(250, 160, Some(0.39)), (250, 160));

        // Fountain of Dreams (80x60): exact milestones and every 2.5% step from 12.5% to 100%.
        assert_eq!(enlarged_corner(80, 60, Some(0.25)), (160, 120));
        assert_eq!(enlarged_corner(80, 60, Some(0.50)), (320, 240));
        assert_eq!(enlarged_corner(80, 60, Some(0.75)), (480, 360));
        assert_eq!(enlarged_corner(80, 60, Some(1.0)), (640, 480));
        assert_eq!(enlarged_corner(80, 60, Some(1.5)), (640, 480));
        for step in 5..=40 {
            let pct = step as f32 * 2.5;
            let (w, h) = enlarged_corner(80, 60, Some(pct / 100.0));
            assert!(
                w >= 80 && h >= 60 && w <= 640 && h <= 480,
                "pct {pct}: ({w}, {h})"
            );
            assert!(
                w.is_multiple_of(2) && h.is_multiple_of(2),
                "pct {pct}: odd ({w}, {h})"
            );
            assert_eq!(u32::from(w) * 60, u32::from(h) * 80, "pct {pct}: aspect");
        }

        // Pokémon Stadium text screen (250x160): exact 25:16 even steps from 39% to 94%.
        assert_eq!(enlarged_corner(250, 160, Some(0.60)), (400, 256));
        assert_eq!(enlarged_corner(250, 160, Some(0.94)), (600, 384));
        assert_eq!(enlarged_corner(250, 160, Some(1.0)), (600, 384));
        for pct in 39..=94 {
            let (w, h) = enlarged_corner(250, 160, Some(pct as f32 / 100.0));
            assert!(
                w >= 250 && h >= 160 && w <= 600 && h <= 384,
                "pct {pct}: ({w}, {h})"
            );
            assert!(
                w.is_multiple_of(2) && h.is_multiple_of(2),
                "pct {pct}: odd ({w}, {h})"
            );
            assert_eq!(u32::from(w) * 160, u32::from(h) * 250, "pct {pct}: aspect");
        }

        // Reflection size code (640x480) stays 640x480 at every ratio.
        for ratio in [None, Some(0.125), Some(0.50), Some(1.0)] {
            assert_eq!(enlarged_corner(640, 480, ratio), (640, 480));
        }
    }

    /// Fountain of Dreams' reflection in widescreen: `None` and native 12.5% match `widened_copy`
    /// exactly, while larger ratios enlarge in both axes within the 640 by 480 EFB and widen at
    /// least `k`.
    #[test]
    fn enlarged_reflection_widescreen() {
        let a16 = 16.0 / 9.0;
        let a21 = 21.0 / 9.0;
        assert_eq!(
            enlarged_reflection(80, 60, None, Some(a16)),
            (118, 60, 1.475)
        );
        assert_eq!(
            enlarged_reflection(80, 60, Some(0.125), Some(a16)),
            (118, 60, 1.475)
        );
        assert_eq!(
            enlarged_reflection(80, 60, None, Some(a21)),
            (154, 60, 154.0 / 80.0)
        );
        for aspect in [a16, a21] {
            let k_want = aspect / crate::frame::GAME_ASPECT;
            let (w1, h1, _) = enlarged_reflection(80, 60, None, Some(aspect));
            for ratio in [0.25, 0.50, 0.75, 1.0] {
                let (w, h, k) = enlarged_reflection(80, 60, Some(ratio), Some(aspect));
                assert!(
                    w > w1 && h > h1,
                    "aspect {aspect:.2} ratio {ratio}: ({w}, {h}) <= ({w1}, {h1})"
                );
                assert!(w <= 640 && h <= 480, "exceeds EFB: ({w}, {h})");
                assert!(w.is_multiple_of(2) && h.is_multiple_of(2), "odd ({w}, {h})");
                assert!(
                    k >= k_want - 1e-4,
                    "aspect {aspect:.2} ratio {ratio}: k {k} < {k_want}"
                );
            }
            // 50% in 16:9: 320x240 widened to 468x240.
            let (w50, h50, _) = enlarged_reflection(80, 60, Some(0.50), Some(a16));
            assert_eq!((w50, h50), (468, 240));
            // 100% fills all 640x480 with k_want.
            let (w100, h100, k100) = enlarged_reflection(80, 60, Some(1.0), Some(aspect));
            assert_eq!((w100, h100), (640, 480));
            assert!((k100 - k_want).abs() < 1e-5);
            // Reflection size code (640x480) keeps 640x480 and k_want at every ratio.
            for ratio in [None, Some(0.50), Some(1.0)] {
                let (w, h, k) = enlarged_reflection(640, 480, ratio, Some(aspect));
                assert_eq!((w, h), (640, 480));
                assert!((k - k_want).abs() < 1e-5);
            }
        }
        // Extreme custom aspect ratios must not overflow u16 width arithmetic.
        let extreme = 998.0f32;
        let k_ext = extreme / crate::frame::GAME_ASPECT;
        assert_eq!(widened_copy(80, k_ext), (80, k_ext));
        assert_eq!(
            enlarged_reflection(80, 60, None, Some(extreme)),
            (80, 60, k_ext)
        );
        assert_eq!(
            enlarged_reflection(80, 60, Some(0.5), Some(extreme)),
            (640, 240, k_ext)
        );
    }
}
