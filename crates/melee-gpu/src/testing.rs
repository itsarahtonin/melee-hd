// SPDX-License-Identifier: GPL-3.0-or-later

//! The GPU for tests. Every test that draws gets its adapter, device or renderer here, so it
//! skips without a GPU and on a software adapter alike; `tests/gpu_tests.rs` checks that no test
//! in the workspace asks wgpu for an adapter or a device, or makes a renderer, any other way.
//!
//! A software adapter can't run them: WARP, the one CI's Windows runners (which have no GPU)
//! fall back to, gets gx.wgsl wrong. With the same commands and shader (FXC's) that a GPU draws
//! right and D3D12's debug layer finds nothing in, WARP's TEV stage loop leaves no mark
//! (corner_copies' red quad came out black; the loop bounded to one stage draws it), DXC's
//! version of the shader doesn't finish its first draw in 30 minutes, and the process crashes
//! inside d3d10warp.dll at random.
//!
//! A test process has one instance, one adapter and one device for each set of features tests
//! ask for ([`FeatureSet`]), all made together the first time a test asks for any of them, and
//! never dropped: tests share them, each with resources of its own. A device made per test
//! hung the tests about one run in ten at more than one test thread, on NVIDIA's Windows driver
//! (RTX 5070 Ti, driver 621.24): making a Vulkan device (`vkCreateDevice`) loads a
//! library while holding a lock of the driver's, and a thread that has used the driver takes
//! that lock as it ends, inside Windows' loader lock (the driver's `DLL_THREAD_DETACH`). One
//! test's device made as another test's thread ended (libtest ends a thread per test above one
//! test thread), or as an instance's GL thread ended (`wgpu-hal WGL Instance Thread`, one per
//! instance, which ends as the instance drops), deadlocked the two, and every thread that went
//! into the driver after them waited behind them. Made once at the start, before any thread has
//! used the driver, no device is made while such a thread ends.

use std::sync::OnceLock;

use crate::Renderer;

/// The sets of features tests make devices with: each its own device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeatureSet {
    /// Dual-source blending alone: the renderer without early depth testing (the TEV, clear
    /// and depth copy tests, which check the renderer's own depth test).
    Plain,
    /// [`Renderer::features`]: what [`Renderer::new`] asks for.
    Renderer,
    /// The player's (`present::Gpu::features` with its GPU timing on): early depth, the
    /// driver's pipeline cache and timestamps, where the adapter has them.
    Player,
}

const SETS: [FeatureSet; 3] = [FeatureSet::Plain, FeatureSet::Renderer, FeatureSet::Player];

impl FeatureSet {
    /// The features this set asks `adapter` for.
    pub fn features(self, adapter: &wgpu::Adapter) -> wgpu::Features {
        match self {
            FeatureSet::Plain => wgpu::Features::DUAL_SOURCE_BLENDING,
            FeatureSet::Renderer => Renderer::features(adapter),
            FeatureSet::Player => {
                crate::needs::REQUIRED
                    | (adapter.features()
                        & (crate::needs::OPTIONAL
                            | wgpu::Features::PIPELINE_CACHE
                            | wgpu::Features::TIMESTAMP_QUERY))
            }
        }
    }
}

/// The process's GPU, or why there's none.
struct Shared {
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    /// Each of [`SETS`]' devices, in its order, or why it couldn't be made.
    devices: Vec<Result<(wgpu::Device, wgpu::Queue), String>>,
    /// [`device_to_lose`]'s, taken once.
    to_lose: std::sync::Mutex<Option<Result<(wgpu::Device, wgpu::Queue), String>>>,
}

static SHARED: OnceLock<Result<Shared, String>> = OnceLock::new();

fn shared() -> Option<&'static Shared> {
    let shared = SHARED.get_or_init(|| {
        // As the player chooses (`WGPU_BACKEND=gl` takes GL's: the tests on GL).
        let (instance, adapter, _) = crate::needs::choose(None)?;
        let limits = crate::needs::limits(&adapter)?;
        let info = adapter.get_info();
        if crate::needs::software(&info) {
            return Err(format!("{} is a software adapter", info.name));
        }
        let make = |set: FeatureSet| {
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("melee-gpu tests"),
                required_features: set.features(&adapter),
                required_limits: limits.clone(),
                memory_hints: crate::needs::MEMORY_HINTS,
                ..Default::default()
            }))
            .map_err(|e| format!("no GPU device with {set:?}'s features ({e})"))
        };
        let devices = SETS.iter().map(|&set| make(set)).collect();
        let to_lose = std::sync::Mutex::new(Some(make(FeatureSet::Player)));
        Ok(Shared {
            instance,
            adapter,
            devices,
            to_lose,
        })
    });
    match shared {
        Ok(s) => Some(s),
        Err(e) => {
            eprintln!("skipped: {e}");
            None
        }
    }
}

