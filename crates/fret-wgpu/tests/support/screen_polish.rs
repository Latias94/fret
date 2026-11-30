use fret_render::{Color, Corners, DrawCmd, DrawList, NineSliceInsets, Rect, UiSurface};
use fret_wgpu::{BackdropSource, RenderError, WgpuUiRenderer};

use super::{BLUE, GREEN, RED, SIDE, TARGET, at, headless_gpu, quad, read_pixels, record_pixels};

#[test]
fn fractional_dpi_keeps_shared_panel_edges_and_hairlines_on_the_same_pixels() {
    let (device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device);
    let mut state = renderer.create_pass_state();
    for scale_factor in [1.25, 1.5] {
        let extent = SIDE as f32 / scale_factor;
        let split = 51.6 / scale_factor;
        let surface = UiSurface::ScreenOverlay {
            width: extent,
            height: extent,
            scale_factor,
        };
        let mut commands = DrawList::new();
        commands.push(quad(Rect::new(0.0, 0.0, split, extent), RED));
        commands.push(quad(Rect::new(split, 0.0, extent - split, extent), BLUE));
        commands.push(DrawCmd::SdfQuad {
            bounds: Rect::new(
                10.2 / scale_factor,
                22.6 / scale_factor,
                20.0 / scale_factor,
                10.0 / scale_factor,
            ),
            fill: GREEN,
            border_color: Color::WHITE,
            border_width: NineSliceInsets::all(1.0),
            corners: Corners::default(),
            shadow_blur: 0.0,
            decoration: None,
            opacity: 1.0,
        });
        let stats = renderer
            .prepare(&mut state, &queue, &commands, TARGET, surface)
            .unwrap();
        assert_eq!(stats.draw_calls, 1);
        let mut encoder = device.create_command_encoder(&Default::default());
        let pixels = record_pixels(&device, &mut encoder, TARGET, None, |pass| {
            renderer.render_screen(&state, pass, [SIDE; 2]).unwrap()
        });
        let pixels = read_pixels(&device, queue.submit([encoder.finish()]), &pixels);
        assert_eq!(at(&pixels, 51, 60), [255, 0, 0, 255]);
        assert_eq!(at(&pixels, 52, 60), [0, 0, 255, 255]);
        assert_eq!(at(&pixels, 20, 22), [255, 0, 0, 255]);
        let edge_pixels = scale_factor.round() as u32;
        for y in 23..23 + edge_pixels {
            assert_eq!(at(&pixels, 20, y), [255; 4]);
        }
        assert_eq!(at(&pixels, 20, 23 + edge_pixels), [0, 255, 0, 255]);
    }
}

#[test]
fn floating_backdrop_samples_the_earlier_ui_and_leaves_other_pixels_sharp() {
    let (device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device);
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
    });
    list.push(quad(Rect::new(64.0, 70.0, 8.0, 10.0), GREEN));
    renderer
        .prepare(&mut state, &queue, &list, TARGET, screen)
        .unwrap();
    assert_eq!(state.backdrop_count(), 1);
    let _ = record_pixels(&device, &mut encoder, TARGET, None, |pass| {
        assert!(matches!(
            renderer.render_screen(&state, pass, [SIDE; 2]),
            Err(RenderError::LayersNotPrepared)
        ));
    });
    renderer
        .prepare_layers(&mut state, &mut encoder, [SIDE; 2], clear)
        .unwrap();
    let pixels = record_pixels(&device, &mut encoder, TARGET, None, |pass| {
        renderer.render_screen(&state, pass, [SIDE; 2]).unwrap()
    });
    let pixels = read_pixels(&device, queue.submit([encoder.finish()]), &pixels);
    assert_eq!(at(&pixels, 63, 10), [255, 0, 0, 255]);
    assert_eq!(at(&pixels, 64, 10), [0, 0, 255, 255]);
    assert_eq!(at(&pixels, 47, 24), [255, 0, 0, 255]);
    assert_eq!(at(&pixels, 66, 74), [0, 255, 0, 255]);
    let [r, g, b, a] = at(&pixels, 63, 50);
    assert!(
        r > 150 && b > 60 && g == 0 && a == 255,
        "left blur edge {r},{g},{b},{a}"
    );
    let [r, g, b, a] = at(&pixels, 64, 50);
    assert!(
        b > 150 && r > 60 && g == 0 && a == 255,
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
