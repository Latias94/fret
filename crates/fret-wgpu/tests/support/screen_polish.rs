use fret_render::{
    ClipShape, Color, Corners, DrawCmd, DrawList, Icon, IconPath, IconStyle, LinearGradient,
    QuadDecoration, Rect, TextureId, UiSurface, UvRect,
};
use fret_wgpu::{BackdropSource, RenderError, WgpuUiRenderer};

use super::{
    BLUE, FORMAT, GREEN, RED, SIDE, TARGET, at, headless_gpu, put, quad, read_pixels,
    record_pixels, texture, texture_desc,
};

#[test]
fn fractional_dpi_keeps_shared_panel_edges_and_hairlines_on_the_same_pixels() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    for (scale_factor, left, left_width, split_pixel, negative_x, expected_red) in [
        (1.25, 4.2, 37.0, 52, -2.0, 45),
        (1.5, 4.1, 30.9, 53, -1.0, 27),
    ] {
        let extent = SIDE as f32 / scale_factor;
        // Both splits are half-pixel ties at their shared layout endpoints.
        let split = left + left_width;
        let surface = UiSurface::ScreenOverlay {
            width: extent,
            height: extent,
            scale_factor,
        };
        let mut commands = DrawList::new();
        commands.push(quad(Rect::new(left, 0.0, left_width, extent), RED));
        commands.push(quad(Rect::new(split, 0.0, extent - split, extent), BLUE));
        commands.push_quad(
            Rect::new(
                10.2 / scale_factor,
                22.6 / scale_factor,
                20.0 / scale_factor,
                10.0 / scale_factor,
            ),
            GREEN,
            fret_render::BorderWidths::all(1.0),
            1.0,
            fret_render::QuadPaint {
                border_color: Color::WHITE,
                corners: Corners::default(),
                shadow_blur: 0.0,
                decoration: None,
            },
        );
        commands.push(quad(
            Rect::new(59.6 / scale_factor, 18.0 / scale_factor, 0.5, 8.0),
            Color::WHITE,
        ));
        commands.push(quad(
            Rect::new(80.0 / scale_factor, 22.6 / scale_factor, 8.0, 0.7),
            Color::WHITE,
        ));
        let gradient = commands.push_decoration(QuadDecoration {
            gradient: Some(LinearGradient {
                angle: 0.0,
                start: Color::BLACK,
                end: RED,
            }),
            ..Default::default()
        });
        commands.push_quad(
            Rect::new(negative_x, 78.0 / scale_factor, 16.0, 12.0),
            Color::BLACK,
            fret_render::BorderWidths::default(),
            1.0,
            fret_render::QuadPaint {
                border_color: Color::TRANSPARENT,
                corners: Corners::default(),
                shadow_blur: 0.0,
                decoration: Some(gradient),
            },
        );
        let stats = renderer
            .prepare(&mut state, &queue, &commands, TARGET, surface)
            .unwrap();
        assert_eq!(stats.draw_calls, 1);
        let mut encoder = device.create_command_encoder(&Default::default());
        let pixels = record_pixels(&device, &mut encoder, TARGET, None, |pass| {
            renderer
                .render_screen(&state, &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]))
                .unwrap()
        });
        let pixels = read_pixels(&device, queue.submit([encoder.finish()]), &pixels);
        assert_eq!(at(&pixels, split_pixel - 1, 60), [255, 0, 0, 255]);
        assert_eq!(at(&pixels, split_pixel, 60), [0, 0, 255, 255]);
        assert_eq!(at(&pixels, 20, 22), [255, 0, 0, 255]);
        let edge_pixels = scale_factor.round() as u32;
        for y in 23..23 + edge_pixels {
            assert_eq!(at(&pixels, 20, y), [255; 4]);
        }
        assert_eq!(at(&pixels, 20, 23 + edge_pixels), [0, 255, 0, 255]);
        assert_eq!(at(&pixels, 59, 22), [0, 0, 255, 255]);
        assert_eq!(at(&pixels, 60, 22), [255; 4]);
        assert_eq!(at(&pixels, 61, 22), [0, 0, 255, 255]);
        assert_eq!(at(&pixels, 84, 22), [0, 0, 255, 255]);
        assert_eq!(at(&pixels, 84, 23), [255; 4]);
        assert_eq!(at(&pixels, 84, 24), [0, 0, 255, 255]);
        // The clipped left edge snaps from -2.5 to -2 or from -1.5 to -1.
        // The visible gradient at x=1.5 measures that edge even though it is offscreen.
        let [red, g, b, a] = at(&pixels, 1, 84);
        assert_eq!([g, b, a], [0, 0, 255]);
        assert!(
            red.abs_diff(expected_red) <= 1,
            "scale {scale_factor}: {red}"
        );
    }
}

