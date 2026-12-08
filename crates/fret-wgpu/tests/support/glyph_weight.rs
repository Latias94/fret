use fret_cpu::{CpuPixelFormat, CpuTarget, CpuUiRenderer};
use fret_render::{
    BlendMode, Color, DamageRegion, DrawCmd, DrawList, Rect, UiSurface, font_resolver,
};
use fret_wgpu::{BackdropSource, ColorTransfer, GammaParams, UiPassState, WgpuUiRenderer};

use super::{
    IDENTITY, SIDE, SURFACE, TARGET, assert_no_upload, at, headless_gpu, positioned_glyph,
    projection, quad, read_pixels, record_pixels, regular_font, render_pixels,
};

const HALF: u32 = SIDE / 2;

fn ink(pixels: &[[u8; 4]], x: u32, y: u32) -> [u8; 2] {
    [255 - at(pixels, x, y)[0], at(pixels, x + HALF, y)[0]]
}

fn linear_to_srgb(linear: f32) -> f32 {
    if linear <= 0.003_130_8 {
        linear * 12.92
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    }
}

fn unorm_byte(value: f32) -> u8 {
    (value * 255.0).round() as u8
}

#[test]
fn default_glyph_weight_matches_cpu_within_one_srgb_value_across_polarities() {
    const INTER: &[u8] =
        include_bytes!("../../../../registries/fret-ui-app/fonts/InterVariable.ttf");

    let (adapter, device, queue) = headless_gpu();
    let mut gpu = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = gpu.create_pass_state();
    let mut cpu = CpuUiRenderer::new();
    let target = TARGET.with_color_format(wgpu::TextureFormat::Rgba8UnormSrgb);
    let fonts = font_resolver(|_| Some(regular_font(INTER)));

    for (polarity, paper, ink) in [
        ("Dark", [24, 24, 27], [244, 244, 245]),
        ("Light", [250, 250, 250], [24, 24, 27]),
        ("High Contrast", [0, 0, 0], [255, 255, 0]),
    ] {
        let paper = [paper[0], paper[1], paper[2], 255];
        let ink = [ink[0], ink[1], ink[2], 255];
        let as_color = |[r, g, b, a]: [u8; 4]| Color::from_srgb8(r, g, b, a);
        let mut list = DrawList::new();
        list.push(quad(
            Rect::new(0.0, 0.0, SIDE as f32, SIDE as f32),
            as_color(paper),
        ));
        for (ppem, y) in [(12, 22.0), (14, 44.0), (27, 78.0), (40, 119.0)] {
            let glyphs = [('T', 8.25), ('E', 39.5), ('O', 72.75)]
                .map(|(ch, x)| positioned_glyph(INTER, ch, ppem, x, y));
            list.push_glyph_run(&glyphs, as_color(ink));
        }
        let stats = gpu
            .prepare_with_resolver(&mut state, &queue, &list, target, SURFACE, &fonts)
            .unwrap();
        assert_eq!(stats.glyph_instances, 12);
        let gpu_pixels = render_pixels(
            &device,
            &queue,
            &gpu,
            &state,
            [projection()],
            (target, None),
        );
        let mut cpu_pixels = vec![0; (SIDE * SIDE * 4) as usize];
        let cpu_stats = cpu
            .render(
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
                &fonts,
            )
            .unwrap();
        assert_eq!(cpu_stats.missing_glyphs, 0);
        for (ppem, rows) in [(12, 0..24), (14, 24..48), (27, 48..80), (40, 80..SIDE)] {
            let mut edge_pixels = 0;
            for (x, y) in rows.flat_map(|y| (0..SIDE).map(move |x| (x, y))) {
                let expected = at(cpu_pixels.as_chunks::<4>().0, x, y);
                let actual = at(&gpu_pixels, x, y);
                edge_pixels += usize::from(expected != ink && expected != paper);
                // Discrete UNORM8 Rgba8UnormSrgb ROPs quantize OneMinusSrcAlpha to 8-bit linear
                // steps (<= 1/255 linear ~= 0.00392), which the 12.92x sRGB toe amplifies in dark
                // channels while keeping mid/bright channels within +/-1 sRGB LSB.
                let srgb_linear = |v: u8| {
                    let s = f32::from(v) / 255.0;
                    if s <= 0.04045 {
                        s / 12.92
                    } else {
                        ((s + 0.055) / 1.055).powf(2.4)
                    }
                };
                assert!(
                    actual.into_iter().zip(expected).all(|(gpu, cpu)| {
                        gpu.abs_diff(cpu) <= 1
                            || (srgb_linear(gpu) - srgb_linear(cpu)).abs() <= 1.0 / 255.0
                    }),
                    "{polarity} {ppem}px at ({x}, {y}): GPU {actual:?}, CPU {expected:?}"
                );
            }
            assert!(
                edge_pixels > 30,
                "{polarity} {ppem}px must exercise antialiased coverage"
            );
        }
    }
}

