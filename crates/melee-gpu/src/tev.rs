// SPDX-License-Identifier: GPL-3.0-or-later
// Shaders specialized by a uid of the TEV's configuration, made on threads of their own while
// the uber shader draws, after Dolphin's shader uids and its asynchronous shader compilation
// (PixelShaderGen, ShaderCache; GPL-2.0-or-later).

//! Specialized TEV shaders. gx.wgsl's fragment shader reads every register it needs from the
//! uniforms per pixel, and loops over the TEV's stages, switching on their inputs and indexing
//! arrays by what the registers say. A draw's uid is the registers' configuration bits (stage
//! count, each stage's inputs, operations, texture orders, swaps and konstant selections,
//! texture modes, alpha compare functions, fog and z texture modes, the EFB format) and its
//! mode; its shader is gx.wgsl with `bp` answering those bits as constants (the rest of each
//! register from the uniforms, as before) and the stage loop written out once per stage, so
//! the GPU's compiler folds the branches, switches and indexing away. Every value it computes is
//! the uber shader's for those registers, by construction: the same code reading the same
//! values (and in floating point, where folding a branch could let the compiler fuse across its
//! merge, gx.wgsl keeps it from: `opaque`). The uber shader draws until a uid's pipeline is
//! made, so nothing changes meanwhile.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::{Duration, Instant};

use rustc_hash::FxHashMap;

use crate::{PipelineKey, SharedPipelineCache, bits, ind_map, ind_stages, tev_order, tev_stages};

/// The registers whose configuration bits a uid holds. Draw-uniform wrap modes (`wrap_s`/`wrap_t`),
/// fog (`0xE8`, `0xF1`), epilogue flags (`0x41..=0x43`) and alpha compare opcodes (`0xF3`, reduced
/// to a single `can_discard` bit packed with `mode`) are read from uniforms per draw instead of
/// specializing separate shaders.
const RANGES: [(usize, usize); 7] = [
    (0x00, 0x00),
    (0x10, 0x1F),
    (0x25, 0x2F),
    (0x80, 0x83),
    (0xA0, 0xA3),
    (0xC0, 0xDF),
    (0xF5, 0xFD),
];

const N_REGS: usize = 77;

const REGS: [usize; N_REGS] = {
    let mut r = [0; N_REGS];
    let (mut i, mut n) = (0, 0);
    while i < RANGES.len() {
        let mut reg = RANGES[i].0;
        while reg <= RANGES[i].1 {
            r[n] = reg;
            n += 1;
            reg += 1;
        }
        i += 1;
    }
    assert!(n == N_REGS);
    r
};

/// The words a uid has: each of `REGS`' configuration bits, then the draw's mode and flags.
pub(crate) const UID_WORDS: usize = N_REGS + 1;

/// A mark at the start of a saved list of uids, which changes with what a uid holds.
pub(crate) const LIST_MARK: u32 = 0x5445_5602;

/// Whether the alpha compare functions and logic in BP `0xF3` can ever reject a fragment
/// (independent of the reference values in bits `0..16`). Returns `false` only when the
/// comparison is statically guaranteed to pass for every alpha and reference value, allowing
/// specialized shaders to omit `discard` and preserve full hardware early-Z.
pub(crate) fn alpha_ops_can_discard(at: u32) -> bool {
    let f0 = bits(at, 16, 3);
    let f1 = bits(at, 19, 3);
    let logic = bits(at, 22, 2);
    let c0 = match f0 {
        0 => Some(false),
        7 => Some(true),
        _ => None,
    };
    let c1 = match f1 {
        0 => Some(false),
        7 => Some(true),
        _ => None,
    };
    let always_pass = match (logic, c0, c1) {
        (0, Some(true), Some(true)) => true,
        (1, Some(true), _) | (1, _, Some(true)) => true,
        (2, Some(a), Some(b)) => a != b,
        (3, Some(a), Some(b)) => a == b,
        _ => false,
    };
    !always_pass
}

/// Which bits of each register the fragment shader specializes on, for the registers `REGS` holds:
/// active stages, inputs, operations, texture orders, indirect stages, swap tables, konstant
/// selections, texture filter/mip/diagonal-LOD modes, and z-texture format/op. Depends only on bits
/// it includes.
fn masks(bp: &[u32; 256]) -> [u32; 256] {
    let mut m = [0u32; 256];
    let genmode = bp[0x00];
    // Texture coordinates, stages, indirect stages.
    m[0x00] = 0x0007_3C0F;
    let ntex = bits(genmode, 0, 4);
    let nstages = tev_stages(bp);
    let nind = ind_stages(bp);
    let mut maps = 0u32;
    let mut swaps = 0u32;
    for n in 0..nstages {
        let shift = (n & 1) * 12;
        let tref = 0x28 + (n >> 1);
        m[tref] |= 0x3FF << shift;
        let order = tev_order(bp, n);
        let aenv = bp[0xC1 + 2 * n];
        m[0x10 + n] = 0x1F_FFFF;
        m[0xC0 + 2 * n] = 0xFF_FFFF;
        m[0xC1 + 2 * n] = 0xFF_FFFF;
        if bits(order, 6, 1) != 0 {
            if ntex > 0 {
                maps |= 1 << bits(order, 0, 3);
            }
            swaps |= 1 << bits(aenv, 2, 2);
        }
        if bits(order, 7, 3) <= 1 {
            swaps |= 1 << bits(aenv, 0, 2);
        }
        m[0xF6 + (n >> 1)] |= 0x3FF << (4 + (n & 1) * 10);
    }
    for i in 0..nind {
        m[0x27] |= 0x3F << (6 * i);
        m[0x25 + (i >> 1)] |= 0xFF << ((i & 1) * 8);
        maps |= 1 << ind_map(bp, i);
    }
    for t in 0..4 {
        if swaps & 1 << t != 0 {
            m[0xF6 + 2 * t] |= 0xF;
            m[0xF7 + 2 * t] |= 0xF;
        }
    }
    for map in 0..8 {
        if maps & 1 << map != 0 {
            // Filters and diagonal lod; wrap modes and lod bias are read uniformly per draw.
            m[0x80 + (map & 3) + if map >= 4 { 0x20 } else { 0 }] = 0x1F0;
        }
    }
    // The z texture's format and operation.
    m[0xF5] = 0xF;
    m
}

/// A TEV configuration, as a draw's registers and mode give it.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct Uid(pub(crate) [u32; UID_WORDS]);

impl Uid {
    pub(crate) fn of(bp: &[u32; 256], mode: u32) -> Uid {
        let m = masks(bp);
        let mut w = [0; UID_WORDS];
        for (w, &r) in w.iter_mut().zip(&REGS) {
            *w = bp[r] & m[r];
        }
        let can_discard = mode == crate::MODE_DRAW && alpha_ops_can_discard(bp[0xF3]);
        w[N_REGS] = mode | (u32::from(can_discard) << 8);
        Uid(w)
    }

    pub(crate) fn mode(&self) -> u32 {
        self.0[N_REGS] & 0xFF
    }

    pub(crate) fn can_discard(&self) -> bool {
        (self.0[N_REGS] >> 8) != 0
    }

    /// A uid from saved words, if they're one (`of` would give it back).
    pub(crate) fn from_words(w: &[u32]) -> Option<Uid> {
        let w: [u32; UID_WORDS] = w.try_into().ok()?;
        let raw = w[N_REGS];
        let mode = raw & 0xFF;
        let flags = raw >> 8;
        if flags > 1 || (flags != 0 && mode != crate::MODE_DRAW) {
            return None;
        }
        let mut bp = [0; 256];
        for (&v, &r) in w.iter().zip(&REGS) {
            bp[r] = v;
        }
        bp[0xF3] = if flags != 0 { 0 } else { 0x3F_0000 };
        let uid = Uid(w);
        // A clear's has no register (`clear_uid`); the debugging silhouettes' none.
        let valid_mode = match mode {
            crate::MODE_DRAW | crate::MODE_DEPTH_ONLY => true,
            crate::MODE_CLEAR => uid == clear_uid(),
            _ => false,
        };
        (valid_mode && Uid::of(&bp, mode) == uid).then_some(uid)
    }

    /// Whether any regular TEV stage in this uid samples a texture with linear minification
    /// filtering (so anisotropic filtering changes the shader).
    pub(crate) fn has_min_linear(&self) -> bool {
        let mut bp = [0; 256];
        for (&v, &r) in self.0.iter().zip(&REGS) {
            bp[r] = v;
        }
        crate::tev_gen::has_min_linear(&bp, self.mode())
    }

    #[cfg(test)]
    pub(crate) fn source(&self, early_z: bool, aniso: bool) -> String {
        self.source_for(early_z, aniso, false)
    }

    /// The specialized shader's source: minimal fragment-only WGSL emitted for this
    /// configuration's active stages, texture maps, sampling modes, indirect stages, alpha test,
    /// z texture, fog and epilogue.
    pub(crate) fn source_for(&self, early_z: bool, aniso: bool, keep_varyings: bool) -> String {
        let mut bp = [0; 256];
        for (&v, &r) in self.0.iter().zip(&REGS) {
            bp[r] = v;
        }
        crate::tev_gen::generate(
            &bp,
            self.mode(),
            self.can_discard(),
            early_z,
            aniso,
            keep_varyings,
        )
    }
}

/// Compiles a specialized fragment shader's WGSL (`fs_main` only) to SPIR-V so Vulkan's
/// `create_shader_module_passthrough` creates a raw `VkShaderModule` without wgpu keeping naga's
/// IR and validation tables alive inside every `RenderPipeline`.
///
/// Gated off Apple targets where `wgpu` uses Metal only and `naga::back::spv` is not enabled in
/// standalone `melee-gpu` builds.
#[cfg(not(target_vendor = "apple"))]
fn compile_fragment_spirv(
    source: &str,
    checks: wgpu::ShaderRuntimeChecks,
) -> Result<Vec<u32>, String> {
    use wgpu::naga::{
        ShaderStage,
        back::spv,
        front::wgsl,
        proc::{BoundsCheckPolicies, BoundsCheckPolicy},
        valid::{Capabilities, ValidationFlags, Validator},
    };
    let module = wgsl::parse_str(source).map_err(|e| e.emit_to_string(source))?;
    let info = Validator::new(
        ValidationFlags::all(),
        Capabilities::DUAL_SOURCE_BLENDING | Capabilities::EARLY_DEPTH_TEST,
    )
    .validate(&module)
    .map_err(|e| e.emit_to_string(source))?;
    let capabilities = [
        spv::Capability::Shader,
        spv::Capability::Matrix,
        spv::Capability::Sampled1D,
        spv::Capability::Image1D,
        spv::Capability::ImageQuery,
        spv::Capability::DerivativeControl,
        spv::Capability::StorageImageExtendedFormats,
    ]
    .into_iter()
    .collect();
    let policy = if checks.bounds_checks {
        BoundsCheckPolicy::Restrict
    } else {
        BoundsCheckPolicy::Unchecked
    };
    let options = spv::Options {
        lang_version: (1, 0),
        flags: spv::WriterFlags::empty(),
        capabilities: Some(capabilities),
        bounds_check_policies: BoundsCheckPolicies {
            index: policy,
            buffer: policy,
            image_load: policy,
            binding_array: BoundsCheckPolicy::Unchecked,
        },
        zero_initialize_workgroup_memory: spv::ZeroInitializeWorkgroupMemoryMode::None,
        force_loop_bounding: checks.force_loop_bounding,
        emit_int_div_checks: checks.int_div_checks,
        ..spv::Options::default()
    };
    let pipeline_options = spv::PipelineOptions {
        shader_stage: ShaderStage::Fragment,
        entry_point: "fs_main".to_owned(),
    };
    spv::write_vec(&module, &info, &options, Some(&pipeline_options)).map_err(|e| format!("{e}"))
}

/// Returns freed glibc heap pages to the OS after transient shader-compile bursts finish on
/// background threads (never called on the frame-drawing thread).
pub(crate) fn trim_heap() {
    #[cfg(target_env = "gnu")]
    unsafe {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> std::ffi::c_int;
        }
        let _ = malloc_trim(0);
    }
}

/// How draws get their specialized shaders (`MELEE_TEV`): never (`0`), made on threads of
/// their own while the uber shader draws (the default), or made as a draw first needs them,
/// waiting (`sync`), so every draw has its own: for checking them against the uber shader.
/// On GL, `Serial` (`serial`): the uber shader alone, as `0`, each of its pipelines made where a
/// draw first needs it and none for the saved lists ahead of the draws (see
/// [`TevMode::for_device`]: on GL the specialized shaders draw wrong).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TevMode {
    Off,
    Async,
    Sync,
    Serial,
}

