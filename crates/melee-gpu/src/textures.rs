// SPDX-License-Identifier: GPL-3.0-or-later

//! Texture decoding, cache, eviction, bind-group pooling, memory hashing, and EFB-to-texture
//! copy tracking for [`Renderer`].

use std::sync::Arc;

use melee_gx::texture::{self, Image};
use melee_gx::{Memory, State};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{PHYS_MASK, Renderer, bits, copy, gpu_time, hash_bytes, lost, made};

/// GPU-resident EFB copies indexed by base address, maintaining a `[min_start, max_end)` byte
/// envelope so non-overlapping texture lookups skip scanning the map completely.
pub(crate) struct GpuCopies {
    map: FxHashMap<u32, copy::Copied>,
    min_start: u64,
    max_end: u64,
}

impl Default for GpuCopies {
    fn default() -> Self {
        Self {
            map: FxHashMap::default(),
            min_start: u64::MAX,
            max_end: 0,
        }
    }
}

impl std::ops::Index<&u32> for GpuCopies {
    type Output = copy::Copied;

    fn index(&self, key: &u32) -> &Self::Output {
        &self.map[key]
    }
}

impl GpuCopies {
    #[inline]
    pub(crate) fn may_overlap_range(&self, start: u32, end: u32) -> bool {
        if self.map.is_empty() || start >= end {
            return false;
        }
        let segs = crate::phys_segments(start, u64::from(end - start));
        segs.into_iter()
            .any(|(s, e)| s < e && e > self.min_start && s < self.max_end)
    }

    #[inline]
    pub(crate) fn get(&self, addr: &u32) -> Option<&copy::Copied> {
        self.map.get(addr)
    }

    #[inline]
    #[cfg(test)]
    pub(crate) fn contains_key(&self, addr: &u32) -> bool {
        self.map.contains_key(addr)
    }

    #[inline]
    pub(crate) fn iter(&self) -> std::collections::hash_map::Iter<'_, u32, copy::Copied> {
        self.map.iter()
    }

    #[inline]
    pub(crate) fn values(&self) -> std::collections::hash_map::Values<'_, u32, copy::Copied> {
        self.map.values()
    }

    fn expand_bounds(&mut self, s: u32, e: u32) {
        if s >= e {
            return;
        }
        for (ps, pe) in crate::phys_segments(s, u64::from(e - s)) {
            if ps < pe {
                self.min_start = self.min_start.min(ps);
                self.max_end = self.max_end.max(pe);
            }
        }
    }

    pub(crate) fn insert(&mut self, addr: u32, copied: copy::Copied) -> Option<copy::Copied> {
        let (s, e) = copied.footprint.span();
        let prev = self.map.insert(addr, copied);
        match prev.as_ref().map(|p| p.footprint.span()) {
            Some((ps, pe)) if (ps, pe) == (s, e) => {}
            Some(_) => self.recompute_bounds(),
            None => self.expand_bounds(s, e),
        }
        prev
    }

    pub(crate) fn remove(&mut self, addr: &u32) -> Option<copy::Copied> {
        let removed = self.map.remove(addr);
        if removed.is_some() {
            self.recompute_bounds();
        }
        removed
    }

    pub(crate) fn retain(&mut self, f: impl FnMut(&u32, &mut copy::Copied) -> bool) {
        let before = self.map.len();
        self.map.retain(f);
        if self.map.len() != before {
            self.recompute_bounds();
        }
    }

    pub(crate) fn drain(&mut self) -> std::collections::hash_map::Drain<'_, u32, copy::Copied> {
        self.min_start = u64::MAX;
        self.max_end = 0;
        self.map.drain()
    }

    fn recompute_bounds(&mut self) {
        let mut min_s = u64::MAX;
        let mut max_e = 0u64;
        for c in self.map.values() {
            let (s, e) = c.footprint.span();
            if s < e {
                for (ps, pe) in crate::phys_segments(s, u64::from(e - s)) {
                    if ps < pe {
                        min_s = min_s.min(ps);
                        max_e = max_e.max(pe);
                    }
                }
            }
        }
        self.min_start = min_s;
        self.max_end = max_e;
    }
}

/// CPU-encoded EFB copy rows with a maintained `[min_start, max_end)` byte envelope so
/// non-overlapping texture reads and copy overwrites skip linear scans.
pub(crate) struct CpuCopies {
    rows: Vec<(u32, Vec<u8>, u64)>,
    min_start: u64,
    max_end: u64,
}

impl Default for CpuCopies {
    fn default() -> Self {
        Self {
            rows: Vec::new(),
            min_start: u64::MAX,
            max_end: 0,
        }
    }
}