#[test]
fn glyph_baselines_snap_only_for_unresampled_screen_translations() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let font = font_test_data::AHEM;
    let fonts = font_resolver(|_| Some(regular_font(font)));
    let world_from_pixels = glam::Mat4::from_scale_rotation_translation(
        glam::vec3(1.0, -1.0, 1.0),
        glam::Quat::IDENTITY,
        glam::vec3(HALF as f32, HALF as f32, 0.0),
    );
    let world = UiSurface::WorldSpace3D {
        width: SIDE as f32,
        height: SIDE as f32,
        pixels_per_unit: 1.0,
        raster_scale: 1.0,
        model_matrix: world_from_pixels.to_cols_array_2d(),
    };

    for (name, surface, transform, snap) in [
        (
            "translation",
            SURFACE,
            glam::Mat4::from_translation(glam::vec3(0.0, 0.125, 0.0)).to_cols_array_2d(),
            true,
        ),
        (
            "rotation",
            SURFACE,
            glam::Mat4::from_rotation_z(0.125).to_cols_array_2d(),
            false,
        ),
        (
            "resampling",
            SURFACE,
            glam::Mat4::from_scale(glam::vec3(2.0, 2.0, 1.0)).to_cols_array_2d(),
            false,
        ),
        ("world space", world, IDENTITY, false),
    ] {
        let [first, second] = [32.0, 32.2].map(|y| {
            let mut list = DrawList::new();
            list.push_transform(transform);
            list.push_glyph_run(&[positioned_glyph(font, 'A', 12, 20.0, y)], Color::WHITE);
            list.push(DrawCmd::PopTransform);
            let stats = renderer
                .prepare_with_resolver(&mut state, &queue, &list, TARGET, surface, &fonts)
                .unwrap();
            assert_eq!(stats.glyph_instances, 1);
            render_pixels(
                &device,
                &queue,
                &renderer,
                &state,
                [projection()],
                (TARGET, None),
            )
        });
        assert!(
            first.iter().any(|pixel| pixel[3] == 255),
            "{name} lost the glyph"
        );
        assert_eq!(
            first == second,
            snap,
            "unexpected baseline placement in {name}"
        );
    }
}

