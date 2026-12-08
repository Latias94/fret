use super::*;
use fret_render::{
    BlendMode, ColorMatrix, Gradient, GradientColorSpace, GradientStop, Icon, IconPath, IconStyle,
    Isolation,
};
use fret_wgpu::BackdropSource;

fn group(list: &mut DrawList, opacity: f32, blend_mode: BlendMode, bounds: Rect) {
    list.push(DrawCmd::PushLayer {
        opacity,
        blend_mode,
        bounds,
        color_matrix: None,
    });
}

fn blur(bounds: Rect, radius: f32, opacity: f32) -> DrawCmd {
    DrawCmd::BackdropBlur {
        bounds,
        corners: Corners::default(),
        radius,
        opacity,
        saturation: 1.0,
    }
}

fn read_layers<T: Pod>(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    renderer: &WgpuUiRenderer,
    state: &mut UiPassState,
    target: PassTargetKey,
) -> Vec<T> {
    let mut encoder = device.create_command_encoder(&Default::default());
    renderer
        .prepare_layers(
            state,
            &mut encoder,
            [SIDE; 2],
            BackdropSource::Clear(wgpu::Color::TRANSPARENT),
        )
        .unwrap();
    let readback = record_pixels(device, &mut encoder, target, None, |pass| {
        renderer
            .render_screen(state, &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]))
            .unwrap();
    });
    read_pixels(device, queue.submit([encoder.finish()]), &readback)
}

fn close_pixel(actual: [u8; 4], expected: [u8; 4]) {
    assert!(
        actual
            .into_iter()
            .zip(expected)
            .all(|(a, b)| a.abs_diff(b) <= 2),
        "pixel {actual:?} differs from {expected:?}"
    );
}

#[test]
fn color_matrix_filters_the_composited_group_before_opacity_and_blending() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    let color_matrix = list.push_color_matrix(ColorMatrix {
        rows: [
            [0.0, 0.0, 1.0, 0.0, 0.0],
            [0.5, 0.0, 0.0, 0.0, 0.25],
            [0.0; 5],
            [0.0, 0.0, 0.0, 0.5, 0.125],
        ],
    });
    let clipped = Rect::new(8.0, 8.0, 32.0, 16.0);
    list.push(DrawCmd::PushClip(ClipShape::new(
        clipped,
        Corners::all(8.0),
    )));
    list.push(DrawCmd::PushLayer {
        opacity: 0.5,
        blend_mode: BlendMode::SrcOver,
        bounds: clipped,
        color_matrix: Some(color_matrix),
    });
    list.push(quad(
        Rect::new(8.0, 8.0, 24.0, 16.0),
        RED.modulate_alpha(0.5),
    ));
    list.push(quad(
        Rect::new(16.0, 8.0, 24.0, 16.0),
        BLUE.modulate_alpha(0.5),
    ));
    list.push(DrawCmd::PopLayer);
    list.push(DrawCmd::PopClip);
    let multiply = Rect::new(48.0, 8.0, 16.0, 16.0);
    list.push(quad(multiply, Color::from_linear(0.5, 0.5, 0.5, 1.0)));
    let color_matrix = list.push_color_matrix(ColorMatrix {
        rows: [
            [0.0; 5],
            [1.0, 0.0, 0.0, 0.0, 0.0],
            [0.0; 5],
            ColorMatrix::IDENTITY.rows[3],
        ],
    });
    list.push(DrawCmd::PushLayer {
        opacity: 1.0,
        blend_mode: BlendMode::Multiply,
        bounds: multiply,
        color_matrix: Some(color_matrix),
    });
    list.push(quad(multiply, RED));
    list.push(DrawCmd::PopLayer);

    renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    let pixels = read_layers(&device, &queue, &renderer, &mut state, TARGET);
    close_pixel(at(&pixels, 12, 16), [0, 36, 0, 48]);
    close_pixel(at(&pixels, 24, 16), [43, 27, 0, 64]);
    close_pixel(at(&pixels, 36, 16), [48, 12, 0, 48]);
    close_pixel(at(&pixels, 56, 16), [0, 128, 0, 255]);
    assert_eq!(at(&pixels, 8, 8), [0; 4]);
    assert_eq!(at(&pixels, 42, 16), [0; 4]);
}

#[test]
fn nested_filtered_scene_layers_preserve_the_underlay_and_its_padding() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    let bounds = Rect::new(24.0, 24.0, 32.0, 32.0);
    list.push(quad(Rect::new(0.0, 0.0, SIDE as f32, SIDE as f32), BLUE));
    let outer = list.push_color_matrix(ColorMatrix {
        rows: [
            [0.0; 5],
            [1.0, 0.0, 0.0, 0.0, 0.0],
            [0.0; 5],
            ColorMatrix::IDENTITY.rows[3],
        ],
    });
    let inner = list.push_color_matrix(ColorMatrix {
        rows: [
            [0.0, 0.0, 1.0, 0.0, 0.0],
            [0.0; 5],
            [0.0; 5],
            [0.0, 0.0, 0.0, 0.5, 0.0],
        ],
    });
    for color_matrix in [outer, inner] {
        list.push(DrawCmd::PushLayer {
            opacity: 0.5,
            blend_mode: BlendMode::SrcOver,
            bounds,
            color_matrix: Some(color_matrix),
        });
    }
    list.push(blur(bounds, 4.0, 0.5));
    list.push(DrawCmd::PopLayer);
    list.push(DrawCmd::PopLayer);

    renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    let pixels = read_layers(&device, &queue, &renderer, &mut state, TARGET);
    close_pixel(at(&pixels, 40, 40), [0, 16, 239, 255]);
    assert_eq!(at(&pixels, 21, 40), [0, 0, 255, 255]);
}

#[test]
fn backdrop_saturation_preserves_alpha_on_single_and_multi_sample_targets() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    let bounds = Rect::new(24.0, 24.0, 32.0, 32.0);
    list.push(quad(
        Rect::new(0.0, 0.0, SIDE as f32, SIDE as f32),
        RED.modulate_alpha(0.5),
    ));
    list.push(DrawCmd::BackdropBlur {
        bounds,
        corners: Corners::default(),
        radius: 4.0,
        opacity: 0.5,
        saturation: 0.0,
    });
    for count in [1, 4] {
        let target = TARGET.with_sample_count(count, &renderer).unwrap();
        renderer
            .prepare(&mut state, &queue, &list, target, SURFACE)
            .unwrap();
        let pixels = read_layers(&device, &queue, &renderer, &mut state, target);
        close_pixel(at(&pixels, 40, 40), [77, 14, 14, 128]);
        close_pixel(at(&pixels, 16, 40), [128, 0, 0, 128]);
    }
}

#[test]
fn overlapping_children_fade_once_with_a_nested_layer_and_clipped_overflow() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    let mut offset = IDENTITY;
    offset[3][0] = 8.0;
    list.push_transform(offset);
    list.push(DrawCmd::PushClip(ClipShape::rect(Rect::new(
        8.0, 8.0, 44.0, 40.0,
    ))));
    group(
        &mut list,
        0.5,
        BlendMode::SrcOver,
        Rect::new(8.0, 8.0, 8.0, 8.0),
    );
    list.push(quad(Rect::new(8.0, 8.0, 24.0, 32.0), RED));
    list.push(quad(Rect::new(20.0, 8.0, 40.0, 32.0), BLUE));
    group(
        &mut list,
        0.5,
        BlendMode::SrcOver,
        Rect::new(34.0, 12.0, 12.0, 12.0),
    );
    list.push(quad(Rect::new(34.0, 12.0, 12.0, 12.0), GREEN));
    list.push(DrawCmd::PopLayer);
    list.push(DrawCmd::PopLayer);
    list.push(DrawCmd::PopClip);
    list.push(DrawCmd::PopTransform);
    list.push(quad(Rect::new(12.0, 42.0, 10.0, 16.0), Color::WHITE));
    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    assert_eq!(state.layer_count(), 2);
    assert_eq!(stats.draw_calls, 5);
    let mut encoder = device.create_command_encoder(&Default::default());
    record_pixels(&device, &mut encoder, TARGET, None, |pass| {
        assert!(matches!(
            renderer.render_screen(&state, &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2])),
            Err(RenderError::LayersNotPrepared)
        ));
    });
    let pixels = read_layers(&device, &queue, &renderer, &mut state, TARGET);
    close_pixel(at(&pixels, 20, 20), [128, 0, 0, 128]);
    close_pixel(at(&pixels, 34, 20), [0, 0, 128, 128]);
    close_pixel(at(&pixels, 44, 20), [0, 64, 64, 128]);
    close_pixel(at(&pixels, 58, 20), [0, 0, 128, 128]);
    assert_eq!(at(&pixels, 60, 20), [0; 4]);
    assert_eq!(at(&pixels, 15, 48), [255; 4]);
    assert_no_upload(
        renderer
            .prepare(&mut state, &queue, &list, TARGET, SURFACE)
            .unwrap(),
    );
}

