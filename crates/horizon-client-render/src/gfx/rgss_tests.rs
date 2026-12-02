//! Texture Filtering's RGSS (terrain.wgsl's `rgss_footprint` and `rgss_taps`).
use crate::gfx::wgsl_prefix;

/// A sprite texel at 16 texels a sprite, the UV distance the gradients below count in.
const TEXEL: f32 = 1.0 / 16.0;

/// `rgss_footprint` for each screen gradient pair, as the GPU works it out.
fn footprints(cases: &[([f32; 2], [f32; 2])]) -> Option<Vec<[f32; 4]>> {
    let (_, device, queue) = crate::gfx::test_gpu::optional_device()?;
    let footprint = wgsl_prefix::section(
        wgsl_prefix::TERRAIN,
        "fn rgss_footprint(",
        "// RGSS's two taps",
    );
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("RGSS footprint"),
        source: wgpu::ShaderSource::Wgsl(
            format!(
                "{footprint}\n{}",
                r#"
@group(0) @binding(0) var<storage, read> cases: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read_write> out: array<vec4<f32>>;
@compute @workgroup_size(1) fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let c = cases[id.x];
    out[id.x] = vec4(rgss_footprint(c.xy, c.zw, 1.0 / 16.0), 0.0);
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

/// RGSS samples at vanilla's level (sampleRGSS's: the gradients' geometric mean), its two taps
/// a quarter of the longer gradient each side of the UV: vanilla's taps, at most 3/8 of a texel
/// apart, don't span the pixel's footprint at a slant, and alias more there.
#[test]
fn rgss_taps_span_the_longer_gradient_at_vanillas_level() {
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
    let length = |v: [f32; 2]| v[0].hypot(v[1]);
    for ((du, dv), got) in cases.iter().zip(&got) {
        let (a, b) = (length(*du), length(*dv));
        let vanilla = ((a * b).sqrt() / TEXEL).log2().max(0.0);
        let major = if a >= b { du } else { dv };
        let expected = [major[0] / 4.0, major[1] / 4.0, vanilla];
        for (g, e) in got.iter().zip(expected) {
            assert!(
                (g - e).abs() < 1e-4,
                "du {du:?} dv {dv:?}: got {got:?}, expected {expected:?}"
            );
        }
    }
    // The 16:1 slant: vanilla's level 2, the taps 8 full-size texels apart along it.
    assert!((got[1][2] - 2.0).abs() < 1e-4, "{:?}", got[1]);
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
    for name in ["sample_rgss", "rgss_taps", "rgss_footprint"] {
        let (_, function) = module
            .functions
            .iter()
            .find(|(_, f)| f.name.as_deref() == Some(name))
            .unwrap_or_else(|| panic!("terrain.wgsl has {name}"));
        assert!(!loops(&function.body), "{name} loops");
    }
}
