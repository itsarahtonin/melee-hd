//! The fast renderer's comparison harness (docs/player.md, "The fast renderer"): a frame drawn
//! two ways from the same state, by a renderer under test and by the exact renderer, and
//! compared: each draw's transformed positions within a tolerance ([`geometry`]), and the image
//! by a perceptual measure ([`image`]). The exact renderer is the reference, as it is checked
//! draw for draw against ssbm-rs's; the fast renderer may differ from it in vertex float maths,
//! the rasterizer's snap and depth precision, not in what's drawn, the order, materials,
//! blending or effects.
//!
//! A renderer takes what the display pass hands on, [`Tick`] (the game's state after its
//! display pass and the pass's draws), so it works whether the fast renderer's records are
//! built on the presentation side from them or come from melee-sim itself (refactor design
//! call 6): either way they come from the tick. Until the fast renderer exists, the renderer
//! under test is the exact renderer with a change made on purpose ([`exact::Mutation`]).
//!
//! ```text
//! melee-render-check fast DISC REPLAY [--renderer exact|f2|f3|fast] [--mutate NAME] [--scale N]
//!     [--threaded] [--interpolate T | --extrapolate T] [--adapter NAME|fallback] [--test-backend gl]
//!     [--out DIR] FRAME...
//! melee-render-check bench DISC REPLAY [--renderer exact|f2|f3|fast] [--scale N] [--from A] [--to B]
//!     [--one-thread] [--adapter NAME|fallback] [--warm-list FILE]
//! ```

pub mod bench;
pub mod exact;
pub mod geometry;
pub mod image;

use std::process::ExitCode;
use std::time::Duration;

use melee_gpu::{Frame, Renderer};
use melee_render::blend::{Blend, Capture};
use melee_sim::game::state::Cosmetic;
use melee_sim::hsd::display::Draw as DisplayDraw;

use crate::native::{self, Tick, View};
use exact::{Exact, Mutated, Mutation};
use geometry::Geometry;

/// What a renderer made of a frame.
#[derive(Default)]
pub struct Rendered {
    /// The frame copied to the XFB, if it drew one.
    pub image: Option<Frame>,
    /// Each draw's transformed vertices, when asked for.
    pub geometry: Option<Geometry>,
    /// The CPU's time building what it draws (the exact renderer's GX stream), and submitting
    /// it (the exact renderer's stream run and drawn, the GPU's work submitted).
    pub build: Duration,
    pub submit: Duration,
    /// Of the build, a frame run as it's built: the game thread's time running its stream's
    /// pieces (through melee-gx to the renderer's threads), beside building them.
    pub stream: Duration,
}

/// A renderer the harness compares or measures.
pub trait FrameRenderer {
    fn name(&self) -> String;