impl TevMode {
    pub fn from_env() -> TevMode {
        Self::env().unwrap_or(TevMode::Async)
    }

    fn env() -> Option<TevMode> {
        match std::env::var("MELEE_TEV").as_deref() {
            Ok("0" | "off") => Some(TevMode::Off),
            Ok("sync") => Some(TevMode::Sync),
            Ok("serial") => Some(TevMode::Serial),
            Ok("async") => Some(TevMode::Async),
            _ => None,
        }
    }

    /// The mode for a renderer on `device`: `MELEE_TEV`'s, else `Serial` on GL, else `Async`.
    /// On GL ([`crate::needs::serial`]) no pipeline may be made on a thread beside the one
    /// drawing, and the specialized shaders draw wrong: as naga writes them in GLSL, NVIDIA's GL
    /// driver drew 13 of `tev_tests`' 48 random configurations otherwise than Vulkan (up to the
    /// whole quad, by up to 255 levels; from the uber shader, which GL draws as Vulkan does
    /// to the pixel but for three pixels one level apart). Specialized without the stages
    /// written out, its fragment shader is too long for the driver ("too many instructions").
    pub fn for_device(device: &wgpu::Device) -> TevMode {
        Self::env().unwrap_or(if crate::needs::serial(device) {
            TevMode::Serial
        } else {
            TevMode::Async
        })
    }

    /// Whether draws get specialized shaders: all but `Off` and `Serial`, which draw with the
    /// uber shader alone.
    pub fn specializes(self) -> bool {
        !matches!(self, TevMode::Off | TevMode::Serial)
    }
}

/// What making a pipeline takes: the device and what every pipeline shares.
#[derive(Clone)]
pub(crate) struct Maker {
    pub device: wgpu::Device,
    pub layout: wgpu::PipelineLayout,
    pub cache: SharedPipelineCache,
    pub samples: u32,
    pub checks: wgpu::ShaderRuntimeChecks,
    /// Hand compiled SPIR-V directly to Vulkan via `PASSTHROUGH_SHADERS`, avoiding wgpu's
    /// retention of each specialized shader's naga IR inside its `RenderPipeline`.
    pub passthrough: bool,
    /// gx.wgsl's module, the uber shader's pipelines' (`UBER` jobs) and every specialized
    /// pipeline's vertex stage.
    pub uber: wgpu::ShaderModule,
    /// gx.wgsl with its fragment shader promising depth_greater, for the early z pipelines:
    /// where the device has `SHADER_EARLY_DEPTH_TEST` (Vulkan), the EFB has one sample a pixel
    /// and `MELEE_EARLY_Z` isn't 0.
    pub uber_early: Option<wgpu::ShaderModule>,
    /// Serialize the first pipeline build per shader module (DX12): wgpu-hal's DX12 shader cache
    /// unlocks before calling FXC, so concurrent builds sharing a module (such as uber pipelines
    /// or multiple keys sharing a uid) would otherwise each run FXC from scratch.
    pub dedup_shader_compile: bool,
    /// Keep every `Varyings` channel live in specialized fragment shaders on Metal so the
    /// vertex+fragment pipeline linker allocates the same stage-in interpolator layout as
    /// `gx.wgsl`. Without this, Apple Silicon's Metal compiler dead-strips unused channels and
    /// interpolates triangle-edge derivatives differently from the uber shader.
    pub keep_varyings: bool,
}

impl Maker {
    fn module(&self, uid: &Uid, early_z: bool, aniso: bool) -> wgpu::ShaderModule {
        let source = uid.source_for(early_z, aniso, self.keep_varyings);
        #[cfg(not(target_vendor = "apple"))]
        if self.passthrough {
            match compile_fragment_spirv(&source, self.checks) {
                Ok(spv) => {
                    // SAFETY: `spv` was just parsed and validated with `ValidationFlags::all()` for
                    // `gx.wgsl`'s single fragment entry point `fs_main`.
                    return unsafe {
                        self.device.create_shader_module_passthrough(
                            wgpu::ShaderModuleDescriptorPassthrough {
                                entry_points: std::borrow::Cow::Borrowed(&[
                                    wgpu::PassthroughShaderEntryPoint {
                                        name: std::borrow::Cow::Borrowed("fs_main"),
                                        workgroup_size: (0, 0, 0),
                                    },
                                ]),
                                label: Some("gx specialized"),
                                spirv: Some(std::borrow::Cow::Borrowed(&spv)),
                                ..Default::default()
                            },
                        )
                    };
                }
                Err(e) => {
                    static LOGGED: std::sync::atomic::AtomicBool =
                        std::sync::atomic::AtomicBool::new(false);
                    if !LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                        eprintln!("specialized SPIR-V compile failed, falling back to WGSL: {e}");
                    }
                }
            }
        }
        // SAFETY: as gx.wgsl's own module (`Renderer::with_device_efb`): the specialized source
        // has no loops of its own.
        unsafe {
            self.device.create_shader_module_trusted(
                wgpu::ShaderModuleDescriptor {
                    label: Some("gx specialized"),
                    source: wgpu::ShaderSource::Wgsl(source.into()),
                },
                self.checks,
            )
        }
    }
}

/// A pipeline to make: a specialized one (`id` its `(uid, aniso)`'s), or the uber shader's (`id`
/// is `UBER`, `uid`/`aniso` unread).
struct Job {
    key: PipelineKey,
    id: u32,
    uid: Uid,
    aniso: bool,
}

struct Made {
    key: PipelineKey,
    id: u32,
    pipeline: wgpu::RenderPipeline,
    time: Duration,
}

enum WorkResult {
    Made(Made),
    Failed { key: PipelineKey, id: u32 },
}

/// Jobs waiting: the specialized pipelines draws asked for first; then, on no more than
/// [`uber_threads`] at once, the uber shader's that draws asked for and then those from a list;
/// then the specialized ones warming from a list. A draw is drawn meanwhile with whichever of
/// its two is made, or its specialized one made on the spot. An uber pipeline draws every TEV
/// configuration made for its key, so once a scene's are made no draw of it waits, whatever
/// configurations it comes to; they take the driver longest (seconds each with a cold cache),
/// so they take a third of the threads, and the lists' specialized pipelines the rest. Behind
/// the lists' 1,847 specialized ones, a cold first run's first frames waited for theirs
/// (docs/player.md, "Waits at startup").
#[derive(Default)]
struct Jobs {
    needed: VecDeque<Job>,
    warming: VecDeque<Job>,
    uber: VecDeque<Job>,
    later: VecDeque<Job>,
    /// Uber pipelines being made: no more than [`uber_threads`] at once, so a flush's
    /// specialized pipelines made on the spot find threads free (on the worker's NVIDIA driver
    /// an uber pipeline holds its thread 2 to 3 s with nothing cached).
    making_uber: usize,
    /// Jobs currently being made on the shader threads (used to trim transient compiler heaps
    /// once a batch drains).
    active: usize,
    /// Active [`ListsHeld`] guards `(id, remaining_through_allowance)`: while non-empty, the
    /// lists' jobs wait except up to `max_through()` specialized warming jobs let through by
    /// [`ListsHeld::after`]. Removing a guard drops its allowance so an early drop never leaks
    /// into a later full hold.
    holds: Vec<(u64, usize)>,
    next_hold_id: u64,
    /// Active unbounded `finish()` drains temporarily bypassing `holds` so draining while a
    /// caller retains a `ListsHeld` guard cannot deadlock.
    drain_bypass: usize,
    closed: bool,
    /// The threads take no job (tests: what a draw makes itself).
    paused: bool,
    /// Which jobs a thread takes wait before they're made (tests).
    #[cfg(test)]
    hold: Hold,
    /// The jobs held now (tests).
    #[cfg(test)]
    held_jobs: Vec<(PipelineKey, u32)>,
}

/// Which jobs the shader threads hold, taken and not made (tests): a stand-in for a driver that
/// takes long, until the test lets them go.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Hold {
    #[default]
    Nothing,
    /// The uber pipelines.
    Uber,
    /// Every pipeline.
    All,
}

#[cfg(test)]
impl Hold {
    fn holds(self, id: u32) -> bool {
        match self {
            Hold::Nothing => false,
            Hold::Uber => id == UBER,
            Hold::All => true,
        }
    }
}

/// How long a job is held at most, and how long a test waits for a thread at most: only a broken
/// test runs it out, however loaded the machine.
#[cfg(test)]
pub(crate) const HELD_AT_MOST: Duration = Duration::from_secs(300);

impl Jobs {
    fn is_held(&self) -> bool {
        !self.holds.is_empty() && self.drain_bypass == 0
    }

    fn max_through(&self) -> usize {
        self.holds.iter().map(|&(_, n)| n).max().unwrap_or(0)
    }

    fn next(&mut self) -> Option<Job> {
        if let Some(j) = self.needed.pop_front() {
            return Some(j);
        }
        if self.making_uber < uber_threads()
            && let Some(j) = (self.uber.pop_front())
                .or_else(|| (!self.is_held()).then(|| self.later.pop_front()).flatten())
        {
            self.making_uber += 1;
            return Some(j);
        }
        if self.is_held() {
            if self.max_through() == 0 {
                return None;
            }
            let j = self.warming.pop_front()?;
            for (_, n) in &mut self.holds {
                *n = n.saturating_sub(1);
            }
            return Some(j);
        }
        self.warming.pop_front()
    }

    /// Whether no queued job can run right now and no shader thread is still making one.
    fn drained(&self) -> bool {
        self.active == 0
            && self.needed.is_empty()
            && self.uber.is_empty()
            && ((self.is_held() && (self.max_through() == 0 || self.warming.is_empty()))
                || (self.warming.is_empty() && self.later.is_empty()))
    }

    /// Whether every queue (including held warming/later jobs) is completely empty and no worker
    /// thread is compiling a pipeline.
    fn fully_idle(&self) -> bool {
        self.active == 0
            && self.needed.is_empty()
            && self.uber.is_empty()
            && self.warming.is_empty()
            && self.later.is_empty()
    }
}

#[derive(Default)]
struct Queue {
    jobs: Mutex<Jobs>,
    cond: Condvar,
}

#[cfg(test)]
impl Queue {
    /// Holds a job just taken while [`Jobs::hold`] says so, [`HELD_AT_MOST`] at most.
    fn hold(&self, job: &Job) {
        let held = (job.key, job.id);
        let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        if !jobs.hold.holds(job.id) {
            return;
        }
        jobs.held_jobs.push(held);
        let (mut jobs, _) = self
            .cond
            .wait_timeout_while(jobs, HELD_AT_MOST, |j| j.hold.holds(held.1) && !j.closed)
            .unwrap_or_else(|e| e.into_inner());
        jobs.held_jobs.retain(|&h| h != held);
    }
}

/// Releases a shader worker's `active` (and `making_uber`) slot on normal completion or unwind.
struct ActiveJob<'a> {
    queue: &'a Queue,
    is_uber: bool,
    released: bool,
}

impl ActiveJob<'_> {
    fn finish(mut self) -> (bool, bool) {
        self.released = true;
        self.release()
    }

    fn release(&mut self) -> (bool, bool) {
        let mut jobs = self.queue.jobs.lock().unwrap_or_else(|e| e.into_inner());
        jobs.active = jobs.active.saturating_sub(1);
        if self.is_uber {
            jobs.making_uber = jobs.making_uber.saturating_sub(1);
            self.queue.cond.notify_all();
        }
        (jobs.drained(), jobs.fully_idle())
    }
}

impl Drop for ActiveJob<'_> {
    fn drop(&mut self) {
        if !self.released {
            let _ = self.release();
        }
    }
}

/// A renderer's lists' pipelines held back while it lives ([`crate::Renderer::hold_lists`]);
/// the draws' are made meanwhile. On the worker's NVIDIA driver, with nothing cached, the
/// transforms' compute pipelines took 10.9 s beside the lists' (3 s alone), so a first run's
/// first frames from power-on, past the boot's 7.4 s, waited 3 s for them; and a replay drawn
/// ahead while it plays made its pipelines no sooner than the replay got to them, beside them.
/// Any number may be held at once: the lists go on when the last goes.
pub struct ListsHeld {
    queue: Arc<Queue>,
    id: u64,
    active: bool,
    paused_allowance: usize,
}

impl ListsHeld {
    fn new(queue: Arc<Queue>) -> ListsHeld {
        Self::after(queue, 0)
    }