impl CpuCopies {
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    #[inline]
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.rows.len()
    }

    #[inline]
    pub(crate) fn may_overlap_range(&self, start: u64, end: u64) -> bool {
        !self.rows.is_empty() && start < end && end > self.min_start && start < self.max_end
    }

    #[inline]
    #[cfg(test)]
    pub(crate) fn iter(&self) -> std::slice::Iter<'_, (u32, Vec<u8>, u64)> {
        self.rows.iter()
    }

    pub(crate) fn push(&mut self, entry: (u32, Vec<u8>, u64)) {
        if !entry.1.is_empty() {
            let s = u64::from(entry.0);
            let e = s + entry.1.len() as u64;
            self.min_start = self.min_start.min(s);
            self.max_end = self.max_end.max(e);
        }
        self.rows.push(entry);
    }

    /// Stores a copy row starting at physical address `at`, splitting across `PHYS_SPACE` if a
    /// single row wraps past `0x0400_0000` into `0x0000_0000` so reads and invalidations stay
    /// exact at both ends.
    pub(crate) fn push_row(&mut self, at: u32, mut row: Vec<u8>, copy: u64) {
        let at = at & PHYS_MASK;
        let len = row.len() as u64;
        if u64::from(at) + len <= crate::PHYS_SPACE {
            self.push((at, row, copy));
            return;
        }
        let first_len = (crate::PHYS_SPACE - u64::from(at)) as usize;
        let tail = row.split_off(first_len);
        if !row.is_empty() {
            self.push((at, row, copy));
        }
        if !tail.is_empty() {
            self.push_row(0, tail, copy);
        }
    }

    pub(crate) fn append(&mut self, other: &mut Self) {
        if other.rows.is_empty() {
            return;
        }
        self.min_start = self.min_start.min(other.min_start);
        self.max_end = self.max_end.max(other.max_end);
        self.rows.append(&mut other.rows);
        other.min_start = u64::MAX;
        other.max_end = 0;
    }

    pub(crate) fn retain(&mut self, f: impl FnMut(&(u32, Vec<u8>, u64)) -> bool) {
        let before = self.rows.len();
        self.rows.retain(f);
        if self.rows.len() != before {
            self.recompute_bounds();
        }
    }

    /// Drops any CPU copy rows wholly covered by `f`. Returns `true` if any row was removed.
    pub(crate) fn remove_covered(&mut self, f: copy::Footprint) -> bool {
        let (f_start, f_end) = f.span();
        if f_start >= f_end || self.rows.is_empty() {
            return false;
        }
        let (s, e) = crate::phys_span(f_start, f_end);
        let wraps = e > crate::PHYS_SPACE;
        let may_overlap = if wraps {
            let wrap_end = (e - crate::PHYS_SPACE).min(crate::PHYS_SPACE);
            self.may_overlap_range(u64::from(s), crate::PHYS_SPACE)
                || self.may_overlap_range(0, wrap_end)
        } else {
            self.may_overlap_range(u64::from(s), e)
        };
        if !may_overlap {
            return false;
        }
        let before = self.rows.len();
        if f.is_contiguous() {
            if e.saturating_sub(u64::from(s)) >= crate::PHYS_SPACE {
                self.rows.clear();
                self.recompute_bounds();
            } else if !wraps {
                self.retain(|(a, b, _)| !(*a >= s && u64::from(*a) + b.len() as u64 <= e));
            } else {
                let wrap_end = (e - crate::PHYS_SPACE).min(crate::PHYS_SPACE);
                self.retain(|(a, b, _)| {
                    let rs = u64::from(*a);
                    let re = rs + b.len() as u64;
                    let covered_hi = rs >= u64::from(s) && re <= crate::PHYS_SPACE;
                    let covered_lo = re <= wrap_end;
                    !covered_hi && !covered_lo
                });
            }
        } else {
            self.retain(|(a, b, _)| {
                let rs = u64::from(*a);
                let re = rs + b.len() as u64;
                for row in 0..f.rows {
                    let at = f.address.wrapping_add(row.wrapping_mul(f.stride)) & PHYS_MASK;
                    let end = u64::from(at) + u64::from(f.row_bytes);
                    if end <= crate::PHYS_SPACE {
                        if rs >= u64::from(at) && re <= end {
                            return false;
                        }
                    } else {
                        let wrap_end = (end - crate::PHYS_SPACE).min(crate::PHYS_SPACE);
                        if (rs >= u64::from(at) && re <= crate::PHYS_SPACE) || re <= wrap_end {
                            return false;
                        }
                    }
                }
                true
            });
        }
        self.rows.len() != before
    }

    /// Overlays stored CPU copy rows onto `buf`, wrapping across `PHYS_SPACE` (`0x0400_0000`)
    /// so reads spanning the top of physical memory see both segments stored by [`push_row`].
    pub(crate) fn overlay(&self, address: u32, buf: &mut [u8]) {
        if buf.is_empty() || self.rows.is_empty() {
            return;
        }
        let mut pos = u64::from(address & PHYS_MASK);
        let mut dst_off = 0usize;
        let mut rem = buf.len() as u64;
        while rem > 0 {
            let chunk = rem.min(crate::PHYS_SPACE - pos);
            let (start, end) = (pos, pos + chunk);
            if self.may_overlap_range(start, end) {
                for (at, bytes, _) in &self.rows {
                    let (cs, ce) = (u64::from(*at), u64::from(*at) + bytes.len() as u64);
                    let (from, to) = (start.max(cs), end.min(ce));
                    if from < to {
                        let lo = dst_off + (from - start) as usize;
                        let hi = dst_off + (to - start) as usize;
                        buf[lo..hi]
                            .copy_from_slice(&bytes[(from - cs) as usize..(to - cs) as usize]);
                    }
                }
            }
            dst_off += chunk as usize;
            rem -= chunk;
            pos = 0;
        }
    }

    /// Whether any stored CPU copy row overlaps `[address, address + len)` in physical memory
    /// (wrapping modulo `PHYS_SPACE`).
    pub(crate) fn overlaps(&self, address: u32, len: u32) -> bool {
        if len == 0 || self.rows.is_empty() {
            return false;
        }
        let mut pos = u64::from(address & PHYS_MASK);
        let mut rem = u64::from(len);
        while rem > 0 {
            let chunk = rem.min(crate::PHYS_SPACE - pos);
            let (start, end) = (pos, pos + chunk);
            if self.may_overlap_range(start, end)
                && self.rows.iter().any(|(at, bytes, _)| {
                    let (cs, ce) = (u64::from(*at), u64::from(*at) + bytes.len() as u64);
                    start.max(cs) < end.min(ce)
                })
            {
                return true;
            }
            rem -= chunk;
            pos = 0;
        }
        false
    }

    fn recompute_bounds(&mut self) {
        let mut min_s = u64::MAX;
        let mut max_e = 0u64;
        for (at, bytes, _) in &self.rows {
            if !bytes.is_empty() {
                let s = u64::from(*at);
                let e = s + bytes.len() as u64;
                min_s = min_s.min(s);
                max_e = max_e.max(e);
            }
        }
        self.min_start = min_s;
        self.max_end = max_e;
    }
}

pub(crate) struct TexEntry {
    pub(crate) view: wgpu::TextureView,
    pub(crate) _texture: wgpu::Texture,
    pub(crate) levels: u32,
    pub(crate) last_used: u64,
    /// Its texels' bytes, for a texture decoded from memory; 0 for a copy from the EFB's.
    pub(crate) decoded: u64,
}

/// Bytes of texels decoded from memory kept while nothing samples them: past this, the least
/// recently used go first ([`to_evict`]). A match's textures take about 15 MB (Fountain of
/// Dreams with Fox and Marth), so a match keeps every texture it has drawn, and one that comes
/// back (a joint shown again, an effect used again) isn't decoded again.
const TEXTURE_BUDGET: u64 = 128 << 20;

/// Frames a copy from the EFB's texture is kept while nothing samples it.
pub const COPY_KEPT_FOR: u64 = 120;

/// Frames an unused texture bind group is kept before periodic pruning.
const BIND_GROUP_KEPT_FOR: u64 = 600;
/// Cap above which bind groups unused in the last frame are pruned immediately.
pub(crate) const BIND_GROUP_CAP: usize = 2048;