#[test]
fn empty_and_hidden_layer_subtrees_need_no_prepass() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    let panel = Rect::new(16.0, 16.0, 32.0, 32.0);
    for opacity in [1.0, 0.0, -0.5, f32::NAN] {
        list.clear();
        group(&mut list, 1.0, BlendMode::SrcOver, panel);
        group(&mut list, 1.0, BlendMode::Screen, panel);
        list.push(DrawCmd::PushClip(ClipShape::rect(Rect::new(
            0.0, 0.0, 8.0, 8.0,
        ))));
        list.push(quad(panel, BLUE));
        list.push(DrawCmd::PopClip);
        list.push(DrawCmd::PopLayer);
        group(&mut list, opacity, BlendMode::SrcOver, panel);
        group(&mut list, 1.0, BlendMode::SrcOver, panel);
        list.push(quad(panel, RED));
        list.push(blur(panel, 3.0, 1.0));
        list.push(DrawCmd::PopLayer);
        list.push(DrawCmd::PopLayer);
        list.push(DrawCmd::PopLayer);
        list.push(quad(Rect::new(72.0, 16.0, 16.0, 16.0), GREEN));
        let stats = renderer
            .prepare(&mut state, &queue, &list, TARGET, screen(1.0))
            .unwrap();
        if opacity > 0.0 {
            assert_eq!(state.backdrop_count(), 1);
            assert_eq!(state.layer_count(), 3);
            let pixels = read_layers(&device, &queue, &renderer, &mut state, TARGET);
            assert_eq!(at(&pixels, 32, 32), [255, 0, 0, 255]);
            continue;
        }
        assert_eq!(state.backdrop_count(), 0);
        assert_eq!(state.layer_count(), 0);
        assert_eq!((stats.quad_instances, stats.draw_calls), (1, 1));
        assert_eq!(stats.instance_upload_bytes, 64);
        let mut encoder = device.create_command_encoder(&Default::default());
        let readback = record_pixels(&device, &mut encoder, TARGET, None, |pass| {
            renderer
                .render_screen(&state, &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]))
                .unwrap();
        });
        let pixels = read_pixels(&device, queue.submit([encoder.finish()]), &readback);
        assert_eq!(at(&pixels, 32, 32), [0; 4]);
        assert_eq!(at(&pixels, 80, 24), [0, 255, 0, 255]);
    }
}

#[test]
fn dead_layers_compact_without_splitting_live_batches() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    let panel = Rect::new(16.0, 16.0, 48.0, 32.0);
    let mut offset = IDENTITY;
    offset[3][0] = 20.0;

    list.push(quad(panel, RED));
    group(&mut list, 0.0, BlendMode::SrcOver, panel);
    list.push_transform(offset);
    list.push(DrawCmd::PushClip(ClipShape::new(panel, Corners::all(8.0))));
    group(&mut list, 1.0, BlendMode::SrcOver, panel);
    list.push(external(u32::MAX, panel, Color::WHITE));
    solid_material(&mut list, MaterialId(u32::MAX), panel, RED, 1.0);
    list.push(DrawCmd::PopLayer);
    list.push(DrawCmd::PopClip);
    list.push(DrawCmd::PopTransform);
    list.push(DrawCmd::PopLayer);

    group(&mut list, 1.0, BlendMode::Screen, panel);
    list.push(DrawCmd::PushClip(ClipShape::rect(Rect::new(
        0.0, 0.0, 8.0, 8.0,
    ))));
    group(&mut list, 1.0, BlendMode::SrcOver, panel);
    list.push(quad(panel, BLUE));
    list.push(DrawCmd::PopLayer);
    list.push(DrawCmd::PopClip);
    list.push(DrawCmd::PopLayer);
    list.push(quad(panel, GREEN));

    group(&mut list, 0.5, BlendMode::SrcOver, panel);
    group(&mut list, 1.0, BlendMode::SrcOver, panel);
    list.push(quad(panel, BLUE));
    list.push(DrawCmd::PopLayer);
    list.push(DrawCmd::PopLayer);
    list.push(quad(Rect::new(40.0, 16.0, 24.0, 32.0), RED));

    let (stats, trace) = renderer
        .prepare_with_trace(
            &mut state,
            &queue,
            &list,
            TARGET,
            SURFACE,
            &font_resolver(|_| None),
        )
        .unwrap();
    assert_eq!(
        trace
            .map(|entry| (entry.instance_start, entry.reason))
            .collect::<Vec<_>>(),
        [2, 3, 4, 5].map(|instance_start| (instance_start, BatchBreakReason::Barrier))
    );
    assert_eq!(state.layer_count(), 2);
    assert_eq!((stats.quad_instances, stats.draw_calls), (4, 5));
    assert_eq!(stats.instance_upload_bytes, 6 * 64);
    let pixels = read_layers(&device, &queue, &renderer, &mut state, TARGET);
    close_pixel(at(&pixels, 24, 24), [0, 128, 128, 255]);
    assert_eq!(at(&pixels, 48, 24), [255, 0, 0, 255]);
}

#[test]
fn blend_layers_use_premultiplied_source_and_destination_alpha() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    let source = Color::from_linear(0.75, 0.25, 0.5, 0.5);
    let dest = Color::from_linear(0.25, 0.75, 0.5, 0.5);
    for (i, mode) in [
        BlendMode::SrcOver,
        BlendMode::Multiply,
        BlendMode::Screen,
        BlendMode::Additive,
    ]
    .into_iter()
    .enumerate()
    {
        let rect = Rect::new(i as f32 * 24.0, 8.0, 20.0, 20.0);
        list.push(quad(rect, dest));
        group(&mut list, 0.5, mode, rect);
        list.push(quad(rect, source));
        list.push(DrawCmd::PopLayer);
    }
    renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    let pixels = read_layers(&device, &queue, &renderer, &mut state, TARGET);
    let s = [0.1875, 0.0625, 0.125];
    let d = [0.125, 0.375, 0.25];
    for (i, rgb) in [
        std::array::from_fn(|c| s[c] + 0.75 * d[c]),
        std::array::from_fn(|c| s[c] * 0.5 + d[c] * (0.75 + s[c])),
        std::array::from_fn(|c| s[c] + d[c] * (1.0 - s[c])),
        std::array::from_fn(|c| s[c] + d[c]),
    ]
    .into_iter()
    .enumerate()
    {
        let [r, g, b] = rgb.map(|c: f32| (c * 255.0).round() as u8);
        close_pixel(at(&pixels, i as u32 * 24 + 10, 16), [r, g, b, 159]);
    }
}

