use fret_render::{
    Affine2d, BackgroundClip, BorderStyle, BorderWidths, BoxShadow, ClipShape, Color, Corners,
    DrawCmd, DrawList, Gradient, GradientColorSpace, GradientStop, QuadDecoration, QuadPaint, Rect,
    TextureId, UiSurface,
};
use fret_wgpu::{WgpuUiRenderer, ortho_projection};

use super::{
    BLUE, FORMAT, GREEN, RED, SIDE, SURFACE, TARGET, assert_no_upload, at, headless_gpu,
    projection, put, render_pixels, sprite, texture, texture_desc,
};

#[test]
fn stacked_outer_shadows_and_one_logical_pixel_inset_bevels_are_sharp_at_each_dpi() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    for scale_factor in [1.0, 1.25, 1.5, 2.0] {
        let pixel = 1.0 / scale_factor;
        let logical = SIDE as f32 * pixel;
        let surface = UiSurface::Offscreen {
            width: logical,
            height: logical,
            scale_factor,
        };
        list.clear();
        let decoration = list.push_decoration(&QuadDecoration {
            background_clip: BackgroundClip::PaddingBox,
            shadows: [
                BoxShadow {
                    offset: [0.0, 3.0],
                    color: Color::BLACK.modulate_alpha(0.5),
                    ..Default::default()
                },
                BoxShadow {
                    offset: [0.0, 1.0],
                    color: BLUE,
                    inset: true,
                    ..Default::default()
                },
                BoxShadow {
                    offset: [0.0, 2.0],
                    color: RED.modulate_alpha(0.5),
                    ..Default::default()
                },
                BoxShadow {
                    offset: [0.0, -1.0],
                    color: RED,
                    inset: true,
                    ..Default::default()
                },
            ]
            .into_iter()
            .collect(),
            ..QuadDecoration::default()
        });
        list.push_quad(
            Rect::new(16.0 * pixel, 16.0 * pixel, 48.0 * pixel, 24.0 * pixel),
            GREEN,
            BorderWidths::all(pixel),
            0.5,
            QuadPaint {
                border_color: Color::WHITE.modulate_alpha(0.10),
                corners: Corners::all(4.0 * pixel),
                decoration: Some(decoration),
            },
        );
        let stats = renderer
            .prepare(&mut state, &queue, &list, TARGET, surface)
            .unwrap();
        assert_eq!((stats.quad_instances, stats.draw_calls), (1, 1));
        let pixels = render_pixels(
            &device,
            &queue,
            &renderer,
            &state,
            [ortho_projection(logical, logical)],
            (TARGET, None),
        );
        assert_pixel_near(&pixels, 32, 15, [0; 4]);
        assert_pixel_near(&pixels, 32, 16, [13; 4]);
        assert_pixel_near(&pixels, 32, 17, [0, 0, 128, 128]);
        let fraction = scale_factor - 1.0;
        let bevel = (127.5 * fraction).round() as u8;
        let fill = (127.5 * (1.0 - fraction)).round() as u8;
        assert_pixel_near(&pixels, 32, 18, [0, fill, bevel, 128]);
        assert_pixel_near(&pixels, 32, 19, [0, 128, 0, 128]);
        assert_pixel_near(&pixels, 32, 37, [bevel, fill, 0, 128]);
        assert_pixel_near(&pixels, 32, 38, [128, 0, 0, 128]);
        assert_pixel_near(&pixels, 32, 40, [64, 0, 0, 96]);
        assert_pixel_near(&pixels, 15, 32, [0; 4]);
        assert_pixel_near(&pixels, 64, 32, [0; 4]);
        assert_pixel_near(&pixels, 16, 16, [0; 4]);
    }
}

