// SPDX-License-Identifier: GPL-3.0-or-later

//! The present's filters, the player's Supersampling, Sharpening and Screen filter (all off by
//! default: they change the picture from the console's). Supersampling draws the EFB at the
//! internal scale times its factor (the player's choice of scale) and filters the frame down
//! here, averaging the texels under each pixel, where the plain blit's bilinear sample would
//! skip them. Sharpening draws the picture at the target's size first (filtered down, or scaled
//! as the blit scales it), then sharpens it into the target, adapting to its local contrast
//! (post.wgsl). With all of them off the player blits as it always did and none of this runs.
//!
//! The screen filter comes last (task 18 of docs/milestone-7.md): the built-in CRT filter
//! (`fs_crt`) or a RetroArch preset ([`crate::preset`]). With one on, the filters before it
//! leave the picture at the internal resolution (the frame filtered down by supersampling's
//! factor, then sharpened texel for texel), which the screen filter takes to the target: a
//! preset sees the frame as the game draws it at the player's scale, as RetroArch's cores hand
//! theirs over. A preset still loading, or one that failed, draws nothing: the picture is the
//! one the other filters make without it.

use std::path::PathBuf;

use crate::gpu_time::{self, GpuTimer, PassTime, Stage};
use crate::preset::{self, Preset};

/// The screen filter, the present's last pass.
#[derive(Clone, PartialEq, Debug, Default)]
pub enum Screen {
    #[default]
    None,
    /// The built-in CRT filter: scanlines and an aperture grille.
    Crt,
    /// A RetroArch preset (`.slangp`) by its path.
    Preset(PathBuf),
    /// The built-in crt-royale ([`crate::royale`]), its files unpacked into this folder.
    Royale(PathBuf),
}

impl Screen {
    /// The preset it draws through, if it's one.
    pub fn preset(&self) -> Option<preset::Source> {
        match self {
            Screen::Preset(path) => Some(preset::Source::File(path.clone())),
            Screen::Royale(dir) => Some(preset::Source::Royale(dir.clone())),
            Screen::None | Screen::Crt => None,
        }
    }
}

/// The present's filters.
#[derive(Clone, PartialEq, Debug)]
pub struct Filters {
    /// Supersampling's factor per side: 1 (off), 2 or 4. The EFB is drawn this many times
    /// larger by the player; here it only decides the filter down.
    pub supersampling: u32,
    /// Sharpening's strength in percent, when on.
    pub sharpening: Option<u32>,
    pub screen: Screen,
}

impl Filters {
    pub const OFF: Filters = Filters {
        supersampling: 1,
        sharpening: None,
        screen: Screen::None,
    };

    /// Supersampling's choices.
    pub const SUPERSAMPLING: [u32; 3] = [1, 2, 4];

    /// Whether the present is the plain blit.
    pub fn is_off(&self) -> bool {
        self.supersampling <= 1 && self.sharpening.is_none() && self.screen == Screen::None
    }
}

/// The console's lines, which the CRT filter draws as its scanlines.
pub const CONSOLE_LINES: f32 = 480.0;

/// The intermediate picture's format, which sharpening reads.
const MID_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// Cached intermediate texture with its view and per-param-slot bind groups.
struct MidTexture {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    groups: [Option<wgpu::BindGroup>; 3],
}

impl MidTexture {
    fn new(device: &wgpu::Device, (w, h): (u32, u32)) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("post picture"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: MID_FORMAT,
            // A preset copies its input for its history.
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        Self {
            texture,
            view,
            groups: [None, None, None],
        }
    }

    fn bind_group(
        &mut self,
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        sampler: &wgpu::Sampler,
        params: &wgpu::Buffer,
        slot: usize,
    ) -> wgpu::BindGroup {
        self.groups[slot]
            .get_or_insert_with(|| make_bind_group(device, layout, sampler, &self.view, params))
            .clone()
    }
}

