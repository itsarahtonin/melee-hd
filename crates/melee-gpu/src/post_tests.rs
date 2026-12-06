// SPDX-License-Identifier: GPL-3.0-or-later

//! The present's filters (`post`): supersampling's filter down averages every texel under a
//! pixel, and sharpening leaves flat areas alone and steepens edges, more with more strength.
//! Skips without a GPU adapter, or on a software one.

use crate::post::{Filters, Post, Screen};

fn device() -> Option<(wgpu::Device, wgpu::Queue)> {
    crate::testing::device(crate::testing::FeatureSet::Plain)
}

/// An RGBA8 texture `w` by `h` of `rgba`, as the frames the renderer leaves on the GPU are.
fn texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    w: u32,
    h: u32,
    rgba: &[u8],
) -> wgpu::Texture {
    let size = wgpu::Extent3d {
        width: w,
        height: h,
        depth_or_array_layers: 1,
    };
    let t = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        t.as_image_copy(),
        rgba,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(w * 4),
            rows_per_image: Some(h),
        },
        size,
    );
    t
}

#[test]
fn off_is_the_plain_blit() {
    assert!(Filters::OFF.is_off());
    let on = |supersampling, sharpening, screen| Filters {
        supersampling,
        sharpening,
        screen,
    };
    assert!(!on(2, None, Screen::None).is_off() && !on(1, Some(0), Screen::None).is_off());
    assert!(!on(1, None, Screen::Crt).is_off());
    assert!(!on(1, None, Screen::Preset("a.slangp".into())).is_off());
}

/// Frames at twice and four times the picture's size each way, filtered down to it: every pixel
/// the average of the texels under it. A checkerboard of single texels comes out mid gray; at
/// four times, a grid with one texel in each 4 by 4 block white comes out a sixteenth of white,
/// where one bilinear sample at the pixel's middle (the plain blit's, which reads only the
/// block's middle 2 by 2) would give black.
#[test]
fn supersampling_averages_the_texels_under_each_pixel() {
    let Some((device, queue)) = device() else {
        return;
    };
    let mut post = Post::new(&device, wgpu::TextureFormat::Rgba8Unorm);
    fn checkerboard(x: u32, y: u32) -> bool {
        (x + y) % 2 == 1
    }
    fn grid(x: u32, y: u32) -> bool {
        x.is_multiple_of(4) && y.is_multiple_of(4)
    }
    // Each case: the factor, which texels are white, and the gray every pixel comes out.
    type Case = (u32, fn(u32, u32) -> bool, i32);
    let cases: [Case; 3] = [
        (2, checkerboard, 128),
        (4, checkerboard, 128),
        (4, grid, 16),
    ];
    for (factor, white, expected) in cases {
        let (w, h) = (64, 48);
        let (fw, fh) = (w * factor, h * factor);
        let rgba: Vec<u8> = (0..fw * fh)
            .flat_map(|i| {
                let v = if white(i % fw, i / fw) { 255 } else { 0 };
                [v, v, v, 255]
            })
            .collect();
        let frame = texture(&device, &queue, fw, fh, &rgba);
        let filters = Filters {
            supersampling: factor,
            sharpening: None,
            screen: Screen::None,
        };
        let out = post.image(&device, &queue, &frame, w, h, &filters);
        let worst = out
            .chunks(4)
            .map(|p| (i32::from(p[0]) - expected).abs())
            .max()
            .unwrap();
        assert!(worst <= 1, "{factor}x: a pixel {worst} off {expected}");
    }
}