#[test]
fn fixed_layer_blends_handle_translucent_overlap_and_transparent_texels() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    let dest = Color::from_linear(0.25, 0.75, 0.5, 0.5);
    let source = Color::from_linear(0.75, 0.25, 0.5, 0.5);
    let cases = [
        (BlendMode::Darken, [32, 16, 32, 159], [0, 0, 0, 64]),
        (BlendMode::Lighten, [48, 96, 64, 159], [48, 16, 32, 64]),
        (BlendMode::Subtract, [0, 80, 32, 128], [0; 4]),
        (BlendMode::DstIn, [8, 24, 16, 32], [0; 4]),
    ];
    for (index, (mode, _, _)) in cases.into_iter().enumerate() {
        let x = 8.0 + index as f32 * 28.0;
        list.push(quad(Rect::new(x, 4.0, 20.0, 60.0), dest));
        group(&mut list, 0.5, mode, Rect::new(x, 12.0, 20.0, 72.0));
        list.push(quad(Rect::new(x, 28.0, 20.0, 56.0), source));
        list.push(DrawCmd::PopLayer);
    }
    renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    let pixels = read_layers(&device, &queue, &renderer, &mut state, TARGET);
    for (index, (mode, in_overlap, source_only)) in cases.into_iter().enumerate() {
        let x = 18 + index as u32 * 28;
        for (y, expected) in [
            (8, [32, 96, 64, 128]),
            (
                20,
                if mode == BlendMode::DstIn {
                    [0; 4]
                } else {
                    [32, 96, 64, 128]
                },
            ),
            (40, in_overlap),
            (72, source_only),
        ] {
            let actual = at(&pixels, x, y);
            assert!(
                actual
                    .into_iter()
                    .zip(expected)
                    .all(|(actual, expected)| actual.abs_diff(expected) <= 2),
                "{mode:?} at ({x}, {y}): got {actual:?}, expected {expected:?}"
            );
        }
    }
}

#[test]
fn isolated_gradient_and_icon_masks_cut_out_a_card_and_its_children_without_masking_siblings() {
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
        Rect::new(8.0, 12.0, 112.0, 20.0),
        colored(BLUE),
    );
    let card_bounds = Rect::new(16.0, 20.0, 96.0, 72.0);
    let card = spawn_bounded_child(
        &mut tree,
        root,
        NodeKind::Box,
        card_bounds,
        colored(RED).with(|style| style.isolation = Isolation::Isolate),
    );
    for (bounds, color) in [
        (Rect::new(20.0, 36.0, 52.0, 28.0), GREEN),
        (Rect::new(60.0, 44.0, 48.0, 20.0), BLUE),
    ] {
        spawn_bounded_child(&mut tree, card, NodeKind::Box, bounds, colored(color));
    }
    let label = spawn_bounded_child(
        &mut tree,
        card,
        NodeKind::Text("XXXXX".into()),
        Rect::new(24.0, 70.0, 80.0, 20.0),
        NodeStyle::default().with(|style| style.text_color = Color::WHITE),
    );
    tree.node_mut(label)
        .unwrap()
        .set_text_style(Some(TextStyle::default().with(|style| {
            style.font_family = "Ahem".into();
            style.font_size = Length::Px(16.0);
        })))
        .unwrap();
    let mask_tint = Color::from_linear(1.0, 0.0, 1.0, 1.0);
    let mask = spawn_bounded_child(
        &mut tree,
        card,
        NodeKind::Box,
        card_bounds,
        NodeStyle::default().with(|style| {
            style.blend_mode = BlendMode::DstIn;
            style.decoration = Some(QuadDecoration {
                gradient: Some(Gradient::Linear {
                    angle: 0.0,
                    stops: [(0.25, mask_tint), (0.75, Color::TRANSPARENT)]
                        .map(|(offset, color)| GradientStop { offset, color })
                        .into_iter()
                        .collect(),
                    color_space: GradientColorSpace::Linear,
                }),
                ..Default::default()
            });
        }),
    );
    spawn_bounded_child(
        &mut tree,
        root,
        NodeKind::Box,
        Rect::new(92.0, 57.0, 12.0, 8.0),
        colored(Color::WHITE),
    );

    let mut text = TextLayoutCache::new();
    assert_eq!(text.register_font_bytes(font_test_data::AHEM), 1);
    let mut list = DrawList::new();
    let mut paint = PaintCache::new();
    let mut capture = |tree: &UiTree| {
        extract_draw_list(tree, root, &mut text, &mut paint, 1.0, &mut list);
        renderer
            .prepare_with_resolver(&mut state, &queue, &list, TARGET, SURFACE, &text)
            .unwrap();
        assert_eq!(state.layer_count(), 2);
        read_layers(&device, &queue, &renderer, &mut state, TARGET)
    };
    let pixels = capture(&tree);
    close_pixel(at(&pixels, 32, 34), [255, 0, 0, 255]);
    close_pixel(at(&pixels, 32, 46), [0, 255, 0, 255]);
    close_pixel(at(&pixels, 64, 38), [0, 125, 0, 125]);
    close_pixel(at(&pixels, 64, 50), [0, 0, 125, 125]);
    close_pixel(at(&pixels, 64, 30), [125, 0, 130, 255]);
    assert_eq!(at(&pixels, 96, 30), [0, 0, 255, 255]);
    assert_eq!(at(&pixels, 96, 50), [0; 4]);
    assert_eq!(at(&pixels, 96, 60), [255; 4]);
    for (x, expected) in [(32, 255), (64, 125)] {
        assert!(
            (70..90).any(|y| {
                at(&pixels, x, y)
                    .into_iter()
                    .all(|channel| channel.abs_diff(expected) <= 2)
            }),
            "missing glyph with masked alpha {expected} at x={x}"
        );
    }
    assert!((70..90).all(|y| at(&pixels, 96, y) == [0; 4]));

    let icon = Icon::new([IconPath::new("M0 0H56V72H0Z", IconStyle::Fill)])
        .with_view_box(Rect::new(0.0, 0.0, 96.0, 72.0));
    let mut mask = tree.node_mut(mask).unwrap();
    mask.set_kind(NodeKind::Icon(icon)).unwrap();
    mask.edit_style(|style| {
        style.decoration = None;
        style.text_color = mask_tint;
    })
    .unwrap();
    let pixels = capture(&tree);
    close_pixel(at(&pixels, 32, 46), [0, 255, 0, 255]);
    close_pixel(at(&pixels, 64, 50), [0, 0, 255, 255]);
    assert_eq!(at(&pixels, 80, 50), [0; 4]);
    assert_eq!(at(&pixels, 96, 30), [0, 0, 255, 255]);
    assert_eq!(at(&pixels, 96, 60), [255; 4]);
    assert!((70..90).any(|y| at(&pixels, 32, y) == [255; 4]));
    assert!((70..90).all(|y| at(&pixels, 96, y) == [0; 4]));
}

#[test]
fn hdr_blend_attenuation_uses_unscaled_sdr_source() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    state.set_hdr_white_scale(2.0);
    let mut list = DrawList::new();
    for (i, mode) in [BlendMode::Screen, BlendMode::Multiply]
        .into_iter()
        .enumerate()
    {
        let rect = Rect::new(8.0 + i as f32 * 28.0, 8.0, 20.0, 20.0);
        list.push(quad(rect, Color::from_linear(0.25, 0.0, 0.0, 1.0)));
        group(&mut list, 1.0, mode, rect);
        list.push(quad(rect, Color::from_linear(0.25, 0.0, 0.0, 1.0)));
        list.push(DrawCmd::PopLayer);
    }
    let target = PassTargetKey::new(wgpu::TextureFormat::Rgb10a2Unorm);
    renderer
        .prepare(&mut state, &queue, &list, target, SURFACE)
        .unwrap();
    let pixels: Vec<u32> = read_layers(&device, &queue, &renderer, &mut state, target);
    for (x, red) in [(16, 895), (44, 128)] {
        let value = pixels[(SIDE * 16 + x) as usize];
        assert!(
            (value & 1023).abs_diff(red) <= 2,
            "pixel at {x}: {value:#x}"
        );
        assert_eq!(value >> 10, 3 << 20);
    }
}

