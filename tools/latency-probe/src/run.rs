// SPDX-License-Identifier: GPL-3.0-or-later

//! A run on Windows: the player started with `--probe-flash` and its latency log, its window
//! brought to the front, F9 pressed and released through `SendInput`, and the screen watched
//! through DXGI's desktop duplication for the images that answer: the probe's square white
//! after a press, black after a release.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_FLAG, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM,
    DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
    IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
};
use windows::Win32::Graphics::Gdi::{ClientToScreen, MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Power::{
    ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP,
    MAPVK_VK_TO_VSC, MapVirtualKeyW, SendInput, VIRTUAL_KEY, VK_F9, VK_MENU,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumWindows, GetClassNameW, GetClientRect, GetForegroundWindow,
    GetWindowThreadProcessId, IsWindowVisible, PostMessageW, SetForegroundWindow, WM_CLOSE,
};
use windows::core::{BOOL, Interface};

use crate::analysis::{self, Press, Sample};

/// The square's corner the probe reads: 16 by 16 pixels inside the player's 32 by 32.
const READ_AT: i32 = 8;
const READ: i32 = 16;

pub struct Options {
    pub out: PathBuf,
    pub presses: u32,
    pub warmup: Duration,
    pub presentmon: Option<PathBuf>,
    pub player: Vec<String>,
}

/// The performance counter in milliseconds, and counts a second.
fn now_ms() -> f64 {
    let mut qpc = 0i64;
    // SAFETY: a plain output.
    unsafe {
        let _ = QueryPerformanceCounter(&mut qpc);
    }
    qpc as f64 * 1000.0 / freq()
}

fn freq() -> f64 {
    let mut f = 0i64;
    // SAFETY: a plain output.
    unsafe {
        let _ = QueryPerformanceFrequency(&mut f);
    }
    f.max(1) as f64
}

/// A small generator for the gaps between presses (their phase against the ticks spread).
struct Rng(u64);

impl Rng {
    fn between(&mut self, lo: u64, hi: u64) -> Duration {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        Duration::from_millis(lo + self.0 % (hi - lo + 1))
    }
}

fn send_key(vk: VIRTUAL_KEY, up: bool) {
    // SAFETY: plain inputs.
    unsafe {
        let scan = MapVirtualKeyW(u32::from(vk.0), MAPVK_VK_TO_VSC) as u16;
        let input = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: scan,
                    dwFlags: if up {
                        KEYEVENTF_KEYUP
                    } else {
                        KEYBD_EVENT_FLAGS(0)
                    },
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
    }
}

/// The visible top-level window of the process `pid` with a client area, if it has one.
fn window_of(pid: u32) -> Option<HWND> {
    struct Find {
        pid: u32,
        found: Option<HWND>,
    }
    unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` is the `Find` below, alive for the enumeration.
        let f = unsafe { &mut *(lparam.0 as *mut Find) };
        let mut p = 0u32;
        let mut r = RECT::default();
        // SAFETY: plain calls on a window the enumeration names.
        let ours = unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut p));
            p == f.pid
                && IsWindowVisible(hwnd).as_bool()
                && GetClientRect(hwnd, &mut r).is_ok()
                && r.right > 64
                && r.bottom > 64
        };
        if ours {
            f.found = Some(hwnd);
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut f = Find { pid, found: None };
    // SAFETY: the callback reads `f` only during the call.
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut f as *mut Find as isize));
    }
    f.found
}

/// Brings `hwnd` to the front: a key event of this process's first lets it, and this thread's
/// input attached to the front window's thread meanwhile; a few tries over two seconds.
fn bring_forward(hwnd: HWND) -> bool {
    for _ in 0..10 {
        // SAFETY: plain calls; the input is detached again before the next try.
        unsafe {
            let front = GetForegroundWindow();
            if front == hwnd {
                return true;
            }
            let theirs = GetWindowThreadProcessId(front, None);
            let ours = GetCurrentThreadId();
            let attached = theirs != 0 && AttachThreadInput(ours, theirs, true).as_bool();
            send_key(VK_MENU, false);
            send_key(VK_MENU, true);
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);
            if attached {
                let _ = AttachThreadInput(ours, theirs, false);
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    // SAFETY: plain calls.
    unsafe {
        let front = GetForegroundWindow();
        let mut pid = 0u32;
        GetWindowThreadProcessId(front, Some(&mut pid));
        let mut name = [0u16; 128];
        let n = GetClassNameW(front, &mut name);
        eprintln!(
            "in front instead: process {pid}, class {}",
            String::from_utf16_lossy(&name[..n.max(0) as usize])
        );
        front == hwnd
    }
}

/// The duplication of the output the window is on, its device and context, and where the
/// output sits on the desktop.
struct Dup {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    dup: IDXGIOutputDuplication,
    origin: (i32, i32),
    size: (i32, i32),
    staging: Option<(ID3D11Texture2D, DXGI_FORMAT)>,
}

impl Dup {
    fn new(hwnd: HWND) -> Result<Dup, String> {
        // SAFETY: plain DXGI and D3D11 calls; the objects are owned and released by windows-rs.
        unsafe {
            let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(|e| format!("DXGI: {e}"))?;
            let mut a = 0;
            while let Ok(adapter) = factory.EnumAdapters1(a) {
                a += 1;
                let mut o = 0;
                while let Ok(output) = adapter.EnumOutputs(o) {
                    o += 1;
                    let desc = output.GetDesc().map_err(|e| format!("output: {e}"))?;
                    if desc.Monitor != monitor {
                        continue;
                    }
                    let mut device = None;
                    let mut context = None;
                    D3D11CreateDevice(
                        &adapter,
                        D3D_DRIVER_TYPE_UNKNOWN,
                        Default::default(),
                        D3D11_CREATE_DEVICE_FLAG(0),
                        None,
                        D3D11_SDK_VERSION,
                        Some(&mut device),
                        None,
                        Some(&mut context),
                    )
                    .map_err(|e| format!("D3D11: {e}"))?;
                    let (device, context) =
                        (device.ok_or("no device")?, context.ok_or("no context")?);
                    let output: IDXGIOutput1 =
                        output.cast().map_err(|e| format!("output 1: {e}"))?;
                    let dup = output
                        .DuplicateOutput(&device)
                        .map_err(|e| format!("the desktop duplication: {e}"))?;
                    let r = desc.DesktopCoordinates;
                    return Ok(Dup {
                        device,
                        context,
                        dup,
                        origin: (r.left, r.top),
                        size: (r.right - r.left, r.bottom - r.top),
                        staging: None,
                    });
                }
            }
            Err("no output shows the player's window".into())
        }
    }

    /// The square's level in `frame`, read where the window's client area starts.
    fn level(&mut self, hwnd: HWND, frame: &IDXGIResource) -> Result<Option<f32>, String> {
        // SAFETY: plain D3D11 calls on owned objects; the mapped memory is read inside its map.
        unsafe {
            let mut at = POINT::default();
            if !ClientToScreen(hwnd, &mut at).as_bool() {
                return Ok(None);
            }
            let (x, y) = (
                at.x - self.origin.0 + READ_AT,
                at.y - self.origin.1 + READ_AT,
            );
            if x < 0 || y < 0 || x + READ > self.size.0 || y + READ > self.size.1 {
                return Ok(None);
            }
            let texture: ID3D11Texture2D = frame.cast().map_err(|e| format!("frame: {e}"))?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            if !matches!(
                desc.Format,
                DXGI_FORMAT_B8G8R8A8_UNORM
                    | DXGI_FORMAT_R10G10B10A2_UNORM
                    | DXGI_FORMAT_R16G16B16A16_FLOAT
            ) {
                return Err(format!("the desktop's format {:?} isn't read", desc.Format));
            }
            if self.staging.as_ref().is_none_or(|(_, f)| *f != desc.Format) {
                let staging_desc = D3D11_TEXTURE2D_DESC {
                    Width: READ as u32,
                    Height: READ as u32,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: desc.Format,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    MiscFlags: 0,
                };
                let mut t = None;
                self.device
                    .CreateTexture2D(&staging_desc, None, Some(&mut t))
                    .map_err(|e| format!("staging: {e}"))?;
                self.staging = Some((t.ok_or("no staging texture")?, desc.Format));
            }
            let (staging, format) = self.staging.as_ref().expect("made above");
            let region = D3D11_BOX {
                left: x as u32,
                top: y as u32,
                front: 0,
                right: (x + READ) as u32,
                bottom: (y + READ) as u32,
                back: 1,
            };
            self.context
                .CopySubresourceRegion(staging, 0, 0, 0, 0, &texture, 0, Some(&region));
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| format!("map: {e}"))?;
            struct UnmapGuard<'a>(&'a ID3D11DeviceContext, &'a ID3D11Texture2D);
            impl Drop for UnmapGuard<'_> {
                fn drop(&mut self) {
                    // SAFETY: created immediately after Map succeeded on subresource 0.
                    unsafe { self.0.Unmap(self.1, 0) };
                }
            }
            let _unmap = UnmapGuard(&self.context, staging);
            let mut sum = 0.0f64;
            for row in 0..READ as usize {
                let line = (mapped.pData as *const u8).add(row * mapped.RowPitch as usize);
                for col in 0..READ as usize {
                    sum += f64::from(pixel(*format, line, col)?);
                }
            }
            drop(_unmap);
            Ok(Some((sum / f64::from(READ * READ)) as f32))
        }
    }
}

/// A pixel's level, 0 to 1 (the mean of its red, green and blue).
///
/// # Safety
/// `line` must point at a row of at least `col + 1` pixels of `format`.
unsafe fn pixel(format: DXGI_FORMAT, line: *const u8, col: usize) -> Result<f32, String> {
    // SAFETY: as the caller promises.
    unsafe {
        Ok(match format {
            DXGI_FORMAT_B8G8R8A8_UNORM => {
                let p = line.add(col * 4);
                (f32::from(*p) + f32::from(*p.add(1)) + f32::from(*p.add(2))) / (3.0 * 255.0)
            }
            DXGI_FORMAT_R10G10B10A2_UNORM => {
                let v = (line.add(col * 4) as *const u32).read_unaligned();
                let c = |s: u32| ((v >> s) & 0x3FF) as f32 / 1023.0;
                (c(0) + c(10) + c(20)) / 3.0
            }
            DXGI_FORMAT_R16G16B16A16_FLOAT => {
                let p = line.add(col * 8) as *const u16;
                let c = |i: usize| half(p.add(i).read_unaligned()).clamp(0.0, 1.0);
                (c(0) + c(1) + c(2)) / 3.0
            }
            f => return Err(format!("the desktop's format {f:?} isn't read")),
        })
    }
}

/// An IEEE half's value.
fn half(h: u16) -> f32 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = i32::from((h >> 10) & 0x1F);
    let frac = f32::from(h & 0x3FF);
    sign * match exp {
        0 => frac * 2f32.powi(-24),
        31 => f32::INFINITY,
        e => (1.0 + frac / 1024.0) * 2f32.powi(e - 15),
    }
}

/// Watches the screen until `stop`, sending each new desktop image's square level.
fn watch(hwnd: isize, stop: Arc<AtomicBool>, send: Sender<Result<Sample, String>>) {
    let hwnd = HWND(hwnd as *mut _);
    let mut dup: Option<Dup> = None;
    while !stop.load(Ordering::Relaxed) {
        let d = match &mut dup {
            Some(d) => d,
            None => match Dup::new(hwnd) {
                Ok(d) => dup.insert(d),
                Err(e) => {
                    // A mode change (the fullscreen switch) takes the duplication a moment.
                    let _ = send.send(Err(e));
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                }
            },
        };
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut frame: Option<IDXGIResource> = None;
        // SAFETY: plain duplication calls; the frame is released before the next.
        match unsafe { d.dup.AcquireNextFrame(100, &mut info, &mut frame) } {
            Ok(()) => {}
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => continue,
            Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                dup = None;
                continue;
            }
            Err(e) => {
                let _ = send.send(Err(format!("the next frame: {e}")));
                dup = None;
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
        }
        let acquired_ms = now_ms();
        // A desktop image (not just the mouse's move): its level.
        if info.LastPresentTime != 0
            && let Some(frame) = &frame
        {
            match d.level(hwnd, frame) {
                Ok(Some(level)) => {
                    let _ = send.send(Ok(Sample {
                        present_ms: info.LastPresentTime as f64 * 1000.0 / freq(),
                        acquired_ms,
                        level,
                    }));
                }
                Ok(None) => {}
                Err(e) => {
                    let _ = send.send(Err(e));
                }
            }
        }
        drop(frame);
        // SAFETY: the frame acquired above.
        unsafe {
            let _ = d.dup.ReleaseFrame();
        }
    }
}

/// The screen's images as they come, kept, and the latest error.
struct Screen {
    recv: Receiver<Result<Sample, String>>,
    samples: Vec<Sample>,
    error: Option<String>,
}

impl Screen {
    /// Waits until an image presented after `sent_ms` answers (`down` a press), or `wait`
    /// passes.
    fn answer(&mut self, sent_ms: f64, down: bool, wait: Duration) -> Option<Sample> {
        let until = Instant::now() + wait;
        let mut from = self.samples.len();
        loop {
            if let Some(s) = analysis::first_answer(&self.samples[from..], sent_ms, down) {
                return Some(s);
            }
            from = self.samples.len();
            let left = until.checked_duration_since(Instant::now())?;
            match self.recv.recv_timeout(left) {
                Ok(Ok(s)) => self.samples.push(s),
                Ok(Err(e)) => self.error = Some(e),
                Err(RecvTimeoutError::Timeout) => return None,
                Err(RecvTimeoutError::Disconnected) => return None,
            }
        }
    }
}

fn spawn_player(o: &Options) -> Result<Child, String> {
    let log = std::fs::File::create(o.out.join("player.log")).map_err(|e| e.to_string())?;
    let err = log.try_clone().map_err(|e| e.to_string())?;
    Command::new(&o.player[0])
        .args(&o.player[1..])
        .arg("--probe-flash")
        .arg("--latency-log")
        .arg(o.out.join("latency.csv"))
        .stdout(log)
        .stderr(err)
        .spawn()
        .map_err(|e| format!("{}: {e}", o.player[0]))
}

fn spawn_presentmon(exe: &Path, pid: u32, out: &Path) -> Result<Child, String> {
    let log = std::fs::File::create(out.join("presentmon.log")).map_err(|e| e.to_string())?;
    let err = log.try_clone().map_err(|e| e.to_string())?;
    Command::new(exe)
        .args(["--process_id", &pid.to_string(), "--output_file"])
        .arg(out.join("presentmon.csv"))
        .args([
            "--qpc_time_ms",
            "--terminate_on_proc_exit",
            "--no_console_stats",
            "--stop_existing_session",
            "--session_name",
            "latency_probe",
            // PresentMon warned of overflowing the default 2,048 in a windowed Vulkan run.
            "--set_circular_buffer_size",
            "8192",
        ])
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(err)
        .spawn()
        .map_err(|e| format!("{}: {e}", exe.display()))
}

/// Waits up to `limit` for `child` to end; kills it after.
fn end(child: &mut Child, limit: Duration, what: &str) {
    let until = Instant::now() + limit;
    while Instant::now() < until {
        if let Ok(Some(_)) = child.try_wait() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    eprintln!("{what} still running after {limit:?}: stopped");
    let _ = child.kill();
    let _ = child.wait();
}

struct KeepAwake;
impl Drop for KeepAwake {
    fn drop(&mut self) {
        // SAFETY: plain call restoring default thread execution state.
        unsafe {
            SetThreadExecutionState(ES_CONTINUOUS);
        }
    }
}

struct ChildGuard {
    child: Option<Child>,
    what: &'static str,
}

impl ChildGuard {
    fn new(child: Child, what: &'static str) -> Self {
        Self {
            child: Some(child),
            what,
        }
    }

    fn finish(&mut self, limit: Duration) {
        if let Some(mut c) = self.child.take() {
            end(&mut c, limit, self.what);
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

pub fn run(o: &Options) -> Result<String, String> {
    // SAFETY: plain calls: window coordinates in pixels, and the display kept on.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED);
    }
    let _awake = KeepAwake;
    std::fs::create_dir_all(&o.out).map_err(|e| format!("{}: {e}", o.out.display()))?;
    std::fs::write(o.out.join("clock.txt"), format!("{}\n", freq())).map_err(|e| e.to_string())?;
    let mut player = ChildGuard::new(spawn_player(o)?, "the player");
    let pid = player.child.as_ref().expect("spawned").id();
    let started = Instant::now();
    let hwnd = loop {
        if let Some(h) = window_of(pid) {
            break h;
        }
        if let Ok(Some(s)) = player.child.as_mut().expect("spawned").try_wait() {
            let _ = player.child.take();
            return Err(format!(
                "the player ended before its window showed ({s}): see player.log"
            ));
        }
        if started.elapsed() > Duration::from_secs(120) {
            return Err("the player's window didn't show in 2 minutes".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    eprintln!(
        "the player's window is up ({:.1} s)",
        started.elapsed().as_secs_f64()
    );
    let mut pm = match &o.presentmon {
        Some(exe) => Some(ChildGuard::new(
            spawn_presentmon(exe, pid, &o.out)?,
            "PresentMon",
        )),
        None => None,
    };
    let result = probe(o, hwnd);
    // SAFETY: a plain message to the player's window: its close button's.
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
    player.finish(Duration::from_secs(60));
    if let (Some(p), Some(exe)) = (&mut pm, &o.presentmon) {
        // Unelevated, PresentMon can't tell the process ended: its session is ended for it.
        if let Ok(mut term) = Command::new(exe)
            .args([
                "--terminate_existing_session",
                "--session_name",
                "latency_probe",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            end(&mut term, Duration::from_secs(15), "PresentMon terminate");
        }
        p.finish(Duration::from_secs(20));
    }
    drop(_awake);
    result?;
    let (ms, report) = analysis::analyze(&o.out)?;
    std::fs::write(o.out.join("measures.csv"), analysis::measures_csv(&ms))
        .map_err(|e| e.to_string())?;
    std::fs::write(o.out.join("report.txt"), &report).map_err(|e| e.to_string())?;
    Ok(report)
}

/// The presses, once the square shows: the window brought to the front for each.
fn probe(o: &Options, hwnd: HWND) -> Result<(), String> {
    std::thread::sleep(o.warmup);
    if !bring_forward(hwnd) {
        return Err("the player's window couldn't be brought to the front".into());
    }
    let stop = Arc::new(AtomicBool::new(false));
    let (send, recv) = channel();
    let watcher = {
        let stop = stop.clone();
        let h = hwnd.0 as isize;
        std::thread::spawn(move || watch(h, stop, send))
    };
    let mut screen = Screen {
        recv,
        samples: Vec::new(),
        error: None,
    };
    let mut presses = Vec::new();
    let result = (|| {
        if screen
            .answer(now_ms() - 1000.0, false, Duration::from_secs(10))
            .is_none()
        {
            return Err(format!(
                "no black square on screen in 10 s (is the player's window in front, with --probe-flash?){}",
                screen
                    .error
                    .as_ref()
                    .map_or(String::new(), |e| format!("; the duplication: {e}"))
            ));
        }
        let mut rng = Rng(now_ms().to_bits() | 1);
        let mut missed = 0;
        struct KeyUpGuard(bool);
        impl Drop for KeyUpGuard {
            fn drop(&mut self) {
                if self.0 {
                    send_key(VK_F9, true);
                }
            }
        }
        for i in 0..o.presses {
            std::thread::sleep(rng.between(40, 100));
            if !bring_forward(hwnd) {
                return Err(format!("the player's window lost the front at press {i}"));
            }
            let mut key_down = KeyUpGuard(false);
            for down in [true, false] {
                let sent_ms = now_ms();
                send_key(VK_F9, !down);
                key_down.0 = down;
                let seen = screen.answer(sent_ms, down, Duration::from_millis(500));
                presses.push(Press {
                    down,
                    sent_ms,
                    seen,
                });
                if seen.is_none() {
                    missed += 1;
                } else {
                    missed = 0;
                }
                if missed > 10 {
                    return Err(format!(
                        "no answer to 10 key events in a row (press {i}){}",
                        screen
                            .error
                            .as_ref()
                            .map_or(String::new(), |e| format!("; the duplication: {e}"))
                    ));
                }
                if down {
                    std::thread::sleep(rng.between(20, 50));
                }
            }
        }
        Ok(())
    })();
    stop.store(true, Ordering::Relaxed);
    let _ = watcher.join();
    // The images the watcher sent last (skip any transient capture errors so later samples aren't dropped).
    while let Ok(res) = screen.recv.try_recv() {
        if let Ok(s) = res {
            screen.samples.push(s);
        }
    }
    let mut samples = String::from("present_ms,acquired_ms,level\n");
    for s in &screen.samples {
        samples += &format!("{:.4},{:.4},{:.3}\n", s.present_ms, s.acquired_ms, s.level);
    }
    std::fs::write(o.out.join("samples.csv"), samples).map_err(|e| e.to_string())?;
    std::fs::write(o.out.join("presses.csv"), analysis::presses_csv(&presses))
        .map_err(|e| e.to_string())?;
    eprintln!("{} key events sent", presses.len());
    result
}
