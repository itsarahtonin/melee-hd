//! Clean-room, GPL-3.0-compatible NVIDIA Reflex (Low Latency) integration.
//!
//! - **Direct3D 12 (Windows):** dynamically loads the system driver's `nvapi64.dll` exclusively
//!   from `System32` via `LoadLibraryExW(..., LOAD_LIBRARY_SEARCH_SYSTEM32)` +
//!   `GetProcAddress("nvapi_QueryInterface")` with zero NVIDIA SDK headers or bundled binaries,
//!   and drives `NvAPI_D3D_SetSleepMode`, `NvAPI_D3D_Sleep`, `NvAPI_D3D_SetLatencyMarker`, and
//!   `NvAPI_D3D_GetLatency` against `wgpu`'s `ID3D12Device`.
//! - **Vulkan (Windows + Linux):** `VK_NV_low_latency2` activation is intentionally gated off for
//!   v0.4.0 because `wgpu 30.0.1`'s Vulkan HAL neither chains `VkSwapchainLatencyCreateInfoNV` at
//!   swapchain creation nor passes `VkPresentIdKHR` on present (and a timed-out `vkLatencySleepNV`
//!   timeline semaphore cannot be safely destroyed on drop). Vulkan reports Reflex as unavailable
//!   until upstream `wgpu-hal` adds swapchain latency opt-in and present IDs.
//! - **Every other GPU, backend, or OS:** zero-cost no-op.

use std::fmt;

use crate::text::Text;

/// NVIDIA PCI vendor ID (`0x10DE`).
#[cfg(windows)]
const NVIDIA_VENDOR_ID: u32 = 0x10DE;

/// User-facing NVIDIA Reflex low-latency setting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReflexMode {
    /// Disabled: no Reflex sleep pacing or latency markers.
    #[default]
    Off,
    /// Low-latency sleep pacing without forcing boost GPU clocks at idle.
    On,
    /// Low-latency sleep pacing plus GPU boost clocks (`lowLatencyBoost = true`).
    Boost,
}

impl ReflexMode {
    /// Settings panel choices and their localized labels.
    pub const CHOICES: [(ReflexMode, Text); 3] = [
        (ReflexMode::Off, Text::ReflexOff),
        (ReflexMode::On, Text::ReflexOn),
        (ReflexMode::Boost, Text::ReflexBoost),
    ];

    /// Persistence and CLI key (`off`, `on`, `boost`).
    pub fn key(self) -> &'static str {
        match self {
            ReflexMode::Off => "off",
            ReflexMode::On => "on",
            ReflexMode::Boost => "boost",
        }
    }

    /// Localized display label for the settings panel.
    pub fn name(self) -> &'static str {
        Self::CHOICES
            .iter()
            .find(|(m, _)| *m == self)
            .map_or("?", |(_, t)| t.get())
    }

    /// Parses a CLI or `settings.txt` value (`off`, `on`, `boost`).
    pub fn parse(v: &str) -> Result<ReflexMode, String> {
        match v.trim().to_ascii_lowercase().as_str() {
            "off" | "0" | "false" | "no" => Ok(ReflexMode::Off),
            "on" | "1" | "true" | "yes" => Ok(ReflexMode::On),
            "boost" | "on+boost" | "on-boost" | "2" => Ok(ReflexMode::Boost),
            _ => Err(format!("--reflex off|on|boost, not {v}")),
        }
    }

    /// Whether low-latency mode is enabled (`On` or `Boost`).
    pub const fn enabled(self) -> bool {
        !matches!(self, ReflexMode::Off)
    }

    /// Whether GPU boost clocks are requested (`Boost`).
    #[cfg(any(windows, test))]
    pub const fn boost(self) -> bool {
        matches!(self, ReflexMode::Boost)
    }
}

impl fmt::Display for ReflexMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.key())
    }
}

/// Active Reflex backend reported for diagnostics and the settings tooltip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackendKind {
    VulkanLowLatency2,
    Dx12NvApi,
    Unsupported,
}

impl BackendKind {
    /// Backend name shown inside `Text::ReflexActive` (`Active ({backend}).`).
    pub const fn label(self) -> Option<&'static str> {
        match self {
            BackendKind::VulkanLowLatency2 => Some("Vulkan"),
            BackendKind::Dx12NvApi => Some("DirectX 12"),
            BackendKind::Unsupported => None,
        }
    }
}

/// Verified NVIDIA Reflex runtime status published atomically for the Settings tooltip
/// (`present::reflex_status`). Reports [`ReflexStatus::Active`] ONLY after the driver accepts
/// enabling low-latency sleep mode (`set_sleep_mode` returns success), and reports
/// [`ReflexStatus::DisableFailed`] if switching back to `Off` is rejected by the driver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReflexStatus {
    /// No window has initialized yet.
    Uninitialized,
    /// Reflex is unsupported on this GPU/backend, or the driver rejected enabling sleep mode.
    Unavailable,
    /// Supported NVIDIA GPU/backend, currently off (driver init deferred or cleanly disabled).
    Ready,
    /// Reflex sleep mode was accepted by the driver on this backend.
    Active(BackendKind),
    /// Disabling Reflex sleep mode was rejected by the driver after it had been enabled;
    /// `melee-hd` immediately stopped calling sleep and markers, but the driver did not confirm
    /// disabling low-latency mode.
    DisableFailed(BackendKind),
}

impl ReflexStatus {
    /// Stable wire code for atomic status publishing (`present::reflex_status`).
    pub const fn code(self) -> u8 {
        match self {
            ReflexStatus::Uninitialized => 0,
            ReflexStatus::Unavailable => 1,
            ReflexStatus::Ready => 2,
            ReflexStatus::Active(BackendKind::VulkanLowLatency2) => 3,
            ReflexStatus::Active(BackendKind::Dx12NvApi) => 4,
            ReflexStatus::Active(BackendKind::Unsupported) => 1,
            ReflexStatus::DisableFailed(BackendKind::VulkanLowLatency2) => 5,
            ReflexStatus::DisableFailed(BackendKind::Dx12NvApi) => 6,
            ReflexStatus::DisableFailed(BackendKind::Unsupported) => 1,
        }
    }

    /// Decodes a wire code from [`ReflexStatus::code`].
    pub const fn from_code(code: u8) -> ReflexStatus {
        match code {
            1 => ReflexStatus::Unavailable,
            2 => ReflexStatus::Ready,
            3 => ReflexStatus::Active(BackendKind::VulkanLowLatency2),
            4 => ReflexStatus::Active(BackendKind::Dx12NvApi),
            5 => ReflexStatus::DisableFailed(BackendKind::VulkanLowLatency2),
            6 => ReflexStatus::DisableFailed(BackendKind::Dx12NvApi),
            _ => ReflexStatus::Uninitialized,
        }
    }
}

/// Per-frame pipeline marker passed to `vkSetLatencyMarkerNV` / `NvAPI_D3D_SetLatencyMarker`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Marker {
    SimulationStart,
    SimulationEnd,
    RenderSubmitStart,
    RenderSubmitEnd,
    PresentStart,
    PresentEnd,
    InputSample,
    OutOfBandRenderSubmitStart,
    OutOfBandRenderSubmitEnd,
    OutOfBandPresentStart,
    OutOfBandPresentEnd,
}

/// Clean-room public NVAPI interface IDs, version macro, and `#[repr(C)]` parameter layouts.
///
/// Compiled on all platforms so ABI layout tests run on Windows, Linux, and macOS alike.
#[allow(dead_code)]
pub(crate) mod nvapi_abi {
    use super::Marker;

    pub const NVAPI_OK: i32 = 0;

