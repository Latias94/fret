use super::{
    ClipShape, Color, Corners, DrawCmd, DrawList, MaterialDesc, MaterialId, QUAD_SHADER_PRELUDE,
    Rect, SIDE, SURFACE, TARGET, WgpuUiRenderer, at,
    canvas::{PathBuilder, StrokeMesh, StrokeOptions, StrokePaint},
    headless_gpu, pipeline, read_pixels, record_pixels,
};
use fret_render::Affine2d;

const SHADER: &str = r"
@group(1) @binding(0) var<storage, read> mesh_words: array<u32>;

struct WireVertex {
    @builtin(position) position: vec4<f32>,
    @location(0) point: vec2<f32>,
    @location(2) surface_position: vec4<f32>,
    @location(3) @interpolate(flat) instance: u32,
    @location(4) color: vec4<f32>,
}

fn mesh_float(word: u32) -> f32 {
    return bitcast<f32>(mesh_words[word]);
}

@vertex fn vs_main(@builtin(vertex_index) vertex: u32, @builtin(instance_index) instance: u32) -> WireVertex {
    let item = fret_instances[instance];
    let base_index = item.payload[0u].x;
    let offset = 6u * mesh_words[base_index + vertex];
    let point = vec2<f32>(mesh_float(offset), mesh_float(offset + 1u));
    let color = vec4<f32>(mesh_float(offset + 2u), mesh_float(offset + 3u),
                          mesh_float(offset + 4u), mesh_float(offset + 5u));
    let frame = fret_vertex(point, vec2<f32>(0.0), instance);
    return WireVertex(frame.position, frame.point, frame.surface_position, instance, color);
}

@fragment fn fs_main(input: WireVertex) -> @location(0) vec4<f32> {
    let frame = FretVertex(input.position, input.point, vec2<f32>(0.0), input.surface_position, input.instance);
    let item = fret_instances[input.instance];
    let coverage = fret_clip_coverage(frame, item.clip);
    return fret_target_color(input.color * (coverage * fret_material_opacity(item)));
}
";

fn shader_source() -> String {
    format!("{QUAD_SHADER_PRELUDE}\n{SHADER}")
}

#[test]
fn feathered_wire_shader_validates_without_an_adapter() {
    use wgpu::naga::{
        front::wgsl,
        valid::{Capabilities, ValidationFlags, Validator},
    };

    let source = shader_source();
    let module = wgsl::parse_str(&source)
        .unwrap_or_else(|error| panic!("{}", error.emit_to_string(&source)));
    Validator::new(ValidationFlags::all(), Capabilities::default())
        .validate(&module)
        .unwrap_or_else(|error| panic!("{}", error.emit_to_string(&source)));
}

#[test]
fn warmed_feathered_wire_batch_and_upload_allocate_nothing() {
    use super::canvas::{GradientRamp, StrokeDash};
    use fret_render::{StrokeLineCap, StrokeLineJoin};

    let mut builder = PathBuilder::new();
    let mut mesh = StrokeMesh::new();
    let mut list = DrawList::new();
    let mut bytes = Vec::new();
    let mut ramp = GradientRamp::new(super::RED, super::BLUE).unwrap();
    let middle = ramp.add_stop(0.5).unwrap();
    assert!(ramp.set_color(middle, super::GREEN));
    let options = StrokeOptions {
        paint: StrokePaint::Ramp(&ramp),
        line_cap: StrokeLineCap::Round,
        line_join: StrokeLineJoin::Round,
        dash: Some(StrokeDash {
            dash_len: 13.0,
            gap_len: 7.0,
            phase: 4.0,
        }),
        ..Default::default()
    };
    let mut frame = || {
        builder
            .clear()
            .move_to([10.0, 10.0])
            .cubic_to([110.0, 20.0], [0.0, 90.0], [80.0, 80.0]);
        mesh.clear();
        list.clear();
        bytes.clear();
        for _ in 0..32 {
            assert!(mesh.append_path(builder.as_path(), options, 1.0, 0.1, None));
        }
        mesh.append_vertex_bytes(&mut bytes);
        let base_index = u32::try_from(bytes.len() / size_of::<u32>()).unwrap();
        mesh.append_index_bytes(&mut bytes);
        assert!(mesh.emit_vertex_pulled_material(&mut list, MaterialId(1), base_index, 1.0));
    };
    frame();
    let allocations = allocation_counter::measure(frame);
    assert_eq!((allocations.count_total, allocations.bytes_total), (0, 0));
}

