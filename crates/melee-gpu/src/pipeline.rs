// SPDX-License-Identifier: GPL-3.0-or-later

//! Pipeline keys, GX draw-pass planning, uniforms, anisotropic filtering, and pipeline/shader
//! configuration for [`Renderer`].
//!
//! Shared GX invariants (maximum indirect stages, TEV/indirect register decoding, early-Z /
//! alpha-test two-pass splitting, unsupported-feature notes, and uniform render parameters) live
//! here as the single source of truth used by Exact (`draw`), Fast (`material`), and the
//! specialized TEV compiler (`tev`, `tev_gen`).

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use bytemuck::{Pod, Zeroable};
use melee_gx::State;
use melee_gx::xform::Viewport;

use crate::draw::Command;
use crate::efb::{COLOR_FORMAT, DEPTH_FORMAT};
use crate::{ListsHeld, Renderer, SharedSpecialized, TevMode, TevStats, bits, sext, tev};

/// Maximum number of GX indirect texture stages (BP 0x27 holds 4 x 6-bit entries, BP 0x25..=0x26
/// hold 4 x 8-bit scale entries).
pub(crate) const MAX_IND_STAGES: usize = 4;

/// Uniforms are bound at offsets aligned to 256 bytes.
pub(crate) const UNIFORM_STRIDE: usize = std::mem::size_of::<Uniforms>().next_multiple_of(256);

pub(crate) const MODE_DRAW: u32 = 0;
pub(crate) const MODE_CLEAR: u32 = 1;
pub(crate) const MODE_DEPTH_ONLY: u32 = 2;

/// Number of active TEV stages from BP `GENMODE` (1..=16).
pub(crate) fn tev_stages(bp: &[u32; 256]) -> usize {
    bits(bp[0x00], 10, 4) as usize + 1
}

/// Number of active indirect stages from BP `GENMODE`, clamped to [`MAX_IND_STAGES`].
pub(crate) fn ind_stages(bp: &[u32; 256]) -> usize {
    (bits(bp[0x00], 16, 3) as usize).min(MAX_IND_STAGES)
}

/// The 12-bit TEV order field for `stage` (`0..16`) from BP `0x28..=0x2F`.
pub(crate) fn tev_order(bp: &[u32; 256], stage: usize) -> u32 {
    bp[0x28 + (stage >> 1)] >> ((stage & 1) * 12)
}

/// The texture map index (`0..8`) sampled by indirect stage `stage` (`0..MAX_IND_STAGES`).
pub(crate) fn ind_map(bp: &[u32; 256], stage: usize) -> usize {
    bits(bp[0x27], 6 * stage as u32, 3) as usize
}

/// The texture coordinate index (`0..8`) sampled by indirect stage `stage` (`0..MAX_IND_STAGES`).
pub(crate) fn ind_coord(bp: &[u32; 256], stage: usize) -> u32 {
    bits(bp[0x27], 6 * stage as u32 + 3, 3)
}

/// The texture maps a draw's TEV and indirect stages read.
pub(crate) fn texture_maps(state: &State) -> impl Iterator<Item = usize> + '_ {
    let bp = &state.bp;
    let tev = (0..tev_stages(bp)).filter_map(move |n| {
        let order = tev_order(bp, n);
        (bits(order, 6, 1) != 0).then(|| bits(order, 0, 3) as usize)
    });
    let indirect = (0..ind_stages(bp)).map(move |i| ind_map(bp, i));
    tev.chain(indirect)
}

/// Unpacks a TEV color or konstant register pair (`RA`, `BG`) into signed 11-bit RGBA channels.
pub(crate) fn tev_color_reg(ra: u32, bg: u32) -> [i32; 4] {
    [
        sext(ra & 0x7FF, 11),
        sext(bg >> 12 & 0x7FF, 11),
        sext(bg & 0x7FF, 11),
        sext(ra >> 12 & 0x7FF, 11),
    ]
}

/// Packs 8 per-map mip-level/copy-scale words into the two `vec4<u32>` slots of [`Uniforms`].
pub(crate) fn pack_levels(levels: [u32; 8]) -> [[u32; 4]; 2] {
    [
        [levels[0], levels[1], levels[2], levels[3]],
        [levels[4], levels[5], levels[6], levels[7]],
    ]
}

/// Packs the EFB vertical scale and width into `Uniforms::mode[3]`.
pub(crate) fn efb_mode_word(scale: u32, width: u32) -> u32 {
    scale | (width << 4)
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(crate) struct Uniforms {
    pub(crate) bp: [u32; 256],
    pub(crate) colors: [[i32; 4]; 4],
    pub(crate) konsts: [[i32; 4]; 4],
    pub(crate) depth: [f32; 4],
    pub(crate) fog: [f32; 4],
    pub(crate) levels: [[u32; 4]; 2],
    pub(crate) mode: [u32; 4],
    /// The player's texture filtering: x, [`Anisotropy`]'s most samples (0 or 1 for none).
    pub(crate) filtering: [u32; 4],
}

impl Uniforms {
    pub(crate) fn of(state: &State, levels: [u32; 8], mode: [u32; 4]) -> Uniforms {
        let mut u = Uniforms::zeroed();
        u.bp = state.bp;
        for i in 0..4 {
            u.colors[i] = tev_color_reg(state.color_ra[i], state.color_bg[i]);
            u.konsts[i] = tev_color_reg(state.konst_ra[i], state.konst_bg[i]);
        }
        let vp = Viewport::of(&state.xf);
        u.depth = [vp.z_range, vp.far_z, 0.0, 0.0];
        let float = |v: u32| {
            f32::from_bits(bits(v, 19, 1) << 31 | bits(v, 11, 8) << 23 | bits(v, 0, 11) << 12)
        };
        let (a, c) = (state.bp[0xEE], state.bp[0xF1]);
        let nan_case =
            bits(a, 11, 8) == 255 && bits(c, 11, 8) == 255 && bits(a, 19, 1) == bits(c, 19, 1);
        let (fa, fc) = if nan_case {
            (
                0.0,
                if bits(a, 19, 1) == 0 {
                    f32::NEG_INFINITY
                } else {
                    f32::INFINITY
                },
            )
        } else {
            (float(a), float(c))
        };
        u.fog = [fa, fc, vp.wd, 0.0];
        u.levels = pack_levels(levels);
        u.mode = mode;
        u
    }

    /// Sets the renderer-owned pixel scale/width and texture filtering fields on `self`.
    pub(crate) fn set_render_params(&mut self, scale: u32, width: u32, aniso_word: u32) {
        // The shader's pixel coordinates are in scaled pixels: the vertical scale, and the
        // EFB's width for the console's 640.
        self.mode[3] = efb_mode_word(scale, width);
        self.filtering[0] = aniso_word;
    }
}

/// Anisotropic filtering, the player's Texture filtering (off by default: it changes the
/// frames from the console's). Where a texture GX filters linearly as it shrinks is seen at an
/// angle, its footprint on the texture is long and thin; GX takes its level of detail from the
/// footprint's longest side, which blurs it across the short one. With this, gx.wgsl takes up to
/// this many of GX's own samples along the long side at the level of detail of the footprint
/// over their count, and averages them. A footprint as wide as it's long, and every texture GX
/// samples nearest, is sampled as GX does.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Anisotropy(u32);

impl Anisotropy {
    /// GX's own sampling.
    pub const OFF: Anisotropy = Anisotropy(1);
    /// The choices: off, then 2, 4, 8 and 16 samples.
    pub const CHOICES: [Anisotropy; 5] = [
        Anisotropy(1),
        Anisotropy(2),
        Anisotropy(4),
        Anisotropy(8),
        Anisotropy(16),
    ];

    /// At most `samples` samples along a footprint: the largest choice not above it (off
    /// below 2).
    pub fn new(samples: u32) -> Anisotropy {
        Anisotropy::CHOICES
            .into_iter()
            .rev()
            .find(|a| a.0 <= samples)
            .unwrap_or(Anisotropy::OFF)
    }

    /// The most samples taken along a footprint (1: GX's one).
    pub fn samples(self) -> u32 {
        self.0.max(1)
    }

    pub fn is_off(self) -> bool {
        self.samples() < 2
    }

    /// What the shader's `filtering.x` holds: 0 when off, which every draw had before.
    pub(crate) fn word(self) -> u32 {
        if self.is_off() { 0 } else { self.0 }
    }
}

/// What a pipeline is made for: blending, which channels it writes, and depth.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct PipelineKey {
    /// None, or (src factor, dst factor, subtract) as BP 0x41 has them, and whether the written
    /// alpha is the constant (destination alpha).
    pub(crate) blend: Option<(u32, u32, bool)>,
    pub(crate) const_alpha: bool,
    pub(crate) write_color: bool,
    pub(crate) write_alpha: bool,
    pub(crate) depth_compare: Option<u32>,
    pub(crate) depth_write: bool,
    /// The fragment shader promises a reversed depth no nearer than the rasterized one
    /// (`early_depth_test(less_equal)`), so the GPU can drop fragments its depth test would
    /// fail before shading them.
    pub(crate) early_z: bool,
    pub(crate) vertices: Vertices,
}

