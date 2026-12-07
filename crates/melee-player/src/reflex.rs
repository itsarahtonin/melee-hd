//! Clean-room, GPL-3.0-compatible NVIDIA Reflex (Low Latency) integration.
//!
//! - **Vulkan (Windows + Linux):** enables the open Khronos `VK_NV_low_latency2` device extension
//!   through `wgpu-hal`'s [`Adapter::open_with_callback`] when advertised by the physical device,
//!   and drives `vkSetLatencySleepModeNV`, `vkLatencySleepNV` (with a Vulkan timeline semaphore),
//!   `vkSetLatencyMarkerNV`, and `vkGetLatencyTimingsNV` against `wgpu`'s native `VkSwapchainKHR`.
//! - **Direct3D 12 (Windows):** dynamically loads the system driver's `nvapi64.dll` via
//!   `LoadLibraryW` + `GetProcAddress("nvapi_QueryInterface")` with zero NVIDIA SDK headers or
//!   bundled binaries, and drives `NvAPI_D3D_SetSleepMode`, `NvAPI_D3D_Sleep`,
//!   `NvAPI_D3D_SetLatencyMarker`, and `NvAPI_D3D_GetLatency` against `wgpu`'s `ID3D12Device`.
//! - **Every other GPU, backend, or OS:** zero-cost no-op.

use std::fmt;

use crate::text::Text;

/// NVIDIA PCI vendor ID (`0x10DE`).
#[cfg(windows)]
const NVIDIA_VENDOR_ID: u32 = 0x10DE;

/// Bounded timeout (50 ms) when waiting on the `VK_NV_low_latency2` timeline semaphore so a
/// swapchain teardown or driver reset can never wedge the frame loop.
#[cfg(any(windows, target_os = "linux"))]
const VULKAN_SLEEP_WAIT_TIMEOUT_NS: u64 = 50_000_000;

