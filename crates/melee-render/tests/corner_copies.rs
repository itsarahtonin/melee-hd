//! Cameras that render into the EFB's top left corner and copy it into a texture with the copy's
//! clear bit (Fountain of Dreams' reflection, `grIzumi_801CCEA0`; Pokémon Stadium's text screen,
//! `fn_801D2ED0`) leave nothing in the frame: the copy clears the corner for the screen's pass,
//! at the console's size and at a scaled EFB's. Before melee-render sent those copies, the
//! reflection's 80 by 60 render stayed in the corner and showed through the screen's pass.
//!
//! Each case draws a red quad through a camera onto the corner, then the copy, then the frame's
//! copy to the XFB, and reads the frame back. Skips without a GPU adapter, or on a software one
//! (`melee_gpu::testing`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::OnceLock;

use melee_data::archive::{ArchiveId, Archives, DataRef};
use melee_data::disc::Disc;
use melee_gpu::testing::{FeatureSet, device};
use melee_gpu::{Renderer, SharedSpecialized};
use melee_gx::{Draw as GxDraw, Memory, State};
use melee_render::blend::{Blend, Capture};
use melee_render::frame::{Frames, GAME_ASPECT};
use melee_render::gpu::{Frame, Gpu, Observer};
use melee_render::hsd::magnify::{enlarged_corner, enlarged_reflection};
use melee_sim::game::gr::{fountain_of_dreams, pokemon_stadium};
use melee_sim::game::state::Game;
use melee_sim::game::vs_match::{DiscFile, Match, Settings};
use melee_sim::hsd::cobj::{self, CObjId};
use melee_sim::hsd::display::{CameraView, Draw, Quad};
use melee_sim::input::controller::PadData;
use melee_sim::mtx::Mtx34;
use melee_slippi::{Device, Replay};

const RED: [u8; 4] = [0xFF, 0, 0, 0xFF];
const ASPECT_16_9: f32 = 16.0 / 9.0;

fn shared_specialized() -> SharedSpecialized {
    static SHARED: OnceLock<SharedSpecialized> = OnceLock::new();
    SHARED.get_or_init(SharedSpecialized::default).clone()
}

fn efb_width(scale: u32, aspect: f32) -> u32 {
    (480.0 * scale as f32 * aspect / 2.0).round() as u32 * 2
}

fn make_renderer(scale: u32, width: u32, msaa: u32) -> Option<Renderer> {
    let (dev, queue) = device(FeatureSet::Renderer)?;
    let mut r = Renderer::with_device_efb(dev, queue, scale, width, msaa);
    r.share_specialized(Some(shared_specialized()));
    r.xfb_on_gpu = true;
    r.xfb_readback = true;
    Some(r)
}

/// Records every EFB-to-texture copy `(address, width, height, clear)` observed in the GX stream.
#[derive(Default)]
struct CopySpy(RefCell<Vec<(u32, u32, u32, bool)>>);