/// What a pipeline's vertices are: the draws' own words (`vs_main`), or a mesh's, which the
/// transforms on the GPU wrote (`vs_mesh`), drawn with GX's back face culling as the GPU's.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub(crate) struct Vertices {
    pub(crate) mesh: bool,
    /// The faces culled: none (0), the front (1) or the back (2), as the GPU faces them.
    pub(crate) cull: u8,
    /// Whether clockwise triangles face the front (a viewport mirrored horizontally).
    pub(crate) front_cw: bool,
}

impl Vertices {
    /// Vertices stored in the mesh layout (`vs_mesh`) whose back faces were already culled on
    /// the CPU, so GPU culling stays off.
    pub(crate) const fn cpu_mesh() -> Vertices {
        Vertices {
            mesh: true,
            cull: 0,
            front_cw: false,
        }
    }

    /// Vertices stored in the mesh layout (`vs_mesh`) with GPU culling matching GX.
    pub(crate) const fn for_mesh(cull: u8, front_cw: bool) -> Vertices {
        Vertices {
            mesh: true,
            cull,
            front_cw,
        }
    }
}

impl PipelineKey {
    /// The pipeline key for `state`'s blending, color/alpha masks, and depth mode (without
    /// `early_z` or vertex mode).
    pub(crate) fn of_state(state: &State) -> PipelineKey {
        let zmode = state.bp[0x40];
        let blend = state.bp[0x41];
        let format = bits(state.bp[0x43], 0, 3);
        let has_alpha = format == 1;
        let test = bits(zmode, 0, 1) != 0;
        PipelineKey {
            blend: (bits(blend, 0, 1) != 0).then(|| {
                (
                    bits(blend, 8, 3),
                    bits(blend, 5, 3),
                    bits(blend, 11, 1) != 0,
                )
            }),
            const_alpha: bits(state.bp[0x42], 8, 1) != 0,
            write_color: bits(blend, 3, 1) != 0,
            write_alpha: bits(blend, 4, 1) != 0 && has_alpha,
            depth_compare: test.then(|| bits(zmode, 1, 3)),
            depth_write: test && bits(zmode, 4, 1) != 0,
            early_z: false,
            vertices: Vertices::default(),
        }
    }

    pub(crate) fn pack(&self) -> [u32; 8] {
        let (has_blend, src, dst, sub) = match self.blend {
            Some((s, d, sub)) => (1, s, d, u32::from(sub)),
            None => (0, 0, 0, 0),
        };
        [
            has_blend
                | sub << 1
                | u32::from(self.const_alpha) << 2
                | u32::from(self.early_z) << 3
                | u32::from(self.vertices.mesh) << 4
                | u32::from(self.vertices.cull) << 5
                | u32::from(self.vertices.front_cw) << 7,
            src,
            dst,
            u32::from(self.write_color),
            u32::from(self.write_alpha),
            self.depth_compare.map_or(8, |c| c & 7),
            u32::from(self.depth_write),
            0x4D47_5055, // a mark, so a stray list isn't taken for keys
        ]
    }

    pub(crate) fn unpack(k: [u32; 8]) -> Option<PipelineKey> {
        if k[7] != 0x4D47_5055 || k[1] > 7 || k[2] > 7 || k[5] > 8 {
            return None;
        }
        Some(PipelineKey {
            blend: (k[0] & 1 != 0).then_some((k[1], k[2], k[0] & 2 != 0)),
            const_alpha: k[0] & 4 != 0,
            write_color: k[3] != 0,
            write_alpha: k[4] != 0,
            depth_compare: (k[5] < 8).then_some(k[5]),
            depth_write: k[6] != 0,
            early_z: k[0] & 8 != 0,
            vertices: Vertices {
                mesh: k[0] & 16 != 0,
                cull: (k[0] >> 5 & 3) as u8,
                front_cw: k[0] & 128 != 0,
            },
        })
    }
}

/// One render pass in a [`DrawPlan`]: its pipeline key (vertices aside) and shader draw mode.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct PassPlan {
    pub(crate) key: PipelineKey,
    pub(crate) mode: u32,
}

/// The draw-pass plan derived from GX registers: pipeline passes (1 pass, or 2 passes for early-Z
/// depth write with a failing alpha test) and unsupported-feature notes. Shared by Exact
/// (`draw::push_draw`) and Fast (`material`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct DrawPlan {
    pub(crate) passes: [PassPlan; 2],
    pub(crate) two_passes: bool,
    /// Bitmask into [`DrawPlan::NOTES`].
    pub(crate) notes: u8,
}

impl DrawPlan {
    /// Unsupported-feature notes tracked by bit index in [`DrawPlan::notes`].
    pub(crate) const NOTES: [&'static str; 3] = [
        "indirect texturing",
        "logic op",
        "EFB format other than RGB8 and RGBA6",
    ];

    /// Computes the draw plan for `state`. `alpha_can_fail` is invoked with `state.bp[0xF3]` only
    /// when early-Z depth writing is enabled and a two-pass split is possible.
    pub(crate) fn of(
        state: &State,
        allow_early_z: bool,
        opaque: bool,
        alpha_can_fail: impl FnOnce(u32) -> bool,
    ) -> DrawPlan {
        let mut base = PipelineKey::of_state(state);
        base.early_z = allow_early_z && depth_follows_raster(state);
        if opaque {
            base.blend = None;
        }
        let mut notes = 0u8;
        if bits(state.bp[0x00], 16, 3) != 0 {
            notes |= 1 << 0;
        }
        let blend = state.bp[0x41];
        if bits(blend, 0, 1) == 0 && bits(blend, 1, 1) != 0 && bits(blend, 12, 4) != 3 {
            notes |= 1 << 1;
        }
        if bits(state.bp[0x43], 0, 3) > 1 {
            notes |= 1 << 2;
        }
        // A z test before texturing still updates depth where the alpha test then fails. Split
        // every non-NEVER depth compare into two passes:
        // - Equality-including compares (`c & 2 != 0`: EQUAL, LEQUAL, GEQUAL, ALWAYS): depth-only
        //   pass first (preserving intra-draw self-occlusion), then `EQUAL` color pass.
        // - Strict compares (`LESS`, `GREATER`, `NEQUAL`): color pass first against the original
        //   depth with writes enabled (`..base`: coplanar `z == stored_z` fragments are rejected
        //   while alpha-passing fragments immediately update depth for intra-draw occlusion), then
        //   depth-only pass with the original compare and writes enabled (so alpha-failed
        //   fragments still write depth for subsequent draws).
        let early = bits(state.bp[0x43], 6, 1) != 0;
        let two_passes = early
            && base.depth_write
            && base.depth_compare != Some(0)
            && alpha_can_fail(state.bp[0xF3]);
        let passes = if two_passes {
            let depth_only = PassPlan {
                key: PipelineKey {
                    blend: None,
                    write_color: false,
                    write_alpha: false,
                    ..base
                },
                mode: MODE_DEPTH_ONLY,
            };
            if base.depth_compare.is_some_and(|c| c & 2 != 0) {
                [
                    depth_only,
                    PassPlan {
                        key: PipelineKey {
                            depth_compare: Some(2),
                            depth_write: false,
                            ..base
                        },
                        mode: MODE_DRAW,
                    },
                ]
            } else {
                [
                    PassPlan {
                        key: base,
                        mode: MODE_DRAW,
                    },
                    depth_only,
                ]
            }
        } else {
            [PassPlan {
                key: base,
                mode: MODE_DRAW,
            }; 2]
        };
        DrawPlan {
            passes,
            two_passes,
            notes,
        }
    }

