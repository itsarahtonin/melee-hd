// SPDX-License-Identifier: GPL-3.0-or-later

//! `melee-render-check filters`: native frames drawn with each of the player's Texture
//! filtering, Supersampling and Sharpening on (task 17 of docs/milestone-7.md), beside the frame
//! with them off, for looking at by eye. Each image is the picture at the scale's size: the
//! frame as drawn for off and texture filtering, filtered down for supersampling (the EFB drawn
//! at the scale times its factor) and sharpened from the plain frame for sharpening, as the
//! player's present makes them (`melee_gpu::post`). The Screen filter's (task 18) are drawn at
//! a window's height ([`Screen`]): the CRT filter's on the frame (`crt`) and after
//! supersampling and sharpening (`ssaa2_sharpen50_crt`), and each preset's (`preset_NAME`, or
//! `preset_NAME_failed` with why on stderr, the picture as it is without one).

use std::path::Path;

use melee_gpu::post::{self, Filters, Post};
use melee_gpu::{Anisotropy, Frame};

use crate::native;

/// What each renderer draws: its name in the files, its scale's factor and texture filtering.
const RENDERERS: [(&str, u32, u32); 7] = [
    ("off", 1, 1),
    ("af2", 1, 2),
    ("af4", 1, 4),
    ("af8", 1, 8),
    ("af16", 1, 16),
    ("ssaa2", 2, 1),
    ("ssaa4", 4, 1),
];

/// The Screen filter's images: their height (a window's, where the console's lines are some
/// pixels each), and the presets to draw.
pub struct Screen {
    pub height: u32,
    pub presets: Vec<std::path::PathBuf>,
}

/// Draws `at`'s frames of the replay at `scale` (as wide as `aspect` shows them) into `dir`:
/// `frame_N_NAME.png` for each, listed on stdout.
pub fn run(
    disc: &str,
    replay: &str,
    dir: &Path,
    scale: u32,
    aspect: f32,
    screen: &Screen,
    at: &[u32],
) {
    std::fs::create_dir_all(dir).expect("making the output directory");
    let width = |s: u32| (480.0 * s as f32 * aspect / 2.0).round() as u32 * 2;
    let widescreen = (aspect > melee_render::frame::GAME_ASPECT + 0.001).then_some(aspect);
    let mut gpus = Vec::new();
    let renderers = RENDERERS
        .iter()
        .map(|&(_, factor, samples)| {
            let mut r = native::renderer();
            let s = (scale * factor).min(8);
            r.resize_efb(s, width(s));
            (r.xfb_on_gpu, r.xfb_readback) = (true, true);
            r.set_anisotropy(Anisotropy::new(samples));
            gpus.push((r.device().clone(), r.queue().clone()));
            r
        })
        .collect();
    let (w, h) = (width(scale), 480 * scale);
    let save = |n: u32, name: &str, frame: &Frame| {
        if frame.width == 0 || frame.height == 0 {
            eprintln!("frame {n} ({name}) is empty; skipping PNG");
            return;
        }
        let path = dir.join(format!("frame_{n}_{name}.png"));
        frame.save_png(&path).expect("saving a frame");
        println!("{}", path.display());
    };
    let filtered_at =
        |gpu: &(wgpu::Device, wgpu::Queue), frame: &Frame, filters: Filters, (w, h)| {
            if frame.width == 0 || frame.height == 0 {
                return (
                    Frame::from_rgba(0, 0, Vec::new()),
                    melee_gpu::preset::State::Off,
                );
            }
            let Some(texture) = frame.texture.as_ref() else {
                return (
                    Frame::from_rgba(0, 0, Vec::new()),
                    melee_gpu::preset::State::Off,
                );
            };
            let (device, queue) = gpu;
            let mut post = Post::new(device, wgpu::TextureFormat::Rgba8Unorm);
            let rgba = post.image(device, queue, texture, w, h, &filters);
            let state = post.preset_state();
            (Frame::from_rgba(w, h, rgba), state)
        };
    let filtered = |gpu: &(wgpu::Device, wgpu::Queue), frame: &Frame, filters: Filters| {
        filtered_at(gpu, frame, filters, (w, h)).0
    };
    let screen_size = (
        (screen.height as f32 * aspect / 2.0).round() as u32 * 2,
        screen.height,
    );
    for (n, images) in native::draw_with(disc, replay, at, renderers, widescreen) {
        for ((name, factor, _), (image, gpu)) in RENDERERS.iter().zip(images.iter().zip(&gpus)) {
            if *factor == 1 {
                save(n, name, image);
            } else {
                let filters = Filters {
                    supersampling: *factor,
                    sharpening: None,
                    ..Filters::OFF
                };
                save(n, name, &filtered(gpu, image, filters));
            }
        }
        for strength in [50, 100] {
            let filters = Filters {
                sharpening: Some(strength),
                ..Filters::OFF
            };
            save(
                n,
                &format!("sharpen{strength}"),
                &filtered(&gpus[0], &images[0], filters),
            );
        }
        let both = Filters {
            supersampling: 2,
            sharpening: Some(50),
            ..Filters::OFF
        };
        save(
            n,
            "ssaa2_sharpen50",
            &filtered(&gpus[5], &images[5], both.clone()),
        );
        let crt = Filters {
            screen: post::Screen::Crt,
            ..Filters::OFF
        };
        save(
            n,
            "crt",
            &filtered_at(&gpus[0], &images[0], crt, screen_size).0,
        );
        let all = Filters {
            screen: post::Screen::Crt,
            ..both
        };
        let (image, _) = filtered_at(&gpus[5], &images[5], all, screen_size);
        save(n, "ssaa2_sharpen50_crt", &image);
        // The built-in crt-royale, unpacked into the system's temporary folder.
        let royale = post::Screen::Royale(std::env::temp_dir().join("melee-render-check-presets"));
        let presets = std::iter::once(("crt_royale".to_owned(), royale)).chain(
            screen.presets.iter().map(|path| {
                let name = path
                    .file_stem()
                    .map_or_else(String::new, |s| s.to_string_lossy().into_owned());
                (format!("preset_{name}"), post::Screen::Preset(path.clone()))
            }),
        );
        for (name, screen) in presets {
            let path = screen.preset().expect("a preset").path();
            let filters = Filters {
                screen,
                ..Filters::OFF
            };
            let (image, state) = filtered_at(&gpus[0], &images[0], filters, screen_size);
            match state {
                melee_gpu::preset::State::Failed(why) => {
                    eprintln!("{}: {why}", path.display());
                    save(n, &format!("{name}_failed"), &image);
                }
                _ => save(n, &name, &image),
            }
        }
    }
}