/// Sharpening: a flat image comes back as it was; across an edge between 64 and 192, the dark
/// side darkens and the bright side brightens, more at full strength than at none, and away from
/// the edge nothing changes.
#[test]
fn sharpening_steepens_edges_and_leaves_flat_areas() {
    let Some((device, queue)) = device() else {
        return;
    };
    let mut post = Post::new(&device, wgpu::TextureFormat::Rgba8Unorm);
    let (w, h) = (32, 8);
    let sharpened = |post: &mut Post, rgba: &[u8], strength| {
        let frame = texture(&device, &queue, w, h, rgba);
        let filters = Filters {
            supersampling: 1,
            sharpening: Some(strength),
            screen: Screen::None,
        };
        post.image(&device, &queue, &frame, w, h, &filters)
    };
    let flat: Vec<u8> = [100, 150, 200, 255].repeat((w * h) as usize);
    let out = sharpened(&mut post, &flat, 100);
    assert!(
        out.chunks(4).all(|p| p[..3]
            .iter()
            .zip([100, 150, 200])
            .all(|(&a, b)| a.abs_diff(b) <= 1)),
        "a flat image changed"
    );
    let edge: Vec<u8> = (0..w * h)
        .flat_map(|i| {
            let v = if i % w < w / 2 { 64 } else { 192 };
            [v, v, v, 255]
        })
        .collect();
    let at = |out: &[u8], x: u32| out[((3 * w + x) * 4) as usize];
    let none = sharpened(&mut post, &edge, 0);
    let full = sharpened(&mut post, &edge, 100);
    let (dark, bright) = (w / 2 - 1, w / 2);
    assert!(
        at(&none, dark) < 64 && at(&none, bright) > 192,
        "no steeper at 0"
    );
    assert!(
        at(&full, dark) < at(&none, dark) && at(&full, bright) > at(&none, bright),
        "full strength no steeper than none"
    );
    for out in [&none, &full] {
        assert!(at(out, 4).abs_diff(64) <= 1 && at(out, w - 4).abs_diff(192) <= 1);
    }
}

/// The screen filter only: `rgba` (`fw` by `fh`) into an image `w` by `h` through `screen`.
fn screened(
    post: &mut Post,
    (device, queue): (&wgpu::Device, &wgpu::Queue),
    (fw, fh, rgba): (u32, u32, &[u8]),
    (w, h): (u32, u32),
    screen: Screen,
) -> Vec<u8> {
    let frame = texture(device, queue, fw, fh, rgba);
    let filters = Filters {
        screen,
        ..Filters::OFF
    };
    post.image(device, queue, &frame, w, h, &filters)
}

/// The CRT filter on a flat gray picture 4 pixels a console line: the rows at the lines'
/// middles are brighter than those between them, the same in every line but the outer two; the aperture
/// grille's stripes give each of three columns in turn its own colour the most light; and the
/// picture keeps its light on average (in linear light, within a tenth). At 1 pixel a line
/// there are no lines to draw: every row is the same.
#[test]
fn the_crt_filter_draws_the_console_s_lines_and_a_grille() {
    let Some((device, queue)) = device() else {
        return;
    };
    let mut post = Post::new(&device, wgpu::TextureFormat::Rgba8Unorm);
    let gpu = (&device, &queue);
    let (fw, fh) = (64, 480);
    let gray: Vec<u8> = [128, 128, 128, 255].repeat((fw * fh) as usize);
    let (w, h) = (48, 480 * 4);
    let out = screened(&mut post, gpu, (fw, fh, &gray), (w, h), Screen::Crt);
    let px = |out: &[u8], x: u32, y: u32, c: usize| out[((y * w + x) * 4) as usize + c];
    let sum = |out: &[u8], y: u32| (0..3).map(|c| u32::from(px(out, 0, y, c))).sum::<u32>();
    for line in [0, 100, 239, 479] {
        let (top, middle) = (line * 4, line * 4 + 1);
        assert!(
            sum(&out, middle) > sum(&out, top) + 30,
            "line {line}: {} at its middle, {} at its edge",
            sum(&out, middle),
            sum(&out, top)
        );
        // The first and last lines lack a beam beside them.
        if (1..479).contains(&line) {
            assert_eq!(
                sum(&out, middle),
                sum(&out, 4 + 1),
                "line {line} unlike line 1"
            );
        }
    }
    for x in 0..6 {
        let brightest = (0..3).max_by_key(|&c| px(&out, x, 1, c)).unwrap();
        assert_eq!(brightest, (x % 3) as usize, "column {x}'s stripe");
    }
    let linear = |v: u8| (f64::from(v) / 255.0).powf(2.2);
    let mean = out
        .chunks(4)
        .map(|p| linear(p[0]) + linear(p[1]) + linear(p[2]))
        .sum::<f64>()
        / (3 * w * h) as f64;
    let want = linear(128);
    assert!(
        (mean / want - 1.0).abs() < 0.1,
        "mean light {mean}, the picture's {want}"
    );
    let small = screened(&mut post, gpu, (fw, fh, &gray), (w, 480), Screen::Crt);
    assert!(
        (1..480).all(|y| sum(&small, y) == sum(&small, 0)),
        "lines at 1 pixel a line"
    );
}

