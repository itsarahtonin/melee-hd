// SPDX-License-Identifier: GPL-3.0-or-later

//! Texture decoding, cache, eviction, bind-group pooling, memory hashing, and EFB-to-texture
//! copy tracking for [`Renderer`].

use std::sync::Arc;

use melee_gx::texture::{self, Image};
use melee_gx::{Memory, State};

use crate::{PHYS_MASK, Renderer, bits, copy, gpu_time, hash_bytes, lost, made};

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
const BIND_GROUP_CAP: usize = 2048;

/// The textures to drop at frame `frame`, of `entries` (each its slot, the frame it was last
/// used and its decoded bytes, 0 for a copy's): copies unused for [`COPY_KEPT_FOR`] frames, and
/// while the decoded ones hold more than `budget` bytes, those not used this frame, least
/// recently used first.
pub(crate) fn to_evict(entries: &[(usize, u64, u64)], frame: u64, budget: u64) -> Vec<usize> {
    let mut gone: Vec<usize> = entries
        .iter()
        .filter(|&&(_, used, decoded)| decoded == 0 && used + COPY_KEPT_FOR < frame)
        .map(|e| e.0)
        .collect();
    let mut held: u64 = entries.iter().map(|e| e.2).sum();
    if held > budget {
        let mut old: Vec<&(usize, u64, u64)> = entries
            .iter()
            .filter(|&&(_, used, decoded)| decoded > 0 && used < frame)
            .collect();
        old.sort_by_key(|e| e.1);
        for &&(slot, _, decoded) in &old {
            if held <= budget {
                break;
            }
            gone.push(slot);
            held -= decoded;
        }
    }
    gone
}

/// A texture by what it's decoded from: its size, format and levels, the palette's format (0
/// without a palette) and the hash of its bytes and palette's, as [`TexKey`] has them.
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
        let max_levels = 32 - self.width.max(self.height).leading_zeros();
        let image = Image {
            address: 0,
            width: self.width,
            height: self.height,
            format: self.format,
            levels: self.levels.clamp(1, max_levels),
        };
        let size = image.size() as usize;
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

