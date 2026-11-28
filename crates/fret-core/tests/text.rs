use std::sync::Arc;

use font_test_data::{AHEM, NOTOSERIFHEBREW_AUTOHINT_METRICS};
use fret_core::layout::{
    AvailableSpace, Direction, LayoutDirection, Length, Size, ViewportMetrics, layout_tree,
};
use fret_core::paint::extract_draw_list;
use fret_core::text::{
    Alignment, Blob, GenericFamily, ResolvedTextStyle, TextDirection, TextLayoutCache, TextStyle,
};
use fret_core::{DirtyFlags, NodeId, NodeKind, NodeStyle, UiTree, UiValue};
use fret_render::DrawList;

fn register_ahem(cache: &mut TextLayoutCache) {
    let fonts = cache.font_collection_mut();
    let families = fonts.register_fonts(Blob::new(Arc::new(AHEM)), None);
    fonts.set_generic_families(
        GenericFamily::SansSerif,
        families.into_iter().map(|(id, _)| id),
    );
}

fn resolved(style: &TextStyle) -> ResolvedTextStyle<'_> {
    style.resolve(Direction::Ltr, None, 16.0)
}

fn setup() -> (TextLayoutCache, NodeId, TextStyle) {
    let mut cache = TextLayoutCache::new();
    register_ahem(&mut cache);
    let node = UiTree::new().spawn(NodeKind::Text("".into()), NodeStyle::default());
    (cache, node, TextStyle::default())
}

#[test]
fn rtl_nowrap_start_aligns_against_each_requested_width() {
    let (mut cache, node, mut style) = setup();
    style.wrap = false;
    style.direction = TextDirection::Rtl;
    style.locale = Some("ar-SA".into());
    let narrow = cache.shape_glyph_runs(node, "A", resolved(&style), Some(40.0), 1.0)[0];
    assert!(
        cache
            .glyphs(node, "A", resolved(&style), Some(80.0), 1.0)
            .is_none()
    );
    let wide = cache.shape_glyph_runs(node, "A", resolved(&style), Some(80.0), 1.0)[0];
    assert_eq!(wide.x - narrow.x, 40.0);
    assert_eq!(wide.key, narrow.key);
    style.locale = Some("he".into());
    assert!(
        cache
            .glyphs(node, "A", resolved(&style), Some(80.0), 1.0)
            .is_none()
    );
}

#[test]
fn intrinsic_measurement_wraps_without_allocating_positioned_glyphs() {
    let text = "AA AA AA";
    let mut tree = UiTree::new();
    let node = tree.spawn(
        NodeKind::Text(text.into()),
        NodeStyle {
            width: Length::Px(40.0),
            ..Default::default()
        },
    );
    let mut cache = TextLayoutCache::new();
    register_ahem(&mut cache);
    let style = TextStyle::default();
    let min = cache.measure_intrinsic(
        node,
        text,
        resolved(&style),
        AvailableSpace::MinContent,
        1.0,
    );
    let max = cache.measure_intrinsic(
        node,
        text,
        resolved(&style),
        AvailableSpace::MaxContent,
        1.0,
    );
    assert_eq!(min.0, 32.0);
    assert_eq!(max.0, 128.0);
    assert!(min.1 > max.1 && max.1 > 0.0);

    layout_tree(
        &mut tree,
        ViewportMetrics::new((100.0, 100.0)),
        |id, kind, style, known, available| {
            let NodeKind::Text(text) = kind else {
                return Size::ZERO;
            };
            let probe = known
                .width
                .map(AvailableSpace::Definite)
                .unwrap_or(available.width);
            let (width, height) = cache.measure_intrinsic(id, text, style, probe, 1.0);
            Size { width, height }
        },
    );
    let bounds = tree.bounds(node).unwrap();
    assert_eq!((bounds.width, bounds.height), (40.0, min.1));
    assert!(
        cache
            .glyphs(node, text, resolved(&style), Some(40.0), 1.0)
            .is_none()
    );

    let glyphs = cache.shape_glyph_runs(node, text, resolved(&style), Some(40.0), 1.0);
    assert!(glyphs.iter().any(|glyph| glyph.y > glyphs[0].y));
}

#[test]
fn same_text_and_width_reuse_glyphs_after_a_different_measurement() {
    let (mut cache, node, style) = setup();
    let text = "AA AA";
    let first = cache
        .shape_glyph_runs(node, text, resolved(&style), Some(40.0), 1.0)
        .to_vec();
    cache.measure_intrinsic(
        node,
        text,
        resolved(&style),
        AvailableSpace::MaxContent,
        1.0,
    );
    assert_eq!(
        cache.shape_glyph_runs(node, text, resolved(&style), Some(40.0), 1.0),
        first
    );
    assert_eq!(
        cache.glyphs(node, text, resolved(&style), Some(40.0), 1.0),
        Some(first.as_slice())
    );
}