    /// A hold that lets the lists' first `n` specialized pipelines through, whatever holds them
    /// meanwhile (the transforms' too).
    fn after(queue: Arc<Queue>, n: usize) -> ListsHeld {
        let id = {
            let mut jobs = queue.jobs.lock().unwrap_or_else(|e| e.into_inner());
            let id = jobs.next_hold_id;
            jobs.next_hold_id = jobs.next_hold_id.wrapping_add(1);
            jobs.holds.push((id, n));
            id
        };
        if n > 0 {
            queue.cond.notify_all();
        }
        ListsHeld {
            queue,
            id,
            active: true,
            paused_allowance: 0,
        }
    }

    /// Temporarily releases this hold so queued warming jobs can make progress while the holder
    /// is idle (for example while replay draw-ahead waits paused). Preserves any remaining
    /// [`ListsHeld::after`] allowance for [`resume`](Self::resume). Safe to call repeatedly.
    pub fn pause(&mut self) {
        if !self.active {
            return;
        }
        let mut jobs = self.queue.jobs.lock().unwrap_or_else(|e| e.into_inner());
        self.paused_allowance = jobs
            .holds
            .iter()
            .find(|&&(id, _)| id == self.id)
            .map_or(0, |&(_, n)| n);
        jobs.holds.retain(|&(id, _)| id != self.id);
        drop(jobs);
        self.queue.cond.notify_all();
        self.active = false;
    }

    /// Re-engages a previously [`pause`](Self::pause)d hold, restoring its remaining allowance.
    /// Safe to call repeatedly.
    pub fn resume(&mut self) {
        if self.active {
            return;
        }
        let allowance = self.paused_allowance;
        let mut jobs = self.queue.jobs.lock().unwrap_or_else(|e| e.into_inner());
        let id = jobs.next_hold_id;
        jobs.next_hold_id = jobs.next_hold_id.wrapping_add(1);
        jobs.holds.push((id, allowance));
        drop(jobs);
        if allowance > 0 {
            self.queue.cond.notify_all();
        }
        self.id = id;
        self.active = true;
    }
}

impl Drop for ListsHeld {
    fn drop(&mut self) {
        self.pause();
    }
}

/// The threads that make the pipelines.
struct Workers {
    queue: Arc<Queue>,
    made: mpsc::Receiver<WorkResult>,
    threads: Vec<std::thread::JoinHandle<()>>,
}

impl Drop for Workers {
    /// Waits for the threads to end (a pipeline being made is finished first): each holds the
    /// device, and one left running could drop its last reference while the process exits. On
    /// Linux NVIDIA's driver then crashed in `vkDestroyDevice`, racing its own exit handlers.
    fn drop(&mut self) {
        self.queue
            .jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .closed = true;
        self.queue.cond.notify_all();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

/// Specialized pipelines made by any of one device's renderers, for the others to take as they
/// ask for them: the player's renderers (the menus' and each match's, made at its start) share
/// one, so a match's first frames draw with the pipelines the menus' renderer made from the
/// saved list during the boot and the menus, not with the uber shader while the match's own
/// threads make them again. A pipeline is what it's made for, its TEV configuration and its
/// samples a pixel; every renderer's bind group layouts are the same (wgpu dedups equal
/// layouts), so one renderer's pipeline draws with another's bind groups.
/// The uber shader's pipelines are shared the same way, by what each is made for and its samples.
#[derive(Clone, Default)]
pub struct SharedSpecialized(Arc<Mutex<SharedPipelines>>);

/// How many `(samples, aniso)` buckets `SharedSpecialized` keeps at once: toggling MSAA or
/// anisotropic filtering back and forth keeps the previous setting warm while evicting older
/// combinations instead of growing across all four.
const SHARED_BUCKETS: usize = 2;

/// The shared pipelines: the specialized ones by what each is made for, its TEV configuration,
/// its samples a pixel and whether anisotropic filtering is enabled; the uber shader's by what
/// each is made for and its samples.
#[derive(Default)]
struct SharedPipelines {
    specialized: FxHashMap<(PipelineKey, Uid, u32, bool), wgpu::RenderPipeline>,
    /// Most-recently-used `(samples, aniso)` buckets present in `specialized` (newest at back).
    buckets: Vec<(u32, bool)>,
    uber: FxHashMap<(PipelineKey, u32), wgpu::RenderPipeline>,
}

impl SharedPipelines {
    fn touch(&mut self, bucket: (u32, bool)) {
        if self.buckets.last() == Some(&bucket) {
            return;
        }
        self.buckets.retain(|&b| b != bucket);
        self.buckets.push(bucket);
        while self.buckets.len() > SHARED_BUCKETS {
            let gone = self.buckets.remove(0);
            self.specialized.retain(|&(_, _, s, a), _| (s, a) != gone);
        }
    }
}

impl SharedSpecialized {
    fn get(
        &self,
        key: PipelineKey,
        uid: Uid,
        samples: u32,
        aniso: bool,
    ) -> Option<wgpu::RenderPipeline> {
        let mut s = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let p = s.specialized.get(&(key, uid, samples, aniso)).cloned()?;
        s.touch((samples, aniso));
        Some(p)
    }

    fn put(&self, key: PipelineKey, uid: Uid, samples: u32, aniso: bool, p: &wgpu::RenderPipeline) {
        let mut s = self.0.lock().unwrap_or_else(|e| e.into_inner());
        s.touch((samples, aniso));
        s.specialized
            .entry((key, uid, samples, aniso))
            .or_insert_with(|| p.clone());
    }

    fn get_uber(&self, key: PipelineKey, samples: u32) -> Option<wgpu::RenderPipeline> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .uber
            .get(&(key, samples))
            .cloned()
    }

    fn put_uber(&self, key: PipelineKey, samples: u32, p: &wgpu::RenderPipeline) {
        let mut s = self.0.lock().unwrap_or_else(|e| e.into_inner());
        s.uber.entry((key, samples)).or_insert_with(|| p.clone());
    }

    /// The specialized pipelines held.
    pub fn len(&self) -> usize {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .specialized
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Key identifying a compiled specialized shader module: `(uid, early_z, aniso)`.
type ModuleKey = (Uid, bool, bool);

/// A shader module shared across threads while queued jobs still need it, with a per-module gate
/// so DX12 primes wgpu-hal's in-memory shader cache once rather than running FXC concurrently on
/// identical HLSL.
struct SharedModule {
    module: wgpu::ShaderModule,
    primed: Mutex<bool>,
}

/// Shared lazy slot for a shader module so concurrent workers building pipelines for the same
/// `(Uid, early_z, aniso)` compile the module once and share its DX12 compile gate.
type ModuleSlot = Arc<std::sync::OnceLock<Arc<SharedModule>>>;

/// Specialized shader modules cached only while other queued jobs still need the same
/// `(Uid, early_z, aniso)`. Once the last pending job for a key takes its slot, the entry is
/// evicted so idle renderers retain zero cached modules while in-flight workers still share the
/// same `ModuleSlot`.
#[derive(Default)]
struct ModuleCache {
    cached: FxHashMap<ModuleKey, ModuleSlot>,
    uses: FxHashMap<ModuleKey, usize>,
    /// Per-uber-variant DX12 compile-dedup gates (`[standard, early_z]`), kept out of `cached` so
    /// idle renderers retain zero cached modules.
    uber_primed: [Arc<Mutex<bool>>; 2],
}

impl ModuleCache {
    fn note_queued(&mut self, key: ModuleKey) {
        *self.uses.entry(key).or_insert(0) += 1;
    }

    fn cancel_queued(&mut self, key: ModuleKey) {
        if let Some(n) = self.uses.get_mut(&key) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                self.uses.remove(&key);
                self.cached.remove(&key);
            }
        }
    }

    /// Takes the shared module slot for `key`, decrementing its pending use count and evicting
    /// the map entry once no more queued jobs need `key`.
    fn take_slot(&mut self, key: ModuleKey) -> ModuleSlot {
        let left = match self.uses.get_mut(&key) {
            Some(n) => {
                *n = n.saturating_sub(1);
                *n
            }
            None => 0,
        };
        if left == 0 {
            self.uses.remove(&key);
            self.cached.remove(&key).unwrap_or_default()
        } else {
            self.cached.entry(key).or_default().clone()
        }
    }

    /// Returns an already-initialized shared module for `key` without blocking or modifying use
    /// counts (used by render-thread timeout retries so `THREAD_PATIENCE` can never stall behind
    /// an initializing worker).
    fn get_ready(&self, key: ModuleKey) -> Option<Arc<SharedModule>> {
        self.cached.get(&key)?.get().cloned()
    }

    #[cfg(test)]
    fn cached_len(&self) -> usize {
        self.cached.len()
    }
}

/// Modules shared across the shader threads while queued jobs still need them.
type Modules = Arc<Mutex<ModuleCache>>;

fn make_pipeline_dedup(
    maker: &Maker,
    cache: Option<&wgpu::PipelineCache>,
    key: PipelineKey,
    fragment: &wgpu::ShaderModule,
    primed: &Mutex<bool>,
    mode: SlotMode,
) -> wgpu::RenderPipeline {
    if maker.dedup_shader_compile {
        let guard = match mode {
            SlotMode::Blocking => Some(primed.lock().unwrap_or_else(|e| e.into_inner())),
            SlotMode::NonBlockingConsume | SlotMode::NonBlockingPeek => match primed.try_lock() {
                Ok(g) => Some(g),
                Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner()),
                Err(std::sync::TryLockError::WouldBlock) => None,
            },
        };
        if let Some(mut done) = guard {
            if !*done {
                let p = crate::make_pipeline(
                    &maker.device,
                    &maker.layout,
                    cache,
                    maker.samples,
                    key,
                    &maker.uber,
                    fragment,
                );
                *done = true;
                return p;
            }
            drop(done);
        }
    }
    crate::make_pipeline(
        &maker.device,
        &maker.layout,
        cache,
        maker.samples,
        key,
        &maker.uber,
        fragment,
    )
}

/// How [`make`] acquires a specialized shader module.
#[derive(Clone, Copy)]
enum SlotMode {
    /// Worker / `Sync` path: claim a queued slot and block in `OnceLock::get_or_init` so
    /// concurrent workers share one shader module and DX12 FXC gate.
    Blocking,
    /// Render-thread `make_now` popped a queued job: consume its use count and reuse the slot if
    /// already initialized, else compile directly without blocking on a potentially slow worker.
    NonBlockingConsume,
    /// Render-thread `make_now` timeout retry (worker already consumed the queued use): reuse an
    /// already-initialized module if present, else compile directly without touching `uses`.
    NonBlockingPeek,
}

fn make_checked(maker: &Maker, modules: &Modules, job: &Job, mode: SlotMode) -> WorkResult {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        make(maker, modules, job, mode)
    })) {
        Ok(made) => WorkResult::Made(made),
        Err(_) => WorkResult::Failed {
            key: job.key,
            id: job.id,
        },
    }
}

fn make(maker: &Maker, modules: &Modules, job: &Job, mode: SlotMode) -> Made {
    let start = Instant::now();
    let cache = match mode {
        SlotMode::Blocking => maker.cache.lease(),
        SlotMode::NonBlockingConsume | SlotMode::NonBlockingPeek => maker.cache.lease_loaded(),
    };
    let pipeline = if job.id == UBER {
        let early = maker.uber_early.is_some() && job.key.early_z;
        let fragment = match &maker.uber_early {
            Some(m) if early => m,
            _ => &maker.uber,
        };
        if maker.dedup_shader_compile {
            let primed = modules
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .uber_primed[usize::from(early)]
            .clone();
            make_pipeline_dedup(maker, cache.as_ref(), job.key, fragment, &primed, mode)
        } else {
            crate::make_pipeline(
                &maker.device,
                &maker.layout,
                cache.as_ref(),
                maker.samples,
                job.key,
                &maker.uber,
                fragment,
            )
        }
    } else {
        let mkey = (job.uid, job.key.early_z, job.aniso);
        let entry: Arc<SharedModule> = match mode {
            SlotMode::Blocking => {
                let slot = modules
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take_slot(mkey);
                slot.get_or_init(|| {
                    Arc::new(SharedModule {
                        module: maker.module(&job.uid, job.key.early_z, job.aniso),
                        primed: Mutex::new(false),
                    })
                })
                .clone()
            }
            SlotMode::NonBlockingConsume => {
                let slot = modules
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take_slot(mkey);
                if let Some(ready) = slot.get() {
                    ready.clone()
                } else {
                    // Keep the render thread's private module private: `OnceLock::set` can block
                    // behind a worker currently inside `get_or_init`.
                    Arc::new(SharedModule {
                        module: maker.module(&job.uid, job.key.early_z, job.aniso),
                        primed: Mutex::new(false),
                    })
                }
            }
            SlotMode::NonBlockingPeek => {
                let ready = modules
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get_ready(mkey);
                ready.unwrap_or_else(|| {
                    Arc::new(SharedModule {
                        module: maker.module(&job.uid, job.key.early_z, job.aniso),
                        primed: Mutex::new(false),
                    })
                })
            }
        };
        make_pipeline_dedup(
            maker,
            cache.as_ref(),
            job.key,
            &entry.module,
            &entry.primed,
            mode,
        )
    };
    drop(cache);
    Made {
        key: job.key,
        id: job.id,
        pipeline,
        time: start.elapsed(),
    }
}

