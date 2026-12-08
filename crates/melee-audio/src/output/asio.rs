//! Clean-room Windows ASIO audio output backend.
//!
//! Talks directly to installed Windows ASIO drivers via COM (`HKLM\SOFTWARE\ASIO\<Driver>` ->
//! `CoCreateInstance` with `riid = clsid`) with zero proprietary SDK headers. Runs on a dedicated
//! STA (`COINIT_APARTMENTTHREADED`) thread raised to the MMCSS `"Pro Audio"` class with a Windows
//! message pump, feeding the driver's real-time `bufferSwitch` / `bufferSwitchTimeInfo` callback
//! from the lock-free [`Ring`] and [`Resampler`] with zero allocations, zero mutexes, and zero
//! panics on the audio thread.

use std::cell::UnsafeCell;
use std::ffi::{CStr, c_char, c_void};
use std::mem::MaybeUninit;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{NonNull, null_mut};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError, mpsc};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HANDLE, HINSTANCE, HWND};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CLSIDFromString, COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegEnumKeyExW,
    RegOpenKeyExW, RegQueryValueExW,
};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, HWND_MESSAGE, MSG, MsgWaitForMultipleObjects,
    PM_REMOVE, PeekMessageW, QS_ALLINPUT, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE,
};
use windows::core::{GUID, HRESULT, PCWSTR, PWSTR, w};

use super::{Control, First, Info, OutputOptions, Player, Resampler, Ring, Started, first_device};

// ---------------------------------------------------------------------------
// Clean-room Windows ASIO binary ABI types & constants
// ---------------------------------------------------------------------------

pub(crate) type AsioBool = i32;
pub(crate) type AsioError = i32;
pub(crate) type AsioSampleType = i32;

pub(crate) const ASIO_FALSE: AsioBool = 0;
pub(crate) const ASIO_TRUE: AsioBool = 1;

pub(crate) const ASE_OK: AsioError = 0;
pub(crate) const ASE_SUCCESS: AsioError = 0x3f48_47a0;
pub(crate) const ASE_NOT_PRESENT: AsioError = -1000;
pub(crate) const ASE_HW_MALFUNCTION: AsioError = -999;
pub(crate) const ASE_INVALID_PARAMETER: AsioError = -998;
pub(crate) const ASE_INVALID_MODE: AsioError = -997;
pub(crate) const ASE_SP_NOT_ADVANCING: AsioError = -996;
pub(crate) const ASE_NO_CLOCK: AsioError = -995;
pub(crate) const ASE_NO_MEMORY: AsioError = -994;

// Little-endian (PC) ASIO sample type codes.
pub(crate) const ASIO_ST_INT16_LSB: AsioSampleType = 16;
pub(crate) const ASIO_ST_INT24_LSB: AsioSampleType = 17;
pub(crate) const ASIO_ST_INT32_LSB: AsioSampleType = 18;
pub(crate) const ASIO_ST_FLOAT32_LSB: AsioSampleType = 19;
pub(crate) const ASIO_ST_FLOAT64_LSB: AsioSampleType = 20;
pub(crate) const ASIO_ST_INT32_LSB16: AsioSampleType = 24;
pub(crate) const ASIO_ST_INT32_LSB18: AsioSampleType = 25;
pub(crate) const ASIO_ST_INT32_LSB20: AsioSampleType = 26;
pub(crate) const ASIO_ST_INT32_LSB24: AsioSampleType = 27;

// `asioMessage` selectors.
pub(crate) const K_ASIO_SELECTOR_SUPPORTED: i32 = 1;
pub(crate) const K_ASIO_ENGINE_VERSION: i32 = 2;
pub(crate) const K_ASIO_RESET_REQUEST: i32 = 3;
pub(crate) const K_ASIO_BUFFER_SIZE_CHANGE: i32 = 4;
pub(crate) const K_ASIO_RESYNC_REQUEST: i32 = 5;
pub(crate) const K_ASIO_LATENCIES_CHANGED: i32 = 6;
pub(crate) const K_ASIO_SUPPORTS_TIME_INFO: i32 = 7;
pub(crate) const K_ASIO_SUPPORTS_TIME_CODE: i32 = 8;

/// 64-bit integer split into `(hi, lo)` 32-bit words as defined by the ASIO ABI.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Asio64Bit {
    pub hi: u32,
    pub lo: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct AsioBufferInfo {
    pub is_input: AsioBool,
    pub channel_num: i32,
    pub buffers: [*mut c_void; 2],
}

impl Default for AsioBufferInfo {
    fn default() -> Self {
        Self {
            is_input: ASIO_FALSE,
            channel_num: 0,
            buffers: [null_mut(), null_mut()],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct AsioChannelInfo {
    pub channel: i32,
    pub is_input: AsioBool,
    pub is_active: AsioBool,
    pub channel_group: i32,
    pub sample_type: AsioSampleType,
    pub name: [u8; 32],
}

impl Default for AsioChannelInfo {
    fn default() -> Self {
        Self {
            channel: 0,
            is_input: ASIO_FALSE,
            is_active: ASIO_FALSE,
            channel_group: 0,
            sample_type: 0,
            name: [0; 32],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct AsioClockSource {
    pub index: i32,
    pub associated_channel: i32,
    pub associated_group: i32,
    pub is_current_source: AsioBool,
    pub name: [u8; 32],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct AsioTimeInfo {
    pub speed: f64,
    pub system_time: Asio64Bit,
    pub sample_position: Asio64Bit,
    pub sample_rate: f64,
    pub flags: u32,
    pub reserved: [u8; 12],
}

/// 4-byte packed on Windows to match the ASIO binary ABI (`sizeof == 84`).
#[repr(C, packed(4))]
#[derive(Clone, Copy, Debug)]
pub(crate) struct AsioTimeCode {
    pub speed: f64,
    pub time_code_samples: Asio64Bit,
    pub flags: u32,
    pub future: [u8; 64],
}

impl Default for AsioTimeCode {
    fn default() -> Self {
        Self {
            speed: 0.0,
            time_code_samples: Asio64Bit::default(),
            flags: 0,
            future: [0; 64],
        }
    }
}

/// 4-byte packed on Windows to match the ASIO binary ABI (`sizeof == 148`).
#[repr(C, packed(4))]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct AsioTime {
    pub reserved: [i32; 4],
    pub time_info: AsioTimeInfo,
    pub time_code: AsioTimeCode,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct AsioCallbacks {
    pub buffer_switch: unsafe extern "C" fn(i32, AsioBool),
    pub sample_rate_did_change: unsafe extern "C" fn(f64),
    pub asio_message: unsafe extern "C" fn(i32, i32, *mut c_void, *mut f64) -> i32,
    pub buffer_switch_time_info:
        unsafe extern "C" fn(*mut AsioTime, i32, AsioBool) -> *mut AsioTime,
}

/// Raw COM object header for `IASIO`.
#[repr(C)]
pub(crate) struct IAsio {
    pub vtable: *const IAsioVtable,
}

/// Exact `IUnknown` + `IASIO` vtable layout (24 slots).
///
/// On Windows x86-64 / aarch64 all slots use `extern "system"`. On 32-bit x86, `IUnknown` uses
/// `extern "system"` (`__stdcall`) while `IASIO` methods use `extern "thiscall"`.
macro_rules! define_iasio_vtable {
    ($asio_abi:literal) => {
        #[repr(C)]
        pub(crate) struct IAsioVtable {
            // IUnknown (slots 0..2)
            pub query_interface: unsafe extern "system" fn(
                this: *mut IAsio,
                riid: *const GUID,
                ppv: *mut *mut c_void,
            ) -> HRESULT,
            pub add_ref: unsafe extern "system" fn(this: *mut IAsio) -> u32,
            pub release: unsafe extern "system" fn(this: *mut IAsio) -> u32,
            // IASIO (slots 3..23)
            pub init: unsafe extern $asio_abi fn(this: *mut IAsio, sys_handle: *mut c_void) -> AsioBool,
            pub get_driver_name: unsafe extern $asio_abi fn(this: *mut IAsio, name: *mut c_char),
            pub get_driver_version: unsafe extern $asio_abi fn(this: *mut IAsio) -> i32,
            pub get_error_message: unsafe extern $asio_abi fn(this: *mut IAsio, string: *mut c_char),
            pub start: unsafe extern $asio_abi fn(this: *mut IAsio) -> AsioError,
            pub stop: unsafe extern $asio_abi fn(this: *mut IAsio) -> AsioError,
            pub get_channels: unsafe extern $asio_abi fn(
                this: *mut IAsio,
                num_input: *mut i32,
                num_output: *mut i32,
            ) -> AsioError,
            pub get_latencies: unsafe extern $asio_abi fn(
                this: *mut IAsio,
                input_latency: *mut i32,
                output_latency: *mut i32,
            ) -> AsioError,
            pub get_buffer_size: unsafe extern $asio_abi fn(
                this: *mut IAsio,
                min_size: *mut i32,
                max_size: *mut i32,
                preferred_size: *mut i32,
                granularity: *mut i32,
            ) -> AsioError,
            pub can_sample_rate: unsafe extern $asio_abi fn(
                this: *mut IAsio,
                sample_rate: f64,
            ) -> AsioError,
            pub get_sample_rate: unsafe extern $asio_abi fn(
                this: *mut IAsio,
                sample_rate: *mut f64,
            ) -> AsioError,
            pub set_sample_rate: unsafe extern $asio_abi fn(
                this: *mut IAsio,
                sample_rate: f64,
            ) -> AsioError,
            pub get_clock_sources: unsafe extern $asio_abi fn(
                this: *mut IAsio,
                clocks: *mut AsioClockSource,
                num_sources: *mut i32,
            ) -> AsioError,
            pub set_clock_source: unsafe extern $asio_abi fn(
                this: *mut IAsio,
                reference: i32,
            ) -> AsioError,
            pub get_sample_position: unsafe extern $asio_abi fn(
                this: *mut IAsio,
                s_pos: *mut Asio64Bit,
                t_stamp: *mut Asio64Bit,
            ) -> AsioError,
            pub get_channel_info: unsafe extern $asio_abi fn(
                this: *mut IAsio,
                info: *mut AsioChannelInfo,
            ) -> AsioError,
            pub create_buffers: unsafe extern $asio_abi fn(
                this: *mut IAsio,
                buffer_infos: *mut AsioBufferInfo,
                num_channels: i32,
                buffer_size: i32,
                callbacks: *const AsioCallbacks,
            ) -> AsioError,
            pub dispose_buffers: unsafe extern $asio_abi fn(this: *mut IAsio) -> AsioError,
            pub control_panel: unsafe extern $asio_abi fn(this: *mut IAsio) -> AsioError,
            pub future: unsafe extern $asio_abi fn(
                this: *mut IAsio,
                selector: i32,
                opt: *mut c_void,
            ) -> AsioError,
            pub output_ready: unsafe extern $asio_abi fn(this: *mut IAsio) -> AsioError,
        }
    };
}

#[cfg(target_arch = "x86")]
define_iasio_vtable!("thiscall");
#[cfg(not(target_arch = "x86"))]
define_iasio_vtable!("system");

#[link(name = "ole32")]
unsafe extern "system" {
    #[link_name = "CoCreateInstance"]
    fn ole32_co_create_instance(
        rclsid: *const GUID,
        punk_outer: *mut c_void,
        cls_context: u32,
        riid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> HRESULT;
}

fn asio_ok(err: AsioError) -> bool {
    err == ASE_OK || err == ASE_SUCCESS
}

fn asio_err_name(err: AsioError) -> &'static str {
    match err {
        ASE_OK => "ASE_OK",
        ASE_SUCCESS => "ASE_SUCCESS",
        ASE_NOT_PRESENT => "ASE_NotPresent",
        ASE_HW_MALFUNCTION => "ASE_HWMalfunction",
        ASE_INVALID_PARAMETER => "ASE_InvalidParameter",
        ASE_INVALID_MODE => "ASE_InvalidMode",
        ASE_SP_NOT_ADVANCING => "ASE_SPNotAdvancing",
        ASE_NO_CLOCK => "ASE_NoClock",
        ASE_NO_MEMORY => "ASE_NoMemory",
        _ => "unknown ASIO error",
    }
}

// ---------------------------------------------------------------------------
// Supported ASIO sample formats & zero-allocation conversion
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AsioSampleFormat {
    Int16Lsb,
    Int24Lsb,
    Int32Lsb,
    Float32Lsb,
    Float64Lsb,
    /// Right-aligned (LSB-aligned), sign-extended N-bit integer in a 32-bit little-endian word.
    Int32LsbSub {
        bits: u8,
    },
}

impl AsioSampleFormat {
    pub(crate) fn from_asio_type(ty: AsioSampleType) -> Option<Self> {
        match ty {
            ASIO_ST_INT16_LSB => Some(Self::Int16Lsb),
            ASIO_ST_INT24_LSB => Some(Self::Int24Lsb),
            ASIO_ST_INT32_LSB => Some(Self::Int32Lsb),
            ASIO_ST_FLOAT32_LSB => Some(Self::Float32Lsb),
            ASIO_ST_FLOAT64_LSB => Some(Self::Float64Lsb),
            ASIO_ST_INT32_LSB16 => Some(Self::Int32LsbSub { bits: 16 }),
            ASIO_ST_INT32_LSB18 => Some(Self::Int32LsbSub { bits: 18 }),
            ASIO_ST_INT32_LSB20 => Some(Self::Int32LsbSub { bits: 20 }),
            ASIO_ST_INT32_LSB24 => Some(Self::Int32LsbSub { bits: 24 }),
            _ => None,
        }
    }

    pub(crate) fn bytes(self) -> usize {
        match self {
            Self::Int16Lsb => 2,
            Self::Int24Lsb => 3,
            Self::Int32Lsb | Self::Float32Lsb | Self::Int32LsbSub { .. } => 4,
            Self::Float64Lsb => 8,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Int16Lsb => "16-bit int",
            Self::Int24Lsb => "24-bit int",
            Self::Int32Lsb => "32-bit int",
            Self::Float32Lsb => "32-bit float",
            Self::Float64Lsb => "64-bit float",
            Self::Int32LsbSub { bits: 16 } => "16-in-32 int",
            Self::Int32LsbSub { bits: 18 } => "18-in-32 int",
            Self::Int32LsbSub { bits: 20 } => "20-in-32 int",
            Self::Int32LsbSub { bits: 24 } => "24-in-32 int",
            Self::Int32LsbSub { .. } => "sub-32 int",
        }
    }

    /// Writes a single normalized sample `v` (in `[-1.0, 1.0]`) into `dst` (length == `self.bytes()`).
    #[inline]
    pub(crate) fn write_sample(self, dst: &mut [MaybeUninit<u8>], v: f32) {
        let clamped = if v.is_finite() {
            f64::from(v).clamp(-1.0, 1.0)
        } else {
            0.0
        };
        match self {
            Self::Int16Lsb => {
                let s = (clamped * 32_768.0).round().clamp(-32_768.0, 32_767.0) as i16;
                write_bytes(dst, &s.to_le_bytes());
            }
            Self::Int24Lsb => {
                let s = (clamped * 8_388_608.0)
                    .round()
                    .clamp(-8_388_608.0, 8_388_607.0) as i32;
                let b = s.to_le_bytes();
                write_bytes(dst, &b[..3]);
            }
            Self::Int32Lsb => {
                let s = (clamped * 2_147_483_648.0)
                    .round()
                    .clamp(-2_147_483_648.0, 2_147_483_647.0) as i32;
                write_bytes(dst, &s.to_le_bytes());
            }
            Self::Float32Lsb => {
                let s = if v.is_finite() { v } else { 0.0 };
                write_bytes(dst, &s.to_le_bytes());
            }
            Self::Float64Lsb => {
                let s = if v.is_finite() { f64::from(v) } else { 0.0 };
                write_bytes(dst, &s.to_le_bytes());
            }
            Self::Int32LsbSub { bits } => {
                let scale = f64::from(1u32 << (bits.saturating_sub(1)));
                let s = (clamped * scale).round().clamp(-scale, scale - 1.0) as i32;
                write_bytes(dst, &s.to_le_bytes());
            }
        }
    }
}

#[inline]
fn write_bytes(dst: &mut [MaybeUninit<u8>], src: &[u8]) {
    for (d, &b) in dst.iter_mut().zip(src.iter()) {
        d.write(b);
    }
}

// ---------------------------------------------------------------------------
// RAII Win32 helpers
// ---------------------------------------------------------------------------

struct ComGuard(bool);

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: matches a successful `CoInitializeEx` on this thread.
            unsafe {
                CoUninitialize();
            }
        }
    }
}

struct MmcssGuard(HANDLE);

impl Drop for MmcssGuard {
    fn drop(&mut self) {
        // SAFETY: handle returned by `AvSetMmThreadCharacteristicsW` on this thread.
        unsafe {
            let _ = AvRevertMmThreadCharacteristics(self.0);
        }
    }
}

struct RegKey(HKEY);

impl Drop for RegKey {
    fn drop(&mut self) {
        // SAFETY: key opened by `RegOpenKeyExW` and closed once.
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

/// Lightweight message-only window owned by the ASIO STA thread, passed to `IASIO::init`.
struct MessageWindow(HWND);

impl MessageWindow {
    unsafe fn create() -> Option<Self> {
        // SAFETY: `STATIC` is a built-in window class; `HWND_MESSAGE` creates a hidden
        // message-only window bound to the calling STA thread.
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("melee-hd-asio"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(HINSTANCE::default()),
                None,
            )
            .ok()
            .map(Self)
        }
    }

    fn as_sys_handle(&self) -> *mut c_void {
        self.0.0
    }
}

impl Drop for MessageWindow {
    fn drop(&mut self) {
        // SAFETY: window created on this thread and destroyed once before thread exit.
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

// ---------------------------------------------------------------------------
// Windows registry driver enumeration (`HKLM\SOFTWARE\ASIO`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AsioDriverInfo {
    pub name: String,
    pub subkey: String,
    pub clsid: GUID,
}

/// Reads a `REG_SZ` string value from an open registry key.
unsafe fn read_reg_sz(key: HKEY, value_name: PCWSTR) -> Option<String> {
    let mut ty = REG_VALUE_TYPE(0);
    let mut bytes = 0u32;
    // SAFETY: first call queries the byte size.
    let rc =
        unsafe { RegQueryValueExW(key, value_name, None, Some(&mut ty), None, Some(&mut bytes)) };
    if rc.is_err() || ty != REG_SZ || bytes == 0 || bytes > 64 * 1024 {
        return None;
    }
    let words = (bytes as usize).div_ceil(2);
    let mut buf = vec![0u16; words];
    let mut actual = (buf.len() * 2) as u32;
    // SAFETY: buffer is sized for `actual` bytes.
    let rc = unsafe {
        RegQueryValueExW(
            key,
            value_name,
            None,
            Some(&mut ty),
            Some(buf.as_mut_ptr().cast::<u8>()),
            Some(&mut actual),
        )
    };
    if rc.is_err() || ty != REG_SZ {
        return None;
    }
    let used_words = (actual as usize / 2).min(buf.len());
    let len = buf[..used_words]
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(used_words);
    let s = String::from_utf16_lossy(&buf[..len]).trim().to_owned();
    (!s.is_empty()).then_some(s)
}

/// Parses a registry CLSID string (`{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}`) via `CLSIDFromString`.
pub(crate) fn parse_clsid(raw: &str) -> Option<GUID> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let wide: Vec<u16> = trimmed.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `wide` is NUL-terminated UTF-16.
    unsafe { CLSIDFromString(PCWSTR(wide.as_ptr())).ok() }
}

/// Enumerates installed ASIO drivers from `HKLM\SOFTWARE\ASIO` (filtered to valid COM CLSIDs).
pub(crate) fn enumerate_drivers() -> Vec<AsioDriverInfo> {
    let mut root_raw = HKEY::default();
    // SAFETY: read-only registry open; missing key returns an error handled cleanly.
    if unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\ASIO"),
            Some(0),
            KEY_READ,
            &mut root_raw,
        )
    }
    .is_err()
    {
        return Vec::new();
    }
    let root = RegKey(root_raw);
    let mut drivers = Vec::new();
    let mut index = 0u32;
    let mut name_buf = [0u16; 256];
    loop {
        let mut name_len = name_buf.len() as u32;
        // SAFETY: `name_buf` holds `name_len` UTF-16 code units.
        let rc = unsafe {
            RegEnumKeyExW(
                root.0,
                index,
                Some(PWSTR(name_buf.as_mut_ptr())),
                &mut name_len,
                None,
                None,
                None,
                None,
            )
        };
        if rc.is_err() {
            break;
        }
        index = index.saturating_add(1);
        let subkey = String::from_utf16_lossy(&name_buf[..name_len as usize]);
        let mut sub_wide: Vec<u16> = name_buf[..name_len as usize].to_vec();
        sub_wide.push(0);
        let mut sub_raw = HKEY::default();
        // SAFETY: `sub_wide` is NUL-terminated UTF-16.
        if unsafe {
            RegOpenKeyExW(
                root.0,
                PCWSTR(sub_wide.as_ptr()),
                Some(0),
                KEY_READ,
                &mut sub_raw,
            )
        }
        .is_err()
        {
            continue;
        }
        let sub = RegKey(sub_raw);
        // SAFETY: `sub.0` is an open registry key.
        let clsid_str = unsafe { read_reg_sz(sub.0, w!("CLSID")) };
        let Some(clsid) = clsid_str.as_deref().and_then(parse_clsid) else {
            continue;
        };
        // SAFETY: `sub.0` is an open registry key.
        let desc = unsafe { read_reg_sz(sub.0, w!("Description")) };
        let name = desc.unwrap_or_else(|| subkey.clone());
        drivers.push(AsioDriverInfo {
            name,
            subkey,
            clsid,
        });
    }
    drivers.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.subkey.cmp(&b.subkey)));
    drivers
}

/// Returns the sorted display names of installed ASIO drivers (empty when none are installed).
pub(crate) fn devices() -> Vec<String> {
    let mut names: Vec<String> = enumerate_drivers().into_iter().map(|d| d.name).collect();
    names.dedup();
    names
}

fn select_driver(drivers: &[AsioDriverInfo], want: Option<&str>) -> Result<AsioDriverInfo, String> {
    if drivers.is_empty() {
        return Err("no ASIO drivers installed".into());
    }
    match want {
        Some(target) => drivers
            .iter()
            .find(|d| d.name == target || d.subkey == target)
            .cloned()
            .ok_or_else(|| format!("ASIO driver \"{target}\" is not installed")),
        None => Ok(drivers[0].clone()),
    }
}

// ---------------------------------------------------------------------------
// Safe wrapper around a raw `IASIO*` COM object
// ---------------------------------------------------------------------------

pub(crate) struct AsioDriver {
    raw: NonNull<IAsio>,
}

impl AsioDriver {
    /// Instantiates an ASIO COM driver by CLSID (passing `riid = &clsid`, per the Windows ASIO
    /// COM convention).
    ///
    /// # Safety
    /// COM STA (`COINIT_APARTMENTTHREADED`) must be initialized on the calling thread.
    unsafe fn create(clsid: &GUID) -> Result<Self, String> {
        let mut ptr: *mut c_void = null_mut();
        // SAFETY: COM is initialized on this STA thread; `riid = clsid` returns `IASIO*`.
        let hr = unsafe {
            ole32_co_create_instance(clsid, null_mut(), CLSCTX_INPROC_SERVER.0, clsid, &mut ptr)
        };
        if hr.is_err() || ptr.is_null() {
            return Err(format!(
                "CoCreateInstance failed (HRESULT {:#010x})",
                hr.0 as u32
            ));
        }
        // SAFETY: `CoCreateInstance` succeeded with a non-null `IASIO*`.
        unsafe { Self::from_raw(ptr.cast::<IAsio>()) }
    }

