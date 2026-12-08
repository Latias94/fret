use fret_core::{
    NodeKind, NodeStyle, UiTree,
    layout::{LayoutPass, Length, Overflow, Position, ViewportMetrics},
    paint::{PaintCache, extract_draw_list},
    text::{TextEditConfig, TextLayoutCache, TextStyle},
};
use fret_render::{
    Affine2d, BackgroundClip, BoxShadow, ClipShape, Color, Corners, DrawCmd, DrawList,
    QuadDecoration, Rect, UiSurface,
};
use fret_wgpu::{BackdropSource, WgpuUiRenderer, ortho_projection};
use glam::Mat4;

use super::{
    BLUE, GREEN, RED, SIDE, SURFACE, TARGET, WORLD_TARGET, at, headless_gpu, projection, quad,
    read_pixels, record_pixels, render_pixels,
};

#[test]
fn sdr_ign_matches_cpu_on_quads_and_external_textures_and_skips_float_targets() {
    use fret_cpu::{CpuPixelFormat, CpuTarget, CpuTexture, CpuUiRenderer};
    use fret_render::{ColorTransfer, DamageRegion, QuadPaint, TextureId, font_resolver};
    use fret_wgpu::{PassTargetKey, UiRenderPass};

    let (adapter, device, queue) = headless_gpu();
    let mut gpu = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = gpu.create_pass_state();
    let white = super::texture(
        &device,
        1,
        1,
        TARGET.color_format(),
        wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    super::put(&queue, &white, &[255; 4]);
    let id = TextureId(1);
    gpu.register_external_texture(id, super::texture_desc(&white))
        .unwrap();
    let mut cpu = CpuUiRenderer::new();
    cpu.register_texture(id, CpuTexture::from_rgba8(1, 1, &[255; 4]).unwrap());

    let mut list = DrawList::new();
    let mid = 40.5 / 255.0;
    let gray = Color::from_srgb(mid, mid, mid, 1.0);
    let transparent = Color::from_linear(0.7, 0.8, 0.9, 0.0);
    let columns = [8, 48, 88];
    for (y, fill) in [(8.0, gray), (56.0, transparent)] {
        let area = |x: u32| Rect::new(x as f32, y, 32.0, 32.0);
        list.push(quad(area(columns[0]), fill));
        list.push_quad(
            area(columns[1]),
            fill,
            Default::default(),
            1.0,
            QuadPaint {
                corners: Corners::all(5.0),
                ..Default::default()
            },
        );
        list.push(super::external(id.0, area(columns[2]), fill));
    }
    let mut cpu_pixels = vec![0; (SIDE * SIDE * 4) as usize];
    cpu.render(
        &list,
        CpuTarget {
            pixels: &mut cpu_pixels,
            width: SIDE,
            height: SIDE,
            stride: (SIDE * 4) as usize,
            format: CpuPixelFormat::Rgba8Srgb,
            scale_factor: 1.0,
        },
        DamageRegion::FULL,
        &font_resolver(|_| None),
    )
    .unwrap();
    let cpu_pixels = cpu_pixels.as_chunks::<4>().0;

    for format in [
        wgpu::TextureFormat::Rgba8UnormSrgb,
        wgpu::TextureFormat::Bgra8UnormSrgb,
        wgpu::TextureFormat::Rgba8Unorm,
        wgpu::TextureFormat::Bgra8Unorm,
    ] {
        let target = PassTargetKey::new(format);
        state.set_target_encoding(ColorTransfer::Srgb);
        gpu.prepare(&mut state, &queue, &list, target, SURFACE)
            .unwrap();
        let capture = || {
            render_pixels(
                &device,
                &queue,
                &gpu,
                &state,
                [projection()],
                (target, None),
            )
        };
        let pixels = capture();
        assert_eq!(capture(), pixels);
        for x0 in columns {
            let mut low = 0;
            let mut high = 0;
            let mut matches_cpu = 0;
            for y in 16..32 {
                for x in x0 + 8..x0 + 24 {
                    let actual = at(&pixels, x, y);
                    let expected = at(cpu_pixels, x, y);
                    assert!(
                        matches!(actual, [40, 40, 40, 255] | [41, 41, 41, 255]),
                        "{format:?} at ({x}, {y}): {actual:?}"
                    );
                    low += usize::from(actual[0] == 40);
                    high += usize::from(actual[0] == 41);
                    matches_cpu += usize::from(actual == expected);
                    assert_eq!(at(&pixels, x, y + 48), [0; 4]);
                    assert_eq!(at(cpu_pixels, x, y + 48), [0; 4]);
                }
            }
            // Allow small variation at the rounding threshold in hardware sRGB conversion.
            assert!(
                low > 0 && high > 0 && matches_cpu >= 192,
                "{format:?}, patch at x={x0}: {low} low, {high} high, {matches_cpu} CPU matches"
            );
        }
    }

    let target = TARGET.with_color_format(wgpu::TextureFormat::Rgba16Float);
    state.set_target_encoding(ColorTransfer::Linear);
    gpu.prepare(&mut state, &queue, &list, target, SURFACE)
        .unwrap();
    let mut encoder = device.create_command_encoder(&Default::default());
    let readback = record_pixels(&device, &mut encoder, target, None, |pass| {
        gpu.render_screen(&state, &mut UiRenderPass::new(pass, [SIDE; 2]))
            .unwrap();
    });
    let pixels: Vec<[u16; 4]> = read_pixels(&device, queue.submit([encoder.finish()]), &readback);
    let sample = |x, y| pixels[(x + y * SIDE) as usize];
    let gray = sample(24, 24);
    assert_ne!(gray[0], 0);
    assert_eq!(gray[3], 0x3c00);
    for x0 in columns {
        for y in 16..32 {
            for x in x0 + 8..x0 + 24 {
                assert_eq!(sample(x, y), gray);
                assert_eq!(sample(x, y + 48), [0; 4]);
            }
        }
    }
}

#[test]
fn quad_opacity_fades_opaque_fill_and_border_once() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    for (x, border_width) in [(16.0, 4.0), (56.0, 0.0)] {
        list.push_quad(
            Rect::new(x, 16.0, 24.0, 24.0),
            Color::WHITE,
            fret_render::BorderWidths::all(border_width),
            0.5,
            fret_render::QuadPaint {
                border_color: Color::BLACK,
                corners: Corners::default(),
                decoration: None,
            },
        );
    }
    renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    assert_pixel_near(&pixels, 17, 28, [0, 0, 0, 128]);
    assert_pixel_near(&pixels, 28, 28, [128; 4]);
    assert_pixel_near(&pixels, 68, 28, [128; 4]);
}

