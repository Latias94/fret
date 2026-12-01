use fret_render::{
    BorderStyle, ClipShape, Color, Corners, DrawCmd, DrawList, LinearGradient, QuadDecoration,
    Rect, TextureId, UiSurface,
};
use fret_wgpu::{WgpuUiRenderer, ortho_projection};

use super::{
    BLUE, FORMAT, GREEN, RED, SIDE, SURFACE, TARGET, assert_no_upload, at, headless_gpu,
    projection, put, quad, render_pixels, sprite, texture, texture_desc,
};

#[test]
fn translucent_border_clears_the_fill_and_rim_is_one_physical_pixel() {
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
        let decoration = list.push_decoration(QuadDecoration {
            rim_color: BLUE,
            ..QuadDecoration::default()
        });
        list.push_quad(
            Rect::new(16.0 * pixel, 16.0 * pixel, 48.0 * pixel, 24.0 * pixel),
            GREEN,
            fret_render::BorderWidths::all(pixel),
            0.5,
            fret_render::QuadPaint {
                border_color: Color::WHITE.modulate_alpha(0.10),
                corners: Corners::all(4.0 * pixel),
                shadow_blur: 0.0,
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
        assert_pixel_near(&pixels, 32, 18, [0, 128, 0, 128]);
        assert_pixel_near(&pixels, 32, 38, [0, 128, 0, 128]);
        assert_pixel_near(&pixels, 16, 16, [0; 4]);
    }
}

#[test]
fn dashed_border_and_linear_gradient_share_the_solid_quad_batch() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    let decoration = list.push_decoration(QuadDecoration {
        border_style: BorderStyle::Dashed,
        gradient: Some(LinearGradient {
            angle: std::f32::consts::FRAC_PI_2,
            start: RED.modulate_alpha(0.0),
            end: BLUE,
        }),
        ..QuadDecoration::default()
    });
    list.push_quad(
        Rect::new(8.0, 8.0, 48.0, 32.0),
        GREEN,
        fret_render::BorderWidths([0.0, 0.0, 1.0, 0.0]),
        0.5,
        fret_render::QuadPaint {
            border_color: Color::WHITE,
            corners: Corners::all(4.0),
            shadow_blur: 0.0,
            decoration: Some(decoration),
        },
    );
    let decoration = list.push_decoration(QuadDecoration {
        gradient: Some(LinearGradient {
            angle: 0.0,
            start: GREEN,
            end: BLUE,
        }),
        ..QuadDecoration::default()
    });
    list.push_quad(
        Rect::new(64.0, 8.0, 48.0, 32.0),
        RED,
        fret_render::BorderWidths([0.0, 0.0, 1.0, 0.0]),
        1.0,
        fret_render::QuadPaint {
            border_color: Color::WHITE,
            corners: Corners::all(4.0),
            shadow_blur: 0.0,
            decoration: Some(decoration),
        },
    );
    list.push(quad(Rect::new(8.0, 56.0, 16.0, 16.0), RED));
    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    assert_eq!((stats.quad_instances, stats.draw_calls), (3, 1));
    assert_eq!(stats.instance_upload_bytes, 3 * 64 + 2 * (48 + 112));
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    let dash_band = (14..50).map(|x| at(&pixels, x, 8));
    assert!(dash_band.clone().filter(|pixel| pixel[3] >= 126).count() >= 8);
    assert!(dash_band.filter(|pixel| *pixel == [0; 4]).count() >= 4);
    assert!((70..106).all(|x| at(&pixels, x, 8) == [255; 4]));
    assert_pixel_near(&pixels, 32, 15, [0, 0, 30, 30]);
    assert_pixel_near(&pixels, 32, 32, [0, 0, 98, 98]);
    assert_pixel_near(&pixels, 48, 32, [0, 0, 98, 98]);
    assert_pixel_near(&pixels, 88, 24, [0, 125, 130, 255]);
    assert_eq!(at(&pixels, 16, 64), [255, 0, 0, 255]);
    assert_no_upload(
        renderer
            .prepare(&mut state, &queue, &list, TARGET, SURFACE)
            .unwrap(),
    );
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
    renderer.register_external_texture(TextureId(1), texture_desc(&backing));
    // This sprite only overlaps the out-of-clip portion of the ring.
    list.push(sprite(1, Rect::new(77.0, 34.0, 1.0, 4.0), Color::WHITE));
    let panel = Rect::new(84.0, 27.0, 10.0, 22.0);
    list.push(DrawCmd::PushClip(ClipShape::rect(panel)));
    list.push(DrawCmd::PushClip(ClipShape::new(panel, Corners::all(2.0))));
    let decoration = list.push_decoration(QuadDecoration {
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
                shadow_blur: 0.0,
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
    assert_eq!(at(&pixels, 77, 36), [0, 0, 255, 255]);
    assert_pixel_near(&pixels, 76, 36, [0, 0, 64, 64]);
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
fn abutting_ring_and_contact_shadow_keep_the_quads_edge_coverage() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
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
                shadow_color: BLUE,
                shadow_offset: [12.0, 0.0],
                ..Default::default()
            },
        ),
        (
            80.5,
            QuadDecoration {
                shadow_color: BLUE,
                shadow_offset: [12.0, 0.0],
                ring_color: BLUE,
                ring_width: 1.0,
                ..Default::default()
            },
        ),
    ] {
        let decoration = list.push_decoration(decoration);
        list.push_quad(
            Rect::new(x, 16.0, 16.0, 16.0),
            GREEN,
            fret_render::BorderWidths::default(),
            1.0,
            fret_render::QuadPaint {
                border_color: Color::TRANSPARENT,
                corners: Corners::default(),
                shadow_blur: 0.0,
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
    assert_pixel_near(&pixels, 16, 24, [0, 128, 128, 255]);
    assert_pixel_near(&pixels, 48, 24, [0, 128, 128, 255]);
    assert_pixel_near(&pixels, 47, 24, [0, 0, 128, 128]);
    assert_pixel_near(&pixels, 80, 24, [0, 128, 128, 255]);
    assert_pixel_near(&pixels, 79, 24, [0, 0, 128, 128]);
}

#[test]
fn contact_shadow_is_continuous_across_alpha_and_caster_collapse() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    let lower_alpha = list.push_decoration(QuadDecoration {
        shadow_color: Color::from_linear(0.0, 0.0, 0.0, 0.49),
        ..Default::default()
    });
    let [thin, collapsed] = [-7.99, -8.01].map(|shadow_spread| {
        list.push_decoration(QuadDecoration {
            shadow_spread,
            ..Default::default()
        })
    });
    for (x, decoration) in [
        (16.0, None),
        (48.0, Some(lower_alpha)),
        (80.0, Some(thin)),
        (112.0, Some(collapsed)),
    ] {
        list.push_quad(
            Rect::new(x, 16.0, 16.0, 16.0),
            GREEN,
            fret_render::BorderWidths::default(),
            1.0,
            fret_render::QuadPaint {
                border_color: Color::TRANSPARENT,
                corners: Corners::default(),
                shadow_blur: 2.0,
                decoration,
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
    assert!((1..=5).contains(&default.saturating_sub(authored)));
    assert_pixel_near(&pixels, 79, 24, [0, 0, 0, 128]);
    assert_pixel_near(&pixels, 111, 24, [0, 0, 0, 128]);
    assert_eq!(at(&pixels, 110, 24), [0; 4]);
}

#[test]
fn inactive_rings_add_neither_upload_bytes_nor_pixels() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    for (x, ring_width, ring_color) in [(16.0, 0.0, BLUE), (48.0, 4.0, BLUE.modulate_alpha(0.0))] {
        let decoration = list.push_decoration(QuadDecoration {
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
                shadow_blur: 0.0,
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
fn dual_shadow_draws_contact_and_offset_tint_and_preserves_the_last_clipped_pixel() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    let shadow = |list: &mut DrawList, bounds, shadow_blur, shadow_offset, shadow_spread| {
        let decoration = list.push_decoration(QuadDecoration {
            shadow_offset,
            shadow_spread,
            shadow_color: BLUE.modulate_alpha(0.5),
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
                shadow_blur,
                decoration: Some(decoration),
            },
        );
    };
    shadow(
        &mut list,
        Rect::new(16.0, 32.0, 16.0, 16.0),
        2.0,
        [10.0, 6.0],
        2.0,
    );
    shadow(
        &mut list,
        Rect::new(64.0, 16.0, 24.0, 24.0),
        -2.0,
        [2.0, 1.0],
        3.0,
    );
    // The entire clip lies beyond the shifted caster's left edge at x = 73.75.
    list.push(DrawCmd::PushClip(ClipShape::rect(Rect::new(
        73.0, 90.0, 0.625, 12.0,
    ))));
    shadow(
        &mut list,
        Rect::new(96.0, 88.0, 16.0, 16.0),
        0.0,
        [-22.0, 0.0],
        0.25,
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
    assert_pixel_near(&pixels, 15, 39, [0, 0, 128, 128]);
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
    let decoration = list.push_decoration(QuadDecoration {
        shadow_offset: [16.0, 0.0],
        shadow_color: BLUE.modulate_alpha(0.5),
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
            shadow_blur: -1.0,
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