/// The specialized pipelines: by `(uid, aniso)`, interned, and by what each pipeline is made for.
pub(crate) struct Specializer {
    pub mode: TevMode,
    pub maker: Maker,
    ids: FxHashMap<(Uid, bool), u32>,
    uids: Vec<(Uid, bool)>,
    /// Each pipeline asked for, once made.
    pipelines: FxHashMap<(PipelineKey, u32), Option<wgpu::RenderPipeline>>,
    /// The pipelines in the order they were first asked for: a saved list keeps it, so the
    /// next run makes first what it's likely to need first ([`Specializer::keys`]).
    order: Vec<(PipelineKey, u32)>,
    /// Pipelines warmed from the shipped list that no draw has asked for yet: not in `order`,
    /// so a saved list holds only what the player's own runs asked for and its own list held.
    unlisted: rustc_hash::FxHashSet<(PipelineKey, u32)>,
    /// The uber shader's pipelines asked for, by what each is made for: made, or being made on
    /// the threads (`Uber::pipeline` none). A draw whose uber pipeline isn't made yet never
    /// waits for it (a second or more on some drivers): its specialized pipeline is made on the
    /// spot instead ([`Specializer::make_now`]).
    uber: FxHashMap<PipelineKey, Uber>,
    /// `uber`'s keys in the order first asked for, as `order` keeps the specialized ones: a
    /// saved list keeps it ([`Specializer::uber_keys`]).
    uber_order: Vec<PipelineKey>,
    /// How many of `uber` aren't made yet (including lazy entries on `ahead` / `Serial`).
    uber_pending: usize,
    /// How many of `uber` actually have an in-flight/queued worker job (`finish()` waits on these).
    uber_queued: usize,
    /// How many specialized `pipelines` entries are still pending (`None`).
    specialized_pending: usize,
    /// Set if any background shader job panicked so `pipeline::ready` re-verifies every draw
    /// instead of trusting `uber_pending == 0`.
    had_failures: bool,
    /// Specialized `(PipelineKey, id)` pairs whose background compilation panicked, so later
    /// draws fall back to uber instead of re-queueing doomed compiles every frame.
    failed: rustc_hash::FxHashSet<(PipelineKey, u32)>,
    /// Uber `PipelineKey`s whose background compilation panicked, so later draws do not re-queue
    /// or re-attempt doomed synchronous compiles.
    failed_uber: rustc_hash::FxHashSet<PipelineKey>,
    workers: Option<Workers>,
    modules: Modules,
    /// Pipelines other renderers on the device made, and this one's for them.
    pub shared: Option<SharedSpecialized>,
    /// The renderer draws a scene's frames ahead, for the pipelines it makes for others
    /// ([`crate::Renderer::draw_ahead`]): it makes no uber pipeline.
    pub ahead: bool,
    pub stats: TevStats,
    /// The waits that ran out their limit ([`Specializer::finish_within`], tests).
    #[cfg(test)]
    pub(crate) ran_out: u32,
}

/// An uber pipeline asked for.
struct Uber {
    pipeline: Option<wgpu::RenderPipeline>,
    /// A draw asked for it (its job is among the needed, not a list's).
    needed: bool,
    /// Only the shipped list asked for it: a wait for the player's own lists doesn't wait for it.
    shipped: bool,
    /// Whether a worker job was queued for this entry.
    queued: bool,
}

/// What the specialized shaders have done.
#[derive(Clone, Copy, Debug, Default)]
pub struct TevStats {
    /// Distinct TEV configurations and pipelines asked for.
    pub configurations: usize,
    pub pipelines: usize,
    /// Pipelines made, and the time making them took (each on its own thread): in all, and
    /// the longest.
    pub made: u32,
    /// Pipelines taken from another renderer ([`SharedSpecialized`]), not made.
    pub shared: u32,
    pub compile: Duration,
    pub longest: Duration,
    /// Draw calls made with a specialized shader, and with the uber shader while one wasn't
    /// made yet.
    pub specialized_calls: u64,
    pub uber_calls: u64,
    /// Specialized pipelines a draw waited for, made on the spot because neither they nor the
    /// draw's uber pipeline were made ([`Specializer::make_now`]), and the time draws waited.
    pub on_the_spot: u32,
    pub waited: Duration,
    /// The uber shader's pipelines made, and those of them a draw waited for (only where
    /// nothing else can draw it: `MELEE_TEV=0` or `sync`, the debugging silhouettes).
    pub uber_made: u32,
    pub uber_waited: u32,
}

impl std::fmt::Display for TevStats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} pipelines for {} TEV configurations, {} made, {} shared, {:.1} ms each on average, {:.1} ms at most; draw calls {} specialized, {} uber while waiting",
            self.pipelines,
            self.configurations,
            self.made,
            self.shared,
            self.compile.as_secs_f64() * 1000.0 / f64::from(self.made.max(1)),
            self.longest.as_secs_f64() * 1000.0,
            self.specialized_calls,
            self.uber_calls
        )?;
        if self.on_the_spot > 0 {
            write!(
                f,
                "; {} made at their draw in {:.0} ms, its uber pipeline not made yet",
                self.on_the_spot,
                self.waited.as_secs_f64() * 1000.0
            )?;
        }
        Ok(())
    }
}

/// Whether `MELEE_TEV_STATS` asks for pipeline and startup timing logs.
pub(crate) fn stats_wanted() -> bool {
    std::env::var_os("MELEE_TEV_STATS").is_some()
}

impl Drop for Specializer {
    fn drop(&mut self) {
        if stats_wanted() {
            eprintln!("specialized shaders: {}", self.stats());
        }
        // Stop shader threads before dropping pipelines/modules and returning freed pages.
        self.workers.take();
        self.pipelines.clear();
        self.uber.clear();
        let mut m = self.modules.lock().unwrap_or_else(|e| e.into_inner());
        m.cached.clear();
        m.uses.clear();
        drop(m);
        trim_heap();
    }
}

/// The id of a draw that has no specialized shader: the uber shader always draws it.
pub(crate) const UBER: u32 = u32::MAX;

/// Who asks for a specialized pipeline: a draw, the player's saved list or the shipped list.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ask {
    Draw,
    Saved,
    Shipped,
}

/// The configuration of a clear drawn as a rectangle (its mode, no register read): its
/// specialized pipeline draws it where its uber pipeline isn't made yet.
pub(crate) fn clear_uid() -> Uid {
    Uid::of(&[0; 256], crate::MODE_CLEAR)
}

/// Threads making pipelines, which mostly wait on the driver's compiler: half the processor's
/// threads, 2 to 6 (`MELEE_TEV_THREADS` sets it). A cold driver cache takes the 1080 Ti's
/// driver 175 ms a pipeline, so the saved list's 700 take a minute on two.
pub(crate) fn threads() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("MELEE_TEV_THREADS")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|&n| n > 0)
            .unwrap_or_else(|| {
                std::thread::available_parallelism().map_or(2, |n| (n.get() / 2).clamp(2, 6))
            })
    })
}

/// How long a draw waits for the specialized pipelines it needs that the threads are already
/// making ([`Specializer::make_now`]) before it makes them itself too. A thread's pipeline can
/// take the driver far longer than the draw's own would: on the worker one warm power-on's
/// longest took 15 s, against 1 to 2 s for the others beside it and a few milliseconds alone.
pub(crate) const THREAD_PATIENCE: Duration = Duration::from_millis(250);

/// The most threads making uber pipelines at once: a third of them, at least one.
fn uber_threads() -> usize {
    (threads() / 3).max(1)
}

impl Specializer {
    pub(crate) fn new(mode: TevMode, maker: Maker) -> Specializer {
        Specializer {
            mode,
            maker,
            ids: FxHashMap::default(),
            uids: Vec::new(),
            pipelines: FxHashMap::default(),
            order: Vec::new(),
            unlisted: Default::default(),
            uber: FxHashMap::default(),
            uber_order: Vec::new(),
            uber_pending: 0,
            uber_queued: 0,
            specialized_pending: 0,
            had_failures: false,
            failed: Default::default(),
            failed_uber: Default::default(),
            workers: None,
            modules: Arc::default(),
            shared: None,
            ahead: false,
            stats: TevStats::default(),
            #[cfg(test)]
            ran_out: 0,
        }
    }

    fn workers(&mut self) -> &Workers {
        let maker = &self.maker;
        self.workers.get_or_insert_with(|| {
            let queue = Arc::new(Queue::default());
            let (tx, made) = mpsc::channel();
            let n = threads();
            // Construct the `Workers` guard before spawning so if a later thread spawn panics,
            // `Drop` closes the queue and joins every thread already started instead of leaking
            // detached threads holding GPU handles.
            let mut workers = Workers {
                queue: queue.clone(),
                made,
                threads: Vec::with_capacity(n),
            };
            for i in 0..n {
                let (queue, tx, maker, modules) = (
                    queue.clone(),
                    tx.clone(),
                    maker.clone(),
                    self.modules.clone(),
                );
                let thread = std::thread::Builder::new()
                    .name(format!("shaders {i}"))
                    .spawn(move || {
                        loop {
                            let job = {
                                let mut jobs = queue.jobs.lock().unwrap_or_else(|e| e.into_inner());
                                loop {
                                    if jobs.closed {
                                        return;
                                    }
                                    if !jobs.paused
                                        && let Some(j) = jobs.next()
                                    {
                                        jobs.active += 1;
                                        break j;
                                    }
                                    if jobs.fully_idle() && maker.cache.is_loaded() {
                                        // Hold the driver cache warm across a sustained quiet
                                        // window so mid-match shaders and render-thread compiles
                                        // never thrash disk reloads or run uncached, releasing it
                                        // once shader compilation truly settles.
                                        #[cfg(not(test))]
                                        const CACHE_IDLE_RELEASE: Duration =
                                            Duration::from_secs(15);
                                        #[cfg(test)]
                                        const CACHE_IDLE_RELEASE: Duration =
                                            Duration::from_millis(200);
                                        let (guard, timeout) = queue
                                            .cond
                                            .wait_timeout(jobs, CACHE_IDLE_RELEASE)
                                            .unwrap_or_else(|e| e.into_inner());
                                        jobs = guard;
                                        if timeout.timed_out()
                                            && !jobs.closed
                                            && jobs.fully_idle()
                                            && maker.cache.is_loaded()
                                        {
                                            drop(jobs);
                                            maker.cache.release_if_idle();
                                            jobs = queue
                                                .jobs
                                                .lock()
                                                .unwrap_or_else(|e| e.into_inner());
                                        }
                                        continue;
                                    }
                                    jobs = queue.cond.wait(jobs).unwrap_or_else(|e| e.into_inner());
                                }
                            };
                            let active = ActiveJob {
                                queue: &queue,
                                is_uber: job.id == UBER,
                                released: false,
                            };
                            #[cfg(test)]
                            queue.hold(&job);
                            let result = make_checked(&maker, &modules, &job, SlotMode::Blocking);
                            let (drained, _fully_idle) = active.finish();
                            if tx.send(result).is_err() {
                                return;
                            }
                            if drained {
                                trim_heap();
                            }
                        }
                    })
                    .expect("a shader thread");
                workers.threads.push(thread);
            }
            workers
        })
    }

    fn intern(&mut self, uid: Uid, aniso: bool) -> u32 {
        *self.ids.entry((uid, aniso)).or_insert_with(|| {
            self.uids.push((uid, aniso));
            self.uids.len() as u32 - 1
        })
    }

    fn note_result(&mut self, res: WorkResult) {
        match res {
            WorkResult::Made(made) => self.note(made),
            WorkResult::Failed { key, id } => self.note_failed(key, id),
        }
    }