#[test]
fn draw_into_matches_draw_across_repeated_frames() {
    let Some((device, queue)) = device() else {
        return;
    };
    let (w, h) = (32, 24);
    let rgba: Vec<u8> = (0..w * h)
        .flat_map(|i| {
            let (x, y) = (i % w, i / w);
            [(x * 7) as u8, (y * 9) as u8, ((x + y) * 3) as u8, 255]
        })
        .collect();
    let frame = texture(&device, &queue, w, h, &rgba);
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("post draw_into test"),
        size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    let mut post = Post::with_cache(&device, wgpu::TextureFormat::Rgba8Unorm, None);
    let filters = Filters {
        supersampling: 1,
        sharpening: Some(50),
        screen: Screen::None,
    };
    let rect = [0.0, 0.0, w as f32, h as f32];
    post.draw(&device, &queue, &frame, &view, rect, &filters, None);
    let via_draw = crate::post::read_rgba8(&device, &queue, &target);

    // Draw twice via `draw_into` (exercises cached `mid`, `frame_groups`, and dirty-checked params).
    for _ in 0..2 {
        let mut encoder = device.create_command_encoder(&Default::default());
        post.draw_into(
            &device,
            &queue,
            &mut encoder,
            &frame,
            &view,
            rect,
            &filters,
            None,
        );
        queue.submit([encoder.finish()]);
        let via_draw_into = crate::post::read_rgba8(&device, &queue, &target);
        assert_eq!(via_draw_into, via_draw);
    }
}

/// `Post::release_unused` (and `Post::forget_preset`) releases cached intermediate textures and
/// frame bind groups that the active filter configuration no longer uses.
#[test]
fn release_unused_drops_inactive_intermediates_and_frame_groups() {
    let Some((device, queue)) = device() else {
        return;
    };
    let (w, h) = (32, 24);
    let rgba = vec![128u8; (w * 2 * h * 2 * 4) as usize];
    let frame = texture(&device, &queue, w * 2, h * 2, &rgba);
    let mut post = Post::new(&device, wgpu::TextureFormat::Rgba8Unorm);

    // Sharpening populates `mid` and `frame_groups`.
    let sharpen = Filters {
        supersampling: 1,
        sharpening: Some(50),
        screen: Screen::None,
    };
    let _ = post.image(&device, &queue, &frame, w, h, &sharpen);
    let (has_mid, screen_mids, groups) = post.cached_state();
    assert!(has_mid, "sharpening must allocate mid");
    assert_eq!(screen_mids, [false, false, false]);
    assert!(groups > 0, "draw must cache frame bind group");

    // Switching to CRT + supersampling + sharpening drops `mid` and populates `screen_mids[0..2]`.
    let crt_full = Filters {
        supersampling: 2,
        sharpening: Some(50),
        screen: Screen::Crt,
    };
    let _ = post.image(&device, &queue, &frame, w, h, &crt_full);
    let (has_mid, screen_mids, groups) = post.cached_state();
    assert!(!has_mid, "CRT mode must release unused mid");
    assert_eq!(screen_mids, [true, true, false]);
    assert!(groups > 0);

    // Turning off supersampling and sharpening under CRT drops `screen_mids[0]` and `screen_mids[1]`.
    let crt_only = Filters {
        supersampling: 1,
        sharpening: None,
        screen: Screen::Crt,
    };
    post.release_unused(&crt_only);
    let (has_mid, screen_mids, _) = post.cached_state();
    assert!(!has_mid);
    assert_eq!(screen_mids, [false, false, false]);

    // Re-populate `screen_mids` and `frame_groups`, then turn filters off via `release_unused`.
    let _ = post.image(&device, &queue, &frame, w, h, &crt_full);
    post.release_unused(&Filters::OFF);
    assert_eq!(
        post.cached_state(),
        (false, [false, false, false], 0),
        "release_unused(&Filters::OFF) must clear mid, screen_mids, and frame_groups"
    );

    // `forget_preset` must likewise drop `mid`, `screen_mids`, and `frame_groups`.
    let _ = post.image(&device, &queue, &frame, w, h, &sharpen);
    assert!(post.cached_state().0 && post.cached_state().2 > 0);
    post.forget_preset(&device, &queue);
    assert_eq!(
        post.cached_state(),
        (false, [false, false, false], 0),
        "forget_preset must release cached intermediates and frame_groups"
    );
}

