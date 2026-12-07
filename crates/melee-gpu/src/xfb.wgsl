// SPDX-License-Identifier: GPL-3.0-or-later
// Follows Dolphin's software renderer's EncodeXFB and its XFB decoder (GPL-2.0-or-later).

// Copies to the XFB on the GPU in a single compute pass, as xfb.rs does on the CPU: each
// invocation encodes one horizontal pixel pair through the copy filter, gamma, and YUV 4:2:2,
// reusing the neighbor pair's chroma via workgroup shared memory, then decodes both pixels
// directly to RGB in the shown texture without an intermediate YUYV texture.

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
    // Bit 0: gamma == 1.0 (identity LUT); bit 1: identity copy filter (w_prev == 0, w_next == 0, w_mid == 64).
    flags: u32,
    pad0: u32,
    pad1: u32,
    pad2: u32,
    // The gamma table, four entries a vector.
    lut: array<vec4<u32>, 64>,
}

struct Decode {
    width: u32,
    out_height: u32,
    // Runtime-zero uniform XOR mask preventing drivers from reassociating `(y - gu) - gv`.
    zero_mask: u32,
    pad1: u32,
    // The decoder's products, by Y + 16 or by U or V + 128, rounded as the CPU rounds them:
    // with one sum each left, the GPU can neither fuse them into multiply-adds nor reorder them,
    // which would round differently.
    y: array<vec4<f32>, 64>,
    rv: array<vec4<f32>, 64>,
    gu: array<vec4<f32>, 64>,
    gv: array<vec4<f32>, 64>,
    bu: array<vec4<f32>, 64>,
}

@group(0) @binding(0) var efb: texture_2d<f32>;
@group(0) @binding(1) var<uniform> e: Encode;
@group(0) @binding(2) var<uniform> d: Decode;
// The XFB row each row shown reads, by the copy's vertical scale.
@group(0) @binding(3) var<storage, read> rows: array<u32>;

@group(1) @binding(0) var dst: texture_storage_2d<rgba8unorm, write>;

const WG_X: u32 = 16u;
const WG_Y: u32 = 8u;

// Right-pixel (u, v) chroma of each invocation in the workgroup, plus the left-border halo at index 0.
var<workgroup> shared_uv: array<array<vec2<i32>, WG_X + 1u>, WG_Y>;

fn rgb(x: u32, y: u32) -> vec3<u32> {
    return vec3<u32>(round(textureLoad(efb, vec2<u32>(x, y), 0).rgb * 255.0));
}

fn gamma(v: u32) -> u32 {
    return e.lut[v >> 2u][v & 3u];
}

// Pixel `i` of the copied row `y`, through the copy filter and gamma, as YUV.
fn yuv(i: u32, y: u32) -> vec3<i32> {
    let x = e.left + i;
    var f: vec3<u32>;
    if (e.flags & 2u) != 0u {
        f = rgb(x, y);
    } else {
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
        f = min(sum >> vec3<u32>(6u), vec3<u32>(255u));
    }
    var r: i32;
    var g: i32;
    var b: i32;
    if (e.flags & 1u) != 0u {
        r = i32(f.r);
        g = i32(f.g);
        b = i32(f.b);
    } else {
        r = i32(gamma(f.r));
        g = i32(gamma(f.g));
        b = i32(gamma(f.b));
    }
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

fn opaque(x: f32) -> f32 {
    return bitcast<f32>(bitcast<u32>(x) ^ d.zero_mask);
}

fn decode_pixel(luma: u32, u: u32, v: u32) -> vec4<f32> {
    let y = entry(d.y[luma >> 2u], luma);
    let r = clamp(i32(y + entry(d.rv[v >> 2u], v)), 0, 255);
    let g_yu = opaque(y - entry(d.gu[u >> 2u], u));
    let g = clamp(i32(g_yu - entry(d.gv[v >> 2u], v)), 0, 255);
    let b = clamp(i32(y + entry(d.bu[u >> 2u], u)), 0, 255);
    return vec4<f32>(f32(r), f32(g), f32(b), 255.0) / 255.0;
}

@compute @workgroup_size(WG_X, WG_Y, 1)
fn copy(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let pair = gid.x * 2u;
    let oy = gid.y;
    let lx = lid.x;
    let ly = lid.y;
    let in_bounds = pair < d.width && oy < d.out_height;
    let has_second = pair + 1u < d.width;
    var b = vec3<i32>(0);
    var c = vec3<i32>(0);
    if in_bounds {
        let y = e.top + rows[oy];
        b = yuv(pair, y);
        c = b;
        if has_second {
            c = yuv(pair + 1u, y);
        }
        shared_uv[ly][lx + 1u] = c.yz;
        if lx == 0u {
            if pair > 0u {
                shared_uv[ly][0u] = yuv(pair - 1u, y).yz;
            } else {
                shared_uv[ly][0u] = b.yz;
            }
        }
    }
    workgroupBarrier();
    if !in_bounds {
        return;
    }
    let a_uv = shared_uv[ly][lx];
    let u = u32(128 + ((a_uv.x + (b.y << 1u) + c.y) >> 2u)) & 0xFFu;
    let v = select(
        128u,
        u32(128 + ((a_uv.y + (b.z << 1u) + c.z) >> 2u)) & 0xFFu,
        has_second,
    );
    let luma0 = u32(b.x + 16) & 0xFFu;
    textureStore(dst, vec2<u32>(pair, oy), decode_pixel(luma0, u, v));
    if has_second {
        let luma1 = u32(c.x + 16) & 0xFFu;
        textureStore(dst, vec2<u32>(pair + 1u, oy), decode_pixel(luma1, u, v));
    }
}