    /// Clears a pending pipeline entry whose background compilation panicked and records it in the
    /// negative cache so `finish`, `make_now`, and future draws neither deadlock nor endlessly
    /// re-queue doomed compiles.
    fn note_failed(&mut self, key: PipelineKey, id: u32) {
        if id == UBER {
            // A duplicate worker failure arriving after a synchronous/retry compile already
            // succeeded must not blacklist the live pipeline.
            if self.uber.get(&key).is_some_and(|u| u.pipeline.is_some()) {
                return;
            }
            self.had_failures = true;
            self.failed_uber.insert(key);
            if let Some(u) = self.uber.remove(&key) {
                if u.pipeline.is_none() {
                    self.uber_pending = self.uber_pending.saturating_sub(1);
                }
                if u.queued {
                    self.uber_queued = self.uber_queued.saturating_sub(1);
                }
            }
            return;
        }
        if matches!(self.pipelines.get(&(key, id)), Some(Some(_))) {
            return;
        }
        self.had_failures = true;
        self.failed.insert((key, id));
        if matches!(self.pipelines.get(&(key, id)), Some(None)) {
            self.pipelines.remove(&(key, id));
            self.specialized_pending = self.specialized_pending.saturating_sub(1);
        }
    }

    pub(crate) fn is_failed(&self, key: PipelineKey, id: u32) -> bool {
        if id == UBER {
            self.failed_uber.contains(&key)
        } else {
            self.failed.contains(&(key, id))
        }
    }

    pub(crate) fn has_failed_uber(&self) -> bool {
        !self.failed_uber.is_empty()
    }

    pub(crate) fn specialized_pending(&self) -> bool {
        self.specialized_pending > 0
    }

    /// Keeps a pipeline made, here or on a thread; one made twice (on the spot while a thread
    /// made it too) keeps the first.
    fn note(&mut self, made: Made) {
        if made.id == UBER {
            self.failed_uber.remove(&made.key);
            if let Some(u) = self.uber.get_mut(&made.key) {
                if u.pipeline.is_some() {
                    return;
                }
                if let Some(s) = &self.shared {
                    s.put_uber(made.key, self.maker.samples, &made.pipeline);
                }
                u.pipeline = Some(made.pipeline);
                self.uber_pending = self.uber_pending.saturating_sub(1);
                if u.queued {
                    u.queued = false;
                    self.uber_queued = self.uber_queued.saturating_sub(1);
                }
                self.stats.uber_made += 1;
                return;
            }
            if let Some(s) = &self.shared {
                s.put_uber(made.key, self.maker.samples, &made.pipeline);
            }
            self.uber.insert(
                made.key,
                Uber {
                    pipeline: Some(made.pipeline),
                    needed: true,
                    shipped: false,
                    queued: false,
                },
            );
            if !self.uber_order.contains(&made.key) {
                self.uber_order.push(made.key);
            }
            self.stats.uber_made += 1;
            return;
        }
        self.failed.remove(&(made.key, made.id));
        if matches!(self.pipelines.get(&(made.key, made.id)), Some(Some(_))) {
            return;
        }
        let was_pending = matches!(self.pipelines.get(&(made.key, made.id)), Some(None));
        self.stats.made += 1;
        self.stats.compile += made.time;
        self.stats.longest = self.stats.longest.max(made.time);
        if let Some(s) = &self.shared {
            let (uid, aniso) = self.uids[made.id as usize];
            s.put(made.key, uid, self.maker.samples, aniso, &made.pipeline);
        }
        self.pipelines
            .insert((made.key, made.id), Some(made.pipeline));
        if was_pending {
            self.specialized_pending = self.specialized_pending.saturating_sub(1);
        }
    }

    /// The draw's specialized shader's id, its pipeline asked for if it hasn't been: made now
    /// with `Sync`, else on the threads, first among those waiting when `needed`.
    pub(crate) fn request(&mut self, key: PipelineKey, uid: Uid, aniso: bool, needed: bool) -> u32 {
        self.ask(key, uid, aniso, if needed { Ask::Draw } else { Ask::Saved })
    }

    /// [`Specializer::request`] for a pipeline of the shipped list: made on the threads after
    /// the saved list's, and kept out of the saved list until a draw asks for it.
    pub(crate) fn request_shipped(&mut self, key: PipelineKey, uid: Uid, aniso: bool) {
        self.ask(key, uid, aniso, Ask::Shipped);
    }

    fn ask(&mut self, key: PipelineKey, uid: Uid, aniso: bool, ask: Ask) -> u32 {
        if !self.mode.specializes() {
            return UBER;
        }
        let aniso = aniso && uid.has_min_linear();
        let id = self.intern(uid, aniso);
        if self.failed.contains(&(key, id)) {
            return UBER;
        }
        if self.pipelines.contains_key(&(key, id)) {
            if ask != Ask::Shipped && !self.unlisted.is_empty() && self.unlisted.remove(&(key, id))
            {
                self.order.push((key, id));
            }
            return id;
        }
        if ask == Ask::Shipped {
            self.unlisted.insert((key, id));
        } else {
            self.order.push((key, id));
        }
        if let Some(p) = self
            .shared
            .as_ref()
            .and_then(|s| s.get(key, uid, self.maker.samples, aniso))
        {
            self.stats.shared += 1;
            self.pipelines.insert((key, id), Some(p));
            return id;
        }
        self.pipelines.insert((key, id), None);
        self.specialized_pending += 1;
        let job = Job {
            key,
            id,
            uid,
            aniso,
        };
        if self.mode == TevMode::Sync {
            let res = make_checked(&self.maker, &self.modules, &job, SlotMode::NonBlockingPeek);
            self.note_result(res);
            return id;
        }
        self.modules
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .note_queued((uid, key.early_z, aniso));
        let w = self.workers();
        let mut jobs = w.queue.jobs.lock().unwrap_or_else(|e| e.into_inner());
        match ask {
            Ask::Draw => jobs.needed.push_back(job),
            Ask::Saved | Ask::Shipped => jobs.warming.push_back(job),
        }
        drop(jobs);
        w.queue.cond.notify_one();
        id
    }

    /// Asks for the uber shader's pipeline made for `key`: at once with `MELEE_TEV=0` or `sync`
    /// (where draws wait for theirs anyway), else on the threads (`Jobs`): after the specialized
    /// ones when a draw asks (`needed`), last when a list does.
    pub(crate) fn ask_uber(&mut self, key: PipelineKey, needed: bool) {
        self.ask_uber_from(key, needed, false);
    }

    /// [`Specializer::ask_uber`] for the shipped list's.
    pub(crate) fn ask_uber_shipped(&mut self, key: PipelineKey) {
        self.ask_uber_from(key, false, true);
    }

    fn ask_uber_from(&mut self, key: PipelineKey, needed: bool, shipped: bool) {
        if self.failed_uber.contains(&key) {
            return;
        }
        if let Some(u) = self.uber.get_mut(&key) {
            u.shipped &= shipped;
            if needed && !u.needed && u.pipeline.is_none() {
                u.needed = true;
                if let Some(w) = &self.workers {
                    let promoted = {
                        let mut jobs = w.queue.jobs.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(at) = jobs.later.iter().position(|j| j.key == key) {
                            let job = jobs.later.remove(at).expect("the job");
                            jobs.uber.push_back(job);
                            true
                        } else {
                            false
                        }
                    };
                    if promoted {
                        w.queue.cond.notify_one();
                    }
                }
            }
            return;
        }
        self.uber_order.push(key);
        let shared = self
            .shared
            .as_ref()
            .and_then(|s| s.get_uber(key, self.maker.samples));
        if shared.is_some() {
            self.uber.insert(
                key,
                Uber {
                    pipeline: shared,
                    needed,
                    shipped,
                    queued: false,
                },
            );
            return;
        }
        let will_queue = !self.ahead && self.mode == TevMode::Async;
        self.uber.insert(
            key,
            Uber {
                pipeline: None,
                needed,
                shipped,
                queued: will_queue,
            },
        );
        self.uber_pending += 1;
        // Drawing ahead (`ahead`): never made, its draws made with their specialized pipelines
        // (`ready`). Serial (GL): left for the draw that needs it, which makes it where it draws
        // (`ready`): a list's would hold GL's one context lock for minutes before the first
        // frame, and other threads wait on it for a second at most.
        if self.ahead || self.mode == TevMode::Serial {
            return;
        }
        if self.mode != TevMode::Async {
            self.uber_now(key);
            return;
        }
        self.uber_queued += 1;
        let job = Job {
            key,
            id: UBER,
            uid: Uid([0; UID_WORDS]),
            aniso: false,
        };
        let w = self.workers();
        let mut jobs = w.queue.jobs.lock().unwrap_or_else(|e| e.into_inner());
        if needed {
            jobs.uber.push_back(job);
        } else {
            jobs.later.push_back(job);
        }
        drop(jobs);
        w.queue.cond.notify_one();
    }

    /// Makes the uber pipeline for `key` here and now, if it isn't made: a draw that waits for
    /// it (`MELEE_TEV=0` or `sync`, or a draw only the uber shader draws).
    pub(crate) fn uber_now(&mut self, key: PipelineKey) {
        if self.failed_uber.contains(&key)
            || self.uber.get(&key).is_some_and(|u| u.pipeline.is_some())
        {
            return;
        }
        if let std::collections::hash_map::Entry::Vacant(e) = self.uber.entry(key) {
            e.insert(Uber {
                pipeline: None,
                needed: true,
                shipped: false,
                queued: false,
            });
            self.uber_order.push(key);
            self.uber_pending += 1;
        }
        let start = Instant::now();
        let job = Job {
            key,
            id: UBER,
            uid: Uid([0; UID_WORDS]),
            aniso: false,
        };
        // Wait on the uber compile gate when a worker is already compiling the same uber variant
        // so DX12 reuses the warmed cache instead of launching a redundant cold FXC compile.
        let res = make_checked(&self.maker, &self.modules, &job, SlotMode::Blocking);
        self.note_result(res);
        self.stats.uber_waited += 1;
        crate::made::add(crate::made::What::Pipeline, start);
    }

    /// The uber shader's pipeline made for `key`, once made.
    pub(crate) fn uber(&self, key: PipelineKey) -> Option<&wgpu::RenderPipeline> {
        self.uber.get(&key)?.pipeline.as_ref()
    }

    /// Whether any uber pipeline asked for isn't made yet.
    pub(crate) fn uber_pending(&self) -> bool {
        self.uber_pending > 0
    }

    /// Whether any background shader job failed since the last `pipeline::ready` scan.
    pub(crate) fn take_failures(&mut self) -> bool {
        std::mem::take(&mut self.had_failures)
    }

    /// Every uber pipeline asked for that hasn't failed compilation, in the order first asked for.
    pub(crate) fn uber_keys(&self) -> impl Iterator<Item = &PipelineKey> {
        self.uber_order
            .iter()
            .filter(|k| !self.failed_uber.contains(k))
    }

    /// Every uber pipeline key that failed compilation on this device.
    pub(crate) fn failed_uber_keys(&self) -> impl Iterator<Item = &PipelineKey> {
        self.failed_uber.iter()
    }

    /// Takes those of `want` (specialized pipelines asked for, not made) that another renderer
    /// on the device has made since ([`SharedSpecialized`]), out of `want`: a renderer that drew
    /// a scene's first frames ahead (the player's, before a replay's first frame) made them for
    /// this one, which asked for them before they were there, and would make them again at its
    /// draws.
    /// Returns those taken, whose jobs are left to drop.
    fn take_shared(
        &mut self,
        want: &mut rustc_hash::FxHashSet<(PipelineKey, u32)>,
    ) -> rustc_hash::FxHashSet<(PipelineKey, u32)> {
        let Some(s) = &self.shared else {
            return Default::default();
        };
        let samples = self.maker.samples;
        let taken: Vec<_> = want
            .iter()
            .filter_map(|&(key, id)| {
                let (uid, aniso) = self.uids[id as usize];
                let p = s.get(key, uid, samples, aniso)?;
                Some(((key, id), p))
            })
            .collect();
        self.stats.shared += taken.len() as u32;
        let mut keys = rustc_hash::FxHashSet::default();
        for (k, p) in taken {
            want.remove(&k);
            keys.insert(k);
            if matches!(self.pipelines.get(&k), Some(None)) {
                self.specialized_pending = self.specialized_pending.saturating_sub(1);
            }
            self.pipelines.insert(k, Some(p));
        }
        keys
    }

