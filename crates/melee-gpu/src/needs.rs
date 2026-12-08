// SPDX-License-Identifier: GPL-3.0-or-later

//! What the renderers need of a GPU, the adapter they take and the device they ask for on it.
//!
//! The adapter is Vulkan's, DX12's or Metal's (wgpu's primary backends) when one meets the needs,
//! else wgpu's GL backend's (WGL on Windows, EGL elsewhere): [`choose`]. `WGPU_BACKEND` names the
//! backends to take instead (`WGPU_BACKEND=gl` forces GL). GL needs desktop GL 4.3
//! ([`gl_context`]), and there the renderers draw on one thread with the uber shader alone and one
//! sample a pixel, and the player with the exact renderer ([`serial`]); docs/player.md's "The GL
//! fallback" has the survey and why.
//!
//! The device asks for wgpu's default limits, each lowered to the adapter's own where it has less
//! (a GL driver reports what GL has, and some of that is below wgpu's defaults though more than
//! the renderers use), and refuses an adapter below [`used_limits`], what the renderers use.

/// The features both renderers need: GX's blending reads the TEV's alpha as a second source.
pub const REQUIRED: wgpu::Features = wgpu::Features::DUAL_SOURCE_BLENDING;

/// The features taken where the adapter has them: the depth test before the fragment shader where
/// the shader promises a depth no nearer (melee-gpu's `early_z`), and passthrough shaders on
/// Vulkan so specialized fragment shaders hand SPIR-V directly to the driver without wgpu keeping
/// each shader's naga IR alive inside its pipeline.
pub const OPTIONAL: wgpu::Features =
    wgpu::Features::SHADER_EARLY_DEPTH_TEST.union(wgpu::Features::PASSTHROUGH_SHADERS);

/// Suballocation policy for GPU memory: favor compact memory blocks (`MemoryUsage`) over large
/// 128–256 MiB slabs (`Performance`), cutting Vulkan/DX12 VRAM and host-mapped driver RAM without
/// affecting per-frame GPU execution speed.
pub const MEMORY_HINTS: wgpu::MemoryHints = wgpu::MemoryHints::MemoryUsage;

/// Vulkan loader environment variables that already select or filter ICDs explicitly.
#[cfg(any(target_os = "linux", test))]
const VULKAN_ICD_OVERRIDE_VARS: [&str; 5] = [
    "VK_ICD_FILENAMES",
    "VK_DRIVER_FILES",
    "VK_ADD_DRIVER_FILES",
    "VK_LOADER_DRIVERS_SELECT",
    "VK_LOADER_DRIVERS_DISABLE",
];

/// Opt-in environment variable enabling single-threaded `VK_LOADER_DRIVERS_DISABLE` filtering on
/// Linux to skip absent Mesa/LLVM ICDs at startup. Off by default so the native Khronos Vulkan
/// loader always discovers ICDs across its full search path (`XDG_DATA_DIRS`, Flatpak/Nix, custom
/// prefixes) and layers/ICDs that spawn threads in `vkCreateInstance` can never trap a stale
/// filter in the process environment.
#[cfg(any(target_os = "linux", test))]
const VULKAN_FILTER_OPT_IN_ENV: &str = "MELEE_VULKAN_FILTER_ICDS";

/// Standard Linux Vulkan ICD manifest directories searched by the Khronos Vulkan loader.
#[cfg(target_os = "linux")]
const LINUX_VULKAN_ICD_DIRS: [&str; 3] = [
    "/usr/share/vulkan/icd.d",
    "/etc/vulkan/icd.d",
    "/run/opengl-driver/share/vulkan/icd.d",
];

/// Glob filter that disables only Mesa's Lavapipe CPU rasterizer.
#[cfg(any(target_os = "linux", test))]
const LAVAPIPE_ONLY_FILTER: &str = "*lvp*,*lavapipe*";

/// PCI vendor IDs for common Linux Vulkan hardware drivers.
#[cfg(any(target_os = "linux", test))]
const PCI_VENDOR_AMD: u16 = 0x1002;
#[cfg(any(target_os = "linux", test))]
const PCI_VENDOR_NVIDIA: u16 = 0x10de;
#[cfg(any(target_os = "linux", test))]
const PCI_VENDOR_VIRTIO: u16 = 0x1af4;
#[cfg(any(target_os = "linux", test))]
const PCI_VENDOR_INTEL: u16 = 0x8086;

/// Outcome of the strictly single-threaded Linux startup Vulkan probe in
/// [`prefer_hardware_vulkan`], consumed once by [`choose`] so no duplicate Vulkan instance is
/// created and no environment variable is ever mutated after worker threads exist.
#[cfg(target_os = "linux")]
enum StashedVulkan {
    Unprobed,
    Ready(wgpu::Instance, wgpu::Adapter),
    NoHardwareGpu,
}

#[cfg(target_os = "linux")]
static STASHED_VULKAN: std::sync::Mutex<StashedVulkan> =
    std::sync::Mutex::new(StashedVulkan::Unprobed);

/// Set to `true` only if `prefer_hardware_vulkan` set `VK_LOADER_DRIVERS_DISABLE` and the Vulkan
/// driver itself spawned a background thread before we could safely remove it single-threaded.
#[cfg(target_os = "linux")]
static VULKAN_FILTER_LEFT_SET: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Parses a `0x...` hex integer from a Linux `/sys/bus/pci/devices/*/{class,vendor}` file.
#[cfg(any(target_os = "linux", test))]
fn parse_sysfs_hex(text: &str) -> Option<u32> {
    let trimmed = text.trim();
    let hex = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    u32::from_str_radix(hex, 16).ok()
}

/// Scans `pci_devices_dir` (`/sys/bus/pci/devices`) for PCI display controllers (base class
/// `0x03`, e.g. VGA / 3D / Display controllers) and returns their vendor IDs. Returns empty on
/// non-PCI / SoC systems or when sysfs is unavailable.
#[cfg(any(target_os = "linux", test))]
fn pci_display_vendors_in(pci_devices_dir: &std::path::Path) -> Vec<u16> {
    let Ok(entries) = std::fs::read_dir(pci_devices_dir) else {
        return Vec::new();
    };
    let mut vendors = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(class_text) = std::fs::read_to_string(path.join("class")) else {
            continue;
        };
        let Some(class) = parse_sysfs_hex(&class_text) else {
            continue;
        };
        if (class >> 16) != 0x03 {
            continue;
        }
        let Ok(vendor_text) = std::fs::read_to_string(path.join("vendor")) else {
            continue;
        };
        if let Some(vendor) = parse_sysfs_hex(&vendor_text).and_then(|v| u16::try_from(v).ok())
            && !vendors.contains(&vendor)
        {
            vendors.push(vendor);
        }
    }
    vendors
}

/// Builds the `VK_LOADER_DRIVERS_DISABLE` glob filter for Linux hardware Vulkan discovery: always
/// skips Mesa Lavapipe (`*lvp*,*lavapipe*`), and when PCI display vendors are known skips Mesa /
/// vendor ICDs for GPUs absent from the machine (avoiding `dlopen`ing `libvulkan_radeon.so` ->
/// 40+ MiB `libLLVM.so`, `libvulkan_asahi.so`, etc. on systems without those GPUs).
#[cfg(any(target_os = "linux", test))]
fn vulkan_disable_filter(pci_display_vendors: &[u16], is_aarch64: bool) -> String {
    let mut parts = vec!["*lvp*", "*lavapipe*"];
    if !pci_display_vendors.is_empty() {
        if !pci_display_vendors.contains(&PCI_VENDOR_AMD) {
            parts.push("*radeon*");
        }
        if !pci_display_vendors.contains(&PCI_VENDOR_INTEL) {
            parts.push("*intel*");
        }
        if !pci_display_vendors.contains(&PCI_VENDOR_NVIDIA) {
            parts.push("*nvidia*");
            parts.push("*nouveau*");
        }
        if !pci_display_vendors.contains(&PCI_VENDOR_VIRTIO) {
            parts.push("*virtio*");
        }
        if !is_aarch64 {
            parts.push("*asahi*");
        }
    }
    parts.join(",")
}

/// Whether a Vulkan ICD manifest filename names a hardware (non-software) driver for the current
/// pointer width.
#[cfg(any(target_os = "linux", test))]
fn is_hardware_vulkan_icd_name(name: &str, is_64bit: bool) -> bool {
    let lower = name.to_ascii_lowercase();
    if !lower.ends_with(".json") {
        return false;
    }
    if lower.contains("lvp") || lower.contains("lavapipe") || lower.contains("swiftshader") {
        return false;
    }
    if is_64bit && (lower.contains(".i686.") || lower.contains(".i386.")) {
        return false;
    }
    true
}

