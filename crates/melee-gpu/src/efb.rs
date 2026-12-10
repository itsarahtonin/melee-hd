// SPDX-License-Identifier: GPL-3.0-or-later

//! EFB render target management, clear tracking, load-op/rect clear dispatch, resize, and
//! color/depth readbacks for [`Renderer`].

use melee_gx::State;

use crate::draw::{Command, GpuVertex};
use crate::pipeline::{MODE_CLEAR, PipelineKey, Vertices};
use crate::{EFB_HEIGHT, EFB_WIDTH, Renderer, bits, copy, gpu_time, lost, tev};

pub(crate) const COLOR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
pub(crate) const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;

/// Synthetic GX state for clearing a fresh EFB before any frame has initialized BP clear
/// registers: `GXSetZMode(GX_TRUE, GX_LEQUAL, GX_TRUE)`, color and alpha updates, farthest depth.
pub fn initial_clear_state() -> State {
    let mut s = State::new();
    // `GXSetZMode(GX_TRUE, GX_LEQUAL, GX_TRUE)`, color and alpha updates, the clear's depth.
    s.bp[0x40] = 0x17;
    s.bp[0x41] = 0x18;
    s.bp[0x51] = 0xFF_FFFF;
    s
}

/// The EFB's 24-bit depth `z` as the reversed depth buffer holds it, as gx.wgsl's `efb_depth`.
pub(crate) fn efb_depth(z: u32) -> f32 {
    let r = 0xFF_FFFFu32.saturating_sub(z);
    if r == 0 {
        return 0.0;
    }
    (r as f32 - if r < 0x80_0000 { 0.5 } else { 1.0 }) / 16_777_216.0
}

/// One value the EFB holds everywhere outside a rectangle drawn in since it was cleared whole.
#[derive(Clone, Copy)]
pub(crate) struct Outside<T> {
    value: T,
    /// The bounds (left, top, right, bottom) of every draw since, if any.
    drawn: Option<[u32; 4]>,
}

impl<T: Copy + PartialEq> Outside<T> {
    pub(crate) fn new(value: T) -> Self {
        Outside { value, drawn: None }
    }

    pub(crate) fn draw(&mut self, [x, y, w, h]: [u32; 4]) {
        if w == 0 || h == 0 {
            return;
        }
        let [l, t, r, b] = self.drawn.unwrap_or([x, y, x + w, y + h]);
        self.drawn = Some([l.min(x), t.min(y), r.max(x + w), b.max(y + h)]);
    }

    /// Whether clearing `rect` to `value` leaves what clearing all of the EFB to it would:
    /// `rect` is all of it, or everything outside it already holds the value.
    pub(crate) fn cleared_whole(&self, [x, y, w, h]: [u32; 4], value: T) -> bool {
        if [x, y, w, h] == [0, 0, EFB_WIDTH, EFB_HEIGHT] {
            return true;
        }
        self.value == value
            && self
                .drawn
                .is_none_or(|[l, t, r, b]| x <= l && y <= t && r <= x + w && b <= y + h)
    }
}

/// What the EFB is known to hold where nothing has drawn since its last clear of all of it, so
/// a clear of only part of it can still be made by clearing all of it. New targets hold zeros.
#[derive(Clone, Copy)]
pub(crate) struct Known {
    /// RGBA.
    pub(crate) color: Outside<[u8; 4]>,
    /// All of the EFB's alpha, while nothing writes alpha: in a format without alpha a clear
    /// keeps it, as the target's alpha channel still holds it.
    pub(crate) alpha: Option<u8>,
    pub(crate) depth: Outside<u32>,
}

impl Known {
    pub(crate) fn new() -> Known {
        Known {
            color: Outside::new([0; 4]),
            alpha: Some(0),
            // New depth targets hold 0.0, which in reversed-Z is `efb_depth(0xFF_FFFF)`.
            depth: Outside::new(0xFF_FFFF),
        }
    }
}

