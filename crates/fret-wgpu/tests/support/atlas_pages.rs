use std::collections::HashSet;

use fret_render::{
    Color, DrawCmd, DrawList, FontScope, GlyphKey, GlyphRunSource, Icon, IconPath, IconStyle,
    PositionedGlyph, Rect, UiSurface, font_resolver, next_font_namespace,
};
use fret_wgpu::{
    FrameRingUpload, RenderError, StagingRing, UiPassState, WgpuUiRenderer, atlas::GlyphAtlasBudget,
};
use skrifa::{FontRef, MetadataProvider};

use super::{
    IDENTITY, SIDE, TARGET, assert_no_upload, at, headless_gpu, positioned_glyph, projection,
    read_pixels, record_pixels, regular_font, render_pixels, texture,
};

// Noto Sans CJK SC 2.004 subset U+4E00–U+53FB. See the adjacent OFL notice.
const CJK: &[u8] = include_bytes!("../fixtures/atlas_cjk.otf");
const EMOJI: &[u8] = font_test_data::CBDT;
const SURFACE_COUNT: usize = 4;
const COLUMNS: usize = 16;
const ROWS: usize = 24;
const CELL: usize = 80;
const CJK_PER_SURFACE: usize = COLUMNS * ROWS - 1;
const WIDTH: usize = COLUMNS * CELL;
const HEIGHT: usize = ROWS * CELL;
const SCALE: f32 = 2.0;
const SURFACE: UiSurface = UiSurface::Offscreen {
    width: WIDTH as f32 / SCALE,
    height: HEIGHT as f32 / SCALE,
    scale_factor: SCALE,
};

fn filled_icon(side: f32, color: Color) -> DrawList {
    let icon = Icon::new([IconPath::new("M0 0H24V24H0Z", IconStyle::Fill)]);
    let mut list = DrawList::new();
    list.push_icon(&icon, Rect::new(0.0, 0.0, side, side), color);
    list
}

#[test]
fn one_page_cannot_fit_coverage_and_color_in_the_same_frame() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    renderer.set_glyph_atlas_budget(GlyphAtlasBudget {
        max_pages: 1,
        ..Default::default()
    });
    let ahem = font_test_data::AHEM;
    let mask = positioned_glyph(ahem, 'A', 24, 8.0, 48.0);
    let space = positioned_glyph(ahem, ' ', 24, 8.0, 48.0);
    let mut emoji = positioned_glyph(EMOJI, '😀', 24, 56.0, 48.0);
    emoji.key.font_id = 1;
    let fonts = font_resolver(|id| match id {
        0 => Some(regular_font(ahem)),
        1 => Some(regular_font(EMOJI)),
        _ => None,
    });
    let mut list = DrawList::new();
    list.push_glyph_run(&[mask, emoji], Color::WHITE);
    let mut state = renderer.create_pass_state();
    for _ in 0..2 {
        assert!(matches!(
            renderer.prepare_with_resolver(
                &mut state,
                &queue,
                &list,
                TARGET,
                super::SURFACE,
                &fonts
            ),
            Err(RenderError::GlyphAtlasFull)
        ));
        assert!(!state.has_deferred_glyphs());
    }

    list.clear();
    list.push_glyph_run(&[mask], Color::WHITE);
    let stats = renderer
        .prepare_with_resolver(&mut state, &queue, &list, TARGET, super::SURFACE, &fonts)
        .unwrap();
    assert_eq!(stats.glyph_instances, 1);
    let prewarm = |renderer: &mut WgpuUiRenderer, glyphs| {
        renderer
            .prewarm_glyphs(
                &queue,
                list.font_scope(),
                (super::SURFACE, IDENTITY),
                glyphs,
                &fonts,
            )
            .unwrap()
    };
    assert_eq!(prewarm(&mut renderer, [mask, space]), 1);
    assert_eq!(prewarm(&mut renderer, [emoji, space]), 0);
    drop(state);
    assert_eq!(prewarm(&mut renderer, [emoji, space]), 1);
}