/// Whether a Vulkan ICD manifest filename matches any comma-separated `*token*` pattern in
/// `filter` (matching the Khronos Vulkan loader's `VK_LOADER_DRIVERS_DISABLE` substring globs).
#[cfg(any(target_os = "linux", test))]
fn icd_name_matches_filter(name: &str, filter: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    filter.split(',').any(|raw| {
        let pat = raw.trim().to_ascii_lowercase();
        if pat.is_empty() {
            return false;
        }
        let inner = pat.trim_matches('*');
        if inner.is_empty() {
            true
        } else if pat.starts_with('*') && pat.ends_with('*') {
            lower.contains(inner)
        } else if pat.starts_with('*') {
            lower.ends_with(inner)
        } else if pat.ends_with('*') {
            lower.starts_with(inner)
        } else {
            lower == inner
        }
    })
}

/// Whether any directory in `dirs` contains at least one hardware Vulkan ICD manifest file that
/// survives `disable_filter` (pass `""` to check without filtering).
#[cfg(any(target_os = "linux", test))]
fn has_matching_hardware_icd_in(
    dirs: &[&std::path::Path],
    is_64bit: bool,
    disable_filter: &str,
) -> bool {
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if is_hardware_vulkan_icd_name(&name, is_64bit)
                && !icd_name_matches_filter(&name, disable_filter)
                && entry.path().is_file()
            {
                return true;
            }
        }
    }
    false
}

/// Whether any directory in `dirs` contains at least one hardware Vulkan ICD manifest file.
#[cfg(any(target_os = "linux", test))]
fn has_hardware_vulkan_icd_in(dirs: &[&std::path::Path], is_64bit: bool) -> bool {
    has_matching_hardware_icd_in(dirs, is_64bit, "")
}

/// Outcome of the scoped Linux hardware Vulkan probe in [`probe_hardware_vulkan_with`].
#[cfg(any(target_os = "linux", test))]
struct HardwareProbeOutcome<I, A> {
    found: Option<(I, A)>,
    filter_left_set: Option<String>,
}

/// Executes the Linux single-threaded hardware Vulkan probe, narrowing the
/// `VK_LOADER_DRIVERS_DISABLE` environment mutation to strictly around `make_instance`
/// (`wgpu::Instance::new` / `vkCreateInstance`) and clearing it immediately **before**
/// `find_hardware_adapter` (`request_adapter` / `vkEnumeratePhysicalDevices`).
///
/// Clearing the env var before adapter enumeration ensures that background threads spawned by
/// Mesa/vendor ICDs during `vkEnumeratePhysicalDevices` never trap `VK_LOADER_DRIVERS_DISABLE`
/// in the process environment, so automatic fallback to OpenGL or Lavapipe is never stuck hiding
/// software or unfiltered ICDs.
#[cfg(any(target_os = "linux", test))]
fn probe_hardware_vulkan_with<I, A>(
    initial_filter: &str,
    mut is_single_threaded: impl FnMut() -> bool,
    mut set_filter: impl FnMut(&str),
    mut clear_filter: impl FnMut(&str),
    mut make_instance: impl FnMut() -> I,
    mut find_hardware_adapter: impl FnMut(&I) -> Option<A>,
) -> HardwareProbeOutcome<I, A> {
    let mut run_pass = |filter: &str| -> (Option<(I, A)>, Option<String>) {
        if !is_single_threaded() {
            return (None, None);
        }
        set_filter(filter);
        let instance = make_instance();
        let left = if is_single_threaded() {
            clear_filter(filter);
            None
        } else {
            // Only happens if an ICD/layer spawned a thread inside `vkCreateInstance` itself;
            // never mutate the process environment multi-threaded.
            Some(filter.to_owned())
        };
        if let Some(adapter) = find_hardware_adapter(&instance) {
            return (Some((instance, adapter)), left);
        }
        drop(instance);
        (None, left)
    };

    let (found, filter_left_set) = run_pass(initial_filter);
    if found.is_some() {
        return HardwareProbeOutcome {
            found,
            filter_left_set,
        };
    }

    // Pass 2: if Pass 1 filtered beyond Lavapipe (e.g. mixed non-PCI platform GPU + PCIe GPU),
    // retry with only Lavapipe disabled whenever Pass 1 cleared its filter cleanly and the
    // process is still single-threaded.
    if initial_filter != LAVAPIPE_ONLY_FILTER && filter_left_set.is_none() {
        let (found2, left2) = run_pass(LAVAPIPE_ONLY_FILTER);
        return HardwareProbeOutcome {
            found: found2,
            filter_left_set: left2,
        };
    }

    HardwareProbeOutcome {
        found: None,
        filter_left_set,
    }
}

/// Whether `MELEE_VULKAN_FILTER_ICDS` explicitly opted into single-threaded ICD env filtering.
#[cfg(any(target_os = "linux", test))]
fn vulkan_filter_opt_in(val: Option<&str>) -> bool {
    matches!(
        val.map(str::trim),
        Some("1" | "true" | "TRUE" | "yes" | "YES" | "on" | "ON")
    )
}

/// Startup Vulkan ICD discovery plan on Linux.
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Debug, PartialEq, Eq)]
enum LinuxVulkanProbePlan {
    /// Leave `VK_LOADER_DRIVERS_DISABLE` untouched so the native Khronos Vulkan loader searches
    /// all configured paths (`VK_ICD_FILENAMES`, `XDG_DATA_DIRS`, `/etc/vulkan/icd.d`,
    /// Flatpak/Nix, custom prefixes), filtering software/CPU adapters in Rust.
    UnfilteredNative,
    /// Opt-in single-threaded `VK_LOADER_DRIVERS_DISABLE` filter applied only when a surviving
    /// hardware ICD manifest was positively confirmed in the standard directories.
    Filtered(String),
}

/// Decides whether Linux startup should run an opt-in filtered probe or leave native Khronos
/// Vulkan discovery unfiltered. A negative scan of the standard local manifest directories NEVER
/// implies `NoHardwareGpu`; it always returns [`LinuxVulkanProbePlan::UnfilteredNative`].
#[cfg(any(target_os = "linux", test))]
fn plan_linux_vulkan_probe(
    opt_in: bool,
    env_set: impl Fn(&str) -> bool,
    dirs: &[&std::path::Path],
    is_64bit: bool,
    pci_display_vendors: &[u16],
    is_aarch64: bool,
) -> LinuxVulkanProbePlan {
    if !opt_in || !should_suppress_lavapipe(env_set, dirs, is_64bit) {
        return LinuxVulkanProbePlan::UnfilteredNative;
    }
    let filter = vulkan_disable_filter(pci_display_vendors, is_aarch64);
    if !has_matching_hardware_icd_in(dirs, is_64bit, &filter) {
        return LinuxVulkanProbePlan::UnfilteredNative;
    }
    LinuxVulkanProbePlan::Filtered(filter)
}

/// Whether Lavapipe should be suppressed during opt-in hardware Vulkan discovery: no explicit
/// Vulkan ICD env override is set and at least one hardware Vulkan ICD JSON exists in `dirs`.
#[cfg(any(target_os = "linux", test))]
fn should_suppress_lavapipe(
    env_set: impl Fn(&str) -> bool,
    dirs: &[&std::path::Path],
    is_64bit: bool,
) -> bool {
    if VULKAN_ICD_OVERRIDE_VARS.iter().any(|var| env_set(var)) {
        return false;
    }
    has_hardware_vulkan_icd_in(dirs, is_64bit)
}

/// Parses the `Threads:` count from Linux `/proc/self/status` content.
#[cfg(any(target_os = "linux", test))]
fn parse_proc_status_threads(status: &str) -> Option<u32> {
    status.lines().find_map(|line| {
        line.strip_prefix("Threads:")
            .and_then(|rest| rest.trim().parse::<u32>().ok())
    })
}

#[cfg(target_os = "linux")]
fn is_single_threaded() -> bool {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| parse_proc_status_threads(&s))
        == Some(1)
}

/// Strips any `VK_LOADER_DRIVERS_DISABLE` filter this process left set before spawning an
/// external child process (`xdg-open`, `ffmpeg`, `fc-list`) so child tools never inherit it.
pub fn clean_child_env(cmd: &mut std::process::Command) {
    #[cfg(target_os = "linux")]
    if VULKAN_FILTER_LEFT_SET.load(std::sync::atomic::Ordering::Acquire) {
        cmd.env_remove("VK_LOADER_DRIVERS_DISABLE");
    }
    #[cfg(not(target_os = "linux"))]
    let _ = cmd;
}

