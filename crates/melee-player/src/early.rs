//! The window before the GPU is up. The GPU takes about a second to start (more on a slow machine
//! or a first run; [`crate::progress`]'s timings in the log), and melee-hd's window draws with
//! it. On Windows the window opens at once instead, its words drawn by the system (GDI): the event
//! loop runs this window alone until the GPU is up, then hands the window over to the player,
//! which draws Melee's boot and its meter there with egui. Elsewhere the window opens once the GPU
//! is up, as before (`mod early` is Windows's alone).

use std::sync::Arc;
use std::time::{Duration, Instant};

use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::platform::run_on_demand::EventLoopExtRunOnDemand;
use winit::window::{Window, WindowId};

use crate::present::Gpu;

/// The window opened before the GPU was up, and the GPU once it is (`None` when closed early).
pub struct Started {
    pub gpu: Option<Gpu>,
    pub window: Option<Arc<Window>>,
    /// The window was closed meanwhile: the player quits.
    pub closed: bool,
}

/// Runs `event_loop` with the window alone, opened at once (`fullscreen` as asked) and drawn by
/// the system, until the GPU starting on `gpu` is up.
pub fn wait_for_gpu(
    event_loop: &mut EventLoop<()>,
    gpu: std::thread::JoinHandle<Gpu>,
    fullscreen: bool,
) -> Started {
    let mut early = Early {
        gpu: Some(gpu),
        fullscreen,
        window: None,
        closed: false,
        made: None,
    };
    if let Err(e) = event_loop.run_app_on_demand(&mut early) {
        eprintln!("the window before the GPU: {e}");
    }
    let gpu = if early.closed {
        None
    } else {
        Some(match early.made.take() {
            Some(g) => g,
            None => early
                .gpu
                .take()
                .expect("the GPU's start")
                .join()
                .unwrap_or_else(|p| std::panic::resume_unwind(p)),
        })
    };
    Started {
        gpu,
        window: early.window,
        closed: early.closed,
    }
}

struct Early {
    gpu: Option<std::thread::JoinHandle<Gpu>>,
    fullscreen: bool,
    window: Option<Arc<Window>>,
    closed: bool,
    made: Option<Gpu>,
}

impl Early {
    fn done(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(g) = self.gpu.take() {
            self.made = Some(g.join().unwrap_or_else(|p| std::panic::resume_unwind(p)));
        }
        event_loop.exit();
    }
}

/// How often the window looks whether the GPU is up.
const POLL: Duration = Duration::from_millis(10);

impl ApplicationHandler for Early {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_none() {
            let window = Arc::new(
                event_loop
                    .create_window(crate::present::window_attributes(self.fullscreen))
                    .expect("a window"),
            );
            window.request_redraw();
            self.window = Some(window);
            crate::progress::mark("the window opened");
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => {
                // Dismiss the startup window immediately without blocking the window thread on a
                // slow or stalled GPU driver initialization; the process exits right after.
                self.closed = true;
                self.window = None;
                event_loop.exit();
            }
            WindowEvent::RedrawRequested => {
                if let Some(w) = &self.window {
                    paint(w, crate::text::Text::StartingMelee.get());
                }
            }
            WindowEvent::Resized(_) => {
                if let Some(w) = &self.window {
                    w.request_redraw();
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.gpu.as_ref().is_none_or(|g| g.is_finished()) {
            self.done(event_loop);
            return;
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(Instant::now() + POLL));
    }
}

/// Paints the window black with `text` in the middle, in the system's own drawing.
fn paint(window: &Window, text: &str) {
    use windows_sys::Win32::Foundation::{HWND, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        BLACK_BRUSH, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, DEFAULT_CHARSET,
        DT_CENTER, DT_SINGLELINE, DT_VCENTER, DeleteObject, DrawTextW, FF_DONTCARE, FW_NORMAL,
        FillRect, GetDC, GetStockObject, OUT_DEFAULT_PRECIS, ReleaseDC, SelectObject, SetBkMode,
        SetTextColor, TRANSPARENT,
    };
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let Ok(handle) = window.window_handle() else {
        return;
    };
    let RawWindowHandle::Win32(h) = handle.as_raw() else {
        return;
    };
    let hwnd = h.hwnd.get() as HWND;
    let size = window.inner_size();
    let rect = RECT {
        left: 0,
        top: 0,
        right: size.width as i32,
        bottom: size.height as i32,
    };
    let height = (24.0 * window.scale_factor()).round() as i32;
    let face: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
    let mut words: Vec<u16> = text.encode_utf16().collect();
    // SAFETY: the window is this thread's and alive; the device context is released and the font
    // deleted before returning; `rect` and the strings outlive the calls.
    unsafe {
        let dc = GetDC(hwnd);
        if dc.is_null() {
            return;
        }
        FillRect(dc, &rect, GetStockObject(BLACK_BRUSH));
        let font = CreateFontW(
            -height,
            0,
            0,
            0,
            FW_NORMAL as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            OUT_DEFAULT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32,
            CLEARTYPE_QUALITY as u32,
            FF_DONTCARE as u32,
            face.as_ptr(),
        );
        let old = SelectObject(dc, font);
        SetBkMode(dc, TRANSPARENT as i32);
        // egui's text color in its dark theme.
        SetTextColor(dc, 0x00_8C_8C_8C);
        let mut r = rect;
        DrawTextW(
            dc,
            words.as_mut_ptr(),
            words.len() as i32,
            &mut r,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
        SelectObject(dc, old);
        DeleteObject(font);
        ReleaseDC(hwnd, dc);
    }
}
