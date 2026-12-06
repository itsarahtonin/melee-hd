// SPDX-License-Identifier: GPL-3.0-or-later

//! Copies from the EFB to textures kept on the GPU (copy.wgsl), for the formats Melee copies and
//! samples back as it copied them: its shadows (I4), Fountain of Dreams' reflection and Pokémon
//! Stadium's screens (RGB565) and a few effects (RGB5A3). The texture holds
//! what the texture decoder would make of what the copy encoder writes, so frames come out as
//! from a copy read back and encoded into memory, without waiting on the GPU for it.

use bytemuck::{Pod, Zeroable};
use melee_gx::{Memory, State};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{bits, hash_bytes};

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Params {
    left: u32,
    top: u32,
    half: u32,
    format: u32,
    yuv: u32,
    six: u32,
    pad: [u32; 2],
    /// Texels for each of the copy's in each direction ([`Copier::copy`]'s `factor`).
    factor: u32,
    pad2: [u32; 3],
}

/// A copy to make on the GPU: where it goes and the texture it makes there.
pub(crate) struct Request {
    params: Params,
    pub format: u32,
    /// The texture's size: the copied rectangle, in texels, as the game samples it.
    pub width: u32,
    pub height: u32,
    pub footprint: Footprint,
}

/// The memory a copy from the EFB writes: rows of whole blocks, `stride` apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Footprint {
    pub address: u32,
    pub stride: u32,
    pub row_bytes: u32,
    pub rows: u32,
}

impl Footprint {
    /// Each row's address and length.
    fn rows(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        (0..self.rows).map(|r| (self.address + r * self.stride, self.row_bytes))
    }

    /// The memory from its first byte to past its last.
    pub fn span(&self) -> (u32, u32) {
        if self.rows == 0 || self.row_bytes == 0 {
            return (self.address, self.address);
        }
        let end = self.address + self.rows.saturating_sub(1) * self.stride + self.row_bytes;
        (self.address, end)
    }

    /// Whether the copied block rows are tightly packed in memory, as GX texture sampling expects
    /// (`SETIMAGE` has no stride register). Padded-stride EFB copies must be materialized to RAM
    /// so sampling reads the interleaved memory layout accurately.
    pub fn is_packed(&self) -> bool {
        self.rows <= 1 || self.stride == self.row_bytes
    }

    /// Whether the copied block rows leave no unwritten gaps across [`Self::span`] (tightly
    /// packed or overlapping rows with `stride <= row_bytes`).
    pub fn is_contiguous(&self) -> bool {
        self.rows <= 1 || self.stride <= self.row_bytes
    }

    /// Whether any block row of this copy overlaps `[start, end)` in physical memory (wrapping
    /// both operands modulo `PHYS_SPACE`).
    pub fn overlaps_range(&self, start: u32, end: u32) -> bool {
        if start >= end || self.rows == 0 || self.row_bytes == 0 {
            return false;
        }
        let len = u64::from(end.saturating_sub(start));
        let (s0, e0) = self.span();
        if !crate::phys_ranges_overlap(s0, u64::from(e0.saturating_sub(s0)), start, len) {
            return false;
        }
        if self.is_packed() {
            return true;
        }
        self.rows()
            .any(|(a, rlen)| crate::phys_ranges_overlap(a, u64::from(rlen), start, len))
    }

    /// Whether every block row of this copy lies completely inside `[start, end)` in physical
    /// memory (wrapping modulo `PHYS_SPACE`).
    pub fn covered_by_range(&self, start: u32, end: u32) -> bool {
        if self.rows == 0 || self.row_bytes == 0 {
            return true;
        }
        if start >= end {
            return false;
        }
        let cov_len = u64::from(end - start);
        if cov_len >= crate::PHYS_SPACE {
            return true;
        }
        let cov_segs = crate::phys_segments(start, cov_len);
        let range_covered = |a: u32, len: u64| {
            crate::phys_segments(a, len).into_iter().all(|(a0, a1)| {
                a0 >= a1
                    || cov_segs
                        .into_iter()
                        .any(|(b0, b1)| b0 < b1 && a0 >= b0 && a1 <= b1)
            })
        };
        if self.is_packed() {
            let (s0, e0) = self.span();
            range_covered(s0, u64::from(e0.saturating_sub(s0)))
        } else {
            self.rows()
                .all(|(a, rlen)| range_covered(a, u64::from(rlen)))
        }
    }

