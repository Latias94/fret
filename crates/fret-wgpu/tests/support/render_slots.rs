use fret_core::{
    NodeKind, NodeStyle, UiTree,
    paint::{PaintCache, extract_draw_list},
    text::TextLayoutCache,
};
use fret_render::{DrawList, Isolation, Rect};
use fret_wgpu::{RenderError, RenderSlotCall, UiRenderPass, WgpuUiRenderer};
use wgpu::util::DeviceExt;

use super::{
    GREEN, RED, SIDE, SURFACE, TARGET, at, headless_gpu, pipeline, projection, read_pixels,
    record_pixels, spawn_bounded_child,
};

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
fn world_space_render_slot_rotated_into_yz_plane_is_not_culled_before_camera_projection() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    let bounds = Rect::new(30.0, 10.0, 20.0, 20.0);
    // Rotate 90 degrees around Y about x = 40 so the slot lies in the x = 40 YZ plane.
    // X axis -> (0, 0, -1), Y axis -> (0, 1, 0), Z axis -> (1, 0, 0), mapping (40, y, 0) -> (40, y, 0).
    let rotate_y_90 = [
        [0.0, 0.0, -1.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [1.0, 0.0, 0.0, 0.0],
        [40.0, 0.0, 40.0, 1.0],
    ];
    list.push_transform(rotate_y_90);
    list.push(fret_render::DrawCmd::RenderSlot { id: 9, bounds });
    list.push(fret_render::DrawCmd::PopTransform);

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
    renderer
        .prepare(&mut state, &queue, &list, TARGET, world)
        .unwrap();

    // Orthographic camera looking along X: maps world Z -> NDC X and world Y -> NDC Y.
    let view_proj = [
        [0.0, 0.0, 0.0, 0.0],
        [0.0, -2.0 / SIDE as f32, 0.0, 0.0],
        [2.0 / SIDE as f32, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.5, 1.0],
    ];
    let mut encoder = device.create_command_encoder(&Default::default());
    let mut calls = Vec::new();
    let _readback = record_pixels(&device, &mut encoder, TARGET, None, |pass| {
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
    assert!(
        calls[0].scissor_px[2] > 0 && calls[0].scissor_px[3] > 0,
        "expected visible scissor, got {:?}",
        calls[0].scissor_px
    );
}
