use fret_core::{
    NodeKind, NodeStyle, UiTree,
    behaviors::{Curve, MotionProperty, TransitionSpec},
    paint::{PaintCache, extract_draw_list},
    text::TextLayoutCache,
};
use fret_render::{ClipShape, DrawCmd, DrawList, Isolation, Rect, SnapMode, font_resolver};
use fret_wgpu::{
    BackdropSource, FrameRingUpload, RenderError, RenderSlotCall, StagingRing, UiRenderPass,
    WgpuUiRenderer,
};
use wgpu::util::DeviceExt;

use super::{
    BLUE, GREEN, RED, SIDE, SURFACE, TARGET, at, headless_gpu, pipeline, projection, quad,
    read_pixels, record_pixels, spawn_bounded_child,
};

#[test]
fn glide_keeps_the_only_inline_slot_of_a_translucent_container_in_the_root_pass() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.opacity = 0.5),
    );
    let bounds = Rect::new(0.0, 0.0, 64.0, 64.0);
    tree.node_mut(root).unwrap().set_bounds(bounds).unwrap();
    spawn_bounded_child(
        &mut tree,
        root,
        NodeKind::RenderSlot { id: 8 },
        bounds,
        NodeStyle::default(),
    );
    assert!(tree.set_screen_pixel_grid(root, 1.0, [0.0; 2]));
    tree.set_transitions(
        root,
        &[(
            MotionProperty::TranslateX,
            TransitionSpec {
                duration: 1.0,
                curve: Curve::Linear,
            },
        )],
    );
    assert!(
        tree.node_mut(root)
            .unwrap()
            .apply_property("translate-x", &1.0_f64.into())
    );
    assert!(tree.tick_animations(0.5));
    let mut list = DrawList::new();
    extract_draw_list(
        &tree,
        root,
        &mut TextLayoutCache::new(),
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    assert!(list.commands().iter().any(|cmd| matches!(*cmd, DrawCmd::PushTransform(id) if list.transform_snap(id) == Some(SnapMode::Preserve))));
    assert!(
        list.commands()
            .iter()
            .any(|cmd| matches!(*cmd, DrawCmd::RenderSlot { id: 8, .. }))
    );
    assert!(
        !list
            .commands()
            .iter()
            .any(|cmd| matches!(*cmd, DrawCmd::PushLayer { .. }))
    );
    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    assert_eq!(stats.layer_pass_count, 0);
}