#[test]
fn background_clip_keeps_dashes_on_the_fill_and_solids_can_use_either_box() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    for (x, background_clip, border_style) in [
        (4.0, BackgroundClip::BorderBox, BorderStyle::Solid),
        (46.0, BackgroundClip::PaddingBox, BorderStyle::Solid),
        (88.0, BackgroundClip::PaddingBox, BorderStyle::Dashed),
    ] {
        let decoration = list.push_decoration(&QuadDecoration {
            background_clip,
            border_style,
            ..Default::default()
        });
        list.push_quad(
            Rect::new(x, 8.0, 36.0, 28.0),
            GREEN,
            BorderWidths::all(2.0),
            1.0,
            QuadPaint {
                border_color: RED.modulate_alpha(0.5),
                decoration: Some(decoration),
                ..Default::default()
            },
        );
    }
    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    assert_eq!((stats.quad_instances, stats.draw_calls), (3, 1));
    assert_eq!(stats.instance_upload_bytes, 3 * (64 + 48) + 2 * 32);
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    assert_pixel_near(&pixels, 16, 8, [128, 128, 0, 255]);
    assert_pixel_near(&pixels, 58, 8, [128, 0, 0, 128]);
    for x in [16, 58, 100] {
        assert_eq!(at(&pixels, x, 16), [0, 255, 0, 255]);
    }
    let dash_band = (91..120).map(|x| at(&pixels, x, 8)).collect::<Vec<_>>();
    assert!(dash_band.iter().all(|pixel| pixel[3] == 255));
    assert!(dash_band.iter().any(|pixel| pixel[0].abs_diff(128) <= 1));
    assert!(dash_band.contains(&[0, 255, 0, 255]));
    assert_no_upload(
        renderer
            .prepare(&mut state, &queue, &list, TARGET, SURFACE)
            .unwrap(),
    );
}

#[test]
fn gradient_kinds_and_color_spaces_use_all_stop_words_and_premultiply_alpha() {
    // An odd snapped size puts the center of each gradient at a pixel center.
    const SIZE: f32 = 33.0;
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    let stops = || {
        [
            (1.0, BLUE.modulate_alpha(0.0)),
            (0.8, Color::WHITE),
            (0.2, GREEN),
            (0.25, Color::BLACK),
            (0.75, Color::WHITE),
            (0.9, RED.modulate_alpha(0.0)),
            (0.125, RED),
            (0.95, BLUE.modulate_alpha(0.0)),
        ]
        .map(|(offset, color)| GradientStop { offset, color })
        .into_iter()
        .collect()
    };
    for (x, color_space) in [
        (4, GradientColorSpace::Linear),
        (46, GradientColorSpace::Srgb),
        (88, GradientColorSpace::Oklab),
    ] {
        for (y, gradient) in [
            (
                4,
                Gradient::Linear {
                    angle: 0.0,
                    stops: stops(),
                    color_space,
                },
            ),
            (
                46,
                Gradient::Radial {
                    center: [0.5; 2],
                    radius: [16.0 / SIZE, 12.0 / SIZE],
                    stops: stops(),
                    color_space,
                },
            ),
            (
                88,
                Gradient::Conic {
                    center: [0.5; 2],
                    start_angle: std::f32::consts::FRAC_PI_2,
                    stops: stops(),
                    color_space,
                },
            ),
        ] {
            let decoration = list.push_decoration(&QuadDecoration {
                gradient: Some(gradient),
                ..Default::default()
            });
            list.push_quad(
                Rect::new(x as f32, y as f32, SIZE, SIZE),
                BLUE,
                BorderWidths::default(),
                1.0,
                QuadPaint {
                    decoration: Some(decoration),
                    ..Default::default()
                },
            );
        }
    }
    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    assert_eq!((stats.quad_instances, stats.draw_calls), (9, 1));
    assert_eq!(stats.instance_upload_bytes, 9 * (64 + 13 * 16));
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    for (x, midpoint) in [(4, 128), (46, 55), (88, 32)] {
        for (mx, my) in [(x + 16, 20), (x + 24, 62), (x + 16, 56), (x + 16, 95)] {
            assert_pixel_near(&pixels, mx, my, [midpoint, midpoint, midpoint, 255]);
        }
        // The linear sample is at 28.5 / 33, between the 0.8 and 0.9 stops.
        assert_pixel_near(&pixels, x + 28, 20, [93; 4]);
        for (tx, ty) in [(x + 30, 62), (x + 22, 110)] {
            assert_pixel_near(&pixels, tx, ty, [64; 4]);
        }
        assert_pixel_near(&pixels, x + 1, 20, [255, 0, 0, 255]);
        assert_pixel_near(&pixels, x + 16, 76, [0; 4]);
    }
}

