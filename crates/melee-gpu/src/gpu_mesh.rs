// SPDX-License-Identifier: GPL-3.0-or-later

//! The fast renderer's transforms on the GPU (docs/fast-renderer.md, F3): a mesh's vertices and
//! its elements' indices kept on the GPU from frame to frame, and each draw of it a record (its
//! mesh, its matrix indices, the normals the draws before left) and the draw's XF state, which
//! a compute pass (xform.wgsl) runs through the transform unit into the vertices the draw's
//! vertex shader reads (gx.wgsl's `vs_mesh`). Lines and points become quads there.
//!
//! The XF state goes up in four sections (the position, texture and normal matrices; the
//! post-transform matrices; the lights; the registers), each sent once a flush however many
//! draws in a row share it. The meshes' places in the GPU's pools stay while a frame is drawn:
//! a pool grows by copying itself on the GPU, and closes its gaps only between frames.

use std::ops::Range;
use std::sync::Arc;

use rustc_hash::FxHashMap;

use melee_gx::vertex::{self, NormalCache};
use melee_gx::{State, xform};

use crate::bits;
use crate::mesh::{Kind, Mesh};
use crate::submit::Ordered;

/// A draw's record, in words (xform.wgsl's `REC` and `R_`).
const REC: usize = 40;
const R_IN: usize = 0;
const R_TRI: usize = 1;
const R_STRIDE: usize = 2;
const R_FORMAT: usize = 3;
const R_VCD: usize = 4;
const R_DEFAULTS: usize = 5;
const R_OUT: usize = 8;
const R_TEXGENS: usize = 9;
const R_XF: usize = 10;
const R_OFF: usize = 14;
const R_NORMALS: usize = 16;
const R_SIZES: usize = 25;
const R_SCALES: usize = 26;
const R_LP: usize = 34;
const R_LP_COUNT: usize = 35;

/// Items (vertices, or lines' and points' quads) a workgroup transforms.
const GROUP: u32 = 64;

/// A multiple of every vertex's words (6 + 3n for n texture coordinates up to 8).
const WORDS_LCM: u64 = 7560;

/// Marks an index copy of a draw's own indices (`Batch::copy_cpu`).
const CPU: u32 = 1 << 31;

/// The XF state's sections: the ranges of XF memory each holds, read from the record's offsets.
/// Position and texture matrices (to 0x110: matrix index 63's last row), with the normal
/// matrices (to 0x468: index 31's) after them; the post-transform matrices (to 0x610); the
/// lights; and the registers.
const MATRICES: [Range<usize>; 2] = [0x000..0x110, 0x400..0x468];
const POST: Range<usize> = 0x500..0x610;
const LIGHTS: Range<usize> = 0x600..0x680;
const REGS: Range<usize> = 0x1000..0x1058;

/// Worst-case XF words appended by a single `Batch::record` call across all 4 XF sections.
const MAX_XF_WORDS: usize = (MATRICES[0].end - MATRICES[0].start)
    + (MATRICES[1].end - MATRICES[1].start)
    + (POST.end - POST.start)
    + (LIGHTS.end - LIGHTS.start)
    + (REGS.end - REGS.start);

/// Words in one GPU buffer, each region kept at its place while the buffer grows.
pub(crate) struct Pool {
    pub(crate) buffer: wgpu::Buffer,
    usage: wgpu::BufferUsages,
    label: &'static str,
    /// Words given out.
    used: u64,
}

impl Pool {
    const MIN_BYTES: u64 = 1 << 20;

    pub(crate) fn max_bytes(device: &wgpu::Device) -> u64 {
        let limits = device.limits();
        limits
            .max_buffer_size
            .min(limits.max_storage_buffer_binding_size)
            & !3
    }

    fn new(device: &wgpu::Device, label: &'static str, usage: wgpu::BufferUsages) -> Pool {
        Self::with_capacity(device, label, usage, 0)
    }

    fn with_capacity(
        device: &wgpu::Device,
        label: &'static str,
        usage: wgpu::BufferUsages,
        min_words: u64,
    ) -> Pool {
        let usage = usage | wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC;
        let max_size = Self::max_bytes(device);
        let need = min_words
            .saturating_mul(4)
            .max(Self::MIN_BYTES.min(max_size))
            .min(max_size);
        let rounded = need.checked_next_power_of_two().unwrap_or(max_size);
        let size = rounded.min(max_size);
        Pool {
            buffer: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage,
                mapped_at_creation: false,
            }),
            usage,
            label,
            used: 0,
        }
    }

    /// Whether `words` more can fit within the device's storage buffer limit without exceeding
    /// `max_buffer_size` or `max_storage_buffer_binding_size`.
    fn can_fit(&self, device: &wgpu::Device, words: u64) -> bool {
        self.used
            .checked_add(words)
            .and_then(|total| total.checked_mul(4))
            .is_some_and(|need| need <= Self::max_bytes(device))
    }

    /// Room for `words` more: their first word's place, the buffer grown (its words copied on
    /// the GPU, after the writes already queued) if they don't fit, or `None` if growing would
    /// exceed the device's storage buffer limit.
    fn alloc(&mut self, device: &wgpu::Device, queue: &Ordered, words: u64) -> Option<u64> {
        let at = self.used;
        let need = at.checked_add(words)?.checked_mul(4)?;
        if need > self.buffer.size() {
            let max_size = Self::max_bytes(device);
            if need > max_size {
                return None;
            }
            let rounded = need.checked_next_power_of_two().unwrap_or(max_size);
            let alloc = rounded.min(max_size);
            let made = std::time::Instant::now();
            let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(self.label),
                size: alloc,
                usage: self.usage,
                mapped_at_creation: false,
            });
            if at > 0 {
                let mut encoder = device.create_command_encoder(&Default::default());
                encoder.copy_buffer_to_buffer(&self.buffer, 0, &buffer, 0, at * 4);
                queue.submit(encoder);
            }
            self.buffer = buffer;
            crate::made::add(crate::made::What::Pool, made);
        }
        self.used += words;
        Some(at)
    }
}

