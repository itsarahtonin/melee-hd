//! Wayland's presentation-time protocol (`wp_presentation`): before each present the player
//! asks the compositor for a feedback object on the window's surface, which applies to the
//! surface's next commit (the one the Vulkan driver makes for the present) and comes back with
//! when the frame was shown (`presented`, on the compositor's clock) and the output's refresh
//! period, or `discarded` when a newer frame replaced it.
//!
//! The requests go on winit's own connection (`Backend::from_foreign_display`, the display the
//! window and the Vulkan surface share), on a queue of the player's own; winit's event loop reads
//! the socket, and the events for this queue wait in it until [`Presentation::poll`] dispatches
//! them.
//!
//! **Letting it go.** Only `wp_presentation` is destroyed, and only while winit's connection
//! lives (the app's `exiting` ends the feedback, [`super::Feedback::end`]). The queue and the
//! connection's handle are leaked on purpose: the registry and the last frames' feedback objects
//! stay attached to the queue (neither has a destroy request; a feedback object goes only with
//! its `presented` or `discarded` event), and destroying a queue with objects attached, or
//! touching them after winit closes the display, is libwayland's use after free. A window's
//! worth of small objects, once a run.

use std::mem::ManuallyDrop;
use std::time::{Duration, Instant};

use wayland_client::backend::{Backend, ObjectId};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use wayland_protocols::wp::presentation_time::client::wp_presentation::{self, WpPresentation};
use wayland_protocols::wp::presentation_time::client::wp_presentation_feedback::{
    self, WpPresentationFeedback,
};
use winit::raw_window_handle::{
    HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle,
};

use super::Displayed;
use crate::jit::Grid;

/// The window's surface's presentation feedback.
pub struct Presentation {
    /// Never dropped (the module's "Letting it go").
    conn: ManuallyDrop<Connection>,
    queue: ManuallyDrop<EventQueue<State>>,
    presentation: WpPresentation,
    surface: WlSurface,
    state: State,
}

/// What the feedback events left.
#[derive(Default)]
struct State {
    /// `wp_presentation` from the registry, and its version.
    global: Option<(u32, u32)>,
    /// The clock the compositor's times are on (a `clockid_t`).
    clock: Option<u32>,
    /// The frames shown since the last poll.
    shown: Vec<Displayed>,
    /// The latest refresh phase and output period from the same valid vsync event.
    grid: Option<Grid>,
    /// Last present number registered via `presenting()`.
    last_presenting: u64,
    /// Present numbers `<= grid_reset_through` predate a monitor/refresh change and must not
    /// repopulate `grid` from stale queued callbacks.
    grid_reset_through: u64,
    /// Present numbers `<= retired_through` predate a swapchain recreate (`Lost`) and are ignored
    /// for frame attribution if their `wp_presentation_feedback` later fires on a newer commit.
    retired_through: u64,
    /// Raw compositor timestamp `(tv_sec_hi, tv_sec_lo, tv_nsec)` and highest present number
    /// emitted for the last recorded commit, used to coalesce duplicate callbacks attached to the
    /// same `wl_surface.commit` (including across separate `poll_into` dispatches).
    last_commit: Option<((u32, u32, u32), u64)>,
}

impl State {
    fn record_presented(
        &mut self,
        number: u64,
        stamp: (u32, u32, u32),
        at: Instant,
        refresh: u32,
        vsync: bool,
    ) {
        // Update the output refresh grid before retirement filtering so swapchain recovery never
        // starves the grid, while gating against `grid_reset_through` so stale callbacks queued
        // before a monitor move cannot restore the previous monitor's phase.
        let post_reset = number > self.grid_reset_through;
        if post_reset {
            if refresh == 0 {
                self.grid = None;
            } else if vsync {
                self.grid = Some(Grid {
                    phase: at,
                    period: Duration::from_nanos(u64::from(refresh)),
                });
            }
        }
        if number <= self.retired_through {
            return;
        }
        if let Some((prev_stamp, prev_num)) = self.last_commit
            && prev_stamp == stamp
        {
            if number <= prev_num {
                return;
            }
            self.last_commit = Some((stamp, number));
            if let Some(last) = self.shown.last_mut()
                && last.number == prev_num
            {
                last.number = number;
                last.steers_pacing &= post_reset;
            } else {
                // Previous number was already drained by an earlier poll: emit the higher number
                // so the newer present still receives its exact display timestamp without
                // double-counting the same compositor refresh in the VRR estimator.
                self.shown.push(Displayed {
                    number,
                    at,
                    exact: true,
                    steers_pacing: false,
                });
            }
            return;
        }
        self.last_commit = Some((stamp, number));
        self.shown.push(Displayed {
            number,
            at,
            exact: true,
            steers_pacing: post_reset,
        });
    }
}