#[test]
fn dropping_a_ring_candidate_leaves_its_page_evictable_by_another_pass() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    renderer.set_glyph_atlas_budget(GlyphAtlasBudget {
        max_pages: 1,
        ..Default::default()
    });
    let mut abandoned = renderer.create_pass_state();
    let mut replacement = renderer.create_pass_state();
    let mut ring = StagingRing::new(&device);
    let mut encoder = device.create_command_encoder(&Default::default());
    ring.begin_frame().unwrap();
    let token = renderer
        .prepare_with_ring(
            &mut abandoned,
            &filled_icon(24.0, super::BLUE),
            TARGET,
            super::SURFACE,
            &font_resolver(|_| None),
            FrameRingUpload {
                encoder: &mut encoder,
                ring: &mut ring,
            },
        )
        .unwrap();
    assert_eq!(token.stats().glyph_instances, 1);
    drop(token);
    drop(encoder);
    ring.abort_unsubmitted();

    let mut emoji = DrawList::new();
    emoji.push_glyph_run(
        &[positioned_glyph(EMOJI, '😀', 24, 8.0, 48.0)],
        Color::WHITE,
    );
    let stats = renderer
        .prepare_with_resolver(
            &mut replacement,
            &queue,
            &emoji,
            TARGET,
            super::SURFACE,
            &font_resolver(|_| Some(regular_font(EMOJI))),
        )
        .unwrap();
    assert_eq!(
        (
            stats.glyph_instances,
            stats.glyph_evictions,
            stats.deferred_glyph_rasters
        ),
        (1, 1, 0)
    );
    assert_eq!(renderer.glyph_atlas_page_count(), 1);
    drop(abandoned);
}

#[test]
fn idle_prepare_reclaims_over_budget_pages_after_cpu_or_gpu_pins_release() {
    let (adapter, device, queue) = headless_gpu();
    let empty = DrawList::new();
    let icon = filled_icon(24.0, super::BLUE);
    let mut emoji = DrawList::new();
    emoji.push_glyph_run(
        &[positioned_glyph(EMOJI, '😀', 24, 8.0, 48.0)],
        Color::WHITE,
    );
    for record in [false, true] {
        let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
        let mut retired = renderer.create_pass_state();
        let mut retained = renderer.create_pass_state();
        let mut idle = renderer.create_pass_state();
        let prepare = |renderer: &mut WgpuUiRenderer, state: &mut UiPassState, list| {
            renderer
                .prepare(state, &queue, list, TARGET, super::SURFACE)
                .unwrap()
        };
        prepare(&mut renderer, &mut retired, &icon);
        renderer
            .prepare_with_resolver(
                &mut retained,
                &queue,
                &emoji,
                TARGET,
                super::SURFACE,
                &font_resolver(|_| Some(regular_font(EMOJI))),
            )
            .unwrap();
        prepare(&mut renderer, &mut idle, &empty);
        renderer.set_glyph_atlas_budget(GlyphAtlasBudget {
            max_pages: if record { 2 } else { 1 },
            ..Default::default()
        });
        assert_eq!(renderer.glyph_atlas_page_count(), 2);

        let recorded = record.then(|| {
            let mut encoder = device.create_command_encoder(&Default::default());
            let readback = record_pixels(&device, &mut encoder, TARGET, None, |pass| {
                renderer
                    .render_screen(&retired, &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]))
                    .unwrap();
            });
            (encoder, readback)
        });
        if record {
            prepare(&mut renderer, &mut retired, &empty);
        } else {
            let invalid = UiSurface::Offscreen {
                width: 0.0,
                height: 128.0,
                scale_factor: 1.0,
            };
            assert!(matches!(
                renderer.prepare(&mut retired, &queue, &empty, TARGET, invalid),
                Err(RenderError::InvalidSurface)
            ));
        }
        assert_eq!(renderer.glyph_atlas_page_count(), 2);
        if let Some((encoder, readback)) = recorded {
            assert_eq!(prepare(&mut renderer, &mut idle, &empty).glyph_evictions, 0);
            let pixels = read_pixels(&device, queue.submit([encoder.finish()]), &readback);
            assert_eq!(at(&pixels, 16, 16), [0, 0, 255, 255]);
        }
        let stats = prepare(&mut renderer, &mut idle, &empty);
        assert_no_upload(stats);
        assert_eq!(stats.glyph_evictions, 1);
        assert_eq!(renderer.glyph_atlas_page_count(), 1);
        assert_no_upload(prepare(&mut renderer, &mut retained, &emoji));
    }
}