/// A mesh on the GPU.
struct Resident {
    mesh: Arc<Mesh>,
    /// Its vertices' first word in the arena, `stride` words each, then its lines' and points'
    /// elements, two words each (a point's second is all ones).
    data: u32,
    stride: u32,
    /// Vertices transformed as vertices: all of them where it has triangles, else none.
    tri: u32,
    lp_count: u32,
    /// Each run's indices in the index pool: triangles name their vertices, lines' and points'
    /// quads the four vertices after them (`tri + 4e` on) each element makes.
    runs: Vec<(Kind, Range<u32>)>,
    /// Unmerged per-primitive index ranges in the index pool (non-empty only when `runs` merged
    /// adjacent primitives of the same kind, for two-pass early-Z draws).
    prim_runs: Vec<(Kind, Range<u32>)>,
    /// Starting word offset of this mesh's contiguous index slice in the index pool.
    index_first: u32,
    /// Words it takes in the arena and the index pool.
    words: u64,
    indices: u64,
    used: u64,
}

impl Resident {
    /// Exact arena word count and index word count [`Resident::encode`] produces for `mesh`,
    /// computed in O(runs) without allocating so pool-limit checks reject early.
    fn encoded_lens(mesh: &Mesh) -> (u64, u64) {
        let (nc, tc) = (mesh.normal_count, mesh.tex_count);
        let carries = !mesh.matrices.is_empty();
        let stride = 5 + 3 * nc + 2 * tc + if carries { 3 } else { 0 };
        let mut lp_count = 0u64;
        let mut indices_len = 0u64;
        for (kind, run) in mesh.runs_for(true) {
            let els = (run.end - run.start) as u64;
            match kind {
                Kind::Triangles => indices_len += els,
                Kind::Lines | Kind::Points => {
                    let count = els / kind.per() as u64;
                    lp_count += count;
                    indices_len += count * 6;
                }
            }
        }
        let words_len = (mesh.len() as u64)
            .saturating_mul(stride as u64)
            .saturating_add(lp_count.saturating_mul(2));
        (words_len, indices_len)
    }

    /// Its vertices' words and its indices.
    #[allow(clippy::type_complexity)]
    fn encode(
        mesh: &Mesh,
    ) -> (
        u32,
        u32,
        u32,
        Vec<u32>,
        Vec<u32>,
        Vec<(Kind, Range<u32>)>,
        Vec<(Kind, Range<u32>)>,
    ) {
        let (nc, tc) = (mesh.normal_count, mesh.tex_count);
        let carries = !mesh.matrices.is_empty();
        let stride = 5 + 3 * nc + 2 * tc + if carries { 3 } else { 0 };
        let triangles = mesh.runs.iter().any(|r| r.0 == Kind::Triangles);
        let mut words = Vec::with_capacity(mesh.len() * stride);
        for v in 0..mesh.len() {
            words.extend(mesh.positions[v].map(f32::to_bits));
            for n in &mesh.normals[v * nc..(v + 1) * nc] {
                words.extend(n.map(f32::to_bits));
            }
            words.extend(mesh.colors[v].map(u32::from_le_bytes));
            for t in &mesh.tex[v * tc..(v + 1) * tc] {
                words.extend(t.map(f32::to_bits));
            }
            if let Some(m) = mesh.matrices.get(v) {
                words.extend([
                    u32::from_le_bytes([m[0], m[1], m[2], m[3]]),
                    u32::from_le_bytes([m[4], m[5], m[6], m[7]]),
                    u32::from(m[8]),
                ]);
            }
        }
        let tri = if triangles { mesh.len() as u32 } else { 0 };
        let mut indices = Vec::new();
        let mut runs: Vec<(Kind, Range<u32>)> = Vec::new();
        let mut prim_runs: Vec<(Kind, Range<u32>)> = Vec::new();
        let mut e = 0u32;
        for (kind, run) in mesh.runs_for(true) {
            let start = indices.len() as u32;
            let els = &mesh.elements[run.start as usize..run.end as usize];
            match kind {
                Kind::Triangles => indices.extend_from_slice(els),
                Kind::Lines | Kind::Points => {
                    for el in els.chunks_exact(kind.per()) {
                        let (a, b) = match el {
                            [a, b] => (*a, *b),
                            _ => (el[0], u32::MAX),
                        };
                        words.extend([a, b]);
                        let base = tri + 4 * e;
                        // Lines' (b1, b0, a0, a1) and points' (ll, ul, lr, ur), as `line` and
                        // `point` order their quads' triangles.
                        let order = if *kind == Kind::Lines {
                            [0, 1, 2, 2, 3, 0]
                        } else {
                            [0, 1, 2, 3, 2, 1]
                        };
                        indices.extend(order.map(|k| base + k));
                        e += 1;
                    }
                }
            }
            let end = indices.len() as u32;
            prim_runs.push((*kind, start..end));
            match runs.last_mut() {
                Some((k, r)) if *k == *kind && r.end == start => r.end = end,
                _ => runs.push((*kind, start..end)),
            }
        }
        if prim_runs.len() == runs.len() {
            prim_runs.clear();
        }
        (stride as u32, tri, e, words, indices, runs, prim_runs)
    }
}

/// One flush's draws: their records, the XF sections they read, and the compute pass's work.
struct Batch {
    records: Vec<u32>,
    xf: Vec<u32>,
    /// Header at `[0]`, then each workgroup's record and first item.
    work: Vec<[u32; 2]>,
    /// The last of each section sent, by its place in `xf`.
    last: [Option<(u32, u32)>; 4],
    /// The output's words so far.
    out_words: u64,
    /// Header at `[0]`, then the draws' indices copied from the index pool into the flush's, each
    /// workgroup's: from, to, how many (at most `GROUP`) and the draw's first output vertex, added
    /// to each.
    copies: Vec<[u32; 4]>,
    /// The flush's indices so far.
    indices: u32,
}

