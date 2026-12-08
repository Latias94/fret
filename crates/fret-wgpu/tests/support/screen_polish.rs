use fret_cpu::{CpuPixelFormat, CpuTarget, CpuUiRenderer};
use fret_render::{
    BorderWidths, BoxShadow, ClipShape, Color, Corners, DamageRegion, DrawCmd, DrawList, Gradient,
    GradientColorSpace, GradientStop, Icon, IconPath, IconStyle, QuadDecoration, QuadPaint, Rect,
    TextureId, UiSurface, UvRect, font_resolver,
};
use fret_wgpu::{BackdropSource, RenderError, UiRenderPass, WgpuUiRenderer};

use super::{
    BLUE, FORMAT, GREEN, RED, SIDE, TARGET, WORLD_TARGET, at, headless_gpu, put, quad, read_pixels,
    record_pixels, record_pixels_from_scene, register_solid_material, sampled_texture,
    solid_material, texture, texture_desc,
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
        let gradient = commands.push_decoration(&QuadDecoration {
            gradient: Some(Gradient::Linear {
                angle: 0.0,
                stops: [
                    GradientStop {
                        offset: 0.0,
                        color: Color::BLACK,
                    },
                    GradientStop {
                        offset: 1.0,
                        color: RED,
                    },
                ]
                .into_iter()
                .collect(),
                color_space: GradientColorSpace::Linear,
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
                decoration: Some(gradient),
            },
        );
        let stats = renderer
            .prepare(&mut state, &queue, &commands, TARGET, surface)
            .unwrap();
        assert_eq!(stats.draw_calls, 2);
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
        assert_eq!(at(&pixels, 20, 23), [255; 4]);
        assert_eq!(at(&pixels, 20, 24), [0, 255, 0, 255]);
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
fn root_offscreen_borders_and_hard_inset_rings_match_cpu_at_fractional_dpi() {
    let (adapter, device, queue) = headless_gpu();
    let mut gpu = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = gpu.create_pass_state();
    let mut cpu = CpuUiRenderer::new();
    let target = TARGET.with_color_format(wgpu::TextureFormat::Rgba8UnormSrgb);

    for scale in [1.25, 1.5] {
        let extent = SIDE as f32 / scale;
        let surface = UiSurface::Offscreen {
            width: extent,
            height: extent,
            scale_factor: scale,
        };
        let mut list = DrawList::new();
        for (row, spread) in [1.0, 2.0].into_iter().enumerate() {
            let decoration = list.push_decoration(&QuadDecoration {
                shadows: [BoxShadow {
                    spread,
                    inset: true,
                    color: BLUE,
                    ..Default::default()
                }]
                .into_iter()
                .collect(),
                ..Default::default()
            });
            list.push_quad(
                Rect::new(
                    8.25 / scale,
                    (8.25 + 32.0 * row as f32) / scale,
                    32.0 / scale,
                    24.0 / scale,
                ),
                GREEN,
                BorderWidths::all(1.0),
                1.0,
                QuadPaint {
                    border_color: RED,
                    decoration: Some(decoration),
                    ..Default::default()
                },
            );
        }
        gpu.prepare(&mut state, &queue, &list, target, surface)
            .unwrap();
        let mut encoder = device.create_command_encoder(&Default::default());
        let readback = record_pixels(&device, &mut encoder, target, None, |pass| {
            gpu.render_screen(&state, &mut UiRenderPass::new(pass, [SIDE; 2]))
                .unwrap();
        });
        let gpu_pixels = read_pixels(&device, queue.submit([encoder.finish()]), &readback);
        let mut cpu_pixels = vec![0; (SIDE * SIDE * 4) as usize];
        cpu.render(
            &list,
            CpuTarget {
                pixels: &mut cpu_pixels,
                width: SIDE,
                height: SIDE,
                stride: (SIDE * 4) as usize,
                format: CpuPixelFormat::Rgba8Srgb,
                scale_factor: scale,
            },
            DamageRegion::FULL,
            &font_resolver(|_| None),
        )
        .unwrap();
        for (y, ring_width) in [(20, 1), (52, 3)] {
            for x in 7..=40 {
                let expected = match x {
                    7 | 40 => [0; 4],
                    8 | 39 => [255, 0, 0, 255],
                    x if x < 9 + ring_width || x >= 39 - ring_width => [0, 0, 255, 255],
                    _ => [0, 255, 0, 255],
                };
                assert_eq!(at(&gpu_pixels, x, y), expected, "GPU {scale}x ({x}, {y})");
                assert_eq!(
                    at(cpu_pixels.as_chunks::<4>().0, x, y),
                    expected,
                    "CPU {scale}x ({x}, {y})"
                );
            }
        }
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
    renderer
        .register_external_texture(texture, texture_desc(&backing))
        .unwrap();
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
                ..Default::default()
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
            saturation: 1.0,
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
fn backdrop_preflight_rejects_blendable_targets_without_enabled_filtering() {
    let instance = super::primary_gpu_instance();
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
    let required_features = wgpu::Features::FLOAT32_BLENDABLE;
    if !adapter.features().contains(required_features) {
        eprintln!("Skipping blendable float32 preflight: adapter lacks FLOAT32_BLENDABLE");
        return;
    }
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_features,
        ..Default::default()
    }))
    .unwrap();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let target = TARGET.with_color_format(wgpu::TextureFormat::R32Float);
    renderer.validate_target(target).unwrap();
    let size = [SIDE; 2];
    let viewport = [0.0, 0.0, SIDE as f32, SIDE as f32, 0.0, 1.0];
    let capabilities = renderer.backdrop_capabilities();
    assert!(capabilities.supports_pass(TARGET, size, viewport));

    let mut list = DrawList::new();
    list.push(DrawCmd::BackdropBlur {
        bounds: Rect::new(12.0, 12.0, 32.0, 32.0),
        corners: Corners::default(),
        radius: 4.0,
        opacity: 1.0,
        saturation: 1.0,
    });
    let mut state = renderer.create_pass_state();
    renderer
        .prepare(&mut state, &queue, &list, target, super::SURFACE)
        .unwrap();
    let mut encoder = device.create_command_encoder(&Default::default());
    assert!(matches!(
        renderer.prepare_layers(
            &mut state,
            &mut encoder,
            size,
            BackdropSource::Clear(wgpu::Color::BLACK)
        ),
        Err(RenderError::UnsupportedBackdropTarget)
    ));
    assert!(!capabilities.supports_pass(target, size, viewport));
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
    let [width, height] = [SIDE as f32; 2];
    assert!(renderer.backdrop_capabilities().supports_pass(
        TARGET,
        [SIDE; 2],
        [0.0, 0.0, width, height, 0.0, 1.0],
    ));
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
        saturation: 1.0,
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
    assert_eq!(state.backdrop_count(), 1);

    let world = UiSurface::WorldSpace3D {
        width: SIDE as f32,
        height: SIDE as f32,
        pixels_per_unit: 1.0,
        raster_scale: 1.0,
        model_matrix: crate::IDENTITY,
    };
    renderer
        .prepare(&mut state, &queue, &list, TARGET, world)
        .unwrap();
    assert_eq!(state.backdrop_count(), 0);
}

#[test]
fn disabled_screen_glass_encodes_no_captures_copies_or_filters() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let surface = UiSurface::ScreenOverlay {
        width: SIDE as f32,
        height: SIDE as f32,
        scale_factor: 1.0,
    };
    let scene = texture(
        &device,
        SIDE,
        SIDE,
        FORMAT,
        wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
    );
    put(
        &queue,
        &scene,
        &[0, 0, 255, 255].repeat((SIDE * SIDE) as usize),
    );
    let mut list = DrawList::new();
    for (radius, opacity, enabled) in [(6.0, 1.0, true), (0.0, 1.0, false), (6.0, 0.0, false)] {
        list.clear();
        list.push(quad(Rect::new(0.0, 0.0, 64.0, 128.0), RED));
        list.push(DrawCmd::BackdropBlur {
            bounds: Rect::new(48.0, 32.0, 32.0, 64.0),
            corners: Corners::default(),
            radius,
            opacity,
            saturation: 1.0,
        });
        let stats = renderer
            .prepare(&mut state, &queue, &list, TARGET, surface)
            .unwrap();
        assert_eq!(state.backdrop_count(), usize::from(enabled));
        assert_eq!(stats.draw_calls, 1 + u32::from(enabled));
        let mut encoder = device.create_command_encoder(&Default::default());
        // An active pass locks its encoder. Any copy or filter recorded by a disabled
        // prepare invalidates the encoder and this submission's readback fails.
        let guard = (!enabled).then(|| {
            encoder
                .begin_compute_pass(&Default::default())
                .forget_lifetime()
        });
        renderer
            .prepare_layers(
                &mut state,
                &mut encoder,
                [SIDE; 2],
                BackdropSource::Copy(&scene),
            )
            .unwrap();
        drop(guard);
        let readback =
            record_pixels_from_scene(&device, &mut encoder, TARGET, None, Some(&scene), |pass| {
                renderer
                    .render_screen(&state, &mut UiRenderPass::new(pass, [SIDE; 2]))
                    .unwrap();
            });
        let pixels = read_pixels(&device, queue.submit([encoder.finish()]), &readback);
        if enabled {
            let [r, g, b, a] = at(&pixels, 64, 64);
            assert!((105..=115).contains(&r) && (140..=150).contains(&b) && g == 0 && a == 255);
        } else {
            assert_eq!(at(&pixels, 63, 64), [255, 0, 0, 255]);
            assert_eq!(at(&pixels, 64, 64), [0, 0, 255, 255]);
        }
    }
}

fn resolving_pass<'encoder>(
    encoder: &'encoder mut wgpu::CommandEncoder,
    [color, resolved, depth]: [&wgpu::TextureView; 3],
    color_load: wgpu::LoadOp<wgpu::Color>,
    depth_load: wgpu::LoadOp<f32>,
) -> wgpu::RenderPass<'encoder> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: color,
            depth_slice: None,
            resolve_target: Some(resolved),
            ops: wgpu::Operations {
                load: color_load,
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
            view: depth,
            depth_ops: Some(wgpu::Operations {
                load: depth_load,
                store: wgpu::StoreOp::Store,
            }),
            stencil_ops: None,
        }),
        ..Default::default()
    })
}

