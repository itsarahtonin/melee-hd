//! Live CRT-feel latency model, recommendation calculator, and stacked pipeline bar chart.
//!
//! Compares the player's detected/measured `melee-hd` pipeline against a real GameCube + NTSC
//! CRT (measured from controller poll to mid-screen photon: 16.68 ms console frame + VI flip,
//! plus 8.34 ms half-CRT scanout = 25.02 ms / 1.50 frames). Everything here is strictly host
//! presentation and UI; simulation state is untouched.

use crate::front::Settings;
use crate::jit::Timing;
use crate::pacing::Mode;
use crate::present::Present;
use crate::text::Text;

/// One 60 Hz Melee tick in milliseconds (1000 / 60).
pub const FRAME_MS: f64 = 1000.0 / 60.0;

/// Maximum fractional simulation delay in frames (0.95f; >= 1.0f uses integer `added_delay`).
pub const MAX_SIM_DELAY: f32 = 0.95;

/// Maximum editable estimated monitor panel lag (ms).
pub const MAX_PANEL_LAG_MS: f32 = 25.0;

/// Automatic estimated monitor processing / pixel-response lag (ms) derived from the detected
/// display refresh tier when `Settings::panel_lag_ms` is `None`.
pub fn auto_panel_lag_ms(refresh_hz: f64) -> f32 {
    if refresh_hz >= 235.0 {
        1.5
    } else if refresh_hz >= 115.0 {
        3.0
    } else {
        5.0
    }
}

/// Real GameCube + NTSC CRT reference components from tick poll to mid-screen photon:
/// Melee's frame render + VI double-buffer flip (1.0f = 16.68 ms) and CRT half-screen scanout
/// (0.5f = 8.34 ms).
pub const CRT_CONSOLE_FRAME_MS: f64 = 1000.0 / 59.94;
pub const CRT_SCANOUT_MS: f64 = CRT_CONSOLE_FRAME_MS * 0.5;
pub const CRT_TARGET_MS: f64 = CRT_CONSOLE_FRAME_MS + CRT_SCANOUT_MS;

/// Live display and pipeline telemetry collected from the running player.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Telemetry {
    /// Detected monitor refresh rate in Hz (from OS display timing or monitor mode).
    pub refresh_hz: Option<f64>,
    /// Measured VRR status (`Some(true)` VRR, `Some(false)` fixed refresh, `None` unknown).
    pub vrr: Option<bool>,
    /// Measured GameCube adapter polling rate in Hz (~1000 overclocked, ~125 stock).
    pub adapter_hz: Option<f64>,
    /// Rolling mean input age from `latency::Live` (ms).
    pub measured_input_ms: Option<f64>,
    /// Rolling mean tick-to-screen latency from `latency::Live` (ms).
    pub measured_shown_ms: Option<f64>,
    /// True when `measured_shown_ms` came from OS presentation feedback (DXGI / Wayland).
    pub shown_measured: bool,
    /// Recent presented frame intervals and jitter stats for the scrolling bar graph.
    pub pacing: crate::latency::PacingSnapshot,
    /// True when Melee is actively ticking and presenting live behind the Settings overlay.
    pub live_running: bool,
}

/// How a single latency slice was obtained, shown in hover tooltips and visual styling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provenance {
    /// Live measurement from the running session (`latency::Live` / OS feedback).
    Measured,
    /// Derived from detected hardware (monitor refresh rate or adapter polling rate).
    Detected,
    /// Chosen directly by the player's settings (`added_delay` / `sim_delay` / `Interpolate`).
    Configured,
    /// User-editable estimate (monitor internal processing + pixel response lag).
    Estimated,
}