impl Default for Batch {
    fn default() -> Self {
        Self {
            records: Vec::new(),
            xf: Vec::new(),
            work: vec![[0; 2]],
            last: [None; 4],
            out_words: 0,
            copies: vec![[0; 4]],
            indices: 0,
        }
    }
}

impl Batch {
    fn clear(&mut self) {
        self.records.clear();
        self.xf.clear();
        self.work.truncate(1);
        self.work[0] = [0; 2];
        self.last = [None; 4];
        self.out_words = 0;
        self.copies.truncate(1);
        self.copies[0] = [0; 4];
        self.indices = 0;
    }

    /// Copies a draw's own indices `from` (in the flush's, after the meshes'), naming its
    /// vertices of `stride` words from where the draws' own words start, into the flush's run:
    /// where they are there.
    fn copy_cpu(&mut self, from: Range<u32>, stride: u32) -> Range<u32> {
        let at = self.indices;
        let n = from.end - from.start;
        for k in (0..n).step_by(GROUP as usize) {
            self.copies
                .push([from.start + k, at + k, (n - k).min(GROUP) | CPU, stride]);
        }
        self.indices += n;
        at..at + n
    }

    /// Copies the pool's indices `from` into the flush's, each plus `base`: where they are there.
    fn copy(&mut self, from: Range<u32>, base: u32) -> Range<u32> {
        let at = self.indices;
        let n = from.end - from.start;
        for k in (0..n).step_by(GROUP as usize) {
            self.copies
                .push([from.start + k, at + k, (n - k).min(GROUP), base]);
        }
        self.indices += n;
        at..at + n
    }

    /// Section `k` made of XF memory's `ranges`: where it is in `xf`, sent unless the last one
    /// sent is the same.
    fn section(&mut self, k: usize, xf: &[u32], ranges: &[Range<usize>]) -> u32 {
        let len: usize = ranges.iter().map(|r| r.len()).sum();
        if let Some((at, n)) = self.last[k]
            && n as usize == len
        {
            let mut from = at as usize;
            let same = ranges.iter().all(|r| {
                let s = self.xf[from..from + r.len()] == xf[r.clone()];
                from += r.len();
                s
            });
            if same {
                return at;
            }
        }
        let at = self.xf.len() as u32;
        for r in ranges {
            self.xf.extend_from_slice(&xf[r.clone()]);
        }
        self.last[k] = Some((at, len as u32));
        at
    }

    /// Adds a draw of `res` with `state`, the draws before having left `normals`, its words
    /// from vertex `out` of the output (or, `clips`, its vertices' clip-space positions there).
    #[allow(clippy::too_many_arguments)]
    fn record(
        &mut self,
        state: &State,
        res: &Resident,
        normals: &NormalCache,
        off: (f32, f32),
        texgens: u32,
        out: u32,
        clips: bool,
    ) {
        let xf = &state.xf;
        let mesh = &res.mesh;
        let mut r = [0u32; REC];
        let (tri, lp) = if clips {
            (mesh.len() as u32, 0)
        } else {
            (res.tri, res.lp_count)
        };
        r[R_IN] = res.data;
        r[R_TRI] = tri;
        r[R_STRIDE] = res.stride;
        r[R_FORMAT] = mesh.normal_count as u32
            | (mesh.tex_count as u32) << 2
            | u32::from(!mesh.matrices.is_empty()) << 6
            | u32::from(clips) << 7;
        r[R_VCD] = mesh.vcd;
        let (p, t) = vertex::default_indices([xf[xform::MATINDEX_A], xf[xform::MATINDEX_A + 1]]);
        r[R_DEFAULTS] = u32::from_le_bytes([p, t[0], t[1], t[2]]);
        r[R_DEFAULTS + 1] = u32::from_le_bytes([t[3], t[4], t[5], t[6]]);
        r[R_DEFAULTS + 2] = u32::from(t[7]);
        r[R_OUT] = out;
        r[R_TEXGENS] = texgens;
        r[R_XF] = self.section(0, xf, &MATRICES);
        r[R_XF + 1] = if xf[xform::DUAL_TEX] & 1 != 0 {
            self.section(1, xf, std::slice::from_ref(&POST))
        } else {
            0
        };
        r[R_XF + 2] = self.section(2, xf, std::slice::from_ref(&LIGHTS));
        r[R_XF + 3] = self.section(3, xf, std::slice::from_ref(&REGS));
        r[R_OFF] = off.0.to_bits();
        r[R_OFF + 1] = off.1.to_bits();
        for (w, v) in r[R_NORMALS..R_NORMALS + 9]
            .iter_mut()
            .zip(normals.as_flattened())
        {
            *w = v.to_bits();
        }
        r[R_SIZES] = state.bp[0x22];
        for n in 0..8 {
            let s = state.bp[xform::SU_SSIZE + 2 * n] & 0xFFFF;
            let t = state.bp[xform::SU_SSIZE + 2 * n + 1] & 0xFFFF;
            r[R_SCALES + n] = s | t << 16;
        }
        r[R_LP] = res.data + res.stride * mesh.len() as u32;
        r[R_LP_COUNT] = lp;
        let index = (self.records.len() / REC) as u32;
        self.records.extend_from_slice(&r);
        for first in (0..tri + lp).step_by(GROUP as usize) {
            self.work.push([index, first]);
        }
    }
}

