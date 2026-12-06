//! The trophy fall's copies of the frame (`gmregtyfall.c`): its fighter's camera copies the
//! fighter (color and depth, 490 by 480 from x 60) each frame into one of two pairs of images
//! and clears, its frame's sprite camera copies the whole frame into one of two more, and the
//! scene's sprites draw the last copies back (`HSD_SObjLib_803A477C` with an `HSD_ImageDesc`
//! naming the image's block).

use super::draw::{Ctx, Image};
use crate::mem::Dynamic;

impl Ctx<'_> {
    /// In widescreen, how many times as wide the screen is, for the trophy fall's copies of the
    /// widened frame (`images[4..6]`, `fn_801A6A48`), not its fighter's own offscreen copies
    /// (`images[0..4]`, whose camera isn't widened); None otherwise.
    ///
    /// As with Pokémon Stadium's feeds (`Ctx::screen_widening`), the frame copy takes a 490 by
    /// 480 rectangle from the widened frame and draws it back through a widened sprite camera;
    /// copying the narrowed columns that hold the 73:60 slice keeps it aligned with the 3D
    /// trophy and prevents recursive squashing across feedback frames.
    pub fn toy_fall_frame_widening(&self, n: u8) -> Option<f32> {
        let aspect = self.hsd.widescreen?;
        matches!(n, 4 | 5).then_some(aspect / crate::frame::GAME_ASPECT)
    }

    /// Image `n` of the trophy fall (`toy_fall::IMAGES`' index), in the images' space, once
    /// the scene has made it. Always reserves at least the native-width buffer so toggling
    /// between 73:60 and widescreen mid-sequence never reallocates the slot or drops its
    /// retained feedback copy.
    fn toy_fall_image(&mut self, n: u8) -> Option<Image> {
        let f = *self.game.endings.toy_fall.images.get(usize::from(n))?;
        if f.width == 0 {
            return None;
        }
        let width = match self.toy_fall_frame_widening(n) {
            Some(k) => super::magnify::narrowed(f.width, k),
            None => f.width,
        };
        let native_size = crate::gx::get_tex_buffer_size(f.width, f.height, f.format, 0, 0);
        let size = crate::gx::get_tex_buffer_size(width, f.height, f.format, 0, 0).max(native_size);
        Some(Image {
            ptr: self.space.dynamic(Dynamic::ToyFall(n), size),
            width,
            height: f.height,
            format: f.format,
            mipmap: false,
            min_lod: 0.0,
            max_lod: 0.0,
        })
    }

    /// `HSD_ImageDescCopyFromEFB(image n, x, y, clear, …)` (`fn_801A6ACC`, `fn_801A6A48`).
    pub fn toy_fall_copy(&mut self, n: u8, x: u16, y: u16, clear: bool) {
        let Some(img) = self.toy_fall_image(n) else {
            self.hsd.note_once("a trophy fall copy without an image");
            return;
        };
        let x = match self.toy_fall_frame_widening(n) {
            Some(k) => super::magnify::widened_x(x, k),
            None => x,
        };
        self.space
            .set_dynamic_dims(Dynamic::ToyFall(n), img.width, img.height, img.format);
        self.copy_from_efb(&img, x, y, clear);
    }

    /// Where a sprite of the trophy fall's image `n` finds its pixels and its texture's width
    /// (the width last copied into that slot so live aspect-ratio switches keep sampling the
    /// retained feedback copy cleanly).
    pub fn toy_fall_sprite_image(&mut self, n: u8) -> Option<(u32, u16)> {
        let f = *self.game.endings.toy_fall.images.get(usize::from(n))?;
        if f.width == 0 {
            return None;
        }
        let current_width = match self.toy_fall_frame_widening(n) {
            Some(k) => super::magnify::narrowed(f.width, k),
            None => f.width,
        };
        let native_size = crate::gx::get_tex_buffer_size(f.width, f.height, f.format, 0, 0);
        let size = crate::gx::get_tex_buffer_size(current_width, f.height, f.format, 0, 0)
            .max(native_size);
        let (ptr, copied) = self.space.dynamic_with_dims(Dynamic::ToyFall(n), size);
        let width = copied.map_or(current_width, |(w, _, _)| w);
        Some((ptr, width))
    }

    /// Image `n` of Classic's horde intro (`intro_horde`'s index: color 0 to 2, depth 3 to
    /// 5), in the images' space, once the intro has made it.
    fn intro_horde_image(&mut self, n: u8) -> Option<Image> {
        let f = *self.game.intros.horde.images.get(usize::from(n))?;
        if f.width == 0 {
            return None;
        }
        let size = crate::gx::get_tex_buffer_size(f.width, f.height, f.format, 0, 0);
        Some(Image {
            ptr: self.space.dynamic(Dynamic::IntroHorde(n), size),
            width: f.width,
            height: f.height,
            format: f.format,
            mipmap: false,
            min_lod: 0.0,
            max_lod: 0.0,
        })
    }

    /// `HSD_ImageDescCopyFromEFB(image n, x, y, clear, …)` (`fn_801852FC`).
    pub fn intro_horde_copy(&mut self, n: u8, x: u16, y: u16, clear: bool) {
        let Some(img) = self.intro_horde_image(n) else {
            self.hsd.note_once("a horde intro copy without an image");
            return;
        };
        self.copy_from_efb(&img, x, y, clear);
    }

    /// Where a sprite of the horde intro's image `n` finds its pixels.
    pub fn intro_horde_buffer(&mut self, n: u8) -> Option<u32> {
        self.intro_horde_image(n).map(|i| i.ptr)
    }

    /// `fn_80185408`: a quad from (`left`, `top`) to (`right`, `bottom`) of the 640 by 480
    /// screen at depth -4932 writing depth alone (color updates off, the depth test
    /// less-or-equal and written), its color the register's.
    #[doc(alias = "fn_80185408")]
    pub fn depth_quad(&mut self, top: f32, bottom: f32, left: f32, right: f32) {
        use crate::gx::enums::*;
        let gx = &mut *self.gx;
        gx.set_num_chans(1);
        gx.set_chan_ctrl(
            GX_COLOR0A0,
            GX_DISABLE,
            GX_SRC_REG,
            GX_SRC_VTX,
            GX_LIGHT_NULL,
            GX_DF_NONE,
            GX_AF_NONE,
        );
        gx.set_num_tex_gens(0);
        gx.set_z_mode(GX_ENABLE, GX_LEQUAL, GX_ENABLE);
        gx.set_num_tev_stages(1);
        gx.set_tev_order(
            GX_TEVSTAGE0,
            GX_TEXCOORD_NULL,
            GX_TEXMAP_NULL,
            GX_COLOR_NULL,
        );
        gx.set_tev_op(GX_TEVSTAGE0, GX_PASSCLR);
        gx.set_cull_mode(GX_CULL_NONE);
        gx.set_alpha_compare(GX_ALWAYS, 0, GX_AOP_OR, GX_ALWAYS, 0);
        gx.set_blend_mode(GX_BM_NONE, GX_BL_SRCALPHA, GX_BL_INVSRCALPHA, GX_LO_CLEAR);
        gx.set_color_update(GX_DISABLE);
        gx.clear_vtx_desc();
        // `GX_TEX_ST` and `GX_RGBA6` as the position's count and type: `GX_POS_XYZ`, `GX_F32`.
        gx.set_vtx_attr_fmt(GX_VTXFMT0, GX_VA_POS, GX_POS_XYZ, GX_F32, 0);
        gx.set_vtx_desc(GX_VA_POS, GX_DIRECT);
        gx.load_pos_mtx_imm(&melee_sim::mtx::Mtx34::IDENTITY.m, GX_PNMTX0);
        gx.set_current_mtx(GX_PNMTX0);
        let p = melee_sim::mtx::Mtx44::ortho(0.0, 480.0, 0.0, 640.0, 0.0, 5000.0);
        gx.set_projection(&p.m, GX_ORTHOGRAPHIC);
        gx.begin(GX_QUADS, GX_VTXFMT0, 4);
        for (x, y) in [(left, top), (right, top), (right, bottom), (left, bottom)] {
            gx.position3f32(x, y, -4932.0);
        }
        gx.end();
        gx.set_color_update(GX_ENABLE);
        self.invalidate(super::state::STATE_ALL);
    }
}