#[test]
fn focus_ring_clears_the_parent_clip_and_respects_surface_bounds_and_paint_order() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    let backing = texture(
        &device,
        1,
        1,
        FORMAT,
        wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
    );
    put(&queue, &backing, &[255, 255, 0, 255]);
    renderer
        .register_external_texture(TextureId(1), texture_desc(&backing))
        .unwrap();
    // This sprite only overlaps the out-of-clip portion of the ring.
    list.push(sprite(1, Rect::new(77.0, 34.0, 1.0, 4.0), Color::WHITE));
    let panel = Rect::new(84.0, 27.0, 10.0, 22.0);
    list.push(DrawCmd::PushClip(ClipShape::rect(panel)));
    list.push(DrawCmd::PushClip(ClipShape::new(panel, Corners::all(2.0))));
    let decoration = list.push_decoration(&QuadDecoration {
        ring_width: 2.25,
        ring_offset: 1.0,
        ring_color: BLUE,
        ..QuadDecoration::default()
    });
    let focus = |list: &mut DrawList, bounds| {
        list.push_quad(
            bounds,
            GREEN,
            fret_render::BorderWidths::all(1.0),
            1.0,
            fret_render::QuadPaint {
                border_color: RED,
                corners: Corners::default(),
                decoration: Some(decoration),
            },
        )
    };
    focus(&mut list, Rect::new(80.0, 28.0, 15.0, 20.0));
    list.push(DrawCmd::PopClip);
    list.push(DrawCmd::PopClip);
    // This quad is fully clipped even though its ring would intersect the clip.
    list.push(DrawCmd::PushClip(ClipShape::new(
        Rect::new(8.0, 8.0, 10.0, 10.0),
        Corners::all(2.0),
    )));
    focus(&mut list, Rect::new(19.0, 8.0, 10.0, 10.0));
    list.push(DrawCmd::PopClip);
    let surface = UiSurface::Offscreen {
        width: 96.0,
        height: SIDE as f32,
        scale_factor: 1.0,
    };
    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, surface)
        .unwrap();
    // The projection leaves pixels on the target beyond the prepared surface's right edge.
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    assert_eq!(at(&pixels, 89, 28), [255, 0, 0, 255]);
    assert_eq!(at(&pixels, 86, 36), [0, 255, 0, 255]);
    assert_eq!(at(&pixels, 82, 36), [0; 4]);
    assert_eq!(at(&pixels, 89, 27), [0; 4]);
    assert_eq!(at(&pixels, 89, 26), [0, 0, 255, 255]);
    // The snapped outer distance is 3 px (1 px offset plus a 2 px stroke).
    assert_eq!(at(&pixels, 77, 36), [0, 0, 255, 255]);
    assert_eq!(at(&pixels, 76, 36), [0; 4]);
    assert_eq!(at(&pixels, 75, 36), [0; 4]);
    assert_eq!(at(&pixels, 96, 36), [0; 4]);
    assert_eq!(at(&pixels, 17, 13), [0; 4]);
    assert_eq!(at(&pixels, 31, 13), [0; 4]);
    assert_eq!(
        (
            stats.quad_instances,
            stats.sprite_instances,
            stats.draw_calls
        ),
        (1, 1, 2)
    );
}