/// The meshes on the GPU, the transforms' pipeline and a flush's draws.
pub(crate) struct GpuMeshes {
    pipeline: wgpu::ComputePipeline,
    layout: wgpu::BindGroupLayout,
    /// Copies the draws' indices into the flush's (`cs_indices`).
    copier: wgpu::ComputePipeline,
    copier_layout: wgpu::BindGroupLayout,
    arena: Pool,
    /// The elements' indices, which the draws are drawn with.
    pub(crate) index: Pool,
    /// By the mesh's address, while it holds the mesh.
    resident: FxHashMap<usize, Resident>,
    /// Words of the pools no mesh holds any more.
    dead: (u64, u64),
    /// Frame on which a forced dead-mesh compaction still could not fit a non-resident mesh;
    /// skips redundant mid-frame flush/retry thrashing for remaining draws in the same frame.
    compact_exhausted_frame: Option<u64>,
    batch: Batch,
    records: Option<wgpu::Buffer>,
    xf: Option<wgpu::Buffer>,
    work: Option<wgpu::Buffer>,
    out: Option<wgpu::Buffer>,
    copies: Option<wgpu::Buffer>,
    /// The flush's indices, which its mesh draws are drawn with.
    pub(crate) indices: Option<wgpu::Buffer>,
    /// The transforms' and the index copies' bind groups, with the buffers they bind.
    group: Option<([wgpu::Buffer; 5], wgpu::BindGroup)>,
    copy_group: Option<([wgpu::Buffer; 3], wgpu::BindGroup)>,
    /// The output, as the draws' vertex shader reads it (group 2).
    pub(crate) out_group: Option<wgpu::BindGroup>,
    /// Meshes uploaded, and words of the XF state sent, since asked (for the profile).
    pub(crate) uploaded: u64,
}

/// A buffer of at least `size` bytes in `slot`, made again (twice as large) if it's smaller;
/// whether it was.
fn ensure(
    slot: &mut Option<wgpu::Buffer>,
    device: &wgpu::Device,
    label: &'static str,
    usage: wgpu::BufferUsages,
    size: u64,
) -> bool {
    let size = size.max(16);
    if slot.as_ref().is_some_and(|b| b.size() >= size) {
        return false;
    }
    let limits = device.limits();
    let max_binding = limits
        .max_buffer_size
        .min(limits.max_storage_buffer_binding_size)
        & !3;
    let rounded = size.checked_next_power_of_two().unwrap_or(max_binding);
    let alloc = if size <= max_binding {
        rounded.min(max_binding)
    } else {
        rounded
    };
    let made = std::time::Instant::now();
    *slot = Some(device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: alloc,
        usage,
        mapped_at_creation: false,
    }));
    crate::made::add(crate::made::What::Buffer, made);
    true
}

fn storage(read_only: bool, binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

/// Reason [`GpuMeshes::draw`] could not append a draw to the current batch without exceeding
/// device storage buffer limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DrawReject {
    /// Uploading a non-resident mesh would exceed the resident arena or index pool limit.
    PoolLimit,
    /// Appending this draw's transformed vertices or indices would exceed the per-flush output or
    /// index buffer limit.
    BatchLimit,
}

impl GpuMeshes {
    /// Whether forced pool compaction already failed to make room during `frame`.
    pub(crate) fn compact_exhausted(&self, frame: u64) -> bool {
        self.compact_exhausted_frame == Some(frame)
    }

