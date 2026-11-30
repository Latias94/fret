use super::*;
use fret_render::BlendMode;
use fret_wgpu::{BackdropSource, ISOLATED_LAYER_TARGET};

fn group(list: &mut DrawList, opacity: f32, blend_mode: BlendMode, bounds: Rect) {
    list.push(DrawCmd::PushLayer {
        opacity,
        blend_mode,
        bounds,
    });
}

fn read_layers(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    renderer: &WgpuUiRenderer,
    state: &mut UiPassState,
) -> Vec<[u8; 4]> {
    let mut encoder = device.create_command_encoder(&Default::default());
    renderer
        .prepare_layers(
            state,
            &mut encoder,
            [SIDE; 2],
            BackdropSource::Clear(wgpu::Color::TRANSPARENT),
        )
        .unwrap();
    let readback = record_pixels(device, &mut encoder, TARGET, None, |pass| {
        renderer.render_screen(state, pass, [SIDE; 2]).unwrap();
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
fn overlapping_children_fade_once_with_a_nested_layer_and_clipped_overflow() {
    let (device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device);
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    let mut offset = IDENTITY;
    offset[3][0] = 8.0;
    list.push(DrawCmd::PushTransform(offset));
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
            renderer.render_screen(&state, pass, [SIDE; 2]),
            Err(RenderError::LayersNotPrepared)
        ));
    });
    let pixels = read_layers(&device, &queue, &renderer, &mut state);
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
fn blend_layers_use_premultiplied_source_and_destination_alpha() {
    let (device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device);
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
    let pixels = read_layers(&device, &queue, &renderer, &mut state);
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
fn layer_material_uses_the_offscreen_target_and_cropped_scissor() {
    let (device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device);
    let mut state = renderer.create_pass_state();
    let material = register_solid_material(
        &device,
        &mut renderer,
        "@test/layer",
        ISOLATED_LAYER_TARGET,
        false,
        true,
    );
    let rect = Rect::new(30.0, 42.0, 24.0, 16.0);
    let mut list = DrawList::new();
    group(&mut list, 0.5, BlendMode::SrcOver, rect);
    list.push(DrawCmd::PushClip(ClipShape::rect(Rect::new(
        40.0, 46.0, 14.0, 12.0,
    ))));
    list.push(solid_material(material, rect, BLUE, 1.0));
    list.push(DrawCmd::PopClip);
    list.push(DrawCmd::PopLayer);
    list.push(quad(Rect::new(10.0, 12.0, 12.0, 12.0), GREEN));
    renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    let pixels = read_layers(&device, &queue, &renderer, &mut state);
    assert_eq!(at(&pixels, 39, 52), [0; 4]);
    close_pixel(at(&pixels, 40, 52), [0, 0, 128, 128]);
    close_pixel(at(&pixels, 53, 57), [0, 0, 128, 128]);
    assert_eq!(at(&pixels, 54, 52), [0; 4]);
    assert_eq!(at(&pixels, 16, 16), [0, 255, 0, 255]);
}

#[test]
fn backdrop_prepares_root_and_isolated_scope_snapshots_separately() {
    let (device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device);
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    let root_backdrop = Rect::new(8.0, 8.0, 32.0, 32.0);
    let panel = Rect::new(64.0, 48.0, 48.0, 40.0);
    let blur = |bounds| DrawCmd::BackdropBlur {
        bounds,
        corners: Corners::default(),
        radius: 3.0,
    };
    list.push(blur(root_backdrop));
    group(&mut list, 0.5, BlendMode::SrcOver, panel);
    list.push(quad(panel, BLUE));
    list.push(quad(Rect::new(64.0, 48.0, 24.0, 40.0), RED));
    list.push(blur(Rect::new(78.0, 60.0, 24.0, 16.0)));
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
    let readback = record_pixels(&device, &mut encoder, TARGET, None, |pass| {
        renderer.render_screen(&state, pass, [SIDE; 2]).unwrap()
    });
    let pixels = read_pixels(&device, queue.submit([encoder.finish()]), &readback);
    assert_eq!(at(&pixels, 16, 16), [0, 255, 0, 255]);
    assert_eq!(at(&pixels, 41, 16), [0; 4]);
    close_pixel(at(&pixels, 87, 56), [128, 0, 0, 128]);
    let edge = at(&pixels, 87, 68);
    assert!(edge[0] < 110 && edge[2] > 20, "unblurred border: {edge:?}");
    close_pixel(edge, [88, 0, 40, 128]);
}

#[test]
fn layer_scope_errors_leave_the_renderer_reusable() {
    let (device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device);
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    let rect = Rect::new(8.0, 8.0, 20.0, 20.0);
    list.push(DrawCmd::PopLayer);
    assert!(matches!(
        renderer.prepare(&mut state, &queue, &list, TARGET, SURFACE),
        Err(RenderError::UnbalancedDrawList)
    ));
    list.clear();
    group(&mut list, 1.0, BlendMode::SrcOver, rect);
    list.push(DrawCmd::PushTransform(IDENTITY));
    list.push(DrawCmd::PopLayer);
    list.push(DrawCmd::PopTransform);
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
        at(&read_layers(&device, &queue, &renderer, &mut state), 16, 16),
        [255, 0, 0, 255]
    );
}