#[test]
fn backdrop_replays_only_the_slot_prefix_and_preserves_scissor_and_scene_source() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut ring = StagingRing::new(&device);
    let target = TARGET.with_depth_format(wgpu::TextureFormat::Depth32Float);
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: None,
        source: wgpu::ShaderSource::Wgsl(
            r"
            @vertex fn vs_main(@builtin(vertex_index) vertex: u32) -> @builtin(position) vec4<f32> {
                let uv = vec2<f32>(f32((vertex << 1u) & 2u), f32(vertex & 2u));
                return vec4<f32>(uv * 2.0 - 1.0, 0.0, 1.0);
            }
            @fragment fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
                return vec4<f32>(f32(u32(position.x) % 4u < 2u), 0.0, 0.0, 1.0);
            }
        "
            .into(),
        ),
    });
    let layout = device.create_pipeline_layout(&Default::default());
    let [screen, prefix] = [target, target.backdrop_prefix()].map(|key| {
        pipeline(
            &device,
            &layout,
            &shader,
            key,
            wgpu::PrimitiveTopology::TriangleList,
            wgpu::BlendState::REPLACE,
        )
    });
    let mut list = DrawList::new();
    let full = Rect::new(0.0, 0.0, SIDE as f32, SIDE as f32);
    list.push(DrawCmd::PushClip(ClipShape::new(
        Rect::new(8.0, 12.0, 72.0, 104.0),
        Default::default(),
    )));
    list.push(DrawCmd::RenderSlot {
        id: 1,
        bounds: full,
    });
    list.push(DrawCmd::PopClip);
    list.push(DrawCmd::BackdropBlur {
        bounds: Rect::new(8.0, 32.0, 104.0, 64.0),
        corners: Default::default(),
        radius: 8.0,
        opacity: 1.0,
        saturation: 1.0,
    });
    list.push(DrawCmd::RenderSlot {
        id: 2,
        bounds: Rect::new(96.0, 100.0, 16.0, 16.0),
    });
    let viewport = [0.0, 0.0, SIDE as f32, SIDE as f32, 0.0, 1.0];
    let scissor = [24, 4, 100, 120];

    let scene = super::texture(
        &device,
        SIDE,
        SIDE,
        target.color_format(),
        wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
    );
    let seed = [0, 0, 255, 255].repeat((SIDE * SIDE) as usize);
    super::put(&queue, &scene, &seed);
    let mut upload = device.create_command_encoder(&Default::default());
    ring.begin_frame().unwrap();
    let token = renderer
        .prepare_with_ring(
            &mut state,
            &list,
            target,
            SURFACE,
            &font_resolver(|_| None),
            FrameRingUpload {
                encoder: &mut upload,
                ring: &mut ring,
            },
        )
        .unwrap();
    ring.finish(&mut upload).unwrap();
    token.submitted(&queue.submit([upload.finish()]));

    let mut captured = Vec::new();
    let mut draw_slot = |slot: RenderSlotCall, pass: &mut wgpu::RenderPass<'_>| {
        captured.push(slot);
        pass.set_pipeline(if slot.backdrop_prefix {
            &prefix
        } else {
            &screen
        });
        pass.draw(0..3, 0..1);
    };
    for (scene, abandon) in [(Some(&scene), true), (Some(&scene), false), (None, false)] {
        let mut encoder = device.create_command_encoder(&Default::default());
        let source = scene.map_or(
            BackdropSource::Clear(wgpu::Color::TRANSPARENT),
            BackdropSource::Copy,
        );
        ring.begin_frame().unwrap();
        let prepass = renderer
            .prepare_layers_with_ring_and_slots(
                &mut state,
                FrameRingUpload {
                    encoder: &mut encoder,
                    ring: &mut ring,
                },
                [SIDE; 2],
                (viewport, scissor),
                source,
                &mut draw_slot,
            )
            .unwrap();
        if abandon {
            drop(prepass);
            drop(encoder);
            ring.abort_frame();
            continue;
        }
        let readback =
            super::record_pixels_from_scene(&device, &mut encoder, target, None, scene, |pass| {
                renderer
                    .render_screen_with_slots(
                        prepass.state(),
                        &mut UiRenderPass::new(pass, [SIDE; 2]).with_scissor(scissor),
                        &mut draw_slot,
                    )
                    .unwrap();
            });
        ring.finish(&mut encoder).unwrap();
        let submission = queue.submit([encoder.finish()]);
        prepass.submitted(&submission);
        let pixels: Vec<[u8; 4]> = read_pixels(&device, submission, &readback);
        let backdrop = if scene.is_some() {
            [0, 0, 255, 255]
        } else {
            [0; 4]
        };
        assert_eq!(at(&pixels, 20, 64), backdrop);
        assert_eq!(at(&pixels, 104, 64), backdrop);
        assert_eq!(at(&pixels, 48, 25), [255, 0, 0, 255]);
        assert_eq!(at(&pixels, 50, 25), [0, 0, 0, 255]);
        for column in 48..52 {
            let [red, green, blue, alpha] = at(&pixels, column, 64);
            assert!(
                (118..=137).contains(&red),
                "blurred stripe at {column}: {red}"
            );
            assert_eq!([green, blue, alpha], [0, 0, 255]);
        }
        let edge_blue = at(&pixels, 78, 64)[2];
        if scene.is_some() {
            assert!(
                (10..=230).contains(&edge_blue),
                "copy source did not contribute to blur: {edge_blue}"
            );
        } else {
            assert_eq!(edge_blue, 0);
        }
        if let Some(dir) = std::env::var_os("FRET_GOLDEN_ARTIFACT_DIR") {
            let dir = std::path::Path::new(&dir);
            std::fs::create_dir_all(dir).unwrap();
            let name = if scene.is_some() {
                "slot-backdrop-copy.png"
            } else {
                "slot-backdrop-clear.png"
            };
            let mut png =
                png::Encoder::new(std::fs::File::create(dir.join(name)).unwrap(), SIDE, SIDE);
            png.set_color(png::ColorType::Rgba);
            png.set_depth(png::BitDepth::Eight);
            png.write_header()
                .unwrap()
                .write_image_data(pixels.as_flattened())
                .unwrap();
        }
    }
    assert_eq!(
        captured
            .iter()
            .map(|slot| (slot.id, slot.backdrop_prefix))
            .collect::<Vec<_>>(),
        [
            (1, true),
            (1, true),
            (1, false),
            (2, false),
            (1, true),
            (1, false),
            (2, false)
        ]
    );
    for call in &captured {
        assert_eq!(
            call.target,
            if call.backdrop_prefix {
                target.backdrop_prefix()
            } else {
                target
            }
        );
        if call.id == 1 {
            assert_eq!(call.scissor_px, [24, 12, 56, 104]);
        }
    }
}

