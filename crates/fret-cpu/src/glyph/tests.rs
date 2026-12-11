use std::cell::Cell;

use font_test_data::{AHEM, CBDT};
use fret_render::{
    Color, ColorTransfer, GlyphKey, IconPath, IconStyle, font_resolver,
    glyph::{GammaParams, GlyphCoverage},
};
use skrifa::{FontRef, MetadataProvider};

use super::*;

const SCOPE: FontScope = FontScope::new(1, 0);
const FONT_ID: u32 = 7;

fn source(data: &[u8]) -> FontSource<'_> {
    FontSource {
        data,
        index: 0,
        normalized_coords: &[],
        embolden: false,
        skew_degrees: None,
    }
}

fn positioned(font: &[u8], ch: char, size: u16, [x, y]: [f32; 2]) -> PositionedGlyph {
    let face = FontRef::from_index(font, 0).unwrap();
    PositionedGlyph {
        key: GlyphKey {
            font_id: FONT_ID,
            glyph_id: face.charmap().map(ch).unwrap_or_default().to_u32() as u16,
            size_px_q4: size * 16,
        },
        x,
        y,
    }
}

fn center(rect: Rect) -> [f32; 2] {
    [rect.x + rect.width * 0.5, rect.y + rect.height * 0.5]
}

fn coverage(color: Color) -> GlyphCoverage {
    GlyphCoverage::new(color, GammaParams::default(), ColorTransfer::Linear)
}

#[test]
fn modulated_glyph_run_matches_individually_tinted_draws() {
    use crate::{CpuPixelFormat, CpuTarget, CpuUiRenderer};
    use fret_render::{DamageRegion, DrawList, GlyphModulation};

    let glyphs = [
        positioned(AHEM, 'A', 14, [4.0, 20.0]),
        positioned(AHEM, 'B', 14, [26.0, 20.0]),
        positioned(AHEM, 'C', 14, [48.0, 20.0]),
    ];
    let base = Color::from_linear(0.8, 0.5, 1.0, 0.8);
    let samples = [
        ([0.0, 2.0], [1.0, 0.0, 0.5, 0.75]),
        ([1.0, -2.0], [0.0, 1.0, 0.25, 0.5]),
        ([0.0, 0.0], [1.0, 1.0, 1.0, 0.0]),
    ];
    let mut batched = DrawList::new();
    let run = batched.append_modulated_glyphs_at(&glyphs, [0.0; 2], |ordinal| {
        let (shift, color_scale) = samples[ordinal];
        (shift, GlyphModulation { color_scale })
    });
    batched.push_glyph_pass(run, base, [0.0; 2], 0.0);
    let mut reference = DrawList::new();
    for (glyph, ([x, y], [red, green, blue, alpha])) in glyphs.iter().zip(samples) {
        reference.push_glyph_run_at(
            std::slice::from_ref(glyph),
            Color::from_linear(base.r * red, base.g * green, base.b * blue, base.a * alpha),
            (x, y),
        );
    }
    let mut renderer = CpuUiRenderer::new();
    let mut render = |list: &DrawList| {
        let mut pixels = vec![0; 64 * 32 * 4];
        renderer
            .render(
                list,
                CpuTarget {
                    pixels: &mut pixels,
                    width: 64,
                    height: 32,
                    stride: 64 * 4,
                    format: CpuPixelFormat::Rgba8Srgb,
                    scale_factor: 1.0,
                },
                DamageRegion::FULL,
                &font_resolver(|_| Some(source(AHEM))),
            )
            .unwrap();
        pixels
    };
    let expected = render(&reference);
    assert!(expected.iter().any(|channel| *channel != 0));
    assert_eq!(render(&batched), expected);
}