impl Presentation {
    /// The feedback for `window`, when it's a Wayland window and the compositor has the
    /// protocol.
    pub fn new(window: &winit::window::Window) -> Option<Presentation> {
        let (RawDisplayHandle::Wayland(d), RawWindowHandle::Wayland(w)) = (
            window.display_handle().ok()?.as_raw(),
            window.window_handle().ok()?.as_raw(),
        ) else {
            return None;
        };
        // SAFETY: the display is winit's, which lives as long as the event loop, longer than
        // the window this is kept with. Wrap `conn` and `queue` in `ManuallyDrop` right away so
        // an early return after proxies attach never destroys the queue with attached proxies.
        let backend = unsafe { Backend::from_foreign_display(d.display.as_ptr().cast()) };
        let conn = ManuallyDrop::new(Connection::from_backend(backend));
        let mut queue = ManuallyDrop::new(conn.new_event_queue::<State>());
        let qh = queue.handle();
        let mut state = State::default();
        let _registry = conn.display().get_registry(&qh, ());
        queue.roundtrip(&mut state).ok()?;
        let Some((name, version)) = state.global else {
            eprintln!("presentation feedback: none (the compositor has no wp_presentation)");
            return None;
        };
        let presentation: WpPresentation = _registry.bind(name, version.min(1), &qh, ());
        // Its clock_id event.
        queue.roundtrip(&mut state).ok()?;
        // SAFETY: the surface is the window's, which this is kept with (in `present::Shown`).
        let id = unsafe { ObjectId::from_ptr(WlSurface::interface(), w.surface.as_ptr().cast()) }
            .ok()?;
        let surface = WlSurface::from_id(&conn, id).ok()?;
        Some(Presentation {
            conn,
            queue,
            presentation,
            surface,
            state,
        })
    }

    /// The window's present `n` comes next: its feedback is asked for.
    pub fn presenting(&mut self, n: u64) {
        self.state.last_presenting = self.state.last_presenting.max(n);
        let qh = self.queue.handle();
        let _ = self.presentation.feedback(&self.surface, &qh, n);
        let _ = self.conn.flush();
    }

    /// Appends the frames shown since the last call into `out`, retaining buffer capacity.
    pub fn poll_into(&mut self, out: &mut Vec<Displayed>) {
        let _ = self.queue.dispatch_pending(&mut self.state);
        out.append(&mut self.state.shown);
    }

    /// Clears the cached refresh grid after a monitor or refresh-rate change and ignores
    /// pre-change presents when rebuilding it so old monitor timings cannot repopulate the grid.
    pub fn reset_grid(&mut self) {
        self.state.grid = None;
        self.state.grid_reset_through = self
            .state
            .grid_reset_through
            .max(self.state.last_presenting);
    }

    /// Retires pending feedback requests up through `up_to` after swapchain reconfiguration or
    /// `Lost` recovery so an uncommitted prior request cannot label a later commit. Already-
    /// delivered `shown` completions are kept so valid latency records are not discarded.
    pub fn retire_pending(&mut self, up_to: u64) {
        self.state.retired_through = self.state.retired_through.max(up_to);
    }

    /// The output's refreshes, from the latest frame shown at one.
    pub fn grid(&self) -> Option<Grid> {
        let grid = self.state.grid?;
        (Instant::now().saturating_duration_since(grid.phase) < Duration::from_secs(1))
            .then_some(grid)
    }
}

impl Drop for Presentation {
    /// Destroys `wp_presentation` (on a live connection: the feedback ends before the event
    /// loop); the queue and the connection's handle are left as they are.
    fn drop(&mut self) {
        self.presentation.destroy();
        let _ = self.conn.flush();
    }
}