impl Observer for CopySpy {
    fn draw(&self, _state: &State, _draw: &GxDraw<'_>, _mem: &dyn Memory) {}

    fn copy(&self, state: &State, value: u32) {
        // Skip XFB copies (bit 14).
        if (value >> 14) & 1 != 0 {
            return;
        }
        let wh = state.bp[0x4A];
        let half = (value >> 9) & 1;
        let width = ((wh & 0x3FF) >> half) + 1;
        let height = (((wh >> 10) & 0x3FF) >> half) + 1;
        let addr = (state.bp[0x4B] & 0x00FF_FFFF) << 5;
        let clear = (value >> 11) & 1 != 0;
        self.0.borrow_mut().push((addr, width, height, clear));
    }
}

/// A camera onto the corner `w` by `h` console pixels: orthographic, its view's middle at the
/// view space's origin, where the quads are.
fn corner_camera(w: u16, h: u16) -> CameraView {
    CameraView {
        viewport: [0.0, f32::from(w), 0.0, f32::from(h)],
        scissor: [0, w, 0, h],
        projection_type: cobj::ORTHO,
        projection: [1.0, -1.0, -1.0, 1.0],
        near: -1.0,
        far: 1.0,
        view_mtx: Mtx34::IDENTITY,
    }
}

/// A match's state with Fountain of Dreams' reflection image and Pokémon Stadium's text screen,
/// as the stages make them (`grIzumi_801CCD98`, `grStadium_801D2BEC`).
fn game() -> Game {
    let mut game = Game::default();
    game.gr.raw_parts_mut().izumi.reflection = Some(fountain_of_dreams::Reflection {
        image: Some(DataRef {
            archive: ArchiveId(0),
            offset: 0,
        }),
        desc: pokemon_stadium::screen_image(80, 60, 4),
        ..Default::default()
    });
    game.gr.raw_parts_mut().stadium.screens[pokemon_stadium::SCREEN_TEXT as usize] =
        Some(pokemon_stadium::Screen {
            desc: pokemon_stadium::screen_image(250, 160, 4),
            ..Default::default()
        });
    game
}

/// The last of two frames, each a red quad drawn onto the `w` by `h` corner and then `copy`,
/// drawn by a renderer `scale` times the console's tall and `width` wide: its size and RGBA.
fn frame(w: u16, h: u16, copy: &Draw, scale: u32, width: u32) -> Option<(u32, u32, Vec<u8>)> {
    // None without a GPU or on a software adapter, where these checks don't hold.
    let mut renderer = melee_gpu::testing::renderer()?;
    renderer.resize_efb(scale, width);
    renderer.xfb_on_gpu = true;
    renderer.xfb_readback = true;
    let mut gpu = Gpu::new(renderer);
    let mut game = game();
    game.objs.display.cameras = vec![corner_camera(w, h)];
    let draws = [
        Draw::Camera(CObjId(0), 0),
        Draw::Quad(Quad {
            x0: -2.0,
            y0: -2.0,
            x1: 2.0,
            y1: 2.0,
            color: RED,
        }),
        Draw::EndCamera,
        copy.clone(),
    ];
    let data = Archives::default();
    let mut frames = Frames::new();
    let mut last = None;
    // The second frame starts from the EFB the first's copy to the XFB cleared, as a match's.
    for _ in 0..2 {
        let fifo = frames.frame(&game, &data, &draws);
        last = gpu.run(&frames.space, &data, &fifo, None).pop();
    }
    let f = last.expect("a frame");
    Some((f.width, f.height, f.rgba))
}

/// How many pixels of the corner (`w` by `h` console pixels, at the frame's scale) are red, and
/// how many it has; with `inset`, its last line left out, which the copy to the XFB's vertical
/// filter blends with the black line below.
fn red_in_corner(
    w: u16,
    h: u16,
    copy: &Draw,
    scale: u32,
    width: u32,
    inset: bool,
) -> Option<(usize, usize)> {
    let (fw, fh, rgba) = frame(w, h, copy, scale, width)?;
    assert_eq!((fw, fh), (width, 480 * scale), "the frame's size");
    let lines = u32::from(h) - u32::from(inset);
    let (cw, ch) = (
        (u32::from(w) * width / 640) as usize,
        (lines * scale) as usize,
    );
    let mut red = 0;
    for y in 0..ch {
        for x in 0..cw {
            let p = &rgba[(y * fw as usize + x) * 4..][..3];
            if p[0] > 0xC0 && p[1] < 0x40 && p[2] < 0x40 {
                red += 1;
            }
        }
    }
    Some((red, cw * ch))
}

/// The scales checked: the console's 640 by 480, and 3x at the game's 73:60 (584 pixels for the
/// console's 640), as the player draws 1440p.
const SCALES: [(u32, u32); 2] = [(1, 640), (3, 3 * 584)];

#[test]
fn the_reflection_copy_clears_its_corner() {
    for (scale, width) in SCALES {
        let Some((red, of)) = red_in_corner(80, 60, &Draw::ReflectionCopy, scale, width, false)
        else {
            return;
        };
        assert_eq!(
            red, 0,
            "{red} of the reflection corner's {of} pixels kept its render at {scale}x"
        );
    }
}

#[test]
fn the_text_screen_copy_clears_its_corner() {
    let copy = Draw::ScreenCopy {
        screen: pokemon_stadium::SCREEN_TEXT,
        x: 0,
        y: 0,
        clear: true,
    };
    for (scale, width) in SCALES {
        let Some((red, of)) = red_in_corner(250, 160, &copy, scale, width, false) else {
            return;
        };
        assert_eq!(
            red, 0,
            "{red} of the text screen corner's {of} pixels kept its render at {scale}x"
        );
    }
}

/// The control: a copy without the clear bit leaves the corner's render, so the quad does draw
/// there and the clear is what takes it away.
#[test]
fn a_copy_without_the_clear_bit_keeps_its_corner() {
    let copy = Draw::ScreenCopy {
        screen: pokemon_stadium::SCREEN_TEXT,
        x: 0,
        y: 0,
        clear: false,
    };
    for (scale, width) in SCALES {
        let Some((red, of)) = red_in_corner(250, 160, &copy, scale, width, true) else {
            return;
        };
        assert_eq!(
            red, of,
            "only {red} of the corner's {of} pixels kept the render at {scale}x"
        );
    }
}

/// Enlarged corner copies record enlarged EFB copy rectangles when configured with `Some(ratio)`,
/// stay at exact console dimensions when `None`, and clear the entire enlarged region leaving zero
/// stray red pixels anywhere in the frame.
#[test]
fn enlarged_corner_copies_scale_and_clear_without_bleed() {
    let text_copy = Draw::ScreenCopy {
        screen: pokemon_stadium::SCREEN_TEXT,
        x: 0,
        y: 0,
        clear: true,
    };
    struct Case {
        name: &'static str,
        w: u16,
        h: u16,
        copy: Draw,
        is_fod: bool,
        ratios: [Option<f32>; 4],
    }
    let cases = [
        Case {
            name: "reflection",
            w: 80,
            h: 60,
            copy: Draw::ReflectionCopy,
            is_fod: true,
            ratios: [None, Some(0.125), Some(0.50), Some(1.0)],
        },
        Case {
            name: "stadium-text",
            w: 250,
            h: 160,
            copy: text_copy,
            is_fod: false,
            ratios: [None, Some(0.39), Some(0.60), Some(0.94)],
        },
    ];
    let data = Archives::default();
    for Case {
        name,
        w,
        h,
        copy,
        is_fod,
        ratios,
    } in cases
    {
        for scale in [1u32, 2, 4] {
            let width = if scale == 1 { 640 } else { 584 * scale };
            let Some(renderer) = make_renderer(scale, width, 1) else {
                return;
            };
            let mut gpu = Gpu::new(renderer);
            let mut game = game();
            game.objs.display.cameras = vec![corner_camera(w, h)];
            let draws = [
                Draw::Camera(CObjId(0), 0),
                Draw::Quad(Quad {
                    x0: -2.0,
                    y0: -2.0,
                    x1: 2.0,
                    y1: 2.0,
                    color: RED,
                }),
                Draw::EndCamera,
                copy.clone(),
            ];
            for ratio in ratios {
                let mut frames = Frames::new();
                if is_fod {
                    frames.hsd.fod_reflection_ratio = ratio;
                } else {
                    frames.hsd.stadium_screen_ratio = ratio;
                }
                let spy = CopySpy::default();
                let mut last = None;
                for _ in 0..2 {
                    spy.0.borrow_mut().clear();
                    let fifo = frames.frame(&game, &data, &draws);
                    last = gpu.run(&frames.space, &data, &fifo, Some(&spy)).pop();
                }
                let f = last.expect("a frame");
                let copies = spy.0.into_inner();
                let (ew, eh) = enlarged_corner(w, h, ratio);
                assert_eq!(
                    copies.len(),
                    1,
                    "{name} at {scale}x ratio {ratio:?}: expected 1 EFB copy, got {copies:?}"
                );
                assert_eq!(
                    (copies[0].1, copies[0].2, copies[0].3),
                    (u32::from(ew), u32::from(eh), true),
                    "{name} at {scale}x ratio {ratio:?}: copy rect mismatch"
                );
                if ratio.is_none() {
                    assert_eq!((ew, eh), (w, h), "{name} with None must stay native");
                }
                let red_total = f
                    .rgba
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .filter(|p| p[0] > 0xC0 && p[1] < 0x40 && p[2] < 0x40)
                    .count();
                assert_eq!(
                    red_total, 0,
                    "{name} at {scale}x ratio {ratio:?}: {red_total} stray red pixels remained in EFB after enlarged copy"
                );
            }
        }
    }
}

/// Computes PSNR (dB) between two RGBA frames of identical dimensions.
fn psnr_rgba(a: &Frame, b: &Frame) -> f64 {
    assert_eq!((a.width, a.height), (b.width, b.height));
    let mut sq = 0u64;
    let mut n = 0u64;
    for (pa, pb) in a
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.rgba.as_chunks::<4>().0)
    {
        for c in 0..3 {
            let d = i64::from(pa[c]) - i64::from(pb[c]);
            sq += (d * d) as u64;
            n += 1;
        }
    }
    if sq == 0 {
        f64::INFINITY
    } else {
        10.0 * (255.0_f64 * 255.0 / (sq as f64 / n as f64)).log10()
    }
}