/// One colored segment in the stacked pipeline latency bar.
#[derive(Clone, Copy, Debug)]
pub struct Breakdown {
    pub input_poll_ms: f64,
    pub input_poll_src: Provenance,
    pub added_delay_ms: f64,
    pub sim_delay_ms: f64,
    pub pipeline_ms: f64,
    pub pipeline_src: Provenance,
    pub scanout_ms: f64,
    pub scanout_src: Provenance,
    pub panel_lag_ms: f64,
    /// True when `panel_lag_ms` is automatically derived from the detected refresh tier.
    pub panel_lag_is_auto: bool,
    /// Effective refresh rate used for scanout and summary (Hz), and whether it was detected.
    pub refresh_hz: f64,
    pub refresh_detected: bool,
}

impl Breakdown {
    /// Total estimated poll-to-mid-screen latency in milliseconds.
    pub fn total_ms(&self) -> f64 {
        self.input_poll_ms
            + self.added_delay_ms
            + self.sim_delay_ms
            + self.pipeline_ms
            + self.scanout_ms
            + self.panel_lag_ms
    }

    /// Total latency without `added_delay` and `sim_delay` (the player's minimum-latency floor).
    pub fn base_ms(&self) -> f64 {
        self.input_poll_ms + self.pipeline_ms + self.scanout_ms + self.panel_lag_ms
    }
}

/// Computes the player's current pipeline latency breakdown from live `telemetry` and `settings`.
pub fn breakdown(telemetry: &Telemetry, settings: &Settings) -> Breakdown {
    let (refresh_hz, refresh_detected) = match telemetry.refresh_hz.filter(|hz| *hz >= 24.0) {
        Some(hz) => (hz, true),
        None => (60.0, false),
    };
    let refresh_ms = 1000.0 / refresh_hz;

    // 1. Controller / adapter poll age (average half-interval).
    let (input_poll_ms, input_poll_src) =
        if let Some(hz) = telemetry.adapter_hz.filter(|h| *h >= 30.0) {
            (500.0 / hz, Provenance::Detected)
        } else if let Some(age) = telemetry.measured_input_ms {
            (age.clamp(0.0, FRAME_MS), Provenance::Measured)
        } else {
            // Default assumption when no live ticks have been measured yet (1000 Hz USB/keyboard).
            (0.5, Provenance::Estimated)
        };

    // 2. Configured delays.
    let added_delay_ms = f64::from(settings.added_delay) * FRAME_MS;
    let sim_delay_ms = f64::from(settings.sim_delay.clamp(0.0, MAX_SIM_DELAY)) * FRAME_MS;

    // 3. Sim + GPU + swapchain/VSync wait (+ 1 frame when Interpolate buffers N-1 -> N).
    let interp_ms = if settings.high_refresh == Mode::Interpolate {
        FRAME_MS
    } else {
        0.0
    };
    let (raw_pipeline_ms, pipeline_src) = if let Some(shown) = telemetry.measured_shown_ms {
        (
            shown.clamp(0.5, 4.0 * FRAME_MS),
            if telemetry.shown_measured {
                Provenance::Measured
            } else {
                Provenance::Estimated
            },
        )
    } else {
        // Clean pre-measurement estimate by timing + present mode.
        let vrr_like = telemetry.vrr == Some(true)
            || settings.tick_timing == Timing::Vrr
            || settings.present == Present::Immediate;
        let est = if vrr_like {
            3.0
        } else if settings.tick_timing == Timing::Timer {
            3.0 + 0.5 * refresh_ms
        } else {
            // JIT aligned targets the next refresh right after GPU finish (~3 ms lead + margin).
            (3.0 + f64::from(settings.jit_margin)).min(refresh_ms)
        };
        (est, Provenance::Estimated)
    };
    let pipeline_ms = raw_pipeline_ms + interp_ms;

    // 4. Half-refresh scanout to mid-screen.
    let scanout_ms = 0.5 * refresh_ms;
    let scanout_src = if refresh_detected {
        Provenance::Detected
    } else {
        Provenance::Estimated
    };

    // 5. Monitor processing / pixel response lag (auto-derived from refresh tier or user custom).
    let (panel_lag_raw, panel_lag_is_auto) = match settings.panel_lag_ms {
        Some(v) if v.is_finite() => (v.clamp(0.0, MAX_PANEL_LAG_MS), false),
        _ => (auto_panel_lag_ms(refresh_hz), true),
    };
    let panel_lag_ms = f64::from(panel_lag_raw);

    Breakdown {
        input_poll_ms,
        input_poll_src,
        added_delay_ms,
        sim_delay_ms,
        pipeline_ms,
        pipeline_src,
        scanout_ms,
        scanout_src,
        panel_lag_ms,
        panel_lag_is_auto,
        refresh_hz,
        refresh_detected,
    }
}

