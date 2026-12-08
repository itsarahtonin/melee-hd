//! OS mouse cursor visibility over the game window.
//!
//! With `hide-cursor` on (the default):
//! - The cursor stays visible whenever the settings panel is open, the window is unfocused,
//!   the pointer has left the window, or no active session is running yet (boot/restore/halted).
//! - During live play (not the replay viewer), the cursor hides immediately while focused over
//!   the window with the panel closed.
//! - In the replay viewer, the cursor shows on mouse movement or while hovering or dragging the
//!   replay controls bar, and hides automatically after [`IDLE_HIDE`] (2 s) of inactivity.

use std::time::{Duration, Instant};

/// How long the cursor stays visible in the replay viewer after the last pointer activity.
pub const IDLE_HIDE: Duration = Duration::from_secs(2);

/// Physical-pixel rectangle `[min_x..=max_x, min_y..=max_y]` for hit-testing the replay bar.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub min_x: f32,
    pub min_y: f32,
    pub max_x: f32,
    pub max_y: f32,
}

impl Rect {
    pub fn contains(self, x: f32, y: f32) -> bool {
        x >= self.min_x && x <= self.max_x && y >= self.min_y && y <= self.max_y
    }
}

/// Snapshot of window/session state that determines cursor visibility.
#[derive(Clone, Copy, Debug)]
pub struct Context {
    pub hide_cursor: bool,
    pub active_session: bool,
    pub paneled: bool,
    pub viewer: bool,
}

/// Tracks OS cursor visibility state and deduplicates `set_cursor_visible` calls.
#[derive(Debug)]
pub struct CursorVisibility {
    focused: bool,
    inside: bool,
    pointer: Option<(f32, f32)>,
    last_move: Option<Instant>,
    bar_rect: Option<Rect>,
    bar_dragging: bool,
    last_visible: Option<bool>,
}

impl Default for CursorVisibility {
    fn default() -> Self {
        Self::new(true)
    }
}

impl CursorVisibility {
    /// Creates a new tracker with initial window focus state. `inside` starts `true` so a
    /// pointer already resting over the window at launch hides cleanly when live play begins.
    pub fn new(focused: bool) -> Self {
        Self {
            focused,
            inside: true,
            pointer: None,
            last_move: None,
            bar_rect: None,
            bar_dragging: false,
            last_visible: None,
        }
    }

    pub fn on_focus(&mut self, focused: bool) {
        self.focused = focused;
        if !focused {
            self.bar_dragging = false;
        }
    }

    pub fn on_cursor_entered(&mut self) {
        self.inside = true;
    }

    pub fn on_cursor_left(&mut self) {
        self.inside = false;
        self.pointer = None;
        self.bar_dragging = false;
    }

    /// Records a pointer move in window physical pixels. Duplicate events at the exact same
    /// coordinates (synthesized by some OSes on repaint or cursor toggle) do not reset the
    /// replay-viewer idle timer. Returns `true` when the pointer coordinates actually changed.
    pub fn on_cursor_moved(&mut self, x: f32, y: f32, now: Instant) -> bool {
        self.inside = true;
        let moved = self.pointer != Some((x, y));
        self.pointer = Some((x, y));
        if moved {
            self.last_move = Some(now);
        }
        moved
    }

    /// Records a mouse button press or release. Pressing over the replay controls bar starts a
    /// drag that keeps the cursor visible until release (or focus loss / cursor leave).
    pub fn on_mouse_input(&mut self, pressed: bool, now: Instant) {
        if pressed {
            self.last_move = Some(now);
            if self.bar_hovered() {
                self.bar_dragging = true;
            }
        } else {
            self.bar_dragging = false;
        }
    }

    /// Updates the replay controls bar rectangle in physical pixels (`None` when hidden).
    pub fn set_bar_rect(&mut self, rect: Option<Rect>) {
        self.bar_rect = rect;
        if rect.is_none() {
            self.bar_dragging = false;
        }
    }

    /// Whether the pointer is currently inside the visible replay controls bar.
    pub fn bar_hovered(&self) -> bool {
        matches!((self.pointer, self.bar_rect), (Some((x, y)), Some(r)) if r.contains(x, y))
    }

    /// Whether the replay controls bar currently has a visible hit-test rectangle.
    pub fn bar_visible(&self) -> bool {
        self.bar_rect.is_some()
    }

    /// Desired cursor visibility at `now` for `ctx`.
    pub fn should_be_visible(&self, ctx: Context, now: Instant) -> bool {
        if !ctx.hide_cursor || !ctx.active_session || ctx.paneled || !self.focused || !self.inside {
            return true;
        }
        if !ctx.viewer {
            return false;
        }
        if self.bar_hovered() || self.bar_dragging {
            return true;
        }
        self.last_move
            .is_some_and(|at| now.saturating_duration_since(at) < IDLE_HIDE)
    }

    /// Returns `Some(visible)` only when the desired cursor visibility differs from the last
    /// value applied, avoiding redundant OS calls on every frame.
    pub fn sync(&mut self, ctx: Context, now: Instant) -> Option<bool> {
        let want = self.should_be_visible(ctx, now);
        if self.last_visible == Some(want) {
            return None;
        }
        self.last_visible = Some(want);
        Some(want)
    }