#[test]
fn hdr_white_screen_and_multiply_preserve_brightness_in_rgba16float() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let target = TARGET.with_color_format(wgpu::TextureFormat::Rgba16Float);
    let mut list = DrawList::new();
    let tinted = Color::from_linear(0.25, 0.5, 0.75, 1.0);
    for (x, mode, dest) in [
        (8.0, BlendMode::Screen, Color::WHITE),
        (36.0, BlendMode::Multiply, tinted),
    ] {
        let rect = Rect::new(x, 8.0, 20.0, 20.0);
        list.push(quad(rect, dest));
        group(&mut list, 1.0, mode, rect);
        list.push(quad(rect, Color::WHITE));
        list.push(DrawCmd::PopLayer);
    }
    renderer
        .prepare(&mut state, &queue, &list, target, SURFACE)
        .unwrap();
    // The half-float readback encodes white at the requested scale and the scaled destination.
    for (scale, white, [r, g, b]) in [
        (2.0, 0x4000, [0x3800, 0x3c00, 0x3e00]),
        (0.5, 0x3800, [0x3000, 0x3400, 0x3600]),
    ] {
        state.set_hdr_white_scale(scale);
        let pixels: Vec<[u16; 4]> = read_layers(&device, &queue, &renderer, &mut state, target);
        assert_eq!(
            pixels[(SIDE * 16 + 16) as usize],
            [white, white, white, 0x3c00],
            "Screen at {scale}"
        );
        assert_eq!(
            pixels[(SIDE * 16 + 44) as usize],
            [r, g, b, 0x3c00],
            "Multiply at {scale}"
        );
    }
}

fn screen(scale_factor: f32) -> UiSurface {
    UiSurface::ScreenOverlay {
        width: SIDE as f32 / scale_factor,
        height: SIDE as f32 / scale_factor,
        scale_factor,
    }
}

#[test]
fn isolated_hairlines_retain_one_physical_pixel_at_four_x_dpi() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    for (rect, color) in [
        (Rect::new(4.0, 6.0, 8.0, 0.25), RED),
        (Rect::new(20.0, 8.0, 0.25, 10.0), GREEN),
    ] {
        group(&mut list, 1.0, BlendMode::SrcOver, rect);
        list.push(quad(rect, color));
        list.push(DrawCmd::PopLayer);
    }
    renderer
        .prepare(&mut state, &queue, &list, TARGET, screen(4.0))
        .unwrap();
    assert_eq!(state.layer_count(), 2);
    let pixels = read_layers(&device, &queue, &renderer, &mut state, TARGET);
    for y in 0..SIDE {
        for x in 0..SIDE {
            let expected = if y == 24 && (16..48).contains(&x) {
                [255, 0, 0, 255]
            } else if x == 80 && (32..72).contains(&y) {
                [0, 255, 0, 255]
            } else {
                [0; 4]
            };
            assert_eq!(at(&pixels, x, y), expected, "({x}, {y})");
        }
    }
}

#[test]
fn isolated_glass_filters_its_own_content_and_blends_once_over_linear_half_gray() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    let gray = Color::from_linear(0.5, 0.5, 0.5, 1.0);
    list.push(quad(Rect::new(0.0, 0.0, SIDE as f32, SIDE as f32), gray));
    // Exact binary16 results for a 0.5 foreground over a 0.5 opaque destination.
    let cases = [
        (BlendMode::Multiply, 4, 0x3400),
        (BlendMode::Screen, 44, 0x3a00),
        (BlendMode::Additive, 84, 0x3c00),
    ];
    for (mode, top, _) in cases {
        let y = top as f32;
        let glass = Rect::new(16.0, y, 72.0, 32.0);
        group(&mut list, 1.0, mode, glass);
        list.push(quad(Rect::new(16.0, y, 48.0, 32.0), gray));
        list.push(blur(glass, 6.0, 1.0));
        list.push(DrawCmd::PopLayer);

        let empty = Rect::new(96.0, y, 24.0, 32.0);
        group(&mut list, 1.0, mode, empty);
        list.push(blur(empty, 6.0, 1.0));
        list.push(DrawCmd::PopLayer);
    }
    let target = PassTargetKey::new(wgpu::TextureFormat::Rgba16Float);
    renderer
        .prepare(&mut state, &queue, &list, target, screen(1.0))
        .unwrap();
    assert_eq!((state.layer_count(), state.backdrop_count()), (6, 6));
    let pixels: Vec<[u16; 4]> = read_layers(&device, &queue, &renderer, &mut state, target);
    for (mode, top, foreground) in cases {
        let sample = |x: u32| pixels[((top + 16) * SIDE + x) as usize];
        assert_eq!(
            sample(32),
            [foreground, foreground, foreground, 0x3c00],
            "{mode:?} foreground"
        );
        for x in [80, 108] {
            assert_eq!(
                sample(x),
                [0x3800, 0x3800, 0x3800, 0x3c00],
                "{mode:?} empty glass"
            );
        }
        let [r, g, b, a] = sample(64);
        assert_eq!([g, b, a], [r, r, 0x3c00]);
        assert!(
            foreground.min(0x3800) < r && r < foreground.max(0x3800),
            "{mode:?} blur edge: {r:#x}"
        );
    }
}

#[test]
fn backdrop_replaces_translucent_content_and_fades_with_its_isolated_group() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    let red = Color::from_linear(1.0, 0.0, 0.0, 0.5);
    let blue = Color::from_linear(0.0, 0.0, 1.0, 0.5);
    list.push(quad(Rect::new(0.0, 0.0, 32.0, 64.0), red));
    list.push(quad(Rect::new(32.0, 0.0, 32.0, 64.0), blue));
    list.push(blur(Rect::new(2.0, 6.0, 56.0, 18.0), 12.0, 1.0));
    let glass = Rect::new(24.0, 34.0, 16.0, 18.0);
    group(&mut list, 0.5, BlendMode::SrcOver, glass);
    group(&mut list, 0.5, BlendMode::SrcOver, glass);
    list.push(blur(glass, 12.0, 1.0));
    list.push(DrawCmd::PopLayer);
    list.push(DrawCmd::PopLayer);
    list.push(blur(Rect::new(24.0, 53.0, 16.0, 9.0), 12.0, 0.25));
    renderer
        .prepare(&mut state, &queue, &list, TARGET, screen(2.0))
        .unwrap();
    let pixels = read_layers(&device, &queue, &renderer, &mut state, TARGET);
    close_pixel(at(&pixels, 8, 30), [128, 0, 0, 128]);
    let ungrouped = at(&pixels, 63, 30);
    assert!(ungrouped[2] >= 55 && ungrouped[2] <= 65, "{ungrouped:?}");
    let grouped = ungrouped.map(|v| (f32::from(v) * 0.25).round() as u8);
    let partly_blurred = [96 + grouped[0], 0, grouped[2], 128];
    close_pixel(at(&pixels, 63, 86), partly_blurred);
    close_pixel(at(&pixels, 63, 114), partly_blurred);
    let ramp: Vec<_> = (40..88).map(|x| at(&pixels, x, 30)[2]).collect();
    assert!(
        ramp.windows(2).all(|x| x[0] <= x[1] && x[1] - x[0] <= 7),
        "{ramp:?}"
    );
    assert!(ramp[0] < 12 && ramp[47] > 115, "{ramp:?}");
}

#[test]
fn independent_glass_in_a_multiply_child_keeps_its_parent_transparent() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    let bounds = Rect::new(0.0, 0.0, 128.0, 128.0);
    let gray = Color::from_linear(0.5, 0.5, 0.5, 1.0);
    list.push(quad(bounds, gray));
    group(&mut list, 1.0, BlendMode::SrcOver, bounds);
    group(&mut list, 1.0, BlendMode::Multiply, bounds);
    list.push(quad(Rect::new(0.0, 0.0, 32.0, 128.0), gray));
    list.push(blur(Rect::new(80.0, 16.0, 32.0, 32.0), 6.0, 1.0));
    list.push(DrawCmd::PopLayer);
    list.push(DrawCmd::PopLayer);
    let target = PassTargetKey::new(wgpu::TextureFormat::Rgba16Float);
    renderer
        .prepare(&mut state, &queue, &list, target, screen(1.0))
        .unwrap();
    assert_eq!((state.layer_count(), state.backdrop_count()), (2, 1));
    let pixels: Vec<[u16; 4]> = read_layers(&device, &queue, &renderer, &mut state, target);
    for x in [16, 56, 96] {
        assert_eq!(
            pixels[(32 * SIDE + x) as usize],
            [0x3800, 0x3800, 0x3800, 0x3c00]
        );
    }
}

