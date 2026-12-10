//! egui on the player's own GPU device and window: the settings panel ([`crate::front`]),
//! drawn over the paused game, and the overlays drawn over a frame (the latency overlay, the
//! menus' gate note). The panel takes a controller's moves ([`crate::pad_nav`]) as egui's keys:
//! down and up as Tab and Shift+Tab, through every widget in order (egui's arrows skip some in
//! the panel's layout, and a number's or text's box keeps them), left and right as the arrows
//! (a slider's steps, the tabs' row; in a number's box, its steps), A as Enter, and B closing a
//! drop-down onto its button; the widget with the focus is ringed and scrolled into view.

use std::path::Path;
use std::time::{Duration, Instant};

use crate::front::{Action, Panel};
use crate::pad_nav::Nav;
use crate::present::{Gpu, Shown};
use crate::progress::View;

/// How much larger than egui's own sizes the panel is drawn.
pub(crate) const ZOOM: f32 = 1.5;

/// egui on the player's GPU: a context and a renderer for one target format.
pub struct Painter {
    pub ctx: egui::Context,
    renderer: egui_wgpu::Renderer,
    /// Clears the target first, or draws over it (the panel over the game, the overlays).
    pub clear: bool,
    /// Rings the widget with the focus (the panel worked from a controller or the keys).
    pub focus_ring: bool,
    /// True only when the most recent panel navigation input came from a game controller (so the
    /// footer switches to `Controller: ...` only for real controllers, not keyboard arrow keys).
    pub pad_active: bool,
    /// A wait's meter, drawn over the panel or over black ([`crate::progress`]).
    pub wait: Option<View>,
    /// The meter's Cancel was pressed in the last frame.
    pub cancel: bool,
    /// The system fonts it has ([`crate::fonts::sync`]).
    fonts: u32,
    /// Whether this painter registers system CJK fallback fonts (false for ASCII-only overlays).
    system_fonts: bool,
    /// Set when [`Painter::run`] installs or removes CJK fonts after a frame, so [`Window`]
    /// schedules an immediate redraw to apply the updated [`egui::FontDefinitions`].
    fonts_dirty: bool,
    /// Last timestamp each CJK script was seen in rendered UI text, giving a brief hold-off so
    /// scrolling CJK entries out of view and back in does not repeatedly reload system fonts.
    text_font_hold: [Option<std::time::Instant>; 3],
    /// Next bounded repaint deadline needed for an in-flight lazy CJK font load or a pending
    /// 5-second font-hold expiry while the panel is otherwise idle.
    font_wakeup_at: Option<std::time::Instant>,
    /// Texture deltas carried over from frames whose swapchain acquisition returned `None`
    /// (`Outdated` / `Timeout` / `Occluded`), so font-atlas uploads are never lost.
    pending_deltas: egui::TexturesDelta,
}

/// Poll cadence while an asynchronous CJK font load is in flight so a paused Settings panel
/// repaints promptly once the font finishes loading.
const FONT_LOAD_POLL: Duration = Duration::from_millis(50);

/// Hold-off duration before releasing a lazy CJK font after its text leaves the panel.
const TEXT_FONT_HOLD: Duration = Duration::from_secs(5);

/// Computes the next bounded wakeup needed by the lazy CJK font lifecycle:
/// - `now + FONT_LOAD_POLL` while an async load is in flight;
/// - otherwise, the earliest `seen_at + TEXT_FONT_HOLD` for any off-screen, non-active script
///   still held in memory (when no popup is open).
fn font_wakeup_deadline(
    now: Instant,
    loading: bool,
    active: Option<crate::fonts::Script>,
    text_mask: u8,
    text_font_hold: &[Option<Instant>; 3],
    popup_open: bool,
) -> Option<Instant> {
    if loading {
        return Some(now + FONT_LOAD_POLL);
    }
    if popup_open {
        return None;
    }
    let mut earliest: Option<Instant> = None;
    for (i, s) in crate::fonts::Script::ALL.into_iter().enumerate() {
        if (text_mask & s.bit()) != 0 || active == Some(s) {
            continue;
        }
        if let Some(seen_at) = text_font_hold[i] {
            let expiry = seen_at + TEXT_FONT_HOLD;
            earliest = Some(match earliest {
                Some(cur) => cur.min(expiry),
                None => expiry,
            });
        }
    }
    earliest
}

/// Synchronizes lazy CJK font definitions after an egui frame without losing a background font
/// load that completes right between `fonts::sync` and `fonts::loading`.
///
/// Because `fonts::State::finish_async` bumps `changes` (Release) before clearing `loading_mask`
/// (Release), sampling `loading()` before `sync()` and re-syncing once if `loading()` clears
/// right after an unchanged sync guarantees that any finished load either sets `changed = true`
/// immediately or reports `still_loading = true` so a bounded repaint wakeup is scheduled.
fn sync_fonts_after_frame(
    mut sync: impl FnMut() -> bool,
    mut loading: impl FnMut() -> bool,
) -> (bool, bool) {
    let was_loading = loading();
    let mut changed = sync();
    let still_loading = if !changed && was_loading {
        if loading() {
            true
        } else {
            changed = sync();
            false
        }
    } else {
        loading()
    };
    (changed, still_loading)
}

/// Combines egui's `repaint_delay` with any pending lazy-font wakeup deadline into
/// `(request_immediate_redraw, next_repaint_at)`.
fn next_repaint_at(
    now: Instant,
    egui_delay: Duration,
    font_wakeup_at: Option<Instant>,
) -> (bool, Option<Instant>) {
    if egui_delay.is_zero() {
        return (true, font_wakeup_at);
    }
    let egui_at = now.checked_add(egui_delay);
    let combined = match (egui_at, font_wakeup_at) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    (false, combined)
}

/// egui's temporary data key for whether the focus is kept in view ([`keep_focus_shown`]).
fn follow_id() -> egui::Id {
    egui::Id::new("melee-hd focus follow")
}

/// egui's temporary data key for whether the panel was last driven by a game controller.
fn pad_active_id() -> egui::Id {
    egui::Id::new("melee-hd pad active")
}

/// Whether the panel is currently being navigated with a controller or keyboard focus ring.
pub fn focus_ring(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(follow_id()).unwrap_or(false))
}

/// Whether the most recent panel navigation input came from a game controller (not keyboard/mouse).
pub fn pad_active(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(pad_active_id()).unwrap_or(false))
}

/// Inside the panel's scroll area: scrolls the widget with the focus into view, while the panel
/// is worked from a controller or the keys.
pub fn keep_focus_shown(ui: &egui::Ui) {
    let ctx = ui.ctx();
    if !focus_ring(ctx) {
        return;
    }
    if let Some(r) = ctx
        .memory(egui::Memory::focused)
        .and_then(|id| ctx.read_response(id))
    {
        r.scroll_to_me(None);
    }
}

/// The ring around the widget with the focus.
fn ring(ctx: &egui::Context) {
    let Some(r) = ctx
        .memory(egui::Memory::focused)
        .and_then(|id| ctx.read_response(id))
    else {
        return;
    };
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Tooltip,
        egui::Id::new("melee-hd focus ring"),
    ));
    painter.rect_stroke(
        r.rect.expand(3.0),
        4.0,
        egui::Stroke::new(2.0, FOCUS_RING),
        egui::StrokeKind::Outside,
    );
}