/// The filters' pipelines for one target format, and the pictures between them.
pub struct Post {
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    /// The passes' parameters: the filters without a screen filter use the first; with one,
    /// the filter down, sharpening and the screen filter each their own, as one encoder holds
    /// them all.
    params: [wgpu::Buffer; 3],
    /// Last bit pattern written to each `params` buffer, to skip redundant uploads.
    param_values: [Option<[u32; 8]>; 3],
    format: wgpu::TextureFormat,
    /// Filtered down into the target, and into the intermediate picture.
    down: wgpu::RenderPipeline,
    down_mid: wgpu::RenderPipeline,
    /// Scaled as the blit scales into the target and into the intermediate picture.
    plain: wgpu::RenderPipeline,
    plain_mid: wgpu::RenderPipeline,
    sharpen: wgpu::RenderPipeline,
    sharpen_mid: wgpu::RenderPipeline,
    crt: wgpu::RenderPipeline,
    copy: wgpu::RenderPipeline,
    clear_mid: wgpu::RenderPipeline,
    mid: Option<MidTexture>,
    /// With a screen filter: the picture filtered down, sharpened, and drawn by the preset.
    screen_mids: [Option<MidTexture>; 3],
    /// Cached `(frame texture, params slot, bind group)` entries for the caller's frame ring.
    frame_groups: Vec<(wgpu::Texture, usize, wgpu::BindGroup)>,
    preset: Preset,
    /// Set when a ready preset had to fall back to unfiltered for one frame because an abandoned
    /// background loader still held the error-scope lock, so the caller schedules another redraw.
    preset_deferred: Option<std::time::Instant>,
}

/// A cached intermediate texture in `slot` `w` by `h`, made anew when its size changes.
fn mid_texture<'a>(
    slot: &'a mut Option<MidTexture>,
    device: &wgpu::Device,
    (w, h): (u32, u32),
) -> &'a mut MidTexture {
    let reuse = slot
        .as_ref()
        .is_some_and(|m| (m.texture.width(), m.texture.height()) == (w, h));
    if !reuse {
        *slot = Some(MidTexture::new(device, (w, h)));
    }
    slot.as_mut().expect("the picture")
}

fn make_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    tview: &wgpu::TextureView,
    params: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("post"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(tview),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: params.as_entire_binding(),
            },
        ],
    })
}

impl Post {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Post {
        Self::with_cache(device, format, None)
    }