/// Mean absolute neighbor-pixel RGB gradient inside rows `y0..y1`, columns `x0..x1`: measures
/// high-frequency edge sharpness in a rendered region (higher = sharper detail).
fn gradient_energy(f: &Frame, x0: u32, y0: u32, x1: u32, y1: u32) -> f64 {
    let (x0, x1) = (x0.min(f.width), x1.min(f.width));
    let (y0, y1) = (y0.min(f.height), y1.min(f.height));
    let mut sum = 0u64;
    let mut count = 0u64;
    let px = |x: u32, y: u32| -> &[u8] {
        let i = ((y * f.width + x) * 4) as usize;
        &f.rgba[i..i + 3]
    };
    for y in y0..y1.saturating_sub(1) {
        for x in x0..x1.saturating_sub(1) {
            let a = px(x, y);
            let r = px(x + 1, y);
            let d = px(x, y + 1);
            for c in 0..3 {
                sum += a[c].abs_diff(r[c]) as u64 + a[c].abs_diff(d[c]) as u64;
            }
            count += 1;
        }
    }
    sum as f64 / count.max(1) as f64
}

fn disc_loader(disc: &Disc) -> impl FnMut(&str) -> DiscFile + '_ {
    let mut cache: HashMap<String, (i32, Vec<u8>)> = HashMap::new();
    move |name: &str| {
        let (entrynum, bytes) = cache.entry(name.to_owned()).or_insert_with(|| {
            (
                disc.entrynum(name).expect("a file"),
                disc.read_file(name).expect("a file"),
            )
        });
        DiscFile {
            entrynum: *entrynum,
            bytes: bytes.clone(),
        }
    }
}

struct DrawnConfig {
    scale: u32,
    aspect: f32,
    msaa: u32,
    fast: bool,
    threaded: bool,
    no_screen_shake: bool,
    fod_ratio: Option<f32>,
    ps_ratio: Option<f32>,
}

struct ConfigRunner {
    frames: Frames,
    gpu: Gpu,
}