/// One frame of the panel in `ctx` over `input`, over the game dimmed (or over black, `clear`),
/// with the focus ringed and kept in view (`ring_it`), and a wait's meter over it, which keeps the
/// panel from being used meanwhile: what was pressed, whether the meter's Cancel was, and what to
/// paint.
#[allow(clippy::too_many_arguments)]
fn run_panel(
    ctx: &egui::Context,
    panel: &mut Panel,
    input: egui::RawInput,
    clear: bool,
    ring_it: bool,
    pad_mode: bool,
    wait: Option<&View>,
    ext: &mut dyn crate::ext::Extension,
) -> (Option<Action>, bool, egui::FullOutput) {
    let mut action = None;
    let mut cancel = false;
    ctx.data_mut(|d| {
        d.insert_temp(follow_id(), ring_it);
        d.insert_temp(pad_active_id(), pad_mode);
    });
    let out = ctx.run_ui(input, |ui| {
        // Over the game, only the left-docked panel column is dimmed so the center and right of
        // the live picture stay unobstructed while adjusting settings ([`crate::display`]).
        let frame = egui::Frame::central_panel(ui.style())
            .fill(egui::Color32::from_black_alpha(if clear { 255 } else { 0 }));
        if !clear {
            let screen = ui.ctx().content_rect();
            let width = panel.column_width().min(screen.width());
            let column = egui::Rect::from_min_size(screen.min, egui::vec2(width, screen.height()));
            let bg = ui.ctx().layer_painter(egui::LayerId::background());
            bg.rect_filled(column, 0.0, COLUMN_DIM);
            if width < screen.width() {
                bg.line_segment(
                    [column.right_top(), column.right_bottom()],
                    egui::Stroke::new(1.0, egui::Color32::from_white_alpha(28)),
                );
            }
        }
        egui::CentralPanel::default()
            .frame(frame)
            .show(ui, |ui| action = panel.show_with_ext(ui, ext));
        if let Some(w) = wait {
            cancel = crate::progress::show(ui.ctx(), w);
        }
        if ring_it {
            ring(ui.ctx());
        }
    });
    // Nothing under the meter is pressed while it shows.
    (action.filter(|_| wait.is_none()), cancel, out)
}

/// One frame of a wait's meter alone in `ctx` over `input`, over black: whether its Cancel was
/// pressed, and what to paint.
fn run_wait(ctx: &egui::Context, input: egui::RawInput, wait: &View) -> (bool, egui::FullOutput) {
    let mut cancel = false;
    let out = ctx.run_ui(input, |ui| cancel = crate::progress::show(ui.ctx(), wait));
    (cancel, out)
}

/// The panel's column over the game: dark enough to read over any stage.
const COLUMN_DIM: egui::Color32 = egui::Color32::from_black_alpha(215);

/// The focus ring's color: Melee's menus' yellow.
pub const FOCUS_RING: egui::Color32 = egui::Color32::from_rgb(0xFF, 0xD0, 0x40);

/// A fresh egui context with [`ZOOM`] settled immediately from frame 0.
pub(crate) fn context() -> egui::Context {
    let ctx = egui::Context::default();
    ctx.options_mut(|o| o.zoom_factor = ZOOM);
    ctx
}

impl Painter {
    pub fn new(gpu: &Gpu, format: wgpu::TextureFormat) -> Painter {
        Self::with_fonts(gpu, format, true)
    }

    /// An ASCII-only painter (e.g. the latency overlay) that skips registering CJK fallback fonts.
    pub fn new_ascii(gpu: &Gpu, format: wgpu::TextureFormat) -> Painter {
        Self::with_fonts(gpu, format, false)
    }

    fn with_fonts(gpu: &Gpu, format: wgpu::TextureFormat, system_fonts: bool) -> Painter {
        let ctx = context();
        let mut fonts = 0;
        if system_fonts {
            crate::fonts::sync(&ctx, &mut fonts);
        }
        let renderer = egui_wgpu::Renderer::new(
            &gpu.device,
            format,
            egui_wgpu::RendererOptions {
                msaa_samples: 1,
                depth_stencil_format: None,
                dithering: true,
                predictable_texture_filtering: false,
            },
        );
        Painter {
            ctx,
            renderer,
            clear: true,
            focus_ring: false,
            pad_active: false,
            wait: None,
            cancel: false,
            fonts,
            system_fonts,
            fonts_dirty: false,
            text_font_hold: [None; 3],
            font_wakeup_at: None,
            pending_deltas: egui::TexturesDelta::default(),
        }
    }

    /// Preserves `deltas` from a prepared frame whose swapchain acquire was skipped so the next
    /// painted frame uploads them before rendering.
    pub fn defer_deltas(&mut self, deltas: egui::TexturesDelta) {
        self.pending_deltas.append(deltas);
    }

    /// Runs the panel over a frame's input (with extra tabs and hooks supplied by `ext`), over the
    /// game dimmed, with the wait's meter over it ([`Painter::wait`], whose Cancel sets
    /// [`Painter::cancel`]): what was pressed, and what to paint.
    pub fn run_with_ext(
        &mut self,
        panel: &mut Panel,
        input: egui::RawInput,
        ext: &mut dyn crate::ext::Extension,
    ) -> (Option<Action>, egui::FullOutput) {
        if self.system_fonts {
            crate::fonts::sync(&self.ctx, &mut self.fonts);
        }
        let wait = self.wait.as_ref();
        let (action, cancel, out) = run_panel(
            &self.ctx,
            panel,
            input,
            self.clear,
            self.focus_ring,
            self.pad_active,
            wait,
            ext,
        );
        self.cancel = cancel;
        if self.system_fonts {
            let now = std::time::Instant::now();
            let active = crate::text::script();
            let text_mask = crate::fonts::scripts_in_shapes(&out.shapes, active);
            if text_mask != 0 {
                crate::fonts::want_async_mask(text_mask);
            }
            let mut held_mask = 0u8;
            for (i, s) in crate::fonts::Script::ALL.into_iter().enumerate() {
                if (text_mask & s.bit()) != 0 {
                    self.text_font_hold[i] = Some(now);
                    held_mask |= s.bit();
                } else if let Some(seen_at) = self.text_font_hold[i] {
                    if now.saturating_duration_since(seen_at) < TEXT_FONT_HOLD {
                        held_mask |= s.bit();
                    } else {
                        self.text_font_hold[i] = None;
                    }
                }
            }
            let popup_open = egui::Popup::is_any_open(&self.ctx);
            if !popup_open {
                let keep_mask = active.map_or(0u8, crate::fonts::Script::bit) | held_mask;
                crate::fonts::retain_mask(keep_mask);
            }
            let (changed, still_loading) = sync_fonts_after_frame(
                || crate::fonts::sync(&self.ctx, &mut self.fonts),
                crate::fonts::loading,
            );
            if changed {
                self.fonts_dirty = true;
            }
            self.font_wakeup_at = font_wakeup_deadline(
                now,
                still_loading,
                active,
                text_mask,
                &self.text_font_hold,
                popup_open,
            );
        } else {
            self.font_wakeup_at = None;
        }
        (action, out)
    }

    /// Runs the wait's meter alone over a frame's input ([`Painter::wait`], whose Cancel sets
    /// [`Painter::cancel`]): what to paint.
    pub fn run_wait(&mut self, input: egui::RawInput) -> egui::FullOutput {
        if self.system_fonts {
            crate::fonts::sync(&self.ctx, &mut self.fonts);
        }
        let out = match &self.wait {
            Some(w) => {
                let (cancel, out) = run_wait(&self.ctx, input, w);
                self.cancel = cancel;
                out
            }
            None => self.ctx.run_ui(input, |_| {}),
        };
        if self.system_fonts {
            let text_mask = crate::fonts::scripts_in_shapes(&out.shapes, crate::text::script());
            if text_mask != 0 {
                crate::fonts::want_async_mask(text_mask);
            }
            let (changed, still_loading) = sync_fonts_after_frame(
                || crate::fonts::sync(&self.ctx, &mut self.fonts),
                crate::fonts::loading,
            );
            if changed {
                self.fonts_dirty = true;
            }
            self.font_wakeup_at = still_loading.then(|| Instant::now() + FONT_LOAD_POLL);
        } else {
            self.font_wakeup_at = None;
        }
        out
    }

    /// Syncs lazy system CJK fonts into this painter's context before an overlay frame.
    pub fn sync_fonts(&mut self) {
        if self.system_fonts {
            crate::fonts::sync(&self.ctx, &mut self.fonts);
        }
    }

    /// Scans rendered overlay shapes for CJK glyphs so non-Latin player names or tooltips trigger
    /// lazy system font loads without retaining unused CJK fonts for ASCII-only frames. Returns a
    /// bounded repaint delay if fonts changed or a background load is still in flight.
    pub fn finish_overlay_fonts(
        &mut self,
        shapes: &[egui::epaint::ClippedShape],
    ) -> Option<Duration> {
        if !self.system_fonts {
            return None;
        }
        let text_mask = crate::fonts::scripts_in_shapes(shapes, crate::text::script());
        if text_mask != 0 {
            crate::fonts::want_async_mask(text_mask);
        }
        let (changed, still_loading) = sync_fonts_after_frame(
            || crate::fonts::sync(&self.ctx, &mut self.fonts),
            crate::fonts::loading,
        );
        if changed {
            self.fonts_dirty = true;
            Some(Duration::ZERO)
        } else if still_loading {
            Some(FONT_LOAD_POLL)
        } else {
            None
        }
    }