/// On Linux, when explicitly opted in via `MELEE_VULKAN_FILTER_ICDS=1`, probes hardware Vulkan
/// strictly single-threaded at process startup before any worker thread exists, temporarily
/// setting `VK_LOADER_DRIVERS_DISABLE` to skip Lavapipe and absent PCI vendor ICDs (e.g.
/// `radeon_icd` / `asahi_icd` on an NVIDIA desktop) when a surviving hardware ICD manifest is
/// positively confirmed in standard system directories.
///
/// By default (`MELEE_VULKAN_FILTER_ICDS` unset), this is a no-op so the native Khronos Vulkan
/// loader discovers ICDs unfiltered across all search paths (`XDG_DATA_DIRS`, Flatpak/Nix,
/// custom prefixes), Vulkan layers/ICDs that spawn threads in `vkCreateInstance` can never trap a
/// stale filter in the process environment, and [`choose`] filters `DeviceType::Cpu` / software
/// adapters in Rust.
pub fn prefer_hardware_vulkan() {
    #[cfg(target_os = "linux")]
    {
        use std::sync::atomic::Ordering;
        if !is_single_threaded() {
            return;
        }
        if let Some(backends) = wgpu::Backends::from_env()
            && !backends.contains(wgpu::Backends::VULKAN)
        {
            return;
        }
        let opt_in = vulkan_filter_opt_in(std::env::var(VULKAN_FILTER_OPT_IN_ENV).ok().as_deref());
        let dirs: [&std::path::Path; 3] = LINUX_VULKAN_ICD_DIRS.map(std::path::Path::new);
        let is_64bit = cfg!(target_pointer_width = "64");
        let vendors = pci_display_vendors_in(std::path::Path::new("/sys/bus/pci/devices"));
        let LinuxVulkanProbePlan::Filtered(filter) = plan_linux_vulkan_probe(
            opt_in,
            |var| std::env::var_os(var).is_some(),
            &dirs,
            is_64bit,
            &vendors,
            cfg!(target_arch = "aarch64"),
        ) else {
            // Never mark `NoHardwareGpu` on a default or negative local manifest scan: leave
            // `STASHED_VULKAN` as `Unprobed` so `choose()` runs native unfiltered Vulkan discovery.
            return;
        };
        let mut stashed = STASHED_VULKAN.lock().unwrap_or_else(|e| e.into_inner());
        if !matches!(*stashed, StashedVulkan::Unprobed) {
            return;
        }

        let outcome = probe_hardware_vulkan_with(
            &filter,
            is_single_threaded,
            |active| {
                // SAFETY: `probe_hardware_vulkan_with` verified `is_single_threaded()` immediately
                // before invoking this closure.
                unsafe {
                    std::env::set_var("VK_LOADER_DRIVERS_DISABLE", active);
                }
            },
            |expected| {
                if std::env::var_os("VK_LOADER_DRIVERS_DISABLE").as_deref()
                    == Some(std::ffi::OsStr::new(expected))
                {
                    // SAFETY: `probe_hardware_vulkan_with` verified `is_single_threaded()`
                    // immediately before invoking this closure.
                    unsafe {
                        std::env::remove_var("VK_LOADER_DRIVERS_DISABLE");
                    }
                }
            },
            || {
                wgpu::Instance::new(wgpu::InstanceDescriptor {
                    backends: wgpu::Backends::VULKAN,
                    ..wgpu::InstanceDescriptor::new_without_display_handle_from_env()
                })
            },
            |instance| match suitable(instance) {
                Ok(adapter) if !software(&adapter.get_info()) => Some(adapter),
                _ => None,
            },
        );

        if let Some(left) = outcome.filter_left_set {
            VULKAN_FILTER_LEFT_SET.store(true, Ordering::Release);
            if outcome.found.is_none() {
                eprintln!(
                    "gpu: no hardware Vulkan adapter found under opt-in {VULKAN_FILTER_OPT_IN_ENV} (VK_LOADER_DRIVERS_DISABLE={left}), and a driver or layer spawned threads before it could be cleared safely; unset {VULKAN_FILTER_OPT_IN_ENV} for unfiltered Vulkan discovery"
                );
            }
        }
        *stashed = match outcome.found {
            Some((instance, adapter)) => StashedVulkan::Ready(instance, adapter),
            None => StashedVulkan::NoHardwareGpu,
        };
    }
}

/// The limits the renderers use: wgpu's downlevel defaults (what every backend wgpu runs on has),
/// raised where they use more.
pub fn used_limits() -> wgpu::Limits {
    wgpu::Limits {
        // The EFB at the player's largest scales (8x is 5120 by 4224 at 4:3, wider for wider
        // aspect ratios).
        max_texture_dimension_2d: 8192,
        // The fast renderer's transforms on the GPU (xform.wgsl) bind eight storage buffers.
        max_storage_buffers_per_shader_stage: 8,
        ..wgpu::Limits::downlevel_defaults()
    }
}

/// The limits asked of `adapter`: wgpu's defaults (plus the adapter's `max_texture_dimension_2d`
/// for wide multi-monitor surfaces), each lowered to the adapter's own where it has less. An
/// adapter below [`used_limits`] in any of them can't run the renderers: the error names each
/// such limit, what's used and what it has.
pub fn limits(adapter: &wgpu::Adapter) -> Result<wgpu::Limits, String> {
    limits_of(&adapter.limits())
}

fn limits_of(has: &wgpu::Limits) -> Result<wgpu::Limits, String> {
    let mut asked = wgpu::Limits::default().or_worse_values_from(has);
    // Allow multi-monitor surfaces wider than 8192 px (e.g. Surround/Eyefinity) when the adapter
    // supports larger 2D textures.
    asked.max_texture_dimension_2d = has
        .max_texture_dimension_2d
        .max(asked.max_texture_dimension_2d);
    let mut short = Vec::new();
    used_limits().check_limits_with_fail_fn(&asked, false, |name, used, has| {
        short.push(format!("{name} {has} (used: {used})"));
    });
    if short.is_empty() {
        Ok(asked)
    } else {
        Err(format!("too low: {}", short.join(", ")))
    }
}

/// The device both renderers ask `adapter` for: [`REQUIRED`]'s features, [`OPTIONAL`]'s and
/// `optional`'s where the adapter has them, and [`limits`]; or why the adapter can't run them.
pub fn descriptor(
    adapter: &wgpu::Adapter,
    label: &'static str,
    optional: wgpu::Features,
) -> Result<wgpu::DeviceDescriptor<'static>, String> {
    let missing = REQUIRED - adapter.features();
    if !missing.is_empty() {
        return Err(format!("missing {missing:?}"));
    }
    let info = adapter.get_info();
    if info.backend == wgpu::Backend::Gl {
        gl_context(&info.driver_info)?;
    }
    Ok(wgpu::DeviceDescriptor {
        label: Some(label),
        required_features: REQUIRED | (adapter.features() & (OPTIONAL | optional)),
        required_limits: limits(adapter)?,
        memory_hints: MEMORY_HINTS,
        ..Default::default()
    })
}

/// Whether everything on `device` must happen on the thread that draws: on GL. wgpu's GL backend
/// has one context, behind a lock that every call takes and that a thread waits on for at most a
/// second on WGL (6 on EGL) before wgpu panics, and a pipeline's compile holds it throughout
/// (the uber shader's took NVIDIA's Windows driver over a second, its first frame's on
/// llvmpipe more than six). So on GL the renderers make each pipeline where a draw needs it,
/// with the uber shader alone (`TevMode::Serial`), nothing ahead on threads of their own, and
/// the player draws on one thread.
pub fn serial(device: &wgpu::Device) -> bool {
    device.adapter_info().backend == wgpu::Backend::Gl
}

/// Whether a GL context whose `GL_VERSION` is `version` (wgpu's adapter's `driver_info`) can run
/// the renderers: desktop GL 4.3 or later. wgpu writes the shaders as GLSL of the context's own
/// version (naga's GLSL backend), and the renderers' need GLSL 4.30: the exact renderer's vertex
/// shader reads its vertices from a storage buffer and the fast renderer's transforms are a
/// compute shader, both core from 4.30 (naga writes no extension for either below it), and
/// gx.wgsl interpolates its colors without perspective (`noperspective`), which no GLSL ES has.
/// The driver's extensions don't help: wgpu reports storage buffers and compute shaders from
/// them, but naga's shaders don't ask for them, and the driver refuses them. NVIDIA's EGL gives
/// the 3.3 context wgpu asks for (its `GL_VERSION` "3.3.0 NVIDIA 580.178.04" on the worker),
/// Mesa's and WGL's their highest.
fn gl_context(version: &str) -> Result<(), String> {
    let v = version.trim();
    if v.starts_with("OpenGL ES") {
        return Err(format!(
            "OpenGL ES ({v}): the shaders need desktop OpenGL 4.3"
        ));
    }
    let mut parts = v
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<u32>().unwrap_or(0));
    let (major, minor) = (parts.next().unwrap_or(0), parts.next().unwrap_or(0));
    if (major, minor) >= (4, 3) {
        Ok(())
    } else {
        Err(format!(
            "OpenGL {major}.{minor} ({v}): the shaders need OpenGL 4.3 (storage buffers and compute shaders)"
        ))
    }
}