    /// Public `nvapi_QueryInterface` function IDs.
    pub const ID_INITIALIZE: u32 = 0x0150_E828;
    pub const ID_UNLOAD: u32 = 0xD22B_DD7E;
    pub const ID_D3D_SET_SLEEP_MODE: u32 = 0xAC1C_A9E0;
    pub const ID_D3D_SLEEP: u32 = 0x852C_D1D2;
    pub const ID_D3D_SET_LATENCY_MARKER: u32 = 0xD998_4C05;
    pub const ID_D3D_GET_LATENCY: u32 = 0x1A58_7F9C;

    /// Equivalent of NVAPI's `MAKE_NVAPI_VERSION(typeName, ver)`: `(sizeof(T) as u32) | (ver << 16)`.
    pub const fn make_version<T>(ver: u32) -> u32 {
        (std::mem::size_of::<T>() as u32) | (ver << 16)
    }

    /// Maps [`Marker`] to NVAPI's `NV_LATENCY_MARKER_TYPE` integer discriminant.
    ///
    /// Note the offset after `TRIGGER_FLASH = 7`: NVAPI reserves `PC_LATENCY_PING = 8`, so
    /// `OUT_OF_BAND_*` start at `9` (unlike Vulkan's `VkLatencyMarkerNV`, which starts at `8`).
    pub const fn marker_type(marker: Marker) -> u32 {
        match marker {
            Marker::SimulationStart => 0,
            Marker::SimulationEnd => 1,
            Marker::RenderSubmitStart => 2,
            Marker::RenderSubmitEnd => 3,
            Marker::PresentStart => 4,
            Marker::PresentEnd => 5,
            Marker::InputSample => 6,
            Marker::OutOfBandRenderSubmitStart => 9,
            Marker::OutOfBandRenderSubmitEnd => 10,
            Marker::OutOfBandPresentStart => 11,
            Marker::OutOfBandPresentEnd => 12,
        }
    }

    /// `NV_SET_SLEEP_MODE_PARAMS_V1` (44 bytes, version `0x0001_002C`).
    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct NvSetSleepModeParamsV1 {
        pub version: u32,
        pub low_latency_mode: u8,
        pub low_latency_boost: u8,
        pub _pad: [u8; 2],
        pub minimum_interval_us: u32,
        pub use_markers_to_optimize: u8,
        pub rsvd: [u8; 31],
    }

    impl NvSetSleepModeParamsV1 {
        pub const VERSION: u32 = make_version::<Self>(1);

        pub const fn new(
            low_latency_mode: bool,
            low_latency_boost: bool,
            minimum_interval_us: u32,
            use_markers_to_optimize: bool,
        ) -> Self {
            Self {
                version: Self::VERSION,
                low_latency_mode: low_latency_mode as u8,
                low_latency_boost: low_latency_boost as u8,
                _pad: [0; 2],
                minimum_interval_us,
                use_markers_to_optimize: use_markers_to_optimize as u8,
                rsvd: [0; 31],
            }
        }
    }

    /// `NV_LATENCY_MARKER_PARAMS_V1` (88 bytes, version `0x0001_0058`).
    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct NvLatencyMarkerParamsV1 {
        pub version: u32,
        pub frame_id: u64,
        pub marker_type: u32,
        pub rsvd: [u8; 64],
    }

    impl NvLatencyMarkerParamsV1 {
        pub const VERSION: u32 = make_version::<Self>(1);

        pub const fn new(frame_id: u64, marker: Marker) -> Self {
            Self {
                version: Self::VERSION,
                frame_id,
                marker_type: marker_type(marker),
                rsvd: [0; 64],
            }
        }
    }

    /// Per-frame timing entry inside [`NvLatencyResultParamsV1`] (240 bytes).
    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct NvLatencyFrameReport {
        pub frame_id: u64,
        pub input_sample_time: u64,
        pub sim_start_time: u64,
        pub sim_end_time: u64,
        pub render_submit_start_time: u64,
        pub render_submit_end_time: u64,
        pub present_start_time: u64,
        pub present_end_time: u64,
        pub driver_start_time: u64,
        pub driver_end_time: u64,
        pub os_render_queue_start_time: u64,
        pub os_render_queue_end_time: u64,
        pub gpu_render_start_time: u64,
        pub gpu_render_end_time: u64,
        pub gpu_active_render_time_us: u32,
        pub gpu_frame_time_us: u32,
        pub rsvd: [u8; 120],
    }

    impl Default for NvLatencyFrameReport {
        fn default() -> Self {
            Self {
                frame_id: 0,
                input_sample_time: 0,
                sim_start_time: 0,
                sim_end_time: 0,
                render_submit_start_time: 0,
                render_submit_end_time: 0,
                present_start_time: 0,
                present_end_time: 0,
                driver_start_time: 0,
                driver_end_time: 0,
                os_render_queue_start_time: 0,
                os_render_queue_end_time: 0,
                gpu_render_start_time: 0,
                gpu_render_end_time: 0,
                gpu_active_render_time_us: 0,
                gpu_frame_time_us: 0,
                rsvd: [0; 120],
            }
        }
    }

    /// `NV_LATENCY_RESULT_PARAMS_V1` (15400 bytes, version `0x0001_3C28`).
    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct NvLatencyResultParamsV1 {
        pub version: u32,
        pub frame_report: [NvLatencyFrameReport; 64],
        pub rsvd: [u8; 32],
    }

    impl NvLatencyResultParamsV1 {
        pub const VERSION: u32 = make_version::<Self>(1);
    }

    impl Default for NvLatencyResultParamsV1 {
        fn default() -> Self {
            Self {
                version: Self::VERSION,
                frame_report: [NvLatencyFrameReport::default(); 64],
                rsvd: [0; 32],
            }
        }
    }
}

/// Requests a `wgpu` device and queue from `adapter`.
///
/// Returns `(device, queue, vulkan_low_latency2_enabled)`. Vulkan `VK_NV_low_latency2` activation
/// is disabled for v0.4.0 because `wgpu 30.0.1`'s Vulkan HAL neither chains
/// `VkSwapchainLatencyCreateInfoNV` at swapchain creation nor passes `VkPresentIdKHR` on present,
/// so this always opens via standard `adapter.request_device` and reports `false` until upstream
/// `wgpu-hal` supports swapchain latency opt-in and present IDs.
pub fn request_device_with_reflex(
    adapter: &wgpu::Adapter,
    desc: &wgpu::DeviceDescriptor<'_>,
) -> Result<(wgpu::Device, wgpu::Queue, bool), wgpu::RequestDeviceError> {
    let (device, queue) = pollster::block_on(adapter.request_device(desc))?;
    Ok((device, queue, false))
}

/// Maps [`Marker`] to Vulkan's `VkLatencyMarkerNV` (kept tested for future `VK_NV_low_latency2`
/// enablement once `wgpu-hal` supports `VkSwapchainLatencyCreateInfoNV` and `VkPresentIdKHR`).
#[cfg(all(test, any(windows, target_os = "linux")))]
pub(crate) fn vk_marker(marker: Marker) -> ash::vk::LatencyMarkerNV {
    use ash::vk::LatencyMarkerNV as V;
    match marker {
        Marker::SimulationStart => V::SIMULATION_START,
        Marker::SimulationEnd => V::SIMULATION_END,
        Marker::RenderSubmitStart => V::RENDERSUBMIT_START,
        Marker::RenderSubmitEnd => V::RENDERSUBMIT_END,
        Marker::PresentStart => V::PRESENT_START,
        Marker::PresentEnd => V::PRESENT_END,
        Marker::InputSample => V::INPUT_SAMPLE,
        Marker::OutOfBandRenderSubmitStart => V::OUT_OF_BAND_RENDERSUBMIT_START,
        Marker::OutOfBandRenderSubmitEnd => V::OUT_OF_BAND_RENDERSUBMIT_END,
        Marker::OutOfBandPresentStart => V::OUT_OF_BAND_PRESENT_START,
        Marker::OutOfBandPresentEnd => V::OUT_OF_BAND_PRESENT_END,
    }
}