    /// Whether any block row of this copy overlaps any block row of `other` (wrapping modulo
    /// `PHYS_SPACE`).
    pub fn overlaps(&self, other: &Footprint) -> bool {
        if self.rows == 0 || self.row_bytes == 0 || other.rows == 0 || other.row_bytes == 0 {
            return false;
        }
        let (s0, e0) = self.span();
        let (s1, e1) = other.span();
        if !crate::phys_ranges_overlap(
            s0,
            u64::from(e0.saturating_sub(s0)),
            s1,
            u64::from(e1.saturating_sub(s1)),
        ) {
            return false;
        }
        if self.is_packed() && other.is_packed() {
            return true;
        }
        if other.is_packed() {
            return self.overlaps_range(s1, e1);
        }
        other
            .rows()
            .any(|(a, len)| self.overlaps_range(a, a.saturating_add(len)))
    }
}

/// Block width and height (log 2) and bytes per block of a copy's texture format, as the
/// encoder lays it out; None for a format copies don't make.
fn blocks(format: u32) -> Option<(u32, u32, u32)> {
    match format {
        0 => Some((3, 3, 32)),
        1 | 2 | 7 | 8 | 9 | 10 => Some((3, 2, 32)),
        3 | 4 | 5 | 11 | 12 => Some((2, 2, 32)),
        6 => Some((2, 2, 64)),
        _ => None,
    }
}

/// The copy's texture format (BP 0x52's), and whether it halves the rectangle.
fn copy_format(value: u32) -> (u32, u32) {
    let tp = bits(value, 3, 4);
    (tp / 2 + (tp & 1) * 8, bits(value, 9, 1))
}

/// Whether encode.rs encodes a copy from an EFB of pixel format `pixel_format` (BP 0x43) to
/// texture `format`, `half` scale or not: color from RGB8 and RGBA6, and depth from Z24 only
/// to Z24X8 (RGBA8's layout) at full scale.
pub(crate) fn encodes(pixel_format: u32, format: u32, half: u32) -> bool {
    match pixel_format {
        0 | 1 => true,
        3 => format == 6 && half == 0,
        _ => false,
    }
}

/// The memory a copy to a texture (BP 0x52 value `value`) writes, as encode.rs lays it out;
/// None for one it doesn't encode.
pub(crate) fn footprint(state: &State, value: u32) -> Option<Footprint> {
    let (format, half) = copy_format(value);
    if !encodes(bits(state.bp[0x43], 0, 3), format, half) {
        return None;
    }
    let (lw, lh, block) = blocks(format)?;
    let wh = state.bp[0x4A];
    let (width, height) = (bits(wh, 0, 10) >> half, bits(wh, 10, 10) >> half);
    Some(Footprint {
        address: (state.bp[0x4B] & 0x00FF_FFFF) << 5,
        stride: bits(state.bp[0x4D], 0, 10) << 5,
        row_bytes: ((width >> lw) + 1) * block,
        rows: (height >> lh) + 1,
    })
}

/// The copy BP 0x52 value `value` asks for, if it is one kept on the GPU.
pub(crate) fn request(state: &State, value: u32) -> Option<Request> {
    let pixel_format = bits(state.bp[0x43], 0, 3);
    let (format, half) = copy_format(value);
    if !matches!(format, 0 | 4 | 5) {
        return None;
    }
    let footprint = footprint(state, value)?;
    let (tl, wh) = (state.bp[0x49], state.bp[0x4A]);
    Some(Request {
        params: Params {
            left: bits(tl, 0, 10),
            top: bits(tl, 10, 10),
            half,
            format,
            yuv: u32::from(bits(value, 15, 1) != 0 && bits(value, 16, 1) != 0),
            six: u32::from(pixel_format == 1),
            pad: [0; 2],
            factor: 1,
            pad2: [0; 3],
        },
        format,
        width: (bits(wh, 0, 10) >> half) + 1,
        height: (bits(wh, 10, 10) >> half) + 1,
        footprint,
    })
}