/// Why the adapter [`choose`] took is the one it is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Chosen {
    /// The primary backends' (Vulkan, DX12, Metal).
    Primary,
    /// GL's, since no primary backend gave an adapter that meets the needs.
    Fallback,
    /// The backends `WGPU_BACKEND` names.
    FromEnv,
}

/// The adapter both renderers take, its instance, and why it's that one: on Windows, Vulkan is
/// probed first and taken immediately when it offers a discrete GPU, otherwise DX12 is also probed
/// and preferred only if its adapter ranks strictly higher (ties stay with Vulkan); on other
/// platforms, `Backends::PRIMARY` chooses among Vulkan/Metal; if no hardware primary GPU meets the
/// needs, GL is tried next, preferring a GPU before a software rasterizer ([`pick`]), or among
/// `WGPU_BACKEND`'s backends when it's set. `display` is the window system's connection, which
/// GL's instance needs to make a window's surface on EGL (Wayland and X11); a GL instance made
/// without one draws offscreen only.
pub fn choose(
    display: Option<Box<dyn wgpu::wgt::WgpuHasDisplayHandle>>,
) -> Result<(wgpu::Instance, wgpu::Adapter, Chosen), String> {
    #[cfg(target_os = "linux")]
    prefer_hardware_vulkan();
    #[cfg(target_os = "linux")]
    let stashed = std::mem::replace(
        &mut *STASHED_VULKAN.lock().unwrap_or_else(|e| e.into_inner()),
        StashedVulkan::Unprobed,
    );
    let base = wgpu::InstanceDescriptor::new_without_display_handle_from_env();
    if let Some(backends) = wgpu::Backends::from_env() {
        #[cfg(target_os = "linux")]
        if backends == wgpu::Backends::VULKAN
            && let StashedVulkan::Ready(instance, adapter) = stashed
        {
            return Ok((instance, adapter, Chosen::FromEnv));
        }
        #[cfg(target_os = "linux")]
        drop(stashed);
        #[cfg(not(target_os = "linux"))]
        let _ = backends;
        let desc = match display {
            Some(d) => base.with_display_handle(d),
            None => base,
        };
        let instance = wgpu::Instance::new(desc);
        return suitable(&instance).map(|adapter| (instance, adapter, Chosen::FromEnv));
    }
    #[cfg(not(target_os = "windows"))]
    let make_primary = || {
        wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::PRIMARY,
            ..wgpu::InstanceDescriptor::new_without_display_handle_from_env()
        })
    };
    #[cfg(target_os = "windows")]
    let make_backend = |backends: wgpu::Backends| {
        wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends,
            ..wgpu::InstanceDescriptor::new_without_display_handle_from_env()
        })
    };
    let make_gl = |display: Option<Box<dyn wgpu::wgt::WgpuHasDisplayHandle>>| {
        let desc = wgpu::InstanceDescriptor {
            backends: wgpu::Backends::GL,
            ..wgpu::InstanceDescriptor::new_without_display_handle_from_env()
        };
        let desc = match display {
            Some(d) => desc.with_display_handle(d),
            None => desc,
        };
        wgpu::Instance::new(desc)
    };
    #[cfg(target_os = "linux")]
    match stashed {
        StashedVulkan::Ready(primary, adapter) => {
            return Ok((primary, adapter, Chosen::Primary));
        }
        StashedVulkan::NoHardwareGpu => {
            // Startup single-threaded probe found no hardware Vulkan GPU: check GL first so
            // GL-only hardware avoids loading Lavapipe / libLLVM. If GL also has no hardware GPU,
            // retry Vulkan (unfiltered whenever `prefer_hardware_vulkan` stayed single-threaded).
            let gl = make_gl(display);
            let second = suitable(&gl);
            if let Ok(a) = &second
                && !software(&a.get_info())
            {
                return Ok((gl, second.expect("an adapter"), Chosen::Fallback));
            }
            let primary = make_primary();
            let first = suitable(&primary);
            let class =
                |r: &Result<wgpu::Adapter, String>| r.as_ref().ok().map(|a| kind(&a.get_info()));
            return match (pick(class(&first), class(&second)), first, second) {
                (Some(Chosen::Primary), Ok(a), _) => Ok((primary, a, Chosen::Primary)),
                (Some(Chosen::Fallback), _, Ok(a)) => Ok((gl, a, Chosen::Fallback)),
                (_, Err(p), Err(g)) => Err(format!("{p}; on OpenGL: {g}")),
                _ => unreachable!("pick takes an adapter there is"),
            };
        }
        StashedVulkan::Unprobed => {}
    }
    // On Windows, `Backends::PRIMARY` instantiates both Vulkan and DX12 even when a discrete
    // Vulkan GPU wins immediately (~240 ms extra startup and DX12 driver DLLs). Probe Vulkan first
    // and return early on a discrete GPU; for non-discrete or missing Vulkan, also probe DX12 so
    // a discrete DX12 GPU still beats an integrated or virtual Vulkan adapter.
    #[cfg(target_os = "windows")]
    let (primary, first) = probe_primary_pair(
        || {
            let inst = make_backend(wgpu::Backends::VULKAN);
            let res = suitable(&inst);
            (inst, res)
        },
        || {
            let inst = make_backend(wgpu::Backends::DX12);
            let res = suitable(&inst);
            (inst, res)
        },
        |a| adapter_rank(&a.get_info()),
    );
    #[cfg(not(target_os = "windows"))]
    let (primary, first) = {
        let primary = make_primary();
        let first = suitable(&primary);
        (primary, first)
    };
    // A GPU there is taken without asking GL (its instance costs a context).
    if let Ok(a) = &first
        && !software(&a.get_info())
    {
        return Ok((primary, first.expect("an adapter"), Chosen::Primary));
    }
    let gl = make_gl(display);
    let second = suitable(&gl);
    let class = |r: &Result<wgpu::Adapter, String>| r.as_ref().ok().map(|a| kind(&a.get_info()));
    match (pick(class(&first), class(&second)), first, second) {
        (Some(Chosen::Primary), Ok(a), _) => Ok((primary, a, Chosen::Primary)),
        (Some(Chosen::Fallback), _, Ok(a)) => Ok((gl, a, Chosen::Fallback)),
        (_, Err(p), Err(g)) => Err(format!("{p}; on OpenGL: {g}")),
        _ => unreachable!("pick takes an adapter there is"),
    }
}

/// Whether a chosen adapter on this host may automatically fall back to DX12 if Vulkan device
/// creation or initial window surface setup fails.
///
/// Only true on Windows when automatic primary selection (`WGPU_BACKEND` unset) picked Vulkan;
/// explicit `WGPU_BACKEND` overrides (`Chosen::FromEnv`) remain strict.
pub fn allows_dx12_fallback(is_windows: bool, chosen: Chosen, backend: wgpu::Backend) -> bool {
    is_windows && chosen == Chosen::Primary && backend == wgpu::Backend::Vulkan
}

/// Explicitly probes a DX12 adapter on Windows as a recovery fallback after automatic Vulkan
/// selection fails to open a device or create a presentable window surface.
#[cfg(target_os = "windows")]
pub fn choose_dx12() -> Result<(wgpu::Instance, wgpu::Adapter), String> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::DX12,
        ..wgpu::InstanceDescriptor::new_without_display_handle_from_env()
    });
    let adapter = suitable(&instance)?;
    Ok((instance, adapter))
}

#[cfg(any(target_os = "windows", test))]
const RANK_DISCRETE: u8 = 4;

/// High-performance device rank matching wgpu's `PowerPreference::HighPerformance` ordering,
/// treating software rasterizers as lowest rank (`0`).
#[cfg(any(target_os = "windows", test))]
fn adapter_rank(info: &wgpu::AdapterInfo) -> u8 {
    if software(info) {
        return 0;
    }
    match info.device_type {
        wgpu::DeviceType::DiscreteGpu => RANK_DISCRETE,
        wgpu::DeviceType::IntegratedGpu => 3,
        wgpu::DeviceType::Other => 2,
        wgpu::DeviceType::VirtualGpu => 1,
        wgpu::DeviceType::Cpu => 0,
    }
}

