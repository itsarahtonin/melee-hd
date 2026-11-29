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

use std::path::PathBuf;
use std::time::Instant;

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
        loading: Option<std::thread::JoinHandle<Loaded>>,
        chain: Option<FilterChainWgpu>,
        failed: Option<String>,
        /// The frames it has drawn (a preset's `FrameCount`).
        frames: usize,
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
    fn load(source: &Source, device: &wgpu::Device, queue: &wgpu::Queue) -> Loaded {
        let path = match source {
            Source::File(path) => path.clone(),
            Source::Royale(dir) => crate::royale::unpack(dir)
                .map_err(|e| format!("its files couldn't be written in {}: {e}", dir.display()))?,
        };
        let path = path.as_path();
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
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
        let error = pollster::block_on(scope.pop());
        match (chain, error) {
            (_, Some(e)) => Err(message(&e)),
            (Ok(Ok(chain)), None) => Ok(chain),
            (Ok(Err(e)), None) => Err(e),
            (Err(_), None) => Err("the shader compiler stopped".to_owned()),
        }
    }

    impl Preset {
        /// Asks for the preset `source` (none: off). A preset not asked for before starts
        /// loading.
        pub fn want(
            &mut self,
            source: Option<&Source>,
            device: &wgpu::Device,
            queue: &wgpu::Queue,
        ) {
            if self.source.as_ref() == source {
                return;
            }
            self.source = source.cloned();
            self.since = source.map(|_| Instant::now());
            self.chain = None;
            self.failed = None;
            self.frames = 0;
            // A load still running for the preset before finishes on its own, unread.
            self.loading = source.map(|source| {
                let (source, device, queue) = (source.clone(), device.clone(), queue.clone());
                std::thread::Builder::new()
                    .name("preset".into())
                    .stack_size(16 << 20)
                    .spawn(move || load(&source, &device, &queue))
                    .expect("a thread to load the preset")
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
            if let Some(handle) = self.loading.take_if(|h| wait || h.is_finished()) {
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
