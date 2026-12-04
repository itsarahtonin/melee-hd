// SPDX-License-Identifier: GPL-3.0-or-later

//! RetroArch's shader presets (`.slangp`) at the present, the Screen filter's Preset (task 18
//! of docs/milestone-7.md), through librashader's wgpu runtime (MPL-2.0) on the player's own
//! device. A preset loads on a thread of its own, as compiling one can take seconds (on GL the
//! drawing thread waits for it, `crate::needs::serial`); until it has, and if it can't, the
//! picture is drawn as it is without one, and [`State`] says why.
//! A preset's GPU errors while it loads or draws are caught (an error scope), never the
//! device's: a preset that fails is dropped and reported, and the picture stays as it was.
//!
//! Without the `presets` feature (the tools that don't show the present) every preset fails
//! to load, saying so.

#[cfg(any(feature = "presets", test))]
use std::path::Path;
use std::path::PathBuf;
#[cfg(feature = "presets")]
use std::sync::Arc;
#[cfg(feature = "presets")]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::Instant;

/// Serializes `wgpu::Device::push_error_scope(Validation)` across preset loads and `Post::draw`
/// so two threads never push overlapping validation scopes on the same device.
static ERROR_SCOPE: Mutex<()> = Mutex::new(());

/// Acquires the validation error-scope lock without blocking the presenting thread.
pub(crate) fn try_lock_error_scope() -> Option<MutexGuard<'static, ()>> {
    match ERROR_SCOPE.try_lock() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(p)) => Some(p.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

/// A preset to draw through.
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    /// A `.slangp` by its path.
    File(PathBuf),
    /// The built-in crt-royale ([`crate::royale`]), unpacked into this folder as it loads.
    Royale(PathBuf),
}

impl Source {
    /// The preset's path, as loaded (a built-in one's once unpacked).
    pub fn path(&self) -> PathBuf {
        match self {
            Source::File(path) => path.clone(),
            #[cfg(feature = "presets")]
            Source::Royale(dir) => crate::royale::path_in(dir),
            #[cfg(not(feature = "presets"))]
            Source::Royale(dir) => dir.join("crt-royale.slangp"),
        }
    }
}

/// Where the preset asked for stands.
#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// None asked for.
    Off,
    Loading,
    Ready,
    /// It couldn't be loaded, or it failed drawing: why, in librashader's or wgpu's words.
    Failed(String),
}

#[cfg(all(test, feature = "presets"))]
static ACTIVE_LOADERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(all(test, feature = "presets"))]
pub(crate) fn active_loaders() -> usize {
    ACTIVE_LOADERS.load(std::sync::atomic::Ordering::Acquire)
}

/// Maximum `#include` nesting depth accepted in `.slang` shaders before rejecting the preset
/// (prevents `librashader-preprocess` from overflowing the loader thread's stack on cyclic or
/// pathological include graphs).
#[cfg(any(feature = "presets", test))]
const MAX_INCLUDE_DEPTH: usize = 32;

/// Pre-scans a `.slangp` preset (following `#reference` chains) and its referenced `.slang`
/// shaders for cyclic or overly deep `#include` / `#pragma include_optional` directives so
/// malformed presets return `Err` instead of overflowing the stack inside `librashader-preprocess`.
#[cfg(any(feature = "presets", test))]
pub(crate) fn check_preset_includes(preset_path: &Path) -> Result<(), String> {
    let mut preset_stack = Vec::new();
    let mut shader_heights = rustc_hash::FxHashMap::default();
    scan_preset_file(preset_path, &mut preset_stack, &mut shader_heights)
}

