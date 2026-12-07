// SPDX-License-Identifier: GPL-3.0-or-later
// Follows Dolphin's software renderer's EncodeXFB and its XFB decoder (GPL-2.0-or-later).

//! Copies to the XFB: the EFB through the copy filter (anti-aliasing and deflicker), gamma, and
//! YUV 4:2:2, then back to RGB as the video interface shows it.

use melee_gx::State;
use rayon::prelude::*;

use crate::{EFB_WIDTH, Frame, bits};

#[derive(Clone, Copy, Default)]
struct Yuv {
    y: u8,
    u: i8,
    v: i8,
}

fn to_yuv(r: u8, g: u8, b: u8) -> Yuv {
    let (r, g, b) = (i32::from(r), i32::from(g), i32::from(b));
    let y = (66 * r + 129 * g + 25 * b) as u16;
    let u = (-38 * r - 74 * g + 112 * b) as i16;
    let v = (112 * r - 94 * g - 18 * b) as i16;
    Yuv {
        y: ((y >> 8) + ((y >> 7) & 1)) as u8,
        u: ((u >> 8) + ((u >> 7) & 1)) as i8,
        v: ((v >> 8) + ((v >> 7) & 1)) as i8,
    }
}

/// Whether an XFB copy of console-space `rect` produces zero output pixels (empty or outside the
/// EFB, or scaled down to zero output rows by `BP 0x4E`). Shared by the CPU and GPU XFB paths so
/// both return an empty `0×0` frame instead of dispatching a degenerate GPU copy.
pub(crate) fn copy_is_empty(state: &State, value: u32, rect: [u32; 4]) -> bool {
    let [left, top, right, bottom] = rect;
    let width = right.saturating_sub(left);
    let height = bottom.saturating_sub(top);
    let out_height = ((height as f32) * y_scale_of(state.bp[0x4E], value)) as u32;
    width == 0 || height == 0 || out_height == 0
}

/// Copies `rect` (left, top, right, bottom) of the EFB, read back as RGBA rows of 640, to the
/// XFB as BP 0x52 value `value` asks, and shows it.
pub(crate) fn copy(state: &State, value: u32, efb: &[u8], rect: [u32; 4]) -> Frame {
    if copy_is_empty(state, value, rect) {
        return Frame::from_rgba(0, 0, Vec::new());
    }
    let [left, top, right, bottom] = rect;
    let format = bits(state.bp[0x43], 0, 3);
    let clamp_top = bits(value, 0, 1) != 0;
    let clamp_bottom = bits(value, 1, 1) != 0;
    let gamma = [1.0f32, 1.7, 2.2, 1.0][bits(value, 7, 2) as usize];
    let gamma_rcp = 1.0 / gamma;
    let lo = state.bp[0x53];
    let hi = state.bp[0x54];
    let w = [
        bits(lo, 0, 6),
        bits(lo, 6, 6),
        bits(lo, 12, 6),
        bits(lo, 18, 6),
        bits(hi, 0, 6),
        bits(hi, 6, 6),
        bits(hi, 12, 6),
    ];
    let (w_prev, w_mid, w_next) = (w[0] + w[1], w[2] + w[3] + w[4], w[5] + w[6]);
    let lut: Vec<u8> = (0..256)
        .map(|c| ((c as f32 / 255.0).powf(gamma_rcp) * 255.0).clamp(0.0, 255.0) as u8)
        .collect();
    let color = |x: u32, y: u32| -> [u32; 3] {
        let at = ((y * EFB_WIDTH + x) * 4) as usize;
        let p = &efb[at..at + 3];
        // Formats without alpha read their color as is; RGBA6's is already six bits a channel.
        let _ = format;
        [u32::from(p[0]), u32::from(p[1]), u32::from(p[2])]
    };
    let width = right.saturating_sub(left);
    let height = bottom.saturating_sub(top);
    let y_scale = y_scale_of(state.bp[0x4E], value);
    let out_height = (((height as f32) * y_scale) as u32).min(8192);
    // A row of YUYV pairs (Y, U or V) per pixel, from the EFB's rows about it.
    let encode = |y: u32, out: &mut [(u8, u8)], scanline: &mut [Yuv]| {
        let y_prev = (y as i32 - 1).max(if clamp_top { top as i32 } else { 0 }) as u32;
        let y_next = (y + 1).min(
            if clamp_bottom {
                bottom
            } else {
                crate::EFB_HEIGHT
            } - 1,
        );
        for (i, x) in (left..right).enumerate() {
            let (p, c, n) = (color(x, y_prev), color(x, y), color(x, y_next));
            let mut rgb = [0u8; 3];
            for k in 0..3 {
                let sum = p[k] * w_prev + c[k] * w_mid + n[k] * w_next;
                rgb[k] = lut[(sum >> 6).min(255) as usize];
            }
            scanline[i + 1] = to_yuv(rgb[0], rgb[1], rgb[2]);
        }
        scanline[0] = scanline[1];
        scanline[width as usize + 1] = scanline[width as usize];
        let mut i = 1usize;
        let mut x = 0usize;
        while x + 1 < width as usize + 1 && i + 1 < scanline.len() {
            let (a, b, c) = (scanline[i - 1], scanline[i], scanline[i + 1]);
            let u = 128i32 + ((i32::from(a.u) + (i32::from(b.u) << 1) + i32::from(c.u)) >> 2);
            let v = 128i32 + ((i32::from(a.v) + (i32::from(b.v) << 1) + i32::from(c.v)) >> 2);
            if x < width as usize {
                out[x] = (b.y.wrapping_add(16), u as u8);
            }
            if x + 1 < width as usize {
                out[x + 1] = (c.y.wrapping_add(16), v as u8);
            }
            i += 2;
            x += 2;
        }
    };
    // Rows are independent: rayon's threads share them.
    let mut yuyv = vec![(0u8, 0u8); (width * height) as usize];
    yuyv.par_chunks_mut(width as usize)
        .enumerate()
        .for_each_init(
            || vec![Yuv::default(); (EFB_WIDTH + 2) as usize],
            |scanline, (r, out)| encode(top + r as u32, out, scanline),
        );
    // Back to RGB as the video interface shows it.
    let decode = |oy: u32, out: &mut [u8]| {
        let sy = ((oy as f32 / y_scale) as u32).min(height - 1);
        let row = (sy * width) as usize;
        let mut x = 0;
        while x < width as usize {
            let (y1, u) = yuyv[row + x];
            let (y2, v) = if x + 1 < width as usize {
                yuyv[row + x + 1]
            } else {
                (y1, 128)
            };
            let (y1, y2) = (i32::from(y1) - 16, i32::from(y2) - 16);
            let (u, v) = (i32::from(u) - 128, i32::from(v) - 128);
            for (k, yy) in [y1, y2]
                .iter()
                .take((width as usize - x).min(2))
                .enumerate()
            {
                let y = *yy as f32;
                let r = ((1.164 * y + 1.596 * v as f32) as i32).clamp(0, 255);
                let g = ((1.164 * y - 0.392 * u as f32 - 0.813 * v as f32) as i32).clamp(0, 255);
                let b = ((1.164 * y + 2.017 * u as f32) as i32).clamp(0, 255);
                out[(x + k) * 4..(x + k) * 4 + 4]
                    .copy_from_slice(&[r as u8, g as u8, b as u8, 255]);
            }
            x += 2;
        }
    };
    let mut rgba = vec![0u8; (width * out_height * 4) as usize];
    rgba.par_chunks_mut(width as usize * 4)
        .enumerate()
        .for_each(|(r, out)| decode(r as u32, out));
    Frame::from_rgba(width, out_height, rgba)
}