    /// Returns true when `state` requires a two-pass early-Z split under [`DrawPlan::of`].
    pub(crate) fn is_two_pass(state: &State, alpha_can_fail: impl FnOnce(u32) -> bool) -> bool {
        let early = bits(state.bp[0x43], 6, 1) != 0;
        let zmode = state.bp[0x40];
        let depth_write = bits(zmode, 0, 1) != 0 && bits(zmode, 4, 1) != 0;
        let depth_never = bits(zmode, 1, 3) == 0;
        early && depth_write && !depth_never && alpha_can_fail(state.bp[0xF3])
    }

    pub(crate) fn passes(&self) -> &[PassPlan] {
        &self.passes[..if self.two_passes { 2 } else { 1 }]
    }

    pub(crate) fn unsupported_notes(notes: u8) -> impl Iterator<Item = &'static str> {
        Self::NOTES
            .into_iter()
            .enumerate()
            .filter(move |&(bit, _)| notes & (1 << bit) != 0)
            .map(|(_, note)| note)
    }
}

/// Whether a draw's depth test can run before its shader: it tests depth, and writes the
/// depth it rasterized (no z texture replaces or adds to it, or the z test comes before
/// texturing) through GXSetViewport's z range 0 to 1, for which `efb_depth` never comes
/// out nearer than the rasterized depth (see gx.wgsl).
pub(crate) fn depth_follows_raster(state: &State) -> bool {
    let vp = Viewport::of(&state.xf);
    let test = bits(state.bp[0x40], 0, 1) != 0;
    let ztex = bits(state.bp[0xF5], 2, 2) != 0;
    let early = bits(state.bp[0x43], 6, 1) != 0;
    test && (!ztex || early) && vp.z_range == 16_777_215.0 && vp.far_z == 16_777_215.0
}

pub(crate) fn alpha_passes(at: u32, a: u32) -> bool {
    let cmp = |r: u32, f: u32| match f {
        0 => false,
        1 => a < r,
        2 => a == r,
        3 => a <= r,
        4 => a > r,
        5 => a != r,
        6 => a >= r,
        _ => true,
    };
    let c0 = cmp(bits(at, 0, 8), bits(at, 16, 3));
    let c1 = cmp(bits(at, 8, 8), bits(at, 19, 3));
    match bits(at, 22, 2) {
        0 => c0 && c1,
        1 => c0 || c1,
        2 => c0 != c1,
        _ => c0 == c1,
    }
}

/// Makes sure every command has a pipeline to draw with: where its uber pipeline isn't made
/// yet (it's made on the shader threads), its specialized one made on the spot, the commands'
/// together on every shader thread and this one; a command only the uber shader draws waits for
/// its own. Nothing to do once every uber pipeline asked for is made.
pub(crate) fn ready(commands: &[Command], tev: &mut tev::Specializer) {
    if !tev.uber_pending()
        && !tev.take_failures()
        && !(tev.has_failed_uber() && tev.specialized_pending())
    {
        return;
    }
    let mut wanted = Vec::new();
    let mut uber = Vec::new();
    for c in commands {
        if tev.uber(c.pipeline).is_some() || tev.pipeline(c.pipeline, c.tev).is_some() {
            continue;
        }
        if c.tev == tev::UBER || tev.is_failed(c.pipeline, c.tev) {
            if !tev.is_failed(c.pipeline, tev::UBER) {
                uber.push(c.pipeline);
            }
        } else {
            wanted.push((c.pipeline, c.tev));
        }
    }
    if !wanted.is_empty() {
        tev.make_now(&wanted);
        // Any specialized compile that failed while `make_now` ran still needs its uber fallback
        // in this flush so the draw isn't skipped.
        for &(key, id) in &wanted {
            if tev.pipeline(key, id).is_none()
                && tev.uber(key).is_none()
                && !tev.is_failed(key, tev::UBER)
            {
                uber.push(key);
            }
        }
    }
    for key in uber {
        tev.uber_now(key);
    }
}

/// A pipeline drawing with `vertex`'s `vs_main` or `vs_mesh` and `fragment`'s `fs_main` for what
/// `key` says.
pub(crate) fn make_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    cache: Option<&wgpu::PipelineCache>,
    samples: u32,
    key: PipelineKey,
    vertex: &wgpu::ShaderModule,
    fragment: &wgpu::ShaderModule,
) -> wgpu::RenderPipeline {
    let blend = key.blend.map(|(src, dst, subtract)| {
        let component = |is_alpha: bool| {
            if is_alpha && key.const_alpha {
                wgpu::BlendComponent::REPLACE
            } else if subtract {
                wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::One,
                    dst_factor: wgpu::BlendFactor::One,
                    operation: wgpu::BlendOperation::ReverseSubtract,
                }
            } else {
                wgpu::BlendComponent {
                    src_factor: blend_factor(src, true),
                    dst_factor: blend_factor(dst, false),
                    operation: wgpu::BlendOperation::Add,
                }
            }
        };
        wgpu::BlendState {
            color: component(false),
            alpha: component(true),
        }
    });
    let mut mask = wgpu::ColorWrites::empty();
    if key.write_color {
        mask |= wgpu::ColorWrites::COLOR;
    }
    if key.write_alpha {
        mask |= wgpu::ColorWrites::ALPHA;
    }
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: None,
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: vertex,
            entry_point: Some(if key.vertices.mesh {
                "vs_mesh"
            } else {
                "vs_main"
            }),
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState {
            front_face: if key.vertices.front_cw {
                wgpu::FrontFace::Cw
            } else {
                wgpu::FrontFace::Ccw
            },
            cull_mode: match key.vertices.cull {
                1 => Some(wgpu::Face::Front),
                2 => Some(wgpu::Face::Back),
                _ => None,
            },
            ..Default::default()
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: DEPTH_FORMAT,
            depth_write_enabled: Some(key.depth_write),
            depth_compare: Some(
                key.depth_compare
                    .map_or(wgpu::CompareFunction::Always, compare_function),
            ),
            stencil: Default::default(),
            bias: Default::default(),
        }),
        multisample: wgpu::MultisampleState {
            count: samples,
            ..Default::default()
        },
        fragment: Some(wgpu::FragmentState {
            module: fragment,
            entry_point: Some("fs_main"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: COLOR_FORMAT,
                blend,
                write_mask: mask,
            })],
        }),
        multiview_mask: None,
        cache,
    })
}

/// Reversed-Z depth compare for GX's BP 0x40 compare function (larger depth buffer value = nearer).
fn compare_function(func: u32) -> wgpu::CompareFunction {
    use wgpu::CompareFunction as C;
    match func {
        0 => C::Never,
        1 => C::Greater,
        2 => C::Equal,
        3 => C::GreaterEqual,
        4 => C::Less,
        5 => C::NotEqual,
        6 => C::LessEqual,
        _ => C::Always,
    }
}