#[test]
fn fractional_dpi_scissor_reset_reaches_the_rightmost_and_bottom_pixels() {
    let (device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device);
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
        list.push(solid_material(material, full, GREEN, 1.0));
        list.push(DrawCmd::PopClip);
        list.push(quad(Rect::new(logical - 8.0, logical - 8.0, 8.0, 8.0), RED));
        renderer
            .prepare(&mut state, &queue, &list, TARGET, surface)
            .unwrap();
        let pixels = read_layers(&device, &queue, &renderer, &mut state);
        assert_eq!(at(&pixels, SIDE - 1, 12), [0, 255, 0, 255]);
        assert_eq!(at(&pixels, SIDE - 1, SIDE - 1), [255, 0, 0, 255]);
        assert_eq!(at(&pixels, SIDE - 1, SIDE / 2), [0; 4]);
    }
}

#[test]
fn texture_batches_preserve_overlap_while_identity_and_equal_transforms_coalesce() {
    let (device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device);
    let mut state = renderer.create_pass_state();
    let tex = texture(
        &device,
        1,
        1,
        FORMAT,
        wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
    );
    put(&queue, &tex, &[0, 0, 255, 255]);
    renderer.register_external_texture(TextureId(1), texture_desc(&tex));
    let mut list = DrawList::new();
    let cell = |x| Rect::new(x, 16.0, 12.0, 12.0);
    list.push(quad(cell(4.0), RED));
    list.push(external(1, cell(10.0), Color::WHITE));
    list.push(DrawCmd::PushTransform(IDENTITY));
    list.push(quad(cell(32.0), GREEN));
    list.push(external(1, cell(48.0), Color::WHITE));
    list.push(DrawCmd::PopTransform);
    list.push(quad(cell(66.0), RED));
    let mut wx = IDENTITY;
    wx[3][0] = 1.0;
    for x in [84.0, 104.0] {
        list.push(DrawCmd::PushTransform(wx));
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
    let pixels = read_layers(&device, &queue, &renderer, &mut state);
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
    let (device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device);
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    list.push(quad(
        Rect::new(8.0, 8.0, 24.0, 24.0),
        Color::from_linear(0.25, 0.125, 0.0, 1.0),
    ));
    let target = PassTargetKey::new(wgpu::TextureFormat::Rgb10a2Unorm, None, 1);
    renderer
        .prepare(&mut state, &queue, &list, target, SURFACE)
        .unwrap();
    state.set_hdr_white_scale(2.0);
    let mut encoder = device.create_command_encoder(&Default::default());
    let readback = record_pixels(&device, &mut encoder, target, None, |pass| {
        renderer.render_screen(&state, pass, [SIDE; 2]).unwrap()
    });
    let pixels: Vec<u32> = read_pixels(&device, queue.submit([encoder.finish()]), &readback);
    let value = pixels[(SIDE * 16 + 16) as usize];
    assert!((value & 1023).abs_diff(512) <= 1);
    assert!((value >> 10 & 1023).abs_diff(256) <= 1);
    assert_eq!(value >> 30, 3);

    let adapter =
        pollster::block_on(wgpu::Instance::default().request_adapter(&Default::default())).unwrap();
    let target = PassTargetKey::new(wgpu::TextureFormat::Rgba32Float, None, 1);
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
    let mut renderer = WgpuUiRenderer::new(&device);
    let mut state = renderer.create_pass_state();
    renderer
        .prepare(&mut state, &queue, &list, target, SURFACE)
        .unwrap();
    state.set_hdr_white_scale(4.0);
    let mut encoder = device.create_command_encoder(&Default::default());
    let readback = record_pixels(&device, &mut encoder, target, None, |pass| {
        renderer.render_screen(&state, pass, [SIDE; 2]).unwrap()
    });
    let pixels: Vec<[f32; 4]> = read_pixels(&device, queue.submit([encoder.finish()]), &readback);
    assert_eq!(pixels[(SIDE * 16 + 16) as usize], [1.0, 0.5, 0.0, 1.0]);
}