#[test]
fn private_evictions_do_not_change_public_eviction_deferral_or_pixels() {
    let (adapter, device, queue) = headless_gpu();
    let icon = Icon::new([IconPath::new("M0 0H24V24H0Z", IconStyle::Fill)]);
    let mut emoji = positioned_glyph(EMOJI, '😀', 24, 82.0, 48.0);
    emoji.key.font_id = 1;
    let ahem = font_test_data::AHEM;
    let coverage = positioned_glyph(ahem, 'A', 24, 82.0, 48.0);
    let fonts = font_resolver(|id| match id {
        0 => Some(regular_font(ahem)),
        1 => Some(regular_font(EMOJI)),
        _ => None,
    });
    let sample = |public_changes, private_changes| {
        let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
        let mut limits = fret_wgpu::GpuAdmissionLimits::default();
        limits.max_glyph_evictions_per_frame = 1;
        renderer.set_gpu_admission_limits(limits);
        renderer.set_glyph_atlas_budget(GlyphAtlasBudget {
            max_pages: 1,
            max_bytes: 64 * 64,
        });
        let mut state = renderer.create_pass_state();
        let mut list = DrawList::new();
        let replacement = Icon::new([IconPath::new("M0 0H24V24H0Z", IconStyle::Fill)]);
        let prepare = |renderer: &mut WgpuUiRenderer, state: &mut UiPassState, list: &DrawList| {
            renderer
                .prepare_with_resolver(state, &queue, list, TARGET, super::SURFACE, &fonts)
                .unwrap()
        };
        for second in [false, true] {
            list.clear();
            list.append_glyphs_at(
                &[if second && private_changes {
                    coverage
                } else {
                    emoji
                }],
                [0.0; 2],
            );
            list.push_glyph_pass(
                GlyphRunSource::PrivateText { start: 0, count: 1 },
                Color::WHITE,
                [0.0; 2],
                0.0,
            );
            list.push_icon(
                if second && public_changes {
                    &replacement
                } else {
                    &icon
                },
                Rect::new(0.0, 0.0, 62.0, 62.0),
                super::RED,
            );
            let stats = prepare(&mut renderer, &mut state, &list);
            assert_eq!(stats.glyph_instances, 2);
            assert_eq!(stats.glyph_evictions, u32::from(second && public_changes));
            assert_eq!(stats.deferred_glyph_rasters, 0);
        }
        let pixels = render_pixels(
            &device,
            &queue,
            &renderer,
            &state,
            [projection()],
            (TARGET, None),
        );
        assert_eq!(at(&pixels, 16, 16), [255, 0, 0, 255]);
        pixels
            .as_chunks::<{ SIDE as usize }>()
            .0
            .iter()
            .flat_map(|row| row[..64].iter().copied())
            .collect::<Vec<_>>()
    };
    let reference = sample(true, false);
    assert_eq!(sample(true, true), reference);
    assert_eq!(sample(false, true), reference);
}

#[test]
fn page_budget_counts_cleared_pages_until_recorded_draws_finish() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    renderer.set_glyph_atlas_budget(GlyphAtlasBudget {
        max_pages: 1,
        ..Default::default()
    });
    let mut old = renderer.create_pass_state();
    let mut replacement = renderer.create_pass_state();
    let first = filled_icon(48.0, super::BLUE);
    let next = filled_icon(48.0, super::RED);
    renderer
        .prepare(&mut old, &queue, &first, TARGET, super::SURFACE)
        .unwrap();

    renderer.clear_glyph_atlas();
    assert_eq!(renderer.glyph_atlas_page_count(), 0);
    let mut encoder = device.create_command_encoder(&Default::default());
    let readback = record_pixels(&device, &mut encoder, TARGET, None, |pass| {
        renderer
            .render_screen(&old, &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]))
            .unwrap();
    });
    drop(old);
    let deferred = renderer
        .prepare(&mut replacement, &queue, &next, TARGET, super::SURFACE)
        .unwrap();
    assert_eq!(
        (deferred.glyph_instances, deferred.deferred_glyph_rasters),
        (0, 1)
    );

    let pixels = read_pixels(&device, queue.submit([encoder.finish()]), &readback);
    assert_eq!(at(&pixels, 16, 16), [0, 0, 255, 255]);
    let stats = renderer
        .prepare(&mut replacement, &queue, &next, TARGET, super::SURFACE)
        .unwrap();
    assert_eq!(stats.glyph_instances, 1);
    assert_eq!(renderer.glyph_atlas_page_count(), 1);
}