/// Computes `(added_delay, sim_delay)` to match [`CRT_TARGET_MS`] as closely as possible for
/// `telemetry` and `settings` (rounded to the nearest 0.05 frame; returns `(0, 0.0)` when the
/// base setup already meets or exceeds CRT latency).
pub fn recommend_crt(telemetry: &Telemetry, settings: &Settings) -> (u32, f32) {
    let base = breakdown(telemetry, settings).base_ms();
    let gap_ms = (CRT_TARGET_MS - base).max(0.0);
    // Round to nearest 0.05 frame (1/20th of a frame ≈ 0.83 ms).
    let twentieths = (gap_ms / FRAME_MS * 20.0).round() as u32;
    let frames = (twentieths / 20).min(15);
    let frac = (twentieths % 20) as f32 * 0.05;
    (frames, frac)
}

/// Rounds a simulation delay setting to the nearest 0.05 frame within `[0.0, MAX_SIM_DELAY]`.
pub fn snap_sim_delay(v: f32) -> f32 {
    if !v.is_finite() {
        return 0.0;
    }
    let clamped = v.clamp(0.0, MAX_SIM_DELAY);
    ((clamped * 20.0).round() / 20.0).clamp(0.0, MAX_SIM_DELAY)
}

/// Draws the collapsible CRT-feel calculator, scrolling frame-pacing graph, and stacked pipeline
/// latency comparison chart.
pub fn show(ui: &mut egui::Ui, settings: &mut Settings, telemetry: &Telemetry) {
    ui.add_space(6.0);
    egui::CollapsingHeader::new(egui::RichText::new(Text::CrtGuideHeading.get()).strong())
        .id_salt("crt-latency-guide")
        .default_open(true)
        .show(ui, |ui| {
            let b = breakdown(telemetry, settings);
            egui::Frame::group(ui.style())
                .fill(ui.visuals().faint_bg_color)
                .inner_margin(egui::Margin::symmetric(10, 8))
                .corner_radius(6.0)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());

                    // 1. Live / recent scrolling frame-pacing bar graph.
                    ui.horizontal(|ui| {
                        ui.strong(Text::CrtPacingHeading.get());
                        let (badge_text, badge_col) = if telemetry.live_running {
                            (
                                Text::CrtPacingLive.get(),
                                egui::Color32::from_rgb(0x6C, 0xE0, 0x8C),
                            )
                        } else {
                            (Text::CrtPacingPaused.get(), ui.visuals().weak_text_color())
                        };
                        ui.label(egui::RichText::new(badge_text).small().color(badge_col));
                        if !telemetry.pacing.samples.is_empty() {
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.weak(
                                        egui::RichText::new(format!(
                                            "{:.1} ms avg · p99 {:.1} ms",
                                            telemetry.pacing.mean_ms, telemetry.pacing.p99_ms
                                        ))
                                        .small()
                                        .monospace(),
                                    );
                                },
                            );
                        }
                    });
                    ui.add_space(3.0);
                    crate::latency::draw_pacing_graph(ui, &telemetry.pacing, 58.0, false);
                    ui.add_space(8.0);

                    // 2. Normal-contrast auto-detected hardware telemetry strip.
                    let mode_str = match telemetry.vrr {
                        Some(true) => "VRR",
                        Some(false) => "fixed",
                        None => "auto",
                    };
                    let hz_str = if b.refresh_detected {
                        format!(
                            "{:.0} Hz ({mode_str}, {:.1} ms scanout)",
                            b.refresh_hz, b.scanout_ms
                        )
                    } else {
                        format!("60 Hz default ({:.1} ms scanout)", b.scanout_ms)
                    };
                    let poll_str = match telemetry.adapter_hz.filter(|h| *h >= 30.0) {
                        Some(hz) => format!("{hz:.0} Hz adapter"),
                        None => format!("{:.1} ms poll", b.input_poll_ms),
                    };
                    let pipe_tag = match b.pipeline_src {
                        Provenance::Measured => "measured",
                        _ => "est.",
                    };
                    ui.label(
                        egui::RichText::new(Text::CrtDetectedLine.with(&[
                            ("display", &hz_str),
                            ("poll", &poll_str),
                            ("pipeline", &format!("{:.1} ms ({pipe_tag})", b.pipeline_ms)),
                        ]))
                        .small(),
                    );
                    ui.add_space(6.0);

                    // 3. Stacked pipeline bar chart: GameCube + CRT vs. Your Setup.
                    draw_pipeline_chart(ui, &b);
                    ui.add_space(6.0);

                    // 4. Legend row.
                    draw_legend(ui);
                    ui.add_space(8.0);

                    // 5. Delta readout + monitor lag slider with Auto re-sync + action buttons.
                    let total = b.total_ms();
                    let diff = total - CRT_TARGET_MS;
                    let status = if diff.abs() <= 0.9 {
                        Text::CrtMatches.with(&[
                            ("ms", &format!("{total:.1}")),
                            ("frames", &format!("{:.2}", total / FRAME_MS)),
                        ])
                    } else if diff < 0.0 {
                        Text::CrtFaster.with(&[
                            ("ms", &format!("{total:.1}")),
                            ("frames", &format!("{:.2}", total / FRAME_MS)),
                            ("delta", &format!("{:.1}", -diff)),
                        ])
                    } else {
                        Text::CrtSlower.with(&[
                            ("ms", &format!("{total:.1}")),
                            ("frames", &format!("{:.2}", total / FRAME_MS)),
                            ("delta", &format!("{diff:.1}")),
                        ])
                    };
                    ui.strong(status);
                    ui.add_space(4.0);

                    ui.horizontal_wrapped(|ui| {
                        ui.label(Text::CrtPanelLag.get());
                        let tag = if b.panel_lag_is_auto {
                            Text::CrtAutoTag.get()
                        } else {
                            Text::CrtCustomTag.get()
                        };
                        ui.weak(egui::RichText::new(tag).small());
                        ui.spacing_mut().slider_width = 120.0;
                        let mut lag = b.panel_lag_ms as f32;
                        let r = ui.add(
                            egui::Slider::new(&mut lag, 0.0..=MAX_PANEL_LAG_MS)
                                .step_by(0.5)
                                .fixed_decimals(1)
                                .suffix(" ms"),
                        );
                        if r.changed() {
                            settings.panel_lag_ms = Some((lag * 2.0).round() / 2.0);
                        }
                        crate::front::record_context_help(
                            ui.ctx(),
                            r.hovered(),
                            r.has_focus(),
                            Text::CrtPanelLagHelp.get(),
                        );
                        let auto_btn = ui.button(Text::CrtAutoButton.get());
                        crate::front::record_context_help(
                            ui.ctx(),
                            auto_btn.hovered(),
                            auto_btn.has_focus(),
                            Text::CrtAutoHelp.get(),
                        );
                        if auto_btn.clicked() {
                            settings.panel_lag_ms = None;
                        }
                        ui.add_space(6.0);
                        let rec = recommend_crt(telemetry, settings);
                        let match_btn = ui.button(Text::CrtMatchButton.get());
                        crate::front::record_context_help(
                            ui.ctx(),
                            match_btn.hovered(),
                            match_btn.has_focus(),
                            Text::CrtMatchHelp.get(),
                        );
                        if match_btn.clicked() {
                            settings.added_delay = rec.0;
                            settings.sim_delay = rec.1;
                        }
                        let lowest_btn = ui.button(Text::CrtLowestButton.get());
                        crate::front::record_context_help(
                            ui.ctx(),
                            lowest_btn.hovered(),
                            lowest_btn.has_focus(),
                            Text::CrtLowestHelp.get(),
                        );
                        if lowest_btn.clicked() {
                            settings.added_delay = 0;
                            settings.sim_delay = 0.0;
                        }
                    });
                });
        });
}