#[cfg(any(feature = "presets", test))]
fn scan_preset_file(
    preset_path: &Path,
    preset_stack: &mut Vec<PathBuf>,
    shader_heights: &mut rustc_hash::FxHashMap<PathBuf, usize>,
) -> Result<(), String> {
    let key = canonical_or_normalized(preset_path);
    if preset_stack.contains(&key) {
        return Err(format!(
            "cyclic preset reference: {}",
            preset_path.display()
        ));
    }
    if preset_stack.len() >= MAX_INCLUDE_DEPTH {
        return Err(format!(
            "preset reference depth exceeds {MAX_INCLUDE_DEPTH}: {}",
            preset_path.display()
        ));
    }
    let text = std::fs::read_to_string(preset_path)
        .map_err(|e| format!("{}: {e}", preset_path.display()))?;
    preset_stack.push(key);
    let base_dir = preset_path.parent().unwrap_or_else(|| Path::new("."));
    for raw_line in text.lines() {
        let trimmed = raw_line.trim_start();
        if let Some(ref_rest) = trimmed.strip_prefix("#reference") {
            let target = extract_path_token(ref_rest);
            if let Some(rel) = target {
                let ref_path = base_dir.join(rel);
                scan_preset_file(&ref_path, preset_stack, shader_heights)?;
            }
            continue;
        }
        let line = trimmed.split('#').next().unwrap_or("").trim();
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let is_shader_key = key
            .strip_prefix("shader")
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()));
        if !is_shader_key {
            continue;
        }
        let rel = val.trim().trim_matches('"').trim_matches('\'');
        if rel.is_empty() {
            continue;
        }
        let shader_path = base_dir.join(rel);
        let mut stack = Vec::new();
        scan_shader_includes(&shader_path, &mut stack, shader_heights)?;
    }
    preset_stack.pop();
    Ok(())
}

#[cfg(any(feature = "presets", test))]
fn canonical_or_normalized(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(any(feature = "presets", test))]
fn extract_path_token(rest: &str) -> Option<&str> {
    let rest = rest.trim_start();
    if let Some(after_quote) = rest.strip_prefix('"') {
        after_quote.split('"').next().filter(|s| !s.is_empty())
    } else if let Some(after_angle) = rest.strip_prefix('<') {
        after_angle.split('>').next().filter(|s| !s.is_empty())
    } else {
        rest.split_whitespace().next().filter(|s| !s.is_empty())
    }
}

#[cfg(any(feature = "presets", test))]
fn extract_include_target(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    let rest = if let Some(r) = trimmed.strip_prefix("#include") {
        r
    } else {
        trimmed
            .strip_prefix("#pragma")
            .and_then(|s| s.trim_start().strip_prefix("include_optional"))?
    };
    extract_path_token(rest)
}

#[cfg(any(feature = "presets", test))]
fn scan_shader_includes(
    path: &Path,
    stack: &mut Vec<PathBuf>,
    heights: &mut rustc_hash::FxHashMap<PathBuf, usize>,
) -> Result<usize, String> {
    let key = canonical_or_normalized(path);
    if stack.contains(&key) {
        return Err(format!("cyclic shader include: {}", path.display()));
    }
    if stack.len() >= MAX_INCLUDE_DEPTH {
        return Err(format!(
            "shader include depth exceeds {MAX_INCLUDE_DEPTH}: {}",
            path.display()
        ));
    }
    if let Some(&subtree_height) = heights.get(&key) {
        if stack.len() + subtree_height > MAX_INCLUDE_DEPTH {
            return Err(format!(
                "shader include depth exceeds {MAX_INCLUDE_DEPTH}: {}",
                path.display()
            ));
        }
        return Ok(subtree_height);
    }
    let Ok(text) = std::fs::read_to_string(path) else {
        // Missing files are reported by librashader with its own diagnostics (and optional
        // includes may legitimately not exist).
        return Ok(1);
    };
    stack.push(key.clone());
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let mut max_child = 0usize;
    for line in text.lines() {
        if let Some(target) = extract_include_target(line) {
            let next = dir.join(target);
            let child_h = scan_shader_includes(&next, stack, heights)?;
            max_child = max_child.max(child_h);
        }
    }
    stack.pop();
    let height = 1 + max_child;
    heights.insert(key, height);
    Ok(height)
}

#[cfg(feature = "presets")]
mod chain {
    use super::*;
    use librashader_common::{Size, Viewport};
    use librashader_runtime_wgpu::{FilterChainWgpu, WgpuOutputView, options};

    type Loaded = Result<FilterChainWgpu, String>;

    /// The preset asked for, loading or loaded.
    #[derive(Default)]
    pub struct Preset {
        source: Option<Source>,
        /// Since when it's been loading.
        since: Option<Instant>,
        loading: Option<(std::thread::JoinHandle<Loaded>, Arc<AtomicBool>)>,
        /// Abandoned loader threads retained until finished or `Drop` so none outlives `Device`.
        abandoned: Vec<std::thread::JoinHandle<Loaded>>,
        chain: Option<FilterChainWgpu>,
        failed: Option<String>,
        /// The frames it has drawn (a preset's `FrameCount`).
        frames: usize,
    }