#[test]
fn render_slots_interleave_scene_draws_and_restore_ui_and_caller_state() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(root)
        .unwrap()
        .set_bounds(Rect::new(0.0, 0.0, SIDE as f32, SIDE as f32))
        .unwrap();
    let colored = |color| NodeStyle::default().with(|style| style.background = color);
    spawn_bounded_child(
        &mut tree,
        root,
        NodeKind::Box,
        Rect::new(0.0, 16.0, SIDE as f32, 88.0),
        colored(RED),
    );
    let clip = spawn_bounded_child(
        &mut tree,
        root,
        NodeKind::Box,
        Rect::new(8.0, 24.0, 68.0, 52.0),
        NodeStyle::default().with(|style| style.clip_children = true),
    );
    let first = Rect::new(12.0, 16.0, 76.0, 48.0);
    spawn_bounded_child(
        &mut tree,
        clip,
        NodeKind::RenderSlot { id: 7 },
        first,
        NodeStyle::default(),
    );
    spawn_bounded_child(
        &mut tree,
        root,
        NodeKind::Box,
        Rect::new(46.0, 42.0, 52.0, 28.0),
        colored(GREEN),
    );
    let last = Rect::new(96.0, 72.0, 32.0, 28.0);
    spawn_bounded_child(
        &mut tree,
        root,
        NodeKind::RenderSlot { id: 21 },
        last,
        NodeStyle::default(),
    );
    let mut list = DrawList::new();
    extract_draw_list(
        &tree,
        root,
        &mut TextLayoutCache::new(),
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();

    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: None,
        source: wgpu::ShaderSource::Wgsl(
            r"
            struct ScenePaint {
                color: vec4<f32>,
                rows: vec4<f32>,
            }
            @group(0) @binding(0) var<uniform> paint: ScenePaint;
            @vertex fn vs_main(@builtin(vertex_index) vertex: u32) -> @builtin(position) vec4<f32> {
                let uv = vec2<f32>(f32((vertex << 1u) & 2u), f32(vertex & 2u));
                return vec4<f32>(uv * 2.0 - 1.0, 0.0, 1.0);
            }
            @fragment fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
                if position.y < paint.rows.x || position.y >= paint.rows.y { discard; }
                return paint.color;
            }
            "
            .into(),
        ),
    });
    let bindings = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: None,
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }],
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[Some(&bindings)],
        immediate_size: 0,
    });
    let scene = pipeline(
        &device,
        &layout,
        &shader,
        TARGET,
        wgpu::PrimitiveTopology::TriangleList,
        wgpu::BlendState::REPLACE,
    );
    let scene_bindings = |color: [f32; 4], top, bottom| {
        let data = [color, [top, bottom, 0.0, 0.0]];
        let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: bytemuck::bytes_of(&data),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &bindings,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: buffer.as_entire_binding(),
            }],
        })
    };
    let before_ui = scene_bindings([0.0, 1.0, 1.0, 1.0], 4.0, 22.0);
    let after_ui = scene_bindings([1.0, 0.0, 1.0, 1.0], 104.0, 120.0);
    let slot_one = scene_bindings([0.0, 0.0, 1.0, 1.0], 0.0, SIDE as f32);
    let slot_two = scene_bindings([1.0, 1.0, 0.0, 1.0], 0.0, SIDE as f32);
    let draw_scene = |pass: &mut wgpu::RenderPass<'_>, binding: &wgpu::BindGroup| {
        pass.set_pipeline(&scene);
        pass.set_bind_group(0, binding, &[]);
        pass.draw(0..3, 0..1);
    };

    for explicit_projection in [false, true] {
        let shift = if explicit_projection { 8 } else { 0 };
        let mut view_proj = projection();
        view_proj[3][0] += 2.0 * shift as f32 / SIDE as f32;
        let mut encoder = device.create_command_encoder(&Default::default());
        let mut calls = Vec::new();
        let readback = record_pixels(&device, &mut encoder, TARGET, None, |pass| {
            pass.set_scissor_rect(16, 10, 100, 102);
            draw_scene(pass, &before_ui);
            {
                let mut ui = UiRenderPass::new(pass, [SIDE; 2]).with_scissor([16, 10, 100, 102]);
                let draw_slot = |slot: RenderSlotCall, pass: &mut wgpu::RenderPass<'_>| {
                    calls.push((slot.id, slot.bounds, slot.scissor_px));
                    let binding = match slot.id {
                        7 => &slot_one,
                        21 => &slot_two,
                        unexpected => panic!("unexpected slot {unexpected}"),
                    };
                    draw_scene(pass, binding);
                    pass.set_viewport(0.0, 0.0, 2.0, 2.0, 0.0, 1.0);
                    pass.set_scissor_rect(0, 0, 1, 1);
                };
                if explicit_projection {
                    renderer
                        .render_with_projection_and_slots(&state, &mut ui, view_proj, draw_slot)
                        .unwrap();
                } else {
                    renderer
                        .render_screen_with_slots(&state, &mut ui, draw_slot)
                        .unwrap();
                }
            }
            draw_scene(pass, &after_ui);
        });
        let first_scissor = if explicit_projection {
            [20, 24, 64, 40]
        } else {
            [16, 24, 60, 40]
        };
        assert_eq!(
            calls,
            [
                (7, first, first_scissor),
                (21, last, [96 + shift, 72, 20 - shift, 28]),
            ]
        );
        let pixels = read_pixels(&device, queue.submit([encoder.finish()]), &readback);
        let red = [255, 0, 0, 255];
        let green = [0, 255, 0, 255];
        let blue = [0, 0, 255, 255];
        for (label, x, y, expected) in [
            ("engine before UI", 20, 12, [0, 255, 255, 255]),
            ("UI over earlier engine draw", 20, 18, red),
            ("scene over background UI", 22, 30, blue),
            ("outside ancestor clip", 82 + shift, 30, red),
            ("outside slot bounds", 20, 70, red),
            ("outside caller scissor", 12, 30, [0; 4]),
            ("foreground UI over scene", 62 + shift, 50, green),
            ("foreground beyond slot scissor", 88 + shift, 62, green),
            (
                "explicit projection offsets the slot",
                78,
                30,
                if explicit_projection { blue } else { red },
            ),
            (
                "explicit projection offsets foreground UI",
                100,
                62,
                if explicit_projection { green } else { red },
            ),
            ("last slot", 106, 84, [255, 255, 0, 255]),
            ("last slot intersects caller scissor", 118, 84, [0; 4]),
            ("restored caller scissor", 106, 108, [255, 0, 255, 255]),
            ("caller scissor stays restricted", 118, 108, [0; 4]),
        ] {
            assert_eq!(
                at(&pixels, x, y),
                expected,
                "{label} at ({x}, {y}), explicit projection: {explicit_projection}"
            );
        }
    }
}