/// The bytes the encoder would have written for a copy kept on the GPU, from its texels read
/// back (RGBA, `width` by `height`): the texture decoder makes the same texels of them. Texels
/// of its last blocks past the copied rectangle, which the GPU copy doesn't keep, are zero.
pub(crate) fn encode_texels(c: &Copied, texels: &[u8]) -> Vec<(u32, Vec<u8>)> {
    let (lw, lh, block) = blocks(c.format).expect("a format copies make");
    let (bw, bh) = (1u32 << lw, 1u32 << lh);
    let texel = |s: u32, t: u32| -> [u32; 4] {
        if s >= c.width || t >= c.height {
            return [0; 4];
        }
        let i = ((t * c.width + s) * 4) as usize;
        let p = &texels[i..i + 4];
        [p[0], p[1], p[2], p[3]].map(u32::from)
    };
    c.footprint
        .rows()
        .enumerate()
        .map(|(tb, (at, len))| {
            let mut row = vec![0u8; len as usize];
            for (sb, dst) in row.chunks_mut(block as usize).enumerate() {
                for t in 0..bh {
                    for s in 0..bw {
                        let [r, g, b, a] = texel(sb as u32 * bw + s, tb as u32 * bh + t);
                        let i = (t * bw + s) as usize;
                        if c.format == 0 {
                            // I4: what decoded as c4(n) holds n in its top four bits.
                            dst[i / 2] |= if i.is_multiple_of(2) {
                                (r & 0xF0) as u8
                            } else {
                                (r >> 4) as u8
                            };
                        } else if c.format == 4 {
                            // RGB565: what decoded as c5, c6, c5 holds each in its top bits.
                            let v = (r >> 3) << 11 | (g >> 2) << 5 | b >> 3;
                            dst[2 * i..2 * i + 2].copy_from_slice(&(v as u16).to_be_bytes());
                        } else {
                            // RGB5A3: opaque texels decoded with alpha 255, the rest below it.
                            let v = if a == 255 {
                                0x8000 | (r >> 3) << 10 | (g >> 3) << 5 | b >> 3
                            } else {
                                (a >> 5) << 12 | (r >> 4) << 8 | (g >> 4) << 4 | b >> 4
                            };
                            dst[2 * i..2 * i + 2].copy_from_slice(&(v as u16).to_be_bytes());
                        }
                    }
                }
            }
            (at & crate::PHYS_MASK, row)
        })
        .collect()
}

/// Where copies from the EFB went, with each copy's number (counting the copies to textures),
/// a hash of the memory under it as the copy was made, and the memory write generation at which
/// that hash was last confirmed unchanged. The game never sees what a copy writes (the renderer
/// keeps it), so memory that later hashes differently was written over by the game, and on
/// hardware the copy would be gone.
pub(crate) struct Footprints {
    entries: FxHashMap<u32, (Footprint, u64, u64, Option<u64>)>,
    /// Physical-space bounding envelope (`[min_start, max_end)`) over all active entries so
    /// per-draw range checks short-circuit in two comparisons for unrelated textures.
    min_start: u64,
    max_end: u64,
    /// Same-frame verification set used only when `mem.write_generation()` is `None`; generation-
    /// tracked memory compares `verified_gen == write_gen` directly so mid-frame writes are caught.
    checked: FxHashSet<u32>,
    scratch: Vec<u8>,
}

impl Default for Footprints {
    fn default() -> Self {
        Footprints {
            entries: FxHashMap::default(),
            min_start: u64::MAX,
            max_end: 0,
            checked: FxHashSet::default(),
            scratch: Vec::new(),
        }
    }
}

fn hash_footprint(f: &Footprint, mem: &dyn Memory, scratch: &mut Vec<u8>) -> u64 {
    if f.rows == 0 || f.row_bytes == 0 {
        return 0;
    }
    if f.rows == 1 || f.stride == f.row_bytes {
        let start = f.address & crate::PHYS_MASK;
        if let Some(total) = f.rows.checked_mul(f.row_bytes)
            && start
                .checked_add(total)
                .is_some_and(|end| end <= crate::PHYS_MASK + 1)
        {
            let len = total as usize;
            if let Some(bytes) = mem.view(start, len) {
                return hash_bytes(bytes);
            }
            scratch.resize(len, 0);
            mem.read(start, scratch);
            return hash_bytes(scratch);
        }
    }
    let mut h = 0u64;
    for (at, len) in f.rows() {
        let phys = at & crate::PHYS_MASK;
        let len = len as usize;
        let row_hash = match mem.view(phys, len) {
            Some(bytes) => hash_bytes(bytes),
            None => {
                scratch.resize(len, 0);
                mem.read(phys, scratch);
                hash_bytes(scratch)
            }
        };
        h = (h ^ row_hash).rotate_left(7);
    }
    h
}