    impl Drop for Preset {
        /// Joins every preset loader thread so none drops the last `wgpu::Device` reference during
        /// process exit.
        fn drop(&mut self) {
            if let Some((handle, cancel)) = self.loading.take() {
                cancel.store(true, Ordering::Release);
                let _ = handle.join();
            }
            for handle in self.abandoned.drain(..) {
                let _ = handle.join();
            }
        }
    }

    /// `e`'s message and its causes, on one line.
    fn message(e: &dyn std::error::Error) -> String {
        let mut text = e.to_string();
        let mut source = e.source();
        while let Some(s) = source {
            let t = s.to_string();
            if !text.contains(&t) {
                text += &format!(": {t}");
            }
            source = s.source();
        }
        text
    }

    /// The preset `source` compiled into a filter chain on `device` (a built-in one unpacked
    /// first), any GPU error it caused caught. A panic in the compilers is caught as a failure
    /// too.
    fn load(
        source: &Source,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        cancelled: &AtomicBool,
    ) -> Loaded {
        if cancelled.load(Ordering::Acquire) {
            return Err("cancelled".to_owned());
        }
        let path = match source {
            Source::File(path) => path.clone(),
            Source::Royale(dir) => crate::royale::unpack(dir)
                .map_err(|e| format!("its files couldn't be written in {}: {e}", dir.display()))?,
        };
        let path = path.as_path();
        check_preset_includes(path)?;
        if cancelled.load(Ordering::Acquire) {
            return Err("cancelled".to_owned());
        }
        let _scope_guard = ERROR_SCOPE.lock().unwrap_or_else(|e| e.into_inner());
        if cancelled.load(Ordering::Acquire) {
            return Err("cancelled".to_owned());
        }
        // `wgpu` error scopes are thread-local while `librashader-runtime-wgpu`'s `init_passes`
        // and texture loader use Rayon's `into_par_iter()`. Running inside a dedicated 1-thread
        // Rayon pool keeps every GPU resource allocation on the single scoped thread so Validation
        // and OutOfMemory errors are captured instead of hitting the uncaptured-error handler.
        static SCOPED_POOL: std::sync::OnceLock<Option<rayon::ThreadPool>> =
            std::sync::OnceLock::new();
        let pool = SCOPED_POOL.get_or_init(|| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(1)
                .thread_name(|_| "preset-wgpu".to_owned())
                .build()
                .ok()
        });
        let run_scoped = || {
            let val_scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
            let oom_scope = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
            let options = options::FilterChainOptionsWgpu {
                force_no_mipmaps: false,
                enable_cache: false,
                adapter_info: None,
            };
            let chain = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                FilterChainWgpu::load_from_path(
                    path,
                    librashader_presets::ShaderFeatures::NONE,
                    device,
                    queue,
                    Some(&options),
                )
                .map_err(|e| message(&e))
            }));
            let oom_err = pollster::block_on(oom_scope.pop());
            let val_err = pollster::block_on(val_scope.pop());
            (chain, val_err.or(oom_err))
        };
        let (chain, scope_err) = match pool {
            Some(p) => p.install(run_scoped),
            None => run_scoped(),
        };
        drop(_scope_guard);
        match (chain, scope_err) {
            (_, Some(e)) => Err(message(&e)),
            (Ok(Ok(chain)), None) => Ok(chain),
            (Ok(Err(e)), None) => Err(e),
            (Err(_), None) => Err("the shader compiler stopped".to_owned()),
        }
    }

    impl Preset {
        /// Joins and removes any abandoned loader threads that have finished.
        fn prune_abandoned(&mut self) {
            let mut i = 0;
            while i < self.abandoned.len() {
                if self.abandoned[i].is_finished() {
                    let _ = self.abandoned.swap_remove(i).join();
                } else {
                    i += 1;
                }
            }
        }

        /// Asks for the preset `source` (none: off). A preset not asked for before starts
        /// loading.
        pub fn want(
            &mut self,
            source: Option<&Source>,
            device: &wgpu::Device,
            queue: &wgpu::Queue,
        ) {
            self.prune_abandoned();
            if self.source.as_ref() == source {
                return;
            }
            self.source = source.cloned();
            self.since = source.map(|_| Instant::now());
            self.chain = None;
            self.failed = None;
            self.frames = 0;
            if let Some((old, cancel)) = self.loading.take() {
                cancel.store(true, Ordering::Release);
                if old.is_finished() {
                    let _ = old.join();
                } else {
                    self.abandoned.push(old);
                }
            }
            self.loading = source.map(|source| {
                let (source, device, queue) = (source.clone(), device.clone(), queue.clone());
                let cancel = Arc::new(AtomicBool::new(false));
                let thread_cancel = cancel.clone();
                #[cfg(test)]
                ACTIVE_LOADERS.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                let handle = std::thread::Builder::new()
                    .name("preset".into())
                    .stack_size(16 << 20)
                    .spawn(move || {
                        #[cfg(test)]
                        struct ActiveGuard;
                        #[cfg(test)]
                        impl Drop for ActiveGuard {
                            fn drop(&mut self) {
                                ACTIVE_LOADERS.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
                            }
                        }
                        #[cfg(test)]
                        let _active = ActiveGuard;
                        load(&source, &device, &queue, &thread_cancel)
                    })
                    .expect("a thread to load the preset");
                (handle, cancel)
            });
            // On GL the drawing thread waits for it here: a compile holds GL's one context lock,
            // which a thread drawing meanwhile would give up on after a second
            // (`crate::needs::serial`).
            if crate::needs::serial(device) {
                self.poll(true);
            }
        }

        /// Takes a finished load's chain or failure.
        fn poll(&mut self, wait: bool) {
            self.prune_abandoned();
            if let Some((handle, _)) = self.loading.take_if(|(h, _)| wait || h.is_finished()) {
                match handle.join() {
                    Ok(Ok(chain)) => self.chain = Some(chain),
                    Ok(Err(e)) => self.failed = Some(e),
                    Err(_) => self.failed = Some("the shader compiler stopped".to_owned()),
                }
                if let (Some(source), Some(e)) = (&self.source, &self.failed) {
                    eprintln!(
                        "the preset {} couldn't be loaded: {e}",
                        source.path().display()
                    );
                }
            }
        }

        /// Since when the preset asked for has been loading, while it is.
        pub fn loading_since(&mut self) -> Option<Instant> {
            (self.state() == State::Loading)
                .then_some(self.since)
                .flatten()
        }

        /// Waits for the preset to load, if it's loading.
        pub fn wait(&mut self) {
            self.poll(true);
        }

        /// Polls a finished load without blocking.
        pub(crate) fn poll_now(&mut self) {
            self.poll(false);
        }

        /// Whether a compiled filter chain is currently loaded and ready to draw.
        pub(crate) fn is_ready(&self) -> bool {
            self.chain.is_some()
        }

        pub fn state(&mut self) -> State {
            self.poll(false);
            match (&self.source, &self.chain, &self.failed) {
                (None, _, _) => State::Off,
                (_, _, Some(e)) => State::Failed(e.clone()),
                (_, Some(_), _) => State::Ready,
                _ => State::Loading,
            }
        }

        /// Encodes the loaded preset drawing `input` into all of `output` (`format`, `w` by
        /// `h`); false when none is loaded. The caller checks the GPU's errors around the
        /// submit and reports one with [`Preset::failed`].
        #[allow(clippy::too_many_arguments)]
        pub fn draw(
            &mut self,
            encoder: &mut wgpu::CommandEncoder,
            input: &wgpu::Texture,
            output: &wgpu::TextureView,
            format: wgpu::TextureFormat,
            w: u32,
            h: u32,
        ) -> bool {
            self.poll(false);
            let Some(chain) = &mut self.chain else {
                return false;
            };
            let viewport = Viewport {
                x: 0.0,
                y: 0.0,
                mvp: None,
                output: WgpuOutputView::new_from_raw(output, Size::new(w, h), format),
                size: Size::new(w, h),
            };
            let drawn = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                chain
                    .frame(input, &viewport, encoder, self.frames, None)
                    .map_err(|e| message(&e))
            }));
            match drawn {
                Ok(Ok(())) => {
                    self.frames += 1;
                    true
                }
                Ok(Err(e)) => {
                    self.failed(e);
                    false
                }
                Err(_) => {
                    self.failed("the preset stopped drawing".to_owned());
                    false
                }
            }
        }

        /// The preset failed drawing: dropped, and the failure reported.
        pub fn failed(&mut self, why: String) {
            if let Some(source) = &self.source {
                eprintln!("the preset {} failed: {why}", source.path().display());
            }
            self.chain = None;
            self.failed = Some(why);
        }
    }
}