    /// Makes the specialized pipelines `wanted` names (each asked for, by what it's made for and
    /// its id) that aren't made, waiting for them: those a flush draws whose uber pipeline isn't
    /// made either. They're taken out of the queues and put first, so the threads make them
    /// beside this one, which makes any still waiting. A specialized shader takes the driver
    /// milliseconds where the uber shader can take seconds. Those a thread was already making
    /// it waits [`THREAD_PATIENCE`] for, then makes them too, never waiting on a thread's make
    /// however long the driver takes over it.
    pub(crate) fn make_now(&mut self, wanted: &[(PipelineKey, u32)]) {
        self.collect();
        let mut want: rustc_hash::FxHashSet<(PipelineKey, u32)> = wanted
            .iter()
            .copied()
            .filter(|w| w.1 != UBER && matches!(self.pipelines.get(w), Some(None)))
            .collect();
        if want.is_empty() {
            return;
        }
        let taken = self.take_shared(&mut want);
        let queue = self.workers.as_ref().map(|w| w.queue.clone());
        if want.is_empty() {
            // Their jobs go: made already.
            let mut dropped = Vec::new();
            if let Some(q) = &queue {
                let mut guard = q.jobs.lock().unwrap_or_else(|e| e.into_inner());
                let jobs = &mut *guard;
                for list in [&mut jobs.needed, &mut jobs.warming] {
                    list.retain(|j| {
                        if j.id != UBER && taken.contains(&(j.key, j.id)) {
                            dropped.push((j.uid, j.key.early_z, j.aniso));
                            false
                        } else {
                            true
                        }
                    });
                }
            }
            if !dropped.is_empty() {
                let mut m = self.modules.lock().unwrap_or_else(|e| e.into_inner());
                for k in dropped {
                    m.cancel_queued(k);
                }
            }
            return;
        }
        let start = Instant::now();
        let n = want.len();
        self.stats.on_the_spot += n as u32;
        if let Some(q) = &queue {
            let mut dropped = Vec::new();
            let mut guard = q.jobs.lock().unwrap_or_else(|e| e.into_inner());
            let jobs = &mut *guard;
            let mut ours = Vec::new();
            for list in [&mut jobs.needed, &mut jobs.warming] {
                let mut i = 0;
                while i < list.len() {
                    let j = &list[i];
                    if j.id != UBER && want.contains(&(j.key, j.id)) {
                        ours.push(list.remove(i).expect("a job"));
                    } else if j.id != UBER && taken.contains(&(j.key, j.id)) {
                        let removed = list.remove(i).expect("a job");
                        dropped.push((removed.uid, removed.key.early_z, removed.aniso));
                    } else {
                        i += 1;
                    }
                }
            }
            for j in ours.into_iter().rev() {
                jobs.needed.push_front(j);
            }
            drop(guard);
            if !dropped.is_empty() {
                let mut m = self.modules.lock().unwrap_or_else(|e| e.into_inner());
                for k in dropped {
                    m.cancel_queued(k);
                }
            }
            q.cond.notify_all();
        }
        // Until when the draw waits for those the threads are making (set when it first does);
        // none once it has waited that long.
        let mut patience: Option<Option<Instant>> = Some(None);
        loop {
            want.retain(|w| matches!(self.pipelines.get(w), Some(None)));
            if want.is_empty() {
                break;
            }
            // One still waiting is made here; with none, the threads are making them.
            let job = queue.as_ref().and_then(|q| {
                let mut jobs = q.jobs.lock().unwrap_or_else(|e| e.into_inner());
                let at = jobs
                    .needed
                    .iter()
                    .position(|j| j.id != UBER && want.contains(&(j.key, j.id)))?;
                jobs.needed.remove(at)
            });
            let made = match job {
                Some(j) => Some(make_checked(
                    &self.maker,
                    &self.modules,
                    &j,
                    SlotMode::NonBlockingConsume,
                )),
                None => match (&self.workers, &mut patience) {
                    (Some(w), Some(until)) => {
                        let until = *until.get_or_insert_with(|| Instant::now() + THREAD_PATIENCE);
                        match w
                            .made
                            .recv_timeout(until.saturating_duration_since(Instant::now()))
                        {
                            Ok(m) => Some(m),
                            Err(_) => {
                                patience = None;
                                continue;
                            }
                        }
                    }
                    _ => None,
                },
            };
            match made {
                Some(m) => self.note_result(m),
                None => {
                    // No threads (none were asked for), or those making the rest have taken
                    // longer than a draw waits for them: each made here too, the first made
                    // kept ([`Specializer::note`]).
                    for &(key, id) in &want {
                        self.collect();
                        if !matches!(self.pipelines.get(&(key, id)), Some(None)) {
                            continue;
                        }
                        let (uid, aniso) = self.uids[id as usize];
                        let job = Job {
                            key,
                            id,
                            uid,
                            aniso,
                        };
                        let res = make_checked(
                            &self.maker,
                            &self.modules,
                            &job,
                            SlotMode::NonBlockingPeek,
                        );
                        self.note_result(res);
                    }
                }
            }
        }
        self.stats.waited += start.elapsed();
        crate::made::add_n(crate::made::What::OnTheSpot, n as u64, start);
    }

    /// Whether the shader threads were started (tests).
    #[cfg(test)]
    pub(crate) fn threads_started(&self) -> bool {
        self.workers.is_some()
    }

    /// How many shader modules and pending module uses remain in the cache (tests).
    #[cfg(test)]
    pub(crate) fn module_cache_counts(&self) -> (usize, usize) {
        let m = self.modules.lock().unwrap_or_else(|e| e.into_inner());
        (m.cached_len(), m.uses.len())
    }

    /// How many uber pipelines the threads are making (tests).
    #[cfg(test)]
    pub(crate) fn making_uber(&self) -> usize {
        self.workers.as_ref().map_or(0, |w| {
            w.queue
                .jobs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .making_uber
        })
    }

    /// Holds the lists' pipelines back until what it returns is dropped ([`ListsHeld`]).
    pub(crate) fn hold_lists(&mut self) -> ListsHeld {
        ListsHeld::new(self.workers().queue.clone())
    }

    /// [`Specializer::hold_lists`], their first `n` specialized pipelines let through.
    pub(crate) fn hold_lists_after(&mut self, n: usize) -> ListsHeld {
        ListsHeld::after(self.workers().queue.clone(), n)
    }

    /// Whether the lists' pipelines are held back.
    pub(crate) fn lists_held(&self) -> bool {
        (self.workers.as_ref()).is_some_and(|w| {
            w.queue
                .jobs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_held()
        })
    }

    /// The jobs waiting: specialized pipelines, and uber ones (tests).
    #[cfg(test)]
    pub(crate) fn queued(&self) -> (usize, usize) {
        self.workers.as_ref().map_or((0, 0), |w| {
            let j = w.queue.jobs.lock().unwrap_or_else(|e| e.into_inner());
            (
                j.needed.len() + j.warming.len(),
                j.uber.len() + j.later.len(),
            )
        })
    }

    /// Pauses or resumes the threads (tests: what a flush makes itself).
    #[cfg(test)]
    pub(crate) fn pause(&mut self, paused: bool) {
        let w = self.workers();
        w.queue
            .jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .paused = paused;
        w.queue.cond.notify_all();
    }

    /// Holds the jobs the threads take before they're made, or lets them go (tests).
    #[cfg(test)]
    pub(crate) fn hold(&mut self, hold: Hold) {
        let w = self.workers();
        w.queue.jobs.lock().unwrap_or_else(|e| e.into_inner()).hold = hold;
        w.queue.cond.notify_all();
    }

    /// Whether a thread holds the job of this pipeline, taken and not made (tests).
    #[cfg(test)]
    pub(crate) fn holds(&self, key: PipelineKey, id: u32) -> bool {
        self.workers.as_ref().is_some_and(|w| {
            let jobs = w.queue.jobs.lock().unwrap_or_else(|e| e.into_inner());
            jobs.held_jobs.contains(&(key, id))
        })
    }

    /// Takes the pipelines the threads have made since.
    pub(crate) fn collect(&mut self) {
        loop {
            let next = self.workers.as_ref().and_then(|w| w.made.try_recv().ok());
            let Some(m) = next else { break };
            self.note_result(m);
        }
    }

    /// Waits for every pipeline asked for to be made, then counts the draw calls afresh: the
    /// end of a warm-up, after which no draw waits for its specialized shader unless its
    /// configuration is new.
    pub(crate) fn finish(&mut self) {
        self.finish_within(None, false);
    }

    /// [`Specializer::finish`], waiting at most `limit`: whether every pipeline was made. Those
    /// left go on being made in the order asked.
    /// With `own`, only the player's own: not those only the shipped list asked for.
    pub(crate) fn finish_within(&mut self, limit: Option<std::time::Duration>, own: bool) -> bool {
        struct DrainBypass(Arc<Queue>);
        impl Drop for DrainBypass {
            fn drop(&mut self) {
                let mut jobs = self.0.jobs.lock().unwrap_or_else(|e| e.into_inner());
                jobs.drain_bypass = jobs.drain_bypass.saturating_sub(1);
                drop(jobs);
                self.0.cond.notify_all();
            }
        }
        let _bypass = if limit.is_none() && !own {
            self.workers.as_ref().map(|w| {
                let q = w.queue.clone();
                q.jobs
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .drain_bypass += 1;
                q.cond.notify_all();
                DrainBypass(q)
            })
        } else {
            None
        };
        let end = limit.map(|l| std::time::Instant::now() + l);
        let mut done = true;
        while self.waiting(own) {
            let Some(w) = &self.workers else { break };
            let made = match end {
                None => w.made.recv().ok(),
                Some(end) => {
                    let left = end.saturating_duration_since(std::time::Instant::now());
                    match w.made.recv_timeout(left) {
                        Ok(m) => Some(m),
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            #[cfg(test)]
                            {
                                self.ran_out += 1;
                            }
                            done = false;
                            break;
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => None,
                    }
                }
            };
            match made {
                Some(m) => self.note_result(m),
                None => break,
            }
        }
        self.stats.specialized_calls = 0;
        self.stats.uber_calls = 0;
        done
    }

    /// Whether a pipeline asked for isn't made: with `own`, a specialized one the shipped list
    /// alone didn't ask for. Not the uber pipelines: a draw whose specialized pipeline is made
    /// never waits for its uber one, and with a cold driver cache a saved list's took seconds
    /// each, so a replay's wait ran its whole 3 s for them.
    fn waiting(&self, own: bool) -> bool {
        if !own {
            return self.uber_queued > 0 || self.specialized_pending > 0;
        }
        self.pipelines
            .iter()
            .any(|(k, p)| p.is_none() && !self.unlisted.contains(k))
    }

    /// How many specialized pipelines were asked for (a list's too).
    pub(crate) fn asked(&self) -> usize {
        self.pipelines.len()
    }

    /// How many pipelines were asked for, and how many of them are made.
    /// The shipped list's not counted until a draw asks for one.
    pub(crate) fn made_of(&self) -> (usize, usize) {
        let own = self
            .pipelines
            .iter()
            .filter(|(k, _)| !self.unlisted.contains(k));
        let (mut made, mut of) = (0, 0);
        for (_, p) in own {
            of += 1;
            made += usize::from(p.is_some());
        }
        (made, of)
    }

    /// The pipeline for a draw's specialized shader, once made.
    pub(crate) fn pipeline(&self, key: PipelineKey, id: u32) -> Option<&wgpu::RenderPipeline> {
        if id == UBER {
            return None;
        }
        self.pipelines.get(&(key, id))?.as_ref()
    }

    /// Every pipeline asked for that hasn't failed compilation, in the order first asked for:
    /// what it's made for (`PipelineKey::pack`), then its uid.
    pub(crate) fn keys(&self) -> Vec<Vec<u32>> {
        let mut seen = rustc_hash::FxHashSet::default();
        self.order
            .iter()
            .filter_map(|&(k, id)| {
                if self.failed.contains(&(k, id)) {
                    return None;
                }
                let uid = self.uids[id as usize].0;
                if !seen.insert((k, uid)) {
                    return None;
                }
                let mut v = k.pack().to_vec();
                v.extend_from_slice(&uid.0);
                Some(v)
            })
            .collect()
    }

    /// Every specialized pipeline key whose non-anisotropic variant failed compilation on this
    /// device, formatted like [`Self::keys`]. Because persisted pipeline lists store variant-
    /// neutral `(key, uid)` entries, anisotropic-only failures stay negative-cached in memory
    /// without evicting a working non-anisotropic key already saved on disk.
    pub(crate) fn failed_keys(&self) -> Vec<Vec<u32>> {
        let working: rustc_hash::FxHashSet<(PipelineKey, Uid)> = self
            .pipelines
            .iter()
            .filter_map(|(&(k, id), p)| {
                p.as_ref()
                    .and_then(|_| self.uids.get(id as usize).map(|u| (k, u.0)))
            })
            .collect();
        let mut seen = rustc_hash::FxHashSet::default();
        self.failed
            .iter()
            .filter_map(|&(k, id)| {
                let &(uid, aniso) = self.uids.get(id as usize)?;
                if aniso || working.contains(&(k, uid)) || !seen.insert((k, uid)) {
                    return None;
                }
                let mut v = k.pack().to_vec();
                v.extend_from_slice(&uid.0);
                Some(v)
            })
            .collect()
    }