    /// Whether appending `cpu_words` and `cpu_indices` on the CPU side would keep the current
    /// flush's combined vertex and index buffers within device storage buffer limits.
    pub(crate) fn can_append_cpu(
        &self,
        device: &wgpu::Device,
        cpu_words: usize,
        cpu_indices: usize,
        added_copy_indices: usize,
    ) -> bool {
        let max_bytes = Pool::max_bytes(device);
        let words_at = self.batch.out_words.next_multiple_of(WORDS_LCM);
        let out_ok = words_at
            .checked_add(cpu_words as u64)
            .and_then(|w| w.checked_mul(4))
            .is_some_and(|b| b <= max_bytes);
        let idx_ok = u64::from(self.batch.indices)
            .checked_add(added_copy_indices as u64)
            .and_then(|i| i.checked_add(cpu_indices as u64))
            .and_then(|i| i.checked_mul(4))
            .is_some_and(|b| b <= max_bytes);
        let added_copy_groups = added_copy_indices.div_ceil(GROUP as usize) as u64;
        let copies_ok = (self.batch.copies.len() as u64)
            .checked_add(added_copy_groups)
            .and_then(|c| c.checked_mul(16))
            .is_some_and(|b| b <= max_bytes);
        out_ok && idx_ok && copies_ok
    }
    /// The transforms' pipelines, through the driver's pipeline cache where there is one (on the
    /// worker's NVIDIA driver they took 3 s with nothing cached).
    pub(crate) fn new(
        device: &wgpu::Device,
        checks: wgpu::ShaderRuntimeChecks,
        cache: Option<&wgpu::PipelineCache>,
    ) -> GpuMeshes {
        // SAFETY: every loop in xform.wgsl is bounded by a constant.
        let module = unsafe {
            device.create_shader_module_trusted(
                wgpu::ShaderModuleDescriptor {
                    label: Some("xform"),
                    source: wgpu::ShaderSource::Wgsl(include_str!("xform.wgsl").into()),
                },
                checks,
            )
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("xform"),
            entries: &[
                storage(true, 0),
                storage(true, 1),
                storage(true, 2),
                storage(true, 3),
                storage(false, 4),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("xform"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("xform"),
            layout: Some(&pipeline_layout),
            module: &module,
            entry_point: Some("cs_main"),
            compilation_options: Default::default(),
            cache,
        });
        let copier_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("mesh indices"),
            entries: &[storage(true, 5), storage(true, 6), storage(false, 7)],
        });
        let copier = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("mesh indices"),
            layout: Some(
                &device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("mesh indices"),
                    bind_group_layouts: &[Some(&copier_layout)],
                    immediate_size: 0,
                }),
            ),
            module: &module,
            entry_point: Some("cs_indices"),
            compilation_options: Default::default(),
            cache,
        });
        GpuMeshes {
            pipeline,
            layout,
            copier,
            copier_layout,
            arena: Pool::new(device, "mesh vertices", wgpu::BufferUsages::STORAGE),
            index: Pool::new(device, "mesh indices", wgpu::BufferUsages::STORAGE),
            resident: FxHashMap::default(),
            dead: (0, 0),
            compact_exhausted_frame: None,
            batch: Batch::default(),
            records: None,
            xf: None,
            work: None,
            out: None,
            copies: None,
            indices: None,
            out_group: None,
            group: None,
            copy_group: None,
            uploaded: 0,
        }
    }

    /// Transforms of their own (no mesh on the GPU yet) with these' pipelines, for another
    /// renderer on `device`: the pipelines are what they're made from, and making them again
    /// takes a cold driver seconds.
    pub(crate) fn alongside(&self, device: &wgpu::Device) -> GpuMeshes {
        GpuMeshes {
            pipeline: self.pipeline.clone(),
            layout: self.layout.clone(),
            copier: self.copier.clone(),
            copier_layout: self.copier_layout.clone(),
            arena: Pool::new(device, "mesh vertices", wgpu::BufferUsages::STORAGE),
            index: Pool::new(device, "mesh indices", wgpu::BufferUsages::STORAGE),
            resident: FxHashMap::default(),
            dead: (0, 0),
            compact_exhausted_frame: None,
            batch: Batch::default(),
            records: None,
            xf: None,
            work: None,
            out: None,
            copies: None,
            indices: None,
            out_group: None,
            group: None,
            copy_group: None,
            uploaded: 0,
        }
    }

    /// Whether `other` has these' pipelines (tests).
    #[cfg(test)]
    pub(crate) fn same_pipelines(&self, other: &GpuMeshes) -> bool {
        self.pipeline == other.pipeline && self.copier == other.copier
    }

    /// How many meshes are on the GPU.
    #[cfg(test)]
    pub(crate) fn resident_count(&self) -> usize {
        self.resident.len()
    }

    /// Whether any cached compute bind group currently holds references to the pool buffers.
    #[cfg(test)]
    pub(crate) fn has_cached_groups(&self) -> bool {
        self.group.is_some() || self.copy_group.is_some()
    }

    /// The mesh on the GPU, uploaded if it isn't; marked used in `frame`. Returns `None` if
    /// uploading it would exceed the device's storage buffer limit even after compacting any dead
    /// slices (when no in-flight flush batch references current offsets).
    fn try_resident(
        &mut self,
        device: &wgpu::Device,
        queue: &Ordered,
        mesh: &Arc<Mesh>,
        frame: u64,
    ) -> Option<&Resident> {
        let key = Arc::as_ptr(mesh) as usize;
        if self.resident.contains_key(&key) {
            let res = self.resident.get_mut(&key)?;
            res.used = frame;
            return Some(res);
        }
        let (words_len, indices_len) = Resident::encoded_lens(mesh);
        if !self.arena.can_fit(device, words_len) || !self.index.can_fit(device, indices_len) {
            if self.compact_exhausted_frame == Some(frame) {
                return None;
            }
            if self.batch.records.is_empty() && self.batch.copies.len() <= 1 {
                self.compact_dead(device, queue, true);
                if !self.arena.can_fit(device, words_len)
                    || !self.index.can_fit(device, indices_len)
                {
                    self.compact_exhausted_frame = Some(frame);
                    return None;
                }
            } else {
                return None;
            }
        }
        let made = std::time::Instant::now();
        let (stride, tri, lp_count, words, indices, mut runs, mut prim_runs) =
            Resident::encode(mesh);
        debug_assert_eq!(words.len() as u64, words_len);
        debug_assert_eq!(indices.len() as u64, indices_len);
        let data = self.arena.alloc(device, queue, words_len)?;
        if !words.is_empty() {
            queue.write_buffer(&self.arena.buffer, data * 4, bytemuck::cast_slice(&words));
        }
        let first = self.index.alloc(device, queue, indices_len)?;
        if !indices.is_empty() {
            queue.write_buffer(
                &self.index.buffer,
                first * 4,
                bytemuck::cast_slice(&indices),
            );
        }
        let first_u32 = first as u32;
        for (_, r) in &mut runs {
            *r = r.start + first_u32..r.end + first_u32;
        }
        for (_, r) in &mut prim_runs {
            *r = r.start + first_u32..r.end + first_u32;
        }
        self.uploaded += 1;
        crate::made::add(crate::made::What::Upload, made);
        let res = self.resident.entry(key).or_insert(Resident {
            mesh: mesh.clone(),
            data: data as u32,
            stride,
            tri,
            lp_count,
            runs,
            prim_runs,
            index_first: first_u32,
            words: words_len,
            indices: indices_len,
            used: frame,
        });
        res.used = frame;
        Some(res)
    }

    /// Adds a draw of `mesh` with `state` (the draws before having left `normals`, its scissor's
    /// offset `off`, `texgens` texture coordinates) to the flush; puts its runs' indices in the
    /// flush's (`indices`) in `runs`, the triangles' unless `triangles` is false. When
    /// `per_primitive` is true (two-pass early-Z draws), preserves original FIFO primitive
    /// boundaries. They name its vertices' words, which come out from the vertex this returns, or
    /// `None` when the mesh cannot fit in the GPU pools without exceeding device buffer limits.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw(
        &mut self,
        device: &wgpu::Device,
        queue: &Ordered,
        state: &State,
        mesh: &Arc<Mesh>,
        normals: &NormalCache,
        off: (f32, f32),
        texgens: u32,
        frame: u64,
        triangles: bool,
        per_primitive: bool,
        cpu_words: usize,
        cpu_indices: usize,
        runs: &mut Vec<(Kind, Range<u32>)>,
    ) -> Result<u32, DrawReject> {
        let stride = u64::from(6 + 3 * texgens);
        let first = self.batch.out_words.div_ceil(stride);
        if self.try_resident(device, queue, mesh, frame).is_none() {
            return Err(DrawReject::PoolLimit);
        }
        let res = &self.resident[&(Arc::as_ptr(mesh) as usize)];
        let count = u64::from(res.tri + 4 * res.lp_count);
        let src_runs = if per_primitive && !res.prim_runs.is_empty() {
            &res.prim_runs
        } else {
            &res.runs
        };
        let mut added_indices = 0u64;
        let mut added_copy_groups = 0u64;
        for (kind, r) in src_runs {
            if triangles || *kind != Kind::Triangles {
                let n = u64::from(r.end - r.start);
                added_indices = added_indices.saturating_add(n);
                added_copy_groups = added_copy_groups.saturating_add(n.div_ceil(u64::from(GROUP)));
            }
        }
        let max_bytes = Pool::max_bytes(device);
        let new_out_words = first.saturating_add(count).saturating_mul(stride);
        let projected_out = new_out_words
            .next_multiple_of(WORDS_LCM)
            .checked_add(cpu_words as u64)
            .and_then(|w| w.checked_mul(4));
        let projected_idx = u64::from(self.batch.indices)
            .checked_add(added_indices)
            .and_then(|i| i.checked_add(cpu_indices as u64))
            .and_then(|i| i.checked_mul(4));
        let projected_records = (self.batch.records.len() as u64)
            .checked_add(REC as u64)
            .and_then(|w| w.checked_mul(4));
        let projected_xf = (self.batch.xf.len() as u64)
            .checked_add(MAX_XF_WORDS as u64)
            .and_then(|w| w.checked_mul(4));
        let added_work = u64::from(res.tri.saturating_add(res.lp_count)).div_ceil(u64::from(GROUP));
        let projected_work = (self.batch.work.len() as u64)
            .checked_add(added_work)
            .and_then(|w| w.checked_mul(8));
        let projected_copies = (self.batch.copies.len() as u64)
            .checked_add(added_copy_groups)
            .and_then(|c| c.checked_mul(16));
        if projected_out.is_none_or(|b| b > max_bytes)
            || projected_idx.is_none_or(|b| b > max_bytes)
            || projected_records.is_none_or(|b| b > max_bytes)
            || projected_xf.is_none_or(|b| b > max_bytes)
            || projected_work.is_none_or(|b| b > max_bytes)
            || projected_copies.is_none_or(|b| b > max_bytes)
        {
            return Err(DrawReject::BatchLimit);
        }
        let batch = &mut self.batch;
        runs.clear();
        for (kind, r) in src_runs {
            if triangles || *kind != Kind::Triangles {
                runs.push((*kind, batch.copy(r.clone(), first as u32)));
            }
        }
        batch.record(state, res, normals, off, texgens, first as u32, false);
        batch.out_words = new_out_words;
        Ok(first as u32)
    }

    /// Runs the flush's transforms in `encoder`, before its draws: their records, XF state and
    /// work uploaded, the output made large enough. The flush's other draws' words (`words`) and
    /// indices (`indices`, which name their words) go in the same buffers after the meshes',
    /// so every draw of the flush is drawn from one vertex buffer (`out_group`) and one index
    /// buffer (`indices`), with no switching between them: returns where they start, the
    /// meshes' output words and indices.
    pub(crate) fn flush(
        &mut self,
        device: &wgpu::Device,
        queue: &Ordered,
        vertex_layout: &wgpu::BindGroupLayout,
        encoder: &mut wgpu::CommandEncoder,
        words: &mut Vec<u32>,
        indices: &mut Vec<u32>,
    ) -> (u32, u32) {
        let storage = wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST;
        let b = &mut self.batch;
        // The other draws' words after the meshes', at a multiple of every vertex's size (6 to 30
        // words, by its texture coordinates), so their indices can name vertices too.
        let words_at = b.out_words.next_multiple_of(WORDS_LCM);
        let mesh_indices = b.indices;
        if ensure(
            &mut self.out,
            device,
            "mesh vertices out",
            storage | wgpu::BufferUsages::COPY_SRC,
            (words_at + words.len() as u64) * 4,
        ) || self.out_group.is_none()
        {
            self.out_group = Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("mesh vertices out"),
                layout: vertex_layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.out.as_ref().expect("the output").as_entire_binding(),
                }],
            }));
        }
        ensure(
            &mut self.indices,
            device,
            "indices drawn",
            wgpu::BufferUsages::INDEX | storage,
            (u64::from(mesh_indices) + indices.len() as u64) * 4,
        );
        let (out, drawn) = (
            self.out.as_ref().expect("the output"),
            self.indices.as_ref().expect("indices"),
        );
        if !words.is_empty() {
            queue.write_words(out, words_at * 4, words);
        }
        if !indices.is_empty() {
            queue.write_words(drawn, u64::from(mesh_indices) * 4, indices);
        }
        let place = (words_at as u32, mesh_indices);
        if b.records.is_empty() && b.copies.len() <= 1 {
            return place;
        }
        // The other draws' copies name their vertices from where their words start.
        for c in &mut b.copies[1..] {
            if c[2] & CPU != 0 {
                c[3] = (words_at / u64::from(c[3])) as u32;
            }
        }
        let copies = (b.copies.len() - 1) as u32;
        b.copies[0] = [copies, mesh_indices, 0, 0];
        let size = (b.copies.len() * 16) as u64;
        ensure(&mut self.copies, device, "mesh index copies", storage, size);
        let copy_buffer = self.copies.as_ref().expect("copies");
        queue.write_buffer(copy_buffer, 0, bytemuck::cast_slice(&b.copies));
        // The bind groups are made again only when a buffer is.
        let buffers = [&self.index.buffer, copy_buffer, drawn];
        if self
            .copy_group
            .as_ref()
            .is_none_or(|(b, _)| b.iter().ne(buffers))
        {
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("mesh indices"),
                layout: &self.copier_layout,
                entries: &[
                    entry(5, buffers[0]),
                    entry(6, buffers[1]),
                    entry(7, buffers[2]),
                ],
            });
            self.copy_group = Some((buffers.map(Clone::clone), group));
        }
        let n = (b.work.len() - 1) as u32;
        if n > 0 {
            b.work[0] = [n, 0];
            ensure(
                &mut self.records,
                device,
                "mesh records",
                storage,
                (b.records.len() * 4) as u64,
            );
            ensure(
                &mut self.xf,
                device,
                "mesh xf",
                storage,
                (b.xf.len() * 4) as u64,
            );
            ensure(
                &mut self.work,
                device,
                "mesh work",
                storage,
                (b.work.len() * 8) as u64,
            );
            let (records, xf, work) = (
                self.records.as_ref().expect("records"),
                self.xf.as_ref().expect("xf"),
                self.work.as_ref().expect("work"),
            );
            queue.write_words(records, 0, &mut b.records);
            if !b.xf.is_empty() {
                queue.write_words(xf, 0, &mut b.xf);
            }
            queue.write_buffer(work, 0, bytemuck::cast_slice(&b.work));
            let buffers = [&self.arena.buffer, records, xf, work, out];
            if self
                .group
                .as_ref()
                .is_none_or(|(b, _)| b.iter().ne(buffers))
            {
                let group = bind_group(device, &self.layout, buffers[0], [records, xf, work, out]);
                self.group = Some((buffers.map(Clone::clone), group));
            }
        }
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            if n > 0 {
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, self.group.as_ref().map(|g| &g.1), &[]);
                pass.dispatch_workgroups(n.min(65535), n.div_ceil(65535), 1);
            }
            if copies > 0 {
                pass.set_pipeline(&self.copier);
                pass.set_bind_group(0, self.copy_group.as_ref().map(|g| &g.1), &[]);
                pass.dispatch_workgroups(copies.min(65535), copies.div_ceil(65535), 1);
            }
        }
        self.batch.clear();
        place
    }

    /// Adds a draw of the flush's own (its words and indices built on the CPU, its `indices`
    /// in the flush's after the meshes', naming its vertices of `stride` words from where the
    /// draws' words start) to the flush's run of indices: where they are there, so it's drawn
    /// as the meshes' draws are, and a run of draws with the same state as one.
    pub(crate) fn draw_cpu(&mut self, indices: Range<u32>, stride: u32) -> Range<u32> {
        self.batch.copy_cpu(indices, stride)
    }

    /// Forgets a flush's draws without running them (one whose draws all drew nothing).
    pub(crate) fn drop_batch(&mut self) {
        self.batch.clear();
    }

    /// Between frames: meshes nothing else holds go (the mesh cache dropped them, and no draw
    /// sent holds them, so none can be drawn again: a mesh decoded again is another), and once
    /// either pool is more than half gaps, surviving slices are compacted GPU-to-GPU into
    /// right-sized replacement buffers without CPU re-encoding or staging uploads.
    pub(crate) fn end_frame(&mut self, device: &wgpu::Device, queue: &Ordered, frame: u64) {
        self.compact_exhausted_frame = None;
        if !self.batch.records.is_empty() || !frame.is_multiple_of(60) {
            return;
        }
        self.compact_dead(device, queue, false);
    }

    /// Drops resident meshes held only by this cache and compacts the arena/index pools GPU-to-GPU
    /// when `force` is true (and any dead words exist) or either pool is more than half gaps.
    fn compact_dead(&mut self, device: &wgpu::Device, queue: &Ordered, force: bool) {
        let dead = &mut self.dead;
        self.resident.retain(|_, r| {
            let keep = Arc::strong_count(&r.mesh) > 1;
            if !keep {
                dead.0 += r.words;
                dead.1 += r.indices;
            }
            keep
        });
        let should_compact = if force {
            self.dead.0 > 0 || self.dead.1 > 0
        } else {
            self.dead.0 * 2 > self.arena.used || self.dead.1 * 2 > self.index.used
        };
        if !should_compact {
            return;
        }
        let made = std::time::Instant::now();
        let (live_arena, live_index) = self
            .resident
            .values()
            .fold((0u64, 0u64), |(a, i), r| (a + r.words, i + r.indices));
        let mut new_arena = Pool::with_capacity(
            device,
            self.arena.label,
            wgpu::BufferUsages::STORAGE,
            live_arena,
        );
        let mut new_index = Pool::with_capacity(
            device,
            self.index.label,
            wgpu::BufferUsages::STORAGE,
            live_index,
        );
        let mut copied = false;
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("mesh pool compact"),
        });
        for r in self.resident.values_mut() {
            let new_data = new_arena.used;
            if r.words > 0 {
                encoder.copy_buffer_to_buffer(
                    &self.arena.buffer,
                    u64::from(r.data) * 4,
                    &new_arena.buffer,
                    new_data * 4,
                    r.words * 4,
                );
                copied = true;
            }
            new_arena.used += r.words;
            r.data = new_data as u32;

            let old_first = r.index_first;
            let new_first = new_index.used as u32;
            if r.indices > 0 {
                encoder.copy_buffer_to_buffer(
                    &self.index.buffer,
                    u64::from(old_first) * 4,
                    &new_index.buffer,
                    u64::from(new_first) * 4,
                    r.indices * 4,
                );
                copied = true;
            }
            new_index.used += r.indices;
            r.index_first = new_first;
            for (_, run) in &mut r.runs {
                *run = (run.start - old_first + new_first)..(run.end - old_first + new_first);
            }
            for (_, run) in &mut r.prim_runs {
                *run = (run.start - old_first + new_first)..(run.end - old_first + new_first);
            }
        }
        if copied {
            queue.submit(encoder);
        }
        self.arena = new_arena;
        self.index = new_index;
        self.group = None;
        self.copy_group = None;
        self.dead = (0, 0);
        crate::made::add(crate::made::What::Pool, made);
    }

    /// The mesh's vertices' clip-space positions as the transforms on the GPU make them, drawn
    /// with `state` and the draws before having left `normals`: for the harness's geometry.
    pub(crate) fn clips(
        &mut self,
        device: &wgpu::Device,
        queue: &Ordered,
        state: &State,
        mesh: &Arc<Mesh>,
        normals: &NormalCache,
        frame: u64,
    ) -> Vec<[f32; 4]> {
        if mesh.is_empty() {
            return Vec::new();
        }
        let Some(res) = self.try_resident(device, queue, mesh, frame) else {
            return Vec::new();
        };
        let mut b = Batch::default();
        b.record(state, res, normals, (0.0, 0.0), 0, 0, true);
        let n = (b.work.len() - 1) as u32;
        b.work[0] = [n, 0];
        let storage = wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST;
        let make = |label, usage, size: u64| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: size.max(16),
                usage,
                mapped_at_creation: false,
            })
        };
        let records = make("clip records", storage, (b.records.len() * 4) as u64);
        let xf = make("clip xf", storage, (b.xf.len() * 4) as u64);
        let work = make("clip work", storage, (b.work.len() * 8) as u64);
        let size = mesh.len() as u64 * 16;
        let out = make(
            "clips",
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            size,
        );
        let read = make(
            "clips readback",
            wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            size,
        );
        queue.write_buffer(&records, 0, bytemuck::cast_slice(&b.records));
        queue.write_buffer(&xf, 0, bytemuck::cast_slice(&b.xf));
        queue.write_buffer(&work, 0, bytemuck::cast_slice(&b.work));
        let group = bind_group(
            device,
            &self.layout,
            &self.arena.buffer,
            [&records, &xf, &work, &out],
        );
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &group, &[]);
            pass.dispatch_workgroups(n.min(65535), n.div_ceil(65535), 1);
        }
        encoder.copy_buffer_to_buffer(&out, 0, &read, 0, size);
        queue.submit(encoder);
        queue.drain();
        let slice = read.slice(..size);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        let Some(Ok(data)) = crate::lost::wait(device).then(|| slice.get_mapped_range()) else {
            return vec![[0.0; 4]; mesh.len()];
        };
        let words: &[u32] = bytemuck::cast_slice(&data);
        let clips = words
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| c.map(f32::from_bits))
            .collect();
        drop(data);
        read.unmap();
        clips
    }
}