#[test]
fn dim_text_uses_perceptual_weight_at_both_srgb_layer_opacities() {
    const ROW_HEIGHT: u32 = 32;
    const FADED_OPACITY: f32 = 0.95;

    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    renderer.set_gamma(GammaParams::default());
    let mut state = renderer.create_pass_state();
    let font = ttf_noto_sans::REGULAR;
    let fonts = font_resolver(|_| Some(regular_font(font)));
    let glyph = positioned_glyph(font, 'O', 12, 12.25, 24.0);
    let colors = [[0xa1, 0xa1, 0xaa], [0x60, 0xa5, 0xfa], [0xf8, 0x71, 0x71]];
    let mut capture = |target, display_transfer, opacity| -> Vec<[u8; 4]> {
        state.set_glyph_display_transfer(display_transfer);
        let mut list = DrawList::new();
        for (row, [r, g, b]) in colors.into_iter().enumerate() {
            let foreground = Color::from_srgb8(r, g, b, 255);
            let y = row as f32 * ROW_HEIGHT as f32;
            list.push_glyph_run_at(&[glyph], foreground, (0.0, y));
            for opacity in [opacity, 1.0] {
                list.push(DrawCmd::PushLayer {
                    opacity,
                    blend_mode: BlendMode::SrcOver,
                    bounds: Rect::new(HALF as f32, y, ROW_HEIGHT as f32, ROW_HEIGHT as f32),
                    color_matrix: None,
                });
            }
            list.push_glyph_run_at(&[glyph], foreground, (HALF as f32, y));
            list.push(DrawCmd::PopLayer);
            list.push(DrawCmd::PopLayer);
        }
        let stats = renderer
            .prepare_with_resolver(&mut state, &queue, &list, target, SURFACE, &fonts)
            .unwrap();
        assert_eq!(stats.glyph_instances as usize, 2 * colors.len());
        assert_eq!(state.layer_count(), 2 * colors.len());
        let mut encoder = device.create_command_encoder(&Default::default());
        renderer
            .prepare_layers(
                &mut state,
                &mut encoder,
                [SIDE; 2],
                BackdropSource::Clear(wgpu::Color::TRANSPARENT),
            )
            .unwrap();
        let readback = record_pixels(&device, &mut encoder, target, None, |pass| {
            renderer
                .render_screen(&state, &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]))
                .unwrap();
        });
        read_pixels(&device, queue.submit([encoder.finish()]), &readback)
    };
    let linear = capture(TARGET, ColorTransfer::Linear, 1.0);
    let srgb = TARGET.with_color_format(wgpu::TextureFormat::Bgra8UnormSrgb);
    let full = capture(srgb, ColorTransfer::Srgb, 1.0);
    let faded = capture(srgb, ColorTransfer::Srgb, FADED_OPACITY);

    for (row, [r, g, b]) in colors.into_iter().enumerate() {
        let name = format!("#{r:02X}{g:02X}{b:02X}");
        let color = Color::from_srgb8(r, g, b, 255);
        let lightness = linear_to_srgb(0.2126 * color.r + 0.7152 * color.g + 0.0722 * color.b);
        let mut has_mid_edge = false;
        let top = row as u32 * ROW_HEIGHT;
        for y in top..top + ROW_HEIGHT {
            for x in 0..HALF {
                let reference = at(&linear, x, y);
                let direct = at(&full, x, y);
                let mask = f32::from(reference[3]) / 255.0;
                let endpoints = Color::from_srgb(mask, 1.0 - mask, 0.0, 1.0);
                let expected_alpha =
                    unorm_byte((1.0 - endpoints.g) * (1.0 - lightness) + endpoints.r * lightness);
                assert!(
                    direct[3].abs_diff(expected_alpha) <= 2,
                    "{name} at ({x}, {y}): expected alpha {expected_alpha}, got {direct:?}"
                );
                if (112..144).contains(&reference[3]) {
                    has_mid_edge = true;
                    assert!(
                        direct[3] < reference[3] - 8,
                        "{name} at ({x}, {y}): {reference:?} to {direct:?}"
                    );
                }

                // BGRA stores the premultiplied RGB channels in sRGB and alpha in linear light.
                let [b, g, r, a] = direct;
                let color = Color::from_srgb8(r, g, b, a);
                let [b, g, r] = [color.b, color.g, color.r]
                    .map(|channel| unorm_byte(linear_to_srgb(channel * FADED_OPACITY)));
                let faded_pixel = [b, g, r, unorm_byte(color.a * FADED_OPACITY)];
                for (case, actual, expected) in [
                    ("linear layer", at(&linear, x + HALF, y), reference),
                    ("opaque sRGB layer", at(&full, x + HALF, y), direct),
                    ("faded sRGB layer", at(&faded, x + HALF, y), faded_pixel),
                    ("direct sRGB", at(&faded, x, y), direct),
                ] {
                    assert!(
                        actual
                            .into_iter()
                            .zip(expected)
                            .all(|(a, b)| a.abs_diff(b) <= 2),
                        "{name} {case} at ({x}, {y}): expected {expected:?}, got {actual:?}"
                    );
                }
            }
        }
        assert!(has_mid_edge, "{name} glyph has no mid-coverage edge");
    }
}

fn positive_half_to_f32(bits: u16) -> f32 {
    assert!(
        bits < 0x7c00,
        "expected a nonnegative finite half, got {bits:#06x}"
    );
    let exponent = i32::from(bits >> 10);
    let significand = (bits & 0x03ff) + if exponent == 0 { 0 } else { 0x0400 };
    f32::from(significand) * 2.0_f32.powi(exponent.max(1) - 25)
}