/// A texture as the cache keys it: its image, its palette, and a hash of their bytes.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct TexKey {
    image: (u32, u32, u32, u32, u32),
    tlut_format: u32,
    hash: u64,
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
            let start = range.0 & PHYS_MASK;
            self.materials.forget(start, start + range.1);
        }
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
            let mut data = Vec::with_capacity((w * h * 4) as usize);
            for row in 0..h {
                let start = (row * ow * 4) as usize;
                data.extend_from_slice(&rgba[start..start + (w * 4) as usize]);
            }
            {
                let _g = lost::guard(lost::Op::QueueWrite);
                self.queue.raw().write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &texture,
                        mip_level: level as u32,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    &data,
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
        let mut todo: Vec<(&TexturePrep, Content)> = Vec::new();
        for p in preps {
            if let Some((c, _)) = p.content()
                && !self.by_content.contains_key(&c)
                && !todo.iter().any(|t| t.1 == c)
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

    /// Gives `texture` an id, reusing a free one.
    fn insert_texture(&mut self, texture: wgpu::Texture, levels: u32, decoded: u64) -> u32 {
        let entry = TexEntry {
            view: texture.create_view(&Default::default()),
            _texture: texture,
            levels,
            last_used: self.frame,
            decoded,
        };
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

    /// Memory as the GPU reads it: with what copies from the EFB wrote over it.
    fn read_memory(&self, mem: &dyn Memory, address: u32, len: u32) -> Vec<u8> {
        let mut buf = vec![0; len as usize];
        mem.read(address, &mut buf);
        let (start, end) = (address as u64, address as u64 + len as u64);
        for (at, bytes, _) in &self.copies {
            let (cs, ce) = (*at as u64, *at as u64 + bytes.len() as u64);
            let (from, to) = (start.max(cs), end.min(ce));
            if from < to {
                buf[(from - start) as usize..(to - start) as usize]
                    .copy_from_slice(&bytes[(from - cs) as usize..(to - cs) as usize]);
            }
        }
        buf
    }

    /// Whether a copy from the EFB this renderer encoded into memory lies over any of the
    /// range.
    fn copied_over(&self, address: u32, len: u32) -> bool {
        let (start, end) = (u64::from(address), u64::from(address) + u64::from(len));
        self.copies.iter().any(|(at, bytes, _)| {
            let (cs, ce) = (u64::from(*at), u64::from(*at) + bytes.len() as u64);
            start.max(cs) < end.min(ce)
        })
    }

    fn hash_memory(&mut self, mem: &dyn Memory, address: u32, len: u32) -> u64 {
        if let Some(&h) = self.hashes.get(&(address, len)) {
            return h;
        }
        let buf = self.read_memory(mem, address, len);
        let h = hash_bytes(&buf);
        self.hashes.insert((address, len), h);
        h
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
        // A copy the game has written over since is gone, even within the frame.
        if self.track_copies
            && let Some(gone) = self.footprints.take_if_overwritten(image.address, mem)
        {
            self.forget(gone);
        }
        if let Some(c) = self.gpu_copies.get(&image.address) {
            if (c.format, c.width, c.height, image.levels)
                == (image.format, image.width, image.height, 1)
            {
                // The copy at the render's scale, its scale above the level count's bits
                // (gx.wgsl's `copy_scale`).
                let (id, levels) = match c.scaled {
                    Some((s, k)) => (s, 1 | k << 8),
                    None => (c.id, 1),
                };
                if let Some(Some(entry)) = self.textures.get_mut(id as usize) {
                    entry.last_used = self.frame;
                    return (id, levels, false);
                }
            }
            // Sampled some other way: from now on, its bytes as the encoder would have
            // written them.
            self.note("EFB copy read back to sample it another way");
            self.materialize(image.address);
        }
        // Bytes the host holds as they are and no copy lies over never change: their hash
        // is kept.
        let stable = mem
            .view(image.address, size as usize)
            .filter(|_| !self.copied_over(image.address, size));
        let mut per_frame = false;
        let mut hash = match stable {
            Some(bytes) => *self
                .stable_hashes
                .entry((image.address, size))
                .or_insert_with(|| hash_bytes(bytes)),
            // The hash the game thread sent with the bytes, unless a copy lies over them.
            None => match self.held_hashes.get(&(image.address, size)) {
                Some(&h) if !self.copied_over(image.address, size) => h,
                _ => {
                    per_frame = true;
                    self.hash_memory(mem, image.address, size)
                }
            },
        };
        let tlut = state.tmem.get(tlut_offset..).unwrap_or(&[]);
        if let Some(entries) = texture::palette_entries(image.format) {
            let len = (entries as usize * 2).min(tlut.len());
            hash ^= hash_bytes(&tlut[..len]).rotate_left(17);
        }
        let key = TexKey {
            image: (
                image.address,
                image.width,
                image.height,
                image.format,
                image.levels,
            ),
            tlut_format,
            hash,
        };
        if let Some(&id) = self.texture_ids.get(&key)
            && let Some(Some(entry)) = self.textures.get_mut(id as usize)
        {
            entry.last_used = self.frame;
            return (id, entry.levels, per_frame);
        }
        // Made already from the same bytes: prepared, or at another address.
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
            let levels = entry.levels;
            self.texture_ids.insert(key, id);
            return (id, levels, per_frame);
        }
        let made = std::time::Instant::now();
        let read;
        let data = match stable {
            Some(bytes) => bytes,
            None => {
                read = self.read_memory(mem, image.address, size);
                &read
            }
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
        self.texture_ids.insert(key, id);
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
        let views: Vec<_> = ids
            .iter()
            .map(|&id| {
                &self.textures[id as usize]
                    .as_ref()
                    .expect("bound texture")
                    .view
            })
            .collect();
        let entries: Vec<_> = views
            .iter()
            .enumerate()
            .map(|(i, v)| wgpu::BindGroupEntry {
                binding: i as u32,
                resource: wgpu::BindingResource::TextureView(v),
            })
            .collect();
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

    /// Makes a copy from the EFB into a texture of its own, on the GPU: at the game's size,
    /// which reads back to memory as the encoder would write it, and at a render scale above
    /// 1 also at that scale, which draws sample (`copy::Copied::scaled`), as Dolphin's scaled
    /// EFB copies are.
    pub(crate) fn gpu_copy(&mut self, r: &copy::Request) {
        let address = r.footprint.address;
        let live = |id: u32| matches!(self.textures.get(id as usize), Some(Some(_)));
        let reuse = self.gpu_copies.get(&address).and_then(|c| {
            ((c.format, c.width, c.height) == (r.format, r.width, r.height) && live(c.id))
                .then_some((c.id, c.scaled.filter(|&(s, k)| k == self.scale && live(s))))
        });
        let (id, scaled) = match reuse {
            Some(ids) => ids,
            None => (self.copy_texture(r.width, r.height), None),
        };
        let scaled = match scaled {
            Some((s, _)) => Some(s),
            None if self.scale > 1 => {
                Some(self.copy_texture(r.width * self.scale, r.height * self.scale))
            }
            None => None,
        };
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
        for (target, factor) in std::iter::once((id, 1)).chain(scaled.map(|s| (s, self.scale))) {
            let time = self.pass_time(gpu_time::Stage::EfbCopy);
            let entry = self.textures[target as usize]
                .as_mut()
                .expect("copy texture");
            entry.last_used = self.frame;
            self.copier.copy(
                &self.device,
                &self.queue,
                &entry.view,
                r,
                (self.scale, self.width),
                factor,
                time,
            );
        }
        // What earlier copies read back left in memory there is gone.
        let f = r.footprint;
        let (start, end) = f.span();
        self.materials.forget(start & PHYS_MASK, end & PHYS_MASK);
        let before = self.copies.len();
        for row in 0..f.rows {
            let at = (f.address + row * f.stride) & PHYS_MASK;
            let end = u64::from(at) + u64::from(f.row_bytes);
            self.copies
                .retain(|(a, b, _)| !(*a >= at && *a as u64 + b.len() as u64 <= end));
        }
        if self.copies.len() != before {
            self.hashes.clear();
        }
    }

    /// Reads a copy kept on the GPU back and hands its bytes, as the encoder would have
    /// written them, to the host ([`Renderer::copies_to_memory`]), keeping it on the GPU.
    pub(crate) fn write_back(&mut self, address: u32) {
        let Some(c) = self.gpu_copies.get(&address) else {
            return;
        };
        let Some(Some(entry)) = self.textures.get(c.id as usize) else {
            return;
        };
        let texels = self.read_texture(&entry._texture, c.width, c.height);
        self.written.extend(copy::encode_texels(c, &texels));
    }

    /// Reads a copy kept on the GPU back and keeps its bytes as the encoder would have written
    /// them to memory, for a texture that samples it in another format or size.
    pub(crate) fn materialize(&mut self, address: u32) {
        let Some(c) = self.gpu_copies.remove(&address) else {
            return;
        };
        // Its later copies go to memory too, rather than back and forth.
        self.on_cpu.insert(address);
        let (start, end) = c.footprint.span();
        self.materials.forget(start & PHYS_MASK, end & PHYS_MASK);
        let Some(Some(entry)) = self.textures.get(c.id as usize) else {
            return;
        };
        let texels = self.read_texture(&entry._texture, c.width, c.height);
        for (at, row) in copy::encode_texels(&c, &texels) {
            let end = u64::from(at) + row.len() as u64;
            self.copies
                .retain(|(a, b, _)| !(*a >= at && *a as u64 + b.len() as u64 <= end));
            self.copies.push((at, row, c.copy));
        }
        self.hashes.clear();
    }

    /// Forgets what's kept of memory in `start..end` by address, which holds other bytes from
    /// now on (`Sink::forget_memory`): the hashes of its ranges, and the copies there.
    pub(crate) fn forget_memory(&mut self, start: u32, end: u32) {
        let keep = |&(a, len): &(u32, u32)| !melee_gx::overlaps(a, len, start, end);
        self.stable_hashes.retain(|k, _| keep(k));
        self.held_hashes.retain(|k, _| keep(k));
        self.footprints.forget(start, end);
        self.forget(copy::Gone::all(start, end));
    }

    /// Forgets what the copy `gone` and copies before it left in its span, which the game has
    /// written over since. Later copies there stay: if the game writes over one of them, its own
    /// footprint shows it.
    pub(crate) fn forget(&mut self, gone: copy::Gone) {
        let (start, end) = (gone.start, gone.end);
        self.materials.forget(start & PHYS_MASK, end & PHYS_MASK);
        self.gpu_copies.retain(|&a, c| !gone.takes(a, c.copy));
        self.on_cpu.retain(|a| !(start..end).contains(a));
        let (start, end) = (start & PHYS_MASK, end & PHYS_MASK);
        self.copies.retain(|(a, b, copy)| {
            *copy > gone.copy || *a as usize + b.len() <= start as usize || *a >= end
        });
        self.hashes.clear();
    }

    /// Drops textures unused for a while ([`to_evict`]).
    pub(crate) fn evict(&mut self) {
        let entries: Vec<(usize, u64, u64)> = self
            .textures
            .iter()
            .enumerate()
            .skip(1)
            .filter_map(|(i, e)| e.as_ref().map(|e| (i, e.last_used, e.decoded)))
            .collect();
        let gone = to_evict(&entries, self.frame, TEXTURE_BUDGET);
        for &slot in &gone {
            self.textures[slot] = None;
        }
        if !gone.is_empty() {
            let textures = &self.textures;
            self.gpu_copies.retain(|_, c| {
                textures[c.id as usize].is_some()
                    && c.scaled.is_none_or(|(s, _)| textures[s as usize].is_some())
            });
            self.texture_ids
                .retain(|_, id| textures[*id as usize].is_some());
            self.by_content
                .retain(|_, id| textures[*id as usize].is_some());
            self.bind_groups
                .retain(|ids, _| ids.iter().all(|&id| textures[id as usize].is_some()));
            self.materials_forget_dropped();
        }
        // Prune stale texture bind groups even while decoded textures stay under budget.
        let frame = self.frame;
        let before = self.bind_groups.len();
        if before > BIND_GROUP_CAP {
            self.bind_groups.retain(|_, &mut (_, used)| used >= frame);
        } else if frame.is_multiple_of(60) {
            self.bind_groups
                .retain(|_, &mut (_, used)| frame.saturating_sub(used) < BIND_GROUP_KEPT_FOR);
        }
        if self.bind_groups.len() != before {
            self.materials.forget_bind_groups();
        }
    }
}
