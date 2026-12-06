//! The album's images (`mnsnap.c`): the image descriptors the album wrote in the menus'
//! archive (`melee_sim::game::mn::snap::Album::descs`), which its thumbnails and whole view
//! show, and the snapshots decoded into its four buffers (or the Yoshiki Test's one).

use melee_data::archive::DataRef;
use melee_sim::game::mn::snap::AlbumTexels;
use melee_sim::lb::snap_read::IMAGE_SIZE;

use super::draw::{Ctx, Image};
use crate::mem::Dynamic;

impl Ctx<'_> {
    /// The image descriptor `d` as the album wrote it, when it wrote it: the blank texels in
    /// the archive, or one of its images, whose bytes the display copies from the state when
    /// a decode changed them.
    pub fn album_image(&mut self, d: DataRef) -> Option<Image> {
        let a = *self.game.data_menus.album.desc(d)?;
        let data = self.data;
        let ptr = match a.texels {
            AlbumTexels::Data(t) => self.hsd.archive_bases.addr(self.space, data, t),
            AlbumTexels::Buffer(b) => self.decoded_image(b)?,
        };
        let desc = super::read_image_desc_fields(data, d)?;
        Some(Image {
            ptr,
            width: a.width,
            height: a.height,
            format: desc.format,
            mipmap: desc.mipmap,
            min_lod: desc.min_lod,
            max_lod: desc.max_lod,
        })
    }

    /// Where the display holds the snapshot decoded into the heap block at `b`
    /// (`lbSnap_8001DE8C`'s), copied from the state when a decode changed it; none before the
    /// block's first decode.
    pub fn decoded_image(&mut self, b: u32) -> Option<u32> {
        let images = &self.game.snap_read.images;
        let Some(i) = images.iter().position(|m| m.addr == b) else {
            self.hsd
                .note_once("an album image drawn before its first decode");
            return None;
        };
        let img = &images[i];
        let (at, res) = self
            .space
            .dynamic_residency(Dynamic::Album(i as u8), IMAGE_SIZE);
        let key = (img.addr, img.version, res);
        if self.hsd.album.get(i) != Some(&key) {
            self.space.write(at, &img.bytes);
            if self.hsd.album.len() <= i {
                self.hsd.album.resize(i + 1, (0, 0, 0));
            }
            self.hsd.album[i] = key;
        }
        Some(at)
    }
}