    /// Wraps an already-owned `IASIO*` pointer (takes ownership and calls `Release` on Drop).
    ///
    /// # Safety
    /// `ptr` must be a valid non-null `IASIO*` whose vtable pointer is non-null.
    pub(crate) unsafe fn from_raw(ptr: *mut IAsio) -> Result<Self, String> {
        let Some(raw) = NonNull::new(ptr) else {
            return Err("ASIO driver pointer was null".into());
        };
        // SAFETY: caller guarantees `raw` points to an initialized `IAsio`.
        let vtable = unsafe { (*raw.as_ptr()).vtable };
        if vtable.is_null() {
            return Err("ASIO driver vtable was null".into());
        }
        Ok(Self { raw })
    }

    #[inline]
    fn as_ptr(&self) -> *mut IAsio {
        self.raw.as_ptr()
    }

    #[inline]
    unsafe fn vtable(&self) -> &'static IAsioVtable {
        // SAFETY: validated non-null in `from_raw`.
        unsafe { &*(*self.raw.as_ptr()).vtable }
    }

    unsafe fn init(&self, sys_handle: *mut c_void) -> bool {
        // SAFETY: valid `IASIO` vtable call on owner STA thread.
        unsafe { (self.vtable().init)(self.as_ptr(), sys_handle) != ASIO_FALSE }
    }

    unsafe fn get_driver_name(&self) -> String {
        let mut buf = [0u8; 64];
        // SAFETY: buffer is >= 32 bytes (64 bytes zero-initialized).
        unsafe {
            (self.vtable().get_driver_name)(self.as_ptr(), buf.as_mut_ptr().cast::<c_char>())
        };
        buf[63] = 0;
        CStr::from_bytes_until_nul(&buf)
            .ok()
            .and_then(|s| s.to_str().ok())
            .unwrap_or("")
            .trim()
            .to_owned()
    }

    unsafe fn get_error_message(&self) -> String {
        let mut buf = [0u8; 256];
        // SAFETY: buffer is >= 124 bytes (256 bytes zero-initialized).
        unsafe {
            (self.vtable().get_error_message)(self.as_ptr(), buf.as_mut_ptr().cast::<c_char>())
        };
        buf[255] = 0;
        CStr::from_bytes_until_nul(&buf)
            .ok()
            .and_then(|s| s.to_str().ok())
            .unwrap_or("")
            .trim()
            .to_owned()
    }

    unsafe fn start(&self) -> AsioError {
        unsafe { (self.vtable().start)(self.as_ptr()) }
    }

    unsafe fn stop(&self) -> AsioError {
        unsafe { (self.vtable().stop)(self.as_ptr()) }
    }

    unsafe fn get_channels(&self) -> Result<(i32, i32), AsioError> {
        let (mut ins, mut outs) = (0, 0);
        let rc = unsafe { (self.vtable().get_channels)(self.as_ptr(), &mut ins, &mut outs) };
        if asio_ok(rc) {
            Ok((ins, outs))
        } else {
            Err(rc)
        }
    }

    unsafe fn get_latencies(&self) -> Result<(i32, i32), AsioError> {
        let (mut in_lat, mut out_lat) = (0, 0);
        let rc = unsafe { (self.vtable().get_latencies)(self.as_ptr(), &mut in_lat, &mut out_lat) };
        if asio_ok(rc) {
            Ok((in_lat, out_lat))
        } else {
            Err(rc)
        }
    }

    unsafe fn get_buffer_size(&self) -> Result<(i32, i32, i32, i32), AsioError> {
        let (mut min, mut max, mut pref, mut gran) = (0, 0, 0, 0);
        let rc = unsafe {
            (self.vtable().get_buffer_size)(self.as_ptr(), &mut min, &mut max, &mut pref, &mut gran)
        };
        if asio_ok(rc) {
            Ok((min, max, pref, gran))
        } else {
            Err(rc)
        }
    }

    unsafe fn can_sample_rate(&self, rate: f64) -> bool {
        asio_ok(unsafe { (self.vtable().can_sample_rate)(self.as_ptr(), rate) })
    }

    unsafe fn get_sample_rate(&self) -> Result<f64, AsioError> {
        let mut rate = 0.0;
        let rc = unsafe { (self.vtable().get_sample_rate)(self.as_ptr(), &mut rate) };
        if asio_ok(rc) { Ok(rate) } else { Err(rc) }
    }

    unsafe fn set_sample_rate(&self, rate: f64) -> AsioError {
        unsafe { (self.vtable().set_sample_rate)(self.as_ptr(), rate) }
    }

    unsafe fn get_channel_info(
        &self,
        channel: i32,
        is_input: bool,
    ) -> Result<AsioChannelInfo, AsioError> {
        let mut info = AsioChannelInfo {
            channel,
            is_input: if is_input { ASIO_TRUE } else { ASIO_FALSE },
            ..AsioChannelInfo::default()
        };
        let rc = unsafe { (self.vtable().get_channel_info)(self.as_ptr(), &mut info) };
        if asio_ok(rc) { Ok(info) } else { Err(rc) }
    }

    unsafe fn create_buffers(
        &self,
        infos: &mut [AsioBufferInfo],
        buffer_size: i32,
        callbacks: &AsioCallbacks,
    ) -> AsioError {
        unsafe {
            (self.vtable().create_buffers)(
                self.as_ptr(),
                infos.as_mut_ptr(),
                infos.len() as i32,
                buffer_size,
                callbacks,
            )
        }
    }

    unsafe fn dispose_buffers(&self) -> AsioError {
        unsafe { (self.vtable().dispose_buffers)(self.as_ptr()) }
    }
}

impl Drop for AsioDriver {
    fn drop(&mut self) {
        // SAFETY: releases the COM reference acquired in `create` / `from_raw`.
        unsafe {
            let _ = (self.vtable().release)(self.as_ptr());
        }
    }
}

// ---------------------------------------------------------------------------
// Lock-free static callback routing (ASIO callbacks have no user-data pointer)
// ---------------------------------------------------------------------------

/// Serializes ownership of the process-wide ASIO callback slot across sessions and tests.
/// Never touched by real-time audio callbacks.
static ASIO_OWNER_LOCK: Mutex<()> = Mutex::new(());

const ACTIVE_BIT: usize = 1 << 0;
const POISONED_BIT: usize = 1 << 1;
const REF_STEP: usize = 1 << 2;

fn slot_unavailable_error(state: usize) -> String {
    if state & POISONED_BIT != 0 {
        "ASIO callback slot is poisoned from an earlier driver hang".into()
    } else {
        "ASIO callback slot is still in use".into()
    }
}

struct ChannelTarget {
    buffers: [*mut u8; 2],
    format: AsioSampleFormat,
}

/// Real-time render state owned by [`SLOT`] while a session is active.
struct RenderState {
    resampler: Resampler,
    channels: [Option<ChannelTarget>; 2],
    channel_count: usize,
    buffer_frames: usize,
    control: Option<Arc<Control>>,
}

// SAFETY: `RenderState` is only accessed by the single real-time callback guarded by
// `SLOT.in_render` while `ACTIVE_BIT` is set, and dropped on the owner thread only after
// `ACTIVE_BIT` is cleared and all in-flight callbacks have drained (`SLOT.state == 0`).
unsafe impl Send for RenderState {}