#[test]
fn large_backdrop_blur_erases_fine_grid_ghosts_at_two_x_dpi() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    let logical_side = SIDE as f32 * 0.5;
    list.push(quad(
        Rect::new(0.0, 0.0, logical_side, logical_side),
        Color::BLACK,
    ));
    for offset in (0..SIDE).step_by(8) {
        let edge = offset as f32 * 0.5;
        list.push(quad(Rect::new(edge, 0.0, 0.5, logical_side), Color::WHITE));
        list.push(quad(Rect::new(0.0, edge, logical_side, 0.5), Color::WHITE));
    }
    list.push(blur(Rect::new(16.0, 16.0, 32.0, 32.0), 12.0, 1.0));
    renderer
        .prepare(&mut state, &queue, &list, TARGET, screen(2.0))
        .unwrap();
    let pixels = read_layers(&device, &queue, &renderer, &mut state, TARGET);
    assert_eq!(at(&pixels, 8, 9), [255; 4]);
    assert_eq!(at(&pixels, 9, 9), [0, 0, 0, 255]);
    // The 1 px grid covers 15 of the 64 pixels in each cell.
    for y in 48..80 {
        for x in 48..80 {
            close_pixel(at(&pixels, x, y), [60, 60, 60, 255]);
        }
    }
}

#[test]
fn software_srgb_backdrop_filters_in_linear_light() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    state.set_target_encoding(ColorTransfer::Srgb);
    let mut list = DrawList::new();
    list.push(quad(Rect::new(0.0, 0.0, 64.0, 64.0), Color::BLACK));
    for x in (0..SIDE).step_by(2) {
        list.push(quad(
            Rect::new(x as f32 * 0.5, 0.0, 0.5, 64.0),
            Color::WHITE,
        ));
    }
    list.push(blur(Rect::new(16.0, 16.0, 32.0, 32.0), 12.0, 1.0));
    renderer
        .prepare(&mut state, &queue, &list, TARGET, screen(2.0))
        .unwrap();
    let pixels = read_layers(&device, &queue, &renderer, &mut state, TARGET);
    for x in 48..80 {
        close_pixel(at(&pixels, x, 64), [188, 188, 188, 255]);
    }
}

#[test]
fn layer_material_uses_the_offscreen_target_and_cropped_scissor() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let layer_target = renderer.isolated_layer_target().unwrap();
    let material = register_solid_material(
        &device,
        &mut renderer,
        "@test/layer",
        layer_target,
        false,
        true,
    );
    let rect = Rect::new(30.0, 42.0, 24.0, 16.0);
    let mut list = DrawList::new();
    group(&mut list, 0.5, BlendMode::SrcOver, rect);
    list.push(DrawCmd::PushClip(ClipShape::rect(Rect::new(
        40.0, 46.0, 14.0, 12.0,
    ))));
    solid_material(&mut list, material, rect, BLUE.modulate_alpha(0.5), 2.0);
    list.push(DrawCmd::PopClip);
    list.push(DrawCmd::PopLayer);
    list.push(quad(Rect::new(10.0, 12.0, 12.0, 12.0), GREEN));
    renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    let pixels = read_layers(&device, &queue, &renderer, &mut state, TARGET);
    assert_eq!(at(&pixels, 39, 52), [0; 4]);
    close_pixel(at(&pixels, 40, 52), [0, 0, 64, 64]);
    close_pixel(at(&pixels, 53, 57), [0, 0, 64, 64]);
    assert_eq!(at(&pixels, 54, 52), [0; 4]);
    assert_eq!(at(&pixels, 16, 16), [0, 255, 0, 255]);
}

#[test]
fn backdrop_prepares_root_and_isolated_scope_snapshots_separately() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    let root_backdrop = Rect::new(8.0, 8.0, 32.0, 32.0);
    let panel = Rect::new(64.0, 48.0, 48.0, 40.0);
    list.push(blur(root_backdrop, 3.0, 1.0));
    group(&mut list, 0.5, BlendMode::SrcOver, panel);
    list.push(quad(panel, BLUE));
    list.push(quad(Rect::new(64.0, 48.0, 24.0, 40.0), RED));
    list.push(blur(Rect::new(78.0, 60.0, 24.0, 16.0), 3.0, 1.0));
    list.push(DrawCmd::PopLayer);
    let surface = UiSurface::ScreenOverlay {
        width: SIDE as f32,
        height: SIDE as f32,
        scale_factor: 1.0,
    };
    renderer
        .prepare(&mut state, &queue, &list, TARGET, surface)
        .unwrap();
    assert_eq!(state.backdrop_count(), 2);

    let scene = texture(
        &device,
        SIDE,
        SIDE,
        FORMAT,
        wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
    );
    put(
        &queue,
        &scene,
        &[[0, 255, 0, 255]; (SIDE * SIDE) as usize].concat(),
    );
    let mut encoder = device.create_command_encoder(&Default::default());
    renderer
        .prepare_layers(
            &mut state,
            &mut encoder,
            [SIDE; 2],
            BackdropSource::Copy(&scene),
        )
        .unwrap();
    let readback =
        record_pixels_from_scene(&device, &mut encoder, TARGET, None, Some(&scene), |pass| {
            renderer
                .render_screen(&state, &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]))
                .unwrap()
        });
    let pixels = read_pixels(&device, queue.submit([encoder.finish()]), &readback);
    assert_eq!(at(&pixels, 16, 16), [0, 255, 0, 255]);
    assert_eq!(at(&pixels, 41, 16), [0, 255, 0, 255]);
    close_pixel(at(&pixels, 87, 56), [128, 128, 0, 255]);
    let edge = at(&pixels, 87, 68);
    // At the last red texel, half the kernel plus half the center tap weighs red.
    close_pixel(edge, [81, 128, 47, 255]);
}

#[test]
fn backdrop_copy_rejects_a_matching_extent_3d_texture() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    list.push(blur(Rect::new(8.0, 8.0, 20.0, 20.0), 3.0, 1.0));
    renderer
        .prepare(&mut state, &queue, &list, TARGET, screen(1.0))
        .unwrap();
    let mut encoder = device.create_command_encoder(&Default::default());
    renderer
        .prepare_layers(
            &mut state,
            &mut encoder,
            [SIDE; 2],
            BackdropSource::Clear(wgpu::Color::TRANSPARENT),
        )
        .unwrap();

    let scene = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d {
            width: SIDE,
            height: SIDE,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D3,
        format: FORMAT,
        usage: wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    assert!(matches!(
        renderer.prepare_layers(
            &mut state,
            &mut encoder,
            [SIDE; 2],
            BackdropSource::Copy(&scene)
        ),
        Err(RenderError::InvalidBackdropSource)
    ));
    let _ = record_pixels(&device, &mut encoder, TARGET, None, |pass| {
        assert!(matches!(
            renderer.render_screen(&state, &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2])),
            Err(RenderError::LayersNotPrepared)
        ));
    });
}