#[cfg(test)]
impl GpuMeshes {
    /// A draw's output words as the transforms write them, read back: `(6 + 3 texgens)` a
    /// vertex, its triangles' vertices and then its lines' and points' quads.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn words(
        &mut self,
        device: &wgpu::Device,
        queue: &Ordered,
        vertex_layout: &wgpu::BindGroupLayout,
        state: &State,
        mesh: &Arc<Mesh>,
        normals: &NormalCache,
        off: (f32, f32),
    ) -> Vec<u32> {
        let tg = crate::texgens(state) as u32;
        let mut runs = Vec::new();
        let Ok(first) = self.draw(
            device, queue, state, mesh, normals, off, tg, 0, true, false, 0, 0, &mut runs,
        ) else {
            return Vec::new();
        };
        let start = u64::from(first) * u64::from(6 + 3 * tg) * 4;
        let size = self.batch.out_words * 4 - start;
        let mut encoder = device.create_command_encoder(&Default::default());
        self.flush(
            device,
            queue,
            vertex_layout,
            &mut encoder,
            &mut Vec::new(),
            &mut Vec::new(),
        );
        if size == 0 {
            return Vec::new();
        }
        let read = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("words readback"),
            size,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        encoder.copy_buffer_to_buffer(
            self.out.as_ref().expect("the output"),
            start,
            &read,
            0,
            size,
        );
        queue.submit(encoder);
        queue.drain();
        let slice = read.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        device
            .poll(wgpu::PollType::wait_indefinitely())
            .expect("GPU readback");
        let words = bytemuck::cast_slice(&slice.get_mapped_range().expect("mapped")).to_vec();
        read.unmap();
        words
    }
}

