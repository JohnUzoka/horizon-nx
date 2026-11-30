//! Occlusion culling of solid section draws, in two phases.
//!
//! Frustum and cave culling leave many sections that terrain in front hides
//! entirely (about half of the solid vertices drawn from the ground at render
//! distance 16, more at 32), and drawing fewer vertices is what helps an
//! integrated GPU. Phase 1 draws the sections that the last test read back
//! saw. Then, in the same pass, the box of every other section (and of a
//! share of phase 1's, to notice when they go out of sight) is drawn against
//! phase 1's depth with no writes but to the test's results. Phase 2, in a
//! second pass, draws the sections whose box was seen; the others' draws have
//! an instance count of 0.
//!
//! The picture stays the one without culling: the boxes around the mesh's
//! geometry (padded by a block) are drawn front faces
//! only, so a fragment is the box's nearest point on its pixel, and the
//! fragment shader runs only where the depth test passes (forced early), so a
//! section is left out only where all of its fragments would fail the depth
//! test against the final depth, which is only nearer. What the CPU knows of
//! the results only sorts sections between the phases: a stale result draws
//! a hidden section in phase 1, or tests a section that is in sight.
//!
//! Far terrain tiles are tested the same way, with their meshes' own
//! bounds for a box (grown by a block too, which keeps their faces off the
//! box's), and resident slots of their own (`TILE`).
//!
//! Every solid draw is an entry of one of the two lists, so the CPU records
//! as many draws as without culling: drivers that unroll an indirect
//! multi-draw on the CPU (Mesa's on Intel Gen9) pay per entry. Phase 2's
//! counts come from the GPU, which reads them from the draws themselves:
//! Vulkan's native multi-draw, DirectX 12's `ExecuteIndirect`, and Metal's,
//! which wgpu replays as one indirect draw per entry. Translucent draws are
//! not culled.
//!
//! Metal cannot force the depth test before a fragment shader that writes
//! storage (naga writes no `[[early_fragment_tests]]`), nor can DirectX 12
//! (`[earlydepthstencil]`, which wgpu doesn't offer there), so there the boxes
//! are drawn in a pass of their own between the phases, which reads phase
//! 1's depth as a texture and makes the same comparison in the shader: the
//! fragment's depth against the stored one, greater or equal passing. The
//! same fragments pass, so the same sections are seen. Adreno's Vulkan driver
//! takes that path too: with the early test it now and then leaves sections
//! out for a frame.
use std::num::NonZeroU64;
use std::sync::{
    Arc,
    atomic::{AtomicU8, Ordering},
};

const WORDS: u64 = 5 * 4;
/// A tested section's box, around its origin: its cell grown by a block.
pub const SECTION_BOX: [[f32; 3]; 2] = [[-1.0; 3], [17.0; 3]];
/// Mesh bounds already contain `BOUNDS_PAD`; grow them to a block of padding
/// in total, keeping the box's faces off the geometry. Without mesh bounds,
/// keep the section cell grown by a block, as before.
pub fn section_box(bounds: Option<[glam::Vec3; 2]>) -> [[f32; 3]; 2] {
    bounds.map_or(SECTION_BOX, |[low, high]| {
        let pad = glam::Vec3::splat(1.0 - crate::mesher::SectionMesh::BOUNDS_PAD);
        [(low - pad).to_array(), (high + pad).to_array()]
    })
}
/// The bit that marks a far tile's slot (`Renderer::tile_cull_slot`): tiles
/// count their slots apart from the sections' resident ones.
pub const TILE: u32 = 1 << 31;
/// Phase 1's sections are each tested every `RETEST` frames.
const RETEST: u32 = 8;
/// Culling runs while the last result read back hid at least this share of
/// the frame's solid indices: below it the test and the second pass cost
/// more than they save. Else one frame in `PROBE` tests every section.
const MIN_SHARE: f32 = 0.1;
const PROBE: u32 = 64;
/// The gate, for frame `stamp`, with `share` the newest result's hidden share:
/// whether the frame culls, and whether it probes (tests every section). GPU
/// culling's frames take it too.
pub(super) fn gate(share: f32, stamp: u32) -> (bool, bool) {
    let probe = share < MIN_SHARE;
    (!probe || stamp.is_multiple_of(PROBE), probe)
}
/// On Metal, sections in view from which a frame culls. Apple's GPUs store
/// and reload the whole frame at each of the passes the test adds, a fixed
/// cost that the sections it hides repay only at high render distances: on
/// an M4 Pro at 1080p and render distance 12 (1,000–1,600 draws) culling
/// added about 0.05 ms of GPU time while hiding 15–30% of the solid
/// indices; at 32 (over 4,096 draws) it saved 0.25–1.6 ms. Those draws were
/// 2.2 to 2.5 per section; a section's draw count now depends on the sides
/// it shows the eye (`mesher::Sides`), so the bar counts sections.
pub const TILED_MIN_SECTIONS: usize = 1600;
/// Boxes over more than this share of the screen count as seen untested.
const BIG: f32 = 0.25;
/// Results read back at once, some frames late so the CPU never waits.
const READBACKS: usize = 3;
const FREE: u8 = 0;
const PENDING: u8 = 1;
const MAPPED: u8 = 2;

/// One test, as `cull.wgsl` reads it: visible index and phase 2 draws
/// (`place`), then its box's corners around the origin.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Test {
    data: [u32; 4],
    low: [f32; 4],
    high: [f32; 4],
}
const TEST_BYTES: u64 = std::mem::size_of::<Test>() as u64;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Params {
    stamp: u32,
    big: f32,
    /// `PackView::pixel`, 0 without a pack's test.
    pixel: f32,
    pad: u32,
    /// `PackView::view_proj`.
    pack_view_proj: [[f32; 4]; 4],
}

/// Where a shader pack draws the terrain (`pack_post.rs`): the camera its boxes are tested
/// with against the pack's depth.
#[derive(Clone, Copy, Debug)]
pub struct PackView {
    /// The pack's `gbufferProjection * gbufferModelView`, then the y flip and the depth range
    /// of its translated vertex stages (`horizon_shaders`' `gl_Position` fix-up): GL window
    /// depth, 0 near, in GL rows.
    pub view_proj: glam::Mat4,
    /// How much a box grows per unit of view depth: two of the pack's pixels.
    pub pixel: f32,
}

