// SPDX-License-Identifier: GPL-3.0-or-later

//! The latency probe's flash (`--probe-flash`, for `tools/latency-probe`): a square in the
//! window's top-left corner, black, and white while the probe's key (F9) is held as the ticks
//! read it. A press reaches the screen as a game input's effect would: the tick that starts next
//! reads it, the added delay holds it that many ticks more, and the first frame drawn after the
//! tick it reaches shows the square white; a release turns it black the same way.
//!
//! Presentation only. The key never reaches the controllers or the settings panel
//! ([`Flash::takes`], which `App::window_event` asks before anything else), and the square is
//! drawn over the presented image last, after the overlays, on the swap chain's image alone: the
//! game's state, its inputs and the frame the renderer drew are untouched.
//!
//! With `--latency-log FILE.csv`, the key's events and the frames that showed them go to
//! `FILE.probe.csv` at exit ([`Flash::write`]): times in milliseconds on the performance
//! counter (Windows; elsewhere from the flash's start), the clock the probe reads too, and the
//! tick each event reached, which is the latency log's `tick` of the frame that showed it.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::time::Instant;

use winit::keyboard::KeyCode;

/// The probe's key: no game input, never bound by default, and no other key of the player's.
pub const KEY: KeyCode = KeyCode::F9;

/// The square's side in the swap chain's pixels.
pub const SIZE: u32 = 32;

/// A press or release of the probe's key.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Event {
    down: bool,
    /// When the event loop handed it over.
    at: Instant,
    /// The ticks run when it came: the next tick, this number, reads it.
    read: u64,
    /// The tick it reaches, `read` plus the added delay: frames drawn once it ran show it.
    reaches: u64,
}

/// An event and the frame that first showed it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Shown {
    event: Event,
    /// When the frame's present call returned, and the window's number for the present.
    presented: Instant,
    present: u64,
}

/// The flash's state, its events and the square's pipeline.
pub struct Flash {
    /// The key as last pressed or released: a repeat changes nothing.
    held: bool,
    /// Events whose tick hasn't run yet, oldest first.
    waiting: VecDeque<Event>,
    /// Events the frame being drawn shows first, until it's presented.
    drawing: Vec<Event>,
    /// Whether the square is white.
    on: bool,
    /// The ticks run at the last frame: fewer at a later frame means a new session counts
    /// from 0, and what still waited shows at once.
    ticks: u64,
    shown: Vec<Shown>,
    clock: Clock,
    square: Option<Square>,
}

impl Default for Flash {
    fn default() -> Flash {
        Flash::new()
    }
}

impl Flash {
    pub fn new() -> Flash {
        Flash {
            held: false,
            waiting: VecDeque::new(),
            drawing: Vec::new(),
            on: false,
            ticks: 0,
            shown: Vec::new(),
            clock: Clock::new(),
            square: None,
        }
    }

    /// A key's press or release, `ticks` ticks run and `delay` the added delay's ticks: true
    /// when it's the probe's key, which the flash takes and nothing else may see (presses,
    /// repeats and releases alike).
    pub fn takes(&mut self, code: KeyCode, pressed: bool, ticks: u64, delay: u32) -> bool {
        if code != KEY {
            return false;
        }
        if pressed != self.held {
            self.held = pressed;
            self.waiting.push_back(Event {
                down: pressed,
                at: Instant::now(),
                read: ticks,
                reaches: ticks + u64::from(delay),
            });
        }
        true
    }

    /// A frame is drawn with `ticks` ticks run: whether its square is white. Every event whose
    /// tick has run shows from this frame.
    pub fn frame(&mut self, ticks: u64) -> bool {
        let restarted = ticks < self.ticks;
        self.ticks = ticks;
        while let Some(e) = self.waiting.front()
            && (restarted || e.reaches < ticks)
        {
            self.on = e.down;
            self.drawing.push(*e);
            self.waiting.pop_front();
        }
        self.on
    }

    /// The frame [`Flash::frame`] was asked for was presented: its present call returned at
    /// `presented`, the window's present `number`.
    pub fn presented(&mut self, presented: Instant, number: u64) {
        for event in self.drawing.drain(..) {
            self.shown.push(Shown {
                event,
                presented,
                present: number,
            });
        }
    }

    /// Draws the square over `view` (`w` by `h`, `format`): white or black as the last
    /// [`Flash::frame`] said.
    pub fn draw(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        view: &wgpu::TextureView,
        format: wgpu::TextureFormat,
        w: u32,
        h: u32,
    ) -> wgpu::SubmissionIndex {
        let square = match &mut self.square {
            Some(s) if s.format == format => s,
            s => s.insert(Square::new(device, format)),
        };
        square.draw(device, queue, view, w, h, self.on)
    }