#[test]
fn abutting_ring_keeps_edge_coverage_without_a_shadow_contact_band() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    // A vertical shear keeps the left edges at half-pixel X coordinates.
    list.push_transform(Affine2d::from_cols([1.0, 1.0 / 32.0], [0.0, 1.0], [0.0; 2]).matrix());
    for (x, decoration) in [
        (
            16.5,
            QuadDecoration {
                ring_color: BLUE,
                ring_width: 2.0,
                ..Default::default()
            },
        ),
        (
            48.5,
            QuadDecoration {
                shadows: [BoxShadow {
                    color: BLUE,
                    offset: [12.0, 0.0],
                    ..Default::default()
                }]
                .into_iter()
                .collect(),
                ..Default::default()
            },
        ),
        (
            80.5,
            QuadDecoration {
                shadows: [BoxShadow {
                    color: BLUE,
                    offset: [12.0, 0.0],
                    ..Default::default()
                }]
                .into_iter()
                .collect(),
                ring_color: BLUE,
                ring_width: 1.0,
                ..Default::default()
            },
        ),
    ] {
        let decoration = list.push_decoration(&decoration);
        list.push_quad(
            Rect::new(x, 16.0, 16.0, 16.0),
            GREEN,
            fret_render::BorderWidths::default(),
            1.0,
            fret_render::QuadPaint {
                border_color: Color::TRANSPARENT,
                corners: Corners::default(),
                decoration: Some(decoration),
            },
        );
    }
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
    assert_pixel_near(&pixels, 16, 24, [0, 128, 128, 255]);
    assert_pixel_near(&pixels, 48, 24, [0, 128, 0, 128]);
    assert_pixel_near(&pixels, 47, 24, [0; 4]);
    assert_pixel_near(&pixels, 80, 24, [0, 128, 128, 255]);
    assert_pixel_near(&pixels, 79, 24, [0, 0, 128, 128]);
}

#[test]
fn blurred_outer_shadows_scale_with_alpha_and_vanish_for_a_collapsed_caster() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    for (x, alpha, spread) in [
        (16.0, 0.5, 0.0),
        (48.0, 0.25, 0.0),
        (80.0, 0.5, -7.99),
        (112.0, 0.5, -8.01),
    ] {
        let decoration = list.push_decoration(&QuadDecoration {
            shadows: [BoxShadow {
                blur: 2.0,
                spread,
                color: Color::BLACK.modulate_alpha(alpha),
                ..Default::default()
            }]
            .into_iter()
            .collect(),
            ..Default::default()
        });
        list.push_quad(
            Rect::new(x, 16.0, 16.0, 16.0),
            GREEN,
            fret_render::BorderWidths::default(),
            1.0,
            fret_render::QuadPaint {
                border_color: Color::TRANSPARENT,
                corners: Corners::default(),
                decoration: Some(decoration),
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
    let default = at(&pixels, 15, 24)[3];
    let authored = at(&pixels, 47, 24)[3];
    assert!(default > 0 && default.abs_diff(authored * 2) <= 1);
    assert_pixel_near(&pixels, 79, 24, [0; 4]);
    assert_pixel_near(&pixels, 111, 24, [0; 4]);
    assert_eq!(at(&pixels, 110, 24), [0; 4]);
}

#[test]
fn inactive_rings_add_neither_upload_bytes_nor_pixels() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    for (x, ring_width, ring_color) in [(16.0, 0.0, BLUE), (48.0, 4.0, BLUE.modulate_alpha(0.0))] {
        let decoration = list.push_decoration(&QuadDecoration {
            ring_width,
            ring_offset: 2.0,
            ring_color,
            ..QuadDecoration::default()
        });
        list.push_quad(
            Rect::new(x, 16.0, 16.0, 16.0),
            GREEN,
            fret_render::BorderWidths::default(),
            1.0,
            fret_render::QuadPaint {
                border_color: Color::TRANSPARENT,
                corners: Corners::default(),
                decoration: Some(decoration),
            },
        );
    }
    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    assert_eq!((stats.quad_instances, stats.draw_calls), (2, 1));
    assert_eq!(stats.instance_upload_bytes, 2 * 64);
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    for x in [16, 48] {
        assert_eq!(at(&pixels, x, 24), [0, 255, 0, 255]);
        for gap in 1..=7 {
            assert_eq!(at(&pixels, x - gap, 24), [0; 4]);
        }
    }
}

#[test]
fn offset_shadow_preserves_its_tint_and_the_last_clipped_pixel_without_contact() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    let shadow = |list: &mut DrawList, bounds, offset, blur, spread, inset| {
        let decoration = list.push_decoration(&QuadDecoration {
            shadows: [BoxShadow {
                offset,
                blur,
                spread,
                inset,
                color: BLUE.modulate_alpha(0.5),
            }]
            .into_iter()
            .collect(),
            ..QuadDecoration::default()
        });
        list.push_quad(
            bounds,
            Color::WHITE,
            fret_render::BorderWidths::default(),
            1.0,
            fret_render::QuadPaint {
                border_color: Color::TRANSPARENT,
                corners: Corners::default(),
                decoration: Some(decoration),
            },
        );
    };
    shadow(
        &mut list,
        Rect::new(16.0, 32.0, 16.0, 16.0),
        [10.0, 6.0],
        2.0,
        2.0,
        false,
    );
    shadow(
        &mut list,
        Rect::new(64.0, 16.0, 24.0, 24.0),
        [2.0, 1.0],
        2.0,
        3.0,
        true,
    );
    // The entire clip lies beyond the shifted caster's left edge at x = 73.75.
    list.push(DrawCmd::PushClip(ClipShape::rect(Rect::new(
        73.0, 90.0, 0.625, 12.0,
    ))));
    shadow(
        &mut list,
        Rect::new(96.0, 88.0, 16.0, 16.0),
        [-22.0, 0.0],
        0.0,
        0.25,
        false,
    );
    list.push(DrawCmd::PopClip);
    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    assert_eq!((stats.quad_instances, stats.draw_calls), (3, 1));
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    assert_eq!(at(&pixels, 14, 39), [0; 4]);
    assert_pixel_near(&pixels, 15, 39, [0; 4]);
    assert_eq!(at(&pixels, 23, 39), [255; 4]);
    let [red, green, blue, alpha] = at(&pixels, 40, 49);
    assert_eq!((red, green), (0, 0));
    assert!(blue == alpha && blue > 100);
    assert!((1..alpha).contains(&at(&pixels, 46, 49)[3]));
    let [red, green, blue, alpha] = at(&pixels, 64, 28);
    assert!(red < 155 && red == green && blue == 255 && alpha == 255);
    assert_eq!(at(&pixels, 63, 28), [0; 4]);
    assert_pixel_near(&pixels, 73, 96, [0, 0, 32, 32]);
    assert_eq!(at(&pixels, 74, 96), [0; 4]);
}