impl ConfigRunner {
    fn new(cfg: &DrawnConfig, dol: &[u8]) -> Option<Self> {
        let width = if cfg.scale == 1 && cfg.aspect <= GAME_ASPECT + 0.001 {
            640
        } else {
            efb_width(cfg.scale, cfg.aspect)
        };
        let r = make_renderer(cfg.scale, width, cfg.msaa)?;
        let gpu = if cfg.fast {
            Gpu::fast(r, cfg.threaded)
        } else {
            Gpu::new(r)
        };
        let mut frames = Frames::new();
        frames.space.load_dol(dol);
        frames.hsd.widescreen = (cfg.aspect > GAME_ASPECT + 0.001).then_some(cfg.aspect);
        frames.hsd.no_screen_shake = cfg.no_screen_shake;
        frames.hsd.fod_reflection_ratio = cfg.fod_ratio;
        frames.hsd.stadium_screen_ratio = cfg.ps_ratio;
        Some(Self { frames, gpu })
    }

    fn step(
        &mut self,
        game: &Game,
        data: &Archives,
        draws: &[Draw],
        blend: Option<Blend<'_>>,
        draw: bool,
        spy: Option<&CopySpy>,
    ) -> Option<Frame> {
        if !draw {
            let fifo = self.frames.frame_blended(game, data, draws, blend);
            self.gpu.follow(&self.frames.space, data, &fifo);
            return None;
        }
        if let Some(spy) = spy {
            let fifo = self.frames.frame_blended(game, data, draws, blend);
            return self
                .gpu
                .run(&self.frames.space, data, &fifo, Some(spy))
                .into_iter()
                .last();
        }
        self.gpu
            .draw(&mut self.frames, game, data, draws, blend)
            .into_iter()
            .last()
    }
}