    /// Builds the tick's frame and, with `draw`, draws it; without, only follows it (the
    /// frames after may depend on what it sets). With `geometry`, reports each draw's
    /// transformed vertices.
    fn frame(&mut self, t: &Tick<'_>, draw: bool, geometry: bool) -> Rendered;

    /// Waits until the GPU has done everything submitted.
    fn wait_idle(&self);

    /// Sees the reference's geometry of the frame it draws next: a stand-in with a change made
    /// on purpose picks its target there.
    fn aim(&mut self, _reference: &Geometry, _draws: &[DisplayDraw]) {}

    /// Ends a warm-up: waits until every specialized pipeline asked for is made.
    fn warm(&mut self) {}
}

/// Which GPU adapter to draw with.
#[derive(Clone, Debug)]
pub enum Adapter {
    /// The high-performance adapter, as the player picks.
    Default,
    /// The system's software rasterizer (WARP on Direct3D 12, llvmpipe on Vulkan): no GPU.
    Fallback,
    /// The first adapter whose name contains this, ignoring case.
    Named(String),
}

impl Adapter {
    pub fn parse(s: &str) -> Adapter {
        match s {
            "default" => Adapter::Default,
            "fallback" => Adapter::Fallback,
            name => Adapter::Named(name.to_lowercase()),
        }
    }
}

/// A device on `adapter`, as melee-gpu's `Renderer::new` makes one, and the adapter's
/// description.
pub fn device(adapter: &Adapter) -> (wgpu::Device, wgpu::Queue, String) {
    let (_, device, queue, text) = device_on(None, adapter);
    (device, queue, text)
}

/// [`device`] among `backends`' adapters (`--test-backend`), else among `WGPU_BACKEND`'s, with
/// the instance it's on, for the caller to keep: a GL instance has a thread of its own, which
/// ends as the instance drops, and NVIDIA's Windows driver can deadlock making a device while a
/// thread that used it ends (`melee_gpu::testing`).
pub fn device_on(
    backends: Option<wgpu::Backends>,
    adapter: &Adapter,
) -> (wgpu::Instance, wgpu::Device, wgpu::Queue, String) {
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle_from_env();
    if let Some(b) = backends {
        desc.backends = b;
    }
    let instance = wgpu::Instance::new(desc);
    let a = match adapter {
        Adapter::Named(name) => {
            pollster::block_on(instance.enumerate_adapters(wgpu::Backends::all()))
                .into_iter()
                .find(|a| a.get_info().name.to_lowercase().contains(name.as_str()))
                .unwrap_or_else(|| panic!("no GPU adapter named like {name}"))
        }
        Adapter::Fallback => {
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                force_fallback_adapter: true,
                ..Default::default()
            }))
            .unwrap_or_else(|e| panic!("no GPU adapter: {e}"))
        }
        Adapter::Default if backends.is_some() => {
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                ..Default::default()
            }))
            .unwrap_or_else(|e| panic!("no GPU adapter: {e}"))
        }
        Adapter::Default => {
            melee_gpu::needs::choose(None)
                .unwrap_or_else(|e| panic!("{e}"))
                .1
        }
    };
    let desc = melee_gpu::needs::descriptor(&a, "melee-gpu", wgpu::Features::empty())
        .unwrap_or_else(|e| panic!("{}: {e}", melee_gpu::needs::describe(&a)));
    let (device, queue) = pollster::block_on(a.request_device(&desc))
        .unwrap_or_else(|e| panic!("no GPU device: {e}"));
    (instance, device, queue, melee_gpu::needs::describe(&a))
}

/// A renderer on `device` for `view`.
pub fn renderer(device: &wgpu::Device, queue: &wgpu::Queue, view: View) -> Renderer {
    let mut r = Renderer::with_device_efb(device.clone(), queue.clone(), view.scale, view.width, 1);
    (r.xfb_on_gpu, r.xfb_readback) = (view.gpu_xfb, view.gpu_xfb);
    r
}

fn rgb(f: &Frame) -> Vec<u8> {
    f.rgba
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|p| [p[0], p[1], p[2]])
        .collect()
}

fn save(path: &std::path::Path, w: u32, h: u32, rgb: &[u8]) {
    if w == 0 || h == 0 {
        eprintln!("skipping empty {w}x{h} image {}", path.display());
        return;
    }
    let file = std::io::BufWriter::new(std::fs::File::create(path).expect("an image file"));
    let mut e = png::Encoder::new(file, w, h);
    e.set_color(png::ColorType::Rgb);
    e.set_depth(png::BitDepth::Eight);
    e.write_header()
        .and_then(|mut w| w.write_image_data(rgb))
        .expect("writing an image");
}

/// One frame's comparison.
pub struct FrameReport {
    pub geometry: geometry::GeometryReport,
    pub image: image::ImageReport,
}

impl FrameReport {
    pub fn within(&self) -> bool {
        self.geometry.within() && self.image.within()
    }
}