#[test]
fn unsupported_color_format_releases_prepared_glyph_pages() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let list = filled_icon(24.0, super::BLUE);
    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, super::SURFACE)
        .unwrap();
    assert_eq!(stats.glyph_instances, 1);
    assert_eq!(renderer.reclaim_unused_glyph_pages(), 0);

    let format = wgpu::TextureFormat::Rgba8Uint;
    let rejected = TARGET.with_color_format(format);
    assert!(matches!(
        renderer.prepare(&mut state, &queue, &list, rejected, super::SURFACE),
        Err(RenderError::UnsupportedColorFormat(actual)) if actual == format
    ));
    assert_eq!(renderer.reclaim_unused_glyph_pages(), 1);

    let retry = renderer
        .prepare(&mut state, &queue, &list, TARGET, super::SURFACE)
        .unwrap();
    assert_eq!(retry.glyph_instances, 1);
    assert!(retry.atlas_upload_bytes > 0);
}

#[test]
fn byte_budget_counts_color_pages_and_recycles_a_full_mask_page() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    renderer.set_glyph_atlas_budget(GlyphAtlasBudget {
        max_pages: 8,
        max_bytes: 64 * 64,
    });
    let mut state = renderer.create_pass_state();
    let mut probe = renderer.create_pass_state();
    let full_page = filled_icon(62.0, super::BLUE);
    let stats = renderer
        .prepare(&mut state, &queue, &full_page, TARGET, super::SURFACE)
        .unwrap();
    assert_eq!(stats.atlas_upload_bytes, 64 * 64);

    let mut color = DrawList::new();
    color.push_glyph_run(
        &[super::positioned_glyph(EMOJI, '😀', 64, 8.0, 72.0)],
        Color::WHITE,
    );
    let fonts = font_resolver(|_| Some(regular_font(EMOJI)));
    let deferred = renderer
        .prepare_with_resolver(&mut probe, &queue, &color, TARGET, super::SURFACE, &fonts)
        .unwrap();
    assert_eq!(
        (deferred.glyph_instances, deferred.deferred_glyph_rasters),
        (0, 1)
    );

    let small = filled_icon(12.0, super::RED);
    let stats = renderer
        .prepare(&mut state, &queue, &small, TARGET, super::SURFACE)
        .unwrap();
    assert_eq!(stats.glyph_instances, 1);
    assert_eq!(stats.atlas_upload_bytes, 14 * 14);
    assert_eq!(renderer.glyph_atlas_page_count(), 1);
    assert_no_upload(
        renderer
            .prepare(&mut state, &queue, &small, TARGET, super::SURFACE)
            .unwrap(),
    );

    let stats = renderer
        .prepare_with_resolver(&mut state, &queue, &color, TARGET, super::SURFACE, &fonts)
        .unwrap();
    assert_eq!(stats.glyph_instances, 1);
    assert!((1..=64 * 64).contains(&stats.atlas_upload_bytes));
    assert_eq!(renderer.glyph_atlas_page_count(), 1);
    let mut encoder = device.create_command_encoder(&Default::default());
    let readback = record_pixels(&device, &mut encoder, TARGET, None, |pass| {
        renderer
            .render_screen(&state, &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]))
            .unwrap();
    });
    let pixels: Vec<[u8; 4]> = read_pixels(&device, queue.submit([encoder.finish()]), &readback);
    assert!(
        pixels
            .into_iter()
            .any(|[r, g, b, a]| a > 128 && r.abs_diff(b).max(g.abs_diff(b)) >= 16)
    );
}

