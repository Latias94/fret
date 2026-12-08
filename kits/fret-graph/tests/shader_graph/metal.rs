use fret_canvas::{CURVE_SDF_SHADER_WGSL, SdfCurveInstance};
use fret_graph::{GraphController, GraphPaint, GraphRenderOutput, build_graph_scene};
use fret_render::{Color, DrawList, QUAD_SHADER_PRELUDE, Rect, StrokeLineCap, UiSurface};
use fret_test::golden::RgbaImage;
use fret_wgpu::{MaterialDesc, PassTargetKey, UiRenderPass, WgpuUiRenderer};
use wgpu::util::DeviceExt;

const SIZE: [u32; 2] = [512, 448];
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;
const TARGET: PassTargetKey = PassTargetKey::new(FORMAT);

pub(super) fn render_wire_budget(graph: &GraphController, shader: &str) {
    let (adapter, device, queue) = metal_device();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let storage = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("graph stroke storage"),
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
    let pipeline = wire_pipeline(
        &device,
        &renderer,
        Some(&storage),
        shader,
        wgpu::PrimitiveTopology::TriangleList,
    );
    let material = renderer.register_material(
        "@test/graph-wire",
        MaterialDesc {
            target: TARGET,
            pipeline,
            shader_clipped: true,
            batchable: false,
            extra_layouts: [Some(&storage), None, None],
        },
    );
    let mut output = GraphRenderOutput::default();
    build_graph_scene(graph, &GraphPaint::default(), material, &mut output);
    let mut upload = Vec::new();
    output.write_stroke_upload(&mut upload);
    let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("graph strokes"),
        contents: &upload,
        usage: wgpu::BufferUsages::STORAGE,
    });
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &storage,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: buffer.as_entire_binding(),
        }],
    });
    assert!(renderer.set_material_bind_group(material, TARGET, 1, bind_group));

    let mut list = DrawList::new();
    output.emit_wire_layer(&mut list, material);
    let mut state = renderer.create_pass_state();
    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, surface())
        .unwrap();
    assert_eq!(stats.custom_materials, 1);
    assert!((1..=8).contains(&stats.draw_calls));
    assert_eq!(
        (
            stats.glyph_instances,
            stats.atlas_rasterizations,
            stats.atlas_upload_bytes
        ),
        (0, 0, 0)
    );
    let pixels = read_render(&device, &queue, |pass| {
        renderer
            .render_screen(&state, &mut UiRenderPass::new(pass, SIZE))
            .unwrap();
    });
    assert!(
        pixels
            .ink_bounds(Rect::new(246.0, 85.0, 20.0, 270.0), [0; 4], 8)
            .is_some()
    );
    assert_eq!(pixels.pixel(4, 4), Some([0; 4]));
}

fn metal_device() -> (wgpu::Adapter, wgpu::Device, wgpu::Queue) {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::METAL,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let adapter =
        pollster::block_on(instance.request_adapter(&Default::default())).expect("Metal adapter");
    assert_eq!(adapter.get_info().backend, wgpu::Backend::Metal);
    let (device, queue) =
        pollster::block_on(adapter.request_device(&Default::default())).expect("Metal device");
    (adapter, device, queue)
}

fn surface() -> UiSurface {
    UiSurface::Offscreen {
        width: SIZE[0] as f32,
        height: SIZE[1] as f32,
        scale_factor: 1.0,
    }
}