struct CallbackSlot {
    /// Bit 0 = active flag; bit 1 = poisoned flag (set if teardown timed out with a callback
    /// still in flight); upper bits = active callback refcount (step `REF_STEP`).
    state: AtomicUsize,
    /// Guards against buggy drivers firing overlapping `bufferSwitch` callbacks.
    in_render: AtomicBool,
    /// Set once `createBuffers` succeeds and `render` holds valid buffer pointers.
    render_ready: AtomicBool,
    /// Lock-free signals from driver callbacks to the STA owner thread.
    reset_requested: AtomicBool,
    resync_requested: AtomicBool,
    latencies_changed: AtomicBool,
    sample_rate_changed: AtomicU64,
    callback_count: AtomicU64,
    /// Raw `IASIO*` for `outputReady()` from the RT callback (cleared to null if unsupported or
    /// during teardown).
    output_ready_driver: AtomicPtr<IAsio>,
    render: UnsafeCell<Option<RenderState>>,
}

// SAFETY: All fields are atomic except `render`, which is written exclusively by the owner
// thread while `ACTIVE_BIT == 0 && state == 0` (or before `render_ready == true`) and accessed
// by the RT callback only while `ACTIVE_BIT == 1`, `render_ready == true`, and `in_render` is
// exclusively claimed.
unsafe impl Sync for CallbackSlot {}

static SLOT: CallbackSlot = CallbackSlot {
    state: AtomicUsize::new(0),
    in_render: AtomicBool::new(false),
    render_ready: AtomicBool::new(false),
    reset_requested: AtomicBool::new(false),
    resync_requested: AtomicBool::new(false),
    latencies_changed: AtomicBool::new(false),
    sample_rate_changed: AtomicU64::new(0),
    callback_count: AtomicU64::new(0),
    output_ready_driver: AtomicPtr::new(null_mut()),
    render: UnsafeCell::new(None),
};

struct CallbackGuard;

impl CallbackGuard {
    #[inline]
    fn enter() -> Option<Self> {
        let prev = SLOT.state.fetch_add(REF_STEP, Ordering::Acquire);
        if prev & (ACTIVE_BIT | POISONED_BIT) != ACTIVE_BIT {
            SLOT.state.fetch_sub(REF_STEP, Ordering::Release);
            return None;
        }
        Some(Self)
    }
}

impl Drop for CallbackGuard {
    #[inline]
    fn drop(&mut self) {
        SLOT.state.fetch_sub(REF_STEP, Ordering::Release);
    }
}

/// Core real-time buffer fill — zero allocations, zero mutexes, zero panics.
fn render_buffer(double_buffer_index: i32) {
    let Ok(buf_idx) = usize::try_from(double_buffer_index) else {
        return;
    };
    if buf_idx >= 2 {
        return;
    }
    let Some(_guard) = CallbackGuard::enter() else {
        return;
    };
    if !SLOT.render_ready.load(Ordering::Acquire) {
        return;
    }
    if SLOT
        .in_render
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    struct RenderGuard;
    impl Drop for RenderGuard {
        #[inline]
        fn drop(&mut self) {
            SLOT.in_render.store(false, Ordering::Release);
        }
    }
    let _rg = RenderGuard;

    // SAFETY: `_guard` keeps `SLOT` alive, `render_ready` guarantees `render` is initialized and
    // no longer mutated by the owner thread, and `_rg` guarantees exclusive mutable access.
    if let Some(state) = unsafe { (*SLOT.render.get()).as_mut() } {
        fill_asio_buffers(state, buf_idx);
        SLOT.callback_count.fetch_add(1, Ordering::Relaxed);
        if let Some(ctl) = &state.control {
            ctl.record_asio_callback();
        }
    }

    // Notify the driver immediately if it supports `outputReady()`.
    let drv = SLOT.output_ready_driver.load(Ordering::Acquire);
    if !drv.is_null() {
        // SAFETY: `_guard` prevents `disposeBuffers`/`Release` while we are inside the callback,
        // and `output_ready_driver` is cleared before `stop()`.
        let rc = unsafe {
            let vtbl = (*drv).vtable;
            if !vtbl.is_null() {
                ((*vtbl).output_ready)(drv)
            } else {
                ASE_NOT_PRESENT
            }
        };
        if !asio_ok(rc) {
            SLOT.output_ready_driver
                .store(null_mut(), Ordering::Release);
        }
    }
}

fn fill_asio_buffers(state: &mut RenderState, buf_idx: usize) {
    let frames = state.buffer_frames;
    if frames == 0 {
        return;
    }
    match state.channel_count {
        1 => {
            let Some(ch0) = &state.channels[0] else {
                return;
            };
            let ptr = ch0.buffers[buf_idx];
            if ptr.is_null() {
                return;
            }
            let fmt = ch0.format;
            let stride = fmt.bytes();
            let Some(total) = frames.checked_mul(stride) else {
                return;
            };
            // SAFETY: ASIO driver guarantees `buffers[buf_idx]` holds `frames` samples of `fmt`.
            let out =
                unsafe { std::slice::from_raw_parts_mut(ptr.cast::<MaybeUninit<u8>>(), total) };
            let mut it = out.chunks_exact_mut(stride);
            state.resampler.fill(frames, |s| {
                if let Some(slot) = it.next() {
                    fmt.write_sample(slot, 0.5 * (s[0] + s[1]));
                }
            });
        }
        2 => {
            let (Some(ch0), Some(ch1)) = (&state.channels[0], &state.channels[1]) else {
                return;
            };
            let (ptr_l, ptr_r) = (ch0.buffers[buf_idx], ch1.buffers[buf_idx]);
            if ptr_l.is_null() || ptr_r.is_null() {
                return;
            }
            let (fmt_l, fmt_r) = (ch0.format, ch1.format);
            let (stride_l, stride_r) = (fmt_l.bytes(), fmt_r.bytes());
            let (Some(total_l), Some(total_r)) =
                (frames.checked_mul(stride_l), frames.checked_mul(stride_r))
            else {
                return;
            };
            // SAFETY: ASIO driver guarantees planar output buffers of `frames` samples each.
            let out_l =
                unsafe { std::slice::from_raw_parts_mut(ptr_l.cast::<MaybeUninit<u8>>(), total_l) };
            let out_r =
                unsafe { std::slice::from_raw_parts_mut(ptr_r.cast::<MaybeUninit<u8>>(), total_r) };
            let mut it_l = out_l.chunks_exact_mut(stride_l);
            let mut it_r = out_r.chunks_exact_mut(stride_r);
            state.resampler.fill(frames, |s| {
                if let Some(slot) = it_l.next() {
                    fmt_l.write_sample(slot, s[0]);
                }
                if let Some(slot) = it_r.next() {
                    fmt_r.write_sample(slot, s[1]);
                }
            });
        }
        _ => {}
    }
}

/// Handles `asioMessage` selectors without allocating, locking, or blocking.
pub(crate) fn handle_asio_message(selector: i32, value: i32) -> i32 {
    match selector {
        K_ASIO_SELECTOR_SUPPORTED => match value {
            K_ASIO_SELECTOR_SUPPORTED
            | K_ASIO_ENGINE_VERSION
            | K_ASIO_RESET_REQUEST
            | K_ASIO_BUFFER_SIZE_CHANGE
            | K_ASIO_RESYNC_REQUEST
            | K_ASIO_LATENCIES_CHANGED
            | K_ASIO_SUPPORTS_TIME_INFO => 1,
            _ => 0,
        },
        K_ASIO_ENGINE_VERSION => 2,
        K_ASIO_RESET_REQUEST | K_ASIO_BUFFER_SIZE_CHANGE => {
            SLOT.reset_requested.store(true, Ordering::Release);
            1
        }
        K_ASIO_RESYNC_REQUEST => {
            SLOT.resync_requested.store(true, Ordering::Release);
            1
        }
        K_ASIO_LATENCIES_CHANGED => {
            SLOT.latencies_changed.store(true, Ordering::Release);
            1
        }
        K_ASIO_SUPPORTS_TIME_INFO => 1,
        K_ASIO_SUPPORTS_TIME_CODE => 0,
        _ => 0,
    }
}

unsafe extern "C" fn cb_buffer_switch(double_buffer_index: i32, _direct_process: AsioBool) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        render_buffer(double_buffer_index);
    }));
}

unsafe extern "C" fn cb_sample_rate_did_change(s_rate: f64) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if let Some(_guard) = CallbackGuard::enter()
            && s_rate.is_finite()
            && s_rate > 0.0
        {
            SLOT.sample_rate_changed
                .store(s_rate.to_bits(), Ordering::Release);
        }
    }));
}

unsafe extern "C" fn cb_asio_message(
    selector: i32,
    value: i32,
    _message: *mut c_void,
    _opt: *mut f64,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if let Some(_guard) = CallbackGuard::enter() {
            handle_asio_message(selector, value)
        } else if selector == K_ASIO_ENGINE_VERSION {
            2
        } else {
            0
        }
    }))
    .unwrap_or(0)
}

unsafe extern "C" fn cb_buffer_switch_time_info(
    params: *mut AsioTime,
    double_buffer_index: i32,
    _direct_process: AsioBool,
) -> *mut AsioTime {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        render_buffer(double_buffer_index);
    }));
    params
}

const ASIO_CALLBACKS: AsioCallbacks = AsioCallbacks {
    buffer_switch: cb_buffer_switch,
    sample_rate_did_change: cb_sample_rate_did_change,
    asio_message: cb_asio_message,
    buffer_switch_time_info: cb_buffer_switch_time_info,
};

// ---------------------------------------------------------------------------
// Active ASIO driver session with deterministic RAII teardown
// ---------------------------------------------------------------------------

const MAX_BUFFER_FRAMES: i32 = 65_536;
const TEARDOWN_DRAIN_TIMEOUT: Duration = Duration::from_millis(500);
const ASIO_STALL_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_REOPEN_FAILURES: u32 = 3;

/// Poisons the global ASIO callback slot from outside the vendor STA thread (e.g., when the
/// external startup watchdog abandons a worker wedged inside vendor `init()`/`stop()`) so any
/// subsequent ASIO open refuses immediately without blocking on `ASIO_OWNER_LOCK`.
pub(super) fn poison_slot_external() {
    SLOT.render_ready.store(false, Ordering::Release);
    SLOT.state.fetch_and(!ACTIVE_BIT, Ordering::AcqRel);
    SLOT.state.fetch_or(POISONED_BIT, Ordering::AcqRel);
}

#[cfg(test)]
pub(super) fn test_slot_lock() -> MutexGuard<'static, ()> {
    tests::TEST_SLOT_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
pub(super) fn is_slot_poisoned() -> bool {
    SLOT.state.load(Ordering::Acquire) & POISONED_BIT != 0
}

#[cfg(test)]
pub(super) fn reset_test_slot() {
    let _owner = ASIO_OWNER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    SLOT.render_ready.store(false, Ordering::Release);
    SLOT.state.store(0, Ordering::Release);
    // SAFETY: caller holds `TEST_SLOT_LOCK` and no callbacks are active.
    unsafe {
        *SLOT.render.get() = None;
    }
}

pub(crate) struct AsioSession {
    driver: Option<AsioDriver>,
    slot_acquired: bool,
    buffers_created: bool,
    started: bool,
    drain_timeout: Duration,
    rate: u32,
    buffer_frames: u32,
    channel_count: usize,
    format_name: &'static str,
    driver_name: String,
    clsid: GUID,
    ring: Arc<Ring>,
    control: Option<Arc<Control>>,
    /// Declared last so Rust drops `driver` (invoking COM `Release()`) while `ASIO_OWNER_LOCK` is
    /// still held, preventing a replacement session from racing teardown.
    _owner_lock: MutexGuard<'static, ()>,
}

impl AsioSession {
    #[inline]
    fn driver(&self) -> &AsioDriver {
        self.driver
            .as_ref()
            .expect("ASIO driver present while session is active")
    }

    /// Opens an already-instantiated `AsioDriver` through the full ASIO lifecycle:
    /// `init -> getChannels -> getSampleRate/setSampleRate -> getBufferSize -> getChannelInfo ->
    /// createBuffers -> getLatencies -> start`.
    ///
    /// # Safety
    /// Must be called on the STA thread that created `driver`.
    #[cfg(test)]
    pub(crate) unsafe fn open_driver(
        driver: AsioDriver,
        display_name: String,
        clsid: GUID,
        sys_handle: *mut c_void,
        ring: Arc<Ring>,
    ) -> Result<Self, String> {
        unsafe {
            Self::open_driver_with_control(driver, display_name, clsid, sys_handle, ring, None)
        }
    }

    /// Like [`Self::open_driver`], optionally attaching `control` so the first real audio callback
    /// signals `asio_first_callback_seen` lock-free to the external startup watchdog.
    ///
    /// # Safety
    /// Must be called on the STA thread that created `driver`.
    pub(crate) unsafe fn open_driver_with_control(
        driver: AsioDriver,
        display_name: String,
        clsid: GUID,
        sys_handle: *mut c_void,
        ring: Arc<Ring>,
        control: Option<Arc<Control>>,
    ) -> Result<Self, String> {
        if control.as_ref().is_some_and(|c| c.stopping()) {
            return Err("ASIO slot busy".into());
        }
        let owner_lock = match ASIO_OWNER_LOCK.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => return Err("ASIO slot busy".into()),
        };
        // Rebind after acquiring `owner_lock` so any early error drops `driver` (`Release()`)
        // while `ASIO_OWNER_LOCK` is still held.
        let driver = driver;
        if control.as_ref().is_some_and(|c| c.stopping()) {
            return Err("ASIO slot busy".into());
        }

        // Refuse immediately if the slot is poisoned or still draining from an earlier hanging
        // callback; never touch `SLOT` fields or initialize a new driver while `state != 0`.
        let slot_state = SLOT.state.load(Ordering::Acquire);
        if slot_state != 0 {
            return Err(slot_unavailable_error(slot_state));
        }

        // Reset slot flags before activating so no stale signal from an earlier session leaks.
        SLOT.render_ready.store(false, Ordering::Release);
        SLOT.in_render.store(false, Ordering::Release);
        SLOT.reset_requested.store(false, Ordering::Release);
        SLOT.resync_requested.store(false, Ordering::Release);
        SLOT.latencies_changed.store(false, Ordering::Release);
        SLOT.sample_rate_changed.store(0, Ordering::Release);
        SLOT.callback_count.store(0, Ordering::Release);
        SLOT.output_ready_driver
            .store(null_mut(), Ordering::Release);