    pub(crate) fn stats(&self) -> TevStats {
        TevStats {
            configurations: self.uids.len(),
            pipelines: self.pipelines.len(),
            ..self.stats
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(n: u32, id: u32) -> Job {
        Job {
            key: PipelineKey {
                blend: None,
                const_alpha: false,
                write_color: true,
                write_alpha: n.is_multiple_of(2),
                depth_compare: Some(n),
                depth_write: true,
                early_z: false,
                vertices: Default::default(),
            },
            id,
            uid: Uid([0; UID_WORDS]),
            aniso: false,
        }
    }

    /// The threads take a draw's specialized pipelines first; then, on a third of the threads at
    /// most, the uber pipelines draws asked for and then a list's; then a list's specialized
    /// ones. A cold first run's first frames waited behind the shipped list's 1,847 specialized
    /// pipelines for the uber ones that would have drawn them.
    #[test]
    fn the_threads_take_the_uber_pipelines_before_a_list_s_specialized_ones() {
        let mut jobs = Jobs::default();
        jobs.warming.extend([job(1, 1), job(2, 2)]);
        jobs.later.extend([job(3, UBER), job(4, UBER)]);
        jobs.uber.push_back(job(5, UBER));
        jobs.needed.push_back(job(6, 6));
        let order = |jobs: &mut Jobs, n: usize| -> Vec<u32> {
            (0..n)
                .map_while(|_| jobs.next())
                .map(|j| j.key.depth_compare.unwrap())
                .collect()
        };
        let cap = uber_threads();
        assert_eq!(
            order(&mut jobs, 1),
            [6],
            "a draw's specialized pipeline first"
        );
        let ubers = order(&mut jobs, cap.min(3));
        assert_eq!(ubers, [5, 3, 4][..cap.min(3)], "the uber pipelines next");
        assert_eq!(jobs.making_uber, ubers.len());
        // With a third of the threads making uber pipelines, the rest take the list's.
        jobs.making_uber = cap;
        let rest = order(&mut jobs, 2);
        assert_eq!(rest, [1, 2], "past the cap, a list's specialized ones");
        // One at a time, each finished before the next, so the cap never holds one back (with
        // two shader threads the cap is one, as on CI's runners).
        let left: Vec<u32> = (0..3)
            .map_while(|_| {
                jobs.making_uber = 0;
                jobs.next()
            })
            .map(|j| j.key.depth_compare.unwrap())
            .collect();
        assert_eq!(left, [5, 3, 4][cap.min(3)..], "the uber pipelines left");
    }

    /// A power-on's hold ([`ListsHeld::after`]) lets the lists' first specialized pipelines
    /// through, the transforms' hold too, and no more; their uber pipelines wait.
    #[test]
    fn a_hold_after_lets_the_lists_first_through() {
        let queue = Arc::new(Queue::default());
        let transforms = ListsHeld::new(queue.clone());
        let boot = ListsHeld::after(queue.clone(), 2);
        {
            let mut jobs = queue.jobs.lock().unwrap();
            for n in 1..=4 {
                jobs.warming.push_back(job(n, n));
            }
            jobs.later.push_back(job(9, UBER));
        }
        let take = || {
            let mut jobs = queue.jobs.lock().unwrap();
            let mut taken = Vec::new();
            while let Some(j) = jobs.next() {
                taken.push(j.key.depth_compare.unwrap());
                jobs.making_uber = 0;
            }
            taken
        };
        assert_eq!(
            take(),
            [1, 2],
            "the lists' first two, and only those, while held"
        );
        drop(transforms);
        assert_eq!(
            take(),
            Vec::<u32>::new(),
            "a list's taken while the boot holds them"
        );
        drop(boot);
        assert_eq!(take(), [9, 3, 4]);
    }

    /// Calling [`ListsHeld::after`] after warming jobs are already queued while held still
    /// unlocks the first `n` specialized jobs and wakes waiters.
    #[test]
    fn a_hold_after_unlocks_already_queued_warming_jobs() {
        let queue = Arc::new(Queue::default());
        let first = ListsHeld::new(queue.clone());
        {
            let mut jobs = queue.jobs.lock().unwrap();
            for n in 1..=3 {
                jobs.warming.push_back(job(n, n));
            }
            assert!(jobs.next().is_none());
        }
        let boot = ListsHeld::after(queue.clone(), 2);
        let taken: Vec<u32> = {
            let mut jobs = queue.jobs.lock().unwrap();
            std::iter::from_fn(|| jobs.next())
                .map(|j| j.key.depth_compare.unwrap())
                .collect()
        };
        assert_eq!(taken, [1, 2]);
        drop(boot);
        drop(first);
    }

    /// Two holds at once (the transforms' and a replay drawn ahead): the lists go on when the
    /// last goes, not the first.
    #[test]
    fn the_lists_go_on_when_the_last_hold_goes() {
        let queue = Arc::new(Queue::default());
        let (a, b) = (ListsHeld::new(queue.clone()), ListsHeld::new(queue.clone()));
        queue.jobs.lock().unwrap().warming.push_back(job(1, 1));
        drop(a);
        assert!(
            queue.jobs.lock().unwrap().next().is_none(),
            "a list's taken"
        );
        drop(b);
        assert!(queue.jobs.lock().unwrap().next().is_some());
    }

    /// While the renderer's transforms are made ([`ListsHeld`]), the lists' pipelines wait and
    /// the draws' are made.
    #[test]
    fn held_lists_wait_and_the_draws_pipelines_go_on() {
        let mut jobs = Jobs {
            holds: vec![(0, 0)],
            ..Jobs::default()
        };
        jobs.warming.push_back(job(1, 1));
        jobs.later.push_back(job(2, UBER));
        jobs.uber.push_back(job(3, UBER));
        jobs.needed.push_back(job(4, 4));
        let mut taken = Vec::new();
        while let Some(j) = jobs.next() {
            taken.push(j.key.depth_compare.unwrap());
            jobs.making_uber = 0;
        }
        assert_eq!(taken, [4, 3], "a list's taken while held");
        jobs.holds.clear();
        while let Some(j) = jobs.next() {
            taken.push(j.key.depth_compare.unwrap());
            jobs.making_uber = 0;
        }
        assert_eq!(taken, [4, 3, 2, 1]);
    }

    #[test]
    fn dropped_after_hold_does_not_leak_through_later_full_hold() {
        let queue = Arc::new(Queue::default());
        let early = ListsHeld::after(queue.clone(), 2);
        drop(early);
        let full = ListsHeld::new(queue.clone());
        queue.jobs.lock().unwrap().warming.push_back(job(1, 1));
        assert!(
            queue.jobs.lock().unwrap().next().is_none(),
            "leftover allowance from dropped ListsHeld::after must not leak into a later full hold"
        );
        drop(full);
        assert!(queue.jobs.lock().unwrap().next().is_some());

        // Drain bypass lets queued warming jobs run while a full hold is still alive.
        let held = ListsHeld::new(queue.clone());
        queue.jobs.lock().unwrap().warming.push_back(job(2, 2));
        assert!(queue.jobs.lock().unwrap().next().is_none());
        queue.jobs.lock().unwrap().drain_bypass += 1;
        assert!(queue.jobs.lock().unwrap().next().is_some());
        queue.jobs.lock().unwrap().drain_bypass -= 1;
        queue.jobs.lock().unwrap().warming.push_back(job(3, 3));
        assert!(queue.jobs.lock().unwrap().next().is_none());
        drop(held);

        // Pausing a hold lets queued warming jobs run; resuming re-engages the hold and
        // preserves any remaining `ListsHeld::after` allowance.
        let mut paused = ListsHeld::new(queue.clone());
        assert!(queue.jobs.lock().unwrap().next().is_none());
        paused.pause();
        paused.pause(); // idempotent
        assert!(queue.jobs.lock().unwrap().next().is_some());
        paused.resume();
        paused.resume(); // idempotent
        queue.jobs.lock().unwrap().warming.push_back(job(4, 4));
        assert!(queue.jobs.lock().unwrap().next().is_none());
        drop(paused);
        assert!(queue.jobs.lock().unwrap().next().is_some());

        let mut after_hold = ListsHeld::after(queue.clone(), 1);
        after_hold.pause();
        after_hold.resume();
        queue.jobs.lock().unwrap().warming.push_back(job(5, 5));
        queue.jobs.lock().unwrap().warming.push_back(job(6, 6));
        assert!(
            queue.jobs.lock().unwrap().next().is_some(),
            "resumed ListsHeld::after must preserve its remaining allowance"
        );
        assert!(
            queue.jobs.lock().unwrap().next().is_none(),
            "resumed ListsHeld::after must resume holding after spending its allowance"
        );
        drop(after_hold);
        assert!(queue.jobs.lock().unwrap().next().is_some());
    }

    /// Specialized fragment WGSL omits the vertex entry points and compiles cleanly to SPIR-V
    /// both with and without `@early_depth_test(greater_equal)` and anisotropy, omitting runtime
    /// bounds/div checks when `ShaderRuntimeChecks::unchecked()` is passed.
    #[test]
    fn specialized_fragment_compiles_to_spirv() {
        let mut textured_bp = [0u32; 256];
        textured_bp[0x28] = 0x40; // stage 0 enables texture map 0
        let textured = Uid::of(&textured_bp, crate::MODE_DRAW);
        for (uid, strict_shrink) in [(clear_uid(), false), (textured, true)] {
            for early_z in [false, true] {
                for aniso in [false, true] {
                    let src = uid.source(early_z, aniso);
                    assert!(
                        !src.contains("fn vs_main"),
                        "vertex entry left in fragment WGSL"
                    );
                    assert!(
                        !src.contains("fn vs_mesh"),
                        "mesh vertex entry left in fragment WGSL"
                    );
                    #[cfg(not(target_vendor = "apple"))]
                    {
                        let unchecked =
                            compile_fragment_spirv(&src, wgpu::ShaderRuntimeChecks::unchecked())
                                .unwrap_or_else(|e| panic!("early_z={early_z} aniso={aniso}: {e}"));
                        let checked =
                            compile_fragment_spirv(&src, wgpu::ShaderRuntimeChecks::checked())
                                .unwrap_or_else(|e| {
                                    panic!("early_z={early_z} aniso={aniso} checked: {e}")
                                });
                        assert_eq!(unchecked.first(), Some(&0x0723_0203), "SPIR-V magic");
                        assert_eq!(checked.first(), Some(&0x0723_0203), "SPIR-V magic");
                        if strict_shrink {
                            assert!(
                                unchecked.len() < checked.len(),
                                "unchecked SPIR-V ({}) should omit bounds/div checks compared to checked ({})",
                                unchecked.len(),
                                checked.len()
                            );
                        }
                    }
                    #[cfg(target_vendor = "apple")]
                    {
                        let _ = strict_shrink;
                        let module = wgpu::naga::front::wgsl::parse_str(&src).unwrap_or_else(|e| {
                            panic!(
                                "early_z={early_z} aniso={aniso}: {}",
                                e.emit_to_string(&src)
                            )
                        });
                        wgpu::naga::valid::Validator::new(
                            wgpu::naga::valid::ValidationFlags::all(),
                            wgpu::naga::valid::Capabilities::DUAL_SOURCE_BLENDING
                                | wgpu::naga::valid::Capabilities::EARLY_DEPTH_TEST,
                        )
                        .validate(&module)
                        .unwrap_or_else(|e| {
                            panic!(
                                "early_z={early_z} aniso={aniso}: {}",
                                e.emit_to_string(&src)
                            )
                        });
                    }
                }
            }
        }
    }

    /// Indirect stage counts above 4 in BP 0x00 (bits 16..19 = 5..=7) clamp to 4 in `masks`,
    /// `Uid::from_words`, `tev_gen::generate`, `compile_fragment_spirv`, and `texture_maps`,
    /// matching `gx.wgsl` without shift overflow or out-of-range register corruption.
    #[test]
    fn indirect_stage_count_above_four_clamps_cleanly() {
        for nind in 5..=7u32 {
            let mut bp = [0u32; 256];
            bp[0x00] = 2 | (nind << 16);
            bp[0x25] = 0x1234;
            bp[0x26] = 0x5678;
            bp[0x27] = 0xFF_FFFF;
            bp[0x28] = 0x40; // stage 0 enables map 0
            let uid = Uid::of(&bp, crate::MODE_DRAW);
            assert_eq!(
                Uid::from_words(&uid.0),
                Some(uid),
                "nind={nind} failed Uid::from_words round-trip"
            );
            let m = masks(&bp);
            // Must not corrupt iref's upper unused bits or stage order register 0x28.
            assert_eq!(m[0x27], 0xFF_FFFF, "nind={nind} corrupted m[0x27]");
            assert_eq!(m[0x28], 0x3FF, "nind={nind} corrupted m[0x28]");
            let src = uid.source(false, false);
            assert!(
                !src.contains("ind4"),
                "nind={nind} emitted out-of-range indirect lookup ind4"
            );
            #[cfg(not(target_vendor = "apple"))]
            {
                let spv = compile_fragment_spirv(&src, wgpu::ShaderRuntimeChecks::checked())
                    .unwrap_or_else(|e| panic!("nind={nind} SPIR-V compile failed: {e}"));
                assert_eq!(spv.first(), Some(&0x0723_0203));
            }
            #[cfg(target_vendor = "apple")]
            {
                let module = wgpu::naga::front::wgsl::parse_str(&src).unwrap_or_else(|e| {
                    panic!("nind={nind} WGSL parse failed: {}", e.emit_to_string(&src))
                });
                wgpu::naga::valid::Validator::new(
                    wgpu::naga::valid::ValidationFlags::all(),
                    wgpu::naga::valid::Capabilities::DUAL_SOURCE_BLENDING
                        | wgpu::naga::valid::Capabilities::EARLY_DEPTH_TEST,
                )
                .validate(&module)
                .unwrap_or_else(|e| {
                    panic!(
                        "nind={nind} WGSL validate failed: {}",
                        e.emit_to_string(&src)
                    )
                });
            }

            let mut state = melee_gx::State::new();
            state.bp = bp;
            let maps: Vec<usize> = crate::texture_maps(&state).collect();
            assert_eq!(
                maps.len(),
                5,
                "nind={nind}: 1 TEV map + 4 clamped indirect maps"
            );
        }
    }

    /// `SharedPipelines` retains at most `SHARED_BUCKETS` `(samples, aniso)` buckets so toggling
    /// MSAA and anisotropic filtering cannot accumulate all four combinations indefinitely.
    #[test]
    fn shared_pipelines_caps_bucket_count() {
        let mut s = SharedPipelines::default();
        s.touch((1, false));
        s.touch((1, true));
        assert_eq!(s.buckets, [(1, false), (1, true)]);
        s.touch((4, false));
        assert_eq!(s.buckets, [(1, true), (4, false)]);
        s.touch((1, true));
        assert_eq!(s.buckets, [(4, false), (1, true)]);
        s.touch((4, true));
        assert_eq!(s.buckets, [(1, true), (4, true)]);
    }

    /// An unwinding worker job releases `active` and `making_uber` via [`ActiveJob`], and a
    /// poisoned `Queue::jobs` mutex does not panic [`ListsHeld::drop`] or [`Workers::drop`].
    #[test]
    fn active_job_and_poisoned_queue_recover_cleanly() {
        let queue = Arc::new(Queue::default());
        {
            let mut jobs = queue.jobs.lock().unwrap();
            jobs.active = 1;
            jobs.making_uber = 1;
        }
        let q = queue.clone();
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _guard = ActiveJob {
                queue: &q,
                is_uber: true,
                released: false,
            };
            panic!("simulated shader compile panic");
        }));
        assert!(res.is_err());
        {
            let jobs = queue.jobs.lock().unwrap();
            assert_eq!(jobs.active, 0);
            assert_eq!(jobs.making_uber, 0);
            assert!(jobs.drained());
        }