/// Real Fountain of Dreams frames: verifies `None` bit-for-bit identity at 1x, enlarged reflection
/// copy dimensions for `Some(0.50)` (default) and `Some(1.0)` (full EFB) across 73:60 and 16:9,
/// measurably sharper water reflection vs `None` baseline at 4x, and Exact/Fast/Threaded/MSAA/
/// widescreen/HFR-blend/no-screen-shake parity.
#[test]
fn fountain_of_dreams_reflection_highres_and_parity() {
    let Some(disc_path) = std::env::var_os("SSBM_DISC") else {
        melee_local_data::skip!("skipped: SSBM_DISC names no disc");
        return;
    };
    if device(FeatureSet::Renderer).is_none() {
        return;
    }
    let disc = Disc::open(&disc_path).expect("the disc");
    let dol = disc.dol().expect("main.dol");
    melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Hardware);

    // Start a live CPU-vs-CPU match on Fountain of Dreams (external stage ID 2) using the
    // benchmark Battlefield replay's header.
    let bf_bytes = std::fs::read(melee_local_data::bench_replay("fox-marth-bf"))
        .expect("fox-marth-bf benchmark replay");
    let replay = Replay::parse(&bf_bytes).expect("a replay");
    let mut start = melee_slippi::start(&replay);
    start.info[0x0E..0x10].copy_from_slice(&2u16.to_be_bytes());
    let settings = Settings::live(&start).expect("FoD settings");
    let mut load = disc_loader(&disc);
    let mut m = Match::start(&settings, &mut load);

    const TARGET: u32 = 220;
    const WARM_UP: u32 = 8;

    let configs = [
        // 0: 1x native default (`None`)
        DrawnConfig {
            scale: 1,
            aspect: GAME_ASPECT,
            msaa: 1,
            fast: false,
            threaded: false,
            no_screen_shake: false,
            fod_ratio: None,
            ps_ratio: None,
        },
        // 1: 1x native 12.5% explicit control (must match `None` bit-for-bit)
        DrawnConfig {
            scale: 1,
            aspect: GAME_ASPECT,
            msaa: 1,
            fast: false,
            threaded: false,
            no_screen_shake: false,
            fod_ratio: Some(0.125),
            ps_ratio: None,
        },
        // 2: 4x 73:60 default 50% Exact
        DrawnConfig {
            scale: 4,
            aspect: GAME_ASPECT,
            msaa: 1,
            fast: false,
            threaded: false,
            no_screen_shake: false,
            fod_ratio: Some(0.50),
            ps_ratio: None,
        },
        // 3: 4x 73:60 native (`None`) control for sharpness comparison
        DrawnConfig {
            scale: 4,
            aspect: GAME_ASPECT,
            msaa: 1,
            fast: false,
            threaded: false,
            no_screen_shake: false,
            fod_ratio: None,
            ps_ratio: None,
        },
        // 4: 4x 73:60 default 50% Fast (threaded)
        DrawnConfig {
            scale: 4,
            aspect: GAME_ASPECT,
            msaa: 1,
            fast: true,
            threaded: true,
            no_screen_shake: false,
            fod_ratio: Some(0.50),
            ps_ratio: None,
        },
        // 5: 2x 16:9 widescreen 50% Exact + MSAA 4x + no_screen_shake
        DrawnConfig {
            scale: 2,
            aspect: ASPECT_16_9,
            msaa: 4,
            fast: false,
            threaded: false,
            no_screen_shake: true,
            fod_ratio: Some(0.50),
            ps_ratio: None,
        },
        // 6: 2x 16:9 widescreen 50% Fast (threaded) + MSAA 4x + no_screen_shake
        DrawnConfig {
            scale: 2,
            aspect: ASPECT_16_9,
            msaa: 4,
            fast: true,
            threaded: true,
            no_screen_shake: true,
            fod_ratio: Some(0.50),
            ps_ratio: None,
        },
        // 7: 2x 16:9 widescreen 100% (full 640x480 EFB) Exact
        DrawnConfig {
            scale: 2,
            aspect: ASPECT_16_9,
            msaa: 1,
            fast: false,
            threaded: false,
            no_screen_shake: false,
            fod_ratio: Some(1.0),
            ps_ratio: None,
        },
    ];
    let mut runners: Vec<ConfigRunner> = configs
        .iter()
        .map(|c| ConfigRunner::new(c, &dol).expect("renderer"))
        .collect();

    let mut prev_capture = Capture::default();
    let mut rendered: Vec<Option<Frame>> = (0..configs.len()).map(|_| None).collect();
    let mut fifo_1x_default = Vec::new();
    let mut fifo_1x_control = Vec::new();
    let spy_50 = CopySpy::default();
    let spy_100_wide = CopySpy::default();
    let mut blended_exact = None;
    let mut blended_fast = None;
    let mut blend_exact_runner = ConfigRunner::new(
        &DrawnConfig {
            scale: 2,
            aspect: GAME_ASPECT,
            msaa: 1,
            fast: false,
            threaded: false,
            no_screen_shake: true,
            fod_ratio: Some(0.50),
            ps_ratio: None,
        },
        &dol,
    )
    .expect("blend exact");
    let mut blend_fast_runner = ConfigRunner::new(
        &DrawnConfig {
            scale: 2,
            aspect: GAME_ASPECT,
            msaa: 1,
            fast: true,
            threaded: false,
            no_screen_shake: true,
            fod_ratio: Some(0.50),
            ps_ratio: None,
        },
        &dol,
    )
    .expect("blend fast");

    for tick in 1..=TARGET {
        let (f, render) = m.step_live_tick(&mut PadData::default);
        assert!(!f.ended, "FoD match ended early at tick {tick}");
        if render {
            let draws = m.render();
            if !draws.is_empty() {
                let draw = tick + WARM_UP >= TARGET;
                let at_target = tick == TARGET;
                if at_target {
                    let mut f_def = Frames::new();
                    f_def.space.load_dol(&dol);
                    fifo_1x_default = f_def.frame(&m.game, &m.data, &draws);
                    let mut f_ctl = Frames::new();
                    f_ctl.space.load_dol(&dol);
                    f_ctl.hsd.fod_reflection_ratio = Some(0.125);
                    fifo_1x_control = f_ctl.frame(&m.game, &m.data, &draws);
                }
                for (idx, runner) in runners.iter_mut().enumerate() {
                    let spy = if at_target && idx == 2 {
                        Some(&spy_50)
                    } else if at_target && idx == 7 {
                        Some(&spy_100_wide)
                    } else {
                        None
                    };
                    if let Some(frame) = runner.step(&m.game, &m.data, &draws, None, draw, spy)
                        && at_target
                    {
                        rendered[idx] = Some(frame);
                    }
                }
                let b = (at_target && prev_capture.is_filled()).then_some(Blend {
                    from: &prev_capture,
                    t: 0.5,
                });
                let be = blend_exact_runner.step(&m.game, &m.data, &draws, b, draw, None);
                let bf = blend_fast_runner.step(&m.game, &m.data, &draws, b, draw, None);
                if at_target {
                    blended_exact = be;
                    blended_fast = bf;
                }
                if tick + 1 == TARGET {
                    prev_capture.fill(&m.game, &draws);
                }
            }
        }
        m.recycle(f);
    }

    // 1. 1x native identity: 0 differing FIFO bytes and 0 differing RGBA pixels (`None` vs 12.5%).
    assert_eq!(fifo_1x_default, fifo_1x_control, "FoD 1x FIFO differed");
    let f1_def = rendered[0].as_ref().expect("1x default");
    let f1_ctl = rendered[1].as_ref().expect("1x control");
    assert_eq!(f1_def.rgba, f1_ctl.rgba, "FoD 1x RGBA pixels differed");

    // 2. Verify enlarged reflection copy rectangles in GX stream (50% 73:60 and 100% 16:9).
    let (w50, h50, _) = enlarged_reflection(80, 60, Some(0.50), None);
    assert_eq!((w50, h50), (320, 240));
    let copies_50 = spy_50.0.into_inner();
    assert!(
        copies_50
            .iter()
            .any(|&(_, w, h, clear)| (w, h, clear) == (u32::from(w50), u32::from(h50), true)),
        "FoD 50% 73:60 missing expected {w50}x{h50} reflection copy: {copies_50:?}"
    );
    let (w100, h100, _) = enlarged_reflection(80, 60, Some(1.0), Some(ASPECT_16_9));
    assert_eq!((w100, h100), (640, 480));
    let copies_100 = spy_100_wide.0.into_inner();
    assert!(
        copies_100
            .iter()
            .any(|&(_, w, h, clear)| (w, h, clear) == (u32::from(w100), u32::from(h100), true)),
        "FoD 100% 16:9 missing expected {w100}x{h100} reflection copy: {copies_100:?}"
    );

    // 3. Sharpness gain: 4x 50% enlarged reflection has strictly higher gradient energy in the
    // water region than the native (`None`) 4x control and differs measurably from 80x60.
    let f4_enlarged = rendered[2].as_ref().expect("4x 50% enlarged");
    let f4_baseline = rendered[3].as_ref().expect("4x native baseline");
    let (y0, y1) = (f4_enlarged.height * 55 / 100, f4_enlarged.height * 75 / 100);
    let (x0, x1) = (f4_enlarged.width * 20 / 100, f4_enlarged.width * 80 / 100);
    let g_enlarged = gradient_energy(f4_enlarged, x0, y0, x1, y1);
    let g_baseline = gradient_energy(f4_baseline, x0, y0, x1, y1);
    let diff_psnr = psnr_rgba(f4_enlarged, f4_baseline);
    eprintln!(
        "FoD 4x water gradient energy: 50% {g_enlarged:.3} vs native {g_baseline:.3} (diff PSNR {diff_psnr:.2} dB)"
    );
    assert!(
        g_enlarged > g_baseline && diff_psnr < 45.0,
        "FoD 4x 50% reflection should be sharper than native ({g_enlarged:.3} vs {g_baseline:.3}, diff PSNR {diff_psnr:.2} dB)"
    );

    // 4. Exact vs Fast parity: 4x 73:60 50% threaded fast, 2x 16:9 50% MSAA4 no-shake threaded
    // fast, and 2x 50% HFR blended (t = 0.5).
    let f4_fast = rendered[4].as_ref().expect("4x fast");
    let p_4x = psnr_rgba(f4_enlarged, f4_fast);
    eprintln!("FoD 4x 73:60 50% Exact vs Threaded Fast PSNR: {p_4x:.2} dB");
    assert!(p_4x >= 40.0, "FoD 4x Exact vs Fast PSNR too low: {p_4x:.2}");

    let f2_wide_exact = rendered[5].as_ref().expect("2x 16:9 MSAA4 exact");
    let f2_wide_fast = rendered[6].as_ref().expect("2x 16:9 MSAA4 fast");
    let p_wide = psnr_rgba(f2_wide_exact, f2_wide_fast);
    eprintln!("FoD 2x 16:9 50% MSAA4 no-shake Exact vs Threaded Fast PSNR: {p_wide:.2} dB");
    assert!(
        p_wide >= 40.0,
        "FoD 2x 16:9 MSAA4 Exact vs Fast PSNR too low: {p_wide:.2}"
    );

    let be = blended_exact.as_ref().expect("blended exact");
    let bf = blended_fast.as_ref().expect("blended fast");
    let p_blend = psnr_rgba(be, bf);
    eprintln!("FoD 2x 50% HFR blend (t=0.5) Exact vs Fast PSNR: {p_blend:.2} dB");
    assert!(
        p_blend >= 40.0,
        "FoD 2x HFR blend Exact vs Fast PSNR too low: {p_blend:.2}"
    );
}