#[test]
fn resizing_the_attachment_requires_a_new_backdrop_capture() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    list.push(quad(Rect::new(0.0, 0.0, SIDE as f32, SIDE as f32), GREEN));
    let panel = Rect::new(16.0, 16.0, 32.0, 32.0);
    group(&mut list, 1.0, BlendMode::SrcOver, panel);
    list.push(DrawCmd::PopLayer);
    list.push(blur(panel, 3.0, 1.0));
    renderer
        .prepare(
            &mut state,
            &queue,
            &list,
            TARGET,
            UiSurface::ScreenOverlay {
                width: (SIDE - 1) as f32,
                height: SIDE as f32,
                scale_factor: 1.0,
            },
        )
        .unwrap();
    let mut encoder = device.create_command_encoder(&Default::default());
    renderer
        .prepare_layers(
            &mut state,
            &mut encoder,
            [SIDE - 1, SIDE],
            BackdropSource::Clear(wgpu::Color::TRANSPARENT),
        )
        .unwrap();
    let _ = record_pixels(&device, &mut encoder, TARGET, None, |pass| {
        assert!(matches!(
            renderer.render_screen(&state, &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2])),
            Err(RenderError::LayersNotPrepared)
        ));
    });
    drop(encoder);

    renderer
        .prepare(&mut state, &queue, &list, TARGET, screen(1.0))
        .unwrap();
    let pixels = read_layers(&device, &queue, &renderer, &mut state, TARGET);
    assert_eq!(at(&pixels, 32, 32), [0, 255, 0, 255]);
}

#[test]
fn layer_scope_errors_leave_the_renderer_reusable() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    let rect = Rect::new(8.0, 8.0, 20.0, 20.0);
    list.push(DrawCmd::PopLayer);
    assert!(matches!(
        renderer.prepare(&mut state, &queue, &list, TARGET, SURFACE),
        Err(RenderError::UnbalancedDrawList)
    ));
    for opacity in [1.0, 0.0] {
        list.clear();
        group(&mut list, opacity, BlendMode::SrcOver, rect);
        list.push_transform(IDENTITY);
        list.push(DrawCmd::PopLayer);
        list.push(DrawCmd::PopTransform);
        assert!(matches!(
            renderer.prepare(&mut state, &queue, &list, TARGET, SURFACE),
            Err(RenderError::UnbalancedDrawList)
        ));
    }
    list.clear();
    group(&mut list, 0.0, BlendMode::SrcOver, rect);
    assert!(matches!(
        renderer.prepare(&mut state, &queue, &list, TARGET, SURFACE),
        Err(RenderError::UnbalancedDrawList)
    ));
    let clip = ClipShape::rect(rect);
    list.push(DrawCmd::PushClip(clip));
    group(&mut list, 1.0, BlendMode::SrcOver, rect);
    list.push(DrawCmd::PopClip);
    list.push(DrawCmd::PushClip(clip));
    list.push(DrawCmd::PopLayer);
    list.push(DrawCmd::PopClip);
    list.push(DrawCmd::PopLayer);
    assert!(matches!(
        renderer.prepare(&mut state, &queue, &list, TARGET, SURFACE),
        Err(RenderError::UnbalancedDrawList)
    ));
    list.clear();
    list.push(quad(rect, RED));
    renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    assert_eq!(state.layer_count(), 0);
    assert_eq!(
        at(
            &read_layers(&device, &queue, &renderer, &mut state, TARGET),
            16,
            16
        ),
        [255, 0, 0, 255]
    );
}

#[test]
fn signed_focus_rings_match_cpu_pixels_and_screen_snapping_at_each_dpi() {
    use fret_cpu::{CpuPixelFormat, CpuTarget, CpuUiRenderer};
    use fret_render::{BorderWidths, DamageRegion, QuadPaint};

    let (adapter, device, queue) = headless_gpu();
    let target = PassTargetKey::new(wgpu::TextureFormat::Rgba8UnormSrgb);
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut cpu = CpuUiRenderer::new();
    for scale_factor in [1.0, 1.25, 1.5, 2.0] {
        let logical = SIDE as f32 / scale_factor;
        let physical_rect = |x, y, w, h| {
            Rect::new(
                x / scale_factor,
                y / scale_factor,
                w / scale_factor,
                h / scale_factor,
            )
        };
        let mut list = DrawList::new();
        list.push(quad(Rect::new(0.0, 0.0, logical, logical), BLUE));
        group(
            &mut list,
            1.0,
            BlendMode::SrcOver,
            physical_rect(7.6, 10.4, 100.0, 36.0),
        );
        for (x, ring_offset) in [(8.0, -2.0), (42.0, 0.0), (76.0, 2.0)] {
            let decoration = list.push_decoration(&QuadDecoration {
                ring_width: 2.0,
                ring_offset,
                ring_color: RED,
                ..Default::default()
            });
            list.push_quad(
                physical_rect(x + 0.4, 16.4, 24.0, 24.0),
                GREEN,
                BorderWidths::default(),
                1.0,
                QuadPaint {
                    decoration: Some(decoration),
                    ..Default::default()
                },
            );
        }
        list.push(DrawCmd::PopLayer);
        let mut cpu_pixels = vec![[0; 4]; (SIDE * SIDE) as usize];
        cpu.render(
            &list,
            CpuTarget {
                pixels: bytemuck::cast_slice_mut(&mut cpu_pixels),
                width: SIDE,
                height: SIDE,
                stride: SIDE as usize * 4,
                format: CpuPixelFormat::Rgba8Srgb,
                scale_factor,
            },
            DamageRegion::FULL,
            &font_resolver(|_| None),
        )
        .unwrap();

        let surface = UiSurface::Offscreen {
            width: logical,
            height: logical,
            scale_factor,
        };
        renderer
            .prepare(&mut state, &queue, &list, target, surface)
            .unwrap();
        let offscreen: Vec<[u8; 4]> = read_layers(&device, &queue, &renderer, &mut state, target);
        // Hardware Rgba8UnormSrgb ROPs permit +/-1 sRGB LSB or +/-1 UNORM8 linear blend step
        // (<= 1/255 linear ~= 0.00392, which the 12.92x sRGB toe amplifies in dark channels).
        let srgb_linear = |v: u8| {
            let s = f32::from(v) / 255.0;
            if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        let channel_ok = |g: u8, c: u8| {
            g.abs_diff(c) <= 1 || (srgb_linear(g) - srgb_linear(c)).abs() <= 1.0 / 255.0
        };
        let differing = offscreen
            .iter()
            .zip(&cpu_pixels)
            .filter(|(gpu, cpu)| gpu.iter().zip(cpu.iter()).any(|(&g, &c)| !channel_ok(g, c)))
            .count();
        assert_eq!(
            differing,
            0,
            "CPU and GPU differ beyond 1-LSB UNORM8 ROP tolerance at DPR {scale_factor}: {:?}",
            offscreen
                .iter()
                .zip(&cpu_pixels)
                .enumerate()
                .filter(|(_, (gpu, cpu))| {
                    gpu.iter().zip(cpu.iter()).any(|(&g, &c)| !channel_ok(g, c))
                })
                .take(16)
                .map(|(index, (gpu, cpu))| ((index as u32 % SIDE, index as u32 / SIDE), gpu, cpu))
                .collect::<Vec<_>>()
        );
        assert_eq!(at(&offscreen, 18, 15), [0, 0, 255, 255]);
        assert_eq!(at(&offscreen, 18, 16), [255, 0, 0, 255]);
        assert_eq!(at(&offscreen, 18, 21), [0, 255, 0, 255]);
        assert_eq!(at(&offscreen, 52, 15), [255, 0, 0, 255]);
        assert_eq!(at(&offscreen, 52, 16), [0, 255, 0, 255]);
        assert_eq!(at(&offscreen, 86, 15), [0, 0, 255, 255]);
        let outer_edge = 16 - (4.0 * scale_factor).round() as u32;
        assert_eq!(
            at(&offscreen, 86, outer_edge),
            [255, 0, 0, 255],
            "DPR {scale_factor}"
        );

        let overlay = UiSurface::ScreenOverlay {
            width: logical,
            height: logical,
            scale_factor,
        };
        renderer
            .prepare(&mut state, &queue, &list, target, overlay)
            .unwrap();
        let screen: Vec<[u8; 4]> = read_layers(&device, &queue, &renderer, &mut state, target);
        assert_eq!(
            offscreen, screen,
            "isolated surface snapping differs at DPR {scale_factor}"
        );
    }
}

#[test]
fn rounded_padding_box_border_and_inset_ring_keep_shared_aa_samples_opaque() {
    use fret_cpu::{CpuPixelFormat, CpuTarget, CpuUiRenderer};
    use fret_render::{BackgroundClip, BorderWidths, DamageRegion, QuadPaint};

    let (adapter, device, queue) = headless_gpu();
    let target = PassTargetKey::new(wgpu::TextureFormat::Rgba8UnormSrgb);
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    list.push(quad(Rect::new(0.0, 0.0, SIDE as f32, SIDE as f32), BLUE));
    for (x, ring_width) in [(8.0, 0.0), (60.0, 2.0)] {
        let decoration = list.push_decoration(&QuadDecoration {
            background_clip: BackgroundClip::PaddingBox,
            ring_color: Color::WHITE,
            ring_width,
            ring_offset: -2.0,
            ..Default::default()
        });
        list.push_quad(
            Rect::new(x, 8.0, 40.0, 40.0),
            GREEN,
            BorderWidths::all(2.0),
            1.0,
            QuadPaint {
                corners: Corners::all(10.0),
                border_color: RED,
                decoration: Some(decoration),
            },
        );
    }
    renderer
        .prepare(&mut state, &queue, &list, target, SURFACE)
        .unwrap();
    let gpu: Vec<[u8; 4]> = read_layers(&device, &queue, &renderer, &mut state, target);
    let mut cpu = vec![[0; 4]; (SIDE * SIDE) as usize];
    CpuUiRenderer::new()
        .render(
            &list,
            CpuTarget {
                pixels: bytemuck::cast_slice_mut(&mut cpu),
                width: SIDE,
                height: SIDE,
                stride: SIDE as usize * 4,
                format: CpuPixelFormat::Rgba8Srgb,
                scale_factor: 1.0,
            },
            DamageRegion::FULL,
            &font_resolver(|_| None),
        )
        .unwrap();
    for pixels in [&gpu, &cpu] {
        // This point has partial coverage of the rounded padding contour and full
        // coverage of the outer contour. Independent source-over would leak blue here.
        let [r, g, b, a] = at(pixels, 12, 12);
        assert!(
            (1..255).contains(&r) && (1..255).contains(&g),
            "{:?}",
            [r, g, b, a]
        );
        assert_eq!((b, a), (0, 255));
        // Without correlated coverage, an opaque inset ring could add alpha to the
        // analytically covered outer edge. It must match the border's edge coverage.
        for (x, y) in [(10, 11), (11, 10), (11, 11)] {
            let border = at(pixels, x, y);
            let ring = at(pixels, x + 52, y);
            assert_eq!(border[0], ring[0], "edge coverage at ({x}, {y})");
            assert_eq!(border[1], 0);
            assert_eq!(ring[0], ring[1]);
        }
    }
}

#[test]
fn fractional_dpi_scissor_reset_reaches_the_rightmost_and_bottom_pixels() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let material =
        register_solid_material(&device, &mut renderer, "@test/fringe", TARGET, false, true);
    for scale_factor in [1.25, 1.5] {
        let logical = (SIDE as f32 - 0.125) / scale_factor;
        let surface = UiSurface::Offscreen {
            width: logical,
            height: logical,
            scale_factor,
        };
        let full = Rect::new(0.0, 0.0, logical, logical);
        let mut list = DrawList::new();
        list.push(DrawCmd::PushClip(ClipShape::rect(Rect::new(
            logical - 10.0,
            0.0,
            10.0,
            logical * 0.5,
        ))));
        solid_material(&mut list, material, full, GREEN, 1.0);
        list.push(DrawCmd::PopClip);
        list.push(quad(Rect::new(logical - 8.0, logical - 8.0, 8.0, 8.0), RED));
        renderer
            .prepare(&mut state, &queue, &list, TARGET, surface)
            .unwrap();
        let pixels = read_layers(&device, &queue, &renderer, &mut state, TARGET);
        assert_eq!(at(&pixels, SIDE - 1, 12), [0, 255, 0, 255]);
        assert_eq!(at(&pixels, SIDE - 1, SIDE - 1), [255, 0, 0, 255]);
        assert_eq!(at(&pixels, SIDE - 1, SIDE / 2), [0; 4]);
    }
}