/// Compares a frame drawn by `test` with the reference's; `spreads` are the reference's frame
/// shifted by sub-pixel amounts (`exact::Mutation::Spread`).
pub fn compare(
    reference: &Rendered,
    test: &Rendered,
    spreads: &[Rendered],
    scale: u32,
    out: Option<(&std::path::Path, u32)>,
) -> FrameReport {
    let (gr, gt) = (
        reference
            .geometry
            .as_ref()
            .expect("the reference's geometry"),
        test.geometry.as_ref().expect("the geometry"),
    );
    let geometry = geometry::compare(gr, gt);
    let (a, b) = (
        reference.image.as_ref().expect("the reference's frame"),
        test.image.as_ref().expect("the frame"),
    );
    let (ra, rb) = (rgb(a), rgb(b));
    let spreads: Vec<Vec<u8>> = spreads
        .iter()
        .filter_map(|s| s.image.as_ref())
        .filter(|s| (s.width, s.height) == (a.width, a.height))
        .map(rgb)
        .collect();
    let spreads: Vec<&[u8]> = spreads.iter().map(Vec::as_slice).collect();
    let same_size = (a.width, a.height) == (b.width, b.height);
    let want_heat = out.is_some() && same_size && a.width > 0 && a.height > 0;
    let (image, heat) = if same_size {
        image::compare_with_heatmap(&ra, &rb, &spreads, a.width, a.height, scale, want_heat)
    } else {
        (image::ImageReport::sizes_differ(b.width, b.height), None)
    };
    if let Some((dir, n)) = out {
        save(
            &dir.join(format!("frame_{n}_reference.png")),
            a.width,
            a.height,
            &ra,
        );
        save(
            &dir.join(format!("frame_{n}_test.png")),
            b.width,
            b.height,
            &rb,
        );
        if let Some(heat) = heat {
            save(
                &dir.join(format!("frame_{n}_heat.png")),
                a.width,
                a.height,
                &heat,
            );
        }
    }
    FrameReport { geometry, image }
}

/// The renderers a comparison takes: the reference, the reference shifted by sub-pixel amounts
/// for each block's spread, and the renderer under test.
pub struct Renderers<'a> {
    pub reference: &'a mut dyn FrameRenderer,
    pub spreads: Vec<&'a mut dyn FrameRenderer>,
    pub test: &'a mut dyn FrameRenderer,
}

/// Frames between two ticks, drawn in place of the ticks' own (the player's High refresh): `t`
/// of the way from the tick before to the tick drawn (Interpolate), or from the tick drawn to
/// the next, its prediction made exactly from the replay's inputs (Extrapolate).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Blending {
    Interpolate(f32),
    Extrapolate(f32),
}

/// Draws the replay's native frames `at` with the reference, its spreads and the renderer
/// under test, each with the frames before whose copies it may sample, and compares them;
/// calls `each` with each frame's number, its replay frame, the comparison and the display
/// draws. With `blending`, every renderer draws each tick's frame blended so.
#[allow(clippy::too_many_arguments)]
pub fn run(
    disc: &str,
    replay: &str,
    at: &[u32],
    scale: u32,
    r: Renderers<'_>,
    blending: Option<Blending>,
    out: Option<&std::path::Path>,
    mut each: impl FnMut(u32, i32, &FrameReport, &[DisplayDraw], bool),
) {
    assert!(
        !replay.ends_with(".inputs") || !matches!(blending, Some(Blending::Extrapolate(_))),
        "{replay}: --extrapolate is not supported for .inputs sessions"
    );
    let Renderers {
        reference,
        mut spreads,
        test,
    } = r;
    let last = at.iter().copied().max().unwrap_or(0);
    let mut seen = 0;
    // As the player keeps them: the tick before's display pass and the tick drawn's.
    let (mut before, mut after) = (Capture::default(), Capture::default());
    let predict = |n: u32| {
        matches!(blending, Some(Blending::Extrapolate(_)))
            && at.iter().any(|&a| native::drawn_for(n, a, native::WARM_UP))
    };
    native::drive_predicting(disc, replay, last, Cosmetic::default(), &predict, |t| {
        let wanted = at.contains(&t.n);
        let missing_pred =
            wanted && matches!(blending, Some(Blending::Extrapolate(_))) && t.predicted.is_none();
        let blend = match blending {
            None => None,
            Some(Blending::Interpolate(x)) => {
                std::mem::swap(&mut before, &mut after);
                after.fill(t.game, t.draws);
                Some(Blend {
                    from: &before,
                    t: x,
                })
            }
            Some(Blending::Extrapolate(x)) => {
                if missing_pred {
                    eprintln!(
                        "error: {replay}: frame {} has no predicted frame for --extrapolate (untested)",
                        t.n
                    );
                }
                t.predicted.map(|from| Blend { from, t: 1.0 - x })
            }
        };
        // Only the reference renderer feeds Camera Mode snapshots back into recorded sessions.
        let t_ref = native::Tick { blend, ..*t };
        let t_other = native::Tick {
            snapshot: None,
            ..t_ref
        };
        let draw = at
            .iter()
            .any(|&a| native::drawn_for(t.n, a, native::WARM_UP));
        let r = reference.frame(&t_ref, draw, wanted);
        let shifted: Vec<Rendered> = spreads
            .iter_mut()
            .map(|s| s.frame(&t_other, draw, false))
            .collect();
        if wanted {
            test.aim(r.geometry.as_ref().expect("geometry"), t.draws);
        }
        let s = test.frame(&t_other, draw, wanted);
        if wanted {
            let report = compare(&r, &s, &shifted, scale, out.map(|d| (d, t.n)));
            each(t.n, t.replay_frame, &report, t.draws, missing_pred);
            seen += 1;
        }
        t.n < last
    });
    assert_eq!(seen, at.len(), "{replay}: the match ends before its frames");
}