/// A blend factor of BP 0x41 for the color or alpha component; src1 is the TEV's alpha.
fn blend_factor(factor: u32, is_src: bool) -> wgpu::BlendFactor {
    use wgpu::BlendFactor as F;
    match factor {
        0 => F::Zero,
        1 => F::One,
        2 => {
            if is_src {
                F::Dst
            } else {
                F::Src
            }
        }
        3 => {
            if is_src {
                F::OneMinusDst
            } else {
                F::OneMinusSrc
            }
        }
        4 => F::Src1Alpha,
        5 => F::OneMinusSrc1Alpha,
        6 => F::DstAlpha,
        _ => F::OneMinusDstAlpha,
    }
}

/// Shared driver pipeline cache (`VkPipelineCache`) with optional idle-release lifecycle.
///
/// In managed mode ([`SharedPipelineCache::managed`]), the underlying `wgpu::PipelineCache` is
/// loaded lazily on the first pipeline compilation, persisted via its saver callback once
/// compilation drains to idle, and dropped so the driver does not keep tens of megabytes of raw
/// compilation cache pinned in RAM during steady-state play. Any later on-demand compilation
/// reloads it transparently on the background shader thread.
#[derive(Clone)]
pub struct SharedPipelineCache(Arc<PipelineCacheInner<wgpu::PipelineCache>>);

trait CacheBlob: Clone + Send + Sync + 'static {
    fn blob(&self) -> Option<Vec<u8>>;
}

impl CacheBlob for wgpu::PipelineCache {
    fn blob(&self) -> Option<Vec<u8>> {
        self.get_data()
    }
}

struct PipelineCacheState<C> {
    cache: Option<C>,
    active_leases: usize,
    dirty: bool,
    release_pending: bool,
    /// Monotonically incremented each time a lease marks the cache dirty so `release_if_idle`
    /// detects leases that started (and possibly already finished) while `get_data` / `saver`
    /// ran without holding `state`.
    lease_gen: u64,
}

type CacheLoader = Arc<dyn Fn() -> Option<Vec<u8>> + Send + Sync>;
type CacheSaver = Arc<dyn Fn(&[u8]) + Send + Sync>;
type CacheCreator<C> = Arc<dyn Fn(Option<&[u8]>) -> Option<C> + Send + Sync>;

enum CachePolicy<C> {
    Static,
    Managed {
        available: bool,
        creator: CacheCreator<C>,
        loader: CacheLoader,
        saver: CacheSaver,
    },
}

struct PipelineCacheInner<C> {
    /// Serializes load (`loader` + `creator`) and flush/release (`blob` + `saver` + `drop`).
    /// Lock order is always `io_lock` before `state`.
    io_lock: Mutex<()>,
    state: Mutex<PipelineCacheState<C>>,
    policy: CachePolicy<C>,
}

/// Scoped lease on a [`SharedPipelineCache`], keeping the underlying `wgpu::PipelineCache`
/// resident and preventing idle or shutdown release until all pipeline compilations using it
/// complete and this guard is dropped.
pub struct PipelineCacheLease(CacheLease<wgpu::PipelineCache>);

impl PipelineCacheLease {
    /// Borrows the underlying `wgpu::PipelineCache` while this lease is held.
    pub fn as_ref(&self) -> Option<&wgpu::PipelineCache> {
        self.0.as_ref()
    }
}

/// Active lease on a [`SharedPipelineCache`], preventing idle release while a pipeline is being
/// created.
pub(crate) struct CacheLease<C = wgpu::PipelineCache> {
    inner: Option<Arc<PipelineCacheInner<C>>>,
    cache: Option<C>,
}

impl<C> CacheLease<C> {
    pub(crate) fn as_ref(&self) -> Option<&C> {
        self.cache.as_ref()
    }
}

impl<C> Drop for CacheLease<C> {
    fn drop(&mut self) {
        self.cache.take();
        if let Some(inner) = self.inner.take() {
            let mut s = inner.state.lock().unwrap_or_else(|e| e.into_inner());
            s.active_leases = s.active_leases.saturating_sub(1);
        }
    }
}

impl<C: CacheBlob> PipelineCacheInner<C> {
    fn from_static(cache: Option<C>) -> Arc<Self> {
        Arc::new(Self {
            io_lock: Mutex::new(()),
            state: Mutex::new(PipelineCacheState {
                cache,
                active_leases: 0,
                dirty: false,
                release_pending: false,
                lease_gen: 0,
            }),
            policy: CachePolicy::Static,
        })
    }

    fn managed(
        available: bool,
        creator: impl Fn(Option<&[u8]>) -> Option<C> + Send + Sync + 'static,
        loader: impl Fn() -> Option<Vec<u8>> + Send + Sync + 'static,
        saver: impl Fn(&[u8]) + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            io_lock: Mutex::new(()),
            state: Mutex::new(PipelineCacheState {
                cache: None,
                active_leases: 0,
                dirty: false,
                release_pending: false,
                lease_gen: 0,
            }),
            policy: CachePolicy::Managed {
                available,
                creator: Arc::new(creator),
                loader: Arc::new(loader),
                saver: Arc::new(saver),
            },
        })
    }

    fn is_available(&self) -> bool {
        match &self.policy {
            CachePolicy::Static => self
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .cache
                .is_some(),
            CachePolicy::Managed { available, .. } => *available,
        }
    }

    fn is_loaded(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cache
            .is_some()
    }

    fn preload(&self) {
        let CachePolicy::Managed {
            available,
            creator,
            loader,
            ..
        } = &self.policy
        else {
            return;
        };
        if !*available {
            return;
        }
        {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if s.cache.is_some() {
                s.release_pending = false;
                return;
            }
        }
        let _io = self.io_lock.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if s.cache.is_some() {
                s.release_pending = false;
                return;
            }
        }
        let data = loader();
        let created = creator(data.as_deref());
        drop(data);
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.cache.is_none() {
            s.cache = created;
        }
        s.release_pending = false;
    }

    fn lease(self: &Arc<Self>) -> CacheLease<C> {
        {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let needs_load = s.cache.is_none()
                && matches!(
                    &self.policy,
                    CachePolicy::Managed {
                        available: true,
                        ..
                    }
                );
            if !needs_load {
                s.active_leases += 1;
                s.release_pending = false;
                if s.cache.is_some() {
                    s.dirty = true;
                    s.lease_gen = s.lease_gen.wrapping_add(1);
                }
                return CacheLease {
                    inner: Some(Arc::clone(self)),
                    cache: s.cache.clone(),
                };
            }
        }
        let CachePolicy::Managed {
            creator, loader, ..
        } = &self.policy
        else {
            unreachable!();
        };
        let _io = self.io_lock.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if s.cache.is_some() {
                s.active_leases += 1;
                s.release_pending = false;
                s.dirty = true;
                s.lease_gen = s.lease_gen.wrapping_add(1);
                return CacheLease {
                    inner: Some(Arc::clone(self)),
                    cache: s.cache.clone(),
                };
            }
        }
        let data = loader();
        let created = creator(data.as_deref());
        drop(data);
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.cache = created.clone();
        s.active_leases += 1;
        s.release_pending = false;
        if created.is_some() {
            s.dirty = true;
            s.lease_gen = s.lease_gen.wrapping_add(1);
        }
        CacheLease {
            inner: Some(Arc::clone(self)),
            cache: created,
        }
    }

    fn lease_loaded(self: &Arc<Self>) -> CacheLease<C> {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = s.cache.clone() {
            s.active_leases += 1;
            s.dirty = true;
            s.lease_gen = s.lease_gen.wrapping_add(1);
            CacheLease {
                inner: Some(Arc::clone(self)),
                cache: Some(c),
            }
        } else {
            CacheLease {
                inner: None,
                cache: None,
            }
        }
    }

    fn get_data(&self) -> Option<Vec<u8>> {
        let cache = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cache
            .clone();
        cache.as_ref().and_then(CacheBlob::blob)
    }

    fn release_if_idle(&self) -> bool {
        let CachePolicy::Managed { saver, .. } = &self.policy else {
            return false;
        };
        {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if s.cache.is_none() {
                s.release_pending = false;
                return false;
            }
            if s.active_leases > 0 {
                s.release_pending = true;
                return false;
            }
        }
        let _io = self.io_lock.lock().unwrap_or_else(|e| e.into_inner());
        let (snapshot, dirty, snap_gen) = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if s.cache.is_none() {
                s.release_pending = false;
                return false;
            }
            if s.active_leases > 0 {
                s.release_pending = true;
                return false;
            }
            (s.cache.clone(), s.dirty, s.lease_gen)
        };
        let Some(cache) = snapshot else {
            return false;
        };
        if dirty && let Some(data) = cache.blob() {
            saver(&data);
            drop(data);
        }
        let dropped = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if s.active_leases > 0 || s.lease_gen != snap_gen {
                // A lease started (and may have already finished compiling new pipelines) while
                // we were saving without holding `state`: keep the cache resident and dirty.
                s.release_pending = true;
                None
            } else {
                s.dirty = false;
                s.release_pending = false;
                s.cache.take()
            }
        };
        drop(cache);
        if let Some(old) = dropped {
            drop(old);
            drop(_io);
            tev::trim_heap();
            return true;
        }
        false
    }

    fn release_if_pending(&self) -> bool {
        let pending = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .release_pending;
        if pending {
            self.release_if_idle()
        } else {
            false
        }
    }

    fn flush_and_release(&self) {
        let CachePolicy::Managed { saver, .. } = &self.policy else {
            return;
        };
        let _io = self.io_lock.lock().unwrap_or_else(|e| e.into_inner());
        for attempt in 0..3 {
            let (snapshot, dirty, snap_gen) = {
                let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
                (s.cache.clone(), s.dirty, s.lease_gen)
            };
            let Some(cache) = snapshot else {
                return;
            };
            if dirty && let Some(data) = cache.blob() {
                saver(&data);
                drop(data);
            }
            let (old, retry) = {
                let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if s.active_leases > 0 {
                    // A compile lease is still active: keep the cache resident, dirty, and
                    // pending release so newly compiled entries are never discarded mid-compile.
                    s.dirty = true;
                    s.release_pending = true;
                    (None, false)
                } else if s.lease_gen != snap_gen {
                    if attempt < 2 {
                        (None, true)
                    } else {
                        // Leases kept advancing through the final retry: retain the cache dirty
                        // and pending release rather than dropping newly compiled entries.
                        s.dirty = true;
                        s.release_pending = true;
                        (None, false)
                    }
                } else {
                    s.dirty = false;
                    s.release_pending = false;
                    (s.cache.take(), false)
                }
            };
            drop(cache);
            if retry {
                continue;
            }
            if let Some(old) = old {
                drop(old);
                drop(_io);
                tev::trim_heap();
            }
            return;
        }
    }
}