    pub fn with_cache(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        cache: Option<&wgpu::PipelineCache>,
    ) -> Post {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("post"),
            source: wgpu::ShaderSource::Wgsl(include_str!("post.wgsl").into()),
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("post"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty,
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("post"),
            entries: &[
                entry(
                    0,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
                entry(
                    1,
                    wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                ),
                entry(
                    2,
                    wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                ),
            ],
        });
        let params = || {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("post"),
                size: 32,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("post"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = |entry: &str, format: wgpu::TextureFormat| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(entry),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache,
            })
        };
        let empty_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("post clear"),
            bind_group_layouts: &[],
            immediate_size: 0,
        });
        let clear_mid = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("fs_black"),
            layout: Some(&empty_layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_black"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: MID_FORMAT,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache,
        });
        Post {
            down: pipeline("fs_down", format),
            down_mid: pipeline("fs_down", MID_FORMAT),
            plain: pipeline("fs_plain", format),
            plain_mid: pipeline("fs_plain", MID_FORMAT),
            sharpen: pipeline("fs_sharpen", format),
            sharpen_mid: pipeline("fs_sharpen", MID_FORMAT),
            crt: pipeline("fs_crt", format),
            copy: pipeline("fs_copy", format),
            clear_mid,
            layout,
            sampler,
            params: [params(), params(), params()],
            param_values: [None, None, None],
            format,
            mid: None,
            screen_mids: [None, None, None],
            frame_groups: Vec::new(),
            preset: Preset::default(),
            preset_deferred: None,
        }
    }

    /// The preset the filters last asked for: loading, ready, or why it can't draw.
    pub fn preset_state(&mut self) -> preset::State {
        self.preset.state()
    }

    /// Since when the preset the filters last asked for has been loading, while it is.
    pub fn preset_loading_since(&mut self) -> Option<std::time::Instant> {
        self.preset.loading_since()
    }

    /// Non-polling snapshot of the preset state and loading timer as last observed when drawing,
    /// keeping the loading timer active if a ready preset fell back for one frame so paused
    /// windows still schedule a redraw to present it.
    pub fn preset_status(&self) -> (preset::State, Option<std::time::Instant>) {
        let (state, since) = self.preset.status_now();
        (state, since.or(self.preset_deferred))
    }

    /// Waits for the preset asked for to load (for frames drawn to look at, not the player's).
    pub fn wait_for_preset(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, f: &Filters) {
        self.want(device, queue, f);
        self.preset.wait();
    }

    /// Drops the preset and releases cached intermediate textures and frame bind groups when
    /// the filters no longer pass through here.
    pub fn forget_preset(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        self.preset.want(None, device, queue);
        self.preset_deferred = None;
        self.release_unused(&Filters::OFF);
    }

    /// Releases cached intermediate textures and frame bind groups that `filters` does not use.
    pub fn release_unused(&mut self, filters: &Filters) {
        self.release_unused_for(filters, true);
    }

    fn release_unused_for(&mut self, filters: &Filters, allow_preset: bool) {
        if filters.is_off() {
            self.mid = None;
            self.screen_mids = [None, None, None];
            self.frame_groups.clear();
            return;
        }
        match filters.screen {
            Screen::None => {
                self.screen_mids = [None, None, None];
                if filters.sharpening.is_none() {
                    self.mid = None;
                }
            }
            Screen::Crt => {
                self.mid = None;
                if filters.supersampling <= 1 {
                    self.screen_mids[0] = None;
                }
                if filters.sharpening.is_none() {
                    self.screen_mids[1] = None;
                }
                self.screen_mids[2] = None;
            }
            Screen::Preset(_) | Screen::Royale(_) => {
                if self.preset.is_ready() {
                    if allow_preset || filters.sharpening.is_none() {
                        self.mid = None;
                    }
                    if filters.sharpening.is_none() {
                        self.screen_mids[1] = None;
                    }
                } else {
                    self.screen_mids = [None, None, None];
                    if filters.sharpening.is_none() {
                        self.mid = None;
                    }
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn cached_state(&self) -> (bool, [bool; 3], usize) {
        (
            self.mid.is_some(),
            self.screen_mids.each_ref().map(Option::is_some),
            self.frame_groups.len(),
        )
    }

    #[cfg(test)]
    pub(crate) fn cached_frame_textures(&self) -> Vec<wgpu::Texture> {
        self.frame_groups
            .iter()
            .map(|(t, _, _)| t.clone())
            .collect()
    }

    fn want(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, filters: &Filters) {
        if self.preset.matches_screen(&filters.screen) {
            return;
        }
        self.preset
            .want(filters.screen.preset().as_ref(), device, queue);
    }

    /// Draws `frame` into `view` at `rect` through `filters` and submits it, as
    /// [`Post::draw_into`] does; a GPU error the preset causes drops the preset, which reports it
    /// ([`Post::preset_state`]), rather than reaching the device.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: &wgpu::Texture,
        view: &wgpu::TextureView,
        rect: [f32; 4],
        filters: &Filters,
        timer: Option<&GpuTimer>,
    ) {
        let mut encoder = device.create_command_encoder(&Default::default());
        if self.draw_into_inner(
            device,
            queue,
            &mut encoder,
            frame,
            view,
            rect,
            filters,
            timer,
        ) {
            let _g = crate::lost::guard(crate::lost::Op::QueueSubmit);
            queue.submit([encoder.finish()]);
        }
    }

    /// Draws `frame` into `view` at `rect` through `filters` into `encoder`, without submitting
    /// it, so a caller can combine post-processing with overlays and [`GpuTimer::end_frame_into`]
    /// in a single submission. When a RetroArch preset is ready, encodes and submits its passes in
    /// a dedicated command encoder inside a validation error scope so deferred preset GPU errors
    /// drop the preset and fall back into `encoder` instead of failing the device.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_into(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        frame: &wgpu::Texture,
        view: &wgpu::TextureView,
        rect: [f32; 4],
        filters: &Filters,
        timer: Option<&GpuTimer>,
    ) {
        let _ = self.draw_into_inner(device, queue, encoder, frame, view, rect, filters, timer);
    }

    /// Encodes `frame` into `encoder`, or submits a ready preset in its own validation-scoped
    /// encoder. Returns `true` when passes were encoded into `encoder`.
    #[allow(clippy::too_many_arguments)]
    fn draw_into_inner(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        frame: &wgpu::Texture,
        view: &wgpu::TextureView,
        rect: [f32; 4],
        filters: &Filters,
        timer: Option<&GpuTimer>,
    ) -> bool {
        self.preset_deferred = None;
        self.want(device, queue, filters);
        self.preset.poll_now();
        let preset_ready = matches!(filters.screen, Screen::Preset(_) | Screen::Royale(_))
            && self.preset.is_ready();
        if preset_ready {
            // Only draw a preset when we can hold both Validation and OutOfMemory error scopes so
            // preset GPU or allocation errors never reach the device's uncaptured panic handler.
            // If an abandoned background loader still holds the scope lock, fall back safely to
            // the non-preset path for this frame instead of drawing the preset unchecked.
            if let Some(scope_guard) = preset::try_lock_error_scope() {
                let val_scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
                let oom_scope = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
                let mut preset_encoder = device.create_command_encoder(&Default::default());
                self.encode_inner(
                    device,
                    queue,
                    &mut preset_encoder,
                    frame,
                    view,
                    rect,
                    filters,
                    timer,
                    false,
                    true,
                );
                {
                    let _g = crate::lost::guard(crate::lost::Op::QueueSubmit);
                    queue.submit([preset_encoder.finish()]);
                }
                let oom_err = pollster::block_on(oom_scope.pop());
                let val_err = pollster::block_on(val_scope.pop());
                drop(scope_guard);
                if let Some(e) = val_err.or(oom_err) {
                    self.preset.failed(e.to_string());
                    self.encode_inner(
                        device, queue, encoder, frame, view, rect, filters, timer, false, false,
                    );
                    return true;
                }
                return false;
            }
            self.preset_deferred = Some(std::time::Instant::now());
            self.encode_inner(
                device, queue, encoder, frame, view, rect, filters, timer, false, false,
            );
            return true;
        }
        self.encode_inner(
            device, queue, encoder, frame, view, rect, filters, timer, false, true,
        );
        true
    }

    /// Encodes `frame` drawn into `view` (`w` by `h`, cleared to black around it) at `rect`
    /// (left, top, width and height) through `filters`, each pass timed as the present's (a
    /// preset's passes as one, with its copy into place).
    #[allow(clippy::too_many_arguments)]
    pub fn encode(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        frame: &wgpu::Texture,
        view: &wgpu::TextureView,
        rect: [f32; 4],
        filters: &Filters,
        timer: Option<&GpuTimer>,
    ) {
        self.encode_inner(
            device, queue, encoder, frame, view, rect, filters, timer, true, true,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_inner(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        frame: &wgpu::Texture,
        view: &wgpu::TextureView,
        rect: [f32; 4],
        filters: &Filters,
        timer: Option<&GpuTimer>,
        poll_preset: bool,
        allow_preset: bool,
    ) {
        if poll_preset {
            self.want(device, queue, filters);
        }
        self.release_unused_for(filters, allow_preset);
        let use_screen = filters.screen != Screen::None
            && (allow_preset || !matches!(filters.screen, Screen::Preset(_) | Screen::Royale(_)));
        if use_screen
            && self.encode_screen(
                device,
                queue,
                encoder,
                frame,
                view,
                rect,
                filters,
                timer,
                poll_preset,
            )
        {
            return;
        }
        let (fw, fh) = (frame.width() as f32, frame.height() as f32);
        let target_size = (view.texture().width(), view.texture().height());
        let (present_rect, mid_size) = if filters.sharpening.is_some() {
            let Some(snapped) = sharpen_rect(rect, target_size) else {
                clear_view(encoder, view);
                return;
            };
            snapped
        } else {
            (
                rect,
                (
                    rect[2].round().max(1.0) as u32,
                    rect[3].round().max(1.0) as u32,
                ),
            )
        };
        let [x, y, vw, vh] = present_rect;
        let span = if filters.sharpening.is_some() {
            [fw / mid_size.0 as f32, fh / mid_size.1 as f32]
        } else {
            [fw / vw.max(1.0), fh / vh.max(1.0)]
        };
        let sharpness = filters.sharpening.unwrap_or(0).min(100) as f32 / 100.0;
        self.set_params(queue, 0, span, [x, y], [vw, vh], sharpness);
        let frame_group = self.frame_bind_group(device, frame, 0);
        let pass_time = || timer.and_then(|t| t.pass(Stage::Present));
        let downscale = span[0] > 1.0 + 1e-4 || span[1] > 1.0 + 1e-4;
        let (pipeline, source) = if filters.sharpening.is_some() {
            let mid = mid_texture(&mut self.mid, device, mid_size);
            let time = pass_time();
            let pipeline = if downscale {
                &self.down_mid
            } else {
                &self.plain_mid
            };
            pass_into(
                encoder,
                &mid.view,
                None,
                pipeline,
                &frame_group,
                gpu_time::writes(&time),
            );
            let mid_group = mid.bind_group(device, &self.layout, &self.sampler, &self.params[0], 0);
            (&self.sharpen, mid_group)
        } else if downscale {
            (&self.down, frame_group)
        } else {
            (&self.plain, frame_group)
        };
        let time = pass_time();
        pass_into(
            encoder,
            view,
            Some(present_rect),
            pipeline,
            &source,
            gpu_time::writes(&time),
        );
    }

    /// The screen filter's passes: whether they drew (not while a preset loads, or after one
    /// failed).
    #[allow(clippy::too_many_arguments)]
    fn encode_screen(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        frame: &wgpu::Texture,
        view: &wgpu::TextureView,
        rect: [f32; 4],
        filters: &Filters,
        timer: Option<&GpuTimer>,
        poll_preset: bool,
    ) -> bool {
        let preset = matches!(filters.screen, Screen::Preset(_) | Screen::Royale(_));
        let preset_rect = if preset {
            let ready = if poll_preset {
                self.preset.state() == preset::State::Ready
            } else {
                self.preset.is_ready()
            };
            if !ready {
                return false;
            }
            let target_size = (view.texture().width(), view.texture().height());
            let Some(snapped) = sharpen_rect(rect, target_size) else {
                clear_view(encoder, view);
                return true;
            };
            Some(snapped)
        } else {
            None
        };
        let pass_time = || timer.and_then(|t| t.pass(Stage::Present));
        let ss = filters.supersampling.max(1);
        let size = ((frame.width() / ss).max(1), (frame.height() / ss).max(1));
        let whole = [size.0 as f32, size.1 as f32];
        // Track which texture currently holds the screen filter's input: None = incoming `frame`,
        // Some(idx) = `self.screen_mids[idx]`.
        let mut source_mid: Option<usize> = None;
        if ss > 1 || (preset && !frame.usage().contains(wgpu::TextureUsages::COPY_SRC)) {
            let span = [
                frame.width() as f32 / whole[0],
                frame.height() as f32 / whole[1],
            ];
            self.set_params(queue, 0, span, [0.0; 2], whole, 0.0);
            let group = self.frame_bind_group(device, frame, 0);
            let out = mid_texture(&mut self.screen_mids[0], device, size);
            let pipeline = if ss > 1 {
                &self.down_mid
            } else {
                &self.plain_mid
            };
            let time = pass_time();
            pass_into(
                encoder,
                &out.view,
                None,
                pipeline,
                &group,
                gpu_time::writes(&time),
            );
            source_mid = Some(0);
        } else {
            self.screen_mids[0] = None;
        }
        if let Some(strength) = filters.sharpening {
            let sharpness = strength.min(100) as f32 / 100.0;
            self.set_params(queue, 1, [1.0; 2], [0.0; 2], whole, sharpness);
            let group = match source_mid {
                Some(idx) => self.screen_mids[idx]
                    .as_mut()
                    .expect("source mid")
                    .bind_group(device, &self.layout, &self.sampler, &self.params[1], 1),
                None => self.frame_bind_group(device, frame, 1),
            };
            let out = mid_texture(&mut self.screen_mids[1], device, size);
            let time = pass_time();
            pass_into(
                encoder,
                &out.view,
                None,
                &self.sharpen_mid,
                &group,
                gpu_time::writes(&time),
            );
            source_mid = Some(1);
        }
        let [x, y, vw, vh] = rect;
        if let Some(([x, y, _, _], (w, h))) = preset_rect {
            // Drawn at the picture's whole size into a picture of its own, then copied into
            // place: a preset sizes its passes and its last pass's pixels by its output's size.
            let source_tex = match source_mid {
                Some(idx) => self.screen_mids[idx]
                    .as_ref()
                    .expect("source mid")
                    .texture
                    .clone(),
                None => frame.clone(),
            };
            let out_view = mid_texture(&mut self.screen_mids[2], device, (w, h))
                .view
                .clone();
            // The preset's passes are timed with the copy into place as one: the time starts
            // in a pass that clears its picture (which its last pass clears again).
            let time = pass_time();
            clear_pass(
                encoder,
                &out_view,
                &self.clear_mid,
                time.as_ref().map(PassTime::begin_writes),
            );
            if !self
                .preset
                .draw(encoder, &source_tex, &out_view, MID_FORMAT, w, h)
            {
                clear_pass(
                    encoder,
                    &out_view,
                    &self.clear_mid,
                    time.as_ref().map(PassTime::end_writes),
                );
                return false;
            }
            self.set_params(queue, 2, [1.0; 2], [x, y], [w as f32, h as f32], 0.0);
            let group = self.screen_mids[2]
                .as_mut()
                .expect("preset mid")
                .bind_group(device, &self.layout, &self.sampler, &self.params[2], 2);
            let rect = [x, y, w as f32, h as f32];
            let end = time.as_ref().map(PassTime::end_writes);
            pass_into(encoder, view, Some(rect), &self.copy, &group, end);
        } else {
            self.set_params(queue, 2, [1.0; 2], [x, y], [vw, vh], 0.0);
            let group = match source_mid {
                Some(idx) => self.screen_mids[idx]
                    .as_mut()
                    .expect("source mid")
                    .bind_group(device, &self.layout, &self.sampler, &self.params[2], 2),
                None => self.frame_bind_group(device, frame, 2),
            };
            let time = pass_time();
            let writes = gpu_time::writes(&time);
            pass_into(encoder, view, Some(rect), &self.crt, &group, writes);
        }
        true
    }

    /// Parameters `i` (post.wgsl's `Params`), uploaded only when changed.
    fn set_params(
        &mut self,
        queue: &wgpu::Queue,
        i: usize,
        span: [f32; 2],
        origin: [f32; 2],
        size: [f32; 2],
        sharpness: f32,
    ) {
        let params: [f32; 8] = [
            span[0],
            span[1],
            origin[0],
            origin[1],
            size[0],
            size[1],
            sharpness,
            CONSOLE_LINES,
        ];
        let bits: [u32; 8] = bytemuck::cast(params);
        if self.param_values[i] == Some(bits) {
            return;
        }
        self.param_values[i] = Some(bits);
        let _g = crate::lost::guard(crate::lost::Op::QueueWrite);
        queue.write_buffer(&self.params[i], 0, bytemuck::cast_slice(&params));
    }

    /// Cached bind group for incoming `frame` with `self.params[slot]` (LRU up to 6 entries so
    /// burst XFB `shown` rings of 4–5 textures do not thrash bind groups every frame).
    fn frame_bind_group(
        &mut self,
        device: &wgpu::Device,
        frame: &wgpu::Texture,
        slot: usize,
    ) -> wgpu::BindGroup {
        const FRAME_GROUPS_CAP: usize = 6;
        if let Some(idx) = self
            .frame_groups
            .iter()
            .position(|(t, s, _)| t == frame && *s == slot)
        {
            let last = self.frame_groups.len() - 1;
            if idx != last {
                let entry = self.frame_groups.remove(idx);
                self.frame_groups.push(entry);
            }
            return self.frame_groups[last].2.clone();
        }
        if self
            .frame_groups
            .first()
            .is_some_and(|(t, _, _)| (t.width(), t.height()) != (frame.width(), frame.height()))
        {
            self.frame_groups.clear();
        }
        let tview = frame.create_view(&Default::default());
        let group = make_bind_group(
            device,
            &self.layout,
            &self.sampler,
            &tview,
            &self.params[slot],
        );
        if self.frame_groups.len() >= FRAME_GROUPS_CAP {
            self.frame_groups.remove(0);
        }
        self.frame_groups.push((frame.clone(), slot, group.clone()));
        group
    }

    /// `frame` through `filters` into a new RGBA8 image `w` by `h` (the picture filling it),
    /// read back: for looking at a filter's frames (`melee-render-check`) and tests. A preset
    /// is waited for.
    pub fn image(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: &wgpu::Texture,
        w: u32,
        h: u32,
        filters: &Filters,
    ) -> Vec<u8> {
        assert_eq!(self.format, MID_FORMAT, "images are drawn as RGBA8");
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("post image"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: MID_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = target.create_view(&Default::default());
        self.wait_for_preset(device, queue, filters);
        let rect = [0.0, 0.0, w as f32, h as f32];
        self.draw(device, queue, frame, &view, rect, filters, None);
        read_rgba8(device, queue, &target)
    }
}

/// A pass drawing `pipeline` into `view` at `rect` (all of it with none), cleared to black
/// first.
fn pass_into(
    encoder: &mut wgpu::CommandEncoder,
    view: &wgpu::TextureView,
    rect: Option<[f32; 4]>,
    pipeline: &wgpu::RenderPipeline,
    group: &wgpu::BindGroup,
    timestamp_writes: Option<wgpu::RenderPassTimestampWrites<'_>>,
) {
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(if rect.is_some() {
            "present"
        } else {
            "post picture"
        }),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                store: wgpu::StoreOp::Store,
            },
        })],
        timestamp_writes,
        ..Default::default()
    });
    if let Some([x, y, w, h]) = rect {
        pass.set_viewport(x, y, w, h, 0.0, 1.0);
    }
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, group, &[]);
    pass.draw(0..3, 0..1);
}