/// A clear of all of the EFB made by the next render pass's load operations: RGBA, and the
/// depth as the EFB holds it (24 bits).
#[derive(Clone, Copy, Default)]
pub(crate) struct PendingClear {
    pub(crate) color: Option<[u8; 4]>,
    pub(crate) depth: Option<u32>,
}

/// The EFB's targets at a scale and width: what a resize makes again.
pub(crate) struct EfbTargets {
    pub(crate) efb: wgpu::Texture,
    pub(crate) efb_view: wgpu::TextureView,
    pub(crate) efb_msaa: Option<wgpu::TextureView>,
    pub(crate) depth_view: wgpu::TextureView,
}

impl EfbTargets {
    pub(crate) fn new(device: &wgpu::Device, scale: u32, width: u32, samples: u32) -> EfbTargets {
        let size = wgpu::Extent3d {
            width,
            height: EFB_HEIGHT * scale,
            depth_or_array_layers: 1,
        };
        let efb = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("efb"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: COLOR_FORMAT,
            // Written directly only by tests (`scaled_copy_tests`).
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let efb_msaa = (samples > 1).then(|| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some("efb, multisampled"),
                    size,
                    mip_level_count: 1,
                    sample_count: samples,
                    dimension: wgpu::TextureDimension::D2,
                    format: COLOR_FORMAT,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                    view_formats: &[],
                })
                .create_view(&Default::default())
        });
        let depth = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("efb depth"),
            size,
            mip_level_count: 1,
            sample_count: samples,
            dimension: wgpu::TextureDimension::D2,
            format: DEPTH_FORMAT,
            // Read by a depth copy (`copy::DepthReader`).
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        EfbTargets {
            efb_view: efb.create_view(&Default::default()),
            efb,
            efb_msaa,
            depth_view: depth.create_view(&Default::default()),
        }
    }
}

impl Renderer {
    /// Clears `rect` of the EFB as a copy with the clear bit does: color, alpha and depth as
    /// their updates are enabled. A target the clear leaves as clearing all of it would is
    /// cleared by the next render pass's load operation instead: in a match every clear, as each
    /// covers what's been drawn and the rest of the EFB holds its values. What's left is drawn as
    /// a rectangle.
    pub(crate) fn clear(&mut self, state: &State, rect: [u32; 4]) {
        let blend = state.bp[0x41];
        let format = bits(state.bp[0x43], 0, 3);
        let mut color = state.bp[0x4F] << 16 | state.bp[0x50] & 0xFFFF;
        // As ARGB from the registers; to RGBA, dropping the precision the format lacks.
        let (a, r, g, b) = (
            color >> 24 & 0xFF,
            color >> 16 & 0xFF,
            color >> 8 & 0xFF,
            color & 0xFF,
        );
        let six = |v: u32| (v & 0xFC) | (v >> 6);
        color = match format {
            1 => six(r) << 24 | six(g) << 16 | six(b) << 8 | six(a),
            _ => r << 24 | g << 16 | b << 8 | a,
        };
        let mut key = PipelineKey {
            blend: None,
            const_alpha: false,
            write_color: bits(blend, 3, 1) != 0,
            write_alpha: bits(blend, 4, 1) != 0 && format == 1,
            depth_compare: Some(7),
            depth_write: bits(state.bp[0x40], 4, 1) != 0,
            early_z: false,
            vertices: Vertices::default(),
        };
        let z = state.bp[0x51] & 0xFF_FFFF;
        let [r, g, b, a] = color.to_be_bytes();
        // A load operation clears all four channels: alpha too, so one that keeps alpha
        // clears it to what all of it holds.
        let whole_color = match (key.write_color, key.write_alpha) {
            (true, true) => Some([r, g, b, a]),
            (true, false) => self.known.alpha.map(|a| [r, g, b, a]),
            _ => None,
        }
        .filter(|&c| self.known.color.cleared_whole(rect, c));
        let whole_depth = key
            .depth_write
            .then_some(z)
            .filter(|&z| self.known.depth.cleared_whole(rect, z));
        #[cfg(test)]
        let (whole_color, whole_depth) = if self.rect_clears {
            (None, None)
        } else {
            (whole_color, whole_depth)
        };
        if whole_color.is_some() || whole_depth.is_some() {
            // What's drawn before the clear is drawn first; clears in a row make one.
            if !self.commands.is_empty() {
                self.flush_unresolved();
            }
            if let Some(c) = whole_color {
                self.pending_clear.color = Some(c);
                self.known.color = Outside::new(c);
                self.known.alpha = Some(c[3]);
                key.write_color = false;
                key.write_alpha = false;
            }
            if let Some(z) = whole_depth {
                self.pending_clear.depth = Some(z);
                self.known.depth = Outside::new(z);
                key.depth_write = false;
            }
        }
        if key.write_color || key.write_alpha || key.depth_write {
            self.push_rect(state, key, rect, [MODE_CLEAR, color, z, 0]);
        }
    }