/// Decodes GX's Y-scale register (`BP 0x4E`, 9 bits): a zero register is treated as 1.0 (256)
/// so an uninitialized or malformed FIFO cannot divide by zero into `u32::MAX` output rows.
fn y_scale_of(bp4e: u32, value: u32) -> f32 {
    let raw = match bits(bp4e, 0, 9) {
        0 => 256,
        n => n,
    };
    if bits(value, 10, 1) != 0 {
        256.0 / raw as f32
    } else {
        raw as f32 / 256.0
    }
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct EncodeParams {
    left: u32,
    top: u32,
    first_row: u32,
    last_row: u32,
    width: u32,
    w_prev: u32,
    w_mid: u32,
    w_next: u32,
    flags: u32,
    pad: [u32; 3],
    lut: [[u32; 4]; 64],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct DecodeParams {
    width: u32,
    out_height: u32,
    zero_mask: u32,
    pad1: u32,
    y: [[f32; 4]; 64],
    rv: [[f32; 4]; 64],
    gu: [[f32; 4]; 64],
    gv: [[f32; 4]; 64],
    bu: [[f32; 4]; 64],
}

impl DecodeParams {
    /// The products `decode` in `copy` makes, by luma (biased by 16) or chroma (by 128).
    fn new(width: u32, out_height: u32) -> Self {
        let table = |k: f32, bias: i32| {
            let mut t = [[0f32; 4]; 64];
            for i in 0..256 {
                t[i / 4][i % 4] = k * (i as i32 - bias) as f32;
            }
            t
        };
        Self {
            width,
            out_height,
            zero_mask: 0,
            pad1: 0,
            y: table(1.164, 16),
            rv: table(1.596, 128),
            gu: table(0.392, 128),
            gv: table(0.813, 128),
            bu: table(2.017, 128),
        }
    }
}

/// The copy to the XFB's fused compute pipeline and its layouts: made ahead of the first copy
/// ([`crate::Renderer::make_ahead`]), as with nothing cached the worker's driver took 3.6 s.
#[derive(Clone)]
pub(crate) struct Pipelines {
    copy: wgpu::ComputePipeline,
    inputs_layout: wgpu::BindGroupLayout,
    output_layout: wgpu::BindGroupLayout,
}

impl Pipelines {
    /// Made through the driver's pipeline `cache`, where there is one.
    pub(crate) fn new(device: &wgpu::Device, cache: Option<&wgpu::PipelineCache>) -> Pipelines {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("xfb"),
            source: wgpu::ShaderSource::Wgsl(include_str!("xfb.wgsl").into()),
        });
        let inputs_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("xfb inputs"),
            entries: &[
                texture_entry(0, wgpu::TextureSampleType::Float { filterable: false }),
                uniform_entry(1),
                uniform_entry(2),
                storage_entry(3),
            ],
        });
        let output_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("xfb output"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::StorageTexture {
                    access: wgpu::StorageTextureAccess::WriteOnly,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    view_dimension: wgpu::TextureViewDimension::D2,
                },
                count: None,
            }],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("xfb"),
            bind_group_layouts: &[Some(&inputs_layout), Some(&output_layout)],
            immediate_size: 0,
        });
        let copy = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("xfb"),
            layout: Some(&pipeline_layout),
            module: &module,
            entry_point: Some("copy"),
            compilation_options: Default::default(),
            cache,
        });
        Pipelines {
            copy,
            inputs_layout,
            output_layout,
        }
    }

    /// Whether `other` is these (tests).
    #[cfg(test)]
    pub(crate) fn same(&self, other: &Pipelines) -> bool {
        self.copy == other.copy
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct EncodeKey {
    left: u32,
    top: u32,
    first_row: u32,
    last_row: u32,
    width: u32,
    w_prev: u32,
    w_mid: u32,
    w_next: u32,
    gamma: u32,
}

fn gamma_lut(gamma: f32) -> [[u32; 4]; 64] {
    let mut lut = [[0u32; 4]; 64];
    if gamma == 1.0 {
        for c in 0..256 {
            lut[c / 4][c % 4] = u32::from(((c as f32 / 255.0) * 255.0) as u8);
        }
    } else {
        let gamma_rcp = 1.0 / gamma;
        for c in 0..256 {
            lut[c / 4][c % 4] =
                u32::from(((c as f32 / 255.0).powf(gamma_rcp) * 255.0).clamp(0.0, 255.0) as u8);
        }
    }
    lut
}

/// Copies to the XFB on the GPU in a single fused compute pass (xfb.wgsl), leaving the frame in a
/// texture, as `copy` makes it.
pub(crate) struct GpuXfb {
    pub(crate) pipelines: Pipelines,
    efb_view: wgpu::TextureView,
    encode_params: wgpu::Buffer,
    decode_params: wgpu::Buffer,
    /// Row-mapping storage buffer (`out_height` entries) and the key it currently holds.
    rows_buffer: Option<wgpu::Buffer>,
    rows_key: Option<(u32, u32, u32)>,
    /// Cached inputs bind group (`@group(0)`); rebuilt only when `efb_view` or `rows_buffer`
    /// changes.
    inputs_group: Option<wgpu::BindGroup>,
    encode_key: Option<EncodeKey>,
    decode_size: Option<(u32, u32)>,
    /// The frames shown and their cached output bind groups (`@group(1)`), allocated lazily on
    /// demand and reused once no live [`Frame`] still holds a lease on the slot: steady-state
    /// `spawn_synced` uses 2 slots (`last_image` + the next frame), single-frame callers use 1,
    /// and bursty async callers grow as needed then reclaim back to [`SHOWN`].
    shown: Vec<(wgpu::Texture, wgpu::BindGroup, std::sync::Arc<()>)>,
    next_shown: usize,
}

/// Steady-state cap on idle `shown` textures retained for reuse once burst leases drop.
const SHOWN: usize = 2;

/// Compute workgroup dimensions matching `xfb.wgsl` (`@workgroup_size(16, 8, 1)`).
const WORKGROUP_X: u32 = 16;
const WORKGROUP_Y: u32 = 8;

fn uniform_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

fn storage_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only: true },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