#[test]
fn auto_isolation_applies_background_and_text_opacity_once() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut text = TextLayoutCache::new();
    assert_eq!(text.register_font_bytes(font_test_data::AHEM), 1);
    let mut list = DrawList::new();
    for background_on_text in [false, true] {
        let mut tree = UiTree::new();
        let faded = NodeStyle::default().with(|style| {
            style.background = Color::from_srgb8(34, 34, 34, 255);
            style.opacity = 0.5;
            style.text_color = Color::WHITE;
        });
        let label = NodeKind::Text("Save".into());
        let (root, label) = if background_on_text {
            let id = tree.spawn(label, faded);
            (id, id)
        } else {
            let root = tree.spawn(NodeKind::Box, faded);
            let label = tree
                .spawn_child(
                    root,
                    label,
                    NodeStyle::default().with(|style| style.text_color = Color::WHITE),
                )
                .unwrap();
            (root, label)
        };
        let bounds = Rect::new(8.0, 8.0, 96.0, 32.0);
        tree.node_mut(root)
            .and_then(|mut node| node.set_bounds(bounds))
            .unwrap();
        tree.node_mut(label)
            .and_then(|mut node| node.set_bounds(bounds))
            .unwrap();
        tree.node_mut(label)
            .and_then(|mut node| {
                node.set_text_style(Some(TextStyle::default().with(|style| {
                    style.font_family = "Ahem".into();
                    style.font_size = Length::Px(16.0);
                })))
            })
            .unwrap();
        extract_draw_list(
            &tree,
            root,
            &mut text,
            &mut PaintCache::new(),
            1.0,
            &mut list,
        );

        renderer
            .prepare_with_resolver(&mut state, &queue, &list, TARGET, SURFACE, &text)
            .unwrap();
        assert_eq!(state.layer_count(), 1);
        let mut encoder = device.create_command_encoder(&Default::default());
        renderer
            .prepare_layers(
                &mut state,
                &mut encoder,
                [SIDE; 2],
                BackdropSource::Clear(wgpu::Color::TRANSPARENT),
            )
            .unwrap();
        let readback = record_pixels(&device, &mut encoder, TARGET, None, |pass| {
            renderer
                .render_screen(&state, &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]))
                .unwrap();
        });
        let pixels = read_pixels(&device, queue.submit([encoder.finish()]), &readback);
        assert_pixel_near(&pixels, 100, 32, [2, 2, 2, 128]);
        assert!(
            pixels
                .iter()
                .any(|pixel| pixel.iter().all(|&channel| channel.abs_diff(128) <= 1)),
            "opaque text at half group opacity"
        );
        assert!(pixels.iter().all(|pixel| pixel[3] <= 128));
    }
}