impl PackView {
    /// For the pack's `gbufferProjection` and `gbufferModelView` and a render height of
    /// `height` pixels.
    pub fn new(projection: glam::Mat4, view: glam::Mat4, height: u32) -> Self {
        // (x, y, z, w) to (x, -y, (z + w) / 2, w), as the vertex stages leave `gl_Position`.
        let fix_up = glam::Mat4::from_cols(
            glam::Vec4::new(1.0, 0.0, 0.0, 0.0),
            glam::Vec4::new(0.0, -1.0, 0.0, 0.0),
            glam::Vec4::new(0.0, 0.0, 0.5, 0.0),
            glam::Vec4::new(0.0, 0.0, 0.5, 1.0),
        );
        // A pixel spans 2 / (projection[1][1] * height) per unit of view depth, across as
        // up (the projection's x scale is its y scale over the aspect).
        let pixel = 2.0 / (projection.y_axis.y * height.max(1) as f32);
        Self {
            view_proj: fix_up * projection * view,
            pixel: 2.0 * pixel,
        }
    }
}

/// A shader pack's test for this frame (`Cull::pack_test`): the boxes drawn in a depth-only
/// pass over the pack's depth after phase 1, which `pack_post.rs` begins.
pub struct PackTest {
    pipeline: wgpu::RenderPipeline,
    group: wgpu::BindGroup,
    boxes: u32,
}

impl PackTest {
    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.group, &[]);
        pass.draw(0..36, 0..self.boxes);
    }
}

/// One frame's results on their way back.
struct Readback {
    buffer: wgpu::Buffer,
    capacity: u64,
    state: Arc<AtomicU8>,
    stamp: u32,
    /// The resident slot of each test, and its section's solid indices.
    slots: Vec<u32>,
    indices: Vec<u32>,
    /// The frame's solid indices.
    total: u64,
}

/// The bind group and the buffers from outside it was made with.
struct Group {
    origins: wgpu::Buffer,
    globals: wgpu::Buffer,
    group: wgpu::BindGroup,
}

/// Where the boxes' depth test runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DepthTest {
    /// Forced before the fragment shader, in phase 1's pass (Vulkan).
    Early,
    /// In the fragment shader, against phase 1's depth read as a texture,
    /// in a pass of its own (Metal).
    InShader,
}

/// The Vulkan entry points: the depth test forced early, which naga cannot
/// write for Metal (so they are not in `cull.wgsl`, which every backend takes).
/// `fs_box_pack` for a shader pack's test, in a pass without colour targets.
const EARLY_TEST: &str = "
@fragment
@early_depth_test(force)
fn fs_box_early(in: Box) -> @location(0) vec4<f32> {
    see(in.test);
    return vec4(0.0);
}

@fragment
@early_depth_test(force)
fn fs_box_pack(in: Box) {
    see(in.test);
}
";

/// The test's depth texture binding (`InShader`), for the view it was made with.
struct DepthGroup {
    view: wgpu::TextureView,
    group: wgpu::BindGroup,
}

pub struct Cull {
    pipeline: wgpu::RenderPipeline,
    /// `pack_test`'s (`Early` only): depth only, in a shader pack's depth's layout.
    pack_pipeline: Option<wgpu::RenderPipeline>,
    layout: wgpu::BindGroupLayout,
    group: Option<Group>,
    depth_test: DepthTest,
    depth_layout: Option<wgpu::BindGroupLayout>,
    depth_group: Option<DepthGroup>,
    params: wgpu::Buffer,
    /// Phase 2's draws: the solid draws after phase 1's in the frame's list.
    pub phase2: wgpu::Buffer,
    phase2_capacity: u64,
    tests: wgpu::Buffer,
    tests_capacity: u64,
    /// This frame's tests: visible index, then its phase 2 draws in each
    /// solid pass (`place`): the first of the first pass's, both counts (the
    /// second's in the high half), the first of the second pass's; and its box.
    test_data: Vec<Test>,
    test_slots: Vec<u32>,
    test_indices: Vec<u32>,
    total: u64,
    /// The frame tests every section, as culling was off.
    probe: bool,
    results: wgpu::Buffer,
    readbacks: Vec<Readback>,
    next: usize,
    current: Option<usize>,
    /// Per resident slot: whether the last result read back saw it; and per
    /// far tile's slot (`TILE`).
    seen: Vec<bool>,
    seen_tiles: Vec<bool>,
    stamp: u32,
    /// Of the boxes the last test read back drew, how many it did not see
    /// and how many it drew, and the share of solid indices hidden.
    pub hidden: ([usize; 2], f32),
    /// Cull every frame, whatever the hidden share (A/B checks).
    pub always: bool,
    /// Frames with fewer sections in view than this do not cull.
    pub min_sections: usize,
}

fn buffer(
    device: &wgpu::Device,
    label: &str,
    size: u64,
    usage: wgpu::BufferUsages,
) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size,
        usage,
        mapped_at_creation: false,
    })
}

const PHASE2_USAGE: wgpu::BufferUsages = wgpu::BufferUsages::INDIRECT
    .union(wgpu::BufferUsages::STORAGE)
    .union(wgpu::BufferUsages::COPY_DST);
const TESTS_USAGE: wgpu::BufferUsages =
    wgpu::BufferUsages::STORAGE.union(wgpu::BufferUsages::COPY_DST);
const RESULTS_USAGE: wgpu::BufferUsages =
    wgpu::BufferUsages::STORAGE.union(wgpu::BufferUsages::COPY_SRC);
const READBACK_USAGE: wgpu::BufferUsages =
    wgpu::BufferUsages::MAP_READ.union(wgpu::BufferUsages::COPY_DST);

/// The first `n` values of a packed lookup in WGSL `source` (`fn name`, as cull.wgsl's
/// `box_triangle_corner`): four bits each, eight a word, its words in the order of its cases.
#[cfg(test)]
pub(super) fn packed_lookup(source: &str, name: &str, n: usize) -> Vec<u32> {
    let body = &source[source.find(&format!("fn {name}(")).expect("the lookup")..];
    let body = &body[..body.find("return").expect("its return")];
    let words: Vec<u32> = body
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter_map(|t| t.strip_prefix("0x")?.strip_suffix('u'))
        .map(|hex| u32::from_str_radix(hex, 16).expect("a hex word"))
        .collect();
    (0..n)
        .map(|v| (words[v / 8] >> (v % 8 * 4)) & 0xf)
        .collect()
}