#[test]
fn shared_atlas_hint_modes_match_cold_renders_in_both_orders() {
    let (adapter, device, queue) = headless_gpu();
    let font = include_bytes!("../../../../registries/fret-ui-app/fonts/InterVariable.ttf");
    let fonts = font_resolver(|_| Some(regular_font(font)));
    let scope = FontScope::new(next_font_namespace(), 0);
    let cases = [(14, 1.0), (7, 2.0)].map(|(logical_size, scale)| {
        let size = SIDE as f32 / scale;
        let surface = UiSurface::Offscreen {
            width: size,
            height: size,
            scale_factor: scale,
        };
        let mut list = DrawList::new();
        list.set_font_scope(scope);
        // Both cases use the same 14px glyph keys and the same physical pen positions.
        let glyphs = [('T', 12.0), ('O', 36.0), ('m', 60.0)].map(|(ch, x)| {
            positioned_glyph(
                font,
                ch,
                logical_size * scale as u16,
                x / scale,
                40.0 / scale,
            )
        });
        list.push_glyph_run(&glyphs, Color::WHITE);
        (surface, list)
    });
    let prepare = |renderer: &mut WgpuUiRenderer, index: usize| {
        let mut state = renderer.create_pass_state();
        let (surface, list) = &cases[index];
        let stats = renderer
            .prepare_with_resolver(&mut state, &queue, list, TARGET, *surface, &fonts)
            .unwrap();
        assert_eq!(stats.glyph_instances, 3);
        assert!(
            stats.atlas_upload_bytes > 0,
            "expected new hint variants for case {index}"
        );
        state
    };
    let capture = |renderer: &WgpuUiRenderer, state: &UiPassState, index: usize| {
        let (width, height) = cases[index].0.logical_size();
        render_pixels(
            &device,
            &queue,
            renderer,
            state,
            [fret_wgpu::ortho_projection(width, height)],
            (TARGET, None),
        )
    };
    let cold = [0, 1].map(|index| {
        let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
        let state = prepare(&mut renderer, index);
        let pixels = capture(&renderer, &state, index);
        assert!(pixels.iter().any(|pixel| pixel[3] > 128));
        pixels
    });
    assert!(
        cold[0] != cold[1],
        "fixture must distinguish hinted and unhinted outlines"
    );

    for order in [[0, 1], [1, 0]] {
        let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
        let states = order.map(|index| prepare(&mut renderer, index));
        assert_eq!(renderer.glyph_atlas_page_count(), 1);
        for (index, state) in order.into_iter().zip(&states) {
            assert!(
                capture(&renderer, state, index) == cold[index],
                "case {index} differs from its cold render in order {order:?}"
            );
        }
    }
}