fn texture_entry(binding: u32, sample_type: wgpu::TextureSampleType) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Texture {
            sample_type,
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

impl GpuXfb {
    pub fn new(device: &wgpu::Device, efb: &wgpu::TextureView, pipelines: Pipelines) -> Self {
        let buffer = |size: usize| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("xfb"),
                size: size as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let encode_params = buffer(std::mem::size_of::<EncodeParams>());
        let decode_params = buffer(std::mem::size_of::<DecodeParams>());
        Self {
            pipelines,
            efb_view: efb.clone(),
            encode_params,
            decode_params,
            rows_buffer: None,
            rows_key: None,
            inputs_group: None,
            encode_key: None,
            decode_size: None,
            shown: Vec::new(),
            next_shown: 0,
        }
    }

    /// Copies from `efb` from now on (the EFB made again at another size).
    pub fn set_efb(&mut self, efb: &wgpu::TextureView) {
        self.efb_view = efb.clone();
        self.inputs_group = None;
    }

    /// Copies `rect` (left, top, right, bottom) of the EFB to the XFB as BP 0x52 value `value`
    /// asks, after everything already submitted, and returns the frame shown with its size.
    #[allow(clippy::too_many_arguments)]
    pub fn copy(
        &mut self,
        device: &wgpu::Device,
        queue: &crate::submit::Ordered,
        state: &State,
        value: u32,
        rect: [u32; 4],
        (scale, efb_width): (u32, u32),
        time: Option<crate::gpu_time::PassTime>,
    ) -> (wgpu::Texture, std::sync::Arc<()>, u32, u32) {
        // A scaled EFB copies out a scaled frame: the copy's rectangle in scaled pixels, the
        // EFB `scale` times the console's tall and `efb_width` wide for its 640.
        let x = |v: u32| (u64::from(v) * u64::from(efb_width) / u64::from(crate::EFB_WIDTH)) as u32;
        let [left, right] = [x(rect[0]), x(rect[2])];
        let [top, bottom] = [rect[1] * scale, rect[3] * scale];
        let width = right.saturating_sub(left).max(1);
        let height = bottom.saturating_sub(top).max(1);
        let gamma = [1.0f32, 1.7, 2.2, 1.0][bits(value, 7, 2) as usize];
        let (lo, hi) = (state.bp[0x53], state.bp[0x54]);
        let w = [
            bits(lo, 0, 6),
            bits(lo, 6, 6),
            bits(lo, 12, 6),
            bits(lo, 18, 6),
            bits(hi, 0, 6),
            bits(hi, 6, 6),
            bits(hi, 12, 6),
        ];
        let first_row = if bits(value, 0, 1) != 0 { top } else { 0 };
        let last_row = if bits(value, 1, 1) != 0 {
            bottom
        } else {
            crate::EFB_HEIGHT * scale
        }
        .saturating_sub(1);
        let encode_key = EncodeKey {
            left,
            top,
            first_row,
            last_row,
            width,
            w_prev: w[0] + w[1],
            w_mid: w[2] + w[3] + w[4],
            w_next: w[5] + w[6],
            gamma: gamma.to_bits(),
        };
        if self.encode_key != Some(encode_key) {
            let mut flags = 0u32;
            if gamma == 1.0 {
                flags |= 1;
            }
            if encode_key.w_prev == 0 && encode_key.w_next == 0 && encode_key.w_mid == 64 {
                flags |= 2;
            }
            let encode = EncodeParams {
                left: encode_key.left,
                top: encode_key.top,
                first_row: encode_key.first_row,
                last_row: encode_key.last_row,
                width: encode_key.width,
                w_prev: encode_key.w_prev,
                w_mid: encode_key.w_mid,
                w_next: encode_key.w_next,
                flags,
                pad: [0; 3],
                lut: gamma_lut(gamma),
            };
            queue.write_buffer(&self.encode_params, 0, bytemuck::bytes_of(&encode));
            self.encode_key = Some(encode_key);
        }
        let y_scale = y_scale_of(state.bp[0x4E], value);
        let max_dim = device.limits().max_texture_dimension_2d.max(1);
        let out_height = (((height as f32) * y_scale) as u32).clamp(1, max_dim);
        if self.decode_size != Some((width, out_height)) {
            queue.write_buffer(
                &self.decode_params,
                0,
                bytemuck::bytes_of(&DecodeParams::new(width, out_height)),
            );
            self.decode_size = Some((width, out_height));
        }
        let rows_key = (height, out_height, y_scale.to_bits());
        if self.rows_key != Some(rows_key) {
            let rows: Vec<u32> = (0..out_height)
                .map(|oy| ((oy as f32 / y_scale) as u32).min(height - 1))
                .collect();
            let need = (rows.len().max(1) * 4) as u64;
            if self.rows_buffer.as_ref().is_none_or(|b| b.size() < need) {
                self.rows_buffer = Some(device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("xfb rows"),
                    size: need,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }));
                self.inputs_group = None;
            }
            if !rows.is_empty() {
                queue.write_buffer(
                    self.rows_buffer.as_ref().expect("the rows buffer"),
                    0,
                    bytemuck::cast_slice(&rows),
                );
            }
            self.rows_key = Some(rows_key);
        }
        let sized = |t: &wgpu::Texture, w: u32, h: u32| t.width() == w && t.height() == h;
        if !self
            .shown
            .first()
            .is_some_and(|(t, _, _)| sized(t, width, out_height))
        {
            self.shown.clear();
            self.next_shown = 0;
        }
        let output_layout = &self.pipelines.output_layout;
        let make_shown = || {
            let t = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("xfb"),
                size: wgpu::Extent3d {
                    width,
                    height: out_height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::STORAGE_BINDING
                    | wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let v = t.create_view(&Default::default());
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("xfb output"),
                layout: output_layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&v),
                }],
            });
            (t, group, std::sync::Arc::new(()))
        };
        // Always probe existing slots for an unleased slot FIRST before allocating, so single-slot
        // callers allocate 1 texture and `spawn_synced` (`last_image` + next frame) allocates 2
        // instead of eagerly allocating 3.
        let mut slot = if !self.shown.is_empty()
            && let Some(found) = {
                let len = self.shown.len();
                let start = self.next_shown % len;
                (0..len)
                    .map(|off| (start + off) % len)
                    .find(|&idx| std::sync::Arc::strong_count(&self.shown[idx].2) == 1)
            } {
            found
        } else {
            self.shown.push(make_shown());
            self.shown.len() - 1
        };
        // Reclaim OTHER unleased excess slots beyond `SHOWN` once consumers drop burst-retained
        // frames, keeping steady-state VRAM bounded without disturbing the slot we just selected.
        while self.shown.len() > SHOWN {
            if let Some(pos) = self
                .shown
                .iter()
                .enumerate()
                .rposition(|(idx, (_, _, lease))| {
                    idx != slot && std::sync::Arc::strong_count(lease) == 1
                })
            {
                self.shown.remove(pos);
                if pos < slot {
                    slot -= 1;
                }
            } else {
                break;
            }
        }
        self.next_shown = (slot + 1) % self.shown.len();
        let (shown, output_group, lease) = &self.shown[slot];
        let shown = shown.clone();
        let lease = std::sync::Arc::clone(lease);
        let rows_buffer = self.rows_buffer.as_ref().expect("the rows buffer");
        let inputs_group = self.inputs_group.get_or_insert_with(|| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("xfb inputs"),
                layout: &self.pipelines.inputs_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&self.efb_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: self.encode_params.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: self.decode_params.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: rows_buffer.as_entire_binding(),
                    },
                ],
            })
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("xfb"),
                timestamp_writes: crate::gpu_time::compute_writes(&time),
            });
            pass.set_pipeline(&self.pipelines.copy);
            pass.set_bind_group(0, &*inputs_group, &[]);
            pass.set_bind_group(1, output_group, &[]);
            let groups_x = width.div_ceil(2).div_ceil(WORKGROUP_X);
            let groups_y = out_height.div_ceil(WORKGROUP_Y);
            pass.dispatch_workgroups(groups_x, groups_y, 1);
        }
        queue.submit(encoder);
        (shown, lease, width, out_height)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gamma_one_fast_path_matches_powf_for_all_bytes() {
        let fast = gamma_lut(1.0);
        for c in 0..256 {
            let pow = u32::from(((c as f32 / 255.0).powf(1.0) * 255.0).clamp(0.0, 255.0) as u8);
            assert_eq!(
                fast[c / 4][c % 4],
                c as u32,
                "gamma 1.0 must be identity at byte {c}"
            );
            assert_eq!(fast[c / 4][c % 4], pow, "mismatch at byte {c}");
        }
    }

    #[test]
    fn gpu_xfb_reuses_cached_objects_and_updates_on_param_changes() {
        let Some(mut r) = crate::testing::renderer() else {
            return;
        };
        r.xfb_on_gpu = true;
        r.xfb_readback = true;
        // Fill EFB with deterministic non-uniform pattern.
        let (ew, eh) = (crate::EFB_WIDTH, crate::EFB_HEIGHT);
        let mut efb = vec![0u8; (ew * eh * 4) as usize];
        for y in 0..eh {
            for x in 0..ew {
                let i = ((y * ew + x) * 4) as usize;
                efb[i] = ((x * 3 + y * 5) & 0xFF) as u8;
                efb[i + 1] = ((x * 7 + y * 2) & 0xFF) as u8;
                efb[i + 2] = ((x * 11 + y * 13) & 0xFF) as u8;
                efb[i + 3] = 255;
            }
        }
        r.queue.raw().write_texture(
            r.efb.as_image_copy(),
            &efb,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(ew * 4),
                rows_per_image: Some(eh),
            },
            wgpu::Extent3d {
                width: ew,
                height: eh,
                depth_or_array_layers: 1,
            },
        );
        r.make_xfb();

        let make_state = |y_scale_reg: u32| {
            let mut s = State::new();
            // Standard identity copy filter: w_mid = 64 (w[3] = 64? 6-bit max is 63 -> 21+22+21).
            s.bp[0x53] = 21 << 12 | 22 << 18;
            s.bp[0x54] = 21;
            s.bp[0x4E] = y_scale_reg;
            s
        };
        let copy_val = |gamma_bits: u32, y_scale_inv: bool| {
            (1 << 14) | (gamma_bits << 7) | (u32::from(y_scale_inv) << 10) | (0x52 << 24)
        };

        let s1 = make_state(256); // y_scale = 1.0
        let v1 = copy_val(0, false); // gamma = 1.0
        let rect1 = [0, 0, 64, 48];
        let (t1, _, w1, h1) =
            r.gpu_xfb
                .as_mut()
                .unwrap()
                .copy(&r.device, &r.queue, &s1, v1, rect1, (1, ew), None);
        let p1 = r.read_texture(&t1, w1, h1);
        let cpu1 = copy(&s1, v1, &efb, rect1);
        assert_eq!(p1, cpu1.rgba, "first copy must match CPU reference");
        assert_eq!(
            r.gpu_xfb.as_ref().unwrap().shown.len(),
            1,
            "first copy must lazily allocate only 1 shown slot"
        );

        let rows_buf_1 = r.gpu_xfb.as_ref().unwrap().rows_buffer.clone().unwrap();
        let inputs_grp_1 = r.gpu_xfb.as_ref().unwrap().inputs_group.clone().unwrap();

        // Second copy with identical parameters (and prior lease dropped) must reuse rows_buffer,
        // inputs_group, and the single shown slot, and produce bit-identical pixels.
        let (t2, _, w2, h2) =
            r.gpu_xfb
                .as_mut()
                .unwrap()
                .copy(&r.device, &r.queue, &s1, v1, rect1, (1, ew), None);
        let p2 = r.read_texture(&t2, w2, h2);
        assert_eq!(p2, p1, "steady-state copy must be bit-identical");
        assert_eq!(
            r.gpu_xfb.as_ref().unwrap().shown.len(),
            1,
            "unleased single-frame copy must reuse slot 0 without allocating slot 1"
        );
        assert_eq!(t2, t1, "unleased single-frame copy must reuse texture 0");
        assert_eq!(
            r.gpu_xfb.as_ref().unwrap().rows_buffer.as_ref().unwrap(),
            &rows_buf_1,
            "steady-state copy must reuse rows_buffer"
        );
        assert_eq!(
            r.gpu_xfb.as_ref().unwrap().inputs_group.as_ref().unwrap(),
            &inputs_grp_1,
            "steady-state copy must reuse inputs_group"
        );

        // Non-zero vertical deflicker filter weights (`w_prev` and `w_next`) must match CPU bit-for-bit.
        let mut s_deflicker = make_state(256);
        s_deflicker.bp[0x53] = 8 | (8 << 6) | (10 << 12) | (12 << 18);
        s_deflicker.bp[0x54] = 10 | (8 << 6) | (8 << 12);
        let (td, _, wd, hd) = r.gpu_xfb.as_mut().unwrap().copy(
            &r.device,
            &r.queue,
            &s_deflicker,
            v1,
            rect1,
            (1, ew),
            None,
        );
        let pd = r.read_texture(&td, wd, hd);
        let cpud = copy(&s_deflicker, v1, &efb, rect1);
        assert_eq!(pd, cpud.rgba, "deflicker filter must match CPU reference");
        assert_ne!(pd, p1, "deflicker filter must differ from identity filter");

        // Changing gamma must update encode_params and match CPU reference.
        let v_gamma = copy_val(2, false); // gamma = 2.2
        let (tg, _, wg, hg) = r.gpu_xfb.as_mut().unwrap().copy(
            &r.device,
            &r.queue,
            &s1,
            v_gamma,
            rect1,
            (1, ew),
            None,
        );
        let pg = r.read_texture(&tg, wg, hg);
        let cpug = copy(&s1, v_gamma, &efb, rect1);
        assert_eq!(pg, cpug.rgba, "gamma change must match CPU reference");
        assert_ne!(pg, p1, "gamma 2.2 must differ from gamma 1.0");

        // Changing y_scale (2x vertical stretch) must grow rows_buffer, rebuild inputs_group, and
        // match CPU reference.
        let s_stretch = make_state(128); // 256 / 128 = 2.0
        let v_stretch = copy_val(0, true);
        let (ts, _, ws, hs) = r.gpu_xfb.as_mut().unwrap().copy(
            &r.device,
            &r.queue,
            &s_stretch,
            v_stretch,
            rect1,
            (1, ew),
            None,
        );
        assert_eq!((ws, hs), (64, 96));
        let ps = r.read_texture(&ts, ws, hs);
        let cpus = copy(&s_stretch, v_stretch, &efb, rect1);
        assert_eq!(ps, cpus.rgba, "y_scale change must match CPU reference");
        assert_ne!(
            r.gpu_xfb.as_ref().unwrap().rows_buffer.as_ref().unwrap(),
            &rows_buf_1,
            "larger out_height must allocate larger rows_buffer"
        );
        assert_ne!(
            r.gpu_xfb.as_ref().unwrap().inputs_group.as_ref().unwrap(),
            &inputs_grp_1,
            "reallocated rows_buffer must rebuild inputs_group"
        );

        // Changing width & height must update decode_params, reallocate shown, and match CPU reference.
        let rect2 = [8, 4, 88, 68]; // 80x64
        let (t3, _, w3, h3) =
            r.gpu_xfb
                .as_mut()
                .unwrap()
                .copy(&r.device, &r.queue, &s1, v1, rect2, (1, ew), None);
        assert_eq!((w3, h3), (80, 64));
        let p3 = r.read_texture(&t3, w3, h3);
        let cpu3 = copy(&s1, v1, &efb, rect2);
        assert_eq!(p3, cpu3.rgba, "size change must match CPU reference");

        // Odd-width crop with nonzero left must agree between CPU and GPU at the right edge.
        let rect_odd = [9, 4, 72, 52]; // 63x48
        let (to, _, wo, ho) =
            r.gpu_xfb
                .as_mut()
                .unwrap()
                .copy(&r.device, &r.queue, &s1, v1, rect_odd, (1, ew), None);
        assert_eq!((wo, ho), (63, 48));
        let po = r.read_texture(&to, wo, ho);
        let cpuo = copy(&s1, v1, &efb, rect_odd);
        assert_eq!(po, cpuo.rgba, "odd-width nonzero-left crop must match CPU");

        // 1-pixel-wide edge case must also agree bit-for-bit with CPU reference.
        let rect_one = [7, 4, 8, 20]; // 1x16
        let (t_one, _, w_one, h_one) =
            r.gpu_xfb
                .as_mut()
                .unwrap()
                .copy(&r.device, &r.queue, &s1, v1, rect_one, (1, ew), None);
        assert_eq!((w_one, h_one), (1, 16));
        let p_one = r.read_texture(&t_one, w_one, h_one);
        let cpu_one = copy(&s1, v1, &efb, rect_one);
        assert_eq!(p_one, cpu_one.rgba, "1-pixel-wide crop must match CPU");

        // Zero Y-scale register with invert bit set must not divide by zero or explode out_height.
        let s_zero = make_state(0);
        let v_inv = copy_val(0, true);
        let (tz, _, wz, hz) = r.gpu_xfb.as_mut().unwrap().copy(
            &r.device,
            &r.queue,
            &s_zero,
            v_inv,
            rect1,
            (1, ew),
            None,
        );
        assert_eq!((wz, hz), (64, 48));
        let pz = r.read_texture(&tz, wz, hz);
        let cpuz = copy(&s_zero, v_inv, &efb, rect1);
        assert_eq!(pz, cpuz.rgba, "zero Y-scale register must default to 1.0");

        // Empty rectangle on CPU returns an empty frame without underflow or panic.
        let empty = copy(&s1, v1, &efb, [10, 10, 10, 20]);
        assert_eq!((empty.width, empty.height, empty.rgba.len()), (0, 0, 0));

        // Malformed BP 0x4E = 1 with invert bit set (y_scale = 256) clamps output height instead
        // of allocating hundreds of megabytes.
        let s_huge = make_state(1);
        let huge = copy(&s_huge, v_inv, &efb, rect1);
        assert_eq!(huge.width, 64);
        assert_eq!(huge.height, 8192);
        assert_eq!(huge.rgba.len(), (64 * 8192 * 4) as usize);
    }

    #[test]
    fn cpu_and_gpu_xfb_agree_on_empty_and_sub_row_copies() {
        use melee_gx::Sink as _;

        let Some(mut r) = crate::testing::renderer() else {
            return;
        };
        let mem = crate::mesh_tests::Flat(vec![0u8; 0x1000]);
        let copy_val = (1 << 14) | (0x52 << 24);
        let run_case = |r: &mut crate::Renderer, bp49: u32, bp4a: u32, bp4e: u32| {
            let mut s = State::new();
            s.bp[0x49] = bp49;
            s.bp[0x4A] = bp4a;
            s.bp[0x4E] = bp4e;
            s.bp[0x53] = 21 << 12 | 22 << 18;
            s.bp[0x54] = 21;
            r.xfb_on_gpu = false;
            r.copy(&s, copy_val, &mem);
            let cpu = r.take_frames().pop().expect("cpu frame");
            r.xfb_on_gpu = true;
            r.xfb_readback = true;
            r.copy(&s, copy_val, &mem);
            let gpu = r.take_frames().pop().expect("gpu frame");
            (cpu, gpu)
        };

        // 1-row copy with non-inverted BP 0x4E = 1 (y_scale = 1/256 -> out_height = 0).
        let (cpu_sub, gpu_sub) = run_case(&mut r, 0, 15, 1);
        assert_eq!(
            (cpu_sub.width, cpu_sub.height, cpu_sub.rgba.len()),
            (0, 0, 0)
        );
        assert_eq!(
            (gpu_sub.width, gpu_sub.height, gpu_sub.rgba.len()),
            (0, 0, 0)
        );
        assert!(gpu_sub.texture.is_none());

        // Source rectangle fully outside the EFB (left = 640 -> right clamped to 640 -> width = 0).
        let (cpu_oob, gpu_oob) = run_case(&mut r, crate::EFB_WIDTH, (15 << 10) | 15, 256);
        assert_eq!(
            (cpu_oob.width, cpu_oob.height, cpu_oob.rgba.len()),
            (0, 0, 0)
        );
        assert_eq!(
            (gpu_oob.width, gpu_oob.height, gpu_oob.rgba.len()),
            (0, 0, 0)
        );
        assert!(gpu_oob.texture.is_none());

        // Valid 1x16 crop still produces identical non-empty 1x16 frames on both paths.
        let (cpu_ok, gpu_ok) = run_case(&mut r, (4 << 10) | 7, 15 << 10, 256);
        assert_eq!((cpu_ok.width, cpu_ok.height), (1, 16));
        assert_eq!((gpu_ok.width, gpu_ok.height), (1, 16));
        assert!(gpu_ok.texture.is_some());
        assert_eq!(gpu_ok.rgba, cpu_ok.rgba);
    }

    #[test]
    fn four_concurrent_xfb_frames_do_not_alias_and_reclaim_after_drop() {
        let Some(mut r) = crate::testing::renderer() else {
            return;
        };
        r.xfb_on_gpu = true;
        r.xfb_readback = false;
        r.make_xfb();
        let (ew, eh) = (crate::EFB_WIDTH, crate::EFB_HEIGHT);
        let mut s = State::new();
        s.bp[0x53] = 21 << 12 | 22 << 18;
        s.bp[0x54] = 21;
        s.bp[0x4E] = 256;
        let v = (1 << 14) | (0x52 << 24);
        let rect = [0, 0, 32, 32];
        let colors: [[u8; 4]; 4] = [
            [0xE0, 0x20, 0x20, 0xFF],
            [0x20, 0xE0, 0x20, 0xFF],
            [0x20, 0x20, 0xE0, 0xFF],
            [0xE0, 0xE0, 0x20, 0xFF],
        ];
        let mut held = Vec::new();
        for c in colors {
            let efb = c.repeat((ew * eh) as usize);
            r.queue.raw().write_texture(
                r.efb.as_image_copy(),
                &efb,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(ew * 4),
                    rows_per_image: Some(eh),
                },
                wgpu::Extent3d {
                    width: ew,
                    height: eh,
                    depth_or_array_layers: 1,
                },
            );
            let (tex, lease, w, h) =
                r.gpu_xfb
                    .as_mut()
                    .unwrap()
                    .copy(&r.device, &r.queue, &s, v, rect, (1, ew), None);
            held.push((tex, lease, w, h, c));
        }
        r.queue.drain();
        assert_eq!(r.gpu_xfb.as_ref().unwrap().shown.len(), 4);
        for (i, (tex, _, w, h, c)) in held.iter().enumerate() {
            let px = r.read_texture(tex, *w, *h);
            // Center pixel must match frame `i`'s color (allowing minor YUV roundtrip tolerance),
            // proving frame 3 did not overwrite frame 0's texture.
            let mid = (((*h / 2) * *w + (*w / 2)) * 4) as usize;
            for ch in 0..3 {
                assert!(
                    px[mid + ch].abs_diff(c[ch]) <= 4,
                    "frame {i} ch {ch}: got {}, expected ~{}",
                    px[mid + ch],
                    c[ch]
                );
            }
        }
        drop(held);
        let _ = r
            .gpu_xfb
            .as_mut()
            .unwrap()
            .copy(&r.device, &r.queue, &s, v, rect, (1, ew), None);
        assert_eq!(
            r.gpu_xfb.as_ref().unwrap().shown.len(),
            SHOWN,
            "excess XFB slots should shrink back to SHOWN once leases drop"
        );

        // Steady-state `spawn_synced` ping-pong (1 retained `last_image` while rendering the next
        // frame) must stay at exactly 2 slots with zero reallocations.
        let mut last_image = None;
        let synced_textures: Vec<_> = r
            .gpu_xfb
            .as_ref()
            .unwrap()
            .shown
            .iter()
            .map(|(t, _, _)| t.clone())
            .collect();
        assert_eq!(synced_textures.len(), 2);
        for _ in 0..8 {
            let (tex, lease, _, _) =
                r.gpu_xfb
                    .as_mut()
                    .unwrap()
                    .copy(&r.device, &r.queue, &s, v, rect, (1, ew), None);
            assert!(
                synced_textures.contains(&tex),
                "spawn_synced ping-pong reallocated instead of reusing 2 slots"
            );
            last_image = Some((tex, lease));
        }
        assert_eq!(r.gpu_xfb.as_ref().unwrap().shown.len(), 2);
        drop(last_image);

        // A rolling window of 3 live frames (e.g. AHEAD=2 + last_image) must settle at 4 slots
        // and reuse those exact 4 textures across subsequent copies without reallocating.
        let mut rolling = std::collections::VecDeque::new();
        for _ in 0..4 {
            let (tex, lease, _, _) =
                r.gpu_xfb
                    .as_mut()
                    .unwrap()
                    .copy(&r.device, &r.queue, &s, v, rect, (1, ew), None);
            rolling.push_back((tex, lease));
            if rolling.len() > 3 {
                rolling.pop_front();
            }
        }
        assert_eq!(r.gpu_xfb.as_ref().unwrap().shown.len(), 4);
        let initial_textures: Vec<_> = r
            .gpu_xfb
            .as_ref()
            .unwrap()
            .shown
            .iter()
            .map(|(t, _, _)| t.clone())
            .collect();
        for _ in 0..10 {
            let (tex, lease, _, _) =
                r.gpu_xfb
                    .as_mut()
                    .unwrap()
                    .copy(&r.device, &r.queue, &s, v, rect, (1, ew), None);
            assert!(
                initial_textures.contains(&tex),
                "rolling 3-frame hold reallocated an XFB texture instead of reusing the 4th slot"
            );
            rolling.push_back((tex, lease));
            rolling.pop_front();
        }
        assert_eq!(r.gpu_xfb.as_ref().unwrap().shown.len(), 4);
    }

    #[test]
    fn decode_green_matches_legacy_table_for_all_yuv_triples() {
        let d = DecodeParams::new(64, 48);
        let at = |t: &[[f32; 4]; 64], i: usize| t[i >> 2][i & 3];
        for luma in 0..256usize {
            let y = at(&d.y, luma);
            for u in 0..256usize {
                let legacy_gyu =
                    1.164 * (luma as i32 - 16) as f32 - 0.392 * (u as i32 - 128) as f32;
                let gyu = y - at(&d.gu, u);
                assert_eq!(
                    gyu.to_bits(),
                    legacy_gyu.to_bits(),
                    "g_yu bit mismatch at luma={luma}, u={u}"
                );
            }
        }
        // Rounding-sensitive vector: flat RGB (33, 7, 59) must decode green to 6 under CPU order
        // `(y - gu) - gv`, whereas reassociated `y - (gu + gv)` rounds to 7.
        let yuv = to_yuv(33, 7, 59);
        let luma = usize::from(yuv.y.wrapping_add(16));
        let u = usize::from((128i32 + i32::from(yuv.u)) as u8);
        let v = usize::from((128i32 + i32::from(yuv.v)) as u8);
        let y = at(&d.y, luma);
        let gu = at(&d.gu, u);
        let gv = at(&d.gv, v);
        let g_exact = ((y - gu) - gv) as i32;
        let g_reassoc = (y - (gu + gv)) as i32;
        assert_eq!(g_exact, 6);
        assert_eq!(g_reassoc, 7);
    }

    #[test]
    fn gpu_xfb_matches_cpu_across_odd_widths_workgroup_edges_and_identity_filter() {
        let Some(mut r) = crate::testing::renderer() else {
            return;
        };
        r.xfb_on_gpu = true;
        r.xfb_readback = true;
        let (ew, eh) = (crate::EFB_WIDTH, crate::EFB_HEIGHT);
        let mut efb = vec![0u8; (ew * eh * 4) as usize];
        for y in 0..eh {
            for x in 0..ew {
                let i = ((y * ew + x) * 4) as usize;
                efb[i] = ((x * 17 + y * 31) & 0xFF) as u8;
                efb[i + 1] = ((x * 53 + y * 13) & 0xFF) as u8;
                efb[i + 2] = ((x * 7 + y * 89) & 0xFF) as u8;
                efb[i + 3] = 255;
            }
        }
        // Fill a rounding-sensitive flat patch of RGB (33, 7, 59) at rows 26..30 where CPU order
        // `(y - gu) - gv` decodes green to 6, while reassociated `y - (gu + gv)` would decode 7.
        for y in 26..30 {
            for x in 0..32 {
                let i = ((y * ew + x) * 4) as usize;
                efb[i] = 33;
                efb[i + 1] = 7;
                efb[i + 2] = 59;
                efb[i + 3] = 255;
            }
        }
        r.queue.raw().write_texture(
            r.efb.as_image_copy(),
            &efb,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(ew * 4),
                rows_per_image: Some(eh),
            },
            wgpu::Extent3d {
                width: ew,
                height: eh,
                depth_or_array_layers: 1,
            },
        );
        r.make_xfb();

        // Identity filter (w_prev=0, w_mid=64, w_next=0): w[2]=22, w[3]=22, w[4]=20.
        let mut s_ident = State::new();
        s_ident.bp[0x53] = (22 << 12) | (22 << 18);
        s_ident.bp[0x54] = 20;
        s_ident.bp[0x4E] = 256;
        let v_ident = (1 << 14) | (0x52 << 24);
        let v_gamma = (1 << 14) | (1 << 7) | (0x52 << 24); // gamma 1.7

        // Exercise width 1, odd width across 2 workgroups (63), odd width across 3 workgroups (73),
        // and the rounding-sensitive (33, 7, 59) patch (asserting green == 6, not reassociated 7).
        for rect in [
            [0, 0, 1, 9],
            [3, 2, 66, 19],
            [5, 4, 78, 25],
            [0, 26, 32, 30],
        ] {
            for (label, v) in [("gamma=1.0", v_ident), ("gamma=1.7", v_gamma)] {
                let (t, _, w, h) = r.gpu_xfb.as_mut().unwrap().copy(
                    &r.device,
                    &r.queue,
                    &s_ident,
                    v,
                    rect,
                    (1, ew),
                    None,
                );
                let got = r.read_texture(&t, w, h);
                let expected = copy(&s_ident, v, &efb, rect);
                assert_eq!(
                    got, expected.rgba,
                    "GPU XFB mismatch for rect={rect:?} ({label})"
                );
                if rect == [0, 26, 32, 30] && label == "gamma=1.0" {
                    assert_eq!(
                        got[1], 6,
                        "rounding-sensitive green must decode to 6 (not reassociated 7)"
                    );
                }
            }
        }
    }
}