impl Footprints {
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

    fn recompute_bounds(&mut self) {
        self.min_start = u64::MAX;
        self.max_end = 0;
        for (f, _, _, _) in self.entries.values() {
            let (s, e) = f.span();
            if s < e {
                for (ps, pe) in crate::phys_segments(s, u64::from(e - s)) {
                    if ps < pe {
                        self.min_start = self.min_start.min(ps);
                        self.max_end = self.max_end.max(pe);
                    }
                }
            }
        }
    }

    #[inline]
    fn may_overlap_range(&self, start: u32, end: u32) -> bool {
        if self.entries.is_empty() || start >= end {
            return false;
        }
        crate::phys_segments(start, u64::from(end - start))
            .into_iter()
            .any(|(s, e)| s < e && e > self.min_start && s < self.max_end)
    }

    /// Notes copy number `copy` to `f`, with the memory under it as it stands.
    pub fn record(&mut self, f: Footprint, copy: u64, mem: &dyn Memory) {
        let write_gen = mem.write_generation();
        let hash = hash_footprint(&f, mem, &mut self.scratch);
        self.checked.remove(&f.address);
        let (s, e) = f.span();
        let prev = self.entries.insert(f.address, (f, copy, hash, write_gen));
        match prev.map(|(pf, _, _, _)| pf.span()) {
            Some((ps, pe)) if (ps, pe) == (s, e) => {}
            Some(_) => self.recompute_bounds(),
            None => self.expand_bounds(s, e),
        }
    }

    /// Retires the footprint at `address` if it still belongs to copy number `copy` (used when an
    /// unmaterialized GPU copy ages out so dead destinations do not accumulate).
    pub fn remove_if_copy(&mut self, address: u32, copy: u64) {
        if self.remove_if_copy_deferred(address, copy) {
            self.recompute_bounds();
        }
    }

    /// Like [`Footprints::remove_if_copy`], but defers bounds recomputation so callers inside a
    /// batch `retain` loop can call [`Footprints::finish_removals`] once afterward.
    pub fn remove_if_copy_deferred(&mut self, address: u32, copy: u64) -> bool {
        if self.entries.get(&address).is_some_and(|e| e.1 == copy) {
            self.entries.remove(&address);
            self.checked.remove(&address);
            true
        } else {
            false
        }
    }

    /// Recomputes the physical-range envelope after one or more [`Footprints::remove_if_copy_deferred`]
    /// calls returned `true`.
    pub fn finish_removals(&mut self) {
        self.recompute_bounds();
    }

    /// Forgets the copies that reach into `start..end` (wrapping modulo `PHYS_SPACE`).
    pub fn forget(&mut self, start: u32, end: u32) {
        if !self.may_overlap_range(start, end) {
            return;
        }
        let before = self.entries.len();
        let checked = &mut self.checked;
        self.entries.retain(|addr, (f, _, _, _)| {
            if f.overlaps_range(start, end) {
                checked.remove(addr);
                false
            } else {
                true
            }
        });
        if self.entries.len() != before {
            self.recompute_bounds();
        }
    }

    /// Forgets which copies were found unchanged: the game's memory may have changed since
    /// (between frames; within one, only copies write it).
    pub fn new_frame(&mut self) {
        self.checked.clear();
    }

    /// Whether no copy footprints are currently tracked.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Forgets the copy at `address` if the game has written its memory since, returning its
    /// invalidation.
    #[cfg(test)]
    pub fn take_if_overwritten(&mut self, address: u32, mem: &dyn Memory) -> Option<Gone> {
        let (f, copy, hash, verified_gen) = *self.entries.get(&address)?;
        let write_gen = mem.write_generation();
        if write_gen.is_some() {
            if verified_gen == write_gen {
                return None;
            }
        } else if self.checked.contains(&address) {
            return None;
        }
        if hash_footprint(&f, mem, &mut self.scratch) == hash {
            if let Some(entry) = self.entries.get_mut(&address) {
                entry.3 = write_gen;
            }
            if write_gen.is_none() {
                self.checked.insert(address);
            }
            return None;
        }
        let gone = Gone::of(&f, copy);
        self.entries.remove(&address);
        self.checked.remove(&address);
        self.recompute_bounds();
        Some(gone)
    }