/// Qualcomm's PCI vendor id, which wgpu reports for Adreno GPUs.
const ADRENO: u32 = 0x5143;

/// Mesa's open-source Nouveau driver on OpenGL (NVC0/Fermi through Pascal):
/// its Gallium driver (`nvc0`) suffers from kernel pushbuf rejections and
/// channel kills when fragment shaders write to storage buffers alongside early
/// depth tests and indirect execution (#15633).
pub(crate) fn is_nouveau(info: &wgpu::AdapterInfo) -> bool {
    info.backend == wgpu::Backend::Gl
        && (info.driver_info.contains("Mesa") || info.driver.contains("Mesa"))
        && (info.name.starts_with("NV")
            || info.name.to_lowercase().contains("nouveau")
            || info.driver.to_lowercase().contains("nouveau"))
}

impl Cull {
    /// The device feature culling needs, where the adapter has it.
    pub fn features(adapter: &wgpu::Adapter) -> wgpu::Features {
        adapter.features() & wgpu::Features::SHADER_EARLY_DEPTH_TEST
    }
    /// Where the device can run the test, if it can: Vulkan (and deko3d) with
    /// early depth tests (Adreno's in the shader), or Metal and DirectX 12 with
    /// the test in the shader, all drawing an indirect multi-draw's entries
    /// with the instance counts the GPU wrote, with fragment shaders that write
    /// storage.
    pub fn supported(adapter: &wgpu::Adapter, device: &wgpu::Device) -> Option<DepthTest> {
        let info = adapter.get_info();
        let depth_test = match info.backend {
            // Adreno's Vulkan driver (the AYANEO Pocket DS's Adreno 740, build 0676.41) now and
            // then leaves sections out with the early test, the world flashing black or
            // see-through as a block breaks; the test in the shader, as on Metal, holds.
            wgpu::Backend::Vulkan if info.vendor == ADRENO => DepthTest::InShader,
            // Mesa's Nouveau OpenGL driver crashes with kernel pushbuf rejections and SIGSEGV
            // when fragment shaders write to storage buffers with early depth tests and indirect
            // execution (#15633).
            wgpu::Backend::Gl if is_nouveau(&info) => return None,
            // deko3d (third_party/wgpu_deko3d), which wgpu reports as `Noop`: UAM compiles
            // naga's `layout(early_fragment_tests)` into the program, and deko3d forces the early
            // test for it.
            wgpu::Backend::Noop if !cfg!(feature = "deko3d") => return None,
            wgpu::Backend::Vulkan | wgpu::Backend::Gl | wgpu::Backend::Noop
                if device
                    .features()
                    .contains(wgpu::Features::SHADER_EARLY_DEPTH_TEST) =>
            {
                DepthTest::Early
            }
            // DirectX 12 has no forced early depth test in wgpu either: the test runs in the
            // shader there too.
            wgpu::Backend::Metal | wgpu::Backend::Dx12 => DepthTest::InShader,
            _ => return None,
        };
        (device
            .features()
            .contains(wgpu::Features::INDIRECT_FIRST_INSTANCE)
            && adapter.get_downlevel_capabilities().flags.contains(
                wgpu::DownlevelFlags::VERTEX_STORAGE
                    | wgpu::DownlevelFlags::FRAGMENT_WRITABLE_STORAGE,
            ))
        .then_some(depth_test)
    }
    /// Its test runs in phase 1's pass, the depth test forced early (Vulkan):
    /// GPU culling's frames can run it too.
    pub fn early(&self) -> bool {
        self.depth_test == DepthTest::Early
    }
    /// `color` is the world pass's colour format. `None` where the device will not
    /// make the pass, the error caught rather than raised (a raised error is
    /// fatal): a driver can refuse it while `wgpu::Limits` promise the storage
    /// blocks it binds, as Mesa's r600 OpenGL driver reports no vertex shader
    /// storage blocks at all (#17994).
    pub fn new(
        device: &wgpu::Device,
        color: wgpu::TextureFormat,
        depth_test: DepthTest,
    ) -> Option<Self> {
        let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
        let entry = |binding, visibility, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility,
            ty,
            count: None,
        };
        let storage = |read_only| wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only },
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let uniform = wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let both = wgpu::ShaderStages::VERTEX_FRAGMENT;
        let vertex = wgpu::ShaderStages::VERTEX;
        let fragment = wgpu::ShaderStages::FRAGMENT;
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Section culling"),
            entries: &[
                entry(0, both, storage(true)),
                entry(1, fragment, storage(false)),
                entry(2, fragment, storage(false)),
                entry(3, vertex, storage(true)),
                entry(4, vertex, uniform),
                entry(5, both, uniform),
            ],
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Section culling"),
            source: wgpu::ShaderSource::Wgsl(source(depth_test).into()),
        });
        let depth_layout = (depth_test == DepthTest::InShader).then(|| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("Section culling depth"),
                entries: &[entry(
                    0,
                    fragment,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                )],
            })
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Section culling"),
            bind_group_layouts: &[Some(&layout), depth_layout.as_ref()],
            ..Default::default()
        });
        // In the shader (`InShader`): no colour target, and the depth
        // attached read only (a pass needs an attachment), its test left to
        // the shader.
        let color_target = [Some(wgpu::ColorTargetState {
            format: color,
            blend: None,
            write_mask: wgpu::ColorWrites::empty(),
        })];
        let (fragment_entry, targets, depth_compare) = match depth_test {
            DepthTest::Early => (
                "fs_box_early",
                &color_target[..],
                wgpu::CompareFunction::GreaterEqual,
            ),
            DepthTest::InShader => ("fs_box", &[][..], wgpu::CompareFunction::Always),
        };
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Section culling"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_box"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState {
                cull_mode: Some(wgpu::Face::Back),
                ..Default::default()
            },
            // The world pass's reversed depth test, without writes.
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: Some(false),
                depth_compare: Some(depth_compare),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some(fragment_entry),
                compilation_options: Default::default(),
                targets,
            }),
            multiview_mask: None,
            cache: None,
        });
        // A shader pack's test (`Early`): its depth in GL's layout (0 near, so less or equal
        // passes), its rows flipped and with them the boxes' winding, and no colour target.
        let pack_pipeline = (depth_test == DepthTest::Early).then(|| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("Section culling, shader pack"),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs_box_pack"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState {
                    front_face: wgpu::FrontFace::Cw,
                    cull_mode: Some(wgpu::Face::Back),
                    ..Default::default()
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: wgpu::TextureFormat::Depth32Float,
                    depth_write_enabled: Some(false),
                    depth_compare: Some(wgpu::CompareFunction::LessEqual),
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some("fs_box_pack"),
                    compilation_options: Default::default(),
                    targets: &[],
                }),
                multiview_mask: None,
                cache: None,
            })
        });
        let internal = pollster::block_on(internal.pop());
        if let Some(e) = internal.or(pollster::block_on(validation.pop())) {
            log::warn!("Horizon renderer: occlusion culling unavailable ({e})");
            return None;
        }
        Some(Self {
            pipeline,
            pack_pipeline,
            layout,
            group: None,
            depth_test,
            depth_layout,
            depth_group: None,
            params: buffer(
                device,
                "Section culling parameters",
                std::mem::size_of::<Params>() as u64,
                wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            ),
            phase2: buffer(device, "Section draws, phase 2", WORDS, PHASE2_USAGE),
            phase2_capacity: 1,
            tests: buffer(device, "Section tests", TEST_BYTES, TESTS_USAGE),
            tests_capacity: 1,
            test_data: Vec::new(),
            test_slots: Vec::new(),
            test_indices: Vec::new(),
            total: 0,
            probe: false,
            results: buffer(device, "Section test results", 4, RESULTS_USAGE),
            readbacks: (0..READBACKS)
                .map(|_| Readback {
                    buffer: buffer(device, "Section test readback", 4, READBACK_USAGE),
                    capacity: 1,
                    state: Arc::new(AtomicU8::new(FREE)),
                    stamp: 0,
                    slots: Vec::new(),
                    indices: Vec::new(),
                    total: 0,
                })
                .collect(),
            next: 0,
            current: None,
            seen: Vec::new(),
            seen_tiles: Vec::new(),
            stamp: 0,
            hidden: ([0; 2], 1.0),
            always: false,
            min_sections: 0,
        })
    }

    /// Start a frame: take in the results that came back, and tell whether
    /// the frame culls.
    pub fn begin(&mut self, device: &wgpu::Device) -> bool {
        let _ = device.poll(wgpu::PollType::Poll);
        for i in 0..READBACKS {
            let r = &mut self.readbacks[(self.next + i) % READBACKS];
            if r.state.load(Ordering::Acquire) != MAPPED {
                continue;
            }
            let mapped = r.buffer.slice(..r.slots.len() as u64 * 4);
            if let Ok(data) = mapped.get_mapped_range() {
                // The mapping isn't guaranteed to be 4-byte aligned (a Vega 11
                // on Windows panicked in cast_slice), so copy the words out.
                let results: Vec<u32> = bytemuck::pod_collect_to_vec(&data);
                let (mut hidden, mut indices) = (0, 0u64);
                for (&result, &n) in results.iter().zip(&r.indices) {
                    if result != r.stamp {
                        hidden += 1;
                        indices += u64::from(n);
                    }
                }
                let share = indices as f32 / r.total.max(1) as f32;
                self.hidden = ([hidden, results.len()], share);
                for (&slot, &result) in r.slots.iter().zip(&results) {
                    let (seen, slot) = if slot & TILE != 0 {
                        (&mut self.seen_tiles, (slot & !TILE) as usize)
                    } else {
                        (&mut self.seen, slot as usize)
                    };
                    if slot >= seen.len() {
                        seen.resize(slot + 1, false);
                    }
                    seen[slot] = result == r.stamp;
                }
            }
            r.buffer.unmap();
            r.state.store(FREE, Ordering::Release);
        }
        self.stamp = self.stamp.wrapping_add(1).max(1);
        self.test_data.clear();
        self.test_slots.clear();
        self.test_indices.clear();
        self.total = 0;
        let (culls, probe) = match self.always {
            true => (true, false),
            false => gate(self.hidden.1, self.stamp),
        };
        self.probe = probe;
        culls
    }

    /// Whether phase 1 draws the section in resident `slot` (or the far tile
    /// in its `TILE` slot).
    pub fn first(&self, slot: u32) -> bool {
        if slot & TILE != 0 {
            return self
                .seen_tiles
                .get((slot & !TILE) as usize)
                .copied()
                .unwrap_or(false);
        }
        self.seen.get(slot as usize).copied().unwrap_or(false)
    }

    /// A section phase 1 draws, `index` in the visible list, with `indices`
    /// solid indices and the box `bounds` around its origin: tested in turn.
    pub fn drawn(&mut self, index: usize, slot: u32, indices: u32, bounds: [[f32; 3]; 2]) {
        self.total += u64::from(indices);
        if indices > 0 && (self.probe || slot.wrapping_add(self.stamp).is_multiple_of(RETEST)) {
            self.push(index, bounds, slot, indices);
        }
    }

    /// A section left to phase 2, with `draws` draws there: its test, whose
    /// draws `place` gives once phase 2's list is in its final order.
    pub fn deferred(
        &mut self,
        index: usize,
        slot: u32,
        draws: usize,
        indices: u32,
        bounds: [[f32; 3]; 2],
    ) -> Option<u32> {
        self.total += u64::from(indices);
        (draws > 0).then(|| {
            self.push(index, bounds, slot, indices);
            self.test_data.len() as u32 - 1
        })
    }

    /// `test`'s draws in solid pass `pass` (0 or 1): `draws` from phase 2's
    /// `first`. Each pass draws its own part of the section's quads.
    pub fn place(&mut self, test: u32, pass: u32, first: u32, draws: u32) {
        debug_assert!(pass < 2 && draws < 1 << 16);
        let t = &mut self.test_data[test as usize].data;
        t[1 + 2 * pass as usize] = first;
        t[2] |= draws << (16 * pass);
    }

    fn push(&mut self, index: usize, bounds: [[f32; 3]; 2], slot: u32, indices: u32) {
        let [low, high] = bounds.map(|[x, y, z]| [x, y, z, 0.0]);
        self.test_data.push(Test {
            data: [index as u32, 0, 0, 0],
            low,
            high,
        });
        self.test_slots.push(slot);
        self.test_indices.push(indices);
    }

    /// Stage this frame's inputs: phase 2's draws, with instance counts of 0,
    /// and the tests, which read the frame's camera-relative `origins` and
    /// view projection (the start of `globals`), or `pack`'s where a shader
    /// pack draws the terrain (`pack_test`).
    #[allow(clippy::too_many_arguments)]
    pub fn upload(
        &mut self,
        device: &wgpu::Device,
        uploads: &mut super::upload::Uploads,
        encoder: &mut wgpu::CommandEncoder,
        phase2: &[[u32; 5]],
        origins: &wgpu::Buffer,
        globals: &wgpu::Buffer,
        pack: Option<PackView>,
    ) {
        let draws = phase2.len() as u64;
        if draws > self.phase2_capacity {
            self.phase2_capacity = draws.next_power_of_two();
            self.phase2 = buffer(
                device,
                "Section draws, phase 2",
                self.phase2_capacity * WORDS,
                PHASE2_USAGE,
            );
            self.group = None;
        }
        let tests = self.test_data.len() as u64;
        if tests > self.tests_capacity {
            self.tests_capacity = tests.next_power_of_two();
            self.tests = buffer(
                device,
                "Section tests",
                self.tests_capacity * TEST_BYTES,
                TESTS_USAGE,
            );
            self.results = buffer(
                device,
                "Section test results",
                self.tests_capacity * 4,
                RESULTS_USAGE,
            );
            self.group = None;
        }
        if draws > 0 {
            uploads.buffer(encoder, &self.phase2, 0, bytemuck::cast_slice(phase2));
        }
        if tests > 0 {
            uploads.buffer(
                encoder,
                &self.tests,
                0,
                bytemuck::cast_slice(&self.test_data),
            );
        }
        let params = Params {
            stamp: self.stamp,
            big: BIG,
            pixel: pack.map_or(0.0, |p| p.pixel),
            pad: 0,
            pack_view_proj: pack.map_or(glam::Mat4::IDENTITY, |p| p.view_proj).to_cols_array_2d(),
        };
        uploads.buffer(encoder, &self.params, 0, bytemuck::bytes_of(&params));
        if !self
            .group
            .as_ref()
            .is_some_and(|g| g.origins == *origins && g.globals == *globals)
        {
            self.group = Some(self.make_group(device, origins, globals));
        }
    }

    /// In the world pass after phase 1 (`Early`): draw the tested boxes
    /// against its depth. Leaves the pass's pipeline and group 0 changed.
    pub fn test(&self, pass: &mut wgpu::RenderPass<'_>) {
        let Some(Group { group, .. }) = &self.group else {
            return;
        };
        if self.depth_test != DepthTest::Early || self.test_data.is_empty() {
            return;
        }
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, group, &[]);
        pass.draw(0..36, 0..self.test_data.len() as u32);
    }

    /// The test for a shader pack that draws the terrain (`Early` only), after its phase 1 and
    /// against its depth, in the matrices `upload` was given: `None` without boxes to test.
    pub fn pack_test(&self) -> Option<PackTest> {
        let (Some(pipeline), Some(Group { group, .. })) = (&self.pack_pipeline, &self.group) else {
            return None;
        };
        (!self.test_data.is_empty()).then(|| PackTest {
            pipeline: pipeline.clone(),
            group: group.clone(),
            boxes: self.test_data.len() as u32,
        })
    }

    /// Lets the depth `bind_depth` bound go, before the window's is made again.
    pub fn forget_depth(&mut self) {
        self.depth_group = None;
    }

    /// Before the world pass (`InShader`): the binding of the depth the
    /// world is drawn with this frame.
    pub fn bind_depth(&mut self, device: &wgpu::Device, depth: &wgpu::TextureView) {
        let Some(layout) = &self.depth_layout else {
            return;
        };
        if self.depth_group.as_ref().is_none_or(|g| g.view != *depth) {
            self.depth_group = Some(DepthGroup {
                view: depth.clone(),
                group: device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("Section culling depth"),
                    layout,
                    entries: &[wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(depth),
                    }],
                }),
            });
        }
    }

    /// Between the phases (`InShader`): draw the tested boxes in a pass of
    /// their own that reads phase 1's depth, bound by `bind_depth`.
    pub fn test_pass(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        timing: Option<&mut super::pack_timing::PassTiming>,
    ) {
        let (Some(Group { group, .. }), Some(DepthGroup { view, group: depth })) =
            (&self.group, &self.depth_group)
        else {
            return;
        };
        if self.test_data.is_empty() {
            return;
        }
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Section culling"),
            timestamp_writes: timing.and_then(|t| t.writes("Occlusion test")),
            color_attachments: &[],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view,
                depth_ops: None,
                stencil_ops: None,
            }),
            ..Default::default()
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, group, &[]);
        pass.set_bind_group(1, depth, &[]);
        pass.draw(0..36, 0..self.test_data.len() as u32);
    }

    /// After the world passes: copy the results for reading back, when a
    /// readback buffer is free.
    pub fn end(&mut self, device: &wgpu::Device, encoder: &mut wgpu::CommandEncoder) {
        let tests = self.test_data.len() as u64;
        let r = &mut self.readbacks[self.next];
        if tests == 0 || r.state.load(Ordering::Acquire) != FREE {
            return;
        }
        if tests > r.capacity {
            let capacity = tests.next_power_of_two();
            // Without room (#13624) the old buffer is kept and the frame reads nothing back.
            let label = "Section test readback";
            let Some(grown) =
                super::frame_targets::buffer(device, label, capacity * 4, READBACK_USAGE)
            else {
                return;
            };
            r.capacity = capacity;
            r.buffer = grown;
        }
        encoder.copy_buffer_to_buffer(&self.results, 0, &r.buffer, 0, tests * 4);
        r.stamp = self.stamp;
        r.slots.clear();
        r.slots.extend_from_slice(&self.test_slots);
        r.indices.clear();
        r.indices.extend_from_slice(&self.test_indices);
        r.total = self.total;
        self.current = Some(self.next);
    }

    /// The frame's results to read back, started by calling it right after the frame's
    /// submission (on the submit thread, when the frame goes there).
    pub fn submitted(&mut self) -> Option<impl FnOnce() + Send + 'static> {
        let i = self.current.take()?;
        let r = &self.readbacks[i];
        let state = r.state.clone();
        state.store(PENDING, Ordering::Release);
        let (buffer, bytes) = (r.buffer.clone(), r.slots.len() as u64 * 4);
        self.next = (i + 1) % READBACKS;
        Some(move || {
            buffer
                .slice(..bytes)
                .map_async(wgpu::MapMode::Read, move |result| {
                    state.store(
                        if result.is_ok() { MAPPED } else { FREE },
                        Ordering::Release,
                    );
                });
        })
    }

    fn make_group(
        &self,
        device: &wgpu::Device,
        origins: &wgpu::Buffer,
        globals: &wgpu::Buffer,
    ) -> Group {
        fn whole(binding: u32, buffer: &wgpu::Buffer) -> wgpu::BindGroupEntry<'_> {
            wgpu::BindGroupEntry {
                binding,
                resource: buffer.as_entire_binding(),
            }
        }
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Section culling"),
            layout: &self.layout,
            entries: &[
                whole(0, &self.tests),
                whole(1, &self.results),
                whole(2, &self.phase2),
                whole(3, origins),
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: globals,
                        offset: 0,
                        size: NonZeroU64::new(64),
                    }),
                },
                whole(5, &self.params),
            ],
        });
        Group {
            origins: origins.clone(),
            globals: globals.clone(),
            group,
        }
    }
}