#[test]
fn thousand_animated_feathered_wires_use_one_vertex_pulled_draw_and_no_atlas() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let storage_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("wire mesh storage"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: true },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }],
    });
    let material = register(&device, &mut renderer, &storage_layout);
    let mut buffer: Option<wgpu::Buffer> = None;
    let mut upload = Vec::new();
    let mut list = DrawList::new();
    let mut path = PathBuilder::new();
    let mut mesh = StrokeMesh::new();
    let viewport = Rect::new(0.0, 0.0, SIDE as f32, SIDE as f32);
    let clip = ClipShape::new(Rect::new(12.0, 12.0, 104.0, 104.0), Corners::all(20.0));
    let transform = Affine2d::from_cols([1.0, 0.0], [0.0, 1.0], [2.0, 1.0]);

    for frame in 0..3 {
        mesh.clear();
        list.clear();
        upload.clear();
        let row = 18 + 4 * frame;
        let center = row as f32;
        for wire in 0..1000 {
            let wave = (frame as f32 * 0.8 + wire as f32).sin();
            let (cubic, options) = match wire {
                0 => (
                    [
                        [2.0, center],
                        [28.0 + 5.0 * wave, center],
                        [82.0, center],
                        [122.0, center],
                    ],
                    StrokeOptions {
                        width: 4.5,
                        paint: StrokePaint::Gradient {
                            start: super::RED,
                            end: super::BLUE,
                        },
                        ..Default::default()
                    },
                ),
                999 => (
                    [
                        [20.0, 106.0],
                        [40.0, 106.0 + 6.0 * wave],
                        [80.0, 106.0 - 6.0 * wave],
                        [100.0, 106.0],
                    ],
                    StrokeOptions {
                        width: 3.0,
                        paint: StrokePaint::Solid(super::GREEN),
                        ..Default::default()
                    },
                ),
                _ => {
                    let left = 13.0 + (wire % 36) as f32 * 2.8;
                    let top = 40.0 + (wire / 36) as f32 * 2.2;
                    (
                        [
                            [left, top],
                            [left + 2.0, top + wave],
                            [left + 0.6, top + 0.7 - wave],
                            [left + 2.6, top + 1.2],
                        ],
                        StrokeOptions {
                            width: 0.6,
                            paint: StrokePaint::Solid(Color::WHITE),
                            ..Default::default()
                        },
                    )
                }
            };
            let [start, first, second, end] = cubic;
            path.clear().move_to(start).cubic_to(first, second, end);
            assert!(mesh.append_path(path.as_path(), options, 1.0, 0.08, Some(viewport)));
        }

        mesh.append_vertex_bytes(&mut upload);
        let base_index = u32::try_from(upload.len() / size_of::<u32>()).unwrap();
        mesh.append_index_bytes(&mut upload);
        if buffer
            .as_ref()
            .is_none_or(|buffer| buffer.size() < upload.len() as u64)
        {
            let grown = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("animated wires"),
                size: upload.len().next_power_of_two() as u64,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &storage_layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: grown.as_entire_binding(),
                }],
            });
            assert!(renderer.set_material_bind_group(material, TARGET, 1, group));
            buffer = Some(grown);
        }
        queue.write_buffer(buffer.as_ref().unwrap(), 0, &upload);
        list.push(DrawCmd::PushClip(clip));
        list.push_transform(transform.matrix());
        assert!(mesh.emit_vertex_pulled_material(&mut list, material, base_index, 0.8));
        list.push(DrawCmd::PopTransform);
        list.push(DrawCmd::PopClip);

        let stats = renderer
            .prepare(&mut state, &queue, &list, TARGET, SURFACE)
            .unwrap();
        assert_eq!(stats.custom_materials, 1);
        assert!(stats.draw_calls <= 8);
        assert_eq!(stats.draw_calls, 1);
        assert_eq!(
            (stats.atlas_rasterizations, stats.atlas_upload_bytes),
            (0, 0)
        );
        let mut encoder = device.create_command_encoder(&Default::default());
        let readback = record_pixels(&device, &mut encoder, TARGET, None, |pass| {
            renderer
                .render_screen(&state, &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]))
                .unwrap();
        });
        let pixels = read_pixels(&device, queue.submit([encoder.finish()]), &readback);
        let row = row + 1;
        let first = at(&pixels, 32, row);
        let last = at(&pixels, 96, row);
        assert!(first[0] > first[2] + 75 && last[2] > last[0] + 75);
        assert!(first[3].abs_diff(204) <= 1 && last[3].abs_diff(204) <= 1);
        assert!(at(&pixels, 64, row + 2)[3].abs_diff(51) <= 2);
        assert_eq!(at(&pixels, 64, row + 3), [0; 4]);
        assert_eq!(at(&pixels, 8, row), [0; 4]);
        assert!(at(&pixels, 62, 107)[1] > 175);
        if frame == 0 {
            assert_eq!(at(&pixels, 12, row), [0; 4]);
        }
        if frame > 0 {
            assert_eq!(at(&pixels, 64, row - 4), [0; 4]);
        }
    }
}

fn register(
    device: &wgpu::Device,
    renderer: &mut WgpuUiRenderer,
    storage: &wgpu::BindGroupLayout,
) -> MaterialId {
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[Some(renderer.material_layout()), Some(storage)],
        immediate_size: 0,
    });
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("feathered wire shader"),
        source: wgpu::ShaderSource::Wgsl(shader_source().into()),
    });
    renderer.register_material(
        "@test/feathered-wires",
        MaterialDesc {
            target: TARGET,
            pipeline: pipeline(
                device,
                &layout,
                &module,
                TARGET,
                wgpu::PrimitiveTopology::TriangleList,
                wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING,
            ),
            shader_clipped: true,
            batchable: false,
            extra_layouts: [Some(storage), None, None],
        },
    )
}