#[test]
fn fractional_dpi_snaps_clip_texture_icon_and_backdrop_bounds_together() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let backing = texture(
        &device,
        1,
        1,
        FORMAT,
        wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
    );
    put(&queue, &backing, &[255; 4]);
    let texture = TextureId(1);
    renderer.register_external_texture(texture, texture_desc(&backing));
    let icon = Icon::new([IconPath::new("M3 3H21V21H3Z", IconStyle::Fill)]);
    let mut capture = |scale_factor, offset: f32| {
        let extent = SIDE as f32 / scale_factor;
        let surface = UiSurface::ScreenOverlay {
            width: extent,
            height: extent,
            scale_factor,
        };
        let rect = |x: f32, y: f32, w: f32, h: f32| {
            Rect::new(
                (x + offset) / scale_factor,
                (y + offset) / scale_factor,
                w / scale_factor,
                h / scale_factor,
            )
        };
        let corners = Corners::all(4.0);
        let mut list = DrawList::new();
        let bounds = rect(8.0, 8.0, 24.0, 24.0);
        list.push(DrawCmd::PushClip(ClipShape::new(bounds, corners)));
        list.push(quad(bounds, RED));
        list.push(DrawCmd::PopClip);
        list.push_sprite(
            rect(40.0, 8.0, 24.0, 24.0),
            texture,
            UvRect::FULL,
            GREEN,
            fret_render::TexturePaint {
                corners,
                nine_slice: None,
            },
        );
        list.push_external_texture(
            rect(72.0, 8.0, 24.0, 24.0),
            texture,
            UvRect::FULL,
            BLUE,
            corners,
        );
        list.push_icon(&icon, rect(8.0, 40.0, 24.0, 24.0), Color::WHITE);
        list.push(quad(
            Rect::new(0.0, 72.0 / scale_factor, 64.0 / scale_factor, extent),
            RED,
        ));
        list.push(quad(
            Rect::new(64.0 / scale_factor, 72.0 / scale_factor, extent, extent),
            BLUE,
        ));
        let blur_bounds = rect(52.0, 88.0, 24.0, 24.0);
        list.push(DrawCmd::PushClip(ClipShape::rect(blur_bounds)));
        list.push(DrawCmd::BackdropBlur {
            bounds: blur_bounds,
            corners,
            radius: 5.0,
            opacity: 1.0,
        });
        list.push(DrawCmd::PopClip);
        renderer
            .prepare(&mut state, &queue, &list, TARGET, surface)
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
        let pixels = record_pixels(&device, &mut encoder, TARGET, None, |pass| {
            renderer
                .render_screen(&state, &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]))
                .unwrap()
        });
        read_pixels(&device, queue.submit([encoder.finish()]), &pixels)
    };
    for scale_factor in [1.25, 1.5] {
        let aligned = capture(scale_factor, 0.0);
        assert_eq!(at(&aligned, 8, 20), [255, 0, 0, 255]);
        assert_eq!(at(&aligned, 40, 20), [0, 255, 0, 255]);
        assert_eq!(at(&aligned, 72, 20), [0, 0, 255, 255]);
        for x in [20, 52, 84] {
            assert_eq!(at(&aligned, x, 7), [0; 4]);
            assert_eq!(at(&aligned, x, 8)[3], 255);
        }
        assert_eq!(at(&aligned, 20, 52), [255; 4]);
        assert_eq!(at(&aligned, 64, 87), [0, 0, 255, 255]);
        assert!((1..255).contains(&at(&aligned, 64, 88)[0]));
        assert!((1..255).contains(&at(&aligned, 64, 100)[0]));
        assert!(
            capture(scale_factor, 0.4) == aligned,
            "fractional geometry must share snapped edges at scale {scale_factor}"
        );
    }
}