#[test]
fn nowrap_reuses_start_alignment_and_preserves_width_for_centering() {
    let (mut cache, node, mut style) = setup();
    style.wrap = false;
    let text = "AA AA\nAA";
    let start = cache
        .shape_glyph_runs(node, text, resolved(&style), Some(40.0), 1.0)
        .to_vec();
    assert_eq!(
        cache.shape_glyph_runs(node, text, resolved(&style), Some(160.0), 1.0),
        start
    );

    assert_eq!(
        start.iter().filter(|glyph| glyph.y == start[0].y).count(),
        5
    );
    assert!(start.last().unwrap().y > start[0].y);

    style.alignment = Alignment::Center;
    let x = cache.shape_glyph_runs(node, text, resolved(&style), Some(100.0), 1.0)[0].x;
    let wider_x = cache.shape_glyph_runs(node, text, resolved(&style), Some(140.0), 1.0)[0].x;
    assert_eq!(wider_x - x, 20.0);
}

#[test]
fn text_style_scale_and_font_updates_invalidate_cached_glyphs() {
    let (mut cache, node, mut style) = setup();
    let old = cache.shape_glyph_runs(node, "A", resolved(&style), None, 1.0)[0];
    assert_eq!(old.key.size_px_q4, 16 * 16);
    assert!(cache.font(old.key.font_id).is_some());

    let glyphs = cache.shape_glyph_runs(node, "AA", resolved(&style), None, 1.0);
    assert_eq!(glyphs.len(), 2);
    let logical_x = glyphs[1].x;
    let glyphs = cache.shape_glyph_runs(node, "AA", resolved(&style), None, 2.0);
    assert_eq!(glyphs[0].key.size_px_q4, 32 * 16);
    assert_eq!(glyphs[1].x, logical_x);

    style.font_size = Length::Px(20.0);
    assert_eq!(
        cache
            .measure_intrinsic(
                node,
                "AA",
                resolved(&style),
                AvailableSpace::MaxContent,
                1.0
            )
            .0,
        40.0
    );
    assert!(
        cache
            .glyphs(node, "AA", resolved(&style), None, 1.0)
            .is_none()
    );
    let prior_font = cache.shape_glyph_runs(node, "AA", resolved(&style), None, 1.0)[0]
        .key
        .font_id;
    let rev_before = cache.font_db_rev();
    cache.font_collection_mut().clear();
    assert_ne!(cache.font_db_rev(), rev_before);
    register_ahem(&mut cache);
    assert!(
        cache
            .glyphs(node, "AA", resolved(&style), None, 1.0)
            .is_none()
    );
    let new_font = cache.shape_glyph_runs(node, "AA", resolved(&style), None, 1.0)[0]
        .key
        .font_id;
    assert_ne!(new_font, prior_font);
    cache.remove(node);
    assert!(
        cache
            .glyphs(node, "AA", resolved(&style), None, 1.0)
            .is_none()
    );
}

#[test]
fn fixed_size_text_edit_never_returns_stale_glyphs() {
    let (mut cache, node, style) = setup();
    let shaped = cache
        .shape_glyph_runs(node, "HP: 100", resolved(&style), Some(120.0), 1.0)
        .to_vec();
    assert_eq!(
        cache.glyphs(node, "HP: 100", resolved(&style), Some(120.0), 1.0),
        Some(shaped.as_slice())
    );
    // Without running layout/measure again, a changed text string must not hit stale glyphs.
    assert!(
        cache
            .glyphs(node, "HP: 95", resolved(&style), Some(120.0), 1.0)
            .is_none()
    );
    let updated = cache.shape_glyph_runs(node, "HP: 95", resolved(&style), Some(120.0), 1.0);
    assert_eq!(updated.len(), 6);
}

#[test]
fn mixed_direction_glyphs_use_the_selected_fallback_face_in_visual_order() {
    let (mut cache, node, mut style) = setup();
    let hebrew = Blob::new(Arc::new(NOTOSERIFHEBREW_AUTOHINT_METRICS));
    let hebrew_id = hebrew.id();
    let fonts = cache.font_collection_mut();
    fonts.register_fonts(hebrew, None);
    style.font_family = "sans-serif, 'Noto Serif Hebrew'".into();

    let bet = cache.shape_glyph_runs(node, "ב", resolved(&style), None, 1.0)[0].key;
    let dalet = cache.shape_glyph_runs(node, "ד", resolved(&style), None, 1.0)[0].key;
    let glyphs = cache.shape_glyph_runs(node, "A בד", resolved(&style), None, 1.0);
    assert_eq!(glyphs[glyphs.len() - 2].key, dalet);
    assert_eq!(glyphs[glyphs.len() - 1].key, bet);
    assert_ne!(glyphs[0].key.font_id, bet.font_id);
    assert_eq!(cache.font(bet.font_id).unwrap().face.data.id(), hebrew_id);
}