#[test]
fn software_srgb_glyphs_keep_the_same_coverage_in_isolated_layers() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let target = TARGET.with_color_format(wgpu::TextureFormat::Rgba8Unorm);
    state.set_target_encoding(ColorTransfer::Srgb);
    state.set_glyph_display_transfer(ColorTransfer::Srgb);
    let font = ttf_noto_sans::REGULAR;
    let fonts = font_resolver(|_| Some(regular_font(font)));
    let glyph = positioned_glyph(font, 'O', 24, 5.25, 28.0);
    let ink = Color::from_srgb8(144, 192, 244, 255);
    let mut list = DrawList::new();
    list.push_glyph_run(&[glyph], ink);
    for (x, opacity) in [(32.0, 1.0), (64.0, 0.99)] {
        list.push(DrawCmd::PushLayer {
            opacity,
            blend_mode: BlendMode::SrcOver,
            bounds: Rect::new(x, 0.0, 32.0, 32.0),
            color_matrix: None,
        });
        list.push_glyph_run_at(&[glyph], ink, (x, 0.0));
        list.push(DrawCmd::PopLayer);
    }
    let stats = renderer
        .prepare_with_resolver(&mut state, &queue, &list, target, SURFACE, &fonts)
        .unwrap();
    assert_eq!(stats.glyph_instances, 3);
    assert_eq!(state.layer_count(), 2);
    let mut encoder = device.create_command_encoder(&Default::default());
    renderer
        .prepare_layers(
            &mut state,
            &mut encoder,
            [SIDE; 2],
            BackdropSource::Clear(wgpu::Color::TRANSPARENT),
        )
        .unwrap();
    let readback = record_pixels(&device, &mut encoder, target, None, |pass| {
        renderer
            .render_screen(&state, &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]))
            .unwrap();
    });
    let pixels = read_pixels(&device, queue.submit([encoder.finish()]), &readback);
    let mut mid_edges = 0;
    for y in 0..32 {
        for x in 0..32 {
            let direct = at(&pixels, x, y);
            mid_edges += usize::from((64..192).contains(&direct[3]));
            for (left, opacity) in [(32, 1.0), (64, 0.99)] {
                let actual = at(&pixels, x + left, y);
                let expected = direct.map(|value| (f32::from(value) * opacity).round() as u8);
                assert!(
                    actual
                        .into_iter()
                        .zip(expected)
                        .all(|(a, b)| a.abs_diff(b) <= 2),
                    "opacity {opacity} at ({x}, {y}): observed {actual:?}, expected {expected:?}"
                );
            }
        }
    }
    assert!(mid_edges > 0, "the fixture must sample antialiased glyphs");
}

#[test]
fn hdr_glyph_display_transfer_preserves_white_and_matches_isolated_edges() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    renderer.set_gamma(GammaParams::default());
    let mut state = renderer.create_pass_state();
    state.set_hdr_white_scale(2.0);
    state.set_glyph_display_transfer(ColorTransfer::Linear);
    let target = TARGET.with_color_format(wgpu::TextureFormat::Rgba16Float);
    let font = ttf_noto_sans::REGULAR;
    let glyphs = [
        positioned_glyph(font, 'T', 24, 8.0, 36.0),
        positioned_glyph(font, 'O', 24, 32.0, 36.0),
    ];
    let mut list = DrawList::new();
    list.push_glyph_run(&glyphs, Color::WHITE);
    list.push(DrawCmd::PushLayer {
        opacity: 1.0,
        blend_mode: BlendMode::SrcOver,
        bounds: Rect::new(HALF as f32, 0.0, HALF as f32, 48.0),
        color_matrix: None,
    });
    list.push_glyph_run_at(&glyphs, Color::WHITE, (HALF as f32, 0.0));
    list.push(DrawCmd::PopLayer);
    let fonts = font_resolver(|_| Some(regular_font(font)));
    let stats = renderer
        .prepare_with_resolver(&mut state, &queue, &list, target, SURFACE, &fonts)
        .unwrap();
    assert_eq!(stats.glyph_instances, 4);
    assert_eq!(state.layer_count(), 1);

    let capture = |renderer: &WgpuUiRenderer, state: &mut UiPassState| -> Vec<[f32; 4]> {
        let mut encoder = device.create_command_encoder(&Default::default());
        renderer
            .prepare_layers(
                state,
                &mut encoder,
                [SIDE; 2],
                BackdropSource::Clear(wgpu::Color::TRANSPARENT),
            )
            .unwrap();
        let readback = record_pixels(&device, &mut encoder, target, None, |pass| {
            renderer
                .render_screen(state, &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]))
                .unwrap();
        });
        let pixels: Vec<[u16; 4]> =
            read_pixels(&device, queue.submit([encoder.finish()]), &readback);
        pixels
            .into_iter()
            .map(|pixel| pixel.map(positive_half_to_f32))
            .collect()
    };
    let linear = capture(&renderer, &mut state);
    state.set_glyph_display_transfer(ColorTransfer::Srgb);
    assert_no_upload(
        renderer
            .prepare(&mut state, &queue, &list, target, SURFACE)
            .unwrap(),
    );
    let perceptual = capture(&renderer, &mut state);

    let mut has_solid = false;
    let mut has_mid_edge = false;
    for y in 0..48 {
        for x in 0..HALF {
            let i = (y * SIDE + x) as usize;
            let mask = linear[i][3];
            let direct = perceptual[i];
            let isolated = perceptual[i + HALF as usize];
            if mask == 1.0 {
                has_solid = true;
                assert_eq!(direct, [2.0, 2.0, 2.0, 1.0], "direct at ({x}, {y})");
                assert_eq!(isolated, direct, "isolated at ({x}, {y})");
            }
            has_mid_edge |= (0.25..0.75).contains(&mask);
            let expected = Color::from_srgb(mask, 0.0, 0.0, 1.0).r;
            for (source, [r, g, b, a]) in [("direct", direct), ("isolated", isolated)] {
                let normalized = [r * 0.5, g * 0.5, b * 0.5, a];
                assert!(
                    normalized
                        .into_iter()
                        .all(|value| (value - expected).abs() <= 0.002),
                    "{source} at ({x}, {y}): expected {expected}, got {normalized:?}"
                );
            }
        }
    }
    assert!(has_solid, "fixture must contain a solid glyph stroke");
    assert!(
        has_mid_edge,
        "fixture must contain a partially covered glyph edge"
    );
}

