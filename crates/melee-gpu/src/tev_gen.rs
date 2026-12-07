// SPDX-License-Identifier: GPL-3.0-or-later
// Generates WGSL specialized to a TEV configuration (Uid), emitting only the active stages,
// texture maps, sampling modes, indirect stages, alpha test, z texture, fog and epilogue.
// Follows gx.wgsl's exact operations and order (see `opaque` for float rounding).

//! Specialized TEV WGSL generation.
//!
//! Previously [`crate::tev::Uid::source`] pasted all of `gx.wgsl` with a large `switch` inside
//! `bp(i)` and unrolled the full 150-line stage body once per stage, leaving the GPU compiler
//! to inline and fold away every dead branch. On DirectX 12, where wgpu falls back to FXC
//! (`d3dcompiler_47.dll`) when `dxcompiler.dll` is absent on stock Windows, FXC's optimizer
//! scales super-quadratically on that unrolled IR: 1.7 to 76.5 seconds for a single shader.
//! Emitting only what the configuration actually runs keeps every specialized shader short and
//! straight-line, compiling in milliseconds on FXC and Vulkan alike while computing the exact
//! same integer and floating-point operations as `gx.wgsl`.

use std::fmt::Write as _;

use crate::{bits, ind_coord, ind_map, ind_stages, tev_order, tev_stages};

/// Shared fragment-only header from `gx.wgsl`: `State`, bind group declarations, `Varyings`,
/// `Out`, `efb_depth`, `bp`, `opaque` and `bits`. Vertex-only items (`vdata`, `vertex_color`,
/// `vertex_tex`, `vs_main`, `vertex_at`, `vs_mesh`) are stripped because specialized pipelines
/// take their vertex stage from the shared uber module (`gx.wgsl`) on every backend.
fn header() -> &'static str {
    static HEADER: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    HEADER.get_or_init(|| {
        let uber = include_str!("gx.wgsl").replace("\r\n", "\n");
        let vdata = uber
            .find("// The draws' vertices,")
            .expect("gx.wgsl's vdata");
        let varyings = uber
            .find("struct Varyings {\n")
            .expect("gx.wgsl's Varyings");
        let vs = uber
            .find("@vertex\nfn vs_main(")
            .expect("gx.wgsl's vs_main");
        let out = uber.find("struct Out {\n").expect("gx.wgsl's Out");
        let cut = uber
            .find("/// A texture map's register")
            .expect("gx.wgsl's texture section");
        assert!(vdata < varyings && varyings < vs && vs < out && out < cut);
        let mut s = String::with_capacity(cut);
        s.push_str(&uber[..vdata]);
        s.push_str(&uber[varyings..vs]);
        s.push_str(&uber[out..cut]);
        s
    })
}

fn tex_reg(base: usize, map: u32) -> usize {
    base + (map as usize & 3) + if map >= 4 { 0x20 } else { 0 }
}

fn bp_expr(reg: usize) -> String {
    format!("st.bp[{}u][{}u]", reg >> 2, reg & 3)
}

fn swizzle_comp(c: u32) -> char {
    match c & 3 {
        0 => 'r',
        1 => 'g',
        2 => 'b',
        _ => 'a',
    }
}

fn swap_expr(bp: &[u32; 256], expr: &str, table: u32) -> String {
    let rg = bp[0xF6 + table as usize * 2];
    let ba = bp[0xF7 + table as usize * 2];
    let c = [
        bits(rg, 0, 2),
        bits(rg, 2, 2),
        bits(ba, 0, 2),
        bits(ba, 2, 2),
    ];
    if c == [0, 1, 2, 3] {
        expr.to_owned()
    } else {
        format!(
            "vec4<i32>({expr}.{}, {expr}.{}, {expr}.{}, {expr}.{})",
            swizzle_comp(c[0]),
            swizzle_comp(c[1]),
            swizzle_comp(c[2]),
            swizzle_comp(c[3]),
        )
    }
}

/// Texture map configuration bits held in `Uid`.
#[derive(Clone, Copy)]
struct MapCfg {
    map: u32,
    wrap_s: u32,
    wrap_t: u32,
    mag_linear: bool,
    mip_filter: u32,
    min_linear: bool,
    diag_lod: bool,
    /// Used by a regular TEV stage with anisotropic filtering enabled.
    aniso: bool,
}

impl MapCfg {
    fn from_bp(bp: &[u32; 256], map: u32, regular: bool, aniso_on: bool) -> MapCfg {
        let mode0 = bp[tex_reg(0x80, map)];
        let min_linear = bits(mode0, 7, 1) != 0;
        MapCfg {
            map,
            wrap_s: bits(mode0, 0, 2),
            wrap_t: bits(mode0, 2, 2),
            mag_linear: bits(mode0, 4, 1) != 0,
            mip_filter: bits(mode0, 5, 2),
            min_linear,
            diag_lod: bits(mode0, 8, 1) != 0,
            aniso: regular && min_linear && aniso_on,
        }
    }

    /// Whether sampling this map without anisotropy needs `lod_at` / `fixed_log2`.
    fn needs_lod(self) -> bool {
        self.mip_filter != 0 || self.min_linear != self.mag_linear
    }

    /// Whether a regular stage sampling this map can invoke `sample_aniso`.
    fn has_aniso(self) -> bool {
        self.aniso
    }

    /// Whether `dx`/`dy` derivatives are needed when sampling this map.
    fn needs_deriv(self, is_regular: bool) -> bool {
        self.needs_lod() || (is_regular && self.aniso)
    }

    /// Whether `sample_mip` takes a runtime `linear: bool`.
    fn dynamic_linear(self) -> bool {
        self.min_linear != self.mag_linear
    }

    /// Whether `sample_mip` takes a runtime `mip: i32`.
    fn has_mips(self) -> bool {
        self.mip_filter != 0
    }
}

fn emit_wrap(s: &mut String, var: &str, coord: &str, mode: u32, size: &str, scaled_var: &str) {
    match mode {
        1 => {
            let _ = writeln!(
                s,
                "    var {var}: i32;\n    if {scaled_var} > 1 {{ {var} = (({coord} % {size}) + {size}) % {size}; }} else {{ {var} = {coord} & ({size} - 1); }}"
            );
        }
        2 => {
            let _ = writeln!(
                s,
                "    var {var}: i32;\n    if {scaled_var} > 1 {{ let p_ = 2 * {size}; let c_ = (({coord} % p_) + p_) % p_; {var} = select(c_, p_ - 1 - c_, c_ >= {size}); }} else {{ var c_ = {coord}; if (c_ & {size}) != 0 {{ c_ = ~c_; }} {var} = c_ & ({size} - 1); }}"
            );
        }
        _ => {
            let _ = writeln!(s, "    let {var} = clamp({coord}, 0, {size} - 1);");
        }
    }
}