/// A time on the clock `clock` (a `clockid_t`), as an Instant.
fn instant_on(clock: u32, secs: u64, nanos: u32) -> Option<Instant> {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    let at = Instant::now();
    // SAFETY: a plain output.
    if unsafe { libc::clock_gettime(clock as libc::clockid_t, &mut now) } != 0 {
        return None;
    }
    let then = secs as f64 + f64::from(nanos) / 1e9;
    let now = now.tv_sec as f64 + now.tv_nsec as f64 / 1e9;
    super::instant_of(then, now, at)
}

impl Dispatch<WlRegistry, ()> for State {
    fn event(
        state: &mut State,
        _: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == WpPresentation::interface().name
        {
            state.global = Some((name, version));
        }
    }
}

impl Dispatch<WpPresentation, ()> for State {
    fn event(
        state: &mut State,
        _: &WpPresentation,
        event: wp_presentation::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        if let wp_presentation::Event::ClockId { clk_id } = event {
            state.clock = Some(clk_id);
        }
    }
}

impl Dispatch<WpPresentationFeedback, u64> for State {
    fn event(
        state: &mut State,
        _: &WpPresentationFeedback,
        event: wp_presentation_feedback::Event,
        n: &u64,
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        let wp_presentation_feedback::Event::Presented {
            tv_sec_hi,
            tv_sec_lo,
            tv_nsec,
            refresh,
            flags,
            ..
        } = event
        else {
            return;
        };
        let secs = (u64::from(tv_sec_hi) << 32) | u64::from(tv_sec_lo);
        let Some(at) = state.clock.and_then(|c| instant_on(c, secs, tv_nsec)) else {
            return;
        };
        let vsync = flags
            .into_result()
            .is_ok_and(|f| f.contains(wp_presentation_feedback::Kind::Vsync));
        state.record_presented(*n, (tv_sec_hi, tv_sec_lo, tv_nsec), at, refresh, vsync);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_commit_feedback_coalesces_across_polls_and_reset_grid_gates_stale_callbacks() {
        let mut s = State::default();
        let t0 = Instant::now();
        // Same-poll duplicate commit coalesces to newest number.
        s.record_presented(1, (100, 0, 500), t0, 16_666_667, true);
        s.record_presented(2, (100, 0, 500), t0, 16_666_667, true);
        assert_eq!(s.shown.len(), 1);
        assert_eq!(s.shown[0].number, 2);
        assert!(s.shown[0].steers_pacing);

        // Drain between duplicate callbacks: a higher number for the same commit still emits
        // for attribution but clears `steers_pacing` so VRR does not double-count it.
        s.shown.clear();
        s.record_presented(3, (100, 0, 500), t0, 16_666_667, true);
        assert_eq!(s.shown.len(), 1);
        assert_eq!(s.shown[0].number, 3);
        assert!(!s.shown[0].steers_pacing);
        // Older/equal duplicate after drain is suppressed.
        s.record_presented(2, (100, 0, 500), t0, 16_666_667, true);
        assert_eq!(s.shown.len(), 1);

        // Monitor move clears grid and gates stale callbacks <= grid_reset_through out of both
        // grid rebuild and VRR/pacer steering while preserving attribution.
        s.shown.clear();
        s.grid = None;
        s.grid_reset_through = 5;
        s.record_presented(5, (100, 0, 700), t0, 16_666_667, true);
        assert!(
            s.grid.is_none(),
            "stale pre-move callback must not restore old grid"
        );
        assert_eq!(s.shown.len(), 1);
        assert!(!s.shown[0].steers_pacing);
        s.record_presented(6, (100, 0, 900), t0, 8_333_333, true);
        assert_eq!(s.grid.unwrap().period, Duration::from_nanos(8_333_333));
        assert!(s.shown[1].steers_pacing);

        // Retiring through 7 skips frame emission for 7 while still allowing grid refresh (> 5).
        s.retired_through = 7;
        let before_len = s.shown.len();
        s.record_presented(7, (100, 1, 100), t0, 6_944_444, true);
        assert_eq!(s.shown.len(), before_len);
        assert_eq!(s.grid.unwrap().period, Duration::from_nanos(6_944_444));
    }
}