#[test]
fn texture_batches_preserve_overlap_while_identity_and_equal_transforms_coalesce() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let tex = texture(
        &device,
        1,
        1,
        FORMAT,
        wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
    );
    put(&queue, &tex, &[0, 0, 255, 255]);
    renderer
        .register_external_texture(TextureId(1), texture_desc(&tex))
        .unwrap();
    let mut list = DrawList::new();
    let cell = |x| Rect::new(x, 16.0, 12.0, 12.0);
    list.push(quad(cell(4.0), RED));
    list.push(external(1, cell(10.0), Color::WHITE));
    list.push_transform(IDENTITY);
    list.push(quad(cell(32.0), GREEN));
    list.push(external(1, cell(48.0), Color::WHITE));
    list.push(DrawCmd::PopTransform);
    list.push(quad(cell(66.0), RED));
    let mut wx = IDENTITY;
    wx[3][0] = 1.0;
    for x in [84.0, 104.0] {
        list.push_transform(wx);
        list.push(quad(cell(x), GREEN));
        list.push(DrawCmd::PopTransform);
    }
    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    assert_eq!((stats.external_textures, stats.draw_calls), (2, 3));
    assert_eq!(
        stats.batch_breaks.count(BatchBreakReason::TransformChange),
        1
    );
    let pixels = read_layers(&device, &queue, &renderer, &mut state, TARGET);
    for (x, color) in [
        (5, [255, 0, 0, 255]),
        (12, [0, 0, 255, 255]),
        (35, [0, 255, 0, 255]),
        (55, [0, 0, 255, 255]),
        (105, [0, 255, 0, 255]),
    ] {
        assert_eq!(at(&pixels, x, 21), color);
    }
}

#[test]
fn hdr_white_scale_works_in_rgb10a2_and_optional_float32_targets() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    list.push(quad(
        Rect::new(8.0, 8.0, 24.0, 24.0),
        Color::from_linear(0.25, 0.125, 0.0, 1.0),
    ));
    let target = PassTargetKey::new(wgpu::TextureFormat::Rgb10a2Unorm);
    renderer
        .prepare(&mut state, &queue, &list, target, SURFACE)
        .unwrap();
    state.set_hdr_white_scale(2.0);
    let mut encoder = device.create_command_encoder(&Default::default());
    let readback = record_pixels(&device, &mut encoder, target, None, |pass| {
        renderer
            .render_screen(&state, &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]))
            .unwrap()
    });
    let pixels: Vec<u32> = read_pixels(&device, queue.submit([encoder.finish()]), &readback);
    let value = pixels[(SIDE * 16 + 16) as usize];
    assert!((value & 1023).abs_diff(512) <= 1);
    assert!((value >> 10 & 1023).abs_diff(256) <= 1);
    assert_eq!(value >> 30, 3);

    let adapter =
        pollster::block_on(wgpu::Instance::default().request_adapter(&Default::default())).unwrap();
    let target = PassTargetKey::new(wgpu::TextureFormat::Rgba32Float);
    let features = wgpu::Features::FLOAT32_BLENDABLE;
    if !adapter.features().contains(features) {
        assert!(matches!(
            renderer.prepare(&mut state, &queue, &list, target, SURFACE),
            Err(RenderError::UnsupportedColorFormat(_))
        ));
        return;
    }
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_features: features,
        ..Default::default()
    }))
    .unwrap();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    renderer
        .prepare(&mut state, &queue, &list, target, SURFACE)
        .unwrap();
    state.set_hdr_white_scale(4.0);
    let mut encoder = device.create_command_encoder(&Default::default());
    let readback = record_pixels(&device, &mut encoder, target, None, |pass| {
        renderer
            .render_screen(&state, &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]))
            .unwrap()
    });
    let pixels: Vec<[f32; 4]> = read_pixels(&device, queue.submit([encoder.finish()]), &readback);
    assert_eq!(pixels[(SIDE * 16 + 16) as usize], [1.0, 0.5, 0.0, 1.0]);
}