#[test]
fn translucent_quad_decorations_composite_before_opacity() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    let decoration = list.push_decoration(&QuadDecoration {
        background_clip: BackgroundClip::PaddingBox,
        ring_color: BLUE.modulate_alpha(0.5),
        ring_width: 2.0,
        ring_offset: 2.0,
        shadows: [
            BoxShadow {
                offset: [0.0, 1.0],
                color: BLUE.modulate_alpha(0.5),
                inset: true,
                ..Default::default()
            },
            BoxShadow {
                offset: [6.0, 0.0],
                color: Color::WHITE.modulate_alpha(0.5),
                ..Default::default()
            },
        ]
        .into_iter()
        .collect(),
        ..QuadDecoration::default()
    });
    list.push_quad(
        Rect::new(32.0, 32.0, 32.0, 24.0),
        GREEN.modulate_alpha(0.5),
        fret_render::BorderWidths::all(4.0),
        0.5,
        fret_render::QuadPaint {
            border_color: RED.modulate_alpha(0.5),
            corners: Corners::default(),
            decoration: Some(decoration),
        },
    );
    renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    // The left border and the rightmost shadow pixel each have one 50% paint layer.
    assert_pixel_near(&pixels, 33, 44, [64, 0, 0, 64]);
    assert_pixel_near(&pixels, 69, 44, [64; 4]);
    // Border over shadow, with just the shifted shadow beyond the quad.
    assert_pixel_near(&pixels, 62, 44, [96, 32, 32, 96]);
    assert_pixel_near(&pixels, 64, 44, [64; 4]);
    // The inset bevel covers the fill, with the shifted shadow behind both.
    assert_pixel_near(&pixels, 46, 36, [16, 48, 80, 112]);
    assert_pixel_near(&pixels, 28, 44, [0, 0, 64, 64]);
    assert_pixel_near(&pixels, 67, 44, [32, 32, 96, 96]);
}

#[test]
fn offscreen_backdrop_samples_the_previous_scene_at_fractional_scale_and_translation() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let scale = 1.5;
    let extent = SIDE as f32 / scale;
    let center = extent * 0.5;
    let surface = UiSurface::Offscreen {
        width: extent,
        height: extent,
        scale_factor: scale,
    };
    let mut list = DrawList::new();
    list.push(quad(Rect::new(0.0, 0.0, center, extent), RED));
    list.push(quad(Rect::new(center, 0.0, center, extent), BLUE));
    list.push_transform(Affine2d::translation([0.17, 0.31]).matrix());
    list.push(DrawCmd::BackdropBlur {
        bounds: Rect::new(47.2 / scale, 24.4 / scale, 34.0 / scale, 64.0 / scale),
        corners: Corners::all(10.0 / scale),
        radius: 8.0 / scale,
        opacity: 1.0,
        saturation: 1.0,
    });
    list.push(DrawCmd::PopTransform);
    list.push(quad(
        Rect::new(60.0 / scale, 70.0 / scale, 8.0 / scale, 8.0 / scale),
        GREEN,
    ));
    renderer
        .prepare(&mut state, &queue, &list, TARGET, surface)
        .unwrap();
    assert_eq!(state.backdrop_count(), 1);
    let mut encoder = device.create_command_encoder(&Default::default());
    renderer
        .prepare_layers(
            &mut state,
            &mut encoder,
            [SIDE; 2],
            BackdropSource::Clear(wgpu::Color::TRANSPARENT),
        )
        .unwrap();
    let buffer = record_pixels(&device, &mut encoder, TARGET, None, |pass| {
        renderer
            .render_screen(&state, &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]))
            .unwrap();
    });
    let pixels = read_pixels(&device, queue.submit([encoder.finish()]), &buffer);
    assert_eq!(at(&pixels, 63, 15), [255, 0, 0, 255]);
    assert_eq!(at(&pixels, 64, 15), [0, 0, 255, 255]);
    assert_eq!(at(&pixels, 47, 25), [255, 0, 0, 255]);
    assert_eq!(at(&pixels, 63, 73), [0, 255, 0, 255]);
    for x in [63, 64] {
        let [red, green, blue, alpha] = at(&pixels, x, 50);
        assert_eq!((green, alpha), (0, 255));
        assert!((95..160).contains(&red) && (95..160).contains(&blue));
    }

    let world = UiSurface::WorldSpace3D {
        width: extent,
        height: extent,
        pixels_per_unit: 32.0,
        raster_scale: scale,
        model_matrix: super::IDENTITY,
    };
    renderer
        .prepare(&mut state, &queue, &list, WORLD_TARGET, world)
        .unwrap();
    assert_eq!(state.backdrop_count(), 0);
}