/// The test's shader for `depth_test`.
fn source(depth_test: DepthTest) -> String {
    let common = include_str!("cull.wgsl");
    match depth_test {
        DepthTest::Early => format!("{common}{EARLY_TEST}"),
        DepthTest::InShader => common.to_owned(),
    }
}

/// Whether the renderer should initialize its occlusion culling pass (`cull`).
///
/// Software adapters spend more time running the culling pass than drawing
/// the sections it removes. Keep the pass available for explicit A/B checks,
/// while leaving hardware adapters on the existing default.
pub(super) fn occlusion_culling_requested(info: &wgpu::AdapterInfo, env: Option<&str>) -> bool {
    env != Some("0") && (env.is_some() || info.device_type != wgpu::DeviceType::Cpu)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Culling while the newest result hid enough; else one frame in `PROBE`
    /// tests every section. GPU culling's frames take the same gate.
    #[test]
    fn the_gate_culls_while_enough_is_hidden_and_probes_else() {
        assert_eq!(gate(MIN_SHARE, 3), (true, false));
        assert_eq!(gate(MIN_SHARE / 2.0, 3), (false, true));
        assert_eq!(gate(MIN_SHARE / 2.0, PROBE), (true, true));
    }

    #[test]
    fn shaders_validate() {
        for (depth_test, capabilities) in [
            (DepthTest::Early, naga::valid::Capabilities::all()),
            // What wgpu's Metal backend allows: no early depth test.
            (
                DepthTest::InShader,
                naga::valid::Capabilities::all() - naga::valid::Capabilities::EARLY_DEPTH_TEST,
            ),
        ] {
            let module = naga::front::wgsl::parse_str(&source(depth_test)).unwrap();
            naga::valid::Validator::new(naga::valid::ValidationFlags::all(), capabilities)
                .validate(&module)
                .unwrap_or_else(|e| panic!("{depth_test:?}: {e:?}"));
        }
    }

    /// The box's 12 triangles, as cull.wgsl and gpu_occlusion.wgsl draw them: two per face,
    /// counter-clockwise seen from outside, corners by bit (x 1, y 2, z 4).
    #[test]
    fn the_packed_box_corners_are_the_box_triangles() {
        let triangles = [
            0, 6, 2, 0, 4, 6, 1, 3, 7, 1, 7, 5, 0, 1, 5, 0, 5, 4, 2, 7, 3, 2, 6, 7, 0, 3, 1, 0, 2,
            3, 4, 5, 7, 4, 7, 6,
        ];
        for source in [
            include_str!("cull.wgsl"),
            include_str!("gpu_occlusion.wgsl"),
        ] {
            assert_eq!(packed_lookup(source, "box_triangle_corner", 36), triangles);
        }
    }

    #[test]
    fn nouveau_is_detected_on_opengl_and_other_adapters_kept() {
        let mut info = wgpu::AdapterInfo {
            name: "NVC3".into(),
            vendor: 0,
            device: 0,
            device_type: wgpu::DeviceType::Other,
            device_pci_bus_id: String::new(),
            driver: "4.3 (Core Profile)".into(),
            driver_info: "Mesa 26.2.3-arch1.1".into(),
            backend: wgpu::Backend::Gl,
            subgroup_min_size: 0,
            subgroup_max_size: 0,
            transient_saves_memory: None,
            limit_bucket: None,
        };
        assert!(is_nouveau(&info));

        // Other Nouveau chipsets (Fermi, Kepler, Maxwell, Pascal)
        for name in ["NVC0", "NVD9", "NVE4", "NV117", "NV130"] {
            info.name = name.into();
            assert!(is_nouveau(&info));
        }

        // Intel on Mesa OpenGL is kept (crocus / iris)
        info.name = "Mesa Intel(R) HD Graphics 4400 (HSW GT2)".into();
        assert!(!is_nouveau(&info));

        // AMD on Mesa OpenGL is kept (radeonsi)
        info.name = "AMD Radeon RX 580 (radeonsi, ...)".into();
        assert!(!is_nouveau(&info));

        // Proprietary NVIDIA on OpenGL does not have Mesa in driver_info
        info.name = "NVIDIA GeForce RTX 3060".into();
        info.driver_info = "NVIDIA 550.54.14".into();
        assert!(!is_nouveau(&info));

        // Vulkan is not OpenGL
        info.name = "NVC3".into();
        info.driver_info = "Mesa 26.2.3-arch1.1".into();
        info.backend = wgpu::Backend::Vulkan;
        assert!(!is_nouveau(&info));
    }

    /// A device whose storage buffers cannot hold the pass's bindings gets no pass
    /// rather than a panic (#17994). What it proves is the caught refusal and the
    /// `None`, not the way r600 refused: the driver there links no pipeline at all
    /// while its limits promise the bindings, which only a driver that refuses
    /// reproduces.
    #[test]
    fn a_device_short_of_storage_buffers_gets_no_culling_pass() {
        let _gpu = crate::gfx::test_gpu::lock();
        let Some(adapter) = crate::gfx::test_gpu::adapter() else {
            return;
        };
        // Where the device has the storage buffers the pass is made, so the
        // refusal below is the shortfall and not something else on this machine.
        // An adapter that refuses the pass with its own limits (the r600 case)
        // leaves that half unproven instead of failing the test.
        let (device, _queue) = crate::gfx::test_gpu::device(&adapter);
        if Cull::new(
            &device,
            wgpu::TextureFormat::Rgba8UnormSrgb,
            DepthTest::InShader,
        )
        .is_none()
        {
            eprintln!("skipped: the adapter does not make the pass with its own limits");
            return;
        }
        drop(device);
        // The device is asked for two storage buffers per stage: the pass binds
        // three to its fragment stage and two to its vertex stage, so its layout
        // cannot be made.
        let limits = wgpu::Limits {
            max_storage_buffers_per_shader_stage: 2,
            ..Default::default()
        };
        let (device, _queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                required_limits: limits,
                ..Default::default()
            }))
            .expect("the device with two storage buffers per stage");
        assert!(
            Cull::new(
                &device,
                wgpu::TextureFormat::Rgba8UnormSrgb,
                DepthTest::InShader
            )
            .is_none(),
            "the pass is sidelined where the device is short of storage buffers"
        );
    }

    /// A shader pack's terrain geometry, as its translated vertex stages place it (GL clip
    /// space, then y flipped and depth from 0 near), shifted by `jitter` in clip units as a
    /// pack's TAA shifts it; drawn with every face. `fs_seen` marks the boxes with a fragment
    /// passing the pack's depth test (less or equal); without a fragment stage it draws depth.
    const PACK_GEOMETRY: &str = "