#[test]
fn rem_font_tracks_the_viewport_root_font_in_layout_and_paint() {
    let mut tree = UiTree::new();
    let rem = tree.spawn(NodeKind::Text("AA".into()), NodeStyle::default());
    let pixels = tree.spawn(NodeKind::Text("AA".into()), NodeStyle::default());
    assert!(tree.apply_property(rem, "font-size", &UiValue::Length(Length::Rem(1.5))));
    let mut style = TextStyle::default();
    assert!(style.apply_property("font-size", &UiValue::I64(9)));
    tree.set_text_style(pixels, style).unwrap();
    let mut cache = TextLayoutCache::new();
    register_ahem(&mut cache);
    let mut list = DrawList::new();
    let mut view = ViewportMetrics::new((180.0, 80.0));

    for (root_font_size, font_size) in [(12.0, 18), (20.0, 30)] {
        view.root_font_size = root_font_size;
        layout_tree(&mut tree, view, |node, kind, style, _, available| {
            let NodeKind::Text(text) = kind else {
                return Size::ZERO;
            };
            if root_font_size == 20.0 {
                assert_eq!(node, rem);
            }
            assert_eq!(
                style.font_size,
                if node == rem {
                    f32::from(font_size)
                } else {
                    9.0
                }
            );
            let (width, height) = cache.measure_intrinsic(node, text, style, available.width, 1.0);
            Size { width, height }
        });
        assert_eq!(tree.bounds(rem).unwrap().width, 2.0 * f32::from(font_size));
        assert_eq!(tree.bounds(pixels).unwrap().width, 18.0);
        extract_draw_list(&tree, rem, &mut cache, 1.0, &mut list);
        assert_eq!(list.glyphs[0].key.size_px_q4, font_size * 16);
        tree.clear_dirty();
    }
}

#[test]
fn text_measure_and_paint_resolve_layout_direction_and_inherited_locale() {
    let mut tree = UiTree::new();
    tree.set_root_language(Direction::Ltr, Some("es".into()));
    let node = tree.spawn(
        NodeKind::Text("A".into()),
        NodeStyle {
            width: Length::Px(60.0),
            direction: LayoutDirection::Rtl,
            ..Default::default()
        },
    );
    let locale = UiValue::Str("ar-SA".into());
    assert!(tree.apply_property(node, "text-direction", &UiValue::Str("inherit".into())));
    assert!(tree.apply_property(node, "locale", &locale));
    assert!(tree.apply_property(node, "wrap", &UiValue::Bool(false)));
    let mut cache = TextLayoutCache::new();
    register_ahem(&mut cache);
    let mut list = DrawList::new();
    let view = ViewportMetrics::new((120.0, 120.0));
    for expected in ["ar-SA", "es"] {
        if expected == "es" {
            assert!(tree.apply_property(node, "locale", &UiValue::Null));
            assert_eq!(
                tree.dirty_flags(node),
                DirtyFlags::LAYOUT | DirtyFlags::PAINT
            );
        }
        layout_tree(&mut tree, view, |id, kind, style, _, space| {
            assert_eq!(style.direction, TextDirection::Rtl);
            assert_eq!(style.locale.map(|locale| locale.as_str()), Some(expected));
            let NodeKind::Text(text) = kind else {
                return Size::ZERO;
            };
            let (width, height) = cache.measure_intrinsic(id, text, style, space.width, 1.0);
            Size { width, height }
        });
        extract_draw_list(&tree, node, &mut cache, 1.0, &mut list);
        assert_eq!(list.glyphs[0].x, tree.bounds(node).unwrap().x + 44.0);
        tree.clear_dirty();
    }
    assert_eq!(tree.text_style(node).unwrap().locale, None);
    assert!(!tree.apply_property(node, "locale", &UiValue::Null));
    tree.set_root_language(Direction::Ltr, Some("en".into()));
    assert_eq!(
        tree.dirty_flags(node),
        DirtyFlags::LAYOUT | DirtyFlags::PAINT
    );
}

#[test]
fn invalid_resolved_font_sizes_share_the_sanitized_glyph_cache_entry() {
    let (mut cache, node, style) = setup();
    let style = resolved(&style);
    let malformed = ResolvedTextStyle {
        font_size: f32::NAN,
        ..style
    };
    cache.shape_glyph_runs(node, "A", malformed, None, 1.0);
    let sanitized = ResolvedTextStyle {
        font_size: 0.0,
        ..style
    };
    assert!(cache.glyphs(node, "A", sanitized, None, 1.0).is_some());
    assert!(cache.glyphs(node, "A", malformed, None, 1.0).is_some());
}