    /// The events and their frames as CSV.
    fn csv(&self) -> String {
        let mut s = String::from("event,key_ms,read_tick,tick,presented_ms,present\n");
        for e in &self.shown {
            let _ = writeln!(
                s,
                "{},{:.4},{},{},{:.4},{}",
                if e.event.down { "down" } else { "up" },
                self.clock.ms(e.event.at),
                e.event.read,
                e.event.reaches,
                self.clock.ms(e.presented),
                e.present
            );
        }
        s
    }

    /// Writes the events beside the latency log `log` ([`path_beside`]).
    pub fn write(&self, log: &str) {
        let path = path_beside(log);
        match std::fs::write(&path, self.csv()) {
            Ok(()) => eprintln!(
                "latency probe: {} key events shown, written to {path}",
                self.shown.len()
            ),
            Err(e) => eprintln!("{path}: {e}"),
        }
    }
}

/// The probe's file beside the latency log `log`: `FILE.csv`'s is `FILE.probe.csv`.
pub fn path_beside(log: &str) -> String {
    match log.strip_suffix(".csv") {
        Some(stem) => format!("{stem}.probe.csv"),
        None => format!("{log}.probe.csv"),
    }
}

/// Instants as milliseconds on the performance counter, the clock the probe reads (Windows),
/// else from the clock's making.
struct Clock {
    at: Instant,
    ms: f64,
}

impl Clock {
    fn new() -> Clock {
        let (ms, at) = counter_ms();
        Clock { at, ms }
    }

    fn ms(&self, t: Instant) -> f64 {
        if t >= self.at {
            self.ms + (t - self.at).as_secs_f64() * 1000.0
        } else {
            self.ms - (self.at - t).as_secs_f64() * 1000.0
        }
    }
}

#[cfg(windows)]
fn counter_ms() -> (f64, Instant) {
    use windows_sys::Win32::System::Performance::{
        QueryPerformanceCounter, QueryPerformanceFrequency,
    };
    let (mut qpc, mut freq) = (0i64, 0i64);
    // SAFETY: plain outputs.
    unsafe {
        QueryPerformanceFrequency(&mut freq);
        QueryPerformanceCounter(&mut qpc);
    }
    let at = Instant::now();
    (qpc as f64 * 1000.0 / freq.max(1) as f64, at)
}

#[cfg(not(windows))]
fn counter_ms() -> (f64, Instant) {
    (0.0, Instant::now())
}

/// The square's pipeline: a triangle over the whole image, cut to the square by the scissor,
/// its color the blend constant's.
struct Square {
    pipeline: wgpu::RenderPipeline,
    format: wgpu::TextureFormat,
}

const SHADER: &str = "
@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let x = f32((i << 1u) & 2u);
    let y = f32(i & 2u);
    return vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
}
@fragment fn fs() -> @location(0) vec4<f32> {
    return vec4<f32>(1.0);
}
";

