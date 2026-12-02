//! Texture Filtering's RGSS (terrain.wgsl's `RGSS_TAPS`, `rgss_level` and `rgss_taps`).
use crate::gfx::wgsl_prefix;

/// A sprite texel at 16 texels a sprite, the UV distance the gradients below count in.
const TEXEL: f32 = 1.0 / 16.0;

/// For each screen gradient pair, as the GPU works it out: x `rgss_level`, yz the case's
/// `RGSS_TAPS` entry (case index modulo 4).
fn footprints(cases: &[([f32; 2], [f32; 2])]) -> Option<Vec<[f32; 4]>> {
    let (_, device, queue) = crate::gfx::test_gpu::optional_device()?;
    let rgss = wgsl_prefix::section(
        wgsl_prefix::TERRAIN,
        "const RGSS_TAPS",
        "// sampleRGSS's taps, each",
    );
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("RGSS level and taps"),
        source: wgpu::ShaderSource::Wgsl(
            format!(
                "{rgss}\n{}",
                r#"
@group(0) @binding(0) var<storage, read> cases: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read_write> out: array<vec4<f32>>;
@compute @workgroup_size(1) fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let c = cases[id.x];
    var taps = RGSS_TAPS;
    out[id.x] = vec4(rgss_level(c.xy, c.zw, 1.0 / 16.0), taps[id.x & 3u], 0.0);
}
"#
            )
            .into(),
        ),
    });
    let input: Vec<[f32; 4]> = cases
        .iter()
        .map(|(du, dv)| [du[0], du[1], dv[0], dv[1]])
        .collect();
    let size = (input.len() * 16) as u64;
    let buffer = |usage| {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size,
            usage,
            mapped_at_creation: false,
        })
    };
    let cases_buffer = buffer(wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST);
    queue.write_buffer(&cases_buffer, 0, bytemuck::cast_slice(&input));
    let out = buffer(wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC);
    let read = buffer(wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST);
    let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: None,
        layout: None,
        module: &shader,
        entry_point: Some("main"),
        compilation_options: Default::default(),
        cache: None,
    });
    let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &pipeline.get_bind_group_layout(0),
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: cases_buffer.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: out.as_entire_binding(),
            },
        ],
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_compute_pass(&Default::default());
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &group, &[]);
        pass.dispatch_workgroups(input.len() as u32, 1, 1);
    }
    encoder.copy_buffer_to_buffer(&out, 0, &read, 0, size);
    queue.submit([encoder.finish()]);
    read.slice(..).map_async(wgpu::MapMode::Read, |r| r.unwrap());
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    let range = read.slice(..).get_mapped_range().unwrap();
    Some(bytemuck::pod_collect_to_vec(&range[..]))
}

/// RGSS is vanilla's sampleRGSS (texture_sampling.glsl): its four rotated-grid taps, in
/// full-size texels from the UV, at the level of the gradients' geometric mean. A two-tap
/// footprint along the longer gradient was tried in its place and still looked grainy on the
/// Switch (rc038).
#[test]
fn rgss_takes_vanillas_taps_at_vanillas_level() {
    let _gpu = crate::gfx::test_gpu::lock();
    let rotate = |v: [f32; 2], len: f32| [v[0] * len, v[1] * len];
    let cases = [
        // facing the surface: two texels a pixel both ways
        ([2.0 * TEXEL, 0.0], [0.0, 2.0 * TEXEL]),
        // 16:1 on a slant, the longer gradient diagonal
        ([TEXEL, 0.0], rotate([0.6, 0.8], 16.0 * TEXEL)),
        // 6:1, the longer gradient the horizontal one
        (rotate([0.8, -0.6], 3.0 * TEXEL), [0.0, 0.5 * TEXEL]),
        // magnified texels: level 0
        ([0.25 * TEXEL, 0.0], [0.0, 0.25 * TEXEL]),
    ];
    let Some(got) = footprints(&cases) else {
        eprintln!("skipped: no GPU adapter");
        return;
    };
    // texture_sampling.glsl's offsets, in order.
    let vanilla_taps = [[0.125, 0.375], [-0.125, -0.375], [0.375, -0.125], [-0.375, 0.125]];
    let length = |v: [f32; 2]| v[0].hypot(v[1]);
    for (i, ((du, dv), got)) in cases.iter().zip(&got).enumerate() {
        let (a, b) = (length(*du), length(*dv));
        // mipLevelExact = max(0, log2(sqrt(minDerivative * maxDerivative) / minPixelSize))
        let level = ((a.min(b) * a.max(b)).sqrt() / TEXEL).log2().max(0.0);
        let expected = [level, vanilla_taps[i][0], vanilla_taps[i][1]];
        for (g, e) in got.iter().zip(expected) {
            assert!(
                (g - e).abs() < 1e-4,
                "du {du:?} dv {dv:?}: got {got:?}, expected {expected:?}"
            );
        }
    }
    // The 16:1 slant: level 2, a level finer than half the longer gradient's.
    assert!((got[1][0] - 2.0).abs() < 1e-4, "{:?}", got[1]);
}

/// UAM, deko3d's compiler, keeps naga's GLSL loops as loops, one texture fetch per pass: the
/// four-tap loop RGSS once was made it the Switch's slowest Texture Filtering by far.
#[test]
fn rgss_taps_are_written_out() {
    fn loops(block: &naga::Block) -> bool {
        block.iter().any(|statement| match statement {
            naga::Statement::Loop { .. } => true,
            naga::Statement::Block(inner) => loops(inner),
            naga::Statement::If { accept, reject, .. } => loops(accept) || loops(reject),
            naga::Statement::Switch { cases, .. } => cases.iter().any(|c| loops(&c.body)),
            _ => false,
        })
    }
    let module = naga::front::wgsl::parse_str(&super::terrain_shader()).unwrap();
    for name in ["sample_rgss", "rgss_taps", "rgss_level"] {
        let (_, function) = module
            .functions
            .iter()
            .find(|(_, f)| f.name.as_deref() == Some(name))
            .unwrap_or_else(|| panic!("terrain.wgsl has {name}"));
        assert!(!loops(&function.body), "{name} loops");
    }
}
