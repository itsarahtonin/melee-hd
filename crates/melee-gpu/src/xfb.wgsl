// SPDX-License-Identifier: GPL-3.0-or-later
// Follows Dolphin's software renderer's EncodeXFB and its XFB decoder (GPL-2.0-or-later).

// Copies to the XFB on the GPU in a single compute pass, as xfb.rs does on the CPU: each
// invocation encodes one horizontal pixel pair through the copy filter, gamma, and YUV 4:2:2,
// then decodes both pixels directly to RGB in the shown texture without an intermediate YUYV
// texture.

struct Encode {
    left: u32,
    top: u32,
    // The rows the filter's neighbors are clamped to.
    first_row: u32,
    last_row: u32,
    width: u32,
    w_prev: u32,
    w_mid: u32,
    w_next: u32,
    // The gamma table, four entries a vector.
    lut: array<vec4<u32>, 64>,
}

struct Decode {
    width: u32,
    out_height: u32,
    pad0: u32,
    pad1: u32,
    // The decoder's products, by Y + 16 or by U or V + 128, rounded as the CPU rounds them:
    // with one sum each left, the GPU can neither fuse them into multiply-adds nor reorder them,
    // which would round differently.
    y: array<vec4<f32>, 64>,
    rv: array<vec4<f32>, 64>,
    gv: array<vec4<f32>, 64>,
    bu: array<vec4<f32>, 64>,
}

@group(0) @binding(0) var efb: texture_2d<f32>;
@group(0) @binding(1) var<uniform> e: Encode;
@group(0) @binding(2) var<uniform> d: Decode;
// The XFB row each row shown reads, by the copy's vertical scale.
@group(0) @binding(3) var<storage, read> rows: array<u32>;
// Green's luma less its U term, by (Y + 16) * 256 + U + 128.
@group(0) @binding(4) var<storage, read> g_yu: array<f32>;

@group(1) @binding(0) var dst: texture_storage_2d<rgba8unorm, write>;

fn rgb(x: u32, y: u32) -> vec3<u32> {
    return vec3<u32>(round(textureLoad(efb, vec2<u32>(x, y), 0).rgb * 255.0));
}

fn gamma(v: u32) -> u32 {
    return e.lut[v >> 2u][v & 3u];
}

// Pixel `i` of the copied row `y`, through the copy filter and gamma, as YUV.
fn yuv(i: u32, y: u32) -> vec3<i32> {
    let x = e.left + i;
    var sum = vec3<u32>(0u);
    if e.w_prev != 0u {
        sum += rgb(x, max(y, e.first_row + 1u) - 1u) * e.w_prev;
    }
    if e.w_mid != 0u {
        sum += rgb(x, y) * e.w_mid;
    }
    if e.w_next != 0u {
        sum += rgb(x, min(y + 1u, e.last_row)) * e.w_next;
    }
    let f = min(sum >> vec3<u32>(6u), vec3<u32>(255u));
    let r = i32(gamma(f.r));
    let g = i32(gamma(f.g));
    let b = i32(gamma(f.b));
    let yy = 66 * r + 129 * g + 25 * b;
    let u = -38 * r - 74 * g + 112 * b;
    let v = 112 * r - 94 * g - 18 * b;
    return vec3<i32>(
        (yy >> 8u) + ((yy >> 7u) & 1),
        (u >> 8u) + ((u >> 7u) & 1),
        (v >> 8u) + ((v >> 7u) & 1),
    );
}

// Entry `i` of a table, given its vector `i / 4`.
fn entry(v: vec4<f32>, i: u32) -> f32 {
    return v[i & 3u];
}

fn decode_pixel(luma: u32, u: u32, v: u32) -> vec4<f32> {
    let y = entry(d.y[luma >> 2u], luma);
    let r = clamp(i32(y + entry(d.rv[v >> 2u], v)), 0, 255);
    let g = clamp(i32(g_yu[luma * 256u + u] - entry(d.gv[v >> 2u], v)), 0, 255);
    let b = clamp(i32(y + entry(d.bu[u >> 2u], u)), 0, 255);
    return vec4<f32>(f32(r), f32(g), f32(b), 255.0) / 255.0;
}

@compute @workgroup_size(16, 8, 1)
fn copy(@builtin(global_invocation_id) gid: vec3<u32>) {
    let pair = gid.x * 2u;
    let oy = gid.y;
    if pair >= d.width || oy >= d.out_height {
        return;
    }
    let y = e.top + rows[oy];
    let b = yuv(pair, y);
    var a = b;
    if pair > 0u {
        a = yuv(pair - 1u, y);
    }
    let has_second = pair + 1u < d.width;
    var c = b;
    if has_second {
        c = yuv(pair + 1u, y);
    }
    let u = u32(128 + ((a.y + (b.y << 1u) + c.y) >> 2u)) & 0xFFu;
    let v = select(
        128u,
        u32(128 + ((a.z + (b.z << 1u) + c.z) >> 2u)) & 0xFFu,
        has_second,
    );
    let luma0 = u32(b.x + 16) & 0xFFu;
    textureStore(dst, vec2<u32>(pair, oy), decode_pixel(luma0, u, v));
    if has_second {
        let luma1 = u32(c.x + 16) & 0xFFu;
        textureStore(dst, vec2<u32>(pair + 1u, oy), decode_pixel(luma1, u, v));
    }
}