        // SAFETY: all calls below run on the owner STA thread.
        unsafe {
            if !driver.init(sys_handle) {
                let detail = driver.get_error_message();
                return Err(if detail.is_empty() {
                    format!("ASIO driver \"{display_name}\" init failed")
                } else {
                    format!("ASIO driver \"{display_name}\" init failed: {detail}")
                });
            }

            let reported_name = driver.get_driver_name();
            let driver_name = if reported_name.is_empty() {
                display_name
            } else {
                reported_name
            };

            let (_num_in, num_out) = driver
                .get_channels()
                .map_err(|e| format!("ASIO getChannels failed ({})", asio_err_name(e)))?;
            if num_out < 1 {
                return Err(format!(
                    "ASIO driver \"{driver_name}\" has no output channels"
                ));
            }
            let channel_count = (num_out as usize).min(2);

            let rate_f64 = negotiate_sample_rate(&driver)?;
            let rate = rate_f64.round() as u32;

            let (min_sz, max_sz, pref_sz, _gran) = driver
                .get_buffer_size()
                .map_err(|e| format!("ASIO getBufferSize failed ({})", asio_err_name(e)))?;
            let min_clamped = min_sz.clamp(1, MAX_BUFFER_FRAMES);
            let max_clamped = max_sz.clamp(min_clamped, MAX_BUFFER_FRAMES);
            let buffer_frames = if pref_sz > 0 {
                pref_sz.clamp(min_clamped, max_clamped)
            } else {
                64.clamp(min_clamped, max_clamped)
            };

            let mut formats = [AsioSampleFormat::Float32Lsb; 2];
            for (i, slot) in formats.iter_mut().enumerate().take(channel_count) {
                let info = driver.get_channel_info(i as i32, false).map_err(|e| {
                    format!("ASIO getChannelInfo({i}) failed ({})", asio_err_name(e))
                })?;
                *slot = AsioSampleFormat::from_asio_type(info.sample_type).ok_or_else(|| {
                    format!(
                        "ASIO channel {i} uses unsupported sample type {}",
                        info.sample_type
                    )
                })?;
            }

            let resampler = Resampler::try_new(ring.clone(), rate)?;

            // Build the session guard now so any failure from `createBuffers` onward cleans up
            // deterministically via `Drop`.
            let mut session = Self {
                driver: Some(driver),
                slot_acquired: false,
                buffers_created: false,
                started: false,
                drain_timeout: TEARDOWN_DRAIN_TIMEOUT,
                rate,
                buffer_frames: buffer_frames as u32,
                channel_count,
                format_name: formats[0].name(),
                driver_name,
                clsid,
                ring,
                control: control.clone(),
                _owner_lock: owner_lock,
            };

            if session.control.as_ref().is_some_and(|c| c.stopping()) {
                return Err("ASIO slot busy".into());
            }

            // Atomically claim the callback slot BEFORE `createBuffers` (drivers may call
            // `asioMessage` during `createBuffers`, while `render_ready == false` guards against
            // premature `bufferSwitch`). Fails cleanly if the slot is active, draining, or
            // poisoned.
            if let Err(state) =
                SLOT.state
                    .compare_exchange(0, ACTIVE_BIT, Ordering::AcqRel, Ordering::Acquire)
            {
                return Err(slot_unavailable_error(state));
            }
            session.slot_acquired = true;
            if let Some(ctl) = &session.control {
                ctl.owns_asio_slot.store(true, Ordering::Release);
            }

            let mut buf_infos = [AsioBufferInfo::default(); 2];
            for (i, info) in buf_infos.iter_mut().enumerate().take(channel_count) {
                info.is_input = ASIO_FALSE;
                info.channel_num = i as i32;
            }
            let rc = session.driver().create_buffers(
                &mut buf_infos[..channel_count],
                buffer_frames,
                &ASIO_CALLBACKS,
            );
            if !asio_ok(rc) {
                return Err(format!("ASIO createBuffers failed ({})", asio_err_name(rc)));
            }
            session.buffers_created = true;

            let mut channels: [Option<ChannelTarget>; 2] = [None, None];
            for i in 0..channel_count {
                let b0 = buf_infos[i].buffers[0].cast::<u8>();
                let b1 = buf_infos[i].buffers[1].cast::<u8>();
                if b0.is_null() || b1.is_null() {
                    return Err(format!(
                        "ASIO createBuffers returned null buffer for channel {i}"
                    ));
                }
                let fmt = formats[i];
                let byte_len = (buffer_frames as usize)
                    .checked_mul(fmt.bytes())
                    .ok_or_else(|| "ASIO buffer byte size overflow".to_owned())?;
                // Zero-fill both double buffers before starting so startup is click-free.
                std::ptr::write_bytes(b0, 0, byte_len);
                std::ptr::write_bytes(b1, 0, byte_len);
                channels[i] = Some(ChannelTarget {
                    buffers: [b0, b1],
                    format: fmt,
                });
            }

            // SAFETY: `render_ready` is still false so no RT callback can read `SLOT.render`.
            *SLOT.render.get() = Some(RenderState {
                resampler,
                channels,
                channel_count,
                buffer_frames: buffer_frames as usize,
                control,
            });
            SLOT.output_ready_driver
                .store(session.driver().as_ptr(), Ordering::Release);
            SLOT.render_ready.store(true, Ordering::Release);

            session.update_latency_meter();

            let rc = session.driver().start();
            if !asio_ok(rc) {
                return Err(format!("ASIO start failed ({})", asio_err_name(rc)));
            }
            session.started = true;

            Ok(session)
        }
    }

    pub(crate) fn update_latency_meter(&self) {
        // SAFETY: called on the STA owner thread while the session is open.
        let out_frames = match unsafe { self.driver().get_latencies() } {
            Ok((_in_lat, out_lat)) if out_lat > 0 => f64::from(out_lat),
            _ => 2.0 * f64::from(self.buffer_frames),
        };
        let latency = Duration::from_secs_f64(out_frames / f64::from(self.rate));
        self.ring.meters.device(latency);
    }

    fn info(&self) -> Info {
        let ms = f64::from(self.buffer_frames) * 1000.0 / f64::from(self.rate);
        Info {
            rate: self.rate,
            buffer: Some(self.buffer_frames),
            describe: format!(
                "ASIO, {}-sample buffer ({:.2} ms), {} Hz {} x{}, on {}",
                self.buffer_frames,
                ms,
                self.rate,
                self.format_name,
                self.channel_count,
                self.driver_name
            ),
        }
    }

    fn poison_and_leak(&mut self, reason: &str) {
        // Poison the global slot and intentionally leak the driver, its buffers, and `SLOT.render`
        // so any hanging or late audio callback cannot UAF or data-race, and any future open falls
        // back to WASAPI.
        SLOT.render_ready.store(false, Ordering::Release);
        SLOT.state.fetch_and(!ACTIVE_BIT, Ordering::AcqRel);
        SLOT.state.fetch_or(POISONED_BIT, Ordering::AcqRel);
        self.started = false;
        self.buffers_created = false;
        self.slot_acquired = false;
        if let Some(ctl) = &self.control {
            ctl.owns_asio_slot.store(false, Ordering::Release);
        }
        if let Some(driver) = self.driver.take() {
            std::mem::forget(driver);
        }
        eprintln!("sound: {reason}; leaking driver and disabling ASIO");
    }

    fn teardown(&mut self) {
        if !self.slot_acquired {
            // Release COM driver while `ASIO_OWNER_LOCK` is held.
            drop(self.driver.take());
            return;
        }
        SLOT.output_ready_driver
            .store(null_mut(), Ordering::Release);
        let mut stop_failed: Option<AsioError> = None;
        if self.started {
            if let Some(driver) = self.driver.as_ref() {
                // SAFETY: called once on the STA owner thread.
                let rc = unsafe { driver.stop() };
                if !asio_ok(rc) {
                    stop_failed = Some(rc);
                }
            }
            self.started = false;
        }
        // Clear `ACTIVE_BIT` and wait for any in-flight callback to exit before disposing buffers
        // or dropping `RenderState`.
        SLOT.render_ready.store(false, Ordering::Release);
        SLOT.state.fetch_and(!ACTIVE_BIT, Ordering::AcqRel);
        let deadline = Instant::now() + self.drain_timeout;
        while SLOT.state.load(Ordering::Acquire) != 0 && Instant::now() < deadline {
            std::thread::yield_now();
        }
        if SLOT.state.load(Ordering::Acquire) != 0 {
            self.poison_and_leak("ASIO callback failed to exit during teardown");
            return;
        }
        if let Some(rc) = stop_failed {
            // A zero callback refcount only proves no callback was active at this instant; a
            // driver whose `stop()` failed can still fire a late callback into the shared global
            // entry points, so poison the slot and preserve driver/buffers/`SLOT.render`.
            self.poison_and_leak(&format!(
                "ASIO stop failed during teardown ({})",
                asio_err_name(rc)
            ));
            return;
        }
        if self.buffers_created {
            if let Some(driver) = self.driver.as_ref() {
                // SAFETY: `stop()` succeeded and no callbacks are running (`SLOT.state == 0`);
                // safe to dispose buffers.
                let rc = unsafe { driver.dispose_buffers() };
                if !asio_ok(rc) {
                    self.poison_and_leak(&format!(
                        "ASIO disposeBuffers failed during teardown ({})",
                        asio_err_name(rc)
                    ));
                    return;
                }
            }
            self.buffers_created = false;
        }
        // SAFETY: `stop()` and `disposeBuffers()` succeeded, zero callbacks active,
        // `ACTIVE_BIT == 0`, and `ASIO_OWNER_LOCK` is held.
        unsafe {
            *SLOT.render.get() = None;
        }
        self.slot_acquired = false;
        if let Some(ctl) = &self.control {
            ctl.owns_asio_slot.store(false, Ordering::Release);
        }
        // Release the COM driver while `ASIO_OWNER_LOCK` is still held so no new session can race
        // driver release.
        drop(self.driver.take());
    }
}

impl Drop for AsioSession {
    fn drop(&mut self) {
        self.teardown();
    }
}

unsafe fn negotiate_sample_rate(driver: &AsioDriver) -> Result<f64, String> {
    if let Ok(cur) = unsafe { driver.get_sample_rate() }
        && cur.is_finite()
        && (8_000.0..=384_000.0).contains(&cur)
    {
        return Ok(cur);
    }
    for &candidate in &[48_000.0, 44_100.0, 96_000.0, 32_000.0] {
        if unsafe { driver.can_sample_rate(candidate) }
            && asio_ok(unsafe { driver.set_sample_rate(candidate) })
        {
            return Ok(candidate);
        }
    }
    Err("ASIO driver supports none of 48/44.1/96/32 kHz".into())
}

// ---------------------------------------------------------------------------
// Worker thread entry point (`spawn` / STA keep-alive loop)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeepOutcome {
    Stopped,
    FallbackToWasapi,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PumpExit {
    Stopped,
    ReopenNow,
    ReopenAfterReset,
    Stalled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PumpResult {
    exit: PumpExit,
    callbacks_seen: u64,
}

/// Starts the ASIO output worker thread on a dedicated STA COM + MMCSS `"Pro Audio"` thread.
pub(super) fn spawn(ring: &Arc<Ring>, control: &Arc<Control>) -> Started {
    let (ring, ctl) = (ring.clone(), control.clone());
    Player::spawn(control, move |tx| {
        let outcome = {
            // SAFETY: STA COM is initialized once on this thread and uninitialized before any
            // WASAPI MTA fallback runs.
            unsafe {
                let com_ok = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
                let _com = ComGuard(com_ok);
                if !com_ok {
                    match tx.send(First::Failed("COM STA initialization failed".into())) {
                        Ok(()) => KeepOutcome::Stopped,
                        Err(_) if ctl.stopping() => KeepOutcome::Stopped,
                        Err(_) => {
                            eprintln!(
                                "sound: ASIO COM STA initialization failed after wait; falling back to WASAPI"
                            );
                            ctl.asio_fallback.store(true, Ordering::Release);
                            KeepOutcome::FallbackToWasapi
                        }
                    }
                } else {
                    let mut task = 0u32;
                    let _mmcss = AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task)
                        .ok()
                        .map(MmcssGuard);
                    let msg_win = MessageWindow::create();
                    let sys_handle = msg_win
                        .as_ref()
                        .map_or(null_mut(), MessageWindow::as_sys_handle);
                    keep(&ring, &ctl, sys_handle, tx)
                }
            }
        };
        if outcome == KeepOutcome::FallbackToWasapi && !ctl.stopping() {
            if SLOT.state.load(Ordering::Acquire) & POISONED_BIT == 0 {
                super::wasapi::run_fallback(&ring, &ctl);
            } else {
                // Never hand the same `Ring` to WASAPI while a leaked ASIO callback may still be
                // reading from it. Exiting marks `Output::alive() == false` so the caller reopens
                // on a fresh `Ring`, which refuses ASIO immediately and opens WASAPI.
                eprintln!(
                    "sound: ASIO slot poisoned during teardown; exiting worker so caller reopens WASAPI"
                );
            }
        }
    })
}