#[test]
fn world_glyph_rgss_averages_the_footprint_inside_the_padded_atlas_tile() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = filled_icon(24.0, super::BLUE);
    let stripe = Icon::new([IconPath::new("M0 0H7V24H0Z M9 0H24V24H9Z", IconStyle::Fill)]);
    list.push_icon(&stripe, Rect::new(32.0, 0.0, 24.0, 24.0), super::RED);
    let world = UiSurface::WorldSpace3D {
        width: SIDE as f32,
        height: SIDE as f32,
        pixels_per_unit: SIDE as f32 * 0.5,
        raster_scale: 1.0,
        model_matrix: IDENTITY,
    };
    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, world)
        .unwrap();
    assert_eq!(stats.glyph_instances, 2);
    assert_eq!(stats.atlas_upload_bytes, 2 * 26 * 26);
    assert_eq!(renderer.glyph_atlas_page_count(), 1);
    assert_no_upload(
        renderer
            .prepare(&mut state, &queue, &list, TARGET, world)
            .unwrap(),
    );

    // The stripe's left edge projects to x = 16.46875. At x = 16.5 the center is a
    // quarter texel inside the tile. The four taps must stay clear of its padding.
    let mut oblique = IDENTITY;
    oblique[0][0] = 0.125;
    oblique[1][1] = 0.5;
    oblique[3][0] = 2.0 * (16.46875 - 4.0) / SIDE as f32 - 1.0 + oblique[0][0];
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [oblique],
        (TARGET, None),
    );
    assert_eq!(at(&pixels, 12, 38), [0, 0, 255, 255]);
    assert_eq!(at(&pixels, 15, 38), [0; 4]);
    assert_eq!(at(&pixels, 16, 38), [255, 0, 0, 255]);
    // The taps at the second pixel cover the two-texel gap with 75% mean coverage.
    let [r, g, b, a] = at(&pixels, 17, 38);
    assert!(
        r.abs_diff(191) <= 2 && a.abs_diff(191) <= 2,
        "oblique gap {r},{a}"
    );
    assert_eq!([g, b], [0; 2]);
    assert_eq!(at(&pixels, 18, 38), [255, 0, 0, 255]);

    let stripe_bounds = Rect::new(32.0, 0.0, 24.0, 24.0);
    let mut isolated = DrawList::new();
    isolated.push(DrawCmd::PushLayer {
        bounds: stripe_bounds,
        opacity: 1.0,
        blend_mode: fret_render::BlendMode::SrcOver,
        color_matrix: None,
    });
    isolated.push_icon(&stripe, stripe_bounds, super::RED);
    isolated.push(DrawCmd::PopLayer);
    renderer
        .prepare(&mut state, &queue, &isolated, TARGET, world)
        .unwrap();
    let mut encoder = device.create_command_encoder(&Default::default());
    renderer
        .prepare_layers(
            &mut state,
            &mut encoder,
            [SIDE; 2],
            fret_wgpu::BackdropSource::Clear(wgpu::Color::TRANSPARENT),
        )
        .unwrap();
    let buffer = super::record_pixels(&device, &mut encoder, TARGET, None, |pass| {
        renderer
            .render_with_projection(
                &state,
                &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]),
                oblique,
            )
            .unwrap();
    });
    let isolated = super::read_pixels(&device, queue.submit([encoder.finish()]), &buffer);
    for x in 16..19 {
        assert_eq!(at(&isolated, x, 38), at(&pixels, x, 38));
    }

    // A unit footprint uses bilinear sampling and still sees the transparent one-texel border.
    renderer
        .prepare(&mut state, &queue, &list, TARGET, world)
        .unwrap();
    let mut unit = IDENTITY;
    unit[3][0] = 0.5 / SIDE as f32;
    let pixels = render_pixels(&device, &queue, &renderer, &state, [unit], (TARGET, None));
    let [r, g, b, a] = at(&pixels, 32, 12);
    assert!(
        r.abs_diff(191) <= 2 && a.abs_diff(191) <= 2,
        "unit footprint {r},{a}"
    );
    assert_eq!([g, b], [0; 2]);

    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, super::SURFACE)
        .unwrap();
    assert_eq!(stats.atlas_upload_bytes, 0);
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    assert_eq!(at(&pixels, 38, 12), [255, 0, 0, 255]);
    assert_eq!(at(&pixels, 39, 12), [0; 4]);
    assert_eq!(at(&pixels, 40, 12), [0; 4]);
    assert_eq!(at(&pixels, 41, 12), [255, 0, 0, 255]);
}