    /// Paints a frame's shapes into `view`, `w` by `h` pixels. Returns `None` without panicking if
    /// the GPU device is already lost (or becomes lost during `egui_wgpu`'s staging-buffer upload)
    /// so `App::gpu_lost` can flush recordings and shut down cleanly.
    pub fn paint(
        &mut self,
        gpu: &Gpu,
        out: egui::FullOutput,
        view: &wgpu::TextureView,
        w: u32,
        h: u32,
    ) -> Option<wgpu::SubmissionIndex> {
        if gpu.lost.lost() {
            return None;
        }
        let (device, queue) = (&gpu.device, &gpu.queue);
        // Fonts wanted since (a language chosen, the Language list opened) from the next frame.
        if self.system_fonts && crate::fonts::sync(&self.ctx, &mut self.fonts) {
            self.fonts_dirty = true;
        }
        let jobs = self.ctx.tessellate(out.shapes, out.pixels_per_point);
        let mut deltas = std::mem::take(&mut self.pending_deltas);
        deltas.append(out.textures_delta);
        let screen = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [w, h],
            pixels_per_point: out.pixels_per_point,
        };
        let clear = self.clear;
        let submission = gpu.lost.try_or_lost(|| {
            let buffers = {
                let _upload_guard = melee_gpu::lost::guard(melee_gpu::lost::Op::QueueWrite);
                for (id, updates) in &deltas.set {
                    for delta in updates {
                        self.renderer.update_texture(device, queue, *id, delta);
                    }
                }
                let mut encoder = device.create_command_encoder(&Default::default());
                let mut buffers =
                    self.renderer
                        .update_buffers(device, queue, &mut encoder, &jobs, &screen);
                // The overlay's pass is timed with the frame it's drawn over; the panel's alone
                // and empty overlay passes aren't (on Metal a drawless pass writes no
                // stage-boundary timestamps).
                let time = if clear || jobs.is_empty() {
                    None
                } else {
                    gpu.timer
                        .as_ref()
                        .and_then(|t| t.pass(melee_gpu::gpu_time::Stage::Overlay))
                };
                {
                    let mut pass = encoder
                        .begin_render_pass(&wgpu::RenderPassDescriptor {
                            label: Some("panel"),
                            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                                view,
                                depth_slice: None,
                                resolve_target: None,
                                ops: wgpu::Operations {
                                    load: if clear {
                                        wgpu::LoadOp::Clear(wgpu::Color::BLACK)
                                    } else {
                                        wgpu::LoadOp::Load
                                    },
                                    store: wgpu::StoreOp::Store,
                                },
                            })],
                            timestamp_writes: melee_gpu::gpu_time::writes(&time),
                            ..Default::default()
                        })
                        .forget_lifetime();
                    self.renderer.render(&mut pass, &jobs, &screen);
                }
                buffers.push(encoder.finish());
                buffers
            };
            let _g = melee_gpu::lost::guard(melee_gpu::lost::Op::QueueSubmit);
            queue.submit(buffers)
        });
        for id in &deltas.free {
            self.renderer.free_texture(id);
        }
        submission
    }
}

/// The panel in the player's window: egui's painter and its window input.
pub struct Window {
    painter: Painter,
    state: egui_winit::State,
    /// When egui wants the next frame, if it asked for one later.
    pub repaint_at: Option<Instant>,
    /// A controller's moves, for the next frame.
    keys: PadKeys,
}

/// A controller's moves as egui's key events, and what they do to the drop-downs.
#[derive(Default)]
struct PadKeys {
    /// The events for the next frame.
    pending: Vec<egui::Event>,
    /// What A last pressed with no drop-down open: a drop-down's button, once it opens, which
    /// the focus goes back to as the drop-down closes.
    opener: Option<egui::Id>,
    /// After the next frame: the drop-down closes (B, or A on one of its entries).
    close_popup: bool,
}

impl PadKeys {
    /// The moves queued for `ctx`'s next frame; what the panel then does (B with no drop-down
    /// open, and Start, resume unless Melee stopped, `halted`).
    fn queue(&mut self, ctx: &egui::Context, navs: &[Nav], halted: bool) -> Option<Action> {
        self.queue_inner(ctx, navs, halted, false)
    }

    /// Controller navigation for interactive HUD overlays: `Back` / `Close` (with no open popup)
    /// delivers `egui::Key::Escape` to the HUD instead of emitting a panel `Action::Resume`.
    fn queue_hud(&mut self, ctx: &egui::Context, navs: &[Nav]) {
        let _ = self.queue_inner(ctx, navs, false, true);
    }

    fn queue_inner(
        &mut self,
        ctx: &egui::Context,
        navs: &[Nav],
        halted: bool,
        hud: bool,
    ) -> Option<Action> {
        let focused = ctx.memory(egui::Memory::focused);
        let popup = egui::Popup::is_any_open(ctx);
        // A number's box or a text box keeps the arrows to itself: there left and right step the
        // number (egui's up and down arrows).
        let editing = ctx.text_edit_focused();
        let mut tabbed = false;
        for &n in navs {
            let (key, modifiers) = match n {
                // Up and down go through the widgets in their order (egui's Tab), so every one is
                // reached and none keeps the focus to itself.
                Nav::Up => (egui::Key::Tab, egui::Modifiers::SHIFT),
                Nav::Down => (egui::Key::Tab, egui::Modifiers::NONE),
                Nav::Left if editing => (egui::Key::ArrowDown, egui::Modifiers::NONE),
                Nav::Right if editing => (egui::Key::ArrowUp, egui::Modifiers::NONE),
                Nav::Left => (egui::Key::ArrowLeft, egui::Modifiers::NONE),
                Nav::Right => (egui::Key::ArrowRight, egui::Modifiers::NONE),
                Nav::Activate => {
                    if !popup {
                        self.opener = focused;
                    } else if focused != self.opener {
                        // An entry: picked, then the drop-down closes.
                        self.close_popup = true;
                    }
                    (egui::Key::Enter, egui::Modifiers::NONE)
                }
                Nav::Back if popup => {
                    self.close_popup = true;
                    continue;
                }
                Nav::Back | Nav::Close if hud => (egui::Key::Escape, egui::Modifiers::NONE),
                Nav::Back | Nav::Close => {
                    if !halted {
                        // Discard any keys queued earlier in this same poll (e.g. A+Start) so
                        // they cannot activate a control the next time the panel opens.
                        self.clear();
                        return Some(Action::Resume);
                    }
                    continue;
                }
            };
            // With nothing focused, a direction focuses the first widget (egui moves the focus by
            // the arrows only from a widget that has it).
            let (key, modifiers) =
                if focused.is_none() && !matches!(key, egui::Key::Enter | egui::Key::Escape) {
                    if tabbed {
                        continue;
                    }
                    tabbed = true;
                    (egui::Key::Tab, egui::Modifiers::NONE)
                } else {
                    (key, modifiers)
                };
            for pressed in [true, false] {
                self.pending.push(egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers,
                });
            }
        }
        None
    }

    /// Whether the next frame has moves to take.
    fn any(&self) -> bool {
        !self.pending.is_empty() || self.close_popup
    }

    /// Discards queued pad navigation keys and popup close state (e.g. when closing the panel).
    fn clear(&mut self) {
        self.pending.clear();
        self.close_popup = false;
        self.opener = None;
    }

    /// After a frame with a controller's B, or A on a drop-down's entry: the drop-down closes and
    /// its button has the focus again.
    fn after(&mut self, ctx: &egui::Context) {
        if std::mem::take(&mut self.close_popup) {
            egui::Popup::close_all(ctx);
            if let Some(id) = self.opener {
                ctx.memory_mut(|m| m.request_focus(id));
            }
        }
    }
}