#[test]
fn rotated_quad_antialiases_both_sides_of_the_edge_at_one_sample() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let rotation = Mat4::from_translation(glam::vec3(64.0, 32.4, 0.0))
        * Mat4::from_rotation_z(std::f32::consts::FRAC_PI_4)
        * Mat4::from_scale(glam::Vec3::splat(0.125));
    let mut list = DrawList::new();
    list.push_transform(rotation.to_cols_array_2d());
    list.push(quad(Rect::new(0.0, 0.0, 160.0, 160.0), Color::WHITE));
    list.push(DrawCmd::PopTransform);
    renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    // The sample centers sit 0.283 px outside and 0.424 px inside the rotated edge.
    assert_pixel_near(&pixels, 71, 39, [55; 4]);
    assert_pixel_near(&pixels, 71, 40, [236; 4]);
    assert_eq!(at(&pixels, 71, 38), [0; 4]);
    assert_eq!(at(&pixels, 63, 46), [255; 4]);
}

#[test]
fn scrolled_hairline_keeps_coverage_and_clipped_input_loses_its_ring() {
    let mut tree = UiTree::new();
    let viewport = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(SIDE as f32);
            style.height = Length::Px(64.0);
            style.overflow_x = Overflow::Clip;
            style.overflow_y = Overflow::Scroll;
            style.corners = Corners::all(6.0);
        }),
    );
    let content = tree
        .spawn_child(
            viewport,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.height = Length::Px(96.0);
                style.flex_shrink = 0.0;
            }),
        )
        .unwrap();
    let hairline = tree
        .spawn_child(
            content,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.position = Position::Absolute;
                style.inset.left = Some(Length::Px(8.0));
                style.inset.top = Length::Px(48.875);
                style.width = Length::Px(64.0);
                style.height = Length::Px(0.5);
                style.background = Color::WHITE;
            }),
        )
        .unwrap();
    let input = tree
        .spawn_child(
            content,
            NodeKind::Text("Edit".into()),
            NodeStyle::default().with(|style| {
                style.position = Position::Absolute;
                style.inset.left = Some(Length::Px(8.0));
                style.inset.top = Length::Px(84.0);
                style.width = Length::Px(40.0);
                style.height = Length::Px(12.0);
                style.focus_mode = fret_core::FocusMode::All;
                style.text_color = Color::TRANSPARENT;
                style.background = BLUE;
                style.decoration = Some(QuadDecoration {
                    ring_color: RED,
                    ring_width: 12.0,
                    ..Default::default()
                });
            }),
        )
        .unwrap();
    tree.set_text_input(input, Some(TextEditConfig::default()));

    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    let mut text = TextLayoutCache::new();
    for scale_factor in [1.0, 1.25, 1.5] {
        let extent = SIDE as f32 / scale_factor;
        tree.node_mut(hairline)
            .and_then(|mut node| {
                node.edit_style(|style| {
                    style.inset.top = Length::Px(33.0 / scale_factor - 0.25 + 16.125);
                })
            })
            .unwrap();
        tree.layout(LayoutPass::new(ViewportMetrics::new([extent, 64.0])));
        let _ = tree.set_scroll_offset(viewport, [0.0, 32.0]);
        if tree.focused() != Some(input) {
            assert!(tree.set_focus_in(viewport, input));
        }
        assert!(tree.set_scroll_offset(viewport, [0.0, 16.125]));
        extract_draw_list(
            &tree,
            viewport,
            &mut text,
            &mut PaintCache::new(),
            scale_factor,
            &mut list,
        );
        assert!(list.commands().iter().any(|cmd| matches!(
            cmd,
            DrawCmd::SdfQuad {
                paint: Some(paint),
                ..
            } if list.quad_paint(*paint).is_some_and(|record| record.decoration.is_some())
        )));
        let surface = UiSurface::Offscreen {
            width: extent,
            height: extent,
            scale_factor,
        };
        let stats = renderer
            .prepare(&mut state, &queue, &list, TARGET, surface)
            .unwrap();
        assert_eq!(stats.quad_instances, 1, "scale {scale_factor}");
        let pixels = render_pixels(
            &device,
            &queue,
            &renderer,
            &state,
            [ortho_projection(extent, extent)],
            (TARGET, None),
        );
        // The 0.5 logical-pixel line snaps to one fully covered physical row.
        assert_eq!(at(&pixels, 30, 32), [0; 4]);
        assert_eq!(at(&pixels, 30, 33), [255; 4]);
        assert_eq!(at(&pixels, 30, 31), [0; 4]);
        assert_eq!(at(&pixels, 30, 34), [0; 4]);
        assert_eq!(at(&pixels, 30, (62.0 * scale_factor) as u32), [0; 4]);
    }
}