impl Default for SharedPipelineCache {
    fn default() -> Self {
        Self::from_static(None)
    }
}

impl SharedPipelineCache {
    /// Wraps a fixed optional `wgpu::PipelineCache` that is never auto-released.
    pub fn from_static(cache: Option<wgpu::PipelineCache>) -> Self {
        Self(PipelineCacheInner::from_static(cache))
    }

    /// Creates a lazily loaded, idle-releasing driver pipeline cache on `device`.
    pub fn managed(
        device: wgpu::Device,
        loader: impl Fn() -> Option<Vec<u8>> + Send + Sync + 'static,
        saver: impl Fn(&[u8]) + Send + Sync + 'static,
    ) -> Self {
        let available = device.features().contains(wgpu::Features::PIPELINE_CACHE);
        Self(PipelineCacheInner::managed(
            available,
            move |data| Renderer::create_pipeline_cache(&device, data),
            loader,
            saver,
        ))
    }

    /// Whether this handle holds a static cache or manages a device that supports
    /// `Features::PIPELINE_CACHE`.
    pub fn is_available(&self) -> bool {
        self.0.is_available()
    }

    /// Whether a `wgpu::PipelineCache` is currently resident in memory.
    pub fn is_loaded(&self) -> bool {
        self.0.is_loaded()
    }

    /// Ensures a managed cache is resident in memory without marking it dirty, so render-thread
    /// [`Self::lease_loaded`] compiles at match start or after a renderer/MSAA/anisotropy switch
    /// always hit the warm driver cache.
    pub fn preload(&self) {
        self.0.preload();
    }

    /// Acquires a scoped active lease for compiling pipelines (loading lazily in managed mode).
    /// Keep the returned [`PipelineCacheLease`] alive across pipeline creation so
    /// [`Self::release_if_idle`] and [`Self::flush_and_release`] never drop the cache mid-compile.
    pub fn lease(&self) -> PipelineCacheLease {
        PipelineCacheLease(self.0.lease())
    }

    /// Non-blocking lease for the render thread: reuses an already-loaded cache if present without
    /// ever touching disk or blocking behind a background load/save.
    pub(crate) fn lease_loaded(&self) -> PipelineCacheLease {
        PipelineCacheLease(self.0.lease_loaded())
    }

    /// Serialized bytes of the currently resident cache, if any.
    pub fn get_data(&self) -> Option<Vec<u8>> {
        self.0.get_data()
    }

    /// In managed mode, saves (if dirty) and drops the in-memory `wgpu::PipelineCache` once no
    /// leases are active. If a lease is still active or ran while saving, retains the cache and
    /// marks `release_pending` so [`Self::release_if_pending`] completes the release later.
    pub fn release_if_idle(&self) -> bool {
        self.0.release_if_idle()
    }

    /// Completes a deferred [`Self::release_if_idle`] if `release_pending` was set while this
    /// caller held a lease.
    pub(crate) fn release_if_pending(&self) -> bool {
        self.0.release_if_pending()
    }

    /// Unconditionally flushes (if dirty) and drops the in-memory `wgpu::PipelineCache` on
    /// shutdown.
    pub fn flush_and_release(&self) {
        self.0.flush_and_release();
    }
}

impl Renderer {
    /// Makes a driver pipeline cache on `device` from an earlier run's `data` (from
    /// [`Renderer::pipeline_cache_data`]), where the device has `Features::PIPELINE_CACHE`.
    /// Several renderers on one device can share the cache via [`Renderer::share_pipeline_cache`].
    pub fn create_pipeline_cache(
        device: &wgpu::Device,
        data: Option<&[u8]>,
    ) -> Option<wgpu::PipelineCache> {
        if !device.features().contains(wgpu::Features::PIPELINE_CACHE) {
            return None;
        }
        // Safety: the data comes from `get_data` of a cache made on this kind of device;
        // `fallback` has wgpu start afresh when it doesn't match the adapter.
        Some(unsafe {
            device.create_pipeline_cache(&wgpu::PipelineCacheDescriptor {
                label: Some("melee-gpu"),
                data,
                fallback: true,
            })
        })
    }

    /// Uses the driver's pipeline cache from an earlier run (`data`, from
    /// [`Renderer::pipeline_cache_data`]), where the device keeps one: pipelines it holds
    /// compile without the driver's work. Call before drawing.
    pub fn use_pipeline_cache(&mut self, data: Option<&[u8]>) {
        let cache = Self::create_pipeline_cache(&self.device, data);
        self.share_pipeline_cache(cache);
    }

    /// Uses `cache` as the driver's pipeline cache: several renderers on one device share one
    /// cache so `driver-pipelines.bin` is loaded once instead of once per renderer.
    pub fn share_pipeline_cache(&mut self, cache: Option<wgpu::PipelineCache>) {
        self.cache = cache.clone();
        self.managed_cache = None;
        self.tev.maker.cache = SharedPipelineCache::from_static(cache);
    }

    /// Uses a managed [`SharedPipelineCache`] that loads lazily and releases its in-memory
    /// `VkPipelineCache` once background pipeline compilation drains to idle.
    pub fn share_managed_pipeline_cache(&mut self, cache: SharedPipelineCache) {
        self.cache = None;
        self.managed_cache = Some(cache.clone());
        self.tev.maker.cache = cache;
    }