#[test]
fn frame_groups_cache_holds_six_and_evicts_lru() {
    let Some((device, queue)) = device() else {
        return;
    };
    let (w, h) = (16, 16);
    let rgba = vec![96u8; (w * h * 4) as usize];
    let frames: Vec<_> = (0..7)
        .map(|_| texture(&device, &queue, w, h, &rgba))
        .collect();
    let mut post = Post::new(&device, wgpu::TextureFormat::Rgba8Unorm);
    let sharpen = Filters {
        supersampling: 1,
        sharpening: Some(50),
        screen: Screen::None,
    };
    for f in &frames[..6] {
        let _ = post.image(&device, &queue, f, w, h, &sharpen);
    }
    assert_eq!(post.cached_state().2, 6);
    // Touching frames[0] promotes it to MRU so frames[1] becomes the LRU victim when frames[6] arrives.
    let _ = post.image(&device, &queue, &frames[0], w, h, &sharpen);
    let _ = post.image(&device, &queue, &frames[6], w, h, &sharpen);
    let cached = post.cached_frame_textures();
    assert_eq!(cached.len(), 6);
    assert!(
        cached.contains(&frames[0]),
        "recently used frame must stay cached"
    );
    assert!(
        !cached.contains(&frames[1]),
        "least recently used frame must be evicted"
    );
    assert!(
        cached.contains(&frames[6]),
        "newly drawn frame must be cached"
    );
}