    /// Forgets every tracked copy whose block rows overlap `[start, end)` and whose host memory
    /// changed since it was recorded, returning their invalidations.
    pub fn take_overwritten_in_range(
        &mut self,
        start: u32,
        end: u32,
        mem: &dyn Memory,
    ) -> Vec<Gone> {
        if !self.may_overlap_range(start, end) {
            return Vec::new();
        }
        let write_gen = mem.write_generation();
        let mut gone = Vec::new();
        let mut removed = Vec::new();
        let checked = &mut self.checked;
        let scratch = &mut self.scratch;
        for (&addr, (f, copy, hash, verified_gen)) in &mut self.entries {
            if !f.overlaps_range(start, end) {
                continue;
            }
            if write_gen.is_some() {
                if *verified_gen == write_gen {
                    continue;
                }
            } else if checked.contains(&addr) {
                continue;
            }
            if hash_footprint(f, mem, scratch) == *hash {
                *verified_gen = write_gen;
                if write_gen.is_none() {
                    checked.insert(addr);
                }
            } else {
                removed.push(addr);
                gone.push(Gone::of(f, *copy));
            }
        }
        if !removed.is_empty() {
            for addr in removed {
                self.entries.remove(&addr);
                self.checked.remove(&addr);
            }
            self.recompute_bounds();
        }
        gone
    }

    /// Forgets the copies whose memory the game has written since, returning their invalidations.
    pub fn take_overwritten(&mut self, mem: &dyn Memory) -> Vec<Gone> {
        if self.entries.is_empty() {
            return Vec::new();
        }
        let mut gone = Vec::new();
        let write_gen = mem.write_generation();
        let before = self.entries.len();
        let checked = &mut self.checked;
        let scratch = &mut self.scratch;
        self.entries.retain(|addr, (f, copy, hash, verified_gen)| {
            if write_gen.is_some() {
                if *verified_gen == write_gen {
                    return true;
                }
            } else if checked.contains(addr) {
                return true;
            }
            let same = hash_footprint(f, mem, scratch) == *hash;
            if same {
                *verified_gen = write_gen;
            } else {
                checked.remove(addr);
                gone.push(Gone::of(f, *copy));
            }
            same
        });
        if self.entries.len() != before {
            self.recompute_bounds();
        }
        gone
    }
}

/// Memory region covered by a [`Gone`] invalidation: either a contiguous span
/// (`Sink::forget_memory`) or a copy's exact [`Footprint`] so padded-stride overwrites do not
/// evict unrelated copies sitting in unwritten stride gaps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GoneRegion {
    Span(u32, u32),
    Footprint(Footprint),
}

/// A copy the game has written over: its region, and its number. What copies up to that number
/// left in the region is gone; later copies there have footprints of their own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Gone {
    pub region: GoneRegion,
    pub copy: u64,
}

impl Gone {
    pub(crate) fn of(f: &Footprint, copy: u64) -> Self {
        Gone {
            region: GoneRegion::Footprint(*f),
            copy,
        }
    }

    /// Every copy that left anything in `start..end`: memory that holds other bytes from now
    /// on (`Sink::forget_memory`).
    pub fn all(start: u32, end: u32) -> Self {
        Gone {
            region: GoneRegion::Span(start, end),
            copy: u64::MAX,
        }
    }

    /// Bounding `[start, end)` span of this invalidation (for coarse caches like materials).
    pub fn span(&self) -> (u32, u32) {
        match self.region {
            GoneRegion::Span(start, end) => (start, end),
            GoneRegion::Footprint(f) => f.span(),
        }
    }

    /// Whether this invalidation overlaps `[start, end)` in physical memory (wrapping modulo
    /// `PHYS_SPACE`).
    pub fn overlaps_range(&self, start: u32, end: u32) -> bool {
        if start >= end {
            return false;
        }
        match self.region {
            GoneRegion::Span(s, e) => {
                s < e
                    && crate::phys_ranges_overlap(
                        start,
                        u64::from(end.saturating_sub(start)),
                        s,
                        u64::from(e.saturating_sub(s)),
                    )
            }
            GoneRegion::Footprint(f) => f.overlaps_range(start, end),
        }
    }