    pub(crate) fn pipeline_cache_handle(&self) -> SharedPipelineCache {
        self.managed_cache
            .clone()
            .unwrap_or_else(|| SharedPipelineCache::from_static(self.cache.clone()))
    }

    pub(crate) fn pipeline_cache_lease_loaded(&self) -> PipelineCacheLease {
        match &self.managed_cache {
            Some(c) => c.lease_loaded(),
            None => PipelineCacheLease(CacheLease {
                inner: None,
                cache: self.cache.clone(),
            }),
        }
    }

    /// Whether specialized fragment shaders on this renderer hand SPIR-V directly to Vulkan
    /// (`PASSTHROUGH_SHADERS`) instead of keeping naga IR alive inside each pipeline.
    pub fn uses_passthrough_shaders(&self) -> bool {
        self.tev.maker.passthrough
    }

    /// The driver's pipeline cache's contents, to keep for the next run.
    pub fn pipeline_cache_data(&self) -> Option<Vec<u8>> {
        match &self.managed_cache {
            Some(c) => c.get_data(),
            None => self.cache.as_ref().and_then(|c| c.get_data()),
        }
    }

    /// The pipelines made so far, by what they're made for, to make again at the next run's
    /// start ([`Renderer::warm`]): a frame never waits for a pipeline it has needed before. In
    /// the order first asked for, so the next run makes first what it's likely to need first.
    pub fn pipeline_keys(&self) -> Vec<[u32; 8]> {
        self.tev.uber_keys().map(|k| k.pack()).collect()
    }

    /// Uber pipeline keys that failed compilation on this device, so persisted pipeline lists can
    /// prune previously cached keys that fail after a driver or device change.
    pub fn failed_pipeline_keys(&self) -> Vec<[u32; 8]> {
        self.tev.failed_uber_keys().map(|k| k.pack()).collect()
    }

    /// Makes the pipelines `keys` name, as [`Renderer::pipeline_keys`] gave them, on the shader
    /// threads, in their order, before the lists' specialized ones on a third of the threads (at
    /// once with `MELEE_TEV=0` or `sync`): a draw whose uber pipeline isn't made yet has its
    /// specialized one made on the spot instead.
    pub fn warm(&mut self, keys: &[[u32; 8]]) {
        for k in keys {
            if let Some(mut key) = PipelineKey::unpack(*k) {
                key.early_z &= self.early_z();
                self.tev.ask_uber(key, false);
            }
        }
    }

    /// [`Renderer::warm`] for the shipped list's uber pipelines: a wait for the player's own
    /// ([`Renderer::finish_specialized_within`]) doesn't wait for them.
    pub fn warm_shipped_pipelines(&mut self, keys: &[[u32; 8]]) {
        for k in keys {
            if let Some(mut key) = PipelineKey::unpack(*k) {
                key.early_z &= self.early_z();
                self.tev.ask_uber_shipped(key);
            }
        }
    }

    /// Whether this renderer's draws test depth before their shaders where they can.
    pub(crate) fn early_z(&self) -> bool {
        self.tev.maker.uber_early.is_some()
    }

    /// The pipelines with specialized shaders asked for so far, each what it's made for
    /// ([`Renderer::pipeline_keys`]' words) and then its TEV configuration's, to make again at
    /// the next run's start ([`Renderer::warm_specialized`]).
    pub fn specialized_keys(&self) -> Vec<Vec<u32>> {
        self.tev.keys()
    }

    /// Specialized pipeline keys that failed compilation on this device, formatted identically to
    /// [`Renderer::specialized_keys`], so persisted pipeline lists can prune broken entries.
    pub fn failed_specialized_keys(&self) -> Vec<Vec<u32>> {
        self.tev.failed_keys()
    }

    /// The words of each of [`Renderer::specialized_keys`]' entries, and a mark that changes
    /// with what they hold, for a saved list.
    pub fn specialized_key_format() -> (usize, u32) {
        (8 + tev::UID_WORDS, tev::LIST_MARK)
    }

    /// Makes the pipelines `keys` name, as [`Renderer::specialized_keys`] gave them, on the
    /// shader threads behind any a draw needs (at once with `MELEE_TEV=sync`). An entry that
    /// isn't one this build reads is left out; one made for early z, on a renderer whose draws
    /// can't test depth early (no `SHADER_EARLY_DEPTH_TEST`, or samples), is made without it, as
    /// its draws ask for it there. Returns how many pipelines it asked for that weren't before.
    pub fn warm_specialized(&mut self, keys: &[Vec<u32>]) -> usize {
        self.warm_list(keys, false)
    }

    /// [`Renderer::warm_specialized`] for the shipped list (`data/pipelines`): made after the
    /// saved list's, and kept out of [`Renderer::specialized_keys`] until a draw asks for one.
    pub fn warm_shipped(&mut self, keys: &[Vec<u32>]) -> usize {
        self.warm_list(keys, true)
    }

    fn warm_list(&mut self, keys: &[Vec<u32>], shipped: bool) -> usize {
        let early_z = self.early_z();
        let aniso = self.aniso_enabled();
        let before = self.tev.asked();
        for k in keys {
            let Some((mut key, uid)) = Self::specialized_entry(k) else {
                continue;
            };
            key.early_z &= early_z;
            if shipped {
                self.tev.request_shipped(key, uid, aniso);
            } else {
                self.tev.request(key, uid, aniso, false);
            }
        }
        self.tev.asked() - before
    }

    /// A saved list's entry, if it's one this build reads: what its pipeline is made for and its
    /// TEV configuration.
    fn specialized_entry(k: &[u32]) -> Option<(PipelineKey, tev::Uid)> {
        let (n, _) = Self::specialized_key_format();
        if k.len() != n {
            return None;
        }
        let key = PipelineKey::unpack(k[..8].try_into().unwrap())?;
        Some((key, tev::Uid::from_words(&k[8..])?))
    }

    /// Whether `k` is a saved list's entry this build reads ([`Renderer::warm_specialized`]).
    pub fn reads_specialized_entry(k: &[u32]) -> bool {
        Self::specialized_entry(k).is_some()
    }

    /// Whether `k` is an uber pipeline's key this build reads ([`Renderer::warm`]).
    pub fn reads_pipeline_key(k: &[u32; 8]) -> bool {
        PipelineKey::unpack(*k).is_some()
    }

    /// What the specialized shaders have done.
    pub fn specialized_stats(&self) -> TevStats {
        self.tev.stats()
    }

    /// Takes the specialized pipelines `shared` holds as this renderer asks for them, and puts
    /// those it makes there ([`SharedSpecialized`]; every renderer sharing one is on this
    /// device). Set it before [`Renderer::warm_specialized`], which then takes what's there.
    pub fn share_specialized(&mut self, shared: Option<SharedSpecialized>) {
        self.tev.shared = shared;
    }

    /// Makes this renderer one that draws a scene's first frames ahead of the renderer that
    /// will show them, for the specialized pipelines it makes, which it shares
    /// ([`Renderer::share_specialized`]; the other takes them at its draws). It makes no uber
    /// pipeline (seconds each with a cold driver cache, and a thread held while it's dropped):
    /// every draw is drawn with its specialized pipeline, made on the spot. What it draws is
    /// thrown away.
    pub fn draw_ahead(&mut self) {
        self.tev.ahead = true;
        // Draw-ahead frames are never presented; keep them out of any shared foreground GpuTimer.
        self.timer = None;
    }

    /// Filters textures seen at an angle with `a` from the next draw on.
    pub fn set_anisotropy(&mut self, a: Anisotropy) {
        self.anisotropy.store(a.samples(), Ordering::Relaxed);
    }

    /// Takes anisotropic filtering's setting from `shared` (an [`Anisotropy::samples`]) as each
    /// draw is pushed: the player's, which it changes for every renderer it made.
    pub fn share_anisotropy(&mut self, shared: Arc<AtomicU32>) {
        self.anisotropy = shared;
    }