// Segment colors (high contrast on dark panel background).
const COL_CRT_FRAME: egui::Color32 = egui::Color32::from_rgb(0x52, 0x7A, 0x9C);
const COL_CRT_SCAN: egui::Color32 = egui::Color32::from_rgb(0x3E, 0x5B, 0x75);
const COL_POLL: egui::Color32 = egui::Color32::from_rgb(0x36, 0xB3, 0xA8);
const COL_INPUT_DELAY: egui::Color32 = egui::Color32::from_rgb(0xE0, 0x9F, 0x3E);
const COL_SIM_DELAY: egui::Color32 = egui::Color32::from_rgb(0xE0, 0x6C, 0x4E);
const COL_PIPELINE: egui::Color32 = egui::Color32::from_rgb(0x7F, 0x6E, 0xD4);
const COL_SCANOUT: egui::Color32 = egui::Color32::from_rgb(0x4E, 0x8F, 0xC7);
const COL_PANEL: egui::Color32 = egui::Color32::from_rgb(0x7A, 0x82, 0x8E);
const COL_CRT_LINE: egui::Color32 = egui::Color32::from_rgb(0x6C, 0xE0, 0x8C);

fn provenance_word(p: Provenance) -> &'static str {
    match p {
        Provenance::Measured => "measured",
        Provenance::Detected => "detected",
        Provenance::Configured => "configured",
        Provenance::Estimated => "estimated",
    }
}