/// A pass that clears `view` to black without binding a pipeline (safe for any surface format).
fn clear_view(encoder: &mut wgpu::CommandEncoder, view: &wgpu::TextureView) {
    let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("present clear"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                store: wgpu::StoreOp::Store,
            },
        })],
        ..Default::default()
    });
}

/// A pass that clears `view` to black, writing `timestamp_writes`. When timestamps are requested,
/// draws a 1x1 black pixel so Apple Metal executes vertex/fragment stage boundaries and populates
/// the counter sample buffer.
fn clear_pass(
    encoder: &mut wgpu::CommandEncoder,
    view: &wgpu::TextureView,
    clear_mid: &wgpu::RenderPipeline,
    timestamp_writes: Option<wgpu::RenderPassTimestampWrites<'_>>,
) {
    let timed = timestamp_writes.is_some();
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("preset"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                store: wgpu::StoreOp::Store,
            },
        })],
        timestamp_writes,
        ..Default::default()
    });
    if timed {
        pass.set_scissor_rect(0, 0, 1, 1);
        pass.set_pipeline(clear_mid);
        pass.draw(0..3, 0..1);
    }
}

/// Snaps a viewport rectangle to in-bounds integer pixel edges so the intermediate texture and
/// final present viewport cover the exact same pixel rows/columns without clamping an edge row or
/// overflowing `target_size`. Returns `None` when the target or covered rectangle is empty.
fn sharpen_rect(rect: [f32; 4], target_size: (u32, u32)) -> Option<([f32; 4], (u32, u32))> {
    let [x, y, vw, vh] = rect;
    let (tw, th) = (target_size.0 as f32, target_size.1 as f32);
    if target_size.0 == 0
        || target_size.1 == 0
        || !x.is_finite()
        || !y.is_finite()
        || !vw.is_finite()
        || !vh.is_finite()
        || vw <= 0.0
        || vh <= 0.0
    {
        return None;
    }
    let rx0 = x.clamp(0.0, tw);
    let ry0 = y.clamp(0.0, th);
    let rx1 = (x + vw).clamp(0.0, tw);
    let ry1 = (y + vh).clamp(0.0, th);
    if rx1 <= rx0 || ry1 <= ry0 {
        return None;
    }
    let snap_axis = |lo: f32, hi: f32, limit: f32| -> (f32, u32) {
        let mut s0 = lo.round().clamp(0.0, limit);
        let mut s1 = hi.round().clamp(0.0, limit);
        if s1 <= s0 {
            s0 = ((lo + hi) * 0.5).floor().clamp(0.0, limit - 1.0);
            s1 = s0 + 1.0;
        }
        (s0, (s1 - s0) as u32)
    };
    let (x0, w) = snap_axis(rx0, rx1, tw);
    let (y0, h) = snap_axis(ry0, ry1, th);
    Some(([x0, y0, w as f32, h as f32], (w, h)))
}