/// The adapter the player and [`Renderer::new`] pick ([`crate::needs::choose`]: the
/// high-performance one, GL's where Vulkan, DX12 and Metal give none, or `WGPU_BACKEND`'s), or
/// `None`, noted on stderr, when there is none or it is a software adapter: the test skips.
pub fn adapter() -> Option<wgpu::Adapter> {
    shared().map(|s| s.adapter.clone())
}

/// [`adapter`] with the instance it came from, for a test that keeps both (the player's
/// `present::Gpu`), or `None` (skip).
pub fn instance_and_adapter() -> Option<(wgpu::Instance, wgpu::Adapter)> {
    shared().map(|s| (s.instance.clone(), s.adapter.clone()))
}

/// The device with `set`'s features on [`adapter`]'s adapter, and its queue, shared by every
/// test that asks for it; or `None`, noted on stderr (skip).
pub fn device(set: FeatureSet) -> Option<(wgpu::Device, wgpu::Queue)> {
    let s = shared()?;
    let at = SETS.iter().position(|&k| k == set).expect("a set of SETS");
    match &s.devices[at] {
        Ok(d) => Some(d.clone()),
        Err(e) => {
            eprintln!("skipped: {e}");
            None
        }
    }
}

/// A device of its own with [`FeatureSet::Player`]'s features, and its queue, for the one test
/// in the process that loses its device on purpose (`Device::destroy`): made with the others at
/// the start, and given once; `None` after, or (noted on stderr) where there's none (skip).
pub fn device_to_lose() -> Option<(wgpu::Device, wgpu::Queue)> {
    let s = shared()?;
    match s.to_lose.lock().unwrap_or_else(|p| p.into_inner()).take()? {
        Ok(d) => Some(d),
        Err(e) => {
            eprintln!("skipped: {e}");
            None
        }
    }
}

/// A renderer as [`Renderer::new`] makes it, on [`adapter`]'s adapter, or `None` (skip).
pub fn renderer() -> Option<Renderer> {
    let (device, queue) = device(FeatureSet::Renderer)?;
    Some(Renderer::with_device(device, queue))
}

/// A fragment shader body for [`write_preset`] that inverts the picture.
pub const INVERT_PRESET: &str = "FragColor = vec4(1.0 - texture(Source, vTexCoord).rgb, 1.0);";
/// A fragment shader body for [`write_preset`] that doesn't compile: the preset fails to load.
pub const BROKEN_PRESET: &str = "FragColor = not_a_function(Source);";

/// Writes a RetroArch preset of one pass, `dir/NAME.slangp`, whose fragment shader's `main` is
/// `body` (with `Source` and `vTexCoord`), drawn at the output's size: the presets the
/// Screen filter's tests load ([`INVERT_PRESET`], [`BROKEN_PRESET`]).
pub fn write_preset(dir: &std::path::Path, name: &str, body: &str) -> std::path::PathBuf {
    let shader = format!(
        "#version 450\n\
         layout(std140, set = 0, binding = 0) uniform UBO {{ mat4 MVP; }} global;\n\
         #pragma stage vertex\n\
         layout(location = 0) in vec4 Position;\n\
         layout(location = 1) in vec2 TexCoord;\n\
         layout(location = 0) out vec2 vTexCoord;\n\
         void main() {{ gl_Position = global.MVP * Position; vTexCoord = TexCoord; }}\n\
         #pragma stage fragment\n\
         layout(location = 0) in vec2 vTexCoord;\n\
         layout(location = 0) out vec4 FragColor;\n\
         layout(set = 0, binding = 2) uniform sampler2D Source;\n\
         void main() {{ {body} }}\n"
    );
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join(format!("{name}.slang")), shader).unwrap();
    let path = dir.join(format!("{name}.slangp"));
    std::fs::write(
        &path,
        format!(
            "shaders = 1\nshader0 = {name}.slang\nfilter_linear0 = false\nscale_type0 = viewport\n"
        ),
    )
    .unwrap();
    path
}