#[test]
fn msaa_depth_hud_glass_reads_resolved_world_and_earlier_hud_before_a_crisp_marker() {
    use glam::camera::rh::proj::directx;
    use wgpu::{CompareFunction, LoadOp, TextureUsages as Usage};

    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut panel_state = renderer.create_pass_state();
    let mut hud_state = renderer.create_pass_state();
    let msaa = sampled_texture(&device, SIDE, SIDE, FORMAT, Usage::RENDER_ATTACHMENT, 4)
        .create_view(&Default::default());
    let depth = sampled_texture(
        &device,
        SIDE,
        SIDE,
        wgpu::TextureFormat::Depth32Float,
        Usage::RENDER_ATTACHMENT,
        4,
    )
    .create_view(&Default::default());
    let resolved = texture(
        &device,
        SIDE,
        SIDE,
        FORMAT,
        Usage::RENDER_ATTACHMENT | Usage::COPY_SRC,
    );
    let view = resolved.create_view(&Default::default());
    let attachments = [&msaa, &view, &depth];
    let world = UiSurface::WorldSpace3D {
        width: 128.0,
        height: 128.0,
        pixels_per_unit: 32.0,
        raster_scale: 1.0,
        model_matrix: glam::Mat4::from_translation(glam::vec3(0.0, 0.0, -2.0)).to_cols_array_2d(),
    };
    let surface = UiSurface::ScreenOverlay {
        width: 128.0,
        height: 128.0,
        scale_factor: 1.0,
    };
    let hud_material = register_solid_material(
        &device,
        &mut renderer,
        "@test/hud-prefix",
        TARGET,
        true,
        true,
    );
    let additive_target = renderer.isolated_layer_target().unwrap();
    let additive = super::register_quad_material(
        &device,
        &mut renderer,
        "@test/alpha-preserving-additive",
        additive_target,
        true,
        true,
        r"
@vertex fn vs_main(@builtin(vertex_index) vertex: u32, @builtin(instance_index) instance: u32) -> FretVertex {
    return fret_quad_vertex(vertex, instance, 0.0);
}
@fragment fn fs_main(input: FretVertex) -> @location(0) vec4<f32> {
    let clip = fret_clip_coverage(input, fret_instances[input.instance].clip);
    return vec4<f32>(0.0, 0.0, 0.25, 0.0) * clip;
}",
    );
    let fov = std::f32::consts::FRAC_PI_2;
    for (compare, clear, camera) in [
        (
            CompareFunction::LessEqual,
            1.0,
            directx::perspective_infinite(fov, 1.0, 0.25),
        ),
        (
            CompareFunction::GreaterEqual,
            0.0,
            directx::perspective_infinite_reverse(fov, 1.0, 0.25),
        ),
    ] {
        let key = WORLD_TARGET
            .with_sample_count(4, &renderer)
            .unwrap()
            .with_depth_compare(compare);
        let capabilities = renderer.backdrop_capabilities();
        let viewport = [0.0, 0.0, SIDE as f32, SIDE as f32, 0.0, 1.0];
        assert!(capabilities.supports_pass(key, [SIDE; 2], viewport));
        assert!(!capabilities.supports_pass(
            key.with_depth_compare(CompareFunction::Less),
            [SIDE; 2],
            viewport,
        ));
        let world_key = key.with_depth_write(true);
        let occluder = register_solid_material(
            &device,
            &mut renderer,
            "@test/scene-occluder",
            world_key,
            true,
            true,
        );
        let mut panels = DrawList::new();
        // An opaque scene edge writes depth first. MSAA covers its samples geometrically.
        panels.push_transform(
            glam::Mat4::from_translation(glam::vec3(0.0, 0.0, 32.0)).to_cols_array_2d(),
        );
        solid_material(
            &mut panels,
            occluder,
            Rect::new(64.0, 0.0, 64.0, 128.0),
            GREEN,
            1.0,
        );
        panels.push(DrawCmd::PopTransform);
        panels.push(quad(Rect::new(0.0, 0.0, 128.0, 128.0), BLUE));
        renderer
            .prepare(&mut panel_state, &queue, &panels, world_key, world)
            .unwrap();
        assert_eq!(
            hud_material,
            register_solid_material(&device, &mut renderer, "@test/hud-prefix", key, true, true)
        );
        let marker =
            register_solid_material(&device, &mut renderer, "@test/hud-marker", key, true, true);
        let band = Rect::new(16.0, 16.0, 24.0, 88.0);
        let mut hud = DrawList::new();
        solid_material(&mut hud, hud_material, band, Color::BLACK, 1.0);
        solid_material(
            &mut hud,
            hud_material,
            Rect::new(108.55, 28.0, 0.45, 62.0),
            Color::WHITE,
            1.0,
        );
        hud.push(DrawCmd::PushLayer {
            bounds: band,
            opacity: 1.0,
            blend_mode: fret_render::BlendMode::Screen,
            color_matrix: None,
        });
        hud.push(quad(band, RED));
        hud.push(DrawCmd::PopLayer);
        hud.push(DrawCmd::BackdropBlur {
            bounds: Rect::new(102.0, 64.0, 18.0, 20.0),
            corners: Corners::default(),
            radius: 6.0,
            opacity: 0.5,
            saturation: 1.0,
        });
        let glass = Rect::new(24.0, 32.0, 80.0, 56.0);
        hud.push(DrawCmd::PushLayer {
            bounds: glass,
            opacity: 1.0,
            blend_mode: fret_render::BlendMode::SrcOver,
            color_matrix: None,
        });
        hud.push(DrawCmd::BackdropBlur {
            bounds: glass,
            corners: Corners::default(),
            radius: 6.0,
            opacity: 1.0,
            saturation: 1.0,
        });
        hud.push(quad(Rect::new(108.0, 44.0, 2.0, 5.0), GREEN));
        hud.push(quad(
            Rect::new(108.0, 49.0, 2.0, 5.0),
            GREEN.modulate_alpha(0.5),
        ));
        hud.push_material(Rect::new(112.0, 44.0, 3.0, 9.0), additive, &[], 1.0, 4);
        hud.push(DrawCmd::PopLayer);
        solid_material(
            &mut hud,
            marker,
            Rect::new(40.0, 68.0, 1.0, 8.0),
            Color::WHITE,
            1.0,
        );
        register_solid_material(
            &device,
            &mut renderer,
            "@test/hud-prefix",
            TARGET,
            false,
            true,
        );
        assert!(
            matches!(renderer.prepare(&mut hud_state, &queue, &hud, key, surface),
            Err(fret_wgpu::RenderError::IncompatibleBackdropMaterial(id)) if id == hud_material)
        );
        assert_eq!(hud_state.backdrop_count(), 0);
        register_solid_material(
            &device,
            &mut renderer,
            "@test/hud-prefix",
            TARGET,
            true,
            true,
        );
        renderer
            .prepare(&mut hud_state, &queue, &hud, key, surface)
            .unwrap();
        assert_eq!(
            (hud_state.layer_count(), hud_state.backdrop_count()),
            (2, 2)
        );
        renderer.prune_unused_pipelines();

        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut pass = resolving_pass(
                &mut encoder,
                attachments,
                LoadOp::Clear(wgpu::Color::BLACK),
                LoadOp::Clear(clear),
            );
            renderer
                .render_with_projection(
                    &panel_state,
                    &mut UiRenderPass::new(&mut pass, [SIDE; 2]),
                    camera.to_cols_array_2d(),
                )
                .unwrap();
        }
        renderer
            .prepare_layers(
                &mut hud_state,
                &mut encoder,
                [SIDE; 2],
                BackdropSource::Copy(&resolved),
            )
            .unwrap();
        {
            let mut pass = resolving_pass(&mut encoder, attachments, LoadOp::Load, LoadOp::Load);
            renderer
                .render_screen(&hud_state, &mut UiRenderPass::new(&mut pass, [SIDE; 2]))
                .unwrap();
        }
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Resolved HUD glass readback"),
            size: u64::from(SIDE * SIDE * 4),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            resolved.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    bytes_per_row: Some(SIDE * 4),
                    ..Default::default()
                },
            },
            resolved.size(),
        );
        let pixels = read_pixels(&device, queue.submit([encoder.finish()]), &readback);
        assert_eq!(
            at(&pixels, 32, 12),
            [0, 0, 255, 255],
            "visible world panel {compare:?}"
        );
        assert_eq!(
            at(&pixels, 96, 12),
            [0, 255, 0, 255],
            "occluded world panel {compare:?}"
        );
        assert_eq!(at(&pixels, 39, 24), [255, 0, 0, 255]);
        assert_eq!(at(&pixels, 40, 24), [0, 0, 255, 255]);
        let [r, g, b, a] = at(&pixels, 40, 48);
        assert!(
            (105..=115).contains(&r) && (140..=150).contains(&b) && g == 0 && a == 255,
            "HUD over scene {compare:?}: {r},{g},{b},{a}"
        );
        // Glass also mixes the blue panel and green occluder in the resolved scene itself.
        let [r, g, b, a] = at(&pixels, 64, 48);
        assert!(
            r == 0
                && a == 255
                && g > 90
                && b > 60
                && (u16::from(g) + u16::from(b)).abs_diff(255) <= 2,
            "resolved scene edge {compare:?}: {r},{g},{b},{a}"
        );
        assert_eq!(at(&pixels, 96, 48), [0, 255, 0, 255]);
        let [r, g, b, a] = at(&pixels, 108, 37);
        assert!(
            r.abs_diff(128) <= 1 && [g, b, a] == [255, r, 255],
            "MSAA edge inside the glass sample area and outside its paint: {r},{g},{b},{a}"
        );
        // The group's opaque green matches the 1x scene sample. Its coverage still
        // replaces the white MSAA samples from the earlier HUD stripe.
        assert_eq!(at(&pixels, 108, 47), [0, 255, 0, 255]);
        let [r, g, b, a] = at(&pixels, 108, 51);
        assert!(
            r.abs_diff(64) <= 1 && [g, b, a] == [255, r, 255],
            "translucent group paint must retain half the live MSAA edge: {r},{g},{b},{a}"
        );
        assert_eq!(at(&pixels, 113, 47), [0, 255, 64, 255]);
        let [r, g, b, a] = at(&pixels, 108, 75);
        assert!(
            r.abs_diff(64) <= 1 && [g, b, a] == [255, r, 255],
            "half-opacity root glass must retain half the live MSAA edge: {r},{g},{b},{a}"
        );
        assert_eq!(at(&pixels, 40, 70), [255; 4]);
        for x in [39, 41] {
            assert_eq!(
                at(&pixels, x, 70),
                at(&pixels, x, 48),
                "marker edge {compare:?}"
            );
        }
    }
}