    /// The anisotropic filtering draws take now.
    pub fn anisotropy(&self) -> Anisotropy {
        Anisotropy::new(self.anisotropy.load(Ordering::Relaxed))
    }

    /// Whether anisotropic filtering is currently on.
    pub(crate) fn aniso_enabled(&self) -> bool {
        !self.anisotropy().is_off()
    }

    /// Waits for every specialized pipeline asked for to be made, and counts the draw calls
    /// with and without them from here: the end of a warm-up.
    pub fn finish_specialized(&mut self) {
        self.tev.finish();
    }

    /// Waits up to `limit` for the saved list's specialized pipelines, returning `(made, of, done)`
    /// where `done` is true if all asked pipelines are finished or the shader workers have exited.
    pub fn finish_specialized_step(&mut self, limit: std::time::Duration) -> (usize, usize, bool) {
        let done = self.tev.finish_within(Some(limit), true);
        let (made, of) = self.tev.made_of();
        (made, of, done)
    }

    /// [`Renderer::finish_specialized`] for the player's own pipelines (not those the shipped
    /// list alone asked for), waiting at most `limit`; returns how many of the player's own
    /// specialized pipelines asked for are made, and how many were asked for. The rest go on
    /// being made in the order asked.
    pub fn finish_specialized_within(&mut self, limit: std::time::Duration) -> (usize, usize) {
        self.tev.finish_within(Some(limit), true);
        self.tev.made_of()
    }

    /// How draws get their specialized shaders from now on.
    pub fn set_tev_mode(&mut self, mode: TevMode) {
        self.tev.mode = mode;
        self.materials.clear();
    }

    /// Holds the lists' pipelines back (those [`Renderer::warm`] and the like asked for) until
    /// what it returns is dropped; the draws' are made meanwhile ([`ListsHeld`]).
    pub fn hold_lists(&mut self) -> ListsHeld {
        self.tev.hold_lists()
    }

    /// [`Renderer::hold_lists`], the lists' first `n` specialized pipelines made meanwhile all
    /// the same, the transforms' hold or not: a power-on's first frames' (the lists are in the
    /// order first asked for, the shipped list in a first run's), made during its boot.
    pub fn hold_lists_after(&mut self, n: usize) -> ListsHeld {
        self.tev.hold_lists_after(n)
    }

    /// Whether the lists' pipelines are held back ([`Renderer::hold_lists`], [`Renderer::make_ahead`]).
    pub fn lists_held(&self) -> bool {
        self.tev.lists_held()
    }

    /// Takes what the shader threads have finished so far without waiting for the rest (tests).
    #[doc(hidden)]
    pub fn collect_specialized(&mut self) {
        self.tev.collect();
    }

    pub(crate) fn uniforms_of(state: &State, levels: [u32; 8], mode: [u32; 4]) -> Uniforms {
        Uniforms::of(state, levels, mode)
    }

    /// The pipeline key for the state's blending and depth.
    #[cfg(test)]
    pub(crate) fn pipeline_key(state: &State) -> PipelineKey {
        PipelineKey::of_state(state)
    }

    /// Whether `at` (`bp[0xF3]`) can fail for any 8-bit alpha value, cached across draws.
    pub(crate) fn alpha_can_fail(&mut self, at: u32) -> bool {
        match self.alpha_test {
            Some((last, fails)) if last == at => fails,
            _ => {
                let fails = !(0..=255).all(|a| alpha_passes(at, a));
                self.alpha_test = Some((at, fails));
                fails
            }
        }
    }

    /// Asks for the draw's uber pipeline: made on the shader threads, the draw waiting for it
    /// only where nothing else can draw it (`MELEE_TEV=0` or `sync`); until it's made, a draw
    /// is drawn with its specialized pipeline, made on the spot if it isn't (`ready`).
    pub(crate) fn pipeline(&mut self, key: PipelineKey) {
        self.tev.ask_uber(key, true);
    }