fn emit_map_helpers(s: &mut String, cfg: MapCfg) {
    let m = cfg.map;
    let lv = format!("st.levels[{}u][{}u]", m >> 2, m & 3);

    // texel_{m}
    if cfg.has_mips() {
        let _ = writeln!(
            s,
            "fn texel_{m}(s: i32, t: i32, mip: i32, w: i32, h: i32, k: i32) -> vec4<i32> {{"
        );
    } else {
        let _ = writeln!(
            s,
            "fn texel_{m}(s: i32, t: i32, w: i32, h: i32, k: i32) -> vec4<i32> {{"
        );
    }
    emit_wrap(s, "x", "s", cfg.wrap_s, "w", "k");
    emit_wrap(s, "y", "t", cfg.wrap_t, "h", "k");
    if cfg.has_mips() {
        let _ = writeln!(s, "    let levels = max(i32({lv} & 0xFFu), 1);");
        let _ = writeln!(s, "    let ml = min(mip, levels - 1);");
        let _ = writeln!(
            s,
            "    let dims = vec2<i32>(textureDimensions(tex{m}, ml));"
        );
        let _ = writeln!(
            s,
            "    return vec4<i32>(textureLoad(tex{m}, vec2<i32>(min(x, dims.x - 1), min(y, dims.y - 1)), ml));"
        );
    } else {
        let _ = writeln!(s, "    let dims = vec2<i32>(textureDimensions(tex{m}, 0));");
        let _ = writeln!(
            s,
            "    return vec4<i32>(textureLoad(tex{m}, vec2<i32>(min(x, dims.x - 1), min(y, dims.y - 1)), 0));"
        );
    }
    s.push_str("}\n");

    // sample_mip_{m}
    let img0 = bp_expr(tex_reg(0x88, m));
    let mut sig = format!("fn sample_mip_{m}(s_in: i32, t_in: i32");
    if cfg.has_mips() {
        sig.push_str(", mip: i32");
    }
    if cfg.dynamic_linear() {
        sig.push_str(", linear: bool");
    }
    sig.push_str(") -> vec4<i32> {\n");
    s.push_str(&sig);
    let _ = writeln!(s, "    let img0 = {img0};");
    let _ = writeln!(s, "    let k = max(i32({lv} >> 8u), 1);");
    if cfg.has_mips() {
        let _ = writeln!(s, "    let w = ((i32(img0 & 0x3FFu) >> u32(mip)) + 1) * k;");
        let _ = writeln!(
            s,
            "    let h = ((i32((img0 >> 10u) & 0x3FFu) >> u32(mip)) + 1) * k;"
        );
        let _ = writeln!(s, "    var sc = (s_in >> u32(mip)) * k;");
        let _ = writeln!(s, "    var tc = (t_in >> u32(mip)) * k;");
    } else {
        let _ = writeln!(s, "    let w = (i32(img0 & 0x3FFu) + 1) * k;");
        let _ = writeln!(s, "    let h = (i32((img0 >> 10u) & 0x3FFu) + 1) * k;");
        let _ = writeln!(s, "    var sc = s_in * k;");
        let _ = writeln!(s, "    var tc = t_in * k;");
    }
    let mip_arg = if cfg.has_mips() { "mip, " } else { "" };
    let emit_linear_body = |s: &mut String, indent: &str| {
        let _ = writeln!(s, "{indent}sc -= 64;");
        let _ = writeln!(s, "{indent}tc -= 64;");
        let _ = writeln!(s, "{indent}let is_ = sc >> 7u;");
        let _ = writeln!(s, "{indent}let it_ = tc >> 7u;");
        let _ = writeln!(s, "{indent}let fs_ = sc & 0x7f;");
        let _ = writeln!(s, "{indent}let ft_ = tc & 0x7f;");
        let _ = writeln!(
            s,
            "{indent}var sum = texel_{m}(is_, it_, {mip_arg}w, h, k) * ((128 - fs_) * (128 - ft_));"
        );
        let _ = writeln!(
            s,
            "{indent}sum += texel_{m}(is_ + 1, it_, {mip_arg}w, h, k) * (fs_ * (128 - ft_));"
        );
        let _ = writeln!(
            s,
            "{indent}sum += texel_{m}(is_, it_ + 1, {mip_arg}w, h, k) * ((128 - fs_) * ft_);"
        );
        let _ = writeln!(
            s,
            "{indent}sum += texel_{m}(is_ + 1, it_ + 1, {mip_arg}w, h, k) * (fs_ * ft_);"
        );
        let _ = writeln!(s, "{indent}return sum >> vec4<u32>(14u);");
    };
    if cfg.dynamic_linear() {
        s.push_str("    if linear {\n");
        emit_linear_body(s, "        ");
        s.push_str("    }\n");
        let _ = writeln!(
            s,
            "    return texel_{m}(sc >> 7u, tc >> 7u, {mip_arg}w, h, k);"
        );
    } else if cfg.min_linear {
        emit_linear_body(s, "    ");
    } else {
        let _ = writeln!(
            s,
            "    return texel_{m}(sc >> 7u, tc >> 7u, {mip_arg}w, h, k);"
        );
    }
    s.push_str("}\n");

    // sample_{m} (only wraps sample_mip_{m} when mips are active)
    if cfg.has_mips() {
        let lin_param = if cfg.dynamic_linear() {
            ", linear: bool"
        } else {
            ""
        };
        let lin_arg = if cfg.dynamic_linear() { ", linear" } else { "" };
        let _ = writeln!(
            s,
            "fn sample_{m}(s: i32, t: i32, lod: i32{lin_param}) -> vec4<i32> {{"
        );
        match cfg.mip_filter {
            1 => {
                s.push_str("    var base = 0;\n");
                s.push_str("    if lod > 0 {\n");
                s.push_str("        base = lod >> 4u;\n");
                s.push_str("        if (lod & 0xf) >= 8 { base += 1; }\n");
                s.push_str("    }\n");
                let _ = writeln!(s, "    return sample_mip_{m}(s, t, base{lin_arg});");
            }
            2 => {
                s.push_str("    var base = 0;\n");
                s.push_str("    let frac = lod & 0xf;\n");
                s.push_str("    if lod > 0 {\n");
                s.push_str("        base = lod >> 4u;\n");
                s.push_str("        if frac != 0 {\n");
                let _ = writeln!(
                    s,
                    "            let a = sample_mip_{m}(s, t, base{lin_arg}) * (16 - frac);"
                );
                let _ = writeln!(
                    s,
                    "            let b = sample_mip_{m}(s, t, base + 1{lin_arg}) * frac;"
                );
                s.push_str("            return (a + b) >> vec4<u32>(4u);\n");
                s.push_str("        }\n");
                s.push_str("    }\n");
                let _ = writeln!(s, "    return sample_mip_{m}(s, t, base{lin_arg});");
            }
            _ => {
                s.push_str("    var base = 0;\n");
                s.push_str("    if lod > 0 { base = lod >> 4u; }\n");
                let _ = writeln!(s, "    return sample_mip_{m}(s, t, base{lin_arg});");
            }
        }
        s.push_str("}\n");
    }

    // footprint_{m} (needed if lod or aniso)
    if cfg.needs_lod() || cfg.has_aniso() {
        let _ = writeln!(
            s,
            "fn footprint_{m}(dx: vec2<f32>, dy: vec2<f32>) -> f32 {{"
        );
        if cfg.diag_lod {
            s.push_str("    let sd = abs(dx.x) + abs(dy.x);\n");
            s.push_str("    let td = abs(dx.y) + abs(dy.y);\n");
        } else {
            s.push_str("    let sd = max(abs(dx.x), abs(dy.x));\n");
            s.push_str("    let td = max(abs(dx.y), abs(dy.y));\n");
        }
        s.push_str("    return max(sd, td);\n}\n");
    }

    // lod_at_{m}
    if cfg.needs_lod() {
        let mode0 = bp_expr(tex_reg(0x80, m));
        let mode1 = bp_expr(tex_reg(0x84, m));
        let _ = writeln!(s, "fn lod_at_{m}(size: f32) -> Lod {{");
        let _ = writeln!(s, "    let mode0 = {mode0};");
        s.push_str("    var lod = fixed_log2(size);\n");
        s.push_str("    let bias = (i32((mode0 >> 9u) & 0xFFu) << 24u) >> 24u;\n");
        s.push_str("    lod += bias >> 1u;\n");
        s.push_str("    var o: Lod;\n");
        match (cfg.min_linear, cfg.mag_linear) {
            (true, true) => s.push_str("    o.linear = true;\n"),
            (false, false) => s.push_str("    o.linear = false;\n"),
            (true, false) => s.push_str("    o.linear = lod > 0;\n"),
            (false, true) => s.push_str("    o.linear = lod <= 0;\n"),
        }
        if cfg.has_mips() {
            let _ = writeln!(s, "    let mode1 = {mode1};");
            s.push_str("    let min_lod = i32(mode1 & 0xFFu);\n");
            s.push_str("    let max_lod = i32((mode1 >> 8u) & 0xFFu);\n");
            s.push_str("    if lod > max_lod { lod = max_lod; } else if lod < min_lod { lod = min_lod; }\n");
        }
        s.push_str("    o.lod = lod;\n    return o;\n}\n");
    }

    // sample_aniso_{m}
    if cfg.has_aniso() {
        let _ = writeln!(
            s,
            "fn sample_aniso_{m}(c: vec2<i32>, dx: vec2<f32>, dy: vec2<f32>, most: u32) -> vec4<i32> {{"
        );
        s.push_str("    let lx = length(dx);\n");
        s.push_str("    let ly = length(dy);\n");
        s.push_str("    let long = max(lx, ly);\n");
        s.push_str("    let short = min(lx, ly);\n");
        let _ = writeln!(s, "    let size = footprint_{m}(dx, dy);");
        s.push_str("    var n = 1u;\n");
        s.push_str("    if size > 1.0 && long > short * 1.001 {\n");
        s.push_str("        n = most;\n");
        s.push_str("        if long < short * f32(most) {\n");
        s.push_str("            n = u32(ceil(long / short - 1e-4));\n");
        s.push_str("        }\n");
        s.push_str("    }\n");
        if cfg.needs_lod() {
            let _ = writeln!(s, "    let lod = lod_at_{m}(size / f32(n));");
        }
        let call = |x: &str, y: &str| -> String {
            if cfg.has_mips() {
                if cfg.dynamic_linear() {
                    format!("sample_{m}({x}, {y}, lod.lod, lod.linear)")
                } else {
                    format!("sample_{m}({x}, {y}, lod.lod)")
                }
            } else if cfg.dynamic_linear() {
                format!("sample_mip_{m}({x}, {y}, lod.linear)")
            } else {
                format!("sample_mip_{m}({x}, {y})")
            }
        };
        let _ = writeln!(s, "    if n == 1u {{ return {}; }}", call("c.x", "c.y"));
        s.push_str("    let axis = select(dy, dx, lx >= ly) * 128.0;\n");
        s.push_str("    var sum = vec4<i32>(0);\n");
        s.push_str("    for (var i = 0u; i < n; i++) {\n");
        s.push_str("        let f = (f32(i) + 0.5) / f32(n) - 0.5;\n");
        s.push_str("        let at = c + vec2<i32>(round(axis * f));\n");
        let _ = writeln!(s, "        sum += {};", call("at.x", "at.y"));
        s.push_str("    }\n");
        s.push_str("    return (sum + vec4<i32>(i32(n >> 1u))) / vec4<i32>(i32(n));\n");
        s.push_str("}\n");
    }
}