#[cfg(windows)]
mod dx12_nvapi {
    use std::ffi::c_void;
    use std::sync::OnceLock;

    use windows::Win32::Foundation::{FreeLibrary, HMODULE};
    use windows::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    use windows::core::{Interface, s, w};

    use super::nvapi_abi::{
        self, NVAPI_OK, NvLatencyMarkerParamsV1, NvLatencyResultParamsV1, NvSetSleepModeParamsV1,
    };
    use super::{Marker, ReflexMode};

    type QueryInterfaceFn = unsafe extern "C" fn(u32) -> *const c_void;
    type InitFn = unsafe extern "C" fn() -> i32;
    type SetSleepModeFn = unsafe extern "C" fn(*mut c_void, *const NvSetSleepModeParamsV1) -> i32;
    type SleepFn = unsafe extern "C" fn(*mut c_void) -> i32;
    type SetMarkerFn = unsafe extern "C" fn(*mut c_void, *const NvLatencyMarkerParamsV1) -> i32;
    type GetLatencyFn = unsafe extern "C" fn(*mut c_void, *mut NvLatencyResultParamsV1) -> i32;

    /// Dynamically resolved entry points from the system NVIDIA driver's `nvapi64.dll`.
    ///
    /// Initialized once per process (`NvAPI_Initialize`) and kept loaded for the process lifetime:
    /// calling `NvAPI_Unload` or `FreeLibrary` while any `ID3D12Device` / `wgpu::Instance` is
    /// still alive tears down NVAPI state underneath NVIDIA's D3D12 UMD and crashes during device
    /// release. Individual [`Dx12NvApi`] instances cleanly disable sleep mode on drop.
    #[derive(Clone, Copy)]
    struct NvApiLib {
        set_sleep_mode: SetSleepModeFn,
        sleep: SleepFn,
        set_marker: SetMarkerFn,
        #[allow(dead_code)]
        get_latency: GetLatencyFn,
    }

    // SAFETY: resolved DLL function pointers are immutable and thread-safe to share.
    unsafe impl Send for NvApiLib {}
    unsafe impl Sync for NvApiLib {}

    static NVAPI_LIB: OnceLock<Option<NvApiLib>> = OnceLock::new();

    /// Releases a newly loaded `HMODULE` if symbol resolution or `NvAPI_Initialize` fails.
    struct FreeOnFailure(Option<HMODULE>);

    impl Drop for FreeOnFailure {
        fn drop(&mut self) {
            if let Some(module) = self.0.take() {
                // SAFETY: `module` was returned by `LoadLibraryExW` and initialization failed
                // before `NvAPI_Initialize` succeeded, so no live pointers reference it.
                unsafe {
                    let _ = FreeLibrary(module);
                }
            }
        }
    }