/// User-facing NVIDIA Reflex low-latency setting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReflexMode {
    /// Disabled: no Reflex sleep pacing or latency markers.
    Off,
    /// Low-latency sleep pacing without forcing boost GPU clocks at idle.
    #[default]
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
    #[cfg(any(windows, target_os = "linux", test))]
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
    /// Stable wire code for atomic status publishing (`present::reflex_backend`).
    pub const fn code(self) -> u8 {
        match self {
            BackendKind::Unsupported => 1,
            BackendKind::VulkanLowLatency2 => 2,
            BackendKind::Dx12NvApi => 3,
        }
    }

    /// Decodes a wire code from [`BackendKind::code`]; `0` means no window has initialized yet.
    pub const fn from_code(code: u8) -> Option<BackendKind> {
        match code {
            1 => Some(BackendKind::Unsupported),
            2 => Some(BackendKind::VulkanLowLatency2),
            3 => Some(BackendKind::Dx12NvApi),
            _ => None,
        }
    }

    /// Backend name shown inside `Text::ReflexActive` (`Active ({backend}).`).
    pub const fn label(self) -> Option<&'static str> {
        match self {
            BackendKind::VulkanLowLatency2 => Some("Vulkan"),
            BackendKind::Dx12NvApi => Some("DirectX 12"),
            BackendKind::Unsupported => None,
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

/// Requests a `wgpu` device and queue from `adapter`, enabling the Vulkan `VK_NV_low_latency2`
/// extension via `wgpu-hal`'s [`Adapter::open_with_callback`] whenever the physical device
/// advertises it (and supports timeline semaphores).
///
/// Returns `(device, queue, vulkan_low_latency2_enabled)`. On non-Vulkan backends, non-NVIDIA
/// GPUs, macOS, or if HAL opening fails, falls back cleanly to standard `adapter.request_device`.
pub fn request_device_with_reflex(
    adapter: &wgpu::Adapter,
    desc: &wgpu::DeviceDescriptor<'_>,
) -> Result<(wgpu::Device, wgpu::Queue, bool), wgpu::RequestDeviceError> {
    #[cfg(any(windows, target_os = "linux"))]
    if adapter.get_info().backend == wgpu::Backend::Vulkan
        && let Some((device, queue)) = try_open_vulkan_low_latency2(adapter, desc)
    {
        return Ok((device, queue, true));
    }

    let (device, queue) = pollster::block_on(adapter.request_device(desc))?;
    Ok((device, queue, false))
}

#[cfg(any(windows, target_os = "linux"))]
fn try_open_vulkan_low_latency2(
    adapter: &wgpu::Adapter,
    desc: &wgpu::DeviceDescriptor<'_>,
) -> Option<(wgpu::Device, wgpu::Queue)> {
    use ash::vk;

    // SAFETY: `adapter` is live and `open_with_callback` only appends `VK_NV_low_latency2` after
    // verifying `supports_extension(VK_NV_low_latency2)` on this physical device. We never remove
    // any wgpu-required extension or feature.
    let open_device = unsafe {
        let hal_adapter = adapter.as_hal::<wgpu::hal::api::Vulkan>()?;
        let caps = hal_adapter.physical_device_capabilities();
        if !caps.supports_extension(vk::NV_LOW_LATENCY2_NAME) {
            return None;
        }
        // `vkLatencySleepNV` requires a timeline semaphore (core in Vulkan 1.2 or via
        // `VK_KHR_timeline_semaphore`).
        let has_timeline = caps.properties().api_version >= vk::API_VERSION_1_2
            || caps.supports_extension(ash::khr::timeline_semaphore::NAME);
        if !has_timeline {
            return None;
        }
        hal_adapter
            .open_with_callback(
                desc.required_features,
                &desc.required_limits,
                &desc.memory_hints,
                Some(Box::new(|args| {
                    if !args.extensions.contains(&vk::NV_LOW_LATENCY2_NAME) {
                        args.extensions.push(vk::NV_LOW_LATENCY2_NAME);
                    }
                })),
            )
            .ok()?
    };

    // SAFETY: `open_device` was created directly from `adapter` with the exact features, limits,
    // and memory hints in `desc`.
    unsafe {
        adapter
            .create_device_from_hal::<wgpu::hal::api::Vulkan>(open_device, desc)
            .ok()
    }
}

/// Maps [`Marker`] to Vulkan's `VkLatencyMarkerNV`.
#[cfg(any(windows, target_os = "linux"))]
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

#[cfg(any(windows, target_os = "linux"))]
struct VulkanLowLatency2 {
    /// Holds a strong clone of `wgpu::Device` so the underlying `VkDevice` outlives our timeline
    /// semaphore and `Drop` teardown.
    device: wgpu::Device,
    set_sleep_mode: ash::vk::PFN_vkSetLatencySleepModeNV,
    latency_sleep: ash::vk::PFN_vkLatencySleepNV,
    set_marker: ash::vk::PFN_vkSetLatencyMarkerNV,
    #[allow(dead_code)]
    get_timings: ash::vk::PFN_vkGetLatencyTimingsNV,
    /// Timeline semaphore signaled by `vkLatencySleepNV` and waited on before input sampling.
    semaphore: ash::vk::Semaphore,
    signal_value: u64,
    /// Raw handle identity of the last `VkSwapchainKHR` we configured, purely for change
    /// detection (never dereferenced directly; live handles are always fetched from `Surface`).
    last_swapchain_raw: Option<u64>,
    configured_mode: Option<ReflexMode>,
}

#[cfg(any(windows, target_os = "linux"))]
impl VulkanLowLatency2 {
    fn new(device: &wgpu::Device) -> Option<Self> {
        use ash::vk;
        use std::ffi::CStr;

        // SAFETY: `device` is a live Vulkan `wgpu::Device` created with `VK_NV_low_latency2`.
        unsafe {
            let hal_dev = device.as_hal::<wgpu::hal::api::Vulkan>()?;
            let raw_dev = hal_dev.raw_device();
            let raw_inst = hal_dev.shared_instance().raw_instance();
            let load = |name: &CStr| raw_inst.get_device_proc_addr(raw_dev.handle(), name.as_ptr());

            let set_sleep_mode: vk::PFN_vkSetLatencySleepModeNV =
                std::mem::transmute(load(c"vkSetLatencySleepModeNV")?);
            let latency_sleep: vk::PFN_vkLatencySleepNV =
                std::mem::transmute(load(c"vkLatencySleepNV")?);
            let set_marker: vk::PFN_vkSetLatencyMarkerNV =
                std::mem::transmute(load(c"vkSetLatencyMarkerNV")?);
            let get_timings: vk::PFN_vkGetLatencyTimingsNV =
                std::mem::transmute(load(c"vkGetLatencyTimingsNV")?);

            let mut type_info = vk::SemaphoreTypeCreateInfo::default()
                .semaphore_type(vk::SemaphoreType::TIMELINE)
                .initial_value(0);
            let sem_info = vk::SemaphoreCreateInfo::default().push_next(&mut type_info);
            let semaphore = raw_dev.create_semaphore(&sem_info, None).ok()?;

            Some(Self {
                device: device.clone(),
                set_sleep_mode,
                latency_sleep,
                set_marker,
                get_timings,
                semaphore,
                signal_value: 0,
                last_swapchain_raw: None,
                configured_mode: None,
            })
        }
    }

    fn live_swapchain(surface: Option<&wgpu::Surface<'static>>) -> Option<ash::vk::SwapchainKHR> {
        let surface = surface?;
        // SAFETY: `surface` is a live wgpu surface; the returned swapchain handle is only used
        // synchronously within this call while `surface` is borrowed.
        unsafe {
            surface
                .as_hal::<wgpu::hal::api::Vulkan>()?
                .raw_native_swapchain()
        }
    }

    fn configure(
        &mut self,
        mode: ReflexMode,
        surface: Option<&wgpu::Surface<'static>>,
        force: bool,
        minimum_interval_us: u32,
    ) -> bool {
        use ash::vk::{self, Handle as _};

        let Some(swapchain) = Self::live_swapchain(surface) else {
            self.last_swapchain_raw = None;
            self.configured_mode = None;
            return false;
        };
        let sc_raw = swapchain.as_raw();
        let swapchain_changed = self.last_swapchain_raw != Some(sc_raw);
        if !force && !swapchain_changed && self.configured_mode == Some(mode) {
            return true;
        }
        // SAFETY: `self.device` and `surface` are live; `swapchain` came from `surface` above.
        let ok = unsafe {
            let Some(hal_dev) = self.device.as_hal::<wgpu::hal::api::Vulkan>() else {
                return false;
            };
            let info = vk::LatencySleepModeInfoNV::default()
                .low_latency_mode(mode.enabled())
                .low_latency_boost(mode.boost())
                .minimum_interval_us(minimum_interval_us);
            (self.set_sleep_mode)(hal_dev.raw_device().handle(), swapchain, &info)
                == vk::Result::SUCCESS
        };
        if ok {
            self.last_swapchain_raw = Some(sc_raw);
            self.configured_mode = Some(mode);
        }
        ok
    }

    fn sleep(&mut self, mode: ReflexMode, surface: Option<&wgpu::Surface<'static>>) -> bool {
        use ash::vk::{self, Handle as _};

        if !mode.enabled() {
            return false;
        }
        let Some(swapchain) = Self::live_swapchain(surface) else {
            return false;
        };
        if (self.last_swapchain_raw != Some(swapchain.as_raw())
            || self.configured_mode != Some(mode))
            && !self.configure(mode, surface, false, 0)
        {
            return false;
        }
        let next_value = self.signal_value.saturating_add(1);
        // SAFETY: `self.device`, `swapchain`, and `self.semaphore` are live; `wait_semaphores`
        // only runs if `vkLatencySleepNV` returned `VK_SUCCESS`, and uses a bounded timeout.
        unsafe {
            let Some(hal_dev) = self.device.as_hal::<wgpu::hal::api::Vulkan>() else {
                return false;
            };
            let raw_dev = hal_dev.raw_device();
            let sleep_info = vk::LatencySleepInfoNV::default()
                .signal_semaphore(self.semaphore)
                .value(next_value);
            if (self.latency_sleep)(raw_dev.handle(), swapchain, &sleep_info) != vk::Result::SUCCESS
            {
                return false;
            }
            self.signal_value = next_value;
            let sems = [self.semaphore];
            let vals = [next_value];
            let wait = vk::SemaphoreWaitInfo::default()
                .semaphores(&sems)
                .values(&vals);
            raw_dev
                .wait_semaphores(&wait, VULKAN_SLEEP_WAIT_TIMEOUT_NS)
                .is_ok()
        }
    }

    fn marker(
        &self,
        mode: ReflexMode,
        surface: Option<&wgpu::Surface<'static>>,
        frame_id: u64,
        marker: Marker,
    ) {
        use ash::vk;

        if !mode.enabled() || frame_id == 0 {
            return;
        }
        let Some(swapchain) = Self::live_swapchain(surface) else {
            return;
        };
        // SAFETY: `self.device` and `swapchain` are live.
        unsafe {
            let Some(hal_dev) = self.device.as_hal::<wgpu::hal::api::Vulkan>() else {
                return;
            };
            let info = vk::SetLatencyMarkerInfoNV::default()
                .present_id(frame_id)
                .marker(vk_marker(marker));
            (self.set_marker)(hal_dev.raw_device().handle(), swapchain, &info);
        }
    }

    fn disable_on_surface(&mut self, surface: &wgpu::Surface<'static>) {
        if self.configured_mode.is_some_and(ReflexMode::enabled) {
            let _ = self.configure(ReflexMode::Off, Some(surface), true, 0);
        }
        self.last_swapchain_raw = None;
        self.configured_mode = None;
    }

    #[cfg(all(test, windows))]
    fn get_timings_count(&self, surface: &wgpu::Surface<'static>) -> Option<u32> {
        use ash::vk;

        let swapchain = Self::live_swapchain(Some(surface))?;
        // SAFETY: `self.device` and `swapchain` are live; `reports` outlives the call.
        unsafe {
            let hal_dev = self.device.as_hal::<wgpu::hal::api::Vulkan>()?;
            let mut reports = [vk::LatencyTimingsFrameReportNV::default(); 64];
            let mut info = vk::GetLatencyMarkerInfoNV::default().timings(&mut reports);
            (self.get_timings)(hal_dev.raw_device().handle(), swapchain, &mut info);
            Some(info.timing_count)
        }
    }
}

#[cfg(any(windows, target_os = "linux"))]
impl Drop for VulkanLowLatency2 {
    fn drop(&mut self) {
        // SAFETY: `self.device` is still alive and owns `self.semaphore`; no concurrent sleep is
        // in progress during `&mut self` drop.
        unsafe {
            if let Some(hal_dev) = self.device.as_hal::<wgpu::hal::api::Vulkan>() {
                hal_dev.raw_device().destroy_semaphore(self.semaphore, None);
            }
        }
    }
}

#[cfg(windows)]
mod dx12_nvapi {
    use std::ffi::c_void;
    use std::sync::OnceLock;

    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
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

    fn load_lib() -> Option<NvApiLib> {
        *NVAPI_LIB.get_or_init(|| {
            // SAFETY: loads the system NVIDIA driver DLL if present, resolves its exported
            // `nvapi_QueryInterface` symbol and documented public Reflex entry points, and
            // initializes NVAPI once for the process.
            unsafe {
                let module = LoadLibraryW(w!("nvapi64.dll")).ok()?;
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

enum Backend {
    #[cfg(any(windows, target_os = "linux"))]
    Vulkan(VulkanLowLatency2),
    #[cfg(windows)]
    Dx12(dx12_nvapi::Dx12NvApi),
    Unsupported,
}

/// Backend-agnostic NVIDIA Reflex controller owned by the window (`present::Shown`).
pub struct Reflex {
    backend: Backend,
    mode: ReflexMode,
    next_frame_id: u64,
}

impl Reflex {
    /// Initializes Reflex for `adapter` / `device`, applying `initial_mode` when supported.
    ///
    /// Gracefully returns a zero-cost no-op controller on non-NVIDIA GPUs, macOS, OpenGL,
    /// missing `nvapi64.dll`, or unsupported drivers.
    pub fn new(
        adapter: &wgpu::Adapter,
        device: &wgpu::Device,
        surface: Option<&wgpu::Surface<'static>>,
        vulkan_low_latency2_enabled: bool,
        initial_mode: ReflexMode,
    ) -> Reflex {
        let info = adapter.get_info();
        let backend = Self::open_backend(&info, device, vulkan_low_latency2_enabled);
        let mut reflex = Reflex {
            backend,
            mode: initial_mode,
            next_frame_id: 0,
        };
        if reflex.supported() {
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
            next_frame_id: 0,
        }
    }

    #[allow(unused_variables)]
    fn open_backend(
        info: &wgpu::AdapterInfo,
        device: &wgpu::Device,
        vulkan_low_latency2_enabled: bool,
    ) -> Backend {
        #[cfg(any(windows, target_os = "linux"))]
        if info.backend == wgpu::Backend::Vulkan
            && vulkan_low_latency2_enabled
            && let Some(vk) = VulkanLowLatency2::new(device)
        {
            return Backend::Vulkan(vk);
        }

        #[cfg(windows)]
        if info.backend == wgpu::Backend::Dx12
            && info.vendor == NVIDIA_VENDOR_ID
            && let Some(dx) = dx12_nvapi::Dx12NvApi::new(device)
        {
            return Backend::Dx12(dx);
        }

        Backend::Unsupported
    }

    /// Which Reflex backend is active on this window.
    pub fn backend(&self) -> BackendKind {
        match &self.backend {
            #[cfg(any(windows, target_os = "linux"))]
            Backend::Vulkan(_) => BackendKind::VulkanLowLatency2,
            #[cfg(windows)]
            Backend::Dx12(_) => BackendKind::Dx12NvApi,
            Backend::Unsupported => BackendKind::Unsupported,
        }
    }

    /// Whether Reflex is backed by a supported NVIDIA driver on this window.
    pub fn supported(&self) -> bool {
        !matches!(self.backend, Backend::Unsupported)
    }

    /// Current user-requested mode.
    #[cfg(test)]
    pub fn mode(&self) -> ReflexMode {
        self.mode
    }

    /// Configures Reflex mode (`minimumIntervalUs = 0` so `jit.rs` remains authoritative for
    /// frame pacing). Pass `swapchain_changed = true` right after configuring or recreating a
    /// swapchain so Vulkan re-applies `vkSetLatencySleepModeNV` to the new `VkSwapchainKHR`.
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
        match &mut self.backend {
            #[cfg(any(windows, target_os = "linux"))]
            Backend::Vulkan(vk) => {
                vk.configure(mode, surface, swapchain_changed, minimum_interval_us)
            }
            #[cfg(windows)]
            Backend::Dx12(dx) => dx.configure(mode, swapchain_changed, minimum_interval_us),
            Backend::Unsupported => false,
        }
    }

    /// Calls `vkLatencySleepNV` (with bounded timeline semaphore wait) or `NvAPI_D3D_Sleep` right
    /// before tick/input sampling. No-op when `mode == Off` or unsupported.
    #[allow(unused_variables)]
    pub fn sleep(&mut self, surface: Option<&wgpu::Surface<'static>>) -> bool {
        if !self.mode.enabled() {
            return false;
        }
        match &mut self.backend {
            #[cfg(any(windows, target_os = "linux"))]
            Backend::Vulkan(vk) => vk.sleep(self.mode, surface),
            #[cfg(windows)]
            Backend::Dx12(dx) => dx.sleep(self.mode),
            Backend::Unsupported => false,
        }
    }

    /// Allocates the next strictly monotonically increasing non-zero frame ID (starts at 1).
    pub fn begin_frame(&mut self) -> u64 {
        self.next_frame_id = self.next_frame_id.wrapping_add(1).max(1);
        self.next_frame_id
    }

    /// Emits a Reflex latency marker for `frame_id`. No-op when `mode == Off`, `frame_id == 0`,
    /// or unsupported.
    #[allow(unused_variables)]
    pub fn marker(&self, surface: Option<&wgpu::Surface<'static>>, frame_id: u64, marker: Marker) {
        if !self.mode.enabled() || frame_id == 0 {
            return;
        }
        match &self.backend {
            #[cfg(any(windows, target_os = "linux"))]
            Backend::Vulkan(vk) => vk.marker(self.mode, surface, frame_id, marker),
            #[cfg(windows)]
            Backend::Dx12(dx) => dx.marker(self.mode, frame_id, marker),
            Backend::Unsupported => {}
        }
    }

    /// Disables sleep mode on `surface` right before destroying or recreating its swapchain.
    #[allow(unused_variables)]
    pub fn disable_on_surface(&mut self, surface: &wgpu::Surface<'static>) {
        #[cfg(any(windows, target_os = "linux"))]
        if let Backend::Vulkan(vk) = &mut self.backend {
            vk.disable_on_surface(surface);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reflex_mode_parse_and_round_trip() {
        assert_eq!(ReflexMode::default(), ReflexMode::On);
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
    fn backend_kind_round_trip() {
        assert_eq!(BackendKind::from_code(0), None);
        for kind in [
            BackendKind::Unsupported,
            BackendKind::VulkanLowLatency2,
            BackendKind::Dx12NvApi,
        ] {
            assert_eq!(BackendKind::from_code(kind.code()), Some(kind));
        }
        assert_eq!(BackendKind::VulkanLowLatency2.label(), Some("Vulkan"));
        assert_eq!(BackendKind::Dx12NvApi.label(), Some("DirectX 12"));
        assert_eq!(BackendKind::Unsupported.label(), None);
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

    /// Live NVIDIA GPU smoke test for Vulkan `VK_NV_low_latency2`. Opt-in (`--ignored`) so
    /// normal `cargo test` never creates extra per-test devices on NVIDIA Windows drivers.
    #[cfg(windows)]
    #[test]
    #[ignore = "live NVIDIA GPU smoke test; creates its own device"]
    fn live_vulkan_low_latency2_smoke() {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::VULKAN,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let Ok(adapter) = pollster::block_on(instance.request_adapter(
            // gpu_tests: allow-own-device
            &wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                ..Default::default()
            },
        )) else {
            eprintln!("SKIP live_vulkan_low_latency2_smoke: no Vulkan adapter");
            return;
        };
        let info = adapter.get_info();
        if info.vendor != NVIDIA_VENDOR_ID {
            eprintln!(
                "SKIP live_vulkan_low_latency2_smoke: non-NVIDIA adapter ({}, vendor=0x{:04x})",
                info.name, info.vendor
            );
            return;
        }
        let desc = wgpu::DeviceDescriptor {
            label: Some("reflex-vk-smoke"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::default(),
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
            memory_hints: melee_gpu::needs::MEMORY_HINTS,
            trace: wgpu::Trace::Off,
        };
        let (device, queue, vk_ll2) =
            request_device_with_reflex(&adapter, &desc).expect("Vulkan device");
        assert!(
            vk_ll2,
            "NVIDIA Vulkan adapter {} should advertise VK_NV_low_latency2",
            info.name
        );

        let Some(win) = HiddenTestWindow::new() else {
            eprintln!("SKIP live_vulkan_low_latency2_smoke: headless (CreateWindowExW failed)");
            return;
        };
        let Some(surface) = win.create_surface(&instance) else {
            eprintln!("SKIP live_vulkan_low_latency2_smoke: Vulkan surface unavailable");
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

        let mut reflex = Reflex::new(&adapter, &device, Some(&surface), vk_ll2, ReflexMode::On);
        assert_eq!(reflex.backend(), BackendKind::VulkanLowLatency2);
        assert!(reflex.supported());

        // Exercise normal `minimum_interval_us = 0` in On and Boost modes.
        reflex.configure(ReflexMode::Boost, Some(&surface), false);
        assert!(reflex.sleep(Some(&surface)));
        let id0 = reflex.begin_frame();
        reflex.marker(Some(&surface), id0, Marker::SimulationStart);
        reflex.marker(Some(&surface), id0, Marker::InputSample);
        reflex.marker(Some(&surface), id0, Marker::SimulationEnd);

        // Prove `VK_NV_low_latency2` genuinely paces on `wgpu`'s swapchain by configuring a
        // 10 ms minimum frame interval and presenting 5 frames (~40+ ms expected).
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
        let timings = match &reflex.backend {
            Backend::Vulkan(vk) => vk.get_timings_count(&surface),
            _ => None,
        };
        eprintln!(
            "PASS live_vulkan_low_latency2_smoke ({}): 5 frames @ 10ms interval = {:.2} ms, timings={timings:?}",
            info.name, elapsed_ms
        );
        assert!(
            elapsed_ms >= 30.0,
            "expected VK_NV_low_latency2 to pace 5 frames at 10ms interval, got {elapsed_ms:.2} ms"
        );

        // Verify swapchain reconfiguration re-applies sleep mode cleanly.
        surface.configure(&device, &config);
        reflex.configure(ReflexMode::On, Some(&surface), true);
        assert!(reflex.sleep(Some(&surface)));

        reflex.disable_on_surface(&surface);
        drop(reflex);
        drop(surface);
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