fn emit_direct_sample(cfg: MapCfg, x: &str, y: &str, dx: &str, dy: &str) -> String {
    let m = cfg.map;
    if cfg.needs_lod() {
        let lod = format!("lod_at_{m}(footprint_{m}({dx}, {dy}))");
        if cfg.has_mips() {
            debug_assert!(!cfg.dynamic_linear());
            format!("sample_{m}({x}, {y}, {lod}.lod)")
        } else {
            format!("sample_mip_{m}({x}, {y}, {lod}.linear)")
        }
    } else {
        format!("sample_mip_{m}({x}, {y})")
    }
}

fn konst_rgb_expr(sel: u32) -> String {
    const FIXED: [i32; 8] = [255, 223, 191, 159, 128, 96, 64, 32];
    if sel < 8 {
        format!("vec3<i32>({})", FIXED[sel as usize])
    } else if sel < 12 {
        "vec3<i32>(0)".to_owned()
    } else if sel < 16 {
        format!("st.konsts[{}u].rgb", sel - 12)
    } else {
        let reg = (sel - 16) & 3;
        let comp = swizzle_comp((sel - 16) >> 2);
        format!("vec3<i32>(st.konsts[{reg}u].{comp})")
    }
}

fn konst_a_expr(sel: u32) -> String {
    const FIXED: [i32; 8] = [255, 223, 191, 159, 128, 96, 64, 32];
    if sel < 8 {
        format!("{}", FIXED[sel as usize])
    } else if sel < 16 {
        // Note: gx.wgsl returns vec4(st.konsts[sel - 12].rgb, 0) for 12..16, so .a is 0.
        "0".to_owned()
    } else {
        let reg = (sel - 16) & 3;
        let comp = swizzle_comp((sel - 16) >> 2);
        format!("st.konsts[{reg}u].{comp}")
    }
}

fn color_arg_expr(arg: u32, tex: &str, ras: &str, k_rgb: &str) -> String {
    match arg {
        0 => "r0.rgb".to_owned(),
        1 => "vec3<i32>(r0.a)".to_owned(),
        2 => "r1.rgb".to_owned(),
        3 => "vec3<i32>(r1.a)".to_owned(),
        4 => "r2.rgb".to_owned(),
        5 => "vec3<i32>(r2.a)".to_owned(),
        6 => "r3.rgb".to_owned(),
        7 => "vec3<i32>(r3.a)".to_owned(),
        8 => format!("{tex}.rgb"),
        9 => format!("vec3<i32>({tex}.a)"),
        10 => format!("{ras}.rgb"),
        11 => format!("vec3<i32>({ras}.a)"),
        12 => "vec3<i32>(255)".to_owned(),
        13 => "vec3<i32>(128)".to_owned(),
        14 => k_rgb.to_owned(),
        _ => "vec3<i32>(0)".to_owned(),
    }
}

fn alpha_arg_expr(arg: u32, tex: &str, ras: &str, k_a: &str) -> String {
    match arg {
        0 => "r0.a".to_owned(),
        1 => "r1.a".to_owned(),
        2 => "r2.a".to_owned(),
        3 => "r3.a".to_owned(),
        4 => format!("{tex}.a"),
        5 => format!("{ras}.a"),
        6 => k_a.to_owned(),
        _ => "0".to_owned(),
    }
}

fn wrap_ind_expr(coord: &str, mode: u32) -> String {
    match mode {
        0 => coord.to_owned(),
        1 => format!("({coord} & 32767)"),
        2 => format!("({coord} & 16383)"),
        3 => format!("({coord} & 8191)"),
        4 => format!("({coord} & 4095)"),
        5 => format!("({coord} & 2047)"),
        _ => "0".to_owned(),
    }
}

#[derive(Clone, Debug)]
enum BoolExpr {
    Const(bool),
    Expr(String),
}

fn alpha_cmp(a: &str, ref_expr: &str, func: u32) -> BoolExpr {
    match func {
        0 => BoolExpr::Const(false),
        1 => BoolExpr::Expr(format!("({a} < {ref_expr})")),
        2 => BoolExpr::Expr(format!("({a} == {ref_expr})")),
        3 => BoolExpr::Expr(format!("({a} <= {ref_expr})")),
        4 => BoolExpr::Expr(format!("({a} > {ref_expr})")),
        5 => BoolExpr::Expr(format!("({a} != {ref_expr})")),
        6 => BoolExpr::Expr(format!("({a} >= {ref_expr})")),
        _ => BoolExpr::Const(true),
    }
}