impl Window {
    pub fn new(gpu: &Gpu, shown: &Shown) -> Window {
        let mut painter = Painter::new(gpu, shown.format());
        painter.clear = false;
        let state = egui_winit::State::new(
            painter.ctx.clone(),
            egui::ViewportId::ROOT,
            &*shown.window,
            Some(shown.window.scale_factor() as f32),
            None,
            Some(gpu.device.limits().max_texture_dimension_2d as usize),
        );
        shown.window.request_redraw();
        Window {
            painter,
            state,
            repaint_at: None,
            keys: PadKeys::default(),
        }
    }

    /// Updates focus-ring and controller-footer mode for a window input event.
    fn apply_window_input_mode(
        focus_ring: &mut bool,
        pad_active: &mut bool,
        event: &winit::event::WindowEvent,
    ) {
        use winit::event::WindowEvent as E;
        use winit::keyboard::{KeyCode, PhysicalKey};
        match event {
            E::KeyboardInput { event: k, .. } => {
                *pad_active = false;
                if matches!(
                    k.physical_key,
                    PhysicalKey::Code(
                        KeyCode::Tab
                            | KeyCode::ArrowUp
                            | KeyCode::ArrowDown
                            | KeyCode::ArrowLeft
                            | KeyCode::ArrowRight
                    )
                ) {
                    *focus_ring = true;
                }
            }
            E::MouseInput { .. } | E::MouseWheel { .. } => {
                *focus_ring = false;
                *pad_active = false;
            }
            _ => {}
        }
    }

    /// Hands a window event to egui, asking for a frame if egui wants one. The keys that move
    /// the focus ring it; the mouse's buttons and wheel take the ring away; any keyboard or mouse
    /// input clears controller-footer mode.
    pub fn event(&mut self, shown: &Shown, event: &winit::event::WindowEvent) {
        Self::apply_window_input_mode(
            &mut self.painter.focus_ring,
            &mut self.painter.pad_active,
            event,
        );
        if self.state.on_window_event(&shown.window, event).repaint {
            shown.window.request_redraw();
        }
    }

    /// Whether a drop-down is open (Escape closes it rather than quitting).
    pub fn popup_open(&self) -> bool {
        self.painter.ctx.any_popup_open()
    }

    /// A controller's moves in the panel, for its next frame; what the panel then does (B with
    /// no drop-down open, and Start, resume unless Melee stopped, `halted`, which only a
    /// restart leaves).
    pub fn pad(&mut self, shown: &Shown, navs: &[Nav], halted: bool) -> Option<Action> {
        if navs.is_empty() {
            return None;
        }
        let action = self.keys.queue(&self.painter.ctx, navs, halted);
        self.painter.focus_ring = true;
        self.painter.pad_active = true;
        shown.window.request_redraw();
        action
    }

    /// Routes controller navigation into an interactive HUD window, turning `Back` / `Close` into
    /// `egui::Key::Escape` when no popup is open.
    pub fn pad_hud(&mut self, shown: &Shown, navs: &[Nav]) {
        if navs.is_empty() {
            return;
        }
        self.keys.queue_hud(&self.painter.ctx, navs);
        self.painter.focus_ring = true;
        self.painter.pad_active = true;
        shown.window.request_redraw();
    }

    /// A wait's meter to draw from the next frame on, over the panel or over black.
    pub fn set_wait(&mut self, wait: Option<View>) {
        self.painter.wait = wait;
    }

    /// Whether the meter's Cancel was pressed since the last call.
    pub fn take_cancel(&mut self) -> bool {
        std::mem::take(&mut self.painter.cancel)
    }

    /// Clears the window to black, as a console's screen is while it powers on, with the wait's
    /// meter over it ([`Window::set_wait`]).
    pub fn black(&mut self, gpu: &Gpu, shown: &mut Shown) {
        let input = self.state.take_egui_input(&shown.window);
        let mut out = self.painter.run_wait(input);
        let platform = std::mem::take(&mut out.platform_output);
        self.state.handle_platform_output(&shown.window, platform);
        let delay = out
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .map_or(Duration::MAX, |v| v.repaint_delay);
        let (immediate, repaint_at) =
            next_repaint_at(Instant::now(), delay, self.painter.font_wakeup_at);
        self.repaint_at = repaint_at;
        let painter = &mut self.painter;
        painter.clear = true;
        let mut out = Some(out);
        shown.paint(gpu, |view, w, h| {
            if let Some(out) = out.take() {
                painter.paint(gpu, out, view, w, h);
            }
        });
        if let Some(out) = out {
            painter.defer_deltas(out.textures_delta);
        }
        painter.clear = false;
        if immediate || std::mem::take(&mut self.painter.fonts_dirty) {
            shown.window.request_redraw();
        }
    }

    /// Discards any queued controller navigation keys when closing the panel.
    pub fn clear_pad_keys(&mut self) {
        self.keys.clear();
    }

    /// Runs one egui frame for `panel` with extra tabs and hooks supplied by `ext` and returns
    /// `(action, output)` without presenting yet, so live unpaused gameplay can composite the
    /// panel over the live game frame in a single swapchain present.
    pub fn prepare_with_ext(
        &mut self,
        shown: &Shown,
        panel: &mut Panel,
        ext: &mut dyn crate::ext::Extension,
    ) -> (Option<Action>, egui::FullOutput) {
        let mut input = self.state.take_egui_input(&shown.window);
        let padded = self.keys.any();
        input.events.append(&mut self.keys.pending);
        let (action, mut out) = self.painter.run_with_ext(panel, input, ext);
        self.keys.after(&self.painter.ctx);
        if padded || std::mem::take(&mut self.painter.fonts_dirty) {
            // The frame after a move scrolls the newly focused widget into view; a font change
            // after `run_panel` (e.g. picking a language) needs a fresh frame to apply it.
            shown.window.request_redraw();
        }
        let platform = std::mem::take(&mut out.platform_output);
        self.state.handle_platform_output(&shown.window, platform);
        let delay = out
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .map_or(Duration::MAX, |v| v.repaint_delay);
        let (immediate, repaint_at) =
            next_repaint_at(Instant::now(), delay, self.painter.font_wakeup_at);
        if immediate {
            shown.window.request_redraw();
        }
        self.repaint_at = repaint_at;
        (action, out)
    }

    /// Runs one interactive egui HUD frame (`Extension::paint_hud`) with full window keyboard,
    /// clipboard, pointer, and controller-navigation input, returning `(output, wants_keyboard,
    /// wants_pointer)` so the caller can composite it over Melee and keep consumed keyboard/pad
    /// input out of the simulation.
    pub fn prepare_hud(
        &mut self,
        shown: &Shown,
        mut draw: impl FnMut(&egui::Context),
    ) -> (egui::FullOutput, bool, bool) {
        if self.painter.system_fonts {
            crate::fonts::sync(&self.painter.ctx, &mut self.painter.fonts);
        }
        let mut input = self.state.take_egui_input(&shown.window);
        let padded = self.keys.any();
        input.events.append(&mut self.keys.pending);
        let ring_it = self.painter.focus_ring;
        let pad_mode = self.painter.pad_active;
        self.painter.ctx.data_mut(|d| {
            d.insert_temp(follow_id(), ring_it);
            d.insert_temp(pad_active_id(), pad_mode);
        });
        let mut out = self.painter.ctx.run_ui(input, |ui| {
            draw(ui.ctx());
            if ring_it {
                ring(ui.ctx());
            }
        });
        self.keys.after(&self.painter.ctx);
        if padded || std::mem::take(&mut self.painter.fonts_dirty) {
            shown.window.request_redraw();
        }
        let platform = std::mem::take(&mut out.platform_output);
        self.state.handle_platform_output(&shown.window, platform);
        let wants_keyboard = self.painter.ctx.egui_wants_keyboard_input();
        let wants_pointer = self.painter.ctx.egui_wants_pointer_input();
        let delay = out
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .map_or(Duration::MAX, |v| v.repaint_delay);
        let (immediate, repaint_at) =
            next_repaint_at(Instant::now(), delay, self.painter.font_wakeup_at);
        if immediate {
            shown.window.request_redraw();
        }
        self.repaint_at = repaint_at;
        (out, wants_keyboard, wants_pointer)
    }