fn draw_pipeline_chart(ui: &mut egui::Ui, b: &Breakdown) {
    let width = ui.available_width().max(260.0);
    let label_w = 104.0_f32.min(width * 0.28);
    let bar_x0 = label_w + 8.0;
    let bar_w = (width - bar_x0 - 8.0).max(120.0);
    let height = 92.0_f32;

    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
    let painter = ui.painter_at(rect);

    // Choose ruler scale: at least 50 ms (3 frames), expanding cleanly if user adds heavy delay.
    let max_ms = b.total_ms().max(CRT_TARGET_MS).max(42.0);
    let scale_frames = (max_ms / FRAME_MS).ceil().max(3.0) as u32;
    let scale_ms = f64::from(scale_frames) * FRAME_MS;
    let x_of = |ms: f64| rect.left() + bar_x0 + ((ms / scale_ms).clamp(0.0, 1.0) as f32) * bar_w;

    let weak = ui.visuals().weak_text_color();
    let strong = ui.visuals().strong_text_color();
    let track_bg = ui.visuals().extreme_bg_color;
    let grid_col = weak.gamma_multiply(0.35);

    let bar_h = 18.0_f32;
    let crt_y = rect.top() + 8.0;
    let yours_y = crt_y + bar_h + 14.0;
    let ruler_y = yours_y + bar_h + 8.0;

    // Frame grid lines & ruler ticks (0f, 1f, 2f, ...).
    let step = if scale_frames <= 6 {
        1
    } else if scale_frames <= 12 {
        2
    } else {
        4
    };
    for f in (0..=scale_frames).step_by(step as usize) {
        let ms = f64::from(f) * FRAME_MS;
        let x = x_of(ms);
        painter.line_segment(
            [egui::pos2(x, crt_y - 3.0), egui::pos2(x, ruler_y + 3.0)],
            egui::Stroke::new(1.0, grid_col),
        );
        let align = if f == 0 {
            egui::Align2::LEFT_TOP
        } else if f == scale_frames {
            egui::Align2::RIGHT_TOP
        } else {
            egui::Align2::CENTER_TOP
        };
        painter.text(
            egui::pos2(x, ruler_y + 5.0),
            align,
            format!("{f}f"),
            egui::FontId::proportional(10.5),
            weak,
        );
        painter.text(
            egui::pos2(x, ruler_y + 18.0),
            align,
            format!("{ms:.0} ms"),
            egui::FontId::proportional(9.5),
            weak.gamma_multiply(0.8),
        );
    }

    // Row labels.
    painter.text(
        egui::pos2(rect.left(), crt_y + bar_h * 0.5),
        egui::Align2::LEFT_CENTER,
        Text::CrtBarReference.get(),
        egui::FontId::proportional(11.5),
        weak,
    );
    painter.text(
        egui::pos2(rect.left(), yours_y + bar_h * 0.5),
        egui::Align2::LEFT_CENTER,
        Text::CrtBarYours.get(),
        egui::FontId::proportional(11.5),
        strong,
    );

    // Bar tracks.
    let track = |y: f32| {
        egui::Rect::from_min_size(
            egui::pos2(rect.left() + bar_x0, y),
            egui::vec2(bar_w, bar_h),
        )
    };
    painter.rect_filled(track(crt_y), 3.0, track_bg);
    painter.rect_filled(track(yours_y), 3.0, track_bg);

    let hover_pos = response.hover_pos();
    let mut tooltip: Option<String> = None;

    // Draw CRT reference segments.
    let crt_segs: [(&str, f64, egui::Color32); 2] = [
        (
            "GameCube frame & VI flip",
            CRT_CONSOLE_FRAME_MS,
            COL_CRT_FRAME,
        ),
        ("CRT mid-screen scanout", CRT_SCANOUT_MS, COL_CRT_SCAN),
    ];
    let mut cursor = 0.0;
    for (name, ms, col) in crt_segs {
        let seg_rect = egui::Rect::from_min_max(
            egui::pos2(x_of(cursor), crt_y),
            egui::pos2(x_of(cursor + ms), crt_y + bar_h),
        );
        painter.rect_filled(seg_rect, 2.0, col);
        if hover_pos.is_some_and(|p| seg_rect.contains(p)) {
            tooltip = Some(format!(
                "{name}: {ms:.1} ms ({:.2}f) — hardware reference",
                ms / FRAME_MS
            ));
        }
        cursor += ms;
    }

    // Draw user's stacked segments.
    let user_segs: [(&str, f64, egui::Color32, Provenance, bool); 6] = [
        (
            "Controller poll",
            b.input_poll_ms,
            COL_POLL,
            b.input_poll_src,
            false,
        ),
        (
            "Added input delay",
            b.added_delay_ms,
            COL_INPUT_DELAY,
            Provenance::Configured,
            false,
        ),
        (
            "Simulation delay",
            b.sim_delay_ms,
            COL_SIM_DELAY,
            Provenance::Configured,
            false,
        ),
        (
            "Sim + GPU + present",
            b.pipeline_ms,
            COL_PIPELINE,
            b.pipeline_src,
            false,
        ),
        (
            "Display scanout",
            b.scanout_ms,
            COL_SCANOUT,
            b.scanout_src,
            false,
        ),
        (
            if b.panel_lag_is_auto {
                "Est. monitor panel lag (auto)"
            } else {
                "Est. monitor panel lag (custom)"
            },
            b.panel_lag_ms,
            COL_PANEL,
            if b.panel_lag_is_auto {
                Provenance::Detected
            } else {
                Provenance::Estimated
            },
            true,
        ),
    ];

    let mut u_cursor = 0.0;
    for (idx, (name, ms, col, src, hatched)) in user_segs.into_iter().enumerate() {
        if ms <= 0.01 {
            continue;
        }
        let x0 = x_of(u_cursor);
        let x1 = x_of(u_cursor + ms);
        let seg_rect = egui::Rect::from_min_max(
            egui::pos2(x0, yours_y),
            egui::pos2(x1.max(x0 + 1.5), yours_y + bar_h),
        );
        painter.rect_filled(seg_rect, 1.5, col);
        if hatched {
            draw_hatch(&painter, seg_rect, egui::Color32::from_white_alpha(95));
        }
        // Clean boundary tick between Added input delay (idx 1) and Simulation delay (idx 2).
        if idx == 2 && b.added_delay_ms > 0.0 {
            painter.line_segment(
                [
                    egui::pos2(x0, yours_y - 2.0),
                    egui::pos2(x0, yours_y + bar_h + 2.0),
                ],
                egui::Stroke::new(1.5, strong),
            );
        }
        if hover_pos.is_some_and(|p| seg_rect.contains(p)) {
            tooltip = Some(format!(
                "{name}: {ms:.1} ms ({:.2}f) — {}",
                ms / FRAME_MS,
                provenance_word(src)
            ));
        }
        u_cursor += ms;
    }

    // Vertical dashed CRT target line across both bars.
    let crt_x = x_of(CRT_TARGET_MS);
    let mut y = crt_y - 4.0;
    let y_end = ruler_y + 2.0;
    while y < y_end {
        let seg_end = (y + 4.0).min(y_end);
        painter.line_segment(
            [egui::pos2(crt_x, y), egui::pos2(crt_x, seg_end)],
            egui::Stroke::new(1.6, COL_CRT_LINE),
        );
        y += 7.0;
    }

    if let Some(tip) = tooltip {
        response.on_hover_text(tip);
    }
}