fn combine_bool(a: BoolExpr, b: BoolExpr, logic: u32) -> BoolExpr {
    use BoolExpr::{Const, Expr};
    match (logic, a, b) {
        (0, Const(false), _) | (0, _, Const(false)) => Const(false),
        (0, Const(true), x) | (0, x, Const(true)) => x,
        (0, Expr(x), Expr(y)) => Expr(format!("({x} && {y})")),
        (1, Const(true), _) | (1, _, Const(true)) => Const(true),
        (1, Const(false), x) | (1, x, Const(false)) => x,
        (1, Expr(x), Expr(y)) => Expr(format!("({x} || {y})")),
        (2, Const(x), Const(y)) => Const(x != y),
        (2, Const(false), Expr(y)) | (2, Expr(y), Const(false)) => Expr(y),
        (2, Const(true), Expr(y)) | (2, Expr(y), Const(true)) => Expr(format!("(!{y})")),
        (2, Expr(x), Expr(y)) => Expr(format!("({x} != {y})")),
        (_, Const(x), Const(y)) => Const(x == y),
        (_, Const(true), Expr(y)) | (_, Expr(y), Const(true)) => Expr(y),
        (_, Const(false), Expr(y)) | (_, Expr(y), Const(false)) => Expr(format!("(!{y})")),
        (_, Expr(x), Expr(y)) => Expr(format!("({x} == {y})")),
    }
}

/// Whether any regular TEV stage in `bp` samples a texture map with linear minification
/// filtering (so anisotropic filtering affects its shader).
pub(crate) fn has_min_linear(bp: &[u32; 256], mode: u32) -> bool {
    if mode == crate::MODE_CLEAR {
        return false;
    }
    let genmode = bp[0x00];
    let ntex = bits(genmode, 0, 4);
    if ntex == 0 {
        return false;
    }
    let nstages = tev_stages(bp);
    for n in 0..nstages {
        let order = tev_order(bp, n);
        if bits(order, 6, 1) != 0 {
            let map = bits(order, 0, 3);
            if bits(bp[tex_reg(0x80, map)], 7, 1) != 0 {
                return true;
            }
        }
    }
    false
}