#[test]
fn srgb_glyphs_preserve_optical_weight_and_crisp_twelve_pixel_stems() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    renderer.set_gamma(GammaParams::default());
    let mut hardware = renderer.create_pass_state();
    let mut software = renderer.create_pass_state();
    let srgb = TARGET.with_color_format(wgpu::TextureFormat::Rgba8UnormSrgb);
    hardware.set_glyph_display_transfer(ColorTransfer::Srgb);
    software.set_glyph_display_transfer(ColorTransfer::Srgb);
    software.set_target_encoding(ColorTransfer::Srgb);

    let font = ttf_noto_sans::REGULAR;
    let glyphs = [('T', 8.25), ('E', 20.25), ('O', 32.25)]
        .map(|(ch, x)| positioned_glyph(font, ch, 12, x, 24.0));
    let mut list = DrawList::new();
    for (x, paper, foreground) in [
        (0.0, Color::WHITE, Color::BLACK),
        (HALF as f32, Color::BLACK, Color::WHITE),
    ] {
        list.push(quad(Rect::new(x, 0.0, HALF as f32, 32.0), paper));
        list.push_glyph_run_at(&glyphs, foreground, (x, 0.0));
    }

    for (state, target) in [(&mut hardware, srgb), (&mut software, TARGET)] {
        let stats = renderer
            .prepare_with_resolver(
                state,
                &queue,
                &list,
                target,
                SURFACE,
                &font_resolver(|_| Some(regular_font(font))),
            )
            .unwrap();
        assert_eq!(stats.glyph_instances, 6);
    }
    let capture = |renderer: &WgpuUiRenderer, state: &UiPassState, target| {
        render_pixels(
            &device,
            &queue,
            renderer,
            state,
            [projection()],
            (target, None),
        )
    };
    let reference = capture(&renderer, &software, TARGET);
    let baseline = capture(&renderer, &hardware, srgb);
    let (edge_x, edge_y) = (0..32)
        .flat_map(|y| (0..HALF).map(move |x| (x, y)))
        .find(|&(x, y)| (64..192).contains(&ink(&reference, x, y)[0]))
        .expect("12px outlines have partially covered edges");
    for y in 0..32 {
        for x in 0..HALF {
            let [dark, light] = ink(&baseline, x, y);
            let expected = ink(&reference, x, y)[0];
            // On discrete UNORM8 Rgba8UnormSrgb ROPs (NVIDIA DX12/Vulkan), OneMinusSrcAlpha
            // quantizes 1 - alpha to 1/255 linear (~0.00392), which the 12.92x sRGB toe amplifies
            // on dark ink over white while keeping actual linear luminance within 1/255.
            let srgb_linear = |v: u8| {
                let s = f32::from(v) / 255.0;
                if s <= 0.04045 {
                    s / 12.92
                } else {
                    ((s + 0.055) / 1.055).powf(2.4)
                }
            };
            let dark_ok = dark.abs_diff(expected) <= 2
                || (srgb_linear(255 - dark) - srgb_linear(255 - expected)).abs() <= 1.0 / 255.0;
            assert!(
                dark_ok && light.abs_diff(expected) <= 2,
                "pixel ({x}, {y}): dark ink {dark}, light ink {light}, reference {expected}"
            );
        }
    }

    // Sample the horizontal arms of T, clear of its vertical stroke.
    for x in [10, 13] {
        assert_eq!(ink(&baseline, x, 14), [0; 2]);
        assert!(ink(&baseline, x, 15).into_iter().all(|ink| ink >= 250));
        assert!(ink(&baseline, x, 16).into_iter().all(|ink| ink <= 8));
        assert_eq!(ink(&baseline, x, 17), [0; 2]);
    }

    let [base_dark, base_light] = ink(&baseline, edge_x, edge_y);
    for contrast in [0.5, 1.0] {
        renderer.set_gamma(GammaParams::from_gamma_and_contrast(1.0, contrast));
        let contrasted = capture(&renderer, &hardware, srgb);
        let [dark, light] = ink(&contrasted, edge_x, edge_y);
        assert!(dark > base_dark + 12, "contrast strengthens dark ink");
        assert!(
            light.abs_diff(base_light) <= 1,
            "contrast leaves white ink alone"
        );

        renderer.set_gamma(GammaParams::from_gamma_and_contrast(1.8, contrast));
        let corrected = capture(&renderer, &hardware, srgb);
        let [corrected_dark, corrected_light] = ink(&corrected, edge_x, edge_y);
        assert!(
            corrected_dark + 16 < dark && corrected_light > light + 16,
            "gamma lightens dark ink and strengthens light ink at contrast {contrast}"
        );
        for y in 0..32 {
            for (x, expected) in (0..HALF).map(|x| (x, ink(&reference, x, y))) {
                if expected == [0; 2] || expected == [255; 2] {
                    assert_eq!(ink(&corrected, x, y), expected, "ink at ({x}, {y})");
                }
            }
        }
    }
    renderer.set_gamma(GammaParams::default());
    assert_eq!(capture(&renderer, &software, TARGET), reference);
    assert_eq!(capture(&renderer, &hardware, srgb), baseline);
    assert_no_upload(
        renderer
            .prepare(&mut hardware, &queue, &list, srgb, SURFACE)
            .unwrap(),
    );
}