#[test]
fn skipped_inactive_mask_backdrop_does_not_misindex_root_backdrop() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    let full = Rect::new(0.0, 0.0, SIDE as f32, SIDE as f32);
    list.push(quad(Rect::new(0.0, 0.0, 64.0, SIDE as f32), Color::WHITE));
    list.push(quad(Rect::new(64.0, 0.0, 64.0, SIDE as f32), Color::BLACK));

    // Empty isolated parent whose only child is a DstIn mask containing a backdrop-blur.
    // Both layers are inactive (no destination content in parent), skipping backdrop ID 0.
    let panel = Rect::new(8.0, 8.0, 32.0, 32.0);
    group(&mut list, 1.0, BlendMode::SrcOver, panel);
    group(&mut list, 1.0, BlendMode::DstIn, panel);
    list.push(DrawCmd::BackdropBlur {
        bounds: panel,
        corners: Corners::default(),
        radius: 4.0,
        opacity: 1.0,
        saturation: 1.0,
    });
    list.push(DrawCmd::PopLayer);
    list.push(DrawCmd::PopLayer);

    // Visible root backdrop gets ID 1; prepare_layers must not panic indexing captures[1].
    list.push(DrawCmd::BackdropBlur {
        bounds: Rect::new(48.0, 32.0, 32.0, 32.0),
        corners: Corners::default(),
        radius: 6.0,
        opacity: 1.0,
        saturation: 1.0,
    });
    let _ = full;

    renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    assert_eq!(state.backdrop_count(), 1);
    let pixels = read_layers(&device, &queue, &renderer, &mut state, TARGET);
    let blurred = at(&pixels, 64, 48);
    assert!(
        blurred[0] > 40 && blurred[0] < 220 && blurred[3] == 255,
        "expected blurred gray across the black/white seam, got {blurred:?}"
    );
}

#[test]
fn dst_in_mask_inside_backdrop_layer_preserves_opaque_parent_scene() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    // Opaque blue parent background.
    list.push(quad(Rect::new(0.0, 0.0, SIDE as f32, SIDE as f32), BLUE));

    // Card 1: backdrop-blur + red content masked by an entirely empty (zero-alpha) DstIn mask.
    // Must leave the opaque blue parent background untouched (zero transparent hole).
    let card_zero = Rect::new(16.0, 16.0, 36.0, 36.0);
    group(&mut list, 1.0, BlendMode::SrcOver, card_zero);
    list.push(DrawCmd::BackdropBlur {
        bounds: card_zero,
        corners: Corners::default(),
        radius: 4.0,
        opacity: 1.0,
        saturation: 1.0,
    });
    list.push(quad(card_zero, RED));
    group(&mut list, 1.0, BlendMode::DstIn, card_zero);
    list.push(DrawCmd::PopLayer);
    list.push(DrawCmd::PopLayer);

    // Card 2: backdrop-blur + red content masked on only its left half.
    // Left half stays red; right half restores opaque blue background.
    let card_half = Rect::new(68.0, 16.0, 40.0, 36.0);
    group(&mut list, 1.0, BlendMode::SrcOver, card_half);
    list.push(DrawCmd::BackdropBlur {
        bounds: card_half,
        corners: Corners::default(),
        radius: 4.0,
        opacity: 1.0,
        saturation: 1.0,
    });
    list.push(quad(card_half, RED));
    let mut matrix = ColorMatrix::IDENTITY;
    matrix.rows[3][3] = 2.0;
    let mask = list.push_color_matrix(matrix);
    list.push(DrawCmd::PushLayer {
        opacity: 1.0,
        blend_mode: BlendMode::DstIn,
        bounds: card_half,
        color_matrix: Some(mask),
    });
    list.push(quad(
        Rect::new(68.0, 16.0, 20.0, 36.0),
        Color::WHITE.modulate_alpha(0.5),
    ));
    list.push(DrawCmd::PopLayer);
    list.push(DrawCmd::PopLayer);

    renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    let pixels = read_layers(&device, &queue, &renderer, &mut state, TARGET);
    assert_eq!(at(&pixels, 34, 34), [0, 0, 255, 255]);
    assert_eq!(at(&pixels, 76, 34), [255, 0, 0, 255]);
    assert_eq!(at(&pixels, 98, 34), [0, 0, 255, 255]);
}

#[test]
fn software_srgb_color_matrix_scene_layer_preserves_backdrop_brightness() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    let rect = Rect::new(16.0, 16.0, 48.0, 48.0);
    // Opaque black background under a scene-backed ColorMatrix layer with 50% backdrop coverage.
    list.push(quad(
        Rect::new(0.0, 0.0, SIDE as f32, SIDE as f32),
        Color::BLACK,
    ));
    let grayscale = list.push_color_matrix(ColorMatrix::grayscale(1.0));
    list.push(DrawCmd::PushLayer {
        opacity: 1.0,
        blend_mode: BlendMode::SrcOver,
        bounds: rect,
        color_matrix: Some(grayscale),
    });
    list.push(blur(rect, 2.0, 0.5));
    list.push(quad(rect, Color::from_linear(0.5, 0.5, 0.5, 0.5)));
    list.push(DrawCmd::PopLayer);

    for (format, transfer) in [
        (wgpu::TextureFormat::Rgba8Unorm, ColorTransfer::Srgb),
        (wgpu::TextureFormat::Rgba8UnormSrgb, ColorTransfer::Linear),
    ] {
        state.set_target_encoding(transfer);
        let target = PassTargetKey::new(format);
        renderer
            .prepare(&mut state, &queue, &list, target, SURFACE)
            .unwrap();
        let pixels = read_layers(&device, &queue, &renderer, &mut state, target);
        // Linear 0.25 encoded to sRGB is ~0.537 -> 137/255 on both software and hardware sRGB.
        close_pixel(at(&pixels, 40, 40), [137, 137, 137, 255]);
        assert_eq!(at(&pixels, 4, 4), [0, 0, 0, 255]);
    }
}

#[test]
fn color_matrix_with_alpha_bias_stays_clipped_to_nodes_own_clip_path() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(root)
        .unwrap()
        .set_bounds(Rect::new(0.0, 0.0, SIDE as f32, SIDE as f32))
        .unwrap();
    let bounds = Rect::new(16.0, 16.0, 64.0, 64.0);
    let triangle = fret_core::ClipPath::polygon(&[
        [Length::Percent(0.0), Length::Percent(0.0)],
        [Length::Percent(100.0), Length::Percent(0.0)],
        [Length::Percent(0.0), Length::Percent(100.0)],
    ])
    .unwrap();
    let node = spawn_bounded_child(
        &mut tree,
        root,
        NodeKind::Box,
        bounds,
        NodeStyle::default().with(|style| {
            style.background = RED;
            style.clip_path = Some(triangle);
        }),
    );
    let mut matrix = ColorMatrix::IDENTITY;
    matrix.rows[1][4] = 1.0;
    matrix.rows[3][4] = 0.5;
    tree.set_color_matrix(node, Some(matrix)).unwrap();

    let mut text = TextLayoutCache::new();
    let mut paint = PaintCache::new();
    let mut list = DrawList::new();
    extract_draw_list(&tree, root, &mut text, &mut paint, 1.0, &mut list);
    renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    let pixels = read_layers(&device, &queue, &renderer, &mut state, TARGET);
    // Inside the top-left triangle: red background + green bias -> yellow.
    close_pixel(at(&pixels, 24, 24), [255, 255, 0, 255]);
    // Inside the bounding box but strictly outside the node's triangle clip-path: zero leak.
    assert_eq!(at(&pixels, 70, 70), [0, 0, 0, 0]);
}