/// Probes a preferred primary backend (Vulkan on Windows) before touching a secondary primary
/// backend (DX12): returns immediately on a discrete hardware GPU without invoking `second`,
/// otherwise probes `second` and takes it only when its adapter ranks strictly higher (ties stay
/// with `first`), or combines both errors when both fail.
#[cfg(any(target_os = "windows", test))]
fn probe_primary_pair<I, A>(
    first: impl FnOnce() -> (I, Result<A, String>),
    second: impl FnOnce() -> (I, Result<A, String>),
    rank: impl Fn(&A) -> u8,
) -> (I, Result<A, String>) {
    let (inst_a, res_a) = first();
    if let Ok(a) = &res_a
        && rank(a) >= RANK_DISCRETE
    {
        return (inst_a, res_a);
    }
    let (inst_b, res_b) = second();
    match (res_a, res_b) {
        (Ok(a), Ok(b)) => {
            if rank(&b) > rank(&a) {
                (inst_b, Ok(b))
            } else {
                (inst_a, Ok(a))
            }
        }
        (Ok(a), Err(_)) => (inst_a, Ok(a)),
        (Err(_), Ok(b)) => (inst_b, Ok(b)),
        (Err(ea), Err(eb)) => (inst_b, Err(format!("{ea}; on DX12: {eb}"))),
    }
}

/// Whether `info` is a software rasterizer rather than a GPU: what wgpu reports as a CPU (Mesa's
/// llvmpipe and lavapipe, SwiftShader, WARP: DXGI's software flag), or a renderer wgpu's GL
/// backend can't tell apart by type (Mesa's softpipe, which it reports as `Other`). Software draws
/// gx.wgsl visibly unlike a GPU and slowly (docs/player.md, "The GL fallback"): [`choose`] takes
/// one only where no GPU draws, and the player warns when it does.
pub fn software(info: &wgpu::AdapterInfo) -> bool {
    const NAMES: [&str; 6] = [
        "llvmpipe",
        "lavapipe",
        "softpipe",
        "swiftshader",
        "mesa offscreen",
        "microsoft basic render driver",
    ];
    let name = info.name.to_lowercase();
    info.device_type == wgpu::DeviceType::Cpu || NAMES.iter().any(|n| name.contains(n))
}

/// `info`'s device type for [`pick`], a [`software`] rasterizer's as a CPU's.
fn kind(info: &wgpu::AdapterInfo) -> wgpu::DeviceType {
    if software(info) {
        wgpu::DeviceType::Cpu
    } else {
        info.device_type
    }
}

/// Which adapter to take of the primary backends' and GL's (each `None` where there's none that
/// meets the needs): a GPU before a software rasterizer (llvmpipe and lavapipe, WARP), then the
/// primary backends before GL. llvmpipe draws visibly unlike a GPU (docs/player.md, "The GL
/// fallback"), so a machine with a GPU on GL alone takes it before lavapipe's Vulkan.
fn pick(primary: Option<wgpu::DeviceType>, gl: Option<wgpu::DeviceType>) -> Option<Chosen> {
    let gpu = |t: Option<wgpu::DeviceType>| t.is_some_and(|t| t != wgpu::DeviceType::Cpu);
    if gpu(primary) {
        Some(Chosen::Primary)
    } else if gpu(gl) {
        Some(Chosen::Fallback)
    } else if primary.is_some() {
        Some(Chosen::Primary)
    } else if gl.is_some() {
        Some(Chosen::Fallback)
    } else {
        None
    }
}

/// The high-performance adapter `instance` gives, if it meets the needs.
fn suitable(instance: &wgpu::Instance) -> Result<wgpu::Adapter, String> {
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        ..Default::default()
    }))
    .map_err(|e| format!("no GPU adapter ({e})"))?;
    descriptor(&adapter, "check", wgpu::Features::empty())
        .map_err(|e| format!("{} can't draw melee-hd's frames: {e}", describe(&adapter)))?;
    Ok(adapter)
}

/// The adapter's name, backend and driver, for messages.
pub fn describe(adapter: &wgpu::Adapter) -> String {
    let info = adapter.get_info();
    format!(
        "{} ({:?}, {} {})",
        info.name, info.backend, info.driver, info.driver_info
    )
}