/// Serializes preset tests that observe process-wide `preset::ERROR_SCOPE` / `ACTIVE_LOADERS`.
#[cfg(feature = "presets")]
static PRESET_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// A RetroArch preset of one pass that inverts the picture draws it inverted, through
/// librashader on the device; a preset that can't be loaded (a shader that doesn't compile, a
/// file that isn't there) says why and leaves the picture as it is without one.
#[cfg(feature = "presets")]
#[test]
fn a_preset_draws_and_one_that_fails_leaves_the_picture() {
    let _serial = PRESET_TESTS.lock().unwrap_or_else(|p| p.into_inner());
    use crate::preset::State;
    let Some((device, queue)) = device() else {
        return;
    };
    let gpu = (&device, &queue);
    let dir = std::env::temp_dir().join(format!("melee-gpu-preset-{}", std::process::id()));
    let invert = crate::testing::write_preset(&dir, "invert", crate::testing::INVERT_PRESET);
    let broken = crate::testing::write_preset(&dir, "broken", crate::testing::BROKEN_PRESET);
    let (w, h) = (16, 8);
    let rgba: Vec<u8> = (0..w * h)
        .flat_map(|i| [(i * 2) as u8, 40, 200, 255])
        .collect();
    let mut post = Post::new(&device, wgpu::TextureFormat::Rgba8Unorm);
    let plain = screened(&mut post, gpu, (w, h, &rgba), (w, h), Screen::None);
    assert_eq!(plain, rgba, "the picture without a filter");
    let out = screened(
        &mut post,
        gpu,
        (w, h, &rgba),
        (w, h),
        Screen::Preset(invert.clone()),
    );
    assert_eq!(post.preset_state(), State::Ready);
    let inverted: Vec<u8> = rgba
        .chunks(4)
        .flat_map(|p| [255 - p[0], 255 - p[1], 255 - p[2], 255])
        .collect();
    assert_eq!(out, inverted, "the inverting preset's picture");
    for bad in [broken, dir.join("missing.slangp")] {
        let out = screened(
            &mut post,
            gpu,
            (w, h, &rgba),
            (w, h),
            Screen::Preset(bad.clone()),
        );
        let State::Failed(why) = post.preset_state() else {
            panic!("{}: {:?}", bad.display(), post.preset_state());
        };
        assert!(!why.is_empty());
        assert_eq!(out, plain, "{}: the picture changed ({why})", bad.display());
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The built-in crt-royale unpacks into its folder, loads (saying since when while it does) and
/// draws a 240-line picture 4 pixels a line as a CRT: not the picture as it is, its light kept
/// within a factor of four on average, and its lines drawn (rows within a line differing).
#[cfg(feature = "presets")]
#[test]
fn the_built_in_crt_royale_draws_a_crt() {
    let _serial = PRESET_TESTS.lock().unwrap_or_else(|p| p.into_inner());
    use crate::preset::State;
    let Some((device, queue)) = device() else {
        return;
    };
    let gpu = (&device, &queue);
    let dir = std::env::temp_dir().join(format!("melee-gpu-royale-post-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (fw, fh) = (320, 240);
    let rgba: Vec<u8> = (0..fw * fh)
        .flat_map(|i| {
            let (x, y) = (i % fw, i / fw);
            [(x * 255 / fw) as u8, 160, (y * 255 / fh) as u8, 255]
        })
        .collect();
    let (w, h) = (1280, 960);
    let mut post = Post::new(&device, wgpu::TextureFormat::Rgba8Unorm);
    let plain = screened(&mut post, gpu, (fw, fh, &rgba), (w, h), Screen::None);
    let filters = Filters {
        screen: Screen::Royale(dir.clone()),
        ..Filters::OFF
    };
    let started = std::time::Instant::now();
    post.encode(
        &device,
        &queue,
        &mut device.create_command_encoder(&Default::default()),
        &texture(&device, &queue, fw, fh, &rgba),
        &device
            .create_texture(&wgpu::TextureDescriptor {
                label: None,
                size: wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            })
            .create_view(&Default::default()),
        [0.0, 0.0, w as f32, h as f32],
        &filters,
        None,
    );
    // Since when first: still loading after, it was loading then (it may load in between).
    let since = post.preset_loading_since();
    if post.preset_state() == State::Loading {
        assert!(since.is_some(), "loading, since when");
    }
    let out = screened(
        &mut post,
        gpu,
        (fw, fh, &rgba),
        (w, h),
        filters.screen.clone(),
    );
    assert_eq!(
        post.preset_state(),
        State::Ready,
        "{:?}",
        post.preset_state()
    );
    eprintln!(
        "crt-royale unpacked, loaded and drew in {:?}",
        started.elapsed()
    );
    assert_eq!(post.preset_loading_since(), None, "loaded");
    assert!(crate::royale::path_in(&dir).is_file(), "unpacked");
    assert_ne!(out, plain, "drawn as a CRT");
    let mean = |px: &[u8]| px.iter().map(|&v| f64::from(v)).sum::<f64>() / px.len() as f64;
    let (got, was) = (mean(&out), mean(&plain));
    assert!(
        got > was / 4.0 && got < was * 4.0,
        "light {got} against {was}"
    );
    // A line's rows in the picture's middle: 4 of them, not all alike.
    let row = |y: u32| mean(&out[(y * w * 4) as usize..((y + 1) * w * 4) as usize]);
    let line: Vec<f64> = (480..484).map(row).collect();
    let spread = line.iter().cloned().fold(f64::MIN, f64::max)
        - line.iter().cloned().fold(f64::MAX, f64::min);
    assert!(spread > 2.0, "the line's rows {line:?}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Dropping `Post` while preset loads are in flight joins every loader thread, and calling
/// `Post::draw` while a preset is loading does not race validation error scopes with `preset::load`.
#[cfg(feature = "presets")]
#[test]
fn preset_drop_joins_in_flight_loaders_and_draw_avoids_scope_race() {
    let _serial = PRESET_TESTS.lock().unwrap_or_else(|p| p.into_inner());
    let Some((device, queue)) = device() else {
        return;
    };
    let dir = std::env::temp_dir().join(format!("melee-gpu-preset-drop-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let invert = crate::testing::write_preset(&dir, "invert", crate::testing::INVERT_PRESET);
    let (w, h) = (16, 8);
    let rgba = vec![128u8; (w * h * 4) as usize];
    let frame = texture(&device, &queue, w, h, &rgba);
    let out = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = out.create_view(&Default::default());
    let mut post = Post::new(&device, wgpu::TextureFormat::Rgba8Unorm);
    let f1 = Filters {
        screen: Screen::Royale(dir.join("royale")),
        ..Filters::OFF
    };
    let f2 = Filters {
        screen: Screen::Preset(invert),
        ..Filters::OFF
    };
    // Kick off Royale load and immediately draw several frames while it compiles, then switch to
    // another preset (abandoning the Royale load) and drop `Post` without waiting.
    for _ in 0..4 {
        post.draw(
            &device,
            &queue,
            &frame,
            &view,
            [0.0, 0.0, w as f32, h as f32],
            &f1,
            None,
        );
    }
    post.draw(
        &device,
        &queue,
        &frame,
        &view,
        [0.0, 0.0, w as f32, h as f32],
        &f2,
        None,
    );
    // `Drop` must join both the active and abandoned `"preset"` threads cleanly.
    drop(post);
    assert_eq!(
        crate::preset::active_loaders(),
        0,
        "a preset loader thread outlived Post::drop"
    );
    assert!(
        crate::preset::try_lock_error_scope().is_some(),
        "validation error scope lock remained held after Post::drop"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// `Post::draw_into` renders a ready RetroArch preset cleanly and catches deferred command-encoder
/// / render-pass validation errors inside its validation error scope, failing the preset instead
/// of leaking an uncaptured error to the device.
#[cfg(feature = "presets")]
#[test]
fn draw_into_with_preset_draws_and_catches_validation_error() {
    let _serial = PRESET_TESTS.lock().unwrap_or_else(|p| p.into_inner());
    use crate::preset::State;
    let Some((device, queue)) = device() else {
        return;
    };
    let dir = std::env::temp_dir().join(format!("melee-gpu-preset-scope-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let invert = crate::testing::write_preset(&dir, "invert", crate::testing::INVERT_PRESET);
    let (w, h) = (16, 8);
    let rgba: Vec<u8> = (0..w * h)
        .flat_map(|i| [(i * 2) as u8, 40, 200, 255])
        .collect();
    let frame = texture(&device, &queue, w, h, &rgba);
    let make_target = |format: wgpu::TextureFormat| {
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some("post preset scope test"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        })
    };
    let good_target = make_target(wgpu::TextureFormat::Rgba8Unorm);
    let good_view = good_target.create_view(&Default::default());
    let rect = [0.0, 0.0, w as f32, h as f32];
    let filters = Filters {
        screen: Screen::Preset(invert),
        ..Filters::OFF
    };
    let mut post = Post::new(&device, wgpu::TextureFormat::Rgba8Unorm);
    post.wait_for_preset(&device, &queue, &filters);
    assert_eq!(post.preset_state(), State::Ready);

    // Happy path through `draw_into`: preset runs and inverts the picture.
    let mut encoder = device.create_command_encoder(&Default::default());
    post.draw_into(
        &device,
        &queue,
        &mut encoder,
        &frame,
        &good_view,
        rect,
        &filters,
        None,
    );
    queue.submit([encoder.finish()]);
    assert_eq!(post.preset_state(), State::Ready);
    let inverted: Vec<u8> = rgba
        .chunks(4)
        .flat_map(|p| [255 - p[0], 255 - p[1], 255 - p[2], 255])
        .collect();
    assert_eq!(
        crate::post::read_rgba8(&device, &queue, &good_target),
        inverted
    );

    // Deferred render-pass validation error (target format mismatches Post's pipeline format)
    // must be caught inside `draw_into`'s error scope on `preset_encoder.finish()` + submit,
    // marking the preset failed rather than escaping as an uncaptured device error.
    let bad_target = make_target(wgpu::TextureFormat::Bgra8Unorm);
    let bad_view = bad_target.create_view(&Default::default());
    let mut bad_encoder = device.create_command_encoder(&Default::default());
    let fallback_scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    post.draw_into(
        &device,
        &queue,
        &mut bad_encoder,
        &frame,
        &bad_view,
        rect,
        &filters,
        None,
    );
    let _ = bad_encoder.finish();
    let _ = pollster::block_on(fallback_scope.pop());
    let State::Failed(why) = post.preset_state() else {
        panic!(
            "expected preset to fail on deferred validation error, got {:?}",
            post.preset_state()
        );
    };
    assert!(!why.is_empty());

    // Subsequent `draw_into` on a valid target draws the clean non-preset fallback.
    let mut encoder = device.create_command_encoder(&Default::default());
    post.draw_into(
        &device,
        &queue,
        &mut encoder,
        &frame,
        &good_view,
        rect,
        &filters,
        None,
    );
    queue.submit([encoder.finish()]);
    assert_eq!(crate::post::read_rgba8(&device, &queue, &good_target), rgba);
    let _ = std::fs::remove_dir_all(&dir);
}