    /// Whether this invalidation overlaps any block row of `other`.
    pub fn overlaps_footprint(&self, other: &Footprint) -> bool {
        match self.region {
            GoneRegion::Span(s, e) => other.overlaps_range(s, e),
            GoneRegion::Footprint(f) => f.overlaps(other),
        }
    }

    /// Whether copy number `copy` spanning `start..end` went with it (wrapping modulo
    /// `PHYS_SPACE`).
    pub fn takes(&self, start: u32, end: u32, copy: u64) -> bool {
        copy <= self.copy && self.overlaps_range(start, end)
    }

    /// Whether copy number `copy` with footprint `other` went with it.
    pub fn takes_footprint(&self, other: &Footprint, copy: u64) -> bool {
        copy <= self.copy && self.overlaps_footprint(other)
    }
}

/// A texture a copy made, by the address it copied to.
pub(crate) struct Copied {
    /// The copy's texture at the game's size (1x), created when unscaled or when
    /// `copies_to_memory` needs it; omitted at `scale > 1` otherwise (downsampled from `scaled`
    /// on the rare `materialize` fallback).
    pub id: Option<u32>,
    /// The number of the copy that last wrote it.
    pub copy: u64,
    pub format: u32,
    pub width: u32,
    pub height: u32,
    pub footprint: Footprint,
    /// At a render scale above 1, the same copy at that scale, which draws sample
    /// ([`Copier::copy`]): its texture and the scale.
    pub scaled: Option<(u32, u32)>,
}

pub(crate) struct Copier {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    group: wgpu::BindGroup,
    params: wgpu::Buffer,
    stride: u32,
}

fn copier_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    efb: &wgpu::TextureView,
    params: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("efb copy"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(efb),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: params,
                    offset: 0,
                    size: wgpu::BufferSize::new(std::mem::size_of::<Params>() as u64),
                }),
            },
        ],
    })
}

impl Copier {
    pub fn new(
        device: &wgpu::Device,
        efb: &wgpu::TextureView,
        cache: Option<&wgpu::PipelineCache>,
    ) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("efb copy"),
            source: wgpu::ShaderSource::Wgsl(include_str!("copy.wgsl").into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("efb copy"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: wgpu::BufferSize::new(
                            std::mem::size_of::<Params>() as u64
                        ),
                    },
                    count: None,
                },
            ],
        });
        let align = device.limits().min_uniform_buffer_offset_alignment.max(256);
        let stride = (std::mem::size_of::<Params>() as u32).next_multiple_of(align);
        let params = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("efb copy"),
            size: u64::from(stride) * 2,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let group = copier_group(device, &layout, efb, &params);
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("efb copy"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("efb copy"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Uint,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache,
        });
        Self {
            pipeline,
            layout,
            group,
            params,
            stride,
        }
    }

    /// Copies from `efb` from now on (the EFB made again at another size).
    pub fn set_efb(&mut self, device: &wgpu::Device, efb: &wgpu::TextureView) {
        self.group = copier_group(device, &self.layout, efb, &self.params);
    }

    /// Makes up to two copies (e.g. 1x and scaled) in a single command encoder and submission,
    /// each `factor` texels per copy texel, after everything already submitted.
    pub fn copy(
        &self,
        device: &wgpu::Device,
        queue: &crate::submit::Ordered,
        targets: &[(&wgpu::TextureView, u32, Option<crate::gpu_time::PassTime>)],
        request: &Request,
        (scale, width): (u32, u32),
    ) {
        debug_assert!(targets.len() <= 2);
        if targets.is_empty() {
            return;
        }
        for (i, &(_, factor, _)) in targets.iter().enumerate() {
            let mut params = request.params;
            // The EFB's scale and its width for the console's 640: each texel reads the block of
            // scaled pixels at it.
            params.pad = [scale, width];
            params.factor = factor;
            queue.write_buffer(
                &self.params,
                u64::from(i as u32 * self.stride),
                bytemuck::bytes_of(&params),
            );
        }
        let mut encoder = device.create_command_encoder(&Default::default());
        for (i, (target, _, time)) in targets.iter().enumerate() {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("efb copy"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                timestamp_writes: crate::gpu_time::writes(time),
                ..Default::default()
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.group, &[i as u32 * self.stride]);
            pass.draw(0..3, 0..1);
        }
        queue.submit(encoder);
    }
}

/// Reads the EFB's depth back for a depth copy (depth_copy.wgsl): into a texture of the
/// console's size, each texel a pixel's z as encode.rs takes it.
pub(crate) struct DepthReader {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    params: wgpu::Buffer,
    target: wgpu::Texture,
}