#[test]
fn fill_shadow_and_stroke_use_local_baseline_and_translation_snap() {
    let mut cache = CpuGlyphCache::default();
    let lookups = Cell::new(0);
    let fonts = font_resolver(|id| {
        assert_eq!(id, FONT_ID);
        lookups.set(lookups.get() + 1);
        Some(source(AHEM))
    });
    let glyph = positioned(AHEM, 'A', 28, [12.26, 32.24]);
    let transform = Affine2d::translation([0.25, 0.5]);
    let mut raster = |offset, stroke| {
        cache
            .glyph(
                SCOPE,
                glyph,
                (offset, stroke),
                (transform, 1.0, SnapMode::Pixel, [0.0; 2]),
                &fonts,
            )
            .unwrap()
            .unwrap()
    };
    let fill = raster([0.0; 2], 0.0);
    let offset = [5.0, 3.0];
    let shadow = raster(offset, 0.0);
    let stroke = raster([0.0; 2], 4.0);
    assert_eq!(lookups.get(), 2);
    assert_eq!(fill.bounds.x, 11.75);
    assert_eq!(fill.bounds.y.fract(), 0.5);
    assert_eq!(shadow.bounds, fill.bounds.translated(offset));
    let color = Color::from_linear(0.25, 0.5, 0.75, 0.5);
    assert_eq!(
        fill.sample(center(fill.bounds), color, false, coverage(color)),
        [0.125, 0.25, 0.375, 0.5]
    );
    assert_eq!(
        shadow.sample(center(shadow.bounds), color, true, coverage(color)),
        [0.125, 0.25, 0.375, 0.5]
    );
    assert!(stroke.bounds.x < fill.bounds.x && stroke.bounds.width > fill.bounds.width);
    assert_eq!(
        stroke.sample(
            center(fill.bounds),
            Color::WHITE,
            false,
            coverage(Color::WHITE)
        ),
        [0.0; 4]
    );
    assert!(
        stroke.sample(
            [stroke.bounds.x + 1.0, center(stroke.bounds)[1]],
            Color::WHITE,
            false,
            coverage(Color::WHITE),
        )[3] > 0.0
    );
}

#[test]
fn glyph_scale_animation_reuses_masks_and_keeps_resting_dpr_size() {
    const FRAMES: u32 = 60;
    for dpr in [1.0, 1.25, 1.5, 2.0] {
        let mut cache = CpuGlyphCache::default();
        let lookups = Cell::new(0);
        let fonts = font_resolver(|_| {
            lookups.set(lookups.get() + 1);
            Some(source(AHEM))
        });
        let mut glyph = positioned(AHEM, 'A', 23, [12.0, 32.0]);
        // DrawList glyph sizes already include the surface's DPR.
        glyph.key.size_px_q4 = (23.25 * dpr * 16.0) as u16;
        let render = |cache: &mut CpuGlyphCache, transform| {
            cache
                .glyph(
                    SCOPE,
                    glyph,
                    ([0.0; 2], 0.0),
                    (transform, dpr, SnapMode::Pixel, [0.0; 2]),
                    &fonts,
                )
                .unwrap()
                .unwrap()
        };
        let resting = render(&mut cache, Affine2d::IDENTITY);
        let resting_key = MaskKey::Text(
            SCOPE,
            GlyphVariant {
                glyph: glyph.key,
                stroke_q4: 0,
                subpixel_x: 0,
                hint_mode: false,
            },
        );
        assert!(cache.entries.contains_key(&resting_key), "DPR {dpr}");

        for frame in 0..FRAMES {
            let zoom = 1.0 + 0.5 * frame as f32 / (FRAMES - 1) as f32;
            let transform = Affine2d::from_cols([zoom, 0.0], [0.0, zoom], [0.0; 2]);
            render(&mut cache, transform);
        }
        assert_eq!(lookups.get(), 3, "DPR {dpr}");
        assert_eq!(cache.entries.len(), 3, "DPR {dpr}");
        assert_eq!(
            render(&mut cache, Affine2d::IDENTITY).bounds,
            resting.bounds,
            "DPR {dpr}"
        );
        assert_eq!(lookups.get(), 3, "return to rest at DPR {dpr}");
    }
}