fn draw_hatch(painter: &egui::Painter, rect: egui::Rect, color: egui::Color32) {
    let clipped = painter.with_clip_rect(rect);
    let h = rect.height();
    let step = 6.0;
    let mut x = rect.left() - h;
    while x < rect.right() + h {
        clipped.line_segment(
            [egui::pos2(x, rect.bottom()), egui::pos2(x + h, rect.top())],
            egui::Stroke::new(1.0, color),
        );
        x += step;
    }
}

fn draw_legend(ui: &mut egui::Ui) {
    let items: [(egui::Color32, bool, &str); 6] = [
        (COL_POLL, false, Text::CrtLegendPoll.get()),
        (COL_INPUT_DELAY, false, Text::CrtLegendInputDelay.get()),
        (COL_SIM_DELAY, false, Text::CrtLegendSimDelay.get()),
        (COL_PIPELINE, false, Text::CrtLegendPipeline.get()),
        (COL_SCANOUT, false, Text::CrtLegendScanout.get()),
        (COL_PANEL, true, Text::CrtLegendPanel.get()),
    ];
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        for (col, hatched, label) in items {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let (r, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                let p = ui.painter();
                p.rect_filled(r, 2.0, col);
                if hatched {
                    draw_hatch(p, r, egui::Color32::from_white_alpha(120));
                }
                ui.weak(egui::RichText::new(label).small());
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_240hz_oled_recommends_about_one_frame_to_match_crt() {
        let mut s = Settings {
            panel_lag_ms: Some(2.0),
            high_refresh: Mode::Extrapolate,
            ..Settings::default()
        };
        let t = Telemetry {
            refresh_hz: Some(240.0),
            vrr: Some(true),
            adapter_hz: Some(1000.0),
            measured_input_ms: Some(0.5),
            measured_shown_ms: Some(3.5),
            shown_measured: true,
            ..Telemetry::default()
        };
        let (frames, frac) = recommend_crt(&t, &s);
        s.added_delay = frames;
        s.sim_delay = frac;
        let total = breakdown(&t, &s).total_ms();
        assert!(
            (total - CRT_TARGET_MS).abs() <= 0.9,
            "total={total:.2} vs CRT={CRT_TARGET_MS:.2} ({frames}f + {frac:.2}f)"
        );
        assert!(frames <= 1 && frac <= MAX_SIM_DELAY);
    }

    #[test]
    fn slow_60hz_stock_adapter_recommends_zero_delay() {
        let s = Settings {
            panel_lag_ms: Some(5.0),
            ..Settings::default()
        };
        let t = Telemetry {
            refresh_hz: Some(60.0),
            vrr: Some(false),
            adapter_hz: Some(125.0),
            measured_input_ms: Some(4.0),
            measured_shown_ms: Some(10.0),
            shown_measured: false,
            ..Telemetry::default()
        };
        assert_eq!(recommend_crt(&t, &s), (0, 0.0));
        assert!(breakdown(&t, &s).base_ms() > CRT_TARGET_MS);
    }

    #[test]
    fn interpolate_adds_one_frame_to_pipeline_and_reduces_recommendation() {
        let mut s = Settings {
            panel_lag_ms: Some(3.0),
            ..Settings::default()
        };
        let t = Telemetry {
            refresh_hz: Some(240.0),
            vrr: Some(true),
            adapter_hz: Some(1000.0),
            measured_input_ms: Some(0.5),
            measured_shown_ms: Some(3.0),
            shown_measured: true,
            ..Telemetry::default()
        };
        s.high_refresh = Mode::Extrapolate;
        let base_extrap = breakdown(&t, &s).base_ms();
        let rec_extrap = recommend_crt(&t, &s);
        s.high_refresh = Mode::Interpolate;
        let base_interp = breakdown(&t, &s).base_ms();
        assert!((base_interp - base_extrap - FRAME_MS).abs() < 1e-6);
        assert!(f32::from(rec_extrap.0 as u16) + rec_extrap.1 > 0.5);
        assert_eq!(recommend_crt(&t, &s), (0, 0.0));
    }

    #[test]
    fn auto_panel_lag_tracks_detected_refresh_tier() {
        assert_eq!(auto_panel_lag_ms(240.0), 1.5);
        assert_eq!(auto_panel_lag_ms(360.0), 1.5);
        assert_eq!(auto_panel_lag_ms(144.0), 3.0);
        assert_eq!(auto_panel_lag_ms(120.0), 3.0);
        assert_eq!(auto_panel_lag_ms(60.0), 5.0);

        let s = Settings::default();
        assert!(s.panel_lag_ms.is_none());
        let b240 = breakdown(
            &Telemetry {
                refresh_hz: Some(240.0),
                ..Telemetry::default()
            },
            &s,
        );
        assert!(b240.panel_lag_is_auto);
        assert!((b240.panel_lag_ms - 1.5).abs() < 1e-6);

        let custom = Settings {
            panel_lag_ms: Some(6.5),
            ..Settings::default()
        };
        let b_custom = breakdown(
            &Telemetry {
                refresh_hz: Some(240.0),
                ..Telemetry::default()
            },
            &custom,
        );
        assert!(!b_custom.panel_lag_is_auto);
        assert!((b_custom.panel_lag_ms - 6.5).abs() < 1e-6);
    }

    #[test]
    fn snap_sim_delay_rounds_to_twentieths_and_clamps() {
        assert_eq!(snap_sim_delay(-1.0), 0.0);
        assert_eq!(snap_sim_delay(0.32), 0.30);
        assert_eq!(snap_sim_delay(0.33), 0.35);
        assert_eq!(snap_sim_delay(1.5), MAX_SIM_DELAY);
        assert_eq!(snap_sim_delay(f32::NAN), 0.0);
    }
}