#[test]
fn shared_atlas_grows_and_reclaims_hidpi_cjk_and_emoji_pages() {
    let cjk_map = FontRef::from_index(CJK, 0).unwrap().charmap();
    let cjk: Vec<_> = (0x4e00..0x4e00 + (SURFACE_COUNT * CJK_PER_SURFACE) as u32)
        .map(|codepoint| cjk_map.map(codepoint).unwrap_or_default().to_u32() as u16)
        .collect();
    assert!(cjk.len() > 1_500);
    assert!(
        cjk.iter().all(|&id| id != 0),
        "CJK fixture is missing glyphs"
    );
    assert_eq!(cjk.iter().copied().collect::<HashSet<_>>().len(), cjk.len());
    let emoji = FontRef::from_index(EMOJI, 0)
        .unwrap()
        .charmap()
        .map('😀')
        .unwrap_or_default()
        .to_u32() as u16;
    assert_ne!(emoji, 0);

    let scope = FontScope::new(next_font_namespace(), 0);
    let lists: Vec<_> = cjk
        .as_chunks::<CJK_PER_SURFACE>()
        .0
        .iter()
        .map(|ids| surface_list(scope, ids, emoji))
        .collect();
    let fonts = font_resolver(|id| match id {
        0 => Some(regular_font(CJK)),
        1 => Some(regular_font(EMOJI)),
        _ => None,
    });
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut idle = renderer.create_pass_state();
    let empty = DrawList::new();
    renderer
        .prepare(&mut idle, &queue, &empty, TARGET, SURFACE)
        .unwrap();
    assert_eq!(renderer.glyph_atlas_page_count(), 0);

    let mut states: Vec<_> = lists
        .iter()
        .enumerate()
        .map(|(i, list)| {
            let mut state = renderer.create_pass_state();
            let stats = renderer
                .prepare_with_resolver(&mut state, &queue, list, TARGET, SURFACE, &fonts)
                .unwrap_or_else(|err| panic!("preparing HiDPI surface {i}: {err}"));
            assert_eq!(stats.glyph_instances, (CJK_PER_SURFACE + 1) as u32);
            assert!(stats.atlas_upload_bytes > 0);
            state
        })
        .collect();
    let peak = renderer.glyph_atlas_page_count();
    assert!(
        peak > 2,
        "the masks should grow beyond one page alongside emoji"
    );
    assert_eq!(renderer.reclaim_unused_glyph_pages(), 0);

    // Prepare all surfaces before drawing so every tile is pinned under atlas pressure.
    let mut survivor = states.pop().unwrap();
    let pixels = render_atlas_surface(&device, &queue, &renderer, &survivor);
    let mut ink_area = check_glyph_cells(&pixels);
    for state in &states {
        ink_area += check_glyph_cells(&render_atlas_surface(&device, &queue, &renderer, state));
    }
    // Even before padding and allocator overhead, the visible CJK ink boxes alone
    // could not fit in the old eight 512×512 mask pages.
    assert!(ink_area > 8 * 512 * 512, "only {ink_area} mask pixels");

    drop(states);
    let reclaimed = renderer.reclaim_unused_glyph_pages();
    assert!(
        (1..peak).contains(&reclaimed),
        "reclaimed {reclaimed} of {peak} pages with one surface still live"
    );
    assert_eq!(renderer.glyph_atlas_page_count(), peak - reclaimed);
    let last_list = lists.last().unwrap();
    assert_no_upload(
        renderer
            .prepare(&mut survivor, &queue, last_list, TARGET, SURFACE)
            .unwrap(),
    );
    assert!(
        render_atlas_surface(&device, &queue, &renderer, &survivor) == pixels,
        "reclamation changed pixels on the prepared surface"
    );

    // A new pass without a font resolver must find the surviving tiles in the atlas.
    let mut fresh = renderer.create_pass_state();
    let hit = renderer
        .prepare(&mut fresh, &queue, last_list, TARGET, SURFACE)
        .unwrap();
    assert_eq!(hit.glyph_instances, (CJK_PER_SURFACE + 1) as u32);
    assert_eq!(hit.atlas_upload_bytes, 0);
    assert!(
        render_atlas_surface(&device, &queue, &renderer, &fresh) == pixels,
        "a fresh pass sampled different pixels from the surviving pages"
    );

    drop(fresh);
    drop(survivor);
    assert_no_upload(
        renderer
            .prepare(&mut idle, &queue, &empty, TARGET, SURFACE)
            .unwrap(),
    );
    assert!(renderer.glyph_atlas_page_count() > 0);
    assert!(renderer.reclaim_unused_glyph_pages() > 0);
    assert_eq!(renderer.glyph_atlas_page_count(), 0);
}