impl Square {
    fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Square {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("probe flash"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let constant = wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::Constant,
            dst_factor: wgpu::BlendFactor::Zero,
            operation: wgpu::BlendOperation::Add,
        };
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("probe flash"),
            layout: None,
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
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState {
                        color: constant,
                        alpha: constant,
                    }),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        Square { pipeline, format }
    }

    fn draw(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        view: &wgpu::TextureView,
        w: u32,
        h: u32,
        white: bool,
    ) -> wgpu::SubmissionIndex {
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("probe flash"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            let v = if white { 1.0 } else { 0.0 };
            pass.set_pipeline(&self.pipeline);
            pass.set_blend_constant(wgpu::Color {
                r: v,
                g: v,
                b: v,
                a: 1.0,
            });
            pass.set_scissor_rect(0, 0, SIZE.min(w), SIZE.min(h));
            pass.draw(0..3, 0..1);
        }
        let _g = melee_gpu::lost::guard(melee_gpu::lost::Op::QueueSubmit);
        queue.submit([encoder.finish()])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The probe's key in every state is the flash's, and no other key is: with the flag, the
    /// window's handler returns on it before the controllers or the panel see it.
    #[test]
    fn the_probe_key_never_reaches_the_game() {
        let mut f = Flash::new();
        for (pressed, ticks) in [(true, 5), (true, 5), (true, 6), (false, 7), (false, 7)] {
            assert!(f.takes(KEY, pressed, ticks, 0), "{pressed} at {ticks}");
        }
        for code in [
            KeyCode::KeyX,
            KeyCode::Enter,
            KeyCode::F3,
            KeyCode::F8,
            KeyCode::F10,
        ] {
            assert!(!f.takes(code, true, 8, 0) && !f.takes(code, false, 8, 0));
        }
        // The repeats made no events: one press and one release.
        let downs: Vec<bool> = f.waiting.iter().map(|e| e.down).collect();
        assert_eq!(downs, [true, false]);
    }

    /// A press read by the next tick shows from the first frame drawn after the tick it
    /// reaches: that tick with no delay, two later with `--added-delay 2`; a release the same.
    #[test]
    fn the_flash_follows_the_ticks_a_read_reaches() {
        for delay in [0u32, 2] {
            let mut f = Flash::new();
            assert!(!f.frame(10));
            // Pressed with 10 ticks run: tick 10 reads it, tick 10 + delay applies it.
            f.takes(KEY, true, 10, delay);
            let reaches = 10 + u64::from(delay);
            for ticks in 10..=reaches {
                assert!(
                    !f.frame(ticks),
                    "delay {delay}: on before tick {reaches} ran"
                );
            }
            assert!(
                f.frame(reaches + 1),
                "delay {delay}: off after tick {reaches}"
            );
            f.presented(Instant::now(), 7);
            // The same frame drawn again (High refresh's frames between ticks) stays on.
            assert!(f.frame(reaches + 1));
            f.takes(KEY, false, reaches + 3, delay);
            assert!(f.frame(reaches + 3 + u64::from(delay)));
            assert!(!f.frame(reaches + 4 + u64::from(delay)));
            f.presented(Instant::now(), 9);
            let shown: Vec<(bool, u64, u64, u64)> = f
                .shown
                .iter()
                .map(|s| (s.event.down, s.event.read, s.event.reaches, s.present))
                .collect();
            assert_eq!(
                shown,
                [
                    (true, 10, reaches, 7),
                    (false, reaches + 3, reaches + 3 + u64::from(delay), 9)
                ]
            );
        }
    }

    /// A session's ticks counting from 0 again shows what waited at once.
    #[test]
    fn a_new_session_shows_what_waited() {
        let mut f = Flash::new();
        f.frame(100);
        f.takes(KEY, true, 100, 15);
        assert!(!f.frame(101));
        assert!(f.frame(0));
    }

    /// Events not presented yet (a present that failed) go with the next frame presented.
    #[test]
    fn events_wait_for_a_present() {
        let mut f = Flash::new();
        f.takes(KEY, true, 0, 0);
        assert!(f.frame(1));
        f.takes(KEY, false, 1, 0);
        assert!(!f.frame(2));
        f.presented(Instant::now(), 3);
        assert_eq!(
            f.shown.iter().map(|s| s.present).collect::<Vec<_>>(),
            [3, 3]
        );
        let csv = f.csv();
        let mut lines = csv.lines();
        assert_eq!(
            lines.next(),
            Some("event,key_ms,read_tick,tick,presented_ms,present")
        );
        assert!(lines.next().unwrap().starts_with("down,"));
        assert!(lines.next().unwrap().starts_with("up,"));
        assert_eq!(path_beside("run/lat.csv"), "run/lat.probe.csv");
        assert_eq!(path_beside("lat"), "lat.probe.csv");
    }

    /// The square is drawn over the image and changes nothing else: its 32 by 32 pixels white or
    /// black, every other pixel as it was. Skips without a GPU.
    #[test]
    fn the_square_changes_only_its_corner() {
        let Some((device, queue)) =
            melee_gpu::testing::device(melee_gpu::testing::FeatureSet::Plain)
        else {
            return;
        };
        let (w, h) = (80u32, 48u32);
        let format = wgpu::TextureFormat::Bgra8UnormSrgb;
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let gray = [0x40u8, 0x80, 0xC0, 0xFF];
        let mut f = Flash::new();
        for (white, want) in [(true, 0xFFu8), (false, 0x00)] {
            queue.write_texture(
                texture.as_image_copy(),
                &gray.repeat((w * h) as usize),
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(w * 4),
                    rows_per_image: Some(h),
                },
                texture.size(),
            );
            f.on = white;
            f.draw(&device, &queue, &view, format, w, h);
            let pixels = read_back(&device, &queue, &texture, w, h);
            for y in 0..h {
                for x in 0..w {
                    let at = ((y * w + x) * 4) as usize;
                    let px = &pixels[at..at + 4];
                    if x < SIZE && y < SIZE {
                        assert_eq!(px, [want, want, want, 0xFF], "white {white}, ({x}, {y})");
                    } else {
                        assert_eq!(px, gray, "white {white}, ({x}, {y}) changed");
                    }
                }
            }
        }
    }

    fn read_back(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        texture: &wgpu::Texture,
        w: u32,
        h: u32,
    ) -> Vec<u8> {
        let row = (w * 4).div_ceil(256) * 256;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(row * h),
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
                    bytes_per_row: Some(row),
                    rows_per_image: Some(h),
                },
            },
            texture.size(),
        );
        {
            let _g = melee_gpu::lost::guard(melee_gpu::lost::Op::QueueSubmit);
            queue.submit([encoder.finish()]);
        }
        buffer.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        device
            .poll(wgpu::PollType::wait_indefinitely())
            .expect("the read back");
        let mapped = buffer
            .slice(..)
            .get_mapped_range()
            .expect("the mapped range");
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            let at = (y * row) as usize;
            out.extend_from_slice(&mapped[at..at + (w * 4) as usize]);
        }
        out
    }
}