#[test]
fn render_slot_inside_an_isolated_tree_layer_is_rejected_at_prepare() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut tree = UiTree::new();
    let bounds = Rect::new(8.0, 8.0, 40.0, 40.0);
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.background = RED;
            style.isolation = Isolation::Isolate;
        }),
    );
    tree.node_mut(root).unwrap().set_bounds(bounds).unwrap();
    spawn_bounded_child(
        &mut tree,
        root,
        NodeKind::RenderSlot { id: 7 },
        bounds,
        NodeStyle::default(),
    );
    let mut list = DrawList::new();
    extract_draw_list(
        &tree,
        root,
        &mut TextLayoutCache::new(),
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    assert!(matches!(
        renderer.prepare(&mut state, &queue, &list, TARGET, SURFACE),
        Err(RenderError::RenderSlotInIsolatedLayer)
    ));
}

#[test]
fn world_space_primitives_rotated_into_yz_plane_survive_camera_projection() {
    use fret_render::{DrawCmd, TextureId, UvRect};
    use fret_wgpu::{AlphaMode, ColorTransfer, ExternalTextureDesc, TextureSamplerDesc};

    let adapter =
        pollster::block_on(wgpu::Instance::default().request_adapter(&Default::default()))
            .unwrap_or_else(|_| {
                let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
                desc.backends = wgpu::Backends::NOOP;
                desc.backend_options.noop = wgpu::NoopBackendOptions::enabled();
                pollster::block_on(wgpu::Instance::new(desc).request_adapter(&Default::default()))
                    .unwrap()
            });
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    let bounds = Rect::new(30.0, 10.0, 20.0, 20.0);
    let texture = super::texture(
        &device,
        1,
        1,
        wgpu::TextureFormat::Rgba8Unorm,
        wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    queue.write_texture(
        texture.as_image_copy(),
        &[255; 4],
        Default::default(),
        texture.size(),
    );
    let id = TextureId(1);
    renderer
        .register_external_texture(
            id,
            ExternalTextureDesc::new(
                texture.create_view(&Default::default()),
                ColorTransfer::Linear,
                AlphaMode::Premultiplied,
                TextureSamplerDesc::LINEAR,
            ),
        )
        .unwrap();
    // Rotate 90 degrees around Y about x = 40 so the slot lies in the x = 40 YZ plane.
    // X axis -> (0, 0, -1), Y axis -> (0, 1, 0), Z axis -> (1, 0, 0), mapping (40, y, 0) -> (40, y, 0).
    let rotate_y_90 = [
        [0.0, 0.0, -1.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [1.0, 0.0, 0.0, 0.0],
        [40.0, 0.0, 40.0, 1.0],
    ];
    list.push_transform(rotate_y_90);
    list.push(DrawCmd::RenderSlot { id: 9, bounds });
    list.push(quad(Rect::new(30.0, 40.0, 20.0, 20.0), RED));
    list.push(DrawCmd::Sprite {
        bounds: Rect::new(30.0, 68.0, 20.0, 20.0),
        texture: id,
        uv: UvRect::FULL,
        tint: GREEN,
        paint: None,
    });
    list.push(DrawCmd::ExternalTexture {
        bounds: Rect::new(30.0, 96.0, 20.0, 20.0),
        texture: id,
        uv: UvRect::FULL,
        tint: BLUE,
        paint: None,
    });
    list.push(DrawCmd::PopTransform);

    let world = fret_render::UiSurface::WorldSpace3D {
        width: SIDE as f32,
        height: SIDE as f32,
        pixels_per_unit: 1.0,
        model_matrix: [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ],
        raster_scale: 1.0,
    };
    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, world)
        .unwrap();
    assert_eq!(
        (
            stats.quad_instances,
            stats.sprite_instances,
            stats.external_textures
        ),
        (1, 1, 1)
    );

    // Orthographic camera looking along X: maps world Z -> NDC X and world Y -> NDC Y.
    let view_proj = [
        [0.0, 0.0, 0.0, 0.0],
        [0.0, 2.0 / SIDE as f32, 0.0, 0.0],
        [2.0 / SIDE as f32, 0.0, 0.0, 0.0],
        [0.0, 0.0, 0.5, 1.0],
    ];
    let mut encoder = device.create_command_encoder(&Default::default());
    let mut calls = Vec::new();
    let readback = record_pixels(&device, &mut encoder, TARGET, None, |pass| {
        let mut ui = UiRenderPass::new(pass, [SIDE; 2]);
        renderer
            .render_with_projection_and_slots(&state, &mut ui, view_proj, |slot, _| {
                calls.push(slot);
            })
            .unwrap();
    });
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].id, 9);
    assert_eq!(calls[0].bounds, bounds);
    assert_eq!(calls[0].scissor_px, [54, 10, 20, 20]);
    let submission = queue.submit([encoder.finish()]);
    if adapter.get_info().backend != wgpu::Backend::Noop {
        let pixels = read_pixels(&device, submission, &readback);
        assert_eq!(at(&pixels, 64, 50), [255, 0, 0, 255]);
        assert_eq!(at(&pixels, 64, 78), [0, 255, 0, 255]);
        assert_eq!(at(&pixels, 64, 106), [0, 0, 255, 255]);
        assert_eq!(at(&pixels, 80, 106), [0; 4]);
    }
}