/// An RGBA8 texture's pixels, read back.
pub fn read_rgba8(device: &wgpu::Device, queue: &wgpu::Queue, texture: &wgpu::Texture) -> Vec<u8> {
    let (width, height) = (texture.width(), texture.height());
    let row = width * 4;
    let padded = row.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("post readback"),
        size: u64::from(padded * height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded),
                rows_per_image: Some(height),
            },
        },
        texture.size(),
    );
    {
        let _g = crate::lost::guard(crate::lost::Op::QueueSubmit);
        queue.submit([encoder.finish()]);
    }
    let slice = buffer.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    // A lost device reads zeros (`crate::lost`).
    let Some(Ok(data)) = crate::lost::wait(device).then(|| slice.get_mapped_range()) else {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sharpen_rect_matches_intermediate_and_viewport_on_fractional_bounds() {
        // 1001x600 window displaying a centered 16:9 picture (563.0625 rows centered at y=18.46875):
        // snapping both ends to integer pixel edges keeps intermediate height and viewport height
        // identical (564) so `fs_sharpen` never clamps and duplicates the last edge row.
        let (rect, size) = sharpen_rect([0.0, 18.46875, 1001.0, 563.0625], (1001, 600)).unwrap();
        assert_eq!(size, (1001, 564));
        assert_eq!(rect, [0.0, 18.0, 1001.0, 564.0]);

        // An in-bounds sub-pixel rect near the far edge of a 1x1 target stays within [0, 1].
        let (rect, size) = sharpen_rect([0.75, 0.0, 0.25, 1.0], (1, 1)).unwrap();
        assert_eq!(size, (1, 1));
        assert_eq!(rect, [0.0, 0.0, 1.0, 1.0]);

        // Empty or out-of-bounds coverage returns None instead of allocating an invalid viewport.
        assert_eq!(sharpen_rect([1.0, 0.0, 0.5, 1.0], (1, 1)), None);
        assert_eq!(sharpen_rect([0.0, 0.0, 0.0, 1.0], (10, 10)), None);
        assert_eq!(sharpen_rect([0.0, 0.0, 1.0, 1.0], (0, 10)), None);
    }
}
