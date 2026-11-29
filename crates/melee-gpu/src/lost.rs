// SPDX-License-Identifier: GPL-3.0-or-later

//! A GPU device lost: a driver reset (an NVIDIA Xid, Windows' TDR) takes the device away, and
//! everything made on it with it. wgpu then calls the device's loss callback once, from whatever
//! call found the loss, and every call after works on nothing: a resource made after the loss is
//! invalid, and using it is a validation error, which wgpu's default handler for errors nobody
//! captured makes a panic (`Queue::write_buffer` on the invalid "xfb rows", on the worker on
//! 2026-11-29); `Device::poll` panics outright on a lost device ("Parent device is lost").
//!
//! [`Watch`] notes the loss and lets those errors go once it's lost, while any other error still
//! panics as wgpu's handler does; [`poll`] polls without the panic, quietly ([`quiet`]), so the
//! threads that touch the device (the submission thread, the player's `gpu-done`, the renderer's)
//! go on or end without panicking, and the player stops cleanly when it sees [`Watch::lost`].

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long an error with the device not (yet) noted lost waits to see it lost before it's
/// taken as a bug: wgpu marks the device lost a moment before it calls the loss callback, and a
/// call on another thread can fail in between.
const GRACE: Duration = Duration::from_secs(1);

#[derive(Default)]
struct Inner {
    lost: AtomicBool,
    why: Mutex<Option<String>>,
    /// Errors let go since the loss.
    ignored: AtomicU64,
}

impl Inner {
    fn note(&self, why: String) {
        let mut w = self.why.lock().unwrap_or_else(|p| p.into_inner());
        w.get_or_insert(why);
        self.lost.store(true, Ordering::Release);
    }

    fn lost_within(&self, wait: Duration) -> bool {
        let until = Instant::now() + wait;
        loop {
            if self.lost.load(Ordering::Acquire) {
                return true;
            }
            if Instant::now() >= until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// Whether a device was lost, and why: its loss callback and its handler of uncaptured errors.
#[derive(Clone, Default)]
pub struct Watch {
    inner: Arc<Inner>,
}

impl Watch {
    /// Watches `device`, replacing its loss callback and its handler of uncaptured errors;
    /// `said` is called with the loss's line once it's lost.
    pub fn new(device: &wgpu::Device, said: impl Fn(&str) + Send + 'static) -> Watch {
        let w = Watch::default();
        let inner = w.inner.clone();
        device.set_device_lost_callback(move |reason, message| {
            let why = format!("{reason:?}: {message}");
            said(&why);
            inner.note(why);
        });
        let inner = w.inner.clone();
        device.on_uncaptured_error(Arc::new(move |error: wgpu::Error| {
            if inner.lost_within(GRACE) {
                inner.ignored.fetch_add(1, Ordering::Relaxed);
                return;
            }
            // As wgpu's own handler.
            panic!("wgpu error: {error}\n");
        }));
        w
    }

    /// Whether the device is lost.
    pub fn lost(&self) -> bool {
        self.inner.lost.load(Ordering::Acquire)
    }

    /// Why it was lost, as wgpu said.
    pub fn why(&self) -> Option<String> {
        self.inner
            .why
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// The errors let go since the loss.
    pub fn ignored(&self) -> u64 {
        self.inner.ignored.load(Ordering::Relaxed)
    }

    /// Loses `device` on purpose (`Device::destroy`), for tests: noted lost first, as a driver
    /// reset is (wgpu calls the loss callback of a destroyed device only once it's idle).
    pub fn lose(&self, device: &wgpu::Device) {
        self.inner.note("Destroyed: lost on purpose".to_owned());
        device.destroy();
    }
}

thread_local! {
    /// A [`poll`] runs on this thread.
    static QUIET: Cell<bool> = const { Cell::new(false) };
}

/// Whether a panic now is [`poll`]'s, which a panic hook leaves unsaid: wgpu's on a lost device.
pub fn quiet() -> bool {
    QUIET.with(Cell::get)
}

/// Why [`poll`] failed.
#[derive(Debug)]
pub enum Failed {
    /// wgpu's own failure: a timeout, or an index not yet submitted.
    Poll(wgpu::PollError),
    /// The device is lost (wgpu panicked: its `Device::poll` takes any other failure as fatal).
    Lost,
}

/// `device.poll(how)`, or [`Failed::Lost`] where wgpu panics on a lost device, the panic quiet.
pub fn poll(device: &wgpu::Device, how: wgpu::PollType) -> Result<wgpu::PollStatus, Failed> {
    match quietly(|| device.poll(how)) {
        Some(r) => r.map_err(Failed::Poll),
        None => Err(Failed::Lost),
    }
}

/// `f`, or None where it panicked, the panic quiet ([`quiet`]).
fn quietly<T>(f: impl FnOnce() -> T) -> Option<T> {
    let before = QUIET.with(|q| q.replace(true));
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    QUIET.with(|q| q.set(before));
    r.ok()
}

/// Waits for everything submitted on `device`: false when it's lost (the readbacks' wait, which
/// then reads zeros).
pub fn wait(device: &wgpu::Device) -> bool {
    poll(device, wgpu::PollType::wait_indefinitely()).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A panic in [`quietly`] comes back as None, said to be quiet while it unwinds, and the
    /// thread isn't quiet after.
    #[test]
    fn a_quiet_panic_comes_back_as_none() {
        let seen = Arc::new(AtomicBool::new(false));
        let s = seen.clone();
        let r: Option<()> = quietly(move || {
            s.store(quiet(), Ordering::Relaxed);
            panic!("Error in Device::poll: Validation Error")
        });
        assert!(r.is_none());
        assert!(seen.load(Ordering::Relaxed), "not quiet inside");
        assert!(!quiet(), "still quiet after");
        assert_eq!(quietly(|| 3), Some(3));
    }

    /// A device lost on purpose while the renderer's submission thread writes and submits on
    /// it: a buffer made after the loss is invalid and writing it is a validation error (the
    /// worker's "xfb rows"), which the watch lets go, so the thread goes on (draining it would
    /// panic were it gone); polling doesn't panic, a readback reads zeros, and the loss is
    /// noted with why. Skips without a GPU.
    #[test]
    fn a_lost_device_panics_no_thread() {
        let Some((device, queue)) = crate::testing::device_to_lose() else {
            return;
        };
        let watch = Watch::new(&device, |_| {});
        let mut ordered = crate::submit::Ordered::new(queue.clone());
        ordered.start();
        let buffer = |label| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: 256,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let before = buffer("before");
        ordered.write_buffer(&before, 0, &[1; 256]);
        ordered.submit(device.create_command_encoder(&Default::default()));
        ordered.drain();
        assert!(!watch.lost());
        watch.lose(&device);
        for _ in 0..3 {
            let rows = buffer("xfb rows");
            ordered.write_buffer(&rows, 0, &[2; 256]);
            ordered.write_buffer(&before, 0, &[3; 256]);
            ordered.submit(device.create_command_encoder(&Default::default()));
            ordered.drain();
        }
        assert!(poll(&device, wgpu::PollType::wait_indefinitely()).is_ok());
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width: 4,
                height: 4,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        assert_eq!(
            crate::post::read_rgba8(&device, &queue, &texture),
            vec![0; 64]
        );
        drop(ordered);
        assert!(watch.lost());
        assert!(watch.ignored() > 0, "no error let go");
        assert_eq!(watch.why().as_deref(), Some("Destroyed: lost on purpose"));
    }
}