    fn push_rect(&mut self, state: &State, key: PipelineKey, rect: [u32; 4], mode: [u32; 4]) {
        let [x, y, w, h] = rect;
        if w == 0 || h == 0 {
            return;
        }
        // At the depth the shader writes for it, the clear's own. On NVIDIA (Vulkan and D3D12)
        // with the GPU frames behind, the clear sometimes landed at its rasterized depth instead
        // of the one its shader wrote; at 0.5 that left the depth buffer nearer than the whole
        // scene, and the next frame drew only what doesn't test depth (its background color and
        // the HUD).
        let z = efb_depth(mode[2]);
        let corner = |px: u32, py: u32| {
            let nx = px as f32 / (EFB_WIDTH as f32 / 2.0) - 1.0;
            let ny = 1.0 - py as f32 / (EFB_HEIGHT as f32 / 2.0);
            GpuVertex {
                pos: [nx, ny, z, 1.0],
                ..GpuVertex::zeroed()
            }
        };
        let (a, b, c, d) = (
            corner(x, y),
            corner(x + w, y),
            corner(x + w, y + h),
            corner(x, y + h),
        );
        self.ensure_batch_fits(6 * 6, 6, 1);
        let first = self.indices.len() as u32;
        self.push_in_order(&[a, b, c, a, c, d], 0);
        let u = Self::uniforms_of(state, [1; 8], mode);
        let uniform = self.push_uniforms(&u);
        self.pipeline(key);
        self.bind_group([0; 8]);
        // The uber shader draws it, or where its pipeline isn't made yet a clear's specialized
        // one (the clear reads no register).
        if self.tev.uber(key).is_none() {
            self.tev.collect();
        }
        let tev = if self.tev.uber(key).is_none() && mode[0] == MODE_CLEAR {
            self.tev.request(key, tev::clear_uid(), false, true)
        } else {
            tev::UBER
        };
        self.push_command(Command {
            pipeline: key,
            tev,
            texgens: 0,
            uniform,
            textures: [0; 8],
            first,
            count: 6,
            scissor: rect,
        });
    }