    fn load_lib() -> Option<NvApiLib> {
        *NVAPI_LIB.get_or_init(|| {
            // SAFETY: loads the system NVIDIA driver DLL exclusively from System32 if present,
            // resolves its exported `nvapi_QueryInterface` symbol and documented public Reflex
            // entry points, and initializes NVAPI once for the process. Any failure frees the
            // module before returning `None`.
            unsafe {
                let module =
                    LoadLibraryExW(w!("nvapi64.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
                let mut guard = FreeOnFailure(Some(module));
                let qi_raw = GetProcAddress(module, s!("nvapi_QueryInterface"))?;
                let qi: QueryInterfaceFn = std::mem::transmute(qi_raw);

                let init_ptr = qi(nvapi_abi::ID_INITIALIZE);
                let unload_ptr = qi(nvapi_abi::ID_UNLOAD);
                let set_sleep_mode_ptr = qi(nvapi_abi::ID_D3D_SET_SLEEP_MODE);
                let sleep_ptr = qi(nvapi_abi::ID_D3D_SLEEP);
                let set_marker_ptr = qi(nvapi_abi::ID_D3D_SET_LATENCY_MARKER);
                let get_latency_ptr = qi(nvapi_abi::ID_D3D_GET_LATENCY);

                if init_ptr.is_null()
                    || unload_ptr.is_null()
                    || set_sleep_mode_ptr.is_null()
                    || sleep_ptr.is_null()
                    || set_marker_ptr.is_null()
                    || get_latency_ptr.is_null()
                {
                    return None;
                }

                let init = std::mem::transmute::<*const c_void, InitFn>(init_ptr);
                if init() != NVAPI_OK {
                    return None;
                }

                // Keep the DLL resident once `NvAPI_Initialize` succeeds (see `NvApiLib` docs).
                guard.0 = None;
                Some(NvApiLib {
                    set_sleep_mode: std::mem::transmute::<*const c_void, SetSleepModeFn>(
                        set_sleep_mode_ptr,
                    ),
                    sleep: std::mem::transmute::<*const c_void, SleepFn>(sleep_ptr),
                    set_marker: std::mem::transmute::<*const c_void, SetMarkerFn>(set_marker_ptr),
                    get_latency: std::mem::transmute::<*const c_void, GetLatencyFn>(
                        get_latency_ptr,
                    ),
                })
            }
        })
    }

    pub struct Dx12NvApi {
        lib: NvApiLib,
        /// Cloned `wgpu::Device` keeping the `ID3D12Device` alive until after sleep mode is
        /// disabled on drop.
        device: wgpu::Device,
        configured_mode: Option<ReflexMode>,
    }

    impl Dx12NvApi {
        pub fn new(device: &wgpu::Device) -> Option<Self> {
            // Verify this is actually a DX12 wgpu device before touching NVAPI.
            // SAFETY: read-only check that `device` wraps a DX12 HAL device.
            unsafe {
                device.as_hal::<wgpu::hal::api::Dx12>()?;
            }
            let lib = load_lib()?;
            Some(Self {
                lib,
                device: device.clone(),
                configured_mode: None,
            })
        }

        fn with_raw_d3d12<R>(&self, f: impl FnOnce(*mut c_void) -> R) -> Option<R> {
            // SAFETY: `self.device` is a live DX12 `wgpu::Device`; the raw `ID3D12Device` pointer
            // is used only synchronously while `hal_dev` is held.
            unsafe {
                let hal_dev = self.device.as_hal::<wgpu::hal::api::Dx12>()?;
                let raw = hal_dev.raw_device().as_raw();
                Some(f(raw))
            }
        }

        pub fn is_enabled(&self) -> bool {
            self.configured_mode.is_some_and(ReflexMode::enabled)
        }

        pub fn configure(
            &mut self,
            mode: ReflexMode,
            force: bool,
            minimum_interval_us: u32,
        ) -> bool {
            if !force && self.configured_mode == Some(mode) {
                return true;
            }
            let params = NvSetSleepModeParamsV1::new(
                mode.enabled(),
                mode.boost(),
                minimum_interval_us,
                mode.enabled(),
            );
            let ok = self
                .with_raw_d3d12(|raw| {
                    // SAFETY: `raw` is a valid `ID3D12Device*` and `params` has valid version/size.
                    unsafe { (self.lib.set_sleep_mode)(raw, &raw const params) == NVAPI_OK }
                })
                .unwrap_or(false);
            if ok {
                self.configured_mode = Some(mode);
            }
            ok
        }

        pub fn sleep(&mut self, mode: ReflexMode) -> bool {
            if !mode.enabled() {
                return false;
            }
            if self.configured_mode != Some(mode) && !self.configure(mode, false, 0) {
                return false;
            }
            self.with_raw_d3d12(|raw| {
                // SAFETY: `raw` is a valid `ID3D12Device*`.
                unsafe { (self.lib.sleep)(raw) == NVAPI_OK }
            })
            .unwrap_or(false)
        }

        pub fn marker(&self, mode: ReflexMode, frame_id: u64, marker: Marker) {
            if !mode.enabled() || frame_id == 0 {
                return;
            }
            let params = NvLatencyMarkerParamsV1::new(frame_id, marker);
            let _ = self.with_raw_d3d12(|raw| {
                // SAFETY: `raw` is a valid `ID3D12Device*` and `params` has valid version/size.
                unsafe { (self.lib.set_marker)(raw, &raw const params) }
            });
        }

        #[cfg(test)]
        pub fn get_latency(&self) -> Option<NvLatencyResultParamsV1> {
            let mut result = NvLatencyResultParamsV1::default();
            let ok = self.with_raw_d3d12(|raw| {
                // SAFETY: `raw` is a valid `ID3D12Device*` and `result` is properly initialized.
                unsafe { (self.lib.get_latency)(raw, &raw mut result) == NVAPI_OK }
            })?;
            ok.then_some(result)
        }
    }

    impl Drop for Dx12NvApi {
        fn drop(&mut self) {
            if self.configured_mode.is_some_and(ReflexMode::enabled) {
                let _ = self.configure(ReflexMode::Off, true, 0);
            }
        }
    }
}

#[cfg(test)]
struct MockBackend {
    accept_sleep_mode: bool,
    accept_disable: std::sync::Arc<std::sync::atomic::AtomicBool>,
    configured_mode: Option<ReflexMode>,
    sleep_calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    marker_calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

#[cfg(test)]
impl MockBackend {
    fn new(accept_sleep_mode: bool) -> Self {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicUsize};
        Self {
            accept_sleep_mode,
            accept_disable: Arc::new(AtomicBool::new(true)),
            configured_mode: None,
            sleep_calls: Arc::new(AtomicUsize::new(0)),
            marker_calls: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn is_enabled(&self) -> bool {
        self.configured_mode.is_some_and(ReflexMode::enabled)
    }

    fn configure(&mut self, mode: ReflexMode, force: bool, _minimum_interval_us: u32) -> bool {
        use std::sync::atomic::Ordering;
        if !force && self.configured_mode == Some(mode) {
            return true;
        }
        let ok = if mode.enabled() {
            self.accept_sleep_mode
        } else {
            self.accept_disable.load(Ordering::SeqCst)
        };
        if ok {
            self.configured_mode = Some(mode);
        }
        ok
    }

    fn sleep(&mut self, mode: ReflexMode) -> bool {
        use std::sync::atomic::Ordering;
        if !mode.enabled() || self.configured_mode != Some(mode) {
            return false;
        }
        self.sleep_calls.fetch_add(1, Ordering::SeqCst);
        true
    }

    fn marker(&self, mode: ReflexMode, frame_id: u64, _marker: Marker) {
        use std::sync::atomic::Ordering;
        if !mode.enabled() || frame_id == 0 {
            return;
        }
        self.marker_calls.fetch_add(1, Ordering::SeqCst);
    }
}

enum Backend {
    /// Windows DX12 NVIDIA device whose `nvapi64.dll` load and `NvAPI_Initialize` are deferred
    /// until `ReflexMode` is first enabled (`On` or `Boost`).
    #[cfg(windows)]
    PendingDx12(wgpu::Device),
    #[cfg(windows)]
    Dx12(dx12_nvapi::Dx12NvApi),
    #[cfg(test)]
    PendingMock {
        kind: BackendKind,
        init: Option<Box<dyn FnOnce() -> Option<MockBackend>>>,
    },
    #[cfg(test)]
    Mock {
        kind: BackendKind,
        mock: MockBackend,
    },
    Unsupported,
}

/// Backend-agnostic NVIDIA Reflex controller owned by the window (`present::Shown`).
pub struct Reflex {
    backend: Backend,
    mode: ReflexMode,
    /// True only when the backend accepted the currently requested enabled mode (`On` or `Boost`).
    configured_active: bool,
    /// True when the user switched to `Off` after the driver had accepted an enabled mode, and
    /// `set_sleep_mode(false)` failed.
    disable_failed: bool,
    next_frame_id: u64,
}

impl Reflex {
    /// Creates a Reflex controller for `adapter` / `device`.
    ///
    /// When `initial_mode` is [`ReflexMode::Off`], `nvapi64.dll` loading and `NvAPI_Initialize`
    /// are deferred until the first time Reflex is switched to `On` or `Boost`. Gracefully
    /// returns a zero-cost no-op controller on Vulkan (disabled for v0.4.0 pending upstream
    /// `wgpu-hal` swapchain latency opt-in and present IDs), non-NVIDIA GPUs, macOS, OpenGL,
    /// missing `nvapi64.dll`, or unsupported drivers.
    pub fn new(
        adapter: &wgpu::Adapter,
        device: &wgpu::Device,
        surface: Option<&wgpu::Surface<'static>>,
        vulkan_low_latency2_enabled: bool,
        initial_mode: ReflexMode,
    ) -> Reflex {
        let info = adapter.get_info();
        let backend = Self::prepare_backend(&info, device, vulkan_low_latency2_enabled);
        let mut reflex = Reflex {
            backend,
            mode: initial_mode,
            configured_active: false,
            disable_failed: false,
            next_frame_id: 0,
        };
        if initial_mode.enabled() {
            reflex.configure(initial_mode, surface, true);
        }
        reflex
    }

    /// Creates a permanently unsupported no-op controller (for tests or headless runs).
    #[cfg(test)]
    pub fn unsupported(initial_mode: ReflexMode) -> Reflex {
        Reflex {
            backend: Backend::Unsupported,
            mode: initial_mode,
            configured_active: false,
            disable_failed: false,
            next_frame_id: 0,
        }
    }

    #[cfg(test)]
    fn with_lazy_mock(
        kind: BackendKind,
        init: impl FnOnce() -> Option<MockBackend> + 'static,
        initial_mode: ReflexMode,
    ) -> Reflex {
        let mut reflex = Reflex {
            backend: Backend::PendingMock {
                kind,
                init: Some(Box::new(init)),
            },
            mode: initial_mode,
            configured_active: false,
            disable_failed: false,
            next_frame_id: 0,
        };
        if initial_mode.enabled() {
            reflex.configure(initial_mode, None, true);
        }
        reflex
    }

    #[allow(unused_variables)]
    fn prepare_backend(
        info: &wgpu::AdapterInfo,
        device: &wgpu::Device,
        vulkan_low_latency2_enabled: bool,
    ) -> Backend {
        // Vulkan `VK_NV_low_latency2` is disabled for v0.4.0 because `wgpu-hal` neither chains
        // `VkSwapchainLatencyCreateInfoNV` at swapchain creation nor passes `VkPresentIdKHR`.
        #[cfg(windows)]
        if info.backend == wgpu::Backend::Dx12 && info.vendor == NVIDIA_VENDOR_ID {
            // Verify `device` is actually a DX12 HAL device without touching `nvapi64.dll`.
            // SAFETY: read-only check that `device` wraps a DX12 HAL device.
            let is_dx12 = unsafe { device.as_hal::<wgpu::hal::api::Dx12>().is_some() };
            if is_dx12 {
                return Backend::PendingDx12(device.clone());
            }
        }

        Backend::Unsupported
    }

    /// Completes deferred NVAPI initialization on first enable (`On` or `Boost`).
    fn ensure_initialized(&mut self) {
        match std::mem::replace(&mut self.backend, Backend::Unsupported) {
            #[cfg(windows)]
            Backend::PendingDx12(device) => {
                self.backend = match dx12_nvapi::Dx12NvApi::new(&device) {
                    Some(dx) => Backend::Dx12(dx),
                    None => Backend::Unsupported,
                };
            }
            #[cfg(test)]
            Backend::PendingMock { kind, mut init } => {
                self.backend = match init.take().and_then(|f| f()) {
                    Some(mock) => Backend::Mock { kind, mock },
                    None => Backend::Unsupported,
                };
            }
            other => {
                self.backend = other;
            }
        }
    }

    /// Which Reflex backend this window supports (or [`BackendKind::Unsupported`]).
    pub fn backend(&self) -> BackendKind {
        match &self.backend {
            #[cfg(windows)]
            Backend::PendingDx12(_) | Backend::Dx12(_) => BackendKind::Dx12NvApi,
            #[cfg(test)]
            Backend::PendingMock { kind, .. } | Backend::Mock { kind, .. } => *kind,
            Backend::Unsupported => BackendKind::Unsupported,
        }
    }

    /// Verified status for Settings and diagnostics: reports [`ReflexStatus::Active`] ONLY after
    /// the driver accepts enabling sleep mode (`set_sleep_mode` returned success), and reports
    /// [`ReflexStatus::DisableFailed`] when switching back to `Off` was rejected by the driver.
    pub fn status(&self) -> ReflexStatus {
        if matches!(self.backend, Backend::Unsupported) {
            return ReflexStatus::Unavailable;
        }
        if !self.mode.enabled() {
            return if self.disable_failed {
                ReflexStatus::DisableFailed(self.backend())
            } else {
                ReflexStatus::Ready
            };
        }
        if self.configured_active {
            ReflexStatus::Active(self.backend())
        } else {
            ReflexStatus::Unavailable
        }
    }

    /// Whether Reflex sleep mode is currently active (requested enabled AND accepted by driver).
    #[cfg(test)]
    pub fn active(&self) -> bool {
        self.mode.enabled() && self.configured_active
    }

    /// Whether Reflex is backed by a supported NVIDIA driver on this window.
    #[cfg(test)]
    pub fn supported(&self) -> bool {
        !matches!(self.backend, Backend::Unsupported)
    }

    /// Current user-requested mode.
    #[cfg(test)]
    pub fn mode(&self) -> ReflexMode {
        self.mode
    }

    /// Configures Reflex mode (`minimumIntervalUs = 0` so `jit.rs` remains authoritative for
    /// frame pacing).
    pub fn configure(
        &mut self,
        mode: ReflexMode,
        surface: Option<&wgpu::Surface<'static>>,
        swapchain_changed: bool,
    ) {
        self.configure_with_interval(mode, surface, swapchain_changed, 0);
    }

    #[allow(unused_variables)]
    fn configure_with_interval(
        &mut self,
        mode: ReflexMode,
        surface: Option<&wgpu::Surface<'static>>,
        swapchain_changed: bool,
        minimum_interval_us: u32,
    ) -> bool {
        self.mode = mode;
        if !mode.enabled() {
            // Stop issuing sleep and marker calls immediately when `Off` is requested, even if the
            // driver rejects disabling low-latency mode.
            self.configured_active = false;
            return match &mut self.backend {
                #[cfg(windows)]
                Backend::PendingDx12(_) => {
                    self.disable_failed = false;
                    false
                }
                #[cfg(windows)]
                Backend::Dx12(dx) => {
                    let was_enabled = dx.is_enabled();
                    let ok = dx.configure(mode, swapchain_changed, minimum_interval_us);
                    self.disable_failed = !ok && (was_enabled || self.disable_failed);
                    ok
                }
                #[cfg(test)]
                Backend::PendingMock { .. } => {
                    self.disable_failed = false;
                    false
                }
                #[cfg(test)]
                Backend::Mock { mock, .. } => {
                    let was_enabled = mock.is_enabled();
                    let ok = mock.configure(mode, swapchain_changed, minimum_interval_us);
                    self.disable_failed = !ok && (was_enabled || self.disable_failed);
                    ok
                }
                Backend::Unsupported => {
                    self.disable_failed = false;
                    false
                }
            };
        }
        self.disable_failed = false;
        self.ensure_initialized();
        let ok = match &mut self.backend {
            #[cfg(windows)]
            Backend::Dx12(dx) => dx.configure(mode, swapchain_changed, minimum_interval_us),
            #[cfg(test)]
            Backend::Mock { mock, .. } => {
                mock.configure(mode, swapchain_changed, minimum_interval_us)
            }
            #[cfg(windows)]
            Backend::PendingDx12(_) => false,
            #[cfg(test)]
            Backend::PendingMock { .. } => false,
            Backend::Unsupported => false,
        };
        self.configured_active = ok;
        ok
    }

    /// Calls `NvAPI_D3D_Sleep` right before tick/input sampling. No-op when `mode == Off`,
    /// unsupported, or not successfully configured.
    #[allow(unused_variables)]
    pub fn sleep(&mut self, surface: Option<&wgpu::Surface<'static>>) -> bool {
        if !self.mode.enabled() || !self.configured_active {
            return false;
        }
        match &mut self.backend {
            #[cfg(windows)]
            Backend::Dx12(dx) => dx.sleep(self.mode),
            #[cfg(test)]
            Backend::Mock { mock, .. } => mock.sleep(self.mode),
            #[cfg(windows)]
            Backend::PendingDx12(_) => false,
            #[cfg(test)]
            Backend::PendingMock { .. } => false,
            Backend::Unsupported => false,
        }
    }

    /// Allocates the next strictly monotonically increasing non-zero frame ID (starts at 1).
    pub fn begin_frame(&mut self) -> u64 {
        self.next_frame_id = self.next_frame_id.wrapping_add(1).max(1);
        self.next_frame_id
    }

    /// Emits a Reflex latency marker for `frame_id`. No-op when `mode == Off`, `frame_id == 0`,
    /// unsupported, or not successfully configured.
    #[allow(unused_variables)]
    pub fn marker(&self, surface: Option<&wgpu::Surface<'static>>, frame_id: u64, marker: Marker) {
        if !self.mode.enabled() || !self.configured_active || frame_id == 0 {
            return;
        }
        match &self.backend {
            #[cfg(windows)]
            Backend::Dx12(dx) => dx.marker(self.mode, frame_id, marker),
            #[cfg(test)]
            Backend::Mock { mock, .. } => mock.marker(self.mode, frame_id, marker),
            #[cfg(windows)]
            Backend::PendingDx12(_) => {}
            #[cfg(test)]
            Backend::PendingMock { .. } => {}
            Backend::Unsupported => {}
        }
    }

    /// Disables sleep mode on `surface` right before destroying or recreating its swapchain.
    #[allow(unused_variables)]
    pub fn disable_on_surface(&mut self, surface: &wgpu::Surface<'static>) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reflex_mode_parse_and_round_trip() {
        assert_eq!(ReflexMode::default(), ReflexMode::Off);
        for mode in [ReflexMode::Off, ReflexMode::On, ReflexMode::Boost] {
            let parsed = ReflexMode::parse(mode.key()).expect("round-trip parse");
            assert_eq!(parsed, mode);
            assert_eq!(mode.to_string(), mode.key());
        }
        assert_eq!(ReflexMode::parse("OFF").unwrap(), ReflexMode::Off);
        assert_eq!(ReflexMode::parse("On").unwrap(), ReflexMode::On);
        assert_eq!(ReflexMode::parse("on+boost").unwrap(), ReflexMode::Boost);
        assert_eq!(ReflexMode::parse("on-boost").unwrap(), ReflexMode::Boost);
        assert!(ReflexMode::parse("invalid").is_err());

        assert!(!ReflexMode::Off.enabled());
        assert!(!ReflexMode::Off.boost());
        assert!(ReflexMode::On.enabled());
        assert!(!ReflexMode::On.boost());
        assert!(ReflexMode::Boost.enabled());
        assert!(ReflexMode::Boost.boost());
    }

    #[test]
    fn nvapi_abi_struct_layouts_and_versions() {
        use std::mem::{offset_of, size_of};

        use nvapi_abi::{
            NvLatencyFrameReport, NvLatencyMarkerParamsV1, NvLatencyResultParamsV1,
            NvSetSleepModeParamsV1, make_version, marker_type,
        };

        assert_eq!(size_of::<NvSetSleepModeParamsV1>(), 44);
        assert_eq!(NvSetSleepModeParamsV1::VERSION, 0x0001_002C);
        assert_eq!(
            NvSetSleepModeParamsV1::VERSION,
            make_version::<NvSetSleepModeParamsV1>(1)
        );
        assert_eq!(offset_of!(NvSetSleepModeParamsV1, version), 0);
        assert_eq!(offset_of!(NvSetSleepModeParamsV1, low_latency_mode), 4);
        assert_eq!(offset_of!(NvSetSleepModeParamsV1, low_latency_boost), 5);
        assert_eq!(offset_of!(NvSetSleepModeParamsV1, minimum_interval_us), 8);
        assert_eq!(
            offset_of!(NvSetSleepModeParamsV1, use_markers_to_optimize),
            12
        );

        assert_eq!(size_of::<NvLatencyMarkerParamsV1>(), 88);
        assert_eq!(NvLatencyMarkerParamsV1::VERSION, 0x0001_0058);
        assert_eq!(offset_of!(NvLatencyMarkerParamsV1, version), 0);
        assert_eq!(offset_of!(NvLatencyMarkerParamsV1, frame_id), 8);
        assert_eq!(offset_of!(NvLatencyMarkerParamsV1, marker_type), 16);

        assert_eq!(size_of::<NvLatencyFrameReport>(), 240);
        assert_eq!(size_of::<NvLatencyResultParamsV1>(), 15400);
        assert_eq!(NvLatencyResultParamsV1::VERSION, 0x0001_3C28);
        assert_eq!(offset_of!(NvLatencyResultParamsV1, frame_report), 8);

        assert_eq!(marker_type(Marker::SimulationStart), 0);
        assert_eq!(marker_type(Marker::SimulationEnd), 1);
        assert_eq!(marker_type(Marker::RenderSubmitStart), 2);
        assert_eq!(marker_type(Marker::RenderSubmitEnd), 3);
        assert_eq!(marker_type(Marker::PresentStart), 4);
        assert_eq!(marker_type(Marker::PresentEnd), 5);
        assert_eq!(marker_type(Marker::InputSample), 6);
        assert_eq!(marker_type(Marker::OutOfBandRenderSubmitStart), 9);
        assert_eq!(marker_type(Marker::OutOfBandRenderSubmitEnd), 10);
        assert_eq!(marker_type(Marker::OutOfBandPresentStart), 11);
        assert_eq!(marker_type(Marker::OutOfBandPresentEnd), 12);
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn vulkan_low_latency2_abi_and_markers() {
        use ash::vk;

        assert_eq!(
            vk::StructureType::LATENCY_SLEEP_MODE_INFO_NV.as_raw(),
            1_000_505_000
        );
        assert_eq!(
            vk::StructureType::LATENCY_SLEEP_INFO_NV.as_raw(),
            1_000_505_001
        );
        assert_eq!(
            vk::StructureType::SET_LATENCY_MARKER_INFO_NV.as_raw(),
            1_000_505_002
        );
        assert_eq!(
            vk::StructureType::GET_LATENCY_MARKER_INFO_NV.as_raw(),
            1_000_505_003
        );
        assert_eq!(
            vk::StructureType::LATENCY_TIMINGS_FRAME_REPORT_NV.as_raw(),
            1_000_505_004
        );
        assert_eq!(vk_marker(Marker::SimulationStart).as_raw(), 0);
        assert_eq!(vk_marker(Marker::SimulationEnd).as_raw(), 1);
        assert_eq!(vk_marker(Marker::RenderSubmitStart).as_raw(), 2);
        assert_eq!(vk_marker(Marker::RenderSubmitEnd).as_raw(), 3);
        assert_eq!(vk_marker(Marker::PresentStart).as_raw(), 4);
        assert_eq!(vk_marker(Marker::PresentEnd).as_raw(), 5);
        assert_eq!(vk_marker(Marker::InputSample).as_raw(), 6);
        assert_eq!(vk_marker(Marker::OutOfBandRenderSubmitStart).as_raw(), 8);
        assert_eq!(vk_marker(Marker::OutOfBandRenderSubmitEnd).as_raw(), 9);
        assert_eq!(vk_marker(Marker::OutOfBandPresentStart).as_raw(), 10);
        assert_eq!(vk_marker(Marker::OutOfBandPresentEnd).as_raw(), 11);
    }

    #[test]
    fn frame_id_monotonicity_and_unsupported_noop() {
        let mut reflex = Reflex::unsupported(ReflexMode::On);
        assert_eq!(reflex.backend(), BackendKind::Unsupported);
        assert!(!reflex.supported());
        assert_eq!(reflex.mode(), ReflexMode::On);

        let a = reflex.begin_frame();
        let b = reflex.begin_frame();
        let c = reflex.begin_frame();
        assert_eq!((a, b, c), (1, 2, 3));

        // Wrap-around skips 0 (0 is reserved in both VK_NV_low_latency2 and NVAPI).
        reflex.next_frame_id = u64::MAX;
        assert_eq!(reflex.begin_frame(), 1);

        // No-op operations on unsupported backend never panic and return false for sleep.
        reflex.configure(ReflexMode::Boost, None, true);
        assert_eq!(reflex.mode(), ReflexMode::Boost);
        assert!(!reflex.sleep(None));
        reflex.marker(None, a, Marker::SimulationStart);
        reflex.marker(None, a, Marker::InputSample);
        reflex.marker(None, a, Marker::SimulationEnd);
        reflex.marker(None, 0, Marker::PresentStart);
        reflex.configure(ReflexMode::Off, None, false);
        assert_eq!(reflex.mode(), ReflexMode::Off);
        assert!(!reflex.sleep(None));
    }

    #[test]
    fn reflex_status_and_backend_labels_round_trip() {
        for status in [
            ReflexStatus::Uninitialized,
            ReflexStatus::Unavailable,
            ReflexStatus::Ready,
            ReflexStatus::Active(BackendKind::VulkanLowLatency2),
            ReflexStatus::Active(BackendKind::Dx12NvApi),
            ReflexStatus::DisableFailed(BackendKind::VulkanLowLatency2),
            ReflexStatus::DisableFailed(BackendKind::Dx12NvApi),
        ] {
            assert_eq!(ReflexStatus::from_code(status.code()), status);
        }
        assert_eq!(
            ReflexStatus::from_code(ReflexStatus::Active(BackendKind::Unsupported).code()),
            ReflexStatus::Unavailable
        );
        assert_eq!(
            ReflexStatus::from_code(ReflexStatus::DisableFailed(BackendKind::Unsupported).code()),
            ReflexStatus::Unavailable
        );
        assert_eq!(BackendKind::VulkanLowLatency2.label(), Some("Vulkan"));
        assert_eq!(BackendKind::Dx12NvApi.label(), Some("DirectX 12"));
        assert_eq!(BackendKind::Unsupported.label(), None);
    }

    #[test]
    fn deferred_init_skips_backend_until_first_enable() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let init_calls = Arc::new(AtomicUsize::new(0));
        let init_cb = Arc::clone(&init_calls);
        let mut reflex = Reflex::with_lazy_mock(
            BackendKind::Dx12NvApi,
            move || {
                init_cb.fetch_add(1, Ordering::SeqCst);
                Some(MockBackend::new(true))
            },
            ReflexMode::Off,
        );

        // Starting Off must NEVER initialize the NVAPI backend.
        assert_eq!(init_calls.load(Ordering::SeqCst), 0);
        assert_eq!(reflex.status(), ReflexStatus::Ready);
        assert!(!reflex.active());
        assert!(!reflex.sleep(None));

        // Reconfiguring Off (e.g. swapchain resize while Off) still must not initialize NVAPI.
        reflex.configure(ReflexMode::Off, None, true);
        assert_eq!(init_calls.load(Ordering::SeqCst), 0);
        assert_eq!(reflex.status(), ReflexStatus::Ready);

        // Switching to On initializes the backend once and transitions to Active.
        reflex.configure(ReflexMode::On, None, false);
        assert_eq!(init_calls.load(Ordering::SeqCst), 1);
        assert!(reflex.active());
        assert_eq!(
            reflex.status(),
            ReflexStatus::Active(BackendKind::Dx12NvApi)
        );
        assert!(reflex.sleep(None));

        // Switching to Boost reuses the initialized backend without re-initializing.
        reflex.configure(ReflexMode::Boost, None, false);
        assert_eq!(init_calls.load(Ordering::SeqCst), 1);
        assert!(reflex.active());
        assert_eq!(
            reflex.status(),
            ReflexStatus::Active(BackendKind::Dx12NvApi)
        );

        // Switching back to Off disables active status cleanly.
        reflex.configure(ReflexMode::Off, None, false);
        assert!(!reflex.active());
        assert_eq!(reflex.status(), ReflexStatus::Ready);
        assert!(!reflex.sleep(None));
    }

    #[test]
    fn rejected_set_sleep_mode_and_failed_init_report_inactive_not_active() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        // Case 1: driver loads NVAPI, but `NvAPI_D3D_SetSleepMode` rejects enabling sleep mode.
        let init_calls = Arc::new(AtomicUsize::new(0));
        let init_cb = Arc::clone(&init_calls);
        let mut reflex = Reflex::with_lazy_mock(
            BackendKind::Dx12NvApi,
            move || {
                init_cb.fetch_add(1, Ordering::SeqCst);
                Some(MockBackend::new(false))
            },
            ReflexMode::Off,
        );
        assert_eq!(init_calls.load(Ordering::SeqCst), 0);

        reflex.configure(ReflexMode::On, None, false);
        assert_eq!(init_calls.load(Ordering::SeqCst), 1);
        assert!(!reflex.active());
        assert_eq!(
            reflex.status(),
            ReflexStatus::Unavailable,
            "rejected set_sleep_mode must report Unavailable, not Active"
        );
        assert!(!reflex.sleep(None));
        let help = crate::front::reflex_help_text(reflex.status(), ReflexMode::On);
        assert!(
            help.contains(Text::ReflexUnavailable.get()),
            "Settings tooltip must show unavailable on rejected set_sleep_mode: {help}"
        );
        assert!(
            !help.contains("DirectX 12"),
            "Settings tooltip must not claim Active when set_sleep_mode was rejected: {help}"
        );

        // Case 2: deferred init fails (e.g. missing `nvapi64.dll` or `NvAPI_Initialize != OK`).
        let mut missing = Reflex::with_lazy_mock(BackendKind::Dx12NvApi, || None, ReflexMode::Off);
        assert_eq!(missing.status(), ReflexStatus::Ready);
        missing.configure(ReflexMode::Boost, None, false);
        assert!(!missing.supported());
        assert!(!missing.active());
        assert_eq!(missing.status(), ReflexStatus::Unavailable);
    }

    #[test]
    fn boost_followed_by_rejected_off_reports_disable_failed_and_skips_sleep_markers() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let accept_disable = Arc::new(AtomicBool::new(false));
        let sleep_calls = Arc::new(AtomicUsize::new(0));
        let marker_calls = Arc::new(AtomicUsize::new(0));
        let accept_disable_cb = Arc::clone(&accept_disable);
        let sleep_cb = Arc::clone(&sleep_calls);
        let marker_cb = Arc::clone(&marker_calls);

        let mut reflex = Reflex::with_lazy_mock(
            BackendKind::Dx12NvApi,
            move || {
                Some(MockBackend {
                    accept_sleep_mode: true,
                    accept_disable: accept_disable_cb,
                    configured_mode: None,
                    sleep_calls: sleep_cb,
                    marker_calls: marker_cb,
                })
            },
            ReflexMode::Off,
        );

        // Enable Boost: driver accepts, sleep and markers run normally.
        reflex.configure(ReflexMode::Boost, None, false);
        assert!(reflex.active());
        assert_eq!(
            reflex.status(),
            ReflexStatus::Active(BackendKind::Dx12NvApi)
        );
        assert!(reflex.sleep(None));
        let fid = reflex.begin_frame();
        reflex.marker(None, fid, Marker::SimulationStart);
        assert_eq!(sleep_calls.load(Ordering::SeqCst), 1);
        assert_eq!(marker_calls.load(Ordering::SeqCst), 1);

        // Switch to Off while the driver rejects disabling low-latency mode:
        // melee-hd must stop calling sleep and markers immediately AND publish `DisableFailed`
        // (never claiming clean `Ready`).
        reflex.configure(ReflexMode::Off, None, false);
        assert!(!reflex.active());
        assert_eq!(
            reflex.status(),
            ReflexStatus::DisableFailed(BackendKind::Dx12NvApi),
            "rejected Off after Boost must report DisableFailed, not Ready"
        );
        assert_eq!(
            ReflexStatus::from_code(reflex.status().code()),
            ReflexStatus::DisableFailed(BackendKind::Dx12NvApi)
        );
        assert!(!reflex.sleep(None));
        let fid2 = reflex.begin_frame();
        reflex.marker(None, fid2, Marker::SimulationStart);
        reflex.marker(None, fid2, Marker::PresentStart);
        assert_eq!(
            sleep_calls.load(Ordering::SeqCst),
            1,
            "sleep must not be called after switching to Off"
        );
        assert_eq!(
            marker_calls.load(Ordering::SeqCst),
            1,
            "markers must not be emitted after switching to Off"
        );

        // Settings tooltip must distinguish failed disable from clean `Ready`.
        let help = crate::front::reflex_help_text(reflex.status(), ReflexMode::Off);
        assert_ne!(help, Text::ReflexHelp.get());
        assert!(
            help.contains("rejected disabling") && help.contains("DirectX 12"),
            "Settings tooltip must surface rejected disable clearly: {help}"
        );

        // Once the driver accepts a later Off reconfigure (e.g. swapchain reconfigure), status
        // recovers cleanly to `Ready`.
        accept_disable.store(true, Ordering::SeqCst);
        reflex.configure(ReflexMode::Off, None, true);
        assert_eq!(reflex.status(), ReflexStatus::Ready);
        assert_eq!(
            crate::front::reflex_help_text(reflex.status(), ReflexMode::Off),
            Text::ReflexHelp.get()
        );
    }

    #[cfg(windows)]
    struct HiddenTestWindow {
        hwnd: windows::Win32::Foundation::HWND,
        hinstance: windows::Win32::Foundation::HINSTANCE,
    }

    #[cfg(windows)]
    impl HiddenTestWindow {
        fn new() -> Option<Self> {
            use windows::Win32::System::LibraryLoader::GetModuleHandleW;
            use windows::Win32::UI::WindowsAndMessaging::{
                CreateWindowExW, WINDOW_EX_STYLE, WS_POPUP,
            };
            use windows::core::w;

            // SAFETY: creates a tiny non-visible Win32 `STATIC` popup window solely to back a
            // swapchain during GPU smoke tests; never steals focus and is destroyed in `Drop`.
            unsafe {
                let hmodule = GetModuleHandleW(None).ok()?;
                let hinstance: windows::Win32::Foundation::HINSTANCE = hmodule.into();
                let hwnd = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    w!("melee-hd-reflex-smoke"),
                    WS_POPUP,
                    0,
                    0,
                    64,
                    64,
                    None,
                    None,
                    Some(hinstance),
                    None,
                )
                .ok()?;
                Some(Self { hwnd, hinstance })
            }
        }

        fn create_surface(&self, instance: &wgpu::Instance) -> Option<wgpu::Surface<'static>> {
            use std::num::NonZeroIsize;
            let mut win =
                wgpu::rwh::Win32WindowHandle::new(NonZeroIsize::new(self.hwnd.0 as isize)?);
            win.hinstance = NonZeroIsize::new(self.hinstance.0 as isize);
            let raw_display_handle =
                wgpu::rwh::RawDisplayHandle::Windows(wgpu::rwh::WindowsDisplayHandle::new());
            let raw_window_handle = wgpu::rwh::RawWindowHandle::Win32(win);
            // SAFETY: `self.hwnd` stays alive until after the caller drops the returned surface.
            unsafe {
                instance
                    .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                        raw_display_handle: Some(raw_display_handle),
                        raw_window_handle,
                    })
                    .ok()
            }
        }
    }

    #[cfg(windows)]
    impl Drop for HiddenTestWindow {
        fn drop(&mut self) {
            // SAFETY: `self.hwnd` was created by `CreateWindowExW` and is destroyed once.
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(self.hwnd);
            }
        }
    }

    /// Verifies Vulkan `VK_NV_low_latency2` remains disabled for v0.4.0 (pending `wgpu-hal`
    /// swapchain latency opt-in and present IDs), even on an NVIDIA Vulkan adapter.
    #[test]
    fn vulkan_reflex_is_gated_off_for_v040() {
        let Some(gpu) = crate::present::Gpu::for_tests() else {
            return;
        };
        if gpu.adapter.get_info().backend != wgpu::Backend::Vulkan {
            return;
        }
        let reflex = Reflex::new(&gpu.adapter, &gpu.device, None, true, ReflexMode::On);
        assert_eq!(reflex.backend(), BackendKind::Unsupported);
        assert!(!reflex.supported());
    }

    /// Live NVIDIA GPU smoke test for DX12 dynamic `nvapi64.dll`. Opt-in (`--ignored`) so normal
    /// `cargo test` never creates extra per-test devices on NVIDIA Windows drivers.
    #[cfg(windows)]
    #[test]
    #[ignore = "live NVIDIA GPU smoke test; creates its own device"]
    fn live_dx12_nvapi_smoke() {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::DX12,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let Ok(adapter) = pollster::block_on(instance.request_adapter(
            // gpu_tests: allow-own-device
            &wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                ..Default::default()
            },
        )) else {
            eprintln!("SKIP live_dx12_nvapi_smoke: no DX12 adapter");
            return;
        };
        let info = adapter.get_info();
        if info.vendor != NVIDIA_VENDOR_ID {
            eprintln!(
                "SKIP live_dx12_nvapi_smoke: non-NVIDIA adapter ({}, vendor=0x{:04x})",
                info.name, info.vendor
            );
            return;
        }
        let desc = wgpu::DeviceDescriptor {
            label: Some("reflex-dx12-smoke"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::default(),
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
            memory_hints: melee_gpu::needs::MEMORY_HINTS,
            trace: wgpu::Trace::Off,
        };
        let (device, queue, vk_ll2) =
            request_device_with_reflex(&adapter, &desc).expect("DX12 device");
        assert!(!vk_ll2);

        let Some(win) = HiddenTestWindow::new() else {
            eprintln!("SKIP live_dx12_nvapi_smoke: headless (CreateWindowExW failed)");
            return;
        };
        let Some(surface) = win.create_surface(&instance) else {
            eprintln!("SKIP live_dx12_nvapi_smoke: DX12 surface unavailable");
            return;
        };
        let caps = surface.get_capabilities(&adapter);
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: caps.formats[0],
            width: 64,
            height: 64,
            present_mode: wgpu::PresentMode::Fifo,
            desired_maximum_frame_latency: 1,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            color_space: wgpu::SurfaceColorSpace::Auto,
        };
        surface.configure(&device, &config);

        let mut reflex = Reflex::new(&adapter, &device, Some(&surface), false, ReflexMode::On);
        assert_eq!(reflex.backend(), BackendKind::Dx12NvApi);
        assert!(reflex.supported());

        // Exercise Boost mode and Off -> On transitions.
        reflex.configure(ReflexMode::Boost, Some(&surface), false);
        assert!(reflex.sleep(Some(&surface)));
        reflex.configure(ReflexMode::Off, Some(&surface), false);
        assert!(!reflex.sleep(Some(&surface)));

        // Exercise full frame loop with a 10 ms minimum interval and real DX12 presents.
        assert!(reflex.configure_with_interval(ReflexMode::On, Some(&surface), true, 10_000));
        let start = std::time::Instant::now();
        for _ in 0..5 {
            assert!(reflex.sleep(Some(&surface)));
            let fid = reflex.begin_frame();
            reflex.marker(Some(&surface), fid, Marker::SimulationStart);
            reflex.marker(Some(&surface), fid, Marker::InputSample);
            reflex.marker(Some(&surface), fid, Marker::SimulationEnd);
            reflex.marker(Some(&surface), fid, Marker::RenderSubmitStart);
            let tex = match surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(t)
                | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
                other => panic!("unexpected acquire result: {other:?}"),
            };
            let enc = device.create_command_encoder(&Default::default());
            queue.submit([enc.finish()]);
            reflex.marker(Some(&surface), fid, Marker::RenderSubmitEnd);
            reflex.marker(Some(&surface), fid, Marker::PresentStart);
            queue.present(tex);
            reflex.marker(Some(&surface), fid, Marker::PresentEnd);
        }
        let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
        let latency_ok = match &reflex.backend {
            Backend::Dx12(dx) => dx.get_latency().is_some(),
            _ => false,
        };
        assert!(latency_ok, "NvAPI_D3D_GetLatency should return NVAPI_OK");
        eprintln!(
            "PASS live_dx12_nvapi_smoke ({}): 5 frames @ 10ms interval = {:.2} ms, GetLatency=ok",
            info.name, elapsed_ms
        );
        assert!(
            elapsed_ms >= 30.0,
            "expected DX12 NvAPI Reflex to pace 5 frames at 10ms interval, got {elapsed_ms:.2} ms"
        );

        // Drop `Reflex` while `device`/`queue`/`surface` still live (matching `Shown` + `Gpu`
        // teardown order in the player) to verify clean sleep-mode disable and device drop with
        // zero crashes.
        drop(reflex);
        drop(surface);
    }
}