    /// Paints a prepared egui output (`Window::prepare`) over an existing swapchain `view`.
    pub fn paint_over(
        &mut self,
        gpu: &Gpu,
        out: egui::FullOutput,
        view: &wgpu::TextureView,
        w: u32,
        h: u32,
    ) -> Option<wgpu::SubmissionIndex> {
        self.painter.clear = false;
        self.painter.paint(gpu, out, view, w, h)
    }

    /// Preserves texture deltas if a prepared frame was not painted (e.g. skipped swapchain acquire).
    pub fn defer_deltas(&mut self, deltas: egui::TexturesDelta) {
        self.painter.defer_deltas(deltas);
    }

    /// Paints a prepared panel frame in the window over `under` (the last frame shown, else black).
    pub fn paint_prepared(
        &mut self,
        gpu: &Gpu,
        shown: &mut Shown,
        out: egui::FullOutput,
        under: Option<&melee_gpu::Frame>,
    ) {
        let mut pending = Some(out);
        let painter = &mut self.painter;
        match under {
            Some(frame) => {
                let _ = shown.present(gpu, frame, None, None, None, |view, w, h| {
                    pending
                        .take()
                        .and_then(|out| painter.paint(gpu, out, view, w, h))
                });
            }
            None => {
                painter.clear = true;
                shown.paint(gpu, |view, w, h| {
                    if let Some(out) = pending.take() {
                        painter.paint(gpu, out, view, w, h);
                    }
                });
                painter.clear = false;
            }
        }
        if let Some(unpainted) = pending {
            painter.defer_deltas(unpainted.textures_delta);
        }
        if std::mem::take(&mut self.painter.fonts_dirty) {
            shown.window.request_redraw();
        }
    }
}

/// Draws the panel offscreen at `size` and saves it as a PNG, without a window, over `under`
/// (a frame presented as the window presents it) or black. With `wait`, the panel has a wait's
/// meter over it.
#[cfg(test)]
pub fn shot(
    gpu: &Gpu,
    panel: &mut Panel,
    wait: Option<View>,
    under: Option<&melee_gpu::Frame>,
    size: (u32, u32),
    path: &Path,
) -> std::io::Result<()> {
    let mut noop = crate::ext::NoopExtension;
    shot_with_ext(gpu, panel, wait, under, size, path, &mut noop)
}