#[test]
fn calibrated_glyph_gamma_uses_srgb_rec601_for_colored_ink() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    renderer.set_gamma(GammaParams::default());
    let mut state = renderer.create_pass_state();
    state.set_glyph_display_transfer(ColorTransfer::Linear);
    let font = ttf_noto_sans::REGULAR;
    let glyph = positioned_glyph(font, 'O', 24, 8.25, 36.0);
    let (red, green, blue) = (0.9, 0.03, 0.5);
    let brightness = 0.30 * red + 0.59 * green + 0.11 * blue;
    let mut list = DrawList::new();
    list.push_glyph_run(&[glyph], Color::from_srgb(red, green, blue, 1.0));
    list.push_glyph_run_at(
        &[glyph],
        Color::from_srgb(brightness, brightness, brightness, 1.0),
        (HALF as f32, 0.0),
    );
    renderer
        .prepare_with_resolver(
            &mut state,
            &queue,
            &list,
            TARGET,
            SURFACE,
            &font_resolver(|_| Some(regular_font(font))),
        )
        .unwrap();
    let capture = |renderer: &WgpuUiRenderer, state: &UiPassState| {
        render_pixels(
            &device,
            &queue,
            renderer,
            state,
            [projection()],
            (TARGET, None),
        )
    };
    let neutral = capture(&renderer, &state);
    renderer.set_gamma(GammaParams::from_gamma_and_contrast(1.8, 0.0));
    let calibrated = capture(&renderer, &state);

    let mut samples = Vec::new();
    for y in 0..48 {
        for x in 0..HALF {
            let mask = at(&neutral, x, y)[3];
            let color = at(&calibrated, x, y)[3];
            let gray = at(&calibrated, x + HALF, y)[3];
            assert!(
                color.abs_diff(gray) <= 1,
                "equal Rec. 601 brightness at ({x}, {y}): colored {color}, gray {gray}"
            );
            if mask == 0 || mask == 255 {
                assert_eq!(color, mask, "coverage endpoint at ({x}, {y})");
            }
            samples.push((mask, color));
        }
    }
    samples.sort_unstable();
    assert_eq!(samples.first(), Some(&(0, 0)));
    assert_eq!(samples.last(), Some(&(255, 255)));
    assert!(samples.iter().map(|&(_, coverage)| coverage).is_sorted());
    assert!(
        samples
            .iter()
            .any(|&(mask, color)| mask.abs_diff(color) >= 8)
    );
}