#[test]
fn floating_backdrop_samples_the_earlier_ui_and_leaves_other_pixels_sharp() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    let screen = UiSurface::ScreenOverlay {
        width: SIDE as f32,
        height: SIDE as f32,
        scale_factor: 1.0,
    };
    list.push(quad(Rect::new(0.0, 0.0, 64.0, 128.0), RED));
    list.push(quad(Rect::new(64.0, 0.0, 64.0, 128.0), BLUE));
    let clear = BackdropSource::Clear(wgpu::Color::BLACK);
    let mut encoder = device.create_command_encoder(&Default::default());
    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, screen)
        .unwrap();
    renderer
        .prepare_layers(&mut state, &mut encoder, [SIDE; 2], clear)
        .unwrap();
    assert_eq!(stats.draw_calls, 1);
    assert_eq!(state.backdrop_count(), 0);

    list.push(DrawCmd::BackdropBlur {
        bounds: Rect::new(47.0, 24.0, 34.0, 60.0),
        corners: Corners::all(12.0),
        radius: 5.0,
        opacity: 1.0,
    });
    list.push(quad(Rect::new(64.0, 70.0, 8.0, 10.0), GREEN));
    renderer
        .prepare(&mut state, &queue, &list, TARGET, screen)
        .unwrap();
    assert_eq!(state.backdrop_count(), 1);
    let _ = record_pixels(&device, &mut encoder, TARGET, None, |pass| {
        assert!(matches!(
            renderer.render_screen(&state, &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2])),
            Err(RenderError::LayersNotPrepared)
        ));
    });
    renderer
        .prepare_layers(&mut state, &mut encoder, [SIDE; 2], clear)
        .unwrap();
    let pixels = record_pixels(&device, &mut encoder, TARGET, None, |pass| {
        renderer
            .render_screen(&state, &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]))
            .unwrap()
    });
    let pixels = read_pixels(&device, queue.submit([encoder.finish()]), &pixels);
    assert_eq!(at(&pixels, 63, 10), [255, 0, 0, 255]);
    assert_eq!(at(&pixels, 64, 10), [0, 0, 255, 255]);
    assert_eq!(at(&pixels, 47, 24), [255, 0, 0, 255]);
    assert_eq!(at(&pixels, 66, 74), [0, 255, 0, 255]);
    let [r, g, b, a] = at(&pixels, 63, 50);
    assert!(
        (140..=156).contains(&r)
            && (u16::from(r) + u16::from(b)).abs_diff(255) <= 1
            && g == 0
            && a == 255,
        "left blur edge {r},{g},{b},{a}"
    );
    let [r, g, b, a] = at(&pixels, 64, 50);
    assert!(
        (140..=156).contains(&b)
            && (u16::from(r) + u16::from(b)).abs_diff(255) <= 1
            && g == 0
            && a == 255,
        "right blur edge {r},{g},{b},{a}"
    );

    let offscreen = UiSurface::Offscreen {
        width: SIDE as f32,
        height: SIDE as f32,
        scale_factor: 1.0,
    };
    renderer
        .prepare(&mut state, &queue, &list, TARGET, offscreen)
        .unwrap();
    assert_eq!(state.backdrop_count(), 0);
}