/// Generates specialized WGSL for the registers in `bp`, draw `mode`, `early_z`, whether
/// anisotropic filtering is enabled (`aniso`), and whether to keep every `Varyings` channel live
/// (`keep_varyings`, used on Metal so specialized pipelines link with `gx.wgsl`'s stage-in
/// interpolator layout).
pub(crate) fn generate(
    bp: &[u32; 256],
    mode: u32,
    early_z: bool,
    aniso: bool,
    keep_varyings: bool,
) -> String {
    let mut s = String::with_capacity(8192);
    s.push_str(header());

    // Clear draws skip the entire TEV.
    if mode == crate::MODE_CLEAR {
        s.push_str("@fragment\n");
        if early_z {
            s.push_str("@early_depth_test(greater_equal)\n");
        }
        s.push_str("fn fs_main(in: Varyings) -> Out {\n");
        s.push_str("    var out: Out;\n");
        s.push_str("    let c = st.mode.y;\n");
        s.push_str("    out.color = vec4<f32>(f32(c >> 24u), f32((c >> 16u) & 255u), f32((c >> 8u) & 255u), f32(c & 255u)) / 255.0;\n");
        s.push_str("    out.alpha = out.color;\n");
        s.push_str("    out.depth = efb_depth(i32(st.mode.z));\n");
        s.push_str("    return out;\n}\n");
        return s;
    }

    let genmode = bp[0x00];
    let ntex = bits(genmode, 0, 4);
    let nstages = tev_stages(bp);
    let nind = ind_stages(bp);

    // Stage metadata & liveness.
    let mut enabled = [false; 16];
    let mut st_map = [0u32; 16];
    let mut st_coord_raw = [0u32; 16];
    let mut st_coord = [0u32; 16];
    let mut st_chan = [0u32; 16];
    let mut st_tind = [0u32; 16];
    let mut st_cenv = [0u32; 16];
    let mut st_aenv = [0u32; 16];
    for n in 0..nstages {
        let order = tev_order(bp, n);
        st_map[n] = bits(order, 0, 3);
        st_coord_raw[n] = bits(order, 3, 3);
        st_coord[n] = if st_coord_raw[n] >= ntex {
            0
        } else {
            st_coord_raw[n]
        };
        enabled[n] = bits(order, 6, 1) != 0;
        st_chan[n] = bits(order, 7, 3);
        st_tind[n] = bp[0x10 + n];
        st_cenv[n] = bp[0xC0 + 2 * n];
        st_aenv[n] = bp[0xC1 + 2 * n];
    }

    // Backward liveness of `tex_coord` across stages (only needed when a stage samples a texture
    // or feeds a later stage with `ind_add`).
    let mut need_tex_coord = [false; 16];
    for n in (0..nstages).rev() {
        let next_adds =
            n + 1 < nstages && need_tex_coord[n + 1] && bits(st_tind[n + 1], 20, 1) != 0;
        need_tex_coord[n] = (enabled[n] && ntex > 0) || next_adds;
    }

    // Track which texture maps are sampled (and whether by regular TEV vs indirect only).
    let mut map_used = [false; 8];
    let mut map_regular = [false; 8];
    for n in 0..nstages {
        if enabled[n] && ntex > 0 {
            let m = st_map[n] as usize;
            map_used[m] = true;
            map_regular[m] = true;
        }
    }
    for i in 0..nind {
        let m = ind_map(bp, i);
        map_used[m] = true;
    }

    let mut map_cfgs: [Option<MapCfg>; 8] = [None; 8];
    let mut any_lod = false;
    for m in 0..8 {
        if map_used[m] {
            let cfg = MapCfg::from_bp(bp, m as u32, map_regular[m], aniso);
            any_lod |= cfg.needs_lod();
            map_cfgs[m] = Some(cfg);
        }
    }

    // Track which texture coordinates (`uv`/`dx`/`dy`/`fuv`) and rasterized channels are needed.
    let mut need_fuv = [false; 8];
    let mut need_deriv = [false; 8];
    for i in 0..nind {
        let m = ind_map(bp, i);
        let coord_raw = ind_coord(bp, i);
        let coord = if coord_raw >= ntex { 0 } else { coord_raw };
        need_fuv[coord as usize] = true;
        if map_cfgs[m].unwrap().needs_deriv(false) {
            need_deriv[coord_raw as usize] = true;
        }
    }
    let mut any_sext = false;
    for n in 0..nstages {
        if need_tex_coord[n] {
            need_fuv[st_coord[n] as usize] = true;
            let tind = st_tind[n];
            if bits(tind, 9, 2) != 0 && !matches!(bits(tind, 11, 2), 1 | 2) {
                any_sext = true;
            }
        }
        if enabled[n] && ntex > 0 && map_cfgs[st_map[n] as usize].unwrap().needs_deriv(true) {
            need_deriv[st_coord_raw[n] as usize] = true;
        }
    }

    let mut need_ras0 = false;
    let mut need_ras1 = false;
    for &chan in &st_chan[..nstages] {
        if chan == 0 {
            need_ras0 = true;
        } else if chan == 1 {
            need_ras1 = true;
        }
    }

    let ztex2 = bp[0xF5];
    let zop = bits(ztex2, 2, 2);
    let fog3 = bp[0xF1];
    let fsel = bits(fog3, 21, 3);
    let fog_range = fsel != 0 && bits(bp[0xE8], 10, 1) != 0;
    let pe = bp[0x43];
    let blend = bp[0x41];
    let rgba6 = bits(pe, 0, 3) == 1;
    let dither_en = rgba6 && bits(blend, 2, 1) != 0 && bits(blend, 0, 1) == 0;
    let need_ex = fog_range || dither_en;
    let need_ey = dither_en;
    let any_uv = need_fuv.iter().any(|&b| b) || need_deriv.iter().any(|&b| b);
    let any_fuv = need_fuv.iter().any(|&b| b);

    // Emit shared small helpers only if used.
    if any_uv {
        s.push_str("fn project(t: vec3<f32>) -> vec2<f32> {\n");
        s.push_str("    if t.z != 0.0 { return t.xy / t.z; }\n");
        s.push_str("    return t.xy;\n}\n");
    }
    if any_fuv {
        s.push_str("fn fixed(uv: vec2<f32>) -> vec2<i32> { return vec2<i32>(uv * 128.0); }\n");
    }
    if any_lod {
        s.push_str("fn fixed_log2(f: f32) -> i32 {\n");
        s.push_str("    let x = bitcast<u32>(f);\n");
        s.push_str("    let int_part = i32((x & 0x7F800000u) >> 19u) - 2032;\n");
        s.push_str("    let frac = i32((x & 0x007fffffu) >> 19u);\n");
        s.push_str("    return int_part + frac;\n}\n");
        s.push_str("struct Lod { lod: i32, linear: bool }\n");
    }
    if any_sext {
        s.push_str("fn sext(v: u32, width: u32) -> i32 { return i32(v << (32u - width)) >> (32u - width); }\n");
    }
    for cfg in map_cfgs.into_iter().flatten() {
        emit_map_helpers(&mut s, cfg);
    }
    if fog_range {
        s.push_str("fn fog_k(i: i32) -> f32 {\n");
        s.push_str("    let reg = bp(0xE9u + u32(i / 2));\n");
        s.push_str("    var v: u32;\n");
        s.push_str(
            "    if (i % 2) == 0 { v = bits(reg, 0u, 12u); } else { v = bits(reg, 12u, 12u); }\n",
        );
        s.push_str("    return f32(v) / 256.0;\n}\n");
    }

    // Fragment entry point.
    s.push_str("@fragment\n");
    if early_z {
        s.push_str("@early_depth_test(greater_equal)\n");
    }
    s.push_str("fn fs_main(in: Varyings) -> Out {\n");
    s.push_str("    var out: Out;\n");
    if need_ex {
        s.push_str("    let ex = i32(in.pos.x) * 640 / i32(max(st.mode.w >> 4u, 1u));\n");
    }
    if need_ey {
        s.push_str("    let ey = i32(in.pos.y) / i32(max(st.mode.w & 15u, 1u));\n");
    }
    s.push_str("    let screen_z = st.depth.y + opaque(st.depth.x * (in.pos.z - 1.0));\n");
    if zop != 0 {
        s.push_str("    var z = i32(clamp(screen_z, 0.0, 16777215.0));\n");
        s.push_str("    let raster_z = z;\n");
    } else {
        s.push_str("    let z = i32(clamp(screen_z, 0.0, 16777215.0));\n");
    }

    if any_fuv || need_ras0 || need_ras1 {
        s.push_str("    let back = 0.5625 - 0.495;\n");
    }
    for k in 0..8 {
        if need_fuv[k] || need_deriv[k] {
            let _ = writeln!(s, "    let uv{k} = project(in.t{k});");
            let _ = writeln!(s, "    let dx{k} = dpdxCoarse(uv{k});");
            let _ = writeln!(s, "    let dy{k} = dpdyCoarse(uv{k});");
            if need_fuv[k] {
                let _ = writeln!(
                    s,
                    "    let fuv{k} = fixed(uv{k} - opaque2(back * (dx{k} + dy{k})));"
                );
            }
        }
    }
    if need_ras0 {
        s.push_str(
            "    let c0 = in.c0 - opaque4(back * (dpdxCoarse(in.c0) + dpdyCoarse(in.c0)));\n",
        );
        s.push_str("    let ras0 = vec4<i32>(clamp(c0, vec4<f32>(0.0), vec4<f32>(255.0)));\n");
    }
    if need_ras1 {
        s.push_str(
            "    let c1 = in.c1 - opaque4(back * (dpdxCoarse(in.c1) + dpdyCoarse(in.c1)));\n",
        );
        s.push_str("    let ras1 = vec4<i32>(clamp(c1, vec4<f32>(0.0), vec4<f32>(255.0)));\n");
    }

    // Indirect lookups.
    for i in 0..nind {
        let m = ind_map(bp, i);
        let coord_raw = ind_coord(bp, i);
        let coord = if coord_raw >= ntex { 0 } else { coord_raw };
        let scale = bp[0x25 + (i >> 1)];
        let odd = (i as u32 & 1) * 8;
        let ss = bits(scale, odd, 4);
        let tsc = bits(scale, odd + 4, 4);
        let sx = if ss == 0 {
            format!("fuv{coord}.x")
        } else {
            format!("(fuv{coord}.x >> {ss}u)")
        };
        let sy = if tsc == 0 {
            format!("fuv{coord}.y")
        } else {
            format!("(fuv{coord}.y >> {tsc}u)")
        };
        let cfg = map_cfgs[m].unwrap();
        let dx = format!("dx{coord_raw}");
        let dy = format!("dy{coord_raw}");
        if cfg.needs_lod() && cfg.has_mips() && cfg.dynamic_linear() {
            let _ = writeln!(
                s,
                "    let ind_l{i} = lod_at_{m}(footprint_{m}({dx}, {dy}));"
            );
            let _ = writeln!(
                s,
                "    let ind{i} = sample_{m}({sx}, {sy}, ind_l{i}.lod, ind_l{i}.linear);"
            );
        } else {
            let call = emit_direct_sample(cfg, &sx, &sy, &dx, &dy);
            let _ = writeln!(s, "    let ind{i} = {call};");
        }
    }

    // TEV registers.
    s.push_str("    var r0 = st.colors[0];\n");
    s.push_str("    var r1 = st.colors[1];\n");
    s.push_str("    var r2 = st.colors[2];\n");
    s.push_str("    var r3 = st.colors[3];\n");
    if zop != 0 {
        s.push_str("    var raw_tex = vec4<i32>(0);\n");
    }
    let any_tex_coord = need_tex_coord[..nstages].iter().any(|&b| b);
    if any_tex_coord {
        s.push_str("    var tex_coord = vec2<i32>(0);\n");
    }

    // Specialized TEV stages.
    for n in 0..nstages {
        let tind = st_tind[n];
        let cenv = st_cenv[n];
        let aenv = st_aenv[n];
        let chan = st_chan[n];
        let _ = writeln!(s, "    {{ // stage {n}");

        let ind_stage = bits(tind, 0, 2) as usize;
        let indmap_expr = if ind_stage < nind {
            format!("ind{ind_stage}")
        } else {
            "vec4<i32>(0)".to_owned()
        };
        let fmt = bits(tind, 2, 2);

        // Bump alpha (only needed if chan == 5 or 6).
        let bump_needed = chan == 5 || chan == 6;
        if bump_needed {
            let base_bump = match bits(tind, 7, 2) {
                1 => format!("{indmap_expr}.a"),
                2 => format!("{indmap_expr}.b"),
                3 => format!("{indmap_expr}.g"),
                _ => "0".to_owned(),
            };
            let bump_expr = match fmt {
                0 => format!("({base_bump} & 0xf8)"),
                1 => format!("(({base_bump} << 5u) & 0xff)"),
                2 => format!("(({base_bump} << 4u) & 0xff)"),
                _ => format!("(({base_bump} << 3u) & 0xff)"),
            };
            let _ = writeln!(s, "        let bump = {bump_expr};");
        }

        // Indirect texturing / tex_coord update.
        if need_tex_coord[n] {
            let coord = st_coord[n];
            let mtx = bits(tind, 9, 2);
            let ws = bits(tind, 13, 3);
            let wt = bits(tind, 16, 3);
            let ind_add = bits(tind, 20, 1) != 0;
            if mtx == 0 && ws == 0 && wt == 0 {
                if ind_add {
                    let _ = writeln!(s, "        tex_coord += fuv{coord};");
                } else {
                    let _ = writeln!(s, "        tex_coord = fuv{coord};");
                }
            } else {
                let s_var = format!("fuv{coord}.x");
                let t_var = format!("fuv{coord}.y");
                let wrapped = format!(
                    "vec2<i32>({}, {})",
                    wrap_ind_expr(&s_var, ws),
                    wrap_ind_expr(&t_var, wt)
                );
                if mtx != 0 {
                    let bias_val: i32 = if fmt == 0 { -128 } else { 1 };
                    let fmt_shift = if fmt == 0 { 0 } else { fmt + 2 };
                    let sh_comp = |ch: char| -> String {
                        if fmt_shift == 0 {
                            format!("{indmap_expr}.{ch}")
                        } else {
                            format!("({indmap_expr}.{ch} >> {fmt_shift}u)")
                        }
                    };
                    let b0 = if bits(tind, 4, 1) != 0 { bias_val } else { 0 };
                    let b1 = if bits(tind, 5, 1) != 0 { bias_val } else { 0 };
                    let b2 = if bits(tind, 6, 1) != 0 { bias_val } else { 0 };
                    let _ = writeln!(
                        s,
                        "        let ic = vec3<i32>({}, {}, {}) + vec3<i32>({b0}, {b1}, {b2});",
                        sh_comp('a'),
                        sh_comp('b'),
                        sh_comp('g'),
                    );
                    let base = 0x06 + (mtx as usize - 1) * 3;
                    let _ = writeln!(s, "        let ma = {};", bp_expr(base));
                    let _ = writeln!(s, "        let mb = {};", bp_expr(base + 1));
                    let _ = writeln!(s, "        let mc = {};", bp_expr(base + 2));
                    s.push_str("        let sc_ = i32(bits(ma, 22u, 2u) | (bits(mb, 22u, 2u) << 2u) | (bits(mc, 22u, 2u) << 4u));\n");
                    s.push_str("        let sh_ = 17 - sc_;\n");
                    match bits(tind, 11, 2) {
                        1 => {
                            let _ = writeln!(
                                s,
                                "        var trans = vec2<i32>({s_var} * ic.x / 256, {t_var} * ic.x / 256);"
                            );
                        }
                        2 => {
                            let _ = writeln!(
                                s,
                                "        var trans = vec2<i32>({s_var} * ic.y / 256, {t_var} * ic.y / 256);"
                            );
                        }
                        _ => {
                            s.push_str("        var trans = vec2<i32>(\n");
                            s.push_str("            (sext(bits(ma, 0u, 11u), 11u) * ic.x + sext(bits(mb, 0u, 11u), 11u) * ic.y + sext(bits(mc, 0u, 11u), 11u) * ic.z) >> 3u,\n");
                            s.push_str("            (sext(bits(ma, 11u, 11u), 11u) * ic.x + sext(bits(mb, 11u, 11u), 11u) * ic.y + sext(bits(mc, 11u, 11u), 11u) * ic.z) >> 3u,\n");
                            s.push_str("        );\n");
                        }
                    }
                    s.push_str("        if sh_ >= 0 { trans = trans >> vec2<u32>(u32(sh_)); } else if -sh_ < 32 { trans = trans << vec2<u32>(u32(-sh_)); } else { trans = vec2<i32>(0); }\n");
                    if ind_add {
                        let _ = writeln!(s, "        tex_coord += {wrapped} + trans;");
                    } else {
                        let _ = writeln!(s, "        tex_coord = {wrapped} + trans;");
                    }
                } else if ind_add {
                    let _ = writeln!(s, "        tex_coord += {wrapped};");
                } else {
                    let _ = writeln!(s, "        tex_coord = {wrapped};");
                }
            }
        }

        // Texture fetch.
        let tex_name = if enabled[n] {
            if ntex > 0 {
                let m = st_map[n];
                let cfg = map_cfgs[m as usize].unwrap();
                let cr = st_coord_raw[n];
                let dx = format!("dx{cr}");
                let dy = format!("dy{cr}");
                if cfg.has_aniso() {
                    s.push_str("        var texel: vec4<i32>;\n");
                    s.push_str("        if st.filtering.x > 1u {\n");
                    let _ = writeln!(
                        s,
                        "            texel = sample_aniso_{m}(tex_coord, {dx}, {dy}, st.filtering.x);"
                    );
                    s.push_str("        } else {\n");
                    if cfg.needs_lod() && cfg.has_mips() && cfg.dynamic_linear() {
                        let _ = writeln!(
                            s,
                            "            let l_ = lod_at_{m}(footprint_{m}({dx}, {dy}));"
                        );
                        let _ = writeln!(
                            s,
                            "            texel = sample_{m}(tex_coord.x, tex_coord.y, l_.lod, l_.linear);"
                        );
                    } else {
                        let call = emit_direct_sample(cfg, "tex_coord.x", "tex_coord.y", &dx, &dy);
                        let _ = writeln!(s, "            texel = {call};");
                    }
                    s.push_str("        }\n");
                } else if cfg.needs_lod() && cfg.has_mips() && cfg.dynamic_linear() {
                    let _ = writeln!(s, "        let l_ = lod_at_{m}(footprint_{m}({dx}, {dy}));");
                    let _ = writeln!(
                        s,
                        "        let texel = sample_{m}(tex_coord.x, tex_coord.y, l_.lod, l_.linear);"
                    );
                } else {
                    let call = emit_direct_sample(cfg, "tex_coord.x", "tex_coord.y", &dx, &dy);
                    let _ = writeln!(s, "        let texel = {call};");
                }
                if zop != 0 {
                    s.push_str("        raw_tex = texel;\n");
                }
                let sw = swap_expr(bp, "texel", bits(aenv, 2, 2));
                if sw == "texel" {
                    "texel"
                } else {
                    let _ = writeln!(s, "        let tex = {sw};");
                    "tex"
                }
            } else {
                if zop != 0 {
                    s.push_str("        raw_tex = vec4<i32>(0);\n");
                }
                "vec4<i32>(0)"
            }
        } else {
            "vec4<i32>(0)"
        };

        // Rasterized channel.
        let ras_name = match chan {
            0 => {
                let sw = swap_expr(bp, "ras0", bits(aenv, 0, 2));
                if sw == "ras0" {
                    "ras0"
                } else {
                    let _ = writeln!(s, "        let ras = {sw};");
                    "ras"
                }
            }
            1 => {
                let sw = swap_expr(bp, "ras1", bits(aenv, 0, 2));
                if sw == "ras1" {
                    "ras1"
                } else {
                    let _ = writeln!(s, "        let ras = {sw};");
                    "ras"
                }
            }
            5 => {
                s.push_str("        let ras = vec4<i32>(bump);\n");
                "ras"
            }
            6 => {
                s.push_str("        let ras = vec4<i32>(bump | (bump >> 5u));\n");
                "ras"
            }
            _ => "vec4<i32>(0)",
        };

        // Konstants.
        let ksel = bp[0xF6 + (n >> 1)];
        let kc = bits(ksel, 4 + (n as u32 & 1) * 10, 5);
        let ka = bits(ksel, 9 + (n as u32 & 1) * 10, 5);
        let k_rgb = konst_rgb_expr(kc);
        let k_a = konst_a_expr(ka);

        // Inputs.
        let ca_sel = bits(cenv, 12, 4);
        let cb_sel = bits(cenv, 8, 4);
        let cc_sel = bits(cenv, 4, 4);
        let cd_sel = bits(cenv, 0, 4);
        let aa_sel = bits(aenv, 13, 3);
        let ab_sel = bits(aenv, 10, 3);
        let ac_sel = bits(aenv, 7, 3);
        let ad_sel = bits(aenv, 4, 3);

        let _ = writeln!(
            s,
            "        let ca = ({}) & vec3<i32>(255);",
            color_arg_expr(ca_sel, tex_name, ras_name, &k_rgb)
        );
        let _ = writeln!(
            s,
            "        let cb = ({}) & vec3<i32>(255);",
            color_arg_expr(cb_sel, tex_name, ras_name, &k_rgb)
        );
        let _ = writeln!(
            s,
            "        let cc = ({}) & vec3<i32>(255);",
            color_arg_expr(cc_sel, tex_name, ras_name, &k_rgb)
        );
        let _ = writeln!(
            s,
            "        let cd = {};",
            color_arg_expr(cd_sel, tex_name, ras_name, &k_rgb)
        );
        let _ = writeln!(
            s,
            "        let aa = ({}) & 255;",
            alpha_arg_expr(aa_sel, tex_name, ras_name, &k_a)
        );
        let _ = writeln!(
            s,
            "        let ab = ({}) & 255;",
            alpha_arg_expr(ab_sel, tex_name, ras_name, &k_a)
        );
        let _ = writeln!(
            s,
            "        let ac = ({}) & 255;",
            alpha_arg_expr(ac_sel, tex_name, ras_name, &k_a)
        );
        let _ = writeln!(
            s,
            "        let ad = {};",
            alpha_arg_expr(ad_sel, tex_name, ras_name, &k_a)
        );

        // Color operation.
        let c_bias_sel = bits(cenv, 16, 2);
        if c_bias_sel != 3 {
            let scale = bits(cenv, 20, 2);
            let lshift = if scale == 3 { 0 } else { scale };
            let rshift = u32::from(scale == 3);
            let bias: i32 = match c_bias_sel {
                1 => 128,
                2 => -128,
                _ => 0,
            };
            let sub = bits(cenv, 18, 1) != 0;
            let round: i32 = if scale == 3 {
                0
            } else if sub {
                127
            } else {
                128
            };
            s.push_str("        let cc_ = cc + (cc >> vec3<u32>(7u));\n");
            s.push_str("        var ct = ca * (vec3<i32>(256) - cc_) + cb * cc_;\n");
            if lshift != 0 {
                let _ = writeln!(s, "        ct <<= vec3<u32>({lshift}u);");
            }
            if round != 0 {
                let _ = writeln!(s, "        ct += vec3<i32>({round});");
            }
            s.push_str("        ct >>= vec3<u32>(8u);\n");
            if sub {
                s.push_str("        ct = -ct;\n");
            }
            let d_term = match (bias, lshift) {
                (0, 0) => "cd".to_owned(),
                (b, 0) => format!("(cd + vec3<i32>({b}))"),
                (0, ls) => format!("(cd << vec3<u32>({ls}u))"),
                (b, ls) => format!("((cd + vec3<i32>({b})) << vec3<u32>({ls}u))"),
            };
            if rshift != 0 {
                let _ = writeln!(s, "        var color = ({d_term} + ct) >> vec3<u32>(1u);");
            } else {
                let _ = writeln!(s, "        var color = {d_term} + ct;");
            }
        } else {
            let cmp_mode = bits(cenv, 20, 2);
            let op = if bits(cenv, 18, 1) != 0 { ">" } else { "==" };
            let _ = writeln!(s, "        let cua = vec4<u32>(vec4<i32>(ca, aa));");
            let _ = writeln!(s, "        let cub = vec4<u32>(vec4<i32>(cb, ab));");
            match cmp_mode {
                0 => {
                    let _ = writeln!(
                        s,
                        "        var color = cd + select(vec3<i32>(0), cc, cua.r {op} cub.r);"
                    );
                }
                1 => {
                    let _ = writeln!(
                        s,
                        "        var color = cd + select(vec3<i32>(0), cc, ((cua.g << 8u) | cua.r) {op} ((cub.g << 8u) | cub.r));"
                    );
                }
                2 => {
                    let _ = writeln!(
                        s,
                        "        var color = cd + select(vec3<i32>(0), cc, ((cua.b << 16u) | (cua.g << 8u) | cua.r) {op} ((cub.b << 16u) | (cub.g << 8u) | cub.r));"
                    );
                }
                _ => {
                    let _ = writeln!(
                        s,
                        "        var color = cd + select(vec3<i32>(0), cc, cua.rgb {op} cub.rgb);"
                    );
                }
            }
        }

        // Alpha operation.
        let a_bias_sel = bits(aenv, 16, 2);
        if a_bias_sel != 3 {
            let scale = bits(aenv, 20, 2);
            let lshift = if scale == 3 { 0 } else { scale };
            let rshift = u32::from(scale == 3);
            let bias: i32 = match a_bias_sel {
                1 => 128,
                2 => -128,
                _ => 0,
            };
            let sub = bits(aenv, 18, 1) != 0;
            let round: i32 = if scale == 3 {
                0
            } else if sub {
                127
            } else {
                128
            };
            s.push_str("        let ac_ = ac + (ac >> 7u);\n");
            s.push_str("        var at_ = aa * (256 - ac_) + ab * ac_;\n");
            if lshift != 0 {
                let _ = writeln!(s, "        at_ <<= {lshift}u;");
            }
            if round != 0 {
                let _ = writeln!(s, "        at_ += {round};");
            }
            if sub {
                s.push_str("        at_ = (-at_) >> 8u;\n");
            } else {
                s.push_str("        at_ >>= 8u;\n");
            }
            let d_term = match (bias, lshift) {
                (0, 0) => "ad".to_owned(),
                (b, 0) => format!("(ad + {b})"),
                (0, ls) => format!("(ad << {ls}u)"),
                (b, ls) => format!("((ad + {b}) << {ls}u)"),
            };
            if rshift != 0 {
                let _ = writeln!(s, "        var alpha = ({d_term} + at_) >> 1u;");
            } else {
                let _ = writeln!(s, "        var alpha = {d_term} + at_;");
            }
        } else {
            let cmp_mode = bits(aenv, 20, 2);
            let op = if bits(aenv, 18, 1) != 0 { ">" } else { "==" };
            let _ = writeln!(s, "        let aua = vec4<u32>(vec4<i32>(ca, aa));");
            let _ = writeln!(s, "        let aub = vec4<u32>(vec4<i32>(cb, ab));");
            let cond = match cmp_mode {
                0 => format!("aua.r {op} aub.r"),
                1 => format!("((aua.g << 8u) | aua.r) {op} ((aub.g << 8u) | aub.r)"),
                2 => format!(
                    "((aua.b << 16u) | (aua.g << 8u) | aua.r) {op} ((aub.b << 16u) | (aub.g << 8u) | aub.r)"
                ),
                _ => format!("aua.a {op} aub.a"),
            };
            let _ = writeln!(s, "        var alpha = ad + select(0, ac, {cond});");
        }

        // Clamp & store.
        if bits(cenv, 19, 1) != 0 {
            s.push_str("        color = clamp(color, vec3<i32>(0), vec3<i32>(255));\n");
        } else {
            s.push_str("        color = clamp(color, vec3<i32>(-1024), vec3<i32>(1023));\n");
        }
        if bits(aenv, 19, 1) != 0 {
            s.push_str("        alpha = clamp(alpha, 0, 255);\n");
        } else {
            s.push_str("        alpha = clamp(alpha, -1024, 1023);\n");
        }
        let cdest = bits(cenv, 22, 2);
        let adest = bits(aenv, 22, 2);
        let _ = writeln!(s, "        r{cdest} = vec4<i32>(color, r{cdest}.a);");
        let _ = writeln!(s, "        r{adest}.a = alpha;");
        s.push_str("    }\n");
    }

    // Final stage output.
    let last_cdest = bits(st_cenv[nstages - 1], 22, 2);
    let last_adest = bits(st_aenv[nstages - 1], 22, 2);
    if fsel != 0 {
        let _ = writeln!(
            s,
            "    var output = vec4<i32>(r{last_cdest}.rgb, r{last_adest}.a) & vec4<i32>(255);"
        );
    } else {
        let _ = writeln!(
            s,
            "    let output = vec4<i32>(r{last_cdest}.rgb, r{last_adest}.a) & vec4<i32>(255);"
        );
    }

    // Alpha test.
    if mode != crate::MODE_DEPTH_ONLY {
        let at_cfg = bp[0xF3];
        let f0 = bits(at_cfg, 16, 3);
        let f1 = bits(at_cfg, 19, 3);
        let logic = bits(at_cfg, 22, 2);
        let at_reg = bp_expr(0xF3);
        let c0 = alpha_cmp("output.a", &format!("i32({at_reg} & 0xFFu)"), f0);
        let c1 = alpha_cmp("output.a", &format!("i32(({at_reg} >> 8u) & 0xFFu)"), f1);
        match combine_bool(c0, c1, logic) {
            BoolExpr::Const(true) => {}
            BoolExpr::Const(false) => {
                s.push_str("    discard;\n");
            }
            BoolExpr::Expr(cond) => {
                let _ = writeln!(s, "    if !({cond}) {{ discard; }}");
            }
        }
    }

    // Z texture.
    if zop != 0 {
        let _ = writeln!(s, "    var zt = {} & 0x00FFFFFFu;", bp_expr(0xF4));
        s.push_str("    let raw = vec4<u32>(raw_tex & vec4<i32>(255));\n");
        match bits(ztex2, 0, 2) {
            0 => s.push_str("    zt += raw.a;\n"),
            1 => s.push_str("    zt += (raw.a << 8u) | raw.r;\n"),
            _ => s.push_str("    zt += (raw.r << 16u) | (raw.g << 8u) | raw.b;\n"),
        }
        if zop == 1 {
            s.push_str("    zt += u32(z);\n");
        }
        s.push_str("    z = i32(zt & 0x00ffffffu);\n");
    }

    // Fog.
    if fsel != 0 {
        if bits(fog3, 20, 1) == 0 {
            let _ = writeln!(
                s,
                "    let denom = i32({} & 0x00FFFFFFu) - (z >> ({} & 0x1Fu));",
                bp_expr(0xEF),
                bp_expr(0xF0)
            );
            s.push_str("    var ze: f32;\n");
            s.push_str("    if denom == 0 {\n");
            s.push_str("        ze = 0.0;\n");
            s.push_str("    } else {\n");
            s.push_str("        ze = opaque(st.fog.x * 16777215.0) / f32(denom);\n");
            s.push_str("    }\n");
        } else {
            s.push_str("    var ze = st.fog.x * opaque(f32(z) / 16777215.0);\n");
        }
        if fog_range {
            s.push_str("    if st.fog.z != 0.0 {\n");
            let _ = writeln!(
                s,
                "        let offset = opaque(f32(ex) - f32(i32({} & 0x3FFu) - 342)) / st.fog.z;",
                bp_expr(0xE8)
            );
            s.push_str("        let index = clamp(9.0 - opaque(abs(offset) * 9.0), 0.0, 9.0);\n");
            s.push_str("        let lower = i32(index);\n");
            s.push_str("        let upper = min(lower + 1, 9);\n");
            s.push_str("        let kl = fog_k(lower) * 4.0;\n");
            s.push_str("        let ku = fog_k(upper) * 4.0;\n");
            s.push_str("        let factor = opaque(f32(upper) - index);\n");
            s.push_str("        let kk = opaque(kl * factor) + opaque(ku * (1.0 - factor));\n");
            s.push_str("        if kk != 0.0 {\n");
            s.push_str("            ze = opaque(ze) * opaque(sqrt(opaque(offset * offset) + opaque(kk * kk)) / kk);\n");
            s.push_str("        }\n");
            s.push_str("    }\n");
        }
        s.push_str("    ze = opaque(ze) - st.fog.y;\n");
        s.push_str("    let ze_bits = bitcast<u32>(ze);\n");
        s.push_str("    if (ze_bits & 0x7FFFFFFFu) >= 0x7F800000u {\n");
        s.push_str("        ze = select(0.0, 1.0, ze_bits == 0x7F800000u);\n");
        s.push_str("    }\n");
        s.push_str("    var fog = opaque(clamp(ze, 0.0, 1.0));\n");
        match fsel {
            4 => s.push_str("    fog = 1.0 - opaque(exp2(-8.0 * fog));\n"),
            5 => s.push_str("    fog = 1.0 - opaque(exp2(opaque(-8.0 * fog) * fog));\n"),
            6 => s.push_str("    fog = exp2(-8.0 * opaque(1.0 - fog));\n"),
            7 => {
                s.push_str("    let f_ = opaque(1.0 - fog); fog = exp2(opaque(-8.0 * f_) * f_);\n")
            }
            _ => {}
        }
        s.push_str("    let fi = i32(fog * 256.0);\n");
        s.push_str("    let inv = 256 - fi;\n");
        let _ = writeln!(s, "    let fc = {};", bp_expr(0xF2));
        s.push_str("    let fcol = vec3<i32>(i32((fc >> 16u) & 0xFFu), i32((fc >> 8u) & 0xFFu), i32(fc & 0xFFu));\n");
        s.push_str(
            "    output = vec4<i32>((output.rgb * inv + fi * fcol) >> vec3<u32>(8u), output.a);\n",
        );
    }

    // EFB format & dithering.
    let final_var = if rgba6 {
        if dither_en {
            s.push_str("    var dither = array<i32, 4>(0, 2, 3, 1);\n");
            s.push_str("    let d_ = dither[(ey & 1) * 2 + (ex & 1)];\n");
            s.push_str("    var final_c = vec4<i32>(((output.rgb - (output.rgb >> vec3<u32>(6u))) + d_) & vec3<i32>(0xfc), output.a);\n");
            s.push_str("    final_c = (final_c & vec4<i32>(0xfc)) | ((final_c & vec4<i32>(0xfc)) >> vec4<u32>(6u));\n");
        } else {
            s.push_str("    let final_c = (output & vec4<i32>(0xfc)) | ((output & vec4<i32>(0xfc)) >> vec4<u32>(6u));\n");
        }
        "final_c"
    } else {
        "output"
    };

    // Destination alpha.
    let dst_alpha_en = bits(bp[0x42], 8, 1) != 0;
    let written_a = if dst_alpha_en {
        let _ = writeln!(s, "    var written_a = i32({} & 0xFFu);", bp_expr(0x42));
        if rgba6 {
            s.push_str("    written_a = (written_a & 0xfc) | (written_a >> 6u);\n");
        }
        "written_a"
    } else {
        // Note: `final_c.a` (or `output.a`)
        if rgba6 { "final_c.a" } else { "output.a" }
    };

    let early_depth = bits(pe, 6, 1) != 0;
    let depth_var = if zop != 0 && early_depth {
        "raster_z"
    } else {
        "z"
    };
    if keep_varyings {
        // Keep every `Varyings` channel live on Metal so the vertex+fragment pipeline linker
        // allocates the same stage-in interpolator layout as `gx.wgsl` (`st.mode.y` is 0 for
        // every non-clear draw, matching `opaque`).
        s.push_str(
            "    let kt_ = in.t0 + in.t1 + in.t2 + in.t3 + in.t4 + in.t5 + in.t6 + in.t7;\n",
        );
        s.push_str("    let kc_ = in.c0 + in.c1;\n");
        s.push_str("    let keep_ = i32(bitcast<u32>(kt_.x + kt_.y + kt_.z + kc_.x + kc_.y + kc_.z + kc_.w) & st.mode.y);\n");
        let _ = writeln!(
            s,
            "    out.color = vec4<f32>(vec3<f32>({final_var}.rgb ^ vec3<i32>(keep_)), f32({written_a} ^ keep_)) / 255.0;"
        );
        s.push_str("    out.alpha = vec4<f32>(f32(output.a ^ keep_) / 255.0);\n");
        let _ = writeln!(s, "    out.depth = efb_depth({depth_var} ^ keep_);");
    } else {
        let _ = writeln!(
            s,
            "    out.color = vec4<f32>(vec3<f32>({final_var}.rgb), f32({written_a})) / 255.0;"
        );
        s.push_str("    out.alpha = vec4<f32>(f32(output.a) / 255.0);\n");
        let _ = writeln!(s, "    out.depth = efb_depth({depth_var});");
    }
    s.push_str("    return out;\n}\n");
    s
}