struct U { view_proj: mat4x4<f32>, jitter: vec4<f32> }
@group(0) @binding(0) var<uniform> u: U;
@group(0) @binding(1) var<storage, read> boxes: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read_write> seen: array<u32>;
struct Out { @builtin(position) p: vec4<f32>, @location(0) @interpolate(flat) i: u32 }
@vertex
fn vs(@builtin(vertex_index) v: u32, @builtin(instance_index) i: u32) -> Out {
    var table = array<u32, 36>(0u, 6u, 2u, 0u, 4u, 6u, 1u, 3u, 7u, 1u, 7u, 5u, 0u, 1u, 5u, 0u,
        5u, 4u, 2u, 7u, 3u, 2u, 6u, 7u, 0u, 3u, 1u, 0u, 2u, 3u, 4u, 5u, 7u, 4u, 7u, 6u);
    let c = table[v];
    let low = boxes[2u * i].xyz;
    let high = boxes[2u * i + 1u].xyz;
    let pos = vec3(select(low.x, high.x, (c & 1u) != 0u), select(low.y, high.y, (c & 2u) != 0u),
        select(low.z, high.z, (c & 4u) != 0u));
    var p = u.view_proj * vec4(pos, 1.0);
    p = vec4(p.xy + u.jitter.xy * p.w, p.zw);
    var out: Out;
    out.p = vec4(p.x, -p.y, (p.z + p.w) * 0.5, p.w);
    out.i = i;
    return out;
}
@fragment
@early_depth_test(force)
fn fs_seen(in: Out) {
    seen[in.i] = 1u;
}
";

    /// With a shader pack drawing the terrain, the boxes are tested against its depth in its
    /// own matrices (`PackView`, `vs_box_pack`): a section any of whose geometry the pack's
    /// terrain pass would draw a fragment of, with its TAA jitter up to a pixel either way, is
    /// never left out, while those behind the walls are. The walls leave a slit and the top
    /// right corner open, so a flip of rows or of the depth range would hide sections in sight.
    #[test]
    fn a_packs_test_never_leaves_out_a_section_in_its_sight() {
        use wgpu::util::DeviceExt;
        let _gpu = crate::gfx::test_gpu::lock();
        let Some(adapter) = crate::gfx::test_gpu::adapter() else {
            return;
        };
        let needed =
            wgpu::Features::SHADER_EARLY_DEPTH_TEST | wgpu::Features::INDIRECT_FIRST_INSTANCE;
        if !adapter.features().contains(needed)
            || !adapter
                .get_downlevel_capabilities()
                .flags
                .contains(wgpu::DownlevelFlags::FRAGMENT_WRITABLE_STORAGE)
        {
            eprintln!("skipped: the adapter has no forced early depth test or fragment storage");
            return;
        }
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            required_features: needed,
            ..Default::default()
        }))
        .expect("the device");
        const SIZE: u32 = 128;
        let (projection, _) = crate::gfx::pack_uniforms::pack_projection(70.0, 1.0, 256.0);
        let view = glam::Mat4::from_rotation_y(0.15) * glam::Mat4::from_rotation_x(-0.05);
        let pack = PackView::new(projection, view, SIZE);
        // Sections (camera-relative origins) behind the walls and a few in front of them, each
        // with geometry inside its cell and mesh bounds half a block around it.
        let geometry = [glam::Vec3::new(1.0, 2.0, 1.0), glam::Vec3::new(15.0, 13.0, 14.0)];
        let mut origins: Vec<[f32; 4]> = Vec::new();
        for z in [-64.0, -96.0, -128.0, -176.0] {
            for x in -6..6 {
                for y in [-32.0, -16.0, 0.0, 16.0] {
                    origins.push([x as f32 * 16.0, y, z, 0.0]);
                }
            }
        }
        for x in [-24.0, -8.0, 8.0] {
            origins.push([x, -8.0, -26.0, 0.0]);
        }
        let n = origins.len();
        let mut cull = Cull::new(&device, wgpu::TextureFormat::Rgba8Unorm, DepthTest::Early)
            .expect("the culling pass");
        cull.always = true;
        cull.begin(&device);
        for i in 0..n {
            let mesh = [geometry[0] - 0.5, geometry[1] + 0.5];
            let test = cull
                .deferred(i, i as u32, 1, 6, section_box(Some(mesh)))
                .expect("a test");
            cull.place(test, 0, i as u32, 1);
        }
        let phase2: Vec<[u32; 5]> = (0..n as u32).map(|i| [6, 0, 0, 0, i]).collect();
        let storage = |label, contents: &[u8], usage| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(label),
                contents,
                usage,
            })
        };
        let origins_buffer = storage(
            "origins",
            bytemuck::cast_slice(&origins),
            wgpu::BufferUsages::STORAGE,
        );
        let globals = storage(
            "globals",
            bytemuck::bytes_of(&glam::Mat4::IDENTITY.to_cols_array()),
            wgpu::BufferUsages::UNIFORM,
        );
        let mut uploads = super::super::upload::Uploads::new(&device);
        let mut encoder = device.create_command_encoder(&Default::default());
        cull.upload(
            &device,
            &mut uploads,
            &mut encoder,
            &phase2,
            &origins_buffer,
            &globals,
            Some(pack),
        );
        let test = cull.pack_test().expect("boxes to test");
        // The pack's geometry: the walls (a box each, in camera-relative blocks), then the
        // sections' geometry.
        let walls = [
            [[-60.0, -60.0, -31.0, 0.0], [-3.0, 60.0, -30.0, 0.0]],
            [[3.0, -60.0, -31.0, 0.0], [60.0, 6.0, -30.0, 0.0]],
        ];
        let sections: Vec<[[f32; 4]; 2]> = origins
            .iter()
            .map(|o| {
                let o = glam::Vec3::from_slice(o);
                [(o + geometry[0]).extend(0.0), (o + geometry[1]).extend(0.0)]
                    .map(|v| v.to_array())
            })
            .collect();
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Pack geometry"),
            source: wgpu::ShaderSource::Wgsl(PACK_GEOMETRY.into()),
        });
        let pipeline = |fragment: Option<&str>| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("Pack geometry"),
                layout: None,
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: Default::default(),
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: wgpu::TextureFormat::Depth32Float,
                    depth_write_enabled: Some(fragment.is_none()),
                    depth_compare: Some(wgpu::CompareFunction::LessEqual),
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample: Default::default(),
                fragment: fragment.map(|entry| wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let (walls_pipeline, seen_pipeline) = (pipeline(None), pipeline(Some("fs_seen")));
        let seen = storage(
            "seen",
            &vec![0u8; n * 4],
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        );
        let walls_buffer = storage(
            "walls",
            bytemuck::cast_slice(&walls),
            wgpu::BufferUsages::STORAGE,
        );
        let sections_buffer = storage(
            "sections",
            bytemuck::cast_slice(&sections),
            wgpu::BufferUsages::STORAGE,
        );
        // The pack's `gbufferProjection * gbufferModelView`, which `PACK_GEOMETRY` fixes up
        // itself; the marks are bound for `seen_pipeline`.
        let group = |pipeline: &wgpu::RenderPipeline, jitter: [f32; 2], boxes: &wgpu::Buffer| {
            let mut u = (projection * view).to_cols_array().to_vec();
            u.extend([jitter[0], jitter[1], 0.0, 0.0]);
            let uniform = storage("u", bytemuck::cast_slice(&u), wgpu::BufferUsages::UNIFORM);
            let layout = pipeline.get_bind_group_layout(0);
            let mut entries = vec![
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: uniform.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: boxes.as_entire_binding(),
                },
            ];
            if std::ptr::eq(pipeline, &seen_pipeline) {
                entries.push(wgpu::BindGroupEntry {
                    binding: 2,
                    resource: seen.as_entire_binding(),
                });
            }
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &layout,
                entries: &entries,
            })
        };
        let depth = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("Pack depth"),
                size: wgpu::Extent3d {
                    width: SIZE,
                    height: SIZE,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Depth32Float,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            })
            .create_view(&Default::default());
        let depth_pass = |encoder: &mut wgpu::CommandEncoder, load| {
            encoder
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: None,
                    color_attachments: &[],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &depth,
                        depth_ops: Some(wgpu::Operations {
                            load,
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: None,
                    }),
                    ..Default::default()
                })
                .forget_lifetime()
        };
        // Phase 1: the walls; then the test against their depth.
        {
            let mut rp = depth_pass(&mut encoder, wgpu::LoadOp::Clear(1.0));
            rp.set_pipeline(&walls_pipeline);
            rp.set_bind_group(0, &group(&walls_pipeline, [0.0; 2], &walls_buffer), &[]);
            rp.draw(0..36, 0..walls.len() as u32);
        }
        test.draw(&mut depth_pass(&mut encoder, wgpu::LoadOp::Load));
        // What the pack draws of each section, jittered up to a pixel each way.
        let pixel = 2.0 / SIZE as f32;
        for jitter in [[0.0, 0.0], [1.0, 1.0], [-1.0, -1.0], [1.0, -1.0], [-1.0, 1.0]] {
            let mut rp = depth_pass(&mut encoder, wgpu::LoadOp::Load);
            rp.set_pipeline(&seen_pipeline);
            let jitter = [jitter[0] * pixel, jitter[1] * pixel];
            rp.set_bind_group(0, &group(&seen_pipeline, jitter, &sections_buffer), &[]);
            rp.draw(0..36, 0..n as u32);
        }
        cull.end(&device, &mut encoder);
        let read = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: n as u64 * 4,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        encoder.copy_buffer_to_buffer(&seen, 0, &read, 0, n as u64 * 4);
        uploads.finish(&encoder);
        queue.submit([encoder.finish()]);
        (cull.submitted().expect("a readback"))();
        read.slice(..).map_async(wgpu::MapMode::Read, |r| r.unwrap());
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        let drawn: Vec<u32> =
            bytemuck::pod_collect_to_vec(&read.slice(..).get_mapped_range().unwrap());
        // The next frame takes the results in.
        cull.begin(&device);
        let (mut in_sight, mut hidden) = (0, 0);
        for (i, &drawn) in drawn.iter().enumerate() {
            let tested_seen = cull.first(i as u32);
            assert!(
                drawn == 0 || tested_seen,
                "section {i} at {:?} draws but its box was not seen",
                origins[i]
            );
            in_sight += usize::from(drawn != 0);
            hidden += usize::from(!tested_seen);
        }
        eprintln!("{n} sections: {in_sight} in sight, {hidden} left out");
        assert!(in_sight >= 8, "the scene shows sections ({in_sight})");
        assert!(hidden >= n / 3, "the walls hide sections ({hidden} of {n})");
    }
}