/// Whether an EFB copy last used on `last_used` has expired before frame `frame` begins:
/// matches [`to_evict`], `Threaded::send_textures`, and `viewer::screens::Screens::alive`
/// (`frame - last_used > COPY_KEPT_FOR`).
pub(crate) fn copy_expired(last_used: u64, frame: u64) -> bool {
    last_used.saturating_add(COPY_KEPT_FOR) < frame
}

/// Populates `gone` with the textures to drop at frame `frame` from `entries` (each its slot, the
/// frame it was last used, and its decoded bytes, 0 for a copy's): copies unused for
/// [`COPY_KEPT_FOR`] frames, and while the decoded ones hold more than `budget` bytes, those not
/// used this frame, least recently used first (breaking ties by ascending slot index). Sorts
/// `entries` in place without heap allocation when over budget.
pub(crate) fn to_evict_into(
    entries: &mut [(usize, u64, u64)],
    frame: u64,
    budget: u64,
    gone: &mut Vec<usize>,
) {
    gone.clear();
    let mut held: u64 = 0;
    let mut eligible = 0usize;
    for i in 0..entries.len() {
        let entry @ (slot, used, decoded) = entries[i];
        if decoded == 0 {
            if copy_expired(used, frame) {
                gone.push(slot);
            }
        } else {
            held += decoded;
            if used < frame {
                entries[eligible] = entry;
                eligible += 1;
            }
        }
    }
    if held > budget && eligible > 0 {
        entries[..eligible].sort_unstable_by_key(|&(slot, used, _)| (used, slot));
        for &(slot, _, decoded) in &entries[..eligible] {
            if held <= budget {
                break;
            }
            gone.push(slot);
            held -= decoded;
        }
    }
}

/// The textures to drop at frame `frame` (allocating helper for unit tests).
#[cfg(test)]
pub(crate) fn to_evict(entries: &[(usize, u64, u64)], frame: u64, budget: u64) -> Vec<usize> {
    let mut scratch = entries.to_vec();
    let mut gone = Vec::new();
    to_evict_into(&mut scratch, frame, budget, &mut gone);
    gone
}

/// A texture by what it's decoded from: its size, format and levels, the palette's format (0
/// without a palette) and the hash of its bytes and palette's.
pub(crate) type Content = (u32, u32, u32, u32, u32, u64);

/// A texture to make before it's drawn ([`Renderer::prepare_textures`]): an image's bytes (its
/// levels) and, for a palette format, its palette as texture memory holds it once loaded.
#[derive(Clone, Debug)]
pub struct TexturePrep {
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub levels: u32,
    pub tlut_format: u32,
    pub tlut: Vec<u8>,
    pub bytes: Arc<[u8]>,
}

impl TexturePrep {
    /// What it's decoded from as a draw's texture would key it ([`Content`]), the bytes its
    /// levels take; None when its bytes or palette are short of what a draw reads.
    fn content(&self) -> Option<(Content, usize)> {
        if self.width == 0 || self.height == 0 {
            return None;
        }
        let max_levels = 32 - self.width.max(self.height).leading_zeros();
        let image = Image {
            address: 0,
            width: self.width,
            height: self.height,
            format: self.format,
            levels: self.levels.clamp(1, max_levels),
        };
        let size = image.checked_size()?;
        let mut hash = hash_bytes(self.bytes.get(..size)?);
        let mut tlut_format = 0;
        if let Some(entries) = texture::palette_entries(self.format) {
            let len = entries as usize * 2;
            hash ^= hash_bytes(self.tlut.get(..len)?).rotate_left(17);
            tlut_format = self.tlut_format;
        }
        let c = (
            image.width,
            image.height,
            image.format,
            image.levels,
            tlut_format,
            hash,
        );
        Some((c, size))
    }
}

/// The image texture map `map` samples, with no more levels than its size has.
pub(crate) fn sampled_image(state: &State, map: usize) -> Image {
    let image = Image::of(&state.bp, map);
    let max_levels = 32 - image.width.max(image.height).leading_zeros();
    Image {
        levels: image.levels.clamp(1, max_levels),
        ..image
    }
}

impl Renderer {
    /// Holds `hash` as the hash of the memory at `range` that the game thread sent.
    pub(crate) fn hold(&mut self, range: (u32, u32), hash: u64) {
        if self.held_hashes.insert(range, hash) != Some(hash) {
            self.materials
                .forget(range.0, range.0.saturating_add(range.1));
        }
    }

    /// Drops a single evicted source-snapshot hash entry when the threaded residency budget evicts
    /// its backing bytes (`Packet::EvictMemory`).
    pub(crate) fn forget_held(&mut self, range: (u32, u32)) {
        self.held_hashes.remove(&range);
    }