pub fn shot_with_ext(
    gpu: &Gpu,
    panel: &mut Panel,
    wait: Option<View>,
    under: Option<&melee_gpu::Frame>,
    size: (u32, u32),
    path: &Path,
    ext: &mut dyn crate::ext::Extension,
) -> std::io::Result<()> {
    let (w, h) = size;
    let max_dim = gpu.device.limits().max_texture_dimension_2d;
    if w == 0 || h == 0 || w > max_dim || h > max_dim {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("screenshot size {w}x{h} exceeds GPU 2D texture limit ({max_dim}x{max_dim})"),
        ));
    }
    let row = w
        .checked_mul(4)
        .and_then(|b| b.checked_next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT))
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "screenshot row size overflow",
            )
        })?;
    let buf_size = u64::from(row).checked_mul(u64::from(h)).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "screenshot buffer size overflow",
        )
    })?;
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("panel shot"),
        size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    // Ensure the active language's CJK font (if any) is loaded before taking a panel screenshot.
    if let Some(script) = crate::text::script() {
        crate::fonts::want(script);
    }
    let mut painter = Painter::new(gpu, format);
    painter.wait = wait;
    let under = under.and_then(|f| f.texture.as_ref());
    let blit = under.map(|_| crate::present::Blit::new(gpu, format));
    painter.clear = under.is_none();
    let paint = |painter: &mut Painter, out| {
        if let (Some(b), Some(t)) = (&blit, under) {
            b.draw(gpu, Some(t), &view, w, h);
        }
        painter.paint(gpu, out, &view, w, h);
    };
    // The screen in points, as egui-winit gives it in a window.
    let zoom = ZOOM;
    let input = || egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(w as f32, h as f32) / zoom,
        )),
        ..Default::default()
    };
    // egui lays a new panel out over a couple of frames; the textures each frame adds are kept.
    // The Recordings tab's rows are read meanwhile, for up to a few seconds.
    let until = Instant::now() + Duration::from_secs(5);
    for i in 0.. {
        let (_, out) = painter.run_with_ext(panel, input(), ext);
        paint(&mut painter, out);
        // A meter fades in over a few frames.
        let settled = i >= if painter.wait.is_some() { 30 } else { 1 };
        if settled && (!panel.recordings.reading() || Instant::now() > until) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let (_, out) = painter.run_with_ext(panel, input(), ext);
    paint(&mut painter, out);
    let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("panel shot"),
        size: buf_size,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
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
        wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
    );
    {
        let _g = melee_gpu::lost::guard(melee_gpu::lost::Op::QueueSubmit);
        gpu.queue.submit([encoder.finish()]);
    }
    buffer.slice(..).map_async(wgpu::MapMode::Read, |_| {});
    let _ = melee_gpu::lost::wait(&gpu.device);
    let bytes = buffer
        .slice(..)
        .get_mapped_range()
        .map_err(|e| std::io::Error::other(format!("{e:?}")))?;
    let rgba: Vec<u8> = bytes
        .chunks(row as usize)
        .flat_map(|r| &r[..4 * w as usize])
        .copied()
        .collect();
    let file = std::io::BufWriter::new(std::fs::File::create(path)?);
    let mut encoder = png::Encoder::new(file, w, h);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header()?.write_image_data(&rgba)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::front::{Settings, Tab};
    use egui::accesskit;
    use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};

    /// The panel in an egui context of its own, without a GPU, worked from a controller as the
    /// window works it.
    struct Harness {
        ctx: egui::Context,
        panel: Panel,
        keys: PadKeys,
        /// The last frame's widgets as accesskit gives them (all of them while accesskit is on).
        nodes: BTreeMap<u64, accesskit::Node>,
    }

    impl Harness {
        fn new(tab: Tab) -> Harness {
            let ctx = egui::Context::default();
            ctx.set_zoom_factor(ZOOM);
            ctx.enable_accesskit();
            let mut settings = Settings::default();
            // Empty folders of its own for the Recordings tab and the PhobGCC profiles, rather
            // than the player's.
            static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("melee-hd-pad-ui-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            settings.recordings = dir.display().to_string();
            let mut panel = Panel::new(settings, "Melee.iso".into());
            panel.tab = tab;
            panel.phob = crate::phob_ui::PhobPanel::load(dir.join("phob"));
            // The Controllers tab's devices: the keyboard (on the box layout, with its Melee
            // options and a custom air dodge's numbers showing), a controller on the adapter's
            // first port (its PhobGCC section), and two boxes, one read as a box and one with
            // its box reading off (its "No deadzone, exact" showing), as `Inputs::look` gives
            // them.
            let boxes = [0, 1].map(|nth| melee_input::DeviceId::Box {
                vendor: 0x2e8a,
                product: 0x000a,
                nth,
            });
            let c = &mut panel.settings.controllers;
            c.set_box_layout(
                &melee_input::DeviceId::Keyboard,
                Some(melee_input::boxes::BoxKeys::default()),
            );
            let mut o = melee_input::boxes::BoxOptions::default();
            o.melee.custom_airdodge = Some((51, 30));
            c.set_box_options(&melee_input::DeviceId::Keyboard, o);
            c.set_box_reading(&boxes[1], false);
            panel.controllers.devices = vec![
                melee_input::DeviceInfo {
                    id: melee_input::DeviceId::Keyboard,
                    name: "Keyboard".into(),
                    connected: true,
                    port: Some(1),
                },
                melee_input::DeviceInfo {
                    id: melee_input::DeviceId::Adapter(0),
                    name: "GameCube adapter, port 1".into(),
                    connected: true,
                    port: Some(0),
                },
                melee_input::DeviceInfo {
                    id: boxes[0].clone(),
                    name: "Box controller (HayBox DInput)".into(),
                    connected: true,
                    port: Some(2),
                },
                melee_input::DeviceInfo {
                    id: boxes[1].clone(),
                    name: "Pico gamepad".into(),
                    connected: true,
                    port: Some(3),
                },
            ];
            let mut h = Harness {
                ctx,
                panel,
                keys: PadKeys::default(),
                nodes: BTreeMap::new(),
            };
            for _ in 0..3 {
                h.frame();
            }
            h
        }

        fn frame(&mut self) -> Option<Action> {
            let mut input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1280.0, 800.0) / ZOOM,
                )),
                ..Default::default()
            };
            input.events.append(&mut self.keys.pending);
            let (action, _, out) = run_panel(
                &self.ctx,
                &mut self.panel,
                input,
                true,
                true,
                true,
                None,
                &mut crate::ext::NoopExtension,
            );
            self.keys.after(&self.ctx);
            if let Some(u) = out.platform_output.accesskit_update {
                self.nodes = u.nodes.into_iter().map(|(id, n)| (id.0, n)).collect();
            }
            action
        }

        /// The focusable widgets the last frame laid out: accesskit's nodes with a focus
        /// action, not disabled.
        fn focusable(&self) -> BTreeSet<u64> {
            (self.nodes.iter())
                .filter(|(_, n)| n.supports_action(accesskit::Action::Focus) && !n.is_disabled())
                .map(|(id, _)| *id)
                .collect()
        }

        /// What a widget is, for a failure's message.
        fn describe(&self, id: u64) -> String {
            match self.nodes.get(&id) {
                Some(n) => format!(
                    "{:?} {:?}",
                    n.role(),
                    n.label().or(n.value()).unwrap_or_default()
                ),
                None => format!("{id:x}"),
            }
        }

        /// The controller's moves, then two frames (the second scrolls the focus into view).
        fn press(&mut self, navs: &[Nav]) -> Option<Action> {
            let mut action = self.keys.queue(&self.ctx, navs, false);
            for _ in 0..2 {
                action = self.frame().or(action);
            }
            action
        }

        fn focused(&self) -> Option<egui::Id> {
            self.ctx.memory(egui::Memory::focused)
        }

        fn focus(&mut self, id: egui::Id) {
            self.ctx.memory_mut(|m| m.request_focus(id));
            self.frame();
        }

        /// Whether the focus is on a widget of `role` labelled or valued `text`.
        fn on(&self, role: accesskit::Role, text: &str) -> bool {
            self.focused()
                .and_then(|id| self.nodes.get(&id.accesskit_id().0))
                .is_some_and(|n| {
                    n.role() == role && (n.value() == Some(text) || n.label() == Some(text))
                })
        }

        /// Down until the focus is on a widget of `role` labelled or valued `text`.
        fn down_to(&mut self, role: accesskit::Role, text: &str) {
            for _ in 0..60 {
                if self.on(role, text) {
                    return;
                }
                self.press(&[Nav::Down]);
            }
            panic!("no {role:?} {text:?} reached going down");
        }

        /// Down until the focus is on a widget of `role`.
        fn down_to_role(&mut self, role: accesskit::Role) {
            for _ in 0..60 {
                let n = self
                    .focused()
                    .and_then(|id| self.nodes.get(&id.accesskit_id().0));
                if n.is_some_and(|n| n.role() == role) {
                    return;
                }
                self.press(&[Nav::Down]);
            }
            panic!("no {role:?} reached going down");
        }
    }

    /// From nothing focused, the controller's directions reach every widget that can take the
    /// focus, on each tab: the D-pad and stick alone get anywhere in the panel.
    #[test]
    fn every_widget_is_reached_by_the_controller() {
        for (tab, name) in Tab::ALL {
            let mut h = Harness::new(tab);
            h.press(&[Nav::Down]);
            if tab == Tab::Controllers {
                // Open the offline Software PhobGCC profile editor and create a profile from the
                // controller so all PhobGCC sliders are laid out, then restart the walk from the
                // first widget.
                h.down_to(
                    accesskit::Role::Button,
                    crate::text::Text::OfflinePhobProfiles.get(),
                );
                h.press(&[Nav::Activate]);
                h.down_to(
                    accesskit::Role::Button,
                    crate::text::Text::PhobNewProfile.get(),
                );
                h.press(&[Nav::Activate]);
                assert!(
                    h.nodes
                        .values()
                        .any(|n| n.role() == accesskit::Role::Slider),
                    "the offline PhobGCC profile editor's sliders show"
                );
                if let Some(on) = h.focused() {
                    h.ctx.memory_mut(|m| m.surrender_focus(on));
                }
                h.frame();
                h.press(&[Nav::Down]);
            }
            let first = h.focused().expect("a direction focuses the first widget");
            let mut seen = HashSet::from([first]);
            let mut queue = VecDeque::from([first]);
            while let Some(id) = queue.pop_front() {
                assert!(
                    seen.len() <= 4 * h.focusable().len() + 50,
                    "{name}: the walk keeps finding new widgets: {:?}",
                    (seen.iter())
                        .map(|id| h.describe(id.accesskit_id().0))
                        .collect::<Vec<_>>()
                );
                for d in [Nav::Up, Nav::Down, Nav::Left, Nav::Right] {
                    h.focus(id);
                    h.press(&[d]);
                    if let Some(to) = h.focused()
                        && seen.insert(to)
                    {
                        queue.push_back(to);
                    }
                }
            }
            assert_eq!(h.panel.tab, tab, "moving the focus never changes the tab");
            let reached: BTreeSet<u64> = seen.iter().map(|id| id.accesskit_id().0).collect();
            let focusable = h.focusable();
            let missed: Vec<String> = (focusable.iter())
                .filter(|id| !reached.contains(id))
                .map(|&id| h.describe(id))
                .collect();
            assert!(
                focusable.len() > 3,
                "{name}: only {} focusable widgets",
                focusable.len()
            );
            assert!(
                missed.is_empty(),
                "{name}: {} of {} widgets never reached: {missed:?}",
                missed.len(),
                focusable.len()
            );
            // Down alone walks them all, in order, back round to the first.
            h.focus(first);
            let mut walked = BTreeSet::from([first.accesskit_id().0]);
            for _ in 0..2 * focusable.len() {
                h.press(&[Nav::Down]);
                match h.focused() {
                    Some(id) if id == first => break,
                    Some(id) => walked.insert(id.accesskit_id().0),
                    None => panic!("{name}: down lost the focus"),
                };
            }
            assert_eq!(h.focused(), Some(first), "{name}: down comes back round");
            assert!(
                focusable.is_subset(&walked),
                "{name}: down alone missed {:?}",
                (focusable.difference(&walked))
                    .map(|&id| h.describe(id))
                    .collect::<Vec<_>>()
            );
            eprintln!("{name}: all {} widgets reached", focusable.len());
        }
    }

    /// From a controller, selecting P2 (Keyboard) exposes its Melee options for A and left/right,
    /// and selecting P3 (Box) lets A turn its box reading off so "No deadzone, exact" shows.
    #[test]
    fn the_box_switch_and_options_work_from_a_controller() {
        use melee_input::DeviceId;
        let mut h = Harness::new(Tab::Controllers);
        let first = DeviceId::Box {
            vendor: 0x2e8a,
            product: 0x000a,
            nth: 0,
        };
        h.press(&[Nav::Down]);
        // Inspect Port 2 (Keyboard with box layout).
        h.down_to(accesskit::Role::Button, "P2");
        h.press(&[Nav::Activate]);
        h.down_to(
            accesskit::Role::CheckBox,
            crate::text::Text::CrouchWalk.get(),
        );
        h.press(&[Nav::Activate]);
        let k = DeviceId::Keyboard;
        assert!(
            h.panel
                .settings
                .controllers
                .box_options(&k)
                .melee
                .crouch_walk_os
        );
        h.press(&[Nav::Down]);
        assert!(h.on(
            accesskit::Role::CheckBox,
            crate::text::Text::Ledgedash.get()
        ));
        h.press(&[Nav::Activate]);
        let o = h.panel.settings.controllers.box_options(&k);
        assert!(o.melee.disable_ledgedash_socd_override);
        // The air dodge's x, one unit up.
        h.down_to_role(accesskit::Role::SpinButton);
        h.press(&[Nav::Right]);
        let o = h.panel.settings.controllers.box_options(&k);
        assert_eq!(o.melee.custom_airdodge, Some((52, 30)));
        // Switch to Port 3 (HayBox DInput).
        let focused = h.focused().unwrap();
        h.ctx.memory_mut(|m| m.surrender_focus(focused));
        h.frame();
        h.press(&[Nav::Down]);
        h.down_to(accesskit::Role::Button, "P3");
        h.press(&[Nav::Activate]);
        h.down_to(
            accesskit::Role::CheckBox,
            crate::text::Text::BoxReading.get(),
        );
        assert!(h.panel.settings.controllers.reads_box(&first));
        h.press(&[Nav::Activate]);
        let c = &h.panel.settings.controllers;
        assert!(!c.reads_box(&first));
        h.press(&[Nav::Down]);
        assert!(
            h.on(accesskit::Role::CheckBox, crate::text::Text::Exact.get()),
            "the box read as a gamepad can read exact"
        );
    }

    /// A on a drop-down opens it, a direction goes into it, A on an entry picks it, the
    /// drop-down closes and its button has the focus again; B closes it without picking.
    #[test]
    fn a_drop_down_works_from_a_controller() {
        let mut h = Harness::new(Tab::Advanced);
        assert!(h.panel.settings.fast_renderer);
        h.press(&[Nav::Down]);
        h.down_to(accesskit::Role::ComboBox, "Fast");
        let button = h.focused();
        h.press(&[Nav::Activate]);
        assert!(egui::Popup::is_any_open(&h.ctx), "A opens the drop-down");
        assert_eq!(h.focused(), button);
        // Its entries, Fast then Exact, come next going down.
        h.down_to(accesskit::Role::Button, "Exact");
        assert!(egui::Popup::is_any_open(&h.ctx));
        h.press(&[Nav::Activate]);
        assert!(!h.panel.settings.fast_renderer, "A on an entry picks it");
        assert!(
            !egui::Popup::is_any_open(&h.ctx),
            "picking closes the drop-down"
        );
        assert_eq!(h.focused(), button, "the focus is back on its button");
        // B closes it without picking.
        h.press(&[Nav::Activate]);
        assert!(egui::Popup::is_any_open(&h.ctx));
        h.press(&[Nav::Down]);
        assert_eq!(
            h.press(&[Nav::Back]),
            None,
            "B in a drop-down doesn't resume"
        );
        assert!(!egui::Popup::is_any_open(&h.ctx));
        assert_eq!(h.focused(), button);
        assert!(!h.panel.settings.fast_renderer);
    }

    #[test]
    fn disc_speed_combo_with_cli_override_marks_saved_option_click_as_edit() {
        use melee_sim::audio::clock::DiscSpeed;

        let mut h = Harness::new(Tab::AudioGame);
        h.panel.settings.disc_speed = DiscSpeed::Drive;
        h.panel.cli_disc_speed = Some(DiscSpeed::FastFlat);
        h.panel.running_disc_speed = DiscSpeed::FastFlat;
        h.panel.disc_speed_edited = false;
        h.frame();

        // Effective next-boot speed is `FastFlat` (matching running), so no misleading restart
        // notice appears before editing and saved `Drive` stays untouched.
        assert!(!h.panel.game_needs_restart());
        assert_eq!(h.panel.next_boot_disc_speed(), DiscSpeed::FastFlat);
        assert_eq!(h.panel.settings.disc_speed, DiscSpeed::Drive);

        // Open the Disc speed ComboBox (displaying effective `FastFlat` as `Fast`) and explicitly
        // select the already-saved `Drive` option: must mark `disc_speed_edited = true` and show
        // the restart notice.
        h.press(&[Nav::Down]);
        h.down_to(
            accesskit::Role::ComboBox,
            crate::text::Text::DiscSpeedFast.get(),
        );
        h.press(&[Nav::Activate]);
        assert!(egui::Popup::is_any_open(&h.ctx));
        h.down_to(
            accesskit::Role::Button,
            crate::text::Text::DiscSpeedConsole.get(),
        );
        h.press(&[Nav::Activate]);
        assert!(
            h.panel.disc_speed_edited,
            "clicking the already-saved Drive option under a CLI override must mark edited"
        );
        assert_eq!(h.panel.settings.disc_speed, DiscSpeed::Drive);
        assert_eq!(h.panel.next_boot_disc_speed(), DiscSpeed::Drive);
        assert!(h.panel.game_needs_restart());
    }

    /// Left and right step a slider, and its number's box, which keeps the focus while up and
    /// down still leave it.
    #[test]
    fn left_and_right_step_sliders_and_numbers() {
        // Added delay slider on Advanced.
        let mut h = Harness::new(Tab::Advanced);
        h.press(&[Nav::Down]);
        h.down_to(
            accesskit::Role::ComboBox,
            crate::present::Present::Mailbox.name(),
        );
        h.down_to_role(accesskit::Role::Slider);
        let delay = h.panel.settings.added_delay;
        h.press(&[Nav::Right]);
        h.press(&[Nav::Right]);
        h.press(&[Nav::Left]);
        assert_eq!(h.panel.settings.added_delay, delay + 1);
        // Its box, next going down.
        h.press(&[Nav::Down]);
        let boxed = h.focused();
        h.press(&[Nav::Right]);
        assert_eq!(h.panel.settings.added_delay, delay + 2);
        assert_eq!(h.focused(), boxed);
        h.press(&[Nav::Down]);
        assert_ne!(h.focused(), boxed, "down leaves a number's box");
        h.press(&[Nav::Up]);
        assert_eq!(h.focused(), boxed, "up comes back to it");
        assert_eq!(
            h.panel.settings.added_delay,
            delay + 2,
            "and leaving it keeps the value"
        );
        // The Volume slider on Audio & Game.
        let mut h = Harness::new(Tab::AudioGame);
        h.press(&[Nav::Down]);
        h.down_to_role(accesskit::Role::Slider);
        let volume = h.panel.settings.volume;
        h.press(&[Nav::Left]);
        h.press(&[Nav::Left]);
        assert!(h.panel.settings.volume < volume);
        // Its box, next going down.
        h.press(&[Nav::Down]);
        assert!(!h.on(accesskit::Role::Slider, ""), "down leaves the slider");
        let volume = h.panel.settings.volume;
        h.press(&[Nav::Right]);
        assert_eq!(h.panel.settings.volume, volume + 1, "right steps its box");
    }

    /// B and Start resume Melee, unless it stopped; A on a tab's name shows that tab.
    #[test]
    fn b_and_start_close_the_panel_unless_melee_stopped() {
        let mut h = Harness::new(Tab::Display);
        assert_eq!(h.press(&[Nav::Back]), Some(Action::Resume));
        assert_eq!(h.press(&[Nav::Close]), Some(Action::Resume));
        let mut k = PadKeys::default();
        assert_eq!(k.queue(&h.ctx, &[Nav::Back, Nav::Close], true), None);
        h.press(&[Nav::Down]);
        assert!(h.focused().is_some());
        h.press(&[Nav::Right]);
        h.press(&[Nav::Activate]);
        assert_eq!(h.panel.tab, Tab::AudioGame, "A on a tab's name shows it");
    }

    #[test]
    fn paused_settings_schedules_bounded_wakeup_for_pending_cjk_font_load_and_hold_expiry() {
        use crate::fonts::Script;

        let now = Instant::now();
        let no_hold = [None; 3];

        // While a lazy CJK font load is in flight and egui is completely idle (`Duration::MAX`),
        // `next_repaint_at` schedules a bounded ~50 ms wakeup so newly loaded CJK glyphs appear
        // without waiting for another input event.
        let loading_wakeup =
            font_wakeup_deadline(now, true, None, Script::Japanese.bit(), &no_hold, false);
        assert_eq!(loading_wakeup, Some(now + FONT_LOAD_POLL));
        assert_eq!(
            next_repaint_at(now, Duration::MAX, loading_wakeup),
            (false, Some(now + FONT_LOAD_POLL))
        );
        // A faster egui animation delay wins over the 50 ms font-load poll; a slower egui delay
        // yields to the 50 ms font-load poll.
        assert_eq!(
            next_repaint_at(now, Duration::from_millis(16), loading_wakeup),
            (false, Some(now + Duration::from_millis(16)))
        );
        assert_eq!(
            next_repaint_at(now, Duration::from_millis(500), loading_wakeup),
            (false, Some(now + FONT_LOAD_POLL))
        );

        // Once loading finishes and the CJK text leaves view, schedule a wakeup at the earliest
        // 5-second font-hold expiry so the idle panel releases the font cleanly.
        let seen_jp = now - Duration::from_secs(2);
        let seen_kr = now - Duration::from_secs(1);
        let mut hold = [None; 3];
        hold[Script::Japanese as usize] = Some(seen_jp);
        hold[Script::Korean as usize] = Some(seen_kr);
        let expiry = font_wakeup_deadline(now, false, None, 0, &hold, false);
        assert_eq!(expiry, Some(seen_jp + TEXT_FONT_HOLD));
        assert_eq!(
            next_repaint_at(now, Duration::MAX, expiry),
            (false, Some(seen_jp + TEXT_FONT_HOLD))
        );

        // On-screen text and the active UI language script do not schedule redundant expiry wakes.
        assert_eq!(
            font_wakeup_deadline(
                now,
                false,
                Some(Script::Korean),
                Script::Japanese.bit(),
                &hold,
                false,
            ),
            None
        );
        // Immediate egui redraw requests still trigger an immediate redraw.
        assert_eq!(
            next_repaint_at(now, Duration::ZERO, loading_wakeup),
            (true, loading_wakeup)
        );
    }

    #[test]
    fn cjk_font_completion_race_between_sync_and_loading_never_drops_wakeup() {
        use std::cell::Cell;

        // Interleaving 1 (the exact race): font load is in flight during the initial `loading()`
        // and first `sync()`, then finishes right between the first `sync()` and the second
        // `loading()` check (`finish_async` bumps revision before clearing `loading`).
        // `sync_fonts_after_frame` MUST catch the newly available revision immediately via the
        // follow-up `sync()` so an idle paused panel never stays on missing glyphs.
        let rev = Cell::new(1u32);
        let seen = Cell::new(1u32);
        let in_flight = Cell::new(true);
        let sync_calls = Cell::new(0u32);
        let (changed, still_loading) = sync_fonts_after_frame(
            || {
                let n = sync_calls.get() + 1;
                sync_calls.set(n);
                let cur = rev.get();
                let updated = seen.get() != cur;
                seen.set(cur);
                if n == 1 {
                    // Simulate background font worker completing right after the first `sync()`
                    // observed the old revision: bumps revision, then clears `loading`.
                    rev.set(2);
                    in_flight.set(false);
                }
                updated
            },
            || in_flight.get(),
        );
        assert!(
            changed,
            "completed font revision must be applied immediately"
        );
        assert!(!still_loading);
        assert_eq!(seen.get(), 2);
        assert_eq!(sync_calls.get(), 2);

        // Interleaving 2: worker completes BEFORE `sync_fonts_after_frame` starts (loading is
        // already false, revision already bumped). First `sync()` catches it immediately.
        let rev = Cell::new(2u32);
        let seen = Cell::new(1u32);
        let (changed, still_loading) = sync_fonts_after_frame(
            || {
                let cur = rev.get();
                let updated = seen.get() != cur;
                seen.set(cur);
                updated
            },
            || false,
        );
        assert!(changed);
        assert!(!still_loading);
        assert_eq!(seen.get(), 2);

        // Interleaving 3: worker is still loading after the check -> `still_loading` stays true so
        // `font_wakeup_deadline` schedules the bounded 50 ms poll.
        let (changed, still_loading) = sync_fonts_after_frame(|| false, || true);
        assert!(!changed);
        assert!(still_loading);

        // Interleaving 4: worker finished with no system font found on disk (revision unchanged,
        // loading cleared) -> cleanly stops polling without spurious redraws.
        let in_flight = Cell::new(true);
        let sync_calls = Cell::new(0u32);
        let (changed, still_loading) = sync_fonts_after_frame(
            || {
                let n = sync_calls.get() + 1;
                sync_calls.set(n);
                if n == 1 {
                    in_flight.set(false);
                }
                false
            },
            || in_flight.get(),
        );
        assert!(!changed);
        assert!(!still_loading);
        assert_eq!(sync_calls.get(), 2);
    }

    /// Painting an egui frame onto a lost GPU device must return `None` cleanly instead of
    /// panicking inside `egui_wgpu::Renderer::update_buffers` (`write_buffer_with` staging buffer
    /// failure), so `App::gpu_lost` can flush recordings and shut down gracefully.
    #[test]
    fn painter_returns_none_without_panicking_when_gpu_is_lost() {
        // Use the dedicated disposable test device so destroying it does not poison the shared
        // `Gpu::for_tests()` device used by parallel tests.
        let Some((instance, adapter)) = melee_gpu::testing::instance_and_adapter() else {
            return;
        };
        let Some((device, queue)) = melee_gpu::testing::device_to_lose() else {
            return;
        };
        let gpu = Gpu::with_device(instance, adapter, device, queue);
        let format = wgpu::TextureFormat::Bgra8Unorm;
        let mut painter = Painter::new_ascii(&gpu, format);
        let tex = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("lost paint test"),
            size: wgpu::Extent3d {
                width: 64,
                height: 64,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = tex.create_view(&Default::default());
        let (input, _) = crate::present::overlay_input(&painter.ctx, 64, 64, 1.0);
        let out = painter.ctx.run_ui(input, |ui| {
            ui.label("before device loss");
        });
        assert!(painter.paint(&gpu, out, &view, 64, 64).is_some());

        gpu.lost.lose(&gpu.device);
        let (input2, _) = crate::present::overlay_input(&painter.ctx, 64, 64, 1.0);
        let out2 = painter.ctx.run_ui(input2, |ui| {
            ui.label("after device loss");
        });
        assert!(painter.paint(&gpu, out2, &view, 64, 64).is_none());
    }

    /// Keyboard arrow/Tab navigation enables the focus ring while keeping the KB+M footer hint;
    /// only actual controller navigation switches the footer to `Controller: ...`.
    #[test]
    fn keyboard_focus_ring_keeps_keyboard_footer_separate_from_controller_hint() {
        let ctx = context();
        let mut panel = Panel::new(Settings::default(), String::new());
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0 / ZOOM, 720.0 / ZOOM),
            )),
            ..Default::default()
        };
        let collect_text = |out: &egui::FullOutput| -> String {
            out.shapes
                .iter()
                .filter_map(|cs| match &cs.shape {
                    egui::epaint::Shape::Text(t) => Some(t.galley.text()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n")
        };

        // Keyboard arrow navigation: focus ring ON, pad mode OFF -> KB+M footer stays shown.
        let mut noop = crate::ext::NoopExtension;
        let (_, _, kb_out) = run_panel(
            &ctx,
            &mut panel,
            input.clone(),
            true,
            true,
            false,
            None,
            &mut noop,
        );
        assert!(focus_ring(&ctx));
        assert!(!pad_active(&ctx));
        let kb_text = collect_text(&kb_out);
        assert!(kb_text.contains(crate::text::Text::Keys.get()));
        assert!(!kb_text.contains(crate::text::Text::PadKeys.get()));

        // Controller navigation: focus ring ON, pad mode ON -> Controller footer shows.
        let (_, _, pad_out) = run_panel(&ctx, &mut panel, input, true, true, true, None, &mut noop);
        assert!(focus_ring(&ctx));
        assert!(pad_active(&ctx));
        let pad_text = collect_text(&pad_out);
        assert!(pad_text.contains(crate::text::Text::PadKeys.get()));
        assert!(!pad_text.contains(crate::text::Text::Keys.get()));

        // Mouse input clears both focus ring and controller footer mode.
        let (mut ring, mut pad) = (true, true);
        Window::apply_window_input_mode(
            &mut ring,
            &mut pad,
            &winit::event::WindowEvent::MouseWheel {
                device_id: winit::event::DeviceId::dummy(),
                delta: winit::event::MouseScrollDelta::LineDelta(0.0, 1.0),
                phase: winit::event::TouchPhase::Moved,
            },
        );
        assert!(!ring && !pad);
    }

    #[test]
    fn hud_pad_back_and_close_deliver_escape_key_events() {
        let ctx = context();
        let mut keys = PadKeys::default();
        keys.queue_hud(&ctx, &[Nav::Back, Nav::Close]);
        assert_eq!(keys.pending.len(), 4);
        assert!(keys.pending.iter().all(|e| matches!(
            e,
            egui::Event::Key {
                key: egui::Key::Escape,
                ..
            }
        )));
    }
}