        // Poison queue.jobs and verify ListsHeld::drop and Workers::drop recover without panicking.
        let hold = ListsHeld::new(queue.clone());
        let q = queue.clone();
        let _ = std::thread::spawn(move || {
            let _g = q.jobs.lock().unwrap();
            panic!("poison queue mutex");
        })
        .join();
        assert!(queue.jobs.is_poisoned());
        drop(hold);
        assert!(
            !queue
                .jobs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_held()
        );
        let (_tx, rx) = mpsc::channel();
        let workers = Workers {
            queue: queue.clone(),
            made: rx,
            threads: Vec::new(),
        };
        drop(workers);
        assert!(queue.jobs.lock().unwrap_or_else(|e| e.into_inner()).closed);
    }

    /// Concurrent workers taking slots for the same `ModuleKey` share one `OnceLock` slot even
    /// before compilation finishes, and the map entry is evicted once the last queued job takes it.
    #[test]
    fn module_cache_shares_slot_across_concurrent_uses_and_evicts_on_last() {
        let mut cache = ModuleCache::default();
        let key = (clear_uid(), false, false);
        cache.note_queued(key);
        cache.note_queued(key);
        assert_eq!(cache.cached_len(), 0);
        let s1 = cache.take_slot(key);
        assert_eq!(cache.cached_len(), 1);
        let s2 = cache.take_slot(key);
        assert!(Arc::ptr_eq(&s1, &s2));
        assert_eq!(cache.cached_len(), 0);
        assert!(cache.uses.is_empty());
    }

    /// If an uber compile fails (removing its `uber` entry) and a concurrent worker compile for
    /// the same key then succeeds, `Specializer::note` retains the working pipeline rather than
    /// discarding it.
    #[test]
    fn note_retains_working_uber_pipeline_after_prior_failure() {
        let Some(mut r) = crate::testing::renderer() else {
            return;
        };
        let key = PipelineKey::of_state(&melee_gx::State::new());
        let job = Job {
            key,
            id: UBER,
            uid: Uid([0; UID_WORDS]),
            aniso: false,
        };
        let WorkResult::Made(made) =
            make_checked(&r.tev.maker, &r.tev.modules, &job, SlotMode::Blocking)
        else {
            panic!("expected uber compile to succeed");
        };
        r.tev.ask_uber(key, true);
        r.tev.note_failed(key, UBER);
        assert!(r.tev.is_failed(key, UBER));
        assert!(r.tev.uber(key).is_none());
        assert_eq!(r.tev.uber_pending, 0);
        assert_eq!(r.tev.uber_queued, 0);

        r.tev.note(made);
        assert!(!r.tev.is_failed(key, UBER));
        assert!(r.tev.uber(key).is_some());
        assert_eq!(r.tev.uber_pending, 0);
        assert_eq!(r.tev.uber_queued, 0);
        assert!(r.tev.uber_keys().any(|&k| k == key));
    }

    /// `keep_varyings` keeps all `Varyings` channels live on draw shaders (preserving Metal's
    /// stage-in interpolator layout) without touching clear shaders where `st.mode.y` holds the
    /// clear color.
    #[test]
    fn keep_varyings_applies_to_draws_only_and_validates() {
        let mut bp = [0u32; 256];
        bp[0x00] = 1; // 1 tex coord, 1 stage
        bp[0x28] = 0x40;
        let draw_uid = Uid::of(&bp, crate::MODE_DRAW);
        let draw_src = draw_uid.source_for(false, false, true);
        assert!(draw_src.contains("let keep_ ="));
        assert!(draw_src.contains("in.t7"));
        assert!(draw_src.contains("in.c1"));
        assert!(
            !draw_uid
                .source_for(false, false, false)
                .contains("let keep_ =")
        );

        let clear_src = clear_uid().source_for(false, false, true);
        assert!(!clear_src.contains("let keep_ ="));

        let module = wgpu::naga::front::wgsl::parse_str(&draw_src)
            .unwrap_or_else(|e| panic!("WGSL parse failed: {}", e.emit_to_string(&draw_src)));
        wgpu::naga::valid::Validator::new(
            wgpu::naga::valid::ValidationFlags::all(),
            wgpu::naga::valid::Capabilities::DUAL_SOURCE_BLENDING
                | wgpu::naga::valid::Capabilities::EARLY_DEPTH_TEST,
        )
        .validate(&module)
        .unwrap_or_else(|e| panic!("WGSL validate failed: {}", e.emit_to_string(&draw_src)));
    }

    /// `Uid` collapses draw-uniform wrap modes, fog, epilogue flags, and alpha-compare opcodes
    /// into a 1-bit `can_discard` flag while validating `from_words` round-trips strictly.
    #[test]
    fn uid_collapses_draw_uniform_bits_and_validates_can_discard() {
        let mut bp = [0u32; 256];
        bp[0x00] = 1; // 1 tex coord, 1 stage
        bp[0x28] = 0x40; // stage 0 samples map 0
        bp[0x80] = 1 << 4 | 1 << 7; // linear mag/min, wrap=0
        bp[0xF3] = 7 << 16 | 7 << 19; // ALWAYS && ALWAYS -> can_discard = false
        let base = Uid::of(&bp, crate::MODE_DRAW);
        assert!(!base.can_discard());
        assert_eq!(Uid::from_words(&base.0), Some(base));

        // Varying wrap_s/wrap_t, fog, and epilogue registers keeps the exact same Uid.
        let mut varied = bp;
        varied[0x80] |= 0b1011; // wrap_s=3, wrap_t=2
        varied[0xE8] = 1 << 10 | 342;
        varied[0xF1] = 5 << 21 | 1 << 20;
        varied[0x41] = 0b101;
        varied[0x42] = 1 << 8 | 0x80;
        varied[0x43] = 0x41;
        assert_eq!(Uid::of(&varied, crate::MODE_DRAW), base);

        // Changing a filter bit still changes Uid.
        let mut nearest = bp;
        nearest[0x80] &= !(1 << 7);
        assert_ne!(Uid::of(&nearest, crate::MODE_DRAW), base);

        // Any discarding alpha-compare op flips `can_discard` to true, and all discarding ops share
        // the same Uid.
        let mut disc_a = bp;
        disc_a[0xF3] = 4 << 16 | 7 << 19; // GREATER && ALWAYS
        let mut disc_b = bp;
        disc_b[0xF3] = 1 << 16 | 2 << 19 | 1 << 22; // LESS || EQUAL
        let uid_a = Uid::of(&disc_a, crate::MODE_DRAW);
        let uid_b = Uid::of(&disc_b, crate::MODE_DRAW);
        assert!(uid_a.can_discard());
        assert_eq!(uid_a, uid_b);
        assert_ne!(uid_a, base);
        assert_eq!(Uid::from_words(&uid_a.0), Some(uid_a));

        // Depth-only draws never discard regardless of BP 0xF3.
        let depth_uid = Uid::of(&disc_a, crate::MODE_DEPTH_ONLY);
        assert!(!depth_uid.can_discard());
        assert_eq!(Uid::from_words(&depth_uid.0), Some(depth_uid));

        // Corrupting flags or setting `can_discard` on non-DRAW modes is rejected by `from_words`.
        let mut bad_flags = uid_a.0;
        bad_flags[N_REGS] = crate::MODE_DRAW | (2 << 8);
        assert_eq!(Uid::from_words(&bad_flags), None);
        let mut bad_depth = depth_uid.0;
        bad_depth[N_REGS] = crate::MODE_DEPTH_ONLY | (1 << 8);
        assert_eq!(Uid::from_words(&bad_depth), None);
        let mut bad_clear = clear_uid().0;
        bad_clear[N_REGS] = crate::MODE_CLEAR | (1 << 8);
        assert_eq!(Uid::from_words(&bad_clear), None);

        // Exhaustively verify `alpha_ops_can_discard` against brute-force evaluation over all
        // 256 alpha values and representative reference values.
        for f0 in 0..8u32 {
            for f1 in 0..8u32 {
                for logic in 0..4u32 {
                    let at_base = (f0 << 16) | (f1 << 19) | (logic << 22);
                    let mut can_fail_any = false;
                    'search: for r0 in [0u32, 1, 128, 254, 255] {
                        for r1 in [0u32, 1, 128, 254, 255] {
                            let at = at_base | r0 | (r1 << 8);
                            for a in [0u32, 1, 127, 128, 254, 255] {
                                if !crate::pipeline::alpha_passes(at, a) {
                                    can_fail_any = true;
                                    break 'search;
                                }
                            }
                        }
                    }
                    assert_eq!(
                        alpha_ops_can_discard(at_base),
                        can_fail_any,
                        "mismatch for f0={f0} f1={f1} logic={logic}"
                    );
                }
            }
        }
    }
}