    /// The draw's specialized shader (`tev::UBER` for none), asked for if it hasn't been.
    pub(crate) fn specialized(&mut self, state: &State, key: PipelineKey, mode: u32) -> u32 {
        if !self.tev.mode.specializes() {
            return tev::UBER;
        }
        self.tev.request(
            key,
            tev::Uid::of(&state.bp, mode),
            self.aniso_enabled(),
            true,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ind_stages_clamps_to_max_ind_stages() {
        let mut bp = [0u32; 256];
        for raw in 0..=7u32 {
            bp[0x00] = raw << 16;
            assert_eq!(ind_stages(&bp), (raw as usize).min(MAX_IND_STAGES));
        }
    }

    #[test]
    fn draw_plan_splits_only_on_early_z_depth_write_and_failing_alpha() {
        let mut s = State::new();
        // Depth test (LessEqual, write enabled), early Z before texturing, alpha test can fail (a > 0).
        s.bp[0x40] = 1 | (3 << 1) | (1 << 4);
        s.bp[0x41] = 1 | (1 << 3) | (4 << 8) | (5 << 5);
        s.bp[0x43] = 1 << 6;
        s.bp[0xF3] = (4 << 16) | (7 << 19); // (a > 0) && true -> fails at a == 0

        let split = DrawPlan::of(&s, false, false, |at| {
            !(0..=255).all(|a| alpha_passes(at, a))
        });
        assert!(split.two_passes);
        assert_eq!(split.passes().len(), 2);
        assert_eq!(split.passes()[0].mode, MODE_DEPTH_ONLY);
        assert_eq!(split.passes()[0].key.blend, None);
        assert!(!split.passes()[0].key.write_color);
        assert!(!split.passes()[0].key.write_alpha);
        assert!(split.passes()[0].key.depth_write);
        assert_eq!(split.passes()[1].mode, MODE_DRAW);
        assert_eq!(split.passes()[1].key.depth_compare, Some(2));
        assert!(!split.passes()[1].key.depth_write);
        assert!(split.passes()[1].key.blend.is_some());

        // NEVER (0) stays single-pass; equality-including compares (2, 3, 6, 7) run depth-only
        // then EQUAL color; strict compares (1, 4, 5) run color with depth_write=false then
        // depth-only so coplanar fragments are rejected while alpha-failed fragments still write
        // depth.
        for cmp in 0..8u32 {
            s.bp[0x40] = 1 | (cmp << 1) | (1 << 4);
            let want_two = cmp != 0;
            let plan = DrawPlan::of(&s, false, false, |_| true);
            assert_eq!(plan.two_passes, want_two, "DrawPlan::of for cmp={cmp}");
            assert_eq!(
                DrawPlan::is_two_pass(&s, |_| true),
                want_two,
                "DrawPlan::is_two_pass for cmp={cmp}"
            );
            if matches!(cmp, 2 | 3 | 6 | 7) {
                assert_eq!(plan.passes()[0].mode, MODE_DEPTH_ONLY);
                assert_eq!(plan.passes()[1].mode, MODE_DRAW);
                assert_eq!(plan.passes()[1].key.depth_compare, Some(2));
                assert!(!plan.passes()[1].key.depth_write);
            } else if matches!(cmp, 1 | 4 | 5) {
                assert_eq!(plan.passes()[0].mode, MODE_DRAW);
                assert_eq!(plan.passes()[0].key.depth_compare, Some(cmp));
                assert!(plan.passes()[0].key.depth_write);
                assert_eq!(plan.passes()[1].mode, MODE_DEPTH_ONLY);
                assert_eq!(plan.passes()[1].key.depth_compare, Some(cmp));
                assert!(plan.passes()[1].key.depth_write);
            }
        }

        // When alpha test always passes, stays single-pass.
        s.bp[0x40] = 1 | (3 << 1) | (1 << 4);
        s.bp[0xF3] = (7 << 16) | (7 << 19);
        let single = DrawPlan::of(&s, false, false, |at| {
            !(0..=255).all(|a| alpha_passes(at, a))
        });
        assert!(!single.two_passes);
        assert_eq!(single.passes().len(), 1);
        assert_eq!(single.passes()[0].mode, MODE_DRAW);
    }

    #[test]
    fn draw_plan_notes_and_opaque_flag() {
        let mut s = State::new();
        s.bp[0x00] = 1 << 16; // indirect texturing
        s.bp[0x41] = (1 << 1) | (1 << 3); // blend off, logic op on, logic op = 0 (!= 3 copy)
        s.bp[0x43] = 2; // EFB format > 1

        let plan = DrawPlan::of(&s, false, true, |_| false);
        let notes: Vec<_> = DrawPlan::unsupported_notes(plan.notes).collect();
        assert_eq!(notes, DrawPlan::NOTES);
        assert_eq!(plan.passes()[0].key.blend, None);
    }

    #[test]
    fn uniforms_render_params_match_efb_mode_word() {
        let mut u = Uniforms::zeroed();
        u.set_render_params(3, 1920, Anisotropy::new(8).word());
        assert_eq!(u.mode[3], efb_mode_word(3, 1920));
        assert_eq!(u.filtering[0], 8);
    }

    #[derive(Clone)]
    struct FakeCache(Arc<Mutex<Vec<u8>>>);

    impl CacheBlob for FakeCache {
        fn blob(&self) -> Option<Vec<u8>> {
            Some(self.0.lock().unwrap().clone())
        }
    }

    #[test]
    fn release_if_idle_retains_dirty_cache_when_lease_runs_during_save() {
        use std::sync::OnceLock;
        use std::sync::atomic::AtomicUsize;

        let saved_blobs: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
        let save_calls = Arc::new(AtomicUsize::new(0));
        let self_ref: Arc<OnceLock<Arc<PipelineCacheInner<FakeCache>>>> = Arc::new(OnceLock::new());

        let saved_blobs_cb = Arc::clone(&saved_blobs);
        let save_calls_cb = Arc::clone(&save_calls);
        let self_ref_cb = Arc::clone(&self_ref);

        let cache = PipelineCacheInner::managed(
            true,
            |data| {
                Some(FakeCache(Arc::new(Mutex::new(
                    data.unwrap_or(b"v1").to_vec(),
                ))))
            },
            || Some(b"v1".to_vec()),
            move |bytes| {
                let n = save_calls_cb.fetch_add(1, Ordering::SeqCst);
                saved_blobs_cb.lock().unwrap().push(bytes.to_vec());
                if n == 0 {
                    // Simulate a render-thread compile acquiring and releasing a `lease_loaded()`
                    // while `release_if_idle` is saving `v1` without holding `state`.
                    let inner = self_ref_cb.get().expect("cache handle");
                    let lease = inner.lease_loaded();
                    let blob = lease.as_ref().expect("cache resident mid-save");
                    *blob.0.lock().unwrap() = b"v2-compiled-mid-save".to_vec();
                    drop(lease);
                }
            },
        );
        self_ref.set(Arc::clone(&cache)).ok().expect("set handle");

        // Initial lease loads and marks the cache dirty.
        {
            let lease = cache.lease();
            assert!(lease.as_ref().is_some());
        }

        // First `release_if_idle` saves `v1`, but a concurrent lease ran and dropped mid-save:
        // the newer `v2` cache must NOT be dropped and must remain dirty + release_pending.
        assert!(
            !cache.release_if_idle(),
            "release_if_idle must abort drop when a lease ran during save"
        );
        assert!(cache.is_loaded(), "cache must stay resident");
        {
            let s = cache.state.lock().unwrap();
            assert!(s.dirty, "cache must remain dirty after mid-save lease");
            assert!(s.release_pending, "release_pending must stay set");
        }
        assert_eq!(save_calls.load(Ordering::SeqCst), 1);

        // Next `release_if_pending` saves `v2` cleanly with no concurrent lease and drops it.
        assert!(cache.release_if_pending());
        assert!(!cache.is_loaded());
        assert_eq!(save_calls.load(Ordering::SeqCst), 2);
        let blobs = saved_blobs.lock().unwrap();
        assert_eq!(blobs[0], b"v1");
        assert_eq!(blobs[1], b"v2-compiled-mid-save");
    }

    #[test]
    fn held_lease_blocks_idle_release_and_flush_never_drops_active_or_advancing_cache() {
        use std::sync::OnceLock;
        use std::sync::atomic::AtomicUsize;

        // Part A: a held `lease()` prevents `release_if_idle()` from dropping the cache until
        // the lease drops, and `flush_and_release()` also refuses to drop while a lease is held.
        let saved: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
        let saved_cb = Arc::clone(&saved);
        let cache = PipelineCacheInner::managed(
            true,
            |data| {
                Some(FakeCache(Arc::new(Mutex::new(
                    data.unwrap_or(b"init").to_vec(),
                ))))
            },
            || Some(b"init".to_vec()),
            move |bytes| {
                saved_cb.lock().unwrap().push(bytes.to_vec());
            },
        );
        {
            let lease = cache.lease();
            assert!(lease.as_ref().is_some());
            assert!(
                !cache.release_if_idle(),
                "held lease must block release_if_idle"
            );
            assert!(cache.is_loaded());

            // Simulate blit/post compile finishing after an intervening flush attempt.
            cache.flush_and_release();
            assert!(
                cache.is_loaded(),
                "flush_and_release must not drop the cache while a lease is active"
            );
            {
                let s = cache.state.lock().unwrap();
                assert!(s.dirty);
                assert!(s.release_pending);
            }
            *lease.as_ref().unwrap().0.lock().unwrap() = b"with-blit-pipeline".to_vec();
        }
        // Once the lease drops, `release_if_pending` saves the updated blob and drops the cache.
        assert!(cache.release_if_pending());
        assert!(!cache.is_loaded());
        assert_eq!(
            saved.lock().unwrap().last().map(Vec::as_slice),
            Some(&b"with-blit-pipeline"[..])
        );

        // Part B: if `lease_gen` keeps advancing through all 3 retry attempts inside
        // `flush_and_release`, the cache must remain resident and dirty rather than discarding
        // newly compiled pipeline data.
        let saved2: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
        let save_calls = Arc::new(AtomicUsize::new(0));
        let self_ref: Arc<OnceLock<Arc<PipelineCacheInner<FakeCache>>>> = Arc::new(OnceLock::new());
        let saved2_cb = Arc::clone(&saved2);
        let save_calls_cb = Arc::clone(&save_calls);
        let self_ref_cb = Arc::clone(&self_ref);
        let cache2 = PipelineCacheInner::managed(
            true,
            |data| {
                Some(FakeCache(Arc::new(Mutex::new(
                    data.unwrap_or(b"r0").to_vec(),
                ))))
            },
            || Some(b"r0".to_vec()),
            move |bytes| {
                let n = save_calls_cb.fetch_add(1, Ordering::SeqCst);
                saved2_cb.lock().unwrap().push(bytes.to_vec());
                if n < 3 {
                    // Advance `lease_gen` on every one of the 3 flush attempts.
                    let inner = self_ref_cb.get().expect("cache handle");
                    let l = inner.lease_loaded();
                    *l.as_ref().unwrap().0.lock().unwrap() = format!("r{}", n + 1).into_bytes();
                }
            },
        );
        self_ref.set(Arc::clone(&cache2)).ok().expect("set handle");
        {
            let _initial = cache2.lease();
        }

        cache2.flush_and_release();
        assert_eq!(save_calls.load(Ordering::SeqCst), 3);
        assert!(
            cache2.is_loaded(),
            "flush_and_release must retain the cache when lease_gen advanced on the final retry"
        );
        {
            let s = cache2.state.lock().unwrap();
            assert!(s.dirty);
            assert!(s.release_pending);
        }

        // Once leases quiesce, a subsequent flush saves the final `r3` blob and releases cleanly.
        cache2.flush_and_release();
        assert!(!cache2.is_loaded());
        assert_eq!(
            saved2.lock().unwrap().last().map(Vec::as_slice),
            Some(&b"r3"[..])
        );
    }
}