/// What the renderers need from `adapter` and whether it has each, a line each: the survey
/// (`melee-render-check gpu`).
pub fn report(adapter: &wgpu::Adapter) -> String {
    use std::fmt::Write;
    let info = adapter.get_info();
    let mut out = String::new();
    let _ = writeln!(out, "adapter: {}", describe(adapter));
    let _ = writeln!(out, "  type: {:?}", info.device_type);
    let features = adapter.features();
    let wanted = [
        (
            "DUAL_SOURCE_BLENDING",
            wgpu::Features::DUAL_SOURCE_BLENDING,
            "needed",
        ),
        (
            "SHADER_EARLY_DEPTH_TEST",
            wgpu::Features::SHADER_EARLY_DEPTH_TEST,
            "optional",
        ),
        (
            "TIMESTAMP_QUERY",
            wgpu::Features::TIMESTAMP_QUERY,
            "optional (GPU timing)",
        ),
        (
            "PIPELINE_CACHE",
            wgpu::Features::PIPELINE_CACHE,
            "optional (the player)",
        ),
    ];
    for (name, f, why) in wanted {
        let has = if features.contains(f) { "yes" } else { "NO" };
        let _ = writeln!(out, "  feature {name} ({why}): {has}");
    }
    let down = adapter.get_downlevel_capabilities();
    let _ = writeln!(
        out,
        "  downlevel: compliant {}, {:?}",
        down.is_webgpu_compliant(),
        down.flags
    );
    let flags = [
        ("VERTEX_STORAGE", wgpu::DownlevelFlags::VERTEX_STORAGE),
        ("FRAGMENT_STORAGE", wgpu::DownlevelFlags::FRAGMENT_STORAGE),
        ("COMPUTE_SHADERS", wgpu::DownlevelFlags::COMPUTE_SHADERS),
        (
            "MULTISAMPLED_SHADING",
            wgpu::DownlevelFlags::MULTISAMPLED_SHADING,
        ),
        ("INDEPENDENT_BLEND", wgpu::DownlevelFlags::INDEPENDENT_BLEND),
        (
            "FULL_DRAW_INDEX_UINT32",
            wgpu::DownlevelFlags::FULL_DRAW_INDEX_UINT32,
        ),
    ];
    for (name, f) in flags {
        let has = if down.flags.contains(f) { "yes" } else { "NO" };
        let _ = writeln!(out, "  downlevel {name}: {has}");
    }
    let has = adapter.limits();
    let mut below = Vec::new();
    wgpu::Limits::default().check_limits_with_fail_fn(&has, false, |name, default, has| {
        below.push(format!("{name} {has} (default {default})"));
    });
    let _ = writeln!(
        out,
        "  limits below wgpu's defaults: {}",
        if below.is_empty() {
            "none".to_owned()
        } else {
            below.join(", ")
        }
    );
    let _ = writeln!(
        out,
        "  limits the renderers use: {}",
        match limits_of(&has) {
            Ok(_) => "all within the adapter's".to_owned(),
            Err(e) => e,
        }
    );
    use wgpu::TextureFormat as F;
    for format in [
        F::Rgba8Unorm,
        F::Rgba8UnormSrgb,
        F::Bgra8Unorm,
        F::Rgba8Uint,
        F::Rg8Uint,
        F::R32Float,
        F::Depth32Float,
    ] {
        let f = adapter.get_texture_format_features(format);
        let _ = writeln!(
            out,
            "  format {format:?}: {:?}, {:?}",
            f.allowed_usages, f.flags
        );
    }
    let _ = write!(
        out,
        "  device: {}",
        match descriptor(adapter, "check", wgpu::Features::empty()) {
            Ok(_) => "meets the needs".to_owned(),
            Err(e) => format!("CAN'T DRAW: {e}"),
        }
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_limits_asked_are_the_defaults_where_the_adapter_has_them() {
        let roomy = wgpu::Limits {
            max_texture_dimension_2d: 32768,
            max_storage_buffers_per_shader_stage: 64,
            ..wgpu::Limits::default()
        };
        assert_eq!(
            limits_of(&roomy),
            Ok(wgpu::Limits {
                max_texture_dimension_2d: 32768,
                ..wgpu::Limits::default()
            })
        );
    }

    #[test]
    fn a_limit_below_the_defaults_but_above_whats_used_is_asked_at_the_adapters() {
        let gl = wgpu::Limits {
            max_storage_buffers_per_shader_stage: 8,
            max_inter_stage_shader_variables: 15,
            max_compute_workgroup_storage_size: 16384,
            max_color_attachments: 4,
            ..wgpu::Limits::default()
        };
        let asked = limits_of(&gl).unwrap();
        assert_eq!(asked.max_inter_stage_shader_variables, 15);
        assert_eq!(asked.max_color_attachments, 4);
        assert_eq!(asked.max_texture_dimension_2d, 8192);
    }

    #[test]
    fn a_gpu_comes_before_a_software_rasterizer_and_the_primary_backends_before_gl() {
        use wgpu::DeviceType::{Cpu, DiscreteGpu, IntegratedGpu, Other};
        assert_eq!(pick(Some(DiscreteGpu), Some(Other)), Some(Chosen::Primary));
        assert_eq!(pick(Some(IntegratedGpu), None), Some(Chosen::Primary));
        // lavapipe's Vulkan beside a GPU's GL (NVIDIA's and Mesa's report `Other`).
        assert_eq!(pick(Some(Cpu), Some(Other)), Some(Chosen::Fallback));
        assert_eq!(pick(None, Some(Other)), Some(Chosen::Fallback));
        // Software alone: lavapipe or WARP before llvmpipe.
        assert_eq!(pick(Some(Cpu), Some(Cpu)), Some(Chosen::Primary));
        assert_eq!(pick(None, Some(Cpu)), Some(Chosen::Fallback));
        assert_eq!(pick(None, None), None);
    }

    fn info(
        name: &str,
        device_type: wgpu::DeviceType,
        backend: wgpu::Backend,
    ) -> wgpu::AdapterInfo {
        wgpu::AdapterInfo {
            name: name.to_owned(),
            vendor: 0,
            device: 0,
            device_type,
            device_pci_bus_id: String::new(),
            driver: String::new(),
            driver_info: String::new(),
            backend,
            subgroup_min_size: 0,
            subgroup_max_size: 0,
            transient_saves_memory: None,
            limit_bucket: None,
        }
    }

    #[test]
    fn software_rasterizers_are_told_from_gpus() {
        use wgpu::Backend::{Dx12, Gl, Metal, Vulkan};
        use wgpu::DeviceType::{Cpu, DiscreteGpu, IntegratedGpu, Other, VirtualGpu};
        // Mesa's llvmpipe on the worker's EGL (2026-11-28), lavapipe, SwiftShader, WARP.
        let soft = [
            info("llvmpipe (LLVM 21.1.2, 256 bits)", Cpu, Gl),
            info("llvmpipe (LLVM 21.1.2, 256 bits)", Cpu, Vulkan),
            info("SwiftShader Device (Subzero)", Cpu, Vulkan),
            info("Microsoft Basic Render Driver", Cpu, Dx12),
            // By name where the type doesn't say: softpipe and llvmpipe as GL's `Other`.
            info("softpipe", Other, Gl),
            info("LLVMPIPE (LLVM 15.0.7, 256 bits)", Other, Gl),
            // By type whatever the name.
            info("Some Software Adapter", Cpu, Vulkan),
        ];
        for i in &soft {
            assert!(software(i), "{i:?}");
            assert_eq!(kind(i), Cpu, "{i:?}");
        }
        let gpus = [
            info("NVIDIA GeForce RTX 5070 Ti", DiscreteGpu, Vulkan),
            info("NVIDIA GeForce RTX 5070 Ti/PCIe/SSE2", Other, Gl),
            info("NVIDIA GeForce GTX 1080 Ti", DiscreteGpu, Vulkan),
            info("Intel(R) UHD Graphics 620", IntegratedGpu, Dx12),
            info("AMD Radeon RX 6800 (RADV NAVI21)", DiscreteGpu, Vulkan),
            info("Apple M2", IntegratedGpu, Metal),
            info(
                "Virtio-GPU Venus (NVIDIA GeForce RTX 3080)",
                VirtualGpu,
                Vulkan,
            ),
            info(
                "zink Vulkan 1.3(NVIDIA GeForce GTX 1080 Ti (NVIDIA_PROPRIETARY))",
                Other,
                Gl,
            ),
        ];
        for i in &gpus {
            assert!(!software(i), "{i:?}");
            assert_eq!(kind(i), i.device_type, "{i:?}");
        }
        // A GPU named as software only on GL is still taken before llvmpipe.
        assert_eq!(
            pick(Some(kind(&soft[1])), Some(kind(&gpus[1]))),
            Some(Chosen::Fallback)
        );
        assert_eq!(
            pick(Some(kind(&soft[1])), Some(kind(&soft[4]))),
            Some(Chosen::Primary)
        );
    }

    #[test]
    fn gl_contexts_from_4_3_on_run_the_renderers() {
        // WGL on this PC (2026-11-28), Mesa's llvmpipe and NVIDIA's EGL on the worker.
        assert_eq!(gl_context(" 4.6.0 NVIDIA 621.24"), Ok(()));
        assert_eq!(
            gl_context("4.5 (Core Profile) Mesa 26.0.8-1ubuntu0.3"),
            Ok(())
        );
        assert_eq!(gl_context("4.3.0 Build 31.0.101.2135"), Ok(()));
        assert!(
            gl_context(" 3.3.0 NVIDIA 580.178.04")
                .unwrap_err()
                .starts_with("OpenGL 3.3 ")
        );
        assert!(gl_context("4.2.0 - Build 10.18.10.5161").is_err());
        assert!(
            gl_context("OpenGL ES 3.2 NVIDIA 580.178.04")
                .unwrap_err()
                .starts_with("OpenGL ES")
        );
        assert!(gl_context("").is_err());
    }

    #[test]
    fn a_limit_below_whats_used_is_refused_by_name() {
        let small = wgpu::Limits {
            max_storage_buffers_per_shader_stage: 4,
            ..wgpu::Limits::default()
        };
        assert_eq!(
            limits_of(&small),
            Err("too low: max_storage_buffers_per_shader_stage 4 (used: 8)".to_owned())
        );
        // Adapters supporting >8192 px textures keep their larger 2D limit for wide displays.
        let wide = wgpu::Limits {
            max_texture_dimension_2d: 16384,
            ..wgpu::Limits::default()
        };
        assert_eq!(limits_of(&wide).unwrap().max_texture_dimension_2d, 16384);
    }

    #[test]
    fn device_memory_hints_favor_memory_usage() {
        assert!(matches!(MEMORY_HINTS, wgpu::MemoryHints::MemoryUsage));
        if let Some(adapter) = crate::testing::adapter()
            && let Ok(desc) = descriptor(&adapter, "check", wgpu::Features::empty())
        {
            assert!(matches!(desc.memory_hints, wgpu::MemoryHints::MemoryUsage));
        }
    }

    #[test]
    fn vulkan_icd_filename_classification() {
        let hw = [
            "nvidia_icd.json",
            "nvidia_icd.x86_64.json",
            "radeon_icd.x86_64.json",
            "intel_icd.x86_64.json",
            "intel_hasvk_icd.x86_64.json",
            "nouveau_icd.x86_64.json",
            "virtio_icd.x86_64.json",
            "asahi_icd.aarch64.json",
            "broadcom_icd.aarch64.json",
            "AMD_ICD64.JSON",
        ];
        for name in hw {
            assert!(is_hardware_vulkan_icd_name(name, true), "{name}");
            assert!(is_hardware_vulkan_icd_name(name, false), "{name}");
        }
        let non_hw = [
            "lvp_icd.x86_64.json",
            "lvp_icd.aarch64.json",
            "LVP_ICD.JSON",
            "lavapipe_icd.json",
            "vk_swiftshader_icd.json",
            "README.txt",
            "nvidia_icd.json.bak",
        ];
        for name in non_hw {
            assert!(!is_hardware_vulkan_icd_name(name, true), "{name}");
            assert!(!is_hardware_vulkan_icd_name(name, false), "{name}");
        }
        // 32-bit x86 manifests do not count as a 64-bit hardware driver.
        assert!(!is_hardware_vulkan_icd_name("radeon_icd.i686.json", true));
        assert!(!is_hardware_vulkan_icd_name("intel_icd.i386.json", true));
        assert!(is_hardware_vulkan_icd_name("radeon_icd.i686.json", false));
    }

    #[test]
    fn lavapipe_suppression_respects_icd_dirs_and_env_overrides() {
        let root = std::env::temp_dir().join(format!(
            "melee-gpu-icd-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let dir_a = root.join("a");
        let dir_b = root.join("b");
        let missing = root.join("missing");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();

        // Empty + missing directories: do not suppress Lavapipe.
        assert!(!should_suppress_lavapipe(
            |_| false,
            &[missing.as_path(), dir_a.as_path()],
            true
        ));

        // Software-only ICDs (plus a bogus directory ending in .json): do not suppress Lavapipe.
        std::fs::write(dir_a.join("lvp_icd.x86_64.json"), "{}").unwrap();
        std::fs::write(dir_a.join("vk_swiftshader_icd.json"), "{}").unwrap();
        std::fs::create_dir_all(dir_a.join("fake_hw_dir.json")).unwrap();
        assert!(!should_suppress_lavapipe(
            |_| false,
            &[missing.as_path(), dir_a.as_path(), dir_b.as_path()],
            true
        ));

        // Hardware ICD in a later directory enables suppression when no env var is set.
        std::fs::write(dir_b.join("nvidia_icd.json"), "{}").unwrap();
        assert!(should_suppress_lavapipe(
            |_| false,
            &[missing.as_path(), dir_a.as_path(), dir_b.as_path()],
            true
        ));

        // Any explicit Vulkan ICD/loader env var disables our suppression.
        for var in VULKAN_ICD_OVERRIDE_VARS {
            assert!(
                !should_suppress_lavapipe(
                    |name| name == var,
                    &[dir_a.as_path(), dir_b.as_path()],
                    true
                ),
                "expected {var} to disable suppression"
            );
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn proc_status_thread_count_parsing() {
        let sample = "Name:\tmelee-hd\nState:\tR (running)\nThreads:\t1\nSigQ:\t0/1234\n";
        assert_eq!(parse_proc_status_threads(sample), Some(1));
        assert_eq!(parse_proc_status_threads("Threads:\t24\n"), Some(24));
        assert_eq!(parse_proc_status_threads("Name:\tfoo\n"), None);
    }

    #[test]
    fn vulkan_disable_filter_skips_absent_pci_gpu_vendors() {
        // NVIDIA-only x86_64 desktop: disable Lavapipe plus absent AMD/Intel/VirtIO/Asahi ICDs.
        assert_eq!(
            vulkan_disable_filter(&[PCI_VENDOR_NVIDIA], false),
            "*lvp*,*lavapipe*,*radeon*,*intel*,*virtio*,*asahi*"
        );
        // Hybrid Intel + NVIDIA laptop keeps both Intel and NVIDIA ICDs enabled.
        assert_eq!(
            vulkan_disable_filter(&[PCI_VENDOR_INTEL, PCI_VENDOR_NVIDIA], false),
            "*lvp*,*lavapipe*,*radeon*,*virtio*,*asahi*"
        );
        // AMD-only ARM64 keeps Radeon and Asahi enabled, disables Intel/NVIDIA/VirtIO.
        assert_eq!(
            vulkan_disable_filter(&[PCI_VENDOR_AMD], true),
            "*lvp*,*lavapipe*,*intel*,*nvidia*,*nouveau*,*virtio*"
        );
        // Unknown / non-PCI system (e.g. Raspberry Pi / container) only skips Lavapipe.
        assert_eq!(vulkan_disable_filter(&[], true), "*lvp*,*lavapipe*");
    }

    #[test]
    fn pci_display_vendor_scan_reads_class_03_devices_only() {
        let root = std::env::temp_dir().join(format!(
            "melee-gpu-pci-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let gpu = root.join("dev-gpu");
        let audio = root.join("dev-audio");
        let igpu = root.join("dev-igpu");
        std::fs::create_dir_all(&gpu).unwrap();
        std::fs::create_dir_all(&audio).unwrap();
        std::fs::create_dir_all(&igpu).unwrap();
        std::fs::write(gpu.join("class"), "0x030000\n").unwrap();
        std::fs::write(gpu.join("vendor"), "0x10de\n").unwrap();
        std::fs::write(audio.join("class"), "0x040300\n").unwrap();
        std::fs::write(audio.join("vendor"), "0x1002\n").unwrap();
        std::fs::write(igpu.join("class"), "0x030200\n").unwrap();
        std::fs::write(igpu.join("vendor"), "0x8086\n").unwrap();

        let mut vendors = pci_display_vendors_in(&root);
        vendors.sort_unstable();
        assert_eq!(vendors, vec![PCI_VENDOR_NVIDIA, PCI_VENDOR_INTEL]);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn windows_primary_probe_ranks_cross_backend_and_short_circuits_discrete_vulkan() {
        let mut dx12_called = false;
        let (inst, res) = probe_primary_pair(
            || ("vk", Ok((RANK_DISCRETE, "RTX"))),
            || {
                dx12_called = true;
                ("dx12", Ok((RANK_DISCRETE, "RTX DX12")))
            },
            |a| a.0,
        );
        assert!(
            !dx12_called,
            "DX12 must not be probed when Vulkan has a discrete GPU"
        );
        assert_eq!(inst, "vk");
        assert_eq!(res, Ok((RANK_DISCRETE, "RTX")));

        // Integrated Vulkan probes DX12 and yields to a discrete DX12 GPU.
        let (inst, res) = probe_primary_pair(
            || ("vk", Ok((3, "Intel iGPU"))),
            || ("dx12", Ok((RANK_DISCRETE, "Discrete DX12"))),
            |a| a.0,
        );
        assert_eq!(inst, "dx12");
        assert_eq!(res, Ok((RANK_DISCRETE, "Discrete DX12")));

        // Equal non-discrete rank stays with Vulkan.
        let (inst, res) = probe_primary_pair(
            || ("vk", Ok((3, "Intel iGPU"))),
            || ("dx12", Ok((3, "Intel iGPU DX12"))),
            |a| a.0,
        );
        assert_eq!(inst, "vk");
        assert_eq!(res, Ok((3, "Intel iGPU")));

        // Virtual/Other Vulkan yields to an integrated DX12 GPU.
        let (inst, res) = probe_primary_pair(
            || ("vk", Ok((2, "Virtual Vulkan"))),
            || ("dx12", Ok((3, "Intel iGPU DX12"))),
            |a| a.0,
        );
        assert_eq!(inst, "dx12");
        assert_eq!(res, Ok((3, "Intel iGPU DX12")));

        // Software Vulkan falls through to hardware DX12.
        let (inst, res) = probe_primary_pair(
            || ("vk", Ok((0, "SwiftShader"))),
            || ("dx12", Ok((3, "Intel DX12"))),
            |a| a.0,
        );
        assert_eq!(inst, "dx12");
        assert_eq!(res, Ok((3, "Intel DX12")));

        // Failed Vulkan falls through to DX12 (hardware or software).
        let (inst, res) = probe_primary_pair(
            || ("vk", Err("no vk".to_owned())),
            || ("dx12", Ok((0, "WARP"))),
            |a| a.0,
        );
        assert_eq!(inst, "dx12");
        assert_eq!(res, Ok((0, "WARP")));

        // Both software prefers Vulkan, matching Backends::PRIMARY order.
        let (inst, res) = probe_primary_pair(
            || ("vk", Ok((0, "SwiftShader"))),
            || ("dx12", Ok((0, "WARP"))),
            |a| a.0,
        );
        assert_eq!(inst, "vk");
        assert_eq!(res, Ok((0, "SwiftShader")));

        // Both failed reports both errors.
        let (_, res) = probe_primary_pair::<&str, (u8, &str)>(
            || ("vk", Err("no vk".to_owned())),
            || ("dx12", Err("no dx12".to_owned())),
            |a| a.0,
        );
        assert_eq!(res, Err("no vk; on DX12: no dx12".to_owned()));

        // Verify adapter_rank ordering and software rasterizer demotion across all platforms.
        assert_eq!(
            adapter_rank(&info(
                "RTX",
                wgpu::DeviceType::DiscreteGpu,
                wgpu::Backend::Vulkan
            )),
            RANK_DISCRETE
        );
        assert_eq!(
            adapter_rank(&info(
                "Intel",
                wgpu::DeviceType::IntegratedGpu,
                wgpu::Backend::Vulkan
            )),
            3
        );
        assert_eq!(
            adapter_rank(&info(
                "Other",
                wgpu::DeviceType::Other,
                wgpu::Backend::Vulkan
            )),
            2
        );
        assert_eq!(
            adapter_rank(&info(
                "Virt",
                wgpu::DeviceType::VirtualGpu,
                wgpu::Backend::Vulkan
            )),
            1
        );
        assert_eq!(
            adapter_rank(&info("CPU", wgpu::DeviceType::Cpu, wgpu::Backend::Vulkan)),
            0
        );
        assert_eq!(
            adapter_rank(&info(
                "Microsoft Basic Render Driver",
                wgpu::DeviceType::DiscreteGpu,
                wgpu::Backend::Dx12
            )),
            0
        );
    }

    #[test]
    fn dx12_fallback_is_only_allowed_for_automatic_windows_vulkan() {
        assert!(allows_dx12_fallback(
            true,
            Chosen::Primary,
            wgpu::Backend::Vulkan
        ));
        // Explicit `WGPU_BACKEND` overrides stay strict.
        assert!(!allows_dx12_fallback(
            true,
            Chosen::FromEnv,
            wgpu::Backend::Vulkan
        ));
        assert!(!allows_dx12_fallback(
            true,
            Chosen::Primary,
            wgpu::Backend::Dx12
        ));
        assert!(!allows_dx12_fallback(
            true,
            Chosen::Fallback,
            wgpu::Backend::Gl
        ));
        assert!(!allows_dx12_fallback(
            false,
            Chosen::Primary,
            wgpu::Backend::Vulkan
        ));
    }

    #[test]
    fn hardware_icd_filter_matching_detects_surviving_manifests() {
        let root = std::env::temp_dir().join(format!(
            "melee-gpu-icd-match-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("lvp_icd.x86_64.json"), "{}").unwrap();
        std::fs::write(root.join("radeon_icd.x86_64.json"), "{}").unwrap();
        std::fs::write(root.join("intel_icd.x86_64.json"), "{}").unwrap();
        std::fs::write(root.join("nvidia_icd.json"), "{}").unwrap();

        // Unknown PCI display vendor (e.g. Bochs/QEMU 0x1234): disables AMD/Intel/NVIDIA/VirtIO/
        // Asahi/Lavapipe, leaving zero surviving hardware ICDs so the probe skips env mutation.
        let bochs_filter = vulkan_disable_filter(&[0x1234], false);
        assert!(!has_matching_hardware_icd_in(
            &[root.as_path()],
            true,
            &bochs_filter
        ));

        // NVIDIA PCI display vendor leaves `nvidia_icd.json` surviving the filter.
        let nv_filter = vulkan_disable_filter(&[PCI_VENDOR_NVIDIA], false);
        assert!(has_matching_hardware_icd_in(
            &[root.as_path()],
            true,
            &nv_filter
        ));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn hardware_vulkan_probe_clears_filter_before_adapter_enumeration() {
        use std::cell::{Cell, RefCell};

        // Simulate an ICD that spawns a background thread during `request_adapter` (`suitable`)
        // and then fails to produce a hardware GPU: because `VK_LOADER_DRIVERS_DISABLE` is
        // cleared right after `make_instance` (before `find_hardware_adapter`), the filter is
        // NOT leaked into the environment and subsequent Lavapipe fallback stays unobstructed.
        let pci_filter = vulkan_disable_filter(&[PCI_VENDOR_NVIDIA], false);
        let single_threaded = Cell::new(true);
        let env_filter: RefCell<Option<String>> = RefCell::new(None);
        let events: RefCell<Vec<&'static str>> = RefCell::new(Vec::new());

        let outcome = probe_hardware_vulkan_with(
            &pci_filter,
            || single_threaded.get(),
            |f| {
                *env_filter.borrow_mut() = Some(f.to_owned());
                events.borrow_mut().push("set");
            },
            |expected| {
                assert_eq!(env_filter.borrow().as_deref(), Some(expected));
                *env_filter.borrow_mut() = None;
                events.borrow_mut().push("clear");
            },
            || {
                assert!(env_filter.borrow().is_some());
                events.borrow_mut().push("instance");
                "vk_inst"
            },
            |_inst| {
                assert_eq!(
                    *env_filter.borrow(),
                    None,
                    "VK_LOADER_DRIVERS_DISABLE must be cleared before adapter enumeration"
                );
                events.borrow_mut().push("enumerate");
                // Driver spawns a worker thread during enumeration and fails to find a GPU.
                single_threaded.set(false);
                None::<&'static str>
            },
        );

        assert!(outcome.found.is_none());
        assert_eq!(outcome.filter_left_set, None);
        assert_eq!(*env_filter.borrow(), None);
        assert_eq!(
            *events.borrow(),
            vec!["set", "instance", "clear", "enumerate"]
        );

        // When Pass 1 stays single-threaded and fails, Pass 2 retries with Lavapipe-only and
        // also clears the filter before enumeration.
        let seen_filters: RefCell<Vec<String>> = RefCell::new(Vec::new());
        let env_filter2: RefCell<Option<String>> = RefCell::new(None);
        let outcome2 = probe_hardware_vulkan_with(
            &pci_filter,
            || true,
            |f| {
                seen_filters.borrow_mut().push(f.to_owned());
                *env_filter2.borrow_mut() = Some(f.to_owned());
            },
            |_| *env_filter2.borrow_mut() = None,
            || "vk_inst",
            |_| {
                assert_eq!(*env_filter2.borrow(), None);
                (seen_filters.borrow().len() == 2).then_some("platform_gpu")
            },
        );
        assert_eq!(outcome2.found, Some(("vk_inst", "platform_gpu")));
        assert_eq!(outcome2.filter_left_set, None);
        assert_eq!(
            *seen_filters.borrow(),
            vec![pci_filter, LAVAPIPE_ONLY_FILTER.to_owned()]
        );
    }

    #[test]
    fn linux_vulkan_probe_defaults_to_unfiltered_native_and_never_short_circuits_missing_local_manifests()
     {
        assert!(!vulkan_filter_opt_in(None));
        assert!(!vulkan_filter_opt_in(Some("0")));
        assert!(!vulkan_filter_opt_in(Some("false")));
        assert!(vulkan_filter_opt_in(Some("1")));
        assert!(vulkan_filter_opt_in(Some("true")));
        assert!(vulkan_filter_opt_in(Some("on")));

        let root = std::env::temp_dir().join(format!(
            "melee-gpu-plan-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let empty = root.join("empty");
        let populated = root.join("populated");
        std::fs::create_dir_all(&empty).unwrap();
        std::fs::create_dir_all(&populated).unwrap();
        std::fs::write(populated.join("lvp_icd.x86_64.json"), "{}").unwrap();
        std::fs::write(populated.join("nvidia_icd.json"), "{}").unwrap();

        // Default (`opt_in = false`): ALWAYS leaves native Khronos Vulkan discovery unfiltered
        // even when a local NVIDIA manifest is present, so `VK_LOADER_DRIVERS_DISABLE` is never
        // mutated or leaked into retries.
        assert_eq!(
            plan_linux_vulkan_probe(
                false,
                |_| false,
                &[populated.as_path()],
                true,
                &[PCI_VENDOR_NVIDIA],
                false,
            ),
            LinuxVulkanProbePlan::UnfilteredNative
        );

        // Zero local manifest matches (Flatpak/Nix/XDG_DATA_DIRS/custom prefix): MUST return
        // `UnfilteredNative` (never `NoHardwareGpu`), even when opted in!
        assert_eq!(
            plan_linux_vulkan_probe(
                true,
                |_| false,
                &[empty.as_path()],
                true,
                &[PCI_VENDOR_NVIDIA],
                false,
            ),
            LinuxVulkanProbePlan::UnfilteredNative
        );
        // Unknown PCI display vendor with zero surviving local manifests ALSO returns
        // `UnfilteredNative` rather than short-circuiting to OpenGL.
        assert_eq!(
            plan_linux_vulkan_probe(
                true,
                |_| false,
                &[populated.as_path()],
                true,
                &[0x1234],
                false,
            ),
            LinuxVulkanProbePlan::UnfilteredNative
        );

        // Opt-in with a positively confirmed surviving hardware manifest enables filtering.
        assert_eq!(
            plan_linux_vulkan_probe(
                true,
                |_| false,
                &[populated.as_path()],
                true,
                &[PCI_VENDOR_NVIDIA],
                false,
            ),
            LinuxVulkanProbePlan::Filtered(vulkan_disable_filter(&[PCI_VENDOR_NVIDIA], false))
        );

        // Any explicit Vulkan loader env override forces `UnfilteredNative` even when opted in.
        for var in VULKAN_ICD_OVERRIDE_VARS {
            assert_eq!(
                plan_linux_vulkan_probe(
                    true,
                    |name| name == var,
                    &[populated.as_path()],
                    true,
                    &[PCI_VENDOR_NVIDIA],
                    false,
                ),
                LinuxVulkanProbePlan::UnfilteredNative
            );
        }

        let _ = std::fs::remove_dir_all(&root);
    }
}
