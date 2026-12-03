use std::cell::Cell;

use font_test_data::{AHEM, CBDT};
use fret_render::{Color, IconPath, IconStyle, font_resolver};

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
            glyph_id: face.charmap().map(ch),
            size_px_q4: size * 16,
        },
        x,
        y,
    }
}

fn center(rect: Rect) -> [f32; 2] {
    [rect.x + rect.width * 0.5, rect.y + rect.height * 0.5]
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
            .glyph(SCOPE, glyph, offset, stroke, transform, 1.0, &fonts)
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
        fill.sample(center(fill.bounds), color, false),
        [0.125, 0.25, 0.375, 0.5]
    );
    assert_eq!(
        shadow.sample(center(shadow.bounds), color, true),
        [0.125, 0.25, 0.375, 0.5]
    );
    assert!(stroke.bounds.x < fill.bounds.x && stroke.bounds.width > fill.bounds.width);
    assert_eq!(
        stroke.sample(center(fill.bounds), Color::WHITE, false),
        [0.0; 4]
    );
    assert!(
        stroke.sample(
            [stroke.bounds.x + 1.0, center(stroke.bounds)[1]],
            Color::WHITE,
            false
        )[3] > 0.0
    );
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
        cache.glyph(scope, glyph, [0.0; 2], 0.0, Affine2d::IDENTITY, 1.0, fonts)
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
            let ink = colored.sample(point, tint, false);
            let shadow = colored.sample(point, tint, true);
            assert_eq!(shadow, [0.0, 0.0, ink[3], ink[3]]);
            assert_eq!(
                ink,
                colored.sample(point, Color::WHITE.modulate_alpha(tint.a), false)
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
        )
        .unwrap();
    let sample = |point| mask.sample(point, Color::WHITE, false)[3];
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
        cache.icon(icon, bounds, Affine2d::IDENTITY, 1.0).unwrap()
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
    assert_eq!(pinned.sample(center(bounds), Color::WHITE, false), [1.0; 4]);
    assert_eq!(
        raster(&mut cache, &b).sample(center(bounds), Color::WHITE, false),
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
                .glyph(scope, space, [0.0; 2], 0.0, Affine2d::IDENTITY, 1.0, &fonts)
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
            .glyph(SCOPE, glyph, [0.0; 2], 0.0, Affine2d::IDENTITY, 1.0, &fonts)
            .unwrap()
            .unwrap();
        let icon = cache.icon(&icon, bounds, Affine2d::IDENTITY, 1.0).unwrap();
        std::hint::black_box(glyph.sample(center(glyph.bounds), Color::WHITE, false));
        std::hint::black_box(icon.sample(center(icon.bounds), Color::WHITE, false));
    };
    prepare();
    let count = allocation_counter::measure(|| {
        for _ in 0..16 {
            prepare();
        }
    });
    assert_eq!(count.count_total, 0, "{count:?}");
}