/// The transforms' bind group: the arena and the flush's buffers.
fn bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    arena: &wgpu::Buffer,
    [records, xf, work, out]: [&wgpu::Buffer; 4],
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("xform"),
        layout,
        entries: &[
            entry(0, arena),
            entry(1, records),
            entry(2, xf),
            entry(3, work),
            entry(4, out),
        ],
    })
}

fn entry(binding: u32, b: &wgpu::Buffer) -> wgpu::BindGroupEntry<'_> {
    wgpu::BindGroupEntry {
        binding,
        resource: b.as_entire_binding(),
    }
}

/// GX's cull mode for a draw's triangles (BP's gen mode): none, front, back or all.
pub(crate) fn cull_mode(state: &State) -> u32 {
    bits(state.bp[0x00], 14, 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pool_alloc_rejects_requests_past_device_limit() {
        let Some(renderer) = crate::testing::renderer() else {
            return;
        };
        let max_words = Pool::max_bytes(&renderer.device) / 4;
        let mut pool = Pool::new(&renderer.device, "limit test", wgpu::BufferUsages::STORAGE);
        assert!(!pool.can_fit(&renderer.device, max_words + 1));
        assert_eq!(
            pool.alloc(&renderer.device, &renderer.queue, max_words + 1),
            None
        );
        assert_eq!(pool.used, 0);
        assert!(pool.can_fit(&renderer.device, 16));
        assert_eq!(pool.alloc(&renderer.device, &renderer.queue, 16), Some(0));
        assert_eq!(pool.used, 16);
    }
}