#[test]
fn scaled_quad_keeps_its_antialiasing_fringe_inside_a_clip() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let transform = Mat4::from_translation(glam::vec3(100.75, 20.0, 0.0))
        * Mat4::from_scale(glam::Vec3::splat(0.125));
    let mut list = DrawList::new();
    // Use a world surface whose model matrix cancels `pixels_to_model` so the
    // fractional gap between the clip and the scaled quad is preserved without snapping.
    let half = SIDE as f32 * 0.5;
    let surface = UiSurface::WorldSpace3D {
        width: SIDE as f32,
        height: SIDE as f32,
        pixels_per_unit: 1.0,
        raster_scale: 1.0,
        model_matrix: (Mat4::from_translation(glam::vec3(half, half, 0.0))
            * Mat4::from_scale(glam::vec3(1.0, -1.0, 1.0)))
        .to_cols_array_2d(),
    };
    // The clip contains only the antialiasing fringe, not the unpadded geometry.
    list.push(DrawCmd::PushClip(ClipShape::rect(Rect::new(
        96.0, 16.0, 4.53125, 32.0,
    ))));
    list.push_transform(transform.to_cols_array_2d());
    list.push(quad(Rect::new(0.0, 0.0, 112.0, 160.0), Color::WHITE));
    list.push(DrawCmd::PopTransform);
    list.push(DrawCmd::PopClip);
    renderer
        .prepare(&mut state, &queue, &list, WORLD_TARGET, surface)
        .unwrap();
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (WORLD_TARGET, Some(1.0)),
    );
    assert_pixel_near(&pixels, 100, 28, [64; 4]);
    assert_eq!(at(&pixels, 101, 28), [0; 4]);
}

#[test]
fn tilted_world_quad_uses_attachment_pixels_for_single_sample_antialiasing() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let model = Mat4::from_translation(glam::vec3(0.05, 0.02, -3.0))
        * Mat4::from_rotation_z(0.35)
        * Mat4::from_rotation_y(70_f32.to_radians());
    let surface = UiSurface::WorldSpace3D {
        width: 1024.0,
        height: 1024.0,
        pixels_per_unit: 512.0,
        raster_scale: 1.0,
        model_matrix: model.to_cols_array_2d(),
    };
    let mut list = DrawList::new();
    list.push(quad(Rect::new(128.0, 224.0, 768.0, 576.0), Color::WHITE));
    renderer
        .prepare(&mut state, &queue, &list, WORLD_TARGET, surface)
        .unwrap();
    let perspective =
        glam::camera::rh::proj::directx::perspective(60_f32.to_radians(), 1.0, 0.1, 10.0);
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [perspective.to_cols_array_2d()],
        (WORLD_TARGET, None),
    );
    // Both samples lie about 0.33 attachment pixels outside the near and far edges.
    for (x, y) in [(50, 56), (71, 56)] {
        let pixel = at(&pixels, x, y);
        assert!(
            (36..=52).contains(&pixel[3]),
            "edge pixel ({x}, {y}) was {pixel:?}"
        );
    }
    assert_eq!(at(&pixels, 64, 64), [255; 4]);
    assert_eq!(at(&pixels, 44, 56), [0; 4]);
}

fn assert_pixel_near(pixels: &[[u8; 4]], x: u32, y: u32, expected: [u8; 4]) {
    let actual = at(pixels, x, y);
    assert!(
        actual
            .into_iter()
            .zip(expected)
            .all(|(actual, expected)| actual.abs_diff(expected) <= 1),
        "pixel ({x}, {y}) was {actual:?}, expected {expected:?}"
    );
}