#[cfg(test)]
mod tests {
    use super::super::magnify::{narrowed, widened_x};
    use crate::frame::GAME_ASPECT;

    /// The trophy fall's frame copy (490 columns from x 60, `images[4..6]`) copies the 73:60
    /// columns from the widened frame, while its fighter's own offscreen copies (`images[0..4]`)
    /// stay 490 wide.
    #[test]
    fn toy_fall_frame_copy_columns_in_widescreen() {
        for (aspect, want_x, want_w) in [(16.0 / 9.0, 142, 335), (21.0 / 9.0, 184, 256)] {
            let k = aspect / GAME_ASPECT;
            assert_eq!(widened_x(60, k), want_x);
            assert_eq!(narrowed(490, k), want_w);
            assert_eq!(widened_x(60, k) + narrowed(490, k), widened_x(550, k));
        }
    }

    #[test]
    fn toy_fall_dynamic_slot_retains_address_and_dims_across_aspect_switches() {
        let space = crate::mem::Space::default();
        let native_w = 490u16;
        let wide_w = narrowed(native_w, (16.0 / 9.0) / GAME_ASPECT);
        let h = 480u16;
        let fmt = crate::gx::enums::GX_TF_RGBA8;
        let native_size = crate::gx::get_tex_buffer_size(native_w, h, fmt, 0, 0);
        let wide_size = crate::gx::get_tex_buffer_size(wide_w, h, fmt, 0, 0).max(native_size);

        // Start in widescreen: reserving `max(wide, native)` keeps the slot stable when toggling
        // back to 73:60, and `dynamic_with_dims` returns the last copied width (`wide_w`).
        let p_wide = space.dynamic(crate::mem::Dynamic::ToyFall(4), wide_size);
        space.set_dynamic_dims(crate::mem::Dynamic::ToyFall(4), wide_w, h, fmt);
        let (p_after_toggle, dims) =
            space.dynamic_with_dims(crate::mem::Dynamic::ToyFall(4), native_size);
        assert_eq!(p_after_toggle, p_wide);
        assert_eq!(dims, Some((wide_w, h, fmt)));

        // After the next copy in 73:60, the address stays identical and dims update to `native_w`.
        let p_native = space.dynamic(crate::mem::Dynamic::ToyFall(4), native_size);
        assert_eq!(p_native, p_wide);
        space.set_dynamic_dims(crate::mem::Dynamic::ToyFall(4), native_w, h, fmt);
        let (p_back_wide, dims2) =
            space.dynamic_with_dims(crate::mem::Dynamic::ToyFall(4), wide_size);
        assert_eq!(p_back_wide, p_wide);
        assert_eq!(dims2, Some((native_w, h, fmt)));
    }
}