#[cfg(not(feature = "presets"))]
mod chain {
    use super::*;

    /// This build loads no presets.
    #[derive(Default)]
    pub struct Preset {
        source: Option<Source>,
    }

    impl Preset {
        pub fn want(&mut self, source: Option<&Source>, _: &wgpu::Device, _: &wgpu::Queue) {
            self.source = source.cloned();
        }

        pub fn wait(&mut self) {}

        pub fn loading_since(&mut self) -> Option<Instant> {
            None
        }

        pub(crate) fn poll_now(&mut self) {}

        pub(crate) fn is_ready(&self) -> bool {
            false
        }

        pub fn state(&mut self) -> State {
            match self.source {
                None => State::Off,
                Some(_) => State::Failed("this build of melee-hd has no presets".to_owned()),
            }
        }

        pub fn draw(
            &mut self,
            _: &mut wgpu::CommandEncoder,
            _: &wgpu::Texture,
            _: &wgpu::TextureView,
            _: wgpu::TextureFormat,
            _: u32,
            _: u32,
        ) -> bool {
            false
        }

        pub fn failed(&mut self, _: String) {}
    }
}

pub use chain::Preset;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cyclic_and_deep_shader_includes_are_rejected_without_stack_overflow() {
        let dir = std::env::temp_dir().join(format!("melee_preset_cycle_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.slang");
        let b = dir.join("b.slang");
        let p = dir.join("cycle.slangp");
        std::fs::write(&a, "#version 450\n#include \"b.slang\"\n").unwrap();
        std::fs::write(&b, "#pragma include_optional \"a.slang\"\n").unwrap();
        std::fs::write(&p, "shaders = 1\nshader0 = a.slang\n").unwrap();
        let err = check_preset_includes(&p).expect_err("cyclic include must fail");
        assert!(err.contains("cyclic shader include"), "{err}");

        // Inherited `#reference` preset pointing to a bare-path include cycle must also fail.
        let bare_a = dir.join("bare_a.slang");
        let bare_b = dir.join("bare_b.slang");
        let base_p = dir.join("base.slangp");
        let child_p = dir.join("child.slangp");
        std::fs::write(&bare_a, "#include bare_b.slang\n").unwrap();
        std::fs::write(&bare_b, "#include bare_a.slang\n").unwrap();
        std::fs::write(&base_p, "shaders = 1\nshader0 = bare_a.slang\n").unwrap();
        std::fs::write(&child_p, "#reference \"base.slangp\"\n").unwrap();
        let err = check_preset_includes(&child_p).expect_err("inherited bare cycle must fail");
        assert!(err.contains("cyclic shader include"), "{err}");

        // Shared subtree first visited at shallow depth must still reject a deeper path > MAX_INCLUDE_DEPTH.
        // Build a 20-node chain shared_0 -> ... -> shared_19 (height 20), plus a 15-node prefix
        // deep_0 -> ... -> deep_14 -> shared_0 (total depth 35 > 32).
        for i in 0..20 {
            let content = if i + 1 < 20 {
                format!("#include \"shared_{}.slang\"\n", i + 1)
            } else {
                String::from("// leaf\n")
            };
            std::fs::write(dir.join(format!("shared_{i}.slang")), content).unwrap();
        }
        for i in 0..15 {
            let next = if i + 1 < 15 {
                format!("deep_{}.slang", i + 1)
            } else {
                "shared_0.slang".to_owned()
            };
            std::fs::write(
                dir.join(format!("deep_{i}.slang")),
                format!("#include \"{next}\"\n"),
            )
            .unwrap();
        }
        let shared_p = dir.join("shared_depth.slangp");
        std::fs::write(
            &shared_p,
            "shaders = 2\nshader0 = shared_0.slang\nshader1 = deep_0.slang\n",
        )
        .unwrap();
        let err = check_preset_includes(&shared_p)
            .expect_err("shared subtree reached past MAX_INCLUDE_DEPTH must fail");
        assert!(err.contains("exceeds"), "{err}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