#[test]
fn inset_shadow_only_tints_the_covered_interior_of_a_translucent_border() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    // Keep the vertical edges fractional to exercise both partial-coverage bands.
    list.push_transform(Affine2d::from_cols([1.0, 1.0 / 32.0], [0.0, 1.0], [0.0; 2]).matrix());
    let decoration = list.push_decoration(&QuadDecoration {
        background_clip: BackgroundClip::PaddingBox,
        shadows: [BoxShadow {
            offset: [16.0, 0.0],
            blur: 1.0,
            color: BLUE.modulate_alpha(0.5),
            inset: true,
            ..Default::default()
        }]
        .into_iter()
        .collect(),
        ..Default::default()
    });
    list.push_quad(
        Rect::new(16.25, 16.0, 40.0, 32.0),
        GREEN,
        fret_render::BorderWidths([4.25, 4.0, 4.0, 4.0]),
        1.0,
        fret_render::QuadPaint {
            border_color: RED.modulate_alpha(0.5),
            corners: Corners::all(6.0),
            decoration: Some(decoration),
        },
    );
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
    assert_eq!(at(&pixels, 15, 32), [0; 4]);
    assert_pixel_near(&pixels, 16, 32, [96, 0, 0, 96]);
    assert_pixel_near(&pixels, 19, 32, [128, 0, 0, 128]);
    // The inner edge splits this pixel equally between border and shadowed fill.
    assert_pixel_near(&pixels, 20, 32, [64, 64, 64, 191]);
    assert_pixel_near(&pixels, 21, 32, [0, 128, 128, 255]);
    assert_pixel_near(&pixels, 40, 32, [0, 255, 0, 255]);
}

fn assert_pixel_near(pixels: &[[u8; 4]], x: u32, y: u32, expected: [u8; 4]) {
    let actual = at(pixels, x, y);
    assert!(
        actual
            .into_iter()
            .zip(expected)
            .all(|(actual, target)| actual.abs_diff(target) <= 1),
        "pixel ({x}, {y}) was {actual:?}, expected {expected:?}"
    );
}