    /// Next instant when the replay viewer's idle timer will hide a currently visible cursor,
    /// so paused event-loop waits can wake up on time.
    pub fn hide_deadline(&self, ctx: Context, now: Instant) -> Option<Instant> {
        if !ctx.hide_cursor
            || !ctx.active_session
            || ctx.paneled
            || !self.focused
            || !self.inside
            || !ctx.viewer
            || self.bar_hovered()
            || self.bar_dragging
        {
            return None;
        }
        let deadline = self.last_move? + IDLE_HIDE;
        (now < deadline).then_some(deadline)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live() -> Context {
        Context {
            hide_cursor: true,
            active_session: true,
            paneled: false,
            viewer: false,
        }
    }

    fn viewer() -> Context {
        Context {
            viewer: true,
            ..live()
        }
    }

    const BAR: Rect = Rect {
        min_x: 100.0,
        min_y: 800.0,
        max_x: 900.0,
        max_y: 940.0,
    };

    #[test]
    fn live_play_hides_immediately_and_deduplicates_calls() {
        let t0 = Instant::now();
        let mut c = CursorVisibility::new(true);

        // Startup / no active session: visible.
        let booting = Context {
            active_session: false,
            ..live()
        };
        assert_eq!(c.sync(booting, t0), Some(true));
        assert_eq!(c.sync(booting, t0), None);

        // Live play starts: hidden immediately, deduplicated on repeat syncs.
        assert_eq!(c.sync(live(), t0), Some(false));
        assert_eq!(c.sync(live(), t0), None);

        // Moving the mouse during live play keeps it hidden.
        c.on_cursor_moved(300.0, 200.0, t0 + Duration::from_millis(50));
        assert_eq!(c.sync(live(), t0 + Duration::from_millis(50)), None);
        assert!(!c.should_be_visible(live(), t0 + Duration::from_millis(50)));
    }

    #[test]
    fn panel_focus_cursor_leave_and_setting_off_show_cursor() {
        let t0 = Instant::now();
        let mut c = CursorVisibility::new(true);
        assert_eq!(c.sync(live(), t0), Some(false));

        // Opening settings panel shows cursor; closing hides again.
        let paneled = Context {
            paneled: true,
            ..live()
        };
        assert_eq!(c.sync(paneled, t0), Some(true));
        assert_eq!(c.sync(paneled, t0), None);
        assert_eq!(c.sync(live(), t0), Some(false));

        // Focus loss shows cursor; focus gain hides again.
        c.on_focus(false);
        assert_eq!(c.sync(live(), t0), Some(true));
        c.on_focus(true);
        assert_eq!(c.sync(live(), t0), Some(false));

        // Pointer leaving window shows cursor; entering hides again.
        c.on_cursor_left();
        assert_eq!(c.sync(live(), t0), Some(true));
        c.on_cursor_entered();
        assert_eq!(c.sync(live(), t0), Some(false));

        // Setting off keeps cursor always visible.
        let off = Context {
            hide_cursor: false,
            ..live()
        };
        assert_eq!(c.sync(off, t0), Some(true));
        assert_eq!(c.sync(off, t0), None);
        assert_eq!(
            c.sync(
                Context {
                    viewer: true,
                    ..off
                },
                t0
            ),
            None
        );
    }

    #[test]
    fn replay_viewer_shows_on_move_and_bar_hover_then_hides_after_two_seconds() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut c = CursorVisibility::new(true);

        // Entering replay viewer with no mouse movement: hidden immediately.
        assert_eq!(c.sync(viewer(), t0), Some(false));
        assert_eq!(c.hide_deadline(viewer(), t0), None);

        // Moving the mouse shows the cursor and sets a 2 s hide deadline.
        c.on_cursor_moved(400.0, 300.0, ms(100));
        assert_eq!(c.sync(viewer(), ms(100)), Some(true));
        assert_eq!(c.hide_deadline(viewer(), ms(100)), Some(ms(2100)));

        // Duplicate synthetic move at identical coordinates does not extend the deadline.
        c.on_cursor_moved(400.0, 300.0, ms(1500));
        assert_eq!(c.hide_deadline(viewer(), ms(1500)), Some(ms(2100)));
        assert_eq!(c.sync(viewer(), ms(2099)), None);

        // At 2 s idle, cursor hides automatically.
        assert_eq!(c.sync(viewer(), ms(2100)), Some(false));
        assert_eq!(c.hide_deadline(viewer(), ms(2100)), None);

        // Hovering over the visible replay controls bar keeps the cursor visible indefinitely.
        c.set_bar_rect(Some(BAR));
        c.on_cursor_moved(500.0, 850.0, ms(3000));
        assert!(c.bar_hovered());
        assert_eq!(c.sync(viewer(), ms(3000)), Some(true));
        assert_eq!(c.hide_deadline(viewer(), ms(3000)), None);
        assert_eq!(c.sync(viewer(), ms(10_000)), None);
        assert!(c.should_be_visible(viewer(), ms(10_000)));

        // Dragging from the bar keeps cursor visible even if pointer moves outside the bar.
        c.on_mouse_input(true, ms(10_100));
        c.on_cursor_moved(500.0, 500.0, ms(10_200));
        assert!(!c.bar_hovered());
        assert!(c.should_be_visible(viewer(), ms(20_000)));
        assert_eq!(c.hide_deadline(viewer(), ms(20_000)), None);

        // Releasing drag resumes idle auto-hide (since last_move was at 10_200 ms, > 2 s ago).
        c.on_mouse_input(false, ms(20_100));
        assert_eq!(c.sync(viewer(), ms(20_100)), Some(false));

        // When the bar hides while pointer stayed stationary over it for > 2 s, cursor hides.
        c.on_cursor_moved(500.0, 850.0, ms(21_000));
        assert_eq!(c.sync(viewer(), ms(21_000)), Some(true));
        assert!(c.should_be_visible(viewer(), ms(25_000)));
        c.set_bar_rect(None);
        assert_eq!(c.sync(viewer(), ms(25_000)), Some(false));
    }
}