impl DepthReader {
    /// A reader of an EFB's depth with `samples` samples a pixel, made through the driver's
    /// pipeline `cache`, where there is one.
    pub fn new(device: &wgpu::Device, samples: u32, cache: Option<&wgpu::PipelineCache>) -> Self {
        let multisampled = samples > 1;
        // On GL the depth is read as a float texture: naga writes no GLSL for `textureLoad` from
        // a depth texture, and a depth format may be bound as an unfilterable float one, its
        // depth in the first channel.
        let gl = crate::needs::serial(device);
        let source = include_str!("depth_copy.wgsl").replace(
            "var depth: DEPTH;",
            match (multisampled, gl) {
                (true, false) => "var depth: texture_depth_multisampled_2d;",
                (false, false) => "var depth: texture_depth_2d;",
                (true, true) => "var depth: texture_multisampled_2d<f32>;",
                (false, true) => "var depth: texture_2d<f32>;",
            },
        );
        let source = if gl {
            let load = "let d = textureLoad(depth, vec2<i32>(i32(px), i32(py)), 0);";
            assert_eq!(source.matches(load).count(), 1, "depth_copy.wgsl's load");
            source.replace(load, &load.replace(", 0);", ", 0).x;"))
        } else {
            source
        };
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("efb depth copy"),
            source: wgpu::ShaderSource::Wgsl(source.into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("efb depth copy"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: if gl {
                            wgpu::TextureSampleType::Float { filterable: false }
                        } else {
                            wgpu::TextureSampleType::Depth
                        },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let params = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("efb depth copy"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("efb depth copy"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("efb depth copy"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Uint,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache,
        });
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("efb depth copy"),
            size: wgpu::Extent3d {
                width: crate::EFB_WIDTH,
                height: crate::EFB_HEIGHT,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Uint,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        Self {
            pipeline,
            layout,
            params,
            target,
        }
    }

    /// Reads `depth`, the EFB's depth at `(scale, width)`, after everything already submitted;
    /// returns the texture it read into, to read back.
    pub fn read(
        &self,
        device: &wgpu::Device,
        queue: &crate::submit::Ordered,
        depth: &wgpu::TextureView,
        (scale, width): (u32, u32),
    ) -> wgpu::Texture {
        queue.write_buffer(
            &self.params,
            0,
            bytemuck::cast_slice(&[scale, width, 0u32, 0u32]),
        );
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("efb depth copy"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(depth),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: self.params.as_entire_binding(),
                },
            ],
        });
        let view = self.target.create_view(&Default::default());
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("efb depth copy"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &group, &[]);
            pass.draw(0..3, 0..1);
        }
        queue.submit(encoder);
        self.target.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct ZeroMem;
    impl Memory for ZeroMem {
        fn read(&self, _address: u32, dst: &mut [u8]) {
            dst.fill(0);
        }
    }

    #[test]
    fn wrapped_footprint_coverage_and_invalidation() {
        let f = Footprint {
            address: 0x03FF_FF80,
            stride: 0x100,
            row_bytes: 0x100,
            rows: 1,
        };
        assert!(f.covered_by_range(0x03FF_FF00, 0x0400_0100));
        assert!(!f.covered_by_range(0x03FF_FF00, 0x0400_0040));
        assert!(Gone::all(0x0000_0000, 0x0000_0040).takes(0x03FF_FF80, 0x0400_0080, 1));
        assert!(!Gone::all(0x0000_0080, 0x0000_0100).takes(0x03FF_FF80, 0x0400_0080, 1));

        let mut fps = Footprints::default();
        fps.record(f, 1, &ZeroMem);
        fps.forget(0x0000_0000, 0x0000_0040);
        assert!(fps.entries.is_empty());
        assert!(fps.checked.is_empty());

        // Padded footprint whose rows (0x1000..0x1020 and 0x1040..0x1060) are both covered by a
        // wrapping range excluding the padding gap (0x1020..0x1040).
        let padded = Footprint {
            address: 0x1000,
            stride: 0x40,
            row_bytes: 0x20,
            rows: 2,
        };
        assert!(padded.covered_by_range(0x1040, 0x0400_1020));
        assert!(!padded.covered_by_range(0x1040, 0x0400_1010));
    }
}