    /// The render pass that draws into the EFB, making the pending clear first. When `resolve` is
    /// true and the EFB is multisampled, resolves into `self.efb_view`; mid-frame splits omit the
    /// resolve until an EFB reader needs single-sample color.
    pub(crate) fn efb_pass<'e>(
        &self,
        encoder: &'e mut wgpu::CommandEncoder,
        clear: PendingClear,
        resolve: bool,
        time: &Option<gpu_time::PassTime>,
    ) -> wgpu::RenderPass<'e> {
        let color = clear.color.map_or(wgpu::LoadOp::Load, |c| {
            let unorm = |v: u8| f64::from(v) / 255.0;
            wgpu::LoadOp::Clear(wgpu::Color {
                r: unorm(c[0]),
                g: unorm(c[1]),
                b: unorm(c[2]),
                a: unorm(c[3]),
            })
        });
        // As gx.wgsl's clear writes it.
        let depth = clear
            .depth
            .map_or(wgpu::LoadOp::Load, |z| wgpu::LoadOp::Clear(efb_depth(z)));
        encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("efb"),
            // With samples, every sample is cleared and the pass resolves into `efb` only when
            // requested (`resolve`).
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: self.efb_msaa.as_ref().unwrap_or(&self.efb_view),
                depth_slice: None,
                resolve_target: if resolve {
                    self.efb_msaa.as_ref().map(|_| &self.efb_view)
                } else {
                    None
                },
                ops: wgpu::Operations {
                    load: color,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &self.depth_view,
                depth_ops: Some(wgpu::Operations {
                    load: depth,
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: gpu_time::writes(time),
            ..Default::default()
        })
    }

    /// The EFB pixel column where the console's column `x` starts.
    pub(crate) fn px_x(&self, x: u32) -> u32 {
        (u64::from(x) * u64::from(self.width) / u64::from(EFB_WIDTH)) as u32
    }

    /// The EFB's color, read back: RGBA rows of 640.
    pub(crate) fn read_efb(&mut self) -> Vec<u8> {
        debug_assert!(
            !self.efb_msaa_dirty,
            "read_efb called with unresolved MSAA EFB"
        );
        let (width, height) = (self.width, EFB_HEIGHT * self.scale);
        // Rows padded to what a copy to a buffer needs (an EFB as wide as 73:60's 584 isn't).
        let row = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let size = u64::from(row * height);
        if self.efb_readback.as_ref().is_none_or(|(s, _)| *s != size) {
            let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("efb readback"),
                size,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            self.efb_readback = Some((size, buffer));
        }
        let buffer = &self.efb_readback.as_ref().unwrap().1;
        let mut encoder = self.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &self.efb,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        self.queue.submit(encoder);
        self.queue.drain();
        let slice = buffer.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        // A lost device reads zeros (`lost`). Downsample directly from the mapped slice when
        // scaled or padded instead of allocating and copying the full scaled image (up to ~32 MiB
        // at 4K) into a temporary Vec.
        let unscaled_exact = self.scale == 1 && self.width == EFB_WIDTH && row == width * 4;
        let out = match lost::wait(&self.device).then(|| slice.get_mapped_range()) {
            Some(Ok(d)) => {
                let out = if unscaled_exact {
                    d.to_vec()
                } else {
                    let s = self.scale as usize;
                    let (w, h) = (EFB_WIDTH as usize, EFB_HEIGHT as usize);
                    let mut out = vec![0u8; w * h * 4];
                    for y in 0..h {
                        for x in 0..w {
                            let px = (self.px_x(x as u32) + self.px_x(x as u32 + 1)) as usize / 2;
                            let at = (y * s + s / 2) * row as usize + px * 4;
                            out[(y * w + x) * 4..][..4].copy_from_slice(&d[at..at + 4]);
                        }
                    }
                    out
                };
                drop(d);
                buffer.unmap();
                Some(out)
            }
            _ => None,
        };
        if let Some(out) = out {
            out
        } else {
            // Drop the cached staging buffer on wait/map failure so a pending or failed mapping
            // can never be reused by a subsequent `copy_texture_to_buffer`.
            self.efb_readback = None;
            vec![0; (EFB_WIDTH * EFB_HEIGHT * 4) as usize]
        }
    }

    /// The EFB's depth, read back as encode.rs takes it for a depth copy: RGBA rows of 640, each
    /// pixel its 24-bit z as (z >> 16, z >> 8 & 0xFF, z & 0xFF, 255), from the scaled block's
    /// middle sample as `read_efb` takes color (the first sample of a multisampled EFB).
    pub(crate) fn read_efb_depth(&mut self) -> Vec<u8> {
        if self.depth_reader.is_none() {
            self.take_copies_ahead();
        }
        let reader = self.depth_reader.get_or_insert_with(|| {
            copy::DepthReader::new(&self.device, self.samples, self.cache.as_ref())
        });
        let texture = reader.read(
            &self.device,
            &self.queue,
            &self.depth_view,
            (self.scale, self.width),
        );
        self.read_texture(&texture, EFB_WIDTH, EFB_HEIGHT)
    }

    /// An RGBA8 texture's pixels, read back.
    pub(crate) fn read_texture(&self, texture: &wgpu::Texture, width: u32, height: u32) -> Vec<u8> {
        const SHRINK_THRESHOLD: u64 = 4 << 20;
        let row = width * 4;
        let padded = row.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let size = u64::from(padded * height);
        let mut cached = self.texture_readback.borrow_mut();
        // Reuse any cached buffer at least `size` bytes so alternating XFB (640x480), depth
        // (640x528), and copy readbacks don't thrash staging allocations, shrinking only if a
        // one-off large readback (> 4 MiB) is more than 4x larger than the current request.
        let needs_alloc = cached.as_ref().is_none_or(|(s, _)| {
            *s < size || (*s > SHRINK_THRESHOLD && *s > size.saturating_mul(4))
        });
        if needs_alloc {
            let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("frame readback"),
                size,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            *cached = Some((size, buffer));
        }
        let buffer = &cached.as_ref().unwrap().1;
        let mut encoder = self.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded),
                    rows_per_image: Some(height),
                },
            },
            texture.size(),
        );
        self.queue.submit(encoder);
        self.queue.drain();
        let slice = buffer.slice(..size);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        // A lost device reads zeros (`lost`). Evict the cached buffer on failure so a pending or
        // broken mapping is never reused by a later readback.
        let Some(Ok(data)) = lost::wait(&self.device).then(|| slice.get_mapped_range()) else {
            *cached = None;
            return vec![0; (row * height) as usize];
        };
        let mut rgba = Vec::with_capacity((row * height) as usize);
        for r in data.chunks(padded as usize) {
            rgba.extend_from_slice(&r[..row as usize]);
        }
        drop(data);
        buffer.unmap();
        rgba
    }

    /// The FIFO player's clear before a log's first frame: all of the EFB.
    pub fn clear_efb(&mut self, state: &State) {
        self.clear(state, [0, 0, EFB_WIDTH, EFB_HEIGHT]);
    }

    /// Makes the EFB `scale` times the console's tall and `width` wide for its 640, between
    /// frames, as [`Renderer::with_device_efb`] would make it: a resized window's. Only what
    /// the EFB's size decides is made again: the EFB, its depth and multisampled targets, and
    /// the bind groups of the copies that read it (to textures and to the XFB, whose frames
    /// are made at each copy's size). Retained EFB-to-texture copies stay resident at their
    /// recorded scale so once-copied textures (such as results-screen fighter portraits or
    /// Pokémon Stadium's jumbotron) continue rendering cleanly across resizes until the game
    /// writes a fresh copy at the new scale. Textures, pipelines (the sample count stays),
    /// samplers and buffers are kept. Clear the new EFB ([`Renderer::clear_efb`]) before
    /// drawing to it.
    pub fn resize_efb(&mut self, scale: u32, width: u32) {
        let (scale, width) = (scale.clamp(1, 8), width.max(1));
        if (scale, width) == (self.scale, self.width) {
            return;
        }
        self.flush_unresolved();
        let t = EfbTargets::new(&self.device, scale, width, self.samples);
        if let Some(c) = &mut self.copier {
            c.set_efb(&self.device, &t.efb_view);
        }
        if let Some(x) = &mut self.gpu_xfb {
            x.set_efb(&t.efb_view);
        }
        (self.efb, self.efb_view, self.efb_msaa, self.depth_view) =
            (t.efb, t.efb_view, t.efb_msaa, t.depth_view);
        self.efb_msaa_dirty = false;
        self.known = Known::new();
        (self.scale, self.width) = (scale, width);
        self.efb_readback = None;
        self.texture_readback.get_mut().take();
    }
}