#[test]
fn same_glyph_id_isolated_by_font_namespace_and_revision() {
    let mut cache = CpuGlyphCache::default();
    let glyph = positioned(CBDT, '😀', 32, [12.0, 40.0]);
    assert_eq!(
        glyph.key.glyph_id,
        positioned(AHEM, ' ', 32, [0.0; 2]).key.glyph_id
    );
    let ahem = font_resolver(|_| Some(source(AHEM)));
    let emoji = font_resolver(|_| Some(source(CBDT)));
    let no_fonts = font_resolver(|_| None);
    let invalid = font_resolver(|_| Some(source(&[])));
    let revision = FontScope::new(SCOPE.namespace, 1);
    let other = FontScope::new(2, 1);
    let mut raster = |scope, fonts: &dyn FontResolver| {
        cache.glyph(
            scope,
            glyph,
            ([0.0; 2], 0.0),
            (Affine2d::IDENTITY, 1.0, SnapMode::Pixel, [0.0; 2]),
            fonts,
        )
    };
    assert!(raster(SCOPE, &ahem).unwrap().is_none());
    let colored = raster(revision, &emoji).unwrap().unwrap();
    assert!(raster(other, &ahem).unwrap().is_none());
    assert!(raster(revision, &no_fonts).unwrap().is_some());
    assert_eq!(
        raster(FontScope::new(2, 2), &no_fonts).unwrap_err(),
        GlyphError::MissingFont(FONT_ID)
    );
    assert_eq!(
        raster(FontScope::new(2, 2), &invalid).unwrap_err(),
        GlyphError::InvalidFont(FONT_ID)
    );
    assert!(raster(FontScope::new(2, 2), &emoji).unwrap().is_some());

    let tint = Color::from_linear(0.0, 0.0, 1.0, 0.5);
    let mut colored_pixels = 0;
    for y in 0..colored.bounds.height as u32 {
        for x in 0..colored.bounds.width as u32 {
            let point = [
                colored.bounds.x + x as f32 + 0.5,
                colored.bounds.y + y as f32 + 0.5,
            ];
            let ink = colored.sample(point, tint, false, coverage(tint));
            let shadow = colored.sample(point, tint, true, coverage(tint));
            assert_eq!(shadow, [0.0, 0.0, ink[3], ink[3]]);
            assert_eq!(
                ink,
                colored.sample(
                    point,
                    Color::WHITE.modulate_alpha(tint.a),
                    false,
                    coverage(Color::WHITE)
                )
            );
            colored_pixels += usize::from(ink[3] > 0.25 && ink[0] > 0.1 && ink[1] > ink[2]);
        }
    }
    assert!(colored_pixels > 20);
}

#[test]
fn icons_fit_and_snap_the_view_box_and_keep_stroke_overhang() {
    let icon = Icon::new([
        IconPath::new("M8 16H32V28H8Z M14 19H26V25H14Z", IconStyle::EvenOddFill),
        IconPath::new("M8 18V26", IconStyle::Stroke { width: 4.0 }),
    ])
    .with_view_box(Rect::new(8.0, 16.0, 24.0, 12.0));
    let mut cache = CpuGlyphCache::default();
    let mask = cache
        .icon(
            &icon,
            Rect::new(2.25, 3.25, 24.0, 24.0),
            Affine2d::translation([0.25, 0.25]),
            1.0,
            SnapMode::Pixel,
            [0.0; 2],
        )
        .unwrap();
    let sample = |point| mask.sample(point, Color::WHITE, false, coverage(Color::WHITE))[3];
    assert_eq!(mask.bounds, Rect::new(-0.25, 6.75, 30.0, 18.0));
    assert_eq!(sample([1.25, 15.25]), 1.0);
    assert_eq!(sample([10.25, 15.25]), 0.0);
    assert_eq!(sample([25.25, 15.25]), 1.0);
    assert_eq!(sample([-1.25, 15.25]), 0.0);
}