unsafe fn pump_sta_messages() {
    let mut msg = MSG::default();
    // SAFETY: standard STA message pump draining queued messages without blocking.
    unsafe {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

unsafe fn keep(
    ring: &Arc<Ring>,
    control: &Arc<Control>,
    sys_handle: *mut c_void,
    first: mpsc::Sender<First>,
) -> KeepOutcome {
    unsafe {
        keep_with(
            ring,
            control,
            first,
            ASIO_STALL_TIMEOUT,
            |options, reopen| {
                let drivers = enumerate_drivers();
                select_driver(&drivers, options.device.as_deref()).and_then(|drv_info| {
                    // SAFETY: STA COM is initialized on this thread.
                    let driver = AsioDriver::create(&drv_info.clsid)?;
                    if reopen {
                        ring.restart();
                    }
                    AsioSession::open_driver_with_control(
                        driver,
                        drv_info.name,
                        drv_info.clsid,
                        sys_handle,
                        ring.clone(),
                        Some(control.clone()),
                    )
                })
            },
            |session, opts| {
                let drivers = enumerate_drivers();
                let wanted = select_driver(&drivers, opts.device.as_deref()).ok();
                wanted.as_ref().map(|d| d.clsid) != Some(session.clsid)
            },
        )
    }
}

unsafe fn keep_with(
    ring: &Arc<Ring>,
    control: &Arc<Control>,
    first: mpsc::Sender<First>,
    stall_timeout: Duration,
    mut open_session: impl FnMut(&OutputOptions, bool) -> Result<AsioSession, String>,
    mut driver_changed: impl FnMut(&AsioSession, &OutputOptions) -> bool,
) -> KeepOutcome {
    let mut first = Some(first);
    let mut reopen_failures = 0u32;
    while !control.stopping() {
        control.recheck.store(false, Ordering::Relaxed);
        let options = control.options();
        if !options.asio {
            break;
        }
        if SLOT.state.load(Ordering::Acquire) & POISONED_BIT != 0 {
            let err = slot_unavailable_error(POISONED_BIT);
            if let Some(tx) = first.take()
                && first_device(tx, ring, control, Err(err.clone()))
            {
                return KeepOutcome::Stopped;
            }
            if !control.stopping() {
                eprintln!("sound: ASIO unavailable ({err}); falling back to WASAPI");
                control.asio_fallback.store(true, Ordering::Release);
                return KeepOutcome::FallbackToWasapi;
            }
            break;
        }

        let reopen = first.is_none();
        match open_session(&options, reopen) {
            Ok(session) => {
                if control.stopping() {
                    drop(session);
                    break;
                }
                control.opened.fetch_add(1, Ordering::Relaxed);
                let info = session.info();
                match first.take() {
                    Some(tx) => {
                        let _ = first_device(tx, ring, control, Ok(info));
                    }
                    None => eprintln!("sound: now {} Hz, {}", info.rate, info.describe),
                }
                let pump = unsafe {
                    run_pump_with(&session, ring, control, stall_timeout, |opts| {
                        driver_changed(&session, opts)
                    })
                };
                let session_played =
                    pump.callbacks_seen > 0 || SLOT.callback_count.load(Ordering::Relaxed) > 0;
                if session_played {
                    if !control.asio_first_callback_seen.load(Ordering::Relaxed) {
                        control.record_asio_callback();
                    }
                    reopen_failures = 0;
                }
                drop(session);
                if SLOT.state.load(Ordering::Acquire) & POISONED_BIT != 0 {
                    if !control.stopping() {
                        control.asio_fallback.store(true, Ordering::Release);
                        return KeepOutcome::FallbackToWasapi;
                    }
                    break;
                }
                match pump.exit {
                    PumpExit::Stopped => break,
                    PumpExit::Stalled => {
                        if !control.stopping() {
                            control.asio_fallback.store(true, Ordering::Release);
                            return KeepOutcome::FallbackToWasapi;
                        }
                        break;
                    }
                    PumpExit::ReopenNow => {
                        reopen_failures = 0;
                    }
                    PumpExit::ReopenAfterReset => {
                        if !session_played {
                            reopen_failures = reopen_failures.saturating_add(1);
                            if reopen_failures >= MAX_REOPEN_FAILURES {
                                if !control.stopping() {
                                    eprintln!(
                                        "sound: ASIO driver requested reset {reopen_failures} times without delivering audio; falling back to WASAPI"
                                    );
                                    control.asio_fallback.store(true, Ordering::Release);
                                    return KeepOutcome::FallbackToWasapi;
                                }
                                break;
                            }
                        }
                        if !control.stopping() {
                            // Brief pause before reopening after an asynchronous driver reset so
                            // the driver finishes settling its hardware buffers.
                            control.idle(Duration::from_millis(50));
                        }
                    }
                }
            }
            Err(e) => {
                if let Some(tx) = first.take() {
                    if first_device(tx, ring, control, Err(e.clone())) {
                        return KeepOutcome::Stopped;
                    }
                    if !control.stopping() {
                        eprintln!(
                            "sound: ASIO startup failed after wait ({e}); falling back to WASAPI"
                        );
                        control.asio_fallback.store(true, Ordering::Release);
                        return KeepOutcome::FallbackToWasapi;
                    }
                    return KeepOutcome::Stopped;
                }
                reopen_failures = reopen_failures.saturating_add(1);
                if SLOT.state.load(Ordering::Acquire) & POISONED_BIT != 0
                    || reopen_failures >= MAX_REOPEN_FAILURES
                {
                    if !control.stopping() {
                        eprintln!("sound: ASIO unavailable ({e}); falling back to WASAPI");
                        control.asio_fallback.store(true, Ordering::Release);
                        return KeepOutcome::FallbackToWasapi;
                    }
                    return KeepOutcome::Stopped;
                }
                if reopen_failures == 1 {
                    eprintln!("sound: ASIO unavailable ({e}); retrying");
                }
                control.idle(Duration::from_secs(1));
            }
        }
    }
    KeepOutcome::Stopped
}

/// Pumps Windows STA messages and handles asynchronous ASIO notifications until stop, reset,
/// sample-rate change, options change, or sustained callback stall.
unsafe fn run_pump_with(
    session: &AsioSession,
    ring: &Arc<Ring>,
    control: &Arc<Control>,
    base_stall_timeout: Duration,
    mut driver_changed: impl FnMut(&OutputOptions) -> bool,
) -> PumpResult {
    let min_for_buffer =
        Duration::from_secs_f64(f64::from(session.buffer_frames) * 4.0 / f64::from(session.rate));
    let stall_timeout = base_stall_timeout.max(min_for_buffer);
    let external_stall_ms =
        u64::try_from(stall_timeout.saturating_mul(2).as_millis()).unwrap_or(u64::MAX);
    control
        .asio_stall_deadline_ms
        .fetch_max(external_stall_ms, Ordering::Release);
    let mut last_callbacks = SLOT.callback_count.load(Ordering::Relaxed);
    let mut last_progress = Instant::now();
    let finish = |exit: PumpExit| PumpResult {
        exit,
        callbacks_seen: SLOT.callback_count.load(Ordering::Relaxed),
    };

    loop {
        unsafe { pump_sta_messages() };
        if control.stopping() {
            return finish(PumpExit::Stopped);
        }
        #[cfg(test)]
        if control.failed() {
            return finish(PumpExit::ReopenAfterReset);
        }
        if SLOT.reset_requested.swap(false, Ordering::Acquire) {
            eprintln!("sound: ASIO driver requested reset; reopening");
            return finish(PumpExit::ReopenAfterReset);
        }
        let new_rate_bits = SLOT.sample_rate_changed.swap(0, Ordering::Acquire);
        if new_rate_bits != 0 {
            let new_rate = f64::from_bits(new_rate_bits);
            if new_rate.is_finite() && (new_rate.round() as u32) != session.rate {
                eprintln!("sound: ASIO sample rate changed to {new_rate:.0} Hz; reopening");
                return finish(PumpExit::ReopenAfterReset);
            }
        }
        if SLOT.resync_requested.swap(false, Ordering::Acquire) {
            ring.ask_restart();
        }
        if SLOT.latencies_changed.swap(false, Ordering::Acquire) {
            session.update_latency_meter();
        }
        if control.recheck.swap(false, Ordering::AcqRel) {
            let opts = control.options();
            if !opts.asio {
                return finish(PumpExit::Stopped);
            }
            if driver_changed(&opts) {
                eprintln!("sound: the ASIO driver changed");
                return finish(PumpExit::ReopenNow);
            }
        }
        let callbacks = SLOT.callback_count.load(Ordering::Relaxed);
        if callbacks > 0 && !control.asio_first_callback_seen.load(Ordering::Relaxed) {
            control.record_asio_callback();
        }
        if callbacks != last_callbacks {
            last_callbacks = callbacks;
            last_progress = Instant::now();
            control.record_asio_callback();
        } else if last_progress.elapsed() >= stall_timeout {
            eprintln!(
                "sound: ASIO driver \"{}\" stopped issuing audio callbacks for {:.1} s; falling back to WASAPI",
                session.driver_name,
                stall_timeout.as_secs_f64()
            );
            return finish(PumpExit::Stalled);
        }
        // Sleep up to 15 ms, waking immediately on any queued Windows/COM STA message.
        // SAFETY: empty handle list with valid flags and finite timeout.
        unsafe {
            let _ = MsgWaitForMultipleObjects(None, false, 15, QS_ALLINPUT);
        }
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{align_of, offset_of, size_of};
    use std::sync::atomic::AtomicI32;

    #[test]
    fn abi_struct_sizes_and_offsets_match_windows_asio() {
        let ptr_sz = size_of::<*mut c_void>();

        // Asio64Bit: { hi: u32, lo: u32 }
        assert_eq!(size_of::<Asio64Bit>(), 8);
        assert_eq!(offset_of!(Asio64Bit, hi), 0);
        assert_eq!(offset_of!(Asio64Bit, lo), 4);

        // AsioBufferInfo: { is_input: i32, channel_num: i32, buffers: [*mut c_void; 2] }
        assert_eq!(offset_of!(AsioBufferInfo, is_input), 0);
        assert_eq!(offset_of!(AsioBufferInfo, channel_num), 4);
        assert_eq!(offset_of!(AsioBufferInfo, buffers), 8);
        assert_eq!(size_of::<AsioBufferInfo>(), 8 + 2 * ptr_sz);

        // AsioChannelInfo: 5 * i32 + [u8; 32] = 52 bytes
        assert_eq!(size_of::<AsioChannelInfo>(), 52);
        assert_eq!(offset_of!(AsioChannelInfo, channel), 0);
        assert_eq!(offset_of!(AsioChannelInfo, is_input), 4);
        assert_eq!(offset_of!(AsioChannelInfo, is_active), 8);
        assert_eq!(offset_of!(AsioChannelInfo, channel_group), 12);
        assert_eq!(offset_of!(AsioChannelInfo, sample_type), 16);
        assert_eq!(offset_of!(AsioChannelInfo, name), 20);

        // AsioClockSource: 4 * i32 + [u8; 32] = 48 bytes
        assert_eq!(size_of::<AsioClockSource>(), 48);
        assert_eq!(offset_of!(AsioClockSource, name), 16);

        // AsioCallbacks: 4 function pointers
        assert_eq!(size_of::<AsioCallbacks>(), 4 * ptr_sz);
        assert_eq!(offset_of!(AsioCallbacks, buffer_switch), 0);
        assert_eq!(offset_of!(AsioCallbacks, sample_rate_did_change), ptr_sz);
        assert_eq!(offset_of!(AsioCallbacks, asio_message), 2 * ptr_sz);
        assert_eq!(
            offset_of!(AsioCallbacks, buffer_switch_time_info),
            3 * ptr_sz
        );

        // AsioTimeInfo (48), AsioTimeCode (84 packed(4)), AsioTime (148 packed(4))
        assert_eq!(size_of::<AsioTimeInfo>(), 48);
        assert_eq!(offset_of!(AsioTimeInfo, speed), 0);
        assert_eq!(offset_of!(AsioTimeInfo, system_time), 8);
        assert_eq!(offset_of!(AsioTimeInfo, sample_position), 16);
        assert_eq!(offset_of!(AsioTimeInfo, sample_rate), 24);
        assert_eq!(offset_of!(AsioTimeInfo, flags), 32);
        assert_eq!(offset_of!(AsioTimeInfo, reserved), 36);

        assert_eq!(size_of::<AsioTimeCode>(), 84);
        assert_eq!(align_of::<AsioTimeCode>(), 4);
        assert_eq!(offset_of!(AsioTimeCode, speed), 0);
        assert_eq!(offset_of!(AsioTimeCode, time_code_samples), 8);
        assert_eq!(offset_of!(AsioTimeCode, flags), 16);
        assert_eq!(offset_of!(AsioTimeCode, future), 20);

        assert_eq!(size_of::<AsioTime>(), 148);
        assert_eq!(align_of::<AsioTime>(), 4);
        assert_eq!(offset_of!(AsioTime, reserved), 0);
        assert_eq!(offset_of!(AsioTime, time_info), 16);
        assert_eq!(offset_of!(AsioTime, time_code), 64);

        // IAsioVtable: 3 IUnknown + 21 IASIO = 24 function pointers
        assert_eq!(size_of::<IAsioVtable>(), 24 * ptr_sz);
        assert_eq!(offset_of!(IAsioVtable, release), 2 * ptr_sz);
        assert_eq!(offset_of!(IAsioVtable, init), 3 * ptr_sz);
        assert_eq!(offset_of!(IAsioVtable, start), 7 * ptr_sz);
        assert_eq!(offset_of!(IAsioVtable, create_buffers), 19 * ptr_sz);
        assert_eq!(offset_of!(IAsioVtable, output_ready), 23 * ptr_sz);
    }

    #[test]
    fn sample_format_conversions_are_exact() {
        let encode = |fmt: AsioSampleFormat, v: f32| -> Vec<u8> {
            let mut buf = vec![MaybeUninit::<u8>::uninit(); fmt.bytes()];
            fmt.write_sample(&mut buf, v);
            buf.into_iter()
                .map(|b| unsafe { b.assume_init() })
                .collect()
        };

        // Int16LSB
        assert_eq!(encode(AsioSampleFormat::Int16Lsb, 0.0), 0i16.to_le_bytes());
        assert_eq!(
            encode(AsioSampleFormat::Int16Lsb, -1.0),
            i16::MIN.to_le_bytes()
        );
        assert_eq!(
            encode(AsioSampleFormat::Int16Lsb, 1.0),
            i16::MAX.to_le_bytes()
        );
        assert_eq!(
            encode(AsioSampleFormat::Int16Lsb, 0.5),
            16_384i16.to_le_bytes()
        );
        assert_eq!(
            encode(AsioSampleFormat::Int16Lsb, 2.5),
            i16::MAX.to_le_bytes()
        );
        assert_eq!(
            encode(AsioSampleFormat::Int16Lsb, f32::NAN),
            0i16.to_le_bytes()
        );

        // Int24LSB (3 packed little-endian bytes)
        assert_eq!(encode(AsioSampleFormat::Int24Lsb, 0.0), [0x00, 0x00, 0x00]);
        assert_eq!(encode(AsioSampleFormat::Int24Lsb, -1.0), [0x00, 0x00, 0x80]);
        assert_eq!(encode(AsioSampleFormat::Int24Lsb, 1.0), [0xFF, 0xFF, 0x7F]);
        assert_eq!(encode(AsioSampleFormat::Int24Lsb, 0.5), [0x00, 0x00, 0x40]);
        assert_eq!(encode(AsioSampleFormat::Int24Lsb, -2.0), [0x00, 0x00, 0x80]);

        // Int32LSB
        assert_eq!(encode(AsioSampleFormat::Int32Lsb, 0.0), 0i32.to_le_bytes());
        assert_eq!(
            encode(AsioSampleFormat::Int32Lsb, -1.0),
            i32::MIN.to_le_bytes()
        );
        assert_eq!(
            encode(AsioSampleFormat::Int32Lsb, 1.0),
            i32::MAX.to_le_bytes()
        );
        assert_eq!(
            encode(AsioSampleFormat::Int32Lsb, 0.5),
            (1i32 << 30).to_le_bytes()
        );

        // Float32LSB
        assert_eq!(
            encode(AsioSampleFormat::Float32Lsb, -0.25),
            (-0.25f32).to_le_bytes()
        );
        assert_eq!(
            encode(AsioSampleFormat::Float32Lsb, f32::INFINITY),
            0.0f32.to_le_bytes()
        );

        // Float64LSB
        assert_eq!(
            encode(AsioSampleFormat::Float64Lsb, 0.75),
            0.75f64.to_le_bytes()
        );

        // Int32LSB24 (LSB-aligned 24-bit in 32-bit LE word)
        let f24 = AsioSampleFormat::from_asio_type(ASIO_ST_INT32_LSB24).unwrap();
        assert_eq!(encode(f24, -1.0), (-8_388_608i32).to_le_bytes());
        assert_eq!(encode(f24, 1.0), 8_388_607i32.to_le_bytes());
        assert!(AsioSampleFormat::from_asio_type(0).is_none()); // big-endian MSB rejected
    }

    #[test]
    fn asio_message_selectors_and_signals() {
        let _lock = ASIO_OWNER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        SLOT.reset_requested.store(false, Ordering::Release);
        SLOT.resync_requested.store(false, Ordering::Release);
        SLOT.latencies_changed.store(false, Ordering::Release);

        assert_eq!(handle_asio_message(K_ASIO_ENGINE_VERSION, 0), 2);
        assert_eq!(handle_asio_message(K_ASIO_SUPPORTS_TIME_INFO, 0), 1);
        assert_eq!(handle_asio_message(K_ASIO_SUPPORTS_TIME_CODE, 0), 0);

        for supported in [
            K_ASIO_ENGINE_VERSION,
            K_ASIO_RESET_REQUEST,
            K_ASIO_BUFFER_SIZE_CHANGE,
            K_ASIO_RESYNC_REQUEST,
            K_ASIO_LATENCIES_CHANGED,
            K_ASIO_SUPPORTS_TIME_INFO,
        ] {
            assert_eq!(
                handle_asio_message(K_ASIO_SELECTOR_SUPPORTED, supported),
                1,
                "selector {supported} should be reported supported"
            );
        }
        assert_eq!(
            handle_asio_message(K_ASIO_SELECTOR_SUPPORTED, K_ASIO_SUPPORTS_TIME_CODE),
            0
        );

        assert_eq!(handle_asio_message(K_ASIO_RESET_REQUEST, 0), 1);
        assert!(SLOT.reset_requested.swap(false, Ordering::Acquire));

        assert_eq!(handle_asio_message(K_ASIO_BUFFER_SIZE_CHANGE, 128), 1);
        assert!(SLOT.reset_requested.swap(false, Ordering::Acquire));

        assert_eq!(handle_asio_message(K_ASIO_RESYNC_REQUEST, 0), 1);
        assert!(SLOT.resync_requested.swap(false, Ordering::Acquire));

        assert_eq!(handle_asio_message(K_ASIO_LATENCIES_CHANGED, 0), 1);
        assert!(SLOT.latencies_changed.swap(false, Ordering::Acquire));
    }

    #[test]
    fn parse_clsid_and_registry_enumeration_are_safe() {
        assert!(parse_clsid("{12345678-1234-1234-1234-123456789ABC}").is_some());
        assert!(parse_clsid("").is_none());
        assert!(parse_clsid("not-a-guid").is_none());
        // Enumerating the host registry must never panic even when no ASIO drivers exist.
        let _ = devices();
    }

    // -----------------------------------------------------------------------
    // In-process mock IASIO COM object exercising the full lifecycle
    // -----------------------------------------------------------------------

    #[repr(C)]
    struct MockAsio {
        vtable: *const IAsioVtable,
        calls: Vec<&'static str>,
        callbacks: Option<AsioCallbacks>,
        buf_l: [[f32; 64]; 2],
        buf_r: [[f32; 64]; 2],
        out_latency: AtomicI32,
        output_ready_calls: usize,
        released: Arc<AtomicBool>,
        sys_handle_seen: usize,
    }

    unsafe fn mock_mut<'a>(this: *mut IAsio) -> &'a mut MockAsio {
        unsafe { &mut *this.cast::<MockAsio>() }
    }

    unsafe extern "system" fn mock_qi(
        _this: *mut IAsio,
        _riid: *const GUID,
        _ppv: *mut *mut c_void,
    ) -> HRESULT {
        HRESULT(0)
    }
    unsafe extern "system" fn mock_add_ref(_this: *mut IAsio) -> u32 {
        2
    }
    unsafe extern "system" fn mock_release(this: *mut IAsio) -> u32 {
        let m = unsafe { mock_mut(this) };
        m.calls.push("release");
        m.released.store(true, Ordering::Release);
        0
    }

    macro_rules! define_mock_asio_methods {
        ($abi:literal) => {
            unsafe extern $abi fn mock_init(this: *mut IAsio, sys_handle: *mut c_void) -> AsioBool {
                let m = unsafe { mock_mut(this) };
                m.calls.push("init");
                m.sys_handle_seen = sys_handle as usize;
                ASIO_TRUE
            }
            unsafe extern $abi fn mock_get_driver_name(this: *mut IAsio, name: *mut c_char) {
                let m = unsafe { mock_mut(this) };
                m.calls.push("getDriverName");
                let bytes = b"Mock ASIO\0";
                unsafe {
                    std::ptr::copy_nonoverlapping(bytes.as_ptr(), name.cast::<u8>(), bytes.len());
                }
            }
            unsafe extern $abi fn mock_get_driver_version(_this: *mut IAsio) -> i32 {
                2
            }
            unsafe extern $abi fn mock_get_error_message(_this: *mut IAsio, string: *mut c_char) {
                unsafe { *string = 0 };
            }
            unsafe extern $abi fn mock_start(this: *mut IAsio) -> AsioError {
                let m = unsafe { mock_mut(this) };
                m.calls.push("start");
                ASE_OK
            }
            unsafe extern $abi fn mock_stop(this: *mut IAsio) -> AsioError {
                let m = unsafe { mock_mut(this) };
                m.calls.push("stop");
                ASE_OK
            }
            unsafe extern $abi fn mock_get_channels(
                this: *mut IAsio,
                num_in: *mut i32,
                num_out: *mut i32,
            ) -> AsioError {
                let m = unsafe { mock_mut(this) };
                m.calls.push("getChannels");
                unsafe {
                    *num_in = 0;
                    *num_out = 2;
                }
                ASE_OK
            }
            unsafe extern $abi fn mock_get_latencies(
                this: *mut IAsio,
                in_lat: *mut i32,
                out_lat: *mut i32,
            ) -> AsioError {
                let m = unsafe { mock_mut(this) };
                m.calls.push("getLatencies");
                unsafe {
                    *in_lat = 0;
                    *out_lat = m.out_latency.load(Ordering::Acquire);
                }
                ASE_OK
            }
            unsafe extern $abi fn mock_get_buffer_size(
                this: *mut IAsio,
                min_s: *mut i32,
                max_s: *mut i32,
                pref_s: *mut i32,
                gran: *mut i32,
            ) -> AsioError {
                let m = unsafe { mock_mut(this) };
                m.calls.push("getBufferSize");
                unsafe {
                    *min_s = 32;
                    *max_s = 512;
                    *pref_s = 64;
                    *gran = 32;
                }
                ASE_OK
            }
            unsafe extern $abi fn mock_can_sample_rate(_this: *mut IAsio, rate: f64) -> AsioError {
                if (rate - 32_000.0).abs() < 1.0 || (rate - 48_000.0).abs() < 1.0 {
                    ASE_OK
                } else {
                    ASE_NOT_PRESENT
                }
            }
            unsafe extern $abi fn mock_get_sample_rate(
                this: *mut IAsio,
                rate: *mut f64,
            ) -> AsioError {
                let m = unsafe { mock_mut(this) };
                m.calls.push("getSampleRate");
                unsafe { *rate = 32_000.0 };
                ASE_OK
            }
            unsafe extern $abi fn mock_set_sample_rate(_this: *mut IAsio, _rate: f64) -> AsioError {
                ASE_OK
            }
            unsafe extern $abi fn mock_get_clock_sources(
                _this: *mut IAsio,
                _clocks: *mut AsioClockSource,
                num: *mut i32,
            ) -> AsioError {
                unsafe { *num = 0 };
                ASE_OK
            }
            unsafe extern $abi fn mock_set_clock_source(_this: *mut IAsio, _r: i32) -> AsioError {
                ASE_OK
            }
            unsafe extern $abi fn mock_get_sample_position(
                _this: *mut IAsio,
                _pos: *mut Asio64Bit,
                _ts: *mut Asio64Bit,
            ) -> AsioError {
                ASE_OK
            }
            unsafe extern $abi fn mock_get_channel_info(
                this: *mut IAsio,
                info: *mut AsioChannelInfo,
            ) -> AsioError {
                let m = unsafe { mock_mut(this) };
                m.calls.push("getChannelInfo");
                unsafe {
                    (*info).is_active = ASIO_TRUE;
                    (*info).sample_type = ASIO_ST_FLOAT32_LSB;
                }
                ASE_OK
            }
            unsafe extern $abi fn mock_create_buffers(
                this: *mut IAsio,
                infos: *mut AsioBufferInfo,
                num_channels: i32,
                buffer_size: i32,
                callbacks: *const AsioCallbacks,
            ) -> AsioError {
                let m = unsafe { mock_mut(this) };
                m.calls.push("createBuffers");
                assert_eq!(num_channels, 2);
                assert_eq!(buffer_size, 64);
                let cb = unsafe { *callbacks };
                // Verify driver can query `asioMessage` during `createBuffers`.
                assert_eq!(
                    unsafe { (cb.asio_message)(K_ASIO_ENGINE_VERSION, 0, null_mut(), null_mut()) },
                    2
                );
                m.callbacks = Some(cb);
                let slice = unsafe { std::slice::from_raw_parts_mut(infos, 2) };
                slice[0].buffers[0] = m.buf_l[0].as_mut_ptr().cast::<c_void>();
                slice[0].buffers[1] = m.buf_l[1].as_mut_ptr().cast::<c_void>();
                slice[1].buffers[0] = m.buf_r[0].as_mut_ptr().cast::<c_void>();
                slice[1].buffers[1] = m.buf_r[1].as_mut_ptr().cast::<c_void>();
                ASE_OK
            }
            unsafe extern $abi fn mock_dispose_buffers(this: *mut IAsio) -> AsioError {
                let m = unsafe { mock_mut(this) };
                m.calls.push("disposeBuffers");
                ASE_OK
            }
            unsafe extern $abi fn mock_control_panel(_this: *mut IAsio) -> AsioError {
                ASE_NOT_PRESENT
            }
            unsafe extern $abi fn mock_future(
                _this: *mut IAsio,
                _sel: i32,
                _opt: *mut c_void,
            ) -> AsioError {
                ASE_NOT_PRESENT
            }
            unsafe extern $abi fn mock_output_ready(this: *mut IAsio) -> AsioError {
                let m = unsafe { mock_mut(this) };
                m.output_ready_calls += 1;
                ASE_OK
            }
        };
    }

    #[cfg(target_arch = "x86")]
    define_mock_asio_methods!("thiscall");
    #[cfg(not(target_arch = "x86"))]
    define_mock_asio_methods!("system");

    static MOCK_VTABLE: IAsioVtable = IAsioVtable {
        query_interface: mock_qi,
        add_ref: mock_add_ref,
        release: mock_release,
        init: mock_init,
        get_driver_name: mock_get_driver_name,
        get_driver_version: mock_get_driver_version,
        get_error_message: mock_get_error_message,
        start: mock_start,
        stop: mock_stop,
        get_channels: mock_get_channels,
        get_latencies: mock_get_latencies,
        get_buffer_size: mock_get_buffer_size,
        can_sample_rate: mock_can_sample_rate,
        get_sample_rate: mock_get_sample_rate,
        set_sample_rate: mock_set_sample_rate,
        get_clock_sources: mock_get_clock_sources,
        set_clock_source: mock_set_clock_source,
        get_sample_position: mock_get_sample_position,
        get_channel_info: mock_get_channel_info,
        create_buffers: mock_create_buffers,
        dispose_buffers: mock_dispose_buffers,
        control_panel: mock_control_panel,
        future: mock_future,
        output_ready: mock_output_ready,
    };

    /// Serializes tests that share the process-global ASIO callback [`SLOT`].
    pub(super) static TEST_SLOT_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn mock_com_vtable_full_lifecycle() {
        let _slot_guard = TEST_SLOT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let released = Arc::new(AtomicBool::new(false));
        let mut mock = Box::new(MockAsio {
            vtable: &MOCK_VTABLE,
            calls: Vec::new(),
            callbacks: None,
            buf_l: [[99.0; 64]; 2],
            buf_r: [[-99.0; 64]; 2],
            out_latency: AtomicI32::new(128),
            output_ready_calls: 0,
            released: released.clone(),
            sys_handle_seen: 0,
        });

        let ring = Arc::new(Ring::new());
        // Push enough stereo samples (+0.5 L, -0.5 R) to prime the resampler.
        let pcm = vec![[16_384i16, -16_384i16]; 1600];
        ring.push(&pcm, false);

        let raw_ptr = (&mut *mock as *mut MockAsio).cast::<IAsio>();
        let fake_hwnd = 0x1234usize as *mut c_void;
        let driver = unsafe { AsioDriver::from_raw(raw_ptr) }.unwrap();
        let session = unsafe {
            AsioSession::open_driver(
                driver,
                "Mock Fallback".into(),
                GUID::zeroed(),
                fake_hwnd,
                ring.clone(),
            )
        }
        .expect("mock ASIO session should open cleanly");

        assert_eq!(mock.sys_handle_seen, 0x1234);
        assert_eq!(session.rate, 32_000);
        assert_eq!(session.buffer_frames, 64);
        assert_eq!(session.driver_name, "Mock ASIO");
        // Latency meter should reflect 128 samples @ 32 kHz = 4000 us.
        assert_eq!(ring.stats().device, Duration::from_micros(4000));

        // Buffers must have been zeroed before start.
        assert!(mock.buf_l[0].iter().all(|&x| x == 0.0));
        assert!(mock.buf_r[1].iter().all(|&x| x == 0.0));

        let cb = mock.callbacks.expect("createBuffers stored callbacks");

        // Trigger bufferSwitch on buffer index 0.
        unsafe { (cb.buffer_switch)(0, ASIO_TRUE) };
        assert!(mock.buf_l[0].iter().all(|&x| (x - 0.5).abs() < 1e-4));
        assert!(mock.buf_r[0].iter().all(|&x| (x + 0.5).abs() < 1e-4));
        assert_eq!(mock.output_ready_calls, 1);

        // Trigger bufferSwitchTimeInfo on buffer index 1 and confirm it returns `params`.
        let mut time = AsioTime::default();
        let ret = unsafe { (cb.buffer_switch_time_info)(&mut time, 1, ASIO_TRUE) };
        assert_eq!(ret, &mut time as *mut AsioTime);
        assert!(mock.buf_l[1].iter().all(|&x| (x - 0.5).abs() < 1e-4));
        assert!(mock.buf_r[1].iter().all(|&x| (x + 0.5).abs() < 1e-4));
        assert_eq!(mock.output_ready_calls, 2);

        // Verify latency change + reset notifications via asioMessage.
        mock.out_latency.store(256, Ordering::Release);
        assert_eq!(
            unsafe { (cb.asio_message)(K_ASIO_LATENCIES_CHANGED, 0, null_mut(), null_mut()) },
            1
        );
        assert!(SLOT.latencies_changed.swap(false, Ordering::Acquire));
        session.update_latency_meter();
        assert_eq!(ring.stats().device, Duration::from_micros(8000));

        assert_eq!(
            unsafe { (cb.asio_message)(K_ASIO_RESET_REQUEST, 0, null_mut(), null_mut()) },
            1
        );
        assert!(SLOT.reset_requested.swap(false, Ordering::Acquire));

        // Drop session -> must call stop -> disposeBuffers -> Release in exact order.
        drop(session);
        assert!(released.load(Ordering::Acquire));
        assert_eq!(SLOT.state.load(Ordering::Acquire), 0);
        assert_eq!(
            mock.calls,
            vec![
                "init",
                "getDriverName",
                "getChannels",
                "getSampleRate",
                "getBufferSize",
                "getChannelInfo",
                "getChannelInfo",
                "createBuffers",
                "getLatencies",
                "start",
                "getLatencies",
                "stop",
                "disposeBuffers",
                "release",
            ]
        );
    }

    #[test]
    fn mock_com_init_failure_releases_without_disposing_buffers() {
        let _slot_guard = TEST_SLOT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        #[repr(C)]
        struct FailInitMock {
            vtable: *const IAsioVtable,
            released: Arc<AtomicBool>,
            disposed: Arc<AtomicBool>,
        }
        unsafe extern "system" fn fail_qi(
            _: *mut IAsio,
            _: *const GUID,
            _: *mut *mut c_void,
        ) -> HRESULT {
            HRESULT(0)
        }
        unsafe extern "system" fn fail_add_ref(_: *mut IAsio) -> u32 {
            1
        }
        unsafe extern "system" fn fail_release(this: *mut IAsio) -> u32 {
            let m = unsafe { &mut *this.cast::<FailInitMock>() };
            m.released.store(true, Ordering::Release);
            0
        }
        macro_rules! def_fail_init {
            ($abi:literal) => {
                unsafe extern $abi fn fail_init(_: *mut IAsio, _: *mut c_void) -> AsioBool {
                    ASIO_FALSE
                }
                unsafe extern $abi fn fail_err(_: *mut IAsio, s: *mut c_char) {
                    let msg = b"device busy\0";
                    unsafe {
                        std::ptr::copy_nonoverlapping(msg.as_ptr(), s.cast::<u8>(), msg.len());
                    }
                }
                unsafe extern $abi fn fail_dispose(this: *mut IAsio) -> AsioError {
                    let m = unsafe { &mut *this.cast::<FailInitMock>() };
                    m.disposed.store(true, Ordering::Release);
                    ASE_OK
                }
            };
        }
        #[cfg(target_arch = "x86")]
        def_fail_init!("thiscall");
        #[cfg(not(target_arch = "x86"))]
        def_fail_init!("system");

        static FAIL_VTABLE: IAsioVtable = IAsioVtable {
            query_interface: fail_qi,
            add_ref: fail_add_ref,
            release: fail_release,
            init: fail_init,
            get_error_message: fail_err,
            dispose_buffers: fail_dispose,
            ..MOCK_VTABLE
        };

        let released = Arc::new(AtomicBool::new(false));
        let disposed = Arc::new(AtomicBool::new(false));
        let mut mock = Box::new(FailInitMock {
            vtable: &FAIL_VTABLE,
            released: released.clone(),
            disposed: disposed.clone(),
        });
        let raw_ptr = (&mut *mock as *mut FailInitMock).cast::<IAsio>();
        let driver = unsafe { AsioDriver::from_raw(raw_ptr) }.unwrap();
        let err = unsafe {
            AsioSession::open_driver(
                driver,
                "Busy Interface".into(),
                GUID::zeroed(),
                null_mut(),
                Arc::new(Ring::new()),
            )
        }
        .err()
        .expect("init returning ASIOFalse must fail cleanly");
        assert!(err.contains("device busy"), "err={err}");
        assert!(released.load(Ordering::Acquire));
        assert!(!disposed.load(Ordering::Acquire));
    }

    #[test]
    fn teardown_timeout_poisons_slot_leaks_driver_and_refuses_reopen() {
        let _slot_guard = TEST_SLOT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        use std::sync::Condvar;

        #[repr(C)]
        struct HangMock {
            vtable: *const IAsioVtable,
            callbacks: Option<AsioCallbacks>,
            buf_l: [[f32; 64]; 2],
            buf_r: [[f32; 64]; 2],
            entered: Arc<(Mutex<bool>, Condvar)>,
            release_cb: Arc<(Mutex<bool>, Condvar)>,
            disposed: Arc<AtomicBool>,
            released: Arc<AtomicBool>,
        }

        unsafe extern "system" fn hang_qi(
            _: *mut IAsio,
            _: *const GUID,
            _: *mut *mut c_void,
        ) -> HRESULT {
            HRESULT(0)
        }
        unsafe extern "system" fn hang_add_ref(_: *mut IAsio) -> u32 {
            1
        }
        unsafe extern "system" fn hang_release(this: *mut IAsio) -> u32 {
            let m = unsafe { &mut *this.cast::<HangMock>() };
            m.released.store(true, Ordering::Release);
            0
        }
        macro_rules! def_hang_methods {
            ($abi:literal) => {
                unsafe extern $abi fn hang_init(_: *mut IAsio, _: *mut c_void) -> AsioBool {
                    ASIO_TRUE
                }
                unsafe extern $abi fn hang_name(_: *mut IAsio, s: *mut c_char) {
                    let bytes = b"Hang ASIO\0";
                    unsafe {
                        std::ptr::copy_nonoverlapping(bytes.as_ptr(), s.cast::<u8>(), bytes.len());
                    }
                }
                unsafe extern $abi fn hang_start(_: *mut IAsio) -> AsioError {
                    ASE_OK
                }
                unsafe extern $abi fn hang_stop(_: *mut IAsio) -> AsioError {
                    ASE_OK
                }
                unsafe extern $abi fn hang_channels(
                    _: *mut IAsio,
                    ins: *mut i32,
                    outs: *mut i32,
                ) -> AsioError {
                    unsafe {
                        *ins = 0;
                        *outs = 2;
                    }
                    ASE_OK
                }
                unsafe extern $abi fn hang_latencies(
                    _: *mut IAsio,
                    in_l: *mut i32,
                    out_l: *mut i32,
                ) -> AsioError {
                    unsafe {
                        *in_l = 0;
                        *out_l = 128;
                    }
                    ASE_OK
                }
                unsafe extern $abi fn hang_buf_size(
                    _: *mut IAsio,
                    min_s: *mut i32,
                    max_s: *mut i32,
                    pref_s: *mut i32,
                    gran: *mut i32,
                ) -> AsioError {
                    unsafe {
                        *min_s = 64;
                        *max_s = 64;
                        *pref_s = 64;
                        *gran = 0;
                    }
                    ASE_OK
                }
                unsafe extern $abi fn hang_get_rate(_: *mut IAsio, rate: *mut f64) -> AsioError {
                    unsafe { *rate = 32_000.0 };
                    ASE_OK
                }
                unsafe extern $abi fn hang_ch_info(
                    _: *mut IAsio,
                    info: *mut AsioChannelInfo,
                ) -> AsioError {
                    unsafe {
                        (*info).is_active = ASIO_TRUE;
                        (*info).sample_type = ASIO_ST_FLOAT32_LSB;
                    }
                    ASE_OK
                }
                unsafe extern $abi fn hang_create_buffers(
                    this: *mut IAsio,
                    infos: *mut AsioBufferInfo,
                    _: i32,
                    _: i32,
                    callbacks: *const AsioCallbacks,
                ) -> AsioError {
                    let m = unsafe { &mut *this.cast::<HangMock>() };
                    m.callbacks = Some(unsafe { *callbacks });
                    let slice = unsafe { std::slice::from_raw_parts_mut(infos, 2) };
                    slice[0].buffers[0] = m.buf_l[0].as_mut_ptr().cast::<c_void>();
                    slice[0].buffers[1] = m.buf_l[1].as_mut_ptr().cast::<c_void>();
                    slice[1].buffers[0] = m.buf_r[0].as_mut_ptr().cast::<c_void>();
                    slice[1].buffers[1] = m.buf_r[1].as_mut_ptr().cast::<c_void>();
                    ASE_OK
                }
                unsafe extern $abi fn hang_dispose(this: *mut IAsio) -> AsioError {
                    let m = unsafe { &mut *this.cast::<HangMock>() };
                    m.disposed.store(true, Ordering::Release);
                    ASE_OK
                }
                unsafe extern $abi fn hang_output_ready(this: *mut IAsio) -> AsioError {
                    let m = unsafe { &*this.cast::<HangMock>() };
                    {
                        let (lock, cv) = &*m.entered;
                        *lock.lock().unwrap() = true;
                        cv.notify_all();
                    }
                    let (lock, cv) = &*m.release_cb;
                    let mut done = lock.lock().unwrap();
                    while !*done {
                        done = cv.wait(done).unwrap();
                    }
                    ASE_OK
                }
            };
        }
        #[cfg(target_arch = "x86")]
        def_hang_methods!("thiscall");
        #[cfg(not(target_arch = "x86"))]
        def_hang_methods!("system");

        static HANG_VTABLE: IAsioVtable = IAsioVtable {
            query_interface: hang_qi,
            add_ref: hang_add_ref,
            release: hang_release,
            init: hang_init,
            get_driver_name: hang_name,
            start: hang_start,
            stop: hang_stop,
            get_channels: hang_channels,
            get_latencies: hang_latencies,
            get_buffer_size: hang_buf_size,
            get_sample_rate: hang_get_rate,
            get_channel_info: hang_ch_info,
            create_buffers: hang_create_buffers,
            dispose_buffers: hang_dispose,
            output_ready: hang_output_ready,
            ..MOCK_VTABLE
        };

        let entered = Arc::new((Mutex::new(false), Condvar::new()));
        let release_cb = Arc::new((Mutex::new(false), Condvar::new()));
        let disposed = Arc::new(AtomicBool::new(false));
        let released = Arc::new(AtomicBool::new(false));

        let mut mock = Box::new(HangMock {
            vtable: &HANG_VTABLE,
            callbacks: None,
            buf_l: [[0.0; 64]; 2],
            buf_r: [[0.0; 64]; 2],
            entered: entered.clone(),
            release_cb: release_cb.clone(),
            disposed: disposed.clone(),
            released: released.clone(),
        });

        let raw_ptr = (&mut *mock as *mut HangMock).cast::<IAsio>();
        let driver = unsafe { AsioDriver::from_raw(raw_ptr) }.unwrap();
        let mut session = unsafe {
            AsioSession::open_driver(
                driver,
                "Hang Mock".into(),
                GUID::zeroed(),
                null_mut(),
                Arc::new(Ring::new()),
            )
        }
        .expect("hang mock should open");
        session.drain_timeout = Duration::from_millis(40);
        let cb = mock.callbacks.expect("callbacks stored");

        // Start a callback that hangs inside `output_ready` while holding `CallbackGuard`.
        let cb_thread = std::thread::spawn(move || {
            unsafe { (cb.buffer_switch)(0, ASIO_TRUE) };
        });

        // Always unblock the hanging callback thread and reset the global `SLOT` on exit so
        // sibling tests in this process stay clean even if an assertion fails.
        struct CleanupGuard {
            release_cb: Arc<(Mutex<bool>, Condvar)>,
            cb_thread: Option<std::thread::JoinHandle<()>>,
        }
        impl Drop for CleanupGuard {
            fn drop(&mut self) {
                {
                    let (lock, cv) = &*self.release_cb;
                    *lock.lock().unwrap() = true;
                    cv.notify_all();
                }
                if let Some(t) = self.cb_thread.take() {
                    let _ = t.join();
                }
                let _owner = ASIO_OWNER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                SLOT.state.store(0, Ordering::Release);
                // SAFETY: callback thread joined and `ASIO_OWNER_LOCK` is held.
                unsafe {
                    *SLOT.render.get() = None;
                }
            }
        }
        let _cleanup = CleanupGuard {
            release_cb: release_cb.clone(),
            cb_thread: Some(cb_thread),
        };

        {
            let (lock, cv) = &*entered;
            let mut inside = lock.lock().unwrap();
            while !*inside {
                inside = cv.wait(inside).unwrap();
            }
        }

        // Teardown must time out, poison `SLOT`, skip `disposeBuffers`/`Release`, and preserve
        // `SLOT.render` so the still-running callback cannot UAF.
        drop(session);
        assert_ne!(
            SLOT.state.load(Ordering::Acquire) & POISONED_BIT,
            0,
            "teardown timeout must set POISONED_BIT"
        );
        assert!(
            !disposed.load(Ordering::Acquire),
            "disposeBuffers must NOT run while callback is in flight"
        );
        assert!(
            !released.load(Ordering::Acquire),
            "driver Release must NOT run while callback is in flight"
        );
        // SAFETY: reading the Option discriminant while the hanging callback only holds
        // `&mut RenderState` inside `Some` is safe once we check via `SLOT.in_render` / non-drop;
        // check `SLOT.in_render` is still true and `SLOT.state` holds refcount + POISONED_BIT.
        assert!(SLOT.in_render.load(Ordering::Acquire));
        assert!(SLOT.state.load(Ordering::Acquire) >= (POISONED_BIT | REF_STEP));

        // Subsequent ASIO opens must immediately refuse without touching `SLOT` or calling `init`.
        let second_released = Arc::new(AtomicBool::new(false));
        let mut second_mock = Box::new(MockAsio {
            vtable: &MOCK_VTABLE,
            calls: Vec::new(),
            callbacks: None,
            buf_l: [[0.0; 64]; 2],
            buf_r: [[0.0; 64]; 2],
            out_latency: AtomicI32::new(64),
            output_ready_calls: 0,
            released: second_released.clone(),
            sys_handle_seen: 0,
        });
        let second_ptr = (&mut *second_mock as *mut MockAsio).cast::<IAsio>();
        let second_driver = unsafe { AsioDriver::from_raw(second_ptr) }.unwrap();
        let err = unsafe {
            AsioSession::open_driver(
                second_driver,
                "Second ASIO".into(),
                GUID::zeroed(),
                null_mut(),
                Arc::new(Ring::new()),
            )
        }
        .err()
        .expect("poisoned slot must refuse subsequent ASIO opens");
        assert!(err.contains("poisoned"), "err={err}");
        assert!(second_released.load(Ordering::Acquire));
        assert_eq!(second_mock.calls, vec!["release"]);
    }

    #[test]
    fn delayed_startup_failure_transitions_to_wasapi_fallback() {
        let _slot_guard = TEST_SLOT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let ring = Arc::new(Ring::new());
        let control = Arc::new(Control::new(OutputOptions {
            asio: true,
            ..OutputOptions::default()
        }));
        let (tx, rx) = mpsc::channel();
        // Simulate `OPEN_WAIT` having already expired before the driver open returns `Err`.
        drop(rx);

        let mut attempts = 0usize;
        let outcome = unsafe {
            keep_with(
                &ring,
                &control,
                tx,
                Duration::from_millis(80),
                |_opts, _reopen| {
                    attempts += 1;
                    Err("ASIO driver timed out during init".into())
                },
                |_session, _opts| false,
            )
        };
        assert_eq!(outcome, KeepOutcome::FallbackToWasapi);
        assert_eq!(
            attempts, 1,
            "delayed startup failure must fall back instead of retrying ASIO forever"
        );
        assert!(control.asio_fallback.load(Ordering::Acquire));
    }

    #[test]
    fn stalled_callbacks_transition_to_wasapi_fallback() {
        let _slot_guard = TEST_SLOT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let released = Arc::new(AtomicBool::new(false));
        let mut mock = Box::new(MockAsio {
            vtable: &MOCK_VTABLE,
            calls: Vec::new(),
            callbacks: None,
            buf_l: [[0.0; 64]; 2],
            buf_r: [[0.0; 64]; 2],
            out_latency: AtomicI32::new(64),
            output_ready_calls: 0,
            released: released.clone(),
            sys_handle_seen: 0,
        });
        let raw_addr = (&mut *mock as *mut MockAsio) as usize;

        let ring = Arc::new(Ring::new());
        let control = Arc::new(Control::new(OutputOptions {
            asio: true,
            ..OutputOptions::default()
        }));
        let (tx, rx) = mpsc::channel();
        let (cb_tx, cb_rx) = mpsc::channel();

        let worker_ring = ring.clone();
        let open_ring = ring.clone();
        let worker_ctl = control.clone();
        let handle = std::thread::spawn(move || {
            let mut opened_once = false;
            unsafe {
                keep_with(
                    &worker_ring,
                    &worker_ctl,
                    tx,
                    Duration::from_millis(80),
                    move |_opts, _reopen| {
                        assert!(!opened_once, "stalled ASIO should fall back, not reopen");
                        opened_once = true;
                        let ptr = (raw_addr as *mut MockAsio).cast::<IAsio>();
                        let driver = AsioDriver::from_raw(ptr)?;
                        let session = AsioSession::open_driver(
                            driver,
                            "Stalling Mock".into(),
                            GUID::zeroed(),
                            null_mut(),
                            open_ring.clone(),
                        )?;
                        let cb = (*(raw_addr as *const MockAsio))
                            .callbacks
                            .expect("callbacks registered");
                        let _ = cb_tx.send(cb);
                        Ok(session)
                    },
                    |_session, _opts| false,
                )
            }
        });

        let first = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("mock ASIO opened");
        assert!(matches!(first, First::Opened(_)));
        let cb = cb_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("received ASIO callbacks");

        // Drive two callbacks cleanly, then stop firing to simulate a stalled driver.
        unsafe { (cb.buffer_switch)(0, ASIO_TRUE) };
        std::thread::sleep(Duration::from_millis(25));
        unsafe { (cb.buffer_switch)(1, ASIO_TRUE) };

        let outcome = handle.join().expect("worker exited cleanly");
        assert_eq!(outcome, KeepOutcome::FallbackToWasapi);
        assert!(control.asio_fallback.load(Ordering::Acquire));
        assert!(released.load(Ordering::Acquire));
    }

    #[test]
    fn failed_teardown_poisons_slot_and_tolerates_late_callback() {
        let _slot_guard = TEST_SLOT_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        #[repr(C)]
        struct FailTeardownMock {
            vtable: *const IAsioVtable,
            callbacks: Option<AsioCallbacks>,
            buf_l: [[f32; 64]; 2],
            buf_r: [[f32; 64]; 2],
            stop_rc: AsioError,
            dispose_rc: AsioError,
            disposed: Arc<AtomicBool>,
            released: Arc<AtomicBool>,
        }

        unsafe extern "system" fn ft_qi(
            _: *mut IAsio,
            _: *const GUID,
            _: *mut *mut c_void,
        ) -> HRESULT {
            HRESULT(0)
        }
        unsafe extern "system" fn ft_add_ref(_: *mut IAsio) -> u32 {
            1
        }
        unsafe extern "system" fn ft_release(this: *mut IAsio) -> u32 {
            let m = unsafe { &mut *this.cast::<FailTeardownMock>() };
            m.released.store(true, Ordering::Release);
            0
        }
        macro_rules! def_ft_methods {
            ($abi:literal) => {
                unsafe extern $abi fn ft_init(_: *mut IAsio, _: *mut c_void) -> AsioBool {
                    ASIO_TRUE
                }
                unsafe extern $abi fn ft_name(_: *mut IAsio, s: *mut c_char) {
                    let bytes = b"FailTeardown ASIO\0";
                    unsafe {
                        std::ptr::copy_nonoverlapping(bytes.as_ptr(), s.cast::<u8>(), bytes.len());
                    }
                }
                unsafe extern $abi fn ft_start(_: *mut IAsio) -> AsioError {
                    ASE_OK
                }
                unsafe extern $abi fn ft_stop(this: *mut IAsio) -> AsioError {
                    let m = unsafe { &*this.cast::<FailTeardownMock>() };
                    m.stop_rc
                }
                unsafe extern $abi fn ft_channels(
                    _: *mut IAsio,
                    ins: *mut i32,
                    outs: *mut i32,
                ) -> AsioError {
                    unsafe {
                        *ins = 0;
                        *outs = 2;
                    }
                    ASE_OK
                }
                unsafe extern $abi fn ft_latencies(
                    _: *mut IAsio,
                    in_l: *mut i32,
                    out_l: *mut i32,
                ) -> AsioError {
                    unsafe {
                        *in_l = 0;
                        *out_l = 128;
                    }
                    ASE_OK
                }
                unsafe extern $abi fn ft_buf_size(
                    _: *mut IAsio,
                    min_s: *mut i32,
                    max_s: *mut i32,
                    pref_s: *mut i32,
                    gran: *mut i32,
                ) -> AsioError {
                    unsafe {
                        *min_s = 64;
                        *max_s = 64;
                        *pref_s = 64;
                        *gran = 0;
                    }
                    ASE_OK
                }
                unsafe extern $abi fn ft_get_rate(_: *mut IAsio, rate: *mut f64) -> AsioError {
                    unsafe { *rate = 32_000.0 };
                    ASE_OK
                }
                unsafe extern $abi fn ft_ch_info(
                    _: *mut IAsio,
                    info: *mut AsioChannelInfo,
                ) -> AsioError {
                    unsafe {
                        (*info).is_active = ASIO_TRUE;
                        (*info).sample_type = ASIO_ST_FLOAT32_LSB;
                    }
                    ASE_OK
                }
                unsafe extern $abi fn ft_create_buffers(
                    this: *mut IAsio,
                    infos: *mut AsioBufferInfo,
                    _: i32,
                    _: i32,
                    callbacks: *const AsioCallbacks,
                ) -> AsioError {
                    let m = unsafe { &mut *this.cast::<FailTeardownMock>() };
                    m.callbacks = Some(unsafe { *callbacks });
                    let slice = unsafe { std::slice::from_raw_parts_mut(infos, 2) };
                    slice[0].buffers[0] = m.buf_l[0].as_mut_ptr().cast::<c_void>();
                    slice[0].buffers[1] = m.buf_l[1].as_mut_ptr().cast::<c_void>();
                    slice[1].buffers[0] = m.buf_r[0].as_mut_ptr().cast::<c_void>();
                    slice[1].buffers[1] = m.buf_r[1].as_mut_ptr().cast::<c_void>();
                    ASE_OK
                }
                unsafe extern $abi fn ft_dispose(this: *mut IAsio) -> AsioError {
                    let m = unsafe { &*this.cast::<FailTeardownMock>() };
                    m.disposed.store(true, Ordering::Release);
                    m.dispose_rc
                }
                unsafe extern $abi fn ft_output_ready(_: *mut IAsio) -> AsioError {
                    ASE_OK
                }
            };
        }
        #[cfg(target_arch = "x86")]
        def_ft_methods!("thiscall");
        #[cfg(not(target_arch = "x86"))]
        def_ft_methods!("system");

        static FT_VTABLE: IAsioVtable = IAsioVtable {
            query_interface: ft_qi,
            add_ref: ft_add_ref,
            release: ft_release,
            init: ft_init,
            get_driver_name: ft_name,
            start: ft_start,
            stop: ft_stop,
            get_channels: ft_channels,
            get_latencies: ft_latencies,
            get_buffer_size: ft_buf_size,
            get_sample_rate: ft_get_rate,
            get_channel_info: ft_ch_info,
            create_buffers: ft_create_buffers,
            dispose_buffers: ft_dispose,
            output_ready: ft_output_ready,
            ..MOCK_VTABLE
        };

        struct SlotReset;
        impl Drop for SlotReset {
            fn drop(&mut self) {
                reset_test_slot();
            }
        }

        for (label, stop_rc, dispose_rc, expect_disposed) in [
            ("stop failure", ASE_HW_MALFUNCTION, ASE_OK, false),
            ("disposeBuffers failure", ASE_OK, ASE_HW_MALFUNCTION, true),
        ] {
            let _reset = SlotReset;
            let disposed = Arc::new(AtomicBool::new(false));
            let released = Arc::new(AtomicBool::new(false));
            let mut mock = Box::new(FailTeardownMock {
                vtable: &FT_VTABLE,
                callbacks: None,
                buf_l: [[0.0; 64]; 2],
                buf_r: [[0.0; 64]; 2],
                stop_rc,
                dispose_rc,
                disposed: disposed.clone(),
                released: released.clone(),
            });

            let raw_ptr = (&mut *mock as *mut FailTeardownMock).cast::<IAsio>();
            let driver = unsafe { AsioDriver::from_raw(raw_ptr) }.unwrap();
            let session = unsafe {
                AsioSession::open_driver(
                    driver,
                    "FailTeardown".into(),
                    GUID::zeroed(),
                    null_mut(),
                    Arc::new(Ring::new()),
                )
            }
            .expect("mock should open");
            let cb = mock.callbacks.expect("callbacks stored");

            drop(session);

            assert_ne!(
                SLOT.state.load(Ordering::Acquire) & POISONED_BIT,
                0,
                "{label}: failed teardown must set POISONED_BIT"
            );
            assert_eq!(
                disposed.load(Ordering::Acquire),
                expect_disposed,
                "{label}: unexpected disposeBuffers state"
            );
            assert!(
                !released.load(Ordering::Acquire),
                "{label}: driver Release must be skipped when poisoned"
            );
            // SAFETY: serialized by `TEST_SLOT_LOCK`; no callback is running.
            assert!(
                unsafe { (*SLOT.render.get()).is_some() },
                "{label}: SLOT.render must remain preserved on failed teardown"
            );

            // A late callback firing after failed teardown must see POISONED_BIT and return
            // immediately without UAF or advancing callback_count.
            let before_cb = SLOT.callback_count.load(Ordering::Acquire);
            unsafe { (cb.buffer_switch)(0, ASIO_TRUE) };
            assert_eq!(SLOT.callback_count.load(Ordering::Acquire), before_cb);
            assert_eq!(SLOT.state.load(Ordering::Acquire), POISONED_BIT);

            // Subsequent `open_driver` must immediately refuse without touching `SLOT`.
            let second_released = Arc::new(AtomicBool::new(false));
            let mut second_mock = Box::new(MockAsio {
                vtable: &MOCK_VTABLE,
                calls: Vec::new(),
                callbacks: None,
                buf_l: [[0.0; 64]; 2],
                buf_r: [[0.0; 64]; 2],
                out_latency: AtomicI32::new(64),
                output_ready_calls: 0,
                released: second_released.clone(),
                sys_handle_seen: 0,
            });
            let second_ptr = (&mut *second_mock as *mut MockAsio).cast::<IAsio>();
            let second_driver = unsafe { AsioDriver::from_raw(second_ptr) }.unwrap();
            let err = unsafe {
                AsioSession::open_driver(
                    second_driver,
                    "Second ASIO".into(),
                    GUID::zeroed(),
                    null_mut(),
                    Arc::new(Ring::new()),
                )
            }
            .err()
            .expect("poisoned slot must refuse subsequent opens");
            assert!(err.contains("poisoned"), "{label}: err={err}");
            assert!(second_released.load(Ordering::Acquire));
            assert_eq!(second_mock.calls, vec!["release"]);
        }
    }

    #[test]
    fn pre_playback_reset_loop_falls_back_to_wasapi() {
        let _slot_guard = TEST_SLOT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let ring = Arc::new(Ring::new());
        let control = Arc::new(Control::new(OutputOptions {
            asio: true,
            ..OutputOptions::default()
        }));
        let (tx, rx) = mpsc::channel();
        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_worker = attempts.clone();

        let worker_ring = ring.clone();
        let open_ring = ring.clone();
        let worker_ctl = control.clone();
        let open_ctl = control.clone();
        let releases: Arc<Mutex<Vec<Arc<AtomicBool>>>> = Arc::new(Mutex::new(Vec::new()));
        let releases_worker = releases.clone();
        let handle = std::thread::spawn(move || {
            let mut mocks: Vec<Box<MockAsio>> = Vec::new();
            unsafe {
                keep_with(
                    &worker_ring,
                    &worker_ctl,
                    tx,
                    Duration::from_secs(2),
                    move |_opts, _reopen| {
                        attempts_worker.fetch_add(1, Ordering::AcqRel);
                        let released = Arc::new(AtomicBool::new(false));
                        releases_worker.lock().unwrap().push(released.clone());
                        let mock = Box::new(MockAsio {
                            vtable: &MOCK_VTABLE,
                            calls: Vec::new(),
                            callbacks: None,
                            buf_l: [[0.0; 64]; 2],
                            buf_r: [[0.0; 64]; 2],
                            out_latency: AtomicI32::new(64),
                            output_ready_calls: 0,
                            released,
                            sys_handle_seen: 0,
                        });
                        mocks.push(mock);
                        let ptr =
                            (&mut **mocks.last_mut().unwrap() as *mut MockAsio).cast::<IAsio>();
                        let driver = AsioDriver::from_raw(ptr)?;
                        let session = AsioSession::open_driver_with_control(
                            driver,
                            "ResetLoop Mock".into(),
                            GUID::zeroed(),
                            null_mut(),
                            open_ring.clone(),
                            Some(open_ctl.clone()),
                        )?;
                        // Request reset immediately before any `buffer_switch` callback fires.
                        let cb = (*(ptr.cast::<MockAsio>()))
                            .callbacks
                            .expect("callbacks stored");
                        let _ = (cb.asio_message)(K_ASIO_RESET_REQUEST, 0, null_mut(), null_mut());
                        Ok(session)
                    },
                    |_session, _opts| false,
                )
            }
        });

        let first = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("first open reported");
        assert!(matches!(first, First::Opened(_)));

        let outcome = handle.join().expect("worker exited cleanly");
        assert_eq!(outcome, KeepOutcome::FallbackToWasapi);
        assert_eq!(
            attempts.load(Ordering::Acquire),
            MAX_REOPEN_FAILURES as usize,
            "open->reset loop without audio callbacks must fall back after MAX_REOPEN_FAILURES"
        );
        assert!(
            releases
                .lock()
                .unwrap()
                .iter()
                .all(|r| r.load(Ordering::Acquire)),
            "every mock driver in the reset loop must be cleanly released"
        );
        assert!(control.asio_fallback.load(Ordering::Acquire));
        assert!(!control.asio_first_callback_seen.load(Ordering::Acquire));
        assert_eq!(SLOT.state.load(Ordering::Acquire), 0);
    }

    #[test]
    fn waiting_asio_opener_falls_back_without_poisoning_active_session() {
        let _slot_guard = TEST_SLOT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        struct SlotReset;
        impl Drop for SlotReset {
            fn drop(&mut self) {
                reset_test_slot();
            }
        }
        let _reset = SlotReset;

        let asio_opts = OutputOptions {
            asio: true,
            ..OutputOptions::default()
        };

        // 1. Open a healthy first ASIO session with `ctl1`.
        let released1 = Arc::new(AtomicBool::new(false));
        let mut mock1 = Box::new(MockAsio {
            vtable: &MOCK_VTABLE,
            calls: Vec::new(),
            callbacks: None,
            buf_l: [[0.0; 64]; 2],
            buf_r: [[0.0; 64]; 2],
            out_latency: AtomicI32::new(64),
            output_ready_calls: 0,
            released: released1.clone(),
            sys_handle_seen: 0,
        });
        let ring1 = Arc::new(Ring::new());
        let pcm = vec![[16_384i16, -16_384i16]; 1600];
        ring1.push(&pcm, false);
        let ctl1 = Arc::new(Control::new(asio_opts.clone()));
        let ptr1 = (&mut *mock1 as *mut MockAsio).cast::<IAsio>();
        let driver1 = unsafe { AsioDriver::from_raw(ptr1) }.unwrap();
        let session1 = unsafe {
            AsioSession::open_driver_with_control(
                driver1,
                "Active ASIO".into(),
                GUID::zeroed(),
                null_mut(),
                ring1,
                Some(ctl1.clone()),
            )
        }
        .expect("first ASIO session should open cleanly");
        assert!(ctl1.owns_asio_slot.load(Ordering::Acquire));
        assert!(!is_slot_poisoned());
        let cb1 = mock1.callbacks.expect("callbacks registered");
        unsafe { (cb1.buffer_switch)(0, ASIO_TRUE) };
        assert!(ctl1.asio_first_callback_seen.load(Ordering::Acquire));
        assert_eq!(SLOT.callback_count.load(Ordering::Acquire), 1);

        // 2. A second ASIO opener sees the slot busy immediately without hanging or poisoning.
        let released2 = Arc::new(AtomicBool::new(false));
        let mut mock2 = Box::new(MockAsio {
            vtable: &MOCK_VTABLE,
            calls: Vec::new(),
            callbacks: None,
            buf_l: [[0.0; 64]; 2],
            buf_r: [[0.0; 64]; 2],
            out_latency: AtomicI32::new(64),
            output_ready_calls: 0,
            released: released2.clone(),
            sys_handle_seen: 0,
        });
        let ctl2 = Arc::new(Control::with_asio_deadlines(
            asio_opts,
            Duration::from_millis(25),
            Duration::from_millis(25),
        ));
        let ptr2 = (&mut *mock2 as *mut MockAsio).cast::<IAsio>();
        let driver2 = unsafe { AsioDriver::from_raw(ptr2) }.unwrap();
        let err = unsafe {
            AsioSession::open_driver_with_control(
                driver2,
                "Second ASIO".into(),
                GUID::zeroed(),
                null_mut(),
                Arc::new(Ring::new()),
                Some(ctl2.clone()),
            )
        }
        .err()
        .expect("second ASIO opener must fail cleanly when slot is busy");
        assert!(err.contains("ASIO slot busy"), "err={err}");
        assert!(released2.load(Ordering::Acquire));
        assert_eq!(mock2.calls, vec!["release"]);
        assert!(!ctl2.owns_asio_slot.load(Ordering::Acquire));

        // 3. Even if the non-owning second opener hits its external progress deadline, it marks
        // fallback/dead on its own Control WITHOUT poisoning the active first session's slot.
        std::thread::sleep(Duration::from_millis(40));
        assert!(!ctl2.check_asio_progress_deadline(true));
        assert!(ctl2.asio_fallback.load(Ordering::Acquire));
        assert!(ctl2.stopping());
        assert!(
            !is_slot_poisoned(),
            "non-owning opener timeout must NOT poison active ASIO session"
        );
        assert_eq!(SLOT.state.load(Ordering::Acquire), ACTIVE_BIT);

        // 4. First session continues playing callbacks normally and tears down cleanly.
        unsafe { (cb1.buffer_switch)(1, ASIO_TRUE) };
        assert_eq!(SLOT.callback_count.load(Ordering::Acquire), 2);
        assert!(mock1.buf_l[1].iter().all(|&x| (x - 0.5).abs() < 1e-4));
        assert!(mock1.buf_r[1].iter().all(|&x| (x + 0.5).abs() < 1e-4));
        drop(session1);
        assert!(!ctl1.owns_asio_slot.load(Ordering::Acquire));
        assert_eq!(SLOT.state.load(Ordering::Acquire), 0);
        assert!(!is_slot_poisoned());
        assert!(released1.load(Ordering::Acquire));
    }
}