/// Real Pokémon Stadium frames: verifies `None` bit-for-bit identity at 1x, enlarged text screen
/// copy dimensions for `Some(0.60)` (default) and `Some(1.0)` (full aspect-preserving 600x384
/// EFB), measurably sharper jumbotron text vs `None` baseline at 3x, and Exact/Fast/Threaded/
/// MSAA/widescreen/HFR-blend/no-screen-shake parity.
#[test]
fn pokemon_stadium_text_screen_highres_and_parity() {
    let Some(disc_path) = std::env::var_os("SSBM_DISC") else {
        melee_local_data::skip!("skipped: SSBM_DISC names no disc");
        return;
    };
    if device(FeatureSet::Renderer).is_none() {
        return;
    }
    let disc = Disc::open(&disc_path).expect("the disc");
    let dol = disc.dol().expect("main.dol");
    melee_sim::gekko_fp::set_fp_mode(melee_sim::gekko_fp::FpMode::Hardware);

    let ps_bytes = std::fs::read(melee_local_data::bench_replay("fox-marth-ps"))
        .expect("fox-marth-ps benchmark replay");
    let replay = Replay::parse(&ps_bytes).expect("a replay");
    let settings = Settings::from_replay(&melee_slippi::start(&replay)).expect("PS settings");
    let mut load = disc_loader(&disc);
    let mut m = Match::start(&settings, &mut load);

    // Tick 160: early in the match while the jumbotron displays the match scoreboard/timer text
    // (`SCREEN_TEXT`).
    const TARGET: u32 = 160;
    const WARM_UP: u32 = 8;

    let configs = [
        // 0: 1x native default (`None`)
        DrawnConfig {
            scale: 1,
            aspect: GAME_ASPECT,
            msaa: 1,
            fast: false,
            threaded: false,
            no_screen_shake: false,
            fod_ratio: None,
            ps_ratio: None,
        },
        // 1: 1x native 39% explicit control (must match `None` bit-for-bit)
        DrawnConfig {
            scale: 1,
            aspect: GAME_ASPECT,
            msaa: 1,
            fast: false,
            threaded: false,
            no_screen_shake: false,
            fod_ratio: None,
            ps_ratio: Some(0.39),
        },
        // 2: 3x 73:60 default 60% Exact
        DrawnConfig {
            scale: 3,
            aspect: GAME_ASPECT,
            msaa: 1,
            fast: false,
            threaded: false,
            no_screen_shake: false,
            fod_ratio: None,
            ps_ratio: Some(0.60),
        },
        // 3: 3x 73:60 native (`None`) control
        DrawnConfig {
            scale: 3,
            aspect: GAME_ASPECT,
            msaa: 1,
            fast: false,
            threaded: false,
            no_screen_shake: false,
            fod_ratio: None,
            ps_ratio: None,
        },
        // 4: 3x 73:60 default 60% Fast (threaded)
        DrawnConfig {
            scale: 3,
            aspect: GAME_ASPECT,
            msaa: 1,
            fast: true,
            threaded: true,
            no_screen_shake: false,
            fod_ratio: None,
            ps_ratio: Some(0.60),
        },
        // 5: 2x 16:9 widescreen 60% Exact + MSAA 4x + no_screen_shake
        DrawnConfig {
            scale: 2,
            aspect: ASPECT_16_9,
            msaa: 4,
            fast: false,
            threaded: false,
            no_screen_shake: true,
            fod_ratio: None,
            ps_ratio: Some(0.60),
        },
        // 6: 2x 16:9 widescreen 60% Fast (threaded) + MSAA 4x + no_screen_shake
        DrawnConfig {
            scale: 2,
            aspect: ASPECT_16_9,
            msaa: 4,
            fast: true,
            threaded: true,
            no_screen_shake: true,
            fod_ratio: None,
            ps_ratio: Some(0.60),
        },
        // 7: 2x 73:60 100% (clamped to full aspect-preserving 600x384 EFB) Exact
        DrawnConfig {
            scale: 2,
            aspect: GAME_ASPECT,
            msaa: 1,
            fast: false,
            threaded: false,
            no_screen_shake: false,
            fod_ratio: None,
            ps_ratio: Some(1.0),
        },
    ];
    let mut runners: Vec<ConfigRunner> = configs
        .iter()
        .map(|c| ConfigRunner::new(c, &dol).expect("renderer"))
        .collect();

    let mut prev_capture = Capture::default();
    let mut rendered: Vec<Option<Frame>> = (0..configs.len()).map(|_| None).collect();
    let mut fifo_1x_default = Vec::new();
    let mut fifo_1x_control = Vec::new();
    let spy_60 = CopySpy::default();
    let spy_100 = CopySpy::default();
    let mut saw_text_copy = false;
    let mut blended_exact = None;
    let mut blended_fast = None;
    let mut blend_exact_runner = ConfigRunner::new(
        &DrawnConfig {
            scale: 2,
            aspect: GAME_ASPECT,
            msaa: 1,
            fast: false,
            threaded: false,
            no_screen_shake: true,
            fod_ratio: None,
            ps_ratio: Some(0.60),
        },
        &dol,
    )
    .expect("blend exact");
    let mut blend_fast_runner = ConfigRunner::new(
        &DrawnConfig {
            scale: 2,
            aspect: GAME_ASPECT,
            msaa: 1,
            fast: true,
            threaded: false,
            no_screen_shake: true,
            fod_ratio: None,
            ps_ratio: Some(0.60),
        },
        &dol,
    )
    .expect("blend fast");

    for tick in 1..=TARGET {
        let f = m.step_replay(&mut Device(&replay));
        assert!(!f.ended, "PS match ended early at tick {tick}");
        if !f.draws.is_empty() {
            let draw = tick + WARM_UP >= TARGET;
            let at_target = tick == TARGET;
            if draw
                && f.draws.iter().any(|d| {
                    matches!(
                        d,
                        Draw::ScreenCopy {
                            screen: pokemon_stadium::SCREEN_TEXT,
                            clear: true,
                            ..
                        }
                    )
                })
            {
                saw_text_copy = true;
            }
            if at_target {
                let mut f_def = Frames::new();
                f_def.space.load_dol(&dol);
                fifo_1x_default = f_def.frame(&m.game, &m.data, &f.draws);
                let mut f_ctl = Frames::new();
                f_ctl.space.load_dol(&dol);
                f_ctl.hsd.stadium_screen_ratio = Some(0.39);
                fifo_1x_control = f_ctl.frame(&m.game, &m.data, &f.draws);
            }
            for (idx, runner) in runners.iter_mut().enumerate() {
                let spy = if draw && idx == 2 {
                    Some(&spy_60)
                } else if draw && idx == 7 {
                    Some(&spy_100)
                } else {
                    None
                };
                if let Some(frame) = runner.step(&m.game, &m.data, &f.draws, None, draw, spy)
                    && at_target
                {
                    rendered[idx] = Some(frame);
                }
            }
            let b = (at_target && prev_capture.is_filled()).then_some(Blend {
                from: &prev_capture,
                t: 0.5,
            });
            let be = blend_exact_runner.step(&m.game, &m.data, &f.draws, b, draw, None);
            let bf = blend_fast_runner.step(&m.game, &m.data, &f.draws, b, draw, None);
            if at_target {
                blended_exact = be;
                blended_fast = bf;
            }
            if tick + 1 == TARGET {
                prev_capture.fill(&m.game, &f.draws);
            }
        }
        m.recycle(f);
    }

    assert!(
        saw_text_copy,
        "expected SCREEN_TEXT copy during Pokémon Stadium warm-up window"
    );

    // 1. 1x native identity: 0 differing FIFO bytes and 0 differing RGBA pixels (`None` vs 39%).
    assert_eq!(fifo_1x_default, fifo_1x_control, "PS 1x FIFO differed");
    let f1_def = rendered[0].as_ref().expect("1x default");
    let f1_ctl = rendered[1].as_ref().expect("1x control");
    assert_eq!(f1_def.rgba, f1_ctl.rgba, "PS 1x RGBA pixels differed");

    // 2. Verify enlarged text screen copy rectangles in GX stream (60% and 100%).
    let (w60, h60) = enlarged_corner(250, 160, Some(0.60));
    assert_eq!((w60, h60), (400, 256));
    let copies_60 = spy_60.0.into_inner();
    assert!(
        copies_60
            .iter()
            .any(|&(_, w, h, clear)| (w, h, clear) == (u32::from(w60), u32::from(h60), true)),
        "PS 60% missing expected {w60}x{h60} text screen copy: {copies_60:?}"
    );
    let (w100, h100) = enlarged_corner(250, 160, Some(1.0));
    assert_eq!((w100, h100), (600, 384));
    let copies_100 = spy_100.0.into_inner();
    assert!(
        copies_100
            .iter()
            .any(|&(_, w, h, clear)| (w, h, clear) == (u32::from(w100), u32::from(h100), true)),
        "PS 100% missing expected {w100}x{h100} text screen copy: {copies_100:?}"
    );

    // 3. Sharpness gain: 3x 60% enlarged jumbotron text has higher edge gradient in the
    // upper-middle jumbotron band than the native (`None`) 3x control.
    let f3_enlarged = rendered[2].as_ref().expect("3x 60% enlarged");
    let f3_baseline = rendered[3].as_ref().expect("3x native baseline");
    let (y0, y1) = (f3_enlarged.height * 15 / 100, f3_enlarged.height * 55 / 100);
    let (x0, x1) = (f3_enlarged.width * 25 / 100, f3_enlarged.width * 75 / 100);
    let g_enlarged = gradient_energy(f3_enlarged, x0, y0, x1, y1);
    let g_baseline = gradient_energy(f3_baseline, x0, y0, x1, y1);
    let diff_psnr = psnr_rgba(f3_enlarged, f3_baseline);
    eprintln!(
        "PS 3x jumbotron gradient energy: 60% {g_enlarged:.3} vs native {g_baseline:.3} (diff PSNR {diff_psnr:.2} dB)"
    );
    assert!(
        g_enlarged > g_baseline && diff_psnr < 45.0,
        "PS 3x 60% text screen should be sharper than native ({g_enlarged:.3} vs {g_baseline:.3}, diff PSNR {diff_psnr:.2} dB)"
    );

    // 4. Exact vs Fast parity: 3x 73:60 60% threaded fast, 2x 16:9 60% MSAA4 no-shake threaded
    // fast, and 2x 60% HFR blended (t = 0.5).
    let f3_fast = rendered[4].as_ref().expect("3x fast");
    let p_3x = psnr_rgba(f3_enlarged, f3_fast);
    eprintln!("PS 3x 73:60 60% Exact vs Threaded Fast PSNR: {p_3x:.2} dB");
    assert!(p_3x >= 40.0, "PS 3x Exact vs Fast PSNR too low: {p_3x:.2}");

    let f2_wide_exact = rendered[5].as_ref().expect("2x 16:9 MSAA4 exact");
    let f2_wide_fast = rendered[6].as_ref().expect("2x 16:9 MSAA4 fast");
    let p_wide = psnr_rgba(f2_wide_exact, f2_wide_fast);
    eprintln!("PS 2x 16:9 60% MSAA4 no-shake Exact vs Threaded Fast PSNR: {p_wide:.2} dB");
    assert!(
        p_wide >= 40.0,
        "PS 2x 16:9 MSAA4 Exact vs Fast PSNR too low: {p_wide:.2}"
    );

    let be = blended_exact.as_ref().expect("blended exact");
    let bf = blended_fast.as_ref().expect("blended fast");
    let p_blend = psnr_rgba(be, bf);
    eprintln!("PS 2x 60% HFR blend (t=0.5) Exact vs Fast PSNR: {p_blend:.2} dB");
    assert!(
        p_blend >= 40.0,
        "PS 2x HFR blend Exact vs Fast PSNR too low: {p_blend:.2}"
    );
}