/// The renderers `--renderer` names: the fast renderer as far as it goes, or the exact
/// renderer (with `--mutate`'s change, for `fast`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Which {
    Exact,
    /// F2: the mesh cache, its vertices transformed on the CPU.
    F2,
    /// F3: F2's meshes transformed on the GPU, each draw's state built from the registers.
    F3,
    /// F4: F3 with materials as records, each frame built before it runs.
    F4,
    /// The fast renderer as far as it goes: F5, F4 with the frame run as it's built.
    Fast,
}

impl Which {
    pub fn parse(s: &str) -> Which {
        match s {
            "exact" => Which::Exact,
            "f2" => Which::F2,
            "f3" => Which::F3,
            "f4" => Which::F4,
            "fast" | "f5" => Which::Fast,
            _ => panic!("--renderer {s}: exact, f2, f3, f4 or fast (f5)"),
        }
    }

    /// The renderer under test this names on `r`, on its threads with `threaded`; none for the
    /// exact renderer.
    pub fn fast(self, r: Renderer, threaded: bool) -> Option<Exact> {
        Some(match self {
            Which::Exact => return None,
            Which::F2 => Exact::f2(r, threaded),
            Which::F3 => Exact::f3(r, threaded),
            Which::F4 => Exact::f4(r, threaded),
            Which::Fast => Exact::fast(r, threaded),
        })
    }
}