#[test]
#[ignore = "requires a live Metal adapter on the host"]
fn analytic_curves_match_the_cpu_oracle_on_metal() {
    let (adapter, device, queue) = metal_device();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let shader = format!("{QUAD_SHADER_PRELUDE}\n{CURVE_SDF_SHADER_WGSL}");
    let pipeline = wire_pipeline(
        &device,
        &renderer,
        None,
        &shader,
        wgpu::PrimitiveTopology::TriangleStrip,
    );
    let material = renderer.register_material(
        "@test/analytic-curve",
        MaterialDesc {
            target: TARGET,
            pipeline,
            shader_clipped: true,
            batchable: true,
            extra_layouts: [None; 3],
        },
    );
    let curves = [
        SdfCurveInstance::new(
            [[36.0, 60.0], [120.0, 18.0], [120.0, 143.0], [206.0, 110.0]],
            5.0,
            StrokeLineCap::Round,
            Color::WHITE,
        )
        .unwrap(),
        SdfCurveInstance::new(
            [
                [40.25, 164.0],
                [80.0, 164.0],
                [100.0, 164.0],
                [130.25, 164.0],
            ],
            5.0,
            StrokeLineCap::Butt,
            Color::WHITE,
        )
        .unwrap(),
        SdfCurveInstance::new(
            [
                [40.25, 194.0],
                [80.0, 194.0],
                [100.0, 194.0],
                [130.25, 194.0],
            ],
            5.0,
            StrokeLineCap::Square,
            Color::WHITE,
        )
        .unwrap(),
        SdfCurveInstance::miter_join(
            [52.0, 226.0],
            [80.25, 226.0],
            [80.25, 256.0],
            5.0,
            2.0,
            Color::WHITE,
        )
        .unwrap(),
    ];
    let mut list = DrawList::new();
    for curve in curves {
        assert!(curve.emit(&mut list, material, 1.0));
    }
    let mut state = renderer.create_pass_state();
    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, surface())
        .unwrap();
    assert_eq!((stats.custom_materials, stats.draw_calls), (4, 1));
    let pixels = read_render(&device, &queue, |pass| {
        renderer
            .render_screen(&state, &mut UiRenderPass::new(pass, SIZE))
            .unwrap();
    });
    if let Some(dir) = std::env::var_os("FRET_GOLDEN_ARTIFACT_DIR") {
        pixels
            .save_png(&std::path::PathBuf::from(dir).join("wave6-analytic-curves.png"))
            .unwrap();
    }
    let mut aa_samples = 0;
    for curve in curves {
        let bounds = curve.bounds(1.0).unwrap();
        for column in bounds.x.floor() as u32..(bounds.x + bounds.width).ceil() as u32 {
            for row in bounds.y.floor() as u32..(bounds.y + bounds.height).ceil() as u32 {
                let coverage = curve.coverage([column as f32 + 0.5, row as f32 + 0.5], 1.0);
                let observed = f32::from(pixels.pixel(column, row).unwrap()[3]) / 255.0;
                if coverage > 0.05 && coverage < 0.95 {
                    aa_samples += 1;
                }
                assert!(
                    (observed - coverage).abs() < 0.04,
                    "({column}, {row}): Metal {observed}, CPU {coverage}"
                );
            }
        }
    }
    assert!(aa_samples > 100);
}

fn wire_pipeline(
    device: &wgpu::Device,
    renderer: &WgpuUiRenderer,
    storage: Option<&wgpu::BindGroupLayout>,
    shader: &str,
    topology: wgpu::PrimitiveTopology,
) -> wgpu::RenderPipeline {
    let layouts = [Some(renderer.material_layout()), storage];
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &layouts[..if storage.is_some() { 2 } else { 1 }],
        immediate_size: 0,
    });
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("graph stroke shader"),
        source: wgpu::ShaderSource::Wgsl(shader.into()),
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: None,
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs_main"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: FORMAT,
                blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: wgpu::PrimitiveState {
            topology,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    })
}

fn read_render(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    render: impl FnOnce(&mut wgpu::RenderPass<'_>),
) -> RgbaImage {
    let [width, height] = SIZE;
    let row_bytes = width * 4;
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("offscreen graph"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: u64::from(row_bytes * height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        render(&mut pass);
    }
    encoder.copy_texture_to_buffer(
        target.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row_bytes),
                rows_per_image: None,
            },
        },
        target.size(),
    );
    let submission = queue.submit([encoder.finish()]);
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    readback.map_async(wgpu::MapMode::Read, .., move |result| {
        send.send(result).unwrap()
    });
    device
        .poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: None,
        })
        .unwrap();
    receive.recv().unwrap().unwrap();
    let bytes = readback.get_mapped_range(..).unwrap().to_vec();
    RgbaImage::from_rgba8(SIZE, bytes).unwrap()
}