#[test]
fn lru_evicts_cold_masks_and_keeps_prepared_samples_alive() {
    fn send_sync<T: Send + Sync>() {}
    send_sync::<PlacedMask>();
    let square = || Icon::new([IconPath::new("M0 0H24V24H0Z", IconStyle::Fill)]);
    let (a, b, c) = (square(), square(), square());
    let bounds = Rect::new(0.0, 0.0, 24.0, 24.0);
    let raster = |cache: &mut CpuGlyphCache, icon| {
        cache
            .icon(
                icon,
                bounds,
                Affine2d::IDENTITY,
                1.0,
                SnapMode::Pixel,
                [0.0; 2],
            )
            .unwrap()
    };
    let mut cache = CpuGlyphCache::default();
    raster(&mut cache, &a);
    let bytes = cache.resident_bytes();
    cache.set_max_bytes(2 * bytes);
    let pinned = raster(&mut cache, &b);
    raster(&mut cache, &a);
    raster(&mut cache, &c);
    let key = |icon: &Icon| MaskKey::Icon(icon.id(), [24, 24]);
    assert_eq!(cache.resident_bytes(), 2 * bytes);
    assert!(cache.entries.contains_key(&key(&a)));
    assert!(!cache.entries.contains_key(&key(&b)));
    assert!(cache.entries.contains_key(&key(&c)));
    cache.set_max_bytes(0);
    assert_eq!(cache.resident_bytes(), 0);
    assert_eq!(
        pinned.sample(center(bounds), Color::WHITE, false, coverage(Color::WHITE)),
        [1.0; 4]
    );
    assert_eq!(
        raster(&mut cache, &b).sample(center(bounds), Color::WHITE, false, coverage(Color::WHITE)),
        [1.0; 4]
    );
    assert_eq!(cache.resident_bytes(), 0);
}

#[test]
fn empty_glyphs_share_the_byte_budget() {
    let mut cache = CpuGlyphCache::new(2 * ENTRY_OVERHEAD);
    let fonts = font_resolver(|_| Some(source(AHEM)));
    let space = positioned(AHEM, ' ', 24, [0.0, 24.0]);
    for revision in 0..5 {
        let scope = FontScope::new(SCOPE.namespace, revision);
        assert!(
            cache
                .glyph(
                    scope,
                    space,
                    ([0.0; 2], 0.0),
                    (Affine2d::IDENTITY, 1.0, SnapMode::Pixel, [0.0; 2]),
                    &fonts
                )
                .unwrap()
                .is_none()
        );
    }
    assert_eq!(cache.entries.len(), 2);
    assert_eq!(cache.resident_bytes(), 2 * ENTRY_OVERHEAD);
    cache.clear();
    assert_eq!(cache.resident_bytes(), 0);
    assert!(cache.entries.is_empty());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn warm_mask_reads_and_lru_updates_do_not_allocate() {
    let mut cache = CpuGlyphCache::default();
    let fonts = font_resolver(|_| Some(source(CBDT)));
    let glyph = positioned(CBDT, '😀', 32, [12.0, 40.0]);
    let icon = Icon::new([IconPath::new("M0 0H24V24H0Z", IconStyle::Fill)]);
    let bounds = Rect::new(0.0, 0.0, 24.0, 24.0);
    let mut prepare = || {
        let glyph = cache
            .glyph(
                SCOPE,
                glyph,
                ([0.0; 2], 0.0),
                (Affine2d::IDENTITY, 1.0, SnapMode::Pixel, [0.0; 2]),
                &fonts,
            )
            .unwrap()
            .unwrap();
        let icon = cache
            .icon(
                &icon,
                bounds,
                Affine2d::IDENTITY,
                1.0,
                SnapMode::Pixel,
                [0.0; 2],
            )
            .unwrap();
        std::hint::black_box(glyph.sample(
            center(glyph.bounds),
            Color::WHITE,
            false,
            coverage(Color::WHITE),
        ));
        std::hint::black_box(icon.sample(
            center(icon.bounds),
            Color::WHITE,
            false,
            coverage(Color::WHITE),
        ));
    };
    prepare();
    let count = allocation_counter::measure(|| {
        for _ in 0..16 {
            prepare();
        }
    });
    assert_eq!(count.count_total, 0, "{count:?}");
}