/// `melee-render-check fast DISC REPLAY [--renderer exact|f2|f3|fast] [--mutate NAME] [--scale N]
/// [--threaded] [--out DIR] FRAME...`
pub fn cli(args: &[String]) -> ExitCode {
    let (disc, replay) = (&args[1], &args[2]);
    let mut mutation = Mutation::None;
    let mut which = Which::Exact;
    let mut scale = 1;
    let mut threaded = false;
    let mut blending = None;
    let mut out = None;
    let mut adapter = Adapter::Default;
    let mut test_backend = None;
    let mut at = Vec::new();
    let mut rest = args[3..].iter();
    while let Some(a) = rest.next() {
        match a.as_str() {
            "--renderer" => which = Which::parse(rest.next().expect("--renderer NAME")),
            "--mutate" => {
                let m = rest.next().expect("--mutate NAME");
                mutation = Mutation::parse(m).unwrap_or_else(|| {
                    let names: Vec<&str> = Mutation::ALL.iter().map(|x| x.0).collect();
                    panic!("--mutate {m}: one of {}", names.join(", "))
                });
            }
            "--scale" => scale = rest.next().and_then(|s| s.parse().ok()).expect("--scale N"),
            "--threaded" => threaded = true,
            "--adapter" => adapter = Adapter::parse(rest.next().expect("--adapter NAME")),
            "--test-backend" => {
                let b = rest.next().expect("--test-backend NAME");
                test_backend = Some(wgpu::Backends::from_comma_list(b));
            }
            "--interpolate" | "--extrapolate" => {
                let x: f32 = rest
                    .next()
                    .and_then(|s| s.parse().ok())
                    .filter(|x| (0.0..=1.0).contains(x))
                    .expect("--interpolate T or --extrapolate T, T from 0 to 1");
                blending = Some(if a == "--interpolate" {
                    Blending::Interpolate(x)
                } else {
                    Blending::Extrapolate(x)
                });
            }
            "--out" => {
                let d = std::path::PathBuf::from(rest.next().expect("--out DIR"));
                std::fs::create_dir_all(&d).expect("making the output directory");
                out = Some(d);
            }
            n => at.push(n.parse::<u32>().expect("FRAME")),
        }
    }
    at.sort_unstable();
    at.dedup();
    if at.is_empty() {
        eprintln!("render-check fast: at least one FRAME is required");
        return ExitCode::FAILURE;
    }
    let view = if scale == 1 {
        View::REFERENCE
    } else {
        View::console(scale)
    };
    // With --test-backend, the renderer under test draws on that backend's adapter (`--adapter`
    // picks it there) and the reference on the default one: GL's frames against Vulkan's. Both
    // devices are made here, the reference's first, and both instances kept to the end (see
    // `device_on`).
    let (_instance, device, queue, mut adapter_text) = device_on(
        None,
        if test_backend.is_some() {
            &Adapter::Default
        } else {
            &adapter
        },
    );
    let tested = test_backend.map(|b| device_on(Some(b), &adapter));
    let (test_device, test_queue) = tested.as_ref().map_or((&device, &queue), |t| (&t.1, &t.2));
    if let Some(t) = &tested {
        adapter_text = format!("{adapter_text}, the renderer under test on {}", t.3);
    }
    let adapter = adapter_text;
    let mut ref_r = renderer(&device, &queue, view);
    if replay.ends_with(".inputs") {
        // Enable RGB565 snapshot readback on the reference renderer so Camera Mode sessions
        // receive rendered photos (just as `native::renderer` does).
        ref_r.copies_to_memory = vec![4];
    }
    let mut reference = Exact::new(ref_r, false);
    let mut right = Mutated::new(renderer(&device, &queue, view), Mutation::Spread(true));
    let mut left = Mutated::new(renderer(&device, &queue, view), Mutation::Spread(false));
    let mut r = renderer(test_device, test_queue, view);
    // F4 onward draw as after their warm-up: every draw with its specialized shader, made as
    // the draw first needs it (on GL `Serial`: the uber shader, its pipelines made at the draw).
    if matches!(which, Which::F4 | Which::Fast) {
        r.set_tev_mode(if melee_gpu::needs::serial(test_device) {
            melee_gpu::TevMode::Serial
        } else {
            melee_gpu::TevMode::Sync
        });
    }
    let mut test: Box<dyn FrameRenderer> = match which.fast(r, threaded) {
        Some(fast) => {
            let fast = fast.always_streamed();
            assert_eq!(
                mutation,
                Mutation::None,
                "--mutate changes the exact renderer"
            );
            Box::new(fast)
        }
        None => Box::new(Mutated::new(
            renderer(test_device, test_queue, view),
            mutation,
        )),
    };
    println!(
        "{replay}: {} against {} at {scale}x on {adapter}{}",
        test.name(),
        reference.name(),
        blending.map_or(String::new(), |b| format!(", frames blended: {b:?}"))
    );
    let mut failed = 0;
    run(
        disc,
        replay,
        &at,
        scale,
        Renderers {
            reference: &mut reference,
            spreads: vec![&mut right, &mut left],
            test: &mut *test,
        },
        blending,
        out.as_deref(),
        |n, replay_frame, report, draws, missing_pred| {
            let ok = report.within() && !missing_pred;
            failed += usize::from(!ok);
            let verdict = if missing_pred {
                "UNTESTED (missing prediction for --extrapolate)"
            } else if ok {
                "PASS"
            } else {
                "FAIL"
            };
            println!("== frame {n} (replay frame {replay_frame}): {verdict}");
            for l in report.geometry.lines(&|s| exact::describe(draws, s)) {
                println!("  {l}");
            }
            println!("  {}", report.image.line());
        },
    );
    println!(
        "{} of {} frames within tolerance",
        at.len() - failed,
        at.len()
    );
    if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