    pub(crate) fn add_texture(&mut self, width: u32, height: u32, levels: &[Vec<u8>]) -> u32 {
        let decoded = levels.iter().map(|l| l.len() as u64).sum::<u64>().max(1);
        let mip_count = levels.len() as u32;
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: mip_count,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Uint,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        for (level, rgba) in levels.iter().enumerate() {
            // Our level's size, as Dolphin's software renderer has it, against wgpu's.
            let (ow, oh) = (((width - 1) >> level) + 1, ((height - 1) >> level) + 1);
            let (gw, gh) = ((width >> level).max(1), (height >> level).max(1));
            let (w, h) = (ow.min(gw), oh.min(gh));
            let packed;
            let data: &[u8] = if ow == w {
                &rgba[..(w * h * 4) as usize]
            } else {
                let mut buf = Vec::with_capacity((w * h * 4) as usize);
                for row in 0..h {
                    let start = (row * ow * 4) as usize;
                    buf.extend_from_slice(&rgba[start..start + (w * 4) as usize]);
                }
                packed = buf;
                &packed
            };
            {
                let _g = lost::guard(lost::Op::QueueWrite);
                self.queue.raw().write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &texture,
                        mip_level: level as u32,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    data,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(w * 4),
                        rows_per_image: Some(h),
                    },
                    wgpu::Extent3d {
                        width: w,
                        height: h,
                        depth_or_array_layers: 1,
                    },
                );
            }
        }
        self.insert_texture(texture, mip_count, decoded)
    }

    /// The textures `preps` describe, made before a match's first frame (see
    /// [`TexturePrep`]); with the copy to the XFB on the GPU, its pipelines too, which the
    /// first frame would make. Returns how many textures were made.
    pub fn prepare_textures(&mut self, preps: &[TexturePrep]) -> usize {
        if self.xfb_on_gpu {
            self.make_xfb();
        }
        let mut seen = FxHashSet::default();
        let mut todo: Vec<(&TexturePrep, Content)> = Vec::new();
        for p in preps {
            if let Some((c, _)) = p.content()
                && !self.by_content.contains_key(&c)
                && seen.insert(c)
            {
                todo.push((p, c));
            }
        }
        let threads = std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .min(8);
        let chunk = todo.len().div_ceil(threads).max(1);
        let decoded: Vec<Vec<Vec<u8>>> = std::thread::scope(|scope| {
            let jobs: Vec<_> = todo
                .chunks(chunk)
                .map(|part| {
                    scope.spawn(move || {
                        part.iter()
                            .map(|(p, c)| {
                                texture::decode(
                                    &p.bytes, p.width, p.height, c.3, p.format, &p.tlut, c.4,
                                )
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            jobs.into_iter()
                .flat_map(|j| j.join().expect("a texture decoded"))
                .collect()
        });
        for ((p, c), levels) in todo.iter().zip(&decoded) {
            let id = self.add_texture(p.width, p.height, levels);
            self.by_content.insert(*c, id);
        }
        todo.len()
    }

    /// Gives `entry` an id, reusing a free one.
    fn insert_tex_entry(&mut self, mut entry: TexEntry) -> u32 {
        self.decoded_bytes += entry.decoded;
        entry.last_used = self.frame;
        let free = self
            .textures
            .iter()
            .skip(1)
            .position(Option::is_none)
            .map(|i| i + 1);
        match free {
            Some(i) => {
                self.textures[i] = Some(entry);
                i as u32
            }
            None => {
                self.textures.push(Some(entry));
                (self.textures.len() - 1) as u32
            }
        }
    }

    /// Gives `texture` an id, reusing a free one.
    fn insert_texture(&mut self, texture: wgpu::Texture, levels: u32, decoded: u64) -> u32 {
        let entry = TexEntry {
            view: texture.create_view(&Default::default()),
            _texture: texture,
            levels,
            last_used: self.frame,
            decoded,
        };
        self.insert_tex_entry(entry)
    }

    /// Moves retained EFB-to-texture copies (both GPU-resident textures and CPU-encoded rows,
    /// along with copy footprints and numbering) from `old` into `self` on the same GPU device so
    /// mid-session renderer rebuilds (such as toggling MSAA or Fast/Exact) do not lose once-copied
    /// EFB textures like results-screen portraits or Pokémon Stadium's jumbotron.
    pub fn share_efb_copies(&mut self, old: &mut Self) {
        // Carry the donor's frame counter so transferred EFB copy `last_used` stamps keep their
        // remaining `COPY_KEPT_FOR` lifetime instead of stretching until `self.frame` catches up.
        self.frame = self.frame.max(old.frame);
        let mut moved = false;
        for (addr, mut c) in old.gpu_copies.drain() {
            let new_id = c.id.and_then(|id| {
                let entry = old.textures.get_mut(id as usize)?.take()?;
                let used = entry.last_used;
                old.decoded_bytes = old.decoded_bytes.saturating_sub(entry.decoded);
                let slot = self.insert_tex_entry(entry);
                self.textures[slot as usize].as_mut().unwrap().last_used = used;
                Some(slot)
            });
            let new_scaled = c.scaled.and_then(|(s, k)| {
                let entry = old.textures.get_mut(s as usize)?.take()?;
                let used = entry.last_used;
                old.decoded_bytes = old.decoded_bytes.saturating_sub(entry.decoded);
                let slot = self.insert_tex_entry(entry);
                self.textures[slot as usize].as_mut().unwrap().last_used = used;
                Some((slot, k))
            });
            if new_id.is_some() || new_scaled.is_some() {
                c.id = new_id;
                c.scaled = new_scaled;
                self.gpu_copies.insert(addr, c);
                moved = true;
            }
        }
        if moved {
            let textures = &old.textures;
            old.by_content
                .retain(|_, id| textures[*id as usize].is_some());
            old.bind_groups
                .retain(|ids, _| ids.iter().all(|&id| textures[id as usize].is_some()));
        }
        if !old.copies.is_empty() {
            self.copies.append(&mut old.copies);
            moved = true;
        }
        if !old.on_cpu.is_empty() {
            self.on_cpu.extend(old.on_cpu.drain());
            moved = true;
        }
        self.footprints = std::mem::take(&mut old.footprints);
        self.copies_made = self.copies_made.max(old.copies_made);
        if moved {
            self.hashes.clear();
            self.materials.clear();
        }
    }

    /// Memory as the GPU reads it: with what copies from the EFB wrote over it.
    fn read_memory(&self, mem: &dyn Memory, address: u32, len: u32) -> Vec<u8> {
        let mut buf = vec![0; len as usize];
        mem.read(address, &mut buf);
        self.copies.overlay(address, &mut buf);
        buf
    }

    /// Whether a copy from the EFB this renderer encoded into memory lies over any of the
    /// range.
    fn copied_over(&self, address: u32, len: u32) -> bool {
        self.copies.overlaps(address, len)
    }

    fn hash_memory(&mut self, mem: &dyn Memory, address: u32, len: u32) -> (u64, Option<Vec<u8>>) {
        if let Some(&h) = self.hashes.get(&(address, len)) {
            return (h, None);
        }
        if !self.copied_over(address, len)
            && let Some(bytes) = mem.borrowed(address, len as usize)
        {
            let h = hash_bytes(bytes);
            self.hashes.insert((address, len), h);
            return (h, None);
        }
        let buf = self.read_memory(mem, address, len);
        let h = hash_bytes(&buf);
        self.hashes.insert((address, len), h);
        (h, Some(buf))
    }

    /// The texture texture map `map` samples, made if new.
    pub(crate) fn texture(&mut self, state: &State, map: usize, mem: &dyn Memory) -> (u32, u32) {
        let t = self.profile.is_some().then(std::time::Instant::now);
        let (id, levels, _) = self.texture_resolved(state, map, mem);
        if let (Some(p), Some(t)) = (&mut self.profile, t) {
            p.texture += t.elapsed();
        }
        (id, levels)
    }

    /// [`Renderer::texture`]'s texture and levels, and whether its bytes were hashed for this
    /// frame alone (memory neither the host holds as it is nor the game thread sent).
    pub(crate) fn texture_resolved(
        &mut self,
        state: &State,
        map: usize,
        mem: &dyn Memory,
    ) -> (u32, u32, bool) {
        let image = sampled_image(state, map);
        let tlut_reg = state.bp[texture::reg(texture::SETTLUT, map)];
        let tlut_offset = ((tlut_reg & 0x3FF) << 9) as usize;
        // The palette's format only for an image that reads one: another's key doesn't hold
        // what the last palette's texture left in the register (decoding never reads it), so
        // the texture isn't made again after a palette texture of another format.
        let tlut_format = if texture::palette_entries(image.format).is_some() {
            bits(tlut_reg, 10, 2)
        } else {
            0
        };
        let size = image.size();
        let sample_end = image.address.saturating_add(size.max(1));
        // Any copy overlapping the sampled bytes that the game has written over since is gone,
        // even within the frame (including non-base samples inside an earlier copy).
        if self.track_copies && !self.footprints.is_empty() {
            for gone in self
                .footprints
                .take_overwritten_in_range(image.address, sample_end, mem)
            {
                self.forget(gone);
            }
        }
        if let Some(c) = self.gpu_copies.get(&image.address) {
            if c.footprint.is_packed()
                && (c.format, c.width, c.height, image.levels)
                    == (image.format, image.width, image.height, 1)
            {
                // The copy at the render's scale, its scale above the level count's bits
                // (gx.wgsl's `copy_scale`).
                let (id, levels) = match c.scaled {
                    Some((s, k)) => (s, 1 | k << 8),
                    None => (c.id.expect("unscaled copy texture"), 1),
                };
                let native_id = c.id;
                if let Some(Some(entry)) = self.textures.get_mut(id as usize) {
                    entry.last_used = self.frame;
                    if let Some(native_id) = native_id
                        && native_id != id
                        && let Some(Some(native)) = self.textures.get_mut(native_id as usize)
                    {
                        native.last_used = self.frame;
                    }
                    return (id, levels, false);
                }
            }
            // Sampled some other way: from now on, its bytes as the encoder would have
            // written them.
            self.note("EFB copy read back to sample it another way");
            self.materialize(image.address);
        }
        // Any GPU-resident copy overlapping the sampled byte range (e.g. a later copy written into
        // the middle/tail of an earlier texture) must be materialized before hashing/reading RAM.
        if self.gpu_copies.may_overlap_range(image.address, sample_end) {
            let mut overlapping = Vec::new();
            for (&addr, c) in self.gpu_copies.iter() {
                if c.footprint.overlaps_range(image.address, sample_end) {
                    overlapping.push(addr);
                }
            }
            for addr in overlapping {
                self.note("EFB copy read back for overlapping sample");
                self.materialize(addr);
            }
        }
        // Bytes the host holds as they are and no copy lies over never change: their hash
        // is kept.
        let copied = self.copied_over(image.address, size);
        let stable = mem.view(image.address, size as usize).filter(|_| !copied);
        let mut per_frame = false;
        let mut prefetched: Option<Vec<u8>> = None;
        let mut hash = match stable {
            Some(bytes) => *self
                .stable_hashes
                .entry((image.address, size))
                .or_insert_with(|| hash_bytes(bytes)),
            // The hash the game thread sent with the bytes, unless a copy lies over them.
            None => match self.held_hashes.get(&(image.address, size)) {
                Some(&h) if !copied => h,
                _ => {
                    per_frame = true;
                    let (h, buf) = self.hash_memory(mem, image.address, size);
                    prefetched = buf;
                    h
                }
            },
        };
        let tlut = state.tmem.get(tlut_offset..).unwrap_or(&[]);
        if let Some(entries) = texture::palette_entries(image.format) {
            let len = (entries as usize * 2).min(tlut.len());
            hash ^= hash_bytes(&tlut[..len]).rotate_left(17);
        }
        // Look up directly by decoded content (size, format, levels, palette format, and byte
        // hash): address-dependent copies and hash caching were already resolved above.
        let content = (
            image.width,
            image.height,
            image.format,
            image.levels,
            tlut_format,
            hash,
        );
        if let Some(&id) = self.by_content.get(&content)
            && let Some(Some(entry)) = self.textures.get_mut(id as usize)
        {
            entry.last_used = self.frame;
            return (id, entry.levels, per_frame);
        }
        let made = std::time::Instant::now();
        let read;
        let data = match stable {
            Some(bytes) => bytes,
            None => match prefetched.as_deref() {
                Some(bytes) => bytes,
                None if !copied => match mem.borrowed(image.address, size as usize) {
                    Some(bytes) => bytes,
                    None => {
                        read = self.read_memory(mem, image.address, size);
                        &read
                    }
                },
                None => {
                    read = self.read_memory(mem, image.address, size);
                    &read
                }
            },
        };
        let levels = texture::decode(
            data,
            image.width,
            image.height,
            image.levels,
            image.format,
            tlut,
            tlut_format,
        );
        let id = self.add_texture(image.width, image.height, &levels);
        self.by_content.insert(content, id);
        made::add(made::What::Texture, made);
        (id, image.levels, per_frame)
    }

    pub(crate) fn bind_group(&mut self, ids: [u32; 8]) {
        if let Some(entry) = self.bind_groups.get_mut(&ids) {
            entry.1 = self.frame;
            return;
        }
        let made = std::time::Instant::now();
        let views = ids.map(|id| {
            &self.textures[id as usize]
                .as_ref()
                .expect("bound texture")
                .view
        });
        let entries = std::array::from_fn::<_, 8, _>(|i| wgpu::BindGroupEntry {
            binding: i as u32,
            resource: wgpu::BindingResource::TextureView(views[i]),
        });
        let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.texture_layout,
            entries: &entries,
        });
        self.bind_groups.insert(ids, (group, self.frame));
        made::add(made::What::BindGroup, made);
    }

    /// A texture a copy from the EFB is made into.
    pub(crate) fn copy_texture(&mut self, width: u32, height: u32) -> u32 {
        let made = std::time::Instant::now();
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("efb copy"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Uint,
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let id = self.insert_texture(texture, 1, 0);
        made::add(made::What::CopyTexture, made);
        id
    }

    /// Makes a copy from the EFB into a texture of its own, on the GPU: at the game's size when
    /// unscaled or when `copies_to_memory` needs it, and at `scale > 1` at the render's scale,
    /// which draws sample (`copy::Copied::scaled`), as Dolphin's scaled EFB copies are.
    pub(crate) fn gpu_copy(&mut self, r: &copy::Request) {
        let address = r.footprint.address;
        // Retire or materialize any GPU-resident copy whose block rows overlap this copy (including
        // a larger previous copy at the same base address whose tail won't be overwritten) so
        // sampling an earlier copy can never serve stale pre-overwrite pixels or lose its tail.
        let (new_start, new_end) = r.footprint.span();
        let new_contiguous = r.footprint.is_contiguous();
        if self.gpu_copies.may_overlap_range(new_start, new_end)
            || self.gpu_copies.get(&address).is_some()
        {
            let mut overlaps = Vec::new();
            for (&a, c) in self.gpu_copies.iter() {
                let covered = c.footprint == r.footprint
                    || (new_contiguous && c.footprint.covered_by_range(new_start, new_end));
                let is_overlap = if a == address {
                    !covered
                } else {
                    c.footprint.overlaps(&r.footprint)
                };
                if is_overlap {
                    overlaps.push((a, covered));
                }
            }
            for (other, covered) in overlaps {
                if covered {
                    self.gpu_copies.remove(&other);
                } else {
                    // Preserving uncovered tail bytes of an older copy at this same base address
                    // (e.g. Stadium narrowing its feed copy on widescreen) must not demote future
                    // copies at `address` onto the synchronous CPU readback path.
                    self.materialize_entry(other, other != address);
                }
            }
        }
        let live = |id: u32| matches!(self.textures.get(id as usize), Some(Some(_)));
        let need_native = self.scale == 1 || self.copies_to_memory.contains(&r.format);
        let need_scaled = self.scale > 1;
        let prev = self.gpu_copies.get(&address);
        let prev_sampled = prev.and_then(|c| {
            c.scaled
                .map(|(s, k)| (s, 1 | (k << 8)))
                .or_else(|| c.id.map(|id| (id, 1)))
        });
        let (old_id, old_scaled, same_meta) = prev
            .filter(|c| (c.format, c.width, c.height) == (r.format, r.width, r.height))
            .map_or((None, None, false), |c| {
                (
                    c.id.filter(|&id| live(id)),
                    c.scaled.filter(|&(s, k)| k == self.scale && live(s)),
                    c.footprint == r.footprint,
                )
            });
        let id = if need_native {
            Some(old_id.unwrap_or_else(|| self.copy_texture(r.width, r.height)))
        } else {
            None
        };
        let scaled =
            if need_scaled {
                Some(old_scaled.map(|(s, _)| s).unwrap_or_else(|| {
                    self.copy_texture(r.width * self.scale, r.height * self.scale)
                }))
            } else {
                None
            };
        let new_sampled = scaled
            .map(|s| (s, 1 | (self.scale << 8)))
            .or_else(|| id.map(|id| (id, 1)));
        let same_reuse = same_meta && prev_sampled.is_some() && prev_sampled == new_sampled;
        self.gpu_copies.insert(
            address,
            copy::Copied {
                id,
                copy: self.copies_made,
                format: r.format,
                width: r.width,
                height: r.height,
                footprint: r.footprint,
                scaled: scaled.map(|s| (s, self.scale)),
            },
        );
        let mut plan: [(u32, u32, Option<gpu_time::PassTime>); 2] = [(0, 0, None), (0, 0, None)];
        let mut n = 0usize;
        for (target, factor) in id
            .map(|id| (id, 1))
            .into_iter()
            .chain(scaled.map(|s| (s, self.scale)))
        {
            let time = self.pass_time(gpu_time::Stage::EfbCopy);
            self.textures[target as usize]
                .as_mut()
                .expect("copy texture")
                .last_used = self.frame;
            plan[n] = (target, factor, time);
            n += 1;
        }
        if self.copier.is_none() {
            let lease = self.pipeline_cache_lease_loaded();
            self.copier = Some(copy::Copier::new(
                &self.device,
                &self.efb_view,
                lease.as_ref(),
            ));
        }
        let copier = self.copier.as_mut().expect("copier");
        let [p0, p1] = plan;
        let view = |target: u32| {
            &self.textures[target as usize]
                .as_ref()
                .expect("copy texture")
                .view
        };
        match n {
            0 => {}
            1 => copier.copy(
                &self.device,
                &self.queue,
                &[(view(p0.0), p0.1, p0.2)],
                r,
                (self.scale, self.width),
            ),
            _ => copier.copy(
                &self.device,
                &self.queue,
                &[(view(p0.0), p0.1, p0.2), (view(p1.0), p1.1, p1.2)],
                r,
                (self.scale, self.width),
            ),
        }
        // What earlier copies read back left in memory there is gone.
        let f = r.footprint;
        let (f_start, f_end) = f.span();
        let removed = self.copies.remove_covered(f);
        if !same_reuse || removed {
            self.materials.forget(f_start, f_end);
        }
        if removed {
            self.hashes.clear();
        }
    }

    /// Reads a GPU copy's texels at the game's size (`c.width` by `c.height`): directly from
    /// `c.id` when present, or by downsampling `c.scaled` when the 1x copy was omitted.
    pub(crate) fn read_copy_texels(&self, c: &copy::Copied) -> Option<Vec<u8>> {
        if let Some(id) = c.id {
            let entry = self.textures.get(id as usize)?.as_ref()?;
            return Some(self.read_texture(&entry._texture, c.width, c.height));
        }
        let (s, k) = c.scaled?;
        let entry = self.textures.get(s as usize)?.as_ref()?;
        let (sw, sh) = (c.width * k, c.height * k);
        let hi = self.read_texture(&entry._texture, sw, sh);
        let count = k * k;
        let mut out = vec![0u8; (c.width * c.height * 4) as usize];
        for y in 0..c.height {
            for x in 0..c.width {
                let mut sum = [0u32; 4];
                for dy in 0..k {
                    let row = ((y * k + dy) * sw + x * k) as usize * 4;
                    for dx in 0..k {
                        let p = &hi[row + dx as usize * 4..][..4];
                        for ch in 0..4 {
                            sum[ch] += u32::from(p[ch]);
                        }
                    }
                }
                let dst = ((y * c.width + x) * 4) as usize;
                for ch in 0..4 {
                    out[dst + ch] = ((2 * sum[ch] + count) / (2 * count)) as u8;
                }
                if c.format == 5 && (out[dst + 3] >> 5) == 7 {
                    out[dst + 3] = 255;
                }
            }
        }
        Some(out)
    }

    /// Reads a copy kept on the GPU back and hands its bytes, as the encoder would have
    /// written them, to the host ([`Renderer::copies_to_memory`]), keeping it on the GPU.
    pub(crate) fn write_back(&mut self, address: u32) {
        let Some(c) = self.gpu_copies.get(&address) else {
            return;
        };
        let Some(texels) = self.read_copy_texels(c) else {
            return;
        };
        self.written.extend(copy::encode_texels(c, &texels));
    }

    /// Reads a copy kept on the GPU back and keeps its bytes as the encoder would have written
    /// them to memory, for a texture that samples it in another format or size.
    pub(crate) fn materialize(&mut self, address: u32) {
        self.materialize_entry(address, true);
    }

    /// Reads a GPU-resident copy back into `self.copies`, optionally marking `address` in
    /// `self.on_cpu` so future copies at that address encode directly on the CPU.
    pub(crate) fn materialize_entry(&mut self, address: u32, demote: bool) {
        let Some(c) = self.gpu_copies.remove(&address) else {
            return;
        };
        let (start, end) = c.footprint.span();
        if demote {
            // Its later copies go to memory too, rather than back and forth.
            self.on_cpu.insert(address, (c.footprint, c.copy));
        }
        self.materials.forget(start, end);
        let Some(texels) = self.read_copy_texels(&c) else {
            return;
        };
        self.copies.remove_covered(c.footprint);
        for (at, row) in copy::encode_texels(&c, &texels) {
            self.copies.push_row(at, row, c.copy);
        }
        self.hashes.clear();
    }

    /// Forgets what's kept of memory in `start..end` by address, which holds other bytes from
    /// now on (`Sink::forget_memory`): the hashes of its ranges, and the copies there.
    pub(crate) fn forget_memory(&mut self, start: u32, end: u32) {
        let flen = u64::from(end.saturating_sub(start));
        let keep =
            |&(a, len): &(u32, u32)| !crate::phys_ranges_overlap(a, u64::from(len), start, flen);
        self.stable_hashes.retain(|k, _| keep(k));
        self.held_hashes.retain(|k, _| keep(k));
        self.footprints.forget(start, end);
        self.forget(copy::Gone::all(start, end));
    }

    /// Forgets what the copy `gone` and copies before it left in its region, which the game has
    /// written over since. Later copies there stay: if the game writes over one of them, its own
    /// footprint shows it.
    pub(crate) fn forget(&mut self, gone: copy::Gone) {
        let (start, end) = gone.span();
        self.materials.forget(start, end);
        self.gpu_copies
            .retain(|_, c| !gone.takes_footprint(&c.footprint, c.copy));
        self.on_cpu
            .retain(|_, &mut (fp, copy)| !gone.takes_footprint(&fp, copy));
        self.copies
            .retain(|(a, b, copy)| !gone.takes(*a, a.saturating_add(b.len() as u32), *copy));
        self.hashes.clear();
    }

    /// Marks GPU-resident EFB copies sampled by `state` as used in the current frame so early-out
    /// draws (zero scissor, full culling, empty geometry, or draw limit) keep `gpu_copies`
    /// expiration in lockstep with `Threaded::send_textures`.
    pub(crate) fn touch_sampled_gpu_copies(&mut self, state: &State) {
        if self.gpu_copies.map.is_empty() {
            return;
        }
        let mut seen = 0u8;
        for map in crate::pipeline::texture_maps(state) {
            let bit = 1u8 << map;
            if seen & bit != 0 {
                continue;
            }
            seen |= bit;
            let image = sampled_image(state, map);
            if let Some(c) = self.gpu_copies.map.get(&image.address)
                && c.footprint.is_packed()
                && (c.format, c.width, c.height, image.levels)
                    == (image.format, image.width, image.height, 1)
            {
                if let Some(id) = c.id
                    && let Some(e) = self.textures.get_mut(id as usize).and_then(Option::as_mut)
                {
                    e.last_used = self.frame;
                }
                if let Some((s, _)) = c.scaled
                    && let Some(e) = self.textures.get_mut(s as usize).and_then(Option::as_mut)
                {
                    e.last_used = self.frame;
                }
            }
        }
    }

    /// Drops textures unused for a while ([`to_evict`]).
    pub(crate) fn evict(&mut self) {
        // Keep paired native/scaled copy slots' `last_used` in lockstep (e.g. when the fast
        // material cache touches only `c.scaled`) and expire GPU copies before the first dead
        // frame begins so straight playback, threaded tracking, and `viewer::screens` agree
        // exactly on `COPY_KEPT_FOR`. Copies drop without materializing into `self.copies`.
        if !self.gpu_copies.map.is_empty() {
            let mut expired_copy = false;
            for c in self.gpu_copies.values() {
                if let (Some(id), Some((s, _))) = (c.id, c.scaled)
                    && let (Some(a), Some(b)) = (
                        self.textures.get(id as usize).and_then(Option::as_ref),
                        self.textures.get(s as usize).and_then(Option::as_ref),
                    )
                {
                    let used = a.last_used.max(b.last_used);
                    self.textures[id as usize].as_mut().unwrap().last_used = used;
                    self.textures[s as usize].as_mut().unwrap().last_used = used;
                }
                let used =
                    c.id.and_then(|id| self.textures.get(id as usize).and_then(Option::as_ref))
                        .or_else(|| {
                            c.scaled.and_then(|(s, _)| {
                                self.textures.get(s as usize).and_then(Option::as_ref)
                            })
                        })
                        .map(|e| e.last_used);
                if used.is_some_and(|u| copy_expired(u, self.frame)) {
                    expired_copy = true;
                }
            }
            if expired_copy {
                let frame = self.frame;
                let textures = &mut self.textures;
                let footprints = &mut self.footprints;
                let mut retired_footprints = false;
                self.gpu_copies.retain(|&addr, c| {
                    let used =
                        c.id.and_then(|id| textures.get(id as usize).and_then(Option::as_ref))
                            .or_else(|| {
                                c.scaled.and_then(|(s, _)| {
                                    textures.get(s as usize).and_then(Option::as_ref)
                                })
                            })
                            .map(|e| e.last_used);
                    if used.is_some_and(|u| copy_expired(u, frame)) {
                        if let Some(id) = c.id {
                            textures[id as usize].take();
                        }
                        if let Some((s, _)) = c.scaled {
                            textures[s as usize].take();
                        }
                        retired_footprints |= footprints.remove_if_copy_deferred(addr, c.copy);
                        false
                    } else {
                        true
                    }
                });
                if retired_footprints {
                    footprints.finish_removals();
                }
                let textures = &self.textures;
                self.bind_groups
                    .retain(|ids, _| ids.iter().all(|&id| textures[id as usize].is_some()));
                self.materials_forget_dropped();
            }
        }
        let over_budget = self.decoded_bytes > TEXTURE_BUDGET
            && (self.decoded_bytes != self.evict_stalled_bytes || self.frame.is_multiple_of(8));
        if over_budget || self.frame.is_multiple_of(60) {
            self.evict_entries.clear();
            self.evict_entries.extend(
                self.textures
                    .iter()
                    .enumerate()
                    .skip(1)
                    .filter_map(|(i, e)| e.as_ref().map(|e| (i, e.last_used, e.decoded))),
            );
            // `evict()` runs after `self.frame += 1` at end of frame, so pass the just-finished
            // frame number to protect decoded textures drawn in the frame that just completed.
            // Note: GPU copy textures have `decoded == 0`, so `to_evict` never evicts them for
            // `TEXTURE_BUDGET` — only after `COPY_KEPT_FOR` unused frames, which `viewer::screens`
            // explicitly models as dropping the copy (never materializing it into `self.copies`).
            to_evict_into(
                &mut self.evict_entries,
                self.frame.saturating_sub(1),
                TEXTURE_BUDGET,
                &mut self.evict_gone,
            );
            for &slot in &self.evict_gone {
                if let Some(entry) = self.textures[slot].take() {
                    self.decoded_bytes -= entry.decoded;
                }
            }
            if !self.evict_gone.is_empty() {
                self.evict_stalled_bytes = 0;
                let textures = &self.textures;
                self.gpu_copies.retain(|_, c| {
                    c.id.is_none_or(|id| textures[id as usize].is_some())
                        && c.scaled.is_none_or(|(s, _)| textures[s as usize].is_some())
                });
                self.by_content
                    .retain(|_, id| textures[*id as usize].is_some());
                self.bind_groups
                    .retain(|ids, _| ids.iter().all(|&id| textures[id as usize].is_some()));
                self.materials_forget_dropped();
            } else if self.decoded_bytes > TEXTURE_BUDGET {
                self.evict_stalled_bytes = self.decoded_bytes;
            } else {
                self.evict_stalled_bytes = 0;
            }
        }
        // Prune stale texture bind groups even while decoded textures stay under budget.
        let frame = self.frame;
        let before = self.bind_groups.len();
        if before > BIND_GROUP_CAP {
            self.bind_groups
                .retain(|_, &mut (_, used)| frame.saturating_sub(used) <= 1);
        } else if frame.is_multiple_of(60) {
            self.bind_groups
                .retain(|_, &mut (_, used)| frame.saturating_sub(used) < BIND_GROUP_KEPT_FOR);
        }
        if self.bind_groups.len() != before {
            self.materials.forget_bind_groups();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_copies_remove_covered_handles_phys_boundary_and_wrap() {
        // Exact boundary ending at PHYS_SPACE (0x0400_0000): masking end to PHYS_MASK would wrap
        // end to 0 and skip removing the covered row.
        let mut copies = CpuCopies::default();
        copies.push((0x03FF_FF00, vec![1u8; 0x80], 1));
        copies.push((0x03FF_FF80, vec![2u8; 0x80], 1));
        copies.push((0x0000_0000, vec![3u8; 0x40], 1));
        let boundary = copy::Footprint {
            address: 0x83FF_FF00,
            stride: 0x80,
            row_bytes: 0x80,
            rows: 2,
        };
        assert!(copies.remove_covered(boundary));
        assert_eq!(copies.len(), 1);
        assert_eq!(copies.iter().next().unwrap().0, 0x0000_0000);

        // Wrapping footprint crossing 0x0400_0000 into 0x0000_0000 must drop both ends via the
        // row-wise fallback without touching an uncovered middle row.
        copies.push((0x03FF_FF80, vec![4u8; 0x80], 2));
        copies.push((0x0001_0000, vec![5u8; 0x40], 2));
        let wrapping = copy::Footprint {
            address: 0x03FF_FF80,
            stride: 0x80,
            row_bytes: 0x80,
            rows: 2,
        };
        assert!(copies.remove_covered(wrapping));
        assert_eq!(copies.len(), 1);
        assert_eq!(copies.iter().next().unwrap().0, 0x0001_0000);

        // Single row wrapping past 0x0400_0000 (`0x03FF_FFE0`, 64 bytes -> 32 high + 32 at 0x0)
        // must split into both physical segments on storage AND drop both on invalidation.
        let mut split = CpuCopies::default();
        let mut row = vec![0x11u8; 32];
        row.extend(std::iter::repeat_n(0x22u8, 32));
        split.push_row(0x03FF_FFE0, row.clone(), 3);
        assert_eq!(split.len(), 2);
        let segs: Vec<(u32, usize, u8)> =
            split.iter().map(|(a, b, _)| (*a, b.len(), b[0])).collect();
        assert_eq!(segs, vec![(0x03FF_FFE0, 32, 0x11), (0x0000_0000, 32, 0x22)]);
        // Wrapped reads across `0x0400_0000` must see BOTH the high and low segments, and
        // `overlaps` must detect hits in the low wrapped half even when the read starts above it.
        assert!(split.overlaps(0x03FF_FFE0, 64));
        assert!(split.overlaps(0x83FF_FFE0, 64));
        let mut out = vec![0u8; 64];
        split.overlay(0x03FF_FFE0, &mut out);
        assert_eq!(out, row);
        let mut only_low = CpuCopies::default();
        only_low.push_row(0x0000_0008, vec![0x5Au8; 16], 4);
        assert!(only_low.overlaps(0x03FF_FFE0, 64));
        let mut out_low = vec![0u8; 64];
        only_low.overlay(0x03FF_FFE0, &mut out_low);
        assert_eq!(&out_low[40..56], &[0x5Au8; 16]);
        let single_wrap = copy::Footprint {
            address: 0x03FF_FFE0,
            stride: 64,
            row_bytes: 64,
            rows: 1,
        };
        assert!(split.remove_covered(single_wrap));
        assert!(split.is_empty());

        // Wrapped physical overlap must detect BOTH directions: a wrapping copy overlapping a
        // sample at 0x0, AND a write at 0x0 overlapping a wrapping read/footprint at 0x03FF_FFE0.
        assert!(single_wrap.overlaps_range(0x0000_0000, 0x0000_0020));
        assert!(crate::phys_ranges_overlap(0x0000_0000, 32, 0x03FF_FFE0, 64));
        assert!(!crate::phys_ranges_overlap(
            0x0000_0040,
            32,
            0x03FF_FFE0,
            64
        ));
    }
}