#[test]
fn bounded_mixed_dpi_pressure_preserves_emoji_and_stops_evicting_at_the_tighter_limit() {
    let cjk = FontRef::from_index(CJK, 0).unwrap().charmap();
    let ids: Vec<_> = (0x4e00_u32..0x4e00 + 40)
        .map(|codepoint| cjk.map(codepoint).unwrap_or_default().to_u32() as u16)
        .collect();
    let emoji = FontRef::from_index(EMOJI, 0)
        .unwrap()
        .charmap()
        .map('😀')
        .unwrap()
        .to_u32() as u16;
    let mut list = surface_list(FontScope::new(next_font_namespace(), 0), &ids, emoji);
    list.glyphs_mut().rotate_right(1);
    list.glyphs_mut()[0].x = 40.0;
    list.glyphs_mut()[0].y = 28.0;
    let fonts = font_resolver(|id| match id {
        0 => Some(regular_font(CJK)),
        1 => Some(regular_font(EMOJI)),
        _ => None,
    });
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    renderer.set_glyph_atlas_budget(GlyphAtlasBudget {
        max_pages: 2,
        max_bytes: 5 * 1024 * 1024,
    });
    let mut limits = fret_wgpu::GpuAdmissionLimits::default();
    limits.max_glyph_evictions_per_frame = 1;
    renderer.set_gpu_admission_limits(limits);
    renderer.set_max_new_glyphs_per_frame(std::num::NonZeroU32::new(16).unwrap());

    let mut state = renderer.create_pass_state();
    let mut saw_deferred = false;
    for scale in [1.0, 2.0, 1.5, 2.5] {
        let surface = UiSurface::Offscreen {
            width: WIDTH as f32 / SCALE,
            height: HEIGHT as f32 / SCALE,
            scale_factor: scale,
        };
        let stats = renderer
            .prepare_with_resolver(&mut state, &queue, &list, TARGET, surface, &fonts)
            .unwrap();
        assert!(stats.glyph_evictions <= 1);
        assert!(stats.glyph_instances > 0);
        saw_deferred |= stats.deferred_glyph_rasters > 0;
        assert_eq!(renderer.glyph_atlas_page_count(), 2);
        let pixels = render_pixels(
            &device,
            &queue,
            &renderer,
            &state,
            [fret_wgpu::ortho_projection(128.0, 128.0)],
            (TARGET, None),
        );
        assert!(
            pixels
                .iter()
                .take(32 * SIDE as usize)
                .any(|&[red, green, blue, alpha]| {
                    alpha > 64 && red.abs_diff(blue).max(green.abs_diff(blue)) >= 16
                }),
            "color emoji missing under pressure at scale {scale}"
        );
    }
    assert!(saw_deferred);
    limits.max_glyph_evictions_per_frame = 0;
    renderer.set_gpu_admission_limits(limits);
    list.set_font_scope(FontScope::new(next_font_namespace(), 0));
    let stats = renderer
        .prepare_with_resolver(&mut state, &queue, &list, TARGET, SURFACE, &fonts)
        .unwrap();
    assert_eq!(stats.glyph_evictions, 0);
    assert!(stats.deferred_glyph_rasters > 0);
}

fn surface_list(scope: FontScope, cjk: &[u16], emoji: u16) -> DrawList {
    let glyphs: Vec<_> = cjk
        .iter()
        .map(|&id| (0, id))
        .chain([(1, emoji)])
        .enumerate()
        .map(|(i, (font_id, glyph_id))| PositionedGlyph {
            key: GlyphKey {
                font_id,
                glyph_id,
                size_px_q4: 64 * 16,
            },
            x: (i % COLUMNS * CELL + 8) as f32 / SCALE,
            y: (i / COLUMNS * CELL + 62) as f32 / SCALE,
        })
        .collect();
    let mut list = DrawList::with_capacity(1, glyphs.len());
    list.set_font_scope(scope);
    list.push_glyph_run(&glyphs, Color::WHITE);
    list
}

fn check_glyph_cells(pixels: &[[u8; 4]]) -> usize {
    let mut mask_area = 0;
    for cell in 0..COLUMNS * ROWS {
        let emoji = cell == CJK_PER_SURFACE;
        let x = cell % COLUMNS * CELL;
        let y = cell / COLUMNS * CELL;
        let (mut left, mut top, mut right, mut bottom) = (CELL, CELL, 0, 0);
        for row in 0..CELL {
            let start = (y + row) * WIDTH + x;
            for (col, &[r, g, b, a]) in pixels[start..start + CELL].iter().enumerate() {
                if a >= 32 && (!emoji || r.abs_diff(g).max(g.abs_diff(b)) >= 16) {
                    left = left.min(col);
                    top = top.min(row);
                    right = right.max(col + 1);
                    bottom = bottom.max(row + 1);
                }
            }
        }
        assert!(
            right > left && bottom > top,
            "missing ink in glyph cell {cell}"
        );
        if !emoji {
            mask_area += (right - left) * (bottom - top);
        }
    }
    mask_area
}

fn render_atlas_surface(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    renderer: &WgpuUiRenderer,
    state: &UiPassState,
) -> Vec<[u8; 4]> {
    let target = texture(
        device,
        WIDTH as u32,
        HEIGHT as u32,
        TARGET.color_format(),
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
    );
    let view = target.create_view(&Default::default());
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: (WIDTH * HEIGHT * 4) as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        renderer
            .render_screen(
                state,
                &mut fret_wgpu::UiRenderPass::new(&mut pass, [WIDTH as u32, HEIGHT as u32]),
            )
            .unwrap();
    }
    encoder.copy_texture_to_buffer(
        target.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some((WIDTH * 4) as u32),
                rows_per_image: None,
            },
        },
        target.size(),
    );
    read_pixels(device, queue.submit([encoder.finish()]), &readback)
}
