// SPDX-License-Identifier: GPL-3.0-or-later
// The present's filters (post.rs). Sharpening follows the contrast-adaptive sharpening that
// AMD's FidelityFX CAS (MIT) describes: the cross of neighbours weighted by the headroom the
// local contrast leaves. The CRT filter is melee-hd's own: the console's 480 lines drawn as a
// CRT's beams, each a Gaussian across its line that widens with its brightness, and an
// aperture grille's stripes of red, green and blue over the target's pixels.

@group(0) @binding(0) var frame: texture_2d<f32>;
@group(0) @binding(1) var smp: sampler;
@group(0) @binding(2) var<uniform> p: Params;

struct Params {
    // The frame's texels a target pixel spans, in each direction (supersampling's filter).
    span: vec2<f32>,
    // Where the picture starts in the target, in pixels (sharpening's and the CRT's).
    origin: vec2<f32>,
    // The picture's size in the target, in pixels (the CRT's).
    size: vec2<f32>,
    // Sharpening's strength, 0 to 1.
    sharpness: f32,
    // The console's lines over the picture's height (the CRT's).
    lines: f32,
}

struct Out {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs(@builtin(vertex_index) i: u32) -> Out {
    let q = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    var o: Out;
    o.pos = vec4<f32>(q * 2.0 - 1.0, 0.0, 1.0);
    o.uv = vec2<f32>(q.x, 1.0 - q.y);
    return o;
}

/// The frame scaled as the plain blit scales it (bilinear), for sharpening alone.
@fragment
fn fs_plain(i: Out) -> @location(0) vec4<f32> {
    return textureSampleLevel(frame, smp, i.uv, 0.0);
}

/// Supersampling's filter down: the frame's texels under the pixel averaged, on a grid of
/// bilinear samples as fine as the texels (a box filter where the pixel covers whole texels).
@fragment
fn fs_down(i: Out) -> @location(0) vec4<f32> {
    let size = vec2<f32>(textureDimensions(frame));
    let n = vec2<u32>(clamp(ceil(p.span - 0.001), vec2<f32>(1.0), vec2<f32>(16.0)));
    var sum = vec4<f32>(0.0);
    for (var y = 0u; y < n.y; y++) {
        for (var x = 0u; x < n.x; x++) {
            let o = (vec2<f32>(f32(x), f32(y)) + 0.5) / vec2<f32>(n) - 0.5;
            sum += textureSampleLevel(frame, smp, i.uv + o * p.span / size, 0.0);
        }
    }
    return sum / f32(n.x * n.y);
}

/// Contrast-adaptive sharpening of the picture (drawn at the target's size before): each pixel
/// pushed away from its four neighbours, by less where they already differ much or where the
/// result would clip.
@fragment
fn fs_sharpen(i: Out) -> @location(0) vec4<f32> {
    let last = vec2<i32>(textureDimensions(frame)) - 1;
    let c = clamp(vec2<i32>(floor(i.pos.xy - p.origin)), vec2<i32>(0), last);
    let b = textureLoad(frame, clamp(c + vec2<i32>(0, -1), vec2<i32>(0), last), 0).rgb;
    let d = textureLoad(frame, clamp(c + vec2<i32>(-1, 0), vec2<i32>(0), last), 0).rgb;
    let e = textureLoad(frame, c, 0).rgb;
    let f = textureLoad(frame, clamp(c + vec2<i32>(1, 0), vec2<i32>(0), last), 0).rgb;
    let h = textureLoad(frame, clamp(c + vec2<i32>(0, 1), vec2<i32>(0), last), 0).rgb;
    let lo = min(min(min(b, d), min(f, h)), e);
    let hi = max(max(max(b, d), max(f, h)), e);
    // The headroom left at the darker and the brighter end, over the brightest: 1 on flat
    // areas, toward 0 at strong edges and near black or white.
    let amount = sqrt(clamp(min(lo, 1.0 - hi) / max(hi, vec3<f32>(1.0 / 1024.0)), vec3<f32>(0.0), vec3<f32>(1.0)));
    let w = amount * (-1.0 / mix(8.0, 5.0, p.sharpness));
    let rgb = (e + (b + d + f + h) * w) / (1.0 + 4.0 * w);
    return vec4<f32>(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}

/// A picture drawn at the picture's size (a preset's) copied into the target at its place,
/// texel for pixel.
@fragment
fn fs_copy(i: Out) -> @location(0) vec4<f32> {
    let last = vec2<i32>(textureDimensions(frame)) - 1;
    let c = clamp(vec2<i32>(floor(i.pos.xy - p.origin)), vec2<i32>(0), last);
    return vec4<f32>(textureLoad(frame, c, 0).rgb, 1.0);
}

/// Solid black pixel for preset bracket passes so Metal executes vertex/fragment stage boundaries
/// when recording timestamp queries.
@fragment
fn fs_black() -> @location(0) vec4<f32> {
    return vec4<f32>(0.0, 0.0, 0.0, 1.0);
}

// The CRT's gamma: the frame's values light the screen as their power.
const GAMMA: f32 = 2.2;
// The beam's width (a Gaussian's sigma, in lines) for black and for full brightness.
const BEAM_DARK: f32 = 0.22;
const BEAM_BRIGHT: f32 = 0.34;
// What the aperture grille passes of the two colours a stripe isn't, and the gain that keeps a
// flat field's average light (1 + 2 * MASK_DARK over 3).
const MASK_DARK: f32 = 0.7;
const MASK_GAIN: f32 = 1.25;

/// Console line `l`'s light at `x` (0 to 1 across the picture): the frame's rows within the
/// line averaged, at most 8 of them, so a frame drawn above the console's resolution keeps
/// its detail in the line rather than one row of it.
fn line_light(l: f32, x: f32) -> vec3<f32> {
    let rows = f32(textureDimensions(frame).y) / p.lines;
    let n = u32(clamp(ceil(rows - 0.001), 1.0, 8.0));
    var sum = vec3<f32>(0.0);
    for (var k = 0u; k < n; k++) {
        let y = (l + (f32(k) + 0.5) / f32(n)) / p.lines;
        sum += pow(textureSampleLevel(frame, smp, vec2<f32>(x, y), 0.0).rgb, vec3<f32>(GAMMA));
    }
    return sum / f32(n);
}

/// The CRT filter: the pixel's light from the beams of its line and the two beside it, each a
/// Gaussian across its line whose area is the line's light (so the picture keeps its
/// brightness, dark between the lines), wider where brighter; then the aperture grille's
/// stripe for the pixel's column. The lines fade to the plain picture where the window gives a
/// line fewer than 3 pixels, where they would beat against the pixels.
@fragment
fn fs_crt(i: Out) -> @location(0) vec4<f32> {
    let at = i.pos.xy - p.origin;
    let y = clamp(at.y / p.size.y * p.lines, 0.0, p.lines - 0.001);
    let l = floor(y);
    let d = y - l - 0.5;
    var beams = vec3<f32>(0.0);
    for (var k = -1; k <= 1; k++) {
        let line = l + f32(k);
        if line < 0.0 || line >= p.lines {
            continue;
        }
        let light = line_light(line, i.uv.x);
        let sigma = mix(vec3<f32>(BEAM_DARK), vec3<f32>(BEAM_BRIGHT), sqrt(clamp(light, vec3<f32>(0.0), vec3<f32>(1.0))));
        let t = (d - f32(k)) / sigma;
        beams += light * exp(-0.5 * t * t) / (sigma * 2.5066283);
    }
    let flat_light = pow(textureSampleLevel(frame, smp, i.uv, 0.0).rgb, vec3<f32>(GAMMA));
    let depth = clamp((p.size.y / p.lines - 1.5) / 1.5, 0.0, 1.0);
    var rgb = mix(flat_light, beams, depth);
    let stripe = u32(floor(i.pos.x)) % 3u;
    var mask = vec3<f32>(MASK_DARK);
    mask[stripe] = 1.0;
    rgb *= mask * MASK_GAIN;
    return vec4<f32>(pow(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(1.0 / GAMMA)), 1.0);
}
